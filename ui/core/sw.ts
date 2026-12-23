// Atomic `ui_version`-pinned Service Worker, 0-RTT offline shell, zero split-brain ESM, and <=100ms PURGE_AUTH (specs/offline.md §4.1).
export type SwClientMsg = { readonly type: 'PRECACHE_VERSION'; readonly uiVersion: string; readonly assets: readonly string[]; readonly shellUrl?: string; readonly pin?: boolean } | { readonly type: 'ACTIVATE_VERSION'; readonly uiVersion?: string } | { readonly type: 'RELEASE_CLIENT'; readonly clientId?: string } | { readonly type: 'AUTH_EXPIRED' } | { readonly type: 'PURGE_AUTH' } | { readonly type: 'CLEAR_CACHES' };
export type SwAckMsg = { readonly type: 'PRECACHE_ACK'; readonly ok: boolean; readonly uiVersion: string; readonly active: boolean; readonly error?: string } | { readonly type: 'ACTIVATE_ACK'; readonly ok: boolean; readonly activeVersion: string | null } | { readonly type: 'AUTH_EXPIRED_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'PURGE_AUTH_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'CLEAR_CACHES_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'UPDATE_READY'; readonly uiVersion: string } | { readonly type: 'AUTH_PURGED' };
export interface SwControllerOptions { readonly origin: string; readonly caches: CacheStorage; readonly instanceId?: string; readonly basePath?: string; readonly fetch?: typeof fetch; readonly listClientIds?: () => Promise<readonly string[]>; readonly broadcast?: (msg: SwAckMsg) => void; }
export interface SwController {
  readonly activeVersion: string | null; readonly stagedVersion: string | null; readonly instanceId: string;
  precache(uiVersion: string, assets: readonly string[], shellUrl?: string, pinClientId?: string): Promise<SwAckMsg>; activate(uiVersion?: string): Promise<SwAckMsg>;
  releaseClient(clientId: string): void; handleFetch(req: Request, clientId?: string, resultingClientId?: string): Promise<Response> | null;
  authExpired(): Promise<{ readonly ok: true; readonly deleted: number }>; purgeAuth(): Promise<{ readonly ok: true; readonly deleted: number }>; clearCaches(): Promise<{ readonly ok: true; readonly deleted: number }>; sweep(): Promise<number>;
}
export interface RegisterSwOptions { readonly scriptUrl?: string; readonly scope?: string; readonly instanceId?: string; readonly origin?: string; readonly hotReload?: boolean; readonly uiVersion?: string; readonly assets?: readonly string[]; readonly shellUrl?: string; readonly serviceWorker?: ServiceWorkerContainer | null; readonly caches?: CacheStorage | null; readonly signal?: AbortSignal; readonly onUpdateReady?: (uiVersion: string) => void; readonly onAuthPurged?: () => void; }
export interface PurgeSwOptions { readonly instanceId?: string; readonly scope?: string; readonly unregister?: boolean; readonly serviceWorker?: ServiceWorkerContainer | null; readonly caches?: CacheStorage | null; }
export interface SwHandle { readonly supported: boolean; precache(uiVersion: string, assets: readonly string[], shellUrl?: string, pin?: boolean): Promise<boolean>; activate(uiVersion?: string): Promise<boolean>; authExpired(): Promise<void>; releaseClient(): void; purgeAuth(unregister?: boolean): Promise<void>; dispose(): void; }
const INJ_VER = '__IMP_UI_VERSION__', INJ_HASH = '__IMP_ASSET_MANIFEST_HASH__', INJ_INST = '__IMP_INSTANCE_ID__', INJ_BASE = '__IMP_BASE_PATH__';
const uninj = (s: string): string => s.startsWith('__IMP' + '_') && s.endsWith('__') ? '' : s;
export const SW_BUILD_VERSION = uninj(INJ_VER), SW_ASSET_MANIFEST_HASH = uninj(INJ_HASH), SW_CACHE_PREFIX = 'imp-sw-v2:', LEGACY_SW_CACHE_PREFIX = 'imp-sw-v1:';
const INST_RE = /^[A-Za-z0-9._-]{1,64}$/, VER_RE = /^[A-Za-z0-9._-]{1,96}$/, META = '/__imp_sw_meta__', PRECACHE_CONCURRENCY = 6;
const normInst = (raw?: string): string => { const s = (raw ?? '').trim(); return INST_RE.test(s) ? s : 'default'; };
const normBase = (raw?: string): string => { const s = (raw ?? '').trim().replace(/\/+$/, ''); return !s ? '' : s.startsWith('/') ? s : `/${s}`; };
export const instanceCachePrefix = (instanceId?: string): string => `${SW_CACHE_PREFIX}${encodeURIComponent(normInst(instanceId))}:`;
export const versionCacheName = (v: string, instanceId?: string): string => `${instanceCachePrefix(instanceId)}ver:${v}`;
export const isNativeZoneAOrigin = (origin?: string): boolean => origin === 'capacitor://localhost' || origin === 'https://appassets.androidplatform.net';
const PLUGIN_IMM_RE = /^\/plugin-assets\/[A-Za-z0-9._-]+\/[0-9a-f]{16}\//, IMM_RE = /^\/(?:assets\/[0-9a-f]{16}\/|plugin-assets\/[A-Za-z0-9._-]+\/[0-9a-f]{16}\/)/, MANIFEST_RE = /^\/manifest\.webmanifest$/;
const DENY_RE = /^\/(?:api(?:\/|$)|auth(?:\/|$)|widget_frame(?:\/|$)|\.well-known(?:\/|$)|healthz$|readyz$|sw\.js$|manifest\.json$)/;
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v), isS = (v: unknown): v is string => typeof v === 'string';
const okRes = (r: Response, allowPrivate = false): boolean => r.status === 200 && !r.redirected && (r.type === 'basic' || r.type === 'default') && !r.headers.has('set-cookie') && !r.headers.get('vary')?.includes('*') && !(allowPrivate ? /(?:^|,|\s)no-store(?:$|=|,|\s)/i : /(?:^|,|\s)(?:no-store|private)(?:$|=|,|\s)/i).test(r.headers.get('cache-control') ?? '');
const wipePrefix = async (cs: CacheStorage, iid?: string): Promise<number> => {
  const pfx = iid !== undefined ? instanceCachePrefix(iid) : SW_CACHE_PREFIX;
  return (await Promise.all((await cs.keys()).filter((k) => k.startsWith(pfx) || k.startsWith(LEGACY_SW_CACHE_PREFIX)).map((k) => cs.delete(k).catch(() => false)))).filter(Boolean).length;
};
export function createSwController(o: SwControllerOptions): SwController {
  const { origin, caches: cs } = o, iid = normInst(o.instanceId), base = normBase(o.basePath), pfx = instanceCachePrefix(iid), verPfx = `${pfx}ver:`, vName = (v: string): string => `${verPfx}${v}`;
  const fx = o.fetch ?? globalThis.fetch.bind(globalThis), metaUrl = `${origin}${META}`, pins = new Map<string, string>(), shells = new Map<string, string>(), ready = new Set<string>();
  let active: string | null = null, staged: string | null = null, boot: Promise<void> | null = null, ep = 0, expired = false;
  const stripBase = (p: string): string | null => !base ? p : p === base ? '/' : p.startsWith(`${base}/`) ? p.slice(base.length) : null;
  const relOf = (href: string): string | null => { try { const u = new URL(href, origin); return u.origin === origin ? stripBase(u.pathname) : null; } catch { return null; } };
  const putMeta = (c: Cache, v: string, shell: string | null, state: 'active' | 'staged'): Promise<void> => c.put(metaUrl, new Response(JSON.stringify({ v, shell, state, t: Date.now() }), { headers: { 'content-type': 'application/json' } }));
  const norm = (raw: string): string | null => { try { const u = new URL(raw, origin), rel = u.origin === origin ? stripBase(u.pathname) : null; return rel && !DENY_RE.test(rel) && rel !== META ? u.href : null; } catch { return null; } };
  const resetState = (isExp: boolean): void => { ep++; expired = isExp; active = staged = null; pins.clear(); shells.clear(); ready.clear(); boot = Promise.resolve(); };
  const ackNo = (uiVersion: string, error: string): SwAckMsg => ({ type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error });
  const init = (): Promise<void> => boot ??= (async () => {
    const my = ep; let bestA = -1, bestS = -1;
    for (const k of await cs.keys()) if (k.startsWith(verPfx)) {
      const m = await (await cs.open(k)).match(metaUrl), d: unknown = m ? await m.json().catch(() => null) : null;
      if (my !== ep) return;
      const st = isO(d) ? d['state'] : undefined;
      if (isO(d) && isS(d['v']) && k === vName(d['v']) && (st === 'active' || st === 'staged' || st === undefined)) {
        const ts = typeof d['t'] === 'number' ? d['t'] : 0; ready.add(d['v']); if (isS(d['shell'])) shells.set(d['v'], d['shell']);
        if (st === 'staged') { if (ts >= bestS) { bestS = ts; staged = d['v']; } } else if (ts >= bestA) { bestA = ts; active = d['v']; }
      } else await cs.delete(k).catch(() => false);
    }
    if (staged && staged === active) staged = null;
  })();
  const prunePins = async (): Promise<void> => { if (o.listClientIds && pins.size) try { const live = new Set(await o.listClientIds()); for (const id of [...pins.keys()]) if (!live.has(id)) pins.delete(id); } catch { /* ignore */ } };
  const sweep = async (): Promise<number> => {
    const my = ep; await init(); await prunePins(); if (my !== ep) return 0;
    const keep = new Set([active, staged, ...pins.values()].filter(isS).map(vName)); let n = 0;
    for (const k of await cs.keys()) if ((k.startsWith(pfx) && !keep.has(k)) || k.startsWith(LEGACY_SW_CACHE_PREFIX)) {
      if (k.startsWith(verPfx)) { const v = k.slice(verPfx.length); ready.delete(v); shells.delete(v); }
      if (await cs.delete(k).catch(() => false)) n++;
    }
    return n;
  };
  return {
    get activeVersion() { return active; }, get stagedVersion() { return staged; }, instanceId: iid, releaseClient: (id) => { pins.delete(id); }, sweep,
    async precache(uiVersion, assets, shellUrl = `${base}/`, pinClientId = '') {
      if (!VER_RE.test(uiVersion)) return ackNo(uiVersion, 'Invalid ui_version');
      const my = ep, name = vName(uiVersion); await init(); if (my !== ep) return ackNo(uiVersion, 'Purged');
      const shell = norm(shellUrl), urls = new Set<string>(shell ? [shell] : []);
      for (const a of assets) { const u = norm(a); if (!u) return ackNo(uiVersion, `Denied: ${a}`); urls.add(u); }
      if (!urls.size) return ackNo(uiVersion, 'Empty manifest');
      const list = [...urls];
      if (!expired && ready.has(uiVersion) && await cs.has(name)) {
        if (my !== ep) return ackNo(uiVersion, 'Purged');
        const c = await cs.open(name), hits = await Promise.all(list.filter((u) => !MANIFEST_RE.test(relOf(u) ?? '')).map((u) => c.match(u)));
        if (my !== ep) return ackNo(uiVersion, 'Purged');
        if (hits.every(Boolean)) {
          await prunePins(); if (my !== ep) return ackNo(uiVersion, 'Purged');
          if (pinClientId && !pins.has(pinClientId)) pins.set(pinClientId, uiVersion);
          if (!active || active === uiVersion || ![...pins.values()].some((v) => v !== uiVersion)) { if (active !== uiVersion) await putMeta(c, uiVersion, shell, 'active'); active = uiVersion; if (staged === uiVersion) staged = null; }
          else if (staged !== uiVersion) { staged = uiVersion; o.broadcast?.({ type: 'UPDATE_READY', uiVersion }); }
          return { type: 'PRECACHE_ACK', ok: true, uiVersion, active: active === uiVersion };
        }
      }
      let wrote = false;
      try {
        const reuse = !expired && active && active !== uiVersion && ready.has(active) && await cs.has(vName(active)) ? await cs.open(vName(active)) : null;
        const pairs: Array<readonly [string, Response]> = []; let idx = 0, firstErr: unknown = null;
        const worker = async (): Promise<void> => {
          while (!firstErr && my === ep && idx < list.length) {
            const u = list[idx++]!, rel = relOf(u) ?? '';
            try {
              if (reuse && u !== shell && IMM_RE.test(rel)) { const hit = await reuse.match(u); if (hit) { pairs.push([u, hit.clone()]); continue; } }
              const r = await fx(new Request(u, { credentials: 'same-origin', cache: 'reload' }));
              if (!okRes(r, PLUGIN_IMM_RE.test(rel))) { if (MANIFEST_RE.test(rel) && r.status === 200) continue; throw new Error(`Bad asset ${u} (${r.status})`); }
              pairs.push([u, r.clone()]);
            } catch (e) { firstErr ??= e; return; }
          }
        };
        await Promise.all(Array.from({ length: Math.min(PRECACHE_CONCURRENCY, list.length) }, worker));
        if (firstErr) throw firstErr;
        if (my !== ep) return ackNo(uiVersion, 'Purged');
        await prunePins(); if (my !== ep) return ackNo(uiVersion, 'Purged');
        const makeActive = !active || active === uiVersion || ![...pins.values()].some((v) => v !== uiVersion);
        wrote = true; await cs.delete(name); const c = await cs.open(name);
        for (const [u, r] of pairs) { if (my !== ep) break; await c.put(u, r); }
        if (my === ep) await putMeta(c, uiVersion, shell, makeActive ? 'active' : 'staged');
        if (my !== ep) { await cs.delete(name).catch(() => false); return ackNo(uiVersion, 'Purged'); }
        expired = false; ready.add(uiVersion); if (shell) shells.set(uiVersion, shell);
        if (pinClientId && !pins.has(pinClientId)) pins.set(pinClientId, uiVersion);
        if (makeActive) { active = uiVersion; if (staged === uiVersion) staged = null; } else { staged = uiVersion; o.broadcast?.({ type: 'UPDATE_READY', uiVersion }); }
        await sweep();
        return { type: 'PRECACHE_ACK', ok: true, uiVersion, active: active === uiVersion };
      } catch (e) {
        if (wrote) { ready.delete(uiVersion); shells.delete(uiVersion); if (active === uiVersion) active = null; if (staged === uiVersion) staged = null; await cs.delete(name).catch(() => false); }
        return ackNo(uiVersion, e instanceof Error ? e.message : 'Precache failed');
      }
    },
    async activate(uiVersion) {
      const my = ep; await init(); const next = uiVersion ?? staged;
      if (my !== ep || !next || !ready.has(next)) return { type: 'ACTIVATE_ACK', ok: false, activeVersion: active };
      active = next; if (staged === next) staged = null;
      try { const c = await cs.open(vName(next)); if (my === ep) await putMeta(c, next, shells.get(next) ?? null, 'active'); } catch { /* ignore */ }
      await sweep(); return { type: 'ACTIVATE_ACK', ok: true, activeVersion: active };
    },
    handleFetch(req, clientId = '', resultingClientId = '') {
      if (expired || req.method !== 'GET') return null;
      let u: URL; try { u = new URL(req.url); } catch { return null; }
      const rel = u.origin === origin ? stripBase(u.pathname) : null;
      if (!rel || DENY_RE.test(rel) || rel === META || u.searchParams.has('token') || req.headers.has('authorization') || req.headers.has('range')) return null;
      return (async (): Promise<Response> => {
        const my = ep; await init(); if (expired || my !== ep) return fx(req);
        if (req.mode === 'navigate') {
          let promoted = false;
          if (staged && ready.has(staged)) { active = staged; staged = null; promoted = true; }
          const v = active && ready.has(active) ? active : null;
          if (v) {
            const c = await cs.open(vName(v)), sh = shells.get(v);
            if (promoted && my === ep) { await putMeta(c, v, sh ?? null, 'active').catch(() => {}); void sweep().catch(() => {}); }
            const hit = (await c.match(u.href)) ?? (sh ? await c.match(sh) : undefined);
            if (hit && !expired && my === ep) { if (resultingClientId) pins.set(resultingClientId, v); return hit.clone(); }
          }
          return fx(req);
        }
        if (clientId && !pins.has(clientId) && active && ready.has(active)) pins.set(clientId, active);
        const v = (clientId ? pins.get(clientId) : undefined) ?? active;
        if (v && ready.has(v)) { const hit = await (await cs.open(vName(v))).match(u.href); if (hit && !expired && my === ep) return hit.clone(); }
        return fx(req);
      })();
    },
    async authExpired() { resetState(true); return { ok: true as const, deleted: await wipePrefix(cs, iid) }; },
    async purgeAuth() { resetState(false); const deleted = await wipePrefix(cs, iid); o.broadcast?.({ type: 'AUTH_PURGED' }); return { ok: true as const, deleted }; },
    async clearCaches() { resetState(false); return { ok: true as const, deleted: await wipePrefix(cs, iid) }; },
  };
}
const askSw = (sw: ServiceWorker | null | undefined, msg: SwClientMsg, ms = 5_000): Promise<SwAckMsg | null> => new Promise((ok) => {
  if (!sw) { ok(null); return; }
  const mc = new MessageChannel(), t = setTimeout(() => { mc.port1.close(); ok(null); }, ms);
  mc.port1.onmessage = (e) => { clearTimeout(t); mc.port1.close(); ok(isO(e.data) ? e.data as unknown as SwAckMsg : null); };
  try { sw.postMessage(msg, [mc.port2]); } catch { clearTimeout(t); mc.port1.close(); ok(null); }
});
export async function purgeServiceWorkerCaches(o: PurgeSwOptions = {}): Promise<void> {
  const swc = o.serviceWorker === undefined ? globalThis.navigator?.serviceWorker ?? null : o.serviceWorker, cs = o.caches === undefined ? globalThis.caches ?? null : o.caches;
  const scopeHref = o.scope && globalThis.location?.origin ? new URL(o.scope, globalThis.location.origin).href : null;
  const regTask = swc && typeof swc.getRegistrations === 'function' ? swc.getRegistrations().then((regs) => Promise.all(regs.filter((r) => !scopeHref || r.scope === scopeHref).map(async (r) => { if (r.active && r.active !== swc.controller) await askSw(r.active, { type: 'PURGE_AUTH' }, 70); if (o.unregister) await r.unregister().catch(() => false); }))).catch(() => {}) : Promise.resolve();
  await Promise.race([Promise.all([cs ? wipePrefix(cs, o.instanceId).catch(() => 0) : 0, askSw(swc?.controller, { type: 'PURGE_AUTH' }, 80), regTask]), new Promise<void>((r) => setTimeout(r, 90))]);
}
export async function registerServiceWorker(o: RegisterSwOptions = {}): Promise<SwHandle> {
  const swc = o.serviceWorker === undefined ? globalThis.navigator?.serviceWorker ?? null : o.serviceWorker, cs = o.caches === undefined ? globalThis.caches ?? null : o.caches, origin = o.origin ?? globalThis.location?.origin;
  const noopPurge = (unregister?: boolean): Promise<void> => purgeServiceWorkerCaches({ serviceWorker: swc, caches: cs, ...(o.instanceId !== undefined ? { instanceId: o.instanceId } : {}), ...(o.scope !== undefined ? { scope: o.scope } : {}), ...(unregister ? { unregister: true } : {}) });
  const noop = (supported: boolean, dispose: () => void = () => {}): SwHandle => ({ supported, precache: async () => false, activate: async () => false, authExpired: async () => {}, releaseClient: () => {}, purgeAuth: noopPurge, dispose });
  if (!swc || o.signal?.aborted || o.hotReload || isNativeZoneAOrigin(origin)) return noop(false);
  const onMsg = (e: MessageEvent): void => { if (isO(e.data) && e.data['type'] === 'UPDATE_READY' && isS(e.data['uiVersion'])) o.onUpdateReady?.(e.data['uiVersion']); else if (isO(e.data) && e.data['type'] === 'AUTH_PURGED') o.onAuthPurged?.(); };
  let reg: ServiceWorkerRegistration | null = null;
  const releaseClient = (): void => { try { (swc.controller ?? reg?.active)?.postMessage({ type: 'RELEASE_CLIENT' }); } catch { /* ignore */ } };
  swc.addEventListener('message', onMsg); globalThis.addEventListener?.('pagehide', releaseClient);
  const dispose = (): void => { swc.removeEventListener('message', onMsg); globalThis.removeEventListener?.('pagehide', releaseClient); o.signal?.removeEventListener('abort', dispose); };
  try { reg = await swc.register(o.scriptUrl ?? '/sw.js', { scope: o.scope ?? '/', type: 'module', updateViaCache: 'none' }); } catch (e) { dispose(); throw e; }
  if (o.signal?.aborted) { dispose(); return noop(true, dispose); }
  const activeReg = reg, readySw = async (): Promise<ServiceWorker | null> => {
    const cur = swc.controller ?? activeReg.active; if (cur) return cur;
    const cand = activeReg.waiting ?? activeReg.installing; if (!cand || cand.state === 'activated') return cand;
    await new Promise<void>((ok) => { const t = setTimeout(ok, 2_000), fn = (): void => { if (cand.state === 'activated' || cand.state === 'redundant') { clearTimeout(t); cand.removeEventListener('statechange', fn); ok(); } }; cand.addEventListener('statechange', fn); });
    return swc.controller ?? activeReg.active ?? cand;
  };
  o.signal?.addEventListener('abort', dispose, { once: true });
  const h: SwHandle = {
    supported: true, dispose, releaseClient,
    precache: async (uiVersion, assets, shellUrl, pin) => { const a = await askSw(await readySw(), { type: 'PRECACHE_VERSION', uiVersion, assets, ...(shellUrl ? { shellUrl } : {}), ...(pin ? { pin: true } : {}) }, 30_000); return !!a && a.type === 'PRECACHE_ACK' && a.ok; },
    activate: async (uiVersion) => { const a = await askSw(await readySw(), uiVersion ? { type: 'ACTIVATE_VERSION', uiVersion } : { type: 'ACTIVATE_VERSION' }); return !!a && a.type === 'ACTIVATE_ACK' && a.ok; },
    authExpired: async () => { await askSw(swc.controller ?? activeReg.active, { type: 'AUTH_EXPIRED' }, 150); if (cs) await wipePrefix(cs, o.instanceId).catch(() => 0); },
    purgeAuth: (unregister) => Promise.all([askSw(swc.controller ?? activeReg.active, { type: 'PURGE_AUTH' }, 80), noopPurge(unregister)]).then(() => {}),
  };
  if (o.uiVersion && o.assets?.length) await h.precache(o.uiVersion, o.assets, o.shellUrl, true);
  return h;
}
interface SwSelf { readonly location: { readonly origin: string }; readonly caches: CacheStorage; readonly clients: { claim(): Promise<void>; matchAll(o?: { type?: string; includeUncontrolled?: boolean }): Promise<readonly { id: string; postMessage(m: unknown): void }[]> }; skipWaiting(): Promise<void>; addEventListener(t: string, fn: (e: Record<string, unknown>) => void): void; }
const g = globalThis as unknown as Partial<SwSelf> & { window?: unknown; document?: unknown };
if (!g.window && !g.document && typeof g.skipWaiting === 'function' && g.clients && g.caches && g.location) {
  const s = g as SwSelf, all = () => s.clients.matchAll({ type: 'window', includeUncontrolled: true });
  const ctrl = createSwController({ origin: s.location.origin, caches: s.caches, instanceId: uninj(INJ_INST), basePath: uninj(INJ_BASE), listClientIds: async () => (await all()).map((c) => c.id), broadcast: (m) => { void all().then((cs) => cs.forEach((c) => c.postMessage(m))); } });
  s.addEventListener('install', (e) => (e['waitUntil'] as (p: Promise<unknown>) => void)(s.skipWaiting()));
  s.addEventListener('activate', (e) => (e['waitUntil'] as (p: Promise<unknown>) => void)(s.clients.claim().then(() => ctrl.sweep())));
  s.addEventListener('fetch', (e) => { const r = ctrl.handleFetch(e['request'] as Request, isS(e['clientId']) ? e['clientId'] : '', isS(e['resultingClientId']) ? e['resultingClientId'] : ''); if (r) (e['respondWith'] as (p: Promise<Response>) => void)(r); });
  s.addEventListener('message', (e) => {
    const d = e['data']; if (!isO(d) || !isS(d['type'])) return;
    const cid = isO(e['source']) && isS(e['source']['id']) ? e['source']['id'] : '';
    const reply = (m: SwAckMsg): void => { const p = Array.isArray(e['ports']) ? e['ports'][0] as MessagePort | undefined : undefined; p ? p.postMessage(m) : (e['source'] as { postMessage?(x: unknown): void } | null)?.postMessage?.(m); };
    const t = d['type'] === 'PURGE_AUTH' ? ctrl.purgeAuth().then((r) => reply({ type: 'PURGE_AUTH_ACK', ...r }))
      : d['type'] === 'AUTH_EXPIRED' ? ctrl.authExpired().then((r) => reply({ type: 'AUTH_EXPIRED_ACK', ...r }))
      : d['type'] === 'CLEAR_CACHES' ? ctrl.clearCaches().then((r) => reply({ type: 'CLEAR_CACHES_ACK', ...r }))
      : d['type'] === 'PRECACHE_VERSION' && isS(d['uiVersion']) && Array.isArray(d['assets']) ? ctrl.precache(d['uiVersion'], d['assets'].filter(isS), isS(d['shellUrl']) ? d['shellUrl'] : undefined, d['pin'] === true ? cid : '').then(reply)
      : d['type'] === 'ACTIVATE_VERSION' ? (() => { if (cid) ctrl.releaseClient(cid); return ctrl.activate(isS(d['uiVersion']) ? d['uiVersion'] : undefined).then(reply); })()
      : d['type'] === 'RELEASE_CLIENT' ? Promise.resolve(ctrl.releaseClient(isS(d['clientId']) ? d['clientId'] : cid)) : null;
    if (t && typeof e['waitUntil'] === 'function') (e['waitUntil'] as (p: Promise<unknown>) => void)(t);
  });
}
