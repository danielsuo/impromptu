---
title: External Workflows Guide
status: landed
summary: Composing multi-step workflows externally over imp spawn and Context.
updated: 2026-12-22
---

# Impromptu Workflows Guide

**Workflows sit outside `impromptu/` as external scripts (or sets of scripts
wrapped in skills) calling `imp spawn` / `impromptu::spawn`.**

`impromptu/` contains **only** `core/` (pure minimal core + `impromptu::spawn`),
`plugins/` (`plugins/*`), `imp/` (`impromptu` + `:imp`), `ui/` (`impromptu_ui`
library exposed via `imp ui` / `imp --ui`), and `eval/` (`impromptu_eval` +
`:eval`). Multi-step workflows, DAGs, verification pipelines, and visual UIs are
**not** built into `imp/`—there is no `workflow/` crate, workflow DSL,
`workflow` CLI binary, `verify` crate, embedded `imp ui`, or control plane
inside `imp/`. Workflows compose externally above `imp/` as ordinary scripts (or
scripts wrapped in `SKILL.md` skills) calling `imp spawn` / `impromptu::spawn`,
and UIs sit out-of-process over `Store` and `imp serve`.

For the plugin authoring guide, see `plugins/README.md`. For the standalone
agent runtime CLI, see `imp/README.md`. For the repository roadmap and shipped
`impromptu::spawn` + `Context` surface, see `specs/README.md` and
`specs/architecture-roadmap.md`.

--------------------------------------------------------------------------------

## 1. Workflows Over `impromptu::spawn` + `Context`

Rather than embedding a workflow engine inside `imp`, external scripts or host
code (shell, Python, TypeScript, or Rust) orchestrate bounded agent invocations
over one typed boundary (`imp/src/spawn.rs`, `specs/architecture-roadmap.md`):

```rust
impromptu::spawn::<In, Out>(&ctx, input) -> Result<Out, String>
// or via transport-agnostic Target / `imp spawn` CLI:
impromptu::spawn_target::<In, Out>(&target, input, ctx?) -> Result<Out, String>
```

-   **Typed I/O via `JsonSchema`**: `schemars::JsonSchema` and `schema_for`
    (`imp/src/tool.rs`) generate standard inline JSON Schemas for tool
    contracts. `impromptu::spawn` uses that same `JsonSchema` machinery to
    inject a terminal `return_output(Out)` tool so multi-turn tool use and
    validated structured output compose without ad-hoc text parsing.
-   **Plain host control flow and state**: Sequential steps, `if`/`else`
    branches, bounded `for` retries, concurrent `join!` / `gather` fan-out,
    timers, and interactive user I/O (`stdin`, UI prompts) live in ordinary host
    code. Your host variables *are* the workflow state passed into the next
    `spawn`'s `In`—no framework state container, embedded expression evaluator,
    or human-specific spawn wrapper is needed.
-   **Optional `Context` carrier**: Bare `impromptu::spawn` takes no ceremony
    for one-offs. Pass an optional `Context` when cross-cutting policy spans
    multiple spawns: linked trajectory `Tape`s (`plugins/tape/src/lib.rs`) under
    a shared `trace_id`, shared token/cost budgets, deadlines, cancellation
    tokens, `source_factory` watchers, or host persistence plugins.
-   **`Tape` stays per-agent, not per-workflow**: `Tape`
    (`plugins/tape/src/lib.rs`) records one execution for debugging and
    deterministic `imp replay`. Workflow durability—if a host ever wants
    crash-resume across hours—lives in the caller's own ledger, keeping `imp`
    stateless across one-shot spawns (and letting persistent `keep_alive: true`
    agents coordinate via shared `Store` and `agent://<id>` `emit_event`
    messages).
-   **Transport-agnostic targeting**: Local ephemeral spawns run in-process or
    as `stdio` subprocesses with zero port allocation, server lifecycle, or
    local auth overhead (making `imp spawn -p` a thin CLI caller over
    `impromptu::spawn`, while `Context::run` (`ctx.run()`) and
    `keep_alive: true` spawns serve long-lived daemon/actor loops). Persistent
    or remote agents use `http://`, `https://`, or `unix://` (`NetEvents` in
    `plugins/net/src/lib.rs`, plus optional `imp serve`).
-   **Polyglot bindings over JSON Schema**: Non-Rust callers keep full static
    typing across the boundary by sending JSON Schema derived from host types
    (for example, a Python `BaseModel` or `dataclass`), letting
    `impromptu::spawn` enforce `return_output` against that schema and
    validating the returned JSON back into the host type.
-   **Declarative specs sit on top of code**: If a UI or config surface ever
    needs a static DAG spec, compile it down to `impromptu::spawn` invocations
    on top of the code API instead of forcing general control flow into YAML or
    TOML.

> **Status note**: Today, `imp/` ships `Context`, `Context::run`,
> `impromptu::spawn`, transport-agnostic `Target` / `impromptu::spawn_target`
> (`local`, `stdio://`, `http(s)://`, `unix://`), `JsonSchema` / `schema_for`
> (`imp/src/lib.rs`), `keep_alive` + `agent://<id>` persistent actors, and
> `ctx.route` (`imp/src/lib.rs`); `plugins/` ships `ShellTools` and
> `LoopBreaker` (`plugins/shell/src/lib.rs`), `Skills`
> (`plugins/skills/src/lib.rs`), `NetEvents` (`plugins/net/src/lib.rs`,
> including `/spawn` alongside `/events`), `StoreAdapter` / `StoreRouter`
> (`plugins/store/src/lib.rs`), `CompactingModel` / `Compaction`
> (`plugins/compaction/src/lib.rs`), and `Tape` / standalone tape replay
> (`plugins/tape/src/lib.rs`); and `imp/` exposes
> `imp spawn [--target ... | --stdio] [--keep-alive]`, `imp serve`,
> `--store <PATH>`, `--output-format json|jsonl`, and `--output-schema`. All
> multi-step workflows (scripts or sets of scripts wrapped in skills) and any
> visual UIs or control planes sit outside `impromptu/`.

--------------------------------------------------------------------------------

## 2. `SKILL.md` Checklists vs. Code Workflows

Strong models follow `SKILL.md` checklists (`plugins/skills/src/lib.rs`)
reliably for everyday engineering tasks, so most workflows should **not** be
rewritten in code prematurely. Promote a checklist to a code workflow over
`impromptu::spawn` only when you need hard guarantees that prompt checklists
cannot hold:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Dimension | `SKILL.md` Checklist | Code Workflow (`code + impromptu::spawn`) |
| :--- | :--- | :--- |
| **Authoring & adaptation** | **Wins:** edits in seconds; improvises around unexpected environment glitches (full `/tmp`, non-standard flags). | Requires code/tests; rigid around unforeseen environment edge cases unless delegated to an `impromptu::spawn`. |
| **Hard gates & flags** | **Weakness:** under long-context pressure, models still drop flags, skip steps, or cite stale test runs. | **Wins:** never skips a stage, drops a required flag, or fudges an exit code. |
| **Context & bias** | Caller carries accumulated debug noise and author bias into self-review and fix attempts. | Fresh `impromptu::spawn` per attempt or auditor isolates context and preserves independent judgment. |
| **Latency & cost** | Sequential LLM round-trip for every deterministic shell command and exit-code check. | Deterministic steps burn `0` LLM tokens; independent `impromptu::spawn` checks run concurrently. |
| **CI / headless reuse** | Requires an active top-level agent session. | Runs identically in local dev, headless CI, cron jobs, or inside a worker turn. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### Practical Rule & Hybrid Pattern

-   **Keep exploratory and adaptive tasks in `SKILL.md`**: Anytime judgment,
    ad-hoc troubleshooting, or frequent prose iteration dominates, a skill is
    faster to maintain and more resilient to surprises.
-   **Promote to external scripts + `imp spawn` / `impromptu::spawn` for gates,
    isolation, or concurrency**: Use an external script (or set of scripts)
    calling `imp spawn` / `impromptu::spawn` when a sequence must enforce strict
    step-gating, isolate auditor/fixer context, parallelize checks, or run
    headlessly in CI.
-   **Wrap the external workflow scripts in a thin `SKILL.md`**: You get both
    worlds by keeping the scripts outside `impromptu/` and wrapping them in a
    minimal `SKILL.md` telling agents *when* to run them—zero fragile multi-step
    bash checklists in prose, and structured JSON/exit verdicts returned to the
    caller.

--------------------------------------------------------------------------------

## 3. Illustrative External Pattern: `verify`

Verification (`verify`) illustrates how external scripts (wrapped in a thin
`SKILL.md`) compose deterministic stages with `imp spawn` / `impromptu::spawn`
outside `impromptu/`:

1.  **Deterministic shell stages (`0` LLM tokens)**: An external script executes
    `doctor` → `compile` → `test` → `mutants` → `live` sequentially with strict
    step-gating. Any non-zero exit halts progression immediately—zero tokens
    spent steering shell commands or parsing exit codes, and zero chance of
    skipping a stage or advancing past a failure.
2.  **Bounded fix loop with fresh context**: When stage `N` fails, a bounded
    loop (`for _ in 0..5`) invokes `imp spawn` /
    `impromptu::spawn::<FailureReport, FixSummary>` with only the failing log
    slice, current diff, and prior attempt notes, then re-runs from the failing
    stage. Fresh context avoids context rot from hundreds of kilobytes of
    compiler output (while `Context` can still link `Tape`s under one `trace_id`
    or pass a `Tape` explicitly if continuity is needed).
3.  **Parallel audit gate with independent judgment**: Once every deterministic
    stage is green, the script fans out concurrent `imp spawn` /
    `impromptu::spawn::<Diff, Audit>` checks (principles adherence, boundary
    hygiene, test-oracle strength). Each auditor sees only the clean diff, stage
    receipts, and rubric—never the coder's debugging history.
4.  **Thin `SKILL.md` surface**: Interactive agents load a short `SKILL.md` that
    invokes the external scripts and passes the final green diff to review,
    while CI invokes the exact same scripts headlessly.

Illustrative external caller shape over `impromptu::spawn` + `Context` (the same
boundary is exposed over CLI as
`imp spawn --output-schema ... --output-format json -p ...`):

```rust
let mut ctx = Context::new(model);
ctx.set_trusted("trace_id", run_id);
for stage in [Stage::Doctor, Stage::Compile, Stage::Test, Stage::Mutants] {
    for attempt in 0..5 {
        match run_stage(stage) {
            Ok(_) => break,
            Err(report) if attempt < 4 => {
                let _fix: FixSummary =
                    impromptu::spawn_target(&fixer, report, Some(&ctx)).await?;
            }
            Err(report) => return Err(report.into()),
        }
    }
}
let (principles, boundaries, oracles): (Audit, Audit, Audit) = tokio::try_join!(
    impromptu::spawn_target(&principles_auditor, diff.clone(), Some(&ctx)),
    impromptu::spawn_target(&boundary_auditor, diff.clone(), Some(&ctx)),
    impromptu::spawn_target(&oracle_auditor, diff, Some(&ctx)),
)?;
```

--------------------------------------------------------------------------------

## 4. Keeping This Document Updated

Whenever `impromptu::spawn`, `Context`, `JsonSchema`, or `specs/` workflow
guidance changes:

1.  Update the API status note and signatures in Section 1 to match `imp/src/`
    and `specs/README.md`.
2.  Keep this document strictly open-source pure with zero internal host, RPC,
    or product-specific references.
