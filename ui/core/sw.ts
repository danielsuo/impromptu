// Atomic ui_version-pinned Service Worker, <=12 MiB L3 budget, immutable-only/hot-reload fencing, and <=100ms auth/logout purge.
export type SwMode = 'full' | 'immutable-only' | 'hot-reload' | 'disabled';
export interface SwModeInput { readonly immutableOnly?: boolean; readonly hotReload?: boolean; readonly authScope?: string; }
export type SwClientMsg = { readonly type: 'PRECACHE_VERSION'; readonly uiVersion: string; readonly assets: readonly string[]; readonly shellUrl?: string | null; readonly pin?: boolean; readonly immutableOnly?: boolean; readonly authScope?: string } | { readonly type: 'SET_MODE'; readonly immutableOnly?: boolean; readonly hotReload?: boolean; readonly authScope?: string } | { readonly type: 'ACTIVATE_VERSION'; readonly uiVersion?: string } | { readonly type: 'PIN_CLIENT'; readonly uiVersion: string } | { readonly type: 'RELEASE_CLIENT'; readonly clientId?: string } | { readonly type: 'AUTH_EXPIRED' } | { readonly type: 'PURGE_AUTH' } | { readonly type: 'CLEAR_CACHES' };
export interface SwVersionMiss { readonly uiVersion: string; readonly url: string; readonly activeVersion: string | null; readonly stagedVersion: string | null; }
export type SwAckMsg = { readonly type: 'PRECACHE_ACK'; readonly ok: boolean; readonly uiVersion: string; readonly active: boolean; readonly error?: string } | { readonly type: 'SET_MODE_ACK'; readonly ok: boolean; readonly evictedShells: number } | { readonly type: 'ACTIVATE_ACK'; readonly ok: boolean; readonly activeVersion: string | null } | { readonly type: 'AUTH_EXPIRED_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'PURGE_AUTH_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'CLEAR_CACHES_ACK'; readonly ok: boolean; readonly deleted: number } | { readonly type: 'UPDATE_READY'; readonly uiVersion: string } | ({ readonly type: 'VERSION_MISS' } & SwVersionMiss) | { readonly type: 'AUTH_PURGED' };
export type SwPreloadResponse = Promise<Response | undefined>;
export interface SwControllerOptions { readonly origin: string; readonly caches: CacheStorage; readonly instanceId?: string; readonly basePath?: string; readonly maxCacheBytes?: number; readonly immutableOnly?: boolean; readonly hotReload?: boolean; readonly authScope?: string; readonly precachePauseMs?: number; readonly precacheSettleMs?: number; readonly fetch?: typeof fetch; readonly listClientIds?: () => Promise<readonly string[]>; readonly broadcast?: (msg: SwAckMsg) => void; readonly notifyClient?: (clientId: string, msg: SwAckMsg) => void; }
export interface SwController { readonly activeVersion: string | null; readonly stagedVersion: string | null; readonly instanceId: string; readonly cachedBytes: number; readonly maxCacheBytes: number; readonly immutableOnly: boolean; readonly hotReload: boolean; precache(uiVersion: string, assets: readonly string[], shellUrl?: string | null, pinClientId?: string, mode?: SwModeInput): Promise<SwAckMsg>; setMode(mode: SwModeInput): Promise<{ readonly ok: true; readonly evictedShells: number }>; activate(uiVersion?: string): Promise<SwAckMsg>; pinClient(clientId: string, uiVersion: string): void; releaseClient(clientId: string): void; handleFetch(req: Request, clientId?: string, resultingClientId?: string, preloadResponse?: SwPreloadResponse | null): Promise<Response> | null; authExpired(): Promise<{ readonly ok: true; readonly deleted: number }>; purgeAuth(): Promise<{ readonly ok: true; readonly deleted: number }>; clearCaches(): Promise<{ readonly ok: true; readonly deleted: number }>; sweep(): Promise<number>; }
export interface RegisterSwOptions { readonly scriptUrl?: string; readonly scope?: string; readonly instanceId?: string; readonly origin?: string; readonly hotReload?: boolean; readonly allowHotReload?: boolean; readonly immutableOnly?: boolean; readonly authScope?: string; readonly uiVersion?: string; readonly assets?: readonly string[]; readonly shellUrl?: string | null; readonly serviceWorker?: ServiceWorkerContainer | null; readonly caches?: CacheStorage | null; readonly signal?: AbortSignal; readonly onUpdateReady?: (uiVersion: string) => void; readonly onVersionMiss?: (miss: SwVersionMiss) => void; readonly onAuthPurged?: () => void; }
export interface PurgeSwOptions { readonly instanceId?: string; readonly scope?: string; readonly unregister?: boolean; readonly serviceWorker?: ServiceWorkerContainer | null; readonly caches?: CacheStorage | null; }
export interface SwHandle { readonly supported: boolean; readonly mode?: SwMode; precache(uiVersion: string, assets: readonly string[], shellUrl?: string | null, pin?: boolean): Promise<boolean>; setMode?(mode: SwModeInput): Promise<boolean>; activate(uiVersion?: string): Promise<boolean>; authExpired(): Promise<void>; releaseClient(): void; purgeAuth(unregister?: boolean): Promise<void>; dispose(): void; }
const uninj = (s: string): string => s.startsWith('__IMP' + '_') && s.endsWith('__') ? '' : s, noop = (): void => {}, g = globalThis;
export const SW_BUILD_VERSION = uninj('__IMP_UI_VERSION__'), SW_ASSET_MANIFEST_HASH = uninj('__IMP_ASSET_MANIFEST_HASH__'), SW_CACHE_PREFIX = 'imp-sw-v2:', LEGACY_SW_CACHE_PREFIX = 'imp-sw-v1:', SW_MAX_CACHE_BYTES = 12_582_912;
const VER_RE = /^[A-Za-z0-9._-]{1,96}$/, IMM_RE = /^\/(?:assets\/[0-9a-f]{16}|(plugin-assets)\/[A-Za-z0-9._-]+\/([0-9a-f]{16})(?:\/([0-9a-f]{32}))?)\//;
const IMM_EXT_RE = /\.(?:m?js|css|woff2?|ttf|otf|svg|png|webp|avif|gif|jpe?g|ico|wasm)$/i, LOGOUT_RE = /^\/(?:api\/)?auth\/logout$/;
const DENY_RE = /^\/(?:(?:api|auth|widget_frame|\.well-known)(?:\/|$)|(?:healthz|readyz|sw\.js|manifest\.json)$)/;
export const instanceCachePrefix = (id?: string): string => SW_CACHE_PREFIX + (/^[A-Za-z0-9._-]{1,64}$/.test(id = (id ?? '').trim()) ? id : 'default') + ':';
export const versionCacheName = (v: string, id?: string): string => instanceCachePrefix(id) + 'ver:' + v;
export const isNativeZoneAOrigin = (o?: string): boolean => o === 'capacitor://localhost' || o === 'https://appassets.androidplatform.net';
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v), isS = (v: unknown): v is string => typeof v === 'string';
const isPre = (v: unknown): v is SwPreloadResponse => typeof (v as { then?: unknown } | null)?.then === 'function';
const safe = <T>(fn: () => T): T | 0 => { try { return fn(); } catch { return 0; } };
const post = (t: { postMessage?(m: unknown, x?: Transferable[]): void } | null | undefined, m: unknown, x?: Transferable[]): unknown => safe(() => t?.postMessage && (x ? t.postMessage(m, x) : t.postMessage(m), 1));
const drop = (r: unknown): void => { r instanceof Response && !r.bodyUsed && safe(() => r.body?.cancel().catch(noop)); }, eat = (p?: Promise<unknown> | false | 0 | null): void => { p && p.then(drop, noop); };
const okRes = (r: Response, p?: boolean): boolean => r.status === 200 && !r.redirected && (r.type === 'basic' || r.type === 'default') && !r.headers.has('set-cookie') && r.headers.get('x-imp-auth-required') !== '1' && !r.headers.get('vary')?.includes('*') && !RegExp(`(?:^|,|\\s)(?:no-store${p ? '' : '|private'})(?:$|=|,|\\s)`, 'i').test(r.headers.get('cache-control') ?? '');
const badAuth = (r: Response): boolean => r.status === 401 || r.status === 403 || r.type === 'opaqueredirect' || r.headers.get('x-imp-auth-required') === '1' || (r.redirected && /\/auth(?:\/|$|\?)/.test(r.url));
const resB = (r: Response): Promise<number> => r.clone().arrayBuffer().then((b) => b.byteLength, () => 0);
const wipe = async (cs: CacheStorage, id?: string, keep?: Set<string>, fn?: (k: string) => void): Promise<number> => {
  const p = id !== undefined ? instanceCachePrefix(id) : SW_CACHE_PREFIX;
  return (await Promise.all((await cs.keys()).map((k) => ((k.startsWith(p) && !keep?.has(k)) || k.startsWith(LEGACY_SW_CACHE_PREFIX)) && (fn?.(k), cs.delete(k).catch(noop))))).filter(Boolean).length;
};
export function createSwController(o: SwControllerOptions): SwController {
  const { origin, caches: cs, broadcast: bcast, notifyClient: tell, listClientIds: listC } = o, pfx = instanceCachePrefix(o.instanceId), iid = pfx.slice(10, -1), vp = pfx + 'ver:';
  const maxB = Math.max(1, Math.min(SW_MAX_CACHE_BYTES, Math.floor(o.maxCacheBytes ?? SW_MAX_CACHE_BYTES)));
  const rb = (o.basePath ?? '').trim().replace(/\/+$/, ''), base = !rb || rb[0] === '/' ? rb : '/' + rb, fx = o.fetch ?? g.fetch.bind(g), M = '/__imp_sw_meta__', MF = '/manifest.webmanifest', meta = origin + M;
  const pins = new Map<string, string>(), miss = new Map<string, string>(), shs = new Map<string, string>(), rdy = new Map<string, number>(), rd = new Map<string, number>(), vts = new Map<string, number>(), szs = new Map<string, Map<string, number>>(), vbs = new Map<string, number>(), ops = new Set<Promise<unknown>>(), wk = new Set<() => void>();
  let act: string | null = null, stg: string | null = null, boot: Promise<void> | null = null, q: Promise<void> = Promise.resolve(), ep = 0, mt = 0, ps = 0, ls = 0, g0 = 0, exp = false, imm = !!o.immutableOnly, hr = !!o.hotReload, asc = (o.authScope ?? '').trim(), rtv = false, navN = 0, busy = 0;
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
  const putM = (c: Cache, v: string, shell: string | null, state: string, t = mt = Math.max(Date.now(), mt + 1)): Promise<void> => { vts.set(v, t); const m = szs.get(v); return c.put(meta, new Response(JSON.stringify({ v, shell, state, t, b: vbs.get(v) ?? 0, ...(m ? { z: [...m] } : {}), ...(asc ? { a: asc } : {}), ...(rtv && v === act ? { rt: 1 } : {}) }))); };
  const putV = (v: string, my: number, t?: number): Promise<void> => cs.open(vp + v).then((c) => my === ep ? putM(c, v, shs.get(v) ?? null, 'active', t) : undefined).catch(noop);
  const clr = async (e: boolean): Promise<{ readonly ok: true; readonly deleted: number }> => (ep++, ls = 0, exp = e, rtv = false, act = stg = null, [pins, miss, shs, rdy, rd, vts, szs, vbs].forEach((m) => m.clear()), wake(), boot = Promise.resolve(), { ok: true, deleted: await ser(async () => { while (ops.size) await Promise.all([...ops]); return wipe(cs, iid); }) });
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
        s === 'staged' ? t >= bs && (bs = t, stg = v) : t >= ba && (ba = t, act = v, rtv = d.rt === 1);
      } else await cs.delete(k).catch(noop);
    }
    stg === act && (stg = null);
    my === ep && imm && shs.size && await stripShells(my);
    my === ep && await fit(my);
  }))();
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
    await init(); const ns = (m.authScope ?? '').trim();
    if (m.immutableOnly !== undefined) imm = !!m.immutableOnly;
    if (m.hotReload !== undefined) hr = !!m.hotReload;
    if (m.authScope !== undefined && asc && ns !== asc) { const r = await clr(false); asc = ns; return { ok: true, evictedShells: r.deleted }; }
    asc ||= ns; const my = ep;
    return { ok: true, evictedShells: imm && shs.size ? await ser(() => my === ep ? stripShells(my) : Promise.resolve(0)) : 0 };
  };
  const reval = (v: string, sh: string | null, r: Response | void, my: number, isSh: boolean): void => {
    if (!r || exp || my !== ep) return r ? drop(r) : undefined;
    if (badAuth(r)) return drop(r), void clr(false).then(() => bcast?.({ type: 'AUTH_PURGED' }), noop);
    const nv = (r.headers.get('x-imp-ui-build-id') ?? '').trim();
    if (r.status === 200 && !r.redirected && nv && VER_RE.test(nv) && nv !== v) return drop(r), void ser(() => my === ep ? stripShells(my, v) : Promise.resolve(0)).then(() => { my === ep && !exp && bcast?.({ type: 'UPDATE_READY', uiVersion: nv }); }, noop);
    if (!isSh || !sh || !okRes(r)) return drop(r);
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
        if (authBad) { await clr(true); bcast?.({ type: 'AUTH_PURGED' }); return ack(v, 'Auth'); }
        if (bad) return ack(v, 'Fail');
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
      const rp = relOf(req.url), np = isPre(pre), nav = req.mode === 'navigate'; if (rp && (nav || rp[1].startsWith('/api/'))) bump();
      if (rp && LOGOUT_RE.test(rp[1])) return eat(np && pre), clr(true).then(() => (bcast?.({ type: 'AUTH_PURGED' }), fx(req)));
      const p = !exp && req.method === 'GET' && rp && rp[1] !== M && !DENY_RE.test(rp[1]) ? rp : 0;
      if (!p || p[2].searchParams.has('token') || req.headers.has('authorization') || req.headers.has('range')) return np && pre.then(noop, noop), null;
      const [href, rel] = p;
      let preAuth = false;
      const pr = nav ? np && pre.then((r) => r instanceof Response ? (badAuth(r) && (preAuth = true), r) : undefined, noop) : (eat(np && pre), null); if (pr !== null) navN++;
      const run = async (): Promise<Response> => {
        const my = ep, ok = () => !exp && my === ep, fence = () => clr(false).then(() => bcast?.({ type: 'AUTH_PURGED' }), noop);
        await init(); if (!ok()) return eat(pr), fx(req);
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
          r ? drop(r) : eat(pr);
          const nr = await fx(req); return badAuth(nr) && ok() && await fence(), nr;
        }
        const im0 = IMM_RE.exec(rel), isImm = !!(im0 && !im0[3]);
        cid && !pins.has(cid) && act && !rtv && rdy.has(act) && pin(cid, act);
        const pv = cid ? pins.get(cid) : act, lu = (!hr || isImm) && (pv ?? (rtv ? act : null));
        const h = lu && (hold(lu, 1), await openR(lu, my).then((c) => c?.match(href)).finally(() => hold(lu, -1, my)));
        if (h && ok()) return h.clone();
        const r = await fx(req);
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
    authExpired: () => clr(true), clearCaches: () => clr(false),
    purgeAuth: () => clr(false).then((r) => (bcast?.({ type: 'AUTH_PURGED' }), r)),
  };
}
const ask = (sw: ServiceWorker | null | undefined, m: SwClientMsg, ms = 5_000): Promise<Record<string, unknown> | null> => new Promise((ok) => {
  if (!sw) return ok(null);
  const mc = new MessageChannel(), p = mc.port1, fin = (v: unknown): void => { clearTimeout(t); p.close(); ok(isO(v) ? v : null); }, t = setTimeout(fin, ms);
  p.onmessage = (e) => fin(e.data); post(sw, m, [mc.port2]) || fin(0);
});
const PA: SwClientMsg = { type: 'PURGE_AUTH' };
export async function purgeServiceWorkerCaches(o: PurgeSwOptions = {}): Promise<void> {
  const { serviceWorker: swc = g.navigator?.serviceWorker, caches: cs = g.caches, scope, instanceId, unregister } = o, sc = scope && g.location?.origin && new URL(scope, g.location.origin).href;
  await Promise.race([Promise.all([cs && wipe(cs, instanceId).catch(noop), ask(swc?.controller, PA, 80), swc?.getRegistrations?.().then((rs) => Promise.all(rs.map(async (r) => (!sc || r.scope === sc) && (r.active && r.active !== swc.controller && await ask(r.active, PA, 70), unregister && await r.unregister().catch(noop)))), noop)]), new Promise((r) => setTimeout(r, 90))]);
}
export async function registerServiceWorker(o: RegisterSwOptions = {}): Promise<SwHandle> {
  const { serviceWorker: swc = g.navigator?.serviceWorker, caches: cs = g.caches, signal: sig, instanceId, scope, uiVersion: uv } = o;
  let io = o.immutableOnly, hr0 = !!o.hotReload, as0 = (o.authScope ?? '').trim();
  const blockedHr = hr0 && !o.allowHotReload, mode: SwMode = blockedHr ? 'hot-reload' : io ? (hr0 ? 'hot-reload' : 'immutable-only') : 'full';
  const purge = (unregister?: boolean): Promise<void> => purgeServiceWorkerCaches({ ...o, serviceWorker: swc ?? null, caches: cs ?? null, ...(unregister ? { unregister } : {}) });
  const stub = (supported: boolean, m: SwMode = 'disabled', dispose = noop): SwHandle => ({ supported, mode: m, precache: async () => false, setMode: async () => false, activate: async () => false, authExpired: async () => {}, releaseClient: noop, purgeAuth: purge, dispose });
  if (!swc || sig?.aborted || isNativeZoneAOrigin(o.origin ?? g.location?.origin) || blockedHr) {
    if (blockedHr && swc && !sig?.aborted && !isNativeZoneAOrigin(o.origin ?? g.location?.origin)) {
      const pfx = instanceCachePrefix(instanceId), hasC = !!swc.controller || !!(cs && (await cs.keys().catch(() => [])).some((k) => k.startsWith(pfx) || k.startsWith(LEGACY_SW_CACHE_PREFIX)));
      if (hasC) { swc.controller && await ask(swc.controller, { type: 'SET_MODE', hotReload: true, immutableOnly: true }, 150); await purge(true).catch(noop); }
    }
    return stub(false, blockedHr ? 'hot-reload' : 'disabled');
  }
  let reg: ServiceWorkerRegistration | null = null, pv: string | null = null, dead = false, cb = false;
  const onMsg = (e: Event): void => { const d = (e as MessageEvent).data, t = isO(d) && d['type'], v = isO(d) && d['uiVersion']; isO(d) && (t === 'UPDATE_READY' && isS(v) ? o.onUpdateReady?.(v) : t === 'VERSION_MISS' && isS(v) && isS(d['url']) ? o.onVersionMiss?.({ uiVersion: v, url: d['url'], activeVersion: isS(d['activeVersion']) ? d['activeVersion'] : null, stagedVersion: isS(d['stagedVersion']) ? d['stagedVersion'] : null }) : t === 'AUTH_PURGED' && o.onAuthPurged?.()); };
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
    setMode: (m) => {
      if (m.immutableOnly !== undefined) io = !!m.immutableOnly;
      if (m.hotReload !== undefined) hr0 = !!m.hotReload;
      if (m.authScope !== undefined) as0 = m.authScope.trim();
      return send('SET_MODE', { type: 'SET_MODE', ...(m.immutableOnly !== undefined ? { immutableOnly: io } : {}), ...(m.hotReload !== undefined ? { hotReload: hr0 } : {}), ...(m.authScope !== undefined ? { authScope: as0 } : {}) });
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
interface SwClient { readonly id: string; postMessage(m: unknown): void; }
interface SwSelf { readonly location: { readonly origin: string }; readonly caches: CacheStorage; readonly registration?: { readonly navigationPreload?: { enable(): Promise<void> } }; readonly clients: { claim(): Promise<void>; get?(id: string): Promise<SwClient | undefined>; matchAll(o?: { type?: string; includeUncontrolled?: boolean }): Promise<readonly SwClient[]> }; skipWaiting(): Promise<void>; addEventListener(t: string, fn: (e: Record<string, unknown>) => void): void; }
const s = g as unknown as SwSelf & { window?: unknown; document?: unknown };
if (!s.window && !s.document && typeof s.skipWaiting === 'function' && s.clients && s.caches && s.location) {
  const all = () => s.clients.matchAll({ type: 'window', includeUncontrolled: true }), wait = (e: Record<string, unknown>, p: unknown): void => { p && (e['waitUntil'] as ((x: unknown) => void) | undefined)?.(p); };
  const ctrl = createSwController({ origin: s.location.origin, caches: s.caches, instanceId: uninj('__IMP_INSTANCE_ID__'), basePath: uninj('__IMP_BASE_PATH__'), hotReload: uninj('__IMP_HOT_RELOAD__') === '1', precacheSettleMs: 400, listClientIds: async () => (await all()).map((c) => c.id), broadcast: (m) => all().then((a) => a.forEach((c) => post(c, m)), noop), notifyClient: (id, m) => (s.clients.get?.(id) ?? all().then((a) => a.find((c) => c.id === id))).then((c) => post(c, m), noop) });
  s.addEventListener('install', (e) => wait(e, s.skipWaiting()));
  s.addEventListener('activate', (e) => wait(e, Promise.all([s.registration?.navigationPreload?.enable?.().catch(noop), s.clients.claim().then(() => ctrl.sweep())])));
  s.addEventListener('fetch', (e) => { const rq = e['request'] as Request, r = ctrl.handleFetch(rq, isS(e['clientId']) ? e['clientId'] : '', isS(e['resultingClientId']) ? e['resultingClientId'] : '', rq.mode === 'navigate' && isPre(e['preloadResponse']) ? e['preloadResponse'] : null); r && (e['respondWith'] as (x: unknown) => void)(r); });
  s.addEventListener('message', (e) => {
    const d = e['data'], t = isO(d) && d['type'], v = isO(d) && d['uiVersion'], cid = isO(e['source']) && isS(e['source']['id']) ? e['source']['id'] : '';
    const rep = (m: unknown): unknown => post(Array.isArray(e['ports']) && e['ports'][0] || (e['source'] as SwClient), m);
    const md = (x: Record<string, unknown>): SwModeInput => ({ ...(typeof x['immutableOnly'] === 'boolean' ? { immutableOnly: x['immutableOnly'] } : {}), ...(typeof x['hotReload'] === 'boolean' ? { hotReload: x['hotReload'] } : {}), ...(isS(x['authScope']) ? { authScope: x['authScope'] } : {}) });
    const wfn = t === 'PURGE_AUTH' ? ctrl.purgeAuth : t === 'AUTH_EXPIRED' ? ctrl.authExpired : t === 'CLEAR_CACHES' ? ctrl.clearCaches : 0;
    isO(d) && wait(e, wfn ? wfn().then((r) => rep({ type: t + '_ACK', ...r }))
      : t === 'SET_MODE' ? ctrl.setMode(md(d)).then((r) => rep({ type: 'SET_MODE_ACK', ...r }))
      : t === 'PRECACHE_VERSION' && isS(v) && Array.isArray(d['assets']) ? ctrl.precache(v, d['assets'].filter(isS), d['shellUrl'] === null ? null : isS(d['shellUrl']) ? d['shellUrl'] : undefined, d['pin'] === true ? cid : '', md(d)).then(rep)
      : t === 'ACTIVATE_VERSION' ? (cid && ctrl.releaseClient(cid), ctrl.activate(isS(v) ? v : undefined).then(rep))
      : t === 'PIN_CLIENT' && isS(v) ? (cid && ctrl.pinClient(cid, v), 0)
      : t === 'RELEASE_CLIENT' ? (ctrl.releaseClient(cid || (isS(d['clientId']) ? d['clientId'] : '')), ctrl.activeVersion && ctrl.sweep()) : 0);
  });
}
