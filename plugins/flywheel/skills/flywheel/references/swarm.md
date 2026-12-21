# Swarm, `Spawn`, Symmetric Actors & `Lightbulb` Reference

Progressive-disclosure reference for `plugins/swarm/` (`impromptu_swarm`), the
symmetric `N`-human + `M`-agent Actor graph, cross-agent `Store`-scope
coordination `Plugin`s, silent `Lightbulb` `idea` `Node`s
(`plugins/tape/src/lightbulb.rs`), and the OSS-vs-adapter boundary. Code is the
source of truth; every section is tagged **`[Live at HEAD]`**,
**`[In-Flight]`**, or **`[Queued Target]`** and must be updated in the same
change when contracts move.

--------------------------------------------------------------------------------

## 1. Crate Layout & Store-Free Boundary (`plugins/swarm/`) `[Live at HEAD]`

`plugins/swarm/` owns all child-agent lifecycle and cross-agent coordination
(replacing the supervisor and lifecycle modules deleted from `imp/`), with zero
`rusqlite` dependency, zero sibling plugin imports, and zero
`*(Plugin|Guard|Trigger|Rule|RulePack)` public type names (enforced by
`verifiers/doctor.sh`):

-   **`default = []` (100% Store-free)**: Compiles only
    `plugins/swarm/src/{spawn,limits,process}.rs` against `impromptu_core` and
    `impromptu_turn` — verified by
    `plugins/swarm/tests/spawn_store_free_test.rs`.
-   **`features = ["store"]` (`dep:impromptu_store`, still zero `rusqlite`)**:
    Adds `ActorBridge`, `ActorLiveness`, the Store-scope coordination `Plugin`s,
    the `Swarm` composite `Plugin` (`plugins/swarm/src/lib.rs`), and the
    standalone OOP `impromptu-swarm` binary
    (`plugins/swarm/src/bin/impromptu_swarm.rs`, declared in
    `plugins/swarm/plugin.toml` with `scope = "store"`).

--------------------------------------------------------------------------------

## 2. Store-Free `Spawn` & `SpawnLimits` `[Live at HEAD]`

-   **`Spawn` (`plugins/swarm/src/spawn/mod.rs`, `impl core::Plugin`,
    `name() == "spawn"`)**:
    -   Owns runtime child lifecycle and `agent://<id>` `EmitRouter` addressing
        (`AGENT_SCHEME = "agent"`, `parse_agent_uri`) with **zero baked-in
        `Store`**.
    -   Supports in-process `Context::fork` children, PGID-isolated local OS
        child processes (`plugins/swarm/src/process.rs`: `spawn_process_group`,
        `terminate_process_group`, `reap_process_groups`, `IMP_STORE_*` token
        scrubbing), `stdio://` binaries, pluggable `RemoteTransport` URI
        schemes, and zero-supervision external `EmitRouter` endpoints via plain
        target URIs (`inproc://`, `proc://`, `stdio://`, `unix://`, `agent://`,
        `http(s)://`, `ui://`) plus typed `InprocOptions` (`lifetime`,
        `fork_mode`, `state_mode`, `workspace`, `strip_role_tools`).
    -   Accepts an optional explicit `cwd` or an optional explicit `workspace`
        (`SpawnWorkspace`, mutually exclusive with `cwd`) that delegates to the
        registered `workspace_create` tool on `Context` (from
        `plugins/workspace/` or a downstream single-owner workspace plugin) with
        zero cross-plugin import and zero automatic isolation, merge, or
        cleanup; defaults to inheriting the parent working directory.
    -   Registers tools `agent_spawn`, `agent_start`, `agent_stop`,
        `agent_reload` (rolling drain + restart), `agent_send`, and
        `agent_list`, and emits `spawn.before`, `spawn.started`, `spawn.exited`,
        `spawn.reloaded`, `agent.message`, `agent.reply`, and `agent.exit`.
-   **`SpawnLimits` (`plugins/swarm/src/limits.rs`, `impl core::Plugin`,
    `name() == "spawn_limits"`)**:
    -   Decoupled Agent-scope policy
        (`on = [spawn.before, spawn.started, spawn.exited]`, priority `-50`)
        enforcing `max_depth`, `max_children`, `max_restarts`, `max_wall_ms`,
        exponential restart backoff, and rapid-crash circuit breaking
        (`spawn.counts`, `spawn.restart.*`, `trace.spawn_circuit_open`) so
        limits can be tuned or disabled without touching `Spawn`.

--------------------------------------------------------------------------------

## 3. Symmetric `N`-Human & `M`-Agent Actor Graph + `ActorBridge` `[Live at HEAD]`

Humans and agents share **one** symmetric graph representation in `Store`
(`plugins/swarm/src/actors.rs`, `plugins/swarm/src/actor_bridge/mod.rs`) —
scaling uniformly from 1 human + 1 agent to `N` humans + `M` agents:

-   **Actor `Node`s**: `id = "human:<id>"` or `"agent:<id>"`,
    `tags = ["actor", "human" | "agent", "role:<r>", ...]`,
    `body = ActorBody { endpoints: Vec<String>, spec, meta, heartbeat_ms }`
    (plain validated `<scheme>://` URIs routed via `core::EmitRouter`), and
    active work tracked via `working_on` `Edge`s.
-   **Addressing & targets**: Typed graph `Handle`s (`human:<id>`, `agent:<id>`,
    `role:<r>`, `node:<id>`) and URI schemes (`human://<id>`, `agent://<id>`).
    Assignments, dependencies, reviews, approvals, subscriptions, ownership,
    escalations, and `idea` proposals all connect `human:*` and `agent:*` nodes
    through the same `Node + Edge + StoreEvent` primitives.
-   **`ActorBridge` (`plugins/swarm/src/actor_bridge/mod.rs`,
    `impl core::Plugin`, `name() == "actor_bridge"`)**:
    -   Agent-scope bridge synchronizing an agent's Actor `Node`, heartbeats,
        restart ledger, `agent_upsert` / `agent_list` tools,
        `SwarmCapacityWatchdog`, and `StoreWatcher` subscriptions (with
        at-least-once post-turn `watcher_cursors` commits via
        `StoreWatcherHooks::cursor_advance` and `InReviewReconciler` in
        `plugins/swarm/src/actor_bridge/review_reconcile.rs` for idle reviewer
        startup/periodic `status:in_review` recovery).
    -   Role `watch_targets` (for example in `imp/recipes/store_swarm.toml`)
        must target explicit role/agent handles (`["role:chat"]`, never broad
        `"human"` actor fanout) so unrelated roles do not wake on each other's
        posts.
    -   **Visible Outcome Guarantee (never Thinking-then-silent)**: When an
        agent wakes on a conversational thread, success commits a reply via
        `reply_in_store` (`plugins/swarm/src/conversation.rs`), while failure
        (`model_error`, `error`, `denied`, `aborted`) records
        `meta.last_turn_error`, escalates `worker.error` when configured, and
        commits a deduplicated in-thread error reply — regression-tested in
        `plugins/swarm/tests/lifecycle_test.rs`.

--------------------------------------------------------------------------------

## 4. Cross-Agent `Store`-Scope Coordination `Plugin`s `[Live at HEAD]`

Single-agent rules belong on the Agent `Context` (`references/kernel.md` §4);
strictly **cross-agent** coordination registers on `Store`'s hook `Context` /
`EventQueue` (in-proc via `Swarm` / `Store::install_hook_plugin`, or OOP via
`impromptu-swarm` in `[plugins]`). Each group is a standalone `core::Plugin`
declared under `[[groups]]` in `plugins/swarm/plugin.toml`, toggled via
`[plugins.<group>]`, and implemented with multi-event `OR` `Func.on` +
`Option<StateFn>` + `StoreAfterCommit` (zero `RulePack` wrapper):

`Plugin` (`[[groups]]` name)       | Module                                       | `on` (`OR` dispatch)                                                                 | `emits` & `StateFn` keys                                                                                                                         | Responsibility
---------------------------------- | -------------------------------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------ | --------------
`ActorLiveness` (`actor_liveness`) | `plugins/swarm/src/actor_bridge/liveness.rs` | `store.commit.after`, `cron.tick` (`requires: [store, cron]`)                        | emits `trace.actor_offline`; reads `node:agent:*`                                                                                                | Marks stale-heartbeat agent actors `offline` (`DEFAULT_ACTOR_TTL_MS`).
`TaskDag` (`task_dag`)             | `plugins/swarm/src/task_dag.rs`              | `store.commit.before`, `store.commit.after`                                          | emits `task.unblocked` (`node.unblocked`); reads `node:*`, `edges?kind=blocks`, `edges?kind=depends_on`                                          | Validates dependency edges and CAS-unblocks ready dependent tasks when blockers finish.
`PathLocks` (`path_locks`)         | `plugins/swarm/src/path_locks.rs`            | `store.commit.before`, `store.commit.after`, `cron.tick` (`requires: [store, cron]`) | emits `trace.lock_released`, `trace.lock_expired`; reads `node:lock:*`, `edges?kind=claims`, r/w `swarm.locks.index`                             | Enforces shared/exclusive glob path leases (`patterns_overlap`) and reaps expired leases.
`ReviewGate` (`review_gate`)       | `plugins/swarm/src/review_gate.rs`           | `store.commit.before`, `store.commit.after`                                          | emits `task.approved`, `review.changes_requested`; reads `node:*` and `approves`/`requests_changes`/`review_by`/`working_on`/`assigned_to` edges | Vetoes unapproved completion and transitions tasks on reviewer verdicts.
`PoolCaps` (`pool_caps`)           | `plugins/swarm/src/pool_caps.rs`             | `store.commit.before`                                                                | emits `trace.pool_cap_reached`; r/w `swarm.pool.*`                                                                                               | Enforces per-pool and per-tier active concurrency ceilings.
`WakeRouter` (`wake_router`)       | `plugins/swarm/src/wake_router.rs`           | `store.commit.after`, `task.unblocked`, `task.approved`, `review.changes_requested`  | emits `wake.dispatch`; reads `edges?kind=subscribes`, r/w `swarm.wake.cursor.*`                                                                  | Resolves `@mention`s, `role:<r>` targets, and `subscribes` edges with per-actor watermark cursors.
`AttentionCap` (`attention_cap`)   | `plugins/swarm/src/attention_cap.rs`         | `store.commit.before`, `wake.dispatch`, `cron.tick` (`requires: [store, cron]`)      | emits `wake.deliver`, `trace.wake_coalesced`; r/w `swarm.attention.*`                                                                            | Coalesces/rate-limits outbound wakes and caps/deduplicates open `idea` `Node`s per scope.

--------------------------------------------------------------------------------

## 5. Three-Layer Rule Encoding & Silent `Lightbulb` Ideas `[Live at HEAD]`

Encode operational rules at the lowest deterministic layer:

1.  **Layer 1 — Hard invariants**: Rust `core::Func`s installed via decoupled
    `core::Plugin`s on Agent or `Store` `Context` (`ProtectedWrites`, `SafeFs`,
    `ReviewGate`, `PathLocks`, `TaskDag`, `PoolCaps`, `SpawnLimits`).
2.  **Layer 2 — Tunable budgets, toggles & schedules**: Declarative TOML
    (`[plugins.<group>]`, `[[cron]]`) and versioned `Store` `Node`s consumed via
    `StateFn` and `ConfigWatch<T>`.
3.  **Layer 3 — Judgment & craft**: `SKILL.md` playbooks and repository
    guidelines; graduate repeatable friction down into Layer 1 or Layer 2.

### Silent Closure / `Lightbulb` (`plugins/tape/src/lightbulb.rs`) `[Live at HEAD]`

-   `Lightbulb` (`impl core::Plugin`, `name() == "lightbulb"`, Agent scope,
    decoupled from `Tape` via `[plugins.lightbulb]`) subscribes to
    `["turn.done", "tool.done", "turn.error"]`, tracks repeated errors/calls in
    `state["lightbulb.signals"]`, and emits `trace.idea_proposed`.
-   Never edits `TurnState.messages` or the system prompt (and skips writes on
    `dry_run`). When a `Store` is attached, it silently commits fingerprinted
    `Node`s (`id = "idea_<key>"`,
    `tags = ["idea", "status:open", "scope:<scope>"]`) under `agent:lightbulb`,
    bounded and deduplicated on `store.commit.before` by Store-scope
    `AttentionCap`.
-   Human triage (`ui/src/api_friction.rs`, `references/ui.md` §3) either
    promotes an `idea` to a `decision` `Node` (`status:promoted` + `promoted_to`
    `Edge`, freeing its `AttentionCap` slot) or dismisses it
    (`status:dismissed` + `dismissed_by` `Edge`).

--------------------------------------------------------------------------------

## 6. OSS `plugins/swarm/` vs Platform-Specific Adapters `[Live at HEAD]`

-   **OSS (`plugins/swarm/` and sibling OSS crates)** owns generic runtime
    spawning (`Spawn`, `SpawnLimits`), the symmetric `human:*` / `agent:*` Actor
    graph, `ActorBridge`, all generic Store coordination `Plugin`s (`TaskDag`,
    `PathLocks`, `ReviewGate`, `PoolCaps`, `WakeRouter`, `AttentionCap`,
    `ActorLiveness`), `Lightbulb`, and generic extension traits/RPCs
    (`RemoteTransport`, `StoreBackend` / `store/*` RPC, `store.commit.*`,
    `[[groups]]`).
-   **Downstream / platform-specific swarm adapters (outside OSS)** plug onto
    those exact seams — registering `scope = "store"` or `scope = "agent"`
    `core::Plugin`s for organization-specific distributed database backends,
    custom VCS and code-review submission gates, remote VM/cluster placement,
    and internal model-pool quota guardrails — with **zero** proprietary names,
    paths, or special cases inside `plugins/swarm/` or `skills/`.

--------------------------------------------------------------------------------

## 7. In-Flight & Queued Swarm / Workspace Contracts

### `ContractGraph` Parity & Cross-Scope Relays `[In-Flight]`

-   Installs each `Swarm` sub-plugin via `ctx.install` so `installed_plugins()`
    and `meta["plugin"]` track every Store coordination group individually,
    deduplicates `plugins/swarm/src/lib.rs`'s `annotate_func` onto
    `impromptu_core::annotate_contract`, models explicit cross-scope relays
    (`Store` `wake.deliver` -> `Agent` `store.event`; `Agent` `spawn.before` ->
    `Store` `store.commit.before`), and enforces connected-group cascade toggles
    (such as `wake_router` <-> `attention_cap`).

### Standalone Non-Prescriptive `Workspace` Plugin `[Live at HEAD]`

-   Ships `plugins/workspace/` (`Workspace` implementing `core::Plugin`,
    `plugins/workspace/plugin.toml` / `impromptu-workspace`, zero sibling plugin
    or `Store` dependencies) with a pluggable `WorkspaceBackend` trait
    (`GitWorktree` and `TempDir` in OSS; custom VCS backends supplied by
    downstream adapter plugins) and tools `workspace_create`, `workspace_list`,
    `workspace_diff`, `workspace_sync`, `workspace_merge`, and `workspace_gc`
    (refusing dirty or unmerged deletion unless `force: true`).
-   Decouples `plugins/swarm/src/spawn/mod.rs` from workspace isolation with
    zero `swarm -> workspace` import: when a caller explicitly passes
    `workspace` (`SpawnWorkspace`) to `agent_spawn` or `agent_start`, `Spawn`
    invokes the registered `workspace_create` tool through `Context` and binds
    the returned path without auto-merging or auto-deleting on exit, stop, or
    reload.

### URI-Inferred Topology, Warm `inproc://` & Spare-Quota Draining

-   **URI-inferred `EmitRouter` actor topology**: Plain validated URI strings
    handled by owning plugins on `core::EmitRouter` (`inproc://`, `proc://`,
    `stdio://`, `unix://`, and `agent://` in `plugins/swarm/`; `http(s)://` and
    `webhook://` in `plugins/net/`; `store://` in `plugins/store/`; `ui://` in
    `ui/`; and out-of-tree remote schemes via `RemoteTransport` / OOP
    `emit/handle`), letting external actors join a `Store` without local process
    supervision.
-   **Configurable `inproc://` spawns**: Explicit per-spawn options with clean
    defaults — `lifetime` (`parent_scoped` child `CancellationToken` default |
    `detached`), `fork_mode` (`warm` via `Context::fork` + `ForkHook` default |
    `cold`), `state_mode` (`shared_inproc` default | `rpc`), `workspace`
    (`inherit` default | `worktree` / `clone`), and `role`-scoped tool
    stripping.
-   **Store domain absorption, `WakeRouter` code-block filter & `SpareQuota`**:
    Absorb actor, conversation, steer, and dependency-readiness modules moved
    out of `plugins/store/` (`references/store.md` §6); ignore `@mention` tokens
    inside CommonMark inline code spans, fenced code blocks, and indented code
    blocks in `WakeRouter::extract_mentions_and_roles`; and add a Store-scope
    `SpareQuota` policy draining queued backlog tasks near quota-reset windows
    alongside shared `QuotaGuard` marks (`references/kernel.md` §5).
