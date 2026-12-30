# Store Contract Surface Inventory

Companion reference for `packages/store/skills/store/SKILL.md`, kept in lockstep
with live code and `packages/store/verifiers/contract_matrix.toml` by
`tools/verify/doctor.sh` (`store-contract-parity` and `docs-skill-paths`).

## 1. Registered OSS `StoreBackend` Implementations

-   `MemoryBackend` (`packages/store/src/memory.rs`) — zero-config in-memory
    reference implementation (`default = []`).
-   `SqliteBackend` (`packages/store/src/sqlite.rs`,
    `packages/store/src/sqlite_orm.rs`) — zero-config local SQLite WAL
    reference implementation (`features = ["sqlite"]`).
-   `PostgresBackend` (`packages/postgres_store/src/backend.rs`,
    `packages/postgres_store/src/op_dedupe.rs`,
    `packages/postgres_store/src/export.rs`) — primary pure-Rust PostgreSQL
    backend (`[contracts] store = 1`, `default_enabled = false`).
-   `RpcStoreBackend` (`packages/store/src/rpc_backend.rs`) — `core::rpc` v1
    client proxy forwarding to an authoritative Store server.
-   `HttpStoreBackend` (`packages/store_http/src/client.rs`) — outbound-only
    HTTP/SSE client proxy forwarding to `StoreHttpServer`.
-   `SessionScopedBackend` (`packages/store/src/rpc_server/auth.rs`) —
    server-side `SessionReadPolicy` wrapper overriding all 42 methods.
-   `Store` & `HookedStoreBackend` (`packages/store/src/store.rs`) — hooked
    facade and wrapper routing commits and siblings through `StoreHooks` and
    `ProtectedWrites` (overriding all 42 methods).
-   `NoopBackend` (`packages/store/src/store.rs`) — stateless validating sink.
    overriding all 42 methods.

## 2. `StoreBackend` Methods (42)

Defined in `core/src/state/backend.rs` (re-exported by
`packages/store/src/backend.rs`) and exercised in
`packages/store/src/conformance.rs` +
`packages/store/src/conformance/checks.rs`:

-   **Schema & DDL**: `ensure_table`, `ensure_table_spec`, `drop_table`.
-   **Commits & dedupe**: `commit`, `commit_with_meta`, `commit_as_caller`,
    `lookup_commit_dedupe`, `reserve_op`, `renew_op`, `complete_op`,
    `fail_op_unknown`, `op_status`.
-   **Reads & pagination**: `read`, `active_nodes_page`, `query_tagged_page`,
    `query_incoming_tree`, `query_events_page`, `try_read_table`,
    `try_read_table_spec`, `table_revs`.
-   **Events & export**: `prune_events_through`, `export`.
-   **Pub/sub & tags**: `subscribe`, `subscribe_all`, `subscribe_filtered`,
    `deleted_node_tags`, `isolate_edge_kind`, `isolated_edge_kinds`.
-   **Metadata & lifecycle**: `path`, `now_ms`, `after_cursor`,
    `advance_after_cursor`, `advance_after_cursor_fenced`, `is_distributed`,
    `is_remote_rpc`, `cancel_reconnect`, `mutable_tag_prefixes`,
    `explicit_caller`.
-   **Scratch, files & siblings**: `simulate_scratch`,
    `simulate_scratch_empty`, `file_action`, `open_sibling`.

## 3. `METHOD_STORE_*` RPC Catalog

Defined in `packages/store/src/rpc.rs`, authorized via
`STORE_METHOD_AUTH_TIERS` (`StoreMethodAuthTier`) in
`packages/store/src/rpc_server/auth.rs`, and mapped in
`packages/store/verifiers/contract_matrix.toml`:

### Backend RPC Methods (23)

Returned by `store_methods()`:

-   `METHOD_STORE_OPEN` (`store/open`, `open_anchored`)
-   `METHOD_STORE_OPEN_SIBLING` (`store/open_sibling`, `scoped_read`)
-   `METHOD_STORE_CLOSE` (`store/close`, `scoped_write`)
-   `METHOD_STORE_ENSURE_TABLE` (`store/ensure_table`, `scoped_write`)
-   `METHOD_STORE_DROP_TABLE` (`store/drop_table`, `admin_only`)
-   `METHOD_STORE_READ` (`store/read`, `scoped_read_head_seq`)
-   `METHOD_STORE_ACTIVE_NODES_PAGE` (`store/active_nodes_page`, `scoped_read`)
-   `METHOD_STORE_TAGGED_PAGE` (`store/tagged_page`, `scoped_read`)
-   `METHOD_STORE_INCOMING_TREE` (`store/incoming_tree`, `scoped_read`)
-   `METHOD_STORE_EVENTS_PAGE` (`store/events_page`, `scoped_read`)
-   `METHOD_STORE_TRY_READ_TABLE` (`store/try_read_table`, `scoped_read`)
-   `METHOD_STORE_TABLE_REVS` (`store/table_revs`, `scoped_read`)
-   `METHOD_STORE_COMMIT` (`store/commit`, `scoped_write`)
-   `METHOD_STORE_SIMULATE_SCRATCH` (`store/simulate_scratch`, `scoped_read`)
-   `METHOD_STORE_FILE_ACTION` (`store/file_action`, `scoped_read`)
-   `METHOD_STORE_RESERVE_OP` (`store/reserve_op`, `scoped_write`)
-   `METHOD_STORE_RENEW_OP` (`store/renew_op`, `scoped_write`)
-   `METHOD_STORE_COMPLETE_OP` (`store/complete_op`, `scoped_write`)
-   `METHOD_STORE_FAIL_OP_UNKNOWN` (`store/fail_op_unknown`, `scoped_write`)
-   `METHOD_STORE_OP_STATUS` (`store/op_status`, `scoped_write`)
-   `METHOD_STORE_PRUNE_EVENTS` (`store/prune_events`, `admin_only`)
-   `METHOD_STORE_EXPORT` (`store/export`, `admin_only`)
-   `METHOD_STORE_WATCH` (`store/watch`, `scoped_read`)

### Host-Bridge RPC Methods (6)

Returned by `store_host_methods()` and dispatched via
`packages/store/src/plugin_bridge.rs` (rejected on the backend RPC registry via
`host_bridge`):

-   `METHOD_STORE_ENSURE_TABLES` (`store/ensure_tables`, `host_bridge`)
-   `METHOD_STORE_TABLE_QUERY` (`store/table_query`, `host_bridge`)
-   `METHOD_STORE_TABLE_GET` (`store/table_get`, `host_bridge`)
-   `METHOD_STORE_TABLE_PUT` (`store/table_put`, `host_bridge`)
-   `METHOD_STORE_TABLE_PATCH` (`store/table_patch`, `host_bridge`)
-   `METHOD_STORE_TABLE_DELETE` (`store/table_delete`, `host_bridge`)

## 4. `BackendCapabilities` Fields (18)

Explicit, non-defaulted fields in `packages/store/src/conformance.rs`:

`persistent`, `has_path`, `is_distributed`, `is_remote_rpc`,
`dynamic_table_ddl`, `commit_dedupe`, `op_reservation`, `prune_events`,
`deleted_node_tags`, `advance_after_cursor`, `simulate_scratch`,
`file_action`, `open_sibling`, `drop_table`, `table_revs`, `export`,
`isolate_edge_kind`, `push_watch_filter`.

## 5. Pipeline, Read-Auth & Open-Result Seams

-   `packages/store/src/pipeline.rs` — domain-free `CommitNormalizer`,
    `CommitValidator`, `ReadAuthorizer`, `ReadAuthorizerHandle`, `PipelineFut`,
    `StoreReadFn`, `CommitNormalizeContext`, `CommitValidateContext`, and
    `ReadAuthContext` (all `Serialize + Deserialize` + `StateFn` or
    `StoreReadFn`, never `&Store` or `&dyn StoreBackend`).
-   `packages/store/src/hooks/state_query.rs` — `StateFn` query execution,
    including `table:<table>?pk=<val>` point lookups recording
    `Precondition::TableVersion` on primary versioned/absent rows (skipping
    `?file=` siblings, scans, present unversioned rows, and missing tables).
-   `packages/store/src/hooks/after_loop.rs` — distributed single-leader
    `lease:store:after_loop` coordinator (15 s TTL, 5 s renew, in-place release
    on shutdown/drop), sequential fenced `.after` tailer, and replayed/tailed
    event provenance resolution.
-   `packages/store/src/rpc_server/read_policy.rs` — `SessionReadPolicy` paired
    with `ReadAuthorizer` (including `pub` `*_static` pre-checks and
    length-checked `filter_watch_events`), failing closed on `Node(None)` when
    an event lacks inline visibility/channel metadata and bounding `Principal`
    event-page scans to `MAX_EVENT_PAGE_SCAN_EVENTS` raw events per RPC via
    cursor-advancing `execute_events_page` (`store/events_page`).
-   `packages/store/src/rpc_server/auth.rs` — `StoreServerAuth`
    (`with_read_authorizer`), `StoreSessionAuth` (`for_principal`,
    `authorize_commit_for_store`, `scoped_store`), and `SessionScopedBackend`.
-   `packages/store/src/rpc_server/runners.rs` — `io`, `stdio`, and Unix server
    runners, including `run_io_store_server_with_auth`,
    `run_stdio_store_server_with_auth`, `run_unix_store_server_with_auth`, and
    `run_unix_store_server_with_opts_and_auth`.
-   `StoreOpenResult.mutable_tag_prefixes` (`packages/store/src/rpc.rs`) —
    defaulted and omitted when empty; hydrated on remote RPC `Store`s in
    `packages/store/src/rpc_backend.rs` (fallback `["status:"]`).
-   `node_deleted_payload` (`packages/store/src/backend.rs`) — stamps `id`,
    optional `version`, `tags`, `owner`, normalized `visibility`, and optional
    `channel` across every backend.

## 6. Conformance & Parity Gate Files

-   `packages/store/tests/conformance_test.rs` — `MemoryBackend`,
    `SqliteBackend`, `RpcStoreBackend`, `NoopBackend`, `OpDedupeLimits`,
    `false`-capability negative checks, `StoreRouter::tool_decls()` vs
    `packages/store/plugin.toml`, and `STORE_METHOD_AUTH_TIERS` parity.
-   `packages/postgres_store/tests/conformance_test.rs` — `PostgresBackend`
    (hermetic + `IMP_TEST_POSTGRES_URL`), `RpcStoreBackend` over PostgreSQL
    `store/export`, and `OpDedupeLimits` parity.
-   `packages/store/verifiers/verify.sh` and
    `packages/postgres_store/verifiers/verify.sh` — plugin-local verifiers.
-   `tools/verify/doctor.sh` and `tools/verify/doctor_gates_test.py` — hard-fail
    `store-contract-parity` gate and negative regression tests.
