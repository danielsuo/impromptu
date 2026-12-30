// Scoped, self-canceling speculative prefetch scheduler (@imp/core/prefetch; specs/instant-local-ui.md M2.1).

export type PrefetchIntentSource = 'hover' | 'pointerdown' | 'keyboard';
export type PrefetchAuthState = 'authenticated' | 'unverified' | 'expired';

export interface PrefetchRequestInit extends RequestInit {
  readonly onYield?: (() => void) | undefined;
}
export interface PrefetchClientActivity {
  readonly reads: number;
  readonly mutations: number;
  readonly authRequired: boolean;
}
export interface PrefetchClient {
  readonly baseUrl?: string | undefined;
  readonly instanceId?: string | undefined;
  readonly fetch: (path: string, init?: PrefetchRequestInit) => Promise<Response>;
  readonly onActivity?: ((listener: (state: PrefetchClientActivity) => void, maxLowReads?: 1 | 2) => () => void) | undefined;
}

export interface HostConstraintHint {
  readonly lowData?: boolean | undefined;
  readonly lowPower?: boolean | undefined;
}
export interface PrefetchScope {
  readonly instanceId?: string | undefined;
  readonly principal?: string | undefined;
  readonly storeId?: string | undefined;
}
export interface PrefetchFreshnessHint {
  readonly domain?: string | undefined;
  readonly domainRev?: number | undefined;
  readonly viewerRev?: number | undefined;
}
export interface PrefetchCache {
  peek?(url: string, storeId?: string): { readonly fresh: boolean; readonly domain?: string | undefined } | null | undefined;
  domainRev?(domain: string, storeId?: string): number | undefined;
  viewerRev?(domain: string, storeId?: string): number | undefined;
  stats?(storeId?: string): { readonly revConfirmed?: boolean | undefined };
}
export interface PrefetchContext {
  readonly key: string;
  readonly signal: AbortSignal;
  readonly fetch: (path: string, init?: RequestInit) => Promise<Response>;
}
export type PrefetchLoader<T = unknown> = (ctx: PrefetchContext) => Promise<T> | T;
export interface IntentOptions extends PrefetchFreshnessHint {
  readonly source?: PrefetchIntentSource | undefined;
  readonly dwellMs?: number | undefined;
  readonly key?: string | undefined;
}
export interface LookaheadOptions extends PrefetchFreshnessHint {
  readonly remaining?: number | undefined;
  readonly viewport?: number | undefined;
  readonly columnOffset?: number | undefined;
}
export interface PrefetchStats {
  readonly inFlight: number;
  readonly queued: number;
  readonly completed: number;
  readonly hits: number;
  readonly aborted: number;
  readonly skippedFresh: number;
  readonly windowBytes: number;
  readonly backedOff: boolean;
}
export interface PrefetchSchedulerOptions {
  readonly client?: PrefetchClient | undefined;
  readonly cache?: PrefetchCache | undefined;
  readonly scope?: PrefetchScope | undefined;
  readonly authState?: PrefetchAuthState | undefined;
  readonly authExpiresAtMs?: number | undefined;
  readonly hostConstraints?: HostConstraintHint | undefined;
  readonly http2Loopback?: boolean | undefined;
  readonly bootQuiescent?: boolean | undefined;
  readonly minFreshMs?: number | undefined;
  readonly maxBytesPerMin?: number | undefined;
  readonly backoffMs?: number | undefined;
  readonly now?: (() => number) | undefined;
}
export interface PrefetchScheduler {
  readonly scope: Required<PrefetchScope>;
  recordPointer(x: number, y: number, timeMs?: number): void;
  intent(key: string, loader: PrefetchLoader, opts?: IntentOptions): boolean;
  lookahead(key: string, loader: PrefetchLoader, opts?: LookaheadOptions): boolean;
  idleWarm(keys: Iterable<string>, loader?: PrefetchLoader, opts?: PrefetchFreshnessHint): number;
  consume(key: string): Promise<unknown> | null;
  cancel(key?: string): boolean;
  setBootQuiescent(atMs?: number): void;
  setScope(scope: PrefetchScope): boolean;
  setAuthState(state: PrefetchAuthState, expiresAtMs?: number): void;
  setHostConstraintHint(hint: HostConstraintHint): void;
  stats(): PrefetchStats;
  dispose(): void;
}

interface HostEnv extends EventTarget {
  readonly location?: { readonly origin?: string };
  readonly document?: EventTarget & { readonly hidden?: boolean };
  readonly navigator?: {
    readonly onLine?: boolean;
    readonly connection?: EventTarget & { readonly saveData?: boolean; readonly effectiveType?: string };
  };
  readonly performance?: { getEntriesByType?(type: string): ReadonlyArray<{ readonly nextHopProtocol?: string }> };
  requestIdleCallback?(cb: () => void, opts?: { readonly timeout: number }): number;
  cancelIdleCallback?(id: number): void;
}

interface Job {
  k: string;
  p: number; // 0=pointerdown, 1=hover, 2=keyboard, 3=lookahead, 4=idleWarm
  f: PrefetchLoader;
  h?: PrefetchFreshnessHint | undefined;
  a?: AbortController;
  t?: (() => void) | undefined;
  r?: Promise<unknown>;
  u?: number;
}

const G = globalThis as unknown as HostEnv,
  { abs, max } = Math,
  INF = 1 / 0,
  mkA = () => new AbortController(),
  trim = (v = '') => v.trim(),
  isUrl = (v: string) => /^(\/(?![\s\\/])|https?:\/\/)/.test(v),
  isIdle = (j: Job) => j.p > 3 && !j.a,
  running = new Set<Job>(),
  pumps = new Set<() => void>(),
  wake = () => pumps.forEach((f) => f());

export function createPrefetchScheduler(o: PrefetchSchedulerOptions = {}): PrefetchScheduler {
  let { client, cache, now = Date.now, hostConstraints = {}, minFreshMs = 15e3, backoffMs = 3e4, maxBytesPerMin: mb } = o,
    cap = mb! < 1 << 18 ? max(0, mb!) : 1 << 18,
    life = mkA(),
    origin = 'http://i',
    sid = '',
    epoch = 0, busy = 0, dead = 0, authAt = INF,
    completed = 0, hits = 0, aborted = 0, skippedFresh = 0,
    backoffAt = 0, px = 0, py = 0, pv = 0, pFast = 0, pAt = -INF,
    bootAt = o.bootQuiescent === !1 ? INF : now(),
    sc = {} as Record<keyof PrefetchScope, string>,
    win: [number, number][] = [],
    jobs = new Map<string, Job>(),
    done = new Map<string, { t: number; d: string; v: string; u?: number | undefined }>();
  try { origin = new URL(client?.baseUrl || '', G.location?.origin || origin).origin; } catch {}
  let maxPar: 1 | 2 = (o.http2Loopback ?? (/\/\/(localhost|127\.0\.0\.1|\[::1\])(:|$)/.test(origin) && /^h[23]/.test(G.performance?.getEntriesByType?.('navigation')[0]?.nextHopProtocol!))) ? 2 : 1,
    winBytes = (t = now(), s = 0) => ((win = win.filter((x) => t - x[0] < 6e4)).forEach((x) => (s += x[1])), s),
    blocked = (raw?: 1, t = now(), n = G.navigator, c = n?.connection) =>
      dead || !(t < authAt && (raw || t >= backoffAt)) || G.document?.hidden || n?.onLine === !1 ||
      hostConstraints.lowData || hostConstraints.lowPower || c?.saveData || /^(slow-)?2g$/i.test(c?.effectiveType!),
    del = (j: Job) => jobs.get(j.k) === j && jobs.delete(j.k),
    cut = (j: Job, force?: 1) => j.a && !force && j.u ? 0 : (del(j), j.a ? (running.delete(j) && aborted++, j.a.abort()) : j.t?.(), 1),
    charge = (j: Job, ep: number, n: number, dry?: 1, s = winBytes(), ok = n < INF && (j.u || s + n <= cap)) =>
      ep === epoch && n > 0 && (dry || win.push([now(), ok ? n : max(0, cap - s)]), !ok && cut(j, 1)),
    sweep = (fn?: ((j: Job) => unknown) | false, force?: 1, n = 0) => (jobs.forEach((j) => (!fn || fn(j)) && (n += cut(j, force))), wake(), n > 0),
    purge = () => (epoch++, sweep(!1, 1), done.clear(), win = [], completed = hits = backoffAt = pv = pFast = 0, pAt = -INF),
    setScope = (s?: PrefetchScope, init?: 1, ch = 0) => (
      dead || (['instanceId', 'principal', 'storeId'] as const).forEach((k, i) => {
        let x = s?.[k] == null && !init ? sc[k] : trim(s?.[k]) || (!i && trim(client?.instanceId)) || (i - 1 ? 'default' : 'anon');
        x !== sc[k] && (sc[k] = x, ch = 1);
      }),
      sid = sc.storeId,
      !!(ch && (init || purge(), 1))
    ),
    rev = (d?: string) => (d && cache?.stats?.(sid)?.revConfirmed !== !1 ? [cache?.domainRev?.(d, sid), cache?.viewerRev?.(d, sid) || 0] + '' : ''),
    peek = (k: string, q = k.split('#')[0]!) =>
      isUrl(k) && cache?.peek?.(cache.peek.length < 2 && cache.stats && !/[?&]store_id=/.test(q)
        ? q + (/\?/.test(q) ? '&' : '?') + 'store_id=' + encodeURIComponent(sid) : k, sid),
    fresh = (k: string, h?: PrefetchFreshnessHint, p = peek(k), x = done.get(k)) =>
      p ? p.fresh : h?.domainRev != null ? rev(h.domain) === [h.domainRev, h.viewerRev || 0] + ''
      : !!(x && now() - x.t < minFreshMs && rev(x.d) === x.v),
    pump = (): void => {
      let j: Job | undefined;
      if (!busy && !blocked() && running.size < maxPar && (jobs.forEach((q) => !q.a && !q.t && (!j || q.p < j.p) && (j = q)), j)) {
        if (fresh(j.k, j.h) ? ++skippedFresh : winBytes() >= cap) return del(j), pump();
        let w = j, s = (w.a = mkA()).signal, ep = epoch, bad = 0,
          end = (ok?: 1) => {
            del(w); running.delete(w);
            if (ok && ep === epoch && (!s.aborted || w.u)) {
              let t = now(), p = peek(w.k), d = w.h?.domain || (p && p.domain) || '';
              !bad && done.set(w.k, { t: p && p.fresh ? -INF : t, d, v: rev(d) || (d && '-'), u: w.u }).size > 96 && done.delete([...done][0]![0]);
              if (++completed > 9) backoffAt = hits * 5 < completed ? (sweep(), t + backoffMs) : 0;
            }
            wake();
          };
        w.t = () => { cut(w); };
        running.add(w);
        (w.r = (async () => w.f({
          key: w.k, signal: s,
          fetch: async (p, i) => {
            let u = new URL(p = trim(p), origin), b: Blob | undefined;
            if (!client || !isUrl(p) || u.origin !== origin || i?.body != null || !/^get$/i.test(i?.method || 'get') || /\/(log|sign)-?out(\/|$)/i.test(u.pathname)) throw TypeError();
            let r = await client.fetch(p, { ...i, priority: 'low', signal: s, onYield: w.t }), h = r.headers;
            if (r.status === 401 ? (ep === epoch && setAuth(1), 1) : /20[45]|304/.test(r.status + '') || h.get('x-imp-read-cache')) return r;
            if (charge(w, ep, +h.get('content-length')!, 1) || charge(w, ep, (b = await r.blob()).size) || s.aborted)
              throw (b || r.body?.cancel().catch(wake), s.reason);
            return bad ||= +!r.ok, new Response(b, r);
          },
        }))()).then(() => end(1), () => end());
        pump();
      }
    },
    arm = (j: Job, d = bootAt + 1500 - now(), id?: number, go = () => { jobs.get(j.k) === j && (j.t = void 0, pump()); }): unknown => (
      j.t?.(),
      j.t = d < INF
        ? (id = +setTimeout(() =>
            j.p > 3
              ? (id = G.requestIdleCallback?.(go, { timeout: 1500 })) != null ? j.t = () => G.cancelIdleCallback?.(id!) : go()
              : pFast && j.p < 2 && (d = 160 - now() + pAt) > 0 ? arm(j, max(16, d)) : go(),
          max(0, d)), () => clearTimeout(id))
        : wake
    ),
    add = (k: string, p: number, f: PrefetchLoader, h?: PrefetchFreshnessHint, ms?: number, c = jobs.get(k = trim(k)), w = p > 3 || ms != null, v?: Job) =>
      !!(k && !blocked() && (c?.a ? p < 3 && !(p || (c.p = 0)) : fresh(k, h) ? !++skippedFresh : (c && cut(c), (w || winBytes() < cap) &&
        (jobs.set(k, c = { k, p, f, h }), w ? arm(c, ms)
          : (!p && !busy && running.size >= maxPar && (running.forEach((j) => j.p && (!v || j.p >= v.p) && (v = j)), v?.t?.()), pump()), 1)))),
    sync = () => !(now() < authAt) ? purge() : blocked(1) ? sweep() : pump(),
    setAuth = (s?: PrefetchAuthState | 1, e = INF) => { dead || (authAt = !s || s === 'authenticated' ? e : -INF, sync()); },
    on = (t: EventTarget | undefined, k: string) => t?.addEventListener?.(k, sync, { signal: life.signal });
  setScope(o.scope, 1);
  setAuth(o.authState, o.authExpiresAtMs);
  let off = client?.onActivity?.((a) => (
    a.mutations && done.forEach((x, k) => x.v >= '0' || done.delete(k)),
    busy = a.reads || a.mutations,
    a.authRequired ? setAuth(1) : (busy && sweep((j) => j.a), sync())
  ), maxPar);
  pumps.add(pump);
  on(G.document, 'visibilitychange'); on(G, 'offline'); on(G, 'online'); on(G.navigator?.connection, 'change');
  return {
    get scope() { return { ...sc }; },
    recordPointer(x, y, t = now()) {
      let d = t - pAt, a = abs(x - px), b = abs(y - py), hi = max(a, b), v = d < 251 ? (a * a + b * b) ** .5 / d : 0;
      if (d > 0 && !((x + y + t) * 0))
        pFast = +(v > .75 || (v > .35 && v > (a + b - hi > max(2, hi * .3) ? pv * .75 : (pv || INF) * 1.15))),
        pv = v, px = x, py = y, pAt = t;
    },
    intent(k, f, io) {
      let s = io?.source, p = s === 'pointerdown' ? 0 : s === 'keyboard' ? 2 : 1, d = io?.dwellMs!;
      return (p < 2 || io?.key == null || /^([jk]|Tab|Arrow(Up|Down|Left|Right))$/.test(io.key)) && !!(k = trim(k)) && !blocked() &&
        (sweep((j) => (p ? j.p === p && j.k !== k : !j.a && j.p < 3)),
        add(k, p, f, io, p ? (d >= 0 && d < INF ? d : p * 40 + 40) : void 0));
    },
    lookahead: (k, f, lo) => (lo?.remaining == null || (lo.viewport! > 0 && lo.remaining <= lo.viewport! * 1.5)) && abs(lo?.columnOffset ?? 1) === 1 && add(k, 3, f, lo),
    idleWarm(keys, f, h) {
      let n = (sweep(isIdle), 0);
      for (let k of keys) if (!jobs.get(k = trim(k)) && (f || (client && isUrl(k))) && add(k, 4, f || ((c) => c.fetch(k)), h) && ++n > 2) break;
      return n;
    },
    consume(k) {
      let j = jobs.get(k = trim(k)), x = j?.a ? (running.delete(j), j) : done.get(k);
      return x && !x.u && (x.u = 1, wake(), ++hits * 5 < completed || (backoffAt = 0)), j?.r ?? null;
    },
    cancel: (k) => sweep(k != null && ((j) => j.k === trim(k))),
    setBootQuiescent(t = now()) { if (!dead && !(t * 0)) bootAt = t, jobs.forEach((j) => isIdle(j) && arm(j)); },
    setScope,
    setAuthState: setAuth,
    setHostConstraintHint(h) { hostConstraints = { ...hostConstraints, ...h }; sync(); },
    stats() {
      let queued = 0, inFlight = 0;
      return jobs.forEach((j) => (j.a ? j.u || inFlight++ : j.t || queued++)),
        { inFlight, queued, completed, hits, aborted, skippedFresh, windowBytes: winBytes(), backedOff: backoffAt > now() };
    },
    dispose() { dead || (setAuth(1), dead = 1, life.abort(), pumps.delete(pump), off?.()); },
  };
}
