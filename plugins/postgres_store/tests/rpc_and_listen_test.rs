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
        op.open(&StoreOpenParams {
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
        "postgres://u1:p1@h1:5432/db1?sslmode=prefer&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h2:5432/db1?sslmode=prefer&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5433/db1?sslmode=prefer&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db2?sslmode=prefer&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u2:p1@h1:5432/db1?sslmode=prefer&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p2@h1:5432/db1?sslmode=prefer&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=prefer&channel_binding=prefer&notify_channel=ch1&options=endpoint%3Dep-2&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=verify-full&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=prefer&sslrootcert=%2Fetc%2Fssl%2Fca2.pem&channel_binding=prefer&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=prefer&channel_binding=require&notify_channel=ch1&poll_ms=0",
        "postgres://u1:p1@h1:5432/db1?sslmode=prefer&channel_binding=prefer&notify_channel=ch2&poll_ms=0",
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
            .open(&StoreOpenParams {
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
