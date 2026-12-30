//! `clap` CLI surface for `imp state` (`seed`, `mirror`, `migrate`, `backup`, and the passive
//! Store server), keeping `StoreArgs` / `StoreSubcommand` ABI-stable for downstream callers.

use crate::cli::{EngineOpts, OutputFormat};
use crate::store_cli::StoreSeedArgs;
use crate::store_server::{debug_env_var_name, StoreArgs, StoreServerCliOpts};
use clap::{Args, Subcommand, ValueEnum};
use impromptu_postgres_store::migrate::{
    MigrateRollbackMode, SecretsMode, DEFAULT_DRAIN_TIMEOUT_SECS, DEFAULT_MAX_PREFLIGHT_LAG_EVENTS,
    DEFAULT_MIRROR_POLL_MS,
};
use impromptu_postgres_store::{redact_endpoint_uri, BackupPostgresArgs, DEFAULT_MIRROR_BATCH_SIZE};
use impromptu_store::redact_store_uri;
use std::fmt;
use std::path::{Path, PathBuf};

/// CLI arguments for `imp state` (`EngineCommand::State`).
#[derive(Args, Clone, Default, PartialEq, Eq)]
pub struct StateArgs {
    /// Unix domain socket path for the `core::rpc` server (serves stdio NDJSON when both `--listen` and `--http` are omitted).
    #[arg(long)]
    pub listen: Option<PathBuf>,
    /// Socket address (`host:port`) for the passive HTTP/SSE Store server (mutually exclusive with `--listen`).
    #[arg(long, value_name = "ADDR")]
    pub http: Option<String>,
    /// Store backend to serve: `sqlite` (default), `memory`, `postgres`, or a registered/OOP plugin backend.
    #[arg(long)]
    pub backend: Option<String>,
    /// Backend connection URL without an embedded password (use `IMP_POSTGRES_URL`, `IMP_DATABASE_URL`, or `--database-url-file` for credentials).
    #[arg(long)]
    pub database_url: Option<String>,
    /// Path to a file containing the backend connection URL (keeps credentials out of `argv`).
    #[arg(long = "database-url-file", value_name = "PATH")]
    pub database_url_file: Option<PathBuf>,
    /// Optional default multi-tenant scope for scope-capable backends such as `postgres` (defaults to `default`).
    #[arg(long)]
    pub scope: Option<String>,
    /// Environment variable name holding a single Bearer token for `--http` (bound to `--principal`, default `human:owner`).
    #[arg(long = "auth-token-env", value_name = "VAR")]
    pub auth_token_env: Option<String>,
    /// Path to a TOML or JSON auth config file (`[hmac]` and/or `[[tokens]]`) for `--http`.
    #[arg(long = "auth-config", value_name = "PATH")]
    pub auth_config: Option<PathBuf>,
    /// Allowed Bearer-only CORS origin (`scheme://host[:port]`) for `--http` (repeatable; wildcards rejected).
    #[arg(long = "cors-origin", value_name = "ORIGIN")]
    pub cors_origins: Vec<String>,
    /// Optional subcommand (`seed`, `mirror`, `migrate`, `backup`) instead of running the Store server.
    #[command(subcommand)]
    pub command: Option<StateSubcommand>,
}

impl fmt::Debug for StateArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateArgs")
            .field("listen", &self.listen)
            .field("http", &self.http)
            .field("backend", &self.backend)
            .field("database_url", &self.database_url.as_deref().map(redact_store_uri))
            .field("database_url_file", &self.database_url_file)
            .field("scope", &self.scope)
            .field("auth_token_env", &self.auth_token_env.as_deref().map(debug_env_var_name))
            .field("auth_config", &self.auth_config)
            .field("cors_origins", &self.cors_origins)
            .field("command", &self.command)
            .finish()
    }
}

impl StateArgs {
    /// Returns `true` if any server-only flag was supplied alongside a subcommand.
    pub fn has_server_flags(&self) -> bool {
        self.listen.is_some()
            || self.http.is_some()
            || self.auth_token_env.is_some()
            || self.auth_config.is_some()
            || !self.cors_origins.is_empty()
    }

    /// Converts the server-flag subset into [`StoreArgs`] for shared `seed` dispatch.
    pub fn to_store_args(&self) -> StoreArgs {
        StoreArgs {
            listen: self.listen.clone(),
            http: self.http.clone(),
            backend: self.backend.clone(),
            database_url: self.database_url.clone(),
            database_url_file: self.database_url_file.clone(),
            scope: self.scope.clone(),
            auth_token_env: self.auth_token_env.clone(),
            auth_config: self.auth_config.clone(),
            cors_origins: self.cors_origins.clone(),
            command: None,
        }
    }

    /// Borrows these CLI arguments together with shared top-level [`EngineOpts`].
    pub fn as_cli_opts<'a>(&'a self, engine: &'a EngineOpts) -> StoreServerCliOpts<'a> {
        StoreServerCliOpts {
            listen: self.listen.as_deref(),
            http: self.http.as_deref(),
            backend: self.backend.as_deref(),
            database_url: self.database_url.as_deref(),
            database_url_file: self.database_url_file.as_deref(),
            scope: self.scope.as_deref(),
            store_path: engine.store.as_deref(),
            config_path: engine.config.as_deref(),
            principal: engine.principal.as_deref(),
            auth_token_env: self.auth_token_env.as_deref(),
            auth_config: self.auth_config.as_deref(),
            cors_origins: &self.cors_origins,
            output_format: engine.output_format,
        }
    }

    /// Borrows these CLI arguments with only an optional config path and output format.
    pub fn as_cli_opts_with_config<'a>(
        &'a self,
        config_path: Option<&'a Path>,
        output_format: OutputFormat,
    ) -> StoreServerCliOpts<'a> {
        StoreServerCliOpts {
            listen: self.listen.as_deref(),
            http: self.http.as_deref(),
            backend: self.backend.as_deref(),
            database_url: self.database_url.as_deref(),
            database_url_file: self.database_url_file.as_deref(),
            scope: self.scope.as_deref(),
            store_path: None,
            config_path,
            principal: None,
            auth_token_env: self.auth_token_env.as_deref(),
            auth_config: self.auth_config.as_deref(),
            cors_origins: &self.cors_origins,
            output_format,
        }
    }
}

/// Subcommands under `imp state` (with `imp store {mirror,migrate,backup}` compatibility alias).
#[derive(Subcommand, Debug, Clone, PartialEq, Eq)]
pub enum StateSubcommand {
    /// Idempotently seed declarative `policy:*` nodes into a pure Store database.
    Seed(Box<StoreSeedArgs>),
    /// Stream an idempotent snapshot + live `seq` delta mirror, inspect status, or stop a mirror.
    Mirror(Box<StateMirrorArgs>),
    /// Execute an atomic 8-step state cutover (`--cutover`) or 1-command rollback (`--rollback`).
    Migrate(Box<StateMigrateArgs>),
    /// Run a verified in-process PostgreSQL (`pg_dump`) or WAL-safe SQLite (`store.db.bak`) backup.
    Backup(Box<StateBackupArgs>),
    /// Manage Store Scopes, epochs, tokens, and policy slices.
    Scope(Box<crate::cli::ScopeArgs>),
}

/// CLI arguments for `imp state mirror` (`specs/cloud.md` §5.2).
#[derive(Args, Clone, PartialEq, Eq)]
pub struct StateMirrorArgs {
    /// Password-free source URI (`sqlite://<path>`, bare path, `postgres://...`, or `https://...`).
    #[arg(long, value_name = "SRC_URI")]
    pub from: Option<String>,
    /// Password-free target URI (`sqlite://<path>`, bare path, `postgres://...`, or `https://...`).
    #[arg(long, value_name = "DST_URI")]
    pub to: Option<String>,
    /// Strict `0600`/`0400` env file holding source credentials (`IMP_MIRROR_FROM_{URL,TOKEN}` or `IMP_POSTGRES_URL`).
    #[arg(long = "from-env-file", value_name = "PATH")]
    pub from_env_file: Option<PathBuf>,
    /// Strict `0600`/`0400` env file holding target credentials (`IMP_MIRROR_TO_{URL,TOKEN}` or `IMP_POSTGRES_URL`).
    #[arg(long = "to-env-file", value_name = "PATH")]
    pub to_env_file: Option<PathBuf>,
    /// Optional multi-tenant PostgreSQL scope (defaults to `default`).
    #[arg(long, value_name = "SCOPE")]
    pub scope: Option<String>,
    /// Optional PostgreSQL schema (defaults to `public`).
    #[arg(long, value_name = "PG_SCHEMA")]
    pub schema: Option<String>,
    /// Include `blobs/*` with per-blob SHA-256 verification (default; lossless).
    #[arg(long = "include-blobs", conflicts_with = "no_blobs")]
    pub include_blobs: bool,
    /// Omit `blobs/*` (non-lossless; hard-blocks `imp state migrate --cutover`).
    #[arg(long = "no-blobs", conflicts_with = "include_blobs")]
    pub no_blobs: bool,
    /// Scrub incidental secret patterns from mirrored records (hard-blocks `--cutover`).
    #[arg(long = "redact-secrets")]
    pub redact_secrets: bool,
    /// Cursor page / write batch size (`1..=5000`).
    #[arg(long = "batch-size", default_value_t = DEFAULT_MIRROR_BATCH_SIZE)]
    pub batch_size: usize,
    /// Run initial snapshot followed by continuous live `seq` delta tail (default).
    #[arg(long, conflicts_with = "once")]
    pub follow: bool,
    /// Run a single snapshot/delta pass and exit.
    #[arg(long, conflicts_with = "follow")]
    pub once: bool,
    /// Catch-up poll interval in milliseconds when SSE/LISTEN is idle (`100..=60000`).
    #[arg(long = "poll-ms", default_value_t = DEFAULT_MIRROR_POLL_MS)]
    pub poll_ms: u64,
    /// Mirror identifier slug (defaults to deterministic hash of `(from, to, scope)`).
    #[arg(long = "mirror-id", value_name = "SLUG")]
    pub mirror_id: Option<String>,
    /// Wipe a conflicting target scope before mirroring (OneWay; requires `--yes` or TTY confirm).
    #[arg(long = "reset-target")]
    pub reset_target: bool,
    /// Confirm OneWay `--reset-target` without prompting.
    #[arg(short = 'y', long = "yes")]
    pub yes: bool,
    /// Plan/diff without mutating the target Store or `run/mirror_state.json`.
    #[arg(long = "dry-run")]
    pub dry_run: bool,
    /// Read out-of-band `run/mirror_state.json` without bumping `source.head_seq`.
    #[arg(long, conflicts_with = "stop")]
    pub status: bool,
    /// Recompute the 7-section `imp-state-parity-v1` SHA-256 digest during `--status`.
    #[arg(long = "verify-digest", requires = "status")]
    pub verify_digest: bool,
    /// Gracefully stop a running `--follow` mirror while preserving its target watermark.
    #[arg(long, conflicts_with = "status")]
    pub stop: bool,
    /// Override state/data directory containing `run/mirror_state.json`.
    #[arg(long = "data-dir", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    /// Optional path to `impromptu-store` binary for `sqlite://` target NDJSON import.
    #[arg(long = "sqlite-store-bin", value_name = "PATH")]
    pub sqlite_store_bin: Option<PathBuf>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

impl fmt::Debug for StateMirrorArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateMirrorArgs")
            .field("from", &self.from.as_deref().map(redact_endpoint_uri))
            .field("to", &self.to.as_deref().map(redact_endpoint_uri))
            .field("from_env_file", &self.from_env_file)
            .field("to_env_file", &self.to_env_file)
            .field("scope", &self.scope)
            .field("schema", &self.schema)
            .field("no_blobs", &self.no_blobs)
            .field("redact_secrets", &self.redact_secrets)
            .field("batch_size", &self.batch_size)
            .field("once", &self.once)
            .field("poll_ms", &self.poll_ms)
            .field("mirror_id", &self.mirror_id)
            .field("reset_target", &self.reset_target)
            .field("dry_run", &self.dry_run)
            .field("status", &self.status)
            .field("verify_digest", &self.verify_digest)
            .field("stop", &self.stop)
            .field("json", &self.json)
            .finish()
    }
}

/// CLI arguments for `imp state migrate` (`specs/cloud.md` §5.4).
#[derive(Args, Clone, PartialEq, Eq)]
pub struct StateMigrateArgs {
    /// Execute the 8-step atomic cutover sequence.
    #[arg(long, conflicts_with = "rollback")]
    pub cutover: bool,
    /// Execute 1-command rollback from a cutover `manifest.json`.
    #[arg(long, conflicts_with = "cutover")]
    pub rollback: bool,
    /// Existing mirror slug (resolves `--from` / `--to` from `run/mirrors/<slug>.json`).
    #[arg(long = "mirror-id", value_name = "SLUG")]
    pub mirror_id: Option<String>,
    /// Password-free source URI.
    #[arg(long, value_name = "SRC_URI")]
    pub from: Option<String>,
    /// Password-free target URI.
    #[arg(long, value_name = "DST_URI")]
    pub to: Option<String>,
    /// Strict `0600`/`0400` env file holding source credentials.
    #[arg(long = "from-env-file", value_name = "PATH")]
    pub from_env_file: Option<PathBuf>,
    /// Strict `0600`/`0400` env file holding target credentials.
    #[arg(long = "to-env-file", value_name = "PATH")]
    pub to_env_file: Option<PathBuf>,
    /// Optional multi-tenant PostgreSQL scope.
    #[arg(long, value_name = "SCOPE")]
    pub scope: Option<String>,
    /// Optional PostgreSQL schema.
    #[arg(long, value_name = "PG_SCHEMA")]
    pub schema: Option<String>,
    /// Backup directory (`0700`; defaults to `<state_dir>/backups/cutover-<run_id>`).
    #[arg(long = "backup-dir", value_name = "PATH")]
    pub backup_dir: Option<PathBuf>,
    /// Cooperative turn-drain timeout in seconds (`5..=60`).
    #[arg(long = "drain-timeout-secs", default_value_t = DEFAULT_DRAIN_TIMEOUT_SECS)]
    pub drain_timeout_secs: u64,
    /// Maximum allowed preflight `lag_events` before entering drain (`0..=1000`).
    #[arg(long = "max-preflight-lag-events", default_value_t = DEFAULT_MAX_PREFLIGHT_LAG_EVENTS)]
    pub max_preflight_lag_events: u64,
    /// Cursor page / write batch size (`1..=5000`).
    #[arg(long = "batch-size", default_value_t = DEFAULT_MIRROR_BATCH_SIZE)]
    pub batch_size: usize,
    /// Explicit secret-migration policy (`skip` default; `transfer` requires HPKE hook).
    #[arg(long, value_enum, default_value_t = SecretsMode::Skip)]
    pub secrets: SecretsMode,
    /// Optional comma-separated subset of secret keys when `--secrets=transfer`.
    #[arg(long = "secret-keys", value_delimiter = ',', value_name = "K1,K2,...")]
    pub secret_keys: Vec<String>,
    /// Optional comma-separated provider OAuth homes (`claude,codex,agy,gemini,opencode`).
    #[arg(long = "include-provider-auth", value_delimiter = ',', value_name = "P1,P2,...")]
    pub include_provider_auth: Vec<String>,
    /// Path to cutover `manifest.json` for `--rollback` (defaults to latest active manifest).
    #[arg(long, value_name = "PATH")]
    pub manifest: Option<PathBuf>,
    /// Rollback strategy for `--rollback`.
    #[arg(long, value_enum, default_value_t = MigrateRollbackMode::Auto)]
    pub mode: MigrateRollbackMode,
    /// Optional HTTP(S) base URL for probing `GET /readyz` on a PostgreSQL backend swap.
    #[arg(long = "readyz-url", value_name = "URL")]
    pub readyz_url: Option<String>,
    /// Directory containing `pg_dump` and `pg_restore` for PostgreSQL pre-cutover snapshots.
    #[arg(long = "pg-bin-dir", value_name = "PATH")]
    pub pg_bin_dir: Option<PathBuf>,
    /// Optional path to `impromptu-store` binary for `sqlite://` target NDJSON import.
    #[arg(long = "sqlite-store-bin", value_name = "PATH")]
    pub sqlite_store_bin: Option<PathBuf>,
    /// Override state/data directory containing `run/` and `backups/`.
    #[arg(long = "data-dir", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    /// Emit `MigratePlanReport` and exit `0` with zero state changes (`--cutover` only).
    #[arg(long = "dry-run", conflicts_with = "rollback")]
    pub dry_run: bool,
    /// Confirm OneWay cutover or rollback without prompting.
    #[arg(short = 'y', long = "yes")]
    pub yes: bool,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}

impl fmt::Debug for StateMigrateArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateMigrateArgs")
            .field("cutover", &self.cutover)
            .field("rollback", &self.rollback)
            .field("mirror_id", &self.mirror_id)
            .field("from", &self.from.as_deref().map(redact_endpoint_uri))
            .field("to", &self.to.as_deref().map(redact_endpoint_uri))
            .field("from_env_file", &self.from_env_file)
            .field("to_env_file", &self.to_env_file)
            .field("backup_dir", &self.backup_dir)
            .field("drain_timeout_secs", &self.drain_timeout_secs)
            .field("max_preflight_lag_events", &self.max_preflight_lag_events)
            .field("secrets", &self.secrets)
            .field("secret_keys", &self.secret_keys)
            .field("include_provider_auth", &self.include_provider_auth)
            .field("manifest", &self.manifest)
            .field("mode", &self.mode)
            .field("readyz_url", &self.readyz_url.as_deref().map(redact_endpoint_uri))
            .field("dry_run", &self.dry_run)
            .field("yes", &self.yes)
            .field("json", &self.json)
            .finish()
    }
}

/// Backend selector for `imp state backup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum StateBackupBackend {
    Postgres,
    Sqlite,
}

/// CLI arguments for in-process `imp state backup`.
#[derive(Args, Debug, Clone, PartialEq, Eq)]
pub struct StateBackupArgs {
    /// Explicit backend to back up (`postgres` or `sqlite`; inferred from flags when omitted).
    #[arg(long, value_enum)]
    pub backend: Option<StateBackupBackend>,
    /// Local SQLite `store.db` path to snapshot as SHA-256-verified `store.db.bak`.
    #[arg(long, value_name = "PATH")]
    pub source: Option<PathBuf>,
    /// PostgreSQL `pg_dump` backup options (`--env-file`, `--pg-bin-dir`, `--out-dir`, `--keep`, `--dry-run`, `--expected-schema`).
    #[command(flatten)]
    pub postgres: BackupPostgresArgs,
    /// Override state/data directory for default backup/store paths.
    #[arg(long = "data-dir", value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    /// Emit machine-readable JSON output.
    #[arg(long)]
    pub json: bool,
}
