---
name: ui-widgets
description: >-
  Reusable widget-type patterns and data/DOM contracts for Impromptu panes:
  reconciled tables (scoped rollups, explicit units, tabular-nums, sort/filter
  cues), multi-segment SVG charts (ResizeObserver rAF guard, reset splits),
  forms/theme-matched selects/collapsible trees (preserveDom), and split
  synchronized detail panes. Don't use for .layout.json/[[widgets]] plumbing
  (create-layout), stateful interaction loops (ui-interactions), overall
  aesthetic/a11y briefs (web-ui-design), static CSS craft (ui-craft), or motion
  curves/springs (ui-animations).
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

Reusable widget-type blueprints distilled from Impromptu's operational views.
Each archetype pairs strict data honesty with zero-flicker DOM patching and
theme/responsive resilience. For exact auto-generated v2 `<imp-*>` Light-DOM
element contracts (attributes/properties, typed `imp-*` events, slots, CSS
layers, and WebMCP drivable commands), consult `GET /llms.txt` and
`GET /custom-elements.json` (`ui/dist/{llms.txt,custom-elements.json}`, CEM
`2.1.0`).

## MECE Boundary

-   **Use `ui-widgets`** (this skill + `references/`): Domain-agnostic widget
    archetype contracts—how to structure **Tables**, **SVG Charts**,
    **Forms/Selects/Trees**, and **Synchronized Detail Panes** inside a pane or
    widget.
-   **Don't use `ui-widgets` for**:
    -   Declarative View Class & View Instance design, dashboard encoding/UX,
        Store data modeling, `ViewSpec` / `UiDocument` scaffolding & validation,
        or class/instance add/move/edit/fork/delete lifecycle -> **`views`**
        (`ui/skills/views/SKILL.md`; pair with **`ui-construct`** for live SSE
        build choreography).
    -   `.layout.json` layouts, Workbench panes, OOP `plugin.toml`
        `[[ui.blocks]]` / `[[widgets]]`, `<imp-frame>` (`/api/frame`),
        cross-pane selection sync, or `<=768px` tab collapse ->
        **`create-layout`**.
    -   Stateful interaction mechanics (latched pull-to-refresh, `0ms`
        optimistic dismiss, command palette, URL state, scroll-anchor/drag
        retention) -> **`ui-interactions`**.
    -   Top-level visual brief, copy, ARIA/a11y floor, `Intl.*`, audits ->
        **`web-ui-design`**.
    -   Static `4px` spacing, type scales, OKLCH elevation, radii, static icons
        -> **`ui-craft`**.
    -   Frequency gates, `<300ms` caps, springs, `@starting-style`, GPU rules ->
        **`ui-animations`**.

--------------------------------------------------------------------------------

## Reference Routing

Load the specific reference guide under `ui/skills/ui-widgets/references/` for
full checklists, DOM contracts, and TypeScript patterns:

Widget Archetype             | Reference Guide                                                  | Key Invariants
---------------------------- | ---------------------------------------------------------------- | --------------
**Data & Rollup Tables**     | [`references/tables.md`](references/tables.md)                   | `Σ(variants) == rollup`, canonical `Mine 1h` / `All 1h` labels, explicit units (`reqs`, `tok`, `/m`), `tabular-nums`, `— (shared pool)` / `— (no telemetry)` honesty, sort-by-visible-column, active row highlight + `[data-mobs-out-of-filter]` reset cue
**Time-Series & SVG Charts** | [`references/charts-and-svg.md`](references/charts-and-svg.md)   | `splitDropThreshold` + null-gap multi-segment curves, singleton & latest dot markers, fixed Y denominators (`%`), `ResizeObserver` + `rAF` hysteresis guard, empty/zero-height baseline guards, `<=100` groups / `<300ms` caps
**Forms, Selects & Trees**   | [`references/forms-and-trees.md`](references/forms-and-trees.md) | Theme-matched `<imp-select>` (`@imp/components/select`, zero raw `<select>`), native HTML controls, recursive collapsible trees with `searchExpandOverrides`, `preserveDom` SSE guard, zero overlapping floating pills
**Split Detail Panes**       | [`references/detail-panes.md`](references/detail-panes.md)       | Split oversized monoliths into synchronized panes (`Overview & Config`, `Usage`, `Actions/Switch`), canonical `COMPANION_PREFS` + popup tab fallback, single-source data reads, progressive disclosure (`<details>`)

--------------------------------------------------------------------------------

## Universal Widget Rules

1.  **Store-first data ingress (no polling/DOM-wipe flicker)**: Ingest and
    persist external/connector data into `Store` first (`Nodes` or plugin
    `[[tables]]`), and drive widgets reactively from `@imp/core` Store/SSE
    subscriptions (or `ViewSpec` `sources` with `read: { Nodes: ... }`, or
    `window.impFrame.onSync` in `<imp-frame>`). Never build ephemeral
    client-side polling loops that repopulate data and wipe DOM on every tick.
    2.  **Zero-flicker reconciliation**: Deduplicate unchanged source snapshots
    before re-rendering, and patch existing DOM nodes cleanly via `@imp/core`
    reactive signals (`ui/core/reactive.ts`, `ui/core/state.ts`) rather than
    wiping containers on every SSE `store_changed` tick.
3.  **Data honesty over fake zeros**: Distinguish `0` observed events from
    missing instrumentation (`— (untracked)`), shared-pool rollups
    (`— (shared pool)`), or unconfigured telemetry (`— (no telemetry)`). Never
    divide a longer window (e.g., `1h / 15`) to fabricate a shorter window
    (`15m`).
4.  **Single-source reads**: Derive summary KPIs, table rows, chart series, and
    detail inspectors from one normalized snapshot or API payload per render
    cycle. Never re-parse raw JSON blobs inconsistently in child widgets.
5.  **Container-query & mobile safety**: Give widget roots `min-width: 0` and
    `container-type: inline-size` where needed so narrow splits (`<=520px`) and
    mobile viewports (`<=768px`) degrade cleanly into stacked cards without
    horizontal page overflow.
6.  **Reuse `ViewSpec` & Library Components First (`views` / `ui-construct` /
    `@imp/components` / `I().ui()`)**: Prefer declarative `ViewSpec` or
    `UiDocument` (`ui/skills/views/SKILL.md`, `ui/skills/ui-construct/SKILL.md`:
    `feed`, `list`, `table`, `board`, `kv`,
    `sparkline`, `chart`, `filter_bar`, `metric_chip`, `text`, `button`,
    `confirm_gate`; saved automatically to
    `~/.config/impromptu/ui/widgets/<id>.view.json` when live, with
    `~/.config/impromptu/ui/{widgets,components,layouts}` auto-discovered).
    When building Tier-3/1P widgets, **never** hand-roll bespoke message feeds,
    text-box composers, tables, kanban boards, filter bars, or modal wrappers
    when an `@imp/components` primitive exists (see full contract table in
    `ui/components/README.md` and `create-layout/SKILL.md`):
    -   **Message / activity feeds**: `<imp-feed>` (`ui/components/feed.ts`),
        `<imp-message>` (`ui/components/message.ts`,
        `ui/components/message_helpers.ts`), `<imp-markdown>`
        (`ui/components/markdown.ts`), `<imp-code-block>`
        (`ui/components/code_block.ts`), lazy `<imp-diff-view>`
        (`ui/components/diff_view.ts`, `diff_view.css`), `<imp-list>`
        (`list.ts`), `<imp-row>`
        (`row.ts`), incremental-disclosure row helpers
        (`ui/components/row_helpers.ts` + `ui/components/row.css`).
    -   **Composers & inputs**: `<imp-omnibox>` (`omnibox.ts`,
        `omnibox_helpers.ts`, `omnibox_markdown.ts`, `omnibox_search.ts`),
        `<imp-composer>`
        (`composer.ts`), v2.0 Light-DOM forms on `element.ts` (`button.ts`,
        `input.ts`, `textarea.ts`, `checkbox.ts`, `switch.ts`, `field.ts`,
        `filter_box.ts`, `form.ts`), `<imp-tabs>` (`tabs.ts`), `<imp-toolbar>`
        (`toolbar.ts`),
        `<imp-frame>` (`frame.ts`, `frame.css`), `<imp-canvas-annotator>`
        (`canvas_annotator.ts`, `canvas_annotator.css`).
    -   **Layout & workspace shell**: `<imp-shell>` (`shell.ts`),
        `<imp-split>` (`split.ts`), `<imp-pane>` (`pane.ts`),
        `<imp-stack>` (`stack.ts`), `<imp-grid>` (`grid.ts`),
        `<imp-scroll>` (`scroll.ts`, `scroll_helpers.ts`), `<imp-toolbar>`
        (`toolbar.ts`), `<imp-statusbar>` (`statusbar.ts`), `<imp-section>`
        (`section.ts`), `<imp-nav-stack>` (`nav_stack.ts`).
    -   **Tables & charts**: `<imp-table>` (`table.ts`),
        `<imp-plot>` (`plot.ts` + `ui/core/plot_math.ts`),
        `<imp-sparkline>` (`sparkline.ts`), `<imp-kpi>` (`kpi.ts`).
    -   **Status, detail & doors**: `<imp-meter>` (`meter.ts`),
        `<imp-progress>` (`progress.ts`), `<imp-spinner>` (`spinner.ts`),
        `<imp-skeleton>` (`skeleton.ts`), `<imp-badge>` (`badge.ts`),
        `<imp-chip>` (`chip.ts`), `<imp-icon>` (`icon.ts`), `<imp-avatar>`
        (`avatar.ts`), `<imp-kbd>` (`kbd.ts`), `<imp-callout>` (`callout.ts`),
        `<imp-state-card>` (`state_card.ts`), `<imp-error-boundary>`
        (`error_boundary.ts`), `<imp-confirm-gate>` (`confirm_gate.ts`),
        Top-Layer overlays `<imp-select>` (`select.ts`), `<imp-menu>`
        (`menu.ts`), `<imp-popover>` (`popover.ts`), `<imp-tooltip>`
        (`tooltip.ts`), `<imp-dialog>` (`dialog.ts`), `<imp-sheet>`
        (`sheet.ts`), `<imp-drawer>` (`drawer.ts`), `<imp-toast>` (`toast.ts`),
        formatting helpers (`ui/core/format.ts`), and `@imp/core` motion
        (`ui/core/motion.ts`).
7.  **Incremental-disclosure rows (`@imp/components/row_helpers.js`)**: For
    compact, scannable rows that can both expand inline and navigate, attach
    `attachRowDisclosure` (and `createDisclosureBody` for keyed structured
    drawers) to `<imp-row data-disclosure>` (styled in
    `ui/components/row.css`) rather than nesting buttons inside clickable rows
    or writing bespoke per-widget accordions. Keep the toggle
    (`<button aria-expanded aria-controls>`), canonical open target
    (`<a href>`, gated on live route/plugin availability), and `presence()`
    `role="region"` panel as non-overlapping siblings (`>= 44px` coarse-pointer
    hit targets, `Enter`/`Space`, text selection preserved via
    `hasActiveTextSelection`). Omit empty fields, omit the toggle/panel when no
    extra detail exists, omit the link/cue when unlinked or disabled, and keep
    expanded keys/DOM/focus stable across SSE ticks with `createDisclosureState`
    (`prune` on removal, `reset` on entity switch) +
    `reconcileDisclosureChildren`.
