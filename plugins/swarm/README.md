# `impromptu_swarm` (`plugins/swarm/`)

Composable sub-agent supervision and cross-agent Store coordination plugins.

-   **Store-free default (`default = []`)**: `Spawn` (`agent_spawn`,
    `agent_start`, `agent_stop`, `agent_reload`, `agent_send`, `agent_list`
    across `Subagent`, `Process`, and `Remote` with PGID reaping, optional
    explicit `workspace_create` provisioning via `Context` with zero sibling
    plugin dependency and zero auto-isolation/auto-merge/auto-delete, and
    escalation) and `SpawnLimits` (`max_depth`, `max_children`, restart backoff,
    and rapid-crash circuit breaker).
-   **Store coordination (`features = ["store"]`, zero `rusqlite`)**:
    `ActorBridge` (agent-scope Store sync, at-least-once post-turn watcher
    cursor commits, `InReviewReconciler` startup/periodic sweep for orphaned
    `status:in_review` tasks, restart ledger, node watches, escalation) plus
    `TaskDispatcher` (`src/task_dispatch.rs`, opt-in bounded
    task watcher/dispatcher with `PathLocks::patterns_overlap` file-lock
    serialization, WIP caps, `dev` sandbox spawning, `>=2` failure circuit
    breaker, and `CanaryPromotionGate`), `TaskDag`, `ReviewGate`, `WakeRouter`,
    `PathLocks`, `PoolCaps`, `AttentionCap`, and the `Swarm` bundle hosted
    in-process or via the out-of-process `impromptu-swarm` (`plugin.toml`,
    `scope = "store"`) binary.
