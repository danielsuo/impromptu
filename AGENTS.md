# Impromptu Agent Operating Contract

Impromptu is a minimal, composable Rust agent harness: `imp = core + plugins`.

## 1. Kernel & Store Primitives

-   **Kernel (`core/`, `impromptu_core`, `<= 16,000` LOC)**: LLM-free substrate
    with six event primitives — `Context`, `Event`, `Func`, `Source`, `emit`,
    and `Plugin` (`core::Plugin` atomic install & toggle group).
-   **Store (`plugins/store/`, `impromptu_store`)**: Typed, tag-native `Node`,
    `Edge`, and `StoreEvent` (non-empty registered kinds; zero domain policy);
    `default = []` zero-SQLite leaf.
-   **Assembly (`imp/`)**: Thin CLI/config wiring over `core/` + `plugins/*`;
    zero baked-in models, policies, or SQLite deps.
-   **Naming & decoupling**: Bare domain nouns for `core::Plugin` structs (never
    `*Plugin`); keep capability plugins decoupled from policy plugins
    (`Func`-only hooks) and workspace crates in an acyclic DAG.

## 2. Protected Roots & OSS Purity

- **Protected roots** (`core/`, `imp/`): Never edit without explicit owner
  sign-off (`IMPROMPTU_OWNER_APPROVED_CORE=1`).
-   **OSS purity**: Keep OSS trees (`core/`, `plugins/`, `imp/`, `ui/`, `eval/`,
    `skills/`, `specs/`, `verifiers/`, `AGENTS.md`) 100% free of internal
    hostnames, monorepo/workstation paths, personal handles, and secrets; place
    vendor adapters in an isolated downstream directory.

## 3. Fast-Landing Flywheel, Skills & Verification

-   **Fast-landing loop**: Small 1-change-per-task slices with edge-case-first
    specs (`<= 3`-bullet plan + principles citation) in isolated per-task
    workspaces; fast inner-loop verify + scoped tests -> immediate draft upload
    -> 30s self-diff audit -> risk-tiered single-pass `1/1` review (zero
    duplicate passing runs, never block on P2/P3 nits; `2x` reviewer catches
    shift left into `verifiers/doctor.sh`) -> `MergeTrain` / `PromoteTrain`
    verified submit, stage/canary check, and atomic promote to main -> close
    `done` with verified landed revision -> automatic ephemeral worker, clean
    workspace (preserving dirty), and scratch-dir cleanup.
-   **Instant (`0 ms`) user actions**: Apply reversible UI actions visually on
    the click frame via non-destructive overlays (never wait on RPC/reload) and
    cue an immediate working `<imp-toast>` or progress indicator that morphs in
    place on settle (`Undo` where `two-way`, rollback + error/conflict toast on
    failure); gate `one-way` actions behind `<imp-confirm-gate>` first
    (`ui/skills/ui-interactions/SKILL.md`).
-   Full architecture, coordination axioms, UI, and flywheel operational
    contract lives in `plugins/flywheel/skills/flywheel/SKILL.md` (with
    `plugins/flywheel/skills/flywheel/references/`).
-   Risk-tiered verification gates (never advance on `exit != 0`):
    -   *Fast inner loop & isolated UI/doc/skill slices*:
        `./verifiers/pre_push_audit.sh --fast` plus diff-scoped compile/tests
        (and live dev-stage check on UI diffs; `./verifiers/test.sh --fast` for
        docs/skills-only changes).
    -   *Rust, build/config, cross-crate, contract & pre-push/merge-train gate*:
        `./verifiers/doctor.sh --strict`, `./verifiers/compile.sh`, affected
        package (or full workspace) `./verifiers/test.sh`, and
        `./verifiers/pre_push_audit.sh --skip-tests`.
