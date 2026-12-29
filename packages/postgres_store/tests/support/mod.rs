//! Hermetic transactional in-memory [`PgDriver`] + optional live `IMP_TEST_POSTGRES_URL` harness
//! for `packages/postgres_store` integration tests.
//!
//! `FakePgDriver` executes the exact parameterized SQL and `LISTEN/NOTIFY` protocol issued by
//! `PostgresBackend`, holding a transaction lock for PostgreSQL-equivalent write serialization,
//! copy-on-write snapshotting `Arc<DbState>` per write transaction (zero deep clones and zero
//! `tx_gate` blocking on read-only queries or read-only transactions) so `rollback()` / uncommitted
//! drop discards all writes and buffered `pg_notify` messages, and supporting deterministic fault
//! injection (`40001`
//! serialization retries, `LISTEN` socket drops for scale-to-zero Neon/Supabase, and transient
//! listener connect failures).
#![allow(dead_code)]

#[allow(unused_imports)]
use super::*;
use async_trait::async_trait;
use impromptu_postgres_store::{
    PgDriver, PgError, PgIsolation, PgListener, PgNotification, PgRow, PgTx, PgValue,
    PostgresBackend, PostgresConfig,
};
use impromptu_store::{IndexSpec, Store, TableSpec};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{mpsc, OwnedMutexGuard};

#[derive(Clone, Debug)]
struct NodeRec {
    id: String,
    tags: Vec<String>,
    owner: String,
    body: Value,
    version: i64,
    updated_at: i64,
    deleted: bool,
}

#[derive(Clone, Debug)]
struct TagIdxRec {
    source: String,
    created_at: i64,
}

#[derive(Clone, Debug)]
struct EventRec {
    seq: i64,
    kind: String,
    actor: String,
    target: String,
    payload: Value,
    created_at: i64,
    client_op_id: Option<String>,
}

#[derive(Clone, Debug)]
struct BlobRec {
    sha256: String,
    data: Vec<u8>,
    size_bytes: i64,
    created_at: i64,
    updated_at: i64,
}

#[derive(Clone, Debug)]
struct TableCatRec {
    spec_json: Value,
    version: i64,
    updated_at: i64,
}

#[derive(Clone, Debug)]
struct DedupeRec {
    request_hash: String,
    status: String,
    seq: Option<i64>,
    outcome_json: Option<Value>,
    error: Option<String>,
    boot_id: String,
    created_at: i64,
    updated_at: i64,
    lease_expires_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Default)]
struct DynamicTable {
    columns: Vec<(String, String, bool, Option<PgValue>)>, // (name, pg_type, nullable, default)
    pk: String,
    unique_indexes: Vec<(String, Vec<String>)>,
    /// Keyed by `(scope, pk_text)`.
    rows: BTreeMap<(String, String), BTreeMap<String, PgValue>>,
}

#[derive(Clone, Debug, Default)]
struct SchemaData {
    core_tables: BTreeSet<String>,
    migrations: BTreeMap<i64, (String, i64)>,
    meta: BTreeMap<(String, String), String>,
    nodes: BTreeMap<(String, String), NodeRec>,
    tag_index: BTreeMap<(String, String, String), TagIdxRec>, // (scope, tag, node_id)
    edges: BTreeMap<(String, String, String, String), i64>, // (scope, src, dst, kind) -> created_at
    events: BTreeMap<(String, i64), EventRec>,
    blobs: BTreeMap<(String, String), BlobRec>,
    store_tables: BTreeMap<(String, String), TableCatRec>,
    op_dedupe: BTreeMap<(String, String, String), DedupeRec>, // (scope, caller, op_id)
    dynamic: BTreeMap<String, DynamicTable>,
}

#[derive(Clone, Debug, Default)]
struct DbState {
    schemas: BTreeMap<String, SchemaData>,
    advisory_locks_acquired: u64,
}

struct ListenerHandle {
    id: u64,
    channel: String,
    tx: mpsc::UnboundedSender<Option<PgNotification>>,
}

/// Shared hermetic in-memory PostgreSQL driver with transaction isolation, `LISTEN/NOTIFY`, and
/// deterministic fault injection.
#[derive(Clone, Copy, Debug)]
enum FaultKind {
    Serialization,
    ConnectionClosed,
    FatalQuery,
    UndefinedTable,
}

#[derive(Clone, Debug)]
struct MidTxFault {
    sql_contains: String,
    remaining: usize,
    message: String,
    kind: FaultKind,
}

#[derive(Clone)]
pub struct FakePgDriver {
    tx_gate: Arc<tokio::sync::Mutex<()>>,
    state: Arc<Mutex<Arc<DbState>>>,
    listeners: Arc<Mutex<Vec<ListenerHandle>>>,
    next_listener_id: Arc<AtomicU64>,
    inject_serialization_failures: Arc<AtomicUsize>,
    inject_deadlock_failures: Arc<AtomicUsize>,
    inject_listener_connect_failures: Arc<AtomicUsize>,
    mid_tx_faults: Arc<Mutex<Vec<MidTxFault>>>,
    enforce_close: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    event_queries: Arc<Mutex<BTreeMap<(String, String), u64>>>,
    recorded_notifies: Arc<Mutex<Vec<PgNotification>>>,
    pub close_calls: Arc<AtomicU64>,
    pub listener_connects: Arc<AtomicU64>,
    pub begin_tx_calls: Arc<AtomicU64>,
    pub direct_query_calls: Arc<AtomicU64>,
    pub query_count: Arc<AtomicU64>,
    pub rollbacks: Arc<AtomicU64>,
    pub commits: Arc<AtomicU64>,
    pub db_state_clones: Arc<AtomicU64>,
}

impl Default for FakePgDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl FakePgDriver {
    pub fn new() -> Self {
        Self {
            tx_gate: Arc::new(tokio::sync::Mutex::new(())),
            state: Arc::new(Mutex::new(Arc::new(DbState::default()))),
            listeners: Arc::new(Mutex::new(Vec::new())),
            next_listener_id: Arc::new(AtomicU64::new(1)),
            inject_serialization_failures: Arc::new(AtomicUsize::new(0)),
            inject_deadlock_failures: Arc::new(AtomicUsize::new(0)),
            inject_listener_connect_failures: Arc::new(AtomicUsize::new(0)),
            mid_tx_faults: Arc::new(Mutex::new(Vec::new())),
            enforce_close: Arc::new(AtomicBool::new(false)),
            closed: Arc::new(AtomicBool::new(false)),
            event_queries: Arc::new(Mutex::new(BTreeMap::new())),
            recorded_notifies: Arc::new(Mutex::new(Vec::new())),
            close_calls: Arc::new(AtomicU64::new(0)),
            listener_connects: Arc::new(AtomicU64::new(0)),
            begin_tx_calls: Arc::new(AtomicU64::new(0)),
            direct_query_calls: Arc::new(AtomicU64::new(0)),
            query_count: Arc::new(AtomicU64::new(0)),
            rollbacks: Arc::new(AtomicU64::new(0)),
            commits: Arc::new(AtomicU64::new(0)),
            db_state_clones: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Returns a handle sharing the same database state, listener bus, and counters, but with its
    /// own independent `closed` / `close_calls` state (simulating a separate pool to the same DB).
    pub fn fork_pool(&self) -> Self {
        let mut forked = self.clone();
        forked.enforce_close = Arc::new(AtomicBool::new(true));
        forked.closed = Arc::new(AtomicBool::new(false));
        forked.close_calls = Arc::new(AtomicU64::new(0));
        forked
    }

    /// Injects `n` transient PostgreSQL `40001` (`serialization_failure`) errors on upcoming
    /// `commit()` calls to verify automatic retry in `PostgresBackend`.
    pub fn fail_next_commits_serialization(&self, n: usize) {
        self.inject_serialization_failures
            .fetch_add(n, AtomicOrdering::SeqCst);
    }

    /// Injects `n` transient PostgreSQL `40P01` (`deadlock_detected`) errors on upcoming commits.
    pub fn fail_next_commits_deadlock(&self, n: usize) {
        self.inject_deadlock_failures
            .fetch_add(n, AtomicOrdering::SeqCst);
    }

    /// Injects `count` `PgError::SerializationFailure` (`40001`/`40P01`) errors on `query` /
    /// `execute` statements whose SQL contains `sql_contains`.
    pub fn fail_next_statements_matching(&self, sql_contains: &str, count: usize, message: &str) {
        self.mid_tx_faults.lock().unwrap().push(MidTxFault {
            sql_contains: sql_contains.to_string(),
            remaining: count,
            message: message.to_string(),
            kind: FaultKind::Serialization,
        });
    }

    /// Injects `count` `PgError::ConnectionClosed` errors on `query` / `execute` statements whose
    /// SQL contains `sql_contains`.
    pub fn fail_next_statements_connection_closed(
        &self,
        sql_contains: &str,
        count: usize,
        message: &str,
    ) {
        self.mid_tx_faults.lock().unwrap().push(MidTxFault {
            sql_contains: sql_contains.to_string(),
            remaining: count,
            message: message.to_string(),
            kind: FaultKind::ConnectionClosed,
        });
    }

    /// Injects `count` non-retryable `PgError::Query` errors on `query` / `execute` statements
    /// whose SQL contains `sql_contains`.
    pub fn fail_next_statements_query_error(
        &self,
        sql_contains: &str,
        count: usize,
        message: &str,
    ) {
        self.mid_tx_faults.lock().unwrap().push(MidTxFault {
            sql_contains: sql_contains.to_string(),
            remaining: count,
            message: message.to_string(),
            kind: FaultKind::FatalQuery,
        });
    }

    /// Injects `count` `PgError::UndefinedTable` (`42P01`) errors on `query` / `execute`
    /// statements whose SQL contains `sql_contains`.
    pub fn fail_next_statements_undefined_table(
        &self,
        sql_contains: &str,
        count: usize,
        message: &str,
    ) {
        self.mid_tx_faults.lock().unwrap().push(MidTxFault {
            sql_contains: sql_contains.to_string(),
            remaining: count,
            message: message.to_string(),
            kind: FaultKind::UndefinedTable,
        });
    }

    /// Rejects all operations with `PgError::ConnectionClosed("postgres pool is closed")` after
    /// `PgDriver::close()` is invoked, matching `TokioPostgresDriver` pool-shutdown behavior.
    pub fn arm_close_enforcement(&self) {
        self.enforce_close.store(true, AtomicOrdering::SeqCst);
    }

    fn take_mid_tx_fault(&self, sql: &str) -> Option<PgError> {
        let mut guard = self.mid_tx_faults.lock().unwrap();
        for fault in guard.iter_mut() {
            if fault.remaining > 0 && sql.contains(&fault.sql_contains) {
                fault.remaining -= 1;
                let msg = fault.message.clone();
                let err = match fault.kind {
                    FaultKind::Serialization => PgError::SerializationFailure(msg),
                    FaultKind::ConnectionClosed => PgError::ConnectionClosed(msg),
                    FaultKind::FatalQuery => PgError::Query(msg),
                    FaultKind::UndefinedTable => PgError::UndefinedTable(msg),
                };
                guard.retain(|f| f.remaining > 0);
                return Some(err);
            }
        }
        None
    }

    /// Injects `n` transient `connect_listener` failures to exercise exponential-backoff reconnect.
    pub fn fail_next_listener_connects(&self, n: usize) {
        self.inject_listener_connect_failures
            .fetch_add(n, AtomicOrdering::SeqCst);
    }

    /// Simulates a Neon scale-to-zero suspend or Supabase Session Pooler idle socket drop by
    /// closing every active `LISTEN` connection; returns how many sockets were dropped.
    pub fn drop_all_listeners(&self) -> usize {
        let mut guard = self.listeners.lock().unwrap();
        let count = guard.len();
        for l in guard.drain(..) {
            let _ = l.tx.send(None);
        }
        count
    }

    pub fn active_listener_count(&self) -> usize {
        let mut guard = self.listeners.lock().unwrap();
        guard.retain(|l| !l.tx.is_closed());
        guard.len()
    }

    pub fn advisory_lock_count(&self) -> u64 {
        self.state.lock().unwrap().advisory_locks_acquired
    }

    pub fn has_schema(&self, pg_schema: &str) -> bool {
        self.state.lock().unwrap().schemas.contains_key(pg_schema)
    }

    pub fn applied_migration_versions(&self, pg_schema: &str) -> Vec<i64> {
        self.state
            .lock()
            .unwrap()
            .schemas
            .get(pg_schema)
            .map(|s| s.migrations.keys().copied().collect())
            .unwrap_or_default()
    }

    pub fn event_query_count(&self, pg_schema: &str, scope: &str) -> u64 {
        self.event_queries
            .lock()
            .unwrap()
            .get(&(pg_schema.to_string(), scope.to_string()))
            .copied()
            .unwrap_or(0)
    }

    pub fn recorded_notifications(&self) -> Vec<PgNotification> {
        self.recorded_notifies.lock().unwrap().clone()
    }

    /// Broadcasts an arbitrary raw `NOTIFY` payload (including malformed/manual payloads).
    pub fn send_raw_notify(&self, channel: &str, payload: &str) {
        self.deliver_notifications(vec![PgNotification {
            channel: channel.to_string(),
            payload: payload.to_string(),
        }]);
    }

    fn record_query(&self, raw_sql: &str, params: &[PgValue]) {
        self.query_count.fetch_add(1, AtomicOrdering::SeqCst);
        let sql = raw_sql.trim();
        if sql.starts_with("SELECT seq, kind, actor, target, ") && sql.contains("AND seq > $2") {
            if let Some((schema, table, _)) = parse_qualified_after(sql, "FROM ") {
                if table == "events" {
                    if let Some(PgValue::Text(Some(scope))) = params.first() {
                        *self
                            .event_queries
                            .lock()
                            .unwrap()
                            .entry((schema, scope.clone()))
                            .or_insert(0) += 1;
                    }
                }
            }
        }
    }

    fn snapshot_state(&self) -> Arc<DbState> {
        Arc::clone(&self.state.lock().unwrap())
    }

    fn make_mut_state<'a>(&self, working: &'a mut Arc<DbState>) -> &'a mut DbState {
        if Arc::get_mut(working).is_none() {
            self.db_state_clones.fetch_add(1, AtomicOrdering::SeqCst);
        }
        Arc::make_mut(working)
    }

    fn deliver_notifications(&self, notes: Vec<PgNotification>) {
        if notes.is_empty() {
            return;
        }
        self.recorded_notifies
            .lock()
            .unwrap()
            .extend(notes.iter().cloned());
        let mut guard = self.listeners.lock().unwrap();
        guard.retain(|l| !l.tx.is_closed());
        for note in notes {
            for l in guard.iter() {
                if l.channel == note.channel {
                    let _ = l.tx.send(Some(note.clone()));
                }
            }
        }
    }
}

pub fn open_fake_backend(
    driver: Arc<FakePgDriver>,
    dsn: &str,
) -> Result<Arc<PostgresBackend>, String> {
    let cfg = PostgresConfig::parse(dsn)?;
    PostgresBackend::from_driver(driver, cfg).map(Arc::new)
}

pub fn open_fake_store(driver: Arc<FakePgDriver>, dsn: &str) -> (Store, Arc<PostgresBackend>) {
    let backend = open_fake_backend(driver, dsn).expect("open fake PostgresBackend");
    let store = Store::from_backend(backend.clone());
    (store, backend)
}

/// When `IMP_TEST_POSTGRES_URL` is exported (and `postgres-client` feature is enabled), opens a
/// real `PostgresBackend` against the live PostgreSQL instance in an isolated `pg_schema` + `scope`.
pub fn open_live_store_if_configured(test_tag: &str) -> Option<(Store, Arc<PostgresBackend>)> {
    if !impromptu_postgres_store::HAS_POSTGRES_CLIENT {
        return None;
    }
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let raw = std::env::var("IMP_TEST_POSTGRES_URL").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let n = SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let pid = std::process::id();
    let clean_tag: String = test_tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .take(24)
        .collect();
    let pg_schema = format!("imp_t_{clean_tag}_{pid}_{n}");
    let cfg = PostgresConfig::parse(trimmed)
        .expect("parse IMP_TEST_POSTGRES_URL")
        .with_pg_schema(&pg_schema)
        .expect("valid test schema")
        .with_notify_channel(format!("imp_n_{pid}_{n}"))
        .expect("valid test notify channel");
    let backend = Arc::new(PostgresBackend::open(cfg).expect("open live PostgresBackend"));
    let store = Store::from_backend(backend.clone());
    Some((store, backend))
}

struct FakeListener {
    id: u64,
    listeners: Arc<Mutex<Vec<ListenerHandle>>>,
    rx: mpsc::UnboundedReceiver<Option<PgNotification>>,
}

impl Drop for FakeListener {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.listeners.lock() {
            guard.retain(|l| l.id != self.id);
        }
    }
}

#[async_trait]
impl PgListener for FakeListener {
    async fn next_notification(&mut self) -> Result<PgNotification, PgError> {
        match self.rx.recv().await {
            Some(Some(note)) => Ok(note),
            Some(None) | None => Err(PgError::ConnectionClosed(
                "simulated scale-to-zero socket drop".into(),
            )),
        }
    }
}

struct FakeTx {
    _guard: OwnedMutexGuard<()>,
    driver: FakePgDriver,
    working: Arc<DbState>,
    pending_notifies: Vec<PgNotification>,
    finished: bool,
}

impl Drop for FakeTx {
    fn drop(&mut self) {
        if !self.finished {
            self.driver.rollbacks.fetch_add(1, AtomicOrdering::SeqCst);
        }
    }
}

fn take_counter(counter: &AtomicUsize) -> bool {
    let mut cur = counter.load(AtomicOrdering::SeqCst);
    while cur > 0 {
        match counter.compare_exchange(cur, cur - 1, AtomicOrdering::SeqCst, AtomicOrdering::SeqCst)
        {
            Ok(_) => return true,
            Err(next) => cur = next,
        }
    }
    false
}

#[async_trait]
impl PgDriver for FakePgDriver {
    async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        if self.enforce_close.load(AtomicOrdering::Acquire)
            && self.closed.load(AtomicOrdering::Acquire)
        {
            return Err(PgError::ConnectionClosed("postgres pool is closed".into()));
        }
        self.direct_query_calls.fetch_add(1, AtomicOrdering::SeqCst);
        self.record_query(sql, params);
        if let Some(err) = self.take_mid_tx_fault(sql) {
            return Err(err);
        }
        if is_readonly_query(sql) {
            let snapshot = self.snapshot_state();
            return exec_query_readonly(&snapshot, sql, params);
        }
        let _guard = self.tx_gate.clone().lock_owned().await;
        let mut working = self.snapshot_state();
        let mut pending_notifies = Vec::new();
        let rows = exec_query_mut(self, &mut working, &mut pending_notifies, sql, params)?;
        {
            let mut state_guard = self.state.lock().unwrap();
            if !Arc::ptr_eq(&state_guard, &working) {
                *state_guard = working;
            }
        }
        self.deliver_notifications(pending_notifies);
        Ok(rows)
    }

    async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        if self.enforce_close.load(AtomicOrdering::Acquire)
            && self.closed.load(AtomicOrdering::Acquire)
        {
            return Err(PgError::ConnectionClosed("postgres pool is closed".into()));
        }
        if let Some(err) = self.take_mid_tx_fault(sql) {
            return Err(err);
        }
        let _guard = self.tx_gate.clone().lock_owned().await;
        let mut working = self.snapshot_state();
        let n = exec_dml(self.make_mut_state(&mut working), sql, params)?;
        *self.state.lock().unwrap() = working;
        Ok(n)
    }

    async fn begin_tx(&self, _isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError> {
        if self.enforce_close.load(AtomicOrdering::Acquire)
            && self.closed.load(AtomicOrdering::Acquire)
        {
            return Err(PgError::ConnectionClosed("postgres pool is closed".into()));
        }
        self.begin_tx_calls.fetch_add(1, AtomicOrdering::SeqCst);
        let guard = self.tx_gate.clone().lock_owned().await;
        let working = self.snapshot_state();
        Ok(Box::new(FakeTx {
            _guard: guard,
            driver: self.clone(),
            working,
            pending_notifies: Vec::new(),
            finished: false,
        }))
    }

    async fn listen(&self, channel: &str) -> Result<Box<dyn PgListener>, PgError> {
        if self.enforce_close.load(AtomicOrdering::Acquire)
            && self.closed.load(AtomicOrdering::Acquire)
        {
            return Err(PgError::ConnectionClosed("postgres pool is closed".into()));
        }
        self.listener_connects.fetch_add(1, AtomicOrdering::SeqCst);
        if take_counter(&self.inject_listener_connect_failures) {
            return Err(PgError::ConnectionClosed(
                "simulated transient listen failure".into(),
            ));
        }
        let id = self.next_listener_id.fetch_add(1, AtomicOrdering::SeqCst);
        let (tx, rx) = mpsc::unbounded_channel();
        self.listeners.lock().unwrap().push(ListenerHandle {
            id,
            channel: channel.to_string(),
            tx,
        });
        Ok(Box::new(FakeListener {
            id,
            listeners: self.listeners.clone(),
            rx,
        }))
    }

    async fn close(&self) {
        self.close_calls.fetch_add(1, AtomicOrdering::SeqCst);
        self.closed.store(true, AtomicOrdering::Release);
    }
}

#[async_trait]
impl PgTx for FakeTx {
    async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        self.driver.record_query(sql, params);
        if let Some(err) = self.driver.take_mid_tx_fault(sql) {
            return Err(err);
        }
        if is_readonly_query(sql) {
            return exec_query_readonly(&self.working, sql, params);
        }
        exec_query_mut(
            &self.driver,
            &mut self.working,
            &mut self.pending_notifies,
            sql,
            params,
        )
    }

    async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        if let Some(err) = self.driver.take_mid_tx_fault(sql) {
            return Err(err);
        }
        exec_dml(
            self.driver.make_mut_state(&mut self.working),
            sql,
            params,
        )
    }

    async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
        exec_ddl(self.driver.make_mut_state(&mut self.working), sql)
    }

    async fn commit(mut self: Box<Self>) -> Result<(), PgError> {
        self.finished = true;
        if take_counter(&self.driver.inject_serialization_failures) {
            self.driver.rollbacks.fetch_add(1, AtomicOrdering::SeqCst);
            return Err(PgError::SerializationFailure(
                "simulated 40001 serialization_failure".into(),
            ));
        }
        if take_counter(&self.driver.inject_deadlock_failures) {
            self.driver.rollbacks.fetch_add(1, AtomicOrdering::SeqCst);
            return Err(PgError::SerializationFailure(
                "simulated 40P01 deadlock_detected".into(),
            ));
        }
        {
            let mut state_guard = self.driver.state.lock().unwrap();
            if !Arc::ptr_eq(&state_guard, &self.working) {
                *state_guard = Arc::clone(&self.working);
            }
        }
        self.driver.commits.fetch_add(1, AtomicOrdering::SeqCst);
        let notes = std::mem::take(&mut self.pending_notifies);
        self.driver.deliver_notifications(notes);
        Ok(())
    }

    async fn rollback(mut self: Box<Self>) -> Result<(), PgError> {
        self.finished = true;
        self.driver.rollbacks.fetch_add(1, AtomicOrdering::SeqCst);
        Ok(())
    }
}

// --- Parameter & SQL helpers ---

fn p_bool(params: &[PgValue], idx1: usize) -> bool {
    match &params[idx1 - 1] {
        PgValue::Bool(Some(b)) => *b,
        other => panic!("expected non-null Bool at ${idx1}, got {other:?}"),
    }
}

fn check_no_nul_params(params: &[PgValue]) -> Result<(), PgError> {
    for p in params {
        match p {
            PgValue::Text(Some(s)) => {
                impromptu_postgres_store::orm::reject_nul_text(s).map_err(PgError::Query)?;
            }
            PgValue::Jsonb(Some(v)) => {
                impromptu_postgres_store::orm::reject_nul_json(v).map_err(PgError::Query)?;
            }
            PgValue::TextArray(arr) => {
                for s in arr {
                    impromptu_postgres_store::orm::reject_nul_text(s).map_err(PgError::Query)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn p_text(params: &[PgValue], idx1: usize) -> String {
    match &params[idx1 - 1] {
        PgValue::Text(Some(s)) => s.clone(),
        other => panic!("expected non-null Text at ${idx1}, got {other:?}"),
    }
}

fn p_opt_text(params: &[PgValue], idx1: usize) -> Option<String> {
    match &params[idx1 - 1] {
        PgValue::Text(v) => v.clone(),
        other => panic!("expected opt Text at ${idx1}, got {other:?}"),
    }
}

fn p_i64(params: &[PgValue], idx1: usize) -> i64 {
    match &params[idx1 - 1] {
        PgValue::Int64(Some(v)) => *v,
        other => panic!("expected non-null Int64 at ${idx1}, got {other:?}"),
    }
}

fn p_opt_i64(params: &[PgValue], idx1: usize) -> Option<i64> {
    match &params[idx1 - 1] {
        PgValue::Int64(v) => *v,
        other => panic!("expected opt Int64 at ${idx1}, got {other:?}"),
    }
}

fn p_bytes(params: &[PgValue], idx1: usize) -> Vec<u8> {
    match &params[idx1 - 1] {
        PgValue::Bytes(Some(b)) => b.clone(),
        other => panic!("expected non-null Bytes at ${idx1}, got {other:?}"),
    }
}

fn p_json(params: &[PgValue], idx1: usize) -> Value {
    match &params[idx1 - 1] {
        PgValue::Jsonb(Some(v)) => v.clone(),
        other => panic!("expected non-null Jsonb at ${idx1}, got {other:?}"),
    }
}

fn p_opt_json(params: &[PgValue], idx1: usize) -> Option<Value> {
    match &params[idx1 - 1] {
        PgValue::Jsonb(v) => v.clone(),
        other => panic!("expected opt Jsonb at ${idx1}, got {other:?}"),
    }
}

fn p_text_arr(params: &[PgValue], idx1: usize) -> Vec<String> {
    match &params[idx1 - 1] {
        PgValue::TextArray(v) => v.clone(),
        other => panic!("expected non-null TextArray at ${idx1}, got {other:?}"),
    }
}

fn parse_qualified_after<'a>(sql: &'a str, kw: &str) -> Option<(String, String, &'a str)> {
    let pos = sql.find(kw)?;
    let rest = sql[pos + kw.len()..].trim_start();
    let rest = rest.strip_prefix('"')?;
    let end_s = rest.find('"')?;
    let schema = rest[..end_s].to_string();
    let rest = rest[end_s + 1..].strip_prefix(".\"")?;
    let end_t = rest.find('"')?;
    let table = rest[..end_t].to_string();
    Some((schema, table, &rest[end_t + 1..]))
}

fn parse_param_after(sql: &str, needle: &str) -> Option<usize> {
    let pos = sql.find(needle)?;
    let rest = &sql[pos + needle.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    t.strip_prefix('"')
        .and_then(|x| x.strip_suffix('"'))
        .unwrap_or(t)
        .to_string()
}

fn pg_key_str(v: &PgValue) -> String {
    match v {
        PgValue::Bool(None)
        | PgValue::Int64(None)
        | PgValue::Float64(None)
        | PgValue::Text(None)
        | PgValue::Bytes(None)
        | PgValue::Jsonb(None) => "<NULL>".into(),
        PgValue::Bool(Some(b)) => format!("b:{b}"),
        PgValue::Int64(Some(i)) => format!("i:{i}"),
        PgValue::Float64(Some(f)) => format!("f:{:016x}", f.to_bits()),
        PgValue::Text(Some(s)) => format!("t:{s}"),
        PgValue::Bytes(Some(b)) => format!("x:{b:?}"),
        PgValue::Jsonb(Some(j)) => format!("j:{j}"),
        PgValue::TextArray(a) => format!("a:{a:?}"),
    }
}

fn pg_is_null(v: &PgValue) -> bool {
    v.is_null()
}

fn normalize_null(v: PgValue) -> PgValue {
    v
}

/// PostgreSQL `JSONB @>` containment semantics.
fn jsonb_contains(haystack: &Value, needle: &Value) -> bool {
    match (haystack, needle) {
        (Value::Object(h), Value::Object(n)) => n
            .iter()
            .all(|(k, nv)| h.get(k).is_some_and(|hv| jsonb_contains(hv, nv))),
        (Value::Array(h), Value::Array(n)) => n.iter().all(|nv| {
            h.iter().any(|hv| match nv {
                Value::Object(_) | Value::Array(_) => jsonb_contains(hv, nv),
                _ => hv == nv || matches!(hv, Value::Array(_) if jsonb_contains(hv, nv)),
            })
        }),
        (Value::Array(h), scalar) if !scalar.is_object() => h.iter().any(|hv| hv == scalar),
        _ => haystack == needle,
    }
}

fn pg_eq(a: &PgValue, b: &PgValue) -> Option<bool> {
    if pg_is_null(a) || pg_is_null(b) {
        return None;
    }
    Some(match (a, b) {
        (PgValue::Bool(Some(x)), PgValue::Bool(Some(y))) => x == y,
        (PgValue::Int64(Some(x)), PgValue::Int64(Some(y))) => x == y,
        (PgValue::Float64(Some(x)), PgValue::Float64(Some(y))) => x == y,
        (PgValue::Text(Some(x)), PgValue::Text(Some(y))) => x == y,
        (PgValue::Bytes(Some(x)), PgValue::Bytes(Some(y))) => x == y,
        (PgValue::Jsonb(Some(x)), PgValue::Jsonb(Some(y))) => x == y,
        (PgValue::TextArray(x), PgValue::TextArray(y)) => x == y,
        _ => false,
    })
}

fn pg_cmp(a: &PgValue, b: &PgValue) -> Option<Ordering> {
    if pg_is_null(a) || pg_is_null(b) {
        return None;
    }
    match (a, b) {
        (PgValue::Bool(Some(x)), PgValue::Bool(Some(y))) => Some(x.cmp(y)),
        (PgValue::Int64(Some(x)), PgValue::Int64(Some(y))) => Some(x.cmp(y)),
        (PgValue::Float64(Some(x)), PgValue::Float64(Some(y))) => x.partial_cmp(y),
        (PgValue::Text(Some(x)), PgValue::Text(Some(y))) => Some(x.cmp(y)),
        (PgValue::Bytes(Some(x)), PgValue::Bytes(Some(y))) => Some(x.cmp(y)),
        (PgValue::Jsonb(Some(x)), PgValue::Jsonb(Some(y))) => {
            Some(x.to_string().cmp(&y.to_string()))
        }
        _ => None,
    }
}

fn default_value_for_literal(pg_ty: &str, lit: &str) -> PgValue {
    let l = lit.trim();
    if l.starts_with("NULL") {
        return match pg_ty {
            "BOOLEAN" => PgValue::Bool(None),
            "BIGINT" => PgValue::Int64(None),
            "DOUBLE PRECISION" => PgValue::Float64(None),
            "TEXT" => PgValue::Text(None),
            "BYTEA" => PgValue::Bytes(None),
            "JSONB" => PgValue::Jsonb(None),
            _ => PgValue::Text(None),
        };
    }
    match pg_ty {
        "TEXT" => PgValue::text(l.trim_matches('\'')),
        "BIGINT" => PgValue::int64(
            l.split("::")
                .next()
                .unwrap_or("0")
                .trim()
                .parse::<i64>()
                .unwrap_or(0),
        ),
        "DOUBLE PRECISION" => PgValue::float64(
            l.split("::")
                .next()
                .unwrap_or("0")
                .trim()
                .parse::<f64>()
                .unwrap_or(0.0),
        ),
        "BOOLEAN" => PgValue::bool(l.eq_ignore_ascii_case("TRUE")),
        "BYTEA" => PgValue::bytes(Vec::new()),
        "JSONB" => {
            let raw = l
                .split("::")
                .next()
                .unwrap_or("'null'")
                .trim()
                .trim_matches('\'');
            PgValue::jsonb(serde_json::from_str(raw).unwrap_or(Value::Null))
        }
        _ => PgValue::Text(None),
    }
}

fn null_for_pg_type(pg_ty: &str) -> PgValue {
    match pg_ty {
        "BOOLEAN" => PgValue::Bool(None),
        "BIGINT" => PgValue::Int64(None),
        "DOUBLE PRECISION" => PgValue::Float64(None),
        "TEXT" => PgValue::Text(None),
        "BYTEA" => PgValue::Bytes(None),
        "JSONB" => PgValue::Jsonb(None),
        _ => PgValue::Text(None),
    }
}

// --- DDL execution ---

fn exec_ddl(db: &mut DbState, raw_sql: &str) -> Result<(), PgError> {
    let sql = raw_sql.trim();
    if let Some(rest) = sql.strip_prefix("CREATE SCHEMA IF NOT EXISTS ") {
        let schema = unquote(rest.trim_end_matches(';'));
        db.schemas.entry(schema).or_default();
        return Ok(());
    }
    if sql.starts_with("CREATE TABLE IF NOT EXISTS ") {
        let (schema, table, after) = parse_qualified_after(sql, "CREATE TABLE IF NOT EXISTS ")
            .ok_or_else(|| PgError::Query(format!("bad CREATE TABLE: {sql}")))?;
        let sd = db.schemas.entry(schema).or_default();
        if impromptu_postgres_store::is_core_table(&table) {
            sd.core_tables.insert(table);
            return Ok(());
        }
        if sd.dynamic.contains_key(&table) {
            return Ok(());
        }
        let inner = after
            .trim()
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| PgError::Query(format!("bad CREATE TABLE cols: {sql}")))?;
        let mut dt = DynamicTable::default();
        for part in split_top_level_commas(inner) {
            let p = part.trim();
            if let Some(pk_rest) = p.strip_prefix("PRIMARY KEY (") {
                let pk_inner = pk_rest.trim_end_matches(')');
                let cols: Vec<String> = pk_inner.split(',').map(unquote).collect();
                if let Some(last) = cols.last() {
                    dt.pk = last.clone();
                }
                continue;
            }
            if let Some(stripped) = p.strip_prefix('"') {
                let end = stripped.find('"').unwrap();
                let col_name = stripped[..end].to_string();
                let rest_ty = stripped[end + 1..].trim();
                let pg_ty = parse_pg_type(rest_ty);
                let nullable = !rest_ty.contains("NOT NULL");
                let def = rest_ty.find("DEFAULT ").map(|i| {
                    let d = rest_ty[i + "DEFAULT ".len()..].trim();
                    let d = d.split(" CHECK").next().unwrap_or(d);
                    default_value_for_literal(pg_ty, d)
                });
                dt.columns
                    .push((col_name, pg_ty.to_string(), nullable, def));
            }
        }
        sd.dynamic.insert(table, dt);
        return Ok(());
    }
    if let Some(idx_part) = sql.strip_prefix("CREATE UNIQUE INDEX IF NOT EXISTS ") {
        let idx_name = unquote(idx_part.split(" ON ").next().unwrap_or(""));
        let (schema, table, after) = parse_qualified_after(sql, " ON ")
            .ok_or_else(|| PgError::Query(format!("bad CREATE UNIQUE INDEX: {sql}")))?;
        let sd = db.schemas.entry(schema).or_default();
        if let Some(dt) = sd.dynamic.get_mut(&table) {
            if !dt.unique_indexes.iter().any(|(n, _)| n == &idx_name) {
                let cols_s = after.trim().trim_start_matches('(').trim_end_matches(')');
                let cols: Vec<String> = cols_s
                    .split(',')
                    .map(unquote)
                    .filter(|c| c != "scope")
                    .collect();
                dt.unique_indexes.push((idx_name, cols));
            }
        }
        return Ok(());
    }
    if sql.starts_with("CREATE INDEX IF NOT EXISTS ") || sql.starts_with("DROP INDEX IF EXISTS ") {
        return Ok(());
    }
    if sql.starts_with("ALTER TABLE ") {
        let (schema, table, after) = parse_qualified_after(sql, "ALTER TABLE ")
            .ok_or_else(|| PgError::Query(format!("bad ALTER TABLE: {sql}")))?;
        let sd = db.schemas.entry(schema).or_default();
        if let Some(dt) = sd.dynamic.get_mut(&table) {
            if let Some(col_rest) = after.trim().strip_prefix("ADD COLUMN IF NOT EXISTS \"") {
                let end = col_rest.find('"').unwrap();
                let col_name = col_rest[..end].to_string();
                let rest_ty = col_rest[end + 1..].trim();
                if !dt.columns.iter().any(|(c, _, _, _)| c == &col_name) {
                    let pg_ty = parse_pg_type(rest_ty);
                    let nullable = !rest_ty.contains("NOT NULL");
                    let fill = if let Some(i) = rest_ty.find("DEFAULT ") {
                        default_value_for_literal(pg_ty, &rest_ty[i + "DEFAULT ".len()..])
                    } else {
                        null_for_pg_type(pg_ty)
                    };
                    for row in dt.rows.values_mut() {
                        row.insert(col_name.clone(), fill.clone());
                    }
                    dt.columns
                        .push((col_name, pg_ty.to_string(), nullable, Some(fill)));
                }
            } else if let Some(col_rest) = after.trim().strip_prefix("ALTER COLUMN \"") {
                let end = col_rest.find('"').unwrap();
                let col_name = col_rest[..end].to_string();
                let action = col_rest[end + 1..].trim();
                if action == "DROP DEFAULT" {
                    if let Some(c) = dt.columns.iter_mut().find(|(n, _, _, _)| n == &col_name) {
                        c.3 = None;
                    }
                } else if let Some(lit) = action.strip_prefix("SET DEFAULT ") {
                    if let Some(c) = dt.columns.iter_mut().find(|(n, _, _, _)| n == &col_name) {
                        c.3 = Some(default_value_for_literal(&c.1, lit.trim()));
                    }
                } else if let Some(ty_rest) = action.strip_prefix("TYPE ") {
                    let new_ty = parse_pg_type(ty_rest);
                    if let Some(c) = dt.columns.iter_mut().find(|(n, _, _, _)| n == &col_name) {
                        c.1 = new_ty.to_string();
                    }
                    for row in dt.rows.values_mut() {
                        if let Some(val) = row.get_mut(&col_name) {
                            *val = match (new_ty, &*val) {
                                ("BOOLEAN", PgValue::Int64(v)) => PgValue::Bool(v.map(|i| i != 0)),
                                ("BOOLEAN", PgValue::Bool(v)) => PgValue::Bool(*v),
                                ("JSONB", PgValue::Text(None)) => PgValue::Jsonb(None),
                                ("JSONB", PgValue::Text(Some(s))) => {
                                    let parsed: Value = serde_json::from_str(s).map_err(|e| {
                                        PgError::Query(format!(
                                            "invalid input syntax for jsonb: {e}"
                                        ))
                                    })?;
                                    PgValue::Jsonb(Some(parsed))
                                }
                                ("JSONB", PgValue::Jsonb(v)) => PgValue::Jsonb(v.clone()),
                                (_, v) if v.is_null() => null_for_pg_type(new_ty),
                                (ty, other) => {
                                    return Err(PgError::Query(format!(
                                        "fake driver cannot cast {other:?} to {ty}"
                                    )));
                                }
                            };
                        }
                    }
                }
            }
        }
        return Ok(());
    }
    if sql.starts_with("DROP TABLE IF EXISTS ") {
        let (schema, table, _) = parse_qualified_after(sql, "DROP TABLE IF EXISTS ")
            .ok_or_else(|| PgError::Query(format!("bad DROP TABLE: {sql}")))?;
        if let Some(sd) = db.schemas.get_mut(&schema) {
            sd.core_tables.remove(&table);
            sd.dynamic.remove(&table);
        }
        return Ok(());
    }
    Err(PgError::Query(format!("fake driver unhandled DDL: {sql}")))
}

fn parse_pg_type(rest_ty: &str) -> &'static str {
    for ty in [
        "DOUBLE PRECISION",
        "BOOLEAN",
        "BIGINT",
        "BYTEA",
        "JSONB",
        "TEXT",
    ] {
        if rest_ty.starts_with(ty) {
            return ty;
        }
    }
    "TEXT"
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn check_dynamic_unique(
    dt: &DynamicTable,
    scope: &str,
    pk_key: &str,
    row: &BTreeMap<String, PgValue>,
) -> Result<(), PgError> {
    // Also rebuild from store_tables indexes if registered on CREATE UNIQUE INDEX.
    for (idx_name, cols) in &dt.unique_indexes {
        let vals: Vec<PgValue> = cols
            .iter()
            .map(|c| row.get(c).cloned().unwrap_or(PgValue::Text(None)))
            .collect();
        // PostgreSQL UNIQUE treats NULLs as distinct.
        if vals.iter().any(pg_is_null) {
            continue;
        }
        for ((r_scope, r_pk), other) in &dt.rows {
            if r_scope != scope || r_pk == pk_key {
                continue;
            }
            let matches = cols
                .iter()
                .zip(vals.iter())
                .all(|(c, v)| other.get(c).and_then(|ov| pg_eq(ov, v)).unwrap_or(false));
            if matches {
                return Err(PgError::UniqueViolation(format!(
                    "duplicate key value violates unique constraint \"{idx_name}\""
                )));
            }
        }
    }
    Ok(())
}

// --- Query execution ---

fn contains_ascii_ci(haystack: &str, needle_upper: &str) -> bool {
    let n = needle_upper.as_bytes();
    if n.is_empty() {
        return true;
    }
    haystack
        .as_bytes()
        .windows(n.len())
        .any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_uppercase() == *b))
}

fn starts_with_select(sql: &str) -> bool {
    sql.strip_prefix("SELECT")
        .is_some_and(|rest| rest.starts_with(char::is_whitespace))
}

/// Returns `true` only for pure read-only `SELECT` statements that neither mutate `DbState`, emit
/// notifications, nor acquire row/advisory locks. All other SQL fails closed to the `tx_gate`-
/// serialized mutating path.
fn is_readonly_query(raw_sql: &str) -> bool {
    let sql = raw_sql.trim();
    if !starts_with_select(sql) {
        return false;
    }
    !(contains_ascii_ci(sql, "PG_ADVISORY_XACT_LOCK")
        || contains_ascii_ci(sql, "PG_NOTIFY")
        || contains_ascii_ci(sql, "FOR UPDATE")
        || contains_ascii_ci(sql, "FOR NO KEY UPDATE")
        || contains_ascii_ci(sql, "FOR SHARE")
        || contains_ascii_ci(sql, "FOR KEY SHARE"))
}

fn schema_or_empty<'a>(db: &'a DbState, schema: &str) -> &'a SchemaData {
    static EMPTY: OnceLock<SchemaData> = OnceLock::new();
    db.schemas
        .get(schema)
        .unwrap_or_else(|| EMPTY.get_or_init(SchemaData::default))
}

fn exec_query_mut(
    driver: &FakePgDriver,
    working: &mut Arc<DbState>,
    notifies: &mut Vec<PgNotification>,
    raw_sql: &str,
    params: &[PgValue],
) -> Result<Vec<PgRow>, PgError> {
    let sql = raw_sql.trim();
    if sql == "SELECT pg_advisory_xact_lock($1)" {
        let _ = p_i64(params, 1);
        driver.make_mut_state(working).advisory_locks_acquired += 1;
        return Ok(vec![PgRow::new(vec![PgValue::Text(None)])]);
    }
    if sql == "SELECT pg_notify($1, $2)" {
        let payload = p_text(params, 2);
        if payload.len() >= 8_000 {
            return Err(PgError::Query("payload string too long".into()));
        }
        notifies.push(PgNotification {
            channel: p_text(params, 1),
            payload,
        });
        return Ok(vec![PgRow::new(vec![PgValue::Text(None)])]);
    }
    // DML ... RETURNING queries.
    if sql.starts_with("UPDATE ") {
        let (schema, table, _) = parse_qualified_after(sql, "UPDATE ")
            .ok_or_else(|| PgError::Query(format!("fake driver unhandled UPDATE: {sql}")))?;
        let sd = driver
            .make_mut_state(working)
            .schemas
            .entry(schema)
            .or_default();
        return exec_update_returning(sd, &table, sql, params);
    }
    if sql.starts_with("INSERT INTO ") {
        let (schema, table, _) = parse_qualified_after(sql, "INSERT INTO ")
            .ok_or_else(|| PgError::Query(format!("fake driver unhandled INSERT: {sql}")))?;
        let sd = driver
            .make_mut_state(working)
            .schemas
            .entry(schema)
            .or_default();
        return exec_insert_returning(sd, &table, sql, params);
    }
    exec_query_readonly(working, sql, params)
}

fn exec_query_readonly(
    db: &DbState,
    sql: &str,
    params: &[PgValue],
) -> Result<Vec<PgRow>, PgError> {
    let sql = sql.trim();
    if !starts_with_select(sql) {
        return Err(PgError::Query(format!("fake driver unhandled query: {sql}")));
    }

    // Subquery SyncMeta & HeadSeq projections.
    if sql.contains("key = 'store_uid'") && sql.contains("MAX(seq)") {
        let (schema, _, _) = parse_qualified_after(sql, "FROM ").unwrap();
        let sd = schema_or_empty(db, &schema);
        let scope = p_text(params, 1);
        let max_seq = sd
            .events
            .iter()
            .filter(|((s, _), _)| s == &scope)
            .map(|((_, seq), _)| *seq)
            .max()
            .unwrap_or(0);
        return Ok(vec![PgRow::new(vec![
            PgValue::opt_text(sd.meta.get(&(scope.clone(), "store_uid".into())).cloned()),
            PgValue::opt_text(
                sd.meta
                    .get(&(scope.clone(), "schema_version".into()))
                    .cloned(),
            ),
            PgValue::opt_text(sd.meta.get(&(scope.clone(), "head_seq".into())).cloned()),
            PgValue::opt_text(sd.meta.get(&(scope, "events_floor_seq".into())).cloned()),
            PgValue::int64(max_seq),
        ])]);
    }
    if sql.contains("key = 'head_seq'") && sql.contains("MAX(seq)") {
        let (schema, _, _) = parse_qualified_after(sql, "FROM ").unwrap();
        let sd = schema_or_empty(db, &schema);
        let scope = p_text(params, 1);
        let max_seq = sd
            .events
            .iter()
            .filter(|((s, _), _)| s == &scope)
            .map(|((_, seq), _)| *seq)
            .max()
            .unwrap_or(0);
        return Ok(vec![PgRow::new(vec![
            PgValue::opt_text(sd.meta.get(&(scope.clone(), "head_seq".into())).cloned()),
            PgValue::opt_text(sd.meta.get(&(scope, "events_floor_seq".into())).cloned()),
            PgValue::int64(max_seq),
        ])]);
    }

    // Batched `unnest` incoming-edge probe and bounded LATERAL BFS frontier queries.
    if sql.starts_with("SELECT f.dst FROM unnest($2::TEXT[]) AS f(dst)") {
        let (schema, _, _) = parse_qualified_after(sql, "SELECT 1 FROM ")
            .ok_or_else(|| PgError::Query(format!("fake driver unhandled probe: {sql}")))?;
        let sd = schema_or_empty(db, &schema);
        return query_incoming_roots_probe(sd, params);
    }
    if sql.starts_with(
        "SELECT f.ord, e.src, e.dst, e.kind, e.created_at, e.owner \
         FROM unnest($2::TEXT[]) WITH ORDINALITY AS f(dst, ord)",
    ) {
        let (schema, _, _) = parse_qualified_after(sql, "n.owner FROM ")
            .ok_or_else(|| PgError::Query(format!("fake driver unhandled frontier: {sql}")))?;
        let sd = schema_or_empty(db, &schema);
        return query_incoming_frontier(sd, sql, params);
    }

    // Batched per-node LATERAL tag-entry query (`Snapshot` coalesced `NodeTagEntries` with `tag: None`).
    if sql.starts_with("SELECT e.tag, e.node_id, e.source, e.created_at FROM ")
        && sql.contains("CROSS JOIN LATERAL (")
    {
        check_no_nul_params(params)?;
        let (schema, _, _) = parse_qualified_after(sql, "FROM ")
            .or_else(|| {
                sql.find("CROSS JOIN LATERAL (")
                    .and_then(|pos| parse_qualified_after(&sql[pos..], "FROM "))
            })
            .ok_or_else(|| PgError::Query(format!("fake driver unhandled lateral tags: {sql}")))?;
        let sd = schema_or_empty(db, &schema);
        let scope = p_text(params, 1);
        let raw_ids = p_text_arr(params, 2);
        let ids: Vec<String> = if sql.contains("ANY($2") || sql.contains("SELECT DISTINCT") {
            raw_ids
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        } else {
            raw_ids
        };
        let require_live = sql.contains("NOT n.deleted");
        let per_node_limit = p_i64(params, 3).max(0) as usize;
        let mut combined: Vec<(&String, &String, &TagIdxRec)> = Vec::new();
        for nid in &ids {
            if require_live {
                let live = sd
                    .nodes
                    .get(&(scope.clone(), nid.clone()))
                    .is_some_and(|n| !n.deleted);
                if !live {
                    continue;
                }
            }
            let mut per_node: Vec<(&String, &String, &TagIdxRec)> = sd
                .tag_index
                .iter()
                .filter(|((s, _, node_id), _)| s == &scope && node_id == nid)
                .map(|((_, tag, node_id), rec)| (tag, node_id, rec))
                .collect();
            per_node.sort_by(|a, b| {
                b.2.created_at
                    .cmp(&a.2.created_at)
                    .then_with(|| b.1.cmp(a.1))
                    .then_with(|| a.0.cmp(b.0))
            });
            per_node.truncate(per_node_limit);
            combined.extend(per_node);
        }
        combined.sort_by(|a, b| {
            b.2.created_at
                .cmp(&a.2.created_at)
                .then_with(|| b.1.cmp(a.1))
                .then_with(|| a.0.cmp(b.0))
        });
        return Ok(combined
            .into_iter()
            .map(|(tag, nid, rec)| {
                PgRow::new(vec![
                    PgValue::text(tag.clone()),
                    PgValue::text(nid.clone()),
                    PgValue::text(rec.source.clone()),
                    PgValue::int64(rec.created_at),
                ])
            })
            .collect());
    }

    // Standard SELECT FROM "<schema>"."<table>" ...
    let (schema, table, _) = parse_qualified_after(sql, "FROM ")
        .ok_or_else(|| PgError::Query(format!("fake driver unhandled SELECT: {sql}")))?;
    if table == "store_migrations" {
        let Some(sd) = db
            .schemas
            .get(&schema)
            .filter(|sd| sd.core_tables.contains("store_migrations"))
        else {
            return Err(PgError::UndefinedTable(format!(
                "relation \"{schema}\".\"store_migrations\" does not exist"
            )));
        };
        let wanted: Option<BTreeSet<i64>> = sql
            .contains("WHERE version IN (")
            .then(|| (1..=params.len()).map(|i| p_i64(params, i)).collect());
        return Ok(sd
            .migrations
            .keys()
            .copied()
            .filter(|v| wanted.as_ref().is_none_or(|set| set.contains(v)))
            .map(|v| PgRow::new(vec![PgValue::int64(v)]))
            .collect());
    }
    if table == "store_meta" && sql.contains("key = ANY($2::TEXT[])") {
        let Some(sd) = db
            .schemas
            .get(&schema)
            .filter(|sd| sd.core_tables.contains("store_meta"))
        else {
            return Err(PgError::UndefinedTable(format!(
                "relation \"{schema}\".\"store_meta\" does not exist"
            )));
        };
        let scope = p_text(params, 1);
        let keys: BTreeSet<String> = p_text_arr(params, 2).into_iter().collect();
        return Ok(keys
            .into_iter()
            .filter_map(|k| {
                sd.meta
                    .get(&(scope.clone(), k.clone()))
                    .map(|v| PgRow::new(vec![PgValue::text(k), PgValue::text(v.clone())]))
            })
            .collect());
    }
    let sd = schema_or_empty(db, &schema);
    match table.as_str() {
        "store_meta" => {
            let scope = p_text(params, 1);
            let key = if sql.contains("key = 'head_seq'") {
                "head_seq".to_string()
            } else {
                p_text(params, 2)
            };
            Ok(sd
                .meta
                .get(&(scope, key))
                .map(|v| PgRow::new(vec![PgValue::text(v.clone())]))
                .into_iter()
                .collect())
        }
        "nodes" => query_nodes(sd, sql, params),
        "node_tag_index" => query_node_tag_index(sd, sql, params),
        "edges" => query_edges(sd, sql, params),
        "events" => query_events(sd, sql, params),
        "blobs" => {
            let scope = p_text(params, 1);
            if sql.starts_with("SELECT COUNT(*)") {
                let only_blobs = sql.contains("starts_with(path, 'blobs/')");
                let cnt = sd
                    .blobs
                    .keys()
                    .filter(|(s, p)| s == &scope && (!only_blobs || p.starts_with("blobs/")))
                    .count() as i64;
                return Ok(vec![PgRow::new(vec![PgValue::int64(cnt)])]);
            }
            if sql.starts_with("SELECT path, sha256, size_bytes ") {
                let after =
                    parse_param_after(sql, "AND path COLLATE \"C\" > $").map(|i| p_text(params, i));
                let limit = parse_param_after(sql, "LIMIT $")
                    .map(|i| p_i64(params, i).max(0) as usize)
                    .unwrap_or(usize::MAX);
                return Ok(sd
                    .blobs
                    .iter()
                    .filter(|((s, p), _)| {
                        s == &scope
                            && p.starts_with("blobs/")
                            && after.as_ref().is_none_or(|c| p > c)
                    })
                    .take(limit)
                    .map(|((_, p), b)| {
                        PgRow::new(vec![
                            PgValue::text(p.clone()),
                            PgValue::text(b.sha256.clone()),
                            PgValue::int64(b.size_bytes),
                        ])
                    })
                    .collect());
            }
            let path = p_text(params, 2);
            let Some(b) = sd.blobs.get(&(scope, path)) else {
                return Ok(Vec::new());
            };
            if sql.starts_with("SELECT size_bytes ") {
                Ok(vec![PgRow::new(vec![PgValue::int64(b.size_bytes)])])
            } else if sql.starts_with("SELECT data ") {
                Ok(vec![PgRow::new(vec![PgValue::bytes(b.data.clone())])])
            } else {
                Ok(vec![PgRow::new(vec![PgValue::int64(1)])])
            }
        }
        "store_tables" => {
            if sql.starts_with("SELECT COUNT(*)") {
                let name = p_text(params, 1);
                let cnt = sd.store_tables.keys().filter(|(_, n)| n == &name).count() as i64;
                Ok(vec![PgRow::new(vec![PgValue::int64(cnt)])])
            } else if sql.starts_with("SELECT t.name, m.value ") && sql.contains("LEFT JOIN ") {
                let scope = p_text(params, 1);
                let names: BTreeSet<String> = p_text_arr(params, 2).into_iter().collect();
                let rows = names
                    .into_iter()
                    .filter(|n| sd.store_tables.contains_key(&(scope.clone(), n.clone())))
                    .map(|n| {
                        let key = impromptu_store::table_rev_meta_key(&n);
                        let val = sd.meta.get(&(scope.clone(), key)).cloned();
                        PgRow::new(vec![PgValue::text(n), PgValue::Text(val)])
                    })
                    .collect();
                Ok(rows)
            } else if sql.starts_with("SELECT name, spec_json ") {
                let scope = p_text(params, 1);
                let rows = sd
                    .store_tables
                    .iter()
                    .filter(|((s, _), _)| s == &scope)
                    .map(|((_, n), rec)| {
                        PgRow::new(vec![
                            PgValue::text(n.clone()),
                            PgValue::jsonb(rec.spec_json.clone()),
                        ])
                    })
                    .collect();
                Ok(rows)
            } else if sql.starts_with("SELECT scope, spec_json, version ") {
                let name = p_text(params, 1);
                let rows = sd
                    .store_tables
                    .iter()
                    .filter(|((_, n), _)| n == &name)
                    .map(|((scp, _), rec)| {
                        PgRow::new(vec![
                            PgValue::text(scp.clone()),
                            PgValue::jsonb(rec.spec_json.clone()),
                            PgValue::int64(rec.version),
                        ])
                    })
                    .collect();
                Ok(rows)
            } else {
                let scope = p_text(params, 1);
                let name = p_text(params, 2);
                let Some(rec) = sd.store_tables.get(&(scope, name)) else {
                    return Ok(Vec::new());
                };
                if sql.starts_with("SELECT spec_json, version ") {
                    Ok(vec![PgRow::new(vec![
                        PgValue::jsonb(rec.spec_json.clone()),
                        PgValue::int64(rec.version),
                    ])])
                } else {
                    Ok(vec![PgRow::new(vec![PgValue::jsonb(
                        rec.spec_json.clone(),
                    )])])
                }
            }
        }
        "op_dedupe" => {
            if sql.starts_with("SELECT COUNT(*)") {
                let scope = p_text(params, 1);
                let cnt = sd.op_dedupe.keys().filter(|(s, _, _)| s == &scope).count() as i64;
                Ok(vec![PgRow::new(vec![PgValue::int64(cnt)])])
            } else if sql.contains("ORDER BY caller COLLATE") {
                let scope = p_text(params, 1);
                let (after, lim) = if params.len() == 4 {
                    (
                        Some((p_text(params, 2), p_text(params, 3))),
                        p_i64(params, 4).max(0) as usize,
                    )
                } else {
                    (None, p_i64(params, 2).max(0) as usize)
                };
                Ok(sd
                    .op_dedupe
                    .iter()
                    .filter(|((s, c, op), _)| {
                        s == &scope
                            && after
                                .as_ref()
                                .is_none_or(|(ac, aop)| (c.as_str(), op.as_str()) > (ac.as_str(), aop.as_str()))
                    })
                    .take(lim)
                    .map(|((_, c, op), d)| {
                        PgRow::new(vec![
                            PgValue::text(c.clone()),
                            PgValue::text(op.clone()),
                            PgValue::text(d.request_hash.clone()),
                            PgValue::text(d.status.clone()),
                            PgValue::opt_int64(d.seq),
                            PgValue::opt_jsonb(d.outcome_json.clone()),
                            PgValue::opt_text(d.error.clone()),
                            PgValue::text(d.boot_id.clone()),
                            PgValue::int64(d.created_at),
                            PgValue::int64(d.updated_at),
                            PgValue::opt_int64(d.lease_expires_at_ms),
                        ])
                    })
                    .collect())
            } else {
                let scope = p_text(params, 1);
                let caller = p_text(params, 2);
                let op_id = p_text(params, 3);
                Ok(sd
                    .op_dedupe
                    .get(&(scope, caller, op_id))
                    .map(|d| {
                        PgRow::new(vec![
                            PgValue::text(d.request_hash.clone()),
                            PgValue::text(d.status.clone()),
                            PgValue::opt_int64(d.seq),
                            PgValue::opt_jsonb(d.outcome_json.clone()),
                            PgValue::opt_text(d.error.clone()),
                            PgValue::text(d.boot_id.clone()),
                            PgValue::int64(d.created_at),
                            PgValue::int64(d.updated_at),
                            PgValue::opt_int64(d.lease_expires_at_ms),
                        ])
                    })
                    .into_iter()
                    .collect())
            }
        }
        dyn_tbl => query_dynamic(sd, dyn_tbl, sql, params),
    }
}

fn node_to_pg_row(n: &NodeRec) -> PgRow {
    PgRow::new(vec![
        PgValue::text(n.id.clone()),
        PgValue::text_array(n.tags.clone()),
        PgValue::text(n.owner.clone()),
        PgValue::jsonb(n.body.clone()),
        PgValue::int64(n.version),
        PgValue::int64(n.updated_at),
        PgValue::bool(n.deleted),
    ])
}

fn query_nodes(sd: &SchemaData, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
    let scope = p_text(params, 1);
    if sql.starts_with("SELECT COUNT(*)") {
        let cnt = sd
            .nodes
            .iter()
            .filter(|((s, _), n)| {
                if s != &scope {
                    return false;
                }
                if sql.contains("AND NOT deleted") {
                    !n.deleted
                } else if sql.contains("AND deleted") {
                    n.deleted
                } else {
                    true
                }
            })
            .count() as i64;
        return Ok(vec![PgRow::new(vec![PgValue::int64(cnt)])]);
    }
    if sql.starts_with("SELECT MAX(updated_at) ") {
        let max_ts = sd
            .nodes
            .iter()
            .filter(|((s, _), _)| s == &scope)
            .map(|(_, n)| n.updated_at)
            .max();
        return Ok(vec![PgRow::new(vec![PgValue::opt_int64(max_ts)])]);
    }
    if sql.contains("AND id = ANY($2)") || sql.contains("AND id = ANY($2::TEXT[])") {
        let ids: BTreeSet<String> = p_text_arr(params, 2).into_iter().collect();
        let require_live = sql.contains("AND NOT deleted");
        let id_only = sql.starts_with("SELECT id FROM ");
        return Ok(ids
            .into_iter()
            .filter_map(|id| sd.nodes.get(&(scope.clone(), id)))
            .filter(|n| !require_live || !n.deleted)
            .map(|n| {
                if id_only {
                    PgRow::new(vec![PgValue::text(n.id.clone())])
                } else {
                    node_to_pg_row(n)
                }
            })
            .collect());
    }
    if sql.starts_with("SELECT version FROM ") {
        let id = p_text(params, 2);
        return Ok(sd
            .nodes
            .get(&(scope, id))
            .filter(|n| !n.deleted)
            .map(|n| PgRow::new(vec![PgValue::int64(n.version)]))
            .into_iter()
            .collect());
    }
    if sql.contains("AND id = $2") {
        let id = p_text(params, 2);
        let require_live = sql.contains("AND NOT deleted");
        return Ok(sd
            .nodes
            .get(&(scope, id))
            .filter(|n| !require_live || !n.deleted)
            .map(node_to_pg_row)
            .into_iter()
            .collect());
    }
    let require_live = sql.contains("AND NOT deleted");
    let after_id = parse_param_after(sql, "AND id COLLATE \"C\" > $").map(|i| p_text(params, i));
    let min_updated_at = parse_param_after(sql, "AND updated_at >= $").map(|i| p_i64(params, i));
    let owner_f = parse_param_after(sql, "AND owner = $").map(|i| p_text(params, i));
    let body_contains = parse_param_after(sql, "AND body @> $").map(|i| p_json(params, i));
    let req_tags = parse_param_after(sql, "AND tags @> $").map(|i| p_text_arr(params, i));
    let any_tags = parse_param_after(sql, "AND tags && $").map(|i| p_text_arr(params, i));
    let excl_tags = parse_param_after(sql, "AND NOT (tags && $").map(|i| p_text_arr(params, i));
    let limit = parse_param_after(sql, "LIMIT $")
        .map(|i| p_i64(params, i).max(0) as usize)
        .unwrap_or(usize::MAX);

    let mut matched: Vec<&NodeRec> = sd
        .nodes
        .iter()
        .filter(|((s, id), n)| {
            if s != &scope || (require_live && n.deleted) {
                return false;
            }
            if after_id.as_ref().is_some_and(|c| id <= c) {
                return false;
            }
            if min_updated_at.is_some_and(|ts| n.updated_at < ts) {
                return false;
            }
            if let Some(ref o) = owner_f {
                if &n.owner != o {
                    return false;
                }
            }
            if let Some(ref needle) = body_contains {
                if !jsonb_contains(&n.body, needle) {
                    return false;
                }
            }
            if let Some(ref req) = req_tags {
                if !req.iter().all(|t| n.tags.contains(t)) {
                    return false;
                }
            }
            if let Some(ref any) = any_tags {
                if !any.iter().any(|t| n.tags.contains(t)) {
                    return false;
                }
            }
            if let Some(ref excl) = excl_tags {
                if excl.iter().any(|t| n.tags.contains(t)) {
                    return false;
                }
            }
            true
        })
        .map(|(_, n)| n)
        .collect();
    if sql.contains("ORDER BY id COLLATE \"C\" ASC") || sql.contains("ORDER BY id ASC") {
        matched.sort_by(|a, b| a.id.cmp(&b.id));
    } else if sql.contains("ORDER BY id COLLATE \"C\" DESC") || sql.contains("ORDER BY id DESC") {
        matched.sort_by(|a, b| b.id.cmp(&a.id));
    } else if sql.contains("ORDER BY updated_at ASC") {
        matched.sort_by(|a, b| {
            a.updated_at
                .cmp(&b.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
    } else {
        matched.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.id.cmp(&b.id))
        });
    }
    matched.truncate(limit);
    Ok(matched.into_iter().map(node_to_pg_row).collect())
}

fn query_node_tag_index(
    sd: &SchemaData,
    sql: &str,
    params: &[PgValue],
) -> Result<Vec<PgRow>, PgError> {
    let scope = p_text(params, 1);
    if sql.starts_with("SELECT COUNT(*)") {
        let cnt = sd.tag_index.keys().filter(|(s, _, _)| s == &scope).count() as i64;
        return Ok(vec![PgRow::new(vec![PgValue::int64(cnt)])]);
    }
    if sql.contains("ORDER BY tag COLLATE \"C\" ASC") {
        let after = sql
            .contains("tag COLLATE \"C\" > $2")
            .then(|| (p_text(params, 2), p_text(params, 3)));
        let limit = parse_param_after(sql, "LIMIT $")
            .map(|i| p_i64(params, i).max(0) as usize)
            .unwrap_or(usize::MAX);
        return Ok(sd
            .tag_index
            .iter()
            .filter(|((s, tag, nid), _)| {
                s == &scope && after.as_ref().is_none_or(|(ct, cn)| (tag, nid) > (ct, cn))
            })
            .take(limit)
            .map(|((_, tag, nid), rec)| {
                PgRow::new(vec![
                    PgValue::text(tag.clone()),
                    PgValue::text(nid.clone()),
                    PgValue::text(rec.source.clone()),
                    PgValue::int64(rec.created_at),
                ])
            })
            .collect());
    }
    let require_live = sql.contains("NOT n.deleted");
    let is_live = |nid: &str| {
        !require_live
            || sd
                .nodes
                .get(&(scope.clone(), nid.to_string()))
                .is_some_and(|n| !n.deleted)
    };
    if sql.starts_with(
        "SELECT n.id, n.tags, n.owner, n.body, n.version, n.updated_at, n.deleted, i.created_at ",
    ) {
        return query_tagged_page_rows(sd, sql, params);
    }
    if let Some(id_any_param) = parse_param_after(sql, "AND i.node_id = ANY($") {
        let ids: BTreeSet<String> = p_text_arr(params, id_any_param).into_iter().collect();
        let tag_f = parse_param_after(sql, "AND i.tag = $").map(|i| p_text(params, i));
        let mut items: Vec<(&String, &String, &TagIdxRec)> = sd
            .tag_index
            .iter()
            .filter(|((s, tag, nid), _)| {
                s == &scope
                    && ids.contains(nid)
                    && tag_f.as_ref().is_none_or(|t| t == tag)
                    && is_live(nid)
            })
            .map(|((_, tag, nid), rec)| (tag, nid, rec))
            .collect();
        items.sort_by(|a, b| {
            b.2.created_at
                .cmp(&a.2.created_at)
                .then_with(|| b.1.cmp(a.1))
                .then_with(|| a.0.cmp(b.0))
        });
        return Ok(items
            .into_iter()
            .map(|(tag, nid, rec)| {
                PgRow::new(vec![
                    PgValue::text(tag.clone()),
                    PgValue::text(nid.clone()),
                    PgValue::text(rec.source.clone()),
                    PgValue::int64(rec.created_at),
                ])
            })
            .collect());
    }
    if sql.contains("GROUP BY i.tag") {
        let pfx = parse_param_after(sql, "starts_with(i.tag, $").map(|i| p_text(params, i));
        let mut agg: BTreeMap<String, (i64, i64)> = BTreeMap::new();
        for ((s, tag, nid), rec) in &sd.tag_index {
            if s != &scope || !is_live(nid) {
                continue;
            }
            if let Some(ref p) = pfx {
                if !tag.starts_with(p) {
                    continue;
                }
            }
            let e = agg.entry(tag.clone()).or_insert((0, rec.created_at));
            e.0 += 1;
            e.1 = e.1.min(rec.created_at);
        }
        let mut rows: Vec<(String, i64, i64)> =
            agg.into_iter().map(|(t, (c, ts))| (t, c, ts)).collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        return Ok(rows
            .into_iter()
            .map(|(t, c, ts)| {
                PgRow::new(vec![
                    PgValue::text(t),
                    PgValue::int64(c),
                    PgValue::int64(ts),
                ])
            })
            .collect());
    }
    let id_f = parse_param_after(sql, "AND i.node_id = $").map(|i| p_text(params, i));
    let tag_f = parse_param_after(sql, "AND i.tag = $").map(|i| p_text(params, i));
    let bts_keyset = parse_param_after(sql, "AND (i.created_at < $").map(|i| p_i64(params, i));
    let bid_keyset = parse_param_after(sql, "AND i.node_id < $").map(|i| p_text(params, i));
    let bts_only = parse_param_after(sql, "AND i.created_at < $").map(|i| p_i64(params, i));
    let limit = parse_param_after(sql, "LIMIT $")
        .map(|i| p_i64(params, i).max(0) as usize)
        .unwrap_or(200);
    let mut items: Vec<(&String, &String, &TagIdxRec)> = sd
        .tag_index
        .iter()
        .filter(|((s, tag, nid), rec)| {
            if s != &scope || !is_live(nid) {
                return false;
            }
            if id_f.as_ref().is_some_and(|f| f != nid) {
                return false;
            }
            if tag_f.as_ref().is_some_and(|f| f != tag) {
                return false;
            }
            if let (Some(ts), Some(ref bid)) = (bts_keyset, &bid_keyset) {
                if !(rec.created_at < ts || (rec.created_at == ts && nid.as_str() < bid.as_str())) {
                    return false;
                }
            } else if let Some(ts) = bts_only {
                if rec.created_at >= ts {
                    return false;
                }
            }
            true
        })
        .map(|((_, tag, nid), rec)| (tag, nid, rec))
        .collect();
    items.sort_by(|a, b| {
        b.2.created_at
            .cmp(&a.2.created_at)
            .then_with(|| b.1.cmp(a.1))
            .then_with(|| a.0.cmp(b.0))
    });
    items.truncate(limit);
    Ok(items
        .into_iter()
        .map(|(tag, nid, rec)| {
            PgRow::new(vec![
                PgValue::text(tag.clone()),
                PgValue::text(nid.clone()),
                PgValue::text(rec.source.clone()),
                PgValue::int64(rec.created_at),
            ])
        })
        .collect())
}

fn parse_param_before(sql: &str, suffix: &str) -> Option<usize> {
    let pos = sql.find(suffix)?;
    let prefix = &sql[..pos];
    let dollar = prefix.rfind('$')?;
    prefix[dollar + 1..].parse().ok()
}

struct ParsedTagExclusion {
    excl: Option<Vec<String>>,
    cond: Option<(String, Vec<String>)>,
}

impl ParsedTagExclusion {
    fn allows(&self, node: &NodeRec) -> bool {
        if self
            .excl
            .as_ref()
            .is_some_and(|xs| xs.iter().any(|t| node.tags.contains(t)))
        {
            return false;
        }
        if let Some((unless, cond)) = &self.cond {
            if !node.tags.iter().any(|t| t == unless) && cond.iter().any(|t| node.tags.contains(t))
            {
                return false;
            }
        }
        true
    }
}

fn parse_node_tag_exclusion(sql: &str, params: &[PgValue]) -> ParsedTagExclusion {
    let excl = parse_param_after(sql, "AND NOT (n.tags && $").map(|i| p_text_arr(params, i));
    let cond = parse_param_before(sql, "::TEXT = ANY(n.tags) OR NOT (n.tags && $").map(|u_idx| {
        let c_idx = parse_param_after(sql, "OR NOT (n.tags && $")
            .expect("conditional exclude tags param after unless tag");
        (p_text(params, u_idx), p_text_arr(params, c_idx))
    });
    ParsedTagExclusion { excl, cond }
}

fn query_tagged_page_rows(
    sd: &SchemaData,
    sql: &str,
    params: &[PgValue],
) -> Result<Vec<PgRow>, PgError> {
    check_no_nul_params(params)?;
    let scope = p_text(params, 1);
    let tag = p_text(params, 2);
    let bts_keyset = parse_param_after(sql, "AND i.created_at <= $").map(|i| p_i64(params, i));
    let bid_keyset =
        parse_param_after(sql, "OR i.node_id COLLATE \"C\" < $").map(|i| p_text(params, i));
    let bts_only = parse_param_after(sql, "AND i.created_at < $").map(|i| p_i64(params, i));
    let req_tags = parse_param_after(sql, "AND n.tags @> $").map(|i| p_text_arr(params, i));
    let tag_excl = parse_node_tag_exclusion(sql, params);
    let excl_kinds = parse_param_after(sql, "ek.kind = ANY($").map(|i| p_text_arr(params, i));
    let mut excl_tagged = Vec::new();
    let mut idx = 0usize;
    while let Some(kp) = parse_param_after(sql, &format!("et{idx}.kind = ANY($")) {
        let ap = parse_param_after(sql, &format!("AND pt{idx}.tags && $"))
            .expect("target_any_tags param for out-edge filter");
        let ep = parse_param_after(sql, &format!("NOT (pt{idx}.tags && $"));
        excl_tagged.push((
            p_text_arr(params, kp),
            p_text_arr(params, ap),
            ep.map(|i| p_text_arr(params, i)).unwrap_or_default(),
        ));
        idx += 1;
    }
    let limit = parse_param_after(sql, "LIMIT $")
        .map(|i| p_i64(params, i).max(0) as usize)
        .unwrap_or(usize::MAX);

    let mut matched: Vec<(i64, &NodeRec)> = sd
        .tag_index
        .iter()
        .filter_map(|((s, t, nid), rec)| {
            if s != &scope || t != &tag {
                return None;
            }
            if let (Some(ts), Some(ref bid)) = (bts_keyset, &bid_keyset) {
                if !(rec.created_at <= ts && (rec.created_at < ts || nid.as_str() < bid.as_str())) {
                    return None;
                }
            } else if let Some(ts) = bts_only {
                if rec.created_at >= ts {
                    return None;
                }
            }
            let node = sd.nodes.get(&(scope.clone(), nid.clone()))?;
            if node.deleted {
                return None;
            }
            if req_tags
                .as_ref()
                .is_some_and(|rt| !rt.iter().all(|x| node.tags.contains(x)))
            {
                return None;
            }
            if !tag_excl.allows(node) {
                return None;
            }
            if excl_kinds.is_some() || !excl_tagged.is_empty() {
                let blocked = sd.edges.keys().any(|(es, src, dst, kind)| {
                    if es != &scope || src != &node.id {
                        return false;
                    }
                    let Some(tid) = dst.strip_prefix("node:") else {
                        return false;
                    };
                    if tid.is_empty() || tid == node.id {
                        return false;
                    }
                    let Some(target) = sd.nodes.get(&(scope.clone(), tid.to_string())) else {
                        return false;
                    };
                    if target.deleted {
                        return false;
                    }
                    if excl_kinds.as_ref().is_some_and(|ks| ks.contains(kind)) {
                        return true;
                    }
                    excl_tagged.iter().any(|(ks, any_t, excl_t)| {
                        ks.contains(kind)
                            && any_t.iter().any(|x| target.tags.contains(x))
                            && !excl_t.iter().any(|x| target.tags.contains(x))
                    })
                });
                if blocked {
                    return None;
                }
            }
            Some((rec.created_at, node))
        })
        .collect();
    matched.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.id.cmp(&a.1.id)));
    matched.truncate(limit);
    Ok(matched
        .into_iter()
        .map(|(ts, n)| {
            PgRow::new(vec![
                PgValue::text(n.id.clone()),
                PgValue::text_array(n.tags.clone()),
                PgValue::text(n.owner.clone()),
                PgValue::jsonb(n.body.clone()),
                PgValue::int64(n.version),
                PgValue::int64(n.updated_at),
                PgValue::bool(n.deleted),
                PgValue::int64(ts),
            ])
        })
        .collect())
}

fn query_incoming_roots_probe(sd: &SchemaData, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
    check_no_nul_params(params)?;
    let scope = p_text(params, 1);
    let dsts = p_text_arr(params, 2);
    let kinds: BTreeSet<String> = p_text_arr(params, 3).into_iter().collect();
    let mut out = Vec::new();
    for dst in dsts {
        let hit = sd.edges.keys().any(|(s, src, edst, kind)| {
            s == &scope
                && edst == &dst
                && kinds.contains(kind)
                && edst.strip_prefix("node:") != Some(src.as_str())
        });
        if hit {
            out.push(PgRow::new(vec![PgValue::text(dst)]));
        }
    }
    Ok(out)
}

fn query_incoming_frontier(
    sd: &SchemaData,
    sql: &str,
    params: &[PgValue],
) -> Result<Vec<PgRow>, PgError> {
    check_no_nul_params(params)?;
    let scope = p_text(params, 1);
    let dsts = p_text_arr(params, 2);
    let kinds: BTreeSet<String> = p_text_arr(params, 3).into_iter().collect();
    let visited: BTreeSet<String> = p_text_arr(params, 4).into_iter().collect();
    let tag_excl = parse_node_tag_exclusion(sql, params);
    let dedup_kinds = sql.contains("ep.src = e.src");
    let (inner_sql, outer_sql) = sql
        .split_once(") e ORDER BY ")
        .ok_or_else(|| PgError::Query(format!("malformed frontier SQL: {sql}")))?;
    let inner_limit = parse_param_after(inner_sql, "LIMIT $")
        .map(|i| p_i64(params, i).max(0) as usize)
        .unwrap_or(usize::MAX);
    let outer_limit = parse_param_after(outer_sql, "LIMIT $")
        .map(|i| p_i64(params, i).max(0) as usize)
        .unwrap_or(usize::MAX);

    let mut out = Vec::new();
    for (idx, dst) in dsts.iter().enumerate() {
        if out.len() >= outer_limit {
            break;
        }
        let ord = (idx + 1) as i64;
        let mut per_dst: Vec<(&String, &String, i64, &String)> = sd
            .edges
            .iter()
            .filter_map(|((s, src, edst, kind), ts)| {
                if s != &scope
                    || edst != dst
                    || !kinds.contains(kind)
                    || visited.contains(src)
                    || edst.strip_prefix("node:") == Some(src.as_str())
                {
                    return None;
                }
                let node = sd.nodes.get(&(scope.clone(), src.clone()))?;
                if node.deleted || !tag_excl.allows(node) {
                    return None;
                }
                Some((src, kind, *ts, &node.owner))
            })
            .collect();
        per_dst.sort_by(|a, b| {
            a.2.cmp(&b.2)
                .then_with(|| a.0.cmp(b.0))
                .then_with(|| a.1.cmp(b.1))
        });
        let mut seen_src = BTreeSet::new();
        let mut taken = 0usize;
        for (src, kind, ts, owner) in per_dst {
            if dedup_kinds && !seen_src.insert(src.as_str()) {
                continue;
            }
            out.push(PgRow::new(vec![
                PgValue::int64(ord),
                PgValue::text(src.clone()),
                PgValue::text(dst.clone()),
                PgValue::text(kind.clone()),
                PgValue::int64(ts),
                PgValue::text(owner.clone()),
            ]));
            taken += 1;
            if taken >= inner_limit || out.len() >= outer_limit {
                break;
            }
        }
    }
    Ok(out)
}

fn query_edges(sd: &SchemaData, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
    let scope = p_text(params, 1);
    if sql.starts_with("SELECT COUNT(*)") {
        let cnt = sd.edges.keys().filter(|(s, _, _, _)| s == &scope).count() as i64;
        return Ok(vec![PgRow::new(vec![PgValue::int64(cnt)])]);
    }
    if sql.contains("ORDER BY src COLLATE \"C\" ASC") {
        let after = sql
            .contains("src COLLATE \"C\" > $2")
            .then(|| (p_text(params, 2), p_text(params, 3), p_text(params, 4)));
        let limit = parse_param_after(sql, "LIMIT $")
            .map(|i| p_i64(params, i).max(0) as usize)
            .unwrap_or(usize::MAX);
        return Ok(sd
            .edges
            .iter()
            .filter(|((s, src, dst, k), _)| {
                s == &scope
                    && after
                        .as_ref()
                        .is_none_or(|(cs, cd, ck)| (src, dst, k) > (cs, cd, ck))
            })
            .take(limit)
            .map(|((_, src, dst, k), ts)| {
                PgRow::new(vec![
                    PgValue::text(src.clone()),
                    PgValue::text(dst.clone()),
                    PgValue::text(k.clone()),
                    PgValue::int64(*ts),
                ])
            })
            .collect());
    }
    if sql.starts_with("SELECT 1 FROM ") {
        let src = p_text(params, 2);
        let dst = p_text(params, 3);
        let kind = p_text(params, 4);
        return Ok(sd
            .edges
            .contains_key(&(scope, src, dst, kind))
            .then(|| PgRow::new(vec![PgValue::int64(1)]))
            .into_iter()
            .collect());
    }
    let src_any: Option<BTreeSet<String>> = parse_param_after(sql, "AND src = ANY($")
        .map(|i| p_text_arr(params, i).into_iter().collect());
    let dst_any: Option<BTreeSet<String>> = parse_param_after(sql, "AND dst = ANY($")
        .map(|i| p_text_arr(params, i).into_iter().collect());
    let src_f = parse_param_after(sql, "AND src = $").map(|i| p_text(params, i));
    let dst_f = parse_param_after(sql, "AND dst = $").map(|i| p_text(params, i));
    let kind_f = parse_param_after(sql, "AND kind = $").map(|i| p_text(params, i));
    let mut items: Vec<(&String, &String, &String, i64)> = sd
        .edges
        .iter()
        .filter(|((s, src, dst, k), _)| {
            s == &scope
                && src_any.as_ref().is_none_or(|set| set.contains(src))
                && dst_any.as_ref().is_none_or(|set| set.contains(dst))
                && src_f.as_ref().is_none_or(|f| f == src)
                && dst_f.as_ref().is_none_or(|f| f == dst)
                && kind_f.as_ref().is_none_or(|f| f == k)
        })
        .map(|((_, src, dst, k), ts)| (src, dst, k, *ts))
        .collect();
    items.sort_by(|a, b| {
        a.3.cmp(&b.3)
            .then_with(|| a.0.cmp(b.0))
            .then_with(|| a.1.cmp(b.1))
            .then_with(|| a.2.cmp(b.2))
    });
    Ok(items
        .into_iter()
        .map(|(src, dst, k, ts)| {
            PgRow::new(vec![
                PgValue::text(src.clone()),
                PgValue::text(dst.clone()),
                PgValue::text(k.clone()),
                PgValue::int64(ts),
            ])
        })
        .collect())
}

enum EventPred {
    True,
    KindAny(BTreeSet<String>),
    TargetAny(BTreeSet<String>),
    TargetUnnest(BTreeSet<String>),
    CreatedAtGe(i64),
    CreatedAtLe(i64),
    PayloadIsObject,
    PayloadKindIsString,
    PayloadKindEq(String),
    And(Vec<EventPred>),
    Or(Vec<EventPred>),
}

impl EventPred {
    fn eval(&self, ev: &EventRec) -> bool {
        match self {
            Self::True => true,
            Self::KindAny(ks) => ks.contains(&ev.kind),
            Self::TargetAny(ts) | Self::TargetUnnest(ts) => ts.contains(&ev.target),
            Self::CreatedAtGe(min_ts) => ev.created_at >= *min_ts,
            Self::CreatedAtLe(max_ts) => ev.created_at <= *max_ts,
            Self::PayloadIsObject => ev.payload.is_object(),
            Self::PayloadKindIsString => ev
                .payload
                .as_object()
                .and_then(|o| o.get("kind"))
                .is_some_and(Value::is_string),
            Self::PayloadKindEq(expected) => {
                ev.payload
                    .as_object()
                    .and_then(|o| o.get("kind"))
                    .and_then(|v| match v {
                        Value::String(s) => Some(s.clone()),
                        Value::Null => None,
                        other => Some(other.to_string()),
                    })
                    .as_deref()
                    == Some(expected.as_str())
            }
            Self::And(preds) => preds.iter().all(|p| p.eval(ev)),
            Self::Or(preds) => preds.iter().any(|p| p.eval(ev)),
        }
    }
}

fn strip_outer_parens(mut s: &str) -> &str {
    loop {
        let t = s.trim();
        if !(t.starts_with('(') && t.ends_with(')')) {
            return t;
        }
        let mut depth = 0usize;
        let mut in_quote = false;
        let mut wraps_all = true;
        for (i, ch) in t.char_indices() {
            if ch == '\'' {
                in_quote = !in_quote;
                continue;
            }
            if in_quote {
                continue;
            }
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 && i + 1 < t.len() {
                        wraps_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if wraps_all && depth == 0 {
            s = &t[1..t.len() - 1];
        } else {
            return t;
        }
    }
}

fn split_top_level_kw<'a>(s: &'a str, kw: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_quote = false;
    let mut start = 0usize;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' {
            in_quote = !in_quote;
            i += 1;
            continue;
        }
        if !in_quote {
            if b == b'(' {
                depth += 1;
                i += 1;
                continue;
            }
            if b == b')' {
                depth = depth.saturating_sub(1);
                i += 1;
                continue;
            }
            if depth == 0 && s[i..].starts_with(kw) {
                out.push(s[start..i].trim());
                i += kw.len();
                start = i;
                continue;
            }
        }
        i += 1;
    }
    out.push(s[start..].trim());
    out
}

fn parse_dollar_param(s: &str) -> Option<usize> {
    let rest = s.trim().strip_prefix('$')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let idx: usize = rest.parse().ok()?;
    (idx >= 1).then_some(idx)
}

fn parse_event_pred(expr: &str, params: &[PgValue]) -> Result<EventPred, PgError> {
    let e = strip_outer_parens(expr);
    let or_parts = split_top_level_kw(e, " OR ");
    if or_parts.len() > 1 {
        let preds = or_parts
            .into_iter()
            .map(|p| parse_event_pred(p, params))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(EventPred::Or(preds));
    }
    let and_parts = split_top_level_kw(e, " AND ");
    if and_parts.len() > 1 {
        let preds = and_parts
            .into_iter()
            .map(|p| parse_event_pred(p, params))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(EventPred::And(preds));
    }
    if e == "TRUE" {
        return Ok(EventPred::True);
    }
    if let Some(rest) = e
        .strip_prefix("kind = ANY(")
        .and_then(|s| s.strip_suffix("::TEXT[])"))
    {
        if let Some(idx) = parse_dollar_param(rest) {
            return Ok(EventPred::KindAny(
                p_text_arr(params, idx).into_iter().collect(),
            ));
        }
    }
    if let Some(rest) = e
        .strip_prefix("target = ANY(")
        .and_then(|s| s.strip_suffix("::TEXT[])"))
    {
        if let Some(idx) = parse_dollar_param(rest) {
            return Ok(EventPred::TargetAny(
                p_text_arr(params, idx).into_iter().collect(),
            ));
        }
    }
    if let Some(rest) = e
        .strip_prefix("target IN (SELECT unnest(")
        .and_then(|s| s.strip_suffix("::TEXT[]))"))
    {
        if let Some(idx) = parse_dollar_param(rest) {
            return Ok(EventPred::TargetUnnest(
                p_text_arr(params, idx).into_iter().collect(),
            ));
        }
    }
    if let Some(rest) = e.strip_prefix("created_at >= ") {
        if let Some(idx) = parse_dollar_param(rest) {
            return Ok(EventPred::CreatedAtGe(p_i64(params, idx)));
        }
    }
    if let Some(rest) = e.strip_prefix("created_at <= ") {
        if let Some(idx) = parse_dollar_param(rest) {
            return Ok(EventPred::CreatedAtLe(p_i64(params, idx)));
        }
    }
    if e == "jsonb_typeof(payload) = 'object'" {
        return Ok(EventPred::PayloadIsObject);
    }
    if e == "jsonb_typeof(payload->'kind') = 'string'" {
        return Ok(EventPred::PayloadKindIsString);
    }
    if let Some(rest) = e.strip_prefix("payload->>'kind' = ") {
        if let Some(idx) = parse_dollar_param(rest) {
            return Ok(EventPred::PayloadKindEq(p_text(params, idx)));
        }
    }
    Err(PgError::Query(format!(
        "fake driver unrecognized events WHERE predicate: {e}"
    )))
}

fn query_events(sd: &SchemaData, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
    check_no_nul_params(params)?;
    let scope = p_text(params, 1);
    if sql.starts_with("SELECT COUNT(*), MIN(seq), MAX(seq)") {
        let mut cnt = 0i64;
        let mut min_seq: Option<i64> = None;
        let mut max_seq: Option<i64> = None;
        for (s, seq) in sd.events.keys() {
            if s == &scope {
                cnt += 1;
                min_seq = Some(min_seq.map_or(*seq, |m| m.min(*seq)));
                max_seq = Some(max_seq.map_or(*seq, |m| m.max(*seq)));
            }
        }
        return Ok(vec![PgRow::new(vec![
            PgValue::int64(cnt),
            PgValue::opt_int64(min_seq),
            PgValue::opt_int64(max_seq),
        ])]);
    }
    if sql.starts_with("SELECT COUNT(*), COALESCE(MAX(seq), 0)") {
        let mut cnt = 0i64;
        let mut max_seq = 0i64;
        for (s, seq) in sd.events.keys() {
            if s == &scope {
                cnt += 1;
                max_seq = max_seq.max(*seq);
            }
        }
        return Ok(vec![PgRow::new(vec![
            PgValue::int64(cnt),
            PgValue::int64(max_seq),
        ])]);
    }
    if sql.starts_with("SELECT COUNT(*)") {
        let cutoff = parse_param_after(sql, "AND seq <= $").map(|i| p_i64(params, i));
        let cnt = sd
            .events
            .keys()
            .filter(|(s, seq)| s == &scope && cutoff.is_none_or(|c| *seq <= c))
            .count() as i64;
        return Ok(vec![PgRow::new(vec![PgValue::int64(cnt)])]);
    }

    let rest_after_select = sql
        .strip_prefix("SELECT seq, kind, actor, target, ")
        .ok_or_else(|| PgError::Query(format!("fake driver unrecognized events SELECT: {sql}")))?;
    let (payload_expr, after_proj) = rest_after_select
        .split_once(", created_at, client_op_id FROM ")
        .ok_or_else(|| {
            PgError::Query(format!(
                "fake driver unrecognized events SELECT list: {sql}"
            ))
        })?;
    let omit_payload_body = match payload_expr.trim() {
        "payload" => false,
        "CASE WHEN jsonb_typeof(payload) = 'object' THEN payload - 'body' ELSE payload END" => true,
        other => {
            return Err(PgError::Query(format!(
                "fake driver unrecognized events payload projection: {other}"
            )));
        }
    };
    let (_, after_where) = after_proj
        .split_once(" WHERE ")
        .ok_or_else(|| PgError::Query(format!("fake driver events query missing WHERE: {sql}")))?;
    let (where_part, order_part) = after_where.split_once(" ORDER BY seq ").ok_or_else(|| {
        PgError::Query(format!(
            "fake driver events query missing ORDER BY seq: {sql}"
        ))
    })?;
    let (dir_part, limit_part) = order_part
        .split_once(" LIMIT ")
        .ok_or_else(|| PgError::Query(format!("fake driver events query missing LIMIT: {sql}")))?;
    let descending = match dir_part.trim() {
        "ASC" => false,
        "DESC" => true,
        other => {
            return Err(PgError::Query(format!(
                "fake driver unrecognized events ORDER BY direction: {other}"
            )));
        }
    };
    let limit_idx = parse_dollar_param(limit_part).ok_or_else(|| {
        PgError::Query(format!(
            "fake driver unrecognized events LIMIT param: {limit_part}"
        ))
    })?;
    let limit = p_i64(params, limit_idx).max(0) as usize;

    let mut saw_scope = false;
    let mut since: Option<i64> = None;
    let mut through: Option<i64> = None;
    let mut extra_preds: Vec<EventPred> = Vec::new();
    for term in split_top_level_kw(where_part, " AND ") {
        if term == "scope = $1" {
            saw_scope = true;
        } else if let Some(rest) = term.strip_prefix("seq > ") {
            let idx = parse_dollar_param(rest).ok_or_else(|| {
                PgError::Query(format!("fake driver bad events seq > param: {term}"))
            })?;
            since = Some(p_i64(params, idx));
        } else if let Some(rest) = term.strip_prefix("seq <= ") {
            let idx = parse_dollar_param(rest).ok_or_else(|| {
                PgError::Query(format!("fake driver bad events seq <= param: {term}"))
            })?;
            through = Some(p_i64(params, idx));
        } else {
            extra_preds.push(parse_event_pred(term, params)?);
        }
    }
    if !saw_scope {
        return Err(PgError::Query(format!(
            "fake driver events query missing scope = $1: {sql}"
        )));
    }
    let since = since.ok_or_else(|| {
        PgError::Query(format!("fake driver events query missing seq > $N: {sql}"))
    })?;

    let mut matched: Vec<&EventRec> = sd
        .events
        .iter()
        .filter(|((s, seq), ev)| {
            s == &scope
                && *seq > since
                && through.is_none_or(|hi| *seq <= hi)
                && extra_preds.iter().all(|p| p.eval(ev))
        })
        .map(|(_, ev)| ev)
        .collect();
    if descending {
        matched.reverse();
    }
    Ok(matched
        .into_iter()
        .take(limit)
        .map(|ev| {
            let mut payload = ev.payload.clone();
            if omit_payload_body {
                if let Some(obj) = payload.as_object_mut() {
                    obj.remove("body");
                }
            }
            PgRow::new(vec![
                PgValue::int64(ev.seq),
                PgValue::text(ev.kind.clone()),
                PgValue::text(ev.actor.clone()),
                PgValue::text(ev.target.clone()),
                PgValue::jsonb(payload),
                PgValue::int64(ev.created_at),
                PgValue::opt_text(ev.client_op_id.clone()),
            ])
        })
        .collect())
}

fn eval_proj_expr(row: &BTreeMap<String, PgValue>, expr: &str) -> PgValue {
    let e = expr.trim();
    let e = e.split_once(" AS ").map_or(e, |(lhs, _)| lhs.trim());
    let e = e.strip_suffix(" COLLATE \"C\"").unwrap_or(e).trim();
    if let Some(inner) = e.strip_prefix('(').and_then(|s| s.strip_suffix(')')) {
        if let Some(col) = inner.strip_suffix(" <> 0") {
            return match row.get(&unquote(col)) {
                Some(PgValue::Int64(v)) => PgValue::Bool(v.map(|i| i != 0)),
                Some(PgValue::Bool(v)) => PgValue::Bool(*v),
                _ => PgValue::Bool(None),
            };
        }
        if let Some(col) = inner.strip_suffix("::JSONB") {
            return match row.get(&unquote(col)) {
                Some(PgValue::Text(Some(s))) => PgValue::Jsonb(serde_json::from_str(s).ok()),
                Some(PgValue::Jsonb(v)) => PgValue::Jsonb(v.clone()),
                _ => PgValue::Jsonb(None),
            };
        }
    }
    if let Some((lit, pg_ty)) = e.split_once("::") {
        return default_value_for_literal(pg_ty.trim(), lit.trim());
    }
    match e {
        "''" => return PgValue::text(""),
        "0" => return PgValue::int64(0),
        "0.0" => return PgValue::float64(0.0),
        "FALSE" => return PgValue::bool(false),
        _ => {}
    }
    row.get(&unquote(e)).cloned().unwrap_or(PgValue::Text(None))
}

fn query_dynamic(
    sd: &SchemaData,
    table: &str,
    sql: &str,
    params: &[PgValue],
) -> Result<Vec<PgRow>, PgError> {
    let dt = sd
        .dynamic
        .get(table)
        .ok_or_else(|| PgError::UndefinedTable(format!("relation \"{table}\" does not exist")))?;
    let scope = p_text(params, 1);
    let sel_part = sql
        .strip_prefix("SELECT ")
        .and_then(|s| s.split_once(" FROM "))
        .map(|(c, _)| c.trim())
        .unwrap_or("");
    let stripped_for_update = sql.trim_end_matches(" FOR UPDATE");

    if sel_part == "COUNT(*)" {
        let cnt = dt.rows.keys().filter(|(s, _)| s == &scope).count() as i64;
        return Ok(vec![PgRow::new(vec![PgValue::int64(cnt)])]);
    }
    if sel_part == "COUNT(*), COALESCE(SUM(\"version\"), 0)::TEXT, MAX(\"updated_at\")" {
        let mut cnt = 0i64;
        let mut vsum = 0u64;
        let mut max_ts: Option<i64> = None;
        for ((s, _), row) in &dt.rows {
            if s != &scope {
                continue;
            }
            cnt += 1;
            if let Some(PgValue::Int64(Some(v))) = row.get("version") {
                vsum = vsum.saturating_add((*v).max(0) as u64);
            }
            if let Some(PgValue::Int64(Some(ts))) = row.get("updated_at") {
                max_ts = Some(max_ts.map_or(*ts, |m| m.max(*ts)));
            }
        }
        return Ok(vec![PgRow::new(vec![
            PgValue::int64(cnt),
            PgValue::text(vsum.to_string()),
            PgValue::opt_int64(max_ts),
        ])]);
    }
    if sel_part == "1" {
        let pk = pg_key_str(&params[1]);
        return Ok(dt
            .rows
            .contains_key(&(scope, pk))
            .then(|| PgRow::new(vec![PgValue::int64(1)]))
            .into_iter()
            .collect());
    }
    if sel_part == "\"version\"" {
        let pk = pg_key_str(&params[1]);
        return Ok(dt
            .rows
            .get(&(scope, pk))
            .and_then(|r| r.get("version").cloned())
            .map(|v| PgRow::new(vec![v]))
            .into_iter()
            .collect());
    }

    let proj_exprs: Vec<&str> = split_top_level_commas(sel_part);
    let after_where = stripped_for_update
        .split_once(" WHERE \"scope\" = $1")
        .map(|(_, r)| r)
        .unwrap_or("");

    // Single-row lookup (`WHERE "scope" = $1 AND "<pk>" = $2`, no `ORDER BY`).
    if !after_where.contains(" ORDER BY ") {
        let pk = pg_key_str(&params[1]);
        return Ok(dt
            .rows
            .get(&(scope, pk))
            .map(|row| PgRow::new(proj_exprs.iter().map(|e| eval_proj_expr(row, e)).collect()))
            .into_iter()
            .collect());
    }

    let (filter_part, order_and_limit) = after_where.split_once(" ORDER BY ").unwrap();
    let (order_part, limit_part) = order_and_limit.split_once(" LIMIT $").unwrap();
    let limit_idx: usize = limit_part.trim().parse().unwrap();
    let limit = p_i64(params, limit_idx).max(0) as usize;

    let filter_clauses: Vec<&str> = filter_part
        .split(" AND ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let mut rows: Vec<&BTreeMap<String, PgValue>> = dt
        .rows
        .iter()
        .filter(|((s, _), row)| {
            s == &scope
                && filter_clauses
                    .iter()
                    .all(|cl| eval_filter_clause(row, cl, params))
        })
        .map(|(_, row)| row)
        .collect();

    // Parse `(expr, desc, nulls_first)` matching PostgreSQL defaults:
    // `ASC` -> `NULLS LAST`, `DESC` -> `NULLS FIRST`.
    let order_clauses: Vec<(&str, bool, bool)> = split_top_level_commas(order_part)
        .into_iter()
        .map(|c| {
            let ct = c.trim();
            if let Some(expr) = ct.strip_suffix(" DESC NULLS LAST") {
                (expr.trim(), true, false)
            } else if let Some(expr) = ct.strip_suffix(" DESC NULLS FIRST") {
                (expr.trim(), true, true)
            } else if let Some(expr) = ct.strip_suffix(" ASC NULLS FIRST") {
                (expr.trim(), false, true)
            } else if let Some(expr) = ct.strip_suffix(" ASC NULLS LAST") {
                (expr.trim(), false, false)
            } else if let Some(expr) = ct.strip_suffix(" DESC") {
                (expr.trim(), true, true)
            } else if let Some(expr) = ct.strip_suffix(" ASC") {
                (expr.trim(), false, false)
            } else {
                (ct, false, false)
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        for (expr, desc, nulls_first) in &order_clauses {
            let va = eval_proj_expr(a, expr);
            let vb = eval_proj_expr(b, expr);
            let ord = match (pg_is_null(&va), pg_is_null(&vb)) {
                (true, true) => Ordering::Equal,
                (true, false) => {
                    if *nulls_first {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    }
                }
                (false, true) => {
                    if *nulls_first {
                        Ordering::Greater
                    } else {
                        Ordering::Less
                    }
                }
                (false, false) => {
                    let c = pg_cmp(&va, &vb).unwrap_or(Ordering::Equal);
                    if *desc {
                        c.reverse()
                    } else {
                        c
                    }
                }
            };
            if ord != Ordering::Equal {
                return ord;
            }
        }
        Ordering::Equal
    });
    rows.truncate(limit);
    Ok(rows
        .into_iter()
        .map(|row| PgRow::new(proj_exprs.iter().map(|e| eval_proj_expr(row, e)).collect()))
        .collect())
}

fn eval_filter_clause(row: &BTreeMap<String, PgValue>, clause: &str, params: &[PgValue]) -> bool {
    if let Some(expr) = clause.strip_suffix(" IS NOT NULL") {
        return !pg_is_null(&eval_proj_expr(row, expr));
    }
    if let Some(expr) = clause.strip_suffix(" IS NULL") {
        return pg_is_null(&eval_proj_expr(row, expr));
    }
    if let Some((expr, rest)) = clause.split_once(" IN (") {
        let lhs = eval_proj_expr(row, expr);
        if pg_is_null(&lhs) {
            return false;
        }
        let inner = rest.trim_end_matches(')');
        return inner.split(',').any(|tok| {
            let idx: usize = tok.trim().trim_start_matches('$').parse().unwrap();
            pg_eq(&lhs, &params[idx - 1]) == Some(true)
        });
    }
    for op in ["<>", ">=", "<=", "=", ">", "<"] {
        let pat = format!(" {op} $");
        if let Some((expr, idx_s)) = clause.split_once(&pat) {
            let idx: usize = idx_s.trim().parse().unwrap();
            let lhs = eval_proj_expr(row, expr);
            let rhs = &params[idx - 1];
            return match op {
                "=" => pg_eq(&lhs, rhs) == Some(true),
                "<>" => pg_eq(&lhs, rhs) == Some(false),
                ">" => pg_cmp(&lhs, rhs) == Some(Ordering::Greater),
                ">=" => matches!(pg_cmp(&lhs, rhs), Some(Ordering::Greater | Ordering::Equal)),
                "<" => pg_cmp(&lhs, rhs) == Some(Ordering::Less),
                "<=" => matches!(pg_cmp(&lhs, rhs), Some(Ordering::Less | Ordering::Equal)),
                _ => false,
            };
        }
    }
    panic!("unhandled fake filter clause: {clause}");
}

fn exec_update_returning(
    sd: &mut SchemaData,
    table: &str,
    sql: &str,
    params: &[PgValue],
) -> Result<Vec<PgRow>, PgError> {
    match table {
        "store_meta" => {
            let scope = p_text(params, 1);
            let delta = p_i64(params, 2);
            let Some(val) = sd.meta.get_mut(&(scope, "head_seq".into())) else {
                return Ok(Vec::new());
            };
            let next = val.parse::<i64>().unwrap_or(0) + delta;
            *val = next.to_string();
            Ok(vec![PgRow::new(vec![PgValue::text(val.clone())])])
        }
        "nodes" => {
            let scope = p_text(params, 1);
            let id = p_text(params, 2);
            let Some(node) = sd.nodes.get_mut(&(scope, id)) else {
                return Ok(Vec::new());
            };
            if sql.starts_with("UPDATE ") && sql.contains("SET deleted = TRUE") {
                if node.deleted {
                    return Ok(Vec::new());
                }
                let updated_at = p_i64(params, 3);
                if sql.contains("AND version = $4") && node.version != p_i64(params, 4) {
                    return Ok(Vec::new());
                }
                node.deleted = true;
                node.version += 1;
                node.updated_at = updated_at;
                return Ok(vec![PgRow::new(vec![
                    PgValue::int64(node.version),
                    PgValue::text_array(node.tags.clone()),
                    PgValue::text(node.owner.clone()),
                    PgValue::jsonb(node.body.clone()),
                ])]);
            }
            if sql.contains("SET tags = $3, version = version + 1, updated_at = $4") {
                if node.deleted {
                    return Ok(Vec::new());
                }
                if sql.contains("AND version = $5") && node.version != p_i64(params, 5) {
                    return Ok(Vec::new());
                }
                node.tags = p_text_arr(params, 3);
                node.version += 1;
                node.updated_at = p_i64(params, 4);
                return Ok(vec![PgRow::new(vec![PgValue::int64(node.version)])]);
            }
            if sql.contains("AND deleted AND version = $7") {
                if !node.deleted || node.version != p_i64(params, 7) {
                    return Ok(Vec::new());
                }
            } else if sql.contains("AND NOT deleted AND version = $7")
                && (node.deleted || node.version != p_i64(params, 7))
            {
                return Ok(Vec::new());
            }
            node.tags = p_text_arr(params, 3);
            node.owner = p_text(params, 4);
            node.body = p_json(params, 5);
            node.version += 1;
            node.updated_at = p_i64(params, 6);
            node.deleted = false;
            Ok(vec![PgRow::new(vec![PgValue::int64(node.version)])])
        }
        "store_tables" => {
            let scope = p_text(params, 1);
            let name = p_text(params, 2);
            let Some(rec) = sd.store_tables.get_mut(&(scope, name)) else {
                return Ok(Vec::new());
            };
            rec.spec_json = p_json(params, 3);
            rec.version += 1;
            rec.updated_at = p_i64(params, 4);
            Ok(vec![PgRow::new(vec![PgValue::int64(rec.version)])])
        }
        dyn_tbl => {
            let dt = sd
                .dynamic
                .get_mut(dyn_tbl)
                .ok_or_else(|| PgError::Query(format!("missing table {dyn_tbl}")))?;
            let scope = p_text(params, 1);
            let pk = pg_key_str(&params[1]);
            let (before_ret, ret_part) = sql.split_once(" RETURNING ").unwrap();
            let (set_part, where_part) = before_ret
                .split_once(" SET ")
                .and_then(|(_, r)| r.split_once(" WHERE "))
                .unwrap();
            if let Some(v_idx) = parse_param_after(where_part, "AND \"version\" = $") {
                let want = p_i64(params, v_idx);
                let Some(existing) = dt.rows.get(&(scope.clone(), pk.clone())) else {
                    return Ok(Vec::new());
                };
                if existing.get("version") != Some(&PgValue::int64(want)) {
                    return Ok(Vec::new());
                }
            } else if !dt.rows.contains_key(&(scope.clone(), pk.clone())) {
                return Ok(Vec::new());
            }
            let mut candidate = dt.rows.get(&(scope.clone(), pk.clone())).unwrap().clone();
            for assign in split_top_level_commas(set_part) {
                let (col_raw, rhs_raw) = assign.split_once(" = ").unwrap();
                let col = unquote(col_raw);
                let rhs = rhs_raw.trim();
                if rhs == "\"version\" + 1" {
                    let cur = match candidate.get("version") {
                        Some(PgValue::Int64(Some(v))) => *v,
                        _ => 0,
                    };
                    candidate.insert(col, PgValue::int64(cur + 1));
                } else if let Some(idx_s) = rhs.strip_prefix('$') {
                    let idx: usize = idx_s.parse().unwrap();
                    candidate.insert(col, normalize_null(params[idx - 1].clone()));
                }
            }
            check_dynamic_unique(dt, &scope, &pk, &candidate)?;
            let ret_cols: Vec<PgValue> = split_top_level_commas(ret_part)
                .into_iter()
                .map(|e| eval_proj_expr(&candidate, e))
                .collect();
            dt.rows.insert((scope, pk), candidate);
            Ok(vec![PgRow::new(ret_cols)])
        }
    }
}

fn exec_insert_returning(
    sd: &mut SchemaData,
    table: &str,
    sql: &str,
    params: &[PgValue],
) -> Result<Vec<PgRow>, PgError> {
    match table {
        "nodes" => {
            let scope = p_text(params, 1);
            let id = p_text(params, 2);
            let key = (scope, id.clone());
            if sql.contains("DO NOTHING") {
                if sd.nodes.contains_key(&key) {
                    return Ok(Vec::new());
                }
                sd.nodes.insert(
                    key,
                    NodeRec {
                        id,
                        tags: p_text_arr(params, 3),
                        owner: p_text(params, 4),
                        body: p_json(params, 5),
                        version: 1,
                        updated_at: p_i64(params, 6),
                        deleted: false,
                    },
                );
                Ok(vec![PgRow::new(vec![PgValue::int64(1)])])
            } else {
                let ver = match sd.nodes.get_mut(&key) {
                    Some(n) => {
                        n.tags = p_text_arr(params, 3);
                        n.owner = p_text(params, 4);
                        n.body = p_json(params, 5);
                        n.version += 1;
                        n.updated_at = p_i64(params, 6);
                        n.deleted = false;
                        n.version
                    }
                    None => {
                        sd.nodes.insert(
                            key,
                            NodeRec {
                                id,
                                tags: p_text_arr(params, 3),
                                owner: p_text(params, 4),
                                body: p_json(params, 5),
                                version: 1,
                                updated_at: p_i64(params, 6),
                                deleted: false,
                            },
                        );
                        1
                    }
                };
                Ok(vec![PgRow::new(vec![PgValue::int64(ver)])])
            }
        }
        "edges" => {
            let key = (
                p_text(params, 1),
                p_text(params, 2),
                p_text(params, 3),
                p_text(params, 4),
            );
            if sd.edges.contains_key(&key) {
                return Ok(Vec::new());
            }
            let ts = p_i64(params, 5);
            sd.edges.insert(key, ts);
            Ok(vec![PgRow::new(vec![PgValue::int64(ts)])])
        }
        "node_tag_index" => {
            let key = (p_text(params, 1), p_text(params, 2), p_text(params, 3));
            if sd.tag_index.contains_key(&key) {
                return Ok(Vec::new());
            }
            sd.tag_index.insert(
                key,
                TagIdxRec {
                    source: p_text(params, 4),
                    created_at: p_i64(params, 5),
                },
            );
            Ok(vec![PgRow::new(vec![PgValue::int64(1)])])
        }
        "blobs" => {
            let key = (p_text(params, 1), p_text(params, 2));
            if sql.contains("DO NOTHING") && sd.blobs.contains_key(&key) {
                return Ok(Vec::new());
            }
            let now = p_i64(params, 6);
            let created = sd.blobs.get(&key).map_or(now, |b| b.created_at);
            sd.blobs.insert(
                key,
                BlobRec {
                    sha256: p_text(params, 3),
                    data: p_bytes(params, 4),
                    size_bytes: p_i64(params, 5),
                    created_at: created,
                    updated_at: now,
                },
            );
            Ok(vec![PgRow::new(vec![PgValue::int64(1)])])
        }
        "store_tables" => {
            let key = (p_text(params, 1), p_text(params, 2));
            if sd.store_tables.contains_key(&key) {
                return Ok(Vec::new());
            }
            let spec_json = p_json(params, 3);
            sync_dynamic_indexes_from_spec(sd, &spec_json);
            sd.store_tables.insert(
                key,
                TableCatRec {
                    spec_json,
                    version: 1,
                    updated_at: p_i64(params, 4),
                },
            );
            Ok(vec![PgRow::new(vec![PgValue::int64(1)])])
        }
        "op_dedupe" => {
            let key = (p_text(params, 1), p_text(params, 2), p_text(params, 3));
            if sd.op_dedupe.contains_key(&key) {
                return Ok(Vec::new());
            }
            let ts = p_i64(params, 6);
            sd.op_dedupe.insert(
                key,
                DedupeRec {
                    request_hash: p_text(params, 4),
                    status: "pending".into(),
                    seq: None,
                    outcome_json: None,
                    error: None,
                    boot_id: p_text(params, 5),
                    created_at: ts,
                    updated_at: ts,
                    lease_expires_at_ms: (params.len() >= 7)
                        .then(|| p_opt_i64(params, 7))
                        .flatten(),
                },
            );
            Ok(vec![PgRow::new(vec![PgValue::int64(1)])])
        }
        "store_meta" => {
            let scope = p_text(params, 1);
            let next_val = if sql.contains("'schema_version'") {
                let entry = sd
                    .meta
                    .entry((scope, "schema_version".into()))
                    .or_insert_with(|| "1".into());
                let cur: i64 = entry.parse().unwrap_or(1);
                let bumped = (cur + 1).to_string();
                *entry = bumped.clone();
                bumped
            } else {
                let key = p_text(params, 2);
                let target = p_text(params, 3);
                let entry = sd.meta.entry((scope, key)).or_insert_with(|| "0".into());
                let cur: u64 = entry.parse().unwrap_or(0);
                let tgt: u64 = target.parse().unwrap_or(0);
                let next = cur.max(tgt).to_string();
                *entry = next.clone();
                next
            };
            Ok(vec![PgRow::new(vec![PgValue::text(next_val)])])
        }
        dyn_tbl => {
            let (inserted, ver) = insert_dynamic_row(sd, dyn_tbl, sql, params)?;
            if !inserted {
                return Ok(Vec::new());
            }
            Ok(vec![PgRow::new(vec![PgValue::int64(ver)])])
        }
    }
}

fn sync_dynamic_indexes_from_spec(sd: &mut SchemaData, spec_json: &Value) {
    if let Ok(spec) = serde_json::from_value::<TableSpec>(spec_json.clone()) {
        if let Some(dt) = sd.dynamic.get_mut(&spec.name) {
            for IndexSpec {
                name,
                columns,
                unique,
            } in spec.indexes
            {
                if unique && !dt.unique_indexes.iter().any(|(n, _)| n == &name) {
                    let phys = columns
                        .into_iter()
                        .map(|c| impromptu_postgres_store::pg_physical_col_name(&c).to_string())
                        .collect();
                    dt.unique_indexes.push((name, phys));
                }
            }
        }
    }
}

fn insert_dynamic_row(
    sd: &mut SchemaData,
    table: &str,
    sql: &str,
    params: &[PgValue],
) -> Result<(bool, i64), PgError> {
    let (count, ver) = insert_dynamic_rows(sd, table, sql, params)?;
    Ok((count > 0, ver))
}

fn insert_dynamic_rows(
    sd: &mut SchemaData,
    table: &str,
    sql: &str,
    params: &[PgValue],
) -> Result<(u64, i64), PgError> {
    let dt = sd
        .dynamic
        .get_mut(table)
        .ok_or_else(|| PgError::Query(format!("missing dynamic table {table}")))?;
    let (before_vals, after_vals) = sql.split_once(") VALUES ").unwrap();
    let cols_part = before_vals.rsplit_once('(').unwrap().1;
    let tuples_part = after_vals
        .split_once(" ON CONFLICT")
        .map_or(after_vals, |(l, _)| l);
    let tuples_part = tuples_part
        .split_once(" RETURNING")
        .map_or(tuples_part, |(l, _)| l);
    let cols: Vec<String> = cols_part.split(',').map(unquote).collect();
    let mut affected = 0u64;
    let mut last_ver = 0i64;
    for tuple in split_top_level_commas(tuples_part) {
        let vals_part = tuple
            .trim()
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix(')'))
            .ok_or_else(|| PgError::Query(format!("bad VALUES tuple: {tuple}")))?;
        let vals: Vec<PgValue> = vals_part
            .split(',')
            .map(|tok| {
                let t = tok.trim();
                if let Some(idx_s) = t.strip_prefix('$') {
                    let idx: usize = idx_s.parse().unwrap();
                    normalize_null(params[idx - 1].clone())
                } else if let Ok(n) = t.parse::<i64>() {
                    PgValue::int64(n)
                } else {
                    PgValue::Text(None)
                }
            })
            .collect();

        let mut row: BTreeMap<String, PgValue> = BTreeMap::new();
        for (cname, pg_ty, _, def) in &dt.columns {
            row.insert(
                cname.clone(),
                def.clone().unwrap_or_else(|| null_for_pg_type(pg_ty)),
            );
        }
        for (c, v) in cols.iter().cloned().zip(vals) {
            row.insert(c, v);
        }
        let scope = match row.get("scope") {
            Some(PgValue::Text(Some(s))) => s.clone(),
            _ => panic!("dynamic row missing scope"),
        };
        let pk_val = row.get(&dt.pk).cloned().unwrap_or(PgValue::Text(None));
        let pk = pg_key_str(&pk_val);
        let key = (scope.clone(), pk.clone());

        if let Some(existing) = dt.rows.get(&key) {
            if sql.contains("DO NOTHING") {
                continue;
            }
            if sql.contains("DO UPDATE SET") {
                let next_ver = if sql.contains("\"version\" + 1") {
                    let v = match existing.get("version") {
                        Some(PgValue::Int64(Some(v))) => v + 1,
                        _ => 1,
                    };
                    row.insert("version".into(), PgValue::int64(v));
                    v
                } else {
                    match row.get("version") {
                        Some(PgValue::Int64(Some(v))) => *v,
                        _ => 1,
                    }
                };
                check_dynamic_unique(dt, &scope, &pk, &row)?;
                dt.rows.insert(key, row);
                affected += 1;
                last_ver = next_ver;
                continue;
            }
            return Err(PgError::UniqueViolation(format!(
                "duplicate primary key on \"{table}\""
            )));
        }
        check_dynamic_unique(dt, &scope, &pk, &row)?;
        let ver = match row.get("version") {
            Some(PgValue::Int64(Some(v))) => *v,
            _ => 1,
        };
        dt.rows.insert(key, row);
        affected += 1;
        last_ver = ver;
    }
    Ok((affected, last_ver))
}

// --- Non-RETURNING DML execution ---

fn exec_dml(db: &mut DbState, raw_sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
    check_no_nul_params(params)?;
    let sql = raw_sql.trim();
    if sql.starts_with("INSERT INTO ") {
        let (schema, table, _) = parse_qualified_after(sql, "INSERT INTO ").unwrap();
        let sd = db.schemas.entry(schema).or_default();
        return match table.as_str() {
            "store_migrations" => {
                let ver = p_i64(params, 1);
                if let std::collections::btree_map::Entry::Vacant(e) = sd.migrations.entry(ver) {
                    e.insert((p_text(params, 2), p_i64(params, 3)));
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
            "store_meta" => {
                let scope = p_text(params, 1);
                if sql.contains("VALUES ($1, $2, '1')") && sql.contains(".value::BIGINT + 1") {
                    let key = p_text(params, 2);
                    let entry = sd.meta.entry((scope, key)).or_insert_with(|| "0".into());
                    let cur: i64 = entry.trim().parse().map_err(|e| {
                        PgError::Query(format!("invalid input syntax for type bigint: {e}"))
                    })?;
                    *entry = (cur + 1).to_string();
                    return Ok(1);
                }
                let (key, val) = if sql.contains("'schema_version', '2'") {
                    ("schema_version".to_string(), "2".to_string())
                } else {
                    (p_text(params, 2), p_text(params, 3))
                };
                if sql.contains("DO NOTHING") && sd.meta.contains_key(&(scope.clone(), key.clone()))
                {
                    return Ok(0);
                }
                sd.meta.insert((scope, key), val);
                Ok(1)
            }
            "nodes" => {
                let mut count = 0u64;
                for chunk in params.as_chunks::<8>().0 {
                    let scope = p_text(chunk, 1);
                    let id = p_text(chunk, 2);
                    let key = (scope, id.clone());
                    if sql.contains("DO NOTHING") && sd.nodes.contains_key(&key) {
                        continue;
                    }
                    sd.nodes.insert(
                        key,
                        NodeRec {
                            id,
                            tags: p_text_arr(chunk, 3),
                            owner: p_text(chunk, 4),
                            body: p_json(chunk, 5),
                            version: p_i64(chunk, 6),
                            updated_at: p_i64(chunk, 7),
                            deleted: p_bool(chunk, 8),
                        },
                    );
                    count += 1;
                }
                Ok(count)
            }
            "events" => {
                let upsert = sql.contains("DO UPDATE SET");
                let do_nothing = sql.contains("DO NOTHING");
                let mut count = 0u64;
                for chunk in params.as_chunks::<8>().0 {
                    let scope = p_text(chunk, 1);
                    let seq = p_i64(chunk, 2);
                    if sd.events.contains_key(&(scope.clone(), seq)) {
                        if do_nothing {
                            continue;
                        }
                        if !upsert {
                            return Err(PgError::UniqueViolation(
                                "duplicate events(scope, seq)".into(),
                            ));
                        }
                    }
                    sd.events.insert(
                        (scope, seq),
                        EventRec {
                            seq,
                            kind: p_text(chunk, 3),
                            actor: p_text(chunk, 4),
                            target: p_text(chunk, 5),
                            payload: p_json(chunk, 6),
                            created_at: p_i64(chunk, 7),
                            client_op_id: p_opt_text(chunk, 8),
                        },
                    );
                    count += 1;
                }
                Ok(count)
            }
            "node_tag_index" => {
                let upsert = sql.contains("DO UPDATE SET");
                let mut count = 0u64;
                for chunk in params.as_chunks::<5>().0 {
                    let key = (p_text(chunk, 1), p_text(chunk, 2), p_text(chunk, 3));
                    if !upsert && sd.tag_index.contains_key(&key) {
                        continue;
                    }
                    sd.tag_index.insert(
                        key,
                        TagIdxRec {
                            source: p_text(chunk, 4),
                            created_at: p_i64(chunk, 5),
                        },
                    );
                    count += 1;
                }
                Ok(count)
            }
            "edges" => {
                let do_nothing = sql.contains("DO NOTHING");
                let mut count = 0u64;
                for chunk in params.as_chunks::<5>().0 {
                    let key = (
                        p_text(chunk, 1),
                        p_text(chunk, 2),
                        p_text(chunk, 3),
                        p_text(chunk, 4),
                    );
                    if do_nothing && sd.edges.contains_key(&key) {
                        continue;
                    }
                    sd.edges.insert(key, p_i64(chunk, 5));
                    count += 1;
                }
                Ok(count)
            }
            "blobs" => {
                let rows = exec_insert_returning(sd, "blobs", sql, params)?;
                Ok(rows.len() as u64)
            }
            "op_dedupe" => {
                let key = (p_text(params, 1), p_text(params, 2), p_text(params, 3));
                if params.len() == 12 && sql.contains("DO UPDATE") {
                    sd.op_dedupe.insert(
                        key,
                        DedupeRec {
                            request_hash: p_text(params, 4),
                            status: p_text(params, 5),
                            seq: p_opt_i64(params, 6),
                            outcome_json: p_opt_json(params, 7),
                            error: p_opt_text(params, 8),
                            boot_id: p_text(params, 9),
                            created_at: p_i64(params, 10),
                            updated_at: p_i64(params, 11),
                            lease_expires_at_ms: p_opt_i64(params, 12),
                        },
                    );
                    return Ok(1);
                }
                if sd.op_dedupe.contains_key(&key) {
                    return if sql.contains("DO NOTHING") {
                        Ok(0)
                    } else {
                        Err(PgError::UniqueViolation("duplicate op_dedupe key".into()))
                    };
                }
                if sql.contains("'pending'") || params.len() == 6 {
                    let ts = p_i64(params, 6);
                    let lease_expires_at_ms =
                        (params.len() >= 7).then(|| p_opt_i64(params, 7)).flatten();
                    sd.op_dedupe.insert(
                        key,
                        DedupeRec {
                            request_hash: p_text(params, 4),
                            status: "pending".into(),
                            seq: None,
                            outcome_json: None,
                            error: None,
                            boot_id: p_text(params, 5),
                            created_at: ts,
                            updated_at: ts,
                            lease_expires_at_ms,
                        },
                    );
                    return Ok(1);
                }
                let ts = p_i64(params, 7);
                sd.op_dedupe.insert(
                    key,
                    DedupeRec {
                        request_hash: p_text(params, 4),
                        status: "committed".into(),
                        seq: Some(p_i64(params, 5)),
                        outcome_json: Some(p_json(params, 6)),
                        error: None,
                        boot_id: String::new(),
                        created_at: ts,
                        updated_at: ts,
                        lease_expires_at_ms: None,
                    },
                );
                Ok(1)
            }
            dyn_tbl => {
                let (count, _) = insert_dynamic_rows(sd, dyn_tbl, sql, params)?;
                Ok(count)
            }
        };
    }

    if sql.starts_with("UPDATE ") {
        let (schema, table, _) = parse_qualified_after(sql, "UPDATE ").unwrap();
        let sd = db.schemas.entry(schema).or_default();
        return match table.as_str() {
            "op_dedupe" => {
                let key = (p_text(params, 1), p_text(params, 2), p_text(params, 3));
                let Some(d) = sd.op_dedupe.get_mut(&key) else {
                    return Ok(0);
                };
                if sql.contains("SET status = $5") {
                    if d.status != "pending" || d.boot_id != p_text(params, 4) {
                        return Ok(0);
                    }
                    d.status = p_text(params, 5);
                    d.seq = p_opt_i64(params, 6);
                    d.outcome_json = p_opt_json(params, 7);
                    d.error = p_opt_text(params, 8);
                    d.updated_at = p_i64(params, 9);
                    Ok(1)
                } else if sql.contains("SET lease_expires_at_ms = $5") {
                    if d.status != "pending" || d.boot_id != p_text(params, 4) {
                        return Ok(0);
                    }
                    d.lease_expires_at_ms = p_opt_i64(params, 5);
                    d.updated_at = p_i64(params, 6);
                    Ok(1)
                } else if params.len() == 5 {
                    if d.status != "pending" || d.boot_id != p_text(params, 4) {
                        return Ok(0);
                    }
                    d.status = "unknown".into();
                    d.updated_at = p_i64(params, 5);
                    Ok(1)
                } else {
                    if d.status != "pending" {
                        return Ok(0);
                    }
                    d.status = "unknown".into();
                    d.updated_at = p_i64(params, 4);
                    Ok(1)
                }
            }
            "store_tables" => {
                let rows = exec_update_returning(sd, "store_tables", sql, params)?;
                Ok(rows.len() as u64)
            }
            other => Err(PgError::Query(format!(
                "unhandled fake UPDATE on {other}: {sql}"
            ))),
        };
    }

    if sql.starts_with("DELETE FROM ") {
        let (schema, table, _) = parse_qualified_after(sql, "DELETE FROM ").unwrap();
        let sd = db.schemas.entry(schema).or_default();
        return match table.as_str() {
            "store_meta" => {
                let key = (p_text(params, 1), p_text(params, 2));
                Ok(u64::from(sd.meta.remove(&key).is_some()))
            }
            "nodes" => {
                if params.len() == 1 {
                    let scope = p_text(params, 1);
                    let before = sd.nodes.len();
                    sd.nodes.retain(|(s, _), _| s != &scope);
                    return Ok((before - sd.nodes.len()) as u64);
                }
                let key = (p_text(params, 1), p_text(params, 2));
                Ok(u64::from(sd.nodes.remove(&key).is_some()))
            }
            "events" => {
                let scope = p_text(params, 1);
                let cutoff = p_i64(params, 2);
                let before = sd.events.len();
                sd.events
                    .retain(|(s, seq), _| !(s == &scope && *seq <= cutoff));
                Ok((before - sd.events.len()) as u64)
            }
            "blobs" => {
                if params.len() == 1 {
                    let scope = p_text(params, 1);
                    let before = sd.blobs.len();
                    sd.blobs.retain(|(s, _), _| s != &scope);
                    return Ok((before - sd.blobs.len()) as u64);
                }
                let key = (p_text(params, 1), p_text(params, 2));
                Ok(u64::from(sd.blobs.remove(&key).is_some()))
            }
            "edges" => {
                if params.len() == 1 {
                    let scope = p_text(params, 1);
                    let before = sd.edges.len();
                    sd.edges.retain(|(s, _, _, _), _| s != &scope);
                    return Ok((before - sd.edges.len()) as u64);
                }
                let key = (
                    p_text(params, 1),
                    p_text(params, 2),
                    p_text(params, 3),
                    p_text(params, 4),
                );
                Ok(u64::from(sd.edges.remove(&key).is_some()))
            }
            "node_tag_index" => {
                let scope = p_text(params, 1);
                if params.len() == 1 {
                    let before = sd.tag_index.len();
                    sd.tag_index.retain(|(s, _, _), _| s != &scope);
                    return Ok((before - sd.tag_index.len()) as u64);
                }
                let nid = p_text(params, 2);
                let before = sd.tag_index.len();
                if sql.contains("NOT (tag = ANY($3))") {
                    let keep: BTreeSet<String> = p_text_arr(params, 3).into_iter().collect();
                    sd.tag_index.retain(|(s, tag, n), _| {
                        !(s == &scope && n == &nid && !keep.contains(tag))
                    });
                } else if sql.contains("tag = ANY($3)") {
                    let drop_tags: BTreeSet<String> = p_text_arr(params, 3).into_iter().collect();
                    sd.tag_index.retain(|(s, tag, n), _| {
                        !(s == &scope && n == &nid && drop_tags.contains(tag))
                    });
                } else {
                    sd.tag_index
                        .retain(|(s, _, n), _| !(s == &scope && n == &nid));
                }
                Ok((before - sd.tag_index.len()) as u64)
            }
            "store_tables" => {
                let key = (p_text(params, 1), p_text(params, 2));
                Ok(u64::from(sd.store_tables.remove(&key).is_some()))
            }
            "op_dedupe" => {
                let scope = p_text(params, 1);
                let before = sd.op_dedupe.len();
                if params.len() == 1 {
                    sd.op_dedupe.retain(|(s, _, _), _| s != &scope);
                    return Ok((before - sd.op_dedupe.len()) as u64);
                }
                if sql.contains("created_at <= $2") || sql.contains("created_at < $2") {
                    let inclusive = sql.contains("created_at <= $2");
                    let cutoff = p_i64(params, 2);
                    let lim = p_i64(params, 3).max(0) as usize;
                    let mut expired: Vec<((String, String, String), i64)> = sd
                        .op_dedupe
                        .iter()
                        .filter(|((s, _, _), d)| {
                            s == &scope
                                && if inclusive {
                                    d.created_at <= cutoff
                                } else {
                                    d.created_at < cutoff
                                }
                        })
                        .map(|(k, d)| (k.clone(), d.created_at))
                        .collect();
                    expired.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
                    for (k, _) in expired.into_iter().take(lim) {
                        sd.op_dedupe.remove(&k);
                    }
                } else {
                    let excess = p_i64(params, 2).max(0) as usize;
                    let mut evictable: Vec<(u8, i64, (String, String, String))> = sd
                        .op_dedupe
                        .iter()
                        .filter(|((s, _, _), _)| s == &scope)
                        .map(|(k, d)| (u8::from(d.status == "pending"), d.created_at, k.clone()))
                        .collect();
                    evictable.sort();
                    for (_, _, k) in evictable.into_iter().take(excess) {
                        sd.op_dedupe.remove(&k);
                    }
                }
                Ok((before - sd.op_dedupe.len()) as u64)
            }
            dyn_tbl => {
                let Some(dt) = sd.dynamic.get_mut(dyn_tbl) else {
                    return Ok(0);
                };
                let scope = p_text(params, 1);
                if params.len() == 1 {
                    let before = dt.rows.len();
                    dt.rows.retain(|(s, _), _| s != &scope);
                    return Ok((before - dt.rows.len()) as u64);
                }
                let pk = pg_key_str(&params[1]);
                let key = (scope, pk);
                if params.len() == 3 {
                    let want = p_i64(params, 3);
                    if dt
                        .rows
                        .get(&key)
                        .is_none_or(|r| r.get("version") != Some(&PgValue::int64(want)))
                    {
                        return Ok(0);
                    }
                }
                Ok(u64::from(dt.rows.remove(&key).is_some()))
            }
        };
    }

    Err(PgError::Query(format!("fake driver unhandled DML: {sql}")))
}
