# Widget Reference: Multi-Segment SVG Charts

Impromptu renders crisp, zero-dependency inline `<svg>` charts via Layer-3
`ui/components/plot.ts` (`<imp-plot>`) and `ui/components/sparkline.ts`
(`<imp-sparkline>`) backed by `ui/core/plot_math.ts` rather than heavy canvas
bundles. Every SVG chart must handle sparse timestamps, quota resets, narrow
panes, and empty windows honestly.

## 1. Multi-Segment Curves & Reset Splits

-   **Break on missing samples (`null` / `!Number.isFinite(v)`)**: Never
    interpolate straight across gaps where no telemetry existed. Split points
    into contiguous segments (`segs`) and only build `<path>` lines/areas for
    segments with `sg.length >= 2`.
-   **Reset-drop splitting (`splitDropThreshold`)**: For cumulative/utilization
    series (like quota `% Used`), when consecutive points drop sharply by
    `>= splitDropThreshold` (e.g., a quota window reset from `92%` down to
    `4%`), close the previous segment and start a new one instead of drawing a
    fake diagonal cliff.
-   **Isolated & latest dot markers**: A segment of length `1` (`singletons`)
    draws no `<path>` line—render an explicit `<circle>` (`r="3.5"` when only 1
    point exists, `r="2.2"` otherwise) for every singleton plus the latest point
    (`lastPt`) so single observations remain visible.

## 2. Fixed Denominators & Axis Discipline

-   **Fixed `[0..100%]` bounds for bounded percentages**: Use
    `[0, 0.25, 0.5, 0.75, 1]` Y-axis gridlines (`yMax = 100`) on
    percentage/utilization charts so `5%` never looks visually identical to
    `95%`.
-   **Rounded auto-scale (`niceAxisMax`) for counts/rates**: Snap positive
    unbounded maxima to clean `[1.2, 2, 2.5, 5, 10] × 10^k` steps and keep an
    explicit `yUnit` label (`reqs`, `tok/m`, `%`) at the top-right of the plot.
-   **Shared X-domain for multi-series**: When series have unaligned sample
    timestamps (`points: [{ tsMs, value }]`), map `xForTs` across a single
    shared `[minTs, maxTs]` domain so curves stay temporally aligned.

## 3. `ResizeObserver` + `requestAnimationFrame` Hysteresis Guard

To keep crisp `1:1` SVG typography (no stretched text from CSS scaling), update
`viewBox="0 0 ${W} ${H}"` dynamically on container resize with strict guards:

```ts
let rafId = 0;
const observer = new ResizeObserver(() => {
  if (rafId) cancelAnimationFrame(rafId);
  rafId = requestAnimationFrame(() => {
    rafId = 0;
    if (!container.isConnected) {
      observer.disconnect();
      return;
    }
    const nextW = Math.round(container.clientWidth || container.getBoundingClientRect().width || 0);
    if (nextW < 180 || Math.abs(nextW - lastW) < 4) return;
    lastW = redrawSvg(container, nextW);
  });
});
observer.observe(container);
```

-   **Disconnect when detached**: Always check `container.isConnected` inside
    the `rAF` callback to prevent leaked observers after pane swaps.
-   **Minimum width & hysteresis (`< 180px`, `< 4px`)**: Ignore zero-width
    collapsed/hidden panes and sub-4px layout jitter.

## 4. Empty, Hidden & Performance Guards

-   **Explicit height floor**: Set `min-height: 80px` on `.imp-ts-svg` and
    fallback `W = 720` when initial `clientWidth < 180` so charts never collapse
    to `0px`.
-   **Zero-activity & all-hidden states**: When `visible.length === 0` or
    `rawMax <= 0` on non-percent plots, draw a muted zero baseline and centered
    label (`"All series hidden"` or `"0 activity in this window"`).
-   **Scale & motion budget**: Cap visible plotted groups at `<= 100` (fold long
    tails into summary/top-N series + legend toggles with `line-through` for
    hidden series), reconcile `<g>`/`<circle>` nodes via `reconcileKeyed`, and
    keep hover crosshair updates `< 16ms` (with zero `< 300ms` chart layout
    thrash).
