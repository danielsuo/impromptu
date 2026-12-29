//! First-class pure-Rust OSS PostgreSQL [`impromptu_core::state::StoreBackend`] and `core::rpc` v1
//! `store` contract plugin (`impromptu_postgres_store`).
//!
//! Designed for both standard self-hosted PostgreSQL (14+) and managed serverless PostgreSQL
//! providers (Neon, Supabase, Cloud SQL, RDS, Aurora) over pure-Rust `rustls` TLS with zero C/OpenSSL
//! dependencies, zero kernel (`core/`) coupling, and full parity with `SqliteBackend` and
//! `MemoryBackend`.

pub mod backend;
pub mod backup;
pub mod config;
pub mod cutover;
pub mod driver;
pub mod listen;
mod local_io;
pub mod migrate;
pub mod mirror;
pub mod oop_driver;
pub mod orm;
mod rpc_stdio;
pub mod schema;
pub mod server;
#[cfg(feature = "postgres-client")]
pub mod tokio_driver;

pub use backend::PostgresBackend;
pub use backup::{
    format_backup_report, run_backup, run_backup_at, run_backup_cli, run_restore_backup,
    BackupDefaults, BackupManifest, BackupOptions, BackupPostgresArgs, BackupReport,
    BACKUP_DUMP_SUFFIX, BACKUP_FILE_PREFIX, BACKUP_LOCK_FILENAME, BACKUP_MANIFEST_SCHEMA_VERSION,
    BACKUP_MANIFEST_SUFFIX, DEFAULT_BACKUP_COMPRESSION_LEVEL, DEFAULT_BACKUP_KEEP,
};
pub use config::{
    is_postgres_url, parse_poll_interval, read_password_secret_file, validate_scope,
    validate_secret_env_var_name, ChannelBindingMode, PoolerMode, PostgresConfig,
    PostgresStoreSection, SslMode, DEFAULT_APPLICATION_NAME, DEFAULT_CONNECT_TIMEOUT_MS,
    DEFAULT_KEEPALIVE_IDLE_SECS, DEFAULT_LISTEN_CATCHUP_POLL_MS, DEFAULT_LISTEN_RECONNECT_BASE_MS,
    DEFAULT_LISTEN_RECONNECT_MAX_MS, DEFAULT_MAX_CONNECTIONS, DEFAULT_NOTIFY_CHANNEL,
    DEFAULT_PG_PORT, DEFAULT_PG_SCHEMA, DEFAULT_SCOPE, DEFAULT_STATEMENT_CACHE_CAPACITY,
    DEFAULT_TX_POOLER_POLL_MS, ENV_DATABASE_URL, ENV_POSTGRES_ALLOW_INSECURE_TLS,
    ENV_POSTGRES_DATABASE, ENV_POSTGRES_DIRECT_URL, ENV_POSTGRES_PASSWORD_FILE,
    ENV_POSTGRES_SCHEMA, ENV_POSTGRES_SCOPE, ENV_POSTGRES_TARGET, ENV_POSTGRES_URL,
    ENV_POSTGRES_URL_FILE, MAX_CONNECT_TIMEOUT_MS, MAX_POLL_MS, MAX_POOL_CONNECTIONS,
    MAX_SCOPE_LEN, MAX_SECRET_FILE_BYTES, MAX_STATEMENT_CACHE_CAPACITY, SUPABASE_TX_POOLER_PORT,
};
pub use cutover::{
    backup_postgres_env_file, load_strict_mirror_env_file, load_strict_postgres_env_file,
    render_postgres_cutover_config, render_remote_target_cutover_config,
    restore_postgres_env_file, run_cutover, run_rollback, CutoverConfigPatch, CutoverManifest,
    CutoverOptions, CutoverReport, RollbackMode, RollbackOptions, RollbackReport, ServiceLifecycle,
    CUTOVER_BLOBS_BACKUP_DIRNAME, CUTOVER_CONFIG_BACKUP_FILENAME, CUTOVER_ENV_BACKUP_FILENAME,
    CUTOVER_IMPORT_REPORT_FILENAME, CUTOVER_MANIFEST_FILENAME, CUTOVER_MANIFEST_SCHEMA_VERSION,
    CUTOVER_MIRROR_REPORT_FILENAME, CUTOVER_STORE_BACKUP_FILENAME, ENV_MIRROR_FROM_TOKEN,
    ENV_MIRROR_FROM_URL, ENV_MIRROR_TO_TOKEN, ENV_MIRROR_TO_URL, ENV_POSTGRES_STORE_BIN,
};
pub use driver::{
    LruStatementCache, PgDriver, PgError, PgIsolation, PgListener, PgNotification, PgRow, PgTx,
    PgValue, StatementCacheStats,
};
pub use listen::{reconnect_backoff_delay, ListenStats, NotifyPayload};
pub use mirror::{
    clear_read_only_fence, compute_lag_ms, compute_store_parity, engage_read_only_fence,
    mirror_meta_scope, mirror_sqlite_to_postgres, mirror_sqlite_to_postgres_with_bin,
    mirror_sqlite_to_postgres_with_config, mirror_store_backend_to_postgres,
    read_mirror_fence_state, read_mirror_watermark,
    redact_endpoint_uri, redact_json_value, redact_text_value, resolve_mirror_target_config,
    sanitize_nul_json, sanitize_nul_text, set_fence_migrated_to, set_replica_mode,
    sync_op_dedupe_postgres, validate_argv_url_no_password, ComputedParity, CoordinatorFenceToken,
    MirrorFenceState, MirrorOptions, MirrorReport, MirrorTargetArgs, MirrorWatermark,
    NulSanitizationCounts, ParityComputeOptions, TableParityReport, DEFAULT_MIRROR_BATCH_SIZE,
    E_MIRROR_TARGET_CONFLICT, E_MIRROR_TARGET_READ_ONLY, E_SECRET_IN_ARGV,
    E_STORE_READ_ONLY_FENCED, FENCE_STATE_READ_ONLY_FENCED, MAX_MIRROR_BATCH_SIZE,
    MIRROR_FENCE_STATE_KEY, MIRROR_META_PREFIX, MIRROR_REPLICA_MODE_KEY, NUL_REPLACEMENT,
    REPLICA_MODE_READ_ONLY,
};
pub use oop_driver::{run_io_pg_driver_server, run_stdio_pg_driver_server, OopPgDriver};
pub use orm::{
    build_table_ddl, pg_col_type, pg_default_literal, pg_physical_col_name, quote_col_ident,
    sql_val_to_pg, TableScope, ESCAPED_SCOPE_COLUMN,
};
pub use schema::{
    advisory_lock_key, build_migrations, is_core_table, migration_statements, qualify_table,
    quote_ident, run_migrations, validate_dynamic_table_name, validate_pg_schema, Migration,
    CORE_TABLES, POSTGRES_SCHEMA_VERSION,
};
pub use server::{
    run_io_postgres_store_server, run_plugin_io_with_config_and_env, run_plugin_io_with_env,
    run_stdio_postgres_store_server, run_stdio_postgres_store_server_with_options,
    PostgresBackendFactory, PostgresStoreOpener, PostgresStoreOptions, PLUGIN_CMD, PLUGIN_NAME,
    PLUGIN_VERSION, RPC_VERSION, STORE_BACKEND_POSTGRES, STORE_DEFAULT_ID,
};
#[cfg(feature = "postgres-client")]
pub use tokio_driver::{build_pg_client_config, TokioPostgresDriver};

/// `true` when compiled with the live `tokio-postgres` + `rustls` driver feature.
pub const HAS_POSTGRES_CLIENT: bool = cfg!(feature = "postgres-client");

/// Embedded `packages/postgres_store/plugin.toml` manifest for in-process builtin registration.
pub const POSTGRES_STORE_PLUGIN_TOML: &str = include_str!("../plugin.toml");
