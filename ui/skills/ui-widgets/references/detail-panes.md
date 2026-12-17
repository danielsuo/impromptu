# Widget Reference: Split & Synchronized Detail Panes

Avoid 1,500+ line monolithic detail widgets that cram configuration, time-series
charts, and bulk mutation controls into a single scrolling pane. Split complex
inspectors into focused sibling panes that synchronize via `pane.select` and
gracefully recombine into tabs when opened in a standalone popup.

## 1. Split Monoliths into Focused Sibling Panes

Decompose rich entity views into 3 clean, scannable panes (as in `Models`:
`models` + `model-detail` + `model-usage` + `model-agents` in
`ui/layouts/default.tmux`):

1.  **Overview & Running Config (`*-detail`)**: Identity header, status badge,
    running endpoints/targets, `<imp-kv>` configuration/provenance pairs, and
    progressive `<details>` drawers for local/monitoring source links
    (`renderSourceLinks`).
2.  **Usage & Telemetry (`*-usage`)**: Window pills (`15m`, `1h`, `6h`, `24h`,
    `All`), side-by-side aligned comparisons (`Mine` vs `All Users`), KPI
    strips, and SVG charts (`renderMultiSeriesSvg`) with metric/entity filters.
3.  **Actions & Bulk Switch (`*-agents` / `*-actions`)**: Selectable targets,
    explicit scope confirmation (`Switch Selected (N)`), and inline execution
    status without burying primary action buttons below tall charts.

## 2. Canonical Companion Ordering & Popup Tab Fallback

-   **Register `COMPANION_PREFS` (`ui/assets/pane_ux.ts`)**: List each pane
    kind's preferred companion panes in canonical order (for example,
    `'model-detail': ['model-usage', 'model-agents', ...]`) so mobile tab bars
    and split menus surface related panes first.
-   **Standalone & `<imp-popup>` tab fallback**: When a detail view is triggered
    from another window (e.g., clicking a model or agent link inside `Channels` or
    `Nodes`) where the 3 tiled panes are not mounted, open the detail widget
    inside `<imp-popup>` with a top `<imp-tabs>` switcher
    (`Overview | Usage | Agents`) hosting the same section renderers.
-   **Bidirectional `pane.select` sync**: When the user selects an entity in the
    primary list (or switches the model `<select>` inside `*-detail`), emit
    `ctx.emit('pane.select', { window: ctx.win.id, pane: pane.id, model_id })`
    so all sibling panes (`*-detail`, `*-usage`, `*-agents`) update together.

## 3. Single-Source Data Reads & Sticky Headers

-   **Parse and normalize once**: Share a single normalization module (like
    `models_data.ts` -> `__IMP_MODELS_DATA` and `quota_panel.ts` helpers) and
    backend rollup endpoint (`/api/quota/history`, `/api/models`) across all
    three detail panes. Never duplicate JSON parsing or rate calculations across
    pane files.
-   **Responsive sticky header**: Pin the entity title, status dot, and primary
    `<select>`/`Refresh` controls only when both vertical and horizontal room
    exist (`@media (min-height: 540px) and (min-width: 769px)`), so short phone
    viewports never lose scroll area to a tall sticky header.
-   **Graceful empty & stale selection**: If no entity is selected yet, select
    the first/default item deterministically or show a clear `<imp-state-card>`
    prompting selection; if the selected entity is hidden by filters in the
    primary table, keep showing it in detail while surfacing the out-of-filter
    cue in the primary pane.
