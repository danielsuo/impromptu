# Widget Reference: Split & Synchronized Detail Panes

Avoid 1,500+ line monolithic detail widgets that cram configuration, time-series
charts, and bulk mutation controls into a single scrolling pane. Split complex
inspectors into focused sibling panes that synchronize via `pane.select` and
gracefully recombine into tabs when opened in a standalone popup.

## 1. Split Monoliths into Focused Sibling Panes

Decompose rich entity views into clean, scannable views and drawers (as in
`plugins/workbench/ui/layouts/default.layout.json`, `plugins/models/ui/quota.ts`,
and `plugins/models/ui/quota_drawer.ts`):

1.  **Overview & Running Config (`*-detail`)**: Identity header, status badge,
    running endpoints/targets, `<dl>` / `<imp-row>` configuration/provenance
    pairs, and incremental-disclosure rows (`attachRowDisclosure` +
    `createDisclosureState` in `ui/components/row_helpers.ts`, styled in
    `ui/components/row.css`) so compact rows expand inline (`disclosure-banner`,
    `disclosure-prose`, `disclosure-kv`, `disclosure-list`,
    `disclosure-actions`) without colliding with sibling click-through links or
    collapsing across live SSE refreshes.
2.  **Usage & Telemetry (`*-usage`)**: Window pills (`15m`, `1h`, `6h`, `24h`,
    `All`), side-by-side aligned comparisons (`Mine` vs `All Users`), KPI
    strips, and SVG charts (`renderMultiSeriesSvg`) with metric/entity filters.
3.  **Actions & Bulk Switch (`*-agents` / `*-actions`)**: Selectable targets,
    explicit scope confirmation (`Switch Selected (N)`), and inline execution
    status without burying primary action buttons below tall charts.

## 2. Canonical Companion Ordering & Popup Tab Fallback

-   **Sibling navigation & drawer fallback**: Keep list/drawer navigation
    predictable via `ui/core/layout.ts` and `plugins/workbench/ui/shell.ts`
    (such as `plugins/models/ui/quota_drawer.ts` or `<imp-drawer>`).
-   **Standalone & `<imp-dialog>` tab fallback**: When a detail view is
    triggered from another window (e.g., clicking a model or agent link inside
    `Channels` or `Nodes`) where the 3 tiled panes are not mounted, open the
    detail widget inside `<imp-dialog>` with a top `<imp-tabs>` switcher
    (`Overview | Usage | Agents`) hosting the same section renderers.
-   **Bidirectional `pane.select` sync**: When the user selects an entity in the
    primary list (or switches the model `<select>` inside `*-detail`), emit
    `ctx.emit('pane.select', { window: ctx.win.id, pane: pane.id, model_id })`
    so all sibling panes (`*-detail`, `*-usage`, `*-agents`) update together.

## 3. Single-Source Data Reads & Sticky Headers

-   **Parse and normalize once**: Share a single normalization module (like
    `models_data.ts` -> `__IMP_MODELS_DATA` and `quota_panel.ts` helpers) and
    backend rollup endpoints (`/api/quota/summary`, `/api/usage/series`,
    `/api/models/catalog`) across all three detail panes. Never duplicate JSON
    parsing or rate calculations across pane files.
-   **Responsive sticky header**: Pin the entity title, status dot, and primary
    `<select>`/`Refresh` controls only when both vertical and horizontal room
    exist (`@media (min-height: 540px) and (min-width: 769px)`), so short phone
    viewports never lose scroll area to a tall sticky header.
-   **Graceful empty & stale selection**: If no entity is selected yet, select
    the first/default item deterministically or show a clear `<imp-state-card>`
    prompting selection; if the selected entity is hidden by filters in the
    primary table, keep showing it in detail while surfacing the out-of-filter
    cue in the primary pane.
