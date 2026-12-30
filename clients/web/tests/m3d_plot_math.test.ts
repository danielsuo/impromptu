/**
 * Deterministic Node unit, visual-fidelity, performance, and boundary suite for
 * `clients/web/core/plot_math.ts` (`@imp/core/plot-math`) and M3-D bundle/manifest invariants.
 */

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  computeContinuousDomain,
  computeSeriesStats,
  createBandScale,
  createContinuousScale,
  createLinearScale,
  createLogScale,
  createOrdinalScale,
  createPlotRingBuffer,
  createSymlogScale,
  createTimeScale,
  decimateDotBins,
  decimateM4,
  decimateRectAgg,
  ensureSortedIndices,
  findNearestPoint,
  inferScaleType,
  isBaselineSeriesName,
  isPlotRingBuffer,
  niceDomain,
  niceLinearTicks,
  niceTimeTicks,
  quantile,
  resolveSeriesStyle,
  stackDiverging,
} from '../core/dist/plot_math.js';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(TEST_DIR, '..', '..', '..');

interface CpuUsageSample {
  readonly user: number;
  readonly system: number;
}
type CpuUsageFn = (prev?: CpuUsageSample) => CpuUsageSample;
interface ProcessWithCpuUsage {
  readonly threadCpuUsage?: CpuUsageFn;
  readonly cpuUsage?: CpuUsageFn;
}

function measureBatchMs(batchSize: number, fn: (iter: number) => void): number {
  const proc = (globalThis as { readonly process?: ProcessWithCpuUsage }).process;
  const cpuFn: CpuUsageFn | null =
    typeof proc?.threadCpuUsage === 'function'
      ? (prev) => proc.threadCpuUsage!(prev)
      : typeof proc?.cpuUsage === 'function'
        ? (prev) => proc.cpuUsage!(prev)
        : null;
  if (cpuFn) {
    const c0 = cpuFn();
    for (let i = 0; i < batchSize; i++) fn(i);
    const dc = cpuFn(c0);
    return (dc.user + dc.system) / 1_000 / batchSize;
  }
  const t0 = performance.now();
  for (let i = 0; i < batchSize; i++) fn(i);
  return (performance.now() - t0) / batchSize;
}

function p95(samples: number[]): number {
  const s = [...samples].sort((a, b) => a - b);
  return s[Math.min(s.length - 1, Math.floor(s.length * 0.95))]!;
}

describe('clients/web/core/plot_math.ts — scales, domains & nice ticks', () => {
  it('handles empty, 1-point, constant, non-finite & extreme linear domains', () => {
    const empty = computeContinuousDomain([[], [NaN, Infinity, -Infinity, null, undefined]], 'linear');
    assert.equal(empty.empty, true);
    assert.equal(empty.finiteCount, 0);
    assert.deepEqual(empty.domain, [0, 1]);

    const single = computeContinuousDomain([[42]], 'linear');
    assert.equal(single.finiteCount, 1);
    assert.ok(single.domain[0] < 42 && single.domain[1] > 42);
    assert.ok(Math.abs((single.domain[0] + single.domain[1]) / 2 - 42) < 1e-9);

    const zero = computeContinuousDomain([[0, 0, NaN]], 'linear');
    assert.deepEqual(zero.domain, [-1, 1]);

    const withZero = computeContinuousDomain([[15, 30, NaN, Infinity]], 'linear', { includeZero: true });
    assert.deepEqual(withZero.domain, [0, 30]);

    const negZero = computeContinuousDomain([[-40, -10]], 'linear', { includeZero: true });
    assert.deepEqual(negZero.domain, [-40, 0]);

    const lin = createLinearScale([10, 20], [100, 500]);
    assert.equal(lin.scale(15), 300);
    assert.equal(lin.invert(300), 15);
    assert.ok(Number.isNaN(lin.scale(NaN)));
    assert.ok(Number.isNaN(lin.scale(Infinity)));

    const ticks = niceLinearTicks(-3, 97, 5);
    assert.ok(ticks.length >= 3 && ticks.length <= 8);
    assert.ok(ticks.every((t) => Number.isFinite(t) && !Object.is(t, -0) && t >= -3 && t <= 97));
    assert.deepEqual(niceLinearTicks(NaN, 10), []);
    assert.deepEqual(niceLinearTicks(5, 5), [5]);
    assert.equal(niceLinearTicks(1e308, 1e308).length, 1);
    assert.equal(niceLinearTicks(-1e308, 1e308).length, 2);

    const nd = niceDomain(3, 97, 5);
    assert.equal(nd[0], 0);
    assert.equal(nd[1], 100);
  });

  it('handles log scale with <= 0 and non-finite inputs without NaN leaks or tick hangs', () => {
    const dom = computeContinuousDomain([[-100, -1, 0, NaN, Infinity, 0.1, 10, 1000]], 'log');
    assert.equal(dom.droppedNonPositive, 3);
    assert.equal(dom.finiteCount, 3);
    assert.deepEqual(dom.domain, [0.1, 1000]);

    const allBad = computeContinuousDomain([[-5, 0, NaN]], 'log');
    assert.equal(allBad.empty, true);
    assert.equal(allBad.droppedNonPositive, 2);
    assert.deepEqual(allBad.domain, [1, 10]);

    const log = createLogScale([0.1, 1000], [0, 400]);
    assert.ok(Math.abs(log.scale(0.1) - 0) < 1e-9);
    assert.ok(Math.abs(log.scale(10) - 200) < 1e-9);
    assert.ok(Math.abs(log.scale(1000) - 400) < 1e-9);
    assert.ok(Number.isNaN(log.scale(0)));
    assert.ok(Number.isNaN(log.scale(-5)));
    assert.ok(Math.abs(log.invert(200) - 10) < 1e-9);

    for (const pair of [[1e-12, 1e12], [0.1, 1000], [1.1, 1.9], [5, 5], [-10, 0]] as const) {
      const s = createLogScale(pair, [400, 0]);
      const ts = s.ticks(6);
      assert.ok(ts.length >= 1 && ts.length <= 64);
      assert.ok(ts.every((v) => Number.isFinite(v) && v > 0 && Number.isFinite(s.scale(v))));
    }
  });

  it('handles symlog crossing zero symmetrically with exact invert round-trip', () => {
    const sym = createSymlogScale([-1000, 1000], [0, 600], 10);
    assert.equal(sym.constant, 10);
    assert.ok(Math.abs(sym.scale(0) - 300) < 1e-9);
    for (const v of [0.5, 5, 10, 100, 1000]) {
      assert.ok(Math.abs(sym.scale(-v) + sym.scale(v) - 600) < 1e-9, `symmetry at ±${v}`);
      assert.ok(Math.abs(sym.invert(sym.scale(v)) - v) < 1e-7);
      assert.ok(Math.abs(sym.invert(sym.scale(-v)) + v) < 1e-7);
    }
    const ticks = sym.ticks(7);
    assert.ok(ticks.includes(0));
    for (const t of ticks) {
      if (t !== 0) assert.ok(ticks.includes(-t), `expected symmetric tick for ${t}`);
    }
  });

  it('spaces time ticks monotonically across sub-second, multi-year, and DST transitions', () => {
    const t0 = Date.UTC(2026, 2, 7, 12, 0, 0); // crosses 2026-03-08 US spring-forward
    const t1 = Date.UTC(2026, 2, 11, 12, 0, 0);
    const dst = niceTimeTicks(t0, t1, 5, 'America/Los_Angeles');
    assert.ok(dst.length >= 3);
    for (let i = 1; i < dst.length; i++) assert.ok(dst[i]! > dst[i - 1]!);

    const fall = niceTimeTicks(Date.UTC(2026, 9, 31, 0), Date.UTC(2026, 10, 3, 0), 6, 'America/Los_Angeles');
    for (let i = 1; i < fall.length; i++) assert.ok(fall[i]! > fall[i - 1]!);

    const years = createTimeScale([Date.UTC(2020, 0, 1), Date.UTC(2026, 0, 1)], [0, 600], 'utc').ticks(6);
    assert.ok(years.length >= 3 && years.every((t) => new Date(t).getUTCDate() === 1));

    const sub = niceTimeTicks(1_000, 1_250, 5, 'utc');
    assert.ok(sub.length >= 4 && sub.every((t) => t >= 1_000 && t <= 1_250));

    // P1.1: out-of-Date-range ns/us telemetry (|ms| > 8.64e15) & ULP-tight spans never hang in any tz.
    for (const tz of ['utc', 'local', 'America/Los_Angeles'] as const) {
      for (const [a, b] of [[1e18, 1e18 + 1e12], [1e18, 1e18 + 1e6], [-1e19, 1e19], [8.63e15, 8.63e15 + 0.05]] as const) {
        const ts = niceTimeTicks(a, b, 5, tz);
        assert.ok(ts.length >= 1 && ts.length <= 256 && ts.every(Number.isFinite));
      }
    }

    assert.equal(inferScaleType([t0, t1]), 'time');
    assert.equal(inferScaleType([1, 2, 3]), 'linear');
    assert.equal(inferScaleType(['a', 'b']), 'band');
  });

  it('supports band, ordinal, and diverging positive/negative stacked series', () => {
    const band = createBandScale(['q1', 'q2', 'q3', 'q2'], [0, 300]);
    assert.deepEqual(band.domain, ['q1', 'q2', 'q3']);
    assert.ok(band.bandwidth > 0 && band.bandwidth < band.step);
    for (const k of band.domain) {
      const c = band.center(k)!;
      assert.equal(band.invert(c), k);
    }
    assert.equal(band.scale('missing'), undefined);
    assert.equal(band.invert(-10), undefined);
    assert.equal(createBandScale([], [0, 100]).invert(50), undefined);

    const ord = createOrdinalScale(['a', 'b', 'c'], [10, 20]);
    assert.equal(ord.scale('a'), 10);
    assert.equal(ord.scale('b'), 20);
    assert.equal(ord.scale('c'), 10);
    assert.equal(ord.index('missing'), -1);

    const st = stackDiverging([
      [10, -5, 4, NaN],
      [20, -15, -6, 3],
      [-8, 12, 5, -2],
    ]);
    assert.deepEqual([...st.layers[0]!.y0], [0, 0, 0, 0]);
    assert.deepEqual([...st.layers[0]!.y1], [10, -5, 4, 0]);
    assert.deepEqual([...st.layers[1]!.y0], [10, -5, 0, 0]);
    assert.deepEqual([...st.layers[1]!.y1], [30, -20, -6, 3]);
    assert.deepEqual([...st.layers[2]!.y0], [0, 0, 4, 0]);
    assert.deepEqual([...st.layers[2]!.y1], [-8, 12, 9, -2]);
    assert.deepEqual(st.domain, [-20, 30]);
  });
});

describe('clients/web/core/plot_math.ts — M4, 2D dot-bin, rect-agg, nearest-point & perf', () => {
  it('preserves +100σ spike at index 53,129 of 100,000 points and decimates well under 4 ms p95', () => {
    const N = 100_000;
    const widthPx = 600;
    const spikeIdx = 53_129;
    const xs = new Float64Array(N);
    const ys = new Float64Array(N);
    for (let i = 0; i < N; i++) {
      xs[i] = i;
      ys[i] = Math.sin(i * 0.013) + Math.cos(i * 0.0031) * 0.5;
    }
    ys[spikeIdx] = 100;
    ys[17_777] = -100;

    const xScale = createContinuousScale('linear', [0, N - 1], [50, 50 + widthPx]);
    const scratch = new Int32Array(widthPx * 4 + 16);
    const res = decimateM4(xs, ys, xScale, widthPx, { out: scratch });
    assert.ok(res.count <= widthPx * 4);
    const kept = Array.from(res.indices.subarray(0, res.count));
    assert.ok(kept.includes(spikeIdx), 'M4 must preserve +100σ outlier at 53,129');
    assert.ok(kept.includes(17_777), 'M4 must preserve -100σ outlier at 17,777');
    const expectedCol = Math.floor(((xScale.scale(spikeIdx) - 50) / widthPx) * widthPx);
    assert.equal(expectedCol, Math.floor((spikeIdx / (N - 1)) * widthPx));

    // Steady-state JIT warmup + main-thread CPU-timed batched samples so OS scheduler
    // preemption under parallel test load cannot inflate p95 past the 4.0ms / 1.0ms budgets
    // while amortizing 4ms Linux jiffy quantization on process.threadCpuUsage().
    for (let i = 0; i < 20; i++) decimateM4(xs, ys, xScale, widthPx, { out: scratch });
    const m4Times: number[] = [];
    for (let i = 0; i < 25; i++) {
      m4Times.push(measureBatchMs(8, () => {
        decimateM4(xs, ys, xScale, widthPx, { out: scratch });
      }));
    }
    const m4P95 = p95(m4Times);
    assert.ok(m4P95 > 0, `expected non-zero M4 CPU measurement, got ${m4P95}`);
    assert.ok(m4P95 <= 4.0, `100k M4 decimation p95 ${m4P95.toFixed(2)}ms exceeded 4.0ms`);

    for (let i = 0; i < 50; i++) findNearestPoint(xs, ys, ((i * 997) % N) + 0.2);
    const hitTimes: number[] = [];
    for (let i = 0; i < 25; i++) {
      const base = i * 50;
      hitTimes.push(measureBatchMs(50, (j) => {
        const target = ((base + j) * 997) % N;
        const h = findNearestPoint(xs, ys, target + 0.2);
        assert.equal(h?.index, target);
      }));
    }
    const hitP95 = p95(hitTimes);
    assert.ok(hitP95 > 0, `expected non-zero findNearestPoint CPU measurement, got ${hitP95}`);
    assert.ok(hitP95 <= 1.0, `100k findNearestPoint p95 ${hitP95.toFixed(3)}ms exceeded 1.0ms`);
  });

  it('emits gap breaks for NaN/±Infinity and gapMs outages and handles unsorted/duplicate x', () => {
    const xs = [0, 10, 20, 30, 40, 200, 210];
    const ys = [1, 2, NaN, 4, 5, 6, 7];
    const xScale = createLinearScale([0, 210], [0, 210]);
    const r = decimateM4(xs, ys, xScale, 210, { gapMs: 50 });
    const seq = Array.from(r.indices.subarray(0, r.count));
    assert.equal(seq.filter((i) => i === -1).length, 2, `expected 2 break sentinels in ${seq}`);

    assert.equal(ensureSortedIndices([1, 2, 2, 5]), null);
    const unsortedX = [30, 10, NaN, 20, 10, Infinity, 5];
    const unsortedY = [3, 1, 9, 2, 1.5, 8, 0.5];
    const ord = ensureSortedIndices(unsortedX);
    assert.ok(ord);
    assert.deepEqual([...ord].map((i) => unsortedX[i]), [5, 10, 10, 20, 30]);
    assert.deepEqual([...ord], [6, 1, 4, 3, 0]);
    const nearest = findNearestPoint(unsortedX, unsortedY, 19, { order: ord });
    assert.equal(nearest?.index, 3);
    // P1.3: direct findNearestPoint without caller-supplied order still finds exact unsorted hits.
    assert.deepEqual(findNearestPoint([10, 1, 5, 9, 2], [1, 2, 3, 4, 5], 2), { index: 4, x: 2, y: 5, distX: 0 });
    assert.deepEqual(findNearestPoint([10, 1, 5, 9], [1, 2, 3, 4], 10), { index: 0, x: 10, y: 1, distX: 0 });

    // P1.4: non-finite x entries preserve -1 segment break across decimateM4 with ensureSortedIndices.
    const nanX = [1, 2, NaN, 4, 5, Infinity, 7];
    const nanY = [10, 20, 30, 40, 50, 60, 70];
    const nanM4 = decimateM4(nanX, nanY, createLinearScale([0, 8], [0, 80]), 80, { order: ensureSortedIndices(nanX) });
    assert.deepEqual([...nanM4.indices.subarray(0, nanM4.count)], [0, 1, -1, 3, 4, -1, 6]);

    // P3.1(c): unsorted intra-bucket extrema emit in sorted-x position order (not raw index order).
    const bx = [0, 0.7, 0.3, 1];
    const by = [0, 100, -100, 0];
    const bm4 = decimateM4(bx, by, createLinearScale([0, 1], [0, 1]), 1, { order: ensureSortedIndices(bx) });
    assert.deepEqual([...bm4.indices.subarray(0, bm4.count)], [0, 2, 1, 3]);
  });

  it('bins dense scatter dots and aggregates heatmap rect cells without NaN poisoning', () => {
    const xs = new Float64Array(5_000);
    const ys = new Float64Array(5_000);
    const vs = new Float64Array(5_000);
    for (let i = 0; i < 5_000; i++) {
      xs[i] = (i % 50) / 50;
      ys[i] = Math.floor(i / 50) / 100;
      vs[i] = i % 10 === 0 ? NaN : xs[i]! + ys[i]!;
    }
    const xS = createLinearScale([0, 1], [0, 200]);
    const yS = createLinearScale([0, 1], [100, 0]);
    const dots = decimateDotBins(xs, ys, xS, yS, 200, 100, 4);
    assert.ok(dots.bins > 0 && dots.bins <= 50 * 25);
    assert.equal(dots.counts.reduce((a, b) => a + b, 0), 5_000);

    const rect = decimateRectAgg(xs, ys, vs, xS, yS, 200, 100, { cols: 10, rows: 10, mode: 'mean' });
    assert.equal(rect.length, 100);
    assert.ok(rect.min >= 0 && rect.max <= 2);
    assert.equal(rect.counts.reduce((a, b) => a + b, 0), 4_500);

    // P2.4: decimateRectAgg with vs === undefined never throws across sum/mean/max/count modes.
    for (const mode of ['sum', 'mean', 'max', 'count'] as const) {
      const noVs = decimateRectAgg([0.1, 0.1, 0.9], [0.2, 0.2, 0.8], undefined, xS, yS, 200, 100, { cols: 4, rows: 4, mode });
      assert.equal(noVs.length, 2);
      assert.equal(noVs.counts.reduce((a, b) => a + b, 0), 3);
      assert.ok(noVs.max >= 1 && Number.isFinite(noVs.min));
    }
  });

  it('computes quantiles, stats, 10k-append ring buffer wraparound & CVD series styles', () => {
    assert.ok(Number.isNaN(quantile([], 0.5)));
    assert.equal(quantile([7], 0.95), 7);
    assert.equal(quantile([0, 10, 20, 30, 40], 0.5), 20);
    assert.equal(quantile([0, 100], 0.95), 95);

    const st = computeSeriesStats([NaN, 10, 50, 20, Infinity, 30, 40, NaN]);
    assert.equal(st.count, 5);
    assert.equal(st.min, 10);
    assert.equal(st.p50, 30);
    assert.equal(st.max, 50);
    assert.equal(st.last, 40);
    assert.equal(computeSeriesStats([NaN]).count, 0);

    assert.throws(() => createPlotRingBuffer(0), RangeError);
    const rb = createPlotRingBuffer(1024, ['t', 'v']);
    assert.equal(isPlotRingBuffer(rb), true);
    let fires = 0;
    const unsub = rb.subscribe(() => { fires++; });
    for (let i = 0; i < 10_000; i++) rb.append({ t: i * 50, v: i });
    unsub();
    assert.equal(fires, 10_000);
    assert.equal(rb.length, 1024);
    assert.equal(rb.totalAppended, 10_000);
    assert.equal(rb.at('v', 0), 8_976);
    assert.equal(rb.at('v', 1023), 9_999);
    const v1 = rb.readInto('v');
    const v2 = rb.readInto('v');
    assert.equal(v1.buffer, v2.buffer, 'scratch readInto must reuse backing buffer with 0 allocs');
    assert.equal(v1.length, 1024);
    for (let i = 0; i < 1024; i++) assert.equal(v1[i], 8_976 + i);
    const snap = rb.toArray('v');
    rb.append({ t: 500_000, v: 10_000, late: 77 });
    assert.equal(fires, 10_000, 'unsubscribed listener must not fire');
    assert.equal(snap[0], 8_976, 'toArray snapshot must remain isolated');
    assert.ok(Number.isNaN(rb.at('late', 0)));
    assert.equal(rb.at('late', 1023), 77);
    rb.clear();
    assert.equal(rb.length, 0);

    // CVD-safe palette slots 0..6 + slot 7 strictly reserved for other/baseline/reference.
    const styles = Array.from({ length: 8 }, (_, i) => resolveSeriesStyle(i, `s${i}`, 8));
    assert.ok(styles.every((s) => s.colorIndex !== 7 && s.secondaryActive));
    assert.equal(new Set(styles.slice(0, 7).map((s) => s.marker)).size, 7);
    assert.equal(new Set(styles.slice(0, 7).map((s) => s.dash.join(','))).size, 7);
    assert.notEqual(styles[7]!.marker, styles[0]!.marker, 'cycle-2 series must rotate secondary encoding');
    assert.notEqual(styles[7]!.dash.join(','), styles[0]!.dash.join(','));
    assert.equal(isBaselineSeriesName('Other'), true);
    assert.equal(isBaselineSeriesName('baseline'), true);
    assert.equal(resolveSeriesStyle(2, 'Baseline', 3).colorIndex, 7);
    assert.equal(resolveSeriesStyle(0, 'solo', 1, false).dash.length, 0);
    assert.equal(resolveSeriesStyle(0, 'solo', 1, true).secondaryActive, true);
  });

  it('enforces <= 18 KiB stripped-gz plot bundle, pure plot_math, and 0 fixture assets in prod', () => {
    const mathSrc = readFileSync(resolve(ROOT, 'clients/web/core/dist/plot_math.js'), 'utf8');
    assert.equal(/^\s*import\b/m.test(mathSrc), false, 'plot_math.js must have 0 runtime imports');
    assert.equal(/\b(document|window|HTMLElement|customElements)\b/.test(mathSrc), false);

    const manifest = JSON.parse(readFileSync(resolve(ROOT, 'clients/web/dist/asset_manifest.json'), 'utf8')) as {
      assets: Record<string, { bytes: number; gzip_bytes: number }>;
    };
    const paths = Object.keys(manifest.assets);
    assert.equal(paths.filter((p) => p.includes('gallery') || p.includes('fixture')).length, 0);
    for (const req of [
      'ui/core/plot_math.js',
      'ui/components/plot.js', 'ui/components/plot.css',
      'ui/components/sparkline.js', 'ui/components/sparkline.css',
      'ui/components/meter.js', 'ui/components/meter.css',
      'ui/components/progress.js', 'ui/components/progress.css',
      'ui/components/spinner.js', 'ui/components/spinner.css',
      'ui/components/skeleton.js', 'ui/components/skeleton.css',
    ]) {
      assert.ok(paths.includes(req), `expected ${req} in asset_manifest.json`);
    }

    const totalGz = Number(execFileSync('python3', ['-c', [
      'import gzip, pathlib, sys',
      'sys.path.insert(0, "tools/verify")',
      'from _js_minify import minify_js_bytes, minify_css',
      'gz = lambda b: len(gzip.compress(b, 9, mtime=0))',
      'print(gz(minify_js_bytes(pathlib.Path("clients/web/core/dist/plot_math.js").read_text()))'
        + ' + gz(minify_js_bytes(pathlib.Path("clients/web/components/dist/plot.js").read_text()))'
        + ' + gz(minify_css(pathlib.Path("clients/web/components/plot.css").read_text()).encode()))',
    ].join('\n')], { cwd: ROOT, encoding: 'utf8' }).trim());
    assert.ok(totalGz > 0 && totalGz <= 18 * 1024, `plot bundle ${totalGz}B exceeds 18432B (18 KiB)`);

    const names = ['plot', 'sparkline', 'meter', 'progress', 'spinner', 'skeleton'];
    const themeCss = [
      'clients/web/theme/tokens.css', 'clients/web/theme/scales.css',
      'clients/web/theme/themes/default.css', 'clients/web/theme/themes/warm-paper.css', 'clients/web/theme/themes/terminal.css',
    ].map((f) => readFileSync(resolve(ROOT, f), 'utf8')).join('\n');
    const defined = new Set(Array.from(themeCss.matchAll(/(--imp-[a-z0-9-]+)\s*:/g), (m) => m[1]!));
    const hostOverrides = new Set([
      '--imp-plot-height', '--imp-sparkline-width', '--imp-sparkline-height',
      '--imp-skeleton-width', '--imp-skeleton-height', '--imp-skeleton-size',
    ]);
    for (const n of names) {
      const css = readFileSync(resolve(ROOT, `clients/web/components/${n}.css`), 'utf8');
      assert.ok(css.includes('@layer components'), `${n}.css missing @layer components`);
      assert.ok(css.includes(`@scope (imp-${n})`), `${n}.css missing @scope (imp-${n})`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch)\s*\(/.test(css), false, `${n}.css hardcoded color`);
      for (const m of css.matchAll(/var\((--imp-[a-z0-9-]+)/g)) {
        const tok = m[1]!;
        assert.ok(defined.has(tok) || hostOverrides.has(tok), `${n}.css uses undefined token ${tok}`);
      }
    }
    for (const rel of ['clients/web/core/plot_math.ts', ...names.map((n) => `clients/web/components/${n}.ts`)]) {
      const ts = readFileSync(resolve(ROOT, rel), 'utf8');
      assert.equal(/\b(?:innerHTML|outerHTML|insertAdjacentHTML|eval)\b|new Function\b|@ts-(?:ignore|expect-error|nocheck)|:\s*any\b|<any>|as\s+any\b/.test(ts), false, `${rel} hygiene violation`);
      assert.equal(/#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch)\s*\(/.test(ts), false, `${rel} hardcoded color`);
      assert.equal(/\b(?:kanban|swarm|tmux|session_id|task_id|agent_id|plugin_id)\b/i.test(ts), false, `${rel} domain leak`);
    }
  });
});
