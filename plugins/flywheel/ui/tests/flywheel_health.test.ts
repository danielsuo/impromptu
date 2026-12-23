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

const [fwMod, reactiveMod] = await Promise.all([
  import('../index.ts'),
  import('@imp/core/reactive'),
]);

type Suite = import('../flywheel_health_render.ts').FlywheelHealthSuite;

function mkSuite(overrides: Partial<Suite> = {}): Suite {
  return {
    suite_id: 'arch-oss',
    label: 'Arch (OSS)',
    kind: 'static',
    gate: 'advisory',
    last_run_at_ms: 1_700_000_000_000 - 300_000,
    last_status: 'pass',
    ratchet_ok: true,
    metrics: [],
    open_violations: [],
    history: [],
    ...overrides,
  };
}

describe('plugins/flywheel/ui — Project Health projection & controller', () => {
  it('classifies zero-baseline, near-100%, over-limit, up-direction, and non-finite metrics accurately', () => {
    const zeroGoal = fwMod.classifyHealthMetric(
      { id: 'vendor_build_cycles', label: 'Vendor BUILD cycles (G12)', value: 0, unit: 'cycles', direction: 'down', baseline: 0, target: 0 },
      80,
    );
    assert.equal(zeroGoal.state, 'at_goal');
    assert.equal(zeroGoal.statusText, 'At goal');
    assert.equal(zeroGoal.showMeter, false);
    assert.equal(zeroGoal.meta.title, 'Build dependency cycles');
    assert.equal(zeroGoal.meta.gate, 'G12');

    const near100 = fwMod.classifyHealthMetric(
      { id: 'vendor_deploy_loc', label: 'Vendor deploy LOC (G12)', value: 29097, unit: 'loc', direction: 'down', baseline: 29110, target: 4000 },
      80,
    );
    assert.equal(near100.state, 'near_limit');
    assert.equal(near100.usedPctText, '99.9%');
    assert.equal(near100.statusText, 'Near limit (13 left)');
    assert.equal(near100.valueText, '29,097 LOC');
    assert.equal(near100.showMeter, true);
    assert.equal(near100.warnTickPct, 80);

    const over = fwMod.classifyHealthMetric(
      { id: 'ui_domain_api_loc', label: 'LOC in ui/src/api_*.rs (G10)', value: 24877, unit: 'loc', direction: 'down', baseline: 24777, target: 1500 },
      80,
    );
    assert.equal(over.state, 'over_limit');
    assert.equal(over.statusText, 'Over limit (+100)');
    assert.equal(over.usedPctText, '100.4%');
    assert.match(over.failureSentence ?? '', /100 LOC over its 24,777 limit/);

    const atLimit = fwMod.classifyHealthMetric(
      { id: 'l2_sibling_dep_edges', label: 'L2 sibling edges (G1)', value: 6, unit: 'edges', direction: 'down', baseline: 6, target: 0 },
      80,
    );
    assert.equal(atLimit.state, 'at_limit');
    assert.equal(atLimit.usedPctText, '100%');
    assert.equal(atLimit.statusText, 'At limit (0 left)');

    const upBelow = fwMod.classifyHealthMetric(
      { id: 'cache_hit_rate_pct', label: 'KV-Cache Hit Rate', value: 78, unit: '%', direction: 'up', baseline: 80, target: 95 },
      80,
    );
    assert.equal(upBelow.state, 'over_limit');
    assert.equal(upBelow.statusText, 'Below floor (−2%)');

    const upNear = fwMod.classifyHealthMetric(
      { id: 'cache_hit_rate_pct', label: 'KV-Cache Hit Rate', value: 82, unit: '%', direction: 'up', baseline: 80, target: 95 },
      80,
    );
    assert.equal(upNear.state, 'near_limit');
    assert.equal(upNear.statusText, 'Near floor (2% margin)');

    const upGoal = fwMod.classifyHealthMetric(
      { id: 'cache_hit_rate_pct', label: 'KV-Cache Hit Rate', value: 96, unit: '%', direction: 'up', baseline: 80, target: 95 },
      80,
    );
    assert.equal(upGoal.state, 'at_goal');

    const nanMetric = fwMod.classifyHealthMetric(
      { id: 'custom_x', label: 'Custom X', value: Number.NaN, unit: 'ms', direction: 'down', baseline: 10, target: 0 },
      80,
    );
    assert.equal(nanMetric.state, 'unbounded');
    assert.equal(nanMetric.valueText, '—');
    assert.equal(nanMetric.showMeter, false);

    assert.equal(fwMod.formatHealthUsedPct(100.02), '>100%');
    assert.equal(fwMod.formatHealthUsedPct(0.1), '<1%');
    assert.equal(fwMod.formatHealthUsedPct(99.99), '99.9%');
  });

  it('partitions retired/disabled suites out of active counts and defaults omitted flags to active', () => {
    const ov = fwMod.summarizeHealthOverview(
      [
        mkSuite({ suite_id: 'arch-oss', last_status: 'warn', gate: 'advisory' }), // omitted enabled/configured -> active
        mkSuite({ suite_id: 'arch-vendor', label: 'Arch (Vendor)', last_status: 'fail', ratchet_ok: false, gate: 'advisory', enabled: true, configured: true }),
        mkSuite({ suite_id: 'arch-semantic', last_status: 'pending', last_run_at_ms: null, gate: 'triage', enabled: true, configured: true }),
        mkSuite({ suite_id: 'runtime-efficiency', last_status: 'pending', last_run_at_ms: null, gate: 'triage', enabled: true, configured: true }),
        mkSuite({ suite_id: 'arch-static', last_status: 'fail', ratchet_ok: false, enabled: false, configured: false }),
        mkSuite({ suite_id: 'paused-suite', last_status: 'warn', enabled: false, configured: true }),
      ],
      false,
      true,
    );
    assert.equal(ov.active.length, 4);
    assert.equal(ov.failCount, 1);
    assert.equal(ov.blockingFailCount, 0);
    assert.equal(ov.warnCount, 1);
    assert.equal(ov.passCount, 0);
    assert.equal(ov.pendingCount, 2);
    assert.equal(ov.retiredCount, 1);
    assert.equal(ov.disabledCount, 1);
    assert.equal(ov.badgeText, '1 failed · non-blocking');
    assert.match(ov.verdictText, /none block landing/);
    assert.deepEqual(ov.attention.map((s) => s.suite_id), ['arch-vendor', 'arch-oss']);

    const blocking = fwMod.summarizeHealthOverview(
      [
        mkSuite({ suite_id: 'adv-fail', last_status: 'fail', ratchet_ok: false, gate: 'advisory' }),
        mkSuite({ suite_id: 'blk-fail', last_status: 'fail', ratchet_ok: false, gate: 'blocking' }),
      ],
      false,
      true,
    );
    assert.equal(blocking.blockingFailCount, 1);
    assert.equal(blocking.badgeText, '1 blocking failure');
    assert.equal(blocking.attention[0]!.suite_id, 'blk-fail');

    const onlyRetired = fwMod.summarizeHealthOverview(
      [mkSuite({ suite_id: 'old', last_status: 'fail', ratchet_ok: false, enabled: false, configured: false })],
      false,
      true,
    );
    assert.equal(onlyRetired.hasIssue, false);
    assert.equal(onlyRetired.badgeText, '0 active · 1 retired');
  });

  it('formats cron schedules, suite descriptions, and honest freshness/revision states', () => {
    assert.equal(fwMod.formatHealthCron('0 */6 * * *'), 'every 6h (UTC)');
    assert.equal(fwMod.formatHealthCron('0 9 * * 1'), 'Mondays at 09:00 UTC');
    assert.equal(fwMod.formatHealthCron('*/15 * * * *'), 'every 15 min');
    assert.equal(fwMod.formatHealthCron('30 2 * * *'), 'daily at 02:30 UTC');
    assert.equal(fwMod.formatHealthCron('0 0 1 * *'), 'UTC cron 0 0 1 * *');

    const vendorDesc = fwMod.describeHealthSuite(
      mkSuite({
        suite_id: 'arch-vendor',
        label: 'Arch (Vendor)',
        gate: 'advisory',
        trigger_paths: ['vendor/**'],
      }),
    );
    assert.equal(vendorDesc.title, 'Vendor Architecture');
    assert.equal(vendorDesc.gateLabel, 'Advisory');
    assert.equal(vendorDesc.cadenceText, 'Runs on changes to vendor/**');

    const now = 1_700_000_000_000;
    const legacy = fwMod.evaluateHealthFreshness(mkSuite({ last_run_at_ms: now - 600_000 }), now, 500);
    assert.equal(legacy.state, 'recent');
    assert.equal(legacy.revisionText, 'rev not recorded');

    const current = fwMod.evaluateHealthFreshness(
      mkSuite({ last_run_at_ms: now - 600_000, last_promoted_rev: 500 }),
      now,
      500,
    );
    assert.equal(current.state, 'current');
    assert.equal(current.label, 'Current rev');

    const staleRev = fwMod.evaluateHealthFreshness(
      mkSuite({ last_run_at_ms: now - 60_000, last_promoted_rev: 499 }),
      now,
      500,
    );
    assert.equal(staleRev.state, 'stale');
    assert.match(staleRev.detail, /499.*500/);

    const staleAge = fwMod.evaluateHealthFreshness(
      mkSuite({ last_run_at_ms: now - 5 * 3_600_000 }),
      now,
      null,
    );
    assert.equal(staleAge.state, 'stale');

    const weeklyFresh = fwMod.evaluateHealthFreshness(
      mkSuite({ kind: 'semantic', schedule_cron: '0 9 * * 1', last_run_at_ms: now - 3 * 86_400_000 }),
      now,
      null,
    );
    assert.equal(weeklyFresh.state, 'recent');
  });

  it('parses inline violation rules/locations and explains errors alongside prior findings', () => {
    const pv = fwMod.parseHealthViolation({
      fingerprint: 'fp1',
      gate_id: 'G12',
      severity: 'error',
      summary: '[export-leak] docs/guide.md:42: forbidden symbol in exported doc',
      path: 'vendor',
    });
    assert.equal(pv.ruleText, 'G12 · export-leak');
    assert.equal(pv.location, 'docs/guide.md:42');
    assert.equal(pv.summary, 'forbidden symbol in exported doc');

    const now = 1_700_000_000_000;
    const errSuite = mkSuite({
      last_status: 'error',
      ratchet_ok: false,
      last_error: 'command exited 2\nstderr detail line 2',
      open_triage_count: 0,
      open_violations_count: 19,
      open_violations: [{ fingerprint: 'fp1', severity: 'error', summary: 'old finding' }],
    });
    const expl = fwMod.explainHealthSuite(
      errSuite,
      [],
      fwMod.describeHealthSuite(errSuite),
      fwMod.evaluateHealthFreshness(errSuite, now, null),
      80,
    );
    assert.equal(expl.errorPreview, 'command exited 2');
    assert.equal(expl.hasMoreError, true);
    assert.match(expl.body, /19 findings listed below come from the last completed run/);

    const warnSuite = mkSuite({
      last_status: 'warn',
      ratchet_ok: true,
      open_triage_count: 0,
      open_violations_count: 113,
      violation_counts: { error: 55, warning: 58, info: 0 },
    });
    const wExpl = fwMod.explainHealthSuite(
      warnSuite,
      [],
      fwMod.describeHealthSuite(warnSuite),
      fwMod.evaluateHealthFreshness(warnSuite, now, null),
      80,
    );
    assert.match(wExpl.body, /113 open findings \(55 errors · 58 warnings\)/);

    // Goal-only suites (baseline: null, e.g. runtime-efficiency & coordination-axioms)
    // must not claim metrics stayed within ratchet limits when none are configured.
    const goalOnlyMetrics = [
      fwMod.classifyHealthMetric(
        { id: 'landing_time_p50_mins', label: 'p50', value: 110.7, unit: 'min', direction: 'down', baseline: null, target: 60 },
        80,
      ),
      fwMod.classifyHealthMetric(
        { id: 'cache_hit_rate_pct', label: 'Cache', value: 96.2, unit: '%', direction: 'up', baseline: null, target: 95 },
        80,
      ),
      fwMod.classifyHealthMetric(
        { id: 'role_prompt_max_tokens', label: 'Max tokens', value: 1, unit: 'est_tokens', direction: 'down', baseline: null, target: 800 },
        80,
      ),
      fwMod.classifyHealthMetric(
        { id: 'samples_usage_events', label: 'Calls', value: 100, unit: 'calls', direction: 'up', baseline: null, target: null },
        80,
      ),
    ];
    assert.equal(goalOnlyMetrics[2]!.valueText, '1 est. token');
    const goalFailSuite = mkSuite({
      suite_id: 'runtime-efficiency',
      kind: 'runtime',
      gate: 'triage',
      last_status: 'fail',
      ratchet_ok: false,
      open_violations_count: 4,
      violation_counts: { error: 4, warning: 0, info: 0 },
    });
    const gFail = fwMod.explainHealthSuite(
      goalFailSuite,
      goalOnlyMetrics,
      fwMod.describeHealthSuite(goalFailSuite),
      fwMod.evaluateHealthFreshness(goalFailSuite, now, null),
      80,
    );
    assert.match(gFail.body, /4 error findings reported; 1 check is not yet at goal \(no hard ratchet limit set\)\./);
    assert.doesNotMatch(gFail.body, /stayed within their ratchet limits/);

    const goalWarnSuite = mkSuite({
      suite_id: 'coordination-axioms',
      last_status: 'warn',
      ratchet_ok: true,
      open_violations_count: 2,
      violation_counts: { error: 0, warning: 2, info: 0 },
    });
    const gWarn = fwMod.explainHealthSuite(
      goalWarnSuite,
      goalOnlyMetrics,
      fwMod.describeHealthSuite(goalWarnSuite),
      fwMod.evaluateHealthFreshness(goalWarnSuite, now, null),
      80,
    );
    assert.match(gWarn.body, /2 open findings \(2 warnings\) remain open \(no hard ratchet limits configured\)\./);

    const goalPassSuite = mkSuite({ suite_id: 'coordination-axioms', last_status: 'pass', ratchet_ok: true });
    const gPass = fwMod.explainHealthSuite(
      goalPassSuite,
      goalOnlyMetrics,
      fwMod.describeHealthSuite(goalPassSuite),
      fwMod.evaluateHealthFreshness(goalPassSuite, now, null),
      80,
    );
    assert.match(gPass.body, /Passed with no failing findings across 4 tracked checks\./);

    const emptyFailSuite = mkSuite({
      last_status: 'fail',
      ratchet_ok: false,
      open_violations_count: 1,
      violation_counts: { error: 1, warning: 0, info: 0 },
    });
    const eFail = fwMod.explainHealthSuite(
      emptyFailSuite,
      [],
      fwMod.describeHealthSuite(emptyFailSuite),
      fwMod.evaluateHealthFreshness(emptyFailSuite, now, null),
      80,
    );
    assert.equal(eFail.body, '1 error finding reported.');

    const axiomMetric = fwMod.classifyHealthMetric(
      { id: 'commit_before_hooks', label: 'Hooks', value: 1, unit: 'hooks', direction: 'down', baseline: 10, target: 4 },
      80,
    );
    assert.equal(axiomMetric.meta.title, 'Pre-commit Store hooks');
    assert.equal(axiomMetric.valueText, '1 hook');
    const axiomViol = fwMod.parseHealthViolation({
      fingerprint: 'fp-ax',
      gate_id: 'SEM-AXIOM',
      severity: 'error',
      summary: 'hook ceiling exceeded',
    });
    assert.equal(axiomViol.ruleText, 'SEM-AXIOM · Coordination axioms');
  });

  it('fetches and caches ?detail=full separately across refreshes and passes force on disabled suite runs', async () => {
    const jsonResp = (body: unknown, etag?: string) =>
      new Response(JSON.stringify(body), {
        status: 200,
        headers: { 'content-type': 'application/json', ...(etag ? { etag } : {}) },
      });
    const dash = {
      window: '24h', executor: 'all', source: 'all', now_ms: 1_700_000_000_000, compute_ms: 1,
      executors: [], sources: [],
      summary: {
        pending_triage_count: 0, active_wip: 0, queued: 0, todo_count: 0, blocked_count: 0,
        working: 0, in_review: 0, in_flight: 0, workers_active: 0, workers_max: 2,
        reviewers_active: 0, approved: 0, submitted: 0, promoting_refs: null,
        landed_in_window: 0, landed_today: 0, landed_last_1h: 0, changes_per_hr: 0,
        rolling_changes_per_hr: 0, bottleneck_stage: null, bottleneck_reason: null,
        median_cycle_ms: null, p90_cycle_ms: null,
      },
      stages: [],
      pressure_series: { bucket_ms: 3_600_000, buckets: [] },
      throughput_series: { bucket_ms: 3_600_000, buckets: [] },
      lane_health: {
        submit_lane: { state: 'idle', queued: 0, active: 0 },
        promote_lane: { state: 'idle', promoting: 0, last_promoted_rev: 10 },
        circuit_breaker: { state: 'closed', parked_count: 0 },
      },
      items: [],
    };
    const calls: Array<{ url: string; inm: string | null; body: string | null }> = [];
    const client = {
      fetch: async (url: string, init?: RequestInit): Promise<Response> => {
        const hdrs = init?.headers as Record<string, string> | undefined;
        const inm = hdrs?.['If-None-Match'] ?? null;
        calls.push({ url, inm, body: typeof init?.body === 'string' ? init.body : null });
        if (url.startsWith('/api/flywheel/dashboard')) return jsonResp(dash, '"d1"');
        if (url === '/api/flywheel/health') {
          return jsonResp({ enabled: true, detail_full: false, now_ms: 1, ratchet_warn_pct: 80, open_triage_count: 0, suites: [] }, '"h-slim"');
        }
        if (url === '/api/flywheel/health?detail=full') {
          if (inm === '"h-full"') return new Response(null, { status: 304 });
          return jsonResp({ enabled: true, detail_full: true, now_ms: 2, ratchet_warn_pct: 80, open_triage_count: 0, suites: [] }, '"h-full"');
        }
        if (url === '/api/flywheel/health/run') return jsonResp({ suites_run: 1 });
        return new Response('not found', { status: 404 });
      },
    };
    const rafQueue: Array<() => void> = [];
    const flush = async (): Promise<void> => {
      await new Promise<void>((r) => setImmediate(r));
      await new Promise<void>((r) => setImmediate(r));
      for (const fn of rafQueue.splice(0)) fn();
    };
    const patches: Array<Record<string, unknown>> = [];
    let cbs: {
      onLoadFullHealth?: () => void;
      onRefresh?: () => void;
      onRunHealth?: (suiteId?: string, force?: boolean) => void;
    } = {};
    const fakeView = {
      setCallbacks(next: typeof cbs) { cbs = next; },
      setState(p: Record<string, unknown>) { patches.push(p); },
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
    factory(
      { ownerDocument: fakeDoc, replaceChildren() {} },
      {
        params: { peek: () => ({}), subscribe: () => () => {} },
        state: { sync: reactiveMod.signal({ lastSeq: 1 }) },
        signal: ac.signal,
      },
    );
    await flush();
    assert.equal(calls.filter((c) => c.url === '/api/flywheel/health').length, 1);

    // Expanding requests ?detail=full without reusing the slim ETag.
    cbs.onLoadFullHealth?.();
    await flush();
    const firstFull = calls.find((c) => c.url === '/api/flywheel/health?detail=full');
    assert.ok(firstFull);
    assert.equal(firstFull.inm, null);
    const fullData = patches[patches.length - 1]!['healthData'] as { detail_full: boolean };
    assert.equal(fullData.detail_full, true);

    // Subsequent refresh stays on ?detail=full and sends the full ETag (304 keeps full reference).
    cbs.onRefresh?.();
    await flush();
    const fullCalls = calls.filter((c) => c.url === '/api/flywheel/health?detail=full');
    assert.equal(fullCalls.length, 2);
    assert.equal(fullCalls[1]!.inm, '"h-full"');
    assert.equal(calls.filter((c) => c.url === '/api/flywheel/health').length, 1);
    assert.equal(patches[patches.length - 1]!['healthData'], fullData);

    // Running a disabled suite sends force: true and clears the cached full ETag.
    cbs.onRunHealth?.('paused-suite', true);
    await flush();
    const runCall = calls.find((c) => c.url === '/api/flywheel/health/run');
    assert.deepEqual(JSON.parse(runCall!.body!), { suite_id: 'paused-suite', force: true });
    const afterRunFull = calls.filter((c) => c.url === '/api/flywheel/health?detail=full');
    assert.equal(afterRunFull.length, 3);
    assert.equal(afterRunFull[2]!.inm, null);
    assert.equal(
      calls.some((c) => c.url.startsWith('/api/flywheel/triage')),
      false,
      'health init, refresh, and run must not fetch /api/flywheel/triage',
    );
    ac.abort();
  });
});
