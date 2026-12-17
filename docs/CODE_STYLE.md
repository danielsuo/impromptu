# Impromptu Code Style, Architecture & Evaluation Reference

Authoritative engineering philosophy, Rust and TypeScript coding standards,
architectural boundary invariants, and evaluation rubric for Impromptu (`core/`,
`host/`, `imp/`, `plugins/*`, `ui/`, `eval/`, `verifiers/`, and
downstream adapter crates). Both human/agent reviewers and automated Code
Health watchers must evaluate against this single specification so architectural
reviews and structural health checks remain consistent and converge to a fixed
point.

Pair with `ARCHITECTURE.md`, [`CONCENTRIC_TRUST_RINGS.md`](CONCENTRIC_TRUST_RINGS.md),
[`VISUAL_STYLE.md`](VISUAL_STYLE.md), `skills/developing-impromptu/SKILL.md`,
and `skills/review/SKILL.md`.

--------------------------------------------------------------------------------

## 1. Engineering Philosophy

Impromptu stays fast, hackable, and safe by holding five core engineering
axioms:

1.  **Small Orthogonal Primitives Over Framework Sprawl**:
    -   Everything in the runtime reduces to `core/`'s **six kernel
        primitives** (`Context`, `Event`, `Func`, `Source`, `emit`, `Plugin`)
        and `Store`'s **three graph primitives** (`Node`, `Edge`, `StoreEvent`).
    -   Never invent `Guard`, `Trigger`, `Rule`, or `RulePack` subsystems;
        every rule is a plain `core::Func` grouped into an atomic
        `core::Plugin`.
2.  **Structural Enforcement Over Prose Conventions**:
    -   Whenever a design rule, bug class, or review finding recurs, encode it
        into types, compile-time checks, lints, `verifiers/doctor.sh --strict`,
        or `imp/tests/architecture_test.rs` — and delete redundant prose once
        enforced.
3.  **Strict Inward Coupling & Capability-vs-Policy Separation**:
    -   Dependencies and trust flow strictly inward (`Ring 3 -> Ring 2 ->
        Ring 1 -> Ring 0`; `docs/CONCENTRIC_TRUST_RINGS.md`).
    -   Capabilities (tools, `Source`s, models, transports, tables) never
        embed policy; disabling a policy group must leave its paired capability
        working cleanly.
4.  **Subtract Before You Add**:
    -   Prefer existing stdlib, workspace helpers, declarative config, or
        `ViewSpec` atoms over new abstractions (`laziness-protocol`). When
        replacing an API, migrate all callers and delete the legacy path/shim
        in the same change (`migrate-callers-then-delete-legacy-apis`).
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

### 2.1 Kernel (`core/`) & Storage (`plugins/store/`) Primitives

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Layer | Canonical Primitives | Hard Invariants |
|---|---|---|
| **Ring 0: `core/` (`impromptu_core`)** | `Context` (+ CoW `Extensions`, `StateFn`/`StatePutFn`, `RunDriver`, `ForkHook`), `Event` (`EventQueue`, C0 write-before-emit), `Func` (`on: Vec<String>` OR + `Option<StateFn>` joins), `Source`, `emit` (`EmitRouter`/`SchemeRouter`, `DEFAULT_MAX_EVENT_DEPTH = 16`), `Plugin` (atomic `Context::install` group) | Strictly `<= 4` `.rs` files, `<= 1,050` LOC (`core/src/lib.rs <= 650`), 4 deps (`serde`, `serde_json`, `tokio`, `tokio-util`). **Zero** LLM, `Model`, `DoorClass`, RPC, config, UI, or `Store` types. |
| **Ring 0: `host/` (`impromptu_host`)** | Turn/model/tool contracts (`Model`, `ModelSlot`, `DoorClass`, `TurnDirective`, `ToolAuthorizer`), `annotate_contract`, OOP `CORE_PLUGIN_RPC_VERSION = 1` + `[[groups]]`, `ConfigWatch<T>`, `validate_json_schema` | `impromptu_core` is the sole workspace dependency; zero `impromptu_store`, plugin, or UI imports; NDJSON strictly on `stdout` (`fd 1`), diagnostics on `stderr`. |
| **Ring 0: `ui/tmux/` (`impromptu_tmux`)** | `Session -> Window -> SplitNode -> Pane`, priority `EventQueue`, verb-only `TmuxEngine` | `<= 1,500` Rust src LOC; `ui/tmux/assets/index.html <= 450` lines; private `TmuxEngine.state`; zero workspace, SQLite, domain, or PTY deps. |
| **Ring 0 Assembly: `imp/`** | Thin `core + host + plugins/*` wiring + CLI | `imp/src/bin/imp.rs <= 30` LOC; `imp/src/lib.rs <= 465` LOC; zero `impl Model\|Plugin\|Func\|Source` or inline `.on`/`.observe`/`.source`/`.tool` in `imp/src/{lib,wiring,bin/imp}.rs`; zero `nix`, supervisor, or SQLite/OOP plugin crate deps. |
| **Ring 1 Leaf: `plugins/store/` (`impromptu_store`)** | Tag-native `Node` (zero `Node.kind`), typed `Edge` (`Handle::{Human, Agent, Role, Node}`), append-only `StoreEvent`, CAS `Precondition`/`CommitOp`, `state:<actor>:<key>` `StateFn` adapter, `store_table!` ORM | `default = []` (zero `rusqlite`/`clap`); `features = ["sqlite"]` opt-in; strictly domain-free (`FROZEN_STORE_SRC_FILES`); **never** add UI, telemetry, blob, or product schemas/helpers to `plugins/store/src/` — owning plugins own their schemas/files and use Store only for generic graph/table/event ops. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.2 Concentric Trust Rings & Zero Sibling Coupling

-   **Strict inward dependency arrow**: `Ring 3b (Repo/Workspace)` ->
    `Ring 3a (User/Operator)` -> `Ring 2 (3P Plugins/MCP, default-deny)` ->
    `Ring 1 (1P Plugins)` -> `Ring 0 (core/, host/, ui/tmux/)`.
-   **Zero non-`store` sibling plugin imports**: `plugins/<a/>` may depend
    inward on `impromptu_core`, `impromptu_host`, and zero-SQLite
    `impromptu_store` (`default = []`), never on sibling `plugins/<b/>`.
-   **Zero `ui -> imp` coupling**: `ui/` composes `impromptu_store`, `host`,
    and injected services cleanly; never pull `imp/` binary/supervisor logic
    into `ui/`.
-   **Protected roots**: Never edit `core/`, `host/`, `ui/tmux/`, or `imp/`
    without explicit owner approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`).
-   **Generalize in OSS first**: Keep `core/`, `host/`, `imp/`, `plugins/`,
    `ui/`, `eval/`, `skills/`, `docs/`, and `verifiers/` 100% free
    of internal hostnames, proprietary service names, monorepo/workstation
    paths, personal handles, and secrets (`verifiers/pre_push_audit.sh`).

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
    -   Parse external inputs (CLI flags, TOML/JSON5 configs, RPC payloads,
        HTTP bodies, files, untrusted plugin manifests) **once** at the trust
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
        codecs, process/timeout runners (`host::process` / `plugins/swarm`),
        redactors, or path helpers (`laziness-protocol`). Reject hand-rolled
        `> 100`-LOC HTTP/1.1 or `TcpStream` transport stacks when `reqwest`,
        `axum`, or `host::rpc` already exists.
    -   **Production `src/` hygiene bans**:
        -   Zero `Mock*` / `MOCK_` doubles or fabricated data outside
            `#[cfg(test)]` / `tests/`.
        -   Zero new `#[allow(dead_code)]`,
            `#[allow(clippy::too_many_arguments)]`, `todo!()`, or
            `unimplemented!()`.
        -   Zero internal helpers marked `pub` without cross-crate callers.
        -   Scope files and functions cleanly by domain/responsibility to enable
            parallel work and avoid duplication, without arbitrary
            file/function/diff LOC caps (protected architectural root caps in
            §2.1 still apply).
5.  **Feature- & Group-Disable Cleanliness**:
    -   Users may disable any optional OOP bundle or Agent/Store plugin group
        (`[plugins.<name_or_group>].enabled = false`), or UI surface
        (`[ui].enabled = false`).
    -   Never assume optional plugins are compiled in or active; disabled
        plugins/widgets must hide cleanly or render an `<imp-state-card>` with
        zero dead controls, `404`/`500` responses, or broken `.tmux` panes.
6.  **Tooling Preference**:
    -   Build repository automation, verifiers, and CLI tools in **Rust**
        unless a shell/Python wrapper is strictly simpler and justified (zero
        networked package installs in scripts).

--------------------------------------------------------------------------------

## 4. TypeScript & UI Code Style Standards

1.  **Strict TypeScript Only**:
    -   Author all frontend code in strict ES2022 `.ts` under `ui/` or
        `plugins/*/assets/` (`tsconfig.json`, `0` `: any` escapes, `0`
        hand-authored `.js`/`.mjs`/`.cjs`/`.jsx` outside `dist/`).
    -   Compile and verify lockstep via `./ui/scripts/build_frontend.sh` and
        `./ui/scripts/build_frontend.sh --check` in the same change.
2.  **5-Module `@imp/*` Layering DAG**:
    -   `Layer 0 (ui/tmux/)` -> `Layer 1 (ui/assets/tokens.css)` ->
        `Layer 2 (ui/components/)` -> `Layer 3 (ui/core/ & ui/sdk/)` ->
        `Layer 4 (ui/widgets/<name>/ & plugins/*/assets/)` ->
        `Layer 5 (ui/layouts/, ui/skills/, ui/src/)`.
    -   Zero cross-widget imports between `ui/widgets/<a/>` and
        `ui/widgets/<b/>`; zero `window.__IMP_*` reads inside `ui/components/`
        or `ui/widgets/*`; compose strictly via
        `@imp/{components,motion,store,doors}` (`ui/sdk/widget_sdk.d.ts`).
3.  **Zero-Flicker DOM Reconciliation & Safety Doors**:
    -   Set `preserveDom: true` on widgets holding inputs, filters, `<select>`s,
        scroll position, or expanded trees. Patch keyed DOM
        (`reconcileConstructionTree`, `syncOrderedChildren`, `data-row-sig` /
        `data-cell-sig`) instead of `container.innerHTML = ''` on SSE ticks.
    -   Classify every mutating user action via `@imp/doors` (`TwoWay` undoable
        vs. `OneWay` gated by `<imp-confirm-gate>`).
    -   Keep `ui/skills/` and
        `skills/developing-impromptu-ui/references/feature-map.md` synced with
        disk (`verifiers/doctor.sh --strict` `#10f`, `#11i`).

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
    -   Every metric or benchmark cited in code, UI, or change descriptions
        must state numerator, denominator, population, time window, and
        reproducible query/command provenance.
3.  **Toggle & UI Test Coverage**:
    -   New config toggles or optional plugin hooks must test **both** enabled
        and disabled paths (`ui/tests/plugin_disable_modularity_test.rs`).
    -   UI changes must pass real fail-closed headless Chrome CDP suites
        (`IMP_REQUIRE_CDP=1`: `./verifiers/test.sh --ui` or `--full-ui`).
4.  **Scaled Verification Pipeline (`verifiers/`)**:
    -   **Stage 0**: `./verifiers/doctor.sh --strict` (boundaries, `*Plugin`,
        protected roots, `README.md` sync, `#10a-#10h` UI, `#11a-#11k`
        docs/harness).
    -   **Stage 1**: `./verifiers/compile.sh` (`cargo clippy --workspace
        --all-targets -- -D warnings` +
        `./ui/scripts/build_frontend.sh --check`).
    -   **Stage 2**: `./verifiers/test.sh` (`--fast` for inner loops, `--ui` /
        `--full-ui` for UI, bare `./verifiers/test.sh` for cross-crate sweeps).
    -   **Stage 3**: `./verifiers/mutants.sh` when applicable.
    -   **Pre-Push Hygiene**: `./verifiers/pre_push_audit.sh --skip-tests` (and
        downstream verifier checks when present).
    -   Always report **verbatim** CLI command, `exit 0` receipt, and exact
        `file:line` citations.

--------------------------------------------------------------------------------

## 6. Holistic Code & Architecture Evaluation Rubric (Reviewers & Watchers)

Code reviewers (`skills/review/SKILL.md`) and automated two-tier Code Health
watchers (frequent **per-component** sweeps over `core`, `host`, `imp`,
individual `plugins/*`, `ui`, and downstream adapters; periodic **whole-system**
cross-crate sweeps) must evaluate against the same severity bars and fixed-point
discipline below.

### 6.1 Severity Bar (`P0` – `P3`)

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Severity | Code / Architecture Defect Class | Concrete Trigger Examples | Required Action |
|---|---|---|---|
| **`P0` (Blocker)** | Correctness, concurrency/data loss, trust-boundary hole, fake/mock prod data, failing verifier | Secrets in `argv`; Ring 2/3b privilege escalation; raw `Mock*`/synthetic payload in prod; hollow test masking a bug; failing `doctor.sh`/`clippy`/CDP/unit test; bypassed required review or missing proof receipt. | **Block (`CHANGES REQUESTED`)** immediately; file urgent alert in watchers. |
| **`P1` (High)** | Architectural boundary breach, capability/policy entanglement, incomplete migration, silent config swallow, brittle test | `*Plugin`/`Guard`/`RulePack` types; logic baked into `imp/`; sibling plugin imports; domain schema in `plugins/store/`; `ui -> imp` coupling; silent `.unwrap_or_default()` on config; twin legacy + new code/tests left behind; implementation-pinned test; missing disabled-path test for new toggle. | **Block (`CHANGES REQUESTED`)**; require structural subtraction or boundary fix. |
| **`P2` (Medium)** | Unnecessary complexity, duplicated helpers, primitive soup, tangled responsibilities | Hand-rolled helper duplicating workspace crate; duplicated logic across files; tangled/overlapping module responsibilities impeding parallel work; new `#[allow(dead_code)]`/`too_many_arguments`; raw magic strings for cross-crate events/keys; unnecessary `pub`; unexplained benchmark number. | **Non-blocking fold-note** on passing PRs unless compounding; **tracked health item** in watchers. |
| **`P3` (Low)** | Localized simplification or doc/comment sharpness | Minor variable naming clarity; redundant prose once structurally enforced. | Fold if touched; **never** block approval or page watchers. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 6.2 Two-Tier Watcher & Review Fixed-Point Rules

1.  **Per-Component Cadence (High Frequency)**:
    -   Audit individual component boundaries (`core/`, `host/`, `imp/`, each
        `plugins/<name>/`, `ui/`, and downstream packages) for protected root
        cap drift, tangled responsibilities impeding parallel work, new lint
        suppressions, intra-crate helper duplication, silent config fallbacks,
        `*Plugin` naming, and dead code.
2.  **Whole-System Cadence (Periodic)**:
    -   Audit cross-crate coupling (`Cargo.toml` DAG, concentric trust rings in
        `docs/CONCENTRIC_TRUST_RINGS.md`, zero non-`store` sibling plugin edges,
        zero `plugins/store/` domain leakage), cross-crate duplicated
        codecs/transports/runners, raw cross-crate magic strings, and
        `verifiers/doctor.sh --strict` + `verifiers/pre_push_audit.sh` parity.
3.  **Fixed-Point & Zero-Churn Discipline**:
    -   Group findings deterministically by `(rule_id, crate_or_component,
        file_or_symbol)` and deduplicate against open items/ratchets so
        unchanged baselines never generate repeat alerts.
    -   Do not emit style nits already enforced deterministically by `cargo
        fmt`, `clippy`, `tsc`, or `mdformat`.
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
