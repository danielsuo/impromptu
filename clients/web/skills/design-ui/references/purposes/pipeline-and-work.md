# Purpose Blueprint: Pipelines, Work Queues & DAGs

Use this blueprint for task trackers, kanban boards, delivery pipelines,
dependency DAGs, and multi-stage execution queues.

-   **5-second question:** *"Where is work flowing, what is stuck, and why?"*
-   **Primary action:** Filter to a stuck stage or open a single work item in
    the canonical detail drawer to inspect its blocker and act.
-   **Core invariant:** One classifier, one leaf-count denominator, 1:1 parity
    between the summary strip and the rows below it, and **one** shared detail
    drawer across the entire app.

## 1. Single Leaf-Count Denominator & 1:1 Phase Parity

Most confusing pipeline views fail because the header, stage chevrons, tabs,
and table count slightly different subsets of the same Store graph.

-   **One count function everywhere:** Compute nav badge, stage-chevron counts,
    phase tab counts, progress bars, and table row counts from a single shared
    classifier and snapshot. Clicking any count `N` must display those exact
    `N` rows (or explicitly state `latest N loaded` / `showing N of M` when
    bounded by pagination).
-   **Leaf vs. container explicit:** Never silently add parent outcome
    containers (epics/goals/groups) into leaf-task totals, which double-counts
    work. Default pipeline progress and stage denominators to **leaf tasks**
    (for example, `2/11 done` across a container's leaves, using
    `leaf_done / leaf_total`), and label container counts separately whenever
    both appear (e.g., `3 outcomes · 14 tasks`).
-   **1:1 stage parity:** If the pipeline chevron strip shows `K` stages, the
    phase `<imp-tabs>` and row list/table below expose `All` plus those exact
    same `K` stages in the same order with identical names. Never place 5 stage
    chevrons above 4 differently named table buckets.
-   **Verify `Σ(stages) == All`:** Every item belongs to exactly one mutually
    exclusive stage. Never map `cancelled` items into `todo`, and never hide
    excluded buckets without labeling the exclusion (e.g., `Archived` or
    `Cancelled` collapsed/filtered).
-   **Color only problems:** Keep nominal stage chevrons on calm neutral
    surfaces (`--imp-surface-1`, `--imp-surface-2`, `--imp-border`). Tint a
    chevron with `--imp-warn` or `--imp-danger` only when that stage holds a
    human-actionable problem — never assign a decorative rainbow per stage.

## 2. Honest 4-State Holds vs. Failures

Never lump every non-running item into one scary *"blocked"* or *"parked after
repeated failures"* bucket, and never show contradictory pairs such as
`Blocked` alongside `Readiness: Ready`. Use the orthogonal 4-state hold
taxonomy (plus `cancelled` and `auto_handling` where applicable):

| State | Meaning | `<imp-badge dot>` Tone | Copy & Recovery Rule |
| --- | --- | --- | --- |
| `waiting_on_dep` | Blocked on an upstream prerequisite task | `neutral` | Name the blocking prerequisite(s) as clickable links. Not a failure; no `Retry` CTA. |
| `held_external` | Intentionally waiting on an external event, review, or gate | `neutral` or `info` | State *what* external hold applies and since when. Never call it *"parked after repeated failures"*; keep guarded against accidental bulk unpark/requeue. |
| `awaiting_decision` | Waiting on human judgment via a canonical decision packet | `warn` | Link to or embed the canonical `<imp-decision-card>`. Do not clone a second triage queue or invent canned options. |
| `failed_parked` | Halted after real execution/check failure(s) | `danger` | Show the actual failure tail (exit code + failing line, untruncated) and explicit `Retry` or `Resume` / `Requeue`. |
| `auto_handling` *(active)* | Automation is genuinely executing a linked task | `info` | Requires a real, non-null linked `execution_id`; never claim *"Auto-Fixing"* for an unlinked or queued item. |
| `cancelled` *(terminal)* | Explicitly aborted | `neutral` | Keep distinct from `todo` and `done`; exclude from active denominators. |

-   **Do not repeat the phase name:** Inside the `Blocked` tab or group, show
    the specific hold sub-state badge (e.g., `External hold`, `Needs decision`,
    `Waiting on 2 deps`, `Failed`) rather than stamping `Blocked` on every row.
-   **Human-readable durations & labels:** Format durations via
    `formatDuration` (`clients/web/core/format.ts`) as `2d 9h`, never `3412m`. Spell out
    stage and lane names — ban cryptic abbreviations like `prom/mrg/q/blk` or
    graph jargon like `17 gates · 30 open edges (0 cut)`.

## 3. Canonical Band Anatomy (Top to Bottom)

| Band | Contents | Rules |
| --- | --- | --- |
| **B0 — Header** | Single-row title + view `<imp-tabs>` (e.g., `Pipeline`, `Explore`, `Health`) + hoisted `[+, search, refresh]` | Single row; `<= 1` `<imp-filter-box>` per view. Hoist primary create/search/refresh into the pane topbar instead of stacking a second bar. |
| **B1 — Pipeline & lane strip** | 1-row stage-chevron strip + compact lane/outcome strip | Tapping a chevron filters B2 1:1. On mobile, place the compact lane strip directly underneath the chevrons. |
| **B2 — Phase tabs & rows** | `All` + exact `K` phase tabs + grouped `<imp-list>` / `<imp-row>` or `<imp-table>` | Group flat backlogs by outcome, lane, or sticky `<imp-section sticky>` (`attachStickySections`). Collapse `Done` / `Cancelled` / idle groups by default. Disclose `latest N loaded` when truncated. |
| **B3 — Canonical drawer** | On-demand single shared work detail `<imp-drawer>` (or `<imp-sheet>` on mobile) | `0px` and `inert` when unselected. Powered by `createStableScrollBody` (`clients/web/components/scroll_helpers.ts`) so live SSE updates never reset `scrollTop` or wipe focus. |

### Row & Cognitive-Load Budgets

-   **Scan-row height:** `<= 40px` (1 line) on desktop, `<= 56px` (`<= 2` lines)
    on mobile, hairline-separated (`--imp-border-subtle` / `--imp-border`).
    Use `attachRowDisclosure` (`clients/web/components/row_helpers.ts`) for optional
    inline L1 expansion without nested interactive controls (`interactive =
    false` on `<imp-row data-disclosure>`).
-   **`<= 1` trailing action on mobile** (e.g., status/open or overflow
    `<imp-menu>`); keep read-only `<imp-badge>` pills `20-24px` tall.
-   **`<= 1` `blocked_reason` rendering per drawer:** Never echo the same
    blocker string in the header subtitle, a callout, a metadata cell, and the
    body — and **never** right-align multi-line prose inside a key/value
    metadata column.
-   **Zero duplicate triage queues:** Link to or embed `<imp-decision-card>` for
    `awaiting_decision` items; keep the sole amber app-level attention badge on
    the canonical triage view.

## 4. One Canonical Drawer: Summary Above Collapsed Spec

Every surface that displays a task or work item (pipeline, explore, DAG, health
finding, chat link) opens the **same** shared work drawer. Never fork a
lighter or stale drawer with mismatched buttons or fields.

Order the drawer top to bottom using three-layer progressive disclosure:

1.  **Header (single row):** Concise title, stage + hold `<imp-badge dot>`,
    primary action (`<= 1` `variant="primary"`), overflow `<imp-menu>`, close.
2.  **L0/L1 — Plain-English summary:** Rendered with `<imp-markdown>` — what
    this work achieves, current state, why it matters, and (if held/failed) the
    single `blocked_reason` with its untruncated error tail, left-aligned
    (`text-align: start`) and capped at `var(--imp-measure)`.
3.  **L1 — Blockers, dependencies & linked decision:** Explicit *Blocked by* and
    *Blocks* headings with why and clickable dependency links (plus container
    leaf progress like `2/11 done`). If `awaiting_decision`, embed the canonical
    `<imp-decision-card>` directly. Link to the user's origin thread and any
    linked change revision or diff (gated by `isSafeUrl`).
4.  **L1 — Canonical actions:** Use exact verbs from
    [../copy-and-verbs.md](../copy-and-verbs.md): `Ping lead` (non-resolving,
    stays in place — never labeled `Unblock`), `Resume` / `Requeue` (moves back
    to `todo`, resolving), `Retry` (non-resolving until confirmed), `Snooze`
    (unified presets), `Cancel` (marks `cancelled`). Gate `one-way` actions
    with `<imp-confirm-gate>`.
5.  **L2 — Collapsed technical spec:** `<imp-section title="Technical details">`
    (collapsed by default, `lazy` when heavy) holding the raw agent prompt/spec,
    acceptance checklist, raw Store tags, copyable IDs/UUIDs, and audit
    metadata. Never leak agent watermarks or raw tags into L0/L1.

## 5. DAG & Tree Interaction Rules

-   **Never lose the user's place on first tap:** Tapping a DAG node expands
    its per-node summary and blocker links **in place** (or inside the active
    modal/sheet/drawer) with an explicit `Open` link to navigate. Never yank
    the user off the graph on the first tap.
-   **Top summary + per-node blocker:** Pair the graph with a compact 1-line
    plain-English summary (e.g., `4 ready · 2 waiting on deps · 1 needs
    decision`) and a brief blocker cue on each held node.
-   **Collapsible trees:** Use indented hairline trees (`<imp-section>` or
    `<imp-row>`) with recursive collapse/expand. Preserve expanded keys in
    store-keyed state across live SSE ticks and filter changes; restore
    `selectedId`, active phase tab, and filters from URL query params.
-   **Keyboard & drag parity:** Support `Arrow` navigation across rows/nodes
    and provide a button/menu/keyboard equivalent for every kanban drag or
    reorder (use `glide` / `spring` from `clients/web/core/motion.ts` for slotted
    settle).
-   **Horizontal scroll safety:** On horizontally scrollable DAG canvases or
    kanban tracks, set `overscroll-behavior-x: contain; overscroll-behavior-y:
    auto; touch-action: pan-x pan-y` so vertical page scroll and OS edge-back
    swipes stay intact.

## 6. Primary Primitives

-   `<imp-tabs>`, `<imp-filter-box>`, `<imp-toolbar>`, `<imp-list>`,
    `<imp-row>` (+ `clients/web/components/row_helpers.ts`), `<imp-table>`
-   `<imp-section>` (`sticky`, `lazy`, `attachStickySections`), `<imp-drawer>`,
    `<imp-sheet>`, `<imp-split>`, `<imp-scroll>` (+ `createStableScrollBody`)
-   `<imp-badge>`, `<imp-progress>` (container leaf progress), `<imp-markdown>`,
    `<imp-decision-card>`, `<imp-plot>` (throughput/cycle-time trends),
    `<imp-state-card>`, `<imp-confirm-gate>`, `<imp-toast>`

## 7. Responsive Composition (Mobile-First, First-Class Foldable & Desktop)

-   **Mobile (`375×812`, `443×862 @2.44x`):** 1-row compact stage chevrons
    (horizontally scrollable only if needed, with `touch-action: pan-x pan-y`),
    compact lane strip directly beneath, icon-only header buttons with
    non-empty `aria-label` and `>= 44×44px` coarse hit boxes, `<= 56px` 2-line
    rows, and `<imp-sheet>` for the canonical drawer and in-place DAG node
    details. At `443×511` keyboard-up, keep drawer comment/filter inputs and
    submit buttons scrollable above the keyboard.
-   **Unfolded foldable (`851×785 @2.44x`):** Full labeled chevron strip on one
    row, compact multi-column list/table (title, hold state, owner/lane, age),
    and a trailing `<imp-drawer>` that keeps the pipeline visible beside the
    selected item.
-   **Split-pane (`600px` `@container`):** Reflow via
    `@container (max-inline-size: 40rem)` to compact 2-line rows and overlay
    drawer while keeping fine-pointer `24-34px` control heights.
-   **Desktop (`1440×900`) & tall desktop (`1680×1822`):** First-class dense
    `<imp-table>` (`<= 6` columns, `<= 40px` 1-line rows, `tabular-nums`
    aligned age/progress/counts) or multi-column stage board paired with a
    docked `<imp-split>` canonical drawer (`pin="docked"`, `0px` when
    unselected). On `1680×1822`, use the vertical height to keep the pipeline
    strip, active stage groups, and full docked drawer summary + dependency
    tree simultaneously visible without forcing cramped nested scroll boxes.

## 8. Failure Traps to Reject

-   5 stage chevrons above 4 mismatched table buckets, or mixing parent
    containers into leaf-task denominators.
-   Calling `held_external` or `waiting_on_dep` items *"parked after repeated
    failures"*, or rendering `Blocked` beside `Readiness: Ready`.
-   Claiming *"Auto-Fixing"* without a real linked `execution_id`.
-   Repeating `blocked_reason` 3–4 times in one drawer, or right-aligning it.
-   Cryptic abbreviations (`prom/mrg/q/blk`), raw minute dumps (`3412m`), or
    unrendered Markdown in summaries.
-   Forking a second task drawer or labeling a non-mutating nudge `Unblock`.
