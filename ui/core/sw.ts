// Opt-in atomic `ui_version` Service Worker, 0-RTT offline shell, zero split-brain ESM, and <=100ms PURGE_AUTH (ui/SPEC.md §4.4).

export type SwClientMsg = { readonly type: 'PRECACHE_VERSION'; readonly uiVersion: string; readonly assets: readonly string[]; readonly shellUrl?: string } | { readonly type: 'ACTIVATE_VERSION'; readonly uiVersion?: string } | { readonly type: 'RELEASE_CLIENT'; readonly clientId?: string } | { readonly type: 'PURGE_AUTH' } | { readonly type: 'CLEAR_CACHES' };
export type SwAckMsg = { readonly type: 'PRECACHE_ACK'; readonly ok: boolean; readonly uiVersion: string; readonly active: boolean; readonly error?: string } | { readonly type: 'ACTIVATE_ACK'; readonly ok: boolean; readonly activeVersion: string | null } | { readonly type: 'PURGE_AUTH_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'CLEAR_CACHES_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'UPDATE_READY'; readonly uiVersion: string } | { readonly type: 'AUTH_PURGED' };
export interface SwControllerOptions { readonly origin: string; readonly caches: CacheStorage; readonly fetch?: typeof fetch; readonly listClientIds?: () => Promise<readonly string[]>; readonly broadcast?: (msg: SwAckMsg) => void; }
export interface SwController {
  readonly activeVersion: string | null; readonly stagedVersion: string | null;
  precache(uiVersion: string, assets: readonly string[], shellUrl?: string): Promise<SwAckMsg>; activate(uiVersion?: string): Promise<SwAckMsg>;
  releaseClient(clientId: string): void; handleFetch(req: Request, clientId?: string, resultingClientId?: string): Promise<Response> | null;
  purgeAuth(): Promise<{ readonly ok: true; readonly deleted: number }>; clearCaches(): Promise<{ readonly ok: true; readonly deleted: number }>; sweep(): Promise<number>;
}
export interface RegisterSwOptions { readonly scriptUrl?: string; readonly scope?: string; readonly uiVersion?: string; readonly assets?: readonly string[]; readonly shellUrl?: string; readonly serviceWorker?: ServiceWorkerContainer | null; readonly caches?: CacheStorage | null; readonly signal?: AbortSignal; readonly onUpdateReady?: (uiVersion: string) => void; readonly onAuthPurged?: () => void; }
export interface SwHandle { readonly supported: boolean; precache(uiVersion: string, assets: readonly string[], shellUrl?: string): Promise<boolean>; activate(uiVersion?: string): Promise<boolean>; purgeAuth(): Promise<void>; dispose(): void; }

export const SW_CACHE_PREFIX = 'imp-sw-v1:';
export const versionCacheName = (v: string): string => `${SW_CACHE_PREFIX}ver:${v}`;
const VER_PFX = `${SW_CACHE_PREFIX}ver:`, IMM = `${SW_CACHE_PREFIX}imm`, META = '/__imp_sw_meta__';
const IMM_RE = /^\/assets\/[0-9a-f]{16}\//, VER_RE = /^[A-Za-z0-9._-]{1,96}$/;
const DENY_RE = /^\/(?:api(?:\/|$)|auth(?:\/|$)|widget_frame(?:\/|$)|healthz$|readyz$|sw\.js$|manifest\.(?:webmanifest|json)$)/;
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);
const isS = (v: unknown): v is string => typeof v === 'string';
const okRes = (r: Response): boolean => r.status === 200 && !r.redirected && (r.type === 'basic' || r.type === 'default')
  && !r.headers.has('set-cookie') && !r.headers.get('vary')?.includes('*')
  && !/(?:^|,|\s)(?:no-store|private)(?:$|=|,|\s)/i.test(r.headers.get('cache-control') ?? '');
const wipeAll = async (cs: CacheStorage): Promise<number> =>
  (await Promise.all((await cs.keys()).filter((k) => k.startsWith(SW_CACHE_PREFIX)).map((k) => cs.delete(k).catch(() => false)))).filter(Boolean).length;

export function createSwController(o: SwControllerOptions): SwController {
  const { origin, caches: cs } = o, fx = o.fetch ?? globalThis.fetch.bind(globalThis), metaUrl = `${origin}${META}`;
  const pins = new Map<string, string>(), shells = new Map<string, string>(), ready = new Set<string>();
  let active: string | null = null, staged: string | null = null, boot: Promise<void> | null = null, ep = 0;

  const init = (): Promise<void> => boot ??= (async () => {
    const my = ep; let best = -1;
    for (const k of await cs.keys()) if (k.startsWith(VER_PFX)) {
      const m = await (await cs.open(k)).match(metaUrl), d: unknown = m ? await m.json().catch(() => null) : null;
      if (my !== ep) return;
      if (isO(d) && isS(d['v']) && k === versionCacheName(d['v'])) { const ts = typeof d['t'] === 'number' ? d['t'] : 0; ready.add(d['v']); if (ts >= best) { best = ts; active = d['v']; } if (isS(d['shell'])) shells.set(d['v'], d['shell']); }
      else await cs.delete(k);
    }
  })();
  const prunePins = async (): Promise<void> => {
    if (o.listClientIds && pins.size) try { const live = new Set(await o.listClientIds()); for (const id of [...pins.keys()]) if (!live.has(id)) pins.delete(id); } catch { /* ignore */ }
  };
  const sweep = async (): Promise<number> => {
    const my = ep; await init(); await prunePins(); if (my !== ep) return 0;
    const keep = new Set([IMM, ...[active, staged, ...pins.values()].filter(isS).map(versionCacheName)]);
    let n = 0;
    for (const k of await cs.keys()) if (k.startsWith(SW_CACHE_PREFIX) && !keep.has(k)) {
      if (k.startsWith(VER_PFX)) { const v = k.slice(VER_PFX.length); ready.delete(v); shells.delete(v); }
      if (await cs.delete(k).catch(() => false)) n++;
    }
    return n;
  };
  const norm = (raw: string): string | null => { try { const u = new URL(raw, origin); return u.origin === origin && !DENY_RE.test(u.pathname) && u.pathname !== META ? u.href : null; } catch { return null; } };

  return {
    get activeVersion() { return active; }, get stagedVersion() { return staged; },
    releaseClient: (id) => { pins.delete(id); }, sweep,
    async precache(uiVersion, assets, shellUrl = '/') {
      if (!VER_RE.test(uiVersion)) return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: 'Invalid ui_version' };
      const my = ep, name = versionCacheName(uiVersion);
      await init();
      if (my !== ep) return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: 'Purged' };
      const shell = norm(shellUrl), urls = new Set<string>(shell ? [shell] : []);
      for (const a of assets) { const u = norm(a); if (!u) return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: `Denied: ${a}` }; urls.add(u); }
      if (!urls.size) return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: 'Empty manifest' };
      if (ready.has(uiVersion) && await cs.has(name)) {
        if (my !== ep) return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: 'Purged' };
        const c = await cs.open(name), hits = await Promise.all([...urls].map((u) => c.match(u)));
        if (my !== ep) return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: 'Purged' };
        if (hits.every(Boolean)) {
          await prunePins(); if (my !== ep) return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: 'Purged' };
          if (!active || active === uiVersion || ![...pins.values()].some((v) => v !== uiVersion)) { active = uiVersion; if (staged === uiVersion) staged = null; }
          else if (staged !== uiVersion) { staged = uiVersion; o.broadcast?.({ type: 'UPDATE_READY', uiVersion }); }
          return { type: 'PRECACHE_ACK', ok: true, uiVersion, active: active === uiVersion };
        }
      }
      let wrote = false;
      try {
        const pairs = await Promise.all([...urls].map(async (u) => {
          const r = await fx(new Request(u, { credentials: 'same-origin', cache: 'reload' }));
          if (!okRes(r)) throw new Error(`Bad asset ${u} (${r.status})`);
          return [u, r.clone()] as const;
        }));
        if (my !== ep) return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: 'Purged' };
        wrote = true; await cs.delete(name); const c = await cs.open(name);
        for (const [u, r] of pairs) await c.put(u, r);
        await c.put(metaUrl, new Response(JSON.stringify({ v: uiVersion, shell, t: Date.now() }), { headers: { 'content-type': 'application/json' } }));
        await prunePins();
        if (my !== ep) { await cs.delete(name).catch(() => false); return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: 'Purged' }; }
        ready.add(uiVersion); if (shell) shells.set(uiVersion, shell);
        if (!active || active === uiVersion || ![...pins.values()].some((v) => v !== uiVersion)) { active = uiVersion; if (staged === uiVersion) staged = null; }
        else { staged = uiVersion; o.broadcast?.({ type: 'UPDATE_READY', uiVersion }); }
        await sweep();
        return { type: 'PRECACHE_ACK', ok: true, uiVersion, active: active === uiVersion };
      } catch (e) {
        if (wrote) { ready.delete(uiVersion); shells.delete(uiVersion); if (active === uiVersion) active = null; if (staged === uiVersion) staged = null; await cs.delete(name).catch(() => false); }
        return { type: 'PRECACHE_ACK', ok: false, uiVersion, active: false, error: e instanceof Error ? e.message : 'Precache failed' };
      }
    },
    async activate(uiVersion) {
      await init(); const next = uiVersion ?? staged;
      if (!next || !ready.has(next)) return { type: 'ACTIVATE_ACK', ok: false, activeVersion: active };
      active = next; if (staged === next) staged = null; await sweep();
      return { type: 'ACTIVATE_ACK', ok: true, activeVersion: active };
    },
    handleFetch(req, clientId = '', resultingClientId = '') {
      let u: URL; try { u = new URL(req.url); } catch { return null; }
      if (req.method !== 'GET' || u.origin !== origin || DENY_RE.test(u.pathname) || u.pathname === META || req.headers.has('authorization') || req.headers.has('range')) return null;
      return (async (): Promise<Response> => {
        await init();
        if (req.mode === 'navigate') {
          if (staged && ready.has(staged)) { active = staged; staged = null; void sweep(); }
          const v = active && ready.has(active) ? active : null;
          if (v && resultingClientId) pins.set(resultingClientId, v);
          try { const r = await fx(req); if (r.ok && (r.headers.get('content-type') ?? '').includes('text/html')) return r; } catch { /* offline */ }
          if (v) { const c = await cs.open(versionCacheName(v)), sh = shells.get(v), hit = (await c.match(u.href)) ?? (sh ? await c.match(sh) : undefined); if (hit) return hit.clone(); }
          return fx(req);
        }
        if (clientId && !pins.has(clientId) && active && ready.has(active)) pins.set(clientId, active);
        const v = (clientId ? pins.get(clientId) : undefined) ?? active;
        if (v && ready.has(v)) { const hit = await (await cs.open(versionCacheName(v))).match(u.href); if (hit) return hit.clone(); }
        if (IMM_RE.test(u.pathname)) {
          const c = await cs.open(IMM), hit = await c.match(u.href); if (hit) return hit.clone();
          const my = ep, r = await fx(req); if (my === ep && okRes(r)) await c.put(u.href, r.clone()).catch(() => {}); return r;
        }
        return fx(req);
      })();
    },
    async purgeAuth() {
      ep++; active = staged = null; pins.clear(); shells.clear(); ready.clear(); boot = Promise.resolve();
      const deleted = await wipeAll(cs); o.broadcast?.({ type: 'AUTH_PURGED' });
      return { ok: true as const, deleted };
    },
    async clearCaches() {
      ep++; active = staged = null; pins.clear(); shells.clear(); ready.clear(); boot = Promise.resolve();
      const deleted = await wipeAll(cs);
      return { ok: true as const, deleted };
    },
  };
}

const askSw = (sw: ServiceWorker | null | undefined, msg: SwClientMsg, ms = 5_000): Promise<SwAckMsg | null> => new Promise((ok) => {
  if (!sw) { ok(null); return; }
  const mc = new MessageChannel(), t = setTimeout(() => { mc.port1.close(); ok(null); }, ms);
  mc.port1.onmessage = (e) => { clearTimeout(t); mc.port1.close(); ok(isO(e.data) ? e.data as unknown as SwAckMsg : null); };
  try { sw.postMessage(msg, [mc.port2]); } catch { clearTimeout(t); mc.port1.close(); ok(null); }
});

// Bounds caller wait to the <=100ms purge SLA while in-flight CacheStorage.delete + SW PURGE_AUTH complete.
export async function purgeServiceWorkerCaches(o: { readonly serviceWorker?: ServiceWorkerContainer | null; readonly caches?: CacheStorage | null } = {}): Promise<void> {
  const swc = o.serviceWorker === undefined ? globalThis.navigator?.serviceWorker ?? null : o.serviceWorker;
  const cs = o.caches === undefined ? globalThis.caches ?? null : o.caches;
  await Promise.race([Promise.all([cs ? wipeAll(cs).catch(() => 0) : 0, askSw(swc?.controller, { type: 'PURGE_AUTH' }, 80)]), new Promise<void>((r) => setTimeout(r, 90))]);
}

export async function registerServiceWorker(o: RegisterSwOptions = {}): Promise<SwHandle> {
  const swc = o.serviceWorker === undefined ? globalThis.navigator?.serviceWorker ?? null : o.serviceWorker;
  const cs = o.caches === undefined ? globalThis.caches ?? null : o.caches;
  if (!swc || o.signal?.aborted) return { supported: false, precache: async () => false, activate: async () => false, purgeAuth: () => purgeServiceWorkerCaches({ serviceWorker: swc, caches: cs }), dispose: () => {} };
  const onMsg = (e: MessageEvent): void => {
    if (isO(e.data) && e.data['type'] === 'UPDATE_READY' && isS(e.data['uiVersion'])) o.onUpdateReady?.(e.data['uiVersion']);
    else if (isO(e.data) && e.data['type'] === 'AUTH_PURGED') o.onAuthPurged?.();
  };
  swc.addEventListener('message', onMsg);
  const dispose = (): void => { swc.removeEventListener('message', onMsg); o.signal?.removeEventListener('abort', dispose); };
  let reg: ServiceWorkerRegistration;
  try { reg = await swc.register(o.scriptUrl ?? '/sw.js', { scope: o.scope ?? '/', type: 'module', updateViaCache: 'none' }); }
  catch (e) { dispose(); throw e; }
  if (o.signal?.aborted) { dispose(); return { supported: true, precache: async () => false, activate: async () => false, purgeAuth: () => purgeServiceWorkerCaches({ serviceWorker: swc, caches: cs }), dispose }; }
  const readySw = async (): Promise<ServiceWorker | null> => {
    const cur = swc.controller ?? reg.active; if (cur) return cur;
    const cand = reg.waiting ?? reg.installing; if (!cand) return null;
    if (cand.state === 'activated') return cand;
    await new Promise<void>((ok) => {
      const t = setTimeout(ok, 2_000), fn = (): void => { if (cand.state === 'activated' || cand.state === 'redundant') { clearTimeout(t); cand.removeEventListener('statechange', fn); ok(); } };
      cand.addEventListener('statechange', fn);
    });
    return swc.controller ?? reg.active ?? cand;
  };
  o.signal?.addEventListener('abort', dispose, { once: true });
  const h: SwHandle = {
    supported: true, dispose,
    precache: async (uiVersion, assets, shellUrl) => { const a = await askSw(await readySw(), shellUrl ? { type: 'PRECACHE_VERSION', uiVersion, assets, shellUrl } : { type: 'PRECACHE_VERSION', uiVersion, assets }); return !!a && a.type === 'PRECACHE_ACK' && a.ok; },
    activate: async (uiVersion) => { const s = await readySw(); const a = await askSw(s, uiVersion ? { type: 'ACTIVATE_VERSION', uiVersion } : { type: 'ACTIVATE_VERSION' }); return !!a && a.type === 'ACTIVATE_ACK' && a.ok; },
    purgeAuth: () => Promise.all([askSw(swc.controller ?? reg.active, { type: 'PURGE_AUTH' }, 80), purgeServiceWorkerCaches({ serviceWorker: swc, caches: cs })]).then(() => {}),
  };
  if (o.uiVersion && o.assets?.length) await h.precache(o.uiVersion, o.assets, o.shellUrl);
  return h;
}

interface SwSelf {
  readonly location: { readonly origin: string }; readonly caches: CacheStorage;
  readonly clients: { claim(): Promise<void>; matchAll(o?: { type?: string; includeUncontrolled?: boolean }): Promise<readonly { id: string; postMessage(m: unknown): void }[]> };
  skipWaiting(): Promise<void>; addEventListener(t: string, fn: (e: Record<string, unknown>) => void): void;
}
const g = globalThis as unknown as Partial<SwSelf> & { window?: unknown; document?: unknown };
if (!g.window && !g.document && typeof g.skipWaiting === 'function' && g.clients && g.caches && g.location) {
  const s = g as SwSelf, all = () => s.clients.matchAll({ type: 'window', includeUncontrolled: true });
  const ctrl = createSwController({ origin: s.location.origin, caches: s.caches, listClientIds: async () => (await all()).map((c) => c.id), broadcast: (m) => { void all().then((cs) => cs.forEach((c) => c.postMessage(m))); } });
  s.addEventListener('install', (e) => (e['waitUntil'] as (p: Promise<unknown>) => void)(s.skipWaiting()));
  s.addEventListener('activate', (e) => (e['waitUntil'] as (p: Promise<unknown>) => void)(s.clients.claim().then(() => ctrl.sweep())));
  s.addEventListener('fetch', (e) => { const r = ctrl.handleFetch(e['request'] as Request, isS(e['clientId']) ? e['clientId'] : '', isS(e['resultingClientId']) ? e['resultingClientId'] : ''); if (r) (e['respondWith'] as (p: Promise<Response>) => void)(r); });
  s.addEventListener('message', (e) => {
    const d = e['data']; if (!isO(d) || !isS(d['type'])) return;
    const reply = (m: SwAckMsg): void => { const p = Array.isArray(e['ports']) ? e['ports'][0] as MessagePort | undefined : undefined; p ? p.postMessage(m) : (e['source'] as { postMessage?(x: unknown): void } | null)?.postMessage?.(m); };
    const t = d['type'] === 'PURGE_AUTH' ? ctrl.purgeAuth().then((r) => reply({ type: 'PURGE_AUTH_ACK', ...r }))
      : d['type'] === 'CLEAR_CACHES' ? ctrl.clearCaches().then((r) => reply({ type: 'CLEAR_CACHES_ACK', ...r }))
      : d['type'] === 'PRECACHE_VERSION' && isS(d['uiVersion']) && Array.isArray(d['assets']) ? ctrl.precache(d['uiVersion'], d['assets'].filter(isS), isS(d['shellUrl']) ? d['shellUrl'] : undefined).then(reply)
      : d['type'] === 'ACTIVATE_VERSION' ? (() => { const cid = isO(e['source']) && isS(e['source']['id']) ? e['source']['id'] : ''; if (cid) ctrl.releaseClient(cid); return ctrl.activate(isS(d['uiVersion']) ? d['uiVersion'] : undefined).then(reply); })()
      : d['type'] === 'RELEASE_CLIENT' ? Promise.resolve(ctrl.releaseClient(isS(d['clientId']) ? d['clientId'] : (isO(e['source']) && isS(e['source']['id']) ? e['source']['id'] : ''))) : null;
    if (t && typeof e['waitUntil'] === 'function') (e['waitUntil'] as (p: Promise<unknown>) => void)(t);
  });
}
