import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const FW_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(FW_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [fwMod, iconMod, wbMod, plotMathMod, reactiveMod] = await Promise.all([
  import('../index.ts'),
  import('@imp/components/icon'),
  import('../../../../plugins/workbench/ui/index.ts'),
  import('@imp/core/plot_math'),
  import('@imp/core/reactive'),
]);

describe('plugins/flywheel/ui — Flywheel dashboard & Workbench integration', () => {
  it('registers pinwheel icon and validates Flywheel widget manifest + slot order', () => {
    assert.ok(iconMod.ICON_GLYPHS['pinwheel'], 'pinwheel icon glyph must be registered');
    assert.equal(fwMod.FLYWHEEL_NAV_SLOT_ID, 'flywheel');
    assert.equal(fwMod.FLYWHEEL_NAV_ORDER, 35);
    assert.equal(fwMod.FLYWHEEL_DASHBOARD_WIDGET, 'flywheel.dashboard');
    assert.equal(fwMod.FLYWHEEL_DASHBOARD_MANIFEST.schemaVersion, 1);
    assert.equal(fwMod.FLYWHEEL_DASHBOARD_MANIFEST.mode, 'module');
    assert.equal(fwMod.FLYWHEEL_DASHBOARD_MANIFEST.icon, 'pinwheel');
    assert.equal(wbMod.WORKBENCH_VIEW_IDS.indexOf('flywheel'), wbMod.WORKBENCH_VIEW_IDS.indexOf('tasks') + 1, 'flywheel follows tasks in WORKBENCH_VIEW_IDS');
  });

  it('normalizes windows and builds dashboard API URLs cleanly', () => {
    assert.equal(fwMod.normalizeFlywheelWindow('6h'), '6h');
    assert.equal(fwMod.normalizeFlywheelWindow('24h'), '24h');
    assert.equal(fwMod.normalizeFlywheelWindow('4d'), '4d');
    assert.equal(fwMod.normalizeFlywheelWindow('7d'), '7d');
    assert.equal(fwMod.normalizeFlywheelWindow(' 7D '), '7d');
    assert.equal(fwMod.normalizeFlywheelWindow('6H'), '6h');
    assert.equal(fwMod.normalizeFlywheelWindow(' 4D'), '4d');
    assert.equal(fwMod.normalizeFlywheelWindow('invalid'), '24h');

    assert.equal(
      fwMod.buildFlywheelDashboardUrl('24h', 'all', 'all'),
      '/api/flywheel/dashboard?window=24h',
    );
    assert.equal(
      fwMod.buildFlywheelDashboardUrl('7d', 'impromptu', 'store_channel'),
      '/api/flywheel/dashboard?window=7d&executor=impromptu&source=store_channel',
    );
    assert.equal(
      fwMod.buildFlywheelDashboardUrl('24h', 'ALL', '*'),
      '/api/flywheel/dashboard?window=24h',
    );
    assert.equal(
      fwMod.buildFlywheelDashboardUrl('24h', ' Alpha ', ' GitHub_PRs '),
      '/api/flywheel/dashboard?window=24h&executor=alpha&source=github_prs',
    );
    assert.equal(fwMod.normalizeFlywheelFacet(''), 'all');
    assert.equal(fwMod.normalizeFlywheelFacet('  '), 'all');
    assert.equal(fwMod.normalizeFlywheelFacet('ALL'), 'all');
    assert.equal(fwMod.normalizeFlywheelFacet('*'), 'all');
    assert.equal(fwMod.normalizeFlywheelFacet(null), 'all');
    assert.equal(fwMod.normalizeFlywheelFacet(' GitHub_PRs '), 'github_prs');
    assert.equal(fwMod.toggleFlywheelFacet('all', 'github'), 'github');
    assert.equal(fwMod.toggleFlywheelFacet('github', 'github'), 'all');
    assert.equal(fwMod.toggleFlywheelFacet('github', 'GitHub'), 'all');
    assert.equal(fwMod.toggleFlywheelFacet('github', 'feedback'), 'feedback');
    assert.equal(fwMod.toggleFlywheelFacet('github', 'all'), 'all');
    assert.equal(fwMod.toggleFlywheelFacet('all', 'all'), 'all');
    assert.equal(fwMod.FLYWHEEL_HEALTH_PATH, '/api/flywheel/health');
    assert.equal(fwMod.FLYWHEEL_HEALTH_RUN_PATH, '/api/flywheel/health/run');
  });

  it('registers bottom-nav flywheel slot via registerWorkbenchPlugin at order 35', () => {
    const contributions: unknown[] = [];
    const cleanup = fwMod.registerWorkbenchPlugin({
      registerPlugin(c) {
        contributions.push(c);
        return () => {};
      },
    });
    assert.equal(contributions.length, 1);
    const contrib = contributions[0] as {
      plugin: string;
      chrome: Array<{ id: string; order: number; icon: string; action: { kind: string; viewId: string } }>;
    };
    assert.equal(contrib.plugin, 'flywheel');
    assert.equal(contrib.chrome[0]?.id, 'flywheel');
    assert.equal(contrib.chrome[0]?.order, 35);
    assert.equal(contrib.chrome[0]?.icon, 'pinwheel');
    assert.deepEqual(contrib.chrome[0]?.action, { kind: 'view', viewId: 'flywheel' });
    cleanup();
  });

  it('computes nav badge indicator from active WIP only and ignores pending_triage_count', () => {
    const mkBadgeDash = (
      activeWip: number,
      pendingTriage: number | undefined,
      bottleneckStage: string | null = null,
    ) => ({
      summary: {
        ...(pendingTriage !== undefined ? { pending_triage_count: pendingTriage } : {}),
        active_wip: activeWip,
        bottleneck_stage: bottleneckStage,
      },
    }) as Parameters<typeof fwMod.computeFlywheelBadgeIndicator>[0];

    assert.equal(fwMod.computeFlywheelBadgeIndicator(mkBadgeDash(0, 0)), null);
    assert.equal(fwMod.computeFlywheelBadgeIndicator(mkBadgeDash(0, 5)), null);
    assert.deepEqual(fwMod.computeFlywheelBadgeIndicator(mkBadgeDash(4, 5, 'working')), {
      tone: 'accent',
      count: 4,
      cap: 99,
      tooltip: 'Flywheel · 4 active',
      ariaLabel: 'Flywheel (4 active)',
    });
    assert.deepEqual(fwMod.computeFlywheelBadgeIndicator(mkBadgeDash(3, 5, 'approved')), {
      tone: 'warn',
      count: 3,
      cap: 99,
      tooltip: 'Flywheel · 3 active',
      ariaLabel: 'Flywheel (3 active)',
    });
    assert.deepEqual(fwMod.computeFlywheelBadgeIndicator(mkBadgeDash(2, undefined, null)), {
      tone: 'accent',
      count: 2,
      cap: 99,
      tooltip: 'Flywheel · 2 active',
      ariaLabel: 'Flywheel (2 active)',
    });
  });

  it('computes zero-anchored Y domains, shared X domains, and clean monotonic ticks across windows and edge cases', () => {
    // Y domains: all-zero, negative/NaN, tiny counts, realistic counts, and rates.
    assert.deepEqual(fwMod.computeFlywheelYDomain(0, 'count'), [0, 4]);
    assert.deepEqual(fwMod.computeFlywheelYDomain(NaN, 'count'), [0, 4]);
    assert.deepEqual(fwMod.computeFlywheelYDomain(-5, 'count'), [0, 4]);
    assert.deepEqual(fwMod.computeFlywheelYDomain(1, 'count'), [0, 4]);
    assert.deepEqual(fwMod.computeFlywheelYDomain(36, 'count'), [0, 40]);
    assert.deepEqual(fwMod.computeFlywheelYDomain(0, 'rate'), [0, 4]);
    assert.deepEqual(fwMod.computeFlywheelYDomain(0.5, 'rate'), [0, 1]);
    assert.deepEqual(fwMod.computeFlywheelYDomain(13, 'rate'), [0, 15]);
    assert.deepEqual(fwMod.computeFlywheelYDomain(16, 'rate'), [0, 20]);

    // Discrete count ticks hide fractional values; rate ticks stay concise and finite.
    assert.equal(fwMod.formatFlywheelCountTick(0), '0');
    assert.equal(fwMod.formatFlywheelCountTick(0.5), '');
    assert.equal(fwMod.formatFlywheelCountTick(30), '30');
    assert.equal(fwMod.formatFlywheelCountTick(NaN), '');
    assert.equal(fwMod.formatFlywheelRateTick(0), '0');
    assert.equal(fwMod.formatFlywheelRateTick(0.5), '0.5');
    assert.equal(fwMod.formatFlywheelRateTick(15), '15');
    assert.equal(fwMod.formatFlywheelRateTick(NaN), '');

    const HOUR = 3_600_000;
    const DAY = 86_400_000;
    const now = Date.UTC(2026, 11, 22, 10, 52, 0);

    // Empty series falls back to the full requested window span.
    const emptyDom = fwMod.computeFlywheelXDomain({
      window: '4d',
      now_ms: now,
      pressure_series: { bucket_ms: 2 * HOUR, buckets: [] },
      throughput_series: { bucket_ms: 2 * HOUR, buckets: [] },
    });
    assert.deepEqual(emptyDom, [now - 4 * DAY, now]);

    // Sparse single-bucket series gets a padded, non-degenerate domain (not ±500ms).
    const singleTs = Date.UTC(2026, 11, 22, 10, 0, 0);
    const singleDom = fwMod.computeFlywheelXDomain({
      window: '4d',
      now_ms: now,
      pressure_series: {
        bucket_ms: 2 * HOUR,
        buckets: [{ ts_ms: singleTs, label: '', by_stage: { queued: 1 }, total: 1 }],
      },
      throughput_series: {
        bucket_ms: 2 * HOUR,
        buckets: [{
          ts_ms: singleTs, label: '', partial: true, elapsed_fraction: 0.5,
          total: 1, rate_per_hr: 1, rolling_avg_per_hr: 1, by_executor: { impromptu: 1 },
        }],
      },
    });
    assert.deepEqual(singleDom, [singleTs - HOUR, singleTs + 3 * HOUR]);

    // Multi-day 4d series aligns pressure and throughput to the same [first, last + bucket_ms] span.
    const start4d = Date.UTC(2026, 11, 18, 10, 0, 0);
    const end4d = Date.UTC(2026, 11, 22, 10, 0, 0);
    const dom4d = fwMod.computeFlywheelXDomain({
      window: '4d',
      now_ms: now,
      pressure_series: {
        bucket_ms: 2 * HOUR,
        buckets: [
          { ts_ms: start4d, label: '', by_stage: {}, total: 0 },
          { ts_ms: end4d, label: '', by_stage: { queued: 9 }, total: 9 },
        ],
      },
      throughput_series: {
        bucket_ms: 2 * HOUR,
        buckets: [
          { ts_ms: start4d, label: '', partial: false, elapsed_fraction: 1, total: 0, rate_per_hr: 0, rolling_avg_per_hr: 0, by_executor: {} },
          { ts_ms: end4d, label: '', partial: true, elapsed_fraction: 0.4, total: 0, rate_per_hr: 0, rolling_avg_per_hr: 4.5, by_executor: {} },
        ],
      },
    });
    assert.deepEqual(dom4d, [start4d, end4d + 2 * HOUR]);

    // Time ticks across 1h (zoomed), 6h, 24h, 4d, 7d, and single-bucket are concise, unique, and evenly spaced.
    const cases: ReadonlyArray<{ name: string; dom: readonly [number, number]; counts: readonly number[] }> = [
      { name: '1h', dom: [now - HOUR, now], counts: [4, 7] },
      { name: '6h', dom: [now - 6 * HOUR, now], counts: [4, 7] },
      { name: '24h', dom: [now - DAY, now], counts: [4, 7] },
      { name: '4d', dom: dom4d, counts: [4, 5, 7] },
      { name: '7d', dom: [now - 7 * DAY, now], counts: [4, 5, 7] },
      { name: 'single', dom: singleDom, counts: [4, 7] },
    ];
    for (const tc of cases) {
      const span = tc.dom[1] - tc.dom[0];
      for (const n of tc.counts) {
        const raw = plotMathMod.niceTimeTicks(tc.dom[0], tc.dom[1], n, 'utc');
        const kept = raw
          .map((t) => ({ t, label: fwMod.formatFlywheelTimeTick(t, span, 'utc', 'en-US') }))
          .filter((x) => x.label.length > 0);
        assert.ok(kept.length >= 2, `${tc.name} (n=${n}) must emit >=2 labeled ticks, got ${JSON.stringify(kept)}`);
        const labels = kept.map((x) => x.label);
        assert.equal(new Set(labels).size, labels.length, `${tc.name} (n=${n}) duplicate tick labels: ${JSON.stringify(labels)}`);
        for (const lbl of labels) {
          assert.ok(!lbl.includes('NaN') && lbl.length <= 12, `${tc.name} (n=${n}) tick too long or NaN: ${lbl}`);
        }
        const step = kept[1]!.t - kept[0]!.t;
        assert.ok(step > 0, `${tc.name} (n=${n}) ticks must be strictly monotonic`);
        for (let i = 2; i < kept.length; i++) {
          assert.equal(kept[i]!.t - kept[i - 1]!.t, step, `${tc.name} (n=${n}) ticks must be evenly spaced`);
        }
      }
    }
    assert.equal(fwMod.formatFlywheelTimeTick(NaN, DAY, 'utc', 'en-US'), '');

    // Bottleneck normalization & copy cleanup.
    assert.equal(fwMod.hasFlywheelBottleneck(null), false);
    assert.equal(fwMod.hasFlywheelBottleneck(''), false);
    assert.equal(fwMod.hasFlywheelBottleneck('none'), false);
    assert.equal(fwMod.hasFlywheelBottleneck('queued'), true);
    assert.equal(fwMod.formatBottleneckReason('9 item(s) in Queued (oldest 760m)'), '9 items in Queued (oldest 12h 40m)');
    assert.equal(fwMod.formatBottleneckReason('1 item(s) in Approved (oldest 15m)'), '1 item in Approved (oldest 15m)');
  });

  it('coalesces SSE bursts without starving and keeps series signatures stable across identical clones', () => {
    let now = 0;
    let nextId = 1;
    const timers = new Map<number, { at: number; fn: () => void }>();
    const runs: number[] = [];
    const sched = fwMod.createCoalescedScheduler(() => runs.push(now), {
      debounceMs: 400,
      minIntervalMs: 1_500,
      now: () => now,
      setTimer: (fn, ms) => {
        const id = nextId++;
        timers.set(id, { at: now + ms, fn });
        return id;
      },
      clearTimer: (h) => {
        timers.delete(h as number);
      },
    });
    const advanceTo = (target: number): void => {
      while (true) {
        let earliest: [number, { at: number; fn: () => void }] | null = null;
        for (const entry of timers) {
          if (entry[1].at <= target && (!earliest || entry[1].at < earliest[1].at)) earliest = entry;
        }
        if (!earliest) break;
        timers.delete(earliest[0]);
        now = earliest[1].at;
        earliest[1].fn();
      }
      now = target;
    };

    sched.markRan();
    // Simulate a 50-event burst every 100ms for 3.2s (would starve a resetting 600ms debounce).
    for (let t = 100; t <= 3_200; t += 100) {
      advanceTo(t);
      sched.trigger();
    }
    assert.deepEqual(runs, [1_500, 3_000], 'bursts coalesce cleanly at minIntervalMs without starving');
    assert.equal(sched.pending, true);
    sched.cancel();
    assert.equal(sched.pending, false);
    advanceTo(10_000);
    assert.deepEqual(runs, [1_500, 3_000]);

    // Series signatures ignore object identity/now_ms and flip on real data or mode changes.
    const sample = {
      window: '4d' as const,
      executor: 'all',
      executors: [{ id: 'impromptu', label: 'Impromptu', kind: 'store', active_count: 2, landed_count: 5, changes_per_hr: 1, available: true, updated_at_ms: 100, stale: false }],
      pressure_series: {
        bucket_ms: 7_200_000,
        buckets: [{ ts_ms: 1_000, label: '', by_stage: { queued: 1, working: 2 }, by_executor: { impromptu: { queued: 1, working: 2 } }, total: 3 }],
      },
      throughput_series: {
        bucket_ms: 7_200_000,
        buckets: [{ ts_ms: 1_000, label: '', partial: false, elapsed_fraction: 1, total: 2, rate_per_hr: 1, rolling_avg_per_hr: 1, by_executor: { impromptu: 2 }, rate_by_executor: { impromptu: 1 } }],
      },
    };
    const clone = JSON.parse(JSON.stringify(sample)) as typeof sample;
    const dom: readonly [number, number] = [0, 10_000];
    assert.equal(fwMod.computePressureSeriesSig(sample, 'stage', dom), fwMod.computePressureSeriesSig(clone, 'stage', dom));
    assert.notEqual(fwMod.computePressureSeriesSig(sample, 'stage', dom), fwMod.computePressureSeriesSig(sample, 'executor', dom));
    assert.equal(fwMod.computeThroughputSeriesSig(sample, dom), fwMod.computeThroughputSeriesSig(clone, dom));
    clone.pressure_series.buckets[0]!.by_stage.working = 3;
    clone.throughput_series.buckets[0]!.rate_by_executor!.impromptu = 2;
    assert.notEqual(fwMod.computePressureSeriesSig(sample, 'stage', dom), fwMod.computePressureSeriesSig(clone, 'stage', dom));
    assert.notEqual(fwMod.computeThroughputSeriesSig(sample, dom), fwMod.computeThroughputSeriesSig(clone, dom));
    assert.equal(fwMod.FLYWHEEL_QUEUE_PAGE_SIZE, 25);
  });

  it('paints dashboard before slow health, never fetches triage, skips health on filter switch, and reuses ETag/304', async () => {
    const mkDash = (win: '6h' | '24h' | '4d' | '7d', warming = false) => ({
      window: win,
      executor: 'all',
      source: 'all',
      now_ms: 1_700_000_000_000,
      compute_ms: 1.2,
      warming,
      executors: [],
      sources: [],
      summary: {
        pending_triage_count: 5, active_wip: 2, queued: 1, todo_count: 1, blocked_count: 0,
        working: 1, in_review: 0, in_flight: 1, workers_active: 1, workers_max: 4,
        reviewers_active: 0, approved: 0, submitted: 0, promoting_refs: null,
        landed_in_window: 3, landed_today: 3, landed_last_1h: 1, changes_per_hr: 1,
        rolling_changes_per_hr: 1, bottleneck_stage: null, bottleneck_reason: null,
        median_cycle_ms: null, p90_cycle_ms: null,
      },
      stages: [],
      pressure_series: { bucket_ms: 3_600_000, buckets: [] },
      throughput_series: { bucket_ms: 3_600_000, buckets: [] },
      lane_health: {
        submit_lane: { state: 'idle', queued: 0, active: 0 },
        promote_lane: { state: 'idle', promoting: 0, last_promoted_rev: null },
        circuit_breaker: { state: 'closed', parked_count: 0 },
      },
      items: [],
    });
    const jsonResp = (body: unknown, etag?: string) =>
      new Response(JSON.stringify(body), {
        status: 200,
        headers: { 'content-type': 'application/json', ...(etag ? { etag } : {}) },
      });

    let releaseHealth!: (r: Response) => void;
    let healthCalls = 0;
    const calls: Array<{ url: string; inm: string | null }> = [];
    const client = {
      fetch: async (url: string, init?: RequestInit): Promise<Response> => {
        const hdrs = init?.headers as Record<string, string> | undefined;
        const inm = hdrs?.['If-None-Match'] ?? null;
        calls.push({ url, inm });
        if (url.startsWith('/api/flywheel/dashboard')) {
          const win = (new URLSearchParams(url.split('?')[1]).get('window') ?? '24h') as '24h' | '4d' | '7d';
          if (win === '4d' && inm === '"etag-4d"') return new Response(null, { status: 304 });
          return jsonResp(mkDash(win), `"etag-${win}"`);
        }
        if (url === '/api/flywheel/health') {
          healthCalls += 1;
          if (healthCalls === 1) return new Promise<Response>((r) => { releaseHealth = r; });
          if (inm === '"etag-h"') return new Response(null, { status: 304 });
          return jsonResp({ enabled: true, now_ms: 2, ratchet_warn_pct: 80, open_triage_count: 0, suites: [] }, '"etag-h"');
        }
        return new Response('not found', { status: 404 });
      },
    };

    const rafQueue: Array<() => void> = [];
    const flushRaf = async (): Promise<void> => {
      await new Promise<void>((r) => setImmediate(r));
      const batch = rafQueue.splice(0);
      for (const fn of batch) fn();
    };
    const patches: Array<Record<string, unknown>> = [];
    const navCalls: Array<Record<string, string>> = [];
    let closeFiltersCalls = 0;
    let cbs: {
      onFilterChange?: (p: { window?: '6h' | '24h' | '4d' | '7d'; executor?: string; source?: string }) => void;
      onRefresh?: () => void;
    } = {};
    const fakeView = {
      setCallbacks(next: typeof cbs) { cbs = next; },
      setState(p: Record<string, unknown>) { patches.push(p); },
      closeFilters() { closeFiltersCalls += 1; },
      remove() {},
    };
    const fakeDoc = {
      visibilityState: 'visible',
      defaultView: {
        requestAnimationFrame(fn: () => void) { rafQueue.push(fn); return rafQueue.length; },
        cancelAnimationFrame() {},
      },
      createElement: () => fakeView,
      addEventListener() {},
      removeEventListener() {},
    };
    const fakeRoot = { ownerDocument: fakeDoc, replaceChildren() {} };
    let factory!: (root: unknown, ctx: unknown) => void;
    fwMod.registerWidgets(
      { register: (_m: unknown, opts: { factory: typeof factory }) => { factory = opts.factory; } } as never,
      { client, navigate: (p) => { navCalls.push(p); } },
    );
    const ac = new AbortController();
    let onParams: ((p: Record<string, unknown>) => void) | null = null;
    const params = {
      peek: (): Record<string, unknown> => ({ view: 'flywheel', window: '4d', executor: 'ALL', source: '*', triage: 'pending' }),
      subscribe: (fn: (p: Record<string, unknown>) => void) => { onParams = fn; return () => { onParams = null; }; },
    };
    const sync = reactiveMod.signal({ lastSeq: 10 });
    factory(fakeRoot, { params, state: { sync }, signal: ac.signal });

    await flushRaf();
    // Primary dashboard already painted in ONE rAF-coalesced patch while health is still pending.
    assert.equal(patches.length, 1, 'init loading + fast dashboard coalesce into 1 rAF patch');
    const firstDash = patches[0]!['data'] as { window: string };
    assert.equal(firstDash.window, '4d');
    assert.equal(patches[0]!['loading'], false);
    assert.equal('triage' in patches[0]!, false);
    assert.equal(patches[0]!['healthData'], undefined);
    assert.deepEqual(
      calls.map((c) => c.url),
      ['/api/flywheel/dashboard?window=4d', '/api/flywheel/health'],
    );

    // Resolve secondary health endpoint in a single rAF patch.
    releaseHealth(jsonResp({ enabled: true, now_ms: 1, ratchet_warn_pct: 80, open_triage_count: 0, suites: [] }, '"etag-h"'));
    await flushRaf();
    assert.equal(patches.length, 2);
    assert.ok(patches[1]!['healthData']);

    // Window switch fetches ONLY dashboard (not health or triage).
    const beforeSwitch = calls.length;
    cbs.onFilterChange?.({ window: '7d' });
    await flushRaf();
    assert.deepEqual(calls.slice(beforeSwitch).map((c) => c.url), ['/api/flywheel/dashboard?window=7d']);

    // Switching back to 4d sends If-None-Match and reuses the exact cached object on 304.
    const beforeBack = calls.length;
    cbs.onFilterChange?.({ window: '4d' });
    await flushRaf();
    assert.deepEqual(calls.slice(beforeBack), [{ url: '/api/flywheel/dashboard?window=4d', inm: '"etag-4d"' }]);
    assert.equal(patches[patches.length - 1]!['data'], firstDash, '304 preserves cached dashboard reference');

    // Resetting to default 24h + all facets clears URL/persisted filter params; leaving view closes popover.
    cbs.onFilterChange?.({ window: '24h', executor: 'ALL', source: 'all' });
    await flushRaf();
    assert.deepEqual(navCalls[navCalls.length - 1], {
      view: 'flywheel',
      window: '',
      executor: '',
      source: '',
      scope: '',
    });
    const beforeScope = calls.length;
    onParams?.({ view: 'flywheel', executor: 'ALL', scope: 'GitHub_PRs' });
    await flushRaf();
    assert.equal(closeFiltersCalls, 0);
    assert.deepEqual(
      calls.slice(beforeScope).map((c) => c.url),
      ['/api/flywheel/dashboard?window=24h&source=github_prs'],
    );
    const beforeRefresh = calls.length;
    cbs.onRefresh?.();
    await flushRaf();
    assert.deepEqual(
      calls.slice(beforeRefresh).map((c) => c.url),
      ['/api/flywheel/dashboard?window=24h&source=github_prs', '/api/flywheel/health'],
    );
    assert.equal(
      calls.some((c) => c.url.startsWith('/api/flywheel/triage')),
      false,
      'flywheel view must never fetch /api/flywheel/triage',
    );
    onParams?.({ view: 'tasks', source: 'github_prs' });
    assert.equal(closeFiltersCalls, 1, 'navigating away from flywheel closes any open filter popover');
    ac.abort();
  });

  it('guards window switches against same-rAF cached churn, late responses, and inactive-view params', async () => {
    const mkDash = (win: '6h' | '24h' | '4d' | '7d', landed: number) => ({
      window: win,
      executor: 'all',
      source: 'all',
      now_ms: 1_700_000_000_000,
      compute_ms: 1,
      executors: [],
      sources: [],
      summary: {
        active_wip: 1, queued: 1, todo_count: 1, blocked_count: 0,
        working: 0, in_review: 0, in_flight: 0, workers_active: 0, workers_max: 4,
        reviewers_active: 0, approved: 0, submitted: 0, promoting_refs: null,
        landed_in_window: landed, landed_today: 5, landed_last_1h: 1,
        changes_per_hr: landed / 6, rolling_changes_per_hr: 1,
        bottleneck_stage: null, bottleneck_reason: null,
        median_cycle_ms: null, p90_cycle_ms: null,
      },
      stages: [],
      pressure_series: { bucket_ms: 3_600_000, buckets: [] },
      throughput_series: { bucket_ms: 3_600_000, buckets: [] },
      lane_health: {
        submit_lane: { state: 'idle', queued: 0, active: 0 },
        promote_lane: { state: 'idle', promoting: 0, last_promoted_rev: null },
        circuit_breaker: { state: 'closed', parked_count: 0 },
      },
      items: [],
    });
    const jsonResp = (body: unknown) =>
      new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });

    const deferred = new Map<string, Array<(r: Response) => void>>();
    let hold = false;
    const urls: string[] = [];
    const client = {
      fetch: async (url: string): Promise<Response> => {
        urls.push(url);
        if (url === '/api/flywheel/health') {
          return jsonResp({ enabled: true, now_ms: 1, ratchet_warn_pct: 80, open_triage_count: 0, suites: [] });
        }
        const win = (new URLSearchParams(url.split('?')[1]).get('window') ?? '24h') as '6h' | '24h' | '4d' | '7d';
        if (hold) {
          return new Promise<Response>((res) => {
            const list = deferred.get(win) ?? [];
            list.push(res);
            deferred.set(win, list);
          });
        }
        return jsonResp(mkDash(win, win === '7d' ? 70 : 24));
      },
    };
    const rafQueue: Array<() => void> = [];
    const flushRaf = async (): Promise<void> => {
      await new Promise<void>((r) => setImmediate(r));
      for (const fn of rafQueue.splice(0)) fn();
    };
    const patches: Array<Record<string, unknown>> = [];
    let closeCount = 0;
    let cbs: { onFilterChange?: (p: { window?: '6h' | '24h' | '4d' | '7d' }) => void } = {};
    const fakeView = {
      setCallbacks(next: typeof cbs) { cbs = next; },
      setState(p: Record<string, unknown>) { patches.push(p); },
      closeFilters() { closeCount += 1; },
      remove() {},
    };
    const fakeDoc = {
      visibilityState: 'visible',
      defaultView: {
        requestAnimationFrame(fn: () => void) { rafQueue.push(fn); return rafQueue.length; },
        cancelAnimationFrame() {},
      },
      createElement: () => fakeView,
      addEventListener() {},
      removeEventListener() {},
    };
    let factory!: (root: unknown, ctx: unknown) => void;
    fwMod.registerWidgets(
      { register: (_m: unknown, opts: { factory: typeof factory }) => { factory = opts.factory; } } as never,
      { client },
    );
    const ac = new AbortController();
    let onParams: ((p: Record<string, unknown>) => void) | null = null;
    const sync = reactiveMod.signal({ lastSeq: 1 });
    factory(
      { ownerDocument: fakeDoc, replaceChildren() {} },
      {
        params: {
          peek: () => ({ view: 'flywheel', window: '7D' }),
          subscribe: (fn: (p: Record<string, unknown>) => void) => { onParams = fn; return () => { onParams = null; }; },
        },
        state: { sync },
        signal: ac.signal,
      },
    );
    await flushRaf();
    assert.equal(urls[0], '/api/flywheel/dashboard?window=7d', 'uppercase ?window=7D normalizes on init');

    // Move to 24h so both 7d and 24h are cached while 6h is uncached.
    cbs.onFilterChange?.({ window: '24h' });
    await flushRaf();
    patches.length = 0;

    // Rapid same-rAF 24h -> cached 7d -> uncached 6h must NOT flash cached 7d data.
    hold = true;
    cbs.onFilterChange?.({ window: '7d' });
    cbs.onFilterChange?.({ window: '6h' });
    await flushRaf();
    assert.equal(patches.length, 1);
    assert.equal(patches[0]!['window'], '6h');
    assert.equal(patches[0]!['loading'], true);
    assert.equal('data' in patches[0]!, false, 'superseded cached 7d snapshot must not flush into 6h patch');

    // Late 7d response (ignoring AbortSignal) must be dropped; 6h commits cleanly.
    deferred.get('7d')?.shift()?.(jsonResp(mkDash('7d', 777)));
    await flushRaf();
    assert.equal(patches.length, 1, 'late 7d response must not commit');

    deferred.get('6h')?.shift()?.(jsonResp(mkDash('6h', 6)));
    await flushRaf();
    assert.equal(patches.length, 2);
    assert.equal((patches[1]!['data'] as { window: string }).window, '6h');
    assert.equal(patches[1]!['loading'], false);

    // Non-flywheel params with another view's window must close popover without fetching.
    const beforeLeave = urls.length;
    onParams?.({ view: 'quota', window: '5m' });
    await flushRaf();
    assert.equal(closeCount, 1);
    assert.equal(urls.length, beforeLeave, 'inactive view params must not trigger a flywheel fetch');
    ac.abort();
  });

  it('keeps flywheel.css 100% defined --imp-* tokens with zero hex/rgb/100vw and zero HTML/eval sinks or raw <select>', () => {
    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const indexTs = readFileSync(resolve(FW_UI, 'index.ts'), 'utf8');
    const renderTs = [
      readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8'),
      readFileSync(resolve(FW_UI, 'flywheel_health_render.ts'), 'utf8'),
    ].join('\n');
    const ts = `${indexTs}\n${renderTs}`;
    const themeDir = resolve(REPO_ROOT, 'ui/theme');
    const themeFiles = [
      ...readdirSync(themeDir).filter((f) => f.endsWith('.css')).map((f) => resolve(themeDir, f)),
      ...readdirSync(resolve(themeDir, 'themes')).filter((f) => f.endsWith('.css')).map((f) => resolve(themeDir, 'themes', f)),
    ];
    const definedTokens = new Set<string>();
    for (const tf of themeFiles) {
      for (const m of readFileSync(tf, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) {
        definedTokens.add(m[1]!);
      }
    }
    const undefinedTokens = [...new Set(Array.from(css.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g), (m) => m[1]!))]
      .filter((tok) => !definedTokens.has(tok));
    assert.deepEqual(undefinedTokens, [], `flywheel.css references undefined --imp-* tokens: ${undefinedTokens.join(', ')}`);
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false, 'flywheel.css must contain zero hex colors');
    assert.equal(/\b(?:rgb|rgba|hsl|hsla)\s*\(/.test(css), false, 'flywheel.css must contain zero rgb/hsl literals');
    assert.equal(/\b100vw\b/.test(css), false, 'flywheel.css must contain zero 100vw rules');
    assert.equal(/innerHTML|outerHTML|eval\(|new Function/.test(ts), false, 'flywheel UI must contain zero HTML/eval sinks');
    assert.equal(/createElement\(\s*['"]select['"]\s*\)/.test(ts), false, 'flywheel UI must use <imp-select>, never raw <select>');
    assert.equal(/JSON\.stringify/.test(renderTs), false, 'flywheel_render.ts must not JSON.stringify payloads on the sync render path');
    assert.ok(wbMod.WORKBENCH_VIEW_IDS.includes('flywheel'), 'WORKBENCH_VIEW_IDS must include flywheel');
    assert.ok(renderTs.includes('fw-health-err'), 'healthError banner must render even when healthData is present');
    assert.equal(/if\s*\(this\._healthError\s*&&\s*!h\)/.test(renderTs), false, 'must never swallow _healthError when healthData is populated');
    assert.equal(/fw-filter-drawer/.test(`${css}\n${ts}`), false, 'legacy inline .fw-filter-drawer must be removed');
    assert.equal(/fw-triage-/.test(`${css}\n${ts}`), false, 'duplicate Flywheel triage queue classes must be removed');
    assert.equal(/setAttribute\(\s*['"]name['"]\s*,\s*['"]filter['"]\s*\)/.test(ts), false, 'flywheel UI must not use retired funnel filter icon');

    // Guard against responsive flex-direction: column inheriting flex-wrap: wrap (widens flex line past viewport).
    const cssRules = Array.from(css.matchAll(/([^{}@]+)\{([^{}]*)\}/g), (m) => [m[1]!, m[2]!] as const);
    const wrapSels = new Set<string>();
    for (const [sel, body] of cssRules) {
      if (/flex-wrap\s*:\s*wrap\b/.test(body)) {
        for (const s of sel.split(',')) wrapSels.add(s.trim());
      }
    }
    const colWrapSels: string[] = [];
    for (const [sel, body] of cssRules) {
      if (/flex-direction\s*:\s*column/.test(body) && !/flex-wrap\s*:\s*nowrap\b/.test(body)) {
        for (const s of sel.split(',')) {
          const st = s.trim();
          if (wrapSels.has(st)) colWrapSels.push(st);
        }
      }
    }
    assert.deepEqual(colWrapSels, [], `flywheel.css column flex rules must reset flex-wrap: nowrap: ${colWrapSels.join(', ')}`);
  });

  it('disambiguates blocked task counts and resolves typed queue-row blocker reasons', () => {
    assert.equal(fwMod.formatFlywheelTasksBlocked(0), '0 tasks blocked');
    assert.equal(fwMod.formatFlywheelTasksBlocked(1), '1 task blocked');
    assert.equal(fwMod.formatFlywheelTasksBlocked(3), '3 tasks blocked');
    assert.equal(fwMod.formatFlywheelBlockedTabLabel(0), 'Blocked tasks (0)');
    assert.equal(fwMod.formatFlywheelBlockedTabLabel(3), 'Blocked tasks (3)');

    const base = {
      id: 'task-1',
      title: 'Sample',
      executor_id: 'impromptu',
      executor_label: 'Impromptu',
      source_id: 'store',
      source_label: 'Store',
      stage: 'queued',
      stage_label: 'Queued',
      is_active: true,
      raw_status: 'blocked',
      priority: 1,
      stage_age_ms: 60_000,
      total_age_ms: 60_000,
      batch_tier: 'ui',
      change_ref: null,
      url: '/?view=tasks&task=task-1',
    };
    assert.deepEqual(
      fwMod.resolveFlywheelItemBlocker({
        ...base,
        blocker: { category: 'failure', label: 'Promote failed', summary: 'Promote failed: GET /api/models returned HTTP 404' },
      }),
      { category: 'failure', label: 'Promote failed', summary: 'Promote failed: GET /api/models returned HTTP 404', tone: 'danger' },
    );
    assert.deepEqual(
      fwMod.resolveFlywheelItemBlocker({
        ...base,
        raw_status: 'todo',
        blocker: { category: 'dependency', label: 'Dependency', summary: 'Blocked by 2 tasks: Schema, Host', dependency_count: 2 },
      }),
      { category: 'dependency', label: 'Dependency', summary: 'Blocked by 2 tasks: Schema, Host', tone: 'info' },
    );
    assert.equal(fwMod.resolveFlywheelItemBlocker({ ...base, raw_status: 'awaiting_trust' })?.summary, 'Waiting on owner: trust approval needed');
    assert.equal(fwMod.resolveFlywheelItemBlocker(base)?.summary, 'Blocked — no reason recorded');
    assert.equal(fwMod.resolveFlywheelItemBlocker({ ...base, is_active: false, stage: 'landed', raw_status: 'done' }), null);

    const renderTs = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    assert.equal(/\$\{[^}]*blocked[^}]*\}\s+blocked\b/.test(renderTs), false, 'no bare `N blocked` template in flywheel_render.ts');
    assert.equal(/`Blocked \(\$\{/.test(renderTs), false, 'no bare `Blocked (N)` tab label in flywheel_render.ts');
  });

  it('declares Flywheel # search tags and collects stage/blocked/executor/source tags (task-317)', async () => {
    const renderMod = await import('../flywheel_render.ts');
    assert.deepEqual(
      renderMod.FLYWHEEL_SEARCH_TAGS.map((t) => t.tag),
      ['queued', 'in_flight', 'approved', 'submitted', 'landed', 'blocked'],
    );
    const sample = {
      id: 'task-99',
      title: 'Verify tag trigger',
      executor_id: 'Impromptu',
      executor_label: 'Impromptu',
      source_id: 'local',
      source_label: 'Local',
      stage: 'in_review',
      stage_label: 'In Review',
      is_active: true,
      raw_status: 'blocked',
      priority: 1,
      stage_age_ms: 1000,
      total_age_ms: 2000,
      batch_tier: 'ui',
      change_ref: null,
      url: null,
    };
    assert.deepEqual(renderMod.collectFlywheelItemSearchTags(sample), [
      'in_flight',
      'blocked',
      'executor:impromptu',
      'source:local',
    ]);
    assert.deepEqual(
      renderMod.collectFlywheelItemSearchTags({ ...sample, stage: 'landed', is_active: false, raw_status: 'done' }),
      ['landed', 'executor:impromptu', 'source:local'],
    );
  });
});
