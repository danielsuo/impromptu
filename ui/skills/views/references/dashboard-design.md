# Dashboard & Visualization Design Rules for Views

<!-- disableFinding(SNIPPET_EM_DASH) -->

Operational dashboards fail far more often from wrong perceptual encodings,
uncalibrated KPIs, cluttered hierarchy, and dishonest missing-data handling than
from missing decoration. Apply these rules—distilled from primary visualization,
dashboard, semantic-layer, and local-first malleable-UI literature and bound to
`specs/visual-style.md`, `ui/theme/tokens.css`, `ui/components/`, and
`ui/src/surface_verify.rs`—whenever designing or auditing a View.

--------------------------------------------------------------------------------

## 1. Literature Foundations: Adopted Rules vs. Rejected Anti-Patterns

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Source | Core Principle | Adopted Impromptu Rule | Reject Immediately |
|---|---|---|---|
| **Tufte** (*Visual Display of Quantitative Information*, *Envisioning Information*, *Beautiful Evidence*) | Maximize data-ink ratio; prefer small multiples and word-sized sparklines; keep units/scales explicit. | Quiet neutral surfaces (`--imp-bg`, `--imp-surface-1..3`, 60/30/10 restraint), `1px` `--imp-border` hairlines, `<imp-sparkline>` inline trends, aligned small multiples in `<imp-grid>`, mandatory `unit` + `explain`. | 3D charts, heavy shadows, decorative speedometers/gauges, card-inside-card chrome, naked numbers. |
| **Cleveland & McGill** (*Graphical Perception*, 1984) | Quantitative decoding accuracy ranks: *common-scale position > unaligned position > length > angle/slope > area > volume/lightness/hue*. | Encode primary quantities as aligned position or zero-based length (`bar`, `dot`, `line` in `<imp-plot>`); reserve hue for category (`--imp-chart-1..7`, graphite `--imp-chart-8`) or status. | Pie/donut charts for >2 categories, radar/spider plots, bubble areas for exact lookup, dual independent Y-axes. |
| **Few** (*Information Dashboard Design*, *Show Me the Numbers*, *Now You See It*) | Glanceable single-screen status requires clear target/baseline context and calm neutral ink until an exception occurs. | Three-band hierarchy (§3); pair KPIs with baseline/delta + `polarity="up-good\|up-bad\|neutral"` + `completeness`; reserve `--imp-warn` / `--imp-danger` for breaches. | Scrolling "wall of 20 equal-weight tiles", rainbow badges on nominal rows, KPIs with no comparison window or unit. |
| **Munzner** (*Visualization Analysis and Design*) | Nested model (*domain -> data/task abstraction -> visual/interaction idiom -> algorithm*); expressiveness + effectiveness. | Nail the entity grain and question before choosing atoms; map ordered values to `--imp-chart-seq-{low,mid,high}`, signed deltas to `--imp-chart-div-{neg,pos}`, categories to `--imp-chart-1..7` (`<= 7` + `Other`). | Picking a chart before defining row grain; rainbow ramps on continuous metrics; truncated bar baselines. |
| **Shneiderman** (*The Eyes Have It*, 1996) | *Overview first, zoom and filter, then details-on-demand.* | Summary KPI/status strip -> `<imp-filter-box>` / `<imp-plot brush="x">` narrowing -> responsive `<imp-split>` detail `<imp-pane>` (`0px` + `inert` when unselected) or mobile `<imp-sheet>`. | Dumping thousands of raw rows unfiltered; keeping an empty 35%-wide "Nothing selected" pane open. |
| **Wilkinson** (*Grammar of Graphics*), **Vega-Lite** (Satyanarayan et al., 2017) & **Observable Plot** | Orthogonal *data + transforms + marks + scales + guides + selections* beats brittle chart templates. | Compose `<imp-plot>` marks (`line \| area \| bar \| dot \| rule \| band \| rect \| text`) over `ui/core/plot_math.ts` scales (`linear \| log \| symlog \| time \| band \| ordinal`), explicit axis units, and `gapMs` missing-data breaks. | Interpolating straight lines across telemetry outages; unlabeled `log`/`symlog` axes; bespoke unverified canvas/SVG hacks. |
| **Heer & Shneiderman** (*Interactive Dynamics for Visual Analysis*, 2012) | Coordinate *specification*, *manipulation* (select, filter, link), and *provenance* (record, annotate, share). | Synchronize cross-view selection (`follows_selection`, `<imp-plot sync-key>`), persist `view_saved_filter` + `view_annotation`, keep LKG revisions, and surface freshness (`as_of_seq` / `as_of_ms`). | Isolated tiles that ignore filters; transient filters lost on reload; stale unlinked screenshots. |
| **Stolte, Tang & Hanrahan** (*Polaris / VizQL*, 2002) | Algebraic small multiples over typed *dimensions* and aggregated *measures* scale cleanly. | Separate grouping/filter dimensions from aggregated measures (`MetricAgg` or rollup rows); facet >7 series into small-multiple `<imp-grid>` tiles or grouped `<imp-table>` rows. | Plotting unaggregated raw events on noisy line charts; 15-line spaghetti charts; mixing incompatible units on one axis. |
| **Semantic / Metrics Layers** (dbt MetricFlow, Cube, LookML, Malloy) | Define metric formula, grain, filter, unit, and freshness once so every surface agrees. | Materialize shared rollups once in Store (`view_rollup` or plugin `[[tables]]`); enforce `explain-the-number` (`unit`, `explain`, `empty_label`, `'—'` missing value, `completeness`). | Copy-pasting divergent client-side aggregations across tiles; coercing `null`/`NaN` to `0`; dividing `1h` by `15` to fake `4m` rates. |
| **Morphic** (Maloney & Smith) & **Local-First Malleable UI** (Kleppmann; Ink & Switch *Cambria* / *Potluck*) | Live views should be directly movable, forkable, offline-capable, and safe to evolve or delete. | Store-canonical `ViewClass` + `ViewInstance` + `imp-ui-v2` IDB hydration, declarative `param_migrations` + LKG pinning, clone vs. fork, and 3-phase impact-audited deletion with `.trash/`. | Brittle code-deploy-only dashboards; `localStorage`-only canonical data; silent destructive deletes. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 2. Perceptual Encoding Selection Matrix

Choose the highest-ranked encoding that matches the user's question and data
shape:

<!-- disableFinding(LINE_OVER_80) -->

<!-- mdformat off(reason: standard GFM table rendering) -->

| Analytical Question | Data Shape | Canonical Atom / Component | Scale & Palette Rules | Avoid |
|---|---|---|---|---|
| **Single headline metric + status** | 1 aggregated measure (+ baseline/delta) | `metric_chip` -> `<imp-kpi>` (optional `sparkline` slot) | `unit`, `explain`, `empty_label`, `polarity`, `completeness`; `tabular-nums`. | Naked integer; truncated ellipsis; unlabeled `%`. |
| **Compact directional trend** | Ordered numeric series (`8..60` points) | `sparkline` -> `<imp-sparkline>` | `kind="line\|area\|bar"`, optional `threshold`, `unit`, `explain`. | Replacing an analytical axis chart when exact reading matters. |
| **Change over time** | Temporal X + `1..7` quantitative series | `chart` (`line` or `area`) -> `<imp-plot>` | `time` X, `linear` Y (`zero` baseline for `area`), `gapMs` breaks on dropouts, `--imp-chart-1..7`. | Stacked areas with >4 volatile series; bridging outage gaps. |
| **Compare categories / rank** | Nominal/ordinal dimension + measure | `chart` (`bar`) -> `<imp-plot>` or sorted `table` | `zero` baseline mandatory; sort by measure (unless dimension has natural order); horizontal labels when long. | Truncated bar baseline; pie/donut; unsorted nominal bars. |
| **Part-to-whole** | `2..6` shares summing to `100%` | Sorted `bar` `chart`, `<imp-meter>`, or `table` with `format: "pct"` | Disclose denominator in `explain`; verify `Σ(parts) == total`; collapse tail into `Other` (`--imp-chart-8`). | 8-slice pie chart; percentages with hidden changing denominator. |
| **Correlation / distribution** | 2 continuous measures or bucketed counts | `imp.doc@1` `<imp-plot>` (`dot`, `bar`, `band`, `rule`) | `linear` (or explicitly labeled `log`/`symlog` when spanning >2 orders of magnitude). | Unlabeled log scale; overplotted opaque dots without binning. |
| **Deviation from target / zero** | Signed delta (`-` vs. `+`) | `<imp-kpi delta polarity>` or `<imp-plot>` (`bar` + `rule`) | `--imp-chart-div-neg` / `--imp-chart-div-pos` + explicit sign/glyph (`▲`/`▼`/`—`). | Red/green-only encoding invisible under deuteranopia/protanopia. |
| **Exact lookup & multi-column audit** | Records with mixed text + numeric attributes | `table` -> `<imp-table>` | Virtualized rows, `numeric: true` right-aligned `tabular-nums`, explicit units in headers, TSV copy. | Unvirtualized 2,000-row DOM; left-aligned ragged numbers. |
| **Workflow stages / triage queues** | Records partitioned by `3..6` discrete states | `board` -> `<imp-grid>` + `<imp-section>` + `<imp-list>` | Explicit `lanes[]`, `empty_lane_label`, reversible `two_way` `move_action`. | >7 horizontal lanes forcing desktop horizontal scroll. |
| **Chronological messages / activity** | Authored events/posts with timestamps | `feed` -> `<imp-feed>` + `<imp-message>` | Keyed `row_key`, `author`, `timestamp`, `body`, `chips`, `unread`, `empty_label`. | Hand-rolled HTML chat cards or `list` losing feed semantics. |
| **Record inspection** | Single selected entity (`$selected`) | `kv` -> `<imp-section>` + `<imp-row>` (plus `<imp-markdown>` / `<imp-diff-view>`) | Explicit `format` and `empty_label` (`'—'`); mount in collapsible `detail` region. | Inline raw JSON dump as primary view. |

<!-- mdformat on -->

<!-- enableFinding(LINE_OVER_80) -->

--------------------------------------------------------------------------------

## 3. Three-Band Hierarchy & Density Budgets

1.  **Band 1 — Orientation & Narrowing (top):** Single-line view title,
    freshness/completeness cue (Store sequence / last sync / `stale-offline`),
    compact `filter_bar` (`<imp-filter-box>`, `<imp-select>`, `<imp-chip>`), and
    at most **`1`** solid `variant: "primary"` (`--imp-accent`) CTA per toolbar
    or region. Secondary triggers use `secondary`, `outline`, or `ghost`;
    irreversible actions use `confirm_gate` with `tone: "warn" | "danger"`.
2.  **Band 2 — Headline Summary & Primary Comparison (middle):** Up to **`4–6`**
    `metric_chip` / `<imp-kpi>` tiles in a single strip
    (`<imp-grid min-col-width="160px">`), above **`1–2`** focal visual regions
    (`chart`, `table`, `feed`, `list`, or `board`).
3.  **Band 3 — Details-on-Demand (split / drawer / sheet):** Inspector (`kv`,
    `<imp-markdown>`, `<imp-code-block>`, `<imp-diff-view>`, linked edges) bound
    via `select_as` -> `$selected` in a `detail` region (`0px` and `inert` when
    nothing is selected; `<imp-sheet>` on mobile).
4.  **Hard cognitive & visual caps:**
    -   `<= 5` primary visual regions per dashboard screen.
    -   `<= 6` KPI tiles per strip/region (enforced by `validate_view.py`).
    -   `<= 7` categorical series per `chart` (`--imp-chart-1..7`; aggregate
        remaining tail into `Other` on `--imp-chart-8`).
    -   `font-variant-numeric: tabular-nums lining-nums` on every KPI, counter,
        percentage, duration, timestamp, and numeric table cell (`numeric: true`
        for `compact`, `duration`, and `pct` columns).
    -   No visible text below `--imp-fs-2xs` (`11px`, scaled only when
        `--imp-text-scale < 1`); never ellipsis-truncate a KPI number; separate
        sub-sections with `1px` `--imp-border` hairlines and spacing rhythm
        rather than nested card boxes or decorative kickers/eyebrows.
    -   **Numeric vertical-density ceilings** (at `--imp-density: 1`,
        `--imp-text-scale: 1`; `specs/visual-style.md` §4.2, enforced by
        `validate_view.py` and `ui/tests/density_audit.ts`):
        -   Repeating `list`/suite/`table` rows: 1 line **`<= 40px`** desktop
            (`1440x900`; `<imp-table row-height>` `<= 40`), max 2 lines
            **`<= 56px`** mobile (`375x812`/`443x862`), `<= 2` inline
            `row_actions`, `<= 3` `feed` chips; move extra metadata to inline
            disclosure or the `detail` drawer/sheet (never 3–4 stacked lines).
        -   Single-row pinned top/section chrome (`<= 1` `filter_bar` per
            region, `<= 4` filters per `filter_bar`, `<= 1` `<imp-toolbar>` per
            container) leaving **`>= 65%`** mobile and **`>= 75%`** desktop
            viewport height for primary content.
        -   Read-only `<imp-badge>`/chips: **`20–24px`** painted height (avoid
            `size="lg"` inside `<imp-row>`/`<imp-list>`); no nested
            `<imp-state-card>` or `> 2`-deep `<imp-section>` boxes.
        -   Collapse passing, idle, and secondary `<imp-section>`s by default,
            match `<imp-skeleton>` heights to row heights (`CLS <= 0.01`), and
            relax pixel ceilings proportionally by
            `max(1, density) * max(1, textScale)`.
    -   Style strictly with the 44 public semantic `--imp-*` tokens
        (`ui/theme/tokens.css`) inside `@layer widgets` (`ui/theme/layers.css`:
        `@layer reset, tokens, base, components, widgets`) using logical CSS
        properties (`inline-size`, `padding-inline`, `margin-block`)—zero raw
        `#hex`, `rgb()`, `hsl()`, `oklch()`, or `!important`.

--------------------------------------------------------------------------------

## 4. KPI, Rollup & Five-State Honesty (`explain-the-number`)

-   **Mandatory disclosure quartet** on every `metric_chip`, `sparkline`, and
    `chart`:
    1.  `label`: concise noun phrase (`"Blocked Tasks"`, `"P95 Latency"`).
    2.  `unit`: explicit unit (`"tasks"`, `"ms"`, `"%"`, `"req/m"`, `"KiB"`).
    3.  `explain`: exact formula, filter, denominator, and time window
        (`"Active task nodes with status:blocked in primary Store"`).
    4.  `empty_label`: honest zero/empty text (`"0 blocked"`, `"— (no runs)"`).
-   **Rollup consistency:** Derive headline KPIs, chart points, and detail rows
    from the same bounded snapshot or canonical `view_rollup` / `[[tables]]`
    source so `Σ(visible breakdown) == headline rollup` (or explicitly disclose
    truncation/exclusion when `limit` caps rows).
-   **Missing vs. zero:** Render `null`, `undefined`, `NaN`, or uninstrumented
    metrics as `MISSING_VALUE` (`'—'`, `ui/core/format.ts`), never `0` or
    `"NaN"`. Break time-series lines across gaps (`gapMs`) and never divide
    coarse buckets to fabricate fine-grained rates.
-   **Completeness badges:** Surface `exact | partial | stale | unknown` on
    `<imp-kpi>` and `<imp-plot>` (`partial-cache` or `stale-offline` during
    offline cache reads).
-   **Five-state completeness for every data-bound region:**
    1.  *Loading:* `<imp-skeleton>` delayed by `LOADING_DELAY_MS = 120` ms (no
        sub-120 ms flash).
    2.  *Empty:* `<imp-state-card kind="empty">` (or non-empty `empty_label`)
        stating why it is empty and the next action (e.g., clear active filter).
    3.  *Error:* `<imp-error-boundary>` / `<imp-state-card kind="error">`
        keeping the last-known-good (LKG) snapshot visible with retry/revert.
    4.  *Offline / Stale:* Hydrate cached `imp-ui-v2` data with `stale-offline`
        completeness cue (no DOM blanking); render
        `<imp-state-card kind="offline">` only on cold cache miss (or cold
        offline `<imp-frame>` mount); disable `one-way` actions with an offline
        reason (`E_OFFLINE_ONE_WAY`).
    5.  *Populated:* Keyed, zero-flicker DOM updates on Store SSE ticks.

--------------------------------------------------------------------------------

## 5. Accessibility, Theme Parity & Mobile/Desktop Layout

-   **WCAG AA & theme parity:** Verify across `default`, `warm-paper`,
    `terminal`, and `terminal-one-dark` (light + dark), orthogonal
    `data-contrast="more"`, and `forced-colors: active`: `>= 4.5:1` body/label
    contrast, `>= 3.0:1` large headings, icons, control borders
    (`--imp-border-strong`), and `:focus-visible` rings (automated floor
    `>= 2.8:1` per `specs/visual-style.md`). Respect user-owned
    `--imp-text-scale` (`0.85..2`), numeric `--imp-density` (`0.8..1.25`;
    `DENSITY_PRESETS`: `0.85` compact, `1` default, `1.15` comfortable — never
    `[data-density]` CSS selectors), `dir="ltr|rtl"`, and
    `prefers-reduced-motion: reduce` (`--imp-motion-scale: 0`).
-   **Color-vision-deficiency (CVD) safety:** Never rely on hue alone—pair
    `--imp-ok`, `--imp-warn`, `--imp-danger`, and `--imp-info` with text labels,
    `<imp-icon>`, or directional polarity glyphs (`▲` / `▼` / `—`).
-   **Keyboard & semantic fallback:** Full `Tab` and roving-arrow navigation,
    two-stage `Escape` on filters (clear query -> unwind/close), `0ms` daily
    keyboard response, zero nested interactive controls inside `<imp-row>`, and
    clean `imp.markdown@1` (`<imp-markdown>`) fallback for semantic-text/AT and
    headless readers.
-   **Responsive tiers (`ui/core/focus.ts` `ViewportTier`):**
    -   `wide` (`>= 1280px`) & `medium` (`>= 1024px`): multi-column `<imp-grid>`
        +   side-by-side `<imp-split>` master/detail.
    -   `compact` (`>= 768px`, `< 1120px` drawer-trail): `<imp-grid>` clamps
        `col_span` to `activeColumns`; `<imp-split>` collapses detail into a
        drawer without reparenting DOM or mutating desktop spans.
    -   `mobile` (`< 768px`): single-column stack / `<imp-nav-stack>` +
        `<imp-sheet>` detail, `>= 65%` primary-content height, `<= 56px`
        2-line rows, `>= 44x44px` coarse-pointer hit targets on every
        action/filter/move/remove trigger via whole-row tap, `::after`
        hit-slop, or `forced-colors`-clean transparent-border `padding-box`
        rather than inflated row padding (compact read-only `<imp-badge>` stays
        `20–24px`), and `0px` horizontal overflow
        (`scrollWidth <= clientWidth`).

--------------------------------------------------------------------------------

## 6. Fast Pre-Ship UX Audit Checklist

-   [ ] Every `metric_chip`, `sparkline`, and `chart` has non-empty `label`,
    `unit`, `explain`, and `empty_label`.
-   [ ] `<= 5` primary regions, `<= 6` KPIs/strip, `<= 7` chart series, `<= 1`
    primary CTA/region, zero nested cards, zero pie/3D/dual-axis charts.
-   [ ] Bar/area baselines start at `0`; numeric columns set `numeric: true`;
    missing values show `'—'`; rollups reconcile with row totals.
-   [ ] Rows `<= 40px` desktop / `<= 56px` mobile (`<= 2` `row_actions`),
    `20–24px` read-only badges, `<= 1` `filter_bar`/region, `>= 65%` mobile /
    `>= 75%` desktop content height, passing/idle sections collapsed, `>= 11px`
    text, and decoupled `>= 44x44px` coarse hit targets.
-   [ ] Zero `#hex`/`rgb()`/`hsl()`/`oklch()`/`!important`; all 5 states
    handled; color paired with text/icon/glyph; `0px` overflow on mobile &
    desktop.
