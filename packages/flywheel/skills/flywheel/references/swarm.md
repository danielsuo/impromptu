# Swarm, `Spawn`, Actors & Coordination Reference

On-demand reference for `packages/swarm/` (`impromptu_swarm`), cross-plugin task
and landing ownership (`packages/tasks/`, `packages/flywheel/`,
`packages/workspace/`), and `Lightbulb` (`packages/insights/src/lightbulb.rs`).
See [`../SKILL.md`](../SKILL.md) §2 for the 5 Swarm Coordination Axioms.

## 1. Crate Boundary & Store-Free `Spawn` `[Live at HEAD]`

`packages/swarm/` has zero `rusqlite` dependency, zero sibling plugin imports,
and zero `*(Plugin|Guard|Trigger|Rule|RulePack)` public types:

-   **`default = []` (Store-free)**: Compiles
    `packages/swarm/src/{spawn,limits,process}.rs` against `impromptu_core` +
    `impromptu_turn` (`packages/swarm/tests/spawn_store_free_test.rs`).
-   **`features = ["store"]`**: Adds `ActorBridge`, Store-scope coordination
    `Plugin`s, the `Swarm` composite (`packages/swarm/src/lib.rs`), and the OOP
    `impromptu-swarm` host (`packages/swarm/src/bin/impromptu_swarm.rs`,
    `packages/swarm/plugin.toml`).
-   **`Spawn` (`packages/swarm/src/spawn/mod.rs`, `name() == "spawn"`)**: Manages
    child lifecycle and `agent://<id>` `EmitRouter` routing across `inproc://`
    (`InprocOptions`: `lifetime`, `fork_mode`, `state_mode`, `workspace`,
    `strip_role_tools`), PGID-isolated `proc://`
    (`packages/swarm/src/process.rs`, scrubbing `IMP_STORE_*` tokens),
    `stdio://`, `unix://`, `RemoteTransport` schemes, and external `EmitRouter`
    URIs (`http(s)://`, `webhook://`, `store://`, `ui://`). Exposes
    `agent_{spawn,start,stop,reload,send,list}`, enforces `allowed_peers` on
    peer messaging, emits `spawn.{before,started,exited,reloaded}` and
    `agent.{message,reply,exit}`, and optionally invokes `workspace_create` via
    `Context` (`packages/workspace/`, `WorkspaceBackend` with `GitWorktree` /
    `TempDir` and `workspace_{create,list,diff,sync,merge,gc}`) with zero
    cross-plugin import or implicit auto-delete.
-   **`SpawnLimits` (`packages/swarm/src/limits.rs`,
    `name() == "spawn_limits"`)**: Decoupled Agent-scope policy (priority `-50`)
    enforcing `max_depth`, `max_children`, `max_restarts`, `max_wall_ms`,
    backoff, and rapid-crash circuit breaking (`trace.spawn_circuit_open`).

## 2. Symmetric Actor Graph, Role Bundles & `ActorBridge` `[Live at HEAD]`

-   **Actor `Node`s (`packages/swarm/src/actors.rs`)**: `human:<id>` and
    `agent:<id>` share one graph contract
    (`tags = ["actor", "human"|"agent", "role:<r>", ...]`,
    `ActorBody { endpoints, spec, meta, heartbeat_ms }`), addressed via typed
    `Handle`s (`human:<id>`, `agent:<id>`, `role:<r>`, `node:<id>`) and
    connected by registered non-empty typed `Edge`s (`replies_to`, `about`,
    `depends_on`, `subtask_of`, `assigned_to`, `approves`, `requests_changes`,
    `derived_from`; `node.owner` = immutable creator).
-   **Declarative `[agents.<id>]` & `[deploy.<name>]`**
    (`packages/swarm/src/{agent_types,agent_bundle,role_pool,role_fork}.rs`):
    Loads versioned thin role bundles
    (`agent/profiles/{lead,worker,reviewer,pm,cos}/AGENT.md` with YAML frontmatter
    stripped and `<config_dir>/agents` operator overlays) onto `standing` or
    `scoped` (`task_claim`, `task_review`, `goal_shepherd`) lease pools with
    symmetric `role_pool.{dispatched,completed,failed,escalated}` events,
    monotonic `tool_policy` narrowing, and `SpareQuota` scaling
    (`packages/swarm/src/spare_quota.rs`).
-   **`ActorBridge` (`packages/swarm/src/actor_bridge/mod.rs`)**: Syncs actor
    nodes/heartbeats, mints scoped Store tokens, wires `StoreWatcher` with
    explicit `watch_targets` (e.g. `imp/recipes/store_swarm.toml`; never broad
    `"human"` fanout) and post-turn cursor commits, runs `InReviewReconciler`
    (`packages/swarm/src/actor_bridge/review_reconcile.rs`), and guarantees
    visible thread outcomes (`packages/swarm/src/conversation.rs`,
    `packages/swarm/tests/lifecycle_test.rs`: reply on success, deduplicated
    error reply + `meta.last_turn_error` / `worker.error` on failure).

## 3. Store-Scope Coordination Groups & Canonical Owners `[Live at HEAD]`

Cross-agent coordination runs on `Store` hooks under explicit single-plugin
ownership (Axioms 1–2: pure `O(1)` `store.commit.before`, zero subprocess/VCS/
network I/O):

Group (`Plugin`)                   | Canonical Owner                                          | Hooks & Responsibility
---------------------------------- | -------------------------------------------------------- | ----------------------
`TaskDag` (`task_dag`)             | `packages/tasks/src/dag.rs` (`packages/tasks/plugin.toml`) | `store.commit.{before,after}`: fail-closed `depends_on`/`blocks` cycle & blocker validation + `task.unblocked` auto-unblock (**sole** `task_dag` manifest owner; `packages/swarm/plugin.toml` declares no `task_dag` group).
`ReviewGate` (`review_gate`)       | `packages/swarm/src/review_gate.rs`                       | `store.commit.{before,after}`: fail-closed approval quorum (`default_required_approvals`), self-review block, `O(1)` pre-committed fast-track receipt check (`packages/swarm/src/fast_track.rs`), `task.approved` / `review.changes_requested`.
`LandingGate` (`landing_gate`)     | `packages/flywheel/src/landing_gate.rs`                   | `store.commit.before`: `O(1)` landing/health precondition gate; paired with out-of-band `MergeTrain` + `PromoteTrain` (sole submit/stage/canary/promote & feedback-intake owner).
`WakeRouter` (`wake_router`)       | `packages/swarm/src/wake_router.rs`                       | `store.commit.after` + lifecycle events -> `wake.dispatch`: cursor-tracked (`swarm.wake.cursor.*`), `MentionsOnly` default, code-fence-safe `@mention`/`role:<r>`/channel-lead routing, sticky opt-outs.
`AttentionCap` (`attention_cap`)   | `packages/swarm/src/attention_cap.rs`                     | `wake.dispatch`, `cron.tick`, `store.commit.before`: coalesces/rate-limits `wake.dispatch -> wake.deliver` (`trace.wake_coalesced`) and bounds open `idea` nodes.
`ActorLiveness` (`actor_liveness`) | `packages/swarm/src/actor_bridge/liveness.rs`             | `store.commit.after`, `cron.tick`: marks stale-heartbeat agent actors offline (`trace.actor_offline`; never expires humans).
`PathLocks` / `PoolCaps`           | `packages/swarm/src/{path_locks,pool_caps}.rs`            | Legacy `packages/swarm/plugin.toml` lease/cap groups (superseded in isolated-workspace pools by `[deploy.*].max_concurrent`, `SpareQuota`, and `MergeTrain`).

### Scoped `pm-task-<id>` Shepherds (`packages/swarm/src/task_shepherd.rs`) `[Live at HEAD]`

`goal_upsert` with `owner = "pm:new"` / `"role:pm"` binds scoped
`agent:pm-task-<id>` (`PoolScope::Goal`, `PoolBinding::GoalShepherd`); focused
single-slice tasks stay on the zero-`pm` fast lane. While open and wakeable,
`agent:pm-task-<id>` directly handles `origin_thread_id` follow-ups and
goal-scoped task/wait/error/escalation wakes (explicit `@lead`, `pm`
escalations, and offline/missing shepherds route to `lead`), sleeps at zero
tokens between wakes, emits a compact `goal.pm_receipt` on terminal close,
retires idempotently, and appears in `lead`'s tail-appended `[active-pm-tasks]`
index (preserving KV cache). When asking a human for a decision, confirmation,
or go-ahead on `origin_thread_id`, pass `waiting_on=["human:<id>"]` on
`store_reply` (or `set_waiting_on` / `task_decide(action="open")` on the node):
`packages/swarm` (`waiting_sync.rs`) syncs the human wait onto the shepherded
goal/task, prompts before posting an untagged human-directed ask (pass
`waiting_on=[]` when intentionally non-blocking), and auto-clears matching
thread and linked goal/task waits (`wait.resolved`, `reason="replied"`) when
that human replies.

## 4. `Lightbulb`, OSS Seam & In-Flight Contracts

-   **`Lightbulb` (`packages/insights/src/lightbulb.rs`, `[Live at HEAD]`)**:
    Decoupled Agent-scope observer on `turn.done` / `tool.done` / `turn.error`
    (never mutates prompts; skips `dry_run`), silently proposing deduplicated
    `idea` nodes (`agent:lightbulb`) triaged directly via Store commits and
    queries (`/api/commit`, `/api/read`).
-   **OSS vs. downstream adapters (`[Live at HEAD]`)**: OSS owns generic
    spawning, actors, typed Store coordination, `Workspace`, `Flywheel`, and
    extension traits (`RemoteTransport`, `StoreBackend` RPC, `[[groups]]`);
    downstream adapters attach distributed Store backends, custom VCS/review
    gates, and remote VM transports outside OSS with zero proprietary tokens in
    `packages/` or `skills/`.
-   **`ContractGraph` cross-scope parity (`[In-Flight]`)**: Individual
    `ctx.install` tracking via `impromptu_core::annotate_contract`, explicit
    Store/Agent relay edges, and connected-group cascade toggles (`wake_router`
    <-> `attention_cap`).
