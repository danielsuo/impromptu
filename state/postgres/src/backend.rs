//! Full native PostgreSQL implementation of [`impromptu_core::state::StoreBackend`].

use crate::config::{validate_scope, PostgresConfig};
use crate::driver::{
    CommitTxFailure, PgDriver, PgError, PgIsolation, PgRow, PgTx, PgValue, ReadTxFailure,
    StatementCacheStats,
};
use crate::listen::{
    current_or_new_listen_mux, ListenMux, ListenMuxKey, ListenParams, ListenState, ListenStats,
    NotifyPayload,
};
use crate::orm::{
    apply_table_delete_tx, apply_table_patch_tx, apply_table_put_tx, bump_table_revs_tx,
    check_table_version_tx, drop_table_tx, ensure_table_tx, load_table_spec_exec,
    load_table_spec_tx, reject_nul_json, reject_nul_text, table_get_projected_exec,
    table_query_projected_exec, TableScope,
};
#[path = "export.rs"]
mod export;
#[path = "op_dedupe.rs"]
mod op_dedupe;
#[path = "queries.rs"]
pub(crate) mod queries;

use self::queries::{
    advance_meta_u64_tx, bump_schema_version_tx, current_live_node_version_tx,
    is_single_statement_read, load_dedupe_tx, load_node_for_update_tx, lock_dedupe_key,
    parse_bounded_json, plan_snapshot_reads, prune_op_dedupe_tx, query_dedupe_driver,
    read_head_seq_tx, read_meta_u64_for_update, read_single_driver, read_single_tx,
    read_snapshot_tx, read_sync_meta_tx, require_table_spec_tx, row_to_node,
};
use crate::schema::{
    advisory_lock_key, qualify_table, run_migrations, validate_dynamic_table_name,
    validate_pg_schema, verify_schema_read_only, SchemaBootstrap, SchemaOpenError,
    POSTGRES_SCHEMA_VERSION,
};
#[cfg(feature = "postgres-client")]
use crate::tokio_driver::TokioPostgresDriver;
use impromptu_core::lock_or_recover;
use impromptu_core::state::{
    apply_json_merge_patch, cas_conflict, compute_commit_request_hash, decode_commit_outcome,
    edge_event_payload, effective_fallback_caller, encode_bounded_commit_outcome, epoch_now_ms,
    has_create_if_absent_node_pre, is_multi_user_backend, is_multi_user_meta_node,
    mutated_tables_from_result, next_node_id, node_deleted_payload, node_put_event_payload,
    node_tags_delta_payload, normalize_filter_tags, normalize_tags, opt_trimmed, opt_trimmed_str,
    resolve_op_status, resolve_put_node_owner, table_event_payload, table_event_target,
    validate_boot_id, validate_caller_principal, validate_client_op_id, validate_commit_inputs,
    validate_edge_kind,
    validate_id, validate_lease_fence_args, validate_multi_user_commit, validate_request_hash,
    validate_snapshot_reads, validate_store_relative_path, validate_table_revs_request, ClockFn,
    CommitError, CommitMeta, CommitOp, CommitResult, Edge, Handle, IncomingTreeQuery,
    IncomingTreeResult, Node, NodeTagEntry, OpCompletion, OpDedupeLimits, OpReserveResult,
    OpStatusKind, OpStatusRecord, Precondition, ScratchCommitRequest, ScratchCommitResponse,
    StoreBackend, StoreEvent, StoreEventKind, StoreExportRequest, StoreExportResult,
    simulate_scratch_with_registered, StoreFileAction, StoreFileResult, StoreRead,
    StoreReadResult, StoreSnapshot, StoreSubscription, StoreSyncMeta, TableRowResult, TableSchema,
    TableSpec, TagCount, TaggedPageQuery, TaggedPageResult, WatchFilter, DEFAULT_HUMAN_PRINCIPAL,
    MAX_STORE_FILE_ACTION_BYTES, OMITTED_ACTOR, OP_DEDUPE_PRUNE_BATCH, STORE_META_NODE_ID,
    STORE_PRINCIPAL,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex};
use tokio::runtime::{Builder as RtBuilder, Handle as RtHandle, Runtime, RuntimeFlavor};

struct PendingEvent {
    kind: String,
    actor: String,
    target: String,
    payload: Value,
    created_at: i64,
}

pub(crate) struct DedupeRow {
    request_hash: String,
    status: OpStatusKind,
    seq: Option<u64>,
    outcome: Option<Value>,
    error: Option<String>,
    boot_id: String,
    created_at: i64,
    updated_at: i64,
    lease_expires_at_ms: Option<i64>,
}

impl DedupeRow {
    fn to_status_record(&self, client_op_id: &str, now_ms: i64) -> OpStatusRecord {
        OpStatusRecord {
            client_op_id: client_op_id.to_string(),
            status: resolve_op_status(self.status, self.lease_expires_at_ms, now_ms),
            seq: self.seq,
            outcome: self.outcome.clone(),
            error: self.error.clone(),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }

    fn eval_commit(
        &self,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<CommitResult, CommitError> {
        if !self.boot_id.is_empty() {
            return Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' was already reserved as a two-phase operation"
            )));
        }
        if self.request_hash != request_hash {
            return Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' was already used with a different request payload"
            )));
        }
        match self.status {
            OpStatusKind::Committed => {
                let raw = self
                    .outcome
                    .as_ref()
                    .and_then(|v| serde_json::to_string(v).ok())
                    .unwrap_or_else(|| "{}".to_string());
                Ok(decode_commit_outcome(
                    raw.as_str(),
                    self.seq.unwrap_or(0),
                    client_op_id,
                ))
            }
            OpStatusKind::Pending => Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' is currently pending"
            ))),
            OpStatusKind::Rejected => Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' was already rejected: {}",
                self.error.as_deref().unwrap_or("rejected")
            ))),
            OpStatusKind::Unknown => Err(CommitError::IdempotencyConflict(format!(
                "client_op_id '{client_op_id}' has unknown outcome from a prior server boot"
            ))),
        }
    }
}

/// Refcounted lease guarding a shared `(PgDriver, tokio::runtime::Runtime)` pair across a parent
/// [`PostgresBackend`] and any sibling scopes opened via [`PostgresBackend::with_scope`], ensuring
/// [`PgDriver::close`] runs once and only once when the last sharing handle drops.
struct SharedDriverRuntime {
    driver: Arc<dyn PgDriver>,
    rt: Mutex<Option<Runtime>>,
    rt_handle: RtHandle,
    listen_mux: Arc<ListenMux>,
}

impl Drop for SharedDriverRuntime {
    fn drop(&mut self) {
        let driver = Arc::clone(&self.driver);
        if let Some(rt) = lock_or_recover(&self.rt).take() {
            let shutdown = move || {
                rt.block_on(async move {
                    driver.close().await;
                });
                rt.shutdown_timeout(std::time::Duration::from_secs(2));
            };
            if RtHandle::try_current().is_ok() {
                // Dropping or blocking on a Tokio Runtime directly inside an async context panics;
                // hand pool teardown off to a short-lived OS thread.
                let _ = std::thread::Builder::new()
                    .name("imp-pg-shutdown".into())
                    .spawn(shutdown);
            } else {
                shutdown();
            }
        }
    }
}

struct PostgresInner {
    cfg: PostgresConfig,
    driver: Arc<dyn PgDriver>,
    rt_handle: RtHandle,
    _driver_lease: Arc<SharedDriverRuntime>,
    listen: Arc<ListenState>,
    clock: Mutex<ClockFn>,
    dedupe_limits: Mutex<OpDedupeLimits>,
}

impl PostgresInner {
    /// Bridges an async driver future onto the backend's dedicated Tokio runtime safely from
    /// sync callers, multi-thread Tokio workers (`block_in_place`), and current-thread Tokio tests.
    fn block_on<F, T>(&self, fut: F) -> T
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        run_on_handle(&self.rt_handle, fut)
    }

    fn ensure_listen_started(&self) {
        let host_lease = Arc::clone(&self._driver_lease) as Arc<dyn Send + Sync>;
        self.listen.ensure_started(&self.rt_handle, &host_lease);
    }

    fn now_ms(&self) -> i64 {
        (lock_or_recover(&self.clock))()
    }

    fn dedupe_limits(&self) -> OpDedupeLimits {
        *lock_or_recover(&self.dedupe_limits)
    }
}

impl Drop for PostgresInner {
    fn drop(&mut self) {
        // Detach only this scope from the `LISTEN/NOTIFY` mux; the shared listener stops when its
        // last attached scope detaches, and `_driver_lease` closes when the last holder drops.
        self.listen.cancel();
    }
}

/// First-class OSS PostgreSQL [`StoreBackend`] supporting multi-tenant `scope`, native `JSONB` &
/// `TEXT[]` GIN indexes, atomic `UPDATE ... WHERE version = $N RETURNING version` CAS, `op_dedupe`,
/// `blobs` (`file_action`), dynamic `TableSpec` ORM tables, and live `LISTEN/NOTIFY` push with
/// automatic exponential-backoff reconnect + sequence catch-up.
#[derive(Clone)]
pub struct PostgresBackend {
    inner: Arc<PostgresInner>,
}

impl PostgresBackend {
    /// Opens a pooled PostgreSQL backend, running idempotent core DDL migrations automatically when
    /// `config.auto_migrate` is `true` (default).
    pub fn open(config: PostgresConfig) -> Result<Self, String> {
        let driver = Self::open_default_driver(config.clone())?;
        let redact_cfg = config.clone();
        Self::from_driver_with_mux(
            driver,
            config,
            current_or_new_listen_mux(),
            SchemaBootstrap::Migrate,
        )
        .map_err(|e| {
            let msg = redact_cfg.redact_text(&e.into_message());
            let redacted = redact_cfg.redacted_url();
            if msg.contains(&redacted) {
                msg
            } else {
                format!("{msg} (target '{redacted}')")
            }
        })
    }

    /// Opens a pooled PostgreSQL backend with strictly read-only schema verification (zero DDL,
    /// zero advisory locks, zero `store_meta` seeding). Exposed via
    /// `crate::migrate::open_postgres_read_only` to keep the inherent `StoreBackend` surface fixed.
    pub(crate) fn open_read_only(config: PostgresConfig) -> Result<Self, String> {
        let driver = Self::open_default_driver(config.clone())?;
        let redact_cfg = config.clone();
        Self::from_driver_read_only(driver, config).map_err(|e| redact_cfg.redact_text(&e))
    }

    pub(crate) fn from_driver_read_only(
        driver: Arc<dyn PgDriver>,
        config: PostgresConfig,
    ) -> Result<Self, String> {
        Self::from_driver_with_mux(
            driver,
            config,
            current_or_new_listen_mux(),
            SchemaBootstrap::VerifyReadOnly,
        )
        .map_err(SchemaOpenError::into_message)
    }

    #[cfg(feature = "postgres-client")]
    pub(crate) fn open_default_driver(config: PostgresConfig) -> Result<Arc<dyn PgDriver>, String> {
        TokioPostgresDriver::new(config).map(|d| Arc::new(d) as Arc<dyn PgDriver>)
    }

    /// Fail-closed stub when built without the `postgres-client` live network driver feature.
    #[cfg(not(feature = "postgres-client"))]
    pub(crate) fn open_default_driver(config: PostgresConfig) -> Result<Arc<dyn PgDriver>, String> {
        validate_pg_schema(&config.pg_schema)?;
        let _ = validate_scope(&config.scope)?;
        config.validate_tls_policy()?;
        Err(format!(
            "cannot connect to '{}': impromptu_postgres_store was {}postgres-client' driver feature (build with Cargo default features, or point IMP_POSTGRES_STORE_BIN / [plugins.postgres_store].cmd at a Cargo-built impromptu-postgres-store binary)",
            config.redacted_url(),
            impromptu_core::state::DRIVERLESS_BACKEND_ERR_MARKER,
        ))
    }

    /// Convenience constructor parsing a `postgres://` or `postgresql://` DSN (with optional
    /// `scope` override).
    pub fn open_dsn(dsn: &str, scope_override: Option<&str>) -> Result<Self, String> {
        let mut cfg = PostgresConfig::parse(dsn)?;
        if let Some(s) = scope_override {
            cfg.scope = validate_scope(s)?;
        }
        Self::open(cfg)
    }

    /// Constructs a [`PostgresBackend`] over any injected [`PgDriver`] (used both in production via
    /// [`TokioPostgresDriver`] and in deterministic fault-injection / disconnect unit tests).
    pub fn from_driver(driver: Arc<dyn PgDriver>, config: PostgresConfig) -> Result<Self, String> {
        Self::from_driver_with_mux(
            driver,
            config,
            current_or_new_listen_mux(),
            SchemaBootstrap::Migrate,
        )
        .map_err(SchemaOpenError::into_message)
    }

    pub(crate) fn from_driver_with_mux(
        driver: Arc<dyn PgDriver>,
        config: PostgresConfig,
        listen_mux: Arc<ListenMux>,
        bootstrap: SchemaBootstrap,
    ) -> Result<Self, SchemaOpenError> {
        let rt = RtBuilder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("imp-pg-store")
            .build()
            .map_err(|e| {
                SchemaOpenError::Backend(format!(
                    "failed to build postgres_store tokio runtime: {e}"
                ))
            })?;
        let rt_handle = rt.handle().clone();
        let lease = Arc::new(SharedDriverRuntime {
            driver,
            rt: Mutex::new(Some(rt)),
            rt_handle,
            listen_mux,
        });
        Self::from_shared_lease(lease, config, bootstrap)
    }

    fn from_shared_lease(
        lease: Arc<SharedDriverRuntime>,
        mut config: PostgresConfig,
        bootstrap: SchemaBootstrap,
    ) -> Result<Self, SchemaOpenError> {
        validate_pg_schema(&config.pg_schema).map_err(SchemaOpenError::InvalidTarget)?;
        config.scope = validate_scope(&config.scope).map_err(SchemaOpenError::InvalidTarget)?;
        let mux_key = if config.listen_enabled {
            Some(ListenMuxKey::from_config(&config).map_err(SchemaOpenError::InvalidTarget)?)
        } else {
            None
        };
        let driver = Arc::clone(&lease.driver);
        let rt_handle = lease.rt_handle.clone();

        let initial_seq = {
            let drv = Arc::clone(&driver);
            let sch = config.pg_schema.clone();
            let scp = config.scope.clone();
            match bootstrap {
                SchemaBootstrap::Migrate => {
                    let now = epoch_now_ms();
                    run_on_handle(&rt_handle, async move {
                        run_migrations(drv.as_ref(), &sch, &scp, now).await
                    })
                    .map_err(|e| {
                        if e.starts_with(crate::schema::E_SCHEMA_TOO_NEW) {
                            SchemaOpenError::InvalidTarget(e)
                        } else {
                            SchemaOpenError::Backend(e)
                        }
                    })?
                }
                SchemaBootstrap::VerifyReadOnly => run_on_handle(&rt_handle, async move {
                    verify_schema_read_only(drv.as_ref(), &sch, &scp).await
                })?,
            }
        };

        let listen = Arc::new(ListenState::new(
            Arc::clone(&driver),
            ListenParams {
                pg_schema: config.pg_schema.clone(),
                scope: config.scope.clone(),
                listen_enabled: config.listen_enabled,
                mux: Arc::clone(&lease.listen_mux),
                mux_key,
                reconnect_base: config.listen_reconnect_base,
                reconnect_max: config.listen_reconnect_max,
                catchup_poll: config.catchup_poll_interval,
                backoff_poll: config.backoff_poll_interval(),
                initial_seq,
            },
        ));

        let inner = Arc::new(PostgresInner {
            cfg: config,
            driver,
            rt_handle,
            _driver_lease: lease,
            listen,
            clock: Mutex::new(Arc::new(epoch_now_ms)),
            dedupe_limits: Mutex::new(OpDedupeLimits::default()),
        });
        Ok(Self { inner })
    }

    /// Opens a sibling [`PostgresBackend`] sharing the same connection pool, Tokio runtime, and
    /// schema under a distinct logical `scope` (zero extra pools; dropping the child keeps the
    /// parent and other siblings live until the final handle drops).
    pub fn with_scope(&self, scope: &str) -> Result<Self, String> {
        let mut cfg = self.inner.cfg.clone();
        cfg.scope = validate_scope(scope)?;
        Self::from_shared_lease(
            Arc::clone(&self.inner._driver_lease),
            cfg,
            SchemaBootstrap::Migrate,
        )
        .map_err(SchemaOpenError::into_message)
    }

    /// Overrides the wall-clock provider (for deterministic TTL/timestamp tests).
    pub fn with_clock(self, clock: ClockFn) -> Self {
        *lock_or_recover(&self.inner.clock) = clock;
        self
    }

    /// Overrides `op_dedupe` TTL and max-row pruning bounds.
    pub fn set_dedupe_limits(&self, limits: OpDedupeLimits) {
        *lock_or_recover(&self.inner.dedupe_limits) = limits;
    }

    pub fn config(&self) -> &PostgresConfig {
        &self.inner.cfg
    }

    pub fn scope(&self) -> &str {
        &self.inner.cfg.scope
    }

    pub fn pg_schema(&self) -> &str {
        &self.inner.cfg.pg_schema
    }

    pub fn redacted_url(&self) -> String {
        self.inner.cfg.redacted_url()
    }

    pub(crate) fn driver(&self) -> Arc<dyn PgDriver> {
        Arc::clone(&self.inner.driver)
    }

    pub(crate) fn run_async<F, T>(&self, fut: F) -> T
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.inner.block_on(fut)
    }

    pub(crate) fn advance_notified_seq(&self, seq: u64) {
        self.inner.listen.advance_notified_seq(seq);
    }

    pub fn statement_cache_stats(&self) -> StatementCacheStats {
        self.inner.driver.statement_cache_stats()
    }

    pub fn listen_stats(&self) -> ListenStats {
        self.inner.listen.stats()
    }

    /// Forces an immediate sequence catch-up sweep from `events` into active subscribers.
    pub fn catchup_notifications(&self) -> Result<u64, String> {
        let listen = Arc::clone(&self.inner.listen);
        self.inner.block_on(async move { listen.catchup().await })
    }

    /// Explicitly runs idempotent core schema migrations for this `(schema, scope)`.
    pub fn migrate(&self) -> Result<u64, String> {
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let now = self.inner.now_ms();
        self.inner
            .block_on(async move { run_migrations(drv.as_ref(), &sch, &scp, now).await })
    }

    /// Returns the live count of `op_dedupe` entries in this `scope`.
    pub fn op_dedupe_len(&self) -> Result<usize, String> {
        let drv = Arc::clone(&self.inner.driver);
        let tbl = qualify_table(&self.inner.cfg.pg_schema, "op_dedupe")?;
        let scp = self.inner.cfg.scope.clone();
        self.inner.block_on(async move {
            let sql = format!("SELECT COUNT(*) FROM {tbl} WHERE scope = $1");
            let rows = drv
                .query(&sql, &[PgValue::text(scp)])
                .await
                .map_err(String::from)?;
            let n = rows.first().map(|r| r.get_i64(0)).transpose()?.unwrap_or(0);
            Ok(usize::try_from(n.max(0)).unwrap_or(usize::MAX))
        })
    }

    /// Native PostgreSQL `JSONB` containment query (`body @> $filter`) backed by
    /// `idx_nodes_body_gin` (`USING GIN (body jsonb_path_ops)`) and `idx_nodes_tags_gin`.
    pub fn query_nodes_jsonb_contains(
        &self,
        body_contains: &Value,
        required_tags: &[String],
        limit: Option<usize>,
    ) -> Result<Vec<Node>, String> {
        reject_nul_json(body_contains)?;
        let req_tags = normalize_filter_tags(required_tags)?;
        let lim = i64::try_from(limit.unwrap_or(100).clamp(1, 500)).unwrap_or(100);
        let nodes_tbl = qualify_table(&self.inner.cfg.pg_schema, "nodes")?;
        let scp = self.inner.cfg.scope.clone();
        let filter = body_contains.clone();
        let drv = Arc::clone(&self.inner.driver);
        self.inner.block_on(async move {
            queries::read_nodes_jsonb_contains(
                drv.as_ref(),
                &nodes_tbl,
                &scp,
                filter,
                req_tags,
                lim,
            )
            .await
        })
    }

    /// Commits on behalf of the migration coordinator holding `token` (matching the active
    /// `__mirror__:<scope>` `fence_holder`), allowing coordinator-only maintenance transitions
    /// while `fence_state = "read_only_fenced"` remains closed to all other writers.
    pub(crate) fn commit_as_coordinator(
        &self,
        token: &crate::mirror::CoordinatorFenceToken,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.commit_with_meta_inner(caller, preconditions, ops, meta, Some(token))
    }

    fn commit_with_meta_inner(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
        coordinator: Option<&crate::mirror::CoordinatorFenceToken>,
    ) -> Result<CommitResult, CommitError> {
        let strict_err = validate_multi_user_commit(Some(caller), ops).err();
        if let Err(err @ CommitError::PermissionDenied(_)) =
            validate_caller_principal("caller", caller)
        {
            if let Some(mu_err) = strict_err {
                if is_multi_user_backend(self)? {
                    return Err(mu_err);
                }
            }
            return Err(err);
        }
        let prep = (|| {
            let dk = match meta.client_op_id.as_deref() {
                Some(raw_id) => {
                    let c_id = validate_id("caller", caller).map_err(CommitError::Validation)?;
                    let op_id = validate_client_op_id(raw_id).map_err(CommitError::Validation)?;
                    let req_hash = match meta.request_hash.as_deref() {
                        Some(h) => validate_request_hash(h).map_err(CommitError::Validation)?,
                        None => compute_commit_request_hash(preconditions, ops, None),
                    };
                    Some((c_id.to_owned(), op_id, req_hash))
                }
                None => None,
            };
            validate_commit_inputs(preconditions, ops)?;
            validate_pg_commit_strings(ops)?;
            Ok(dk)
        })();
        let dedupe_key = match prep {
            Ok(dk) => dk,
            Err(val_err) => {
                if let Some(err) = strict_err {
                    if is_multi_user_backend(self)? {
                        return Err(err);
                    }
                }
                return Err(val_err);
            }
        };

        let drv = Arc::clone(&self.inner.driver);
        let listen = Arc::clone(&self.inner.listen);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let channel = self.inner.cfg.notify_channel.clone();
        // `SELECT pg_notify($1, $2)` is transaction-scoped and transaction-pooler-safe, so emit it
        // whenever a notify channel is configured — even on transaction-pooled writers with
        // `listen_enabled == false` — to wake direct/session-pooled `LISTEN` peers immediately.
        let notify_on_commit = !channel.is_empty();
        let pre = preconditions.to_vec();
        let ops_owned = ops.to_vec();
        let fallback_caller = effective_fallback_caller(caller).to_string();
        let now = self.inner.now_ms();
        let limits = self.inner.dedupe_limits();
        let coord_owned = coordinator.cloned();

        self.inner.block_on(async move {
            let req = CommitTxReq {
                pg_schema: &sch,
                scope: &scp,
                notify_channel: notify_on_commit.then_some(channel.as_str()),
                pre: &pre,
                ops: &ops_owned,
                fallback_caller: &fallback_caller,
                strict_err: strict_err.as_ref(),
                dedupe_key,
                limits,
                now_ms: now,
                coordinator: coord_owned.as_ref(),
            };
            let res = commit_tx_with_retry(drv.as_ref(), req).await?;
            if !res.deduped && !res.events.is_empty() {
                listen.publish_local_commit(&res.events, res.head_seq).await;
            }
            Ok(res)
        })
    }

    /// Executes a blob `file_action` bypassing `__mirror__:<scope>` `replica_mode` / `fence_state`
    /// checks (strictly for internal mirror/reverse-mirror replication).
    pub(crate) fn file_action_unrestricted(
        &self,
        path: &str,
        action: StoreFileAction,
    ) -> Result<StoreFileResult, String> {
        self.file_action_inner(path, action, false)
    }

    fn file_action_inner(
        &self,
        path: &str,
        action: StoreFileAction,
        enforce_fence: bool,
    ) -> Result<StoreFileResult, String> {
        let rel = validate_store_relative_path(path)?;
        let sch = self.inner.cfg.pg_schema.clone();
        let blobs_tbl = qualify_table(&sch, "blobs")?;
        let drv = Arc::clone(&self.inner.driver);
        let scp = self.inner.cfg.scope.clone();
        let now = self.inner.now_ms();
        self.inner.block_on(async move {
            match action {
                StoreFileAction::Write { data, overwrite } => {
                    if data.len() > MAX_STORE_FILE_ACTION_BYTES {
                        return Err(format!(
                            "store file_action write exceeds {MAX_STORE_FILE_ACTION_BYTES} bytes limit (got {})",
                            data.len()
                        ));
                    }
                    let size_u64 = u64::try_from(data.len()).unwrap_or(u64::MAX);
                    let size_i64 = i64::try_from(data.len()).unwrap_or(i64::MAX);
                    let sha = hex::encode(Sha256::digest(&data));
                    let mut tx = drv
                        .begin_tx(PgIsolation::ReadCommitted)
                        .await
                        .map_err(String::from)?;
                    if enforce_fence {
                        crate::mirror::enforce_write_fence_locked_tx(tx.as_mut(), &sch, &scp, None)
                            .await
                            .map_err(String::from)?;
                    }
                    let res = if overwrite {
                        let sql = format!(
                            "INSERT INTO {blobs_tbl} (scope, path, sha256, data, size_bytes, created_at, updated_at) \
                             VALUES ($1, $2, $3, $4, $5, $6, $6) \
                             ON CONFLICT (scope, path) DO UPDATE SET \
                               sha256 = EXCLUDED.sha256, \
                               data = EXCLUDED.data, \
                               size_bytes = EXCLUDED.size_bytes, \
                               updated_at = EXCLUDED.updated_at"
                        );
                        tx.execute(
                            &sql,
                            &[
                                PgValue::text(&scp),
                                PgValue::text(&rel),
                                PgValue::text(sha),
                                PgValue::bytes(data),
                                PgValue::int64(size_i64),
                                PgValue::int64(now),
                            ],
                        )
                        .await
                        .map_err(String::from)?;
                        StoreFileResult::Written {
                            wrote: true,
                            size_bytes: size_u64,
                        }
                    } else {
                        let sql = format!(
                            "INSERT INTO {blobs_tbl} (scope, path, sha256, data, size_bytes, created_at, updated_at) \
                             VALUES ($1, $2, $3, $4, $5, $6, $6) \
                             ON CONFLICT (scope, path) DO NOTHING RETURNING size_bytes"
                        );
                        let rows = tx
                            .query(
                                &sql,
                                &[
                                    PgValue::text(&scp),
                                    PgValue::text(&rel),
                                    PgValue::text(sha),
                                    PgValue::bytes(data),
                                    PgValue::int64(size_i64),
                                    PgValue::int64(now),
                                ],
                            )
                            .await
                            .map_err(String::from)?;
                        if !rows.is_empty() {
                            StoreFileResult::Written {
                                wrote: true,
                                size_bytes: size_u64,
                            }
                        } else {
                            let sel = format!(
                                "SELECT size_bytes FROM {blobs_tbl} WHERE scope = $1 AND path = $2"
                            );
                            let cur = tx
                                .query(&sel, &[PgValue::text(&scp), PgValue::text(&rel)])
                                .await
                                .map_err(String::from)?;
                            let existing_size = cur
                                .first()
                                .map(|r| r.get_u64(0))
                                .transpose()?
                                .unwrap_or(0);
                            StoreFileResult::Written {
                                wrote: false,
                                size_bytes: existing_size,
                            }
                        }
                    };
                    tx.commit().await.map_err(String::from)?;
                    Ok(res)
                }
                StoreFileAction::Read => {
                    let sql =
                        format!("SELECT data FROM {blobs_tbl} WHERE scope = $1 AND path = $2");
                    let rows = drv
                        .query(&sql, &[PgValue::text(&scp), PgValue::text(&rel)])
                        .await
                        .map_err(String::from)?;
                    let data = rows.first().map(|r| r.get_bytes(0)).transpose()?;
                    Ok(StoreFileResult::Bytes { data })
                }
                StoreFileAction::Delete => {
                    let mut tx = drv
                        .begin_tx(PgIsolation::ReadCommitted)
                        .await
                        .map_err(String::from)?;
                    if enforce_fence {
                        crate::mirror::enforce_write_fence_locked_tx(tx.as_mut(), &sch, &scp, None)
                            .await
                            .map_err(String::from)?;
                    }
                    let sql = format!("DELETE FROM {blobs_tbl} WHERE scope = $1 AND path = $2");
                    let n = tx
                        .execute(&sql, &[PgValue::text(&scp), PgValue::text(&rel)])
                        .await
                        .map_err(String::from)?;
                    tx.commit().await.map_err(String::from)?;
                    Ok(StoreFileResult::Deleted { deleted: n > 0 })
                }
                StoreFileAction::Exists => {
                    let sql =
                        format!("SELECT 1 FROM {blobs_tbl} WHERE scope = $1 AND path = $2");
                    let rows = drv
                        .query(&sql, &[PgValue::text(&scp), PgValue::text(&rel)])
                        .await
                        .map_err(String::from)?;
                    Ok(StoreFileResult::Exists {
                        exists: !rows.is_empty(),
                    })
                }
            }
        })
    }
}

fn run_on_handle<F, T>(handle: &RtHandle, fut: F) -> T
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    match RtHandle::try_current() {
        Err(_) => handle.block_on(fut),
        Ok(cur) if cur.runtime_flavor() == RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| handle.block_on(fut))
        }
        Ok(_) => {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let h = handle.clone();
            h.spawn(async move {
                let _ = tx.send(fut.await);
            });
            match rx.recv() {
                Ok(v) => v,
                Err(e) => panic!("postgres_store runtime worker terminated mid-request: {e}"),
            }
        }
    }
}

impl StoreBackend for PostgresBackend {
    fn ensure_table(&self, schema: &TableSchema) -> Result<(), String> {
        self.ensure_table_spec(&TableSpec::from(schema))
    }

    fn ensure_table_spec(&self, spec: &TableSpec) -> Result<(), String> {
        spec.validate()?;
        validate_dynamic_table_name(&spec.name)?;
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let owned = spec.clone();
        let now = self.inner.now_ms();
        self.inner.block_on(async move {
            retry_read_tx("ensure_table", || async {
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                let (_eff, changed) = ensure_table_tx(tx.as_mut(), &sch, &scp, &owned, now).await?;
                if changed {
                    crate::mirror::enforce_write_fence_tx(tx.as_mut(), &sch, &scp, None)
                        .await
                        .map_err(|e| ReadTxFailure::Fatal(e.to_string()))?;
                    bump_schema_version_tx(tx.as_mut(), &sch, &scp).await?;
                }
                tx.commit().await?;
                Ok(())
            })
            .await
        })
    }

    fn commit(
        &self,
        preconditions: &[Precondition],
        ops: &[CommitOp],
    ) -> Result<CommitResult, CommitError> {
        let meta = CommitMeta::default();
        match validate_multi_user_commit(None, ops) {
            Ok(()) => self.commit_with_meta(STORE_PRINCIPAL, preconditions, ops, &meta),
            Err(err) => self
                .commit_with_meta(DEFAULT_HUMAN_PRINCIPAL, preconditions, ops, &meta)
                .map_err(|e| match e {
                    CommitError::PermissionDenied(_) => err,
                    other => other,
                }),
        }
    }

    fn commit_with_meta(
        &self,
        caller: &str,
        preconditions: &[Precondition],
        ops: &[CommitOp],
        meta: &CommitMeta,
    ) -> Result<CommitResult, CommitError> {
        self.commit_with_meta_inner(caller, preconditions, ops, meta, None)
    }

    fn lookup_commit_dedupe(
        &self,
        caller: &str,
        client_op_id: &str,
        request_hash: &str,
    ) -> Result<Option<CommitResult>, CommitError> {
        let caller = validate_id("caller", caller)
            .map_err(CommitError::Validation)?
            .to_owned();
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let req_hash = validate_request_hash(request_hash).map_err(CommitError::Validation)?;
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        self.inner.block_on(async move {
            let row = query_dedupe_driver(drv.as_ref(), &sch, &scp, &caller, &op_id)
                .await
                .map_err(|e| CommitError::Backend(e.to_string()))?;
            row.map(|r| r.eval_commit(&op_id, &req_hash)).transpose()
        })
    }

    fn reserve_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        request_hash: &str,
    ) -> Result<OpReserveResult, CommitError> {
        let caller = validate_id("caller", caller)
            .map_err(CommitError::Validation)?
            .to_owned();
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let req_hash = validate_request_hash(request_hash).map_err(CommitError::Validation)?;
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let now = self.inner.now_ms();
        let limits = self.inner.dedupe_limits();
        self.inner.block_on(async move {
            let ctx = op_dedupe::OpCtx {
                driver: drv.as_ref(),
                pg_schema: &sch,
                scope: &scp,
                now_ms: now,
            };
            op_dedupe::reserve_op(ctx, &caller, &op_id, &boot_id, &req_hash, limits).await
        })
    }

    fn renew_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<OpStatusRecord, CommitError> {
        let caller = validate_id("caller", caller)
            .map_err(CommitError::Validation)?
            .to_owned();
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let now = self.inner.now_ms();
        self.inner.block_on(async move {
            let ctx = op_dedupe::OpCtx {
                driver: drv.as_ref(),
                pg_schema: &sch,
                scope: &scp,
                now_ms: now,
            };
            op_dedupe::renew_op(ctx, &caller, &op_id, &boot_id).await
        })
    }

    fn complete_op(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
        completion: OpCompletion,
    ) -> Result<OpStatusRecord, CommitError> {
        let caller = validate_id("caller", caller)
            .map_err(CommitError::Validation)?
            .to_owned();
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let now = self.inner.now_ms();
        self.inner.block_on(async move {
            let ctx = op_dedupe::OpCtx {
                driver: drv.as_ref(),
                pg_schema: &sch,
                scope: &scp,
                now_ms: now,
            };
            op_dedupe::complete_op(ctx, &caller, &op_id, &boot_id, completion).await
        })
    }

    fn fail_op_unknown(
        &self,
        caller: &str,
        client_op_id: &str,
        boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, CommitError> {
        let caller = validate_id("caller", caller)
            .map_err(CommitError::Validation)?
            .to_owned();
        let op_id = validate_client_op_id(client_op_id).map_err(CommitError::Validation)?;
        let boot_id = validate_boot_id(boot_id).map_err(CommitError::Validation)?;
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let now = self.inner.now_ms();
        self.inner.block_on(async move {
            let ctx = op_dedupe::OpCtx {
                driver: drv.as_ref(),
                pg_schema: &sch,
                scope: &scp,
                now_ms: now,
            };
            op_dedupe::fail_op_unknown(ctx, &caller, &op_id, &boot_id).await
        })
    }

    fn op_status(
        &self,
        caller: &str,
        client_op_id: &str,
        current_boot_id: &str,
    ) -> Result<Option<OpStatusRecord>, String> {
        let caller = validate_id("caller", caller)?.to_owned();
        let op_id = validate_client_op_id(client_op_id)?;
        if !current_boot_id.is_empty() {
            validate_boot_id(current_boot_id)?;
        }
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let now = self.inner.now_ms();
        self.inner.block_on(async move {
            let ctx = op_dedupe::OpCtx {
                driver: drv.as_ref(),
                pg_schema: &sch,
                scope: &scp,
                now_ms: now,
            };
            op_dedupe::op_status(ctx, &caller, &op_id).await
        })
    }

    fn prune_events_through(&self, through_seq: u64) -> Result<u64, String> {
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        self.inner.block_on(async move {
            let meta_tbl = qualify_table(&sch, "store_meta")?;
            let ev_tbl = qualify_table(&sch, "events")?;
            retry_read_tx("prune_events", || async {
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                let head =
                    read_meta_u64_for_update(tx.as_mut(), &meta_tbl, &scp, "head_seq", 0).await?;
                crate::mirror::enforce_write_fence_tx(tx.as_mut(), &sch, &scp, None)
                    .await
                    .map_err(|e| ReadTxFailure::Fatal(e.to_string()))?;
                let floor =
                    read_meta_u64_for_update(tx.as_mut(), &meta_tbl, &scp, "events_floor_seq", 0)
                        .await?;
                let target = through_seq.min(head.max(floor));
                let target_i64 = i64::try_from(target).unwrap_or(i64::MAX);
                let del_sql = format!("DELETE FROM {ev_tbl} WHERE scope = $1 AND seq <= $2");
                let deleted = tx
                    .execute(&del_sql, &[PgValue::text(&scp), PgValue::int64(target_i64)])
                    .await?;
                if target > floor {
                    advance_meta_u64_tx(tx.as_mut(), &meta_tbl, &scp, "events_floor_seq", target)
                        .await?;
                }
                tx.commit().await?;
                Ok(deleted)
            })
            .await
        })
    }

    fn read(&self, req: StoreRead) -> Result<StoreReadResult, String> {
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        match req {
            StoreRead::Snapshot { reads } => {
                validate_snapshot_reads(&reads)?;
                let plan = plan_snapshot_reads(&reads)?;
                self.inner.block_on(async move {
                    retry_read_tx("snapshot read", || async {
                        let mut tx = drv.begin_tx(PgIsolation::RepeatableRead).await?;
                        let meta = read_sync_meta_tx(tx.as_mut(), &sch, &scp).await?;
                        let results = read_snapshot_tx(tx.as_mut(), &sch, &scp, &plan).await?;
                        tx.commit().await?;
                        Ok(StoreReadResult::Snapshot(StoreSnapshot {
                            store_uid: meta.store_uid,
                            schema_version: meta.schema_version,
                            seq: meta.head_seq,
                            events_floor_seq: meta.events_floor_seq,
                            results,
                        }))
                    })
                    .await
                })
            }
            single if is_single_statement_read(&single) => self.inner.block_on(async move {
                retry_read_tx("read", || async {
                    read_single_driver(drv.as_ref(), &sch, &scp, single.clone()).await
                })
                .await
            }),
            single => self.inner.block_on(async move {
                retry_read_tx("read", || async {
                    let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                    let res = read_single_tx(tx.as_mut(), &sch, &scp, single.clone()).await?;
                    tx.commit().await?;
                    Ok(res)
                })
                .await
            }),
        }
    }

    fn active_nodes_page(&self, after_id: Option<&str>, limit: usize) -> Result<Vec<Node>, String> {
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let after = after_id.map(str::to_string);
        self.inner.block_on(async move {
            queries::read_active_nodes_page(drv.as_ref(), &sch, &scp, after.as_deref(), limit).await
        })
    }

    fn query_tagged_page(&self, req: &TaggedPageQuery) -> Result<TaggedPageResult, String> {
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let req = req.clone();
        self.inner.block_on(async move {
            queries::read_tagged_page(drv.as_ref(), &sch, &scp, &req).await
        })
    }

    fn query_incoming_tree(&self, req: &IncomingTreeQuery) -> Result<IncomingTreeResult, String> {
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let req = req.clone();
        self.inner.block_on(async move {
            queries::read_incoming_tree(drv.as_ref(), &sch, &scp, &req).await
        })
    }

    fn try_read_table_spec(
        &self,
        spec: &TableSpec,
        req: StoreRead,
    ) -> Result<Option<StoreReadResult>, String> {
        spec.validate()?;
        let req_table = match &req {
            StoreRead::TableGet { table, .. } | StoreRead::TableQuery { table, .. } => table,
            _ => return Err("try_read_table only supports TableGet and TableQuery".into()),
        };
        if *req_table != spec.name {
            return Err(format!(
                "table mismatch: expected '{}', got '{req_table}'",
                spec.name
            ));
        }
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let requested = spec.clone();
        self.inner.block_on(async move {
            queries::try_read_table_spec_async(drv.as_ref(), &sch, &scp, &requested, req).await
        })
    }

    fn table_revs(&self, tables: &[String]) -> Result<Option<BTreeMap<String, u64>>, String> {
        let clean = validate_table_revs_request(tables)?;
        for table in &clean {
            validate_dynamic_table_name(table)?;
        }
        if clean.is_empty() {
            return Ok(Some(BTreeMap::new()));
        }
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        self.inner
            .block_on(async move {
                queries::read_table_revs_async(drv.as_ref(), &sch, &scp, &clean).await
            })
            .map(Some)
    }

    fn subscribe(&self, handles: &[Handle]) -> StoreSubscription {
        let sub = self.inner.listen.hub.subscribe(handles, false);
        self.inner.ensure_listen_started();
        sub
    }

    fn subscribe_all(&self) -> StoreSubscription {
        let sub = self.inner.listen.hub.subscribe(&[], true);
        self.inner.ensure_listen_started();
        sub
    }

    fn subscribe_filtered(
        &self,
        handles: Option<&[Handle]>,
        filter: &WatchFilter,
    ) -> StoreSubscription {
        let sub = self.inner.listen.hub.subscribe_filtered(
            handles.unwrap_or(&[]),
            handles.is_none(),
            Some(filter.clone()),
        );
        self.inner.ensure_listen_started();
        sub
    }

    fn isolate_edge_kind(&self, kind: &str) {
        self.inner.listen.hub.isolate_edge_kind(kind);
    }

    fn isolated_edge_kinds(&self) -> Vec<String> {
        self.inner.listen.hub.isolated_edge_kinds()
    }

    fn deleted_node_tags(&self, id: &str) -> Option<Vec<String>> {
        let id = id.trim().to_string();
        if id.is_empty() {
            return None;
        }
        let nodes_tbl = qualify_table(&self.inner.cfg.pg_schema, "nodes").ok()?;
        let drv = Arc::clone(&self.inner.driver);
        let scp = self.inner.cfg.scope.clone();
        let sql = format!(
            "SELECT id, tags, owner, body, version, updated_at, deleted \
             FROM {nodes_tbl} WHERE scope = $1 AND id = $2"
        );
        self.inner.block_on(async move {
            let rows = drv
                .query(&sql, &[PgValue::text(scp), PgValue::text(id)])
                .await
                .ok()?;
            rows.first()
                .and_then(|r| row_to_node(r).ok())
                .filter(|n| n.deleted)
                .map(|n| n.tags)
        })
    }

    fn now_ms(&self) -> i64 {
        self.inner.now_ms()
    }

    fn advance_after_cursor(&self, seq: u64) -> Result<u64, String> {
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let meta_tbl = qualify_table(&sch, "store_meta")?;
        let scp = self.inner.cfg.scope.clone();
        self.inner.block_on(async move {
            retry_read_tx("advance_after_cursor", || async {
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                crate::mirror::enforce_write_fence_tx(tx.as_mut(), &sch, &scp, None)
                    .await
                    .map_err(|e| ReadTxFailure::Fatal(e.to_string()))?;
                let next =
                    advance_meta_u64_tx(tx.as_mut(), &meta_tbl, &scp, "after_cursor", seq).await?;
                tx.commit().await?;
                Ok(next)
            })
            .await
        })
    }

    fn advance_after_cursor_fenced(
        &self,
        seq: u64,
        lease_key: &str,
        fencing_token: u64,
    ) -> Result<u64, CommitError> {
        let key = validate_lease_fence_args(lease_key, fencing_token)?.to_owned();
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        let now = self.inner.now_ms();
        self.inner.block_on(async move {
            let ctx = op_dedupe::OpCtx {
                driver: drv.as_ref(),
                pg_schema: &sch,
                scope: &scp,
                now_ms: now,
            };
            op_dedupe::advance_after_cursor_fenced(ctx, seq, &key, fencing_token).await
        })
    }

    fn is_distributed(&self) -> bool {
        true
    }

    fn simulate_scratch(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        simulate_scratch_with_registered(Some(self), known_tables, req)
    }

    fn simulate_scratch_empty(
        &self,
        known_tables: &[TableSpec],
        req: &ScratchCommitRequest,
    ) -> Result<ScratchCommitResponse, String> {
        simulate_scratch_with_registered(None, known_tables, req)
    }

    fn file_action(&self, path: &str, action: StoreFileAction) -> Result<StoreFileResult, String> {
        self.file_action_inner(path, action, true)
    }

    fn drop_table(&self, table: &str) -> Result<bool, String> {
        let name = validate_dynamic_table_name(table)?.to_string();
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        self.inner.block_on(async move {
            retry_read_tx("drop_table", || async {
                let mut tx = drv.begin_tx(PgIsolation::ReadCommitted).await?;
                crate::mirror::enforce_write_fence_tx(tx.as_mut(), &sch, &scp, None)
                    .await
                    .map_err(|e| ReadTxFailure::Fatal(e.to_string()))?;
                let removed = drop_table_tx(tx.as_mut(), &sch, &scp, &name).await?;
                if removed {
                    bump_schema_version_tx(tx.as_mut(), &sch, &scp).await?;
                }
                tx.commit().await?;
                Ok(removed)
            })
            .await
        })
    }

    fn export(&self, req: StoreExportRequest) -> Result<StoreExportResult, String> {
        let drv = Arc::clone(&self.inner.driver);
        let sch = self.inner.cfg.pg_schema.clone();
        let scp = self.inner.cfg.scope.clone();
        self.inner
            .block_on(async move { export::execute_export(drv.as_ref(), &sch, &scp, req).await })
    }

    fn cancel_reconnect(&self) {
        self.inner.listen.cancel();
    }
}

fn validate_pg_commit_strings(ops: &[CommitOp]) -> Result<(), CommitError> {
    for op in ops {
        match op {
            CommitOp::PutNode { body, .. } => {
                reject_nul_json(body).map_err(CommitError::Validation)?;
            }
            CommitOp::PatchNode { patch, .. } => {
                reject_nul_json(patch).map_err(CommitError::Validation)?;
            }
            CommitOp::EmitEvent {
                kind,
                target,
                payload,
                ..
            } => {
                reject_nul_text(kind).map_err(CommitError::Validation)?;
                reject_nul_text(target).map_err(CommitError::Validation)?;
                reject_nul_json(payload).map_err(CommitError::Validation)?;
            }
            _ => {}
        }
    }
    Ok(())
}

struct CommitTxReq<'a> {
    pg_schema: &'a str,
    scope: &'a str,
    notify_channel: Option<&'a str>,
    pre: &'a [Precondition],
    ops: &'a [CommitOp],
    fallback_caller: &'a str,
    strict_err: Option<&'a CommitError>,
    dedupe_key: Option<(String, String, String)>,
    limits: OpDedupeLimits,
    now_ms: i64,
    coordinator: Option<&'a crate::mirror::CoordinatorFenceToken>,
}

const MAX_PG_SERIALIZATION_RETRIES: usize = 4;

async fn retry_commit_tx<T, F, Fut>(label: &str, mut op: F) -> Result<T, CommitError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, CommitTxFailure>>,
{
    for attempt in 0..=MAX_PG_SERIALIZATION_RETRIES {
        match op().await {
            Ok(val) => return Ok(val),
            Err(CommitTxFailure::Retryable(_)) if attempt < MAX_PG_SERIALIZATION_RETRIES => {
                tokio::time::sleep(std::time::Duration::from_millis(2u64 << attempt)).await;
            }
            Err(other) => return Err(other.into_commit_error()),
        }
    }
    Err(CommitError::Backend(format!(
        "postgres {label} exhausted serialization retries"
    )))
}

pub(crate) async fn retry_read_tx<T, F, Fut>(label: &str, mut op: F) -> Result<T, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ReadTxFailure>>,
{
    for attempt in 0..=MAX_PG_SERIALIZATION_RETRIES {
        match op().await {
            Ok(val) => return Ok(val),
            Err(ReadTxFailure::Retryable(_)) if attempt < MAX_PG_SERIALIZATION_RETRIES => {
                tokio::time::sleep(std::time::Duration::from_millis(2u64 << attempt)).await;
            }
            Err(other) => return Err(other.into_string()),
        }
    }
    Err(format!("postgres {label} exhausted serialization retries"))
}

async fn commit_tx_with_retry(
    driver: &dyn PgDriver,
    req: CommitTxReq<'_>,
) -> Result<CommitResult, CommitError> {
    retry_commit_tx("commit", || commit_tx_once(driver, &req)).await
}

pub(crate) fn map_tx_pg_err(err: PgError) -> CommitTxFailure {
    CommitTxFailure::from(err)
}

async fn commit_tx_once(
    driver: &dyn PgDriver,
    req: &CommitTxReq<'_>,
) -> Result<CommitResult, CommitTxFailure> {
    let mut tx = driver
        .begin_tx(PgIsolation::ReadCommitted)
        .await
        .map_err(map_tx_pg_err)?;

    let pg_schema = req.pg_schema;
    let scope = req.scope;
    crate::mirror::enforce_write_fence_tx(tx.as_mut(), pg_schema, scope, req.coordinator).await?;
    if let Some(err) = req.strict_err {
        let meta_read = StoreRead::Node {
            id: STORE_META_NODE_ID.to_string(),
        };
        let is_mu = match read_single_tx(tx.as_mut(), pg_schema, scope, meta_read).await {
            Ok(StoreReadResult::Node(n)) => n.is_some_and(|n| is_multi_user_meta_node(&n)),
            Ok(other) => {
                return Err(CommitError::Backend(format!(
                    "unexpected store:meta read result: {other:?}"
                ))
                .into());
            }
            Err(ReadTxFailure::Retryable(e)) => return Err(CommitTxFailure::Retryable(e)),
            Err(ReadTxFailure::Fatal(e)) => return Err(CommitError::Backend(e).into()),
        };
        if is_mu {
            return Err(err.clone().into());
        }
    }
    let dedupe_tbl = qualify_table(pg_schema, "op_dedupe").map_err(CommitError::Validation)?;

    if let Some((ref c_id, ref op_id, ref req_hash)) = req.dedupe_key {
        lock_dedupe_key(tx.as_mut(), pg_schema, scope, c_id, op_id).await?;
        if let Some(existing) = load_dedupe_tx(tx.as_mut(), &dedupe_tbl, scope, c_id, op_id).await?
        {
            let res = existing.eval_commit(op_id, req_hash)?;
            tx.commit().await.map_err(map_tx_pg_err)?;
            return Ok(res);
        }
    }

    // Acquire any advisory locks in deterministic sorted key order to prevent deadlocks when two
    // multi-op transactions touch overlapping keys in opposite order.
    let mut lock_keys: BTreeSet<i64> = BTreeSet::new();
    for p in req.pre {
        match p {
            Precondition::NodeVersion { id, .. } => {
                lock_keys.insert(advisory_lock_key(&["node", pg_schema, scope, id.trim()]));
            }
            Precondition::EdgeExists { src, dst, kind, .. } => {
                let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
                lock_keys.insert(advisory_lock_key(&[
                    "edge",
                    pg_schema,
                    scope,
                    src.trim(),
                    &dst.as_str(),
                    &k,
                ]));
            }
            Precondition::TableVersion { table, pk, .. } => {
                lock_keys.insert(advisory_lock_key(&[
                    "table_row",
                    pg_schema,
                    scope,
                    table,
                    &pk.display_key(),
                ]));
            }
        }
    }
    for key in lock_keys {
        tx.query("SELECT pg_advisory_xact_lock($1)", &[PgValue::int64(key)])
            .await
            .map_err(map_tx_pg_err)?;
    }

    let mut state = CommitTxState::default();
    for p in req.pre {
        check_precondition_tx(tx.as_mut(), pg_schema, scope, p, &mut state).await?;
    }

    let op_ctx = ApplyOpCtx {
        pg_schema,
        scope,
        pre: req.pre,
        fallback_caller: req.fallback_caller,
        now_ms: req.now_ms,
    };

    for op in req.ops {
        apply_op_tx(tx.as_mut(), op_ctx, op, &mut state).await?;
    }
    let mut out = state.out;
    let pending_events = state.events;

    // Bump distinct mutated ORM table revisions in sorted order before locking `head_seq`.
    let mutated_tables = mutated_tables_from_result(&out);
    if !mutated_tables.is_empty() {
        bump_table_revs_tx(tx.as_mut(), pg_schema, scope, &mutated_tables)
            .await
            .map_err(map_tx_pg_err)?;
    }

    let meta_tbl = qualify_table(pg_schema, "store_meta").map_err(CommitError::Validation)?;
    let events_tbl = qualify_table(pg_schema, "events").map_err(CommitError::Validation)?;
    let active_op_id = req.dedupe_key.as_ref().map(|(_, id, _)| id.clone());

    if pending_events.is_empty() {
        // Silent commits (e.g. `TablePut { silent: true }`) still mutate state: acquire
        // `head_seq FOR SHARE` and re-check the fence inside the transaction so they serialize
        // strictly against a concurrent `engage_read_only_fence`.
        crate::mirror::enforce_write_fence_locked_tx(
            tx.as_mut(),
            pg_schema,
            scope,
            req.coordinator,
        )
        .await?;
        out.head_seq = read_head_seq_tx(tx.as_mut(), pg_schema, scope).await?;
    } else {
        let count_i64 = i64::try_from(pending_events.len()).unwrap_or(i64::MAX);
        let bump_sql = format!(
            "UPDATE {meta_tbl} SET value = (value::BIGINT + $2)::TEXT \
             WHERE scope = $1 AND key = 'head_seq' RETURNING value"
        );
        let rows = tx
            .query(
                &bump_sql,
                &[PgValue::text(scope), PgValue::int64(count_i64)],
            )
            .await
            .map_err(map_tx_pg_err)?;
        let new_head = match rows.first() {
            Some(r) => r
                .get_text(0)
                .map_err(CommitError::Backend)?
                .parse::<u64>()
                .map_err(|e| CommitError::Backend(format!("corrupt head_seq: {e}")))?,
            None => {
                // Scope row was never seeded (e.g. `auto_migrate = false` on a new scope): seed & allocate.
                crate::schema::seed_scope_meta_tx(tx.as_mut(), pg_schema, scope)
                    .await
                    .map_err(map_tx_pg_err)?;
                let retry = tx
                    .query(
                        &bump_sql,
                        &[PgValue::text(scope), PgValue::int64(count_i64)],
                    )
                    .await
                    .map_err(map_tx_pg_err)?;
                retry
                    .first()
                    .ok_or_else(|| CommitError::Backend("missing store_meta.head_seq".into()))?
                    .get_text(0)
                    .map_err(CommitError::Backend)?
                    .parse::<u64>()
                    .map_err(|e| CommitError::Backend(format!("corrupt head_seq: {e}")))?
            }
        };
        // Re-check the out-of-band write fence after acquiring the `head_seq` row lock so a
        // concurrent `engage_read_only_fence` (which locks `head_seq FOR UPDATE`) serializes
        // strictly against this commit without ever letting a post-fence write slip through.
        crate::mirror::enforce_write_fence_tx(tx.as_mut(), pg_schema, scope, req.coordinator)
            .await?;
        let first_seq = new_head + 1 - (pending_events.len() as u64);
        let ins_ev = format!(
            "INSERT INTO {events_tbl} (scope, seq, kind, actor, target, payload, created_at, client_op_id) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
        );
        for (offset, pev) in pending_events.into_iter().enumerate() {
            let seq = first_seq + (offset as u64);
            let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
            tx.execute(
                &ins_ev,
                &[
                    PgValue::text(scope),
                    PgValue::int64(seq_i64),
                    PgValue::text(&pev.kind),
                    PgValue::text(&pev.actor),
                    PgValue::text(&pev.target),
                    PgValue::jsonb(pev.payload.clone()),
                    PgValue::int64(pev.created_at),
                    PgValue::Text(active_op_id.clone()),
                ],
            )
            .await
            .map_err(map_tx_pg_err)?;
            out.events.push(StoreEvent {
                seq,
                kind: pev.kind,
                actor: pev.actor,
                target: pev.target,
                payload: pev.payload,
                created_at: pev.created_at,
                client_op_id: active_op_id.clone(),
            });
        }
        out.head_seq = new_head;

        if let Some(ch) = req.notify_channel {
            let payload = NotifyPayload::encode(scope, new_head).map_err(CommitError::Backend)?;
            tx.query(
                "SELECT pg_notify($1, $2)",
                &[PgValue::text(ch), PgValue::text(payload)],
            )
            .await
            .map_err(map_tx_pg_err)?;
        }
    }

    if let Some((ref c_id, ref op_id, ref req_hash)) = req.dedupe_key {
        out.client_op_id = Some(op_id.clone());
        prune_op_dedupe_tx(tx.as_mut(), &dedupe_tbl, scope, req.limits, req.now_ms).await?;
        let bounded = parse_bounded_json(&encode_bounded_commit_outcome(&out));
        let ins_dedupe = format!(
            "INSERT INTO {dedupe_tbl} \
             (scope, caller, client_op_id, request_hash, status, seq, outcome_json, error, boot_id, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, 'committed', $5, $6, NULL, '', $7, $7)"
        );
        let head_i64 = i64::try_from(out.head_seq).unwrap_or(i64::MAX);
        tx.execute(
            &ins_dedupe,
            &[
                PgValue::text(scope),
                PgValue::text(c_id),
                PgValue::text(op_id),
                PgValue::text(req_hash),
                PgValue::int64(head_i64),
                PgValue::jsonb(bounded),
                PgValue::int64(req.now_ms),
            ],
        )
        .await
        .map_err(map_tx_pg_err)?;
    }

    tx.commit().await.map_err(map_tx_pg_err)?;
    Ok(out)
}

#[derive(Default)]
struct CommitTxState {
    table_specs: HashMap<String, TableSpec>,
    cas_nodes: BTreeMap<String, u64>,
    cas_edges: BTreeMap<(String, String, String), bool>,
    cas_tables: BTreeMap<(String, String), u64>,
    out: CommitResult,
    events: Vec<PendingEvent>,
}

// Under ReadCommitted, SELECT ... FOR UPDATE locks zero rows when absent, so a
// concurrent insert can satisfy two contradictory preconditions in one batch.
fn record_cas_pin<K: Ord, V: Copy + Eq>(
    pins: &mut BTreeMap<K, V>,
    key: K,
    expected: V,
    conflict_msg: impl FnOnce(&K, V) -> String,
) -> Result<(), CommitTxFailure> {
    use std::collections::btree_map::Entry;
    match pins.entry(key) {
        Entry::Occupied(entry) => {
            let prev = *entry.get();
            if prev != expected {
                return Err(
                    CommitError::PreconditionFailed(conflict_msg(entry.key(), prev)).into(),
                );
            }
        }
        Entry::Vacant(entry) => {
            entry.insert(expected);
        }
    }
    Ok(())
}

async fn check_precondition_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    p: &Precondition,
    st: &mut CommitTxState,
) -> Result<(), CommitTxFailure> {
    let table_specs = &mut st.table_specs;
    let cas_nodes = &mut st.cas_nodes;
    let cas_edges = &mut st.cas_edges;
    let cas_tables = &mut st.cas_tables;
    match p {
        Precondition::NodeVersion { id, expected } => {
            let id = id.trim();
            let cur = match load_node_for_update_tx(tx, pg_schema, scope, id).await? {
                Some(n) if !n.deleted => n.version,
                _ => 0,
            };
            if cur != *expected {
                return Err(CommitError::PreconditionFailed(cas_conflict(
                    "node", id, *expected, cur,
                ))
                .into());
            }
            record_cas_pin(cas_nodes, id.to_string(), *expected, |k, prev| {
                cas_conflict("node", k, prev, cur)
            })
        }
        Precondition::EdgeExists {
            src,
            dst,
            kind,
            exists,
        } => {
            let src = src.trim();
            let dst_s = dst.as_str();
            let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            let edges_tbl = qualify_table(pg_schema, "edges").map_err(CommitError::Validation)?;
            let sql = format!(
                "SELECT 1 FROM {edges_tbl} \
                 WHERE scope = $1 AND src = $2 AND dst = $3 AND kind = $4 FOR UPDATE"
            );
            let rows = tx
                .query(
                    &sql,
                    &[
                        PgValue::text(scope),
                        PgValue::text(src),
                        PgValue::text(&dst_s),
                        PgValue::text(&k),
                    ],
                )
                .await?;
            let found = !rows.is_empty();
            if found != *exists {
                return Err(CommitError::PreconditionFailed(format!(
                    "edge {src} -> {dst_s} ({k}) exists={found}, expected {exists}"
                ))
                .into());
            }
            record_cas_pin(
                cas_edges,
                (src.to_string(), dst_s, k),
                *exists,
                |(s, d, kind), prev| {
                    format!("edge {s} -> {d} ({kind}) exists={found}, expected {prev}")
                },
            )
        }
        Precondition::TableVersion {
            table,
            pk,
            expected,
        } => {
            let spec = require_table_spec_tx(tx, pg_schema, scope, table, table_specs).await?;
            check_table_version_tx(tx, pg_schema, scope, &spec, pk, *expected).await?;
            let norm_pk = spec
                .validate_pk(pk.clone())
                .map_err(CommitError::Validation)?;
            record_cas_pin(
                cas_tables,
                (table.clone(), norm_pk.display_key()),
                *expected,
                |(_, pk_key), prev| cas_conflict(&spec.name, pk_key, prev, *expected),
            )
        }
    }
}

#[derive(Clone, Copy)]
struct ApplyOpCtx<'a> {
    pg_schema: &'a str,
    scope: &'a str,
    pre: &'a [Precondition],
    fallback_caller: &'a str,
    now_ms: i64,
}

async fn apply_op_tx(
    tx: &mut dyn PgTx,
    ctx: ApplyOpCtx<'_>,
    op: &CommitOp,
    st: &mut CommitTxState,
) -> Result<(), CommitTxFailure> {
    let table_specs = &mut st.table_specs;
    let cas_nodes = &mut st.cas_nodes;
    let cas_tables = &mut st.cas_tables;
    let out = &mut st.out;
    let events = &mut st.events;
    use StoreEventKind::*;
    let pg_schema = ctx.pg_schema;
    let scope = ctx.scope;
    let now = ctx.now_ms;
    let ts = TableScope { pg_schema, scope };

    match op {
        CommitOp::PutNode {
            id,
            tags,
            owner,
            body,
        } => {
            let id = opt_trimmed(id.as_deref()).unwrap_or_else(|| next_node_id(now));
            let cas = cas_nodes.remove(&id);
            let raw_owner = owner.trim();
            let norm_tags = normalize_tags(tags).map_err(CommitError::Validation)?;
            let prev = load_node_for_update_tx(tx, pg_schema, scope, &id).await?;
            let (next_tags, eff_owner, event_actor, was_deleted_ver) = match &prev {
                Some(p) => {
                    let nt = if !norm_tags.is_empty() {
                        norm_tags
                    } else if p.deleted {
                        Vec::new()
                    } else {
                        p.tags.clone()
                    };
                    let eo = if !p.deleted {
                        p.owner.clone()
                    } else if raw_owner.is_empty() || raw_owner == OMITTED_ACTOR {
                        ctx.fallback_caller.to_string()
                    } else {
                        raw_owner.to_string()
                    };
                    let act = if raw_owner.is_empty() || raw_owner == OMITTED_ACTOR {
                        eo.clone()
                    } else {
                        raw_owner.to_string()
                    };
                    (nt, eo, act, p.deleted.then_some(p.version))
                }
                None => {
                    let eo =
                        resolve_put_node_owner(raw_owner, ctx.fallback_caller, None).to_string();
                    let act = if raw_owner == OMITTED_ACTOR {
                        eo.clone()
                    } else {
                        raw_owner.to_string()
                    };
                    (norm_tags, eo, act, None)
                }
            };

            let version = write_node_cas_tx(
                tx,
                ts,
                NodeWrite {
                    id: &id,
                    tags: &next_tags,
                    owner: &eff_owner,
                    body,
                    now_ms: now,
                    cas_expected: cas,
                    tombstone_version: was_deleted_ver,
                },
            )
            .await?;
            sync_node_tags_tx(tx, pg_schema, scope, &id, &next_tags, &event_actor, now).await?;
            let node = Node {
                id: id.clone(),
                tags: next_tags,
                owner: eff_owner,
                body: body.clone(),
                version,
                updated_at: now,
                deleted: false,
            };
            let pl =
                node_put_event_payload(&node.id, &node.tags, &node.owner, node.version, &node.body);
            push_ev(events, NodePut.as_str(), &event_actor, &node.id, pl, now);
            out.nodes.push(node);
        }
        CommitOp::PatchNode { id, patch, actor } => {
            let id = id.trim().to_string();
            let cas = cas_nodes.remove(&id);
            let raw_actor = actor.trim();
            let prev = load_node_for_update_tx(tx, pg_schema, scope, &id).await?;
            let node = match prev {
                Some(mut cur) if !cur.deleted => {
                    apply_json_merge_patch(&mut cur.body, patch)
                        .map_err(CommitError::Validation)?;
                    let expected = cas.unwrap_or(cur.version);
                    let new_ver = write_node_cas_tx(
                        tx,
                        ts,
                        NodeWrite {
                            id: &id,
                            tags: &cur.tags,
                            owner: &cur.owner,
                            body: &cur.body,
                            now_ms: now,
                            cas_expected: Some(expected),
                            tombstone_version: None,
                        },
                    )
                    .await?;
                    cur.version = new_ver;
                    cur.updated_at = now;
                    cur
                }
                tomb => {
                    if !has_create_if_absent_node_pre(ctx.pre, &id) {
                        return Err(CommitError::PreconditionFailed(format!(
                            "node '{id}' does not exist"
                        ))
                        .into());
                    }
                    let mut body = json!({});
                    apply_json_merge_patch(&mut body, patch).map_err(CommitError::Validation)?;
                    let eff_owner = if raw_actor.is_empty() || raw_actor == OMITTED_ACTOR {
                        ctx.fallback_caller.to_string()
                    } else {
                        raw_actor.to_string()
                    };
                    let new_ver = write_node_cas_tx(
                        tx,
                        ts,
                        NodeWrite {
                            id: &id,
                            tags: &[],
                            owner: &eff_owner,
                            body: &body,
                            now_ms: now,
                            cas_expected: Some(0),
                            tombstone_version: tomb.as_ref().map(|d| d.version),
                        },
                    )
                    .await?;
                    purge_node_tags_tx(tx, pg_schema, scope, &id).await?;
                    Node {
                        id: id.clone(),
                        tags: Vec::new(),
                        owner: eff_owner,
                        body,
                        version: new_ver,
                        updated_at: now,
                        deleted: false,
                    }
                }
            };
            let event_actor = if raw_actor.is_empty() || raw_actor == OMITTED_ACTOR {
                node.owner.clone()
            } else {
                raw_actor.to_string()
            };
            let pl =
                node_put_event_payload(&node.id, &node.tags, &node.owner, node.version, &node.body);
            push_ev(events, NodePut.as_str(), &event_actor, &node.id, pl, now);
            out.nodes.push(node);
        }
        CommitOp::DeleteNode { id, actor } => {
            let id = id.trim();
            let cas = cas_nodes.remove(id);
            let nodes_tbl = qualify_table(pg_schema, "nodes").map_err(CommitError::Validation)?;
            let deleted_row = match cas {
                Some(0) => None,
                Some(expected) => {
                    let exp_i64 = i64::try_from(expected).unwrap_or(i64::MAX);
                    let sql = format!(
                        "UPDATE {nodes_tbl} SET deleted = TRUE, version = version + 1, updated_at = $3 \
                         WHERE scope = $1 AND id = $2 AND NOT deleted AND version = $4 \
                         RETURNING version, tags, owner, body"
                    );
                    let rows = tx
                        .query(
                            &sql,
                            &[
                                PgValue::text(scope),
                                PgValue::text(id),
                                PgValue::int64(now),
                                PgValue::int64(exp_i64),
                            ],
                        )
                        .await?;
                    let Some(row) = rows.into_iter().next() else {
                        let cur = current_live_node_version_tx(tx, pg_schema, scope, id).await?;
                        return Err(CommitError::PreconditionFailed(cas_conflict(
                            "node", id, expected, cur,
                        ))
                        .into());
                    };
                    Some(row)
                }
                None => {
                    let sql = format!(
                        "UPDATE {nodes_tbl} SET deleted = TRUE, version = version + 1, updated_at = $3 \
                         WHERE scope = $1 AND id = $2 AND NOT deleted \
                         RETURNING version, tags, owner, body"
                    );
                    let rows = tx
                        .query(
                            &sql,
                            &[PgValue::text(scope), PgValue::text(id), PgValue::int64(now)],
                        )
                        .await?;
                    rows.into_iter().next()
                }
            };
            if let Some(row) = deleted_row {
                let tags = row.get_text_array(1).map_err(CommitError::Backend)?;
                let owner = row.get_text(2).map_err(CommitError::Backend)?;
                let body = row.get_jsonb(3).map_err(CommitError::Backend)?;
                purge_node_tags_tx(tx, pg_schema, scope, id).await?;
                push_ev(
                    events,
                    NodeDeleted.as_str(),
                    actor.trim(),
                    id,
                    node_deleted_payload(id, None, &tags, &owner, &body),
                    now,
                );
            }
        }
        CommitOp::AddTags { id, tags, actor } => {
            let id = id.trim();
            let cas = cas_nodes.remove(id);
            let actor = actor.trim();
            let add = normalize_tags(tags).map_err(CommitError::Validation)?;
            let cur = load_node_for_update_tx(tx, pg_schema, scope, id)
                .await?
                .filter(|n| !n.deleted)
                .ok_or_else(|| CommitError::Validation(format!("node '{id}' does not exist")))?;
            let mut added = Vec::new();
            let mut merged = cur.tags.clone();
            for t in add {
                if !merged.contains(&t) {
                    added.push(t.clone());
                    merged.push(t);
                }
            }
            merged.sort();
            merged.dedup();
            if added.is_empty() {
                out.nodes.push(cur);
            } else {
                let expected = cas.unwrap_or(cur.version);
                let new_ver =
                    update_node_tags_cas_tx(tx, pg_schema, scope, id, &merged, expected, now)
                        .await?;
                let idx_tbl =
                    qualify_table(pg_schema, "node_tag_index").map_err(CommitError::Validation)?;
                let ins = format!(
                    "INSERT INTO {idx_tbl} (scope, tag, node_id, source, created_at) \
                     VALUES ($1, $2, $3, $4, $5) \
                     ON CONFLICT (scope, tag, node_id) DO UPDATE SET \
                       source = EXCLUDED.source, created_at = EXCLUDED.created_at"
                );
                for t in &added {
                    tx.execute(
                        &ins,
                        &[
                            PgValue::text(scope),
                            PgValue::text(t),
                            PgValue::text(id),
                            PgValue::text(actor),
                            PgValue::int64(now),
                        ],
                    )
                    .await?;
                }
                let node = Node {
                    tags: merged,
                    version: new_ver,
                    updated_at: now,
                    ..cur
                };
                let pl = node_tags_delta_payload(&node.id, &added, &node.tags, node.version);
                push_ev(events, NodeTagsAdded.as_str(), actor, &node.id, pl, now);
                out.nodes.push(node);
            }
        }
        CommitOp::RemoveTags { id, tags, actor } => {
            let id = id.trim();
            let cas = cas_nodes.remove(id);
            let actor = actor.trim();
            let rem = normalize_tags(tags).map_err(CommitError::Validation)?;
            let cur = load_node_for_update_tx(tx, pg_schema, scope, id)
                .await?
                .filter(|n| !n.deleted)
                .ok_or_else(|| CommitError::Validation(format!("node '{id}' does not exist")))?;
            let mut removed = Vec::new();
            let mut kept = Vec::with_capacity(cur.tags.len());
            for t in &cur.tags {
                if rem.contains(t) {
                    removed.push(t.clone());
                } else {
                    kept.push(t.clone());
                }
            }
            if removed.is_empty() {
                out.nodes.push(cur);
            } else {
                let expected = cas.unwrap_or(cur.version);
                let new_ver =
                    update_node_tags_cas_tx(tx, pg_schema, scope, id, &kept, expected, now).await?;
                let idx_tbl =
                    qualify_table(pg_schema, "node_tag_index").map_err(CommitError::Validation)?;
                let del = format!(
                    "DELETE FROM {idx_tbl} WHERE scope = $1 AND node_id = $2 AND tag = ANY($3)"
                );
                tx.execute(
                    &del,
                    &[
                        PgValue::text(scope),
                        PgValue::text(id),
                        PgValue::text_array(removed.clone()),
                    ],
                )
                .await?;
                let node = Node {
                    tags: kept,
                    version: new_ver,
                    updated_at: now,
                    ..cur
                };
                let pl = node_tags_delta_payload(&node.id, &removed, &node.tags, node.version);
                push_ev(events, NodeTagsRemoved.as_str(), actor, &node.id, pl, now);
                out.nodes.push(node);
            }
        }
        CommitOp::PutEdge {
            actor,
            src,
            dst,
            kind,
        } => {
            let s = src.trim().to_string();
            let d = dst.as_str();
            let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            let edges_tbl = qualify_table(pg_schema, "edges").map_err(CommitError::Validation)?;
            let sql = format!(
                "INSERT INTO {edges_tbl} (scope, src, dst, kind, created_at) \
                 VALUES ($1, $2, $3, $4, $5) \
                 ON CONFLICT (scope, src, dst, kind) DO UPDATE SET created_at = EXCLUDED.created_at"
            );
            tx.execute(
                &sql,
                &[
                    PgValue::text(scope),
                    PgValue::text(&s),
                    PgValue::text(&d),
                    PgValue::text(&k),
                    PgValue::int64(now),
                ],
            )
            .await?;
            let edge = Edge {
                src: s,
                dst: d.clone(),
                kind: k,
                created_at: now,
            };
            let pl = edge_event_payload(&edge.src, &edge.dst, &edge.kind);
            push_ev(events, EdgePut.as_str(), actor.trim(), &d, pl, now);
            out.edges.push(edge);
        }
        CommitOp::DeleteEdge {
            actor,
            src,
            dst,
            kind,
        } => {
            let s = src.trim();
            let d = dst.as_str();
            let k = validate_edge_kind(kind.as_deref()).map_err(CommitError::Validation)?;
            let edges_tbl = qualify_table(pg_schema, "edges").map_err(CommitError::Validation)?;
            let sql = format!(
                "DELETE FROM {edges_tbl} WHERE scope = $1 AND src = $2 AND dst = $3 AND kind = $4"
            );
            let n = tx
                .execute(
                    &sql,
                    &[
                        PgValue::text(scope),
                        PgValue::text(s),
                        PgValue::text(&d),
                        PgValue::text(&k),
                    ],
                )
                .await?;
            if n > 0 {
                let pl = edge_event_payload(s, &d, &k);
                push_ev(events, EdgeDeleted.as_str(), actor.trim(), &d, pl, now);
            }
        }
        CommitOp::EmitEvent {
            kind,
            actor,
            target,
            payload,
        } => {
            push_ev(events, kind, actor, target, payload.clone(), now);
        }
        CommitOp::TablePut {
            table,
            pk,
            values,
            actor,
            silent,
        } => {
            let spec = require_table_spec_tx(tx, pg_schema, scope, table, table_specs).await?;
            let norm_pk = spec
                .validate_pk(pk.clone())
                .map_err(CommitError::Validation)?;
            let cas = cas_tables.remove(&(table.clone(), norm_pk.display_key()));
            let (row, pl, tgt) =
                apply_table_put_tx(tx, ts, &spec, &norm_pk, values, cas, now).await?;
            if !silent {
                push_ev(events, TablePut.as_str(), actor.trim(), &tgt, pl, now);
            }
            out.table_rows.push(TableRowResult {
                table: table.clone(),
                row,
            });
        }
        CommitOp::TablePatch {
            table,
            pk,
            fields,
            actor,
            silent,
        } => {
            let spec = require_table_spec_tx(tx, pg_schema, scope, table, table_specs).await?;
            let norm_pk = spec
                .validate_pk(pk.clone())
                .map_err(CommitError::Validation)?;
            let cas = cas_tables.remove(&(table.clone(), norm_pk.display_key()));
            let (row, pl, tgt) =
                apply_table_patch_tx(tx, ts, &spec, &norm_pk, fields, cas, now).await?;
            if !silent {
                push_ev(events, TablePatch.as_str(), actor.trim(), &tgt, pl, now);
            }
            out.table_rows.push(TableRowResult {
                table: table.clone(),
                row,
            });
        }
        CommitOp::TableDelete {
            table,
            pk,
            actor,
            silent,
        } => {
            let spec = require_table_spec_tx(tx, pg_schema, scope, table, table_specs).await?;
            let norm_pk = spec
                .validate_pk(pk.clone())
                .map_err(CommitError::Validation)?;
            let cas = cas_tables.remove(&(table.clone(), norm_pk.display_key()));
            if let Some(deleted) =
                apply_table_delete_tx(tx, pg_schema, scope, &spec, &norm_pk, cas).await?
            {
                if !silent {
                    let pl = table_event_payload(table, &deleted.pk, None, None);
                    let tgt = table_event_target(table, &deleted.pk);
                    push_ev(events, TableDeleted.as_str(), actor.trim(), &tgt, pl, now);
                }
                out.deleted_rows.push(deleted);
            }
        }
    }
    Ok(())
}

fn push_ev(
    events: &mut Vec<PendingEvent>,
    kind: &str,
    actor: &str,
    target: &str,
    payload: Value,
    created_at: i64,
) {
    events.push(PendingEvent {
        kind: kind.to_string(),
        actor: actor.to_string(),
        target: target.to_string(),
        payload,
        created_at,
    });
}

struct NodeWrite<'a> {
    id: &'a str,
    tags: &'a [String],
    owner: &'a str,
    body: &'a Value,
    now_ms: i64,
    cas_expected: Option<u64>,
    tombstone_version: Option<u64>,
}

/// Writes a node row using PostgreSQL atomic `UPDATE ... WHERE version = $N RETURNING version`
/// (or `INSERT ... ON CONFLICT (scope, id) DO NOTHING RETURNING version` for create-if-absent).
async fn write_node_cas_tx(
    tx: &mut dyn PgTx,
    ts: TableScope<'_>,
    w: NodeWrite<'_>,
) -> Result<u64, CommitTxFailure> {
    let nodes_tbl = qualify_table(ts.pg_schema, "nodes").map_err(CommitError::Validation)?;
    match w.cas_expected {
        Some(0) => {
            if let Some(tomb_ver) = w.tombstone_version {
                let tv = i64::try_from(tomb_ver).unwrap_or(i64::MAX);
                let sql = format!(
                    "UPDATE {nodes_tbl} \
                     SET tags = $3, owner = $4, body = $5, version = version + 1, updated_at = $6, deleted = FALSE \
                     WHERE scope = $1 AND id = $2 AND deleted AND version = $7 \
                     RETURNING version"
                );
                let rows = tx
                    .query(
                        &sql,
                        &[
                            PgValue::text(ts.scope),
                            PgValue::text(w.id),
                            PgValue::text_array(w.tags.to_vec()),
                            PgValue::text(w.owner),
                            PgValue::jsonb(w.body.clone()),
                            PgValue::int64(w.now_ms),
                            PgValue::int64(tv),
                        ],
                    )
                    .await?;
                if let Some(r) = rows.first() {
                    return r
                        .get_u64(0)
                        .map_err(|e| CommitTxFailure::from(CommitError::Backend(e)));
                }
            } else {
                let sql = format!(
                    "INSERT INTO {nodes_tbl} (scope, id, tags, owner, body, version, updated_at, deleted) \
                     VALUES ($1, $2, $3, $4, $5, 1, $6, FALSE) \
                     ON CONFLICT (scope, id) DO NOTHING RETURNING version"
                );
                let rows = tx
                    .query(
                        &sql,
                        &[
                            PgValue::text(ts.scope),
                            PgValue::text(w.id),
                            PgValue::text_array(w.tags.to_vec()),
                            PgValue::text(w.owner),
                            PgValue::jsonb(w.body.clone()),
                            PgValue::int64(w.now_ms),
                        ],
                    )
                    .await?;
                if let Some(r) = rows.first() {
                    return r
                        .get_u64(0)
                        .map_err(|e| CommitTxFailure::from(CommitError::Backend(e)));
                }
            }
            let cur = current_live_node_version_tx(tx, ts.pg_schema, ts.scope, w.id).await?;
            Err(CommitError::PreconditionFailed(cas_conflict("node", w.id, 0, cur)).into())
        }
        Some(expected) => {
            let exp_i64 = i64::try_from(expected).unwrap_or(i64::MAX);
            let sql = format!(
                "UPDATE {nodes_tbl} \
                 SET tags = $3, owner = $4, body = $5, version = version + 1, updated_at = $6, deleted = FALSE \
                 WHERE scope = $1 AND id = $2 AND NOT deleted AND version = $7 \
                 RETURNING version"
            );
            let rows = tx
                .query(
                    &sql,
                    &[
                        PgValue::text(ts.scope),
                        PgValue::text(w.id),
                        PgValue::text_array(w.tags.to_vec()),
                        PgValue::text(w.owner),
                        PgValue::jsonb(w.body.clone()),
                        PgValue::int64(w.now_ms),
                        PgValue::int64(exp_i64),
                    ],
                )
                .await?;
            match rows.first() {
                Some(r) => r
                    .get_u64(0)
                    .map_err(|e| CommitTxFailure::from(CommitError::Backend(e))),
                None => {
                    let cur =
                        current_live_node_version_tx(tx, ts.pg_schema, ts.scope, w.id).await?;
                    Err(
                        CommitError::PreconditionFailed(cas_conflict("node", w.id, expected, cur))
                            .into(),
                    )
                }
            }
        }
        None => {
            let sql = format!(
                "INSERT INTO {nodes_tbl} (scope, id, tags, owner, body, version, updated_at, deleted) \
                 VALUES ($1, $2, $3, $4, $5, 1, $6, FALSE) \
                 ON CONFLICT (scope, id) DO UPDATE SET \
                   tags = EXCLUDED.tags, \
                   owner = EXCLUDED.owner, \
                   body = EXCLUDED.body, \
                   version = {nodes_tbl}.version + 1, \
                   updated_at = EXCLUDED.updated_at, \
                   deleted = FALSE \
                 RETURNING version"
            );
            let rows = tx
                .query(
                    &sql,
                    &[
                        PgValue::text(ts.scope),
                        PgValue::text(w.id),
                        PgValue::text_array(w.tags.to_vec()),
                        PgValue::text(w.owner),
                        PgValue::jsonb(w.body.clone()),
                        PgValue::int64(w.now_ms),
                    ],
                )
                .await?;
            rows.first()
                .ok_or_else(|| CommitError::Backend("node upsert returned no version".into()))?
                .get_u64(0)
                .map_err(|e| CommitTxFailure::from(CommitError::Backend(e)))
        }
    }
}

async fn update_node_tags_cas_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    id: &str,
    tags: &[String],
    expected: u64,
    now_ms: i64,
) -> Result<u64, CommitTxFailure> {
    let nodes_tbl = qualify_table(pg_schema, "nodes").map_err(CommitError::Validation)?;
    let exp_i64 = i64::try_from(expected).unwrap_or(i64::MAX);
    let sql = format!(
        "UPDATE {nodes_tbl} SET tags = $3, version = version + 1, updated_at = $4 \
         WHERE scope = $1 AND id = $2 AND NOT deleted AND version = $5 RETURNING version"
    );
    let rows = tx
        .query(
            &sql,
            &[
                PgValue::text(scope),
                PgValue::text(id),
                PgValue::text_array(tags.to_vec()),
                PgValue::int64(now_ms),
                PgValue::int64(exp_i64),
            ],
        )
        .await?;
    match rows.first() {
        Some(r) => r
            .get_u64(0)
            .map_err(|e| CommitTxFailure::from(CommitError::Backend(e))),
        None => {
            let cur = current_live_node_version_tx(tx, pg_schema, scope, id).await?;
            Err(CommitError::PreconditionFailed(cas_conflict("node", id, expected, cur)).into())
        }
    }
}

async fn sync_node_tags_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    node_id: &str,
    tags: &[String],
    source: &str,
    now_ms: i64,
) -> Result<(), CommitTxFailure> {
    let idx_tbl = qualify_table(pg_schema, "node_tag_index").map_err(CommitError::Validation)?;
    if tags.is_empty() {
        return purge_node_tags_tx(tx, pg_schema, scope, node_id).await;
    }
    let del_sql =
        format!("DELETE FROM {idx_tbl} WHERE scope = $1 AND node_id = $2 AND NOT (tag = ANY($3))");
    tx.execute(
        &del_sql,
        &[
            PgValue::text(scope),
            PgValue::text(node_id),
            PgValue::text_array(tags.to_vec()),
        ],
    )
    .await?;

    let ins_sql = format!(
        "INSERT INTO {idx_tbl} (scope, tag, node_id, source, created_at) \
         VALUES ($1, $2, $3, $4, $5) ON CONFLICT (scope, tag, node_id) DO NOTHING"
    );
    for tag in tags {
        tx.execute(
            &ins_sql,
            &[
                PgValue::text(scope),
                PgValue::text(tag),
                PgValue::text(node_id),
                PgValue::text(source),
                PgValue::int64(now_ms),
            ],
        )
        .await?;
    }
    Ok(())
}

async fn purge_node_tags_tx(
    tx: &mut dyn PgTx,
    pg_schema: &str,
    scope: &str,
    node_id: &str,
) -> Result<(), CommitTxFailure> {
    let idx_tbl = qualify_table(pg_schema, "node_tag_index").map_err(CommitError::Validation)?;
    let sql = format!("DELETE FROM {idx_tbl} WHERE scope = $1 AND node_id = $2");
    tx.execute(&sql, &[PgValue::text(scope), PgValue::text(node_id)])
        .await?;
    Ok(())
}
