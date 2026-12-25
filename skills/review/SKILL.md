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

## 1. Execution Mode & Full-Context Gathering

1.  **Fresh-Context Isolation**: Post-`verify` gate runs in a fresh-context
    subagent (or `@reviewer`); direct `/review` runs in place.
2.  **Never Review Blind Hunks** (`[Principle: never-block-on-the-human]`): Read
    the full VCS diff **plus** surrounding files, callers, types, `specs/` /
    `SPEC.md` / `GLOSSARY.md` / `specs/adr/`, and `./verifiers/`. Answer code
    questions from the repo yourself.
3.  **Scoped Single-Pass Verification** (`[Principle: prove-it-works]`,
    `[Principle: subtract-before-you-add]`): Audit verbatim post-final-edit
    `exit 0` receipts for the affected package. When fresh, do **not** re-run
    identical passing suites, `:all` builds, full `verifiers/test.sh`, or
    `no-cache` flags — run targeted delta checks (`./verifiers/test.sh --fast
    <target>`) only on concrete suspicion or `P0`/`P1` risk, or re-run the
    affected package if receipts are missing, stale, or narrow.

## 2. The 5 Review Lenses (All 24 Poteto Principles)

Load [`references/principles.md`](references/principles.md) for the full rule,
review smells, and diagnostic test of each principle (and read
`../references/principles/<slug>.md` or
`$(find-skills-root --global)/references/principles/<slug>.md` when deep-diving
a violation). Audit every change across all five lenses:

-   **Lens 1 — Premise, Subtraction & First Principles:** `attack-the-premise`,
    `subtract-before-you-add`, `laziness-protocol`,
    `redesign-from-first-principles`, `exhaust-the-design-space`,
    `experience-first`, `foundational-thinking`. Verify the change solves the
    real problem on sound foundations, deletes before adding, reuses existing
    stdlib/repo helpers, and avoids speculative flags, wrappers, or dead stubs.
-   **Lens 2 — Domain Model, Types & Boundaries:** `model-the-domain`,
    `type-system-discipline`, `boundary-discipline`, `minimize-reader-load`.
    Make invalid states unrepresentable, brand semantic primitives, parse once
    at trust boundaries (functional core / imperative shell), and apply the
    **30-second test** (*"where does X come from?"* / *"what can change X?"*).
-   **Lens 3 — State, Concurrency, Root Causes & Migrations:**
    `separate-before-serializing-shared-state`, `fix-root-causes`,
    `encode-lessons-in-structure`, `migrate-callers-then-delete-legacy-apis`,
    `outcome-oriented-execution`, `make-operations-idempotent`. Eliminate shared
    state before serializing (CAS/lockfile/single-writer, never prose); reject
    symptom whack-a-mole, LOC-gaming shortcuts, and workaround comments
    rationalizing a skipped principled fix (§2.5.4); migrate all callers and
    delete legacy shims in the same arc; keep scripts/migrations idempotent.
-   **Lens 4 — Behavioral Tests, Direct Proof & Numbers:**
    `test-behavior-not-implementation` (**Two-Edit Test**: fails when behavior
    breaks; survives internal refactoring), `prove-it-works` (reject proxy
    checks; **block `P0`** on any fake, mock, synthetic, interpolated, or
    hardcoded data in dashboards, benchmarks, or prod paths; require verbatim
    `exit 0` receipts), `explain-the-number` (numerator, denominator,
    population, time window, and reproducible query/command provenance).
-   **Lens 5 — Delivery Shape, Levers & Context Hygiene:**
    `sequence-verifiable-units`, `build-the-lever`, `guard-the-context-window`.
    Keep changes coherent and independently checkable, include deterministic
    rerunnable scripts/verifiers for sweeps, and flag committed dumps, bloated
    prompts/skills not justified by ablation (`eval compare`), mid-session
    `tools[]` prefix mutations, redundant doc stubs, or unrelated churn.

## 2.5. Mandatory Pre-Approve Hygiene & Boundary Gate

Before casting `APPROVE`, verify all four structural checks across the diff and
workspace (never rely solely on passing tests):

1.  **Split / Migration Completeness**
    (`[Principle: migrate-callers-then-delete-legacy-apis]`,
    `[Principle: subtract-before-you-add]`):
    -   Confirm split/moved tests, modules, and helpers delete or re-wire the
        originals in the same change. Reject (`P1`) twin test suites or unpruned
        dual code paths even when both pass.
2.  **Prior-Art & Cross-Crate Duplication Check**
    (`[Principle: laziness-protocol]`):
    -   Grep the workspace for existing codecs, process/timeout runners, config
        parsers, redactors, and shell/path helpers before approving new ones.
        Flag (`P1`/`P2`) duplicates where a shared helper exists or fits.
3.  **Type-System & Boundary Safety** (`[Principle: type-system-discipline]`,
    `[Principle: boundary-discipline]`, `[Principle: fix-root-causes]`):
    -   Block (`P0`) secrets, tokens, or `Authorization:` headers in subprocess
        `argv` (require `0o600` config files, env, or stdin).
    -   Reject (`P1`) silent `.unwrap_or_default()` on config/user-file parsing
        (`toml`, `json5`, `serde_json`, `load_from_file`) and raw status/event
        magic strings where an enum or shared constant exists.
4.  **Scoping, Shortcut-Rationalization & Suppression Hygiene**
    (`[Principle: minimize-reader-load]`, `[Principle: fix-root-causes]`,
    `[Principle: encode-lessons-in-structure]`):
    -   Reject (`P1`) LOC-gaming shortcuts and workaround/rationalization
        comments or handoff notes (e.g., *"the more principled fix would be"*,
        *"to keep the diff small"*, or *"for now"*) paired with a non-root-cause
        patch, skipped dead-code deletion, or omitted stateful/logic regression
        test to shave lines or avoid review. Flag (`P2`, non-blocking)
        standalone workaround comments lacking an external issue URL when the
        underlying fix is sound.
    -   Flag (`P1`/`P2`) tangled responsibilities, new `#[allow(dead_code)]` /
        `#[allow(clippy::too_many_arguments)]`, or `pub` helpers without
        cross-crate callers. Keep protected root caps (`core/`, `imp/`); never
        split cohesive code for arbitrary LOC caps.
    -   **Persistence-indifferent containment**: Enforce write, taint, egress,
        and untrusted-data boundaries structurally (`ToolPolicy`, `SafeFs`/
        `SafeShell`/`SafeNet`, `ProtectedWrites`, `<knowledge-base-data>`
        fencing) — never accept prose-only reminders as security controls.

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
    just new unit tests) for every claimed pass, reusing fresh receipts or
    re-running missing, stale, or narrow suites per §1.3.
3.  **Negative constraints & format rules**: Explicitly audit every negative
    constraint (`without X`, `do not modify Y`, `no analogies`, `ELI10` literal
    clarity, `no ASCII art`, output schema/length caps) and confirm zero
    violations.

Cast `CHANGES REQUESTED` (`P0`/`P1`) whenever any single clause, required
symbol/file citation, full-package test receipt, or negative constraint lacks
direct `file:line` or verbatim CLI verification. Never rubber-stamp an
unverified diff or partial response in one turn.

## 2.7. Mandatory Macro Scope & Subtraction Gate

Before hunk-by-hunk review, audit macro necessity and net-LOC direction; cast
`CHANGES REQUESTED` (`P1`) on any violation:

1.  **Crate Ownership & Minimal Core Boundary** (`[Principle:
    attack-the-premise]`, `[Principle: boundary-discipline]`): Reject
    capabilities, policy state, transport clients, routing, or macro parsers
    added to core, storage, or supervisor crates instead of composable plugins.
2.  **Third-Party & Prior-Art Reuse Gate** (`[Principle: laziness-protocol]`,
    `[Principle: subtract-before-you-add]`): Reject hand-rolled `>100`-LOC
    HTTP/socket stacks, codecs, or framework primitives without audited
    workspace/stdlib reuse justification, and reject duplicate subsystems.
3.  **Net-LOC Subtraction & Anti-Split Budget** (`[Principle:
    subtract-before-you-add]`, `[Principle:
    migrate-callers-then-delete-legacy-apis]`): Reject refactors/splits that
    net-add production LOC without deleting obsolete layers, or split cohesive
    files without sharpening boundaries; verify `./verifiers/doctor.sh --strict`
    LOC ratchets hold.
4.  **Feature-Toggle Modularity & Pre-Submit Gate** (`[Principle:
    boundary-discipline]`, `[Principle: encode-lessons-in-structure]`): Reject
    hidden coupling to optional plugins/UI (require disabled-path tests for new
    toggles); in Impromptu verify `plugins/flywheel/skills/flywheel/SKILL.md`
    (§5a) before merge-queue submission.

## 2.8. Canonical Style, Coordination Axioms & Fixed-Point Gate

On Impromptu diffs (or automated Code Health / UI audits), judge against:

1.  **Code & Visual Style (`specs/code-style.md`, `specs/visual-style.md`)**: 6
    kernel primitives, 3 domain-free Store primitives, concentric trust rings
    (`specs/concentric-trust-rings.md`), `*Plugin` ban, capability/policy split,
    loud config errors, zero `Mock*`/lint-suppression creep, Two-Edit tests; on
    UI diffs, OKLCH tokens, `@imp/*` composition, `<= 220ms` motion, `<= 768px`
    non-clipping layout, honest states, and fail-closed `IMP_REQUIRE_CDP=1`.
    -   *UI generalization & shared-primitive gate* (`specs/visual-style.md`
        §7): Reject (`P1`) any UI diff that omits the 2-line Generalization
        Check (sibling-view scan across all `plugins/*/ui/` + abstraction call),
        or that fixes a shared pattern in only one plugin or duplicates
        DOM/CSS/helpers owned by `@imp/components` or `@imp/core` without an
        explicit 1-line domain-unique local justification or linked
        sibling-adoption task (shared primitive landed first). Enforce the rule
        of two (`>= 2` views -> `ui/components/` or `ui/core/`); reject
        speculative 1-caller wrappers and cross-plugin `plugins/<a>/ui` ->
        `plugins/<b>/ui` imports, and require `2x`-repeated UI feedback to
        graduate into a shared primitive + verifier check.
    -   *`0 ms` optimistic UI/toast gate* (`ui/skills/ui-interactions/SKILL.md`
        §2): Reject (`P1`) new await-before-paint delays, missing rollback, lost
        drafts, or faked `one-way` completion. Reversible (`two-way`) actions
        apply on the click frame (`0 ms`) via non-destructive per-item overlays
        (preserving newer SSE state, `preserveDom`, focus handoff, single-flight
        dedup) and cue one `<imp-toast>` (`createWorkingToasts`, `title` +
        `description`) morphing to `ok`/`neutral` (+ `Undo`), `(queued)` when
        outbox-backed offline, or rollback + `warn` (`409` + re-sync) / `danger`
        (`4xx`/`5xx`/network). Irreversible (`one-way`) actions confirm upfront
        (`<imp-confirm-gate>`), shift immediately on confirm to an explicit
        in-progress/dismissed state + feedback, and fail closed offline
        (`E_OFFLINE_ONE_WAY`). Require gated slow-response + `500`/`409`
        rollback tests for stateful UI mutations.
    -   *UI interaction-completeness gate* (`ui/skills/ui-interactions/SKILL.md`
        §7): Reject (`P1`) UI diffs that wire or test only the happy path —
        missing trigger/inner-icon re-tap close (3rd reopens; sibling 1-tap
        switch, or dismiss-then-open on click-swallowing `<imp-menu>`),
        outside/`Escape`/`×`/`Back`/swipe/`Tab`/item-select close, coarse-touch
        (`375x812`/`443x862`, `>= 44px`) or keyboard parity (`imp-action` on
        `<imp-button>`, IME/modifier safety, drag+keyboard), `0 ms` row/count
        update or offline/error/`409` rollback (+ draft safety, 5 states, delete
        cleanup), URL deep-link/reload + `Escape` filter/detail unwind (RTL,
        themes, density), or synced `aria-expanded`, focus restore, and `0`
        stuck `inert`/`pointer-events: none`/scroll-lock. Require real trusted
        CDP round-trip proof (`ui/tests/interaction_roundtrip.ts`) and clean
        `ui-interaction-contract` in `verifiers/doctor.sh`.
    -   *UI density & vertical-budget gate* (`specs/visual-style.md` §4.2,
        `ui/skills/ui-craft/SKILL.md` §1): Reject (`P1`) multi-line metadata
        sprawl (3–4 stacked lines/row), oversized or wrapped headers/toolbars/
        filter strips, nested cards, decorative kickers/eyebrows, redundant
        labels/actions, uncollapsed passing/idle/secondary sections, read-only
        badges `> 24px` (target `20–24px`), or repeating list/suite/table rows
        exceeding `40px` desktop (1 line) / `56px` mobile (`<= 2` lines) or
        pushing primary content below the fold (`< 65%` content height at
        `375x812`/`443x862`, `< 75%` at `1440x900`, scaled proportionally by
        `--imp-density` and `--imp-text-scale`). Require decoupled `>= 44x44px`
        coarse hit targets (whole-row tap, `::after`, or `forced-colors`-clean
        `padding-box`, zero overlap), `>= 11px` (`--imp-fs-2xs`), WCAG AA,
        `0px` overflow, `CLS <= 0.01`, and `ui/tests/density_audit.ts` /
        `layout_density_cdp.test.ts` receipts on layout/row diffs.
    -   *Pane slide gate* (`ui/skills/ui-animations/SKILL.md` §2): Reuse
        `<imp-{pane,split,drawer,sheet,nav-stack}>` (`140-180ms` in,
        `100-130ms` out, `translate3d`/`opacity`, RTL, mobile push/pop &
        vertical sheet); reject instant `hidden` toggles, `>250ms`, or
        non-`0ms` mount/swap/tab/drag/reduced-motion.
    -   *Single-bounded-scroller gate* (`ui/skills/ui-interactions/SKILL.md`
        §5): Reject (`P1`) `clip`+`auto`/`scroll`, `min-block-size: 100%` +
        `max-*`, blanket overlay `flex-shrink: 0`, clobbered `pan-y`, nested
        `overscroll-behavior(-y): contain` (use `-x: contain; -y: auto`), or
        raw SSE `replaceChildren` (use `createStableScrollBody`).
2.  **Swarm Coordination Axioms & Typed Graph Checklist** (apply on-demand when
    diffs touch `store`, `tasks`, `swarm`, `flywheel`, `feedback`, `services`,
    `agents/*/AGENT.md`, or skills; reject violations as `P0`/`P1`):
    -   *A1 — One fact, one owner, typed nodes & edges*: Every node/edge uses a
        non-empty registered `NodeKind`/`EdgeKind` (`replies_to`, `about`,
        `depends_on`, `subtask_of`, `assigned_to`, `approves`,
        `requests_changes`, `derived_from` — reject `""`, legacy `reply_to`, or
        multi-key/opposite-polarity duplication; `node.owner` = immutable
        creator, `assigned_to` = sole assignee, `status:<s>` = sole state).
    -   *A2 — Pure `O(1)` commit gates, out-of-band side effects*: Zero
        subprocess, filesystem/VCS, or network I/O and zero product flavor in
        `store.commit.before` (`<= 4` in-Store gates; external checks commit
        `ProtectedWrites`-guarded receipts verified in `O(1)`).
    -   *A3 — One lease pool, one wake bus, one landing owner*: One
        `[deploy.<role>]` runtime and one `WakeRouter` (`MentionsOnly`, explicit
        targets + typed lifecycle events, zero English keyword scanning);
        `plugins/flywheel` (`MergeTrain` + `PromoteTrain`) solely owns
        submit/stage/canary/promote and feedback-to-task intake.
    -   *A4 — One decision primitive & one access model*: Route waits,
        questions, and approvals through structured `Decision` +
        `waiting:<target>` (`wait.opened`/`wait.resolved`); enforce capabilities
        across Store (`Rbac`), tools (`DoorClass` + AoD), and peer events
        (`allowed_peers`).
    -   *A5 — Structure vs. config vs. thin prompt*: Safety/state invariants in
        Rust gates/types; policy knobs in one canonical TOML table (never
        mirrored across `[plugins.x]` and `[x]`); role judgment only in
        `agents/<role>/AGENT.md` (`<= 40` lines / `<= 550` tok, zero dead mode
        branches or tool-schema dumps).
3.  **Fixed-Point Discipline**: Anchor every finding to exact `file:line` and
    severity (`P0`/`P1` block; `P2`/`P3` non-blocking notes); suppress
    formatter-clean nits so clean surfaces converge to `0` spurious churn.

## 3. Severity Taxonomy

-   **`P0` (Blocker)**: Broken correctness, data loss/race, security/trust hole,
    fabricated/mock non-test data, hollow test, or failing `verify`.
-   **`P1` (High)**: Architecture/boundary/axiom violation, band-aid or
    LOC-gaming workaround, zombie shim, brittle tests, or unguarded shared
    mutable state.
-   **`P2` (Medium, non-blocking)**: Excess complexity/flags/layers, unbranded
    primitives, non-idempotent script, unexplained metrics, or standalone
    workaround note.
-   **`P3` (Low, non-blocking)**: Local simplification, `GLOSSARY.md` naming
    polish, or minor dead-code cleanup.

Block (`CHANGES REQUESTED`) only on `P0`/`P1`; approve with fold notes on
`P2`/`P3`. Suppress praise, diff narration, and formatter whitespace nits.

## 4. Output Contract

Lead top-down with the verdict (`APPROVE` or `CHANGES REQUESTED`), a 1–2
sentence summary, and an `<html-inline>` (or compact Markdown — never ASCII art)
table, then `P0 -> P3` findings, each with: (1) `[P0|P1|P2|P3]` + clickable
`file:line` link + `[Principle: <slug>]`, (2) 1–3 sentence failure/invariant
violation, and (3) concrete subtraction, type/boundary fix, or behavioral test.
On `APPROVE` (0 `P0`/`P1`; non-blocking `P2`/`P3` fold notes allowed), cite
invariants/callers checked, §§2.5–2.8 gate coverage, and verbatim `verify`
receipts audited.
