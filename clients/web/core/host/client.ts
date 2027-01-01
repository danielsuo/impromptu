// Unified baseUrl-aware HTTP/SSE client with SharedWorker read coalescing, single-flight 401 refresh, and GET dedup (specs/mobile-native.md 3.2).

import { isWebViewNavigator } from './platform.js';
import {
  DEFAULT_MAX_CONCURRENT_READS, type EventSourceLike, type ReadCoalescer, type ReadCoalescerOptions,
  type ReadSnap, type ReadYieldHandler, type SseClientMsg, type SwPortLike, SCH, abErr, buildReadCoalesceKey, createReadCoalescer, isS, noop,
  normBase, offAb, onAb, openSw, parseLastEventId, prepR, toResp, try0,
} from './sse_worker.js';

export { DEFAULT_MAX_CONCURRENT_READS, buildReadCoalesceKey, createReadCoalescer, normBase as normalizeBaseUrl, parseLastEventId };
export type { EventSourceLike, ReadCoalescer, ReadCoalescerOptions, ReadSnap };

export type ReadWorkerLike = SwPortLike & { readonly port: { postMessage(msg: SseClientMsg): void } };

export interface SharedReadCoalescerOptions extends ReadCoalescerOptions {
  readonly workerUrl?: string | null;
  readonly workerName?: string;
  readonly useSharedWorker?: boolean;
  readonly createSharedWorker?: (url: string, opts?: { readonly name: string }) => ReadWorkerLike;
  readonly handshakeMs?: number;
  readonly signal?: AbortSignal;
}

export interface SharedReadCoalescer extends ReadCoalescer {
  readonly mode: 'shared-worker' | 'in-tab';
}

export type AuthStrategy =
  | { readonly kind: 'cookie'; readonly refreshSession?: () => Promise<boolean> }
  | { readonly kind: 'bearer'; readonly getAccessToken: (forceRefresh?: boolean) => Promise<string> };

export interface SseOpenOptions {
  readonly lastEventId?: string;
  readonly signal?: AbortSignal;
}

export interface DirectStoreClientHint { readonly mode?: 'direct'; readonly storeBaseUrl?: string; }

export interface ImpClientOptions {
  readonly baseUrl?: string;
  readonly instanceId?: string;
  readonly auth?: AuthStrategy;
  readonly fetch?: typeof fetch;
  readonly createEventSource?: (url: string) => EventSourceLike;
  readonly onAuthRequired?: () => void;
  readonly sseRetryMs?: number;
  readonly sseMaxRetryMs?: number;
  readonly readCoalescer?: ReadCoalescer | false;
  readonly maxConcurrentReads?: number;
  readonly workerUrl?: string | null;
  readonly useSharedWorker?: boolean;
  readonly createSharedWorker?: (url: string, opts?: { readonly name: string }) => ReadWorkerLike;
  readonly directStore?: boolean | DirectStoreClientHint;
}

export interface ImpRequestInit extends RequestInit {
  readonly onYield?: (() => void) | undefined;
}

export interface ImpClientActivity {
  readonly reads: number;
  readonly mutations: number;
  readonly authRequired: boolean;
}

export type ImpClientActivityListener = (state: ImpClientActivity) => void;

export interface ImpClient {
  readonly baseUrl: string;
  readonly instanceId: string;
  readonly authKind?: AuthStrategy['kind'];
  readonly readMode?: 'shared-worker' | 'in-tab' | 'off';
  readonly directStore?: boolean;
  resolveUrl(path: string): string;
  isPluginAssetUrl(url: string): boolean;
  fetch(path: string, init?: ImpRequestInit): Promise<Response>;
  json<T>(path: string, init?: ImpRequestInit): Promise<T>;
  openSse(path: string, opts?: SseOpenOptions): EventSourceLike;
  fetchBlobObjectUrl(blobId: string, signal?: AbortSignal): Promise<string>;
  onActivity?(listener: ImpClientActivityListener, maxLowReads?: 1 | 2): () => void;
}

export interface ImpHttpError extends Error {
  readonly status: number;
  readonly code?: string;
}

export interface FetchEventSourceOptions extends SseOpenOptions {
  readonly retryMs?: number;
  readonly maxRetryMs?: number;
}

const G = globalThis, U = undefined, N = null, BD = /^(blob|data):/, { max, min } = Math,
  sC = () => (G as { __IMP_STATIC_SHELL__?: { readonly client?: ImpClient; wrapClient?(c: ImpClient, o: ImpClientOptions): ImpClient } }).__IMP_STATIC_SHELL__,
  cxl = (b?: { cancel(): Promise<unknown> } | null): void => { void b?.cancel().catch(noop); },
  chk = (s?: AbortSignal | null): void => { if (s?.aborted) throw abErr(); },
  jRes = async (r: Response, fb: string): Promise<unknown> => {
    if (r.ok) return r.json();
    let s = r.status, a = s === 401, o = (await r.json().catch(noop)) as Record<string, unknown> | undefined,
      c = (isS(o?.code) && o.code) || (a ? 'auth_required' : '');
    throw Object.assign(new Error((isS(o?.error) && o.error) || `${fb} (${s})`), { name: a ? 'AuthRequiredError' : 'ImpHttpError', status: s, ...(c && { code: c }) });
  };

/** `fetch` + `ReadableStream` SSE reader implementing `EventSourceLike` (Bearer + `Last-Event-ID`). */
export function createFetchEventSource(fx: (init: RequestInit) => Promise<Response>, o: FetchEventSourceOptions = {}): EventSourceLike {
  let s = o.signal, ls = new Map<string, Set<(ev: MessageEvent) => void>>(), x = s?.aborted ? 1 : 0, id = o.lastEventId ?? '',
    rm = max(0, o.retryMs ?? 1e3), mx = max(rm, o.maxRetryMs ?? 15e3), n = 0,
    a: AbortController | undefined, c: ReadableStreamDefaultReader<Uint8Array> | undefined, tm: ReturnType<typeof setTimeout> | undefined,
    close = (): void => { if (!x) { x = 1; offAb(s, close); clearTimeout(tm); ls.clear(); a?.abort(); cxl(c); a = c = U; } },
    es: EventSourceLike = {
      onopen: N, onerror: N, close,
      addEventListener(t, f) { if (!x) ls.set(t, (ls.get(t) ?? new Set()).add(f)); },
    },
    err = (rc?: boolean): void => {
      a = c = U;
      if (!x && (es.onerror?.(new Event('error')), !x))
        rc ? (tm = setTimeout(go, ++n < 2 ? rm : min(max(mx, rm), max(rm, 10) * 2 ** min(n - 1, 6)))) : close();
    },
    go = async (): Promise<void> => {
      if (x) return;
      let ac = a = new AbortController(),
        r = await fx({ method: 'GET', headers: { accept: 'text/event-stream', ...(id && { 'Last-Event-ID': id }) }, cache: 'no-store', signal: ac.signal }).catch(noop),
        sp = /^(204|401|403)$/.test(`${r?.status}`), b = r?.body;
      if (x || ac.signal.aborted) return cxl(b);
      if (!r?.ok || sp || !b) return (cxl(b), err(!sp));
      n = 0; es.onopen?.(new Event('open'));
      if (x || ac.signal.aborted) return cxl(b);
      let rd = c = b.getReader(), dc = new TextDecoder(), f0 = 1, cr = !1, bf = '', ev = '', pid = id, dl: string[] = [],
        feed = (t: string): void => {
          if (f0 && t) { f0 = 0; t = t.replace(/^\ufeff/, ''); }
          if (cr && t) { cr = !1; t = t.replace(/^\n/, ''); }
          if (!t) return;
          cr = t.endsWith('\r');
          let ps = (bf + t).split(/\r\n?|\n/);
          bf = ps.pop()!;
          for (let l of ps) {
            if (!l) {
              // Commit `id:` only on a complete frame boundary (blank line) per WHATWG EventSource.
              id = pid; let k = ev || 'message', fs = dl.length ? ls.get(k) : U, d = dl.join('\n');
              ev = ''; dl = [];
              if (fs) { let m = new MessageEvent(k, { data: d, lastEventId: id }); for (let f of [...fs]) if (!x) f(m); }
            } else if (l[0] !== ':') {
              let i = l.indexOf(':'), k = i < 0 ? l : l.slice(0, i), v = i < 0 ? '' : l.slice(i + 1).replace(/^ /, '');
              k === 'data' ? dl.push(v) : k === 'event' ? (ev = v) : k === 'id' ? (v.includes('\0') || (pid = v)) : k === 'retry' && /^\d+$/.test(v) && +v < 2 ** 53 && (rm = min(+v, 6e4));
            }
            if (x) return;
          }
        };
      try {
        for (let k; !x && !(k = await rd.read()).done;) feed(dc.decode(k.value, { stream: !0 }));
        if (!x) feed(dc.decode());
      } catch {}
      err(!0);
    };
  if (!x) { onAb(s, close); queueMicrotask(go); }
  return es;
}

/** Cross-tab `SharedWorker` GET/HEAD coalescer + bounded semaphore with graceful in-tab fallback. */
export function createSharedReadCoalescer(o: SharedReadCoalescerOptions = {}): SharedReadCoalescer {
  let loc = createReadCoalescer(o), bo = o.baseOrigin ?? '', l = G.location, u = o.workerUrl === N ? '' : (o.workerUrl ?? (o.createSharedWorker ? '/core/host/sse_worker.js' : '')),
    tid = G.crypto?.randomUUID?.() ?? `r${Math.random()}`, cn: ReturnType<typeof openSw> | undefined,
    tm: ReturnType<typeof setTimeout> | undefined, ack = 0, x = 0, sq = 0, pf = 0, mt = 0, ti = 0, ml: 1 | 2 = o.maxLowConcurrent! >= 2 ? 2 : 1,
    ps = new Map<string, (s?: ReadSnap, e?: unknown, rt?: 1) => void>(), ys = new Map<string, ReadYieldHandler>();
  if (!u && o.workerUrl !== N) try0(() => { const w = l && /^https?:$/.test(l.protocol) && !isWebViewNavigator(G.navigator) ? new URL('./sse_worker.js', import.meta.url) : N; if (w?.origin === l?.origin) u = w.href; });
  let sw = o.useSharedWorker !== !1 && !!u && (!!o.createSharedWorker || (!o.fetch && typeof SharedWorker === 'function')),
    ph = (on?: 1): void => { G.document && G[on ? 'addEventListener' : 'removeEventListener']?.('pagehide', bye); },
    t0 = (): { readonly tabId: string } | false => !ti && (ti = 1, { tabId: tid }),
    c0 = (): void => { clearTimeout(tm); tm = U; },
    drop = (fb?: boolean, e?: Error): void => {
      if (fb) sw = !1;
      let a = [...ps.values()]; ps.clear(); ys.clear(); ti = 0; ph(); c0(); cn?.close(!!e); cn = U;
      a.forEach((f) => f(U, e, e ? U : 1));
    },
    bye = (): void => drop(!1, abErr()),
    ens = (): void => {
      if (!cn && !x && sw) try {
        cn = openSw(u, o.workerName ?? 'imp-sse-v2', tid, o.createSharedWorker, (d) => {
          if (d.type === 'ryield') { let y = ys.get(d.id); ys.delete(d.id); try0(() => y?.(() => { ps.has(d.id) && try0(() => cn?.send({ type: 'rkeep', id: d.id })); })); }
          else if (d.type === 'rack' || d.type === 'rok' || d.type === 'rerr') {
            ack = 1; c0();
            if (d.type !== 'rack') { let f = ps.get(d.id); ps.delete(d.id); ys.delete(d.id); !ps.size && !mt && ph(); f?.(d.type === 'rok' ? d.s : U, d.type === 'rerr' ? Object.assign(new Error(d.m), d.n && { name: d.n }) : U); }
          }
        }, drop);
        if (pf) { pf = 0; cn.send({ type: 'rfence' }); }
        if (ml > 1) cn.send({ type: 'rlow', m: ml });
        for (let k = 0; k < mt; k++) cn.send({ type: 'rmut', d: 1, ...t0() });
        mt && ph(1);
      } catch { drop(!0); }
    },
    run = (url: string, i?: RequestInit, sc?: string, s = i?.signal ?? U, oy?: ReadYieldHandler): Promise<ReadSnap> => {
      let g = !x && sw && !s?.aborted ? prepR(url, i, bo, sc) : N;
      if (!g) return x ? Promise.reject(abErr()) : loc.run(url, i, sc, s, oy);
      ens();
      return !cn ? loc.run(url, i, sc, s, oy) : new Promise((res, rej) => {
        let id = `${tid}:${++sq}`, fb = (): void => void loc.run(g[1], g[2], sc, s, oy).then(res, rej),
          ab = (): void => { offAb(s, ab); ys.delete(id); if (ps.delete(id)) { try0(() => cn?.send({ type: 'rab', id })); if (!ps.size) { !mt && ph(); c0(); } } rej(abErr()); };
        !ps.size && !mt && ph(1);
        oy && ys.set(id, oy);
        ps.set(id, (v, e, rt) => { offAb(s, ab); ys.delete(id); rt ? fb() : v ? res(v) : rej(e); });
        try { cn!.send({ type: 'rget', id, ...t0(), u: g[1], i: g[2], ...(sc != N && { s: sc }), ...(oy && { y: 1 }) }); } catch { ps.delete(id); ys.delete(id); drop(!0); return fb(); }
        onAb(s, ab);
        if (!ack && !tm) tm = setTimeout(() => (tm = U, !ack && !x && ps.size && drop(!0)), o.handshakeMs ?? 1500);
      });
    },
    dispose = (): void => { if (!x) { x = 1; offAb(o.signal, dispose); bye(); loc.dispose(); } };
  o.signal?.aborted ? dispose() : onAb(o.signal, dispose);
  return {
    get mode() { return sw ? 'shared-worker' : 'in-tab'; }, maxConcurrent: loc.maxConcurrent,
    get activeCount() { return sw ? ps.size : loc.activeCount; }, run, dispose,
    setMutating: (d) => { loc.setMutating!(d); let c = cn; mt = max(0, mt + d); c ? (try0(() => c.send({ type: 'rmut', d, ...t0() })), !mt && !ps.size && ph()) : d > 0 && ens(); },
    setMaxLow: (m) => { let v: 1 | 2 = m >= 2 ? 2 : 1; ml = v; loc.setMaxLow!(v); cn && try0(() => cn!.send({ type: 'rlow', m: v })); },
    fence: () => (loc.fence(), cn ? try0(() => cn!.send({ type: 'rfence' })) : (pf = +(sw && !x))),
    fetch: (url, i, sc) => run(url, i, sc).then(toResp),
  };
}

export function createImpClient(o: ImpClientOptions = {}): ImpClient {
  type Ref = { ok?: boolean; t?: string; e?: unknown };
  let base = normBase(o.baseUrl), iid = (o.instanceId ?? '').trim(), auth: AuthStrategy = o.auth ?? { kind: 'cookie' },
    br = auth.kind === 'bearer', dc: RequestCredentials = br ? 'omit' : 'same-origin',
    hs = SCH.test(base), u0 = hs ? new URL(base) : U,
    bo = u0 ? u0.origin : '', bp = u0 ? u0.pathname.replace(/\/+$/, '') : base, ds = !!o.directStore,
    f0 = (u: RequestInfo | URL, ri?: RequestInit): Promise<Response> => {
      let f = o.fetch ?? G.fetch;
      if (typeof f !== 'function') throw new TypeError('fetch is unavailable');
      return f.call(o.fetch ? U : G, u, ri);
    },
    ap = `${bp}/api`, sc0 = `${auth.kind}\0${iid}\0${base}`, wn = iid || bp, lo = G.location?.origin ?? '', mo = hs ? bo : lo,
    inf: Promise<Ref> | undefined, gen = 0, mi = 0, fg = 0, ar = 0, last: Ref = {}, nt = -1,
    subs = new Map<ImpClientActivityListener, 1 | 2>(),
    sLow = (): void => { rc?.setMaxLow?.([...subs.values()].some((v) => v > 1) ? 2 : 1); },
    emit = (au?: boolean): void => { if (subs.size) { let v: ImpClientActivity = { reads: fg, mutations: mi, authRequired: !!au }; for (let f of [...subs.keys()]) try0(() => f(v)); } },
    rc = o.readCoalescer === !1 ? N : (o.readCoalescer ?? createSharedReadCoalescer({
      baseOrigin: mo, workerName: 'imp-sse-v2' + (wn && ':' + wn),
      useSharedWorker: o.useSharedWorker !== !1 && !(hs && lo && lo !== bo) && !o.fetch && (!hs || !!lo),
      ...(o.maxConcurrentReads !== U && { maxConcurrent: o.maxConcurrentReads }),
      ...(o.fetch && { fetch: o.fetch }), ...(o.workerUrl !== U && { workerUrl: o.workerUrl }),
      ...(o.createSharedWorker && { createSharedWorker: o.createSharedWorker }),
    })),
    jsf = createReadCoalescer({ maxConcurrent: 1 / 0, fetch: f0 }),
    clr = (): void => { jsf.fence(); rc?.fence?.(); },
    url = (p: string): string => !p ? base || '/' : SCH.test(p) || BD.test(p) ? p : /^[?#]/.test(p) ? (base || '/') + p : `${base}/${p.replace(/^\/+/, '')}`,
    note = (): void => { ar = 1; clr(); emit(!0); if (nt !== gen) { nt = gen; try { o.onAuthRequired?.(); } catch {} } },
    raw = (u: string, i: ImpRequestInit | undefined, own: boolean, t?: string, jf?: 1): Promise<Response> => {
      let { onYield: qy, ...i0 } = i ?? {}, oy = typeof qy === 'function' ? qy : U,
        h: Headers | undefined, lp = i0.priority === 'low', mu = !/^(GET|HEAD)$/i.test(i0.method ?? 'GET'),
        rk = { ...i0, credentials: i0.credentials ?? dc },
        c = (!mi || lp) && (own && rc && buildReadCoalesceKey(u, rk, mo, sc0, ap) ? rc : !mi && jf && buildReadCoalesceKey(u, rk, '', sc0) ? jsf : N),
        tr = own && !mu && !lp && !/text\/event-stream/i.test(new Headers(i0.headers).get('accept') ?? ''),
        fin = (): void => { fg--; emit(); };
      if (br && own && t) (h = new Headers(i0.headers)).set('authorization', `Bearer ${t}`);
      let ri: RequestInit = h ? { ...rk, headers: h } : rk, sg = ri.signal ?? U, ya = lp && oy && !sg ? new AbortController() : U;
      if (tr) fg++;
      try {
        let p = c ? (lp && c === rc ? c.run(u, ri, sc0, sg ?? ya?.signal, oy && ((kp) => { try0(oy); ya ? ya.abort() : !sg!.aborted && kp?.(); })).then(toResp) : c.fetch(u, ri, sc0)) : f0(u, ri);
        return tr ? (emit(), p.finally(fin)) : p;
      } catch (e) { if (tr) fg--; throw e; }
    },
    go = <T>(p: string, s: AbortSignal | null | undefined, fn: (u: string, own: boolean, g: number, t?: string) => Promise<T>): Promise<T> => {
      let u = (chk(s), url(p)), ex = BD.test(p) ? '' : hs ? bo : lo || (SCH.test(p) ? '' : 'http://a'), own = !1, g = gen, t: string | undefined;
      try0(() => { let z = new URL(u, ex || U); own = !!ex && z.origin === ex && (!bp || (z.pathname + '/').startsWith(bp + '/')); });
      return !own || (!inf && !br) ? fn(u, own, g) : (async () => {
        do {
          if (inf) { await inf; chk(s); }
          g = gen;
          if (auth.kind === 'bearer') { t = (await auth.getAccessToken(!1)).trim(); chk(s); }
        } while (inf || g !== gen);
        return fn(u, own, g, t);
      })();
    },
    send = (u: string, own: boolean, g: number, t: string | undefined, i?: ImpRequestInit, jf?: 1): Promise<Response> =>
      raw(u, i, own, t, jf).then(async (r) => {
        let s = i?.signal;
        if (own && ar && (r.ok || r.status === 304)) ar = 0;
        if (r.status !== 401 || !own || s?.aborted) return r;
        if ((auth.kind !== 'bearer' && !auth.refreshSession) || (G.ReadableStream && i?.body instanceof ReadableStream)) return (note(), r);
        let rf = await (inf ?? (gen !== g ? last : (clr(), inf = (async (): Promise<Ref> =>
          auth.kind === 'bearer' ? { ok: !!(t = (await auth.getAccessToken(!0)).trim()), t } : { ok: (await auth.refreshSession?.()) === !0 }
        )().catch((e: unknown): Ref => br ? {} : { e }).then((v) => (gen++, clr(), inf = U, last = v)))));
        if (s?.aborted || 'e' in rf) { cxl(r.body); throw s?.aborted ? abErr() : rf.e; }
        if (!rf.ok) return (note(), r);
        cxl(r.body); r = await raw(u, i, own, rf.t);
        if (r.status === 401) note(); else if (ar && (r.ok || r.status === 304)) ar = 0;
        return r;
      }),
    fx = async (p: string, i?: ImpRequestInit): Promise<Response> => {
      const s = i?.signal;
      const m = i?.method ?? 'GET';
      const mu = !/^(GET|HEAD)$/i.test(m) && !(/^POST$/i.test(m) && /\/api\/read(?=[?#]|$)/.test(p) && !/[?&]channel(?=[=&#]|$)/.test(p));
      chk(s);
      if (mu) { mi++; clr(); rc?.setMutating?.(1); emit(); }
      try { return await go(p, s, (u, own, g, t) => send(u, own, g, t, i)); }
      finally { if (mu) { mi--; clr(); rc?.setMutating?.(-1); emit(); } }
    };

  let cl = Object.freeze({
    baseUrl: base, instanceId: iid, authKind: auth.kind, directStore: ds, resolveUrl: url, fetch: fx,
    onActivity: (f: ImpClientActivityListener, m: 1 | 2 = 1) => (subs.set(f, m), sLow(), (fg || mi || ar) && try0(() => f({ reads: fg, mutations: mi, authRequired: !!ar })), () => { subs.delete(f) && sLow(); }),
    get readMode(): 'shared-worker' | 'in-tab' | 'off' {
      return !rc ? 'off' : ('mode' in rc && (rc as SharedReadCoalescer).mode === 'shared-worker' ? 'shared-worker' : 'in-tab');
    },
    isPluginAssetUrl(u: string): boolean {
      let t = '';
      for (let q of hs ? [base, bp] : [base]) if (isS(u) && u.startsWith(q += '/plugin-assets/')) t = u.slice(q.length).split(/[?#]/)[0]!;
      return !!t && !/^\/|\/$|\\|\/\/|%2[ef]|%5c|(^|\/)\.\.?(\/|$)/i.test(t);
    },
    async json<T>(p: string, i?: ImpRequestInit): Promise<T> {
      let s = i?.signal, m = (i?.method ?? 'GET').toUpperCase(), h = (chk(s), new Headers(i?.headers)), fb = `${m} ${p}`, ri: ImpRequestInit = { ...i, headers: h };
      if (!h.has('accept')) h.set('accept', 'application/json');
      return (await jRes(await (m === 'GET' && i?.body == null ? go(p, s, (u, own, g, t) => send(u, own, g, t, ri, 1)) : fx(p, ri)), fb)) as T;
    },
    openSse(p: string, so?: SseOpenOptions): EventSourceLike {
      let s = so?.signal, u = url(p), es: EventSourceLike, ab: () => void;
      return !s?.aborted && !br && !ds && !so?.lastEventId && (o.createEventSource || ((!hs || G.location?.origin === bo) && G.EventSource))
        ? (es = o.createEventSource ? o.createEventSource(u) : new EventSource(u, { withCredentials: true }),
          s ? (onAb(s, ab = () => es.close()), {
            get onopen() { return es.onopen; }, set onopen(f) { es.onopen = f; },
            get onerror() { return es.onerror; }, set onerror(f) { es.onerror = f; },
            addEventListener: (t, f) => es.addEventListener(t, f),
            close() { offAb(s, ab); es.close(); },
          }) : es)
        : createFetchEventSource((i) => fx(p, i), {
            ...so, ...(o.sseRetryMs != null && { retryMs: o.sseRetryMs }), ...(o.sseMaxRetryMs != null && { maxRetryMs: o.sseMaxRetryMs }),
          });
    },
    async fetchBlobObjectUrl(b: string, s?: AbortSignal): Promise<string> {
      if (!(b = b.trim())) throw new Error('blobId is required');
      let p = '/api' + (ds ? '/v1' : '') + '/blobs/' + encodeURIComponent(b), r = await fx(p, s && { signal: s });
      return (!r.ok && await jRes(r, `GET ${p}`), r.blob().then((v) => (chk(s), URL.createObjectURL(v))));
    },
  });
  return (o.directStore !== !1 && sC()?.wrapClient?.(cl, o)) || cl;
}

let def: ImpClient | null = N;
/** Returns the lazily constructed same-origin cookie `ImpClient` used when none is injected. */
export const getDefaultImpClient = (): ImpClient => sC()?.client ?? (def ??= createImpClient());
