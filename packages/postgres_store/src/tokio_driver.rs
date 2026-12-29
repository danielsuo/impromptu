//! Pure-Rust `tokio-postgres` + `tokio-postgres-rustls` implementation of [`PgDriver`].
//!
//! Features:
//! - TLS via `rustls` (`aws-lc-rs` provider) + OS trust roots (`rustls-platform-verifier`) or an
//!   explicit PEM CA bundle (`sslrootcert`), honoring `sslmode=disable|prefer|require|verify-ca|verify-full`
//!   and SCRAM `channel_binding=disable|prefer|require`.
//! - Semaphore-bounded async connection pool with dead-socket eviction (transparent recovery after
//!   Neon scale-to-zero idle suspend or Supabase Session Pooler recycles).
//! - Per-connection bounded LRU prepared-statement cache honoring `statement_cache_capacity`
//!   (`0` disables cross-call prepared-statement reuse for transaction-mode poolers).
//! - Dedicated unpooled `LISTEN` connection forwarding `AsyncMessage::Notification` and surfacing
//!   socket drops immediately as [`PgError::ConnectionClosed`].

use crate::config::{ChannelBindingMode, PostgresConfig, SslMode};
use crate::driver::{
    LruStatementCache, PgDriver, PgError, PgIsolation, PgListener, PgNotification, PgRow, PgTx,
    PgValue, StatementCacheStats,
};
use crate::schema::quote_ident;
use async_trait::async_trait;
use impromptu_core::lock_or_recover;
use impromptu_core::state::redact_uri_passwords_in_text;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::CertificateDer;
use rustls_platform_verifier::BuilderVerifierExt;
use serde_json::Value;
use std::collections::VecDeque;
use std::future::poll_fn;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;
use tokio_postgres::config::{ChannelBinding, SslMode as PgSslMode};
use tokio_postgres::types::{Json, ToSql, Type};
use tokio_postgres::{AsyncMessage, Client, Config as PgClientConfig, NoTls, Row, Statement};
use tokio_postgres_rustls::MakeRustlsConnect;

const LISTEN_CHANNEL_CAPACITY: usize = 256;

struct PooledConn {
    client: Client,
    stmts: LruStatementCache<Statement>,
    conn_task: JoinHandle<()>,
}

impl PooledConn {
    fn is_closed(&self) -> bool {
        self.client.is_closed() || self.conn_task.is_finished()
    }

    async fn query_with_cache(
        &mut self,
        sql: &str,
        params: &[PgValue],
        metrics: &CacheCounters,
    ) -> Result<Vec<PgRow>, PgError> {
        let boxed = bind_params(params);
        // When `statement_cache_capacity == 0` (transaction-mode PgBouncer / Supavisor `:6543` /
        // Neon `-pooler`), issue a single-`Sync` unnamed-statement frame
        // (`Parse("") + Bind("") + Describe("") + Execute("") + Sync`) via `query_typed` so no
        // named `sN` prepared statement is ever registered across pooled backend hops.
        if self.stmts.capacity() == 0 {
            let typed = bind_typed_refs(&boxed, params);
            metrics.misses.fetch_add(1, Ordering::Relaxed);
            let rows = self
                .client
                .query_typed(sql, &typed)
                .await
                .map_err(map_pg_err)?;
            return rows.iter().map(decode_row).collect();
        }
        let refs: Vec<&(dyn ToSql + Sync)> = boxed
            .iter()
            .map(|b| b.as_ref() as &(dyn ToSql + Sync))
            .collect();
        let rows = if let Some(stmt) = self.stmts.get(sql) {
            metrics.hits.fetch_add(1, Ordering::Relaxed);
            self.client.query(&stmt, &refs).await.map_err(map_pg_err)?
        } else {
            let stmt = self.client.prepare(sql).await.map_err(map_pg_err)?;
            metrics.misses.fetch_add(1, Ordering::Relaxed);
            if self
                .stmts
                .record_miss_and_insert(sql.to_string(), stmt.clone())
                .is_some()
            {
                metrics.evictions.fetch_add(1, Ordering::Relaxed);
            }
            self.client.query(&stmt, &refs).await.map_err(map_pg_err)?
        };
        rows.iter().map(decode_row).collect()
    }

    async fn execute_with_cache(
        &mut self,
        sql: &str,
        params: &[PgValue],
        metrics: &CacheCounters,
    ) -> Result<u64, PgError> {
        let boxed = bind_params(params);
        if self.stmts.capacity() == 0 {
            let typed = bind_typed_refs(&boxed, params);
            metrics.misses.fetch_add(1, Ordering::Relaxed);
            return self
                .client
                .execute_typed(sql, &typed)
                .await
                .map_err(map_pg_err);
        }
        let refs: Vec<&(dyn ToSql + Sync)> = boxed
            .iter()
            .map(|b| b.as_ref() as &(dyn ToSql + Sync))
            .collect();
        if let Some(stmt) = self.stmts.get(sql) {
            metrics.hits.fetch_add(1, Ordering::Relaxed);
            self.client.execute(&stmt, &refs).await.map_err(map_pg_err)
        } else {
            let stmt = self.client.prepare(sql).await.map_err(map_pg_err)?;
            metrics.misses.fetch_add(1, Ordering::Relaxed);
            if self
                .stmts
                .record_miss_and_insert(sql.to_string(), stmt.clone())
                .is_some()
            {
                metrics.evictions.fetch_add(1, Ordering::Relaxed);
            }
            self.client.execute(&stmt, &refs).await.map_err(map_pg_err)
        }
    }
}

#[derive(Default)]
struct CacheCounters {
    hits: AtomicU64,
    misses: AtomicU64,
    evictions: AtomicU64,
}

struct PoolInner {
    cfg: PostgresConfig,
    pg_cfg: PgClientConfig,
    listen_pg_cfg: PgClientConfig,
    tls: Option<MakeRustlsConnect>,
    listen_tls: Option<MakeRustlsConnect>,
    idle: Mutex<VecDeque<PooledConn>>,
    permits: Arc<Semaphore>,
    closed: AtomicBool,
    counters: CacheCounters,
}

impl PoolInner {
    async fn checkout(&self) -> Result<(PooledConn, OwnedSemaphorePermit), PgError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(PgError::ConnectionClosed("postgres pool is closed".into()));
        }
        let permit = Arc::clone(&self.permits)
            .acquire_owned()
            .await
            .map_err(|_| PgError::ConnectionClosed("postgres pool is closed".into()))?;
        loop {
            let candidate = lock_or_recover(&self.idle).pop_front();
            match candidate {
                Some(conn) if !conn.is_closed() => return Ok((conn, permit)),
                Some(stale) => stale.conn_task.abort(),
                None => break,
            }
        }
        let conn = connect_pooled(
            &self.pg_cfg,
            self.tls.as_ref(),
            self.cfg.statement_cache_capacity,
        )
        .await?;
        Ok((conn, permit))
    }

    fn checkin(&self, conn: PooledConn) {
        if self.closed.load(Ordering::Acquire) || conn.is_closed() {
            conn.conn_task.abort();
            return;
        }
        lock_or_recover(&self.idle).push_back(conn);
    }
}

/// Production pooled PostgreSQL driver backed by `tokio-postgres` and `rustls`.
#[derive(Clone)]
pub struct TokioPostgresDriver {
    inner: Arc<PoolInner>,
}

impl TokioPostgresDriver {
    /// Builds a validated pooled driver for `cfg` without opening a socket until first use.
    pub fn new(cfg: PostgresConfig) -> Result<Self, String> {
        cfg.validate_tls_policy()?;
        let listen_cfg = cfg.effective_listen_config()?;
        listen_cfg.validate_tls_policy()?;
        let pg_cfg = build_pg_client_config(&cfg);
        let listen_pg_cfg = build_pg_client_config(&listen_cfg);
        let tls = build_tls_connector(&cfg)?;
        let listen_tls = build_tls_connector(&listen_cfg)?;
        let max = cfg.max_connections.max(1);
        Ok(Self {
            inner: Arc::new(PoolInner {
                cfg,
                pg_cfg,
                listen_pg_cfg,
                tls,
                listen_tls,
                idle: Mutex::new(VecDeque::with_capacity(max)),
                permits: Arc::new(Semaphore::new(max)),
                closed: AtomicBool::new(false),
                counters: CacheCounters::default(),
            }),
        })
    }
}

#[async_trait]
impl PgDriver for TokioPostgresDriver {
    async fn query(&self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        // Retry once if an idle connection was silently dropped by a scale-to-zero endpoint.
        for attempt in 0..2 {
            let (mut conn, _permit) = self.inner.checkout().await?;
            match conn
                .query_with_cache(sql, params, &self.inner.counters)
                .await
            {
                Ok(rows) => {
                    self.inner.checkin(conn);
                    return Ok(rows);
                }
                Err(err) if attempt == 0 && (err.is_connection_closed() || conn.is_closed()) => {
                    conn.conn_task.abort();
                }
                Err(err) => {
                    self.inner.checkin(conn);
                    return Err(err);
                }
            }
        }
        Err(PgError::ConnectionClosed(
            "postgres query failed after reconnecting dropped idle connection".into(),
        ))
    }

    async fn execute(&self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        let (mut conn, _permit) = self.inner.checkout().await?;
        let res = conn
            .execute_with_cache(sql, params, &self.inner.counters)
            .await;
        self.inner.checkin(conn);
        res
    }

    async fn begin_tx(&self, isolation: PgIsolation) -> Result<Box<dyn PgTx>, PgError> {
        let begin_sql = match isolation {
            PgIsolation::ReadCommitted => "BEGIN TRANSACTION ISOLATION LEVEL READ COMMITTED",
            PgIsolation::RepeatableRead => "BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ",
        };
        for attempt in 0..2 {
            let (conn, permit) = self.inner.checkout().await?;
            match conn
                .client
                .batch_execute(begin_sql)
                .await
                .map_err(map_pg_err)
            {
                Ok(()) => {
                    return Ok(Box::new(TokioPgTx {
                        pool: Arc::clone(&self.inner),
                        conn: Some(conn),
                        _permit: permit,
                        finished: false,
                    }));
                }
                Err(err) if attempt == 0 && (err.is_connection_closed() || conn.is_closed()) => {
                    conn.conn_task.abort();
                }
                Err(err) => {
                    conn.conn_task.abort();
                    return Err(err);
                }
            }
        }
        Err(PgError::ConnectionClosed(
            "postgres BEGIN failed after reconnecting dropped idle connection".into(),
        ))
    }

    async fn listen(&self, channel: &str) -> Result<Box<dyn PgListener>, PgError> {
        if self.inner.closed.load(Ordering::Acquire) {
            return Err(PgError::ConnectionClosed("postgres pool is closed".into()));
        }
        let quoted = quote_ident("notify_channel", channel).map_err(PgError::Query)?;
        let (client, rx, conn_task) =
            connect_listener(&self.inner.listen_pg_cfg, self.inner.listen_tls.as_ref()).await?;
        if let Err(e) = client.batch_execute(&format!("LISTEN {quoted}")).await {
            conn_task.abort();
            return Err(map_pg_err(e));
        }
        Ok(Box::new(TokioPgListener {
            _client: client,
            rx,
            conn_task,
        }))
    }

    fn statement_cache_stats(&self) -> StatementCacheStats {
        StatementCacheStats {
            capacity: self.inner.cfg.statement_cache_capacity,
            hits: self.inner.counters.hits.load(Ordering::Relaxed),
            misses: self.inner.counters.misses.load(Ordering::Relaxed),
            evictions: self.inner.counters.evictions.load(Ordering::Relaxed),
        }
    }

    async fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner.permits.close();
        let drained: Vec<PooledConn> = lock_or_recover(&self.inner.idle).drain(..).collect();
        for conn in drained {
            conn.conn_task.abort();
        }
    }
}

struct TokioPgTx {
    pool: Arc<PoolInner>,
    conn: Option<PooledConn>,
    _permit: OwnedSemaphorePermit,
    finished: bool,
}

impl TokioPgTx {
    fn conn_mut(&mut self) -> Result<&mut PooledConn, PgError> {
        self.conn
            .as_mut()
            .ok_or_else(|| PgError::Query("postgres transaction already completed".into()))
    }
}

#[async_trait]
impl PgTx for TokioPgTx {
    async fn query(&mut self, sql: &str, params: &[PgValue]) -> Result<Vec<PgRow>, PgError> {
        let pool = Arc::clone(&self.pool);
        self.conn_mut()?
            .query_with_cache(sql, params, &pool.counters)
            .await
    }

    async fn execute(&mut self, sql: &str, params: &[PgValue]) -> Result<u64, PgError> {
        let pool = Arc::clone(&self.pool);
        self.conn_mut()?
            .execute_with_cache(sql, params, &pool.counters)
            .await
    }

    async fn batch_execute(&mut self, sql: &str) -> Result<(), PgError> {
        self.conn_mut()?
            .client
            .batch_execute(sql)
            .await
            .map_err(map_pg_err)
    }

    async fn commit(mut self: Box<Self>) -> Result<(), PgError> {
        self.finished = true;
        let conn = self
            .conn
            .take()
            .ok_or_else(|| PgError::Query("postgres transaction already completed".into()))?;
        match conn.client.batch_execute("COMMIT").await {
            Ok(()) => {
                self.pool.checkin(conn);
                Ok(())
            }
            Err(e) => {
                let mapped = map_pg_err(e);
                if conn.client.batch_execute("ROLLBACK").await.is_ok() {
                    self.pool.checkin(conn);
                } else {
                    conn.conn_task.abort();
                }
                Err(mapped)
            }
        }
    }

    async fn rollback(mut self: Box<Self>) -> Result<(), PgError> {
        self.finished = true;
        let conn = self
            .conn
            .take()
            .ok_or_else(|| PgError::Query("postgres transaction already completed".into()))?;
        let res = conn
            .client
            .batch_execute("ROLLBACK")
            .await
            .map_err(map_pg_err);
        if res.is_ok() {
            self.pool.checkin(conn);
        } else {
            conn.conn_task.abort();
        }
        res
    }
}

impl Drop for TokioPgTx {
    fn drop(&mut self) {
        if !self.finished {
            if let Some(conn) = self.conn.take() {
                let pool = Arc::clone(&self.pool);
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    handle.spawn(async move {
                        if conn.client.batch_execute("ROLLBACK").await.is_ok() {
                            pool.checkin(conn);
                        } else {
                            conn.conn_task.abort();
                        }
                    });
                } else {
                    // Dropping the connection without returning it to the pool forces PostgreSQL
                    // to abort the uncommitted transaction immediately.
                    conn.conn_task.abort();
                }
            }
        }
    }
}

struct TokioPgListener {
    _client: Client,
    rx: mpsc::Receiver<Result<PgNotification, PgError>>,
    conn_task: JoinHandle<()>,
}

#[async_trait]
impl PgListener for TokioPgListener {
    async fn next_notification(&mut self) -> Result<PgNotification, PgError> {
        match self.rx.recv().await {
            Some(res) => res,
            None => Err(PgError::ConnectionClosed(
                "postgres LISTEN stream closed".into(),
            )),
        }
    }
}

impl Drop for TokioPgListener {
    fn drop(&mut self) {
        self.conn_task.abort();
    }
}

/// Converts [`PostgresConfig`] into a typed [`tokio_postgres::Config`].
pub fn build_pg_client_config(cfg: &PostgresConfig) -> PgClientConfig {
    let mut pg = PgClientConfig::new();
    pg.host(&cfg.host);
    pg.port(cfg.port);
    if let Some(ref u) = cfg.user {
        pg.user(u);
    }
    if let Some(pw) = cfg.password() {
        pg.password(pw);
    }
    if let Some(ref db) = cfg.dbname {
        pg.dbname(db);
    }
    if let Some(ref opts) = cfg.options {
        pg.options(opts);
    }
    pg.application_name(&cfg.application_name);
    pg.connect_timeout(cfg.connect_timeout);
    if cfg.is_unix_socket() || cfg.keepalive_idle.is_zero() {
        pg.keepalives(false);
    } else {
        pg.keepalives(true);
        pg.keepalives_idle(cfg.keepalive_idle);
    }
    pg.ssl_mode(match cfg.ssl_mode {
        SslMode::Disable => PgSslMode::Disable,
        SslMode::Prefer if cfg.is_unix_socket() => PgSslMode::Disable,
        SslMode::Prefer => PgSslMode::Prefer,
        SslMode::Require | SslMode::VerifyCa | SslMode::VerifyFull => PgSslMode::Require,
    });
    pg.channel_binding(match cfg.channel_binding {
        ChannelBindingMode::Disable => ChannelBinding::Disable,
        ChannelBindingMode::Prefer => ChannelBinding::Prefer,
        ChannelBindingMode::Require => ChannelBinding::Require,
    });
    pg
}

fn build_tls_connector(cfg: &PostgresConfig) -> Result<Option<MakeRustlsConnect>, String> {
    if cfg.ssl_mode == SslMode::Disable {
        return Ok(None);
    }
    if cfg.is_unix_socket() {
        if cfg.ssl_mode.requires_tls() {
            return Err(format!(
                "postgres Unix socket '{}' does not support TLS (sslmode={}); use sslmode=disable or a TCP host",
                cfg.host,
                cfg.ssl_mode.as_str()
            ));
        }
        return Ok(None);
    }
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let builder = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("failed to configure rustls TLS versions: {e}"))?;
    let tls_cfg = match cfg.ssl_root_cert.as_deref() {
        Some(ca_path) => {
            let roots = load_root_cert_store(ca_path)?;
            builder.with_root_certificates(roots).with_no_client_auth()
        }
        None => builder
            .with_platform_verifier()
            .map_err(|e| format!("failed to initialize platform TLS verifier: {e}"))?
            .with_no_client_auth(),
    };
    Ok(Some(MakeRustlsConnect::new(tls_cfg)))
}

fn load_root_cert_store(path: &Path) -> Result<rustls::RootCertStore, String> {
    let iter = CertificateDer::pem_file_iter(path)
        .map_err(|e| format!("failed to read sslrootcert '{}': {e}", path.display()))?;
    let mut store = rustls::RootCertStore::empty();
    let mut count = 0usize;
    for item in iter {
        let cert =
            item.map_err(|e| format!("invalid PEM certificate in '{}': {e}", path.display()))?;
        store
            .add(cert)
            .map_err(|e| format!("rejected CA certificate in '{}': {e}", path.display()))?;
        count += 1;
    }
    if count == 0 {
        return Err(format!(
            "sslrootcert '{}' contained no PEM certificates",
            path.display()
        ));
    }
    Ok(store)
}

async fn connect_pooled(
    pg_cfg: &PgClientConfig,
    tls: Option<&MakeRustlsConnect>,
    stmt_capacity: usize,
) -> Result<PooledConn, PgError> {
    let (client, conn_task) = match tls {
        Some(tls) => {
            let (client, conn) = pg_cfg.connect(tls.clone()).await.map_err(map_pg_err)?;
            let task = tokio::spawn(async move {
                let _ = conn.await;
            });
            (client, task)
        }
        None => {
            let (client, conn) = pg_cfg.connect(NoTls).await.map_err(map_pg_err)?;
            let task = tokio::spawn(async move {
                let _ = conn.await;
            });
            (client, task)
        }
    };
    Ok(PooledConn {
        client,
        stmts: LruStatementCache::new(stmt_capacity),
        conn_task,
    })
}

async fn connect_listener(
    pg_cfg: &PgClientConfig,
    tls: Option<&MakeRustlsConnect>,
) -> Result<
    (
        Client,
        mpsc::Receiver<Result<PgNotification, PgError>>,
        JoinHandle<()>,
    ),
    PgError,
> {
    let (tx, rx) = mpsc::channel(LISTEN_CHANNEL_CAPACITY);
    let (client, task) = match tls {
        Some(tls) => {
            let (client, mut conn) = pg_cfg.connect(tls.clone()).await.map_err(map_pg_err)?;
            let task = tokio::spawn(async move {
                while let Some(item) = poll_fn(|cx| conn.poll_message(cx)).await {
                    match item {
                        Ok(AsyncMessage::Notification(n)) => {
                            let msg = Ok(PgNotification {
                                channel: n.channel().to_string(),
                                payload: n.payload().to_string(),
                            });
                            if tx.send(msg).await.is_err() {
                                return;
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            let _ = tx
                                .send(Err(PgError::ConnectionClosed(format_pg_err(&e))))
                                .await;
                            return;
                        }
                    }
                }
            });
            (client, task)
        }
        None => {
            let (client, mut conn) = pg_cfg.connect(NoTls).await.map_err(map_pg_err)?;
            let task = tokio::spawn(async move {
                while let Some(item) = poll_fn(|cx| conn.poll_message(cx)).await {
                    match item {
                        Ok(AsyncMessage::Notification(n)) => {
                            let msg = Ok(PgNotification {
                                channel: n.channel().to_string(),
                                payload: n.payload().to_string(),
                            });
                            if tx.send(msg).await.is_err() {
                                return;
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            let _ = tx
                                .send(Err(PgError::ConnectionClosed(format_pg_err(&e))))
                                .await;
                            return;
                        }
                    }
                }
            });
            (client, task)
        }
    };
    Ok((client, rx, task))
}

fn bind_params(params: &[PgValue]) -> Vec<Box<dyn ToSql + Sync + Send>> {
    params
        .iter()
        .map(|p| -> Box<dyn ToSql + Sync + Send> {
            match p {
                PgValue::Bool(v) => Box::new(*v),
                PgValue::Int64(v) => Box::new(*v),
                PgValue::Float64(v) => Box::new(*v),
                PgValue::Text(v) => Box::new(v.clone()),
                PgValue::Bytes(v) => Box::new(v.clone()),
                PgValue::Jsonb(v) => Box::new(v.clone().map(Json)),
                PgValue::TextArray(v) => Box::new(v.clone()),
            }
        })
        .collect()
}

fn pg_param_type(val: &PgValue) -> Type {
    match val {
        PgValue::Bool(_) => Type::BOOL,
        PgValue::Int64(_) => Type::INT8,
        PgValue::Float64(_) => Type::FLOAT8,
        PgValue::Text(_) => Type::TEXT,
        PgValue::Bytes(_) => Type::BYTEA,
        PgValue::Jsonb(_) => Type::JSONB,
        PgValue::TextArray(_) => Type::TEXT_ARRAY,
    }
}

fn bind_typed_refs<'a>(
    boxed: &'a [Box<dyn ToSql + Sync + Send>],
    params: &[PgValue],
) -> Vec<(&'a (dyn ToSql + Sync), Type)> {
    boxed
        .iter()
        .zip(params.iter())
        .map(|(b, p)| (b.as_ref() as &(dyn ToSql + Sync), pg_param_type(p)))
        .collect()
}

fn decode_row(row: &Row) -> Result<PgRow, PgError> {
    let mut values = Vec::with_capacity(row.len());
    for (idx, col) in row.columns().iter().enumerate() {
        let val = match *col.type_() {
            Type::BOOL => PgValue::Bool(row.try_get(idx).map_err(map_pg_err)?),
            Type::INT2 => {
                let v: Option<i16> = row.try_get(idx).map_err(map_pg_err)?;
                PgValue::Int64(v.map(i64::from))
            }
            Type::INT4 => {
                let v: Option<i32> = row.try_get(idx).map_err(map_pg_err)?;
                PgValue::Int64(v.map(i64::from))
            }
            Type::INT8 => PgValue::Int64(row.try_get(idx).map_err(map_pg_err)?),
            Type::FLOAT4 => {
                let v: Option<f32> = row.try_get(idx).map_err(map_pg_err)?;
                PgValue::Float64(v.map(f64::from))
            }
            Type::FLOAT8 => PgValue::Float64(row.try_get(idx).map_err(map_pg_err)?),
            Type::BYTEA => PgValue::Bytes(row.try_get(idx).map_err(map_pg_err)?),
            Type::JSON | Type::JSONB => {
                let v: Option<Json<Value>> = row.try_get(idx).map_err(map_pg_err)?;
                PgValue::Jsonb(v.map(|j| j.0))
            }
            Type::TEXT_ARRAY | Type::VARCHAR_ARRAY => {
                let v: Option<Vec<String>> = row.try_get(idx).map_err(map_pg_err)?;
                PgValue::TextArray(v.unwrap_or_default())
            }
            Type::VOID => PgValue::Text(None),
            _ => PgValue::Text(row.try_get(idx).map_err(map_pg_err)?),
        };
        values.push(val);
    }
    Ok(PgRow::new(values))
}

fn format_pg_err(err: &tokio_postgres::Error) -> String {
    use std::error::Error as _;
    let mut out = err.to_string();
    let mut cur = err.source();
    while let Some(src) = cur {
        let msg = src.to_string();
        if !msg.is_empty() && !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        cur = src.source();
    }
    redact_uri_passwords_in_text(&out)
}

fn map_pg_err(err: tokio_postgres::Error) -> PgError {
    let detail = format_pg_err(&err);
    if err.is_closed() {
        return PgError::ConnectionClosed(detail);
    }
    if let Some(code) = err.code().map(|c| c.code()) {
        match code {
            "23505" => return PgError::UniqueViolation(detail),
            "40001" | "40P01" => return PgError::SerializationFailure(detail),
            "42P01" => return PgError::UndefinedTable(detail),
            "57P01" | "57P02" | "57P03" => return PgError::ConnectionClosed(detail),
            c if c.starts_with("08") => return PgError::ConnectionClosed(detail),
            _ => {}
        }
    }
    PgError::Query(detail)
}
