# `postgres_store` (`impromptu_postgres_store`)

Pure-Rust PostgreSQL `StoreBackend` plugin and `core::rpc` server
(`impromptu-postgres-store`) built strictly atop `impromptu_core`
(`impromptu_core::state`; zero `rusqlite` and zero normal `impromptu_store`
dependency; `impromptu_store` is dev-only for conformance tests). Implements
the canonical `[contracts] store = 1` surface alongside the zero-config
SQLite/memory reference implementations; follow
`packages/store/skills/store/SKILL.md` when changing backend semantics or public
APIs.

## Features

- **Idempotent DDL migrations (`src/schema.rs`):** Advisory-locked creation of
  `store_migrations`, `store_meta`, `nodes` (with partial `GIN` indexes on
  `tags` and `body`), `node_tag_index`, `edges` (with partial typed-edge
  index), `events`, `blobs`, `store_tables`, and `op_dedupe` (including
  additive migration `0002_op_dedupe_lease_expires_at_ms`), plus dynamic
  native-typed `TableSpec` tables (`src/orm.rs`).
- **Atomic transactional CAS & monotonic `events.seq` (`src/backend.rs`,
  `src/op_dedupe.rs`):**
  Single-transaction `commit` / `commit_with_meta` enforcing
  `Precondition::{NodeVersion, EdgeExists, TableVersion}` with atomic
  `UPDATE ... WHERE ... AND version = $expected RETURNING version`, per-scope
  monotonic `events.seq`, idempotent `client_op_id` deduplication, server-clock
  leased two-phase operations (`store/renew_op`),
  `advance_after_cursor_fenced`, `blobs` `file_action`, native indexed
  `RepeatableRead`
  `query_tagged_page` and `query_incoming_tree` (`src/queries.rs`, using
  `idx_node_tag_index_feed` / `idx_edges_incoming_chrono` with `COLLATE "C"`
  tie-breaks and bounded `LATERAL` BFS), DDL-free O(1) `table_revs`
  (`store/table_revs`, persisted under `store_meta` `table_rev:<table>` and read
  via a single autocommit `store_tables LEFT JOIN store_meta` query), and full
  `GraphSchemaRegistry` + `ProtectedWrites` compatibility.
- **Live `LISTEN/NOTIFY` push & pooler safety (`src/listen.rs`,
  `src/tokio_driver.rs`):** Same-transaction `{ scope, seq }` `pg_notify`
  (strictly `< 8,000` bytes, including from transaction-pooled writers) paired
  with one multiplexed listener connection (or `direct_url`) per effective
  `(endpoint/db/credentials/options/TLS, notify_channel)` across
  `PostgresBackend::with_scope` and `PostgresStoreOpener` (dispatched by
  `scope`, kept alive until the last attached scope drops or cancels),
  exponential-backoff reconnect with subscriber-gated catch-up polling during
  backoff (`250 ms` when `poll_ms` is defaulted; explicit `poll_ms` including
  `0` honored), immediate post-reconnect sequence catch-up,
  `events_floor_seq` compaction-gap wakeups, and single-`Sync`
  unnamed-statement execution
  (`query_typed` / `query_typed_raw`, zero named `PREPARE`) when
  `statement_cache_capacity = 0` for scale-to-zero and pooled deployments (Neon,
  Supabase Session/Transaction
  Pooler, PgBouncer, self-hosted). Pure-Rust `rustls` TLS enforces full CA +
  server-hostname verification (`verify-full` fail-closed semantics) for
  `sslmode=require`, `verify-ca`, and `verify-full`.
- **CLI & config wiring (`src/server.rs`):** Serve via
  `IMP_POSTGRES_URL="postgres://..." imp state --backend postgres` (prefer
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
  `postgres-client` to a Cargo-built out-of-process binary.
  `PostgresStoreOpener` implements
  `impromptu_core::state::StoreServerBackendOpener` (zero normal
  `impromptu_store` dependency); hosts needing an authoritative `StoreInitFn`
  wrap it in `impromptu_store::BackendStoreServerOpener`.
- **ORM parity & credential hygiene (`src/orm.rs`, `src/config.rs`):** Logical
  ORM columns named `scope` map transparently to `"__imp_col_scope"` so they
  never collide with the physical tenant partition column `"scope"`. URI
  passwords (userinfo, `?password=`, and credentialed `?direct_url=`) are
  redacted to `<redacted>` across `Debug`/`Display`, errors, diagnostics,
  discovery JSON, and UI responses. `direct_url` inherits `sslmode`,
  `sslrootcert`, `channel_binding`, `connect_timeout`, `keepalives_idle`, and
  `application_name` when omitted (without forcing TLS onto Unix sockets).
- **Streaming read-only export & mirror (`src/export.rs`, `src/mirror.rs`,
  `src/mirror_tables.rs`):** `PostgresBackend::export` serves bounded,
  cursor-paginated `store/export` (`METHOD_STORE_EXPORT`) pages with
  `RepeatableRead` manifests, `COLLATE "C"` binary keyset ordering, deleted node
  tombstones, `affinity_inferred` flags, and `blobs/` metadata for backups and
  reverse mirrors when PostgreSQL is primary.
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

- **Primary cutover, reverse rollback & pooled driver bridge
  (`src/cutover.rs`, `src/oop_driver.rs`):** `impromptu-postgres-store cutover`
  runs an atomic, fail-closed SQLite -> PostgreSQL primary switch with
  automatic rollback to the untouched SQLite store on any failure.
  `impromptu-postgres-store rollback` rolls back in one command via lossless
  `--mode reverse` (`export-ndjson` piped into `impromptu-store import-ndjson`)
  or SHA-256-verified `--mode snapshot`. Hosts compiled without
  `postgres-client` can serve a shared Unix-socket `PostgresBackend` (keeping
  `StoreHooks`, `StoreInitFn`, and store-scoped plugins authoritative in one
  process) over a single parent-bound `impromptu-postgres-store driver` child,
  routing clients with `IMP_STORE_SOCKET` + `IMP_STORE_SOCKET_BACKEND=postgres`
  and a password-redacted `IMP_STORE_TARGET` rehydrated only for an exact match
  against the server's configured default target.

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

## Bootstrap, Mirror & Launch Helper (`scripts/postgres_store_ctl.sh`)

`packages/postgres_store/scripts/postgres_store_ctl.sh` is an idempotent,
100% OSS-pure helper that works identically against an arbitrary remote
`postgres://` endpoint (self-hosted TLS + `sslrootcert`, Cloud SQL/RDS, or
pooled Neon/Supabase/PgBouncer with `IMP_POSTGRES_DIRECT_URL` and
`--stmt-cache 0`) or an optional rootless local user-space PostgreSQL cluster
(`init --init-local`). Credentials never enter `argv` or `config.toml`; they
live solely in `IMP_POSTGRES_URL` / `IMP_POSTGRES_DIRECT_URL` and a `0600`
env file. Each instance runs with isolated `XDG_STATE_HOME`, `IMP_STATE_DIR`,
`IMP_CONFIG_PATH`, and `0700` `[ui].auth_dir`, and `init --init-local` embeds
`sslmode` and `sslrootcert` in `IMP_POSTGRES_URL` (rather than pinning them in
`config.toml`) so `switch-endpoint` works against any remote endpoint with zero
config edits.

```bash
# 1a. Arbitrary remote or pooled endpoint (zero local Postgres install)
export IMP_POSTGRES_URL=\
"postgres://app:SECRET@db.example.com:6543/impromptu?sslmode=verify-full"
export IMP_POSTGRES_DIRECT_URL=\
"postgres://app:SECRET@db-direct.example.com:5432/impromptu?sslmode=verify-full"
./packages/postgres_store/scripts/postgres_store_ctl.sh init \
  --state-dir ~/.local/state/impromptu/postgres-remote \
  --schema impromptu --scope default --stmt-cache 0 --ui-port 7703

# 1b. Or provision an isolated rootless local TLS+SCRAM PostgreSQL cluster
./packages/postgres_store/scripts/postgres_store_ctl.sh init --init-local \
  --state-dir ~/.local/state/impromptu/postgres-local \
  --pg-port 55432 --schema impromptu --scope default --ui-port 7703

# 2. Mirror an existing SQLite store strictly read-only (full or incremental)
./packages/postgres_store/scripts/postgres_store_ctl.sh mirror \
  --state-dir ~/.local/state/impromptu/postgres-local \
  --source-store ~/.local/state/impromptu/store.db --json

# 3. Launch / inspect / stop an isolated instance (automation fenced off)
./packages/postgres_store/scripts/postgres_store_ctl.sh start \
  --state-dir ~/.local/state/impromptu/postgres-local --ui-port 7703
./packages/postgres_store/scripts/postgres_store_ctl.sh status \
  --state-dir ~/.local/state/impromptu/postgres-local
./packages/postgres_store/scripts/postgres_store_ctl.sh stop \
  --state-dir ~/.local/state/impromptu/postgres-local --stop-pg

# 4. Switch to any other PostgreSQL endpoint without editing config.toml
export IMP_POSTGRES_URL=\
"postgres://app:NEW_SECRET@other-host:5432/other_db?sslmode=require&schema=alt"
./packages/postgres_store/scripts/postgres_store_ctl.sh switch-endpoint \
  --state-dir ~/.local/state/impromptu/postgres-local --restart
```

## Primary Cutover & One-Command Rollback Runbook

`impromptu-postgres-store cutover` and `rollback` (also forwarded by
`scripts/postgres_store_ctl.sh cutover|rollback`) work identically with a local
managed `systemd --user` PostgreSQL unit (`--pg-unit`) and any arbitrary
external `postgres://` endpoint (omit `--pg-unit`). Credentials are read
strictly from a regular, non-symlink `0600` (or `0400`) env file formatted as
systemd-compatible `KEY='value'` lines (no `export` prefix; never placed in
`argv`, `config.toml`, `manifest.json`, or logs).

### Cutover sequence (fail-closed)

1. Validate `0600` `--env-file` (`IMP_POSTGRES_URL`, optional
   `IMP_POSTGRES_DIRECT_URL`, `IMP_POSTGRES_STORE_BIN`, `IMP_POSTGRES_SCHEMA`,
   `IMP_POSTGRES_SCOPE`), reject embedded URI/DSN passwords in `--config`, and
   refuse to overwrite an existing `<backup-dir>/manifest.json`.
2. Optionally start and check `--pg-unit` (`systemctl --user`), run
   `--quiesce-cmd` (for example, pause dispatch and drain active turns), stop
   the service (`--service-unit` or `--stop-cmd`, or `--offline`), and confirm
   the SQLite shared socket stops accepting connections.
3. Create `0700` `<backup-dir>` with `config.toml.bak`, a WAL-safe
   `store.db.bak` (`impromptu-store backup`), `blobs.bak/` (rejecting symlinks),
   and a secret-free `manifest.json` recording SHA-256 digests and `head_seq`.
4. Run the final incremental `mirror --include-blobs --json` against a staged
   `config.toml.candidate`, asserting `parity_ok = true`,
   `include_blobs = true`, exact `head_seq` / `events_floor_seq` /
   `after_cursor` equality across backup, source, and target, matching blob
   counts, and every ORM table `in_parity = true`.
5. Atomically switch `--config` to `[store] backend = "postgres"` (dropping
   stale local `[store].path` and any `--strip-store-path-section` local
   `store_path` keys, preserving comments) and freeze `store.db` to `0400`
   (unless `--no-freeze-sqlite`) to block split-brain writes.
6. Start the service and run `--smoke-cmd` (required unless `--offline`). On any
   failure after stop, `cutover` automatically stops a started candidate,
   unfreezes `store.db`, restores SHA-256-verified `config.toml.bak`, restarts
   the service on the untouched SQLite store, and exits non-zero.

```bash
# 0. Prepare a strict 0600 env file (systemd EnvironmentFile= compatible)
umask 077
cat > ~/.config/impromptu/postgres.env <<'EOF'
IMP_POSTGRES_URL='postgres://imp:CHANGE_ME@db.example.com:5432/app'
# Optional for transaction poolers or driverless host binaries:
# IMP_POSTGRES_DIRECT_URL='postgres://imp:CHANGE_ME@direct.example.com:5432/app'
# IMP_POSTGRES_STORE_BIN='/path/to/impromptu-postgres-store'
EOF
chmod 0600 ~/.config/impromptu/postgres.env

# 1. Optional online pre-sync to shrink the quiesced cutover window
./packages/postgres_store/scripts/postgres_store_ctl.sh mirror \
  --state-dir ~/.local/state/impromptu/pg-stage \
  --env-file ~/.config/impromptu/postgres.env \
  --source-store ~/.local/state/impromptu/store.db \
  --include-blobs --json

# 2. Atomic cutover (add --pg-unit <unit> for local systemd --user PostgreSQL;
#    replace --service-unit with --stop-cmd/--start-cmd or --offline as needed;
#    wrap in `systemd-run --user` when cutting over from inside the service)
BK="$HOME/.local/state/impromptu/backups/pg-cutover-$(date -u +%Y%m%dT%H%M%SZ)"
./packages/postgres_store/scripts/postgres_store_ctl.sh cutover \
  --source-store ~/.local/state/impromptu/store.db \
  --config ~/.config/impromptu/config.toml \
  --env-file ~/.config/impromptu/postgres.env \
  --backup-dir "${BK}" \
  --schema impromptu --scope default \
  --service-unit impromptu.service \
  --smoke-cmd "curl -sf http://127.0.0.1:7700/readyz" \
  --json

# 3a. One-command lossless rollback (default: exports post-cutover PostgreSQL
#     state + blobs via store/export NDJSON into a verified SQLite DB)
./packages/postgres_store/scripts/postgres_store_ctl.sh rollback \
  --backup-dir "${BK}" \
  --mode reverse \
  --service-unit impromptu.service \
  --smoke-cmd "curl -sf http://127.0.0.1:7700/readyz" \
  --json

# 3b. Or restore the exact pre-cutover SQLite snapshot (works if PG is down)
./packages/postgres_store/scripts/postgres_store_ctl.sh rollback \
  --backup-dir "${BK}" \
  --mode snapshot \
  --service-unit impromptu.service \
  --json
```

Both rollback modes stage and verify the replacement database before swapping,
archive the prior `store.db{,-wal,-shm}` and `blobs/` under
`<backup-dir>/pre-rollback.<stamp>/`, never delete `store.db.bak`, and restart
the previous service if staging fails before the swap.

## Verification

Run the standalone plugin verifier:

```bash
./packages/postgres_store/verifiers/verify.sh
```

Set `IMP_TEST_POSTGRES_URL` to additionally execute the live PostgreSQL parity
and shared `impromptu_store::conformance` suite (`tests/conformance_test.rs`)
against a running PostgreSQL instance.
