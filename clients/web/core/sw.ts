// Atomic ui_version-pinned Service Worker, <=12 MiB L3 budget, push/delta pre-warm, Background Sync, and <=100ms auth/logout purge.
export type SwMode = 'full' | 'immutable-only' | 'hot-reload' | 'disabled';
export interface SwModeInput { readonly immutableOnly?: boolean; readonly hotReload?: boolean; readonly authScope?: string; }
export interface SwPushRoute { readonly view: string; readonly store?: string; readonly channel?: string; readonly thread?: string; }
export interface SwDeepLinkResult { readonly url: string; readonly route?: SwPushRoute; }
export interface SwPushContext { readonly principalHash?: string; readonly storeId?: string; readonly subscriptionId?: string; readonly lastSeq?: number; readonly vapidPublicKey?: string; readonly storeApiBase?: string; readonly storeUid?: string; readonly schemaVersion?: number; readonly revEpoch?: string; readonly aclEpoch?: number; readonly viewerScope?: string; readonly treeQuery?: Readonly<Record<string, unknown>> | null; }
export interface SwPushResult { readonly shown: boolean; readonly deltaPrewarmed: boolean; readonly badge?: number | null; }
export interface SwNotificationClickResult { readonly action: 'focused' | 'opened' | 'rejected' | 'noop'; readonly url?: string; }
export interface SwSyncResult { readonly ok: boolean; readonly flushed: number; readonly deduped: number; readonly remaining: number; }
export interface SwWindowClientLike { readonly id: string; readonly url?: string; readonly visibilityState?: string; readonly focused?: boolean; focus?(): Promise<unknown>; postMessage(m: unknown): void; }
export interface SwPushSubscriptionLike { readonly endpoint?: string; unsubscribe?(): Promise<boolean>; toJSON?(): Record<string, unknown>; }
export interface SwNotificationLike { readonly tag?: string; readonly data?: unknown; close?(): void; }
export interface SwRegistrationLike {
  readonly navigationPreload?: { enable(): Promise<void> };
  showNotification?(title: string, opts?: Record<string, unknown>): Promise<unknown>;
  getNotifications?(filter?: Record<string, unknown>): Promise<readonly SwNotificationLike[]>;
  readonly pushManager?: { getSubscription?(): Promise<SwPushSubscriptionLike | null>; subscribe?(opts: Record<string, unknown>): Promise<SwPushSubscriptionLike> };
  readonly sync?: { register?(tag: string): Promise<void> };
  readonly periodicSync?: { register?(tag: string, opts?: { readonly minInterval?: number }): Promise<void>; unregister?(tag: string): Promise<void> };
}
export type SwClientMsg = { readonly type: 'PRECACHE_VERSION'; readonly uiVersion: string; readonly assets: readonly string[]; readonly shellUrl?: string | null; readonly pin?: boolean; readonly immutableOnly?: boolean; readonly authScope?: string } | { readonly type: 'SET_MODE'; readonly immutableOnly?: boolean; readonly hotReload?: boolean; readonly authScope?: string } | ({ readonly type: 'SET_PUSH_CONTEXT' } & SwPushContext) | { readonly type: 'DRAIN_STAGED_DELTA'; readonly principalHash?: string; readonly storeId?: string } | { readonly type: 'ACTIVATE_VERSION'; readonly uiVersion?: string } | { readonly type: 'PIN_CLIENT'; readonly uiVersion: string } | { readonly type: 'RELEASE_CLIENT'; readonly clientId?: string } | { readonly type: 'AUTH_EXPIRED' } | { readonly type: 'PURGE_AUTH' } | { readonly type: 'CLEAR_CACHES' };
export interface SwVersionMiss { readonly uiVersion: string; readonly url: string; readonly activeVersion: string | null; readonly stagedVersion: string | null; }
export type SwAckMsg = { readonly type: 'PRECACHE_ACK'; readonly ok: boolean; readonly uiVersion: string; readonly active: boolean; readonly error?: string } | { readonly type: 'SET_MODE_ACK'; readonly ok: boolean; readonly evictedShells: number } | { readonly type: 'SET_PUSH_CONTEXT_ACK'; readonly ok: boolean } | { readonly type: 'DRAIN_STAGED_DELTA_ACK'; readonly ok: boolean; readonly delta: Record<string, unknown> | null } | { readonly type: 'ACTIVATE_ACK'; readonly ok: boolean; readonly activeVersion: string | null } | { readonly type: 'AUTH_EXPIRED_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'PURGE_AUTH_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'CLEAR_CACHES_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'UPDATE_READY'; readonly uiVersion: string } | ({ readonly type: 'VERSION_MISS' } & SwVersionMiss) | { readonly type: 'AUTH_PURGED' } | { readonly type: 'PUSH_DEEP_LINK'; readonly url: string; readonly route?: SwPushRoute } | { readonly type: 'STAGED_DELTA_READY'; readonly storeId: string; readonly headSeq: number } | { readonly type: 'PUSH_SUB_CHANGED'; readonly endpoint?: string };
export type SwPreloadResponse = Promise<Response | undefined>;
export interface SwControllerOptions { readonly origin: string; readonly caches: CacheStorage; readonly instanceId?: string; readonly basePath?: string; readonly maxCacheBytes?: number; readonly immutableOnly?: boolean; readonly hotReload?: boolean; readonly authScope?: string; readonly precachePauseMs?: number; readonly precacheSettleMs?: number; readonly syncTimeoutMs?: number; readonly fetch?: typeof fetch; readonly indexedDB?: IDBFactory | null; readonly locks?: LockManager | null; readonly connection?: { readonly saveData?: boolean; readonly effectiveType?: string } | null; readonly estimateStorage?: (() => Promise<{ readonly quota?: number; readonly usage?: number }>) | null; readonly registration?: SwRegistrationLike | null; readonly setAppBadge?: ((count?: number) => Promise<void>) | null; readonly clearAppBadge?: (() => Promise<void>) | null; readonly listClientIds?: () => Promise<readonly string[]>; readonly listClients?: () => Promise<readonly SwWindowClientLike[]>; readonly openWindow?: ((url: string) => Promise<unknown>) | undefined; readonly broadcast?: (msg: SwAckMsg) => void; readonly notifyClient?: (clientId: string, msg: SwAckMsg) => void; }
export interface SwController { readonly activeVersion: string | null; readonly stagedVersion: string | null; readonly instanceId: string; readonly cachedBytes: number; readonly maxCacheBytes: number; readonly immutableOnly: boolean; readonly hotReload: boolean; precache(uiVersion: string, assets: readonly string[], shellUrl?: string | null, pinClientId?: string, mode?: SwModeInput): Promise<SwAckMsg>; setMode(mode: SwModeInput): Promise<{ readonly ok: true; readonly evictedShells: number }>; setPushContext(ctx: SwPushContext): Promise<{ readonly ok: true }>; drainStagedDeltas(principalHash?: string, storeId?: string): Promise<Record<string, unknown> | null>; handlePush(payload: unknown): Promise<SwPushResult>; handleNotificationClick(notification: SwNotificationLike): Promise<SwNotificationClickResult>; handlePushSubscriptionChange(ev?: { readonly oldSubscription?: SwPushSubscriptionLike | null; readonly newSubscription?: SwPushSubscriptionLike | null }): Promise<boolean>; handleSync(tag: string): Promise<SwSyncResult>; handlePeriodicSync(tag: string): Promise<boolean>; activate(uiVersion?: string): Promise<SwAckMsg>; pinClient(clientId: string, uiVersion: string): void; releaseClient(clientId: string): void; handleFetch(req: Request, clientId?: string, resultingClientId?: string, preloadResponse?: SwPreloadResponse | null): Promise<Response> | null; authExpired(): Promise<{ readonly ok: true; readonly deleted: number }>; purgeAuth(): Promise<{ readonly ok: true; readonly deleted: number }>; clearCaches(): Promise<{ readonly ok: true; readonly deleted: number }>; sweep(): Promise<number>; }
export interface RegisterSwOptions { readonly scriptUrl?: string; readonly scope?: string; readonly instanceId?: string; readonly origin?: string; readonly hotReload?: boolean; readonly allowHotReload?: boolean; readonly immutableOnly?: boolean; readonly authScope?: string; readonly uiVersion?: string; readonly assets?: readonly string[]; readonly shellUrl?: string | null; readonly serviceWorker?: ServiceWorkerContainer | null; readonly caches?: CacheStorage | null; readonly signal?: AbortSignal; readonly onUpdateReady?: (uiVersion: string) => void; readonly onVersionMiss?: (miss: SwVersionMiss) => void; readonly onAuthPurged?: () => void; readonly onDeepLink?: (msg: SwDeepLinkResult) => void; readonly onStagedDeltaReady?: (info: { readonly storeId: string; readonly headSeq: number }) => void; readonly onPushSubChanged?: () => void; }
export interface PurgeSwOptions { readonly instanceId?: string; readonly scope?: string; readonly unregister?: boolean; readonly serviceWorker?: ServiceWorkerContainer | null; readonly caches?: CacheStorage | null; readonly indexedDB?: IDBFactory | null; }
export interface SwHandle { readonly supported: boolean; readonly mode?: SwMode; precache(uiVersion: string, assets: readonly string[], shellUrl?: string | null, pin?: boolean): Promise<boolean>; setMode?(mode: SwModeInput): Promise<boolean>; setPushContext?(ctx: SwPushContext): Promise<boolean>; drainStagedDeltas?(principalHash?: string, storeId?: string): Promise<Record<string, unknown> | null>; getRegistration?(): ServiceWorkerRegistration | null; activate(uiVersion?: string): Promise<boolean>; authExpired(): Promise<void>; releaseClient(): void; purgeAuth(unregister?: boolean): Promise<void>; dispose(): void; }
const uninj = (s: string): string => s.startsWith('__IMP' + '_') && s.endsWith('__') ? '' : s, noop = (): void => {}, g = globalThis;
export const SW_BUILD_VERSION = uninj('__IMP_UI_VERSION__'), SW_ASSET_MANIFEST_HASH = uninj('__IMP_ASSET_MANIFEST_HASH__'), SW_CACHE_PREFIX = 'imp-sw-v2:', LEGACY_SW_CACHE_PREFIX = 'imp-sw-v1:', SW_MAX_CACHE_BYTES = 12_582_912, SW_OUTBOX_SYNC_TAG = 'imp-outbox-flush', SW_DELTA_PERIODIC_TAG = 'imp-delta-refresh', SW_STAGED_DELTA_KEY = 'imp.push.staged_delta.v1';
const VER_RE = /^[A-Za-z0-9._-]{1,96}$/, RTE_RE = /^[A-Za-z0-9._:-]{1,128}$/, SPC_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/, SUB_RE = /^[A-Za-z0-9._-]{1,64}$/, IMM_RE = /^\/(?:assets\/[0-9a-f]{16}|(plugin-assets)\/[A-Za-z0-9._-]+\/([0-9a-f]{16})(?:\/([0-9a-f]{32}))?)\//;
const IMM_EXT_RE = /\.(?:m?js|css|woff2?|ttf|otf|svg|png|webp|avif|gif|jpe?g|ico|wasm)$/i, LOGOUT_RE = /^\/(?:api\/)?auth\/logout$/;
const DENY_RE = /^\/(?:(?:api|auth|stores|pair|widget_frame|\.well-known)(?:\/|$)|(?:healthz|readyz|sw\.js|manifest\.json|config\.json)$)/;
export const instanceCachePrefix = (id?: string): string => SW_CACHE_PREFIX + (/^[A-Za-z0-9._-]{1,64}$/.test(id = (id ?? '').trim()) ? id : 'default') + ':';
export const versionCacheName = (v: string, id?: string): string => instanceCachePrefix(id) + 'ver:' + v;
export const isNativeZoneAOrigin = (o?: string): boolean => o === 'capacitor://localhost';
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v), isS = (v: unknown): v is string => typeof v === 'string', isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0, s2 = (o: Record<string, unknown>, a: string, b: string): string => (isS(o[a]) ? o[a].trim() : '') || (isS(o[b]) ? o[b].trim() : '');
const SW_SYNC_MAX_BYTES = 262_144, SW_SYNC_MAX_ROOTS = 25, SW_SYNC_MIN_FREE_BYTES = 4_194_304, SW_TE = typeof TextEncoder === 'function' ? new TextEncoder() : null;
const u8Len = (s: string): number => SW_TE ? SW_TE.encode(s).byteLength : s.length * 3;
const normBase = (raw?: string): string => { const r = (raw ?? '').trim().replace(/\/+$/, ''); return !r || r[0] === '/' ? r : '/' + r; };
const normStoreBase = (raw: unknown, origin: string): string => {
  if (!isS(raw)) return '';
  const s = raw.trim().replace(/\/+$/, '');
  if (!s || s.length > 512 || /[\x00-\x20\x7f\\]/.test(s) || /%2[ef]|%5c/i.test(s) || /(?:^|\/)\.\.?(?:\/|$)/.test(s) || (s.includes('://') && s.slice(s.indexOf('://') + 3).split(/[/?#]/, 1)[0]!.includes('@'))) return '';
  try { const u = new URL(s, origin); return (u.protocol === 'http:' || u.protocol === 'https:') && u.origin === origin && !u.username && !u.password && !u.search && !u.hash ? u.origin + u.pathname.replace(/\/+$/, '') : ''; } catch { return ''; }
};
const strList = (v: unknown, cap = 16): string[] => Array.isArray(v) ? v.filter(isS).map((x) => x.trim()).filter((x) => x.length > 0 && x.length <= 64).slice(0, cap) : [];
const normTreeQuery = (raw: unknown): Record<string, unknown> | null => {
  if (!isO(raw)) return null;
  const out: Record<string, unknown> = {}, ek = strList(raw['edge_kinds']);
  if (ek.length) out['edge_kinds'] = ek;
  if (isO(raw['exclusion'])) {
    const ex: Record<string, unknown> = {}, et = strList(raw['exclusion']['exclude_tags']), cet = strList(raw['exclusion']['conditional_exclude_tags']), ut = isS(raw['exclusion']['unless_tag']) ? raw['exclusion']['unless_tag'].trim() : '';
    if (et.length) ex['exclude_tags'] = et; if (cet.length) ex['conditional_exclude_tags'] = cet; if (ut && ut.length <= 64) ex['unless_tag'] = ut;
    if (Object.keys(ex).length) out['exclusion'] = ex;
  }
  if (isQ(raw['limit']) && raw['limit'] >= 1 && raw['limit'] <= 100) out['limit'] = raw['limit'];
  if (isQ(raw['max_nodes']) && raw['max_nodes'] >= 1 && raw['max_nodes'] <= 10_000) out['max_nodes'] = raw['max_nodes'];
  if (raw['include_tag_entries'] === true) out['include_tag_entries'] = true;
  return Object.keys(out).length ? out : null;
};
const etagViewerScope = (raw: unknown): string => { const m = isS(raw) && /^(?:W\/)?"[^:]+:[^:]+:([^:]+):\d+:\d+:[^:]+"$/.exec(raw.trim()); return m ? m[1]! : ''; };
const parseRoute = (raw: unknown): SwPushRoute | null => {
  if (!isO(raw) || !isS(raw['view'])) return null;
  const view = raw['view'].trim(); if (!RTE_RE.test(view)) return null;
  const st = raw['store'], ch = raw['channel'], th = raw['thread'];
  if (st != null && (!isS(st) || st === 'all' || !SPC_RE.test(st))) return null;
  if (ch != null && (!isS(ch) || (ch.trim() && !RTE_RE.test(ch.trim())))) return null;
  if (th != null && (!isS(th) || (th.trim() && !RTE_RE.test(th.trim())))) return null;
  const channel = isS(ch) ? ch.trim() : '', thread = isS(th) ? th.trim() : '';
  return { view, ...(isS(st) ? { store: st } : {}), ...(channel ? { channel } : {}), ...(thread ? { thread } : {}) };
};
/** Validates a notification deep link (route object or URL) strictly against `(origin, basePath)`. */
export function validateNotificationDeepLink(raw: unknown, origin: string, basePath = ''): SwDeepLinkResult | null {
  const b = normBase(basePath), baseUrl = origin + b + '/';
  const rt = parseRoute(raw);
  if (rt) {
    try {
      const u = new URL(baseUrl);
      for (const k of ['store', 'view', 'channel', 'thread'] as const) if (rt[k]) u.searchParams.set(k, rt[k]!);
      return u.origin === origin ? { url: u.href, route: rt } : null;
    } catch { return null; }
  }
  if (!isS(raw)) return null;
  const s = raw.trim();
  if (!s || s.length > 2048 || /[\x00-\x20\x7f\\]/.test(s) || /%2[ef]|%5c/i.test(s) || /(?:^|\/)\.\.?(?:\/|$|\?|#)/.test(s)) return null;
  const si = s.indexOf(':');
  if (si > 0 && /^[A-Za-z][A-Za-z0-9+.-]*$/.test(s.slice(0, si)) && !/^https?:/i.test(s)) return null;
  if (s.includes('://') && s.slice(s.indexOf('://') + 3).split(/[/?#]/, 1)[0]!.includes('@')) return null;
  try {
    const u = new URL(s, baseUrl);
    if ((u.protocol !== 'https:' && u.protocol !== 'http:') || u.origin !== origin || u.username || u.password) return null;
    const rel = !b ? u.pathname : u.pathname === b ? '/' : u.pathname.startsWith(b + '/') ? u.pathname.slice(b.length) : '';
    if (!rel || DENY_RE.test(rel)) return null;
    const qv = u.searchParams.get('view'), qr = qv ? parseRoute({ view: qv, store: u.searchParams.get('store') ?? undefined, channel: u.searchParams.get('channel') ?? undefined, thread: u.searchParams.get('thread') ?? undefined }) : null;
    return { url: u.href, ...(qr ? { route: qr } : {}) };
  } catch { return null; }
}
const SW_IDB_STORES = [['meta', 'key'], ['local', 'key'], ['boot_snapshot', 'viewId'], ['outbox', 'order'], ['records', 'key', [['c', 'collection'], ['t', 'touchedAt']]], ['pages', 'key', [['s', 'scopeKey'], ['t', 'touchedAt']]], ['blobs', 'id', [['p', 'pinned'], ['t', 'touchedAt']]], ['drafts', 'key']] as const;
const swIdbName = (iid: string, ph: string, sid: string): string => 'imp-ui-v2:' + [iid, ph, sid].map(encodeURIComponent).join(':');
const swCtxDbName = (iid: string): string => 'imp-sw-ctx-v2:' + encodeURIComponent(iid);
const idbReq = <T>(r: IDBRequest<T>): Promise<T> => new Promise((ok, no) => { r.onsuccess = () => ok(r.result); r.onerror = () => no(r.error); });
const idbTx = (tx: IDBTransaction): Promise<void> => new Promise((ok, no) => { tx.oncomplete = () => ok(); tx.onerror = tx.onabort = () => no(tx.error ?? new Error('abort')); });
const delSwIdb = (f: IDBFactory | null | undefined, name: string, ms = 40): Promise<void> => !f ? Promise.resolve() : new Promise((ok) => {
  const t = setTimeout(ok, ms), fin = (): void => { clearTimeout(t); ok(); };
  try { const r = f.deleteDatabase(name); r.onsuccess = r.onerror = r.onblocked = fin; } catch { fin(); }
});
const openSwIdb = (f: IDBFactory | null | undefined, name: string, ms = 1200, create = true, metaOnly = false): Promise<IDBDatabase | null> => !f ? Promise.resolve(null) : new Promise((ok) => {
  let done = false, fresh = false;
  const fin = (d: IDBDatabase | null): void => { if (!done) { done = true; clearTimeout(t); ok(d); } }, t = setTimeout(() => fin(null), ms);
  try {
    const r = f.open(name, 1);
    r.onupgradeneeded = () => {
      if (!create) { fresh = true; safe(() => r.transaction?.abort()); return; }
      for (const [n, keyPath, idx] of metaOnly ? SW_IDB_STORES.slice(0, 1) : SW_IDB_STORES) if (!r.result.objectStoreNames.contains(n)) { const s = r.result.createObjectStore(n, { keyPath }); for (const [inm, kp] of idx ?? []) s.createIndex(inm, kp); }
    };
    r.onsuccess = () => { const d = r.result; if (done || fresh) { safe(() => d.close()); if (fresh) safe(() => f.deleteDatabase(name)); fin(null); } else { d.onversionchange = () => safe(() => d.close()); fin(d); } };
    r.onerror = r.onblocked = () => fin(null);
  } catch { fin(null); }
});
const toSql = (v: unknown): unknown => v === null ? 'Null' : { [isS(v) ? 'Text' : typeof v === 'number' ? (Number.isSafeInteger(v) ? 'Int' : 'Real') : 'Bool']: v };
const mapSql = (o: Record<string, unknown>): Record<string, unknown> => Object.fromEntries(Object.entries(o).map(([k, v]) => [k, toSql(v)]));
const encOp = (o: unknown): unknown => { const [k, e] = isO(o) ? (Object.entries(o)[0] ?? []) : []; return k?.startsWith('Table') && isO(e) ? { [k]: { ...e, ...('pk' in e ? { pk: toSql(e['pk']) } : {}), ...(isO(e['values']) ? { values: mapSql(e['values']) } : {}), ...(isO(e['fields']) ? { fields: mapSql(e['fields']) } : {}) } } : o; };
const sortOb = (rows: unknown): Record<string, unknown>[] => (Array.isArray(rows) ? rows : []).filter((r): r is { order: number; entry: Record<string, unknown> } => isO(r) && isQ(r['order']) && isO(r['entry']) && isS(r['entry']['clientOpId'])).sort((a, b) => a.order - b.order).map((r) => ({ ...r.entry }));
const b64UrlToBytes = (raw: string): Uint8Array | null => {
  const s = raw.trim(); if (!s || !/^[A-Za-z0-9_-]+$/.test(s)) return null;
  const p = s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (s.length % 4)) % 4);
  try { const b = atob(p), u = new Uint8Array(b.length); for (let i = 0; i < b.length; i++) u[i] = b.charCodeAt(i); return u; } catch { return null; }
};
const isPre = (v: unknown): v is SwPreloadResponse => typeof (v as { then?: unknown } | null)?.then === 'function';
const safe = <T>(fn: () => T): T | 0 => { try { return fn(); } catch { return 0; } };
const post = (t: { postMessage?(m: unknown, x?: Transferable[]): void } | null | undefined, m: unknown, x?: Transferable[]): unknown => safe(() => t?.postMessage && (x ? t.postMessage(m, x) : t.postMessage(m), 1));
const drop = (r: unknown): void => { r instanceof Response && !r.bodyUsed && safe(() => r.body?.cancel().catch(noop)); }, eat = (p?: Promise<unknown> | false | 0 | null): void => { p && p.then(drop, noop); };
const PRE_DRAIN_MAX = 4_194_304, PRE_DRAIN_MS = 5_000, preDrains = new WeakMap<Response, Promise<void>>();
// Chromium resolves preloadResponse on headers and logs net::ERR_ABORTED if FetchEvent finishes before OnComplete,
// so drain unused preload bodies to EOF (rather than cancelling immediately) while waitUntil keeps the event alive.
const drainPre = (r: unknown): Promise<void> => {
  if (!(r instanceof Response)) return Promise.resolve();
  const prev = preDrains.get(r);
  if (prev) return prev;
  if (r.bodyUsed || !r.body || r.body.locked) return Promise.resolve();
  const p = /^text\/event-stream\b/i.test(r.headers.get('content-type') ?? '')
    ? (safe(() => r.body!.cancel()) || Promise.resolve()).then(noop, noop)
    : new Promise<void>((ok) => {
        const rd = safe(() => r.body!.getReader());
        if (!rd) return ok();
        let n = 0, done = false;
        const fin = (): void => { if (!done) { done = true; clearTimeout(t); safe(() => rd.releaseLock()); ok(); } };
        const t = setTimeout(() => { if (!done) { safe(() => rd.cancel().then(noop, noop)); fin(); } }, PRE_DRAIN_MS);
        void (async () => {
          try {
            while (!done) {
              const c = await rd.read();
              if (c.done) break;
              if ((n += c.value?.byteLength ?? 0) > PRE_DRAIN_MAX) { await rd.cancel().then(noop, noop); break; }
            }
          } catch {} finally { fin(); }
        })();
      });
  preDrains.set(r, p);
  return p;
};
const eatPre = (p?: Promise<unknown> | false | 0 | null): void => { p && p.then(drainPre, noop); };
const settlePre = (pre: SwPreloadResponse, res: Promise<Response> | null): Promise<void> => {
  const ps = pre.then((r) => r, noop);
  return res ? Promise.all([res.then((r) => r, noop), ps]).then(([out, pr]) => pr && pr !== out ? drainPre(pr) : undefined, noop) : ps.then(drainPre, noop);
};
const okRes = (r: Response, p?: boolean): boolean => r.status === 200 && !r.redirected && (r.type === 'basic' || r.type === 'default') && !r.headers.has('set-cookie') && r.headers.get('x-imp-auth-required') !== '1' && !r.headers.get('vary')?.includes('*') && !RegExp(`(?:^|,|\\s)(?:no-store${p ? '' : '|private'})(?:$|=|,|\\s)`, 'i').test(r.headers.get('cache-control') ?? '');
const isAuth401 = (r: Response): boolean => r.status === 401 || r.type === 'opaqueredirect' || r.headers.get('x-imp-auth-required') === '1' || (r.redirected && /\/auth(?:\/|$|\?)/.test(r.url));
const badAuth = (r: Response): boolean => isAuth401(r) || r.status === 403;
const resB = (r: Response): Promise<number> => r.clone().arrayBuffer().then((b) => b.byteLength, () => 0);
const wipe = async (cs: CacheStorage, id?: string, keep?: Set<string>, fn?: (k: string) => void): Promise<number> => {
  const p = id !== undefined ? instanceCachePrefix(id) : SW_CACHE_PREFIX;
  return (await Promise.all((await cs.keys()).map((k) => ((k.startsWith(p) && !keep?.has(k)) || k.startsWith(LEGACY_SW_CACHE_PREFIX)) && (fn?.(k), cs.delete(k).catch(noop))))).filter(Boolean).length;
};
export function createSwController(o: SwControllerOptions): SwController {
  const { origin, caches: cs, broadcast: bcast, notifyClient: tell, listClientIds: listC, listClients, openWindow, registration: swReg } = o, pfx = instanceCachePrefix(o.instanceId), iid = pfx.slice(10, -1), vp = pfx + 'ver:';
  const maxB = Math.max(1, Math.min(SW_MAX_CACHE_BYTES, Math.floor(o.maxCacheBytes ?? SW_MAX_CACHE_BYTES)));
  const base = normBase(o.basePath), fx = o.fetch ?? g.fetch.bind(g), idbF = o.indexedDB !== undefined ? o.indexedDB : (g.indexedDB ?? null), locksM = o.locks !== undefined ? o.locks : (g.navigator?.locks ?? null), M = '/__imp_sw_meta__', MF = '/manifest.webmanifest', meta = origin + M;
  const fxSafe = async (rq: Request): Promise<Response> => { try { return await fx(rq); } catch { return new Response('Service Unavailable (offline)', { status: 503, statusText: 'Service Unavailable', headers: { 'cache-control': 'no-store', 'content-type': 'text/plain; charset=utf-8' } }); } };
  const setBadge = o.setAppBadge !== undefined ? o.setAppBadge : ((g.navigator as { setAppBadge?(n?: number): Promise<void> } | undefined)?.setAppBadge?.bind(g.navigator) ?? null);
  const clrBadge = o.clearAppBadge !== undefined ? o.clearAppBadge : ((g.navigator as { clearAppBadge?(): Promise<void> } | undefined)?.clearAppBadge?.bind(g.navigator) ?? null);
  const netConn = (): { readonly saveData?: boolean; readonly effectiveType?: string } | null => o.connection !== undefined ? o.connection : ((g.navigator as { connection?: { saveData?: boolean; effectiveType?: string } } | undefined)?.connection ?? null);
  const estStorage = o.estimateStorage !== undefined ? o.estimateStorage : (g.navigator?.storage?.estimate ? () => g.navigator.storage.estimate() : null);
  const syncTimeoutMs = Math.max(50, Math.min(8_000, Math.floor(o.syncTimeoutMs ?? 8_000)));
  const pins = new Map<string, string>(), miss = new Map<string, string>(), shs = new Map<string, string>(), rdy = new Map<string, number>(), rd = new Map<string, number>(), vts = new Map<string, number>(), szs = new Map<string, Map<string, number>>(), vbs = new Map<string, number>(), ops = new Set<Promise<unknown>>(), wk = new Set<() => void>();
  let act: string | null = null, stg: string | null = null, boot: Promise<void> | null = null, q: Promise<void> = Promise.resolve(), ep = 0, mt = 0, ps = 0, ls = 0, g0 = 0, exp = false, imm = !!o.immutableOnly, hr = !!o.hotReload, asc = (o.authScope ?? '').trim(), rtv = false, navN = 0, busy = 0;
  const ctxDb = swCtxDbName(iid), memStaged = new Map<string, Record<string, unknown>>(), pushParts = new Set<string>();
  let pushPh = asc, pushSid = 'default', pushSubId = '', pushLastSeq = 0, pushCovSeq = 0, pushVapid = '', pushStoreBase = '', pushStoreUid = '', pushSchemaVer = 0, pushRevEpoch = '', pushAclEpoch = 0, pushViewerScope = '', pushTreeQuery: Record<string, unknown> | null = null, pushLoaded = false, pushSaved = false, pEp = 0, pushBoot: Promise<void> | null = null;
  const resetSyncCtx = (): void => { pushStoreBase = pushStoreUid = pushRevEpoch = pushViewerScope = ''; pushSchemaVer = pushAclEpoch = 0; pushTreeQuery = null; };
  const applyBadge = async (n: number | null | undefined): Promise<void> => {
    if (n == null || !Number.isFinite(n)) return;
    const c = Math.max(0, Math.min(999_999, Math.trunc(n)));
    try { c > 0 ? await setBadge?.(c) : await clrBadge?.(); } catch {}
  };
  const partKey = (ph: string, sid: string): string => `${ph}\0${sid}`;
  const addPart = (ph: string, sid: string): void => { if (!ph || !sid) return; const k = partKey(ph, sid); pushParts.delete(k); pushParts.add(k); if (pushParts.size > 16) pushParts.delete(pushParts.values().next().value!); };
  const ctxRec = (): Record<string, unknown> => ({ ph: pushPh, sid: pushSid, sub: pushSubId, seq: pushLastSeq, cov: pushCovSeq, vk: pushVapid, sb: pushStoreBase, su: pushStoreUid, sv: pushSchemaVer, re: pushRevEpoch, ae: pushAclEpoch, vs: pushViewerScope, tq: pushTreeQuery, ps: [...pushParts] });
  const applyPushCtx = (d: Record<string, unknown>): void => {
    const ph = isS(d['ph']) ? d['ph'].trim() : '', sid = isS(d['sid']) ? d['sid'].trim() : '', sub = isS(d['sub']) ? d['sub'].trim() : '';
    if (asc && ph && ph !== asc) return;
    if (ph) { pushPh = ph; asc ||= ph; }
    if (sid) pushSid = sid;
    if (SUB_RE.test(sub)) pushSubId = sub;
    if (isQ(d['seq'])) pushLastSeq = Math.max(pushLastSeq, d['seq']);
    if (isQ(d['cov'])) pushCovSeq = Math.max(pushCovSeq, d['cov']);
    if (isS(d['vk'])) pushVapid = d['vk'].trim(); if (isS(d['sb'])) pushStoreBase = normStoreBase(d['sb'], origin);
    if (isS(d['su'])) pushStoreUid = d['su'].trim(); if (isQ(d['sv']) && d['sv'] > 0) pushSchemaVer = d['sv'];
    if (isS(d['re'])) pushRevEpoch = d['re'].trim(); if (isQ(d['ae'])) pushAclEpoch = d['ae'];
    if (isS(d['vs'])) pushViewerScope = d['vs'].trim(); if (d['tq'] !== undefined) pushTreeQuery = normTreeQuery(d['tq']);
    if (Array.isArray(d['ps'])) for (const k of d['ps']) if (isS(k) && k.includes('\0')) pushParts.add(k);
  };
  const readCtxDb = async (ms: number): Promise<Record<string, unknown> | null> => {
    const db = await openSwIdb(idbF, ctxDb, ms, false, true);
    if (!db) return null;
    try { const r = await idbReq(db.transaction('meta', 'readonly').objectStore('meta').get('push')).catch(() => null); return isO(r) && isO(r['v']) ? r['v'] : null; }
    catch { return null; } finally { safe(() => db.close()); }
  };
  const delStaged = (ph: string, sid: string): Promise<void> => !ph || !sid ? Promise.resolve() : openSwIdb(idbF, swIdbName(iid, ph, sid), 40, false).then(async (db) => {
    if (!db) return;
    try { const tx = db.transaction('local', 'readwrite'); tx.objectStore('local').delete(SW_STAGED_DELTA_KEY); await idbTx(tx); }
    catch {} finally { safe(() => db.close()); }
  }, noop);
  const savePushCtx = async (my = pEp): Promise<void> => {
    if (my !== pEp) return;
    const rec = ctxRec(); pushSaved = true;
    if (idbF) {
      const db = await openSwIdb(idbF, ctxDb, 400, true, true);
      if (!db) return;
      try { if (my === pEp) { const tx = db.transaction('meta', 'readwrite'); tx.objectStore('meta').put({ key: 'push', v: rec }); await idbTx(tx); } }
      catch {} finally { safe(() => db.close()); }
      if (my !== pEp && !pushSaved) await delSwIdb(idbF, ctxDb, 40);
    } else if (act && rdy.has(act)) {
      const v = act, me = ep;
      await ser(async () => { if (my === pEp && me === ep && rdy.has(v)) await putV(v, me, vts.get(v)); });
    }
  };
  const deltaFenceOk = (ph: string, sid: string, raw: Record<string, unknown>): boolean => {
    const hs = raw['head_seq'], ss = raw['since_seq'], ef = raw['events_floor_seq'];
    const badPh = 'principal_hash' in raw && raw['principal_hash'] !== undefined && raw['principal_hash'] !== ph;
    const rawUid = isS(raw['store_uid']) ? raw['store_uid'].trim() : '', rawSv = raw['schema_version'];
    return !(!ph || !sid || raw['instance_id'] !== iid || raw['store_id'] !== sid || badPh || !isQ(hs) || !isQ(ss) || !isQ(ef)
      || (pushStoreUid && rawUid && rawUid !== pushStoreUid) || (pushSchemaVer > 0 && isQ(rawSv) && rawSv > 0 && rawSv !== pushSchemaVer));
  };
  const writeStagedDelta = async (ph: string, sid: string, raw: Record<string, unknown>, myP = pEp): Promise<boolean> => {
    if (myP !== pEp || !deltaFenceOk(ph, sid, raw)) return false;
    const hs = raw['head_seq'] as number, ss = raw['since_seq'] as number, rawAcl = raw['acl_epoch'], actS = sid === pushSid, effUid = (isS(raw['store_uid']) ? raw['store_uid'].trim() : '') || (actS ? pushStoreUid : ''), effRe = (isS(raw['rev_epoch']) ? raw['rev_epoch'].trim() : '') || (actS ? pushRevEpoch : ''), effSv = isQ(raw['schema_version']) && raw['schema_version'] > 0 ? raw['schema_version'] : (actS ? pushSchemaVer : 0);
    const pk = partKey(ph, sid), resync = raw['resync_required'] === true, full = !resync && raw['has_more'] !== true && raw['truncated'] !== true;
    let best = actS ? pushLastSeq : 0, bestAcl = actS ? pushAclEpoch : 0;
    const fold = (v: Record<string, unknown> | null): void => { if (!v) return; const vu = s2(v, 'store_uid', 'storeUid'), vr = s2(v, 'rev_epoch', 'revEpoch'), vs = v['schema_version'] ?? v['schemaVersion'], vh = v['head_seq'] ?? v['headSeq'], va = v['acl_epoch'] ?? v['aclEpoch']; if (effUid && vu && vu !== effUid) return; if (isQ(vh)) best = Math.max(best, vh); if ((v['resync_required'] ?? v['resyncRequired']) !== true && (!effRe || !vr || vr === effRe) && !(effSv > 0 && isQ(vs) && vs > 0 && vs !== effSv) && isQ(va)) bestAcl = Math.max(bestAcl, va); };
    fold(memStaged.get(pk) ?? null); const stamped: Record<string, unknown> = { ...raw, principal_hash: ph, staged_at_ms: Date.now() }; if (resync) for (const k of ['staged_sync_json', 'rev_epoch', 'acl_epoch', 'viewer_scope']) delete stamped[k];
    const db = await openSwIdb(idbF, swIdbName(iid, ph, sid));
    if (myP !== pEp) { safe(() => db?.close()); return false; }
    if (db) {
      try {
        const ok = await new Promise<boolean>((resolve) => {
          let settled = false, wrote = false, got = 0;
          const fin = (v: boolean): void => { if (!settled) { settled = true; resolve(v); } };
          const tx = db.transaction(['local', 'meta'], 'readwrite'), ls0 = tx.objectStore('local'), ms0 = tx.objectStore('meta');
          tx.oncomplete = () => fin(wrote); tx.onerror = tx.onabort = () => fin(false);
          const check = (): void => { if (++got < 2 || myP !== pEp || (!resync && (hs < best || (isQ(rawAcl) && rawAcl < bestAcl)))) return; wrote = true; ls0.put({ key: SW_STAGED_DELTA_KEY, value: stamped }); };
          const rl = ls0.get(SW_STAGED_DELTA_KEY), rm = ms0.get('m');
          rl.onsuccess = () => { fold(isO(rl.result) && isO(rl.result['value']) ? rl.result['value'] : null); check(); };
          rm.onsuccess = () => { const v = isO(rm.result) && isO(rm.result['v']) ? rm.result['v'] : null, vu = v ? s2(v, 'store_uid', 'storeUid') : ''; if (v && (!effUid || !vu || vu === effUid) && isQ(v['lastSeq'])) best = Math.max(best, v['lastSeq']); check(); };
          rl.onerror = rm.onerror = check;
        });
        if (!ok || myP !== pEp) return false;
      } catch { return false; } finally { safe(() => db.close()); }
    } else if (!resync && (hs < best || (isQ(rawAcl) && rawAcl < bestAcl))) return false;
    memStaged.set(pk, stamped); addPart(ph, sid);
    if (actS) {
      if (resync) { pushCovSeq = 0; pushLastSeq = Math.max(pushLastSeq, hs); pushRevEpoch = pushViewerScope = ''; pushAclEpoch = 0; }
      else if (full) { if (ss <= pushLastSeq) pushCovSeq = Math.max(pushCovSeq, hs); pushLastSeq = Math.max(pushLastSeq, hs); }
      else if (isQ(raw['next_since'])) pushLastSeq = Math.max(pushLastSeq, raw['next_since']);
      if (!resync && isQ(rawAcl) && rawAcl > pushAclEpoch) pushAclEpoch = rawAcl;
      if (!resync && !pushRevEpoch && isS(raw['rev_epoch']) && raw['rev_epoch'].trim()) pushRevEpoch = raw['rev_epoch'].trim();
    }
    await savePushCtx(myP);
    return true;
  };
  const readStagedDelta = async (ph: string, sid: string): Promise<Record<string, unknown> | null> => {
    if (!ph || !sid) return null;
    const db = await openSwIdb(idbF, swIdbName(iid, ph, sid), 1200, false);
    if (db) {
      try {
        const row = await idbReq(db.transaction('local', 'readonly').objectStore('local').get(SW_STAGED_DELTA_KEY)).catch(() => null);
        const v = isO(row) && isO(row['value']) ? row['value'] : null;
        return v && (v['instance_id'] ?? v['instanceId']) === iid && (v['store_id'] ?? v['storeId']) === sid && (v['principal_hash'] ?? v['principalHash']) === ph ? v : null;
      } catch { return null; } finally { safe(() => db.close()); }
    }
    const m = memStaged.get(partKey(ph, sid));
    return m && m['instance_id'] === iid && m['store_id'] === sid && m['principal_hash'] === ph ? m : null;
  };
  const wipePushState = async (): Promise<void> => {
    pEp++;
    const hadPh = pushPh || asc, hadSid = pushSid || 'default', needRead = !pushLoaded && !!idbF, hadSaved = pushSaved;
    const parts = new Set<string>([...pushParts, ...memStaged.keys()]);
    if (hadPh) parts.add(partKey(hadPh, hadSid));
    pushLoaded = true; pushSaved = false; pushBoot = null; pushPh = ''; pushSid = 'default'; pushSubId = ''; pushLastSeq = 0; pushCovSeq = 0; pushVapid = ''; resetSyncCtx(); pushParts.clear(); memStaged.clear();
    let t: ReturnType<typeof setTimeout> | undefined;
    const wipeIdb = !idbF ? Promise.resolve() : (async () => {
      const d = needRead ? await readCtxDb(30) : null;
      if (d) {
        if (isS(d['ph']) && d['ph'].trim()) parts.add(partKey(d['ph'].trim(), isS(d['sid']) && d['sid'].trim() ? d['sid'].trim() : 'default'));
        if (Array.isArray(d['ps'])) for (const k of d['ps']) if (isS(k) && k.includes('\0')) parts.add(k);
      }
      await Promise.all([
        ...[...parts].map((k) => { const i = k.indexOf('\0'); return delStaged(k.slice(0, i), k.slice(i + 1)); }),
        (hadSaved || d) ? delSwIdb(idbF, ctxDb, 35) : Promise.resolve(),
      ]);
    })();
    await Promise.race([Promise.all([
      clrBadge?.().catch(noop),
      swReg?.pushManager?.getSubscription?.().then((sub) => sub?.unsubscribe?.().catch(noop), noop),
      swReg?.periodicSync?.unregister?.(SW_DELTA_PERIODIC_TAG).catch(noop),
      swReg?.getNotifications?.().then((ns) => ns.forEach((n) => { const d = isO(n.data) ? n.data : null; if (!d || !isS(d['instanceId']) || d['instanceId'] === iid) safe(() => n.close?.()); }), noop),
      wipeIdb.catch(noop),
    ]), new Promise((r) => { t = setTimeout(r, 65); })]).finally(() => clearTimeout(t));
  };
  const badgeOf = (d: Record<string, unknown>): number | undefined => { const b = isO(d['badges']) ? d['badges'] : null, ny = b ? (b['needs_you'] ?? b['needsYou']) : undefined; return b && isQ(b['unread']) ? b['unread'] + (isQ(ny) ? ny : Math.max(isQ(b['waiting']) ? b['waiting'] : 0, isQ(b['decide']) ? b['decide'] : 0)) : undefined; };
  const canRunOptionBSync = async (myP: number, hasVisible?: boolean): Promise<boolean> => {
    const c = netConn();
    if (!pushStoreBase || hasVisible || exp || myP !== pEp || c?.saveData === true || c?.effectiveType === 'slow-2g' || c?.effectiveType === '2g') return false;
    if (estStorage) {
      const est = await estStorage().catch(() => null);
      if (myP !== pEp || exp) return false;
      if (est && typeof est.quota === 'number' && Number.isFinite(est.quota) && est.quota > 0) {
        const used = typeof est.usage === 'number' && Number.isFinite(est.usage) && est.usage >= 0 ? est.usage : 0;
        if (est.quota - used < Math.max(SW_SYNC_MIN_FREE_BYTES, Math.floor(est.quota * 0.1))) return false;
      }
    }
    return myP === pEp && !exp;
  };
  const pullOptionBSync = async (myP: number, d: Record<string, unknown>, targetThread?: string): Promise<{ readonly auth401: boolean; readonly resync?: boolean; readonly syncJson?: string; readonly headSeq?: number; readonly revEpoch?: string; readonly aclEpoch?: number; readonly viewerScope?: string; readonly hasMore?: boolean }> => {
    const sb = pushStoreBase, tq = pushTreeQuery, baseSince = pushLastSeq, ac = typeof AbortController === 'function' ? new AbortController() : null, timer = ac ? setTimeout(() => ac.abort(), syncTimeoutMs) : undefined;
    const postQ = (body: Record<string, unknown>): Promise<Response> => fx(new Request(`${sb}/api/v1/query`, { method: 'POST', credentials: 'same-origin', cache: 'no-store', headers: { 'content-type': 'application/json', accept: 'application/json' }, body: JSON.stringify(body), ...(ac ? { signal: ac.signal } : {}) }));
    try {
      const er = await postQ({ op: 'events_page', query: { since_seq: baseSince, limit: 200, max_bytes: 131_072, ...(pushRevEpoch ? { rev_epoch: pushRevEpoch } : {}), ...(pushAclEpoch > 0 ? { acl_epoch: pushAclEpoch } : {}) } });
      if (isAuth401(er)) { drop(er); return { auth401: true }; }
      if (!er.ok || myP !== pEp || exp) { drop(er); return { auth401: false }; }
      const eRaw: unknown = await er.json().catch(() => null), ep0 = isO(eRaw) && isO(eRaw['result']) ? eRaw['result'] : null;
      if (myP !== pEp || exp || !ep0) return { auth401: false };
      const eUid = isS(ep0['store_uid']) ? ep0['store_uid'].trim() : '', eSv = ep0['schema_version'], eRe = isS(ep0['rev_epoch']) ? ep0['rev_epoch'].trim() : '', eAcl = ep0['acl_epoch'], eHs = ep0['head_seq'];
      if (!eUid || !isQ(eSv) || eSv < 1 || !eRe || !isQ(eAcl) || !isQ(eHs) || !Array.isArray(ep0['events']) || (pushStoreUid && eUid !== pushStoreUid) || (pushSchemaVer > 0 && eSv !== pushSchemaVer)) return { auth401: false };
      if (ep0['resync_required'] === true || (pushRevEpoch && eRe !== pushRevEpoch) || (pushAclEpoch > 0 && eAcl > pushAclEpoch)) return { auth401: false, resync: true, headSeq: eHs };
      if ((pushAclEpoch > 0 && eAcl < pushAclEpoch) || eHs < baseSince) return { auth401: false };
      const roots: string[] = [], addRoot = (v: unknown): void => { if (!isS(v) || roots.length >= SW_SYNC_MAX_ROOTS) return; const id = v.trim().replace(/^node:/, '').trim(); if (id && id.length <= 128 && !roots.includes(id)) roots.push(id); };
      if (targetThread) addRoot(targetThread);
      const eks = tq && Array.isArray(tq['edge_kinds']) ? new Set(tq['edge_kinds'] as string[]) : null;
      for (const ev of (ep0['events'].length ? ep0['events'] : (Array.isArray(d['events']) ? d['events'] : []))) {
        if (roots.length >= SW_SYNC_MAX_ROOTS) break;
        if (!isO(ev)) continue;
        const k = isS(ev['kind']) ? ev['kind'].trim().toLowerCase() : '', pl = isO(ev['payload']) ? ev['payload'] : null, ek = pl && isS(pl['kind']) ? pl['kind'].trim() : '';
        if ((k === 'edge.put' || k === 'edge.deleted') && (!eks || !eks.size || (ek && eks.has(ek)))) addRoot((pl && isS(pl['dst']) ? pl['dst'] : '') || (isS(ev['target']) ? ev['target'] : ''));
      }
      let itRes: Record<string, unknown> | null = null, itVs = pushViewerScope;
      const remBytes = SW_SYNC_MAX_BYTES - u8Len(JSON.stringify({ v: 1, eventsPage: ep0, ...(tq ? { treeQuery: tq } : {}) })) - 2_048;
      if (tq && roots.length && remBytes >= 4_096 && !ac?.signal.aborted && myP === pEp && !exp) {
        const ir = await postQ({ op: 'incoming_trees', query: { root_ids: roots, ...tq, max_bytes: Math.min(remBytes, 245_760) } });
        if (isAuth401(ir)) { drop(ir); return { auth401: true }; }
        if (ir.ok && myP === pEp && !exp) {
          const iRaw: unknown = await ir.json().catch(() => null), c = isO(iRaw) && isO(iRaw['result']) ? iRaw['result'] : null;
          if (myP === pEp && !exp && c) {
            const iUid = isS(c['store_uid']) ? c['store_uid'].trim() : '', iSv = c['schema_version'], iRe = isS(c['rev_epoch']) ? c['rev_epoch'].trim() : '', iAcl = c['acl_epoch'], iHs = c['head_seq'];
            const ts = Array.isArray(c['trees']) ? c['trees'] : null, wantVs = pushViewerScope || (ts?.length && isO(ts[0]) ? etagViewerScope(ts[0]['etag']) : '');
            if (ts && (!ts.length || (!!wantVs && ts.every((t) => isO(t) && etagViewerScope(t['etag']) === wantVs))) && iUid === eUid && iSv === eSv && iRe === eRe && isQ(iAcl) && iAcl >= eAcl && isQ(iHs) && iHs >= eHs) { itRes = c; if (wantVs) itVs = wantVs; }
          }
        } else drop(ir);
      }
      if (myP !== pEp || exp) return { auth401: false };
      let syncJson = JSON.stringify({ v: 1, eventsPage: ep0, ...(itRes && tq ? { incomingTrees: itRes, treeQuery: tq } : {}) });
      if (u8Len(syncJson) > SW_SYNC_MAX_BYTES) { syncJson = itRes ? JSON.stringify({ v: 1, eventsPage: ep0 }) : ''; if (syncJson && u8Len(syncJson) > SW_SYNC_MAX_BYTES) syncJson = ''; }
      return { auth401: false, ...(syncJson ? { syncJson } : {}), headSeq: itRes && isQ(itRes['head_seq']) ? Math.max(eHs, itRes['head_seq']) : eHs, revEpoch: eRe, aclEpoch: itRes && isQ(itRes['acl_epoch']) ? Math.max(eAcl, itRes['acl_epoch']) : eAcl, ...(itVs ? { viewerScope: itVs } : {}), hasMore: ep0['has_more'] === true || ep0['truncated'] === true };
    } catch { return { auth401: false }; } finally { if (timer !== undefined) clearTimeout(timer); }
  };
  const fetchAndStageDelta = async (ph: string, sid: string, o0?: { readonly targetThread?: string; readonly hasVisible?: boolean; readonly applyDeltaBadge?: boolean }): Promise<{ readonly ok: boolean; readonly auth401: boolean; readonly headSeq?: number; readonly badge?: number }> => {
    if (!ph || !sid || exp) return { ok: false, auth401: false };
    const myP = pEp, qs = new URLSearchParams({ since: String(pushLastSeq), limit: '50' });
    if (sid !== 'default') qs.set('store_id', sid); if (pushSubId) qs.set('subscription_id', pushSubId);
    try {
      const r = await fx(new Request(`${pushStoreBase || `${origin}${base}`}/api/push/delta?${qs.toString()}`, { credentials: 'same-origin', cache: 'no-store' }));
      if (isAuth401(r)) { drop(r); return { ok: false, auth401: true }; }
      if (!r.ok || myP !== pEp || exp) { drop(r); return { ok: false, auth401: false }; }
      const d: unknown = await r.json().catch(() => null);
      if (!isO(d) || myP !== pEp || exp || !deltaFenceOk(ph, sid, d)) return { ok: false, auth401: false };
      const dHs = d['head_seq'] as number, earlyBadge = badgeOf(d);
      if (o0?.applyDeltaBadge && earlyBadge !== undefined && (d['resync_required'] === true || dHs >= pushLastSeq)) await applyBadge(earlyBadge);
      let toStage: Record<string, unknown> = d;
      if (d['resync_required'] !== true && dHs >= pushLastSeq && await canRunOptionBSync(myP, o0?.hasVisible)) {
        const sr = await pullOptionBSync(myP, d, o0?.targetThread);
        if (sr.auth401) return { ok: false, auth401: true }; if (myP !== pEp || exp) return { ok: false, auth401: false };
        if (sr.resync) toStage = { ...d, ...(isQ(sr.headSeq) && sr.headSeq > dHs ? { head_seq: sr.headSeq } : {}), resync_required: true };
        else if (sr.syncJson) toStage = { ...d, ...(sr.headSeq !== undefined && sr.headSeq > dHs ? { head_seq: sr.headSeq } : {}), ...(sr.hasMore ? { has_more: true } : {}), ...(sr.revEpoch ? { rev_epoch: sr.revEpoch } : {}), ...(sr.aclEpoch !== undefined ? { acl_epoch: sr.aclEpoch } : {}), ...(sr.viewerScope ? { viewer_scope: sr.viewerScope } : {}), staged_sync_json: sr.syncJson };
      }
      const staged = await writeStagedDelta(ph, sid, toStage, myP), appBadge = staged ? badgeOf(toStage) : undefined, hs = isQ(toStage['head_seq']) ? toStage['head_seq'] : undefined;
      if (staged && hs !== undefined) bcast?.({ type: 'STAGED_DELTA_READY', storeId: sid, headSeq: hs });
      return { ok: staged, auth401: false, ...(hs !== undefined ? { headSeq: hs } : {}), ...(appBadge !== undefined ? { badge: appBadge } : {}) };
    } catch { return { ok: false, auth401: false }; }
  };
  const pauseMs = Math.max(0, o.precachePauseMs ?? 300), settleMs = Math.max(0, o.precacheSettleMs ?? 0), wake = (): void => { wk.forEach((f) => f()); wk.clear(); }, bump = (): void => { pauseMs && (busy = Math.max(busy, Date.now() + pauseMs)); };
  const waitIdle = async (my: number, ex = 0): Promise<void> => { for (const cap = Date.now() + 5_000, u = ex ? Date.now() + ex : 0; my === ep;) {
    const now = Date.now(), rem = Math.max(u - now, now < cap ? busy - now : 0); if (!navN && rem <= 0) return;
    await new Promise<void>((r) => { const f = (): void => { t !== undefined && clearTimeout(t); wk.delete(f); r(); }, t = !navN && rem > 0 ? setTimeout(f, rem) : undefined; wk.add(f); });
  } };
  const totB = (): number => { let n = 0; vbs.forEach((b) => n += b); return n; };
  const setSz = (v: string, m: Map<string, number>): void => { let n = 0; m.forEach((b) => n += b); szs.set(v, m); vbs.set(v, n); };
  const ser = <T>(fn: () => Promise<T>): Promise<T> => { const r = q.then(fn, fn); q = r.then(noop, noop); return r; };
  const pin = (id: string, v: string): void => { pins.get(id) !== v && miss.delete(id); pins.set(id, v); }, unpin = (id: string): void => { pins.delete(id); miss.delete(id); };
  const mkRdy = (v: string, sh?: string | null, t?: number): void => { rdy.set(v, ++g0); sh ? shs.set(v, sh) : shs.delete(v); t !== undefined && vts.set(v, t); miss.forEach((mv, id) => mv === v && miss.delete(id)); };
  const unRdy = (v: string): void => { rdy.delete(v); shs.delete(v); vts.delete(v); szs.delete(v); vbs.delete(v); act === v && (act = null, rtv = false); stg === v && (stg = null); };
  const hold = (v: string, d: number, my = ep): void => { const n = (rd.get(v) ?? 0) + d; my === ep && (n > 0 ? rd.set(v, n) : rd.delete(v)); };
  const openR = async (v: string | null, my: number): Promise<Cache | null> => {
    const vg = v && my === ep && rdy.get(v), p = vg && await cs.has(vp + v) ? my === ep && cs.open(vp + v) : (vg && my === ep && rdy.get(v) === vg && unRdy(v), 0), d = p && p.then(noop, noop);
    return p && d ? (ops.add(d), d.then(() => ops.delete(d)), p.then((c) => my === ep ? c : null)) : null;
  };
  const relOf = (raw: string): readonly [string, string, URL] | 0 => safe(() => { const u = new URL(raw, origin), p = u.pathname, r = u.origin !== origin ? '' : !base ? p : p === base ? '/' : p.startsWith(base + '/') ? p.slice(base.length) : ''; return r ? [u.href, r, u] as const : 0; });
  const parse = (raw: string): readonly [string, string, URL] | 0 => { const x = relOf(raw); return x && x[1] !== M && !DENY_RE.test(x[1]) ? x : 0; };
  const putM = (c: Cache, v: string, shell: string | null, state: string, t = mt = Math.max(Date.now(), mt + 1)): Promise<void> => { vts.set(v, t); const m = szs.get(v); return c.put(meta, new Response(JSON.stringify({ v, shell, state, t, b: vbs.get(v) ?? 0, ...(m ? { z: [...m] } : {}), ...(asc ? { a: asc } : {}), ...(rtv && v === act ? { rt: 1 } : {}), ...(!idbF && pushSaved ? { pc: ctxRec() } : {}) }))); };
  const putV = (v: string, my: number, t?: number): Promise<void> => cs.open(vp + v).then((c) => my === ep ? putM(c, v, shs.get(v) ?? null, 'active', t) : undefined).catch(noop);
  const clr = async (e: boolean): Promise<{ readonly ok: true; readonly deleted: number }> => (ep++, ls = 0, exp = e, rtv = false, act = stg = null, [pins, miss, shs, rdy, rd, vts, szs, vbs].forEach((m) => m.clear()), wake(), boot = Promise.resolve(), { ok: true, deleted: await ser(async () => { while (ops.size) await Promise.all([...ops]); return wipe(cs, iid); }) });
  const purgeAllSw = (e: boolean, bc = true): Promise<{ readonly ok: true; readonly deleted: number }> => Promise.all([clr(e), wipePushState()]).then(([r]) => (bc && bcast?.({ type: 'AUTH_PURGED' }), r));
  const ack = (uiVersion: string, error?: string): SwAckMsg => ({ type: 'PRECACHE_ACK', ok: !error, uiVersion, active: !error && act === uiVersion, ...(error ? { error } : {}) });
  const putSt = (c: Cache, v: string, sh: string | null = shs.get(v) ?? null): Promise<void> => putM(c, v, sh, v === stg ? 'staged' : 'active', vts.get(v) ?? 0).catch(noop);
  const stripShells = async (my: number, only?: string): Promise<number> => {
    let n = 0;
    for (const [v, sh] of [...shs]) if (my === ep && (!only || v === only)) {
      shs.delete(v); const c = await cs.open(vp + v).catch(() => null);
      if (c && my === ep && await c.delete(sh).catch(noop)) { n++; const m = szs.get(v); m?.delete(sh) && setSz(v, m); await putSt(c, v, null); }
    }
    return n;
  };
  const fit = async (my: number, kv = act): Promise<number> => {
    let del = 0;
    for (const v of totB() > maxB ? [...rdy.keys()].sort((a, b) => +(a === kv) - +(b === kv) || +(a === act) - +(b === act) || (vts.get(a) ?? 0) - (vts.get(b) ?? 0)) : []) {
      if (totB() <= maxB || my !== ep) break;
      if (v !== kv && v !== act && !rd.has(v)) { unRdy(v); await cs.delete(vp + v).catch(noop) && del++; continue; }
      const m = szs.get(v), sh = shs.get(v), c = m && await cs.open(vp + v).catch(() => null); let chg = 0;
      if (m && c && my === ep) for (const [u] of [...m]) { if (totB() <= maxB || my !== ep) break; if (u !== sh) { await c.delete(u).catch(noop); m.delete(u); setSz(v, m); chg = 1; } }
      chg && c && my === ep && await putSt(c, v);
    }
    return del;
  };
  const init = (): Promise<void> => boot ??= ((my = ep) => ser(async () => {
    let ba = -1, bs = -1;
    for (const k of my === ep ? await cs.keys() : []) if (k.startsWith(vp)) {
      const c = my === ep && await cs.open(k).catch(() => null), d: unknown = c && my === ep && await c.match(meta).then((m) => m?.json()).catch(noop);
      if (my !== ep) return;
      const s = isO(d) ? d.state : 0, v = isO(d) && d.v, t = isO(d) && typeof d.t === 'number' ? d.t : 0, ma = isO(d) && isS(d.a) ? d.a.trim() : '';
      if (c && isO(d) && isS(v) && k === vp + v && (!s || s === 'active' || s === 'staged') && !(asc && ma && ma !== asc)) {
        asc ||= ma; const m = new Map<string, number>();
        if (Array.isArray(d.z)) d.z.forEach((e) => Array.isArray(e) && isS(e[0]) && typeof e[1] === 'number' && e[1] >= 0 && m.set(e[0], e[1]));
        else for (const rq of await c.keys().catch(() => [])) if (rq.url !== meta) { const r = await c.match(rq); r && m.set(rq.url, await resB(r)); }
        if (my !== ep) return;
        setSz(v, m); mt = Math.max(mt, t); mkRdy(v, isS(d.shell) ? d.shell : null, t);
        s === 'staged' ? t >= bs && (bs = t, stg = v) : t >= ba && (ba = t, act = v, rtv = d.rt === 1, !idbF && !pushLoaded && isO(d.pc) && (applyPushCtx(d.pc), pushSaved = true));
      } else await cs.delete(k).catch(noop);
    }
    stg === act && (stg = null);
    my === ep && imm && shs.size && await stripShells(my);
    my === ep && await fit(my);
  }))();
  const loadPushCtx = (): Promise<void> => pushLoaded ? init() : (pushBoot ??= (async () => {
    const my = pEp; await init(); if (my !== pEp || pushLoaded) return;
    const d = idbF ? await readCtxDb(300) : null; if (my !== pEp || pushLoaded) return;
    if (d) {
      const dph = isS(d['ph']) ? d['ph'].trim() : '';
      if (asc && dph && dph !== asc) await Promise.all([delStaged(dph, isS(d['sid']) && d['sid'].trim() ? d['sid'].trim() : 'default'), delSwIdb(idbF, ctxDb, 40)]);
      else { applyPushCtx(d); pushSaved = true; }
    }
    if (my === pEp) { pushPh ||= asc; pushLoaded = true; }
  })().finally(() => { pushBoot = null; }));
  const prune = (my: number): unknown => listC && pins.size && ((s) => listC().then((a) => my === ep && s.forEach((id) => a.includes(id) || unpin(id)), noop))([...pins.keys()]);
  const prom = async (v: string, my: number): Promise<boolean> => await cs.has(vp + v) ? my === ep && (act = v, rtv = false, stg === v && (stg = null), await putV(v, my), my === ep) : (my === ep && unRdy(v), false);
  const hasP = (v: string): boolean => [...pins.values()].includes(v), stale = (v: string, s: number): boolean => s < ls && v !== act && v !== stg;
  const place = async (c: Cache, v: string, sh: string | null, cid: string, seq: number, my: number, force: boolean): Promise<number> => {
    if (stale(v, seq)) return (cid || hasP(v)) && (force && await putM(c, v, sh, 'active', 0), my === ep && (mkRdy(v, sh, 0), cid && pin(cid, v))), my === ep ? 1 : 0;
    const oth = [...pins].filter(([id, p]) => id !== cid && p !== v), mkA = !act || rtv || act === v || !oth.some(([, p]) => rdy.has(p)), chg = (mkA ? act : stg) !== v, old = stg;
    mkA && (rtv = false);
    if ((force || chg) && (await putM(c, v, sh, mkA ? 'active' : 'staged'), my !== ep)) return 0;
    ls = Math.max(ls, seq); exp = false; mkRdy(v, sh, vts.get(v)); cid && pin(cid, v);
    mkA ? (act = v, stg === v && (stg = null)) : (stg = v, old && old !== v && old !== act && rdy.has(old) && (hasP(old) || rd.has(old)) && await putV(old, my, 0));
    return my === ep ? (chg && (!mkA || oth.length) ? 2 : 1) : 0;
  };
  const adopt = async (v: string, list: readonly (readonly [string, string])[], sh: string | null, cid: string, seq: number, my: number): Promise<number> => my === ep && !exp && rdy.has(v) && (shs.get(v) ?? null) === sh && await cs.has(vp + v) && my === ep ? cs.open(vp + v).then(async (c) => (await Promise.all(list.map(([u, r]) => (r === MF && u !== sh) || c.match(u)))).every(Boolean) && my === ep ? place(c, v, sh, cid, seq, my, false) : 0) : 0;
  const sweep = async (my = ep, kv?: string): Promise<number> => (await init(), my === ep && await prune(my), my === ep ? ser(async () => my === ep ? (await wipe(cs, iid, new Set([act, stg, ...pins.values(), ...rd.keys()].filter(isS).map((v) => vp + v)), (k) => k.startsWith(vp) && unRdy(k.slice(vp.length)))) + (await fit(my, kv)) : 0) : 0);
  const cacheImm = (tv: string, href: string, r: Response, my: number, isRt: boolean): void => eat(resB(r).then((b): unknown => b > 0 && b <= maxB && my === ep && !exp && ser(async () => {
    if (my !== ep || exp || (!isRt && !rdy.has(tv))) return;
    if (isRt && !rdy.has(tv)) { const p = rtv && act !== tv && act; act = tv; rtv = true; setSz(tv, new Map()); mkRdy(tv); p && !hasP(p) && !rd.has(p) && (unRdy(p), await cs.delete(vp + p).catch(noop)); }
    const c = await cs.open(vp + tv).catch(() => null); if (!c || my !== ep || exp) return;
    await c.put(href, r); const m = szs.get(tv) ?? new Map(); m.delete(href); m.set(href, b); setSz(tv, m);
    await putSt(c, tv); await fit(my, tv);
  })));
  const setMode = async (m: SwModeInput): Promise<{ readonly ok: true; readonly evictedShells: number }> => {
    await (m.authScope !== undefined ? loadPushCtx() : init()); const ns = (m.authScope ?? '').trim();
    if (m.immutableOnly !== undefined) imm = !!m.immutableOnly;
    if (m.hotReload !== undefined) hr = !!m.hotReload;
    if (m.authScope !== undefined && ((asc && ns !== asc) || (pushPh && ns !== pushPh))) { const r = await purgeAllSw(false, false); asc = ns; pushPh = ns; return { ok: true, evictedShells: r.deleted }; }
    asc ||= ns; if (ns) pushPh ||= ns; const my = ep;
    return { ok: true, evictedShells: imm && shs.size ? await ser(() => my === ep ? stripShells(my) : Promise.resolve(0)) : 0 };
  };
  const reval = (v: string, sh: string | null, r: Response | void, my: number, isSh: boolean): void => {
    const fin = (x: Response): void => { isSh ? drop(x) : void drainPre(x); };
    if (!r || exp || my !== ep) return r ? fin(r) : undefined;
    if (badAuth(r)) return fin(r), void purgeAllSw(false).catch(noop);
    const nv = (r.headers.get('x-imp-ui-build-id') ?? '').trim();
    if (r.status === 200 && !r.redirected && nv && VER_RE.test(nv) && nv !== v) return fin(r), void ser(() => my === ep ? stripShells(my, v) : Promise.resolve(0)).then(() => { my === ep && !exp && bcast?.({ type: 'UPDATE_READY', uiVersion: nv }); }, noop);
    if (!isSh || !sh || !okRes(r)) return fin(r);
    const cl = r.clone(); eat(r.arrayBuffer().then(({ byteLength: b }): unknown => b > 0 && b <= maxB && my === ep && !exp ? ser(async () => {
      const c = my === ep && !exp && !imm && shs.get(v) === sh ? await cs.open(vp + v).catch(() => null) : null;
      if (c && my === ep) { await c.put(sh, cl); const m = szs.get(v) ?? new Map(); m.set(sh, b); setSz(v, m); await putSt(c, v, sh); await fit(my, v); } else drop(cl);
    }) : drop(cl), () => drop(cl)));
  };
  return {
    get activeVersion() { return act; }, get stagedVersion() { return stg; }, instanceId: iid,
    get cachedBytes() { return totB(); }, maxCacheBytes: maxB, get immutableOnly() { return imm; }, get hotReload() { return hr; },
    pinClient: (id, v) => { !exp && id && VER_RE.test(v) && pin(id, v); }, releaseClient: unpin, sweep: () => sweep(), setMode,
    async precache(v, assets, shellUrl, cid = '', mode) {
      if (!VER_RE.test(v)) return ack(v, 'Bad');
      const my0 = ep;
      await init();
      if (my0 !== ep) return ack(v, 'Fail');
      if (mode) await setMode(mode);
      const my = ep, seq = ++ps, noSh = imm || shellUrl === null || shellUrl === '';
      const sp = noSh ? 0 : parse(shellUrl ?? base + '/'), sh = sp ? sp[0] : null, map = new Map<string, string>(sp ? [[sp[0], sp[1]]] : []);
      for (const a of assets) {
        const p = parse(a); if (!p) return ack(v, 'Bad');
        if (noSh) { const im = IMM_RE.exec(p[1]); if (!im || im[3]) continue; }
        map.set(p[0], p[1]);
      }
      const list = [...map], run = async (fn: () => Promise<number>): Promise<number> => (await prune(my), my === ep ? ser(fn).catch(() => -1) : 0);
      if (!list.length || my !== ep) return ack(v, 'Bad');
      const fin = async (r: number): Promise<SwAckMsg> => r < 1 ? ack(v, r === -2 ? 'Budget' : 'Fail') : (r > 1 && my === ep && bcast?.({ type: 'UPDATE_READY', uiVersion: v }), my === ep && await sweep(my, v), ack(v, my === ep ? undefined : 'Fail'));
      const f0 = !exp && rdy.has(v) && await run(() => adopt(v, list, sh, cid, seq, my)); if (f0 || my !== ep) return fin(f0 || 0);
      const fetched = new Map<string, readonly [Response, number]>(), rvs = exp ? [] : [stg, act].filter((x, j, a): x is string => !!x && x !== v && rdy.has(x) && a.indexOf(x) === j);
      let authBad = 0;
      rvs.forEach((x) => hold(x, 1, my));
      try {
        const rc = await Promise.all(rvs.map((x) => openR(x, my))); let bad = 0, first = 1;
        for (const [u, rel] of list) { if (bad || my !== ep) break; try {
          const im = u !== sh && IMM_RE.exec(rel); let h: Response | undefined; if (im) for (const c of rc) if (c && (h = await c.match(u))) break;
          if (!h) { await waitIdle(my, first ? settleMs : 0); first = 0; if (my !== ep) break; }
          const r = h ?? await fx(new Request(u, { credentials: 'same-origin', cache: im ? 'default' : 'reload' }));
          if (!h && u === sh) { if (badAuth(r)) { drop(r); authBad = bad = 1; break; } const sv = (r.headers.get('x-imp-ui-build-id') ?? '').trim(); if (sv && VER_RE.test(sv) && sv !== v) { drop(r); bad = 1; break; } }
          if (h || okRes(r, !!(im && im[1]))) { const cl = r.clone(); fetched.set(u, [cl, (await r.arrayBuffer()).byteLength]); } else if (rel !== MF || r.status !== 200) bad = 1;
        } catch { bad = 1; } }
        if (authBad) { await purgeAllSw(true); return ack(v, 'Auth'); }
        if (bad || my !== ep) return ack(v, 'Fail');
      } finally { rvs.forEach((x) => hold(x, -1, my)); }
      const ordered: (readonly [string, Response, number])[] = [];
      let sum = 0;
      for (const [u] of list) {
        const e = fetched.get(u); if (!e) continue;
        if (e[1] > maxB) { if (u === sh) return ack(v, 'Budget'); continue; }
        if (sum + e[1] > maxB) continue;
        sum += e[1]; ordered.push([u, e[0], e[1]]);
      }
      if (!ordered.length) return ack(v, 'Budget');
      return fin(await run(() => adopt(v, list, sh, cid, seq, my).then(async (f) => {
        if (f || my !== ep || (stale(v, seq) && !cid && !hasP(v))) return f || (my === ep ? 1 : 0);
        await cs.delete(vp + v); if (my !== ep) return 0; const c = await cs.open(vp + v), sm = new Map<string, number>();
        for (const [u, r, b] of ordered) { if (my !== ep) return 0; await c.put(u, r); sm.set(u, b); }
        setSz(v, sm);
        return my === ep ? place(c, v, sh, cid, seq, my, true) : 0;
      }).catch(async () => (my === ep && (unRdy(v), await cs.delete(vp + v).catch(noop)), -1))));
    },
    async activate(v) { const my = ep; await init(); const ok = my === ep && await ser(async () => !!(v ??= stg ?? undefined) && my === ep && rdy.has(v) && prom(v, my)); ok && await sweep(my); return { type: 'ACTIVATE_ACK', ok: ok && my === ep, activeVersion: act }; },
    handleFetch(req, cid = '', rcid = '', pre) {
      const rp = relOf(req.url), np = isPre(pre), nav = req.mode === 'navigate'; if (rp && (nav || rp[1].startsWith('/api/') || rp[1].startsWith('/stores/'))) bump();
      if (rp && LOGOUT_RE.test(rp[1])) return eatPre(np && pre), purgeAllSw(true).then(() => fxSafe(req));
      const p = !exp && req.method === 'GET' && rp && rp[1] !== M && !DENY_RE.test(rp[1]) ? rp : 0;
      if (!p || p[2].searchParams.has('token') || req.headers.has('authorization') || req.headers.has('range')) return np && pre.then(noop, noop), null;
      const [href, rel] = p;
      let preAuth = false;
      const pr = nav ? np && pre.then((r) => r instanceof Response ? (badAuth(r) && (preAuth = true), r) : undefined, noop) : (eat(np && pre), null); if (pr !== null) navN++;
      const run = async (): Promise<Response> => {
        const my = ep, ok = () => !exp && my === ep, fence = () => purgeAllSw(false).catch(noop);
        await init(); if (!ok()) return eatPre(pr), fxSafe(req);
        if (pr !== null) {
          let v: string | null = null, swp = false; const noSh = imm;
          stg && rdy.has(stg) ? await ser(async () => { ok() && (stg && rdy.has(stg) && (swp = await prom(stg, my)), !noSh && ok() && act && rdy.has(act) && hold(v = act, 1)); }) : !noSh && act && rdy.has(act) && hold(v = act, 1);
          try {
            const c = !noSh && !preAuth && v && await openR(v, my), sh = v && shs.get(v), h = c && !preAuth && ((await c.match(href)) ?? (sh && await c.match(sh)));
            if (h && ok() && !preAuth) {
              const sv = v!, ss = sh || null, bg = (): void => { hr && ss && ok() && fx(new Request(ss, { credentials: 'same-origin', cache: 'no-cache' })).then((r) => reval(sv, ss, r, my, true), noop); };
              pr ? pr.then((r) => r ? reval(sv, ss, r, my, false) : bg(), bg) : bg(); return rcid && pin(rcid, sv), h.clone();
            }
          } finally { v && hold(v, -1, my); swp && my === ep && sweep(my).catch(noop); }
          const r = pr && ok() && await pr;
          if (r && ok() && !r.bodyUsed) return badAuth(r) && await fence(), r;
          r ? void drainPre(r) : eatPre(pr);
          const nr = await fxSafe(req); return badAuth(nr) && ok() && await fence(), nr;
        }
        const im0 = IMM_RE.exec(rel), isImm = !!(im0 && !im0[3]);
        cid && !pins.has(cid) && act && !rtv && rdy.has(act) && pin(cid, act);
        const pv = cid ? pins.get(cid) : act, lu = (!hr || isImm) && (pv ?? (rtv ? act : null));
        const h = lu && (hold(lu, 1), await openR(lu, my).then((c) => c?.match(href)).finally(() => hold(lu, -1, my)));
        if (h && ok()) return h.clone();
        const r = await fxSafe(req);
        if (ok() && isImm) {
          if (r.status === 404 && cid && pv && miss.get(cid) !== pv && /\.(?:m?js|css)$/i.test(rel)) {
            const m: SwAckMsg = { type: 'VERSION_MISS', uiVersion: pv, url: href, activeVersion: act, stagedVersion: stg }; miss.set(cid, pv); tell ? tell(cid, m) : bcast?.(m);
          } else if (!hr && IMM_EXT_RE.test(rel) && okRes(r, !!im0![1]) && /\bimmutable\b/i.test(r.headers.get('cache-control') ?? '')) {
            const a16 = im0![1] ? '' : rel.slice(8, 24), hv = a16 || im0![2] || '', nRt = imm && !hr && (!act || (rtv && !!a16 && a16 !== act)), tv = nRt ? hv : (pv && rdy.has(pv) ? pv : (!pv && act && rdy.has(act) ? act : ''));
            VER_RE.test(tv) && cacheImm(tv, href, r.clone(), my, nRt);
          }
        }
        return r;
      };
      return pr !== null ? run().finally(() => { navN--; bump(); wake(); }) : run();
    },
    async setPushContext(ctx) {
      const my0 = pEp; await loadPushCtx(); if (my0 !== pEp) return { ok: true };
      const nph = isS(ctx.principalHash) ? ctx.principalHash.trim() : '', nsid = isS(ctx.storeId) ? ctx.storeId.trim() : '';
      if (nph && ((pushPh && nph !== pushPh) || (asc && nph !== asc))) await wipePushState();
      const prev = JSON.stringify(ctxRec());
      if (nph) { pushPh = nph; asc = nph; }
      if (nsid && nsid !== pushSid) { pEp++; pushSid = nsid; pushLastSeq = 0; pushCovSeq = 0; resetSyncCtx(); }
      const nUid = isS(ctx.storeUid) ? ctx.storeUid.trim() : '', nSv = isQ(ctx.schemaVersion) && ctx.schemaVersion > 0 ? ctx.schemaVersion : 0, nRe = isS(ctx.revEpoch) ? ctx.revEpoch.trim() : '';
      const uidRot = !!pushStoreUid && !!nUid && nUid !== pushStoreUid, epRot = uidRot || (pushSchemaVer > 0 && nSv > 0 && nSv !== pushSchemaVer) || (!!pushRevEpoch && !!nRe && nRe !== pushRevEpoch);
      if (uidRot) { pEp++; pushLastSeq = 0; pushCovSeq = 0; if (pushPh) memStaged.delete(partKey(pushPh, pushSid)); }
      if (epRot) { pushRevEpoch = pushViewerScope = ''; pushAclEpoch = 0; } const myP = pEp;
      if (isS(ctx.subscriptionId)) pushSubId = SUB_RE.test(ctx.subscriptionId.trim()) ? ctx.subscriptionId.trim() : '';
      if (isQ(ctx.lastSeq)) pushLastSeq = Math.max(pushLastSeq, ctx.lastSeq); if (isS(ctx.vapidPublicKey)) pushVapid = ctx.vapidPublicKey.trim();
      if (ctx.storeApiBase !== undefined) pushStoreBase = normStoreBase(ctx.storeApiBase, origin); if (nUid) pushStoreUid = nUid;
      if (nSv > 0) pushSchemaVer = nSv; if (nRe) pushRevEpoch = nRe;
      if (isQ(ctx.aclEpoch)) pushAclEpoch = ctx.aclEpoch; if (ctx.viewerScope !== undefined) pushViewerScope = isS(ctx.viewerScope) ? ctx.viewerScope.trim() : '';
      if (ctx.treeQuery !== undefined) pushTreeQuery = normTreeQuery(ctx.treeQuery); if (pushPh) addPart(pushPh, pushSid);
      if (uidRot && pushPh) await delStaged(pushPh, pushSid);
      if (myP === pEp && (!pushSaved || JSON.stringify(ctxRec()) !== prev)) await savePushCtx(myP);
      return { ok: true };
    },
    drainStagedDeltas: async (ph, sid) => (await loadPushCtx(), readStagedDelta((ph ?? pushPh).trim(), (sid ?? pushSid).trim() || 'default')),
    async handlePush(rawPayload) {
      await loadPushCtx();
      let data: unknown = rawPayload;
      if (isO(rawPayload) && typeof rawPayload['json'] === 'function') {
        try { data = (rawPayload['json'] as () => unknown)(); } catch {
          try { data = JSON.parse(String((rawPayload['text'] as () => string)())); } catch { data = null; }
        }
      }
      const p = isO(data) ? data : {};
      const title = isS(p['title']) && p['title'].trim() ? p['title'].trim().slice(0, 120) : 'Impromptu';
      const body = isS(p['body']) ? p['body'].trim().slice(0, 240) : 'New activity';
      const kind = isS(p['kind']) && /^[a-z0-9_-]{1,32}$/i.test(p['kind']) ? p['kind'] : 'activity';
      const dl = validateNotificationDeepLink(p['route'] ?? p['url'] ?? { view: 'chat' }, origin, base);
      const tagKey = dl?.route?.thread || dl?.route?.channel || dl?.route?.view || 'general';
      const tag = `imp:${iid}:${dl?.route?.store ? `${dl.route.store}:` : ''}${kind}:${tagKey}`;
      const payloadBadge = isQ(p['badge']) ? p['badge'] : null;
      if (payloadBadge !== null) await applyBadge(payloadBadge);
      const clients = listClients ? await listClients().catch(() => []) : [];
      const sameInstVis = (c: SwWindowClientLike): boolean => c.visibilityState === 'visible' && (!c.url || validateNotificationDeepLink(c.url, origin, base) !== null);
      const hasFocused = clients.some((c) => c.focused === true && sameInstVis(c));
      const hasVisible = clients.some(sameInstVis);
      let shown = false;
      if (!hasFocused && swReg?.showNotification) {
        try {
          await swReg.showNotification(title, {
            body, tag, renotify: false,
            data: { instanceId: iid, ...(dl?.route ? { route: dl.route } : {}), ...(dl?.url ? { url: dl.url } : {}), ...(isQ(p['seq']) ? { seq: p['seq'] } : {}) },
          });
          shown = true;
        } catch {}
      }
      const ph = pushPh, sid = pushSid || 'default', pSeq = isQ(p['seq']) ? p['seq'] : null;
      const dr = pSeq !== null && pSeq > 0 && pushCovSeq >= pSeq ? { ok: false, auth401: false } : await fetchAndStageDelta(ph, sid, { ...(dl?.route?.thread && (!dl.route.store || dl.route.store === sid) ? { targetThread: dl.route.thread } : {}), hasVisible, applyDeltaBadge: payloadBadge === null });
      if (dr.auth401) { await purgeAllSw(true); return { shown, deltaPrewarmed: false, badge: null }; }
      const effBadge = payloadBadge ?? dr.badge ?? null;
      return { shown, deltaPrewarmed: dr.ok, badge: effBadge };
    },
    async handleNotificationClick(notification) {
      safe(() => notification.close?.());
      const d = isO(notification.data) ? notification.data : null;
      const target = d ? (d['route'] ?? d['url']) : null;
      const dl = target != null ? validateNotificationDeepLink(target, origin, base) : null;
      if (!dl) return { action: 'rejected' };
      const clients = listClients ? await listClients().catch(() => []) : [];
      const sameInst = clients.find((c) => !c.url || validateNotificationDeepLink(c.url, origin, base) !== null);
      if (sameInst) {
        try { await sameInst.focus?.(); } catch {}
        post(sameInst, { type: 'PUSH_DEEP_LINK', url: dl.url, ...(dl.route ? { route: dl.route } : {}) });
        return { action: 'focused', url: dl.url };
      }
      if (openWindow) {
        try { await openWindow(dl.url); return { action: 'opened', url: dl.url }; } catch {}
      }
      return { action: 'noop', url: dl.url };
    },
    async handlePushSubscriptionChange(ev) {
      if (exp) return false;
      await loadPushCtx();
      if (exp) return false;
      const subId = pushSubId;
      const pm = swReg?.pushManager;
      let next = ev?.newSubscription ?? null;
      if (!next && pm?.subscribe && pushVapid) {
        const key = b64UrlToBytes(pushVapid);
        if (key && key.byteLength === 65) {
          try { next = await pm.subscribe({ userVisibleOnly: true, applicationServerKey: key }); } catch { next = null; }
        }
      }
      const js = next?.toJSON?.();
      const keys = isO(js?.['keys']) ? js['keys'] : null;
      const ep0 = isS(js?.['endpoint']) ? js['endpoint'] : (isS(next?.endpoint) ? next.endpoint : '');
      if (subId && ep0 && keys && isS(keys['p256dh']) && isS(keys['auth'])) {
        try {
          const r = await fx(new Request(`${pushStoreBase || `${origin}${base}`}/api/push/subscriptions/${encodeURIComponent(subId)}`, {
            method: 'PUT', credentials: 'same-origin', cache: 'no-store',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ transport: 'webpush', endpoint: ep0, p256dh: keys['p256dh'], auth: keys['auth'] }),
          }));
          if (r.status === 401) { drop(r); await purgeAllSw(true); return false; }
          const ok = r.ok; drop(r);
          if (ok) { bcast?.({ type: 'PUSH_SUB_CHANGED', endpoint: ep0 }); return true; }
        } catch {}
      }
      bcast?.({ type: 'PUSH_SUB_CHANGED' });
      return false;
    },
    async handleSync(tag) {
      if (tag !== SW_OUTBOX_SYNC_TAG || exp) return { ok: true, flushed: 0, deduped: 0, remaining: 0 };
      await loadPushCtx();
      const ph = pushPh;
      const sid = pushSid || 'default';
      const sb = pushStoreBase;
      const myP = pEp;
      if (exp || !ph || !sid || !idbF) return { ok: true, flushed: 0, deduped: 0, remaining: 0 };
      const runFlush = async (): Promise<SwSyncResult> => {
        const db = await openSwIdb(idbF, swIdbName(iid, ph, sid), 1200, false);
        if (!db) return { ok: true, flushed: 0, deduped: 0, remaining: 0 };
        let flushed = 0, deduped = 0;
        const persistOne = async (u: Record<string, unknown>): Promise<boolean> => {
          if (myP !== pEp || exp) return false;
          const id = String(u['clientOpId']), tx = db.transaction('outbox', 'readwrite'), st = tx.objectStore('outbox'), rq = st.getAll();
          let found = false;
          rq.onsuccess = () => {
            const out = new Map<string, Record<string, unknown>>();
            for (const row of sortOb(rq.result)) { const k = String(row['clientOpId']); if (!out.has(k)) out.set(k, k === id ? (found = true, { ...u }) : row); }
            if (found) { st.clear(); [...out.values()].forEach((entry, order) => st.put({ order, entry })); }
          };
          await idbTx(tx);
          return found;
        };
        try {
          const entries = sortOb(await idbReq(db.transaction('outbox', 'readonly').objectStore('outbox').getAll()).catch(() => []));
          const apiBase = sb ? `${sb}/api/v1` : `${origin}${base}/api`;
          const sq = !sb && sid !== 'default' ? `?store_id=${encodeURIComponent(sid)}` : '';
          const byId = new Map(entries.map((e) => [String(e['clientOpId']), e]));
          const depsReady = (e: Record<string, unknown>): boolean => (Array.isArray(e['dependsOn']) ? e['dependsOn'].filter(isS) : []).every((d) => { const dep = byId.get(d); return !dep || dep['status'] === 'acked'; });
          for (const e of entries) {
            if (myP !== pEp || exp) break;
            if (e['storeId'] !== sid || e['door'] !== 'two-way' || e['action'] != null || (Array.isArray(e['blobRefs']) && e['blobRefs'].length)) continue;
            const st = e['status'], opId = String(e['clientOpId']);
            if ((st !== 'queued' && st !== 'inflight') || !depsReady(e) || !/^[\w.:-]{1,128}$/.test(opId) || opId === '.' || opId === '..') continue;
            if (e['needsProbe'] === true || st === 'inflight' || (isQ(e['attempts']) && e['attempts'] > 0)) {
              let pr: Response;
              try { pr = await fx(new Request(`${apiBase}/ops/${encodeURIComponent(opId)}${sq}`, { credentials: 'same-origin', cache: 'no-store' })); }
              catch { break; }
              if (pr.status === 401) { drop(pr); await purgeAllSw(true); break; }
              if (pr.status === 200) {
                const rawPd: unknown = await pr.json().catch(() => null);
                const pd = sb && isO(rawPd) && isO(rawPd['record']) ? rawPd['record'] : rawPd;
                const ps0 = isO(pd) && isS(pd['status']) ? pd['status'] : 'unknown';
                if (ps0 === 'committed') { e['status'] = 'acked'; e['needsProbe'] = false; if (isO(pd) && isQ(pd['seq'])) e['ackSeq'] = pd['seq']; deduped += 1; }
                else if (ps0 === 'pending') { e['status'] = 'queued'; e['needsProbe'] = true; }
                else if (ps0 === 'rejected') { e['status'] = 'failed'; e['needsProbe'] = false; }
                else e['status'] = 'unknown';
                await persistOne(e); continue;
              }
              if (pr.status !== 404) { drop(pr); break; }
              drop(pr);
            }
            e['status'] = 'inflight'; e['attempts'] = isQ(e['attempts']) ? e['attempts'] + 1 : 1; e['needsProbe'] = true; e['lastAttemptAt'] = Date.now();
            if (!(await persistOne(e))) continue;
            let cr: Response;
            try {
              cr = await fx(new Request(`${apiBase}/commit${sq}`, {
                method: 'POST', credentials: 'same-origin', cache: 'no-store',
                headers: { 'content-type': 'application/json' },
                body: JSON.stringify({ client_op_id: opId, preconditions: (Array.isArray(e['preconditions']) ? e['preconditions'] : []).map(encOp), ops: (Array.isArray(e['ops']) ? e['ops'] : []).map(encOp) }),
              }));
            } catch { e['status'] = 'queued'; await persistOne(e); break; }
            if (cr.status === 401) { drop(cr); e['status'] = 'queued'; await persistOne(e); await purgeAllSw(true); break; }
            const cd: unknown = await cr.json().catch(() => null);
            if (cr.status !== 202 && cr.ok && isO(cd) && isQ(cd['head_seq'])) { e['status'] = 'acked'; e['ackSeq'] = cd['head_seq']; e['needsProbe'] = false; flushed += 1; await persistOne(e); }
            else if (cr.status === 409) { e['status'] = 'conflict'; e['needsProbe'] = false; await persistOne(e); }
            else if (cr.status === 404 && !sb) { e['status'] = 'queued'; e['needsProbe'] = false; await persistOne(e); break; }
            else if (cr.status >= 400 && cr.status < 500 && cr.status !== 408 && cr.status !== 429) { e['status'] = 'failed'; e['needsProbe'] = false; await persistOne(e); }
            else { e['status'] = 'queued'; await persistOne(e); break; }
          }
          const latest = myP === pEp && !exp ? sortOb(await idbReq(db.transaction('outbox', 'readonly').objectStore('outbox').getAll()).catch(() => [])) : [];
          const remaining = latest.filter((e) => e['storeId'] === sid && (e['status'] === 'queued' || e['status'] === 'inflight')).length;
          return { ok: true, flushed, deduped, remaining };
        } catch { return { ok: false, flushed, deduped, remaining: 0 }; } finally { safe(() => db.close()); }
      };
      if (locksM?.request) {
        const lk = `imp-ui-v2:lock:${encodeURIComponent(iid)}:${encodeURIComponent(ph)}:${encodeURIComponent(sid)}:ob`;
        return locksM.request(lk, { mode: 'exclusive', ifAvailable: true }, (held) => held ? runFlush() : Promise.resolve({ ok: true, flushed: 0, deduped: 0, remaining: 0 }));
      }
      return runFlush();
    },
    async handlePeriodicSync(tag) {
      if (tag !== SW_DELTA_PERIODIC_TAG || exp) return false;
      await loadPushCtx();
      const clients = listClients ? await listClients().catch(() => []) : [];
      const hasVisible = clients.some((c) => c.visibilityState === 'visible' && (!c.url || validateNotificationDeepLink(c.url, origin, base) !== null));
      const dr = await fetchAndStageDelta(pushPh, pushSid || 'default', { hasVisible, applyDeltaBadge: true });
      if (dr.auth401) { await purgeAllSw(true); return false; }
      return dr.ok;
    },
    authExpired: () => purgeAllSw(true, false),
    clearCaches: () => clr(false),
    purgeAuth: () => purgeAllSw(false),
  };
}
const ask = (sw: ServiceWorker | null | undefined, m: SwClientMsg, ms = 5_000): Promise<Record<string, unknown> | null> => new Promise((ok) => {
  if (!sw) return ok(null);
  const mc = new MessageChannel(), p = mc.port1, fin = (v: unknown): void => { clearTimeout(t); p.onmessage = null; p.close(); ok(isO(v) ? v : null); }, t = setTimeout(fin, ms);
  p.onmessage = (e) => fin(e.data); post(sw, m, [mc.port2]) || (mc.port2.close(), fin(0));
});
const PA: SwClientMsg = { type: 'PURGE_AUTH' };
export async function purgeServiceWorkerCaches(o: PurgeSwOptions = {}): Promise<void> {
  const { serviceWorker: swc = g.navigator?.serviceWorker, caches: cs = g.caches, scope, instanceId, unregister } = o, idb = o.indexedDB !== undefined ? o.indexedDB : (safe(() => g.indexedDB) || null), sc = scope && g.location?.origin && new URL(scope, g.location.origin).href;
  let t: ReturnType<typeof setTimeout> | undefined;
  const swP = Promise.all([ask(swc?.controller, PA, 80), swc?.getRegistrations?.().then((rs) => Promise.all(rs.map(async (r) => (!sc || r.scope === sc) && (r.active && r.active !== swc.controller && await ask(r.active, PA, 70), unregister && await r.unregister().catch(noop)))), noop)]).then(() => !idb ? undefined : instanceId !== undefined ? delSwIdb(idb, swCtxDbName(instanceCachePrefix(instanceId).slice(10, -1)), 30) : idb.databases?.().then((ds) => Promise.all(ds.filter((d) => d.name?.startsWith('imp-sw-ctx-v2:')).map((d) => delSwIdb(idb, d.name!, 30))), noop));
  await Promise.race([Promise.all([cs && wipe(cs, instanceId).catch(noop), swP]), new Promise((r) => { t = setTimeout(r, 90); })]).finally(() => clearTimeout(t));
}
export async function registerServiceWorker(o: RegisterSwOptions = {}): Promise<SwHandle> {
  const { serviceWorker: swc = g.navigator?.serviceWorker, caches: cs = g.caches, signal: sig, instanceId, scope, uiVersion: uv } = o;
  let io = o.immutableOnly, hr0 = !!o.hotReload, as0 = (o.authScope ?? '').trim();
  const blockedHr = hr0 && !o.allowHotReload, mode: SwMode = blockedHr ? 'hot-reload' : io ? (hr0 ? 'hot-reload' : 'immutable-only') : 'full';
  const purge = (unregister?: boolean): Promise<void> => purgeServiceWorkerCaches({ ...o, serviceWorker: swc ?? null, caches: cs ?? null, ...(unregister ? { unregister } : {}) });
  const stub = (supported: boolean, m: SwMode = 'disabled', dispose = noop): SwHandle => ({ supported, mode: m, precache: async () => false, setMode: async () => false, setPushContext: async () => false, drainStagedDeltas: async () => null, getRegistration: () => null, activate: async () => false, authExpired: async () => {}, releaseClient: noop, purgeAuth: purge, dispose });
  if (!swc || sig?.aborted || isNativeZoneAOrigin(o.origin ?? g.location?.origin) || blockedHr) {
    if (blockedHr && swc && !sig?.aborted && !isNativeZoneAOrigin(o.origin ?? g.location?.origin)) {
      const pfx = instanceCachePrefix(instanceId), hasC = !!swc.controller || !!(cs && (await cs.keys().catch(() => [])).some((k) => k.startsWith(pfx) || k.startsWith(LEGACY_SW_CACHE_PREFIX)));
      if (hasC) { swc.controller && await ask(swc.controller, { type: 'SET_MODE', hotReload: true, immutableOnly: true }, 150); await purge(true).catch(noop); }
    }
    return stub(false, blockedHr ? 'hot-reload' : 'disabled');
  }
  let reg: ServiceWorkerRegistration | null = null, pv: string | null = null, dead = false, cb = false;
  const onMsg = (e: Event): void => {
    const d = (e as MessageEvent).data, t = isO(d) && d['type'], v = isO(d) && d['uiVersion'];
    if (!isO(d)) return;
    if (t === 'UPDATE_READY' && isS(v)) o.onUpdateReady?.(v);
    else if (t === 'VERSION_MISS' && isS(v) && isS(d['url'])) o.onVersionMiss?.({ uiVersion: v, url: d['url'], activeVersion: isS(d['activeVersion']) ? d['activeVersion'] : null, stagedVersion: isS(d['stagedVersion']) ? d['stagedVersion'] : null });
    else if (t === 'AUTH_PURGED') o.onAuthPurged?.();
    else if (t === 'PUSH_DEEP_LINK' && isS(d['url'])) { const rt = parseRoute(d['route']); o.onDeepLink?.({ url: d['url'], ...(rt ? { route: rt } : {}) }); }
    else if (t === 'STAGED_DELTA_READY' && isS(d['storeId']) && isQ(d['headSeq'])) o.onStagedDeltaReady?.({ storeId: d['storeId'], headSeq: d['headSeq'] });
    else if (t === 'PUSH_SUB_CHANGED') o.onPushSubChanged?.();
  };
  const pinSw = (w: ServiceWorker | null | undefined, v: string): unknown => post(w, { type: 'PIN_CLIENT', uiVersion: v });
  const onCtrl = (): void => { pv && pinSw(swc.controller, pv); }, releaseClient = (): void => { pv = null; post(swc.controller ?? reg?.active, { type: 'RELEASE_CLIENT' }); };
  const on = (k: 'addEventListener' | 'removeEventListener'): void => { swc[k]('message', onMsg); g[k]?.('pagehide', releaseClient); };
  const dispose = (): void => { pv = null; dead || (dead = true, on('removeEventListener'), cb && swc.removeEventListener('controllerchange', onCtrl), sig?.removeEventListener('abort', dispose)); };
  on('addEventListener');
  try { reg = await swc.register(o.scriptUrl ?? '/sw.js', { scope: scope ?? '/', type: 'module', updateViaCache: 'none' }); } catch (e) { dispose(); throw e; }
  if (dead || sig?.aborted) return dispose(), stub(true, mode, dispose);
  cb = true; swc.addEventListener('controllerchange', onCtrl); sig?.addEventListener('abort', dispose, { once: true });
  const ar = reg, cur = () => swc.controller ?? ar.active, sw = async (): Promise<ServiceWorker | null> => {
    const c = cur() ?? ar.waiting ?? ar.installing, ok = () => !c || c.state === 'activated' || c.state === 'redundant';
    c !== cur() && !ok() && await new Promise<void>((r) => { const t = setTimeout(r, 2_000), fn = (): void => { ok() && (clearTimeout(t), c!.removeEventListener('statechange', fn), r()); }; c!.addEventListener('statechange', fn); });
    return cur() ?? c ?? null;
  };
  const send = async (k: string, m: SwClientMsg, ms?: number): Promise<boolean> => ((a) => a?.['type'] === k + '_ACK' && a['ok'] === true)(await ask(await sw(), m, ms));
  const h: SwHandle = {
    supported: true, get mode(): SwMode { return hr0 ? 'hot-reload' : io ? 'immutable-only' : 'full'; }, dispose, releaseClient,
    getRegistration: () => ar,
    setMode: (m) => {
      if (m.immutableOnly !== undefined) io = !!m.immutableOnly;
      if (m.hotReload !== undefined) hr0 = !!m.hotReload;
      if (m.authScope !== undefined) as0 = m.authScope.trim();
      return send('SET_MODE', { type: 'SET_MODE', ...(m.immutableOnly !== undefined ? { immutableOnly: io } : {}), ...(m.hotReload !== undefined ? { hotReload: hr0 } : {}), ...(m.authScope !== undefined ? { authScope: as0 } : {}) });
    },
    setPushContext: (ctx) => send('SET_PUSH_CONTEXT', { type: 'SET_PUSH_CONTEXT', ...ctx }, 1500),
    drainStagedDeltas: async (ph, sid) => {
      const a = await ask(await sw(), { type: 'DRAIN_STAGED_DELTA', ...(ph ? { principalHash: ph } : {}), ...(sid ? { storeId: sid } : {}) }, 1500);
      return a?.['type'] === 'DRAIN_STAGED_DELTA_ACK' && isO(a['delta']) ? a['delta'] : null;
    },
    precache: async (uiVersion, assets, shellUrl, pin) => {
      const old = pv, s = !!pin && !dead && VER_RE.test(uiVersion), noSh = !!io || shellUrl === null || shellUrl === '';
      s && (pv = uiVersion);
      const ok = await send('PRECACHE', { type: 'PRECACHE_VERSION', uiVersion, assets, ...(noSh ? { shellUrl: null } : shellUrl ? { shellUrl } : {}), ...(io !== undefined ? { immutableOnly: !!io } : {}), ...(as0 ? { authScope: as0 } : {}), ...(pin ? { pin: true } : {}) }, 60_000);
      s && !ok && pv === uiVersion && (pv = old); return ok;
    },
    activate: (uiVersion) => (pv = null, send('ACTIVATE', { type: 'ACTIVATE_VERSION', ...(uiVersion ? { uiVersion } : {}) })),
    authExpired: async () => { pv = null; await ask(cur(), { type: 'AUTH_EXPIRED' }, 150); cs && await wipe(cs, instanceId).catch(noop); },
    purgeAuth: (u) => (pv = null, Promise.all([ask(cur(), PA, 80), purge(u)]).then(noop)),
  };
  if (io !== undefined || as0) void h.setMode!({ ...(io !== undefined ? { immutableOnly: !!io } : {}), ...(o.hotReload !== undefined ? { hotReload: !!o.hotReload } : {}), ...(as0 ? { authScope: as0 } : {}) }).catch(noop);
  uv && VER_RE.test(uv) && await (o.assets?.length ? h.precache(uv, o.assets, o.shellUrl, true) : sw().then((w) => !dead && !sig?.aborted && pinSw(w, pv = uv)));
  return h;
}
export interface SwFetchEventLike { readonly request: Request; readonly clientId?: unknown; readonly resultingClientId?: unknown; readonly preloadResponse?: unknown; respondWith(r: Promise<Response>): void; waitUntil?(p: Promise<unknown>): void; }
export function dispatchSwFetch(ctrl: Pick<SwController, 'handleFetch'>, e: SwFetchEventLike): Promise<Response> | null {
  const rq = e.request, pre = rq.mode === 'navigate' && isPre(e.preloadResponse) ? e.preloadResponse : null;
  let r: Promise<Response> | null = null, responded = false;
  try {
    r = ctrl.handleFetch(rq, isS(e.clientId) ? e.clientId : '', isS(e.resultingClientId) ? e.resultingClientId : '', pre);
    if (r) { e.respondWith(r); responded = true; }
    return r;
  } finally {
    if (pre) e.waitUntil?.(settlePre(pre, responded ? r : null));
  }
}
interface SwSelf { readonly location: { readonly origin: string }; readonly caches: CacheStorage; readonly registration?: SwRegistrationLike; readonly clients: { claim(): Promise<void>; get?(id: string): Promise<SwWindowClientLike | undefined>; matchAll(o?: { type?: string; includeUncontrolled?: boolean }): Promise<readonly SwWindowClientLike[]>; openWindow?(url: string): Promise<unknown> }; skipWaiting(): Promise<void>; addEventListener(t: string, fn: (e: Record<string, unknown>) => void): void; }
const s = g as unknown as SwSelf & { window?: unknown; document?: unknown };
if (!s.window && !s.document && typeof s.skipWaiting === 'function' && s.clients && s.caches && s.location) {
  const all = () => s.clients.matchAll({ type: 'window', includeUncontrolled: true }), wait = (e: Record<string, unknown>, p: unknown): void => { p && (e['waitUntil'] as ((x: unknown) => void) | undefined)?.(p); };
  const ctrl = createSwController({ origin: s.location.origin, caches: s.caches, instanceId: uninj('__IMP_INSTANCE_ID__'), basePath: uninj('__IMP_BASE_PATH__'), hotReload: uninj('__IMP_HOT_RELOAD__') === '1', precacheSettleMs: 400, registration: s.registration ?? null, listClientIds: async () => (await all()).map((c) => c.id), listClients: all, openWindow: s.clients.openWindow ? (u) => s.clients.openWindow!(u) : undefined, broadcast: (m) => all().then((a) => a.forEach((c) => post(c, m)), noop), notifyClient: (id, m) => (s.clients.get?.(id) ?? all().then((a) => a.find((c) => c.id === id))).then((c) => post(c, m), noop) });
  s.addEventListener('install', (e) => wait(e, s.skipWaiting()));
  s.addEventListener('activate', (e) => wait(e, Promise.all([s.registration?.navigationPreload?.enable?.().catch(noop), s.clients.claim().then(() => ctrl.sweep())])));
  s.addEventListener('fetch', (e) => { dispatchSwFetch(ctrl, e as unknown as SwFetchEventLike); });
  s.addEventListener('push', (e) => wait(e, ctrl.handlePush(e['data'])));
  s.addEventListener('notificationclick', (e) => wait(e, isO(e['notification']) ? ctrl.handleNotificationClick(e['notification'] as unknown as SwNotificationLike) : undefined));
  s.addEventListener('pushsubscriptionchange', (e) => wait(e, ctrl.handlePushSubscriptionChange({ oldSubscription: isO(e['oldSubscription']) ? e['oldSubscription'] as unknown as SwPushSubscriptionLike : null, newSubscription: isO(e['newSubscription']) ? e['newSubscription'] as unknown as SwPushSubscriptionLike : null })));
  s.addEventListener('sync', (e) => wait(e, isS(e['tag']) ? ctrl.handleSync(e['tag']) : undefined));
  s.addEventListener('periodicsync', (e) => wait(e, isS(e['tag']) ? ctrl.handlePeriodicSync(e['tag']) : undefined));
  s.addEventListener('message', (e) => {
    const d = e['data'], t = isO(d) && d['type'], v = isO(d) && d['uiVersion'], cid = isO(e['source']) && isS(e['source']['id']) ? e['source']['id'] : '';
    const rep = (m: unknown): unknown => post(Array.isArray(e['ports']) && e['ports'][0] || (e['source'] as SwWindowClientLike), m);
    const md = (x: Record<string, unknown>): SwModeInput => ({ ...(typeof x['immutableOnly'] === 'boolean' ? { immutableOnly: x['immutableOnly'] } : {}), ...(typeof x['hotReload'] === 'boolean' ? { hotReload: x['hotReload'] } : {}), ...(isS(x['authScope']) ? { authScope: x['authScope'] } : {}) });
    const wfn = t === 'PURGE_AUTH' ? ctrl.purgeAuth : t === 'AUTH_EXPIRED' ? ctrl.authExpired : t === 'CLEAR_CACHES' ? ctrl.clearCaches : 0;
    isO(d) && wait(e, wfn ? wfn().then((r) => rep({ type: t + '_ACK', ...r }))
      : t === 'SET_MODE' ? ctrl.setMode(md(d)).then((r) => rep({ type: 'SET_MODE_ACK', ...r }))
      : t === 'SET_PUSH_CONTEXT' ? ctrl.setPushContext({ ...(isS(d['principalHash']) ? { principalHash: d['principalHash'] } : {}), ...(isS(d['storeId']) ? { storeId: d['storeId'] } : {}), ...(isS(d['subscriptionId']) ? { subscriptionId: d['subscriptionId'] } : {}), ...(isQ(d['lastSeq']) ? { lastSeq: d['lastSeq'] } : {}), ...(isS(d['vapidPublicKey']) ? { vapidPublicKey: d['vapidPublicKey'] } : {}), ...(isS(d['storeApiBase']) ? { storeApiBase: d['storeApiBase'] } : {}), ...(isS(d['storeUid']) ? { storeUid: d['storeUid'] } : {}), ...(isQ(d['schemaVersion']) ? { schemaVersion: d['schemaVersion'] } : {}), ...(isS(d['revEpoch']) ? { revEpoch: d['revEpoch'] } : {}), ...(isQ(d['aclEpoch']) ? { aclEpoch: d['aclEpoch'] } : {}), ...(isS(d['viewerScope']) ? { viewerScope: d['viewerScope'] } : {}), ...(d['treeQuery'] !== undefined ? { treeQuery: isO(d['treeQuery']) ? d['treeQuery'] : null } : {}) }).then((r) => rep({ type: 'SET_PUSH_CONTEXT_ACK', ...r }))
      : t === 'DRAIN_STAGED_DELTA' ? ctrl.drainStagedDeltas(isS(d['principalHash']) ? d['principalHash'] : undefined, isS(d['storeId']) ? d['storeId'] : undefined).then((delta) => rep({ type: 'DRAIN_STAGED_DELTA_ACK', ok: true, delta }))
      : t === 'PRECACHE_VERSION' && isS(v) && Array.isArray(d['assets']) ? ctrl.precache(v, d['assets'].filter(isS), d['shellUrl'] === null ? null : isS(d['shellUrl']) ? d['shellUrl'] : undefined, d['pin'] === true ? cid : '', md(d)).then(rep)
      : t === 'ACTIVATE_VERSION' ? (cid && ctrl.releaseClient(cid), ctrl.activate(isS(v) ? v : undefined).then(rep))
      : t === 'PIN_CLIENT' && isS(v) ? (cid && ctrl.pinClient(cid, v), 0)
      : t === 'RELEASE_CLIENT' ? (ctrl.releaseClient(cid || (isS(d['clientId']) ? d['clientId'] : '')), ctrl.activeVersion && ctrl.sweep()) : 0);
  });
}
