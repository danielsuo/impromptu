//! End-to-end `LISTEN/NOTIFY` push, Neon scale-to-zero / Supabase Session Pooler socket-drop
//! reconnect + high-water `events.seq` catch-up, Transaction Pooler (`:6543`) poll fallback, and
//! typed `store/*` `core::rpc` server (in-process duplex + Unix socket + `plugin/hello`
//! handshake) tests for `plugins/postgres_store`.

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
    let srv = tokio::spawn(async move {
        let _ = run_unix_store_server(PLUGIN_NAME, Some("0.1.0"), opener, &srv_sock).await;
    });
    assert!(
        wait_until(Duration::from_secs(3), || sock.exists()).await,
        "unix store server did not create socket"
    );

    // Default store seeded from `[store.postgres]` (`scope = "cfg_default"`).
    let sock_for_clients = sock.clone();
    let cfg_str = cfg_path.to_string_lossy().into_owned();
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
                config_path: Some(cfg_str),
            },
        )
        .unwrap();
        // Explicit `read_only = true` fails closed with InvalidParams.
        assert!(RpcStoreBackend::connect_unix(
            &sock_for_clients,
            StoreOpenParams {
                target: "default".into(),
                scope: Some("tenant-ro".into()),
                read_only: true,
                ..Default::default()
            },
        )
        .is_err());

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
    // shared by rpc_a + rpc_a_shared) + 1 (`tenant-beta`) = 3.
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
        run_io_postgres_store_server, PostgresStoreOpener, PostgresStoreOptions,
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
    let opts = PostgresStoreOptions::default()
        .with_config_path(Some(cfg_path.clone()))
        .with_store_initializer(Some(init));
    let opener = Arc::new(PostgresStoreOpener::with_factory(
        opts,
        Arc::new(move |cfg| {
            if cfg.scope == "boom" {
                return Err("dial failed: postgres://u:leakpw@db.example.com:5432/app".into());
            }
            PostgresBackend::from_driver(drv_c.clone(), cfg)
                .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
        }),
    ));

    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server_io);
    let srv = tokio::spawn(async move {
        let _ = run_io_postgres_store_server(opener, &BTreeMap::new(), sr, sw).await;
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
