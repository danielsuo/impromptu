---
name: developing-impromptu
description: >-
  Architectural rules and progressive-disclosure router for Impromptu across the
  pure event kernel (core/), runtime substrate (host/), plugins (plugins/*),
  thin CLI assembly (imp = core + plugins), UI (ui/ + developing-impromptu-ui),
  and eval/. Enforces imp = core + plugins, zero *Plugin type names, the
  Abstraction Integrity Gate, capability-vs-policy separation, strict OSS
  purity, and the verifiers/ pipeline. Auto-triggers on any Impromptu design,
  implementation, refactor, or review task.
tags:
  - impromptu
  - architecture
  - feature-map
  - plugins
  - verification
  - guidelines
---

# Developing Impromptu

Build and evolve Impromptu from **small orthogonal primitives**, **decoupled
capability and policy `core::Plugin`s**, **strict open-source boundaries**, and
**deterministic verification**. Code is the source of truth; load only the
subsystem reference in §2 that matches your task, and update its `Live at HEAD`,
`In-Flight`, and `Queued Target` sections in the same change whenever contracts
move.

--------------------------------------------------------------------------------

## 1. Hard Architectural & Naming Rules (Non-Negotiable)

1.  **`imp` Is Strictly `core + plugins` (Zero Baked-In Logic)**:
    -   `imp/` only parses CLI/config and wires `impromptu_core`,
        `impromptu_host`, and `plugins/*` together. Never bake domain behavior,
        model logic, policy rules, storage logic, or agent supervision into
        `imp/`.
    -   Enforced invariants (`verifiers/doctor.sh`,
        `imp/tests/architecture_test.rs`, `verifiers/pre_push_audit.sh`):
        `imp/src/bin/imp.rs <= 30` LOC; `imp/src/lib.rs <= 465` LOC; zero
        `impl Model | Plugin | Func | Source` in
        `imp/src/{lib,wiring,bin/imp}.rs`; zero inline
        `.on`/`.observe`/`.source`/`.tool` in `imp/src/lib.rs`; zero
        supervisor/lifecycle modules or `nix` dependency in `imp/`; and zero
        compile-time dependencies on out-of-process or SQLite plugin crates
        (`models`, `net`, `tape`, `telemetry`, `rusqlite`, or
        `impromptu_store`'s `sqlite` feature).
2.  **Never Name Structs or Types `*Plugin`**:
    -   Give every `impl core::Plugin` type a bare domain noun: `Fs`, `SafeFs`,
        `Shell`, `SafeShell`, `LoopBreaker`, `Net`, `SafeNet`, `Turn`,
        `TurnRetry`, `Gemini`, `Models`, `QuotaGuard`, `Skills`, `SkillGuards`,
        `Tape`, `Lightbulb`, `ToolPolicy`, `Rbac`, `Store`, `ProtectedWrites`,
        `Spawn`, `SpawnLimits`, `ActorBridge`, `ActorLiveness`, `TaskDag`,
        `PathLocks`, `ReviewGate`, `PoolCaps`, `WakeRouter`, `AttentionCap`,
        `Swarm`.
    -   Zero `pub struct *Plugin` suffixes (and zero legacy `*Tools` or
        `NativePlugin` wrappers) anywhere in the workspace, enforced by
        `verifiers/doctor.sh` and `imp/tests/architecture_test.rs`.
3.  **Abstraction Integrity Gate (Stop and Raise Mismatches)**:
    -   Whenever a feature request does not fit `core/`'s six primitives
        (`Context`, `Event`, `Func`, `Source`, `emit`, `Plugin`), `Store`'s
        three graph primitives (`Node`, `Edge`, `StoreEvent`), or plugin
        boundaries cleanly, **stop and raise the mismatch to the user** before
        coding. Present concrete options to either **rework the feature** or
        **rethink the abstraction**.
    -   Never break or bend abstractions to force a fit (for example: putting
        LLM/tool/policy types into `core/`, baking runtime logic into `imp/`,
        importing sibling `plugins/*`, adding domain schemas to
        `plugins/store/`, or bundling policy checks into capability plugins).
4.  **Capability != Policy & `Func`-Only Rules**:
    -   Do **not** invent `Guard`, `Trigger`, `Rule`, or `RulePack` subsystems.
        Every rule is a plain `core::Func` with multi-event `OR` dispatch
        (`on: Vec<String>`) and `(Input, Option<StateFn>)` +
        `Output.state_patch` for cross-event joins (`A` and `B` without `C`).
    -   `core::Plugin` is the atomic enable/disable **group** unit (both
        in-process via `Context::install` and in multi-group out-of-process
        binaries via `[[groups]]` in `plugin.toml` with live `config/reload`).
    -   Register each `Func`/`Plugin` on the entity `Context` that owns its
        boundary (`[plugins.<group>]` routed automatically by `plugin.toml`
        `scope`): single-agent rules on the Agent `Context`; cross-agent
        coordination rules on `Store`'s hook `Context`.
    -   Never bundle policy rules inside capability/tool/model `Plugin`s (`Fs`,
        `Shell`, `Net`, `Gemini`, `Models`, `Turn`, `Tape`, `Skills`, `Store`,
        `Spawn`): disabling a policy (such as `SafeFs`, `SafeShell`,
        `QuotaGuard`, or `Lightbulb`) must leave tools, models, and transports
        working. Only trusted operator/human principals may disable or weaken
        policy groups — never tainted turns or non-human actors.
5.  **Zero Sibling Coupling, OSS-First Purity & Code Hygiene**:
    -   `plugins/*` crates never import sibling plugins; they share only
        `impromptu_core`, `impromptu_host`, and the zero-SQLite leaf
        `impromptu_store` (`default = []`). Never use wildcard
        `emit_allow = ["*"]` in `plugin.toml`. Avoid `include_state = true` on
        per-step/chunk callbacks; use `ConfigWatch<T>`
        (`host/src/config/watch.rs`) for hot-reloaded config.
    -   **Generalize in OSS first**: define generic traits, config seams, and
        RPC contracts in OSS crates, and plug environment- or vendor-specific
        implementations into an isolated downstream adapter tree outside OSS.
        Keep `core/`, `host/`, `plugins/`, `imp/`, `ui/`, `eval/`, `skills/`,
        and `verifiers/` 100% free of internal hostnames,
        proprietary service names, monorepo/workstation paths, personal handles,
        and secrets (`./verifiers/pre_push_audit.sh`).
    -   Production `src/` carries zero `Mock*`/`MOCK_` doubles,
        `#[allow(dead_code)]`, `#[allow(clippy::...)]`, `todo!()` /
        `unimplemented!()`, silent `.unwrap_or_default()` on config/file parses,
        or secrets/`Authorization:` headers in subprocess `argv`. Scripts run
        zero networked package installs. Apply `../references/principles/` and
        `../review/SKILL.md`.

--------------------------------------------------------------------------------

## 2. Progressive-Disclosure Subsystem Router

Read **only** the reference(s) covering the subsystem you are designing,
changing, or reviewing:

| Subsystem / Task | Load Reference | Scope Covered |
|---|---|---|
| **Kernel events, `Func`s, `StateFn`, `host/`, `imp` assembly, capability vs policy** | [`references/kernel.md`](references/kernel.md) | `core/` (6 non-LLM primitives, `Func.on` `OR` + `Option<StateFn>` joins, C0 single-event rollback, `EmitRouter`, `Plugin` group unit), `host/` (turn/model/tool contracts, `[[groups]]` multi-group OOP, live `config/reload`, `ToolPolicy`), `imp = core + host + plugins/*`, `Turn` `RunDriver`, decoupled policy matrix, and queued `Turn` recovery / `ModelSlot` / `ModelRouter` / `advisor` / batch transactions. |
| **`Store` graph, CAS, `StateFn` bridge, commit hooks, write protection** | [`references/store.md`](references/store.md) | Unified `plugins/store/` (`default = []` zero-SQLite + opt-in `sqlite`, `store/*` RPC), tag-native `Node + Edge + StoreEvent` (zero `Node.kind`, zero `agents` table), `Handle`, `Precondition`/`CommitOp` CAS, `impl Plugin for Store`, `state:<actor>:<key>` `StateFn` adapter, `store.commit.{before,after,apply}` + `after_cursor`, `ProtectedWrites`, HMAC capability-token auth, and queued domain-freedom cleanup. |
| **Agent spawning, symmetric Actor graph, cross-agent coordination, `Lightbulb`** | [`references/swarm.md`](references/swarm.md) | `plugins/swarm/`: Store-free `Spawn` (`default = []`, `agent://`, optional workspace) + `SpawnLimits`; `store`-feature `N`-human (`human:<id>`) & `M`-agent (`agent:<id>`) Actors, `ActorBridge` (visible reply/error guarantee), 7 Store-scope coordination `Plugin`s (`ActorLiveness`, `TaskDag`, `PathLocks`, `ReviewGate`, `PoolCaps`, `WakeRouter`, `AttentionCap`), 3-layer rule encoding, silent `Lightbulb` `idea` `Node`s (`plugins/tape/src/lightbulb.rs`), OSS vs platform-adapter split, in-flight `Workspace` plugin, and queued URI-inferred `EmitRouter` topology. |
| **UI server, `plugin_graph` contracts & group toggles, Lightbulb UI, CDP tests** | [`references/ui.md`](references/ui.md) | `ui/src/`, `ui/core/`, `ui/widgets/*`, frozen `ui/tmux/`, `plugin_graph` dependency web & contract checks (`host/src/plugin/discovery/mod.rs`, `ui/src/plugin_graph.rs`), in-flight unified `ContractGraph` + atomic/cascade `Plugin` group toggles & schema param UI, Lightbulb `idea` lifecycle (`ui/src/api_friction.rs`, `ui/widgets/friction/`), `ui/scripts/build_frontend.sh`, and fail-closed Chrome CDP tests. |
| **UI `@imp/*` SDK, components, tokens, layouts, widgets, `ui/skills/`** | [`../developing-impromptu-ui/SKILL.md`](../developing-impromptu-ui/SKILL.md) | 5-module `@imp/*` ES2022 SDK (`ui/sdk/`), pure `ui/components/`, `ui/assets/tokens.css`, `ui/layouts/*.tmux`, `ui/presets/*.view.json`, `ui/skills/`, and [`../developing-impromptu-ui/references/feature-map.md`](../developing-impromptu-ui/references/feature-map.md). |
| **Canonical Code & Visual Style References + Evaluation Rubrics** | [`../../docs/CODE_STYLE.md`](../../docs/CODE_STYLE.md) · [`../../docs/VISUAL_STYLE.md`](../../docs/VISUAL_STYLE.md) | Engineering philosophy, Rust/TS standards, 6 kernel + 3 Store primitives, concentric trust rings (`docs/CONCENTRIC_TRUST_RINGS.md`), OKLCH surfaces, `@imp/*` component contracts, and fixed-point evaluation rubrics for reviewers & watchers. |
| **Live workspace inspection, extensions & verification** | [`../hacking-impromptu/SKILL.md`](../hacking-impromptu/SKILL.md) · [`../verify/SKILL.md`](../verify/SKILL.md) | `imp inspect`, declarative `SKILL.md` / TOML tools / `plugin.toml` bundles, and multi-stage `verifiers/` execution. |

### Quick Slice Placement ("Where Does X Go?")

-   **Agent workflow / judgment** -> `skills/<name>/SKILL.md` or
    `plugins/<p>/skills/<name>/SKILL.md`.
-   **Stateless CLI wrapper tool** -> Declarative TOML tool (`[tools].paths` or
    `plugins/<p>/plugin.toml`).
-   **Capability (tools, `Source`, transport, model, domain table)** -> Owning
    or new `plugins/<name>/{Cargo.toml,plugin.toml,src/lib.rs,tests/,README.md}`
    (`kind = "capability"` in `[[groups]]`; 0 sibling plugin imports).
-   **Policy / rule (single-agent or cross-agent)** -> Separate default-enabled
    `core::Plugin` (`kind = "policy"` in `[[groups]]`) in the owning domain
    crate, registered on Agent `Context` (local) or `Store` `Context`
    (cross-agent) — never embedded in capability code or `imp/`.
-   **Storage engine or remote DB backend** -> `plugins/store/src/` (generic
    graph/CAS/ORM/RPC only; frozen file set) or standalone OOP Store backend
    implementing `plugins/store/src/rpc.rs`.
-   **UI route, pane, component, layout, or widget** -> `ui/` or
    `plugins/<p>/assets/` (`references/ui.md` +
    `../developing-impromptu-ui/SKILL.md`).
-   **Platform / proprietary integration** -> Generic seam in OSS first;
    concrete adapter strictly in a downstream directory outside OSS.
-   **Protected root (`core/`, `host/`, `ui/tmux/`, `imp/`) or abstraction
    mismatch** -> **STOP**: apply §1.3 Abstraction Integrity Gate and obtain
    explicit owner sign-off before editing.

--------------------------------------------------------------------------------

## 3. Six Kernel Primitives & Runtime Layers

`core/` (`impromptu_core`, 4 files, `<= 1,050` LOC) defines **only** six
non-LLM primitives; agent/model/plugin contracts live in `host/`, storage in
`plugins/store/`, the LLM step loop in `plugins/turn/` (`Turn` via `RunDriver`),
and UI primitives in `ui/sdk/`:

| # | Kernel Primitive (`core/`) | Canonical Contract | Higher-Layer & UI Pairing |
|---|---|---|---|
| **1** | **`Context` + `Extensions`** | Execution scope holding `funcs`, `sources`, CoW typed `Extensions` (`ExtMergeFn`), `StateFn`/`StatePutFn`, `RunDriver`, `ForkHook`, `fork()`, transactional `install()`, and `run()`. | `host/src/turn/mod.rs` (`Model`, `ModelSlot`, `TurnState`, `TurnDirective`), `plugins/turn/` (`Turn`), `host/src/config/watch.rs` (`ConfigWatch<T>`) |
| **2** | **`Event` + `EventQueue`** | `{ kind, payload, priority, meta }` on a priority-then-FIFO queue; C0-atomic single-event dispatch (write-before-emit). | `ui/src/sse.rs` live SSE & `@imp/motion` (`ui/sdk/motion.ts`) |
| **3** | **`Func` (`on` + `Option<StateFn>`)** | `(Input, Option<StateFn>) -> BoxFut<Result<Output, String>>` with `on: Vec<String>` (`OR` dispatch) and `Output.state_patch`; tools add `JsonSchema` + `DoorClass` (`Read`, `TwoWay`, `OneWay`) in `host/`. | `@imp/doors` (`ui/sdk/doors.ts`: `TwoWay` undo, `OneWay` `ConfirmGate`) |
| **4** | **`Source`** | Async background producer pushing `Event`s into `EventQueue` until `CancellationToken` fires. | `StoreWatcher` (`plugins/store/src/watcher.rs`), `plugins/cron/`, `@imp/store` (`ui/sdk/store.ts`) |
| **5** | **`emit` (`EmitRouter` / `SchemeRouter`)** | Cycle-bounded (`DEFAULT_MAX_EVENT_DEPTH = 16`) local and `<scheme>://` outbound routing (`store://`, `agent://`, `http(s)://`, ...) backed by `Func` handlers. | Cross-actor wakes & UI/network event delivery |
| **6** | **`Plugin` (`core::Plugin`)** | Atomic install & toggle group (`name`, fallible `register`), bridged to manifest-driven OOP bundles (`plugin.toml`, `[[groups]]`, `CORE_PLUGIN_RPC_VERSION = 1`, live `config/reload`) via `host/src/plugin/`. | `@imp/components` (`ui/sdk/components.ts`), `ui/widgets/plugin_graph/` |

--------------------------------------------------------------------------------

## 4. Protected Directories (Owner Approval Required)

Never edit protected roots without explicit owner sign-off (enforced by
`verifiers/doctor.sh`; unlocked only with `IMPROMPTU_OWNER_APPROVED_CORE=1`
after approval):

| Protected Root | Role | Enforced Invariants |
|---|---|---|
| `core/` | Pure non-LLM event kernel (`core/src/{lib,types,kernel,emit}.rs`) | Exactly 4 `.rs` files; `core/src/ <= 1,050` LOC (`core/src/lib.rs <= 650`); 4 deps (`serde`, `serde_json`, `tokio`, `tokio-util`); 0 LLM/policy/RPC/UI symbols |
| `host/` | Agent/turn/tool types, OOP plugin host/RPC, config, process & `ToolPolicy` | Allowlisted `host/Cargo.toml` deps (`impromptu_core` only workspace dep; 0 `impromptu_store` / plugin / UI imports) |
| `ui/tmux/` | Frozen domain-free layout-math kernel | `ui/tmux/src/ <= 1,500` LOC; `ui/tmux/assets/index.html <= 450` lines; private `TmuxEngine.state`; 0 workspace/Store/SQLite/PTY deps |
| `imp/` | Thin `core + plugins` composition host & CLI (`imp/src/bin/imp.rs`, `imp/src/{lib,wiring,builtins}.rs`) | `imp/src/bin/imp.rs <= 30` LOC; `imp/src/lib.rs <= 465` LOC; 0 baked-in `Model`/`Plugin`/`Func`/`Source` impls, supervisor, `nix`, or direct `rusqlite`; 18 1P OSS plugins linked strictly via `imp/src/builtins.rs` over `host::rpc` |

--------------------------------------------------------------------------------

## 5. Verification Pipeline (`../verify/SKILL.md` & `verifiers/`)

-   **Stage 0 (`./verifiers/doctor.sh --strict`)**: Core/host/imp/plugin
    boundary purity, zero `*Plugin` check, protected-paths gate, `README.md`
    sync, `#10a-#10h` UI checks (including fail-closed CDP coverage), and
    `#11a-#11i` harness/skill-path freshness.
-   **Stage 1 (`./verifiers/compile.sh`)**:
    `cargo clippy --workspace --all-targets -- -D warnings` +
    `./ui/scripts/build_frontend.sh --check`.
-   **Stage 2 (`./verifiers/test.sh [--fast] [TARGET|--ui|--full-ui]`)**: Use
    `--fast [TARGET|--changed-file <path>]` for inner loops (falls back to
    `doctor.sh --strict` on docs/skills-only diffs); `--ui` for feature-scoped
    fail-closed headless Chrome CDP (`IMP_REQUIRE_CDP=1`, zero skipped browser
    passes); `--full-ui` for shared UI/SDK refactors
    (`ui/tests/full_ui_cdp_sweep_test.rs` + all `impromptu_ui` CDP suites); and
    bare `./verifiers/test.sh` for cross-crate sweeps +
    `./verifiers/pre_push_audit.sh --skip-tests`. Run **one** active build/test
    process per task and avoid redundant reruns over unchanged targets.
-   **Stage 3 (`./verifiers/mutants.sh`)**: Boundary sweep + diff-scoped
    `cargo-mutants` when installed.

Scale proportionally (docs/skills -> Stage 0 + `pre_push_audit.sh --skip-tests`;
single-crate fix -> Stages 0–2 scoped; cross-crate/UI/architecture -> full
sweep). Never advance past `exit != 0`.

--------------------------------------------------------------------------------

## 5a. Pre-Submit Clean-Up & Feature-Modularity Gate

Run before requesting review **and** again after any rebase
(`../review/SKILL.md` §2.7 blocks submission until complete):

1.  **24-Principle Clean-Up & Canonical Style**:
    Audit `skills/references/principles/` against
    [`../../docs/CODE_STYLE.md`](../../docs/CODE_STYLE.md) (and
    [`../../docs/VISUAL_STYLE.md`](../../docs/VISUAL_STYLE.md) for UI changes):
    delete dead code, shims, duplicate helpers, and unused config/flags
    (`subtract-before-you-add`, `migrate-callers-then-delete-legacy-apis`,
    `laziness-protocol`); validate once at boundaries with typed domain
    contracts and loud config errors (`boundary-discipline`,
    `type-system-discipline`, `model-the-domain`, `minimize-reader-load`); fix
    root causes (`fix-root-causes`, `encode-lessons-in-structure`); and verify
    behavioral tests fail without the fix (`test-behavior-not-implementation`,
    `prove-it-works`).
2.  **Boundary & Naming Audit**: Re-check §1.1–§1.5 (`imp = core + plugins`, 0
    `*Plugin`, 0 `Guard`/`Trigger`/`Rule`/`RulePack`, Capability != Policy, 0
    sibling plugin imports, protected roots untouched unless owner-approved, 0
    internal leaks).
3.  **Feature- & Group-Disable Modularity**: Users may disable any optional OOP
    bundle or Agent/Store plugin group (`[plugins.<name_or_group>].enabled =
    false`), or UI surface (`[ui].enabled = false`). Never assume optional
    plugins are installed or enabled; disabling a policy group must leave its
    paired capability working;
    disabled plugins/widgets must hide or show clean empty states in
    `ui/src/plugins.rs` and `ui/widgets/*` with zero dead controls, `404`/`500`
    errors, or broken `ui/layouts/*.tmux` panes; and new toggles must test both
    enabled and disabled paths.
4.  **Pre-Submit Receipt**: Run `./verifiers/doctor.sh --strict`, scaled
    compile/test stages (§5), and `./verifiers/pre_push_audit.sh --skip-tests`;
    include verbatim `exit 0` receipts plus a 1-line clean-up and disabled-path
    summary in the review handoff.

--------------------------------------------------------------------------------

## 6. "Touch X -> Update Y" Coupling Matrix

| If you touch **X** | You must update / verify **Y** | Gate |
|---|---|---|
| Subsystem contracts in `core/`, `host/`, `imp/`, `plugins/store/`, `plugins/swarm/`, `plugins/tape/`, or `ui/` | Update matching `skills/developing-impromptu/references/{kernel,store,swarm,ui}.md` (and flip `In-Flight` / `Queued Target` -> `Live at HEAD` when shipped) | Review + `doctor.sh` `#11h` |
| Any `.ts` / `.tsx` file (`ui/`, `plugins/*/assets/`) | Run `./ui/scripts/build_frontend.sh`, keep `ui/sdk/widget_sdk.d.ts` + `skills/developing-impromptu-ui/references/feature-map.md` synced, pass `./verifiers/test.sh --ui` (`--full-ui` for shared SDK/chrome) | `doctor.sh` `#10f`/`#10h`/`#11i`, `pre_push_audit.sh` |
| Plugin capabilities, callbacks, tables, or `[[groups]]` (`plugins/*/plugin.toml`, `Func.meta`) | Keep `annotate_contract` metadata and `plugin.toml` `[[groups]]` aligned, zero wildcard `emit_allow`, and test enabled + disabled paths | `doctor.sh`, contract checks |
| Crate deps, `.rs` files, or top-level crates (`core/`, `host/`, `imp/`, `ui/`, `ui/tmux/`, `eval/`, `verifiers/`, `plugins/*`) | Update owning `Cargo.toml` (and co-located build manifest if present) + owning `README.md` (`plugins/README.md` tracks `plugins/*`) | `doctor.sh`, `compile.sh` |
| Protected root (`core/`, `host/`, `ui/tmux/`, `imp/`) | Apply §1.3 Gate, get owner approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`), pass `imp/tests/architecture_test.rs` | `doctor.sh` |
| `ui/skills/*` | Update `ui/src/api_skills.rs` registration and shipped UI skill inventory | `doctor.sh` `#11i` |
| Any OSS file (`core/`, `host/`, `plugins/`, `imp/`, `ui/`, `eval/`, `skills/`, `verifiers/`) | Keep 100% OSS-pure, verify all cited repo-relative paths exist, run `./verifiers/doctor.sh --strict`, `./verifiers/pre_push_audit.sh`, and §5a | Enforced |
