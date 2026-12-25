// Models & Quota UI entrypoint: registers `models.quota_pill`, `models.quota`, and `models.omnibox.models`
// over `ui/core/widgets` + `ui/core/mount` (HTTP mode uses `/api/quota/summary`, `/api/models/catalog`,
// and on-demand `/api/usage/series`; test/offline mode supports injected `QuotaTransport` or `UiState`).

import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client';
import type { CommandSpec, Dispatcher, JsonSchema } from '@imp/core/dispatch';
import type { Capability, CapabilityManifest } from '@imp/core/doors';
import { type PurgeTarget, onCrossTabPurge } from '@imp/core/idb';
import type {
  ChromeSummarySnapshot,
  JsonObject,
  QueryResult,
  ReadonlySignal,
  TableQuerySpec,
  UiState,
} from '@imp/core/mount';
import { type Signal, batch, computed, effect, signal, untrack } from '@imp/core/reactive';
import type { WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import type { ImpOmnibox, OmniboxProvider } from '@imp/components/omnibox';
import { type WorkingToastScope, createWorkingToasts, toast } from '@imp/components/toast';
import {
  IMP_MODELS_QUOTA_DRAWER_TAG,
  ImpModelsQuotaDrawer,
  MODELS_QUOTA_DETAIL_ID,
  MODELS_QUOTA_DETAIL_MANIFEST,
  type ModelSetDefaultDetail,
  defineModelsQuotaDrawer,
  mountModelsQuotaDetail,
} from './quota_drawer';
import {
  type QuotaDataInput,
  type QuotaHysteresisMap,
  type QuotaSeverity,
  type QuotaScopeFilter,
  type QuotaSnapshot,
  type QuotaWindowId,
  type RoutingContext,
  type SlotMetricKey,
  DEFAULT_QUOTA_WINDOW,
  evaluateQuotaRisk,
  isLegacyQuotaTab,
  isRecord,
  isSafeRecordKey,
  normalizeScopeFilter,
  normalizeWindowId,
} from './quota_model';
import {
  type SlotPlotSeriesMode,
  DEFAULT_SLOT_PLOT_DIM,
  DEFAULT_SLOT_PLOT_SERIES,
  createModelsOmniboxProvider,
  formatQuotaRoute,
  parseQuotaParams,
} from './quota_query';
import {
  IMP_MODELS_QUOTA_PILL_TAG,
  ImpModelsQuotaPill,
  type QuotaAuxViewRow,
  type QuotaAuxViewSnapshot,
  type QuotaNavigateDetail,
  type QuotaRefreshDetail,
  buildQuotaAuxSnapshot,
  buildQuotaViewUrl,
  defineModelsQuotaPill,
  formatDialPctNumber,
} from './quota_pill';
import {
  IMP_MODELS_QUOTA_VIEW_TAG,
  ImpModelsQuotaView,
  type QuotaHistoryRequestDetail,
  type QuotaWindowChangeDetail,
  defineModelsQuotaView,
} from './quota';

export * from './quota_model';
export * from './quota_query';
export { type QuotaAuxViewRow, type QuotaAuxViewSnapshot, buildQuotaAuxSnapshot };
export {
  IMP_MODELS_QUOTA_DRAWER_TAG,
  IMP_MODELS_QUOTA_PILL_TAG,
  IMP_MODELS_QUOTA_VIEW_TAG,
  ImpModelsQuotaDrawer,
  ImpModelsQuotaPill,
  ImpModelsQuotaView,
  MODELS_QUOTA_DETAIL_ID,
  MODELS_QUOTA_DETAIL_MANIFEST,
  buildQuotaViewUrl,
  defineModelsQuotaDrawer,
  defineModelsQuotaPill,
  defineModelsQuotaView,
  formatDialPctNumber,
};
export type {
  ModelSetDefaultDetail,
  QuotaNavigateDetail,
  QuotaRefreshDetail,
  QuotaWindowChangeDetail,
};

export const MODELS_QUOTA_PILL_ID = 'models.quota_pill' as const;
export const MODELS_QUOTA_VIEW_ID = 'models.quota' as const;
export const MODELS_QUOTA_TICK_MS = 30_000;
export const MODELS_QUOTA_EVENT_DEBOUNCE_MS = 150;
const MODELS_QUOTA_EVENT_MAX_WAIT_MS = 1_000;
const QUOTA_REACTIVE_MIN_INTERVAL_MS = 1_200;
const MODELS_L1_FRESH_MS = 2_000;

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

const SHARED_CAPS = Object.freeze<readonly Capability[]>([
  'ui.read',
  'ui.navigate',
  ...READ_TABLES.map((t) => `state.read:${t}` as Capability),
  'plugin.action:models',
]);
const STR_PROP = Object.freeze({ type: 'string' } as const);

export const MODELS_QUOTA_PILL_CAPABILITIES: CapabilityManifest = Object.freeze({
  capabilities: SHARED_CAPS,
  reads: READ_TABLES,
});

export const MODELS_QUOTA_CAPABILITIES: CapabilityManifest = Object.freeze({
  capabilities: SHARED_CAPS,
  reads: READ_TABLES,
});

export const MODELS_QUOTA_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    view: STR_PROP,
    tab: STR_PROP,
    scope: STR_PROP,
    window: STR_PROP,
    metric: STR_PROP,
    series: STR_PROP,
    slot: STR_PROP,
    status: STR_PROP,
    focus: STR_PROP,
    pool: STR_PROP,
    model: STR_PROP,
    q: STR_PROP,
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
  description: 'Shared-slot quota, guardrail, historical line-plot, and freshness view.',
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

export interface ModelsOfflineCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName?: string;
}

export interface ModelsOfflineCacheLike {
  readonly partition?: ModelsOfflineCachePartition;
  peekPage?<T = unknown>(
    key: string,
    opts?: {
      readonly instanceId?: string;
      readonly principalHash?: string;
      readonly storeId?: string;
      readonly allowStale?: boolean;
    },
  ): { readonly payload: T } | null;
  getPage<T = unknown>(key: string): Promise<{ readonly payload: T } | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'snap';
    readonly payload: unknown;
  }): Promise<boolean>;
  deletePage?(key: string): Promise<void>;
  handleAuthRequired?(): Promise<void>;
}

type ModelsSyncLike = {
  readonly storeId?: string;
  readonly phase?: string;
  readonly authRequired?: boolean;
};

export interface HttpQuotaTransportOptions {
  readonly client?: ImpClient;
  readonly getStoreId?: () => string;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly getRouting?: () => JsonObject | undefined;
}

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const CACHE_PURGE_CHANNEL = 'imp-ui-v2:cache-purge';
const QUOTA_SNAP_KEY = 'snap:quota_summary';
const UNAVAILABLE_OFFLINE = 'Unavailable offline';
const AUTH_REQUIRED_ERROR = 'Authentication required to load quota telemetry.';
const OFFLINE_QUOTA_ERROR = 'Store connection is offline. Reconnect or retry to load quota telemetry.';
const CATALOG_QUERY = Object.freeze({ include_unavailable: 'true' });

function trimStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function recordList(v: unknown): Record<string, unknown>[] {
  return Array.isArray(v) ? v.filter((x): x is Record<string, unknown> => isRecord(x)) : [];
}

function makeAbortError(): Error {
  return Object.assign(new Error('Aborted'), { name: 'AbortError' });
}

const errMsgOf = (err: unknown): string => (err instanceof Error ? err.message : String(err));

function isAuthError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const r = err as { readonly status?: unknown; readonly code?: unknown; readonly name?: unknown };
  return r.status === 401 || r.code === 'auth_required' || r.code === 'HTTP_401' || r.name === 'AuthRequiredError';
}

type ModelsErrKind = 'abort' | 'auth' | 'offline' | 'taint' | 'conflict' | 'error';
interface ModelsErrInfo {
  readonly kind: ModelsErrKind;
  readonly code: string;
  readonly status: number;
  readonly message: string;
}
const CONFLICT_CODES = new Set(['E_CONFIG_CHANGED', 'E_CAS_CONFLICT', 'E_SETTING_LOCKED', 'HTTP_409', 'conflict']);

function classifyModelsError(err: unknown, fallback = ''): ModelsErrInfo {
  const r = isRecord(err) ? err : null;
  const status = typeof r?.['status'] === 'number' ? r['status'] : 0;
  const code = typeof r?.['code'] === 'string' ? r['code'] : '';
  const name = typeof r?.['name'] === 'string' ? r['name'] : '';
  const raw = err instanceof Error ? err.message : typeof r?.['error'] === 'string' ? r['error'] : typeof r?.['message'] === 'string' ? r['message'] : String(err ?? '');
  const message = raw.trim() ? raw : fallback;
  const lossy = !status && (!code || code === 'E_HANDLER_FAILED');
  const kind: ModelsErrKind =
    name === 'AbortError' || code === 'E_ABORTED' ? 'abort'
    : isAuthError(err) || (lossy && /\b(?:HTTP[_ ]?401|auth_required)\b|\(401\)|\b401\b.*unauthorized/i.test(message)) ? 'auth'
    : code === 'E_OFFLINE_ONE_WAY' || message === UNAVAILABLE_OFFLINE ? 'offline'
    : code === 'E_TAINT_BLOCKED' || (lossy && /\bE_TAINT_BLOCKED\b/.test(message)) ? 'taint'
    : status === 409 || CONFLICT_CODES.has(code) || (lossy && /\b(?:HTTP[_ ]?409|E_CONFIG_CHANGED|E_CAS_CONFLICT|E_SETTING_LOCKED)\b|\(409\)|\b409\b.*conflict|conflict.*\b409\b|changed on disk since baseHash/i.test(message)) ? 'conflict'
    : 'error';
  return { kind, code, status, message };
}

interface DefaultOverlay {
  readonly model: Signal<string | null>;
  readonly epoch: () => number;
  readonly gen: () => number;
  readonly pending: Map<string, Promise<void>>;
  begin(model: string, onClear?: () => void): number;
  commit(token: number): void;
  drop(token: number): void;
  prune(startedGen: number): void;
  clear(): void;
}

function createDefaultOverlay(): DefaultOverlay {
  type Entry = { readonly t: number; readonly m: string; g: number; onClear: (() => void) | undefined };
  const model = signal<string | null>(null);
  const pending = new Map<string, Promise<void>>();
  let stack: Entry[] = [], seq = 0, gen = 0, ep = 0;
  const sync = (): void => { model.value = stack.at(-1)?.m ?? null; };
  return {
    model,
    pending,
    epoch: () => ep,
    gen: () => gen,
    begin(m, onClear) {
      const t = ++seq;
      stack.push({ t, m, g: 0, onClear });
      sync();
      return t;
    },
    commit(t) {
      const e = stack.find((x) => x.t === t);
      if (e) { e.g = ++gen; e.onClear = undefined; }
    },
    drop(t) {
      const i = stack.findIndex((x) => x.t === t);
      if (i >= 0) { stack.splice(i, 1); sync(); }
    },
    prune(sg) {
      const next = stack.filter((x) => !(x.g > 0 && x.g <= sg));
      if (next.length !== stack.length) { stack = next; sync(); }
    },
    clear() {
      ep += 1;
      const old = stack;
      stack = [];
      pending.clear();
      model.value = null;
      for (const e of old) e.onClear?.();
    },
  };
}

function stripDefaultFlag(
  models: readonly Readonly<Record<string, unknown>>[],
  optModel: string | null,
): readonly Readonly<Record<string, unknown>>[] {
  return optModel !== null && models.some((m) => m['is_default'])
    ? models.map((m) => (m['is_default'] ? { ...m, is_default: false } : m))
    : models;
}

function resolveDoc(explicit?: Document | null): Document | undefined {
  return explicit ?? (typeof document !== 'undefined' ? document : undefined);
}

interface CmdDefaultOutcome {
  readonly overlays: ReadonlySet<DefaultOverlay>;
  readonly err?: ModelsErrInfo;
  readonly reload?: Promise<void>;
}
const cmdDefaultOutcomes = new Map<string, CmdDefaultOutcome>();
function recordCmdOutcome(opId: string | undefined, out: CmdDefaultOutcome): void {
  if (!opId) return;
  if (cmdDefaultOutcomes.size >= 16) {
    const first = cmdDefaultOutcomes.keys().next().value;
    if (first !== undefined) cmdDefaultOutcomes.delete(first);
  }
  cmdDefaultOutcomes.set(opId, out);
}

function getModelsOfflineCache(explicit?: ModelsOfflineCacheLike | null): ModelsOfflineCacheLike | null {
  if (explicit !== undefined) return explicit;
  const raw = (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!isRecord(raw)) return null;
  if (typeof raw['getPage'] !== 'function' || typeof raw['putPage'] !== 'function') return null;
  return raw as unknown as ModelsOfflineCacheLike;
}

interface ModelsCacheScope {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly viewer: string;
  readonly dbName: string;
  readonly key: string;
}

interface ModelsScopeResolvers {
  readonly getStoreId?: () => string;
  readonly fallbackStoreId?: () => string | undefined;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
}

function readCachePartition(cache: ModelsOfflineCacheLike | null): {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName: string;
} | null {
  const p = cache?.partition;
  if (!isRecord(p)) return null;
  const instanceId = trimStr(p['instanceId']);
  const principalHash = trimStr(p['principalHash']);
  const storeId = trimStr(p['storeId']);
  if (!instanceId || !principalHash || !storeId) return null;
  return { instanceId, principalHash, storeId, dbName: trimStr(p['dbName']) };
}

function resolveModelsScope(
  client: ImpClient,
  cache: ModelsOfflineCacheLike | null,
  opts?: ModelsScopeResolvers,
): ModelsCacheScope {
  const part = readCachePartition(cache);
  const instanceId = trimStr(opts?.getInstanceId?.()) || trimStr(client.instanceId) || part?.instanceId || 'default';
  const principalHash = trimStr(opts?.getPrincipalHash?.()) || part?.principalHash || 'default';
  const storeId =
    trimStr(opts?.getStoreId?.()) || trimStr(opts?.fallbackStoreId?.()) || part?.storeId || 'default';
  const viewer = trimStr(opts?.getViewerUserName?.());
  const dbName =
    part && part.instanceId === instanceId && part.principalHash === principalHash && part.storeId === storeId
      ? part.dbName
      : '';
  return {
    instanceId,
    principalHash,
    storeId,
    viewer,
    dbName,
    key: `${instanceId}\0${principalHash}\0${storeId}\0${viewer}`,
  };
}

function cacheMatchesScope(
  cache: ModelsOfflineCacheLike | null,
  scope: ModelsCacheScope,
): cache is ModelsOfflineCacheLike {
  if (!cache) return false;
  const part = readCachePartition(cache);
  if (!part) return true;
  return (
    part.instanceId === scope.instanceId &&
    part.principalHash === scope.principalHash &&
    part.storeId === scope.storeId
  );
}

function matchesPurgeTarget(target: PurgeTarget, scope: ModelsCacheScope): boolean {
  if (target === null) return true;
  if (typeof target === 'string') {
    const enc = encodeURIComponent;
    return (
      (scope.dbName !== '' && target === scope.dbName) ||
      target === `imp-ui-v2:${enc(scope.instanceId)}:${enc(scope.principalHash)}:${enc(scope.storeId)}`
    );
  }
  return isRecord(target) && target['instanceId'] === scope.instanceId;
}

function peekQuotaCache(
  cache: ModelsOfflineCacheLike | null,
  scope: ModelsCacheScope,
): { readonly payload: unknown } | null {
  if (!cache || typeof cache.peekPage !== 'function') return null;
  try {
    return cache.peekPage<unknown>(QUOTA_SNAP_KEY, {
      instanceId: scope.instanceId,
      principalHash: scope.principalHash,
      storeId: scope.storeId,
    });
  } catch {
    return null;
  }
}

function wipeOfflineCacheForAuth(cache: ModelsOfflineCacheLike | null): void {
  if (!cache) return;
  try {
    if (typeof cache.handleAuthRequired === 'function') {
      void Promise.resolve(cache.handleAuthRequired()).catch(() => undefined);
    } else if (typeof cache.deletePage === 'function') {
      void Promise.resolve(cache.deletePage(QUOTA_SNAP_KEY)).catch(() => undefined);
    }
  } catch {
    // Best-effort host cache wipe; local in-memory state is already cleared.
  }
}

function withStoreQuery(path: string, extra: Readonly<Record<string, string>>, storeId?: string): string {
  const sp = new URLSearchParams(extra);
  const sid = storeId?.trim() ?? '';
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

interface InFlightGetEntry {
  readonly scope: ModelsCacheScope;
  readonly ac: AbortController;
  readonly promise: Promise<Record<string, unknown>>;
  waiters: number;
  detached: boolean;
}

interface ModelsL1Entry {
  readonly scope: ModelsCacheScope;
  readonly gen: number;
  readonly ver: number | null;
  readonly data: Record<string, unknown>;
  readonly atMs: number;
  cacheRef: ModelsOfflineCacheLike | null;
  persistedInOc: boolean;
}

interface RegisteredModelsSource {
  readonly optDefault: DefaultOverlay;
  getScope(): ModelsCacheScope;
  isActive(): boolean;
  onPurge(): void;
  onAuthWipe(wipedCaches: Set<ModelsOfflineCacheLike>): void;
  reloadFromHost(): Promise<void>;
}

interface ClientModelsStore {
  readonly inFlight: Map<string, InFlightGetEntry>;
  readonly l1: Map<string, ModelsL1Entry>;
  readonly scopeGen: Map<string, number>;
  readonly storeGen: Map<string, number>;
  readonly sources: Set<RegisteredModelsSource>;
  unsubPurge: (() => void) | null;
  purgeBc: BroadcastChannel | null;
}

const clientModelsStores = new WeakMap<ImpClient, ClientModelsStore>();

function getClientModelsStore(client: ImpClient): ClientModelsStore {
  let st = clientModelsStores.get(client);
  if (!st) {
    st = {
      inFlight: new Map(),
      l1: new Map(),
      scopeGen: new Map(),
      storeGen: new Map(),
      sources: new Set(),
      unsubPurge: null,
      purgeBc: null,
    };
    clientModelsStores.set(client, st);
  }
  return st;
}

function getScopeGen(st: ClientModelsStore, scope: ModelsCacheScope): number {
  return (st.scopeGen.get(scope.key) ?? 0) + (st.storeGen.get(scope.storeId) ?? 0);
}

function bumpScopeGen(st: ClientModelsStore, scopeKey: string): void {
  st.scopeGen.set(scopeKey, (st.scopeGen.get(scopeKey) ?? 0) + 1);
}

function hasActiveSource(st: ClientModelsStore, scopeKey?: string, exclude?: RegisteredModelsSource): boolean {
  for (const s of st.sources) {
    if (s === exclude || !s.isActive()) continue;
    if (scopeKey === undefined || s.getScope().key === scopeKey) return true;
  }
  return false;
}

function dropStoreEntries(
  st: ClientModelsStore,
  match: (scope: ModelsCacheScope) => boolean,
  abortInFlight: boolean,
  abortReason?: unknown,
): void {
  for (const [k, e] of [...st.l1]) {
    if (match(e.scope)) st.l1.delete(k);
  }
  for (const [k, e] of [...st.inFlight]) {
    if (!match(e.scope)) continue;
    e.detached = true;
    st.inFlight.delete(k);
    if (abortInFlight || e.waiters === 0) e.ac.abort(abortReason);
  }
}

function bumpAndDrop(
  st: ClientModelsStore,
  match: (scope: ModelsCacheScope) => boolean,
  abortInFlight: boolean,
  seedKey?: string,
  abortReason?: unknown,
): void {
  const bumped = new Set<string>(seedKey !== undefined ? [seedKey] : []);
  for (const e of st.l1.values()) if (match(e.scope)) bumped.add(e.scope.key);
  for (const e of st.inFlight.values()) if (match(e.scope)) bumped.add(e.scope.key);
  for (const s of st.sources) {
    const sc = s.getScope();
    if (match(sc)) bumped.add(sc.key);
  }
  for (const k of bumped) bumpScopeGen(st, k);
  dropStoreEntries(st, match, abortInFlight, abortReason);
}

function syncPurgeSub(st: ClientModelsStore): void {
  const needed = st.inFlight.size > 0 || st.l1.size > 0 || hasActiveSource(st);
  if (needed) {
    if (!st.unsubPurge) {
      const applyPurge = (target: PurgeTarget): void => {
        const match = (sc: ModelsCacheScope): boolean => matchesPurgeTarget(target, sc);
        bumpAndDrop(st, match, true);
        for (const s of [...st.sources]) {
          if (match(s.getScope())) s.onPurge();
        }
        syncPurgeSub(st);
      };
      st.unsubPurge = onCrossTabPurge(applyPurge);
      try {
        if (typeof BroadcastChannel === 'function') {
          const bc = new BroadcastChannel(CACHE_PURGE_CHANNEL);
          (bc as { unref?(): void }).unref?.();
          bc.onmessage = (ev: MessageEvent) => {
            const d: unknown = ev.data;
            if (!isRecord(d)) return;
            const db = trimStr(d['dbName']);
            const iid = trimStr(d['instanceId']);
            if (db) applyPurge(db);
            else if (iid) applyPurge({ instanceId: iid });
          };
          st.purgeBc = bc;
        }
      } catch {
        st.purgeBc = null;
      }
    }
    return;
  }
  if (st.unsubPurge) {
    const off = st.unsubPurge;
    st.unsubPurge = null;
    off();
  }
  if (st.purgeBc) {
    const bc = st.purgeBc;
    st.purgeBc = null;
    try { bc.close(); } catch { /* ignore */ }
  }
}

function invalidateClientModelsCache(
  client: ImpClient,
  filter: { readonly scopeKey?: string; readonly storeId?: string },
): void {
  const st = getClientModelsStore(client);
  if (filter.scopeKey !== undefined) bumpScopeGen(st, filter.scopeKey);
  else if (filter.storeId !== undefined) {
    st.storeGen.set(filter.storeId, (st.storeGen.get(filter.storeId) ?? 0) + 1);
  }
  dropStoreEntries(
    st,
    (sc) =>
      (filter.scopeKey === undefined || sc.key === filter.scopeKey) &&
      (filter.storeId === undefined || sc.storeId === filter.storeId),
    false,
  );
  syncPurgeSub(st);
}

function wipeClientScopeIfUnused(
  client: ImpClient,
  scopeKey: string,
  exclude?: RegisteredModelsSource,
): void {
  const st = clientModelsStores.get(client);
  if (!st || hasActiveSource(st, scopeKey, exclude)) return;
  bumpScopeGen(st, scopeKey);
  dropStoreEntries(st, (sc) => sc.key === scopeKey, false);
  syncPurgeSub(st);
}

function wipeClientAuth(
  client: ImpClient,
  scope: ModelsCacheScope,
  cache?: ModelsOfflineCacheLike | null,
  reason?: unknown,
): void {
  const st = clientModelsStores.get(client);
  const wipedCaches = new Set<ModelsOfflineCacheLike>();
  if (st) {
    const match = (sc: ModelsCacheScope): boolean =>
      sc.instanceId === scope.instanceId &&
      sc.principalHash === scope.principalHash &&
      (!scope.viewer || sc.viewer === scope.viewer);
    bumpAndDrop(st, match, true, scope.key, reason);
    for (const s of [...st.sources]) {
      if (match(s.getScope())) s.onAuthWipe(wipedCaches);
    }
    syncPurgeSub(st);
  }
  if (cache && !wipedCaches.has(cache) && cacheMatchesScope(cache, scope)) {
    wipedCaches.add(cache);
    wipeOfflineCacheForAuth(cache);
  }
}

function readModelsL1(
  st: ClientModelsStore,
  scope: ModelsCacheScope,
  url: string,
  cache: ModelsOfflineCacheLike | null,
  requireFresh: boolean,
  ver: number | null,
): ModelsL1Entry | null {
  const mapKey = `${scope.key}\0${url}`;
  const entry = st.l1.get(mapKey);
  if (!entry) return null;
  if (entry.gen !== getScopeGen(st, scope)) {
    st.l1.delete(mapKey);
    return null;
  }
  if (
    entry.persistedInOc &&
    entry.cacheRef !== null &&
    (entry.cacheRef !== cache || (typeof cache.peekPage === 'function' && peekQuotaCache(cache, scope) === null))
  ) {
    st.l1.delete(mapKey);
    return null;
  }
  if (requireFresh) {
    if (entry.ver !== ver || Date.now() - entry.atMs > MODELS_L1_FRESH_MS) return null;
  }
  return entry;
}

function writeModelsL1(
  st: ClientModelsStore,
  scope: ModelsCacheScope,
  url: string,
  gen: number,
  ver: number | null,
  data: Record<string, unknown>,
): ModelsL1Entry | null {
  if (data['warming'] === true || gen !== getScopeGen(st, scope)) return null;
  const entry: ModelsL1Entry = {
    scope,
    gen,
    ver,
    data,
    atMs: Date.now(),
    cacheRef: null,
    persistedInOc: false,
  };
  st.l1.set(`${scope.key}\0${url}`, entry);
  syncPurgeSub(st);
  return entry;
}

function singleFlightGet(
  client: ImpClient,
  scope: ModelsCacheScope,
  url: string,
  label: string,
  opts?: {
    readonly signal?: AbortSignal;
    readonly bypassInFlight?: boolean;
    readonly cache?: ModelsOfflineCacheLike | null;
  },
): Promise<Record<string, unknown>> {
  const callerSig = opts?.signal;
  if (callerSig?.aborted) return Promise.reject(makeAbortError());
  const st = getClientModelsStore(client);
  const mapKey = `${scope.key}\0${url}`;
  let entry = st.inFlight.get(mapKey);
  if (opts?.bypassInFlight && entry) {
    entry.detached = true;
    st.inFlight.delete(mapKey);
    entry = undefined;
  }
  if (!entry || entry.detached || entry.ac.signal.aborted) {
    const ac = new AbortController();
    let created!: InFlightGetEntry;
    const promise = fetchJsonChecked(client, url, { cache: 'no-cache', signal: ac.signal }, label).then(
      (data) => {
        if (st.inFlight.get(mapKey) === created) st.inFlight.delete(mapKey);
        syncPurgeSub(st);
        return data;
      },
      (err: unknown) => {
        if (st.inFlight.get(mapKey) === created) st.inFlight.delete(mapKey);
        if (!ac.signal.aborted && isAuthError(err)) {
          wipeClientAuth(client, scope, opts?.cache, err);
        }
        syncPurgeSub(st);
        throw err;
      },
    );
    promise.catch(() => undefined);
    created = { scope, ac, promise, waiters: 0, detached: false };
    entry = created;
    st.inFlight.set(mapKey, entry);
    syncPurgeSub(st);
  }
  const active = entry;
  active.waiters += 1;
  return new Promise<Record<string, unknown>>((resolve, reject) => {
    let done = false;
    const onAbort = (): void => {
      if (done) return;
      done = true;
      callerSig?.removeEventListener('abort', onAbort);
      active.ac.signal.removeEventListener('abort', onAbort);
      active.waiters = Math.max(0, active.waiters - 1);
      if (active.waiters === 0) {
        active.detached = true;
        if (st.inFlight.get(mapKey) === active) st.inFlight.delete(mapKey);
        if (!active.ac.signal.aborted) active.ac.abort();
        syncPurgeSub(st);
      }
      const reason =
        !callerSig?.aborted && active.ac.signal.aborted && isAuthError(active.ac.signal.reason)
          ? active.ac.signal.reason
          : makeAbortError();
      reject(reason);
    };
    callerSig?.addEventListener('abort', onAbort, { once: true });
    active.ac.signal.addEventListener('abort', onAbort, { once: true });
    const finish = (): boolean => {
      if (done) return false;
      done = true;
      callerSig?.removeEventListener('abort', onAbort);
      active.ac.signal.removeEventListener('abort', onAbort);
      active.waiters = Math.max(0, active.waiters - 1);
      return true;
    };
    active.promise.then(
      (data) => { if (finish()) resolve(data); },
      (err: unknown) => { if (finish()) reject(err); },
    );
  });
}

/** Creates an `ImpClient`-backed `QuotaTransport` over `/api/quota/summary`, `/api/models/catalog`, `/api/usage/series`, and `/api/models/refresh`. */
export function createHttpQuotaTransport(opts: HttpQuotaTransportOptions = {}): QuotaTransport {
  const fixedClient = opts.client ?? null;
  const resolveClient = (): ImpClient => fixedClient ?? getDefaultImpClient();
  const resolveCtx = (): { cl: ImpClient; scope: ModelsCacheScope; cache: ModelsOfflineCacheLike | null } => {
    const cl = resolveClient();
    const rawCache = getModelsOfflineCache(opts.offlineCache);
    const scope = resolveModelsScope(cl, rawCache, opts);
    return { cl, scope, cache: cacheMatchesScope(rawCache, scope) ? rawCache : null };
  };
  return {
    async load(window, sig) {
      const { cl, scope, cache } = resolveCtx();
      const summaryUrl = withStoreQuery('/api/quota/summary', { window }, scope.storeId);
      const catalogUrl = withStoreQuery('/api/models/catalog', CATALOG_QUERY, scope.storeId);
      const reqOpts = { cache, ...(sig ? { signal: sig } : {}) };
      const [summary, catalog] = await Promise.all([
        singleFlightGet(cl, scope, summaryUrl, 'GET /api/quota/summary', reqOpts),
        singleFlightGet(cl, scope, catalogUrl, 'GET /api/models/catalog', reqOpts),
      ]);
      const baseRouting = extractRoutingFromRow(opts.getRouting?.());
      const defaultModel =
        trimStr(summary['default_model']) ||
        trimStr(catalog['default_model']) ||
        baseRouting?.defaultModel ||
        null;
      return {
        profiles: recordList(summary['quota_profiles']),
        models: recordList(catalog['models']),
        snapshots: [],
        usage: [],
        routing: {
          ...baseRouting,
          defaultModel,
        },
      };
    },
    async loadBucketHistory(bucketKey, window, sig) {
      const { cl, scope, cache } = resolveCtx();
      const url = withStoreQuery('/api/usage/series', { window, bucket: bucketKey }, scope.storeId);
      const data = await singleFlightGet(cl, scope, url, 'GET /api/usage/series', {
        cache,
        ...(sig ? { signal: sig } : {}),
      });
      return {
        snapshots: recordList(data['quota_snapshots']),
        profiles: recordList(data['quota_profiles']),
      };
    },
    async refresh(sig) {
      const { cl, scope, cache } = resolveCtx();
      const url = withStoreQuery('/api/models/refresh', {}, scope.storeId);
      try {
        await cl.json<unknown>(url, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: '{}',
          ...(sig ? { signal: sig } : {}),
        });
      } catch (err) {
        if (!sig?.aborted && isAuthError(err)) wipeClientAuth(cl, scope, cache);
        throw err;
      }
      invalidateClientModelsCache(cl, { scopeKey: scope.key });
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
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly sync?: ReadonlySignal<ModelsSyncLike>;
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
  readonly isAuthRequired?: () => boolean;
  readonly document?: Document | null;
  readonly reactiveMinIntervalMs?: number;
}

/** Domain-free plugin widget host interface passed by any v2 shell (`ui/core/widgets.ts`). */
export interface ModelsPluginWidgetHost {
  readonly signal: AbortSignal;
  readonly document?: Document;
  readonly client?: ImpClient;
  readonly state?: { readonly sync?: ReadonlySignal<ModelsSyncLike> };
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly quotaVersion?: ReadonlySignal<number>;
  readonly catalogVersion?: ReadonlySignal<number>;
  readonly getStoreId?: () => string;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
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
  readonly optDefault: DefaultOverlay;
  readonly historyLoading?: ReadonlySignal<boolean>;
  readonly historyError?: ReadonlySignal<string>;
  setRefreshError(message: string): void;
  recompute(): QuotaSnapshot;
  reloadNow?(): Promise<void>;
  onAuthRequired?(): void;
  ensureBucketHistory?(bucketKey: string, window: QuotaWindowId, slotsOnly?: boolean): Promise<void>;
  ensureSlotsHistory?(window: QuotaWindowId, force?: boolean): Promise<void>;
}

function isSyncAuthRequired(sync: unknown): boolean {
  return isRecord(sync) && (sync['authRequired'] === true || sync['phase'] === 'paused_auth');
}

function isModelsSyncOffline(sync: unknown): boolean {
  if (!isRecord(sync)) return false;
  const phase = sync['phase'];
  return phase === 'offline' || phase === 'reconnecting' || isSyncAuthRequired(sync);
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
  readonly historyRollups: Signal<readonly Record<string, unknown>[]>;
  readonly historyLoading: Signal<boolean>;
  readonly historyError: Signal<string>;
  readonly defaultModel: Signal<string | null>;
  readonly optDefault: DefaultOverlay;
  readonly hasLoaded: Signal<boolean>;
  readonly loading: Signal<boolean>;
  readonly fetchError: Signal<string>;
  reload(opts?: { readonly window?: QuotaWindowId; readonly includeCatalog?: boolean }): Promise<void>;
  onReconnect(): void;
  observeSync(sync: unknown, triggerLoad?: boolean): void;
  handleAuthRequired(): void;
  syncScopeAndLoad(): void;
  waitReady(signal?: AbortSignal): Promise<void>;
  ensureBucketHistory(bucketKey: string, window: QuotaWindowId, slotsOnly?: boolean): Promise<void>;
  ensureSlotsHistory(window: QuotaWindowId, force?: boolean): Promise<void>;
  isActive(): boolean;
  retain(): () => void;
}

interface ActiveFeedLoad {
  readonly scopeKey: string;
  readonly win: QuotaWindowId;
  readonly qVer: number;
  readonly cVer: number;
  readonly gen: number;
  readonly wantSummary: boolean;
  readonly wantCatalog: boolean;
  readonly force: boolean;
  readonly bypassed: boolean;
  readonly offline: boolean;
  readonly promise: Promise<void>;
}

function createHttpQuotaFeedSource(opts: {
  readonly client: ImpClient;
  readonly getStoreId?: () => string;
  readonly getInstanceId?: () => string;
  readonly getPrincipalHash?: () => string;
  readonly getViewerUserName?: () => string;
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly sync?: ReadonlySignal<ModelsSyncLike>;
  readonly quotaVersion?: ReadonlySignal<number>;
  readonly catalogVersion?: ReadonlySignal<number>;
  readonly initialWindow?: QuotaWindowId;
  readonly signal?: AbortSignal;
  readonly isOffline?: () => boolean;
  readonly isAuthRequired?: () => boolean;
  readonly document?: Document | null;
  readonly reactiveMinIntervalMs?: number;
}): HttpQuotaFeedSource {
  const st = getClientModelsStore(opts.client);
  const winSig = signal<QuotaWindowId>(opts.initialWindow ?? DEFAULT_QUOTA_WINDOW);
  const bucketsSig = signal<readonly Record<string, unknown>[]>([]);
  const modelsSig = signal<readonly Record<string, unknown>[]>([]);
  const historySamplesSig = signal<readonly Record<string, unknown>[]>([]);
  const historyBucketsSig = signal<readonly Record<string, unknown>[]>([]);
  const historyRollupsSig = signal<readonly Record<string, unknown>[]>([]);
  const historyLoadingSig = signal<boolean>(false);
  const historyErrorSig = signal<string>('');
  const defaultModelSig = signal<string | null>(null);
  const optDefault = createDefaultOverlay();
  const hasLoadedSig = signal<boolean>(false);
  const loadingSig = signal<boolean>(true);
  const fetchErrorSig = signal<string>('');

  const SLOTS_HISTORY_KEY = '\0slots';
  const historyByBucket = new Map<
    string,
    {
      readonly key: string;
      readonly samples: readonly Record<string, unknown>[];
      readonly bucketRows: readonly Record<string, unknown>[];
      readonly rollups: readonly Record<string, unknown>[];
    }
  >();
  const historyInFlight = new Map<string, Promise<void>>();
  let seriesTail: Promise<void> | null = null;
  let slotsHistoryActive: { readonly key: string; readonly promise: Promise<void> } | null = null;
  let slotsHistoryPending: { readonly win: QuotaWindowId; readonly force: boolean } | null = null;
  let slotsHistoryFailedKey = '';
  const enqueueSeries = (fn: () => Promise<void>): Promise<void> => {
    const prev = seriesTail;
    const next = prev ? prev.then(fn, fn) : fn();
    const settled = next.then(() => undefined, () => undefined);
    seriesTail = settled;
    void settled.then(() => {
      if (seriesTail === settled) seriesTail = null;
    });
    return next;
  };
  const visDoc = opts.document !== undefined
    ? opts.document
    : (typeof document !== 'undefined' ? document : null);
  const minIntervalMs = Math.max(0, opts.reactiveMinIntervalMs ?? QUOTA_REACTIVE_MIN_INTERVAL_MS);
  const debounceMs = Math.min(MODELS_QUOTA_EVENT_DEBOUNCE_MS, minIntervalMs);
  const isDocHidden = (): boolean => visDoc?.visibilityState === 'hidden';
  let observedStoreId = trimStr(opts.sync?.peek()?.storeId);
  let observedAuth = isSyncAuthRequired(opts.sync?.peek());
  let observedOffline = isModelsSyncOffline(opts.sync?.peek());
  const scopeResolvers: ModelsScopeResolvers = {
    ...(opts.getStoreId ? { getStoreId: opts.getStoreId } : {}),
    fallbackStoreId: () => trimStr(opts.sync?.peek()?.storeId) || observedStoreId || undefined,
    ...(opts.getInstanceId ? { getInstanceId: opts.getInstanceId } : {}),
    ...(opts.getPrincipalHash ? { getPrincipalHash: opts.getPrincipalHash } : {}),
    ...(opts.getViewerUserName ? { getViewerUserName: opts.getViewerUserName } : {}),
  };
  const readCtx = (): {
    rawCache: ModelsOfflineCacheLike | null;
    scope: ModelsCacheScope;
    cache: ModelsOfflineCacheLike | null;
  } => {
    const rawCache = getModelsOfflineCache(opts.offlineCache);
    const scope = resolveModelsScope(opts.client, rawCache, scopeResolvers);
    return { rawCache, scope, cache: cacheMatchesScope(rawCache, scope) ? rawCache : null };
  };

  let lastCacheRef: ModelsOfflineCacheLike | null = getModelsOfflineCache(opts.offlineCache);
  let activeScope: ModelsCacheScope = resolveModelsScope(opts.client, lastCacheRef, scopeResolvers);
  let ocPersistedRef: ModelsOfflineCacheLike | null = null;
  let refCount = 0;
  let disposed = Boolean(opts.signal?.aborted);
  let authWiped = false;
  let epoch = 0;
  let lifeAc: AbortController | null = null;
  let stopWatch: (() => void) | null = null;
  let loadSeq = 0;
  let loadAc: AbortController | null = null;
  let historyAc: AbortController | null = null;
  let inFlight: ActiveFeedLoad | null = null;
  let hasLoadedSummary = false;
  let hasLoadedCatalog = false;
  let lastSummaryDefault = '';
  let lastCatalogDefault = '';
  let lastCatalogVersion = -1;
  let lastQuotaVersion = -1;
  let lastSummaryGen = -1;
  let lastCatalogGen = -1;
  let lastSummaryKey = '';
  let lastLoadStartedAt = 0;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;
  let debounceStartedAt = 0;
  let pendingForce = false;
  let pendingCatalog = false;
  let pendingReactive = false;
  let hiddenDirty = false;
  let trailing: { force: boolean; includeCatalog: boolean } | null = null;
  let trailingResolvers: Array<() => void> = [];

  const isAuthReq = (): boolean =>
    Boolean(opts.isAuthRequired?.()) || observedAuth || isSyncAuthRequired(opts.sync?.peek());
  const isOffline = (): boolean =>
    Boolean(opts.isOffline?.()) ||
    isAuthReq() ||
    isModelsSyncOffline(opts.sync?.peek()) ||
    (!opts.isOffline && !opts.sync && observedOffline);
  const qL1Ver = (v: number): number | null => (opts.quotaVersion ? v : null);
  const cL1Ver = (v: number): number | null => (opts.catalogVersion ? v : null);

  const flushTrailingResolvers = (): void => {
    if (trailingResolvers.length === 0) return;
    const list = trailingResolvers;
    trailingResolvers = [];
    for (const r of list) r();
  };

  const clearDebounce = (): void => {
    if (debounceTimer !== null) {
      clearTimeout(debounceTimer);
      debounceTimer = null;
    }
    debounceStartedAt = 0;
    pendingForce = false;
    pendingCatalog = false;
    pendingReactive = false;
  };

  const rebuildHistorySignals = (): void => {
    const samples: Record<string, unknown>[] = [];
    const seenSamples = new Set<string>();
    const bucketsByKey = new Map<string, Record<string, unknown>>();
    const rollupsBySlot = new Map<string, Record<string, unknown>>();
    const ordered = [
      ...(historyByBucket.has(SLOTS_HISTORY_KEY) ? [historyByBucket.get(SLOTS_HISTORY_KEY)!] : []),
      ...[...historyByBucket.entries()].filter(([k]) => k !== SLOTS_HISTORY_KEY).map(([, v]) => v),
    ];
    for (const entry of ordered) {
      for (const s of entry.samples) {
        const bk = trimStr(s['bucket_key']);
        const cid = trimStr(s['constraint_id']);
        const ts = typeof s['ts_ms'] === 'number' ? String(s['ts_ms']) : '';
        const sid = trimStr(s['id']);
        const pk = bk && ts ? `${bk}\0${cid}\0${ts}` : sid ? `id\0${sid}` : '';
        if (pk) {
          if (seenSamples.has(pk)) continue;
          seenSamples.add(pk);
        }
        samples.push(s);
      }
      for (const b of entry.bucketRows) {
        const k = trimStr(b['bucket_key']);
        if (!k) continue;
        const prev = bucketsByKey.get(k);
        bucketsByKey.set(k, prev ? mergeBucketHistoryDetails(prev, b) : b);
      }
      for (const sr of entry.rollups) {
        const sid = trimStr(sr['slot_id']);
        if (sid) rollupsBySlot.set(sid, sr);
      }
    }
    batch(() => {
      historySamplesSig.value = samples;
      historyBucketsSig.value = [...bucketsByKey.values()];
      historyRollupsSig.value = [...rollupsBySlot.values()];
    });
  };

  const wipeLocal = (nextLoading: boolean, nextError: string): void => {
    epoch += 1;
    loadSeq += 1;
    clearDebounce();
    trailing = null;
    flushTrailingResolvers();
    const prevLoad = loadAc;
    loadAc = null;
    inFlight = null;
    prevLoad?.abort();
    const prevHist = historyAc;
    historyAc = null;
    historyInFlight.clear();
    seriesTail = null;
    slotsHistoryActive = null;
    slotsHistoryPending = null;
    slotsHistoryFailedKey = '';
    prevHist?.abort();
    historyByBucket.clear();
    ocPersistedRef = null;
    hasLoadedSummary = false;
    hasLoadedCatalog = false;
    lastSummaryDefault = '';
    lastCatalogDefault = '';
    lastCatalogVersion = -1;
    lastQuotaVersion = -1;
    lastSummaryGen = -1;
    lastCatalogGen = -1;
    lastSummaryKey = '';
    lastLoadStartedAt = 0;
    hiddenDirty = false;
    batch(() => {
      if (bucketsSig.peek().length > 0) bucketsSig.value = [];
      if (modelsSig.peek().length > 0) modelsSig.value = [];
      if (historySamplesSig.peek().length > 0) historySamplesSig.value = [];
      if (historyBucketsSig.peek().length > 0) historyBucketsSig.value = [];
      if (historyRollupsSig.peek().length > 0) historyRollupsSig.value = [];
      historyLoadingSig.value = false;
      historyErrorSig.value = '';
      defaultModelSig.value = null;
      optDefault.clear();
      hasLoadedSig.value = false;
      loadingSig.value = nextLoading;
      fetchErrorSig.value = nextError;
    });
  };

  const applyCachedPayload = (payload: unknown, scope: ModelsCacheScope): boolean => {
    if (!isRecord(payload)) return false;
    if (typeof payload['store_id'] === 'string' && payload['store_id'].trim() !== scope.storeId) return false;
    if (typeof payload['instance_id'] === 'string' && payload['instance_id'].trim() !== scope.instanceId) return false;
    if (typeof payload['principal_hash'] === 'string' && payload['principal_hash'].trim() !== scope.principalHash) {
      return false;
    }
    if (typeof payload['viewer'] === 'string' && payload['viewer'].trim() !== scope.viewer) return false;
    const cBuckets = recordList(payload['quota_profiles']);
    const cModels = recordList(payload['models']);
    if (cBuckets.length === 0 && cModels.length === 0) return false;
    const cDefault = trimStr(payload['default_model']) || null;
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

  const syncScope = (checkOcDrop: boolean): boolean => {
    const { rawCache, scope, cache } = readCtx();
    const prevScope = activeScope;
    const scopeChanged = scope.key !== prevScope.key;
    const cacheSwapped = lastCacheRef !== null && rawCache !== lastCacheRef;
    const ocDropped =
      checkOcDrop &&
      ocPersistedRef !== null &&
      (ocPersistedRef !== cache || (typeof cache.peekPage === 'function' && peekQuotaCache(cache, scope) === null));
    activeScope = scope;
    lastCacheRef = rawCache;
    if (scopeChanged || cacheSwapped || ocDropped) {
      wipeLocal(!isAuthReq(), isAuthReq() ? AUTH_REQUIRED_ERROR : '');
      if (scopeChanged || cacheSwapped) {
        wipeClientScopeIfUnused(opts.client, prevScope.key, regSource);
      }
      if (ocDropped && !scopeChanged) {
        invalidateClientModelsCache(opts.client, { scopeKey: scope.key });
      }
      return true;
    }
    return false;
  };

  const hydrateSync = (win: QuotaWindowId): boolean => {
    if (disposed || isAuthReq() || hasLoadedSig.peek()) return false;
    const { scope, cache } = readCtx();
    const summaryUrl = withStoreQuery('/api/quota/summary', { window: win }, scope.storeId);
    const catalogUrl = withStoreQuery('/api/models/catalog', CATALOG_QUERY, scope.storeId);
    const sumL1 = readModelsL1(st, scope, summaryUrl, cache, false, null);
    const catL1 = readModelsL1(st, scope, catalogUrl, cache, false, null);
    const applyL1 = (): boolean => {
      if (!sumL1 && !catL1) return false;
      const lBuckets = sumL1 ? recordList(sumL1.data['quota_profiles']) : [];
      const lModels = catL1 ? recordList(catL1.data['models']) : [];
      if (lBuckets.length === 0 && lModels.length === 0) return false;
      const lDefault = trimStr(sumL1?.data['default_model']) || trimStr(catL1?.data['default_model']) || null;
      if (sumL1?.persistedInOc && sumL1.cacheRef === cache) ocPersistedRef = cache;
      batch(() => {
        bucketsSig.value = lBuckets;
        modelsSig.value = lModels;
        defaultModelSig.value = lDefault;
        hasLoadedSig.value = true;
        loadingSig.value = false;
        fetchErrorSig.value = '';
      });
      return true;
    };
    if (sumL1 && catL1 && applyL1()) return true;
    const hit = peekQuotaCache(cache, scope);
    if (hit && applyCachedPayload(hit.payload, scope)) {
      ocPersistedRef = cache;
      return true;
    }
    return applyL1();
  };

  const handleAuthRequired = (): void => {
    const { scope, cache } = readCtx();
    if (authWiped && !hasLoadedSig.peek() && !inFlight && !optDefault.model.peek() && fetchErrorSig.peek() === AUTH_REQUIRED_ERROR) {
      return;
    }
    wipeClientAuth(opts.client, scope, cache);
    if (!authWiped) {
      authWiped = true;
      wipeLocal(false, AUTH_REQUIRED_ERROR);
    }
  };

  const flushScheduled = (): void => {
    debounceTimer = null;
    debounceStartedAt = 0;
    if (disposed || refCount === 0 || isAuthReq()) {
      pendingForce = false;
      pendingCatalog = false;
      pendingReactive = false;
      flushTrailingResolvers();
      return;
    }
    if (isDocHidden()) {
      hiddenDirty = true;
      pendingReactive = false;
      return;
    }
    const win = winSig.peek();
    if (
      inFlight &&
      !inFlight.offline &&
      inFlight.scopeKey === activeScope.key &&
      inFlight.win === win &&
      loadAc &&
      !loadAc.signal.aborted
    ) {
      pendingReactive = true;
      return;
    }
    const force = pendingForce;
    const includeCatalog = pendingCatalog;
    pendingForce = false;
    pendingCatalog = false;
    pendingReactive = false;
    hiddenDirty = false;
    void runLoad({ window: win, force, includeCatalog });
  };

  const scheduleRefresh = (req?: {
    readonly force?: boolean;
    readonly includeCatalog?: boolean;
    readonly immediate?: boolean;
  }): void => {
    if (disposed || refCount === 0 || isAuthReq()) return;
    if (req?.force) pendingForce = true;
    if (req?.includeCatalog) pendingCatalog = true;
    const win = winSig.peek();
    const qVer = opts.quotaVersion?.peek() ?? 0;
    const cVer = opts.catalogVersion?.peek() ?? 0;
    const curGen = getScopeGen(st, activeScope);
    const upToDate =
      !pendingForce &&
      !pendingCatalog &&
      hasLoadedSummary &&
      hasLoadedCatalog &&
      lastSummaryKey === `${activeScope.key}\0${win}` &&
      qVer === lastQuotaVersion &&
      cVer === lastCatalogVersion &&
      curGen === lastSummaryGen &&
      curGen === lastCatalogGen;
    if (upToDate) {
      clearDebounce();
      return;
    }
    if (isDocHidden()) {
      if (debounceTimer !== null) {
        clearTimeout(debounceTimer);
        debounceTimer = null;
      }
      debounceStartedAt = 0;
      pendingReactive = false;
      hiddenDirty = true;
      return;
    }
    const nowMs = Date.now();
    if (debounceStartedAt === 0) debounceStartedAt = nowMs;
    const debDelay = req?.immediate
      ? 0
      : Math.min(debounceMs, Math.max(0, MODELS_QUOTA_EVENT_MAX_WAIT_MS - (nowMs - debounceStartedAt)));
    const minWait =
      minIntervalMs > 0 && lastLoadStartedAt > 0
        ? Math.max(0, minIntervalMs - (nowMs - lastLoadStartedAt))
        : 0;
    const delay = Math.max(debDelay, minWait);
    if (debounceTimer !== null) clearTimeout(debounceTimer);
    if (delay === 0 && req?.immediate) {
      flushScheduled();
      return;
    }
    debounceTimer = setTimeout(flushScheduled, delay);
  };

  const runLoad = (req?: {
    readonly window?: QuotaWindowId;
    readonly includeCatalog?: boolean;
    readonly force?: boolean;
    readonly bypassInFlight?: boolean;
  }): Promise<void> => {
    if (disposed) return Promise.resolve();
    if (isAuthReq()) {
      handleAuthRequired();
      return Promise.resolve();
    }
    authWiped = false;
    syncScope(true);
    const { scope, cache } = readCtx();
    const win = req?.window ?? winSig.peek();
    const force = req?.force === true;
    const bypassInFlight = req?.bypassInFlight === true;
    if (bypassInFlight) {
      const preGen = getScopeGen(st, scope);
      const preQ = opts.quotaVersion?.peek() ?? 0;
      const preC = opts.catalogVersion?.peek() ?? 0;
      const preWantCat =
        req?.includeCatalog === true || !hasLoadedCatalog || preC !== lastCatalogVersion || preGen !== lastCatalogGen;
      if (
        inFlight &&
        !inFlight.offline &&
        inFlight.bypassed &&
        inFlight.scopeKey === scope.key &&
        inFlight.win === win &&
        inFlight.gen === preGen &&
        inFlight.wantSummary &&
        inFlight.qVer >= preQ &&
        (!preWantCat || (inFlight.wantCatalog && inFlight.cVer >= preC)) &&
        loadAc &&
        !loadAc.signal.aborted
      ) {
        return inFlight.promise;
      }
      clearDebounce();
      trailing = null;
      const prev = loadAc;
      loadAc = null;
      inFlight = null;
      prev?.abort();
      invalidateClientModelsCache(opts.client, { scopeKey: scope.key });
    }
    if (!hasLoadedSig.peek() && !bypassInFlight) hydrateSync(win);

    const qVer = opts.quotaVersion?.peek() ?? 0;
    const cVer = opts.catalogVersion?.peek() ?? 0;
    const curGen = getScopeGen(st, scope);
    const summaryKey = `${scope.key}\0${win}`;
    const wantSummary =
      force || !hasLoadedSummary || summaryKey !== lastSummaryKey || qVer !== lastQuotaVersion || curGen !== lastSummaryGen;
    const wantCatalog =
      req?.includeCatalog === true || !hasLoadedCatalog || cVer !== lastCatalogVersion || curGen !== lastCatalogGen;
    if (!wantSummary && !wantCatalog) {
      if (loadingSig.peek()) loadingSig.value = false;
      return Promise.resolve();
    }

    const offlineNow = isOffline();
    if (
      !bypassInFlight &&
      inFlight &&
      inFlight.offline === offlineNow &&
      inFlight.scopeKey === scope.key &&
      inFlight.win === win &&
      loadAc &&
      !loadAc.signal.aborted
    ) {
      const covers =
        inFlight.gen === curGen &&
        (!force || inFlight.force) &&
        (!wantSummary || (inFlight.wantSummary && inFlight.qVer >= qVer)) &&
        (!wantCatalog || (inFlight.wantCatalog && inFlight.cVer >= cVer));
      if (covers) return inFlight.promise;
      trailing = {
        force: Boolean(trailing?.force) || force,
        includeCatalog: Boolean(trailing?.includeCatalog) || req?.includeCatalog === true,
      };
      return new Promise<void>((resolve) => { trailingResolvers.push(resolve); });
    }

    const joinedOlderCatalog =
      !bypassInFlight &&
      !offlineNow &&
      inFlight !== null &&
      !inFlight.offline &&
      inFlight.scopeKey === scope.key &&
      inFlight.gen === curGen &&
      inFlight.wantCatalog &&
      inFlight.cVer < cVer &&
      wantCatalog;
    const effCVer = joinedOlderCatalog ? inFlight!.cVer : cVer;
    if (joinedOlderCatalog) {
      trailing = { force: Boolean(trailing?.force), includeCatalog: true };
    }

    const myEpoch = epoch;
    const startedOptGen = optDefault.gen();
    const seq = ++loadSeq;
    const prevAc = loadAc;
    const ac = new AbortController();
    loadAc = ac;
    const parentSig = lifeAc?.signal ?? opts.signal;
    const onParentAbort = (): void => ac.abort();
    parentSig?.addEventListener('abort', onParentAbort, { once: true });

    if (!hasLoadedSig.peek()) loadingSig.value = true;
    const isStale = (): boolean => disposed || myEpoch !== epoch || seq !== loadSeq || ac.signal.aborted || isAuthReq();

    const applyCachedAsync = (): Promise<boolean> => {
      if (!cache || hasLoadedSig.peek() || bypassInFlight) return Promise.resolve(false);
      let rawP: Promise<{ readonly payload: unknown } | null>;
      try {
        rawP = Promise.resolve(cache.getPage<unknown>(QUOTA_SNAP_KEY));
      } catch {
        return Promise.resolve(false);
      }
      return rawP
        .catch(() => null)
        .then((hit) => {
          if (isStale() || hasLoadedSig.peek() || !hit) return false;
          if (!applyCachedPayload(hit.payload, scope)) return false;
          if (peekQuotaCache(cache, scope) !== null) ocPersistedRef = cache;
          return true;
        });
    };

    const summaryUrl = withStoreQuery('/api/quota/summary', { window: win }, scope.storeId);
    const catalogUrl = withStoreQuery('/api/models/catalog', CATALOG_QUERY, scope.storeId);
    const cachedPromise = applyCachedAsync();
    let summaryP: Promise<Record<string, unknown> | null> = Promise.resolve(null);
    let catalogP: Promise<Record<string, unknown> | null> = Promise.resolve(null);
    let summaryFromL1: ModelsL1Entry | null = null;
    let catalogFromL1: ModelsL1Entry | null = null;
    if (!offlineNow) {
      const reqOpts = { signal: ac.signal, bypassInFlight, cache };
      if (wantSummary) {
        summaryFromL1 = force ? null : readModelsL1(st, scope, summaryUrl, cache, true, qL1Ver(qVer));
        summaryP = summaryFromL1
          ? Promise.resolve(summaryFromL1.data)
          : singleFlightGet(opts.client, scope, summaryUrl, 'GET /api/quota/summary', reqOpts);
      }
      if (wantCatalog) {
        catalogFromL1 = force ? null : readModelsL1(st, scope, catalogUrl, cache, true, cL1Ver(cVer));
        catalogP = catalogFromL1
          ? Promise.resolve(catalogFromL1.data)
          : singleFlightGet(opts.client, scope, catalogUrl, 'GET /api/models/catalog', reqOpts);
      }
      if ((wantSummary && !summaryFromL1) || (wantCatalog && !catalogFromL1)) {
        lastLoadStartedAt = Date.now();
      }
    }
    // Join shared single-flight GETs (e.g. catalog across a window switch) before aborting the prior load.
    prevAc?.abort();

    const promise = (async () => {
      try {
        if (offlineNow) {
          await cachedPromise;
          if (isStale()) return;
          if (!hasLoadedSig.peek()) {
            batch(() => {
              loadingSig.value = false;
              fetchErrorSig.value = OFFLINE_QUOTA_ERROR;
            });
          } else {
            loadingSig.value = false;
          }
          return;
        }
        const [summary, catalog] = await Promise.all([summaryP, catalogP]);
        if (isStale()) return;
        const nextBuckets = summary ? recordList(summary['quota_profiles']) : bucketsSig.peek();
        const nextModels = catalog ? recordList(catalog['models']) : modelsSig.peek();
        if (summary) lastSummaryDefault = trimStr(summary['default_model']);
        if (catalog) lastCatalogDefault = trimStr(catalog['default_model']);
        const nextDefault = lastSummaryDefault || lastCatalogDefault || null;
        const clearHist = Boolean(summary) && (qVer !== lastQuotaVersion || force) && historyByBucket.size > 0;
        if (clearHist) {
          const keptSlots = historyByBucket.get(SLOTS_HISTORY_KEY);
          historyByBucket.clear();
          if (keptSlots) historyByBucket.set(SLOTS_HISTORY_KEY, keptSlots);
        }
        if (summary) {
          hasLoadedSummary = true;
          lastSummaryKey = summaryKey;
          lastQuotaVersion = qVer;
          lastSummaryGen = curGen;
        }
        if (catalog) {
          hasLoadedCatalog = true;
          lastCatalogVersion = effCVer;
          lastCatalogGen = curGen;
        }
        const sumL1 =
          summary && refCount > 0 && !opts.signal?.aborted
            ? (summaryFromL1 ?? writeModelsL1(st, scope, summaryUrl, curGen, qL1Ver(qVer), summary))
            : null;
        const catL1 =
          catalog && refCount > 0 && !opts.signal?.aborted
            ? (catalogFromL1 ?? writeModelsL1(st, scope, catalogUrl, curGen, cL1Ver(effCVer), catalog))
            : null;
        const loadedFresh = (summary !== null && !summaryFromL1) || (catalog !== null && !catalogFromL1);
        batch(() => {
          if (clearHist) rebuildHistorySignals();
          if (summary) bucketsSig.value = nextBuckets;
          if (catalog) modelsSig.value = nextModels;
          defaultModelSig.value = nextDefault;
          if (loadedFresh) optDefault.prune(startedOptGen);
          hasLoadedSig.value = true;
          loadingSig.value = false;
          fetchErrorSig.value = '';
        });
        const notWarming = summary?.['warming'] !== true && catalog?.['warming'] !== true;
        if (
          cache &&
          refCount > 0 &&
          !opts.signal?.aborted &&
          curGen === getScopeGen(st, scope) &&
          notWarming &&
          loadedFresh
        ) {
          if (nextBuckets.length > 0 || nextModels.length > 0) {
            try {
              void Promise.resolve(
                cache.putPage({
                  key: QUOTA_SNAP_KEY,
                  scopeKey: 'snap',
                  kind: 'snap',
                  payload: {
                    store_id: scope.storeId,
                    instance_id: scope.instanceId,
                    principal_hash: scope.principalHash,
                    viewer: scope.viewer,
                    window: win,
                    quota_profiles: nextBuckets,
                    models: nextModels,
                    default_model: nextDefault,
                  },
                }),
              )
                .then((ok) => {
                  if (!ok || disposed || myEpoch !== epoch) return;
                  if (peekQuotaCache(cache, scope) === null) return;
                  ocPersistedRef = cache;
                  if (sumL1) { sumL1.cacheRef = cache; sumL1.persistedInOc = true; }
                  if (catL1) { catL1.cacheRef = cache; catL1.persistedInOc = true; }
                })
                .catch(() => undefined);
            } catch {
              // Ignore synchronous host cache write failure.
            }
          } else if (hasLoadedSummary && hasLoadedCatalog && typeof cache.deletePage === 'function') {
            ocPersistedRef = null;
            try {
              void Promise.resolve(cache.deletePage(QUOTA_SNAP_KEY)).catch(() => undefined);
            } catch {
              // Ignore synchronous host cache delete failure.
            }
          }
        }
      } catch (err) {
        if (isAuthError(err) && !disposed && myEpoch === epoch) {
          handleAuthRequired();
          return;
        }
        if (!isStale()) {
          const hit = await cachedPromise;
          if (isStale() || hit) return;
          const off = isOffline();
          batch(() => {
            loadingSig.value = false;
            if (!(off && hasLoadedSig.peek())) {
              fetchErrorSig.value = errMsgOf(err);
            }
          });
        }
      } finally {
        parentSig?.removeEventListener('abort', onParentAbort);
        if (seq === loadSeq) {
          inFlight = null;
          loadAc = null;
          if (trailing && !disposed && myEpoch === epoch && refCount > 0 && !isAuthReq()) {
            const tr = trailing;
            trailing = null;
            const waiters = trailingResolvers;
            trailingResolvers = [];
            void runLoad({ window: winSig.peek(), force: tr.force, includeCatalog: tr.includeCatalog }).finally(() => {
              for (const r of waiters) r();
            });
          } else {
            flushTrailingResolvers();
            if (pendingReactive && !disposed && myEpoch === epoch && refCount > 0 && !isAuthReq()) {
              pendingReactive = false;
              scheduleRefresh({ immediate: true });
            }
          }
        }
      }
    })();
    inFlight = {
      scopeKey: scope.key,
      win,
      qVer,
      cVer: effCVer,
      gen: curGen,
      wantSummary,
      wantCatalog,
      force,
      bypassed: bypassInFlight,
      offline: offlineNow,
      promise,
    };
    return promise;
  };

  const ensureBucketHistory = (bucketKey: string, win: QuotaWindowId, slotsOnly = false): Promise<void> => {
    const clean = bucketKey.trim();
    if (!clean || disposed || isOffline()) return Promise.resolve();
    syncScopeAndLoad();
    if (disposed || isOffline()) return Promise.resolve();
    const { scope, cache } = readCtx();
    const qVer = opts.quotaVersion?.peek() ?? 0;
    const curGen = getScopeGen(st, scope);
    const cacheKey = `${scope.key}\0${curGen}\0${clean}\0${win}\0${qVer}\0${slotsOnly ? 1 : 0}`;
    if (historyByBucket.get(clean)?.key === cacheKey) return Promise.resolve();
    const existing = historyInFlight.get(cacheKey);
    if (existing) return existing;
    if (!historyAc || historyAc.signal.aborted) historyAc = new AbortController();
    const hSig = historyAc.signal;
    const myEpoch = epoch;
    const url = withStoreQuery(
      '/api/usage/series',
      { window: win, bucket: clean, ...(slotsOnly ? { slots_only: '1' } : {}) },
      scope.storeId,
    );
    const job = enqueueSeries(() => {
      if (disposed || hSig.aborted || myEpoch !== epoch || isOffline() || isAuthReq()) {
        return Promise.resolve();
      }
      return singleFlightGet(opts.client, scope, url, 'GET /api/usage/series', { signal: hSig, cache })
        .then((data) => {
          if (disposed || hSig.aborted || myEpoch !== epoch || isAuthReq()) return;
          if (getScopeGen(st, scope) !== curGen) return;
          historyByBucket.set(clean, {
            key: cacheKey,
            samples: recordList(data['quota_snapshots']),
            bucketRows: recordList(data['quota_profiles']),
            rollups: recordList(data['slot_rollups']),
          });
          rebuildHistorySignals();
        })
        .catch((err: unknown) => {
          if (!disposed && myEpoch === epoch && isAuthError(err)) handleAuthRequired();
          // Non-fatal otherwise: drawer still renders without trend chart if history endpoint fails.
        });
    }).finally(() => {
      if (historyInFlight.get(cacheKey) === job) historyInFlight.delete(cacheKey);
    });
    historyInFlight.set(cacheKey, job);
    return job;
  };

  const ensureSlotsHistory = (win: QuotaWindowId, force = false): Promise<void> => {
    if (disposed || isOffline()) return Promise.resolve();
    syncScopeAndLoad();
    if (disposed || isOffline()) return Promise.resolve();
    const histWin: QuotaWindowId = win === '7d' ? '7d' : '24h';
    const { scope, cache } = readCtx();
    const qVer = opts.quotaVersion?.peek() ?? 0;
    let slotStamp = 0;
    for (const b of bucketsSig.peek()) {
      const u = b['updated_ms'];
      if (typeof u === 'number' && u > slotStamp) slotStamp = u;
    }
    const myEpoch = epoch;
    // Key on epoch (bumped by every scope/viewer/auth/purge wipeLocal) + qVer + slotStamp so
    // default-model switches and 409 reloads do not re-fetch unchanged slot history.
    const mkKey = (w: QuotaWindowId): string => `${scope.key}\0${myEpoch}\0slots\0${w}\0${qVer}\0${slotStamp}`;
    const cacheKey = mkKey(histWin);
    if (!force) {
      const curKey = historyByBucket.get(SLOTS_HISTORY_KEY)?.key;
      if (curKey === cacheKey || (histWin === '24h' && curKey === mkKey('7d'))) return Promise.resolve();
      if (slotsHistoryFailedKey === cacheKey) return Promise.resolve();
    }
    if (slotsHistoryActive) {
      if (slotsHistoryActive.key !== cacheKey) slotsHistoryPending = { win, force };
      return slotsHistoryActive.promise;
    }
    if (!historyAc || historyAc.signal.aborted) historyAc = new AbortController();
    const hSig = historyAc.signal;
    slotsHistoryFailedKey = '';
    const url = withStoreQuery('/api/usage/series', { window: histWin, slots_only: '1' }, scope.storeId);
    const job = enqueueSeries(() => {
      if (disposed || hSig.aborted || myEpoch !== epoch || isAuthReq() || isOffline()) {
        if (!disposed && myEpoch === epoch) historyLoadingSig.value = false;
        return Promise.resolve();
      }
      return singleFlightGet(opts.client, scope, url, 'GET /api/usage/series', { signal: hSig, cache })
        .then((data) => {
          if (disposed || hSig.aborted || myEpoch !== epoch || isAuthReq()) return;
          if (activeScope.key !== scope.key) {
            historyLoadingSig.value = false;
            return;
          }
          historyByBucket.set(SLOTS_HISTORY_KEY, {
            key: cacheKey,
            samples: recordList(data['quota_snapshots']),
            bucketRows: recordList(data['quota_profiles']),
            rollups: recordList(data['slot_rollups']),
          });
          batch(() => {
            historyLoadingSig.value = false;
            historyErrorSig.value = '';
            rebuildHistorySignals();
          });
        })
        .catch((err: unknown) => {
          if (disposed || hSig.aborted || myEpoch !== epoch) return;
          if (isAuthError(err)) {
            handleAuthRequired();
            return;
          }
          slotsHistoryFailedKey = cacheKey;
          batch(() => {
            historyLoadingSig.value = false;
            historyErrorSig.value = errMsgOf(err);
          });
        });
    }).finally(() => {
      if (slotsHistoryActive?.promise !== job) return;
      slotsHistoryActive = null;
      const next = slotsHistoryPending;
      slotsHistoryPending = null;
      if (next && !disposed && myEpoch === epoch && refCount > 0 && !isOffline()) {
        void ensureSlotsHistory(next.win, next.force);
      }
    });
    slotsHistoryActive = { key: cacheKey, promise: job };
    batch(() => {
      historyLoadingSig.value = true;
      historyErrorSig.value = '';
    });
    return job;
  };

  const syncScopeAndLoad = (): void => {
    if (disposed || refCount === 0) return;
    if (isAuthReq()) {
      handleAuthRequired();
      return;
    }
    if (syncScope(false)) {
      const win = winSig.peek();
      if (!hasLoadedSig.peek()) hydrateSync(win);
      void runLoad({ window: win });
    }
  };

  const observeSync = (sync: unknown, triggerLoad = true): void => {
    if (!isRecord(sync)) return;
    const sid = trimStr(sync['storeId']);
    if (sid) observedStoreId = sid;
    const wasAuth = observedAuth;
    observedAuth = isSyncAuthRequired(sync);
    observedOffline = isModelsSyncOffline(sync);
    if (observedAuth) {
      handleAuthRequired();
      return;
    }
    if (wasAuth) authWiped = false;
    if (triggerLoad) syncScopeAndLoad();
    else syncScope(false);
  };

  const onReconnect = (): void => {
    if (disposed || refCount === 0 || isAuthReq()) return;
    authWiped = false;
    if (syncScope(true) || !hasLoadedSig.peek()) {
      void runLoad({ window: winSig.peek(), includeCatalog: true });
      return;
    }
    scheduleRefresh({ force: true, includeCatalog: true });
  };

  const regSource: RegisteredModelsSource = {
    optDefault,
    getScope: () => activeScope,
    isActive: () => refCount > 0 && !disposed,
    onPurge: () => {
      const keepAuthErr = fetchErrorSig.peek() === AUTH_REQUIRED_ERROR ? AUTH_REQUIRED_ERROR : '';
      wipeLocal(false, keepAuthErr);
    },
    onAuthWipe: (wipedCaches) => {
      authWiped = true;
      const { scope, cache } = readCtx();
      wipeLocal(false, AUTH_REQUIRED_ERROR);
      if (cache && !wipedCaches.has(cache) && cacheMatchesScope(cache, scope)) {
        wipedCaches.add(cache);
        wipeOfflineCacheForAuth(cache);
      }
    },
    reloadFromHost: () => {
      if (disposed || refCount === 0 || isAuthReq()) return Promise.resolve();
      hiddenDirty = false;
      clearDebounce();
      return runLoad({ window: winSig.peek(), includeCatalog: true, force: true });
    },
  };

  if (!disposed) {
    opts.signal?.addEventListener(
      'abort',
      () => {
        disposed = true;
        stopWatch?.();
        stopWatch = null;
        lifeAc?.abort();
        lifeAc = null;
        const prevKey = activeScope.key;
        wipeLocal(false, '');
        st.sources.delete(regSource);
        wipeClientScopeIfUnused(opts.client, prevKey, regSource);
        syncPurgeSub(st);
      },
      { once: true },
    );
  }

  const hostAuthSig = opts.sync ? computed(() => isSyncAuthRequired(opts.sync!.value)) : null;
  const hostStoreSig = opts.sync ? computed(() => trimStr(opts.sync!.value?.storeId)) : null;

  const retain = (): (() => void) => {
    if (disposed) return () => {};
    refCount += 1;
    if (refCount === 1) {
      st.sources.add(regSource);
      lifeAc = new AbortController();
      syncPurgeSub(st);
      if (visDoc && typeof visDoc.addEventListener === 'function') {
        visDoc.addEventListener(
          'visibilitychange',
          () => {
            if (!hiddenDirty || isDocHidden() || disposed || refCount <= 0 || lifeAc?.signal.aborted) return;
            hiddenDirty = false;
            scheduleRefresh({ immediate: true });
          },
          { signal: lifeAc.signal },
        );
      }
      let prevWin = winSig.peek();
      let prevQVer = opts.quotaVersion?.peek() ?? 0;
      let prevCVer = opts.catalogVersion?.peek() ?? 0;
      let prevHostAuth = hostAuthSig?.peek() ?? false;
      let initialized = false;
      stopWatch = effect(() => {
        const win = winSig.value;
        const qVer = opts.quotaVersion?.value ?? 0;
        const cVer = opts.catalogVersion?.value ?? 0;
        const hAuth = hostAuthSig?.value ?? false;
        const hStore = hostStoreSig?.value ?? '';
        untrack(() => {
          if (hStore) observedStoreId = hStore;
          const wasHostAuth = prevHostAuth;
          prevHostAuth = hAuth;
          const winChanged = win !== prevWin;
          const verChanged = qVer !== prevQVer || cVer !== prevCVer;
          prevWin = win;
          prevQVer = qVer;
          prevCVer = cVer;
          if (hAuth || isAuthReq()) {
            initialized = true;
            handleAuthRequired();
            return;
          }
          const scopeChanged = syncScope(!initialized);
          if (!initialized || scopeChanged || winChanged || wasHostAuth) {
            initialized = true;
            if (!hasLoadedSig.peek()) hydrateSync(win);
            clearDebounce();
            void runLoad({ window: win });
            return;
          }
          if (verChanged) scheduleRefresh();
        });
      });
    } else if (isAuthReq()) {
      handleAuthRequired();
    } else if (syncScope(true) || (!hasLoadedSummary && !inFlight && !authWiped)) {
      const win = winSig.peek();
      if (!hasLoadedSig.peek()) hydrateSync(win);
      void runLoad({ window: win });
    }
    let released = false;
    return () => {
      if (released) return;
      released = true;
      refCount = Math.max(0, refCount - 1);
      if (refCount === 0) {
        stopWatch?.();
        stopWatch = null;
        lifeAc?.abort();
        lifeAc = null;
        const prevKey = activeScope.key;
        wipeLocal(true, '');
        st.sources.delete(regSource);
        wipeClientScopeIfUnused(opts.client, prevKey, regSource);
        syncPurgeSub(st);
      }
    };
  };

  const waitReady = (sig?: AbortSignal): Promise<void> => {
    if (disposed || hasLoadedSig.peek() || sig?.aborted) return Promise.resolve();
    const p = inFlight?.promise ?? runLoad({ window: winSig.peek() });
    if (!sig) return p;
    return new Promise<void>((resolve) => {
      const onAbort = (): void => resolve();
      sig.addEventListener('abort', onAbort, { once: true });
      void p.finally(() => {
        sig.removeEventListener('abort', onAbort);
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
    historyRollups: historyRollupsSig,
    historyLoading: historyLoadingSig,
    historyError: historyErrorSig,
    defaultModel: defaultModelSig,
    optDefault,
    hasLoaded: hasLoadedSig,
    loading: loadingSig,
    fetchError: fetchErrorSig,
    reload: (r) => {
      hiddenDirty = false;
      return runLoad({ ...r, force: true, bypassInFlight: true });
    },
    onReconnect,
    observeSync,
    handleAuthRequired,
    syncScopeAndLoad,
    waitReady,
    ensureBucketHistory,
    ensureSlotsHistory,
    isActive: () => refCount > 0 && !disposed,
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
    'series24h',
    'series_24h',
    'slot_telemetry',
    'guardrail_bounds',
  ] as const) {
    if (key in hMeta && hMeta[key] !== undefined) nextMeta[key] = hMeta[key];
  }
  if (isRecord(hMeta['windows'])) {
    nextMeta['windows'] = {
      ...hMeta['windows'],
      ...(isRecord(sMeta['windows']) ? sMeta['windows'] : {}),
    };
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

function slotRollupHistoryRow(sr: Readonly<Record<string, unknown>>): Record<string, unknown> {
  const meta: Record<string, unknown> = {};
  if (isRecord(sr['guardrail_bounds'])) meta['guardrail_bounds'] = sr['guardrail_bounds'];
  if (isRecord(sr['slot_telemetry'])) meta['slot_telemetry'] = sr['slot_telemetry'];
  if (Array.isArray(sr['source_links']) && sr['source_links'].length > 0) meta['source_links'] = sr['source_links'];
  return { meta };
}

function bucketSlotId(row: Readonly<Record<string, unknown>>): string {
  const meta = isRecord(row['meta']) ? row['meta'] : null;
  const gr = meta && isRecord(meta['guardrail']) ? meta['guardrail'] : null;
  const explicit =
    (meta ? trimStr(meta['slot_id']) || trimStr(meta['slotId']) : '') ||
    (gr ? trimStr(gr['slotId']) || trimStr(gr['slot_id']) : '');
  if (explicit) return explicit;
  const bk = trimStr(row['bucket_key']);
  return bk.startsWith('slot:') ? bk.slice(5) : '';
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
    readonly optDefault?: DefaultOverlay;
    readonly syncHttpWindow?: boolean;
    readonly isHidden?: () => boolean;
  },
): StateFeed {
  const normInitial = normalizeWindowId(opts.initialWindow);
  const http = opts.httpSource ?? null;
  const optDefault = http?.optDefault ?? opts.optDefault ?? createDefaultOverlay();
  const syncHttpWin = opts.syncHttpWindow !== false;
  if (http) {
    http.observeSync(state.sync?.peek(), false);
    if (syncHttpWin && opts.initialWindow && http.window.peek() !== normInitial) {
      http.window.value = normInitial;
    }
  }
  const releaseHttp = http && !lifeSignal.aborted ? http.retain() : null;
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
  // HTTP mode reads enriched quota/catalog/series endpoints and skips the 2000-row Store usage_events read.
  const qUsage = http ? () => null : safeQueryTable(state, 'usage_events', lifeSignal, newestTs);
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
      if (!lifeSignal.aborted && !opts.isHidden?.()) tickSig.value += 1;
    }, opts.tickMs);
    lifeSignal.addEventListener('abort', () => clearInterval(timer), { once: true });
  }

  // Track only `sync.phase` (not `lastSeq` or outbox counts) so unrelated Store events such as
  // `models.refresh` and `quota.refresh.started` do not recompute snapshots or churn Quota DOM.
  const syncPhaseSig = computed(() => state.sync?.value?.phase);
  const syncAuthSig = computed(() => isSyncAuthRequired(state.sync?.value));
  const syncStoreSig = computed(() => trimStr(state.sync?.value?.storeId));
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
      const authReq = syncAuthSig.value;
      untrack(() => {
        if (authReq) {
          http.observeSync(state.sync?.peek(), false);
          http.handleAuthRequired();
        } else {
          http.syncScopeAndLoad();
        }
      });
      const summaryBuckets = http.buckets.value;
      const histBuckets = http.historyBuckets.value;
      const histRollups = http.historyRollups.value;
      const rollupsBySlot = new Map<string, Readonly<Record<string, unknown>>>();
      for (const sr of histRollups) {
        const sid = trimStr(sr['slot_id']);
        if (sid) rollupsBySlot.set(sid, sr);
      }
      const matchedRollups = new Set<string>();
      if (histBuckets.length > 0 || rollupsBySlot.size > 0) {
        const byKey = new Map<string, Readonly<Record<string, unknown>>>();
        for (const hb of histBuckets) {
          const k = typeof hb['bucket_key'] === 'string' ? hb['bucket_key'] : '';
          if (k) byKey.set(k, hb);
        }
        buckets = summaryBuckets.map((sb) => {
          const k = typeof sb['bucket_key'] === 'string' ? sb['bucket_key'] : '';
          const hb = k ? byKey.get(k) : undefined;
          let out: Readonly<Record<string, unknown>> = hb ? mergeBucketHistoryDetails(sb, hb) : sb;
          if (rollupsBySlot.size > 0) {
            const sid = bucketSlotId(out);
            const sr = sid ? rollupsBySlot.get(sid) : undefined;
            if (sr) {
              matchedRollups.add(sid);
              out = mergeBucketHistoryDetails(out, slotRollupHistoryRow(sr));
            }
          }
          return out;
        });
      } else {
        buckets = summaryBuckets;
      }
      const rawModels = http.models.value;
      if (rollupsBySlot.size > matchedRollups.size) {
        const attached = new Set<string>(matchedRollups);
        models = rawModels.map((m) => {
          const mm = isRecord(m['meta']) ? m['meta'] : null;
          const sid = mm ? trimStr(mm['slot_id']) || trimStr(mm['slot_family']) : '';
          if (!sid || attached.has(sid)) return m;
          const sr = rollupsBySlot.get(sid);
          if (!sr) return m;
          attached.add(sid);
          return mergeBucketHistoryDetails(m, slotRollupHistoryRow(sr));
        });
      } else {
        models = rawModels;
      }
      samples = http.historySamples.value;
      usage = [];
      const hasRows = buckets.length > 0 || models.length > 0;
      const syncPhase = syncPhaseSig.value;
      const isOff = syncPhase === 'offline' || syncPhase === 'reconnecting';
      isLoading = http.loading.value && !http.hasLoaded.value && !isOff && !authReq;
      const httpErr = http.fetchError.value;
      if (!isLoading) {
        if (!hasRows && (syncPhase === 'offline' || authReq)) {
          syncErr = authReq ? AUTH_REQUIRED_ERROR : OFFLINE_QUOTA_ERROR;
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
            ? AUTH_REQUIRED_ERROR
            : syncPhase === 'offline'
              ? OFFLINE_QUOTA_ERROR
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
    const optModel = optDefault.model.value;
    const effDefault = optModel ?? baseRouting?.defaultModel ?? httpDefault;
    const routing: RoutingContext | undefined =
      baseRouting || effDefault
        ? {
            fallbacks: baseRouting?.fallbacks ?? [],
            disabledProviders: baseRouting?.disabledProviders ?? [],
            ...baseRouting,
            defaultModel: effDefault,
          }
        : undefined;

    const next = evaluateQuotaRisk(
      {
        profiles: buckets,
        models: stripDefaultFlag(models, optModel),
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
    let prevOff = offlineSig.peek();
    let prevSid = syncStoreSig.peek();
    let prevAuth = syncAuthSig.peek();
    const stopReconnect = effect(() => {
      const auth = syncAuthSig.value;
      const sid = syncStoreSig.value;
      const off = offlineSig.value;
      const wasOff = prevOff, wasSid = prevSid, wasAuth = prevAuth;
      prevOff = off;
      prevSid = sid;
      prevAuth = auth;
      untrack(() => {
        if (auth || sid !== wasSid) optDefault.clear();
        if (!http) return;
        if (auth) {
          http.observeSync(state.sync?.peek(), false);
          http.handleAuthRequired();
          return;
        }
        if (wasAuth || sid !== wasSid || off !== wasOff) {
          http.observeSync(state.sync?.peek(), wasAuth || sid !== wasSid);
        }
        if (wasOff && !off) http.onReconnect();
      });
    });
    const stop = effect(() => {
      compute();
    });
    lifeSignal.addEventListener('abort', () => { stop(); stopReconnect(); }, { once: true });
  }

  return {
    snapshot: snapSig,
    loading: loadingSig,
    error: errorSig,
    offline: offlineSig,
    window: winSig,
    optDefault,
    setRefreshError,
    recompute: compute,
    ...(http
      ? {
          historyLoading: http.historyLoading,
          historyError: http.historyError,
          reloadNow: () => http.reload({ window: syncHttpWin ? winSig.peek() : http.window.peek(), includeCatalog: true }),
          onAuthRequired: () => http.handleAuthRequired(),
          ensureBucketHistory: (bucketKey: string, window: QuotaWindowId, slotsOnly?: boolean) =>
            http.ensureBucketHistory(bucketKey, window, slotsOnly),
          ensureSlotsHistory: (window: QuotaWindowId, force?: boolean) =>
            http.ensureSlotsHistory(window, force),
        }
      : {}),
  };
}

export interface ChromeQuotaTopHeadline {
  readonly pct: number | null;
  readonly window: string;
  readonly health: string;
}

function readChromeQuotaTop(
  summary: ChromeSummarySnapshot | null | undefined,
): ChromeQuotaTopHeadline | null {
  const raw = summary?.extras?.['quota_top'];
  if (!isRecord(raw) || typeof raw['health'] !== 'string') return null;
  const rawPct = raw['pct'];
  const pct =
    typeof rawPct === 'number' && Number.isFinite(rawPct)
      ? Math.max(0, Math.min(100, rawPct))
      : null;
  const window = typeof raw['window'] === 'string' ? raw['window'].trim() : '';
  return { pct, window, health: raw['health'] };
}

/**
 * Projects a lightweight `QuotaSnapshot` directly from `chrome_summary` `quota_top`
 * (`{ pct, window, health }`, where `pct` is cap-proximity/used percentage in `[0, 100]`) so
 * `models.quota_pill` renders with 0 cold `/api/quota/summary` or `/api/models/catalog` GETs.
 */
export function buildChromeSummaryQuotaSnapshot(
  quotaTop: ChromeQuotaTopHeadline | null | undefined,
  nowMs: number,
  extra?: {
    readonly models?: readonly Readonly<Record<string, unknown>>[];
    readonly routing?: RoutingContext;
    readonly previous?: QuotaHysteresisMap;
  },
): QuotaSnapshot {
  const profiles: Record<string, unknown>[] = [];
  if (quotaTop) {
    const h = quotaTop.health;
    const win = quotaTop.window || undefined;
    if (h === 'unmetered') {
      profiles.push({
        bucket_key: 'chrome:top',
        provider: 'quota',
        display_name: 'Quota',
        sharing_scope: 'per_user',
        updated_ms: nowMs,
        constraints: [{ kind: 'unmetered' }],
      });
    } else {
      const blocked = h === 'blocked';
      const stale = h === 'stale';
      const staleAfterMs = 900_000;
      const obsMs = stale ? Math.max(1, nowMs - staleAfterMs - 60_000) : nowMs;
      const rem = quotaTop.pct !== null ? Math.max(0, Math.min(100, 100 - quotaTop.pct)) : null;
      profiles.push({
        bucket_key: 'chrome:top',
        provider: 'quota',
        display_name: 'Quota',
        sharing_scope: 'per_user',
        stale_after_ms: staleAfterMs,
        updated_ms: obsMs,
        ...(win ? { window_label: win } : {}),
        ...(blocked ? { blocked_until_ms: nowMs + 60_000 } : {}),
        ...(rem !== null ? { remaining_pct: rem } : {}),
        ...(h === 'warn' && rem === null ? { errors_429: 1 } : {}),
        constraints: [
          {
            kind: 'rolling_budget',
            ...(win ? { window_label: win } : {}),
            ...(rem !== null ? { remaining_pct: rem, remaining_fraction: rem / 100 } : {}),
            ...(h === 'warn' && rem === null ? { errors_429: 1 } : {}),
            ...(blocked ? { blocked_until_ms: nowMs + 60_000 } : {}),
            observed_at_ms: obsMs,
          },
        ],
      });
    }
  }
  return evaluateQuotaRisk(
    {
      ...(profiles.length > 0 ? { profiles } : {}),
      ...(extra?.models && extra.models.length > 0 ? { models: extra.models } : {}),
      ...(extra?.routing ? { routing: extra.routing } : {}),
    },
    { nowMs, window: '5m', ...(extra?.previous ? { previous: extra.previous } : {}) },
  );
}

interface PassiveChromePillFeed extends StateFeed {
  hydrateOnDemand(signal?: AbortSignal): Promise<void>;
}

function createPassiveChromePillFeed(
  state: UiState,
  lifeSignal: AbortSignal,
  chromeSummary: ReadonlySignal<ChromeSummarySnapshot | null>,
  http: HttpQuotaFeedSource,
  opts: {
    readonly now: () => number;
    readonly getRouting?: () => JsonObject | undefined;
    readonly routingVersion?: ReadonlySignal<number>;
    readonly optDefault: DefaultOverlay;
    readonly document?: Document | null | undefined;
  },
): PassiveChromePillFeed {
  const { optDefault } = opts;
  const winSig = signal<QuotaWindowId>('5m');
  const snapSig = signal<QuotaSnapshot>(evaluateQuotaRisk({}, { nowMs: opts.now(), window: '5m' }));
  const loadingSig = signal<boolean>(false);
  const errorSig = signal<string>('');
  const syncAuthSig = computed(() => isSyncAuthRequired(state.sync?.value));
  const syncStoreSig = computed(() => trimStr(state.sync?.value?.storeId));
  const offlineSig = computed(() => isModelsSyncOffline(state.sync?.value));
  let prev: QuotaHysteresisMap = snapSig.value.hysteresis;
  let refreshErr = '';
  let hasChromePush = false;
  let demandSeq = -1;
  let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
  const clearFallback = (): void => {
    if (fallbackTimer !== null) {
      clearTimeout(fallbackTimer);
      fallbackTimer = null;
    }
  };

  const compute = (): QuotaSnapshot => {
    void opts.routingVersion?.value;
    const auth = syncAuthSig.value;
    const sid = syncStoreSig.value;
    const cs = chromeSummary.value;
    const validCs = !auth && cs && !(sid && cs.storeId && cs.storeId !== sid) ? cs : null;
    if (validCs) {
      hasChromePush = true;
      clearFallback();
    }
    const baseRouting = extractRoutingFromRow(opts.getRouting?.());
    const optModel = optDefault.model.value;
    const effDefault = optModel ?? baseRouting?.defaultModel ?? http.defaultModel.value;
    const routing: RoutingContext | undefined =
      baseRouting || effDefault
        ? {
            fallbacks: baseRouting?.fallbacks ?? [],
            disabledProviders: baseRouting?.disabledProviders ?? [],
            ...baseRouting,
            defaultModel: effDefault,
          }
        : undefined;
    const loaded = !auth && http.hasLoaded.value;
    const models = loaded ? stripDefaultFlag(http.models.value, optModel) : [];
    const useHttpBuckets =
      loaded && (http.isActive() || !validCs || (demandSeq >= 0 && validCs.seq <= demandSeq));
    const nowMs = opts.now();
    const next = useHttpBuckets
      ? evaluateQuotaRisk(
          {
            profiles: http.buckets.value,
            models,
            ...(routing ? { routing } : {}),
          },
          { nowMs, window: '5m', previous: prev },
        )
      : buildChromeSummaryQuotaSnapshot(readChromeQuotaTop(validCs), nowMs, {
          models,
          ...(routing ? { routing } : {}),
          previous: prev,
        });
    prev = next.hysteresis;
    const syncErr = auth ? AUTH_REQUIRED_ERROR : '';
    batch(() => {
      loadingSig.value = false;
      errorSig.value = syncErr || refreshErr;
      snapSig.value = next;
    });
    return next;
  };

  const hydrateOnDemand = async (sig?: AbortSignal): Promise<void> => {
    if (lifeSignal.aborted || sig?.aborted || syncAuthSig.peek() || offlineSig.peek()) return;
    clearFallback();
    http.observeSync(state.sync?.peek(), false);
    const curSeq = chromeSummary.peek()?.seq ?? 0;
    if (!http.hasLoaded.peek()) {
      await http.waitReady(sig);
    } else if (!http.isActive() && curSeq > demandSeq) {
      await http.reload({ window: '5m', includeCatalog: http.models.peek().length === 0 });
    }
    if (!lifeSignal.aborted && !syncAuthSig.peek()) {
      demandSeq = Math.max(demandSeq, chromeSummary.peek()?.seq ?? curSeq);
      compute();
    }
  };

  const armFallback = (): void => {
    if (hasChromePush || lifeSignal.aborted || syncAuthSig.peek() || offlineSig.peek()) return;
    clearFallback();
    fallbackTimer = setTimeout(() => {
      fallbackTimer = null;
      if (
        !lifeSignal.aborted &&
        !hasChromePush &&
        !syncAuthSig.peek() &&
        !offlineSig.peek() &&
        opts.document?.visibilityState !== 'hidden'
      ) {
        void hydrateOnDemand();
      }
    }, 1_500);
  };

  if (!lifeSignal.aborted) {
    http.observeSync(state.sync?.peek(), false);
    let prevSid = syncStoreSig.peek();
    let prevAuth = syncAuthSig.peek();
    const stopScope = effect(() => {
      const auth = syncAuthSig.value;
      const sid = syncStoreSig.value;
      const wasSid = prevSid, wasAuth = prevAuth;
      prevSid = sid;
      prevAuth = auth;
      untrack(() => {
        if (auth || sid !== wasSid) {
          hasChromePush = false;
          demandSeq = -1;
          refreshErr = '';
          clearFallback();
          optDefault.clear();
        }
        if (auth) {
          http.observeSync(state.sync?.peek(), false);
          http.handleAuthRequired();
          return;
        }
        if (wasAuth || sid !== wasSid) {
          http.observeSync(state.sync?.peek(), false);
          armFallback();
        }
      });
    });
    const stop = effect(() => {
      compute();
    });
    if (!hasChromePush) armFallback();
    lifeSignal.addEventListener(
      'abort',
      () => {
        clearFallback();
        stop();
        stopScope();
      },
      { once: true },
    );
  }

  return {
    snapshot: snapSig,
    loading: loadingSig,
    error: errorSig,
    offline: offlineSig,
    window: winSig,
    optDefault,
    setRefreshError: (message: string) => {
      refreshErr = message.trim();
      errorSig.value = (syncAuthSig.peek() ? AUTH_REQUIRED_ERROR : '') || refreshErr;
    },
    recompute: compute,
    reloadNow: async () => {
      clearFallback();
      await http.reload({ window: '5m', includeCatalog: true });
      if (!lifeSignal.aborted && !syncAuthSig.peek()) {
        demandSeq = Math.max(demandSeq, chromeSummary.peek()?.seq ?? 0);
        compute();
      }
    },
    onAuthRequired: () => http.handleAuthRequired(),
    ensureBucketHistory: (bucketKey: string, window: QuotaWindowId) =>
      http.ensureBucketHistory(bucketKey, window),
    hydrateOnDemand,
  };
}

const QUOTA_OWNED_URL_KEYS: readonly string[] = Object.freeze([
  'tab',
  'scope',
  'window',
  'metric',
  'series',
  'slot',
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
  readonly metric?: SlotMetricKey;
  readonly series?: SlotPlotSeriesMode;
  readonly slot?: string;
  readonly replace?: boolean;
}): QuotaNavigateDetail {
  const params: Record<string, string> = { view: 'quota' };
  if (opts.scope) params['tab'] = 'slots';
  if (opts.window && opts.window !== DEFAULT_QUOTA_WINDOW) params['window'] = opts.window;
  if (opts.metric && opts.metric !== DEFAULT_SLOT_PLOT_DIM) params['metric'] = opts.metric;
  if (opts.series && opts.series !== DEFAULT_SLOT_PLOT_SERIES) params['series'] = opts.series;
  if (opts.slot) params['slot'] = opts.slot;
  if (opts.q) params['q'] = opts.q;
  if (opts.focus) params['focus'] = opts.focus;
  if (opts.model) params['model'] = opts.model;
  return {
    url: formatQuotaRoute({
      ...(opts.scope ? { scope: opts.scope } : {}),
      ...(opts.window ? { window: opts.window } : {}),
      ...(opts.metric ? { metric: opts.metric } : {}),
      ...(opts.series ? { series: opts.series } : {}),
      ...(opts.slot ? { slot: opts.slot } : {}),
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
      if (opts.client) {
        const sid = trimStr(opts.getStoreId?.()) || trimStr(ctx.state?.sync?.peek()?.storeId) || 'default';
        invalidateClientModelsCache(opts.client, { storeId: sid });
      }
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
      const msg = errMsgOf(err);
      feed.setRefreshError(msg);
      if (opts?.notify !== false) toast({ message: msg, tone: 'danger', duration: 4000 });
    }
  } finally {
    if (!ctx.signal.aborted) refreshing.value = false;
  }
}

function makeModelsErr(info: ModelsErrInfo): Error {
  if (info.kind === 'offline') return makeOfflineOneWayError();
  return Object.assign(
    new Error(info.message),
    info.code ? { code: info.code } : {},
    info.status ? { status: info.status } : {},
  );
}

function settleDefaultErr(
  toasts: WorkingToastScope | null,
  wt: ReturnType<WorkingToastScope['open']>,
  info: ModelsErrInfo,
): void {
  if (!toasts) return;
  if (info.kind === 'auth') { toasts.clear(); return; }
  if (info.kind === 'abort') { toasts.dismiss(wt); return; }
  const off = info.kind === 'offline', conf = info.kind === 'conflict';
  const desc = off ? 'E_OFFLINE_ONE_WAY' : info.kind === 'taint' ? 'E_TAINT_BLOCKED' : undefined;
  toasts.settle(wt, {
    title: off ? UNAVAILABLE_OFFLINE : info.message,
    ...(desc ? { description: desc } : {}),
    tone: off || conf ? 'warn' : 'danger',
    durationMs: off ? 3500 : conf ? 5000 : 4000,
  });
}

function emitOfflineDefault(toasts: WorkingToastScope | null): never {
  toasts?.emit({ title: UNAVAILABLE_OFFLINE, description: 'E_OFFLINE_ONE_WAY', tone: 'warn', durationMs: 3500 });
  throw makeOfflineOneWayError();
}

interface DefaultChangeEnv {
  readonly ctx: Pick<WidgetContext, 'dispatch' | 'signal'> & { readonly state?: UiState };
  readonly feed: Pick<StateFeed, 'optDefault' | 'recompute' | 'reloadNow' | 'onAuthRequired'>;
  readonly opts: RegisterModelsWidgetsOptions | undefined;
  readonly toasts: WorkingToastScope | null;
  readonly onTaintBlocked?: () => void;
}

function applyDefaultModelChange(
  modelId: string,
  previousModelId: string | null,
  env: DefaultChangeEnv,
  fromUndo = false,
): Promise<void> {
  const { ctx, feed, opts, onTaintBlocked } = env;
  const sig = ctx.signal, id = modelId.trim();
  if (!id || sig.aborted) return Promise.resolve();
  const toasts = opts?.notify !== false ? env.toasts : null;
  if (opts?.isOffline?.() || isModelsSyncOffline(ctx.state?.sync?.peek())) {
    try { emitOfflineDefault(toasts); } catch (e) { return Promise.reject(e); }
  }
  const ov = feed.optDefault;
  const existing = ov.model.peek() === id ? ov.pending.get(id) : undefined;
  if (existing) return existing;

  const ep = ov.epoch();
  const wt = toasts?.open(`${fromUndo ? 'Restoring' : 'Setting'} default model to ${id}…`) ?? null;
  const tok = ov.begin(id, () => toasts?.dismiss(wt));
  const onAbort = (): void => { ov.drop(tok); toasts?.dismiss(wt); };
  sig.addEventListener('abort', onAbort, { once: true });
  const dead = (): boolean => sig.aborted || ov.epoch() !== ep;
  const startReload = (cmdOut?: CmdDefaultOutcome, invalidate = false): Promise<void> | null => {
    if (cmdOut?.reload && cmdOut.overlays.has(ov)) return cmdOut.reload;
    if (invalidate && opts?.client) {
      const sid = trimStr(opts.getStoreId?.()) || trimStr(ctx.state?.sync?.peek()?.storeId) || 'default';
      invalidateClientModelsCache(opts.client, { storeId: sid });
    }
    return feed.reloadNow ? feed.reloadNow() : null;
  };

  let done = false;
  let job: Promise<void> | null = null;
  job = (async (): Promise<void> => {
    let cmdOut: CmdDefaultOutcome | undefined;
    try {
      if (opts?.onSetDefaultModel) {
        await opts.onSetDefaultModel(id, previousModelId);
      } else {
        const res = await ctx.dispatch('models.set_default', { model: id });
        cmdOut = cmdDefaultOutcomes.get(res.clientOpId);
        if (cmdOut) cmdDefaultOutcomes.delete(res.clientOpId);
        if (!res.ok) {
          throw cmdOut?.err
            ? makeModelsErr(cmdOut.err)
            : Object.assign(new Error(res.message || `Could not set default model to ${id}`), res.code ? { code: res.code } : {});
        }
      }
    } catch (err) {
      const info = cmdOut?.err ?? classifyModelsError(err, `Could not set default model to ${id}`);
      if (dead()) {
        ov.drop(tok);
        if (info.kind === 'auth') toasts?.clear();
        else toasts?.dismiss(wt);
        throw err;
      }
      if (info.kind === 'auth') {
        ov.clear();
        toasts?.clear();
        feed.onAuthRequired?.();
        throw err;
      }
      ov.drop(tok);
      if (info.kind === 'taint') onTaintBlocked?.();
      settleDefaultErr(toasts, wt, info);
      if (info.kind === 'conflict') {
        const rel = startReload(cmdOut, true);
        if (rel) void rel.finally(() => { if (!dead()) feed.recompute(); });
        else feed.recompute();
      }
      throw err;
    } finally {
      done = true;
      sig.removeEventListener('abort', onAbort);
      if (job && ov.pending.get(id) === job) ov.pending.delete(id);
    }

    if (dead()) {
      ov.drop(tok);
      toasts?.dismiss(wt);
      return;
    }
    if (feed.reloadNow) {
      ov.commit(tok);
      const rel = startReload(cmdOut, Boolean(opts?.onSetDefaultModel))!;
      void rel.finally(() => {
        ov.drop(tok);
        if (!dead()) feed.recompute();
      });
    } else {
      ov.drop(tok);
      feed.recompute();
    }
    toasts?.settle(wt, fromUndo
      ? { title: `Default model restored to ${id}`, tone: 'ok', durationMs: 2500 }
      : {
          title: `Default model set to ${id}`,
          tone: 'ok',
          durationMs: 5000,
          ...(previousModelId && previousModelId !== id
            ? { undo: () => runDefaultModelChangeSafely(previousModelId, id, env, true) }
            : {}),
        });
  })();
  if (!done) ov.pending.set(id, job);
  return job;
}

function runDefaultModelChangeSafely(
  modelId: string,
  previousModelId: string | null,
  env: DefaultChangeEnv,
  fromUndo = false,
): void {
  void applyDefaultModelChange(modelId, previousModelId, env, fromUndo).catch(() => undefined);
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
    ...(host?.document ? { document: host.document } : {}),
    ...(host?.client ? { client: host.client } : {}),
    ...(host?.state?.sync
      ? {
          sync: host.state.sync,
          isOffline: () => isModelsSyncOffline(host.state!.sync!.peek()),
          isAuthRequired: () => isSyncAuthRequired(host.state!.sync!.peek()),
        }
      : {}),
    ...(host?.offlineCache !== undefined ? { offlineCache: host.offlineCache } : {}),
    ...(host?.quotaVersion ? { quotaVersion: host.quotaVersion } : {}),
    ...(host?.catalogVersion ? { catalogVersion: host.catalogVersion } : {}),
    ...(host?.getStoreId ? { getStoreId: host.getStoreId } : {}),
    ...(host?.getInstanceId ? { getInstanceId: host.getInstanceId } : {}),
    ...(host?.getPrincipalHash ? { getPrincipalHash: host.getPrincipalHash } : {}),
    ...(host?.getViewerUserName ? { getViewerUserName: host.getViewerUserName } : {}),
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
}

export interface ModelsRefreshResult {
  readonly ok: true;
  readonly status: 'updated' | 'partial' | 'no_collector';
  readonly updated: boolean;
  readonly warnings?: readonly string[];
}

export interface ModelsStoreEventDetail {
  readonly kind: string;
  readonly seq: number;
  readonly payload?: JsonObject;
  readonly syncRead?: Promise<void>;
}

export interface ModelsWorkbenchHost {
  readonly client?: ImpClient;
  readonly document?: Document;
  readonly dispatcher?: Pick<Dispatcher, 'undoStack'>;
  readonly state?: { readonly sync: ReadonlySignal<ModelsSyncLike & { readonly storeEpoch?: number }> };
  readonly offlineCache?: ModelsOfflineCacheLike | null;
  readonly getStoreId?: () => string;
  readonly isOffline?: () => boolean;
  readonly navigateView: (view: string, extra?: Readonly<Record<string, string>>) => void;
  readonly persistSetting?: (
    path: string,
    value: unknown,
    opts?: { readonly reset?: boolean },
  ) => Promise<{
    readonly ok: boolean;
    readonly error?: string;
    readonly status?: number;
    readonly code?: string;
    readonly prevModified?: boolean;
    readonly prevValue?: unknown;
  }>;
  readonly hydrateSettings?: () => Promise<unknown>;
  readonly refreshTables?: (tables: readonly string[]) => Promise<void>;
  readonly subscribeStoreEvents?: (
    listener: (ev: ModelsStoreEventDetail) => void,
    signal: AbortSignal,
  ) => () => void;
  readonly registerPlugin: (contribution: {
    readonly plugin: 'models';
    readonly pageHooks: readonly [{
      readonly id: 'quota';
      readonly auxData?: ReadonlySignal<QuotaAuxViewSnapshot | null>;
      readonly parseSlashArgs: (raw: string) => Readonly<Record<string, string>> | null;
      readonly isDetailOpen: (params: Readonly<Record<string, string>>) => boolean;
      readonly onUnwindDetail: (params: Readonly<Record<string, string>>) => Readonly<Record<string, string>> | null;
      readonly onRefresh: () => Promise<void>;
    }];
    readonly commands: readonly CommandSpec[];
    readonly slashAliases: readonly [{
      readonly slash: 'model';
      readonly title: '/model';
      readonly commandId: 'models.set_default';
      readonly description: string;
      readonly icon: 'terminal';
      readonly parseArgs: (raw: string) => Readonly<Record<string, unknown>>;
    }];
  }) => () => void;
}

const MODELS_REFRESH_ACK_MS = 4_000;
const MODELS_REFRESH_TIMEOUT_MS = 180_000;
const MODELS_QUOTA_SYNC_TABLES: readonly string[] = Object.freeze([
  'models',
  'quota_profiles',
  'quota_snapshots',
  'usage_events',
]);

const latestQuotaSnapByDoc = new WeakMap<Document, Signal<QuotaSnapshot | null>>();
function getQuotaAuxSnapSignal(doc: Document): Signal<QuotaSnapshot | null> {
  let s = latestQuotaSnapByDoc.get(doc);
  if (!s) { s = signal<QuotaSnapshot | null>(null); latestQuotaSnapByDoc.set(doc, s); }
  return s;
}

/** Parses `/quota <arg>` into `{ tab }` (`specs/workbench.md` §7.3). */
export function parseQuotaSlashArgs(raw: string): Readonly<Record<string, string>> {
  const arg = raw.trim().toLowerCase();
  if (arg === 'models' || arg === 'all' || arg === 'slots' || arg === 'guardrails' || arg === 'guardrail') {
    return { tab: 'slots' };
  }
  return {};
}

/**
 * Standard Workbench plugin entrypoint wiring `models`'s `quota` page hooks and
 * plugin-owned `models.set_default` (`/model`) + `models.refresh` commands (`specs/workbench.md` §7.3).
 */
export function registerWorkbenchPlugin(wb: ModelsWorkbenchHost): () => void {
  const ac = new AbortController();
  const client = wb.client ?? getDefaultImpClient();
  const doc = resolveDoc(wb.document);
  const toasts = doc ? createWorkingToasts(doc, ac.signal) : null;
  let undoSeq = 0;
  let refreshInflight: Promise<ModelsRefreshResult> | null = null;

  const checkOffline = (): boolean =>
    Boolean(wb.isOffline?.()) || isModelsSyncOffline(wb.state?.sync.peek());
  const resolveWbStoreId = (): string =>
    trimStr(wb.getStoreId?.()) || trimStr(wb.state?.sync.peek().storeId) || 'default';
  const sourcesFor = (sid: string): RegisteredModelsSource[] => {
    const st = clientModelsStores.get(client);
    return st ? [...st.sources].filter((s) => s.isActive() && s.getScope().storeId === sid) : [];
  };
  const reloadSources = (sid: string): Promise<void> =>
    Promise.all(sourcesFor(sid).map((s) => s.reloadFromHost())).then(() => undefined);
  const wipeWbAuth = (sid: string): void => {
    if (doc) getQuotaAuxSnapSignal(doc).value = null;
    const rawCache = getModelsOfflineCache(wb.offlineCache);
    wipeClientAuth(client, resolveModelsScope(client, rawCache, { getStoreId: () => sid }), rawCache);
  };
  const syncTablesForRefresh = (): readonly string[] => {
    const st = clientModelsStores.get(client);
    return st && hasActiveSource(st) ? [] : MODELS_QUOTA_SYNC_TABLES;
  };
  let prevWbSid = resolveWbStoreId();
  const stopWbSync = wb.state?.sync && toasts
    ? effect(() => {
        const s = wb.state!.sync.value;
        if (!s) return;
        const sid = trimStr(wb.getStoreId?.()) || trimStr(s.storeId) || 'default';
        if (isSyncAuthRequired(s) || sid !== prevWbSid) {
          prevWbSid = sid;
          untrack(() => toasts.clear());
        }
      })
    : null;

  const runSetDefault = async (
    model: string,
    reset: boolean,
    notifyToast: boolean,
    fromUndo = false,
    cmdSig?: AbortSignal,
    opId?: string,
  ): Promise<{ readonly model: string; readonly reset: boolean; readonly ok?: boolean }> => {
    const ts = notifyToast ? toasts : null;
    if (checkOffline()) emitOfflineDefault(ts);
    const doReset = reset || model.length === 0;
    const fb = doReset ? 'Could not reset default model' : `Could not set default model to ${model}`;
    const sid = resolveWbStoreId();
    if (!wb.persistSetting) {
      const info = classifyModelsError({ error: 'Settings unavailable.' }, fb);
      if (notifyToast) { settleDefaultErr(ts, null, info); return { model, reset, ok: false }; }
      recordCmdOutcome(opId, { overlays: new Set(), err: info });
      throw makeModelsErr(info);
    }
    const wt = ts?.open(doReset ? 'Resetting default model…' : `${fromUndo ? 'Restoring' : 'Setting'} default model to ${model}…`) ?? null;
    const toks = doReset
      ? []
      : sourcesFor(sid).map((s) => [
          s,
          s.optDefault.begin(model, () => { if (s.isActive()) ts?.dismiss(wt); }),
          s.optDefault.epoch(),
        ] as const);
    const dropAll = (): void => { for (const [s, t] of toks) s.optDefault.drop(t); };
    const onAbort = (): void => { dropAll(); ts?.dismiss(wt); };
    ac.signal.addEventListener('abort', onAbort, { once: true });
    cmdSig?.addEventListener('abort', onAbort, { once: true });
    const dead = (): boolean =>
      ac.signal.aborted || Boolean(cmdSig?.aborted) || isSyncAuthRequired(wb.state?.sync.peek()) ||
      resolveWbStoreId() !== sid || toks.some(([s, , ep]) => s.isActive() && s.optDefault.epoch() !== ep);
    const fail = (raw: unknown): { readonly model: string; readonly reset: boolean; readonly ok: false } => {
      const info = classifyModelsError(raw, fb);
      let reload: Promise<void> | undefined;
      let overlays = new Set<DefaultOverlay>();
      if (dead()) {
        onAbort();
      } else if (info.kind === 'auth') {
        dropAll();
        toasts?.clear();
        wipeWbAuth(sid);
      } else {
        dropAll();
        settleDefaultErr(ts, wt, info);
        if (info.kind === 'conflict') {
          invalidateClientModelsCache(client, { storeId: sid });
          void Promise.resolve(wb.hydrateSettings?.()).catch(() => undefined);
          const srcs = sourcesFor(sid);
          if (srcs.length > 0) {
            overlays = new Set(srcs.map((s) => s.optDefault));
            reload = Promise.all(srcs.map((s) => s.reloadFromHost())).then(() => undefined);
          }
        }
      }
      if (notifyToast) return { model, reset, ok: false };
      recordCmdOutcome(opId, { overlays, err: info, ...(reload ? { reload } : {}) });
      throw makeModelsErr(info);
    };
    let res: Awaited<ReturnType<NonNullable<ModelsWorkbenchHost['persistSetting']>>>;
    try {
      res = await wb.persistSetting('models.default', model, { reset: doReset });
    } catch (err) {
      return fail(err);
    } finally {
      ac.signal.removeEventListener('abort', onAbort);
      cmdSig?.removeEventListener('abort', onAbort);
    }
    if (!res.ok) return fail(res);
    invalidateClientModelsCache(client, { storeId: sid });
    if (dead()) { onAbort(); return { model, reset }; }
    for (const [s, t] of toks) s.optDefault.commit(t);
    const srcs = sourcesFor(sid);
    const overlays = new Set(srcs.map((s) => s.optDefault));
    const reload = srcs.length > 0 ? Promise.all(srcs.map((s) => s.reloadFromHost())).then(() => undefined) : undefined;
    if (reload) void reload.finally(dropAll);
    else dropAll();
    recordCmdOutcome(opId, { overlays, ...(reload ? { reload } : {}) });
    const prevModified = Boolean(res.prevModified);
    const prevValue = typeof res.prevValue === 'string' ? res.prevValue : '';
    const changed = doReset ? prevModified : prevValue !== model;
    const undoModel = prevModified && prevValue ? prevValue : '';
    const undoReset = !undoModel;
    if (!fromUndo && wb.dispatcher && changed) {
      wb.dispatcher.undoStack.push({
        id: `models-default-${++undoSeq}`,
        commandId: 'models.set_default',
        label: doReset ? 'Reset default model' : `Set default model to ${model}`,
        timestamp: Date.now(),
        source: 'omnibox',
        undo: async () => { await runSetDefault(undoModel, undoReset, false, true); },
        redo: async () => { await runSetDefault(model, doReset, false, true); },
      });
    }
    const canUndo = !fromUndo && changed;
    ts?.settle(wt, {
      title: doReset ? 'Default model reset' : `Default model: ${model}`,
      tone: 'ok',
      durationMs: canUndo ? 5000 : 2500,
      ...(canUndo ? { undo: () => { void runSetDefault(undoModel, undoReset, true, true).catch(() => undefined); } } : {}),
    });
    return { model, reset };
  };

  const runModelsRefresh = (): Promise<ModelsRefreshResult> => {
    if (checkOffline()) return Promise.reject(makeOfflineOneWayError());
    if (refreshInflight) return refreshInflight;
    const job = (async (): Promise<ModelsRefreshResult> => {
      type WaitOutcome =
        | { kind: 'updated'; warnings: string[]; syncRead?: Promise<void> }
        | { kind: 'failed'; error: string }
        | { kind: 'no_collector' };
      const buffered: ModelsStoreEventDetail[] = [];
      let requestSeq: number | null = null;
      let sawTaggedAck = false;
      let finishWait: ((o: WaitOutcome) => void) | null = null;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const armTimer = (ms: number, fn: () => void): void => {
        if (timer !== undefined) clearTimeout(timer);
        timer = setTimeout(fn, ms);
      };
      const consume = (ev: ModelsStoreEventDetail): void => {
        if (
          ev.kind !== 'quota.updated' &&
          ev.kind !== 'quota.refresh.started' &&
          ev.kind !== 'quota.refresh.failed'
        ) {
          return;
        }
        if (requestSeq === null) {
          buffered.push(ev);
          return;
        }
        const taggedSeq =
          ev.payload && typeof ev.payload['request_seq'] === 'number' && Number.isFinite(ev.payload['request_seq'])
            ? ev.payload['request_seq']
            : null;
        if (taggedSeq !== null ? taggedSeq < requestSeq : ev.seq <= requestSeq) return;
        if (ev.kind === 'quota.refresh.started') {
          if (taggedSeq !== null) sawTaggedAck = true;
          armTimer(MODELS_REFRESH_TIMEOUT_MS, () =>
            finishWait?.({ kind: 'failed', error: 'Quota refresh timed out; keeping last recorded telemetry.' }),
          );
          return;
        }
        if (sawTaggedAck && taggedSeq === null) return;
        if (ev.kind === 'quota.updated') {
          const rawW = ev.payload?.['warnings'];
          const warnings = Array.isArray(rawW)
            ? rawW.filter((w): w is string => typeof w === 'string' && w.trim().length > 0)
            : [];
          finishWait?.({ kind: 'updated', warnings, ...(ev.syncRead ? { syncRead: ev.syncRead } : {}) });
        } else if (ev.kind === 'quota.refresh.failed') {
          const msg =
            ev.payload && typeof ev.payload['error'] === 'string' && ev.payload['error'].trim()
              ? ev.payload['error'].trim()
              : 'Quota refresh failed; keeping last recorded telemetry.';
          finishWait?.({ kind: 'failed', error: msg });
        }
      };
      const unsub = wb.subscribeStoreEvents?.(consume, ac.signal);
      const storeId = resolveWbStoreId();
      try {
        const json = await client.json<unknown>(withStoreQuery('/api/models/refresh', {}, storeId), {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ force: true }),
          signal: ac.signal,
        });
        invalidateClientModelsCache(client, { storeId });
        const evObj = isRecord(json) && isRecord(json['event']) ? json['event'] : null;
        const seq =
          evObj && typeof evObj['seq'] === 'number' && Number.isFinite(evObj['seq'])
            ? evObj['seq']
            : undefined;
        if (!wb.subscribeStoreEvents || seq === undefined || ac.signal.aborted) {
          await wb.refreshTables?.(syncTablesForRefresh());
          return { ok: true, status: 'updated', updated: true };
        }
        const outcome = await new Promise<WaitOutcome>((resolve) => {
          let settled = false;
          const settle = (val: WaitOutcome): void => {
            if (settled) return;
            settled = true;
            if (timer !== undefined) {
              clearTimeout(timer);
              timer = undefined;
            }
            ac.signal.removeEventListener('abort', onAbort);
            resolve(val);
          };
          const onAbort = (): void => settle({ kind: 'no_collector' });
          ac.signal.addEventListener('abort', onAbort, { once: true });
          finishWait = settle;
          requestSeq = seq;
          armTimer(MODELS_REFRESH_ACK_MS, () => settle({ kind: 'no_collector' }));
          for (const b of buffered.splice(0)) {
            consume(b);
            if (settled) return;
          }
        });
        await (outcome.kind === 'updated' && outcome.syncRead
          ? outcome.syncRead
          : wb.refreshTables?.(syncTablesForRefresh()));
        invalidateClientModelsCache(client, { storeId });
        if (outcome.kind === 'failed') throw new Error(outcome.error);
        if (outcome.kind === 'no_collector') {
          return {
            ok: true,
            status: 'no_collector',
            updated: false,
            warnings: ['No active quota collector responded; showing stored telemetry.'],
          };
        }
        return outcome.warnings.length > 0
          ? { ok: true, status: 'partial', updated: true, warnings: outcome.warnings }
          : { ok: true, status: 'updated', updated: true };
      } catch (err) {
        if (!ac.signal.aborted && isAuthError(err)) wipeWbAuth(storeId);
        throw err;
      } finally {
        if (timer !== undefined) clearTimeout(timer);
        unsub?.();
      }
    })().finally(() => {
      if (refreshInflight === job) refreshInflight = null;
    });
    refreshInflight = job;
    return job;
  };

  const quotaAuxSig = doc ? getQuotaAuxSnapSignal(doc) : null;
  const quotaAuxData = computed<QuotaAuxViewSnapshot>(() =>
    buildQuotaAuxSnapshot(quotaAuxSig ? quotaAuxSig.value : null, {
      offline: Boolean(wb.isOffline?.()) || isModelsSyncOffline(wb.state?.sync.value),
    }),
  );

  const unregister = wb.registerPlugin({
    plugin: 'models',
    pageHooks: [
      {
        id: 'quota',
        auxData: quotaAuxData,
        parseSlashArgs: parseQuotaSlashArgs,
        isDetailOpen: (p) => p['view'] === 'quota' && Boolean((p['focus'] ?? '') || (p['pool'] ?? '')),
        onUnwindDetail: (p) => (
          (p['focus'] || p['pool'] || p['model'])
            ? { focus: '', pool: '', model: '' }
            : null
        ),
        onRefresh: async () => {
          await runModelsRefresh();
          if (!ac.signal.aborted) await reloadSources(resolveWbStoreId());
        },
      },
    ],
    commands: [
      {
        id: 'models.set_default',
        title: 'Set default model',
        description: 'Persist models.default via /api/settings with full undo support.',
        category: 'Models',
        door: 'two-way',
        capabilities: ['plugin.action:models'],
        expose: { omnibox: false, webmcp: 'direct' },
        run: async (args, cmdCtx) => {
          if (args['openSettings'] === true) {
            wb.navigateView('settings', { section: 'models', q: '' });
            return { openedSettings: true };
          }
          const model = trimStr(args['model']);
          const reset = args['reset'] === true;
          const notifyToast = args['notify'] === true;
          if (!model && !reset) {
            if (checkOffline()) emitOfflineDefault(notifyToast ? toasts : null);
            throw new Error('Model id is required.');
          }
          return runSetDefault(model, reset, notifyToast, false, cmdCtx?.signal, cmdCtx?.clientOpId);
        },
      },
      {
        id: 'models.refresh',
        title: 'Refresh model quota',
        description: 'Refresh model catalog and live quota telemetry.',
        category: 'Models',
        door: 'two-way',
        capabilities: ['plugin.action:models'],
        expose: { omnibox: false, webmcp: 'direct' },
        run: async () => runModelsRefresh(),
      },
    ],
    slashAliases: [
      {
        slash: 'model',
        title: '/model',
        commandId: 'models.set_default',
        description: 'Set default model or open model settings',
        icon: 'terminal',
        parseArgs: (raw: string) => {
          const model = raw.trim();
          return model ? { model, notify: true } : { openSettings: true };
        },
      },
    ],
  });

  return () => {
    stopWbSync?.();
    ac.abort();
    toasts?.clear();
    unregister();
  };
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
        ...(opts.getInstanceId ? { getInstanceId: opts.getInstanceId } : {}),
        ...(opts.getPrincipalHash ? { getPrincipalHash: opts.getPrincipalHash } : {}),
        ...(opts.getViewerUserName ? { getViewerUserName: opts.getViewerUserName } : {}),
        ...(opts.offlineCache !== undefined ? { offlineCache: opts.offlineCache } : {}),
        ...(opts.sync ? { sync: opts.sync } : {}),
        ...(opts.quotaVersion ? { quotaVersion: opts.quotaVersion } : {}),
        ...(opts.catalogVersion ? { catalogVersion: opts.catalogVersion } : {}),
        ...(opts.signal ? { signal: opts.signal } : {}),
        ...(opts.isOffline ? { isOffline: opts.isOffline } : {}),
        ...(opts.isAuthRequired ? { isAuthRequired: opts.isAuthRequired } : {}),
        ...(opts.document !== undefined ? { document: opts.document } : {}),
        ...(opts.reactiveMinIntervalMs !== undefined
          ? { reactiveMinIntervalMs: opts.reactiveMinIntervalMs }
          : {}),
      })
    : null;
  const sharedOpt = httpSource?.optDefault ?? createDefaultOverlay();
  const regShared = {
    trust: 'first-party' as const,
    ...(opts?.replace !== undefined ? { replace: opts.replace } : {}),
    ...(opts?.signal !== undefined ? { signal: opts.signal } : {}),
  };
  const mkEnv = (
    root: HTMLElement,
    ctx: WidgetContext,
    feed: StateFeed,
    onTaintBlocked: () => void,
  ): DefaultChangeEnv => {
    const d = resolveDoc(opts?.document ?? root.ownerDocument);
    return { ctx, feed, opts, toasts: d ? createWorkingToasts(d, ctx.signal) : null, onTaintBlocked };
  };
  const attachOmni = (
    ctx: WidgetContext,
    feed: StateFeed,
    refreshing: Signal<boolean>,
    isReadOnly: () => boolean,
    env: DefaultChangeEnv,
    waitReadyOverride?: (signal: AbortSignal) => Promise<void>,
  ): void => {
    const waitReady = waitReadyOverride ?? (httpSource ? (sig: AbortSignal) => httpSource.waitReady(sig) : undefined);
    const prov = createModelsOmniboxProvider(() => feed.snapshot.value, {
      isReadOnly,
      ...(waitReady ? { waitReady } : {}),
      onSelectModel: (id) => {
        if (!isReadOnly()) runDefaultModelChangeSafely(id, feed.snapshot.value.defaultModel, env);
      },
      onOpenQuota: (scope, focus) => {
        applyNavigationToState(ctx.state, buildQuotaNavDetail({ ...(scope ? { scope } : {}), ...(focus ? { focus } : {}) }), opts?.onNavigate);
      },
      onRefresh: () => { void runDispatchRefresh(ctx, refreshing, feed, opts); },
    });
    if (opts?.registerOmnibox !== false) {
      if (opts?.registerOmniboxProvider) opts.registerOmniboxProvider(prov, ctx.signal);
      else registerOmniboxOnMount(opts?.omnibox, prov, ctx.signal);
    }
  };

  registry.register(MODELS_QUOTA_PILL_MANIFEST, {
    ...regShared,
    slot: 'bottom-nav',
    order: 50,
    factory(root, ctx) {
      defineModelsQuotaPill();
      const passiveFeed =
        httpSource && ctx.chromeSummary
          ? createPassiveChromePillFeed(ctx.state, ctx.signal, ctx.chromeSummary, httpSource, {
              now,
              ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
              ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
              optDefault: sharedOpt,
              document: resolveDoc(opts?.document ?? root.ownerDocument),
            })
          : null;
      const feed: StateFeed =
        passiveFeed ??
        createStateFeed(ctx.state, ctx.signal, {
          now,
          tickMs,
          initialWindow: '5m',
          syncHttpWindow: false,
          ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
          ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
          httpSource,
          optDefault: sharedOpt,
          isHidden: () =>
            root.ownerDocument?.visibilityState === 'hidden'
            || (typeof root.closest === 'function' && Boolean(root.closest('[hidden],[data-pane-inactive="true"]'))),
        });
      const refreshing = signal(false);
      const taint = watchRootTaint(root, Boolean(opts?.readOnly), ctx.signal);
      const env = mkEnv(root, ctx, feed, taint.forceTaintClamp);

      const pill = root.ownerDocument.createElement(IMP_MODELS_QUOTA_PILL_TAG) as ImpModelsQuotaPill;
      const auxSig = getQuotaAuxSnapSignal(root.ownerDocument);
      let lastPublishedSnap: QuotaSnapshot | null = null;
      const stop = effect(() => {
        const snap = feed.snapshot.value;
        const isRefreshing = refreshing.value;
        const isOffline = feed.offline.value;
        untrack(() => batch(() => {
          pill.snapshot = snap;
          pill.refreshing = isRefreshing;
          pill.offline = isOffline;
          lastPublishedSnap = snap;
          auxSig.value = snap;
        }));
      });
      root.replaceChildren(pill);
      ctx.signal.addEventListener(
        'abort',
        () => {
          stop();
          if (auxSig.peek() === lastPublishedSnap) auxSig.value = null;
          pill.closePopover();
          root.replaceChildren();
        },
        { once: true },
      );

      attachOmni(
        ctx,
        feed,
        refreshing,
        taint.isReadOnly,
        env,
        passiveFeed ? (sig) => passiveFeed.hydrateOnDemand(sig) : undefined,
      );

      if (passiveFeed) {
        pill.addEventListener(
          'imp-open-change',
          () => {
            if (pill.popoverOpen) void passiveFeed.hydrateOnDemand(ctx.signal);
          },
          { signal: ctx.signal },
        );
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
      const isViewHidden = (): boolean =>
        root.ownerDocument?.visibilityState === 'hidden'
        || (typeof root.closest === 'function' && Boolean(root.closest('[hidden],[data-pane-inactive="true"]')));
      const feed = createStateFeed(ctx.state, ctx.signal, {
        now,
        tickMs,
        initialWindow: initRoute.window ?? DEFAULT_QUOTA_WINDOW,
        ...(opts?.getRouting ? { getRouting: opts.getRouting } : {}),
        ...(opts?.routingVersion ? { routingVersion: opts.routingVersion } : {}),
        httpSource,
        optDefault: sharedOpt,
        isHidden: isViewHidden,
      });
      const refreshing = signal(false);

      const view = root.ownerDocument.createElement(IMP_MODELS_QUOTA_VIEW_TAG) as ImpModelsQuotaView;
      const taint = watchRootTaint(root, Boolean(opts?.readOnly), ctx.signal, (ro) => {
        view.readOnly = ro;
      });
      const env = mkEnv(root, ctx, feed, taint.forceTaintClamp);

      const isSharedSlotKey = (key: string): boolean =>
        feed.snapshot.peek().buckets.some(
          (b) => b.scopeCategory === 'shared-slot' && (b.bucketKey === key || b.bucketId === key),
        );
      const maybeLoadSlotsHistory = (win: QuotaWindowId, force = false): void => {
        if (!feed.ensureSlotsHistory || ctx.signal.aborted || isViewHidden()) return;
        if (feed.loading.peek() || feed.offline.peek()) return;
        if (feed.snapshot.peek().scopes.sharedSlot <= 0) return;
        void feed.ensureSlotsHistory(win, force);
      };

      // Seed initial route scope/query/plot state and frame-0 snapshot before connecting so setup() renders once with 0 flash.
      view.scope = 'shared-slot';
      if (initRoute.query) view.query = initRoute.query;
      if (initRoute.metric) view.plotMetric = initRoute.metric;
      if (initRoute.series) view.plotSeries = initRoute.series;
      if (initRoute.slot) view.plotSlot = initRoute.slot;

      const stopSync = effect(() => {
        const snap = feed.snapshot.value;
        const isLoading = feed.loading.value;
        const isRefreshing = refreshing.value;
        const isOffline = feed.offline.value;
        const err = feed.error.value;
        const win = feed.window.value;
        const hLoading = feed.historyLoading?.value ?? false;
        const hErr = feed.historyError?.value ?? '';
        untrack(() => {
          batch(() => {
            view.refreshing = isRefreshing;
            view.offline = isOffline;
            view.error = err;
            view.window = win;
            view.historyLoading = hLoading;
            view.historyError = hErr;
            // Populate snapshot before clearing `loading` so initial hydration never flashes `empty`.
            if (isLoading) {
              view.loading = true;
              view.snapshot = snap;
            } else {
              view.snapshot = snap;
              view.loading = false;
            }
          });
          if (!isLoading && !isOffline && snap.scopes.sharedSlot > 0) {
            maybeLoadSlotsHistory(win, false);
          }
        });
      });
      root.replaceChildren(view);

      let activeBucketKey: string | null = initRoute.pool ?? null;
      const applyParams = (params: JsonObject): void => {
        httpSource?.syncScopeAndLoad();
        const route = parseQuotaParams(params);
        const nextWindow = route.window ?? DEFAULT_QUOTA_WINDOW;
        if (nextWindow !== feed.window.value) feed.window.value = nextWindow;
        if (route.pool) {
          activeBucketKey = route.pool;
          void feed.ensureBucketHistory?.(route.pool, nextWindow, isSharedSlotKey(route.pool));
        }
        view.applyRoute({
          scope: 'shared-slot',
          window: nextWindow,
          metric: route.metric ?? DEFAULT_SLOT_PLOT_DIM,
          series: route.series ?? DEFAULT_SLOT_PLOT_SERIES,
          slot: route.slot ?? '',
          query: route.query ?? '',
          ...(route.pool ? { pool: route.pool } : {}),
          ...(route.model ? { model: route.model } : {}),
        });
        if (isLegacyQuotaTab(params['tab']) || isLegacyQuotaTab(params['scope']) || params['view'] === 'guardrails') {
          const normalized = buildQuotaNavDetail({
            scope: 'shared-slot',
            ...(route.window ? { window: route.window } : {}),
            ...(route.metric ? { metric: route.metric } : {}),
            ...(route.series ? { series: route.series } : {}),
            ...(route.slot ? { slot: route.slot } : {}),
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
      const initParams = ctx.params.value;
      if (
        initRoute.pool ||
        initRoute.model ||
        isLegacyQuotaTab(initParams['tab']) ||
        isLegacyQuotaTab(initParams['scope']) ||
        initParams['view'] === 'guardrails'
      ) {
        applyParams(initParams);
      }
      const unsubParams = ctx.params.subscribe(applyParams);

      try {
        ctx.registerCommand<{ scope?: string; q?: string; focus?: string }>({
          id: 'models.quota.open',
          title: 'Open Quota',
          description: 'Open the shared-slot Quota view',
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
              await applyDefaultModelChange(args.model, feed.snapshot.value.defaultModel, env);
            },
          });
        } catch (err) {
          const code = (err as { code?: string })?.code;
          if (code === 'E_TAINT_BLOCKED') taint.forceTaintClamp();
        }
      }

      attachOmni(ctx, feed, refreshing, taint.isReadOnly, env);

      view.addEventListener(
        'imp-quota-refresh',
        () => {
          void runDispatchRefresh(ctx, refreshing, feed, opts).then(() => {
            maybeLoadSlotsHistory(feed.window.peek(), true);
          });
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-history-request',
        (ev) => {
          const d = (ev as CustomEvent<QuotaHistoryRequestDetail>).detail;
          maybeLoadSlotsHistory(normalizeWindowId(d?.window ?? feed.window.peek()), Boolean(d?.force));
        },
        { signal: ctx.signal },
      );
      view.addEventListener(
        'imp-quota-inspect',
        (ev) => {
          const d = (ev as CustomEvent<{ readonly bucketKey: string; readonly window: QuotaWindowId }>).detail;
          if (d?.bucketKey) {
            activeBucketKey = d.bucketKey;
            void feed.ensureBucketHistory?.(d.bucketKey, d.window ?? feed.window.value, isSharedSlotKey(d.bucketKey));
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
            void feed.ensureBucketHistory?.(activeBucketKey, nextWin, isSharedSlotKey(activeBucketKey));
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
          runDefaultModelChangeSafely(d.modelId, d.previousModelId, env);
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

  registry.register(MODELS_QUOTA_DETAIL_MANIFEST, {
    ...regShared,
    slot: 'main',
    order: 21,
    factory: mountModelsQuotaDetail,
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
        errorSig.value = errMsgOf(err);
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
        const msg = errMsgOf(err);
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
      const msg = errMsgOf(err);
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
