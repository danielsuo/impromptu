# Store, CAS, `StateFn` Bridge & Commit Hooks Reference

Progressive-disclosure reference for `packages/store/` (`impromptu_store`). Code
is the source of truth; every section is tagged **`[Live at HEAD]`**,
**`[In-Flight]`**, or **`[Queued Target]`** and must be updated in the same
change when contracts move.

--------------------------------------------------------------------------------

## 1. Unified `Store` Crate & Feature Split (`packages/store/`) `[Live at HEAD]`

`packages/store/` is the sole cross-plugin helper leaf
(`HELPER_LEAVES = {"store"}` in `tools/verify/doctor.sh`), consolidating the
graph
protocol, first-class `Node.tags`, in-memory and RPC backends, opt-in SQLite WAL
backend, typed ORM, and `core::Plugin` commit-hook pipeline into one crate
(replacing the retired split store-protocol and tag crates and deleting the
bespoke `agents` table):

-   **`default = []` (zero `rusqlite`, zero `clap`)**: Exposes `Store`,
    `StoreBackend`, `MemoryBackend` and `NoopBackend`
    (`packages/store/src/memory.rs`), `RpcStoreBackend` / `StoreServerOpener`
    (`packages/store/src/{rpc,rpc_backend,rpc_server}.rs`), `StoreAdapter`
    (`packages/store/src/adapter.rs`), `StoreRouter`
    (`packages/store/src/tools.rs`), `StoreWatcher`
    (`packages/store/src/watcher.rs`), `StoreHooks`
    (`packages/store/src/hooks.rs`), `ProtectedWrites`
    (`packages/store/src/policy.rs`), `StorePluginBridge`
    (`packages/store/src/plugin_bridge.rs`), and the `store_table!` ORM
    (`packages/store/src/orm.rs`). `imp/`, `clients/web/`, and `packages/*` depend on
    `impromptu_store` without enabling `sqlite`.
-   **`features = ["sqlite"]` (`dep:rusqlite`, `dep:clap`)**: Enables WAL
    `SqliteBackend` (`packages/store/src/{sqlite,sqlite_orm}.rs`), `store_cli`
    (`packages/store/src/bin/store.rs`), and the OOP `impromptu-store` daemon
    (`packages/store/src/bin/impromptu_store.rs`, `packages/store/src/daemon.rs`).
-   **Contract-first & reference backends**: `StoreBackend` and the typed
    `store/*` `MethodSpec` catalog (`packages/store/src/rpc.rs`) are the primary
    contract; `SqliteBackend` and `MemoryBackend` are strictly zero-config
    reference implementations. Primary/alternative DB backends (such as
    `packages/postgres_store/` and any `[contracts] store = 1` plugin) are
    configured via `[store].backend` (`StoreTarget::{Sqlite, Memory, Uri}`),
    run the shared `default = []` `impromptu_store::conformance` suite
    (`packages/store/src/conformance.rs`), and stay synced with
    `packages/store/verifiers/contract_matrix.toml` (`doctor.sh`
    `store-contract-parity`). Follow the bidirectional worker/reviewer
    propagation checklist in `packages/store/skills/store/SKILL.md` whenever
    editing `packages/store/` or any Store backend.
-   **Leaf purity & frozen file set**: `packages/store/` never depends on sibling
    `packages/*`, `imp/`, `clients/web/`, or `tools/eval/`. Its `src/*.rs` list is frozen
    by
    `FROZEN_STORE_SRC_FILES` in `tools/verify/doctor.sh` — never add domain
    table
    modules or UI-formatting helpers to `packages/store/src/`; declare domain
    tables in owning plugins (`[[tables]]` / `store_table!`).

--------------------------------------------------------------------------------

## 2. Three Graph Primitives, Tag-Native `Node`s & CAS `[Live at HEAD]`

Defined in `packages/store/src/backend.rs` (timestamps are `i64` epoch ms):

1.  **`Node`** — `{ id, tags: Vec<String>, owner, body: Value, version: u64,
    updated_at: i64, deleted: bool }`:
    -   There is **zero `Node.kind` column**; classification, status, roles, and
        facets all live in `Node.tags`.
    -   `normalize_tag` canonicalizes every tag to `1..=128` bytes of lowercase
        `[a-z0-9:._/-]` (whitespace collapsed to `-`, no leading/trailing `:`,
        no `::` or `://`); `normalize_tags` deduplicates and sorts; reads match
        with `all` / `any` / `exclude` tag filters (`tags_match_query` and
        `packages/store/src/tags.rs`).
2.  **`Edge`** — `{ src: String, dst: String, kind: String, created_at: i64 }`
    with typed destination **`Handle`**:
    -   `Handle::{Human(String), Agent(String), Role(String), Node(String)}`
        serialized as `"human:<id>"`, `"agent:<id>"`, `"role:<r>"`, and
        `"node:<id>"` (defaults: `DEFAULT_HUMAN_PRINCIPAL = "human:owner"`,
        `DEFAULT_AGENT_PRINCIPAL = "agent:default"`,
        `STORE_PRINCIPAL = "store"`).
    -   Expresses relationships (`working_on`, `assigned_to`, `blocks`,
        `depends_on`, `subscribes`, `claims`, `review_by`, `approves`,
        `requests_changes`, `forked_from`, `promoted_to`, `dismissed_by`, ...)
        without hardcoded foreign-key columns.
3.  **`StoreEvent`** —
    `{ seq: u64, kind, actor, target, payload: Value, created_at: i64 }`:
    -   Monotonically sequenced append-only log fanned out through `PublishHub`
        (`packages/store/src/pubsub.rs`); `node_put` events emit lightweight
        metadata without copying full `Node.body`.

### Atomic Compare-and-Swap (`Store::commit*`) & Generic ORM `[Live at HEAD]`

-   **`Precondition`**: `NodeVersion { id, expected }`,
    `EdgeExists { src, dst: Handle, kind, exists }`, and
    `TableVersion { table, pk, expected }`.
-   **`CommitOp`**: `PutNode`, `DeleteNode`, `AddTags`, `RemoveTags`, `PutEdge`,
    `DeleteEdge`, `EmitEvent`, `TablePut`, `TablePatch`, `TableDelete`.
-   **`CommitResult`**:
    `{ nodes, edges, table_rows, deleted_rows, events, head_seq }`, applied
    all-or-nothing in a single backend transaction or rejected with typed
    `CommitError` (version conflict, permission denied, hook veto, cycle/depth
    violation, or backend error).
-   **Generic ORM & scratch dry-runs**: `packages/store/src/orm.rs` provides
    versioned tables (`TableSchema`, `StoreRecord`, `store_table!`, and DDL-free
    read-only `try_table_*` / `try_read_table`). Dry-run simulation
    (`packages/store/src/scratch.rs`) is invoked through
    `Store::simulate_scratch` / `Store::simulate_scratch_empty` over the Store
    boundary (never imported directly by UI handlers; exposed over HTTP via
    `POST /api/v1/scratch` in `packages/store_http/src/server.rs`).

--------------------------------------------------------------------------------

## 3. `impl core::Plugin for Store` & Scoped `StateFn` Bridge `[Live at HEAD]`

`Store` implements `core::Plugin` directly (`packages/store/src/store.rs`,
`name() == "store"` — no `*Plugin` wrapper). Installing a `Store` onto an Agent
`Context` (configured via `with_plugin_actor`, `with_plugin_tools`,
`with_plugin_watcher`):

1.  Resolves and validates the canonical caller principal (`human:<id>`,
    `agent:<id>`, or `store`) and records `trusted["principal"]` if unset.
2.  Binds durable `StateFn` + `StatePutFn` via
    `ctx.set_state_io(store.scoped_state_fn(&actor),
    store.scoped_state_put_fn(&actor))`.
    -   `format_state_node_id(actor, key)` (`packages/store/src/policy.rs`) maps
        each key to a versioned `Node` with `id = "state:<actor>:<key>"` (for
        actor principals, `"store"`, or `"swarm"`), rejecting keys starting with
        reserved `node:` or `state:`.
    -   Any stateful `core::Func` gets durable, CAS-backed storage via
        `Option<StateFn>` + `Output.state_patch` with zero `Store` types in
        `core/`.
3.  Registers the `"store"` scheme on `EmitRouter` so
    `ctx.emit(ev, Some(&["store://..."]))` appends `StoreEvent`s cleanly.
4.  Optionally installs `StoreRouter` (`packages/store/src/tools.rs`: `node_put`,
    `node_get`, `node_query`, `node_tag`, `node_untag`, `node_delete`,
    `node_merge`, `node_readiness`, `tags_{list,apply,query,merge,similar}`,
    `edge_put`, `edge_delete`, `edge_list`, `event_emit`, `events_since`,
    `commit`, and `store_{reply,conversation,fork,branch_lineage}`) and
    `StoreWatcher` (`packages/store/src/watcher.rs`, a `core::Source` streaming
    watched `StoreEvent`s into the Agent `EventQueue` as `store.event` with
    configurable `turn`, urgent-interrupt, and control predicates).

--------------------------------------------------------------------------------

## 4. `Store`'s Hook `Context` (`store.commit.before` / `.after`) `[Live at HEAD]`

`StoreHooks` (`packages/store/src/hooks.rs`) embeds a non-LLM `core::Context`
directly on `Store`, so cross-agent invariants and reactive coordination are
ordinary `core::Func`s installed via `ensure_hooks` / `install_hook_plugin`
in-process or via `ExecPlugins` loading `[plugins]` (`scope = "store"`) bundles
in OOP Store daemons (`packages/store/src/daemon.rs`, zero `store -> swarm`
cycle):

-   **`store.commit.before` (`EVENT_STORE_COMMIT_BEFORE`)**:
    -   Runs synchronously before committing with a read-recording +
        write-overlay `StateFn` exposing graph views (`node:<id>`,
        `tag_entries:<id>`, `edges?kind=<k>`) and store/swarm plugin state.
    -   Returning `Err` aborts the commit before any write lands (errors
        prefixed with `permission denied: ` map to authorization denial).
    -   Recorded reads compile into CAS preconditions (retrying up to
        `MAX_DISTRIBUTED_BEFORE_RETRIES = 3` on concurrent races),
        `Output.state_patch` folds atomically into the same commit, and
        `Output.emit` buffers until the commit succeeds.
-   **`store.commit.after` (`EVENT_STORE_COMMIT_AFTER`) & `store.commit.apply`
    (`EVENT_STORE_COMMIT_APPLY`)**:
    -   Runs **after** releasing the commit lock on a single-flight worker
        driven by `OwnedHookRuntime`, advancing a monotonic non-recursive
        `after_cursor` so unread committed events replay cleanly after restart,
        bounded by `DEFAULT_MAX_COMMIT_DEPTH = 16`.
    -   Post-commit and `cron.tick` store-scope `Func`s request CAS-guarded
        follow-up commits by emitting
        `StoreAfterCommit { preconditions, ops, on_ok_emit }` as
        `store.commit.apply` (rejected inside `.before` and from non-store
        plugins).
-   **Sync & async parity**: `commit_async_as` / `commit_async` and
    non-panicking sync `commit_as` / `commit` behave identically across plain OS
    threads, current-thread Tokio, and multi-thread Tokio runtimes.

--------------------------------------------------------------------------------

## 5. `ProtectedWrites`, Capability-Token Auth & Plugin Bridge `[Live at HEAD]`

-   **`ProtectedWrites` (`packages/store/src/policy.rs`, `impl core::Plugin`)**:
    Decoupled default-on Store-scope policy (`name() == "protected_writes"`,
    priority `-100` on `store.commit.before`, declared as a `[[groups]]` entry
    in `packages/store/plugin.toml` alongside capability `store`). Enforces:
    -   `state:<principal>:*` namespace isolation across principals;
    -   Protected node tags (`tool`, `disabled`, `pinned`), node ID prefix
        (`tool:`), and tag prefixes (`risk:`, `door:`, `role:`, `tier:`,
        `override:`, `cap:`, `policy:`, `elevation:`);
    -   Privileged role tags (`role:owner`, `role:admin`, `role:editor`)
        restricted to `human:<non-empty>` or internal `"store"` (with scoped
        host `spawn-role:` delegation for authorized child spawns);
    -   Human-only registry tables (`tool_grants`, `plugins`, `skill_paths`,
        `oop_widgets`, `oop_layouts`);
    -   Actor-subject `Edge.src` integrity so callers cannot forge edges on
        behalf of another actor.
    -   Composes with optional Store-scope `Rbac`
        (`packages/services/src/rbac.rs`, `[plugins.rbac]`).
-   **OOP HMAC-SHA256 capability tokens (`packages/store/src/policy.rs`,
    `packages/store/src/rpc_server.rs`)**: `IMP_STORE_ADMIN_TOKEN` is held only
    by the trusted host/UI (never passed in `argv`, scrubbed from child/shell
    envs); each actor receives a scoped `IMP_STORE_AUTH_TOKEN`
    (`<principal>.<hmac_sha256(secret, scope || 0x00 || principal)>`). OOP
    `store/commit` rejects unauthenticated, spoofed `human:*`/`agent:*`, and
    external `"store"` principals.
-   **`StorePluginBridge` (`packages/store/src/plugin_bridge.rs`, re-exported by
    `packages/services/`)**: Seeds and watches the `"plugins"` table, provisions
    plugin-owned `[[tables]]` schemas, and mediates plugin `store/*` RPC calls.

--------------------------------------------------------------------------------

## 6. In-Flight & Queued `Store` Contracts

### Store-Scope `ContractGraph` & Atomic Group Toggles `[In-Flight]`

-   Extends `ContractGraph` (`packages/services/src/contracts/`) and
    `POST /api/plugins/{name}/toggle` to all `scope = "store"` `[[groups]]` and
    `StoreHooks` `Func`s, persisting cascade group toggles in a single
    `ProtectedWrites`-guarded `Store::commit` and reloading `StoreHooks` in
    place via `config/reload` (`references/ui.md` §2).

### Strict Domain-Freedom Purge & Zero-Setup Ephemeral Default `[Queued Target]`

-   **Purge remaining domain leaks from `packages/store/src/`**: Relocate
    domain-specific modules and defaults — `actors.rs`, `conversation.rs`,
    dependency-cycle and readiness helpers, and steer helpers to
    `packages/swarm/`; `traces_db_path_for_store` path helper to
    `core/src/config.rs` (re-exported in `packages/tape/`); `widgets.rs` and
    `oop_widgets`/`oop_layouts` schemas to `packages/services/` and `clients/web/`;
    `connector.rs` to out-of-tree connector crates; node/tag dedup helpers; and
    domain-specific `ProtectedWrites` / spawn-role presets into configurable
    owning callers — shrinking `FROZEN_STORE_SRC_FILES` so `packages/store/`
    holds strictly domain-free graph, CAS, ORM, watch, `StateFn`, and
    principal/HMAC/ACL primitives.
-   **Plain URI actor reachability**: Actor endpoints are plain validated
    `<scheme>://` URI strings (`Vec<String>`) routed by `core::EmitRouter`
    (`references/swarm.md` §7), keeping `packages/store/` free of actor transport
    enums.
-   **Zero-setup ephemeral `Store`**: `EphemeralStore` / `EphemeralStoreMode`
    defaults unconfigured sessions to an isolated `:memory:` (or RAII-cleaned
    `:temp:` `store.db`) instance with zero manual bootstrap.
