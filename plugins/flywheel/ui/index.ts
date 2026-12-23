// plugins/flywheel/ui/index.ts — Async controller, fetch/SSE/rAF coordinator, and Workbench
// registration for the Flywheel dashboard (`/?view=flywheel`).
// Pure synchronous DOM rendering lives in `./flywheel_render.ts` (`*_render.ts` zone).
// Zero cross-plugin imports: depends only on `@imp/core/*` and `@imp/components/*`.

import { type ImpClient, getDefaultImpClient } from '@imp/core/client';
import { type ReadonlySignal, computed, effect, signal } from '@imp/core/reactive';
import type { SyncStatus } from '@imp/core/state';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import {
  FLYWHEEL_QUEUE_PAGE_SIZE,
  FLYWHEEL_TRIAGE_PAGE_SIZE,
  IMP_FLYWHEEL_VIEW_TAG,
  ImpFlywheelView,
  computeFlywheelBadgeIndicator,
  computeFlywheelXDomain,
  computeFlywheelYDomain,
  computePressureSeriesSig,
  computeThroughputSeriesSig,
  defineFlywheelView,
  formatBottleneckReason,
  formatFlywheelCountTick,
  formatFlywheelRateTick,
  formatFlywheelTimeTick,
  hasFlywheelBottleneck,
  isSafeHttpsUrl,
  normalizeFlywheelFacet,
  shortRev,
  toggleFlywheelFacet,
  type FlywheelActivePrep,
  type FlywheelBadgeIndicator,
  type FlywheelDashboardData,
  type FlywheelExecutorInfo,
  type FlywheelHealthData,
  type FlywheelHealthHistoryPoint,
  type FlywheelHealthMetric,
  type FlywheelHealthSuite,
  type FlywheelHealthViolation,
  type FlywheelMergeTrainMetrics,
  type FlywheelPressureBucket,
  type FlywheelQueueItem,
  type FlywheelQueueTabId,
  type FlywheelSourceInfo,
  type FlywheelStageChipId,
  type FlywheelStageSummary,
  type FlywheelThroughputBucket,
  type FlywheelTriageActionKind,
  type FlywheelTriageAuditEntry,
  type FlywheelTriageData,
  type FlywheelTriageExecutorOption,
  type FlywheelTriageItem,
  type FlywheelTriageStatusFilter,
  type FlywheelViewCallbacks,
  type FlywheelViewStatePatch,
  type FlywheelWindowId,
} from './flywheel_render.js';

export {
  FLYWHEEL_QUEUE_PAGE_SIZE,
  FLYWHEEL_TRIAGE_PAGE_SIZE,
  IMP_FLYWHEEL_VIEW_TAG,
  ImpFlywheelView,
  computeFlywheelBadgeIndicator,
  computeFlywheelXDomain,
  computeFlywheelYDomain,
  computePressureSeriesSig,
  computeThroughputSeriesSig,
  defineFlywheelView,
  formatBottleneckReason,
  formatFlywheelCountTick,
  formatFlywheelRateTick,
  formatFlywheelTimeTick,
  hasFlywheelBottleneck,
  isSafeHttpsUrl,
  normalizeFlywheelFacet,
  shortRev,
  toggleFlywheelFacet,
  type FlywheelActivePrep,
  type FlywheelBadgeIndicator,
  type FlywheelDashboardData,
  type FlywheelExecutorInfo,
  type FlywheelHealthData,
  type FlywheelHealthHistoryPoint,
  type FlywheelHealthMetric,
  type FlywheelHealthSuite,
  type FlywheelHealthViolation,
  type FlywheelMergeTrainMetrics,
  type FlywheelPressureBucket,
  type FlywheelQueueItem,
  type FlywheelQueueTabId,
  type FlywheelSourceInfo,
  type FlywheelStageChipId,
  type FlywheelStageSummary,
  type FlywheelThroughputBucket,
  type FlywheelTriageActionKind,
  type FlywheelTriageAuditEntry,
  type FlywheelTriageData,
  type FlywheelTriageExecutorOption,
  type FlywheelTriageItem,
  type FlywheelTriageStatusFilter,
  type FlywheelViewCallbacks,
  type FlywheelViewStatePatch,
  type FlywheelWindowId,
};

export const FLYWHEEL_NAV_SLOT_ID = 'flywheel' as const;
export const FLYWHEEL_NAV_ORDER = 35;
export const FLYWHEEL_DASHBOARD_WIDGET = 'flywheel.dashboard' as const;
export const FLYWHEEL_DASHBOARD_PATH: string = ['', 'api', 'flywheel', 'dashboard'].join('/');
/** Relative HTTP endpoint for Flywheel human triage queue and decisions. */
export const FLYWHEEL_TRIAGE_PATH: string = ['', 'api', 'flywheel', 'triage'].join('/');
export const FLYWHEEL_HEALTH_PATH: string = ['', 'api', 'flywheel', 'health'].join('/');
export const FLYWHEEL_HEALTH_RUN_PATH: string = ['', 'api', 'flywheel', 'health', 'run'].join('/');

/** Trailing debounce and minimum interval for active-view SSE-driven refreshes (ms). */
export const FLYWHEEL_SSE_DEBOUNCE_MS = 400;
export const FLYWHEEL_SSE_MIN_INTERVAL_MS = 1_500;
/** Minimum interval between SSE-driven Project Health scorecard revalidations (ms). */
export const FLYWHEEL_HEALTH_SSE_MIN_INTERVAL_MS = 10_000;
/** Trailing debounce and minimum interval for background bottom-nav badge polling (ms). */
export const FLYWHEEL_BADGE_DEBOUNCE_MS = 800;
export const FLYWHEEL_BADGE_MIN_INTERVAL_MS = 5_000;
/** Initial backoff delay and cap for gentle follow-up polls while `data.warming` is true. */
export const FLYWHEEL_WARMING_RETRY_MS = 500;
const FLYWHEEL_WARMING_MAX_RETRY_MS = 2_000;
const FLYWHEEL_WARMING_MAX_ATTEMPTS = 10;
const MAX_CLIENT_CACHE_ENTRIES = 16;

export interface FlywheelWorkbenchHost {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: { readonly sync: ReadonlySignal<SyncStatus> };
  readonly view?: ReadonlySignal<string>;
  readonly registerPlugin: (contribution: {
    readonly plugin: 'flywheel';
    readonly chrome: readonly [{
      readonly id: 'flywheel';
      readonly plugin: 'flywheel';
      readonly region: 'bottom-nav';
      readonly order: number;
      readonly icon: 'pinwheel';
      readonly ariaLabel: string;
      readonly action: { readonly kind: 'view'; readonly viewId: 'flywheel' };
      readonly indicator?: ReadonlySignal<FlywheelBadgeIndicator | null>;
    }];
  }) => () => void;
}

export interface FlywheelWidgetHost {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly signal?: AbortSignal;
  readonly navigate?: (params: Record<string, string>) => void;
}

export function normalizeFlywheelWindow(raw: unknown): FlywheelWindowId {
  if (raw === '6h' || raw === '24h' || raw === '4d' || raw === '7d') return raw;
  return '24h';
}

/** Normalizes untrusted query values into a valid triage status filter. */
export function normalizeFlywheelTriageStatus(raw: unknown): FlywheelTriageStatusFilter {
  if (
    raw === 'pending' ||
    raw === 'accepted' ||
    raw === 'rejected' ||
    raw === 'deferred' ||
    raw === 'all'
  ) {
    return raw;
  }
  return 'pending';
}

export function buildFlywheelDashboardUrl(
  windowId: FlywheelWindowId,
  executor: string,
  source: string,
): string {
  const qs = new URLSearchParams();
  qs.set('window', windowId);
  const ex = normalizeFlywheelFacet(executor);
  const src = normalizeFlywheelFacet(source);
  if (ex !== 'all') qs.set('executor', ex);
  if (src !== 'all') qs.set('source', src);
  return `${FLYWHEEL_DASHBOARD_PATH}?${qs.toString()}`;
}

/** Builds the query URL for `GET /api/flywheel/triage`. */
export function buildFlywheelTriageUrl(
  status: FlywheelTriageStatusFilter,
  source: string,
): string {
  const qs = new URLSearchParams();
  qs.set('status', status);
  const src = normalizeFlywheelFacet(source);
  if (src !== 'all') qs.set('source', src);
  return `${FLYWHEEL_TRIAGE_PATH}?${qs.toString()}`;
}

/** Builds the encoded action endpoint URL for `POST /api/flywheel/triage/:id`. */
export function buildFlywheelTriageActionUrl(bindingId: string): string {
  return `${FLYWHEEL_TRIAGE_PATH}/${encodeURIComponent(bindingId)}`;
}

export interface CoalescedSchedulerOptions {
  readonly debounceMs: number;
  readonly minIntervalMs: number;
  readonly now?: () => number;
  readonly setTimer?: (fn: () => void, ms: number) => unknown;
  readonly clearTimer?: (handle: unknown) => void;
}

export interface CoalescedScheduler {
  trigger(): void;
  markRan(): void;
  cancel(): void;
  readonly pending: boolean;
}

/**
 * Non-starving trailing throttle: keeps an already-armed timer alive across
 * rapid SSE bursts (unlike reset-on-every-event debounce) while enforcing at
 * least `minIntervalMs` between runs.
 */
export function createCoalescedScheduler(
  run: () => void,
  opts: CoalescedSchedulerOptions,
): CoalescedScheduler {
  const now = opts.now ?? (() => Date.now());
  const setTimer = opts.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer =
    opts.clearTimer ?? ((h) => clearTimeout(h as ReturnType<typeof setTimeout>));
  let handle: unknown = null;
  let lastRunAt = -Infinity;
  return {
    trigger(): void {
      if (handle !== null) return;
      const elapsed = now() - lastRunAt;
      const wait = Math.max(opts.debounceMs, opts.minIntervalMs - elapsed);
      handle = setTimer(() => {
        handle = null;
        lastRunAt = now();
        run();
      }, Math.max(0, wait));
    },
    markRan(): void {
      lastRunAt = now();
    },
    cancel(): void {
      if (handle !== null) {
        clearTimer(handle);
        handle = null;
      }
    },
    get pending(): boolean {
      return handle !== null;
    },
  };
}

interface EtagEntry<T> {
  readonly etag: string | null;
  readonly data: T;
}

interface ClientSnapshotCache {
  readonly dashboard: Map<string, EtagEntry<FlywheelDashboardData>>;
  readonly triage: Map<string, EtagEntry<FlywheelTriageData>>;
  health: EtagEntry<FlywheelHealthData> | null;
  triageUnavailable: boolean;
  healthUnavailable: boolean;
}

const clientCaches = new WeakMap<object, ClientSnapshotCache>();

function getClientCache(client: Pick<ImpClient, 'fetch'>): ClientSnapshotCache {
  let entry = clientCaches.get(client);
  if (!entry) {
    entry = {
      dashboard: new Map(),
      triage: new Map(),
      health: null,
      triageUnavailable: false,
      healthUnavailable: false,
    };
    clientCaches.set(client, entry);
  }
  return entry;
}

function putBounded<T>(map: Map<string, EtagEntry<T>>, key: string, val: EtagEntry<T>): void {
  if (map.has(key)) map.delete(key);
  else if (map.size >= MAX_CLIENT_CACHE_ENTRIES) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) map.delete(oldest);
  }
  map.set(key, val);
}

function readEtag(resp: Response): string | null {
  try {
    return resp.headers?.get('etag') ?? null;
  } catch {
    return null;
  }
}

async function fetchWithEtag(
  client: Pick<ImpClient, 'fetch'>,
  url: string,
  sig: AbortSignal,
  etag: string | null,
): Promise<Response> {
  return client.fetch(url, {
    signal: sig,
    cache: 'no-store',
    ...(etag ? { headers: { 'If-None-Match': etag } } : {}),
  });
}

export const FLYWHEEL_DASHBOARD_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: FLYWHEEL_DASHBOARD_WIDGET,
  title: 'Flywheel',
  description: 'Queueing pressure, stage dwell times, and landing throughput across executors.',
  icon: 'pinwheel',
  mode: 'module',
  slot: 'view',
  capabilities: Object.freeze({
    capabilities: Object.freeze([
      'ui.read',
      'ui.navigate',
      'state.read:tasks',
      'state.read:flywheel',
    ] as const),
    reads: Object.freeze(['tasks', 'flywheel'] as const),
  }),
});

let sharedActiveViewFetchInFlight = false;
let sharedUnfilteredViewCount = 0;
const sharedBadgeIndicator = signal<FlywheelBadgeIndicator | null>(null);

function sameBadge(a: FlywheelBadgeIndicator | null, b: FlywheelBadgeIndicator | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.tone === b.tone &&
    a.count === b.count &&
    a.cap === b.cap &&
    a.tooltip === b.tooltip &&
    a.ariaLabel === b.ariaLabel
  );
}

function updateSharedBadgeFromData(data: FlywheelDashboardData): void {
  const next = computeFlywheelBadgeIndicator(data);
  if (!sameBadge(sharedBadgeIndicator.peek(), next)) {
    sharedBadgeIndicator.value = next;
  }
}

type LoadReason = 'init' | 'user' | 'sse' | 'warming';

export function registerWidgets(registry: WidgetRegistry, host?: FlywheelWidgetHost): void {
  defineFlywheelView();
  registry.register(FLYWHEEL_DASHBOARD_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void {
      defineFlywheelView();
      const doc = root.ownerDocument;
      const win = doc.defaultView;
      const view = doc.createElement(IMP_FLYWHEEL_VIEW_TAG) as ImpFlywheelView;
      root.replaceChildren(view);

      const parseExecutorParam = (p: Record<string, unknown>): string =>
        normalizeFlywheelFacet(p['executor']);
      const parseSourceParam = (p: Record<string, unknown>): string => {
        const rawSrc = typeof p['source'] === 'string' ? p['source'].trim() : '';
        if (rawSrc) return normalizeFlywheelFacet(rawSrc);
        return normalizeFlywheelFacet(p['scope']);
      };

      const initParams = ctx.params.peek();
      let windowId: FlywheelWindowId = normalizeFlywheelWindow(initParams['window']);
      let executor = parseExecutorParam(initParams);
      let source = parseSourceParam(initParams);
      let triageStatus: FlywheelTriageStatusFilter = normalizeFlywheelTriageStatus(initParams['triage']);

      let countedUnfiltered = false;
      const syncUnfilteredCount = (): void => {
        const want = !ctx.signal.aborted && executor === 'all' && source === 'all';
        if (want !== countedUnfiltered) {
          countedUnfiltered = want;
          sharedUnfilteredViewCount += want ? 1 : -1;
        }
      };
      syncUnfilteredCount();

      // Coalesce async dashboard/triage/health/SSE state patches into at most one
      // synchronous DOM render per animation frame.
      let pendingPatch: FlywheelViewStatePatch | null = null;
      let rafId: number | null = null;
      const flushState = (): void => {
        if (rafId !== null) {
          win?.cancelAnimationFrame?.(rafId);
          rafId = null;
        }
        const patch = pendingPatch;
        pendingPatch = null;
        if (patch && !ctx.signal.aborted) {
          view.setState(patch);
        }
      };
      const scheduleState = (patch: FlywheelViewStatePatch): void => {
        if (ctx.signal.aborted) return;
        pendingPatch = pendingPatch ? { ...pendingPatch, ...patch } : { ...patch };
        if (typeof win?.requestAnimationFrame !== 'function') {
          flushState();
          return;
        }
        if (rafId === null) {
          rafId = win.requestAnimationFrame(() => {
            rafId = null;
            flushState();
          });
        }
      };

      let dashAc: AbortController | null = null;
      let triageAc: AbortController | null = null;
      let healthAc: AbortController | null = null;
      let dashInFlight = false;
      let triageInFlight = false;
      let healthInFlight = false;
      let hasData = false;
      let triageLoaded = false;
      let healthLoaded = false;
      let lastHealthFetchAt = -Infinity;
      let pendingDashSse = false;
      let pendingTriageSse = false;
      let pendingHealthSse = false;
      let deferredWhileHidden = false;
      let warmingTimer: ReturnType<typeof setTimeout> | null = null;
      let warmingAttempts = 0;

      const cancelWarming = (): void => {
        if (warmingTimer !== null) {
          clearTimeout(warmingTimer);
          warmingTimer = null;
        }
      };

      const isHidden = (): boolean => doc.visibilityState === 'hidden';

      const loadTriage = async (reason: LoadReason, showLoading: boolean): Promise<void> => {
        if (ctx.signal.aborted) return;
        const client = host?.client ?? getDefaultImpClient();
        const cache = getClientCache(client);
        if (cache.triageUnavailable && reason !== 'user') return;
        if (triageInFlight) {
          if (reason === 'sse' || reason === 'warming') {
            pendingTriageSse = true;
            return;
          }
          triageAc?.abort();
        }
        const myAc = new AbortController();
        triageAc = myAc;
        triageInFlight = true;
        pendingTriageSse = false;
        const sig = AbortSignal.any([ctx.signal, myAc.signal]);
        const tUrl = buildFlywheelTriageUrl(triageStatus, source);
        const cached = cache.triage.get(tUrl) ?? null;
        if (showLoading) {
          scheduleState({
            ...(cached ? { triage: cached.data } : {}),
            triageLoading: !cached,
            triageError: null,
            triageStatus,
          });
        }
        try {
          const resp = await fetchWithEtag(client, tUrl, sig, cached?.etag ?? null);
          if (sig.aborted) return;
          if (resp.status === 304 && cached) {
            triageLoaded = true;
            scheduleState({
              triage: cached.data,
              triageUnavailable: false,
              triageLoading: false,
              triageError: null,
              triageStatus,
            });
            return;
          }
          if (resp.status === 404) {
            cache.triageUnavailable = true;
            triageLoaded = true;
            scheduleState({
              triage: null,
              triageUnavailable: true,
              triageLoading: false,
              triageError: null,
              triageStatus,
            });
            return;
          }
          if (!resp.ok) {
            let errText = `Triage HTTP ${resp.status}`;
            try {
              const parsed = (await resp.json()) as { error?: string };
              if (parsed?.error) errText = parsed.error;
            } catch {
              // keep status text
            }
            if (!sig.aborted) {
              scheduleState({
                triageUnavailable: false,
                triageLoading: false,
                triageError: errText,
                triageStatus,
              });
            }
            return;
          }
          const triage = (await resp.json()) as FlywheelTriageData;
          if (sig.aborted) return;
          cache.triageUnavailable = false;
          putBounded(cache.triage, tUrl, { etag: readEtag(resp), data: triage });
          triageLoaded = true;
          scheduleState({
            triage,
            triageUnavailable: false,
            triageLoading: false,
            triageError: null,
            triageStatus,
          });
        } catch (err: unknown) {
          if (sig.aborted) return;
          scheduleState({
            triageLoading: false,
            triageError: err instanceof Error ? err.message : String(err),
          });
        } finally {
          if (triageAc === myAc) {
            triageInFlight = false;
            triageAc = null;
            if (pendingTriageSse && !ctx.signal.aborted) {
              pendingTriageSse = false;
              sseScheduler.trigger();
            }
          }
        }
      };

      const loadHealth = async (reason: LoadReason): Promise<void> => {
        if (ctx.signal.aborted) return;
        const client = host?.client ?? getDefaultImpClient();
        const cache = getClientCache(client);
        if (cache.healthUnavailable && reason !== 'user') return;
        if (reason === 'sse' && Date.now() - lastHealthFetchAt < FLYWHEEL_HEALTH_SSE_MIN_INTERVAL_MS) {
          return;
        }
        if (healthInFlight) {
          if (reason === 'sse' || reason === 'warming') {
            pendingHealthSse = true;
            return;
          }
          healthAc?.abort();
        }
        const myAc = new AbortController();
        healthAc = myAc;
        healthInFlight = true;
        pendingHealthSse = false;
        lastHealthFetchAt = Date.now();
        const sig = AbortSignal.any([ctx.signal, myAc.signal]);
        const cached = cache.health;
        try {
          const resp = await fetchWithEtag(client, FLYWHEEL_HEALTH_PATH, sig, cached?.etag ?? null);
          if (sig.aborted) return;
          if (resp.status === 304 && cached) {
            healthLoaded = true;
            scheduleState({
              healthData: cached.data,
              healthUnavailable: false,
              healthError: null,
            });
            return;
          }
          if (resp.status === 404) {
            cache.healthUnavailable = true;
            healthLoaded = true;
            scheduleState({ healthData: null, healthUnavailable: true, healthError: null });
            return;
          }
          if (!resp.ok) {
            scheduleState({ healthUnavailable: false, healthError: `Health HTTP ${resp.status}` });
            return;
          }
          const parsed = (await resp.json()) as Partial<FlywheelHealthData> | null;
          if (sig.aborted) return;
          healthLoaded = true;
          if (parsed && Array.isArray(parsed.suites)) {
            const healthData = parsed as FlywheelHealthData;
            cache.healthUnavailable = false;
            cache.health = { etag: readEtag(resp), data: healthData };
            scheduleState({ healthData, healthUnavailable: false, healthError: null });
          } else {
            cache.healthUnavailable = true;
            scheduleState({ healthData: null, healthUnavailable: true, healthError: null });
          }
        } catch (err: unknown) {
          if (sig.aborted) return;
          scheduleState({
            healthError: err instanceof Error ? err.message : String(err),
          });
        } finally {
          if (healthAc === myAc) {
            healthInFlight = false;
            healthAc = null;
            if (pendingHealthSse && !ctx.signal.aborted) {
              pendingHealthSse = false;
              sseScheduler.trigger();
            }
          }
        }
      };

      const scheduleWarmingRetry = (warming: boolean): void => {
        cancelWarming();
        if (!warming || ctx.signal.aborted) {
          warmingAttempts = 0;
          return;
        }
        if (warmingAttempts >= FLYWHEEL_WARMING_MAX_ATTEMPTS) return;
        const delay = Math.min(
          FLYWHEEL_WARMING_MAX_RETRY_MS,
          FLYWHEEL_WARMING_RETRY_MS * 2 ** Math.min(warmingAttempts, 3),
        );
        warmingAttempts += 1;
        warmingTimer = setTimeout(() => {
          warmingTimer = null;
          if (ctx.signal.aborted) return;
          if (isHidden()) {
            deferredWhileHidden = true;
            return;
          }
          void load({ reason: 'warming', includeTriage: false, includeHealth: false });
        }, delay);
      };

      const loadDashboard = async (reason: LoadReason): Promise<void> => {
        if (ctx.signal.aborted) return;
        if (dashInFlight) {
          // Never abort an in-flight fetch on SSE/warming ticks (avoids livelock
          // under multi-event/sec Store traffic).
          if (reason === 'sse' || reason === 'warming') {
            pendingDashSse = true;
            return;
          }
          dashAc?.abort();
        }
        const myAc = new AbortController();
        dashAc = myAc;
        dashInFlight = true;
        pendingDashSse = false;
        sharedActiveViewFetchInFlight = true;
        if (reason !== 'warming') {
          cancelWarming();
          warmingAttempts = 0;
        }
        const sig = AbortSignal.any([ctx.signal, myAc.signal]);
        const client = host?.client ?? getDefaultImpClient();
        const cache = getClientCache(client);
        const url = buildFlywheelDashboardUrl(windowId, executor, source);
        const cached = cache.dashboard.get(url) ?? null;

        if (reason === 'init' || reason === 'user') {
          const cachedTriage =
            reason === 'init'
              ? (cache.triage.get(buildFlywheelTriageUrl(triageStatus, source))?.data ?? undefined)
              : undefined;
          const cachedHealth = reason === 'init' ? (cache.health?.data ?? undefined) : undefined;
          if (cached) hasData = true;
          scheduleState({
            ...(cached ? { data: cached.data } : {}),
            ...(cachedTriage ? { triage: cachedTriage, triageLoading: false } : {}),
            ...(cachedHealth ? { healthData: cachedHealth } : {}),
            ...(reason === 'init' && !cachedTriage && !cache.triageUnavailable
              ? { triageLoading: true }
              : {}),
            ...(cache.triageUnavailable ? { triageUnavailable: true } : {}),
            ...(cache.healthUnavailable ? { healthUnavailable: true } : {}),
            loading: true,
            error: null,
            window: windowId,
            executor,
            source,
            triageStatus,
          });
        }

        try {
          const resp = await fetchWithEtag(client, url, sig, cached?.etag ?? null);
          if (sig.aborted) return;
          let data: FlywheelDashboardData;
          if (resp.status === 304 && cached) {
            data = cached.data;
          } else {
            if (!resp.ok) {
              throw new Error(`HTTP ${resp.status}`);
            }
            data = (await resp.json()) as FlywheelDashboardData;
            if (sig.aborted) return;
            putBounded(cache.dashboard, url, { etag: readEtag(resp), data });
          }
          hasData = true;
          if (executor === 'all' && source === 'all') {
            updateSharedBadgeFromData(data);
          }
          // Paint primary dashboard immediately without waiting for triage/health.
          scheduleState({
            data,
            loading: false,
            error: null,
            window: windowId,
            executor,
            source,
          });
          scheduleWarmingRetry(data.warming === true);
        } catch (err: unknown) {
          if (sig.aborted) return;
          scheduleState({
            loading: false,
            error: err instanceof Error ? err.message : String(err),
          });
        } finally {
          if (dashAc === myAc) {
            dashInFlight = false;
            dashAc = null;
            sharedActiveViewFetchInFlight = false;
            if (pendingDashSse && !ctx.signal.aborted) {
              pendingDashSse = false;
              sseScheduler.trigger();
            }
          }
        }
      };

      const load = async (opts: {
        reason: LoadReason;
        includeTriage: boolean;
        includeHealth: boolean;
      }): Promise<void> => {
        if (ctx.signal.aborted) return;
        if (opts.reason !== 'warming') sseScheduler.markRan();
        const tasks: Promise<void>[] = [loadDashboard(opts.reason)];
        if (opts.includeTriage) {
          tasks.push(loadTriage(opts.reason, opts.reason === 'init' && !triageLoaded));
        }
        if (opts.includeHealth) {
          tasks.push(loadHealth(opts.reason));
        }
        await Promise.allSettled(tasks);
      };

      const sseScheduler = createCoalescedScheduler(
        () => {
          if (ctx.signal.aborted) return;
          if (isHidden()) {
            deferredWhileHidden = true;
            return;
          }
          void load({ reason: 'sse', includeTriage: true, includeHealth: true });
        },
        {
          debounceMs: FLYWHEEL_SSE_DEBOUNCE_MS,
          minIntervalMs: FLYWHEEL_SSE_MIN_INTERVAL_MS,
        },
      );

      view.setCallbacks({
        onFilterChange(patch) {
          const prevSource = source;
          if (patch.window !== undefined) windowId = normalizeFlywheelWindow(patch.window);
          if (patch.executor !== undefined) executor = normalizeFlywheelFacet(patch.executor);
          if (patch.source !== undefined) source = normalizeFlywheelFacet(patch.source);
          syncUnfilteredCount();
          if (host?.navigate) {
            host.navigate({
              view: 'flywheel',
              window: windowId === '24h' ? '' : windowId,
              executor: executor === 'all' ? '' : executor,
              source: source === 'all' ? '' : source,
              scope: '',
            });
          }
          void load({
            reason: 'user',
            includeTriage: source !== prevSource || (!triageLoaded && !triageInFlight),
            includeHealth: !healthLoaded && !healthInFlight,
          });
        },
        onTriageStatusChange(nextStatus) {
          triageStatus = nextStatus;
          void loadTriage('user', true);
        },
        async onTriageAction(req) {
          if (ctx.signal.aborted) return;
          flushState();
          view.markTriageInFlight(req.bindingId, true);
          const client = host?.client ?? getDefaultImpClient();
          const cache = getClientCache(client);
          try {
            const resp = await client.fetch(buildFlywheelTriageActionUrl(req.bindingId), {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({
                action: req.action,
                expected_revision: req.expectedRevision,
                ...(req.executor ? { executor: req.executor } : {}),
                ...(req.note ? { note: req.note } : {}),
              }),
              signal: ctx.signal,
              cache: 'no-store',
            });
            if (resp.status === 409) {
              let msg = 'Item updated since review. Review the new revision before acting.';
              let refreshed: FlywheelTriageItem | null = null;
              try {
                const body = (await resp.json()) as {
                  readonly error?: string;
                  readonly expected_revision?: string;
                  readonly new_revision?: string;
                  readonly item?: FlywheelTriageItem | null;
                };
                if (body.expected_revision && body.new_revision) {
                  msg = `Updated since review (${shortRev(body.expected_revision)} → ${shortRev(body.new_revision)}). Card refreshed — review the latest revision before acting.`;
                } else if (body.error) {
                  msg = body.error;
                }
                refreshed = body.item ?? null;
              } catch {
                // keep default message
              }
              cache.triage.clear();
              flushState();
              view.applyTriageConflict(req.bindingId, msg, refreshed);
              return;
            }
            if (!resp.ok) {
              let errText = `Triage failed (HTTP ${resp.status})`;
              try {
                const body = (await resp.json()) as { readonly error?: string };
                if (body.error) errText = body.error;
              } catch {
                // keep default message
              }
              flushState();
              view.markTriageInFlight(req.bindingId, false);
              view.setState({ triageError: errText });
              return;
            }
            const body = (await resp.json()) as { readonly item?: FlywheelTriageItem | null };
            cache.triage.clear();
            cache.dashboard.clear();
            cache.health = null;
            flushState();
            view.applyTriageResult(req.bindingId, body.item ?? null);
            await load({ reason: 'user', includeTriage: true, includeHealth: true });
          } catch (err: unknown) {
            if (ctx.signal.aborted) return;
            flushState();
            view.markTriageInFlight(req.bindingId, false);
            view.setState({
              triageError: err instanceof Error ? err.message : String(err),
            });
          }
        },
        onRefresh() {
          void load({ reason: 'user', includeTriage: true, includeHealth: true });
        },
        onRunHealth(suiteId) {
          void (async () => {
            if (ctx.signal.aborted) return;
            scheduleState({ healthRunningSuite: suiteId ?? '__all__', healthError: null });
            const client = host?.client ?? getDefaultImpClient();
            const cache = getClientCache(client);
            try {
              const resp = await client.fetch(FLYWHEEL_HEALTH_RUN_PATH, {
                method: 'POST',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify(suiteId ? { suite_id: suiteId } : {}),
                signal: ctx.signal,
              });
              if (!resp.ok) throw new Error(`Health run HTTP ${resp.status}`);
              if (!ctx.signal.aborted) {
                cache.health = null;
                cache.triage.clear();
                scheduleState({ healthRunningSuite: null });
                await load({ reason: 'user', includeTriage: true, includeHealth: true });
              }
            } catch (err: unknown) {
              if (ctx.signal.aborted) return;
              scheduleState({
                healthRunningSuite: null,
                healthError: err instanceof Error ? err.message : String(err),
              });
            }
          })();
        },
        onNavigate(url) {
          const qs = new URLSearchParams(url.split('?')[1] ?? '');
          const next: Record<string, string> = {};
          qs.forEach((v, k) => {
            next[k] = v;
          });
          if (host?.navigate) {
            host.navigate(next);
          } else if (win) {
            win.location.assign(url);
          }
        },
      });

      const unsubParams = ctx.params.subscribe((p) => {
        if (typeof p['view'] === 'string' && p['view'] !== 'flywheel') {
          view.closeFilters();
        }
        const nw = normalizeFlywheelWindow(p['window']);
        const ne = parseExecutorParam(p);
        const ns = parseSourceParam(p);
        if (nw !== windowId || ne !== executor || ns !== source) {
          const sourceChanged = ns !== source;
          windowId = nw;
          executor = ne;
          source = ns;
          syncUnfilteredCount();
          void load({
            reason: 'user',
            includeTriage: sourceChanged || (!triageLoaded && !triageInFlight),
            includeHealth: !healthLoaded && !healthInFlight,
          });
        }
      });

      let seenSeq = ctx.state.sync?.peek().lastSeq ?? 0;
      const stopSync = effect(() => {
        const seq = ctx.state.sync?.value.lastSeq ?? 0;
        if (seq > 0 && seq !== seenSeq) {
          seenSeq = seq;
          if (isHidden()) {
            deferredWhileHidden = true;
          } else {
            sseScheduler.trigger();
          }
        }
      });

      const onVisibilityChange = (): void => {
        if (!isHidden() && deferredWhileHidden && !ctx.signal.aborted) {
          deferredWhileHidden = false;
          if (hasData) sseScheduler.trigger();
          else void load({ reason: 'sse', includeTriage: true, includeHealth: true });
        }
      };
      doc.addEventListener?.('visibilitychange', onVisibilityChange);

      ctx.signal.addEventListener(
        'abort',
        () => {
          if (dashInFlight) sharedActiveViewFetchInFlight = false;
          syncUnfilteredCount();
          unsubParams();
          stopSync();
          doc.removeEventListener?.('visibilitychange', onVisibilityChange);
          sseScheduler.cancel();
          cancelWarming();
          if (rafId !== null) {
            win?.cancelAnimationFrame?.(rafId);
            rafId = null;
          }
          pendingPatch = null;
          dashAc?.abort();
          triageAc?.abort();
          healthAc?.abort();
          view.remove();
        },
        { once: true },
      );

      void load({ reason: 'init', includeTriage: true, includeHealth: true });
    },
  });
}

/** Standard Workbench v2 bottom-nav slot registration (`order: 35`, `icon: 'pinwheel'`). */
export function registerWorkbenchPlugin(wb: FlywheelWorkbenchHost): () => void {
  const ac = new AbortController();
  let badgeInFlight = false;
  let badgeDeferred = false;
  const doc = typeof document !== 'undefined' ? document : null;
  const isHidden = (): boolean => doc?.visibilityState === 'hidden';

  const refreshBadge = async (): Promise<void> => {
    if (
      ac.signal.aborted ||
      !wb.client ||
      badgeInFlight ||
      sharedActiveViewFetchInFlight ||
      sharedUnfilteredViewCount > 0
    ) {
      return;
    }
    if (isHidden()) {
      badgeDeferred = true;
      return;
    }
    badgeInFlight = true;
    const url = buildFlywheelDashboardUrl('24h', 'all', 'all');
    const cache = getClientCache(wb.client);
    const cached = cache.dashboard.get(url) ?? null;
    try {
      const resp = await fetchWithEtag(wb.client, url, ac.signal, cached?.etag ?? null);
      if (ac.signal.aborted) return;
      if (resp.status === 304 && cached) {
        updateSharedBadgeFromData(cached.data);
        return;
      }
      if (!resp.ok) return;
      const data = (await resp.json()) as FlywheelDashboardData;
      if (ac.signal.aborted) return;
      putBounded(cache.dashboard, url, { etag: readEtag(resp), data });
      updateSharedBadgeFromData(data);
    } catch {
      // Ignore background badge poll errors.
    } finally {
      badgeInFlight = false;
    }
  };

  const badgeScheduler = createCoalescedScheduler(
    () => {
      void refreshBadge();
    },
    {
      debounceMs: FLYWHEEL_BADGE_DEBOUNCE_MS,
      minIntervalMs: FLYWHEEL_BADGE_MIN_INTERVAL_MS,
    },
  );

  let seenBadgeSeq = -1;
  const stopSync = wb.state
    ? effect(() => {
        const seq = wb.state!.sync.value.lastSeq;
        if (seq >= 0 && seq !== seenBadgeSeq) {
          seenBadgeSeq = seq;
          if (isHidden()) badgeDeferred = true;
          else badgeScheduler.trigger();
        }
      })
    : null;

  const activeView = computed(() => wb.view?.value ?? 'chat');
  const stopView = effect(() => {
    if (
      activeView.value === 'flywheel' &&
      !sharedActiveViewFetchInFlight &&
      sharedUnfilteredViewCount === 0
    ) {
      badgeScheduler.trigger();
    }
  });

  const onVisibilityChange = (): void => {
    if (!isHidden() && badgeDeferred && !ac.signal.aborted) {
      badgeDeferred = false;
      badgeScheduler.trigger();
    }
  };
  doc?.addEventListener?.('visibilitychange', onVisibilityChange);

  const unregister = wb.registerPlugin({
    plugin: 'flywheel',
    chrome: [
      {
        id: FLYWHEEL_NAV_SLOT_ID,
        plugin: 'flywheel',
        region: 'bottom-nav',
        order: FLYWHEEL_NAV_ORDER,
        icon: 'pinwheel',
        ariaLabel: 'Flywheel',
        action: { kind: 'view', viewId: 'flywheel' },
        indicator: sharedBadgeIndicator,
      },
    ],
  });

  return () => {
    ac.abort();
    badgeScheduler.cancel();
    doc?.removeEventListener?.('visibilitychange', onVisibilityChange);
    stopSync?.();
    stopView();
    unregister();
  };
}
