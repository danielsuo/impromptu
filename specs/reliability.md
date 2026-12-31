---
title: Reliability Engineering Stack
status: draft
summary: Five reliability levers, action items, and scoreboard metrics.
updated: 2026-12-30
---

# Reliability Engineering Stack

First principles, 5 mechanical levers, concrete Impromptu action items, and five
falsifiable scoreboard metrics that harden execution reliability from the
substrate up so user trust is earned rather than guessed.

-   **User trust journey & earned autonomy:** See [`trust.md`](trust.md) for
    calibrated reliance, the Day 1 -> Week 4 ladder (Rungs 0–5), risk-shaped
    doors (`@imp/doors`), and the Impromptu Widgets trust loop.
-   **Release-gating benchmarks & eval harness:** See [`evals.md`](evals.md) for
    `tools/eval/` triad suites, two-tier `gates` vs. `scorers`, multi-candidate
    SxS
    matrices, and trajectory-mined bundle hygiene.

--------------------------------------------------------------------------------

## 1. First Principles: Why Agentic Systems Are Unreliable by Default

1.  **Compound error math:** A `95%`-reliable step chained `20` times succeeds
    only `0.95^20 = 36%` of the time. Even a `99%`-reliable step fails `~18%` of
    the time across a `20`-step workflow.
2.  **Probabilistic glue doing deterministic jobs:** Whenever an LLM is
    responsible for orchestration, lock handling, state transitions, formatting,
    or safety gates, a `100%` deterministic invariant collapses into a `~95%`
    roll of the dice.
3.  **Silent failure & prompt rot:** Without hard checks, broken outputs look
    fluent, state drifts quietly across transcripts or local caches, and
    patching bug `B` in prose silently regresses bug `A`.

Reliability and trust lock together as two coupled halves: **Reliability**
drives real failure rates down through deterministic machinery (Levers 1–5
below), and **Trust** ([`trust.md`](trust.md)) makes those verifiers, receipts,
undo paths, and track records legible so users can safely step up autonomy.

--------------------------------------------------------------------------------

## 2. The Five Mechanical Levers (and Impromptu Action Items)

*Priority legend matches [`specs/README.md`](README.md): `[P0]` critical /
next-up, `[P1]` high-value follow-up, `[P2]` exploratory.*

### Lever 1 — Shrink the Probabilistic Surface (Code & Grammars > Prompts)

Move every invariant possible out of prompts and into **types, closed schemas,
and Rust state machines**. Every invariant shifted left into deterministic code
jumps from `~95%` to **`100%`**.

-   **Live at HEAD:** `core/` C0 single-event write-before-emit
    (`core/src/kernel.rs`), closed-vocabulary `ViewSpec` JSON
    (`clients/web/core/view_spec.ts`) + `clients/web/src/surface_verify.rs`, deterministic
    `ToolPolicy` + taint clamping (`packages/services/src/policy/`),
    `packages/turn/` step loop, and `tools/verify/doctor.sh --strict` invariant
    gates.
-   **`[P0]` Grammar-constrain & schema-lock agent-generated surfaces:** Enforce
    strict JSON Schema / `ViewSpec` validation at every `ui_construct`,
    `[[tools]]`, and `plugin.toml` boundary (`clients/web/src/surface_verify.rs`,
    `core/src/plugin/`), eliminating prompt-only formatting and layout rules.
-   **`[P0]` Close deterministic dispatch, retry & model-routing state machines
    in Rust:** Complete `StepDecision::{Retry, Park, Fail}`
    (`packages/turn/src/step.rs`, `packages/turn/src/turn/`) and `ModelRouter` /
    `QuotaGuard` / `Context::fork` model
    inheritance (`packages/models/`, `packages/swarm/`) so failover, slot swaps,
    and retry budgets never depend on prompt adherence.
-   **`[P1]` Shift recurring review catches left into
    `tools/verify/doctor.sh`:**
    Whenever code review or an incident catches the same structural invariant
    twice, encode it as a sub-second check in `tools/verify/doctor.sh` or
    `imp/tests/architecture_test.rs` and delete the redundant prompt prose
    (`specs/code-style.md`).

### Lever 2 — Fast Fail-Closed Verification Ladders (Catch Before Blast Radius)

Stack cheap-to-expensive deterministic checks before any output reaches durable
state or the user: `schema/syntax (<50ms)` -> `type/unit/doctor (<5s)` ->
`isolated sandbox/canary (*scratch*, ephemeral port)` ->
`live /readyz + smoke probe`. Crucially, strengthen **oracle quality**
(behavioral assertions and mutation testing), not just line coverage, so checks
cannot pass on broken logic.

-   **Live at HEAD:** Four-stage `tools/verify/` pipeline (`doctor.sh --strict`
    ->
    `compile.sh` -> `test.sh` -> `mutants.sh`), fail-closed browser CDP
    (`IMP_REQUIRE_CDP=1`), `Store::simulate_scratch` / `/api/inspect/scratch`,
    and `AutoUpdateRunner` (`packages/services/src/auto_update.rs`).
-   **`[P0]` Strengthen behavioral oracles & mutation testing (`mutants.sh`):**
    Require Two-Edit behavioral tests (fail when behavior breaks, pass when
    internals refactor) and run `cargo mutants --in-diff`
    (`tools/verify/mutants.sh`) across `core/`, `packages/services/src/policy/`,
    `state/store/`, `packages/turn/`, and `packages/swarm/` so tautological
    tests cannot pass on mutated logic.
-   **`[P0]` Enforce fail-closed canary & pre-swap promotion gates:** Require
    candidate `--build-info` smoke, isolated ephemeral `/healthz` + `/readyz` +
    `/api/state` + `/api/models` + `/` probes, staging/demo canary checks
    (`specs/flywheel.md`), and fail-closed `401`/`403` mid-turn busy checks
    before any live binary or asset swap (`specs/self-hosting-tiers.md`).
-   **`[P1]` Refuse false-green skipping & attach `ProofReceipt`s:** Never allow
    silent check skips (`IMP_REQUIRE_CDP=1` pattern) and bind exact
    `checks_run`, `checks_skipped`, and `exit_codes` into typed `ProofReceipt`s
    on task and widget outcomes (paired with [`trust.md`](trust.md)).

### Lever 3 — Failure Containment & Clean Recovery (Make Retries Safe & Cheap)

Assume models, networks, and locks *will* fail — design so failure never
corrupts durable state: isolated per-task workspaces, atomic CAS writes in
`Store`, idempotent operations, an explicit transient-vs-permanent error
taxonomy, bounded concurrency, and automatic rollback/reaping of orphaned
workers and background jobs.

-   **Live at HEAD:** `Store` CAS `Precondition` / `CommitOp`, PGID process
    reaping (`packages/swarm/src/process.rs`), `StructuredModelError`
    (`packages/turn/src/policy.rs`), `ProtectedWrites` (`state/store/`), and
    `packages/workspace/` (`GitWorktree`, `TempDir`).
-   **`[P0]` Codify a transient-vs-permanent error taxonomy:** Separate
    retryable transient faults (rate limits, timeouts, transport drops, and lock
    contention exiting with `EX_TEMPFAIL` = `75`) from permanent schema, auth,
    or policy errors across `TurnRetry`, `QuotaGuard`, `SpawnLimits`, and
    sync/canary runners so transient lock contention retries cleanly without
    tripping circuit breakers or masking real bugs.
-   **`[P0]` Eliminate lock contention & race windows in background
    automation:** Audit sync locks, staging swaps, and `Store` CAS preconditions
    (`specs/flywheel.md`) so concurrent audits and candidate syncs serialize
    cleanly with bounded waits and stale-lock recovery.
-   **`[P0]` Ship SHA-256 `.lkg` / `.lkg.prev` rollback + `VACUUM INTO`
    pre-migration snapshots:** Deliver two-level verified rollback and `N-1`
    backward-compatible `Store`/`Tape` schemas (`specs/self-hosting-tiers.md`),
    plus automatic `packages/automations/` job reaping when owning widgets,
    windows, or
    actors are deleted ([`blocks.md`](blocks.md)).
-   **`[P1]` Bound concurrency, path locks & external side-effect keys:** Keep
    `SpawnLimits`, `AttentionCap`, and `TaskDag` path locks strict, isolate
    multi-agent edits in `packages/workspace/`, and defer external `OneWay`
    actions to post-commit `.after` hooks with idempotency keys.

### Lever 4 — Context & State Hygiene (Eliminate Silent Drift)

Keep canonical truth in **`Store`** (never scattered across chat transcripts or
fragile local caches), feed minimal bounded slices to models, isolate untrusted
inputs from instructions (taint clamping), and ban silent fallbacks.

-   **Live at HEAD:** `Store` (`Node`, `Edge`, `StoreEvent`, `store_table!`),
    `clampTaintedManifest` / `STATE_POLICY_TAINT`
    (`packages/services/src/policy/`), `packages/compaction/`, and
    `specs/code-style.md` banning silent `.unwrap_or_default()` on config or
    file parses.
-   **`[P0]` Ban silent model, config & state fallbacks:** Audit `ModelRouter`,
    `Context::fork`, `core/src/config.rs`, and UI state projectors so model-slot
    resolution (`Message.model`), config loads, and `Store` reads fail loudly or
    surface crisp degraded-state banners — never silently running one model
    while displaying another or masking missing config with defaults.
-   **`[P0]` Enforce `Store`-canonical state & untrusted-data isolation:** Keep
    widget inputs, task/goal DAGs, and session branch state
    (`packages/models/src/virtual_model.rs`) canonical in `Store`, and enforce
    `<untrusted_data>` framing plus Ring 2/3b taint clamping
    (`specs/concentric-trust-rings.md`) before untrusted diffs or threads reach
    tool-enabled turns.
-   **`[P1]` Preserve deterministic compaction `Receipts` & bounded schemas:**
    Extract exact IDs, file paths, commit hashes, and command outcomes via
    deterministic regex `Receipts` across `packages/compaction/`, and defer
    non-core MCP/plugin tool schemas behind `auto:N` thresholds so context
    windows stay lean and drift-free.

### Lever 5 — The One-Way Reliability Ratchet (Capture -> Eval -> Gate -> Prove)

Reliability compounds monotonically only when every real failure becomes a
permanent test. Whenever a user clicks `Undo` or `Fix with Impromptu`, a
reviewer catches a `P0`/`P1`, or a canary trips:

1.  **Capture** the exact trajectory or failure into `tools/eval/`
    (`<task-id>/TASK.md` bundle) or a deterministic Rust/CDP regression test.
2.  **Gate** future model, prompt, and harness upgrades against that regression
    suite (coordinated with [`evals.md`](evals.md)).
3.  **Prove** reliability continuously using the five hard scoreboard metrics
    below.

-   **`[P0]` Automate failure-to-regression capture:** Route every `TwoWay`
    undo, `Fix with Impromptu` trigger, `ReviewGate` `P0`/`P1` rejection, canary
    rollback, and `packages/insights/src/friction.rs` loop into reproducible
    eval
    tasks or unit/CDP tests before closing the incident.
-   **`[P1]` Gate promotions on the 5 reliability metrics:** Wire `TraceDb`,
    `EvalRecord`, and `Store` outcomes into `clients/web/src/api_observatory.rs` and
    `eval telemetry` (`tools/eval/`) so regressions in any scoreboard metric
    block
    tier or model promotion automatically.

--------------------------------------------------------------------------------

## 3. Reliability Scoreboard: Five Hard Metrics

Track these five falsifiable metrics sliced by
`(model, role, capability_scope, task_kind)` alongside
`Abstention & Uncertainty Calibration` in [`trust.md`](trust.md):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Metric | Definition | Direction / Target | Primary Telemetry Source |
|---|---|---|---|
| **1. `Pass@1`** *(First-Try Verifier Pass Rate)* | `%` of tasks passing deterministic `tools/verify/` on initial handoff without human intervention. | **Rising** (`>= 90%` on scoped tasks) | `tools/verify/`, `EvalRecord`, `Store` task transitions |
| **2. `False-Green Escape Rate`** | `%` of runs marked complete that subsequently fail an independent check, trigger `.lkg` rollback, or reopen. | **Drive to `0%`** | `ReviewGate`, `.lkg` rollbacks, `specs/flywheel.md` reopenings |
| **3. `Verifier Catch Rate`** | `%` of defects intercepted by `doctor.sh` / `test.sh` / `mutants.sh` / `ToolPolicy` / canary *before* reaching the user or shared tier. | **Rising** (shift catches left) | `tools/verify/`, `ToolAuthorizer`, canary probes |
| **4. `Undo / Correction Rate`** | Rate of `TwoWay` undos, `RepeatedUserCorrection` events, and `ReviewGate` rejections per `100` tasks. | **Falling** (`< 5%` on delegated scopes) | `packages/insights/src/friction.rs`, `@imp/doors`, `ReviewGate` |
| **5. `MTTR`** *(Mean Time to Safe Recovery)* | Elapsed time from fault or canary failure to clean rollback (`.lkg`, `TwoWay` undo, or worker reap). | **Falling** (`< 60s` automated rollback) | `AutoUpdateRunner`, `packages/swarm/src/process.rs`, `TraceDb` |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->
