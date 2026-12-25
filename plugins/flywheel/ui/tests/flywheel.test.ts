import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import type { ScopedDeltaEvent, ScopedDeltaFilter } from '../../../../ui/core/widgets.ts';
import type { FlywheelOfflineCacheLike } from '../index.ts';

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

const [fwMod, fwRenderMod, iconMod, widgetsMod, mountMod, doorsMod, reactiveMod, stateMod, idbMod, wbMod] = await Promise.all([
  import('../index.ts'),
  import('../flywheel_render.ts'),
  import('@imp/components/icon'),
  import('@imp/core/widgets'),
  import('@imp/core/mount'),
  import('@imp/core/doors'),
  import('@imp/core/reactive'),
  import('@imp/core/state'),
  import('@imp/core/idb'),
  import('../../../workbench/ui/index.ts'),
]);

type Dash = import('../index.ts').FlywheelDashboardData;
type Callbacks = import('../index.ts').FlywheelViewCallbacks;
type Patch = import('../index.ts').FlywheelViewStatePatch;

function mkDash(overrides: Partial<Dash> = {}): Dash {
  const now = 1_700_000_000_000;
  return {
    window: '24h',
    window_ms: 86_400_000,
    now_ms: now,
    warming: false,
    filters: { executor: 'all', source: 'all' },
    summary: {
      active_wip: 5,
      queued: 6,
      ready: 2,
      dag_waiting: 3,
      attention_blocked: 1,
      stopped: 0,
      in_flight: 3,
      approved_waiting: 1,
      submitted_promoting: 1,
      blocked: 1,
      landed_in_window: 8,
      throughput_per_day: 8,
      pending_triage_count: 0,
      live_promoted_rev: 412,
      triage_counts: { pending: 0, fixing: 2, snoozed: 1, dismissed: 1 },
      median_cycle_ms: 900_000,
      p90_cycle_ms: 1_800_000,
      bottleneck_stage: 'in_review',
      bottleneck_label: 'In Review',
    },
    stages: [
      { id: 'queued', label: 'Queued', is_active: true, count: 6, blocked_count: 1, median_dwell_ms: 120_000, p90_dwell_ms: 300_000, oldest_dwell_ms: 400_000 },
      { id: 'working', label: 'Working', is_active: true, count: 2, blocked_count: 0, median_dwell_ms: 300_000, p90_dwell_ms: 600_000, oldest_dwell_ms: 700_000 },
      { id: 'in_review', label: 'In Review', is_active: true, count: 1, blocked_count: 0, median_dwell_ms: 180_000, p90_dwell_ms: 240_000, oldest_dwell_ms: 240_000 },
      { id: 'approved', label: 'Approved', is_active: true, count: 1, blocked_count: 0, median_dwell_ms: 60_000, p90_dwell_ms: 90_000, oldest_dwell_ms: 90_000 },
      { id: 'submitted', label: 'Promoting', is_active: true, count: 1, blocked_count: 0, median_dwell_ms: 90_000, p90_dwell_ms: 120_000, oldest_dwell_ms: 120_000 },
      { id: 'landed', label: 'Landed', is_active: false, count: 8, blocked_count: 0, median_dwell_ms: 900_000, p90_dwell_ms: 1_800_000, oldest_dwell_ms: 2_100_000 },
    ],
    pressure_series: {
      bucket_ms: 3_600_000,
      buckets: [{ ts_ms: now - 3_600_000, total: 5, by_stage: { queued: 2, working: 2, in_review: 1 } }],
    },
    throughput_series: {
      bucket_ms: 3_600_000,
      buckets: [{ ts_ms: now - 3_600_000, count: 3, rate_per_day: 8 }],
    },
    executors: [{ id: 'impromptu', label: 'Impromptu', active: 5, blocked: 1, landed_in_window: 8, median_cycle_ms: 900_000 }],
    sources: [{ id: 'store', label: 'Store', active: 5, blocked: 1, landed_in_window: 8 }],
    items: [],
    merge_train: {
      merges_in_window: 8,
      success_rate: 1,
      rollback_count: 0,
      conflict_count: 0,
      queue_depth: 1,
      pending_promotions: 1,
      promoted_rev: 412,
      submit_status: 'ok',
      promote_status: 'ok',
      canary_phase: 'soaking',
    },
    verdict: {
      state: 'running',
      severity: 'info',
      needs_you_count: 0,
      blocking_count: 0,
      auto_fixing_count: 2,
      headline: 'Running · 3 in flight · 2 auto-fixing',
    },
    attention_items: [],
    attention_items_total: 0,
    auto_fixing: [],
    auto_fixing_total: 2,
    triage_counts: { unhandled: 0, fixing: 2, snoozed: 1, dismissed: 1 },
    lane_health: {
      dispatch: { state: 'running', paused: false, active_count: 3, ready_count: 2, parked_count: 0 },
      circuit_breaker: { state: 'closed', consecutive_failures: 0, threshold: 3, parked_count: 0, parked_items: [] },
      submit: { state: 'ok', paused: false, pending: 1, last_error: null },
      promote: { state: 'ok', paused: false, pending: 1, promoted_rev: 412, canary_phase: 'soaking', consecutive_failures: 0, last_error: null },
    },
    ...overrides,
  };
}

function jsonResp(body: unknown, status = 200, etag?: string): Response {
  const headers = new Headers({ 'content-type': 'application/json' });
  if (etag) headers.set('etag', etag);
  return new Response(JSON.stringify(body), { status, headers });
}

type FakeSync = {
  storeId: string;
  phase: 'hydrating' | 'live' | 'reconnecting' | 'offline' | 'paused_auth';
  lastSeq?: number;
  storeEpoch?: number;
  lastSyncedAt?: number | null;
  pendingCount: number;
  conflictCount: number;
  unknownCount: number;
  uiUpdateAvailable: string | null;
  authRequired?: boolean;
};

function mountFakeController(
  fetchImpl: (url: string, init?: RequestInit) => Promise<Response>,
  initParams: Record<string, unknown> = { view: 'flywheel' },
  navigate?: (p: Record<string, string>) => void,
  extra: {
    client?: { fetch: (url: string, init?: RequestInit) => Promise<Response>; instanceId?: string };
    offlineCache?: import('../index.ts').FlywheelOfflineCacheLike | null;
    storeId?: string;
    phase?: FakeSync['phase'];
    lastSyncedAt?: number | null;
    authRequired?: boolean;
    loadingDelayMs?: number;
    hostSignal?: AbortSignal;
    getStoreId?: () => string;
    getViewerUserName?: () => string;
    subscribeScopedDelta?: (
      filter: ScopedDeltaFilter,
      listener: (ev: ScopedDeltaEvent) => void,
      signal?: AbortSignal,
    ) => () => void;
    chromeSummary?: { readonly value: unknown; peek(): unknown };
  } = {},
) {
  let cbs: Callbacks = {};
  const patches: Patch[] = [];
  const events: string[] = [];
  let closed = 0;
  let cleared = 0;
  let curParams: Record<string, unknown> = { ...initParams };
  let rafQ: Array<() => void> = [];
  const fakeWin = {
    requestAnimationFrame(fn: () => void) {
      rafQ.push(fn);
      return rafQ.length;
    },
    cancelAnimationFrame() {},
    location: { assign() {} },
  };
  const fakeView = {
    setCallbacks(next: Callbacks) { cbs = next; events.push('setCallbacks'); },
    setState(p: Patch) { patches.push(p); events.push('setState'); },
    closeFilters() { closed += 1; },
    clearSnapshot() { cleared += 1; events.push('clearSnapshot'); },
    resolveFocusElement() { return null; },
    remove() { events.push('remove'); },
  };
  const docListeners = new Map<string, Set<(ev: Event) => void>>();
  const fakeDoc = {
    defaultView: fakeWin,
    visibilityState: 'visible',
    createElement() { return fakeView; },
    addEventListener(type: string, fn: (ev: Event) => void) {
      let s = docListeners.get(type);
      if (!s) docListeners.set(type, (s = new Set()));
      s.add(fn);
    },
    removeEventListener(type: string, fn: (ev: Event) => void) { docListeners.get(type)?.delete(fn); },
    dispatchEvent(ev: Event) { for (const fn of [...(docListeners.get(ev.type) ?? [])]) fn(ev); return true; },
  };
  const client = extra.client ?? { fetch: fetchImpl };
  let factory!: (root: unknown, ctx: unknown) => void;
  fwMod.registerWidgets(
    { register: (_m: unknown, o: { factory: typeof factory }) => { factory = o.factory; } } as never,
    {
      client,
      ...(navigate ? { navigate } : {}),
      ...(extra.offlineCache !== undefined ? { offlineCache: extra.offlineCache } : {}),
      ...(extra.loadingDelayMs !== undefined ? { loadingDelayMs: extra.loadingDelayMs } : {}),
      ...(extra.hostSignal ? { signal: extra.hostSignal } : {}),
      ...(extra.getStoreId ? { getStoreId: extra.getStoreId } : {}),
      ...(extra.getViewerUserName ? { getViewerUserName: extra.getViewerUserName } : {}),
    },
  );
  const ac = new AbortController();
  let onParams: ((p: Record<string, unknown>) => void) | null = null;
  const sync = reactiveMod.signal<FakeSync>({
    storeId: extra.storeId ?? 's',
    phase: extra.phase ?? 'live',
    lastSeq: 1,
    pendingCount: 0,
    conflictCount: 0,
    unknownCount: 0,
    uiUpdateAvailable: null,
    ...(extra.lastSyncedAt !== undefined ? { lastSyncedAt: extra.lastSyncedAt } : {}),
    ...(extra.authRequired !== undefined ? { authRequired: extra.authRequired } : {}),
  });
  factory(
    { ownerDocument: fakeDoc, replaceChildren() { events.push('connect'); } },
    {
      params: {
        peek: () => curParams,
        subscribe: (fn: (p: Record<string, unknown>) => void) => {
          onParams = fn;
          return () => { onParams = null; };
        },
      },
      state: { sync },
      ...(extra.subscribeScopedDelta ? { subscribeScopedDelta: extra.subscribeScopedDelta } : {}),
      ...(extra.chromeSummary ? { chromeSummary: extra.chromeSummary } : {}),
      signal: ac.signal,
    },
  );
  const flush = async () => {
    for (let i = 0; i < 6; i += 1) {
      await new Promise((r) => setTimeout(r, 0));
      const batch = rafQ;
      rafQ = [];
      for (const fn of batch) fn();
    }
  };
  return {
    client,
    get cbs() { return cbs; },
    patches,
    events,
    get closed() { return closed; },
    get cleared() { return cleared; },
    sync,
    emitParams: (p: Record<string, unknown>) => { curParams = { ...p }; onParams?.(p); },
    setVisibility: (v: string) => { fakeDoc.visibilityState = v; },
    doc: fakeDoc,
    flush,
    abort: () => ac.abort(),
  };
}

describe('plugins/flywheel/ui — M2.2 4-band control plane, M2.1 inline actions & invariants', () => {
  it('validates manifest write capabilities, pinwheel icon, slot order 35, URLs & section normalization', () => {
    assert.ok(iconMod.hasIcon('pinwheel'));
    assert.equal(fwMod.FLYWHEEL_NAV_SLOT_ID, 'flywheel');
    assert.equal(fwMod.FLYWHEEL_NAV_ORDER, 35);
    assert.equal(fwMod.FLYWHEEL_DASHBOARD_WIDGET, 'flywheel.dashboard');
    assert.equal(fwMod.FLYWHEEL_CONTROL_PATH, '/api/flywheel/control');
    assert.equal(fwMod.FLYWHEEL_HEALTH_FINDINGS_PATH, '/api/flywheel/health/findings');
    assert.equal(fwMod.buildFlywheelTriageUrl('bind:a/b'), '/api/flywheel/triage/bind%3Aa%2Fb');
    assert.equal(
      widgetsMod.validateWidgetManifest(fwMod.FLYWHEEL_DASHBOARD_MANIFEST, 'first-party').ok,
      true,
    );
    assert.ok(fwMod.FLYWHEEL_DASHBOARD_MANIFEST.capabilities.capabilities.includes('plugin.action:flywheel'));
    assert.ok(fwMod.FLYWHEEL_DASHBOARD_MANIFEST.capabilities.writes?.includes('flywheel'));
    assert.equal(
      mountMod.checkCapabilities(fwMod.FLYWHEEL_DASHBOARD_MANIFEST.capabilities, ['state.read'], 'read'),
      null,
      'FLYWHEEL_DASHBOARD_MANIFEST must satisfy createWidgetRegistry subscribeScopedDelta state.read gate',
    );
    assert.equal(doorsMod.canRead('flywheel', fwMod.FLYWHEEL_DASHBOARD_MANIFEST.capabilities), true);
    assert.equal(doorsMod.canRead('tasks', fwMod.FLYWHEEL_DASHBOARD_MANIFEST.capabilities), true);
    assert.equal(doorsMod.canRead('secrets', fwMod.FLYWHEEL_DASHBOARD_MANIFEST.capabilities), false);

    assert.equal(fwMod.normalizeFlywheelWindow('7D'), '7d');
    assert.equal(fwMod.normalizeFlywheelWindow('bogus'), '24h');
    assert.equal(fwMod.normalizeFlywheelSection('trends'), 'trends');
    assert.equal(fwMod.normalizeFlywheelSection('', 'triage'), 'attention');
    assert.equal(fwMod.normalizeFlywheelSection('bogus'), '');
    for (const ok of [
      '/api/flywheel/control',
      '/api/flywheel/health/findings',
      '/api/flywheel/triage/flywheel_binding:abc-1',
      '/api/flywheel/triage/flywheel_binding%3Aabc-1',
    ]) {
      assert.equal(fwMod.isAllowedUndoEndpoint(ok), true, `must allow ${ok}`);
    }
    for (const bad of [
      '/api/flywheel/triage/',
      '/api/flywheel/triage/.',
      '/api/flywheel/triage/..',
      '/api/flywheel/triage/%2e%2e',
      '/api/flywheel/triage/a/b',
      '/api/flywheel/triage/a%2Fb',
      '/api/flywheel/triage/a?x=1',
      '/api/flywheel/triage/a#frag',
      'https://evil.example/api/flywheel/control',
    ]) {
      assert.equal(fwMod.isAllowedUndoEndpoint(bad), false, `must reject ${bad}`);
    }
    assert.equal(fwMod.toggleFlywheelFacet('impromptu', 'impromptu'), 'all');
    assert.equal(fwMod.toggleFlywheelFacet('all', 'Swarm'), 'swarm');
    assert.equal(
      fwMod.buildFlywheelDashboardUrl('4d', 'impromptu', 'store', 420),
      '/api/flywheel/dashboard?window=4d&executor=impromptu&source=store&tz_offset_min=420',
    );
    assert.notEqual(fwMod.createFlywheelClientOpId('ctrl'), fwMod.createFlywheelClientOpId('ctrl'));

    const unreg = fwMod.registerWorkbenchPlugin({
      registerPlugin(c) {
        assert.equal(c.plugin, 'flywheel');
        assert.equal(c.pageHooks[0].id, 'flywheel');
        assert.deepEqual(c.pageHooks[0].parseSlashArgs?.('4d'), { window: '4d' });
        assert.deepEqual(c.pageHooks[0].parseSlashArgs?.('ui'), { scope: 'ui' });
        assert.deepEqual(c.pageHooks[0].parseSlashArgs?.(''), {});
        return () => {};
      },
    });
    unreg();
  });

  it('enforces strict needs_you nav badge (null at 0 even with active WIP/auto-fixing, warn/danger at >0)', () => {
    // All clear or actively running with auto_fixing & WIP, zero needs_you -> strictly null (hidden).
    assert.equal(fwMod.computeFlywheelBadgeIndicator(mkDash()), null);
    assert.equal(
      fwMod.computeFlywheelBadgeIndicator(
        mkDash({
          verdict: {
            state: 'clear',
            severity: 'info',
            needs_you_count: 0,
            blocking_count: 0,
            auto_fixing_count: 0,
            headline: 'All clear · 8 landed (24h)',
          },
        }),
      ),
      null,
    );
    // Paused with zero unhandled needs_you still keeps numeric needs_you badge null.
    assert.equal(
      fwMod.computeFlywheelBadgeIndicator(
        mkDash({
          verdict: {
            state: 'paused',
            severity: 'info',
            needs_you_count: 0,
            blocking_count: 0,
            auto_fixing_count: 0,
            headline: 'Dispatch paused',
          },
        }),
      ),
      null,
    );

    // Non-blocking attention (parked task / triage / stale check) -> warn badge with exact needs_you count.
    const warn = fwMod.computeFlywheelBadgeIndicator(
      mkDash({
        verdict: {
          state: 'needs_you',
          severity: 'warning',
          needs_you_count: 3,
          blocking_count: 0,
          auto_fixing_count: 4,
          headline: 'Needs you · 3 items waiting',
        },
      }),
    );
    assert.ok(warn);
    assert.equal(warn.tone, 'warn');
    assert.equal(warn.count, 3);
    assert.equal(warn.cap, 99);

    // Blocking failure (broken train / open breaker / blocking health fail) -> danger badge.
    const danger = fwMod.computeFlywheelBadgeIndicator(
      mkDash({
        verdict: {
          state: 'broken',
          severity: 'blocking',
          needs_you_count: 2,
          blocking_count: 1,
          auto_fixing_count: 5,
          headline: 'Promote lane failed · 1 blocking',
        },
      }),
    );
    assert.ok(danger);
    assert.equal(danger.tone, 'danger');
    assert.equal(danger.count, 2);
  });

  it('reconciles queued partition algebraically and builds exact KPI explain content for every tile + @rev', () => {
    const dash = mkDash();
    const part = fwMod.reconcileQueuedPartition(dash.summary);
    assert.deepEqual(part, { ready: 2, dagWaiting: 3, attentionBlocked: 1, stopped: 0, total: 6 });
    assert.equal(part.ready + part.dagWaiting + part.attentionBlocked + part.stopped, part.total);

    const qInfo = fwMod.buildKpiExplainContent(dash, 'queued', null);
    assert.equal(qInfo.title, 'Queued');
    assert.ok(qInfo.rows.some((r) => /ready/i.test(r.label) && r.value.includes('2')));
    assert.ok(qInfo.rows.some((r) => /dep|dag/i.test(r.label) && r.value.includes('3')));
    assert.ok(qInfo.rows.some((r) => /attention|blocked/i.test(r.label) && r.value.includes('1')));
    assert.match(qInfo.scope, /24h/);

    for (const id of ['in_flight', 'approved', 'promoting', 'landed', 'cycle', 'revision'] as const) {
      const info = fwMod.buildKpiExplainContent(dash, id, null);
      assert.ok(info.title.length > 0);
      assert.ok(info.headline.length > 0);
      assert.ok(info.definition.length > 0);
      assert.ok(info.rows.length >= 2, `KPI ${id} must explain its components`);
    }
    const revInfo = fwMod.buildKpiExplainContent(dash, 'revision', null);
    assert.match(revInfo.headline, /412/);
  });

  it('describes every lane and cycle KPI with role, current-state meaning, and honest — when missing', () => {
    const describeLane = (fwMod as Record<string, unknown>)['describeFlywheelLane'] as
      | ((d: ReturnType<typeof mkDash>, id: 'breaker' | 'workers' | 'submit' | 'promote' | 'train') => {
          id: string;
          tone: string;
          shortVal: string;
          fullVal: string;
          statusLabel: string;
          description: string;
        })
      | undefined;
    assert.equal(typeof describeLane, 'function', 'describeFlywheelLane is exported');

    const now = 1_700_000_000_000;
    const active = mkDash({
      window: '6h',
      now_ms: now,
      summary: {
        ...mkDash().summary,
        workers_active: 3,
        workers_max: 6,
        reviewers_active: 1,
        approved: 1,
        submitted: 4,
        live_promoted_rev: 1000000412,
        promoting_target_tip: 1000000419,
        cycle_sample_count: 12,
        median_cycle_ms: 8_160_000,
        p90_cycle_ms: 25_440_000,
      },
      lane_health: {
        submit_lane: {
          state: 'running',
          paused: false,
          queued: 1,
          active_prep: { batch_id: '1647', phase: 'verifying' },
        },
        promote_lane: {
          state: 'promoting',
          paused: false,
          promoting: 4,
          live_promoted_rev: 1000000412,
          target_tip: 1000000419,
        },
        circuit_breaker: { state: 'closed', label: 'OK', parked_count: 0, circuit_open: false },
        merge_train: {
          window: '6h',
          batches_assembled: 14,
          batches_submitted: 6,
          batches_promoted: 11,
          pass_pct: 42.9,
        },
      },
    });

    const wrk = describeLane!(active, 'workers');
    assert.equal(wrk.tone, 'accent');
    assert.equal(wrk.shortVal, '3/6 · 1 rev');
    assert.equal(wrk.fullVal, '3/6 · 1 rev');
    assert.equal(wrk.statusLabel, '3/6 active');
    assert.match(wrk.description, /workers and reviewers.*3 of 6 workers active.*1 reviewer active/i);

    const sub = describeLane!(active, 'submit');
    assert.equal(sub.tone, 'warn', 'low folded merge-train pass rate (<70%) surfaces warn on Submit');
    assert.equal(sub.shortVal, '#1647 · 43%');
    assert.equal(sub.fullVal, '#1647 verifying · 43% clean');
    assert.equal(sub.statusLabel, 'running');
    assert.match(sub.description, /Batches, verifies, and lands approved changes\..*#1647.*verifying.*1 queued.*43% clean \(6\/14\)/);

    const subHealthy = describeLane!(
      mkDash({
        ...active,
        lane_health: {
          ...active.lane_health,
          merge_train: { window: '6h', batches_assembled: 10, batches_submitted: 9, batches_promoted: 9, pass_pct: 90 },
        },
      }),
      'submit',
    );
    assert.equal(subHealthy.tone, 'accent');
    assert.equal(subHealthy.fullVal, '#1647 verifying · 90% clean');

    const subNoTrain = describeLane!(
      mkDash({
        ...active,
        lane_health: { submit_lane: active.lane_health!.submit_lane },
      }),
      'submit',
    );
    assert.equal(subNoTrain.tone, 'accent');
    assert.equal(subNoTrain.shortVal, '#1647');
    assert.equal(subNoTrain.fullVal, '#1647 verifying · 1 queued');

    const prom = describeLane!(active, 'promote');
    assert.equal(prom.tone, 'accent');
    assert.equal(prom.shortVal, '4 active');
    assert.equal(prom.fullVal, 'live @1000000412 → @1000000419');
    assert.match(prom.description, /Canary-checks landed changes and rolls them out live\..*4 changes.*@1000000419/);

    const brk = describeLane!(active, 'breaker');
    assert.equal(brk.tone, 'ok');
    assert.equal(brk.shortVal, 'OK');
    assert.match(brk.description, /dispatch.*repeated failures\..*Closed \(OK\)/i);

    const trn = describeLane!(active, 'train');
    assert.equal(trn.tone, 'warn');
    assert.equal(trn.shortVal, '11 · 43%');
    assert.equal(trn.fullVal, '11 promoted · 43% clean');
    assert.match(trn.statusLabel, /43%.*Low/);
    assert.match(trn.description, /batch.*43%.*6\/14.*70%/i);

    // Fault, backoff, manual-pause (circuit_open + state='paused'), tripped, and null pass_pct states.
    const degraded = mkDash({
      window: '6h',
      now_ms: now,
      lane_health: {
        submit_lane: { state: 'baseline_red', queued: 2, baseline_red: { rev: 500 } },
        promote_lane: { state: 'blocked', promoting: 1, blocked_culprit_rev: 991 },
        circuit_breaker: { state: 'paused', label: 'Paused', parked_count: 0, circuit_open: true, external_pause_active: true },
        merge_train: { batches_assembled: 3, batches_submitted: 0, batches_promoted: 2, pass_pct: null },
      },
    });
    assert.equal(describeLane!(degraded, 'submit').tone, 'danger');
    assert.match(describeLane!(degraded, 'submit').description, /Baseline checks are failing/);
    assert.equal(describeLane!(degraded, 'promote').tone, 'danger');
    assert.equal(describeLane!(degraded, 'promote').shortVal, 'Blocked');
    assert.match(describeLane!(degraded, 'promote').description, /@991.*override/i);
    assert.equal(describeLane!(degraded, 'breaker').tone, 'warn', 'manual pause is warn, not tripped danger');
    assert.equal(describeLane!(degraded, 'breaker').shortVal, 'Paused');
    const nullPct = describeLane!(degraded, 'train');
    assert.equal(nullPct.fullVal, '2 promoted · — clean', 'null pass_pct never fabricates 0%');
    assert.match(nullPct.description, /pass rate —/);

    const tripped = mkDash({
      now_ms: now,
      lane_health: {
        submit_lane: { state: 'backoff', queued: 1, backoff_until_ms: now + 90_000 },
        circuit_breaker: { state: 'open', label: 'Open', parked_count: 2, circuit_open: true },
        merge_train: { batches_assembled: 0, batches_submitted: 0, batches_promoted: 0, pass_pct: null },
      },
    });
    assert.match(describeLane!(tripped, 'submit').description, /Backoff.*1m 30s/);
    assert.equal(describeLane!(tripped, 'breaker').tone, 'danger');
    assert.match(describeLane!(tripped, 'breaker').description, /P0.*2 parked/);
    const pausedOpen = mkDash({
      lane_health: {
        circuit_breaker: { state: 'paused_breaker_open', label: 'Paused (breaker open)', parked_count: 1, circuit_open: true, external_pause_active: true },
      },
    });
    assert.equal(describeLane!(pausedOpen, 'breaker').tone, 'danger');
    assert.match(describeLane!(pausedOpen, 'breaker').description, /Paused and open.*held until reset.*1 parked/);
    assert.equal(describeLane!(tripped, 'train').shortVal, '—');
    assert.match(describeLane!(tripped, 'train').description, /No batches assembled.*—/);

    // Missing lane_health & missing cycle samples report '—' honestly (never fake ok/0%).
    const missing = mkDash({
      window: '6h',
      summary: {
        ...mkDash().summary,
        submitted: 0,
        live_promoted_rev: null,
        promoting_target_tip: null,
        cycle_sample_count: 0,
        median_cycle_ms: null,
        p90_cycle_ms: null,
      },
      lane_health: undefined,
    });
    for (const id of ['breaker', 'workers', 'submit', 'promote', 'train'] as const) {
      const info = describeLane!(missing, id);
      assert.equal(info.tone, 'neutral', `${id} missing tone is neutral`);
      assert.equal(info.shortVal, '—', `${id} missing shortVal is —`);
      assert.equal(info.fullVal, '—', `${id} missing fullVal is —`);
      assert.equal(info.statusLabel, '—', `${id} missing statusLabel is —`);
      assert.match(info.description, /—/, `${id} missing description notes —`);
    }

    // Partial/unconfigured/NaN/full/idle/stale worker pool telemetry never fabricates 0.
    const wrkNoMax = describeLane!(
      mkDash({ summary: { ...mkDash().summary, workers_active: 2, workers_max: 0, reviewers_active: undefined } }),
      'workers',
    );
    assert.equal(wrkNoMax.tone, 'accent');
    assert.equal(wrkNoMax.fullVal, '2/— · — rev');
    assert.doesNotMatch(wrkNoMax.fullVal, /\/0|0 rev/);
    const wrkMaxOnly = describeLane!(
      mkDash({ summary: { ...mkDash().summary, workers_active: Number.NaN, workers_max: 4, reviewers_active: -1 } }),
      'workers',
    );
    assert.equal(wrkMaxOnly.tone, 'neutral');
    assert.equal(wrkMaxOnly.fullVal, '—/4 · — rev');
    const wrkIdle = describeLane!(
      mkDash({ summary: { ...mkDash().summary, workers_active: 0, workers_max: 4, reviewers_active: 0 } }),
      'workers',
    );
    assert.equal(wrkIdle.tone, 'ok');
    assert.equal(wrkIdle.fullVal, '0/4 · 0 rev');
    assert.equal(wrkIdle.statusLabel, 'Idle');
    const wrkFull = describeLane!(
      mkDash({ summary: { ...mkDash().summary, workers_active: 4, workers_max: 4, reviewers_active: 2 } }),
      'workers',
    );
    assert.equal(wrkFull.tone, 'warn');
    assert.equal(wrkFull.statusLabel, '4/4 full');
    const wrkStale = describeLane!(
      mkDash({
        summary: { ...mkDash().summary, workers_active: 1, workers_max: 4, reviewers_active: 0 },
        executors: [{ id: 'ext', label: 'Ext', available: true, stale: true, active_count: 1, landed_count: 0, changes_per_hr: 0 }],
      }),
      'workers',
    );
    assert.equal(wrkStale.tone, 'warn');
    assert.match(wrkStale.description, /stale/i);

    const cycActive = fwMod.buildKpiExplainContent(active, 'cycle', null);
    assert.match(cycActive.definition, /task creation to landed promotion.*12.*2h 16m.*7h 4m/);
    const cycMissing = fwMod.buildKpiExplainContent(missing, 'cycle', null);
    assert.match(cycMissing.headline, /—/);
    assert.match(cycMissing.definition, /—/);
    assert.equal(cycMissing.rows[0]?.value, '—');
    assert.equal(cycMissing.rows[1]?.value, '—');
    const cycNaN = fwMod.buildKpiExplainContent(
      mkDash({
        window: '6h',
        summary: { ...mkDash().summary, cycle_sample_count: 2, median_cycle_ms: Number.NaN, p90_cycle_ms: 1000 },
      }),
      'cycle',
      null,
    );
    assert.match(cycNaN.headline, /— · No completed cycles in window/);
    assert.match(cycNaN.definition, /No completed cycles recorded yet \(—\)/);
    assert.equal(cycNaN.rows[0]?.value, '—');
    assert.equal(cycNaN.rows[1]?.value, '—');

    // Lane bar CSS uses 5 exact columns on desktop/tablet and 1-col rows on mobile (no 2/3-col wrap,
    // no physical left/right, and zero hover/focus-within-only reveal on inline lane actions).
    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.doesNotMatch(css, /\.fw-lane-bar\s*\{[^}]*repeat\([23],/s);
    assert.doesNotMatch(css, /\.fw-cycle-pill\s*\{[^}]*grid-column:\s*(?:1|2)\s*\/\s*-1/s);
    assert.doesNotMatch(css, /\.fw-lane-[^{]*\{[^}]*\b(?:border|padding|margin|inset)-(?:left|right)\b/s);
    assert.doesNotMatch(css, /\.fw-lane-(?:actions|btn)\s*\{[^}]*(?:opacity:\s*0\b|visibility:\s*hidden|display:\s*none)/s);
    assert.doesNotMatch(css, /\.fw-lane-cell:(?:hover|focus-within)[^{]*\.fw-lane-(?:actions|btn)/s);
  });

  it('computes honest chart domains/ticks, coalesces SSE bursts, and exposes # search tags', () => {
    assert.deepEqual(fwMod.computeFlywheelYDomain(0, 'count'), [0, 4]);
    const [yLo, yHi] = fwMod.computeFlywheelYDomain(13, 'count');
    assert.equal(yLo, 0);
    assert.ok(yHi >= 13);
    const [x0, x1] = fwMod.computeFlywheelXDomain('24h', 1_700_000_000_000);
    assert.equal(x1 - x0, 86_400_000);
    assert.equal(fwMod.formatFlywheelCountTick(4), '4');
    assert.equal(fwMod.formatFlywheelCountTick(1_500), '1500');
    assert.match(fwMod.formatFlywheelRateTick(2.5), /2\.5/);
    assert.ok(fwMod.formatFlywheelTimeTick(1_700_000_000_000, '24h').length > 0);

    let now = 0;
    const timers: Array<{ at: number; fn: () => void }> = [];
    let runs = 0;
    const sched = fwMod.createCoalescedScheduler(() => { runs += 1; }, {
      debounceMs: 400,
      minIntervalMs: 1_500,
      now: () => now,
      setTimer: (fn, ms) => { const t = { at: now + ms, fn }; timers.push(t); return t; },
      clearTimer: (h) => { const i = timers.indexOf(h as typeof timers[0]); if (i >= 0) timers.splice(i, 1); },
    });
    sched.trigger();
    now = 100;
    sched.trigger();
    assert.equal(timers.length, 1);
    now = timers[0]!.at;
    timers.shift()!.fn();
    assert.equal(runs, 1);
    now += 200;
    sched.trigger();
    assert.ok(timers[0]!.at - now >= 1_200, 'minInterval throttles immediate second burst');
    sched.cancel();

    assert.deepEqual(
      fwMod.FLYWHEEL_SEARCH_TAGS.map((t) => t.tag),
      [
        'queued',
        'in_flight',
        'approved',
        'promoting',
        'landed',
        'blocked',
        'on_deps',
        'needs_you',
        'triage',
        'suite',
        'lane',
        'kpi',
        'command',
      ],
    );
    assert.deepEqual(
      fwMod.collectFlywheelItemSearchTags({
        id: 'task-9',
        title: 'DAG item',
        executor_id: 'Impromptu',
        executor_label: 'Impromptu',
        source_id: 'local',
        source_label: 'Local',
        stage: 'queued',
        stage_label: 'Queued',
        queued_bucket: 'dag_waiting',
        is_active: true,
        raw_status: 'todo',
        priority: 1,
        stage_age_ms: 100,
        total_age_ms: 200,
        batch_tier: 'ui',
        change_ref: null,
        url: null,
      }),
      ['queued', 'on_deps', 'executor:impromptu', 'source:local'],
    );
  });

  it('paints dashboard independently of health, skips eager /triage, reuses ETag/304, and drops stale window races', async () => {
    const calls: Array<{ url: string; inm: string | null }> = [];
    let hold = false;
    const held = new Map<string, (r: Response) => void>();
    const h = mountFakeController(async (url, init) => {
      const inm = new Headers(init?.headers).get('if-none-match');
      calls.push({ url, inm });
      if (url.startsWith('/api/flywheel/health')) {
        return jsonResp({ now_ms: 1_700_000_000_000, suites: [] }, 200, '"h1"');
      }
      const w = new URL(url, 'http://localhost').searchParams.get('window') ?? '24h';
      if (hold) {
        return await new Promise<Response>((res) => held.set(w, res));
      }
      if (inm === `"d-${w}"`) return new Response(null, { status: 304, headers: { etag: inm } });
      return jsonResp(mkDash({ window: w as '24h' }), 200, `"d-${w}"`);
    }, { view: 'flywheel', window: '7D' });

    await h.flush();
    assert.equal(
      calls[0]?.url,
      `/api/flywheel/dashboard?window=7d&tz_offset_min=${-new Date().getTimezoneOffset()}`,
    );
    assert.equal(calls.some((c) => c.url.includes('/api/flywheel/triage')), false, 'never fetches /triage eagerly on init');

    // Window change skips redundant /health fetch.
    const healthBefore = calls.filter((c) => c.url.includes('/health')).length;
    h.cbs.onSelectWindow?.('24h');
    await h.flush();
    assert.equal(calls.filter((c) => c.url.includes('/health')).length, healthBefore);

    // Same-rAF 24h -> cached 7d -> uncached 6h must drop cached 7d data and late 7d response.
    h.patches.length = 0;
    hold = true;
    h.cbs.onSelectWindow?.('7d');
    h.cbs.onSelectWindow?.('6h');
    await h.flush();
    assert.equal(h.patches.length, 1);
    assert.equal(h.patches[0]!.windowId, '6h');
    assert.equal('data' in h.patches[0]!, false);

    held.get('7d')?.(jsonResp(mkDash({ window: '7d' }), 200, '"d-7d"'));
    await h.flush();
    assert.equal(h.patches.length, 1, 'superseded 7d response ignored');

    held.get('6h')?.(jsonResp(mkDash({ window: '6h' }), 200, '"d-6h"'));
    await h.flush();
    assert.equal(h.patches.at(-1)?.data?.window, '6h');

    // Inactive view params close popovers without fetching.
    const nBefore = calls.length;
    h.emitParams({ view: 'tasks', window: '24h' });
    await h.flush();
    assert.equal(h.closed, 1);
    assert.equal(calls.length, nBefore);
    h.abort();
  });

  it('dispatches M2.1 control, triage (with 409 revision conflict), unbound findings, reopen & DAG preview with client_op_id', async () => {
    const posts: Array<{ url: string; body: Record<string, unknown> }> = [];
    const gets: string[] = [];
    let forceConflict = false;
    const h = mountFakeController(async (url, init) => {
      if (init?.method === 'POST') {
        const body = JSON.parse(String(init.body ?? '{}')) as Record<string, unknown>;
        posts.push({ url, body });
        if (url.startsWith('/api/flywheel/triage/')) {
          const rev = typeof body['expected_revision'] === 'string' ? body['expected_revision'].trim() : '';
          if (!rev) return jsonResp({ error: 'expected_revision is required' }, 400);
          if (forceConflict) return jsonResp({ error: 'revision conflict', current_revision: 'rev-2' }, 409);
        }
        if (body['action'] === 'sync_dag_edges' && body['dry_run'] === true) {
          return jsonResp({
            ok: true,
            detail: {
              cycle_ok: true,
              proposed_edges: [{ from: 'task-2', to: 'task-1' }],
              existing_edges: [],
              cycle_edges: [],
              unresolved_refs: [],
              auto_unblock_task_ids: ['task-2'],
            },
          });
        }
        return jsonResp({
          ok: true,
          receipt: {
            op_id: String(body['client_op_id'] ?? ''),
            store_seq: 99,
            door: 'reversible',
            actor: 'owner',
            undo: null,
          },
        });
      }
      gets.push(url);
      if (url.startsWith('/api/flywheel/triage?status=pending')) {
        return jsonResp({ items: [{ binding_id: 'bind-no-rev', title: 'External triage item', triage_status: 'pending', revision_fingerprint: 'rf-lazy-7' }] });
      }
      if (url.startsWith('/api/flywheel/triage?status=all')) {
        return jsonResp({ items: [{ binding_id: 'b-reopen-lazy', title: 'Snoozed item', triage_status: 'deferred', revision_fingerprint: 'rf-all-3' }] });
      }
      if (url.startsWith('/api/flywheel/triage?status=deferred')) {
        return jsonResp({ items: [{ binding_id: 'b-def', title: 'Deferred item', triage_status: 'deferred', revision_fingerprint: 'rf-9' }] });
      }
      if (url.startsWith('/api/flywheel/triage?status=rejected')) {
        return jsonResp({ items: [] });
      }
      if (url.startsWith('/api/flywheel/health')) {
        return jsonResp({ now_ms: 1_700_000_000_000, suites: [] });
      }
      return jsonResp(mkDash());
    });
    await h.flush();

    // 1. Control: unpark_task + pause_train + archive_retired_suite carry unique client_op_id.
    h.cbs.onControl?.({ action: 'unpark_task', task_id: 'task-7', expected_version: 4 });
    await h.flush();
    h.cbs.onControl?.({ action: 'pause_train', lane: 'promote' });
    await h.flush();
    h.cbs.onControl?.({ action: 'archive_retired_suite', suite_id: 'arch-static' });
    await h.flush();

    // 2. Triage accept + lazy expected_revision lookup (0 cold /triage fetch) + 409 conflict recovery.
    assert.equal(gets.some((u) => u.startsWith('/api/flywheel/triage')), false, 'zero cold /triage GET on mount');
    assert.equal(
      gets.some((u) => u.includes(`tz_offset_min=${-new Date().getTimezoneOffset()}`)),
      true,
      'dashboard GET passes viewer local tz_offset_min',
    );
    h.cbs.onTriage?.({ bindingId: 'bind-no-rev', action: 'accept', expectedRevision: null });
    await h.flush();
    assert.equal(gets.includes('/api/flywheel/triage?status=pending'), true);
    assert.equal(posts.at(-1)?.body['expected_revision'], 'rf-lazy-7');

    h.cbs.onTriage?.({ bindingId: 'b-reopen-lazy', action: 'reopen', expectedRevision: null });
    await h.flush();
    assert.equal(gets.includes('/api/flywheel/triage?status=all'), true);
    assert.equal(posts.at(-1)?.body['expected_revision'], 'rf-all-3');

    const postsBeforeGone = posts.length;
    h.cbs.onTriage?.({ bindingId: 'bind-already-gone', action: 'accept', expectedRevision: null });
    await h.flush();
    assert.equal(posts.length, postsBeforeGone, 'vanished binding refreshes cleanly without 400 POST');
    assert.match(String(h.patches.findLast((p) => typeof p.actionError === 'string')?.actionError ?? ''), /already resolved/i);

    h.cbs.onTriage?.({ bindingId: 'bind-1', action: 'accept', expectedRevision: 'rev-1' });
    await h.flush();
    forceConflict = true;
    h.cbs.onTriage?.({ bindingId: 'bind-1', action: 'defer', expectedRevision: 'rev-1', untilMs: 1_700_600_000_000 });
    await h.flush();
    const conflictPatch = h.patches.find((p) => p.triageConflict != null);
    assert.equal(conflictPatch?.triageConflict?.currentRevision, 'rev-2');
    forceConflict = false;

    // 3. Unbound finding routes to POST /api/flywheel/health/findings; bound finding routes to /triage/{id}.
    h.cbs.onTriageFinding?.({
      kind: 'unbound',
      suiteId: 'arch-oss',
      gateId: 'G10',
      fingerprints: ['fp-10'],
      expectedVersion: 12,
      action: 'defer',
      untilMs: 1_700_600_000_000,
    });
    await h.flush();
    h.cbs.onTriageFinding?.({
      kind: 'bound',
      suiteId: 'arch-oss',
      bindingId: 'bind-2',
      expectedRevision: 'rev-5',
      action: 'reopen',
    });
    await h.flush();

    // 4. Resolved triage loader + DAG dry_run preview -> dry_run:false commit.
    h.cbs.onOpenResolvedTriage?.();
    await h.flush();
    assert.equal(h.patches.find((p) => Array.isArray(p.resolvedTriage))?.resolvedTriage?.[0]?.binding_id, 'b-def');

    h.cbs.onPreviewDagSync?.(['task-2']);
    await h.flush();
    assert.equal(
      h.patches.find((p) => p.dagPreview && !p.dagPreview.loading)?.dagPreview?.proposedEdges.length,
      1,
    );
    // one-way sync_dag_edges (dry_run: false) fails closed without a trusted <imp-confirm-gate> host;
    // two-way archive_retired_suite executes immediately with client_op_id.
    h.cbs.onControl?.({ action: 'sync_dag_edges', task_ids: ['task-2'], dry_run: false });
    await h.flush();
    assert.equal(
      posts.some((p) => p.body['action'] === 'sync_dag_edges' && p.body['dry_run'] === false),
      false,
      'one-way sync_dag_edges apply must fail closed without trusted <imp-confirm-gate>',
    );
    h.cbs.onControl?.({ action: 'archive_retired_suite', suite_id: 'legacy-suite' });
    await h.flush();

    assert.equal(posts.length, 11);
    const opIds = new Set(posts.map((p) => String(p.body['client_op_id'] ?? '')));
    assert.equal(opIds.size, 11, 'every M2.1 mutation must send a distinct non-empty client_op_id');
    assert.equal(posts[0]!.url, '/api/flywheel/control');
    assert.equal(posts[0]!.body['action'], 'unpark_task');
    assert.equal(posts[0]!.body['expected_version'], 4);
    assert.equal(posts[1]!.body['lane'], 'promote');
    assert.equal(posts[2]!.body['suite_id'], 'arch-static');
    assert.equal(posts[3]!.url, '/api/flywheel/triage/bind-no-rev');
    assert.equal(posts[3]!.body['expected_revision'], 'rf-lazy-7');
    assert.equal(posts[4]!.url, '/api/flywheel/triage/b-reopen-lazy');
    assert.equal(posts[4]!.body['expected_revision'], 'rf-all-3');
    assert.equal(posts[5]!.url, '/api/flywheel/triage/bind-1');
    assert.equal(posts[5]!.body['expected_revision'], 'rev-1');
    assert.equal(posts[7]!.url, '/api/flywheel/health/findings');
    assert.deepEqual(posts[7]!.body['fingerprints'], ['fp-10']);
    assert.equal(posts[7]!.body['expected_version'], 12);
    assert.equal(posts[8]!.url, '/api/flywheel/triage/bind-2');
    assert.equal(posts[8]!.body['action'], 'reopen');
    assert.equal(posts[9]!.body['dry_run'], true);
    assert.equal(posts[10]!.body['action'], 'archive_retired_suite');
    assert.equal(posts[10]!.body['suite_id'], 'legacy-suite');
    h.abort();
  });

  it('optimistically removes Flywheel triage attention rows at 0ms, dedups concurrent siblings, fences stale GETs, rolls back on 500/409, and gates one-way external triage', async () => {
    const mkItem = (bindingId: string, title: string, rev: string) => ({
      subject: `binding:${bindingId}`,
      kind: 'triage' as const,
      severity: 'action_needed' as const,
      priority: 1,
      title,
      detail: `Detail ${bindingId}`,
      blocks_count: 0,
      age_ms: 60_000,
      primary_action: 'accept_triage',
      binding_id: bindingId,
      expected_revision: rev,
    });
    let serverItems = [
      mkItem('b-1', 'First finding', 'r1'),
      mkItem('b-2', 'Second finding', 'r2'),
      mkItem('b-ext', 'External finding', 'r3'),
    ];
    const buildDash = (items = serverItems) =>
      mkDash({
        attention_items: items,
        attention_items_total: items.length,
        triage_counts: { pending: items.length, fixing: 0, snoozed: 0, dismissed: 0 },
        summary: {
          ...mkDash().summary,
          needs_you_count: items.length,
          blocking_count: 0,
          action_needed_count: items.length,
          pending_triage_count: items.length,
          triage_counts: { pending: items.length, fixing: 0, snoozed: 0, dismissed: 0 },
        },
        verdict: {
          state: items.length > 0 ? 'needs_you' : 'swarm_working',
          severity: items.length > 0 ? 'action_needed' : 'none',
          needs_you_count: items.length,
          blocking_count: 0,
          action_needed_count: items.length,
          auto_fixing_count: 0,
          headline: items.length > 0 ? `${items.length} need you` : 'Swarm working',
        },
      });

    const heldPosts: Array<{ url: string; body: Record<string, unknown>; resolve: (r: Response) => void }> = [];
    const heldDashGets: Array<(r: Response) => void> = [];
    let holdDash = false;
    const h = mountFakeController(async (url, init) => {
      if (init?.method === 'POST' && url.startsWith('/api/flywheel/triage/')) {
        const body = JSON.parse(String(init.body ?? '{}')) as Record<string, unknown>;
        return await new Promise<Response>((resolve) => heldPosts.push({ url, body, resolve }));
      }
      if (url.startsWith('/api/flywheel/health')) return jsonResp({ enabled: true, now_ms: 1_700_000_000_000, suites: [] });
      if (holdDash) return await new Promise<Response>((resolve) => heldDashGets.push(resolve));
      return jsonResp(buildDash());
    }, { view: 'flywheel' });
    await h.flush();

    const latestData = () => h.patches.findLast((p) => p.data !== undefined)?.data ?? null;
    const latestIds = () => (latestData()?.attention_items ?? []).map((i) => i.binding_id);
    assert.deepEqual(latestIds(), ['b-1', 'b-2', 'b-ext']);

    // 1. One-way external triage awaits <imp-confirm-gate> (fails closed without doc.body) and never hides prematurely.
    h.cbs.onTriage?.({ bindingId: 'b-ext', action: 'accept', expectedRevision: 'r3', executor: 'github:bot' });
    assert.deepEqual(latestIds(), ['b-1', 'b-2', 'b-ext']);
    await h.flush();
    assert.equal(heldPosts.length, 0);

    // 2. Concurrent two-way triage accepts remove synchronously (before rAF/flush or POST response) and dedup per key.
    h.cbs.onTriage?.({ bindingId: 'b-1', action: 'accept', expectedRevision: 'r1' });
    assert.deepEqual(latestIds(), ['b-2', 'b-ext'], 'b-1 removed synchronously at 0ms');
    assert.equal(latestData()?.verdict?.needs_you_count, 2);
    assert.equal(latestData()?.attention_items_total, 2);
    assert.equal(latestData()?.triage_counts?.pending, 2);
    h.cbs.onTriage?.({ bindingId: 'b-2', action: 'defer', expectedRevision: 'r2', untilMs: 1_700_600_000_000 });
    assert.deepEqual(latestIds(), ['b-ext'], 'b-2 removed synchronously at 0ms');
    assert.equal(latestData()?.verdict?.needs_you_count, 1);
    assert.equal(latestData()?.triage_counts?.snoozed, 1);
    // Re-firing b-1 while b-2 is also in flight must still be deduplicated (Set, not single busy string).
    h.cbs.onTriage?.({ bindingId: 'b-1', action: 'accept', expectedRevision: 'r1' });
    await h.flush();
    assert.equal(heldPosts.filter((p) => p.url.endsWith('/b-1')).length, 1);
    assert.equal(heldPosts.filter((p) => p.url.endsWith('/b-2')).length, 1);

    // 3. Mid-flight dashboard refresh updates b-2 title without resurrecting b-1 or b-2.
    serverItems = serverItems.map((it) => (it.binding_id === 'b-2' ? { ...it, title: 'Second finding v2' } : it));
    h.cbs.onRefresh?.();
    await h.flush();
    assert.deepEqual(latestIds(), ['b-ext']);

    // 4. b-1 resolves 200: stays hidden while post-200 reload is pending, then reconciles; b-2 stays hidden.
    holdDash = true;
    serverItems = serverItems.filter((it) => it.binding_id !== 'b-1');
    heldPosts.find((p) => p.url.endsWith('/b-1'))!.resolve(jsonResp({ ok: true }));
    await h.flush();
    assert.deepEqual(latestIds(), ['b-ext']);
    heldDashGets.shift()!(jsonResp(buildDash()));
    await h.flush();
    assert.deepEqual(latestIds(), ['b-ext']);
    holdDash = false;

    // 5. b-2 fails with 500: rolls back to latest server base (preserving v2 title) and surfaces actionError.
    heldPosts.find((p) => p.url.endsWith('/b-2'))!.resolve(jsonResp({ ok: false, error: 'backend down' }, 500));
    await h.flush();
    assert.deepEqual(latestIds(), ['b-2', 'b-ext']);
    assert.equal(latestData()?.attention_items?.find((i) => i.binding_id === 'b-2')?.title, 'Second finding v2');
    assert.equal(latestData()?.verdict?.needs_you_count, 2);
    assert.equal(h.patches.findLast((p) => p.actionError !== undefined)?.actionError, 'backend down');

    // 6. b-2 fails with 409 conflict: restores row with triageConflict and refreshes.
    h.cbs.onTriage?.({ bindingId: 'b-2', action: 'accept', expectedRevision: 'r2' });
    assert.deepEqual(latestIds(), ['b-ext']);
    heldPosts.at(-1)!.resolve(jsonResp({ ok: false, current_revision: 'r2-new' }, 409));
    await h.flush();
    assert.deepEqual(latestIds(), ['b-2', 'b-ext']);
    assert.equal(h.patches.findLast((p) => p.triageConflict != null)?.triageConflict?.currentRevision, 'r2-new');

    // 7. Store switch clears optimistic overlay and ignores stale completion.
    h.cbs.onTriage?.({ bindingId: 'b-2', action: 'accept', expectedRevision: 'r2-new' });
    assert.deepEqual(latestIds(), ['b-ext']);
    const stalePost = heldPosts.at(-1)!;
    h.sync.value = { ...h.sync.peek(), storeId: 'store-b', lastSeq: 0 };
    await h.flush();
    assert.deepEqual(latestIds(), ['b-2', 'b-ext']);
    stalePost.resolve(jsonResp({ ok: true }));
    await h.flush();
    assert.deepEqual(latestIds(), ['b-2', 'b-ext']);

    h.abort();
  });

  it('round-trips all M2.3 drawer focus= targets, projects mini-DAG/prose deps, and enforces DoorClass & undo allowlist', () => {
    const cases: ReadonlyArray<readonly [string, string, string]> = [
      ['triage:flywheel_binding:abc123', 'triage', 'triage:flywheel_binding:abc123'],
      ['suite:coordination-axioms', 'suite', 'suite:coordination-axioms'],
      ['lane:breaker', 'lane', 'lane:breaker'],
      ['lane:workers', 'lane', 'lane:workers'],
      ['lane:submit', 'lane', 'lane:submit'],
      ['lane:promote', 'lane', 'lane:promote'],
      ['lane:train', 'lane', 'lane:train'],
      ['batch:1426', 'lane', 'batch:1426'],
      ['task:task-312', 'task', 'task:task-312'],
      ['kpi:queued', 'kpi', 'kpi:queued'],
      ['kpi:landed', 'kpi', 'kpi:landed'],
      ['kpi:cycle', 'kpi', 'kpi:cycle'],
      ['kpi:revision', 'kpi', 'kpi:revision'],
    ];
    for (const [raw, expectedKind, canonical] of cases) {
      const parsed = fwMod.parseFlywheelDrawerTarget(raw);
      assert.ok(parsed, `expected ${raw} to parse`);
      assert.equal(parsed.kind, expectedKind);
      assert.equal(fwMod.serializeFlywheelDrawerTarget(parsed), canonical);
      assert.equal(fwMod.sameFlywheelDrawerTarget(parsed, fwMod.parseFlywheelDrawerTarget(canonical)), true);
    }
    for (const bad of ['', 'unknown:1', 'lane:bogus', 'kpi:bogus', 'task:', 'suite:  ']) {
      assert.equal(fwMod.parseFlywheelDrawerTarget(bad), null, `expected ${JSON.stringify(bad)} -> null`);
    }

    // Mini-DAG + prose-only missing edge projection (strictly ignores already-typed & self refs).
    const detail = fwMod.projectFlywheelTaskDetail('task-42', {
      task: {
        id: 'task-42',
        title: 'Wire docked drawer',
        status: 'blocked',
        version: 9,
        parked_reason: 'blocked on task-10, task-11, and task-42 after task-12',
      },
      prerequisites: [{ id: 'task-10', title: 'Land M2.1', status: 'done' }],
      unblocks: [{ id: 'task-99', title: 'Land M3.1', status: 'todo' }],
    });
    assert.equal(detail.taskId, 'task-42');
    assert.equal(detail.status, 'blocked');
    assert.equal(detail.dependsOn.length, 1);
    assert.equal(detail.dependsOn[0]!.terminal, true);
    assert.equal(detail.unblocks.length, 1);
    assert.deepEqual(detail.proseMissingDeps, ['task-11', 'task-12']);

    // DoorClass confirm-gate matrix (specs/flywheel.md).
    assert.equal(
      fwMod.describeFlywheelControlConfirm({ action: 'unpark_all', task_ids: ['t1', 't2', 't3'] }),
      null,
      '2..=3 parked tasks use inline_double_tap, not modal confirm-gate',
    );
    const bulkGate = fwMod.describeFlywheelControlConfirm({
      action: 'unpark_all',
      task_ids: ['task-1', 'task-2', 'task-3', 'task-4'],
    });
    assert.ok(bulkGate);
    assert.equal(bulkGate.reversibility, 'one-way');
    assert.equal(bulkGate.requireTrusted, true);
    assert.ok((bulkGate.guardMs ?? 0) >= 350);
    assert.match(bulkGate.description ?? '', /task-1.*task-4/);

    const breakerGate = fwMod.describeFlywheelControlConfirm(
      { action: 'reset_breaker', unpark_canary_tasks: true },
      mkDash(),
    );
    assert.ok(breakerGate && breakerGate.reversibility === 'one-way' && breakerGate.requireTrusted);

    assert.equal(fwMod.describeFlywheelControlConfirm({ action: 'kick_train', lane: 'promote' }), null);
    const overrideGate = fwMod.describeFlywheelControlConfirm({
      action: 'kick_train',
      lane: 'promote',
      override_culprit_rev: 1043,
    });
    assert.ok(overrideGate && overrideGate.reversibility === 'one-way' && /1043/.test(overrideGate.title));

    assert.equal(
      fwMod.describeFlywheelControlConfirm({ action: 'sync_dag_edges', task_ids: ['task-42'], dry_run: true }),
      null,
    );
    const dagGate = fwMod.describeFlywheelControlConfirm({
      action: 'sync_dag_edges',
      task_ids: ['task-42'],
      dry_run: false,
    });
    assert.ok(dagGate && dagGate.reversibility === 'one-way' && dagGate.requireTrusted);

    // Local vs external triage accept/dismiss.
    assert.equal(
      fwMod.describeFlywheelTriageConfirm({ bindingId: 'b1', action: 'accept', expectedRevision: 'r1' }),
      null,
    );
    const extAccept = fwMod.describeFlywheelTriageConfirm({
      bindingId: 'b1',
      action: 'accept',
      expectedRevision: 'r1',
      executor: 'github:org/repo',
    });
    assert.ok(extAccept && extAccept.reversibility === 'one-way' && extAccept.requireTrusted);
    const extReject = fwMod.describeFlywheelTriageConfirm(
      { bindingId: 'b1', action: 'reject', expectedRevision: 'r1', reason: 'not_actionable' },
      { ...fwMod.projectFlywheelTriageDetail('b1', { binding_id: 'b1', title: 'PR #9' })!, externalExecutor: true, executorName: 'github:org/repo' },
    );
    assert.ok(extReject && extReject.reversibility === 'one-way' && extReject.requireTrusted);

    // Single-segment Undo endpoint allowlist (rejects traversal, encoded slashes, extra segments, cross-origin).
    assert.equal(fwMod.isAllowedUndoEndpoint('/api/flywheel/control'), true);
    assert.equal(fwMod.isAllowedUndoEndpoint('/api/flywheel/triage/flywheel_binding%3A1'), true);
    for (const bad of [
      '/api/flywheel/triage/a/b',
      '/api/flywheel/triage/a%2Fb',
      '/api/flywheel/triage/..',
      '/api/flywheel/control?x=1',
      '/api/tasks/task-1',
      'https://evil.example/api/flywheel/control',
    ]) {
      assert.equal(fwMod.isAllowedUndoEndpoint(bad), false, `must reject undo endpoint ${bad}`);
    }
  });

  it('lazily hydrates suite (?detail=full), task & triage drawers, cancels stale rapid switches, and syncs focus= URL', async () => {
    const urls: string[] = [];
    const navCalls: Array<Record<string, string>> = [];
    const pendingTasks = new Map<string, (r: Response) => void>();
    const h = mountFakeController(
      async (url, init) => {
        urls.push(url);
        if (url.startsWith('/api/flywheel/dashboard')) return jsonResp(mkDash());
        if (url === '/api/flywheel/health') return jsonResp({ suites: [], triage_counts: { pending: 0, deferred: 0, accepted: 0, rejected: 0 } });
        if (url === '/api/flywheel/health?detail=full') {
          return jsonResp({ suites: [], detail_level: 'full', triage_counts: { pending: 0, deferred: 0, accepted: 0, rejected: 0 } });
        }
        if (url.startsWith('/api/tasks/')) {
          return new Promise<Response>((resolveResp, rejectResp) => {
            init?.signal?.addEventListener('abort', () => rejectResp(new DOMException('aborted', 'AbortError')));
            pendingTasks.set(url, resolveResp);
          });
        }
        if (url.startsWith('/api/flywheel/triage')) {
          return jsonResp({
            items: [{ binding_id: 'bind-1', revision: 'rev-9', title: 'Triaged binding', status: 'pending' }],
          });
        }
        return jsonResp({}, 404);
      },
      {},
      (params) => navCalls.push(params),
    );
    try {
      await h.flush();
      assert.equal(urls.some((u) => u.includes('detail=full')), false, 'zero cold ?detail=full fetch');
      assert.equal(urls.some((u) => u.startsWith('/api/tasks/')), false, 'zero cold /api/tasks fetch');
      assert.equal(urls.some((u) => u.startsWith('/api/flywheel/triage')), false, 'zero cold /triage fetch');

      // Rapid j/k/Enter across two tasks aborts stale task-1 response and only commits task-2.
      h.cbs.onDrawerChange?.({ kind: 'task', id: 'task-1' });
      h.cbs.onDrawerChange?.({ kind: 'task', id: 'task-2' });
      assert.equal(navCalls.at(-1)?.['focus'], 'task:task-2');
      pendingTasks.get('/api/tasks/task-2')?.(
        jsonResp({ task: { id: 'task-2', title: 'Fresh task 2', status: 'blocked', parked_reason: 'needs task-7' } }),
      );
      await h.flush();
      const committedTasks = h.patches
        .map((p) => p.taskDetail)
        .filter((d): d is NonNullable<typeof d> => d != null);
      assert.deepEqual(committedTasks.map((d) => d.taskId), ['task-2']);
      assert.deepEqual(committedTasks[0]!.proseMissingDeps, ['task-7']);

      // Suite drawer lazily fetches ?detail=full once; triage drawer hydrates binding; close clears focus.
      h.cbs.onDrawerChange?.({ kind: 'suite', id: 'coordination-axioms' });
      await h.flush();
      assert.equal(urls.filter((u) => u === '/api/flywheel/health?detail=full').length, 1);
      assert.equal(navCalls.at(-1)?.['focus'], 'suite:coordination-axioms');

      h.cbs.onDrawerChange?.({ kind: 'triage', id: 'bind-1' });
      await h.flush();
      assert.equal(navCalls.at(-1)?.['focus'], 'triage:bind-1');

      h.cbs.onDrawerChange?.(null);
      assert.equal(navCalls.at(-1)?.['focus'] ?? '', '');
    } finally {
      h.abort();
    }
  });

  it('drives unmounted nav badge strictly from chrome_summary with 0 dashboard GETs and 0 Store scans (M0.2)', async () => {
    assert.equal(
      fwMod.isFlywheelRelevantNode({ id: 'agent:worker1', tags: ['agent', 'status:working'] }),
      false,
    );
    assert.equal(
      fwMod.isFlywheelRelevantNode({ id: 'post:123', tags: ['post', 'channel:main'] }),
      false,
    );
    assert.equal(fwMod.isFlywheelRelevantNode({ id: 'task-1', tags: ['task'] }), true);
    assert.equal(
      fwMod.isFlywheelRelevantNode({ id: 'flywheel_binding:1', tags: ['flywheel_binding'] }),
      true,
    );
    assert.equal(
      fwMod.isFlywheelRelevantNode({
        id: 'state:agent:lead:swarm.task_dispatch.pause',
        tags: ['state'],
      }),
      true,
    );

    const origDoc = (globalThis as Record<string, unknown>)['document'];
    const triageListeners = new Set<(ev: Event) => void>();
    const fakeDoc = {
      visibilityState: 'visible',
      addEventListener(type: string, fn: (ev: Event) => void) {
        if (type === fwMod.FLYWHEEL_TRIAGE_SYNC_EVENT) triageListeners.add(fn);
      },
      removeEventListener(type: string, fn: (ev: Event) => void) {
        if (type === fwMod.FLYWHEEL_TRIAGE_SYNC_EVENT) triageListeners.delete(fn);
      },
    };
    (globalThis as Record<string, unknown>)['document'] = fakeDoc;

    try {
      let badgeCalls = 0;
      let queryCalls = 0;
      const sync = reactiveMod.signal({ storeId: 's1', phase: 'live', lastSeq: 10 });
      const chromeSummary = reactiveMod.signal<{
        readonly seq: number;
        readonly extras?: Readonly<Record<string, number>>;
      } | null>({ seq: 10, extras: { flywheel_needs_you: 0 } });
      let indicator: { readonly value: unknown } | undefined;

      const dispose = fwMod.registerWorkbenchPlugin({
        client: {
          fetch: async (url) => {
            if (String(url).startsWith('/api/flywheel/dashboard')) badgeCalls += 1;
            return jsonResp(mkDash());
          },
        },
        chromeSummary: chromeSummary as never,
        state: {
          sync,
          query: () => {
            queryCalls += 1;
            return reactiveMod.signal({ items: [] });
          },
          node: () => reactiveMod.signal<unknown>(undefined),
        },
        getStoreId: () => 's1',
        registerPlugin: (c) => {
          indicator = c.pageHooks[0].indicator;
          return () => {};
        },
      });

      // 1. Calm boot (`flywheel_needs_you: 0`) + 25 heartbeat bumps -> 0 Store queries, 0 dashboard GETs, null badge.
      assert.equal(indicator?.value, null);
      for (let i = 1; i <= 25; i += 1) {
        sync.value = { storeId: 's1', phase: 'live', lastSeq: 10 + i };
      }
      await new Promise((r) => setTimeout(r, 30));
      assert.equal(queryCalls, 0, 'unmounted Flywheel plugin must attach 0 Store queries');
      assert.equal(badgeCalls, 0, 'unmounted Flywheel plugin must make 0 /api/flywheel/dashboard GETs');

      // 2. Authoritative SSE chrome_summary push updates strict `needs_you` badge with 0 dashboard GETs.
      chromeSummary.value = { seq: 40, extras: { flywheel_needs_you: 2 } };
      assert.deepEqual(indicator?.value, {
        tone: 'warn',
        count: 2,
        cap: 99,
        tooltip: 'Flywheel: 2 items need you',
        ariaLabel: 'Flywheel — 2 items need you',
      });

      // 3. Optimistic external triage decrement + authoritative chrome_summary settle without double-counting.
      const emitTriage = (detail: Record<string, unknown>) => {
        const ev = { detail } as unknown as Event;
        for (const fn of triageListeners) fn(ev);
      };
      emitTriage({ source: 'tasks', storeId: 's1', id: 'tr-1', kind: 'pending', action: 'accept' });
      assert.equal((indicator?.value as { count: number } | null)?.count, 1);
      emitTriage({ source: 'tasks', storeId: 's1', id: 'tr-1', kind: 'resolved', action: 'accept' });
      assert.equal((indicator?.value as { count: number } | null)?.count, 1);
      chromeSummary.value = { seq: 41, extras: { flywheel_needs_you: 1 } };
      assert.equal((indicator?.value as { count: number } | null)?.count, 1);

      // 4. Clearing to 0 removes the nav badge immediately, still at 0 dashboard GETs & 0 Store queries.
      chromeSummary.value = { seq: 42, extras: { flywheel_needs_you: 0 } };
      assert.equal(indicator?.value, null);
      assert.equal(queryCalls, 0);
      assert.equal(badgeCalls, 0);

      dispose();
      assert.equal(triageListeners.size, 0, 'dispose cleans up triage sync listener');
    } finally {
      if (origDoc === undefined) delete (globalThis as Record<string, unknown>)['document'];
      else (globalThis as Record<string, unknown>)['document'] = origDoc;
    }
  });

  it('enforces 100% defined --imp-* tokens, zero hex/rgb/100vw/innerHTML/JSON.stringify/cross-plugin imports & removed legacy wall', () => {
    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const indexTs = readFileSync(resolve(FW_UI, 'index.ts'), 'utf8');
    const offlineTs = readFileSync(resolve(FW_UI, 'flywheel_offline.ts'), 'utf8');
    const renderTs = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    const healthTs = readFileSync(resolve(FW_UI, 'flywheel_health_render.ts'), 'utf8');
    const glanceTs = readFileSync(resolve(FW_UI, 'flywheel_glance_render.ts'), 'utf8');
    const allRender = `${renderTs}\n${healthTs}\n${glanceTs}`;
    const allTs = `${indexTs}\n${offlineTs}\n${allRender}`;

    const themeDir = resolve(REPO_ROOT, 'ui/theme');
    const defined = new Set<string>();
    for (const dir of [themeDir, resolve(themeDir, 'themes')]) {
      for (const f of readdirSync(dir).filter((n) => n.endsWith('.css'))) {
        for (const m of readFileSync(resolve(dir, f), 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) {
          defined.add(m[1]!);
        }
      }
    }
    const undef = [...new Set(Array.from(css.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g), (m) => m[1]!))]
      .filter((tok) => !defined.has(tok));
    assert.deepEqual(undef, []);
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false);
    assert.equal(/\b(?:rgb|rgba|hsl|hsla)\s*\(/.test(css), false);
    assert.equal(/!important/.test(css), false);
    assert.equal(/\b100vw\b/.test(css), false);
    assert.equal(/innerHTML|outerHTML|eval\(|new Function/.test(allTs), false);
    assert.equal(/createElement\(\s*['"]select['"]\s*\)/.test(allTs), false);
    assert.equal(/JSON\.stringify/.test(allRender), false);
    assert.equal(/plugins\/(?!flywheel)/.test(allTs), false, 'zero cross-plugin imports');
    assert.equal(/imp-topbar/.test(allTs), false, 'zero duplicate page topbar');
    assert.equal(/\/\/[^\n]*§\d/.test(allTs), false, 'zero section refs in // line comments');
    assert.equal(/\/\/[^\n]*§§/.test(allTs), false, 'zero section refs in // line comments');
    assert.equal(new RegExp('@ts' + '-(?:ignore|expect-error|nocheck|check)\\b').test(allTs), false, 'zero TS suppression directives');
    assert.equal(/:\s*any\b|\bas\s+any\b/.test(allTs), false, 'zero any annotations');
    assert.equal(new RegExp('\\bImp' + 'Host\\b').test(allTs), false, 'zero legacy host references');
    assert.equal(
      /fw-health-legend|How to read|near_limit|warn_at_pct|warnTickPct/.test(allTs),
      false,
      'legacy card wall legend & 80% proximity warning removed',
    );
    assert.equal((wbMod as Record<string, unknown>)['WORKBENCH_VIEW_IDS'], undefined);
    const fwPage = wbMod.normalizeWorkbenchPageInput({
      id: 'flywheel',
      plugin: 'flywheel',
      title: 'Flywheel',
      icon: 'pinwheel',
      nav: 'primary',
      navOrder: 35,
      defaultPriority: 30,
      mode: 'module',
      layout: 'pane',
      widget: 'flywheel.dashboard',
      params: ['tab', 'window', 'scope', 'executor', 'source', 'section', 'focus'],
      filterParams: ['window', 'executor', 'source'],
      unwindParams: ['focus', 'section', 'scope', 'executor', 'source'],
      slash: 'flywheel',
      slashArgParam: 'scope',
    })!;
    assert.equal(wbMod.isWorkbenchViewId('flywheel', wbMod.buildWorkbenchPageRegistry([fwPage])), true);
  });

  it('M3.1: enforces mobile verdict/calm formatting, 24h swipe threshold, sheet detents & safe-area CSS', () => {
    assert.equal(fwMod.FLYWHEEL_MOBILE_BREAKPOINT_PX, 768);
    assert.equal(fwMod.FLYWHEEL_MOBILE_NEEDS_YOU_CAP, 3);
    assert.equal(fwMod.FLYWHEEL_MOBILE_SNOOZE_MS, 24 * 3_600_000);
    assert.equal(fwMod.FLYWHEEL_SWIPE_THRESHOLD_PX, 88);
    assert.deepEqual(fwMod.FLYWHEEL_MOBILE_SHEET_DETENTS, [0.55, 0.92]);

    // Swipe-right-to-snooze commits strictly at/past threshold; rejects left, sub-threshold & non-finite values.
    assert.equal(fwMod.computeFlywheelSwipeCommit(-140), false);
    assert.equal(fwMod.computeFlywheelSwipeCommit(0), false);
    assert.equal(fwMod.computeFlywheelSwipeCommit(87.99), false);
    assert.equal(fwMod.computeFlywheelSwipeCommit(88), true);
    assert.equal(fwMod.computeFlywheelSwipeCommit(156), true);
    assert.equal(fwMod.computeFlywheelSwipeCommit(Number.NaN), false);
    assert.equal(fwMod.computeFlywheelSwipeCommit(Number.POSITIVE_INFINITY), false);
    assert.equal(fwMod.computeFlywheelSwipeCommit(100, 0), false);

    // Compact 48 px mobile sticky-header verdict labels.
    assert.equal(
      fwMod.formatMobileVerdictLabel({
        state: 'needs_you',
        severity: 'blocking',
        headline: '1 blocking item needs you',
        needs_you_count: 2,
        blocking_count: 1,
        auto_fixing_count: 0,
      }),
      'Blocked',
    );
    assert.equal(
      fwMod.formatMobileVerdictLabel({
        state: 'needs_you',
        severity: 'blocking',
        headline: '2 blocking items need you',
        needs_you_count: 3,
        blocking_count: 2,
        auto_fixing_count: 0,
      }),
      '2 Blocked',
    );
    assert.equal(
      fwMod.formatMobileVerdictLabel({
        state: 'needs_you',
        severity: 'warning',
        headline: '3 items need you',
        needs_you_count: 3,
        blocking_count: 0,
        auto_fixing_count: 0,
      }),
      '3 Need You',
    );
    assert.equal(
      fwMod.formatMobileVerdictLabel({
        state: 'swarm_working',
        severity: 'info',
        headline: 'Swarm auto-fixing 2 items',
        needs_you_count: 0,
        blocking_count: 0,
        auto_fixing_count: 2,
      }),
      'Healthy',
    );
    assert.equal(
      fwMod.formatMobileVerdictLabel({
        state: 'all_clear',
        severity: 'ok',
        headline: 'Healthy · idle',
        needs_you_count: 0,
        blocking_count: 0,
        auto_fixing_count: 0,
      }),
      'Healthy',
    );

    // Calm mobile summary when needs_you == 0 (active, landed-only, and idle states).
    const calmActive = mkDash({
      summary: {
        ...mkDash().summary,
        working: 2,
        in_review: 1,
        in_flight: 3,
        approved: 1,
        submitted: 0,
        changes_per_hr: 2.5,
      },
      auto_fixing: [],
      attention_items: [],
    });
    assert.equal(
      fwMod.formatMobileCalmSummary(calmActive),
      'Nothing needs you · 2 working, 1 in review, 1 approved (2.5/hr)',
    );
    const calmLanded = mkDash({
      window: '24h',
      summary: {
        ...mkDash().summary,
        working: 0,
        in_review: 0,
        in_flight: 0,
        approved: 0,
        submitted: 0,
        landed_in_window: 5,
        changes_per_hr: 0,
      },
    });
    assert.equal(fwMod.formatMobileCalmSummary(calmLanded), 'Nothing needs you · 5 landed (24h)');
    const calmIdle = mkDash({
      summary: {
        ...mkDash().summary,
        working: 0,
        in_review: 0,
        in_flight: 0,
        approved: 0,
        submitted: 0,
        landed_in_window: 0,
        changes_per_hr: 0,
      },
    });
    assert.equal(fwMod.formatMobileCalmSummary(calmIdle), 'Nothing needs you · pipeline idle');

    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8');
    assert.match(css, /env\(safe-area-inset-bottom/);
    assert.match(css, /env\(safe-area-inset-top/);
    assert.match(css, /var\(--imp-touch-min\)/);
    assert.match(css, /@media \(max-width: 767\.98px\)/);
    assert.match(css, /@media \(prefers-reduced-motion: reduce\)[\s\S]*\.fw-attention-surface/);
  });
  it('M3.2: hydrates bounded snapshot cache offline (0 fetches), skips warming/mismatched facets & gates empty-offline', async () => {
    const pages = new Map<string, { payload: unknown; fetchedAt: number; kind: string; scopeKey: string }>();
    const cache: import('../index.ts').FlywheelOfflineCacheLike = {
      partition: {
        instanceId: 'inst-a',
        principalHash: 'ph-1',
        storeId: 'default',
        dbName: 'imp-ui-v2:inst-a:ph-1:default',
      },
      async getPage(key) {
        const hit = pages.get(key);
        return hit ? ({ payload: hit.payload, fetchedAt: hit.fetchedAt } as never) : null;
      },
      async putPage(input) {
        pages.set(input.key, {
          payload: input.payload,
          fetchedAt: Date.now(),
          kind: input.kind,
          scopeKey: input.scopeKey,
        });
        return true;
      },
      async deletePage(key) {
        pages.delete(key);
      },
    };

    const mountWithHost = (opts: {
      fetchImpl: (url: string, init?: RequestInit) => Promise<Response>;
      phase: 'live' | 'offline' | 'reconnecting';
      params?: Record<string, unknown>;
      offlineCache?: import('../index.ts').FlywheelOfflineCacheLike | null;
      state?: unknown;
      platform?: import('@imp/core/host/platform').PlatformAdapter;
      getViewerUserName?: () => string | null;
      navigate?: (p: Record<string, string>) => void;
    }) => {
      const patches: Patch[] = [];
      let cbs: Callbacks = {};
      let ctrl!: import('../index.ts').FlywheelActionController;
      let onParams: ((p: Record<string, unknown>) => void) | null = null;
      let curParams: Record<string, unknown> = opts.params ?? { view: 'flywheel' };
      const fakeView = {
        setCallbacks(next: Callbacks) { cbs = next; },
        setState(p: Patch) { patches.push(p); },
        closeFilters() {},
        resolveFocusElement() { return null; },
        remove() {},
      };
      const fakeDoc = {
        defaultView: null,
        visibilityState: 'visible',
        createElement() { return fakeView; },
        addEventListener() {},
        removeEventListener() {},
      };
      const sync = reactiveMod.signal<Record<string, unknown>>({
        storeId: 'default',
        phase: opts.phase,
        lastSeq: 5,
        pendingCount: 0,
        conflictCount: 0,
        unknownCount: 0,
        uiUpdateAvailable: null,
      });
      const hostState = opts.state ?? { sync };
      const ac = new AbortController();
      let factory!: (root: unknown, ctx: unknown) => void;
      fwMod.registerWidgets(
        { register: (_m: unknown, o: { factory: typeof factory }) => { factory = o.factory; } } as never,
        {
          client: { fetch: opts.fetchImpl },
          state: hostState,
          offlineCache: opts.offlineCache ?? null,
          ...(opts.platform ? { platform: opts.platform } : {}),
          ...(opts.getViewerUserName ? { getViewerUserName: opts.getViewerUserName } : {}),
          ...(opts.navigate ? { navigate: opts.navigate } : {}),
          onController: (c) => { ctrl = c; },
          signal: ac.signal,
        },
      );
      factory(
        { ownerDocument: fakeDoc, replaceChildren() {} },
        {
          params: {
            peek: () => curParams,
            subscribe: (fn: (p: Record<string, unknown>) => void) => {
              onParams = fn;
              return () => { onParams = null; };
            },
          },
          state: hostState,
          signal: ac.signal,
        },
      );
      const settle = async (ticks = 6) => {
        for (let i = 0; i < ticks; i += 1) await new Promise((r) => setTimeout(r, 0));
      };
      const merged = () => Object.assign({}, ...patches) as Patch;
      return {
        patches,
        merged,
        get cbs() { return cbs; },
        get ctrl() { return ctrl; },
        sync,
        emitParams(p: Record<string, unknown>) { curParams = p; onParams?.(p); },
        settle,
        abort: () => ac.abort(),
      };
    };

    // 1. Empty offline cold open (no cached snapshot): 0 fetches, loading=false, offline=true, no data.
    const emptyCalls: string[] = [];
    const emptyMount = mountWithHost({
      phase: 'offline',
      offlineCache: cache,
      fetchImpl: async (u) => { emptyCalls.push(u); throw new Error('unexpected fetch'); },
    });
    await emptyMount.settle();
    assert.deepEqual(emptyCalls, []);
    assert.equal(emptyMount.merged().offline, true);
    assert.equal(emptyMount.merged().connectionState, 'offline');
    assert.equal(emptyMount.merged().loading, false);
    assert.equal(emptyMount.merged().data, undefined);
    emptyMount.abort();

    // 2. Warming dashboard response is NOT persisted to IDB snapshot cache.
    const warmMount = mountWithHost({
      phase: 'live',
      offlineCache: cache,
      fetchImpl: async (u) => {
        if (u.includes('/dashboard')) return new Response(JSON.stringify(mkDash({ warming: true })), { status: 200 });
        return new Response(JSON.stringify({ now_ms: 1_700_000_000_000, suites: [] }), {
          status: 200,
          headers: { ETag: '"h-1"' },
        });
      },
    });
    await warmMount.settle();
    assert.equal(pages.has(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), false, 'warming snapshot must not be cached');
    assert.equal(pages.has(fwMod.FLYWHEEL_HEALTH_SNAP_KEY), true);
    warmMount.abort();

    // 3. Live mount caches dashboard + slim/full health + triage + resolved triage strictly under the 5 bounded snap keys.
    const dashPayload = mkDash({
      attention_items: [{
        subject: 'bind-1',
        kind: 'triage',
        severity: 'action_needed',
        priority: 2,
        title: 'Cached finding',
        detail: 'detail',
        blocks_count: 0,
        age_ms: 1_000,
        primary_action: 'accept_triage',
        binding_id: 'bind-1',
        expected_revision: 'rev-1',
      }],
    });
    const liveMount = mountWithHost({
      phase: 'live',
      offlineCache: cache,
      fetchImpl: async (u) => {
        if (u.includes('/dashboard')) {
          return new Response(JSON.stringify(dashPayload), { status: 200, headers: { ETag: '"d-1"' } });
        }
        if (u.includes('/health')) {
          return new Response(JSON.stringify({ now_ms: 1_700_000_000_000, suites: [{ id: 'arch', name: 'Arch' }] }), {
            status: 200,
            headers: { ETag: '"h-2"' },
          });
        }
        if (u.includes('/triage?status=deferred')) {
          return new Response(JSON.stringify({
            items: [{ binding_id: 'bind-def', title: 'Deferred item', triage_status: 'deferred', revision_fingerprint: 'rev-d1' }],
          }), { status: 200 });
        }
        if (u.includes('/triage?status=rejected')) {
          return new Response(JSON.stringify({ items: [] }), { status: 200 });
        }
        return new Response(JSON.stringify({
          items: [{ binding_id: 'bind-1', title: 'Cached finding', triage_status: 'pending', revision_fingerprint: 'rev-1' }],
        }), { status: 200 });
      },
    });
    await liveMount.settle();
    liveMount.cbs.onDrawerChange?.({ kind: 'triage', id: 'bind-1' });
    liveMount.cbs.onOpenResolvedTriage?.();
    liveMount.cbs.onLoadFullHealth?.();
    await liveMount.settle();
    assert.deepEqual([...pages.keys()].sort(), [...fwMod.FLYWHEEL_SNAP_KEYS].sort());
    for (const entry of pages.values()) {
      assert.equal(entry.kind, 'snap');
      assert.equal(entry.scopeKey, fwMod.FLYWHEEL_OFFLINE_SCOPE_KEY);
    }
    liveMount.abort();
    fwMod.clearFlywheelClientCache();

    // 4. Cold offline reload with a brand-new client hydrates dashboard, health, triage detail & resolved triage with 0 fetches.
    const coldCalls: string[] = [];
    const coldMount = mountWithHost({
      phase: 'offline',
      offlineCache: cache,
      params: { view: 'flywheel', focus: 'triage:bind-1' },
      fetchImpl: async (u) => { coldCalls.push(u); throw new Error(`unexpected offline fetch: ${u}`); },
    });
    await coldMount.settle();
    coldMount.cbs.onOpenResolvedTriage?.();
    await coldMount.settle();
    assert.deepEqual(coldCalls, []);
    const st = coldMount.merged();
    assert.equal(st.fromCache, true);
    assert.equal(st.offline, true);
    assert.equal(st.connectionState, 'offline');
    assert.equal(st.data?.summary.live_promoted_rev, 412);
    assert.equal(st.health?.suites?.length, 1);
    assert.equal(st.triageDetail?.bindingId, 'bind-1');
    assert.equal(st.triageDetail?.revisionFingerprint, 'rev-1');
    assert.equal(st.resolvedTriage?.[0]?.binding_id, 'bind-def');
    coldMount.abort();

    // 5. Mismatched window facet (7d vs cached 24h) does not serve stale 24h data as 7d.
    const mismatchMount = mountWithHost({
      phase: 'offline',
      offlineCache: cache,
      params: { view: 'flywheel', window: '7d' },
      fetchImpl: async () => { throw new Error('unexpected fetch'); },
    });
    await mismatchMount.settle();
    assert.equal(mismatchMount.merged().data, undefined);
    assert.equal(mismatchMount.merged().loading, false);
    mismatchMount.abort();
  });

  it('M3.2 (Edge Case #7): gates every one-way/online_only action with E_OFFLINE_ONE_WAY, queues two-way triage with Undo, replays idempotently, handles 409 & purges on sign-out', async () => {
    type Inbound = import('@imp/core/state').InboundSyncEvent;
    let emitSync!: (ev: Inbound) => void;
    const storage = idbMod.createIdbStorage({
      instanceId: 'inst-fw',
      principalHash: 'ph-owner',
      storeId: 'default',
      indexedDB: null,
    });
    const state = stateMod.createState({
      storeId: 'default',
      instanceId: 'inst-fw',
      principalHash: 'ph-owner',
      storage,
      locks: idbMod.createLeaderLock({ locks: null, storage: null }),
      channelFactory: () => null,
      url: null,
      reconnectMaskMs: 0,
      retryBaseMs: 20,
      transport: {
        connect(_cursor, onEvent) { emitSync = onEvent; },
        async read() { return { kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 1 }; },
        async commit() { throw new Error('unexpected store commit'); },
      },
    });
    await state.ready;
    emitSync({ kind: 'hello', storeId: 'default', headSeq: 1 });
    emitSync({ kind: 'status', state: 'live' });

    const pages = new Map<string, { payload: unknown; fetchedAt: number }>();
    const offlineCache: import('../index.ts').FlywheelOfflineCacheLike = {
      partition: fwMod.parseFlywheelIdbPartition(storage.dbName)!,
      async getPage(k) { return (pages.get(k) ?? null) as never; },
      async putPage(inp) { pages.set(inp.key, { payload: inp.payload, fetchedAt: Date.now() }); return true; },
      async deletePage(k) { pages.delete(k); },
    };

    const serverRevs = new Map<string, { rev: string; status: string }>([
      ['bind-defer', { rev: 'r1', status: 'pending' }],
      ['bind-reject', { rev: 'r1', status: 'pending' }],
      ['bind-reopen', { rev: 'r2', status: 'deferred' }],
      ['bind-undo', { rev: 'r1', status: 'pending' }],
      ['bind-conflict', { rev: 'r1', status: 'pending' }],
      ['bind-conflict-keep', { rev: 'r1', status: 'pending' }],
    ]);
    const appliedOps = new Map<string, Record<string, unknown>>();
    const posts: Array<{ url: string; body: Record<string, unknown> }> = [];
    const gets: Array<{ url: string; inm: string | null }> = [];
    let dropFirstDeferResponse = true;
    let viewer: string | null = 'alice';

    const fetchImpl = async (url: string, init?: RequestInit): Promise<Response> => {
      const method = (init?.method ?? 'GET').toUpperCase();
      if (method === 'GET') {
        const hdrs = new Headers(init?.headers);
        const inm = hdrs.get('If-None-Match');
        gets.push({ url, inm });
        if (url.includes('/dashboard')) {
          if (inm === '"d-etag"') return new Response(null, { status: 304 });
          return new Response(JSON.stringify(mkDash({
            attention_items: [{
              subject: 'bind-defer',
              kind: 'triage',
              severity: 'action_needed',
              priority: 2,
              title: 'Defer me',
              detail: 'd',
              blocks_count: 0,
              age_ms: 100,
              primary_action: 'accept_triage',
              binding_id: 'bind-defer',
              expected_revision: 'r1',
            }],
          })), { status: 200, headers: { ETag: '"d-etag"' } });
        }
        if (url.includes('/health')) {
          if (inm === '"h-etag"') return new Response(null, { status: 304 });
          return new Response(JSON.stringify({ now_ms: 1_700_000_000_000, suites: [] }), {
            status: 200,
            headers: { ETag: '"h-etag"' },
          });
        }
        return new Response(JSON.stringify({ items: [] }), { status: 200 });
      }
      const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
      posts.push({ url, body });
      const opId = String(body['client_op_id'] ?? '');
      if (appliedOps.has(opId)) {
        return new Response(JSON.stringify(appliedOps.get(opId)), { status: 200 });
      }
      const bId = decodeURIComponent(url.split('/api/flywheel/triage/')[1]!.split('?')[0]!);
      const rec = serverRevs.get(bId)!;
      if (body['expected_revision'] !== rec.rev) {
        return new Response(JSON.stringify({
          ok: false,
          code: 'revision_conflict',
          error: 'stale revision',
          current_revision: rec.rev,
        }), { status: 409 });
      }
      const act = String(body['action']);
      rec.status = act === 'defer' ? 'deferred' : act === 'reject' ? 'rejected' : 'pending';
      rec.rev = `${rec.rev}-next`;
      const respBody = { ok: true, receipt: { op_id: opId, store_seq: posts.length + 1 } };
      appliedOps.set(opId, respBody);
      if (bId === 'bind-defer' && dropFirstDeferResponse) {
        dropFirstDeferResponse = false;
        throw new TypeError('simulated connection drop after server commit');
      }
      return new Response(JSON.stringify(respBody), { status: 200 });
    };

    const patches: Patch[] = [];
    let cbs: Callbacks = {};
    let ctrl!: import('../index.ts').FlywheelActionController;
    const ac = new AbortController();
    const fakeView = {
      setCallbacks(next: Callbacks) { cbs = next; },
      setState(p: Patch) { patches.push(p); },
      closeFilters() {},
      resolveFocusElement() { return null; },
      remove() {},
    };
    const fakeDoc = {
      defaultView: null,
      visibilityState: 'visible',
      createElement() { return fakeView; },
      addEventListener() {},
      removeEventListener() {},
    };
    let factory!: (root: unknown, ctx: unknown) => void;
    fwMod.registerWidgets(
      { register: (_m: unknown, o: { factory: typeof factory }) => { factory = o.factory; } } as never,
      {
        client: { fetch: fetchImpl },
        state,
        offlineCache,
        getViewerUserName: () => viewer,
        onController: (c) => { ctrl = c; },
        signal: ac.signal,
      },
    );
    factory(
      { ownerDocument: fakeDoc, replaceChildren() {} },
      {
        params: { peek: () => ({ view: 'flywheel' }), subscribe: () => () => {} },
        state,
        signal: ac.signal,
      },
    );
    state.setActionsSettled(true);
    const waitUntil = async (pred: () => boolean, ms = 3_000) => {
      const start = Date.now();
      while (!pred()) {
        if (Date.now() - start > ms) throw new Error('timed out waiting for condition');
        await new Promise((r) => setTimeout(r, 10));
      }
    };
    const merged = () => Object.assign({}, ...patches) as Patch;

    await waitUntil(() => pages.has(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY) && pages.has(fwMod.FLYWHEEL_HEALTH_SNAP_KEY));
    assert.equal(fwMod.getFlywheelController(fakeView), ctrl);

    // Go offline via simulated SyncTransport.
    emitSync({ kind: 'status', state: 'offline' });
    await waitUntil(() => ctrl.getConnectionState() === 'offline');
    const getsBeforeOffline = gets.length;

    // Every single one-way / online_only action MUST reject with StateError('E_OFFLINE_ONE_WAY').
    const expectOffline = async (label: string, fn: () => Promise<unknown>) => {
      await assert.rejects(
        fn,
        (err: unknown) => fwMod.isFlywheelOfflineError(err) && (err as { code: string }).code === 'E_OFFLINE_ONE_WAY',
        `${label} must fail closed with E_OFFLINE_ONE_WAY`,
      );
      assert.equal(merged().actionErrorCode, 'E_OFFLINE_ONE_WAY', `${label} sets actionErrorCode`);
    };
    for (const action of fwMod.FLYWHEEL_ONLINE_ONLY_CONTROL_ACTIONS) {
      await expectOffline(`control:${action}`, () =>
        ctrl.control({
          action,
          task_id: 'task-1',
          task_ids: ['task-1'],
          lane: 'submit',
          suite_id: 'arch-old',
          dry_run: false,
          confirmed: true,
        }),
      );
    }
    await expectOffline('triage:accept', () =>
      ctrl.triage({ bindingId: 'bind-defer', action: 'accept', expectedRevision: 'r1' }),
    );
    await expectOffline('health/run', () => ctrl.runHealth({ suiteId: 'arch', force: true }));
    await expectOffline('sync_dag_edges preview', () => ctrl.previewDagSync(['task-1']));
    await expectOffline('unbound health finding', () =>
      ctrl.triageFinding({ kind: 'unbound', suiteId: 'arch', fingerprints: ['fp-1'], action: 'defer' }),
    );
    // UI callback path also fails closed without unhandled rejection.
    cbs.onControl?.({ action: 'unpark_task', task_id: 'task-1' });
    cbs.onRunHealth?.({ onlyDue: true });
    await new Promise((r) => setTimeout(r, 15));

    // Also verify `reconnecting` (sync.phase !== 'live') fails closed on one-way/online_only.
    emitSync({ kind: 'status', state: 'reconnecting' });
    await waitUntil(() => ctrl.getConnectionState() === 'reconnecting');
    await expectOffline('reconnecting:reset_breaker', () => ctrl.control({ action: 'reset_breaker', confirmed: true }));
    emitSync({ kind: 'status', state: 'offline' });
    await waitUntil(() => ctrl.getConnectionState() === 'offline');

    // Enqueue two-way triage actions offline (defer resolves cached revision with 0 GETs; duplicate tap dedupes).
    const d1 = await ctrl.triage({ bindingId: 'bind-defer', action: 'defer', untilMs: 1_700_086_400_000 });
    const d2 = await ctrl.triage({ bindingId: 'bind-defer', action: 'defer', untilMs: 1_700_086_400_000 });
    assert.equal(d1.queued, true);
    assert.equal(d1.clientOpId, d2.clientOpId, 'coalesceKey collapses repeat offline enqueue onto one client_op_id');
    assert.equal(
      state.outbox.peek().filter((e) => e.action?.payload['binding_id'] === 'bind-defer').length,
      1,
    );
    // Missing cached revision fails closed with E_INVALID_OP and 0 fetches.
    await assert.rejects(
      () => ctrl.triage({ bindingId: 'bind-unknown', action: 'defer' }),
      (err: unknown) => (err as { code?: string })?.code === 'E_INVALID_OP',
    );
    const rej = await ctrl.triage({ bindingId: 'bind-reject', action: 'reject', expectedRevision: 'r1', reason: 'wont_fix' });
    const reo = await ctrl.triage({ bindingId: 'bind-reopen', action: 'reopen', expectedRevision: 'r2' });
    const und = await ctrl.triage({ bindingId: 'bind-undo', action: 'defer', expectedRevision: 'r1' });
    const cfl = await ctrl.triage({ bindingId: 'bind-conflict', action: 'reject', expectedRevision: 'r1', reason: 'dup' });
    const cflKeep = await ctrl.triage({ bindingId: 'bind-conflict-keep', action: 'defer', expectedRevision: 'r1' });
    assert.ok(rej.queued && reo.queued && und.queued && cfl.queued && cflKeep.queued);
    assert.equal(await ctrl.undoQueuedTriage(und.clientOpId!), true);
    assert.equal(state.outbox.peek().some((e) => e.clientOpId === und.clientOpId), false);

    // Strictly ZERO live mutation POSTs and ZERO lookup GETs while offline!
    assert.equal(posts.length, 0, '0 live mutation requests while offline');
    assert.equal(gets.length, getsBeforeOffline, '0 live GET requests while offline');

    // Simulate concurrent server revision bumps on the two conflict bindings before reconnect.
    serverRevs.set('bind-conflict', { rev: 'r9-server', status: 'pending' });
    serverRevs.set('bind-conflict-keep', { rev: 'r8-server', status: 'accepted' });

    // Reconnect: outbox drains; bind-defer retries with identical client_op_id after dropped response.
    emitSync({ kind: 'status', state: 'live' });
    await waitUntil(() => {
      const ob = state.outbox.peek();
      const deferPosts = posts.filter((p) => p.url.endsWith('/bind-defer'));
      const conflicts = ob.filter((e) => e.status === 'conflict');
      return (
        deferPosts.length >= 2 &&
        serverRevs.get('bind-reject')!.status === 'rejected' &&
        serverRevs.get('bind-reopen')!.status === 'pending' &&
        conflicts.length === 2
      );
    });
    const deferPosts = posts.filter((p) => p.url.endsWith('/bind-defer'));
    assert.equal(deferPosts[0]!.body['client_op_id'], d1.clientOpId);
    assert.equal(deferPosts[1]!.body['client_op_id'], d1.clientOpId, 'retry reuses identical client_op_id');
    assert.equal(serverRevs.get('bind-defer')!.rev, 'r1-next', 'applied exactly once idempotently');
    assert.equal(posts.some((p) => p.url.endsWith('/bind-undo')), false, 'undone op never sent');
    // Server state was NOT silently overwritten on 409!
    assert.deepEqual(serverRevs.get('bind-conflict'), { rev: 'r9-server', status: 'pending' });
    assert.deepEqual(serverRevs.get('bind-conflict-keep'), { rev: 'r8-server', status: 'accepted' });

    const projected = fwMod.projectFlywheelQueuedTriage(state.outbox.peek());
    const keepEntry = projected.find((e) => e.bindingId === 'bind-conflict-keep')!;
    const applyEntry = projected.find((e) => e.bindingId === 'bind-conflict')!;
    assert.equal(keepEntry.currentRevision, 'r8-server');
    assert.equal(applyEntry.currentRevision, 'r9-server');
    assert.equal(merged().triageConflict ?? null, null, 'outbox 409 stays solely in queuedTriage (not mirrored into triageConflict)');

    await ctrl.resolveTriageConflict(keepEntry, 'take-server');
    assert.deepEqual(serverRevs.get('bind-conflict-keep'), { rev: 'r8-server', status: 'accepted' });
    await ctrl.resolveTriageConflict(applyEntry, 'apply-latest');
    await waitUntil(() => serverRevs.get('bind-conflict')!.status === 'rejected');
    assert.equal(serverRevs.get('bind-conflict')!.rev, 'r9-server-next');

    // Sign-out / auth-scope reset: queue one more op offline, flip viewer -> null, verify complete wipe.
    emitSync({ kind: 'status', state: 'offline' });
    await waitUntil(() => ctrl.getConnectionState() === 'offline');
    await ctrl.triage({ bindingId: 'bind-undo', action: 'reject', expectedRevision: 'r1' });
    assert.equal(state.outbox.peek().some((e) => e.action?.kind === fwMod.FLYWHEEL_TRIAGE_OUTBOX_KIND && e.status === 'queued'), true);
    assert.ok(pages.size > 0);
    viewer = null;
    emitSync({ kind: 'status', state: 'auth_required' });
    await waitUntil(() =>
      pages.size === 0 &&
      !state.outbox.peek().some((e) => e.action?.kind === fwMod.FLYWHEEL_TRIAGE_OUTBOX_KIND && e.status !== 'acked'),
    );
    assert.equal(merged().data, null);
    assert.equal(merged().health, null);
    assert.deepEqual(merged().queuedTriage, []);
    assert.equal(fwMod.purgeTargetMatchesFlywheel({ instanceId: 'other' }, offlineCache.partition), false);
    assert.equal(fwMod.purgeTargetMatchesFlywheel({ instanceId: 'inst-fw' }, offlineCache.partition), true);
    assert.equal(fwMod.purgeTargetMatchesFlywheel(null, offlineCache.partition), true);

    ac.abort();
    state.dispose();
    storage.close();
  });

  it('M3.2 regressions: external reject gate, UUIDv7 coalesce & remount idempotency, api_ops wire codes, recoverable 401/auth_required & IDB guards', async () => {
    type Inbound = import('@imp/core/state').InboundSyncEvent;
    const waitUntil = async (pred: () => boolean, ms = 3_000) => {
      const start = Date.now();
      while (!pred()) {
        if (Date.now() - start > ms) throw new Error('timed out waiting for condition');
        await new Promise((r) => setTimeout(r, 10));
      }
    };

    // 1. Pure gate semantics for external triage reject (one-way) vs local reject / defer / reopen.
    assert.equal(fwMod.isFlywheelOnlineOnlyAction({ kind: 'triage', action: 'reject', external: true }), true);
    assert.equal(fwMod.isFlywheelOnlineOnlyAction({ kind: 'triage', action: 'reject', external: false }), false);
    assert.equal(fwMod.isFlywheelOnlineOnlyAction({ kind: 'triage', action: 'defer', external: true }), false);
    assert.equal(fwMod.isFlywheelOnlineOnlyAction({ kind: 'triage', action: 'reopen', external: true }), false);
    assert.equal(fwMod.isFlywheelExternalExecutor('github:pr'), true);
    assert.equal(fwMod.isFlywheelExternalExecutor('swarm'), false);

    // 2. Direct outbox executor wire contract vs ui/src/api_ops.rs (202, E_IDEMPOTENCY_MISMATCH, E_OP_UNKNOWN, fetch throw).
    const sampleEntry = {
      clientOpId: '01900000-0000-7000-8000-000000000001',
      storeId: 'default',
      door: 'two-way' as const,
      dependsOn: [],
      preconditions: [],
      ops: [],
      baseSnapshot: {},
      status: 'inflight' as const,
      attempts: 1,
      createdAt: Date.now(),
      action: {
        kind: fwMod.FLYWHEEL_TRIAGE_OUTBOX_KIND,
        payload: { binding_id: 'b-wire', action: 'defer', expected_revision: 'r1' },
      },
    };
    const runExec = async (fetchFn: () => Promise<Response>) => {
      let captured!: import('@imp/core/state').OutboxActionExecutor;
      let committed = 0;
      let conflicted = 0;
      fwMod.registerFlywheelOutboxExecutor({
        client: { fetch: fetchFn },
        registerActionExecutor: (_k, fn) => { captured = fn; return () => {}; },
        onCommitted: () => { committed += 1; },
        onConflict: () => { conflicted += 1; },
      });
      const res = await captured(sampleEntry, {
        storeId: 'default',
        signal: new AbortController().signal,
        getBlob: async () => null,
        resolveId: (id) => id,
      });
      return { res, committed, conflicted };
    };
    const thrown = await runExec(async () => { throw new TypeError('socket reset'); });
    assert.equal(thrown.res.ok, false);
    assert.equal(!thrown.res.ok && thrown.res.kind, 'network');
    assert.equal(!thrown.res.ok && thrown.res.sent, true, 'fetch throw marks sent: true for needsProbe');

    const pending202 = await runExec(async () => new Response(JSON.stringify({
      ok: true,
      status: 'pending',
      client_op_id: sampleEntry.clientOpId,
      deduped: true,
    }), { status: 202 }));
    assert.equal(pending202.res.ok, false, '202 Accepted must not prematurely ack');
    assert.equal(!pending202.res.ok && pending202.res.kind, 'network');
    assert.equal(!pending202.res.ok && pending202.res.sent, true);
    assert.equal(pending202.committed, 0);

    const idemMismatch = await runExec(async () => new Response(JSON.stringify({
      ok: false,
      code: 'E_IDEMPOTENCY_MISMATCH',
      error: 'payload differs',
    }), { status: 409 }));
    assert.equal(!idemMismatch.res.ok && idemMismatch.res.kind, 'idempotency');
    assert.equal(!idemMismatch.res.ok && idemMismatch.res.code, 'E_IDEMPOTENCY_MISMATCH');
    assert.equal(!idemMismatch.res.ok && idemMismatch.res.sent, true);
    assert.equal(idemMismatch.conflicted, 0);

    const opUnknown = await runExec(async () => new Response(JSON.stringify({
      ok: false,
      code: 'E_OP_UNKNOWN',
      status: 'unknown',
      error: 'operation outcome is unknown',
    }), { status: 409 }));
    assert.equal(!opUnknown.res.ok && opUnknown.res.kind, 'unknown');
    assert.equal(!opUnknown.res.ok && opUnknown.res.code, 'E_OP_UNKNOWN');
    assert.equal(!opUnknown.res.ok && opUnknown.res.sent, true);
    assert.equal(opUnknown.conflicted, 0);

    const cas409 = await runExec(async () => new Response(JSON.stringify({
      ok: false,
      code: 'revision_conflict',
      error: 'stale',
      current_revision: 'r5',
    }), { status: 409 }));
    assert.equal(!cas409.res.ok && cas409.res.kind, 'precondition');
    assert.equal(!cas409.res.ok && cas409.res.code, 'E_CAS_CONFLICT');
    assert.equal(cas409.conflicted, 1);

    // 3. Shared simulated server where triage does NOT change revision_fingerprint (matches triage.rs).
    const serverStatus = new Map<string, string>([
      ['bind-local', 'pending'],
      ['bind-flip', 'pending'],
      ['bind-cycle', 'pending'],
      ['bind-auth', 'pending'],
      ['bind-auth-401', 'pending'],
      ['bind-unknown-op', 'pending'],
      ['bind-drop', 'pending'],
      ['bind-ext-att', 'pending'],
      ['bind-ext-cached', 'pending'],
    ]);
    const reservedOps = new Map<string, { payload: string; body: Record<string, unknown> }>();
    const posts: Array<{ url: string; body: Record<string, unknown> }> = [];
    let failGet401 = false;
    let failPost401 = false;
    let dropBindDrop = true;
    const fetchImpl = async (url: string, init?: RequestInit): Promise<Response> => {
      const method = (init?.method ?? 'GET').toUpperCase();
      if (method === 'GET') {
        if (failGet401) {
          return new Response(JSON.stringify({ error: 'Session expired' }), { status: 401 });
        }
        if (url.includes('/dashboard')) {
          return new Response(JSON.stringify(mkDash({
            attention_items: [
              {
                subject: 'bind-ext-att',
                kind: 'triage',
                severity: 'action_needed',
                priority: 2,
                title: 'External PR finding',
                detail: 'd',
                blocks_count: 0,
                age_ms: 100,
                primary_action: 'accept_triage',
                binding_id: 'bind-ext-att',
                executor_id: 'github:pr',
                expected_revision: 'r1',
              },
            ],
          })), { status: 200 });
        }
        if (url.includes('/health')) {
          return new Response(JSON.stringify({ now_ms: 1_700_000_000_000, suites: [] }), { status: 200 });
        }
        if (url.includes('/triage')) {
          return new Response(JSON.stringify({
            items: [
              {
                binding_id: 'bind-ext-cached',
                title: 'Cached external PR',
                status: 'pending',
                revision_fingerprint: 'r1',
                executor_name: 'github:org/repo',
                external_executor: true,
              },
            ],
          }), { status: 200 });
        }
        return new Response(JSON.stringify({ items: [] }), { status: 200 });
      }
      if (failPost401) {
        return new Response(JSON.stringify({ error: 'Session expired' }), { status: 401 });
      }
      const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
      posts.push({ url, body });
      const bId = decodeURIComponent(url.split('/api/flywheel/triage/')[1]!.split('?')[0]!);
      if (bId === 'bind-unknown-op') {
        return new Response(JSON.stringify({
          ok: false,
          code: 'E_OP_UNKNOWN',
          status: 'unknown',
          error: 'unknown outcome',
        }), { status: 409 });
      }
      if (bId === 'bind-drop' && dropBindDrop) {
        dropBindDrop = false;
        throw new TypeError('dropped after send');
      }
      const opId = String(body['client_op_id'] ?? '');
      const keyPayload = JSON.stringify([bId, body['action'], body['expected_revision'], body['reason'] ?? '']);
      const existing = reservedOps.get(opId);
      if (existing) {
        if (existing.payload !== keyPayload) {
          return new Response(JSON.stringify({ ok: false, code: 'E_IDEMPOTENCY_MISMATCH', error: 'mismatch' }), { status: 409 });
        }
        return new Response(JSON.stringify({ ...existing.body, deduped: true }), { status: 200 });
      }
      const act = String(body['action']);
      serverStatus.set(bId, act === 'defer' ? 'deferred' : act === 'reject' ? 'rejected' : 'pending');
      const respBody = { ok: true, client_op_id: opId, receipt: { op_id: opId, store_seq: posts.length + 1 } };
      reservedOps.set(opId, { payload: keyPayload, body: respBody });
      return new Response(JSON.stringify(respBody), { status: 200 });
    };

    const mountSession = async (opts: {
      inst: string;
      getViewer: () => string | null;
      withPartition?: boolean;
      retryBaseMs?: number;
      initParams?: Record<string, string>;
    }) => {
      let emitSync!: (ev: Inbound) => void;
      const storage = idbMod.createIdbStorage({
        instanceId: opts.inst,
        principalHash: 'ph-owner',
        storeId: 'default',
        indexedDB: null,
      });
      const state = stateMod.createState({
        storeId: 'default',
        instanceId: opts.inst,
        principalHash: 'ph-owner',
        storage,
        locks: idbMod.createLeaderLock({ locks: null, storage: null }),
        channelFactory: () => null,
        url: null,
        reconnectMaskMs: 0,
        retryBaseMs: opts.retryBaseMs ?? 20,
        transport: {
          connect(_cursor, onEvent) { emitSync = onEvent; },
          async read() { return { kind: 'nodes', items: [], totalExact: 0, hasMore: false, nextCursor: null, asOfSeq: 1 }; },
          async commit() { throw new Error('unexpected store commit'); },
        },
      });
      await state.ready;
      emitSync({ kind: 'hello', storeId: 'default', headSeq: 1 });
      emitSync({ kind: 'status', state: 'live' });
      const pages = new Map<string, { payload: unknown; fetchedAt: number }>();
      const offlineCache: import('../index.ts').FlywheelOfflineCacheLike = {
        ...(opts.withPartition !== false ? { partition: fwMod.parseFlywheelIdbPartition(storage.dbName)! } : {}),
        async getPage(k) { return (pages.get(k) ?? null) as never; },
        async putPage(inp) { pages.set(inp.key, { payload: inp.payload, fetchedAt: Date.now() }); return true; },
        async deletePage(k) { pages.delete(k); },
      };
      const patches: Patch[] = [];
      let cbs: Callbacks = {};
      let ctrl!: import('../index.ts').FlywheelActionController;
      const ac = new AbortController();
      const fakeView = {
        setCallbacks(next: Callbacks) { cbs = next; },
        setState(p: Patch) { patches.push(p); },
        closeFilters() {},
        resolveFocusElement() { return null; },
        remove() {},
      };
      const fakeDoc = {
        defaultView: null,
        visibilityState: 'visible',
        createElement() { return fakeView; },
        addEventListener() {},
        removeEventListener() {},
      };
      let factory!: (root: unknown, ctx: unknown) => void;
      fwMod.registerWidgets(
        { register: (_m: unknown, o: { factory: typeof factory }) => { factory = o.factory; } } as never,
        {
          client: { fetch: fetchImpl },
          state,
          offlineCache,
          getViewerUserName: opts.getViewer,
          onController: (c) => { ctrl = c; },
          signal: ac.signal,
        },
      );
      factory(
        { ownerDocument: fakeDoc, replaceChildren() {} },
        {
          params: { peek: () => opts.initParams ?? { view: 'flywheel' }, subscribe: () => () => {} },
          state,
          signal: ac.signal,
        },
      );
      state.setActionsSettled(true);
      return {
        emitSync: (ev: Inbound) => emitSync(ev),
        state,
        storage,
        pages,
        ctrl,
        get cbs() { return cbs; },
        merged: () => Object.assign({}, ...patches) as Patch,
        dispose() { ac.abort(); state.dispose(); storage.close(); },
      };
    };

    let viewer: string | null = 'alice';
    const s1 = await mountSession({
      inst: 'inst-r2-a',
      getViewer: () => viewer,
      retryBaseMs: 2_000,
      initParams: { view: 'flywheel', focus: 'triage:bind-ext-cached' },
    });
    await waitUntil(() => s1.pages.has(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY) && s1.pages.has(fwMod.FLYWHEEL_TRIAGE_SNAP_KEY));

    // P1-1: external reject fails closed offline across req.executor, attention_items, and cached triage/drawer.
    s1.emitSync({ kind: 'status', state: 'offline' });
    await waitUntil(() => s1.ctrl.getConnectionState() === 'offline');
    await assert.rejects(
      () => fwMod.enqueueFlywheelTriage({
        state: s1.state,
        req: { bindingId: 'bind-local', action: 'reject', expectedRevision: 'r1' },
        external: true,
      }),
      (err: unknown) => fwMod.isFlywheelOfflineError(err),
    );
    await assert.rejects(
      () => s1.ctrl.triage({ bindingId: 'bind-local', action: 'reject', expectedRevision: 'r1', executor: 'github:pr' }),
      (err: unknown) => fwMod.isFlywheelOfflineError(err),
    );
    await assert.rejects(
      () => s1.ctrl.triage({ bindingId: 'bind-ext-att', action: 'reject', expectedRevision: 'r1' }),
      (err: unknown) => fwMod.isFlywheelOfflineError(err),
    );
    await assert.rejects(
      () => s1.ctrl.triage({ bindingId: 'bind-ext-cached', action: 'reject', expectedRevision: 'r1' }),
      (err: unknown) => fwMod.isFlywheelOfflineError(err),
    );
    assert.equal(s1.state.outbox.peek().length, 0, 'no external reject queued offline');
    // Unrelated local binding still queues even while external drawer binding is open.
    const localRej = await s1.ctrl.triage({ bindingId: 'bind-local', action: 'reject', expectedRevision: 'r1', reason: 'wont_fix' });
    assert.equal(localRej.queued, true);
    assert.equal(await s1.ctrl.undoQueuedTriage(localRej.clientOpId!), true);

    // P1-2a: same-session defer -> reject -> defer keeps latest payload (defer) in one coalesced slot.
    const f1 = await s1.ctrl.triage({ bindingId: 'bind-flip', action: 'defer', expectedRevision: 'r1', untilMs: 1_700_086_400_000 });
    const f2 = await s1.ctrl.triage({ bindingId: 'bind-flip', action: 'reject', expectedRevision: 'r1', reason: 'wont_fix' });
    const f3 = await s1.ctrl.triage({ bindingId: 'bind-flip', action: 'defer', expectedRevision: 'r1', untilMs: 1_700_086_400_000 });
    assert.equal(f1.clientOpId, f2.clientOpId);
    assert.equal(f1.clientOpId, f3.clientOpId);
    const flipEntries = s1.state.outbox.peek().filter((e) => e.action?.payload['binding_id'] === 'bind-flip');
    assert.equal(flipEntries.length, 1);
    assert.equal(flipEntries[0]!.action?.payload['action'], 'defer', 'defer->reject->defer must revert payload to defer');

    // P1-2b + P1-3: queue reject(bind-cycle), unknown-op, and drop-after-send op; reconnect.
    const cyc1 = await s1.ctrl.triage({ bindingId: 'bind-cycle', action: 'reject', expectedRevision: 'r1', reason: 'wont_fix' });
    const unk = await s1.ctrl.triage({ bindingId: 'bind-unknown-op', action: 'defer', expectedRevision: 'r1' });
    const drp = await s1.ctrl.triage({ bindingId: 'bind-drop', action: 'defer', expectedRevision: 'r1' });
    s1.emitSync({ kind: 'status', state: 'live' });
    await waitUntil(() => {
      const ob = s1.state.outbox.peek();
      const unkE = ob.find((e) => e.clientOpId === unk.clientOpId);
      const drpE = ob.find((e) => e.clientOpId === drp.clientOpId);
      return (
        serverStatus.get('bind-flip') === 'deferred' &&
        serverStatus.get('bind-cycle') === 'rejected' &&
        unkE?.status === 'unknown' &&
        drpE?.status === 'queued' &&
        drpE?.needsProbe === true
      );
    });
    assert.equal(await s1.ctrl.undoQueuedTriage(drp.clientOpId!), false, 'dropped-response op with needsProbe cannot be cancelled as unsent');
    s1.cbs.onDismissQueuedTriage?.(unk.clientOpId!);
    await waitUntil(() => !s1.state.outbox.peek().some((e) => e.clientOpId === unk.clientOpId));
    s1.state.retryNow();
    await waitUntil(() => serverStatus.get('bind-drop') === 'deferred');

    // Reopen bind-cycle (revision_fingerprint remains 'r1'), then dispose and remount fresh session.
    await s1.ctrl.triage({ bindingId: 'bind-cycle', action: 'reopen', expectedRevision: 'r1' });
    assert.equal(serverStatus.get('bind-cycle'), 'pending');

    // P1-4: same-viewer auth_required & HTTP 401 wipe snapshots while preserving queued outbox ops.
    s1.emitSync({ kind: 'status', state: 'offline' });
    await waitUntil(() => s1.ctrl.getConnectionState() === 'offline');
    const authOp = await s1.ctrl.triage({ bindingId: 'bind-auth', action: 'defer', expectedRevision: 'r1' });
    assert.ok(s1.pages.size > 0);
    s1.emitSync({ kind: 'status', state: 'auth_required' });
    await waitUntil(() => s1.pages.size === 0 && s1.merged().data === null);
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(
      s1.state.outbox.peek().some((e) => e.clientOpId === authOp.clientOpId && e.status === 'queued'),
      true,
      'same-viewer auth_required must preserve queued outbox entries',
    );
    // Re-auth as same viewer ('alice') drains the preserved op; also verify POST 401 + GET 401 preserve outbox.
    failPost401 = true;
    failGet401 = true;
    s1.state.resumeAuth();
    s1.emitSync({ kind: 'status', state: 'live' });
    await waitUntil(() => s1.state.sync.peek().authRequired === true);
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(s1.pages.size, 0);
    assert.equal(
      s1.state.outbox.peek().some((e) => e.clientOpId === authOp.clientOpId && e.status === 'queued'),
      true,
      'same-viewer HTTP 401 must preserve queued outbox entries',
    );
    failPost401 = false;
    failGet401 = false;
    s1.state.resumeAuth();
    s1.emitSync({ kind: 'status', state: 'live' });
    await waitUntil(() => serverStatus.get('bind-auth') === 'deferred' && s1.pages.has(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY));

    // Explicit purgeOffline wipes queued outbox + snapshots even for the same viewer.
    s1.emitSync({ kind: 'status', state: 'offline' });
    await waitUntil(() => s1.ctrl.getConnectionState() === 'offline');
    await s1.ctrl.triage({ bindingId: 'bind-auth-401', action: 'defer', expectedRevision: 'r1' });
    await s1.ctrl.purgeOffline();
    assert.equal(s1.pages.size, 0);
    assert.equal(s1.state.outbox.peek().some((e) => e.status !== 'acked'), false);
    s1.dispose();

    // P1-2b (continued): fresh remount (empty in-memory state) rejects bind-cycle again at unchanged 'r1'.
    let lateViewer: string | null = null;
    const s2 = await mountSession({ inst: 'inst-r2-b', getViewer: () => lateViewer, withPartition: false });
    await waitUntil(() => s2.pages.has(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY));
    s2.emitSync({ kind: 'status', state: 'offline' });
    await waitUntil(() => s2.ctrl.getConnectionState() === 'offline');
    const cyc2 = await s2.ctrl.triage({ bindingId: 'bind-cycle', action: 'reject', expectedRevision: 'r1', reason: 'wont_fix' });
    assert.notEqual(cyc2.clientOpId, cyc1.clientOpId, 'post-remount reject must mint a fresh client_op_id');
    // P1-4: initial '' -> 'alice' hydration with empty principalHash must NOT purge queued op.
    lateViewer = 'alice';
    s2.emitSync({ kind: 'status', state: 'reconnecting' });
    await waitUntil(() => s2.ctrl.getConnectionState() === 'reconnecting');
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(
      s2.state.outbox.peek().some((e) => e.clientOpId === cyc2.clientOpId && e.status === 'queued'),
      true,
      'initial empty->alice viewer hydration must preserve queued op',
    );
    s2.emitSync({ kind: 'status', state: 'live' });
    await waitUntil(() => serverStatus.get('bind-cycle') === 'rejected');
    // Viewer switch 'alice' -> 'bob' DOES purge queued op.
    s2.emitSync({ kind: 'status', state: 'offline' });
    await waitUntil(() => s2.ctrl.getConnectionState() === 'offline');
    const bobGuard = await s2.ctrl.triage({ bindingId: 'bind-local', action: 'defer', expectedRevision: 'r1' });
    lateViewer = 'bob';
    s2.emitSync({ kind: 'status', state: 'reconnecting' });
    await waitUntil(() => !s2.state.outbox.peek().some((e) => e.clientOpId === bobGuard.clientOpId));
    s2.dispose();

    // P2-2 + P3: createFlywheelIdbSnapshotCache partition/schemaVersion/storeUid/per-key deletePage guards.
    const rawStore = new Map<string, Record<string, unknown>>();
    let releasePutB: (() => void) | null = null;
    const fakeDb = {
      objectStoreNames: { contains: (n: string) => n === 'pages' },
      transaction: () => {
        const tx: { oncomplete: (() => void) | null; onabort: null; onerror: null; objectStore: () => unknown } = {
          oncomplete: null,
          onabort: null,
          onerror: null,
          objectStore: () => ({
            get: (k: string) => {
              const req: { result: unknown; onsuccess: (() => void) | null; onerror: null } = {
                result: rawStore.get(k),
                onsuccess: null,
                onerror: null,
              };
              queueMicrotask(() => req.onsuccess?.());
              return req;
            },
            put: (rec: Record<string, unknown>) => {
              rawStore.set(String(rec['key']), rec);
              if (rec['key'] === 'snap:b') {
                releasePutB = () => tx.oncomplete?.();
              } else {
                queueMicrotask(() => tx.oncomplete?.());
              }
            },
            delete: (k: string) => {
              rawStore.delete(k);
              queueMicrotask(() => tx.oncomplete?.());
            },
          }),
        };
        return tx;
      },
    };
    const fakeStorage = {
      dbName: 'unpartitioned-db',
      open: async () => fakeDb,
      runWrite: async (fn: (db: unknown) => Promise<void>) => { await fn(fakeDb); },
    } as unknown as import('@imp/core/idb').IdbStorage;
    const idbCache = fwMod.createFlywheelIdbSnapshotCache(fakeStorage, { schemaVersion: 2, storeUid: 'uid-1' });
    const putB = idbCache.putPage({ key: 'snap:b', scopeKey: 'snap', kind: 'snap', payload: { ok: true } });
    await waitUntil(() => releasePutB !== null);
    await idbCache.deletePage!('snap:a');
    (releasePutB as () => void)();
    assert.equal(await putB, true, 'deletePage on another key must not invalidate concurrent putPage');
    assert.deepEqual(idbCache.peekPage!('snap:b')?.payload, { ok: true });
    assert.equal(idbCache.peekPage!('snap:b', { instanceId: 'inst-x' }), null, 'peekPage rejects partition filter when unpartitioned');
    rawStore.set('snap:bad-ver', { key: 'snap:bad-ver', kind: 'snap', schemaVersion: 1, storeUid: 'uid-1', fetchedAt: 1, payload: { x: 1 } });
    rawStore.set('snap:bad-uid', { key: 'snap:bad-uid', kind: 'snap', schemaVersion: 2, storeUid: 'uid-2', fetchedAt: 1, payload: { x: 1 } });
    rawStore.set('snap:good', { key: 'snap:good', kind: 'snap', schemaVersion: 2, storeUid: 'uid-1', fetchedAt: 1, payload: { x: 2 } });
    assert.equal(await idbCache.getPage('snap:bad-ver'), null);
    assert.equal(await idbCache.getPage('snap:bad-uid'), null);
    assert.deepEqual((await idbCache.getPage('snap:good'))?.payload, { x: 2 });
    idbCache.dispose();

    // P2-5: glance caps long headline/breaker_label and guards unknown attention kind.
    const longSummary = fwMod.projectFlywheelGlanceSummary(mkDash({
      verdict: { state: 'needs_you', severity: 'blocking', headline: 'H'.repeat(500), needs_you_count: 1, blocking_count: 1, in_flight_count: 0, live_promoted_rev: 1 },
      lane_health: { circuit_breaker: { state: 'open', label: 'B'.repeat(500) } } as never,
      attention_items: [{
        subject: 'x',
        kind: 'future_kind' as never,
        severity: 'action_needed',
        priority: 2,
        title: 'T',
        detail: 'D',
        blocks_count: 0,
        age_ms: 1,
        primary_action: 'accept_triage',
      }],
    }), { sizeSlot: 'md', locked: false });
    assert.equal(longSummary.atoms.find((a) => a.id === 'attention_item_0')?.label, 'Item');
    const longSpec = fwMod.buildFlywheelGlanceViewSpec(longSummary);
    assert.ok(longSpec.atoms.find((a) => a.id === 'verdict')!.template.length < 300);
    assert.ok(longSpec.atoms.find((a) => a.id === 'breaker_state')!.template.length < 260);
  });

  it('M3.3: projects 0-token glanceable imp.view@1 (sm/md), enforces redact_locked, validates manifest & coalesces Zone B resume', async () => {
    const secretTitle = 'TOP_SECRET_LEAK_TOKEN_991';
    const secretDetail = 'PRIVATE_STACKTRACE_DETAIL_442';
    const secretId = 'task-secret-777';
    const secretBinding = 'bind-secret-888';
    const secretHeadline = 'Blocked on TOP_SECRET_LEAK_TOKEN_991';
    const secretBreakerLabel = 'Tripped by task-secret-777';
    const dash = mkDash({
      verdict: {
        state: 'needs_you',
        severity: 'blocking',
        needs_you_count: 2,
        blocking_count: 1,
        auto_fixing_count: 0,
        headline: secretHeadline,
      },
      lane_health: {
        circuit_breaker: {
          state: 'open',
          label: secretBreakerLabel,
          circuit_open: true,
          parked_count: 1,
        },
      },
      attention_items: [
        {
          subject: secretId,
          kind: 'parked',
          severity: 'blocking',
          priority: 0,
          title: secretTitle,
          detail: secretDetail,
          blocks_count: 3,
          age_ms: 60_000,
          primary_action: 'unpark',
          task_id: secretId,
        },
        {
          subject: secretBinding,
          kind: 'triage',
          severity: 'action_needed',
          priority: 1,
          title: 'Second secret {{inject}}',
          detail: secretDetail,
          blocks_count: 0,
          age_ms: 30_000,
          primary_action: 'accept_triage',
          binding_id: secretBinding,
          expected_revision: 'rv-1',
        },
      ],
    });

    // Unlocked md projection exposes all 6 summary metrics + deep-linked items.
    const mdOpen = fwMod.projectFlywheelGlanceSummary(dash, {
      displayMode: 'inline',
      sizeSlot: 'md',
      locked: false,
      connection: 'live',
    });
    assert.equal(mdOpen.paradigm, 'imp.view@1');
    assert.equal(mdOpen.offline, 'snapshot');
    assert.equal(mdOpen.needs_you_count, 2);
    assert.equal(mdOpen.in_flight, 3);
    assert.equal(mdOpen.landed_24h, 8);
    assert.equal(mdOpen.breaker_state, 'open');
    assert.equal(mdOpen.live_promoted_rev, 412);
    assert.equal(mdOpen.items.length, 2);
    assert.equal(mdOpen.items[0]!.privacy, 'redact_locked');
    assert.equal(mdOpen.items[0]!.redacted, false);
    assert.equal(mdOpen.items[0]!.deepLink, `/?view=flywheel&focus=${encodeURIComponent(`task:${secretId}`)}`);
    assert.equal(mdOpen.items[1]!.deepLink, `/?view=flywheel&focus=${encodeURIComponent(`triage:${secretBinding}`)}`);

    // Locked md & sm projections + ViewSpec JSON strip ALL secret titles, details, IDs, and custom labels.
    for (const sizeSlot of ['sm', 'md'] as const) {
      const locked = fwMod.projectFlywheelGlanceSummary(dash, {
        displayMode: 'glance',
        sizeSlot,
        locked: true,
        connection: 'offline',
        cachedAtMs: 1_700_000_000_000,
      });
      const spec = fwMod.buildFlywheelGlanceViewSpec(locked);
      const serialized = JSON.stringify({ locked, spec });
      for (const secret of [secretTitle, secretDetail, secretId, secretBinding, 'Second secret', 'inject']) {
        assert.equal(serialized.includes(secret), false, `locked ${sizeSlot} leaked ${secret}`);
      }
      assert.equal(locked.verdictHeadline, 'Blocked');
      assert.equal(locked.needs_you_count, 2);
      assert.equal(locked.in_flight, 3);
      assert.equal(spec.params['item_title_privacy']?.default, 'redact_locked');
      assert.equal(spec.params['locked']?.default, true);
      if (sizeSlot === 'sm') {
        assert.equal(locked.items.length, 0);
      } else {
        assert.equal(locked.items.length, 2);
        assert.ok(locked.items.every((it) => it.redacted && it.focus === null && it.deepLink === '/?view=flywheel'));
      }
    }

    // Healthy offline glance NEVER shows a green `ok` verdict dot.
    const healthyOff = fwMod.projectFlywheelGlanceSummary(
      mkDash({ verdict: { state: 'healthy', severity: 'ok', needs_you_count: 0, blocking_count: 0, auto_fixing_count: 0, headline: 'All clear' } }),
      { connection: 'offline' },
    );
    assert.equal(healthyOff.verdictTone, 'neutral');

    // Static ui/glance.view.json + plugin.toml parity.
    const glanceJson = JSON.parse(readFileSync(resolve(FW_UI, 'glance.view.json'), 'utf8')) as Record<string, unknown>;
    assert.equal(glanceJson['v'], 1);
    assert.equal(glanceJson['id'], fwMod.FLYWHEEL_GLANCE_SPEC_ID);
    const toml = readFileSync(resolve(FW_UI, '../plugin.toml'), 'utf8');
    assert.match(toml, /offline = "interactive"/);
    assert.match(toml, /paradigm = "imp\.view@1"/);
    assert.match(toml, /spec_ref = "ui\/glance\.view\.json"/);

    // Zone B lifecycle.onResume burst coalesces into 1 If-None-Match dashboard + health revalidation (304 zero-reparse).
    const resumeCbs = new Set<(info: { readonly hiddenMs: number }) => void>();
    const netCbs = new Set<(online: boolean) => void>();
    const fakePlatform = {
      kind: 'ios' as const,
      lifecycle: {
        onResume: (fn: (info: { readonly hiddenMs: number }) => void) => { resumeCbs.add(fn); return () => resumeCbs.delete(fn); },
        onPause: () => () => {},
        onNetworkChange: (fn: (online: boolean) => void) => { netCbs.add(fn); return () => netCbs.delete(fn); },
        onDeepLink: () => () => {},
        onMemoryWarning: () => () => {},
      },
    } as unknown as import('@imp/core/host/platform').PlatformAdapter;

    const reqs: Array<{ url: string; inm: string | null }> = [];
    let jsonCalls = 0;
    const sync = reactiveMod.signal({ storeId: 'default', phase: 'live', lastSeq: 1 });
    let retryCalls = 0;
    const outbox = reactiveMod.signal([]);
    const fakeState = {
      sync,
      outbox,
      async enqueue() { throw new Error('unused'); },
      retryNow() { retryCalls += 1; },
    };
    const ac = new AbortController();
    let ctrl!: import('../index.ts').FlywheelActionController;
    let factory!: (root: unknown, ctx: unknown) => void;
    fwMod.registerWidgets(
      { register: (_m: unknown, o: { factory: typeof factory }) => { factory = o.factory; } } as never,
      {
        client: {
          async fetch(url, init) {
            const inm = new Headers(init?.headers).get('If-None-Match');
            reqs.push({ url, inm });
            if (url.includes('/dashboard')) {
              if (inm === '"d-zb"') return new Response(null, { status: 304 });
              return {
                ok: true,
                status: 200,
                headers: new Headers({ ETag: '"d-zb"' }),
                async json() { jsonCalls += 1; return mkDash(); },
              } as unknown as Response;
            }
            if (inm === '"h-zb"') return new Response(null, { status: 304 });
            return {
              ok: true,
              status: 200,
              headers: new Headers({ ETag: '"h-zb"' }),
              async json() { jsonCalls += 1; return { now_ms: 1_700_000_000_000, suites: [] }; },
            } as unknown as Response;
          },
        },
        state: fakeState,
        platform: fakePlatform,
        onController: (c) => { ctrl = c; },
        signal: ac.signal,
      },
    );
    const fakeView = { setCallbacks() {}, setState() {}, closeFilters() {}, resolveFocusElement() { return null; }, remove() {} };
    factory(
      { ownerDocument: { defaultView: null, visibilityState: 'visible', createElement: () => fakeView, addEventListener() {}, removeEventListener() {} }, replaceChildren() {} },
      { params: { peek: () => ({ view: 'flywheel' }), subscribe: () => () => {} }, state: fakeState, signal: ac.signal },
    );
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(reqs.length, 2);
    assert.equal(jsonCalls, 2);

    // Burst of 3 foreground resumes coalesces to exactly 1 dashboard + 1 health conditional GET (304).
    for (let i = 0; i < 3; i += 1) {
      for (const cb of resumeCbs) cb({ hiddenMs: 5_000 });
    }
    await new Promise((r) => setTimeout(r, 80));
    assert.equal(reqs.length, 4, '3 rapid onResume events coalesce to 1 dashboard + 1 health fetch');
    assert.equal(reqs[2]!.inm, '"d-zb"');
    assert.equal(reqs[3]!.inm, '"h-zb"');
    assert.equal(jsonCalls, 2, '304 fast path performs zero JSON re-parse');
    assert.ok(retryCalls >= 1, 'foreground resume drains outbox via retryNow()');

    // onNetworkChange(false) flips offline immediately; onNetworkChange(true) triggers retryNow + resume.
    for (const cb of netCbs) cb(false);
    assert.equal(ctrl.getConnectionState(), 'offline');
    await assert.rejects(() => ctrl.control({ action: 'kick_train', lane: 'submit' }), (e: unknown) => fwMod.isFlywheelOfflineError(e));
    const retryBefore = retryCalls;
    for (const cb of netCbs) cb(true);
    assert.equal(ctrl.getConnectionState(), 'live');
    await new Promise((r) => setTimeout(r, 20));
    assert.ok(retryCalls > retryBefore);

    ac.abort();
    assert.equal(resumeCbs.size, 0, 'abort cleans up onResume listener');
    assert.equal(netCbs.size, 0, 'abort cleans up onNetworkChange listener');
  });

  it('polishes singular grammar, source labels, compact IDs, stage names, promoting_targets counts, inline code & CSS bindings', async () => {
    const renderMod = await import('../flywheel_render.ts');
    assert.equal(
      fwMod.formatMobileVerdictLabel({
        state: 'needs_you',
        severity: 'action_needed',
        headline: '1 item needs you',
        needs_you_count: 1,
        blocking_count: 0,
        auto_fixing_count: 0,
      }),
      '1 Needs You',
    );
    assert.equal(renderMod.formatFlywheelSourceLabel('Health:runtime Efficiency'), 'Health: Runtime Efficiency');
    assert.equal(renderMod.formatFlywheelSourceLabel('Health:coordination Axioms'), 'Health: Coordination Axioms');
    assert.equal(renderMod.formatFlywheelSourceLabel('imp::flywheel'), 'imp::flywheel');
    assert.equal(renderMod.formatFlywheelSourceLabel('Health: Already Spaced'), 'Health: Already Spaced');
    assert.equal(renderMod.formatFlywheelSourceLabel('Feedback'), 'Feedback');
    assert.equal(renderMod.formatFlywheelSourceLabel('https://example.com'), 'https://example.com');

    assert.equal(renderMod.formatCompactTaskId('task-122'), 'task-122');
    assert.equal(renderMod.formatCompactTaskId('task-fw-12345678'), 'task-fw-12345678');
    assert.equal(renderMod.formatCompactTaskId('task-fw-a17c4b4ed44ae849'), 'task-fw-a17c4b4e');

    assert.equal(renderMod.formatFlywheelStageLabel('submitted', 'Submitted'), 'Promoting');
    assert.equal(renderMod.formatFlywheelStageLabel('submitted', ''), 'Promoting');
    assert.equal(renderMod.formatFlywheelStageLabel('in_review', 'In Review'), 'In Review');
    assert.equal(renderMod.formatFlywheelStageLabel('in_review'), 'In review');
    assert.equal(renderMod.formatFlywheelStageLabel('working', 'Working'), 'Working');

    const promArr = fwMod.buildKpiExplainContent(
      mkDash({
        summary: {
          ...mkDash().summary,
          submitted: 2,
          promoting_targets: ['1052092532', '1052096187', '1052092532', ''],
          promoting_target_tip: '1052096187',
        },
      }),
      'promoting',
      null,
    );
    assert.equal(
      promArr.rows.find((r) => r.label === 'Distinct target revisions')?.value,
      '2',
    );
    const promNum = fwMod.buildKpiExplainContent(
      mkDash({ summary: { ...mkDash().summary, submitted: 3, promoting_targets: 3 } }),
      'promoting',
      null,
    );
    assert.equal(
      promNum.rows.find((r) => r.label === 'Distinct target revisions')?.value,
      '3',
    );

    assert.deepEqual(renderMod.splitInlineCodeSpans('Plain title'), [{ code: false, text: 'Plain title' }]);
    assert.deepEqual(renderMod.splitInlineCodeSpans('Fix `plugins/tasks` and `<script>x</script>` now'), [
      { code: false, text: 'Fix ' },
      { code: true, text: 'plugins/tasks' },
      { code: false, text: ' and ' },
      { code: true, text: '<script>x</script>' },
      { code: false, text: ' now' },
    ]);
    assert.deepEqual(renderMod.splitInlineCodeSpans('Unmatched `tick and `` empty'), [
      { code: false, text: 'Unmatched ' },
      { code: true, text: 'tick and ' },
      { code: false, text: '` empty' },
    ]);
    assert.deepEqual(renderMod.splitInlineCodeSpans('Single `tick'), [{ code: false, text: 'Single `tick' }]);
    assert.deepEqual(renderMod.splitInlineCodeSpans('Empty `` pair'), [{ code: false, text: 'Empty `` pair' }]);

    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const renderTs = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    const healthTs = readFileSync(resolve(FW_UI, 'flywheel_health_render.ts'), 'utf8');
    assert.equal(/setAttribute\(\s*['"]size['"]\s*,\s*['"]xs['"]\s*\)/.test(`${renderTs}\n${healthTs}`), false, 'imp-icon only supports sm/md/lg');
    assert.match(css, /\.fw-suite-row\[data-drawer-open='true'\]/);
    assert.match(css, /\.fw-check-row\[data-state='over_limit'\]/);
    assert.match(css, /\.fw-inline-notice\[data-tone='info'\]/);
    assert.match(css, /\.fw-detail-drawer\[pin='docked'\][^}]*z-index:\s*var\(--imp-z-sticky\)/s);
    assert.doesNotMatch(css, /\.fw-scroll\s*\{[^}]*scrollbar-gutter:\s*auto/s);
    assert.match(css, /imp-plot\.fw-plot\s*>\s*\.st\s*\{[^}]*order:\s*-1/s);
  });

  it('resolves strict 4-way load/empty states and gates active filter detection on non-empty filters', () => {
    assert.equal(fwMod.FLYWHEEL_LOADING_DELAY_MS, 120);
    assert.equal(fwMod.hasActiveFlywheelFilter({}), false);
    assert.equal(
      fwMod.hasActiveFlywheelFilter({ executor: 'all', source: '*', stageFilter: null, searchText: '   ' }),
      false,
    );
    assert.equal(fwMod.hasActiveFlywheelFilter({ executor: 'swarm' }), true);
    assert.equal(fwMod.hasActiveFlywheelFilter({ source: 'health' }), true);
    assert.equal(fwMod.hasActiveFlywheelFilter({ stageFilter: 'queued' }), true);
    assert.equal(fwMod.hasActiveFlywheelFilter({ searchText: 'sse' }), true);

    assert.equal(
      fwMod.resolveFlywheelLoadState({ hasData: true, loading: true, loadingVisible: true, hasError: true, filtered: true }),
      'content',
    );
    assert.equal(
      fwMod.resolveFlywheelLoadState({ hasData: false, loading: true, loadingVisible: false, hasError: false, filtered: false }),
      'quiet',
    );
    assert.equal(
      fwMod.resolveFlywheelLoadState({ hasData: false, loading: true, loadingVisible: true, hasError: false, filtered: true }),
      'skeleton',
    );
    assert.equal(
      fwMod.resolveFlywheelLoadState({ hasData: false, loading: false, loadingVisible: false, hasError: true, filtered: false }),
      'error',
    );
    assert.equal(
      fwMod.resolveFlywheelLoadState({ hasData: true, isEmpty: true, loading: false, loadingVisible: false, hasError: false, filtered: false }),
      'empty',
    );
    assert.equal(
      fwMod.resolveFlywheelLoadState({ hasData: true, isEmpty: true, loading: false, loadingVisible: false, hasError: false, filtered: true }),
      'empty_filtered',
    );
    assert.equal(
      fwMod.resolveFlywheelLoadState({ hasData: false, loading: false, loadingVisible: false, hasError: false, filtered: false }),
      'empty',
    );
    assert.equal(
      fwMod.resolveFlywheelLoadState({ hasData: false, loading: false, loadingVisible: false, hasError: false, filtered: true }),
      'empty_filtered',
    );
  });

  it('paints warm L1 peekPage synchronously on frame 0 across dashboard, health & resolved triage with ETag/304 SWR and cold IDB fallback', async () => {
    const idb = idbMod.createIdbStorage({
      instanceId: 'inst-a',
      principalHash: 'ph-alice',
      storeId: 'default',
      indexedDB: null,
    });
    const oc = wbMod.createOfflineCache({ idb });
    const slimHealth = { enabled: true, now_ms: 1_700_000_000_000, ratchet_warn_pct: 80, open_triage_count: 0, suites: [{ suite_id: 's1', label: 'S1', kind: 'static', gate: 'triage', last_run_at_ms: 1_700_000_000_000, last_status: 'pass', ratchet_ok: true, metrics: [], open_violations: [], history: [] }] };
    const fullHealth = { ...slimHealth, detail_full: true };

    // Mount 1 warms dashboard, slim health, full health, and resolved triage into offlineCache.
    let serveWarming = true;
    const m1 = mountFakeController(
      async (url) => {
        if (url === '/api/flywheel/health?detail=full') return jsonResp(fullHealth, 200, '"hf-1"');
        if (url === '/api/flywheel/health') return jsonResp(slimHealth, 200, '"hs-1"');
        if (url.startsWith('/api/flywheel/triage?status=deferred')) {
          return jsonResp({ items: [{ binding_id: 'b-1', title: 'Snoozed', triage_status: 'deferred', revision_fingerprint: 'r1' }] });
        }
        if (url.startsWith('/api/flywheel/triage?status=rejected')) return jsonResp({ items: [] });
        return jsonResp(mkDash({ warming: serveWarming }), 200, serveWarming ? '"d-warm"' : '"d-1"');
      },
      { view: 'flywheel' },
      undefined,
      { offlineCache: oc, storeId: 'default' },
    );
    await m1.flush();
    assert.equal(oc.peekPage(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), null, 'warming snapshot is never persisted');
    assert.ok(oc.peekPage(fwMod.FLYWHEEL_HEALTH_SNAP_KEY), 'slim health persisted into L1');

    serveWarming = false;
    m1.cbs.onRefresh?.();
    m1.cbs.onLoadFullHealth?.();
    m1.cbs.onOpenResolvedTriage?.();
    await m1.flush();
    assert.ok(oc.peekPage(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), 'settled dashboard persisted into L1');
    assert.ok(oc.peekPage(fwMod.FLYWHEEL_HEALTH_FULL_SNAP_KEY), 'full health persisted into L1');
    assert.ok(oc.peekPage(fwMod.FLYWHEEL_RESOLVED_SNAP_KEY), 'resolved triage persisted into L1');
    m1.abort();

    // Mount 2 uses a brand-new client + held network: must seed synchronously BEFORE connect & rAF.
    const m2Calls: Array<{ url: string; inm: string | null; method: string }> = [];
    const held = new Map<string, (r: Response) => void>();
    let holdM2 = true;
    const m2 = mountFakeController(
      async (url, init) => {
        const method = init?.method ?? 'GET';
        const inm = new Headers(init?.headers).get('if-none-match');
        m2Calls.push({ url, inm, method });
        if (method === 'POST') return jsonResp({ ok: true, receipt: null });
        if (holdM2) return await new Promise<Response>((res) => held.set(url, res));
        if (url.includes('/health')) return jsonResp(fullHealth, 200, '"hf-2"');
        if (url.includes('/triage')) return jsonResp({ items: [] });
        return jsonResp(mkDash(), 200, '"d-2"');
      },
      { view: 'flywheel' },
      undefined,
      { offlineCache: oc, storeId: 'default' },
    );

    assert.deepEqual(m2.events.slice(0, 3), ['setCallbacks', 'setState', 'connect']);
    assert.equal(m2.patches.length, 1, 'single synchronous frame-0 seed before rAF');
    assert.equal(m2.patches[0]!.data?.window, '24h');
    assert.equal(m2.patches[0]!.health?.suites.length, 1);
    assert.equal(m2.patches[0]!.loading, false);
    assert.equal(m2.patches[0]!.loadingVisible, false);
    assert.equal(m2.patches[0]!.healthLoadingVisible, false);
    assert.equal(m2.patches[0]!.revalidating, true);

    const dashUrl = fwMod.buildFlywheelDashboardUrl('24h', 'all', 'all', -new Date().getTimezoneOffset());
    assert.equal(m2Calls.find((c) => c.url === dashUrl)?.inm, '"d-1"');
    assert.equal(m2Calls.find((c) => c.url === '/api/flywheel/health')?.inm, '"hs-1"');

    // Full health & resolved triage also seed synchronously from L1 peekPage before rAF.
    m2.cbs.onLoadFullHealth?.();
    assert.equal(m2.patches.at(-1)?.health?.detail_full, true);
    assert.equal(m2.patches.at(-1)?.healthDetailLoading, false);
    assert.equal(m2Calls.find((c) => c.url === '/api/flywheel/health?detail=full')?.inm, '"hf-1"');

    m2.cbs.onOpenResolvedTriage?.();
    assert.equal(m2.patches.at(-1)?.resolvedTriage?.[0]?.binding_id, 'b-1');
    assert.equal(m2.patches.at(-1)?.resolvedTriageLoading, false);

    // Resolve background 304 revalidations with zero loading/skeleton transitions.
    held.get(dashUrl)?.(new Response(null, { status: 304, headers: { etag: '"d-1"' } }));
    held.get('/api/flywheel/health?detail=full')?.(new Response(null, { status: 304, headers: { etag: '"hf-1"' } }));
    held.get('/api/flywheel/triage?status=deferred')?.(jsonResp({ items: [{ binding_id: 'b-1', title: 'Snoozed', triage_status: 'deferred', revision_fingerprint: 'r1' }] }));
    held.get('/api/flywheel/triage?status=rejected')?.(jsonResp({ items: [] }));
    await m2.flush();
    assert.equal(m2.patches.some((p) => p.loading === true || p.loadingVisible === true || p.healthLoadingVisible === true), false);
    assert.equal(m2.patches.findLast((p) => p.revalidating !== undefined)?.revalidating, false);

    // Mutation invalidation forces fresh GET without If-None-Match and replaces cached page.
    holdM2 = false;
    m2Calls.length = 0;
    m2.cbs.onControl?.({ action: 'pause_dispatch' });
    await m2.flush();
    assert.equal(m2Calls.find((c) => c.url === dashUrl)?.inm, null, 'post-mutation reload bypasses stale ETag');
    m2.abort();

    // Symbol.for('imp.offlineCache.v1') discovery when host.offlineCache is omitted, and null opt-out.
    const sym = Symbol.for('imp.offlineCache.v1');
    const g = globalThis as Record<symbol, unknown>;
    const prevSym = g[sym];
    g[sym] = oc;
    try {
      const mSym = mountFakeController(
        () => new Promise<Response>(() => {}),
        { view: 'flywheel' },
        undefined,
        { storeId: 'default' },
      );
      assert.equal(mSym.patches[0]!.data?.window, '24h');
      mSym.abort();

      const mOptOut = mountFakeController(
        () => new Promise<Response>(() => {}),
        { view: 'flywheel' },
        undefined,
        { offlineCache: null, storeId: 'default' },
      );
      assert.equal(mOptOut.patches[0]!.data, undefined);
      assert.equal(mOptOut.patches[0]!.loading, true);
      assert.equal(mOptOut.patches[0]!.loadingVisible, false);
      mOptOut.abort();
    } finally {
      if (prevSym === undefined) delete g[sym];
      else g[sym] = prevSym;
    }

    // Cold L1 miss with async IDB getPage fallback hydrates even when network fails offline.
    const savedDash = oc.peekPage(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY);
    assert.ok(savedDash);
    const coldOc: import('../index.ts').FlywheelOfflineCacheLike = {
      partition: oc.partition,
      peekPage: () => null,
      async getPage<T>(key: string) {
        await new Promise((r) => setTimeout(r, 15));
        return key === fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY
          ? (savedDash as unknown as import('../index.ts').FlywheelCachedPage<T>)
          : null;
      },
      async putPage() { return true; },
    };
    const mColdIdb = mountFakeController(
      async () => { throw new TypeError('offline'); },
      { view: 'flywheel' },
      undefined,
      { offlineCache: coldOc, storeId: 'default' },
    );
    assert.equal(mColdIdb.patches[0]!.data, undefined);
    await new Promise((r) => setTimeout(r, 30));
    await mColdIdb.flush();
    assert.equal(mColdIdb.patches.findLast((p) => p.data !== undefined)?.data?.window, '24h');
    assert.equal(mColdIdb.patches.some((p) => p.loadingVisible === true), false);
    mColdIdb.abort();

    oc.dispose();
    idb.close();
  });

  it('keeps cold uncached loads quiet for 0-120ms before revealing delayed skeleton chrome', async () => {
    // Fast cold response (< 120ms) never reveals skeleton.
    const fast = mountFakeController(
      async (url) => {
        await new Promise((r) => setTimeout(r, 20));
        return url.includes('/health')
          ? jsonResp({ enabled: true, now_ms: 1_700_000_000_000, suites: [] })
          : jsonResp(mkDash());
      },
      { view: 'flywheel' },
      undefined,
      { offlineCache: null },
    );
    assert.equal(fast.patches[0]!.loading, true);
    assert.equal(fast.patches[0]!.loadingVisible, false);
    assert.equal(fast.patches[0]!.healthLoadingVisible, false);
    await new Promise((r) => setTimeout(r, 40));
    await fast.flush();
    await new Promise((r) => setTimeout(r, 110));
    await fast.flush();
    assert.equal(fast.patches.some((p) => p.loadingVisible === true || p.healthLoadingVisible === true), false);
    fast.abort();

    // Slow cold response stays quiet at 60ms, then reveals skeleton after 120ms.
    const resolvers: Array<() => void> = [];
    const slow = mountFakeController(
      (url) =>
        new Promise<Response>((res) => {
          resolvers.push(() =>
            res(url.includes('/health') ? jsonResp({ enabled: true, now_ms: 1_700_000_000_000, suites: [] }) : jsonResp(mkDash())),
          );
        }),
      { view: 'flywheel' },
      undefined,
      { offlineCache: null },
    );
    await new Promise((r) => setTimeout(r, 60));
    await slow.flush();
    assert.equal(slow.patches.some((p) => p.loadingVisible === true || p.healthLoadingVisible === true), false);
    await new Promise((r) => setTimeout(r, 90));
    await slow.flush();
    assert.equal(slow.patches.some((p) => p.loadingVisible === true), true);
    assert.equal(slow.patches.some((p) => p.healthLoadingVisible === true), true);
    for (const r of resolvers) r();
    await slow.flush();
    assert.equal(slow.patches.findLast((p) => p.loadingVisible !== undefined)?.loadingVisible, false);
    assert.equal(slow.patches.findLast((p) => p.healthLoadingVisible !== undefined)?.healthLoadingVisible, false);
    slow.abort();

    // Unmount before delay cancels timer with zero late patches.
    const early = mountFakeController(
      () => new Promise<Response>(() => {}),
      { view: 'flywheel' },
      undefined,
      { offlineCache: null, loadingDelayMs: 30 },
    );
    const countBefore = early.patches.length;
    early.abort();
    await new Promise((r) => setTimeout(r, 50));
    await early.flush();
    assert.equal(early.patches.length, countBefore);
  });

  it('coalesces identical concurrent in-flight GETs across refresh, mounts, badge poll, tab toggles & triage lookups', async () => {
    const calls: Array<{ url: string; method: string; signal: AbortSignal | undefined }> = [];
    const held = new Map<string, Array<(r: Response) => void>>();
    const sharedClient = {
      fetch(url: string, init?: RequestInit): Promise<Response> {
        const method = init?.method ?? 'GET';
        calls.push({ url, method, signal: init?.signal ?? undefined });
        if (method === 'POST') return Promise.resolve(jsonResp({ ok: true, receipt: null }));
        return new Promise<Response>((res) => {
          const list = held.get(url) ?? [];
          list.push(res);
          held.set(url, list);
        });
      },
    };
    const dashUrl = fwMod.buildFlywheelDashboardUrl('24h', 'all', 'all', -new Date().getTimezoneOffset());
    const badgeView = reactiveMod.signal('flywheel');
    const unregBadge = fwMod.registerWorkbenchPlugin({
      client: sharedClient,
      offlineCache: null,
      view: badgeView,
      getStoreId: () => 'default',
      registerPlugin: () => () => {},
    });
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(calls.filter((c) => c.url === dashUrl).length, 0, 'workbench hook triggers 0 background dashboard GETs');

    const m1 = mountFakeController(sharedClient.fetch, { view: 'flywheel' }, undefined, {
      client: sharedClient,
      offlineCache: null,
      storeId: 'default',
    });
    const m2 = mountFakeController(sharedClient.fetch, { view: 'flywheel' }, undefined, {
      client: sharedClient,
      offlineCache: null,
      storeId: 'default',
    });
    m1.cbs.onRefresh?.();
    m1.cbs.onRefresh?.();
    m1.emitParams({ view: 'tasks' });
    m1.emitParams({ view: 'flywheel' });
    m2.cbs.onRefresh?.();

    assert.equal(calls.filter((c) => c.url === dashUrl).length, 1, '0 duplicate dashboard GETs');
    assert.equal(calls.filter((c) => c.url === '/api/flywheel/health').length, 1, '0 duplicate health GETs');

    // Aborting one waiter keeps the shared in-flight GET alive for the remaining waiter.
    m2.abort();
    assert.equal(calls.find((c) => c.url === dashUrl)?.signal?.aborted, false);

    // Concurrent full-health, resolved-triage, triage lookup, and drawer triage GETs coalesce to 1 GET per URL.
    m1.cbs.onLoadFullHealth?.();
    m1.cbs.onLoadFullHealth?.();
    m1.cbs.onOpenResolvedTriage?.();
    m1.cbs.onOpenResolvedTriage?.();
    m1.cbs.onTriage?.({ bindingId: 'b-a', action: 'accept', expectedRevision: null });
    m1.cbs.onTriage?.({ bindingId: 'b-b', action: 'accept', expectedRevision: null });
    m1.cbs.onDrawerChange?.({ kind: 'triage', id: 'b-a' });
    m1.cbs.onDrawerChange?.({ kind: 'triage', id: 'b-b' });
    await m1.flush();

    assert.equal(calls.filter((c) => c.url === '/api/flywheel/health?detail=full').length, 1);
    assert.equal(calls.filter((c) => c.url === '/api/flywheel/triage?status=deferred').length, 1);
    assert.equal(calls.filter((c) => c.url === '/api/flywheel/triage?status=rejected').length, 1);
    assert.equal(calls.filter((c) => c.url === '/api/flywheel/triage?status=pending').length, 1);
    assert.equal(calls.filter((c) => c.url === '/api/flywheel/triage?status=all').length, 1);

    held.get(dashUrl)?.[0]?.(jsonResp(mkDash(), 200, '"d1"'));
    held.get('/api/flywheel/health?detail=full')?.[0]?.(jsonResp({ enabled: true, detail_full: true, now_ms: 1_700_000_000_000, suites: [] }, 200, '"hf"'));
    held.get('/api/flywheel/triage?status=deferred')?.[0]?.(jsonResp({ items: [] }));
    held.get('/api/flywheel/triage?status=rejected')?.[0]?.(jsonResp({ items: [] }));
    held.get('/api/flywheel/triage?status=pending')?.[0]?.(jsonResp({ items: [] }, 500));
    held.get('/api/flywheel/triage?status=all')?.[0]?.(jsonResp({ items: [{ binding_id: 'b-b', title: 'B', status: 'pending' }] }));
    await m1.flush();
    assert.equal(m1.patches.findLast((p) => p.data !== undefined)?.data?.window, '24h');
    assert.equal(m1.patches.findLast((p) => p.health !== undefined)?.health?.detail_full, true);
    assert.equal(m1.patches.findLast((p) => p.triageDetail !== undefined)?.triageDetail?.bindingId, 'b-b');
    m1.abort();
    unregBadge();
  });

  it('isolates scopes and wipes local snapshots on unmount, store/principal switch, 401, authRequired, L1 clear & sign-out purge', async () => {
    const mkOc = (instanceId: string, principalHash: string, storeId: string) => {
      const idb = idbMod.createIdbStorage({ instanceId, principalHash, storeId, indexedDB: null });
      return { idb, oc: wbMod.createOfflineCache({ idb }) };
    };
    const alice = mkOc('inst-1', 'ph-alice', 'store-a');
    const bob = mkOc('inst-1', 'ph-bob', 'store-a');
    const otherInst = mkOc('inst-2', 'ph-alice', 'store-a');

    // 1. Unmount wipes local in-memory mirror when no offlineCache is attached.
    let hold = false;
    const clientNoOc = {
      fetch: async (url: string) => {
        if (hold) return await new Promise<Response>(() => {});
        return url.includes('/health')
          ? jsonResp({ enabled: true, now_ms: 1_700_000_000_000, suites: [] }, 200, '"h1"')
          : jsonResp(mkDash({ now_ms: 111 }), 200, '"d1"');
      },
    };
    const u1 = mountFakeController(clientNoOc.fetch, { view: 'flywheel' }, undefined, {
      client: clientNoOc,
      offlineCache: null,
      storeId: 'store-a',
    });
    await u1.flush();
    assert.equal(u1.patches.findLast((p) => p.data !== undefined)?.data?.now_ms, 111);
    u1.abort();
    assert.ok(u1.cleared >= 1, 'unmount clears view snapshot');

    hold = true;
    const u2 = mountFakeController(clientNoOc.fetch, { view: 'flywheel' }, undefined, {
      client: clientNoOc,
      offlineCache: null,
      storeId: 'store-a',
    });
    assert.equal(u2.patches[0]!.data, undefined, 'local mirror wiped on unmount');
    u2.abort();

    // 2. Partition isolation + host L1 clearMemory() never resurrects from local mirror.
    const aCalls: Array<{ url: string; inm: string | null }> = [];
    let aStatus = 200;
    const aHeld: Array<{ url: string; resolve: (r: Response) => void }> = [];
    let aHold = false;
    const sharedClient = {
      fetch: async (url: string, init?: RequestInit) => {
        aCalls.push({ url, inm: new Headers(init?.headers).get('if-none-match') });
        if (aHold) return await new Promise<Response>((resolve) => aHeld.push({ url, resolve }));
        if (aStatus === 401) return jsonResp({ error: 'Expired session' }, 401);
        return url.includes('/health')
          ? jsonResp({ enabled: true, now_ms: 1_700_000_000_000, suites: [] }, 200, '"ha"')
          : jsonResp(
              mkDash({
                now_ms: 222,
                verdict: { state: 'needs_you', severity: 'action_needed', needs_you_count: 2, blocking_count: 0, action_needed_count: 2, auto_fixing_count: 0, headline: '2 need you' },
              }),
              200,
              '"da"',
            );
      },
    };
    let badgeSig: import('@imp/core/reactive').ReadonlySignal<import('../index.ts').FlywheelBadgeIndicator | null> | undefined;
    const unregWb = fwMod.registerWorkbenchPlugin({
      client: sharedClient,
      offlineCache: alice.oc,
      registerPlugin(c) {
        badgeSig = c.pageHooks[0].indicator;
        return () => {};
      },
    });

    const ma = mountFakeController(sharedClient.fetch, { view: 'flywheel', selfId: 'alice' }, undefined, {
      client: sharedClient,
      offlineCache: alice.oc,
      storeId: 'store-a',
    });
    await ma.flush();
    assert.equal(badgeSig?.peek()?.count, 2);

    // Bob's cache and mismatched storeId never see Alice's data.
    const mb = mountFakeController(() => new Promise<Response>(() => {}), { view: 'flywheel', selfId: 'bob' }, undefined, {
      offlineCache: bob.oc,
      storeId: 'store-a',
    });
    assert.equal(mb.patches[0]!.data, undefined);
    mb.abort();

    const mWrongStore = mountFakeController(() => new Promise<Response>(() => {}), { view: 'flywheel', selfId: 'alice' }, undefined, {
      offlineCache: alice.oc,
      storeId: 'store-b',
    });
    assert.equal(mWrongStore.patches[0]!.data, undefined, 'storeId mismatch rejects offlineCache L1');
    mWrongStore.abort();

    // Host L1 wipe (clearMemory) prevents local mirror from resurrecting ETag/data.
    alice.oc.clearMemory();
    aCalls.length = 0;
    ma.cbs.onRefresh?.();
    await ma.flush();
    assert.equal(aCalls.find((c) => c.url.includes('/dashboard'))?.inm, null, 'wiped L1 entry not resurrected');
    assert.ok(alice.oc.peekPage(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY));

    // 3. Live store switch clears view synchronously and ignores stale in-flight response.
    aHold = true;
    ma.cbs.onRefresh?.();
    const staleStoreReq = aHeld.find((r) => r.url.includes('/dashboard'))!;
    aHeld.length = 0;
    ma.sync.value = { ...ma.sync.peek(), storeId: 'store-b', lastSeq: 1 };
    assert.equal(ma.patches.at(-1)?.data, null, 'store switch wipes view synchronously');
    assert.equal(ma.patches.at(-1)?.health, null);
    assert.equal(badgeSig?.peek(), null, 'store switch clears shared badge');
    staleStoreReq.resolve(jsonResp(mkDash({ now_ms: 999 }), 200, '"stale"'));
    await ma.flush();
    assert.equal(ma.patches.findLast((p) => p.data !== undefined)?.data, null, 'stale store-a response ignored');
    for (const r of aHeld) {
      r.resolve(r.url.includes('/health') ? jsonResp({ enabled: true, now_ms: 333, suites: [] }) : jsonResp(mkDash({ now_ms: 333 })));
    }
    aHeld.length = 0;
    await ma.flush();
    assert.equal(ma.patches.findLast((p) => p.data !== undefined)?.data?.now_ms, 333);

    // 4. Live principal switch (selfId alice -> bob) clears view and ignores stale alice response.
    ma.cbs.onRefresh?.();
    const staleAliceReq = aHeld.find((r) => r.url.includes('/dashboard'))!;
    aHeld.length = 0;
    ma.emitParams({ view: 'flywheel', selfId: 'bob' });
    assert.equal(ma.patches.at(-1)?.data, null, 'principal switch wipes view synchronously');
    staleAliceReq.resolve(jsonResp(mkDash({ now_ms: 888 })));
    await ma.flush();
    assert.equal(ma.patches.findLast((p) => p.data !== undefined)?.data, null, 'stale alice response ignored');
    aHold = false;
    for (const r of aHeld) {
      r.resolve(r.url.includes('/health') ? jsonResp({ enabled: true, now_ms: 444, suites: [] }) : jsonResp(mkDash({ now_ms: 444 })));
    }
    aHeld.length = 0;
    await ma.flush();
    assert.equal(ma.patches.findLast((p) => p.data !== undefined)?.data?.now_ms, 444);

    // 5. HTTP 401 wipes view, local mirror, and host offlineCache L1 via handleAuthRequired.
    aStatus = 401;
    ma.cbs.onRefresh?.();
    await ma.flush();
    assert.equal(ma.patches.findLast((p) => p.data !== undefined)?.data, null);
    assert.equal(ma.patches.findLast((p) => p.error !== undefined)?.error, 'Expired session');
    assert.equal(alice.oc.peekPage(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), null, '401 wipes offlineCache L1');

    // 6. sync.authRequired = true wipes synchronously; purgeInstance isolates other instance.
    aStatus = 200;
    ma.sync.value = { ...ma.sync.peek(), storeId: 'store-a', lastSeq: 2 };
    await ma.flush();
    assert.equal(ma.patches.findLast((p) => p.data !== undefined)?.data?.now_ms, 222);

    const mOther = mountFakeController(
      async (url) => (url.includes('/health') ? jsonResp({ enabled: true, now_ms: 777, suites: [] }) : jsonResp(mkDash({ now_ms: 777 }))),
      { view: 'flywheel' },
      undefined,
      { offlineCache: otherInst.oc, storeId: 'store-a' },
    );
    await mOther.flush();
    assert.equal(mOther.patches.findLast((p) => p.data !== undefined)?.data?.now_ms, 777);

    await idbMod.purgeInstance('inst-1', { indexedDB: null });
    assert.equal(ma.patches.at(-1)?.data, null, 'purgeInstance wipes matching instance');
    assert.equal(mOther.patches.findLast((p) => p.data !== undefined)?.data?.now_ms, 777, 'other instance untouched');

    mOther.sync.value = { ...mOther.sync.peek(), authRequired: true };
    assert.equal(mOther.patches.at(-1)?.data, null, 'authRequired wipes synchronously');
    assert.equal(mOther.patches.at(-1)?.error, 'Sign in required.');

    ma.abort();
    mOther.abort();
    unregWb();
    assert.equal(badgeSig?.peek(), null);
    for (const h of [alice, bob, otherInst]) {
      h.oc.dispose();
      h.idb.close();
    }
  });

  it('builds grouped Operator Controls model across healthy, paused, breaker, backoff, blocked, null, offline & busy states', () => {
    const build = fwRenderMod.buildFlywheelControlsModel;
    assert.equal(typeof build, 'function', 'buildFlywheelControlsModel is exported from flywheel_render.ts');
    const now = 1_700_000_000_000;
    const baseOpts = {
      health: {
        enabled: true,
        now_ms: now,
        ratchet_warn_pct: 80,
        open_triage_count: 0,
        suites: [
          {
            suite_id: 'arch-oss',
            enabled: true,
            configured: true,
            freshness: { state: 'current', label: 'Current', fix_promoted_since_run: false },
          },
          {
            suite_id: 'eff',
            enabled: true,
            configured: true,
            freshness: { state: 'stale', label: 'Stale', fix_promoted_since_run: false },
          },
          {
            suite_id: 'old-suite',
            enabled: false,
            configured: false,
            freshness: { state: 'retired', label: 'Retired', fix_promoted_since_run: false },
          },
        ],
      } as unknown as import('../index.ts').FlywheelHealthData,
      healthUnavailable: false,
      healthRunningSuite: null,
      hasControl: true,
      hasRunHealth: true,
      hasOpenResolved: true,
      offline: false,
      busyKey: null,
      actionError: null,
      loading: false,
      revalidating: false,
      fetchedAtMs: now - 3_000,
      nowMs: now,
      includeView: true,
      executor: 'all',
      source: 'all',
    };

    // 1. Healthy active pipeline in execution order (1 Dispatch, 2 Submit, 3 Promote), zero Kick jargon.
    const healthyDash = mkDash({
      summary: {
        ...mkDash().summary,
        working: 13,
        ready: 2,
        approved: 0,
        submitted: 2,
        live_promoted_rev: 1000000412,
        promoting_target_tip: 1000000419,
      },
      lane_health: {
        circuit_breaker: { state: 'closed', label: 'OK', parked_count: 0, circuit_open: false, external_pause_active: false },
        submit_lane: { state: 'idle', paused: false, queued: 0 },
        promote_lane: { state: 'promoting', paused: false, promoting: 2, target_tip: 1000000419, live_promoted_rev: 1000000412 },
      },
    });
    const healthy = build({ ...baseOpts, data: healthyDash });
    assert.deepEqual(healthy.notices, []);
    assert.equal(healthy.breaker, null);
    assert.deepEqual(
      healthy.stages.map((s) => [s.step, s.id, s.title, s.statusLabel, s.statusTone]),
      [
        [1, 'dispatch', 'Dispatch', '13 working', 'ok'],
        [2, 'submit', 'Submit', 'Idle', 'ok'],
        [3, 'promote', 'Promote', 'To @1000000419', 'accent'],
      ],
    );
    assert.deepEqual(
      healthy.stages.map((s) => s.actions.map((a) => [a.cmd, a.label, a.disabled, a.variant])),
      [
        [['pause_dispatch', 'Pause', false, 'default']],
        [
          ['kick_submit', 'Run now', false, 'default'],
          ['pause_submit', 'Pause', false, 'default'],
        ],
        [
          ['kick_promote', 'Run now', false, 'default'],
          ['pause_promote', 'Pause', false, 'default'],
        ],
      ],
    );
    assert.equal(/\bkick\b/i.test(healthy.pipelineNote), false);
    assert.equal(healthy.checks.length, 2);
    assert.equal(healthy.checks[0]?.action.cmd, 'run_due_health');
    assert.equal(healthy.checks[0]?.action.label, 'Run due');
    assert.match(healthy.checks[0]?.description ?? '', /1 of 2/);
    assert.equal(healthy.checks[1]?.action.cmd, 'open_resolved');
    assert.equal(healthy.checks[1]?.action.label, 'View (2)');
    assert.match(healthy.checks[1]?.description ?? '', /1 snoozed · 1 dismissed/);
    assert.equal(healthy.refresh?.action.cmd, 'refresh');
    assert.equal(healthy.refresh?.description, 'Updated just now.');
    // Age bucketing keeps dirty-gate sig stable across sub-15s ticks.
    assert.equal(build({ ...baseOpts, data: healthyDash, nowMs: now + 5_000 }).sig, healthy.sig);
    // Desktop popover omits mobile refresh row.
    assert.equal(build({ ...baseOpts, data: healthyDash, includeView: false }).refresh, null);

    // 2. Manual pause sets circuit_open=true + state='paused' on the backend: MUST NOT show Reset breaker.
    const manualPause = build({
      ...baseOpts,
      data: mkDash({
        lane_health: {
          circuit_breaker: { state: 'paused', label: 'Paused', parked_count: 0, circuit_open: true, external_pause_active: true },
          submit_lane: { state: 'paused', paused: true, queued: 3 },
          promote_lane: { state: 'paused', paused: true, promoting: 1 },
        },
      }),
    });
    assert.equal(manualPause.breaker, null, 'manual pause must not surface a false breaker-reset callout');
    assert.equal(manualPause.stages[0]?.statusLabel, 'Paused');
    assert.equal(manualPause.stages[0]?.statusTone, 'warn');
    assert.equal(manualPause.stages[0]?.actions[0]?.cmd, 'resume_dispatch');
    assert.equal(manualPause.stages[0]?.actions[0]?.variant, 'primary');
    assert.equal(manualPause.stages[1]?.actions[0]?.disabled, true, 'paused submit disables Run now');
    assert.match(manualPause.stages[1]?.description ?? '', /3 waiting.*Resume to enable Run now/);
    assert.equal(manualPause.stages[1]?.actions[1]?.cmd, 'resume_submit');
    assert.equal(manualPause.stages[1]?.actions[1]?.variant, 'primary');
    assert.equal(manualPause.stages[2]?.actions[0]?.disabled, true, 'paused promote disables Run now');
    assert.match(manualPause.stages[2]?.description ?? '', /1 waiting.*Resume to enable Run now/);

    // 3. Truly tripped breaker (open & paused_breaker_open) pins danger callout.
    for (const [state, paused, expectedStatus] of [
      ['open', false, 'Breaker open'],
      ['paused_breaker_open', true, 'Paused · Open'],
    ] as const) {
      const tripped = build({
        ...baseOpts,
        data: mkDash({
          lane_health: {
            circuit_breaker: { state, label: 'Open', parked_count: 2, circuit_open: true, external_pause_active: paused },
            submit_lane: { state: 'idle', paused: false, queued: 0 },
            promote_lane: { state: 'idle', paused: false, promoting: 0 },
          },
        }),
      });
      assert.equal(tripped.breaker?.action.cmd, 'reset_breaker');
      assert.equal(tripped.breaker?.action.variant, 'danger');
      assert.match(tripped.breaker?.description ?? '', /2 parked/);
      assert.equal(tripped.stages[0]?.statusLabel, expectedStatus);
      assert.equal(tripped.stages[0]?.statusTone, 'danger');
    }

    // 4. Backoff, baseline red, and blocked culprit states.
    const backoff = build({
      ...baseOpts,
      data: mkDash({
        lane_health: {
          circuit_breaker: { state: 'closed', label: 'OK', parked_count: 0 },
          submit_lane: { state: 'backoff', paused: false, queued: 1, backoff_until_ms: now + 125_000 },
          promote_lane: { state: 'blocked', paused: false, promoting: 1, blocked_culprit_rev: 991 },
        },
      }),
    });
    assert.equal(backoff.stages[1]?.statusLabel, 'Backoff');
    assert.equal(backoff.stages[1]?.actions[0]?.label, 'Retry now');
    assert.equal(backoff.stages[1]?.actions[0]?.variant, 'primary');
    assert.match(backoff.stages[1]?.description ?? '', /2m 5s/);
    assert.equal(backoff.stages[2]?.statusLabel, 'Blocked');
    assert.equal(backoff.stages[2]?.statusTone, 'danger');
    assert.match(backoff.stages[2]?.description ?? '', /@991.*Promote lane.*override/i);

    const red = build({
      ...baseOpts,
      data: mkDash({
        lane_health: {
          submit_lane: { state: 'baseline_red', paused: false, queued: 2, baseline_red: { rev: 500 } },
        },
      }),
    });
    assert.equal(red.stages[1]?.statusLabel, 'Baseline red');
    assert.equal(red.stages[1]?.statusTone, 'danger');

    // 5. Null data reports Unknown honestly (never fake Active/Idle).
    const empty = build({ ...baseOpts, data: null, health: null, fetchedAtMs: null });
    assert.deepEqual(
      empty.stages.map((s) => [s.statusLabel, s.statusTone]),
      [
        ['Unknown', 'neutral'],
        ['Unknown', 'neutral'],
        ['Unknown', 'neutral'],
      ],
    );
    assert.equal(empty.checks.length, 1);
    assert.equal(empty.checks[0]?.action.disabled, false);

    // 6. Offline, read-only, error notice & busy labels.
    const offline = build({ ...baseOpts, data: healthyDash, offline: true, actionError: 'Control HTTP 409' });
    assert.deepEqual(offline.notices.map((n) => n.kind), ['offline', 'error']);
    assert.match(offline.notices[0]?.text ?? '', /Needs connection/);
    assert.equal(offline.stages.every((s) => s.actions.every((a) => a.disabled)), true);
    assert.equal(offline.checks[0]?.action.disabled, true);
    assert.equal(offline.checks[1]?.action.disabled, false, 'resolved triage remains inspectable offline');
    assert.equal(offline.refresh?.action.disabled, false, 'refresh remains enabled offline to retry');

    const readonly = build({ ...baseOpts, data: healthyDash, hasControl: false, healthUnavailable: true });
    assert.deepEqual(readonly.notices.map((n) => n.kind), ['readonly']);
    assert.equal(readonly.stages.every((s) => s.actions.every((a) => a.disabled)), true);
    assert.equal(readonly.checks[0]?.action.disabled, true);

    const busy = build({
      ...baseOpts,
      data: healthyDash,
      busyKey: 'control:pause_train:submit',
      healthRunningSuite: '__due__',
      revalidating: true,
    });
    assert.equal(busy.stages[1]?.actions[0]?.disabled, true, 'Run now disabled while pause is in flight');
    assert.equal(busy.stages[1]?.actions[1]?.label, 'Pausing…');
    assert.equal(busy.stages[1]?.actions[1]?.disabled, true);
    assert.equal(busy.checks[0]?.action.label, 'Running…');
    assert.equal(busy.checks[0]?.action.disabled, true);
    assert.equal(busy.refresh?.description, 'Syncing…');
    assert.equal(busy.refresh?.action.label, 'Refresh');
    assert.equal(busy.refresh?.action.busy, true);
    assert.equal(busy.refresh?.action.disabled, true);
    const quietBusy = build({ ...baseOpts, data: healthyDash, revalidating: true, revalidatingVisible: false });
    assert.equal(quietBusy.refresh?.description, 'Updated just now.');
    assert.equal(quietBusy.refresh?.action.label, 'Refresh');
    assert.equal(quietBusy.refresh?.action.busy, false);
    assert.equal(quietBusy.refresh?.action.disabled, true);

    // 7. Zero resolved triage hides the Snoozed & dismissed row.
    const noResolved = build({
      ...baseOpts,
      data: mkDash({
        triage_counts: { pending: 0, fixing: 0, snoozed: 0, dismissed: 0 },
      }),
    });
    assert.deepEqual(noResolved.checks.map((c) => c.action.cmd), ['run_due_health']);
  });

  it('debounces revalidatingVisible on fast SSE/manual revalidations and preserves live fromCache on same snapshot', async (t) => {
    t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: 1_700_000_000_000 });
    let deltaListener: ((ev: unknown) => void) | null = null;
    const held: Array<(r: Response) => void> = [];
    let hold = false;
    const h = mountFakeController(
      async (url) => {
        if (url.includes('/health')) return jsonResp({ enabled: true, now_ms: 1_700_000_000_000, suites: [] }, 200, '"h1"');
        if (hold) return await new Promise<Response>((res) => held.push(res));
        return jsonResp(mkDash(), 200, '"d1"');
      },
      { view: 'flywheel', window: '6h' },
      undefined,
      {
        offlineCache: null,
        subscribeScopedDelta: (_f, fn) => { deltaListener = fn; return () => { deltaListener = null; }; },
      },
    );
    const flushRaf = async () => {
      const p = h.flush();
      for (let i = 0; i < 12; i += 1) {
        t.mock.timers.tick(0);
        await Promise.resolve();
      }
      await p;
    };
    const drain = async (ms: number) => {
      t.mock.timers.tick(ms);
      for (let i = 0; i < 6; i += 1) await Promise.resolve();
    };
    try {
      await flushRaf();
      assert.equal(h.patches.findLast((p) => p.fromCache !== undefined)?.fromCache, false);
      await drain(fwMod.FLYWHEEL_SSE_MIN_INTERVAL_MS + 100);

      // 1. Fast SSE revalidation (100ms < 300ms): never sets revalidatingVisible=true or flips fromCache=true.
      hold = true;
      h.patches.length = 0;
      deltaListener!({ kind: 'delta', storeId: 's', ops: [{ kind: 'emit_event', eventKind: 'flywheel.tick', target: 'task:1' }] });
      await drain(fwMod.FLYWHEEL_SSE_DEBOUNCE_MS + 10);
      await flushRaf();
      assert.equal(held.length, 1);
      assert.equal(h.patches.findLast((p) => p.revalidating !== undefined)?.revalidating, true);
      assert.equal(h.patches.findLast((p) => p.revalidatingVisible !== undefined)?.revalidatingVisible, false);
      assert.equal(h.patches.some((p) => p.fromCache === true), false, 'same-snapshot live SSE must not flip fromCache=true');
      await drain(100);
      await flushRaf();
      assert.equal(h.patches.some((p) => p.revalidatingVisible === true), false, 'sub-threshold SSE stays quiet');
      held.shift()!(new Response(null, { status: 304, headers: { etag: '"d1"' } }));
      await flushRaf();
      await drain(500);
      await flushRaf();
      assert.equal(h.patches.some((p) => p.revalidatingVisible === true), false, 'cancelled timer never leaks after settle');
      assert.equal(h.patches.findLast((p) => p.revalidating !== undefined)?.revalidating, false);

      // 2. Slow manual refresh (>= 300ms): starts quiet, reveals revalidatingVisible=true, clears on settle.
      h.patches.length = 0;
      h.cbs.onRefresh?.();
      await flushRaf();
      assert.equal(held.length, 1);
      assert.equal(h.patches.some((p) => p.revalidatingVisible === true), false);
      assert.equal(h.patches.some((p) => p.fromCache === true), false);
      await drain(320);
      await flushRaf();
      assert.equal(h.patches.findLast((p) => p.revalidatingVisible !== undefined)?.revalidatingVisible, true);
      held.shift()!(new Response(null, { status: 304, headers: { etag: '"d1"' } }));
      await flushRaf();
      assert.equal(h.patches.findLast((p) => p.revalidating !== undefined)?.revalidating, false);
      assert.equal(h.patches.findLast((p) => p.revalidatingVisible !== undefined)?.revalidatingVisible, false);

      // 3. Switching to a different cached window still reports fromCache=true honestly.
      hold = false;
      h.cbs.onSelectWindow?.('24h');
      await flushRaf();
      hold = true;
      h.patches.length = 0;
      h.cbs.onSelectWindow?.('6h');
      await flushRaf();
      assert.equal(h.patches.some((p) => p.fromCache === true), true, 'different cached facet stays honest fromCache=true');
      held.shift()!(new Response(null, { status: 304, headers: { etag: '"d1"' } }));
      await flushRaf();
      assert.equal(h.patches.findLast((p) => p.fromCache !== undefined)?.fromCache, false);
    } finally {
      h.abort();
      t.mock.timers.reset();
    }
  });

  it('task-353: applies 0ms optimistic controls, unbound health findings & imp-triage-sync with 500/409 rollback and re-sync', async () => {
    const held: Array<{ url: string; body: Record<string, unknown>; resolve: (r: Response) => void }> = [];
    let dashGets = 0, healthGets = 0;
    const mkHealth = () => ({
      enabled: true,
      now_ms: 1_700_000_000_000,
      suites: [
        { suite_id: 's-1', label: 'Coord', status: 'warn', open_violations: [{ fingerprint: 'fp-1', gate_id: 'g1', summary: 'Missing edge' }] },
        { suite_id: 's-old', label: 'Old', status: 'retired', open_violations: [] },
      ],
    });
    const dash = mkDash({
      attention_items: [
        {
          subject: 'task:task-p1', kind: 'parked' as const, severity: 'blocking' as const, priority: 1,
          title: 'Parked one', detail: 'retry cap', blocks_count: 0, age_ms: 1000,
          primary_action: 'unpark_task', task_id: 'task-p1',
        },
        {
          subject: 'binding:b-sync', kind: 'triage' as const, severity: 'action_needed' as const, priority: 1,
          title: 'Sync finding', detail: 'd', blocks_count: 0, age_ms: 1000,
          primary_action: 'accept_triage', binding_id: 'b-sync', expected_revision: 'r1',
        },
      ],
      attention_items_total: 2,
      summary: { ...mkDash().summary, needs_you_count: 2, blocking_count: 1, action_needed_count: 1, pending_triage_count: 1 },
      lane_health: {
        submit_lane: { state: 'idle', paused: false, queued: 0 },
        circuit_breaker: { state: 'closed', circuit_open: false, parked_count: 1, parked_items: [{ task_id: 'task-p1', title: 'Parked one', reason: 'cap' }] },
      },
    } as never);
    const h = mountFakeController(async (url, init) => {
      if (init?.method === 'POST') {
        const body = JSON.parse(String(init.body ?? '{}')) as Record<string, unknown>;
        return await new Promise<Response>((resolve) => held.push({ url, body, resolve }));
      }
      if (url.startsWith('/api/flywheel/health')) { healthGets++; return jsonResp(mkHealth()); }
      dashGets++;
      return jsonResp(dash);
    }, { view: 'flywheel' });
    await h.flush();
    const curData = () => h.patches.findLast((p) => p.data !== undefined)?.data ?? null;
    const curHealth = () => h.patches.findLast((p) => p.health !== undefined)?.health ?? null;
    const subjects = () => (curData()?.attention_items ?? []).map((i) => i.subject);
    assert.deepEqual(subjects(), ['task:task-p1', 'binding:b-sync']);

    // 1. unpark_task + pause_train apply independently at 0ms; 500 rolls back unpark without reload, 409 rolls back pause & reloads.
    h.cbs.onControl?.({ action: 'unpark_task', task_id: 'task-p1', expected_version: 1 });
    h.cbs.onControl?.({ action: 'unpark_task', task_id: 'task-p1', expected_version: 1 });
    h.cbs.onControl?.({ action: 'pause_train', lane: 'submit' });
    assert.equal(held.length, 2, 'double-tap unpark deduped; sibling pause_train runs independently');
    assert.deepEqual(subjects(), ['binding:b-sync']);
    assert.equal(curData()?.lane_health?.circuit_breaker?.parked_count, 0);
    assert.equal(curData()?.lane_health?.submit_lane?.paused, true);
    const dg0 = dashGets;
    held.shift()!.resolve(jsonResp({ ok: false, error: 'boom' }, 500));
    await h.flush();
    assert.deepEqual(subjects(), ['task:task-p1', 'binding:b-sync'], '500 restores unparked row');
    assert.equal(curData()?.lane_health?.submit_lane?.paused, true, 'sibling pause stays optimistic');
    assert.equal(dashGets, dg0, '500 does not force reload');
    held.shift()!.resolve(jsonResp({ ok: false, error: 'stale' }, 409));
    await h.flush();
    assert.equal(curData()?.lane_health?.submit_lane?.paused, false, '409 restores pause_train');
    assert.ok(dashGets > dg0, '409 triggers fresh reload');

    // 2. archive_retired_suite & unbound finding action apply at 0ms and roll back on 500/409.
    h.cbs.onControl?.({ action: 'archive_retired_suite', suite_id: 's-old' });
    h.cbs.onTriageFinding?.({ kind: 'unbound', suiteId: 's-1', fingerprints: ['fp-1'], action: 'accept' });
    assert.deepEqual(curHealth()?.suites.map((s) => s.suite_id), ['s-1']);
    assert.equal(curHealth()?.suites[0]?.open_violations[0]?.resolution?.triage_status, 'accepted');
    const hg0 = healthGets;
    held.shift()!.resolve(jsonResp({ ok: false, error: 'err' }, 500));
    await h.flush();
    assert.deepEqual(curHealth()?.suites.map((s) => s.suite_id), ['s-1', 's-old']);
    assert.equal(curHealth()?.suites[0]?.open_violations[0]?.resolution?.triage_status, 'accepted');
    held.shift()!.resolve(jsonResp({ ok: false, error: 'conflict' }, 409));
    await h.flush();
    assert.equal(curHealth()?.suites[0]?.open_violations[0]?.resolution, undefined);
    assert.ok(healthGets > hg0, '409 reloads health');

    // 3. Cross-plugin imp-triage-sync hides at 0ms, ignores other stores, and rolls back cleanly.
    const emitSync = (detail: Record<string, unknown>) =>
      h.doc.dispatchEvent({ type: fwMod.FLYWHEEL_TRIAGE_SYNC_EVENT, detail } as unknown as Event);
    emitSync({ kind: 'pending', id: 'b-sync', action: 'accept', storeId: 'other', source: 'tasks' });
    assert.deepEqual(subjects(), ['task:task-p1', 'binding:b-sync']);
    emitSync({ kind: 'pending', id: 'b-sync', action: 'accept', storeId: 's', source: 'tasks' });
    assert.deepEqual(subjects(), ['task:task-p1']);
    emitSync({ kind: 'rollback', id: 'b-sync', action: 'accept', storeId: 's', source: 'tasks' });
    assert.deepEqual(subjects(), ['task:task-p1', 'binding:b-sync']);
    h.abort();
  });

  it('uses subscribeScopedDelta + storeEpoch + chromeSummary.seq (ignoring raw lastSeq) and preserves offline lastSyncedAt', async (t) => {
    let dashGets = 0;
    let capturedFilter: ScopedDeltaFilter | null = null;
    let deltaListener: ((ev: ScopedDeltaEvent) => void) | null = null;
    let unsubCalls = 0;
    const savedSeqs: Array<number | undefined> = [];
    const fakeOc: FlywheelOfflineCacheLike = {
      async getPage() { return null; },
      async putPage(input) {
        if (input.key === fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY) savedSeqs.push(input.asOfSeq);
        return true;
      },
    };
    const chromeSummary = reactiveMod.signal({
      seq: 42, storeId: 's', waitingCount: 0, waitingForMeCount: 0, openApprovals: 0, activeTasks: 1, tasks: null,
    });

    t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: 1_700_000_000_000 });
    const drain = async (ms = 0) => {
      if (ms > 0) t.mock.timers.tick(ms);
      for (let i = 0; i < 8; i += 1) {
        await Promise.resolve();
        t.mock.timers.tick(0);
      }
    };

    const h = mountFakeController(
      async (url) => {
        if (url.includes('/health')) return jsonResp({ enabled: true, now_ms: 100, suites: [] });
        dashGets += 1;
        return jsonResp(mkDash({ now_ms: 100 + dashGets }));
      },
      { view: 'flywheel' },
      undefined,
      {
        offlineCache: fakeOc,
        chromeSummary,
        subscribeScopedDelta(filter, listener) {
          capturedFilter = filter;
          deltaListener = listener;
          return () => { unsubCalls += 1; deltaListener = null; };
        },
      },
    );
    const flushRaf = async () => {
      const p = h.flush();
      for (let i = 0; i < 12; i += 1) {
        t.mock.timers.tick(0);
        await Promise.resolve();
      }
      await p;
    };

    try {
      await flushRaf();
      assert.equal(dashGets, 1);
      assert.deepEqual(savedSeqs, [42], 'snapshot asOfSeq uses chromeSummary.seq instead of sync.lastSeq');
      assert.ok(capturedFilter, 'standalone widget subscribes via ctx.subscribeScopedDelta');
      assert.ok(capturedFilter!.excludePrefixes?.includes('agent:'), 'excludes agent: heartbeats');
      assert.equal(capturedFilter!.excludePrefixes?.includes('state:'), false, 'keeps state: dispatch IDs unexcluded');
      assert.ok(capturedFilter!.prefixes?.includes('state:agent:lead:swarm.task_dispatch.pause'));
      assert.ok(capturedFilter!.tags?.includes('flywheel_binding'));
      assert.ok(capturedFilter!.eventKinds?.includes('flywheel.'));
      assert.ok(capturedFilter!.eventKinds?.includes('trace.flywheel_triage'));

      // 1. Raw sync.lastSeq + live lastSyncedAt bumps trigger ZERO dashboard fetches or stale-clock writes.
      for (let i = 2; i <= 25; i += 1) {
        h.sync.value = { ...h.sync.peek(), lastSeq: i, lastSyncedAt: 9_999_000 + i };
      }
      await drain(fwMod.FLYWHEEL_SSE_DEBOUNCE_MS + fwMod.FLYWHEEL_SSE_MIN_INTERVAL_MS + 100);
      await flushRaf();
      assert.equal(dashGets, 1, 'raw sync.lastSeq bumps must cause 0 standalone dashboard refetches');
      assert.equal(
        h.patches.findLast((p) => p.lastSyncedAtMs !== undefined)?.lastSyncedAtMs,
        1_700_000_000_000,
        'live sync.lastSyncedAt is ignored in favor of fetchedAtMs',
      );

      // 2. Scoped Flywheel delta triggers a coalesced refresh.
      deltaListener!({
        kind: 'delta',
        storeId: 's',
        ops: [{ kind: 'emit_event', eventKind: 'trace.flywheel_triage', target: 'flywheel_binding:b1' }],
      });
      await drain(fwMod.FLYWHEEL_SSE_DEBOUNCE_MS + 50);
      await flushRaf();
      assert.equal(dashGets, 2, 'scoped Flywheel delta triggers dashboard refresh');

      // 3. Offline staleness preserves sync.lastSyncedAt on transition and subsequent offline update.
      h.sync.value = { ...h.sync.peek(), phase: 'offline', lastSyncedAt: 1_699_999_900_000 };
      await flushRaf();
      assert.equal(h.patches.findLast((p) => p.lastSyncedAtMs !== undefined)?.lastSyncedAtMs, 1_699_999_900_000);
      h.sync.value = { ...h.sync.peek(), phase: 'offline', lastSyncedAt: 1_699_999_950_000 };
      await flushRaf();
      assert.equal(h.patches.findLast((p) => p.lastSyncedAtMs !== undefined)?.lastSyncedAtMs, 1_699_999_950_000);

      // 4. First storeEpoch undefined -> 1 reset wipes synchronously and reloads.
      h.sync.value = { ...h.sync.peek(), phase: 'live', storeEpoch: 1 };
      assert.equal(h.patches.at(-1)?.data, null, 'storeEpoch undefined -> 1 wipes stale view synchronously');
      await flushRaf();
      assert.ok(dashGets >= 3, 'storeEpoch undefined -> 1 reloads dashboard');
    } finally {
      h.abort();
      t.mock.timers.reset();
    }
    assert.equal(unsubCalls, 1, 'abort unsubscribes scoped delta listener');
  });

  it('builds ordered 5-stage pipeline model with problem-only health tones, KPI explain & 1x5 chevron CSS', async () => {
    const renderMod = await import('../flywheel_render.ts');
    assert.equal(typeof renderMod.buildFlywheelPipelineStages, 'function');

    const rich = renderMod.buildFlywheelPipelineStages(
      mkDash({
        window: '6h',
        summary: {
          ...mkDash().summary,
          queued: 9_999,
          ready: 9_990,
          dag_waiting: 5,
          attention_blocked: 3,
          stopped: 1,
          working: 9,
          in_review: 2,
          in_flight: 11,
          approved: 0,
          approved_in_batch: 0,
          approved_waiting_batch: 0,
          submitted: 4,
          promoting_target_tip: 520,
          live_promoted_rev: 512,
          landed_in_window: 1_234,
          landed_today_local: 39,
          changes_per_hr: 2,
          closed_no_change_in_window: 3,
          bottleneck_stage: 'in_review',
          bottleneck_reason: 'review queue depth',
        },
      }),
    );
    assert.deepEqual(
      rich.map((s) => [s.step, s.id, s.label, s.countText, s.state, s.bottleneck, s.tone, s.statusLabel]),
      [
        [1, 'queued', 'Queued', '9,999', 'active', false, 'danger', '3 blocked'],
        [2, 'in_flight', 'In Flight', '11', 'active', true, 'warn', 'Bottleneck'],
        [3, 'approved', 'Approved', '0', 'idle', false, 'neutral', null],
        [4, 'promoting', 'Promoting', '4', 'active', false, 'neutral', null],
        [5, 'landed', 'Landed (6h)', '1,234', 'active', false, 'neutral', null],
      ],
    );
    assert.equal(rich[0]?.sub, '9990 ready · 5 on deps · 3 blocked · 1 stopped');
    assert.equal(
      rich[0]?.ariaLabel,
      'Stage 1 of 5, Queued: 9,999 (9990 ready · 5 on deps · 3 blocked · 1 stopped) · 3 queued tasks blocked or parked',
    );
    assert.equal(rich[1]?.ariaLabel, 'Stage 2 of 5, In Flight: 11 (9 working · 2 review) · Bottleneck: review queue depth');
    assert.equal(rich[2]?.ariaLabel, 'Stage 3 of 5, Approved: 0 (None waiting)');
    assert.equal(rich[3]?.sub, 'to @520');
    assert.equal(rich[3]?.ariaLabel, 'Stage 4 of 5, Promoting: 4 (to @520 · live @512)');
    assert.equal(rich[4]?.ariaLabel, 'Stage 5 of 5, Landed (6h): 1,234 (2/hr · 39 today · +3 no-change)');

    // Healthy active (incl. dag_waiting, stopped, active submit/promote, landed) and idle stages stay calm neutral.
    const healthyDash = mkDash({
      summary: {
        ...mkDash().summary,
        queued: 8,
        ready: 0,
        dag_waiting: 7,
        attention_blocked: 0,
        stopped: 1,
        working: 4,
        in_review: 1,
        in_flight: 5,
        approved: 1,
        approved_in_batch: 1,
        submitted: 3,
        promoting_target_tip: 520,
        live_promoted_rev: 512,
        landed_in_window: 86,
        bottleneck_stage: null,
        bottleneck_reason: null,
      },
      lane_health: {
        circuit_breaker: { state: 'closed', label: 'OK', parked_count: 0, parked_items: [], circuit_open: false },
        submit_lane: { state: 'verifying', paused: false, queued: 1, consecutive_errors: 0, last_error: null },
        promote_lane: { state: 'promoting', paused: false, promoting: 3, live_promoted_rev: 512, target_tip: 520, last_error: null },
        merge_train: { batches_assembled: 10, batches_submitted: 4, batches_promoted: 4, pass_pct: 40 },
      },
    });
    const healthy = renderMod.buildFlywheelPipelineStages(healthyDash);
    assert.deepEqual(healthy.map((s) => [s.tone, s.statusLabel, s.statusDetail]), [
      ['neutral', null, null],
      ['neutral', null, null],
      ['neutral', null, null],
      ['neutral', null, null],
      ['neutral', null, null],
    ]);
    const healthyExplain = renderMod.buildKpiExplainContent(healthyDash, 'landed', null);
    assert.equal(healthyExplain.status?.tone, 'neutral');
    assert.ok(healthyExplain.rows.some((r) => r.label === 'Stage health' && /Healthy/i.test(r.value)));

    // Warn signals: manual dispatch pause (circuit_open + state=paused is NOT tripped), stale executor,
    // submit backoff/pause/1-2 errors, promote pause & active transient error, and >45m ready stall.
    const now = 1_700_000_000_000;
    const warnDash = mkDash({
      now_ms: now,
      summary: {
        ...healthyDash.summary,
        queued: 2,
        ready: 2,
        dag_waiting: 0,
        stopped: 0,
        oldest_ready_age_ms: 50 * 60_000,
        approved: 0,
        approved_in_batch: 0,
        submitted: 2,
      },
      executors: [{ id: 'ext', label: 'Ext', available: true, stale: true, active_count: 1, landed_count: 0, changes_per_hr: 0 }],
      lane_health: {
        circuit_breaker: { state: 'paused', label: 'Paused', parked_count: 0, circuit_open: true, external_pause_active: true },
        submit_lane: { state: 'backoff', paused: false, queued: 0, backoff_until_ms: now + 120_000, consecutive_errors: 2, last_error: 'rpc timeout' },
        promote_lane: { state: 'paused', paused: true, pause_reason: 'maintenance', promoting: 2, last_error: 'stage lock busy' },
      },
    });
    const warned = renderMod.buildFlywheelPipelineStages(warnDash);
    assert.deepEqual(warned.map((s) => [s.id, s.tone, s.statusLabel]), [
      ['queued', 'warn', 'Paused'],
      ['in_flight', 'warn', 'Stale'],
      ['approved', 'warn', 'Backoff'],
      ['promoting', 'warn', 'Paused'],
      ['landed', 'neutral', null],
    ]);
    assert.match(warned[0]!.statusDetail!, /Dispatch paused.*50m/);
    assert.match(warned[2]!.statusDetail!, /backoff \(2m left\).*2 consecutive errors/i);
    assert.match(warned[3]!.statusDetail!, /Promote lane paused: maintenance.*stage lock busy/);
    assert.equal(renderMod.buildKpiExplainContent(warnDash, 'approved', null).status?.tone, 'warn');

    // Ready stall alone (unpaused), submit pause, and idle stale promote last_error (no ghost warning).
    const stallStages = renderMod.buildFlywheelPipelineStages(
      mkDash({
        now_ms: now,
        summary: { ...warnDash.summary, submitted: 0 },
        lane_health: {
          circuit_breaker: { state: 'closed', label: 'OK', parked_count: 0 },
          submit_lane: { state: 'paused', paused: true, queued: 0 },
          promote_lane: { state: 'idle', paused: false, promoting: 0, last_error: 'old transient error' },
        },
      }),
    );
    assert.deepEqual(
      [stallStages[0], stallStages[2], stallStages[3]].map((s) => [s!.tone, s!.statusLabel]),
      [['warn', 'Stalled'], ['warn', 'Paused'], ['neutral', null]],
    );

    // Danger signals (never masked by pause): open breaker, in-flight blocked/parked (deduped, ignoring dep waits),
    // baseline_red, >=3 consecutive submit errors, promote blocked culprit & rollback state; long errors clipped.
    const longErr = `canary\nfailed ${'x'.repeat(200)}`;
    const dangerDash = mkDash({
      now_ms: now,
      summary: { ...healthyDash.summary, queued: 2, attention_blocked: 2, dag_waiting: 0, stopped: 0, approved: 0, approved_in_batch: 0, submitted: 1 },
      items: [
        { id: 't-1', title: 'A', executor_id: 'impromptu', executor_label: 'I', source_id: 's', source_label: 'S', stage: 'working', stage_label: 'Working', is_active: true, raw_status: 'in_progress', priority: 1, stage_age_ms: 1, total_age_ms: 1, change_ref: null, url: null, updated_at_ms: now, blocker: { category: 'failure', summary: 'step cap' } },
        { id: 't-2', title: 'B', executor_id: 'impromptu', executor_label: 'I', source_id: 's', source_label: 'S', stage: 'in_review', stage_label: 'In Review', is_active: true, raw_status: 'in_review', priority: 1, stage_age_ms: 1, total_age_ms: 1, change_ref: null, url: null, updated_at_ms: now, blocker: { category: 'dependency', summary: 'waiting on t-0' } },
      ],
      lane_health: {
        circuit_breaker: {
          state: 'paused_breaker_open',
          label: 'Open',
          parked_count: 2,
          circuit_open: true,
          external_pause_active: true,
          parked_items: [
            { task_id: 't-1', title: 'A', priority: 1, parked_stage: 'working' },
            { task_id: 't-3', title: 'C', priority: 1, parked_stage: 'in_review' },
          ],
        },
        submit_lane: { state: 'paused', paused: true, queued: 0, baseline_red: { reason: 'lint' }, consecutive_errors: 0 },
        promote_lane: { state: 'paused', paused: true, promoting: 1, blocked_culprit_rev: 519, last_error: longErr },
      },
    });
    const danger = renderMod.buildFlywheelPipelineStages(dangerDash);
    assert.deepEqual(danger.map((s) => [s.id, s.tone, s.statusLabel]), [
      ['queued', 'danger', 'Breaker open'],
      ['in_flight', 'danger', '2 blocked'],
      ['approved', 'danger', 'Baseline red'],
      ['promoting', 'danger', 'Blocked @519'],
      ['landed', 'neutral', null],
    ]);
    assert.match(danger[0]!.statusDetail!, /Circuit breaker open.*2 queued tasks blocked or parked/);
    assert.doesNotMatch(danger[3]!.statusDetail!, /\n/);
    assert.ok(danger[3]!.statusDetail!.includes('…') && danger[3]!.statusDetail!.length < 200);
    const promExplain = renderMod.buildKpiExplainContent(dangerDash, 'promoting', null);
    assert.equal(promExplain.status?.tone, 'danger');
    assert.equal(promExplain.status?.label, 'Blocked @519');
    assert.ok(promExplain.rows.some((r) => r.label === 'Stage health' && r.value.startsWith('Error — Promote blocked on @519')));
    assert.equal(renderMod.buildKpiExplainContent(dangerDash, 'cycle', null).status, undefined);

    const errStages = renderMod.buildFlywheelPipelineStages(
      mkDash({
        summary: { ...healthyDash.summary, submitted: 0 },
        lane_health: {
          submit_lane: { state: 'backoff', paused: false, queued: 1, consecutive_errors: 3, last_error: 'merge conflict' },
          promote_lane: { state: 'rollback', paused: false, promoting: 0, last_error: 'readyz failed' },
        },
      }),
    );
    assert.deepEqual(
      [errStages[2], errStages[3]].map((s) => [s!.tone, s!.statusLabel]),
      [['danger', 'Train error'], ['danger', 'Promote error']],
    );

    // Bottleneck mapping covers every upstream stage, fallback reason, and never marks landed.
    for (const [raw, expected] of [
      ['queued', 'queued'],
      ['working', 'in_flight'],
      ['approved', 'approved'],
      ['submitted', 'promoting'],
      ['landed', null],
      [null, null],
    ] as const) {
      const stages = renderMod.buildFlywheelPipelineStages(
        mkDash({
          summary: {
            ...mkDash().summary,
            queued: 0,
            ready: 0,
            dag_waiting: 0,
            attention_blocked: 0,
            stopped: 0,
            working: 0,
            in_review: 0,
            in_flight: 0,
            approved: 2,
            approved_in_batch: 1,
            submitted: 0,
            live_promoted_rev: null,
            landed_in_window: 0,
            bottleneck_stage: raw,
            bottleneck_reason: null,
          },
        }),
      );
      const hit = stages.filter((s) => s.bottleneck);
      assert.deepEqual(hit.map((s) => s.id), expected ? [expected] : []);
      if (hit[0]) {
        assert.equal(hit[0].tone, 'warn');
        assert.equal(hit[0].statusLabel, 'Bottleneck');
        assert.match(hit[0].ariaLabel, /Bottleneck: highest stage load$/);
      }
      assert.equal(stages[0]?.sub, '0 ready');
      assert.equal(stages[0]?.state, 'idle');
      assert.equal(stages[1]?.sub, 'Idle');
      assert.equal(stages[2]?.sub, '1 in batch · 1 waiting');
      assert.equal(stages[3]?.sub, 'Idle');
      assert.equal(stages[4]?.state, 'idle');
      assert.equal(stages[4]?.tone, 'neutral');
    }

    // 1x5 logical chevron CSS: no 3+2 wrap, no top dot-and-arrow rail, no decorative --imp-ok on stages,
    // clip-path strictly on pseudo-elements (never clipping tile/button focus rings), and RTL scaleX(-1).
    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.doesNotMatch(css, /\.fw-stage-grid\s*\{[^}]*repeat\(6/s);
    assert.doesNotMatch(css, /\.fw-stage-tile[^{]*\{[^}]*grid-column:\s*span/s);
    assert.doesNotMatch(css, /\.fw-stage-[^{]*\{[^}]*\b(?:border|padding|margin|inset)-(?:left|right)\b/s);
    assert.doesNotMatch(css, /\.fw-stage-btn::before/);
    assert.doesNotMatch(css, /\.fw-stage-tile:not\(:last-child\)::after\s*\{[^}]*rotate\(45deg\)/s);
    assert.doesNotMatch(css, /\.fw-stage-tile:last-child\s*\{[^}]*--imp-ok/s);
    assert.doesNotMatch(css, /\.fw-stage-(?:tile|btn)\s*\{[^}]*clip-path:/s);
    assert.match(css, /\.fw-stage-tile::before,\s*\.fw-stage-tile::after\s*\{[^}]*clip-path:\s*polygon\(/s);
    assert.match(css, /\.fw-stage-tile:dir\(rtl\)::before,\s*\.fw-stage-tile:dir\(rtl\)::after\s*\{[^}]*scaleX\(-1\)/s);
    assert.match(css, /\.fw-stage-tile\[data-tone='warn'\]\s*\{[^}]*--imp-warn/s);
    assert.match(css, /\.fw-stage-tile\[data-tone='danger'\]\s*\{[^}]*--imp-danger/s);
    assert.match(css, /@media\s*\(forced-colors:\s*active\)/);
  });

  it('aligns 1:1 lane specs, derives inline lane actions from buildFlywheelControlsModel, and aliases lane:train', async () => {
    const mod = fwMod as Record<string, unknown>;
    assert.deepEqual(mod['FLYWHEEL_LANE_SPECS'], [
      ['breaker', 'Breaker', 'queued'],
      ['workers', 'Workers', 'in_flight'],
      ['submit', 'Submit', 'approved'],
      ['promote', 'Promote', 'promoting'],
    ]);
    const resolveLane = mod['resolveFlywheelLaneId'] as (id: string) => string;
    assert.equal(typeof resolveLane, 'function');
    assert.equal(resolveLane('train'), 'submit');
    assert.equal(resolveLane('workers'), 'workers');
    assert.deepEqual(fwMod.parseFlywheelDrawerTarget('lane:train'), {
      kind: 'lane',
      id: 'submit',
      section: 'batches',
    });
    assert.equal(
      fwMod.sameFlywheelDrawerTarget(
        { kind: 'lane', id: 'train' },
        fwMod.parseFlywheelDrawerTarget('lane:train'),
      ),
      true,
    );

    const buildActions = mod['buildFlywheelLaneActions'] as (input: Record<string, unknown>) => Record<
      'breaker' | 'workers' | 'submit' | 'promote',
      ReadonlyArray<{
        cmd: string;
        slot: string;
        label: string;
        ariaLabel: string;
        title: string;
        disabled: boolean;
        busy: boolean;
        variant: string;
        onlineOnly: boolean;
        armed?: boolean;
      }>
    >;
    assert.equal(typeof buildActions, 'function');
    const now = 1_700_000_000_000;
    const mk = (
      data: ReturnType<typeof mkDash>,
      opts: {
        hasControl?: boolean;
        hasNavigate?: boolean;
        agentsAvailable?: boolean;
        offline?: boolean;
        busyKey?: string | null;
        armedKey?: string | null;
      } = {},
    ) => {
      const hasControl = opts.hasControl ?? true;
      const offline = opts.offline ?? false;
      const busyKey = opts.busyKey ?? null;
      const controls = fwRenderMod.buildFlywheelControlsModel({
        data,
        health: null,
        healthUnavailable: false,
        healthRunningSuite: null,
        hasControl,
        hasRunHealth: false,
        hasOpenResolved: false,
        offline,
        busyKey,
        actionError: null,
        loading: false,
        revalidating: false,
        fetchedAtMs: now,
        nowMs: now,
        includeView: false,
        executor: 'all',
        source: 'all',
      });
      return buildActions({
        data,
        controls,
        hasControl,
        hasNavigate: opts.hasNavigate ?? true,
        ...(opts.agentsAvailable !== undefined ? { agentsAvailable: opts.agentsAvailable } : {}),
        offline,
        busyKey,
        armedKey: opts.armedKey ?? null,
      });
    };

    // Healthy: Pause, Agents, Run+Pause, Run+Pause (no Reset/Unpark/Override).
    const healthy = mk(
      mkDash({
        lane_health: {
          circuit_breaker: { state: 'closed', label: 'OK', parked_count: 0, circuit_open: false },
          submit_lane: { state: 'idle', paused: false, queued: 0 },
          promote_lane: { state: 'idle', paused: false, promoting: 0 },
        },
      }),
    );
    assert.deepEqual(healthy.breaker.map((a) => [a.cmd, a.label, a.disabled]), [['pause_dispatch', 'Pause', false]]);
    assert.deepEqual(healthy.workers.map((a) => [a.cmd, a.label, a.disabled, a.onlineOnly]), [['open_agents', 'Agents', false, false]]);
    assert.deepEqual(healthy.submit.map((a) => [a.cmd, a.label, a.disabled]), [
      ['kick_submit', 'Run', false],
      ['pause_submit', 'Pause', false],
    ]);
    assert.deepEqual(healthy.promote.map((a) => [a.cmd, a.label, a.disabled]), [
      ['kick_promote', 'Run', false],
      ['pause_promote', 'Pause', false],
    ]);

    // Incident: tripped breaker + 2 parked (unarmed -> armed), submit backoff (Retry), promote blocked (Override…).
    const incidentDash = mkDash({
      now_ms: now,
      lane_health: {
        circuit_breaker: {
          state: 'open',
          label: 'Open',
          circuit_open: true,
          parked_count: 2,
          parked_items: [
            { task_id: 'task-1', title: 'One', priority: 1 },
            { task_id: 'task-2', title: 'Two', priority: 2 },
          ],
        },
        submit_lane: { state: 'backoff', paused: false, queued: 1, backoff_until_ms: now + 60_000 },
        promote_lane: { state: 'blocked', paused: false, promoting: 1, blocked_culprit_rev: 512 },
      },
    });
    const inc = mk(incidentDash);
    assert.deepEqual(inc.breaker.map((a) => [a.cmd, a.label, a.variant, a.disabled]), [
      ['pause_dispatch', 'Pause', 'default', false],
      ['reset_breaker', 'Reset…', 'danger', false],
      ['unpark_parked', 'Unpark', 'default', false],
    ]);
    assert.equal(inc.submit[0]?.label, 'Retry');
    assert.equal(inc.submit[0]?.variant, 'primary');
    assert.deepEqual(inc.promote.map((a) => [a.cmd, a.label, a.variant, a.disabled]), [
      ['kick_promote', 'Run', 'default', false],
      ['pause_promote', 'Pause', 'default', false],
      ['override_promote', 'Override…', 'danger', false],
    ]);
    const armed = mk(incidentDash, { armedKey: 'unpark_all' });
    assert.equal(armed.breaker[2]?.label, 'Confirm');
    assert.equal(armed.breaker[2]?.armed, true);

    // >3 parked shows Unpark… (modal confirm); parked_count>0 without items disables honestly.
    const manyParked = mk(
      mkDash({
        lane_health: {
          circuit_breaker: {
            state: 'partial',
            label: '4 parked',
            parked_count: 4,
            parked_items: [1, 2, 3, 4].map((i) => ({ task_id: `task-${i}`, title: `T${i}`, priority: 1 })),
          },
        },
      }),
    );
    assert.equal(manyParked.breaker[1]?.label, 'Unpark…');
    const noItems = mk(
      mkDash({ lane_health: { circuit_breaker: { state: 'partial', label: '1 parked', parked_count: 1 } } }),
    );
    assert.equal(noItems.breaker[1]?.disabled, true);
    assert.match(noItems.breaker[1]?.title ?? '', /unavailable/i);

    // Manual pause (circuit_open + state='paused') omits Reset…; paused lanes disable Run & Override… with resume titles.
    const paused = mk(
      mkDash({
        lane_health: {
          circuit_breaker: { state: 'paused', label: 'Paused', circuit_open: true, external_pause_active: true, parked_count: 0 },
          submit_lane: { state: 'paused', paused: true, queued: 2 },
          promote_lane: { state: 'paused', paused: true, promoting: 1, blocked_culprit_rev: 512 },
        },
      }),
    );
    assert.deepEqual(paused.breaker.map((a) => a.cmd), ['resume_dispatch']);
    assert.equal(paused.submit[0]?.disabled, true);
    assert.match(paused.submit[0]?.title ?? '', /Resume Submit/i);
    assert.equal(paused.submit[1]?.cmd, 'resume_submit');
    assert.equal(paused.promote[0]?.disabled, true);
    assert.match(paused.promote[0]?.title ?? '', /Resume Promote/i);
    assert.equal(paused.promote[2]?.disabled, true);
    assert.match(paused.promote[2]?.title ?? '', /Resume Promote.*@512/i);

    // Offline, read-only, busy, and unavailable Agents view keep buttons visible with honest titles.
    for (const [opts, expectedTitle] of [
      [{ offline: true }, 'Needs connection'],
      [{ hasControl: false }, 'Read-only view'],
    ] as const) {
      const gated = mk(incidentDash, opts);
      for (const lane of ['breaker', 'submit', 'promote'] as const) {
        assert.equal(gated[lane].length, inc[lane].length, `${lane} keeps all actions visible when gated`);
        for (const a of gated[lane]) {
          assert.equal(a.disabled, true, `${lane}.${a.cmd} disabled`);
          assert.equal(a.title, expectedTitle, `${lane}.${a.cmd} honest title`);
        }
      }
      assert.equal(gated.workers[0]?.disabled, false, 'read-only Agents jump stays usable');
    }
    const busy = mk(incidentDash, { busyKey: 'control:pause_train:submit' });
    assert.equal(busy.submit[0]?.disabled, true);
    assert.match(busy.submit[0]?.title ?? '', /Pausing Submit/i);
    assert.equal(busy.submit[1]?.busy, true);
    assert.equal(busy.submit[1]?.label, 'Pausing…');
    assert.equal(mk(incidentDash, { agentsAvailable: false }).workers[0]?.disabled, true);
    assert.match(mk(incidentDash, { agentsAvailable: false }).workers[0]?.title ?? '', /Agents view unavailable/i);
    assert.equal(mk(incidentDash, { hasNavigate: false }).workers[0]?.disabled, true);
    assert.match(mk(incidentDash, { hasNavigate: false }).workers[0]?.title ?? '', /Navigation unavailable/i);

    // Controller resolves legacy ?drawer=lane:train and canonical ?focus=lane:train to Submit batch history,
    // and clears cleanly on close.
    const navs: Array<Record<string, string>> = [];
    const okFetch = async (url: string) =>
      new Response(JSON.stringify(url.includes('/health') ? { enabled: true, now_ms: now, suites: [] } : mkDash()), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    const h = mountFakeController(okFetch, { view: 'flywheel', drawer: 'lane:train' }, (p) => navs.push(p));
    assert.deepEqual(h.patches[0]?.drawerTarget, { kind: 'lane', id: 'submit', section: 'batches' });
    h.cbs.onDrawerChange?.(null);
    assert.equal(navs.at(-1)?.['focus'], '');
    assert.equal(navs.at(-1)?.['drawer'], '');
    h.abort();
    const hf = mountFakeController(okFetch, { view: 'flywheel', focus: 'lane:train' }, () => {});
    assert.deepEqual(hf.patches[0]?.drawerTarget, { kind: 'lane', id: 'submit', section: 'batches' });
    hf.abort();
  });
});

