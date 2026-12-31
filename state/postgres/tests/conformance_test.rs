//! Shared `impromptu_store::conformance` suite for `PostgresBackend` (hermetic
//! `FakePgDriver`, `RpcStoreBackend` over `PostgresStoreOpener` including
//! `store/export`, `OpDedupeLimits`, and live PostgreSQL when
//! `IMP_TEST_POSTGRES_URL` is exported).

mod support;

use impromptu_postgres_store::{
    mirror_store_backend_to_postgres, MirrorOptions, PostgresBackend, PostgresConfig,
    PostgresStoreOpener, PostgresStoreOptions,
};
use impromptu_store::conformance::{
    assert_snapshot_parity, run_conformance, run_conformance_with_clock,
    run_op_dedupe_limits_conformance, BackendCapabilities, ConformanceReport,
    CONFORMANCE_INITIAL_CLOCK_MS,
};
use impromptu_store::rpc::StoreOpenParams;
use impromptu_store::rpc_server::{
    connect_in_process_authenticated_for_test, connect_in_process_for_test, StoreServerAuth,
};
use impromptu_store::{
    mint_store_auth_token, MemoryBackend, StoreBackend, StoreExportRequest, StoreExportResult,
};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use support::{open_fake_backend, open_live_store_if_configured, FakePgDriver};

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

fn postgres_caps() -> BackendCapabilities {
    BackendCapabilities {
        persistent: true,
        has_path: false,
        is_distributed: true,
        is_remote_rpc: false,
        dynamic_table_ddl: true,
        commit_dedupe: true,
        op_reservation: true,
        prune_events: true,
        deleted_node_tags: true,
        advance_after_cursor: true,
        simulate_scratch: true,
        file_action: true,
        open_sibling: false,
        drop_table: true,
        table_revs: true,
        export: true,
        isolate_edge_kind: true,
        push_watch_filter: true,
    }
}

fn rpc_postgres_caps() -> BackendCapabilities {
    BackendCapabilities {
        persistent: true,
        has_path: true,
        is_distributed: false,
        is_remote_rpc: true,
        dynamic_table_ddl: true,
        commit_dedupe: true,
        op_reservation: true,
        prune_events: true,
        deleted_node_tags: false,
        advance_after_cursor: false,
        simulate_scratch: true,
        file_action: true,
        open_sibling: false,
        drop_table: true,
        table_revs: true,
        export: true,
        isolate_edge_kind: true,
        push_watch_filter: true,
    }
}

fn run_memory_reference() -> ConformanceReport {
    let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c = Arc::clone(&clock);
    let mem: Arc<dyn StoreBackend> =
        Arc::new(MemoryBackend::new().with_clock(Arc::new(move || c.load(Ordering::SeqCst))));
    run_conformance_with_clock(mem, memory_caps(), Some(&clock))
        .expect("MemoryBackend reference conformance")
}

#[test]
fn postgres_hermetic_conformance_and_export_parity() {
    let mem = run_memory_reference();

    let driver = Arc::new(FakePgDriver::new());
    let cfg = PostgresConfig::parse("postgres://imp@127.0.0.1:5432/app?scope=conf_src")
        .expect("parse cfg");
    let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c = Arc::clone(&clock);
    let pg = Arc::new(
        PostgresBackend::from_driver(driver.clone(), cfg)
            .expect("open fake pg")
            .with_clock(Arc::new(move || c.load(Ordering::SeqCst))),
    );
    let pg_rep = run_conformance_with_clock(pg.clone(), postgres_caps(), Some(&clock))
        .expect("PostgresBackend(hermetic) conformance");
    assert_snapshot_parity("memory", &mem.snapshot, "postgres(fake)", &pg_rep.snapshot)
        .expect("memory vs postgres(fake) snapshot parity");

    // Verify PostgresBackend::export is scope-isolated and feeds a full
    // Postgres -> Postgres streaming mirror with 100% parity (including blobs).
    let dst = open_fake_backend(
        Arc::clone(&driver),
        "postgres://imp@127.0.0.1:5432/app?scope=conf_dst",
    )
    .expect("open dst pg");
    let empty_manifest = match dst
        .export(StoreExportRequest::Manifest {
            include_blobs: true,
        })
        .expect("dst manifest")
    {
        StoreExportResult::Manifest(m) => m,
        other => panic!("expected Manifest, got {other:?}"),
    };
    assert_eq!(empty_manifest.source_kind, "postgres");
    assert_eq!(empty_manifest.active_nodes, 0);
    assert_eq!(empty_manifest.blobs, Some(0));

    let report = mirror_store_backend_to_postgres(
        pg.as_ref(),
        dst.as_ref(),
        &MirrorOptions {
            batch_size: 2,
            include_blobs: true,
            ..Default::default()
        },
    )
    .expect("mirror postgres -> postgres");
    assert!(
        report.parity_ok,
        "pg -> pg mirror parity failed: {report:?}"
    );
}

#[test]
fn postgres_rpc_conformance_and_export_authz() {
    let mem = run_memory_reference();

    let driver = Arc::new(FakePgDriver::new());
    let d = Arc::clone(&driver);
    let opener: Arc<dyn impromptu_store::StoreServerOpener> = Arc::new(
        impromptu_store::BackendStoreServerOpener::new(PostgresStoreOpener::with_factory(
            PostgresStoreOptions::default(),
            Arc::new(move |cfg| {
                PostgresBackend::from_driver(d.clone(), cfg)
                    .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
            }),
        )),
    );
    let dsn = "postgres://imp@127.0.0.1:5432/app?scope=rpc_conf";
    let rpc_pg: Arc<dyn StoreBackend> = Arc::new(
        connect_in_process_for_test(
            Arc::clone(&opener),
            StoreOpenParams {
                target: dsn.into(),
                ..Default::default()
            },
        )
        .expect("connect rpc postgres"),
    );
    let rpc_rep = run_conformance(rpc_pg, rpc_postgres_caps()).expect("RpcStoreBackend(postgres)");
    assert_snapshot_parity("memory", &mem.snapshot, "rpc(postgres)", &rpc_rep.snapshot)
        .expect("memory vs rpc(postgres) parity");

    // Scoped principal cannot invoke METHOD_STORE_EXPORT on PostgresStoreOpener.
    let secret = [9u8; 32];
    let tok = mint_store_auth_token(&secret, None, "agent:alpha").expect("mint token");
    let scoped = connect_in_process_authenticated_for_test(
        opener,
        StoreServerAuth::with_secret(secret, None).with_primary_target(dsn),
        Some(tok),
        StoreOpenParams {
            target: dsn.into(),
            ..Default::default()
        },
    )
    .expect("connect scoped rpc postgres");
    let err = scoped
        .export(StoreExportRequest::Manifest {
            include_blobs: false,
        })
        .expect_err("scoped principal must not export postgres store");
    assert!(err.contains("permission denied"), "unexpected err: {err}");

    // Standalone `run_io_postgres_store_server` (zero `impromptu_store` dep) passes the full
    // StoreBackend conformance oracle with byte-identical snapshot parity.
    let d2 = Arc::clone(&driver);
    let raw_opener = Arc::new(PostgresStoreOpener::with_factory(
        PostgresStoreOptions::default(),
        Arc::new(move |cfg| {
            PostgresBackend::from_driver(d2.clone(), cfg)
                .map(|b| Arc::new(b) as Arc<dyn StoreBackend>)
        }),
    ));
    let standalone_entry = impromptu_core::plugin::BuiltinEntry::new(
        impromptu_postgres_store::PLUGIN_NAME,
        impromptu_postgres_store::PLUGIN_CMD,
        None,
        move |launch, sr, sw| {
            let op = Arc::clone(&raw_opener);
            async move {
                impromptu_postgres_store::run_io_postgres_store_server(
                    op,
                    &launch.spec.env,
                    sr,
                    sw,
                )
                .await
            }
        },
    );
    let standalone_pg: Arc<dyn StoreBackend> = Arc::new(
        impromptu_store::RpcStoreBackend::connect_in_process_factory(
            standalone_entry,
            impromptu_core::plugin::PluginSpec::default(),
            &[],
            StoreOpenParams {
                target: "postgres://imp@127.0.0.1:5432/app?scope=standalone_conf".into(),
                ..Default::default()
            },
        )
        .expect("connect standalone rpc postgres"),
    );
    let standalone_rep =
        run_conformance(standalone_pg, rpc_postgres_caps()).expect("standalone rpc(postgres)");
    assert_snapshot_parity(
        "memory",
        &mem.snapshot,
        "standalone_rpc(postgres)",
        &standalone_rep.snapshot,
    )
    .expect("memory vs standalone_rpc(postgres) parity");
}

#[test]
fn postgres_op_dedupe_limits_conformance() {
    let driver = Arc::new(FakePgDriver::new());
    let cfg = PostgresConfig::parse("postgres://imp@127.0.0.1:5432/app?scope=dedupe_lim")
        .expect("parse cfg");
    let clock = Arc::new(AtomicI64::new(CONFORMANCE_INITIAL_CLOCK_MS));
    let c = Arc::clone(&clock);
    let pg = PostgresBackend::from_driver(driver, cfg)
        .expect("open fake pg")
        .with_clock(Arc::new(move || c.load(Ordering::SeqCst)));
    run_op_dedupe_limits_conformance(
        &pg,
        &clock,
        |lim| pg.set_dedupe_limits(lim),
        || pg.op_dedupe_len(),
    )
    .expect("PostgresBackend OpDedupeLimits conformance");
}

#[test]
fn postgres_live_conformance_and_export_if_configured() {
    let Some((_store, pg)) = open_live_store_if_configured("conformance") else {
        return;
    };
    let mem = run_memory_reference();
    let pg_rep =
        run_conformance(pg.clone(), postgres_caps()).expect("PostgresBackend(live) conformance");
    assert_snapshot_parity("memory", &mem.snapshot, "postgres(live)", &pg_rep.snapshot)
        .expect("memory vs postgres(live) snapshot parity");

    // Verify live Postgres -> Postgres streaming export/mirror round-trip.
    let (_dst_store, dst) =
        open_live_store_if_configured("conformance_dst").expect("open live dst");
    let report = mirror_store_backend_to_postgres(
        pg.as_ref(),
        dst.as_ref(),
        &MirrorOptions {
            batch_size: 3,
            include_blobs: true,
            ..Default::default()
        },
    )
    .expect("live mirror postgres -> postgres");
    assert!(
        report.parity_ok,
        "live pg -> pg mirror parity failed: {report:?}"
    );
}
