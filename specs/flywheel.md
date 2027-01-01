---
title: Flywheel Control Plane & Maintenance Loop
status: active
summary: Action-first desktop/mobile Flywheel UX, KPIs, controls, and audits.
updated: 2026-12-30
---

# Flywheel Control Plane & Maintenance Loop (`packages/flywheel`)

> **Architecture note (2026-12-30):** Following the Option B cutover
> ([`service-topology.md`](service-topology.md)), `clients/web/src/` is now a stateless
> static PWA host (`clients/web/src/static_host.rs`, `ui_plugin_dep_count = 0`) and
> Store HTTP/SSE lives in `state/http/src/` (wired by
> `imp/src/store_server.rs`); all LOC caps/ratchets (including
> `ui_domain_api_loc`) are removed. Citations below to
> `clients/web/src/{server,sse,api*,mvp_*,*_rpc}.rs` reflect the pre-cutover snapshot.

Design specification for Impromptu's action-first **Flywheel** control plane on
desktop and mobile (`/?view=flywheel`, `flywheel.dashboard`, `/api/flywheel/*`)
and the landed continuous self-maintenance audit protocol that feeds it.

Status: **Active** — Approved living specification for the `M1`–`M3` rollout
(all decisions `OD-1`–`OD-8` in §5.3 approved by the project owner on 2026-12-23
with default option `(a)`). Sections 1–5 specify the approved action-first
Desktop and Mobile redesign, canonical metric and severity contracts,
capability-gated inline control surface (`0 LOC` in `core/` or `imp/`), and
phased `M1`–`M3` implementation slices; no runtime code ships with this
specification revision. Sections 6–7 retain the **landed** operational protocol
(self-hosting tier guardrails, isolated demo lifecycle Pillars 1–5, portable
triage sinks, `[audit-key:...]` fingerprinting, `>= 2`-clean-run hysteresis, and
Trust Ring placement).

Conventions: `MUST`, `MUST NOT`, `SHOULD`, and `MAY` follow RFC 2119. Pair with
[`blocks.md`](blocks.md), [`tasks.md`](tasks.md),
[`workbench.md`](workbench.md), [`visual-style.md`](visual-style.md),
[`code-style.md`](code-style.md), [`mobile-native.md`](mobile-native.md),
[`offline.md`](offline.md), [`tool-access.md`](tool-access.md),
[`concentric-trust-rings.md`](concentric-trust-rings.md),
[`self-hosting-tiers.md`](self-hosting-tiers.md),
[`reliability.md`](reliability.md),
[`flywheel-publish.md`](flywheel-publish.md),
[`flywheel-media.md`](flywheel-media.md), and
`packages/flywheel/skills/flywheel/SKILL.md`.

--------------------------------------------------------------------------------

## 1. Thesis, Three-Question Audit & Scope Boundaries

### 1.1 The Three-Question Product Bar

An operator opening `/?view=flywheel` — at a `1440x900` desktop monitor or on a
`390x844` phone between meetings — asks three questions in order:

1.  **Q1 — What do I need to know right now?** Is the autonomous loop blocked,
    waiting on a human decision, actively shipping on its own, or idle? Which
    numbers reflect right now versus a rolling window, and are they trustworthy?
2.  **Q2 — What do I do about it?** For every surfaced alert, parked item,
    queued bottleneck, or health finding: does it require **my** intervention
    (and what is the one-sentence ask), is the **swarm already fixing it** (on
    which task or change), or is it **background debt / healthy flow** I can
    safely ignore?
3.  **Q3 — Where and how do I take action?** If an item needs me, can I unpark,
    retry, accept into a fix task, snooze, dismiss, re-run, pause, resume, kick,
    or inspect its dependency graph directly on that row — reversibly, with
    explicit `DoorClass` safety — without switching to a terminal or hunting
    across views?

**The 3-second close-the-tab test:** When nothing requires human intervention,
`/?view=flywheel` MUST state `Healthy · nothing needs you` at the top with calm
live throughput and promotion proof, clear the bottom-navigation attention
badge, and contain **zero** red or amber alarm banners. When `K >= 1` items
require human action, those `K` items MUST render at the top of the first
viewport with plain-English asks, blast radius, and inline action buttons on
both desktop and mobile.

### 1.2 Baseline Audit Against the Three-Question Test

At repository `HEAD`, `packages/flywheel/ui/` totals ~8.2k lines across
`index.ts`, `flywheel_render.ts`, `flywheel_health_render.ts`, and
`flywheel.css`, backed by `clients/web/src/api_flywheel_hot.rs`,
`clients/web/src/api_flywheel_health_hot.rs`, `clients/web/src/flywheel_rpc.rs`,
`clients/web/src/flywheel_index.rs`, `clients/web/src/flywheel_snapshot.rs`, and
`packages/flywheel/src/` (`lib.rs`, `pipeline.rs`, `health.rs`, `triage.rs`,
`triage_hot.rs`, `merge_train.rs`, `promote_train.rs`, `coordination_health.rs`,
`efficiency/mod.rs`). Despite rich instrumentation, the page exposes **only one
mutation** (`POST /api/flywheel/health/run`), declares `writes = []` and
`offline = "online_only"` in `packages/flywheel/plugin.toml`, and expands
non-blocking health cards into a ~2,200 px desktop (~4,500 px mobile) vertical
wall whenever any suite reports a finding or goal-proximity warning.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Baseline Surface (`HEAD`) | Q1 Failure (What to Know) | Q2 Failure (What to Do) | Q3 Failure (Where / How to Act) |
|---|---|---|---|
| **1. Bottom-nav `flywheel` badge** (`computeFlywheelBadgeIndicator`, `flywheel_render.ts`) | Displays `summary.active_wip` (e.g. `31` while operating normally), conflating healthy autonomy with urgent alerts. | Always non-zero whenever agents work, training the operator to ignore the badge. | Opens a telemetry wall with no focused action queue. |
| **2. Five-tile stage strip** (`Queued`, `In Flight`, `Approved`, `Promoting`, `Landed`; `flywheel_render.ts`, `api_flywheel_hot.rs`) | `Landed` shows `landed_in_window` with no `(24h)` label, omits all-time landed and non-code closures (`already_shipped`, `duplicate`, `superseded`, `no_code` mapped to `Cancelled` in `flywheel_index.rs`), anchors `today` to UTC midnight (`div_euclid(86_400_000)`), and displays 3-bucket `rolling_changes_per_hr` instead of window mean `changes_per_hr`. `Promoting` displays raw candidate `change_ref` (and confusing `first..last4` ranges) without labeling it against `last_promoted_rev` (hidden in hover `title` only). `In Flight` uses cryptic `w`/`r`. `Approved > 0` and any `blocked_count > 0` paint amber even during normal merge-train drain or healthy DAG sequencing. Sub-lines truncate on desktop and hide at `<= 900 px`. | Cannot tell whether `Queued` items are runnable, cleanly sequenced behind active `depends_on` parents, waiting on the operator, or zombie-parked after retries. | Tiles only filter the buried `Queue Items` table four screens below; no inline breakdown popover or action. |
| **3. Bottleneck & lane pulse bar** (`Bottleneck`, `Submit`, `Promote`, `Breaker`, `Train`; `flywheel_render.ts`, `flywheel_index.rs`) | `bottleneck_score` flags `Queued` as a permanent amber bottleneck whenever long-lived DAG tasks wait. `Promote` hides `last_promoted_rev` while `promoting > 0`, making the candidate ref look contradictory to `Live promoted rev` below. `Breaker: partial (N parked)` hides which tasks are parked and disagrees with both `summary.blocked_count` and item `blocker.category` counts. `Train` shows unwindowed cumulative event counts (`sub`, `prom`, `peeled`), mixing batch counts with per-task conflict-peel counts where `prom` can exceed `sub`, and latches non-idle forever once `peeled_conflicts > 0`. | Operator cannot tell if the breaker requires manual unpark, if `MergeTrain` is auto-recovering, or if peels are historical noise from an earlier incident already resolved. | Every lane chip is an inert `<span>`. Zero `Pause`, `Resume`, `Kick`, `Reset Breaker`, or `Unpark & Retry` controls. Worse, clicking `Retry` in `Tasks` (`PATCH /api/tasks/{id}`) flips status to `todo` and strips `parked`/`circuit-open` tags without clearing `swarm.task_dispatch.state` (`tasks[id].parked`, `consecutive_failures`) or `body.{circuit_open,parked_stage}`, leaving tasks silently zombie-parked in `todo` (`packages/swarm/src/task_dispatch.rs` `task_is_parked`). |
| **4. Window & filter toolbar** (`6h \| 24h \| 4d \| 7d`, `Filters`, `Refresh`; `flywheel_render.ts`) | Placed *below* the stage strip and pulse bar; unclear that `window` scopes `Landed`, `Cycle`, charts, and dwell, but *not* `Train` or `Project Health`. | No indication of snapshot staleness or connection state unless a fetch errors. | Filter clear hides on mobile (`<= 767 px`); no fleet-control menu. |
| **5. Project Health header & legend** (`flywheel_health_render.ts`, `health.rs`, `flywheel_index.rs`) | `open_triage_count` can disagree with `summary.pending_triage_count` and `GET /api/flywheel/triage?status=pending` (includes `Deferred` bindings in `health.rs`, omits non-health bindings, is clamped on cold reads, and retains untriaged `Pending` bindings even after a suite later passes cleanly). Requires a 3-line *"How to read"* paragraph to explain `Fail` vs `Warn` vs `Limit` vs `Goal`. | Saying *"2 of 5 active suites failed — none block landing"* pairs a red failure headline with a prose disclaimer, forcing the reader to reconcile conflicting signals. | `N open triage` is an inert badge. `/?view=flywheel` never calls `/api/flywheel/triage`, leaving zero way to view or act on triage proposals on the page (and zero triage UI anywhere when `packages/tasks` is not loaded). Only `Run All` is clickable. |
| **6. Project Health suite cards** (`order: 4` when `hasIssue`; `flywheel_health_render.ts`, `health.rs`, `coordination_health.rs`, `efficiency/mod.rs`) | Paints non-blocking `gate = "triage"` suites crimson `Failed` with `ratchet_ok = false` and solid-red 11-cell history strips even when zero hard ratchet limit is set or breached. Upgrades `Pass -> Warn` (`evaluate_ratchet_with_warn`, `ratchet_warn_pct = 80`) whenever `(value - goal) / (limit - goal) >= 80%` or `value == limit` — penalizing freshly tightened monotonic ratchets with permanent amber warnings despite zero regressions, and mixing baselined debt with new findings. `evaluateHealthFreshness` marks any suite with `last_promoted_rev < current_promoted_rev` as amber `Stale`, making cron-only runtime suites (`trigger_paths = []`) and path-filtered suites (whose `trigger_paths` were untouched by recent commits) falsely `Stale` most of the day. Rolling 24h runtime findings persist hours after a fix lands with no post-recovery slice or auto-recheck. | Raw key-value finding dumps (`stage=promote N=86 p50=...`, unlinked `task-<N>` prose) do not show whether a finding is awaiting triage, already accepted and being fixed on an active task, snoozed, or dismissed. | Two-column ~900 px expanded cards push the rest of the page off screen, yet have zero per-finding actions (`Create Task`, `Snooze`, `Dismiss`, `View Task`, `Sync DAG Edges`) — only a small footer `Run` button. |
| **7. Charts, dwell & executor tables** (`order: 5` and `order: 6`; `flywheel_render.ts`) | Always open and rendered at full height, duplicating stage summary numbers without surfacing anomalies or decision thresholds. | Purely diagnostic history presented with equal visual weight to live operational state. | Buried 3–4 screens down; not linked from cycle-time or stage anomalies. |
| **8. Queue items list** (`order: 7`, `Active \| Blocked \| Landed \| All`; `flywheel_render.ts`) | `Blocked` combines healthy typed `depends_on` waits, operator-stopped tasks, legacy prose-blocked stranded tasks (whose prerequisites already finished without typed edges), human waits, and failure-parked tasks. | Operator cannot separate *"stranded — needs me"* from *"queued behind active parent — leave alone"*. | Buried at bottom of page; clicking navigates away instead of opening an in-context drawer/sheet with inline `Unpark & Retry`, `Decide`, or `Inspect DAG`. |
| **9. Mobile web, PWA & native companion** (`flywheel.css`, `plugin.toml`, `clients/mobile/`) | Horizontal-scroll 5-chip strip hides sub-lines; hover-only tooltips (such as `last_promoted_rev` and compute metadata) are unreachable on touch; `offline = "online_only"` provides no read-through snapshot on flaky mobile networks. | Single-column expanded health suites create a ~4,500 px scroll before reaching queue items; primary status and actions are buried below multi-paragraph suite metadata. | No thumb-zone action cards, no `<imp-sheet>` bottom-sheet detail or lane controls, no offline triage queueing, and no compact `imp.view@1` glanceable block for mobile widget decks ([`blocks.md`](blocks.md) §6.3, [`mobile-native.md`](mobile-native.md) §2.3). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 1.3 Design Space & Chosen Architecture

Three structural approaches were evaluated:

-   **Option A — Incremental badge/tooltip polish on the existing layout**
    *(rejected)*: Clarifying labels alone leaves the 4-screen expanded health
    wall, inert lane chips, missing triage/unpark/train actions, and mobile
    scroll fatigue intact (fails Q2 and Q3).
-   **Option B — Collapse Flywheel into a third tab inside `Tasks`**
    *(rejected)*: Violates [`tasks.md`](tasks.md) §7.3 and couples general
    outcome management to self-hosting pipeline/ratchet operations; `Tasks` and
    `Flywheel` must each work standalone when the other plugin is absent.
-   **Option C — Action-First Control Plane with Unified Detail Drawer / Bottom
    Sheet & Collapsed Diagnostics** *(chosen)*: Restructure `/?view=flywheel`
    into four compact, priority-ordered bands (Verdict & Controls -> `Needs You`
    Action Queue -> Live Pipeline & Interactive Lanes -> Compact `Swarm Fixing`
    +   1-Row-per-Suite `Project Health`, with `Pipeline Items` and
        `Trends & Dwell` behind progressive disclosure) paired with a docked
        right detail drawer on desktop and `<imp-sheet>` bottom sheet on mobile.
        This answers Q1–Q3 inside a single desktop viewport and a single mobile
        thumb screen while *subtracting* thousands of lines of bespoke
        inline-card DOM/CSS in favor of existing `@imp/components/*` primitives.

### 1.4 Page Boundary, Kernel Isolation & Non-Goals

-   **`Flywheel` vs. `Tasks` ([`tasks.md`](tasks.md) §7.3, §9.2):** `Tasks`
    (`/?view=tasks`, `packages/tasks`) owns task outcomes, workstream DAGs, and
    the **Pipeline** tab (`/?view=tasks&tab=pipeline`: 5-stage pipeline, 1:1
    lanes & engine controls, lane/batch/override drawers, Pipeline Items, and
    Trends & Dwell via `/api/tasks/pipeline`). `Flywheel` (`/?view=flywheel`,
    `packages/flywheel`) stays focused strictly on managing Impromptu: calm
    verdict + **Needs You**, stack-layered **Sources & Executors**,
    **Auto-Fixing**, and **Project Health** (suites, ratchets, findings, and
    manual re-runs). Neither plugin imports the other's Rust crate or TypeScript
    bundle. Both share one canonical `Store` triage contract
    (`POST /api/flywheel/triage/{binding_id}`) and cross-link via plain URLs
    (`/?view=tasks&task=<id>`, `/?view=tasks&tab=pipeline`,
    `/?view=diff&change=<ref>`) when both are loaded; legacy pipeline-only deep
    links on `/?view=flywheel` forward to `/?view=tasks&tab=pipeline` (falling
    back with a dismissible notice when `tasks` is unregistered). Each remains
    100% self-contained when the other is omitted or disabled. When
    `packages/flywheel` is absent or disabled, `/?view=flywheel`, its nav slot,
    and `/flywheel` omit cleanly with zero stubs ([`workbench.md`](workbench.md)
    §7.3).
-   **Zero `core/` or `imp/` edits:** All proposed backend and UI work lives in
    `packages/flywheel/`, `packages/swarm/` (dispatch ledger unpark handshake),
    `packages/tasks/` (shared unpark payload on task retry), and thin `clients/web/src/`
    HTTP/index adapters, composing existing `clients/web/core/*` and `clients/web/components/*`
    primitives with **`0 LOC` in `core/` or `imp/`** and strictly preserving
    `@imp/core` and `state.js` bundle caps ([`blocks.md`](blocks.md) §2.4,
    §2.6).
-   **Mobile companion boundary (`clients/mobile/`,
    [`mobile-native.md`](mobile-native.md) §2.3):** The bundled Zone A shell
    (`clients/mobile/src/`, `clients/mobile/ios/`) remains strictly domain-free (discovery,
    pairing, multi-instance switching, offline fallback). Flywheel renders in
    Zone B from the same responsive `packages/flywheel/ui/` bundle served by the
    paired instance (and staged alongside built-in plugin `dist/` bundles by
    `clients/mobile/scripts/sync_web.sh` for offline shell caching, plus an optional
    declarative `imp.view@1` summary representation for widget decks in `M3.3`),
    with zero Flywheel-specific native Swift/Kotlin views.
-   **Non-Goals:** Replacing `Tasks` for general task authoring or workstream
    planning; embedding a full multi-file diff editor inside Flywheel (link to
    Diff Mode, [`diff-mode.md`](diff-mode.md)); introducing custom rule/trigger
    engines in `core/` or `state/store/`; bypassing `ReviewGate`,
    `LandingGate`, or `DoorClass::OneWay` confirmation; or auto-granting agent
    principals authority over human triage or fleet circuit-breaker resets.

--------------------------------------------------------------------------------

## 2. Three-Question Architecture: Verdict, KPIs, Severity & Ownership

### 2.1 Q1 — Three-State System Verdict & Navigation Badge

Both the top header of `/?view=flywheel` and the bottom-navigation `flywheel`
icon derive from one deterministic `FlywheelVerdict` computed over live state:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Verdict State | Entry Predicate | Top Verdict Copy (Plain English) | Visual Tone & Icon | Bottom-Nav Badge |
|---|---|---|---|---|
| **`needs_you` (blocking)** | `blocking_count > 0` (global circuit breaker open, promote lane halted on canary/culprit failure, `gate = "blocking"` health suite failed/errored/timed out, or merge train halted past auto-recovery) | `Blocked · {blocking_count} blocking` (+ `· {action_count} to review` if `> 0`) — names primary blocker | `--imp-danger` + `shield-alert` | `{ tone: "danger", count: needs_you_count, cap: 99 }` |
| **`needs_you` (action)** | `blocking_count == 0` and `action_needed_count > 0` (operator pause active, failure-parked tasks, pending human triage items, human-waiting/stranded flywheel tasks, or non-blocking `gate = "triage"` / `"advisory"` suite execution error) | `{action_needed_count} need you · Pipeline shipping ({landed_rate}/hr)` | `--imp-warn` + `alert-triangle` | `{ tone: "warn", count: needs_you_count, cap: 99 }` |
| **`swarm_working`** | `needs_you_count == 0` and `active_wip > 0` | `Healthy · nothing needs you · {in_flight} in flight, {landing} landing` | `--imp-ok` dot on quiet neutral surface + `check-circle` | **`null`** *(no badge — zero noise)* |
| **`healthy_idle`** | `needs_you_count == 0` and `active_wip == 0` | `Healthy · idle · Live @{live_rev} · {suites_clean}/{suites_active} suites clean` | `--imp-ok` dot on quiet neutral surface + `check-circle` | **`null`** *(no badge)* |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

`needs_you_count = blocking_count + action_needed_count` MUST equal the exact
number of items in the `Needs You` queue (§2.4; `attention_items_total`).
Autonomous handoffs (normal worker turns, active reviews within SLA, queued
merge-train batches, healthy `depends_on` waits, dependency-blocked parents with
live active `subtask_of`/`child_of` children, `TAG_SUPERSEDED` (`superseded`)
tasks, snoozed tasks with `deferred_until_ms > now_ms`, snoozed triage with
`until_ms > now_ms`, accepted non-terminal triage bindings — including `Queued`
bindings awaiting a dispatch slot — and advisory goal gaps) MUST NEVER increment
`needs_you_count`.

### 2.2 Q1 — Single-Source-of-Truth KPI Dictionary

Every headline number MUST declare an explicit scope (`Now` vs selected
`<window>` in `6h | 24h | 4d | 7d`), an exact numerator/denominator, a single
clock anchor, and a tap/click **Explain** breakdown (`clients/web/components/popover.ts`
on desktop, `clients/web/components/sheet.ts` on mobile — never hover-only `title` text)
showing sample count `N`, exclusions, and reconciled totals. Status summaries,
CLI `flywheel_health_status`, and `GET /api/flywheel/dashboard` MUST share the
same projection formulas so external digests never contradict `/?view=flywheel`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| KPI | Scope | Canonical Label & Primary Value | Exact Formula & Algebraic Invariant | Sub-line & Tap-to-Explain Reconciliation |
|---|---|---|---|---|
| **Needs You** | `Now` | `Needs You: K` (hidden / `0` when clear) | `K = blocking_count + action_needed_count`, deduplicated by canonical subject (`lane`, `task_id`, `binding_id`, `suite_id`); excludes `TAG_SUPERSEDED` and snoozed (`deferred_until_ms > now_ms`) tasks. | Breakdown by kind (`breaker`, `train`, `parked`, `triage`, `stranded`, `gate`) + oldest waiting age. |
| **Queued** | `Now` | `Queued: Q` | Active items in `PipelineStage::Queued`, partitioned disjointly into `ready_count` (runnable unparked `todo` with all typed `depends_on` satisfied) + `dag_waiting_count` (`QueuedBucket::DagWaiting`: waiting on active typed `depends_on` tasks, or `BlockerCategory::Dependency` parents with `>= 1` live non-terminal, non-superseded `subtask_of`/`child_of` child) + `attention_blocked_count` (failure-parked, `needs_decision`, `waiting_on` human / `awaiting_trust`, or stranded without an active typed `depends_on` edge or live active child) + `stopped_count` (operator-stopped). **Invariant:** `Q == ready + dag_waiting + attention_blocked + stopped`. | Sub-line: `{ready} ready · {dag_waiting} on deps` (+ `· {attention_blocked} parked/blocked` in `--imp-warn` only when `> 0`). Bottleneck tone fires **only** when `attention_blocked > 0` or `ready > 0` with oldest ready wait exceeding queue SLA (default `45m`) — never for healthy `dag_waiting` tasks. |
| **In Flight** | `Now` | `In Flight: F` | `F = working_count + in_review_count`. Worker utilization: `workers_active / workers_max` (or `working_count` when pool cap is unconfigured). | Sub-line: `{workers_active}/{workers_max} workers · {in_review} review` (no cryptic `w`/`r`). Explain popover shows reviewer pool utilization, median/p90 active turn age, and any stalled/orphan seats. |
| **Approved** *(Submit Lane)* | `Now` | `Approved: A` | Active items with verified review approval and no landed change yet, partitioned into `in_batch_count` (inside `active_prep.candidate_task_ids`) + `waiting_batch_count`. | Sub-line: `batch #{id} {phase}` when active, `clear` when `0`. Tone is calm `--imp-accent` while actively draining within SLA; `--imp-warn` only when submit lane is paused, backing off, or oldest approved wait exceeds submit SLA (`45m`). |
| **Promoting** *(Promote Lane)* | `Now` | `Promoting: P` | Active items with a landed change awaiting canary/live promotion (`PipelineStage::Submitted`). | Sub-line always labels revision role: `to @{target_tip}` (plus `+{k-1}` when multiple distinct changes are promoting — never reversed `first..last4` suffixes) and `live @{live_promoted_rev}` when idle. Header and Promote pill always show `live @{live_promoted_rev}` explicitly (`PromoteTrainState.last_promoted_rev`, plus `last_promoted_binary_rev` in drawer when docs/UI fast-path promoted ahead of binary). |
| **Landed (`<window>`)** | `<window>` | `Landed (24h): L` *(label updates with `6h \| 24h \| 4d \| 7d`)* | Count of items in `PipelineStage::Landed` (shipped a verified change/commit; excludes no-change resolutions) with `now_ms - window_ms <= landed_ms <= now_ms`, where `landed_ms` is the canonical promotion/landing timestamp. | Sub-line: `{landed_today_local} today · {window_rate}/hr` (`window_rate = L / window_hours`; `landed_today_local` computed against viewer-local midnight with UTC default in API; see `OD-4`). Explain popover displays exact reconciliation: `Landed ({window})`, `Last 1h (+{h1})`, `Recent pace ({rolling_3h}/hr)`, `Landed (all-time: {L_all})`, and `Closed without change ({nc_win} in {window} · {nc_all} all-time: already_shipped, duplicate, superseded, no_code)`, satisfying **`L_all + nc_all == total_done_items`**. |
| **Cycle Time (`<window>`)** | `<window>` | `Cycle (24h): p50 {d50} · p90 {d90}` | Percentiles of `(landed_ms - created_ms)` across the `N = L` items landed in `<window>` (renders "—" when `N == 0`). | Explain popover shows `N`, per-stage `p50`/`p90` (`queue`, `work`, `review`, `submit`, `promote`) computed from the **same** transition boundaries as `runtime-efficiency` (`EFF-LAND-01`), plus `Since last recovery ({post_p50} / {post_p90}, N={N_post})` when a breaker/train stall resolved inside `<window>` (`OD-4`). |
| **Breaker & Parked** | `Now` | `Breaker: Open \| Paused (breaker open) \| Paused \| {N} parked \| OK` | `Paused (breaker open)` iff `circuit_open && external_pause_active` (never masking an open breaker behind a pause); `Open` iff `circuit_open && !external_pause_active`; `Paused` iff `external_pause_active && !circuit_open`; `{N} parked` iff `N = failure_parked_items.len() > 0`; else `OK` (closed). Excludes terminal tasks and intentionally operator-stopped tasks (`stopped_count` reported separately). | Payload includes itemized `parked_items[]` (`task_id`, `title`, `priority`, `parked_stage`, `failure_count`, `max_failures`, `reason`, `parked_at_ms`, `blocks_count`) and shares one reconciled park predicate with `Queued` and `TaskDispatcher` (§3.3) — zero zombie-parked `todo` items and zero discrepant counts. |
| **Merge / Promote Train (`<window>`)** | `<window>` | `Train (24h): {B_prom} promoted · {pass_pct}% clean` (+ `· {peeled_tasks} peeled` if `> 0`) | Scoped strictly to `flywheel.batch.*` events with `ts_ms in [now_ms - window_ms, now_ms]` (replacing unwindowed cumulative totals). `B_sub` = batches submitted in window; `B_asm` = batches assembled; `B_prom` = promotion runs completed; `pass_pct = B_sub / B_asm` (omitted when `B_asm == 0`); `peeled_tasks` = candidate peel events in window, explicitly unit-labeled (`tasks peeled`, never mixed unlabeled with batch counts). Idle check gates on `peeled_tasks` in active window and current batch, never all-time peels. | Train drawer shows both windowed and recent-batch metrics (`last_batch_id`, `prep / verify / submit / promote / overlap` durations, `baseline_red` diagnostic, `backoff_until_ms`, `failed_revs`, and per-file conflict-peel hotspots). |
| **Triage Counts** | `Now` | `{T_pending} to triage` | Single un-clamped index projection shared identically by `/api/flywheel/dashboard`, `/api/flywheel/health`, and `/api/flywheel/triage`: partitioned into `pending` (awaiting human decision now, plus expired deferrals `until_ms <= now_ms`), `fixing` (`Accepted` with non-terminal execution/task), `snoozed` (`Deferred` with `until_ms > now_ms`), and `dismissed` (`Rejected` for current fingerprint). | Health header shows `{health_pending} to triage` (plus `· {health_fixing} fixing` and `· {health_snoozed} snoozed` when `> 0`); global `Needs You` includes all `T_pending` across sources (`health:*`, `shift_left`, feedback, external issues/PRs, `media`). `Deferred` items with future `until_ms` MUST NOT inflate `pending` / `to triage`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 2.3 Q1 — Honest Health Severity & Truthful Suite Freshness

#### Decoupling Gate Impact, Ratchet Compliance & Goal Proximity

A dashboard MUST NOT paint non-blocking hygiene findings or tightened ratchet
ceilings with the same crimson `Failed` treatment as a broken landing gate, and
MUST NOT need a three-line legend to be understood (`visual-style.md` §1, §2.2).
Each active `HealthSuiteStatus` projects three orthogonal, self-explanatory
fields:

1.  **`ratchet_ok: bool` (strict hard-limit compliance):** `false` **if and only
    if** at least one metric with a configured hard `baseline` (`ratchet_file`
    ceiling for `down` or floor for `up`) breached that limit, or a required
    ratcheted metric is missing from the report. Suites without a breached hard
    `baseline` (including finding-driven suites with `ratchet_file = None` and
    goal-only metrics with `baseline = None`) report `ratchet_ok = true` (with
    `has_ratchet: bool` distinguishing ratcheted pass from unratcheted suites).
2.  **`display_status` (gate-aware operational status):**

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| `display_status` | Predicate | Badge Label | Tone & Icon | Default Placement |
|---|---|---|---|---|
| **`blocking_fail`** | `gate == "blocking"` and (`last_status in {"fail","error"}` or `!ratchet_ok`) | `Blocking` | `--imp-danger` + `x-circle` | Surfaces in `Needs You` (`Blocking` / `P0`, `blocks_landing: true`, `kind_label: "Health check"`) + top of `Project Health`. |
| **`run_error`** | `gate != "blocking"` and `last_status == "error"` (command crash, timeout, malformed report) | `Check error` | `--imp-warn` + `alert-circle` | Surfaces in `Needs You` (`ActionNeeded` / `P2`, `blocks_landing: false`, `kind_label: "Health check"`) + top of `Project Health` with 1-click `Re-run`. |
| **`needs_triage`** | `gate == "triage"` and (`!ratchet_ok` or `unhandled_error_findings > 0`) | `Needs triage ({n})` | `--imp-warn` + `inbox` | Grouped proposal surfaces in `Needs You`; suite row shows `[Triage]` + `[Run]`. *(Never red `Failed`.)* |
| **`fixing`** | `gate == "triage"` and all open error findings / ratchet breaches belong to `Accepted` bindings with active fix tasks (`unhandled_error_findings == 0`, `fixing_count > 0`) | `Fixing ({k})` | `--imp-accent` + `wrench` | Surfaces in `Swarm Auto-Fixing`; suite row links directly to `task-<N>`. |
| **`advisory`** | (`gate == "advisory"` and (`!ratchet_ok` or `net_new_findings > 0`)) or (`gate == "triage"` with warn-only unhandled findings and `ratchet_ok`) | `Advisory ({n})` | `--imp-info` + `info` | Calm row in `Project Health`; zero `Needs You` alert. |
| **`passing`** | `ratchet_ok` and zero unhandled non-baseline findings (including suites with `goal_gap_count > 0`, `near_limit_count > 0`, or all open findings `snoozed`/`dismissed`) | `Passing` *(+ quiet secondary `{g} toward goal` or `{s} snoozed` text when `> 0`)* | `--imp-ok` + `check-circle` | Calm compact row (collapsible); zero alarm badge (`OD-2`). |
| **`not_run`** | `last_run_at_ms == null` on an active configured suite | `Not run` | `--imp-fg-muted` + `clock` | Calm row with `[Run]` button. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

Dashboard suite alerts (`HealthSuiteAlert`, declared in
`clients/web/src/flywheel_index.rs`, populated in `clients/web/src/flywheel_snapshot.rs`, and
projected by `clients/web/src/api_flywheel_hot/verdict.rs`) derive severity strictly
from `gate`: `gate = "blocking"` suites with `last_status` in
`fail | failed | error | run_error | timeout` emit `AttentionSeverity::Blocking`
(`P0`, `blocks_landing: true`), whereas `gate = "triage"` and
`gate = "advisory"` suites with execution errors (`error | run_error |
timeout`) emit `AttentionSeverity::ActionNeeded` (`P2`,
`blocks_landing: false`, never flipping `verdict` to `blocking` / `Blocked:`),
and non-blocking `fail`/`failed` runs stay omitted from suite alerts (handled
via findings and triage bindings). Both keep `kind = "gate"`,
`kind_label = "Health check"`, `source_label = "Project Health"`,
`primary_action = "run_health_suite"`, and title `"{label} check failed to run"`
on run errors (or `"{label} blocking check failed"` on blocking failures),
stripping `health suite '<id>' exited with code N (...):` wrapper boilerplate
from `detail` and `why_it_matters` while retaining the full `last_error` in
`/api/flywheel/health`.

3.  **Check-level clarity (no proximity false alarms, `OD-2`):**
    -   **`over_limit`** (`value > baseline` for `down`, `value < baseline` for
        `up`): `Over limit (+Δ)` — triggers `blocking_fail`, `needs_triage`, or
        `advisory` per `gate`.
    -   **`within_limit`** (`target < value <= baseline` for `down`, including
        freshly tightened ceilings where `value == baseline` or `>= 80%` of the
        goal-to-limit span): suite remains **`Passing`**; inside the suite
        drawer, metrics sort by proximity with calm neutral/info progress bars
        (`{value} / limit {baseline} · goal {target}`) so tightening a ratchet
        ceiling never flips a clean suite into a permanent warning. Pre-existing
        findings counted under a non-zero ratchet ceiling carry
        `baseline_capped: true` and render under a collapsed
        `Baseline debt (capped)` group inside the drawer rather than inflating
        active failure counts.
    -   **`above_goal`** (`baseline == null`, `target != null`, `value` has not
        yet reached `target`): `Goal {target} ({value} now)` — informational
        progress toward long-term target, never a failure.
    -   **`at_goal`** (`value <= target` for `down`, `value >= target` for `up`,
        or `value == baseline == 0`): `At goal`.
    -   **`observed`** (`baseline == null && target == null`): neutral readout.
    -   Run-history sparklines inside the drawer use the same gate-aware tones
        (amber for `needs_triage`, red strictly for `blocking_fail`) and are
        omitted from the top-level overview row.

#### Schedule- & Path-Aware Suite Freshness

`HealthSuiteStatus` adds `freshness: { state, label, detail, next_due_at_ms,
last_relevant_rev, fix_promoted_since_run }` so backend and UI agree without
false `Stale` badges:

-   **Path-triggered suites** (`trigger_paths` non-empty,
    `schedule_cron == null`): compare `last_promoted_rev` against
    `last_relevant_rev` (the latest promoted revision whose changed files
    matched `trigger_paths`, persisted on `flywheel_health_snapshot` / promotion
    index). When no matching path changed between `last_promoted_rev` and
    `current_promoted_rev`, `state = "current"`
    (`Current · no matching changes since @{last_promoted_rev}`), **not**
    `Stale`. `state = "stale"` fires only when
    `last_relevant_rev > last_promoted_rev` past the post-promote trigger grace
    window (default `5m`).
-   **Cron-only & runtime telemetry suites** (`trigger_paths` empty,
    `schedule_cron != null`): evaluate freshness against `schedule_cron`
    (`state = "scheduled_ok"`, label `4h ago · next 2h` while
    `age_ms <= max(30m, 1.5 * cron_interval_ms)`; `state = "stale"` only when
    overdue past `1.5 * cron_interval_ms`). Unrelated code promotions MUST NOT
    flip a 6-hourly runtime audit to `Stale` two minutes after it runs.
-   **Hybrid suites** (both `trigger_paths` and `schedule_cron` set): `stale` if
    either overdue past `1.5 * cron_interval_ms` or behind `last_relevant_rev`
    past the `5m` grace window.
-   **Post-fix recheck signal (`fix_promoted_since_run`, `OD-8`):** When an
    `Accepted` task linked to a suite's triage binding promotes at
    `rev > last_promoted_rev`, mark `fix_promoted_since_run = true`,
    auto-enqueue a debounced (`60s`) targeted re-run of that `suite_id` when
    automatic post-fix recheck is enabled, and show a calm
    `Fix landed · re-checking` (or 1-click `Re-check fix`) chip until the new
    snapshot commits.
-   **Retired / disabled suites:** Excluded from active counts and active rows;
    surfaced only inside a collapsed `Inactive suites ({n})` footer row in
    Project Health with 1-click `Archive snapshot` for `configured == false`
    leftovers.

### 2.4 Q2 — Deterministic Three-Bucket Ownership Model

Every surfaced condition across Pipeline, Lanes, Breaker, Triage, and Project
Health classifies into **exactly one** ownership bucket:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Ownership Bucket | Meaning to Operator | Concrete Members | Presentation & Required Metadata |
|---|---|---|---|
| **1. `Needs You`** *(Human Action Required)* | *"Act on these K items (or snooze/dismiss them), then you are done."* | **(a)** Global circuit breaker open or operator dispatch/train pause active. **(b)** Promote lane halted on canary failure / culprit revision (`PromoteTrainState.blocked_culprit_cl`, projected as `blocked_culprit_rev`), or Merge lane stuck in `baseline_red` / repeated error backoff past threshold. **(c)** Failure-parked tasks (`parked_items[]`, e.g. retry/step-cap/canary exhaustion) and stalled active tasks breaching SLA. **(d)** `gate = "blocking"` health suite failure/error/timeout (`Blocking` / `P0`) or non-blocking (`triage` / `advisory`) active suite execution error (`ActionNeeded` / `P2`, `Health check`; §2.3). **(e)** `Pending` human triage bindings (`health:*` grouped rule/ratchet proposals, `shift_left` verifier proposals — including high-risk `self` items held from `triage = "auto"` per §7.5 — external issues/PRs, `media` proposals, untrusted feedback), excluding superseded bindings cleared by `>= 2` clean runs (`OD-5`). **(f)** Flywheel tasks waiting on viewer decision/trust (`needs_decision`, `waiting_on`, `awaiting_trust`) or stranded without an active typed `depends_on` edge or live active `subtask_of`/`child_of` child. Excludes `TAG_SUPERSEDED` and snoozed (`deferred_until_ms > now_ms`) tasks. | Expanded at top of page (sorted: `blocking` first -> priority `P0..P4` -> descending `blocks_count` blast radius -> oldest age -> `subject`; first `5` shown inline on desktop with `Show all K`, `3` on mobile with `Show all K items`). Every card shares the unified 4-part anatomy (header with category/priority/impact/source/age, plain-English title, `Why:`, `Fix:`, optional `Trade-off:`) and a uniform `<= 3`-button 1-tap action bar (§4.2–§4.3). |
| **2. `Swarm Auto-Fixing`** *(Autonomous Remediation in Flight)* | *"The system already owns this — no action needed unless you want to watch or override."* | **(a)** `Accepted` non-terminal health, `shift_left`, and feedback triage bindings whose linked `task-<N>` is active and not stalled (`queued`, `working`, `in_review`, `approved`, `promoting`), or that are `Queued` with `execution_id = None` awaiting a dispatch slot (including `policy:auto` `self` bindings under §7.5). **(b)** Active MergeTrain conflict-peel auto-rebases and baseline-recovery probes (`batch #<id>`). **(c)** Active PromoteTrain canary verification / automatic culprit bisection. **(d)** Normal in-flight worker and reviewer pipeline execution. | Calm compact strip (`Swarm fixing ({M})`) + clickable links on every owning suite/finding (`Fixing -> task-312 · @worker · in review · diff`). Zero red/amber styling; 1-click `[View Task]` or `[Open Diff]` for curiosity or override. |
| **3. `Background / Informational`** *(Healthy, Sequenced, Snoozed, or Historical)* | *"Safe to ignore; one click away when investigating."* | **(a)** `Passing` and `Advisory` health suites, within-limit ratchet progress (`K toward goal`), and baseline-capped debt. **(b)** `Deferred` (snoozed, showing `until` timestamp) and `Rejected` (dismissed, showing reason and actor) bindings, plus snoozed tasks (`deferred_until_ms > now_ms`). **(c)** Healthy `DagWaiting` (`dag_waiting`) queued tasks (active typed `depends_on` waits and dependency-blocked parents with live active `subtask_of`/`child_of` children), `TAG_SUPERSEDED` tasks (omitted from `attention_items[]`), operator-stopped tasks, and recently landed items. **(d)** Historical `Queue Pressure`, `Landing Throughput`, `Stage Dwell`, and `Executors & Sources` diagnostics. | Collapsed by default behind single-line disclosures or inside the detail drawer/bottom sheet (`OD-6`). Snoozed and dismissed items remain auditable and 1-click reversible (`Unsnooze` / `Reopen`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

-   **Parent-container `DagWaiting` & `TAG_SUPERSEDED` exclusion**
    (`clients/web/src/flywheel_snapshot.rs`, `clients/web/src/flywheel_index.rs`): a
    `BlockerCategory::Dependency` task with `>= 1` live non-terminal,
    non-superseded `task` child linked via `subtask_of` or `child_of` (with a
    bounded `<= FAST_NODES_CLAMP` lookup of unloaded children for blocked
    parents when `tasks_truncated` is true) classifies as
    `QueuedBucket::DagWaiting` and stays out of `attention_items[]`. If all
    children are terminal, deleted, or superseded and no active typed
    `depends_on` edge exists, the parent still surfaces as `stranded`. Parents
    that are parked (`dispatch_parked`, `parked`, or `circuit-open`),
    `awaiting_trust`, `needs_decision`, or `BlockerCategory::Waiting` still
    surface in `attention_items[]`. Tasks carrying `TAG_SUPERSEDED`
    (`superseded`) are always omitted from `attention_items[]` (Tasks Pipeline's
    `include_all_tasks = true` filter continues skipping both `TAG_SUPERSEDED`
    and container tasks).
-   **Task snooze filtering (`deferred_until_ms`):** tasks with
    `deferred_until_ms > now_ms` (via `deferred_until_ms_of`; `None` or `<= 0`
    is not snoozed) are omitted from `attention_items[]` and
    `verdict.needs_you_count`. Future expiries for active non-superseded tasks
    fold into `next_defer_expiry_ms` and `lookup_dashboard_swr`'s
    `defer_crossed` check so a snoozed task reappears immediately once
    `now_ms >= deferred_until_ms`, even against a warm encoded cache entry.

#### Finding-to-Task & Triage Linkage + Clean-Run Auto-Resolution

To eliminate orphaned findings:

-   Every `HealthViolation` (and grouped rule row) serialized by
    `/api/flywheel/health` carries an optional `resolution` projection resolved
    from its matching `flywheel_binding` node: `{ binding_id, triage_status:
    "pending" | "accepted" | "deferred" | "rejected", expected_revision,
    task_id?, task_status?, task_owner?, change_ref?, deferred_until_ms?,
    reason?, triaged_by? }`.
-   Task IDs (`task-<id>`) and repo-relative file paths (`path:line`) inside
    finding summaries render as structured interactive chips (deep-linking to
    the task drawer/view or copying/opening the path), never inert prose.
-   **Superseded `Pending` auto-resolution (`OD-5`):** When a `health:<suite>`
    rule or ratchet binding is still in untriaged `TriageState::Pending` (no
    human decision recorded) and its underlying fingerprints are absent across
    `>= 2` consecutive clean executed runs of `<suite>` (matching §7.3
    hysteresis), `run_health_suites` automatically closes the binding with
    `execution_phase = Cancelled` (excluded from `pending` projections, and
    reopened to `AwaitingTriage` if the fingerprint later recurs) and audit note
    `auto_resolved_clean_runs(count=2, rev=<rev>)`, emitting
    `trace.flywheel_triage` so stale timeout or already-fixed findings never
    accumulate as ghost `Needs You` items. Human `Accepted` bindings with active
    tasks and explicit `Rejected` dismissals are left untouched; expired
    `Deferred` bindings auto-close if already clean across `>= 2` runs instead
    of re-paging the operator on a solved issue. Undispatched `policy:auto`
    `Accepted` `health:<suite>` bindings (no `execution_id` and no human
    `accept`/`reject` audit) follow the same `>= 2` clean-run auto-resolution
    (preserving `Queued` through run 1 and treating `error -> warning`/`info`
    demotions on grouped `error` rule bindings as clean), while human `Accepted`
    and dispatched `policy:auto` bindings stay untouched.

--------------------------------------------------------------------------------

## 3. Q3 — Capability-Gated Actions, Store/API Contracts & `DoorClass` Safety

### 3.1 Action Surface & `DoorClass` Safety Matrix

Every actionable surface places its primary control inline on the row and its
full control set in the detail drawer / bottom sheet. All actions follow the
three-variant `DoorClass` contract in [`blocks.md`](blocks.md) §6.2–§6.3
(`read | two_way | one_way` on Rust/RPC/HTTP mapped to
`'read' | 'two-way' | 'one-way'` in `clients/web/core/doors.ts`),
[`tool-access.md`](tool-access.md) §2, and [`offline.md`](offline.md) §6.1:

-   **`read` (Tier 0):** Zero mutation; instant online and from `imp-ui-v2`
    IndexedDB cache when offline.
-   **`two-way` (Tier 1):** Reversible, CAS-guarded, `client_op_id`-idempotent
    (`clients/web/src/api_ops.rs` `run_reserved_op_sync` over `Store::reserve_op` +
    `GET /api/ops/{client_op_id}`); executes optimistically on a single
    click/tap and displays an `<imp-toast>` with inline `Undo`
    (`HUMAN_UNDO_LIMIT = 50`) and compact `ProofReceipt`
    ([`blocks.md`](blocks.md) §6.2). Queueable offline **only** when the
    mutation is pure Store state with zero live process/external side effects
    (`offline = "queueable"`).
-   **`one-way` (Tier 2):** High-blast-radius, multi-entity, override, or
    external-side-effect actions; gated by `inline_double_tap`
    (`Tap again to confirm`, strictly limited to verified human `isTrusted`
    input on untainted local actions per [`blocks.md`](blocks.md) §6.2) or the
    host's sealed `<imp-confirm-gate>` (`350 ms` anti-clickjacking preview sheet
    listing exact targets and side effects). While offline
    (`sync.phase !== "live"`), all `one-way` and `offline = "online_only"`
    controls disable cleanly with `Needs connection` and reject dispatch with
    `E_OFFLINE_ONE_WAY`.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Action (Where Shown) | HTTP Route & Plugin RPC | `DoorClass` & Confirm | Required Capability & Auth | Offline Mode | Reversibility & Receipt |
|---|---|---|---|---|---|
| **Inspect item / suite / lane / batch / KPI / blocked DAG** *(any card, row, tile, or lane pill)* | `GET /api/flywheel/{dashboard,health,triage}` (+ on-demand `GET /api/tasks/{id}` on task drawer open; `0` cold `/api/tasks` fetches) | `read` | `ui.read`, `state.read:flywheel`, `state.read:tasks` | `snapshot` (`imp-ui-v2` IDB) | Updates `?view=flywheel&focus=...`; 2nd tap on active card / `Escape` / `Back` / swipe closes and restores focus. |
| **Open in Tasks / Open thread / Open Diff** *(fixing row, task/triage drawer, finding chip, promoting chip)* | Client navigation to `/?view=tasks&task=<id>` (when `tasks` is registered), validated `/?thread=<id>` (when `thread_id` is set), or `/?view=diff&change=<ref>` (or `isSafeUrl` external URL) | `read` | `ui.navigate` | `snapshot` (local views) | Standard Workbench `Back` returns to exact scroll & drawer state. |
| **Accept triage -> Create fix task** *(`Needs You` triage card, suite finding row, drawer)* | `POST /api/flywheel/triage/{binding_id}` (`action: "accept"`, `expected_revision`, `executor?`, `priority?`, `client_op_id`) -> `flywheel/triage` | `two-way` *(local Store executor)*; **`one-way`** `<imp-confirm-gate>` *(external repo/PR executor)* | `plugin.action:flywheel`, `state.write:flywheel`, `state.write:tasks`; verified `human:*` + `DeviceScope::Owner` | `online_only` *(triggers dispatch)* | Moves row to `Swarm Fixing (task-<N>)`; `Undo` cancels newly created unclaimed task and restores `pending`; `409` on stale `expected_revision`. |
| **Snooze (Defer) finding / proposal** *(`Needs You` triage card & mobile swipe: `Snooze 24h`; triage drawer: `Snooze 7d` desktop / `Snooze 24h` mobile; suite finding row: `Snooze` [`7d`])* | `POST /api/flywheel/triage/{binding_id}` (`action: "defer"`, `expected_revision`, `until_ms` [`24h \| 7d \| custom`], `reason?`, `client_op_id`) -> `flywheel/triage` | `two-way` | `plugin.action:flywheel`, `state.write:flywheel`; verified `human:*` + `DeviceScope::Owner` | **`queueable`** (`OutboxAction`, CAS `expected_revision`) | Instant toast `Snoozed until <time> · Undo`; `Undo` or `[Unsnooze]` calls `action: "reopen"`. |
| **Dismiss (Reject) finding / proposal** *(`Needs You` triage card on desktop & mobile, suite finding row, drawer)* | `POST /api/flywheel/triage/{binding_id}` (`action: "reject"`, `expected_revision`, `reason` [`wont_fix \| false_positive \| accepted_debt \| duplicate \| already_fixed \| out_of_scope \| not_actionable`, default `wont_fix`], `note?`, `client_op_id`) -> `flywheel/triage` | `two-way` *(local binding)*; **`one-way`** `<imp-confirm-gate>` *(if closing an external PR/issue)* | `plugin.action:flywheel`, `state.write:flywheel`; verified `human:*` + `DeviceScope::Owner` | **`queueable`** *(local binding, CAS)*; `E_OFFLINE_ONE_WAY` *(external)* | Records structured reason & actor; toast `Dismissed · Undo`; stays visible under `Dismissed` filter with 1-click `[Reopen]`. |
| **Triage unbound health finding** *(advisory or single-rule finding without existing `binding_id`)* | `POST /api/flywheel/health/findings` (`suite_id`, `gate_id`, `fingerprints[]`, `action: "accept" \| "defer" \| "reject"`, `until_ms?`, `reason?`, `client_op_id`) -> `flywheel/triage` | Matches `accept` / `defer` / `reject` above | Same as above | `queueable` for `defer`/`reject`; `online_only` for `accept` | Deterministically materializes `flywheel_binding:<hash>` and applies transition atomically; idempotent on retry. |
| **Reopen / Unsnooze finding** *(drawer `Snoozed` / `Dismissed` list, `Undo` toast)* | `POST /api/flywheel/triage/{binding_id}` (`action: "reopen"`, `expected_revision`, `client_op_id`) -> `flywheel/triage` | `two-way` | `plugin.action:flywheel`, `state.write:flywheel`; verified `human:*` + `DeviceScope::Owner` | **`queueable`** (CAS `expected_revision`) | Transitions `Deferred \| Rejected -> Pending` (and unclaimed `Accepted -> Pending`); emits `trace.flywheel_triage`. |
| **Unpark & Retry single task** *(`Needs You` parked row, Breaker drawer, Pipeline item row)* | `POST /api/flywheel/control` (`action: "unpark_task"`, `task_id`, `expected_version?`, `client_op_id`) | `two-way` | `plugin.action:flywheel`, `state.write:tasks`; verified `human:*` + roster-admin + `DeviceScope::Owner` | `online_only` | Atomically clears task park state + bumps `unpark_epoch` and reconciles `swarm.task_dispatch.state` (§3.3); toast `Unparked task-<N> · Undo` (re-parks if not yet claimed). |
| **Unpark & Retry all parked tasks** *(Breaker drawer header when `parked_count > 1`)* | `POST /api/flywheel/control` (`action: "unpark_all"`, `task_ids[]`, `client_op_id`) | **`one-way`** (`inline_double_tap` for `2..=3`; `<imp-confirm-gate>` sheet for `> 3`) | Same as `unpark_task` (`OD-7`) | `E_OFFLINE_ONE_WAY` | Lists exact `task_ids[]` (never blind wildcard); returns per-task results + `ProofReceipt`. |
| **Resolve task decision (`Accept default` / drawer reply)** *(`Needs You` `gate` card when open `decision.recommendation` is set and not `awaiting_trust`; task drawer options & custom reply)* | `POST /api/tasks/{id}/decide` (`action: "resolve"`, `decision_id`, `answer`, `expected_version?`, `client_op_id`) -> `TaskEngine::decide` | `two-way` *(`question`, `choice`, `escalation`)*; **`one-way`** `<imp-confirm-gate>` *(`decision.kind == "approval"`, `isTrusted` checked on click)* | `state.write:tasks`; trusted HTTP caller (`tasks` enabled; human caller + schema check when linked to a pending inbox item) | `online_only` (`E_OFFLINE_ONE_WAY`) | `0 ms` optimistic card removal + morphing `<imp-toast>` (`Decision resolved`, no automatic `Undo`); rolls back on `409`/`403`/`500`/network error. |
| **Unblock task** *(`Needs You` `stranded` card without prose task-ID deps; task drawer for non-parked, non-`awaiting_trust` `blocked`/`needs_decision`/`stranded`/`gate` tasks with no open decision)* | `PATCH /api/tasks/{id}` (`status: "todo"`, `expected_version?`, `client_op_id`) | `two-way` | `state.write:tasks`; trusted HTTP caller (`tasks` enabled) | `online_only` (`E_OFFLINE_ONE_WAY`) | `0 ms` optimistic card removal + morphing `<imp-toast>` `Task unblocked · Undo` (`Undo` restores `needs_decision` or `blocked` with returned `expected_version`); server rejects tasks with any open decision with `409 Conflict`; rolls back on `409`/`403`/`500`/network error. |
| **Nudge task** *(`Needs You` task cards; task drawer when `nudge_enabled != false`)* | `POST /api/tasks/{id}/nudge` (`client_op_id`) | `two-way` | `state.write:tasks`; trusted HTTP caller + RBAC (`tasks` and `swarm` enabled) | `online_only` (`E_OFFLINE_ONE_WAY`) | Keeps card visible; morphing `<imp-toast>` settles to `Nudge sent` (or `Already nudged recently` when `cooldown: true`); error toast on `409`/`403`/`500`/network failure. |
| **Snooze task (`Snooze 24h`)** *(`Needs You` task cards; task drawer)* | `PATCH /api/tasks/{id}` (`deferred_until_ms` [`now_ms + 24h`], `expected_version?`, `client_op_id`) | `two-way` | `state.write:tasks`; trusted HTTP caller (`tasks` enabled) | `online_only` (`E_OFFLINE_ONE_WAY`) | `0 ms` optimistic card removal + morphing `<imp-toast>` `Snoozed 24h · Undo` (`Undo` sends `deferred_until_ms: 0` with returned `expected_version`); rolls back on `409`/`403`/`500`/network error. |
| **Re-run health suite / Run due / Run all** *(`Needs You` suite card, suite row, suite drawer, health header, `?` search)* | `POST /api/flywheel/health/run` (`suite_id?`, `only_due?`, `force?`, `client_op_id`) -> `flywheel/health_run` | `two-way` *(single suite or `only_due`)*; **`one-way`** `inline_double_tap` *(forced `Run All` when `> 3` active suites)* | `plugin.action:flywheel`, `state.write:flywheel`; verified `human:*` + `DeviceScope::Owner` | `online_only` | Inline row spinner (non-blocking), invalidates health & triage caches on finish, updates `ProofReceipt` (`duration_ms`, `rev`, `trigger: "manual"`). |
| **Pause / Resume dispatch** *(Tasks Pipeline Breaker lane & drawer, `Needs You` paused card)* | `POST /api/flywheel/control` (`action: "pause_dispatch" \| "resume_dispatch"`, `reason?`, `client_op_id`) | `two-way` | `plugin.action:flywheel`, `state.write:flywheel`; verified `human:*` + roster-admin + `DeviceScope::Owner` | `online_only` | Commits `STATE_TASK_DISPATCH_PAUSE` (`paused: true \| false`, `reason`, `updated_by`) + emits `task_dispatch.pause` / `resume`; 1-click inverse action + `Undo`. |
| **Reset open circuit breaker** *(`Needs You` blocking breaker card, Breaker drawer)* | `POST /api/flywheel/control` (`action: "reset_breaker"`, `unpark_canary_tasks: bool`, `reason?`, `client_op_id`) | **`one-way`** `<imp-confirm-gate>` | Same as `pause_dispatch` (`OD-7`) | `E_OFFLINE_ONE_WAY` | Preview sheet shows trip reason, failure count, and affected tasks; writes `STATE_TASK_DISPATCH_PAUSE` (`paused: false, reset_circuit: true`) + audit event. |
| **Pause / Resume / Kick train lane** *(Tasks Pipeline Submit & Promote lanes & drawers, `Needs You` lane card)* | `POST /api/flywheel/control` (`action: "pause_train" \| "resume_train" \| "kick_train"`, `lane: "submit" \| "promote" \| "both"`, `override_culprit_rev?`, `reason?`, `client_op_id`) -> `flywheel/control` | `two-way` *(pause, resume, normal kick/clear-backoff)*; **`one-way`** `<imp-confirm-gate>` *(when `override_culprit_rev` is set)* | Same as `pause_dispatch` (`OD-7`) | `online_only` (`E_OFFLINE_ONE_WAY` on override) | Persists `paused`, `pause_reason`, `paused_by`, `kick_requested_at_ms` on `STATE_MERGE_TRAIN_KEY` / `STATE_PROMOTE_TRAIN_KEY`; active submit/swap finishes its safe checkpoint before pausing. |
| **Sync prose blockers to typed DAG edges** *(`Needs You` `stranded` card with prose task-ID deps, `coordination-axioms` finding row, task drawer)* | `POST /api/flywheel/control` (`action: "sync_dag_edges"`, `task_ids[]`, `dry_run: bool`, `client_op_id`) -> `flywheel/control` | `read` (`dry_run: true`); **`one-way`** `<imp-confirm-gate>` (`dry_run: false`) | `plugin.action:flywheel`, `state.write:tasks`; verified `human:*` + roster-admin + `DeviceScope::Owner` | `E_OFFLINE_ONE_WAY` | Preview lists exact `(src -> depends_on -> dst)` typed edges, cycle-check status, and tasks that will immediately auto-unblock (all deps terminal); clears redundant prose task-ID `parked_reason` on commit and triggers `coordination-axioms` recheck. |
| **Archive retired suite snapshot** *(collapsed `Inactive suites` row in Project Health)* | `POST /api/flywheel/control` (`action: "archive_retired_suite"`, `suite_id`, `client_op_id`) -> `flywheel/control` | `two-way` | `plugin.action:flywheel`, `state.write:flywheel`; verified `human:*` + `DeviceScope::Owner` | `online_only` | Rejects active `configured == true` suites (`409`); soft-deletes retired `flywheel_health_snapshot` with `Undo`. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 3.2 Authorization, Provenance & Manifest Contract

-   **Fail-closed human & scope gate:** Every `POST /api/flywheel/*` route
    rejects `is_http_untrusted(&headers)` (`403`), non-human principals
    (`agent:*`, `403` — preserving `verify_human_triage_caller` in
    `packages/flywheel/src/triage.rs`), and non-owner paired device tokens
    (`DeviceScope::Owner` required). Fleet controls (`unpark_*`, `pause_*`,
    `resume_*`, `reset_breaker`, `kick_train`, `sync_dag_edges`) additionally
    require owner / roster-admin role in `multi_user` mode (`OD-7`). Agent tools
    MUST NOT self-approve `Pending` triage items or clear an open circuit
    breaker.
-   **Idempotency & audit trail:** All mutating endpoints accept `client_op_id`
    (header or JSON body, validated via `extract_client_op_id` and deduplicated
    in `reserve_op` within the 7-day `OP_DEDUPE_TTL_MS`), enforce CAS
    preconditions (`expected_revision` on bindings, `expected_version` on
    state/task nodes, returning `409 Conflict` with the fresh entity payload on
    mismatch), return a compact `receipt` (`op_id`, `store_seq`, `door`,
    `actor`, `touched_ids`, `undo`), and emit a typed `trace.flywheel_control`
    or `trace.flywheel_triage` Store event.
-   **Untrusted text isolation:** Finding details, external PR/issue titles,
    error excerpts, and task titles render strictly via text nodes
    (`textContent`, zero raw HTML injection) and validated `isSafeUrl` links,
    upholding §7.4's untrusted-input boundary.
-   **Canonical `[[ui.blocks]]` declaration (`packages/flywheel/plugin.toml`):**
    Update `flywheel.dashboard` capabilities (mirrored in `[ui.capabilities]`)
    to declare `["ui.read", "ui.navigate", "ui.select", "ui.clipboard",
    "state.read:tasks", "state.read:flywheel", "state.write:flywheel",
    "state.write:tasks", "plugin.action:flywheel"]`,
    `reads = ["tasks", "flywheel"]`, `writes = ["flywheel", "tasks"]`, and
    ordered `representations` matching `DisplayMode`, `SizeSlot`, and
    `OfflineMode` (`packages/services/src/blocks.rs`, [`blocks.md`](blocks.md)
    §3.2):
    1.  `imp.module@1` (`display_modes = ["pane", "drawer", "fullscreen"]`,
        `offline = "interactive"` once the `M3.2` triage outbox lands —
        `"snapshot"` before outbox wiring, `entry = "ui/dist/index.js"`) for
        interactive desktop, tablet, and mobile web / Zone B views.
    2.  `imp.view@1` (`display_modes = ["inline", "glance"]`,
        `size_slots = ["sm", "md"]`, `offline = "snapshot"`, `M3.3`) projecting
        a 0-token glanceable summary (`verdict`, `needs_you_count`,
        `auto_fixing_count`, `health_suites`, `sources_count`,
        `live_promoted_rev`, `attention_items`, with `privacy = "redact_locked"`
        on item titles) for inline chat status cards and mobile PWA/native
        widget decks ([`blocks.md`](blocks.md) §3.2, §6.3).

### 3.3 Atomic Unpark & Retry Reconciliation (Eliminating Zombie-Parked Tasks)

Because `packages/flywheel` and `packages/tasks` do not directly mutate
`TaskDispatcher`'s state-node ledger while a dispatch step is running, unparking
uses a single monotonic Store contract shared by **both**
`POST /api/flywheel/control` (`action: "unpark_task"`) and
`PATCH /api/tasks/{id}` operator retries:

1.  **Task-node CAS commit & non-human write guard:** Under
    `Precondition::NodeVersion`, transition the task to `status:todo` (or
    `status:approved` when retrying a post-submit canary park with an existing
    landed change), strip `parked` and `circuit-open` tags, clear
    `body.circuit_open`, `body.parked_stage`, and `body.parked_reason`
    (archiving the prior failure in `body.last_unpark` and the commit event),
    and increment monotonic `body.unpark_epoch: u64` with `body.unpark_at_ms`
    and `body.unpark_by` (server-stamped from the authenticated `human:*`
    caller, never trusted from client input). Setting or incrementing
    `body.unpark_epoch`, `body.unpark_by`, or `body.unpark_at_ms` MUST be
    rejected fail-closed (`403`) for non-human principals (`agent:*` callers on
    `PATCH /api/tasks/{id}`, agent task-mutation tools, and direct Store patch
    routes) and for non-owner device scopes or non-admin users in `multi_user`
    mode, preventing agents from self-unparking failure-parked tasks and
    bypassing `OD-7`.
2.  **Dispatcher ledger reconciliation
    (`packages/swarm/src/task_dispatch.rs`):**
    Extend `TaskDispatchRecord` with `last_unpark_epoch: u64`. Before evaluating
    `task_is_parked(node, ledger)`, if
    `node.body.unpark_epoch > rec.last_unpark_epoch` **and** the commit author
    recorded for that `unpark_epoch` matches a verified `human:*` principal
    (ignoring and logging any forged non-human bump), atomically clear
    `rec.parked = false`, `rec.consecutive_failures = 0`,
    `rec.canary_failures = 0`, `rec.next_retry_at_ms = None`,
    `rec.stage_cleaned = false`, and reset `TaskClaim` `role_slots[*]`
    failure/park counters (reusing the same reset helper as
    `WorkerLifecycleAction::Resume`), set
    `rec.last_unpark_epoch = node.body.unpark_epoch`, persist the ledger, and
    wake the dispatch loop immediately.
3.  **Dashboard index parity (`clients/web/src/flywheel_index.rs`):**
    `is_active_parked_task` treats a ledger entry `tasks[id].parked == true` as
    superseded the instant a verified-human
    `node.body.unpark_epoch > ledger_rec.last_unpark_epoch`, giving immediate
    read-your-writes consistency on both `Flywheel` and `Tasks` even before the
    next dispatcher tick commits `swarm.task_dispatch.state`.

### 3.4 Wire Additions Summary (Backwards-Compatible)

-   **`GET /api/flywheel/dashboard`** (`clients/web/src/api_flywheel_hot.rs`, ETag + SWR
    preserved; accepts optional `tz` IANA name or `tz_offset_min`, defaulting to
    UTC for machine callers):
    -   `verdict`: `{ state: "needs_you" | "swarm_working" | "healthy_idle",
        severity: "blocking" | "action_needed" | "none", blocking_count,
        action_needed_count, needs_you_count, headline, live_promoted_rev,
        last_promoted_binary_rev }`.
    -   `attention_items[]` (`clients/web/src/api_flywheel_hot/verdict.rs`): bounded
        (`<= 100`, `MAX_ATTENTION_ITEMS_RETURNED`, with exact
        `attention_items_total` and `attention_items_truncated`),
        priority-sorted `Needs You` entries `{ subject, kind: "breaker" |
        "train" | "parked" | "triage" | "stranded" | "gate", severity:
        "blocking" | "action_needed", priority, title, detail, blocks_count,
        age_ms, primary_action, task_id?, binding_id?, expected_revision?,
        suite_id?, source_id?, executor_id? }` (where `subject` is `lane:*`,
        `suite:<id>`, `task:<id>`, or `binding:<id>`, and `primary_action` is
        `"reset_breaker" | "resume_dispatch" | "kick_train" |
        "run_health_suite" | "unpark_task" | "open_task" | "accept_triage"`),
        plus 12 additive optional fields (omitted when `None`) projected across
        all 6 `AttentionKind`s: `kind_label?`, `blocks_landing?`,
        `why_it_matters?`, `recommendation?`, `why_recommended?`, `downsides?`,
        `source_label?`, `blocker_kind?`, `raw_status?`, `task_version?`
        (`node.version` for CAS `expected_version`), `thread_id?`
        (`discussion_thread_id` -> `origin_thread_id` -> `thread_id`), and
        `decision?` (`{ id, kind: "question" | "choice" | "approval" |
        "escalation", question, why_blocked?, options: string[],
        recommendation? }`, populated only for an open, unresolved
        `TaskDecision`; `options` capped at `<= 8` items of `<= 160` chars).
        Card text redacts embedded URI passwords before collapsing control and
        whitespace characters to single spaces and clamping labels (`<= 80`),
        titles (`<= 240`), and prose fields (`<= 360`) in Unicode scalar values.
    -   **Fresh `TriageContext` enrichment & non-pinning**
        (`clients/web/src/flywheel_rpc.rs`): before encoding,
        `enrich_and_cache_dashboard` queries
        `get_cached_pending_triage_contexts` for pending `triage` items (`0`
        RPCs when none are wanted or `flywheel` is not running). A
        revision-matching (`expected_revision`), non-empty RPC `TriageContext`
        rebuilds the item cleanly from the snapshot binding without mixing in
        stale persisted `body.metadata.triage_context` fields (`headline` ->
        `title`, `summary` else `why_it_matters` -> `detail`, `why_it_matters`,
        `recommendation`, `accept_hint` -> `why_recommended`, `downsides` else
        `caveat` -> `downsides`, `kind_label`, `source_label`,
        `blocks_landing`). Revision-mismatched RPC entries are ignored, falling
        back to persisted `body.metadata.triage_context` (or raw `title` and
        `Awaiting triage from <source>`). `finalize_and_cache_dashboard` caches
        the encoded payload only when
        `cacheable && !invalidate_when_flywheel_running`, so unenriched
        fallbacks (stopped `flywheel` or RPC timeout/error) are never pinned
        across startup or recovery; background triage-cache refreshes that
        change contexts and `invalidate_triage_cache` drop cached encoded
        dashboard responses while retaining the warm snapshot so `ETag`/`304`
        stays exact.
    -   `auto_fixing[]`: bounded (`<= 100`, `MAX_AUTO_FIXING_RETURNED` in
        `clients/web/src/api_flywheel_hot/verdict.rs`) active autonomous remediations
        `{ id, kind: "triage_task" | "peel_rebase" | "baseline_recovery" |
        "canary_verify", label, task_id?, task_status?, owner?, change_ref?,
        suite_id?, batch_id?, started_at_ms }`.
    -   `summary` additions: `ready_count`, `dag_waiting_count`,
        `attention_blocked_count`, `stopped_count`, `landed_all_time`,
        `closed_no_change_in_window`, `closed_no_change_all_time`,
        `landed_today_tz`, `cycle_sample_count`,
        `post_recovery_cycle?: { since_ms, sample_count, median_ms, p90_ms }`,
        `promoting_targets: string[]`,
        `triage_counts: { pending, fixing, snoozed, dismissed }`.
    -   `lane_health` additions: `submit_lane.{paused, pause_reason,
        backoff_until_ms, last_error, baseline_red}`, `promote_lane.{paused,
        pause_reason, target_revs, live_promoted_rev, last_promoted_binary_rev,
        consecutive_canary_failures, blocked_culprit_rev, last_error}`,
        `circuit_breaker.{reason, opened_at_ms, paused_by, stopped_count,
        parked_items[]}`, and `merge_train.{window, batches_assembled,
        batches_verified, batches_submitted, batches_promoted, first_pass_pct,
        peeled_tasks, conflict_hotspots[]}`.
-   **`GET /api/flywheel/health`** (`clients/web/src/api_flywheel_health_hot.rs`,
    `?detail=full` for drawer drill-down):
    -   Top-level `triage_counts: { pending, fixing, snoozed, dismissed }`
        (projected from the full indexed binding map, never truncated by
        `FAST_NODES_CLAMP`) and `live_promoted_rev`.
    -   Per-suite `display_status`, `has_ratchet`, `ratchet_ok`, `freshness`,
        `counts: { unhandled_errors, unhandled_warnings, fixing, snoozed,
        dismissed, baseline_capped, over_limit, within_limit, above_goal,
        at_goal }`, `linked_tasks[]`, and per-violation `resolution` +
        `baseline_capped` + `referenced_task_ids[]`.
-   **`POST /api/flywheel/triage/{binding_id}`** (`clients/web/src/flywheel_rpc.rs`):
    adds `action: "reopen"`, optional `priority` on `accept`, and `client_op_id`
    deduplication + `receipt`; companion `POST /api/flywheel/health/findings`
    handles unbound finding triage atomically.
-   **`POST /api/flywheel/control`** (thin relay in `clients/web/src/flywheel_rpc.rs`
    delegating train/DAG/snapshot actions to `flywheel/control` and dispatch
    pause/reset/unpark to the Store contracts in §3.1 and §3.3). Both
    `GET /api/flywheel/dashboard` and `GET /api/flywheel/health` remain strictly
    zero-subprocess, zero-unbounded-scan `*_hot.rs` handlers over the cached SWR
    index (`<= 10 ms` p95 warm response).

--------------------------------------------------------------------------------

## 4. Responsive Layouts, Interactions & Offline Continuity

### 4.1 Breakpoints & Shell Integration

Flywheel adapts across three viewport classes using semantic `--imp-*` tokens
(`visual-style.md` §2), logical CSS properties, the `4 px` spacing grid, and
existing `@imp/components/*` primitives (`button`, `badge`, `icon`, `popover`,
`drawer`, `sheet`, `confirm_gate`, `toast`, `plot`, `state_card`, `omnibox`),
keeping `packages/flywheel/ui/flywheel_render.ts` in the pure synchronous,
dirty-gated, keyed-DOM `*_render.ts` execution zone:

-   **Desktop (`>= 1024 px`; docked detail split at `>= 1200 px`):** 4-band
    single-viewport control plane (`max-inline-size: 76rem`) + right
    `<imp-drawer side="end">` (`420 px`, docked at `>= 1200 px`, overlay at
    `1024..1199 px`).
-   **Tablet (`768..1023 px`):** Same 4-band priority order with a 3+2 stage
    grid, overlay `<imp-drawer side="end" modal>`, and `>= 44 px` coarse-pointer
    hit targets.
-   **Mobile (`< 768 px`, verified at `320 px`, `375x812`, `390x844`, and
    `430x932` — mobile web, installed PWA, and iOS/Android Zone B):**
    Thumb-first vertical action queue, 2-row (3+2) KPI grid with **zero**
    horizontal overflow, stacked compact suite rows, and `<imp-sheet>`
    bottom-sheet drill-down honoring `env(safe-area-inset-*)` and
    `--imp-reserve-bottom` above the Workbench bottom bar
    ([`workbench.md`](workbench.md) §0.1).

### 4.2 Desktop Layout (`>= 1024 px`)

Top-to-bottom structure fits comfortably inside a single `1440x900` frame
without scrolling when `<= 4` items need attention:

1.  **Band 0 — Verdict & Global Control Bar (`40 px`):**
    -   *Start:* Verdict status dot + headline (§2.1, e.g.
        `2 items need you` or `Healthy · nothing needs you`) + clickable
        `Live @1042` revision badge (`kpi:revision`) + subtle sync indicator
        (`Live` or `Cached · 3m ago`).
    -   *End:* Active page-search clear chip (when searching), `Filters` popover
        button (inline search, Executor & Source chips + active count badge +
        1-click `Reset`), and icon `Refresh`. Dispatch, breaker, and train
        actions live on Tasks Pipeline (`/?view=tasks&tab=pipeline`); `Run Due`
        lives on Project Health.
2.  **Band 1 — `Needs You (N)` Action Queue (`[data-band="needs-you"]`, `0 px`
    when `K == 0`):**
    -   Elevated surface card (`--imp-surface-1`) with hairline severity accent
        (red start rail only for `blocking` cards, amber for `action_needed`
        cards — never full-card red wash unless globally blocked), heading/aria
        label/section crumb `Needs You` (`Needs You (N)`, or
        `Needs You (M of N)` when search-filtered; `section=triage` and
        `tab=triage` still alias to `attention`, while the declarative
        `packages/flywheel/ui/views/flywheel.view.json` tab retains its
        `Triaging` label), and header access to snoozed/dismissed history
        (`Reopen`).
    -   **Unified 4-part card anatomy (`.fw-attention-row`):** every card
        across all 6 `AttentionKind`s shares one stacked layout consuming the
        optional §3.4 fields and omitting empty lines cleanly (zero blank
        labels):
        1.  *Compact header:* category chip (`kind_label`, falling back to
            `ATTENTION_KIND_LABELS`: `Breaker`, `Train`, `Parked`, `Triage`,
            `Blocked`, `Decision`), `P0`–`P4` chip, impact chip
            (`Blocks landing`, `blocks N`, or `Blocks landing · blocks N`),
            concise source/route (`source → executor` when
            `enabledExecutorCount > 1` or the source/executor is external, else
            an informative `source_label` distinct from `kind_label` and not
            `self`/`flywheel`/`impromptu`, omitted when used as fallback
            detail), compact task ID (when absent from `title` and the `Why`
            text), and age.
        2.  *Title:* plain-English `title` (clamped to 2 lines).
        3.  *`Why:` line:* `why_it_matters`, else `detail` (on triage items,
            falling back to `source → executor` only when `why_it_matters` is
            empty and `detail` is empty or starts with `Awaiting triage from`;
            rendered unlabeled when `why_it_matters`,
            `recommendation`/`decision.recommendation`, and `downsides` are all
            empty; clamped to 2 lines).
        4.  *`Fix:` and optional `Trade-off:` lines:* `recommendation` (falling
            back to `decision.recommendation`), appending non-duplicate
            `why_recommended` after " — " (clamped to 2 lines), plus
            `Trade-off:` from `downsides` when set (clamped to 1 line).
    -   **Uniform 1-tap action bar (`<= 3` buttons):** always visible,
        start-aligned on desktop (full-width single row on mobile, §4.3), in
        consistent `[Primary resolve] [Secondary push/defer] [Tertiary
        dismiss/defer/details]` order:
        -   `triage`: `Accept` / `Snooze 24h` / `Dismiss` (replaced in place by
            `.fw-queued-chip` while queued/inflight; external-binding `Dismiss`
            stays online-only).
        -   `gate` task (not `awaiting_trust`): `Accept default` (when open
            `decision.id` and `decision.recommendation` exist;
            `decision.kind == "approval"` gated behind `<imp-confirm-gate>` and
            `isTrusted` on click) or `Decide` (opens the in-place task drawer) /
            `Nudge` / `Snooze 24h`.
        -   `awaiting_trust` task: `Details` (opens the in-place task drawer) /
            `Nudge` / `Snooze 24h` (never offers `Unblock` or
            `Accept default`).
        -   `stranded` task: `Sync DAG` (when `detail` cites other prose task
            IDs, opening the task drawer with DAG-sync preview) or `Unblock` /
            `Nudge` / `Snooze 24h`.
        -   `parked` task: `Unpark & Retry` / `Nudge` / `Snooze 24h`.
        -   `suite`: `Re-run` / `Details` (opens `focus=suite:<id>`).
        -   `breaker` / `train`: `Reset Breaker` or `Resume` (breaker), or
            `Resume` (paused) / `Kick Lane` (train), plus `Override @<rev>`
            (unpaused promote lane with `blocked_culprit_rev`) or `Details`.
    -   Clicking a triage/suite/task card body opens full evidence in the right
        drawer, and a second click/tap on the already-open card closes it and
        restores focus. `breaker`/`train` card bodies and their
        `Details`/`Override @<rev>` buttons forward to
        `/?view=tasks&tab=pipeline&focus=lane:<id>` (buttons are disabled, and
        card-body clicks show a notice, when `tasks` is unavailable).
    -   Caps inline height at `5` rows with `Show all K` disclosure so lower
        bands remain visible above the fold even during a large incident.
    -   When `snoozed + dismissed > 0`, a compact resolved-triage link opens the
        `Snoozed & Dismissed` popover/sheet (in the Band 1 header when `K > 0`,
        or standalone above Band 2 when `K == 0` while Band 1 stays hidden at
        `0 px`).
3.  **Band 2 — `Sources & Executors` Disclosure (`[data-band="sources"]`):**
    -   Compact single-row disclosure (collapsed by default, addressable via
        `&section=sources`) summarizing enabled source, executor, and disabled
        counts for both stock single-source (`feedback` -> `impromptu`) and
        multi-source `[[stack]]` configurations.
    -   Expanding renders single-line (`<= 40 px` desktop, `<= 56 px` mobile)
        hairline rows for configured `sources` (kind,
        `auto | trusted_owners | manual` policy badge, target executor,
        `stack_layer` provenance `<imp-badge size="sm" data-part="provenance">`
        with `shadowed_layers` tooltip, `pending` / `active` counts, 1-tap
        source filter; `kind = "self"` filters `source=self` covering `self`,
        `health*`, and `shift_left`) and `executors` (kind, readiness badge,
        `stack_layer` provenance badge, `pending` / `active` counts, 1-tap
        executor filter), plus a `Clear filter` bar when filtered.
4.  **Band 3 — `Auto-Fixing` Strip (`[data-band="auto-fixing"]`):**
    -   Shown when `M > 0` (collapsed to a single expandable bar when `M > 2` on
        desktop, or by default on mobile): lists accepted source items actively
        being fixed with source attribution, compact task ID, stage, age, a
        `[View Task]` link opening `/?view=tasks&task=<id>` (falling back to
        the local task drawer when `tasks` is unregistered), and a Diff Mode
        change button when `diff` is registered.
5.  **Band 4 — Compact `Project Health` Scorecard (`[data-band="health"]`):**
    -   *`Project Health`* header: honest summary chips
        (`1 needs triage · 1 fixing · 3 passing`, zero false red), segmented
        quick-filter (`All | Needs Triage | Fixing | Passing`), and `Run Due` /
        `Run All` button. Zero multi-line *"How to read"* paragraph.
    -   *Compact suite rows (`34 px` desktop, `<= 40 px` with docked drawer; 5
        suites = ~170 px total instead of 2,200 px):* `[Status icon + badge]` |
        **Suite title** | `Gate tag` (`Blocks landing` / `Triage` / `Advisory`)
        | **1-line human summary** (e.g.
        `7 blocked tasks missing typed DAG edges (5 ready)`, or
        `14 limits OK · 9 toward goal`, or
        `3 latency findings · 1 fixing (task-312)`) | **Truthful freshness**
        (`Current`, `4h ago · next 2h`, or `Stale`) | **Inline actions**
        (`[Triage]` / `[View Task]` / `[Run]`).
    -   Clicking any suite row opens its full findings, checks, and run history
        in the **Right Detail Drawer** (`?view=flywheel&focus=suite:<id>`),
        preserving main-pane scroll and overview visibility.

The former `[data-band="pipeline"]`, `[data-band="items"]`, and
`[data-band="trends"]` bands (plus lane/batch/override drawers and `<imp-plot>`
charts) are removed from `packages/flywheel/ui/` and owned by
`packages/tasks` at `/?view=tasks&tab=pipeline` ([`tasks.md`](tasks.md)).

#### Unified Right Detail Drawer (Desktop & Tablet)

One reusable, keyed-DOM detail surface switches cleanly in place (`preserveDom`,
zero flash) across four `focus` targets (legacy `lane:*`, `batch:*`, and
`kpi:<stage|cycle>` targets forward to `/?view=tasks&tab=pipeline`):

-   `focus=triage:<binding_id>`: plain-English problem & impact summary, grouped
    findings/files with clickable `task-<N>` and path chips, source,
    `stack_layer` provenance & revision fingerprint, priority selector,
    executor selector (shown when `> 1` enabled executor exists), and
    `[Accept]`, `[Snooze 7d]` on desktop (`[Snooze 24h]` on mobile),
    `[Dismiss]` (or `[Unsnooze]` / `[Reopen]` / `[Inspect <task_id>]` /
    `[Open in Tasks]`).
-   `focus=suite:<suite_id>`: header with gate, truthful freshness,
    schedule/path scope, and `[Re-run]`; three clean tabs — **`Findings`**
    (grouped by `Unhandled`, `Fixing` with live task link, `Snoozed/Dismissed`,
    and collapsed `Baseline debt (capped)`, each with inline `[Create Task]`,
    `[Snooze]`, `[Dismiss]`, plus `[Sync DAG Edges]` on prose-blocker rules),
    **`Checks`** (hard-limit compliance first, goal-progress bars second, with
    exact `value / limit / goal`), and **`Runs`** (last 12 runs with trigger,
    duration, revision, finding delta, and expandable error output).
-   `focus=task:<task_id>`: blocker diagnosis and `Fix:` / `Trade-off:` brief,
    in-place open-decision panel (`Decision Required` or `Approval Required`,
    omitted on `awaiting_trust`) with question, `why_blocked`, up to `6`
    deduplicated option buttons (recommended option first, labeled
    `(recommended)`), and a `Custom decision reply` input + `Send` (draft
    preserved across SSE `preserveDom` updates; `approval` gated behind
    `<imp-confirm-gate>`), direct upstream/downstream typed `depends_on`
    mini-DAG (`blocks N`, `waiting on M`, highlighting any prose-only missing
    edges with 1-click `[Sync DAG Edges]`), retry/attempt history, inline
    `[Unpark & Retry]` (when parked) or `[Unblock]` (non-parked,
    non-`awaiting_trust` `blocked`/`needs_decision`/`stranded`/`gate` tasks with
    no open decision; server returns `409 Conflict` while any decision remains
    open), `[Nudge]` (when `nudge_enabled != false`),
    `[Snooze 24h]`, `[Open thread]` (validated `/?thread=<id>` when `thread_id`
    is set), `[Open in Tasks]` (when `tasks` is registered), and `[Open Diff]`
    (when `diff` is registered and a change ref is present).
-   `focus=kpi:revision`: live promoted vs. binary revision provenance table
    with a direct jump link to `/?view=tasks&tab=pipeline` when registered.

#### Keyboard & Omnibox Ergonomics

Honoring Workbench's strict 2-global-shortcut ceiling
([`workbench.md`](workbench.md) §0.1), all Flywheel keys are view-local and
suppressed whenever an editable element, IME composition, or modal
`<imp-confirm-gate>` is active: `j` / `k` move focus across visible `Needs You`,
`Auto-Fixing`, and suite rows; `Enter` opens the detail drawer (or navigates an
auto-fixing row to Tasks); `Escape` closes popover -> drawer -> active filter;
`r` re-runs the focused suite (or refreshes snapshot when no suite is focused);
and `/` opens `<imp-omnibox mode="search">` registered over active triage items,
configured sources and executors, auto-fixing items, suites, rule IDs, and
capability-gated Flywheel commands (`Run due health suites`, `Snoozed &
dismissed triage`, `Open Tasks Pipeline`).

### 4.3 Mobile Layout (`375..430 px` Web, PWA & Native iOS/Android)

On `< 768 px` (mobile browsers, installed home-screen PWA, and native iOS /
Android companion apps in `clients/mobile/` Zone B), Flywheel renders a purpose-built
vertical thumb flow — **zero** horizontal scrolling
(`scrollWidth <= clientWidth` down to `320 px`), **zero** multi-column tables,
**zero** hover-only information, and every interactive target `>= 44x44 px`
(`--imp-touch-min`) with `>= 8 px` spacing:

1.  **Sticky Verdict Header (`48 px`, top safe-area aware):**
    -   Compact verdict badge (`2 Need You` / `Blocked` / `Healthy`) +
        `@{live_rev}` + trailing compact `Filters` icon sheet trigger (with
        active count) and `Refresh` icon button. Lane actions live on Tasks
        Pipeline (`/?view=tasks&tab=pipeline`) and `Run Due` sits on Project
        Health.
    -   When offline, reconnecting, or serving a stale cached snapshot, a single
        `32 px` status strip pins directly beneath the header:
        `Offline · showing snapshot from 12m ago` (amber) or
        `Reconnecting… · 1 queued action` (with `[Retry]` tap target).
2.  **`Needs You (N)` Action Cards (First above the fold):**
    -   Vertical stack of compact cards (`--imp-space-2` surface padding) using
        the same unified 4-part anatomy as desktop §4.2 (compact header,
        `title`, `Why:`, `Fix:`, optional `Trade-off:`) with no single-button
        side-layout override.
    -   Every card ends with one full-width, single-row (`flex-wrap: nowrap`),
        `<= 3`-button thumb action bar matching §4.2's slot order, with
        `>= 44x44 px` non-overlapping coarse hit targets and `0 px` horizontal
        overflow (verified at `375x812` and `443x862`, LTR/RTL, `100%` and
        `125%` text scale). Triage cards keep all three buttons — `Accept` /
        `Snooze 24h` / `Dismiss` — visible inline on mobile (`Dismiss` is never
        hidden; external-binding `Dismiss` stays online-only). Inline triage and
        task cards, swipe-to-snooze, the task sheet, and the mobile triage sheet
        all use `Snooze 24h` (desktop triage drawer uses `Snooze 7d`).
    -   Tapping a triage/suite/task card body opens its `<imp-sheet>` bottom
        sheet (a second tap on the active card closes it and restores focus;
        `breaker`/`train` cards forward to
        `/?view=tasks&tab=pipeline&focus=lane:<id>`). Horizontal
        swipe on a `Triage` card triggers `Snooze 24h` (`clients/web/core/gesture.ts`,
        respecting `prefers-reduced-motion` and never conflicting with
        screen-edge back-swipe) with an immediate `Snoozed 24h · Undo` toast
        anchored above the bottom bar; button parity is always visible so zero
        action depends solely on swipe gestures.
    -   Shows top `3` cards inline with a `44 px` `Show all K items` expander so
        `Sources & Executors` and `Project Health` stay close to the fold.
    -   When `K == 0`, renders one compact calm summary card
        (`Nothing needs you · ...`, plus the compact snoozed/dismissed link when
        `snoozed + dismissed > 0`) with a cleared navigation badge.
3.  **`Sources & Executors` Disclosure Row (`>= 44 px`):**
    -   Collapsed single-row disclosure expanding to `<= 56 px` two-line
        `>= 44 px` filter buttons (Line 1: name + policy/status & `stack_layer`
        provenance `<imp-badge>`; Line 2: kind/target executor + pending/active
        counts) with zero horizontal overflow.
4.  **`Auto-Fixing (M)` Disclosure Row (`>= 44 px`, omitted when `M == 0`):**
    -   Single row `Auto-fixing M items`; expands inline to tappable rows
        linking straight to `/?view=tasks&task=<id>` (and Diff Mode when
        registered).
5.  **`Project Health` Compact Suite List:**
    -   Compact header (`Project Health` + summary chips beside `Run Due` /
        `Run All` `44 px` hit-box buttons; quick-filter bar shown only when
        `> 6` active suites or a filter is active) + one `<= 52 px` two-line row
        per non-passing active suite (Line 1: suite name + compact status badge,
        icon-only `✓` on passing rows; Line 2: 1-line summary + concise
        freshness; one trailing `44x44 px` `Run` icon button) + a single
        collapsed `Passing suites (N)` row. Zero inline finding dumps, zero
        inline progress-bar walls, and zero multi-cell sparklines on the root
        scroll.
    -   Tapping any suite opens a modal `<imp-sheet>` bottom sheet (half-to-full
        detents, drag-to-dismiss, `Back` / `Escape` unwind, no eyebrow kicker)
        with status/gate/freshness chips and a deduplicated 1-line metadata
        subline beside a compact inline `[Re-run]` CTA (plus linked
        `[View task-N]` actions when present), `44 px` flat underline
        `Findings | Checks | Runs` tabs (defaulting to `Checks` on clean
        executed suites with metrics), hairline `Checks` and `Runs` rows, and
        per-finding `[Create Task] [Snooze] [Dismiss]` actions padded by
        `env(safe-area-inset-bottom)`.

### 4.4 Offline, Stale State & Native Companion Continuity

Aligned with [`offline.md`](offline.md), [`blocks.md`](blocks.md) §6.3, and
[`mobile-native.md`](mobile-native.md) §3.5 & §5.4:

-   **Read-through snapshot persistence:** Cache the most recent ETag-validated
    `dashboard` (active window), `health`, and `triage` responses in `imp-ui-v2`
    IndexedDB partitioned by `(instance_id, principalHash, storeId)` (within
    per-`pairing_id` native data stores, wiped atomically on sign-out or
    `Disconnect & Revoke`). Cold-opening `/?view=flywheel` offline hydrates the
    cached snapshot immediately (`<= 100 ms`) with an explicit
    `Offline · cached <age>` banner; if no snapshot has ever been cached,
    renders `<imp-state-card kind="offline">` with retry.
-   **Staleness honesty:** Distinguish three states explicitly: (1) **Connection
    state** (`Live` SSE vs `Reconnecting` vs `Offline`), (2) **Snapshot age**
    (`now_ms` vs `sync.lastSyncedAt`, flagging amber when older than
    `stale_after_ms = 5m`), and (3) **Suite evaluation freshness** (§2.3). Never
    display a green `Live` dot on cached offline data.
-   **Offline action queueing & fail-closed gates:** Pure-Store `two-way` triage
    decisions (`defer`, local `reject`, `reopen`) enqueue in the causal outbox
    (`client_op_id`, `expected_revision`,
    `coalesceKey = "flywheel.triage:" + binding_id`), render an optimistic
    `Queued offline · Undo` chip (`.fw-queued-chip`, replacing the card's
    action buttons in place without growing row height), and replay on reconnect
    (surfacing a non-destructive `Needs review` conflict card on `409`). All
    `online_only` actions (`accept` dispatch, external-binding `reject`,
    in-place task `nudge`/`snooze`/`unblock`/`decide`, `unpark_task`,
    `pause/resume/kick`, `health/run`) and all `one-way` actions render disabled
    with concise `Needs connection` affordance and reject programmatic
    invocation with `E_OFFLINE_ONE_WAY`.
-   **Foreground resume & deep links:** Returning a mobile PWA or native
    companion app to the foreground triggers one coalesced `If-None-Match`
    revalidation of `dashboard` and `health` (`304` zero-reparse fast path) and
    resumes SSE. Canonical URL parameters `window`, `executor`, `source`,
    `scope`, `tab`, `section`, `focus`, and legacy `drawer` open the matching
    section, drawer, or bottom sheet (with `section=triage` / `tab=triage`
    aliased to `attention`, and `section` or `tab` in
    `pipeline|lanes|items|trends`,
    `drawer|focus=lane:*|batch:*|kpi:<stage|cycle>`, and stage `scope`
    forwarded via replace navigation to `/?view=tasks&tab=pipeline`, preserving
    valid `window`/`section`/`stage`/`focus` and falling back to a dismissible
    notice when `tasks` is unregistered), with deterministic
    `unwind_params = ["focus", "section", "scope", "executor", "source"]`.

--------------------------------------------------------------------------------

## 5. Edge Cases, Phased Milestones (`M1`–`M3`) & Approved Decisions

### 5.1 Must-Handle Edge Cases & Verification Oracles

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| # | Edge Case | Required Behavior | Deterministic Verification Oracle |
|---|---|---|---|
| **1** | **Operator retries a failure-parked task from either `Flywheel` or `Tasks`** | Single atomic commit clears task park tags/fields, increments `unpark_epoch`, resets `TaskDispatcher` ledger `parked` + failure/slot counters, drops `Breaker` parked count immediately, and dispatches on the next free worker seat (zero zombie-parked `todo` tasks). | Rust integration test across `packages/swarm`, `clients/web/src`, and `packages/flywheel`: park task via 2 consecutive failures -> retry via both `POST /api/flywheel/control` and `PATCH /api/tasks/{id}` -> assert `parked_count == 0`, `rec.parked == false`, and task claims a worker. |
| **2** | **Tightened monotonic ratchet ceiling (`value == limit`, `0` regressions) & goal-only metrics (`baseline == null`)** | Suite reports `ratchet_ok = true` and `display_status = "passing"` with quiet `K toward goal` sub-text; zero red `Failed`, zero amber `Warning`, zero `Needs You` entry. Hard breach (`value > limit`) immediately flips to `blocking_fail` / `needs_triage` / `advisory` per `gate`. | Unit tests in `health.rs` and `flywheel_health.test.ts` covering `value == limit`, `85%` span, `value > limit`, and `baseline == null` across all 3 `HealthGateMode`s. |
| **3** | **Cron-only runtime suite & path-filtered static suite after unrelated promotions** | Cron-only suite (`schedule_cron = "0 */6 * * *"`, `trigger_paths = []`) stays `scheduled_ok` (`4h ago · next 2h`) across 20 promotions until `> 9h` old; path-filtered suite (`trigger_paths = ["clients/mobile/**"]`) stays `current` when only `packages/**` changes, and flips `stale` only if a `clients/mobile/**` promotion goes unchecked `> 5m`. | Unit tests on `freshness` computation for cron-only, path-only, hybrid, post-fix-promoted, never-run, disabled, and retired suites. |
| **4** | **KPI & triage count reconciliation across all endpoints and windows** | `queued == ready + dag_waiting + attention_blocked + stopped`; `landed_all_time + closed_no_change_all_time == total_done`; `triage_counts.pending` matches 1:1 across `/dashboard`, `/health` (health subset), and `/triage?status=pending` even past `FAST_NODES_CLAMP`, excluding future `Deferred` and `>= 2`-clean-run superseded `Pending` bindings; `Train` counts reflect active `<window>`. | Rust property/integration test seeding multi-window landings, 4 no-change resolutions, active/future/expired deferrals, clean-run supersession, and `> 500` bindings. |
| **5** | **Finding already accepted into an active fix task (or fix just promoted)** | Finding and suite show `Fixing -> task-<N>` (`Swarm Auto-Fixing`, removed from `Needs You`); when `task-<N>` promotes, debounced targeted suite re-run clears the finding and closes the binding with receipt. | Integration test: emit `gate = "triage"` finding -> `accept` -> assert `needs_you == 0` and `auto_fixing` links `task-<N>` -> promote `task-<N>` -> verify targeted re-run and clean status. |
| **6** | **Desktop (`1440x900`, `1280x800`) and Mobile (`320x568`, `375x812`, `390x844`, `430x932`) layout & touch parity** | Zero horizontal overflow (`scrollWidth <= clientWidth`), zero clipped/overlapping controls, `>= 44x44 px` coarse targets with `>= 8 px` gap, all actions reachable without hover or swipe-only gestures, Band 0–3 visible in first desktop frame, verdict + top `Needs You` + 2-row KPI grid visible on mobile, `< 100 ms` RAIL drawer/sheet open, dark + light contrast floor met. | Fail-closed headless Chrome CDP tests (`flywheel_cdp.test.ts`) across all 6 viewports and both themes, covering healthy (`K == 0`), mixed (`K == 3`), and incident (`K == 12`, blocking) states. |
| **7** | **Offline disconnect, outbox replay & `one-way` fail-closed gating** | Cached snapshot renders with `Offline · cached <age>` (no blank pane, no `Live` dot); `defer`/`reject`/`reopen` enqueue once with `Undo` and replay idempotently (surfacing `409` on concurrent revision change); `unpark`, `pause/kick`, `health/run`, `sync_dag_edges`, and `reset_breaker` are disabled and return `E_OFFLINE_ONE_WAY`. | Simulated transport offline/reconnect test verifying `0` live mutation requests offline, `E_OFFLINE_ONE_WAY` on `one-way`/`online_only`, idempotent `client_op_id` replay, and sign-out IDB wipe. |
| **8** | **Authorization, RBAC, untrusted input & mid-submit safe pause** | `agent:*`, untrusted callers, and non-owner device scopes receive `403` on all `POST /api/flywheel/*` and on any attempt to set/increment `body.unpark_epoch` or `body.unpark_by` via `PATCH /api/tasks/{id}`, agent task tools, or Store patch routes; non-admin users in `multi_user` receive `403` on fleet controls; HTML/script payloads in findings/titles render inert; `pause_train` during active submit/promote finishes the atomic commit/swap checkpoint without corrupting state. | Security + concurrency tests covering principal/scope/role matrix (including forged `agent:*` `unpark_epoch` rejection), XSS payload escaping, duplicate `client_op_id`, stale CAS `409`, and mid-batch `pause_train` checkpoint completion. |
| **9** | **Decoupled plugin composition (`packages/tasks` absent vs `packages/flywheel` absent)** | With `tasks` disabled, `/?view=flywheel` still performs full inline triage, unpark, train, and health workflows without broken routes; with `flywheel` disabled, nav slot and route omit cleanly and `Tasks` stays 100% functional; with both enabled, triaging on either page updates the other live via SSE. | Composition tests across `{flywheel only, tasks only, both}` + `tools/verify/doctor.sh --strict` zero sibling-import and `0 LOC` `core/`/`imp/` gates. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.2 Phased Implementation Milestones (`M1`–`M3`)

Each slice is small, single-concern, independently verifiable, and touches
**`0 LOC` in `core/` or `imp/`** (following the approved decisions in §5.3):

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Milestone | Scope (Disjoint Slices) | Exit Criteria & Verification |
|---|---|---|
| **`M1` — Truthful Data, Park/Retry Integrity & Honest Severity (P0)** | **`M1.1` Atomic unpark/retry:** `unpark_epoch` task/ledger reconciliation across `packages/swarm/src/task_dispatch.rs`, `clients/web/src/api_tasks.rs`, `clients/web/src/flywheel_index.rs`, and `packages/tasks/ui/` + itemized `parked_items[]` / `stopped_count`. **`M1.2` Canonical KPIs & triage parity:** `verdict`, `attention_items[]`, `auto_fixing[]`, `ready/dag_waiting/attention_blocked` queue split & non-DAG bottleneck rule, windowed `merge_train`, explicit `promoting_targets` vs `live_promoted_rev`, `landed_all_time` + `closed_no_change` + local `today`, optional `post_recovery_cycle`, unified un-clamped `triage_counts`, per-violation `resolution` linkage, and `>= 2`-clean-run auto-resolution of superseded `Pending` health bindings. **`M1.3` Honest severity & freshness:** decouple `ratchet_ok` from unratcheted findings, project gate-aware `display_status` (no red non-blocking suites, no 80%-proximity false warnings, `baseline_capped` separation), path-aware `last_relevant_rev` & cron-aware freshness, and debounced post-fix suite recheck. | Edge cases #1–#5 passing in Rust unit/integration suites; every dashboard/health/triage count reconciles algebraically; zero zombie-parked tasks after UI retry; `tools/verify/doctor.sh --strict` & `tools/verify/pre_push_audit.sh --fast` exit `0`. |
| **`M2` — Action-First Desktop Control Plane & Inline Controls (P0)** | **`M2.1` Control & triage endpoints:** `POST /api/flywheel/control` + `flywheel/control` RPC (`unpark_task`, `unpark_all`, `pause/resume_dispatch`, `reset_breaker`, `pause/resume/kick_train`, `sync_dag_edges` dry-run/apply, `archive_retired_suite`), `TriageAction::Reopen`, `POST /api/flywheel/health/findings`, `client_op_id` `run_reserved_op_sync`, CAS `409`, `ProofReceipt`, and updated `packages/flywheel/plugin.toml` `[[ui.blocks]]` + mirrored `[ui.capabilities]`. **`M2.2` Subtract & rebuild 4-band desktop view:** Band 0–4 layout, `needs_you` bottom-nav badge (`null` at `0`), KPI explain popovers, interactive lane pills, `Swarm Auto-Fixing` strip, compact 1-row-per-suite `Project Health` (deleting the multi-thousand-LOC inline expanded card wall and decoder legend), and lazy collapsed `Trends & Dwell`. **`M2.3` Right detail drawer, keyboard & search:** `<imp-drawer side="end">` for `triage`, `suite`, `lane`/`batch`, `task` (with mini-DAG & `Sync DAG Edges`), and `kpi`; `<imp-confirm-gate>` + `inline_double_tap` + `Undo` toasts; `j/k/Enter/Escape/r//` + `PageSearchSource`. | Edge cases #6 (desktop/tablet), #8, and #9 passing; net LOC reduction in `packages/flywheel/ui/`; `< 100 ms` RAIL transitions and `<= 10 ms` p95 warm `/dashboard` & `/health`; zero cross-plugin imports; `@imp/core` and `state.js` gzip caps untouched. |
| **`M3` — Mobile-First Flow, Offline Continuity & Glanceable Block (P1)** | **`M3.1` Thumb-first mobile UX:** sticky verdict/window header, top `Needs You` action cards (`>= 44 px` CTAs + swipe-to-snooze with `Undo`), 2-row (3+2) zero-overflow pipeline grid with visible sub-text, stacked compact suite rows, `<imp-sheet>` bottom-sheet detail & lane controls, and safe-area/bottom-bar clearance. **`M3.2` Offline & stale clarity:** `imp-ui-v2` IDB read-through snapshot cache, connection/staleness banner, causal `OutboxAction` queueing for `defer`/`reject`/`reopen` (promoting `imp.module@1` to `offline = "interactive"`), fail-closed `E_OFFLINE_ONE_WAY` gating, and sign-out purge. **`M3.3` Companion & glanceable parity:** foreground SSE/ETag resume verification in `clients/mobile/` Zone B, deep-link opening for `?view=flywheel&focus=...`, and second `imp.view@1` glanceable summary representation (`display_modes = ["inline", "glance"]`, `size_slots = ["sm", "md"]`, `offline = "snapshot"`, `redact_locked`) for inline chat and mobile PWA/native widget decks ([`blocks.md`](blocks.md) §6.3). | Edge cases #6 (all 4 mobile viewports, dark + light) and #7 passing in Chrome CDP + `clients/mobile/scripts/sync_web.sh --check` + mobile test suite; zero horizontal overflow at `320..430 px`; offline cold reload `<= 100 ms` with `0` `one-way` leaks. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

### 5.3 Approved Decisions (`OD-1`–`OD-8`)

All eight design decisions (`OD-1`–`OD-8`) were approved by the project owner on
2026-12-23 with their recommended default `(a)` locked for the `M1`–`M3`
implementation milestones.

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| ID | Decision | Options Considered | Resolution |
|---|---|---|---|
| **`OD-1`** | **Where human triage actions live (`/?view=flywheel` vs `/?view=tasks`)** | *(a)* Inline `Create Task / Snooze / Dismiss` directly on `/?view=flywheel` **and** mirrored in `Tasks -> Needs You` over the same `POST /api/flywheel/triage/{id}` contract; *(b)* link-only handoff from `Flywheel` to `Tasks` (breaks standalone `flywheel` when `tasks` is absent and forces a page hop); *(c)* `Flywheel`-only (removes health/intake triage from `Tasks`). | **Approved (default `(a)`)** — act directly where you see the issue, stay 100% synced with `Tasks` via SSE, and keep standalone `packages/flywheel` complete. |
| **`OD-2`** | **Monotonic ratchet goal-proximity (`ratchet_warn_pct = 80%`) treatment** | *(a)* Keep suite `Passing` whenever `ratchet_ok == true` and zero net-new findings exist, showing quiet `K toward goal` text and progress bars inside the drawer; *(b)* keep suite-level amber `Warning` at `>= 80%` span (causes permanent warnings right after tightening ratchets); *(c)* warn only when a metric *moved closer* to its limit since the prior run. | **Approved (default `(a)`)** (plus a subtle delta indicator in the drawer when a metric moved closer to its ceiling) — tightening a ratchet is rewarded with green; actual limit breaches turn amber/red immediately. |
| **`OD-3`** | **Bottom-navigation `flywheel` badge semantics** | *(a)* `needs_you_count` only (`danger` when blocking, `warn` when action needed, **hidden at `0`**); *(b)* keep `active_wip` count; *(c)* dot-only when `needs_you > 0`, no number. | **Approved (default `(a)`)** — badge means *"Flywheel needs you (K)"*, never background WIP noise. |
| **`OD-4`** | **`today` day boundary & post-incident latency lens** | *(a)* Anchor human-facing `today` to the viewer's local midnight (keeping machine timestamps and default API fallback in UTC) and show `Since last recovery` alongside rolling `24h` Cycle/Efficiency when a stall resolved in-window; *(b)* keep UTC midnight everywhere, labeled `today (UTC)`, rolling window only. | **Approved (default `(a)`)** — matches how operators read "today" and immediately distinguishes an active slowdown from an already-fixed overnight stall without hiding the true 24h p90. |
| **`OD-5`** | **Auto-resolving untriaged `Pending` health triage bindings** | *(a)* Auto-resolve untriaged `Pending` (and expired `Deferred`) health bindings after `>= 2` consecutive clean executed runs of their suite with an audit receipt (never touching active `Accepted` tasks or explicit `Rejected` dismissals); *(b)* keep all `Pending` bindings open until manually dismissed. | **Approved (default `(a)`)** — extends §7.3 fixed-point hysteresis to `Pending` health proposals so transient timeouts or already-fixed issues never leave ghost action items. |
| **`OD-6`** | **Default state of `Trends & Dwell` charts and tables** | *(a)* Collapsed by default on both Desktop and Mobile (1-click expand persisted per user + `&section=trends` deep link); *(b)* expanded on Desktop (`>= 1200 px`), collapsed on Mobile (`< 768 px`). | **Approved (default `(a)`)** — keeps Desktop and Mobile calm, fast, and single-screen; operators who keep Flywheel open as a wallboard toggle it open once and their preference persists. |
| **`OD-7`** | **Fleet-control `DoorClass` & multi-user authority** | *(a)* Verified `human:*` owner/roster-admin + `DeviceScope::Owner`; single `Unpark & Retry`, `Pause`/`Resume`, and normal `Kick` are `two-way` with `Undo`, while `Reset Breaker`, `Override Culprit`, `Unpark All (> 3)`, `Sync DAG Edges (apply)`, and external dispatch are `one-way` via `<imp-confirm-gate>`; *(b)* require `one-way` confirmation on every `Pause` and single `Unpark` as well. | **Approved (default `(a)`)** — fast 1-tap recovery for reversible everyday actions (`Undo` included), strict `350 ms` confirmation previews for high-blast-radius or override actions, fail-closed `E_OFFLINE_ONE_WAY` offline. |
| **`OD-8`** | **Automatic health suite recheck after linked fix promotion** | *(a)* Auto-run the owning `suite_id` (debounced `60s`, bounded concurrency) whenever a task spawned from that suite's triage binding promotes, plus manual 1-click `Run`; *(b)* wait for the next scheduled cron / path trigger unless the operator clicks `Run`. | **Approved (default `(a)`)** — closes the fix-to-green feedback loop in ~1 minute instead of leaving stale findings visible for up to 6 hours. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

*(Operational maintenance defaults carried forward from the initial playbook for
§6–§7: keep shared audit schemas and verifiers in OSS with deployment-specific
timers/runners in downstream adapters; default automated remediation to `read` +
triage-gated creation; measure `<= 100 ms` RAIL over main-thread + first-paint
`rAF` `p95`; refresh demo snapshots via read-only `VACUUM INTO` with strict
credential/token scrubbing; and run holistic sweeps on a 6-hourly / path-delta
cadence.)*

--------------------------------------------------------------------------------

## 6. Landed Operational Foundation: Self-Hosting Tiers, Demo Pillars & Sinks

The control plane in Sections 1–5 sits atop five continuous-maintenance
invariants: (1) realistic isolated staging backed by scrubbed live-scale
snapshots, (2) two-tier fast deterministic + periodic holistic audits, (3) one
canonical source of truth in `specs/` and `tools/verify/`, (4) fixed-point
convergence (zero new tickets on an unchanged codebase and store), and (5)
strict Concentric Trust Ring and domain-free `Store` separation.

### 6.1 The Five Maintenance Pillars

#### Pillar 1 — Isolated Demo Server Lifecycle

The demo instance runs as a strictly isolated sibling service (separate port,
state directory, config, and binary staging root) synced automatically from a
clean checkout at `HEAD`:

-   **Clean Build & Atomic Staging**: Sync clean workspace to latest `HEAD`,
    compile frontend bundles (`clients/web/scripts/build_frontend.sh`) before release
    binary builds, stage updated binaries and plugin bundles with
    rollback-on-failure, and commit the synced-revision marker **only** after
    `/readyz` returns `ok` with a fresh `boot_id`.
-   **Lock Serialization**: Serialize service restarts and binary swaps against
    active browser audits via a shared lock file so audits never race
    half-swapped assets or emit spurious `502`/disconnect errors.
-   **Self-Reexec Safety**: When the sync runner updates its own binary,
    atomically stage the new binary and re-exec pinned to the target revision so
    the new staging logic completes the rollout cleanly.

#### Pillar 2 — Periodic Online-Safe Live-Store Snapshotting

Auditing a tiny synthetic store masks `O(N)` DOM reflows, large state payloads,
and real SQLite query latencies. Refreshing the demo store from a live primary
store enforces three boundaries:

-   **Zero Contention on Live Store**: Open the primary store strictly read-only
    (`SQLITE_OPEN_READ_ONLY`, never touching live `.sock`, `.pid`, `.token`, or
    `.lock` files) and materialize a consistent point-in-time copy via SQLite
    `VACUUM INTO` into a staging path.
-   **Scrubbing & Demo Overlay Preservation**: Inside the staging DB (never the
    live DB), strip auth tokens, credentials, and private config secrets;
    preserve realistic node/edge/event/telemetry/trace scale; and re-apply
    demo-specific fixture overlays before atomically swapping the demo DB and
    restarting the demo server cleanly.
-   **Store Boundary Discipline**: Snapshot and scrub tooling lives outside
    `state/store/` (treating `Store` purely as a domain-free SQLite/file
    substrate); plugin-owned sibling tables follow the same read-only snapshot +
    scrub contract.

#### Pillar 3 — Two-Tier Programmatic + Agentic Audits

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Domain | Tier A: Frequent / Deterministic | Tier B: Periodic / Holistic + Agentic |
|---|---|---|
| **Runtime UI & Store** *(after demo sync / snapshot)* | **DOM, CDP, Network & API Truth**: Cold load, `api_truth_consistency`, console/HTTP `>= 400`, SSE health, CLS (`<= 0.02`), idle mutation churn, contrast floor, clipped labels, overlapping controls, wrapped toolbars, zero horizontal overflow, stuck spinners, plus UI transitions measured against `<= 100 ms` RAIL response and `<= 16.7 ms` (60 fps) frame pacing (excluding harness settle sleeps). | **Multimodal Visual & Walkthrough Audit**: Inspect captured desktop (`dark`/`light`, `1440x900` & `1280x800`), tablet, mobile (`375x812`–`430x932`), and drawer/sheet screenshots and walkthrough captures for layout clarity, unpopulated states, and visible errors, with strict filename grounding and deterministic-first suppression. |
| **Code & Coordination Health** *(path + cron cadence)* | **Per-Component & Coordination Sweeps** (`core/`, `imp/`, `packages/*`, `clients/web/*`, `clients/mobile/`, `coordination-axioms`, `runtime-efficiency`): Intra-crate duplication, oversized modules, `#[allow(dead_code)]` / `#[allow(clippy::...)]`, `tools/verify/doctor.sh --strict` boundary caps, pre-commit hook budgets, typed Store/DAG edge hygiene, prompt/skill budgets, and zero-LLM token/cache/landing efficiency. | **Whole-System Sweeps** *(periodic, lower frequency)*: Cross-crate coupling, Concentric Trust Ring inward-only DAG ([`concentric-trust-rings.md`](concentric-trust-rings.md)), single composition root parity, `state/store/` domain-freedom, capability-vs-policy separation, monotonic `tools/verify/arch_ratchet.toml` ceilings, and OSS purity (`tools/verify/pre_push_audit.sh`). |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

#### Pillar 4 — Canonical Style & Evaluation Skill Grounding

Vision audit prompts, deterministic check thresholds, and health suites consume
or verify parity directly against [`visual-style.md`](visual-style.md),
[`code-style.md`](code-style.md),
`packages/flywheel/skills/flywheel/references/ui-architecture.md`,
`skills/review/`, `skills/references/principles/`, and
[`concentric-trust-rings.md`](concentric-trust-rings.md) — zero duplicated,
drifting rubrics in side scripts.

#### Pillar 5 — Fixed-Point Convergence & Anti-Churn Invariants

1.  **Disturbance-Triggered Re-Evaluation**: Record
    `(code_revision, store_snapshot_hash, style_spec_hash, check_registry_hash)`
    per run; skip redundant heavy sweeps when no input moved (matching §2.3's
    path-aware freshness).
2.  **Canonical Deduplication & Severity Normalization**: Key findings by stable
    `(check_id, category, surface, viewport)` or
    `(rule_id, crate, symbol_or_file)` signatures, normalize severity jitter,
    and reconcile against open `flywheel_binding` and task ledgers before
    filing.
3.  **Deterministic-First Suppression & Transient Carry-Forward**: Suppress
    agentic vision findings already covered by an enabled deterministic rule;
    carry forward prior state on transient LLM/network batch failures rather
    than falsely closing and re-paging.
4.  **Noise-Resistant Timing Gates**: Separate main-thread + first-paint `rAF`
    work from harness waits and require multi-sample (`p50`/`p95`) or
    consecutive-run confirmation on jitter-sensitive thresholds.

### 6.2 Sink Routing, Self-Hosting Tier Guardrails & Watchdog

Audit logic stays decoupled from board transport behind a portable
`MaintenanceSink`:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Mode | Card Mutation & Triage Authority | Dispatch & Anti-Collision Mechanism |
|---|---|---|
| **External Board / Coordinator Sink** *(auditor lacks direct task mutation)* | Persists local hysteresis/cooldown state (`card_request_cooldown_secs = 3600` per dedup key + revision) and emits structured `[card-request]` and `[close-request]` digests to `@lead`. | `@lead` applies §7.1 triage, enforces §7.2 slicing, sequences overlapping file locks (`blocked` with typed `depends_on`), and closes cards once `[close-request]` clears. |
| **Native Impromptu Store/UI Sink** *(local `Store`, `flywheel_binding`, `/api/flywheel/*`, `/api/feedback`)* | Emits fingerprinted `flywheel_binding` triage items (or auto-accepted bindings / direct `task` nodes when `TriageMode::Auto` is explicitly configured for trusted sources, subject to the guarded `kind = "self"` risk gate and cap in §7.5) with zero external dependencies. | `packages/swarm/` (`TaskDispatcher`, `PathLocks`, `ActorBridge`, `WakeRouter`, `ReviewGate`, role pools) + `packages/tasks/` (`TaskDag`) + `packages/flywheel/` (`LandingGate`, `MergeTrainCoordinator`, `PromoteTrain`, `WorkspaceCleaner`) execute, verify, land, promote, and clean up. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

#### Self-Hosting Tier Guardrails (`dev` -> `daily driver` -> `deployed`)

Paired with [`self-hosting-tiers.md`](self-hosting-tiers.md):

-   **Parallel Ephemeral Pre-Review Workers (`--bind 127.0.0.1 --port 0`)**:
    Pre-review workers verify changes and capture screenshots/video against
    isolated per-worker ephemeral UI instances (fresh temporary config, SQLite
    store, and log directory, unconditionally reaped on exit;
    `impromptu-flywheel ui-fast`) rather than restarting or queueing on shared
    `:7701`. Ephemeral runs never write `dev_verified.json` or acquire
    `.dev_deploy.lock`.
-   **Isolated Staging & Promotion (`:7701` / promoter layout)**: Shared `:7701`
    and `PromoterStagingLayout` (`<state_dir>/promoter/` containing `bin/`,
    `ui-assets/`, `dev_verified.json`, and `.promoter_deploy.lock`) are reserved
    strictly for post-submit canary/promote (`PromoteTrain` / `TaskDispatcher`),
    isolated demo sync/audit over read-only `VACUUM INTO` scrubbed snapshots,
    and explicit operator `--deploy-dev` — serialized by target-scoped `flock`
    and never corrupting `dev` (`:7702+`) or `daily driver` LKG installs
    (`:7700`). Tiered promotion (`docs_only`, `ui_assets_only`, `full_binary`)
    validates `effective_min_binary_rev` so docs/UI promotions skip unnecessary
    binary rebuilds without weakening binary provenance.
-   **LKG & Health-Gated Upgrades**: Binary/asset swaps validate `--help`,
    `--build-info`, and `/readyz` before cutover, maintain SHA-256-verified
    `.lkg/` and `.lkg.prev/` snapshots, and auto-roll back on failed probes so
    Impromptu always stays bootable to fix Impromptu.
-   **Detached-Restart Verification & Drift Clamping**: When a binary
    `promote_main_cmd` schedules a detached self-restart returning JSON
    `restart_pending: true` while `[flywheel.promotion].serving_rev_cmd` is
    configured, `PromoteTrain` persists `PromoteTrainState.pending_restart`
    without advancing `last_promoted_rev` / `last_promoted_binary_rev`, emitting
    `task.promoted`, or closing tasks `status:done`. Before auto-closing
    `submitted_cl <= last_promoted_rev` tasks on subsequent ticks,
    `PromoteTrain` probes `serving_rev_cmd`
    (`{ ready, serving_rev, boot_id?, rolled_back?, rollback_reason? }`):
    staying pending while `!ready` or `boot_id == pre_restart_boot_id` within
    the bounded restart timeout (`clamp(canary_timeout_secs, 180s, 600s)`),
    committing the batch only once `ready && !rolled_back` with a new `boot_id`
    (when pinned) and `serving_rev >= target_rev`, and on explicit rollback,
    regressed `serving_rev < target_rev` on a new boot, or timeout clearing
    `pending_restart`, leaving tasks `status:approved`, recording `target_rev`
    in `failed_revs`, holding behind `blocked_culprit_cl`, and emitting a
    rollback trace plus deduplicated `role:lead` alert. When `pending_restart`
    is `None`, a per-boot cached/throttled `serving_rev_cmd` check reconciles
    both directions before task closeout and cooldown checks: it clamps
    `last_promoted_binary_rev` and `last_promoted_rev` (plus trace + deduped
    `role:lead` alert) whenever `ready && 0 < serving_rev <
    last_promoted_binary_rev`, and advances `last_promoted_binary_rev` and
    `last_promoted_rev = max(last_promoted_rev, serving_rev)` (clearing any
    superseded culprit/failures and emitting a `serving_rev_advanced` trace)
    whenever `ready && !rolled_back && serving_rev > last_promoted_binary_rev`
    so externally promoted batches close immediately without redundant rebuilds
    or cooldown waits, while preserving docs/UI fast-path leads where
    `last_promoted_rev > serving_rev >= last_promoted_binary_rev` and failing
    closed on malformed, rolled-back, or unstamped probe output.
-   **External Supervisor Watchdog**: An out-of-tree watchdog monitors `:7700`
    task progress/SLAs (ignoring transient `< 90 s` promotion restarts), `:7701`
    feedback/audit reopenings, and `.lkg` rollback events; on repeated rollbacks
    or stall breaches, it sets `STATE_TASK_DISPATCH_PAUSE` (`paused: true`,
    surfaced immediately in Band 1 `Needs You` with reason and `[Resume]` /
    `[Reset Breaker]` per §3.1) and escalates for remediation.

--------------------------------------------------------------------------------

## 7. Operational Triage, Carding Hygiene, Hysteresis & Trust Rings

### 7.1 Triage Outcomes & Batching Discipline

Every maintenance and intake cycle classifies each finding into one of four
outcomes: (1) **Promote** (uncarded reproduced `P0`/`P1` defects, architecture
or hygiene breaches, API-truth/CLS/RAIL regressions, actionable user feedback,
verified cross-crate duplication, and bounded `P2` UI polish — batched by
`(domain, component)` at `<= 15` fingerprints/card, ordered by `P0` -> active
regressions -> user feedback -> fingerprint count -> `batch_key`, capped at
default `8` open auto-cards and `4` new cards/run); (2) **Deduplicate / Attach**
(matching open `[audit-key:<fp>]` or `flywheel_binding` — attach proof, never
open a duplicate); (3) **Calibrate Detector / Carry Forward** (fix
false-positive checks or carry forward across transient batch failures without
false closure); and (4) **Defer / Suppress** (superseded pre-fix items awaiting
`>= 2` clean runs, covered by an active in-flight card, or explicitly
snoozed/dismissed via §3.1).

### 7.2 Carding & Architectural Hygiene Gate

Every promoted task (whether accepted from `/?view=flywheel`, created by a
native sink, or triaged by `@lead`) enforces
`packages/flywheel/skills/flywheel/SKILL.md`, [`code-style.md`](code-style.md),
and [`visual-style.md`](visual-style.md): (1) single-concern disjoint file
slices serialized via typed `depends_on` edges (never prose-only `parked_reason`
task references); (2) protected `core/` and `imp/` untouched without explicit
owner approval, `state/store/` domain-free, and zero sibling plugin imports
or
custom rule/guard frameworks; (3) bare domain-noun `Plugin` names, subtraction
of replaced legacy code, and zero `#[allow(dead_code)]`,
`#[allow(clippy::...)]`, `todo!()`, `Mock*` in `src/`, or silent
`.unwrap_or_default()` on config parses; and (4) explicit edge cases, behavioral
regression tests, 100% OSS purity, and green `tools/verify/doctor.sh --strict`,
scaled `tools/verify/compile.sh` + `tools/verify/test.sh` (fail-closed Chrome
CDP for
UI diffs), and `tools/verify/pre_push_audit.sh`.

### 7.3 Canonical Fingerprints, `>= 2`-Clean-Run Hysteresis & Feedback Closure

-   **Canonical `[audit-key:...]` namespaces**: `perf:<transition_id>` and
    `frame-pacing:<transition_id>` (normalizing legacy `[perf-key:...]`);
    `ui:<check_id>|<surface>|<viewport>` (collapsing theme variants);
    `vision:<category>|<surface>|<viewport>` (suppressed when covered by a
    deterministic UI rule); `ch:<check_id>|<surface>`;
    `health:<suite_id>/<rule_id>` (per-violation SHA-256 fingerprint inside
    grouped `flywheel_binding`s); and `user-feedback:<id>` (re-mapping
    auditor-origin feedback items to their embedded audit key).
-   **Slice-aware `>= 2`-clean-run hysteresis**: Reset
    `consecutive_clean_runs = 0` on every active sighting; increment **only**
    when the fingerprint is absent **and** its owning check slice executed and
    succeeded in that run (excluding failed/skipped slices and unprobed live
    endpoints); require `consecutive_clean_runs >= 2` before clearing a
    fingerprint, auto-closing a card, or auto-resolving an untriaged `Pending`
    health binding (§2.4, `OD-5`).
-   **Partial clearance & fail-closed `/api/feedback` reconciliation**:
    Multi-key cards record partial clearance in place and remain open until
    every key reaches `>= 2` clean runs. Before closing, probe active
    `/api/feedback` (`status=open,triaged`) fail-closed, resolve linked feedback
    items first with run/revision receipt, and only then transition the card to
    `done` (aborting closure if any feedback update fails). User-origin feedback
    closes only after its bound task clears or a human explicitly resolves it.

### 7.4 Concentric Trust Rings Placement

Under [`concentric-trust-rings.md`](concentric-trust-rings.md), maintenance and
control-plane execution lives strictly outside `Ring 0` (`core/`, `imp/`) and
`Ring 1` substrate plugins: automated runners operate at `Ring 3a` (Operator
Ops) or out-of-process (`impromptu-flywheel`) over `core::rpc` v1; rendered DOM,
screenshots, external PR/issue text, and `Ring 3b` repo-local files are treated
as untrusted data (validated, grounded to real inputs, and clamped to
`DoorClass::Read` when tainted per [`blocks.md`](blocks.md) §6.1); reversible
triage and single-item operations remain human-gated `TwoWay` with `Undo`; and
high-blast-radius overrides, DAG rewrites, and external-repo mutations require
explicit verified-human `OneWay` confirmation (§3.1).

### 7.5 Source-Only Intake, `[[stack]]` Layer Merge & Owner Feedback

-   **Strict source-only intake**: Flywheel MUST NOT emit tasks or
    `flywheel_binding` triage items unless ingested through an enabled
    `[[plugins.flywheel.sources]]` entry routed to a configured
    `[[plugins.flywheel.executors]]` entry (`impromptu`, `command`, or
    `external`), scoped to `scope_channels`, `scope_repos`, and `scope_tags`.
    Automated health-suite finding intake and recurring `shift_left` proposals
    (`shift_left.enabled = false` by default; enabled when omitted alongside an
    active `self` source, or set `false` to opt out) require an opt-in
    `kind = "self"` source (absent by default; `triage = "manual"` by default,
    or guarded `triage = "auto"` below; `trusted_owners` is rejected).
    Without an enabled `self` source, health suites still run, persist
    snapshots, enforce `gate = "blocking"`, and support explicit
    human-initiated finding fix/triage while emitting `0` unsolicited items.
-   **Guarded low-risk `triage = "auto"` for `kind = "self"`**
    (`packages/flywheel/src/triage_reconcile.rs`, `health.rs`, `shift_left.rs`,
    `pipeline.rs`, `triage_context.rs`, `executor.rs`): reuses existing
    `TriageModeKind::Auto` with `0` new config keys; the OSS default stays
    `triage = "manual"`, and `verify_human_triage_caller`, `LandingGate`,
    scoped execution, `1/1` review, and `MergeTrain`/`PromoteTrain` gates stay
    unchanged.
    -   *Fail-closed risk gate (`classify_self_auto_triage_risk`):* only
        `health:*` and `shift_left` sources with `item_kind` in
        `health_finding` or `shift_left_ratchet` are eligible. An item stays
        `Pending` with a concise `metadata.auto_triage_hold_reason` (appended as
        `Held for human review: <reason>.` to `TriageContext.caveat` while
        `Pending` for `health_finding` and `shift_left_ratchet`) when: the
        source is non-`self` or `item_kind` is anything else;
        `!trusted_author`; the executor does not resolve to an enabled local
        `impromptu` executor (`is_local_impromptu_executor`); it hits a blocking
        gate (`metadata.blocks_landing == true`,
        `metadata.triage_context.blocks_landing == true`,
        `metadata.gate == "blocking"`, `gate:blocking` label, or suite
        configured with `gate = "blocking"`); it is a metric ratchet breach
        (`:ratchet:` in `source_item_id`, `:ratchet` suffix on `dedup_key`,
        `metadata` `gate_id`/`rule_id` of `RATCHET` or `SEM-RATCHET`,
        `metadata.fingerprint` starting with `ratchet:`,
        `metadata.ratchet_breach == true`, `metadata`
        `kind`/`item_kind`/`event_kind == "ratchet_breach"`, or
        `gate:ratchet`/`gate:sem-ratchet`/`ratchet_breach`/`ratchet-breach`
        label); it is a `safety` defect (case-insensitive
        `metadata.defect_class == "safety"`,
        `metadata.fingerprint == "defect:safety"`, or
        `defect-class:safety`/`defect:safety` label); or any non-empty
        `file_scopes` entry or `metadata.path` (normalizing backslashes to `/`,
        dropping `.` segments, lowercasing) contains `..` traversal, reduces to
        a broad root scope (e.g. `.` or `/`), has first segment `*` or `**`,
        targets protected root `core/` or `imp/` (first segment `core` or
        `imp`), has any `*_ratchet.toml` segment (including before `:`), or
        matches `clients/web/tests/invariants*`. Low-risk `health_finding` items
        (including synthetic probe scopes such as `ui:*` and `store.db:*`) and
        non-safety `shift_left_ratchet` items (including
        `tools/verify/doctor.sh`,
        `tools/eval/`, and nested paths such as `clients/web/core/*`) classify as
        `LowRisk`.
    -   *Idempotent untouched-backlog promotion:* in
        `FlywheelPipeline::sync_once` before Phase B dispatch, when
        `active_self_source()` has `triage = "auto"` and the caller is
        privileged (`store` or `human:*`; never `agent:*`),
        `promote_untouched_self_auto_triage_bindings` CAS-promotes untouched
        low-risk `Pending` `self` bindings (`re_triage_reason: None`,
        `prior_revision: None`, empty `triage_audit`, `execution_id: None`,
        non-terminal `execution_phase`) to `Accepted`
        (`accepted_by = "policy:auto"`, `execution_phase = Queued`, clamped
        priority, clearing any prior `metadata.auto_triage_hold_reason`, and
        emitting `trace.flywheel_triage` with `action: "auto_accept"`), moving
        them from `Needs You` into `Auto-Fixing`. Held untouched bindings stay
        `Pending` with `metadata.auto_triage_hold_reason` stamped idempotently.
        `Deferred`, `Rejected`, `Pending` with `re_triage_reason` (such as
        `defer_expired` or `revision_changed`) or `prior_revision`,
        human-reopened (non-empty `triage_audit`), already-dispatched,
        terminal, and non-`self` bindings are left untouched.
    -   *Priority floor & concurrency cap:* `policy:auto` `self` bindings and
        tasks clamp priority to `3..=4` (`P3`–`P4`,
        `AUTO_SELF_TASK_MIN_PRIORITY = 3`, `clamp_auto_self_priority`).
        Concurrent active dispatched `policy:auto` `self` tasks (non-empty
        `execution_id` and non-terminal `execution_phase`; `shift_left` also
        skips bindings whose linked task node is no longer open) are capped at
        `MAX_ACTIVE_AUTO_SELF_TASKS = 3` across both `sync_once` Phase B and
        `shift_left` emission. Phase B cancels rejected bindings and polls
        active executions first (Pass 1) so freed slots count immediately, then
        dispatches in deterministic
        `(effective_priority, created_at_ms, binding_id)` order (Pass 2),
        leaving excess `policy:auto` `self` bindings `Accepted` with
        `execution_id = None` and `execution_phase = Queued` until a slot
        opens. Human-accepted bindings are never throttled by this cap and keep
        their requested `P0`–`P4` priority.
    -   *Evaluate-first `health_finding` dispatch & no re-dispatch loop:*
        `ImpromptuExecutor::dispatch` formats `health_finding` tasks via
        `build_health_finding_dispatch_copy` (`TriageContext.headline` title,
        structured check/rule, `why_it_matters`, `summary`, observed findings,
        `detail`, `recommendation`, `caveat`, and trusted `related_task_ids`,
        preserving `binding_id`, `accepted_revision`, and `file_scopes`) with 3
        evaluate-first acceptance criteria (`health_finding_task_acceptance`):
        verify the finding is real, still reproducible, and worth fixing; close
        stale, already-fixed, duplicate, or unwarranted findings with
        `resolution="no_code"`, `"already_shipped"`, or `"duplicate"` and
        concrete evidence; and escalate via `task_decide` instead of editing if
        fixing requires `core/`, `imp/`, `*_ratchet.toml` baselines,
        `clients/web/tests/invariants*`, or a high-risk trade-off (otherwise ship the
        smallest verified fix and passing tests). Auto-emitted `shift_left`
        tasks likewise use `build_shift_left_dispatch_copy` and the `P3`–`P4`
        clamp. Closing a `health_finding` task on an `Accepted` binding (e.g.
        `no_code`, `already_shipped`, or `duplicate`) does not reopen or
        re-dispatch the same occurrence on later runs; a fresh `occ-(N+1)`
        binding is emitted only after the finding clears and later returns.
-   **Shift-left triage decision context**: `shift_left_ratchet` bindings
    project bounded, zero-LLM/zero-I/O `TriageContext` fields (`headline`,
    `summary`, `findings`, `why_it_matters`, `recommendation`, `caveat`, and
    optional `downsides`) across all review defect classes, signal kinds, and
    canary-rollback subtypes, dropping raw `Audit key`/`Signal`/`Sample
    reviews`/`Actors` lines from `detail`. `ShiftLeftOccurrence` carries an
    optional bounded `summary`, and referenced `review`/`task` nodes hydrate at
    emit time and in one bounded `StoreRead::Snapshot` (`<= 64` reads) at read
    time without changing `revision_fingerprint` — gated on `trusted_author`,
    `validate_id`, non-deleted status, required `review`/`task` tag, matching
    `imp::flywheel` channel, and absence of restricted visibility markers, with
    secrets, URI passwords, `[AGENTS.md: ...]` watermarks, and internal
    `node-*`/`fw-thread-*` pointer clutter stripped. Both the Tasks triage card
    and the Flywheel triage drawer render Problem/Findings, Proposed guard, and
    Downsides & trade-offs (falling back to plain `body`/`body_preview` when
    `context` is absent, and escaping untrusted text), and Flywheel Band 1
    `Needs You` cards surface the enriched `headline`, `Why:`, `Fix:`, and
    `Trade-off:` summary (§3.4, §4.2). Emitted and
    `ImpromptuExecutor`-dispatched shift-left tasks instruct workers to verify
    a shared mechanical root cause first and allow closing with
    `resolution="no_code"` or `resolution="already_shipped"` instead of forcing
    a `tools/verify/doctor.sh` guard.
-   **ID-keyed `[[stack]]` merge & provenance**: `sources` and `executors`
    merge bottom-to-top across ordered `[[stack]]` `<layer>/config.toml` and
    root `config.toml` layers by normalized `id`, leaf-merging matching entries,
    honoring `enabled = false` tombstones, rejecting intra-layer duplicate
    `id`s and dangling `source.executor` references, and projecting effective
    `kind`, `triage`, `executor`, `enabled`, `stack_layer`, and
    `shadowed_layers`.
-   **Owner-scoped `store_channel` feedback**: Stock OSS setup uses generic
    `feedback` (`store_channel`, `triage = "trusted_owners"`) -> `impromptu`
    with `0` GitHub or `self` sources, auto-accepting the authenticated local
    owner (`human:owner` and configured/session owner principal) while holding
    other-human, agent, `store`, and external items fail-closed.
