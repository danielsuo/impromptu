---
name: verify
description: "Universal deterministic verification orchestrator and project-verifier authoring guide. Runs machine-executable stages via verify CLI (doctor, compile, test, mutants, stats), guides creating dedicated multi-stage verifiers (fail-fast deterministic ladder -> perf/RSS gate -> structured agentic panel), and hands off to Reviewer Agent."
---

# Verify

Universal deterministic verification orchestrator for any project. Dispatches
machine-executable stages via `verify` (`doctor`, `compile`, `test`, `mutants`,
`live`, `final`, `stats`). In Impromptu, invoke `./tools/verify/<stage>.sh`
directly; for projects using `./imp/` or `./verifiers/`, resolve the suite via
`verify path` or `verify <stage> --path`.

Once deterministic verification passes (100% green exit code), the unsubmitted
diff is handed off to a dedicated **Reviewer Agent** (or review skill) to audit
against `AGENTS.md` and engineering principles before review or mailing.

--------------------------------------------------------------------------------

## 1. Pre-flight lifecycle & upkeep

-   **Locate verifier suite**: run `verify path` (or `verify <stage> --path` /
    `verify edit [script]`) to inspect or edit verifier scripts.
-   **IF unconfigured**: run `verify init [path]` to scaffold `doctor.sh`,
    `compile.sh`, `test.sh`, and `mutants.sh` into `./imp/`.
-   **ELIF new issue or feature**: MANDATORY PRE-CODE UPKEEP before editing
    code:
    *   Locate suite (`verify path`), apply `AGENTS.md` writer hygiene &
        subtraction gates (reuse prior art, delete legacy/migrated copies in the
        same change, keep boundary/type safety and modular sizes), and encode a
        failing behavioral regression test before patching any bug.
    *   **`2x` shift-left loop**: Whenever a bug, false green, or review
        failure mode repeats twice, encode it as a fast (`< 1s`) deterministic
        check in `doctor.sh`, `compile.sh`, `test.sh`, `mutants.sh`, or
        `live.sh` at the real boundary. Never relax an existing verifier or
        replay assertion to silence a failure.
-   **FINALLY**: execute through the deterministic stages using `verify`. Run
    `verify stats` for execution metrics.

--------------------------------------------------------------------------------

## 2. Operational verification loops & execution gates

Execute verification across two loops with strict step-gating and scaling:

-   **Inner loop (< 5s, development iteration)**: run the narrowest affected
    target (`verify test <crate_or_target>`, `./tools/verify/test.sh --fast
    [target]`, or the single edited test target in the repo's active
    build/test runner) after each sub-step. **Never** run full-workspace
    sweeps, wildcard package-tree / `:all` builds, or cache-bypassing
    (`no-cache`) flags during inner-loop iteration.
-   **Single active runner & no redundant build/probe discipline**:
    *   **One active build/test runner**: Use ONE authoritative build/test
        runner per task (either the project's native test runner OR `verify` /
        `tools/verify/test.sh`). Never run `tools/verify/test.sh` redundantly
        over
        the same unchanged targets immediately after an equivalent native
        package test run unless cross-crate or workspace-level contracts also
        changed.
    *   **No redundant `build` + `test` pairs**: Do not execute a separate broad
        `build` (`:all` / `--workspace`) immediately before `test <target>`
        when the test command already compiles its dependencies.
    *   **No speculative toolchain probes or uncached sweeps**: Do not pass
        cache-bypass flags on unaffected targets, and do not spend turns running
        toolchain `info` / `shutdown` / `which` / `--help` probes unless a
        build or test command actually failed with an environment error.
-   **Strict step-gating**: never advance to Stage N+1 if Stage N fails (exit
    code != 0). Stop the line: diagnose, patch, and re-run Stage N (up to 5
    iterations) until green.
-   **Proportional scaling**:
    *   *Doc, typo, skill, or comment edits*: Stage 0/1 only (`verify doctor` /
        `verify compile`, or `./tools/verify/test.sh --fast` for
        docs/skills-only
        diffs; skip full workspace test suites).
    *   *Local bug fixes / isolated single-crate or single-package modules*:
        Stages 1 & 2 scoped to the **affected crate/package** (`verify compile`
        + `./tools/verify/test.sh --fast <target>` or the full affected
        package/crate test target) — do not run unrelated crates or
        multi-package workspace sweeps unless shared cross-crate code changed.
    *   *Plugin creation or single-plugin changes (`packages/<name>/`)*: Run the
        plugin's standalone `./packages/<name>/verifiers/verify.sh`—every plugin
        must ship behavioral `tests/` and an executable `verifiers/` script
        (`packages/<name>/verifiers/verify.sh`) covering manifest/boundary
        checks, compile, `clippy -D warnings`, and feature-aware tests with
        non-zero exit on failure (see `../create-package/SKILL.md` and
        `templates/`).
    *   *Features, cross-crate refactors, shared UI/SDK changes, public APIs*:
        Full deterministic pipeline (`verify doctor`, `compile`, `test`,
        `mutants`).
-   **Final green sweep mandate**: after addressing all fixes and finalizing VCS
    snapshots/uploads, execute **one** final uninterrupted run at the
    proportional scope (`verify test <affected_crate>` / scoped package test
    target for isolated single-package fixes; `verify final` for cross-crate,
    shared-UI, or architectural changes) before presenting work or requesting
    review. Reported verification receipts and commit SHAs must strictly
    post-date the final edit; never re-run an already-green suite repeatedly
    with zero intervening edits.

### Contract & Regression Check (Mandatory Before Handoff)

Before claiming completion or handing off to `@reviewer`, execute both checks:

1.  **Public API Contract grep & compile check**: Extract every exported symbol
    name, visibility (`pub`), type signature, flag, and subcommand from the
    task's `Public API Contract` (or acceptance criteria). Run `grep` / diff
    across modified files and compile (`verify compile`) to prove every required
    symbol and exact signature is present (catching missing re-exports or field
    mismatches before review).
2.  **Full affected package/crate regression run**: Run the **full affected
    package or crate test target** (`./tools/verify/test.sh <crate>`,
    `cargo test -p <crate>`, or the single affected package suite — **not**
    unrelated workspace packages unless shared cross-crate contracts changed,
    and never only `--test <new_test>` or `--filter <new_case>`). Isolated new
    unit tests miss regressions in existing sibling tests and shared fixtures.

--------------------------------------------------------------------------------

## 3. The deterministic verification stages

All stages are pure, machine-executable contracts (exit 0 on success): 0.
**Stage 0: Health check**: `verify doctor` (tooling, structural hygiene, and
boundary checks). Scale strictly to the §2 risk tier: isolated UI/doc/skill
inner-loop turns run `./tools/verify/pre_push_audit.sh --fast` plus diff-scoped
checks, while Rust, build/config, cross-crate, and pre-push/merge-train landings
run full `./tools/verify/doctor.sh --strict` +
`./tools/verify/pre_push_audit.sh --skip-tests` (reviewers audit fresh passing
receipts without duplicate re-runs). Run `agentic_audit.sh` (`verify agentic`)
out-of-band on periodic health sweeps or explicit architectural audits—never as
a mandatory blocker on every inner-loop turn. 1. **Stage 1: Compile code (<
2s)**: `verify compile` (build and type check). 2. **Stage 2: Run automated
tests (< 10s)**: `verify test` (and `verify test [target]`). Inspect paths with
`verify <stage> --path`. 3. **Stage 3: Mutation tests**: `verify mutants`
(diff-scoped mutation checks). 4. **Stage 4: Live E2E gate**: `verify live`
(optional `live.sh` in `./imp/`, automatically included by `verify final`).

--------------------------------------------------------------------------------

## 4. Handoff to Reviewer Agent

`verify` intentionally excludes subjective or prompt-based agentic review to
remain sub-15s, 100% reproducible, and zero-hallucination.

After `verify` passes 100% green and the Contract & Regression Check is
satisfied, hand the workspace diff off to a dedicated **Reviewer Agent** (or
`@reviewer`) running `review` (`../review/SKILL.md`) to audit against
`AGENTS.md` and the 24 principles in `../references/principles/*.md`.

--------------------------------------------------------------------------------

## 5. Authoring a Dedicated Project Verifier

When creating a dedicated project verifier CLI or expanding a project's
verification pipeline past the starter `./imp/` templates, encode these five
structural contracts:

### 5.1 Two-Phase Fail-Fast Ladder (Deterministic -> Perf/RSS -> Agentic)

-   **Stage ordering**: bracket project test tiers (smoke -> unit -> integration
    -> E2E parity) with **Stage 0** (sub-second structural, workspace, hygiene,
    and proof invariants) at the front and a **Perf & Memory Gate** (phase
    latency + OS peak RSS against baseline) before spending LLM tokens in the
    final agentic stage.
-   **Fail-fast with complete audit trail**: stop immediately on the first
    failing stage and record downstream stages as `SKIP("gated_by_stage_N")` in
    the output JSON so failure localization stays deterministic.
-   **Fail-closed Stage 0 & static scanners**:
    *   Guard against active or stale temporary overlays, lockfiles, and
        base-revision drift before launching builds.
    *   Capture **both `stdout` and `stderr`** (bounded to a short diagnostic
        tail) on linter failures; many linters write findings to `stdout` with
        empty `stderr`.
    *   Fail closed when a scoped static scanner discovers `0` matching source
        files (never silently pass an empty scan).
    *   In comment/string-stripping token scanners (e.g. proof-placeholder or
        forbidden-symbol checks), lex character literals (such as `'"'` and
        `'\''`) without breaking identifier primes (`x'`), and ban low-level
        kernel escape-hatch symbols alongside surface keywords; cover each edge
        case with unit tests.
-   **Fail-closed perf & baseline gating**:
    *   Allow explicit `skipped:<reason>` statuses only when expected and
        matched by the baseline; fail closed on `error:*`, unknown statuses,
        missing baseline cases, corrupt/unreadable baseline JSON (never swallow
        parse errors into `WARN`), or `ok -> skipped:*` downgrades.

### 5.2 Portable `--output-schema` Subset (Structured LLM Output)

-   Standard JSON Schema 2020-12 meta-keywords (`$schema`, `title`,
    `additionalProperties`, and often `minimum`/`maximum`) trigger HTTP 400
    rejections on strict OpenAPI / Gemini function-calling structured-output
    endpoints.
-   Restrict runtime `--output-schema` files strictly to the portable subset:
    `type`, `required`, `properties`, `items`, `enum`, and `description`.
-   Add a unit-test regression check banning `$schema`, `additionalProperties`,
    and `title` in every runtime prompt schema (reserve full JSON Schema
    meta-keywords for offline documentation schemas).

### 5.3 `E2BIG` (`ARG_MAX`) & Context-Window Bounding

-   Never pass raw VCS diffs directly in subprocess `argv` (`-p`).
-   Build bounded prompts with: (1) a compact changed-file header first, (2)
    unified diff hunks truncated cleanly on **UTF-8 character boundaries** to a
    hard byte cap (`<= 24–48 KiB`), and (3) a final hard prompt cap
    (`<= 64 KiB`).
-   Pass `--output-schema` by file path rather than inlining large JSON schemas
    on the command line.

### 5.4 Structured Verdict Lattice & Resilient Envelope Parsing

-   Use one uniform `PASS | WARN | FAIL | SKIP` verdict enum with a `worst()`
    lattice (`FAIL > WARN > PASS > SKIP`), exiting `0` on `PASS`/`WARN` and `1`
    on `FAIL`.
-   Parse LLM stdout resiliently across raw JSON, `{"ok": true, "output": ...}`,
    `{"response": "..."}`, fenced ```` ```json ```` blocks, and trailing JSONL
    lines.
-   Fail loudly at the boundary on `{"ok": false, ...}`, missing or empty rubric
    files (never silently degrade to placeholder instructions), or disallowed
    `SKIP` verdicts returned by LLM stages whose schema permits only
    `PASS | WARN | FAIL`.

### 5.5 Two-Part Agentic Stage (Universal Rubrics + Harsh Stakeholder Panel)

-   Split the final agentic stage into:
    *   **Part A (Universal Rubrics)**: engineering principles rubric + project
        charter/memory/invariants rubric.
    *   **Part B (Harsh Multi-Stakeholder Adversarial Panel)**: independent
        domain seats (e.g. core runtime, infra/scaling, workload owners, plus a
        workspace-matched language expert), each owning concrete non-negotiable
        P0 invariants.
-   Require each panel seat to emit structured JSON containing `seat`, `verdict`
    (`PASS | WARN | FAIL`), `summary`, `blocking_findings` (`severity`,
    `location`, `objection`, `invariant`), `memory_or_scale_risks`, and
    `required_changes`.
-   Expose `--panel-only` and `--seats <csv>` selectors so targeted seats can be
    re-run quickly without re-executing the full deterministic ladder.
-   **OSS vs. private preset boundary**: keep shared OSS verifier skills free of
    org-internal tools, hosts, RPCs, or paths; place org-specific build runners,
    result-link extractors, or internal review lenses exclusively in local or
    private project/skill configs.
