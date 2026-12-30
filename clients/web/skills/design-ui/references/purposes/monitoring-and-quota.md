# Purpose Blueprint: Monitoring, Health & Quota

Use this blueprint for telemetry dashboards, quota and usage views, service
observatories, status pages, and automated health-check suites.

-   **5-second question:** *"Am I healthy or in danger right now — and how close
    am I to each threshold?"*
-   **Primary action:** Usually `read-only` (spot a breach, compare against the
    limit, and drill into the failing suite, slot, or upstream source); when a
    breach is actionable, `<= 1` clear recovery action (`Retry`, `Run`, or open
    the linked task).
-   **Core invariant:** Calm until exception. Every number names its **unit,
    denominator, scope, window, and sample age** — and every widget showing the
    same metric uses the same formula and threshold-to-tone helper.

## 1. Three-Layer Progressive Disclosure

Operational dashboards fail when they dump 20 equal-weight tiles and raw logs
on the first screen. Structure every monitoring surface in three layers:

-   **L0 — Glance (above the fold):** Single-row status/KPI strip (`<= 4-6`
    compact `<imp-kpi>` tiles or chips) plus 1–2 focal `<imp-plot>` charts with
    shaded threshold bands and an aligned comparison `<imp-table>`. A cold
    reader immediately sees nominal vs. breached and headroom to the limit.
-   **L1 — In-place triage (preserves scroll & selection):** Failing or
    breached items/suites start **expanded** with their plain-English cause,
    full finding `detail` breakdown (e.g., `p90` / contributors), and any
    **already-open linked tasks** (so users never file duplicate tasks behind
    `Create task`). Passing, idle, and nominal suites start **collapsed by
    default** as `1`-line rows (`<= 40px` desktop / `<= 56px` mobile). Hide
    retired suites by default unless the user opts in to show them.
-   **L2 — Deep inspection (on demand):** Collapsed `<imp-section lazy>` or
    docked detail drawer/sheet containing raw `<imp-code-block>` logs (keeping
    the actual error tail and exit code visible), raw query/formula metadata,
    CSV export (`imp-export-csv` on `<imp-plot>`), and a direct `isSafeUrl` link
    to the upstream metrics backend.

## 2. Canonical Band Anatomy (Top to Bottom)

| Band | Contents | Rules |
| --- | --- | --- |
| **B0 — Header** | Single-row title + entity/slot `<imp-tabs>` + freshness cue + upstream source link + refresh | Keep to 1 row. Display sample age (`Data as of`) distinctly from fetch time (`Checked`). |
| **B1 — KPI strip** | **1-row** strip of `<= 4-6` `<imp-kpi>` tiles (chips on mobile) | Show `mine / total` or `value vs limit`, explicit `unit`, `delta` + `delta-label` + `polarity` (`up-good \| up-bad \| neutral`), and `completeness` (`exact \| partial \| stale \| unknown`). Zero duplicate cards repeating the same number. |
| **B2 — Scoped chart & comparison band** | Time-window `<imp-tabs variant="pill">` **visually enclosed inside** the band + 1–2 focal `<imp-plot>` charts + aligned `<imp-table>` | The time-window bar touches and borders **only** the charts/tables it actually drives — never hover it above unscoped health tables. Share `sync-key` across linked plots and coordinate row selection with the plot. |
| **B3 — Suites & findings** | Failing/breached `<imp-section sticky>` expanded; passing/idle collapsed by default | Use `attachStickySections` (`clients/web/components/section.ts`). Keep each suite row to 1 line on desktop (`<= 40px`), `<= 2` lines on mobile (`<= 56px`). |

### Cognitive-Load Budget

-   `<= 5` primary regions per view; `<= 4-6` KPIs in **one** row (never a
    vertical wall of tall stacked cards).
-   `<= 7` series per chart (`--imp-chart-1` through `--imp-chart-7`), folding
    the remainder into `Other` (`--imp-chart-8`), or faceting into small
    multiples inside `<imp-grid>`.
-   `1` canonical denominator per `%` (always named); `0` duplicate summary
    cards repeating a number already in B1 or the table header.
-   **Pin the live nav dial:** Keep any persistent navigation quota dial pinned
    to a fixed short window (e.g., `5m`), completely independent of the chart's
    interactive time-window scrubber.

## 3. Unambiguous Denominators, Ratios & Thresholds

-   **Always write `% of X`:** Never display a bare `16%` when multiple caps
    exist. Write `16% of your 25% cap` or `4% of pool`, and state **who** is
    measured (*"your account across all clients"* vs. *"this workspace"* vs.
    *"shared pool"*).
-   **Compare in place:** Put `mine`, `total`, and `limit` side-by-side in one
    inline cell (`mine / total`) or two adjacent aligned `<imp-table>` columns
    with `<imp-meter>`. Never split `Mine` and `All` into separate stacked
    cards across a scroll fold, and never mix windows in one comparison (e.g.,
    `Mine 5m` beside `All 1h`).
-   **One unit per column and axis:** Use explicit units (`req/min`, `tok/min`,
    `ms`, `MiB`) via `clients/web/core/format.ts` (`formatRate`, `formatBytes`,
    `formatPercent`, `formatSI`, `formatDuration`). Never mix `req/min` with
    `req/day`, and never divide a coarse window (`1h / 15`) to fabricate a
    finer `4m` rate.
-   **One threshold-to-tone helper:** A single `5%` value must never render red
    in one card and green in another. Share one pure function mapping value +
    threshold to `neutral | ok | warn | danger` across KPIs, meters, badges,
    and nav dials. Never print contradictory labels like *"Pool overloaded 0%"*.
-   **Disjoint error attribution:** Never fold `5xx` server errors, shared
    capacity `429`s, and user-quota `429`s into one ambiguous error percentage.
    Keep disjoint labeled counters (`Capacity 429`, `User 429`, `5xx`).
-   **Zero-capacity `<imp-meter>` guard:** When `max <= min` (e.g., `0 B` total
    swap), pass `tone="neutral"` explicitly and omit `warn-at` / `danger-at` so
    `0 >= 0` never paints `0 B` as `danger`. Always set `format="percent"` (or
    `format="bytes"` / `unit`) and use the meter's own `label` instead of
    duplicating a second header that overflows with raw byte integers.
-   **Ratios are never count badges:** Render navigation percentages with
    `ChromeIndicator.gauge` and `clients/web/components/dial_helpers.ts`
    (`formatDialPctNumber`, `createDialStage`, `syncDialStage`). Never write a
    percentage into `ChromeIndicator.count`, which draws a bare integer pill
    and sums it into the mobile `More` overflow badge.
-   **Linear scales & outage gaps:** Default `<imp-plot>` to `linear` Y scales
    (mandatory `0` baseline for `bar` and `area`; use `log`/`symlog` only when
    spanning `> 2` orders of magnitude and label the axis explicitly). Draw
    thresholds with `rule` and `band` marks using `--imp-chart-breach-warn` and
    `--imp-chart-breach-danger`. Set `gapMs` so telemetry dropouts render as
    visible breaks — never straight lines bridging an outage. Ban dual
    independent Y-axes and `preserveAspectRatio="none"` stretching.

## 4. Honest Freshness: Sample Lag vs. Fetch Time

HTTP polling freshness is **not** data freshness. A fast `200 OK` returning a
17-minute-old cached sample is stale.

-   **Separate the two timestamps:**
    -   **`Data as of` (sample age):** derived from the payload's `as_of` /
        `as_of_ms` timestamp (the newest real measurement).
    -   **`Checked` (fetch time):** when the client last polled the endpoint
        (secondary, shown in tooltip or quiet suffix only when distinct).
-   **Never contradict yourself:** Never print *"Updated just now"* in the
    header above *"Stale · 17m ago"* in a card. When sample age exceeds the
    staleness threshold, surface `completeness="stale"` and one calm
    `Data as of 17m ago` cue (with exact absolute timestamp + timezone on
    hover/tap).
-   **Reserve transient status width:** Do not flash inline *"Syncing…"* text
    that pushes sibling tabs or badges sideways (`CLS <= 0.01`). Keep a
    fixed-size spinner/indicator slot.
-   **Never mask missing data as `0`:** Distinguish verified `0` from missing
    telemetry using "— (no telemetry)", "— (untracked)", or
    "— (shared pool)" (when only pool-level metrics exist).

## 5. Live-Running vs. Historical-Window Counts

-   **`"Active"` / `"Running"` means live right now:** Never label a 24-hour
    seen-count as `"78 active"` when `0` workers or sessions are currently
    running.
-   **Name the window on historical counts:** Write `0 running · 78 seen (24h)`,
    `12 completed (7d)`, or `3 failed (1h)`. Keep live gauges and historical
    totals in separate cells or clearly separated labels, never merged into one
    badge.
-   **Reconcile rollups:** Enforce `Σ(unique children) == rollup` across
    grouped shared model slots and surfaces; never double-count aliases.

## 6. Zero Acronym Walls & Plain-English Labels

-   **Pass the Stranger Test:** Replace unexplained internal terms and codes
    (`dead`, `over floor`, `fair share` vs. `trigger limit`, `41% clean`, raw
    rule IDs, raw database filenames like `store.db`) with plain-English labels
    (*"Unresponsive"*, *"Above reserved share"*, *"41% passed without retry"*,
    friendly workspace/store name).
-   **Define unavoidable domain terms once:** Keep the label readable and put
    the exact formula (e.g., *"Throttle starts above 25% of shared pool over a
    rolling 5m window"*) in `<imp-tooltip>` or an inline L1 disclosure.
-   **Pair color with non-color cues:** Combine `--imp-ok`, `--imp-warn`,
    `--imp-danger`, and `--imp-info` with text, `<imp-icon>`, or explicit
    delta signs/glyphs (`▲` / `▼`) for color-vision-deficiency safety and
    `forced-colors: active`.

## 7. Primary Primitives

-   `<imp-kpi>` (optional `data-slot="sparkline"`), `<imp-plot>` (`sync-key`,
    `brush="x"`, `gapMs`, `completeness`, `streamLocked` on live hover/tap),
    `<imp-sparkline>` (`kind="line | area | bar"`), `<imp-meter>`,
    `clients/web/components/dial_helpers.ts`
-   `<imp-table>`, `<imp-grid>`, `<imp-tabs>`, `<imp-section>` (`sticky`,
    `lazy`, `attachStickySections`), `<imp-callout>` (`tone="info | success |
    warning | danger"`), `<imp-badge>`, `<imp-tooltip>`, `<imp-code-block>`,
    `<imp-state-card>`, `<imp-statusbar>` (compact persistent telemetry strip)

## 8. Responsive Composition (Mobile-First, First-Class Foldable & Desktop)

-   **Mobile (`375×812`, `443×862 @2.44x`):** Collapse B1 KPIs into **one**
    compact horizontal chip row (never tall stacked cards). Stack `<imp-plot>`
    charts vertically with a shared X-axis, `sync-key`, and unclipped tick
    labels. Keep `mine / total` side-by-side in one cell or two narrow aligned
    columns. Use `touch-action: pan-x pan-y` on any horizontal chip/table strip.
-   **Mobile keyboard-up (`443×511 @2.44x`):** When filtering suites or
    inspecting a finding sheet, keep the active filter and matching rows
    visible with `>= 1` row above the fold (no bloated multi-row pre-table
    header).
-   **Unfolded foldable (`851×785 @2.44x`):** Place all `4-6` KPIs on one
    balanced row, arrange 2 focal `<imp-plot>` charts side-by-side in a
    2-column `<imp-grid>` (with aligned Y-axis padding), and show the full
    comparison `<imp-table>` without horizontal scroll.
-   **Split-pane (`600px` `@container`):** Drop the 2-column chart grid to 1
    column and condense KPI tiles via `@container (max-inline-size: 40rem)`,
    keeping `mine / total` aligned and fine-pointer density intact.
-   **Desktop (`1440×900`) & tall desktop (`1680×1822`):** Compose a true
    single-screen control room — never a stretched mobile stack. Use a 1-row
    KPI strip, 2-column (or 3-column for compact small multiples) `<imp-grid>`
    charts with shared `sync-key`, the aligned `<= 6`-column `<imp-table>`
    directly alongside or beneath, and a docked `<imp-drawer>` / `<imp-split>`
    for selected-slot or finding detail (`0px` when unselected). On
    `1680×1822`, keep B1, B2 charts, the comparison table, and expanded B3
    breaches visible together without excessive empty whitespace or oversized
    chart heights (cap focal plot block size so aspect ratios stay crisp).

## 9. Failure Traps to Reject

-   Unscoped time-window chips floating above unscoped health tables.
-   *"Updated just now"* above *"Stale · 17m ago"*, or flashing *"Syncing…"*
    that shifts layout.
-   The same `%` painted red in one card and green in another, or missing
    `% of X` denominator.
-   *"78 active"* computed from a 24h window when `0` are running now.
-   Putting a `%` into `ChromeIndicator.count`, or painting `0 B` max as
    `danger` on `<imp-meter>`.
-   Log-scale defaults, dual Y-axes, bridged outage gaps, or `> 7` spaghetti
    series.
-   Keeping `"Loading…"` visible alongside an error callout.
