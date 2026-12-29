# Chief of Staff Protocol (`cos@1`)

Opt-in, Store-backed Chief of Staff protocol for cross-package event triggers,
bounded reducible loops, open commitments, and human-approved staged drafts.
`packages/cos` stays `default_enabled = false` and lives strictly above `core/`
with zero sibling crate dependencies.

## 1. Disjoint Namespace & Write Ownership

`cos` attaches to Scopes alongside peer protocols and owns only `cos`-scoped
state (enforced by `protocol/policy.overlay.json`):

-   **Node kinds & ID prefixes:** `cos.loop_def` (`cos:loop_def:`),
    `cos.trigger_def` (`cos:trigger_def:`), `cos.loop_binding`
    (`cos:binding:`), `cos.loop_run` (`cos:run:`), `cos.commitment`
    (`cos:commit:`), and `cos.draft` (`cos:draft:`).
-   **Edge kinds:** `cos.binds_loop`, `cos.uses_trigger`, `cos.owns_trigger`,
    `cos.tracks_commitment`, `cos.staged_draft`, and `cos.instance_of`.
-   **Tables & events:** `cos_*` tables (`cos_timers`, `cos_dedupe`,
    `cos_watermarks`, `cos_coalesce`, `cos_reactions`, `cos_budget_ledger`),
    `cos.*` events, `inbox:cos:*` topics, and `lease:cos:*` leases.
-   **Commands:** `cos.register_loop`, `cos.register_trigger`, `cos.control`,
    and `cos.draft_execute` (`owns_commands = ["cos.*"]`).

`cos` never mutates peer domain nodes (such as `task` or `flywheel_binding`)
directly, and contributing packages never write `cos:*` nodes directly.

## 2. Cross-Package `cos.toml` Registration

Contributing packages stay decoupled by shipping a regular, non-symlink
`cos.toml` sidecar (`schema_version = 1`, `<= 64 KiB`) and optionally declaring
`[[requires.entries]]` with `target = "protocol:cos@1"` and `optional = true`.

-   **Trust rings (server-assigned, never self-asserted):** `Ring1a` and
    `Ring1b` enter the catalog as `available` (`default_enabled = false`);
    `Ring2` and `Ring3a` enter as `pending_approval`; `Ring3b` and symlinked
    sidecars fail closed with `E_TAINT_BLOCKED`.
-   **Per-Scope opt-in:** Installing a package never arms a loop. Every
    `cos.toml` loop sets `default_enabled = false`, and enabling a
    `cos.loop_binding` (`enabled`, `approved_by`, `approved_sha256`,
    `stage_policy`) is restricted to verified human callers.
-   **No fourth cron parser:** `cos.toml` accepts opaque `schedule` strings on
    `listener_kind = "schedule"` triggers and delegates 5-field cron parsing to
    the scheduler package at binding time.

## 3. Reducible Loop Graph & Safety Invariants

`cos.toml` declares only static safety topology (no embedded expression DSL):

1.  **Bounded topology:** `1..=16` steps, unique `^[a-z][a-z0-9_]{0,31}$` IDs,
    every step reachable from `entry`, no dead-end steps, and at least one
    `allow_done = true` step (or `singleton_per_scope` with a `wait` step or
    `min_cooldown_ms >= 60_000`).
2.  **Reducibility:** Every DFS back-edge `u -> v` must target a `loop_header`
    step `v` that strictly dominates `u` (`v != u` and `v` dominates `u`).
    Multi-entry irreducible cycles, self-loops, and back-edges to non-headers
    are rejected. Natural-loop nesting depth is capped at `2`.
3.  **Bounds & budgets:** `max_iterations` in `1..=1000`, `min_cooldown_ms >=
    10_000`, `max_event_hops` in `1..=4`, and a non-negative relative
    `LoopBudget` converted into `ScopeBudget` via `started_at_ms + ttl_ms`.
4.  **Identity, taint & staged drafts:** Unattended loops run strictly as
    `agent_self`. `probe` steps require `door = "read"` and `agent` steps
    require `max_door = "read"` with zero direct write or shell tools.
    `actuate_draft` steps cannot be `entry` and require
    `requires_human_approval = true` and `execution_door = "one_way"`.
    `cos.draft` nodes enforce `cos:draft:` IDs, `sender_and_assignee_only`
    (keyed on `approver_principal`), and `reject_provenance:
    ["untrusted_data"]`; `cos.loop_run` enforces monotonic counters and
    non-regressing `hwm_trust_class`.
