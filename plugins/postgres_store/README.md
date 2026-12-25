# `postgres_store` (`impromptu_postgres_store`)

Pure-Rust PostgreSQL `StoreBackend` plugin and `core::rpc` server
(`impromptu-postgres-store`) built strictly atop `impromptu_store`
(`default = []`, zero `rusqlite` dependency) and `impromptu_core`.

## Features

- **Idempotent DDL migrations (`src/schema.rs`):** Advisory-locked creation of
  `store_migrations`, `store_meta`, `nodes` (with partial `GIN` indexes on
  `tags` and `body`), `node_tag_index`, `edges` (with partial typed-edge
  index), `events`, `blobs`, `store_tables`, and `op_dedupe`, plus dynamic
  native-typed `TableSpec` tables (`src/orm.rs`).
- **Atomic transactional CAS & monotonic `events.seq` (`src/backend.rs`):**
  Single-transaction `commit` / `commit_with_meta` enforcing
  `Precondition::{NodeVersion, EdgeExists, TableVersion}` with atomic
  `UPDATE ... WHERE ... AND version = $expected RETURNING version`, per-scope
  monotonic `events.seq`, idempotent `client_op_id` deduplication, two-phase
  operation leasing, `blobs` `file_action`, and full `GraphSchemaRegistry` +
  `ProtectedWrites` compatibility.
- **Live `LISTEN/NOTIFY` push & pooler safety (`src/listen.rs`,
  `src/tokio_driver.rs`):** Same-transaction `pg_notify` (including from
  transaction-pooled writers) paired with a dedicated listener connection (or
  `direct_url`), exponential-backoff reconnect, immediate post-reconnect
  sequence catch-up, and single-`Sync` unnamed-statement execution
  (`query_typed` / `query_typed_raw`, zero named `PREPARE`) when
  `statement_cache_capacity = 0` for scale-to-zero and pooled deployments (Neon,
  Supabase Session/Transaction
  Pooler, PgBouncer, self-hosted). Pure-Rust `rustls` TLS enforces full CA +
  server-hostname verification (`verify-full` fail-closed semantics) for
  `sslmode=require`, `verify-ca`, and `verify-full`.
- **CLI & config wiring (`src/server.rs`):** Serve via
  `IMP_POSTGRES_URL="postgres://..." imp store --backend postgres` (prefer
  `IMP_POSTGRES_URL` over `--database-url` when the URI contains a password so
  credentials stay out of process `argv`), `impromptu-postgres-store --config`,
  or configure `[store] backend = "postgres"` (or `"postgres_store"`) with
  `[store.postgres]` (`target` / `database` / `uri`, `direct_url`, `scope`,
  `schema`, `sslmode`, `sslrootcert`, `channel_binding`,
  `statement_cache_capacity`, `max_connections`, `listen`, `poll_ms`,
  `connect_timeout_ms`, `notify_channel`, `application_name`). Running
  `impromptu-postgres-store` with no subcommand (or `--config <path>`) serves
  `store` v1 stdio NDJSON; set `IMP_POSTGRES_STORE_BIN` or
  `[plugins.postgres_store].cmd` to route hosts compiled without
  `postgres-client` to a Cargo-built out-of-process binary. Server entrypoints
  also accept an optional authoritative `StoreInitFn` via
  `PostgresStoreOptions::with_store_initializer`,
  `run_plugin_io_with_config_env_and_init`, and
  `run_unix_postgres_store_server_with_init`.
- **ORM parity & credential hygiene (`src/orm.rs`, `src/config.rs`):** Logical
  ORM columns named `scope` map transparently to `"__imp_col_scope"` so they
  never collide with the physical tenant partition column `"scope"`. URI
  passwords (userinfo, `?password=`, and credentialed `?direct_url=`) are
  redacted to `<redacted>` across `Debug`/`Display`, errors, diagnostics,
  discovery JSON, and UI responses. `direct_url` inherits `sslmode`,
  `sslrootcert`, `channel_binding`, `connect_timeout`, `keepalives_idle`, and
  `application_name` when omitted (without forcing TLS onto Unix sockets).
- **Streaming read-only mirror (`src/mirror.rs`, `src/mirror_tables.rs`):**
  `impromptu-postgres-store mirror` streams an existing SQLite store strictly
  read-only (`SQLITE_OPEN_READ_ONLY` via an isolated `impromptu-store`
  `store/export` RPC peer, keeping this crate free of `rusqlite`/C deps) in
  bounded cursor pages into PostgreSQL 14+. It preserves active and deleted
  `nodes`, `node_tag_index` (`source`, `created_at`), `edges`, compacted
  `events` (`events_floor_seq`, `head_seq`, `after_cursor`, so the next commit
  allocates `head_seq + 1`), all discovered non-builtin ORM tables (including
  lossless `Int -> Bool` and `Text -> Json` refinement for legacy
  affinity-inferred SQLite tables), and optional `blobs/`. It stores isolated
  watermarks under `store_meta.scope = "__mirror__:<scope>"`, fences
  `--redact-secrets` mode changes with a full resync, replaces
  PostgreSQL-rejected `\u0000` codepoints with `U+FFFD` (reported in
  `nul_sanitized`), rejects embedded passwords in `--target` / `--direct-url`
  `argv`, and exits non-zero whenever `parity_ok` is `false`.

## Endpoint Examples

Keep passwords out of `config.toml` and process `argv` by exporting
`IMP_POSTGRES_URL` (and `IMP_POSTGRES_DIRECT_URL` when pooled):

```toml
# Local TCP or Unix socket (config.toml, zero secrets on disk)
[store]
backend = "postgres"

[store.postgres]
schema = "impromptu"
scope = "default"
```

```bash
# Local TCP (IPv4 or IPv6)
export IMP_POSTGRES_URL="postgres://imp:CHANGE_ME@127.0.0.1:5432/impromptu"
# Local Unix socket (defaults to sslmode=disable)
export IMP_POSTGRES_URL="postgresql://imp@/impromptu?host=/var/run/postgresql"

# Arbitrary remote TLS endpoint with custom CA bundle & SCRAM channel binding
export IMP_POSTGRES_URL="postgres://imp:CHANGE_ME@db.example.com:5432/app"
```

```toml
# Self-hosted TLS / Cloud SQL / RDS with custom CA
[store]
backend = "postgres"

[store.postgres]
sslmode = "verify-full"
sslrootcert = "/etc/ssl/certs/db-ca.pem"
channel_binding = "require"
connect_timeout_ms = 10000
max_connections = 10
notify_channel = "impromptu_store_events"
```

```toml
# Transaction-pooled endpoint (Neon -pooler, Supabase :6543, PgBouncer)
# Pair with IMP_POSTGRES_URL (pooler) and IMP_POSTGRES_DIRECT_URL (unpooled).
[store]
backend = "postgres"

[store.postgres]
sslmode = "require"
statement_cache_capacity = 0
listen = true
poll_ms = 5000
```

## Mirroring a SQLite Store

```bash
export IMP_POSTGRES_URL="postgres://imp:CHANGE_ME@127.0.0.1:5432/impromptu"

# Full or incremental mirror (pure JSON on stdout, bounded progress on stderr)
impromptu-postgres-store mirror \
  --source-store /path/to/store.db \
  --config /path/to/config.toml \
  --schema impromptu \
  --scope default \
  --batch-size 500 \
  --include-blobs \
  --json

# Read-only parity check (exits non-zero when parity_ok is false)
impromptu-postgres-store mirror \
  --source-store /path/to/store.db \
  --dry-run \
  --redact-secrets \
  --json
```

Passwordless `--target <URL>` and `--direct-url <URL>` flags are also accepted
(for example, Unix-socket or peer-auth URIs); URIs embedding a password fail
closed and direct callers to `IMP_POSTGRES_URL` / `IMP_POSTGRES_DIRECT_URL`.
Set `IMP_STORE_BIN` (or install `impromptu-store` on `PATH`) if the SQLite RPC
peer lives outside the default search path.

## Verification

Run the standalone plugin verifier:

```bash
./plugins/postgres_store/verifiers/verify.sh
```

Set `IMP_TEST_POSTGRES_URL` to additionally execute the live PostgreSQL parity
suite against a running PostgreSQL instance.
