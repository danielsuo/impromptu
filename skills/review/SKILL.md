---
name: review
description: >-
  Reviews code diffs, commits, branches, or PRs against all 24
  poteto engineering principles (references/principles.md), domain invariants,
  behavioral test oracle strength, and verification proof. Auto-triggers on
  "review", "/review", "code review", "review my changes", "review PR",
  "review diff", or post-verify Reviewer Agent handoffs.
argument-hint: "[diff target, commit, branch, or CL]"
tags:
  - code-review
---

# Review

Adversarial, high-signal code and architecture review grounded in the 24 poteto
engineering principles ([`references/principles.md`](references/principles.md)).
Evaluates whether a change solves the right problem at the right boundary with
minimal surface area, unrepresentable invalid states, behavioral tests, and
direct execution proof.

--------------------------------------------------------------------------------

## 1. Execution Mode & Full-Context Gathering

1.  **Fresh-Context Isolation**:
    -   When triggered as a post-`verify` gate by an authoring agent, run in a
        **fresh-context subagent** (or dedicated `@reviewer` agent) so the audit
        is unanchored from author sunk cost.
    -   When invoked directly by the user (`/review`), audit the requested diff,
        commit, branch, or CL in place.
2.  **Never Review Blind Hunks** (`[Principle: never-block-on-the-human]`):
    -   Read the complete diff (`git diff`, `hg diff`, `jj diff`, or equivalent
        VCS diff) **plus surrounding file context**, callers, types, `SPEC.md`,
        `GLOSSARY.md`, `docs/adr/`, and `./verifiers/` (or `verify path`).
    -   Look up facts in the codebase yourself; never ask the author questions
        the repository already answers.
3.  **Scoped Reviewer Verification (Audit Fresh Receipts Before Re-Running)**
    (`[Principle: prove-it-works]`, `[Principle: subtract-before-you-add]`):
    -   First check whether the author supplied **verbatim, post-final-edit
        `exit 0` receipts** covering the full affected package/crate (and
        confirm no workspace files were modified after those receipts).
    -   **When fresh post-final-edit receipts exist**: do **NOT** re-run the
        entire workspace suite, wildcard / `:all` builds, full
        `verifiers/test.sh`, or cache-bypassing (`no-cache`) flags. Run
        **only targeted delta/regression verification** (e.g.,
        `./verifiers/test.sh --fast <target>`, the specific new/changed test
        target with normal caching, or `doctor` / `compile` static checks on
        docs/skills-only diffs).
    -   **When to run the full affected package suite**: only if author receipts
        are missing, pre-date the final edit, ran only a narrow `--filter`
        instead of the affected package suite, or are contradicted by the diff.
    -   **Single runner & no redundant builds**: use one active test runner per
        review, and do not run `build <all>` separately before `test`.

--------------------------------------------------------------------------------

## 2. The 5 Review Lenses (All 24 Poteto Principles)

Load [`references/principles.md`](references/principles.md) (and read full
manuals in `../references/principles/<slug>.md` or
`$(find-skills-root --global)/references/principles/<slug>.md` when deep-diving
a violation). Audit every change across all five lenses:

### Lens 1 — Premise, Subtraction & First Principles

-   **`attack-the-premise`**: Does this solve the real problem, or build
    machinery around a broken assumption or symptom workaround? Ask whether the
    feature/layer should exist at all.
-   **`subtract-before-you-add`**: Were flags, config keys, extra parameters,
    wrapper layers, or speculative guards added without observed need? Did
    deletion happen before construction? Flag dead stubs left behind.
-   **`laziness-protocol`**: Did the author hand-roll a parser, retry loop,
    helper, or mini-framework where a stdlib primitive, existing repo helper, or
    5-line function already works?
-   **`redesign-from-first-principles`**: Was the new requirement integrated
    across types, invariants, and docs as if foundational from day one, or
    bolted onto the old shape with special-case branches?
-   **`exhaust-the-design-space`**: On architectural or UX-feel decisions, did
    the change settle on the first working option instead of evaluating sharper
    alternatives?
-   **`experience-first`**: Weigh ergonomics from the consumer's and next
    maintainer's perspective — tight core loop, clear error states, zero
    implementation-convenience leaks.
-   **`foundational-thinking`**: Are load-bearing types, schemas, and invariants
    fixed before piling features on top of debt?

### Lens 2 — Domain Model, Types & Boundaries

-   **`model-the-domain`**: Are invalid states unrepresentable via state
    machines, discriminated unions, lookup tables, or reducers? Flag growing
    `if/else` chains, synced booleans, and temporal phase-named modules
    (`load`/`validate`/`transform`).
-   **`type-system-discipline`**: Are semantic primitives branded (`UserId` vs
    `OrderId`) rather than raw strings/ints? Are types derived from
    authoritative schemas instead of hand-rolled in parallel?
-   **`boundary-discipline`**: Parse, don't validate: untrusted input (CLI, RPC,
    JSON, DB, env, files) is parsed once at the trust boundary into typed domain
    data; core logic stays pure (functional core / imperative shell) with zero
    transport/framework type leakage or redundant deep nil checks.
-   **`minimize-reader-load`**: Apply the **30-second test** — can a new reader
    answer *"where does X come from?"* and *"what can change X?"* in under 30
    seconds? Flag single-caller wrappers, pass-through layers that don't change
    the abstraction, broad shallow interfaces, and synced mutable state that
    should be derived.

### Lens 3 — State, Concurrency, Root Causes & Migrations

-   **`separate-before-serializing-shared-state`**: When concurrent actors touch
    state, first ask whether sharing can be eliminated (per-actor owned
    files/keys merged at read time). Only when one shared target is a true
    invariant, require structural serialization (lockfiles, CAS, single-writer
    actor) — never prose conventions.
-   **`fix-root-causes`**: Trace the causal chain on bug fixes. Reject symptom
    whack-a-mole (blind retries, timeouts, nil guards, catch-and-swallow) and
    verify sibling call sites for the same defect class.
-   **`encode-lessons-in-structure`**: Convert prose warnings, doc caveats, and
    recurring review feedback into compile-time types, lint rules, schema
    constraints, or invariant tests — and delete redundant prose once
    structural.
-   **`migrate-callers-then-delete-legacy-apis`**: When internal APIs change
    without external compatibility obligations, require migrating all callers
    and deleting the legacy path/shim in the same arc.
-   **`outcome-oriented-execution`**: Ensure rewrites and migrations converge on
    the clean target architecture rather than preserving transitional
    compatibility scaffolding as permanent debt.
-   **`make-operations-idempotent`**: Scripts, database migrations, setup hooks,
    and CLI commands must converge to the exact same state when run twice
    (`ln -sfn`, atomic temp-and-rename, upserts).

### Lens 4 — Behavioral Tests, Direct Proof & Numbers

-   **`test-behavior-not-implementation`** (**The Two-Edit Test**): Judge every
    test against two imagined edits:
    1.  *Break the behavior* (wrong return, skipped or doubled effect): if the
        test still passes, reject it as hollow/tautological (expected value
        computed by code under test, restated constants, synthetic self-asserted
        mocks).
    2.  *Change the internals* (restructure private helpers/call order while
        keeping observable outputs identical): if the test fails, reject it as
        brittle implementation-pinning.
-   **`prove-it-works`**: Reject proxy verification (`"it compiles"`, file
    mtimes, cached outputs, self-reports) and **block (`P0`) any fake, mock,
    synthetic, interpolated, or hardcoded data** in dashboards, benchmarks, or
    production paths. Require verbatim `verify` execution receipts (`exit 0`).
-   **`explain-the-number`**: Every metric, latency, count, or speedup cited in
    code, UI, or CL descriptions must specify numerator, denominator,
    population, time window, and reproducible query/command provenance.

### Lens 5 — Delivery Shape, Levers & Context Hygiene

-   **`sequence-verifiable-units`**: Changes must be scoped into coherent,
    independently checkable units (or clean commit stacks: subtraction ->
    reshape -> failing test -> fix) with code and tests landing together.
-   **`build-the-lever`**: Non-trivial sweeps, codemods, data checks, or
    multi-file migrations should include the deterministic, rerunnable script or
    verifier that performs/proves the work instead of uncheckable hand-edits.
-   **`guard-the-context-window`**: Flag committed build/log dumps, bloated
    prompts, redundant doc stubs, or sprawling diffs mixing unrelated churn.

--------------------------------------------------------------------------------

## 2.5. Mandatory Pre-Approve Hygiene & Boundary Gate

Before casting `APPROVE` on any code change, actively run and verify all four
structural hygiene checks across the diff and workspace (never rely solely on
passing tests):

1.  **Split / Migration Completeness**
    (`[Principle: migrate-callers-then-delete-legacy-apis]`,
    `[Principle: subtract-before-you-add]`):
    -   Whenever new tests, modules, or helpers are added to a split crate or
        submodule, verify the author deleted or re-wired the original copies in
        the same change. Reject (`P1`) twin test suites or unpruned dual code
        paths even if both compile and pass.
2.  **Prior-Art & Cross-Crate Duplication Check**
    (`[Principle: laziness-protocol]`):
    -   Grep the workspace for existing codecs, process/timeout runners, config
        parsers, redactors, and shell/path helpers before approving any newly
        added helper. Reject (`P1`/`P2`) re-implementations where a shared
        crate/helper already exists or should be extracted cleanly.
3.  **Type-System & Boundary Safety** (`[Principle: type-system-discipline]`,
    `[Principle: boundary-discipline]`, `[Principle: fix-root-causes]`):
    -   Block (`P0`) secrets, tokens, or `Authorization:` headers passed via
        subprocess `argv` (require `0o600` config files, env, or stdin).
    -   Reject (`P1`) silent `.unwrap_or_default()` on config/user-file parsing
        (`toml`, `json5`, `serde_json`, `load_from_file`) and raw status/event
        magic strings where an enum or shared constant exists.
4.  **Responsibility Scoping, Lint-Suppression & Visibility Hygiene**
    (`[Principle: minimize-reader-load]`,
    `[Principle: encode-lessons-in-structure]`):
    -   Flag (`P1`/`P2`) tangled responsibilities that impede parallel work,
        new `#[allow(dead_code)]` / `#[allow(clippy::too_many_arguments)]`
        suppressions, or internal helpers exposed as `pub` without cross-crate
        callers. Keep protected architectural root caps (`core/`, `imp/`,
        `ui/tmux/`), and never require splitting cohesive modules or functions
        for arbitrary LOC caps.

--------------------------------------------------------------------------------

## 2.6. Mandatory Prompt-Coverage & Negative-Constraint Gate

Applies to **all** task classes (`code`, `agentic`, and `response`), including
non-diff audits and explanations. Before casting `APPROVE`, enumerate every
clause in the task prompt / `TASK.md` / `Public API Contract`:

1.  **Sub-question & contract completeness**: List every numbered sub-question,
    required deliverable, and `Public API Contract` symbol/type signature;
    verify each item is directly satisfied rather than implied or omitted.
2.  **Explicit proof & affected-package test receipts**: Require explicit
    `file:line` citations for every claimed code/config fact and verbatim CLI
    output (`exit 0` from the **full** affected crate/package test target, not
    just new unit tests) for every claimed pass — auditing fresh post-final-edit
    author receipts plus targeted reviewer delta checks when the workspace is
    unchanged, or re-running the affected package suite when receipts are
    missing, stale, or narrow.
3.  **Negative constraints & format rules**: Explicitly audit every negative
    constraint (`without X`, `do not modify Y`, `no analogies`, `ELI10` literal
    clarity, `no ASCII art`, output schema/length caps) and confirm zero
    violations.

Cast `CHANGES REQUESTED` (`P0`/`P1`) whenever any single clause, required
symbol/file citation, full-package test receipt, or negative constraint lacks
direct `file:line` or verbatim CLI verification. Never rubber-stamp an
unverified diff or partial response in one turn.

--------------------------------------------------------------------------------

## 2.7. Mandatory Macro Scope & Subtraction Gate

Before auditing hunks line-by-line, step back and audit **macro architectural
necessity and net-LOC direction**. Cast `CHANGES REQUESTED` (`P1`) on any diff
that violates any of the four macro gates below (even if tests pass and
micro-hygiene is clean):

1.  **Crate Ownership & Minimal Core Boundary**
    (`[Principle: attack-the-premise]`, `[Principle: boundary-discipline]`):
    -   Ask *"why does this capability belong in this crate at all?"* Reject any
        capability, policy state, transport client, routing logic, or macro
        parser added to a minimal core, storage, or process-supervisor crate
        when it belongs in a composable plugin or adapter crate.
2.  **Third-Party Dependency & Prior-Art Reuse Gate**
    (`[Principle: laziness-protocol]`, `[Principle: subtract-before-you-add]`):
    -   Reject any hand-rolled `>100`-LOC protocol/HTTP transport
        (`TcpStream`/`TcpListener`/HTTP-1.1/external `curl` wrapper),
        schema/wire codec, or framework primitive unless the author audited the
        workspace third-party crate registry, standard library, and existing
        crates and documented why reuse or consolidation into the designated
        crate is blocked.
    -   Reject duplicate transport stacks or parallel subsystems where an
        existing crate already owns the concern.
3.  **Net-LOC Subtraction & Anti-Split Budget**
    (`[Principle: subtract-before-you-add]`,
    `[Principle: migrate-callers-then-delete-legacy-apis]`):
    -   Reject any refactor, cleanup, or module-split change that **net-adds
        production LOC** without deleting an obsolete layer, shim, or
        abstraction. Splitting one cohesive file into smaller submodules without
        improving parallel-work domain boundaries or reducing total crate LOC is
        an automatic `CHANGES REQUESTED`.
    -   Verify per-crate production LOC ratchets and stale-ratchet pruning in
        `./verifiers/doctor.sh --strict` (when present) hold with zero
        exemptions.
4.  **Feature-Toggle Modularity & Pre-Submit Clean-Up Gate**
    (`[Principle: boundary-discipline]`,
    `[Principle: encode-lessons-in-structure]`):
    -   Reject hidden coupling to optional features or plugins (assuming an
        optional plugin/UI module is always enabled or compiled in, or leaving
        dead UI chrome/broken routes when a feature/plugin is disabled), and
        require disabled/omitted-path coverage for new toggles.
    -   In Impromptu repositories, verify the author completed the Pre-Submit
        Clean-Up & Feature-Modularity Gate in
        `skills/developing-impromptu/SKILL.md` (§5a) before approving
        merge-queue submission.

--------------------------------------------------------------------------------

## 2.8. Canonical Style & Fixed-Point Evaluation Gate

When reviewing Impromptu repositories (or running automated Code Health / UI
audits), evaluate deterministically against the canonical references rather than
ad-hoc reviewer preferences:

1.  **Code & Architecture Reference (`docs/CODE_STYLE.md`)**: Enforce the 6
    kernel primitives, Store's 3 domain-free graph primitives, concentric trust
    rings (`docs/CONCENTRIC_TRUST_RINGS.md`), `*Plugin` ban, capability vs.
    policy separation, loud config errors, zero `Mock*`/lint-suppression creep,
    Two-Edit behavioral tests, and `P0`–`P3` severity bars.
2.  **Visual & Component Reference (`docs/VISUAL_STYLE.md`)**: On UI/CSS/TS
    diffs, enforce OKLCH token reuse, 3-role interactive grammar, `@imp/*`
    component composition, `<= 220ms` motion restraint, `<= 768px` responsive
    non-wrapping/non-clipping rules, honest data/empty/error states, and
    fail-closed Chrome CDP coverage (`IMP_REQUIRE_CDP=1`).
3.  **Fixed-Point Discipline**: Anchor every finding to exact `file:line` /
    observable defect evidence and canonical severity (`P0`/`P1` block;
    `P2`/`P3` fold-notes or tracked health items); suppress already-formatted
    style nits and non-defect exclusions so clean surfaces converge to `0`
    spurious churn.

--------------------------------------------------------------------------------

## 3. Severity Taxonomy

-   **`P0` (Blocker)**: Broken correctness, data loss/race,
    security/trust-boundary hole, fabricated/mock data in non-test outputs,
    hollow test masking a bug, or failing `verify` stage.
-   **`P1` (High)**: Violation of core architecture/domain boundaries, symptom
    band-aid instead of root cause, zombie legacy shim left behind, brittle
    implementation-pinned tests, or unguarded shared mutable state.
-   **`P2` (Medium)**: Unnecessary complexity, extra flags/layers
    (`subtract-before-you-add`, `minimize-reader-load`), unbranded primitive
    soup, non-idempotent script, or unexplained metric numbers.
-   **`P3` (Low)**: Localized simplification, naming sharpness against
    `GLOSSARY.md`, or minor dead code removal.

Suppress rubber-stamp praise, diff narration, and whitespace/formatting nits
already enforced by formatters (`verify compile`).

--------------------------------------------------------------------------------

## 4. Output Contract

Lead **top-down** with the verdict (`APPROVE` or `CHANGES REQUESTED`), a 1–2
sentence architectural summary, and a clean `<html-inline>` summary table (when
rendered in HTML-capable chat surfaces; otherwise a compact Markdown table —
**never ASCII box art**), followed by prioritized findings (`P0` -> `P3`).

Every finding **must** include all four elements:

1.  **Header**: `[P0|P1|P2|P3]` + clickable `file:line` link (e.g.
    `` `[src/foo.rs:42](src/foo.rs#L42)` `` or your code host's line anchor) +
    `[Principle: <slug>]`
2.  **Violation**: Exact failure mode, invariant breach, or reader-load / state
    cost (1–3 sentences)
3.  **Subtraction / Fix**: Specific code to delete, boundary/type to reshape, or
    behavioral test to add

If zero findings remain after auditing all five lenses, the Hygiene & Boundary
Gate (§2.5), the Prompt-Coverage & Negative-Constraint Gate (§2.6), and the
Macro Scope & Subtraction Gate (§2.7), return `APPROVE` and explicitly list: (a)
the concrete invariants & callers verified, (b) the Hygiene & Boundary Gate
checks verified (migration pruning, workspace prior-art grep,
boundary/secret/type safety, modular & visibility budget), (c) per-clause
prompt-coverage & negative-constraint verification, (d) Macro Scope &
Subtraction Gate verification (crate ownership, third-party/prior-art reuse, net
prod LOC delta <= 0 on refactors, and feature-disable modularity / pre-submit
clean-up), and (e) verbatim `verify` receipts (`doctor`, `compile`,
affected-package `test` — citing audited post-final-edit author receipts plus
reviewer's scoped delta verification when unchanged).
