# Impromptu Agent Operating Contract

Impromptu is a minimal, composable Rust agent harness: `imp = core + plugins`.

## 1. Kernel & Store Primitives

-   **Kernel (`core/`, `impromptu_core`, `<= 16,000` LOC)**: LLM-free substrate
    with six event primitives — `Context`, `Event`, `Func`, `Source`, `emit`,
    and `Plugin` (`core::Plugin` atomic install & toggle group).
-   **Store (`state/store/`, `impromptu_store`)**: Typed, tag-native `Node`,
    `Edge`, and `StoreEvent` (non-empty registered kinds; zero domain policy);
    `default = []` zero-SQLite leaf.
-   **Assembly (`imp/`)**: Thin CLI/config wiring over `core/` + `state/*` +
    `agent/` + `packages/*`; zero baked-in models, policies, or SQLite deps.
-   **Naming & decoupling**: Bare domain nouns for `core::Plugin` structs (never
    `*Plugin`); keep capability plugins decoupled from policy plugins
    (`Func`-only hooks) and workspace crates in an acyclic DAG.

## 2. Protected Roots & OSS Purity

- **Protected roots** (`core/`, `imp/`): Never edit without explicit owner
  sign-off (`IMPROMPTU_OWNER_APPROVED_CORE=1`).
-   **OSS purity**: Keep OSS trees (`core/`, `state/`, `agent/`, `packages/`,
    `imp/`, `clients/`, `tools/eval/`,
    `skills/`, `specs/`, `tools/verify/`, `AGENTS.md`) 100% free of internal
    hostnames, monorepo/workstation paths, personal handles, and secrets; place
    vendor adapters in an isolated downstream directory.

## 3. Fast-Landing Flywheel, Skills & Verification

-   **Fast-landing loop**: Small 1-change-per-task slices with edge-case-first
    specs (`<= 3`-bullet plan + principles citation) in isolated per-task
    workspaces; fast inner-loop verify + scoped tests -> immediate draft upload
    -> 30s self-diff audit -> risk-tiered single-pass `1/1` review (zero
    duplicate passing runs, never block on P2/P3 nits; `2x` reviewer catches
    shift left into `tools/verify/doctor.sh`) -> `MergeTrain` / `PromoteTrain`
    verified submit, stage/canary check, and atomic promote to main -> close
    `done` with verified landed revision -> automatic ephemeral worker, clean
    workspace (preserving dirty), and scratch-dir cleanup.
-   **Instant (`0 ms`) user actions**: Apply reversible UI actions visually on
    the click frame via non-destructive overlays (never wait on RPC/reload) and
    cue an immediate working `<imp-toast>` or progress indicator that morphs in
    place on settle (`Undo` where `two-way`, rollback + error/conflict toast on
    failure); gate `one-way` actions behind `<imp-confirm-gate>` first
    (`clients/web/skills/design-ui/references/interactions-and-motion.md` §2).
-   **High-density UI by default**: Keep repeating list/suite/table rows to 1
    line (`<= 40px`) on desktop and `<= 2` lines (`<= 56px`) on mobile with
    details on demand (disclosure/drawer/sheet, never 3–4 stacked metadata rows,
    kickers, or nested cards), `20–24px` read-only badges, collapsed-by-default
    passing/idle/secondary sections, and single-row pinned chrome leaving
    `>= 65%` mobile (`375x812`/`443x862`) and `>= 75%` desktop (`1440x900`)
    height for content; meet `>= 44x44px` coarse hit targets via whole-row tap,
    `::after` hit-slop, or transparent-border `padding-box` (never inflated
    visual padding), preserving `>= 11px` (`--imp-fs-2xs`), WCAG AA, and
    `--imp-density`/`--imp-text-scale` scaling (`specs/visual-style.md`,
    `clients/web/skills/design-ui/references/layout-and-craft.md` §2).
-   **UI Interaction Completeness**: Every new or edited UI feature must work
    across all expected user paths, not just the happy path
    (`clients/web/skills/design-ui/references/interactions-and-motion.md` §3,
    `clients/web/tests/interaction_roundtrip.ts`): (a) symmetric open/close (2nd
    tap/click on trigger or inner icon closes, 3rd reopens; sibling trigger
    1-tap switch, or 1st-tap dismiss + 2nd-tap open on click-swallowing
    `<imp-menu>`; outside tap, `Escape`, `×`/Cancel, mobile swipe/Back, `Tab`,
    item select; synced `aria-expanded`, focus restore, `0` stuck
    `inert`/`pointer-events: none`/scroll-lock); (b) modality parity (mouse,
    coarse touch at `375x812`/`443x862` `>= 44px`, keyboard + IME/modifier
    safety, drag+keyboard parity); (c) action lifecycle (`0 ms` optimistic
    row/count update + working toast + dedup, `Undo`/confirm gate,
    offline/error/`409` rollback + draft safety, SSE `preserveDom`, 5 states,
    delete cleanup); (d) URL reload/Back, `Escape` filter/detail unwind,
    omnibox, LTR/RTL, themes, and density.
-   **UI Generalization Check**: Before scoping or editing any UI change, record
    a mandatory 2-line check: (1) *Sibling scan* — grep all `packages/*/ui/` for
    every other view sharing the element or interaction; (2) *Abstraction call*
    — reuse/extend the owning shared primitive (`specs/visual-style.md` §7),
    extract one into `clients/web/components/` or `clients/web/core/` on the rule of two (`>= 2`
    views; never speculative 1-caller wrappers or cross-plugin `packages/<a>/ui`
    -> `packages/<b>/ui` imports), or stay local with a 1-line domain-unique
    rationale. Split large migrations into shared-primitive-first plus an
    immediately queued sibling-adoption slice; graduate any `2x`-repeated UI
    feedback into a shared primitive + verifier check.
-   Full architecture, coordination axioms, UI, and flywheel operational
    contract lives in `packages/flywheel/skills/flywheel/SKILL.md` (with
    `packages/flywheel/skills/flywheel/references/`).
-   Risk-tiered verification gates (never advance on `exit != 0`; reuse pooled
    per-toolchain `CARGO_TARGET_DIR` via `tools/verify/_cargo_env.sh` with
    `CARGO_INCREMENTAL=0`, never fresh `/tmp` target dirs):
    -   *Worker inner loop (scoped Rust/UI/doc/skill slices)*:
        `./tools/verify/doctor.sh --changed-only`,
        `./tools/verify/pre_push_audit.sh --changed-only`, primary-toolchain
        (`RUSTUP_TOOLCHAIN=1.101.0`) `cargo clippy --all-targets -- -D warnings`
        on touched crates (never `--lib --test` alone; catches `#[cfg(test)]`),
        and diff-scoped tests (plus `clients/web/tests/invariants.test.ts` + live
        dev-stage check on UI diffs; `./tools/verify/test.sh --fast` for
        docs/skills-only changes).
    -   *Merge-train, OSS-push, CI & full pre-push gate*:
        `./tools/verify/doctor.sh --strict`, `./tools/verify/compile.sh` (plus
        secondary-toolchain `+1.93.0` compatibility clippy once in the OSS
        gate), affected/full `./tools/verify/test.sh`, and
        `./tools/verify/pre_push_audit.sh --skip-tests`.
