---
name: store
description: >-
  Bidirectional Store contract and multi-backend propagation guide for
  impromptu_store, store/* RPC, and every [contracts] store = 1 backend.
  Treats StoreBackend and store/* RPC as canonical and SQLite/memory as
  zero-config reference implementations. Use when editing or reviewing
  state/store/, state/postgres/, or any Store backend plugin.
tags: [store, storebackend, sqlite, postgres, postgres_store, orm, database]
---

# Store Contract & Multi-Backend Propagation

`StoreBackend` (`state/store/src/backend.rs`) and the typed `store/*` RPC
catalog (`state/store/src/rpc.rs`) are the **primary Store contract**.
`SqliteBackend` and `MemoryBackend` are strictly **zero-config reference
implementations** for local/embedded runs and fast tests — never the sole
target of a feature, bug fix, ordering tweak, or backup/export workflow.

Load `state/store/skills/store/references/contract-surface.md` for the full
live symbol inventory, `METHOD_STORE_*` surface map, and backend roster.

## 1. Core Invariants

1.  **Contract-first, zero-SQLite leaf**: `state/store/` stays `default = []`
    (`0` `rusqlite`, `0` `clap`, `0` domain/policy schemas, `0` UI helpers).
    Its `src/` file set is frozen by `FROZEN_STORE_SRC_FILES` in
    `tools/verify/doctor.sh`.
2.  **No silent default fallbacks**: Every `StoreBackend` method (including
    defaulted ones) must be explicitly overridden or listed with
    `kind = "delegate" | "na"` and a concrete `reason` in
    `state/store/verifiers/contract_matrix.toml` for every production
    `impl StoreBackend`.
3.  **No un-triaged capabilities**: `BackendCapabilities` in
    `state/store/src/conformance.rs` omits `Default` and `#[non_exhaustive]`.
    Setting a flag to `false` never skips silently; `run_conformance` and
    `run_conformance_with_clock` assert the exact deterministic non-support
    behavior (`Ok(None)`, `Ok(false)`, `Ok(0)`, or typed error with zero
    partial mutation).
4.  **No backend-only API bypasses**: Every inherent `pub fn` on a registered
    backend struct must be classified in
    `state/store/verifiers/contract_matrix.toml` (`constructor`, `config`,
    `ops`, `diagnostics`, or `backend_extension`). Cross-backend data reads or
    writes belong on `StoreBackend` + `store/*` RPC, not on one backend struct.
5.  **Proxy & wrapper fidelity**: `RpcStoreBackend` and `SessionScopedBackend`
    forward every backend capability end-to-end (preserving
    `SessionReadPolicy` + `ReadAuthorizer` in
    `state/store/src/rpc_server/read_policy.rs` and `StoreMethodAuthTier`
    fail-closed checks); never let a wrapper silently drop into a trait
    default.
6.  **Single-hook remote RPC & delete visibility**: Backends returning
    `is_remote_rpc() == true` stay unhooked on server opens and sibling opens
    (skipping local hooks, initializers, auth resolvers, OOP plugins, replay,
    and cron, and read-verifying `store_members` roster state fail-closed
    instead of committing as `store`). Authoritative servers advertise
    `StoreOpenResult.mutable_tag_prefixes` (empty/omitted defaults to
    `["status:"]`). Every backend emitting `node.deleted` must call
    `node_deleted_payload` with pre-delete `tags`, `owner`, and `body` so
    `owner`, normalized `visibility`, and optional `channel` survive deletion.

## 2. Direction A — Contract -> API Surface & All Backends

Run this checklist whenever adding or changing `StoreBackend`, `StoreRead`,
`CommitOp`, `Precondition`, `CommitError`, `CommitMeta`, `CommitCallerAuth`,
`OpDedupeLimits`, `TableSpec`, `FilterOp`, `OrderBy`, `SqlVal`, `WatchFilter`,
`StoreFileAction`, `StoreExportRequest`, `StoreOpenResult`,
`CommitNormalizer`, `CommitValidator`, `ReadAuthorizer`,
`node_deleted_payload`, `METHOD_STORE_*`, or a Store tool:

1.  **Trait & facade**: Update `state/store/src/backend.rs` (or
    `state/store/src/orm.rs`, `state/store/src/pubsub.rs`,
    `state/store/src/rpc.rs`) and expose the matching method on `Store`
    (`state/store/src/store.rs`) when callers need it. Avoid gratuitous
    breaking signature churn on downstream `[contracts] store = 1` crates.
2.  **RPC, server, auth & client**: Add/update `METHOD_STORE_*` and
    `store_methods()` (or `store_host_methods()` for host-bridge RPCs in
    `state/store/src/plugin_bridge.rs`) in `state/store/src/rpc.rs`;
    classify it in `STORE_METHOD_AUTH_TIERS`
    (`state/store/src/rpc_server/auth.rs`); register and gate it with
    `require_method_auth` in `state/store/src/rpc_server.rs`; forward it in
    `state/store/src/rpc_backend.rs`; record it under `[rpc_methods]` in
    `state/store/verifiers/contract_matrix.toml`.
3.  **Tools & CLI**: When agent- or operator-facing, sync `StoreRouter`
    (`StoreRouter::tool_decls`, `tool_door`, `store_tool_description`,
    `invoke_tool` in `state/store/src/tools.rs`) 1:1 with `[[tools]]` and
    the `store_client` group in `state/store/plugin.toml`, and update
    `state/store/src/bin/cli.rs` + `state/store/src/bin/store.rs` if
    exposed on `store_cli`.
4.  **Every backend & wrapper**: Propagate across `MemoryBackend`,
    `SqliteBackend`, `PostgresBackend`, `RpcStoreBackend`, `StdioStoreClient`
    (`state/postgres/src/rpc_stdio.rs`), `HttpStoreBackend`,
    `SessionScopedBackend`, `Store`, `HookedStoreBackend`, `NoopBackend`,
    `DomainRevBackend`, and every
    other `[contracts] store = 1` plugin (including downstream stack layers —
    grep for `impl StoreBackend` and `store = 1`). Update
    `state/store/verifiers/contract_matrix.toml` for any justified
    `delegate` or `na` entry.
5.  **Shared conformance**: Extend `state/store/src/conformance.rs` (and
    `state/store/src/conformance/checks.rs`), including exhaustive variant
    taggers, `BackendCapabilities` (both `true` and `false` oracles), and
    `ConformanceSnapshot` / `assert_snapshot_parity`.
6.  **Specs & skill docs**: Sync `specs/store.md`, `state/store/README.md`,
    `state/postgres/README.md` (when touched), and
    `state/store/skills/store/references/contract-surface.md`.

## 3. Direction B — Single Backend -> API Surface & Siblings

Run this checklist whenever editing `state/store/src/sqlite.rs`,
`state/store/src/sqlite_orm.rs`, `state/store/src/memory.rs`,
`state/postgres/src/`, or any `[contracts] store = 1` plugin:

1.  **Classify the change**:
    -   *Semantic or behavioral* (ordering, collation, `NULL` sorting, CAS,
        tag normalization, filter semantics, event payload, dedupe/TTL,
        pruning, error variant, export format): promote to the shared
        contract, add a regression case to `state/store/src/conformance.rs`,
        and align every sibling backend in the same change (or queue an
        explicit linked follow-up for an isolated downstream layer).
    -   *New capability or `pub fn`*: decide whether callers need it on any
        primary backend. If yes, promote via Direction A (`StoreBackend` +
        `store/*` RPC + siblings). If genuinely driver-specific (pool, TLS,
        `LISTEN/NOTIFY`, `VACUUM`/WAL compaction, migrations), classify it
        with rationale under `[backends.<Name>.pub_fns]` in
        `state/store/verifiers/contract_matrix.toml`.
    -   *Pure internal/perf/driver fix*: verify existing conformance and
        `assert_snapshot_parity` still pass without changing observable
        semantics.
2.  **Cross-backend equivalence**: Compare `ConformanceSnapshot` against
    `MemoryBackend` (and `SqliteBackend` where applicable). Watch SQL-dialect
    traps: binary/`COLLATE "C"` text ordering, `NULLS FIRST`/`NULLS LAST`,
    deterministic PK `ASC` tie-breakers, `Ne` excluding `NULL`, `In([])`
    returning empty, `is_builtin_store_table` checks, and `NUL` byte handling.
3.  **Document exceptions honestly**: Never mark a supported or feasible
    primary-backend feature `na` or `false` just to skip wiring it. Record a
    brief **Store Propagation Note** in the task handoff stating which
    surfaces and backends changed (or why the edit is strictly backend-local).

## 4. Reviewer Gate (P0/P1 Audit)

When reviewing any diff touching `state/store/`, `state/postgres/`,
or any `[contracts] store = 1` plugin, reject (`verdict = "changes"`) on:

-   A new `StoreBackend` feature or bug fix landed only on SQLite/memory (or
    only on one primary backend) without sibling propagation or a justified
    `contract_matrix.toml` exception + linked downstream slice.
-   A rubber-stamped `kind = "na"` entry, `BackendCapabilities` `false` flag,
    or `backend_extension` `pub fn` masking a general Store data operation.
-   A `METHOD_STORE_*` addition missing `STORE_METHOD_AUTH_TIERS`,
    `require_method_auth`, `RpcStoreBackend` forwarding, or
    `SessionScopedBackend` authz scoping (especially `AdminOnly` vs
    `ScopedRead`/`ScopedWrite`).
-   Semantic changes tested only in a backend-private test instead of
    `impromptu_store::conformance`, or missing live-DB verification receipts
    when changing PostgreSQL SQL/DDL/export queries.
-   Any `rusqlite`/`clap` leak into `default = []`, domain/policy leak into
    `state/store/src/`, or `Default`/`#[non_exhaustive]` on
    `BackendCapabilities`.

## 5. Verification Commands

```bash
./tools/verify/doctor.sh --strict
python3 tools/verify/doctor_gates_test.py
./state/store/verifiers/verify.sh
./state/postgres/verifiers/verify.sh
# With a live PostgreSQL instance (isolated schema/scope per test):
IMP_TEST_POSTGRES_URL="postgres://..." \
  ./state/postgres/verifiers/verify.sh
```

Note: `tools/verify/doctor.sh` enforces `store-contract-parity` as a hard-fail
gate (even under `STRICT_ARCH=0`) and checks all paths cited in this skill via
`docs-skill-paths`.
