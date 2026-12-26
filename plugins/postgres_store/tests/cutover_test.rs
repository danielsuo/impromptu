//! Hermetic (and optional live `IMP_TEST_POSTGRES_URL`) tests for strict `0600`
//! env loading, config switching, atomic SQLite -> PostgreSQL `cutover` with
//! fail-closed auto-rollback, 1-command `rollback` (`reverse` and `snapshot`),
//! and the pooled `OopPgDriver` bridge.

mod support;

use impromptu_postgres_store::{
    load_strict_postgres_env_file, mirror_sqlite_to_postgres_with_opener,
    render_postgres_cutover_config, run_cutover, run_io_pg_driver_server, run_rollback,
    CutoverConfigPatch, CutoverOptions, MirrorOptions, OopPgDriver, PgDriver, PostgresBackend,
    PostgresConfig, RollbackMode, RollbackOptions, ServiceLifecycle, CUTOVER_MANIFEST_FILENAME,
    CUTOVER_MIRROR_REPORT_FILENAME, CUTOVER_STORE_BACKUP_FILENAME, ENV_POSTGRES_DIRECT_URL,
    ENV_POSTGRES_STORE_BIN, ENV_POSTGRES_URL, HAS_POSTGRES_CLIENT,
};
use impromptu_store::{
    write_store_export_ndjson, Caller, ColSpec, ColType, CommitOp, Handle, Precondition,
    RpcStoreBackend, RpcStoreOpener, SqlVal, Store, StoreBackend, StoreFileAction, StoreFileResult,
    StoreOpenParams, StoreRead, StoreReadResult, TableQuery, TableSpec,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use support::FakePgDriver;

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

fn find_bin(name: &str, cargo_env: Option<&str>) -> PathBuf {
    let exe = std::env::current_exe().ok();
    cargo_env
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| {
            exe.as_ref().and_then(|e| {
                e.ancestors()
                    .skip(1)
                    .take(6)
                    .map(|d| d.join(name))
                    .find(|p| p.is_file())
            })
        })
        .or_else(|| {
            std::env::var_os("TEST_SRCDIR")
                .and_then(|d| find_file_under(&PathBuf::from(d), name, 8))
        })
        .unwrap_or_else(|| panic!("could not locate test binary '{name}'"))
}

fn store_bin() -> PathBuf {
    find_bin(
        "impromptu-store",
        option_env!("CARGO_BIN_EXE_impromptu-store"),
    )
}

fn pg_store_bin() -> PathBuf {
    find_bin(
        "impromptu-postgres-store",
        option_env!("CARGO_BIN_EXE_impromptu-postgres-store"),
    )
}

fn open_isolated_sqlite(path: &Path) -> Store {
    let be = RpcStoreBackend::connect_stdio(
        &store_bin(),
        &[],
        &[("IMP_STORE_TARGET", "")],
        StoreOpenParams {
            target: path.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )
    .expect("open isolated sqlite via impromptu-store stdio");
    Store::from_backend(Arc::new(be))
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn sample_table_spec() -> TableSpec {
    TableSpec {
        name: "cutover_items".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec {
                name: "id".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "scope".into(),
                ty: ColType::Text,
                nullable: false,
            },
            ColSpec {
                name: "count".into(),
                ty: ColType::Int,
                nullable: false,
            },
            ColSpec {
                name: "active".into(),
                ty: ColType::Bool,
                nullable: false,
            },
            ColSpec {
                name: "meta".into(),
                ty: ColType::Json,
                nullable: true,
            },
        ],
        indexes: Vec::new(),
        versioned: true,
    }
}

fn make_item_put(id: &str, scope: &str, count: i64, active: bool) -> CommitOp {
    let mut values = BTreeMap::new();
    values.insert("id".into(), SqlVal::Text(id.into()));
    values.insert("scope".into(), SqlVal::Text(scope.into()));
    values.insert("count".into(), SqlVal::Int(count));
    values.insert("active".into(), SqlVal::Bool(active));
    values.insert("meta".into(), SqlVal::Json(json!({"tag": id})));
    CommitOp::TablePut {
        table: "cutover_items".into(),
        pk: SqlVal::Text(id.into()),
        values,
        actor: "human:owner".into(),
        silent: false,
    }
}

fn seed_sqlite_store(db_path: &Path) -> u64 {
    let store = open_isolated_sqlite(db_path);
    let caller = Caller::new("human:owner");
    store.ensure_table_spec(&sample_table_spec()).unwrap();
    store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("t-1".into()),
                    tags: vec!["task".into(), "status:todo".into()],
                    owner: "human:owner".into(),
                    body: json!({"title": "seed task"}),
                },
                CommitOp::PutNode {
                    id: Some("m-1".into()),
                    tags: vec!["message".into()],
                    owner: "human:owner".into(),
                    body: json!({"body": "hello"}),
                },
                CommitOp::PutNode {
                    id: Some("gone-1".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({"body": "delete me"}),
                },
                CommitOp::PutEdge {
                    actor: "human:owner".into(),
                    src: "m-1".into(),
                    dst: Handle::parse("node:t-1").unwrap(),
                    kind: Some("about".into()),
                },
                make_item_put("r1", "alpha", 7, true),
            ],
        )
        .unwrap();
    let res = store
        .commit_as(
            &caller,
            &[Precondition::NodeVersion {
                id: "gone-1".into(),
                expected: 1,
            }],
            &[CommitOp::DeleteNode {
                id: "gone-1".into(),
                actor: "human:owner".into(),
            }],
        )
        .unwrap();
    // Prune the earliest event so events_floor_seq > 0 is preserved across round-trip.
    store.backend().prune_events_through(1).unwrap();
    store
        .backend()
        .file_action(
            "blobs/seed.bin",
            StoreFileAction::Write {
                data: b"seed-blob-payload".to_vec(),
                overwrite: true,
            },
        )
        .unwrap();
    res.head_seq
}

fn read_head_seq(store: &Store) -> u64 {
    match store.read(StoreRead::HeadSeq).unwrap() {
        StoreReadResult::HeadSeq(s) => s,
        other => panic!("expected HeadSeq, got {other:?}"),
    }
}

fn read_node_exists(store: &Store, id: &str) -> bool {
    match store.read(StoreRead::Node { id: id.into() }).unwrap() {
        StoreReadResult::Node(n) => n.is_some(),
        other => panic!("expected Node, got {other:?}"),
    }
}

fn read_blob(store: &Store, rel: &str) -> Option<Vec<u8>> {
    match store
        .backend()
        .file_action(rel, StoreFileAction::Read)
        .unwrap()
    {
        StoreFileResult::Bytes { data } => data,
        other => panic!("expected Bytes, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn strict_env_file_and_cutover_config_render_enforce_secret_confinement() {
    let tmp = tempfile::tempdir().unwrap();
    let secret = "env_secret_452_xyz";
    let env_path = tmp.path().join("postgres.env");
    fs::write(
        &env_path,
        format!(
            "# comment\n\
             ; systemd comment\n\
             IMP_POSTGRES_URL='postgres://imp:{secret}@db.example.com:6543/app?sslmode=verify-full'\n\
             IMP_POSTGRES_DIRECT_URL=\"postgres://imp:{secret}@direct.example.com:5432/app\"\n\
             export IMP_POSTGRES_STORE_BIN=/opt/bin/impromptu-postgres-store\n\
             UNRELATED_SECRET=ignored\n"
        ),
    )
    .unwrap();

    set_mode(&env_path, 0o644);
    let err = load_strict_postgres_env_file(&env_path).expect_err("0644 must fail");
    assert!(err.contains("0644") && !err.contains(secret), "{err}");

    set_mode(&env_path, 0o600);
    let parsed = load_strict_postgres_env_file(&env_path).unwrap();
    assert_eq!(parsed.len(), 3);
    assert!(parsed[ENV_POSTGRES_URL].contains(secret));
    assert!(parsed[ENV_POSTGRES_DIRECT_URL].contains("direct.example.com"));
    assert_eq!(
        parsed[ENV_POSTGRES_STORE_BIN],
        "/opt/bin/impromptu-postgres-store"
    );

    set_mode(&env_path, 0o400);
    assert_eq!(load_strict_postgres_env_file(&env_path).unwrap(), parsed);

    let link = tmp.path().join("link.env");
    std::os::unix::fs::symlink(&env_path, &link).unwrap();
    let lerr = load_strict_postgres_env_file(&link).expect_err("symlink must fail");
    assert!(lerr.contains("symlink"), "{lerr}");

    let bad = tmp.path().join("bad.env");
    fs::write(&bad, format!("IMP_POSTGRES_URL='unterminated_{secret}\n")).unwrap();
    set_mode(&bad, 0o600);
    let berr = load_strict_postgres_env_file(&bad).expect_err("unterminated quote must fail");
    assert!(!berr.contains(secret), "{berr}");

    let raw_cfg = "# keep my comment\n\
                   [store]\n\
                   backend = \"sqlite\"\n\
                   path = \"/var/lib/imp/store.db\"\n\
                   poll_ms = 50\n\
                   \n\
                   [bridge]\n\
                   store_path = \"/var/lib/imp/store.db\"\n\
                   enabled = true\n\
                   \n\
                   [remote_bridge]\n\
                   store_path = \"postgres://pg@/app?host=/run/pg\"\n";
    let rendered = render_postgres_cutover_config(
        raw_cfg,
        &CutoverConfigPatch {
            schema: Some("impromptu".into()),
            scope: Some("prod".into()),
            sslmode: Some("verify-full".into()),
            statement_cache_capacity: Some(0),
            max_connections: Some(12),
            strip_store_path_sections: vec!["bridge".into(), "remote_bridge".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(rendered.contains("# keep my comment"));
    assert!(rendered.contains("backend = \"postgres\""));
    assert!(!rendered.contains("/var/lib/imp/store.db"));
    assert!(rendered.contains("postgres://pg@/app?host=/run/pg"));
    assert!(rendered.contains("schema = \"impromptu\""));
    assert!(rendered.contains("scope = \"prod\""));
    assert!(rendered.contains("statement_cache_capacity = 0"));
    assert!(rendered.contains("max_connections = 12"));

    for leaky in [
        format!("[store]\npath = \"postgres://u:{secret}@127.0.0.1/db\"\n"),
        format!("[store]\n[store.postgres]\ntarget = \"host=127.0.0.1 password={secret}\"\n"),
    ] {
        let rerr = render_postgres_cutover_config(&leaky, &CutoverConfigPatch::default())
            .expect_err("must reject embedded password");
        assert!(!rerr.contains(secret), "{rerr}");
    }
    assert!(render_postgres_cutover_config(
        raw_cfg,
        &CutoverConfigPatch {
            max_connections: Some(0),
            ..Default::default()
        }
    )
    .is_err());
}

#[cfg(unix)]
#[test]
fn cutover_auto_rolls_back_on_failures_and_supports_lossless_reverse_and_snapshot_rollback() {
    let tmp = tempfile::tempdir().unwrap();
    let secret = "cutover_pw_452_topsecret";
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let db_path = state_dir.join("store.db");
    let seed_head = seed_sqlite_store(&db_path);
    set_mode(&db_path, 0o600);

    // Mirror the real SQLite store into an in-memory FakePgDriver PostgresBackend to obtain
    // an authentic MirrorReport and a post-cutover NDJSON export stream.
    let fake_drv = Arc::new(FakePgDriver::new());
    let pg_cfg = PostgresConfig::parse("postgres://imp@127.0.0.1:5432/app?sslmode=disable")
        .unwrap()
        .with_pg_schema("impromptu")
        .unwrap()
        .with_listen_enabled(false);
    let pg_be = Arc::new(PostgresBackend::from_driver(fake_drv, pg_cfg).unwrap());
    let opener = RpcStoreOpener::default().with_store_bin(store_bin());
    let good_report = mirror_sqlite_to_postgres_with_opener(
        &db_path,
        &opener,
        &pg_be,
        &MirrorOptions {
            include_blobs: true,
            batch_size: 2,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(good_report.parity_ok, "{good_report:?}");
    assert_eq!(good_report.events_seq, seed_head);
    assert_eq!(good_report.mirrored_blobs, 1);

    // Simulate post-cutover writes on PostgreSQL (new node, ORM row, and blob).
    let pg_store = Store::from_backend(Arc::clone(&pg_be) as Arc<dyn StoreBackend>);
    let caller = Caller::new("human:owner");
    let post_res = pg_store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("post-1".into()),
                    tags: vec!["message".into()],
                    owner: "human:owner".into(),
                    body: json!({"body": "written on postgres"}),
                },
                make_item_put("r2", "beta", 42, false),
            ],
        )
        .unwrap();
    assert!(post_res.head_seq > seed_head);
    pg_be
        .file_action(
            "blobs/post.bin",
            StoreFileAction::Write {
                data: b"post-cutover-blob".to_vec(),
                overwrite: true,
            },
        )
        .unwrap();
    let mut ndjson_bytes = Vec::new();
    write_store_export_ndjson(pg_be.as_ref(), 2, true, &mut ndjson_bytes).unwrap();
    let ndjson_path = tmp.path().join("export.ndjson");
    fs::write(&ndjson_path, &ndjson_bytes).unwrap();

    let cfg_path = tmp.path().join("config.toml");
    let orig_cfg = format!(
        "[store]\nbackend = \"sqlite\"\npath = \"{}\"\n[bridge]\nstore_path = \"{}\"\n",
        db_path.display(),
        db_path.display()
    );
    fs::write(&cfg_path, &orig_cfg).unwrap();

    let env_file = tmp.path().join("postgres.env");
    fs::write(
        &env_file,
        format!("IMP_POSTGRES_URL='postgres://imp:{secret}@127.0.0.1:55499/app?sslmode=disable'\n"),
    )
    .unwrap();
    set_mode(&env_file, 0o600);

    let report_file = tmp.path().join("stub_report.json");
    let argv_log = tmp.path().join("stub_argv.log");
    let fail_export_flag = tmp.path().join("fail_export");
    let stub_pg = tmp.path().join("fake-pg-store");
    fs::write(
        &stub_pg,
        format!(
            "#!/usr/bin/env bash\n\
             set -euo pipefail\n\
             printf '%s\\n' \"$*\" >> '{argv}'\n\
             for a in \"$@\"; do\n\
               if [[ \"$a\" == \"mirror\" ]]; then\n\
                 cat '{rep}'\n\
                 exit 0\n\
               elif [[ \"$a\" == \"export-ndjson\" ]]; then\n\
                 if [[ -f '{fail}' ]]; then echo 'export boom' >&2; exit 1; fi\n\
                 cat '{ndjson}'\n\
                 exit 0\n\
               fi\n\
             done\n\
             exit 2\n",
            argv = argv_log.display(),
            rep = report_file.display(),
            fail = fail_export_flag.display(),
            ndjson = ndjson_path.display(),
        ),
    )
    .unwrap();
    set_mode(&stub_pg, 0o755);

    let events_log = tmp.path().join("lifecycle.log");
    let make_lc = |smoke: &str| {
        ServiceLifecycle {
        quiesce_cmd: Some(format!("echo quiesce >> '{}'", events_log.display())),
        stop_cmd: Some(format!("echo stop >> '{}'", events_log.display())),
        start_cmd: Some(format!(
            "if grep -q 'backend = \"postgres\"' '{}'; then echo start:pg >> '{}'; else echo start:sqlite >> '{}'; fi",
            cfg_path.display(),
            events_log.display(),
            events_log.display()
        )),
        smoke_cmd: Some(smoke.to_string()),
        ..Default::default()
    }
    };
    let make_opts = |bk: &str, smoke: &str| CutoverOptions {
        source_store: db_path.clone(),
        config_path: cfg_path.clone(),
        env_file: env_file.clone(),
        backup_dir: tmp.path().join(bk),
        patch: CutoverConfigPatch {
            schema: Some("impromptu".into()),
            scope: Some("default".into()),
            strip_store_path_sections: vec!["bridge".into()],
            ..Default::default()
        },
        lifecycle: make_lc(smoke),
        batch_size: 10,
        freeze_sqlite: true,
        pg_store_bin: Some(stub_pg.clone()),
        sqlite_store_bin: Some(store_bin()),
    };

    // 1. parity_ok = false -> abort & restart SQLite without switching config.
    let mut bad_parity = good_report.clone();
    bad_parity.parity_ok = false;
    fs::write(&report_file, serde_json::to_vec(&bad_parity).unwrap()).unwrap();
    fs::write(&events_log, "").unwrap();
    let r1 = run_cutover(&make_opts("bk-parity", "true")).unwrap();
    assert!(
        !r1.ok && r1.rolled_back && r1.status == "rolled_back",
        "{r1:?}"
    );
    assert_eq!(r1.failure_stage.as_deref(), Some("mirror_parity"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig_cfg);
    assert_eq!(file_mode(&db_path), 0o600);
    assert_eq!(
        fs::read_to_string(&events_log).unwrap(),
        "quiesce\nstop\nstart:sqlite\n"
    );

    // 2. head_seq drift between backup and mirror (even with parity_ok=true) -> abort & rollback.
    let mut drifted = good_report.clone();
    drifted.source_events_seq += 1;
    drifted.events_seq += 1;
    fs::write(&report_file, serde_json::to_vec(&drifted).unwrap()).unwrap();
    fs::write(&events_log, "").unwrap();
    let r2 = run_cutover(&make_opts("bk-drift", "true")).unwrap();
    assert!(!r2.ok && r2.rolled_back, "{r2:?}");
    assert_eq!(r2.failure_stage.as_deref(), Some("mirror_parity"));
    assert!(r2.error.as_deref().unwrap().contains("head_seq drifted"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig_cfg);

    // 3. Post-cutover smoke failure -> stop PG, unfreeze SQLite, restore config, restart SQLite.
    fs::write(&report_file, serde_json::to_vec(&good_report).unwrap()).unwrap();
    fs::write(&events_log, "").unwrap();
    let r3 = run_cutover(&make_opts("bk-smoke", "echo 'smoke fail' >&2; exit 1")).unwrap();
    assert!(!r3.ok && r3.rolled_back, "{r3:?}");
    assert_eq!(r3.failure_stage.as_deref(), Some("smoke"));
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig_cfg);
    assert_eq!(file_mode(&db_path), 0o600);
    assert_eq!(
        fs::read_to_string(&events_log).unwrap(),
        "quiesce\nstop\nstart:pg\nstop\nstart:sqlite\n"
    );

    // 4. Successful cutover -> config switched, SQLite frozen 0400, zero secrets in artifacts/argv.
    fs::write(&events_log, "").unwrap();
    let bk_ok = tmp.path().join("bk-ok");
    let r4 = run_cutover(&make_opts("bk-ok", "true")).unwrap();
    assert!(
        r4.ok && r4.parity_ok && r4.sqlite_frozen && !r4.rolled_back,
        "{r4:?}"
    );
    assert_eq!(r4.backup_head_seq, seed_head);
    assert_eq!(r4.mirrored_head_seq, Some(seed_head));
    assert_eq!(file_mode(&db_path), 0o400);
    let switched_cfg = fs::read_to_string(&cfg_path).unwrap();
    assert!(switched_cfg.contains("backend = \"postgres\""));
    assert!(!switched_cfg.contains("store_path"));
    assert!(!switched_cfg.contains(secret));
    for artifact in [
        bk_ok.join(CUTOVER_MANIFEST_FILENAME),
        bk_ok.join(CUTOVER_MIRROR_REPORT_FILENAME),
        argv_log.clone(),
    ] {
        let txt = fs::read_to_string(&artifact).unwrap();
        assert!(
            !txt.contains(secret),
            "secret leaked in {}",
            artifact.display()
        );
    }
    assert_eq!(file_mode(&bk_ok.join(CUTOVER_MANIFEST_FILENAME)), 0o600);
    // Refuses to overwrite an existing backup_dir manifest.
    assert!(run_cutover(&make_opts("bk-ok", "true")).is_err());

    // 5. Failed reverse rollback aborts before swap and restarts previous PG service.
    fs::write(&fail_export_flag, "1").unwrap();
    fs::write(&events_log, "").unwrap();
    let rb_fail = run_rollback(&RollbackOptions {
        backup_dir: bk_ok.clone(),
        mode: RollbackMode::Reverse,
        env_file: None,
        lifecycle: make_lc("true"),
        batch_size: 10,
        pg_store_bin: Some(stub_pg.clone()),
        sqlite_store_bin: Some(store_bin()),
    })
    .unwrap();
    assert!(
        !rb_fail.ok && rb_fail.status == "rollback_aborted",
        "{rb_fail:?}"
    );
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), switched_cfg);
    assert_eq!(file_mode(&db_path), 0o400);
    assert_eq!(fs::read_to_string(&events_log).unwrap(), "stop\nstart:pg\n");
    fs::remove_file(&fail_export_flag).unwrap();

    // 6. Lossless reverse rollback restores post-cutover node, ORM row, blob, floor & head_seq.
    fs::write(&events_log, "").unwrap();
    let rb_rev = run_rollback(&RollbackOptions {
        backup_dir: bk_ok.clone(),
        mode: RollbackMode::Reverse,
        env_file: None,
        lifecycle: make_lc("true"),
        batch_size: 10,
        pg_store_bin: Some(stub_pg.clone()),
        sqlite_store_bin: Some(store_bin()),
    })
    .unwrap();
    assert!(rb_rev.ok && rb_rev.parity_ok, "{rb_rev:?}");
    assert_eq!(rb_rev.restored_head_seq, post_res.head_seq);
    assert_eq!(rb_rev.restored_blobs, 2);
    assert!(rb_rev.archived_prev_dir.is_some());
    assert!(bk_ok.join(CUTOVER_STORE_BACKUP_FILENAME).is_file());
    assert_eq!(fs::read_to_string(&cfg_path).unwrap(), orig_cfg);
    assert_eq!(file_mode(&db_path), 0o600);
    {
        let restored = open_isolated_sqlite(&db_path);
        assert_eq!(read_head_seq(&restored), post_res.head_seq);
        assert!(read_node_exists(&restored, "t-1"));
        assert!(read_node_exists(&restored, "post-1"));
        assert!(!read_node_exists(&restored, "gone-1"));
        assert_eq!(
            read_blob(&restored, "blobs/seed.bin").as_deref(),
            Some(b"seed-blob-payload".as_slice())
        );
        assert_eq!(
            read_blob(&restored, "blobs/post.bin").as_deref(),
            Some(b"post-cutover-blob".as_slice())
        );
        let rows = match restored
            .read(StoreRead::TableQuery {
                table: "cutover_items".into(),
                query: TableQuery::new().limit(50),
            })
            .unwrap()
        {
            StoreReadResult::TableRows(r) => r,
            other => panic!("expected TableRows, got {other:?}"),
        };
        assert_eq!(rows.len(), 2);
        let next = restored
            .commit_as(
                &caller,
                &[],
                &[CommitOp::PutNode {
                    id: Some("after-rb".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({"ok": true}),
                }],
            )
            .unwrap();
        assert_eq!(next.head_seq, post_res.head_seq + 1);
    }

    // 7. Snapshot rollback restores exact pre-cutover store.db.bak + blobs.bak.
    let rb_snap = run_rollback(&RollbackOptions {
        backup_dir: bk_ok.clone(),
        mode: RollbackMode::Snapshot,
        env_file: None,
        lifecycle: ServiceLifecycle {
            offline: true,
            ..Default::default()
        },
        batch_size: 10,
        pg_store_bin: None,
        sqlite_store_bin: None,
    })
    .unwrap();
    assert!(
        rb_snap.ok && rb_snap.restored_head_seq == seed_head,
        "{rb_snap:?}"
    );
    assert_eq!(rb_snap.restored_blobs, 1);
    {
        let snapped = open_isolated_sqlite(&db_path);
        assert_eq!(read_head_seq(&snapped), seed_head);
        assert!(read_node_exists(&snapped, "t-1"));
        assert!(!read_node_exists(&snapped, "post-1"));
        assert!(read_blob(&snapped, "blobs/post.bin").is_none());
        assert_eq!(
            read_blob(&snapped, "blobs/seed.bin").as_deref(),
            Some(b"seed-blob-payload".as_slice())
        );
    }

    // 8. Tampered store.db.bak fails closed on snapshot rollback.
    fs::write(bk_ok.join(CUTOVER_STORE_BACKUP_FILENAME), b"corrupt").unwrap();
    let terr = run_rollback(&RollbackOptions {
        backup_dir: bk_ok,
        mode: RollbackMode::Snapshot,
        env_file: None,
        lifecycle: ServiceLifecycle {
            offline: true,
            ..Default::default()
        },
        batch_size: 10,
        pg_store_bin: None,
        sqlite_store_bin: None,
    })
    .expect_err("tampered backup must fail closed");
    assert!(terr.contains("sha256 mismatch"), "{terr}");
}

#[test]
fn oop_pg_driver_duplex_roundtrips_commits_orm_blobs_and_export() {
    let io_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let fake = Arc::new(FakePgDriver::new());
    let cfg = PostgresConfig::parse("postgres://imp:pw_in_pipe@127.0.0.1:5432/app?sslmode=disable")
        .unwrap()
        .with_pg_schema("oop_schema")
        .unwrap()
        .with_listen_enabled(true);
    let drv = io_rt.block_on(async {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(client_io);
        let (sr, sw) = tokio::io::split(server_io);
        let fake_srv = Arc::clone(&fake);
        tokio::spawn(async move {
            let _ = run_io_pg_driver_server(sr, sw, move |got_cfg| {
                assert_eq!(got_cfg.password(), Some("pw_in_pipe"));
                assert_eq!(got_cfg.pg_schema, "oop_schema");
                Ok(Arc::clone(&fake_srv) as Arc<dyn PgDriver>)
            })
            .await;
        });
        OopPgDriver::connect_io(cr, cw, cfg.clone()).await.unwrap()
    });

    let be = Arc::new(PostgresBackend::from_driver(Arc::new(drv), cfg).unwrap());
    let store = Store::from_backend(Arc::clone(&be) as Arc<dyn StoreBackend>);
    let caller = Caller::new("human:owner");
    store.ensure_table_spec(&sample_table_spec()).unwrap();
    let c = store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("n-oop".into()),
                    tags: vec!["note".into()],
                    owner: "human:owner".into(),
                    body: json!({"via": "oop_driver"}),
                },
                make_item_put("k1", "s1", 99, true),
            ],
        )
        .unwrap();
    assert!(c.head_seq >= 1);
    assert!(read_node_exists(&store, "n-oop"));
    be.file_action(
        "blobs/oop.bin",
        StoreFileAction::Write {
            data: vec![0, 1, 2, 253, 254, 255],
            overwrite: true,
        },
    )
    .unwrap();
    assert_eq!(
        read_blob(&store, "blobs/oop.bin"),
        Some(vec![0, 1, 2, 253, 254, 255])
    );
    let mut out = Vec::new();
    let manifest = write_store_export_ndjson(be.as_ref(), 10, true, &mut out).unwrap();
    assert_eq!(manifest.active_nodes, 1);
    assert_eq!(manifest.blobs, Some(1));
    assert!(!out.is_empty());
    drop(store);
    drop(be);
}

#[cfg(unix)]
#[test]
fn live_postgres_cutover_oop_driver_and_reverse_rollback_if_configured() {
    if !HAS_POSTGRES_CLIENT {
        return;
    }
    let Some(raw_url) = std::env::var("IMP_TEST_POSTGRES_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    else {
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let schema = format!("imp_cut_{}", std::process::id());
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let db_path = state_dir.join("store.db");
    let seed_head = seed_sqlite_store(&db_path);
    set_mode(&db_path, 0o600);

    let cfg_path = tmp.path().join("config.toml");
    fs::write(
        &cfg_path,
        format!(
            "[store]\nbackend = \"sqlite\"\npath = \"{}\"\n",
            db_path.display()
        ),
    )
    .unwrap();
    let env_file = tmp.path().join("postgres.env");
    fs::write(&env_file, format!("IMP_POSTGRES_URL='{raw_url}'\n")).unwrap();
    set_mode(&env_file, 0o600);

    let bk_dir = tmp.path().join("backup");
    let cut = run_cutover(&CutoverOptions {
        source_store: db_path.clone(),
        config_path: cfg_path.clone(),
        env_file: env_file.clone(),
        backup_dir: bk_dir.clone(),
        patch: CutoverConfigPatch {
            schema: Some(schema.clone()),
            scope: Some("default".into()),
            ..Default::default()
        },
        lifecycle: ServiceLifecycle {
            offline: true,
            ..Default::default()
        },
        batch_size: 50,
        freeze_sqlite: true,
        pg_store_bin: Some(pg_store_bin()),
        sqlite_store_bin: Some(store_bin()),
    })
    .unwrap();
    assert!(cut.ok && cut.parity_ok && cut.sqlite_frozen, "{cut:?}");
    assert_eq!(cut.mirrored_head_seq, Some(seed_head));

    // Write a post-cutover commit & blob through the real `impromptu-postgres-store driver` child.
    let pg_cfg = PostgresConfig::parse(&raw_url)
        .unwrap()
        .with_pg_schema(&schema)
        .unwrap()
        .with_scope("default")
        .unwrap();
    let oop = OopPgDriver::new(pg_store_bin(), Vec::new(), pg_cfg.clone()).unwrap();
    let be = Arc::new(PostgresBackend::from_driver(Arc::new(oop), pg_cfg).unwrap());
    let store = Store::from_backend(Arc::clone(&be) as Arc<dyn StoreBackend>);
    let caller = Caller::new("human:owner");
    let post = store
        .commit_as(
            &caller,
            &[],
            &[
                CommitOp::PutNode {
                    id: Some("live-post".into()),
                    tags: vec!["message".into()],
                    owner: "human:owner".into(),
                    body: json!({"live": true}),
                },
                make_item_put("live-r2", "gamma", 123, true),
            ],
        )
        .unwrap();
    be.file_action(
        "blobs/live.bin",
        StoreFileAction::Write {
            data: b"live-pg-blob".to_vec(),
            overwrite: true,
        },
    )
    .unwrap();
    drop(store);
    drop(be);

    // Lossless reverse rollback back to SQLite.
    let rb = run_rollback(&RollbackOptions {
        backup_dir: bk_dir,
        mode: RollbackMode::Reverse,
        env_file: None,
        lifecycle: ServiceLifecycle {
            offline: true,
            ..Default::default()
        },
        batch_size: 50,
        pg_store_bin: Some(pg_store_bin()),
        sqlite_store_bin: Some(store_bin()),
    })
    .unwrap();
    assert!(rb.ok && rb.parity_ok, "{rb:?}");
    assert_eq!(rb.restored_head_seq, post.head_seq);
    assert_eq!(rb.restored_blobs, 2);

    let restored = open_isolated_sqlite(&db_path);
    assert_eq!(read_head_seq(&restored), post.head_seq);
    assert!(read_node_exists(&restored, "live-post"));
    assert!(!read_node_exists(&restored, "gone-1"));
    assert_eq!(
        read_blob(&restored, "blobs/live.bin").as_deref(),
        Some(b"live-pg-blob".as_slice())
    );
}
