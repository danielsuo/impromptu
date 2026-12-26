# Store Contract Surface Inventory

Companion reference for `plugins/store/skills/store/SKILL.md`, kept in lockstep
with live code and `plugins/store/verifiers/contract_matrix.toml` by
`verifiers/doctor.sh` (`store-contract-parity` and `docs-skill-paths`).

## 1. Registered OSS `StoreBackend` Implementations

-   `MemoryBackend` (`plugins/store/src/memory.rs`) — zero-config in-memory
    reference implementation (`default = []`).
-   `SqliteBackend` (`plugins/store/src/sqlite.rs`,
    `plugins/store/src/sqlite_orm.rs`) — zero-config local SQLite WAL
    reference implementation (`features = ["sqlite"]`).
-   `PostgresBackend` (`plugins/postgres_store/src/backend.rs`,
    `plugins/postgres_store/src/export.rs`) — primary pure-Rust PostgreSQL
    backend (`[contracts] store = 1`, `default_enabled = false`).
-   `RpcStoreBackend` (`plugins/store/src/rpc_backend.rs`) — `core::rpc` v1
    client proxy forwarding to an authoritative Store server.
-   `SessionScopedBackend` (`plugins/store/src/rpc_server/auth.rs`) —
    server-side `SessionReadPolicy` wrapper overriding all 36 methods.
-   `NoopBackend` (`plugins/store/src/store.rs`) — stateless validating sink.
-   `DomainRevBackend` (`ui/src/rev_http.rs`) — UI revision-tracking wrapper
    overriding all 36 methods.

## 2. `StoreBackend` Methods (36)

Defined in `plugins/store/src/backend.rs` and exercised in
`plugins/store/src/conformance.rs` +
`plugins/store/src/conformance/checks.rs`:

-   **Schema & DDL**: `ensure_table`, `ensure_table_spec`, `drop_table`.
-   **Commits & dedupe**: `commit`, `commit_with_meta`, `commit_as_caller`,
    `lookup_commit_dedupe`, `reserve_op`, `complete_op`, `fail_op_unknown`,
    `op_status`.
-   **Reads & pagination**: `read`, `active_nodes_page`, `query_tagged_page`,
    `query_incoming_tree`, `try_read_table`, `try_read_table_spec`.
-   **Events & export**: `prune_events_through`, `export`.
-   **Pub/sub & tags**: `subscribe`, `subscribe_all`, `subscribe_filtered`,
    `deleted_node_tags`, `isolate_edge_kind`, `isolated_edge_kinds`.
-   **Metadata & lifecycle**: `path`, `now_ms`, `after_cursor`,
    `advance_after_cursor`, `is_distributed`, `is_remote_rpc`,
    `cancel_reconnect`.
-   **Scratch, files & siblings**: `simulate_scratch`,
    `simulate_scratch_empty`, `file_action`, `open_sibling`.

## 3. `METHOD_STORE_*` RPC Catalog

Defined in `plugins/store/src/rpc.rs`, authorized via
`STORE_METHOD_AUTH_TIERS` (`StoreMethodAuthTier`) in
`plugins/store/src/rpc_server/auth.rs`, and mapped in
`plugins/store/verifiers/contract_matrix.toml`:

### Backend RPC Methods (20)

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
-   `METHOD_STORE_TRY_READ_TABLE` (`store/try_read_table`, `scoped_read`)
-   `METHOD_STORE_COMMIT` (`store/commit`, `scoped_write`)
-   `METHOD_STORE_SIMULATE_SCRATCH` (`store/simulate_scratch`, `scoped_read`)
-   `METHOD_STORE_FILE_ACTION` (`store/file_action`, `scoped_read`)
-   `METHOD_STORE_RESERVE_OP` (`store/reserve_op`, `scoped_write`)
-   `METHOD_STORE_COMPLETE_OP` (`store/complete_op`, `scoped_write`)
-   `METHOD_STORE_FAIL_OP_UNKNOWN` (`store/fail_op_unknown`, `scoped_write`)
-   `METHOD_STORE_OP_STATUS` (`store/op_status`, `scoped_write`)
-   `METHOD_STORE_PRUNE_EVENTS` (`store/prune_events`, `admin_only`)
-   `METHOD_STORE_EXPORT` (`store/export`, `admin_only`)
-   `METHOD_STORE_WATCH` (`store/watch`, `scoped_read`)

### Host-Bridge RPC Methods (6)

Returned by `store_host_methods()` and dispatched via
`plugins/store/src/plugin_bridge.rs` (rejected on the backend RPC registry via
`host_bridge`):

-   `METHOD_STORE_ENSURE_TABLES` (`store/ensure_tables`, `host_bridge`)
-   `METHOD_STORE_TABLE_QUERY` (`store/table_query`, `host_bridge`)
-   `METHOD_STORE_TABLE_GET` (`store/table_get`, `host_bridge`)
-   `METHOD_STORE_TABLE_PUT` (`store/table_put`, `host_bridge`)
-   `METHOD_STORE_TABLE_PATCH` (`store/table_patch`, `host_bridge`)
-   `METHOD_STORE_TABLE_DELETE` (`store/table_delete`, `host_bridge`)

## 4. `BackendCapabilities` Fields (17)

Explicit, non-defaulted fields in `plugins/store/src/conformance.rs`:

`persistent`, `has_path`, `is_distributed`, `is_remote_rpc`,
`dynamic_table_ddl`, `commit_dedupe`, `op_reservation`, `prune_events`,
`deleted_node_tags`, `advance_after_cursor`, `simulate_scratch`,
`file_action`, `open_sibling`, `drop_table`, `export`, `isolate_edge_kind`,
`push_watch_filter`.

## 5. Conformance & Parity Gate Files

-   `plugins/store/tests/conformance_test.rs` — `MemoryBackend`,
    `SqliteBackend`, `RpcStoreBackend`, `NoopBackend`, `OpDedupeLimits`,
    `false`-capability negative checks, `StoreRouter::tool_decls()` vs
    `plugins/store/plugin.toml`, and `STORE_METHOD_AUTH_TIERS` parity.
-   `plugins/postgres_store/tests/conformance_test.rs` — `PostgresBackend`
    (hermetic + `IMP_TEST_POSTGRES_URL`), `RpcStoreBackend` over PostgreSQL
    `store/export`, and `OpDedupeLimits` parity.
-   `plugins/store/verifiers/verify.sh` and
    `plugins/postgres_store/verifiers/verify.sh` — plugin-local verifiers.
-   `verifiers/doctor.sh` and `verifiers/doctor_gates_test.py` — hard-fail
    `store-contract-parity` gate and negative regression tests.
