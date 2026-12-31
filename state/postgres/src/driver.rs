//! Async PostgreSQL execution & `LISTEN/NOTIFY` driver boundary for [`crate::PostgresBackend`].
//!
//! Keeps [`crate::PostgresBackend`], DDL migrations, transactional CAS, ORM queries, and the
//! `LISTEN/NOTIFY` reconnect supervisor completely decoupled from transport internals while mapping
//! 1:1 onto `tokio-postgres` + `tokio-postgres-rustls` when `feature = "postgres-client"` is active.

use async_trait::async_trait;
use impromptu_core::state::CommitError;
use serde_json::Value;
use std::fmt;

/// Typed SQL bind parameter with preserved PostgreSQL type affinity (including typed `NULL`s so
/// `tokio-postgres` prepared statements bind cleanly without untyped-`NULL` ambiguity).
#[derive(Debug, Clone, PartialEq)]
pub enum PgValue {
    Bool(Option<bool>),
    Int64(Option<i64>),
    Float64(Option<f64>),
    Text(Option<String>),
    Bytes(Option<Vec<u8>>),
    Jsonb(Option<Value>),
    TextArray(Vec<String>),
}

impl PgValue {
    pub const fn bool(v: bool) -> Self {
        Self::Bool(Some(v))
    }
    pub const fn int64(v: i64) -> Self {
        Self::Int64(Some(v))
    }
    pub const fn opt_int64(v: Option<i64>) -> Self {
        Self::Int64(v)
    }
    pub const fn float64(v: f64) -> Self {
        Self::Float64(Some(v))
    }
    pub fn text(v: impl Into<String>) -> Self {
        Self::Text(Some(v.into()))
    }
    pub fn opt_text(v: Option<String>) -> Self {
        Self::Text(v)
    }
    pub fn bytes(v: Vec<u8>) -> Self {
        Self::Bytes(Some(v))
    }
    pub fn jsonb(v: Value) -> Self {
        Self::Jsonb(Some(v))
    }
    pub fn opt_jsonb(v: Option<Value>) -> Self {
        Self::Jsonb(v)
    }
    pub fn text_array(v: Vec<String>) -> Self {
        Self::TextArray(v)
    }
    pub const fn is_null(&self) -> bool {
        matches!(
            self,
            Self::Bool(None)
                | Self::Int64(None)
                | Self::Float64(None)
                | Self::Text(None)
                | Self::Bytes(None)
                | Self::Jsonb(None)
        )
    }
}

/// Decoded single row returned by a PostgreSQL query.
#[derive(Debug, Clone, PartialEq)]
pub struct PgRow {
    values: Vec<PgValue>,
}

impl PgRow {
    pub fn new(values: Vec<PgValue>) -> Self {
        Self { values }
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub(crate) fn into_values(self) -> Vec<PgValue> {
        self.values
    }

    pub fn get(&self, idx: usize) -> Result<&PgValue, String> {
        self.values.get(idx).ok_or_else(|| {
            format!(
                "postgres row column index {idx} out of bounds ({})",
                self.values.len()
            )
        })
    }

    pub fn is_null(&self, idx: usize) -> Result<bool, String> {
        Ok(self.get(idx)?.is_null())
    }

    pub fn get_bool(&self, idx: usize) -> Result<bool, String> {
        match self.get(idx)? {
            PgValue::Bool(Some(b)) => Ok(*b),
            other => Err(format!(
                "column {idx}: expected non-null BOOLEAN, got {other:?}"
            )),
        }
    }

    pub fn get_i64(&self, idx: usize) -> Result<i64, String> {
        match self.get(idx)? {
            PgValue::Int64(Some(v)) => Ok(*v),
            other => Err(format!(
                "column {idx}: expected non-null BIGINT, got {other:?}"
            )),
        }
    }

    pub fn get_opt_i64(&self, idx: usize) -> Result<Option<i64>, String> {
        match self.get(idx)? {
            PgValue::Int64(v) => Ok(*v),
            v if v.is_null() => Ok(None),
            other => Err(format!(
                "column {idx}: expected nullable BIGINT, got {other:?}"
            )),
        }
    }

    pub fn get_u64(&self, idx: usize) -> Result<u64, String> {
        let v = self.get_i64(idx)?;
        u64::try_from(v)
            .map_err(|_| format!("column {idx}: negative BIGINT {v} cannot convert to u64"))
    }

    pub fn get_opt_u64(&self, idx: usize) -> Result<Option<u64>, String> {
        self.get_opt_i64(idx)?
            .map(|v| {
                u64::try_from(v)
                    .map_err(|_| format!("column {idx}: negative BIGINT {v} cannot convert to u64"))
            })
            .transpose()
    }

    pub fn get_f64(&self, idx: usize) -> Result<f64, String> {
        match self.get(idx)? {
            PgValue::Float64(Some(v)) => Ok(*v),
            other => Err(format!(
                "column {idx}: expected non-null DOUBLE PRECISION, got {other:?}"
            )),
        }
    }

    pub fn get_text(&self, idx: usize) -> Result<String, String> {
        match self.get(idx)? {
            PgValue::Text(Some(s)) => Ok(s.clone()),
            other => Err(format!(
                "column {idx}: expected non-null TEXT, got {other:?}"
            )),
        }
    }

    pub fn get_opt_text(&self, idx: usize) -> Result<Option<String>, String> {
        match self.get(idx)? {
            PgValue::Text(s) => Ok(s.clone()),
            v if v.is_null() => Ok(None),
            other => Err(format!(
                "column {idx}: expected nullable TEXT, got {other:?}"
            )),
        }
    }

    pub fn get_bytes(&self, idx: usize) -> Result<Vec<u8>, String> {
        match self.get(idx)? {
            PgValue::Bytes(Some(b)) => Ok(b.clone()),
            other => Err(format!(
                "column {idx}: expected non-null BYTEA, got {other:?}"
            )),
        }
    }

    pub fn get_jsonb(&self, idx: usize) -> Result<Value, String> {
        match self.get(idx)? {
            PgValue::Jsonb(Some(v)) => Ok(v.clone()),
            PgValue::Text(Some(s)) => serde_json::from_str(s)
                .map_err(|e| format!("column {idx}: invalid JSON payload: {e}")),
            other => Err(format!(
                "column {idx}: expected non-null JSONB, got {other:?}"
            )),
        }
    }

    pub fn get_opt_jsonb(&self, idx: usize) -> Result<Option<Value>, String> {
        match self.get(idx)? {
            PgValue::Jsonb(v) => Ok(v.clone()),
            PgValue::Text(Some(s)) => serde_json::from_str(s)
                .map(Some)
                .map_err(|e| format!("column {idx}: invalid JSON payload: {e}")),
            v if v.is_null() => Ok(None),
            other => Err(format!(
                "column {idx}: expected nullable JSONB, got {other:?}"
            )),
        }
    }

    pub fn get_text_array(&self, idx: usize) -> Result<Vec<String>, String> {
        match self.get(idx)? {
            PgValue::TextArray(v) => Ok(v.clone()),
            other => Err(format!("column {idx}: expected TEXT[], got {other:?}")),
        }
    }
}

/// Structured PostgreSQL driver error mapped from SQLSTATE codes and transport state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PgError {
    /// SQLSTATE `23505` (`unique_violation`).
    UniqueViolation(String),
    /// SQLSTATE `40001` (`serialization_failure`) or `40P01` (`deadlock_detected`).
    SerializationFailure(String),
    /// SQLSTATE `42P01` (`undefined_table`).
    UndefinedTable(String),
    /// Transport/socket close, scale-to-zero suspend, or SQLSTATE `08*` / `57P01..03`.
    ConnectionClosed(String),
    /// General query, schema, or driver error.
    Query(String),
}

impl PgError {
    pub const fn is_retryable_tx(&self) -> bool {
        matches!(self, Self::SerializationFailure(_))
    }

    pub const fn is_connection_closed(&self) -> bool {
        matches!(self, Self::ConnectionClosed(_))
    }
}

impl fmt::Display for PgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UniqueViolation(m) => write!(f, "UNIQUE constraint failed: {m}"),
            Self::SerializationFailure(m) => write!(f, "postgres serialization failure: {m}"),
            Self::UndefinedTable(m) => write!(f, "postgres undefined table: {m}"),
            Self::ConnectionClosed(m) => write!(f, "postgres connection closed: {m}"),
            Self::Query(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for PgError {}

impl From<PgError> for String {
    fn from(e: PgError) -> Self {
        e.to_string()
    }
}

/// Transaction-scoped commit error preserving retryable `40001`/`40P01`
/// ([`PgError::is_retryable_tx`]) errors distinctly from fatal validation, precondition, and query
/// failures so transaction retry loops never flatten serialization/deadlock errors.
#[derive(Debug)]
pub enum CommitTxFailure {
    Retryable(PgError),
    Fatal(CommitError),
}

impl From<CommitError> for CommitTxFailure {
    fn from(err: CommitError) -> Self {
        Self::Fatal(err)
    }
}

impl From<PgError> for CommitTxFailure {
    fn from(err: PgError) -> Self {
        if err.is_retryable_tx() {
            Self::Retryable(err)
        } else {
            Self::Fatal(CommitError::Backend(err.to_string()))
        }
    }
}

impl CommitTxFailure {
    pub fn into_commit_error(self) -> CommitError {
        match self {
            Self::Retryable(e) => CommitError::Backend(e.to_string()),
            Self::Fatal(err) => err,
        }
    }
}

/// Transaction-scoped read/DDL error preserving retryable `40001`/`40P01`
/// ([`PgError::is_retryable_tx`]) errors distinctly from fatal errors.
#[derive(Debug)]
pub enum ReadTxFailure {
    Retryable(PgError),
    Fatal(String),
}

impl From<String> for ReadTxFailure {
    fn from(err: String) -> Self {
        Self::Fatal(err)
    }
}

impl From<&str> for ReadTxFailure {
    fn from(err: &str) -> Self {
        Self::Fatal(err.to_string())
    }
}

impl From<PgError> for ReadTxFailure {
    fn from(err: PgError) -> Self {
        if err.is_retryable_tx() {
            Self::Retryable(err)
        } else {
            Self::Fatal(err.to_string())
        }
    }
}

impl ReadTxFailure {
    pub fn with_context(self, prefix: impl AsRef<str>) -> Self {
        match self {
            Self::Retryable(e) => Self::Retryable(e),
            Self::Fatal(msg) => Self::Fatal(format!("{}: {msg}", prefix.as_ref())),
        }
    }

    pub fn into_string(self) -> String {
        match self {
            Self::Retryable(e) => e.to_string(),
            Self::Fatal(msg) => msg,
        }
    }
}

impl From<ReadTxFailure> for CommitTxFailure {
    fn from(err: ReadTxFailure) -> Self {
        match err {
            ReadTxFailure::Retryable(e) => Self::Retryable(e),
            ReadTxFailure::Fatal(msg) => Self::Fatal(CommitError::Backend(msg)),
        }
    }
}

/// Asynchronous PostgreSQL `NOTIFY` frame received on a `LISTEN` connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgNotification {
    pub channel: String,
    pub payload: String,
}

/// Transaction isolation level passed to [`PgDriver::begin_tx`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PgIsolation {
    #[default]
    ReadCommitted,
    RepeatableRead,
}

/// Prepared-statement cache telemetry across a driver's pooled connections.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatementCacheStats {
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// Active PostgreSQL transaction (`BEGIN ... COMMIT` / `ROLLBACK`).
///
/// Dropping a [`PgTx`] without calling [`PgTx::commit`] MUST discard all uncommitted writes.
#[async_trait]
pub trait PgTx: Send {
    async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError>;
    async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError>;
    async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError>;
    async fn commit(self: Box<Self>) -> Result<(), PgError>;
    async fn rollback(self: Box<Self>) -> Result<(), PgError>;
}

/// Dedicated unpooled `LISTEN` notification stream.
#[async_trait]
pub trait PgListener: Send {
    /// Awaits the next `NOTIFY` message or returns `Err(PgError::ConnectionClosed(_))` when the
    /// underlying socket is dropped (e.g. Neon scale-to-zero suspend or pooler recycle).
    async fn next_notification(&mut self) -> Result<PgNotification, PgError>;
}

/// Connection-pooled PostgreSQL driver + dedicated `LISTEN` connector.
#[async_trait]
pub trait PgDriver: Send + Sync + 'static {
    async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError>;
    async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError>;
    async fn begin_tx(&self, isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError>;
    async fn listen(&self, channel: &str) -> Result<Box<dyn PgListener>, PgError>;
    fn statement_cache_stats(&self) -> StatementCacheStats {
        StatementCacheStats::default()
    }
    async fn close(&self) {}
}

/// Pure bounded LRU cache tracking prepared statements per connection.
///
/// Exposed for both [`crate::tokio_driver`] and deterministic capacity-0 / LRU-eviction tests.
#[derive(Debug)]
pub struct LruStatementCache<S> {
    capacity: usize,
    entries: std::collections::HashMap<String, S>,
    order: std::collections::VecDeque<String>,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl<S: Clone> LruStatementCache<S> {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: std::collections::HashMap::new(),
            order: std::collections::VecDeque::new(),
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }

    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&mut self, sql: &str) -> Option<S> {
        if self.capacity == 0 {
            return None;
        }
        let stmt = self.entries.get(sql)?.clone();
        self.hits += 1;
        if self.order.back().is_none_or(|back| back != sql) {
            self.order.retain(|k| k != sql);
            self.order.push_back(sql.to_string());
        }
        Some(stmt)
    }

    pub fn record_miss_and_insert(&mut self, sql: String, stmt: S) -> Option<(String, S)> {
        self.misses += 1;
        if self.capacity == 0 {
            return None;
        }
        if let Some(prev) = self.entries.insert(sql.clone(), stmt) {
            self.order.retain(|k| k != &sql);
            self.order.push_back(sql.clone());
            return Some((sql, prev));
        }
        let mut evicted = None;
        if self.entries.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                if let Some(old_stmt) = self.entries.remove(&oldest) {
                    self.evictions += 1;
                    evicted = Some((oldest, old_stmt));
                }
            }
        }
        self.order.push_back(sql);
        evicted
    }

    pub const fn stats(&self) -> StatementCacheStats {
        StatementCacheStats {
            capacity: self.capacity,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }
}
