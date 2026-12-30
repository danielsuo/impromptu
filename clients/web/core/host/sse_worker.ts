// SharedWorker multi-tab `/api/events` SSE mux (`chrome_summary`, `WatchFilter`) + GET/read coalescer & semaphore (clients/web/SPEC.md).
export const DEFAULT_MAX_CONCURRENT_READS = 4;
export type ReadSnap = readonly [status: number, statusText: string, headers: [string, string][], body: ArrayBuffer];
export type ReadInit = { method?: string; headers?: [string, string][]; credentials?: RequestCredentials; cache?: RequestCache; redirect?: RequestRedirect; mode?: RequestMode; referrer?: string; referrerPolicy?: ReferrerPolicy; integrity?: string; priority?: RequestPriority };
export type ReadYieldHandler = (keep?: () => void) => void;
export interface ReadCoalescerOptions { readonly maxConcurrent?: number | undefined; readonly maxLowConcurrent?: number | undefined; readonly fetch?: typeof fetch | undefined; readonly baseOrigin?: string | undefined; }
export interface ReadCoalescer { readonly maxConcurrent: number; readonly activeCount: number; readonly lowActiveCount?: number; run(url: string, init?: RequestInit, scope?: string, signal?: AbortSignal, onYield?: ReadYieldHandler): Promise<ReadSnap>; fetch(url: string, init?: RequestInit, authScope?: string): Promise<Response>; setMutating?(delta: 1 | -1): void; setMaxLow?(max: number): void; fence(): void; dispose(): void; }
export type ResyncReason = 'gap_exceeded' | 'cursor_ahead' | 'store_changed' | 'schema_changed';
export type ConnectionState = 'live' | 'reconnecting' | 'offline' | 'auth_required';
export interface WireStoreCursor { readonly storeId: string; readonly storeUid?: string | null; readonly sinceSeq: number; readonly schemaVersion?: number; }
export interface WireStoreMeta { readonly storeId: string; readonly storeUid: string; readonly schemaVersion: number; readonly headSeq: number; readonly eventsFloorSeq: number; readonly revEpoch?: string; }
export interface WireHello extends WireStoreMeta { readonly maxGap?: number; readonly bootId?: string; readonly uiVersion?: string; readonly stores?: readonly WireStoreMeta[]; }
export interface WireResync { readonly storeId: string; readonly reason: ResyncReason; readonly storeUid?: string; readonly schemaVersion?: number; readonly headSeq?: number; readonly eventsFloorSeq?: number; readonly revEpoch?: string; readonly requestedSince?: number; readonly maxGap?: number; }
export interface WireStoreEvent { readonly storeId: string; readonly seq: number; readonly kind: string; readonly actor: string; readonly target: string; readonly payload: unknown; readonly createdAt: number; readonly clientOpId?: string; }
export interface WireChromeSummary { readonly seq: number; readonly storeId: string; readonly waitingCount: number; readonly waitingForMeCount: number; readonly openApprovals: number; readonly activeTasks: number; readonly tasks: Readonly<Record<string, unknown>> | null; readonly extras?: Readonly<Record<string, unknown>>; }
export interface WireDomainRevDelta { readonly storeId: string; readonly storeUid: string; readonly asOfSeq?: number; readonly revs?: Readonly<Record<string, number>>; readonly viewer?: string; readonly viewerRevs?: Readonly<Record<string, number>>; readonly resync?: boolean; }
export interface WireWatchFilter { readonly includePrefixes?: readonly string[]; readonly excludePrefixes?: readonly string[]; readonly includeTags?: readonly string[]; readonly excludeTags?: readonly string[]; }
export type SseClientMsg = { readonly type: 'init'; readonly baseUrl?: string; readonly instanceId?: string; readonly watchFilter?: WireWatchFilter; readonly chromeSummary?: boolean } | { readonly type: 'subscribe'; readonly tabId: string; readonly visible?: boolean; readonly tabLock?: string; readonly cursors: readonly WireStoreCursor[] } | { readonly type: 'trace_subscribe'; readonly tabId: string; readonly scopes: readonly string[]; readonly tabLock?: string } | { readonly type: 'trace_unsubscribe'; readonly tabId: string; readonly scopes?: readonly string[] } | { readonly type: 'visibility'; readonly tabId: string; readonly visible: boolean } | { readonly type: 'unsubscribe'; readonly tabId: string; readonly storeIds?: readonly string[] } | { readonly type: 'pong' | 'close'; readonly tabId: string; readonly tabLock?: string } | { readonly type: 'retry'; readonly force?: boolean } | { readonly type: 'pause_auth' | 'resume_auth' | 'rfence' } | { readonly type: 'rget'; readonly id: string; readonly tabId?: string; readonly u: string; readonly i: ReadInit; readonly s?: string; readonly y?: 1 } | { readonly type: 'rab' | 'rkeep'; readonly id: string } | { readonly type: 'rmut'; readonly d: 1 | -1; readonly tabId?: string } | { readonly type: 'rlow'; readonly m: 1 | 2 };
export type SseWorkerMsg = { readonly type: 'hello'; readonly tabId: string; readonly hello: WireHello } | { readonly type: 'event'; readonly tabId: string; readonly event: WireStoreEvent } | { readonly type: 'chrome_summary'; readonly tabId: string; readonly summary: WireChromeSummary } | { readonly type: 'domain_rev'; readonly tabId: string; readonly delta: WireDomainRevDelta } | { readonly type: 'resync'; readonly tabId: string; readonly resync: WireResync } | { readonly type: 'ui_version'; readonly tabId: string; readonly uiVersion: string } | { readonly type: 'ui_drive_req' | 'trace'; readonly tabId: string; readonly payload: unknown } | { readonly type: 'status'; readonly tabId: string; readonly state: ConnectionState; readonly silent?: boolean } | { readonly type: 'ping' | 'locked'; readonly tabId: string } | { readonly type: 'rack' | 'ryield'; readonly id: string } | { readonly type: 'rok'; readonly id: string; readonly s: ReadSnap } | { readonly type: 'rerr'; readonly id: string; readonly m: string; readonly n?: string };
export interface MuxPort { onmessage: ((ev: MessageEvent) => void) | null; postMessage(msg: SseWorkerMsg): void; start?(): void; close?(): void; }
export interface EventSourceLike { onopen: ((ev: Event) => void) | null; onerror: ((ev: Event) => void) | null; addEventListener(type: string, fn: (ev: MessageEvent) => void): void; close(): void; }
export interface SseMuxHubOptions { readonly baseUrl?: string; readonly eventsUrl?: string; readonly authProbeUrl?: string; readonly createEventSource?: (url: string, opts?: { readonly lastEventId?: string }) => EventSourceLike; readonly probeAuth?: (url: string) => Promise<boolean>; readonly silentWindowMs?: number; readonly baseDelayMs?: number; readonly maxDelayMs?: number; readonly heartbeatMs?: number; readonly random?: () => number; readonly watchFilter?: WireWatchFilter; readonly chromeSummary?: boolean; readonly fetch?: typeof fetch; readonly maxConcurrentReads?: number; readonly baseOrigin?: string; }
export interface SseMuxHub { readonly clientCount: number; readonly upstreamCount: number; readonly reads: ReadCoalescer; attachPort(port: MuxPort): void; dispose(): void; }

const G = globalThis, U = undefined, N = null, isA = Array.isArray, JS = JSON.stringify, cT = clearTimeout, nA = () => new AbortController(), SCH = /^[a-z][a-z0-9+.-]*:\/\//i,
  KF = ['cache', 'redirect', 'mode', 'referrer', 'referrerPolicy', 'integrity'] as const,
  isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !isA(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0,
  str = (v: unknown): string => isS(v) ? v : '',
  qv = (v: unknown): number => isQ(v) ? v : 0,
  cmpC = (a: WireStoreCursor, b: WireStoreCursor): number => a.storeId < b.storeId ? -1 : +(a.storeId > b.storeId),
  okI = (s: unknown, r = /[,@\s]/): s is string => isS(s) && !!s && !r.test(s),
  okT = (s: unknown): s is string => okI(s, /[.,@\s]/),
  normBase = (s = ''): string => !(s = s.trim().replace(/\/+$/, '')) || SCH.test(s) ? s : '/' + s.replace(/^\/+/, ''),
  jp = (r: unknown): Record<string, unknown> | null => { try { let v: unknown = isS(r) ? JSON.parse(r) : N; return isO(v) ? v : N; } catch { return N; } },
  sIf = (o: Record<string, unknown>, k: string, v: unknown, ok: (x: unknown) => boolean = (x) => x !== U): void => { if (ok(v)) o[k] = v; },
  nb = (s: number): boolean => s === 101 || s === 204 || s === 205 || s === 304,
  noop = (): void => {},
  abErr = (): Error => Object.assign(new Error('Aborted'), { name: 'AbortError' }),
  onAb = (s: AbortSignal | null | undefined, f: () => void): void => s?.addEventListener('abort', f, { once: !0 }),
  offAb = (s: AbortSignal | null | undefined, f: () => void): void => s?.removeEventListener('abort', f),
  try0 = (f?: () => void): void => { try { f?.(); } catch {} },
  lkR = (n: string, f: () => unknown, s?: AbortSignal): void => { let l = G.navigator?.locks; void (s ? l?.request(n, { signal: s }, f) : l?.request(n, f))?.catch(noop); },
  toResp = ([s, t, h, b]: ReadSnap): Response => new Response(nb(s) ? N : b, { status: s, statusText: t, headers: h }),
  prepR = (u0: string, i?: RequestInit, bo = '', sc?: string, ap?: string): [string, string, ReadInit] | null => {
    let m = str(i?.method ?? 'GET').trim().toUpperCase(), o = bo.trim(), a = /^[a-z][\w+.-]*:/i.test(u0), pf = ap?.replace(/\/+$/, '') || '/api', h: [string, string][] = [];
    if (i?.body != N || i?.redirect === 'manual' || /^(only-if-cached|no-store|reload)$/.test(str(i?.cache)) || (m !== 'GET' && m !== 'HEAD') || !str(u0).trim()) return N;
    try {
      let p = new URL(u0, o || (a ? U : 'http://a')), pt = p.pathname; p.hash = '';
      i?.headers && new Headers(i.headers).forEach((v, k) => h.push([k.toLowerCase(), v]));
      if (!/^https?:$/.test(p.protocol) || (o && p.origin !== new URL(o).origin) || h.some(([k, v]) => k === 'range' || (k === 'accept' && /text\/event-stream/i.test(v)))) return N;
      if (ap != N && ((pt !== pf && !pt.startsWith(pf + '/')) || /^\/(v1\/)?(events|dev\/rebuild\/stream|agents\/(events|sessions\/[^/]+\/events|[^/]+\/trajectory))$/.test(pt.slice(pf.length)))) return N;
      let u = o || a ? p.href : pt + p.search, c = isS(i?.credentials) ? i.credentials : 'same-origin', w: Record<string, unknown> = { method: m, credentials: c };
      if (h.sort().length) w.headers = h;
      for (let k of [...KF, 'priority'] as const) if (isS(i?.[k])) w[k] = i[k];
      return [JS([o || a ? p.origin : '', m, u, c, sc, ...KF.map((k) => w[k]), h]), u, w as ReadInit];
    } catch { return N; }
  };

export interface SwPortLike { onerror?: ((ev: never) => unknown) | null; readonly port: { onmessage: ((ev: MessageEvent) => void) | null; postMessage(m: SseClientMsg): void; start?(): void; close?(): void }; }
export const openSw = (u: string, name: string, tabId: string, mk: ((u: string, o: { readonly name: string }) => SwPortLike) | undefined, onM: (m: SseWorkerMsg) => void, onD: (fb?: boolean) => void, ini?: SseClientMsg | false) => {
  let w = mk ? mk(u, { name }) : new (G as unknown as { SharedWorker: new (u: string, o: object) => SwPortLike }).SharedWorker(u, { type: 'module', name }), p = w.port, ac = nA(), x = !1, ul: (() => void) | undefined, tl = tabId + '#' + Math.random(), send = (m: SseClientMsg): void => p.postMessage(m);
  w.onerror = () => { x || onD(!0); };
  p.onmessage = ({ data: d }: MessageEvent) => {
    !x && isO(d) && isS(d.type) && (d.type === 'ping' ? try0(() => send({ type: 'pong', tabId })) : d.type === 'locked' && isS(d.tabId) ? lkR(d.tabId, () => { x || onD(); }, ac.signal) : onM(d as unknown as SseWorkerMsg));
  };
  p.start?.(); ini && send(ini); lkR(tl, () => (x || try0(() => send({ type: 'pong', tabId, tabLock: tl })), new Promise<void>((r) => { x ? r() : ul = r; })));
  return { send, close(b?: boolean) { x || (x = !0, ac.abort(), ul?.(), w.onerror = p.onmessage = N, try0(() => (b && send({ type: 'close', tabId }), p.close?.()))); } };
};

export { SCH, abErr, isS, nSc, noop, normBase, offAb, onAb, prepR, toResp, try0 };
export const buildReadCoalesceKey = (u: string, i?: RequestInit, bo?: string, sc?: string, ap?: string): string | null => prepR(u, i, bo, sc, ap)?.[0] ?? null;

export function createReadCoalescer(o: ReadCoalescerOptions = {}): ReadCoalescer {
  type W = (s?: ReadSnap, e?: unknown) => void;
  type F = { k: string; u: string; i: ReadInit; a: AbortController; w: Set<W>; y: Set<() => void>; n: number; p: number; l?: 1 | undefined; g?: 1 | undefined; z?: () => void; o?: 1; x?: 1 };
  let mx = o.maxConcurrent! >= 1 ? Math.trunc(o.maxConcurrent!) : 4, ml = o.maxLowConcurrent! >= 2 ? 2 : 1, bo = o.baseOrigin ?? '',
    inf = new Map<string, F>(), q: F[] = [], lq: F[] = [], lf = new Set<F>(), act = 0, lp = 0, mut = 0, pm = 0, dead = !1,
    end = (f: F, s?: ReadSnap, e?: unknown) => { f.y.clear(); let a = [...f.w]; f.w.clear(); a.forEach((w, i) => w(s && (a[i + 1] ? [s[0], s[1], s[2], s[3].slice(0)] : s), e)); },
    df = (f: F) => { f.x = 1; inf.get(f.k) === f && inf.delete(f.k); },
    kl = (f: F) => { df(f); f.o && (f.a.abort(), f.z?.()); },
    yld = (n: number) => { for (let f of [...lf].reverse()) if (n > 0 && f.l && !f.x && !f.g) { n--; if (f.y.size) { f.g = 1; let ys = [...f.y]; f.y.clear(); ys.forEach(try0); !f.l ? n++ : !f.p && !f.x && kl(f); } else kl(f); } },
    pump = () => {
      if (pm || dead) return;
      pm = 1;
      try {
        mut && lp && yld(lp);
        q.length && act >= mx && lp && yld(q.length);
        act > lp && lp > 1 && yld(lp - 1);
        for (let f: F | undefined, p: Promise<Response>; !dead;) {
          if (act >= mx) { q.length && lp && yld(q.length); if (act >= mx) break; }
          if (!(f = q.shift()) && (mut || act > lp || lp >= ml || !(f = lq.shift()))) break;
          if (f.x || f.o || !f.w.size) continue;
          let cf = f, dn = 0, fin: W = (s, e) => { dn || (dn = 1, df(cf), act--, cf.l && (cf.l = U, lp--, lf.delete(cf)), end(cf, s, e), pump()); };
          cf.o = 1; cf.z = () => fin(U, abErr()); act++; !cf.n && (cf.l = 1, lp++, lf.add(cf));
          act > lp && lp > 1 && yld(lp - 1);
          try { p = (o.fetch ?? G.fetch!.bind(G))(cf.u, { ...cf.i, signal: cf.a.signal }); } catch (e) { fin(U, e); continue; }
          p.then(async (r): Promise<ReadSnap> => { let h: [string, string][] = []; r.headers.forEach((v, k) => h.push([k, v])); return [r.status, r.statusText, h, cf.i.method === 'HEAD' || nb(r.status) ? new ArrayBuffer(0) : await r.arrayBuffer()]; }).then(fin, (e) => fin(U, e));
        }
      } finally { pm = 0; }
    },
    run = (u: string, i?: RequestInit, sc?: string, g?: AbortSignal, oy?: ReadYieldHandler): Promise<ReadSnap> => {
      let c = !dead && !g?.aborted && prepR(u, i, bo, sc);
      if (!c) return Promise.reject(dead || g?.aborted ? abErr() : new TypeError());
      let lo = c[2].priority === 'low', pr = lo ? 0 : 1, yp = 0, f = inf.get(c[0]),
        up = (p?: RequestPriority) => f!.o ? f!.l && (f!.l = f!.g = U, lp--, lf.delete(f!)) : (p ? f!.i.priority = p : delete f!.i.priority, lq = lq.filter((x) => x !== f), q.push(f!));
      if (!f || f.x) inf.set(c[0], f = { k: c[0], u: c[1], i: c[2], a: nA(), w: new Set(), y: new Set(), n: 0, p: 0 }), (lo ? lq : q).push(f);
      else if (pr && !f.n) up(c[2].priority);
      return new Promise((rs, rj) => {
        let w: W = (s, e) => (offAb(g, ab), yh && f.y.delete(yh), s ? rs(s) : rj(e)),
          yh = lo && oy ? () => (yp = 1, f.p++, oy(() => { yp && (yp = 0, f.p--); !pr && !dead && f.w.has(w) && (pr = 1, !f.n++ && up(), pump()); })) : U,
          ab = () => (offAb(g, ab), yh && f.y.delete(yh), yp && (yp = 0, f.p--), f.w.delete(w) && (pr && !--f.n && f.w.size && !f.x && (f.o ? (f.l = 1, lp++, lf.add(f), (mut || (q.length && act >= mx) || lp > (act > lp ? 1 : ml)) && yld(1)) : (f.i.priority = 'low', q = q.filter((x) => x !== f), lq.includes(f) || lq.unshift(f))), !f.x && (!f.w.size ? kl(f) : f.g && !f.p && f.l && (f.y.size ? (f.g = U, pump()) : kl(f))), rj(abErr())));
        yh ? f.y.add(yh) : pr && f.n++;
        f.w.add(w); onAb(g, ab); pump();
      });
    };
  return {
    maxConcurrent: mx, get activeCount() { return act; }, get lowActiveCount() { return lp; }, run, fence: () => inf.clear(),
    setMutating(d) { d > 0 ? (mut++, lp && yld(lp)) : mut > 0 && !--mut && pump(); },
    setMaxLow(m) { ml = m >= 2 ? 2 : 1; lp > ml && yld(lp - ml); pump(); },
    fetch: (u, i, sc) => run(u, i, sc, i?.signal ?? U).then(toResp),
    dispose() { dead || (dead = !0, [...new Set([...inf.values(), ...q, ...lq])].forEach((f) => (f.x = 1, f.o && f.a.abort(), end(f, U, abErr()))), inf.clear(), lf.clear(), q = [], lq = [], act = lp = mut = 0); },
  };
}

export const formatCursorVector = (cs: readonly WireStoreCursor[]): string =>
  cs.filter((c) => okI(c.storeId) && okT(c.storeUid) && isQ(c.sinceSeq)).sort(cmpC)
    .map((c) => `${c.storeId}.${c.storeUid}.${c.sinceSeq}${isQ(c.schemaVersion) ? '@' + c.schemaVersion : ''}`).join(',');

export function parseCursorVector(raw: string): WireStoreCursor[] {
  let o: WireStoreCursor[] = [], t: string;
  for (let s of raw.split(',')) if ((t = s.trim())) {
    let m = /^([^,@\s]+)\.([^.,@\s]+)\.(\d+)(?:@(\d+))?$/.exec(t), q = m ? +m[3]! : -1, v = m?.[4] != N ? +m[4] : U;
    if (!m || !isQ(q) || (v !== U && !isQ(v))) return [];
    o.push({ storeId: m[1]!, storeUid: m[2]!, sinceSeq: q, ...(v !== U && { schemaVersion: v }) });
  }
  return o;
}

export const parseLastEventId = (r: string): { readonly sinceSeq?: number; readonly cursors: readonly WireStoreCursor[] } =>
  (r = r.trim()).includes('.') ? { cursors: parseCursorVector(r) } : /^\d+$/.test(r) && isQ(+r) ? { sinceSeq: +r, cursors: [] } : { cursors: [] };

export function normalizeTraceScope(r: unknown): string | null {
  let t = str(r).trim(), i = t.indexOf(':'), p = i < 0 ? 'agent' : t.slice(0, i), v = t.slice(i + 1).trim();
  return t === '*' ? t : /^(agent|session)$/.test(p) && !/^\.\.?$/.test(v) && /^[\w.-]{1,128}$/.test(v) ? p + ':' + v : N;
}
const nSc = (xs: readonly unknown[]) => new Set(xs.flatMap((x) => normalizeTraceScope(x) ?? []));

export function buildEventsUrl(u: string, cs: readonly WireStoreCursor[], o?: { readonly watchFilter?: WireWatchFilter | undefined; readonly chromeSummary?: boolean | undefined; readonly traces?: boolean; readonly traceScopes?: readonly string[] }): string {
  let a = cs.filter((c) => c.storeId.trim()).sort(cmpC), p = new URLSearchParams(), w = o?.watchFilter, s = (k: string, v: unknown) => v !== '' && v != N && p.set(k, '' + v), v: string, t: string[];
  a.length && (s('stores', a.map((c) => c.storeId)), (v = formatCursorVector(a)) ? s('cursors', v) : (s('since', Math.min(...a.map((c) => qv(c.sinceSeq)))), a.length < 2 && isQ(a[0]!.schemaVersion) && s('schema_version', a[0]!.schemaVersion)));
  w && ['Prefixes', 'Tags'].forEach((x) => ['in', 'ex'].forEach((y) => s(`${y}clude_${x.toLowerCase()}`, w[`${y}clude${x}` as 'includeTags']?.map((z) => z.trim()).filter(Boolean))));
  o?.chromeSummary != N && s('chrome_summary', +o.chromeSummary); o?.traces != N && s('traces', +o.traces);
  o?.traces && o.traceScopes && (t = [...nSc(o.traceScopes)].sort()).length && t.length <= 64 && !t.includes('*') && s('trace_scopes', t);
  return (v = '' + p) ? u + (u.includes('?') ? '&' : '?') + v : u;
}

export async function probeAuthStatus(u: string, fx = G.fetch, ms = 2500, cr: RequestCredentials | null = 'same-origin'): Promise<boolean> {
  try {
    let r = fx && await fx(u, { ...(cr && { credentials: cr }), cache: 'no-store', signal: AbortSignal.timeout(ms) }), d: unknown = r?.ok && await r.json().catch(noop);
    return !!r && (r.ok ? isO(d) && d.auth_required === !0 && d.authenticated === !1 : r.status === 401 || r.status === 403);
  } catch { return !1; }
}

interface Sh { storeId: string; storeUid: string | null; sinceSeq: number; schemaVersion?: number; m?: WireStoreMeta; y?: WireChromeSummary; }
interface Sl { t: string; g?: 1; m?: number; l?: 1 | undefined; s: Map<string, number>; w: Map<string, number>; r: Map<string, AbortController>; p: Map<string, () => void>; u?: () => void; k?: AbortController; }

export function createSseMuxHub(o: SseMuxHubOptions = {}): SseMuxHub {
  let b0 = normBase(o.baseUrl), eu = o.eventsUrl ?? b0 + '/api/events', au = o.authProbeUrl ?? b0 + '/api/auth/status', ni = !!(o.baseUrl || o.eventsUrl || o.authProbeUrl),
    eo: { watchFilter?: WireWatchFilter | undefined; chromeSummary?: boolean | undefined; traces?: boolean; traceScopes?: readonly string[] } = { watchFilter: o.watchFilter, chromeSummary: o.chromeSummary },
    rd = createReadCoalescer({ maxConcurrent: o.maxConcurrentReads, fetch: o.fetch, baseOrigin: o.baseOrigin ?? G.location?.origin }),
    mk = o.createEventSource ?? ((u: string) => new EventSource(u, { withCredentials: !0 })), pr = o.probeAuth ?? probeAuthStatus, rn = o.random ?? Math.random,
    sM = o.silentWindowMs ?? 2e3, bM = o.baseDelayMs ?? 250, mM = o.maxDelayMs ?? 15e3, hM = o.heartbeatMs ?? 1e4, ps = new Map<MuxPort, Sl>(), sh = new Map<string, Sh>(),
    es: EventSourceLike | undefined, ek = '', tk = '', rt: ReturnType<typeof setTimeout> | undefined, st: ReturnType<typeof setTimeout> | undefined, hb: ReturnType<typeof setInterval> | undefined,
    tr = 0, lq = 0, lv = !1, ld = !1, af = !1, wf = o.watchFilter !== U, uv = '', bi = '', dead = !1,
    clr = () => { cT(rt); cT(st); rt = st = U; },
    wA = () => { af = !0; ld = !1; clr(); rd.fence(); sh.forEach((x) => delete x.y); },
    shut = () => { lv = !1; ek = ''; es && (es.onopen = es.onerror = N, try0(() => es!.close()), es = U); },
    tx = (p: MuxPort, m: object) => { try { p.postMessage(m as SseWorkerMsg); } catch { drop(p); } },
    each = (f: (p: MuxPort, s: Sl) => void) => { for (let [p, s] of [...ps]) f(p, s); },
    bst = (s: ConnectionState, l?: boolean) => each((p, x) => { x.t && x.s.size && tx(p, { type: 'status', tabId: x.t, state: s, ...(l !== U && { silent: l }) }); }),
    sT = (ro = !0): boolean => {
      let u = new Set<string>(), a: string[], k: string;
      for (let s of ps.values()) if (s.s.size) for (k of s.w.keys()) u.add(k);
      if ((k = '' + (a = u.has('*') || u.size > 64 ? ['*'] : [...u].sort())) === tk) return !1;
      return tk = k, a.length ? (eo.traces = !0, eo.traceScopes = a) : (delete eo.traces, delete eo.traceScopes), ro && !af && sh.size && open(!0), !0;
    },
    hT = (w: Map<string, number>, d: Record<string, unknown>) => {
      let a = str(d.agent_id).trim(), i = str(d.session_id || (isO(d.payload) && d.payload.session_id)).trim();
      return !!w.size && (w.has('*') || (a.startsWith('session:') ? w.has(a) : !!a && w.has('agent:' + a.replace(/^agent:/, ''))) || (!!i && w.has('session:' + i)));
    },
    gc = () => {
      let u = new Set<string>(), c = !1;
      for (let s of ps.values()) for (let k of s.s.keys()) u.add(k);
      for (let k of [...sh.keys()]) u.has(k) || (c = sh.delete(k));
      return sh.size || (clr(), shut()), c;
    },
    roG = () => { (+gc() | +sT(!1)) && !af && sh.size && open(!0); },
    sL = () => rd.setMaxLow!([...ps.values()].some((x) => x.l) ? 2 : 1),
    cP = (p: MuxPort, s?: Sl) => { s?.r.forEach((a) => a.abort()); s?.r.clear(); s?.p.clear(); while (s?.m) s.m--, rd.setMutating!(-1); s && (s.l = U); s?.w.clear(); s?.k?.abort(); s?.u?.(); p.onmessage = N; try0(() => p.close?.()); },
    drop = (p: MuxPort) => { let s = ps.get(p); ps.delete(p) && (cP(p, s), sL(), ps.size || (clearInterval(hb), hb = U), roG()); },
    sI = (d: Record<string, unknown>): string => str(d.store_id) || sh.keys().next().value || 'default',
    mO = (d: Record<string, unknown>, e = str(d.rev_epoch).trim()): WireStoreMeta | null => isQ(d.head_seq) ? { storeId: sI(d), storeUid: str(d.store_uid), schemaVersion: qv(d.schema_version), headSeq: d.head_seq, eventsFloorSeq: qv(d.events_floor_seq), ...(e && { revEpoch: e }) } : N,
    fR = (x: Record<string, unknown>, u: unknown, v: unknown, f: unknown) => (sIf(x, 'storeUid', u, isS), sIf(x, 'schemaVersion', v, isQ), sIf(x, 'eventsFloorSeq', f, isQ)),
    open = (fc = !1) => {
      let k = '' + [...sh.keys()].sort();
      if (dead || af || !k || (!fc && es && ek === k)) return;
      cT(rt); rt = U; shut(); ek = k;
      let vs = [...sh.values()], mx = vs.some((c) => okT(c.storeUid)) && vs.some((c) => !okT(c.storeUid)), id = formatCursorVector(vs) || (vs.length < 2 && vs[0]!.sinceSeq > 0 ? '' + vs[0]!.sinceSeq : ''),
        src = es = mk(buildEventsUrl(eu, vs, eo), id ? { lastEventId: id } : U),
        up = (): void => { es === src && (tr = 0, ld = !1, cT(st), st = U, lv || (lv = !0, bst('live'))); },
        on = (t: string, f: (d: Record<string, unknown>, id: string) => void): void => src.addEventListener(t, (e) => { let d = es === src ? jp(e.data) : N; d && f(d, str(e.lastEventId)); }),
        aI = (raw: string, sk?: string): void => {
          if (!raw) return; let p = parseLastEventId(raw), z = sh.values().next().value;
          for (let c of p.cursors) { let x = c.storeId !== sk && sh.get(c.storeId); if (x && (!x.storeUid || x.storeUid === c.storeUid)) { x.storeUid ||= c.storeUid ?? N; if (c.schemaVersion !== U) x.schemaVersion ??= c.schemaVersion; if (c.sinceSeq > x.sinceSeq) x.sinceSeq = c.sinceSeq; } }
          if (!sk && p.sinceSeq !== U && sh.size === 1 && p.sinceSeq > z!.sinceSeq) z!.sinceSeq = p.sinceSeq;
        },
        rsy = (fb: ResyncReason, d: Record<string, unknown>): void => {
          let i = sI(d), rn = (/^(gap_exceeded|cursor_ahead|store_changed|schema_changed)$/.test(str(d.reason)) ? d.reason : fb) as ResyncReason, hd = isQ(d.head_seq) ? d.head_seq : isQ(d.seq) ? d.seq : U, re = str(d.rev_epoch).trim(), r: Record<string, unknown> = { storeId: i, reason: rn, ...(re && { revEpoch: re }) }, x = sh.get(i), me = re || (rn[0] !== 's' ? x?.m?.revEpoch : '');
          fR(r, d.store_uid, d.schema_version, d.events_floor_seq); sIf(r, 'headSeq', hd); sIf(r, 'requestedSince', d.requested_since, isQ); sIf(r, 'maxGap', d.max_gap, isQ);
          x && (rn[0] === 's' && rn[1] === 't' && delete x.y, isS(r.storeUid) && (x.storeUid = r.storeUid), isQ(r.schemaVersion) && (x.schemaVersion = r.schemaVersion), (hd !== U ? (x.sinceSeq = hd, x.storeUid) : x.m && (re || rn[0] === 's')) && (x.m = { storeId: i, storeUid: x.storeUid || x.m!.storeUid, schemaVersion: qv(x.schemaVersion), headSeq: hd ?? x.m!.headSeq, eventsFloorSeq: hd !== U ? qv(r.eventsFloorSeq) : x.m!.eventsFloorSeq, ...(me && { revEpoch: me }) }));
          each((p, s) => { s.s.has(i) && (hd !== U && s.s.set(i, hd), tx(p, { type: 'resync', tabId: s.t, resync: r as unknown as WireResync })); });
        };
      src.onopen = up;
      on('hello', (d) => {
        let m0 = mO(d); if (!m0) return; up();
        let ms = isA(d.stores) ? d.stores.flatMap((x) => (isO(x) && mO(x)) || []) : [], ls = ms.length ? ms : [m0], h: Record<string, unknown> = {}, gs: WireResync[] = [], v = str(d.ui_version);
        sIf(h, 'maxGap', d.max_gap, isQ); isS(d.boot_id) && (h.bootId = bi = d.boot_id); v && (h.uiVersion = uv = v); ms.length && (h.stores = ms);
        for (let m of ls) { let x = sh.get(m.storeId), pv = x?.sinceSeq ?? 0; x && (mx && !okT(x.storeUid) && pv !== m.headSeq && (x.sinceSeq = m.headSeq, gs.push({ ...m, reason: pv > m.headSeq ? 'cursor_ahead' : 'gap_exceeded', requestedSince: pv })), x.m = m, x.storeUid ||= m.storeUid, x.schemaVersion ??= m.schemaVersion); }
        each((p, s) => { if (s.t && s.s.size) { tx(p, { type: 'hello', tabId: s.t, hello: { ...(h as unknown as WireHello), ...(ls.find((m) => s.s.has(m.storeId)) ?? m0) } }); v && tx(p, { type: 'ui_version', tabId: s.t, uiVersion: v }); for (let r of gs) s.s.has(r.storeId) && (s.s.set(r.storeId, r.headSeq!), tx(p, { type: 'resync', tabId: s.t, resync: r })); } });
      });
      on('store_event', (d, id) => {
        if (!isQ(d.seq) || !isS(d.kind)) return;
        let i = sI(d), q = d.seq, x = sh.get(i), co = str(d.client_op_id), ev: WireStoreEvent = { storeId: i, seq: q, kind: d.kind, actor: str(d.actor), target: str(d.target), payload: d.payload ?? N, createdAt: typeof d.created_at === 'number' ? d.created_at : 0, ...(co && { clientOpId: co }) };
        x && q > x.sinceSeq && (x.sinceSeq = q, x.m && q > x.m.headSeq && (x.m = { ...x.m, headSeq: q }));
        aI(id); each((p, s) => { let c = s.s.get(i); c !== U && q > c && (s.s.set(i, q), tx(p, { type: 'event', tabId: s.t, event: ev })); });
      });
      on('resync', (d, id) => (rsy('gap_exceeded', d), aI(id, sI(d))));
      on('store_changed', (d) => rsy('store_changed', d));
      on('frontend_reload', (d) => { let v = str(d.ui_version); v && v !== uv && (uv = v, each((p, s) => { s.t && tx(p, { type: 'ui_version', tabId: s.t, uiVersion: v }); })); });
      on('ui_drive_req', (d) => { let t = str(d.tab_id) || str(d.tabId); t && each((p, s) => { s.t === t && tx(p, { type: 'ui_drive_req', tabId: t, payload: d }); }); });
      on('trace_delta', (d) => each((p, s) => { s.t && s.s.size && hT(s.w, d) && tx(p, { type: 'trace', tabId: s.t, payload: d }); }));
      on('trace_reset', () => each((p, s) => { s.t && s.s.size && s.w.size && tx(p, { type: 'trace', tabId: s.t, payload: N }); }));
      on('chrome_summary', (d) => {
        let i = sI(d), x = sh.get(i), e: Record<string, unknown> = {}, hx = !1, w = d.waiting_count, a = d.open_approvals, t = d.active_tasks, y: WireChromeSummary;
        for (let k in d) /^(seq|store_id|waiting_(for_me_)?count|open_approvals|active_tasks|tasks|__proto__|constructor|prototype)$/.test(k) || (e[k] = d[k], hx = !0);
        isQ(w) && isQ(a) && isQ(t) && (y = { seq: qv(d.seq), storeId: i, waitingCount: w, waitingForMeCount: qv(d.waiting_for_me_count), openApprovals: a, activeTasks: t, tasks: isO(d.tasks) ? d.tasks : N, ...(hx && { extras: e }) }, x && (x.y = y), each((p, s) => { s.s.has(i) && tx(p, { type: 'chrome_summary', tabId: s.t, summary: y }); }));
      });
      on('domain_rev', (d) => {
        let u = str(d.store_uid); if (!u) return;
        let i = sI(d), rm = (o: unknown) => { if (!isO(o)) return U; let r: Record<string, number> = {}, n = 0; for (let k in o) if (k && !/^(__proto__|constructor|prototype)$/.test(k) && isQ(o[k])) r[k] = o[k], n = 1; return n ? r : U; },
          revs = rm(d.revs), vr = rm(d.viewer_revs), vw = str(d.viewer), rs = d.resync === !0, q = isQ(d.as_of_seq) ? d.as_of_seq : isQ(d.store_seq) ? d.store_seq : U;
        if (!revs && !vr && !rs) return;
        let delta: WireDomainRevDelta = { storeId: i, storeUid: u, ...(q !== U && { asOfSeq: q }), ...(revs && { revs }), ...(vw && { viewer: vw }), ...(vr && { viewerRevs: vr }), ...(rs && { resync: !0 }) };
        each((p, s) => { s.s.has(i) && tx(p, { type: 'domain_rev', tabId: s.t, delta }); });
      });
      src.onerror = () => {
        if (es !== src || dead) return; shut(); let n = ++tr;
        void pr(au).then((na) => {
          if (dead || af || es || tr !== n || !sh.size) return;
          if (na || G.navigator?.onLine === !1) return na ? wA() : (ld = !1, clr()), bst(na ? 'auth_required' : 'offline');
          let rc = 'reconnecting' as const;
          !ld && sM > 0 ? st || (bst(rc, !0), st = setTimeout(() => { st = U; ld = !0; !lv && !af && sh.size && bst(rc, !1); }, sM)) : (n < 2 || sM <= 0) && bst(rc, !1);
          rt = setTimeout(() => { rt = U; open(!0); }, Math.max(10, Math.round(Math.min(mM, bM * 2 ** Math.min(n - 1, 10)) * (.75 + rn() / 2))));
        });
      };
    };

  return {
    get clientCount() { return ps.size; }, get upstreamCount() { return +!!es; }, reads: rd,
    attachPort(port) {
      if (dead || ps.has(port)) return;
      let sl: Sl = { t: '', s: new Map(), w: new Map(), r: new Map(), p: new Map() }, aS = { type: 'status', state: 'auth_required' },
        sp = (m: object) => tx(port, { tabId: sl.t, ...m }),
        bt = (t: unknown, tl?: unknown) => {
          let f = !sl.t, k = str(tl), l: string, a: AbortController; sl.t = str(t);
          f && hM > 0 && (l = sl.t + ':' + ++lq, lkR(l, () => new Promise<void>((r) => { dead || !ps.has(port) ? r() : (sl.u = r, tx(port, { type: 'locked', tabId: l })); })));
          k && !sl.k && G.navigator?.locks && (a = sl.k = nA(), lkR(k, () => { !dead && !a.signal.aborted && ps.has(port) && drop(port); }, a.signal));
        };
      ps.set(port, sl);
      !hb && hM > 0 && (hb = setInterval(() => each((p, s) => { s.t && (s.g ? drop(p) : (s.g = 1, tx(p, { type: 'ping', tabId: s.t }))); }), hM) as ReturnType<typeof setInterval> & { unref?(): void }).unref?.();
      port.onmessage = ({ data: m }) => {
        if (dead || !isO(m) || !isS(m.type)) return;
        delete sl.g; let k = m.type, id = str(m.id), d = !1, t = str(m.tabId), b: string;
        if (k === 'rfence') return rd.fence();
        if (k === 'rmut') return t && bt(t), void (m.d === 1 ? (sl.m = (sl.m ?? 0) + 1, rd.setMutating!(1)) : m.d === -1 && sl.m && (sl.m--, rd.setMutating!(-1)));
        if (k === 'rlow') return sl.l = m.m === 2 ? 1 : U, sL();
        if (k === 'rab' && id) return sl.p.delete(id), sl.r.get(id)?.abort(), void sl.r.delete(id);
        if (k === 'rkeep' && id) { let kp = sl.p.get(id); return sl.p.delete(id), void kp?.(); }
        if (k === 'rget' && id && isS(m.u) && isO(m.i)) {
          t && bt(t); if (sl.r.has(id)) return;
          let a = nA(), ok = () => (sl.p.delete(id), sl.r.delete(id), !a.signal.aborted && !dead && ps.has(port));
          sl.r.set(id, a); tx(port, { type: 'rack', id });
          return void rd.run(m.u, m.i as RequestInit, isS(m.s) ? m.s : U, a.signal, m.y === 1 ? (kp) => { sl.r.has(id) && (kp && sl.p.set(id, kp), tx(port, { type: 'ryield', id })); } : U).then((s) => { ok() && tx(port, { type: 'rok', id, s }); }, (e: unknown) => { let n = str((e as Error)?.name); ok() && tx(port, { type: 'rerr', id, m: (e as Error)?.message ?? '' + e, ...(n && { n }) }); });
        }
        if (k === 'init') {
          !es && !ni && isS(m.baseUrl) && (eu = (b = normBase(m.baseUrl)) + '/api/events', au = b + '/api/auth/status', ni = !0);
          m.chromeSummary === !0 && !eo.chromeSummary && (d = eo.chromeSummary = !0);
          !wf ? (wf = !0, isO(m.watchFilter) && (eo.watchFilter = m.watchFilter as WireWatchFilter)) : eo.watchFilter && JS(eo.watchFilter) !== JS(m.watchFilter) && (delete eo.watchFilter, d = !0);
          d && es && sh.size && open(!0);
        } else if (k === 'subscribe' && t && isA(m.cursors)) {
          bt(t, m.tabLock);
          for (let c of m.cursors) if (isO(c) && str(c.storeId).trim() && isQ(c.sinceSeq)) {
            let i = c.storeId as string, ui = str(c.storeUid) || N, q = c.sinceSeq, sv = isQ(c.schemaVersion) ? c.schemaVersion : U, x = sh.get(i);
            if (!x) { sh.set(i, { storeId: i, storeUid: ui, sinceSeq: q, ...(sv !== U && { schemaVersion: sv }) }); sl.s.set(i, q); af ? sp(aS) : d = !0; continue; }
            let hd = Math.max(x.sinceSeq, x.m?.headSeq ?? 0), cl = q > hd ? hd : x.sinceSeq, r: Record<string, unknown>,
              rn: ResyncReason | null = ui && x.storeUid && ui !== x.storeUid ? 'store_changed' : sv !== U && x.schemaVersion !== U && sv !== x.schemaVersion ? 'schema_changed' : q > hd ? 'cursor_ahead' : q < x.sinceSeq || (x.m && q < x.m.eventsFloorSeq) ? 'gap_exceeded' : N;
            sl.s.set(i, !rn && q > x.sinceSeq ? q : cl);
            if (af) { sp(aS); continue; }
            lv && sp({ type: 'status', state: 'live' });
            x.m ? sp({ type: 'hello', hello: { ...x.m, ...(bi && { bootId: bi }), ...(uv && { uiVersion: uv }) } }) : uv && sp({ type: 'ui_version', uiVersion: uv });
            rn && (fR(r = { storeId: i, reason: rn, headSeq: cl, requestedSince: q }, x.storeUid, x.schemaVersion, x.m?.eventsFloorSeq), sp({ type: 'resync', resync: r }));
            x.y && sp({ type: 'chrome_summary', summary: x.y });
          }
          ((d = sT(!1) || d) || !es) && open(d);
        } else if (k === 'trace_subscribe' || k === 'trace_unsubscribe') {
          d = k[6] === 's'; (!d || (t && isA(m.scopes))) && (d && bt(t, m.tabLock), isA(m.scopes) ? nSc(m.scopes).forEach((c) => { let n = (sl.w.get(c) ?? 0) + (d ? 1 : -1); n > 0 ? sl.w.set(c, n) : sl.w.delete(c); }) : sl.w.clear(), sT());
        } else if (k === 'unsubscribe') isA(m.storeIds) ? m.storeIds.forEach((x) => sl.s.delete('' + x)) : sl.s.clear(), roG();
        else if (k === 'retry') !af && sh.size && (!lv || m.force) && (tr = 0, open(!0));
        else if (k === 'pause_auth') d = af, wA(), d || (shut(), bst('auth_required'));
        else if (k === 'resume_auth') af = ld = !1, tr = 0, open(!0);
        else if (k === 'pong' && m.tabLock && (sl.t || t)) bt(sl.t || t, m.tabLock);
        else k === 'close' && drop(port);
      };
      port.start?.();
    },
    dispose() { if (!dead) { dead = !0; clr(); shut(); rd.dispose(); clearInterval(hb); hb = U; each(cP); ps.clear(); sh.clear(); } },
  };
}

let g = G as { onconnect?: ((e: MessageEvent) => void) | null; window?: unknown; document?: unknown }, h0 = 'onconnect' in g && !g.window && !g.document && createSseMuxHub();
h0 && (g.onconnect = (e) => { e.ports[0] && h0.attachPort(e.ports[0] as unknown as MuxPort); });
