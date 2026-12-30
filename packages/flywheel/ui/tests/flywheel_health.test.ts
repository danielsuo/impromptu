import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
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

const [fwMod, healthRenderMod, reactiveMod] = await Promise.all([
  import('../index.ts'),
  import('../flywheel_health_render.ts'),
  import('@imp/core/reactive'),
]);

type Suite = import('../flywheel_health_render.ts').FlywheelHealthSuite;

const NOW = 1_700_000_000_000;

function mkSuite(overrides: Partial<Suite> = {}): Suite {
  return {
    suite_id: 'arch-oss',
    label: 'Arch (OSS)',
    kind: 'static',
    gate: 'triage',
    last_run_at_ms: NOW - 300_000,
    last_status: 'pass',
    ratchet_ok: true,
    metrics: [],
    open_violations: [],
    history: [],
    ...overrides,
  };
}

describe('packages/flywheel/ui — M2.2 compact 1-row Project Health scorecard & honest policy', () => {
  it('classifies ratchet metrics without false 80%-proximity warnings across down, up, zero & NaN bounds', () => {
    // 99.9% of limit (29,097 / 29,110) and exact 100% of limit (6 / 6) are strictly within_limit — never false-warn!
    const near100 = fwMod.classifyHealthMetric({
      id: 'vendor_deploy_loc',
      label: 'Vendor deploy LOC (G12)',
      value: 29_097,
      unit: 'loc',
      direction: 'down',
      baseline: 29_110,
      target: 4_000,
    });
    assert.equal(near100.state, 'within_limit');
    assert.equal(near100.goalGap, true);
    assert.notEqual(near100.tone, 'warn');
    assert.notEqual(near100.tone, 'danger');

    const exactCap = fwMod.classifyHealthMetric({
      id: 'l2_sibling_dep_edges',
      label: 'L2 sibling edges (G1)',
      value: 6,
      unit: 'edges',
      direction: 'down',
      baseline: 6,
      target: 0,
    });
    assert.equal(exactCap.state, 'within_limit');
    assert.notEqual(exactCap.tone, 'warn');

    // True ratchet breach (+100 over ceiling) -> over_limit.
    const over = fwMod.classifyHealthMetric({
      id: 'ui_domain_api_loc',
      label: 'LOC in clients/web/src/api_*.rs (G10)',
      value: 24_877,
      unit: 'loc',
      direction: 'down',
      baseline: 24_777,
      target: 1_500,
    });
    assert.equal(over.state, 'over_limit');
    assert.equal(over.tone, 'warn');

    // Zero goal reached -> at_goal.
    const goal = fwMod.classifyHealthMetric({
      id: 'vendor_build_cycles',
      label: 'Vendor BUILD cycles (G12)',
      value: 0,
      unit: 'cycles',
      direction: 'down',
      baseline: 0,
      target: 0,
    });
    assert.equal(goal.state, 'at_goal');
    assert.equal(goal.tone, 'ok');

    // Direction: up — below floor breaches, between floor and target is within_limit, >= target is at_goal.
    assert.equal(
      fwMod.classifyHealthMetric({ id: 'hit', label: 'Hit rate', value: 78, unit: '%', direction: 'up', baseline: 80, target: 95 }).state,
      'over_limit',
    );
    assert.equal(
      fwMod.classifyHealthMetric({ id: 'hit', label: 'Hit rate', value: 82, unit: '%', direction: 'up', baseline: 80, target: 95 }).state,
      'within_limit',
    );
    assert.equal(
      fwMod.classifyHealthMetric({ id: 'hit', label: 'Hit rate', value: 96, unit: '%', direction: 'up', baseline: 80, target: 95 }).state,
      'at_goal',
    );

    // Non-finite with hard limit fails closed; unbounded non-finite is observed.
    assert.equal(
      fwMod.classifyHealthMetric({ id: 'x', label: 'Guarded', value: Number.NaN, unit: 'ms', direction: 'down', baseline: 10, target: 0 }).state,
      'over_limit',
    );
    const nan = fwMod.classifyHealthMetric({
      id: 'y',
      label: 'Unbounded',
      value: Number.NaN,
      unit: 'ms',
      direction: 'down',
      baseline: null,
      target: null,
    });
    assert.equal(nan.state, 'observed');
    assert.equal(nan.tone, 'neutral');
  });

  it('never renders non-blocking suites red, honors baseline_capped/fixing/snoozed, and isolates retired/disabled suites', () => {
    // Non-blocking triage breach -> needs_triage (warn, NEVER danger).
    const triageBreach = fwMod.presentHealthSuite(
      mkSuite({
        suite_id: 'arch-oss',
        gate: 'triage',
        last_status: 'fail',
        ratchet_ok: false,
        display_status: 'needs_triage',
        counts: { unhandled_errors: 2, over_limit: 1 },
      }),
    );
    assert.equal(triageBreach.status, 'needs_triage');
    assert.equal(triageBreach.tone, 'warn');
    assert.notEqual(triageBreach.tone, 'danger');
    assert.match(triageBreach.summary, /1 limit breached · 2 errors/);

    // Reconcile `Needs triage (2)` with mixed errors + warnings instead of opaque `8 findings`.
    const mixedEff = fwMod.presentHealthSuite(
      mkSuite({
        suite_id: 'runtime-efficiency',
        gate: 'triage',
        last_status: 'fail',
        ratchet_ok: true,
        display_status: 'needs_triage',
        counts: { unhandled_errors: 2, unhandled_warnings: 6 },
        violation_gates: [{ gate_id: 'EFF-LAND-01', count: 3 }],
      }),
    );
    assert.equal(mixedEff.badgeLabel, 'Needs triage (2)');
    assert.equal(mixedEff.summary, '2 errors, 6 warnings (EFF-LAND-01)');
    assert.equal(
      healthRenderMod.compactHealthFreshnessLabel('Current · no matching changes since @1052058932'),
      'Unchanged · @1052058932',
    );
    assert.equal(
      healthRenderMod.compactHealthFreshnessLabel('1h 30m ago · next 4h 29m'),
      '1h 30m ago · next 4h 29m',
    );

    // Even if a malformed payload claims display_status='blocking_fail' on advisory/triage, clamp out of red!
    const clampedAdv = fwMod.presentHealthSuite(
      mkSuite({ suite_id: 'adv', gate: 'advisory', last_status: 'fail', display_status: 'blocking_fail' }),
    );
    assert.notEqual(clampedAdv.status, 'blocking_fail');
    assert.notEqual(clampedAdv.tone, 'danger');

    // Advisory suite with only baseline_capped metrics & ratchet_ok=true -> passing (ok), zero false warning!
    const cappedPass = fwMod.presentHealthSuite(
      mkSuite({
        suite_id: 'arch-vendor',
        gate: 'advisory',
        last_status: 'warn',
        ratchet_ok: true,
        open_violations: [
          { fingerprint: 'fp-cap', severity: 'warning', summary: 'deploy LOC tracked', baseline_capped: true },
        ],
        metrics: [
          { id: 'vendor_deploy_loc', label: 'Vendor deploy LOC', value: 29_000, unit: 'loc', direction: 'down', baseline: 29_110, target: 4_000 },
        ],
      }),
    );
    assert.equal(cappedPass.status, 'passing');
    assert.equal(cappedPass.tone, 'ok');

    // Triage suite whose findings are all actively bound to tasks -> fixing (info, not red/amber).
    const fixing = fwMod.presentHealthSuite(
      mkSuite({
        suite_id: 'dag_integrity',
        gate: 'triage',
        last_status: 'fail',
        ratchet_ok: true,
        display_status: 'fixing',
        counts: { fixing: 2, unhandled_errors: 0 },
        linked_tasks: ['task-41', 'task-42'],
      }),
    );
    assert.equal(fixing.status, 'fixing');
    assert.equal(fixing.tone, 'accent');

    // True blocking gate failure -> blocking_fail (danger — the ONLY red state).
    const blk = fwMod.presentHealthSuite(
      mkSuite({ suite_id: 'verify-fast', gate: 'blocking', last_status: 'fail', ratchet_ok: false }),
    );
    assert.equal(blk.status, 'blocking_fail');
    assert.equal(blk.tone, 'danger');

    // Overview excludes retired (configured=false) and disabled (enabled=false) suites from active counts.
    const ov = fwMod.summarizeHealthOverview(
      [
        mkSuite({ suite_id: 'pass-1', display_status: 'passing' }),
        mkSuite({ suite_id: 'tri-1', display_status: 'needs_triage', counts: { unhandled_errors: 2 } }),
        mkSuite({ suite_id: 'fix-1', display_status: 'fixing', counts: { fixing: 1 } }),
        mkSuite({ suite_id: 'pending-1', last_run_at_ms: null, last_status: 'pending' }),
        mkSuite({ suite_id: 'retired-1', last_status: 'fail', ratchet_ok: false, enabled: false, configured: false }),
        mkSuite({ suite_id: 'disabled-1', last_status: 'fail', enabled: false, configured: true }),
      ],
      NOW,
      null,
    );
    assert.equal(ov.active.length, 4);
    assert.equal(ov.blockingCount, 0);
    assert.equal(ov.needsTriageCount, 1);
    assert.equal(ov.fixingCount, 1);
    assert.equal(ov.passingCount, 1);
    assert.equal(ov.notRunCount, 1);
    assert.equal(ov.retiredCount, 1);
    assert.equal(ov.disabledCount, 1);
  });

  it('evaluates revision/cron freshness, parses violation rules/task refs, and reconciles triage counts', () => {
    assert.equal(fwMod.estimateHealthCronIntervalMs('0 */6 * * *'), 6 * 3_600_000);
    assert.equal(fwMod.formatHealthCron('0 */6 * * *'), 'Every 6h');
    assert.equal(fwMod.formatHealthCron('0 9 * * 1'), 'Every 7d');
    assert.equal(fwMod.formatHealthCron('*/15 * * * *'), 'Every 15m');

    assert.equal(
      fwMod.evaluateHealthFreshness(mkSuite({ last_run_at_ms: NOW - 60_000, last_promoted_rev: 500 }), NOW, 500).state,
      'current',
    );
    // Unrelated global promotion does NOT falsely stale a path-scoped suite; matching last_relevant_rev DOES.
    assert.equal(
      fwMod.evaluateHealthFreshness(
        mkSuite({ trigger_paths: ['vendor/**'], last_run_at_ms: NOW - 600_000, last_promoted_rev: 498, last_relevant_rev: 498 }),
        NOW,
        500,
      ).state,
      'current',
    );
    assert.equal(
      fwMod.evaluateHealthFreshness(
        mkSuite({
          trigger_paths: ['vendor/**'],
          last_run_at_ms: NOW - 600_000,
          last_promoted_rev: 498,
          last_relevant_rev: 500,
          last_relevant_at_ms: NOW - 600_000,
        }),
        NOW,
        500,
      ).state,
      'stale',
    );
    const postFix = fwMod.evaluateHealthFreshness(
      mkSuite({
        last_run_at_ms: NOW - 60_000,
        freshness: { state: 'stale', label: 'Fix promoted · recheck due', detail: 'Fix landed after check', fix_promoted_since_run: true },
      }),
      NOW,
      500,
    );
    assert.equal(postFix.state, 'stale');
    assert.equal(postFix.fixPromotedSinceRun, true);
    assert.equal(
      fwMod.evaluateHealthFreshness(
        mkSuite({ kind: 'semantic', schedule_cron: '0 9 * * 1', last_run_at_ms: NOW - 3 * 86_400_000 }),
        NOW,
        null,
      ).state,
      'scheduled_ok',
    );

    const pv = fwMod.parseHealthViolation({
      fingerprint: 'fp-1',
      gate_id: 'G12',
      severity: 'error',
      summary: '[export-leak] docs/guide.md:42: task-88 blocks task-12',
      path: 'docs/guide.md',
      line: 42,
    });
    assert.equal(pv.gateId, 'G12');
    assert.equal(pv.location, 'docs/guide.md:42');
    assert.deepEqual(pv.taskRefs, ['task-88', 'task-12']);

    assert.deepEqual(
      fwMod.normalizeTriageCounts({ pending: 3, fixing: 2, snoozed: 4, dismissed: 1 }),
      { pending: 3, fixing: 2, snoozed: 4, dismissed: 1 },
    );
  });

  it('caches slim vs ?detail=full health independently and passes force:true on suite runs', async () => {
    const reqs: Array<{ url: string; method: string; body: string | null }> = [];
    let cbs: import('../index.ts').FlywheelViewCallbacks = {};
    const fakeDoc = {
      defaultView: null,
      visibilityState: 'visible',
      createElement: () => ({
        setCallbacks(c: typeof cbs) { cbs = c; },
        setState() {},
        closeFilters() {},
        resolveFocusElement() { return null; },
        remove() {},
      }),
      addEventListener() {},
      removeEventListener() {},
    };
    let factory!: (r: unknown, c: unknown) => void;
    fwMod.registerWidgets(
      { register: (_m: unknown, o: { factory: typeof factory }) => { factory = o.factory; } } as never,
      {
        client: {
          async fetch(url, init) {
            reqs.push({ url, method: init?.method ?? 'GET', body: init?.body ? String(init.body) : null });
            if (url.endsWith('/health/run')) return new Response(JSON.stringify({ ok: true }), { status: 200 });
            if (url.includes('/health')) {
              return new Response(JSON.stringify({ now_ms: NOW, detail: url.includes('detail=full') ? 'full' : 'slim', suites: [] }), {
                status: 200,
                headers: { etag: url.includes('detail=full') ? '"hf"' : '"hs"' },
              });
            }
            return new Response(
              JSON.stringify({
                window: '24h',
                window_ms: 86_400_000,
                now_ms: NOW,
                warming: false,
                filters: { executor: 'all', source: 'all' },
                summary: {
                  active_wip: 0, queued: 0, in_flight: 0, approved_waiting: 0, submitted_promoting: 0,
                  blocked: 0, landed_in_window: 0, throughput_per_day: 0, pending_triage_count: 0,
                  median_cycle_ms: null, p90_cycle_ms: null, bottleneck_stage: null, bottleneck_label: null,
                },
                stages: [],
                pressure_series: { bucket_ms: 3_600_000, buckets: [] },
                throughput_series: { bucket_ms: 3_600_000, buckets: [] },
                executors: [],
                sources: [],
                items: [],
              }),
              { status: 200, headers: { etag: '"d0"' } },
            );
          },
        },
      },
    );
    const ac = new AbortController();
    factory(
      { ownerDocument: fakeDoc, replaceChildren() {} },
      {
        params: { peek: () => ({ view: 'flywheel' }), subscribe: () => () => {} },
        state: {
          sync: reactiveMod.signal({
            storeId: 's', phase: 'live' as const, lastSeq: 1,
            pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null,
          }),
        },
        signal: ac.signal,
      },
    );
    await new Promise((r) => setTimeout(r, 10));
    assert.ok(reqs.some((r) => r.url === '/api/flywheel/health'));
    assert.equal(reqs.some((r) => r.url.includes('detail=full')), false);

    cbs.onLoadFullHealth?.();
    await new Promise((r) => setTimeout(r, 10));
    assert.ok(reqs.some((r) => r.url === '/api/flywheel/health?detail=full'));

    cbs.onRunHealth?.({ suiteId: 'paused-suite', force: true });
    await new Promise((r) => setTimeout(r, 10));
    const runReq = reqs.find((r) => r.url === '/api/flywheel/health/run');
    assert.deepEqual(JSON.parse(runReq!.body!), { suite_id: 'paused-suite', force: true });
    // After run finishes with wantFull latched, refresh preserves ?detail=full.
    assert.equal(reqs.filter((r) => r.url.includes('/health') && r.method === 'GET').at(-1)?.url, '/api/flywheel/health?detail=full');
    ac.abort();
  });

  it('formats dense metric chips, summaries, mobile freshness, deduplicated suite sublines & default drawer tab', () => {
    // Goal-only chips stay concise so long values never repeat or crush metric names.
    const above = fwMod.classifyHealthMetric({
      id: 'uncached_tok',
      label: 'Uncached tokens per landed change',
      value: 1_694_026.17,
      unit: 'tok',
      direction: 'down',
      baseline: null,
      target: 850_000,
    });
    assert.equal(above.state, 'above_goal');
    assert.equal(above.statusText, 'Above goal');
    assert.equal(above.boundsText, 'goal 850,000 tok');

    const below = fwMod.classifyHealthMetric({
      id: 'hit_rate',
      label: 'KV-Cache Hit Rate',
      value: 88.5,
      unit: '%',
      direction: 'up',
      baseline: null,
      target: 95,
    });
    assert.equal(below.state, 'above_goal');
    assert.equal(below.statusText, 'Below goal');

    // Passing summary omits filler words while keeping exact counts.
    const passSum = fwMod.presentHealthSuite(
      mkSuite({
        metrics: [
          { id: 'a', label: 'A', value: 2, unit: 'count', direction: 'down', baseline: 3, target: 0 },
          { id: 'b', label: 'B', value: 1, unit: 'count', direction: 'down', baseline: 2, target: 0 },
          { id: 'c', label: 'C', value: 0, unit: 'count', direction: 'down', baseline: 0, target: 0 },
        ],
        counts: { baseline_capped: 13, within_limit: 2, at_goal: 1 },
      }),
    );
    assert.equal(passSum.summary, '3 limits OK · 2 toward goal · 13 capped');

    // Short mobile freshness strips redundant revisions/next-due tails while keeping desktop labels & stale honesty.
    assert.equal(
      healthRenderMod.compactHealthFreshnessLabel('Current · no matching changes since @1000000512', true),
      'Unchanged',
    );
    assert.equal(healthRenderMod.compactHealthFreshnessLabel('Current · @1000000512', true), 'Current');
    assert.equal(healthRenderMod.compactHealthFreshnessLabel('2h 2m ago · next 3h 56m', true), '2h 2m ago');
    assert.equal(healthRenderMod.compactHealthFreshnessLabel('Stale · behind @1000000512', true), 'Stale');
    assert.equal(healthRenderMod.compactHealthFreshnessLabel('Stale · 9h ago', true), 'Stale · 9h ago');
    assert.equal(healthRenderMod.compactHealthFreshnessLabel('Not run', true), 'Not run');

    // Suite drawer subline drops duplicate @rev only on an exact whole-number match (never @50 inside @500).
    const buildSub = healthRenderMod.buildSuiteDrawerSubline;
    assert.equal(
      buildSub(
        mkSuite({ suite_id: 'arch-semantic', last_promoted_rev: 500, last_duration_ms: 26_932 }),
        'Every 7d + path changes',
        'Current · @500',
      ),
      'arch-semantic · Every 7d + path changes · 26.9s',
    );
    assert.equal(
      buildSub(
        mkSuite({ suite_id: 'arch-semantic', last_promoted_rev: 50, last_duration_ms: 26_932 }),
        'Every 7d + path changes',
        'Stale · behind @500',
      ),
      'arch-semantic · Every 7d + path changes · run @50 · 26.9s',
    );
    assert.equal(
      buildSub(
        mkSuite({ suite_id: 'arch-oss', last_promoted_rev: null, last_revision: 'abcdef0123456789' }),
        'Manual',
        'Current · 5m ago',
      ),
      'arch-oss · Manual · rev abcdef012345',
    );

    // Clean suites with metrics default to Checks; findings, errors, breaches, never-run & metricless stay on Findings.
    const defaultTab = healthRenderMod.defaultSuiteDrawerTab;
    const okMetric = { id: 'm1', label: 'M1', value: 0, unit: 'count', direction: 'down', baseline: 0, target: 0 };
    assert.equal(defaultTab(mkSuite({ metrics: [okMetric] })), 'checks');
    assert.equal(
      defaultTab(
        mkSuite({
          metrics: [okMetric],
          open_violations_count: 1,
          open_violations: [{ fingerprint: 'fp-c', severity: 'warning', summary: 'capped', baseline_capped: true }],
        }),
      ),
      'checks',
    );
    assert.equal(defaultTab(mkSuite({ metrics: [] })), 'findings');
    assert.equal(defaultTab(mkSuite({ metrics: [okMetric], last_run_at_ms: null })), 'findings');
    assert.equal(defaultTab(mkSuite({ metrics: [okMetric], last_error: 'runner timed out' })), 'findings');
    assert.equal(
      defaultTab(
        mkSuite({
          metrics: [okMetric],
          open_violations: [{ fingerprint: 'fp-1', severity: 'warning', summary: 'open issue' }],
        }),
      ),
      'findings',
    );
    assert.equal(
      defaultTab(
        mkSuite({
          metrics: [{ id: 'm2', label: 'M2', value: 5, unit: 'count', direction: 'down', baseline: 2, target: 0 }],
        }),
      ),
      'findings',
    );
    assert.equal(
      defaultTab(
        mkSuite({
          metrics: [okMetric],
          ratchet_resolution: { binding_id: 'b-1', triage_status: 'pending' },
        }),
      ),
      'findings',
    );
  });
});

