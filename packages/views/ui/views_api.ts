// packages/views/ui/views_api.ts — `/api/views/*` client, shared reactive catalog store,
// partitioned offline IDB hydration (`snap:views_catalog`), SSE sync, and `E_OFFLINE_ONE_WAY` gate.

import { getDefaultImpClient } from '@imp/core/host/client';
import { mintClientOpId } from '@imp/core/dispatch';
import { type PurgeTarget, onCrossTabPurge } from '@imp/core/idb';
import { parseOptionalSourceView } from '@imp/components/omnibox_search';
import { isPlainObject, unref, type CallActionRequest, type UiState } from '@imp/core/mount';
import { type ReadonlySignal, effect, signal } from '@imp/core/reactive';
import type { CommitBadge, OutboxEntry } from '@imp/core/state';
import { type ViewsOpListener, execViewsOp, filterAcyclicDeps, getObMaps, isOfflineNow, opListeners, resolveViewsOutbox } from './views_dom.js';
import {
  ACTION_VIEWS_OP,
  ERR_OFFLINE,
  ERR_OFFLINE_ONE_WAY,
  ERR_TAINT_BLOCKED,
  MAX_CACHED_DETAILS,
  MAX_CACHED_RENDERED,
  NOISE_ID_PFX,
  VIEW_EDGE_KINDS,
  VIEW_ID_PFX,
  VIEW_NODE_TAGS,
  VIEW_TAG_PFX,
  ViewsApiError,
  deletedViewLocalTargets,
  formatErrorMessage,
  isAbortError,
  isClassTainted,
  isViewsRelevantDelta,
  mergeMoveBodies,
  normalizeReplyChannel,
  parseViewsOp,
  projectInstancesWithOutbox,
  projectOverlaysWithOutbox,
  resolveViewsCommitBadge,
  trimRecordLru,
  viewErrorStatus,
  viewsSnapKey,
  viewsTempId,
} from './views_model.js';
export { ViewsApiError, execViewsOp, execViewsOp as op, isOfflineNow, isViewsRelevantDelta, resolveViewsOutbox };
import {
  type ClassDeletionPlan,
  type JsonObject,
  type JsonValue,
  type ViewAnnotationDeleteReq,
  type ViewAnnotationDeleteResp,
  type ViewAnnotationListReq,
  type ViewAnnotationListResp,
  type ViewAnnotationSaveReq,
  type ViewAnnotationSaveResp,
  type ViewClassApproveStagedReq,
  type ViewClassApproveStagedResp,
  type ViewClassDeletePlanReq,
  type ViewClassDeleteReq,
  type ViewClassDeleteResp,
  type ViewClassForkReq,
  type ViewClassForkResp,
  type ViewClassGetResp,
  type ViewClassListResp,
  type ViewClassRecord,
  type ViewClassRequestReq,
  type ViewClassRequestResp,
  type ViewClassRestoreResp,
  type ViewClassRevertReq,
  type ViewClassRevertResp,
  type ViewClassSaveReq,
  type ViewClassSaveResp,
  type ViewsDegradedStore,
  type ViewInstanceCreateReq,
  type ViewInstanceDeleteReq,
  type ViewInstanceDeleteResp,
  type ViewInstanceListResp,
  type ViewInstanceMoveReq,
  type ViewInstanceMoveResp,
  type ViewInstanceRecord,
  type ViewInstanceSelectReq,
  type ViewInstanceSelectResp,
  type ViewInstanceUpdateReq,
  type ViewRecordDeleteReq,
  type ViewRecordDeleteResp,
  type ViewRecordListReq,
  type ViewRecordListResp,
  type ViewRecordSaveReq,
  type ViewRecordSaveResp,
  type ViewRenderReq,
  type ViewRenderResp,
  type ViewRollupListReq,
  type ViewRollupListResp,
  type ViewSavedFilterDeleteReq,
  type ViewSavedFilterDeleteResp,
  type ViewSavedFilterListReq,
  type ViewSavedFilterListResp,
  type ViewSavedFilterSaveReq,
  type ViewSavedFilterSaveResp,
  type ViewTriggerDeleteReq,
  type ViewTriggerDeleteResp,
  type ViewTriggerListReq,
  type ViewTriggerListResp,
  type ViewTriggerPresenceReq,
  type ViewTriggerPresenceResp,
  type ViewsCachedPayload,
  type ViewsDirectStoreOptions,
  type ViewsHttpClient,
  type ViewsOfflineCacheLike,
  type ViewsOpKind,
  type ViewsOutboxState,
  type ViewsOverlaySnapshot,
  type ViewsStoreDeltaEvent,
  type ViewsWidgetHost,
  createDirectViewsBackend,
  filterCacheableRendered,
  isDirectStoreMode,
  isRenderEntryCacheable,
} from './views_types.js';

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const METHOD_SEG_RE = /^[a-z][a-z0-9_-]{0,62}$/;

export const offlineOneWayError = (action: string): ViewsApiError =>
  new ViewsApiError(ERR_OFFLINE_ONE_WAY, `${ERR_OFFLINE_ONE_WAY}: '${action}' is blocked while offline.`);

export function resolveOfflineCache(explicit?: ViewsOfflineCacheLike | null): ViewsOfflineCacheLike | null {
  if (explicit === null) return null;
  const c = (explicit ?? (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY]) as Record<string, unknown> | undefined;
  return c && typeof c === 'object' && typeof c['getPage'] === 'function' && typeof c['putPage'] === 'function'
    ? (c as unknown as ViewsOfflineCacheLike) : null;
}

export interface ViewsApi {
  listClasses(opts: { readonly includeTrashed?: boolean; readonly limit?: number; readonly force?: boolean }, sig: AbortSignal): Promise<ViewClassListResp>;
  getClass(classId: string, opts: { readonly version?: number; readonly includeRevisions?: boolean; readonly force?: boolean }, sig: AbortSignal): Promise<ViewClassGetResp>;
  saveClass(req: ViewClassSaveReq, sig: AbortSignal, opId?: string): Promise<ViewClassSaveResp>;
  requestClass(req: ViewClassRequestReq, sig: AbortSignal, opId?: string): Promise<ViewClassRequestResp>;
  approveStagedClass(req: ViewClassApproveStagedReq, sig: AbortSignal, opId?: string): Promise<ViewClassApproveStagedResp>;
  forkClass(req: ViewClassForkReq, sig: AbortSignal, opId?: string): Promise<ViewClassForkResp>;
  revertClass(req: ViewClassRevertReq, sig: AbortSignal, opId?: string): Promise<ViewClassRevertResp>;
  deletePlan(req: ViewClassDeletePlanReq, sig: AbortSignal): Promise<ClassDeletionPlan>;
  deleteClass(req: ViewClassDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewClassDeleteResp>;
  restoreClass(classId: string, expectedVersion: number | undefined, sig: AbortSignal, opId?: string): Promise<ViewClassRestoreResp>;
  listInstances(opts: { readonly includeClosed?: boolean; readonly limit?: number; readonly force?: boolean }, sig: AbortSignal): Promise<ViewInstanceListResp>;
  createInstance(req: ViewInstanceCreateReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceRecord>;
  updateInstance(req: ViewInstanceUpdateReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceRecord>;
  selectInstance(req: ViewInstanceSelectReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceSelectResp>;
  moveInstance(req: ViewInstanceMoveReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceMoveResp>;
  deleteInstance(req: ViewInstanceDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceDeleteResp>;
  listAnnotations(req: ViewAnnotationListReq, sig: AbortSignal): Promise<ViewAnnotationListResp>;
  saveAnnotation(req: ViewAnnotationSaveReq, sig: AbortSignal, opId?: string): Promise<ViewAnnotationSaveResp>;
  deleteAnnotation(req: ViewAnnotationDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewAnnotationDeleteResp>;
  listSavedFilters(req: ViewSavedFilterListReq, sig: AbortSignal): Promise<ViewSavedFilterListResp>;
  saveSavedFilter(req: ViewSavedFilterSaveReq, sig: AbortSignal, opId?: string): Promise<ViewSavedFilterSaveResp>;
  deleteSavedFilter(req: ViewSavedFilterDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewSavedFilterDeleteResp>;
  listRecords(req: ViewRecordListReq, sig: AbortSignal): Promise<ViewRecordListResp>;
  saveRecord(req: ViewRecordSaveReq, sig: AbortSignal, opId?: string): Promise<ViewRecordSaveResp>;
  deleteRecord(req: ViewRecordDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewRecordDeleteResp>;
  listRollups(req: ViewRollupListReq, sig: AbortSignal): Promise<ViewRollupListResp>;
  listTriggers(req: ViewTriggerListReq, sig: AbortSignal): Promise<ViewTriggerListResp>;
  setTriggerPresence(req: ViewTriggerPresenceReq, sig: AbortSignal, opId?: string): Promise<ViewTriggerPresenceResp>;
  deleteTrigger(req: ViewTriggerDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewTriggerDeleteResp>;
  renderView(req: ViewRenderReq, sig: AbortSignal, opts?: { readonly force?: boolean }): Promise<ViewRenderResp>;
  callWidgetAction(req: CallActionRequest, opts?: { readonly classId?: string; readonly tainted?: boolean; readonly confirmed?: boolean }): Promise<unknown>;
}

const API = '/api/views/', CLS_API = '/api/views/classes', enc = encodeURIComponent;

export function viewsClassDetailUrl(classId: string, storeId?: string): string {
  const qs = new URLSearchParams();
  const sid = storeId?.trim() ?? '';
  if (sid && sid !== 'default') qs.set('store_id', sid);
  qs.set('include_revisions', 'true');
  return `${CLS_API}/${enc(classId)}?${qs.toString()}`;
}

export function createViewsApi(
  client: ViewsHttpClient,
  getStoreId: () => string,
  isOffline: () => boolean,
  opts?: ViewsDirectStoreOptions,
): ViewsApi {
  if (isDirectStoreMode(client, opts)) {
    return createDirectViewsBackend({
      client,
      getStoreId,
      isOffline,
      host: opts,
      mkErr: (code, msg, status) => Object.assign(new ViewsApiError(code, msg), status ? { status } : {}),
      normalizeChannel: normalizeReplyChannel,
      parseSourceView: parseOptionalSourceView,
      mintOpId: mintClientOpId,
    });
  }
  const url = (path: string, params: Record<string, string | number | boolean | undefined> = {}): string => {
    const qs = new URLSearchParams(), sid = getStoreId();
    if (sid && sid !== 'default') qs.set('store_id', sid);
    for (const [k, v] of Object.entries(params)) if (v !== undefined && v !== '') qs.set(k, String(v));
    const s = qs.toString();
    return s ? `${path}?${s}` : path;
  };
  const get = <T>(p: string, sig: AbortSignal, params?: Record<string, string | number | boolean | undefined>, force?: boolean): Promise<T> =>
    client.json<T>(url(p, params), { signal: sig, ...(force && { headers: { 'x-imp-force-revalidate': '1' } }) });
  const post = <T>(p: string, body: unknown, sig: AbortSignal, opId = mintClientOpId()): Promise<T> =>
    client.json<T>(url(p), { method: 'POST', headers: { 'content-type': 'application/json', 'Idempotency-Key': opId }, body: JSON.stringify(body), signal: sig });
  const g1 = <T>(act: string, block: boolean, fn: () => Promise<T>): Promise<T> => block ? Promise.reject(offlineOneWayError(act)) : fn();
  const list = <T, R extends object>(seg: string) => (r: R, sig: AbortSignal) => get<T>(API + seg, sig, { limit: 100, ...(r as Record<string, string | number | boolean | undefined>) });
  const p0 = <T, R>(seg: string) => (r: R, sig: AbortSignal, op?: string) => post<T>(API + seg, r, sig, op);
  const p1 = <T, R>(seg: string, k: keyof R & string, suf = '') => (r: R, sig: AbortSignal, op?: string) => post<T>(`${API}${seg}/${enc(String(r[k]))}${suf}`, r, sig, op);
  const del = <T, R>(seg: string, k: keyof R & string) => p1<T, R>(seg, k, '/delete');
  const g1p = <T, R>(act: string, seg: string, k: keyof R & string, suf: string) =>
    (r: R & { readonly offline?: boolean }, sig: AbortSignal, op?: string) => g1(act, isOffline() || r.offline === true, () => post<T>(`${API}${seg}/${enc(String(r[k]))}${suf}`, r, sig, op));

  return {
    listClasses: (o, sig) => get(CLS_API, sig, { ...(o.includeTrashed && { include_trashed: true }), limit: o.limit ?? 200 }, o.force),
    getClass: (id, o, sig) => get(`${CLS_API}/${enc(id)}`, sig, { version: o.version, ...(o.includeRevisions && { include_revisions: true }) }, o.force),
    saveClass: (r, sig, op) => g1('view_class_save', Boolean(r.approve_widening) && isOffline(), () => post(CLS_API, r, sig, op)),
    async requestClass(r, sig, op = mintClientOpId()) {
      if (isOffline()) throw new ViewsApiError(ERR_OFFLINE, 'Unavailable offline. Reconnect to send your view request.');
      const ch = normalizeReplyChannel(r.channel), sv = parseOptionalSourceView(r.source_view);
      const res = await post<ViewClassRequestResp>('/api/reply', { body: r.body, client_op_id: op, ...(ch && { channel: ch }), ...(sv && { source_view: sv }) }, sig, op);
      if (res.status === 'pending') throw new ViewsApiError('E_REPLY_PENDING', 'Request is still pending. Please retry.');
      if (res.ok === false) throw new ViewsApiError('E_ACTION_FAILED', res.error || 'Failed to send view request.');
      return res;
    },
    approveStagedClass: g1p('view_class_approve_staged', 'classes', 'class_id', '/approve-staged'),
    forkClass: p1('classes', 'source_class_id', '/fork'),
    revertClass: p1('classes', 'class_id', '/revert'),
    deletePlan: (r, sig) => get(`${CLS_API}/${enc(r.class_id)}/delete-plan`, sig, { instance_policy: r.instance_policy, data_policy: r.data_policy, trash_ttl_ms: r.trash_ttl_ms }),
    deleteClass: g1p('view_class_delete', 'classes', 'class_id', '/delete'),
    restoreClass: (id, v, sig, op) => post(`${CLS_API}/${enc(id)}/restore`, { class_id: id, ...(v !== undefined && { expected_version: v }) }, sig, op),
    listInstances: (o, sig) => get(`${API}instances`, sig, { ...(o.includeClosed && { include_closed: true }), limit: o.limit ?? 200 }, o.force),
    createInstance: p0('instances'),
    updateInstance: p1('instances', 'instance_id'),
    selectInstance: p1('instances', 'instance_id', '/select'),
    moveInstance: p1('instances', 'instance_id', '/move'),
    deleteInstance: del('instances', 'instance_id'),
    listAnnotations: list('annotations'),
    saveAnnotation: p0('annotations'),
    deleteAnnotation: del('annotations', 'annotation_id'),
    listSavedFilters: list('saved-filters'),
    saveSavedFilter: p0('saved-filters'),
    deleteSavedFilter: del('saved-filters', 'filter_id'),
    listRecords: list('records'),
    saveRecord: p0('records'),
    deleteRecord: del('records', 'record_id'),
    listRollups: list('rollups'),
    listTriggers: list('triggers'),
    setTriggerPresence: p0('triggers/presence'),
    deleteTrigger: del('triggers', 'trigger_id'),
    renderView: (r, sig, o) => get(`${API}render`, sig, { ...r }, o?.force),
    async callWidgetAction(req, opts) {
      if (opts?.tainted && req.door !== 'read') throw new ViewsApiError('E_TAINT_BLOCKED', `Tainted view cannot run '${req.commandId}'.`);
      if (req.door === 'one-way' && isOffline()) throw offlineOneWayError(req.commandId);
      const [plugin, kind, ...rest] = req.method.split('.'), action = rest.join('.');
      if (!plugin || !kind || !action || !METHOD_SEG_RE.test(plugin) || !METHOD_SEG_RE.test(kind)) {
        throw new ViewsApiError('E_INVALID_ACTION', `Invalid action '${req.method}'`);
      }
      const res = await client.json<{ ok?: boolean; state?: unknown; error?: string }>(
        url(opts?.classId ? `${API}action` : `/api/plugins/widgets/${enc(plugin)}/${enc(kind)}/action`),
        {
          method: 'POST',
          headers: { 'content-type': 'application/json', ...(opts?.classId && { 'Idempotency-Key': req.clientOpId }) },
          body: JSON.stringify(opts?.classId
            ? { class_id: opts.classId, method: req.method, door: req.door, args: req.args, client_op_id: req.clientOpId, ...(opts.confirmed && { confirmed: true }), ...(isOffline() && { offline: true }) }
            : { action, payload: req.args, client_op_id: req.clientOpId }),
          ...(req.signal && { signal: req.signal }),
        },
      );
      if (res.ok === false) throw new ViewsApiError('E_ACTION_FAILED', res.error || 'Action failed');
      return res.state ?? res;
    },
  };
}

export interface ViewsSnapshot {
  readonly classes: readonly ViewClassRecord[];
  readonly instances: readonly ViewInstanceRecord[];
  readonly degradedStores?: readonly ViewsDegradedStore[];
  readonly loading: boolean;
  readonly hydrated: boolean;
  readonly fromCache: boolean;
  readonly stale: boolean;
  readonly offline: boolean;
  readonly error: string | null;
  readonly seq: number;
  readonly rev: number;
}

export interface ViewInstanceOverlayHandle {
  commit(rec: ViewInstanceRecord): void;
  rollback(): void;
}

export interface ViewsHub {
  readonly api: ViewsApi;
  readonly outbox: ViewsOutboxState | null;
  readonly snapshot: ReadonlySignal<ViewsSnapshot>;
  /** Bumps only on optimistic overlay / outbox apply/commit/rollback for `P0` sync flush. */
  readonly overlayRev: ReadonlySignal<number>;
  readonly outboxRev: ReadonlySignal<number>;
  readonly getStoreId: () => string;
  readonly isOffline: () => boolean;
  readonly scopeEpoch: () => number;
  getCreateDraft(): string;
  setCreateDraft(text: string): void;
  refresh(opts?: { readonly force?: boolean }): Promise<void>;
  upsertClass(rec: ViewClassRecord): void;
  upsertInstance(rec: ViewInstanceRecord): void;
  overlayInstance(
    id: string,
    fn: (cur: ViewInstanceRecord | null) => ViewInstanceRecord | null,
  ): ViewInstanceOverlayHandle;
  waitInstance(id: string): Promise<void>;
  enqueueCreate(req: ViewInstanceCreateReq, snapshot: ViewInstanceRecord, label: string, opId?: string): Promise<OutboxEntry | null>;
  enqueueMove(req: ViewInstanceMoveReq, label?: string, extraDeps?: readonly string[]): Promise<OutboxEntry | null>;
  enqueueUpdate(req: ViewInstanceUpdateReq, label?: string): Promise<OutboxEntry | null>;
  enqueueSelect(req: ViewInstanceSelectReq, principal: string, label?: string): Promise<OutboxEntry | null>;
  enqueueDelete(req: ViewInstanceDeleteReq, snapshot: ViewInstanceRecord | undefined, label?: string): Promise<OutboxEntry | null>;
  enqueueAnnotationSave(req: ViewAnnotationSaveReq): Promise<OutboxEntry | null>;
  enqueueAnnotationDelete(req: ViewAnnotationDeleteReq): Promise<OutboxEntry | null>;
  enqueueSavedFilterSave(req: ViewSavedFilterSaveReq): Promise<OutboxEntry | null>;
  enqueueSavedFilterDelete(req: ViewSavedFilterDeleteReq): Promise<OutboxEntry | null>;
  enqueueRecordSave(req: ViewRecordSaveReq): Promise<OutboxEntry | null>;
  enqueueRecordDelete(req: ViewRecordDeleteReq): Promise<OutboxEntry | null>;
  cancelPendingOp(clientOpId: string, cascade?: boolean): Promise<boolean>;
  commitBadgeFor(targetId: string): CommitBadge | null;
  classCommitBadge(classId: string): CommitBadge | null;
  resolveInstanceId(id: string): string;
  getCachedOverlays(classId: string): ViewsOverlaySnapshot | undefined;
  setCachedOverlays(classId: string, patch: Partial<ViewsOverlaySnapshot>): void;
  projectOverlays<T>(kind: 'ann' | 'sf' | 'rec', classId: string, base: readonly T[], idOf: (x: T) => string): T[];
  purgeDeletedArtifacts?(opts: {
    readonly classId?: string;
    readonly slug?: string;
    readonly evictClassId?: string;
    readonly instanceIds?: readonly string[];
  }): number;
  getCachedRender(key: string): ViewRenderResp | undefined;
  fetchRender(req: ViewRenderReq, key: string, sig: AbortSignal, opts?: { readonly force?: boolean; readonly nocache?: boolean }): Promise<ViewRenderResp>;
  getCachedDetail(classId: string): ViewClassGetResp | undefined;
  fetchDetail(
    classId: string,
    sig: AbortSignal,
    opts?: { readonly force?: boolean; readonly fetch?: (path: string, init?: RequestInit) => Promise<Response> },
  ): Promise<ViewClassGetResp>;
  persist(): void;
}

function parseCachedPayload(raw: unknown): ViewsCachedPayload | null {
  if (!isPlainObject(raw) || raw['v'] !== 2 || !Array.isArray(raw['classes']) || !Array.isArray(raw['instances'])) return null;
  const classes = raw['classes'] as readonly ViewClassRecord[];
  const instances = raw['instances'] as readonly ViewInstanceRecord[];
  const details = isPlainObject(raw['details']) ? (raw['details'] as Record<string, ViewClassGetResp>) : {};
  const rendered = isPlainObject(raw['rendered'])
    ? filterCacheableRendered(raw['rendered'] as Record<string, ViewRenderResp>, classes, instances, details)
    : {};
  return {
    v: 2, saved_at_ms: typeof raw['saved_at_ms'] === 'number' ? raw['saved_at_ms'] : 0,
    classes, instances, rendered, details,
    ...(isPlainObject(raw['overlays']) ? { overlays: raw['overlays'] as Record<string, ViewsOverlaySnapshot> } : {}),
  };
}

interface ViewsScope { readonly key: string; readonly instanceId: string; readonly principalHash: string; readonly storeId: string; readonly dbName: string; }
interface PendingL1Entry { readonly scope: ViewsScope; readonly cache: ViewsOfflineCacheLike; readonly payload: ViewsCachedPayload; readonly stale: boolean; readonly gen: number; }
type CatalogPair = readonly [ViewClassListResp, ViewInstanceListResp];
interface SharedFlight<T> { readonly scope?: ViewsScope; readonly promise: Promise<T>; readonly ac: AbortController; waiters: number; }
interface HubEntry { readonly hub: ViewsHub; refs: number; dispose(): void; }

const hubsByDoc = new WeakMap<Document, Map<string, HubEntry>>();
const pendingL1ByDoc = new WeakMap<Document, Map<string, PendingL1Entry>>();
const flightsByDoc = new WeakMap<Document, Map<string, SharedFlight<CatalogPair>>>();
const scopeGenByDoc = new WeakMap<Document, Map<string, number>>();
const docMap = <V>(wm: WeakMap<Document, Map<string, V>>, d: Document): Map<string, V> => {
  let m = wm.get(d); if (!m) wm.set(d, m = new Map()); return m;
};
const abortErr = (): Error => Object.assign(new Error('Aborted'), { name: 'AbortError' });
const isAuthErr = (e: unknown): boolean => {
  const r = e && typeof e === 'object' ? (e as { status?: unknown; code?: unknown; name?: unknown }) : null;
  return Boolean(r && (r.status === 401 || r.code === 'auth_required' || r.name === 'AuthRequiredError'));
};
const isSyncAuth = (s: UiState): boolean => { const v = s.sync?.peek(); return Boolean(v && (v.authRequired === true || v.phase === 'paused_auth')); };
const isSlowNet = (doc: Document): boolean => {
  const c = ((doc.defaultView?.navigator ?? globalThis.navigator) as Navigator & { connection?: { saveData?: boolean; effectiveType?: string } } | undefined)?.connection;
  return Boolean(c && (c.saveData === true || /^(slow-)?2g$|^3g$/.test(c.effectiveType ?? '')));
};
const resolveScope = (cache: ViewsOfflineCacheLike | null, storeId: string, host?: ViewsWidgetHost): ViewsScope => {
  const p = cache?.partition, instanceId = p?.instanceId ?? '', principalHash = p?.principalHash ?? '', dbName = p?.dbName ?? '';
  return { key: `${instanceId}\0${principalHash}\0${storeId}\0${host?.getViewerUserName?.() ?? ''}`, instanceId, principalHash, storeId, dbName };
};
const cacheForStore = (c: ViewsOfflineCacheLike | null, sid: string): c is ViewsOfflineCacheLike => Boolean(c && (!c.partition || c.partition.storeId === sid));
const matchesPurge = (t: PurgeTarget, s: ViewsScope): boolean => !t || (typeof t === 'string' ? !s.dbName || t === s.dbName : !s.instanceId || t.instanceId === s.instanceId);
const scopeGen = (d: Document, k: string): number => scopeGenByDoc.get(d)?.get(k) ?? 0;
const bumpGen = (d: Document, k: string): number => { const m = docMap(scopeGenByDoc, d), n = (m.get(k) ?? 0) + 1; m.set(k, n); return n; };
const dropFlight = (d: Document, k: string): void => { const fm = flightsByDoc.get(d), fl = fm?.get(k); if (fl) { fm!.delete(k); fl.ac.abort(); } };
const clearScope = (d: Document, k: string, abort: boolean): void => { bumpGen(d, k); pendingL1ByDoc.get(d)?.delete(k); if (abort) dropFlight(d, k); };
const purgeDoc = (d: Document, t: PurgeTarget): void => {
  for (const [k, e] of [...(pendingL1ByDoc.get(d) ?? [])]) if (matchesPurge(t, e.scope)) { pendingL1ByDoc.get(d)!.delete(k); bumpGen(d, k); }
  for (const [k, fl] of [...(flightsByDoc.get(d) ?? [])]) if (!fl.scope || matchesPurge(t, fl.scope)) { dropFlight(d, k); bumpGen(d, k); }
};
const peekL1 = (cache: ViewsOfflineCacheLike, sc: ViewsScope, key: string): { readonly payload: unknown; readonly stale?: boolean } | null => {
  if (typeof cache.peekPage !== 'function') return null;
  try {
    return cache.peekPage(key, { allowStale: true, ...(cache.partition && { instanceId: sc.instanceId, principalHash: sc.principalHash, storeId: sc.storeId }) });
  } catch { return null; }
};
const readL1 = (d: Document, cache: ViewsOfflineCacheLike | null, sc: ViewsScope, key: string): { readonly payload: unknown; readonly stale: boolean } | null => {
  if (!cacheForStore(cache, sc.storeId)) return null;
  const hit = peekL1(cache, sc, key);
  if (hit) return { payload: hit.payload, stale: Boolean(hit.stale) };
  const p = pendingL1ByDoc.get(d)?.get(sc.key);
  return p && p.cache === cache && p.gen === scopeGen(d, sc.key) ? { payload: p.payload, stale: p.stale } : null;
};
const evictOldest = <K, V>(m: Map<K, V>, max: number): void => {
  if (m.size >= max) { const k = m.keys().next().value; if (k !== undefined) m.delete(k); }
};
function writeCache(d: Document, cache: ViewsOfflineCacheLike, sc: ViewsScope, key: string, payload: ViewsCachedPayload, stale: boolean, asOfSeq?: number): void {
  const l1 = docMap(pendingL1ByDoc, d), entry: PendingL1Entry = { scope: sc, cache, payload, stale, gen: scopeGen(d, sc.key) };
  l1.delete(sc.key); evictOldest(l1, 8); l1.set(sc.key, entry);
  void cache.putPage({
    key, scopeKey: 'snap', kind: 'snap', payload: payload as unknown as JsonValue,
    ...(typeof asOfSeq === 'number' && asOfSeq >= 0 && { asOfSeq }), stale,
  }).then(
    (ok) => { if (l1.get(sc.key) === entry && (ok || typeof cache.peekPage === 'function')) l1.delete(sc.key); },
    () => { if (l1.get(sc.key) === entry) l1.delete(sc.key); },
  );
}

function joinFlight<T>(map: Map<string, SharedFlight<T>>, key: string, sig: AbortSignal, force: boolean, start: (s: AbortSignal) => Promise<T>, scope?: ViewsScope): Promise<T> {
  if (sig.aborted) return Promise.reject(abortErr());
  let fl = force ? undefined : map.get(key);
  if (!fl || fl.ac.signal.aborted) {
    const ac = new AbortController();
    const cur: SharedFlight<T> = { ...(scope && { scope }), ac, waiters: 0, promise: start(ac.signal) };
    const clr = (): void => { if (map.get(key) === cur) map.delete(key); };
    cur.promise.then(clr, clr);
    map.set(key, fl = cur);
  }
  const active = fl;
  active.waiters++;
  return new Promise<T>((res, rej) => {
    let done = false;
    const onAbort = (): void => {
      if (done) return;
      done = true;
      if (--active.waiters <= 0) { if (map.get(key) === active) map.delete(key); active.ac.abort(); }
      rej(abortErr());
    };
    const finish = <A>(fn: (v: A) => void) => (v: A): void => {
      if (done) return;
      done = true; active.waiters = Math.max(0, active.waiters - 1); sig.removeEventListener('abort', onAbort); fn(v);
    };
    sig.addEventListener('abort', onAbort, { once: true });
    active.promise.then(finish(res), finish(rej));
  });
}

const fetchPair = (d: Document, sc: ViewsScope, api: ViewsApi, sig: AbortSignal, force: boolean): Promise<CatalogPair> =>
  joinFlight(docMap(flightsByDoc, d), sc.key, sig, force, (s) => Promise.all([
    api.listClasses({ includeTrashed: true, limit: 200, ...(force && { force: true }) }, s),
    api.listInstances({ includeClosed: false, limit: 200, ...(force && { force: true }) }, s),
  ]), sc);

const catalogSig = (cls: readonly ViewClassRecord[], insts: readonly ViewInstanceRecord[]): string =>
  `${cls.length}:${insts.length}|${cls.map((r) => { const c = r.class; return `${c.id}:${r.node_version}:${r.updated_at_ms ?? 0}:${c.class_version}:${c.lkg_version}:${c.staged_version ?? ''}:${c.lifecycle}:${c.spec_sha256}`; }).join('|')}#${insts.map((r) => { const i = r.instance; return `${i.id}:${r.node_version}:${r.updated_at_ms ?? 0}:${i.lifecycle}:${i.surface}:${i.placement.order}`; }).join('|')}`;

export function scheduleViewsCatalogWarm(host: ViewsWidgetHost, opts?: { readonly delayMs?: number }): () => void {
  const doc = host.document, state = host.state;
  if (!doc || !state || host.signal?.aborted) return () => {};
  const ac = new AbortController();
  const getSid = (): string => host.getStoreId?.() || state.sync?.peek().storeId || 'default';
  const getCache = (): ViewsOfflineCacheLike | null => resolveOfflineCache(host.offlineCache);
  const c0 = getCache(), sc0 = resolveScope(c0, getSid(), host), k0 = viewsSnapKey(sc0.storeId);
  let timer: ReturnType<typeof setTimeout> | null = null, idleId: number | null = null, wrote: string | null = null;
  const win = doc.defaultView as (Window & { requestIdleCallback?: (cb: () => void, o?: { timeout: number }) => number; cancelIdleCallback?: (id: number) => void }) | null;
  const stop = (): void => {
    if (ac.signal.aborted) return;
    if (timer !== null) { clearTimeout(timer); timer = null; }
    if (idleId !== null) { win?.cancelIdleCallback?.(idleId); idleId = null; }
    ac.abort();
    const p = pendingL1ByDoc.get(doc); p?.delete(sc0.key); if (wrote !== null) p?.delete(wrote);
  };
  host.signal?.addEventListener('abort', stop, { once: true });
  onCrossTabPurge((t) => { purgeDoc(doc, t); if (matchesPurge(t, resolveScope(getCache(), getSid(), host))) stop(); }, ac.signal);
  const prime: Promise<unknown> = cacheForStore(c0, sc0.storeId) && !peekL1(c0, sc0, k0) ? c0.getPage(k0).catch(() => null) : Promise.resolve(null);
  if (host.view?.peek() === 'views') return stop;
  const ok = (): boolean => !ac.signal.aborted && doc.visibilityState !== 'hidden' && host.view?.peek() !== 'views'
    && !isOfflineNow(state, doc) && !isSyncAuth(state) && state.sync?.peek().phase === 'live' && !isSlowNet(doc);
  const run = async (): Promise<void> => {
    if (!ok()) return;
    const primed = await prime;
    const cache = getCache(), sid = getSid();
    if (!ok() || !cacheForStore(cache, sid)) return;
    const sc = resolveScope(cache, sid, host), key = viewsSnapKey(sid);
    if (hubsByDoc.get(doc)?.has(sc.key) || readL1(doc, cache, sc, key)) return;
    if (sc.key === sc0.key ? (primed && typeof cache.peekPage !== 'function') : ((await cache.getPage(key).catch(() => null)) || !ok() || hubsByDoc.get(doc)?.has(sc.key))) return;
    const gen = scopeGen(doc, sc.key);
    const api = createViewsApi(host.client ?? getDefaultImpClient(), () => sid, () => isOfflineNow(state, doc), host);
    try {
      const [cR, iR] = await fetchPair(doc, sc, api, ac.signal, false);
      if (ac.signal.aborted || isSyncAuth(state) || scopeGen(doc, sc.key) !== gen || resolveScope(getCache(), getSid(), host).key !== sc.key || hubsByDoc.get(doc)?.has(sc.key)) return;
      wrote = sc.key;
      writeCache(doc, cache, sc, key, { v: 2, saved_at_ms: Date.now(), classes: cR.classes, instances: iR.instances, rendered: {}, details: {} }, false, undefined);
    } catch (e) {
      if (isAuthErr(e)) { clearScope(doc, sc.key, true); void cache.handleAuthRequired?.().catch(() => {}); }
    }
  };
  timer = setTimeout(() => {
    timer = null;
    if (!ok()) return;
    if (typeof win?.requestIdleCallback === 'function') idleId = win.requestIdleCallback(() => { idleId = null; void run(); }, { timeout: 2_000 });
    else void run();
  }, Math.max(0, opts?.delayMs ?? 1_200));
  unref(timer);
  return stop;
}

export function acquireViewsHub(doc: Document, state: UiState, host: ViewsWidgetHost | undefined, consumerSignal: AbortSignal): ViewsHub {
  const getSid = (): string => host?.getStoreId?.() || state.sync?.peek().storeId || 'default';
  const key = resolveScope(resolveOfflineCache(host?.offlineCache), getSid(), host).key, map = docMap(hubsByDoc, doc);
  let e = map.get(key);
  if (!e) map.set(key, e = createHubEntry(doc, state, host, getSid));
  const cur = e; cur.refs++;
  consumerSignal.addEventListener('abort', () => { if (--cur.refs <= 0) { cur.dispose(); if (map.get(key) === cur) map.delete(key); } }, { once: true });
  return cur.hub;
}

const registeredExecStates = new WeakSet<object>();

function ensureViewsOpExecutor(st: ViewsOutboxState | null, host: ViewsWidgetHost | undefined, sig: AbortSignal): void {
  if (!st || registeredExecStates.has(st)) return;
  const reg = host?.registerActionExecutor ?? st.registerActionExecutor?.bind(st);
  if (!reg) return;
  registeredExecStates.add(st);
  const s = host?.signal ?? sig;
  reg(ACTION_VIEWS_OP, (entry, ctx) => execViewsOp({ ...host, state: st as unknown as UiState }, entry, ctx), s);
  s.addEventListener('abort', () => { registeredExecStates.delete(st); }, { once: true });
}

function createHubEntry(doc: Document, state: UiState, host: ViewsWidgetHost | undefined, getStoreId: () => string): HubEntry {
  const ac = new AbortController();
  const getCache = (): ViewsOfflineCacheLike | null => resolveOfflineCache(host?.offlineCache);
  const isOffline = (): boolean => isOfflineNow(state, doc);
  const client = host?.client ?? getDefaultImpClient();
  const directMode = isDirectStoreMode(client, host);
  const api = createViewsApi(client, getStoreId, isOffline, host);
  const curScope = (): ViewsScope => resolveScope(getCache(), getStoreId(), host);
  const outbox = resolveViewsOutbox(state, host);
  const obMaps = getObMaps(outbox), idMap = obMaps.ids;
  const resolveInstanceId = (id: string): string => idMap.get(id) ?? id;
  ensureViewsOpExecutor(outbox, host, ac.signal);
  let rendered: Record<string, ViewRenderResp> = {}, details: Record<string, ViewClassGetResp> = {};
  let overlaysCache: Record<string, ViewsOverlaySnapshot> = {};
  let lastDataSig = '', lastPersistedSig = '', lastDegSig = '', lastObSig = '', createDraft = '', epoch = 0, seenScope = curScope(), overlaySeq = 0, instMutGen = 0;
  let baseInstances: readonly ViewInstanceRecord[] = [];
  const instOverlays = new Map<string, { token: number; fn: (c: ViewInstanceRecord | null) => ViewInstanceRecord | null; done: Promise<void>; resolve: () => void }>();
  type OvKind = 'ann' | 'sf' | 'rec';
  type SeenOp = { readonly p: NonNullable<ReturnType<typeof parseViewsOp>>; readonly sent: boolean; readonly status: OutboxEntry['status']; readonly entry: OutboxEntry };
  const committedInst = new Map<string, { gen: number; rec: ViewInstanceRecord }>();
  const committedOps = new Set<string>(), dirtyOv = new Set<string>(), ovQueued = new Set<string>();
  const ovInflight = new Map<string, Promise<void>>(), ovGen = new Map<string, number>(), settlingOv = new Map<string, OutboxEntry[]>();
  let seenPendingOps = new Map<string, SeenOp>(), seenObSid = getStoreId();
  const project = (): readonly ViewInstanceRecord[] => {
    const withOb: readonly ViewInstanceRecord[] = outbox
      ? projectInstancesWithOutbox(baseInstances, outbox.outbox.peek(), getStoreId(), resolveInstanceId)
      : baseInstances;
    if (!instOverlays.size) return withOb;
    const out: ViewInstanceRecord[] = [], seen = new Set<string>();
    for (const r of withOb) {
      const ov = instOverlays.get(r.instance.id);
      if (!ov) { out.push(r); continue; }
      seen.add(r.instance.id); const n = ov.fn(r); if (n) out.push(n);
    }
    for (const [id, ov] of instOverlays) if (!seen.has(id)) { const n = ov.fn(null); if (n) out.push(n); }
    return out;
  };
  const snap = signal<ViewsSnapshot>({
    classes: [], instances: project(), loading: !isSyncAuth(state), hydrated: false, fromCache: false,
    stale: false, offline: isOffline(), error: null, seq: 0, rev: 0,
  });
  const patch = (p: Partial<ViewsSnapshot>): void => { const c = snap.peek(); snap.value = { ...c, ...p, rev: c.rev + 1 }; };
  const overlayRev = signal(0);
  const outboxRev = signal(0);
  const bumpOverlay = (): void => { overlayRev.value = overlayRev.peek() + 1; };
  const bumpOutbox = (): void => { outboxRev.value = outboxRev.peek() + 1; };
  const knownIds = (): Set<string> => {
    const c = snap.peek(), ids = new Set(c.classes.map((x) => x.class.id));
    for (const r of baseInstances) ids.add(r.instance.id);
    for (const r of c.instances) ids.add(r.instance.id);
    return ids;
  };
  const pruneRendered = (cls: readonly ViewClassRecord[], insts: readonly ViewInstanceRecord[]): boolean => {
    const next = filterCacheableRendered(rendered, cls, insts, details);
    if (Object.keys(next).length === Object.keys(rendered).length) return false;
    rendered = next;
    return true;
  };
  const applyCache = (raw: unknown, stale: boolean): boolean => {
    const p = parseCachedPayload(raw);
    if (!p) return false;
    details = { ...p.details, ...details };
    rendered = { ...p.rendered, ...rendered };
    pruneRendered(p.classes, p.instances);
    if (p.overlays) overlaysCache = { ...p.overlays, ...overlaysCache };
    lastDataSig = catalogSig(p.classes, p.instances);
    if (!stale) lastPersistedSig = lastDataSig;
    baseInstances = p.instances;
    patch({ classes: p.classes, instances: project(), hydrated: true, fromCache: true, stale: stale || isOffline(), loading: false, error: null });
    return true;
  };
  const seedL1 = (): boolean => {
    if (isSyncAuth(state)) return false;
    const sc = curScope(), hit = readL1(doc, getCache(), sc, viewsSnapKey(sc.storeId));
    return hit ? applyCache(hit.payload, hit.stale) : false;
  };
  let cacheReadDone = seedL1(), inflight: Promise<void> | null = null, queuedForce = false, loadAc: AbortController | null = null;
  const renderInflight = new Map<string, SharedFlight<ViewRenderResp>>();

  const persist = (): void => {
    const cache = getCache(), sc = curScope(), cur = snap.peek();
    if (ac.signal.aborted || isSyncAuth(state) || !cur.hydrated || !cacheForStore(cache, sc.storeId)) return;
    lastPersistedSig = cur.stale ? '' : catalogSig(cur.classes, baseInstances);
    pruneRendered(cur.classes, baseInstances);
    writeCache(doc, cache, sc, viewsSnapKey(sc.storeId), {
      v: 2, saved_at_ms: Date.now(), classes: cur.classes, instances: baseInstances,
      rendered: trimRecordLru(rendered, MAX_CACHED_RENDERED), details: trimRecordLru(details, MAX_CACHED_DETAILS),
      ...(Object.keys(overlaysCache).length ? { overlays: trimRecordLru(overlaysCache, MAX_CACHED_DETAILS) } : {}),
    }, cur.stale, cur.seq > 0 ? cur.seq : undefined);
  };
  const resetTransient = (): void => {
    loadAc?.abort(); loadAc = null;
    for (const fl of renderInflight.values()) fl.ac.abort();
    renderInflight.clear();
    for (const ov of instOverlays.values()) ov.resolve();
    instOverlays.clear(); committedInst.clear(); createDraft = '';
  };
  const wipe = (scopeKey: string, notifyAuth: boolean, loading: boolean, error: string | null = null): void => {
    epoch++; queuedForce = false; inflight = null; resetTransient();
    baseInstances = []; rendered = {}; details = {}; overlaysCache = {}; lastDataSig = ''; lastPersistedSig = ''; lastDegSig = ''; lastObSig = ''; cacheReadDone = false;
    seenPendingOps.clear(); committedOps.clear(); settlingOv.clear(); dirtyOv.clear(); ovQueued.clear(); ovInflight.clear(); ovGen.clear();
    idMap.clear(); obMaps.vers.clear(); obMaps.done.clear();
    clearScope(doc, scopeKey, true);
    if (notifyAuth) { const c = getCache(); c?.clearMemory?.(); void c?.handleAuthRequired?.().catch(() => {}); }
    patch({ classes: [], instances: [], loading, hydrated: false, fromCache: false, stale: false, offline: isOffline(), error });
  };
  const hydrateIdb = async (ep: number, sc: ViewsScope): Promise<void> => {
    const cache = getCache();
    if (cacheReadDone || !cacheForStore(cache, sc.storeId)) { if (cache) cacheReadDone = true; return; }
    cacheReadDone = true;
    const g0 = instMutGen, hit = await cache.getPage(viewsSnapKey(getStoreId())).catch(() => null);
    if (!ac.signal.aborted && epoch === ep && instMutGen === g0 && hit && !isSyncAuth(state) && (!snap.peek().hydrated || snap.peek().fromCache)) {
      applyCache(hit.payload, Boolean(hit.stale));
    }
  };
  const isCatalogFresh = (cache: ViewsOfflineCacheLike | null, sid: string): boolean => {
    const fn = (cache as (ViewsOfflineCacheLike & { readonly isUrlFresh?: (u: string) => boolean }) | null)?.isUrlFresh;
    if (typeof fn !== 'function') return false;
    const q = sid && sid !== 'default' ? `store_id=${enc(sid)}&` : '';
    try { return fn(`${CLS_API}?${q}include_trashed=true&limit=200`) && fn(`${API}instances?${q}limit=200`); } catch { return false; }
  };
  const refresh = async (opts?: { readonly force?: boolean }): Promise<void> => {
    if (ac.signal.aborted || isSyncAuth(state)) return;
    if (inflight) { if (opts?.force) queuedForce = true; return inflight; }
    const ep = epoch, sc = curScope(), force = Boolean(opts?.force);
    const job: Promise<void> = (async () => {
      const idb = hydrateIdb(ep, sc);
      if (isOffline()) {
        await idb;
        if (!ac.signal.aborted && epoch === ep) patch({ loading: false, offline: true, stale: snap.peek().hydrated, error: null });
        return;
      }
      const c0 = snap.peek();
      if (!force && c0.hydrated && !c0.stale && committedInst.size === 0 && isCatalogFresh(getCache(), sc.storeId)) {
        if (c0.loading || c0.fromCache || c0.error !== null) patch({ loading: false, fromCache: false, stale: false, offline: false, error: null });
        return;
      }
      if (!c0.hydrated && (!c0.loading || c0.error !== null)) patch({ loading: true, error: null });
      loadAc?.abort();
      const lac = loadAc = new AbortController(), onAb = (): void => lac.abort(), g0 = instMutGen;
      ac.signal.addEventListener('abort', onAb, { once: true });
      try {
        const mr = ((state as { readonly spaces?: { readonly peek?: () => readonly unknown[] } }).spaces?.peek?.()?.[1]
          || doc.defaultView?.location?.search?.includes('store='))
          ? await (await import('./views_dashboard.js')).maybeFetchMultiSpaceViewsFromApi({ doc, state, client, isOffline, ...(host ? { host } : {}), force: force || committedInst.size > 0, signal: lac.signal })
          : null;
        if (ac.signal.aborted || lac.signal.aborted || epoch !== ep) return;
        const [cR, iR] = mr ? [{ classes: mr.classes, truncated: false }, { instances: mr.instances, truncated: false }] : await fetchPair(doc, sc, api, lac.signal, force || committedInst.size > 0);
        const degradedStores: readonly ViewsDegradedStore[] = mr?.degradedStores ?? [];
        if (ac.signal.aborted || lac.signal.aborted || epoch !== ep) return;
        let next = [...iR.instances];
        if (committedInst.size) {
          const seen = new Set<string>();
          next = next.map((r) => { const c = committedInst.get(r.instance.id); if (!c || c.gen <= g0) return r; seen.add(r.instance.id); return c.rec; });
          for (const [id, c] of [...committedInst]) { if (c.gen <= g0) committedInst.delete(id); else if (!seen.has(id)) next.push(c.rec); }
        }
        baseInstances = next;
        const pruned = pruneRendered(cR.classes, next);
        const off = isOffline(), sig = catalogSig(cR.classes, next), degSig = degradedStores.map((d) => `${d.storeId}:${d.status}`).join(','), cur = snap.peek();
        if (pruned || !(cur.hydrated && sig === lastDataSig && degSig === lastDegSig && !cur.loading && !cur.fromCache && !cur.stale && cur.offline === off && cur.error === null)) {
          lastDataSig = sig;
          lastDegSig = degSig;
          patch({ classes: cR.classes, instances: project(), ...(degradedStores.length || cur.degradedStores?.length ? { degradedStores } : {}), loading: false, hydrated: true, fromCache: false, stale: false, offline: off, error: null, seq: cur.seq + 1 });
        }
        if (pruned || sig !== lastPersistedSig) persist();
      } catch (e) {
        if (ac.signal.aborted || epoch !== ep || isAbortError(e)) return;
        if (isAuthErr(e)) { wipe(sc.key, true, false, formatErrorMessage(e)); return; }
        await idb;
        if (ac.signal.aborted || epoch !== ep) return;
        const off = isOffline();
        patch({ loading: false, offline: off, stale: snap.peek().hydrated, error: off ? null : formatErrorMessage(e) });
      } finally { ac.signal.removeEventListener('abort', onAb); if (loadAc === lac) loadAc = null; }
    })().finally(() => {
      if (inflight === job) { inflight = null; if (queuedForce && !ac.signal.aborted && epoch === ep) { queuedForce = false; void refresh({ force: true }); } }
    });
    return inflight = job;
  };

  const upsertClass = (rec: ViewClassRecord): void => {
    const cur = snap.peek(), i = cur.classes.findIndex((c) => c.class.id === rec.class.id);
    const classes = i >= 0 ? cur.classes.map((c, j) => (j === i ? rec : c)) : [...cur.classes, rec];
    pruneRendered(classes, baseInstances);
    lastDataSig = catalogSig(classes, baseInstances); patch({ classes, hydrated: true, error: null }); persist();
  };
  const upsertInstance = (rec: ViewInstanceRecord): void => {
    const id = rec.instance.id, i = baseInstances.findIndex((r) => r.instance.id === id);
    baseInstances = i >= 0 ? baseInstances.map((r, j) => (j === i ? rec : r)) : [...baseInstances, rec];
    committedInst.delete(id); evictOldest(committedInst, 128); committedInst.set(id, { gen: ++instMutGen, rec });
    pruneRendered(snap.peek().classes, baseInstances);
    lastDataSig = catalogSig(snap.peek().classes, baseInstances); patch({ instances: project(), hydrated: true, error: null }); persist();
  };
  const overlayInstance = (id: string, fn: (c: ViewInstanceRecord | null) => ViewInstanceRecord | null): ViewInstanceOverlayHandle => {
    const ep = epoch, prev = instOverlays.get(id), token = ++overlaySeq;
    let resolve = (): void => {};
    instOverlays.set(id, { token, fn, done: new Promise<void>((r) => { resolve = r; }), resolve });
    prev?.resolve(); patch({ instances: project() }); bumpOverlay();
    const rel = (): boolean => {
      const c = instOverlays.get(id);
      if (!c || c.token !== token) return false;
      instOverlays.delete(id); c.resolve(); return true;
    };
    return {
      commit(r) { rel(); if (epoch === ep && !ac.signal.aborted) { upsertInstance(r); bumpOverlay(); } },
      rollback() { if (rel() && epoch === ep) { patch({ instances: project() }); bumpOverlay(); } },
    };
  };
  const waitInstance = async (id: string): Promise<void> => {
    for (let ov = instOverlays.get(id); ov && !ac.signal.aborted; ov = instOverlays.get(id)) await ov.done;
  };
  const dropKey = <T>(m: Record<string, T>, k: string): Record<string, T> => { const n = { ...m }; delete n[k]; return n; };
  const evictCached = (cid: string, iids: readonly string[] = []): boolean => {
    let ch = false;
    if (cid && cid in details) { details = dropKey(details, cid); ch = true; }
    if (cid || iids.length) {
      const nr = { ...rendered };
      for (const rk of Object.keys(nr)) {
        if ((cid && rk.startsWith(`c:${cid}:`)) || iids.some((id) => rk.startsWith(`i:${id}:`))) { delete nr[rk]; ch = true; }
      }
      if (ch) rendered = nr;
    }
    return ch;
  };
  const purgeDeletedArtifacts = (p: {
    readonly classId?: string;
    readonly slug?: string;
    readonly evictClassId?: string;
    readonly instanceIds?: readonly string[];
  }): number => {
    const cid = p.classId?.trim() || '', ecid = p.evictClassId?.trim() || cid;
    const iids = (p.instanceIds ?? []).map((x) => x.trim()).filter(Boolean);
    if (evictCached(ecid, iids)) persist();
    let cleared = 0;
    const { prefixes, exact } = deletedViewLocalTargets({
      ...(cid && { classId: cid }),
      ...(p.slug && { slug: p.slug }),
      ...(iids.length && { instanceIds: iids }),
    });
    const ownNs = ['', ...'catalog,host,dashboard,page'.split(',').map((k) => `widget:views.${k}:`)];
    const rootState = host?.state ?? state;
    for (const target of new Set<UiState>([rootState, state])) {
      const sweep = target.clearLocalPrefix;
      if (typeof sweep !== 'function') continue;
      for (const ns of target === rootState ? ownNs : ['']) {
        for (const sc of ['persisted', 'transient'] as const) {
          for (const pfx of prefixes) cleared += sweep.call(target, sc, ns + pfx);
          for (const key of exact) cleared += sweep.call(target, sc, ns + key, true);
        }
      }
    }
    return cleared;
  };
  const cacheHit = <T>(m: Record<string, T>, k: string, force?: boolean, nocache?: boolean): T | undefined => {
    const hit = nocache ? undefined : m[k];
    if (isOffline()) { if (hit) return hit; throw new ViewsApiError('E_OFFLINE_CACHE_MISS', 'Offline cache miss.'); }
    return hit && !force ? hit : undefined;
  };
  const putCache = <T>(m: Record<string, T>, k: string, v: T, max: number): Record<string, T> => {
    const n = { ...m }; delete n[k]; n[k] = v; return trimRecordLru(n, max);
  };
  const onReadErr = (e: unknown, ep: number, evict: () => boolean): void => {
    if (epoch !== ep || ac.signal.aborted) return;
    if (isAuthErr(e)) wipe(curScope().key, true, false, formatErrorMessage(e));
    else { const st = viewErrorStatus(e); if ((st === 403 || st === 404) && evict()) persist(); }
  };
  const fetchRender = async (
    req: ViewRenderReq,
    key: string,
    sig: AbortSignal,
    o?: { readonly force?: boolean; readonly nocache?: boolean },
  ): Promise<ViewRenderResp> => {
    const nocache = Boolean(o?.nocache), force = Boolean(o?.force);
    const hit = cacheHit(rendered, key, force, nocache);
    if (hit) return hit;
    if (nocache && sig.aborted) throw abortErr();
    const ep = epoch;
    const run = (s: AbortSignal): Promise<ViewRenderResp> =>
      api.renderView(req, s, force || nocache ? { force: true } : undefined).then((res) => {
        if (epoch === ep && !ac.signal.aborted) {
          const ok = isRenderEntryCacheable(key, res, snap.peek().classes, baseInstances, details, req);
          if (ok && !nocache) { rendered = putCache(rendered, key, res, MAX_CACHED_RENDERED); persist(); }
          else if (!ok && key in rendered) { rendered = dropKey(rendered, key); persist(); }
        }
        return res;
      }, (e: unknown) => {
        onReadErr(e, ep, () => (key in rendered ? (rendered = dropKey(rendered, key), true) : false));
        throw e;
      });
    return nocache ? run(sig) : joinFlight(renderInflight, key, sig, force, run);
  };
  const fetchDetail = async (
    id: string, sig: AbortSignal, o?: { readonly force?: boolean; readonly fetch?: (path: string, init?: RequestInit) => Promise<Response> },
  ): Promise<ViewClassGetResp> => {
    const hit = cacheHit(details, id, o?.force);
    if (hit) return hit;
    const ep = epoch;
    let res: ViewClassGetResp;
    try {
      if (!directMode && o?.fetch) {
        const r = await o.fetch(viewsClassDetailUrl(id, getStoreId()), {
          headers: { accept: 'application/json', ...(o.force && { 'x-imp-force-revalidate': '1' }) },
          signal: sig,
        });
        if (!r.ok) throw Object.assign(new Error(`HTTP ${r.status}`), { status: r.status });
        res = (await r.json()) as ViewClassGetResp;
      } else res = await api.getClass(id, { includeRevisions: true, ...(o?.force && { force: true }) }, sig);
    } catch (e) {
      onReadErr(e, ep, () => evictCached(id, baseInstances.filter((r) => r.instance.class_id === id).map((r) => r.instance.id)));
      throw e;
    }
    if (epoch === ep && !ac.signal.aborted) {
      details = putCache(details, id, res, MAX_CACHED_DETAILS);
      pruneRendered(snap.peek().classes, baseInstances);
      persist();
    }
    return res;
  };

  const hasDelta = typeof host?.subscribeStoreDelta === 'function';
  const hasScopedDelta = !hasDelta && typeof host?.subscribeScopedDelta === 'function';
  let seenEp = state.sync?.peek().storeEpoch ?? 0, seenPhase = state.sync?.peek().phase;
  let seenAuth = isSyncAuth(state), seenOff = isOffline(), dirty = false, sseTimer: ReturnType<typeof setTimeout> | null = null;
  const onRoute = (v?: string): boolean => v === undefined || v === 'views' || v.startsWith('v_');
  const isVis = (v = host?.view?.peek()): boolean => onRoute(v) && doc.visibilityState !== 'hidden';
  const kick = (vis = isVis()): void => {
    if (!vis) { dirty = true; return; }
    dirty = false;
    if (sseTimer !== null) clearTimeout(sseTimer);
    sseTimer = setTimeout(() => { sseTimer = null; if (!ac.signal.aborted && !isOffline()) void refresh({ force: true }); }, 160);
    unref(sseTimer);
  };
  const syncOff = (): void => {
    const off = isOffline();
    if (off !== seenOff) { seenOff = off; patch({ offline: off, stale: off ? snap.peek().hydrated : snap.peek().stale }); bumpOutbox(); if (!off) { kick(); flushDirtyOv(); } }
  };
  const onDelta = (ev: ViewsStoreDeltaEvent | import('@imp/core/widgets').ScopedDeltaEvent): void => {
    if (!ac.signal.aborted && !(ev.kind === 'delta' && ev.storeId && ev.storeId !== getStoreId()) && isViewsRelevantDelta(ev, knownIds())) {
      if (ev.kind === 'delta') {
        let dirtyPages = false;
        const str = (p: Record<string, unknown> | undefined, k: string): string => (typeof p?.[k] === 'string' ? (p[k] as string) : '');
        for (const op of ev.ops) {
          if (op.kind !== 'emit_event') continue;
          const p = op.payload, ek = op.eventKind;
          if (ek === 'view.class.deleted') {
            dirtyPages = true;
            const cid = str(p, 'class_id'), slug = str(p, 'slug');
            const casc = Array.isArray(p?.['cascaded_instance_ids']) ? p['cascaded_instance_ids'].filter((x): x is string => typeof x === 'string') : [];
            purgeDeletedArtifacts({ ...(p?.['lifecycle'] === 'deleted' ? { classId: cid, slug } : { evictClassId: cid }), instanceIds: casc });
          } else if (ek === 'view.instance.deleted') {
            dirtyPages = true;
            const iid = str(p, 'instance_id');
            if (p?.['lifecycle'] === 'closed' && iid) purgeDeletedArtifacts({ instanceIds: [iid] });
          } else if (/^view\.(class\.restored|instance\.(restored|moved)|journal\.recovered)$/.test(ek) || (ek === 'view.instance.created' && p?.['surface'] === 'page')) {
            dirtyPages = true;
          }
        }
        if (dirtyPages && !isOffline()) void host?.refreshPages?.().catch(() => {});
      }
      kick();
    }
  };
  const stopDelta = hasDelta
    ? host!.subscribeStoreDelta!(onDelta, ac.signal)
    : hasScopedDelta
      ? host!.subscribeScopedDelta!({
          prefixes: [...VIEW_ID_PFX, 'view:', 'view_', 'imp:view:'],
          excludePrefixes: NOISE_ID_PFX,
          tags: [...VIEW_NODE_TAGS, 'imp:view', ...VIEW_TAG_PFX],
          tables: ['plugins'],
          edgeKinds: [...VIEW_EDGE_KINDS],
          eventKinds: ['view.', 'block_catalog.updated', 'table.'],
        }, onDelta, ac.signal)
      : null;
  const matchTarget = (p: { readonly targetId: string }, id: string, rid = resolveInstanceId(id)): boolean =>
    p.targetId === id || p.targetId === rid || resolveInstanceId(p.targetId) === rid;
  const assertClassWritable = (classId: string | undefined): string | undefined => {
    if (!classId) return undefined;
    const rec = snap.peek().classes.find((c) => c.class.id === classId || c.class.slug === classId);
    if (rec && isClassTainted(rec.class)) throw new ViewsApiError(ERR_TAINT_BLOCKED, `${ERR_TAINT_BLOCKED}: '${rec.class.id}' is read-only.`);
    return rec?.class.id ?? classId;
  };
  const instClassId = (id: string): string | undefined =>
    snap.peek().instances.find((r) => r.instance.id === id || r.instance.id === resolveInstanceId(id))?.instance.class_id;
  const scanTarget = (id: string) => {
    const deps: string[] = [];
    let chain: string | undefined, last: OutboxEntry | undefined, lastP: ReturnType<typeof parseViewsOp> = null;
    if (!outbox) return { deps, chain, last, lastP };
    const sid = getStoreId(), rid = resolveInstanceId(id);
    for (const e of outbox.outbox.peek()) {
      if (e.storeId !== sid || e.status === 'acked') continue;
      const p = parseViewsOp(e);
      if (p && matchTarget(p, id, rid)) { deps.push(e.clientOpId); last = e; lastP = p; if (p.op === 'inst.create') chain = e.clientOpId; }
    }
    return { deps, chain, last, lastP };
  };
  const setCachedOverlays = (classId: string, p: Partial<ViewsOverlaySnapshot>): void => {
    overlaysCache = { ...overlaysCache, [classId]: { ...overlaysCache[classId], ...p } };
    persist();
  };
  const enqueueOp = async (
    op: ViewsOpKind, targetId: string, body: JsonObject,
    opts?: { readonly opId?: string; readonly classId?: string; readonly snapshot?: JsonObject; readonly label?: string; readonly coalesceKey?: string; readonly extraDeps?: readonly string[]; readonly chainFromOp?: string },
  ): Promise<OutboxEntry | null> => {
    if (!outbox) return null;
    const classId = assertClassWritable(opts?.classId);
    const { deps, chain } = scanTarget(targetId);
    const allDeps = [...new Set([...deps, ...(opts?.extraDeps ?? [])])], chainOp = opts?.chainFromOp ?? chain;
    return outbox.enqueue({
      ...(opts?.opId && { clientOpId: opts.opId }), door: 'two-way', ops: [],
      ...(allDeps.length && { dependsOn: allDeps }), ...(opts?.coalesceKey && { coalesceKey: opts.coalesceKey }), ...(opts?.label && { label: opts.label }),
      action: { kind: ACTION_VIEWS_OP, payload: { op, targetId, body, ...(classId && { classId }), ...(opts?.snapshot && { snapshot: opts.snapshot }), ...(chainOp && { chainFromOp: chainOp }) } },
    });
  };
  const enqueueCreate = (req: ViewInstanceCreateReq, snapshot: ViewInstanceRecord, label: string, opId = mintClientOpId()): Promise<OutboxEntry | null> => {
    const d = req.clone_from_instance_id ? scanTarget(req.clone_from_instance_id) : { deps: [], chain: undefined };
    return enqueueOp('inst.create', snapshot.instance.id, req as unknown as JsonObject, {
      opId, classId: req.class_id, snapshot: snapshot as unknown as JsonObject, label,
      ...(d.deps.length && { extraDeps: d.deps }), ...(d.chain && { chainFromOp: d.chain }),
    });
  };
  const foldKey = (op: 'inst.move' | 'inst.select', tag: 'mv' | 'sel', id: string) => {
    const { last, lastP } = scanTarget(id);
    const canFold = Boolean(last && lastP?.op === op && last.coalesceKey && last.status === 'queued' && !last.attempts && !last.needsProbe);
    const tid = canFold ? lastP!.targetId : id;
    const coalesceKey = canFold ? last!.coalesceKey! : `vw:${tag}:${tid}${last ? `:${last.clientOpId}` : ''}`;
    return { canFold, last, lastP, tid, coalesceKey };
  };
  const enqueueMove = async (req: ViewInstanceMoveReq, label = 'Move view', extraDeps?: readonly string[]): Promise<OutboxEntry | null> => {
    if (!outbox) return null;
    const cid = assertClassWritable(instClassId(req.instance_id)), { canFold, last, lastP, tid, coalesceKey } = foldKey('inst.move', 'mv', req.instance_id);
    const body = canFold ? mergeMoveBodies(lastP!.body, req as unknown as JsonObject) : (req as unknown as JsonObject);
    const ed = extraDeps?.length ? (canFold ? filterAcyclicDeps(outbox.outbox.peek(), last!.clientOpId, extraDeps) : extraDeps) : undefined;
    return enqueueOp('inst.move', tid, body, { ...(cid && { classId: cid }), label, coalesceKey, ...(ed?.length && { extraDeps: ed }) });
  };
  const enqInst = (op: 'inst.update' | 'inst.select' | 'inst.delete', id: string, req: unknown, label: string, extra?: { readonly snapshot?: JsonObject; readonly coalesceKey?: string }) => {
    const cid = instClassId(id);
    return enqueueOp(op, id, req as JsonObject, { ...(cid && { classId: cid }), label, ...extra });
  };
  const OV_META: Readonly<Record<OvKind, readonly [keyof ViewsOverlaySnapshot, string, 'vann_' | 'vsf_' | 'vrec_', string, string]>> = {
    ann: ['annotations', 'annotation', 'vann_', 'annotation_id', 'annotations'],
    sf: ['saved_filters', 'saved_filter', 'vsf_', 'filter_id', 'saved-filters'],
    rec: ['records', 'record', 'vrec_', 'record_id', 'records'],
  };
  const enqOvSave = (k: OvKind, req: JsonObject, label: string, extra?: JsonObject) => {
    const [, wk, pfx, idKey] = OV_META[k], opId = mintClientOpId(), id = (typeof req[idKey] === 'string' && req[idKey]) || viewsTempId(pfx, opId), now = Date.now();
    const iid = typeof req['instance_id'] === 'string' ? req['instance_id'] : undefined, d = iid ? scanTarget(iid) : { deps: [], chain: undefined };
    return enqueueOp(`${k}.save`, id, { ...req, [idKey]: id }, {
      opId, classId: String(req['class_id'] ?? ''), label,
      snapshot: { node_version: 0, owner: '', [wk]: { ...req, ...extra, id, lifecycle: 'active', created_at_ms: now, updated_at_ms: now } },
      ...(d.deps.length && { extraDeps: d.deps }), ...(d.chain && { chainFromOp: d.chain }),
    });
  };
  const enqOvDel = (k: OvKind, id: string, classId: string, req: unknown) =>
    enqueueOp(`${k}.delete`, id, req as JsonObject, { classId, label: `Delete ${OV_META[k][1].replace('_', ' ')}` });
  const commitBadgeFor = (id: string): CommitBadge | null =>
    outbox ? resolveViewsCommitBadge(outbox.outbox.peek(), getStoreId(), (p) => matchTarget(p, id), isOffline()) : null;
  const classCommitBadge = (cid: string): CommitBadge | null =>
    outbox ? resolveViewsCommitBadge(outbox.outbox.peek(), getStoreId(), (p) => p.classId === cid, isOffline()) : null;
  const projectOverlays = <T>(kind: OvKind, cid: string, base: readonly T[], idOf: (x: T) => string): T[] => {
    if (!outbox) return [...base];
    const held = settlingOv.get(`${kind}\0${cid}`), ob = outbox.outbox.peek();
    return projectOverlaysWithOutbox(kind, cid, base, held?.length ? [...held, ...ob] : ob, getStoreId(), idOf);
  };
  const refreshOverlay = (cid: string, k: OvKind): void => {
    const key = `${k}\0${cid}`;
    if (ac.signal.aborted || isSyncAuth(state)) return;
    if (isOffline()) { dirtyOv.add(key); return; }
    if (ovInflight.has(key)) { ovQueued.add(key); return; }
    dirtyOv.delete(key); ovQueued.delete(key);
    const ep = epoch, g0 = ovGen.get(key) ?? 0, [lk, , , , seg] = OV_META[k];
    const sid = getStoreId(), qs = new URLSearchParams({ ...(sid && sid !== 'default' && { store_id: sid }), limit: '100', class_id: cid });
    const reqP = directMode
      ? (k === 'ann' ? api.listAnnotations({ class_id: cid, limit: 100 }, ac.signal) : k === 'sf' ? api.listSavedFilters({ class_id: cid, limit: 100 }, ac.signal) : api.listRecords({ class_id: cid, limit: 100 }, ac.signal)) as unknown as Promise<Record<string, unknown>>
      : client.json<Record<string, unknown>>(`${API}${seg}?${qs.toString()}`, { signal: ac.signal, headers: { 'x-imp-force-revalidate': '1' } });
    const job = reqP.then((res) => {
      if (ac.signal.aborted || epoch !== ep || isSyncAuth(state)) return;
      if ((ovGen.get(key) ?? 0) !== g0) { ovQueued.add(key); return; }
      const list = res[lk];
      if (Array.isArray(list)) {
        if (!ovQueued.has(key)) settlingOv.delete(key);
        setCachedOverlays(cid, { [lk]: list } as Partial<ViewsOverlaySnapshot>);
        bumpOutbox();
      }
    }, (e: unknown) => {
      if (ac.signal.aborted || epoch !== ep || isAbortError(e)) return;
      if (isAuthErr(e)) { wipe(curScope().key, true, false, formatErrorMessage(e)); return; }
      dirtyOv.add(key);
    }).finally(() => {
      if (ovInflight.get(key) === job) ovInflight.delete(key);
      if (ovQueued.delete(key) && !ac.signal.aborted && epoch === ep && !isSyncAuth(state)) refreshOverlay(cid, k);
    });
    ovInflight.set(key, job);
  };
  function flushDirtyOv(): void {
    for (const key of [...dirtyOv]) {
      const i = key.indexOf('\0');
      refreshOverlay(key.slice(i + 1), key.slice(0, i) as OvKind);
    }
  }
  const holdOv = (key: string, e: OutboxEntry): void => {
    settlingOv.set(key, [...(settlingOv.get(key) ?? []).filter((x) => x.clientOpId !== e.clientOpId), { ...e, status: 'queued', dependsOn: [] }]);
  };

  const opListener: ViewsOpListener = {
    onCommitted(sid, entry, p, body) {
      if (ac.signal.aborted || sid !== getStoreId() || !p) return;
      if (committedOps.size > 256) committedOps.clear();
      committedOps.add(entry.clientOpId);
      if (p.op.startsWith('inst.')) {
        const rec = (isPlainObject(body['record']) ? body['record'] : body) as unknown as ViewInstanceRecord;
        if (isPlainObject(rec) && isPlainObject(rec.instance)) {
          upsertInstance(rec);
          if (rec.instance.lifecycle === 'closed') purgeDeletedArtifacts({ instanceIds: [rec.instance.id] });
          if (rec.instance.surface === 'page' || p.op === 'inst.move' || p.op === 'inst.delete') void host?.refreshPages?.().catch(() => {});
        } else if (!isOffline()) void refresh({ force: true });
        return;
      }
      const gk = p.op.split('.')[0] as OvKind, k = OV_META[gk];
      if (!p.classId || !k) return;
      const key = `${gk}\0${p.classId}`;
      ovGen.set(key, (ovGen.get(key) ?? 0) + 1);
      const held = settlingOv.get(key);
      if (held) {
        const rem = held.filter((x) => parseViewsOp(x)?.targetId !== p.targetId);
        if (rem.length) settlingOv.set(key, rem); else settlingOv.delete(key);
      }
      const [lk, ik] = k, cur = ((overlaysCache[p.classId]?.[lk] ?? []) as unknown as readonly Record<string, Record<string, unknown>>[]);
      const item = isPlainObject(body['item']) ? (body['item'] as Record<string, Record<string, unknown>>) : null;
      if (!p.op.endsWith('.delete') && !item) { holdOv(key, entry); refreshOverlay(p.classId, gk); bumpOutbox(); return; }
      const next = p.op.endsWith('.delete') ? cur.filter((x) => x[ik]?.['id'] !== p.targetId) : [...cur.filter((x) => x[ik]?.['id'] !== item![ik]?.['id']), item!];
      setCachedOverlays(p.classId, { [lk]: next } as Partial<ViewsOverlaySnapshot>);
      bumpOutbox();
    },
    onConflict(sid, entry) {
      if (ac.signal.aborted || sid !== getStoreId()) return;
      const p = parseViewsOp(entry), gk = p?.op.split('.')[0] as OvKind | undefined;
      if (p?.classId && gk && OV_META[gk]) refreshOverlay(p.classId, gk);
      else void refresh({ force: true });
    },
  };
  opListeners.add(opListener);

  const stopOutbox = outbox ? effect(() => {
    const entries = outbox.outbox.value, sid = getStoreId();
    if (sid !== seenObSid) { seenPendingOps.clear(); settlingOv.clear(); seenObSid = sid; }
    let sig = '', needRef = false;
    const curPend = new Map<string, SeenOp>(), ackedIds = new Set<string>(), needOv = new Set<string>();
    const markSettled = (info: SeenOp, hold: boolean): void => {
      const { p } = info;
      if (p.op.startsWith('inst.')) { needRef = true; return; }
      const gk = p.op.split('.')[0] as OvKind;
      if (!p.classId || !OV_META[gk]) return;
      const key = `${gk}\0${p.classId}`;
      if (hold) holdOv(key, info.entry);
      needOv.add(key);
    };
    for (const e of entries) {
      if (e.storeId !== sid || e.action?.kind !== ACTION_VIEWS_OP) continue;
      if (e.status === 'acked') {
        ackedIds.add(e.clientOpId);
        const prev = seenPendingOps.get(e.clientOpId);
        if (prev && !committedOps.has(e.clientOpId)) markSettled(prev, true);
      } else {
        const p = parseViewsOp(e);
        if (p) {
          const sent = Boolean(seenPendingOps.get(e.clientOpId)?.sent || e.status === 'inflight' || e.status === 'unknown' || e.attempts > 0 || e.needsProbe);
          curPend.set(e.clientOpId, { p, sent, status: e.status, entry: e });
        }
      }
      sig += `${e.clientOpId}:${e.status}:${e.attempts}:${+Boolean(e.needsProbe)}:${JSON.stringify(e.action.payload)}|`;
    }
    for (const [id, prev] of seenPendingOps) {
      if (curPend.has(id) || ackedIds.has(id) || committedOps.has(id)) continue;
      if (prev.sent && prev.status !== 'conflict' && prev.status !== 'failed') {
        markSettled(prev, prev.status !== 'unknown' && !isOffline() && !isSyncAuth(state));
      }
    }
    seenPendingOps = curPend;
    if (sig === lastObSig) return;
    lastObSig = sig;
    patch({ instances: project() }); bumpOverlay(); bumpOutbox();
    if (needRef) { if (!isOffline()) void refresh({ force: true }); else dirty = true; }
    for (const key of needOv) {
      const i = key.indexOf('\0');
      refreshOverlay(key.slice(i + 1), key.slice(0, i) as OvKind);
    }
  }, { lane: 'P0' }) : null;

  const stopPurge = onCrossTabPurge((t) => { purgeDoc(doc, t); const sc = curScope(); if (matchesPurge(t, sc)) wipe(sc.key, false, false); }, ac.signal);
  const stopSync = effect(() => {
    const s = state.sync?.value, av = host?.view?.value, ep = s?.storeEpoch ?? 0, ph = s?.phase;
    if (s?.authRequired === true || ph === 'paused_auth') {
      const wasAuth = seenAuth;
      seenPhase = ph; seenAuth = true; seenEp = ep;
      if (snap.peek().hydrated || inflight || instOverlays.size || baseInstances.length || createDraft || pendingL1ByDoc.get(doc)?.has(seenScope.key)) wipe(seenScope.key, false, false);
      else if (!wasAuth) epoch++;
      return;
    }
    const prevAuth = seenAuth, nextSc = curScope();
    seenAuth = false;
    if (nextSc.key !== seenScope.key) {
      const prev = seenScope.key;
      seenScope = nextSc; seenEp = ep; seenPhase = ph; seenOff = isOffline(); dirty = false;
      wipe(prev, false, !seenOff); cacheReadDone = seedL1(); void refresh();
      return;
    }
    const prevPh = seenPhase, epChanged = ep !== seenEp;
    seenPhase = ph; seenEp = ep; syncOff();
    const vis = isVis(av);
    const reconn = ph === 'live' && (prevAuth || prevPh === 'reconnecting' || prevPh === 'offline' || prevPh === 'error' || prevPh === 'paused_auth');
    if (epChanged && settlingOv.size) { settlingOv.clear(); bumpOutbox(); }
    if (epChanged || reconn || (vis && dirty)) { kick(vis); if (dirtyOv.size && !isOffline()) flushDirtyOv(); }
  });
  doc.addEventListener('imp-domain-rev', (ev) => {
    const d = (ev as CustomEvent<{ readonly storeId?: string; readonly domains?: readonly string[]; readonly resync?: boolean }>).detail;
    if (!d || ac.signal.aborted || (d.storeId && d.storeId !== getStoreId())) return;
    if (d.resync || d.domains?.some((x) => x === 'views' || x === 'shell' || x === 'plugins' || x === 'settings')) kick();
  }, { signal: ac.signal });
  doc.addEventListener('visibilitychange', () => { if (dirty && isVis()) kick(true); }, { signal: ac.signal });
  doc.defaultView?.addEventListener('online', syncOff, { signal: ac.signal });
  doc.defaultView?.addEventListener('offline', syncOff, { signal: ac.signal });
  void refresh();

  return {
    hub: {
      api, outbox, snapshot: snap, overlayRev, outboxRev, getStoreId, isOffline, scopeEpoch: () => epoch,
      getCreateDraft: () => createDraft, setCreateDraft: (t) => { createDraft = t; },
      refresh, upsertClass, upsertInstance, overlayInstance, waitInstance,
      enqueueCreate, enqueueMove,
      enqueueUpdate: (r, l = 'Update view') => enqInst('inst.update', r.instance_id, r, l),
      enqueueSelect: (r, pr, l = 'Update selection') => {
        const { tid, coalesceKey } = foldKey('inst.select', 'sel', r.instance_id);
        return enqInst('inst.select', tid, r, l, { snapshot: { principal: pr }, coalesceKey });
      },
      enqueueDelete: (r, s, l = r.restore ? 'Restore view' : 'Remove view') => enqInst('inst.delete', r.instance_id, r, l, s ? { snapshot: s as unknown as JsonObject } : undefined),
      enqueueAnnotationSave: (r) => enqOvSave('ann', r as unknown as JsonObject, `Annotate ${r.target_id}`),
      enqueueAnnotationDelete: (r) => enqOvDel('ann', r.annotation_id, r.class_id, r),
      enqueueSavedFilterSave: (r) => enqOvSave('sf', r as unknown as JsonObject, `Save filter ${r.name}`),
      enqueueSavedFilterDelete: (r) => enqOvDel('sf', r.filter_id, r.class_id, r),
      enqueueRecordSave: (r) => enqOvSave('rec', r as unknown as JsonObject, `Save ${r.collection} record`, { schema_version: 1 }),
      enqueueRecordDelete: (r) => enqOvDel('rec', r.record_id, r.class_id, r),
      cancelPendingOp: async (id, cascade = true) => Boolean(outbox?.cancelQueued && (await outbox.cancelQueued(id, { cascade })).ok),
      commitBadgeFor, classCommitBadge,
      resolveInstanceId, getCachedOverlays: (id) => overlaysCache[id], setCachedOverlays, projectOverlays,
      purgeDeletedArtifacts, getCachedRender: (k) => rendered[k], fetchRender, getCachedDetail: (id) => details[id], fetchDetail, persist,
    },
    refs: 0,
    dispose() {
      opListeners.delete(opListener);
      stopOutbox?.(); stopDelta?.(); stopPurge(); stopSync();
      if (sseTimer !== null) clearTimeout(sseTimer);
      resetTransient(); pendingL1ByDoc.get(doc)?.delete(seenScope.key); ac.abort();
    },
  };
}

/** Syncs a promoted `v_<slug>` instance's server `page_nav` with a Workbench nav pin/unpin toggle. */
export async function syncNav(
  host: ViewsWidgetHost,
  pageId: string,
  pinned: boolean,
  sig: AbortSignal,
): Promise<boolean> {
  return (await import('./views_dashboard.js')).syncNavImpl(
    host,
    pageId,
    pinned,
    sig,
    (doc, sid) => doc ? hubsByDoc.get(doc)?.get(resolveScope(resolveOfflineCache(host.offlineCache), sid, host).key)?.hub : undefined,
    getDefaultImpClient,
  );
}
export { syncNav as sn };
