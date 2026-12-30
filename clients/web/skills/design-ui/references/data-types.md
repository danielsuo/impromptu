# Reference: Data-Shape to Representation Matrix

Choose the visual encoding from the **data shape and user question**, never
from decoration. Grounded in perceptual-ranking research (aligned position on a
common scale > unaligned position > length > angle/slope > area >
lightness/hue) and semantic-layer discipline: one formula, one grain, one unit,
one denominator, and one freshness timestamp per metric.

## 1. Primary Data-Shape Matrix

| Data Shape | Canonical Presentation | Interaction | Honesty, Unit & Null Rule | Never Do This |
| --- | --- | --- | --- | --- |
| **1. Scalar KPI, counts & badges** | `<imp-kpi>` (headline, optional `data-slot="sparkline"`), `<imp-badge>` (discrete integer count, `tabular-nums`) | Clicking any count/badge filters to the **exact** `N` items it counted | One shared count fn across badge/chevron/tab/table; state leaf vs. container; set `unit`, `delta`, `delta-label`, `polarity` (`up-good \| up-bad \| neutral`), `completeness` (`exact \| partial \| stale \| unknown`); disclose `latest N loaded`; `Σ(parts) == total` | Naked integer with no unit/window; show `0` when missing; show `1` badge with `0` rows; keep stale `@` sigil after widening meaning; truncate KPI value |
| **2. Ratio, quota & comparison** (`mine` vs. `total` vs. `limit`) | `<imp-meter>` (bounded ratio), `clients/web/components/dial_helpers.ts` (nav `%` gauge), aligned 2-col `<imp-table>` or inline `mine / total` (`% of cap`) | Sort by visible column; hovering/selecting a row coordinates with linked `<imp-plot>` | Name **every** `%` denominator (`16% of your 25% cap`, `4% of pool`) and **who** (account across all clients vs. workspace vs. pool); when `max <= min`, force `tone="neutral"` and omit thresholds; set `format="percent"` (or `bytes` / `unit`) | Put a `%` in `ChromeIndicator.count` (sums into `More`!); separate `Mine` and `All` across scroll; mix windows (`Mine 5m` vs. `All 1h`); paint `0 B` as `danger`; *"Pool overloaded 0%"* |
| **3. Time-series, burn & sparkline** | `<imp-plot>` (`line` / `area` + `rule` / `band` thresholds, `sync-key`), `<imp-sparkline>` (`8..60` pts, `kind="line \| area \| bar"`, optional `threshold`) | Scoped time-window chips enclosed inside chart band; `brush="x"`; hover/tap crosshair (freeze live updates via `streamLocked`); CSV export + upstream link | Default `linear` Y (`0` baseline for `area`/`bar`); `gapMs` breaks on outages; explicit unit & window (`req/min`, never mixed with `req/day`); nav dial pinned to fixed short window (e.g., `5m`) | Bridge outages with straight lines; divide `1h / 15` to fake `4m`; dual independent Y-axes; `preserveAspectRatio="none"`; use `<imp-sparkline>` where exact axis reading is needed |
| **4. Categorical status & hold** | `<imp-badge dot>` (shape + label + tone) over orthogonal states: `waiting_on_dep`, `held_external`, `awaiting_decision`, `failed_parked`, `cancelled`, `auto_handling` | Tap opens reason + blocker/dep links (and `<= 1` recovery action if human-owned) | Reserve `warn`/`danger` for **human-actionable** problems; calm `neutral`/`info` for `waiting_on_dep`, `held_external`, `auto_handling`; `"active"` = live now (never 24h-seen); *"Auto-Fixing"* requires real `execution_id` | Show `Blocked` + `Readiness: Ready`; call external waits *"parked after repeated failures"*; map `cancelled` to `todo`; color-only status without label/shape |
| **5. Timestamp, duration, freshness & paths** | `clients/web/core/format.ts` (`formatDate`, `formatRelativeTime`, `formatDuration`), `tabular-nums`, `white-space: nowrap` on compact cells | Hover/tap reveals exact absolute timestamp + timezone; 1-tap copy for full path/ID | Human durations (`2d 9h`, never `3412m`); **separate** `Data as of` (sample age) from `Checked` (HTTP fetch); middle-truncate paths keeping filename; isolate with `direction: ltr; unicode-bidi: isolate` | Split date/time onto 2 lines; *"Updated just now"* above *"Stale · 17m ago"*; scramble RTL `%0` / `1%>`; tail-truncate file paths hiding the leaf |
| **6. Hierarchical, tree & DAG** | 1-row stage chevrons (pipeline); collapsible indented hairline tree (`<imp-section>` / `<imp-row>`); compact DAG with top + per-node blocker summary | Tap chevron -> filters 1:1 table; tap DAG node -> expand **in place** with explicit `Open` link; recursive collapse | Color a chevron only on a stage problem; preserve expanded keys across SSE; show explicit *Blocked by* / *Blocks* with clickable links; leaf-only progress (`leaf_done / leaf_total`) | 5 chevrons over 4 mismatched buckets; navigate away on first node tap; cryptic `17 gates · 30 open edges (0 cut)` jargon |
| **7. Prose, Markdown & agent spec** | **L0/L1:** plain-English `<imp-markdown>` summary (what, why, impact, downside), capped at `var(--imp-measure)`. **L2:** collapsed `<imp-section title="Technical details">` | L2 collapsed by default (`lazy` when large); 1-tap expand; copyable raw IDs inside L2 | Never print raw UUIDs, agent watermarks, raw Store tags, or backend filenames (`store.db`) in L0/L1; start-align all multi-line prose | Render raw unparsed `**` / `###`; spend half a mobile `Why:` line on a UUID; right-align a multi-line `blocked_reason` in a metadata column |
| **8. Tabular & exact lookup** | `<imp-table>` (`<= 6` desktop cols) or `<imp-list>` + `<imp-row>` (`<= 3` mobile data points); `<imp-progress>` for determinate completion | Sort by visible column (`null` pinned last in both directions); `<= 1` `<imp-filter-box>`; keyed selection + out-of-filter cue; TSV copy | Start-align text/status, end-align `tabular-nums` numbers; 1 unit + 1 window per column; disjoint error buckets (`Capacity 429`, `User 429`, `5xx`); `Σ(unique children) == rollup` | 12-col default horizontal scroll; sort `null` to top; coerce `null`/`NaN` to `0`; fold `5xx` and `429` into one `%` |
| **9. Diffs, logs & evidence** | `<imp-diff-view>` (diffs), `<imp-code-block>` (logs/TOML/CLI), safe-URL evidence `<imp-chip>` / links (`isSafeUrl`) | Expand context/hunk, copy button (`imp-copy`), jump to source; unsafe/protocol-relative URLs render as plain text | Keep the **actual error tail** (exit code + failing line) visible; show full `detail` breakdown on findings + already-open linked tasks | Clip right after `exited…`; hide `p90` breakdown or open linked tasks behind `Create task`; bury diff under 3 rows of chrome |
| **10. Decisions, binary & actions** | Decisions: `<imp-decision-card>`. Live boolean: `<imp-switch>`. Form boolean: `<imp-checkbox>`. Actions: `<imp-button>` + `<imp-confirm-gate>` (`one-way`) | `Choose`, `Ask a question` (non-resolving), `Other direction`, `Ping lead`, `Snooze`; bind `<imp-button>` to `imp-action` | Primary highlight strictly on `recommended_option_id` FK (`0` primary if none); explicit `door` (`read \| two-way \| one-way`); `<= 1` primary CTA/region; resolving vs. non-resolving `0 ms` | Truncate options; `"Accept default"`; default `options[0]` to primary; collapse a question into `resolved`; use `<imp-switch>` for deferred submit or `one-way` delete |
| **11. Live streaming & events** | `<imp-feed>` + `<imp-message>` (chat/trajectories); keyed signal patch (`reconcileKeyed`) + `createStableScrollBody` (live panels) | `0 ms` pending render; stationary `Jump to bottom` pill; `<= 25` DOM mutations per `900ms` idle SSE window | Deduplicate unchanged snapshots; inline `@agent looking…` before first token; distinguish `pending` / `queued (offline)` / `committed` / `failed` | Wipe DOM via `innerHTML` / `replaceChildren` on SSE; flash `messages -> empty -> messages`; flash *"Syncing…"* causing CLS |

## 2. Chart Encoding, Scales & Palette Rules (`<imp-plot>`)

Compose `<imp-plot>` marks (`line`, `area`, `bar`, `dot`, `rule`, `band`,
`rect`, `text`) over `clients/web/core/plot_math.ts` instead of writing bespoke
unverified SVG/canvas charts.

| Analytical Question | Mark & Scale | Palette Tokens | Reject |
| --- | --- | --- | --- |
| Change over time (`1..7` series) | `line` or `area`, `time` X, `linear` Y (`0` baseline for `area`), `gapMs` | `--imp-chart-1` to `--imp-chart-7`; `Other` = `--imp-chart-8` | Stacked area with `> 4` volatile series; `> 7` spaghetti lines |
| Compare categories / rank | `bar` (`0` baseline mandatory), sorted by measure (unless naturally ordered) | Single `--imp-chart-1` (or `--imp-accent` for focal bar) | Truncated bar baseline; pie/donut (`> 2` slices); unsorted nominal bars |
| Part-to-whole (`2..6` shares) | Sorted `bar`, `<imp-meter>`, or `<imp-table>` with `% of X` | `--imp-chart-1` to `--imp-chart-6`, tail `Other` in `--imp-chart-8` | 8-slice pie/donut; hidden changing denominator |
| Ordered magnitude / heatmap | `rect` or `dot` with explicit legend | `--imp-chart-seq-low`, `--imp-chart-seq-mid`, `--imp-chart-seq-high` | Rainbow ramps on continuous metrics |
| Deviation from target / zero | `bar` + `rule` at baseline (or `<imp-kpi delta polarity>`) | `--imp-chart-div-neg`, `--imp-chart-div-zero`, `--imp-chart-div-pos` + sign/`▲`/`▼` | Red/green-only encoding without sign or glyph |
| Correlation / distribution | `dot`, `bar` (histogram), `band`, `rule`; `linear` default | `--imp-chart-1` + `--imp-chart-selection` | Unlabeled `log`/`symlog`; overplotted opaque dots without binning |
| Thresholds & axes | `rule` + `band` overlays, quiet gridlines | `--imp-chart-axis`, `--imp-chart-grid`, `--imp-chart-breach-warn`, `--imp-chart-breach-danger` | Decorative speedometers, 3D, radar/spider plots, dual Y-axes |

-   **When `log` or `symlog` is allowed:** Only when values span `> 2` orders
    of magnitude *and* the user is comparing multiplicative ratios; label the
    axis explicitly (e.g., `Latency (ms, log scale)`). Otherwise stay `linear`.
-   **Permanent series hues & status separation:** Assign each category a
    stable hue from `--imp-chart-1` through `--imp-chart-7` across filter
    changes and sibling charts. Keep status hues (`--imp-ok`, `--imp-warn`,
    `--imp-danger`, `--imp-info`) reserved for semantic state and breaches,
    never as arbitrary category colors.
-   **Small multiples over dual axes:** When two series have incompatible units
    (e.g., `req/min` and `ms`), stack or grid two `<imp-plot>` panels in
    `<imp-grid>` sharing `sync-key` and an aligned `time` X-axis.
-   **CVD & high-contrast safety:** Pair every status or polarity color with a
    text label, `<imp-icon>`, dash/shape cue, or signed glyph (`+12% ▲`,
    `-4% ▼`) so deuteranopia, protanopia, and `forced-colors: active` stay
    unambiguous.

## 3. Formatting, Nulls & Bidi Hygiene

Reuse `clients/web/core/format.ts` instead of ad-hoc `.toFixed()` or regex formatters:

-   **Numbers & quantities:** `formatNumber`, `formatCount`, `formatSI`,
    `formatBytes`, `formatRate`, `formatPercent`, `formatValue`.
-   **Time:** `formatDuration` (produces human units like `2d 9h`),
    `formatDate`, `formatRelativeTime` (backed by `Intl` formatting).
-   **Safety:** `isSafeUrl` before binding any user/Store URL to `href`/`src`;
    `escapeApprovalText` before rendering untrusted strings inside
    `<imp-confirm-gate>`.
-   **The four missing-value distinctions:**
    1.  `0` — **verified zero** (telemetry ran and measured zero).
    2.  "— (no telemetry)" — endpoint/source is not instrumented or returned
        no sample.
    3.  "— (untracked)" — specific sub-counter (e.g., per-user `429`s) is not
        tracked.
    4.  "— (shared pool)" — item-level breakdown is absent, while the parent
        pool total exists (surface the pool total in the header or tooltip).
-   **`<imp-meter>` vs. `<imp-progress>` vs. `dial_helpers.ts`:**
    -   `<imp-meter>`: bounded scalar within a known range with thresholds
        (quota, disk, memory). Always guard `max <= min` with `tone="neutral"`
        and set `format` (`si`, `bytes`, `iec`, `duration`, `percent`, `rate`,
        `date`) or `unit`.
    -   `<imp-progress>`: completion toward a goal (`0..max`, or
        `indeterminate` for active unknown-length work), such as `2/11` leaf
        tasks or an upload.
    -   `clients/web/components/dial_helpers.ts` (`formatDialPctNumber`,
        `createDialStage`, `syncDialStage`): compact circular navigation `%`
        gauge (`ChromeIndicator.gauge`). Center the readout with
        `display: block; text-align: center; direction: ltr;
        unicode-bidi: isolate` — never `min-inline-size: 2ch; text-align: end`.
-   **`completeness` contract:** Set `completeness` (`exact`, `partial`,
    `stale`, `unknown`) on `<imp-kpi>`, `<imp-plot>`, and `<imp-list>` whenever
    data is sampled, truncated, cached past its freshness SLA, or incomplete.
-   **Live vs. historical clarity:** Reserve `"active"` / `"running"` strictly
    for processes running right now. Suffix historical counts with their window
    (`78 seen (24h)`).
