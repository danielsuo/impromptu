---
name: flywheel
description: >-
  Unified Impromptu development, architecture, coordination axioms, UI,
  fast-landing change loop, risk-tiered 1/1 review, dev-to-main promotion,
  eval-harvest, and self-cleanup skill. Covers core/, packages/* ([[stack]]),
  imp = core + plugins, @imp/* UI, tools/verify/, MergeTrain/PromoteTrain,
  landing_gate, and cleanup.
tags: [impromptu, flywheel, architecture, swarm, ui, plugins, verification, review]
---

# Impromptu Flywheel & Development Contract

Canonical contract for developing, verifying, reviewing, landing, and promoting
Impromptu — owned by `packages/flywheel/` (`[flywheel]` config, `MergeTrain`,
`PromoteTrain`, `landing_gate`, `cleanup`, `flywheel_cleanup`). Downstream
`[[stack]]` layers bind VCS, build-offload, CI, promotion, and eval commands via
`[flywheel.*]` without forking this skill. Load only the matching reference in
§4; update `Live at HEAD` / `In-Flight` / `Queued Target` markers in the same
change when contracts shift.

## 1. Fast-Landing Loop, `1/1` Review & Promotion

1.  **Economy of Force & Disjoint Slicing**: Route clear single-concern asks in
    1–2 steps on the zero-`pm` direct fast lane (one scoped worker + one
    reviewer, plus optional `advisor`; reserve multi-agent fan-out for genuinely
    independent slices). Escalate multi-slice or repeatedly blocked goals to a
    scoped `agent:pm-task-<id>` shepherd via `goal_upsert` (`owner="pm:new"` or
    attach to `[active-pm-tasks]` via `add_origins`); always pass
    `origin_message_id` for typed `derived_from` provenance. Keep acceptance
    criteria `<= 4` observable bullets; non-trivial slices declare `3–5`
    must-handle edge cases (+ exact oracle) and non-goals, running in isolated
    workspaces. Single-concern means root-cause fix + dead-code deletion, never
    a LOC-gaming workaround. At UI intake/task-scoping, record the mandatory
    2-line **UI Generalization Check** (§1.3); split large migrations into a
    shared-primitive-first slice plus an immediately queued sibling-adoption
    slice.
2.  **Scannable Human Waits & Decision Packets**: Whenever waiting on a human or
    lead ruling, set `waiting:<target>` — never block silently or scatter
    duplicate wait fields. Keep every human-waiting message (`waiting_on`
    targeting a human) concise and single-screen (`<= 150` words target,
    `<= 1,500` chars cap, compact bullets over wide tables, never raw
    `<details>`/`<summary>` HTML, which `clients/web/components/markdown.ts` does not
    support):
    -   *Single decision*: `**Context:**` (1–2 lines), `**Options:**` (2–3
        one-line bullets with recommended default + trade-off), `**Ask:**` (1
        line).
    -   *Multiple situations*: `**Context:**` (1–2 lines), `**Situations:**` (1
        compact bullet per distinct case), `**Ask:**` (1 line); split into
        separate short asks if `> 1,500` chars.
    -   *Separate background*: Keep status updates, landed recaps, logs, and
        clarifying-question answers out of the waiting message — when needed,
        post them first in a separate non-waiting reply (omit `waiting_on` or
        pass `waiting_on=[]`, without double-pinging) or keep them in the
        internal task thread, and send the short `waiting_on` ask last.
    -   *Wait & Brief parity*: On any human question, confirmation, or go-ahead
        (including `"say the word"` prompts), pass `waiting_on=["human:<id>"]`
        on `store_reply` (or use `set_waiting_on` /
        `task_decide(action="open")`) — `packages/swarm` syncs the linked active
        goal/task and auto-clears with `wait.resolved` on that human's reply.
        Attach structured `decision` on `store_reply` with `<= 4` options of
        `<= 40` chars each for Brief inline 1-tap buttons, and set
        `recommendation` to the exact option label so Brief highlights the
        default (`packages/flywheel/src/`). Omit `waiting_on` (or pass
        `waiting_on=[]` for non-blocking notes) on routine milestone/completion
        updates.
3.  **Plan, Bitter-Lesson Hygiene & Proportional Tests**: On non-trivial slices,
    post a `<= 3`-bullet plan citing `>= 1` principle from
    [`skills/references/principles/`](../../../../skills/references/principles/)
    and naming the single owning plugin for any shared node/edge/event/config
    seam (skip plan posts on trivial single-package UI tweaks). Every worker UI
    plan-first contract (or receipt if skipped) MUST record the 2-line **UI
    Generalization Check** before editing: (1) *Sibling scan* — grep all
    `packages/*/ui/` for views sharing the pattern; (2) *Abstraction call* —
    reuse/extend the `specs/visual-style.md` §7 owner, extract into
    `clients/web/components/` or `clients/web/core/` on the rule of two (`>= 2` views; never
    speculative 1-caller wrappers or `packages/<a>/ui` -> `packages/<b>/ui`
    imports), or stay local with a 1-line domain-unique rationale. Reuse
    workspace/dependency helpers; delete superseded code/tests in the same
    change.
    Keep deferred tools KV-prefix-stable via `tool_search` + `tool_execute`
    (`BTreeMap` order, zero mid-turn `tools[]` mutation) and ablate prompt/skill
    edits via `eval compare`. Add a failing-first behavioral regression test for
    backend and stateful UI fixes; skip ceremonial new tests on pure visual/copy
    tweaks and skip multi-theme/multi-viewport CDP matrices.
4.  **Deploy-`dev`-First, Upload & Test in Parallel** (details:
    [`references/operations.md`](references/operations.md) §4): Never advance on
    `exit != 0` (up to 5 retries) or re-run green suites on unchanged bytes.
    -   *Small pure-UI `[ui-fast]` (flywheel-scoped only;
        `[flywheel.promotion].ui_fast_lane`)*: Skip plan posts, Rust builds, and
        shared `dev` `stage.lock` / `dev_stage_lease.json` waits. Reuse the
        assigned pre-warmed `@HEAD` `workspace_path` when set, run
        `imp flywheel ui-fast --json` (or configured `ui_fast_cmd` /
        `imp flywheel ui-lane --mode express|optimistic`) once on the final
        edit, upload `pending_change`, post the compact receipt + exit code, and
        set `status:in_review` (add `no-ui-fast` if Rust/non-UI is needed).
        Option A (`express`) submits on isolated Lane 3; Option B (`optimistic`)
        hot-swaps verified pure `.css`/`.ts` (`<= 80` source lines) via
        `UiOverlayStack`, auto-reconciles on `@HEAD`, and reverts only the
        failing patch on review/upload/submit failure (conflicts fall back to
        Option A).
    -   *Frontend-only (`TS/CSS/HTML/SVG`)*: `./clients/web/scripts/build_frontend.sh`,
        stage lease-guarded `dev` (`--bind 127.0.0.1 --port 0` on exit `75`;
        released via `[swarm.task_dispatch].stage_cleanup_cmd`), then in
        parallel upload draft, capture `dev` route/viewport PNGs (video only for
        animation/transition/gesture/streaming), and run affected fast
        `*.test.ts` (plus targeted regression test for stateful/logic UI) +
        `clients/web/tests/invariants.test.ts` +
        `tools/verify/doctor.sh --ui-only --skip-build-fe --strict` +
        path-triggered `clients/web/tests/invariants_cdp.test.ts` +
        `./tools/verify/pre_push_audit.sh --changed-only`.
    -   *Shared UI, Rust, build/config, or cross-crate*: Use pooled
        `CARGO_TARGET_DIR` + `sccache` (`tools/verify/_cargo_env.sh`; not
        `/tmp`),
        stage `dev` on `/readyz` when runtime/UI changed, upload early draft,
        and run `./tools/verify/test.sh --fast`,
        `./tools/verify/compile.sh --changed-only`,
        `./tools/verify/doctor.sh --changed-only`, and
        `./tools/verify/pre_push_audit.sh --changed-only` (`--full` in CI).
    -   *30s Self-Diff Audit*: Check every hunk against acceptance criteria,
        edge cases, §§2–3 boundaries, and enabled + disabled plugin paths; post
        verbatim commands and exit codes before `status:in_review`.
5.  **Risk-Tiered `1/1` Review & `2x` Shift-Left**: Opt-in
    `[swarm.review_fast_track]` (`packages/swarm/src/fast_track.rs`) verifies a
    pre-committed receipt for eligible trivial leaf UI/copy/doc diffs (never
    `dist/`, Rust/build/config/scripts/protected roots, or write-protected
    `clients/web/tests/invariants*.test.ts`, which require
    `IMPROMPTU_UI_INVARIANT_CHANGE=1` and `IMPROMPTU_UI_INVARIANT_REASON`). All
    other slices use single-pass `1/1` review (`2/2` only for high-risk
    ABI/infra): audit diff, stage captures, and receipts without duplicate
    passing runs; reject (`changes`) only on `P0`/`P1`
    ([`skills/review/SKILL.md`](../../../../skills/review/SKILL.md));
    approve over `P2`/`P3` with fold notes. Shift any defect class caught `2x`
    left into deterministic checks (`tools/verify/doctor.sh`, `ContractGraph`,
    `store.commit.before`, or `clients/web/tests/invariants.test.ts`); graduate any
    `2x`-repeated UI feedback into a shared primitive + verifier check.
6.  **`MergeTrain`, `PromoteTrain`, `LandingGate` & Self-Cleanup**
    ([`references/operations.md`](references/operations.md) §1–§2): On
    `status:approved`, `packages/flywheel` (`MergeTrain` + `PromoteTrain`)
    exclusively owns submission, verified revision check, digest-matched
    `dev -> main` promotion (zero rebuild and zero re-test when unchanged, with
    `.prev` rollback and `/readyz` probe), and `status:done` closure;
    `packages/flywheel` is sole source-gated intake owner (triage, sources,
    autofix, health; Pipeline: `/?view=tasks&tab=pipeline`). `LandingGate`
    enforces `status:done` readiness in `O(1)` from in-Store fields/snapshots;
    multi-round tasks trigger `eval_extract_cmd`; `Cleanup` / `flywheel_cleanup`
    reaps finished scoped workers, verified-clean workspaces (never dirty), and
    expired scratch dirs.

## 2. Five Swarm Coordination Axioms & Typed Graph Checklist

Apply before coding and during R1 review whenever touching coordination across
`store`, `tasks`, `swarm`, `flywheel`, `feedback`, `services`,
`agent/profiles/*/AGENT.md`, or skills (enforced statically by
`tools/verify/doctor.sh`
+
`imp inspect arch --check` and out-of-band by bounded
`builtin:coordination_axioms` health sweeps and periodic `arch-semantic`
sweeps):

1.  **Axiom 1 — One Fact, One Owner, Typed Nodes & Edges**: Every coordination
    fact has one canonical representation and one owning plugin (`packages/tasks`
    is sole owner of the task lifecycle, `task_*` tools, and `depends_on` DAG).
    Every `Node` and `Edge` registers in `GraphSchemaRegistry` with a non-empty
    `NodeKind` / `EdgeKind` (`replies_to`, `about`, `depends_on`, `subtask_of`,
    `assigned_to`, `review_by`, `working_on`, `claims`, `approves`,
    `requests_changes`, `derived_from` — never untyped `""` or retired
    `reply_to`). Task-to-task prerequisites are always typed `depends_on` edges
    (never prose-only `task-*` in `parked_reason`/`blocked_reason`, reserved for
    human/external waits). `node.owner` is immutable creator; `assigned_to` is
    sole current assignee; `status:<s>` is sole lifecycle state; a goal is a
    parent task with `subtask_of` children.
2.  **Axiom 2 — Pure `O(1)` Commit Gates, Out-of-Band Side Effects**:
    `store.commit.before` runs only fast, deterministic, in-Store safety and
    state-machine checks (`<= 4` gates: `ProtectedWrites`+`Rbac`, `TaskDag`,
    `ReviewGate`, `LandingGate`) — zero subprocesses, zero filesystem/VCS or
    network I/O, zero domain flavor. External checks (`diff-stat`, build, test,
    stage, canary, submit, promote) run out-of-band and commit
    `ProtectedWrites`-guarded receipts verified in `O(1)`.
3.  **Axiom 3 — One Lease Pool, One Wake Bus, One Landing Owner**: Execute on
    one `[deploy.<role>]` lease runtime (`standing` or `scoped` over Store-free
    `Spawn` with symmetric lifecycle events) and wake via one cursor-tracked
    `WakeRouter` (`MentionsOnly` default: explicit `to`/`@mention` + typed
    lifecycle events; zero English keyword scanning, zero shadow watchers).
    `packages/flywheel` (`MergeTrain` + `PromoteTrain`) solely owns submit,
    stage, canary, promote, and source-gated intake.
4.  **Axiom 4 — One Human-Interrupt Primitive & One Access Model**: All design
    questions, prompts, waits, and time-boxed permission requests write one
    structured `Decision` contract backed by `waiting:<target>` +
    `wait.opened`/`wait.resolved`. Capability enforcement is uniform across
    Store writes (`Rbac`), tools (`DoorClass` + time-boxed AoD grant), and peer
    events (`allowed_peers` on `agent_send`).
5.  **Axiom 5 — Structure Enforces Invariants; Config Picks Policy; Prompts
    Carry Only Judgment**: State/trust invariants live in Rust gates and types;
    thresholds/caps/modes live in one canonical TOML table (never duplicated
    across `[plugins.x]` and `[x]`); role intent lives in versioned
    `agent/profiles/<role>/AGENT.md` (`<= 60` lines / `<= 800` tokens each, zero
    dead
    mode branches, zero tool-schema repetition), with detailed procedures loaded
    progressively from `SKILL.md` (`<= 300` lines each).

## 3. Kernel, Architecture & Containment Invariants

-   **Primitives & Protected Roots**: `core/` (`impromptu_core`, `<= 16,000`
    LOC, 0 workspace deps) provides six non-LLM primitives: `Context`, `Event`,
    `Func`, `Source`, `emit`, and `Plugin`. `state/store/` (`impromptu_store`,
    zero-SQLite leaf `default = []`) provides `Node`, `Edge`, and `StoreEvent`.
    `imp/` only wires CLI/config over `core/` + `packages/*` (zero baked-in
    models, policies, supervisor, `nix`, or direct `rusqlite`). Never edit
    protected roots `core/` or `imp/` without explicit owner approval
    (`IMPROMPTU_OWNER_APPROVED_CORE=1`). If a feature strains these primitives,
    stop and raise options instead of bending boundaries.
-   **Naming, Capability != Policy & Containment**: Bare domain nouns for every
    `impl core::Plugin` (zero `*Plugin`, `*Tools`, `NativePlugin`, or
    `Guard`/`Trigger`/`Rule`/`RulePack`; rules are `Func`s with `on` +
    `Option<StateFn>`). Keep capabilities independent of policies so disabling
    any policy leaves tools/transports functional; only trusted human/operator
    principals may weaken policies. Enforce persistence-indifferent containment
    structurally (`ToolPolicy`, `SafeFs`/`SafeShell`/`SafeNet`,
    `ProtectedWrites`, `<knowledge-base-data>` fencing) — never by prompt prose.
-   **DAG, Anti-Coupling & OSS Purity**: Maintain a 0-cycle crate DAG
    (`packages/turn/` depends only on `impromptu_core`), complete `plugin.toml`
    `[[groups]]` contracts (zero `emit_allow = ["*"]`, zero
    `include_state = true` on per-step/chunk hooks, zero sibling
    config/`body`/`StateFn`/SQLite peeking;
    [`references/kernel.md`](references/kernel.md) §6), `ConfigWatch<T>`
    reloads, zero `Mock*`/`todo!()`, zero `#[allow(dead_code|clippy::...)]`,
    zero silent config `.unwrap_or_default()`, zero argv secrets, and 100% OSS
    purity across OSS trees (adapters isolated downstream via `[[stack]]`).
-   **Path-Encoded Hot & Sync-Render Zones**
    ([`references/ui-architecture.md`](references/ui-architecture.md) §3):
    Latency-critical Rust handlers/projections use `*_hot.rs` (zero subprocess,
    blocking I/O/`sleep`, `load_config_json`, or unbounded/seq-0 Store scans)
    and sync TS DOM modules use `*_render.ts` (zero network/storage I/O,
    `innerHTML` wipes, timers, or sync layout reads), enforced by `doctor.sh`.
-   **Instant (`0 ms`) UI & Interaction Completeness**
    ([`interactions-and-motion.md`](../../../../clients/web/skills/design-ui/references/interactions-and-motion.md)
    §2/§3,
    [`specs/visual-style.md`](../../../../specs/visual-style.md) §5.5,
    [`references/ui.md`](references/ui.md) §1): Apply `two-way` edits at `0 ms`
    via non-destructive, generation-fenced overlays (no pre-`200` version bump,
    dedup, focus handoff) + one morphing `<imp-toast>` (`Undo`, `(queued)`, or
    `409`/error rollback; clear on `401`/scope switch/unmount); gate `one-way`
    via `<imp-confirm-gate>` (fail closed offline; never fake server-computed
    results). Cover all expected user paths: (a) symmetric open/close (2nd tap
    on trigger/inner icon closes, 3rd reopens; sibling 1-tap switch, or 1st-tap
    dismiss + 2nd-tap open on click-swallowing `<imp-menu>`; outside/`Escape`/
    `×`/Cancel/swipe/Back/`Tab`/item-select; `aria-expanded`, focus restore, `0`
    stuck `inert`/scroll-lock); (b) mouse, coarse touch (`375x812`/`443x862`,
    `>= 44px`), keyboard + IME/modifier, drag+keyboard parity; (c) row/count
    update, draft safety, SSE `preserveDom`, 5 states, delete cleanup; (d) URL
    reload/Back, `Escape` unwind, RTL, themes, density
    (`clients/web/tests/interaction_roundtrip.ts`).

## 4. Progressive-Disclosure Reference Router

-   Kernel, `Func`/`StateFn`, `imp`, anti-coupling (§6):
    [`kernel.md`](references/kernel.md)
-   `Store` graph, CAS, hooks, `ProtectedWrites`, auth:
    [`store.md`](references/store.md)
-   `Spawn`, Actors, coordination, `pm`, `Workspace`, `Lightbulb`:
    [`swarm.md`](references/swarm.md)
-   UI server, `plugin_graph`, `@imp/*`, feature map, CDP:
    [`ui.md`](references/ui.md) ·
    [`ui-architecture.md`](references/ui-architecture.md) ·
    [`ui-feature-map.md`](references/ui-feature-map.md)
-   Landing/cleanup/promotion, primitive & coupling matrices:
    [`operations.md`](references/operations.md)
-   Style, trust rings, inspection & verification:
    [`code-style`](../../../../specs/code-style.md) ·
    [`visual-style`](../../../../specs/visual-style.md) ·
    [`trust-rings`](../../../../specs/concentric-trust-rings.md) ·
    [`hacking-impromptu`](../../../../skills/hacking-impromptu/SKILL.md) ·
    [`verify`](../../../../skills/verify/SKILL.md)
