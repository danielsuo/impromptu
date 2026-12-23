// Unified baseUrl-aware HTTP/SSE client with single-flight 401 refresh (specs/mobile-native.md §3.2).

export interface EventSourceLike {
  onopen: ((ev: Event) => void) | null;
  onerror: ((ev: Event) => void) | null;
  addEventListener(type: string, fn: (ev: MessageEvent) => void): void;
  close(): void;
}

export type AuthStrategy =
  | { readonly kind: 'cookie'; readonly refreshSession?: () => Promise<boolean> }
  | { readonly kind: 'bearer'; readonly getAccessToken: (forceRefresh?: boolean) => Promise<string> };

export interface SseOpenOptions {
  readonly lastEventId?: string;
  readonly signal?: AbortSignal;
}

export interface ImpClientOptions {
  readonly baseUrl?: string;
  readonly instanceId?: string;
  readonly auth?: AuthStrategy;
  readonly fetch?: typeof fetch;
  readonly createEventSource?: (url: string) => EventSourceLike;
  readonly onAuthRequired?: () => void;
  readonly sseRetryMs?: number;
  readonly sseMaxRetryMs?: number;
}

export interface ImpClient {
  readonly baseUrl: string;
  readonly instanceId: string;
  readonly authKind?: AuthStrategy['kind'];
  resolveUrl(path: string): string;
  isPluginAssetUrl(url: string): boolean;
  fetch(path: string, init?: RequestInit): Promise<Response>;
  json<T>(path: string, init?: RequestInit): Promise<T>;
  openSse(path: string, opts?: SseOpenOptions): EventSourceLike;
  fetchBlobObjectUrl(blobId: string, signal?: AbortSignal): Promise<string>;
}

export interface ImpHttpError extends Error {
  readonly status: number;
  readonly code?: string;
}

export interface FetchEventSourceOptions extends SseOpenOptions {
  readonly retryMs?: number;
  readonly maxRetryMs?: number;
}

const G = globalThis,
  SCH = /^[a-z][a-z0-9+.-]*:\/\//i,
  BD = /^(blob|data):/,
  DIG = /^\d+$/,
  noop = (): void => {},
  cxl = (b?: { cancel(): Promise<unknown> } | null): void => { void b?.cancel().catch(noop); },
  abErr = (): Error => Object.assign(new Error('Aborted'), { name: 'AbortError' }),
  deadSse = (): EventSourceLike => ({ onopen: null, onerror: null, addEventListener: noop, close: noop }),
  cleanTail = (t: string): boolean => {
    let p = t.split(/[?#]/, 1)[0]!;
    return !!p && !/\\|\/\/|%2[ef]|%5c/i.test(p) && p.split('/').every((s) => s && s !== '.' && s !== '..');
  },
  httpErr = async (r: Response, fb: string): Promise<ImpHttpError> => {
    let s = r.status, m = `${fb} (${s})`, c: string | undefined = s === 401 ? 'auth_required' : undefined,
      d: unknown = await r.json().catch(() => null);
    if (d && typeof d === 'object' && !Array.isArray(d)) {
      let o = d as Record<string, unknown>;
      if (typeof o.error === 'string' && o.error) m = o.error;
      if (typeof o.code === 'string' && o.code) c = o.code;
    }
    return Object.assign(new Error(m), { name: s === 401 ? 'AuthRequiredError' : 'ImpHttpError', status: s, ...(c !== undefined && { code: c }) });
  };

export function normalizeBaseUrl(raw?: string): string {
  let t = (raw ?? '').trim().replace(/\/+$/, '');
  return !t || SCH.test(t) ? t : '/' + t.replace(/^\/+/, '');
}

/** `fetch` + `ReadableStream` SSE reader implementing `EventSourceLike` (Bearer + `Last-Event-ID`). */
export function createFetchEventSource(openFetch: (init: RequestInit) => Promise<Response>, o: FetchEventSourceOptions = {}): EventSourceLike {
  let sig = o.signal;
  if (sig?.aborted) return deadSse();
  let ls = new Map<string, Set<(ev: MessageEvent) => void>>(), dead = false, lid = o.lastEventId ?? '',
    rm = Math.max(0, o.retryMs ?? 1e3), mx = Math.max(rm, o.maxRetryMs ?? 15e3), fails = 0,
    ac: AbortController | null = null, rd: ReadableStreamDefaultReader<Uint8Array> | null = null,
    tm: ReturnType<typeof setTimeout> | null = null,
    onAb = (): void => es.close(),
    es: EventSourceLike = {
      onopen: null, onerror: null,
      addEventListener(t, fn) { if (dead) return; let s = ls.get(t); if (!s) ls.set(t, s = new Set()); s.add(fn); },
      close() {
        if (dead) return; dead = true; sig?.removeEventListener('abort', onAb);
        if (tm !== null) { clearTimeout(tm); tm = null; }
        let r = rd, a = ac; rd = ac = null; ls.clear(); a?.abort(); cxl(r);
      },
    },
    err = (rec: boolean): void => {
      if (dead) return;
      es.onerror?.(new Event('error'));
      if (dead || !rec) return es.close();
      let d = ++fails === 1 ? rm : Math.min(Math.max(mx, rm), Math.max(rm, 10) * 2 ** Math.min(fails - 1, 6));
      tm = setTimeout(() => { tm = null; if (!dead) void go(); }, d);
    },
    go = async (): Promise<void> => {
      if (dead) return;
      let a = ac = new AbortController(), h: Record<string, string> = { accept: 'text/event-stream' }, r: Response;
      if (lid) h['Last-Event-ID'] = lid;
      try { r = await openFetch({ method: 'GET', headers: h, cache: 'no-store', signal: a.signal }); }
      catch { if (ac === a) ac = null; return err(true); }
      let st = r.status, stop = st === 204 || st === 401 || st === 403;
      if (dead || a.signal.aborted) return cxl(r.body);
      if (stop || !r.ok || !r.body) { cxl(r.body); if (ac === a) ac = null; return err(!stop); }
      fails = 0; es.onopen?.(new Event('open'));
      if (dead || a.signal.aborted) return cxl(r.body);
      let crd = rd = r.body.getReader(), dec = new TextDecoder(), first = true, cr = false, buf = '', ev = '', pid = lid, dl: string[] = [],
        line = (l: string): void => {
          if (!l) {
            // Commit `id:` only on a complete frame boundary (blank line) per WHATWG EventSource.
            lid = pid; let t = ev || 'message', ok = dl.length > 0, data = ok ? dl.join('\n') : '';
            ev = ''; dl = []; let s = ok && !dead ? ls.get(t) : undefined;
            if (!s?.size) return;
            let m = new MessageEvent(t, { data, lastEventId: lid });
            for (let fn of [...s]) { if (dead) break; fn(m); }
            return;
          }
          if (l[0] === ':') return;
          let i = l.indexOf(':'), f = i < 0 ? l : l.slice(0, i), v = i < 0 ? '' : l.slice(i + 1);
          if (v[0] === ' ') v = v.slice(1);
          if (f === 'data') dl.push(v);
          else if (f === 'event') ev = v;
          else if (f === 'id') { if (!v.includes('\0')) pid = v; }
          else if (f === 'retry' && DIG.test(v) && Number.isSafeInteger(+v)) rm = Math.min(+v, 6e4);
        },
        feed = (s: string): void => {
          if (!s) return;
          if (first) { first = false; if (s.charCodeAt(0) === 0xfeff) s = s.slice(1); }
          let p = 0;
          if (cr) { cr = false; if (s[0] === '\n') p = 1; }
          for (let i = p; i < s.length; i++) {
            let c = s.charCodeAt(i);
            if (c === 10 || c === 13) {
              let l = buf + s.slice(p, i); buf = '';
              if (c === 13) { if (i + 1 < s.length) { if (s.charCodeAt(i + 1) === 10) i++; } else cr = true; }
              p = i + 1; line(l); if (dead) return;
            }
          }
          if (p < s.length) buf += s.slice(p);
        };
      try {
        while (!dead) {
          let { value, done } = await crd.read();
          if (dead) return;
          if (done) { feed(dec.decode()); break; }
          if (value?.byteLength) feed(dec.decode(value, { stream: true }));
        }
      } catch {} finally { if (rd === crd) rd = null; if (ac === a) ac = null; }
      err(true);
    };
  sig?.addEventListener('abort', onAb, { once: true });
  queueMicrotask(() => { if (!dead) void go(); });
  return es;
}

export function createImpClient(o: ImpClientOptions = {}): ImpClient {
  type Ref = { ok: boolean; token?: string; err?: unknown };
  let baseUrl = normalizeBaseUrl(o.baseUrl), instanceId = (o.instanceId ?? '').trim(),
    auth: AuthStrategy = o.auth ?? { kind: 'cookie' }, br = auth.kind === 'bearer',
    hs = SCH.test(baseUrl), pu = hs ? new URL(baseUrl) : null,
    bo = pu?.origin ?? '', bp = pu ? pu.pathname.replace(/\/+$/, '') : baseUrl,
    ap = `${baseUrl}/plugin-assets/`, app = `${bp}/plugin-assets/`,
    inf: Promise<Ref> | null = null, gen = 0, last: Ref = { ok: false }, noted = -1,
    rawFx = (u: string, i: RequestInit): Promise<Response> => {
      let fn = o.fetch ?? G.fetch;
      return typeof fn === 'function' ? (o.fetch ? fn(u, i) : fn.call(G, u, i)) : Promise.reject(new TypeError('fetch is unavailable'));
    },
    resolveUrl = (p: string): string => !p ? baseUrl || '/' : SCH.test(p) || BD.test(p) ? p : p[0] === '?' || p[0] === '#' ? `${baseUrl || '/'}${p}` : `${baseUrl}/${p.replace(/^\/+/, '')}`,
    owned = (raw: string, u: string): boolean => {
      if (BD.test(raw)) return false;
      let abs = SCH.test(raw), exp = hs ? bo : (G.location?.origin || (abs ? '' : 'http://i.invalid'));
      if (!exp) return false;
      try { let x = new URL(u, exp); return x.origin === exp && (!bp || x.pathname === bp || x.pathname.startsWith(bp + '/')); } catch { return false; }
    },
    note = (g: number): void => { if (noted !== g) { noted = g; try { o.onAuthRequired?.(); } catch {} } },
    refresh = (g0: number): Promise<Ref> => inf ?? (gen !== g0
      ? Promise.resolve(last)
      : (inf = (async (): Promise<Ref> => {
          try {
            if (auth.kind === 'bearer') { let t = (await auth.getAccessToken(true)).trim(); return t ? { ok: true, token: t } : { ok: false }; }
            return { ok: !!auth.refreshSession && (await auth.refreshSession()) === true };
          } catch (e) { return br ? { ok: false } : { ok: false, err: e }; }
        })().then((r) => { gen++; last = r; inf = null; return r; }))),
    mkInit = (i: RequestInit | undefined, own: boolean, tok?: string): RequestInit => {
      let credentials: RequestCredentials = i?.credentials ?? (br ? 'omit' : 'same-origin');
      if (br && own && tok) { let headers = new Headers(i?.headers); headers.set('authorization', `Bearer ${tok}`); return { ...i, headers, credentials }; }
      return { ...i, credentials };
    },
    fx = async (p: string, i?: RequestInit): Promise<Response> => {
      let sig = i?.signal;
      if (sig?.aborted) throw abErr();
      let u = resolveUrl(p), own = owned(p, u);
      if (own && inf) { await inf; if (sig?.aborted) throw abErr(); }
      let g0 = gen, tok: string | undefined;
      if (auth.kind === 'bearer' && own) { tok = (await auth.getAccessToken(false)).trim(); if (sig?.aborted) throw abErr(); }
      let r = await rawFx(u, mkInit(i, own, tok));
      if (r.status !== 401 || !own || sig?.aborted) return r;
      if ((!br && typeof (auth as { refreshSession?: unknown }).refreshSession !== 'function') || (typeof ReadableStream === 'function' && i?.body instanceof ReadableStream)) { note(gen); return r; }
      let rf = await refresh(g0);
      if (sig?.aborted) { cxl(r.body); throw abErr(); }
      if (!rf.ok) { if ('err' in rf) { cxl(r.body); throw rf.err; } note(gen); return r; }
      cxl(r.body);
      let r2 = await rawFx(u, mkInit(i, own, rf.token));
      if (r2.status === 401) note(gen);
      return r2;
    };

  return Object.freeze({
    baseUrl, instanceId, authKind: auth.kind, resolveUrl, fetch: fx,
    isPluginAssetUrl: (u: string): boolean => typeof u === 'string' && (u.startsWith(ap) ? cleanTail(u.slice(ap.length)) : hs && u.startsWith(app) && cleanTail(u.slice(app.length))),
    async json<T>(p: string, i?: RequestInit): Promise<T> {
      let headers = new Headers(i?.headers);
      if (!headers.has('accept')) headers.set('accept', 'application/json');
      let r = await fx(p, { ...i, headers });
      if (!r.ok) throw await httpErr(r, `${i?.method ?? 'GET'} ${p}`);
      return (await r.json()) as T;
    },
    openSse(p: string, so?: SseOpenOptions): EventSourceLike {
      let sig = so?.signal, lid = so?.lastEventId;
      if (sig?.aborted) return deadSse();
      let u = resolveUrl(p), xo = hs && G.location?.origin !== bo;
      if (!br && !lid && (o.createEventSource || (!xo && typeof EventSource === 'function'))) {
        let es = o.createEventSource ? o.createEventSource(u) : new EventSource(u, { withCredentials: true });
        if (!sig) return es;
        let onAb = (): void => es.close();
        sig.addEventListener('abort', onAb, { once: true });
        return {
          get onopen() { return es.onopen; }, set onopen(f) { es.onopen = f; },
          get onerror() { return es.onerror; }, set onerror(f) { es.onerror = f; },
          addEventListener: (t, f) => es.addEventListener(t, f),
          close() { sig.removeEventListener('abort', onAb); es.close(); },
        };
      }
      return createFetchEventSource((i) => fx(p, i), {
        ...(lid && { lastEventId: lid }), ...(sig && { signal: sig }),
        ...(o.sseRetryMs !== undefined && { retryMs: o.sseRetryMs }), ...(o.sseMaxRetryMs !== undefined && { maxRetryMs: o.sseMaxRetryMs }),
      });
    },
    async fetchBlobObjectUrl(blobId: string, signal?: AbortSignal): Promise<string> {
      let id = blobId.trim();
      if (!id) throw new Error('blobId is required');
      let p = `/api/blobs/${encodeURIComponent(id)}`, r = await fx(p, { method: 'GET', ...(signal && { signal }) });
      if (!r.ok) throw await httpErr(r, `GET ${p}`);
      let b = await r.blob();
      if (signal?.aborted) throw abErr();
      return URL.createObjectURL(b);
    },
  });
}

let def: ImpClient | null = null;
/** Returns the lazily constructed same-origin cookie `ImpClient` used when none is injected. */
export const getDefaultImpClient = (): ImpClient => def ??= createImpClient();
