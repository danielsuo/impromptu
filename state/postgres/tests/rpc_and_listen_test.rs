//! End-to-end `LISTEN/NOTIFY` push, Neon scale-to-zero / Supabase Session Pooler socket-drop
//! reconnect + high-water `events.seq` catch-up, Transaction Pooler (`:6543`) poll fallback, and
//! typed `store/*` `core::rpc` server (in-process duplex + Unix socket + `plugin/hello`
//! handshake) tests for `state/postgres`.

mod support;

use impromptu_core::plugin::CORE_PLUGIN_RPC_VERSION;
use impromptu_core::rpc::{RpcError, RpcErrorCode};
use impromptu_postgres_store::{
    run_plugin_io_with_env, PostgresBackend, PostgresConfig, PLUGIN_NAME, STORE_BACKEND_POSTGRES,
};
use impromptu_store::rpc_server::{
    connect_in_process_for_test, run_unix_store_server, OpenedStore, SharedStoreOpener,
    StoreServerOpener,
};
use impromptu_store::{
    Caller, CommitOp, Handle, NodePutReq, Precondition, RpcStoreBackend, Store, StoreBackend,
    StoreOpenParams,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{open_live_store_if_configured, FakePgDriver};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use impromptu_core::state::StoreServerBackendOpener;
use impromptu_store::BackendStoreServerOpener;

fn as_srv(op: Arc<impromptu_postgres_store::PostgresStoreOpener>) -> Arc<dyn StoreServerOpener> {
    Arc::new(BackendStoreServerOpener::new(op))
}

struct FakePostgresOpener {
    driver: Arc<FakePgDriver>,
}

impl StoreServerOpener for FakePostgresOpener {
    fn open(&self, params: &StoreOpenParams) -> Result<OpenedStore, RpcError> {
        let cfg = PostgresConfig::parse(&params.target)
            .map_err(|e| RpcError::new(RpcErrorCode::InvalidParams, e))?;
        let redacted = cfg.redacted_url();
        let backend = PostgresBackend::from_driver(self.driver.clone(), cfg)
            .map_err(|e| RpcError::new(RpcErrorCode::InternalError, e))?;
        Ok(OpenedStore {
            backend: Arc::new(backend),
            backend_name: STORE_BACKEND_POSTGRES.to_string(),
            path: Some(redacted),
            shared_hooks: None,
        })
    }
}

async fn wait_until<F: FnMut() -> bool>(timeout: Duration, mut pred: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    pred()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listen_notify_pushes_commits_and_reconnects_after_scale_to_zero_drop() {
    let driver = Arc::new(FakePgDriver::new());
    // Set catch-up poll interval very high (60s) and reconnect backoff short (20ms..80ms) so fast
    // wakeups prove real `LISTEN/NOTIFY` push + automatic post-reconnect catch-up rather than poll.
    let cfg = PostgresConfig::parse(
        "postgresql://neondb_owner:secret@ep-scale-zero.us-east-2.aws.neon.tech/neondb\
         ?scope=live_watch",
    )
    .unwrap()
    .with_listen_reconnect_backoff(Duration::from_millis(20), Duration::from_millis(80))
    .unwrap()
    .with_poll_ms(60_000)
    .unwrap();
    assert!(cfg.listen_enabled);

    let reader_backend =
        Arc::new(PostgresBackend::from_driver(driver.clone(), cfg.clone()).unwrap());
    // Separate writer backend + unrelated-scope backend against the same database, simulating
    // cross-process writers waking a subscribed `StoreWatcher` over PostgreSQL `pg_notify`.
    let writer_backend = Arc::new(PostgresBackend::from_driver(driver.clone(), cfg).unwrap());
    let other_scope_backend = Arc::new(writer_backend.with_scope("unrelated_scope").unwrap());

    let writer_store = Store::from_backend(writer_backend.clone());
    let other_store = Store::from_backend(other_scope_backend);

    let mut sub = reader_backend.subscribe_all();
    assert!(
        wait_until(Duration::from_secs(2), || reader_backend
            .listen_stats()
            .connected)
        .await,
        "LISTEN supervisor did not establish initial connection"
    );

    // 1. Cross-client commit pushes immediately over LISTEN/NOTIFY (< 1s vs 60s poll).
    let ws = writer_store.clone();
    tokio::task::spawn_blocking(move || {
        ws.node_put(
            &Caller::new("agent:writer"),
            NodePutReq {
                id: Some("msg-1".into()),
                tags: vec!["post".into()],
                body: json!({"text": "hello via pg_notify"}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    })
    .await
    .unwrap();

    let pushed1 = tokio::time::timeout(Duration::from_secs(2), sub.recv())
        .await
        .expect("timed out waiting for live LISTEN/NOTIFY push")
        .expect("subscription open");
    assert_eq!(pushed1.head_seq, 1);
    assert!(pushed1
        .matched_handles
        .contains(&Handle::Node("msg-1".into())));

    // 2. Rolled-back CAS commit & other-scope commit must NOT emit spurious events for `live_watch`.
    let wb = writer_backend.clone();
    let os = other_store.clone();
    tokio::task::spawn_blocking(move || {
        let err = wb.commit(
            &[Precondition::NodeVersion {
                id: "msg-1".into(),
                expected: 99,
            }],
            &[CommitOp::PutNode {
                id: Some("aborted".into()),
                tags: vec!["post".into()],
                owner: "agent:writer".into(),
                body: json!({}),
            }],
        );
        assert!(err.is_err());
        os.node_put(
            &Caller::new("agent:other"),
            NodePutReq {
                id: Some("other-1".into()),
                tags: vec!["post".into()],
                body: json!({"scope": "other"}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    })
    .await
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(80), sub.recv())
            .await
            .is_err(),
        "must not wake watcher for rolled-back or foreign-scope commits"
    );

    // 3. Simulate Neon scale-to-zero suspend: fail next connect attempt, drop all active LISTEN
    //    sockets, and write `msg-2` while disconnected. The supervisor must reconnect with backoff
    //    AND catch up `msg-2` from `events.seq > watermark` without losing a single event!
    driver.fail_next_listener_connects(1);
    let dropped = driver.drop_all_listeners();
    assert!(
        dropped >= 1,
        "expected at least one active LISTEN connection"
    );

    let ws2 = writer_store.clone();
    tokio::task::spawn_blocking(move || {
        ws2.node_put(
            &Caller::new("agent:writer"),
            NodePutReq {
                id: Some("msg-2".into()),
                tags: vec!["post".into()],
                body: json!({"text": "written during scale-to-zero disconnect"}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    })
    .await
    .unwrap();

    let pushed2 = tokio::time::timeout(Duration::from_secs(3), sub.recv())
        .await
        .expect("timed out waiting for post-reconnect catch-up event")
        .expect("subscription open");
    assert_eq!(pushed2.head_seq, 2);
    assert!(pushed2
        .matched_handles
        .contains(&Handle::Node("msg-2".into())));

    assert!(
        wait_until(Duration::from_secs(2), || {
            let st = reader_backend.listen_stats();
            st.connected && st.reconnects >= 1
        })
        .await,
        "expected LISTEN supervisor to record reconnect and restore connected=true: {:?}",
        reader_backend.listen_stats()
    );

    // 4. Subsequent `msg-3` pushes live over the newly re-established LISTEN session.
    let ws3 = writer_store.clone();
    tokio::task::spawn_blocking(move || {
        ws3.node_put(
            &Caller::new("agent:writer"),
            NodePutReq {
                id: Some("msg-3".into()),
                tags: vec!["post".into()],
                body: json!({"text": "after reconnect"}),
                expected_version: Some(0),
            },
        )
        .unwrap();
    })
    .await
    .unwrap();

    let pushed3 = tokio::time::timeout(Duration::from_secs(2), sub.recv())
        .await
        .expect("timed out waiting for post-reconnect live NOTIFY")
        .expect("subscription open");
    assert_eq!(pushed3.head_seq, 3);
    assert!(pushed3
        .matched_handles
        .contains(&Handle::Node("msg-3".into())));
    assert!(reader_backend.listen_stats().notifications_received >= 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transaction_pooler_skips_listen_and_catches_up_via_poll_fallback() {
    let driver = Arc::new(FakePgDriver::new());
    let cfg = PostgresConfig::parse(
        "postgres://postgres.ref:pw@aws-0-us-west-1.pooler.supabase.com:6543/postgres?scope=txp",
    )
    .unwrap()
    .with_poll_ms(30)
    .unwrap();
    assert!(!cfg.listen_enabled);
    assert_eq!(cfg.statement_cache_capacity, 0);

    let reader = Arc::new(PostgresBackend::from_driver(driver.clone(), cfg.clone()).unwrap());
    let writer = Arc::new(PostgresBackend::from_driver(driver.clone(), cfg).unwrap());
    let mut sub = reader.subscribe_all();

    tokio::task::spawn_blocking(move || {
        Store::from_backend(writer)
            .node_put(
                &Caller::new("agent:tx"),
                NodePutReq {
                    id: Some("p-1".into()),
                    tags: vec!["note".into()],
                    body: json!({"pooled": true}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
    })
    .await
    .unwrap();

    let note = tokio::time::timeout(Duration::from_secs(2), sub.recv())
        .await
        .expect("tx pooler catch-up poll must notify subscribers")
        .expect("subscription open");
    assert_eq!(note.head_seq, 1);
    assert!(note.matched_handles.contains(&Handle::Node("p-1".into())));
    assert_eq!(
        driver.listener_connects.load(Ordering::SeqCst),
        0,
        "transaction pooler (:6543) without direct_url must never issue LISTEN"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn store_rpc_server_duplex_unix_socket_and_plugin_handshake_parity() {
    // 1. Plugin `run_plugin_io_with_env` completes JSON-RPC 2.0 `plugin/hello` handshake
    //    in-process with zero live Postgres connection needed until `store/open` is called.
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let server_task = tokio::spawn(async move {
        let _ = run_plugin_io_with_env(&BTreeMap::new(), sr, sw).await;
    });
    let (cr, mut cw) = tokio::io::split(client_io);
    let hello_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "plugin/hello",
        "params": {
            "rpc_version": CORE_PLUGIN_RPC_VERSION,
            "host_version": "0.4.0",
            "capabilities": []
        }
    });
    cw.write_all(format!("{hello_req}\n").as_bytes())
        .await
        .unwrap();
    cw.flush().await.unwrap();
    let mut reader = BufReader::new(cr);
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let resp: Value = serde_json::from_str(&line).expect("valid JSON-RPC hello response");
    assert_eq!(resp["result"]["name"], PLUGIN_NAME);
    assert_eq!(resp["result"]["rpc_version"], CORE_PLUGIN_RPC_VERSION);

    let methods_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "rpc/methods",
        "params": null
    });
    cw.write_all(format!("{methods_req}\n").as_bytes())
        .await
        .unwrap();
    cw.flush().await.unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let methods_resp: Value = serde_json::from_str(&line).expect("valid rpc/methods response");
    let methods: Vec<&str> = methods_resp["result"]
        .as_array()
        .map(|a| a.iter().filter_map(|m| m["method"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        methods.contains(&"store/open")
            && methods.contains(&"store/commit")
            && methods.contains(&"store/watch"),
        "expected store/* methods in rpc/methods: {methods:?}"
    );
    drop(cw);
    drop(reader);
    let _ = tokio::time::timeout(Duration::from_secs(2), server_task).await;

    // 2. Full `store/*` RPC round-trip over both in-process duplex AND Unix domain socket
    //    (`--listen <sock>`) for `postgres://` and `postgresql://` URIs.
    let driver = Arc::new(FakePgDriver::new());
    let shared_opener = Arc::new(SharedStoreOpener::new(FakePostgresOpener {
        driver: driver.clone(),
    }));

    let inproc_store = {
        let op = shared_opener.clone();
        tokio::task::spawn_blocking(move || {
            let rpc_backend = connect_in_process_for_test(
                op,
                StoreOpenParams {
                    target: "postgres://imp:secret@localhost:5432/impromptu?scope=rpc_scope".into(),
                    scope: Some("rpc_scope".into()),
                    ..Default::default()
                },
            )
            .unwrap();
            Store::from_backend(Arc::new(rpc_backend))
        })
        .await
        .unwrap()
    };

    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("pg-store.sock");
    let sock_srv = sock.clone();
    let unix_task = tokio::spawn(async move {
        let _ = run_unix_store_server(PLUGIN_NAME, Some("0.4.0"), shared_opener, &sock_srv).await;
    });
    assert!(
        wait_until(Duration::from_secs(2), || sock.exists()).await,
        "unix store socket was not bound"
    );

    let sock_for_client = sock.clone();
    tokio::task::spawn_blocking(move || {
        // Open via `postgresql://` scheme over the Unix domain socket (`--listen <sock>`) and
        // verify bidirectional coherence + live watch push with the in-process `postgres://` client.
        let unix_be = RpcStoreBackend::connect_unix(
            &sock_for_client,
            StoreOpenParams {
                target: "postgresql://imp:secret@localhost:5432/impromptu?scope=rpc_scope".into(),
                ..Default::default()
            },
        )
        .expect("open postgresql:// over unix store RPC socket");
        let unix_store = Store::from_backend(Arc::new(unix_be));

        let alice = Caller::new("human:alice");
        let created = inproc_store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("rpc-1".into()),
                    tags: vec!["rpc".into()],
                    body: json!({"ok": true}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        assert_eq!(created.version, 1);

        let seen = unix_store
            .node_get("rpc-1")
            .unwrap()
            .expect("node visible across postgresql:// unix RPC client");
        assert_eq!(seen.body, json!({"ok": true}));

        unix_store
            .node_put(
                &alice,
                NodePutReq {
                    id: Some("rpc-2".into()),
                    tags: vec!["rpc".into()],
                    body: json!({"from": "unix"}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        unix_store
            .edge_put_kind(&alice, "rpc-1", &Handle::Node("rpc-2".into()), "links")
            .unwrap();
        unix_store
            .file_write("rpc/blob.bin", b"rpc-bytes", true)
            .unwrap();
        assert_eq!(
            inproc_store.file_read("rpc/blob.bin").unwrap(),
            Some(b"rpc-bytes".to_vec())
        );
        assert_eq!(inproc_store.head_seq().unwrap(), 3);
    })
    .await
    .unwrap();

    unix_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_postgres_listen_notify_and_reconnect_if_configured() {
    let Some((live_store, live_backend)) = open_live_store_if_configured("live_listen") else {
        return;
    };
    let cfg = live_backend
        .config()
        .clone()
        .with_listen_reconnect_backoff(Duration::from_millis(25), Duration::from_millis(100))
        .unwrap()
        .with_poll_ms(60_000)
        .unwrap();
    let reader_backend = Arc::new(PostgresBackend::open(cfg.clone()).unwrap());
    let writer_store = Store::from_backend(Arc::new(PostgresBackend::open(cfg).unwrap()));

    let mut sub = reader_backend.subscribe_all();
    assert!(
        wait_until(Duration::from_secs(3), || reader_backend
            .listen_stats()
            .connected)
        .await,
        "live PostgreSQL LISTEN connection did not come up"
    );

    tokio::task::spawn_blocking(move || {
        writer_store
            .node_put(
                &Caller::new("human:live"),
                NodePutReq {
                    id: Some("live-notify-1".into()),
                    tags: vec!["live".into()],
                    body: json!({"via": "real-postgresql"}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
    })
    .await
    .unwrap();

    let note = tokio::time::timeout(Duration::from_secs(3), sub.recv())
        .await
        .expect("real PostgreSQL LISTEN/NOTIFY push timed out")
        .expect("subscription open");
    assert!(note.head_seq >= 1);
    assert!(note
        .matched_handles
        .contains(&Handle::Node("live-notify-1".into())));
    assert!(reader_backend.listen_stats().notifications_received >= 1);

    let node = tokio::task::spawn_blocking(move || live_store.node_get("live-notify-1").unwrap())
        .await
        .unwrap();
    assert_eq!(node.unwrap().body, json!({"via": "real-postgresql"}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_store_opener_isolates_default_scopes_shares_identical_tenants_and_loads_config_toml(
) {
    use impromptu_postgres_store::{
        run_plugin_io_with_config_and_env, PostgresStoreOpener, PostgresStoreOptions,
    };
    use std::sync::atomic::AtomicUsize;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
[store]
backend = "postgres_store"

[store.postgres]
target = "postgres://app:pw@localhost:5432/imp"
schema = "cfg_ns"
scope = "cfg_default"
statement_cache_capacity = 0
max_connections = 12
listen = false
poll_ms = 140
"#,
    )
    .unwrap();

    let driver = Arc::new(FakePgDriver::new());
    let factory_opens = Arc::new(AtomicUsize::new(0));
    let seen_cfgs = Arc::new(std::sync::Mutex::new(Vec::<PostgresConfig>::new()));
    let drv_for_factory = driver.clone();
    let opens_for_factory = factory_opens.clone();
    let cfgs_for_factory = seen_cfgs.clone();
    let opener = Arc::new(PostgresStoreOpener::with_factory(
        PostgresStoreOptions::default().with_config_path(Some(cfg_path.clone())),
        Arc::new(move |cfg| {
            opens_for_factory.fetch_add(1, Ordering::SeqCst);
            cfgs_for_factory.lock().unwrap().push(cfg.clone());
            PostgresBackend::from_driver(drv_for_factory.clone(), cfg)
                .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
        }),
    ));

    let sock = tmp.path().join("pg-multi-scope.sock");
    let srv_sock = sock.clone();
    let srv_opener = as_srv(Arc::clone(&opener));
    let srv = tokio::spawn(async move {
        let _ = run_unix_store_server(PLUGIN_NAME, Some("0.1.0"), srv_opener, &srv_sock).await;
    });
    assert!(
        wait_until(Duration::from_secs(3), || sock.exists()).await,
        "unix store server did not create socket"
    );

    // Default store seeded from `[store.postgres]` (`scope = "cfg_default"`).
    let sock_for_clients = sock.clone();
    let cfg_str = cfg_path.to_string_lossy().into_owned();
    let drv_for_check = Arc::clone(&driver);
    let opener_for_check = Arc::clone(&opener);
    let opens_for_check = Arc::clone(&factory_opens);
    tokio::task::spawn_blocking(move || {
        // Two clients opening `target: "default"` with distinct `scope` values MUST NOT collide.
        let rpc_a = RpcStoreBackend::connect_unix(
            &sock_for_clients,
            StoreOpenParams {
                target: "default".into(),
                scope: Some("tenant-alpha".into()),
                poll_ms: Some(90),
                read_only: false,
                config_path: Some(cfg_str.clone()),
            },
        )
        .unwrap();
        let rpc_b = RpcStoreBackend::connect_unix(
            &sock_for_clients,
            StoreOpenParams {
                target: "default".into(),
                scope: Some("tenant-beta".into()),
                poll_ms: Some(90),
                read_only: false,
                config_path: Some(cfg_str.clone()),
            },
        )
        .unwrap();
        // A second open with the exact same resolved config shares the cached backend instance.
        let rpc_a_shared = RpcStoreBackend::connect_unix(
            &sock_for_clients,
            StoreOpenParams {
                target: "default".into(),
                scope: Some("tenant-alpha".into()),
                poll_ms: Some(90),
                read_only: false,
                config_path: Some(cfg_str.clone()),
            },
        )
        .unwrap();
        // A `read_only = true` open hitting the cached `tenant-alpha` entry reuses it with
        // 0 factory calls, 0 commits, and 0 advisory locks, while a cold `read_only = true` miss
        // on a custom `with_factory` opener fails closed with redacted `InvalidParams`.
        let opens_before_ro = opens_for_check.load(Ordering::SeqCst);
        let commits_before_ro = drv_for_check.commits.load(Ordering::SeqCst);
        let locks_before_ro = drv_for_check.advisory_lock_count();
        let rpc_a_ro = RpcStoreBackend::connect_unix(
            &sock_for_clients,
            StoreOpenParams {
                target: "default".into(),
                scope: Some("tenant-alpha".into()),
                poll_ms: Some(90),
                read_only: true,
                config_path: Some(cfg_str),
            },
        )
        .expect("cached read_only open must succeed");
        assert_eq!(opens_for_check.load(Ordering::SeqCst), opens_before_ro);
        assert_eq!(
            drv_for_check.commits.load(Ordering::SeqCst),
            commits_before_ro
        );
        assert_eq!(drv_for_check.advisory_lock_count(), locks_before_ro);

        let cold_ro_rpc_err = match RpcStoreBackend::connect_unix(
            &sock_for_clients,
            StoreOpenParams {
                target: "postgres://app:secret_factory_pw@localhost:5432/imp".into(),
                scope: Some("tenant-ro".into()),
                read_only: true,
                ..Default::default()
            },
        ) {
            Ok(_) => panic!("cold read_only miss on with_factory must fail closed"),
            Err(e) => e,
        };
        assert!(
            cold_ro_rpc_err.contains("custom backend factory")
                && !cold_ro_rpc_err.contains("secret_factory_pw"),
            "unexpected cold with_factory RPC error: {cold_ro_rpc_err}"
        );
        let cold_ro_err = opener_for_check
            .open_backend(&StoreOpenParams {
                target: "postgres://app:secret_factory_pw@localhost:5432/imp".into(),
                scope: Some("tenant-ro".into()),
                read_only: true,
                ..Default::default()
            })
            .err()
            .expect("cold read_only miss on with_factory must return InvalidParams");
        assert_eq!(cold_ro_err.code, RpcErrorCode::InvalidParams.code());
        assert!(
            cold_ro_err.message.contains("custom backend factory")
                && cold_ro_err.message.contains("<redacted>")
                && !cold_ro_err.message.contains("secret_factory_pw"),
            "unexpected cold with_factory error: {cold_ro_err:?}"
        );
        assert_eq!(opens_for_check.load(Ordering::SeqCst), opens_before_ro);

        // Default store (`scope = "cfg_default"`) is also strictly isolated from alpha and beta.
        let rpc_def = RpcStoreBackend::connect_unix(
            &sock_for_clients,
            StoreOpenParams {
                target: "default".into(),
                ..Default::default()
            },
        )
        .unwrap();

        let caller = Caller::new("human:owner");
        let st_a = Store::from_backend(Arc::new(rpc_a));
        let st_b = Store::from_backend(Arc::new(rpc_b));
        let st_a2 = Store::from_backend(Arc::new(rpc_a_shared));
        let rpc_a_ro_arc: Arc<dyn StoreBackend> = Arc::new(rpc_a_ro);
        let st_a_ro = Store::from_backend(Arc::clone(&rpc_a_ro_arc));
        let st_def = Store::from_backend(Arc::new(rpc_def));

        st_a.node_put(
            &caller,
            NodePutReq {
                id: Some("doc-1".into()),
                tags: vec!["note".into()],
                body: json!({"owner_scope": "alpha"}),
                expected_version: Some(0),
            },
        )
        .unwrap();
        assert_eq!(
            st_a2.node_get("doc-1").unwrap().unwrap().body,
            json!({"owner_scope": "alpha"})
        );
        assert_eq!(
            st_a_ro.node_get("doc-1").unwrap().unwrap().body,
            json!({"owner_scope": "alpha"})
        );
        let ro_put_err = st_a_ro
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("doc-ro-blocked".into()),
                    tags: vec!["note".into()],
                    body: json!({"blocked": true}),
                    expected_version: Some(0),
                },
            )
            .unwrap_err()
            .to_string();
        assert!(
            ro_put_err.contains("read-only"),
            "expected read-only commit rejection, got: {ro_put_err}"
        );
        let ro_tbl_err = rpc_a_ro_arc
            .ensure_table_spec(&sample_ro_table_spec("ro_blocked_tbl"))
            .unwrap_err();
        assert!(
            ro_tbl_err.contains("read-only"),
            "expected read-only ensure_table rejection, got: {ro_tbl_err}"
        );
        // Existing rw client on the same cached backend still writes after ro open & rejections.
        st_a.node_put(
            &caller,
            NodePutReq {
                id: Some("doc-2".into()),
                tags: vec!["note".into()],
                body: json!({"owner_scope": "alpha", "seq": 2}),
                expected_version: Some(0),
            },
        )
        .unwrap();
        assert_eq!(
            st_a_ro.node_get("doc-2").unwrap().unwrap().body,
            json!({"owner_scope": "alpha", "seq": 2})
        );
        assert!(
            st_b.node_get("doc-1").unwrap().is_none(),
            "scope beta must not see scope alpha's node on target='default'"
        );
        assert!(
            st_def.node_get("doc-1").unwrap().is_none(),
            "default scope must not see scope alpha's node"
        );
    })
    .await
    .unwrap();

    // Exact factory opens: 1 (`cfg_default` shared by default_store + rpc_def) + 1 (`tenant-alpha`
    // shared by rpc_a + rpc_a_shared + rpc_a_ro) + 1 (`tenant-beta`) = 3.
    assert_eq!(factory_opens.load(Ordering::SeqCst), 3);
    {
        let cfgs = seen_cfgs.lock().unwrap();
        assert!(cfgs.iter().all(|c| {
            c.pg_schema == "cfg_ns"
                && c.statement_cache_capacity == 0
                && c.max_connections == 12
                && !c.listen_enabled
        }));
        assert_eq!(
            cfgs.iter()
                .find(|c| c.scope == "cfg_default")
                .unwrap()
                .catchup_poll_interval,
            Some(Duration::from_millis(140))
        );
        assert_eq!(
            cfgs.iter()
                .find(|c| c.scope == "tenant-alpha")
                .unwrap()
                .catchup_poll_interval,
            Some(Duration::from_millis(90))
        );
    }
    srv.abort();

    // When `IMP_TEST_POSTGRES_URL` is set, also prove `run_plugin_io_with_config_and_env` opens a
    // live PostgreSQL `[store.postgres]` config with zero `IMP_POSTGRES_URL` env and isolates scopes.
    if let Some(live_url) = std::env::var("IMP_TEST_POSTGRES_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| impromptu_postgres_store::HAS_POSTGRES_CLIENT && !s.is_empty())
    {
        let live_cfg_path = tmp.path().join("live_config.toml");
        std::fs::write(
            &live_cfg_path,
            format!(
                "[store]\nbackend = \"postgres_store\"\n\n[store.postgres]\ndatabase = {live_url:?}\nschema = \"cfg_rpc_live\"\nscope = \"cfg_live_default\"\nstatement_cache_capacity = 0\nmax_connections = 4\n"
            ),
        )
        .unwrap();
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let (cr, cw) = tokio::io::split(client_io);
        let cfg_clone = live_cfg_path.clone();
        let live_srv = tokio::spawn(async move {
            let _ =
                run_plugin_io_with_config_and_env(Some(&cfg_clone), &BTreeMap::new(), sr, sw).await;
        });
        let mut lines = BufReader::new(cr).lines();
        let mut cw = cw;
        let send_rpc = |id: u64, method: &str, params: Value| {
            format!(
                "{}\n",
                serde_json::to_string(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "method": method,
                    "params": params,
                }))
                .unwrap()
            )
        };
        cw.write_all(
            send_rpc(
                1,
                "store/open",
                json!({"target": "default", "scope": "live-s1"}),
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let r1: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let sid1 = r1["result"]["store_id"].as_str().unwrap().to_string();
        assert!(r1["result"]["path"]
            .as_str()
            .unwrap()
            .contains("schema=cfg_rpc_live&scope=live-s1"));

        cw.write_all(
            send_rpc(
                2,
                "store/open",
                json!({"target": "default", "scope": "live-s2"}),
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        let r2: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let sid2 = r2["result"]["store_id"].as_str().unwrap().to_string();
        assert_ne!(sid1, sid2);
        assert!(r2["result"]["path"]
            .as_str()
            .unwrap()
            .contains("schema=cfg_rpc_live&scope=live-s2"));
        drop(cw);
        let _ = tokio::time::timeout(Duration::from_secs(2), live_srv).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tx_pooled_writer_without_listen_still_emits_pg_notify_to_wake_listen_peer() {
    let driver = Arc::new(FakePgDriver::new());
    let reader_cfg = PostgresConfig::parse("postgres://localhost/imp?scope=tx_wake&poll_ms=0")
        .unwrap()
        .with_listen_enabled(true);
    let writer_cfg =
        PostgresConfig::parse("postgres://localhost/imp?scope=tx_wake&listen=false").unwrap();
    assert!(!writer_cfg.listen_enabled);

    let reader = Arc::new(PostgresBackend::from_driver(driver.clone(), reader_cfg).unwrap());
    let writer = Store::from_backend(Arc::new(
        PostgresBackend::from_driver(driver, writer_cfg).unwrap(),
    ));
    let mut sub = reader.subscribe_all();
    assert!(
        wait_until(Duration::from_secs(2), || reader.listen_stats().connected).await,
        "reader LISTEN did not connect"
    );

    tokio::task::spawn_blocking(move || {
        writer
            .node_put(
                &Caller::new("human:tx-writer"),
                NodePutReq {
                    id: Some("wake-from-tx-pooler".into()),
                    tags: vec!["ping".into()],
                    body: json!({"pooled": true}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
    })
    .await
    .unwrap();

    // `poll_ms = 0` disables polling completely — delivery proves `pg_notify` fired on commit.
    let note = tokio::time::timeout(Duration::from_secs(2), sub.recv())
        .await
        .expect("LISTEN peer must receive NOTIFY from listen=false writer")
        .expect("subscription open");
    assert_eq!(note.head_seq, 1);
    assert!(reader.listen_stats().notifications_received >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_store_server_wires_store_init_fn_and_redacts_errors() {
    use impromptu_postgres_store::{
        PostgresStoreOpener, PostgresStoreOptions,
    };
    use impromptu_store::rpc_server::StoreInitFn;
    use impromptu_store::{NodeKind, NodeSchema};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicUsize;

    let tmp = tempfile::tempdir().unwrap();
    let cfg_path = tmp.path().join("operator.toml");
    std::fs::write(&cfg_path, "[store]\nbackend = \"postgres\"\n").unwrap();

    let init_calls = Arc::new(AtomicUsize::new(0));
    let seen_cfg = Arc::new(std::sync::Mutex::new(Vec::<Option<PathBuf>>::new()));
    let calls_c = Arc::clone(&init_calls);
    let seen_c = Arc::clone(&seen_cfg);
    let init: StoreInitFn = Arc::new(move |store, cp| {
        calls_c.fetch_add(1, Ordering::SeqCst);
        seen_c.lock().unwrap().push(cp.map(PathBuf::from));
        store.register_node_schema(NodeSchema::new(NodeKind::new("allowed").unwrap()))?;
        store.set_enforce_registered_schemas(true)?;
        Ok(())
    });

    let driver = Arc::new(FakePgDriver::new());
    let drv_c = Arc::clone(&driver);
    let opts = PostgresStoreOptions::default().with_config_path(Some(cfg_path.clone()));
    let opener = PostgresStoreOpener::with_factory(
        opts,
        Arc::new(move |cfg| {
            if cfg.scope == "boom" {
                return Err("dial failed: postgres://u:leakpw@db.example.com:5432/app".into());
            }
            PostgresBackend::from_driver(drv_c.clone(), cfg)
                .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
        }),
    );
    let srv_opener: Arc<dyn StoreServerOpener> = Arc::new(BackendStoreServerOpener::new(opener));
    let srv_env = BTreeMap::from([(
        "IMP_CONFIG_PATH".to_string(),
        cfg_path.to_string_lossy().into_owned(),
    )]);

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let srv = tokio::spawn(async move {
        let _ = impromptu_store::run_io_store_server_with_env_and_init(
            PLUGIN_NAME,
            Some("0.1.0"),
            srv_opener,
            &srv_env,
            Some(init),
            sr,
            sw,
        )
        .await;
    });
    let (cr, mut cw) = tokio::io::split(client_io);
    let mut reader = BufReader::new(cr);
    async fn rpc(
        cw: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        reader: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        id: u64,
        method: &str,
        params: Value,
    ) -> Value {
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        cw.write_all(format!("{req}\n").as_bytes()).await.unwrap();
        cw.flush().await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        serde_json::from_str(&line).expect("json-rpc response")
    }

    let hello = rpc(
        &mut cw,
        &mut reader,
        1,
        "plugin/hello",
        json!({"rpc_version": CORE_PLUGIN_RPC_VERSION, "capabilities": []}),
    )
    .await;
    assert_eq!(hello["result"]["name"], PLUGIN_NAME);

    let dsn = "postgres://alice:openpw@db.example.com:5432/app?scope=s1";
    let open1 = rpc(
        &mut cw,
        &mut reader,
        2,
        "store/open",
        json!({"target": dsn}),
    )
    .await;
    let sid = open1["result"]["store_id"].as_str().unwrap().to_string();
    let path = open1["result"]["path"].as_str().unwrap();
    assert!(
        !path.contains("openpw") && path.contains("alice:<redacted>@"),
        "{path}"
    );

    // Re-opening the same tenant shares hooks and does not re-run StoreInitFn.
    let open2 = rpc(
        &mut cw,
        &mut reader,
        3,
        "store/open",
        json!({"target": dsn}),
    )
    .await;
    assert!(open2["result"]["store_id"].is_string());
    assert_eq!(init_calls.load(Ordering::SeqCst), 1);
    assert_eq!(*seen_cfg.lock().unwrap(), vec![Some(cfg_path)]);

    // Strict schema registered by StoreInitFn accepts `allowed` and rejects unregistered kinds.
    let ok_commit = rpc(
        &mut cw,
        &mut reader,
        4,
        "store/commit",
        json!({
            "store_id": sid,
            "ops": [{"PutNode": {"id": "a1", "tags": ["allowed"], "owner": "human:owner", "body": {}}}]
        }),
    )
    .await;
    assert!(ok_commit.get("error").is_none(), "{ok_commit}");

    let bad_commit = rpc(
        &mut cw,
        &mut reader,
        5,
        "store/commit",
        json!({
            "store_id": sid,
            "ops": [{"PutNode": {"id": "b1", "tags": ["unknown_kind"], "owner": "human:owner", "body": {}}}]
        }),
    )
    .await;
    assert!(
        bad_commit.get("error").is_some(),
        "expected strict schema rejection: {bad_commit}"
    );

    // Factory errors scrub embedded URI passwords.
    let boom = rpc(
        &mut cw,
        &mut reader,
        6,
        "store/open",
        json!({"target": "postgres://u:leakpw@db.example.com:5432/app?scope=boom"}),
    )
    .await;
    let boom_msg = boom["error"]["message"].as_str().unwrap();
    assert!(
        !boom_msg.contains("leakpw") && boom_msg.contains("u:<redacted>@"),
        "{boom_msg}"
    );

    drop(cw);
    drop(reader);
    let _ = tokio::time::timeout(Duration::from_secs(2), srv).await;
}

#[cfg(feature = "postgres-client")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn live_postgres_statement_cache_zero_registers_zero_named_prepared_statements() {
    use impromptu_postgres_store::{PgDriver, PgValue, TokioPostgresDriver};
    use impromptu_store::{ColSpec, ColType, SqlVal, TableSpec};

    let Some((_, seed)) = open_live_store_if_configured("stmt_cache_zero") else {
        return;
    };
    // Pin `max_connections = 1` so every query/execute/transaction and the final
    // `pg_prepared_statements` inspection run on the exact same PostgreSQL backend session.
    let uncached_cfg = seed
        .config()
        .clone()
        .with_scope("stmt_zero_session")
        .unwrap()
        .with_statement_cache_capacity(0)
        .unwrap()
        .with_max_connections(1)
        .unwrap()
        .with_listen_enabled(false);
    let uncached_driver = Arc::new(TokioPostgresDriver::new(uncached_cfg.clone()).unwrap());
    let uncached_backend =
        Arc::new(PostgresBackend::from_driver(uncached_driver.clone(), uncached_cfg).unwrap());
    let _keep_pool_open = uncached_backend.clone();
    let uncached_backend_for_ops = uncached_backend.clone();
    let uncached_store = Store::from_backend(uncached_backend);

    // Exercise every PgValue type (Bool, Int64, Float64, Text, Bytes, Jsonb, TextArray + typed NULLs).
    tokio::task::spawn_blocking(move || {
        let caller = Caller::new("human:pooler");
        uncached_store
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("p-1".into()),
                    tags: vec!["a".into(), "b".into()],
                    body: json!({"k": "v"}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        let spec = TableSpec {
            name: "typed_pooler_rows".into(),
            primary_key: "id".into(),
            columns: vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::nullable("flag", ColType::Bool),
                ColSpec::nullable("cnt", ColType::Int),
                ColSpec::nullable("ratio", ColType::Real),
                ColSpec::nullable("raw", ColType::Blob),
                ColSpec::nullable("doc", ColType::Json),
            ],
            indexes: vec![],
            versioned: true,
        };
        uncached_backend_for_ops.ensure_table_spec(&spec).unwrap();
        uncached_backend_for_ops
            .commit(
                &[Precondition::TableVersion {
                    table: spec.name.clone(),
                    pk: SqlVal::Text("full".into()),
                    expected: 0,
                }],
                &[CommitOp::TablePut {
                    table: spec.name.clone(),
                    pk: SqlVal::Text("full".into()),
                    values: BTreeMap::from([
                        ("flag".into(), SqlVal::Bool(true)),
                        ("cnt".into(), SqlVal::Int(42)),
                        ("ratio".into(), SqlVal::Real(3.25)),
                        ("raw".into(), SqlVal::Blob(vec![1, 2, 3])),
                        ("doc".into(), SqlVal::Json(json!({"nested": [1, 2]}))),
                    ]),
                    actor: caller.principal.clone(),
                    silent: false,
                }],
            )
            .unwrap();
        uncached_backend_for_ops
            .commit(
                &[Precondition::TableVersion {
                    table: spec.name.clone(),
                    pk: SqlVal::Text("nulls".into()),
                    expected: 0,
                }],
                &[CommitOp::TablePut {
                    table: spec.name.clone(),
                    pk: SqlVal::Text("nulls".into()),
                    values: BTreeMap::new(),
                    actor: caller.principal.clone(),
                    silent: false,
                }],
            )
            .unwrap();
        let full_row = match uncached_backend_for_ops
            .read(impromptu_store::StoreRead::TableGet {
                table: spec.name.clone(),
                pk: SqlVal::Text("full".into()),
            })
            .unwrap()
        {
            impromptu_store::StoreReadResult::TableRow(Some(r)) => r,
            other => panic!("expected full row, got {other:?}"),
        };
        assert_eq!(full_row.columns.get("cnt"), Some(&SqlVal::Int(42)));
        assert_eq!(full_row.columns.get("flag"), Some(&SqlVal::Bool(true)));
        assert_eq!(
            full_row.columns.get("raw"),
            Some(&SqlVal::Blob(vec![1, 2, 3]))
        );
        let null_row = match uncached_backend_for_ops
            .read(impromptu_store::StoreRead::TableGet {
                table: spec.name.clone(),
                pk: SqlVal::Text("nulls".into()),
            })
            .unwrap()
        {
            impromptu_store::StoreReadResult::TableRow(Some(r)) => r,
            other => panic!("expected nulls row, got {other:?}"),
        };
        assert_eq!(null_row.columns.get("doc"), Some(&SqlVal::Null));
        assert_eq!(null_row.columns.get("raw"), Some(&SqlVal::Null));
        uncached_store
            .file_write("pooler/b.bin", b"bytes", true)
            .unwrap();
        assert_eq!(
            uncached_store.file_read("pooler/b.bin").unwrap(),
            Some(b"bytes".to_vec())
        );
    })
    .await
    .unwrap();

    let prepared_rows = uncached_driver
        .query("SELECT COUNT(*) FROM pg_prepared_statements", &[])
        .await
        .unwrap();
    let prepared_count = prepared_rows[0].get_i64(0).unwrap();
    assert_eq!(
        prepared_count, 0,
        "statement_cache_capacity=0 must register zero named prepared statements (got {prepared_count})"
    );
    assert_eq!(uncached_driver.statement_cache_stats().hits, 0);
    uncached_driver.close().await;

    // Discriminating control: `statement_cache_capacity = 8` on a 1-connection pool registers
    // named prepared statements and records cache hits on repeated queries.
    let cached_cfg = seed
        .config()
        .clone()
        .with_scope("stmt_cached_session")
        .unwrap()
        .with_statement_cache_capacity(8)
        .unwrap()
        .with_max_connections(1)
        .unwrap()
        .with_listen_enabled(false);
    let cached_driver = TokioPostgresDriver::new(cached_cfg).unwrap();
    for i in 0..3 {
        let r = cached_driver
            .query("SELECT $1::BIGINT + 1", &[PgValue::int64(i)])
            .await
            .unwrap();
        assert_eq!(r[0].get_i64(0).unwrap(), i + 1);
    }
    let cached_prepared = cached_driver
        .query("SELECT COUNT(*) FROM pg_prepared_statements", &[])
        .await
        .unwrap()[0]
        .get_i64(0)
        .unwrap();
    assert!(
        cached_prepared >= 1,
        "expected cached driver to hold >= 1 named prepared statement, got {cached_prepared}"
    );
    assert_eq!(cached_driver.statement_cache_stats().hits, 2);
    cached_driver.close().await;
}

async fn put_node_blocking(backend: Arc<dyn StoreBackend>, id: &str, tags: &[&str], body: Value) {
    let id = id.to_string();
    let tags: Vec<String> = tags.iter().map(|t| (*t).to_string()).collect();
    tokio::task::spawn_blocking(move || {
        Store::from_backend(backend)
            .node_put(
                &Caller::new("agent:writer"),
                NodePutReq {
                    id: Some(id),
                    tags,
                    body,
                    expected_version: Some(0),
                },
            )
            .unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listen_backoff_polls_default_250ms_honors_explicit_poll_ms_and_skips_idle() {
    // 1. Default poll_ms + blocked LISTEN (30s backoff) catches up in < 1s, skips polling when
    //    subscribers drop to 0, and cancels immediately on shutdown.
    let drv1 = Arc::new(FakePgDriver::new());
    drv1.fail_next_listener_connects(10);
    let cfg1 = PostgresConfig::parse("postgres://imp@localhost:5432/app?scope=bo_default")
        .unwrap()
        .with_listen_reconnect_backoff(Duration::from_secs(30), Duration::from_secs(30))
        .unwrap();
    let reader1 = Arc::new(PostgresBackend::from_driver(drv1.clone(), cfg1.clone()).unwrap());
    let writer1: Arc<dyn StoreBackend> =
        Arc::new(PostgresBackend::from_driver(drv1.clone(), cfg1).unwrap());
    let mut sub1 = reader1.subscribe_all();
    assert!(
        wait_until(Duration::from_secs(2), || drv1
            .listener_connects
            .load(Ordering::SeqCst)
            >= 1)
        .await,
        "expected initial blocked LISTEN attempt"
    );
    assert!(!reader1.listen_stats().connected);

    put_node_blocking(writer1.clone(), "bo-1", &["post"], json!({"n": 1})).await;
    let note1 = tokio::time::timeout(Duration::from_secs(1), sub1.recv())
        .await
        .expect("default poll_ms must catch up in < 1s during 30s LISTEN backoff")
        .expect("sub open");
    assert_eq!(note1.head_seq, 1);
    assert!(!reader1.listen_stats().connected);

    // Dropping the last subscriber stops backoff polling (0 polls over 450ms).
    drop(sub1);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let idle_before = drv1.event_query_count("public", "bo_default");
    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(
        drv1.event_query_count("public", "bo_default"),
        idle_before,
        "backoff loop must skip polling when hub has 0 subscribers"
    );

    // Cancel & drop return immediately instead of waiting for the 30s backoff timer.
    let _sub1_again = reader1.subscribe_all();
    let t0 = Instant::now();
    reader1.cancel_reconnect();
    tokio::task::spawn_blocking(move || drop(reader1))
        .await
        .unwrap();
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "shutdown during 30s backoff took {:?}",
        t0.elapsed()
    );

    // 2. Transition from connected (5s safety-net poll) into 30s backoff immediately switches to
    //    250ms backoff polling.
    let drv2 = Arc::new(FakePgDriver::new());
    let cfg2 = PostgresConfig::parse("postgres://imp@localhost:5432/app?scope=bo_drop")
        .unwrap()
        .with_listen_reconnect_backoff(Duration::from_secs(30), Duration::from_secs(30))
        .unwrap();
    let reader2 = Arc::new(PostgresBackend::from_driver(drv2.clone(), cfg2.clone()).unwrap());
    let writer2: Arc<dyn StoreBackend> =
        Arc::new(PostgresBackend::from_driver(drv2.clone(), cfg2).unwrap());
    let mut sub2 = reader2.subscribe_all();
    assert!(wait_until(Duration::from_secs(2), || reader2.listen_stats().connected).await);
    drv2.fail_next_listener_connects(10);
    assert_eq!(drv2.drop_all_listeners(), 1);
    assert!(wait_until(Duration::from_secs(2), || !reader2.listen_stats().connected).await);
    put_node_blocking(writer2, "bo-2", &["post"], json!({"n": 2})).await;
    let note2 = tokio::time::timeout(Duration::from_secs(1), sub2.recv())
        .await
        .expect("post-drop backoff must switch from 5s to 250ms poll and catch up in < 1s")
        .expect("sub open");
    assert_eq!(note2.head_seq, 1);
    assert!(!reader2.listen_stats().connected);

    // 3. Explicit poll_ms = 0 (disabled), 5_000 (matches default value), and 60_000 are all honored
    //    during 30s backoff (0 polls within 450ms).
    for (scope, poll_ms) in [("bo_zero", 0u64), ("bo_5k", 5_000), ("bo_60k", 60_000)] {
        let drv = Arc::new(FakePgDriver::new());
        drv.fail_next_listener_connects(10);
        let cfg = PostgresConfig::parse(&format!(
            "postgres://imp@localhost:5432/app?scope={scope}&poll_ms={poll_ms}"
        ))
        .unwrap()
        .with_listen_reconnect_backoff(Duration::from_secs(30), Duration::from_secs(30))
        .unwrap();
        let reader = Arc::new(PostgresBackend::from_driver(drv.clone(), cfg.clone()).unwrap());
        let writer: Arc<dyn StoreBackend> =
            Arc::new(PostgresBackend::from_driver(drv.clone(), cfg).unwrap());
        let mut sub = reader.subscribe_all();
        assert!(
            wait_until(Duration::from_secs(2), || drv
                .listener_connects
                .load(Ordering::SeqCst)
                >= 1)
            .await
        );
        put_node_blocking(writer, "no-poll", &["post"], json!({})).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(450), sub.recv())
                .await
                .is_err(),
            "explicit poll_ms={poll_ms} must not poll at 250ms during backoff"
        );
        assert_eq!(
            drv.event_query_count("public", scope),
            0,
            "explicit poll_ms={poll_ms} expected 0 backoff polls"
        );
    }

    // 4. Zero subscribers from the start of backoff produces 0 polls.
    let drv_idle = Arc::new(FakePgDriver::new());
    drv_idle.fail_next_listener_connects(10);
    let cfg_idle = PostgresConfig::parse("postgres://imp@localhost:5432/app?scope=bo_idle")
        .unwrap()
        .with_listen_reconnect_backoff(Duration::from_secs(30), Duration::from_secs(30))
        .unwrap();
    let reader_idle = Arc::new(PostgresBackend::from_driver(drv_idle.clone(), cfg_idle).unwrap());
    let sub_idle = reader_idle.subscribe_all();
    drop(sub_idle);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(drv_idle.event_query_count("public", "bo_idle"), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listen_compaction_gap_and_one_mib_notify_payload_bound() {
    use impromptu_postgres_store::NotifyPayload;
    use impromptu_store::WatchFilter;

    // NotifyPayload rejects payloads >= PostgreSQL's 8,000-byte limit.
    assert!(
        NotifyPayload::encode(&"x".repeat(8_000), 1).is_err(),
        "NotifyPayload::encode must fail closed at >= 8,000 bytes"
    );

    let driver = Arc::new(FakePgDriver::new());
    driver.fail_next_listener_connects(10);
    let cfg = PostgresConfig::parse("postgres://imp@localhost:5432/app?scope=compact&poll_ms=0")
        .unwrap()
        .with_listen_reconnect_backoff(Duration::from_secs(30), Duration::from_secs(30))
        .unwrap();
    let reader = Arc::new(PostgresBackend::from_driver(driver.clone(), cfg.clone()).unwrap());
    let writer = Arc::new(PostgresBackend::from_driver(driver.clone(), cfg).unwrap());

    let mut sub_all = reader.subscribe_all();
    let mut sub_handle = reader.subscribe(&[Handle::Node("pruned-1".into())]);
    let mut sub_wf = reader.subscribe_filtered(
        None,
        &WatchFilter::default().with_include_tags(["only-pruned"]),
    );

    // 1. Full compaction gap: seq 1..=3 committed and pruned with zero remaining event rows.
    let w = writer.clone();
    tokio::task::spawn_blocking(move || {
        w.commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("pruned-1".into()),
                    tags: vec!["only-pruned".into()],
                    owner: "agent:w".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("pruned-2".into()),
                    tags: vec!["other".into()],
                    owner: "agent:w".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("pruned-3".into()),
                    tags: vec!["other".into()],
                    owner: "agent:w".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
        assert_eq!(w.prune_events_through(3).unwrap(), 3);
    })
    .await
    .unwrap();

    let r = reader.clone();
    let caught = tokio::task::spawn_blocking(move || r.catchup_notifications().unwrap())
        .await
        .unwrap();
    assert_eq!(caught, 3, "catchup must advance to events_floor_seq=3");
    assert_eq!(reader.listen_stats().notified_seq, 3);
    for (name, sub) in [
        ("all", &mut sub_all),
        ("handle", &mut sub_handle),
        ("watch_filter", &mut sub_wf),
    ] {
        let n = tokio::time::timeout(Duration::from_secs(1), sub.recv())
            .await
            .unwrap_or_else(|_| panic!("{name} subscriber must wake on compaction gap"))
            .unwrap();
        assert_eq!(n.head_seq, 3, "{name} head_seq");
    }
    // Idempotent repeat catchup emits no duplicate wake.
    let r = reader.clone();
    assert_eq!(
        tokio::task::spawn_blocking(move || r.catchup_notifications().unwrap())
            .await
            .unwrap(),
        3
    );
    assert!(sub_all.try_recv().is_none());

    // 2. Partial compaction gap: seq 4 pruned while seq 5 remains (filtered watcher must still wake).
    let w = writer.clone();
    tokio::task::spawn_blocking(move || {
        w.commit(
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("pruned-4".into()),
                    tags: vec!["only-pruned".into()],
                    owner: "agent:w".into(),
                    body: json!({}),
                },
                CommitOp::PutNode {
                    id: Some("kept-5".into()),
                    tags: vec!["other".into()],
                    owner: "agent:w".into(),
                    body: json!({}),
                },
            ],
        )
        .unwrap();
        assert_eq!(w.prune_events_through(4).unwrap(), 1);
    })
    .await
    .unwrap();

    let r = reader.clone();
    assert_eq!(
        tokio::task::spawn_blocking(move || r.catchup_notifications().unwrap())
            .await
            .unwrap(),
        5
    );
    assert_eq!(reader.listen_stats().notified_seq, 5);
    let n_all = sub_all.try_recv().expect("sub_all wakes on kept-5");
    assert_eq!(n_all.head_seq, 5);
    assert!(n_all
        .matched_handles
        .contains(&Handle::Node("kept-5".into())));
    let n_wf = sub_wf
        .try_recv()
        .expect("filtered subscriber must wake across partial compaction gap");
    assert_eq!(n_wf.head_seq, 5);
    let n_h = sub_handle
        .try_recv()
        .expect("handle subscriber must wake across partial compaction gap");
    assert_eq!(n_h.head_seq, 5);

    // 3. 1 MiB commit batch keeps pg_notify strictly `{ scope, seq }` and < 8,000 bytes (INV-TOPO-11).
    let big_payload = "a".repeat(1024 * 1024);
    let before_notes = driver.recorded_notifications().len();
    let w = writer.clone();
    tokio::task::spawn_blocking(move || {
        w.commit(
            &[],
            &[CommitOp::PutNode {
                id: Some("big-1mib".into()),
                tags: vec!["bulk".into()],
                owner: "agent:w".into(),
                body: json!({"blob": big_payload}),
            }],
        )
        .unwrap();
    })
    .await
    .unwrap();
    let notes = driver.recorded_notifications();
    assert_eq!(notes.len(), before_notes + 1);
    let last = notes.last().unwrap();
    assert!(
        last.payload.len() < 8_000,
        "pg_notify payload must be < 8 KB (got {})",
        last.payload.len()
    );
    assert_eq!(
        NotifyPayload::decode(&last.payload),
        Some(NotifyPayload {
            scope: "compact".into(),
            seq: 6,
        })
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn listen_mux_with_scope_opener_oop_and_isolation() {
    use impromptu_postgres_store::{
        run_io_pg_driver_server, OopPgDriver, PgDriver, PostgresStoreOpener, PostgresStoreOptions,
        DEFAULT_NOTIFY_CHANNEL,
    };

    // Part A: `with_scope` shares 1 LISTEN socket, dispatches by scope, handles malformed NOTIFY,
    // tracks ListenStats accurately, and survives cancel/drop/reconnect until the last scope drops.
    let drv = Arc::new(FakePgDriver::new());
    let cfg_a = PostgresConfig::parse("postgres://imp:pw@localhost:5432/app?scope=a&poll_ms=0")
        .unwrap()
        .with_listen_reconnect_backoff(Duration::from_millis(20), Duration::from_millis(60))
        .unwrap();
    let a = Arc::new(PostgresBackend::from_driver(drv.clone(), cfg_a.clone()).unwrap());
    let b = Arc::new(a.with_scope("b").unwrap());
    let c = Arc::new(a.with_scope("c").unwrap());
    let w_a: Arc<dyn StoreBackend> =
        Arc::new(PostgresBackend::from_driver(drv.clone(), cfg_a.clone()).unwrap());
    let w_b: Arc<dyn StoreBackend> = Arc::new(
        PostgresBackend::from_driver(drv.clone(), cfg_a.clone().with_scope("b").unwrap()).unwrap(),
    );
    let w_c: Arc<dyn StoreBackend> = Arc::new(
        PostgresBackend::from_driver(drv.clone(), cfg_a.with_scope("c").unwrap()).unwrap(),
    );

    let mut sub_a = a.subscribe_all();
    let mut sub_b = b.subscribe_all();
    let mut sub_c = c.subscribe_all();
    assert!(
        wait_until(Duration::from_secs(2), || {
            a.listen_stats().connected
                && b.listen_stats().connected
                && c.listen_stats().connected
                && drv.event_query_count("public", "a") >= 1
                && drv.event_query_count("public", "b") >= 1
                && drv.event_query_count("public", "c") >= 1
        })
        .await,
        "all 3 multiplexed scopes must connect and run initial catchup"
    );
    assert_eq!(drv.listener_connects.load(Ordering::SeqCst), 1);
    assert_eq!(drv.active_listener_count(), 1);
    assert_eq!(a.listen_stats().connects, 1);
    assert_eq!(b.listen_stats().connects, 1);
    assert_eq!(c.listen_stats().connects, 1);

    let b_q0 = drv.event_query_count("public", "b");
    let c_q0 = drv.event_query_count("public", "c");
    put_node_blocking(w_a, "a-1", &["m"], json!({})).await;
    let na = tokio::time::timeout(Duration::from_secs(2), sub_a.recv())
        .await
        .expect("scope a receives NOTIFY")
        .unwrap();
    assert_eq!(na.head_seq, 1);
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(
        drv.event_query_count("public", "b"),
        b_q0,
        "NOTIFY for a must not poll b"
    );
    assert_eq!(
        drv.event_query_count("public", "c"),
        c_q0,
        "NOTIFY for a must not poll c"
    );
    assert_eq!(a.listen_stats().notifications_received, 1);
    assert_eq!(b.listen_stats().notifications_received, 0);
    assert_eq!(c.listen_stats().notifications_received, 0);

    // Malformed/manual NOTIFY wakes all attached scopes conservatively.
    let a_q1 = drv.event_query_count("public", "a");
    drv.send_raw_notify(DEFAULT_NOTIFY_CHANNEL, "manual-not-json");
    assert!(
        wait_until(Duration::from_secs(2), || {
            drv.event_query_count("public", "a") > a_q1
                && drv.event_query_count("public", "b") > b_q0
                && drv.event_query_count("public", "c") > c_q0
        })
        .await,
        "malformed NOTIFY must trigger catchup on all attached scopes"
    );
    assert_eq!(a.listen_stats().notifications_received, 2);
    assert_eq!(b.listen_stats().notifications_received, 1);
    assert_eq!(c.listen_stats().notifications_received, 1);

    // Cancelling `a` leaves `b` and `c` live on the same socket.
    a.cancel_reconnect();
    assert!(!a.listen_stats().connected);
    assert_eq!(a.listen_stats().connects, 1);
    assert!(b.listen_stats().connected);
    assert_eq!(drv.active_listener_count(), 1);
    put_node_blocking(w_b, "b-1", &["m"], json!({})).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), sub_b.recv())
            .await
            .expect("scope b stays live after a cancels")
            .unwrap()
            .head_seq,
        1
    );

    // Dropping `b` leaves `c` live; reconnect restores `c` and catches up missed commit.
    drop(sub_b);
    drop(b);
    assert_eq!(drv.active_listener_count(), 1);
    assert_eq!(drv.drop_all_listeners(), 1);
    put_node_blocking(w_c, "c-1", &["m"], json!({})).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), sub_c.recv())
            .await
            .expect("scope c catches up after shared reconnect")
            .unwrap()
            .head_seq,
        1
    );
    assert_eq!(drv.listener_connects.load(Ordering::SeqCst), 2);
    assert_eq!(c.listen_stats().reconnects, 1);
    assert!(c.listen_stats().connected);

    // Dropping the last attached scope `c` stops the shared listener even while cancelled `a` lives.
    drop(sub_c);
    drop(c);
    assert!(
        wait_until(Duration::from_secs(2), || drv.active_listener_count() == 0).await,
        "shared listener must stop once last attached scope drops"
    );
    drop(sub_a);
    drop(a);

    // Part B: `PostgresStoreOpener` with independent close-enforced pools (`fork_pool`), mixed
    // `poll_ms` (default vs 0 vs 60_000), two `pg_schema`s sharing scope `a`, and `direct_url`.
    let base_drv = Arc::new(FakePgDriver::new());
    let pools = Arc::new(std::sync::Mutex::new(Vec::<Arc<FakePgDriver>>::new()));
    let bd = Arc::clone(&base_drv);
    let pc = Arc::clone(&pools);
    let opener = PostgresStoreOpener::with_factory(
        PostgresStoreOptions::default(),
        Arc::new(move |cfg| {
            let cfg = cfg
                .with_listen_reconnect_backoff(Duration::from_millis(20), Duration::from_millis(60))
                .unwrap();
            let pool = Arc::new(bd.fork_pool());
            pc.lock().unwrap().push(Arc::clone(&pool));
            PostgresBackend::from_driver(pool, cfg).map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
        }),
    );
    let open_uri = |op: &PostgresStoreOpener, uri: &str| {
        op.open_backend(&StoreOpenParams {
            target: uri.into(),
            ..Default::default()
        })
        .unwrap()
    };
    let op_a = open_uri(&opener, "postgres://u:pw@db.local:5432/app?scope=a");
    let op_b = open_uri(
        &opener,
        "postgres://u:pw@db.local:5432/app?scope=b&poll_ms=0",
    );
    let op_s2_a = open_uri(
        &opener,
        "postgres://u:pw@db.local:5432/app?schema=s2&scope=a&poll_ms=60000",
    );
    let op_direct = open_uri(
        &opener,
        "postgres://u:pw@pooler.local:6543/app?scope=d&poll_ms=0\
         &direct_url=postgres%3A%2F%2Fu%3Apw%40db.local%3A5432%2Fapp",
    );
    let pool_a = Arc::clone(&pools.lock().unwrap()[0]);

    let mut s_a = op_a.backend.subscribe_all();
    let mut s_b = op_b.backend.subscribe_all();
    let mut s_s2_a = op_s2_a.backend.subscribe_all();
    let _s_d = op_direct.backend.subscribe_all();
    assert!(
        wait_until(Duration::from_secs(2), || {
            base_drv.active_listener_count() >= 1
                && base_drv.event_query_count("public", "a") >= 1
                && base_drv.event_query_count("public", "b") >= 1
                && base_drv.event_query_count("s2", "a") >= 1
                && base_drv.event_query_count("public", "d") >= 1
        })
        .await
    );
    assert_eq!(base_drv.listener_connects.load(Ordering::SeqCst), 1);
    assert_eq!(base_drv.active_listener_count(), 1);

    let ext_writer = |uri: &str| -> Arc<dyn StoreBackend> {
        Arc::new(
            PostgresBackend::from_driver(base_drv.clone(), PostgresConfig::parse(uri).unwrap())
                .unwrap(),
        )
    };
    let b_before = base_drv.event_query_count("public", "b");
    let s2_before = base_drv.event_query_count("s2", "a");
    put_node_blocking(
        ext_writer("postgres://u:pw@db.local:5432/app?scope=a"),
        "pub-a1",
        &["m"],
        json!({}),
    )
    .await;
    let np = tokio::time::timeout(Duration::from_secs(2), s_a.recv())
        .await
        .expect("public.a wakes")
        .unwrap();
    assert!(np.matched_handles.contains(&Handle::Node("pub-a1".into())));
    assert!(
        wait_until(Duration::from_secs(2), || base_drv
            .event_query_count("s2", "a")
            > s2_before)
        .await,
        "s2 sharing scope a must catch up against its own schema"
    );
    assert!(
        s_s2_a.try_recv().is_none(),
        "s2 must not see public's event"
    );
    assert_eq!(base_drv.event_query_count("public", "b"), b_before);

    put_node_blocking(
        ext_writer("postgres://u:pw@db.local:5432/app?schema=s2&scope=a"),
        "s2-a1",
        &["m"],
        json!({}),
    )
    .await;
    let ns2 = tokio::time::timeout(Duration::from_secs(2), s_s2_a.recv())
        .await
        .expect("s2.a wakes on its own schema commit")
        .unwrap();
    assert!(ns2.matched_handles.contains(&Handle::Node("s2-a1".into())));
    assert!(s_a.try_recv().is_none());

    // Dropping the first opener handle `op_a` (host pool/runtime) keeps `op_b` live and able to
    // reconnect without opening a second concurrent LISTEN socket.
    drop(s_a);
    tokio::task::spawn_blocking(move || drop(op_a))
        .await
        .unwrap();
    assert_eq!(base_drv.active_listener_count(), 1);
    assert_eq!(base_drv.listener_connects.load(Ordering::SeqCst), 1);
    assert_eq!(pool_a.close_calls.load(Ordering::SeqCst), 0);
    let wb = ext_writer("postgres://u:pw@db.local:5432/app?scope=b");
    put_node_blocking(wb.clone(), "pub-b1", &["m"], json!({})).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), s_b.recv())
            .await
            .expect("b stays live after host scope a drops")
            .unwrap()
            .head_seq,
        1
    );
    assert_eq!(base_drv.drop_all_listeners(), 1);
    put_node_blocking(wb, "pub-b2", &["m"], json!({})).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), s_b.recv())
            .await
            .expect("b reconnects after host scope a dropped")
            .unwrap()
            .head_seq,
        2
    );
    drop(s_b);
    drop(s_s2_a);
    drop(_s_d);
    tokio::task::spawn_blocking(move || {
        drop(op_b);
        drop(op_s2_a);
        drop(op_direct);
    })
    .await
    .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || base_drv.active_listener_count()
            == 0)
        .await
    );
    assert!(
        wait_until(Duration::from_secs(2), || pool_a
            .close_calls
            .load(Ordering::SeqCst)
            == 1)
        .await,
        "host pool must close once after last attached scope drops (got {})",
        pool_a.close_calls.load(Ordering::SeqCst)
    );

    // Part C: Distinct endpoint/port/db/user/password/options/TLS/channel never share a listener.
    let iso_drv = Arc::new(FakePgDriver::new());
    let id_c = Arc::clone(&iso_drv);
    let iso_opener = PostgresStoreOpener::with_factory(
        PostgresStoreOptions::default(),
        Arc::new(move |cfg| {
            PostgresBackend::from_driver(id_c.clone(), cfg)
                .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
        }),
    );
    let variants = [
        "postgres://u1:p1@h1:5432/db1?sslmode=require&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h2:5432/db1?sslmode=require&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5433/db1?sslmode=require&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db2?sslmode=require&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u2:p1@h1:5432/db1?sslmode=require&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p2@h1:5432/db1?sslmode=require&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=require&channel_binding=prefer&notify_channel=ch1&options=endpoint%3Dep-2&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=verify-full&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=require&sslrootcert=%2Fetc%2Fssl%2Fca2.pem&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=require&channel_binding=require&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=require&channel_binding=prefer&notify_channel=ch2&poll_ms=0",
    ];
    let mut held = Vec::new();
    for uri in variants {
        let opened = open_uri(&iso_opener, uri);
        let sub = opened.backend.subscribe_all();
        held.push((opened, sub));
    }
    assert!(
        wait_until(Duration::from_secs(3), || iso_drv.active_listener_count()
            == variants.len())
        .await,
        "expected {} isolated LISTEN sockets, got {}",
        variants.len(),
        iso_drv.active_listener_count()
    );
    assert_eq!(
        iso_drv.listener_connects.load(Ordering::SeqCst),
        variants.len() as u64
    );
    drop(held);

    // Part D: `OopPgDriver` multiplexing across separate in-process duplex drivers in one opener.
    let oop_fake = Arc::new(FakePgDriver::new());
    let io_handle = tokio::runtime::Handle::current();
    let of = Arc::clone(&oop_fake);
    let oop_opener = PostgresStoreOpener::with_factory(
        PostgresStoreOptions::default(),
        Arc::new(move |cfg| {
            let fake_pool = Arc::new(of.fork_pool());
            let cfg_c = cfg.clone();
            let oop = tokio::task::block_in_place(|| {
                io_handle.block_on(async move {
                    let (cio, sio) = tokio::io::duplex(64 * 1024);
                    let (cr, cw) = tokio::io::split(cio);
                    let (sr, sw) = tokio::io::split(sio);
                    tokio::spawn(async move {
                        let _ = run_io_pg_driver_server(sr, sw, move |_| {
                            Ok(Arc::clone(&fake_pool) as Arc<dyn PgDriver>)
                        })
                        .await;
                    });
                    OopPgDriver::connect_io(cr, cw, cfg_c).await
                })
            })?;
            PostgresBackend::from_driver(Arc::new(oop), cfg)
                .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
        }),
    );
    let oop_a = open_uri(
        &oop_opener,
        "postgres://u:pw@oop.local:5432/app?scope=oa&poll_ms=0",
    );
    let oop_b = open_uri(
        &oop_opener,
        "postgres://u:pw@oop.local:5432/app?scope=ob&poll_ms=0",
    );
    let mut os_a = oop_a.backend.subscribe_all();
    let mut os_b = oop_b.backend.subscribe_all();
    assert!(
        wait_until(Duration::from_secs(2), || {
            oop_fake.active_listener_count() >= 1
                && oop_fake.event_query_count("public", "oa") >= 1
                && oop_fake.event_query_count("public", "ob") >= 1
        })
        .await
    );
    assert_eq!(oop_fake.listener_connects.load(Ordering::SeqCst), 1);
    assert_eq!(oop_fake.active_listener_count(), 1);
    let ob_q0 = oop_fake.event_query_count("public", "ob");
    let oop_wa: Arc<dyn StoreBackend> = Arc::new(
        PostgresBackend::from_driver(
            oop_fake.clone(),
            PostgresConfig::parse("postgres://u:pw@oop.local:5432/app?scope=oa").unwrap(),
        )
        .unwrap(),
    );
    let oop_wb: Arc<dyn StoreBackend> = Arc::new(
        PostgresBackend::from_driver(
            oop_fake.clone(),
            PostgresConfig::parse("postgres://u:pw@oop.local:5432/app?scope=ob").unwrap(),
        )
        .unwrap(),
    );
    put_node_blocking(oop_wa, "oa-1", &["m"], json!({})).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), os_a.recv())
            .await
            .expect("oop scope oa wakes")
            .unwrap()
            .head_seq,
        1
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(oop_fake.event_query_count("public", "ob"), ob_q0);
    drop(os_a);
    tokio::task::spawn_blocking(move || drop(oop_a))
        .await
        .unwrap();
    put_node_blocking(oop_wb, "ob-1", &["m"], json!({})).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), os_b.recv())
            .await
            .expect("oop scope ob stays live after oa drops")
            .unwrap()
            .head_seq,
        1
    );
    assert_eq!(oop_fake.listener_connects.load(Ordering::SeqCst), 1);
    drop(os_b);
    tokio::task::spawn_blocking(move || drop(oop_b))
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(2), || oop_fake.active_listener_count()
            == 0)
        .await,
        "oop shared listener must stop after last scope drops"
    );
}

#[cfg(feature = "postgres-client")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_postgres_opener_listen_mux_compaction_and_large_notify_if_configured() {
    use impromptu_postgres_store::{
        NotifyPayload, PgDriver, PgValue, PostgresStoreOpener, PostgresStoreOptions,
        TokioPostgresDriver,
    };

    let Some(raw_url) = std::env::var("IMP_TEST_POSTGRES_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let pid = std::process::id();
    let ch = format!("imp_mux_{pid}");
    let app = format!("imp-mux-{pid}");
    let s1 = format!("imp_mux_s1_{pid}");
    let s2 = format!("imp_mux_s2_{pid}");
    let sep = if raw_url.contains('?') { '&' } else { '?' };
    let uri = |schema: &str, scope: &str, poll_ms: u64| {
        format!(
            "{raw_url}{sep}schema={schema}&scope={scope}&notify_channel={ch}\
             &application_name={app}&poll_ms={poll_ms}"
        )
    };

    let opener = PostgresStoreOpener::new(PostgresStoreOptions::default());
    let open_live = |u: String| {
        opener
            .open_backend(&StoreOpenParams {
                target: u,
                ..Default::default()
            })
            .unwrap()
    };
    let op_a = open_live(uri(&s1, "a", 0));
    let op_b = open_live(uri(&s1, "b", 60_000));
    let op_s2_a = open_live(uri(&s2, "a", 0));

    let mut sub_a = op_a.backend.subscribe_all();
    let mut sub_b = op_b.backend.subscribe_all();
    let mut sub_s2_a = op_s2_a.backend.subscribe_all();

    let probe_cfg = PostgresConfig::parse(&raw_url)
        .unwrap()
        .with_application_name(format!("imp-probe-{pid}"))
        .unwrap();
    let probe = TokioPostgresDriver::new(probe_cfg).unwrap();
    let listen_sql = format!("LISTEN \"{ch}\"");
    let count_listeners = || async {
        probe
            .query(
                "SELECT COUNT(*) FROM pg_stat_activity \
                 WHERE application_name = $1 AND query = $2",
                &[PgValue::text(&app), PgValue::text(&listen_sql)],
            )
            .await
            .unwrap()[0]
            .get_i64(0)
            .unwrap()
    };

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && count_listeners().await < 1 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        count_listeners().await,
        1,
        "PostgresStoreOpener must multiplex 3 scopes/schemas onto 1 live LISTEN session"
    );

    // Observe raw pg_notify payload on a 1 MiB commit batch (INV-TOPO-11).
    let mut raw_listener = probe.listen(&ch).await.unwrap();
    let w_a: Arc<dyn StoreBackend> =
        Arc::new(PostgresBackend::open(PostgresConfig::parse(&uri(&s1, "a", 0)).unwrap()).unwrap());
    put_node_blocking(
        w_a,
        "live-1mib",
        &["bulk"],
        json!({"data": "z".repeat(1024 * 1024)}),
    )
    .await;
    let raw_note = tokio::time::timeout(Duration::from_secs(3), raw_listener.next_notification())
        .await
        .expect("raw NOTIFY received")
        .unwrap();
    assert!(raw_note.payload.len() < 8_000);
    assert_eq!(
        NotifyPayload::decode(&raw_note.payload),
        Some(NotifyPayload {
            scope: "a".into(),
            seq: 1,
        })
    );
    let na = tokio::time::timeout(Duration::from_secs(3), sub_a.recv())
        .await
        .expect("live scope a wakes on 1 MiB commit")
        .unwrap();
    assert_eq!(na.head_seq, 1);
    drop(raw_listener);

    let w_s2: Arc<dyn StoreBackend> =
        Arc::new(PostgresBackend::open(PostgresConfig::parse(&uri(&s2, "a", 0)).unwrap()).unwrap());
    put_node_blocking(w_s2, "live-s2-1", &["m"], json!({})).await;
    let ns2 = tokio::time::timeout(Duration::from_secs(3), sub_s2_a.recv())
        .await
        .expect("live s2.a wakes")
        .unwrap();
    assert!(ns2
        .matched_handles
        .contains(&Handle::Node("live-s2-1".into())));

    // Drop host scope `a`; `b` stays live on the single LISTEN session.
    drop(sub_a);
    tokio::task::spawn_blocking(move || drop(op_a))
        .await
        .unwrap();
    let w_b: Arc<dyn StoreBackend> =
        Arc::new(PostgresBackend::open(PostgresConfig::parse(&uri(&s1, "b", 0)).unwrap()).unwrap());
    put_node_blocking(w_b, "live-b-1", &["m"], json!({})).await;
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), sub_b.recv())
            .await
            .expect("live scope b stays live after a drops")
            .unwrap()
            .head_seq,
        1
    );
    assert_eq!(count_listeners().await, 1);

    drop(sub_b);
    drop(sub_s2_a);
    tokio::task::spawn_blocking(move || {
        drop(op_b);
        drop(op_s2_a);
    })
    .await
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && count_listeners().await > 0 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(count_listeners().await, 0, "live LISTEN session must close");

    // Live compaction-gap check.
    let c_cfg = PostgresConfig::parse(&uri(&s1, "compact_live", 0))
        .unwrap()
        .with_listen_enabled(false);
    let c_reader = Arc::new(PostgresBackend::open(c_cfg.clone()).unwrap());
    let c_writer = Arc::new(PostgresBackend::open(c_cfg).unwrap());
    let mut c_sub = c_reader.subscribe_all();
    put_node_blocking(c_writer.clone(), "cp-1", &["m"], json!({})).await;
    put_node_blocking(c_writer.clone(), "cp-2", &["m"], json!({})).await;
    tokio::task::spawn_blocking(move || assert_eq!(c_writer.prune_events_through(2).unwrap(), 2))
        .await
        .unwrap();
    let cr = c_reader.clone();
    assert_eq!(
        tokio::task::spawn_blocking(move || cr.catchup_notifications().unwrap())
            .await
            .unwrap(),
        2
    );
    assert_eq!(c_sub.try_recv().expect("live compaction wake").head_seq, 2);
    probe.close().await;
}

async fn exercise_two_replica_pg_after_loop(
    backend_a: Arc<PostgresBackend>,
    backend_b: Arc<PostgresBackend>,
    clock: &std::sync::atomic::AtomicI64,
) {
    use impromptu_core::{Event, Func, Output};
    use impromptu_store::{
        sha256_hex_json, CommitError, OpReserveResult, OpStatusKind, AFTER_LOOP_LEASE_KEY,
        EVENT_STORE_COMMIT_AFTER, EVENT_STORE_COMMIT_BEFORE, OP_DEDUPE_LEASE_TTL_MS,
    };
    use std::sync::Mutex;

    // 1. Cross-replica leased op_dedupe: live cross-boot Pending, renew extends TTL, expiry -> Unknown.
    let h = sha256_hex_json(&json!({ "op": "pg-two-replica" }));
    let (ba, bb, hc) = (Arc::clone(&backend_a), Arc::clone(&backend_b), h.clone());
    tokio::task::spawn_blocking(move || {
        assert_eq!(
            ba.reserve_op("human:alice", "pg-op-1", "boot-a", &hc)
                .unwrap(),
            OpReserveResult::Reserved
        );
        assert_eq!(
            bb.op_status("human:alice", "pg-op-1", "boot-b")
                .unwrap()
                .unwrap()
                .status,
            OpStatusKind::Pending
        );
        assert!(matches!(
            bb.reserve_op("human:alice", "pg-op-1", "boot-b", &hc).unwrap(),
            OpReserveResult::Existing { record } if record.status == OpStatusKind::Pending
        ));
        assert!(matches!(
            bb.renew_op("human:alice", "pg-op-1", "boot-b"),
            Err(CommitError::IdempotencyConflict(_))
        ));
    })
    .await
    .unwrap();
    clock.fetch_add(OP_DEDUPE_LEASE_TTL_MS - 1_000, Ordering::SeqCst);
    let ba = Arc::clone(&backend_a);
    tokio::task::spawn_blocking(move || {
        assert_eq!(
            ba.renew_op("human:alice", "pg-op-1", "boot-a")
                .unwrap()
                .status,
            OpStatusKind::Pending
        );
    })
    .await
    .unwrap();
    clock.fetch_add(2_000, Ordering::SeqCst);
    let bb = Arc::clone(&backend_b);
    tokio::task::spawn_blocking(move || {
        assert_eq!(
            bb.op_status("human:alice", "pg-op-1", "boot-b")
                .unwrap()
                .unwrap()
                .status,
            OpStatusKind::Pending
        );
    })
    .await
    .unwrap();
    clock.fetch_add(OP_DEDUPE_LEASE_TTL_MS, Ordering::SeqCst);
    let (ba, bb) = (Arc::clone(&backend_a), Arc::clone(&backend_b));
    tokio::task::spawn_blocking(move || {
        assert!(matches!(
            bb.reserve_op("human:alice", "pg-op-1", "boot-b", &h).unwrap(),
            OpReserveResult::Existing { record } if record.status == OpStatusKind::Unknown
        ));
        assert_eq!(
            ba.op_status("human:alice", "pg-op-1", "boot-a")
                .unwrap()
                .unwrap()
                .status,
            OpStatusKind::Unknown
        );
    })
    .await
    .unwrap();

    // 2. Single-leader `.after` tailer + `.before` emit rejection + graceful release failover.
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let attach = |st: &Store, label: &'static str| {
        let s = Arc::clone(&seen);
        st.mutate_hook_context(move |ctx| {
            ctx.func(Func::on(
                "no_before_emit",
                [EVENT_STORE_COMMIT_BEFORE],
                |inp, _| async move {
                    let ops: Vec<CommitOp> =
                        serde_json::from_value(inp.event.payload["ops"].clone()).unwrap();
                    if ops.iter().any(
                        |o| matches!(o, CommitOp::PutNode { id: Some(id), .. } if id == "bad-emit"),
                    ) {
                        return Ok(Output::default().with_emit(Event::new("trace.bad", json!({}))));
                    }
                    Ok(Output::default())
                },
            ));
            ctx.func(Func::on(
                "rec_after",
                [EVENT_STORE_COMMIT_AFTER],
                move |inp, _| {
                    let s = Arc::clone(&s);
                    async move {
                        let t = inp.event.payload["target"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();
                        s.lock().unwrap().push((label.to_string(), t));
                        Ok(Output::default())
                    }
                },
            ));
            Ok(())
        })
        .unwrap();
    };
    let store_a = Store::from_backend(Arc::clone(&backend_a) as Arc<dyn StoreBackend>);
    let store_b = Store::from_backend(Arc::clone(&backend_b) as Arc<dyn StoreBackend>);
    attach(&store_a, "A");
    attach(&store_b, "B");
    assert_eq!(store_a.replay_after_cursor().await.unwrap(), 0);
    assert_eq!(store_a.hooks().unwrap().after_loop_fencing_token(), Some(1));
    assert_eq!(store_b.replay_after_cursor().await.unwrap(), 0);
    assert_eq!(store_b.hooks().unwrap().after_loop_fencing_token(), None);

    let alice = Caller::new("human:alice");
    let veto = store_b
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("bad-emit".into()),
                tags: vec!["m".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap_err();
    assert!(matches!(veto, CommitError::Vetoed { .. }), "got {veto:?}");

    let c1 = store_b
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("pg-b-1".into()),
                tags: vec!["m".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(4), || {
            seen.lock().unwrap().iter().any(|(_, t)| t == "pg-b-1")
                && backend_a.after_cursor().unwrap_or(0) >= c1.head_seq
        })
        .await,
        "leader A must drain non-leader B commit"
    );
    assert_eq!(*seen.lock().unwrap(), vec![("A".into(), "pg-b-1".into())]);

    // Dropping leader A releases `lease:store:after_loop` in place; B acquires token 2 and
    // stale token 1 is rejected by `advance_after_cursor_fenced`.
    tokio::task::spawn_blocking(move || drop(store_a))
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(4), || {
            store_b.hooks().unwrap().after_loop_fencing_token() == Some(2)
        })
        .await,
        "standby B must acquire released lease with fencing_token=2"
    );
    let ba = Arc::clone(&backend_a);
    tokio::task::spawn_blocking(move || {
        assert!(matches!(
            ba.advance_after_cursor_fenced(9_999, AFTER_LOOP_LEASE_KEY, 1),
            Err(CommitError::PreconditionFailed(_))
        ));
    })
    .await
    .unwrap();
    let c2 = store_b
        .commit_async_as(
            &alice,
            &[],
            &[CommitOp::PutNode {
                id: Some("pg-b-2".into()),
                tags: vec!["m".into()],
                owner: alice.principal.clone(),
                body: json!({}),
            }],
        )
        .await
        .unwrap();
    assert!(
        wait_until(Duration::from_secs(4), || {
            seen.lock().unwrap().iter().any(|(_, t)| t == "pg-b-2")
                && backend_b.after_cursor().unwrap_or(0) >= c2.head_seq
        })
        .await,
        "new leader B must drain pg-b-2"
    );
    assert_eq!(
        *seen.lock().unwrap(),
        vec![("A".into(), "pg-b-1".into()), ("B".into(), "pg-b-2".into())]
    );
    tokio::task::spawn_blocking(move || drop(store_b))
        .await
        .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oop_pg_driver_two_replica_leased_op_dedupe_and_fenced_after_loop() {
    use impromptu_postgres_store::{run_io_pg_driver_server, OopPgDriver, PgDriver};
    use std::sync::atomic::AtomicI64;

    let fake = Arc::new(FakePgDriver::new());
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let cfg = PostgresConfig::parse("postgres://u:pw@oop.local:5432/app?scope=s0a2_oop&poll_ms=50")
        .unwrap();
    let mut backends = Vec::new();
    for _ in 0..2 {
        let pool = Arc::new(fake.fork_pool());
        let (cio, sio) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(cio);
        let (sr, sw) = tokio::io::split(sio);
        tokio::spawn(async move {
            let _ =
                run_io_pg_driver_server(
                    sr,
                    sw,
                    move |_| Ok(Arc::clone(&pool) as Arc<dyn PgDriver>),
                )
                .await;
        });
        let oop = OopPgDriver::connect_io(cr, cw, cfg.clone()).await.unwrap();
        let c = Arc::clone(&clock);
        let cfg_c = cfg.clone();
        let be = tokio::task::spawn_blocking(move || {
            Arc::new(
                PostgresBackend::from_driver(Arc::new(oop), cfg_c)
                    .unwrap()
                    .with_clock(Arc::new(move || c.load(Ordering::SeqCst))),
            )
        })
        .await
        .unwrap();
        backends.push(be);
    }
    let bb = backends.pop().unwrap();
    let ba = backends.pop().unwrap();
    exercise_two_replica_pg_after_loop(ba, bb, &clock).await;
}

#[cfg(feature = "postgres-client")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_postgres_s0a2_migration_leased_op_dedupe_and_two_replica_after_loop_if_configured() {
    use impromptu_postgres_store::{
        build_migrations, PgDriver, PgIsolation, PgValue, TokioPostgresDriver,
    };
    use impromptu_store::{sha256_hex_json, OpStatusKind, StoreRead, StoreReadResult};
    use std::sync::atomic::AtomicI64;

    let Some(raw_url) = std::env::var("IMP_TEST_POSTGRES_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let pid = std::process::id();
    let schema = format!("imp_s0a2_{pid}");
    let scope = "s0a2_live";
    let h = sha256_hex_json(&json!({ "op": "pg-legacy" }));

    // Apply ONLY migration 0001 and insert a legacy pending row without `lease_expires_at_ms`.
    let probe = TokioPostgresDriver::new(PostgresConfig::parse(&raw_url).unwrap()).unwrap();
    let migs = build_migrations(&schema).unwrap();
    {
        let mut tx = probe.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        for stmt in &migs[0].statements {
            tx.batch_execute(stmt).await.unwrap();
        }
        tx.execute(
            &format!(
                "INSERT INTO \"{schema}\".\"op_dedupe\" \
                 (scope, caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at) \
                 VALUES ($1, 'human:alice', 'pg-legacy-null', $2, 'pending', NULL, NULL, NULL, 'boot-1', 1000, 1000), \
                        ($1, 'human:alice', 'pg-legacy-done', $2, 'committed', 4, '{{\"ok\":true}}'::jsonb, NULL, 'boot-1', 1000, 1000)"
            ),
            &[PgValue::text(scope), PgValue::text(&h)],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    let sep = if raw_url.contains('?') { '&' } else { '?' };
    let cfg = PostgresConfig::parse(&format!(
        "{raw_url}{sep}schema={schema}&scope={scope}&notify_channel=imp_s0a2_{pid}&poll_ms=5000"
    ))
    .unwrap();
    let clock = Arc::new(AtomicI64::new(1_000_000));
    let (c1, c2) = (Arc::clone(&clock), Arc::clone(&clock));
    let (cfg1, cfg2) = (cfg.clone(), cfg.clone());
    let ba = tokio::task::spawn_blocking(move || {
        Arc::new(
            PostgresBackend::open(cfg1)
                .unwrap()
                .with_clock(Arc::new(move || c1.load(Ordering::SeqCst))),
        )
    })
    .await
    .unwrap();
    // Second open confirms idempotent re-run of migration 0002.
    let bb = tokio::task::spawn_blocking(move || {
        Arc::new(
            PostgresBackend::open(cfg2)
                .unwrap()
                .with_clock(Arc::new(move || c2.load(Ordering::SeqCst))),
        )
    })
    .await
    .unwrap();

    // LKG explicit-column insert (omitting `lease_expires_at_ms`) and explicit 0 both resolve Unknown.
    {
        let mut tx = probe.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        tx.execute(
            &format!(
                "INSERT INTO \"{schema}\".\"op_dedupe\" \
                 (scope, caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at) \
                 VALUES ($1, 'human:alice', 'pg-lkg-null', $2, 'pending', NULL, NULL, NULL, 'boot-1', 2000, 2000)"
            ),
            &[PgValue::text(scope), PgValue::text(&h)],
        )
        .await
        .unwrap();
        tx.execute(
            &format!(
                "INSERT INTO \"{schema}\".\"op_dedupe\" \
                 (scope, caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at, lease_expires_at_ms) \
                 VALUES ($1, 'human:alice', 'pg-legacy-zero', $2, 'pending', NULL, NULL, NULL, 'boot-1', 2000, 2000, 0)"
            ),
            &[PgValue::text(scope), PgValue::text(&h)],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    let ba_chk = Arc::clone(&ba);
    tokio::task::spawn_blocking(move || {
        let StoreReadResult::SyncMeta(meta) = ba_chk.read(StoreRead::SyncMeta).unwrap() else {
            panic!("expected SyncMeta");
        };
        assert_eq!(
            meta.schema_version, 1,
            "store_meta.schema_version stays 1 for LKG rollback"
        );
        for id in ["pg-legacy-null", "pg-lkg-null", "pg-legacy-zero"] {
            assert_eq!(
                ba_chk
                    .op_status("human:alice", id, "boot-1")
                    .unwrap()
                    .unwrap()
                    .status,
                OpStatusKind::Unknown,
                "{id} must resolve to Unknown"
            );
        }
        assert_eq!(
            ba_chk
                .op_status("human:alice", "pg-legacy-done", "boot-2")
                .unwrap()
                .unwrap()
                .status,
            OpStatusKind::Committed
        );
    })
    .await
    .unwrap();

    exercise_two_replica_pg_after_loop(ba, bb, &clock).await;
    probe.close().await;
}

fn sample_ro_table_spec(name: &str) -> impromptu_store::TableSpec {
    use impromptu_store::{ColSpec, ColType, TableSpec};
    TableSpec {
        name: name.into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: vec![],
        versioned: false,
    }
}

#[derive(Clone, Default)]
struct ReadOnlySqlLog {
    queries: Arc<std::sync::Mutex<Vec<String>>>,
    executes: Arc<std::sync::Mutex<Vec<String>>>,
    ddls: Arc<std::sync::Mutex<Vec<String>>>,
    begin_txs: Arc<std::sync::atomic::AtomicUsize>,
}

impl ReadOnlySqlLog {
    fn clear(&self) {
        self.queries.lock().unwrap().clear();
        self.executes.lock().unwrap().clear();
        self.ddls.lock().unwrap().clear();
        self.begin_txs.store(0, Ordering::SeqCst);
    }

    fn assert_strictly_read_only(&self) {
        let executes = self.executes.lock().unwrap().clone();
        let ddls = self.ddls.lock().unwrap().clone();
        let queries = self.queries.lock().unwrap().clone();
        assert!(executes.is_empty(), "unexpected DML executes: {executes:?}");
        assert!(ddls.is_empty(), "unexpected DDL statements: {ddls:?}");
        assert_eq!(
            self.begin_txs.load(Ordering::SeqCst),
            0,
            "unexpected begin_tx during read_only operation (queries={queries:?})"
        );
        for q in &queries {
            let upper = q.trim().to_ascii_uppercase();
            assert!(upper.starts_with("SELECT "), "non-SELECT query: {q}");
            for forbidden in [
                "CREATE ",
                "ALTER ",
                "INSERT ",
                "UPDATE ",
                "DELETE ",
                "DROP ",
                "PG_ADVISORY",
                "FOR UPDATE",
            ] {
                assert!(
                    !upper.contains(forbidden),
                    "forbidden '{forbidden}' in read_only query: {q}"
                );
            }
        }
    }
}

struct RecordingPgDriver {
    inner: Arc<dyn impromptu_postgres_store::PgDriver>,
    log: ReadOnlySqlLog,
}

struct RecordingPgTx {
    inner: Box<dyn impromptu_postgres_store::PgTx>,
    log: ReadOnlySqlLog,
}

#[async_trait::async_trait]
impl impromptu_postgres_store::PgDriver for RecordingPgDriver {
    async fn query(
        &self,
        sql: &str,
        params: &[impromptu_postgres_store::PgValue],
    ) -> Result<Vec<impromptu_postgres_store::PgRow>, impromptu_postgres_store::PgError> {
        self.log.queries.lock().unwrap().push(sql.to_string());
        self.inner.query(sql, params).await
    }

    async fn execute(
        &self,
        sql: &str,
        params: &[impromptu_postgres_store::PgValue],
    ) -> Result<u64, impromptu_postgres_store::PgError> {
        self.log.executes.lock().unwrap().push(sql.to_string());
        self.inner.execute(sql, params).await
    }

    async fn begin_tx(
        &self,
        isolation: impromptu_postgres_store::PgIsolation,
    ) -> Result<Box<dyn impromptu_postgres_store::PgTx>, impromptu_postgres_store::PgError> {
        self.log.begin_txs.fetch_add(1, Ordering::SeqCst);
        let inner = self.inner.begin_tx(isolation).await?;
        Ok(Box::new(RecordingPgTx {
            inner,
            log: self.log.clone(),
        }))
    }

    async fn listen(
        &self,
        channel: &str,
    ) -> Result<Box<dyn impromptu_postgres_store::PgListener>, impromptu_postgres_store::PgError>
    {
        self.inner.listen(channel).await
    }

    async fn close(&self) {
        self.inner.close().await;
    }
}

#[async_trait::async_trait]
impl impromptu_postgres_store::PgTx for RecordingPgTx {
    async fn query(
        &mut self,
        sql: &str,
        params: &[impromptu_postgres_store::PgValue],
    ) -> Result<Vec<impromptu_postgres_store::PgRow>, impromptu_postgres_store::PgError> {
        self.log.queries.lock().unwrap().push(sql.to_string());
        self.inner.query(sql, params).await
    }

    async fn execute(
        &mut self,
        sql: &str,
        params: &[impromptu_postgres_store::PgValue],
    ) -> Result<u64, impromptu_postgres_store::PgError> {
        self.log.executes.lock().unwrap().push(sql.to_string());
        self.inner.execute(sql, params).await
    }

    async fn batch_execute(&mut self, sql: &str) -> Result<(), impromptu_postgres_store::PgError> {
        self.log.ddls.lock().unwrap().push(sql.to_string());
        self.inner.batch_execute(sql).await
    }

    async fn commit(self: Box<Self>) -> Result<(), impromptu_postgres_store::PgError> {
        self.inner.commit().await
    }

    async fn rollback(self: Box<Self>) -> Result<(), impromptu_postgres_store::PgError> {
        self.inner.rollback().await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_store_opener_read_only_cold_no_ddl_validation_and_promotion() {
    use impromptu_postgres_store::schema::seed_scope_meta_tx;
    use impromptu_postgres_store::{
        build_migrations, run_migrations, PgDriver, PgIsolation, PgValue, PostgresStoreOpener,
        PostgresStoreOptions,
    };
    use impromptu_store::{StoreRead, StoreReadResult};
    use std::sync::atomic::AtomicUsize;

    let fake = Arc::new(FakePgDriver::new());
    let pw = "cold_ro_secret_pw";
    let dsn = |schema: &str, scope: &str| {
        format!("postgres://app:{pw}@db.local:5432/imp?schema={schema}&scope={scope}&listen=false")
    };

    // Seed `s_ok/seeded` (1 node + 1 ORM table -> `schema_version == 2`) and `s_ok/seeded_b`.
    {
        let ba = Arc::new(
            PostgresBackend::from_driver(
                Arc::clone(&fake) as Arc<dyn PgDriver>,
                PostgresConfig::parse(&dsn("s_ok", "seeded")).unwrap(),
            )
            .unwrap(),
        );
        ba.ensure_table_spec(&sample_ro_table_spec("seeded_items"))
            .unwrap();
        put_node_blocking(ba, "n1", &["note"], json!({"v": 1})).await;
    }
    run_migrations(fake.as_ref(), "s_ok", "seeded_b", 1_000)
        .await
        .unwrap();
    for scope in ["partial", "blank_uid", "zero_ver", "bad_head"] {
        run_migrations(fake.as_ref(), "s_ok", scope, 1_000)
            .await
            .unwrap();
    }
    run_migrations(fake.as_ref(), "s_no_meta", "seeded", 1_000)
        .await
        .unwrap();
    let v1_migs = build_migrations("s_v1").unwrap();
    let no_rows_migs = build_migrations("s_no_rows").unwrap();
    {
        let mut tx = fake.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        tx.batch_execute("CREATE SCHEMA IF NOT EXISTS \"s_empty\"")
            .await
            .unwrap();
        for stmt in &no_rows_migs[0].statements[..2] {
            tx.batch_execute(stmt).await.unwrap();
        }
        for stmt in &v1_migs[0].statements {
            tx.batch_execute(stmt).await.unwrap();
        }
        tx.execute(
            "INSERT INTO \"s_v1\".\"store_migrations\" (version, name, applied_at) VALUES ($1, $2, $3)",
            &[
                PgValue::int64(i64::try_from(v1_migs[0].version).unwrap()),
                PgValue::text(v1_migs[0].name),
                PgValue::int64(1_000),
            ],
        )
        .await
        .unwrap();
        seed_scope_meta_tx(tx.as_mut(), "s_v1", "v1_scope")
            .await
            .unwrap();
        tx.batch_execute("DROP TABLE IF EXISTS \"s_no_meta\".\"store_meta\"")
            .await
            .unwrap();
        tx.execute(
            "DELETE FROM \"s_ok\".\"store_meta\" WHERE scope = $1 AND key = $2",
            &[PgValue::text("partial"), PgValue::text("after_cursor")],
        )
        .await
        .unwrap();
        for (scope, key, val) in [
            ("blank_uid", "store_uid", "   "),
            ("zero_ver", "schema_version", "0"),
            ("bad_head", "head_seq", "not-a-u64"),
        ] {
            tx.execute(
                "INSERT INTO \"s_ok\".\"store_meta\" (scope, key, value) VALUES ($1, $2, $3)",
                &[PgValue::text(scope), PgValue::text(key), PgValue::text(val)],
            )
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
    }

    let log = ReadOnlySqlLog::default();
    let driver_opens = Arc::new(AtomicUsize::new(0));
    let (fake_f, log_f, opens_f) = (Arc::clone(&fake), log.clone(), Arc::clone(&driver_opens));
    let opener = Arc::new(PostgresStoreOpener::with_driver_factory(
        PostgresStoreOptions::default(),
        Arc::new(move |_cfg| {
            opens_f.fetch_add(1, Ordering::SeqCst);
            Ok(Arc::new(RecordingPgDriver {
                inner: Arc::new(fake_f.fork_pool()),
                log: log_f.clone(),
            }) as Arc<dyn PgDriver>)
        }),
    ));

    let locks_before = fake.advisory_lock_count();
    let commits_before = fake.commits.load(Ordering::SeqCst);
    log.clear();

    // 1. Every uninitialized, unmigrated, partial, or corrupt target fails closed with 0 writes.
    let cases = [
        (
            "s_missing",
            "seeded",
            RpcErrorCode::InvalidParams,
            &["not initialized", "store_migrations", "<redacted>"][..],
        ),
        (
            "s_empty",
            "seeded",
            RpcErrorCode::InvalidParams,
            &["not initialized", "store_migrations"][..],
        ),
        (
            "s_no_rows",
            "seeded",
            RpcErrorCode::InvalidParams,
            &[
                "0001_core_store_schema",
                "0002_op_dedupe_lease_expires_at_ms",
            ][..],
        ),
        (
            "s_v1",
            "v1_scope",
            RpcErrorCode::InvalidParams,
            &["0002_op_dedupe_lease_expires_at_ms"][..],
        ),
        (
            "s_no_meta",
            "seeded",
            RpcErrorCode::InvalidParams,
            &["not initialized", "store_meta"][..],
        ),
        (
            "s_ok",
            "unseeded",
            RpcErrorCode::InvalidParams,
            &[
                "not initialized",
                "store_uid",
                "schema_version",
                "head_seq",
                "after_cursor",
                "events_floor_seq",
            ][..],
        ),
        (
            "s_ok",
            "partial",
            RpcErrorCode::InvalidParams,
            &["not initialized", "after_cursor"][..],
        ),
        (
            "s_ok",
            "blank_uid",
            RpcErrorCode::InvalidParams,
            &["not initialized", "store_uid"][..],
        ),
        (
            "s_ok",
            "zero_ver",
            RpcErrorCode::InvalidParams,
            &["schema_version"][..],
        ),
        (
            "s_ok",
            "bad_head",
            RpcErrorCode::InternalError,
            &["corrupt store_meta.head_seq"][..],
        ),
    ];
    for (schema, scope, want_code, needles) in cases {
        let err = opener
            .open_backend(&StoreOpenParams {
                target: dsn(schema, scope),
                read_only: true,
                ..Default::default()
            })
            .err()
            .unwrap_or_else(|| panic!("{schema}/{scope} must fail closed"));
        assert_eq!(err.code, want_code.code(), "{schema}/{scope}: {err:?}");
        assert!(!err.message.contains(pw), "leaked password: {err:?}");
        for needle in needles {
            assert!(
                err.message.contains(needle),
                "{schema}/{scope}: missing '{needle}' in {err:?}"
            );
        }
    }
    assert!(!fake.has_schema("s_missing"));
    assert_eq!(fake.applied_migration_versions("s_v1"), vec![1]);

    // SQLSTATE 3F000-style missing-schema message maps to InvalidParams; raw driver errors stay
    // InternalError with URI passwords redacted.
    fake.fail_next_statements_query_error(
        "store_migrations",
        1,
        "db error: ERROR: schema \"s_missing\" does not exist",
    );
    let err_3f = opener
        .open_backend(&StoreOpenParams {
            target: dsn("s_missing", "seeded"),
            read_only: true,
            ..Default::default()
        })
        .err()
        .unwrap();
    assert_eq!(err_3f.code, RpcErrorCode::InvalidParams.code());
    assert!(err_3f.message.contains("not initialized") && !err_3f.message.contains(pw));

    fake.fail_next_statements_query_error(
        "store_migrations",
        1,
        "dial failed: postgres://u:ro_leak_pw@db.local:5432/imp",
    );
    let err_leak = opener
        .open_backend(&StoreOpenParams {
            target: dsn("s_ok", "seeded"),
            read_only: true,
            ..Default::default()
        })
        .err()
        .unwrap();
    assert_eq!(err_leak.code, RpcErrorCode::InternalError.code());
    assert!(
        err_leak.message.contains("<redacted>")
            && !err_leak.message.contains("ro_leak_pw")
            && !err_leak.message.contains(pw),
        "unredacted driver error: {err_leak:?}"
    );
    log.assert_strictly_read_only();
    assert_eq!(fake.advisory_lock_count(), locks_before);
    assert_eq!(fake.commits.load(Ordering::SeqCst), commits_before);

    // 2. Cold `read_only` open on a migrated `(schema, scope)` issues strictly 2 SELECTs, and a
    //    second `read_only` open hits the cache with 0 driver opens and 0 SQL.
    log.clear();
    driver_opens.store(0, Ordering::SeqCst);
    let ok_dsn = dsn("s_ok", "seeded");
    let srv_opener = as_srv(Arc::clone(&opener));
    let ro1 = srv_opener
        .open(&StoreOpenParams {
            target: ok_dsn.clone(),
            read_only: true,
            ..Default::default()
        })
        .expect("cold read_only open on migrated scope");
    assert_eq!(driver_opens.load(Ordering::SeqCst), 1);
    assert!(!ro1.path.as_deref().unwrap().contains(pw));
    log.assert_strictly_read_only();
    assert_eq!(log.queries.lock().unwrap().len(), 2);

    log.clear();
    let ro2 = srv_opener
        .open(&StoreOpenParams {
            target: ok_dsn.clone(),
            read_only: true,
            ..Default::default()
        })
        .expect("cached read_only hit");
    assert_eq!(driver_opens.load(Ordering::SeqCst), 1);
    assert!(log.queries.lock().unwrap().is_empty());
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&ro1.backend),
        Arc::as_ptr(&ro2.backend)
    ));
    assert!(Arc::ptr_eq(
        ro1.shared_hooks.as_ref().unwrap(),
        ro2.shared_hooks.as_ref().unwrap()
    ));

    // End-to-end RPC cold (`seeded_b`) and cached (`seeded`) read_only sessions: 0 DDL/DML,
    // reads pass, commits and `ensure_table` fail closed via `StoreEntry.read_only`.
    let ok_b_dsn = dsn("s_ok", "seeded_b");
    let op_rpc = Arc::clone(&opener);
    let ok_dsn_rpc = ok_dsn.clone();
    let rpc_ro = tokio::task::spawn_blocking(move || {
        let cold_b: Arc<dyn StoreBackend> = Arc::new(
            connect_in_process_for_test(
                as_srv(Arc::clone(&op_rpc)),
                StoreOpenParams {
                    target: ok_b_dsn,
                    read_only: true,
                    ..Default::default()
                },
            )
            .expect("cold ro RPC open seeded_b"),
        );
        let st_cold_b = Store::from_backend(Arc::clone(&cold_b));
        assert!(st_cold_b.node_get("n1").unwrap().is_none());
        assert!(st_cold_b
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some("cold-blocked".into()),
                    tags: vec!["note".into()],
                    body: json!({}),
                    expected_version: Some(0),
                },
            )
            .unwrap_err()
            .to_string()
            .contains("read-only"));
        assert!(cold_b
            .ensure_table_spec(&sample_ro_table_spec("cold_ro_denied"))
            .unwrap_err()
            .contains("read-only"));

        let cached_a: Arc<dyn StoreBackend> = Arc::new(
            connect_in_process_for_test(
                as_srv(op_rpc),
                StoreOpenParams {
                    target: ok_dsn_rpc,
                    read_only: true,
                    ..Default::default()
                },
            )
            .expect("cached ro RPC open seeded"),
        );
        let st_ro = Store::from_backend(Arc::clone(&cached_a));
        assert_eq!(st_ro.node_get("n1").unwrap().unwrap().body, json!({"v": 1}));
        let StoreReadResult::SyncMeta(meta) = cached_a.read(StoreRead::SyncMeta).unwrap() else {
            panic!("expected SyncMeta");
        };
        assert_eq!(meta.schema_version, 2);
        assert_eq!(meta.head_seq, 1);
        assert!(st_ro
            .node_put(
                &Caller::new("human:owner"),
                NodePutReq {
                    id: Some("blocked".into()),
                    tags: vec!["note".into()],
                    body: json!({}),
                    expected_version: Some(0),
                },
            )
            .unwrap_err()
            .to_string()
            .contains("read-only"));
        assert!(cached_a
            .ensure_table_spec(&sample_ro_table_spec("cached_ro_denied"))
            .unwrap_err()
            .contains("read-only"));
        cached_a
    })
    .await
    .unwrap();
    assert_eq!(driver_opens.load(Ordering::SeqCst), 2);
    log.assert_strictly_read_only();
    assert_eq!(fake.advisory_lock_count(), locks_before);
    assert_eq!(fake.commits.load(Ordering::SeqCst), commits_before);

    // 3. Cache promotion: remove `after_cursor` to verify `run_migrations` actually executes on
    //    `read_only: false`; a failed promotion stays `read_only` (redacted) and retries cleanly.
    fake.execute(
        "DELETE FROM \"s_ok\".\"store_meta\" WHERE scope = $1 AND key = $2",
        &[PgValue::text("seeded"), PgValue::text("after_cursor")],
    )
    .await
    .unwrap();
    fake.fail_next_statements_query_error(
        "pg_advisory_xact_lock",
        1,
        "permission denied: postgres://u:promo_leak_pw@db.local:5432/imp",
    );
    let promo_fail = opener
        .open_backend(&StoreOpenParams {
            target: ok_dsn.clone(),
            read_only: false,
            ..Default::default()
        })
        .err()
        .expect("injected migration failure must block rw promotion");
    assert_eq!(promo_fail.code, RpcErrorCode::InternalError.code());
    assert!(
        promo_fail.message.contains("<redacted>") && !promo_fail.message.contains("promo_leak_pw"),
        "unredacted promotion error: {promo_fail:?}"
    );
    assert_eq!(driver_opens.load(Ordering::SeqCst), 2);

    let rw1 = srv_opener
        .open(&StoreOpenParams {
            target: ok_dsn.clone(),
            read_only: false,
            ..Default::default()
        })
        .expect("retry promotes cached ro entry in place");
    assert_eq!(driver_opens.load(Ordering::SeqCst), 2);
    assert_eq!(fake.advisory_lock_count(), locks_before + 1);
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&ro1.backend),
        Arc::as_ptr(&rw1.backend)
    ));
    assert!(Arc::ptr_eq(
        ro1.shared_hooks.as_ref().unwrap(),
        rw1.shared_hooks.as_ref().unwrap()
    ));
    let reseeded = fake
        .query(
            "SELECT value FROM \"s_ok\".\"store_meta\" WHERE scope = $1 AND key = $2",
            &[PgValue::text("seeded"), PgValue::text("after_cursor")],
        )
        .await
        .unwrap();
    assert_eq!(reseeded[0].get_text(0).unwrap(), "0");

    // Subsequent rw -> ro -> rw hits never re-migrate or downgrade the promoted cache entry.
    log.clear();
    for read_only in [false, true, false] {
        let hit = opener
            .open_backend(&StoreOpenParams {
                target: ok_dsn.clone(),
                read_only,
                ..Default::default()
            })
            .unwrap();
        assert!(std::ptr::addr_eq(
            Arc::as_ptr(&rw1.backend),
            Arc::as_ptr(&hit.backend)
        ));
    }
    assert_eq!(driver_opens.load(Ordering::SeqCst), 2);
    assert_eq!(fake.advisory_lock_count(), locks_before + 1);
    log.assert_strictly_read_only();
    assert!(log.queries.lock().unwrap().is_empty());

    // Promoted rw RPC session writes while the earlier ro RPC session stays read-only.
    let op_rw = Arc::clone(&opener);
    tokio::task::spawn_blocking(move || {
        let rpc_rw: Arc<dyn StoreBackend> = Arc::new(
            connect_in_process_for_test(
                as_srv(op_rw),
                StoreOpenParams {
                    target: ok_dsn,
                    read_only: false,
                    ..Default::default()
                },
            )
            .unwrap(),
        );
        let caller = Caller::new("human:owner");
        Store::from_backend(rpc_rw)
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("n2".into()),
                    tags: vec!["note".into()],
                    body: json!({"v": 2}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        let st_ro = Store::from_backend(rpc_ro);
        assert_eq!(st_ro.node_get("n2").unwrap().unwrap().body, json!({"v": 2}));
        assert!(st_ro
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("n3-blocked".into()),
                    tags: vec!["note".into()],
                    body: json!({}),
                    expected_version: Some(0),
                },
            )
            .unwrap_err()
            .to_string()
            .contains("read-only"));
    })
    .await
    .unwrap();

    // Earlier rejected `read_only` open on `s_v1` never masks a subsequent `read_only: false`.
    let _rw_v1 = opener
        .open_backend(&StoreOpenParams {
            target: dsn("s_v1", "v1_scope"),
            read_only: false,
            ..Default::default()
        })
        .expect("rw open migrates s_v1 to v2");
    assert_eq!(fake.applied_migration_versions("s_v1"), vec![1, 2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_store_opener_read_only_oop_driver_listen_mux_and_unauth_safety() {
    use impromptu_postgres_store::{
        run_io_pg_driver_server, run_migrations, OopPgDriver, PgDriver, PostgresStoreOpener,
        PostgresStoreOptions,
    };
    use impromptu_store::rpc_server::{connect_in_process_authenticated_for_test, StoreServerAuth};
    use impromptu_store::{mint_store_auth_token, StoreRead, StoreReadResult};

    let fake = Arc::new(FakePgDriver::new());
    let pw = "oop_ro_secret_pw";
    let oa_dsn = format!("postgres://u:{pw}@oop.local:5432/app?scope=oa&poll_ms=0");
    let ob_dsn = format!("postgres://u:{pw}@oop.local:5432/app?scope=ob&poll_ms=0");
    let oc_dsn = format!("postgres://u:{pw}@oop.local:5432/app?scope=oc&poll_ms=0");
    let missing_dsn =
        format!("postgres://u:{pw}@oop.local:5432/app?schema=s_oop_missing&scope=oa&poll_ms=0");

    {
        let seed = Arc::new(
            PostgresBackend::from_driver(
                Arc::clone(&fake) as Arc<dyn PgDriver>,
                PostgresConfig::parse(&oa_dsn).unwrap(),
            )
            .unwrap(),
        );
        put_node_blocking(seed, "oa-1", &["m"], json!({"v": 1})).await;
    }
    run_migrations(fake.as_ref(), "public", "ob", 1_000)
        .await
        .unwrap();

    // Part A: `OopPgDriver` cold `read_only` open, `WireError::UndefinedTable` parity,
    // `ListenMux` sharing, and in-place promotion with unchanged wire protocol.
    let log = ReadOnlySqlLog::default();
    let io_handle = tokio::runtime::Handle::current();
    let (fake_f, log_f) = (Arc::clone(&fake), log.clone());
    let oop_opener = PostgresStoreOpener::with_driver_factory(
        PostgresStoreOptions::default(),
        Arc::new(move |cfg| {
            let rec: Arc<dyn PgDriver> = Arc::new(RecordingPgDriver {
                inner: Arc::new(fake_f.fork_pool()),
                log: log_f.clone(),
            });
            let oop = tokio::task::block_in_place(|| {
                io_handle.block_on(async move {
                    let (cio, sio) = tokio::io::duplex(64 * 1024);
                    let (cr, cw) = tokio::io::split(cio);
                    let (sr, sw) = tokio::io::split(sio);
                    tokio::spawn(async move {
                        let _ =
                            run_io_pg_driver_server(sr, sw, move |_| Ok(Arc::clone(&rec))).await;
                    });
                    OopPgDriver::connect_io(cr, cw, cfg).await
                })
            })?;
            Ok(Arc::new(oop) as Arc<dyn PgDriver>)
        }),
    );

    let locks_before = fake.advisory_lock_count();
    for bad in [&oc_dsn, &missing_dsn] {
        let err = oop_opener
            .open_backend(&StoreOpenParams {
                target: bad.clone(),
                read_only: true,
                ..Default::default()
            })
            .err()
            .expect("unseeded/missing OOP read_only open must fail closed");
        assert_eq!(
            err.code,
            RpcErrorCode::InvalidParams.code(),
            "{bad}: {err:?}"
        );
        assert!(err.message.contains("not initialized") && !err.message.contains(pw));
    }
    assert!(!fake.has_schema("s_oop_missing"));

    let oop_srv = as_srv(Arc::new(oop_opener.clone()));
    let ro_a = oop_srv
        .open(&StoreOpenParams {
            target: oa_dsn.clone(),
            read_only: true,
            ..Default::default()
        })
        .expect("cold OOP ro open oa");
    let ro_b = oop_opener
        .open_backend(&StoreOpenParams {
            target: ob_dsn,
            read_only: true,
            ..Default::default()
        })
        .expect("cold OOP ro open ob");
    log.assert_strictly_read_only();
    assert_eq!(fake.advisory_lock_count(), locks_before);

    let mut sub_a = ro_a.backend.subscribe_all();
    let sub_b = ro_b.backend.subscribe_all();
    assert!(
        wait_until(Duration::from_secs(2), || {
            fake.active_listener_count() >= 1
                && fake.event_query_count("public", "oa") >= 1
                && fake.event_query_count("public", "ob") >= 1
        })
        .await
    );
    assert_eq!(fake.listener_connects.load(Ordering::SeqCst), 1);
    assert_eq!(fake.active_listener_count(), 1);
    log.assert_strictly_read_only();

    let rw_a = oop_srv
        .open(&StoreOpenParams {
            target: oa_dsn.clone(),
            read_only: false,
            ..Default::default()
        })
        .expect("promote OOP ro oa to rw");
    assert!(std::ptr::addr_eq(
        Arc::as_ptr(&ro_a.backend),
        Arc::as_ptr(&rw_a.backend)
    ));
    assert!(Arc::ptr_eq(
        ro_a.shared_hooks.as_ref().unwrap(),
        rw_a.shared_hooks.as_ref().unwrap()
    ));
    put_node_blocking(Arc::clone(&rw_a.backend), "oa-2", &["m"], json!({"v": 2})).await;
    let note = tokio::time::timeout(Duration::from_secs(2), sub_a.recv())
        .await
        .expect("OOP ro subscriber wakes on promoted commit")
        .unwrap();
    // `initial_seq` started at 1, so `oa-1` is not replayed; the first wakeup is `oa-2` (seq 2).
    assert_eq!(note.head_seq, 2);
    assert_eq!(fake.listener_connects.load(Ordering::SeqCst), 1);
    assert_eq!(fake.active_listener_count(), 1);
    drop((sub_a, sub_b, ro_a, ro_b, rw_a));
    assert!(
        wait_until(Duration::from_secs(2), || fake.active_listener_count() == 0).await,
        "OOP shared listener must stop after last scope drops"
    );

    // Part B: Unauthenticated `store/open` on an armed server is forced `read_only = true`,
    // triggers 0 DDL, cannot open unseeded scopes or unmigrated schemas, and stays `DenyAll`.
    log.clear();
    let locks_before_unauth = fake.advisory_lock_count();
    let make_opener = |opts: PostgresStoreOptions| {
        let (ff, lf) = (Arc::clone(&fake), log.clone());
        Arc::new(PostgresStoreOpener::with_driver_factory(
            opts,
            Arc::new(move |_cfg| {
                Ok(Arc::new(RecordingPgDriver {
                    inner: Arc::new(ff.fork_pool()),
                    log: lf.clone(),
                }) as Arc<dyn PgDriver>)
            }),
        ))
    };
    let unauth_opener = make_opener(PostgresStoreOptions::default());
    let redacted_oa = PostgresConfig::parse(&oa_dsn).unwrap().redacted_url();
    let rehydrate_opener = make_opener(PostgresStoreOptions {
        default_target: Some(oa_dsn.clone()),
        ..Default::default()
    });
    let fake_chk = Arc::clone(&fake);
    let log_chk = log.clone();
    tokio::task::spawn_blocking(move || {
        let secret = [7u8; 32];
        let auth_oa = || StoreServerAuth::with_secret(secret, None).with_primary_target(&oa_dsn);

        let unseeded_err = match connect_in_process_authenticated_for_test(
            as_srv(Arc::clone(&unauth_opener)),
            auth_oa(),
            None,
            StoreOpenParams {
                target: oa_dsn.clone(),
                scope: Some("unseeded-unauth".into()),
                read_only: false,
                ..Default::default()
            },
        ) {
            Ok(_) => panic!("unauthenticated open of unseeded scope must fail closed"),
            Err(e) => e,
        };
        assert!(
            unseeded_err.contains("not initialized") && !unseeded_err.contains(pw),
            "unexpected unauth unseeded error: {unseeded_err}"
        );

        let rehydrated_err = match connect_in_process_authenticated_for_test(
            as_srv(rehydrate_opener),
            StoreServerAuth::with_secret(secret, None).with_primary_target(&redacted_oa),
            None,
            StoreOpenParams {
                target: redacted_oa,
                scope: Some("unseeded-unauth".into()),
                read_only: false,
                ..Default::default()
            },
        ) {
            Ok(_) => panic!("unauthenticated redacted open of unseeded scope must fail closed"),
            Err(e) => e,
        };
        assert!(
            rehydrated_err.contains("not initialized") && !rehydrated_err.contains(pw),
            "unexpected unauth redacted error: {rehydrated_err}"
        );

        let unmig_err = match connect_in_process_authenticated_for_test(
            as_srv(Arc::clone(&unauth_opener)),
            StoreServerAuth::with_secret(secret, None).with_primary_target(&missing_dsn),
            None,
            StoreOpenParams {
                target: missing_dsn,
                read_only: false,
                ..Default::default()
            },
        ) {
            Ok(_) => panic!("unauthenticated open of unmigrated schema must fail closed"),
            Err(e) => e,
        };
        assert!(
            unmig_err.contains("not initialized") && !unmig_err.contains(pw),
            "unexpected unauth unmigrated error: {unmig_err}"
        );
        assert!(!fake_chk.has_schema("s_oop_missing"));

        let unauth_rpc: Arc<dyn StoreBackend> = Arc::new(
            connect_in_process_authenticated_for_test(
                as_srv(Arc::clone(&unauth_opener)),
                auth_oa(),
                None,
                StoreOpenParams {
                    target: oa_dsn.clone(),
                    read_only: false,
                    ..Default::default()
                },
            )
            .expect("unauthenticated open of anchored seeded scope succeeds read-only"),
        );
        assert!(matches!(
            unauth_rpc.read(StoreRead::HeadSeq).unwrap(),
            StoreReadResult::HeadSeq(2)
        ));
        let st_unauth = Store::from_backend(Arc::clone(&unauth_rpc));
        let read_err = st_unauth.node_get("oa-1").unwrap_err();
        assert!(
            read_err.contains("permission denied"),
            "expected DenyAll read rejection, got: {read_err}"
        );
        let write_err = st_unauth
            .node_put(
                &Caller::new("agent:alpha"),
                NodePutReq {
                    id: Some("unauth-blocked".into()),
                    tags: vec!["m".into()],
                    body: json!({}),
                    expected_version: Some(0),
                },
            )
            .unwrap_err()
            .to_string();
        assert!(
            write_err.contains("permission denied"),
            "expected unauth commit rejection, got: {write_err}"
        );
        let tbl_err = unauth_rpc
            .ensure_table_spec(&sample_ro_table_spec("unauth_tbl"))
            .unwrap_err();
        assert!(
            tbl_err.contains("permission denied"),
            "expected unauth ensure_table rejection, got: {tbl_err}"
        );
        log_chk.assert_strictly_read_only();
        assert_eq!(fake_chk.advisory_lock_count(), locks_before_unauth);

        // An authenticated client opening the same cached target promotes it to writable.
        let tok = mint_store_auth_token(&secret, None, "agent:alpha").unwrap();
        let authed_rpc: Arc<dyn StoreBackend> = Arc::new(
            connect_in_process_authenticated_for_test(
                as_srv(unauth_opener),
                auth_oa(),
                Some(tok),
                StoreOpenParams {
                    target: oa_dsn,
                    read_only: false,
                    ..Default::default()
                },
            )
            .expect("authenticated rw open promotes unauth-cached ro entry"),
        );
        let st_authed = Store::from_backend(authed_rpc);
        st_authed
            .node_put(
                &Caller::new("agent:alpha"),
                NodePutReq {
                    id: Some("oa-3".into()),
                    tags: vec!["m".into()],
                    body: json!({"v": 3}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        assert_eq!(
            st_authed.node_get("oa-3").unwrap().unwrap().body,
            json!({"v": 3})
        );
        assert!(st_unauth
            .node_get("oa-3")
            .unwrap_err()
            .contains("permission denied"));
    })
    .await
    .unwrap();
}

#[cfg(feature = "postgres-client")]
fn replace_pg_url_userinfo(raw_url: &str, user: &str, password: &str) -> String {
    let (scheme, rest) = raw_url.split_once("://").expect("postgres URI scheme");
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_end);
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    format!("{scheme}://{user}:{password}@{hostport}{tail}")
}

#[cfg(feature = "postgres-client")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn live_postgres_opener_read_only_cached_cold_and_unmigrated_if_configured() {
    use impromptu_postgres_store::schema::seed_scope_meta_tx;
    use impromptu_postgres_store::{
        build_migrations, PgDriver, PgIsolation, PgValue, PostgresStoreOpener,
        PostgresStoreOptions, TokioPostgresDriver,
    };
    use impromptu_store::{StoreRead, StoreReadResult};

    let Some(raw_url) = std::env::var("IMP_TEST_POSTGRES_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let pid = std::process::id();
    let ch = format!("imp_ro_{pid}");
    let app = format!("imp-ro-{pid}");
    let s_ok = format!("imp_ro_ok_{pid}");
    let s_v1 = format!("imp_ro_v1_{pid}");
    let s_empty = format!("imp_ro_empty_{pid}");
    let s_missing = format!("imp_ro_missing_{pid}");
    let sep = if raw_url.contains('?') { '&' } else { '?' };
    let uri_with = |base: &str, schema: &str, scope: &str, extra: &str| {
        format!(
            "{base}{sep}schema={schema}&scope={scope}&notify_channel={ch}\
             &application_name={app}&poll_ms=0{extra}"
        )
    };
    let base_cfg = PostgresConfig::parse(&raw_url).unwrap();
    let base_pw = base_cfg.password().map(str::to_string);
    let assert_no_pw = |msg: &str, extra_pw: Option<&str>| {
        if let Some(ref pw) = base_pw {
            assert!(!msg.contains(pw), "leaked base password in: {msg}");
        }
        if let Some(pw) = extra_pw {
            assert!(!msg.contains(pw), "leaked role password in: {msg}");
        }
    };

    // Seed `s_ok` with `seeded` (1 node + 1 ORM table so `schema_version == 2`) and `seeded_b`.
    let seed_a_uri = uri_with(&raw_url, &s_ok, "seeded", "");
    let seed_b_uri = uri_with(&raw_url, &s_ok, "seeded_b", "");
    tokio::task::spawn_blocking(move || {
        let ba =
            Arc::new(PostgresBackend::open(PostgresConfig::parse(&seed_a_uri).unwrap()).unwrap());
        ba.ensure_table_spec(&sample_ro_table_spec("ro_seed_items"))
            .unwrap();
        let st = Store::from_backend(ba as Arc<dyn StoreBackend>);
        st.node_put(
            &Caller::new("human:owner"),
            NodePutReq {
                id: Some("n1".into()),
                tags: vec!["live".into()],
                body: json!({"v": 1}),
                expected_version: Some(0),
            },
        )
        .unwrap();
        let _bb = PostgresBackend::open(PostgresConfig::parse(&seed_b_uri).unwrap()).unwrap();
    })
    .await
    .unwrap();

    let probe_cfg = base_cfg
        .clone()
        .with_application_name(format!("imp-ro-probe-{pid}"))
        .unwrap();
    let probe = TokioPostgresDriver::new(probe_cfg).unwrap();
    // Create `s_empty` (no tables) and `s_v1` (only migration 0001 + seeded `v1_scope`).
    let v1_migs = build_migrations(&s_v1).unwrap();
    {
        let mut tx = probe.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        tx.batch_execute(&format!("CREATE SCHEMA \"{s_empty}\""))
            .await
            .unwrap();
        for stmt in &v1_migs[0].statements {
            tx.batch_execute(stmt).await.unwrap();
        }
        tx.execute(
            &format!(
                "INSERT INTO \"{s_v1}\".\"store_migrations\" (version, name, applied_at) \
                 VALUES ($1, $2, $3)"
            ),
            &[
                PgValue::int64(i64::try_from(v1_migs[0].version).unwrap()),
                PgValue::text(v1_migs[0].name),
                PgValue::int64(1_000),
            ],
        )
        .await
        .unwrap();
        seed_scope_meta_tx(tx.as_mut(), &s_v1, "v1_scope")
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    let opener = Arc::new(PostgresStoreOpener::new(PostgresStoreOptions::default()));

    // 1. Cold `read_only` opens on missing/empty/v1-only/unseeded targets fail closed with
    //    `InvalidParams`, 0 DDL/writes, and redacted passwords.
    for (schema, scope, expected_needle) in [
        (s_missing.as_str(), "seeded", "not initialized"),
        (s_empty.as_str(), "seeded", "not initialized"),
        (
            s_v1.as_str(),
            "v1_scope",
            "0002_op_dedupe_lease_expires_at_ms",
        ),
        (s_ok.as_str(), "unseeded", "not initialized"),
    ] {
        let target = uri_with(&raw_url, schema, scope, "");
        let op = Arc::clone(&opener);
        let err = tokio::task::spawn_blocking(move || {
            op.open_backend(&StoreOpenParams {
                target,
                read_only: true,
                ..Default::default()
            })
            .err()
            .expect("cold read_only open must fail closed")
        })
        .await
        .unwrap();
        assert_eq!(
            err.code,
            RpcErrorCode::InvalidParams.code(),
            "{schema}/{scope}: {err:?}"
        );
        assert!(
            err.message.contains(expected_needle),
            "{schema}/{scope}: expected '{expected_needle}' in {err:?}"
        );
        assert_no_pw(&err.message, None);
    }

    let missing_ns = probe
        .query(
            "SELECT COUNT(*) FROM pg_namespace WHERE nspname = $1",
            &[PgValue::text(&s_missing)],
        )
        .await
        .unwrap()[0]
        .get_i64(0)
        .unwrap();
    assert_eq!(
        missing_ns, 0,
        "cold read_only must not create missing schema"
    );
    let empty_tables = probe
        .query(
            "SELECT COUNT(*) FROM pg_tables WHERE schemaname = $1",
            &[PgValue::text(&s_empty)],
        )
        .await
        .unwrap()[0]
        .get_i64(0)
        .unwrap();
    assert_eq!(empty_tables, 0, "cold read_only must not create tables");
    let v1_versions: Vec<i64> = probe
        .query(
            &format!("SELECT version FROM \"{s_v1}\".\"store_migrations\" ORDER BY version ASC"),
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get_i64(0).unwrap())
        .collect();
    assert_eq!(
        v1_versions,
        vec![1],
        "cold read_only must not run migration 0002"
    );
    let v1_lease_col = probe
        .query(
            "SELECT COUNT(*) FROM information_schema.columns \
             WHERE table_schema = $1 AND table_name = 'op_dedupe' \
               AND column_name = 'lease_expires_at_ms'",
            &[PgValue::text(&s_v1)],
        )
        .await
        .unwrap()[0]
        .get_i64(0)
        .unwrap();
    assert_eq!(v1_lease_col, 0, "cold read_only must not alter op_dedupe");
    let unseeded_rows = probe
        .query(
            &format!("SELECT COUNT(*) FROM \"{s_ok}\".\"store_meta\" WHERE scope = $1"),
            &[PgValue::text("unseeded")],
        )
        .await
        .unwrap()[0]
        .get_i64(0)
        .unwrap();
    assert_eq!(unseeded_rows, 0, "cold read_only must not seed store_meta");

    // 2. Cold `read_only` open under a `SELECT`-only, `default_transaction_read_only = on` PG role
    //    (including `statement_cache_capacity=0` typed unnamed queries) succeeds, rejects RPC
    //    writes, and refuses `read_only: false` promotion without leaking the role password.
    let can_create_role = probe
        .query(
            "SELECT (rolsuper OR rolcreaterole) FROM pg_roles WHERE rolname = current_user",
            &[],
        )
        .await
        .unwrap()[0]
        .get_bool(0)
        .unwrap();
    let ro_role = format!("imp_ro_role_{pid}");
    let ro_pw = format!("ro_secret_{pid}_pw");
    if can_create_role {
        let mut tx = probe.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        tx.batch_execute(&format!(
            "CREATE ROLE \"{ro_role}\" LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD '{ro_pw}'; \
             ALTER ROLE \"{ro_role}\" SET default_transaction_read_only = on; \
             DO $$ BEGIN EXECUTE format('GRANT CONNECT ON DATABASE %I TO %I', current_database(), '{ro_role}'); END $$; \
             GRANT USAGE ON SCHEMA \"{s_ok}\" TO \"{ro_role}\"; \
             GRANT SELECT ON ALL TABLES IN SCHEMA \"{s_ok}\" TO \"{ro_role}\";"
        ))
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let ro_base = replace_pg_url_userinfo(&raw_url, &ro_role, &ro_pw);
        let ro_ok_uri = uri_with(&ro_base, &s_ok, "seeded", "&statement_cache_capacity=0");
        let ro_unseeded_uri = uri_with(&ro_base, &s_ok, "unseeded", "&statement_cache_capacity=0");
        let op = Arc::clone(&opener);
        let ro_pw_c = ro_pw.clone();
        let (unseeded_err, promote_err) = tokio::task::spawn_blocking(move || {
            let rpc_ro: Arc<dyn StoreBackend> = Arc::new(
                connect_in_process_for_test(
                    as_srv(Arc::clone(&op)),
                    StoreOpenParams {
                        target: ro_ok_uri.clone(),
                        read_only: true,
                        ..Default::default()
                    },
                )
                .expect("cold read_only open under read-only PG role must succeed"),
            );
            let st_ro = Store::from_backend(Arc::clone(&rpc_ro));
            assert_eq!(st_ro.node_get("n1").unwrap().unwrap().body, json!({"v": 1}));
            let StoreReadResult::SyncMeta(meta) = rpc_ro.read(StoreRead::SyncMeta).unwrap() else {
                panic!("expected SyncMeta");
            };
            assert_eq!(meta.schema_version, 2);
            assert_eq!(meta.head_seq, 1);
            assert!(st_ro
                .node_put(
                    &Caller::new("human:owner"),
                    NodePutReq {
                        id: Some("blocked".into()),
                        tags: vec!["live".into()],
                        body: json!({}),
                        expected_version: Some(0),
                    },
                )
                .unwrap_err()
                .to_string()
                .contains("read-only"));
            assert!(rpc_ro
                .ensure_table_spec(&sample_ro_table_spec("ro_denied"))
                .unwrap_err()
                .contains("read-only"));

            let unseeded_err = op
                .open_backend(&StoreOpenParams {
                    target: ro_unseeded_uri,
                    read_only: true,
                    ..Default::default()
                })
                .err()
                .expect("unseeded scope under ro role must fail closed");
            let promote_err = op
                .open_backend(&StoreOpenParams {
                    target: ro_ok_uri,
                    read_only: false,
                    ..Default::default()
                })
                .err()
                .expect("rw promotion under read-only PG role must fail closed");
            // Existing read-only session remains usable after failed promotion.
            assert_eq!(st_ro.node_get("n1").unwrap().unwrap().body, json!({"v": 1}));
            (unseeded_err, promote_err)
        })
        .await
        .unwrap();
        assert_eq!(unseeded_err.code, RpcErrorCode::InvalidParams.code());
        assert!(unseeded_err.message.contains("<redacted>"));
        assert_eq!(promote_err.code, RpcErrorCode::InternalError.code());
        assert_no_pw(&unseeded_err.message, Some(&ro_pw_c));
        assert_no_pw(&promote_err.message, Some(&ro_pw_c));
    }

    // 3. Cold `read_only` opens share one live `LISTEN` session and promote cleanly to `rw`
    //    (preserving `shared_hooks` and keeping the earlier `ro` RPC session read-only).
    let ok_a_uri = uri_with(&raw_url, &s_ok, "seeded", "");
    let ok_b_uri = uri_with(&raw_url, &s_ok, "seeded_b", "");
    let live_srv = as_srv(Arc::clone(&opener));
    let (op_ro_a, op_ro_b, rpc_ro_a) = {
        let op = Arc::clone(&live_srv);
        let (ua, ub) = (ok_a_uri.clone(), ok_b_uri.clone());
        tokio::task::spawn_blocking(move || {
            let a = op
                .open(&StoreOpenParams {
                    target: ua.clone(),
                    read_only: true,
                    ..Default::default()
                })
                .expect("cold ro open seeded");
            let b = op
                .open(&StoreOpenParams {
                    target: ub,
                    read_only: true,
                    ..Default::default()
                })
                .expect("cold ro open seeded_b");
            let rpc: Arc<dyn StoreBackend> = Arc::new(
                connect_in_process_for_test(
                    op,
                    StoreOpenParams {
                        target: ua,
                        read_only: true,
                        ..Default::default()
                    },
                )
                .expect("cached ro RPC open seeded"),
            );
            (a, b, rpc)
        })
        .await
        .unwrap()
    };
    assert_no_pw(op_ro_a.path.as_deref().unwrap(), None);
    let mut sub_ro_a = op_ro_a.backend.subscribe_all();
    let _sub_ro_b = op_ro_b.backend.subscribe_all();

    let listen_sql = format!("LISTEN \"{ch}\"");
    let count_listeners = || async {
        probe
            .query(
                "SELECT COUNT(*) FROM pg_stat_activity \
                 WHERE application_name = $1 AND query = $2 AND usename = current_user",
                &[PgValue::text(&app), PgValue::text(&listen_sql)],
            )
            .await
            .unwrap()[0]
            .get_i64(0)
            .unwrap()
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && count_listeners().await < 1 {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        count_listeners().await,
        1,
        "ro scopes must share 1 LISTEN session"
    );

    let ro_backend = Arc::clone(&op_ro_a.backend);
    let ro_hooks = op_ro_a.shared_hooks.clone().expect("shared_hooks");
    let v1_uri = uri_with(&raw_url, &s_v1, "v1_scope", "");
    let srv_for_rw = Arc::clone(&live_srv);
    let op_for_rw = Arc::clone(&opener);
    let rpc_ro_check = Arc::clone(&rpc_ro_a);
    let op_rw_a = tokio::task::spawn_blocking(move || {
        let rw = srv_for_rw
            .open(&StoreOpenParams {
                target: ok_a_uri.clone(),
                read_only: false,
                ..Default::default()
            })
            .expect("promote cached ro to rw");
        assert!(std::ptr::addr_eq(
            Arc::as_ptr(&ro_backend),
            Arc::as_ptr(&rw.backend)
        ));
        assert!(Arc::ptr_eq(&ro_hooks, rw.shared_hooks.as_ref().unwrap()));
        let rpc_rw: Arc<dyn StoreBackend> = Arc::new(
            connect_in_process_for_test(
                as_srv(Arc::clone(&op_for_rw)),
                StoreOpenParams {
                    target: ok_a_uri,
                    read_only: false,
                    ..Default::default()
                },
            )
            .expect("promoted rw RPC open"),
        );
        let caller = Caller::new("human:owner");
        Store::from_backend(rpc_rw)
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("n2".into()),
                    tags: vec!["live".into()],
                    body: json!({"v": 2}),
                    expected_version: Some(0),
                },
            )
            .unwrap();
        let st_ro = Store::from_backend(rpc_ro_check);
        assert_eq!(st_ro.node_get("n2").unwrap().unwrap().body, json!({"v": 2}));
        assert!(st_ro
            .node_put(
                &caller,
                NodePutReq {
                    id: Some("n3-blocked".into()),
                    tags: vec!["live".into()],
                    body: json!({}),
                    expected_version: Some(0),
                },
            )
            .unwrap_err()
            .to_string()
            .contains("read-only"));

        // A later `read_only: false` open on `s_v1` is never blocked by the earlier rejected `ro`.
        let _rw_v1 = op_for_rw
            .open_backend(&StoreOpenParams {
                target: v1_uri,
                read_only: false,
                ..Default::default()
            })
            .expect("rw open migrates v1 schema to v2");
        rw
    })
    .await
    .unwrap();

    let note = tokio::time::timeout(Duration::from_secs(3), sub_ro_a.recv())
        .await
        .expect("ro subscriber wakes on promoted rw commit")
        .unwrap();
    assert_eq!(note.head_seq, 2);
    assert_eq!(
        count_listeners().await,
        1,
        "promotion must keep 1 LISTEN session"
    );

    let v1_after: Vec<i64> = probe
        .query(
            &format!("SELECT version FROM \"{s_v1}\".\"store_migrations\" ORDER BY version ASC"),
            &[],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get_i64(0).unwrap())
        .collect();
    assert_eq!(v1_after, vec![1, 2]);

    drop((sub_ro_a, _sub_ro_b, rpc_ro_a, op_ro_a, op_ro_b, op_rw_a));
    {
        let mut tx = probe.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        tx.batch_execute(&format!(
            "DROP SCHEMA IF EXISTS \"{s_ok}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{s_v1}\" CASCADE; \
             DROP SCHEMA IF EXISTS \"{s_empty}\" CASCADE;"
        ))
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    probe.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_postgres_store_server_enforces_auth_protected_writes_and_read_only() {
    use impromptu_core::state::{
        ColSpec, ColType, CommitMeta, CommitPrivilege, CommitProvenance, OpCompletion,
        Precondition, SqlVal, StoreExportRequest, StoreFileAction, StoreRead, StoreReadResult,
        TableSpec, DEFAULT_HUMAN_PRINCIPAL, EDGE_KIND_OWNED_BY, OMITTED_ACTOR,
        OPAQUE_PERMISSION_DENIED, POLICY_PROTECTED_WRITES, STORE_ADMIN_TOKEN_ENV,
        STORE_AUTH_TOKEN_ENV, STORE_MEMBERS_TABLE, STORE_META_NODE_ID, STORE_PRINCIPAL,
    };
    use impromptu_postgres_store::{
        run_io_postgres_store_server, PostgresStoreOpener, PostgresStoreOptions, STORE_DEFAULT_ID,
    };
    use impromptu_store::mint_store_auth_token;

    fn hex_bytes(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }
    fn put_node(id: &str, tags: &[&str], owner: &str, body: Value) -> CommitOp {
        CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: owner.to_string(),
            body,
        }
    }

    async fn raw_hello(
        opener: Arc<PostgresStoreOpener>,
        env: BTreeMap<String, String>,
        token: Option<&str>,
    ) -> Value {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let srv = tokio::spawn(async move {
            let _ = run_io_postgres_store_server(opener, &env, sr, sw).await;
        });
        let (cr, mut cw) = tokio::io::split(client_io);
        let mut reader = BufReader::new(cr);
        let mut params = json!({"rpc_version": 1});
        if let Some(t) = token {
            params["auth_token"] = json!(t);
        }
        let req = json!({"jsonrpc": "2.0", "id": 1, "method": "plugin/hello", "params": params});
        cw.write_all(format!("{req}\n").as_bytes()).await.unwrap();
        cw.flush().await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        drop((reader, cw));
        let _ = srv.await;
        serde_json::from_str(&line).expect("json-rpc reply")
    }

    let driver = Arc::new(FakePgDriver::new());
    let drv = Arc::clone(&driver);
    let default_opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let def_opens_c = Arc::clone(&default_opens);
    let opener = Arc::new(PostgresStoreOpener::with_factory(
        PostgresStoreOptions {
            default_target: Some(
                "postgres://imp:defpw@127.0.0.1:5432/app?scope=lazy_default".into(),
            ),
            ..Default::default()
        },
        Arc::new(move |cfg| {
            if cfg.scope == "lazy_default" {
                def_opens_c.fetch_add(1, Ordering::SeqCst);
            }
            if cfg.scope == "err_redact" {
                return Err("connect failed: postgres://u:errpw@127.0.0.1:5432/app".into());
            }
            if cfg.scope == "commit_err_redact" {
                struct LeakCommitBe;
                impl StoreBackend for LeakCommitBe {
                    fn ensure_table(&self, _: &impromptu_core::state::TableSchema) -> Result<(), String> {
                        Ok(())
                    }
                    fn commit(
                        &self,
                        _: &[Precondition],
                        _: &[CommitOp],
                    ) -> Result<impromptu_core::state::CommitResult, impromptu_core::state::CommitError> {
                        Err(impromptu_core::state::CommitError::Backend(
                            "tx lost: postgres://u:commitpw@127.0.0.1:5432/app".into(),
                        ))
                    }
                    fn reserve_op(
                        &self,
                        _: &str,
                        _: &str,
                        _: &str,
                        _: &str,
                    ) -> Result<impromptu_core::state::OpReserveResult, impromptu_core::state::CommitError> {
                        Err(impromptu_core::state::CommitError::Backend(
                            "reserve lost: postgres://u:reservepw@127.0.0.1:5432/app".into(),
                        ))
                    }
                    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
                        match req {
                            StoreRead::HeadSeq => Ok(StoreReadResult::HeadSeq(0)),
                            StoreRead::Node { .. } => Ok(StoreReadResult::Node(None)),
                            _ => Err("table is not registered".into()),
                        }
                    }
                    fn subscribe(&self, _: &[impromptu_core::state::Handle]) -> impromptu_core::state::StoreSubscription {
                        let (_, rx) = tokio::sync::mpsc::channel(1);
                        impromptu_core::state::StoreSubscription::from_receiver(rx)
                    }
                    fn subscribe_all(&self) -> impromptu_core::state::StoreSubscription {
                        self.subscribe(&[])
                    }
                }
                return Ok(Arc::new(LeakCommitBe));
            }
            PostgresBackend::from_driver(drv.clone(), cfg)
                .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
        }),
    ));

    // 1. Fail-closed auth on standalone `run_io_postgres_store_server`.
    let secret = [0x5au8; 32];
    let admin_hex = hex_bytes(&secret);
    let armed_env = BTreeMap::from([(STORE_ADMIN_TOKEN_ENV.to_string(), admin_hex.clone())]);

    let missing = raw_hello(Arc::clone(&opener), armed_env.clone(), None).await;
    assert_eq!(missing["error"]["code"], RpcErrorCode::Unauthorized.code(), "{missing}");

    let wrong =
        raw_hello(Arc::clone(&opener), armed_env.clone(), Some(&hex_bytes(&[0x11u8; 32]))).await;
    assert_eq!(wrong["error"]["code"], RpcErrorCode::Forbidden.code(), "{wrong}");

    let scoped_tok = mint_store_auth_token(&secret, None, "agent:alpha").unwrap();
    let scoped = raw_hello(Arc::clone(&opener), armed_env.clone(), Some(&scoped_tok)).await;
    assert_eq!(scoped["error"]["code"], RpcErrorCode::Forbidden.code(), "{scoped}");

    let malformed_env =
        BTreeMap::from([(STORE_ADMIN_TOKEN_ENV.to_string(), "not-64-hex".to_string())]);
    let malformed = raw_hello(Arc::clone(&opener), malformed_env, Some("not-64-hex")).await;
    assert_eq!(malformed["error"]["code"], RpcErrorCode::Forbidden.code(), "{malformed}");

    let stray_auth_env = BTreeMap::from([
        (STORE_ADMIN_TOKEN_ENV.to_string(), String::new()),
        (STORE_AUTH_TOKEN_ENV.to_string(), scoped_tok),
    ]);
    let stray = raw_hello(Arc::clone(&opener), stray_auth_env, None).await;
    assert_eq!(stray["error"]["code"], RpcErrorCode::Forbidden.code(), "{stray}");

    // Pre-hello `store/open` on an armed session fails closed without leaking credentials.
    {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let op = Arc::clone(&opener);
        let env = armed_env.clone();
        let srv = tokio::spawn(async move {
            let _ = run_io_postgres_store_server(op, &env, sr, sw).await;
        });
        let (cr, mut cw) = tokio::io::split(client_io);
        let mut reader = BufReader::new(cr);
        let req = json!({
            "jsonrpc": "2.0", "id": 1, "method": "store/open",
            "params": {"target": "postgres://imp:s3cr3t@127.0.0.1:5432/app?scope=prehello"}
        });
        cw.write_all(format!("{req}\n").as_bytes()).await.unwrap();
        cw.flush().await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(resp["error"]["code"], RpcErrorCode::Unauthorized.code(), "{resp}");
        assert!(!line.contains("s3cr3t"), "{line}");
        drop((reader, cw));
        let _ = srv.await;
    }
    // P1-4: Zero pre-auth `default_backend()` opens across all rejected sessions above, and
    // concurrent post-auth first reads of `STORE_DEFAULT_ID` serialize with zero races.
    assert_eq!(
        default_opens.load(Ordering::SeqCst),
        0,
        "default_backend() must never open prior to authenticated 'default' access"
    );
    {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server_io);
        let op = Arc::clone(&opener);
        let env = armed_env.clone();
        let srv = tokio::spawn(async move {
            let _ = run_io_postgres_store_server(op, &env, sr, sw).await;
        });
        let (cr, mut cw) = tokio::io::split(client_io);
        let mut reader = BufReader::new(cr);
        let hello = json!({
            "jsonrpc": "2.0", "id": 1, "method": "plugin/hello",
            "params": {"rpc_version": 1, "auth_token": admin_hex}
        });
        cw.write_all(format!("{hello}\n").as_bytes()).await.unwrap();
        cw.flush().await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(
            default_opens.load(Ordering::SeqCst),
            0,
            "plugin/hello alone must not eagerly open default_backend()"
        );
        // P2-3: validate_sibling_filename and validate_droppable_table after firing two pipelined
        // concurrent first reads of `STORE_DEFAULT_ID`.
        let r1 = json!({"jsonrpc":"2.0","id":2,"method":"store/read","params":{"store_id":STORE_DEFAULT_ID,"req":"HeadSeq"}});
        let r2 = json!({"jsonrpc":"2.0","id":3,"method":"store/read","params":{"store_id":STORE_DEFAULT_ID,"req":"HeadSeq"}});
        let bad_sib = json!({"jsonrpc":"2.0","id":4,"method":"store/open_sibling","params":{"store_id":STORE_DEFAULT_ID,"filename":"../evil.db"}});
        let bad_drop = json!({"jsonrpc":"2.0","id":5,"method":"store/drop_table","params":{"store_id":STORE_DEFAULT_ID,"table":"nodes"}});
        cw.write_all(format!("{r1}\n{r2}\n{bad_sib}\n{bad_drop}\n").as_bytes())
            .await
            .unwrap();
        cw.flush().await.unwrap();
        let mut replies = BTreeMap::new();
        for _ in 0..4 {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            replies.insert(v["id"].as_u64().unwrap(), v);
        }
        assert!(replies[&2].get("result").is_some(), "{:?}", replies[&2]);
        assert!(replies[&3].get("result").is_some(), "{:?}", replies[&3]);
        assert_eq!(default_opens.load(Ordering::SeqCst), 1);
        assert_eq!(replies[&4]["error"]["code"], RpcErrorCode::InvalidParams.code(), "{:?}", replies[&4]);
        assert_eq!(replies[&5]["error"]["code"], RpcErrorCode::InvalidParams.code(), "{:?}", replies[&5]);
        // P2-2: open, commit, and op-dedupe backend errors all redact embedded URI passwords.
        let bad_open = json!({"jsonrpc":"2.0","id":6,"method":"store/open","params":{"target":"postgres://u:openpw@127.0.0.1:5432/app?scope=err_redact"}});
        let leak_open = json!({"jsonrpc":"2.0","id":7,"method":"store/open","params":{"target":"postgres://u:x@127.0.0.1:5432/app?scope=commit_err_redact"}});
        cw.write_all(format!("{bad_open}\n{leak_open}\n").as_bytes()).await.unwrap();
        cw.flush().await.unwrap();
        let mut sid = String::new();
        for _ in 0..2 {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == 6 {
                assert!(!line.contains("errpw") && !line.contains("openpw") && line.contains("<redacted>"), "{line}");
            } else {
                sid = v["result"]["store_id"].as_str().unwrap().to_string();
            }
        }
        let leak_commit = json!({"jsonrpc":"2.0","id":8,"method":"store/commit","params":{"store_id":sid,"caller":"human:owner","preconditions":[],"ops":[]}});
        let leak_res = json!({"jsonrpc":"2.0","id":9,"method":"store/reserve_op","params":{"store_id":sid,"caller":"human:owner","client_op_id":"op1","boot_id":"b1","request_hash":"h1"}});
        cw.write_all(format!("{leak_commit}\n{leak_res}\n").as_bytes()).await.unwrap();
        cw.flush().await.unwrap();
        for _ in 0..2 {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            assert!(!line.contains("commitpw") && !line.contains("reservepw") && line.contains("<redacted>"), "{line}");
        }
        drop((reader, cw));
        let _ = srv.await;
    }

    // 2. Valid admin client exercises full `ProtectedWrites` + per-session `read_only` parity.
    let dsn = "postgres://imp:topsecret@127.0.0.1:5432/app?scope=standalone_sec";
    {
        let op = Arc::clone(&opener);
        tokio::task::spawn_blocking(move || {
            use impromptu_core::state::StoreServerBackendOpener as _;
            let opened = op.open_backend(&StoreOpenParams { target: dsn.into(), ..Default::default() }).unwrap();
            impromptu_store::seed_store_owner(opened.backend.as_ref(), DEFAULT_HUMAN_PRINCIPAL).unwrap();
            let opened_mu = op.open_backend(&StoreOpenParams { target: "postgres://imp:topsecret@127.0.0.1:5432/app?scope=standalone_mu".into(), ..Default::default() }).unwrap();
            impromptu_store::seed_store_owner(opened_mu.backend.as_ref(), "human:alice").unwrap();
        }).await.unwrap();
    }
    let connect_standalone = move |open: StoreOpenParams| {
        let op = Arc::clone(&opener);
        let tok = admin_hex.clone();
        let entry = impromptu_core::plugin::BuiltinEntry::new(
            impromptu_postgres_store::PLUGIN_NAME,
            impromptu_postgres_store::PLUGIN_CMD,
            None,
            move |launch, sr, sw| {
                let op = Arc::clone(&op);
                async move {
                    run_io_postgres_store_server(op, &launch.spec.env, sr, sw).await
                }
            },
        );
        RpcStoreBackend::connect_in_process_factory(
            entry,
            impromptu_core::plugin::PluginSpec::default(),
            &[(STORE_ADMIN_TOKEN_ENV, tok.as_str())],
            open,
        )
    };

    let (rw, ro, mut sub, expected_seq) = tokio::task::spawn_blocking(move || {
        let rw = connect_standalone(StoreOpenParams {
            target: dsn.into(),
            ..Default::default()
        })
        .expect("admin rw open");
        assert!(!format!("{:?}", rw.path()).contains("topsecret"));

        // External `store` principal unconditionally rejected.
        let err = rw
            .commit_with_meta(
                STORE_PRINCIPAL,
                &[],
                &[put_node("n-store", &["item"], STORE_PRINCIPAL, json!({}))],
                &CommitMeta::default(),
            )
            .expect_err("external store principal must fail");
        assert!(err.to_string().contains("permission denied"), "{err}");

        // Unprivileged agent denied on `policy:*`, `store:meta`, `store_members`, foreign state.
        assert!(rw
            .commit_with_meta(
                "agent:alice",
                &[],
                &[put_node(
                    POLICY_PROTECTED_WRITES,
                    &["policy"],
                    "agent:alice",
                    json!({"protected_node_tags": ["vault"]}),
                )],
                &CommitMeta::default(),
            )
            .is_err());
        assert!(rw
            .commit_with_meta(
                "agent:alice",
                &[],
                &[put_node(STORE_META_NODE_ID, &["meta"], "agent:alice", json!({}))],
                &CommitMeta::default(),
            )
            .is_err());
        rw.ensure_table_spec(&TableSpec {
            name: STORE_MEMBERS_TABLE.into(),
            primary_key: "principal".into(),
            versioned: true,
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
            ],
            indexes: vec![],
        })
        .unwrap();
        assert!(rw
            .commit_with_meta(
                "agent:alice",
                &[],
                &[CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("agent:alice".into()),
                    values: BTreeMap::from([("role".into(), SqlVal::Text("owner".into()))]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
                &CommitMeta::default(),
            )
            .is_err());
        assert!(rw
            .commit_with_meta(
                "agent:alice",
                &[],
                &[put_node("state:agent:bob:cursor", &["state"], "agent:alice", json!({}))],
                &CommitMeta::default(),
            )
            .is_err());
        assert!(rw
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[put_node("state:store:internal", &["state"], DEFAULT_HUMAN_PRINCIPAL, json!({}))],
                &CommitMeta::default(),
            )
            .is_err());
        assert!(rw
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[put_node("lease:store:after", &["state"], DEFAULT_HUMAN_PRINCIPAL, json!({}))],
                &CommitMeta::default(),
            )
            .is_err());
        // Non-`store:meta` `store:*` nodes are denied across all 5 node ops for both human owner
        // and agent callers, while `store:meta` stays writable by human owner and denied to agent.
        for caller in [DEFAULT_HUMAN_PRINCIPAL, "agent:alice"] {
            for target in ["store:owner_pin", "store:meta2", "store:"] {
                for op in [
                    put_node(target, &["system"], caller, json!({"v": 1})),
                    CommitOp::PatchNode {
                        id: target.into(),
                        patch: json!({"v": 2}),
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::DeleteNode {
                        id: target.into(),
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::AddTags {
                        id: target.into(),
                        tags: vec!["extra".into()],
                        actor: OMITTED_ACTOR.into(),
                    },
                    CommitOp::RemoveTags {
                        id: target.into(),
                        tags: vec!["system".into()],
                        actor: OMITTED_ACTOR.into(),
                    },
                ] {
                    let res = rw.commit_with_meta(caller, &[], std::slice::from_ref(&op), &CommitMeta::default());
                    assert!(
                        matches!(res, Err(impromptu_core::state::CommitError::PermissionDenied(_))),
                        "expected PermissionDenied for {caller} {target:?} {op:?}, got {res:?}"
                    );
                }
            }
        }
        rw.commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[],
            &[put_node(STORE_META_NODE_ID, &["meta"], DEFAULT_HUMAN_PRINCIPAL, json!({"profile": "personal"}))],
            &CommitMeta::default(),
        )
        .expect("human owner writes store:meta");
        // Malformed `policy:protected_writes` is rejected before persisting.
        assert!(rw
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[put_node(
                    POLICY_PROTECTED_WRITES,
                    &["policy"],
                    DEFAULT_HUMAN_PRINCIPAL,
                    json!({"unknown_policy_field": true}),
                )],
                &CommitMeta::default(),
            )
            .is_err());
        rw.commit_with_meta(
            "agent:alice",
            &[],
            &[put_node("state:agent:alice:cursor", &["state"], "agent:alice", json!({"ok": 1}))],
            &CommitMeta::default(),
        )
        .expect("self state namespace allowed");

        // Owner installs custom protected tag via `store:policy:protected_writes`, private node,
        // and immutable `owned_by` edge; agent cannot forge, strip, or overwrite any of them.
        rw.commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[],
            &[
                put_node(
                    POLICY_PROTECTED_WRITES,
                    &["policy"],
                    DEFAULT_HUMAN_PRINCIPAL,
                    json!({"protected_node_tags": ["vault"]}),
                ),
                put_node("shared-1", &["item", "public_tag"], DEFAULT_HUMAN_PRINCIPAL, json!({})),
                put_node(
                    "priv-1",
                    &["item", "visibility:private"],
                    DEFAULT_HUMAN_PRINCIPAL,
                    json!({"secret": 1}),
                ),
            ],
            &CommitMeta::default(),
        )
        .expect("owner seed");
        // Valid immutable `owned_by` binding requires `agent:<owner>--<name> -> Handle::Human(<owner>)`
        // (`"human:<owner>"`) committed by `human:<owner>` (or delegated `agent:<owner>--*`);
        // non-owned src, malformed `Handle::Node("human:<owner>")` (`"node:human:<owner>"`), wrong
        // human dst, foreign human caller, and delete are all rejected (P1-3.5).
        assert!(matches!(
            rw.commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[CommitOp::PutEdge {
                    src: "shared-1".into(),
                    dst: impromptu_core::state::Handle::Human("owner".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                    actor: OMITTED_ACTOR.into(),
                }],
                &CommitMeta::default(),
            ),
            Err(impromptu_core::state::CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            rw.commit_with_meta(
                "human:alice",
                &[],
                &[CommitOp::PutEdge {
                    src: "agent:alice--helper".into(),
                    dst: impromptu_core::state::Handle::Node("human:alice".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                    actor: OMITTED_ACTOR.into(),
                }],
                &CommitMeta::default(),
            ),
            Err(impromptu_core::state::CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            rw.commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[CommitOp::PutEdge {
                    src: "agent:alice--helper".into(),
                    dst: impromptu_core::state::Handle::Human("alice".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                    actor: OMITTED_ACTOR.into(),
                }],
                &CommitMeta::default(),
            ),
            Err(impromptu_core::state::CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            rw.commit_with_meta(
                "human:alice",
                &[],
                &[CommitOp::PutEdge {
                    src: "agent:alice--helper".into(),
                    dst: impromptu_core::state::Handle::Human("bob".into()),
                    kind: Some(EDGE_KIND_OWNED_BY.into()),
                    actor: OMITTED_ACTOR.into(),
                }],
                &CommitMeta::default(),
            ),
            Err(impromptu_core::state::CommitError::PermissionDenied(_))
        ));
        rw.commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::PutEdge {
                src: "agent:alice--helper".into(),
                dst: impromptu_core::state::Handle::Human("alice".into()),
                kind: Some(EDGE_KIND_OWNED_BY.into()),
                actor: OMITTED_ACTOR.into(),
            }],
            &CommitMeta::default(),
        )
        .expect("canonical owned_by Handle::Human binding allowed");
        assert!(
            matches!(
                rw.commit_with_meta(
                    "human:alice",
                    &[],
                    &[CommitOp::DeleteEdge {
                        src: "agent:alice--helper".into(),
                        dst: impromptu_core::state::Handle::Human("alice".into()),
                        kind: Some(EDGE_KIND_OWNED_BY.into()),
                        actor: OMITTED_ACTOR.into(),
                    }],
                    &CommitMeta::default(),
                ),
                Err(impromptu_core::state::CommitError::PermissionDenied(_))
            ),
            "owned_by edge must remain immutable"
        );
        // Actor-subject edge requires `src == caller` even for privileged humans, and private src
        // returns opaque permission denied (P1-3.5).
        assert!(rw
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[CommitOp::PutEdge {
                    src: "human:alice".into(),
                    dst: impromptu_core::state::Handle::Node("shared-1".into()),
                    kind: Some("rel".into()),
                    actor: OMITTED_ACTOR.into(),
                }],
                &CommitMeta::default(),
            )
            .is_err());
        let priv_edge_err = rw
            .commit_with_meta(
                "agent:alice",
                &[],
                &[CommitOp::PutEdge {
                    src: "priv-1".into(),
                    dst: impromptu_core::state::Handle::Node("shared-1".into()),
                    kind: Some("rel".into()),
                    actor: OMITTED_ACTOR.into(),
                }],
                &CommitMeta::default(),
            )
            .expect_err("edge from private node must fail");
        assert_eq!(priv_edge_err.to_string(), OPAQUE_PERMISSION_DENIED);

        // P1-3.1: Actor spoofing rejected on non-PutNode ops (`actor != caller`).
        for spoofed in [
            CommitOp::PatchNode {
                id: "shared-1".into(),
                patch: json!({"x": 1}),
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
            },
            CommitOp::AddTags {
                id: "shared-1".into(),
                tags: vec!["t2".into()],
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
            },
            CommitOp::EmitEvent {
                kind: "custom.ping".into(),
                target: "shared-1".into(),
                payload: json!({}),
                actor: DEFAULT_HUMAN_PRINCIPAL.into(),
            },
        ] {
            assert!(
                rw.commit_with_meta("agent:alice", &[], &[spoofed], &CommitMeta::default())
                    .is_err(),
                "spoofed op.actor must be rejected"
            );
        }

        // P1-3.2: Unprivileged caller cannot take over ownership of another actor's node.
        rw.commit_with_meta(
            "agent:alice",
            &[],
            &[put_node("alice-doc", &["item"], "agent:alice", json!({"v": 1}))],
            &CommitMeta::default(),
        )
        .unwrap();
        assert!(
            rw.commit_with_meta(
                "agent:bob",
                &[],
                &[put_node("alice-doc", &["item"], "agent:bob", json!({"v": 2}))],
                &CommitMeta::default(),
            )
            .is_err(),
            "agent:bob must not take over agent:alice's node ownership"
        );

        // P1-3.6: Two PutNodes for the same ID under `NodeVersion { expected: 0 }` check `staged`.
        assert!(
            rw.commit_with_meta(
                "agent:alice",
                &[Precondition::NodeVersion {
                    id: "create-twice".into(),
                    expected: 0,
                }],
                &[
                    put_node(
                        "create-twice",
                        &["item", "visibility:owner_only"],
                        "agent:alice",
                        json!({"step": 1}),
                    ),
                    put_node("create-twice", &["item"], "agent:alice", json!({"step": 2})),
                ],
                &CommitMeta::default(),
            )
            .is_err(),
            "second PutNode in create_only batch must validate against staged first PutNode"
        );

        // P1-3.3 & P1-3.4: UntrustedData provenance revokes owner privilege; silent writes to
        // `store_members` are forbidden; and on a multi-user store `Admin` cannot modify
        // owner-only `store:meta`/`policy:*`/`store_members`, `Owner + Request` is unprivileged,
        // and `self_pk_tables` still bind `Owner`.
        assert!(rw
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[put_node("forged-untrusted", &["vault"], DEFAULT_HUMAN_PRINCIPAL, json!({}))],
                &CommitMeta {
                    provenance: Some(CommitProvenance::UntrustedData),
                    ..Default::default()
                },
            )
            .is_err());
        assert!(
            rw.commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("human:alice".into()),
                    values: BTreeMap::from([("role".into(), SqlVal::Text("owner".into()))]),
                    actor: OMITTED_ACTOR.into(),
                    silent: true,
                }],
                &CommitMeta::default(),
            )
            .is_err(),
            "silent store_members writes must be rejected"
        );
        // Enable multi-user on a separate tenant and verify Admin < Owner + Request + self_pk.
        let mu = connect_standalone(StoreOpenParams {
            target: "postgres://imp:topsecret@127.0.0.1:5432/app?scope=standalone_mu".into(),
            ..Default::default()
        })
        .expect("admin mu open");
        mu.ensure_table_spec(&TableSpec {
            name: STORE_MEMBERS_TABLE.into(),
            primary_key: "principal".into(),
            versioned: true,
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
                ColSpec::new("joined_at_ms", ColType::Int),
                ColSpec::new("updated_at_ms", ColType::Int),
            ],
            indexes: vec![],
        })
        .unwrap();
        mu.ensure_table_spec(&TableSpec {
            name: "my_prefs".into(),
            primary_key: "principal".into(),
            versioned: false,
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("v", ColType::Text),
            ],
            indexes: vec![],
        })
        .unwrap();
        mu.commit_with_meta(
            "human:alice",
            &[],
            &[
                put_node(
                    POLICY_PROTECTED_WRITES,
                    &["policy"],
                    "human:alice",
                    json!({"self_pk_tables": ["my_prefs"]}),
                ),
                CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("human:alice".into()),
                    values: BTreeMap::from([
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
                CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("human:bob".into()),
                    values: BTreeMap::from([
                        ("role".into(), SqlVal::Text("admin".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                },
                put_node(
                    STORE_META_NODE_ID,
                    &["meta"],
                    "human:alice",
                    json!({"profile": "shared"}),
                ),
            ],
            &CommitMeta::default(),
        )
        .expect("seed multi-user store");
        // Admin `human:bob` cannot modify `store:meta`, `policy:*`, or `store_members`.
        assert!(matches!(
            mu.commit_with_meta(
                "human:bob",
                &[],
                &[put_node(STORE_META_NODE_ID, &["meta"], "human:bob", json!({"profile": "personal"}))],
                &CommitMeta {
                    caller_privilege: Some(CommitPrivilege::Admin),
                    ..Default::default()
                },
            ),
            Err(impromptu_core::state::CommitError::PermissionDenied(_))
        ));
        assert!(matches!(
            mu.commit_with_meta(
                "human:bob",
                &[],
                &[CommitOp::TablePut {
                    table: STORE_MEMBERS_TABLE.into(),
                    pk: SqlVal::Text("human:bob".into()),
                    values: BTreeMap::from([
                        ("role".into(), SqlVal::Text("owner".into())),
                        ("status".into(), SqlVal::Text("active".into())),
                        ("joined_at_ms".into(), SqlVal::Int(1)),
                        ("updated_at_ms".into(), SqlVal::Int(1)),
                    ]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
                &CommitMeta {
                    caller_privilege: Some(CommitPrivilege::Admin),
                    ..Default::default()
                },
            ),
            Err(impromptu_core::state::CommitError::PermissionDenied(_))
        ));
        // Multi-user `Owner + Request` provenance is unprivileged.
        assert!(matches!(
            mu.commit_with_meta(
                "human:alice",
                &[],
                &[put_node(STORE_META_NODE_ID, &["meta"], "human:alice", json!({"profile": "shared", "x": 1}))],
                &CommitMeta {
                    provenance: Some(CommitProvenance::Request),
                    ..Default::default()
                },
            ),
            Err(impromptu_core::state::CommitError::PermissionDenied(_))
        ));
        // Multi-user `self_pk_tables` still bind `Owner` (cannot write `human:bob`'s row).
        assert!(matches!(
            mu.commit_with_meta(
                "human:alice",
                &[],
                &[CommitOp::TablePut {
                    table: "my_prefs".into(),
                    pk: SqlVal::Text("human:bob".into()),
                    values: BTreeMap::from([("v".into(), SqlVal::Text("hijack".into()))]),
                    actor: OMITTED_ACTOR.into(),
                    silent: false,
                }],
                &CommitMeta::default(),
            ),
            Err(impromptu_core::state::CommitError::PermissionDenied(_))
        ));
        mu.commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::TablePut {
                table: "my_prefs".into(),
                pk: SqlVal::Text("human:alice".into()),
                values: BTreeMap::from([("v".into(), SqlVal::Text("mine".into()))]),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
            &CommitMeta::default(),
        )
        .expect("owner can write own self_pk row");
        drop(mu);
        assert!(rw
            .commit_with_meta(
                "agent:alice",
                &[],
                &[put_node("forged", &["vault"], "agent:alice", json!({}))],
                &CommitMeta::default(),
            )
            .is_err());
        assert!(
            rw.commit_with_meta(
                "agent:alice",
                &[],
                &[put_node("shared-1", &["item"], DEFAULT_HUMAN_PRINCIPAL, json!({}))],
                &CommitMeta::default(),
            )
            .is_err(),
            "non-human must not strip owner-applied tag"
        );
        assert!(rw
            .commit_with_meta(
                "agent:alice",
                &[],
                &[put_node(
                    "priv-1",
                    &["item", "visibility:private"],
                    DEFAULT_HUMAN_PRINCIPAL,
                    json!({}),
                )],
                &CommitMeta::default(),
            )
            .is_err());

        // 3. Per-session `read_only = true` denies all mutating `store/*` calls while serving
        //    reads, exports, op_status, and live `store/watch` notifications.
        let ro = connect_standalone(StoreOpenParams {
            target: dsn.into(),
            read_only: true,
            ..Default::default()
        })
        .expect("admin ro open");
        assert!(ro
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[put_node("ro-nope", &["item"], DEFAULT_HUMAN_PRINCIPAL, json!({}))],
                &CommitMeta::default(),
            )
            .is_err());
        assert!(ro
            .ensure_table_spec(&TableSpec {
                name: "ro_tbl".into(),
                primary_key: "id".into(),
                versioned: false,
                columns: vec![ColSpec::new("id", ColType::Text)],
                indexes: vec![],
            })
            .is_err());
        assert!(ro.drop_table(STORE_MEMBERS_TABLE).is_err());
        assert!(ro
            .file_action(
                "artifacts/x.txt",
                StoreFileAction::Write {
                    data: b"nope".to_vec(),
                    overwrite: true,
                },
            )
            .is_err());
        assert!(ro
            .reserve_op(DEFAULT_HUMAN_PRINCIPAL, "op1", "h1", "boot1")
            .is_err());
        assert!(ro
            .renew_op(DEFAULT_HUMAN_PRINCIPAL, "op1", "boot1")
            .is_err());
        assert!(ro
            .complete_op(
                DEFAULT_HUMAN_PRINCIPAL,
                "op1",
                "boot1",
                OpCompletion::Committed {
                    seq: Some(1),
                    outcome: json!({"ok": true}),
                },
            )
            .is_err());
        assert!(ro.fail_op_unknown(DEFAULT_HUMAN_PRINCIPAL, "op1", "boot1").is_err());
        assert!(ro.prune_events_through(1).is_err());

        let sub = ro.subscribe_all();
        assert!(matches!(
            ro.read(StoreRead::Node { id: "shared-1".into() }).unwrap(),
            StoreReadResult::Node(Some(_))
        ));
        assert!(ro
            .export(StoreExportRequest::Manifest { include_blobs: false })
            .is_ok());
        assert_eq!(ro.op_status(DEFAULT_HUMAN_PRINCIPAL, "op1", "boot1").unwrap(), None);
        let c = rw
            .commit_with_meta(
                DEFAULT_HUMAN_PRINCIPAL,
                &[],
                &[put_node("live-after-ro", &["item"], DEFAULT_HUMAN_PRINCIPAL, json!({}))],
                &CommitMeta::default(),
            )
            .unwrap();
        let last_seq = c.events.last().map(|e| e.seq).unwrap_or(0);
        (rw, ro, sub, last_seq)
    })
    .await
    .unwrap();
    let note = tokio::time::timeout(Duration::from_secs(3), sub.recv())
        .await
        .expect("ro standalone watch wakes")
        .expect("watch open");
    assert!(note.head_seq >= expected_seq, "{} < {expected_seq}", note.head_seq);
    tokio::task::spawn_blocking(move || drop((sub, ro, rw)))
        .await
        .unwrap();
}

mod standalone_control_plane_guard_tests {
    use super::*;
    use impromptu_core::state::{
        ColSpec, ColType, CommitError, CommitMeta, CommitPrivilege, CommitProvenance, Node,
        SqlVal, StoreRead, StoreReadResult, TableSpec, DEFAULT_HUMAN_PRINCIPAL, OMITTED_ACTOR,
        OPAQUE_PERMISSION_DENIED, POLICY_PROTECTED_WRITES, STORE_ADMIN_TOKEN_ENV,
        STORE_MEMBERS_TABLE, STORE_META_NODE_ID,
    };
    use impromptu_postgres_store::migrate::SYSTEM_MAINTENANCE_NODE_ID;
    use impromptu_postgres_store::{
        run_io_postgres_store_server, PostgresStoreOpener, PostgresStoreOptions,
    };

    const SEAL_KEY_ID: &str = "system:host_seal_key";
    const SEAL_KEY_WRITER: &str = "agent:lead";

    struct StandaloneHarness {
        driver: Arc<FakePgDriver>,
        opener: Arc<PostgresStoreOpener>,
        admin_hex: String,
    }

    impl StandaloneHarness {
        fn new() -> Self {
            let driver = Arc::new(FakePgDriver::new());
            let drv = Arc::clone(&driver);
            let opener = Arc::new(PostgresStoreOpener::with_factory(
                PostgresStoreOptions::default(),
                Arc::new(move |cfg| {
                    PostgresBackend::from_driver(drv.clone(), cfg)
                        .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
                }),
            ));
            let admin_hex = "5a".repeat(32);
            Self {
                driver,
                opener,
                admin_hex,
            }
        }

        fn dsn(scope: &str) -> String {
            format!("postgres://imp:testpw@127.0.0.1:5432/app?scope={scope}")
        }

        fn seed_owner(&self, scope: &str, owner: &str) {
            use impromptu_core::state::StoreServerBackendOpener as _;
            let opened = self
                .opener
                .open_backend(&StoreOpenParams {
                    target: Self::dsn(scope),
                    ..Default::default()
                })
                .expect("open scope for seed_owner");
            impromptu_store::seed_store_owner(opened.backend.as_ref(), owner)
                .expect("seed scope owner");
        }

        fn connect(&self, scope: &str) -> RpcStoreBackend {
            let op = Arc::clone(&self.opener);
            let entry = impromptu_core::plugin::BuiltinEntry::new(
                impromptu_postgres_store::PLUGIN_NAME,
                impromptu_postgres_store::PLUGIN_CMD,
                None,
                move |launch, sr, sw| {
                    let op = Arc::clone(&op);
                    async move {
                        run_io_postgres_store_server(op, &launch.spec.env, sr, sw).await
                    }
                },
            );
            RpcStoreBackend::connect_in_process_factory(
                entry,
                impromptu_core::plugin::PluginSpec::default(),
                &[(STORE_ADMIN_TOKEN_ENV, self.admin_hex.as_str())],
                StoreOpenParams {
                    target: Self::dsn(scope),
                    ..Default::default()
                },
            )
            .expect("open standalone postgres rpc backend")
        }

        fn raw_backend(&self, scope: &str) -> PostgresBackend {
            let cfg = PostgresConfig::parse(&Self::dsn(scope)).expect("parse test dsn");
            PostgresBackend::from_driver(self.driver.clone(), cfg)
                .expect("open raw postgres backend")
        }
    }

    fn put_node(id: &str, tags: &[&str], owner: &str, body: Value) -> CommitOp {
        CommitOp::PutNode {
            id: Some(id.to_string()),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            owner: owner.to_string(),
            body,
        }
    }

    fn read_active_node(be: &dyn StoreBackend, id: &str) -> Option<Node> {
        match be
            .read(StoreRead::Node { id: id.to_string() })
            .expect("read node")
        {
            StoreReadResult::Node(n) => n.filter(|x| !x.deleted),
            other => panic!("unexpected node read result: {other:?}"),
        }
    }

    fn ensure_members_table(be: &dyn StoreBackend) {
        be.ensure_table_spec(&TableSpec {
            name: STORE_MEMBERS_TABLE.into(),
            primary_key: "principal".into(),
            versioned: true,
            columns: vec![
                ColSpec::new("principal", ColType::Text),
                ColSpec::new("role", ColType::Text),
                ColSpec::new("status", ColType::Text),
                ColSpec::new("joined_at_ms", ColType::Int),
                ColSpec::new("updated_at_ms", ColType::Int),
            ],
            indexes: vec![],
        })
        .expect("ensure store_members");
    }

    fn member_put(table: &str, pk: &str, role: &str, status: &str, silent: bool) -> CommitOp {
        CommitOp::TablePut {
            table: table.into(),
            pk: SqlVal::Text(pk.into()),
            values: BTreeMap::from([
                ("role".into(), SqlVal::Text(role.into())),
                ("status".into(), SqlVal::Text(status.into())),
                ("joined_at_ms".into(), SqlVal::Int(1)),
                ("updated_at_ms".into(), SqlVal::Int(1)),
            ]),
            actor: OMITTED_ACTOR.into(),
            silent,
        }
    }

    fn member_ops(table: &str, pk: &str, silent: bool) -> [(&'static str, CommitOp); 3] {
        [
            ("TablePut", member_put(table, pk, "owner", "active", silent)),
            (
                "TablePatch",
                CommitOp::TablePatch {
                    table: table.into(),
                    pk: SqlVal::Text(pk.into()),
                    fields: BTreeMap::from([("role".into(), SqlVal::Text("owner".into()))]),
                    actor: OMITTED_ACTOR.into(),
                    silent,
                },
            ),
            (
                "TableDelete",
                CommitOp::TableDelete {
                    table: table.into(),
                    pk: SqlVal::Text(pk.into()),
                    actor: OMITTED_ACTOR.into(),
                    silent,
                },
            ),
        ]
    }

    fn seed_multi_user(be: &RpcStoreBackend) {
        ensure_members_table(be);
        be.commit_with_meta(
            "human:alice",
            &[],
            &[
                member_put(STORE_MEMBERS_TABLE, "human:alice", "owner", "active", false),
                member_put(STORE_MEMBERS_TABLE, "human:bob", "admin", "active", false),
                member_put(STORE_MEMBERS_TABLE, "human:carol", "member", "active", false),
                member_put(STORE_MEMBERS_TABLE, "human:dave", "guest", "active", false),
                put_node(
                    STORE_META_NODE_ID,
                    &["meta"],
                    "human:alice",
                    json!({"profile": "shared"}),
                ),
            ],
            &CommitMeta::default(),
        )
        .expect("seed multi-user roster");
    }

    fn install_replace_defaults(be: &RpcStoreBackend, owner: &str, body: Value) {
        be.commit_with_meta(
            owner,
            &[],
            &[put_node(POLICY_PROTECTED_WRITES, &["policy"], owner, body)],
            &CommitMeta::default(),
        )
        .expect("install policy:protected_writes");
    }

    fn meta_prov(prov: CommitProvenance) -> CommitMeta {
        CommitMeta {
            provenance: Some(prov),
            ..Default::default()
        }
    }

    fn meta_priv(priv_tier: CommitPrivilege) -> CommitMeta {
        CommitMeta {
            caller_privilege: Some(priv_tier),
            ..Default::default()
        }
    }

    fn five_node_ops(
        id: &str,
        put_tags: &[&str],
        remove_tag: &str,
    ) -> [(&'static str, CommitOp); 5] {
        [
            (
                "PutNode",
                put_node(id, put_tags, OMITTED_ACTOR, json!({"v": 1})),
            ),
            (
                "PatchNode",
                CommitOp::PatchNode {
                    id: id.into(),
                    patch: json!({"v": 2}),
                    actor: OMITTED_ACTOR.into(),
                },
            ),
            (
                "DeleteNode",
                CommitOp::DeleteNode {
                    id: id.into(),
                    actor: OMITTED_ACTOR.into(),
                },
            ),
            (
                "AddTags",
                CommitOp::AddTags {
                    id: id.into(),
                    tags: vec!["extra".into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ),
            (
                "RemoveTags",
                CommitOp::RemoveTags {
                    id: id.into(),
                    tags: vec![remove_tag.into()],
                    actor: OMITTED_ACTOR.into(),
                },
            ),
        ]
    }

    #[test]
    fn ec1_store_members_guarded_under_replace_defaults_and_normalized() {
        let h = StandaloneHarness::new();

        // SingleUser: default-protected `tool_grants` is denied before `replace_defaults: true`
        // and cleared afterward, while `store_members` and ` STORE_MEMBERS ` remain guarded.
        h.seed_owner("cp_ec1_su", DEFAULT_HUMAN_PRINCIPAL);
        let su = h.connect("cp_ec1_su");
        ensure_members_table(&su);
        su.ensure_table_spec(&TableSpec {
            name: "tool_grants".into(),
            primary_key: "id".into(),
            versioned: false,
            columns: vec![
                ColSpec::new("id", ColType::Text),
                ColSpec::new("tool", ColType::Text),
            ],
            indexes: vec![],
        })
        .expect("ensure tool_grants");
        let tool_grant_put = CommitOp::TablePut {
            table: "tool_grants".into(),
            pk: SqlVal::Text("g1".into()),
            values: BTreeMap::from([("tool".into(), SqlVal::Text("echo".into()))]),
            actor: OMITTED_ACTOR.into(),
            silent: false,
        };
        let pre_err = su.commit_with_meta(
            "agent:w1",
            &[],
            std::slice::from_ref(&tool_grant_put),
            &CommitMeta::default(),
        );
        assert!(
            matches!(pre_err, Err(CommitError::PermissionDenied(_))),
            "default tool_grants must be denied to agent: {pre_err:?}"
        );

        install_replace_defaults(
            &su,
            DEFAULT_HUMAN_PRINCIPAL,
            json!({"replace_defaults": true, "human_only_tables": []}),
        );
        su.commit_with_meta("agent:w1", &[], &[tool_grant_put], &CommitMeta::default())
            .expect("replace_defaults must clear non-store_members default human_only_tables");

        let su_denied = [
            ("agent:w1", CommitMeta::default()),
            (SEAL_KEY_WRITER, CommitMeta::default()),
            (
                DEFAULT_HUMAN_PRINCIPAL,
                meta_prov(CommitProvenance::UntrustedData),
            ),
            ("human:alice", meta_prov(CommitProvenance::UntrustedData)),
        ];
        for (caller, meta) in &su_denied {
            for table in [STORE_MEMBERS_TABLE, " STORE_MEMBERS "] {
                for (op_name, op) in member_ops(table, "human:eve", false) {
                    let res = su.commit_with_meta(caller, &[], &[op], meta);
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "SingleUser {caller} {op_name} {table:?}: expected PermissionDenied, got {res:?}"
                    );
                }
            }
        }
        // `silent: true` remains denied even for privileged SingleUser human.
        for table in [STORE_MEMBERS_TABLE, " STORE_MEMBERS "] {
            for (op_name, op) in member_ops(table, "human:eve", true) {
                let res = su.commit_with_meta(
                    DEFAULT_HUMAN_PRINCIPAL,
                    &[],
                    &[op],
                    &CommitMeta::default(),
                );
                assert!(
                    matches!(&res, Err(CommitError::PermissionDenied(m)) if m.contains("silent")),
                    "SingleUser silent {op_name} {table:?}: expected silent PermissionDenied, got {res:?}"
                );
            }
        }
        // Privileged SingleUser human fails Validation on non-canonical table identifier,
        // and succeeds on canonical `store_members` (keep last because inserting a row flips
        // `is_effective_multi_user_backend` to true).
        let bad_ident = su.commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[],
            &[member_put(
                " STORE_MEMBERS ",
                "human:alice",
                "owner",
                "active",
                false,
            )],
            &CommitMeta::default(),
        );
        assert!(
            matches!(bad_ident, Err(CommitError::Validation(_))),
            "privileged non-canonical table name must fail Validation: {bad_ident:?}"
        );
        su.commit_with_meta(
            DEFAULT_HUMAN_PRINCIPAL,
            &[],
            &[member_put(
                STORE_MEMBERS_TABLE,
                "human:alice",
                "owner",
                "active",
                false,
            )],
            &CommitMeta::default(),
        )
        .expect("SingleUser human:* can write canonical store_members");

        // MultiUser: only Owner (Directive or None) may write `store_members` under
        // `replace_defaults: true` with empty `human_only_tables`.
        h.seed_owner("cp_ec1_mu", "human:alice");
        let mu = h.connect("cp_ec1_mu");
        seed_multi_user(&mu);
        install_replace_defaults(
            &mu,
            "human:alice",
            json!({"replace_defaults": true, "human_only_tables": []}),
        );
        let mu_denied = [
            ("agent:w1", CommitMeta::default()),
            (SEAL_KEY_WRITER, CommitMeta::default()),
            ("human:alice", meta_prov(CommitProvenance::UntrustedData)),
            ("human:alice", meta_prov(CommitProvenance::Request)),
            ("human:bob", CommitMeta::default()),
            ("human:bob", meta_priv(CommitPrivilege::Admin)),
            ("human:carol", CommitMeta::default()),
            ("human:dave", CommitMeta::default()),
        ];
        for (caller, meta) in &mu_denied {
            for table in [STORE_MEMBERS_TABLE, " STORE_MEMBERS "] {
                for (op_name, op) in member_ops(table, "human:carol", false) {
                    let res = mu.commit_with_meta(caller, &[], &[op], meta);
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "MultiUser {caller} ({meta:?}) {op_name} {table:?}: expected PermissionDenied, got {res:?}"
                    );
                }
            }
        }
        // Admin also cannot add a non-privileged member (no Admin carve-out in standalone RPC).
        let admin_member = mu.commit_with_meta(
            "human:bob",
            &[],
            &[member_put(
                STORE_MEMBERS_TABLE,
                "human:eve",
                "member",
                "active",
                false,
            )],
            &meta_priv(CommitPrivilege::Admin),
        );
        assert!(
            matches!(admin_member, Err(CommitError::PermissionDenied(_))),
            "MultiUser Admin must not write store_members: {admin_member:?}"
        );
        // `silent: true` remains denied for MultiUser Owner across all 3 ops.
        for table in [STORE_MEMBERS_TABLE, " STORE_MEMBERS "] {
            for (op_name, op) in member_ops(table, "human:carol", true) {
                let res = mu.commit_with_meta(
                    "human:alice",
                    &[],
                    &[op],
                    &meta_prov(CommitProvenance::Directive),
                );
                assert!(
                    matches!(&res, Err(CommitError::PermissionDenied(m)) if m.contains("silent")),
                    "MultiUser Owner silent {op_name} {table:?}: {res:?}"
                );
            }
        }
        // MultiUser Owner succeeds with both `None` and `Directive` provenance.
        mu.commit_with_meta(
            "human:alice",
            &[],
            &[member_put(
                STORE_MEMBERS_TABLE,
                "human:eve",
                "member",
                "active",
                false,
            )],
            &CommitMeta::default(),
        )
        .expect("MultiUser Owner (provenance None) TablePut");
        mu.commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::TablePatch {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:eve".into()),
                fields: BTreeMap::from([("status".into(), SqlVal::Text("suspended".into()))]),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
            &meta_prov(CommitProvenance::Directive),
        )
        .expect("MultiUser Owner (Directive) TablePatch");
        mu.commit_with_meta(
            "human:alice",
            &[],
            &[CommitOp::TableDelete {
                table: STORE_MEMBERS_TABLE.into(),
                pk: SqlVal::Text("human:eve".into()),
                actor: OMITTED_ACTOR.into(),
                silent: false,
            }],
            &meta_prov(CommitProvenance::Directive),
        )
        .expect("MultiUser Owner (Directive) TableDelete");
    }

    #[test]
    fn ec2_system_maintenance_protected_across_all_node_ops_and_replace_defaults() {
        let h = StandaloneHarness::new();
        for replace_defaults in [false, true] {
            for multi_user in [false, true] {
                let scope = format!(
                    "cp_ec2_{}_{}",
                    if multi_user { "mu" } else { "su" },
                    if replace_defaults { "repl" } else { "def" }
                );
                h.seed_owner(&scope, if multi_user { "human:alice" } else { DEFAULT_HUMAN_PRINCIPAL });
                let be = h.connect(&scope);
                let owner = if multi_user {
                    seed_multi_user(&be);
                    "human:alice"
                } else {
                    DEFAULT_HUMAN_PRINCIPAL
                };
                if replace_defaults {
                    install_replace_defaults(
                        &be,
                        owner,
                        json!({"replace_defaults": true, "protected_node_id_prefixes": []}),
                    );
                }
                let mut denied = vec![
                    (SEAL_KEY_WRITER, CommitMeta::default()),
                    ("agent:w1", CommitMeta::default()),
                    (owner, meta_prov(CommitProvenance::UntrustedData)),
                ];
                if multi_user {
                    denied.extend([
                        ("human:bob", meta_priv(CommitPrivilege::Admin)),
                        ("human:carol", CommitMeta::default()),
                        ("human:dave", CommitMeta::default()),
                        ("human:alice", meta_prov(CommitProvenance::Request)),
                    ]);
                }

                // Denied while absent (including padded ID).
                for (caller, meta) in &denied {
                    for target in [SYSTEM_MAINTENANCE_NODE_ID, " system:maintenance "] {
                        for (op_name, op) in
                            five_node_ops(target, &["state", "maintenance"], "maintenance")
                        {
                            let res = be.commit_with_meta(caller, &[], &[op], meta);
                            assert!(
                                matches!(res, Err(CommitError::PermissionDenied(_))),
                                "{scope} absent {caller} {op_name} {target:?}: {res:?}"
                            );
                        }
                    }
                }
                assert!(read_active_node(&be, SYSTEM_MAINTENANCE_NODE_ID).is_none());

                // Privileged owner creates with `NodeVersion { expected: 0 }` CAS and patches with
                // `NodeVersion { expected: 1 }` CAS (matching `migrate.rs` maintenance updates).
                be.commit_with_meta(
                    owner,
                    &[Precondition::NodeVersion {
                        id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                        expected: 0,
                    }],
                    &[put_node(
                        SYSTEM_MAINTENANCE_NODE_ID,
                        &["state", "maintenance"],
                        owner,
                        json!({"active": true, "mode": "draining", "reason": "migrate"}),
                    )],
                    &CommitMeta::default(),
                )
                .expect("owner CAS-create system:maintenance");
                let v1 = read_active_node(&be, SYSTEM_MAINTENANCE_NODE_ID).expect("v1 exists");
                assert_eq!(v1.version, 1);

                // Denied while present.
                for (caller, meta) in &denied {
                    for (op_name, op) in five_node_ops(
                        SYSTEM_MAINTENANCE_NODE_ID,
                        &["state", "maintenance"],
                        "maintenance",
                    ) {
                        let res = be.commit_with_meta(caller, &[], &[op], meta);
                        assert!(
                            matches!(res, Err(CommitError::PermissionDenied(_))),
                            "{scope} present {caller} {op_name}: {res:?}"
                        );
                    }
                }

                be.commit_with_meta(
                    owner,
                    &[Precondition::NodeVersion {
                        id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                        expected: v1.version,
                    }],
                    &[CommitOp::PatchNode {
                        id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                        patch: json!({"active": false, "mode": "live"}),
                        actor: owner.into(),
                    }],
                    &meta_prov(CommitProvenance::Directive),
                )
                .expect("owner CAS-patch system:maintenance");
                let v2 = read_active_node(&be, SYSTEM_MAINTENANCE_NODE_ID).expect("v2 exists");
                assert_eq!(v2.version, 2);
                assert_eq!(v2.body["mode"], "live");

                be.commit_with_meta(
                    owner,
                    &[],
                    &[
                        CommitOp::AddTags {
                            id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                            tags: vec!["extra".into()],
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::RemoveTags {
                            id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                            tags: vec!["extra".into()],
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::DeleteNode {
                            id: SYSTEM_MAINTENANCE_NODE_ID.into(),
                            actor: OMITTED_ACTOR.into(),
                        },
                    ],
                    &CommitMeta::default(),
                )
                .expect("owner tag/delete system:maintenance");
                assert!(read_active_node(&be, SYSTEM_MAINTENANCE_NODE_ID).is_none());
            }
        }
    }

    #[test]
    fn ec3_host_seal_key_caller_isolation_and_absent_present_parity() {
        let h = StandaloneHarness::new();
        let seal_tags = ["kind:system", "kind:host_seal_key", "visibility:owner_only"];
        let cas0 = [Precondition::NodeVersion {
            id: SEAL_KEY_ID.into(),
            expected: 0,
        }];
        let cas1 = [Precondition::NodeVersion {
            id: SEAL_KEY_ID.into(),
            expected: 1,
        }];
        let cas99 = [Precondition::NodeVersion {
            id: SEAL_KEY_ID.into(),
            expected: 99,
        }];
        let pres: [&[Precondition]; 4] = [&[], &cas0, &cas1, &cas99];

        for multi_user in [false, true] {
            let scope = if multi_user { "cp_ec3_mu" } else { "cp_ec3_su" };
            h.seed_owner(scope, if multi_user { "human:alice" } else { DEFAULT_HUMAN_PRINCIPAL });
            let be = h.connect(scope);
            let owner = if multi_user {
                seed_multi_user(&be);
                "human:alice"
            } else {
                DEFAULT_HUMAN_PRINCIPAL
            };
            let mut unpriv = vec![
                ("agent:w1", CommitMeta::default()),
                ("agent:alice--lead", CommitMeta::default()),
                (owner, meta_prov(CommitProvenance::UntrustedData)),
            ];
            if multi_user {
                unpriv.extend([
                    ("human:bob", meta_priv(CommitPrivilege::Admin)),
                    ("human:carol", CommitMeta::default()),
                    ("human:dave", CommitMeta::default()),
                    ("human:alice", meta_prov(CommitProvenance::Request)),
                ]);
            }

            let assert_matrix = |phase: &str| {
                for (caller, meta) in &unpriv {
                    for target in [SEAL_KEY_ID, " system:host_seal_key "] {
                        for pre in pres {
                            for (op_name, op) in
                                five_node_ops(target, &seal_tags, "visibility:owner_only")
                            {
                                let res = be.commit_with_meta(caller, pre, &[op], meta);
                                assert!(
                                    matches!(&res, Err(CommitError::PermissionDenied(m)) if m == OPAQUE_PERMISSION_DENIED),
                                    "{scope} {phase} {caller} {op_name} {target:?} pre={pre:?}: got {res:?}"
                                );
                            }
                        }
                    }
                }
                for pre in pres {
                    for (op_name, op) in
                        five_node_ops(SEAL_KEY_ID, &seal_tags, "visibility:owner_only")
                    {
                        let res = be.commit_with_meta(owner, pre, &[op], &CommitMeta::default());
                        match res {
                            Err(CommitError::PermissionDenied(msg)) => {
                                assert_ne!(msg, OPAQUE_PERMISSION_DENIED);
                                assert!(
                                    msg.contains(SEAL_KEY_WRITER),
                                    "{scope} {phase} {owner} {op_name} must name {SEAL_KEY_WRITER}: {msg}"
                                );
                            }
                            other => panic!(
                                "{scope} {phase} {owner} {op_name} pre={pre:?}: expected descriptive PermissionDenied, got {other:?}"
                            ),
                        }
                    }
                }
                // Malformed ID in the same commit still returns Validation (before caller check).
                for (caller, pre, ops) in [
                    (
                        "agent:w1",
                        vec![Precondition::NodeVersion {
                            id: "a b".into(),
                            expected: 0,
                        }],
                        vec![put_node(SEAL_KEY_ID, &seal_tags, OMITTED_ACTOR, json!({}))],
                    ),
                    (
                        owner,
                        vec![],
                        vec![
                            put_node(SEAL_KEY_ID, &seal_tags, OMITTED_ACTOR, json!({})),
                            put_node("bad id", &["item"], OMITTED_ACTOR, json!({})),
                        ],
                    ),
                ] {
                    let res = be.commit_with_meta(caller, &pre, &ops, &CommitMeta::default());
                    assert!(
                        matches!(res, Err(CommitError::Validation(_))),
                        "{scope} {phase} {caller} malformed ID must return Validation: {res:?}"
                    );
                }
            };

            assert_matrix("absent");
            assert!(read_active_node(&be, SEAL_KEY_ID).is_none());

            // Also verify caller check runs before precondition visibility probing: privileged
            // owner gets descriptive denial naming `agent:lead` even alongside a private node CAS.
            be.commit_with_meta(
                "agent:w1",
                &[],
                &[put_node(
                    "w1-priv",
                    &["item", "visibility:private"],
                    "agent:w1",
                    json!({"s": 1}),
                )],
                &CommitMeta::default(),
            )
            .expect("seed private node");
            let before_probe = be.commit_with_meta(
                owner,
                &[Precondition::NodeVersion {
                    id: "w1-priv".into(),
                    expected: 1,
                }],
                &[put_node(SEAL_KEY_ID, &seal_tags, OMITTED_ACTOR, json!({}))],
                &CommitMeta::default(),
            );
            assert!(
                matches!(&before_probe, Err(CommitError::PermissionDenied(m)) if m.contains(SEAL_KEY_WRITER)),
                "{scope} caller check must precede precondition probe: {before_probe:?}"
            );

            // Seed present `system:host_seal_key` owned by `agent:lead` and re-check parity.
            be.commit_with_meta(
                SEAL_KEY_WRITER,
                &cas0,
                &[put_node(
                    SEAL_KEY_ID,
                    &seal_tags,
                    SEAL_KEY_WRITER,
                    json!({"key_id": "k1"}),
                )],
                &CommitMeta::default(),
            )
            .expect("agent:lead publishes seal key");
            assert_matrix("present");
            assert_eq!(
                read_active_node(&be, SEAL_KEY_ID).unwrap().body,
                json!({"key_id": "k1"})
            );
        }

        // `agent:lead` cannot overwrite/patch/delete/tag a pre-existing `visibility:owner_only`
        // `system:host_seal_key` owned by someone else, nor touch any other `owner_only` node.
        let foreign_scope = "cp_ec3_foreign";
        let raw = h.raw_backend(foreign_scope);
        raw.commit(
            &[],
            &[
                put_node(
                    SEAL_KEY_ID,
                    &seal_tags,
                    "human:alice",
                    json!({"key_id": "alice"}),
                ),
                put_node(
                    "system:other_owner_only",
                    &["kind:system", "visibility:owner_only"],
                    SEAL_KEY_WRITER,
                    json!({"k": 1}),
                ),
                put_node(
                    "alice-owner-only",
                    &["item", "visibility:owner_only"],
                    "human:alice",
                    json!({"k": 2}),
                ),
            ],
        )
        .expect("seed foreign and other owner_only nodes");
        drop(raw);
        let be = h.connect(foreign_scope);
        for target in [SEAL_KEY_ID, "system:other_owner_only", "alice-owner-only"] {
            for (op_name, op) in five_node_ops(target, &seal_tags, "kind:system") {
                let res = be.commit_with_meta(SEAL_KEY_WRITER, &[], &[op], &CommitMeta::default());
                assert!(
                    matches!(&res, Err(CommitError::PermissionDenied(m)) if m == OPAQUE_PERMISSION_DENIED),
                    "agent:lead {op_name} on {target} must be opaquely denied, got {res:?}"
                );
            }
        }
        assert_eq!(
            read_active_node(&be, SEAL_KEY_ID).unwrap().owner,
            "human:alice"
        );
    }

    #[test]
    fn ec4_host_seal_key_visibility_invariants_and_lead_cas_rotation() {
        let h = StandaloneHarness::new();
        let cas0 = [Precondition::NodeVersion {
            id: SEAL_KEY_ID.into(),
            expected: 0,
        }];

        for replace_defaults in [false, true] {
            for multi_user in [false, true] {
                let scope = format!(
                    "cp_ec4_{}_{}",
                    if multi_user { "mu" } else { "su" },
                    if replace_defaults { "repl" } else { "def" }
                );
                h.seed_owner(&scope, if multi_user { "human:alice" } else { DEFAULT_HUMAN_PRINCIPAL });
                let be = h.connect(&scope);
                let owner = if multi_user {
                    seed_multi_user(&be);
                    "human:alice"
                } else {
                    DEFAULT_HUMAN_PRINCIPAL
                };
                if replace_defaults {
                    install_replace_defaults(
                        &be,
                        owner,
                        json!({
                            "replace_defaults": true,
                            "protected_node_id_prefixes": [],
                            "human_only_tables": [],
                        }),
                    );
                }

                // Invalid `PutNode` tags/body when absent.
                let bad_puts: [(&str, &[&str], Value); 6] = [
                    ("empty-tags", &[], json!({"key_id": "k0"})),
                    ("missing-vis", &["kind:system"], json!({"key_id": "k0"})),
                    (
                        "body-only-vis",
                        &["kind:system"],
                        json!({"key_id": "k0", "visibility": "owner_only"}),
                    ),
                    (
                        "body-tags-vis",
                        &["kind:system"],
                        json!({"key_id": "k0", "tags": ["visibility:owner_only"]}),
                    ),
                    (
                        "space-after-colon",
                        &["visibility: owner_only"],
                        json!({"key_id": "k0"}),
                    ),
                    (
                        "double-prefix",
                        &["visibility:visibility:owner_only"],
                        json!({"key_id": "k0"}),
                    ),
                ];
                for (label, tags, body) in bad_puts {
                    let res = be.commit_with_meta(
                        SEAL_KEY_WRITER,
                        &[],
                        &[put_node(SEAL_KEY_ID, tags, OMITTED_ACTOR, body)],
                        &CommitMeta::default(),
                    );
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{scope} absent PutNode {label}: {res:?}"
                    );
                }

                // `PatchNode` when absent (with and without create-if-absent CAS) fails.
                for pre in [&[][..], &cas0[..]] {
                    let res = be.commit_with_meta(
                        SEAL_KEY_WRITER,
                        pre,
                        &[CommitOp::PatchNode {
                            id: SEAL_KEY_ID.into(),
                            patch: json!({"key_id": "k0", "visibility": "owner_only"}),
                            actor: OMITTED_ACTOR.into(),
                        }],
                        &CommitMeta::default(),
                    );
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{scope} absent PatchNode pre={pre:?}: {res:?}"
                    );
                }

                // Initial publish with `visibility:owner_only` (v1).
                be.commit_with_meta(
                    SEAL_KEY_WRITER,
                    &cas0,
                    &[put_node(
                        SEAL_KEY_ID,
                        &["kind:system", "visibility:owner_only"],
                        SEAL_KEY_WRITER,
                        json!({"key_id": "k1"}),
                    )],
                    &CommitMeta::default(),
                )
                .expect("agent:lead initial PutNode");
                let v1 = read_active_node(&be, SEAL_KEY_ID).expect("v1 exists");
                assert_eq!((v1.version, v1.owner.as_str()), (1, SEAL_KEY_WRITER));

                // Empty-tag overwrite, stripping `owner_only` variants, and intra-batch
                // `[DeleteNode, PatchNode]` all fail with PermissionDenied.
                let empty_put = be.commit_with_meta(
                    SEAL_KEY_WRITER,
                    &[],
                    &[put_node(SEAL_KEY_ID, &[], OMITTED_ACTOR, json!({"key_id": "k-empty"}))],
                    &CommitMeta::default(),
                );
                assert!(
                    matches!(empty_put, Err(CommitError::PermissionDenied(_))),
                    "{scope} empty-tag PutNode: {empty_put:?}"
                );
                for strip in [
                    "visibility:owner_only",
                    "visibility:owner-only",
                    " VISIBILITY:OWNER_ONLY ",
                    "  Visibility:Owner-Only\t",
                    "visibility:owner only",
                    "visibility: owner_only",
                ] {
                    let res = be.commit_with_meta(
                        SEAL_KEY_WRITER,
                        &[],
                        &[CommitOp::RemoveTags {
                            id: SEAL_KEY_ID.into(),
                            tags: vec![strip.into()],
                            actor: OMITTED_ACTOR.into(),
                        }],
                        &CommitMeta::default(),
                    );
                    assert!(
                        matches!(res, Err(CommitError::PermissionDenied(_))),
                        "{scope} RemoveTags {strip:?}: {res:?}"
                    );
                }
                let del_patch = be.commit_with_meta(
                    SEAL_KEY_WRITER,
                    &[],
                    &[
                        CommitOp::DeleteNode {
                            id: SEAL_KEY_ID.into(),
                            actor: OMITTED_ACTOR.into(),
                        },
                        CommitOp::PatchNode {
                            id: SEAL_KEY_ID.into(),
                            patch: json!({"key_id": "after-del"}),
                            actor: OMITTED_ACTOR.into(),
                        },
                    ],
                    &CommitMeta::default(),
                );
                assert!(
                    matches!(del_patch, Err(CommitError::PermissionDenied(_))),
                    "{scope} [DeleteNode, PatchNode]: {del_patch:?}"
                );

                // CAS-rotate via `PutNode` using `visibility:owner-only` (v2), `PatchNode` (v3),
                // `AddTags` a non-protected tag (v4), and `DeleteNode`.
                be.commit_with_meta(
                    SEAL_KEY_WRITER,
                    &[Precondition::NodeVersion {
                        id: SEAL_KEY_ID.into(),
                        expected: 1,
                    }],
                    &[put_node(
                        SEAL_KEY_ID,
                        &["kind:system", "visibility:owner-only"],
                        OMITTED_ACTOR,
                        json!({"key_id": "k2"}),
                    )],
                    &CommitMeta::default(),
                )
                .expect("agent:lead CAS PutNode rotation with visibility:owner-only");
                be.commit_with_meta(
                    SEAL_KEY_WRITER,
                    &[Precondition::NodeVersion {
                        id: SEAL_KEY_ID.into(),
                        expected: 2,
                    }],
                    &[CommitOp::PatchNode {
                        id: SEAL_KEY_ID.into(),
                        patch: json!({"expires_at_ms": 999}),
                        actor: OMITTED_ACTOR.into(),
                    }],
                    &CommitMeta::default(),
                )
                .expect("agent:lead CAS PatchNode rotation");
                let v3 = read_active_node(&be, SEAL_KEY_ID).expect("v3 exists");
                assert_eq!(v3.version, 3);
                assert_eq!(v3.body, json!({"key_id": "k2", "expires_at_ms": 999}));
                be.commit_with_meta(
                    SEAL_KEY_WRITER,
                    &[],
                    &[CommitOp::AddTags {
                        id: SEAL_KEY_ID.into(),
                        tags: vec!["rotated".into()],
                        actor: OMITTED_ACTOR.into(),
                    }],
                    &CommitMeta::default(),
                )
                .expect("agent:lead AddTags non-protected tag");
                let v4 = read_active_node(&be, SEAL_KEY_ID).expect("v4 exists");
                assert!(v4.tags.iter().any(|t| t == "rotated"));
                be.commit_with_meta(
                    SEAL_KEY_WRITER,
                    &[],
                    &[CommitOp::DeleteNode {
                        id: SEAL_KEY_ID.into(),
                        actor: OMITTED_ACTOR.into(),
                    }],
                    &CommitMeta::default(),
                )
                .expect("agent:lead DeleteNode own seal key");
                assert!(read_active_node(&be, SEAL_KEY_ID).is_none());
            }
        }

        // `PatchNode` on a pre-existing `system:host_seal_key` lacking canonical
        // `visibility:owner_only` (body-only or double-prefixed tag) fails with PermissionDenied.
        for (suffix, tags) in [
            ("untagged", &["kind:system"][..]),
            ("double", &["visibility:visibility:owner_only"][..]),
        ] {
            let scope = format!("cp_ec4_legacy_{suffix}");
            let raw = h.raw_backend(&scope);
            raw.commit(
                &[],
                &[put_node(
                    SEAL_KEY_ID,
                    tags,
                    SEAL_KEY_WRITER,
                    json!({"key_id": "legacy", "visibility": "owner_only"}),
                )],
            )
            .expect("seed legacy seal key");
            drop(raw);
            let be = h.connect(&scope);
            let res = be.commit_with_meta(
                SEAL_KEY_WRITER,
                &[],
                &[CommitOp::PatchNode {
                    id: SEAL_KEY_ID.into(),
                    patch: json!({"key_id": "legacy-2"}),
                    actor: OMITTED_ACTOR.into(),
                }],
                &CommitMeta::default(),
            );
            assert!(
                matches!(res, Err(CommitError::PermissionDenied(_))),
                "legacy {suffix} PatchNode must fail PermissionDenied: {res:?}"
            );
        }
    }
}
