# Impromptu Agent Operating Contract

Impromptu is a minimal, composable Rust agent harness: `imp = core + plugins`.

## 1. Kernel & Store Primitives

-   **Kernel (`core/`, `impromptu_core`, `<= 16,000` LOC)**: LLM-free substrate
    with six event primitives — `Context`, `Event`, `Func`, `Source`, `emit`,
    and `Plugin` (`core::Plugin` atomic install & toggle group).
-   **Store (`plugins/store/`, `impromptu_store`)**: Tag-native `Node`, `Edge`,
    and `StoreEvent`; `default = []` zero-SQLite leaf.
-   **Assembly (`imp/`)**: Thin CLI/config wiring over `core/` + `plugins/*`;
    zero baked-in models, policies, or SQLite deps.
-   **Naming & decoupling**: Bare domain nouns for `core::Plugin` structs (never
    `*Plugin`); keep capability plugins decoupled from policy plugins
    (`Func`-only hooks) and workspace crates in an acyclic DAG.

## 2. Protected Roots & OSS Purity

- **Protected roots** (`core/`, `imp/`): Never edit without explicit owner
  sign-off (`IMPROMPTU_OWNER_APPROVED_CORE=1`).
-   **OSS purity**: Keep OSS trees (`core/`, `plugins/`, `imp/`, `ui/`, `eval/`,
    `skills/`, `verifiers/`, `AGENTS.md`) 100% free of internal hostnames,
    monorepo/workstation paths, personal handles, and secrets; place vendor
    adapters in an isolated downstream directory.

## 3. Fast-Landing Flywheel, Skills & Verification

-   **Fast-landing loop**: Small 1-change-per-task slices with edge-case-first
    specs (`<= 3`-bullet plan + principles citation) in isolated per-task
    workspaces; fast inner-loop verify + scoped tests -> immediate draft upload
    -> 30s self-diff audit -> risk-tiered single-pass `1/1` review (zero
    duplicate passing runs, never block on P2/P3 nits; `2x` reviewer catches
    shift left into `verifiers/doctor.sh`) -> rolling immediate submit ->
    dev-server tests + screenshot/video visual check -> clean-tree atomic
    promote to main -> close `done` with verified `submitted_cl` -> automatic
    ephemeral worker, clean workspace (preserving dirty), and scratch-dir
    cleanup.
-   Full architecture, UI, and flywheel operational contract lives in the
    unified `flywheel` skill (`plugins/flywheel/skills/flywheel/SKILL.md`, with
    `plugins/flywheel/skills/flywheel/references/`).
-   Gate every change before review/push (never advance on `exit != 0`):
    -   `./verifiers/doctor.sh --strict`
    -   `./verifiers/compile.sh` and `./verifiers/test.sh`
    -   `./verifiers/pre_push_audit.sh --skip-tests`
