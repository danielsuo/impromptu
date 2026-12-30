# `impromptu_store` (`packages/store/`)

Domain-free, tag-native durable coordination graph (`Store`, `StoreBackend`,
`MemoryBackend`, opt-in `sqlite` feature for `SqliteBackend`, `PublishHub`),
`core::Plugin` commit-hook pipeline (`store.commit.before` /
`store.commit.after`, `StateFn` adapter, `ProtectedWrites`), generic typed ORM
(`orm.rs`, `store_table!`), standalone `store_cli` binary, and generic `Context`
adapter (`StoreAdapter`, `StoreRouter`, `StoreWatcher` + `StoreWatcherHooks`).
Contains zero application domain schemas or coordination policy: actors,
conversations, dependency DAG rules, deduplication, UI widgets, and external
connectors live in their owning plugins and crates. `StoreBackend` and the typed
`store/*` RPC catalog are the primary Store contract; `SqliteBackend` and
`MemoryBackend` are strictly zero-config reference implementations. Follow
`packages/store/skills/store/SKILL.md` when editing `packages/store/` or any
`[contracts] store = 1` backend.

## Structure

-   `src/backend.rs` / `src/pubsub.rs`: Core graph and event primitives (`Node`,
    `Edge` with free-form `kind`, `StoreEvent`, `StoreEventKind`, typed
    `Handle`s, `Precondition`, `CommitOp`, `StoreBackend` trait including
    read-only `try_read_table` and O(1) `table_revs`, domain-free
    key/fingerprint helpers
    `normalize_fingerprint`, `encode_scope_segment`, and
    `decode_scope_segment`), and `PublishHub` push pub/sub with opt-in
    destination fan-out isolation (`isolate_edge_kind`).
-   `src/tags.rs`: First-class normalized `Node.tags` operations (`apply_tags`,
    `query_tags`, `merge_tags`, `list_tag_summaries`) over `AddTags` /
    `RemoveTags` CAS ops.
-   `src/pipeline.rs`: Domain-free, `Serialize + Deserialize` +
    `StateFn`/`StoreReadFn` composable pipeline traits (`CommitNormalizer`,
    `CommitValidator`, `ReadAuthorizer`, `ReadAuthorizerHandle`, `PipelineFut`,
    `StoreReadFn`) and shared lock-free-across-await handles, bridgeable across
    separate `split_store_sqlite` crate builds.
-   `src/hooks.rs`, `src/hooks/after_loop.rs`, `src/hooks/state_query.rs`,
    `src/policy.rs` &
    `src/policy/tokens.rs`: `impl core::Plugin for Store`, `commit_async_as` +
    non-panicking sync `commit`, post-hash/dedupe `CommitNormalizer` execution,
    `store.commit.before` veto / read-recorded CAS (including
    `Precondition::TableVersion` on primary `table:<table>?pk=<val>` point
    lookups) / folded `state_patch`, `store.commit.after` with monotonic
    non-recursive `StoreMeta.after_cursor` replay (and distributed
    single-leader `lease:store:after_loop` tailing via
    `advance_after_cursor_fenced`), `StateFn` / `StatePutFn`
    adapter, configurable `ProtectedWrites` (domain rules injected via
    `ProtectedWritesRules`, O(1) `GraphSchemaRegistry`, and `CommitValidator`
    enforcement with zero extra pre-commit hooks), and HMAC capability /
    delegated-tag tokens.
-   `src/orm.rs`: Domain-free typed table primitives (`TableSchema`, `ColDef`,
    `ColType`, `SqlVal`, `Filter`, `OrderBy`, `TableQuery`, `StoreRecord`,
    `store_table!` macro) and typed graph contracts (`NodeKind`, `EdgeKind`,
    `TypedNode`, `TypedEdge`, `VersionedNode`, `TypedEdgeRecord`, `NodeSchema`,
    `EdgeSchema`, `GraphSchemaRegistry`, `GraphSchemaProvider`,
    `EdgeBackfillRule`; see `specs/store.md`).
-   `src/plugin_bridge.rs`: Declarative plugin-table `Store` bridge
    (`table_decl_to_spec`, `ensure_plugin_tables`, `exec_store_table_rpc`,
    `extract_store_table_and_write`, `row_to_json`,
    `RowFormat::{Nested, Flat}`).
-   `src/memory.rs`: Pure-Rust `MemoryBackend` (full graph + ORM + CAS +
    `PublishHub` parity) and stateless `NoopBackend` (`Store::in_memory`,
    `Store::noop`), zero `rusqlite` dependency.
-   `src/sqlite_util.rs`: Pure-Rust SQLite error-formatting (`sq`), busy-retry
    (`retry_sqlite_busy`), and WAL pragma/dir helpers
    (`ensure_sqlite_parent_dir`, `sqlite_wal_init_sql`, 0 `rusqlite`).
-   `src/sqlite.rs` / `src/sqlite_orm.rs`: SQLite WAL `SqliteBackend`, schema,
    additive ORM table DDL/migrations, and transactional commit execution
    (opt-in `sqlite` Cargo feature, disabled by default).
-   `src/scratch.rs`: Side-effect-free `*scratch*` commit simulation
    (`simulate_scratch_commit`).
-   `src/store.rs`: `Store` facade (`node_*`, `edge_*`, `table_*`, DDL-free
    read-only `try_table_*`, `events_since`, `events_page`, `in_memory`,
    `noop`),
    `StoreTarget` (`Sqlite | Memory | Uri`), `StoreOpener`
    (`MemoryStoreOpener`, `sqlite`-gated `DefaultStoreOpener`), `StoreError`,
    canonical `DEFAULT_STORE_DB_NAME` (`store.db`), and ID/path helpers.
-   `src/adapter.rs`: `StoreConfig` (including `[store].backend` &
    `[store.<plugin>]` external backends), `StoreAttachment`, `AttachedStore`,
    `StoreAdapter` (`from_config` over `RpcStoreOpener`,
    `from_config_with_opener`, `map_watchers`, `register`), `StoreHandle`.
-   `src/watcher.rs`: `StoreWatcher` (persistent single-thread
    `WatcherBlockingWorker` with inline fallback), `StoreWatcherConfig`,
    `StoreWatchFilter` (caller-configured `urgent_kinds`, `urgent_fields`,
    `control_kinds`, `exclude_target_prefixes`), `StoreWatcherHooks`, and
    `watch_since`.
-   `src/tools.rs`: `StoreSlot`, `StoreRouter` (`node_*`, `edge_*`, `event_*`,
    `tags_*`, `commit`), and `store_tool_routed`.
-   `src/rpc.rs` / `src/rpc_server.rs`
    (`src/rpc_server/{auth,read_policy,runners}.rs`) / `src/rpc_backend.rs` /
    `src/daemon.rs`: Typed
    `store/{open,close,ensure_table,read,events_page,try_read_table,table_revs,commit,reserve_op,renew_op,complete_op,fail_op_unknown,op_status,simulate_scratch,watch}`
    `MethodSpec` catalog (with `StoreOpenResult.mutable_tag_prefixes` hydration
    and the single-hook `is_remote_rpc()` rule), `StoreServerOpener` +
    `SharedStoreOpener`, `StoreServerAuth` / `StoreSessionAuth`
    (`for_principal`, `authorize_commit_for_store`, `scoped_store`),
    `SessionReadPolicy` + `ReadAuthorizer`, `run_{io,stdio,unix}_store_server*`
    (including `*_with_auth` runners), `RpcStoreBackend` (`connect_stdio` &
    auto-reconnecting `connect_unix`), `ensure_store_daemon`,
    `SharedStoreServer`, and `RpcStoreOpener` / `open_store_target` /
    `open_store_path`.
-   `plugin.toml` & `src/bin/impromptu_store.rs`: Out-of-process
    `impromptu-store` `plugin.toml` binary serving `store/*` over stdio NDJSON
    or Unix domain sockets (`--listen <SOCKET_PATH>`).
-   `src/bin/{cli,store}.rs`: Standalone `store_cli` terminal binary (`status`,
    `node`, `edge`, `commit`, `event-emit`, `events-since`, `tail`, `compact`).
-   `src/conformance.rs` / `src/conformance/checks.rs`: Domain-free,
    `default = []` (zero-SQLite) multi-backend conformance suite
    (`BackendCapabilities` without `Default`, `run_conformance`,
    `run_conformance_with_clock`, `run_op_dedupe_limits_conformance`,
    `ConformanceSnapshot`, `assert_snapshot_parity`).
-   `skills/store/SKILL.md` & `skills/store/references/contract-surface.md`:
    Auto-discovered bidirectional Store contract propagation skill for writers
    and reviewers.
-   `verifiers/contract_matrix.toml` & `verifiers/verify.sh`: Canonical
    per-backend default/N-A matrix, classified inherent `pub fn` map, and
    `METHOD_STORE_*` surface map enforced by `tools/verify/doctor.sh`
    (`store-contract-parity`).
-   `tests/*.rs`: Store, SQLite, RPC, scratch, conformance, parity, CLI,
    watcher, and tags tests.
