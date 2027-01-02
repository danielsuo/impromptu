---
title: Code Style, Architecture & Evaluation Reference
status: landed
summary: Rust/TS standards, architecture boundaries, and review rubric.
updated: 2026-12-30
---

# Impromptu Code Style, Architecture & Evaluation Reference

Authoritative engineering philosophy, Rust and TypeScript coding standards,
architectural boundary invariants, and evaluation rubric for Impromptu (`core/`,
`imp/`, `packages/*`, `clients/web/`, `tools/eval/`, `tools/verify/`, and downstream
adapter
crates). Both human/agent reviewers and automated Code Health watchers must
evaluate against this single specification so architectural reviews and
structural health checks remain consistent and converge to a fixed point.

Pair with `ARCHITECTURE.md`,
[`concentric-trust-rings.md`](concentric-trust-rings.md),
[`visual-style.md`](visual-style.md),
`packages/flywheel/skills/flywheel/SKILL.md`, and `skills/review/SKILL.md`.

--------------------------------------------------------------------------------

## 1. Engineering Philosophy

Impromptu stays fast, hackable, and safe by holding five core engineering
axioms:

1.  **Small Orthogonal Primitives Over Framework Sprawl**:
    -   Everything in the runtime reduces to `core/`'s **six kernel primitives**
        (`Context`, `Event`, `Func`, `Source`, `emit`, `Plugin`) and `Store`'s
        **three graph primitives** (`Node`, `Edge`, `StoreEvent`).
    -   Never invent `Guard`, `Trigger`, `Rule`, or `RulePack` subsystems; every
        rule is a plain `core::Func` grouped into an atomic `core::Plugin`.
2.  **Structural Enforcement Over Prose Conventions**:
    -   Whenever a design rule, bug class, or review finding recurs, encode it
        into types, compile-time checks, lints,
        `tools/verify/doctor.sh --strict`,
        or `imp/tests/architecture_test.rs` — and delete redundant prose once
        enforced.
3.  **Strict Inward Coupling & Capability-vs-Policy Separation**:
    -   Dependencies and trust flow strictly inward
        (`Ring 3 -> Ring 2 -> Ring 1 -> Ring 0`;
        `specs/concentric-trust-rings.md`).
    -   Capabilities (tools, `Source`s, models, transports, tables) never embed
        policy; disabling a policy group must leave its paired capability
        working cleanly.
4.  **Subtract Before You Add**:
    -   Prefer existing stdlib, workspace helpers, declarative config, or
        `ViewSpec` atoms over new abstractions (`laziness-protocol`). When
        replacing an API, migrate all callers and delete the legacy path/shim in
        the same change (`migrate-callers-then-delete-legacy-apis`).
    -   Refactors and module splits must scope responsibilities cleanly for
        parallel work and delete obsolete debt rather than net-adding duplicate
        boilerplate.
5.  **Behavioral Proof Over Proxy Claims**:
    -   Compilation, file mtimes, and self-asserted mocks never prove
        correctness. Every fix or feature ships with behavioral tests that pass
        the **Two-Edit Test** (fail when behavior breaks, pass when internals
        refactor) and verbatim `exit 0` verifier receipts.

--------------------------------------------------------------------------------

## 2. Architecture, Primitives & Trust-Ring Boundaries

### 2.1 Kernel (`core/`) & Storage (`state/store/`) Primitives

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Layer | Canonical Primitives | Hard Invariants |
|---|---|---|
| **Ring 0: `core/` (`impromptu_core`)** | Six flat primitives (`Context` + CoW `Extensions`, `Event` + `EventQueue`, `Func`, `Source`, `emit`, `Plugin`) + domain-free substrate (`child`, `config`, `contracts`, `plugin` + `RuntimeBridge`, `redact`, `rpc`, `stack`, `watch`) + pure zero-I/O slot ABI contracts (`agent`, `pkg`, `protocol`, `state`, `tool`) | `<= 128` `.rs` files (no LOC caps), 0 workspace deps, allowlisted `core/Cargo.toml` deps. **Zero** SQL/storage-engine implementations, domain policy, UI, or vendor-specific code. |
| **Ring 1 Leaf: `packages/turn/` (`impromptu_turn`)** | Turn state machine (`Turn` `RunDriver`, `TurnConfig`, `run_turn_loop`, `run_single_turn_prompt`, `TurnDirective`), `TurnRuntimeBridge`, `model/complete` RPC over `core::{agent,tool}` | `impromptu_core` is the sole workspace dependency; zero `impromptu_store`, sibling plugin, or UI imports; NDJSON strictly on `stdout` (`fd 1`), diagnostics on `stderr`. |
| **Ring 0 Assembly: `imp/`** | Thin `core + packages/*` wiring, 10-command CLI, and `imp up` triad supervisor (`base` plugins + `[[stack]]` layers) | No LOC caps; zero `impl Model\|Plugin\|Func\|Source` or inline `.on`/`.observe`/`.source`/`.tool` in `imp/src/{lib,wiring,bin/imp}.rs`; zero direct `rusqlite`. |
| **Ring 1 Leaf: `state/store/` (`impromptu_store`)** | Typed, tag-native `Node` (non-empty registered kinds), typed `Edge` (`Handle::{Human, Agent, Role, Node}`), append-only `StoreEvent`, CAS `Precondition`/`CommitOp`, `state:<actor>:<key>` `StateFn` adapter, `store_table!` ORM | `default = []` (zero `rusqlite`/`clap`); `features = ["sqlite"]` opt-in; strictly domain-free (`FROZEN_STORE_SRC_FILES`); **never** add UI, telemetry, blob, or product schemas/helpers to `state/store/src/` — owning plugins own their schemas/files and use Store only for generic graph/table/event ops. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.2 Concentric Trust Rings & Acyclic Crate DAG

-   **Strict inward dependency arrow**: `Ring 3b (Repo/Workspace)` ->
    `Ring 3a (User/Operator)` -> `Ring 2 (3P Plugins/MCP, default-deny)` ->
    `Ring 1 (1P Plugins)` -> `Ring 0 (core/)`.
-   **Acyclic crate DAG**: All workspace crates form a Kahn-verified 0-cycle DAG
    (`impromptu_core` has 0 workspace deps; `impromptu_turn` depends only on
    `impromptu_core`; `impromptu_store` stays `default = []` zero-SQLite). The
    former `host/` crate is permanently deleted.
-   **Zero `ui -> imp` or `ui -> packages/*` coupling**: `clients/web/` depends strictly
    on `impromptu_core` and `impromptu_ui_manifest` (plus optional
    `impromptu_ui_assets`; `ui_plugin_dep_count = 0`); never pull `imp/`
    binary/supervisor logic or normal `packages/*` crate deps into `clients/web/`.
-   **Protected roots**: Never edit `core/` or `imp/` without explicit owner
    approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`).
-   **Generalize in OSS first**: Keep `core/`, `imp/`, `packages/`, `clients/web/`,
    `tools/eval/`, `skills/`, `specs/`, and `tools/verify/` 100% free of
    internal
    hostnames, proprietary service names, monorepo/workstation paths, personal
    handles, and secrets (`tools/verify/pre_push_audit.sh`).

--------------------------------------------------------------------------------

## 3. Rust Coding, Boundary, Typing & Hygiene Standards

1.  **Naming (`*Plugin` Ban & Domain Nouns)**:
    -   Every `impl core::Plugin` type uses a bare domain noun (`Fs`, `SafeFs`,
        `Shell`, `SafeShell`, `LoopBreaker`, `Store`, `ProtectedWrites`,
        `Spawn`, `SpawnLimits`, `ActorBridge`, `ActorLiveness`, `TaskDag`,
        `PathLocks`, `ReviewGate`, `PoolCaps`, `WakeRouter`, `AttentionCap`,
        `Swarm`, `Turn`, `Skills`, `Models`, `QuotaGuard`, `Tape`, `Lightbulb`).
    -   **Zero** `*Plugin` struct suffixes, `*Tools` legacy wrappers, or
        `NativePlugin` types anywhere in the codebase.
2.  **Type-System Discipline & Shared Constants**:
    -   Make invalid states unrepresentable with enums, newtypes, and typed
        domain structs derived from authoritative schemas.
    -   Use typed constants/enums on owning crates for cross-crate
        `Event::kind`, `plugin_state` keys, `Node` tags, and RPC method names
        (`METHOD_*`) instead of duplicated raw magic strings.
    -   Never pass raw `String`/`i64` interchangeably across distinct domain IDs
        (`NodeId`, `ActorId`, `ThreadId`, `TaskId`), and never keep synced
        booleans where a state enum belongs.
3.  **Trust Boundaries & Loud Failures**:
    -   Parse external inputs (CLI flags, TOML/JSON5 configs, RPC payloads, HTTP
        bodies, files, untrusted plugin manifests) **once** at the trust
        boundary into typed domain values (`boundary-discipline`).
    -   **Fail loudly on invalid configs/files**: Never use silent
        `.unwrap_or_default()` on config or user-file parsing (`toml`, `json5`,
        `serde_json`, `load_from_file`). Propagate typed `Err` with actionable
        context.
    -   **Zero secrets in `argv`**: Never pass API keys, bearer tokens, or
        `Authorization:` headers via subprocess command-line arguments; use
        `0o600` config files, environment variables (scrubbed on untrusted
        spawns), or stdin.
    -   **No wildcard capabilities**: Never use `emit_allow = ["*"]` in
        `plugin.toml`, and never pass `include_state = true` on hot
        per-step/chunk callbacks (use `ConfigWatch<T>`).
4.  **Subtraction, Prior-Art Reuse & Budget Caps**:
    -   Search the workspace and `Cargo.toml` dependencies before authoring new
        codecs, process/timeout runners (`core::child` / `packages/swarm`),
        redactors, or path helpers (`laziness-protocol`). Reject hand-rolled
        `> 100`-LOC HTTP/1.1 or `TcpStream` transport stacks when `reqwest`,
        `axum`, or `core::rpc` already exists.
    -   **Production `src/` hygiene bans**:
        -   Zero `Mock*` / `MOCK_` doubles or fabricated data outside
            `#[cfg(test)]` / `tests/`.
        -   Zero new `#[allow(dead_code)]`,
            `#[allow(clippy::too_many_arguments)]`, `todo!()`, or
            `unimplemented!()`.
        -   Zero internal helpers marked `pub` without cross-crate callers.
        -   Scope files and functions cleanly by domain/responsibility to enable
            parallel work and avoid duplication, with zero arbitrary LOC caps
            or LOC ratchets (structural, DAG, purity, security, and perf gates
            remain enforced).
5.  **Feature- & Group-Disable Cleanliness**:
    -   Users may disable any optional out-of-process bundle or Agent/Store
        plugin group
        (`[plugins.<name_or_group>].enabled = false`), or UI surface
        (`[ui].enabled = false`).
    -   Never assume optional plugins are compiled in or active; disabled
        packages/widgets must hide cleanly or render an `<imp-state-card>` with
        zero dead controls, `404`/`500` responses, or broken `.tmux` panes.
6.  **Tooling Preference**:
    -   Build repository automation, verifiers, and CLI tools in **Rust** unless
        a shell/Python wrapper is strictly simpler and justified (zero networked
        package installs in scripts).

--------------------------------------------------------------------------------

## 4. TypeScript & UI Code Style Standards

1.  **Strict TypeScript Only**:
    -   Author all frontend code in strict ES2022 `.ts` under `clients/web/` or
        `packages/*/ui/` (`tsconfig.json`, `0` `: any` escapes, `0`
        hand-authored `.js`/`.mjs`/`.cjs`/`.jsx` outside `dist/`, except the
        Node CLI build wrapper `clients/web/tools/build_ui.mjs`).
    -   Compile and verify lockstep via `./clients/web/scripts/build_frontend.sh` and
        `./clients/web/scripts/build_frontend.sh --check` in the same change.
2.  **3-Layer `@imp/*` Frontend DAG**:
    -   `clients/web/theme/` (`@imp/theme`) -> `clients/web/core/` (`@imp/core`) ->
        `clients/web/components/` (`@imp/components`) -> `packages/*/ui/` (served by
        the stateless Rust host in `clients/web/src/static_host.rs`).
    -   Zero cross-package UI imports between `packages/<a>/ui/` and
        `packages/<b>/ui/`; zero `window.__IMP_*` reads inside `clients/web/components/`
        or `packages/*/ui/`; compose strictly via
        `@imp/{theme,core,components}`.
3.  **Zero-Flicker DOM Reconciliation & Safety Doors**:
    -   Set `preserveDom: true` on widgets holding inputs, filters, `<select>`s,
        scroll position, or expanded trees. Patch keyed DOM
        (`reconcileConstructionTree`, `syncOrderedChildren`, `data-row-sig` /
        `data-cell-sig`) instead of `container.innerHTML = ''` on SSE ticks.
    -   Classify every mutating user action via `@imp/doors` (`TwoWay` undoable
        vs. `OneWay` gated by `<imp-confirm-gate>`).
    -   Keep `clients/web/skills/` and
        `packages/flywheel/skills/flywheel/references/ui-feature-map.md` synced
        with disk (`tools/verify/doctor.sh --strict` `#10f`, `#11i`).

--------------------------------------------------------------------------------

## 5. Testing, Verification & Data Honesty Standards

1.  **Behavioral Oracle Strength (The Two-Edit Test)**:
    -   Every bug fix must encode a failing regression test before or alongside
        the fix (`fix-root-causes`, `encode-lessons-in-structure`).
    -   Audit every test with two mental edits: (a) *break the behavior* — if
        the test still passes, reject it as hollow/tautological; (b) *refactor
        private internals while preserving behavior* — if the test breaks,
        reject it as brittle implementation-pinning.
2.  **Zero Fake Data & Explicit Metric Provenance (`explain-the-number`)**:
    -   Block (`P0`) any hardcoded, mock, interpolated, or synthetic values in
        production routes, telemetry rollups, or dashboards.
    -   Every metric or benchmark cited in code, UI, or change descriptions must
        state numerator, denominator, population, time window, and reproducible
        query/command provenance.
3.  **Toggle & UI Test Coverage**:
    -   New config toggles or optional plugin hooks must test **both** enabled
        and disabled paths (`clients/web/tests/plugin_disable_modularity_test.rs`).
    -   UI changes must pass real fail-closed headless Chrome CDP suites
        (`IMP_REQUIRE_CDP=1`: `./tools/verify/test.sh --ui` or `--full-ui`).
4.  **Scaled Verification Pipeline (`tools/verify/`)**:
    -   **Stage 0**: `./tools/verify/doctor.sh --strict` (boundaries, `*Plugin`,
        protected roots, `README.md` sync, `#10a-#10h` UI, `#11a-#11l`
        docs/harness).
    -   **Stage 1**: `./tools/verify/compile.sh`
        (`cargo clippy --workspace --all-targets -- -D warnings` +
        `./clients/web/scripts/build_frontend.sh --check`).
    -   **Stage 2**: `./tools/verify/test.sh` (`--fast` for inner loops, `--ui`
        /
        `--full-ui` for UI, bare `./tools/verify/test.sh` for cross-crate
        sweeps).
    -   **Stage 3**: `./tools/verify/mutants.sh` when applicable.
    -   **Pre-Push Hygiene**: `./tools/verify/pre_push_audit.sh --skip-tests`
        (and
        downstream verifier checks when present).
    -   Always report **verbatim** CLI command, `exit 0` receipt, and exact
        `file:line` citations.

--------------------------------------------------------------------------------

## 6. Holistic Code & Architecture Evaluation Rubric (Reviewers & Watchers)

Code reviewers (`skills/review/SKILL.md`) and automated two-tier Code Health
watchers (frequent **per-component** sweeps over `core`, `imp`, individual
`packages/*`, `ui`, and downstream adapters; periodic **whole-system**
cross-crate sweeps) must evaluate against the same severity bars and fixed-point
discipline below.

### 6.1 Severity Bar (`P0` – `P3`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Severity | Code / Architecture Defect Class | Concrete Trigger Examples | Required Action |
|---|---|---|---|
| **`P0` (Blocker)** | Correctness, concurrency/data loss, trust-boundary hole, fake/mock prod data, failing verifier | Secrets in `argv`; Ring 2/3b privilege escalation; raw `Mock*`/synthetic payload in prod; hollow test masking a bug; failing `doctor.sh`/`clippy`/CDP/unit test; bypassed required review or missing proof receipt. | **Block (`CHANGES REQUESTED`)** immediately; file urgent alert in watchers. |
| **`P1` (High)** | Architectural boundary breach, capability/policy entanglement, incomplete migration, silent config swallow, brittle test | `*Plugin`/`Guard`/`RulePack` types; logic baked into `imp/`; sibling plugin imports; domain schema in `state/store/`; `ui -> imp` coupling; silent `.unwrap_or_default()` on config; twin legacy + new code/tests left behind; implementation-pinned test; missing disabled-path test for new toggle. | **Block (`CHANGES REQUESTED`)**; require structural subtraction or boundary fix. |
| **`P2` (Medium)** | Unnecessary complexity, duplicated helpers, primitive soup, tangled responsibilities | Hand-rolled helper duplicating workspace crate; duplicated logic across files; tangled/overlapping module responsibilities impeding parallel work; new `#[allow(dead_code)]`/`too_many_arguments`; raw magic strings for cross-crate events/keys; unnecessary `pub`; unexplained benchmark number. | **Non-blocking fold-note** on passing PRs unless compounding; **tracked health item** in watchers. |
| **`P3` (Low)** | Localized simplification or doc/comment sharpness | Minor variable naming clarity; redundant prose once structurally enforced. | Fold if touched; **never** block approval or page watchers. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.2 Two-Tier Watcher & Review Fixed-Point Rules

1.  **Per-Component Cadence (High Frequency)**:
    -   Audit individual component boundaries (`core/`, `imp/`, each
        `packages/<name>/`, `clients/web/`, and downstream packages) for protected root
        cap drift, tangled responsibilities impeding parallel work, new lint
        suppressions, intra-crate helper duplication, silent config fallbacks,
        `*Plugin` naming, and dead code.
2.  **Whole-System Cadence (Periodic)**:
    -   Audit cross-crate coupling (`Cargo.toml` DAG, concentric trust rings in
        `specs/concentric-trust-rings.md`, zero non-`store` sibling plugin
        edges, zero `state/store/` domain leakage), cross-crate duplicated
        codecs/transports/runners, raw cross-crate magic strings, and
        `tools/verify/doctor.sh --strict` + `tools/verify/pre_push_audit.sh`
        parity.
3.  **Fixed-Point & Zero-Churn Discipline**:
    -   Group findings deterministically by
        `(rule_id, crate_or_component, file_or_symbol)` and deduplicate against
        open items/ratchets so unchanged baselines never generate repeat alerts.
    -   Do not emit style nits already enforced deterministically by
        `cargo fmt`, `clippy`, `tsc`, or `mdformat`.
    -   Once all concrete `P0`–`P2` boundary, coupling, duplication, and hygiene
        checks pass (and existing ratcheted baselines hold without regression),
        consecutive watcher sweeps over unchanged code **must** report zero new
        findings (`fixed point reached`).
4.  **No-Op When Clean (Do Not Invent Work)**:
    -   If a component or whole-system sweep finds zero concrete `P0`–`P2`
        defects, report clean (`0` findings) and exit — never invent speculative
        abstractions, busywork refactors, or `P2`/`P3` churn.
    -   Automated card-filing watchers promote `P0`/`P1` defects only; `P2`/`P3`
        observations remain non-blocking advisory telemetry.
