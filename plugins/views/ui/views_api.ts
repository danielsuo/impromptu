// plugins/views/ui/views_api.ts — `/api/views/*` client, shared reactive catalog store,
// partitioned offline IDB hydration (`snap:views_catalog`), SSE sync, and `E_OFFLINE_ONE_WAY` gate.

import { getDefaultImpClient } from '@imp/core/host/client';
import { mintClientOpId } from '@imp/core/dispatch';
import { type PurgeTarget, onCrossTabPurge } from '@imp/core/idb';
import { isPlainObject, unref, type CallActionRequest, type UiState } from '@imp/core/mount';
import { type ReadonlySignal, effect, signal } from '@imp/core/reactive';
import {
  ERR_OFFLINE_ONE_WAY,
  MAX_CACHED_DETAILS,
  MAX_CACHED_RENDERED,
  formatErrorMessage,
  isAbortError,
  trimRecordLru,
  viewsSnapKey,
} from './views_model.js';
import type {
  ClassDeletionPlan,
  JsonValue,
  ViewClassDeletePlanReq,
  ViewClassDeleteReq,
  ViewClassDeleteResp,
  ViewClassForkReq,
  ViewClassForkResp,
  ViewClassGetResp,
  ViewClassListResp,
  ViewClassRecord,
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
  ViewInstanceUpdateReq,
  ViewRenderReq,
  ViewRenderResp,
  ViewsCachedPayload,
  ViewsHttpClient,
  ViewsOfflineCacheLike,
  ViewsStoreDeltaEvent,
  ViewsWidgetHost,
} from './views_types.js';

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const SSE_DEBOUNCE_MS = 160;
const DEFAULT_WARM_DELAY_MS = 1_200;
const WARM_IDLE_TIMEOUT_MS = 2_000;
const MAX_L1_SCOPES = 8;
const METHOD_SEG_RE = /^[a-z][a-z0-9_-]{0,62}$/;
const PLUGIN_CLASS_ID_RE = /^[a-z][a-z0-9_-]{0,62}\.[a-z][a-z0-9_-]{0,47}$/;
const VIEW_NODE_TAGS: ReadonlySet<string> = new Set([
  'view_class',
  'view_instance',
  'view_revision',
  'view_deletion_journal',
]);
const VIEW_EDGE_KINDS: ReadonlySet<string> = new Set([
  'instance_of',
  'revision_of',
  'owned_by_class',
  'placed_in',
  'follows_selection',
]);
const VIEW_ID_PREFIXES = ['vc_', 'vi_', 'vrev_', 'vdel_'] as const;
const NOISE_ID_PREFIXES = ['agent:', 'blob:', 'lock-', 'state:'] as const;
const SLOW_NET_TYPES: ReadonlySet<string> = new Set(['slow-2g', '2g', '3g']);

function hasViewTag(tags: readonly string[]): boolean {
  for (const t of tags) {
    if (VIEW_NODE_TAGS.has(t) || t.startsWith('view:')) return true;
  }
  return false;
}

function isNoiseNodeId(id: string): boolean {
  return NOISE_ID_PREFIXES.some((p) => id.startsWith(p));
}

function isViewNodeId(id: string, knownIds?: ReadonlySet<string>): boolean {
  if (knownIds?.has(id)) return true;
  if (VIEW_ID_PREFIXES.some((p) => id.startsWith(p))) return true;
  return PLUGIN_CLASS_ID_RE.test(id);
}

/**
 * Returns `true` when a Store sync delta or resync can affect `/api/views/{classes,instances}`.
 * Ignores high-frequency unrelated commits (`agent:*` heartbeats, tasks, messages, quota/state).
 */
export function isViewsRelevantDelta(
  ev: ViewsStoreDeltaEvent,
  knownIds?: ReadonlySet<string>,
): boolean {
  if (ev.kind === 'resync') return true;
  for (const op of ev.ops) {
    switch (op.kind) {
      case 'put_node':
        if (knownIds?.has(op.node.id)) return true;
        if (!isNoiseNodeId(op.node.id) && hasViewTag(op.node.tags)) return true;
        break;
      case 'set_tags':
        if (knownIds?.has(op.id)) return true;
        if (!isNoiseNodeId(op.id) && (hasViewTag(op.tags) || isViewNodeId(op.id, knownIds))) return true;
        break;
      case 'patch_node':
      case 'delete_node':
        if (isViewNodeId(op.id, knownIds)) return true;
        break;
      case 'put_edge':
        if (VIEW_EDGE_KINDS.has(op.edge.kind)) return true;
        break;
      case 'delete_edge':
        if (op.edgeKind && VIEW_EDGE_KINDS.has(op.edgeKind)) return true;
        break;
      case 'table_put':
        if (op.row.table === 'plugins' && String(op.row.pk) === 'views') return true;
        break;
      case 'table_patch':
      case 'table_delete':
        if (op.table === 'plugins' && String(op.pk) === 'views') return true;
        break;
      case 'emit_event':
        if (op.eventKind.startsWith('view.') || op.eventKind === 'block_catalog.updated') return true;
        break;
      default:
        break;
    }
  }
  return false;
}

export class ViewsApiError extends Error {
  readonly code: string;
  constructor(code: string, message: string) {
    super(message);
    this.name = 'ViewsApiError';
    this.code = code;
  }
}

export function offlineOneWayError(action: string): ViewsApiError {
  return new ViewsApiError(
    ERR_OFFLINE_ONE_WAY,
    `${ERR_OFFLINE_ONE_WAY}: '${action}' is a one-way action and is blocked while offline.`,
  );
}

export function resolveOfflineCache(explicit?: ViewsOfflineCacheLike | null): ViewsOfflineCacheLike | null {
  if (explicit === null) return null;
  const cand = explicit ?? (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!cand || typeof cand !== 'object') return null;
  const rec = cand as Record<string, unknown>;
  if (typeof rec['getPage'] === 'function' && typeof rec['putPage'] === 'function') {
    return cand as ViewsOfflineCacheLike;
  }
  return null;
}

export function isOfflineNow(state: UiState, doc?: Document): boolean {
  if (state.sync?.peek().phase === 'offline') return true;
  const nav = doc?.defaultView?.navigator ?? globalThis.navigator;
  if (nav && nav.onLine === false) return true;
  return false;
}

export interface ViewsApi {
  listClasses(opts: { readonly includeTrashed?: boolean; readonly limit?: number }, sig: AbortSignal): Promise<ViewClassListResp>;
  getClass(classId: string, opts: { readonly version?: number; readonly includeRevisions?: boolean }, sig: AbortSignal): Promise<ViewClassGetResp>;
  saveClass(req: ViewClassSaveReq, sig: AbortSignal, opId?: string): Promise<ViewClassSaveResp>;
  forkClass(req: ViewClassForkReq, sig: AbortSignal, opId?: string): Promise<ViewClassForkResp>;
  revertClass(req: ViewClassRevertReq, sig: AbortSignal, opId?: string): Promise<ViewClassRevertResp>;
  deletePlan(req: ViewClassDeletePlanReq, sig: AbortSignal): Promise<ClassDeletionPlan>;
  deleteClass(req: ViewClassDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewClassDeleteResp>;
  restoreClass(classId: string, expectedVersion: number | undefined, sig: AbortSignal, opId?: string): Promise<ViewClassRestoreResp>;
  listInstances(opts: { readonly includeClosed?: boolean; readonly limit?: number }, sig: AbortSignal): Promise<ViewInstanceListResp>;
  createInstance(req: ViewInstanceCreateReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceRecord>;
  updateInstance(req: ViewInstanceUpdateReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceRecord>;
  moveInstance(req: ViewInstanceMoveReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceMoveResp>;
  deleteInstance(req: ViewInstanceDeleteReq, sig: AbortSignal, opId?: string): Promise<ViewInstanceDeleteResp>;
  renderView(req: ViewRenderReq, sig: AbortSignal): Promise<ViewRenderResp>;
  callWidgetAction(req: CallActionRequest): Promise<unknown>;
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
  const post = <T>(path: string, body: unknown, sig: AbortSignal, opId = mintClientOpId()): Promise<T> =>
    client.json<T>(url(path), {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'Idempotency-Key': opId },
      body: JSON.stringify(body),
      signal: sig,
    });
  const enc = encodeURIComponent;

  return {
    listClasses: (opts, sig) =>
      client.json<ViewClassListResp>(
        url('/api/views/classes', {
          ...(opts.includeTrashed ? { include_trashed: true } : {}),
          limit: opts.limit ?? 200,
        }),
        { signal: sig },
      ),
    getClass: (classId, opts, sig) =>
      client.json<ViewClassGetResp>(
        url(`/api/views/classes/${enc(classId)}`, {
          version: opts.version,
          ...(opts.includeRevisions ? { include_revisions: true } : {}),
        }),
        { signal: sig },
      ),
    saveClass: (req, sig, opId) => {
      if (req.approve_widening && isOffline()) return Promise.reject(offlineOneWayError('view_class_save (approve_widening)'));
      return post<ViewClassSaveResp>('/api/views/classes', req, sig, opId);
    },
    forkClass: (req, sig, opId) =>
      post<ViewClassForkResp>(`/api/views/classes/${enc(req.source_class_id)}/fork`, req, sig, opId),
    revertClass: (req, sig, opId) =>
      post<ViewClassRevertResp>(`/api/views/classes/${enc(req.class_id)}/revert`, req, sig, opId),
    deletePlan: (req, sig) =>
      client.json<ClassDeletionPlan>(
        url(`/api/views/classes/${enc(req.class_id)}/delete-plan`, {
          instance_policy: req.instance_policy,
          data_policy: req.data_policy,
          trash_ttl_ms: req.trash_ttl_ms,
        }),
        { signal: sig },
      ),
    deleteClass: (req, sig, opId) => {
      if (isOffline() || req.offline === true) return Promise.reject(offlineOneWayError('view_class_delete'));
      return post<ViewClassDeleteResp>(`/api/views/classes/${enc(req.class_id)}/delete`, req, sig, opId);
    },
    restoreClass: (classId, expectedVersion, sig, opId) =>
      post<ViewClassRestoreResp>(
        `/api/views/classes/${enc(classId)}/restore`,
        { class_id: classId, ...(expectedVersion !== undefined ? { expected_version: expectedVersion } : {}) },
        sig,
        opId,
      ),
    listInstances: (opts, sig) =>
      client.json<ViewInstanceListResp>(
        url('/api/views/instances', {
          ...(opts.includeClosed ? { include_closed: true } : {}),
          limit: opts.limit ?? 200,
        }),
        { signal: sig },
      ),
    createInstance: (req, sig, opId) =>
      post<ViewInstanceRecord>('/api/views/instances', req, sig, opId),
    updateInstance: (req, sig, opId) =>
      post<ViewInstanceRecord>(`/api/views/instances/${enc(req.instance_id)}`, req, sig, opId),
    moveInstance: (req, sig, opId) =>
      post<ViewInstanceMoveResp>(`/api/views/instances/${enc(req.instance_id)}/move`, req, sig, opId),
    deleteInstance: (req, sig, opId) =>
      post<ViewInstanceDeleteResp>(`/api/views/instances/${enc(req.instance_id)}/delete`, req, sig, opId),
    renderView: (req, sig) =>
      client.json<ViewRenderResp>(
        url('/api/views/render', {
          class_id: req.class_id,
          instance_id: req.instance_id,
          version: req.version,
          mode: req.mode,
        }),
        { signal: sig },
      ),
    async callWidgetAction(req) {
      if (req.door === 'one-way' && isOffline()) throw offlineOneWayError(req.commandId);
      const parts = req.method.split('.');
      if (parts.length < 3 || !METHOD_SEG_RE.test(parts[0]!) || !METHOD_SEG_RE.test(parts[1]!)) {
        throw new ViewsApiError('E_INVALID_ACTION', `Invalid plugin action method '${req.method}'`);
      }
      const [plugin, kind, ...rest] = parts;
      const action = rest.join('.');
      if (!action) throw new ViewsApiError('E_INVALID_ACTION', `Missing action in '${req.method}'`);
      const res = await client.json<{ ok?: boolean; state?: unknown; error?: string }>(
        url(`/api/plugins/widgets/${enc(plugin!)}/${enc(kind!)}/action`),
        {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ action, payload: req.args, client_op_id: req.clientOpId }),
          ...(req.signal ? { signal: req.signal } : {}),
        },
      );
      if (res.ok === false) throw new ViewsApiError('E_ACTION_FAILED', res.error || 'Plugin action failed');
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
  readonly getStoreId: () => string;
  readonly isOffline: () => boolean;
  refresh(opts?: { readonly force?: boolean }): Promise<void>;
  upsertClass(rec: ViewClassRecord): void;
  upsertInstance(rec: ViewInstanceRecord): void;
  overlayInstance(
    id: string,
    fn: (cur: ViewInstanceRecord | null) => ViewInstanceRecord | null,
  ): ViewInstanceOverlayHandle;
  waitInstance(id: string): Promise<void>;
  getCachedRender(key: string): ViewRenderResp | undefined;
  fetchRender(req: ViewRenderReq, key: string, sig: AbortSignal, opts?: { readonly force?: boolean }): Promise<ViewRenderResp>;
  getCachedDetail(classId: string): ViewClassGetResp | undefined;
  fetchDetail(classId: string, sig: AbortSignal, opts?: { readonly force?: boolean }): Promise<ViewClassGetResp>;
  persist(): void;
}

function parseCachedPayload(raw: unknown): ViewsCachedPayload | null {
  if (!isPlainObject(raw) || raw['v'] !== 1) return null;
  if (!Array.isArray(raw['classes']) || !Array.isArray(raw['instances'])) return null;
  return {
    v: 1,
    saved_at_ms: typeof raw['saved_at_ms'] === 'number' ? raw['saved_at_ms'] : 0,
    classes: raw['classes'] as readonly ViewClassRecord[],
    instances: raw['instances'] as readonly ViewInstanceRecord[],
    rendered: isPlainObject(raw['rendered']) ? (raw['rendered'] as Record<string, ViewRenderResp>) : {},
    details: isPlainObject(raw['details']) ? (raw['details'] as Record<string, ViewClassGetResp>) : {},
  };
}

interface ViewsScope {
  readonly key: string;
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName: string;
}

interface PendingL1Entry {
  readonly scope: ViewsScope;
  readonly cache: ViewsOfflineCacheLike;
  readonly payload: ViewsCachedPayload;
  readonly stale: boolean;
  readonly gen: number;
}

type CatalogPair = readonly [ViewClassListResp, ViewInstanceListResp];

interface SharedFlight<T> {
  readonly scope?: ViewsScope;
  readonly promise: Promise<T>;
  readonly ac: AbortController;
  waiters: number;
}

interface HubEntry {
  readonly hub: ViewsHub;
  refs: number;
  dispose(): void;
}

const hubsByDoc = new WeakMap<Document, Map<string, HubEntry>>();
const pendingL1ByDoc = new WeakMap<Document, Map<string, PendingL1Entry>>();
const flightsByDoc = new WeakMap<Document, Map<string, SharedFlight<CatalogPair>>>();
const scopeGenByDoc = new WeakMap<Document, Map<string, number>>();

function docMap<V>(wm: WeakMap<Document, Map<string, V>>, doc: Document): Map<string, V> {
  let m = wm.get(doc);
  if (!m) { m = new Map(); wm.set(doc, m); }
  return m;
}

function makeAbortError(): Error {
  return Object.assign(new Error('Aborted'), { name: 'AbortError' });
}

function isAuthError(err: unknown): boolean {
  if (!err || typeof err !== 'object') return false;
  const r = err as { status?: unknown; code?: unknown; name?: unknown };
  return r.status === 401 || r.code === 'auth_required' || r.name === 'AuthRequiredError';
}

function isSyncAuthRequired(state: UiState): boolean {
  const s = state.sync?.peek();
  return Boolean(s && (s.authRequired === true || s.phase === 'paused_auth'));
}

function isConstrainedNetwork(doc: Document): boolean {
  const nav = (doc.defaultView?.navigator ?? globalThis.navigator) as
    | (Navigator & { readonly connection?: { readonly saveData?: boolean; readonly effectiveType?: string } })
    | undefined;
  const conn = nav?.connection;
  if (!conn) return false;
  if (conn.saveData === true) return true;
  return typeof conn.effectiveType === 'string' && SLOW_NET_TYPES.has(conn.effectiveType);
}

function resolveScope(
  cache: ViewsOfflineCacheLike | null,
  storeId: string,
  host: ViewsWidgetHost | undefined,
): ViewsScope {
  const p = cache?.partition;
  const instanceId = p?.instanceId ?? '';
  const principalHash = p?.principalHash ?? '';
  const dbName = p?.dbName ?? '';
  const viewer = host?.getViewerUserName?.() ?? '';
  return {
    key: `${instanceId}\0${principalHash}\0${storeId}\0${viewer}`,
    instanceId,
    principalHash,
    storeId,
    dbName,
  };
}

function cacheMatchesStore(cache: ViewsOfflineCacheLike | null, storeId: string): cache is ViewsOfflineCacheLike {
  return Boolean(cache && (!cache.partition || cache.partition.storeId === storeId));
}

function matchesPurgeTarget(target: PurgeTarget, scope: ViewsScope): boolean {
  if (!target) return true;
  if (typeof target === 'string') return !scope.dbName || target === scope.dbName;
  return !scope.instanceId || target.instanceId === scope.instanceId;
}

function currentScopeGen(doc: Document, scopeKey: string): number {
  return scopeGenByDoc.get(doc)?.get(scopeKey) ?? 0;
}

function bumpScopeGen(doc: Document, scopeKey: string): number {
  const m = docMap(scopeGenByDoc, doc);
  const next = (m.get(scopeKey) ?? 0) + 1;
  m.set(scopeKey, next);
  return next;
}

function clearScopeMemory(doc: Document, scopeKey: string, abortFlight: boolean): void {
  bumpScopeGen(doc, scopeKey);
  pendingL1ByDoc.get(doc)?.delete(scopeKey);
  if (abortFlight) {
    const fm = flightsByDoc.get(doc);
    const fl = fm?.get(scopeKey);
    if (fl) { fm?.delete(scopeKey); fl.ac.abort(); }
  }
}

function purgeDocMemory(doc: Document, target: PurgeTarget): void {
  const l1 = pendingL1ByDoc.get(doc);
  if (l1) {
    for (const [k, e] of [...l1]) {
      if (matchesPurgeTarget(target, e.scope)) { l1.delete(k); bumpScopeGen(doc, k); }
    }
  }
  const fm = flightsByDoc.get(doc);
  if (fm) {
    for (const [k, fl] of [...fm]) {
      if (!fl.scope || matchesPurgeTarget(target, fl.scope)) { fm.delete(k); bumpScopeGen(doc, k); fl.ac.abort(); }
    }
  }
}

function peekHostCache(
  cache: ViewsOfflineCacheLike,
  scope: ViewsScope,
  key: string,
): { readonly payload: unknown; readonly stale?: boolean } | null {
  if (typeof cache.peekPage !== 'function') return null;
  try {
    return cache.peekPage<unknown>(key, {
      allowStale: true,
      ...(cache.partition
        ? { instanceId: scope.instanceId, principalHash: scope.principalHash, storeId: scope.storeId }
        : {}),
    });
  } catch {
    return null;
  }
}

function readScopedL1(
  doc: Document,
  cache: ViewsOfflineCacheLike | null,
  scope: ViewsScope,
  key: string,
): { readonly payload: unknown; readonly stale: boolean } | null {
  if (!cacheMatchesStore(cache, scope.storeId)) return null;
  const hit = peekHostCache(cache, scope, key);
  if (hit) return { payload: hit.payload, stale: Boolean(hit.stale) };
  const pending = pendingL1ByDoc.get(doc)?.get(scope.key);
  if (pending && pending.cache === cache && pending.gen === currentScopeGen(doc, scope.key)) {
    return { payload: pending.payload, stale: pending.stale };
  }
  return null;
}

function writeScopedCache(
  doc: Document,
  cache: ViewsOfflineCacheLike,
  scope: ViewsScope,
  key: string,
  payload: ViewsCachedPayload,
  stale: boolean,
  asOfSeq: number | undefined,
): void {
  const gen = currentScopeGen(doc, scope.key);
  const l1 = docMap(pendingL1ByDoc, doc);
  const entry: PendingL1Entry = { scope, cache, payload, stale, gen };
  l1.delete(scope.key);
  if (l1.size >= MAX_L1_SCOPES) {
    const oldest = l1.keys().next().value;
    if (oldest !== undefined) l1.delete(oldest);
  }
  l1.set(scope.key, entry);
  void cache.putPage({
    key,
    scopeKey: 'snap',
    kind: 'snap',
    payload: payload as unknown as JsonValue,
    ...(typeof asOfSeq === 'number' && asOfSeq >= 0 ? { asOfSeq } : {}),
    stale,
  }).then((ok) => {
    // Once committed, host offlineCache L1 is the sole owner so clearMemory() cannot be resurrected.
    if (l1.get(scope.key) === entry && (ok || typeof cache.peekPage === 'function')) {
      l1.delete(scope.key);
    }
  }).catch(() => {
    if (l1.get(scope.key) === entry) l1.delete(scope.key);
  });
}

function joinFlight<T>(
  map: Map<string, SharedFlight<T>>,
  key: string,
  callerSig: AbortSignal,
  force: boolean,
  start: (sig: AbortSignal) => Promise<T>,
  scope?: ViewsScope,
): Promise<T> {
  if (callerSig.aborted) return Promise.reject(makeAbortError());
  let flight = force ? undefined : map.get(key);
  if (!flight || flight.ac.signal.aborted) {
    const fac = new AbortController();
    const created: SharedFlight<T> = {
      ...(scope ? { scope } : {}),
      ac: fac,
      waiters: 0,
      promise: start(fac.signal),
    };
    const clear = (): void => { if (map.get(key) === created) map.delete(key); };
    created.promise.then(clear, clear);
    map.set(key, created);
    flight = created;
  }
  const active = flight;
  active.waiters += 1;
  return new Promise<T>((resolve, reject) => {
    let settled = false;
    const onAbort = (): void => {
      if (settled) return;
      settled = true;
      active.waiters -= 1;
      if (active.waiters <= 0) {
        if (map.get(key) === active) map.delete(key);
        active.ac.abort();
      }
      reject(makeAbortError());
    };
    callerSig.addEventListener('abort', onAbort, { once: true });
    active.promise.then(
      (res) => {
        if (settled) return;
        settled = true;
        active.waiters = Math.max(0, active.waiters - 1);
        callerSig.removeEventListener('abort', onAbort);
        resolve(res);
      },
      (err: unknown) => {
        if (settled) return;
        settled = true;
        active.waiters = Math.max(0, active.waiters - 1);
        callerSig.removeEventListener('abort', onAbort);
        reject(err);
      },
    );
  });
}

function fetchCatalogPair(
  doc: Document,
  scope: ViewsScope,
  api: ViewsApi,
  callerSig: AbortSignal,
  force: boolean,
): Promise<CatalogPair> {
  return joinFlight(
    docMap(flightsByDoc, doc),
    scope.key,
    callerSig,
    force,
    (sig) => Promise.all([
      api.listClasses({ includeTrashed: true, limit: 200 }, sig),
      api.listInstances({ includeClosed: false, limit: 200 }, sig),
    ]),
    scope,
  );
}

function catalogSig(
  classes: readonly ViewClassRecord[],
  instances: readonly ViewInstanceRecord[],
): string {
  let out = `${classes.length}:${instances.length}`;
  for (const r of classes) {
    const c = r.class;
    out += `|${c.id}:${r.node_version}:${r.updated_at_ms ?? 0}:${c.class_version}:${c.lkg_version}:${c.staged_version ?? ''}:${c.lifecycle}:${c.spec_sha256}`;
  }
  out += '#';
  for (const r of instances) {
    const i = r.instance;
    out += `|${i.id}:${r.node_version}:${r.updated_at_ms ?? 0}:${i.lifecycle}:${i.surface}:${i.placement.order}`;
  }
  return out;
}

/**
 * Primes `snap:views_catalog` from IDB into host L1 (zero network) and, when cold on a healthy
 * visible live session outside `/?view=views`, runs one idle single-flight catalog warm so the
 * first navigation into Views paints on frame 0.
 */
export function scheduleViewsCatalogWarm(
  host: ViewsWidgetHost,
  opts?: { readonly delayMs?: number },
): () => void {
  const doc = host.document;
  const state = host.state;
  if (!doc || !state || host.signal?.aborted) return () => {};
  const ac = new AbortController();
  const getStoreId = (): string => host.getStoreId?.() || state.sync?.peek().storeId || 'default';
  const getCache = (): ViewsOfflineCacheLike | null => resolveOfflineCache(host.offlineCache);
  const initCache = getCache();
  const initScope = resolveScope(initCache, getStoreId(), host);
  const initKey = viewsSnapKey(initScope.storeId);

  let timer: ReturnType<typeof setTimeout> | null = null;
  let idleId: number | null = null;
  let writtenScopeKey: string | null = null;
  const win = doc.defaultView as
    | (Window & {
        requestIdleCallback?: (cb: () => void, o?: { timeout: number }) => number;
        cancelIdleCallback?: (id: number) => void;
      })
    | null;

  const stop = (): void => {
    if (ac.signal.aborted) return;
    if (timer !== null) { clearTimeout(timer); timer = null; }
    if (idleId !== null) { win?.cancelIdleCallback?.(idleId); idleId = null; }
    ac.abort();
    const pending = pendingL1ByDoc.get(doc);
    pending?.delete(initScope.key);
    if (writtenScopeKey !== null) pending?.delete(writtenScopeKey);
  };
  host.signal?.addEventListener('abort', stop, { once: true });
  onCrossTabPurge((target) => {
    purgeDocMemory(doc, target);
    if (matchesPurgeTarget(target, resolveScope(getCache(), getStoreId(), host))) stop();
  }, ac.signal);

  // Zero-network IDB -> L1 prime so warm reloads and offline switches hit peekPage synchronously.
  const idbPrime: Promise<unknown> =
    cacheMatchesStore(initCache, initScope.storeId) && !peekHostCache(initCache, initScope, initKey)
      ? initCache.getPage<unknown>(initKey).catch(() => null)
      : Promise.resolve(null);

  if (host.view?.peek() === 'views') return stop;

  const canWarm = (): boolean =>
    !ac.signal.aborted
    && doc.visibilityState !== 'hidden'
    && host.view?.peek() !== 'views'
    && !isOfflineNow(state, doc)
    && !isSyncAuthRequired(state)
    && state.sync?.peek().phase === 'live'
    && !isConstrainedNetwork(doc);

  const runWarm = async (): Promise<void> => {
    if (!canWarm()) return;
    const primed = await idbPrime;
    if (!canWarm()) return;
    const cache = getCache();
    const sid = getStoreId();
    if (!cacheMatchesStore(cache, sid)) return;
    const scope = resolveScope(cache, sid, host);
    const key = viewsSnapKey(sid);
    if (hubsByDoc.get(doc)?.has(scope.key)) return;
    if (readScopedL1(doc, cache, scope, key)) return;
    if (scope.key === initScope.key && primed && typeof cache.peekPage !== 'function') return;
    if (scope.key !== initScope.key) {
      const existing = await cache.getPage<unknown>(key).catch(() => null);
      if (existing || !canWarm() || hubsByDoc.get(doc)?.has(scope.key)) return;
    }
    const gen = currentScopeGen(doc, scope.key);
    const client = host.client ?? getDefaultImpClient();
    const api = createViewsApi(client, () => sid, () => isOfflineNow(state, doc));
    try {
      const [cRes, iRes] = await fetchCatalogPair(doc, scope, api, ac.signal, false);
      if (
        ac.signal.aborted
        || isSyncAuthRequired(state)
        || currentScopeGen(doc, scope.key) !== gen
        || resolveScope(getCache(), getStoreId(), host).key !== scope.key
        || hubsByDoc.get(doc)?.has(scope.key)
      ) {
        return;
      }
      const payload: ViewsCachedPayload = {
        v: 1,
        saved_at_ms: Date.now(),
        classes: cRes.classes,
        instances: iRes.instances,
        rendered: {},
        details: {},
      };
      writtenScopeKey = scope.key;
      writeScopedCache(doc, cache, scope, key, payload, false, state.sync?.peek().lastSeq);
    } catch (err) {
      if (isAuthError(err)) {
        clearScopeMemory(doc, scope.key, true);
        void cache.handleAuthRequired?.().catch(() => undefined);
      }
    }
  };

  const delayMs = Math.max(0, opts?.delayMs ?? DEFAULT_WARM_DELAY_MS);
  timer = setTimeout(() => {
    timer = null;
    if (!canWarm()) return;
    if (typeof win?.requestIdleCallback === 'function') {
      idleId = win.requestIdleCallback(() => {
        idleId = null;
        void runWarm();
      }, { timeout: WARM_IDLE_TIMEOUT_MS });
    } else {
      void runWarm();
    }
  }, delayMs);
  unref(timer);
  return stop;
}

/** Acquires a per-document, per-scope shared `ViewsHub` coordinating catalog, dashboard, and detail host. */
export function acquireViewsHub(
  doc: Document,
  state: UiState,
  host: ViewsWidgetHost | undefined,
  consumerSignal: AbortSignal,
): ViewsHub {
  const getStoreId = (): string => host?.getStoreId?.() || state.sync?.peek().storeId || 'default';
  const key = resolveScope(resolveOfflineCache(host?.offlineCache), getStoreId(), host).key;
  const map = docMap(hubsByDoc, doc);
  let entry = map.get(key);
  if (!entry) {
    entry = createHubEntry(doc, state, host, getStoreId);
    map.set(key, entry);
  }
  const active = entry;
  active.refs += 1;
  consumerSignal.addEventListener('abort', () => {
    active.refs -= 1;
    if (active.refs <= 0) {
      active.dispose();
      if (map.get(key) === active) map.delete(key);
    }
  }, { once: true });
  return active.hub;
}

function createHubEntry(
  doc: Document,
  state: UiState,
  host: ViewsWidgetHost | undefined,
  getStoreId: () => string,
): HubEntry {
  const ac = new AbortController();
  const client = host?.client ?? getDefaultImpClient();
  const getCache = (): ViewsOfflineCacheLike | null => resolveOfflineCache(host?.offlineCache);
  const isOffline = (): boolean => isOfflineNow(state, doc);
  const api = createViewsApi(client, getStoreId, isOffline);
  const curScope = (): ViewsScope => resolveScope(getCache(), getStoreId(), host);
  const snapKey = (): string => viewsSnapKey(getStoreId());

  let rendered: Record<string, ViewRenderResp> = {};
  let details: Record<string, ViewClassGetResp> = {};
  let lastDataSig = '';
  let lastPersistedSig = '';
  let epoch = 0;
  let seenScope = curScope();
  let baseInstances: readonly ViewInstanceRecord[] = [];
  interface InstOverlay {
    readonly token: number;
    readonly fn: (cur: ViewInstanceRecord | null) => ViewInstanceRecord | null;
    readonly done: Promise<void>;
    readonly resolve: () => void;
  }
  const instOverlays = new Map<string, InstOverlay>();
  const committedInst = new Map<string, { readonly gen: number; readonly rec: ViewInstanceRecord }>();
  let overlaySeq = 0;
  let instMutGen = 0;
  const projectInstances = (): readonly ViewInstanceRecord[] => {
    if (instOverlays.size === 0) return baseInstances;
    const out: ViewInstanceRecord[] = [];
    const seen = new Set<string>();
    for (const r of baseInstances) {
      const ov = instOverlays.get(r.instance.id);
      if (!ov) { out.push(r); continue; }
      seen.add(r.instance.id);
      const next = ov.fn(r);
      if (next) out.push(next);
    }
    for (const [id, ov] of instOverlays) {
      if (seen.has(id)) continue;
      const next = ov.fn(null);
      if (next) out.push(next);
    }
    return out;
  };
  const snap = signal<ViewsSnapshot>({
    classes: [],
    instances: [],
    loading: !isSyncAuthRequired(state),
    hydrated: false,
    fromCache: false,
    stale: false,
    offline: isOffline(),
    error: null,
    seq: state.sync?.peek().lastSeq ?? 0,
    rev: 0,
  });

  const patch = (p: Partial<ViewsSnapshot>): void => {
    const cur = snap.peek();
    snap.value = { ...cur, ...p, rev: cur.rev + 1 };
  };

  const knownNodeIds = (): Set<string> => {
    const cur = snap.peek();
    const ids = new Set<string>();
    for (const c of cur.classes) ids.add(c.class.id);
    for (const r of baseInstances) ids.add(r.instance.id);
    for (const r of cur.instances) ids.add(r.instance.id);
    return ids;
  };

  const applyCache = (raw: unknown, stale: boolean): boolean => {
    const parsed = parseCachedPayload(raw);
    if (!parsed) return false;
    rendered = { ...parsed.rendered, ...rendered };
    details = { ...parsed.details, ...details };
    const sig = catalogSig(parsed.classes, parsed.instances);
    lastDataSig = sig;
    if (!stale) lastPersistedSig = sig;
    baseInstances = parsed.instances;
    patch({
      classes: parsed.classes,
      instances: projectInstances(),
      hydrated: true,
      fromCache: true,
      stale: stale || isOffline(),
      loading: false,
      error: null,
    });
    return true;
  };

  const seedFromL1 = (): boolean => {
    if (isSyncAuthRequired(state)) return false;
    const sc = curScope();
    const hit = readScopedL1(doc, getCache(), sc, viewsSnapKey(sc.storeId));
    return hit ? applyCache(hit.payload, hit.stale) : false;
  };

  // Synchronous L1 peek for zero-flash warm mounts.
  let cacheReadDone = seedFromL1();

  const persist = (): void => {
    if (ac.signal.aborted || isSyncAuthRequired(state)) return;
    const cache = getCache();
    const sc = curScope();
    if (!cacheMatchesStore(cache, sc.storeId)) return;
    const cur = snap.peek();
    if (!cur.hydrated) return;
    const payload: ViewsCachedPayload = {
      v: 1,
      saved_at_ms: Date.now(),
      classes: cur.classes,
      instances: baseInstances,
      rendered: trimRecordLru(rendered, MAX_CACHED_RENDERED),
      details: trimRecordLru(details, MAX_CACHED_DETAILS),
    };
    lastPersistedSig = cur.stale ? '' : catalogSig(cur.classes, baseInstances);
    writeScopedCache(doc, cache, sc, viewsSnapKey(sc.storeId), payload, cur.stale, state.sync?.peek().lastSeq);
  };

  let inflight: Promise<void> | null = null;
  let queuedForce = false;
  let loadAc: AbortController | null = null;
  const renderInflight = new Map<string, SharedFlight<ViewRenderResp>>();

  const wipeLocal = (scopeKey: string, notifyAuth: boolean, loading: boolean, errMsg: string | null = null): void => {
    epoch += 1;
    queuedForce = false;
    inflight = null;
    loadAc?.abort();
    loadAc = null;
    for (const fl of renderInflight.values()) fl.ac.abort();
    renderInflight.clear();
    for (const ov of instOverlays.values()) ov.resolve();
    instOverlays.clear();
    committedInst.clear();
    baseInstances = [];
    rendered = {};
    details = {};
    lastDataSig = '';
    lastPersistedSig = '';
    cacheReadDone = false;
    clearScopeMemory(doc, scopeKey, true);
    if (notifyAuth) {
      const cache = getCache();
      cache?.clearMemory?.();
      void cache?.handleAuthRequired?.().catch(() => undefined);
    }
    patch({
      classes: [],
      instances: [],
      loading,
      hydrated: false,
      fromCache: false,
      stale: false,
      offline: isOffline(),
      error: errMsg,
    });
  };

  const hydrateFromIdb = async (myEpoch: number, sc: ViewsScope): Promise<void> => {
    const cache = getCache();
    if (cacheReadDone || !cacheMatchesStore(cache, sc.storeId)) {
      if (cache) cacheReadDone = true;
      return;
    }
    cacheReadDone = true;
    const startGen = instMutGen;
    const hit = await cache.getPage<unknown>(snapKey()).catch(() => null);
    if (ac.signal.aborted || epoch !== myEpoch || instMutGen !== startGen || !hit || isSyncAuthRequired(state)) return;
    if (!snap.peek().hydrated || snap.peek().fromCache) {
      applyCache(hit.payload, Boolean(hit.stale));
    }
  };

  const refresh = async (opts?: { readonly force?: boolean }): Promise<void> => {
    if (ac.signal.aborted || isSyncAuthRequired(state)) return;
    if (inflight) {
      if (opts?.force) queuedForce = true;
      return inflight;
    }
    const myEpoch = epoch;
    const sc = curScope();
    const force = Boolean(opts?.force);
    const run = async (): Promise<void> => {
      const idbJob = hydrateFromIdb(myEpoch, sc);
      const off = isOffline();
      if (off) {
        await idbJob;
        if (ac.signal.aborted || epoch !== myEpoch) return;
        const cur = snap.peek();
        patch({ loading: false, offline: true, stale: cur.hydrated, error: null });
        return;
      }
      if (!snap.peek().hydrated && (!snap.peek().loading || snap.peek().error !== null)) {
        patch({ loading: true, error: null });
      }
      loadAc?.abort();
      const lac = (loadAc = new AbortController());
      const onAbort = (): void => lac.abort();
      ac.signal.addEventListener('abort', onAbort, { once: true });
      const startedGen = instMutGen;
      try {
        const [cRes, iRes] = await fetchCatalogPair(doc, sc, api, lac.signal, force || committedInst.size > 0);
        if (ac.signal.aborted || lac.signal.aborted || epoch !== myEpoch) return;
        let nextBase: ViewInstanceRecord[];
        if (committedInst.size > 0) {
          const seen = new Set<string>();
          nextBase = iRes.instances.map((r) => {
            const c = committedInst.get(r.instance.id);
            if (!c || c.gen <= startedGen) return r;
            seen.add(r.instance.id);
            return c.rec;
          });
          for (const [id, c] of [...committedInst]) {
            if (c.gen <= startedGen) committedInst.delete(id);
            else if (!seen.has(id)) nextBase.push(c.rec);
          }
        } else {
          nextBase = [...iRes.instances];
        }
        baseInstances = nextBase;
        const nowOff = isOffline();
        const nextSig = catalogSig(cRes.classes, nextBase);
        const cur = snap.peek();
        const sameData = cur.hydrated && nextSig === lastDataSig;
        const sameFlags = !cur.loading && !cur.fromCache && !cur.stale && cur.offline === nowOff && cur.error === null;
        if (!sameData || !sameFlags) {
          lastDataSig = nextSig;
          patch({
            classes: cRes.classes,
            instances: projectInstances(),
            loading: false,
            hydrated: true,
            fromCache: false,
            stale: false,
            offline: nowOff,
            error: null,
            seq: state.sync?.peek().lastSeq ?? cur.seq,
          });
        }
        if (nextSig !== lastPersistedSig) persist();
      } catch (err) {
        if (ac.signal.aborted || epoch !== myEpoch || isAbortError(err)) return;
        if (isAuthError(err)) {
          wipeLocal(sc.key, true, false, formatErrorMessage(err));
          return;
        }
        await idbJob;
        if (ac.signal.aborted || epoch !== myEpoch) return;
        const nowOff = isOffline();
        const cur = snap.peek();
        patch({
          loading: false,
          offline: nowOff,
          stale: cur.hydrated,
          error: nowOff ? null : formatErrorMessage(err),
        });
      } finally {
        ac.signal.removeEventListener('abort', onAbort);
        if (loadAc === lac) loadAc = null;
      }
    };
    const job: Promise<void> = run().finally(() => {
      if (inflight !== job) return;
      inflight = null;
      if (queuedForce && !ac.signal.aborted && epoch === myEpoch) {
        queuedForce = false;
        void refresh({ force: true });
      }
    });
    inflight = job;
    return job;
  };

  const upsertClass = (rec: ViewClassRecord): void => {
    const cur = snap.peek();
    const idx = cur.classes.findIndex((c) => c.class.id === rec.class.id);
    const next = idx >= 0 ? cur.classes.map((c, i) => (i === idx ? rec : c)) : [...cur.classes, rec];
    lastDataSig = catalogSig(next, baseInstances);
    patch({ classes: next, hydrated: true, error: null });
    persist();
  };

  const upsertInstance = (rec: ViewInstanceRecord): void => {
    const id = rec.instance.id;
    const idx = baseInstances.findIndex((r) => r.instance.id === id);
    baseInstances = idx >= 0 ? baseInstances.map((r, i) => (i === idx ? rec : r)) : [...baseInstances, rec];
    instMutGen += 1;
    committedInst.delete(id);
    committedInst.set(id, { gen: instMutGen, rec });
    if (committedInst.size > 128) {
      const oldest = committedInst.keys().next().value;
      if (oldest !== undefined) committedInst.delete(oldest);
    }
    lastDataSig = catalogSig(snap.peek().classes, baseInstances);
    patch({ instances: projectInstances(), hydrated: true, error: null });
    persist();
  };

  const overlayInstance = (
    id: string,
    fn: (cur: ViewInstanceRecord | null) => ViewInstanceRecord | null,
  ): ViewInstanceOverlayHandle => {
    const myEpoch = epoch;
    const prev = instOverlays.get(id);
    const token = ++overlaySeq;
    let resolve = (): void => {};
    const done = new Promise<void>((r) => { resolve = r; });
    instOverlays.set(id, { token, fn, done, resolve });
    prev?.resolve();
    patch({ instances: projectInstances() });
    const release = (): boolean => {
      const cur = instOverlays.get(id);
      if (!cur || cur.token !== token) return false;
      instOverlays.delete(id);
      cur.resolve();
      return true;
    };
    return {
      commit(rec) {
        release();
        if (epoch === myEpoch && !ac.signal.aborted) upsertInstance(rec);
      },
      rollback() {
        if (release() && epoch === myEpoch) patch({ instances: projectInstances() });
      },
    };
  };

  const waitInstance = async (id: string): Promise<void> => {
    for (let ov = instOverlays.get(id); ov && !ac.signal.aborted; ov = instOverlays.get(id)) {
      await ov.done;
    }
  };

  const fetchRender = async (
    req: ViewRenderReq,
    key: string,
    sig: AbortSignal,
    opts?: { readonly force?: boolean },
  ): Promise<ViewRenderResp> => {
    const hit = rendered[key];
    if (isOffline()) {
      if (hit) return hit;
      throw new ViewsApiError('E_OFFLINE_CACHE_MISS', 'Offline with no cached compiled view snapshot.');
    }
    if (hit && !opts?.force) return hit;
    const myEpoch = epoch;
    return joinFlight(renderInflight, key, sig, Boolean(opts?.force), (fsig) =>
      api.renderView(req, fsig).then((res) => {
        if (res.paradigm !== 'imp.frame@1' && epoch === myEpoch && !ac.signal.aborted) {
          const next = { ...rendered };
          delete next[key];
          next[key] = res;
          rendered = trimRecordLru(next, MAX_CACHED_RENDERED);
          persist();
        }
        return res;
      }),
    );
  };

  const fetchDetail = async (
    classId: string,
    sig: AbortSignal,
    opts?: { readonly force?: boolean },
  ): Promise<ViewClassGetResp> => {
    const hit = details[classId];
    if (isOffline()) {
      if (hit) return hit;
      throw new ViewsApiError('E_OFFLINE_CACHE_MISS', 'Offline with no cached revision history.');
    }
    if (hit && !opts?.force) return hit;
    const myEpoch = epoch;
    const res = await api.getClass(classId, { includeRevisions: true }, sig);
    if (epoch === myEpoch && !ac.signal.aborted) {
      const next = { ...details };
      delete next[classId];
      next[classId] = res;
      details = trimRecordLru(next, MAX_CACHED_DETAILS);
      persist();
    }
    return res;
  };

  // Selective SSE reactivity via `subscribeStoreDelta` (with `lastSeq` fallback when absent).
  const hasDelta = typeof host?.subscribeStoreDelta === 'function';
  let seenSeq = state.sync?.peek().lastSeq ?? 0;
  let seenPhase = state.sync?.peek().phase;
  let seenAuth = isSyncAuthRequired(state);
  let seenOff = isOffline();
  let dirtyWhileHidden = false;
  let sseTimer: ReturnType<typeof setTimeout> | null = null;
  const isViewsRoute = (v: string | undefined): boolean =>
    v === undefined || v === 'views' || v.startsWith('v_');
  const isVisibleNow = (): boolean =>
    isViewsRoute(host?.view?.peek()) && doc.visibilityState !== 'hidden';
  const scheduleSse = (): void => {
    if (sseTimer !== null) clearTimeout(sseTimer);
    sseTimer = setTimeout(() => {
      sseTimer = null;
      if (!ac.signal.aborted && !isOffline()) void refresh({ force: true });
    }, SSE_DEBOUNCE_MS);
    unref(sseTimer);
  };
  const markDirtyOrSchedule = (visible = isVisibleNow()): void => {
    if (!visible) { dirtyWhileHidden = true; return; }
    dirtyWhileHidden = false;
    scheduleSse();
  };
  const syncOfflineFlag = (): void => {
    const off = isOffline();
    if (off === seenOff) return;
    seenOff = off;
    patch({ offline: off, stale: off ? snap.peek().hydrated : snap.peek().stale });
    if (!off) markDirtyOrSchedule();
  };
  const stopDelta = hasDelta
    ? host!.subscribeStoreDelta!((ev) => {
        if (ac.signal.aborted) return;
        if (ev.kind === 'delta' && ev.storeId && ev.storeId !== getStoreId()) return;
        if (!isViewsRelevantDelta(ev, knownNodeIds())) return;
        markDirtyOrSchedule();
      }, ac.signal)
    : null;
  const stopPurge = onCrossTabPurge((target) => {
    purgeDocMemory(doc, target);
    const sc = curScope();
    if (matchesPurgeTarget(target, sc)) wipeLocal(sc.key, false, false);
  }, ac.signal);
  const stopSync = effect(() => {
    const s = state.sync?.value;
    const activeView = host?.view?.value;
    const seq = s?.lastSeq ?? 0;
    const phase = s?.phase;
    if (s?.authRequired === true || phase === 'paused_auth') {
      seenPhase = phase;
      seenAuth = true;
      seenSeq = seq;
      if (snap.peek().hydrated || inflight || instOverlays.size > 0 || baseInstances.length > 0 || pendingL1ByDoc.get(doc)?.has(seenScope.key)) {
        wipeLocal(seenScope.key, false, false);
      }
      return;
    }
    const prevAuth = seenAuth;
    seenAuth = false;
    const nextScope = curScope();
    if (nextScope.key !== seenScope.key) {
      const prevKey = seenScope.key;
      seenScope = nextScope;
      seenSeq = seq;
      seenPhase = phase;
      seenOff = isOffline();
      dirtyWhileHidden = false;
      wipeLocal(prevKey, false, !seenOff);
      cacheReadDone = seedFromL1();
      void refresh();
      return;
    }
    const prevPhase = seenPhase;
    seenPhase = phase;
    syncOfflineFlag();
    const visible = isViewsRoute(activeView) && doc.visibilityState !== 'hidden';
    const reconnected =
      phase === 'live'
      && (prevAuth || prevPhase === 'reconnecting' || prevPhase === 'offline' || prevPhase === 'error' || prevPhase === 'paused_auth');
    if (hasDelta) {
      seenSeq = seq;
      if (reconnected) {
        markDirtyOrSchedule(visible);
      } else if (visible && dirtyWhileHidden) {
        dirtyWhileHidden = false;
        scheduleSse();
      }
    } else if (seq > 0 && seq !== seenSeq) {
      seenSeq = seq;
      markDirtyOrSchedule(visible);
    } else if (reconnected || (visible && dirtyWhileHidden)) {
      markDirtyOrSchedule(visible);
    }
  });
  const onVis = (): void => {
    if (dirtyWhileHidden && isVisibleNow()) {
      dirtyWhileHidden = false;
      scheduleSse();
    }
  };
  const win = doc.defaultView;
  doc.addEventListener('visibilitychange', onVis, { signal: ac.signal });
  win?.addEventListener('online', syncOfflineFlag, { signal: ac.signal });
  win?.addEventListener('offline', syncOfflineFlag, { signal: ac.signal });

  void refresh();

  return {
    hub: {
      api,
      snapshot: snap,
      getStoreId,
      isOffline,
      refresh,
      upsertClass,
      upsertInstance,
      overlayInstance,
      waitInstance,
      getCachedRender: (k) => rendered[k],
      fetchRender,
      getCachedDetail: (id) => details[id],
      fetchDetail,
      persist,
    },
    refs: 0,
    dispose() {
      stopDelta?.();
      stopPurge();
      stopSync();
      if (sseTimer !== null) clearTimeout(sseTimer);
      for (const ov of instOverlays.values()) ov.resolve();
      instOverlays.clear();
      committedInst.clear();
      loadAc?.abort();
      for (const fl of renderInflight.values()) fl.ac.abort();
      renderInflight.clear();
      pendingL1ByDoc.get(doc)?.delete(seenScope.key);
      ac.abort();
    },
  };
}
