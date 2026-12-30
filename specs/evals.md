---
title: Evaluations & Benchmarking
status: draft
summary: Release-gating regression suites, benchmarks, and eval-bundle hygiene.
updated: 2026-12-30
---

# Evaluations & Benchmarking

Human-gated benchmarks, regression suites, rework-efficiency telemetry, and
eval-bundle hygiene under `tools/eval/` (paired with the One-Way Reliability
Ratchet
in [`reliability.md`](reliability.md)).

--------------------------------------------------------------------------------

## Evaluations (`Requires human thinking`)

-   **`[P0]` Harness & multi-agent triad regression suites (`tools/eval/`)**:
    Define
    the canonical release-gating regression benchmark over `tools/eval/`
    (`tasks × candidates × trials` sparse grid with SHA-256 `spec_hash`
    immutability and paired-intersection `eval compare`) covering single-agent
    (`imp run`) and 3-agent `Store` triad (`lead` + `worker` + `reviewer`)
    workflows across `code`, `agentic`, and `response` `TaskKind`s — deciding
    release acceptance thresholds (pass rate, regression budget, trial count
    `k`, timeout/flakiness policy, and CI vs. manual run cadence).
-   **`[P0]` Post-refactor architecture benchmarks
    (`architecture-roadmap.md` #1–#4: `ModelRouter` / `QuotaGuard`, `inproc://`
    warm forks, `packages/workspace/`, `advisor`)**: Build targeted end-to-end
    eval suites measuring whether the shipped and queued architecture changes
    improve task completion, latency, and cost in practice: `ModelRouter`
    failover and `QuotaGuard` recovery under synthetic `429`/throttle faults,
    `inproc://` warm `Context::fork` + ephemeral `:memory:` `Store` overhead vs.
    `proc://` subprocess spawns, non-prescriptive `packages/workspace/` worktree
    isolation vs. shared `cwd`, and mid-turn `advisor` consultation +
    branch-local cache-sticky virtual-model routing — tracking `tokens_in`,
    `tokens_cached`, `tokens_out`, `cost_usd`, `turns`, and wall time alongside
    `eval compaction-bench`.
-   **`[P0]` Swarm performance, ways-of-working & rework-efficiency evaluation
    (`tools/eval/`, `packages/swarm/`)**: Continuously measure and audit how the
    multi-agent swarm operates in practice — turning operational telemetry and
    before/after workflow ablations into repeatable evals (pairing measurement
    here with enforcement policy under [`swarm-and-pm.md`](swarm-and-pm.md)):
    -   *First-pass acceptance & rework taxonomy*: Track R1 pass rate,
        multi-round bounce rate, and a structured rejection taxonomy across task
        slices and model tiers; empirical audits show `~78%` of review
        rejections stem from real bugs or missing edge-case/test-oracle coverage
        versus only `~2.6%` P2/P3 nits, demonstrating that higher worker model
        tier alone does not cure underspecified edge cases.
    -   *Stage-by-stage cycle-time funnel*: Measure median/P90 wall-clock
        latency per `Store` lifecycle stage
        (`queued -> active -> review -> rework -> merged`) plus draft-to-merge
        attribution, isolating where end-to-end delivery time actually burns.
    -   *Reviewer-queue & routing efficiency*: Audit reviewer-queue
        concentration and sequential multi-pass (`2/2`) bounce tails against
        single-pass (`1/1`) tier-matched routing and pre-coding edge-case sanity
        checks on complex specs.
    -   *Workspace, build-cache & slicing overhead*: Quantify cold-start
        workspace and build-cache compile latency, redundant worker+reviewer
        test re-runs, local host CPU/swap contention, and serial mega-task or
        rebase locks — benchmarking them against small disjoint task slices,
        warm shared build caches (e.g., `sccache` and warm worktrees), remote
        worker pools, and 30s pre-review self-diff audits.
    -   *Shift-left gate coverage & operational waste*: Track the share of
        review findings caught pre-review by fast deterministic verifiers and
        linters (empirically `~53%` catchable shift-left), early draft/branch CI
        verification latency, and ongoing fleet waste (unmerged approved
        backlog, idle worker/model-tier capacity, and leaked background or test
        processes).
-   **`[P1]` Ongoing & one-off experiment design (`tools/eval/`,
    `packages/swarm/`)**:
    Define how to set up, run, and interpret both ongoing and one-off
    experiments over the `tools/eval/` harness and multi-agent swarms (building
    on
    `eval run`, `eval grid`, `eval compare`, and `eval telemetry` without
    duplicating the release-gating suites above):
    -   *Ongoing experiments (continuous / scheduled / regression)*: Decide
        cadence, triggers (per-release, scheduled, canary, and soak runs),
        rolling baseline windows, drift and regression alerting, and spend/quota
        budgets for tracking harness, model, and swarm health over time.
    -   *One-off experiments (controlled A/B, ablations & sweeps)*: Define a
        lightweight protocol for hypothesis-driven runs — single-variable A/B
        comparisons, feature/prompt/skill ablations, and parameter or policy
        sweeps (concurrency, routing, compaction, retry/timeout, and review
        policy) — with upfront stopping criteria, keep/discard decisions, and
        isolation from live workloads.
    -   *Core metric dimensions*: Standardize comparable metrics across
        single-agent (`imp run`) and multi-agent swarm runs covering reliability
        (paired with the [`reliability.md`](reliability.md) scoreboard,
        timeout/error/abort rates, and recovery), throughput (tasks completed
        per wall-clock hour, concurrency scaling, and queue saturation), latency
        (median/P90/P99 cycle time and per-phase breakdown), cost and token
        efficiency (`tokens_in`, `tokens_cached`, `tokens_out`, `cost_usd`,
        `turns`, and cost per accepted task), and quality (pass rate,
        rubric/scorer outcomes, and rework/escape rates).
    -   *Statistical rigor & variance control*: Specify trial-count (`k`)
        sizing, paired shared-task comparisons, interleaved or randomized arm
        execution to control for provider latency and rate-limit drift,
        confidence intervals and minimum detectable effect, and handling of
        flaky tasks, retries, and infra-error censoring.
    -   *Reproducibility, pinning & artifact retention*: Pin harness/binary
        revision, candidate config (`candidates/<id>.toml`), model version,
        prompts/skills, task-bundle `spec_hash`, and execution conditions
        (isolated workspaces, concurrency limits, cold vs. warm cache posture,
        and synthetic fault injection), and decide retention and comparison
        conventions for experiment specs, `results.jsonl`, and
        `<trial_dir>/trajectory.jsonl`.
-   **`[P1]` Two-tier eval verdicts: binary `1.0` CI `gates` vs. bounded
    `{ min, max }` `scorers` (`tools/eval/`)** *(Source: Mastra eval
    gates/verdicts)*:
    Extend `TASK.md` frontmatter and `EvalRecord` (`tools/eval/src/lib.rs`,
    `tools/eval/src/report.rs`) to split deterministic binary `1.0` pass/fail
    `gates`
    (compilation, tests, lint/audit exit codes) from bounded `{ min, max }`
    continuous or rubric `scorers` (`passed | scored | failed`), deciding how
    `eval report` and `eval compare` aggregate multi-metric scores,
    `$EVAL_RUBRIC_FILE` judge verdicts, and partial-credit regressions without
    masking hard gate failures.
-   **`[P1]` Multi-candidate SxS harness & model evaluation matrix (`eval grid`
    / `eval compare`)**: Standardize candidate matrix dimensions
    (`candidates/<id>.toml`: `runner`, `model`, `revision`, `skills`, `config`),
    paired variance / significance rules across `--trials k`, a shared
    terminal-state failure taxonomy (pass, test fail, timeout, setup/infra
    error, loop-breaker abort), and reproducible binary/source pinning so
    Impromptu harness revisions and model tiers compare apples-to-apples over
    sparse grids.
-   **`[P2]` Continuous trajectory-mined eval bundle curation & contamination
    hygiene**: Design a repeatable OSS workflow for distilling real multi-turn
    failures, review-rework rounds, and preserved `<trial_dir>/trajectory.jsonl`
    tapes into self-contained `<task-id>/TASK.md` bundles (with explicit public
    API contracts, held-out verification tests, and `rubric` checklists), paired
    with task lifecycle governance (`retired.txt`, quarantine rules for flaky or
    underspecified tasks, and train/eval contamination checks).
