// Models & Quota UI entrypoint: registers `models.quota_pill`, `models.quota`, and `models.omnibox.models`
// over `ui/core/widgets` + `ui/core/mount` (HTTP mode uses `/api/quota/summary`, `/api/models/catalog`,
// and on-demand `/api/usage/series`; test/offline mode supports injected `QuotaTransport` or `UiState`).

import { type ImpClient, getDefaultImpClient } from '@imp/core/client';
import type { JsonSchema } from '@imp/core/dispatch';
import type { Capability, CapabilityManifest } from '@imp/core/doors';
import type {
  ContributionContext,
  ContributionSpec,
  JsonObject,
  QueryResult,
  ReadonlySignal,
  TableQuerySpec,
  UiState,
} from '@imp/core/mount';
import { type Signal, batch, computed, effect, signal } from '@imp/core/reactive';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { ImpOmnibox, OmniboxProvider } from '@imp/components/omnibox';
import { toast } from '@imp/components/toast';
import {
  IMP_MODELS_QUOTA_DRAWER_TAG,
  ImpModelsQuotaDrawer,
  type ModelSetDefaultDetail,
  defineModelsQuotaDrawer,
} from './quota_drawer';
import {
  type QuotaDataInput,
  type QuotaHysteresisMap,
  type QuotaSeverity,
  type QuotaScopeFilter,
  type QuotaSnapshot,
  type QuotaWindowId,
  type RoutingContext,
  DEFAULT_QUOTA_WINDOW,
  evaluateQuotaRisk,
  hasSharedSlotDefault,
  isLegacyQuotaTab,
  isRecord,
  isSafeRecordKey,
  normalizeScopeFilter,
  normalizeWindowId,
} from './quota_model';
import { createModelsOmniboxProvider } from './quota_query';
import {
  IMP_MODELS_QUOTA_PILL_TAG,
  ImpModelsQuotaPill,
  type QuotaNavigateDetail,
  type QuotaRefreshDetail,
  buildQuotaViewUrl,
  defineModelsQuotaPill,
  formatDialPctNumber,
} from './quota_pill';
import {
  IMP_MODELS_QUOTA_VIEW_TAG,
  ImpModelsQuotaView,
  type QuotaRouteState,
  type QuotaWindowChangeDetail,
  defineModelsQuotaView,
  formatQuotaRoute,
  parseQuotaParams,
  parseQuotaRoute,
} from './quota';

export * from './quota_model';
export * from './quota_query';
export {
  IMP_MODELS_QUOTA_DRAWER_TAG,
  IMP_MODELS_QUOTA_PILL_TAG,
  IMP_MODELS_QUOTA_VIEW_TAG,
  ImpModelsQuotaDrawer,
  ImpModelsQuotaPill,
  ImpModelsQuotaView,
  buildQuotaViewUrl,
  defineModelsQuotaDrawer,
  defineModelsQuotaPill,
  defineModelsQuotaView,
  formatDialPctNumber,
  formatQuotaRoute,
  parseQuotaParams,
  parseQuotaRoute,
};
export type {
  ModelSetDefaultDetail,
  QuotaNavigateDetail,
  QuotaRefreshDetail,
  QuotaRouteState,
  QuotaWindowChangeDetail,
};

export const MODELS_QUOTA_PILL_ID = 'models.quota_pill' as const;
export const MODELS_QUOTA_VIEW_ID = 'models.quota' as const;
export const MODELS_QUOTA_TICK_MS = 30_000;

const READ_TABLES = Object.freeze([
  'models',
  'quota_profiles',
  'quota_snapshots',
  'usage_events',
  'agents',
  'agent',
  'actor',
  'config',
]);

export const MODELS_QUOTA_PILL_CAPABILITIES: CapabilityManifest = Object.freeze({
  capabilities: Object.freeze<readonly Capability[]>([
    'ui.read',
    'ui.navigate',
    'state.read:models',
    'state.read:quota_profiles',
    'state.read:quota_snapshots',
    'state.read:usage_events',
    'state.read:agents',
    'state.read:agent',
    'state.read:actor',
    'state.read:config',
    'plugin.action:models',
  ]),
  reads: READ_TABLES,
});

export const MODELS_QUOTA_CAPABILITIES: CapabilityManifest = Object.freeze({
  capabilities: Object.freeze<readonly Capability[]>([
    'ui.read',
    'ui.navigate',
    'state.read:models',
    'state.read:quota_profiles',
    'state.read:quota_snapshots',
    'state.read:usage_events',
    'state.read:agents',
    'state.read:agent',
    'state.read:actor',
    'state.read:config',
    'plugin.action:models',
  ]),
  reads: READ_TABLES,
});

export const MODELS_QUOTA_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    view: Object.freeze({ type: 'string' }),
    tab: Object.freeze({ type: 'string' }),
    scope: Object.freeze({ type: 'string' }),
    // Accept arbitrary strings like tab/scope so unrecognized ?window= values normalize to 5m instead of failing mount.
    window: Object.freeze({ type: 'string' }),
    status: Object.freeze({ type: 'string' }),
    focus: Object.freeze({ type: 'string' }),
    pool: Object.freeze({ type: 'string' }),
    model: Object.freeze({ type: 'string' }),
    q: Object.freeze({ type: 'string' }),
  }),
});

export const MODELS_QUOTA_PILL_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: MODELS_QUOTA_PILL_ID,
  title: 'Quota',
  description: 'Icon-only cap-proximity quota dial (or active [models].quota_dial plugin metric) with hover summary popover.',
  icon: 'gauge',
  mode: 'module',
  slot: 'bottom-nav',
  order: 50,
  capabilities: MODELS_QUOTA_PILL_CAPABILITIES,
});

export const MODELS_QUOTA_VIEW_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: MODELS_QUOTA_VIEW_ID,
  title: 'Quota',
  description: 'Unified model and shared-slot quota, guardrail, reset-countdown, verified-429, and freshness view.',
  icon: 'gauge',
  mode: 'module',
  slot: 'main',
  order: 20,
  paramsSchema: MODELS_QUOTA_PARAMS_SCHEMA,
  capabilities: MODELS_QUOTA_CAPABILITIES,
});

export interface QuotaProfileHistoryResult {
  readonly snapshots: readonly Readonly<Record<string, unknown>>[];
  readonly profiles: readonly Readonly<Record<string, unknown>>[];
}

export interface QuotaTransport {
  load(window: QuotaWindowId, signal: AbortSignal): Promise<QuotaDataInput>;
  refresh(signal: AbortSignal): Promise<void>;
  setDefaultModel?(modelId: string, signal: AbortSignal): Promise<void>;
  loadBucketHistory?(
    bucketKey: string,
    window: QuotaWindowId,
    signal: AbortSignal,
  ): Promise<QuotaProfileHistoryResult>;
}

export interface HttpQuotaTransportOptions {
  readonly client?: ImpClient;
  readonly getStoreId?: () => string;
  readonly getRouting?: () => JsonObject | undefined;
}

function withStoreQuery(path: string, extra: Readonly<Record<string, string>>, getStoreId?: () => string): string {
  const sp = new URLSearchParams(extra);
  const sid = getStoreId?.().trim() ?? '';
  if (sid && sid !== 'default') sp.set('store_id', sid);
  const qs = sp.toString();
  return qs ? `${path}?${qs}` : path;
}

async function fetchJsonChecked(
  client: ImpClient,
  url: string,
  init: RequestInit,
  label: string,
): Promise<Record<string, unknown>> {
  const data: unknown = await client.json<unknown>(url, init);
  if (!isRecord(data)) throw new Error(`Invalid ${label} response payload`);
  return data;
}

/** Creates an `ImpClient`-backed `QuotaTransport` over `/api/quota/summary`, `/api/models/catalog`, `/api/usage/series`, and `/api/models/refresh`. */
export function createHttpQuotaTransport(opts: HttpQuotaTransportOptions = {}): QuotaTransport {
  const fixedClient = opts.client ?? null;
  const resolveClient = (): ImpClient => fixedClient ?? getDefaultImpClient();
  return {
    async load(window, signal) {
      const cl = resolveClient();
      const summaryUrl = withStoreQuery('/api/quota/summary', { window }, opts.getStoreId);
      const catalogUrl = withStoreQuery(
        '/api/models/catalog',
        { include_unavailable: 'true' },
        opts.getStoreId,
      );
      const [summary, catalog] = await Promise.all([
        fetchJsonChecked(cl, summaryUrl, { cache: 'no-cache', signal }, 'GET /api/quota/summary'),
        fetchJsonChecked(cl, catalogUrl, { cache: 'no-cache', signal }, 'GET /api/models/catalog'),
      ]);
      const profiles = Array.isArray(summary['quota_profiles'])
        ? summary['quota_profiles'].filter((b): b is Record<string, unknown> => isRecord(b))
        : [];
      const models = Array.isArray(catalog['models'])
        ? catalog['models'].filter((m): m is Record<string, unknown> => isRecord(m))
        : [];
      const baseRouting = extractRoutingFromRow(opts.getRouting?.());
      const defaultModel =
        (typeof summary['default_model'] === 'string' && summary['default_model'].trim()) ||
        (typeof catalog['default_model'] === 'string' && catalog['default_model'].trim()) ||
        baseRouting?.defaultModel ||
        null;
      return {
        profiles,
        models,
        snapshots: [],
        usage: [],
        routing: {
          ...baseRouting,
          defaultModel,
        },
      };
    },
    async loadBucketHistory(bucketKey, window, signal) {
      const cl = resolveClient();
      const url = withStoreQuery(
        '/api/usage/series',
        { window, bucket: bucketKey },
        opts.getStoreId,
      );
      const data = await fetchJsonChecked(cl, url, { cache: 'no-cache', signal }, 'GET /api/usage/series');
      return {
        snapshots: Array.isArray(data['quota_snapshots'])
          ? data['quota_snapshots'].filter((s): s is Record<string, unknown> => isRecord(s))
          : [],
        profiles: Array.isArray(data['quota_profiles'])
          ? data['quota_profiles'].filter((b): b is Record<string, unknown> => isRecord(b))
          : [],
      };
    },
    async refresh(signal) {
      const cl = resolveClient();
      const url = withStoreQuery('/api/models/refresh', {}, opts.getStoreId);
      await cl.json<unknown>(url, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: '{}',
        signal,
      });
    },
  };
}

export interface RegisterModelsWidgetsOptions {
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly replace?: boolean;
  readonly signal?: AbortSignal;
  readonly client?: ImpClient;
  readonly quotaVersion?: ReadonlySignal<number>;
  readonly catalogVersion?: ReadonlySignal<number>;
  readonly getStoreId?: () => string;
  readonly omnibox?: ImpOmnibox | null;
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
  readonly registerOmnibox?: boolean;
  readonly getRouting?: () => JsonObject | undefined;
  readonly routingVersion?: ReadonlySignal<number>;
  readonly readOnly?: boolean;
  readonly onNavigate?: (detail: QuotaNavigateDetail) => void;
  readonly onRefresh?: () => Promise<void> | void;
  readonly onSetDefaultModel?: (modelId: string, previousModelId: string | null) => Promise<void> | void;
  readonly notify?: boolean;
  readonly isOffline?: () => boolean;
}

/** Domain-free plugin widget host interface passed by any v2 shell (`ui/core/widgets.ts`). */
export interface ModelsPluginWidgetHost {
  readonly signal: AbortSignal;
  readonly client?: ImpClient;
  readonly state?: { readonly sync?: ReadonlySignal<{ readonly phase?: string; readonly authRequired?: boolean }> };
  readonly quotaVersion?: ReadonlySignal<number>;
  readonly catalogVersion?: ReadonlySignal<number>;
  readonly getStoreId?: () => string;
  readonly omnibox?: ImpOmnibox | null;
  readonly readOnly?: boolean;
  readonly routingVersion?: ReadonlySignal<number>;
  readonly getSetting?: (path: string) => unknown;
  readonly registerOmniboxProvider?: (provider: OmniboxProvider, signal: AbortSignal) => void;
  readonly omniboxConfig?: { readonly enabled?: boolean };
  readonly registerChromeWidget?: (spec: {
    readonly id: 'quota';
    readonly widgetId: string;
    readonly slot?: string;
    readonly order: number;
    readonly icon: string;
    readonly ariaLabel: string;
    readonly viewId: string;
  }) => void;
  readonly navigate?: (params: Readonly<Record<string, string>>, opts?: { readonly replace?: boolean }) => void;
}

export interface ModelsQuotaControllerOptions {
  readonly transport: QuotaTransport;
  readonly now?: () => number;
  readonly initialWindow?: QuotaWindowId;
  readonly pollIntervalMs?: number;
  readonly onNavigate?: (detail: QuotaNavigateDetail) => void;
  readonly onSetDefaultModel?: (modelId: string, previousModelId: string | null) => Promise<void> | void;
  readonly notify?: boolean;
}

export interface ModelsQuotaController {
  readonly snapshot: Signal<QuotaSnapshot>;
  readonly loading: Signal<boolean>;
  readonly refreshing: Signal<boolean>;
  readonly error: Signal<string>;
  readonly window: Signal<QuotaWindowId>;
  readonly omniboxProvider: OmniboxProvider;
  reload(window?: QuotaWindowId): Promise<QuotaSnapshot>;
  refresh(): Promise<QuotaSnapshot>;
  setDefaultModel(modelId: string, previousModelId?: string | null): Promise<void>;
  navigate(detail: QuotaNavigateDetail): void;
  bindPill(pill: ImpModelsQuotaPill, signal: AbortSignal): void;
  bindView(view: ImpModelsQuotaView, signal: AbortSignal): void;
  dispose(): void;
}

export interface ModelsQuotaContributionOptions {
  readonly readOnly?: boolean;
  readonly id?: string;
  readonly transport?: QuotaTransport;
  readonly omnibox?: ImpOmnibox | null;
  readonly now?: () => number;
  readonly initialWindow?: QuotaWindowId;
  readonly tickMs?: number;
  readonly onNavigate?: (detail: QuotaNavigateDetail) => void;
  readonly onRefresh?: () => Promise<void> | void;
  readonly onSetDefaultModel?: (modelId: string, previousModelId: string | null) => Promise<void> | void;
  readonly notify?: boolean;
}

/** Reactive chrome-slot indicator shape matching `specs/workbench.md` §2.2 for passive top-right `quota` slot. */
export interface QuotaChromeIndicator {
  readonly severity: QuotaSeverity;
  readonly marker: QuotaSnapshot['pill']['marker'];
  readonly label: string;
  readonly tooltip: string;
}

interface StateFeed {
  readonly snapshot: Signal<QuotaSnapshot>;
  readonly loading: Signal<boolean>;
  readonly error: Signal<string>;
  readonly offline: ReadonlySignal<boolean>;
  readonly window: Signal<QuotaWindowId>;
  setRefreshError(message: string): void;
  recompute(): QuotaSnapshot;
  reloadNow?(): Promise<void>;
  ensureBucketHistory?(bucketKey: string, window: QuotaWindowId): Promise<void>;
}

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const QUOTA_SNAP_KEY = 'snap:quota_summary';
const UNAVAILABLE_OFFLINE = 'Unavailable offline';

interface ModelsOfflineCacheLike {
  getPage<T = unknown>(key: string): Promise<{ readonly payload: T } | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'snap';
    readonly payload: unknown;
  }): Promise<boolean>;
}

function getModelsOfflineCache(): ModelsOfflineCacheLike | null {
  const raw = (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!isRecord(raw)) return null;
  if (typeof raw['getPage'] !== 'function' || typeof raw['putPage'] !== 'function') return null;
  return raw as unknown as ModelsOfflineCacheLike;
}

function isSyncAuthRequired(sync: unknown): boolean {
  return isRecord(sync) && sync['authRequired'] === true;
}

function isModelsSyncOffline(sync: unknown): boolean {
  if (!isRecord(sync)) return false;
  const phase = sync['phase'];
  return phase === 'offline' || phase === 'reconnecting' || sync['authRequired'] === true;
}

function makeOfflineOneWayError(): Error & { code: 'E_OFFLINE_ONE_WAY' } {
  return Object.assign(new Error(UNAVAILABLE_OFFLINE), { code: 'E_OFFLINE_ONE_WAY' as const });
}

function safeQueryTable(
  state: UiState,
  table: string,
  signal: AbortSignal,
  extra?: Pick<TableQuerySpec, 'orderBy' | 'limit'>,
): () => QueryResult | null {
  if (!state.queryTable) return () => null;
  try {
    const sig = state.queryTable({ kind: 'table', table, ...extra }, { signal });
    return () => {
      try {
        return sig.value;
      } catch {
        return null;
      }
    };
  } catch {
    return () => null;
  }
}

function extractRoutingFromRow(row: JsonObject | undefined): RoutingContext | undefined {
  if (!row || !isRecord(row)) return undefined;
  const src = isRecord(row['models']) ? row['models'] : row;
  const defaultModel =
    typeof src['default'] === 'string'
      ? src['default']
      : typeof src['default_model'] === 'string'
        ? src['default_model']
        : typeof src['defaultModel'] === 'string'
          ? src['defaultModel']
          : null;
  const fallbacks = Array.isArray(src['fallbacks'])
    ? src['fallbacks'].filter((x): x is string => typeof x === 'string')
    : [];
  const disabledProviders = Array.isArray(src['disabled_providers'])
    ? src['disabled_providers'].filter((x): x is string => typeof x === 'string')
    : Array.isArray(src['blocked_providers'])
      ? src['blocked_providers'].filter((x): x is string => typeof x === 'string')
      : isRecord(src['policy']) && Array.isArray(src['policy']['blocked_providers'])
        ? src['policy']['blocked_providers'].filter((x): x is string => typeof x === 'string')
        : [];
  const vmRaw = isRecord(src['virtual_models'])
    ? src['virtual_models']
    : isRecord(src['virtualModels'])
      ? src['virtualModels']
      : null;
  let virtualTargets: string[] | undefined;
  if (vmRaw) {
    const set = new Set<string>();
    for (const v of Object.values(vmRaw)) {
      if (Array.isArray(v)) {
        for (const x of v) if (typeof x === 'string') set.add(x);
      }
    }
    if (set.size > 0) virtualTargets = [...set];
  }
  const rawDial = typeof src['quota_dial'] === 'string' ? src['quota_dial'].trim() : '';
  const quotaDial = rawDial || null;
  return {
    defaultModel,
    fallbacks,
    disabledProviders,
    ...(virtualTargets ? { virtualTargets } : {}),
    ...(quotaDial ? { quotaDial } : {}),
  };
}

interface HttpQuotaFeedSource {
  readonly window: Signal<QuotaWindowId>;
  readonly buckets: Signal<readonly Record<string, unknown>[]>;
  readonly models: Signal<readonly Record<string, unknown>[]>;
  readonly historySamples: Signal<readonly Record<string, unknown>[]>;
  readonly historyBuckets: Signal<readonly Record<string, unknown>[]>;
  readonly defaultModel: Signal<string | null>;
  readonly hasLoaded: Signal<boolean>;
  readonly loading: Signal<boolean>;
  readonly fetchError: Signal<string>;
  reload(opts?: { readonly window?: QuotaWindowId; readonly includeCatalog?: boolean }): Promise<void>;
  waitReady(signal?: AbortSignal): Promise<void>;
  ensureBucketHistory(bucketKey: string, window: QuotaWindowId): Promise<void>;
  retain(): () => void;
}

function createHttpQuotaFeedSource(opts: {
  readonly client: ImpClient;
  readonly getStoreId?: () => string;
  readonly quotaVersion?: ReadonlySignal<number>;
  readonly catalogVersion?: ReadonlySignal<number>;
  readonly initialWindow?: QuotaWindowId;
  readonly signal?: AbortSignal;
  readonly isOffline?: () => boolean;
}): HttpQuotaFeedSource {
  const winSig = signal<QuotaWindowId>(opts.initialWindow ?? '24h');
  const bucketsSig = signal<readonly Record<string, unknown>[]>([]);
  const modelsSig = signal<readonly Record<string, unknown>[]>([]);
  const historySamplesSig = signal<readonly Record<string, unknown>[]>([]);
  const historyBucketsSig = signal<readonly Record<string, unknown>[]>([]);
  const defaultModelSig = signal<string | null>(null);
  const hasLoadedSig = signal<boolean>(false);
  const loadingSig = signal<boolean>(true);
  const fetchErrorSig = signal<string>('');

  const historyByBucket = new Map<
    string,
    {
      readonly key: string;
      readonly samples: readonly Record<string, unknown>[];
      readonly bucketRows: readonly Record<string, unknown>[];
    }
  >();
  let refCount = 0;
  let lifeAc: AbortController | null = null;
  let stopWatch: (() => void) | null = null;
  let loadSeq = 0;
  let loadAc: AbortController | null = null;
  let inFlightKey = '';
  let inFlightPromise: Promise<void> | null = null;
  let lastCatalogVersion = -1;
  let lastQuotaVersion = -1;
  let lastSummaryKey = '';

  const rebuildHistorySignals = (): void => {
    const samples: Record<string, unknown>[] = [];
    const buckets: Record<string, unknown>[] = [];
    for (const entry of historyByBucket.values()) {
      for (const s of entry.samples) samples.push(s);
      for (const b of entry.bucketRows) buckets.push(b);
    }
    batch(() => {
      historySamplesSig.value = samples;
      historyBucketsSig.value = buckets;
    });
  };

  const runLoad = (req?: {
    readonly window?: QuotaWindowId;
    readonly includeCatalog?: boolean;
    readonly force?: boolean;
  }): Promise<void> => {
    const win = req?.window ?? winSig.peek();
    const qVer = opts.quotaVersion?.peek() ?? 0;
    const cVer = opts.catalogVersion?.peek() ?? 0;
    const wantCatalog =
      req?.includeCatalog === true || !hasLoadedSig.peek() || cVer !== lastCatalogVersion;
    const summaryKey = `${win}:${opts.getStoreId?.() ?? 'default'}`;
    if (
      !req?.force &&
      hasLoadedSig.peek() &&
      summaryKey === lastSummaryKey &&
      qVer === lastQuotaVersion &&
      !wantCatalog
    ) {
      return Promise.resolve();
    }
    const wantKey = `${summaryKey}:${qVer}:${cVer}:${wantCatalog ? 1 : 0}`;
    if (!req?.force && inFlightPromise && inFlightKey === wantKey && loadAc && !loadAc.signal.aborted) {
      return inFlightPromise;
    }

    const seq = ++loadSeq;
    loadAc?.abort();
    const ac = new AbortController();
    loadAc = ac;
    const parentSig = lifeAc?.signal ?? opts.signal;
    const onParentAbort = (): void => ac.abort();
    parentSig?.addEventListener('abort', onParentAbort, { once: true });

    if (!hasLoadedSig.peek()) loadingSig.value = true;
    const promise = (async () => {
      const storeId = opts.getStoreId?.() ?? 'default';
      const cache = getModelsOfflineCache();
      const applyCached = async (): Promise<boolean> => {
        if (!cache || hasLoadedSig.peek()) return false;
        const hit = await cache.getPage<unknown>(QUOTA_SNAP_KEY).catch(() => null);
        if (seq !== loadSeq || ac.signal.aborted || !hit || !isRecord(hit.payload)) return false;
        const p = hit.payload;
        if (typeof p['store_id'] === 'string' && p['store_id'] !== storeId) return false;
        const cBuckets = Array.isArray(p['quota_profiles'])
          ? p['quota_profiles'].filter((b): b is Record<string, unknown> => isRecord(b))
          : [];
        const cModels = Array.isArray(p['models'])
          ? p['models'].filter((m): m is Record<string, unknown> => isRecord(m))
          : [];
        const cDefault = typeof p['default_model'] === 'string' && p['default_model'].trim()
          ? p['default_model'].trim()
          : null;
        if (cBuckets.length === 0 && cModels.length === 0) return false;
        batch(() => {
          bucketsSig.value = cBuckets;
          modelsSig.value = cModels;
          defaultModelSig.value = cDefault;
          hasLoadedSig.value = true;
          loadingSig.value = false;
          fetchErrorSig.value = '';
        });
        return true;
      };
      try {
        await applyCached();
        if (seq !== loadSeq || ac.signal.aborted) return;
        if (opts.isOffline?.()) {
          if (!hasLoadedSig.peek()) {
            batch(() => {
              loadingSig.value = false;
              fetchErrorSig.value = 'Store connection is offline. Reconnect or retry to load quota telemetry.';
            });
          } else {
            loadingSig.value = false;
          }
          return;
        }
        const summaryUrl = withStoreQuery('/api/quota/summary', { window: win }, opts.getStoreId);
        const catalogUrl = withStoreQuery(
          '/api/models/catalog',
          { include_unavailable: 'true' },
          opts.getStoreId,
        );
        const [summary, catalog] = await Promise.all([
          fetchJsonChecked(
            opts.client,
            summaryUrl,
            { cache: 'no-cache', signal: ac.signal },
            'GET /api/quota/summary',
          ),
          wantCatalog
            ? fetchJsonChecked(
                opts.client,
                catalogUrl,
                { cache: 'no-cache', signal: ac.signal },
                'GET /api/models/catalog',
              )
            : Promise.resolve(null),
        ]);
        if (seq !== loadSeq || ac.signal.aborted) return;
        const nextBuckets = Array.isArray(summary['quota_profiles'])
          ? summary['quota_profiles'].filter((b): b is Record<string, unknown> => isRecord(b))
          : [];
        const nextModels = catalog && Array.isArray(catalog['models'])
          ? catalog['models'].filter((m): m is Record<string, unknown> => isRecord(m))
          : modelsSig.peek();
        const nextDefault =
          (typeof summary['default_model'] === 'string' && summary['default_model'].trim()) ||
          (catalog && typeof catalog['default_model'] === 'string' && catalog['default_model'].trim()) ||
          null;
        if (qVer !== lastQuotaVersion || req?.force) {
          historyByBucket.clear();
          rebuildHistorySignals();
        }
        lastSummaryKey = summaryKey;
        lastQuotaVersion = qVer;
        if (wantCatalog) lastCatalogVersion = cVer;
        batch(() => {
          bucketsSig.value = nextBuckets;
          if (wantCatalog) modelsSig.value = nextModels;
          defaultModelSig.value = nextDefault;
          hasLoadedSig.value = true;
          loadingSig.value = false;
          fetchErrorSig.value = '';
        });
        if (cache) {
          void cache.putPage({
            key: QUOTA_SNAP_KEY,
            scopeKey: 'snap',
            kind: 'snap',
            payload: {
              store_id: storeId,
              window: win,
              quota_profiles: nextBuckets,
              models: nextModels,
              default_model: nextDefault,
            },
          }).catch(() => false);
        }
      } catch (err) {
        if (!ac.signal.aborted && seq === loadSeq) {
          const hit = await applyCached();
          if (ac.signal.aborted || seq !== loadSeq || hit) return;
          const off = Boolean(opts.isOffline?.());
          batch(() => {
            loadingSig.value = false;
            if (!(off && hasLoadedSig.peek())) {
              fetchErrorSig.value = err instanceof Error ? err.message : String(err);
            }
          });
        }
      } finally {
        parentSig?.removeEventListener('abort', onParentAbort);
        if (seq === loadSeq) {
          inFlightKey = '';
          inFlightPromise = null;
        }
      }
    })();
    inFlightKey = wantKey;
    inFlightPromise = promise;
    return promise;
  };

  const ensureBucketHistory = async (bucketKey: string, win: QuotaWindowId): Promise<void> => {
    const clean = bucketKey.trim();
    if (!clean || opts.isOffline?.()) return;
    const qVer = opts.quotaVersion?.peek() ?? 0;
    const cacheKey = `${clean}\0${win}\0${qVer}`;
    if (historyByBucket.get(clean)?.key === cacheKey) return;
    const sig = lifeAc?.signal;
    try {
      const url = withStoreQuery(
        '/api/usage/series',
        { window: win, bucket: clean },
        opts.getStoreId,
      );
      const data = await fetchJsonChecked(
        opts.client,
        url,
        { cache: 'no-cache', ...(sig ? { signal: sig } : {}) },
        'GET /api/usage/series',
      );
      if (sig?.aborted) return;
      const snapshots = Array.isArray(data['quota_snapshots'])
        ? data['quota_snapshots'].filter((s): s is Record<string, unknown> => isRecord(s))
        : [];
      const bucketRows = Array.isArray(data['quota_profiles'])
        ? data['quota_profiles'].filter((b): b is Record<string, unknown> => isRecord(b))
        : [];
      historyByBucket.set(clean, { key: cacheKey, samples: snapshots, bucketRows });
      rebuildHistorySignals();
    } catch {
      // Non-fatal: drawer still renders without trend chart if history endpoint fails.
    }
  };

  const retain = (): (() => void) => {
    refCount += 1;
    if (refCount === 1) {
      lifeAc = new AbortController();
      stopWatch = effect(() => {
        const win = winSig.value;
        void opts.quotaVersion?.value;
        void opts.catalogVersion?.value;
        void runLoad({ window: win });
      });
    }
    let released = false;
    return () => {
      if (released) return;
      released = true;
      refCount = Math.max(0, refCount - 1);
      if (refCount === 0) {
        stopWatch?.();
        stopWatch = null;
        loadAc?.abort();
        loadAc = null;
        lifeAc?.abort();
        lifeAc = null;
      }
    };
  };

  const waitReady = (signal?: AbortSignal): Promise<void> => {
    if (hasLoadedSig.peek() || signal?.aborted) return Promise.resolve();
    const p = inFlightPromise ?? runLoad({ window: winSig.peek() });
    if (!signal) return p;
    return new Promise<void>((resolve) => {
      const onAbort = (): void => resolve();
      signal.addEventListener('abort', onAbort, { once: true });
      void p.finally(() => {
        signal.removeEventListener('abort', onAbort);
        resolve();
      });
    });
  };

  return {
    window: winSig,
    buckets: bucketsSig,
    models: modelsSig,
    historySamples: historySamplesSig,
    historyBuckets: historyBucketsSig,
    defaultModel: defaultModelSig,
    hasLoaded: hasLoadedSig,
    loading: loadingSig,
    fetchError: fetchErrorSig,
    reload: (r) => runLoad({ ...r, force: true }),
    waitReady,
    ensureBucketHistory,
    retain,
  };
}

export function mergeBucketHistoryDetails(
  summaryBucket: Readonly<Record<string, unknown>>,
  historyBucket: Readonly<Record<string, unknown>>,
): Record<string, unknown> {
  const sMeta = isRecord(summaryBucket['meta']) ? summaryBucket['meta'] : {};
  const hMeta = isRecord(historyBucket['meta']) ? historyBucket['meta'] : {};
  const nextMeta: Record<string, unknown> = { ...sMeta };
  for (const key of [
    'source_links',
    'sourceLinks',
    'surface_aggregate_totals',
    'how_usage_affects_quota',
    'mechanics',
    'top_models',
    'aggregate_samples',
    'slot_telemetry',
    'guardrail_bounds',
  ] as const) {
    if (key in hMeta && hMeta[key] !== undefined) nextMeta[key] = hMeta[key];
  }
  const sGuard = isRecord(sMeta['guardrail']) ? sMeta['guardrail'] : null;
  const hGuard = isRecord(hMeta['guardrail']) ? hMeta['guardrail'] : null;
  if (hGuard) {
    const mergedGuard: Record<string, unknown> = { ...(sGuard ?? {}) };
    if ('series24h' in hGuard && hGuard['series24h'] !== undefined) mergedGuard['series24h'] = hGuard['series24h'];
    if ('sourceLinks' in hGuard && hGuard['sourceLinks'] !== undefined) mergedGuard['sourceLinks'] = hGuard['sourceLinks'];
    if ('source_links' in hGuard && hGuard['source_links'] !== undefined) mergedGuard['source_links'] = hGuard['source_links'];
    if (isRecord(hGuard['windows'])) {
      mergedGuard['windows'] = {
        ...(isRecord(sGuard?.['windows']) ? sGuard['windows'] : {}),
        ...hGuard['windows'],
      };
    }
    nextMeta['guardrail'] = mergedGuard;
  }
  return {
    ...summaryBucket,
    ...('source_links' in historyBucket && historyBucket['source_links'] !== undefined
      ? { source_links: historyBucket['source_links'] }
      : {}),
    meta: nextMeta,
  };
}

function createStateFeed(
  state: UiState,
  lifeSignal: AbortSignal,
  opts: {
    readonly now: () => number;
    readonly tickMs: number;
    readonly initialWindow?: QuotaWindowId;
    readonly getRouting?: () => JsonObject | undefined;
    readonly routingVersion?: ReadonlySignal<number>;
    readonly httpSource?: HttpQuotaFeedSource | null;
    readonly syncHttpWindow?: boolean;
  },
): StateFeed {
  const normInitial = normalizeWindowId(opts.initialWindow);
  const http = opts.httpSource ?? null;
  const syncHttpWin = opts.syncHttpWindow !== false;
  if (http && syncHttpWin && opts.initialWindow && http.window.peek() !== normInitial) {
    http.window.value = normInitial;
  }
  const releaseHttp = http ? http.retain() : null;
  if (releaseHttp) {
    lifeSignal.addEventListener('abort', releaseHttp, { once: true });
  }
  const winSig = http && syncHttpWin ? http.window : signal<QuotaWindowId>(normInitial);
  const snapSig = signal<QuotaSnapshot>(evaluateQuotaRisk({}, { nowMs: opts.now(), window: winSig.value }));
  const loadingSig = signal<boolean>(http ? http.loading.peek() : false);
  const errorSig = signal<string>('');
  let refreshErr = '';
  let refreshErrSampleMs: number | null = null;
  let lastSyncErr = '';
  let prev: QuotaHysteresisMap = snapSig.value.hysteresis;

  const newestTs: Pick<TableQuerySpec, 'orderBy' | 'limit'> = {
    orderBy: [{ col: 'ts_ms', dir: 'desc' }],
    limit: 2000,
  };
  const qBuckets = http ? () => null : safeQueryTable(state, 'quota_profiles', lifeSignal);
  const qModels = http ? () => null : safeQueryTable(state, 'models', lifeSignal);
  const qSamples = http ? () => null : safeQueryTable(state, 'quota_snapshots', lifeSignal, newestTs);
  const qUsage = safeQueryTable(state, 'usage_events', lifeSignal, newestTs);
  const qAgents = safeQueryTable(state, 'agents', lifeSignal);
  let qAgentNodes: () => QueryResult | null = () => null;
  if (state.query) {
    try {
      const sig = state.query({ kind: 'nodes', anyTags: ['agent', 'actor'] }, { signal: lifeSignal });
      qAgentNodes = () => {
        try {
          return sig.value;
        } catch {
          return null;
        }
      };
    } catch {
      // Optional when host omits graph node queries.
    }
  }
  let readConfig: () => JsonObject | undefined = () => undefined;
  if (state.row) {
    try {
      const cfgSig = state.row('config', 'models', { signal: lifeSignal });
      readConfig = () => {
        try {
          return cfgSig.value;
        } catch {
          return undefined;
        }
      };
    } catch {
      // Optional when host omits config read capability.
    }
  }

  const tickSig = signal<number>(0);
  if (opts.tickMs > 0 && !lifeSignal.aborted) {
    const timer = setInterval(() => {
      if (!lifeSignal.aborted) tickSig.value += 1;
    }, opts.tickMs);
    lifeSignal.addEventListener('abort', () => clearInterval(timer), { once: true });
  }

  // Track only `sync.phase` (not `lastSeq` or outbox counts) so unrelated Store events such as
  // `models.refresh` and `quota.refresh.started` do not recompute snapshots or churn Quota DOM.
  const syncPhaseSig = computed(() => state.sync?.value?.phase);
  const syncAuthSig = computed(() => isSyncAuthRequired(state.sync?.value));
  const offlineSig = computed(() => isModelsSyncOffline(state.sync?.value));

  const compute = (): QuotaSnapshot => {
    void tickSig.value;
    void opts.routingVersion?.value;
    const win = winSig.value;
    const bRes = qBuckets();
    const mRes = qModels();
    const sRes = qSamples();
    const uRes = qUsage();
    const aRes = qAgents();
    const anRes = qAgentNodes();
    const cfg = readConfig() ?? opts.getRouting?.();

    let buckets: readonly Readonly<Record<string, unknown>>[];
    let models: readonly Readonly<Record<string, unknown>>[];
    let samples: readonly Readonly<Record<string, unknown>>[];
    let usage: readonly Readonly<Record<string, unknown>>[];
    let isLoading: boolean;
    let syncErr = '';

    if (http) {
      const summaryBuckets = http.buckets.value;
      const histBuckets = http.historyBuckets.value;
      if (histBuckets.length > 0) {
        const byKey = new Map<string, Readonly<Record<string, unknown>>>();
        for (const hb of histBuckets) {
          const k = typeof hb['bucket_key'] === 'string' ? hb['bucket_key'] : '';
          if (k) byKey.set(k, hb);
        }
        buckets = summaryBuckets.map((sb) => {
          const k = typeof sb['bucket_key'] === 'string' ? sb['bucket_key'] : '';
          const hb = k ? byKey.get(k) : undefined;
          return hb ? mergeBucketHistoryDetails(sb, hb) : sb;
        });
      } else {
        buckets = summaryBuckets;
      }
      models = http.models.value;
      samples = http.historySamples.value;
      usage = uRes?.items ?? [];
      const hasRows = buckets.length > 0 || models.length > 0;
      const syncPhase = syncPhaseSig.value;
      const authReq = syncAuthSig.value;
      const isOff = syncPhase === 'offline' || syncPhase === 'reconnecting';
      isLoading = http.loading.value && !http.hasLoaded.value && !isOff && !authReq;
      const httpErr = http.fetchError.value;
      if (!isLoading) {
        if (!hasRows && (syncPhase === 'offline' || authReq)) {
          syncErr = authReq
            ? 'Authentication required to load quota telemetry.'
            : 'Store connection is offline. Reconnect or retry to load quota telemetry.';
        } else if (httpErr && !(hasRows && isOff)) {
          syncErr = httpErr;
        }
      }
    } else {
      buckets = bRes?.items ?? [];
      models = mRes?.items ?? [];
      samples = sRes?.items ?? [];
      usage = uRes?.items ?? [];
      const hasRows = buckets.length > 0 || models.length > 0;
      const syncPhase = buckets.length > 0 ? undefined : syncPhaseSig.value;
      const authReq = buckets.length > 0 ? false : syncAuthSig.value;
      const syncFailed =
        syncPhase === 'offline' || syncPhase === 'error' || authReq;
      const isPending = (r: QueryResult | null): boolean =>
        !syncFailed && (r?.completeness === 'loading' || r?.completeness === 'partial-cache');
      isLoading =
        (!hasRows &&
          (isPending(bRes) ||
            isPending(mRes) ||
            (!syncFailed && (syncPhase === 'hydrating' || syncPhase === 'connecting')))) ||
        (buckets.length === 0 && isPending(bRes));

      if (!hasRows && !isLoading && syncFailed) {
        syncErr =
          authReq
            ? 'Authentication required to load quota telemetry.'
            : syncPhase === 'offline'
              ? 'Store connection is offline. Reconnect or retry to load quota telemetry.'
              : 'Unable to sync quota telemetry from Store.';
      }
    }

    const mergedAgents: JsonObject[] = [...(aRes?.items ?? [])];
    if (anRes?.items.length) {
      const seenAgentIds = new Set<string>();
      for (const row of mergedAgents) {
        const rid = typeof row['id'] === 'string' ? row['id'] : (typeof row['agent_id'] === 'string' ? row['agent_id'] : '');
        if (rid) seenAgentIds.add(rid.replace(/^agent:/, ''));
      }
      for (const rawNode of anRes.items) {
        const rawId = typeof rawNode['id'] === 'string' ? rawNode['id'] : '';
        if (rawId.startsWith('human:')) continue;
        const tags = Array.isArray(rawNode['tags']) ? rawNode['tags'] : undefined;
        if (tags?.includes('human')) continue;
        const cleanId = rawId.replace(/^agent:/, '');
        if (!cleanId || seenAgentIds.has(cleanId)) continue;
        const body = isRecord(rawNode['body']) ? (rawNode['body'] as JsonObject) : rawNode;
        seenAgentIds.add(cleanId);
        mergedAgents.push(tags ? { ...body, id: cleanId, tags } : { ...body, id: cleanId });
      }
    }

    const baseRouting = extractRoutingFromRow(cfg);
    const httpDefault = http?.defaultModel.value ?? null;
    const routing: RoutingContext | undefined =
      baseRouting || httpDefault
        ? {
            fallbacks: baseRouting?.fallbacks ?? [],
            disabledProviders: baseRouting?.disabledProviders ?? [],
            ...baseRouting,
            defaultModel: baseRouting?.defaultModel ?? httpDefault,
          }
        : undefined;

    const next = evaluateQuotaRisk(
      {
        profiles: buckets,
        models,
        snapshots: samples,
        usage,
        agents: mergedAgents,
        ...(routing ? { routing } : {}),
      },
      { nowMs: opts.now(), window: win, previous: prev },
    );
    prev = next.hysteresis;
    const newestMs = newestTelemetryStamp(next);
    if (
      refreshErr &&
      newestMs > 0 &&
      (refreshErrSampleMs === null || newestMs > refreshErrSampleMs)
    ) {
      refreshErr = '';
      refreshErrSampleMs = null;
    }
    lastSyncErr = syncErr;
    batch(() => {
      loadingSig.value = isLoading;
      errorSig.value = syncErr || refreshErr;
      snapSig.value = next;
    });
    return next;
  };

  const setRefreshError = (message: string): void => {
    const clean = message.trim();
    refreshErr = clean;
    const curMs = newestTelemetryStamp(snapSig.value);
    refreshErrSampleMs = clean && curMs > 0 ? curMs : null;
    errorSig.value = lastSyncErr || clean;
  };

  if (!lifeSignal.aborted) {
    const stop = effect(() => {
      compute();
    });
    let prevOff = offlineSig.peek();
    const stopReconnect = http
      ? effect(() => {
          const off = offlineSig.value;
          const wasOff = prevOff;
          prevOff = off;
          if (wasOff && !off) {
            void http.reload({ window: winSig.peek(), includeCatalog: true });
          }
        })
      : null;
    lifeSignal.addEventListener('abort', () => { stop(); stopReconnect?.(); }, { once: true });
  }

  return {
    snapshot: snapSig,
    loading: loadingSig,
    error: errorSig,
    offline: offlineSig,
    window: winSig,
    setRefreshError,
    recompute: compute,
    ...(http
      ? {
          reloadNow: () => http.reload({ window: winSig.peek(), includeCatalog: true }),
          ensureBucketHistory: (bucketKey: string, window: QuotaWindowId) =>
            http.ensureBucketHistory(bucketKey, window),
        }
      : {}),
  };
}

const QUOTA_OWNED_URL_KEYS: readonly string[] = Object.freeze([
  'tab',
  'scope',
  'window',
  'status',
  'focus',
  'pool',
  'model',
  'q',
  'section',
]);

function buildQuotaNavDetail(opts: {
  readonly scope?: QuotaScopeFilter;
  readonly focus?: string;
  readonly model?: string;
  readonly q?: string;
  readonly window?: QuotaWindowId;
  readonly replace?: boolean;
}): QuotaNavigateDetail {
  const params: Record<string, string> = { view: 'quota' };
  if (opts.scope === 'models') params['tab'] = 'models';
  else if (opts.scope === 'shared-slot') params['tab'] = 'slots';
  if (opts.window && opts.window !== DEFAULT_QUOTA_WINDOW) params['window'] = opts.window;
  if (opts.q) params['q'] = opts.q;
  if (opts.focus) params['focus'] = opts.focus;
  if (opts.model) params['model'] = opts.model;
  return {
    url: formatQuotaRoute({
      ...(opts.scope ? { scope: opts.scope } : {}),
      ...(opts.window ? { window: opts.window } : {}),
      ...(opts.q ? { query: opts.q } : {}),
      ...(opts.focus ? { pool: opts.focus } : {}),
      ...(opts.model ? { model: opts.model } : {}),
    }),
    view: 'quota',
    params: Object.freeze(params),
    ...(opts.focus ? { pool: opts.focus } : {}),
    ...(opts.model ? { model: opts.model } : {}),
    ...(opts.replace ? { replace: true } : {}),
  };
}

// Syncs navigation params cleanly, clearing omitted quota-owned keys so filters/tabs/window never
// stick or snap back. Note guardState.local scopes widget keys under `widget:<kind>:url`; multi-view
// shells (e.g. workbench) pass `opts.onNavigate` to bind directly to the top-level URL router.
function applyNavigationToState(
  state: UiState,
  detail: QuotaNavigateDetail,
  onNavigate?: (detail: QuotaNavigateDetail) => void,
): void {
  if (onNavigate) {
    onNavigate(detail);
    return;
  }
  try {
    state.local<string>('url', 'view', '').value = detail.view;
    for (const k of QUOTA_OWNED_URL_KEYS) {
      const next =
        Object.hasOwn(detail.params, k) && typeof detail.params[k] === 'string' ? detail.params[k]! : '';
      state.local<string>('url', k, '').value = next;
    }
    for (const [k, v] of Object.entries(detail.params)) {
      if (k !== 'view' && !QUOTA_OWNED_URL_KEYS.includes(k) && isSafeRecordKey(k)) {
        state.local<string>('url', k, '').value = v;
      }
    }
  } catch {
    // Host is read-only / tainted; bubbling navigation event has already been dispatched.
  }
}

function watchRootTaint(
  root: HTMLElement,
  baseReadOnly: boolean,
  lifeSignal: AbortSignal,
  onChange?: (readOnly: boolean) => void,
): { readonly isReadOnly: () => boolean; readonly forceTaintClamp: () => void } {
  let forced = false;
  const compute = (): boolean =>
    baseReadOnly ||
    forced ||
    root.getAttribute('data-tainted') === 'true' ||
    Boolean(root.closest?.('[data-tainted="true"]'));
  let current = compute();
  onChange?.(current);
  const sync = (): void => {
    const next = compute();
    if (next !== current) {
      current = next;
      onChange?.(next);
    }
  };
  if (!lifeSignal.aborted && typeof MutationObserver === 'function') {
    const obs = new MutationObserver(sync);
    obs.observe(root, { attributes: true, attributeFilter: ['data-tainted'] });
    lifeSignal.addEventListener('abort', () => obs.disconnect(), { once: true });
  }
  return {
    isReadOnly: () => compute(),
    forceTaintClamp: () => {
      forced = true;
      sync();
    },
  };
}

function newestTelemetryStamp(snap: QuotaSnapshot): number {
  let hi = 0;
  for (const b of snap.buckets) {
    if (b.updatedMs !== null && b.updatedMs > hi) hi = b.updatedMs;
    const grMs = b.guardrail?.updatedMs ?? null;
    if (grMs !== null && grMs > hi) hi = grMs;
  }
  for (const s of snap.snapshots) {
    if (s.ts_ms > hi) hi = s.ts_ms;
  }
  return hi;
}

async function runDispatchRefresh(
  ctx: Pick<WidgetContext, 'dispatch' | 'signal'> & { readonly state?: UiState },
  refreshing: Signal<boolean>,
  feed: Pick<StateFeed, 'snapshot' | 'setRefreshError' | 'recompute' | 'reloadNow'>,
  opts: RegisterModelsWidgetsOptions | undefined,
): Promise<void> {
  if (refreshing.value || ctx.signal.aborted) return;
  if (opts?.isOffline?.() || isModelsSyncOffline(ctx.state?.sync?.peek())) {
    if (opts?.notify !== false) toast({ message: UNAVAILABLE_OFFLINE, tone: 'warn', duration: 3000 });
    return;
  }
  const beforeStamp = newestTelemetryStamp(feed.snapshot.value);
  const beforePools = feed.snapshot.value.buckets.length;
  refreshing.value = true;
  try {
    let status: 'updated' | 'partial' | 'no_collector' = 'updated';
    let warnings: string[] = [];
    if (opts?.onRefresh) {
      await opts.onRefresh();
    } else {
      const res = await ctx.dispatch('models.refresh', {});
      if (!res.ok) throw new Error(res.message);
      if (isRecord(res.value)) {
        const rawStatus = res.value['status'];
        if (rawStatus === 'partial' || rawStatus === 'no_collector' || rawStatus === 'updated') {
          status = rawStatus;
        }
        const rawWarnings = res.value['warnings'];
        if (Array.isArray(rawWarnings)) {
          warnings = rawWarnings.filter((w): w is string => typeof w === 'string' && w.trim().length > 0);
        }
      }
    }
    if (!ctx.signal.aborted && feed.reloadNow) {
      await feed.reloadNow();
    }
    if (!ctx.signal.aborted) {
      const next = feed.recompute();
      const advanced =
        newestTelemetryStamp(next) > beforeStamp || next.buckets.length !== beforePools;
      if (status === 'partial' && warnings.length > 0) {
        const detail = `Partial refresh (${warnings.slice(0, 2).join('; ')})`;
        feed.setRefreshError(detail);
        if (opts?.notify !== false) toast({ message: detail, tone: 'warn', duration: 4000 });
      } else if (status === 'no_collector' && !advanced) {
        const notice =
          warnings[0] ?? 'No active quota collector responded; showing stored telemetry.';
        if (next.buckets.length > 0) feed.setRefreshError(notice);
        if (opts?.notify !== false) toast({ message: notice, tone: 'warn', duration: 3600 });
      } else {
        feed.setRefreshError('');
        if (opts?.notify !== false) toast({ message: 'Quota refreshed', tone: 'neutral', duration: 2200 });
      }
    }
  } catch (err) {
    if (!ctx.signal.aborted) {
      const msg = err instanceof Error ? err.message : String(err);
      feed.setRefreshError(msg);
      if (opts?.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
    }
  } finally {
    if (!ctx.signal.aborted) refreshing.value = false;
  }
}

async function applyDefaultModelChange(
  modelId: string,
  previousModelId: string | null,
  ctx: Pick<WidgetContext, 'dispatch' | 'signal'> & { readonly state?: UiState },
  opts: RegisterModelsWidgetsOptions | undefined,
  recompute: () => void,
  fromUndo = false,
  onTaintBlocked?: () => void,
): Promise<void> {
  const id = modelId.trim();
  if (!id || ctx.signal.aborted) return;
  if (opts?.isOffline?.() || isModelsSyncOffline(ctx.state?.sync?.peek())) {
    throw makeOfflineOneWayError();
  }
  if (opts?.onSetDefaultModel) {
    await opts.onSetDefaultModel(id, previousModelId);
  } else {
    let res = await ctx.dispatch('models.set_default', { model: id });
    if (!res.ok && res.code === 'E_NOT_FOUND') {
      res = await ctx.dispatch('workbench.model.set', { model: id });
    }
    if (!res.ok) {
      throw Object.assign(
        new Error(res.message || `Could not set default model to ${id}`),
        res.code ? { code: res.code } : {},
      );
    }
  }

  if (ctx.signal.aborted) return;
  recompute();
  if (opts?.notify !== false && !fromUndo) {
    toast({
      message: `Default model set to ${id}`,
      tone: 'ok',
      duration: 5000,
      ...(previousModelId && previousModelId !== id
        ? {
            undo: () => {
              runDefaultModelChangeSafely(previousModelId, id, ctx, opts, recompute, true, onTaintBlocked);
            },
          }
        : {}),
    });
  }
}

function runDefaultModelChangeSafely(
  modelId: string,
  previousModelId: string | null,
  ctx: Pick<WidgetContext, 'dispatch' | 'signal'> & { readonly state?: UiState },
  opts: RegisterModelsWidgetsOptions | undefined,
  recompute: () => void,
  fromUndo = false,
  onTaintBlocked?: () => void,
): void {
  void applyDefaultModelChange(modelId, previousModelId, ctx, opts, recompute, fromUndo, onTaintBlocked).catch(
    (err: unknown) => {
      if (ctx.signal.aborted) return;
      const code = (err as { code?: string } | null)?.code;
      if (code === 'E_TAINT_BLOCKED') onTaintBlocked?.();
      if (opts?.notify !== false) {
        toast({ message: err instanceof Error ? err.message : String(err), tone: 'danger', duration: 4000 });
      }
    },
  );
}

const activeOmniboxStacks = new WeakMap<ImpOmnibox, OmniboxProvider[]>();

function registerOmniboxOnMount(
  omnibox: ImpOmnibox | null | undefined,
  provider: OmniboxProvider,
  lifeSignal: AbortSignal,
): void {
  if (!omnibox || lifeSignal.aborted) return;
  let stack = activeOmniboxStacks.get(omnibox);
  if (!stack) {
    stack = [];
    activeOmniboxStacks.set(omnibox, stack);
  }
  stack.push(provider);
  omnibox.providers = [...omnibox.providers.filter((p) => p.id !== provider.id), provider];
  lifeSignal.addEventListener(
    'abort',
    () => {
      const idx = stack.indexOf(provider);
      if (idx >= 0) stack.splice(idx, 1);
      const fallback = stack.at(-1);
      const others = omnibox.providers.filter((p) => p.id !== provider.id);
      omnibox.providers = fallback ? [...others, fallback] : others;
    },
    { once: true },
  );
}

/**
 * Standard domain-free v2 plugin UI entrypoint invoked by any `ui/core/widgets.ts` shell host
 * (zero cross-plugin imports; `specs/workbench.md` §§1.2, 2.2, 4).
 */
export function registerWidgets(registry: WidgetRegistry, host?: ModelsPluginWidgetHost): void {
  const getRouting = host?.getSetting
    ? (): JsonObject | undefined => {
        const raw = host.getSetting!('models');
        return isRecord(raw) ? (raw as JsonObject) : undefined;
      }
    : undefined;
  registerModelsWidgets(registry, {
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    ...(host?.client ? { client: host.client } : {}),
    ...(host?.state?.sync ? { isOffline: () => isModelsSyncOffline(host.state!.sync!.peek()) } : {}),
    ...(host?.quotaVersion ? { quotaVersion: host.quotaVersion } : {}),
    ...(host?.catalogVersion ? { catalogVersion: host.catalogVersion } : {}),
    ...(host?.getStoreId ? { getStoreId: host.getStoreId } : {}),
    ...(host?.omnibox !== undefined ? { omnibox: host.omnibox } : {}),
    ...(host?.readOnly !== undefined ? { readOnly: host.readOnly } : {}),
    ...(host?.registerOmniboxProvider ? { registerOmniboxProvider: host.registerOmniboxProvider } : {}),
    ...(host?.omniboxConfig?.enabled === true ? {} : { registerOmnibox: false }),
    ...(getRouting ? { getRouting } : {}),
    ...(host?.routingVersion ? { routingVersion: host.routingVersion } : {}),
    ...(host?.navigate
      ? {
          onNavigate: (detail) => {
            // Explicitly clear omitted quota-owned URL keys (especially `focus`, `pool`, `model`,
            // `tab`, `scope`, `window`) so Workbench's merging `workbench.navigate` never carries a
            // stale `&focus=` across tab switches, window changes, or dial clicks.
            const next: Record<string, string> = { view: detail.view };
            if (detail.view === 'quota') {
              for (const k of QUOTA_OWNED_URL_KEYS) next[k] = '';
            }
            for (const [k, v] of Object.entries(detail.params)) {
              if (k !== 'view' && isSafeRecordKey(k)) next[k] = v;
            }
            host.navigate!(next, detail.replace ? { replace: true } : undefined);
          },
        }
      : {}),
  });
  host?.registerChromeWidget?.({
    id: 'quota',
    widgetId: MODELS_QUOTA_PILL_ID,
    slot: 'bottom-nav',
    order: 50,
    icon: 'gauge',
    ariaLabel: 'Quota',
    viewId: 'quota',
  });
}

/**
 * Registers first-party `models.quota_pill` and `models.quota` widgets (and `models.omnibox.models`
 * when `opts.omnibox` is provided) on a `ui/core/widgets.ts` `WidgetRegistry`.
 */
export function registerModelsWidgets(registry: WidgetRegistry, opts?: RegisterModelsWidgetsOptions): void {
  const now = opts?.now ?? Date.now;
  const tickMs = opts?.tickMs ?? MODELS_QUOTA_TICK_MS;
  const httpSource = opts?.client
    ? createHttpQuotaFeedSource({
        client: opts.client,
        ...(opts.getStoreId ? { getStoreId: opts.getStoreId } : {}),
        ...(opts.quotaVersion ? { quotaVersion: opts.quotaVersion } : {}),
        ...(opts.catalogVersion ? { catalogVersion: opts.catalogVersion } : {}),
        ...(opts.signal ? { signal: opts.signal } : {}),
        ...(opts.isOffline ? { isOffline: opts.isOffline } : {}),
      })
    : null;
  if (httpSource && !opts?.signal?.aborted) {
    void httpSource.reload();
  }
  const regShared = {
    trust: 'first-party' as const,
    ...(opts?.replace !== undefined ? { replace: opts.replace } : {}),
    ...(opts?.signal !== undefined ? { signal: opts.signal } : {}),
  };

  registry.register(MODELS_QUOTA_PILL_MANIFEST, {
    ...regShared,
    slot: 'bottom-nav',
    order: 50,
    factory(root, ctx) {
      defineModelsQuotaPill();
      // Keep the quota dial feed pinned to trailing 5m regardless of the active route `window`.
      const feed = createStateFeed(ctx.state, ctx.signal, {
        now,
        tickMs,
        initialWindow: '5m',
        syncHttpWindow: false,
        ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
        ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
        httpSource,
      });
      const reloadAndRecompute = (): void => {
        if (feed.reloadNow) {
          void feed.reloadNow().then(() => {
            if (!ctx.signal.aborted) feed.recompute();
          });
        } else {
          feed.recompute();
        }
      };
      const refreshing = signal(false);
      const taint = watchRootTaint(root, Boolean(opts?.readOnly), ctx.signal);

      const pill = root.ownerDocument.createElement(IMP_MODELS_QUOTA_PILL_TAG) as ImpModelsQuotaPill;
      root.replaceChildren(pill);

      const stop = effect(() => {
        pill.snapshot = feed.snapshot.value;
        pill.refreshing = refreshing.value;
        pill.offline = feed.offline.value;
      });
      ctx.signal.addEventListener(
        'abort',
        () => {
          stop();
          pill.closePopover();
          root.replaceChildren();
        },
        { once: true },
      );

      const pillProvider = createModelsOmniboxProvider(() => feed.snapshot.value, {
        isReadOnly: taint.isReadOnly,
        ...(httpSource ? { waitReady: (sig) => httpSource.waitReady(sig) } : {}),
        onSelectModel: (id) => {
          if (!taint.isReadOnly()) {
            runDefaultModelChangeSafely(
              id,
              feed.snapshot.value.defaultModel,
              ctx,
              opts,
              reloadAndRecompute,
              false,
              taint.forceTaintClamp,
            );
          }
        },
        onOpenQuota: (scope, focus) => {
          applyNavigationToState(
            ctx.state,
            buildQuotaNavDetail({
              ...(scope ? { scope } : {}),
              ...(focus ? { focus } : {}),
            }),
            opts?.onNavigate,
          );
        },
        onRefresh: () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
      });
      if (opts?.registerOmnibox !== false) {
        if (opts?.registerOmniboxProvider) {
          opts.registerOmniboxProvider(pillProvider, ctx.signal);
        } else {
          registerOmniboxOnMount(opts?.omnibox, pillProvider, ctx.signal);
        }
      }

      pill.addEventListener(
        'imp-quota-refresh',
        () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
        { signal: ctx.signal },
      );
      pill.addEventListener(
        'imp-quota-navigate',
        (ev) => applyNavigationToState(ctx.state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
        { signal: ctx.signal },
      );
    },
  });

  registry.register(MODELS_QUOTA_VIEW_MANIFEST, {
    ...regShared,
    slot: 'main',
    order: 20,
    factory(root, ctx) {
      defineModelsQuotaView();
      const initRoute = parseQuotaParams(ctx.params.value);
      const feed = createStateFeed(ctx.state, ctx.signal, {
        now,
        tickMs,
        ...(initRoute.window ? { initialWindow: initRoute.window } : {}),
        ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
        ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
        httpSource,
      });
      const reloadAndRecompute = (): void => {
        if (feed.reloadNow) {
          void feed.reloadNow().then(() => {
            if (!ctx.signal.aborted) feed.recompute();
          });
        } else {
          feed.recompute();
        }
      };
      const refreshing = signal(false);

      const view = root.ownerDocument.createElement(IMP_MODELS_QUOTA_VIEW_TAG) as ImpModelsQuotaView;
      const taint = watchRootTaint(root, Boolean(opts?.readOnly), ctx.signal, (ro) => {
        view.readOnly = ro;
      });
      root.replaceChildren(view);

      let explicitRouteScope: QuotaScopeFilter | undefined = initRoute.scope;
      let routeHasFilterOrFocus = Boolean(initRoute.query || initRoute.pool || initRoute.model);
      let appliedSlotDefault = false;
      let appliedModelsDefault = false;
      let userSelectedScope = false;
      const defaultScopeFor = (
        snap: QuotaSnapshot,
        route: { readonly query?: string; readonly pool?: string | null; readonly model?: string | null },
        isLoading: boolean,
      ): QuotaScopeFilter => {
        if (route.model) return 'models';
        if (route.pool) {
          const hit = snap.buckets.find((b) => b.bucketKey === route.pool || b.bucketId === route.pool);
          if (hit) return hit.scopeCategory === 'shared-slot' ? 'shared-slot' : 'models';
        }
        if (route.query) return 'models';
        if (hasSharedSlotDefault(snap)) return 'shared-slot';
        if (!isLoading && snap.models.length > 0) return 'models';
        return 'shared-slot';
      };

      const stopSync = effect(() => {
        const snap = feed.snapshot.value;
        const isLoading = feed.loading.value;
        view.refreshing = refreshing.value;
        view.offline = feed.offline.value;
        view.error = feed.error.value;
        view.window = feed.window.value;
        if (explicitRouteScope === undefined && !routeHasFilterOrFocus && !userSelectedScope) {
          if (!appliedSlotDefault && hasSharedSlotDefault(snap)) {
            appliedSlotDefault = true;
            view.scope = 'shared-slot';
          } else if (!appliedSlotDefault && !appliedModelsDefault && !isLoading && snap.models.length > 0) {
            appliedModelsDefault = true;
            view.scope = 'models';
          }
        }
        // Populate snapshot before clearing `loading` so initial hydration never flashes `empty`.
        if (isLoading) {
          view.loading = true;
          view.snapshot = snap;
        } else {
          view.snapshot = snap;
          view.loading = false;
        }
      });

      let activeBucketKey: string | null = initRoute.pool ?? null;
      const applyParams = (params: JsonObject): void => {
        const route = parseQuotaParams(params);
        explicitRouteScope = route.scope;
        routeHasFilterOrFocus = Boolean(route.query || route.pool || route.model);
        const snap = feed.snapshot.value;
        const isLoading = feed.loading.value;
        const nextScope = route.scope ?? defaultScopeFor(snap, route, isLoading);
        userSelectedScope = route.scope !== undefined;
        appliedSlotDefault = route.scope === undefined && !routeHasFilterOrFocus && hasSharedSlotDefault(snap);
        appliedModelsDefault = route.scope === undefined && !routeHasFilterOrFocus && nextScope === 'models';
        const nextWindow = route.window ?? DEFAULT_QUOTA_WINDOW;
        if (nextWindow !== feed.window.value) feed.window.value = nextWindow;
        if (route.pool) {
          activeBucketKey = route.pool;
          void feed.ensureBucketHistory?.(route.pool, nextWindow);
        }
        view.applyRoute({
          scope: nextScope,
          window: nextWindow,
          query: route.query ?? '',
          ...(route.pool ? { pool: route.pool } : {}),
          ...(route.model ? { model: route.model } : {}),
        });
        if (isLegacyQuotaTab(params['tab']) || isLegacyQuotaTab(params['scope']) || params['view'] === 'guardrails') {
          const normalized = buildQuotaNavDetail({
            scope: nextScope,
            ...(route.window ? { window: route.window } : {}),
            ...(route.query ? { q: route.query } : {}),
            ...(route.pool ? { focus: route.pool } : {}),
            ...(route.model ? { model: route.model } : {}),
            replace: true,
          });
          queueMicrotask(() => {
            if (ctx.signal.aborted || ctx.params.value !== params) return;
            applyNavigationToState(ctx.state, normalized, opts?.onNavigate);
          });
        }
      };
      applyParams(ctx.params.value);
      const unsubParams = ctx.params.subscribe(applyParams);
      view.addEventListener(
        'imp-quota-navigate',
        (ev) => {
          const detail = (ev as CustomEvent<QuotaNavigateDetail>).detail;
          if (detail.view === 'quota') {
            const parsed = parseQuotaParams(detail.params);
            if (parsed.scope !== undefined) {
              explicitRouteScope = parsed.scope;
              userSelectedScope = true;
            }
          }
        },
        { signal: ctx.signal },
      );

      try {
        ctx.registerCommand<{ scope?: string; q?: string; focus?: string }>({
          id: 'models.quota.open',
          title: 'Open Quota',
          description: 'Open the Quota view (Slots & Models)',
          door: 'read',
          capabilities: ['ui.navigate'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            properties: {
              scope: { type: 'string', enum: ['shared-slot', 'models'] },
              q: { type: 'string' },
              focus: { type: 'string' },
            },
          },
          run: (args) => {
            const scope = args.scope ? normalizeScopeFilter(args.scope) : undefined;
            applyNavigationToState(
              ctx.state,
              buildQuotaNavDetail({
                ...(scope ? { scope } : {}),
                ...(args.q ? { q: args.q } : {}),
                ...(args.focus ? { focus: args.focus } : {}),
              }),
              opts?.onNavigate,
            );
          },
        });
      } catch {
        // Ignore duplicate command registration when multiple quota panes are split.
      }
      try {
        ctx.registerCommand<{ focus?: string }>({
          id: 'models.guardrails.open',
          title: 'Open Slots',
          description: 'Open shared-slot pools, guardrails, and telemetry',
          door: 'read',
          capabilities: ['ui.navigate'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            properties: { focus: { type: 'string' } },
          },
          run: (args) => {
            applyNavigationToState(
              ctx.state,
              buildQuotaNavDetail({
                scope: 'shared-slot',
                ...(args.focus ? { focus: args.focus } : {}),
              }),
              opts?.onNavigate,
            );
          },
        });
      } catch {
        // Ignore duplicate command registration when multiple quota panes are split.
      }

      if (opts?.onRefresh) {
        try {
          ctx.registerCommand({
            id: 'models.refresh',
            title: 'Refresh quota',
            description: 'Refresh model catalog and quota telemetry',
            door: 'two-way',
            capabilities: ['plugin.action:models'],
            argsSchema: { type: 'object', additionalProperties: false },
            run: async () => {
              if (opts?.isOffline?.() || isModelsSyncOffline(ctx.state?.sync?.peek())) {
                throw makeOfflineOneWayError();
              }
              await runDispatchRefresh(ctx, refreshing, feed, opts);
            },
          });
        } catch {
          // Tainted or duplicate registration.
        }
      }

      if (opts?.onSetDefaultModel && !taint.isReadOnly()) {
        try {
          ctx.registerCommand<{ model: string }>({
            id: 'models.set_default',
            title: 'Set default model',
            description: 'Switch the active default completion model',
            door: 'two-way',
            capabilities: ['plugin.action:models'],
            argsSchema: {
              type: 'object',
              additionalProperties: false,
              required: ['model'],
              properties: { model: { type: 'string' } },
            },
            run: async (args) => {
              await applyDefaultModelChange(
                args.model,
                feed.snapshot.value.defaultModel,
                ctx,
                opts,
                reloadAndRecompute,
                false,
                taint.forceTaintClamp,
              );
            },
          });
        } catch (err) {
          const code = (err as { code?: string })?.code;
          if (code === 'E_TAINT_BLOCKED') taint.forceTaintClamp();
        }
      }

      const provider = createModelsOmniboxProvider(() => feed.snapshot.value, {
        isReadOnly: taint.isReadOnly,
        ...(httpSource ? { waitReady: (sig) => httpSource.waitReady(sig) } : {}),
        onSelectModel: (id) => {
          if (!taint.isReadOnly()) {
            runDefaultModelChangeSafely(
              id,
              feed.snapshot.value.defaultModel,
              ctx,
              opts,
              reloadAndRecompute,
              false,
              taint.forceTaintClamp,
            );
          }
        },
        onOpenQuota: (scope, focus) => {
          applyNavigationToState(
            ctx.state,
            buildQuotaNavDetail({
              ...(scope ? { scope } : {}),
              ...(focus ? { focus } : {}),
            }),
            opts?.onNavigate,
          );
        },
        onRefresh: () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
      });
      if (opts?.registerOmnibox !== false) {
        if (opts?.registerOmniboxProvider) {
          opts.registerOmniboxProvider(provider, ctx.signal);
        } else {
          registerOmniboxOnMount(opts?.omnibox, provider, ctx.signal);
        }
      }

      view.addEventListener(
        'imp-quota-refresh',
        () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts);
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-inspect',
        (ev) => {
          const d = (ev as CustomEvent<{ readonly bucketKey: string; readonly window: QuotaWindowId }>).detail;
          if (d?.bucketKey) {
            activeBucketKey = d.bucketKey;
            void feed.ensureBucketHistory?.(d.bucketKey, d.window ?? feed.window.value);
          }
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-window-change',
        (ev) => {
          const nextWin = normalizeWindowId((ev as CustomEvent<QuotaWindowChangeDetail>).detail.window);
          feed.window.value = nextWin;
          if (view.dataset['detailOpen'] === 'true' && activeBucketKey) {
            void feed.ensureBucketHistory?.(activeBucketKey, nextWin);
          }
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-navigate',
        (ev) => applyNavigationToState(ctx.state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-model-set-default',
        (ev) => {
          if (taint.isReadOnly()) return;
          const d = (ev as CustomEvent<ModelSetDefaultDetail>).detail;
          runDefaultModelChangeSafely(
            d.modelId,
            d.previousModelId,
            ctx,
            opts,
            reloadAndRecompute,
            false,
            taint.forceTaintClamp,
          );
        },
        { signal: ctx.signal },
      );

      ctx.signal.addEventListener(
        'abort',
        () => {
          stopSync();
          unsubParams();
          view.drawerElement?.close();
          root.replaceChildren();
        },
        { once: true },
      );
    },
  });
}

/** Standalone controller backed by an injected `QuotaTransport` (for isolated embedding and unit tests). */
export function createModelsQuotaController(opts: ModelsQuotaControllerOptions): ModelsQuotaController {
  const now = opts.now ?? Date.now;
  const winSig = signal<QuotaWindowId>(normalizeWindowId(opts.initialWindow));
  const snapSig = signal<QuotaSnapshot>(evaluateQuotaRisk({}, { nowMs: now(), window: winSig.value }));
  const loadingSig = signal<boolean>(true);
  const refreshingSig = signal<boolean>(false);
  const errorSig = signal<string>('');
  const lifeAc = new AbortController();
  let loadSeq = 0;
  let loadAc: AbortController | null = null;
  let prev: QuotaHysteresisMap = snapSig.value.hysteresis;

  const navigate = (detail: QuotaNavigateDetail): void => {
    opts.onNavigate?.(detail);
  };

  const reload = async (nextWin?: QuotaWindowId): Promise<QuotaSnapshot> => {
    if (lifeAc.signal.aborted) return snapSig.value;
    const win = nextWin !== undefined ? normalizeWindowId(nextWin) : winSig.value;
    winSig.value = win;
    const seq = ++loadSeq;
    loadAc?.abort();
    const ac = new AbortController();
    loadAc = ac;
    const onAbort = (): void => ac.abort();
    lifeAc.signal.addEventListener('abort', onAbort, { once: true });
    try {
      const data = await opts.transport.load(win, ac.signal);
      if (seq !== loadSeq || lifeAc.signal.aborted) return snapSig.value;
      const snap = evaluateQuotaRisk(data, { nowMs: now(), window: win, previous: prev });
      prev = snap.hysteresis;
      snapSig.value = snap;
      errorSig.value = '';
      loadingSig.value = false;
      return snap;
    } catch (err) {
      if (!ac.signal.aborted && seq === loadSeq && !lifeAc.signal.aborted) {
        errorSig.value = err instanceof Error ? err.message : String(err);
        loadingSig.value = false;
      }
      return snapSig.value;
    } finally {
      lifeAc.signal.removeEventListener('abort', onAbort);
    }
  };

  const refresh = async (): Promise<QuotaSnapshot> => {
    if (refreshingSig.value || lifeAc.signal.aborted) return snapSig.value;
    refreshingSig.value = true;
    try {
      await opts.transport.refresh(lifeAc.signal);
      const snap = await reload();
      if (opts.notify && !lifeAc.signal.aborted) {
        toast({ message: 'Quota refreshed', tone: 'neutral', duration: 2200 });
      }
      return snap;
    } catch (err) {
      if (!lifeAc.signal.aborted) {
        const msg = err instanceof Error ? err.message : String(err);
        errorSig.value = msg;
        if (opts.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
      }
      return snapSig.value;
    } finally {
      if (!lifeAc.signal.aborted) refreshingSig.value = false;
    }
  };

  const triggerSetDefault = (id: string, prev?: string | null, fromUndo = false): void => {
    void setDefaultModel(id, prev, fromUndo).catch((err: unknown) => {
      if (lifeAc.signal.aborted) return;
      const msg = err instanceof Error ? err.message : String(err);
      errorSig.value = msg;
      if (opts.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
    });
  };

  const setDefaultModel = async (
    modelId: string,
    previousModelId: string | null = snapSig.value.defaultModel,
    fromUndo = false,
  ): Promise<void> => {
    const id = modelId.trim();
    if (!id || lifeAc.signal.aborted) return;
    if (opts.onSetDefaultModel) {
      await opts.onSetDefaultModel(id, previousModelId);
    } else if (opts.transport.setDefaultModel) {
      await opts.transport.setDefaultModel(id, lifeAc.signal);
    } else {
      return;
    }
    if (lifeAc.signal.aborted) return;
    await reload();
    if (opts.notify !== false && !fromUndo) {
      toast({
        message: `Default model set to ${id}`,
        tone: 'ok',
        duration: 5000,
        ...(previousModelId && previousModelId !== id
          ? {
              undo: () => {
                triggerSetDefault(previousModelId, id, true);
              },
            }
          : {}),
      });
    }
  };

  if (opts.pollIntervalMs && opts.pollIntervalMs > 0) {
    const timer = setInterval(() => {
      if (!lifeAc.signal.aborted) void reload();
    }, opts.pollIntervalMs);
    lifeAc.signal.addEventListener('abort', () => clearInterval(timer), { once: true });
  }

  const omniboxProvider = createModelsOmniboxProvider(() => snapSig.value, {
    onSelectModel: (id) => {
      triggerSetDefault(id);
    },
    onOpenQuota: (scope, focus) => {
      navigate(
        buildQuotaNavDetail({
          ...(scope ? { scope } : {}),
          ...(focus ? { focus } : {}),
        }),
      );
    },
    onRefresh: () => {
      void refresh();
    },
  });

  const bindPill = (pill: ImpModelsQuotaPill, signal: AbortSignal): void => {
    const stop = effect(() => {
      pill.snapshot = snapSig.value;
      pill.refreshing = refreshingSig.value;
    });
    signal.addEventListener('abort', stop, { once: true });
    pill.addEventListener('imp-quota-refresh', () => void refresh(), { signal });
    pill.addEventListener(
      'imp-quota-navigate',
      (ev) => navigate((ev as CustomEvent<QuotaNavigateDetail>).detail),
      { signal },
    );
  };

  const bindView = (view: ImpModelsQuotaView, signal: AbortSignal): void => {
    const stop = effect(() => {
      const snap = snapSig.value;
      const isLoading = loadingSig.value;
      view.refreshing = refreshingSig.value;
      view.error = errorSig.value;
      view.window = winSig.value;
      if (isLoading) {
        view.loading = true;
        view.snapshot = snap;
      } else {
        view.snapshot = snap;
        view.loading = false;
      }
    });
    signal.addEventListener('abort', stop, { once: true });
    view.addEventListener('imp-quota-refresh', () => void refresh(), { signal });
    view.addEventListener(
      'imp-quota-window-change',
      (ev) => void reload((ev as CustomEvent<QuotaWindowChangeDetail>).detail.window),
      { signal },
    );
    view.addEventListener(
      'imp-quota-navigate',
      (ev) => navigate((ev as CustomEvent<QuotaNavigateDetail>).detail),
      { signal },
    );
    view.addEventListener(
      'imp-model-set-default',
      (ev) => {
        const d = (ev as CustomEvent<ModelSetDefaultDetail>).detail;
        triggerSetDefault(d.modelId, d.previousModelId);
      },
      { signal },
    );
  };

  return {
    snapshot: snapSig,
    loading: loadingSig,
    refreshing: refreshingSig,
    error: errorSig,
    window: winSig,
    omniboxProvider,
    reload,
    refresh,
    setDefaultModel: (id, prevId) => setDefaultModel(id, prevId),
    navigate,
    bindPill,
    bindView,
    dispose(): void {
      loadAc?.abort();
      lifeAc.abort();
    },
  };
}

/** Creates a capability-checked `ContributionSpec` compatible with `ui/core/mount.ts`. */
export function createModelsQuotaContribution(opts?: ModelsQuotaContributionOptions): ContributionSpec {
  const id = opts?.id ?? MODELS_QUOTA_VIEW_ID;
  const now = opts?.now ?? Date.now;
  const tickMs = opts?.tickMs ?? MODELS_QUOTA_TICK_MS;

  return {
    id,
    manifest: MODELS_QUOTA_CAPABILITIES,
    trust: 'first-party',
    mount(ctx: ContributionContext): void {
      if (typeof document === 'undefined') return;
      defineModelsQuotaPill();
      defineModelsQuotaView();

      const tryMount = (slots: readonly string[], el: HTMLElement): boolean => {
        for (const s of slots) {
          try {
            ctx.mountSlot(s, el);
            return true;
          } catch {
            // Try next slot alias.
          }
        }
        return false;
      };

      if (opts?.transport) {
        const ctrl = createModelsQuotaController({
          transport: opts.transport,
          now,
          ...(opts.initialWindow ? { initialWindow: opts.initialWindow } : {}),
          ...(opts.onNavigate ? { onNavigate: opts.onNavigate } : {}),
          ...(opts.onSetDefaultModel ? { onSetDefaultModel: opts.onSetDefaultModel } : {}),
          ...(opts.notify !== undefined ? { notify: opts.notify } : {}),
        });
        ctx.signal.addEventListener('abort', () => ctrl.dispose(), { once: true });

        const pill = document.createElement(IMP_MODELS_QUOTA_PILL_TAG) as ImpModelsQuotaPill;
        if (tryMount(['top-status', 'topbar.actions'], pill)) ctrl.bindPill(pill, ctx.signal);

        const view = document.createElement(IMP_MODELS_QUOTA_VIEW_TAG) as ImpModelsQuotaView;
        if (tryMount(['main', 'route.quota'], view)) ctrl.bindView(view, ctx.signal);

        registerOmniboxOnMount(opts.omnibox, ctrl.omniboxProvider, ctx.signal);
        void ctrl.reload();
        return;
      }

      if (!ctx.state) return;
      const state = ctx.state;
      const feed = createStateFeed(state, ctx.signal, {
        now,
        tickMs,
        ...(opts?.initialWindow ? { initialWindow: opts.initialWindow } : {}),
      });
      const refreshing = signal(false);
      const bridge = { dispatch: ctx.dispatch.bind(ctx), state, signal: ctx.signal };

      const pill = document.createElement(IMP_MODELS_QUOTA_PILL_TAG) as ImpModelsQuotaPill;
      if (tryMount(['top-status', 'topbar.actions'], pill)) {
        const stop = effect(() => {
          pill.snapshot = feed.snapshot.value;
          pill.refreshing = refreshing.value;
          pill.offline = feed.offline.value;
        });
        pill.addEventListener(
          'imp-quota-refresh',
          () => void runDispatchRefresh(bridge, refreshing, feed, opts),
          { signal: ctx.signal },
        );
        pill.addEventListener(
          'imp-quota-navigate',
          (ev) => applyNavigationToState(state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
          { signal: ctx.signal },
        );
        ctx.signal.addEventListener(
          'abort',
          () => {
            stop();
            pill.closePopover();
          },
          { once: true },
        );
      }

      const view = document.createElement(IMP_MODELS_QUOTA_VIEW_TAG) as ImpModelsQuotaView;
      view.readOnly = Boolean(opts?.readOnly);
      if (tryMount(['main', 'route.quota'], view)) {
        if (view.parentElement) {
          watchRootTaint(view.parentElement, Boolean(opts?.readOnly), ctx.signal, (ro) => {
            view.readOnly = ro;
          });
        }
        const stop = effect(() => {
          const snap = feed.snapshot.value;
          const isLoading = feed.loading.value;
          view.refreshing = refreshing.value;
          view.offline = feed.offline.value;
          view.error = feed.error.value;
          view.window = feed.window.value;
          if (isLoading) {
            view.loading = true;
            view.snapshot = snap;
          } else {
            view.snapshot = snap;
            view.loading = false;
          }
        });
        view.addEventListener(
          'imp-quota-refresh',
          () => void runDispatchRefresh(bridge, refreshing, feed, opts),
          { signal: ctx.signal },
        );
        view.addEventListener(
          'imp-quota-window-change',
          (ev) => {
            feed.window.value = normalizeWindowId((ev as CustomEvent<QuotaWindowChangeDetail>).detail.window);
          },
          { signal: ctx.signal },
        );
        view.addEventListener(
          'imp-quota-navigate',
          (ev) => applyNavigationToState(state, (ev as CustomEvent<QuotaNavigateDetail>).detail, opts?.onNavigate),
          { signal: ctx.signal },
        );
        view.addEventListener(
          'imp-model-set-default',
          (ev) => {
            if (view.readOnly) return;
            const d = (ev as CustomEvent<ModelSetDefaultDetail>).detail;
            runDefaultModelChangeSafely(
              d.modelId,
              d.previousModelId,
              bridge,
              opts,
              feed.recompute,
              false,
              () => {
                view.readOnly = true;
              },
            );
          },
          { signal: ctx.signal },
        );
        ctx.signal.addEventListener(
          'abort',
          () => {
            stop();
            view.drawerElement?.close();
          },
          { once: true },
        );
      }

      const provider = createModelsOmniboxProvider(() => feed.snapshot.value, {
        isReadOnly: () => view.readOnly,
        onSelectModel: (modelId) => {
          if (view.readOnly) return;
          runDefaultModelChangeSafely(
            modelId,
            feed.snapshot.value.defaultModel,
            bridge,
            opts,
            feed.recompute,
            false,
            () => {
              view.readOnly = true;
            },
          );
        },
        onOpenQuota: (scope, focus) => {
          applyNavigationToState(
            state,
            buildQuotaNavDetail({
              ...(scope ? { scope } : {}),
              ...(focus ? { focus } : {}),
            }),
            opts?.onNavigate,
          );
        },
        onRefresh: () => {
          void runDispatchRefresh(bridge, refreshing, feed, opts);
        },
      });
      registerOmniboxOnMount(opts?.omnibox, provider, ctx.signal);
    },
  };
}
