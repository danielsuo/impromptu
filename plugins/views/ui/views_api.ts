// plugins/views/ui/views_api.ts — `/api/views/*` client, shared reactive catalog store,
// partitioned offline IDB hydration (`snap:views_catalog`), SSE sync, and `E_OFFLINE_ONE_WAY` gate.

import { getDefaultImpClient } from '@imp/core/host/client';
import { mintClientOpId } from '@imp/core/dispatch';
import { type PurgeTarget, onCrossTabPurge } from '@imp/core/idb';
import { parseOptionalSourceView } from '@imp/components/omnibox_search';
import { isPlainObject, unref, type CallActionRequest, type NavPinUndo, type UiState } from '@imp/core/mount';
import { type ReadonlySignal, effect, signal } from '@imp/core/reactive';
import {
  ERR_OFFLINE,
  ERR_OFFLINE_ONE_WAY,
  MAX_CACHED_DETAILS,
  MAX_CACHED_RENDERED,
  deletedViewLocalTargets,
  formatErrorMessage,
  isAbortError,
  isLiveInstance,
  isProjectedPageInstance,
  isValidPageSlug,
  isViewConflictError,
  normalizeReplyChannel,
  trimRecordLru,
  viewsSnapKey,
} from './views_model.js';
import type {
  ClassDeletionPlan,
  JsonValue,
  PageNavMode,
  ViewAnnotationDeleteReq,
  ViewAnnotationDeleteResp,
  ViewAnnotationListReq,
  ViewAnnotationListResp,
  ViewAnnotationSaveReq,
  ViewAnnotationSaveResp,
  ViewClassApproveStagedReq,
  ViewClassApproveStagedResp,
  ViewClassDeletePlanReq,
  ViewClassDeleteReq,
  ViewClassDeleteResp,
  ViewClassForkReq,
  ViewClassForkResp,
  ViewClassGetResp,
  ViewClassListResp,
  ViewClassRecord,
  ViewClassRequestReq,
  ViewClassRequestResp,
  ViewClassRestoreResp,
  ViewClassRevertReq,
  ViewClassRevertResp,
  ViewClassSaveReq,
  ViewClassSaveResp,
  ViewInstanceCreateReq,
  ViewInstanceDeleteReq,
  ViewInstanceDeleteResp,
  ViewInstanceListResp,
  ViewInstanceMoveReq,
  ViewInstanceMoveResp,
  ViewInstanceRecord,
  ViewInstanceSelectReq,
  ViewInstanceSelectResp,
  ViewInstanceUpdateReq,
  ViewRenderReq,
  ViewRenderResp,
  ViewRollupListReq,
  ViewRollupListResp,
  ViewSavedFilterDeleteReq,
  ViewSavedFilterDeleteResp,
  ViewSavedFilterListReq,
  ViewSavedFilterListResp,
  ViewSavedFilterSaveReq,
  ViewSavedFilterSaveResp,
  ViewTriggerDeleteReq,
  ViewTriggerDeleteResp,
  ViewTriggerListReq,
  ViewTriggerListResp,
  ViewTriggerPresenceReq,
  ViewTriggerPresenceResp,
  ViewsCachedPayload,
  ViewsHttpClient,
  ViewsOfflineCacheLike,
  ViewsStoreDeltaEvent,
  ViewsWidgetHost,
} from './views_types.js';

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const VIEW_NODE_TAGS = new Set('view_class,view_instance,view_revision,view_annotation,view_saved_filter,view_rollup,view_deletion_journal'.split(','));
const VIEW_EDGE_KINDS = new Set('instance_of,revision_of,owned_by_class,placed_in,follows_selection,owns_trigger,annotates'.split(','));
const VIEW_ID_PFX = 'vc_,vi_,vrev_,vann_,vsf_,vrol_,vdel_'.split(',');
const NOISE_ID_PFX = 'agent:,blob:,lock-,state:'.split(',');
const METHOD_SEG_RE = /^[a-z][a-z0-9_-]{0,62}$/, PLUGIN_CLASS_ID_RE = /^[a-z][a-z0-9_-]{0,62}\.[a-z][a-z0-9_-]{0,47}$/;

const VIEW_TAG_PFX = 'class,slug,collection,surface,workbench,instance,target'.split(',').map((k) => `view:${k}:`);
const hasViewTag = (tags: readonly string[]): boolean => tags.some((t) => VIEW_NODE_TAGS.has(t) || VIEW_TAG_PFX.some((p) => t.startsWith(p)));
const isNoiseId = (id: string): boolean => NOISE_ID_PFX.some((p) => id.startsWith(p));
const isViewId = (id: string, known?: ReadonlySet<string>): boolean =>
  Boolean(known?.has(id)) || VIEW_ID_PFX.some((p) => id.startsWith(p)) || PLUGIN_CLASS_ID_RE.test(id);

export function isViewsRelevantDelta(
  ev: ViewsStoreDeltaEvent | import('@imp/core/widgets').ScopedDeltaEvent,
  knownIds?: ReadonlySet<string>,
): boolean {
  if (ev.kind === 'resync') return true;
  return ev.ops.some((op) => {
    switch (op.kind) {
      case 'put_node': return Boolean(knownIds?.has(op.node.id)) || (!isNoiseId(op.node.id) && hasViewTag(op.node.tags));
      case 'set_tags': return Boolean(knownIds?.has(op.id)) || (!isNoiseId(op.id) && (hasViewTag(op.tags) || Boolean(op.delta && hasViewTag(op.delta)) || isViewId(op.id, knownIds)));
      case 'patch_node': return isViewId(op.id, knownIds);
      case 'delete_node': return isViewId(op.id, knownIds) || Boolean(op.tags && hasViewTag(op.tags));
      case 'put_edge': return VIEW_EDGE_KINDS.has(op.edge.kind);
      case 'delete_edge': return Boolean(op.edgeKind && VIEW_EDGE_KINDS.has(op.edgeKind));
      case 'table_put': return op.row.table === 'plugins';
      case 'table_patch': case 'table_delete': return op.table === 'plugins';
      case 'emit_event': return op.eventKind.startsWith('view.') || op.eventKind === 'block_catalog.updated'
        || (/^table\.(put|patch|deleted)$/.test(op.eventKind) && op.payload?.['table'] === 'plugins');
      default: return false;
    }
  });
}

export class ViewsApiError extends Error {
  readonly code: string;
  constructor(code: string, message: string) { super(message); this.name = 'ViewsApiError'; this.code = code; }
}

export const offlineOneWayError = (action: string): ViewsApiError =>
  new ViewsApiError(ERR_OFFLINE_ONE_WAY, `${ERR_OFFLINE_ONE_WAY}: '${action}' is blocked while offline.`);

export function resolveOfflineCache(explicit?: ViewsOfflineCacheLike | null): ViewsOfflineCacheLike | null {
  if (explicit === null) return null;
  const c = (explicit ?? (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY]) as Record<string, unknown> | undefined;
  return c && typeof c === 'object' && typeof c['getPage'] === 'function' && typeof c['putPage'] === 'function'
    ? (c as unknown as ViewsOfflineCacheLike) : null;
}

export const isOfflineNow = (state: UiState, doc?: Document): boolean =>
  state.sync?.peek().phase === 'offline' || (doc?.defaultView?.navigator ?? globalThis.navigator)?.onLine === false;

export interface ViewsApi {
  listClasses(opts: { readonly includeTrashed?: boolean; readonly limit?: number; readonly force?: boolean }, sig: AbortSignal): Promise<ViewClassListResp>;
  getClass(classId: string, opts: { readonly version?: number; readonly includeRevisions?: boolean }, sig: AbortSignal): Promise<ViewClassGetResp>;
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
  listRollups(req: ViewRollupListReq, sig: AbortSignal): Promise<ViewRollupListResp>;
  listTriggers(req: ViewTriggerListReq, sig: AbortSignal): Promise<ViewTriggerListResp>;
  setTriggerPresence(req: ViewTriggerPresenceReq, sig: AbortSignal, opId?: string): Promise<ViewTriggerPresenceResp>;
  deleteTrigger(req: ViewTriggerDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewTriggerDeleteResp>;
  renderView(req: ViewRenderReq, sig: AbortSignal): Promise<ViewRenderResp>;
  callWidgetAction(req: CallActionRequest, opts?: { readonly classId?: string; readonly tainted?: boolean; readonly confirmed?: boolean }): Promise<unknown>;
}

export function viewsClassDetailUrl(classId: string, storeId?: string): string {
  const qs = new URLSearchParams();
  const sid = storeId?.trim() ?? '';
  if (sid && sid !== 'default') qs.set('store_id', sid);
  qs.set('include_revisions', 'true');
  const base = `/api/views/classes/${encodeURIComponent(classId)}`;
  return `${base}?${qs.toString()}`;
}

export function createViewsApi(
  client: ViewsHttpClient,
  getStoreId: () => string,
  isOffline: () => boolean,
): ViewsApi {
  const url = (path: string, params: Record<string, string | number | boolean | undefined> = {}): string => {
    const qs = new URLSearchParams();
    const sid = getStoreId();
    if (sid && sid !== 'default') qs.set('store_id', sid);
    for (const [k, v] of Object.entries(params)) {
      if (v !== undefined && v !== '') qs.set(k, String(v));
    }
    const s = qs.toString();
    return s ? `${path}?${s}` : path;
  };
  const get = <T>(path: string, sig: AbortSignal, params?: Record<string, string | number | boolean | undefined>, force?: boolean): Promise<T> =>
    client.json<T>(url(path, params), { signal: sig, ...(force && { headers: { 'x-imp-force-revalidate': '1' } }) });
  const post = <T>(path: string, body: unknown, sig: AbortSignal, opId = mintClientOpId()): Promise<T> =>
    client.json<T>(url(path), {
      method: 'POST', headers: { 'content-type': 'application/json', 'Idempotency-Key': opId }, body: JSON.stringify(body), signal: sig,
    });
  const guardOneWay = <T>(act: string, block: boolean, fn: () => Promise<T>): Promise<T> =>
    block ? Promise.reject(offlineOneWayError(act)) : fn();
  const enc = encodeURIComponent;

  return {
    listClasses: (o, sig) => get('/api/views/classes', sig, { ...(o.includeTrashed && { include_trashed: true }), limit: o.limit ?? 200 }, o.force),
    getClass: (id, o, sig) => get(`/api/views/classes/${enc(id)}`, sig, { version: o.version, ...(o.includeRevisions && { include_revisions: true }) }),
    saveClass: (r, sig, op) => guardOneWay('view_class_save', Boolean(r.approve_widening) && isOffline(), () => post('/api/views/classes', r, sig, op)),
    async requestClass(r, sig, op = mintClientOpId()) {
      if (isOffline()) throw new ViewsApiError(ERR_OFFLINE, 'Unavailable offline. Reconnect to send your view request.');
      const ch = normalizeReplyChannel(r.channel);
      const sv = parseOptionalSourceView(r.source_view);
      const res = await post<ViewClassRequestResp>('/api/reply', { body: r.body, client_op_id: op, ...(ch && { channel: ch }), ...(sv && { source_view: sv }) }, sig, op);
      if (res.status === 'pending') throw new ViewsApiError('E_REPLY_PENDING', 'Request is still pending. Please retry.');
      if (res.ok === false) throw new ViewsApiError('E_ACTION_FAILED', res.error || 'Failed to send view request.');
      return res;
    },
    approveStagedClass: (r, sig, op) => guardOneWay('view_class_approve_staged', isOffline() || r.offline === true, () => post(`/api/views/classes/${enc(r.class_id)}/approve-staged`, r, sig, op)),
    forkClass: (r, sig, op) => post(`/api/views/classes/${enc(r.source_class_id)}/fork`, r, sig, op),
    revertClass: (r, sig, op) => post(`/api/views/classes/${enc(r.class_id)}/revert`, r, sig, op),
    deletePlan: (r, sig) => get(`/api/views/classes/${enc(r.class_id)}/delete-plan`, sig, { instance_policy: r.instance_policy, data_policy: r.data_policy, trash_ttl_ms: r.trash_ttl_ms }),
    deleteClass: (r, sig, op) => guardOneWay('view_class_delete', isOffline() || r.offline === true, () => post(`/api/views/classes/${enc(r.class_id)}/delete`, r, sig, op)),
    restoreClass: (id, v, sig, op) => post(`/api/views/classes/${enc(id)}/restore`, { class_id: id, ...(v !== undefined && { expected_version: v }) }, sig, op),
    listInstances: (o, sig) => get('/api/views/instances', sig, { ...(o.includeClosed && { include_closed: true }), limit: o.limit ?? 200 }, o.force),
    createInstance: (r, sig, op) => post('/api/views/instances', r, sig, op),
    updateInstance: (r, sig, op) => post(`/api/views/instances/${enc(r.instance_id)}`, r, sig, op),
    selectInstance: (r, sig, op) => post(`/api/views/instances/${enc(r.instance_id)}/select`, r, sig, op),
    moveInstance: (r, sig, op) => post(`/api/views/instances/${enc(r.instance_id)}/move`, r, sig, op),
    deleteInstance: (r, sig, op) => post(`/api/views/instances/${enc(r.instance_id)}/delete`, r, sig, op),
    listAnnotations: (r, sig) => get('/api/views/annotations', sig, { limit: 100, ...r }),
    saveAnnotation: (r, sig, op) => post('/api/views/annotations', r, sig, op),
    deleteAnnotation: (r, sig, op) => post(`/api/views/annotations/${enc(r.annotation_id)}/delete`, r, sig, op),
    listSavedFilters: (r, sig) => get('/api/views/saved-filters', sig, { limit: 100, ...r }),
    saveSavedFilter: (r, sig, op) => post('/api/views/saved-filters', r, sig, op),
    deleteSavedFilter: (r, sig, op) => post(`/api/views/saved-filters/${enc(r.filter_id)}/delete`, r, sig, op),
    listRollups: (r, sig) => get('/api/views/rollups', sig, { limit: 100, ...r }),
    listTriggers: (r, sig) => get('/api/views/triggers', sig, { limit: 100, ...r }),
    setTriggerPresence: (r, sig, op) => post('/api/views/triggers/presence', r, sig, op),
    deleteTrigger: (r, sig, op) => post(`/api/views/triggers/${enc(r.trigger_id)}/delete`, r, sig, op),
    renderView: (r, sig) => get('/api/views/render', sig, { ...r }),
    async callWidgetAction(req, opts) {
      if (opts?.tainted && req.door !== 'read') throw new ViewsApiError('E_TAINT_BLOCKED', `Tainted view cannot run '${req.commandId}'.`);
      if (req.door === 'one-way' && isOffline()) throw offlineOneWayError(req.commandId);
      const [plugin, kind, ...rest] = req.method.split('.'), action = rest.join('.');
      if (!plugin || !kind || !action || !METHOD_SEG_RE.test(plugin) || !METHOD_SEG_RE.test(kind)) {
        throw new ViewsApiError('E_INVALID_ACTION', `Invalid action '${req.method}'`);
      }
      const res = opts?.classId
        ? await client.json<{ ok?: boolean; state?: unknown; error?: string }>(
            url('/api/views/action'),
            {
              method: 'POST',
              headers: { 'content-type': 'application/json', 'Idempotency-Key': req.clientOpId },
              body: JSON.stringify({
                class_id: opts.classId, method: req.method, door: req.door, args: req.args,
                client_op_id: req.clientOpId, ...(opts.confirmed && { confirmed: true }), ...(isOffline() && { offline: true }),
              }),
              ...(req.signal && { signal: req.signal }),
            },
          )
        : await client.json<{ ok?: boolean; state?: unknown; error?: string }>(
            url(`/api/plugins/widgets/${enc(plugin)}/${enc(kind)}/action`),
            { method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify({ action, payload: req.args, client_op_id: req.clientOpId }), ...(req.signal && { signal: req.signal }) },
          );
      if (res.ok === false) throw new ViewsApiError('E_ACTION_FAILED', res.error || 'Action failed');
      return res.state ?? res;
    },
  };
}

export interface ViewsSnapshot {
  readonly classes: readonly ViewClassRecord[];
  readonly instances: readonly ViewInstanceRecord[];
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
  readonly snapshot: ReadonlySignal<ViewsSnapshot>;
  /** Bumps only on optimistic `overlayInstance` apply/commit/rollback for `P0` sync flush. */
  readonly overlayRev: ReadonlySignal<number>;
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
  purgeDeletedArtifacts?(opts: {
    readonly classId?: string;
    readonly slug?: string;
    readonly evictClassId?: string;
    readonly instanceIds?: readonly string[];
  }): number;
  getCachedRender(key: string): ViewRenderResp | undefined;
  fetchRender(req: ViewRenderReq, key: string, sig: AbortSignal, opts?: { readonly force?: boolean }): Promise<ViewRenderResp>;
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
  return {
    v: 2, saved_at_ms: typeof raw['saved_at_ms'] === 'number' ? raw['saved_at_ms'] : 0,
    classes: raw['classes'] as readonly ViewClassRecord[], instances: raw['instances'] as readonly ViewInstanceRecord[],
    rendered: isPlainObject(raw['rendered']) ? (raw['rendered'] as Record<string, ViewRenderResp>) : {},
    details: isPlainObject(raw['details']) ? (raw['details'] as Record<string, ViewClassGetResp>) : {},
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
    const api = createViewsApi(host.client ?? getDefaultImpClient(), () => sid, () => isOfflineNow(state, doc));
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

function createHubEntry(doc: Document, state: UiState, host: ViewsWidgetHost | undefined, getStoreId: () => string): HubEntry {
  const ac = new AbortController();
  const getCache = (): ViewsOfflineCacheLike | null => resolveOfflineCache(host?.offlineCache);
  const isOffline = (): boolean => isOfflineNow(state, doc);
  const api = createViewsApi(host?.client ?? getDefaultImpClient(), getStoreId, isOffline);
  const curScope = (): ViewsScope => resolveScope(getCache(), getStoreId(), host);
  let rendered: Record<string, ViewRenderResp> = {}, details: Record<string, ViewClassGetResp> = {};
  let lastDataSig = '', lastPersistedSig = '', createDraft = '', epoch = 0, seenScope = curScope(), overlaySeq = 0, instMutGen = 0;
  let baseInstances: readonly ViewInstanceRecord[] = [];
  const instOverlays = new Map<string, { token: number; fn: (c: ViewInstanceRecord | null) => ViewInstanceRecord | null; done: Promise<void>; resolve: () => void }>();
  const committedInst = new Map<string, { gen: number; rec: ViewInstanceRecord }>();
  const project = (): readonly ViewInstanceRecord[] => {
    if (!instOverlays.size) return baseInstances;
    const out: ViewInstanceRecord[] = [], seen = new Set<string>();
    for (const r of baseInstances) {
      const ov = instOverlays.get(r.instance.id);
      if (!ov) { out.push(r); continue; }
      seen.add(r.instance.id); const n = ov.fn(r); if (n) out.push(n);
    }
    for (const [id, ov] of instOverlays) if (!seen.has(id)) { const n = ov.fn(null); if (n) out.push(n); }
    return out;
  };
  const snap = signal<ViewsSnapshot>({
    classes: [], instances: [], loading: !isSyncAuth(state), hydrated: false, fromCache: false,
    stale: false, offline: isOffline(), error: null, seq: 0, rev: 0,
  });
  const patch = (p: Partial<ViewsSnapshot>): void => { const c = snap.peek(); snap.value = { ...c, ...p, rev: c.rev + 1 }; };
  const overlayRev = signal(0);
  const bumpOverlay = (): void => { overlayRev.value = overlayRev.peek() + 1; };
  const knownIds = (): Set<string> => {
    const c = snap.peek(), ids = new Set(c.classes.map((x) => x.class.id));
    for (const r of baseInstances) ids.add(r.instance.id);
    for (const r of c.instances) ids.add(r.instance.id);
    return ids;
  };
  const applyCache = (raw: unknown, stale: boolean): boolean => {
    const p = parseCachedPayload(raw);
    if (!p) return false;
    rendered = { ...p.rendered, ...rendered }; details = { ...p.details, ...details };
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
    writeCache(doc, cache, sc, viewsSnapKey(sc.storeId), {
      v: 2, saved_at_ms: Date.now(), classes: cur.classes, instances: baseInstances,
      rendered: trimRecordLru(rendered, MAX_CACHED_RENDERED), details: trimRecordLru(details, MAX_CACHED_DETAILS),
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
    baseInstances = []; rendered = {}; details = {}; lastDataSig = ''; lastPersistedSig = ''; cacheReadDone = false;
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
  const clsPath = '/api/views/classes';
  const catalogUrls = (sid: string): readonly [string, string] => {
    const q = sid && sid !== 'default' ? `store_id=${encodeURIComponent(sid)}&` : '';
    return [`${clsPath}?${q}include_trashed=true&limit=200`, `/api/views/instances?${q}limit=200`];
  };
  const isCatalogFresh = (cache: ViewsOfflineCacheLike | null, sid: string): boolean => {
    const fn = (cache as (ViewsOfflineCacheLike & { readonly isUrlFresh?: (u: string) => boolean }) | null)?.isUrlFresh;
    if (typeof fn !== 'function') return false;
    const [cu, iu] = catalogUrls(sid);
    try { return fn(cu) && fn(iu); } catch { return false; }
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
        const [cR, iR] = await fetchPair(doc, sc, api, lac.signal, force || committedInst.size > 0);
        if (ac.signal.aborted || lac.signal.aborted || epoch !== ep) return;
        let next = [...iR.instances];
        if (committedInst.size) {
          const seen = new Set<string>();
          next = next.map((r) => { const c = committedInst.get(r.instance.id); if (!c || c.gen <= g0) return r; seen.add(r.instance.id); return c.rec; });
          for (const [id, c] of [...committedInst]) { if (c.gen <= g0) committedInst.delete(id); else if (!seen.has(id)) next.push(c.rec); }
        }
        baseInstances = next;
        const off = isOffline(), sig = catalogSig(cR.classes, next), cur = snap.peek();
        if (!(cur.hydrated && sig === lastDataSig && !cur.loading && !cur.fromCache && !cur.stale && cur.offline === off && cur.error === null)) {
          lastDataSig = sig;
          patch({ classes: cR.classes, instances: project(), loading: false, hydrated: true, fromCache: false, stale: false, offline: off, error: null, seq: cur.seq + 1 });
        }
        if (sig !== lastPersistedSig) persist();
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
    lastDataSig = catalogSig(classes, baseInstances); patch({ classes, hydrated: true, error: null }); persist();
  };
  const upsertInstance = (rec: ViewInstanceRecord): void => {
    const id = rec.instance.id, i = baseInstances.findIndex((r) => r.instance.id === id);
    baseInstances = i >= 0 ? baseInstances.map((r, j) => (j === i ? rec : r)) : [...baseInstances, rec];
    committedInst.delete(id); evictOldest(committedInst, 128); committedInst.set(id, { gen: ++instMutGen, rec });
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
  const purgeDeletedArtifacts = (p: {
    readonly classId?: string;
    readonly slug?: string;
    readonly evictClassId?: string;
    readonly instanceIds?: readonly string[];
  }): number => {
    const cid = p.classId?.trim() || '', ecid = p.evictClassId?.trim() || cid;
    const iids = (p.instanceIds ?? []).map((x) => x.trim()).filter(Boolean);
    let dirtyCache = false;
    if (ecid && ecid in details) { const nd = { ...details }; delete nd[ecid]; details = nd; dirtyCache = true; }
    if (ecid || iids.length) {
      const nr = { ...rendered };
      for (const rk of Object.keys(nr)) {
        if ((ecid && rk.startsWith(`c:${ecid}:`)) || iids.some((id) => rk.startsWith(`i:${id}:`))) {
          delete nr[rk]; dirtyCache = true;
        }
      }
      if (dirtyCache) rendered = nr;
    }
    if (dirtyCache) persist();
    let cleared = 0;
    const { prefixes, exact } = deletedViewLocalTargets({
      ...(cid && { classId: cid }),
      ...(p.slug && { slug: p.slug }),
      ...(iids.length && { instanceIds: iids }),
    });
    const ownNs = ['', 'widget:views.catalog:', 'widget:views.host:', 'widget:views.dashboard:', 'widget:views.page:'];
    const rootState = host?.state ?? state;
    const targets = new Set<UiState>([rootState, state]);
    for (const target of targets) {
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
  const offlineMiss = (): ViewsApiError => new ViewsApiError('E_OFFLINE_CACHE_MISS', 'Offline cache miss.');
  const fetchRender = async (req: ViewRenderReq, key: string, sig: AbortSignal, o?: { readonly force?: boolean }): Promise<ViewRenderResp> => {
    const hit = rendered[key];
    if (isOffline()) { if (hit) return hit; throw offlineMiss(); }
    if (hit && !o?.force) return hit;
    const ep = epoch;
    return joinFlight(renderInflight, key, sig, Boolean(o?.force), (s) => api.renderView(req, s).then((res) => {
      if (res.paradigm !== 'imp.frame@1' && epoch === ep && !ac.signal.aborted) {
        const n = { ...rendered }; delete n[key]; n[key] = res; rendered = trimRecordLru(n, MAX_CACHED_RENDERED); persist();
      }
      return res;
    }));
  };
  const fetchDetail = async (
    id: string,
    sig: AbortSignal,
    o?: { readonly force?: boolean; readonly fetch?: (path: string, init?: RequestInit) => Promise<Response> },
  ): Promise<ViewClassGetResp> => {
    const hit = details[id];
    if (isOffline()) { if (hit) return hit; throw offlineMiss(); }
    if (hit && !o?.force) return hit;
    const ep = epoch;
    let res: ViewClassGetResp;
    if (o?.fetch) {
      const r = await o.fetch(viewsClassDetailUrl(id, getStoreId()), { headers: { accept: 'application/json' }, signal: sig });
      if (r.status === 401 && epoch === ep && !ac.signal.aborted) wipe(curScope().key, true, false, 'HTTP 401');
      if (!r.ok) throw Object.assign(new Error(`HTTP ${r.status}`), { status: r.status });
      res = (await r.json()) as ViewClassGetResp;
    } else {
      res = await api.getClass(id, { includeRevisions: true }, sig);
    }
    if (epoch === ep && !ac.signal.aborted) {
      const n = { ...details }; delete n[id]; n[id] = res; details = trimRecordLru(n, MAX_CACHED_DETAILS); persist();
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
    if (off !== seenOff) { seenOff = off; patch({ offline: off, stale: off ? snap.peek().hydrated : snap.peek().stale }); if (!off) kick(); }
  };
  const onDelta = (ev: ViewsStoreDeltaEvent | import('@imp/core/widgets').ScopedDeltaEvent): void => {
    if (!ac.signal.aborted && !(ev.kind === 'delta' && ev.storeId && ev.storeId !== getStoreId()) && isViewsRelevantDelta(ev, knownIds())) {
      if (ev.kind === 'delta') {
        let dirtyPages = false;
        for (const op of ev.ops) {
          if (op.kind !== 'emit_event') continue;
          const p = op.payload;
          if (op.eventKind === 'view.class.deleted') {
            dirtyPages = true;
            const cid = typeof p?.['class_id'] === 'string' ? p['class_id'] : '';
            const slug = typeof p?.['slug'] === 'string' ? p['slug'] : '';
            const casc = Array.isArray(p?.['cascaded_instance_ids']) ? p['cascaded_instance_ids'].filter((x): x is string => typeof x === 'string') : [];
            const perm = p?.['lifecycle'] === 'deleted';
            purgeDeletedArtifacts({ ...(perm ? { classId: cid, slug } : { evictClassId: cid }), instanceIds: casc });
          } else if (op.eventKind === 'view.instance.deleted') {
            dirtyPages = true;
            if (p?.['lifecycle'] === 'closed' && typeof p['instance_id'] === 'string') {
              purgeDeletedArtifacts({ instanceIds: [p['instance_id']] });
            }
          } else if (op.eventKind === 'view.class.restored' || op.eventKind === 'view.instance.restored' || op.eventKind === 'view.instance.moved' || op.eventKind === 'view.journal.recovered' || (op.eventKind === 'view.instance.created' && p?.['surface'] === 'page')) {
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
    if (epChanged || reconn || (vis && dirty)) kick(vis);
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
      api, snapshot: snap, overlayRev, getStoreId, isOffline, scopeEpoch: () => epoch,
      getCreateDraft: () => createDraft, setCreateDraft: (t) => { createDraft = t; },
      refresh, upsertClass, upsertInstance, overlayInstance, waitInstance, purgeDeletedArtifacts,
      getCachedRender: (k) => rendered[k], fetchRender, getCachedDetail: (id) => details[id], fetchDetail, persist,
    },
    refs: 0,
    dispose() {
      stopDelta?.(); stopPurge(); stopSync();
      if (sseTimer !== null) clearTimeout(sseTimer);
      resetTransient(); pendingL1ByDoc.get(doc)?.delete(seenScope.key); ac.abort();
    },
  };
}

const OFFLINE_NAV_MSG = 'Unavailable offline. Reconnect to update page navigation.';

/** Promotes a Store-backed View Class (or reuses its live page instance) to `page_nav = "primary"` and returns its Undo. */
export async function promoteViewToNav(
  hub: ViewsHub,
  host: ViewsWidgetHost | undefined,
  opts: { readonly classId: string; readonly pageSlug: string; readonly workbenchId: string },
  sig: AbortSignal,
): Promise<NavPinUndo> {
  if (hub.isOffline()) throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG);
  const existing = hub.snapshot.peek().instances.find((r) =>
    isLiveInstance(r) && !isProjectedPageInstance(r) && !r.instance.detached_snapshot
    && r.instance.class_id === opts.classId && r.instance.surface === 'page'
    && r.instance.placement.page_slug === opts.pageSlug);
  const latestOf = (rec: ViewInstanceRecord): ViewInstanceRecord =>
    hub.snapshot.peek().instances.find((r) => r.instance.id === rec.instance.id) ?? rec;
  if (existing) {
    const prevNav: PageNavMode = existing.instance.placement.page_nav ?? 'none';
    let cur = existing;
    if (prevNav === 'none') {
      try {
        cur = (await hub.api.moveInstance({
          instance_id: existing.instance.id, expected_version: existing.node_version,
          surface: 'page', page_slug: opts.pageSlug, page_nav: 'primary',
        }, sig)).record;
      } catch (err) {
        if (isViewConflictError(err)) void hub.refresh({ force: true });
        throw err;
      }
      hub.upsertInstance(cur);
    }
    if (!sig.aborted) await host?.refreshPages?.();
    return async (usig) => {
      if (prevNav !== 'none') return;
      if (hub.isOffline()) throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG);
      const l = latestOf(cur);
      const mv = await hub.api.moveInstance({
        instance_id: l.instance.id, expected_version: l.node_version,
        surface: 'page', page_slug: opts.pageSlug, page_nav: prevNav,
      }, usig);
      hub.upsertInstance(mv.record);
      if (!usig.aborted) await host?.refreshPages?.();
    };
  }
  let created: ViewInstanceRecord;
  try {
    created = await hub.api.createInstance({
      class_id: opts.classId,
      workbench_id: opts.workbenchId,
      surface: 'page',
      page_slug: opts.pageSlug,
      page_nav: 'primary',
      order: hub.snapshot.peek().instances.filter(isLiveInstance).length,
    }, sig);
  } catch (err) {
    if (isViewConflictError(err)) void hub.refresh({ force: true });
    throw err;
  }
  hub.upsertInstance(created);
  const undo: NavPinUndo = async (usig) => {
    if (hub.isOffline()) throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG);
    const l = latestOf(created);
    if (l.instance.lifecycle === 'closed') return;
    const del = await hub.api.deleteInstance({
      instance_id: l.instance.id, expected_version: l.node_version, force_close: true,
    }, usig);
    hub.upsertInstance(del.record);
    if (del.record.instance.lifecycle === 'closed') hub.purgeDeletedArtifacts?.({ instanceIds: [del.record.instance.id] });
    if (!usig.aborted) await host?.refreshPages?.();
  };
  try {
    if (!sig.aborted) await host?.refreshPages?.();
  } catch (err) {
    if (!sig.aborted) { try { await undo(sig); } catch { /* rollback */ } }
    throw err;
  }
  return undo;
}

/** Syncs a promoted `v_<slug>` instance's server `page_nav` with a Workbench nav pin/unpin toggle. */
export async function syncNav(
  host: ViewsWidgetHost,
  pageId: string,
  pinned: boolean,
  sig: AbortSignal,
): Promise<boolean> {
  if (!isValidPageSlug(pageId) || sig.aborted) return false;
  const doc = host.document ?? (typeof document !== 'undefined' ? document : undefined);
  const getSid = (): string => host.getStoreId?.() || host.state?.sync?.peek().storeId || 'default';
  const hub = doc
    ? hubsByDoc.get(doc)?.get(resolveScope(resolveOfflineCache(host.offlineCache), getSid(), host).key)?.hub
    : undefined;
  const isOff = (): boolean => hub
    ? hub.isOffline()
    : (host.state ? isOfflineNow(host.state, doc) : (doc?.defaultView?.navigator ?? globalThis.navigator)?.onLine === false);
  if (isOff()) {
    throw new ViewsApiError(ERR_OFFLINE, OFFLINE_NAV_MSG);
  }
  const api = hub?.api ?? createViewsApi(host.client ?? getDefaultImpClient(), getSid, isOff);
  const findPromoted = (list: readonly ViewInstanceRecord[]): ViewInstanceRecord | undefined =>
    list.find((r) => isLiveInstance(r) && !isProjectedPageInstance(r) && r.instance.surface === 'page' && r.instance.placement.page_slug === pageId);
  let rec = hub ? findPromoted(hub.snapshot.peek().instances) : undefined;
  if (!rec) {
    rec = findPromoted((await api.listInstances({ limit: 200 }, sig)).instances);
  }
  if (!rec || sig.aborted) return false;
  const curNav = rec.instance.placement.page_nav ?? 'none';
  const nextNav: PageNavMode = pinned ? 'primary' : 'none';
  if (pinned ? curNav !== 'none' : curNav === 'none') return false;
  const ov = hub?.overlayInstance(rec.instance.id, (cur) => (
    cur ? { ...cur, instance: { ...cur.instance, placement: { ...cur.instance.placement, page_nav: nextNav } } } : null
  ));
  try {
    const resp = await api.moveInstance({
      instance_id: rec.instance.id,
      expected_version: rec.node_version,
      surface: 'page',
      page_slug: pageId,
      page_nav: nextNav,
    }, sig);
    ov?.commit(resp.record);
    if (!sig.aborted) await host.refreshPages?.();
    return true;
  } catch (err) {
    ov?.rollback();
    if (hub && isViewConflictError(err)) void hub.refresh({ force: true });
    throw err;
  }
}
