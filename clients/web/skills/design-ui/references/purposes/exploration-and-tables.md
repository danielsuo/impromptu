# Purpose Blueprint: Exploration, Lists & Tables

Use this blueprint for searchable directories, data/audit tables, agent or view
catalogs, saved-filter explorers, and multi-record lookup surfaces.

-   **5-second question:** *"Which records match what I am looking for, and how
    do they compare on the columns that matter?"*
-   **Primary action:** Narrow with one unified filter, sort by a visible
    column, and open a record in its canonical detail pane (or `read-only`
    compare/export).
-   **Core invariant:** Put real rows above the fold immediately. Keep one
    unified `<imp-filter-box>`, reconcile every rollup mathematically, and
    never clip an input placeholder or force horizontal page scroll.

## 1. Canonical Band Anatomy (Top to Bottom)

| Band | Contents | Rules |
| --- | --- | --- |
| **B0 — Header & filter** | Single-row title + count + `<= 1` `<imp-filter-box>` + sort/overflow + hoisted `[+, refresh]` | Never stack a 4–7 row pre-table toolbar (which leaves `0` rows visible at `443×511`). Put active filter chips inline as slim removable `<imp-chip removable>` pills only when active. |
| **B1 — Conditional cues** | Out-of-filter notice or truncation/staleness banner (hidden when nominal) | Only rendered when needed: e.g., *"Selected item is outside the current filter"* + `Reset filters`, or warm-error `<imp-callout tone="danger">`. Zero resting vertical height when nominal. |
| **B2 — Primary list or table** | `<imp-table>` (multi-column comparison) or `<imp-list>` + `<imp-row>` (single-entity scan) | Virtualize large sets (`<imp-table>`, `<imp-list>`, or `attachVisibleListVirtualizer` / `createVirtualizer`). Disclose bounded loads (`latest N loaded` / `showing N of M`) with `imp-load-more`. |
| **B3 — Canonical detail** | On-demand `<imp-split>` pane / `<imp-drawer>` (desktop/foldable) or `<imp-sheet>` (mobile) | `0px` and `inert` when nothing is selected. Reuse the entity's single canonical drawer/pane; never build a second summary drawer for the explorer. |

### Choosing `<imp-table>` vs. `<imp-list>`

-   **Use `<imp-table>`** when users compare `>= 2` aligned attributes across
    rows, sort by column, resize columns, edit cells, or copy TSV
    (`table.copy_tsv`).
-   **Use `<imp-list>` + `<imp-row>`** when rows are primarily scanned by title
    + status + 1–2 metadata cues (directories, drafts, saved views, agents).
    Use `attachRowDisclosure` (`clients/web/components/row_helpers.ts`) for inline L1
    details without nested interactive elements.
-   **Avoid `<imp-select>` for huge catalogs:** Never dump thousands of rows
    into an eager `<imp-select>` (which freezes the main thread). Use a
    bounded, searchable `<imp-filter-box>` + virtualized `<imp-list>`.

## 2. Column Budgets & Scannable Density

-   **Desktop column budget:** `<= 6` visible columns by default (1 primary
    identifier, 1 status/category, 2–3 key numeric/comparison columns, 1
    compact timestamp or trailing action). Move extra attributes into the
    canonical detail drawer or an inline disclosure — never ship a 12-column
    horizontal-scroll spreadsheet by default.
-   **Mobile data-point budget:** `<= 3` data points per row (title, primary
    status or metric, compact age/secondary cue) across `<= 2` lines
    (`<= 56px`).
-   **Row height & padding:** `<= 40px` (1 line) on desktop, `<= 56px` on
    mobile, hairline-separated with `--imp-border-subtle` / `--imp-border`,
    `var(--imp-space-0h)` to `var(--imp-space-1)` block padding and
    `var(--imp-space-2)` to `var(--imp-space-3)` inline padding. Keep read-only
    `<imp-badge>` pills `20-24px` tall.
-   **Alignment & numerals:**
    -   Start-align (`text-align: start`) text, identifiers, and status badges.
        Never end-align multi-line prose.
    -   End-align (`text-align: end`) numeric columns (counts, rates,
        percentages, durations, costs, latencies) and apply
        `font-variant-numeric: tabular-nums` so live updates never jitter.
    -   Keep compact timestamps, badges, and `value + unit` pairs on one line
        with `white-space: nowrap`. Isolate paths and signed numbers with
        `direction: ltr; unicode-bidi: isolate`.
    -   Set `min-inline-size: 0` on flex/grid cells so long identifiers never
        push sibling columns or actions out of bounds.
-   **Mathematical reconciliation:** For grouped/rollup tables, enforce
    `Σ(unique children) == rollup` from the exact deduplicated child set under
    the active scope (never double-count aliases). Keep one unit and one time
    window per column (`Mine 1h`, `All 1h`), and keep error buckets disjoint
    (`Capacity 429`, `User 429`, `5xx`).

## 3. Search, Filtering & Zero Clipped Placeholders

-   **One unified filter box per view:** Use `<= 1` `<imp-filter-box>` (with
    `shortcuts` for structured facets like status, owner, or lane). Never
    scatter 3–5 parallel filter dropdowns beside a search input.
-   **Visually enclose scope:** Place the filter bar inside (or directly atop)
    the exact list/table it filters. Never place a filter chip floating
    awkwardly above a bottom chat composer.
-   **Never clip placeholders:** Placeholders belong to the **never-truncate**
    tier. Author short, concrete placeholders that fit comfortably at `375px`
    and in a `600px` split pane (e.g., `Filter tasks…`, `Search views…`, not
    `Search by title, owner, tag, status, or repository path…`). Give the
    input enough `min-inline-size` (or expand on focus/tap via
    `<imp-filter-box>`) so measured text width never exceeds the input's inner
    box.
-   **Two-stage `Escape` unwind:** First `Escape` clears the active query
    (keeping focus); second `Escape` closes/collapses the filter box or
    unwinds the open detail pane.
-   **Shareable URL state:** Sync active filter query, facets, grouping, sort,
    tab, and selected `row-key` to URL query parameters via
    `history.replaceState` so reloads, Back, and shared links reproduce the
    exact slice.
-   **Disable unavailable filters honestly:** When a facet lacks backing data,
    disable it with an explanatory `title` rather than returning a misleading
    empty list.
-   **Plain-English catalog nouns:** Label user-facing saved views as *"view"*
    (never *"class"* or *"New View Class"*), and keep *"Catalog"* vs.
    *"Dashboard"* distinctions self-explanatory from one glance.

## 4. Sorting, Selection & Live SSE Stability

-   **Sort by the visible value:** Column headers sort on the exact quantity
    rendered in that column. Always pin `null` / missing / untracked values to
    the **bottom** regardless of ascending or descending order. Show active
    sort direction (and rank for multi-sort, e.g., `1. Usage ↓`) clearly.
-   **Honest missing cells:** Render verified `0` as `0`, and missing data as
    "—", "— (untracked)", "— (no telemetry)", or "— (shared pool)". Never
    coerce `null` or `NaN` to `0`.
-   **Selection & out-of-filter preservation:** Highlight the selected row with
    `aria-selected="true"` and `var(--imp-state-selected)`. If a user applies a
    filter that hides the currently selected row, keep the selection intact in
    the sibling detail pane and show the compact B1 out-of-filter notice with
    `Reset filters`.
-   **Keyed patching on SSE:** Provide a stable `row-key` on `<imp-table>` (or
    `itemKey` on `<imp-list>`, or `reconcileKeyed` from `clients/web/core/reactive.ts`)
    and skip unchanged snapshots so untouched rows retain DOM identity, focus,
    hover, scroll position, and expanded disclosures. Never reset `selectedId`,
    sort, or active filters on background Store events.
-   **Text-selection safety:** Check `hasActiveTextSelection`
    (`clients/web/components/row_helpers.ts`) before treating a row click as navigation
    so users can copy text cleanly.

## 5. Empty, Loading, Error & Truncated States

Keep states mutually exclusive — never show `<imp-skeleton>` or `loading`
alongside an error banner:

| State | Presentation | Recovery / Action |
| --- | --- | --- |
| Cold `loading` | Height-matched `<imp-skeleton>` (`120ms` delay) in `data-slot="loading"` | Only when `!error && !hasLkg`; match row height (`CLS <= 0.01`). |
| Truly `empty` | `<imp-state-card kind="empty">` (`role="status"`) | Plain-English reason + `<= 1` create CTA if the user can add records (none if read-only). |
| Filter-`empty` | `<imp-state-card kind="empty">` naming active filter / hidden count | Single `Clear filters` (or `Clear search`) button. |
| Cold `error` | `<imp-state-card kind="error">` (`role="alert"`) | Plain-English cause + `Retry`. |
| Warm `error` | Retain LKG rows + `<imp-callout tone="danger">` in B1 | Plain-English cause + `Retry`; keep existing rows browsable. |
| `offline` / `stale` | Retain LKG rows + `completeness="stale"` / `Data as of` (cold: `<imp-state-card kind="offline">`) | Queue `two-way` edits as `(queued)`; disable `one-way` (`E_OFFLINE_ONE_WAY`). |
| Bounded / truncated | Quiet footer/header cue (`latest 100 loaded` or `100 of 420`) | `Load more` (`imp-load-more`); set `total-known` / `totalExact` on `<imp-list>`. |

## 6. Responsive Shifts (Mobile-First, First-Class Foldable & Desktop)

-   **Mobile (`375×812`, `443×862 @2.44x`):** Shift wide tables cleanly into
    compact `<= 56px` 2-line `<imp-row>` items (`<= 3` data points) or, for
    structured sub-tables where every field matters, 2-column key/value grid
    rows using `td::before { content: attr(data-label); }` under
    `@container (max-inline-size: 32.5rem)`. Never wrap each row in a bloated
    nested bordered card. When a dense numeric matrix genuinely must scroll
    horizontally, pin the identifier column and set
    `overscroll-behavior-x: contain; overscroll-behavior-y: auto;
    touch-action: pan-x pan-y` with `0px` outer page overflow.
-   **Mobile keyboard-up (`443×511 @2.44x`):** Keep B0 to a single row so at
    least 3–4 matching rows stay visible while typing into `<imp-filter-box>`.
    Verify the placeholder and clear button stay unclipped and reachable.
-   **Unfolded foldable (`851×785 @2.44x`):** Render a real 4–5 column
    `<imp-table>` with zero horizontal scroll (not a stretched mobile card
    stack), opening the selected record in a trailing `<imp-drawer>`.
-   **Split-pane (`600px` `@container`):** Use
    `@container (max-inline-size: 40rem)` to drop low-priority secondary
    columns (keeping 3–4 crisp columns or shifting to compact 2-line rows)
    while retaining fine-pointer `24-34px` controls and `<= 40px` single-line
    rows where they fit.
-   **Desktop (`1440×900`) & tall desktop (`1680×1822`):** First-class
    `<= 6`-column `<imp-table>` with sticky opaque header (sealed against
    subpixel seams), `<= 40px` rows, inline `<imp-sparkline>` or `<imp-meter>`
    where helpful, and a docked `<imp-split>` canonical detail pane (`0px`
    when unselected). On `1680×1822`, let the single bounded scroller display
    dozens of rows cleanly alongside the full docked detail view.

## 7. Primary Primitives

`<imp-table>`, `<imp-list>`, `<imp-row>` (+ `clients/web/components/row_helpers.ts`),
`<imp-filter-box>`, `<imp-chip>`, `<imp-toolbar>`, `<imp-badge>`,
`<imp-section>` (`sticky`), `<imp-scroll>`, `<imp-split>`, `<imp-drawer>`,
`<imp-sheet>`, `<imp-state-card>`, `<imp-callout>`, `<imp-skeleton>`,
`<imp-menu>`, `<imp-button>`, and `clients/web/core/virtual.ts`.

## 8. Failure Traps to Reject

-   Multi-row pre-table filter stacks leaving `0` rows visible at `443×511`.
-   Parallel filter dropdowns beside `<imp-filter-box>`, or raw `<select>`.
-   Clipped search placeholders at `375px` or `600px` split width.
-   Sorting `null` values to the top, or coercing missing values to `0`.
-   Losing selection/scroll/expanded state on SSE refresh, or hiding an active
    selection with no out-of-filter cue.
-   Eagerly mounting thousands of options inside `<imp-select>`.
-   Nested/duplicate confirmation modals on delete, or calling a view a
    *"class"*.
