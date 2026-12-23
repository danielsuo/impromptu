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
  or configure `[store] backend = "postgres_store"` with `[store.postgres]`
  (`target` / `database` / `uri`, `direct_url`, `scope`, `schema`, `sslmode`,
  `sslrootcert`, `channel_binding`, `statement_cache_capacity`,
  `max_connections`, `listen`, `poll_ms`, `connect_timeout_ms`,
  `notify_channel`, `application_name`).

## Verification

Run the standalone plugin verifier:

```bash
./plugins/postgres_store/verifiers/verify.sh
```

Set `IMP_TEST_POSTGRES_URL` to additionally execute the live PostgreSQL parity
suite against a running PostgreSQL instance.
