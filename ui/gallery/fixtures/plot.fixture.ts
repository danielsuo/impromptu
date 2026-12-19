// Dev-only gallery fixture for Flagship Exemplar #12: <imp-plot> (excluded from prod asset_manifest.json).
import { type ImpPlot, type PlotProps, createPlotRingBuffer, definePlot } from '../../components/plot';

export interface FixtureScenario {
  readonly id: string;
  readonly label: string;
  render(host: HTMLElement): HTMLElement;
}

export interface ComponentFixture {
  readonly id: string;
  readonly tag: string;
  readonly title: string;
  readonly cohort: 'E' | 'V0' | 'S';
  readonly scenarios: readonly FixtureScenario[];
}

const EPOCH_0 = Date.UTC(2026, 5, 1, 12, 0, 0);

function makePlot(props: PlotProps, attrs?: Readonly<Record<string, string>>): ImpPlot {
  definePlot();
  const plot = document.createElement('imp-plot') as ImpPlot;
  if (attrs) for (const [k, v] of Object.entries(attrs)) plot.setAttribute(k, v);
  plot.setProps(props);
  return plot;
}

export const plotFixture: ComponentFixture = {
  id: 'plot',
  tag: 'imp-plot',
  title: 'Plot',
  cohort: 'E',
  scenarios: [
    {
      id: 'telemetry-multi-series',
      label: 'Multi-series time telemetry (line + band + rule + text + gap + brush + CVD)',
      render(host) {
        const n = 48, t = new Float64Array(n), p50 = new Float64Array(n), p95 = new Float64Array(n);
        const lo = new Float64Array(n), hi = new Float64Array(n), base = new Float64Array(n);
        for (let i = 0; i < n; i++) {
          t[i] = EPOCH_0 + i * 60_000;
          const gap = i === 22 || i === 23;
          p50[i] = gap ? NaN : 42 + Math.sin(i * 0.25) * 9 + (i === 34 ? 26 : 0);
          p95[i] = gap ? NaN : p50[i]! + 24 + Math.cos(i * 0.18) * 6;
          lo[i] = gap ? NaN : p50[i]! - 7;
          hi[i] = gap ? NaN : p50[i]! + 7;
          base[i] = 50;
        }
        const el = makePlot({
          title: 'Request latency',
          tz: 'utc',
          brush: 'x',
          x: { type: 'time', label: 'Time (UTC)' },
          y: { unit: 'ms', label: 'Latency', grid: true },
          marks: [
            { type: 'band', data: { x: t, y: lo, y2: hi }, tone: 'accent' },
            { type: 'line', data: { x: t, y: p50 }, label: 'p50' },
            { type: 'line', data: { x: t, y: p95 }, label: 'p95' },
            { type: 'line', data: { x: t, y: base }, label: 'baseline' },
            { type: 'rule', data: { y: [85] }, tone: 'warn', label: 'SLO 85 ms' },
            { type: 'text', data: { x: [t[34]!], y: [p50[34]!], note: ['Spike'] }, label: 'note' },
          ],
        });
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'diverging-stacked-bar',
      label: 'Diverging stacked bar + area',
      render(host) {
        const cats = ['Q1', 'Q2', 'Q3', 'Q4', 'Q5'];
        const el = makePlot({
          title: 'Net throughput delta',
          x: { type: 'band' },
          y: { format: 'si', unit: 'ops/s' },
          marks: [
            { type: 'bar', data: { x: cats, y: [120, 180, -60, 210, 150] }, stack: true, label: 'ingress' },
            { type: 'bar', data: { x: cats, y: [-45, 65, -90, -30, 80] }, stack: true, label: 'egress' },
            { type: 'bar', data: { x: cats, y: [30, -55, 110, 40, -70] }, stack: true, label: 'replay' },
            { type: 'rule', data: { y: [0] }, tone: 'muted' },
          ],
        });
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'area-dot-rect',
      label: 'Scatter + sequential heatmap (area / dot / rect)',
      render(host) {
        const cols = ['00h', '04h', '08h', '12h', '16h', '20h'], rows = ['west', 'central', 'east'];
        const xs: string[] = [], ys: string[] = [], vs: number[] = [];
        rows.forEach((r, ri) => cols.forEach((c, ci) => { xs.push(c); ys.push(r); vs.push((ri + 1) * 18 + ((ci * 13) % 41)); }));
        const el = makePlot({
          title: 'Regional utilization',
          color: { ramp: 'sequential', domain: [0, 100] },
          marks: [{ type: 'rect', data: { x: xs, y: ys, v: vs }, fill: 'v', label: 'util' }],
        });
        host.appendChild(el);
        return el;
      },
    },
    {
      id: 'log-symlog-linked',
      label: 'Linked syncKey pair (log + symlog) & streaming ring buffer',
      render(host) {
        const wrap = document.createElement('div');
        wrap.style.display = 'grid';
        wrap.style.gap = 'var(--imp-space-2)';
        const xs = Float64Array.from({ length: 24 }, (_, i) => i);
        const a = makePlot({
          title: 'Tail scale (log)',
          syncKey: 'gallery-sync',
          brush: 'x',
          y: { type: 'log' },
          marks: [{ type: 'area', data: { x: xs, y: xs.map((i) => (i === 0 ? -2 : 10 ** (0.12 * i))) }, label: 'tail' }],
        });
        const ring = createPlotRingBuffer(32, ['x', 'y']);
        for (let i = 0; i < 24; i++) ring.append({ x: i, y: (i - 12) ** 3 });
        const b = makePlot({
          title: 'Signed residual (symlog stream)',
          syncKey: 'gallery-sync',
          brush: 'x',
          y: { type: 'symlog' },
          marks: [
            { type: 'line', data: ring, label: 'residual' },
            { type: 'dot', data: { x: [4, 12, 20], y: [-512, 0, 512] }, label: 'anchors' },
          ],
        });
        wrap.append(a, b);
        host.appendChild(wrap);
        return wrap;
      },
    },
    {
      id: 'states',
      label: 'States (empty, loading, partial-cache, disabled, invalid)',
      render(host) {
        const wrap = document.createElement('div');
        wrap.style.display = 'grid';
        wrap.style.gap = 'var(--imp-space-2)';
        wrap.append(
          makePlot({ title: 'Empty', marks: [] }),
          makePlot({ title: 'Loading', marks: [] }, { 'aria-busy': 'true' }),
          makePlot({ title: 'Partial', completeness: 'partial-cache', marks: [{ type: 'line', data: { x: [0, 1, 2], y: [3, 7, 5] } }] }),
          makePlot({ title: 'Disabled', marks: [{ type: 'line', data: { x: [0, 1, 2], y: [2, 4, 3] } }] }, { disabled: '' }),
          makePlot({ title: 'Invalid', marks: [{ type: 'line', data: { x: [0, 1], y: [1, 2] } }] }, { 'aria-invalid': 'true' }),
        );
        host.appendChild(wrap);
        return wrap;
      },
    },
  ],
};

export default plotFixture;
