//! Regression and performance-plan tests for PostgreSQL ORM `ORDER BY` B-tree compatibility
//! (omitting `NULLS FIRST`/`NULLS LAST` on physically `NOT NULL` columns and avoiding redundant
//! PK tie-breakers) and `ensure_table` index DDL elision (avoiding table `ShareLock`s on
//! unchanged repeat calls, column-only evolution, and multi-scope registration).

#[path = "."]
mod support_env {
    pub(super) use crate as impromptu_postgres_store;
    #[path = "support/mod.rs"]
    pub(super) mod support;
}

use crate::driver::{PgDriver, PgError, PgIsolation, PgListener, PgRow, PgTx, PgValue};
use crate::orm::{ensure_table_with_affinity_tx, table_query_projected_tx};
use crate::{mirror_store_backend_to_postgres, MirrorOptions, PostgresBackend, PostgresConfig};
use async_trait::async_trait;
use impromptu_store::{
    ColSpec, ColType, CommitOp, IndexSpec, MemoryBackend, OrderBy, SqlVal, Store, StoreBackend,
    StoreRead, StoreReadResult, TableQuery, TableSpec,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use support_env::support::{open_fake_store, FakePgDriver};

#[derive(Clone, Default)]
struct SqlLog {
    queries: Arc<Mutex<Vec<String>>>,
    executes: Arc<Mutex<Vec<String>>>,
    meta_ops: Arc<Mutex<Vec<String>>>,
    ddls: Arc<Mutex<Vec<String>>>,
    begin_txs: Arc<Mutex<Vec<PgIsolation>>>,
}

impl SqlLog {
    fn clear(&self) {
        self.queries.lock().unwrap().clear();
        self.executes.lock().unwrap().clear();
        self.meta_ops.lock().unwrap().clear();
        self.ddls.lock().unwrap().clear();
        self.begin_txs.lock().unwrap().clear();
    }

    fn queries(&self) -> Vec<String> {
        self.queries.lock().unwrap().clone()
    }

    fn executes(&self) -> Vec<String> {
        self.executes.lock().unwrap().clone()
    }

    fn meta_ops(&self) -> Vec<String> {
        self.meta_ops.lock().unwrap().clone()
    }

    fn record_meta_op(&self, sql: &str, params: &[PgValue]) {
        if sql.contains("key = 'head_seq' RETURNING value") {
            self.meta_ops.lock().unwrap().push("head_seq".into());
        } else if sql.contains("\"store_meta\"")
            && sql.contains("VALUES ($1, $2, '1')")
            && sql.contains(".value::BIGINT + 1")
        {
            if let Some(PgValue::Text(Some(k))) = params.get(1) {
                self.meta_ops.lock().unwrap().push(k.clone());
            }
        }
    }

    fn ddls(&self) -> Vec<String> {
        self.ddls.lock().unwrap().clone()
    }

    fn begin_txs(&self) -> Vec<PgIsolation> {
        self.begin_txs.lock().unwrap().clone()
    }

    fn create_index_ddls(&self) -> Vec<String> {
        self.ddls()
            .into_iter()
            .filter(|s| {
                let t = s.trim_start();
                t.starts_with("CREATE INDEX") || t.starts_with("CREATE UNIQUE INDEX")
            })
            .collect()
    }
}

#[derive(Clone)]
struct RecordingDriver<D> {
    inner: Arc<D>,
    log: SqlLog,
}

impl RecordingDriver<FakePgDriver> {
    fn new() -> (Self, SqlLog) {
        Self::wrap(Arc::new(FakePgDriver::new()))
    }
}

impl<D> RecordingDriver<D> {
    fn wrap(inner: Arc<D>) -> (Self, SqlLog) {
        let log = SqlLog::default();
        (
            Self {
                inner,
                log: log.clone(),
            },
            log,
        )
    }
}

struct RecordingTx {
    inner: Box<dyn PgTx>,
    log: SqlLog,
}

#[async_trait]
impl PgTx for RecordingTx {
    async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        self.log.queries.lock().unwrap().push(sql.to_string());
        self.log.record_meta_op(sql, params);
        self.inner.query(sql, params).await
    }

    async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        self.log.executes.lock().unwrap().push(sql.to_string());
        self.log.record_meta_op(sql, params);
        self.inner.execute(sql, params).await
    }

    async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
        self.log.ddls.lock().unwrap().push(sql.to_string());
        self.inner.batch_execute(sql).await
    }

    async fn commit(self: Box<Self>) -> Result<(), PgError> {
        self.inner.commit().await
    }

    async fn rollback(self: Box<Self>) -> Result<(), PgError> {
        self.inner.rollback().await
    }
}

#[async_trait]
impl<D: PgDriver + 'static> PgDriver for RecordingDriver<D> {
    async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        self.log.queries.lock().unwrap().push(sql.to_string());
        self.inner.query(sql, params).await
    }

    async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        self.log.executes.lock().unwrap().push(sql.to_string());
        self.log.record_meta_op(sql, params);
        self.inner.execute(sql, params).await
    }

    async fn begin_tx(&self, isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError> {
        self.log.begin_txs.lock().unwrap().push(isolation);
        let inner = self.inner.begin_tx(isolation).await?;
        Ok(Box::new(RecordingTx {
            inner,
            log: self.log.clone(),
        }))
    }

    async fn listen(&self, channel: &str) -> Result<Box<dyn PgListener>, PgError> {
        self.inner.listen(channel).await
    }

    async fn close(&self) {
        self.inner.close().await;
    }
}

fn open_recording_store(
    dsn: &str,
) -> (
    Store,
    Arc<PostgresBackend>,
    Arc<RecordingDriver<FakePgDriver>>,
    SqlLog,
) {
    let (drv, log) = RecordingDriver::new();
    let drv = Arc::new(drv);
    let cfg = PostgresConfig::parse(dsn).expect("parse dsn");
    let backend = Arc::new(PostgresBackend::from_driver(drv.clone(), cfg).expect("open backend"));
    let store = Store::from_backend(backend.clone());
    (store, backend, drv, log)
}

fn sample_spec(name: &str) -> TableSpec {
    TableSpec {
        name: name.into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("score", ColType::Int),
            ColSpec::nullable("note", ColType::Text),
        ],
        indexes: vec![
            IndexSpec::new(format!("idx_{name}_score"), vec!["score".into()]),
            IndexSpec::new(format!("idx_{name}_note"), vec!["note".into()]),
        ],
        versioned: true,
    }
}

fn put_sample_row(store: &Store, table: &str, id: &str, score: i64, note: Option<&str>) {
    store
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: table.into(),
                pk: SqlVal::Text(id.into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text(id.into())),
                    ("score".into(), SqlVal::Int(score)),
                    (
                        "note".into(),
                        note.map_or(SqlVal::Null, |s| SqlVal::Text(s.into())),
                    ),
                ]),
                actor: "human:test".into(),
                silent: false,
            }],
        )
        .expect("insert row");
}

fn query_ids(backend: &PostgresBackend, spec: &TableSpec, query: TableQuery) -> Vec<String> {
    let res = backend
        .try_read_table_spec(
            spec,
            StoreRead::TableQuery {
                table: spec.name.clone(),
                query,
            },
        )
        .expect("table query")
        .expect("table exists");
    let StoreReadResult::TableRows(rows) = res else {
        panic!("expected TableRows, got {res:?}");
    };
    rows.into_iter()
        .map(|r| match r.columns.get("id") {
            Some(SqlVal::Text(s)) => s.clone(),
            other => panic!("expected Text id, got {other:?}"),
        })
        .collect()
}

fn last_select_sql(log: &SqlLog, table: &str) -> String {
    log.queries()
        .into_iter()
        .rev()
        .find(|q| q.contains(&format!("\"{table}\"")) && q.contains("ORDER BY"))
        .unwrap_or_else(|| {
            panic!(
                "no ORDER BY query recorded for {table}: {:?}",
                log.queries()
            )
        })
}

#[test]
fn order_by_omits_nulls_and_redundant_pk_for_not_null_cols_and_keeps_nullable_parity() {
    let (store, backend, drv, log) =
        open_recording_store("postgres://imp@127.0.0.1:5432/app?scope=ord_s1");
    let spec = sample_spec("ord_items");
    store.ensure_table_spec(&spec).expect("ensure_table");

    put_sample_row(&store, "ord_items", "r1", 10, Some("b"));
    put_sample_row(&store, "ord_items", "r2", 20, Some("a"));
    put_sample_row(&store, "ord_items", "r3", 20, None);
    // Bump r1 version so version order differs from id order.
    put_sample_row(&store, "ord_items", "r1", 10, Some("b"));

    // 1. NOT NULL PK DESC: bare `"id" DESC`, no NULLS LAST, no duplicate `, "id" ASC`.
    log.clear();
    let ids = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::desc("id")),
    );
    assert_eq!(ids, vec!["r3", "r2", "r1"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"id\" DESC LIMIT"),
        "expected bare PK DESC without NULLS/tie-breaker, got: {sql}"
    );

    // 2. NOT NULL PK ASC: bare `"id" ASC`, no NULLS FIRST, no duplicate `, "id" ASC`.
    log.clear();
    let ids = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::asc("id")),
    );
    assert_eq!(ids, vec!["r1", "r2", "r3"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"id\" ASC LIMIT"),
        "expected bare PK ASC without NULLS/tie-breaker, got: {sql}"
    );

    // 3. NOT NULL non-PK column DESC / ASC: bare dir + single `, "id" ASC` tie-breaker.
    log.clear();
    let ids = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::desc("score")),
    );
    assert_eq!(ids, vec!["r2", "r3", "r1"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"score\" DESC, \"id\" ASC LIMIT"),
        "expected bare score DESC + PK tie-breaker, got: {sql}"
    );

    log.clear();
    let ids = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::asc("score")),
    );
    assert_eq!(ids, vec!["r1", "r2", "r3"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"score\" ASC, \"id\" ASC LIMIT"),
        "expected bare score ASC + PK tie-breaker, got: {sql}"
    );

    // 4. Multi-column order_by already containing PK must not append duplicate `, "id" ASC`.
    log.clear();
    let ids = query_ids(
        &backend,
        &spec,
        TableQuery::new()
            .order_by(OrderBy::desc("score"))
            .order_by(OrderBy::desc("id")),
    );
    assert_eq!(ids, vec!["r3", "r2", "r1"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"score\" DESC, \"id\" DESC LIMIT"),
        "expected no duplicate PK tie-breaker, got: {sql}"
    );

    // 5. System NOT NULL columns `version` and `updated_at`: bare DESC / ASC + PK tie-breaker.
    log.clear();
    let ids = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::desc("version")),
    );
    assert_eq!(ids, vec!["r1", "r2", "r3"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"version\" DESC, \"id\" ASC LIMIT"),
        "expected bare version DESC, got: {sql}"
    );

    log.clear();
    let _ = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::asc("updated_at")),
    );
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"updated_at\" ASC, \"id\" ASC LIMIT"),
        "expected bare updated_at ASC, got: {sql}"
    );

    // 6. Nullable column keeps SQLite/MemoryBackend NULLS parity (ASC NULLS FIRST, DESC NULLS LAST).
    log.clear();
    let ids = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::asc("note")),
    );
    assert_eq!(ids, vec!["r3", "r2", "r1"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"note\" ASC NULLS FIRST, \"id\" ASC LIMIT"),
        "expected nullable ASC NULLS FIRST, got: {sql}"
    );

    log.clear();
    let ids = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::desc("note")),
    );
    assert_eq!(ids, vec!["r1", "r2", "r3"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"note\" DESC NULLS LAST, \"id\" ASC LIMIT"),
        "expected nullable DESC NULLS LAST, got: {sql}"
    );

    // 7. Projected vs. stored nullability mismatches (both directions) & missing projected columns.
    // (a) NOT NULL stored column `score` projected as nullable in `requested` -> still bare DESC.
    let mut proj_score_nullable = spec.clone();
    proj_score_nullable.columns[1].nullable = true;
    log.clear();
    let ids = query_ids(
        &backend,
        &proj_score_nullable,
        TableQuery::new().order_by(OrderBy::desc("score")),
    );
    assert_eq!(ids, vec!["r2", "r3", "r1"]);
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"score\" DESC, \"id\" ASC LIMIT"),
        "stored NOT NULL projected nullable must still emit bare DESC: {sql}"
    );

    // (b) Nullable stored column `note` projected as non-nullable in `requested` -> still emits
    //     ASC NULLS FIRST / DESC NULLS LAST (derived from `stored`).
    let mut proj_note_non_null = spec.clone();
    proj_note_non_null.columns[2].nullable = false;
    log.clear();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        // Query with IS NOT NULL so decode succeeds while still asserting ORDER BY SQL emitted
        // from `stored`'s nullability.
        let q = TableQuery::new()
            .filter(impromptu_store::Filter::is_not_null("note"))
            .order_by(OrderBy::desc("note"));
        let rows = table_query_projected_tx(
            tx.as_mut(),
            "public",
            "ord_s1",
            &proj_note_non_null,
            &spec,
            &q,
        )
        .await
        .expect("projected query");
        assert_eq!(rows.len(), 2);
        tx.rollback().await.unwrap();
    });
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY \"note\" DESC NULLS LAST, \"id\" ASC LIMIT"),
        "stored nullable projected NOT NULL must still emit DESC NULLS LAST: {sql}"
    );

    // (c) Missing projected columns fall back to `requested` nullability.
    let mut proj_extra = spec.clone();
    proj_extra
        .columns
        .push(ColSpec::nullable("missing_null", ColType::Text));
    proj_extra
        .columns
        .push(ColSpec::new("missing_nn", ColType::Text));
    log.clear();
    let _ = query_ids(
        &backend,
        &proj_extra,
        TableQuery::new().order_by(OrderBy::asc("missing_null")),
    );
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY NULL::TEXT ASC NULLS FIRST, \"id\" ASC LIMIT"),
        "missing nullable column must fall back to requested NULLS FIRST: {sql}"
    );

    log.clear();
    let _ = query_ids(
        &backend,
        &proj_extra,
        TableQuery::new().order_by(OrderBy::desc("missing_nn")),
    );
    let sql = last_select_sql(&log, "ord_items");
    assert!(
        sql.contains("ORDER BY '' DESC, \"id\" ASC LIMIT"),
        "missing NOT NULL column must fall back to requested bare DESC: {sql}"
    );

    // (d) Unversioned stored table projected as versioned ordering by `version`/`updated_at`.
    let unv_stored = TableSpec {
        name: "unv_items".into(),
        primary_key: "id".into(),
        columns: vec![ColSpec::new("id", ColType::Text)],
        indexes: Vec::new(),
        versioned: false,
    };
    let mut unv_req = unv_stored.clone();
    unv_req.versioned = true;
    store.ensure_table_spec(&unv_stored).expect("ensure unv");
    store
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "unv_items".into(),
                pk: SqlVal::Text("u1".into()),
                values: BTreeMap::from([("id".into(), SqlVal::Text("u1".into()))]),
                actor: "human:test".into(),
                silent: false,
            }],
        )
        .unwrap();
    log.clear();
    let _ = query_ids(
        &backend,
        &unv_req,
        TableQuery::new().order_by(OrderBy::desc("version")),
    );
    let sql = last_select_sql(&log, "unv_items");
    assert!(
        sql.contains("ORDER BY 1::BIGINT DESC, \"id\" ASC LIMIT"),
        "projected version on unversioned stored table must emit bare DESC: {sql}"
    );
}

#[test]
fn fake_pg_driver_enforces_postgres_default_null_ordering_for_bare_asc_and_desc() {
    let driver = Arc::new(FakePgDriver::new());
    let (store, _backend) = open_fake_store(
        driver.clone(),
        "postgres://imp@127.0.0.1:5432/app?scope=fnull",
    );
    let spec = sample_spec("fnull_tbl");
    store.ensure_table_spec(&spec).unwrap();
    put_sample_row(&store, "fnull_tbl", "a", 1, Some("alpha"));
    put_sample_row(&store, "fnull_tbl", "b", 2, None);
    put_sample_row(&store, "fnull_tbl", "c", 3, Some("zeta"));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        // PostgreSQL default: bare ASC = NULLS LAST, bare DESC = NULLS FIRST.
        let asc_rows = driver
            .query(
                "SELECT \"id\" FROM \"public\".\"fnull_tbl\" WHERE \"scope\" = $1 ORDER BY \"note\" ASC LIMIT $2",
                &[PgValue::text("fnull"), PgValue::int64(10)],
            )
            .await
            .unwrap();
        let asc_ids: Vec<String> = asc_rows.iter().map(|r| r.get_text(0).unwrap()).collect();
        assert_eq!(asc_ids, vec!["a", "c", "b"], "bare ASC must put NULLs last");

        let desc_rows = driver
            .query(
                "SELECT \"id\" FROM \"public\".\"fnull_tbl\" WHERE \"scope\" = $1 ORDER BY \"note\" DESC LIMIT $2",
                &[PgValue::text("fnull"), PgValue::int64(10)],
            )
            .await
            .unwrap();
        let desc_ids: Vec<String> = desc_rows.iter().map(|r| r.get_text(0).unwrap()).collect();
        assert_eq!(
            desc_ids,
            vec!["b", "c", "a"],
            "bare DESC must put NULLs first"
        );
    });
}

#[test]
fn ensure_table_skips_existing_indexes_and_handles_evolution_refinement_multiscope_and_drop() {
    let (store_a, backend_a, drv, log) =
        open_recording_store("postgres://imp@127.0.0.1:5432/app?scope=ddl_a");
    let spec_v1 = sample_spec("ddl_items");

    // 1. Initial ensure_table creates table + both declared indexes.
    log.clear();
    store_a.ensure_table_spec(&spec_v1).expect("v1");
    let idx_ddls = log.create_index_ddls();
    assert_eq!(idx_ddls.len(), 2, "initial ensure_table: {idx_ddls:?}");

    // 2. Unchanged repeat ensure_table emits 0 DDL statements (0 CREATE INDEX).
    log.clear();
    store_a.ensure_table_spec(&spec_v1).expect("v1 repeat");
    assert!(
        log.ddls().is_empty(),
        "repeat ensure_table must emit 0 DDL statements, got: {:?}",
        log.ddls()
    );

    // 3. Column-only addition emits ALTER TABLE ADD COLUMN and 0 CREATE INDEX statements.
    let mut spec_v2 = spec_v1.clone();
    spec_v2
        .columns
        .push(ColSpec::nullable("tag", ColType::Text));
    log.clear();
    store_a.ensure_table_spec(&spec_v2).expect("v2 add col");
    assert_eq!(log.create_index_ddls().len(), 0, "{:?}", log.ddls());
    assert_eq!(
        log.ddls().len(),
        1,
        "expected only 1 ALTER TABLE: {:?}",
        log.ddls()
    );
    assert!(log.ddls()[0].starts_with("ALTER TABLE "));

    // 4. Adding a new index emits ONLY that new index.
    let mut spec_v3 = spec_v2.clone();
    spec_v3
        .indexes
        .push(IndexSpec::new("idx_ddl_items_tag", vec!["tag".into()]));
    log.clear();
    store_a.ensure_table_spec(&spec_v3).expect("v3 add idx");
    let v3_idx = log.create_index_ddls();
    assert_eq!(v3_idx.len(), 1, "expected only new index DDL: {v3_idx:?}");
    assert!(v3_idx[0].contains("\"idx_ddl_items_tag\""), "{v3_idx:?}");

    // 5. Second scope registering an already-indexed shared physical table skips existing
    //    indexes while creating any newly declared index.
    let backend_b = Arc::new(backend_a.with_scope("ddl_b").expect("scope b"));
    log.clear();
    backend_b.ensure_table_spec(&spec_v3).expect("scope b same");
    assert_eq!(
        log.create_index_ddls().len(),
        0,
        "scope b with existing indexes must emit 0 CREATE INDEX: {:?}",
        log.ddls()
    );

    let backend_c = Arc::new(backend_a.with_scope("ddl_c").expect("scope c"));
    let mut spec_c = spec_v3.clone();
    spec_c.indexes.push(IndexSpec::new(
        "idx_ddl_items_score_tag",
        vec!["score".into(), "tag".into()],
    ));
    log.clear();
    backend_c
        .ensure_table_spec(&spec_c)
        .expect("scope c new idx");
    let c_idx = log.create_index_ddls();
    assert_eq!(
        c_idx.len(),
        1,
        "scope c must emit only new index: {c_idx:?}"
    );
    assert!(
        c_idx[0].contains("\"idx_ddl_items_score_tag\""),
        "{c_idx:?}"
    );

    // 6. Affinity refinement: Int -> Bool emits 0 CREATE INDEX; Text -> Json drops B-tree index
    //    and recreates ONLY the refined JSON index as GIN (col jsonb_path_ops).
    let legacy_spec = TableSpec {
        name: "ref_items".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("enabled", ColType::Int),
            ColSpec::new("payload", ColType::Text),
            ColSpec::new("label", ColType::Text),
        ],
        indexes: vec![
            IndexSpec::new("idx_ref_enabled", vec!["enabled".into()]),
            IndexSpec::new("idx_ref_payload", vec!["payload".into()]),
            IndexSpec::new("idx_ref_label", vec!["label".into()]),
        ],
        versioned: true,
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        ensure_table_with_affinity_tx(tx.as_mut(), "public", "ddl_a", &legacy_spec, true, 100)
            .await
            .expect("affinity seed");
        tx.commit().await.unwrap();
    });

    // Int -> Bool only: 0 CREATE INDEX, 0 DROP INDEX.
    let mut bool_only = legacy_spec.clone();
    bool_only.columns[1].ty = ColType::Bool;
    log.clear();
    store_a
        .ensure_table_spec(&bool_only)
        .expect("refine Int -> Bool");
    assert!(
        log.create_index_ddls().is_empty(),
        "Int -> Bool must emit 0 CREATE INDEX: {:?}",
        log.ddls()
    );
    assert!(
        !log.ddls().iter().any(|s| s.starts_with("DROP INDEX")),
        "Int -> Bool must emit 0 DROP INDEX: {:?}",
        log.ddls()
    );

    // Re-seed affinity-inferred Text column and refine Text -> Json: must DROP B-tree and recreate
    // ONLY `idx_ref_payload` as GIN (skipping `idx_ref_enabled` and `idx_ref_label`).
    let mut legacy_json = legacy_spec.clone();
    legacy_json.name = "ref_json_items".into();
    legacy_json.indexes = vec![
        IndexSpec::new("idx_rj_enabled", vec!["enabled".into()]),
        IndexSpec::new("idx_rj_payload", vec!["payload".into()]),
        IndexSpec::new("idx_rj_label", vec!["label".into()]),
    ];
    rt.block_on(async {
        let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await.unwrap();
        ensure_table_with_affinity_tx(tx.as_mut(), "public", "ddl_a", &legacy_json, true, 100)
            .await
            .expect("affinity seed json");
        tx.commit().await.unwrap();
    });
    let mut exact_json = legacy_json.clone();
    exact_json.columns[1].ty = ColType::Bool;
    exact_json.columns[2].ty = ColType::Json;
    log.clear();
    store_a
        .ensure_table_spec(&exact_json)
        .expect("refine Text -> Json");
    let json_idx = log.create_index_ddls();
    assert_eq!(
        json_idx.len(),
        1,
        "Text -> Json must recreate only dropped JSON index: {:?}",
        log.ddls()
    );
    assert!(
        json_idx[0].contains("\"idx_rj_payload\"")
            && json_idx[0].contains("USING GIN (\"payload\" jsonb_path_ops)"),
        "expected GIN recreation, got: {json_idx:?}"
    );
    assert!(
        log.ddls()
            .iter()
            .any(|s| s.contains("DROP INDEX IF EXISTS") && s.contains("\"idx_rj_payload\"")),
        "expected DROP INDEX before GIN recreation: {:?}",
        log.ddls()
    );

    // 7. drop_table followed by ensure_table recreates physical table + all indexes.
    assert!(backend_a.drop_table("ref_json_items").expect("drop"));
    log.clear();
    store_a
        .ensure_table_spec(&exact_json)
        .expect("recreate after drop");
    assert!(
        log.ddls()
            .iter()
            .any(|s| s.starts_with("CREATE TABLE IF NOT EXISTS")),
        "expected CREATE TABLE after drop: {:?}",
        log.ddls()
    );
    assert_eq!(
        log.create_index_ddls().len(),
        3,
        "expected all 3 indexes recreated after drop: {:?}",
        log.create_index_ddls()
    );

    // 8. Mirror parity smoke: affinity-inferred mirror followed by authoritative ensure_table works.
    let mem = Arc::new(MemoryBackend::new());
    let src = Store::from_backend(mem.clone());
    src.ensure_table_spec(&spec_v1).unwrap();
    put_sample_row(&src, "ddl_items", "m1", 42, Some("ok"));
    let (_, mir_tgt, _, mir_log) =
        open_recording_store("postgres://imp@127.0.0.1:5432/app?scope=mir_s");
    let rep =
        mirror_store_backend_to_postgres(mem.as_ref(), mir_tgt.as_ref(), &MirrorOptions::default())
            .expect("mirror");
    assert!(rep.parity_ok, "{rep:#?}");
    mir_log.clear();
    mir_tgt
        .ensure_table_spec(&spec_v1)
        .expect("post-mirror ensure");
    assert!(
        mir_log.create_index_ddls().is_empty(),
        "post-mirror repeat ensure_table must emit 0 CREATE INDEX: {:?}",
        mir_log.ddls()
    );
}

#[cfg(feature = "postgres-client")]
#[test]
fn live_postgres_btree_backward_scan_gin_refinement_and_zero_repeat_share_lock() {
    use crate::orm::ensure_table_tx;
    use crate::{TokioPostgresDriver, HAS_POSTGRES_CLIENT};
    use serde_json::json;

    if !HAS_POSTGRES_CLIENT {
        return;
    }
    let Ok(raw_url) = std::env::var("IMP_TEST_POSTGRES_URL") else {
        return;
    };
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return;
    }

    let pid = std::process::id();
    let pg_schema = format!("imp_orm_perf_{pid}");
    let cfg = PostgresConfig::parse(trimmed)
        .expect("parse IMP_TEST_POSTGRES_URL")
        .with_pg_schema(&pg_schema)
        .expect("valid schema")
        .with_scope("perf_s1")
        .expect("valid scope");

    let raw_driver = Arc::new(TokioPostgresDriver::new(cfg.clone()).expect("open live driver"));
    let (rec_driver, live_log) = RecordingDriver::wrap(raw_driver.clone());
    let rec_driver = Arc::new(rec_driver);
    let backend =
        Arc::new(PostgresBackend::from_driver(rec_driver, cfg.clone()).expect("open live backend"));
    let store = Store::from_backend(backend.clone());

    let spec = sample_spec("perf_items");
    store.ensure_table_spec(&spec).expect("ensure perf_items");

    // Seed 2,000 rows so PostgreSQL 17 planner picks Index Scan Backward naturally on LIMIT 50.
    let mut ops = Vec::with_capacity(2000);
    for i in 0..2000i64 {
        let id = format!("row-{i:06}");
        let note = if i % 10 == 0 {
            SqlVal::Null
        } else {
            SqlVal::Text(format!("n-{:04}", i % 97))
        };
        ops.push(CommitOp::TablePut {
            table: "perf_items".into(),
            pk: SqlVal::Text(id.clone()),
            values: BTreeMap::from([
                ("id".into(), SqlVal::Text(id)),
                ("score".into(), SqlVal::Int(i % 50)),
                ("note".into(), note),
            ]),
            actor: "human:perf".into(),
            silent: true,
        });
    }
    for chunk in ops.chunks(500) {
        store.commit(&[], chunk).expect("seed chunk");
    }

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    // 1. ANALYZE, execute real ORM PK DESC query, and EXPLAIN the exact emitted SQL.
    rt.block_on(async {
        let mut tx = raw_driver
            .begin_tx(PgIsolation::ReadCommitted)
            .await
            .unwrap();
        tx.batch_execute(&format!("ANALYZE \"{pg_schema}\".\"perf_items\""))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    });

    live_log.clear();
    let top_ids = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::desc("id")).limit(50),
    );
    assert_eq!(top_ids.len(), 50);
    assert_eq!(&top_ids[..3], &["row-001999", "row-001998", "row-001997"]);
    let emitted_pk_desc = last_select_sql(&live_log, "perf_items");
    assert!(
        emitted_pk_desc.contains("ORDER BY \"id\" DESC LIMIT"),
        "expected bare PK DESC from live ORM, got: {emitted_pk_desc}"
    );

    rt.block_on(async {
        let explain_sql = format!("EXPLAIN (FORMAT TEXT) {emitted_pk_desc}");
        let plan_rows = raw_driver
            .query(
                &explain_sql,
                &[PgValue::text("perf_s1"), PgValue::int64(50)],
            )
            .await
            .expect("EXPLAIN emitted PK DESC");
        let plan: String = plan_rows
            .iter()
            .map(|r| r.get_text(0).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            plan.contains("Index Scan Backward") && plan.contains("perf_items_pkey"),
            "expected Index Scan Backward using perf_items_pkey, got:\n{plan}"
        );
    });

    // 2. Verify live nullable ASC NULLS FIRST / DESC NULLS LAST parity and stored-NOT-NULL
    //    projected-as-nullable bare DESC.
    let null_first = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::asc("note")).limit(3),
    );
    assert_eq!(null_first, vec!["row-000000", "row-000010", "row-000020"]);

    let non_null_first_desc = query_ids(
        &backend,
        &spec,
        TableQuery::new().order_by(OrderBy::desc("note")).limit(3),
    );
    assert!(
        !non_null_first_desc.contains(&"row-000000".to_string()),
        "nullable DESC must put NULLs last: {non_null_first_desc:?}"
    );

    let mut proj_score_nullable = spec.clone();
    proj_score_nullable.columns[1].nullable = true;
    live_log.clear();
    let _ = query_ids(
        &backend,
        &proj_score_nullable,
        TableQuery::new().order_by(OrderBy::desc("score")).limit(10),
    );
    let emitted_proj = last_select_sql(&live_log, "perf_items");
    assert!(
        emitted_proj.contains("ORDER BY \"score\" DESC, \"id\" ASC LIMIT"),
        "live stored NOT NULL projected nullable must emit bare DESC: {emitted_proj}"
    );

    // 3. Live pg_locks proof: repeat unchanged ensure_table_tx acquires 0 ShareLock /
    //    AccessExclusiveLock on perf_items.
    rt.block_on(async {
        let mut tx = raw_driver
            .begin_tx(PgIsolation::ReadCommitted)
            .await
            .unwrap();
        let (_, changed) = ensure_table_tx(tx.as_mut(), &pg_schema, "perf_s1", &spec, 200)
            .await
            .expect("repeat ensure_table_tx");
        assert!(!changed, "repeat ensure_table_tx must report changed=false");

        let lock_sql = format!(
            "SELECT mode FROM pg_locks \
             WHERE pid = pg_backend_pid() \
               AND relation = '\"{pg_schema}\".\"perf_items\"'::regclass \
               AND mode IN ('ShareLock', 'AccessExclusiveLock')"
        );
        let locks = tx.query(&lock_sql, &[]).await.expect("query pg_locks");
        assert!(
            locks.is_empty(),
            "repeat ensure_table_tx must acquire 0 ShareLock/AccessExclusiveLock, got: {locks:?}"
        );
        tx.commit().await.unwrap();
    });

    // 4. Live Text -> Json affinity refinement recreates index as GIN (jsonb_path_ops) in pg_indexes.
    let legacy = TableSpec {
        name: "live_gin_tbl".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("payload", ColType::Text),
        ],
        indexes: vec![IndexSpec::new(
            "idx_live_gin_payload",
            vec!["payload".into()],
        )],
        versioned: true,
    };
    let mut exact = legacy.clone();
    exact.columns[1].ty = ColType::Json;

    rt.block_on(async {
        let mut tx = raw_driver
            .begin_tx(PgIsolation::ReadCommitted)
            .await
            .unwrap();
        ensure_table_with_affinity_tx(tx.as_mut(), &pg_schema, "perf_s1", &legacy, true, 100)
            .await
            .expect("seed legacy");
        tx.commit().await.unwrap();
    });
    store
        .commit(
            &[],
            &[CommitOp::TablePut {
                table: "live_gin_tbl".into(),
                pk: SqlVal::Text("g1".into()),
                values: BTreeMap::from([
                    ("id".into(), SqlVal::Text("g1".into())),
                    (
                        "payload".into(),
                        SqlVal::Text(json!({"ok": true}).to_string()),
                    ),
                ]),
                actor: "human:perf".into(),
                silent: false,
            }],
        )
        .expect("insert legacy json text");
    store
        .ensure_table_spec(&exact)
        .expect("refine live Text -> Json");

    rt.block_on(async {
        let idx_rows = raw_driver
            .query(
                "SELECT indexdef FROM pg_indexes WHERE schemaname = $1 AND tablename = $2 AND indexname = $3",
                &[
                    PgValue::text(&pg_schema),
                    PgValue::text("live_gin_tbl"),
                    PgValue::text("idx_live_gin_payload"),
                ],
            )
            .await
            .expect("query pg_indexes");
        assert_eq!(idx_rows.len(), 1, "expected GIN index in pg_indexes");
        let indexdef = idx_rows[0].get_text(0).unwrap();
        assert!(
            indexdef.contains("USING gin") && indexdef.contains("jsonb_path_ops"),
            "expected GIN jsonb_path_ops in pg_indexes, got: {indexdef}"
        );
    });
}

#[test]
fn single_reads_emit_zero_begin_tx_and_snapshot_emits_single_any_query_per_group() {
    use impromptu_store::Handle;

    let (store, backend, _drv, log) =
        open_recording_store("postgres://imp@127.0.0.1:5432/app?scope=s1_sql_log");
    let spec = sample_spec("s1_sql_tbl");
    store.ensure_table_spec(&spec).expect("ensure_table");
    put_sample_row(&store, "s1_sql_tbl", "r1", 10, Some("a"));

    let mut ops = Vec::new();
    for i in 0..4 {
        let id = format!("node-{i}");
        ops.push(CommitOp::PutNode {
            id: Some(id.clone()),
            tags: vec!["grp".into(), format!("k{i}")],
            owner: "human:test".into(),
            body: serde_json::json!({"i": i}),
        });
        ops.push(CommitOp::PutEdge {
            actor: "human:test".into(),
            src: id,
            dst: Handle::Node("target-0".into()),
            kind: Some("links".into()),
        });
    }
    store.commit(&[], &ops).expect("seed graph");

    // Single-statement reads + try_read_table_spec record 0 begin_tx calls.
    log.clear();
    let _ = backend
        .read(StoreRead::Node {
            id: "node-0".into(),
        })
        .expect("node read");
    let _ = backend.read(StoreRead::HeadSeq).expect("head_seq");
    let _ = backend.read(StoreRead::SyncMeta).expect("sync_meta");
    let _ = query_ids(&backend, &spec, TableQuery::new());
    assert!(
        log.begin_txs().is_empty(),
        "single-statement reads and try_read_table_spec must emit 0 begin_tx calls, got: {:?}",
        log.begin_txs()
    );

    // Coalesced Snapshot records exactly 1 RepeatableRead tx and 1 ANY($n::TEXT[]) query per group.
    log.clear();
    let snap = backend
        .read(StoreRead::Snapshot {
            reads: vec![
                StoreRead::Node {
                    id: "node-0".into(),
                },
                StoreRead::Node {
                    id: "node-1".into(),
                },
                StoreRead::Node {
                    id: "node-0".into(),
                },
                StoreRead::Edges {
                    src: Some("node-0".into()),
                    dst: None,
                    kind: Some("links".into()),
                },
                StoreRead::Edges {
                    src: Some("node-1".into()),
                    dst: None,
                    kind: Some("links".into()),
                },
                StoreRead::NodeTagEntries {
                    id: Some("node-0".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(1),
                },
                StoreRead::NodeTagEntries {
                    id: Some("node-1".into()),
                    tag: None,
                    before_ts: None,
                    before_id: None,
                    limit: Some(5),
                },
            ],
        })
        .expect("coalesced snapshot");
    assert!(matches!(snap, StoreReadResult::Snapshot(ref s) if s.results.len() == 7));
    assert_eq!(log.begin_txs(), vec![PgIsolation::RepeatableRead]);
    let queries = log.queries();
    assert_eq!(
        queries.len(),
        4,
        "expected 1 SyncMeta + 1 Node ANY + 1 Edges ANY + 1 NodeTagEntries LATERAL ANY, got: {queries:?}"
    );
    assert!(
        queries
            .iter()
            .any(|q| q.contains("AND id = ANY($2::TEXT[]) AND NOT deleted")),
        "expected coalesced Node ANY query: {queries:?}"
    );
    assert!(
        queries
            .iter()
            .any(|q| q.contains("AND src = ANY($2::TEXT[])") && q.contains("AND kind = $3")),
        "expected coalesced Edges ANY query: {queries:?}"
    );
    assert!(
        queries.iter().any(|q| {
            q.contains("FROM unnest($2::TEXT[]) AS u(id)")
                && q.contains("CROSS JOIN LATERAL")
                && !q.contains("INNER JOIN")
                && !q.contains("NOT n.deleted")
        }),
        "expected coalesced NodeTagEntries unnest LATERAL query without nodes join: {queries:?}"
    );
}

fn run_table_revs_recording_suite<D: PgDriver + 'static>(
    raw_driver: Arc<D>,
    cfg: PostgresConfig,
) -> Arc<PostgresBackend> {
    use crate::schema::qualify_table;
    use impromptu_store::{
        table_rev_meta_key, CommitError, CommitMeta, Handle, Precondition, MAX_SNAPSHOT_READS,
    };

    let (rec, log) = RecordingDriver::wrap(Arc::clone(&raw_driver));
    let rec = Arc::new(rec);
    let s1 = Arc::new(PostgresBackend::from_driver(rec, cfg).expect("open s1"));
    let s2 = s1.with_scope("trev_s2").expect("open s2");
    let sch = s1.pg_schema().to_string();
    let scp1 = s1.scope().to_string();

    let a_spec = TableSpec {
        name: "a_tbl".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("val", ColType::Text),
        ],
        indexes: vec![IndexSpec::unique("idx_a_tbl_val", vec!["val".into()])],
        versioned: true,
    };
    let z_spec = TableSpec {
        name: "z_tbl".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("val", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: false,
    };
    let put_kv = |table: &str, id: &str, val: &str, silent: bool| CommitOp::TablePut {
        table: table.into(),
        pk: SqlVal::Text(id.into()),
        values: BTreeMap::from([
            ("id".into(), SqlVal::Text(id.into())),
            ("val".into(), SqlVal::Text(val.into())),
        ]),
        actor: "human:alice".into(),
        silent,
    };

    s1.ensure_table_spec(&a_spec).unwrap();
    s1.ensure_table_spec(&z_spec).unwrap();
    s2.ensure_table_spec(&z_spec).unwrap();

    // 1. Empty batch & invalid/PG-core table names issue 0 SQL queries and 0 begin_tx.
    log.clear();
    assert_eq!(s1.table_revs(&[]).unwrap(), Some(BTreeMap::new()));
    for bad in [
        "",
        "BadCase",
        "nodes",
        "store_meta",
        "store_tables",
        "store_migrations",
        "blobs",
        "pg_class",
    ] {
        assert!(s1.table_revs(&[bad.into()]).is_err(), "must reject {bad}");
    }
    let over: Vec<String> = (0..=MAX_SNAPSHOT_READS).map(|i| format!("t_{i}")).collect();
    assert!(s1.table_revs(&over).is_err());
    assert!(log.queries().is_empty(), "got {:?}", log.queries());
    assert!(log.executes().is_empty(), "got {:?}", log.executes());
    assert!(log.begin_txs().is_empty(), "got {:?}", log.begin_txs());

    // 2. Pre-existing populated table with no `table_rev:` row returns 0 via 1 autocommit
    //    `store_tables LEFT JOIN store_meta` query (0 begin_tx, 0 DDL, 0 table-row scans).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let z_qt = qualify_table(&sch, "z_tbl").unwrap();
    let meta_qt = qualify_table(&sch, "store_meta").unwrap();
    rt.block_on(async {
        raw_driver
            .execute(
                &format!("INSERT INTO {z_qt} (\"scope\", \"id\", \"val\") VALUES ($1, $2, $3)"),
                &[
                    PgValue::text(&scp1),
                    PgValue::text("legacy-1"),
                    PgValue::text("before-s3"),
                ],
            )
            .await
            .unwrap();
    });
    log.clear();
    let revs0 = s1
        .table_revs(&[
            "z_tbl".into(),
            "a_tbl".into(),
            "z_tbl".into(),
            "absent_tbl".into(),
        ])
        .unwrap();
    assert_eq!(
        revs0,
        Some(BTreeMap::from([("a_tbl".into(), 0), ("z_tbl".into(), 0)]))
    );
    assert!(log.begin_txs().is_empty(), "got {:?}", log.begin_txs());
    assert!(log.ddls().is_empty(), "got {:?}", log.ddls());
    let qs = log.queries();
    assert_eq!(qs.len(), 1, "expected 1 autocommit query, got {qs:?}");
    assert!(
        qs[0].contains("\"store_tables\" AS t")
            && qs[0].contains("LEFT JOIN")
            && qs[0].contains("\"store_meta\" AS m")
            && qs[0].contains("t.name = ANY($2::text[])"),
        "unexpected SQL: {}",
        qs[0]
    );
    assert!(!qs[0].contains("z_tbl") && !qs[0].contains("a_tbl"));

    // First silent write on pre-existing table bumps 0 -> 1 without touching head_seq.
    let h0 = match s1.read(StoreRead::HeadSeq).unwrap() {
        StoreReadResult::HeadSeq(h) => h,
        other => panic!("unexpected {other:?}"),
    };
    log.clear();
    s1.commit(&[], &[put_kv("z_tbl", "legacy-1", "after-s3", true)])
        .unwrap();
    assert_eq!(log.meta_ops(), vec!["table_rev:z_tbl"]);
    assert_eq!(
        s1.read(StoreRead::HeadSeq).unwrap(),
        StoreReadResult::HeadSeq(h0)
    );
    assert_eq!(
        s1.table_revs(&["z_tbl".into()]).unwrap().unwrap()["z_tbl"],
        1
    );

    // 3. Commit touching {z_tbl (x20), a_tbl} bumps sorted (a_tbl, z_tbl) once each before head_seq.
    let mut ops: Vec<CommitOp> = (0..20)
        .map(|i| put_kv("z_tbl", &format!("z-{i}"), "v", true))
        .collect();
    ops.push(put_kv("a_tbl", "a-1", "u-1", false));
    log.clear();
    s1.commit(&[], &ops).unwrap();
    assert_eq!(
        log.meta_ops(),
        vec!["table_rev:a_tbl", "table_rev:z_tbl", "head_seq"]
    );
    assert_eq!(
        s1.table_revs(&["a_tbl".into(), "z_tbl".into()]).unwrap(),
        Some(BTreeMap::from([("a_tbl".into(), 1), ("z_tbl".into(), 2)]))
    );

    // 4. Node/Edge-only, absent-row delete, CAS conflict, rollback, and deduped replay emit
    //    0 `table_rev:` writes and leave counters unchanged.
    let assert_zero_rev_writes = |label: &str| {
        let rev_writes: Vec<String> = log
            .meta_ops()
            .into_iter()
            .filter(|k| k.starts_with("table_rev:"))
            .collect();
        assert!(
            rev_writes.is_empty(),
            "{label}: unexpected table_rev writes {rev_writes:?}"
        );
    };
    log.clear();
    s1.commit(
        &[],
        &[
            CommitOp::PutNode {
                id: Some("n-only".into()),
                tags: vec!["t".into()],
                owner: "human:alice".into(),
                body: serde_json::json!({}),
            },
            CommitOp::PutEdge {
                actor: "human:alice".into(),
                src: "n-only".into(),
                dst: Handle::Node("n-dst".into()),
                kind: Some("rel".into()),
            },
        ],
    )
    .unwrap();
    assert_zero_rev_writes("node/edge-only");

    log.clear();
    s1.commit(
        &[],
        &[CommitOp::TableDelete {
            table: "z_tbl".into(),
            pk: SqlVal::Text("no-such-row".into()),
            actor: "human:alice".into(),
            silent: true,
        }],
    )
    .unwrap();
    assert_zero_rev_writes("absent-row delete");

    log.clear();
    let cas = s1.commit(
        &[Precondition::TableVersion {
            table: "a_tbl".into(),
            pk: SqlVal::Text("a-1".into()),
            expected: 99,
        }],
        &[put_kv("z_tbl", "ghost", "g", true)],
    );
    assert!(matches!(cas, Err(CommitError::PreconditionFailed(_))));
    assert_zero_rev_writes("CAS conflict");

    log.clear();
    let rb = s1.commit(
        &[],
        &[
            put_kv("z_tbl", "ghost", "g", true),
            put_kv("a_tbl", "a-dup", "u-1", true),
        ],
    );
    assert!(matches!(rb, Err(CommitError::Backend(_))), "got {rb:?}");
    assert_zero_rev_writes("UNIQUE rollback");

    let ded_meta = CommitMeta::with_client_op_id("pg-trev-ded-1");
    let ded_ops = [put_kv("z_tbl", "z-ded", "d", true)];
    assert!(
        !s1.commit_with_meta("human:alice", &[], &ded_ops, &ded_meta)
            .unwrap()
            .deduped
    );
    log.clear();
    assert!(
        s1.commit_with_meta("human:alice", &[], &ded_ops, &ded_meta)
            .unwrap()
            .deduped
    );
    assert_zero_rev_writes("deduped replay");
    assert_eq!(
        s1.table_revs(&["a_tbl".into(), "z_tbl".into()]).unwrap(),
        Some(BTreeMap::from([("a_tbl".into(), 1), ("z_tbl".into(), 3)]))
    );

    // 5. Scope isolation across writes and drop+recreate.
    assert_eq!(
        s2.table_revs(&["a_tbl".into(), "z_tbl".into()]).unwrap(),
        Some(BTreeMap::from([("z_tbl".into(), 0)]))
    );
    s2.commit(&[], &[put_kv("z_tbl", "s2-1", "v", true)])
        .unwrap();
    assert!(s1.drop_table("z_tbl").unwrap());
    assert_eq!(
        s1.table_revs(&["z_tbl".into()]).unwrap(),
        Some(BTreeMap::new())
    );
    assert_eq!(
        s2.table_revs(&["z_tbl".into()]).unwrap(),
        Some(BTreeMap::from([("z_tbl".into(), 1)]))
    );
    s1.ensure_table_spec(&z_spec).unwrap();
    assert_eq!(
        s1.table_revs(&["z_tbl".into()]).unwrap(),
        Some(BTreeMap::from([("z_tbl".into(), 4)]))
    );

    // 6. Corrupt persisted counter fails closed (then restore for concurrency phase).
    rt.block_on(async {
        raw_driver
            .execute(
                &format!(
                    "INSERT INTO {meta_qt} (scope, key, value) VALUES ($1, $2, $3) \
                     ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value"
                ),
                &[
                    PgValue::text(&scp1),
                    PgValue::text(table_rev_meta_key("z_tbl")),
                    PgValue::text("not-a-u64"),
                ],
            )
            .await
            .unwrap();
    });
    assert!(s1
        .table_revs(&["z_tbl".into()])
        .unwrap_err()
        .contains("corrupt store_meta.table_rev:z_tbl"));
    rt.block_on(async {
        raw_driver
            .execute(
                &format!(
                    "INSERT INTO {meta_qt} (scope, key, value) VALUES ($1, $2, $3) \
                     ON CONFLICT (scope, key) DO UPDATE SET value = EXCLUDED.value"
                ),
                &[
                    PgValue::text(&scp1),
                    PgValue::text(table_rev_meta_key("z_tbl")),
                    PgValue::text("4"),
                ],
            )
            .await
            .unwrap();
    });

    // 7. Concurrent opposite-order multi-table commits ({a, z} vs {z, a}, silent + noisy).
    let threads = 6usize;
    let iters = 15usize;
    let barrier = Arc::new(std::sync::Barrier::new(threads));
    let handles: Vec<_> = (0..threads)
        .map(|tid| {
            let b = Arc::clone(&s1);
            let bar = Arc::clone(&barrier);
            std::thread::spawn(move || {
                bar.wait();
                for i in 0..iters {
                    let silent = (tid + i) % 2 == 0;
                    let key = format!("c-{tid}-{i}");
                    let op_a = put_kv("a_tbl", &key, &key, silent);
                    let op_z = put_kv("z_tbl", &key, "v", silent);
                    let pair = if tid % 2 == 0 {
                        [op_a, op_z]
                    } else {
                        [op_z, op_a]
                    };
                    b.commit(&[], &pair).expect("concurrent multi-table commit");
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let delta = (threads * iters) as u64;
    assert_eq!(
        s1.table_revs(&["a_tbl".into(), "z_tbl".into()]).unwrap(),
        Some(BTreeMap::from([
            ("a_tbl".into(), 1 + delta),
            ("z_tbl".into(), 4 + delta),
        ]))
    );
    assert_eq!(
        s2.table_revs(&["z_tbl".into()]).unwrap(),
        Some(BTreeMap::from([("z_tbl".into(), 1)]))
    );
    s1
}

#[test]
fn table_revs_query_counts_sorted_bumps_preexisting_and_scope_isolation() {
    let drv = Arc::new(FakePgDriver::new());
    let cfg =
        PostgresConfig::parse("postgres://imp@127.0.0.1:5432/app?scope=trev_s1").expect("cfg");
    let _ = run_table_revs_recording_suite(drv, cfg);
}

#[cfg(feature = "postgres-client")]
#[test]
fn live_postgres_table_revs_concurrency_and_past_5000_rows() {
    use crate::schema::qualify_table;
    use crate::{TokioPostgresDriver, HAS_POSTGRES_CLIENT};

    if !HAS_POSTGRES_CLIENT {
        return;
    }
    let Ok(raw_url) = std::env::var("IMP_TEST_POSTGRES_URL") else {
        return;
    };
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return;
    }
    let pg_schema = format!("imp_trev_{}", std::process::id());
    let cfg = PostgresConfig::parse(trimmed)
        .expect("parse IMP_TEST_POSTGRES_URL")
        .with_pg_schema(&pg_schema)
        .expect("valid schema")
        .with_scope("trev_s1")
        .expect("valid scope");
    let raw_driver = Arc::new(TokioPostgresDriver::new(cfg.clone()).expect("open live driver"));
    let s1 = run_table_revs_recording_suite(Arc::clone(&raw_driver), cfg);

    // Seed 5,050 pre-existing rows in an unversioned table without a `table_rev:` row, then
    // silently patch and delete the oldest PK (past the 5,000-row ORM query clamp).
    let big = TableSpec {
        name: "big_unver".into(),
        primary_key: "id".into(),
        columns: vec![
            ColSpec::new("id", ColType::Text),
            ColSpec::new("payload", ColType::Text),
        ],
        indexes: Vec::new(),
        versioned: false,
    };
    s1.ensure_table_spec(&big).unwrap();
    let big_qt = qualify_table(&pg_schema, "big_unver").unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        raw_driver
            .execute(
                &format!(
                    "INSERT INTO {big_qt} (\"scope\", \"id\", \"payload\") \
                     SELECT $1, 'row-' || lpad(g::text, 6, '0'), 'p0' \
                     FROM generate_series(0, 5049) AS g"
                ),
                &[PgValue::text("trev_s1")],
            )
            .await
            .unwrap();
    });
    assert_eq!(
        s1.table_revs(&["big_unver".into()]).unwrap(),
        Some(BTreeMap::from([("big_unver".into(), 0)]))
    );
    let h0 = s1.read(StoreRead::HeadSeq).unwrap();
    s1.commit(
        &[],
        &[CommitOp::TablePatch {
            table: "big_unver".into(),
            pk: SqlVal::Text("row-000000".into()),
            fields: BTreeMap::from([("payload".into(), SqlVal::Text("p1".into()))]),
            actor: "human:alice".into(),
            silent: true,
        }],
    )
    .unwrap();
    assert_eq!(
        s1.table_revs(&["big_unver".into()]).unwrap(),
        Some(BTreeMap::from([("big_unver".into(), 1)]))
    );
    s1.commit(
        &[],
        &[CommitOp::TableDelete {
            table: "big_unver".into(),
            pk: SqlVal::Text("row-000000".into()),
            actor: "human:alice".into(),
            silent: true,
        }],
    )
    .unwrap();
    assert_eq!(
        s1.table_revs(&["big_unver".into()]).unwrap(),
        Some(BTreeMap::from([("big_unver".into(), 2)]))
    );
    assert_eq!(s1.read(StoreRead::HeadSeq).unwrap(), h0);
}
