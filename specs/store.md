---
title: Domain-Agnostic Typed Graph Store
status: landed
summary: Typed nodes, typed edges, O(1) schema registry, and edge backfill.
updated: 2026-12-22
---

# Domain-Agnostic Typed Graph Store (`plugins/store/`)

Canonical contract for `impromptu_store`'s typed coordination graph substrate.
`plugins/store/` stays strictly domain-free (zero `core/` changes, zero
task/swarm/flywheel/service types or hardcoded domain edge names); owning
plugins define their concrete Rust node/edge types and register their schemas on
`StoreHooks` / `ProtectedWrites`.

For crate dependency boundaries, see `ARCHITECTURE.md`. For package structure,
see `plugins/store/README.md`.

--------------------------------------------------------------------------------

## 1. Canonical Kind Newtypes (`NodeKind` and `EdgeKind`)

`NodeKind` and `EdgeKind` (`plugins/store/src/orm.rs`) wrap validated canonical
ASCII identifiers:

-   **Grammar**: `^[a-z]([a-z0-9_.:-]*[a-z0-9_.])?$` (`GRAPH_KIND_PATTERN`),
    `1..=64` bytes (`MAX_GRAPH_KIND_LEN`).
-   **Rejected inputs**: empty `""`, any leading/trailing/embedded whitespace,
    uppercase characters, leading digits or punctuation, trailing `:` or `-`,
    `:::`, path/URL characters, and non-ASCII bytes.
-   **Tag fixed point**: every valid `NodeKind` satisfies
    `normalize_tag(k.as_str()) == Ok(k.to_string())`, so projecting `NodeKind`
    onto `Node.tags` is lossless and directly indexed by `node_tag_index`.
-   **Boundary enforcement**: `NodeKind` / `EdgeKind` validate on construction
    (`parse`, `new`, `FromStr`, `TryFrom`, `Deserialize`) and export constrained
    `JsonSchema`. On the commit boundary (`validate_put_edge_kind`, called from
    `validate_commit_inputs`, `ProtectedWrites`, and `Store::edge_put_kind`),
    every `CommitOp::PutEdge` with `kind: Some(...)` rejects empty, whitespace,
    and malformed kinds across in-memory, SQLite, OOP `core::rpc`
    (`store/commit`), and external `StoreBackend` implementations.
-   **Legacy read/delete safety**: `validate_edge_kind` permits `None` and `""`
    on `StoreRead::Edges`, `Precondition::EdgeExists`, and
    `CommitOp::DeleteEdge` so pre-existing databases containing `kind = ""` rows
    open, query, and backfill without error.

--------------------------------------------------------------------------------

## 2. Typed Node and Edge Traits (`TypedNode` and `TypedEdge`)

Owning plugins model domain entities and relationships with strongly typed Rust
structs and enums instead of ad-hoc JSON maps and raw strings:

-   `TypedNode: Sized + Serialize + DeserializeOwned`:
    -   `const KIND: &'static str` and `fn kind() -> Result<NodeKind, String>`.
    -   `fn schema() -> NodeSchema` (typically via
        `NodeSchema::for_type::<Self>(kind)` over `schemars::JsonSchema`, plus
        optional `with_allowed_status_tags`, `with_require_status_tag`,
        `with_field_type`, and `with_deny_unknown_fields`).
    -   `fn extra_tags(&self) -> Vec<String>` to project structured state (such
        as `status:<variant>`) onto `Node.tags` alongside `Self::KIND`.
    -   `to_body` (requires a JSON object) and `from_node` (verifies
        `Self::KIND` presence in `node.tags` before deserializing `node.body`).
-   `VersionedNode<T>`: pairs decoded `data: T` with `id`, `kind`, `owner`,
    `tags`, CAS `version`, and `updated_at`.
-   `TypedEdge`:
    -   `const KIND: &'static str` and `fn kind() -> Result<EdgeKind, String>`.
    -   `fn schema() -> EdgeSchema` declaring `kind`, allowed `from_kinds` /
        `to_kinds` (`BTreeSet<NodeKind>`), and optional non-node handle targets
        `from_actor_kinds` / `to_actor_kinds`
        (`ActorHandleKind::{Human, Agent, Role}`).
-   `TypedEdgeRecord<E>`: validated `(src, dst: Handle, kind: EdgeKind,
    created_at)` view checked against `E::KIND`.
-   `Store` client helpers (`plugins/store/src/store.rs`):
    -   `put_typed<T>`, `put_typed_cas<T>`, `get_typed<T>`, `query_typed<T>`.
    -   `link_typed<E>`, `unlink_typed<E>`, `edges_typed<E>`, `edge_put_typed`.

--------------------------------------------------------------------------------

## 3. O(1) `GraphSchemaRegistry` Inside `ProtectedWrites`

`GraphSchemaRegistry` validates registered `NodeSchema`s (delegating recursive
`json_schema` `properties`, `required`, `additionalProperties` booleans and
subschemas, `items` / `prefixItems` / `minItems` / `maxItems`, `allOf` / `anyOf`
/ `oneOf`, local `$ref` / `$defs` / `definitions`, `type`, `enum`, `const`, and
numeric bounds to `core::rpc`, plus `minLength` / `maxLength` and `not`) and
`EdgeSchema`s into `HashMap<String, _>` tables at registration time:

-   **Registration**: plugins register via `GraphSchemaProvider`,
    `StoreHooks::{register_typed_node, register_typed_edge,
    register_node_schema, register_edge_schema, register_graph_schemas}`
    (mirrored on `Store`), or `ProtectedWrites::with_schema_registry`.
    Re-registering an identical schema is idempotent; conflicting definitions
    fail closed. Calling registration when `ProtectedWrites` is disabled or
    hooks are detached returns an error.
-   **Zero extra pre-commit hooks**: enforcement executes inside the existing
    `ProtectedWrites` hook (`store.commit.before`, priority `-100`) using a
    single per-commit `Arc<GraphSchemaRegistry>` snapshot—zero new hooks, zero
    locks held across `.await`, zero subprocesses or external I/O, and automatic
    read-recorded `Precondition::NodeVersion` CAS guards on referenced edge
    endpoints.
-   **Atomic batch semantics**: `PutNode`, `PatchNode`, `AddTags`, `RemoveTags`,
    `DeleteNode`, `PutEdge`, and `DeleteEdge` validate against final intra-batch
    state, so atomic status swaps (`[RemoveTags, AddTags]`) and same-commit
    node-plus-edge creation succeed while registered-kind stripping/swapping,
    ambiguous multi-kind nodes, duplicate/disallowed `status:*` tags, malformed
    payloads, and wrong `from_kind -> to_kind` or deleted-endpoint edges fail
    with `CommitError::Validation` across all callers (`store`, `human:*`,
    `agent:*`).
-   **Built-in state KV exemption**: internal `state:<actor>:<key>` and
    `state:store:<key>` rows carrying sole tag `state` remain valid under strict
    enforcement (unless a `"state"` `NodeSchema` is explicitly registered),
    while non-`state:` IDs cannot bypass strict checks with `tags: ["state"]`.

### Migration-Safe vs Strict Enforcement Modes

1.  **Default migration-safe mode** (`enforce_registered_schemas: false`,
    `require_non_empty_edge_kinds: false`):
    -   Explicit empty/malformed `PutEdge { kind: Some(...) }` and
        `edge_put_kind(..., "")` are always rejected.
    -   Any node or edge matching a registered schema is validated in O(1).
    -   Unregistered node/edge kinds and legacy `edge_put` (`kind: None`) remain
        allowed until owning plugins finish registering schemas.
2.  **Non-empty edge gate** (`set_require_non_empty_edge_kinds(true)`):
    -   additionally rejects omitted `PutEdge { kind: None }` / `edge_put`.
3.  **Full strict mode** (`set_enforce_registered_schemas(true)` or
    `GraphSchemaRegistry::strict()`):
    -   requires every written node to carry exactly one registered `NodeKind`
        and satisfy its `NodeSchema`, and requires every written edge to carry a
        non-empty registered `EdgeKind` whose endpoints satisfy its
        `EdgeSchema`.

--------------------------------------------------------------------------------

## 4. Idempotent Legacy Edge Migration (`backfill_typed_edges`)

`Store::backfill_typed_edges` (and `impromptu_store::backfill_typed_edges`)
upgrades pre-existing `kind = ""` and deprecated alias edges using an ordered,
caller-supplied `&[EdgeBackfillRule]` slice:

-   Each `EdgeBackfillRule` matches `from_kind` (including `""`), optionally
    filtered by `from_node_kinds`, `to_node_kinds`, and/or `to_actor_kinds`, and
    targets a validated `EdgeKind` (`to_kind`). First matching rule wins;
    chained rule sets where `from_kind` overlaps any `to_kind` are rejected so
    every backfill completes in one idempotent pass.
-   Rewrites run in bounded 128-edge chunks with `Precondition::EdgeExists` and
    paired `DeleteEdge(old)` + `PutEdge(to_kind)` in the same atomic commit. If
    `(src, dst, to_kind)` already exists (in storage or produced earlier in the
    same pass), the legacy duplicate is removed without re-inserting and counted
    in `EdgeBackfillReport.deduplicated`.
-   Re-running `backfill_typed_edges` with the same rules is a no-op (`migrated
    == 0`, `deduplicated == 0`, zero commits emitted), and backfill works even
    while `enforce_registered_schemas` is already enabled provided each target
    `EdgeKind` is registered.

--------------------------------------------------------------------------------

## 5. SQLite WAL Reader Pool & Connection PRAGMAs (`features = ["sqlite"]`)

`impromptu_store` keeps `default = []` strictly zero-`rusqlite`. When built with
the opt-in `sqlite` feature (`plugins/store/src/{sqlite,sqlite_util}.rs`):

-   **Bounded read-only pool + serialized writer**: File-backed WAL stores pair
    one serialized read-write connection (`commit`, `ensure_table`,
    `drop_table`, `prune_events`, `advance_after_cursor`, `op_dedupe`
    mutations, `compact`, and schema migrations) with a lazy bounded pool of
    `4..=8` (`SQLITE_READ_POOL_MIN_SIZE..=SQLITE_READ_POOL_MAX_SIZE`, sized
    from host parallelism via `sqlite_read_pool_size`) `SQLITE_OPEN_READ_ONLY`
    + `PRAGMA query_only = ON` connections serving all read-only `Store` and
    `core::rpc` queries (`StoreRead::*` including repeatable-read
    `StoreRead::Snapshot`, tag queries, `active_nodes_page`,
    `query_tagged_page`, `query_incoming_tree`, `try_read_table_spec`,
    `after_cursor`, `op_status`, `lookup_commit_dedupe`, `compact` dry-runs,
    and `store/watch` catch-up).
-   **Tuned PRAGMAs**: Connections apply `busy_timeout = 5000`,
    `journal_mode = WAL` (file-backed writer), `synchronous = NORMAL` (writer),
    `cache_size = -64000` (64 MiB), `mmap_size = 268435456` (256 MiB,
    file-backed stores), and `temp_store = MEMORY`, wrapped in bounded
    `SQLITE_BUSY` / `SQLITE_LOCKED` retry with jittered backoff.
-   **Consistency, fallback & lifecycle**: Pooled readers return in autocommit
    mode after every query so commits are immediately visible to subsequent
    reads and idle connections never pin WAL checkpoints. `:memory:`, in-memory
    URIs, `immutable=1` URIs, and non-WAL rollback-journal stores skip reader
    pooling automatically. `SqliteBackend::open_read_only` and `mode=ro` URIs
    reject writes without creating files or running DDL, schema DDL flushes
    reader prepared-statement caches, `compact` drains pooled readers before
    `VACUUM` + `wal_checkpoint(TRUNCATE)`, and dropping or closing a store (and
    any attached siblings) stops the WAL watcher and closes all pooled reader
    file descriptors before the primary connection.
-   **Inline `node.put` payloads & batched UI reads**: `node.put` `StoreEvent`
    payloads inline node `body` JSON up to `16 KiB` and set
    `body_omitted: true` above that cap so SSE subscribers apply typical
    commits with zero follow-up `Node` fetches and coalesce any omitted-body or
    concurrent entity/scoped-edge reads into repeatable-read
    `StoreRead::Snapshot` batches (enforced alongside `0` full-store `Edges`
    dumps and `<= 2` warm boot/reconnect `POST /api/read` calls by
    `verifiers/perf_ratchet.sh` and
    `plugins/workbench/ui/tests/s9_instant_loads_perf_cdp.test.ts`).

--------------------------------------------------------------------------------

## 6. Remote Endpoints, URI Redaction & Streaming Export (`store/export`)

-   **Environment-first plugin target resolution**
    (`plugins/store/src/{adapter,rpc_backend}.rs`):
    `CoreStoreSection::resolve_primary_target_with_env` (and
    `resolve_primary_target_with_env_lookup`) resolves `[store] backend =
    "<name>"` targets from `IMP_<BACKEND>_URL`, `IMP_<BACKEND>_DATABASE`, and
    `IMP_<BACKEND>_TARGET` before `[store].path` and
    `[store.<backend>].{uri,target,database}`, so `[store] backend = "postgres"`
    works with `IMP_POSTGRES_URL` and zero secrets in `config.toml`. For
    `postgres`, a shared `IMP_STORE_TARGET` is adopted only when it carries a
    `postgres://` or `postgresql://` scheme, and explicit URI `?scope=` /
    `?poll_ms=` parameters are not shadowed by `[store.postgres]` defaults.
    `RpcStoreOpener` routes to an out-of-process binary when
    `IMP_<BACKEND>_STORE_BIN` (e.g. `IMP_POSTGRES_STORE_BIN`) or
    `[plugins.<backend>_store].cmd` is set, expanding `~/` paths and forwarding
    `IMP_CONFIG_PATH` (plus `IMP_<BACKEND>_{URL,DATABASE,TARGET,DIRECT_URL,
    SCOPE,SCHEMA}` for in-process builtins).
-   **URI password redaction**: `redact_store_uri`, `redact_store_path`, and
    `redact_uri_passwords_in_text` idempotently replace embedded URI userinfo
    passwords, `?password=` / `?passwd=`, and credentialed `?direct_url=`
    values with `<redacted>` while leaving local paths and passwordless URIs
    unchanged. `canonical_store_path_str`, `resolve_shared_store_socket_path`,
    and `resolve_ui_discovery_path` redact and hash remote URIs so credentials
    never appear in socket filenames, `.ui.json` discovery files, `Debug`
    output, RPC errors, diagnostics, or UI JSON routes (`/api/config`,
    `/api/settings`, `/api/settings/raw`, `/api/state`, `/api/stores`,
    `/api/inspect`, and SSE `store_changed`). `POST /api/config` restores
    unchanged on-disk `<redacted>` URIs, drops unchanged redacted runtime
    `[store].path` and `[[stores]]` defaults, and rejects unresolved
    `<redacted>` placeholders.
-   **Bounded read-only `store/export` RPC**
    (`plugins/store/src/{rpc,sqlite_orm,rpc_server}.rs`):
    Admin/unarmed-gated `METHOD_STORE_EXPORT` (`store/export`, rejecting scoped
    or unauthenticated sessions with `Forbidden`) returns cursor-paginated pages
    (`limit` clamped to `1..=5000`, `<= 8 MiB` soft byte cap per SQLite page)
    for `Manifest`, `Nodes` (active and deleted tombstones, optional
    `min_updated_at`), `NodeTagEntries`, `Edges`, `Events` (`after_seq`,
    optional `through_seq`), `TableRows`, `TableKeys`, and `Blobs` (regular
    non-symlink files under `blobs/` with SHA-256 and size). SQLite
    `ensure_table` persists exact `TableSpec` JSON under
    `store_meta.__table_spec__:<table>` (removed on `drop_table`); legacy tables
    without persisted metadata are discovered via `PRAGMA table_info` /
    `index_list` and flagged `affinity_inferred = true`. Versioned table
    manifests include `version_sum` and `max_updated_at` to detect in-place
    `silent: true` mutations. `RpcStoreOpener::open_read_only_sqlite` opens a
    local SQLite file via an isolated `impromptu-store` peer with
    `read_only = true` (`SQLITE_OPEN_READ_ONLY`) and a fresh admin token,
    bypassing `IMP_STORE_SOCKET` and live shared daemon sockets.
-   **PostgreSQL backend & streaming mirror** (`plugins/postgres_store/`):
    Pure-Rust (`0` `rusqlite`/`openssl`/`pq-sys`; optional `postgres-client`
    feature enabled by default in Cargo, disabled for driverless builds).
    Supports TCP, IPv6, Unix sockets (`?host=/path`, defaulting to
    `sslmode=disable`), custom port/schema/scope, `options`, `sslmode`
    (`disable|prefer|require|verify-ca|verify-full`) + `sslrootcert`, SCRAM
    `channel_binding`, pooled endpoints (`statement_cache_capacity = 0` +
    `direct_url` inheriting omitted TLS/timeout/app-name settings), and
    `StoreInitFn` schema initialization on stdio, duplex, and Unix-socket
    servers. Logical ORM columns named `scope` map to `"__imp_col_scope"`, and
    affinity-inferred `Int`/`Text` columns refine losslessly to `Bool`/`Json`
    when an authoritative `TableSpec` is registered. Running
    `impromptu-postgres-store` (or `--config <path>`) serves stdio `store` v1
    RPC; `impromptu-postgres-store mirror` streams `store/export` pages with
    isolated `__mirror__:<scope>` watermarks, `--redact-secrets` mode fencing,
    `--dry-run`, `--include-blobs`, `--json` (pure stdout, bounded stderr
    progress, non-zero exit on `!parity_ok`), `\u0000 -> U+FFFD` sanitization
    counts, zero passwords in `argv`, and compacted `events_floor_seq` /
    `head_seq` / `after_cursor` continuity (next commit `head_seq + 1`).
