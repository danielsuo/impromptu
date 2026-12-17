---
name: ui-widgets
description: >-
  Reusable widget-type patterns and data/DOM contracts for Impromptu panes:
  reconciled tables (scoped rollups, explicit units, tabular-nums, sort/filter
  cues), multi-segment SVG charts (ResizeObserver rAF guard, reset splits),
  forms/theme-matched selects/collapsible trees (preserveDom), and split
  synchronized detail panes. Don't use for .tmux/[[widgets]] plumbing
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
theme/responsive resilience.

## MECE Boundary

-   **Use `ui-widgets`** (this skill + `references/`): Domain-agnostic widget
    archetype contracts—how to structure **Tables**, **SVG Charts**,
    **Forms/Selects/Trees**, and **Synchronized Detail Panes** inside a pane or
    widget.
-   **Don't use `ui-widgets` for**:
    -   `.tmux` windows, `W[kind]`, OOP `plugin.toml` `[[widgets]]`,
        `/widget_frame`, `pane.select` transport, or `<=768px` tab collapse ->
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
**Forms, Selects & Trees**   | [`references/forms-and-trees.md`](references/forms-and-trees.md) | Theme-matched `<select>` (`imp-field-select`, `--select-chev`, `@supports` `color-scheme` split), native HTML controls, recursive collapsible trees with `searchExpandOverrides`, `preserveDom` SSE guard, zero overlapping floating pills
**Split Detail Panes**       | [`references/detail-panes.md`](references/detail-panes.md)       | Split oversized monoliths into synchronized panes (`Overview & Config`, `Usage`, `Actions/Switch`), canonical `COMPANION_PREFS` + popup tab fallback, single-source data reads, progressive disclosure (`<details>`)

--------------------------------------------------------------------------------

## Universal Widget Rules

1.  **Store-first data ingress (no polling/DOM-wipe flicker)**: Ingest and
    persist external/connector data into `Store` first (`Nodes` or plugin
    `[[tables]]`), and drive widgets reactively from `@imp/store` (`read` +
    `subscribe`, or `ViewSpec` `sources` with `read: { Nodes: ... }`). Never
    build ephemeral client-side polling loops that repopulate data and wipe DOM
    on every tick.
2.  **Zero-flicker reconciliation**: Deduplicate unchanged source snapshots
    before re-rendering, set `preserveDom: true`, and patch existing DOM nodes
    using keyed reconciliation (`reconcileConstructionTree` from
    `ui/components/construction.ts` / `@imp/motion`) and cell signatures
    (`data-cell-sig`, `data-row-sig`) rather than `container.innerHTML = ''` on
    every SSE `store_changed` tick.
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
6.  **Reuse `ViewSpec` & Library Components First (`ui-construct` /
    `@imp/components` / `I().ui()`)**: Prefer Tier-2 declarative `ViewSpec`
    (`ui/skills/ui-construct/SKILL.md`: `feed`, `list`, `table`, `board`, `kv`,
    `sparkline`, `chart`, `filter_bar`, `metric_chip`, `text`, `button`,
    `confirm_gate`; saved automatically to
    `~/.config/impromptu/ui/widgets/<id>.view.json` when live, with
    `~/.config/impromptu/ui/{widgets,components,layouts}` auto-discovered).
    When building Tier-3/1P widgets, **never** hand-roll bespoke message feeds,
    text-box composers, tables, kanban boards, filter bars, or modal wrappers
    when an `@imp/components` primitive exists (see full contract table in
    `ui/components/README.md` and `create-layout/SKILL.md`):
    -   **Message / activity feeds**: `createFeed` (`<imp-feed>`,
        `ui/components/feed.ts`), `createFeedComposer` (`<imp-feed-composer>`,
        `ui/components/feed_composer.ts` — grouped vertical feed + top- or
        bottom-docked rich composer column), `createMessageFeed`
        (`<imp-message-feed>`, `ui/components/message_feed.ts` — Store-free
        composite combining `<imp-pull-to-refresh>`, anchored bidirectional
        scroll/pagination, Jump-to-latest pill, unread divider, pinned header,
        `<imp-feed>`, and `<imp-feed-composer>`), `renderPostMarkdown` /
        `renderPostAttachments` (`ui/components/post_markdown.ts` +
        `ui/components/highlight_worker.ts` — pure safe
        Markdown + code-copy + collapsible previews), `createStreamLog`
        (`stream_log.ts`), `createList` (`list.ts`), `createItemRow`
        (`item_row.ts`).
    -   **Composers & inputs**: `createComposer` (`composer.ts`,
        `composer_helpers.ts`, `composer_rich.ts`, `composer_rich_md.ts`),
        `emoji_picker.ts` / `emoji_data.ts`, `createField` (`field.ts`),
        `createFilterBar` (`filter_bar.ts`), `createButton` (`button.ts`),
        `createTabs` / `createChip` (`tabs.ts`), `createToolbar` (`toolbar.ts`).
    -   **Tables, boards & charts**: `createTable` (`table.ts`), `createBoard`
        (`board.ts`), `createSparkline` (`sparkline.ts`),
        `createTimeseriesChart` (`timeseries_chart.ts`).
    -   **Status, detail & doors**: `createKpiStrip` / `createStateCard` /
        `createSkeleton` / `createSection` (`state.ts`), `createDetailKV`
        (`detail_kv.ts`), `createBadge` / `createStatusDot` (`badge.ts`),
        `createCard` (`card.ts`), `createBanner` (`banner.ts`), `createMenu`
        (`menu.ts`), `createPopup` (`popup.ts`), `createIcon` (`icon.ts`),
        `createFab` (`fab.ts`), `showToast` (`toast.ts`), `createProposalBar`
        (`proposal_bar.ts`), `createConfirmGate` (`confirm_gate.ts`),
        `createFeedbackFab` (`feedback_fab.ts`), `createFeedbackModal`
        (`feedback_modal.ts`, `feedback_canvas.ts`), `attachPullToRefresh`
        (`pull_to_refresh.ts`), `IMP_MOTION` (`motion.ts`),
        `createDrawerHost` (`drawer.ts`), formatting & node-text helpers +
        `buildStoreQuery` (`format.ts`), `resolveQuotaRegime` (`quota_norm.ts`),
        and `reconcileConstructionTree` (`construction.ts`).
