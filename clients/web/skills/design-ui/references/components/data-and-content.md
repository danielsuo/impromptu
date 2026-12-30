# Components: Data, Content & Feedback

Judgment guide for the **18** data-display, content, and state-feedback
`<imp-*>` components plus **4** companion helper modules in `clients/web/components/`.
For exact attributes, properties, slots, events, and WebMCP commands, read
`clients/web/dist/llms.txt` and `clients/web/dist/custom-elements.json` — never copy raw schemas
here. Pair with [data-types.md](../data-types.md) and
[copy-and-verbs.md](../copy-and-verbs.md).

## 1. Choosing the Right Data & State Primitive

- **Collections:** Exact multi-column lookup/comparison -> `<imp-table>`;
  1D keyed list (`> 50` items) -> `<imp-list>` + `<imp-row>`; bottom-pinned
  chat, activity, or agent trajectory stream -> `<imp-feed>` + `<imp-message>`.
- **Numbers & trends:** Headline metric with unit/delta -> `<imp-kpi>`;
  quantitative 2D chart -> `<imp-plot>`; inline axis-free micro-trend ->
  `<imp-sparkline>`; bounded capacity/quota ratio -> `<imp-meter>`; nav-chrome
  percentage gauge -> `dial_helpers.ts`; operation completion ->
  `<imp-progress>`.
- **Decisions vs. rows:** Scanning lists use dense `<imp-row>` (`<= 40px`
  desktop, `<= 56px` mobile). Human judgment items use `<imp-decision-card>`
  (exempt from the `40px` 1-line clamp so options and trade-offs stay legible).
- **Feedback states (mutually exclusive):** Cold loading -> `<imp-skeleton>`
  (region) or `<imp-spinner>` (inline); empty/error/cold-offline panel ->
  `<imp-state-card>`; persistent inline notice above live data ->
  `<imp-callout>`; transient action feedback -> `<imp-toast>` (see
  [inputs-actions-and-atoms.md](inputs-actions-and-atoms.md)).

## 2. Data, Content & Feedback Components (18)

| Component | Use For | Do NOT Use For (Prefer) | Composition Rules & Pitfalls |
| --- | --- | --- | --- |
| `<imp-table>` | Multi-column exact lookup, sorting, comparison, virtualized grid (up to 100k rows) | 1–2 field mobile lists (`<imp-list>` + `<imp-row>`); rotated key/value dumps | Set a numeric `TableColumn.format` (`number`, `compact`, `si`, `bytes`, `iec`, `percent`, `rate`, `duration`) or `align: 'end'` for end-aligned `tabular-nums` (`numeric: true` belongs only to `imp.view@1` `table` atoms, not TS `TableColumn`). Pass `QueryResult<T>` with `completeness`/`totalKnown` for partial caches. Sort by the *visible* column; fit `851×785` without horizontal scroll (`<= 6` desktop columns). |
| `<imp-list>` | Keyed Fenwick-virtualized 1D list (`> 50` items) with roving ARIA and `completeness` | Chat/activity streams (`<imp-feed>`); multi-column numeric tables (`<imp-table>`) | Pass `total-known` and `completeness` (`exact`, `partial`, `stale`, `unknown`) when truncated so the UI discloses partial counts honestly. Keep stable `itemKey`s across SSE ticks. |
| `<imp-row>` | Dense hairline list, popover, or settings row (`<= 40px` desktop, `<= 56px` mobile) | Full decision cards (`<imp-decision-card>`); 3–4 stacked metadata lines | Zero nested interactive controls. For expand + navigate, keep `<imp-row data-disclosure>` non-interactive (`interactive = false`) and wire `attachRowDisclosure` (see §3). |
| `<imp-kpi>` | Headline metric with `unit`, `delta`, `delta-label`, CVD `polarity`, `completeness`, and `data-slot="sparkline"` | Naked integers; tall stacked mobile card walls | Keep `<= 4-6` tiles in one compact row (horizontal chip strip on `443px`). Always set `unit`, window, and `polarity` (`up-good`, `up-bad`, `neutral`). Missing data renders as "—", never `0`. `completeness` uses `exact`, `partial`, `stale`, `unknown`. |
| `<imp-plot>` | 2D quantitative charts (`line`, `area`, `bar`, `dot`, `rule`, `band`, `rect`, `text`), `sync-key`, `brush` | Tiny inline word-sized trends (`<imp-sparkline>`); pie/donut (`> 2`), 3D, radar, or dual-Y charts | Default to linear Y (`0` baseline for `bar`/`area`). Set `gapMs` so outages break cleanly instead of bridging. Use `band`/`rule` for warn/danger thresholds; cap `<= 7` series (`+ Other`). Note `PlotCompleteness` is `complete`, `partial-cache`, `stale-offline` (distinct from `<imp-kpi>`/`<imp-list>`). Check unclipped ticks at `443px`. |
| `<imp-sparkline>` | Inline axis-free directional micro-trend (`8..60` points) in KPI or table rows | Exact value reading or threshold debugging (`<imp-plot>`) | Always pair with the current numeric value, explicit unit, and accessible `label`. Place inside `<imp-kpi>` as a direct child with `data-slot="sparkline"`. |
| `<imp-meter>` | Bounded ratio, quota, or capacity gauge (`role="meter"`, `warn-at`, `danger-at`) | Task/operation completion over time (`<imp-progress>`); unbounded counts (`<imp-kpi>`) | **Zero-span trap (`clients/web/components/meter.ts`):** when `max <= min` (`total <= 0`), set `tone="neutral"` and omit `warn-at`/`danger-at`, otherwise `0 >= 0` paints `danger`. `warn > danger` enables descending thresholds. Renders its own label/value header — do not duplicate a manual header above it. |
| `<imp-progress>` | Determinate or indeterminate linear operation progress | Static quota/capacity vs. threshold (`<imp-meter>`) | Never fake a determinate percentage for unknown-duration RPCs; omit `value` for indeterminate and always pair with `label`. |
| `<imp-feed>` | 10k+ variable-height bottom-pinned message, activity, or trajectory stream | Unordered filterable tables (`<imp-table>`); static settings lists | Starts at bottom with `overflow-anchor: none`, preserves sub-pixel scroll anchor, and rises with the mobile soft keyboard. Reuse for agent trajectories; never flash empty over cached messages on warm reload. |
| `<imp-message>` | Editorial chat/reply entry with `0px` resting action bar and provenance cues | Generic log lines or task rows (`<imp-row>`) | Keep author/timestamp placement consistent across consecutive and long messages. Check `hasActiveTextSelection` before treating a tap as thread drill-in. |
| `<imp-markdown>` | Sanitized GFM rendering (`isSafeUrl`, `@scope` donut, prefix-stable `streaming`) | Plain single-line labels or badges (use `textContent`) | **Attr mismatch:** DOM attribute is `src`, whereas the `imp.doc@1` wire prop is `markdown` (never `content`/`src`). Render formatted prose consistently across all task and detail surfaces so raw `**` or `###` never leaks. |
| `<imp-code-block>` | Syntax-highlighted code, CLI, TOML, or log snippet with `1.5s` copy (`COPY_FEEDBACK_MS = 1500`) | Unified/split diffs (`<imp-diff-view>`); short inline tokens (`<code>`) | Virtualizes automatically above `VIRTUALIZE_THRESHOLD = 500` lines. Enable `wrap` or isolate horizontal scroll (`overscroll-behavior-x: contain; overscroll-behavior-y: auto`) so it never traps vertical page scroll. Keep the error tail visible. |
| `<imp-diff-view>` | Lazy virtualized unified/split diff with hunks, blame, and line annotations | Static code or config blobs (`<imp-code-block>`) | Lazy-import only (`+0 B` cold root). Keep surrounding header chrome strictly to one row so diff lines own the viewport on mobile, `851×785`, and tall desktop. |
| `<imp-decision-card>` | Canonical lazy decision/triage card (headline, context, `if_ignored`, evidence, options, Q&A) | Ordinary task/list rows (`<imp-row>`); nested inside another bordered card | Use `renderCanonicalDecisionCard` (or `renderDecisionPacket`). Never hide context lines on mobile (`display: none`), never use unlabeled `icon-only` actions (`ui-decision-card-contract`), never truncate option labels, and highlight primary strictly on `recommended_option_id` (never `options[0]`; `0` primary if unset). |
| `<imp-state-card>` | Unified calm `empty`, `error`, and `offline` panel with `data-slot="actions"` CTA | Inline non-blocking warnings above live data (`<imp-callout>`); loading (`<imp-skeleton>`) | Use `kind` (`empty`, `error`, `offline`) and `title` (not `heading` or `state`). Always provide a concrete next-action CTA (`Retry`, `Clear filters`). Guard mutually exclusive with loading (`!error`). |
| `<imp-callout>` | Quiet tinted inline notice banner (pending restart, expiry, `if_ignored`) | Transient action confirmations (`<imp-toast>`); permanent decorative boxes | Place action/Dismiss buttons in `data-slot="actions"`. Deduplicate repeated banner copy. Never add a `3px` one-sided accent stripe on rounded boxes. |
| `<imp-skeleton>` | Zero-CLS `120ms`-delayed (`LOADING_DELAY_MS`) phase-synced loading placeholder | Warm reloads when cached LKG data exists (keep LKG visible!) | Match exact rendered row/card height (`CLS <= 0.01`). Never leave stuck after settle, and hide immediately when an error arrives. |
| `<imp-spinner>` | `120ms`-delayed calm inline activity indicator (PTR, compact busy cue) | Full-page or region initial loading (`<imp-skeleton>`); shifting inline text | Reserve a fixed slot so toggling causes `0px` layout shift. Diff-guard across SSE ticks so idle refreshes do not restart the indicator. |

## 3. Companion Helper Modules (4)

| Helper Module | Key Exports | Canonical Role & Pitfalls |
| --- | --- | --- |
| `row_helpers.ts` | `attachRowDisclosure`, `createDisclosureBody`, `createDisclosureState`, `reconcileDisclosureChildren`, `hasActiveTextSelection` | Wires non-interactive `<imp-row data-disclosure>` with non-overlapping sibling controls: column-1 toggle button (`aria-expanded`, `aria-controls`), `isSafeUrl`-gated open link, and `role="region"` panel (both `>= 44px` on coarse pointers). Preserves expanded keys across SSE ticks. Use `hasActiveTextSelection` before tap-to-open navigation. |
| `message_helpers.ts` | `displayMessageAuthor`, `syncMessageAuthor`, `selectMessageBody`, `attachMessageSelectScope`, `isUnoccupiedSurface`, `attachSurfaceLongPress`, `ATTENTION_SIGILS`, `ATTENTION_SIGIL_ORDER`, `classifyAttentionBucket`, `syncIconCountBadge`, `syncAttentionBadge`, `syncAttentionPair`, `syncAttentionBar`, `formatAttentionSummary` | Shared `<imp-message>` author/selection/long-press helpers and parallel `[icon + count]` attention-badge rendering. Reuse the exact same attention sigil and bucket classifier across topbar, rail, and rows so counts and icons never drift. |
| `dial_helpers.ts` | `formatDialPctNumber`, `createDialStage`, `syncDialStage` | Renders `[data-imp-dial]` circular percentage gauges (styled in `clients/web/components/icon.css`) for `ChromeIndicator.gauge` nav slots. Shows "—" for missing data and `0%` for verified zero. **Never** put a percentage in `ChromeIndicator.count` (it sums into the `More` overflow badge). |
| `listening_pill.ts` | `resolveListeningPill`, `createListeningPill`, `syncListeningPill` | Composes `<imp-badge data-imp-listening-pill>` (styled in `clients/web/components/badge.css`, `0` paired CSS) for compact `Listening · N` / `Paused · N` / `Offline · N` / `Degraded · N` status pills with CVD shape dots and `role="status"`. Shows "—" for `null` and `0` for verified zero. |

Related core helpers:

- **Formatting & safety** (`clients/web/core/format.ts`): `MISSING_VALUE` ("—"),
  `formatNumber`, `formatCount`, `formatSI`, `formatBytes`, `formatRate`,
  `formatPercent`, `formatDuration` (rounds to nearest unit, e.g. `3412m` ->
  `2d 9h`), `formatDate`, `formatRelativeTime`, `formatValue`,
  `escapeApprovalText`, and `isSafeUrl`.
- **Chart math** (`clients/web/core/plot_math.ts`): `computeContinuousDomain`,
  `computeSeriesStats`, `decimateM4`, plus `createPlotRingBuffer` /
  `isPlotRingBuffer` (re-exported by `clients/web/components/plot.ts`) for bounded
  streaming series.

## 4. Composition & Honesty Rules

- **Compare in place:** Keep `mine / total / limit` in aligned `<imp-table>`
  columns or one inline cell paired with `<imp-meter>`. Name every percentage
  denominator (`% of cap`, `% of pool`) and window.
- **Scoped chart controls:** Visually enclose time-window chips inside the
  `<imp-plot>` band they drive — never float them above unscoped health tables.
  Keep live nav dials (`dial_helpers.ts`) pinned to a fixed short window
  independent of the chart scrubber.
- **Three-layer disclosure:** Put plain-English `<imp-markdown>` summaries at
  L0/L1; tuck raw specs, tags, UUIDs, and long logs inside a collapsed
  `<imp-section>` at L2. Render each fact (such as `blocked_reason`) once per
  drawer, start-aligned — never right-aligned inside a narrow metadata column.
- **Zero-flicker SSE updates:** Patch lists, rows, and feeds with
  `reconcileKeyed` (`clients/web/core/reactive.ts`) and `applyMergePatch`
  (`clients/web/core/state.ts`). Deduplicate unchanged snapshots; never wipe containers
  with `innerHTML` or `replaceChildren` on SSE ticks.
- **Completeness enum discipline:** Do not mix completeness strings across
  components: `<imp-kpi>` and `<imp-list>` take `exact | partial | stale |
  unknown`, `<imp-plot>` takes `complete | partial-cache | stale-offline`, and
  `<imp-table>` reads `QueryResult.completeness` from `clients/web/core/state.ts`.
