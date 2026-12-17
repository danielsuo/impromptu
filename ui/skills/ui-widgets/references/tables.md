# Widget Reference: Reconciled Data & Rollup Tables

Operational tables in Impromptu must reconcile mathematically with their summary
KPIs and parent rollups, stay scannable at high density, and preserve selection
across filtering, sorting, and live SSE refreshes.

## 1. Mathematical & Scope Reconciliation

-   **Child-sum invariant (`Σ(variants) == rollup`)**: When a table supports
    grouped or rolled-up views (e.g., `Cmd-Slot` or `Surface` headers over
    variant rows), compute the rollup from the exact deduplicated set of child
    variants shown under that scope—never double-count aliases or cross-provider
    variants, and ensure `Σ(unique_models.my_usage) == mine_usage_summary`.
-   **Disjoint error attribution**: Never fold `5xx` server errors, capacity
    `429`s, and user-quota `429`s into a single ambiguous percentage. Keep
    disjoint counters and explicit labels (`Cap 429`, `User 429`, `5xx`).
-   **Canonical scope & window labels**: Pair every metric with an explicit
    scope + window (`Mine 1h`, `Mine 24h`, `All 1h`) and explicit unit (`reqs`,
    `tok`, `tok/m`, `req/m`). Never leave bare numbers without units or mixed
    implicit time windows in the same column.

## 2. Honest Fallbacks (Never Fabricate `0`)

<!-- disableFinding(SNIPPET_EM_DASH) -->
-   When model-level remote telemetry is absent but bucket/pool telemetry
    exists, render `— (shared pool)` in the model cell and surface the pool
    total in the tooltip / pool header.
<!-- disableFinding(SNIPPET_EM_DASH) -->
-   When neither model nor pool telemetry is instrumented, render
    `— (no telemetry)` (or `— (untracked)` for untracked 429s).
-   Never divide a coarse window (`w1h / 15`) to fake a finer window (`15m`),
    and never render `0` when telemetry was unavailable
    (`errors_429_tracked === false`).

## 3. Typography, Alignment & Keyed Patching

-   **`tabular-nums` everywhere**: Apply `font-variant-numeric: tabular-nums` on
    all counts, rates, percentages, costs, and latencies so live updates never
    cause horizontal column jitter.
-   **Right-align numeric columns** (`class="num"`) and left-align identifier /
    status columns. Keep `overflow-wrap: anywhere` or ellipsis + `title` on long
    IDs inside `min-width: 0` cells.
-   **Cell-level diff signatures**: Stamp `tr.dataset.rowSig` and
    `td.dataset.cellSig` and reconcile rows via `reconcileKeyed` so untouched
    rows keep DOM identity, hover state, and `<details>` open state across SSE
    updates.

## 4. Sorting, Selection & Out-of-Filter Cues

-   **Sort by visible column**: Sort headers (`th`) and sort pills operate on
    the exact values rendered in the visible column (handling `null` / untracked
    values consistently at the bottom regardless of `asc`/`desc` direction).
    Show active sort rank and direction clearly (`1. Usage ↓`).
-   **Active row highlighting**: Mark the selected row with both
    `data-selected="1"` and `aria-selected="true"` plus a tonal selected surface
    (`--imp-state-selected` + accent inset border).
-   **Out-of-filter cue**: When a user selects an item and then applies a filter
    or search that hides it, keep the selection intact in sibling detail panes
    and render a non-blocking banner right below the toolbar
    (`[data-mobs-out-of-filter="1"]`: *"Selected `<item>` is outside current
    filter"* + **Reset filters** button).
-   **Responsive table collapse**: Under narrow containers
    (`@container (max-width: 520px)`), switch wide multi-column sub-tables to
    2-column key/value grid cards using
    `td::before { content: attr(data-label); }` instead of forcing horizontal
    page scroll.
