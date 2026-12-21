---
name: flywheel
description: >-
  Unified Impromptu development, architecture, UI, fast-landing CL, risk-tiered
  1/1 review, dev-to-main visual promotion, eval-harvest, and self-cleanup
  flywheel skill. Covers the LLM-free event & plugin kernel (core/), plugins
  (plugins/* in base with [[stack]] layers), thin CLI assembly (imp = core +
  plugins), 3-folder @imp/{theme,core,components} UI stack, verifiers/ pipeline,
  fail-closed landing gate, and automatic worker, agent-state-dir, workspace,
  and scratch self-cleanup. Auto-triggers on any Impromptu design,
  implementation, UI, refactor, review, submission, promotion, or cleanup task.
tags:
  - impromptu
  - flywheel
  - architecture
  - ui
  - plugins
  - verification
  - review
  - cleanup
---

# Impromptu Flywheel & Development Contract

Single unified operational and architectural skill for developing, verifying,
landing, promoting, and maintaining Impromptu — sequestered in
`plugins/flywheel/` (declarative leaf-mergeable `[flywheel]` config,
`landing_gate` policy, `cleanup` policy, and `flywheel_cleanup` tool).
Downstream `[[stack]]` layers customize concrete VCS, build-offload, CI,
promotion, and eval commands via leaf-merged `[flywheel.*]` keys without forking
this workflow.

Code is the source of truth; load only the subsystem reference in §3 that
matches your task, and update its `Live at HEAD`, `In-Flight`, and
`Queued Target` sections in the same change whenever contracts move.

--------------------------------------------------------------------------------

## 1. Fast-Landing Change Loop, Risk-Tiered `1/1` Review & Self-Cleanup

### 1.1 Fast-Landing Change Loop (Single-Concern, Rolling Immediate Submit)

Target **`<= 6–8 min` end-to-end** (`<= 15–20` worker steps / `<= 5 min` worker,
`<= 60s` single-pass `1/1` review, `<= 1 min` submit & promote):

1.  **Lead Zero-Diagnosis Fast-Delegate & Small Single-Concern Slice**:
    -   **Lead zero-diagnosis fast-delegate:** Leads never spend 20 steps
        reading code to pre-diagnose; route, card, and assign actionable
        requests immediately at face value with concrete pointers in 1–2 steps
        so workers start executing within `< 60s`.
    -   Write concise **`<= 4`-bullet acceptance criteria** focused on
        observable behavior and edge cases; do **not** paste redundant
        boilerplate verifier/gate paragraphs that role prompts and this skill
        already carry.
    -   Split work into small single-concern tasks with disjoint
        1-change-per-task file slices; never mix unrelated concerns in one task
        or change.
    -   Non-trivial tasks MUST declare `### Must-Handle Edge Cases` (3–5
        concrete boundary/failure cases + exact test oracle) and
        `### Non-Goals`.
    -   For complex architecture or ABI tasks, run a 1-minute reviewer
        pre-coding spot check on the 3-bullet plan + edge cases before editing.
2.  **Isolated Per-Task Workspaces & Shared Compile Cache**:
    -   Run disjoint tasks concurrently in separate isolated workspaces (git
        worktree or `[flywheel.workspace].create_cmd`); never serialize
        independent tasks in one shared checkout.
    -   Use a shared lock-free compiler cache (e.g. `sccache`) across ephemeral
        workspaces so cold compiles stay fast, and let cleanup prune
        per-workspace cold `target`/build artifacts.
3.  **Lean Plan-First Contract (`<= 3` Bullets) & Fast First Edit**:
    -   Start editing after **`<= 3–5` targeted reads** (batch independent reads
        and searches in parallel; skip broad exploratory tours).
    -   Post a `<= 3`-bullet plan on the task thread with an explicit
        `### Principles Applied` citation (`>= 1` principle from
        [`../../../../skills/references/principles/`](../../../../skills/references/principles/)).
4.  **Writer Hygiene, Subtraction Gate & Regression-Test-Before-Patch**:
    -   Search workspace and existing dependencies before writing new helpers;
        delete replaced legacy code and tests in the same change.
    -   Reject raw HTTP-1.1/socket stacks, `#[allow(dead_code)]`,
        `#[allow(clippy::...)]`, silent `.unwrap_or_default()` on config parses,
        secrets in subprocess `argv`, and raw magic status/event strings.
    -   For bug fixes, encode a failing automated regression test before
        patching the root cause.
5.  **One Fast Inner-Loop Pass, Early Draft Upload, Then Parallel Offload & Dev
    Staging**:
    -   Run **ONE** fast deterministic inner-loop pass first
        (`./verifiers/doctor.sh --strict`, fast OSS leak check
        `./verifiers/pre_push_audit.sh --fast` — falling back to
        `./verifiers/pre_push_audit.sh --skip-tests` if `--fast` is unavailable
        — and a targeted unit/TypeScript check). Never re-run the same green
        suite 3x on unchanged bytes, and skip full-repo suites on every edit.
    -   Step-gating: never advance on `exit != 0` (up to 5 retries).
    -   **Upload pending draft immediately (before heavy tests or `dev`
        staging):** As soon as that fast inner-loop pass succeeds, upload a
        draft pending change (`[flywheel.landing].upload_draft_cmd`) and
        immediately record `task_update(..., pending_cl="<id>")` so remote CI,
        static analyzers, and automated reviewers run in parallel (and retries
        resume the same change instead of duplicating it).
    -   **Run scoped tests and ephemeral `dev` verification in parallel:** Run
        offloaded tests on **only** the touched package(s) (`[flywheel.verify]`)
        in parallel with an isolated per-worker **ephemeral** loopback
        `dev`-server (`--bind 127.0.0.1 --port 0`, fresh temp config/store dir,
        reaped on exit) + proportional visual proof (§5b). Never restart or
        overwrite a shared post-submit `dev` canary (e.g. `:7701`) from
        pre-review workers, and skip ephemeral server startup on pure docs,
        test-only, or offline-CLI tasks that do not affect the running
        server/UI.
    -   If any edits follow the initial draft upload (fixes from tests,
        ephemeral `dev` verification, visual inspection, or review), re-run
        **only** affected checks (and re-run ephemeral `dev` verify/capture if
        server/UI files changed) and re-upload a fresh snapshot to the same
        `pending_cl` before transitioning to `status:in_review`.
    -   Draft-only pending changes (`hold_pending` / `draft_only`) headed
        straight to external automated review may skip internal board review.
6.  **30-Second Worker Pre-Review Self-Diff Audit**:
    -   Before moving a task to `status:in_review`, audit the full diff against
        every acceptance criterion, edge case, description claim, and hygiene
        gate (§5a) while context is warm, then move straight to
        `status:in_review` (target `<= 15–20` worker steps, `<= 5 min`).
    -   Reuse already-green receipts from the exact final bytes (do not repeat
        passing suites unless edits followed); post verbatim CLI command, exit
        code, and terminal receipt (zero fabricated data).

### 1.2 Risk-Tiered Single-Pass `1/1` Review & `2x` Shift-Left Rule

-   **Default `1/1` review routing** (`default_required_approvals = 1`, target
    **`<= 60s`** single-pass audit):
    -   Route core, ABI, concurrency, and store tasks to a strong/deep reviewer
        model.
    -   Route UI, documentation, and mechanical tasks to a fast reviewer model.
    -   Reserve `2/2` strictly for high-risk ABI or production infrastructure.
-   **Zero duplicate passing runs**: Reviewers complete a single-pass `1/1`
    audit in `<= 60s` — checking the diff, principles citation, hygiene gates,
    and verbatim CLI/CI receipts without re-running identical passing suites
    unless concrete suspicion or P0/P1 risk exists.
-   **Approve over P2/P3 nits**: Never block `approve` on P2/P3 nits or 1–5 line
    cleanup items — approve with a non-blocking fold-before-submit note. Reject
    (`verdict = "changes"`) only on P0/P1 correctness, safety, spec, or gate
    defects.
-   **`2x` shift-left rule**: Encode any mechanical check caught twice by
    reviewers into fast deterministic verifiers (`verifiers/doctor.sh`) so
    workers fail-fast in seconds before review.

### 1.3 Rolling Immediate Submit, Fail-Closed `LandingGate` & Eval Harvest

Zero fixed-cadence batching — as soon as a change passes `1/1` review:

1.  Fold any non-blocking reviewer nits and re-run targeted checks if touched.
2.  Submit immediately (`[flywheel.landing].submit_cmd`) and verify the landed
    reference (`submitted_cl` / `merge_commit` via
    `[flywheel.landing].verify_submitted_cmd`).
3.  When `[flywheel.promotion].dev_url` is configured, complete the Mandatory
    Dev -> Main Promotion Gate (§5b) and record `dev_verified`.
4.  **Fail-Closed `LandingGate` (`store.commit.before`)**:
    -   Blocks `status:done` when `pending_cl` is set without `submitted_cl`
        (unless tagged `hold_pending` or resolved as `already_shipped`,
        `no_code`, `duplicate`, or `wontfix`).
    -   Blocks `status:done` when `require_dev_gate` is active (default `true`
        whenever `promotion.dev_url` is configured) and a code task lacks
        `dev_verified`.
    -   Runs optional `landing.verify_submitted_cmd` (passing `FLYWHEEL_TASK_ID`
        and `FLYWHEEL_SUBMITTED_CL` via env, never shell interpolation).
5.  **Multi-Feedback Eval Harvest**: When a task closes `status:done` with a
    verified `submitted_cl` after `>= 1` reviewer `changes` round, a follow-up
    user correction, or non-trivial debugging back-and-forth, flag it as
    eval-worthy and invoke `[flywheel.landing].eval_extract_cmd` (when
    configured by the host or org overlay) to emit a self-contained eval bundle.

### 1.4 Automatic & On-Demand Self-Cleanup (`Cleanup` + `flywheel_cleanup`)

Triggered automatically via `store.commit.after` when a task reaches
`status:done` and callable idempotently via `flywheel_cleanup`
(`dry_run: true`):

1.  **Ephemeral worker & per-agent state-dir reaping**: Retires finished
    ephemeral task workers whose tasks are terminal and removes their dead
    `<agent_state_root>/<worker_id>/` directory (including `agent.stderr.log`
    and per-agent cold build/state subdirs), canonicalized strictly inside
    `[flywheel.cleanup].agent_state_root` with zero symlink escapes. Strictly
    preserves standing agents (`lead`, `reviewer`, `workerN`), any worker with
    an active `in_progress`/`in_review`/`approved` task, and any directory with
    a live holder PID.
2.  **Clean workspace & cold build artifact removal**: Removes the task's
    registered isolated workspace (and its cold `target`/build dir) **only**
    after canonicalizing strictly inside `[flywheel.workspace].root` (never repo
    root or `$HOME`) and verifying cleanliness (`status_cmd` or
    `git status --porcelain` exits `0` with empty stdout). Dirty workspaces are
    **never deleted** — preserved untouched and reported in `preserved_dirty`.
3.  **Scratch temp pruning**: Removes closed-task-scoped temporary directories
    matching `[flywheel.cleanup].tmp_prefixes` that have no live holder PIDs and
    exceed `tmp_grace_secs`.

--------------------------------------------------------------------------------

## 2. Hard Architectural & Naming Rules (Non-Negotiable)

1.  **`imp` Is Strictly `core + plugins` (Zero Baked-In Logic)**:
    -   `imp/` only parses CLI/config and wires `impromptu_core` and `plugins/*`
        together (the former host crate is permanently deleted). Never bake
        domain behavior, model logic, policy rules, storage logic, or agent
        supervision into `imp/`.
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
        `Swarm`, `Feedback`, `FeedbackFlywheel`, `Flywheel`, `LandingGate`,
        `WorkspaceCleaner`.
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
        `Spawn`, `Flywheel`): disabling a policy (such as `SafeFs`, `SafeShell`,
        `QuotaGuard`, `LandingGate`, or `Lightbulb`) must leave tools, models,
        and transports working. Only trusted operator/human principals may
        disable or weaken policy groups — never tainted turns or non-human
        actors.
5.  **Acyclic Crate DAG, Unified `[[stack]]`, OSS-First Purity & Code Hygiene**:
    -   Workspace crates form a Kahn-verified 0-cycle DAG (`core/` has 0
        workspace deps; `plugins/turn/` depends only on `impromptu_core`;
        `plugins/store/` stays a zero-SQLite leaf with `default = []`). All 1P
        `plugins/*` live in `base` and customize via ordered `[[stack]]`
        `{ label, path }` layers (`config.toml` + `plugins/<name>/`). Never use
        wildcard `emit_allow = ["*"]` in `plugin.toml`. Avoid
        `include_state = true` on per-step/chunk callbacks; use `ConfigWatch<T>`
        (`core/src/watch.rs`) for hot-reloaded config.
    -   **Generalize in OSS first**: define generic traits, config seams, and
        RPC contracts in OSS crates, and plug environment- or vendor-specific
        implementations into an isolated downstream adapter tree outside OSS.
        Keep `core/`, `plugins/`, `imp/`, `ui/`, `eval/`, `skills/`, and
        `verifiers/` 100% free of internal hostnames, proprietary service names,
        monorepo/workstation paths, personal handles, and secrets
        (`./verifiers/pre_push_audit.sh`).
    -   Production `src/` carries zero `Mock*`/`MOCK_` doubles,
        `#[allow(dead_code)]`, `#[allow(clippy::...)]`, `todo!()` /
        `unimplemented!()`, silent `.unwrap_or_default()` on config/file parses,
        or secrets/`Authorization:` headers in subprocess `argv`. Scripts run
        zero networked package installs. Apply
        [`../../../../skills/references/principles/`](../../../../skills/references/principles/)
        and
        [`../../../../skills/review/SKILL.md`](../../../../skills/review/SKILL.md).

--------------------------------------------------------------------------------

## 3. Progressive-Disclosure Subsystem Router & Slice Placement

Read **only** the reference(s) covering the subsystem you are designing,
changing, or reviewing:

Subsystem / Task                                                                               | Load Reference                                                                                                                                                                | Scope Covered
---------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------
**Kernel events, `Func`s, `StateFn`, `core/` substrate, `imp` assembly, capability vs policy** | [`references/kernel.md`](references/kernel.md)                                                                                                                                | `core/` (6 non-LLM primitives + RPC/config/`[[stack]]`/child/plugin substrate, `Func.on` `OR` + `Option<StateFn>` joins, C0 single-event rollback, `EmitRouter`, `Plugin` group unit), `plugins/turn/`, `plugins/services/`, `imp = core + plugins/*`, and decoupled policy matrix.
**`Store` graph, CAS, `StateFn` bridge, commit hooks, write protection**                       | [`references/store.md`](references/store.md)                                                                                                                                  | Unified `plugins/store/` (`default = []` zero-SQLite + opt-in `sqlite`, `store/*` RPC), tag-native `Node + Edge + StoreEvent` (zero `Node.kind`, zero `agents` table), `Handle`, `Precondition`/`CommitOp` CAS, `impl Plugin for Store`, `state:<actor>:<key>` `StateFn` adapter, `store.commit.{before,after,apply}` + `after_cursor`, `ProtectedWrites`, and HMAC capability-token auth.
**Agent spawning, symmetric Actor graph, cross-agent coordination, `Lightbulb`**               | [`references/swarm.md`](references/swarm.md)                                                                                                                                  | `plugins/swarm/`: Store-free `Spawn` + `SpawnLimits`; `store`-feature `N`-human & `M`-agent Actors, `ActorBridge`, Store-scope coordination `Plugin`s (`ActorLiveness`, `TaskDag`, `PathLocks`, `ReviewGate`, `PoolCaps`, `WakeRouter`, `AttentionCap`), `Lightbulb`, and `Workspace` plugin.
**UI server, `plugin_graph` contracts & group toggles, Lightbulb UI, CDP tests**               | [`references/ui.md`](references/ui.md)                                                                                                                                        | `ui/src/`, `ui/theme/`, `ui/core/`, `ui/components/`, `plugins/*/ui/`, `plugin_graph` dependency web & contract checks, `ContractGraph`, Lightbulb UI, `ui/scripts/build_frontend.sh`, and fail-closed Chrome CDP tests.
**UI `@imp/*` v2 architecture, components, tokens, `plugins/*/ui/`, `ui/skills/`**             | [`references/ui-architecture.md`](references/ui-architecture.md) · [`references/ui-feature-map.md`](references/ui-feature-map.md)                                             | 3-folder `@imp/{theme,core,components}` ES2022 stack (`ui/theme/`, `ui/core/`, `ui/components/`), linear DAG, state ownership, `ui/static/`, `plugins/*/ui/`, `ui/skills/`, and complete UI feature-map inventory.
**Canonical Code & Visual Style References + Evaluation Rubrics**                              | [`../../../../docs/CODE_STYLE.md`](../../../../docs/CODE_STYLE.md) · [`../../../../docs/VISUAL_STYLE.md`](../../../../docs/VISUAL_STYLE.md)                                   | Engineering philosophy, Rust/TS standards, concentric trust rings (`docs/CONCENTRIC_TRUST_RINGS.md`), OKLCH surfaces, `@imp/*` component contracts, and fixed-point evaluation rubrics.
**Live workspace inspection, extensions & verification**                                       | [`../../../../skills/hacking-impromptu/SKILL.md`](../../../../skills/hacking-impromptu/SKILL.md) · [`../../../../skills/verify/SKILL.md`](../../../../skills/verify/SKILL.md) | `imp inspect`, declarative `SKILL.md` / TOML tools / `plugin.toml` bundles, and multi-stage `verifiers/` execution.

### Quick Slice Placement ("Where Does X Go?")

-   **Agent workflow / judgment** -> `skills/<name>/SKILL.md` (repo-neutral) or
    `plugins/<p>/skills/<name>/SKILL.md` (plugin/repo-specific).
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
-   **UI route, component, token, layout, or plugin UI** -> `ui/` or
    `plugins/<p>/ui/` (`references/ui.md`, `references/ui-architecture.md`, and
    `references/ui-feature-map.md`).
-   **Platform / proprietary integration** -> Generic seam in OSS first;
    concrete adapter strictly in a downstream directory outside OSS.
-   **Protected root (`core/`, `imp/`) or abstraction mismatch** -> **STOP**:
    apply §2.3 Abstraction Integrity Gate and obtain explicit owner sign-off
    before editing.

--------------------------------------------------------------------------------

## 4. Six Kernel Primitives & Protected Directories

`core/` (`impromptu_core`, `<= 16,000` LOC) defines six non-LLM event primitives
plus domain-free plugin/RPC/config/`[[stack]]`/child substrate; turn/model/tool
contracts live in `plugins/turn/`, `PluginHost`/policy/settings in
`plugins/services/`, storage (`Node`, `Edge`, `StoreEvent`) in `plugins/store/`,
and UI primitives in `ui/{theme,core,components}/`:

\#    | Kernel Primitive (`core/`)                 | Canonical Contract                                                                                                                                                                                                                                                                | Higher-Layer & UI Pairing
----- | ------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------
**1** | **`Context` + `Extensions`**               | Execution scope holding `funcs`, `sources`, CoW typed `Extensions` (`ExtMergeFn`), `StateFn`/`StatePutFn`, `RunDriver`, `ForkHook`, `fork()`, transactional `install()`, and `run()`.                                                                                             | `plugins/turn/src/turn/mod.rs` (`Model`, `ModelSlot`, `TurnState`, `TurnDirective`), `plugins/turn/` (`Turn`), `core/src/watch.rs` (`ConfigWatch<T>`)
**2** | **`Event` + `EventQueue`**                 | `{ kind, payload, priority, meta }` on a priority-then-FIFO queue; C0-atomic single-event dispatch (write-before-emit).                                                                                                                                                           | `ui/src/sse.rs` live SSE & `@imp/core` motion (`ui/core/motion.ts`)
**3** | **`Func` (`on` + `Option<StateFn>`)**      | `(Input, Option<StateFn>) -> BoxFut<Result<Output, String>>` with `on: Vec<String>` (`OR` dispatch) and `Output.state_patch`; tools add `JsonSchema` + `DoorClass` (`Read`, `TwoWay`, `OneWay`) in `plugins/turn/`.                                                               | `ui/core/doors.ts` (`TwoWay` undo, `OneWay` `<imp-confirm-gate>`)
**4** | **`Source`**                               | Async background producer pushing `Event`s into `EventQueue` until `CancellationToken` fires.                                                                                                                                                                                     | `StoreWatcher` (`plugins/store/src/watcher.rs`), `plugins/cron/`, `ui/core/transports/store.ts`
**5** | **`emit` (`EmitRouter` / `SchemeRouter`)** | Cycle-bounded (`DEFAULT_MAX_EVENT_DEPTH = 16`) local and `<scheme>://` outbound routing (`store://`, `agent://`, `http(s)://`, ...) backed by `Func` handlers.                                                                                                                    | Cross-actor wakes & UI/network event delivery
**6** | **`Plugin` (`core::Plugin`)**              | Atomic install & toggle group (`name`, fallible `register`), bridged to manifest-driven OOP bundles (`plugin.toml`, `[[groups]]`, `CORE_PLUGIN_RPC_VERSION = 1`, live `config/reload`) via `core/src/plugin/` + `plugins/turn/src/plugin/` + `plugins/services/src/plugin_host/`. | `@imp/components` (`ui/components/`), `ui/src/plugin_graph.rs`

### Protected Directories (Owner Approval Required)

Never edit protected roots without explicit owner sign-off (enforced by
`verifiers/doctor.sh`; unlocked only with `IMPROMPTU_OWNER_APPROVED_CORE=1`
after approval):

Protected Root | Role                                                                                                    | Enforced Invariants
-------------- | ------------------------------------------------------------------------------------------------------- | -------------------
`core/`        | Pure non-LLM event kernel + plugin/RPC/config/`[[stack]]`/child substrate                               | `core/src/ <= 16,000` LOC (`<= 32` files, `core/src/lib.rs <= 650`); 0 workspace deps; allowlisted `core/Cargo.toml` deps; 0 LLM/Model/Token/Prompt/Completion/DoorClass/DoorVerdict/store/UI symbols
`imp/`         | Thin `core + plugins` composition host & CLI (`imp/src/bin/imp.rs`, `imp/src/{lib,wiring,builtins}.rs`) | `imp/src/bin/imp.rs <= 30` LOC; `imp/src/lib.rs <= 465` LOC; 0 baked-in `Model`/`Plugin`/`Func`/`Source` impls, supervisor, process-signal `nix`, or direct `rusqlite`; 1P OSS plugins in `base` linked strictly via `imp/src/builtins.rs` over `core::rpc`

--------------------------------------------------------------------------------

## 5. Verification Pipeline (`verifiers/`), Pre-Submit Clean-Up (§5a) & Dev -> Main Gate (§5b)

-   **Stage 0 (`./verifiers/doctor.sh --strict`)**: Core/imp/plugin boundary
    purity, permanent retired-host deletion gate, Kahn 0-cycle crate DAG, zero
    `*Plugin` check, protected-paths gate, `README.md` sync, `#10a-#10i` UI
    checks (including fail-closed CDP coverage), and `#11a-#11k`
    harness/skill-path freshness.
-   **Stage 1 (`./verifiers/compile.sh`)**:
    `cargo clippy --workspace --all-targets -- -D warnings` +
    `./ui/scripts/build_frontend.sh --check`.
-   **Stage 2 (`./verifiers/test.sh [--fast] [TARGET|--ui|--full-ui]`)**: Use
    `--fast [TARGET|--changed-file <path>]` for inner loops; `--ui` for
    feature-scoped fail-closed headless Chrome CDP (`IMP_REQUIRE_CDP=1`, zero
    skipped browser passes); `--full-ui` for shared UI/SDK refactors; and bare
    `./verifiers/test.sh` for cross-crate sweeps +
    `./verifiers/pre_push_audit.sh --skip-tests`.
-   **Stage 3 (`./verifiers/mutants.sh`)**: Boundary sweep + diff-scoped
    `cargo-mutants` when installed.

Scale proportionally (docs/skills -> Stage 0 + `pre_push_audit.sh --skip-tests`;
single-crate fix -> Stages 0–2 scoped; cross-crate/UI/architecture -> full
sweep). Never advance past `exit != 0`.

### 5a. Pre-Submit Clean-Up & Feature-Modularity Gate

Run before requesting review **and** again after any rebase
(`../../../../skills/review/SKILL.md` §2.7 blocks submission until complete):

1.  **24-Principle Clean-Up & Canonical Style**: Audit
    `skills/references/principles/` against
    [`../../../../docs/CODE_STYLE.md`](../../../../docs/CODE_STYLE.md) (and
    [`../../../../docs/VISUAL_STYLE.md`](../../../../docs/VISUAL_STYLE.md) for
    UI changes): delete dead code, shims, duplicate helpers, and unused
    config/flags; validate once at boundaries with typed domain contracts and
    loud config errors; fix root causes; and verify behavioral tests fail
    without the fix.
2.  **Boundary & Naming Audit**: Re-check §2.1–§2.5 (`imp = core + plugins`, 0
    `*Plugin`, 0 `Guard`/`Trigger`/`Rule`/`RulePack`, Capability != Policy, 0
    sibling plugin imports, protected roots untouched unless owner-approved, 0
    internal leaks).
3.  **Feature- & Group-Disable Modularity**: Users may disable any optional OOP
    bundle or Agent/Store plugin group
    (`[plugins.<name_or_group>].enabled = false`), or UI surface
    (`[ui].enabled = false`). Disabling a policy group must leave its paired
    capability working; disabled plugins/views must hide or show clean empty
    states in `ui/src/plugins.rs` and `plugins/*/ui/` with zero dead controls,
    `404`/`500` errors, or broken layouts; and new toggles must test both
    enabled and disabled paths.
4.  **Pre-Submit Receipt**: Include verbatim `exit 0` receipts from the single
    passing run of `./verifiers/doctor.sh --strict`, scaled compile/test stages
    (§5), and `./verifiers/pre_push_audit.sh --fast` (or `--skip-tests` for full
    pre-push export checks) on the final bytes — do not re-run already-green
    suites without intervening edits — plus a 1-line clean-up and disabled-path
    summary in the review handoff.

### 5b. Mandatory Dev -> Main Promotion Gate (Impromptu Self-Development)

Whenever an agent develops **Impromptu itself** (any edit to Impromptu's binary,
plugins, store, runtime, or UI), changes **MUST NEVER** flip directly onto the
live `main` server/UI unverified, and an agent **MUST NEVER** restart or
self-clobber its own running `main` server mid-task. (Unrelated non-Impromptu
user repositories/tasks do not trigger this Impromptu dev-server gate; pure
docs, test-only, and offline-CLI tasks that do not affect the running server/UI
skip worker-side `dev`-server deployment.)

Execute this 4-step promotion gate before flipping `main` (after uploading the
early draft `pending_cl` once the single fast inner-loop pass succeeds per §1.1
step 5, running steps 1 and 2 in parallel; re-upload a fresh snapshot if any
edits follow before `status:in_review`):

1.  **Pre-Review: Verify on an Isolated Ephemeral `--port 0` Server** (skip for
    pure docs, test-only, or offline-CLI tasks): Compile the candidate binary
    and frontend bundle (`./ui/scripts/build_frontend.sh` for UI changes) and
    run pre-review verification against an isolated per-worker ephemeral
    `--bind 127.0.0.1 --port 0` instance (fresh temp config/store/log dir,
    unconditionally killed and reaped on exit), leaving both `main` and the
    shared post-submit `dev` canary untouched so parallel workers never queue or
    clobber each other's `boot_id` or staged binaries. Verify `/readyz` and
    `/healthz` probes pass. (The shared `dev` canary via `stage_dev_cmd` and its
    `dev_verified` receipt are strictly reserved for post-submit canary/promote
    and explicit operator deploys, serialized by a target-scoped
    `<dev_install_dir>/.dev_deploy.lock` independent of per-agent
    `XDG_STATE_HOME`.)
2.  **Pass the Proportional Automated Test Gate (in parallel with step 1)**:
    Reuse the green `./verifiers/doctor.sh --strict` and fast OSS leak-check
    receipts from §1.1 step 5 when bytes are unchanged, and run tests on
    **only** the touched package(s) (scoped unit/integration tests for
    backend/core/plugin changes; fail-closed headless Chrome CDP
    `--ui`/`--full-ui` with `IMP_REQUIRE_CDP=1` for UI/UX).
3.  **Single-Command Screenshot Capture (UI Changes) & Motion-Only Video**:
    -   Run the single prebuilt capture command configured by the stack against
        the worker's isolated ephemeral `--port 0` server (never target the
        shared post-submit `dev` canary pre-review, and never hand-write ad-hoc
        CDP/ffmpeg scripts) to capture real rendered desktop + mobile PNG
        screenshots and check zero console/network errors and zero
        clipping/overflow.
    -   Capture a screen-capture video walkthrough **ONLY** when animation,
        transition, gesture, or streaming UI behavior changed — **not** on
        static layout, copy, or asset bugfixes.
    -   Multimodally inspect the captured PNGs (plus video/frames only when
        captured) **once** against
        [`../../../../docs/VISUAL_STYLE.md`](../../../../docs/VISUAL_STYLE.md),
        attach the paths and verbatim `exit 0` receipts on the task thread, and
        move straight to `status:in_review`. The `reviewer` inspects them once
        before calling `task_review(verdict="approve")`.
    -   **Fail-closed invariant**: Missing or failing required `dev` health,
        tests, screenshots, or required motion video leaves `main` untouched and
        yields `task_review(verdict="changes")`.
4.  **Post-Submit Shared `dev` Canary & Atomic Promotion to `main`**: Only after
    `reviewer` approval + verified submit, stage and verify the submitted
    revision on the shared `dev` canary (`stage_dev_cmd`, serialized under
    `<dev_install_dir>/.dev_deploy.lock`) to record `dev_verified`, then
    atomically promote from a clean tree to `main` (`promote_main_cmd`) while
    preserving a `.prev` rollback copy (`rollback_cmd`), and verify `/readyz`
    immediately (auto-rolling back on probe failure).

--------------------------------------------------------------------------------

## 6. "Touch X -> Update Y" Coupling Matrix

If you touch **X**                                                                                                                          | You must update / verify **Y**                                                                                                                                                                                                                                                                                  | Gate
------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----
Subsystem contracts in `core/`, `imp/`, `plugins/turn/`, `plugins/services/`, `plugins/store/`, `plugins/swarm/`, `plugins/tape/`, or `ui/` | Update matching `plugins/flywheel/skills/flywheel/references/{kernel,store,swarm,ui}.md` (and flip `In-Flight` / `Queued Target` -> `Live at HEAD` when shipped)                                                                                                                                                | Review + `doctor.sh` `#11h`
Any `.ts` / `.tsx` file (`ui/`, `plugins/*/ui/`)                                                                                            | Run `./ui/scripts/build_frontend.sh`, keep `plugins/flywheel/skills/flywheel/references/ui-feature-map.md` synced, pass `./verifiers/test.sh --ui` (`--full-ui` for shared core/chrome)                                                                                                                         | `doctor.sh` `#10f`/`#10h`/`#11i`, `pre_push_audit.sh`
Plugin capabilities, callbacks, tables, or `[[groups]]` (`plugins/*/plugin.toml`, `Func.meta`)                                              | Keep `annotate_contract` metadata and `plugin.toml` `[[groups]]` aligned, zero wildcard `emit_allow`, and test enabled + disabled paths                                                                                                                                                                         | `doctor.sh`, contract checks
Crate deps, `.rs` files, or top-level crates (`core/`, `imp/`, `ui/`, `eval/`, `verifiers/`, `plugins/*`)                                   | Update owning `Cargo.toml` (and co-located build manifest if present) + owning `README.md` (`plugins/README.md` tracks `plugins/*`)                                                                                                                                                                             | `doctor.sh`, `compile.sh`
Protected root (`core/`, `imp/`)                                                                                                            | Apply §2.3 Gate, get owner approval (`IMPROMPTU_OWNER_APPROVED_CORE=1`), pass `imp/tests/architecture_test.rs`                                                                                                                                                                                                  | `doctor.sh`
`ui/skills/*`                                                                                                                               | Update `ui/src/api_skills.rs` registration and shipped UI skill inventory                                                                                                                                                                                                                                       | `doctor.sh` `#11i`
Any Impromptu self-development change before flipping live `main`                                                                           | Verify pre-review on an isolated ephemeral `--port 0` server/UI (skip for pure docs/test-only/offline-CLI; never restart the shared post-submit `dev` canary), pass proportional tests + `verifiers/doctor.sh --strict` once, capture & inspect mobile+desktop screenshots for UI changes (video ONLY for animation/transition/gesture/streaming changes), obtain `reviewer` `approve`, then verify post-submit on the shared `dev` canary (`.dev_deploy.lock`) before atomic `main` promotion with `.prev` rollback (§5b) | Review + §5b Dev -> Main Gate
Any OSS file (`core/`, `plugins/`, `imp/`, `ui/`, `eval/`, `skills/`, `verifiers/`)                                                         | Keep 100% OSS-pure, verify all cited repo-relative paths exist, run `./verifiers/doctor.sh --strict`, `./verifiers/pre_push_audit.sh`, and §5a                                                                                                                                                                  | Enforced
