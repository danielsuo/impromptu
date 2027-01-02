import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import type { ScopedDeltaEvent, ScopedDeltaFilter } from '../../../../clients/web/core/widgets.ts';
import type { FlywheelOfflineCacheLike } from '../index.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const FW_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(FW_UI, '..', '..', '..');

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
  navigate?: (p: Record<string, string>, opts?: { readonly replace?: boolean }) => void,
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
    registeredViews?: readonly string[];
    pages?: unknown;
    disabledPlugins?: unknown;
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
    closeDrawer() { events.push('closeDrawer'); return true; },
    clearSnapshot() { cleared += 1; events.push('clearSnapshot'); },
    resolveFocusElement() { return null; },
    remove() { events.push('remove'); },
  };
  const docListeners = new Map<string, Set<(ev: Event) => void>>();
  const fakeDoc = {
    defaultView: fakeWin,
    visibilityState: 'visible',
    createElement() { return fakeView; },
    ...(extra.registeredViews
      ? {
          querySelector(sel: string) {
            if (sel === '[data-wb-view]') return extra.registeredViews!.length > 0 ? {} : null;
            const m = /^\[data-wb-view="([^"]+)"\]/.exec(sel);
            return m && extra.registeredViews!.includes(m[1]!) ? {} : null;
          },
        }
      : {}),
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
      ...(extra.pages ? { pages: extra.pages as never } : {}),
      ...(extra.disabledPlugins ? { disabledPlugins: extra.disabledPlugins as never } : {}),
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
    view: fakeView,
    controller: fwMod.getFlywheelController(fakeView),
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

describe('packages/flywheel/ui — M2.2 4-band control plane, M2.1 inline actions & invariants', () => {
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
    assert.equal(fwMod.normalizeFlywheelSection('sources'), 'sources');
    assert.equal(fwMod.normalizeFlywheelSection('auto-fixing'), '');
    assert.equal(fwMod.normalizeFlywheelSection('attention'), '');
    assert.equal(fwMod.normalizeFlywheelSection('health'), 'health');
    assert.equal(fwMod.normalizeFlywheelSection('triage'), '');
    assert.equal(fwMod.normalizeFlywheelSection('', 'triage'), '');
    assert.equal(fwMod.normalizeFlywheelSection('trends'), '');
    assert.equal(fwMod.normalizeFlywheelSection('items'), '');
    assert.equal(fwMod.normalizeFlywheelSection('pipeline'), '');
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
        assert.deepEqual(c.pageHooks[0].parseSlashArgs?.('sources'), { section: 'sources' });
        assert.deepEqual(c.pageHooks[0].parseSlashArgs?.('health'), { section: 'health' });
        assert.deepEqual(c.pageHooks[0].parseSlashArgs?.('pipeline'), { section: 'pipeline' });
        assert.deepEqual(c.pageHooks[0].parseSlashArgs?.('ui'), { scope: 'ui' });
        assert.deepEqual(c.pageHooks[0].parseSlashArgs?.(''), {});
        return () => {};
      },
    });
    unreg();
  });

  it('S5b: retires primary-nav Flywheel page, flywheel_needs_you badge, and Needs You / Auto-Fixing bands', () => {
    assert.equal('computeFlywheelBadgeIndicator' in fwMod, false, 'computeFlywheelBadgeIndicator must be deleted');
    assert.equal('FLYWHEEL_MOBILE_NEEDS_YOU_CAP' in fwMod, false, 'FLYWHEEL_MOBILE_NEEDS_YOU_CAP must be deleted');
    assert.equal('formatMobileVerdictLabel' in fwMod, false, 'formatMobileVerdictLabel must be deleted');
    assert.equal('formatMobileCalmSummary' in fwMod, false, 'formatMobileCalmSummary must be deleted');
    assert.equal('resolveFlywheelHealthRedirect' in fwMod, false, 'resolveFlywheelHealthRedirect must be deleted');

    const toml = readFileSync(resolve(FW_UI, '..', 'plugin.toml'), 'utf8');
    assert.match(toml, /\[\[ui\.pages\]\][\s\S]*?id = "flywheel"[\s\S]*?nav = "none"/);
    assert.doesNotMatch(toml, /nav = "primary"/);
    assert.doesNotMatch(toml, /Tasks Health/);
    assert.match(toml, /id = "flywheel\.open"[\s\S]*?target = "\?view=flywheel"/);

    // Health URL builder & friendly Store label formatter (zero raw store.db paths).
    assert.equal(fwMod.buildFlywheelHealthUrl(false, false), '/api/flywheel/health');
    assert.equal(fwMod.buildFlywheelHealthUrl(false, true), '/api/flywheel/health?include_retired=1');
    assert.equal(fwMod.buildFlywheelHealthUrl(true, true), '/api/flywheel/health?detail=full&include_retired=1');
    assert.equal(fwMod.formatFlywheelStoreLabel('/var/lib/imp/store.db:tasks'), 'Store · tasks');
    assert.equal(fwMod.formatFlywheelStoreLabel('Measured from ~/.imp/store.db — ok'), 'Measured from Store — ok');
    assert.equal(fwMod.formatFlywheelStoreLabel('store.db.bak'), 'store.db.bak');
  });

  it('builds exact live revision KPI explain content including fast-path delta', () => {
    const dash = mkDash({
      summary: {
        ...mkDash().summary,
        live_promoted_rev: 412,
        last_promoted_binary_rev: 408,
        promoting_target_tip: 415,
      },
    });
    const revInfo = fwMod.buildKpiExplainContent(dash, 'revision');
    assert.equal(revInfo.title, 'Live Revision');
    assert.match(revInfo.headline, /412/);
    assert.equal(revInfo.scope, 'Live runtime provenance');
    assert.equal(revInfo.rows.find((r) => r.label === 'Live compiled binary')?.value, '@408');
    assert.equal(revInfo.rows.find((r) => r.label === 'Next promoting tip')?.value, '@415');
    assert.match(revInfo.rows.find((r) => r.label === 'Fast-path delta')?.value ?? '', /@412 ahead of binary @408/);
  });

  it('coalesces SSE bursts and exposes refocused # search tags', () => {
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
      ['triage', 'source', 'executor', 'suite', 'command'],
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

  it('packages/flywheel/ui/index.ts askConfirmGate handles cancel, re-entrancy guard, confirm, and abort on one-way controls', async () => {
    const indexMod = await import(pathToFileURL(resolve(REPO_ROOT, 'packages/flywheel/ui/index.ts')).href);
    assert.equal(typeof indexMod.registerWidgets, 'function');

    const posts: Array<{ url: string; body: Record<string, unknown> }> = [];
    const h = mountFakeController(async (url, init) => {
      if (init?.method === 'POST') {
        const body = JSON.parse(String(init.body ?? '{}')) as Record<string, unknown>;
        posts.push({ url, body });
        return jsonResp({
          ok: true,
          receipt: { op_id: String(body['client_op_id'] ?? ''), store_seq: 101, door: 'one_way', actor: 'owner', undo: null },
        });
      }
      if (url.startsWith('/api/flywheel/health')) return jsonResp({ now_ms: 1_700_000_000_000, suites: [] });
      return jsonResp(mkDash());
    });
    await h.flush();

    interface FakeGate {
      tagName: string;
      isConnected: boolean;
      open: boolean;
      title?: string;
      reversibility?: string;
      waitForDecision: () => Promise<boolean>;
      remove: () => void;
    }
    const opened: Array<{ gate: FakeGate; resolve: (ok: boolean) => void }> = [];
    const bodyChildren: FakeGate[] = [];
    const fakeDoc = h.doc as unknown as Record<string, unknown>;
    const origCreate = fakeDoc['createElement'] as (tag?: string) => unknown;
    const fakeBody = {
      ownerDocument: fakeDoc,
      appendChild(el: FakeGate) {
        el.isConnected = true;
        bodyChildren.push(el);
        return el;
      },
      querySelector() { return null; },
      querySelectorAll() { return []; },
    };
    fakeDoc['body'] = fakeBody;
    fakeDoc['querySelector'] = () => null;
    fakeDoc['createElement'] = (tag?: string) => {
      if (tag?.toLowerCase() === 'imp-confirm-gate') {
        let resolver: ((ok: boolean) => void) | null = null;
        const gate: FakeGate = {
          tagName: 'IMP-CONFIRM-GATE',
          isConnected: false,
          open: false,
          waitForDecision() {
            return new Promise<boolean>((r) => {
              resolver = r;
              opened.push({ gate, resolve: (ok) => { const fn = resolver; resolver = null; fn?.(ok); } });
            });
          },
          remove() {
            const idx = bodyChildren.indexOf(gate);
            if (idx >= 0) bodyChildren.splice(idx, 1);
            gate.isConnected = false;
            const fn = resolver;
            resolver = null;
            fn?.(false);
          },
        };
        return gate;
      }
      return origCreate(tag);
    };

    const prevDoc = (globalThis as Record<string, unknown>)['document'];
    (globalThis as Record<string, unknown>)['document'] = fakeDoc;
    try {
      // Cancel + re-entrancy guard: second one-way request while confirmOpen is true is ignored.
      h.cbs.onControl?.({ action: 'sync_dag_edges', task_ids: ['task-2'], dry_run: false });
      await h.flush();
      assert.equal(opened.length, 1);
      assert.equal(opened[0]!.gate.open, true);
      assert.equal(bodyChildren.length, 1);
      h.cbs.onControl?.({ action: 'sync_dag_edges', task_ids: ['task-3'], dry_run: false });
      await h.flush();
      assert.equal(opened.length, 1, 'askConfirmGate must reject concurrent open while a gate is active');
      opened[0]!.resolve(false);
      await h.flush();
      assert.equal(posts.length, 0, 'cancelling confirmGate must send 0 POSTs');
      assert.equal(bodyChildren.length, 0);

      // Confirm -> sends POST with confirmed: true and clears gate.
      h.cbs.onControl?.({ action: 'sync_dag_edges', task_ids: ['task-2'], dry_run: false });
      await h.flush();
      assert.equal(opened.length, 2);
      opened[1]!.resolve(true);
      await h.flush();
      assert.equal(posts.length, 1);
      assert.equal(posts[0]!.body['action'], 'sync_dag_edges');
      assert.equal(posts[0]!.body['dry_run'], false);
      assert.equal(posts[0]!.body['confirmed'], true);
      assert.equal(bodyChildren.length, 0);

      // Abort while open -> removes gate and sends 0 additional POSTs.
      h.cbs.onControl?.({ action: 'sync_dag_edges', task_ids: ['task-4'], dry_run: false });
      await h.flush();
      assert.equal(opened.length, 3);
      h.abort();
      await h.flush();
      assert.equal(posts.length, 1);
      assert.equal(bodyChildren.length, 0);
    } finally {
      h.abort();
      if (prevDoc === undefined) delete (globalThis as Record<string, unknown>)['document'];
      else (globalThis as Record<string, unknown>)['document'] = prevDoc;
    }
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

  it('round-trips Flywheel drawer focus= targets, projects mini-DAG/prose deps, and enforces DoorClass & undo allowlist', () => {
    const cases: ReadonlyArray<readonly [string, string, string]> = [
      ['triage:flywheel_binding:abc123', 'triage', 'triage:flywheel_binding:abc123'],
      ['binding:abc123', 'triage', 'triage:abc123'],
      ['suite:coordination-axioms', 'suite', 'suite:coordination-axioms'],
      ['task:task-312', 'task', 'task:task-312'],
      ['kpi:revision', 'kpi', 'kpi:revision'],
    ];
    for (const [raw, expectedKind, canonical] of cases) {
      const parsed = fwMod.parseFlywheelDrawerTarget(raw);
      assert.ok(parsed, `expected ${raw} to parse`);
      assert.equal(parsed.kind, expectedKind);
      assert.equal(fwMod.serializeFlywheelDrawerTarget(parsed), canonical);
      assert.equal(fwMod.sameFlywheelDrawerTarget(parsed, fwMod.parseFlywheelDrawerTarget(canonical)), true);
    }
    for (const bad of [
      '', 'unknown:1', 'lane:breaker', 'lane:workers', 'lane:submit', 'lane:promote', 'lane:train',
      'lane:bogus', 'batch:1426', 'kpi:queued', 'kpi:landed', 'kpi:cycle', 'kpi:bogus', 'task:', 'suite:  ',
    ]) {
      assert.equal(fwMod.parseFlywheelDrawerTarget(bad), null, `expected ${JSON.stringify(bad)} -> null`);
    }

    // S4b: duplicate Flywheel task-detail drawer & projection are retired; task focus delegates to Tasks WorkDrawer.
    assert.equal('projectFlywheelTaskDetail' in fwMod, false, 'projectFlywheelTaskDetail retired in S4b');
    assert.deepEqual(fwMod.resolveFlywheelPipelineRedirect({ focus: 'task:task-42' }), { view: 'tasks', task: 'task-42' });
    assert.equal(fwMod.resolveFlywheelPipelineRedirect({ focus: 'task:../etc/passwd' }), null, 'traversal task ID rejected');
    assert.equal(fwMod.parseFlywheelDrawerTarget('task:../secret'), null);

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

  it('lazily hydrates suite (?detail=full) & triage drawers, delegates task targets to Tasks WorkDrawer, and syncs focus= URL', async () => {
    const urls: string[] = [];
    const navCalls: Array<Record<string, string>> = [];
    const h = mountFakeController(
      async (url) => {
        urls.push(url);
        if (url.startsWith('/api/flywheel/dashboard')) return jsonResp(mkDash());
        if (url === '/api/flywheel/health') return jsonResp({ suites: [], triage_counts: { pending: 0, deferred: 0, accepted: 0, rejected: 0 } });
        if (url === '/api/flywheel/health?detail=full') {
          return jsonResp({ suites: [], detail_level: 'full', triage_counts: { pending: 0, deferred: 0, accepted: 0, rejected: 0 } });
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

      // Task drawer targets delegate to canonical Tasks WorkDrawer with 0 duplicate /api/tasks GETs; traversal IDs fail closed.
      h.cbs.onDrawerChange?.({ kind: 'task', id: 'task-1' });
      h.cbs.onDrawerChange?.({ kind: 'task', id: 'task-2' });
      assert.deepEqual(navCalls.at(-1), { view: 'tasks', task: 'task-2' });
      const navBeforeBad = navCalls.length;
      h.cbs.onDrawerChange?.({ kind: 'task', id: '../escape' });
      assert.equal(navCalls.length, navBeforeBad, 'traversal task ID never navigates');
      await h.flush();
      assert.equal(urls.some((u) => u.startsWith('/api/tasks/')), false, 'zero duplicate /api/tasks GETs from Flywheel');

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

      // S5b: Flywheel exposes no nav badge indicator and stays at 0 Store queries & 0 dashboard GETs.
      assert.equal(indicator, undefined, 'retired flywheel_needs_you indicator must be omitted');
      for (let i = 1; i <= 25; i += 1) {
        sync.value = { storeId: 's1', phase: 'live', lastSeq: 10 + i };
      }
      chromeSummary.value = { seq: 40, extras: { flywheel_needs_you: 2 } };
      await new Promise((r) => setTimeout(r, 30));
      assert.equal(queryCalls, 0, 'unmounted Flywheel plugin must attach 0 Store queries');
      assert.equal(badgeCalls, 0, 'unmounted Flywheel plugin must make 0 /api/flywheel/dashboard GETs');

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

    const themeDir = resolve(REPO_ROOT, 'clients/web/theme');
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
    assert.equal(/(?:packages|plugins)\/(?!flywheel)/.test(allTs), false, 'zero cross-plugin imports');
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

  it('M3.1: enforces mobile verdict/calm formatting, shared swipe action resolution, sheet detents & safe-area CSS', () => {
    assert.equal(fwMod.FLYWHEEL_MOBILE_BREAKPOINT_PX, 768);
    assert.equal('FLYWHEEL_MOBILE_NEEDS_YOU_CAP' in fwMod, false);
    assert.equal(fwMod.FLYWHEEL_MOBILE_SNOOZE_MS, 24 * 3_600_000);
    assert.equal('FLYWHEEL_SWIPE_THRESHOLD_PX' in fwMod, false, 'legacy FLYWHEEL_SWIPE_THRESHOLD_PX deleted');
    assert.equal('computeFlywheelSwipeCommit' in fwMod, false, 'legacy computeFlywheelSwipeCommit deleted');
    assert.deepEqual(fwMod.FLYWHEEL_MOBILE_SHEET_DETENTS, [0.55, 0.92]);

    assert.equal('resolveFlywheelAttentionSwipe' in fwMod, false, 'retired Needs You swipe helper deleted');

    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8');
    assert.match(css, /var\(--imp-reserve-bottom,\s*0px\)/);
    assert.match(css, /var\(--imp-inset-left,\s*0px\)/);
    assert.match(css, /var\(--imp-inset-right,\s*0px\)/);
    assert.doesNotMatch(css, /env\(safe-area-inset-/);
    assert.match(css, /var\(--imp-touch-min\)/);
    assert.match(css, /@media \(max-width: 767\.98px\)/);
    assert.match(css, /@media \(prefers-reduced-motion: reduce\)/);
    assert.doesNotMatch(css, /\.fw-attention-row\b|\.fw-autofix-row\b/, 'retired Needs You / Auto-Fixing CSS deleted');
    assert.doesNotMatch(css, /\.fw-swipe-reveal\b/, 'legacy .fw-swipe-reveal CSS deleted in favor of @imp/components/swipe_helpers');
    const renderSrc = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    assert.doesNotMatch(renderSrc, /attachDrag|rubberBand|fw-swipe-reveal/);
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

    // 2. Direct outbox executor wire contract vs clients/web/src/api_ops.rs (202, E_IDEMPOTENCY_MISMATCH, E_OP_UNKNOWN, fetch throw).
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
    const reop = await s1.ctrl.triage({ bindingId: 'bind-cycle', action: 'reopen', expectedRevision: 'r1' });
    assert.equal(reop.queued, true);
    await waitUntil(() => serverStatus.get('bind-cycle') === 'pending');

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
    assert.ok(longSpec.atoms.find((a) => a.id === 'health_suites')!.template.length < 260);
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
        auto_fixing_count: 3,
        active_suites_count: 5,
        clean_suites_count: 4,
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
    assert.equal(mdOpen.auto_fixing_count, 3);
    assert.equal(mdOpen.health_suites, '4/5 clean');
    assert.equal(mdOpen.sources_count, 1);
    assert.equal(mdOpen.live_promoted_rev, 412);
    assert.equal(mdOpen.items.length, 2);
    assert.equal(mdOpen.items[0]!.privacy, 'redact_locked');
    assert.equal(mdOpen.items[0]!.redacted, false);
    assert.equal(mdOpen.items[0]!.deepLink, `/?view=tasks&task=${encodeURIComponent(secretId)}`);
    assert.equal(mdOpen.items[1]!.deepLink, `/?view=flywheel&focus=${encodeURIComponent(`triage:${secretBinding}`)}`);

    // buildFlywheelAuxSnapshot aligns 1:1 with the 5 glance.view.json metric atom IDs.
    const auxLive = fwMod.buildFlywheelAuxSnapshot(dash, { connection: 'live' });
    assert.equal(auxLive?.state, 'ready');
    assert.equal(auxLive?.badge, 'Needs you');
    assert.deepEqual(
      auxLive?.rows.map((r) => [r.key, r.label, r.badge ?? r.value, r.tone ?? 'neutral']),
      [
        ['needs_you_count', 'Needs triage', '2', 'danger'],
        ['auto_fixing_count', 'Auto-fixing', '3', 'accent'],
        ['health_suites', 'Suites', '4/5 clean', 'warn'],
        ['sources_count', 'Sources', '1', 'neutral'],
        ['live_promoted_rev', 'Promoted', '@412', 'neutral'],
      ],
    );
    const auxOff = fwMod.buildFlywheelAuxSnapshot(
      mkDash({
        verdict: { state: 'healthy', severity: 'ok', needs_you_count: 0, blocking_count: 0, auto_fixing_count: 0, active_suites_count: 0, clean_suites_count: 0, headline: 'All clear' },
        summary: { live_promoted_rev: null },
      }),
      { connection: 'offline' },
    );
    assert.equal(auxOff?.badge, 'Offline');
    assert.equal(auxOff?.badgeTone, 'neutral');
    assert.equal(auxOff?.meta, 'Cached');
    assert.equal(auxOff?.rows.find((r) => r.key === 'health_suites')?.value, '—');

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
      assert.equal(locked.auto_fixing_count, 3);
      assert.equal(locked.health_suites, '4/5 clean');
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
    assert.deepEqual(
      (glanceJson['atoms'] as Array<{ id: string }>).map((a) => a.id),
      ['verdict', 'needs_you_count', 'auto_fixing_count', 'health_suites', 'sources_count', 'live_promoted_rev', 'attention_items'],
    );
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

    assert.deepEqual(renderMod.splitInlineCodeSpans('Plain title'), [{ code: false, text: 'Plain title' }]);
    assert.deepEqual(renderMod.splitInlineCodeSpans('Fix `packages/tasks` and `<script>x</script>` now'), [
      { code: false, text: 'Fix ' },
      { code: true, text: 'packages/tasks' },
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
    assert.match(css, /\.fw-stack-row\[data-active='true'\]/);
  });

  it('resolves strict 4-way load/empty states and gates active filter detection on non-empty filters', () => {
    assert.equal(fwMod.FLYWHEEL_LOADING_DELAY_MS, 120);
    assert.equal(fwMod.hasActiveFlywheelFilter({}), false);
    assert.equal(
      fwMod.hasActiveFlywheelFilter({ executor: 'all', source: '*', searchText: '   ' }),
      false,
    );
    assert.equal(fwMod.hasActiveFlywheelFilter({ executor: 'swarm' }), true);
    assert.equal(fwMod.hasActiveFlywheelFilter({ source: 'health' }), true);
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
    let badgeSig: unknown;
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
    assert.equal(badgeSig, undefined, 'retired flywheel badge indicator omitted');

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
    assert.equal(badgeSig, undefined);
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
    assert.equal(badgeSig, undefined);
    for (const h of [alice, bob, otherInst]) {
      h.oc.dispose();
      h.idb.close();
    }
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

  it('optimistically removes run_health_suite Needs You rows at 0ms, preserves health suites, reconciles pass/stale-SWR/still-red/errors/abort/offline/scope, and aligns deterministic kick_train clears', async () => {
    const now = 1_700_000_000_000;
    const mkSuiteAlert = (suiteId: string, label: string, detail: string, ageMs = 16_500_000) => ({
      subject: `suite:${suiteId}`,
      kind: 'gate' as const,
      severity: 'blocking' as const,
      priority: 0,
      title: `Health suite '${label}' needs attention`,
      detail,
      blocks_count: 0,
      age_ms: ageMs,
      primary_action: 'run_health_suite',
      suite_id: suiteId,
      source_id: `health:${suiteId}`,
    });
    const triageItem = {
      subject: 'binding:b-1',
      kind: 'triage' as const,
      severity: 'action_needed' as const,
      priority: 1,
      title: 'Add deterministic verifier guard',
      detail: 'Awaiting triage from shift_left',
      blocks_count: 0,
      age_ms: 3_480_000,
      primary_action: 'accept_triage',
      binding_id: 'b-1',
      expected_revision: 'r1',
    };
    const submitBackoffItem = {
      subject: 'lane:submit',
      kind: 'train' as const,
      severity: 'action_needed' as const,
      priority: 1,
      title: 'Submit lane backing off after 1 consecutive error(s)',
      detail: 'Transient error',
      blocks_count: 1,
      age_ms: 60_000,
      primary_action: 'kick_train',
    };
    const promoteCulpritItem = {
      subject: 'lane:promote',
      kind: 'train' as const,
      severity: 'blocking' as const,
      priority: 0,
      title: 'Promote lane halted on culprit @512',
      detail: 'Canary probe timed out',
      blocks_count: 1,
      age_ms: 120_000,
      primary_action: 'kick_train',
    };
    type Att = import('../flywheel_render.ts').FlywheelAttentionItem;
    let dashNow = now;
    let serverItems: Att[] = [
      mkSuiteAlert('runtime-efficiency', 'Runtime Efficiency', "health suite 'runtime-efficiency' timed out after 60s"),
      triageItem,
    ];
    let serverSuites = [
      {
        suite_id: 'runtime-efficiency',
        label: 'Runtime Efficiency',
        kind: 'runtime',
        gate: 'triage',
        enabled: true,
        configured: true,
        last_run_at_ms: now - 16_500_000,
        last_status: 'error',
        display_status: 'run_error',
        last_error: "health suite 'runtime-efficiency' timed out after 60s",
        ratchet_ok: true,
        metrics: [],
        open_violations: [],
        history: [],
      },
      {
        suite_id: 'verify-fast',
        label: 'Fast Verifier',
        kind: 'static',
        gate: 'blocking',
        enabled: true,
        configured: true,
        last_run_at_ms: now - 600_000,
        last_status: 'pass',
        display_status: 'passing',
        last_error: null as string | null,
        ratchet_ok: true,
        metrics: [],
        open_violations: [],
        history: [],
      },
    ];
    const buildDash = (items = serverItems) => {
      const blocking = items.filter((i) => i.severity === 'blocking').length;
      const actionNeeded = items.length - blocking;
      const pendingTriage = items.filter((i) => i.kind === 'triage').length;
      const byKind = {
        gate: items.filter((i) => i.kind === 'gate').length,
        triage: pendingTriage,
        train: items.filter((i) => i.kind === 'train').length,
      };
      return mkDash({
        now_ms: dashNow,
        attention_items: items,
        attention_items_total: items.length,
        triage_counts: { pending: pendingTriage, fixing: 0, snoozed: 0, dismissed: 0 },
        summary: {
          ...mkDash().summary,
          needs_you_count: items.length,
          blocking_count: blocking,
          action_needed_count: actionNeeded,
          pending_triage_count: pendingTriage,
          triage_counts: { pending: pendingTriage, fixing: 0, snoozed: 0, dismissed: 0 },
        },
        verdict: {
          state: items.length > 0 ? 'needs_you' : 'swarm_working',
          severity: blocking > 0 ? 'blocking' : items.length > 0 ? 'action_needed' : 'none',
          needs_you_count: items.length,
          blocking_count: blocking,
          action_needed_count: actionNeeded,
          auto_fixing_count: 0,
          by_kind: byKind,
          headline: items.length > 0 ? `${items.length} need you` : 'Swarm working',
        },
      });
    };

    const heldPosts: Array<{
      url: string;
      body: Record<string, unknown>;
      resolve: (r: Response) => void;
      reject: (e: unknown) => void;
    }> = [];
    const heldDashGets: Array<(r: Response) => void> = [];
    const heldHealthGets: Array<(r: Response) => void> = [];
    let holdDash = false;
    let holdHealth = false;
    let dashGets = 0;
    let badgeSig: unknown = null;
    const unregBadge = fwMod.registerWorkbenchPlugin({
      getStoreId: () => 's',
      registerPlugin(c) {
        badgeSig = c.pageHooks[0].indicator;
        return () => {};
      },
    });
    const h = mountFakeController(async (url, init) => {
      if (init?.method === 'POST') {
        const body = JSON.parse(String(init.body ?? '{}')) as Record<string, unknown>;
        return await new Promise<Response>((resolve, reject) => heldPosts.push({ url, body, resolve, reject }));
      }
      if (url.startsWith('/api/flywheel/health')) {
        if (holdHealth) return await new Promise<Response>((resolve) => heldHealthGets.push(resolve));
        return jsonResp({ enabled: true, now_ms: dashNow, ratchet_warn_pct: 85, open_triage_count: 0, suites: serverSuites });
      }
      dashGets += 1;
      if (holdDash) return await new Promise<Response>((resolve) => heldDashGets.push(resolve));
      return jsonResp(buildDash());
    }, { view: 'flywheel', window: '6h' });
    await h.flush();

    const curData = () => h.patches.findLast((p) => p.data !== undefined)?.data ?? null;
    const curHealth = () => h.patches.findLast((p) => p.health !== undefined)?.health ?? null;
    const curRunning = () => h.patches.findLast((p) => p.healthRunningSuite !== undefined)?.healthRunningSuite ?? null;
    const curHealthErr = () => h.patches.findLast((p) => p.healthError !== undefined)?.healthError ?? null;
    const subjects = () => (curData()?.attention_items ?? []).map((i) => i.subject);
    assert.deepEqual(subjects(), ['suite:runtime-efficiency', 'binding:b-1']);
    assert.equal(badgeSig, undefined);

    // 1. Offline rejects without hiding the row or firing a POST.
    h.sync.value = { ...h.sync.peek(), phase: 'offline' };
    await h.flush();
    h.cbs.onRunHealth?.({ suiteId: 'runtime-efficiency' });
    assert.deepEqual(subjects(), ['suite:runtime-efficiency', 'binding:b-1']);
    assert.equal(heldPosts.length, 0);
    assert.equal(curRunning(), null);
    h.sync.value = { ...h.sync.peek(), phase: 'live' };
    await new Promise((r) => setTimeout(r, 40));
    await h.flush();

    // 2. onlyDue does not optimistically hide suites whose due status is server-computed.
    h.cbs.onRunHealth?.({ onlyDue: true });
    assert.deepEqual(subjects(), ['suite:runtime-efficiency', 'binding:b-1']);
    heldPosts.shift()!.resolve(jsonResp({ suites_run: 0, failures: 0, results: [] }));
    await h.flush();

    // 3. 0ms removal (before rAF/flush), count/verdict/badge sync, Project Health suite preserved, double-tap deduped.
    h.cbs.onRunHealth?.({ suiteId: 'runtime-efficiency' });
    h.cbs.onRunHealth?.({ suiteId: 'runtime-efficiency' });
    assert.equal(heldPosts.length, 1, 'double-tap on same suite is deduplicated');
    assert.deepEqual(subjects(), ['binding:b-1'], 'Needs You row removed synchronously at 0ms');
    assert.equal(curRunning(), 'runtime-efficiency');
    assert.equal(curData()?.attention_items_total, 1);
    assert.equal(curData()?.summary.needs_you_count, 1);
    assert.equal(curData()?.summary.blocking_count, 0);
    assert.equal(curData()?.summary.action_needed_count, 1);
    assert.equal(curData()?.summary.pending_triage_count, 1, 'triage count untouched');
    assert.equal(curData()?.verdict?.needs_you_count, 1);
    assert.equal(curData()?.verdict?.blocking_count, 0);
    assert.equal(curData()?.verdict?.severity, 'action_needed');
    assert.equal(curData()?.verdict?.by_kind?.gate, 0);
    assert.deepEqual(curHealth()?.suites.map((s) => s.suite_id), ['runtime-efficiency', 'verify-fast']);

    // 4. Mid-flight refresh updates base without resurrecting the running row; 403 read-only restores latest base.
    serverItems = [
      mkSuiteAlert('runtime-efficiency', 'Runtime Efficiency', 'timed out after 60s (v2)'),
      triageItem,
    ];
    h.cbs.onRefresh?.();
    await h.flush();
    assert.deepEqual(subjects(), ['binding:b-1'], 'mid-flight GET must not resurrect running suite row');
    const dgBefore403 = dashGets;
    heldPosts.shift()!.resolve(jsonResp({ error: 'read-only device scope' }, 403));
    await h.flush();
    assert.deepEqual(subjects(), ['suite:runtime-efficiency', 'binding:b-1']);
    assert.equal(curData()?.attention_items?.[0]?.detail, 'timed out after 60s (v2)');
    assert.equal(curRunning(), null);
    assert.equal(curHealthErr(), 'read-only device scope');
    assert.equal(dashGets, dgBefore403, '403 does not force reload');

    // 5. Live-epoch AbortError clears suppression and healthRunningSuite; 409 restores and reloads.
    h.cbs.onRunHealth?.({ suiteId: 'runtime-efficiency' });
    assert.deepEqual(subjects(), ['binding:b-1']);
    heldPosts.shift()!.reject(new DOMException('aborted', 'AbortError'));
    await h.flush();
    assert.deepEqual(subjects(), ['suite:runtime-efficiency', 'binding:b-1'], 'abort restores row');
    assert.equal(curRunning(), null);

    h.cbs.onRunHealth?.({ suiteId: 'runtime-efficiency' });
    assert.deepEqual(subjects(), ['binding:b-1']);
    const dgBefore409 = dashGets;
    heldPosts.shift()!.resolve(jsonResp({ error: 'suite config changed' }, 409));
    await h.flush();
    assert.deepEqual(subjects(), ['suite:runtime-efficiency', 'binding:b-1'], '409 restores row');
    assert.equal(curRunning(), null);
    assert.ok(dashGets > dgBefore409, '409 triggers fresh reload');

    // 6. HTTP 200 with still-failing/timed-out HealthRunReport restores row immediately (even before reload finishes)
    //    and refreshes updated detail once reload settles.
    h.cbs.onRunHealth?.({ suiteId: 'runtime-efficiency' });
    assert.deepEqual(subjects(), ['binding:b-1']);
    holdDash = true;
    serverItems = [
      mkSuiteAlert('runtime-efficiency', 'Runtime Efficiency', 'timed out after 60s (v3)', 1_000),
      triageItem,
    ];
    heldPosts.shift()!.resolve(jsonResp({
      suites_run: 1,
      failures: 1,
      results: [{
        suite_id: 'runtime-efficiency',
        status: 'error',
        display_status: 'run_error',
        error: 'timed out after 60s (v3)',
      }],
    }));
    await h.flush();
    assert.deepEqual(subjects(), ['suite:runtime-efficiency', 'binding:b-1'], 'still-red 200 restores row immediately');
    assert.equal(curRunning(), null);
    heldDashGets.shift()!(jsonResp(buildDash()));
    await h.flush();
    assert.equal(curData()?.attention_items?.[0]?.detail, 'timed out after 60s (v3)');
    holdDash = false;

    // 7. HTTP 200 pass stays hidden across a stale pre-refresh dashboard SWR snapshot while fresh /health
    //    confirms a newer clean run, then surfaces a subsequent newer failure immediately (never permanently hidden).
    h.cbs.onRunHealth?.({ suiteId: 'runtime-efficiency' });
    assert.deepEqual(subjects(), ['binding:b-1']);
    holdDash = true;
    holdHealth = true;
    dashNow = now + 5_000;
    const staleAlert = mkSuiteAlert('runtime-efficiency', 'Runtime Efficiency', 'timed out after 60s (v3)', 6_000);
    serverSuites = serverSuites.map((s) => (
      s.suite_id === 'runtime-efficiency'
        ? { ...s, last_run_at_ms: now + 5_000, last_status: 'pass', display_status: 'passing', last_error: null }
        : s
    ));
    heldPosts.shift()!.resolve(jsonResp({
      suites_run: 1,
      failures: 0,
      results: [{ suite_id: 'runtime-efficiency', status: 'pass', display_status: 'passing' }],
    }));
    await h.flush();
    assert.deepEqual(subjects(), ['binding:b-1'], 'stays hidden while post-200 reloads are in flight');
    // Dashboard returns stale cached alert before /health finishes.
    heldDashGets.shift()!(jsonResp(buildDash([staleAlert, triageItem])));
    await h.flush();
    assert.deepEqual(subjects(), ['binding:b-1'], 'stale dashboard waits for fresh /health');
    heldHealthGets.shift()!(jsonResp({ enabled: true, now_ms: dashNow, ratchet_warn_pct: 85, open_triage_count: 0, suites: serverSuites }));
    await h.flush();
    assert.deepEqual(subjects(), ['binding:b-1'], 'newer clean /health keeps stale dashboard alert suppressed');
    holdDash = false;
    holdHealth = false;

    // A subsequent newer failure at now + 60_000 immediately breaks suppression even before /health updates.
    dashNow = now + 61_000;
    serverItems = [mkSuiteAlert('runtime-efficiency', 'Runtime Efficiency', 'timed out after 60s (new)', 1_000)];
    h.cbs.onSelectWindow?.('24h');
    await h.flush();
    assert.deepEqual(subjects(), ['suite:runtime-efficiency'], 'newer failure is never suppressed');

    // 8. Last-row transition (1 -> 0) clears verdict & nav badge to null; clean pass reconciles cleanly,
    //    and a non-blocking triage-gate fail (needs_triage) also clears the run_health_suite alert.
    h.cbs.onRunHealth?.({ suiteId: 'runtime-efficiency' });
    assert.deepEqual(subjects(), []);
    assert.equal(curData()?.verdict?.needs_you_count, 0);
    assert.equal(curData()?.verdict?.severity, 'none');
    assert.equal(curData()?.verdict?.state, 'swarm_working');
    serverItems = [];
    serverSuites = serverSuites.map((s) => (
      s.suite_id === 'runtime-efficiency'
        ? { ...s, last_run_at_ms: now + 62_000, last_status: 'fail', display_status: 'needs_triage', last_error: null }
        : s
    ));
    heldPosts.shift()!.resolve(jsonResp({
      suites_run: 1,
      failures: 1,
      results: [{ suite_id: 'runtime-efficiency', status: 'fail', display_status: 'needs_triage' }],
    }));
    await h.flush();
    assert.deepEqual(subjects(), []);

    // 9. Run All hides both alerting suites; blocking_fail restores only the failing suite.
    dashNow = now + 120_000;
    serverItems = [
      mkSuiteAlert('runtime-efficiency', 'Runtime Efficiency', 'err a', 10_000),
      mkSuiteAlert('verify-fast', 'Fast Verifier', 'blocking gate failed', 10_000),
    ];
    h.cbs.onRefresh?.();
    await h.flush();
    assert.deepEqual(subjects(), ['suite:runtime-efficiency', 'suite:verify-fast']);
    h.cbs.onRunHealth?.({ force: true });
    assert.deepEqual(subjects(), []);
    serverItems = [mkSuiteAlert('verify-fast', 'Fast Verifier', 'blocking gate still failed', 500)];
    heldPosts.shift()!.resolve(jsonResp({
      suites_run: 2,
      failures: 1,
      results: [
        { suite_id: 'runtime-efficiency', status: 'pass', display_status: 'passing' },
        { suite_id: 'verify-fast', status: 'fail', display_status: 'blocking_fail' },
      ],
    }));
    await h.flush();
    assert.deepEqual(subjects(), ['suite:verify-fast']);

    // 10. Sibling kick_train: submit backoff (action_needed) hides at 0ms and rolls back on 500;
    //     bare promote kick without override_culprit_rev stays mounted (does not clear culprit block).
    serverItems = [submitBackoffItem, promoteCulpritItem, mkSuiteAlert('verify-fast', 'Fast Verifier', 'err', 500)];
    h.cbs.onRefresh?.();
    await h.flush();
    h.cbs.onControl?.({ action: 'kick_train', lane: 'submit' });
    h.cbs.onControl?.({ action: 'kick_train', lane: 'promote' });
    assert.deepEqual(subjects(), ['lane:promote', 'suite:verify-fast']);
    heldPosts.shift()!.resolve(jsonResp({ error: 'kick failed' }, 500));
    heldPosts.shift()!.resolve(jsonResp({ ok: true }));
    await h.flush();
    assert.deepEqual(subjects(), ['lane:submit', 'lane:promote', 'suite:verify-fast']);

    // 11. Store switch clears pendingHealthRuns and healthRunningSuite, ignoring stale completion.
    h.cbs.onRunHealth?.({ suiteId: 'verify-fast' });
    assert.deepEqual(subjects(), ['lane:submit', 'lane:promote']);
    assert.equal(curRunning(), 'verify-fast');
    const staleRun = heldPosts.shift()!;
    h.sync.value = { ...h.sync.peek(), storeId: 'store-b', lastSeq: 0 };
    await h.flush();
    assert.deepEqual(subjects(), ['lane:submit', 'lane:promote', 'suite:verify-fast']);
    assert.equal(curRunning(), null, 'scope switch resets healthRunningSuite');
    staleRun.resolve(jsonResp({ suites_run: 1, failures: 0, results: [{ suite_id: 'verify-fast', status: 'pass', display_status: 'passing' }] }));
    await h.flush();
    assert.deepEqual(subjects(), ['lane:submit', 'lane:promote', 'suite:verify-fast']);

    unregBadge();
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

  it('task-404: subtracts pipeline bands/drawers, projects stack-layered sources/executors & forwards legacy pipeline links', () => {
    const mod = fwMod as Record<string, unknown>;
    for (const removed of [
      'buildFlywheelPipelineStages',
      'buildFlywheelControlsModel',
      'buildFlywheelLaneActions',
      'describeFlywheelLane',
      'FLYWHEEL_LANE_SPECS',
      'resolveFlywheelLaneId',
      'reconcileQueuedPartition',
      'computeFlywheelXDomain',
      'computeFlywheelYDomain',
      'collectFlywheelItemSearchTags',
      'FLYWHEEL_ITEMS_PAGE_SIZE',
    ]) {
      assert.equal(mod[removed], undefined, `expected ${removed} to be deleted`);
    }

    const renderTs = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8');
    assert.equal(/@imp\/components\/plot|imp-plot|fw-plot/.test(`${renderTs}\n${css}`), false, 'plot/trends removed');
    assert.equal(/dataset\['band'\]\s*=\s*'(?:pipeline|items|trends)'/.test(renderTs), false, 'migrated bands removed');
    assert.equal(/fw-stage-grid|fw-stage-tile|fw-lane-bar|fw-lane-pill|fw-lane-btn|fw-cycle-pill|fw-item-row|fw-trends-body|_renderLaneDrawer/.test(`${renderTs}\n${css}`), false, 'migrated pipeline/lane/items/trends code & CSS removed');

    // Legacy pipeline deep-link resolution (fail-closed on bogus/traversal IDs; keeps kpi:revision & s1 local).
    const resolveRedirect = mod['resolveFlywheelPipelineRedirect'] as (
      p: Readonly<Record<string, unknown>>,
      legacyDrawer?: string,
    ) => Record<string, string> | null;
    assert.equal(typeof resolveRedirect, 'function');
    assert.deepEqual(resolveRedirect({ view: 'flywheel', section: 'pipeline' }), { view: 'tasks', tab: 'pipeline' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel', section: 'items', window: '6h' }), { view: 'tasks', tab: 'pipeline', window: '6h', section: 'items' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel', section: 'trends', window: '4d' }), { view: 'tasks', tab: 'pipeline', window: '4d', section: 'trends' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel', section: 'items', focus: 'task:task-9' }), { view: 'tasks', tab: 'pipeline', section: 'items', task: 'task-9' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel', drawer: 'lane:train' }), { view: 'tasks', tab: 'pipeline', focus: 'lane:train' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel' }, 'lane:promote'), { view: 'tasks', tab: 'pipeline', focus: 'lane:promote' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel', focus: 'batch:1426' }), { view: 'tasks', tab: 'pipeline', focus: 'batch:1426' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel', focus: 'kpi:cycle' }), { view: 'tasks', tab: 'pipeline', focus: 'kpi:cycle' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel', scope: 'submitted' }), { view: 'tasks', tab: 'pipeline', stage: 'promoting' });
    assert.deepEqual(resolveRedirect({ view: 'flywheel', tab: 'pipeline' }), { view: 'tasks', tab: 'pipeline' });
    assert.equal(resolveRedirect({ view: 'flywheel', focus: 'kpi:revision' }), null);
    assert.equal(resolveRedirect({ view: 'flywheel', focus: 's1', window: '4d', executor: 'local', source: 'ci' }), null);
    assert.equal(resolveRedirect({ view: 'flywheel', section: 'sources' }), null);
    assert.equal(resolveRedirect({ view: 'flywheel', drawer: 'lane:../evil' }), null);
    assert.equal(resolveRedirect({ view: 'flywheel', focus: 'lane:bogus' }), null);

    // Controller forwards legacy deep links when tasks is registered, and falls back gracefully when absent.
    const okFetch = async (url: string) =>
      jsonResp(url.includes('/health') ? { enabled: true, now_ms: 1_700_000_000_000, suites: [] } : mkDash());
    const navs: Array<{ p: Record<string, string>; opts?: { replace?: boolean } }> = [];
    const hFwd = mountFakeController(
      okFetch,
      { view: 'flywheel', drawer: 'lane:train', window: '6h' },
      ((p: Record<string, string>, opts?: { replace?: boolean }) => navs.push({ p, opts })) as (p: Record<string, string>) => void,
    );
    assert.deepEqual(navs[0], {
      p: { view: 'tasks', tab: 'pipeline', window: '6h', focus: 'lane:train' },
      opts: { replace: true },
    });
    assert.equal(hFwd.patches[0]?.drawerTarget, undefined);
    hFwd.abort();

    const noTasksNavs: Array<{ p: Record<string, string>; opts?: { replace?: boolean } }> = [];
    const hNoTasks = mountFakeController(
      okFetch,
      { view: 'flywheel', section: 'trends', drawer: 'lane:promote' },
      ((p: Record<string, string>, opts?: { replace?: boolean }) => noTasksNavs.push({ p, opts })) as (p: Record<string, string>) => void,
      { registeredViews: ['settings', 'flywheel'] },
    );
    assert.ok(noTasksNavs.every((n) => n.p['view'] !== 'tasks'), 'must not navigate to unregistered tasks page');
    assert.match(
      String(hNoTasks.patches.find((p) => p.actionError)?.actionError ?? ''),
      /Pipeline moved to Tasks/i,
    );
    hNoTasks.abort();

    // Stock single-source vs multi-source [[stack]] projection with stack_layer provenance & counts.
    const projectStack = mod['projectFlywheelStackModel'] as (d: Dash) => {
      sources: Array<{
        id: string;
        kind: string;
        triage: string;
        executor: string;
        executorLabel: string;
        enabled: boolean;
        stackLayer: string | null;
        shadowedLayers: readonly string[];
        pendingCount: number | null;
        activeCount: number;
      }>;
      executors: Array<{
        id: string;
        kind: string;
        enabled: boolean;
        stackLayer: string | null;
        shadowedLayers: readonly string[];
        pendingCount: number | null;
        activeCount: number;
      }>;
      enabledSourceCount: number;
      enabledExecutorCount: number;
      disabledCount: number;
    };
    assert.equal(typeof projectStack, 'function');

    const stockDash = mkDash({
      verdict: { state: 'healthy_idle', severity: 'none', needs_you_count: 0, blocking_count: 0, action_needed_count: 0, auto_fixing_count: 1, headline: 'All clear' },
      attention_items: [],
      auto_fixing: [{ subject: 'binding:fb-1', kind: 'triage_fix', title: 'Fix typo', source_id: 'feedback', task_id: 'task-10', age_ms: 5_000 }],
      sources: [{ id: 'feedback', label: 'Feedback', active_count: 0, landed_count: 2 }],
      executors: [{ id: 'impromptu', label: 'Impromptu', kind: 'impromptu', available: true, active_count: 1, landed_count: 2, changes_per_hr: 0.1 }],
      configured_sources: [
        { id: 'feedback', label: 'Feedback', kind: 'store_channel', triage: 'trusted_owners', executor: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
      ],
      configured_executors: [
        { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
      ],
    } as never);
    const stock = projectStack(stockDash);
    assert.equal(stock.enabledSourceCount, 1);
    assert.equal(stock.enabledExecutorCount, 1);
    assert.equal(stock.disabledCount, 0);
    assert.equal(stock.sources[0]?.stackLayer, 'base');
    assert.equal(stock.sources[0]?.triage, 'trusted_owners');
    assert.equal(stock.sources[0]?.pendingCount, 0);
    assert.equal(stock.sources[0]?.activeCount, 1);
    assert.match(fwMod.resolveFlywheelVerdict(stockDash).headline, /^Healthy · nothing needs you/);

    const multiDash = mkDash({
      source: 'all',
      attention_items: [
        { subject: 'binding:gh-1', kind: 'triage', severity: 'action_needed', priority: 2, title: 'Issue 1', detail: 'd', blocks_count: 0, age_ms: 1000, primary_action: 'accept_triage', binding_id: 'gh-1', source_id: 'gh_issues', executor_id: 'ext_exec' },
        { subject: 'binding:h-1', kind: 'triage', severity: 'action_needed', priority: 1, title: 'Health 1', detail: 'd', blocks_count: 0, age_ms: 1000, primary_action: 'accept_triage', binding_id: 'h-1', source_id: 'health:arch-oss', suite_id: 'arch-oss' },
        { subject: 'binding:sl-1', kind: 'triage', severity: 'action_needed', priority: 2, title: 'Shift left', detail: 'd', blocks_count: 0, age_ms: 1000, primary_action: 'accept_triage', binding_id: 'sl-1', source_id: 'shift_left' },
      ],
      sources: [
        { id: 'feedback', label: 'Feedback', active_count: 1, landed_count: 3 },
        { id: 'gh_issues', label: 'Issues', active_count: 2, landed_count: 1 },
        { id: 'health:arch-oss', label: 'Health: Arch', active_count: 1, landed_count: 0 },
      ],
      executors: [
        { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', available: true, active_count: 2, landed_count: 3, changes_per_hr: 0.1 },
        { id: 'ext_exec', label: 'External Runner', kind: 'external', available: true, active_count: 2, landed_count: 1, changes_per_hr: 0.1 },
      ],
      configured_sources: [
        { id: 'feedback', label: 'Feedback', kind: 'store_channel', triage: 'auto', executor: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
        { id: 'gh_issues', label: 'Issues', kind: 'github_issues', triage: 'manual', executor: 'ext_exec', enabled: true, stack_layer: 'user', shadowed_layers: ['org'] },
        { id: 'self', label: 'Self', kind: 'self', triage: 'manual', executor: 'impromptu', enabled: true, stack_layer: 'user', shadowed_layers: [] },
        { id: 'retired', label: 'Retired', kind: 'external', triage: 'manual', executor: 'impromptu', enabled: false, stack_layer: 'user', shadowed_layers: ['base'] },
      ],
      configured_executors: [
        { id: 'impromptu', label: 'Impromptu', kind: 'impromptu', enabled: true, stack_layer: 'base', shadowed_layers: [] },
        { id: 'ext_exec', label: 'External Runner', kind: 'external', enabled: true, stack_layer: 'user', shadowed_layers: [] },
      ],
    } as never);
    const multi = projectStack(multiDash);
    assert.equal(multi.enabledSourceCount, 3);
    assert.equal(multi.enabledExecutorCount, 2);
    assert.equal(multi.disabledCount, 1);
    assert.deepEqual(
      multi.sources.map((s) => [s.id, s.stackLayer, [...s.shadowedLayers], s.pendingCount, s.activeCount, s.enabled]),
      [
        ['feedback', 'base', [], 0, 1, true],
        ['gh_issues', 'user', ['org'], 1, 2, true],
        ['self', 'user', [], 2, 1, true],
        ['retired', 'user', ['base'], 0, 0, false],
      ],
    );
    assert.equal(multi.executors.find((e) => e.id === 'impromptu')?.pendingCount, 2);
    assert.equal(multi.executors.find((e) => e.id === 'ext_exec')?.pendingCount, 1);

    // Filtered dashboard never fabricates 0 pending for unselected sources without explicit pending_count.
    const filtered = projectStack({ ...multiDash, source: 'gh_issues', attention_items: [multiDash.attention_items![0]!] });
    assert.equal(filtered.sources.find((s) => s.id === 'gh_issues')?.pendingCount, 1);
    assert.equal(filtered.sources.find((s) => s.id === 'feedback')?.pendingCount, null);

    // External executor configured via kind === 'external' triggers one-way confirm gate even without prefix.
    const extGate = fwMod.describeFlywheelTriageConfirm(
      { bindingId: 'gh-1', action: 'accept', executor: 'ext_exec' },
      null,
      multiDash,
    );
    assert.equal(extGate?.reversibility, 'one-way');
    assert.equal(
      fwMod.describeFlywheelTriageConfirm({ bindingId: 'gh-1', action: 'accept', executor: 'impromptu' }, null, multiDash),
      null,
    );
  });

  it('removes redundant Controls overlay UI/CSS and keeps Filters, Refresh, resolved-triage label & shared icons intact', () => {
    const renderSrc = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

    for (const forbidden of [
      /Operator Controls/,
      /dataset\['action'\]\s*=\s*'controls'/,
      /type:\s*'controls'/,
      /\baux\s*===\s*'controls'/,
      /\b_controlsBtn\b/,
      /\b_buildControlsNodes\b/,
      /\b_popControlsSig\b/,
      /\b_sheetControlsSig\b/,
      /\b_pendingControlFocusSlot\b/,
      /\b_replaceControlsBody\b/,
      /\b_controlsModel\b/,
      /\b_runControlCmd\b/,
      /\bfw-ctrl-/,
      /data-control-cmd/,
      /data-control-slot/,
    ]) {
      assert.doesNotMatch(renderSrc, forbidden, `flywheel_render.ts must drop ${forbidden}`);
    }
    assert.match(renderSrc, /flywheel:cmd:open_resolved/, 'page search exposes open_resolved command');

    for (const forbidden of [
      /\.fw-ctrl-/,
      /data-pop-kind=['"]controls['"]/,
      /data-control-cmd/,
      /data-control-group/,
      /\.fw-band0-end\s*>\s*\[data-action=['"](?:filters|refresh)['"]\][^{]*\{[^}]*display:\s*none/s,
      /\.(?:fw-band0|fw-calm-card|fw-filter-pill)[^{]*\{[^}]*\b(?:border|padding|margin|inset)-(?:left|right)\b/s,
    ]) {
      assert.doesNotMatch(css, forbidden, `flywheel.css must drop ${forbidden}`);
    }

    assert.equal(iconMod.hasIcon('filter'), true);
    assert.equal(iconMod.hasIcon('inbox'), true);
    const fmt = (fwRenderMod as Record<string, unknown>)['formatResolvedTriageLabel'] as
      | ((counts: { snoozed: number; dismissed: number }) => string)
      | undefined;
    assert.equal(typeof fmt, 'function', 'formatResolvedTriageLabel is exported from flywheel_render.ts');
    assert.equal(fmt!({ snoozed: 0, dismissed: 0 }), '');
    assert.equal(fmt!({ snoozed: 1, dismissed: 0 }), '1 snoozed');
    assert.equal(fmt!({ snoozed: 0, dismissed: 3 }), '3 dismissed');
    assert.equal(fmt!({ snoozed: 2, dismissed: 4 }), '2 snoozed · 4 dismissed');
    assert.equal((fwRenderMod as Record<string, unknown>)['buildFlywheelControlsModel'], undefined);
    assert.equal((fwRenderMod as Record<string, unknown>)['buildFlywheelLaneActions'], undefined);
  });

  it('projects structured shift-left triage context safely and drops untrusted related task IDs', () => {
    const trusted = fwMod.projectFlywheelTriageDetail('b-sl', {
      binding_id: 'b-sl',
      title: '[shift-left:boundary] legacy',
      body_preview: 'fallback preview',
      item_kind: 'shift_left_ratchet',
      kind_label: 'Recurring defect',
      trusted_author: true,
      triage_status: 'pending',
      revision_fingerprint: 'rev-sl-1',
      context: {
        headline: '2 review rejections tagged "boundary"',
        summary: 'task-159 (Plugin scaffold) · task-496 (Runtime audit)',
        why_it_matters: 'Triggered by 2 occurrences in a 14-day window.',
        recommendation: 'Check for a shared contract or close as no_code.',
        downsides: 'Broad regexes cause false positives and merge friction.',
        caveat: 'No concrete guard is drafted yet.',
        scope_label: 'Candidate targets: tools/verify/doctor.sh, tools/eval/',
        finding_count: 3,
        findings: [
          { summary: 'task-159 · Plugin scaffold', location: 'docs · done', detail: 'Dotted widget kind' },
          { summary: '' },
          { summary: 'task-496 · Runtime audit', detail: '(P1-1) bare binary_path' },
        ],
        related_task_ids: ['task-159', 'task-496', 'not-a-task'],
      },
    }) as unknown as Record<string, unknown>;
    assert.equal(trusted['trusted'], true);
    assert.equal(trusted['rawItemKind'], 'shift_left_ratchet');
    const ctx = trusted['context'] as Record<string, unknown>;
    assert.ok(ctx, 'expected structured context');
    assert.equal(ctx['headline'], '2 review rejections tagged "boundary"');
    assert.equal(ctx['downsides'], 'Broad regexes cause false positives and merge friction.');
    assert.equal(ctx['caveat'], 'No concrete guard is drafted yet.');
    assert.equal(ctx['findingCount'], 3);
    assert.equal((ctx['findings'] as unknown[]).length, 2);
    assert.deepEqual(ctx['relatedTaskIds'], ['task-159', 'task-496']);

    const untrusted = fwMod.projectFlywheelTriageDetail('b-ext', {
      binding_id: 'b-ext',
      title: 'External',
      item_kind: 'issue',
      trusted_author: false,
      context: {
        downsides: '<img src=x>\u202E',
        related_task_ids: ['task-159'],
      },
    }) as unknown as Record<string, unknown>;
    assert.equal(untrusted['trusted'], false);
    assert.deepEqual((untrusted['context'] as Record<string, unknown>)['relatedTaskIds'], []);

    const legacy = fwMod.projectFlywheelTriageDetail('b-leg', {
      binding_id: 'b-leg',
      title: 'Legacy',
      body_preview: 'plain legacy body',
    }) as unknown as Record<string, unknown>;
    assert.equal(legacy['context'] ?? null, null);
    assert.equal(legacy['body'], 'plain legacy body');
  });

  it('escapes control, bidi, invisible, and Plane-14 tag text via shared escapeApprovalText while preserving newlines', () => {
    const esc = fwRenderMod.escapeFwTriageText;
    assert.equal(typeof esc, 'function', 'escapeFwTriageText is exported from flywheel_render.ts');

    const cases: ReadonlyArray<readonly [string, string, string]> = [
      ['\u00AD', '\\u{AD}', 'soft hyphen U+00AD'],
      ['\u2028', '\\u{2028}', 'line separator U+2028'],
      ['\u2029', '\\u{2029}', 'paragraph separator U+2029'],
      ['\u202E', '\\u{202E}', 'RLO U+202E'],
      ['\u2066', '\\u{2066}', 'LRI U+2066'],
      ['\uFEFF', '\\u{FEFF}', 'BOM U+FEFF'],
      ['\u{E0000}', '\\u{E0000}', 'Plane-14 tag start U+E0000'],
      ['\u{E0001}', '\\u{E0001}', 'Plane-14 language tag U+E0001'],
      ['\u{E007F}', '\\u{E007F}', 'Plane-14 cancel tag U+E007F'],
      ['\x00\x07\x0B\x1F\x7F\x9F\u061C\u200B\u200D\u200F\u2060\u2069\u206F',
        '\\u{0}\\u{7}\\u{B}\\u{1F}\\u{7F}\\u{9F}\\u{61C}\\u{200B}\\u{200D}\\u{200F}\\u{2060}\\u{2069}\\u{206F}',
        'C0/C1, ALM, zero-width, and format/isolate controls'],
      ['a\tb', 'a\\tb', 'tab'],
      ['a\rb', 'a\\rb', 'bare carriage return'],
      ['a\r\nb', 'a\\r\nb', 'CRLF keeps CR escaped and LF preserved'],
      ['line 1\nline 2\n\nline 4', 'line 1\nline 2\n\nline 4', 'multi-line LF boundaries'],
      ['\n', '\n', 'single LF'],
      ['\nlead\ntrail\n', '\nlead\ntrail\n', 'leading and trailing LF'],
      [
        'first\t\u00AD\u2028\r\nsecond\u2029\u202E\u2066\uFEFF\u{E0001}\n\\\n<img src=x onerror=alert(1)>',
        'first\\t\\u{AD}\\u{2028}\\r\nsecond\\u{2029}\\u{202E}\\u{2066}\\u{FEFF}\\u{E0001}\n\\\n<img src=x onerror=alert(1)>',
        'mixed multi-line payload',
      ],
    ];
    for (const [input, want, label] of cases) {
      const got = esc(input);
      assert.equal(got, want, label);
      assert.equal(esc(got), got, `idempotent: ${label}`);
    }

    for (const preserved of [
      '',
      'plain triage summary',
      'a   b\n  c     d  ',
      '<img src=x onerror=alert(1)>',
      'C:\\temp\\new\\t\\n\\r\\u{AD}\\u{202E}\\u{E0001}',
      'مرحبا بالعالم\nשלום עולם',
      '你好世界 こんにちは 안녕하세요',
      '🚀 ✅ 🎉 😀 👍🏽 🛡️',
    ]) {
      assert.equal(esc(preserved), preserved);
      assert.equal(esc(esc(preserved)), preserved);
    }

    const renderSrc = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    assert.match(renderSrc, /import\s*\{[^}]*\bescapeApprovalText\b[^}]*\}\s*from\s*['"]@imp\/core\/format['"]/);
    for (const name of readdirSync(FW_UI).filter((f) => f.endsWith('.ts'))) {
      const src = readFileSync(resolve(FW_UI, name), 'utf8');
      assert.equal(
        /\bFW_UNSAFE_TEXT_RE\b|\\u\{e0000\}|\\u00ad|\\u200[b-f]|\\u202[89a-e]|\\u206[0-9a-f]|\\u061c|\\ufeff/i.test(src),
        false,
        `${name} must reuse escapeApprovalText instead of a duplicate control/bidi regex`,
      );
    }
  });

  it('task-603: dispatches in-place task nudge/snooze/unblock/decide with 0ms optimistic hide, CAS rollback, approval confirm gate, and 0 cold /api/tasks GETs', async () => {
    const calls: Array<{ url: string; method: string; body: Record<string, unknown> | null }> = [];
    let nextStatus = 200;
    let nextBody: Record<string, unknown> = { ok: true, node_version: 8, task: { id: 'task-s2', version: 8 } };
    const dashWithTasks = mkDash({
      attention_items: [
        {
          subject: 'task:task-s2',
          kind: 'stranded',
          severity: 'action_needed',
          priority: 1,
          title: 'Unblock stranded migration',
          detail: 'Prerequisite already landed',
          blocks_count: 2,
          age_ms: 90_000,
          primary_action: 'open_task',
          task_id: 'task-s2',
          raw_status: 'blocked',
          task_version: 7,
          why_it_matters: 'Downstream slices wait on this task.',
          recommendation: 'Unblock to return it to the queue.',
        },
        {
          subject: 'task:task-gate',
          kind: 'gate',
          severity: 'action_needed',
          priority: 1,
          title: 'Choose schema format',
          detail: 'Pick v2 or v3',
          blocks_count: 0,
          age_ms: 60_000,
          primary_action: 'open_task',
          task_id: 'task-gate',
          raw_status: 'needs_decision',
          task_version: 3,
          thread_id: 'fw-thread-gate',
          decision: {
            id: 'dec-1',
            kind: 'choice',
            question: 'Which format?',
            options: ['Use v2', 'Use v3'],
            recommendation: 'Use v2',
          },
        },
      ],
      attention_items_total: 2,
      verdict: {
        state: 'needs_you',
        severity: 'action_needed',
        headline: '2 need you',
        needs_you_count: 2,
        blocking_count: 0,
        action_needed_count: 2,
        auto_fixing_count: 0,
      },
    });
    const h = mountFakeController(async (url, init) => {
      const method = (init?.method ?? 'GET').toUpperCase();
      const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : null;
      calls.push({ url, method, body });
      if (url.startsWith('/api/flywheel/dashboard')) return jsonResp(dashWithTasks);
      if (url.startsWith('/api/flywheel/health')) return jsonResp({ suites: [], triage_counts: { pending: 0, deferred: 0, accepted: 0, rejected: 0 } });
      if (url.startsWith('/api/tasks/')) return jsonResp(nextBody, nextStatus);
      return jsonResp({}, 404);
    });
    try {
      await h.flush();
      assert.equal(calls.some((c) => c.url.startsWith('/api/tasks/')), false, 'zero cold /api/tasks fetch');

      // Approval decision kind requires modal <imp-confirm-gate>; choice resolves directly.
      const gateApproval = fwMod.describeFlywheelTaskActionConfirm({
        action: 'decide', taskId: 'task-gate', decisionId: 'dec-2', decisionKind: 'approval', answer: 'Approve',
      });
      assert.ok(gateApproval && gateApproval.title.includes('approval'), 'approval decision gated by confirmGate');
      assert.equal(
        fwMod.describeFlywheelTaskActionConfirm({
          action: 'decide', taskId: 'task-gate', decisionId: 'dec-1', decisionKind: 'choice', answer: 'Use v2',
        }),
        null,
      );

      // S4b: without a host navigator, task drawer delegation fails closed with FLYWHEEL_TASK_MOVED_MSG (no duplicate drawer).
      h.cbs.onDrawerChange?.({ kind: 'task', id: 'task-gate' });
      await h.flush();
      assert.equal(
        h.patches.some((p) => p.actionError === fwMod.FLYWHEEL_TASK_MOVED_MSG),
        true,
        'no-navigator task delegation surfaces FLYWHEEL_TASK_MOVED_MSG',
      );
      const renderSrc = readFileSync(resolve(HERE, '../flywheel_render.ts'), 'utf8');
      assert.equal(renderSrc.includes('Accept default'), false, 'Accept default label retired');

      // Nudge sends POST /api/tasks/{id}/nudge without removing the card.
      const ctrl = h.controller!;
      await ctrl.taskAction({ action: 'nudge', taskId: 'task-s2', title: 'Unblock stranded migration' });
      const nudgeCall = calls.find((c) => c.url === '/api/tasks/task-s2/nudge');
      assert.equal(nudgeCall?.method, 'POST');

      // Snooze 24h sends PATCH /api/tasks/{id} with deferred_until_ms + expected_version and hides card at 0ms.
      nextStatus = 200;
      const snoozeUntil = 1_700_000_000_000 + 86_400_000;
      const pSnooze = ctrl.taskAction({ action: 'snooze', taskId: 'task-s2', untilMs: snoozeUntil, expectedVersion: 7 });
      const midIds = (h.patches.at(-1)?.data?.attention_items ?? []).map((it) => it.subject);
      assert.equal(midIds.includes('task:task-s2'), false, '0ms optimistic hide on snooze');
      await pSnooze;
      const snoozeCall = calls.find((c) => c.url === '/api/tasks/task-s2' && c.method === 'PATCH');
      assert.equal(snoozeCall?.body?.['deferred_until_ms'], snoozeUntil);
      assert.equal(snoozeCall?.body?.['expected_version'], 7);

      // 409 CAS conflict & 403/500 on Unblock roll back optimistic hide.
      nextStatus = 409;
      nextBody = { error: 'version mismatch' };
      await ctrl.taskAction({ action: 'unblock', taskId: 'task-s2', priorStatus: 'blocked', expectedVersion: 7 });
      const unblockCall = calls.find((c) => c.url === '/api/tasks/task-s2' && c.method === 'PATCH' && c.body?.['status'] === 'todo');
      assert.ok(unblockCall, 'sent PATCH status:todo');
      const after409Ids = (h.patches.at(-1)?.data?.attention_items ?? []).map((it) => it.subject);
      assert.equal(after409Ids.includes('task:task-s2'), true, '409 CAS rolls back optimistic hide');

      nextStatus = 403;
      nextBody = { error: 'forbidden' };
      await ctrl.taskAction({ action: 'unblock', taskId: 'task-s2', priorStatus: 'blocked', expectedVersion: 7 });
      assert.equal((h.patches.at(-1)?.data?.attention_items ?? []).some((it) => it.subject === 'task:task-s2'), true, '403 rolls back optimistic hide');

      // In-place choice decision sends POST /api/tasks/{id}/decide with strict TaskDecideReq fields.
      nextStatus = 200;
      nextBody = { ok: true, task: { id: 'task-gate', version: 4 } };
      await ctrl.taskAction({
        action: 'decide', taskId: 'task-gate', decisionId: 'dec-1', decisionKind: 'choice', answer: 'Use v2', expectedVersion: 3,
      });
      const decideCall = calls.find((c) => c.url === '/api/tasks/task-gate/decide');
      assert.equal(decideCall?.method, 'POST');
      assert.equal(decideCall?.body?.['action'], 'resolve');
      assert.equal(decideCall?.body?.['decision_id'], 'dec-1');
      assert.equal(decideCall?.body?.['answer'], 'Use v2');
      assert.equal(decideCall?.body?.['expected_version'], 3);

      // Offline task actions fail closed with E_OFFLINE_ONE_WAY.
      assert.equal(fwMod.isFlywheelOnlineOnlyAction({ kind: 'task_action', action: 'nudge' }), true);
      assert.equal(fwMod.isFlywheelOnlineOnlyAction({ kind: 'task_action', action: 'snooze' }), true);
      assert.equal(fwMod.isFlywheelOnlineOnlyAction({ kind: 'task_action', action: 'unblock' }), true);
      assert.equal(fwMod.isFlywheelOnlineOnlyAction({ kind: 'task_action', action: 'decide' }), true);
      h.sync.value = { ...h.sync.peek(), phase: 'offline' };
      await h.flush();
      await assert.rejects(
        () => ctrl.taskAction({ action: 'nudge', taskId: 'task-s2' }),
        (e: unknown) => fwMod.isFlywheelOfflineError(e),
      );
    } finally {
      h.abort();
    }
  });

  it('task-512: adopts @imp/components/section sticky hierarchy on main bands, nested Sources/Executors, and detail drawer without breaking .fw-band0 or docked drawer layering', () => {
    const renderSrc = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    const css = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.match(renderSrc, /attachStickySections/);
    assert.match(renderSrc, /anchorCollapsedStickyHeader/);
    assert.match(renderSrc, /maxMobileLevels:\s*1/);
    assert.doesNotMatch(renderSrc, /markFwSticky\(band1,|markFwSticky\(autoFixCard,/);
    assert.match(renderSrc, /markFwSticky\(sourcesCard,\s*sourcesToggle,\s*false\)/);
    assert.match(renderSrc, /mkFwStickyHead\(doc,\s*sourcesGroup,\s*'fw-stack-heading',\s*'Sources'\)/);
    assert.match(renderSrc, /mkFwStickyHead\(doc,\s*executorsGroup,\s*'fw-stack-heading',\s*'Executors'\)/);
    assert.match(renderSrc, /markFwSticky\(card,\s*head,\s*true\)/);
    assert.match(renderSrc, /markFwSticky\(sec,\s*head,\s*true\)/);
    assert.doesNotMatch(renderSrc, /markFwSticky\(body,\s*head/);
    assert.match(renderSrc, /--_sticky-base/);
    assert.doesNotMatch(renderSrc, /--imp-sticky-base/);
    assert.match(css, /\.fw-card\[data-imp-sticky-section\]\s*\{\s*overflow:\s*visible;/);
    assert.match(css, /\.fw-detail-sheet \.imp-section-sticky-head\s*\{[^}]*--_sticky-bg:\s*var\(--imp-surface-overlay\)/s);
    assert.doesNotMatch(css, /data-imp-host='ios'/);
    assert.match(css, /imp-flywheel-view \.imp-section-sticky-head :focus-visible/);
    assert.match(css, /\.fw-band0\s*\{[^}]*z-index:\s*calc\(var\(--imp-z-sticky\)\s*\+\s*3\)/s);
    assert.match(css, /\.fw-status-strip\s*\{[^}]*z-index:\s*calc\(var\(--imp-z-sticky\)\s*\+\s*3\)/s);
    assert.match(css, /\.fw-fold-toggle:hover\s*\{\s*background-image:\s*linear-gradient\(/);
    assert.match(css, /forced-colors:\s*active/);
  });

  it('task-7069: routes flywheel UI over /api/v1/* + agent_command in Direct-Store mode with Rust wire shapes, request_hash dedupe/conflict, policy:swarm.task_dispatch.pause, error propagation, and legacy fallback', async () => {
    const { createHash } = await import('node:crypto');
    const fwOff = await import('../flywheel_offline.ts');
    const calls: Array<{ readonly method: string; readonly path: string; readonly body: unknown }> = [];
    let leadError = '';
    let bindingRev = 'rev-1';
    let bindingExec = 'impromptu';
    const seenCommits = new Map<string, string>();
    const canon = (v: unknown): string => {
      if (v === null || typeof v !== 'object') return JSON.stringify(v);
      if (Array.isArray(v)) return `[${v.map((x) => canon(x === undefined ? null : x)).join(',')}]`;
      const r = v as Record<string, unknown>;
      return `{${Object.keys(r).filter((k) => r[k] !== undefined).sort().map((k) => `${JSON.stringify(k)}:${canon(r[k])}`).join(',')}}`;
    };
    const mkClient = (direct: boolean) => ({
      baseUrl: '',
      instanceId: 'test',
      ...(direct ? { directStore: { mode: 'auto' as const, autoDetect: true, principal: 'human:alice' } } : {}),
      resolveUrl: (p: string) => p,
      isPluginAssetUrl: () => false,
      openSse: () => ({ close: () => {}, addEventListener: () => {} }) as unknown as import('@imp/core/host/client').EventSourceLike,
      fetchBlobObjectUrl: async () => '',
      async json<T>(p: string, init?: RequestInit): Promise<T> {
        const r = await this.fetch(p, init);
        return r.json() as Promise<T>;
      },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const method = (init?.method ?? 'GET').toUpperCase();
        const rawBody = typeof init?.body === 'string' ? JSON.parse(init.body) as unknown : null;
        calls.push({ method, path: p, body: rawBody });
        if (p === '/config.json') {
          return new Response(JSON.stringify(direct ? { stores: [{ id: 's1', url: '/stores/s1' }], activeStoreId: 's1' } : { stores: [] }), { status: 200 });
        }
        if (!direct && p.startsWith('/api/flywheel/')) {
          return new Response(JSON.stringify({ ok: true, legacy: true }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/read') {
          assert.equal((rawBody as Record<string, unknown>)['op'], 'read');
          const rd = (rawBody as { readonly read: Record<string, unknown> }).read;
          if ('Node' in rd) {
            const id = (rd['Node'] as { readonly id: string }).id;
            if (id.startsWith('cmd:')) {
              const body = leadError ? { error: { code: 'E_APPROVAL_REQUIRED', message: leadError } } : { result: {} };
              return new Response(JSON.stringify({ result: { Node: { id, owner: 'human:alice', tags: ['agent_command', leadError ? 'status:failed' : 'status:succeeded'], body, version: 2, updated_at: 1000 } } }), { status: 200 });
            }
            if (id === 'flywheel_binding:b1') {
              return new Response(JSON.stringify({ result: { Node: { id: 'flywheel_binding:b1', owner: 'agent:flywheel', tags: ['flywheel_binding', 'triage:pending'], body: { binding_id: 'b1', status: 'pending', title: 'Fix drift', revision: bindingRev, executor: bindingExec }, version: 2, updated_at: 1000 } } }), { status: 200 });
            }
            if (id === 'task-99') {
              return new Response(JSON.stringify({ result: { Node: { id: 'task-99', owner: 'agent:tasks', tags: ['task', 'status:blocked'], body: { title: 'Blocked', status: 'blocked', priority: 1 }, version: 4, updated_at: 2000 } } }), { status: 200 });
            }
            return new Response(JSON.stringify({ result: { Node: null } }), { status: 200 });
          }
        }
        if (p === '/stores/s1/api/v1/query') {
          const q = (rawBody as { readonly query: { readonly tag?: string; readonly require_tags?: readonly string[]; readonly limit?: number; readonly include_out_edges?: boolean } }).query;
          assert.ok((q.limit ?? 0) <= 200);
          assert.equal(q.include_out_edges, true);
          assert.equal(typeof q.tag, 'string');
          if (q.tag === 'flywheel_binding') {
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'flywheel_binding:b1', owner: 'agent:flywheel', tags: ['flywheel_binding', 'triage:pending'], body: { binding_id: 'b1', status: 'pending', title: 'Fix drift', revision: bindingRev, executor: bindingExec }, version: 2, updated_at: 1000 } }], exhausted: true } }), { status: 200 });
          }
          return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/commit') {
          const cb = rawBody as { readonly client_op_id: string; readonly preconditions?: readonly Record<string, unknown>[]; readonly ops: readonly Record<string, unknown>[] };
          for (const pre of cb.preconditions ?? []) {
            if ('NodeVersion' in pre) {
              const nv = pre['NodeVersion'] as Record<string, unknown>;
              assert.equal(typeof nv['expected'], 'number');
              assert.equal('version' in nv, false);
            }
          }
          const reqHash = createHash('sha256').update(canon({ preconditions: cb.preconditions ?? [], ops: cb.ops })).digest('hex');
          const prevHash = seenCommits.get(cb.client_op_id);
          if (prevHash !== undefined) {
            if (prevHash !== reqHash) return new Response(JSON.stringify({ ok: false, code: 'E_CONFLICT', error: 'client_op_id hash mismatch' }), { status: 409 });
            return new Response(JSON.stringify({ head_seq: 88, deduped: true }), { status: 200 });
          }
          seenCommits.set(cb.client_op_id, reqHash);
          return new Response(JSON.stringify({ head_seq: 88, deduped: false }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/ops/op-fw-1') {
          return new Response(JSON.stringify({ record: { status: 'committed', seq: 88 } }), { status: 200 });
        }
        if (p === '/stores/s1/api/v1/ops/op-fw-unk') {
          return new Response(JSON.stringify({ ok: false, code: 'E_OP_UNKNOWN', record: { status: 'unknown' } }), { status: 409 });
        }
        if (p === '/stores/s1/api/v1/ops/op-fw-500') {
          return new Response(JSON.stringify({ ok: false, error: 'backend unavailable' }), { status: 500 });
        }
        return new Response(JSON.stringify({ error: `unexpected path ${p}` }), { status: 404 });
      },
    }) as unknown as import('@imp/core/host/client').ImpClient & { readonly baseUrl?: string };

    // 1. Empty stores: [] never activates Direct-Store mode
    const legRes = await fwOff.flywheelDirectFetch(mkClient(false), '/api/flywheel/dashboard');
    assert.equal(legRes, null);

    // 2. Direct-Store active via /config.json non-empty stores & reads policy:swarm.task_dispatch.pause
    const dsClient = mkClient(true);
    const dashRes = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h');
    assert.equal(dashRes?.status, 200);
    const dashJson = await dashRes!.json() as { summary: { pending_triage_count: number } };
    assert.equal(dashJson.summary.pending_triage_count, 1);
    assert.equal(
      calls.some((c) => c.path === '/stores/s1/api/v1/read' && ((c.body as { read?: { Node?: { id?: string } } }).read?.Node?.id === 'policy:swarm.task_dispatch.pause')),
      true,
    );

    const healthRes = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/health');
    assert.equal(healthRes?.status, 200);

    const triageRes = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/triage?status=pending');
    assert.equal(triageRes?.status, 200);

    const taskRes = await fwOff.flywheelDirectFetch(dsClient, '/api/tasks/task-99');
    assert.equal(taskRes?.status, 200);

    // 3. One-way control (kick_train) writes approval node with op + params_sha256, and retries are byte-identical!
    const kPayload = { action: 'kick_train', lane: 'promote', override_culprit_rev: 123, reason: 'fixed', client_op_id: 'retry-fw-1' };
    const k1 = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/control', { method: 'POST', body: JSON.stringify(kPayload) });
    const k2 = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/control', { method: 'POST', body: JSON.stringify(kPayload) });
    assert.equal(k1?.status, 200);
    const k1Json = await k1!.json() as { head_seq: number; deduped: boolean };
    assert.equal(k1Json.head_seq, 88);
    assert.equal(k1Json.deduped, false);
    assert.equal(k2?.status, 200);
    assert.equal(((await k2!.json()) as { deduped: boolean }).deduped, true);
    const fwCommits = calls.filter((c) => c.path === '/stores/s1/api/v1/commit' && (c.body as { client_op_id?: string }).client_op_id === 'retry-fw-1');
    assert.equal(fwCommits.length, 2);
    assert.equal(JSON.stringify((fwCommits[0]!.body as { ops: unknown }).ops), JSON.stringify((fwCommits[1]!.body as { ops: unknown }).ops));
    const approvalPut = ((fwCommits[0]!.body as { ops: Array<Record<string, unknown>> }).ops[0]!['PutNode']) as { body: Record<string, unknown> };
    assert.equal(approvalPut.body['op'], 'flywheel.control');
    const assignedTo = (ops: Array<Record<string, unknown>>): unknown =>
      ops.map((o) => o['PutEdge'] as Record<string, unknown> | undefined).find((e) => e?.['kind'] === 'assigned_to')?.['dst'];
    assert.equal(assignedTo((fwCommits[0]!.body as { ops: Array<Record<string, unknown>> }).ops), 'agent:lead');
    assert.equal(approvalPut.body['params_sha256'], createHash('sha256').update(canon(kPayload)).digest('hex'));

    // 4. GET /api/v1/ops/{id} unwraps { record }, handles 409 E_OP_UNKNOWN, and propagates 5xx status
    const opOk = await fwOff.flywheelDirectFetch(dsClient, '/api/ops/op-fw-1');
    assert.equal(opOk?.status, 200);
    assert.equal(((await opOk!.json()) as { headSeq: number }).headSeq, 88);
    const opUnk = await fwOff.flywheelDirectFetch(dsClient, '/api/ops/op-fw-unk');
    assert.equal(opUnk?.status, 409);
    const opErr = await fwOff.flywheelDirectFetch(dsClient, '/api/ops/op-fw-500');
    assert.equal(opErr?.status, 500);

    // 5. 409 conflict on triage revision mismatch & NodeVersion.expected on defer commit
    bindingRev = 'rev-2';
    const confl = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/triage/flywheel_binding%3Ab1/defer', {
      method: 'POST',
      body: JSON.stringify({ expected_revision: 'rev-1', client_op_id: 'triage-confl-1' }),
    });
    assert.equal(confl?.status, 409);
    const okDefer = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/triage/flywheel_binding%3Ab1/defer', {
      method: 'POST',
      body: JSON.stringify({ expected_revision: 'rev-2', client_op_id: 'triage-ok-1' }),
    });
    assert.equal(okDefer?.status, 200);
    const deferCommit = calls.find((c) => c.path === '/stores/s1/api/v1/commit' && (c.body as { client_op_id?: string }).client_op_id === 'triage-ok-1');
    assert.equal(((deferCommit?.body as { preconditions?: Array<{ NodeVersion?: { expected?: number } }> })?.preconditions?.[0]?.NodeVersion?.expected), 2);
    // An external executor needs the lead's approval. Accept co-commits the binding write, so the handler must expect the bumped version.
    bindingExec = 'jira';
    const okAccept = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/triage/flywheel_binding%3Ab1/accept', {
      method: 'POST',
      body: JSON.stringify({ expected_revision: 'rev-2', client_op_id: 'triage-accept-1' }),
    });
    assert.equal(okAccept?.status, 200);
    const acceptOps = (calls.find((c) => c.path === '/stores/s1/api/v1/commit' && (c.body as { client_op_id?: string }).client_op_id === 'triage-accept-1')!.body as { ops: Array<Record<string, unknown>> }).ops;
    assert.equal(assignedTo(acceptOps), 'agent:lead');
    const acceptCmd = acceptOps.map((o) => o['PutNode'] as { id: string; body?: Record<string, unknown> } | undefined).find((n) => n?.id.startsWith('cmd:'));
    assert.equal((acceptCmd?.body?.['params'] as Record<string, unknown>)['expected_version'], 3);

    // The lead refusing a committed command is a failure, and an accepted binding goes back to pending.
    leadError = 'permission denied';
    const refused = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/triage/flywheel_binding%3Ab1/accept', {
      method: 'POST',
      body: JSON.stringify({ expected_revision: 'rev-2', client_op_id: 'triage-refused-1' }),
    });
    assert.equal(refused?.status, 400);
    assert.match((await refused!.json() as { error: string }).error, /permission denied/);
    const revert = calls.find((c) => (c.body as { client_op_id?: string } | null)?.client_op_id === 'triage-refused-1-revert')!.body as { preconditions: unknown; ops: Array<{ PutNode: { tags: string[] } }> };
    assert.deepEqual(revert.preconditions, [{ NodeVersion: { id: 'flywheel_binding:b1', expected: 3 } }]);
    assert.ok(revert.ops[0]!.PutNode.tags.includes('triage:pending'));
    for (const [path, body, want] of [
      ['control', { action: 'sync_dag_edges', task_ids: ['task-99'] }, 400],
      ['health/findings', { action: 'accept', suite_id: 's', fingerprints: ['f'], executor: 'jira' }, 400],
      ['health/run', {}, 400],
      // The dispatcher obeys the co-committed pause node whatever the lead says.
      ['control', { action: 'pause_dispatch', reason: 'r' }, 200],
    ] as const) {
      const res = await fwOff.flywheelDirectFetch(dsClient, `/api/flywheel/${path}`, { method: 'POST', body: JSON.stringify(body) });
      assert.equal(res?.status, want, `${path} ${JSON.stringify(body)}`);
    }
    leadError = '';

    // 6. Fail-closed 404 on unsupported Direct-Store route, 401/403 propagation, & zero legacy monolith calls
    const unsup = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/unknown');
    assert.equal(unsup?.status, 404);
    for (const status of [401, 403] as const) {
      const errClient = {
        baseUrl: '',
        directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', principal: 'human:alice' },
        fetch: async () => new Response(JSON.stringify({ error: `HTTP ${status}` }), { status }),
      } as unknown as import('@imp/core/host/client').ImpClient & { readonly baseUrl?: string };
      const res = await fwOff.flywheelDirectFetch(errClient, '/api/flywheel/dashboard');
      assert.equal(res?.status, status);
    }
    assert.equal(calls.some((c) => c.path.startsWith('/api/flywheel') || c.path.startsWith('/api/tasks')), false);

    // 7. flywheel.health.run, flywheel.health.finding_triage, and task.decide (success + 404/409/500 errors).
    const hrPayload = { scope: 'full', client_op_id: 'op-fw-hr-1' };
    const hrRes = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/health/run', {
      method: 'POST',
      body: JSON.stringify(hrPayload),
    });
    assert.equal(hrRes?.status, 200);
    assert.deepEqual(await hrRes!.json(), { ok: true, head_seq: 88, receipt: { store_seq: 88 } });
    const hrCommit = calls.find((c) => (c.body as { client_op_id?: string } | null)?.client_op_id === 'op-fw-hr-1')!;
    const hrCmd = ((hrCommit.body as { ops: Array<{ PutNode?: { id: string; body: Record<string, unknown> } }> }).ops)
      .map((o) => o.PutNode).find((p) => p?.id.startsWith('cmd:'))!;
    assert.equal(hrCmd.body['op'], 'flywheel.health.run');
    assert.equal(hrCmd.body['door'], 'two_way');
    assert.deepEqual(hrCmd.body['params'], hrPayload);

    const ftPayload = { suite_id: 's', fingerprints: ['fp-1'], action: 'accept', executor: 'jira', reason: 'tracked', client_op_id: 'op-fw-ft-1' };
    const ftRes = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/health/findings', {
      method: 'POST',
      body: JSON.stringify(ftPayload),
    });
    assert.equal(ftRes?.status, 200);
    assert.deepEqual(await ftRes!.json(), { ok: true, head_seq: 88, receipt: { store_seq: 88 }, deduped: false });
    const ftCommit = calls.find((c) => (c.body as { client_op_id?: string } | null)?.client_op_id === 'op-fw-ft-1')!;
    const ftCmd = ((ftCommit.body as { ops: Array<{ PutNode?: { id: string; body: Record<string, unknown> } }> }).ops)
      .map((o) => o.PutNode).find((p) => p?.id.startsWith('cmd:'))!;
    assert.equal(ftCmd.body['op'], 'flywheel.health.finding_triage');
    assert.equal(ftCmd.body['door'], 'two_way');
    assert.deepEqual(ftCmd.body['params'], ftPayload);

    const decPayload = { decision: 'approve', option_id: 'ship', expected_version: 4, client_op_id: 'op-fw-dec-1' };
    const decRes = await fwOff.flywheelDirectFetch(dsClient, '/api/tasks/task-99/decide', {
      method: 'POST',
      body: JSON.stringify(decPayload),
    });
    assert.equal(decRes?.status, 200);
    const decJson = await decRes!.json() as { ok: boolean; head_seq: number; task: { id: string; version?: number } };
    assert.equal(decJson.ok, true);
    assert.equal(decJson.head_seq, 88);
    assert.equal(decJson.task.id, 'task-99');
    const decCommit = calls.find((c) => (c.body as { client_op_id?: string } | null)?.client_op_id === 'op-fw-dec-1')!;
    const decOps = (decCommit.body as { ops: Array<{ PutNode?: { id: string; body: Record<string, unknown> } }> }).ops;
    const decApproval = decOps.map((o) => o.PutNode).find((p) => p?.id.startsWith('approval:'))!;
    const decCmd = decOps.map((o) => o.PutNode).find((p) => p?.id.startsWith('cmd:'))!;
    const decTaskPut = decOps.map((o) => o.PutNode).find((p) => p?.id === 'task-99')!;
    assert.equal(decApproval.body['op'], 'task.decide');
    assert.equal(decApproval.body['params_sha256'], createHash('sha256').update(canon({ task_id: 'task-99', ...decPayload })).digest('hex'));
    assert.equal(decCmd.body['op'], 'task.decide');
    assert.equal(decCmd.body['door'], 'one_way');
    assert.deepEqual(decCmd.body['params'], { task_id: 'task-99', ...decPayload });
    assert.ok(decTaskPut);
    assert.ok(
      ((decCommit.body as { preconditions: Array<{ NodeVersion?: { id: string; expected: number } }> }).preconditions)
        .some((p) => p.NodeVersion?.id === 'task-99' && p.NodeVersion.expected === 4),
    );

    const decStale = await fwOff.flywheelDirectFetch(dsClient, '/api/tasks/task-99/decide', {
      method: 'POST',
      body: JSON.stringify({ decision: 'approve', expected_version: 2, client_op_id: 'op-fw-dec-stale' }),
    });
    assert.equal(decStale?.status, 409);
    assert.equal((await decStale!.json() as { code: string }).code, 'E_CAS_CONFLICT');
    const decMissing = await fwOff.flywheelDirectFetch(dsClient, '/api/tasks/task-missing/decide', {
      method: 'POST',
      body: JSON.stringify({ decision: 'approve', client_op_id: 'op-fw-dec-miss' }),
    });
    assert.equal(decMissing?.status, 404);

    const failCommitClient = {
      baseUrl: '',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', principal: 'human:alice' },
      fetch: async (p: string) => p.endsWith('/api/v1/read')
        ? new Response(JSON.stringify({ result: { Node: { id: 'task-99', owner: 'agent:tasks', tags: ['task'], body: { title: 'B' }, version: 4, updated_at: 2000 } } }), { status: 200 })
        : new Response(JSON.stringify({ ok: false, code: 'E_STORE_DOWN', error: 'down' }), { status: 503 }),
    } as unknown as Parameters<typeof fwOff.flywheelDirectFetch>[0];
    assert.equal((await fwOff.flywheelDirectFetch(failCommitClient, '/api/flywheel/health/run', { method: 'POST', body: '{}' }))?.status, 503);
    assert.equal((await fwOff.flywheelDirectFetch(failCommitClient, '/api/flywheel/health/findings', { method: 'POST', body: '{"suite_id":"s","fingerprints":["f"],"action":"accept"}' }))?.status, 404);
    assert.equal((await fwOff.flywheelDirectFetch(failCommitClient, '/api/tasks/task-99/decide', { method: 'POST', body: '{"decision":"reject"}' }))?.status, 503);

    // 8. flywheel_glance_render.ts re-export shim preserves flywheel_render.ts entrypoint contract.
    const [glanceMod, renderMod] = await Promise.all([
      import('../flywheel_glance_render.ts'),
      import('../flywheel_render.ts'),
    ]);
    assert.deepEqual(Object.keys(glanceMod).sort(), Object.keys(renderMod).sort());
    assert.equal(glanceMod.clampCount, renderMod.clampCount);
    assert.equal(glanceMod.clampCount(-3), 0);
    assert.equal(glanceMod.plural(2, 'finding'), renderMod.plural(2, 'finding'));
  });

  it('adopts shared @imp/components/decision_card and retires bespoke setLabeledLine / .fw-att-k', () => {
    const renderSrc = readFileSync(resolve(FW_UI, 'flywheel_render.ts'), 'utf8');
    const cssSrc = readFileSync(resolve(FW_UI, 'flywheel.css'), 'utf8');
    assert.match(renderSrc, /import\s*\{[^}]*setDecisionLine[^}]*\}\s*from\s*'@imp\/components\/decision_card'/);
    assert.doesNotMatch(renderSrc, /\bfunction\s+setLabeledLine\b/);
    assert.doesNotMatch(renderSrc, /\bfw-att-k\b/);
    assert.doesNotMatch(cssSrc, /\.fw-att-k\b/);
    assert.doesNotMatch(cssSrc, /\.fw-attention-detail\b|\.fw-attention-fix\b/);
  });

  it('task-741: derives deterministic composite weak ETags, returns null-body 304 on If-None-Match, separates query params, and fails closed on multi-page/partial/no-store/header mismatches', async () => {
    const fwOff = await import('../flywheel_offline.ts');
    type SubHdrs = {
      etag?: string | null;
      cacheControl?: string;
      revEpoch?: string | null;
      storeUid?: string | null;
      schemaVersion?: string | null;
      storeSeq?: number | null;
    };
    const mkHdrs = (h: SubHdrs): Record<string, string> => {
      const out: Record<string, string> = { 'content-type': 'application/json' };
      if (h.etag !== null && h.etag !== undefined) out['etag'] = h.etag;
      if (h.cacheControl !== undefined) out['cache-control'] = h.cacheControl;
      if (h.revEpoch !== null && h.revEpoch !== undefined) out['x-imp-rev-epoch'] = h.revEpoch;
      if (h.storeUid !== null && h.storeUid !== undefined) out['x-imp-store-uid'] = h.storeUid;
      if (h.schemaVersion !== null && h.schemaVersion !== undefined) out['x-imp-store-schema-version'] = h.schemaVersion;
      if (h.storeSeq !== null && h.storeSeq !== undefined) out['x-imp-store-seq'] = String(h.storeSeq);
      return out;
    };

    const baseHdrs = (): Required<SubHdrs> => ({
      etag: 'W/"default"',
      cacheControl: 'private, no-cache',
      revEpoch: 'ep-1',
      storeUid: 'uid-1',
      schemaVersion: '7',
      storeSeq: 10,
    });

    let overrides: Record<string, Partial<SubHdrs>> = {};
    let taskPage2Items = [{ node: { id: 'task-p2', owner: 'agent:tasks', tags: ['task', 'status:todo'], body: { title: 'P2', status: 'todo' }, version: 1, updated_at: 2000 } }];

    const dsClient = {
      baseUrl: '',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', principal: 'human:alice' },
      async fetch(p: string, init?: RequestInit): Promise<Response> {
        const rawBody = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (p === '/stores/s1/api/v1/query') {
          const q = rawBody['query'] as { tag: string; before_id?: string; limit?: number };
          if (q.tag === 'task') {
            if (!q.before_id) {
              const items = Array.from({ length: q.limit ?? 200 }, (_, i) => ({
                node: { id: `task-${i}`, owner: 'agent:tasks', tags: ['task', 'status:todo'], body: { title: `T${i}`, status: 'todo' }, version: 1, updated_at: 1000 + i },
              }));
              const h = { ...baseHdrs(), etag: 'W/"task:p1"', storeSeq: 12, ...overrides['task:p1'] };
              return new Response(JSON.stringify({ result: { items, exhausted: false, next_before_ts: 1000, next_before_id: 'task-199' } }), { status: 200, headers: mkHdrs(h) });
            }
            const h = { ...baseHdrs(), etag: 'W/"task:p2"', storeSeq: 29, ...overrides['task:p2'] };
            return new Response(JSON.stringify({ result: { items: taskPage2Items, exhausted: true } }), { status: 200, headers: mkHdrs(h) });
          }
          if (q.tag === 'flywheel_binding') {
            const h = { ...baseHdrs(), etag: 'W/"bind:p1"', storeSeq: 15, ...overrides['bind:p1'] };
            return new Response(JSON.stringify({ result: { items: [{ node: { id: 'flywheel_binding:b1', owner: 'agent:flywheel', tags: ['flywheel_binding', 'triage:pending'], body: { binding_id: 'b1', status: 'pending', title: 'Fix drift', revision: 'r1' }, version: 2, updated_at: 1000 } }], exhausted: true } }), { status: 200, headers: mkHdrs(h) });
          }
          if (q.tag === 'flywheel_health_snapshot') {
            const h = { ...baseHdrs(), etag: 'W/"health:p1"', storeSeq: 18, ...overrides['health:p1'] };
            return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200, headers: mkHdrs(h) });
          }
          const h = { ...baseHdrs(), etag: `W/"${q.tag}:p1"`, storeSeq: 11, ...overrides[`${q.tag}:p1`] };
          return new Response(JSON.stringify({ result: { items: [], exhausted: true } }), { status: 200, headers: mkHdrs(h) });
        }
        if (p === '/stores/s1/api/v1/read') {
          const id = ((rawBody['read'] as { Node: { id: string } }).Node).id;
          if (id === 'task-99') {
            const h = { ...baseHdrs(), etag: 'W/"node:task-99"', storeSeq: 33, ...overrides['read:task-99'] };
            return new Response(JSON.stringify({ result: { Node: { id: 'task-99', owner: 'agent:tasks', tags: ['task', 'status:blocked'], body: { title: 'Blocked', status: 'blocked', priority: 1 }, version: 4, updated_at: 2000 } } }), { status: 200, headers: mkHdrs(h) });
          }
          const key = `read:${id}`;
          const h = { ...baseHdrs(), etag: `W/"node:${id}"`, storeSeq: 20, ...overrides[key] };
          return new Response(JSON.stringify({ result: { Node: null } }), { status: 200, headers: mkHdrs(h) });
        }
        return new Response(JSON.stringify({ error: `unexpected ${p}` }), { status: 404 });
      },
    } as unknown as import('@imp/core/host/client').ImpClient & { readonly baseUrl?: string };

    // 1. Dashboard 200 emits weak composite ETag, cache-control, rev-epoch, and store headers with max seq (29 from page 2).
    const d1 = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h');
    assert.equal(d1?.status, 200);
    const etag24h = d1!.headers.get('etag');
    assert.ok(etag24h && etag24h.startsWith('W/"') && etag24h.endsWith('"'), `expected weak composite ETag, got ${etag24h}`);
    assert.equal(d1!.headers.get('cache-control'), 'private, no-cache');
    assert.equal(d1!.headers.get('x-imp-rev-epoch'), 'ep-1');
    assert.equal(d1!.headers.get('x-imp-store-uid'), 'uid-1');
    assert.equal(d1!.headers.get('x-imp-store-schema-version'), '7');
    assert.equal(d1!.headers.get('x-imp-store-seq'), '29');

    // 2. Preserves 4-arg flywheelDirectGet signature and supports 5th optional ifNoneMatch.
    const ac = new AbortController();
    const g200 = await fwOff.flywheelDirectGet(dsClient, '/api/flywheel/dashboard?window=24h', ac.signal);
    assert.equal(g200?.status, 200);
    assert.equal(g200?.etag, etag24h);
    assert.equal(g200?.sentEtag, null);

    // 3. Matching If-None-Match (exact, comma-separated list with W/, strong equivalent) returns null-body 304 and skips projection.
    const d304List = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h', {
      headers: { 'If-None-Match': `W/"other", ${etag24h}` },
    });
    assert.equal(d304List?.status, 304);
    assert.equal(d304List?.body, null);
    assert.equal(await d304List!.text(), '');
    assert.equal(d304List!.headers.get('etag'), etag24h);
    assert.equal(d304List!.headers.get('cache-control'), 'private, no-cache');
    assert.equal(d304List!.headers.get('x-imp-rev-epoch'), 'ep-1');
    assert.equal(d304List!.headers.get('x-imp-store-uid'), 'uid-1');
    assert.equal(d304List!.headers.get('x-imp-store-schema-version'), '7');
    assert.equal(d304List!.headers.get('x-imp-store-seq'), '29');

    const g304 = await fwOff.flywheelDirectGet(dsClient, '/api/flywheel/dashboard?window=24h', ac.signal, undefined, etag24h!.slice(2));
    assert.equal(g304?.status, 304);
    assert.equal(g304?.ok, false);
    assert.equal(g304?.body, null);
    assert.equal(g304?.etag, etag24h);

    // Wildcard '*' does not trigger 304.
    const dWild = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h', {
      headers: { 'If-None-Match': '*' },
    });
    assert.equal(dWild?.status, 200);

    // 4. Query-param separation: window, executor, source produce distinct ETags.
    const d7d = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=7d', {
      headers: { 'If-None-Match': etag24h! },
    });
    assert.equal(d7d?.status, 200);
    const etag7d = d7d!.headers.get('etag');
    assert.ok(etag7d && etag7d !== etag24h, 'window=7d must produce distinct ETag from window=24h');

    const dExec = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h&executor=impromptu');
    const dSrc = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h&source=github');
    assert.notEqual(dExec!.headers.get('etag'), etag24h, 'executor param must affect composite ETag');
    assert.notEqual(dSrc!.headers.get('etag'), etag24h, 'source param must affect composite ETag');
    assert.notEqual(dExec!.headers.get('etag'), dSrc!.headers.get('etag'));

    // 5. Multi-page ETag change on page 2 invalidates composite ETag (returns 200 with new ETag).
    overrides = { 'task:p2': { etag: 'W/"task:p2-v2"', storeSeq: 41 } };
    const dP2Changed = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h', {
      headers: { 'If-None-Match': etag24h! },
    });
    assert.equal(dP2Changed?.status, 200);
    assert.notEqual(dP2Changed!.headers.get('etag'), etag24h);
    assert.equal(dP2Changed!.headers.get('x-imp-store-seq'), '41');

    // 6. Fail-closed: missing ETag on page 2 or any sub-read -> etag: null, never 304.
    overrides = { 'task:p2': { etag: null } };
    const dMissingP2 = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h', {
      headers: { 'If-None-Match': etag24h! },
    });
    assert.equal(dMissingP2?.status, 200);
    assert.equal(dMissingP2!.headers.get('etag'), null);

    overrides = { 'read:policy:swarm.task_dispatch.pause': { etag: null } };
    const dMissingRead = await fwOff.flywheelDirectGet(dsClient, '/api/flywheel/dashboard?window=24h', ac.signal, undefined, etag24h);
    assert.equal(dMissingRead?.status, 200);
    assert.equal(dMissingRead?.etag, null);

    // 7. Fail-closed: Cache-Control: no-store on any page/sub-read -> etag: null, emits no-store, never 304.
    overrides = { 'task:p2': { cacheControl: 'private, no-store' } };
    const dNoStore = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h', {
      headers: { 'If-None-Match': etag24h! },
    });
    assert.equal(dNoStore?.status, 200);
    assert.equal(dNoStore!.headers.get('etag'), null);
    assert.equal(dNoStore!.headers.get('cache-control'), 'no-store');

    // 8. Fail-closed: mismatched x-imp-rev-epoch / x-imp-store-uid / x-imp-store-schema-version -> etag: null, never 304.
    for (const mismatch of [
      { 'task:p2': { revEpoch: 'ep-2' } },
      { 'task:p2': { storeUid: 'uid-2' } },
      { 'task:p2': { storeUid: null } },
      { 'health:p1': { schemaVersion: '8' } },
    ] as Array<Record<string, Partial<SubHdrs>>>) {
      overrides = mismatch;
      const r = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/dashboard?window=24h', {
        headers: { 'If-None-Match': etag24h! },
      });
      assert.equal(r?.status, 200);
      assert.equal(r!.headers.get('etag'), null);
    }

    // 9. Health, Triage, and Task routes also emit composite weak ETags and return null-body 304.
    overrides = {};
    const h1 = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/health');
    const hFull = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/health?detail=full');
    const hEtag = h1!.headers.get('etag');
    assert.ok(hEtag && hEtag.startsWith('W/"'));
    assert.notEqual(hFull!.headers.get('etag'), hEtag, 'detail=full must produce distinct health ETag');
    const h304 = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/health', { headers: { 'If-None-Match': hEtag! } });
    assert.equal(h304?.status, 304);
    assert.equal(h304?.body, null);

    const tr1 = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/triage?status=pending');
    const trAll = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/triage?status=all');
    const trEtag = tr1!.headers.get('etag');
    assert.ok(trEtag && trEtag.startsWith('W/"'));
    assert.notEqual(trAll!.headers.get('etag'), trEtag);
    const tr304 = await fwOff.flywheelDirectFetch(dsClient, '/api/flywheel/triage?status=pending', { headers: { 'If-None-Match': trEtag! } });
    assert.equal(tr304?.status, 304);
    assert.equal(tr304?.body, null);

    const tk1 = await fwOff.flywheelDirectFetch(dsClient, '/api/tasks/task-99');
    const tkEtag = tk1!.headers.get('etag');
    assert.ok(tkEtag && tkEtag.startsWith('W/"'));
    assert.equal(tk1!.headers.get('x-imp-store-seq'), '33');
    const tk304 = await fwOff.flywheelDirectFetch(dsClient, '/api/tasks/task-99', { headers: { 'If-None-Match': tkEtag! } });
    assert.equal(tk304?.status, 304);
    assert.equal(tk304?.body, null);
    taskPage2Items = [];
  });

  it('task-741: 403 on dashboard or health sets networkSettled, evicts L1 + persisted OfflineCache, blocks late IDB re-population, and preserves 401 reset401', async () => {
    // Part A: Warm L1 + persisted OfflineCache eviction on 403 (dashboard & health independently, without triggering 401 reset401).
    const idb = idbMod.createIdbStorage({ instanceId: 'inst-403', principalHash: 'ph-alice', storeId: 'store-403', indexedDB: null });
    const oc = wbMod.createOfflineCache({ idb });
    let dashStatus = 200;
    let healthStatus = 200;
    let authRequiredCalls = 0;
    const origHandleAuth = oc.handleAuthRequired.bind(oc);
    const wrappedOc: FlywheelOfflineCacheLike = {
      ...oc,
      partition: oc.partition,
      peekPage: oc.peekPage.bind(oc),
      getPage: oc.getPage.bind(oc),
      putPage: oc.putPage.bind(oc),
      deletePage: oc.deletePage.bind(oc),
      async handleAuthRequired() {
        authRequiredCalls += 1;
        await origHandleAuth();
      },
    };
    const seenInm: Array<{ url: string; inm: string | null }> = [];
    const client = {
      fetch: async (url: string, init?: RequestInit) => {
        seenInm.push({ url, inm: new Headers(init?.headers).get('if-none-match') });
        if (url.includes('/health')) {
          if (healthStatus === 403) return jsonResp({ error: 'Health forbidden' }, 403);
          if (healthStatus === 401) return jsonResp({ error: 'Expired' }, 401);
          return jsonResp({ enabled: true, now_ms: 1_700_000_000_000, suites: [] }, 200, '"h-ok"');
        }
        if (dashStatus === 403) return jsonResp({ error: 'Dashboard forbidden' }, 403);
        if (dashStatus === 401) return jsonResp({ error: 'Expired' }, 401);
        return jsonResp(mkDash({ now_ms: 4031 }), 200, '"d-ok"');
      },
    };

    const m1 = mountFakeController(client.fetch, { view: 'flywheel', selfId: 'alice' }, undefined, {
      client,
      offlineCache: wrappedOc,
      storeId: 'store-403',
    });
    await m1.flush();
    assert.ok(wrappedOc.peekPage!(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), 'dashboard persisted before 403');
    assert.ok(wrappedOc.peekPage!(fwMod.FLYWHEEL_HEALTH_SNAP_KEY), 'health persisted before 403');

    // Dashboard 403 evicts dashboard L1 + OfflineCache without touching health or triggering reset401.
    dashStatus = 403;
    m1.cbs.onRefresh?.();
    await m1.flush();
    assert.equal(authRequiredCalls, 0, '403 must not invoke 401 handleAuthRequired');
    assert.equal(m1.patches.findLast((p) => p.data !== undefined)?.data, null, 'dashboard 403 clears rendered data');
    assert.match(m1.patches.findLast((p) => p.error !== undefined)?.error ?? '', /forbidden/i);
    assert.equal(wrappedOc.peekPage!(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), null, 'dashboard 403 evicts OfflineCache L1');
    assert.equal(await wrappedOc.getPage(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), null, 'dashboard 403 evicts persisted OfflineCache');
    assert.ok(wrappedOc.peekPage!(fwMod.FLYWHEEL_HEALTH_SNAP_KEY), 'dashboard 403 leaves health snapshot intact');

    // Next dashboard refresh after 403 must not send stale If-None-Match from local L1.
    seenInm.length = 0;
    dashStatus = 200;
    healthStatus = 403;
    m1.cbs.onRefresh?.();
    await m1.flush();
    const dashAfter403 = seenInm.find((c) => c.url.includes('/dashboard'));
    assert.equal(dashAfter403?.inm, null, 'evicted dashboard L1 must not send stale If-None-Match');

    // Health 403 evicts health L1 + OfflineCache without triggering reset401.
    assert.equal(authRequiredCalls, 0, 'health 403 must not invoke 401 handleAuthRequired');
    assert.equal(m1.patches.findLast((p) => p.health !== undefined)?.health, null, 'health 403 clears rendered health');
    assert.equal(m1.patches.findLast((p) => p.healthUnavailable !== undefined)?.healthUnavailable, false);
    assert.match(m1.patches.findLast((p) => p.healthError !== undefined)?.healthError ?? '', /forbidden/i);
    assert.equal(wrappedOc.peekPage!(fwMod.FLYWHEEL_HEALTH_SNAP_KEY), null, 'health 403 evicts OfflineCache L1');
    assert.equal(await wrappedOc.getPage(fwMod.FLYWHEEL_HEALTH_SNAP_KEY), null, 'health 403 evicts persisted OfflineCache');

    // 401 still invokes reset401 / handleAuthRequired and wipes snapshots.
    dashStatus = 401;
    healthStatus = 200;
    m1.cbs.onRefresh?.();
    await m1.flush();
    assert.equal(authRequiredCalls, 1, '401 must still invoke handleAuthRequired via reset401');
    assert.equal(wrappedOc.peekPage!(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), null);
    m1.abort();

    // Part B: Late IDB getPage resolving AFTER 403 must NOT re-populate view or L1 (networkSettled = true).
    const dashScopeUrl = fwMod.buildFlywheelDashboardUrl('24h', 'all', 'all', -new Date().getTimezoneOffset());
    const staleEnv = {
      v: 1,
      instanceId: 'inst-late',
      principalHash: 'ph-late',
      storeId: 'store-late',
      viewer: 'alice',
    };
    const heldGets = new Map<string, Array<(v: import('../index.ts').FlywheelCachedPage<unknown> | null) => void>>();
    const deletedKeys: string[] = [];
    const lateOc: FlywheelOfflineCacheLike = {
      partition: { instanceId: 'inst-late', principalHash: 'ph-late', storeId: 'store-late' },
      peekPage: () => null,
      getPage<T>(key: string) {
        return new Promise<import('../index.ts').FlywheelCachedPage<T> | null>((resolve) => {
          const list = heldGets.get(key) ?? [];
          list.push(resolve as (v: import('../index.ts').FlywheelCachedPage<unknown> | null) => void);
          heldGets.set(key, list);
        });
      },
      async putPage() { return true; },
      async deletePage(key: string) { deletedKeys.push(key); },
    };
    const lateClient = {
      fetch: async (url: string) =>
        url.includes('/health')
          ? jsonResp({ error: 'Health revoked' }, 403)
          : jsonResp({ error: 'Dash revoked' }, 403),
    };
    const m2 = mountFakeController(lateClient.fetch, { view: 'flywheel', selfId: 'alice' }, undefined, {
      client: lateClient,
      offlineCache: lateOc,
      storeId: 'store-late',
    });
    await m2.flush();
    assert.ok(deletedKeys.includes(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY), '403 deletes dashboard snapshot key');
    assert.ok(deletedKeys.includes(fwMod.FLYWHEEL_HEALTH_SNAP_KEY), '403 deletes health snapshot key');

    // Now resolve the late IDB reads with stale snapshots and verify they are ignored.
    const dashResolvers = heldGets.get(fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY) ?? [];
    assert.ok(dashResolvers.length >= 1, 'dashboard cold IDB getPage was initiated');
    for (const r of dashResolvers) {
      r({
        key: fwMod.FLYWHEEL_DASHBOARD_SNAP_KEY,
        scopeKey: 'flywheel',
        kind: 'snap',
        payload: { ...staleEnv, entries: { [dashScopeUrl]: { etag: '"stale-d"', fetchedAtMs: 1_700_000_000_000, data: mkDash({ now_ms: 9999 }) } } } as unknown as import('@imp/core/idb').JsonValue,
        fetchedAt: 1_700_000_000_000,
      });
    }
    const healthResolvers = heldGets.get(fwMod.FLYWHEEL_HEALTH_SNAP_KEY) ?? [];
    assert.ok(healthResolvers.length >= 1, 'health cold IDB getPage was initiated');
    for (const r of healthResolvers) {
      r({
        key: fwMod.FLYWHEEL_HEALTH_SNAP_KEY,
        scopeKey: 'flywheel',
        kind: 'snap',
        payload: { ...staleEnv, etag: '"stale-h"', fetchedAtMs: 1_700_000_000_000, data: { enabled: true, now_ms: 8888, suites: [] } } as unknown as import('@imp/core/idb').JsonValue,
        fetchedAt: 1_700_000_000_000,
      });
    }
    await m2.flush();
    assert.equal(m2.patches.some((p) => p.data !== undefined && p.data !== null), false, 'late IDB read must not paint revoked dashboard');
    assert.equal(m2.patches.some((p) => p.health !== undefined && p.health !== null), false, 'late IDB read must not paint revoked health');
    m2.abort();
  });

  it('S5b: mounts standalone ?view=flywheel directly when Tasks is enabled, preserves Brief triage/health deep links, and toggles ?include_retired=1', async () => {
    const urls: string[] = [];
    const navs: Array<{ next: Record<string, string>; replace?: boolean }> = [];
    const pages = reactiveMod.signal([{ id: 'tasks', plugin: 'tasks' }, { id: 'flywheel', plugin: 'flywheel' }]);
    const disabled = reactiveMod.signal<readonly string[]>([]);
    let attached = 0;

    // Standalone ?view=flywheel stays mounted even when Tasks is enabled (no redirect to Tasks).
    const r1 = mountFakeController(
      async (url) => {
        urls.push(url);
        if (url.includes('/health')) {
          const inc = url.includes('include_retired=1');
          return jsonResp({
            enabled: true,
            now_ms: 2,
            include_retired: inc,
            retired_count: 1,
            retired_suite_ids: ['old-suite'],
            ratchet_warn_pct: 80,
            open_triage_count: 0,
            suites: inc
              ? [{ suite_id: 'old-suite', label: 'Old Suite', retired: true, configured: false, metrics: [], open_violations: [], history: [] }]
              : [],
          });
        }
        if (url.includes('/triage')) return jsonResp({ ok: true, items: [] });
        return jsonResp(mkDash());
      },
      { view: 'flywheel', window: '6h' },
      (next, opts) => navs.push({ next, replace: opts?.replace }),
      {
        pages,
        disabledPlugins: disabled,
        keyEngine: { chordsFor: () => [], formatChord: (c: string) => c, attachContext: () => { attached += 1; } },
      } as never,
    );
    await r1.flush();
    assert.equal(navs.length, 0, 'standalone ?view=flywheel must not redirect to Tasks');
    assert.equal(attached, 0, 'standalone Flywheel must not shadow document.body view.id');
    assert.ok(urls.some((u) => u.includes('/api/flywheel/dashboard?window=6h')), `expected 6h load: ${urls.join(', ')}`);
    assert.ok(urls.includes('/api/flywheel/health'), `expected default health GET: ${urls.join(', ')}`);
    assert.equal(urls.some((u) => u.includes('include_retired=1')), false, 'retired suites hidden by default');

    r1.cbs.onToggleIncludeRetired?.(true);
    await r1.flush();
    assert.ok(urls.includes('/api/flywheel/health?include_retired=1'), `expected include_retired=1 GET: ${urls.join(', ')}`);
    assert.equal(r1.patches.findLast((p) => p.health !== undefined)?.health?.suites[0]?.suite_id, 'old-suite');

    // Brief deep links (?view=flywheel&tab=health&focus=rt-eff and unprefixed tab=triage) stay standalone.
    r1.emitParams({ view: 'flywheel', tab: 'health', focus: 'rt-eff', window: '7d' });
    await r1.flush();
    assert.equal(navs.length, 0, 'tab=health deep link stays on standalone Flywheel');
    assert.ok(urls.some((u) => u.includes('/api/flywheel/dashboard?window=7d')), `expected live ctx.params 7d reload: ${urls.join(', ')}`);
    assert.equal(r1.patches.findLast((p) => p.section !== undefined)?.section, 'health');
    assert.equal(r1.patches.findLast((p) => p.focusTarget !== undefined)?.focusTarget, 'rt-eff');

    r1.emitParams({ view: 'flywheel', tab: 'triage', focus: 'flywheel_binding:abc-1' });
    await r1.flush();
    assert.deepEqual(r1.patches.findLast((p) => p.drawerTarget !== undefined)?.drawerTarget, {
      kind: 'triage',
      id: 'flywheel_binding:abc-1',
    });
    r1.emitParams({ view: 'flywheel', section: 'triage', focus: 'bind-9' });
    await r1.flush();
    assert.deepEqual(r1.patches.findLast((p) => p.drawerTarget !== undefined)?.drawerTarget, {
      kind: 'triage',
      id: 'bind-9',
    });
    r1.emitParams({ view: 'flywheel', tab: 'triage', focus: 'suite:arch-oss' });
    await r1.flush();
    assert.deepEqual(r1.patches.findLast((p) => p.drawerTarget !== undefined)?.drawerTarget, {
      kind: 'suite',
      id: 'arch-oss',
    });
    r1.emitParams({ view: 'flywheel', tab: 'triage', focus: '../bad' });
    await r1.flush();
    assert.equal(r1.patches.findLast((p) => p.drawerTarget !== undefined)?.drawerTarget, null);

    // Opening a suite drawer updates standalone ?view=flywheel params (no tab=health).
    navs.length = 0;
    r1.cbs.onDrawerChange?.({ kind: 'suite', id: 'old-suite' });
    assert.equal(navs.length, 1);
    assert.equal(navs[0]!.next['view'], 'flywheel');
    assert.equal(navs[0]!.next['tab'], undefined);
    assert.equal(navs[0]!.next['focus'], 'suite:old-suite');

    const closedBefore = r1.closed;
    r1.emitParams({ view: 'chat' });
    assert.ok(r1.closed > closedBefore, 'leaving standalone Flywheel must deactivate via ctx.params');
    r1.abort();
  });

  // In-memory Direct-Store that applies CAS commits as human:alice.
  const mkFwStore = async () => {
    const fwOff = await import('../flywheel_offline.ts');
    type N = { id: string; owner: string; tags: string[]; body: Record<string, unknown>; version: number; updated_at: number };
    const nodes = new Map<string, N>();
    const events: Array<{ kind: string; target: string; payload: Record<string, unknown> }> = [];
    const put = (id: string, tags: string[], body: Record<string, unknown>): void => {
      nodes.set(id, { id, owner: 'agent:flywheel', tags, body, version: (nodes.get(id)?.version ?? 0) + 1, updated_at: 1 });
    };
    const json = (b: unknown, status = 200): Response => new Response(JSON.stringify(b), { status });
    const client = {
      baseUrl: '',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(u: string, init?: RequestInit): Promise<Response> {
        const b = JSON.parse(String(init?.body ?? '{}')) as Record<string, never>;
        if (u.endsWith('/read')) return json({ result: { Node: nodes.get((b['read'] as { Node: { id: string } }).Node.id) ?? null } });
        if (u.endsWith('/query')) {
          const q = b['query'] as { tag: string; require_tags?: string[] };
          return json({ result: { items: [...nodes.values()].filter((n) => [q.tag, ...(q.require_tags ?? [])].every((t) => n.tags.includes(t))).map((node) => ({ node, out_edges: [] })), exhausted: true } });
        }
        for (const { NodeVersion: p } of b['preconditions'] as Array<{ NodeVersion: { id: string; expected: number } }>) {
          if ((nodes.get(p.id)?.version ?? 0) !== p.expected) return json({ ok: false, error: `stale ${p.id}` }, 409);
        }
        for (const op of b['ops'] as Array<{ PutNode?: N; EmitEvent?: (typeof events)[number] }>) {
          if (op.PutNode) put(op.PutNode.id, op.PutNode.tags, op.PutNode.body);
          if (op.EmitEvent) events.push(op.EmitEvent);
          assert.ok(!op.PutNode?.id.startsWith('cmd:'), 'nothing is handed to the lead');
        }
        return json({ ok: true, head_seq: 50 });
      },
    } as unknown as Parameters<typeof fwOff.flywheelDirectFetch>[0];
    const call = async (path: string, body: Record<string, unknown>): Promise<{ status: number; data: Record<string, unknown> }> => {
      const res = await fwOff.flywheelDirectFetch(client, `/api/flywheel/${path}`, { method: 'POST', body: JSON.stringify(body) });
      return { status: res!.status, data: await res!.json() as Record<string, unknown> };
    };
    return { nodes, events, put, call };
  };

  it('saves triage, train, breaker and unpark changes as the signed-in human', async () => {
    const { createHash } = await import('node:crypto');
    const st = await mkFwStore();
    const id = 'flywheel_binding:b1';
    const body = {
      binding_id: id, source_name: 'issues', source_item_id: '7', revision_fingerprint: 'rev-1', execution_phase: 'awaiting_triage',
      triage_state: { state: 'pending' }, executor_name: 'impromptu', metadata: { missing_execution_id: 'x' }, verdict: 'deferred',
    };
    st.put(id, ['flywheel_binding', 'triage:pending'], body);
    const target = `fw_target:${createHash('sha256').update(id).digest('hex').slice(0, 16)}`;
    st.put('dec1', [target, 'inbox', 'decision:v1', 'status:pending', 'attention:now'], { target_ref: id, status: 'pending', decision_status: 'open' });
    const triage = (action: string, extra: Record<string, unknown> = {}) =>
      st.call(`triage/${encodeURIComponent(id)}/${action}`, { expected_revision: 'rev-1', ...extra });
    const cur = () => st.nodes.get(id)!;

    assert.equal((await triage('accept', { expected_revision: 'old' })).status, 409);
    assert.equal((await triage('accept', { expected_revision: '' })).status, 400);
    assert.equal(cur().version, 1);
    assert.equal((await triage('accept', { reason: 'go' })).status, 200);
    const accepted = cur().body['triage_state'] as Record<string, unknown>;
    assert.deepEqual([accepted['state'], accepted['accepted_by'], accepted['accepted_revision']], ['accepted', 'human:alice', 'rev-1']);
    assert.deepEqual(cur().tags, ['flywheel_binding', 'source:issues', 'triage:queued_for_intake', 'phase:awaiting_triage', 'executor:impromptu']);
    assert.deepEqual(cur().body['metadata'], {});
    assert.ok(cur().body['intake_error'] && !('verdict' in cur().body));
    assert.deepEqual([st.nodes.get('dec1')!.body['decision_status'], st.nodes.get('dec1')!.tags.includes('status:cancelled')], ['cancelled', true]);
    assert.deepEqual(st.events.map((e) => e.kind), ['trace.flywheel_triage', 'decision.closed']);
    assert.equal((await triage('accept')).status, 200);
    assert.equal(cur().version, 2, 'accepting twice changes nothing');

    assert.equal((await triage('reopen')).status, 200);
    assert.ok(cur().tags.includes('triage:pending'));
    const until = Date.now() + 60_000;
    assert.equal((await triage('defer', { until_ms: until })).status, 200);
    assert.equal(cur().body['snoozed_until_ms'], until);
    assert.equal((await triage('defer', { until_ms: Date.now() + 400 * 86_400_000 })).status, 400);
    assert.equal((await triage('reject', { reason: 'no' })).status, 200);
    assert.deepEqual([cur().body['execution_phase'], 'snoozed_until_ms' in cur().body], ['cancelled', false]);
    assert.equal((cur().body['triage_audit'] as unknown[]).length, 4);
    st.put(id, [], { ...body, triage_state: { state: 'accepted', accepted_revision: 'rev-1' }, execution_id: 'task-9' });
    assert.equal((await triage('reopen')).status, 409, 'work already started');

    const train = 'state:store:flywheel.merge_train.state';
    st.put(train, ['state', 'flywheel'], { next_batch_seq: 9, control_seq: 4 });
    assert.equal((await st.call('control', { action: 'pause_train', lane: 'submit', reason: 'r' })).status, 200);
    const paused = st.nodes.get(train)!.body;
    assert.deepEqual([paused['paused'], paused['paused_by'], paused['pause_reason'], paused['control_seq'], paused['next_batch_seq']], [true, 'human:alice', 'r', 5, 9]);
    assert.equal((await st.call('control', { action: 'kick_train', lane: 'submit' })).status, 409);
    assert.equal((await st.call('control', { action: 'resume_train', lane: 'both' })).status, 200);
    assert.ok(!('paused' in st.nodes.get(train)!.body));
    assert.equal((await st.call('control', { action: 'pause_train' })).status, 400);

    assert.equal((await st.call('control', { action: 'reset_breaker' })).status, 400, 'needs confirmation');
    assert.equal((await st.call('control', { action: 'reset_breaker', confirmed: true })).status, 200);
    assert.equal(st.nodes.get('policy:swarm.task_dispatch.pause')!.body['reset_circuit'], true);

    st.put('state:store:swarm.task_dispatch.state', [], { tasks: { t1: { parked: true, last_unpark_epoch: 4 } } });
    st.put('state:agent:lead:swarm.task_dispatch.state', [], { tasks: { t1: { parked: true, last_unpark_epoch: 6 } } });
    st.put('t1', ['task', 'status:blocked', 'parked', 'circuit-open'], { status: 'blocked', parked_reason: 'x', blocked_kind: 'parked', blocked_reason: 'x' });
    st.put('t2', ['task', 'status:todo'], { status: 'todo' });
    const un = await st.call('control', { action: 'unpark_all', task_ids: ['t1', 't2'] });
    assert.equal(un.status, 409);
    assert.match(String(un.data['error']), /Unparked 1 of 2 tasks.*not parked/);
    const t1 = st.nodes.get('t1')!;
    assert.deepEqual([t1.tags, t1.body['unpark_epoch'], t1.body['unpark_by'], 'parked_reason' in t1.body], [['task', 'status:todo'], 7, 'human:alice', false]);
  });

  it('saves health findings as the same bindings the server makes', async () => {
    const fixture = JSON.parse(readFileSync(resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', 'tests', 'fixtures', 'health_finding_bindings.json'), 'utf8')) as {
      snapshot: Record<string, unknown>; cases: Array<{ fingerprints: string[]; binding: Record<string, unknown> }>;
    };
    const snapId = 'flywheel_health_snapshot:arch';
    const mk = async () => {
      const st = await mkFwStore();
      st.put(snapId, ['flywheel_health_snapshot', 'suite:arch'], structuredClone(fixture.snapshot));
      const find = (action: string, fingerprints: string[], extra: Record<string, unknown> = {}) =>
        st.call('health/findings', { suite_id: 'arch', action, fingerprints, ...extra });
      return { st, find };
    };
    for (const c of fixture.cases) {
      const { st, find } = await mk();
      assert.equal((await find('accept', c.fingerprints)).status, 200);
      const made = [...st.nodes.values()].find((n) => n.tags.includes('flywheel_binding'))!;
      const got = { ...made.body };
      for (const k of ['created_at_ms', 'updated_at_ms', 'triage_state', 'triage_audit']) delete got[k];
      assert.deepEqual(got, c.binding);
      const linked = (st.nodes.get(snapId)!.body['open_violations'] as Array<Record<string, unknown>>).filter((v) => v['binding_id'] === made.id);
      assert.deepEqual(linked.map((v) => v['fingerprint']).sort(), [...c.fingerprints].sort());
    }
    const { st, find } = await mk();
    assert.equal((await find('accept', ['fp-1', 'fp-2'])).status, 200);
    const count = st.nodes.size;
    assert.equal((await find('reject', ['fp-1'])).status, 409, 'part of a group');
    assert.equal((await find('defer', ['fp-1', 'fp-2'], { until_ms: Date.now() + 60_000 })).status, 200);
    assert.equal(st.nodes.size, count, 'the existing binding is reused');
    assert.equal((await find('accept', ['gone'])).status, 404);
    assert.equal((await find('accept', ['fp-3'], { expected_version: 1 })).status, 409);
  });

  it('task-7478: flywheel.view.json attention excludes terminal phases and direct-store honors snoozed_until_ms + flywheel.triage/task.snooze', async () => {
    const viewPath = resolve(dirname(fileURLToPath(import.meta.url)), '..', 'views', 'flywheel.view.json');
    const view = JSON.parse(readFileSync(viewPath, 'utf8')) as {
      sources: { attention: { read: { Nodes: { exclude_tags?: string[] } } } };
    };
    assert.deepEqual(view.sources.attention.read.Nodes.exclude_tags, ['phase:landed', 'phase:cancelled']);

    const fwOff = await import('../flywheel_offline.ts');
    const commits: Array<Record<string, unknown>> = [];
    const future = Date.now() + 60_000;
    const nodes = new Map<string, Record<string, unknown>>([
      ['flywheel_binding:b-live', { id: 'flywheel_binding:b-live', owner: 'agent:fw', tags: ['flywheel_binding', 'triage:pending'], body: { title: 'Live', status: 'pending' }, version: 3, updated_at: 100 }],
      ['flywheel_binding:b-zombie', { id: 'flywheel_binding:b-zombie', owner: 'agent:fw', tags: ['flywheel_binding', 'triage:pending', 'phase:landed'], body: { title: 'Zombie', status: 'pending' }, version: 2, updated_at: 100 }],
      ['flywheel_binding:b-snz', { id: 'flywheel_binding:b-snz', owner: 'agent:fw', tags: ['flywheel_binding', 'triage:pending'], body: { title: 'Snoozed', status: 'pending', snoozed_until_ms: future }, version: 1, updated_at: 100 }],
      ['task-snz', { id: 'task-snz', owner: 'human:alice', tags: ['task', 'status:blocked'], body: { title: 'T', status: 'blocked' }, version: 4, updated_at: 100 }],
    ]);
    const client = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(u: string, init?: RequestInit) {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u.endsWith('/api/v1/query')) {
          const items = [...nodes.values()].filter((n) => (n['tags'] as string[]).includes('flywheel_binding')).map((node) => ({ node, out_edges: [] }));
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/read')) {
          const id = ((body['read'] as Record<string, unknown>)['Node'] as { id: string }).id;
          return new Response(JSON.stringify({ result: { Node: nodes.get(id) ?? null } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/commit')) {
          commits.push(body);
          return new Response(JSON.stringify({ ok: true, head_seq: 90 + commits.length }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    };
    const tr = await fwOff.flywheelDirectFetch(client, '/api/flywheel/triage?status=pending');
    assert.equal(tr?.status, 200);
    const trJson = await tr!.json() as { items: Array<{ binding_id: string }> };
    assert.deepEqual(trJson.items.map((i) => i.binding_id), ['flywheel_binding:b-live']);

    const defRes = await fwOff.flywheelDirectFetch(client, '/api/flywheel/triage/flywheel_binding%3Ab-live/defer', {
      method: 'POST', body: JSON.stringify({ until_ms: future, client_op_id: 'op-fw-def' }),
    });
    assert.equal(defRes?.status, 200);
    const defPut = ((commits[0]!['ops'] as Array<Record<string, unknown>>)[0]!['PutNode']) as { body: Record<string, unknown> };
    assert.equal(defPut.body['snoozed_until_ms'], future);
    assert.deepEqual(commits[0]!['preconditions'], [{ NodeVersion: { id: 'flywheel_binding:b-live', expected: 3 } }]);

    const snzRes = await fwOff.flywheelDirectFetch(client, '/api/tasks/task-snz/snooze', {
      method: 'POST', body: JSON.stringify({ snoozed_until_ms: future, client_op_id: 'op-fw-tsnz' }),
    });
    assert.equal(snzRes?.status, 200);
    assert.deepEqual(commits[1]!['ops'], [{ PatchNode: { id: 'task-snz', patch: { snoozed_until_ms: future } } }]);
  });

  it('projects feature_map source, filters Direct-Store triage/dashboard, and sanitizes provenance routes', async () => {
    const fwOff = await import('../flywheel_offline.ts');
    const nodes = new Map<string, Record<string, unknown>>([
      ['flywheel_binding:fm-1', {
        id: 'flywheel_binding:fm-1',
        owner: 'agent:flywheel',
        tags: ['flywheel_binding', 'source:repo_feature_map', 'triage:pending', 'phase:awaiting_triage'],
        body: {
          binding_id: 'flywheel_binding:fm-1',
          source_name: 'repo_feature_map',
          source_item_id: 'ui.route.pair:missing_test_layer',
          dedup_key: 'feature_map:ui.route.pair:missing_test_layer',
          item_kind: { custom: 'feature_map_gap' },
          author: 'system:feature_map',
          trusted_author: true,
          title: 'Feature map missing test layer (l2_ui): ui.route.pair',
          body: 'Missing real browser test for /pair.',
          priority: 1,
          executor_name: 'impromptu',
          revision_fingerprint: 'sha256:fm1',
          file_scopes: ['clients/web/src/static_host.rs', 'specs/feature-map.toml'],
          labels: ['feature_map', 'surface:web', 'gap:missing_test_layer'],
          metadata: {
            source_kind: 'feature_map',
            feature_id: 'ui.route.pair',
            surface: 'web',
            category: 'ui_route',
            tier: 'core_keep',
            feature_status: 'implemented',
            gap_kind: 'missing_test_layer',
            manifest_path: 'specs/feature-map.toml',
            manifest_ref: 'specs/feature-map.toml#ui.route.pair',
            paths: ['clients/web/src/static_host.rs'],
            missing_layers: ['l2_ui'],
            route: '/pair',
          },
        },
        version: 1,
        updated_at: 1000,
      }],
      ['flywheel_binding:fm-res', {
        id: 'flywheel_binding:fm-res',
        owner: 'agent:flywheel',
        tags: ['flywheel_binding', 'source:repo_feature_map', 'triage:resolved', 'phase:landed'],
        body: {
          binding_id: 'flywheel_binding:fm-res',
          source_name: 'repo_feature_map',
          item_kind: { custom: 'feature_map_gap' },
          execution_phase: 'landed',
          title: 'Resolved gap',
          revision_fingerprint: 'sha256:fm2',
          metadata: { source_kind: 'feature_map', feature_id: 'pkg.ok', gap_kind: 'status_partial', feature_map_resolved: true },
        },
        version: 2,
        updated_at: 2000,
      }],
      ['flywheel_binding:fb-1', {
        id: 'flywheel_binding:fb-1',
        owner: 'agent:flywheel',
        tags: ['flywheel_binding', 'source:feedback', 'triage:pending'],
        body: {
          binding_id: 'flywheel_binding:fb-1',
          source_name: 'feedback',
          item_kind: 'feedback',
          title: 'User feedback',
          revision_fingerprint: 'sha256:fb1',
        },
        version: 1,
        updated_at: 1500,
      }],
    ]);
    const client = {
      baseUrl: '/stores/s1',
      directStore: { mode: 'direct' as const, storeBaseUrl: '/stores/s1', storeId: 's1', principal: 'human:alice' },
      async fetch(u: string, init?: RequestInit) {
        const body = typeof init?.body === 'string' ? JSON.parse(init.body) as Record<string, unknown> : {};
        if (u.endsWith('/api/v1/query')) {
          const tag = ((body['query'] as Record<string, unknown>)['tag'] as string) ?? '';
          const items = tag === 'flywheel_binding'
            ? [...nodes.values()].map((node) => ({ node, out_edges: [] }))
            : [];
          return new Response(JSON.stringify({ result: { items, exhausted: true } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/read')) {
          const id = ((body['read'] as Record<string, unknown>)['Node'] as { id: string }).id;
          return new Response(JSON.stringify({ result: { Node: nodes.get(id) ?? null } }), { status: 200 });
        }
        if (u.endsWith('/api/v1/commit')) {
          return new Response(JSON.stringify({ ok: true, head_seq: 10 }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    };

    const dashRes = await fwOff.flywheelDirectFetch(client, '/api/flywheel/dashboard?source=feature_map');
    assert.equal(dashRes?.status, 200);
    const dash = await dashRes!.json() as {
      attention_items: Array<{ binding_id: string; source_id: string; source_label: string }>;
      sources: Array<{ id: string; kind?: string; label: string; pending_count: number; landed_count: number }>;
    };
    assert.deepEqual(dash.attention_items.map((i) => i.binding_id), ['flywheel_binding:fm-1']);
    assert.equal(dash.attention_items[0]!.source_label, 'Feature Map');
    const fmSrc = dash.sources.find((s) => s.id === 'repo_feature_map');
    assert.deepEqual(fmSrc && { kind: fmSrc.kind, label: fmSrc.label, pending: fmSrc.pending_count, landed: fmSrc.landed_count }, {
      kind: 'feature_map', label: 'Feature Map', pending: 1, landed: 1,
    });

    const stack = (fwRenderMod as Record<string, (d: unknown) => { sources: Array<{ id: string; filterId: string; kind: string; triage: string; label: string }> }>)['projectFlywheelStackModel']!(dash);
    const stackFm = stack.sources.find((s) => s.id === 'repo_feature_map');
    assert.equal(stackFm?.filterId, 'feature_map');
    assert.equal(stackFm?.kind, 'feature_map');
    assert.equal(stackFm?.triage, 'manual');
    assert.equal(stackFm?.label, 'Feature Map');

    const trRes = await fwOff.flywheelDirectFetch(client, '/api/flywheel/triage?status=pending&source=feature_map');
    assert.equal(trRes?.status, 200);
    const trJson = await trRes!.json() as { items: Array<Record<string, unknown>> };
    assert.equal(trJson.items.length, 1);
    const detail = fwMod.projectFlywheelTriageDetail('flywheel_binding:fm-1', trJson.items[0]!) as unknown as Record<string, unknown>;
    assert.equal(detail['rawItemKind'], 'feature_map_gap');
    assert.equal(detail['sourceId'], 'repo_feature_map');
    assert.equal(detail['revisionFingerprint'], 'sha256:fm1');
    assert.deepEqual(detail['featureMap'], {
      featureId: 'ui.route.pair',
      surface: 'web',
      gapKind: 'missing_test_layer',
      status: 'implemented',
      tier: 'core_keep',
      category: 'ui_route',
      manifestRef: 'specs/feature-map.toml#ui.route.pair',
      paths: ['clients/web/src/static_host.rs'],
      stalePaths: [],
      missingLayers: ['l2_ui'],
      route: '/pair',
    });

    // Triaging with revision_fingerprint matches curRev without spurious 409.
    const defRes = await fwOff.flywheelDirectFetch(client, '/api/flywheel/triage/flywheel_binding%3Afm-1/defer', {
      method: 'POST', body: JSON.stringify({ expected_revision: 'sha256:fm1', client_op_id: 'op-fm-1' }),
    });
    assert.equal(defRes?.status, 200);

    // Auto-resolved binding maps to triage_status = auto_resolved.
    const resList = await fwOff.flywheelDirectFetch(client, '/api/flywheel/triage?status=resolved&source=feature_map');
    const resJson = await resList!.json() as { items: Array<Record<string, unknown>> };
    assert.equal(resJson.items.length, 1);
    assert.equal(resJson.items[0]!['triage_status'], 'auto_resolved');

    // Unsafe routes are rejected; non-feature_map records carry no featureMap provenance.
    for (const bad of ['//evil.example', 'javascript:alert(1)', '/a/../b', '/bad\\path', 'https://example.com']) {
      const d = fwMod.projectFlywheelTriageDetail('b-bad', {
        item_kind: 'feature_map_gap',
        metadata: { source_kind: 'feature_map', feature_id: 'x.y', route: bad },
      }) as unknown as { featureMap?: { route: string | null } };
      assert.equal(d.featureMap?.route, null, bad);
    }
    const plain = fwMod.projectFlywheelTriageDetail('b-plain', {
      item_kind: 'issue',
      metadata: { feature_id: 'ignored' },
    }) as unknown as { featureMap?: unknown };
    assert.equal(plain.featureMap, undefined);
  });
});

