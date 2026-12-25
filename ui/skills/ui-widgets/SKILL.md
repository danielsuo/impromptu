---
name: ui-widgets
description: >-
  Reusable widget patterns and data/DOM contracts for Impromptu panes:
  reconciled tables (rollups, units, tabular-nums, sort/filter cues),
  multi-segment SVG charts (ResizeObserver rAF guard, reset splits),
  forms/<imp-select>/collapsible trees (preserveDom), and synced split detail
  panes. Skip for Views/ViewSpec lifecycle (views), .layout.json/[[widgets]]
  (create-layout), interaction loops (ui-interactions), visual/a11y briefs
  (web-ui-design), static CSS (ui-craft), or motion (ui-animations).
tags:
  - ui-widgets
  - tables
  - charts
  - svg
  - forms
  - trees
  - detail-panes
---

# UI Widgets: Tables, Charts, Forms, Trees & Detail Panes

Reusable widget blueprints pairing data honesty, zero-flicker DOM patching, and
theme/responsive resilience. For exact generated v2 `<imp-*>` Light-DOM
contracts (attributes/properties, typed `imp-*` events, slots, CSS layers,
WebMCP commands), read `GET /llms.txt` and `GET /custom-elements.json`
(`ui/dist/{llms.txt,custom-elements.json}`, CEM `2.1.0`).

## MECE Boundary

-   **Use `ui-widgets`** (this skill + `references/`): Domain-agnostic contracts
    for **Tables**, **SVG Charts**, **Forms/Selects/Trees**, and **Synchronized
    Detail Panes**.
-   **Don't use `ui-widgets` for**:
    -   View Class/Instance design, dashboard UX, Store modeling,
        `ViewSpec`/`UiDocument` scaffolding/validation, or lifecycle ->
        **`views`** (`ui/skills/views/SKILL.md`; pair with **`ui-construct`**
        for live SSE build choreography).
    -   `.layout.json`, Workbench panes, OOP `plugin.toml`
        `[[ui.blocks]]`/`[[widgets]]`, `<imp-frame>` (`/api/frame`), cross-pane
        selection sync, `<=768px` tab collapse -> **`create-layout`**.
    -   Interaction loops (latched PTR, `0ms` optimistic dismiss, command
        palette, URL state, scroll-anchor/drag retention) ->
        **`ui-interactions`**.
    -   Visual brief, copy, ARIA/a11y, `Intl.*`, audits -> **`web-ui-design`**.
    -   Static `4px` spacing, type, OKLCH, radii, icons -> **`ui-craft`**.
    -   Frequency gates, `<300ms` caps, springs, `@starting-style`, GPU rules ->
        **`ui-animations`**.

## Reference Routing

Load guides under `ui/skills/ui-widgets/references/` for full checklists and TS
patterns:

-   **Data & Rollup Tables** ([`references/tables.md`](references/tables.md)):
    `Σ(variants) == rollup`, canonical `Mine 1h` / `All 1h` labels, explicit
    units (`reqs`, `tok`, `/m`), `tabular-nums`, honest "— (shared pool)" /
    "— (no telemetry)" cells, sort-by-visible-column, active row highlight, and
    `[data-mobs-out-of-filter]` reset cue.
-   **Time-Series & SVG Charts**
    ([`references/charts-and-svg.md`](references/charts-and-svg.md)):
    `splitDropThreshold` + null-gap multi-segment curves, singleton & latest dot
    markers, fixed `%` Y denominators, `ResizeObserver` + `rAF` hysteresis
    guard, empty/zero-height baseline guards, `<=100` groups / `<300ms` caps.
-   **Forms, Selects & Trees**
    ([`references/forms-and-trees.md`](references/forms-and-trees.md)):
    theme-matched `<imp-select>` (`@imp/components/select`, zero raw
    `<select>`), native HTML controls, recursive collapsible trees with
    `searchExpandOverrides`, `preserveDom` SSE guard, no overlapping floating
    pills.
-   **Split Detail Panes**
    ([`references/detail-panes.md`](references/detail-panes.md)): split
    monoliths into synced panes (`Overview & Config`, `Usage`,
    `Actions/Switch`), canonical `COMPANION_PREFS` + popup tab fallback,
    single-source reads, progressive disclosure (`<details>`).

## Universal Widget Rules

1.  **Store-first data ingress**: Persist external/connector data into `Store`
    first (`Nodes` or plugin `[[tables]]`), and drive widgets reactively from
    `@imp/core` Store/SSE subscriptions, `ViewSpec` `sources`
    (`read: { Nodes: ... }`), or `window.impFrame.onSync` in `<imp-frame>`.
    Never run ephemeral client polling loops that wipe DOM each tick.
2.  **Zero-flicker reconciliation**: Deduplicate unchanged snapshots before
    rendering; patch existing DOM via `@imp/core` reactive signals
    (`ui/core/reactive.ts`, `ui/core/state.ts`) instead of wiping containers on
    every SSE `store_changed` tick.
3.  **Data honesty over fake zeros**: Distinguish `0` observed events from
    missing instrumentation ("— (untracked)"), shared-pool rollups
    ("— (shared pool)"), or unconfigured telemetry ("— (no telemetry)"). Never
    divide a longer window (e.g., `1h / 15`) to fabricate `15m`.
4.  **Single-source reads**: Derive KPIs, table rows, chart series, and detail
    inspectors from one normalized snapshot or API payload per render cycle;
    never re-parse raw JSON inconsistently in child widgets.
5.  **Container-query, mobile & high-density budgets** (`specs/visual-style.md`
    §4.2): Set `min-width: 0` and `container-type: inline-size` on widget roots
    where needed so narrow splits (`<=520px`) and mobile (`<=768px`) degrade to
    compact hairline rows (never stacked/nested cards or 3-4 metadata lines)
    with `0px` horizontal overflow:
    -   Repeating list/suite/table rows: 1 line (`<= 40px`) desktop
        (`1440x900`), max 2 lines (`<= 56px`) mobile (`375x812`, `443x862`);
        details on demand (inline disclosure, `<imp-drawer>`, `<imp-sheet>`);
        `<= 1` compact trailing action on mobile (`<= 2` `row_actions` in
        `ViewSpec`); matching skeleton/reserve heights (`CLS <= 0.01`).
    -   Single-row pinned top/section/drawer chrome (hide redundant mobile
        quick-filter bars on `<= 6` unfiltered items) leaves `>= 65%` mobile and
        `>= 75%` desktop height for content; collapse passing, idle, and
        secondary sections by default.
    -   **Standard CRUD creation button**: Hoist a CRUD page's primary create
        action into `#pane-topbar` via `imp-workbench-view-actions`
        (`role: 'create'`, icon-only `plus`, `ariaLabel`/`title`
        `'New <entity>'`, `hasPopup`, optional `onPointerDown` prefetch, offline
        `disabled` when server-gated). It defaults immediately inline-start of
        the single visible refresh button (left in LTR, right in RTL) and stays
        user-movable with `0 ms` reset + `Undo` (`specs/workbench.md`). Never
        leave a redundant in-page header `New <x>` icon+text CTA or duplicate
        refresh inside `workbench.shell`; keep standalone fallback headers
        icon-only `[plus, refresh]` and preserve empty-state CTAs.
    -   Read-only badges/chips stay `20-24px` (`<= 24px`, no `size="lg"` in
        rows); text stays `>= 11px` (`--imp-fs-2xs`). Gate `--imp-touch-min` to
        `@media (any-pointer: coarse)` and hit `>= 44x44px` via whole-row tap,
        `::after` hit-slop, or `forced-colors: none`-gated transparent-border
        `padding-box` (no overlapping hit boxes, unclipped `:focus-visible`),
        never inflated row padding. Scale proportionally with numeric
        `--imp-density` and `--imp-text-scale`.
6.  **Reuse `ViewSpec` & `@imp/components` first**: Prefer declarative
    `ViewSpec` or `UiDocument` (`ui/skills/views/SKILL.md`,
    `ui/skills/ui-construct/SKILL.md`: `feed`, `list`, `table`, `board`, `kv`,
    `sparkline`, `chart`, `filter_bar`, `metric_chip`, `text`, `button`,
    `confirm_gate`; auto-saved when live to
    `~/.config/impromptu/ui/widgets/<id>.view.json`, with
    `~/.config/impromptu/ui/{widgets,components,layouts}` auto-discovered). For
    Tier-3/1P widgets, run the 2-line UI Generalization Check and **never**
    hand-roll DOM/CSS/helpers owned by `@imp/components` or `@imp/core`. See the
    canonical Pattern -> Shared Primitive map (with `ViewSpec` counterparts) in
    `specs/visual-style.md` §7, `ui/components/README.md`, and
    `ui/skills/create-layout/SKILL.md`. Shipped `ui/components/` modules (plus
    `ui/core/plot_math.ts`, `ui/core/format.ts`, `ui/core/motion.ts`):
    -   *Feeds & content*: `feed.ts`, `message.ts`, `message_helpers.ts`,
        `markdown.ts`, `code_block.ts`, `diff_view.ts` (lazy), `list.ts`,
        `row.ts`, `row_helpers.ts`.
    -   *Inputs & embeds*: `element.ts`, `omnibox.ts`, `omnibox_helpers.ts`,
        `omnibox_markdown.ts`, `omnibox_search.ts`, `composer.ts`, `button.ts`,
        `input.ts`, `textarea.ts`, `checkbox.ts`, `switch.ts`, `field.ts`,
        `filter_box.ts`, `form.ts`, `tabs.ts`, `frame.ts`,
        `canvas_annotator.ts`.
    -   *Layout & shell*: `shell.ts`, `split.ts`, `pane.ts`, `stack.ts`,
        `grid.ts`, `scroll.ts`, `scroll_helpers.ts`, `toolbar.ts`,
        `statusbar.ts`, `section.ts`, `nav_stack.ts`.
    -   *Tables & charts*: `table.ts`, `plot.ts`, `sparkline.ts`, `kpi.ts`.
    -   *Status, doors & Top-Layer overlays*: `meter.ts`, `progress.ts`,
        `spinner.ts`, `skeleton.ts`, `badge.ts`, `chip.ts`, `icon.ts`,
        `dial_helpers.ts`, `avatar.ts`, `kbd.ts`, `callout.ts`, `state_card.ts`,
        `error_boundary.ts`, `confirm_gate.ts`, `select.ts`, `menu.ts`,
        `popover.ts`, `tooltip.ts`, `dialog.ts`, `sheet.ts`, `drawer.ts`,
        `toast.ts`.
7.  **Incremental-disclosure rows (`@imp/components/row_helpers.js`)**: For rows
    that both expand inline and navigate, attach `attachRowDisclosure` (and
    `createDisclosureBody` for keyed structured drawers) to
    `<imp-row data-disclosure>` (`ui/components/row.css`) instead of nesting
    buttons in clickable rows or writing bespoke accordions. Keep the toggle
    (`<button aria-expanded aria-controls>`), canonical open target (`<a href>`,
    gated on live route/plugin availability), and `presence()` `role="region"`
    panel as non-overlapping siblings (`>= 44px` coarse hit targets,
    `Enter`/`Space`, selection kept via `hasActiveTextSelection`). Omit empty
    fields, toggle/panel when no extra detail exists, and link/cue when unlinked
    or disabled. Keep expanded keys/DOM/focus stable across SSE ticks with
    `createDisclosureState` (`prune` on removal, `reset` on entity switch) +
    `reconcileDisclosureChildren`.
8.  **Component-first pane slide-in/out**: Host detail panes, outlines, drawers,
    and sheets in `<imp-pane>` (`slidePane`/`pane.slide`), `<imp-split>`,
    `<imp-drawer>` (overlay and `pin="docked"`; skips double-slide inside
    `imp-pane[data-slide-side]`), `<imp-sheet>`, or `<imp-nav-stack>` for
    compositor-only (`translate3d` + `opacity`), RTL-logical `start`/`end`
    slides (`140-180ms` enter, `100-130ms` exit, `zeta = 1.0`; desktop/tablet
    inline, mobile horizontal push/pop drill-ins, vertical bottom sheets). Never
    add bespoke instant `hidden` toggles, duplicate child enter `@keyframes`, or
    transitions `> 250ms`. Settle in `0ms` on mount/deep-link (`withHydrating`),
    open item-to-item swaps, drag resize, lateral tab/view switches,
    `prefers-reduced-motion: reduce`, `[data-motion="none"]`, and
    `--imp-motion-scale: 0` (matrix: `ui/skills/ui-animations/SKILL.md` §2).
