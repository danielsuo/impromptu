/**
 * Deterministic unit & repo-hygiene suite for `clients/web/core/host/client.ts` (`ImpClient`),
 * multi-store SSE cursor vector parsing/muxing (`ui/core/transports/{sse_worker,store}.ts`),
 * and the no-bare-`fetch('/api/...')` / `new EventSource('/api/...')` frontend gate (M1.4).
 */

import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import type { EventSourceLike, ImpHttpError } from '../core/host/client.ts';
import {
  createFetchEventSource,
  createImpClient,
  getDefaultImpClient,
  normalizeBaseUrl,
} from '../core/host/dist/client.js';
import type { MuxPort, SseClientMsg, SseWorkerMsg } from '../core/host/sse_worker.ts';
import {
  createSseMuxHub,
  formatCursorVector,
  parseCursorVector,
  parseLastEventId,
} from '../core/host/dist/sse_worker.js';
import type { InboundSyncEvent, SharedWorkerLike } from '../core/host/store.ts';
import { createStoreTransport } from '../core/host/dist/store.js';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const enc = new TextEncoder();
const tick = (): Promise<void> => new Promise((r) => setImmediate(r));
const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

async function waitFor(pred: () => boolean, label: string, timeoutMs = 1500): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (!pred()) {
    if (Date.now() >= deadline) throw new Error(`Timed out waiting for: ${label}`);
    await sleep(5);
  }
}

function makeControlledStream(): {
  stream: ReadableStream<Uint8Array>;
  push(chunk: string | Uint8Array): void;
  close(): void;
  error(err: unknown): void;
  readonly cancelled: boolean;
} {
  let ctrl: ReadableStreamDefaultController<Uint8Array> | null = null;
  let cancelled = false;
  let ended = false;
  const stream = new ReadableStream<Uint8Array>({
    start(c) { ctrl = c; },
    cancel() { cancelled = true; ended = true; },
  });
  return {
    stream,
    push(chunk) {
      if (ended || !ctrl) return;
      ctrl.enqueue(typeof chunk === 'string' ? enc.encode(chunk) : chunk);
    },
    close() {
      if (ended || !ctrl) return;
      ended = true;
      ctrl.close();
    },
    error(err) {
      if (ended || !ctrl) return;
      ended = true;
      ctrl.error(err);
    },
    get cancelled() { return cancelled; },
  };
}

class FakeEventSource implements EventSourceLike {
  readonly url: string;
  readonly lastEventId: string | undefined;
  onopen: ((ev: Event) => void) | null = null;
  onerror: ((ev: Event) => void) | null = null;
  closed = false;
  private readonly map = new Map<string, Array<(ev: MessageEvent) => void>>();

  constructor(url: string, lastEventId?: string) {
    this.url = url;
    this.lastEventId = lastEventId;
  }

  addEventListener(type: string, fn: (ev: MessageEvent) => void): void {
    const arr = this.map.get(type) ?? [];
    arr.push(fn);
    this.map.set(type, arr);
  }

  emit(type: string, payload: unknown, lastEventId = ''): void {
    const ev = new MessageEvent(type, { data: JSON.stringify(payload), lastEventId });
    for (const fn of this.map.get(type) ?? []) fn(ev);
  }

  close(): void {
    this.closed = true;
  }
}

function collectTsSources(dir: string, out: string[] = []): string[] {
  if (!existsSync(dir)) return out;
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    if (ent.name === 'dist' || ent.name === 'tests' || ent.name === 'node_modules') continue;
    const full = join(dir, ent.name);
    if (ent.isDirectory()) collectTsSources(full, out);
    else if (ent.isFile() && ent.name.endsWith('.ts') && !ent.name.endsWith('.d.ts')) out.push(full);
  }
  return out.sort();
}

function stripComments(src: string): string {
  // Replace comments with spaces (preserving newlines and string/template literals).
  let out = '';
  let i = 0;
  while (i < src.length) {
    const ch = src[i]!;
    const nx = src[i + 1];
    if (ch === "'" || ch === '"' || ch === '`') {
      const q = ch;
      out += ch;
      i += 1;
      while (i < src.length) {
        const c = src[i]!;
        out += c;
        i += 1;
        if (c === '\\' && i < src.length) { out += src[i]!; i += 1; continue; }
        if (c === q) break;
      }
      continue;
    }
    if (ch === '/' && nx === '/') {
      while (i < src.length && src[i] !== '\n') i += 1;
      continue;
    }
    if (ch === '/' && nx === '*') {
      i += 2;
      while (i < src.length && !(src[i] === '*' && src[i + 1] === '/')) {
        if (src[i] === '\n') out += '\n';
        i += 1;
      }
      i += 2;
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

describe('ImpClient (clients/web/core/host/client.ts)', () => {
  it('normalizes baseUrl across root, subpath, trailing slashes, and remote origins', async () => {
    const cases: ReadonlyArray<readonly [string, string, string]> = [
      ['', '', '/api/foo'],
      ['/', '', '/api/foo'],
      ['///', '', '/api/foo'],
      ['/imp', '/imp', '/imp/api/foo'],
      ['/imp/', '/imp', '/imp/api/foo'],
      ['/imp///', '/imp', '/imp/api/foo'],
      ['imp/', '/imp', '/imp/api/foo'],
      ['https://box.example.ts.net', 'https://box.example.ts.net', 'https://box.example.ts.net/api/foo'],
      ['https://box.example.ts.net/', 'https://box.example.ts.net', 'https://box.example.ts.net/api/foo'],
      ['https://box.example.ts.net/imp', 'https://box.example.ts.net/imp', 'https://box.example.ts.net/imp/api/foo'],
      ['https://box.example.ts.net/imp/', 'https://box.example.ts.net/imp', 'https://box.example.ts.net/imp/api/foo'],
    ];

    for (const [raw, expectedBase, expectedApi] of cases) {
      assert.equal(normalizeBaseUrl(raw), expectedBase, `normalizeBaseUrl(${JSON.stringify(raw)})`);
      const seen: string[] = [];
      const cl = createImpClient({
        baseUrl: raw,
        fetch: async (input) => {
          seen.push(String(input));
          return new Response(JSON.stringify({ ok: true }), { status: 200, headers: { 'content-type': 'application/json' } });
        },
      });
      assert.equal(cl.baseUrl, expectedBase);
      assert.equal(cl.resolveUrl('/api/foo'), expectedApi);
      assert.equal(cl.resolveUrl('api/foo'), expectedApi);
      assert.equal(cl.resolveUrl('//api/foo'), expectedApi);
      assert.equal(cl.resolveUrl('/api/foo?a=1&b=2'), `${expectedApi}?a=1&b=2`);
      assert.equal(cl.resolveUrl(''), expectedBase || '/');
      assert.equal(cl.resolveUrl('?view=chat'), `${expectedBase || '/'}?view=chat`);
      assert.equal(cl.resolveUrl('https://other.example/x'), 'https://other.example/x');
      assert.equal(cl.resolveUrl('blob:https://box.example.ts.net/1'), 'blob:https://box.example.ts.net/1');
      assert.equal(cl.isPluginAssetUrl(`${expectedBase}/plugin-assets/swarm/0123456789abcdef/index.js`), true);
      assert.equal(cl.isPluginAssetUrl(`${expectedBase}/plugin-assets/swarm/../secret.js`), false);
      assert.equal(cl.isPluginAssetUrl(`${expectedBase}/plugin-assets/swarm/%2e%2e/secret.js`), false);
      assert.equal(cl.isPluginAssetUrl(`${expectedBase}/plugin-assets/swarm//index.js`), false);
      assert.equal(cl.isPluginAssetUrl('https://evil.example/plugin-assets/swarm/index.js'), false);
      const data = await cl.json<{ ok: boolean }>('/api/foo');
      assert.deepEqual(data, { ok: true });
      assert.deepEqual(seen, [expectedApi]);
    }

    const sub = createImpClient({ baseUrl: '/imp' });
    assert.equal(sub.isPluginAssetUrl('/plugin-assets/swarm/index.js'), false);
    const remoteSub = createImpClient({ baseUrl: 'https://box.example.ts.net/imp/' });
    assert.equal(remoteSub.isPluginAssetUrl('/imp/plugin-assets/swarm/abc/index.js'), true);
    assert.equal(remoteSub.isPluginAssetUrl('/plugin-assets/swarm/abc/index.js'), false);
    assert.equal(getDefaultImpClient(), getDefaultImpClient());
    assert.equal(getDefaultImpClient().baseUrl, '');
  });

  it('preserves cookie same-origin + CSRF headers and withholds Bearer tokens from off-origin/escaped URLs', async () => {
    const cookieCalls: Array<{ url: string; init: RequestInit | undefined }> = [];
    const cookieCl = createImpClient({
      baseUrl: '/imp',
      fetch: async (u, init) => {
        cookieCalls.push({ url: String(u), init });
        return new Response('ok', { status: 200 });
      },
    });
    await cookieCl.fetch('/api/settings', { method: 'PATCH', headers: { 'x-csrf-token': 'tok-123' }, body: '{}' });
    assert.equal(cookieCalls[0]?.url, '/imp/api/settings');
    assert.equal(cookieCalls[0]?.init?.credentials, 'same-origin');
    assert.equal(new Headers(cookieCalls[0]?.init?.headers).get('x-csrf-token'), 'tok-123');
    assert.equal(new Headers(cookieCalls[0]?.init?.headers).get('authorization'), null);

    const bearerCalls: Array<{ url: string; auth: string | null; creds: RequestCredentials | undefined }> = [];
    const bearerCl = createImpClient({
      baseUrl: 'https://box.example.ts.net/imp',
      auth: { kind: 'bearer', getAccessToken: async () => 'secret-tok' },
      fetch: async (u, init) => {
        bearerCalls.push({
          url: String(u),
          auth: new Headers(init?.headers).get('authorization'),
          creds: init?.credentials,
        });
        return new Response('ok', { status: 200 });
      },
    });
    await bearerCl.fetch('/api/version');
    await bearerCl.fetch('https://box.example.ts.net/imp/api/version');
    await bearerCl.fetch('https://box.example.ts.net/imp/../other');
    await bearerCl.fetch('/../other');
    await bearerCl.fetch('https://box.example.ts.net/imp2/api/version');
    await bearerCl.fetch('https://evil.example/api/version');
    assert.deepEqual(bearerCalls, [
      { url: 'https://box.example.ts.net/imp/api/version', auth: 'Bearer secret-tok', creds: 'omit' },
      { url: 'https://box.example.ts.net/imp/api/version', auth: 'Bearer secret-tok', creds: 'omit' },
      { url: 'https://box.example.ts.net/imp/../other', auth: null, creds: 'omit' },
      { url: 'https://box.example.ts.net/imp/../other', auth: null, creds: 'omit' },
      { url: 'https://box.example.ts.net/imp2/api/version', auth: null, creds: 'omit' },
      { url: 'https://evil.example/api/version', auth: null, creds: 'omit' },
    ]);
  });

  it('runs single-flight 401 refresh across 5 concurrent requests and prevents retry loops on failure or repeat 401', async () => {
    // (a) 5 simultaneous 401s (including one whose 401 resolves after refresh finishes) -> 1 refresh, 1 replay each.
    let currentToken = 'stale-1';
    let refreshCalls = 0;
    let releaseRefresh!: (tok: string) => void;
    let authRequiredCount = 0;
    const attempts = new Map<string, string[]>();

    const cl = createImpClient({
      baseUrl: 'https://box.example.ts.net/imp',
      auth: {
        kind: 'bearer',
        getAccessToken: async (force) => {
          if (!force) return currentToken;
          refreshCalls += 1;
          const next = await new Promise<string>((r) => { releaseRefresh = r; });
          currentToken = next;
          return next;
        },
      },
      onAuthRequired: () => { authRequiredCount += 1; },
      fetch: async (input, init) => {
        const u = String(input);
        const auth = new Headers(init?.headers).get('authorization') ?? '';
        const list = attempts.get(u) ?? [];
        list.push(auth);
        attempts.set(u, list);
        if (auth === 'Bearer stale-1') {
          if (u.endsWith('/4')) await sleep(25);
          return new Response(JSON.stringify({ error: 'expired' }), { status: 401 });
        }
        return new Response(JSON.stringify({ url: u }), { status: 200 });
      },
    });

    const pending = Promise.all([0, 1, 2, 3, 4].map((i) => cl.json<{ url: string }>(`/api/item/${i}`)));
    await waitFor(() => refreshCalls === 1, 'single refresh started');
    await tick();
    releaseRefresh('fresh-2');
    const results = await pending;
    assert.equal(refreshCalls, 1, '5 concurrent 401s must trigger exactly 1 refresh');
    assert.equal(authRequiredCount, 0);
    assert.equal(results.length, 5);
    for (let i = 0; i < 5; i++) {
      const key = `https://box.example.ts.net/imp/api/item/${i}`;
      assert.deepEqual(attempts.get(key), ['Bearer stale-1', 'Bearer fresh-2']);
      assert.equal(results[i]?.url, key);
    }

    // (b) Refresh fails (throws) -> 1 refresh, 0 replays, 401 surfaced cleanly + single onAuthRequired.
    let failRefreshes = 0;
    let failFetches = 0;
    let failAuthNotifies = 0;
    const failCl = createImpClient({
      auth: {
        kind: 'bearer',
        getAccessToken: async (force) => {
          if (!force) return 'stale';
          failRefreshes += 1;
          await sleep(10);
          throw new Error('revoked');
        },
      },
      onAuthRequired: () => { failAuthNotifies += 1; },
      fetch: async () => {
        failFetches += 1;
        return new Response(JSON.stringify({ error: 'unauthorized' }), { status: 401 });
      },
    });
    const failRes = await Promise.all([failCl.fetch('/api/a'), failCl.fetch('/api/b'), failCl.fetch('/api/c')]);
    assert.deepEqual(failRes.map((r) => r.status), [401, 401, 401]);
    assert.equal(failRefreshes, 1);
    assert.equal(failFetches, 3, 'failed refresh must not replay requests');
    assert.equal(failAuthNotifies, 1);

    // (c) Replayed request still returns 401 -> stops after 1 replay (no infinite loop).
    let loopRefreshes = 0;
    let loopFetches = 0;
    let loopNotifies = 0;
    const loopCl = createImpClient({
      auth: {
        kind: 'bearer',
        getAccessToken: async (force) => {
          if (force) loopRefreshes += 1;
          return force ? 'still-bad' : 'old-bad';
        },
      },
      onAuthRequired: () => { loopNotifies += 1; },
      fetch: async () => {
        loopFetches += 1;
        return new Response(JSON.stringify({ error: 'still denied' }), { status: 401 });
      },
    });
    await assert.rejects(
      () => loopCl.json('/api/version'),
      (err: unknown) => {
        const e = err as ImpHttpError;
        return e.name === 'AuthRequiredError' && e.status === 401 && e.code === 'auth_required';
      },
    );
    assert.equal(loopRefreshes, 1);
    assert.equal(loopFetches, 2);
    assert.equal(loopNotifies, 1);

    // (d) Cookie mode optional refreshSession() single-flight.
    let cookieRefreshes = 0;
    let cookieValid = false;
    const cookieRefreshCl = createImpClient({
      auth: {
        kind: 'cookie',
        refreshSession: async () => {
          cookieRefreshes += 1;
          await sleep(10);
          cookieValid = true;
          return true;
        },
      },
      fetch: async () => new Response(cookieValid ? 'ok' : 'no', { status: cookieValid ? 200 : 401 }),
    });
    const cRes = await Promise.all([cookieRefreshCl.fetch('/api/x'), cookieRefreshCl.fetch('/api/y')]);
    assert.deepEqual(cRes.map((r) => r.status), [200, 200]);
    assert.equal(cookieRefreshes, 1);
  });

  it('streams SSE over fetch with Bearer + Last-Event-ID, chunk splits, CRLF/LF, comments, retry, and immediate close', async () => {
    const requests: Array<{ url: string; auth: string | null; lastId: string | null; signal: AbortSignal | undefined; at: number }> = [];
    const s1 = makeControlledStream();
    const s2 = makeControlledStream();
    let callIdx = 0;

    const cl = createImpClient({
      baseUrl: 'https://box.example.ts.net/imp/',
      auth: { kind: 'bearer', getAccessToken: async () => 'sse-token' },
      sseRetryMs: 500,
      fetch: async (input, init) => {
        const h = new Headers(init?.headers);
        requests.push({
          url: String(input),
          auth: h.get('authorization'),
          lastId: h.get('last-event-id'),
          signal: init?.signal ?? undefined,
          at: Date.now(),
        });
        const cur = callIdx++ === 0 ? s1 : s2;
        return new Response(cur.stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      },
    });

    const got: Array<{ type: string; data: string; id: string }> = [];
    let opens = 0;
    let errors = 0;
    const es = cl.openSse('/api/events?stores=alpha,beta', { lastEventId: 'alpha.u1.0@1,beta.u2.0@1' });
    es.onopen = () => { opens += 1; };
    es.onerror = () => { errors += 1; };
    for (const t of ['store_event', 'message']) {
      es.addEventListener(t, (ev) => got.push({ type: t, data: String(ev.data), id: ev.lastEventId }));
    }

    await waitFor(() => opens === 1, 'first SSE open');
    assert.equal(requests[0]?.url, 'https://box.example.ts.net/imp/api/events?stores=alpha,beta');
    assert.equal(requests[0]?.auth, 'Bearer sse-token');
    assert.equal(requests[0]?.lastId, 'alpha.u1.0@1,beta.u2.0@1');

    // BOM, keepalive comment, retry directive (plus invalid retry ignored), CRLF split across chunks,
    // multi-line data, and multi-byte UTF-8 split across chunks.
    s1.push('\uFEFF: keepalive\r\nretry: 20\nretry: notanumber\n\n');
    s1.push('id: alpha.u1.1@1,be');
    s1.push('ta.u2.0@1\r');
    s1.push('\nevent: store_event\r\ndata: line1\r\ndata: line2\r');
    s1.push('\n\r\n');
    // NUL in id is ignored; default event type is 'message'; split UTF-8 'é' (0xC3 0xA9).
    s1.push('id: bad\0id\ndata: caf');
    s1.push(new Uint8Array([0xc3]));
    s1.push(new Uint8Array([0xa9, 0x0a, 0x0a]));
    // Legacy scalar id on complete frame, followed by an incomplete frame whose id must NOT commit.
    s1.push('id: 42\nevent: store_event\ndata: {"seq":42}\n\n');
    s1.push('id: 999\nevent: store_event\ndata: {"partial":true}');

    await waitFor(() => got.length === 3, '3 complete SSE frames');
    assert.deepEqual(got, [
      { type: 'store_event', data: 'line1\nline2', id: 'alpha.u1.1@1,beta.u2.0@1' },
      { type: 'message', data: 'café', id: 'alpha.u1.1@1,beta.u2.0@1' },
      { type: 'store_event', data: '{"seq":42}', id: '42' },
    ]);

    // Close stream 1 -> reconnects after retry: 20ms (not 500ms) carrying committed id '42' (not '999').
    const dropAt = Date.now();
    s1.close();
    await waitFor(() => opens === 2, 'second SSE open after reconnect');
    assert.equal(errors, 1);
    assert.equal(requests[1]?.lastId, '42');
    assert.ok((requests[1]!.at - dropAt) < 400, `expected retry:20 directive to override 500ms, took ${requests[1]!.at - dropAt}ms`);

    // Immediate abort + reader cancellation on .close().
    const sig2 = requests[1]?.signal;
    assert.equal(sig2?.aborted, false);
    es.close();
    assert.equal(sig2?.aborted, true, 'AbortController must abort synchronously on close()');
    await waitFor(() => s2.cancelled, 'ReadableStream reader cancelled on close()');
    await sleep(40);
    assert.equal(requests.length, 2, 'no reconnect after close()');
    assert.equal(errors, 1, 'close() must not fire onerror');

    // Non-retryable 401 closes without reconnecting.
    let unauthCalls = 0;
    let unauthErrs = 0;
    const es401 = createFetchEventSource(async () => {
      unauthCalls += 1;
      return new Response('', { status: 401 });
    }, { retryMs: 10 });
    es401.onerror = () => { unauthErrs += 1; };
    await waitFor(() => unauthErrs === 1, '401 SSE error');
    await sleep(35);
    assert.equal(unauthCalls, 1);
  });

  it('uses native/injected EventSource in cookie mode without custom Last-Event-ID and aborts via signal', () => {
    const opened: FakeEventSource[] = [];
    const cl = createImpClient({
      baseUrl: '/imp',
      createEventSource: (u) => { const s = new FakeEventSource(u); opened.push(s); return s; },
    });
    const ac = new AbortController();
    const es = cl.openSse('/api/events', { signal: ac.signal });
    assert.equal(opened.length, 1);
    assert.equal(opened[0]?.url, '/imp/api/events');
    assert.equal(opened[0]?.closed, false);
    ac.abort();
    assert.equal(opened[0]?.closed, true);
    es.close();
  });

  it('fetches authenticated blob object URLs and rejects invalid/error/aborted requests', async () => {
    const seen: Array<{ url: string; auth: string | null }> = [];
    const cl = createImpClient({
      baseUrl: 'https://box.example.ts.net/imp',
      auth: { kind: 'bearer', getAccessToken: async () => 'blob-tok' },
      fetch: async (input, init) => {
        seen.push({ url: String(input), auth: new Headers(init?.headers).get('authorization') });
        if (String(input).endsWith('/missing')) return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
        return new Response(new Uint8Array([137, 80, 78, 71]), { status: 200, headers: { 'content-type': 'image/png' } });
      },
    });
    const objUrl = await cl.fetchBlobObjectUrl('sha256:abc 1');
    try {
      assert.ok(objUrl.startsWith('blob:'), `expected blob: URL, got ${objUrl}`);
    } finally {
      URL.revokeObjectURL(objUrl);
    }
    assert.deepEqual(seen[0], {
      url: 'https://box.example.ts.net/imp/api/blobs/sha256%3Aabc%201',
      auth: 'Bearer blob-tok',
    });
    await assert.rejects(() => cl.fetchBlobObjectUrl('   '), /blobId is required/);
    await assert.rejects(
      () => cl.fetchBlobObjectUrl('missing'),
      (e: unknown) => (e as ImpHttpError).status === 404,
    );
    const ac = new AbortController();
    ac.abort();
    await assert.rejects(() => cl.fetchBlobObjectUrl('abc', ac.signal), { name: 'AbortError' });
  });

  it('deduplicates concurrent GET json() calls with isolated results, per-caller abort, and error eviction', async () => {
    const calls: Array<{ url: string; method: string; signal: AbortSignal; headers: Headers; cache: RequestCache | undefined }> = [];
    const pending: Array<{ resolve: (r: Response) => void; reject: (e: unknown) => void }> = [];
    const cl = createImpClient({
      baseUrl: '/imp',
      fetch: (input, init) => {
        const signal = init?.signal as AbortSignal;
        calls.push({
          url: String(input),
          method: init?.method ?? 'GET',
          signal,
          headers: new Headers(init?.headers),
          cache: init?.cache,
        });
        return new Promise<Response>((resolve, reject) => {
          signal?.addEventListener('abort', () => reject(Object.assign(new Error('Aborted'), { name: 'AbortError' })), { once: true });
          pending.push({ resolve, reject });
        });
      },
    });

    // (a) Overlapping identical GETs (incl. normalized path/header case & explicit GET) -> 1 fetch + clone isolation + post-settle eviction.
    const countCallerListeners = () => {
      const watched = new WeakSet<AbortSignal>();
      const listeners = new Map<AbortSignal, Set<EventListenerOrEventListenerObject>>();
      const origAdd = AbortSignal.prototype.addEventListener;
      const origRem = AbortSignal.prototype.removeEventListener;
      AbortSignal.prototype.addEventListener = function (type, listener, opts) {
        if (type === 'abort' && listener && watched.has(this)) {
          let set = listeners.get(this);
          if (!set) listeners.set(this, set = new Set());
          set.add(listener);
        }
        return origAdd.call(this, type, listener, opts);
      };
      AbortSignal.prototype.removeEventListener = function (type, listener, opts) {
        if (type === 'abort' && listener && watched.has(this)) listeners.get(this)?.delete(listener);
        return origRem.call(this, type, listener, opts);
      };
      return {
        make(): AbortController { const c = new AbortController(); watched.add(c.signal); return c; },
        active(...cs: AbortController[]): number { return cs.reduce((n, c) => n + (listeners.get(c.signal)?.size ?? 0), 0); },
        restore() {
          AbortSignal.prototype.addEventListener = origAdd;
          AbortSignal.prototype.removeEventListener = origRem;
        },
      };
    };

    const tracker = countCallerListeners();
    try {
      const s1 = tracker.make();
      const s2 = tracker.make();
      const p1 = cl.json<{ items: number[]; nested: { ok: boolean } }>('/api/tasks', {
        signal: s1.signal,
        headers: { 'X-View': 'board', Accept: 'application/json' },
      });
      const p2 = cl.json<{ items: number[]; nested: { ok: boolean } }>('api/tasks', {
        method: 'get',
        signal: s2.signal,
        headers: { accept: 'application/json', 'x-view': 'board' },
      });
      const p3 = cl.json<{ items: number[]; nested: { ok: boolean } }>('/api/tasks', {
        headers: { 'x-view': 'board' },
      });
      await waitFor(() => calls.length === 1, 'coalesced single GET fetch');
      assert.equal(calls.length, 1);
      assert.equal(calls[0]?.url, '/imp/api/tasks');
      assert.equal(tracker.active(s1, s2), 2);
      pending.shift()!.resolve(new Response(JSON.stringify({ items: [1, 2], nested: { ok: true } }), { status: 200 }));
      const [r1, r2, r3] = await Promise.all([p1, p2, p3]);
      assert.deepEqual(r1, { items: [1, 2], nested: { ok: true } });
      assert.deepEqual(r2, { items: [1, 2], nested: { ok: true } });
      assert.deepEqual(r3, { items: [1, 2], nested: { ok: true } });
      r1.items.push(99);
      r1.nested.ok = false;
      assert.deepEqual(r2, { items: [1, 2], nested: { ok: true } }, 'sibling caller result must stay isolated');
      assert.deepEqual(r3, { items: [1, 2], nested: { ok: true } });
      assert.equal(tracker.active(s1, s2), 0, 'all caller abort listeners removed on settle');

      // Sequential GET after settlement issues a fresh fetch (entry evicted).
      const pNext = cl.json<{ seq: number }>('/api/tasks', { headers: { 'x-view': 'board' } });
      await waitFor(() => calls.length === 2, 'fresh GET after settle');
      pending.shift()!.resolve(new Response(JSON.stringify({ seq: 2 }), { status: 200 }));
      assert.deepEqual(await pNext, { seq: 2 });

      // (b) Already-aborted signal rejects immediately without starting or joining a fetch.
      const preAborted = tracker.make();
      preAborted.abort();
      await assert.rejects(() => cl.json('/api/tasks', { signal: preAborted.signal }), { name: 'AbortError' });
      assert.equal(calls.length, 2);
      assert.equal(tracker.active(preAborted), 0);

      // (c) Partial abort: 1 of 2 callers aborts -> only caller A rejects; fetch stays alive for caller B.
      const partA = tracker.make();
      const partB = tracker.make();
      const pa = cl.json<{ v: string }>('/api/partial', { signal: partA.signal });
      const pb = cl.json<{ v: string }>('/api/partial', { signal: partB.signal });
      await waitFor(() => calls.length === 3, 'partial abort shared fetch');
      await assert.rejects(() => cl.json('/api/partial', { signal: preAborted.signal }), { name: 'AbortError' });
      partA.abort();
      await assert.rejects(() => pa, { name: 'AbortError' });
      assert.equal(calls[2]?.signal.aborted, false, 'underlying fetch must stay alive for remaining caller');
      assert.equal(tracker.active(partA), 0);
      pending.shift()!.resolve(new Response(JSON.stringify({ v: 'ok' }), { status: 200 }));
      assert.deepEqual(await pb, { v: 'ok' });
      assert.equal(tracker.active(partA, partB), 0, 'listeners cleaned after partial abort + resolve');

      // (d) All callers abort -> underlying fetch aborts immediately, entry evicted, listeners cleaned, retry fetches fresh.
      const allA = tracker.make();
      const allB = tracker.make();
      const aa = cl.json('/api/cancel-all', { signal: allA.signal });
      const ab = cl.json('/api/cancel-all', { signal: allB.signal });
      await waitFor(() => calls.length === 4, 'all-abort shared fetch');
      allA.abort();
      assert.equal(calls[3]?.signal.aborted, false);
      allB.abort();
      assert.equal(calls[3]?.signal.aborted, true, 'last caller abort must abort underlying fetch');
      await assert.rejects(() => aa, { name: 'AbortError' });
      await assert.rejects(() => ab, { name: 'AbortError' });
      pending.shift();
      assert.equal(tracker.active(allA, allB), 0, 'zero listener leak after all callers abort');

      const retryAfterAbort = cl.json<{ fresh: boolean }>('/api/cancel-all');
      await waitFor(() => calls.length === 5, 'fresh fetch after all-abort');
      pending.shift()!.resolve(new Response(JSON.stringify({ fresh: true }), { status: 200 }));
      assert.deepEqual(await retryAfterAbort, { fresh: true });

      // (e) Error non-stickiness (HTTP error and network rejection reject all joiners and evict immediately).
      const errSig = tracker.make();
      const e1 = cl.json('/api/flaky', { signal: errSig.signal });
      const e2 = cl.json('/api/flaky');
      await waitFor(() => calls.length === 6, 'flaky initial fetch');
      pending.shift()!.resolve(new Response(JSON.stringify({ error: 'boom', code: 'temp' }), { status: 503 }));
      await assert.rejects(() => e1, (e: unknown) => (e as ImpHttpError).status === 503 && (e as ImpHttpError).code === 'temp');
      await assert.rejects(() => e2, (e: unknown) => (e as ImpHttpError).status === 503);
      assert.equal(tracker.active(errSig), 0);

      const n1 = cl.json('/api/flaky');
      const n2 = cl.json('/api/flaky');
      await waitFor(() => calls.length === 7, 'flaky network error retry');
      pending.shift()!.reject(new TypeError('network down'));
      await assert.rejects(() => n1, /network down/);
      await assert.rejects(() => n2, /network down/);

      const recovered = cl.json<{ ok: number }>('/api/flaky');
      await waitFor(() => calls.length === 8, 'flaky recovery retry');
      pending.shift()!.resolve(new Response(JSON.stringify({ ok: 1 }), { status: 200 }));
      assert.deepEqual(await recovered, { ok: 1 });
    } finally {
      tracker.restore();
    }
  });

  it('fences single-flight GET dedup across no-store/reload, mutations, 401 refresh, headers, store_id, and clients', async () => {
    let seq = 0;
    const gates: Array<() => void> = [];
    const makeFetch = () => async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
      const id = ++seq;
      await new Promise<void>((r) => gates.push(r));
      return new Response(
        JSON.stringify({ id, url: String(input), method: init?.method ?? 'GET', auth: new Headers(init?.headers).get('authorization') }),
        { status: 200 },
      );
    };
    const flushAll = async (expected: number, maxWave?: number): Promise<void> => {
      let drained = 0;
      while (drained < expected) {
        const want = Math.min(expected - drained, maxWave !== undefined ? 4 : expected);
        await waitFor(() => gates.length >= want, `expected >=${want} in-flight fetches (${drained}/${expected})`);
        if (maxWave !== undefined) assert.ok(gates.length <= maxWave, `in-flight ${gates.length} > cap ${maxWave}`);
        while (gates.length) { gates.shift()!(); drained += 1; }
      }
      assert.equal(drained, expected);
    };

    const cl = createImpClient({ fetch: makeFetch() });

    // (a) cache: 'no-store' / 'reload' and non-GET / body requests never coalesce.
    const ns = Promise.all([
      cl.json<{ id: number }>('/api/live', { cache: 'no-store' }),
      cl.json<{ id: number }>('/api/live', { cache: 'no-store' }),
      cl.json<{ id: number }>('/api/live', { cache: 'reload' }),
      cl.json<{ id: number }>('/api/live', { cache: 'reload' }),
      cl.json<{ id: number }>('/api/live', { method: 'POST', body: '{}' }),
      cl.json<{ id: number }>('/api/live', { method: 'POST', body: '{}' }),
    ]);
    await flushAll(6);
    assert.equal(new Set((await ns).map((r) => r.id)).size, 6);

    // (b) Distinct ?store= / ?store_id=, Authorization, conditional/range/custom headers, credentials, and separate clients never coalesce.
    const cl2 = createImpClient({ fetch: makeFetch() });
    const scoped = Promise.all([
      cl.json<{ id: number }>('/api/feed?store=alpha'),
      cl.json<{ id: number }>('/api/feed?store=beta'),
      cl.json<{ id: number }>('/api/feed?store_id=alpha'),
      cl.json<{ id: number }>('/api/feed?store=alpha', { headers: { Authorization: 'Bearer user-a' } }),
      cl.json<{ id: number }>('/api/feed?store=alpha', { headers: { Authorization: 'Bearer user-b' } }),
      cl.json<{ id: number }>('/api/feed?store=alpha', { headers: { 'If-None-Match': 'W/"1"' } }),
      cl.json<{ id: number }>('/api/feed?store=alpha', { headers: { 'If-None-Match': 'W/"2"' } }),
      cl.json<{ id: number }>('/api/feed?store=alpha', { headers: { Range: 'bytes=0-99' } }),
      cl.json<{ id: number }>('/api/feed?store=alpha', { credentials: 'include' }),
      cl2.json<{ id: number }>('/api/feed?store=alpha'),
    ]);
    // In-tab read semaphore caps `cl` at <=4 concurrent origin reads (+1 for `cl2` + 1 bypass `Range` header = <=6).
    await flushAll(10, 6);
    assert.equal(new Set((await scoped).map((r) => r.id)).size, 10);

    // (c) Non-GET mutation fences pre-mutation in-flight GET from being joined by post-mutation GET.
    const preGet = cl.json<{ id: number }>('/api/settings');
    await waitFor(() => gates.length === 1, 'pre-mutation GET started');
    const mut = cl.json<{ id: number }>('/api/settings', { method: 'PATCH', body: '{"theme":"dark"}' });
    await waitFor(() => gates.length === 2, 'PATCH started');
    const postGet = cl.json<{ id: number }>('/api/settings');
    await waitFor(() => gates.length === 3, 'post-mutation GET must not join stale pre-mutation GET');
    const releasePre = gates.shift()!;
    const releaseMut = gates.shift()!;
    const releasePost = gates.shift()!;
    releaseMut();
    await mut;
    releasePre();
    releasePost();
    const [preRes, postRes] = await Promise.all([preGet, postGet]);
    assert.notEqual(preRes.id, postRes.id);

    // (d) 401 auth-refresh rotation fences pre-refresh in-flight GET across both cookie and bearer clients.
    let sessionGen = 1;
    let releaseSettings1!: () => void;
    let settingsFetches = 0;
    const cookieCl = createImpClient({
      auth: {
        kind: 'cookie',
        refreshSession: async () => { sessionGen = 2; return true; },
      },
      fetch: async (input) => {
        const u = String(input);
        if (u === '/api/other' && sessionGen === 1) return new Response('{}', { status: 401 });
        if (u === '/api/other') return new Response(JSON.stringify({ gen: sessionGen }), { status: 200 });
        const myGen = sessionGen;
        const n = ++settingsFetches;
        if (n === 1) await new Promise<void>((r) => { releaseSettings1 = r; });
        return new Response(JSON.stringify({ gen: myGen, n }), { status: 200 });
      },
    });
    const staleGet = cookieCl.json<{ gen: number; n: number }>('/api/settings');
    await waitFor(() => settingsFetches === 1, 'pre-refresh GET in flight');
    assert.deepEqual(await cookieCl.json<{ gen: number }>('/api/other'), { gen: 2 });
    const freshGet = await cookieCl.json<{ gen: number; n: number }>('/api/settings');
    assert.deepEqual(freshGet, { gen: 2, n: 2 }, 'post-refresh GET must not reuse pre-refresh flight');
    releaseSettings1();
    assert.deepEqual(await staleGet, { gen: 1, n: 1 });

    // Coalesced bearer GET hitting 401 refreshes once and serves refreshed payload to both callers, while post-refresh GET fetches fresh.
    let tok = 'tok-1';
    let refreshes = 0;
    let bearerCalls = 0;
    const bearerCl = createImpClient({
      baseUrl: 'https://box.example.ts.net',
      auth: {
        kind: 'bearer',
        getAccessToken: async (force) => {
          if (force) { refreshes += 1; tok = 'tok-2'; }
          return tok;
        },
      },
      fetch: async (_input, init) => {
        bearerCalls += 1;
        const a = new Headers(init?.headers).get('authorization');
        if (a === 'Bearer tok-1') return new Response('{}', { status: 401 });
        return new Response(JSON.stringify({ auth: a, call: bearerCalls }), { status: 200 });
      },
    });
    const [b1, b2] = await Promise.all([
      bearerCl.json<{ auth: string; call: number }>('/api/me'),
      bearerCl.json<{ auth: string; call: number }>('/api/me'),
    ]);
    assert.equal(refreshes, 1);
    assert.equal(bearerCalls, 2);
    assert.deepEqual(b1, { auth: 'Bearer tok-2', call: 2 });
    assert.deepEqual(b2, { auth: 'Bearer tok-2', call: 2 });
  });

  it('initiates cookie-mode and non-own fetch/json & last-caller abort synchronously while gating bearer/refresh and sync throws', async () => {
    type Rec = { url: string; method: string; auth: string | null; aborted: boolean; resolve: (r: Response) => void };
    const reqs: Rec[] = [];
    let onSyncFetch: (() => void) | null = null;
    const syncTrackFetch: typeof fetch = (input, init) => new Promise<Response>((resolve) => {
      const rec: Rec = {
        url: String(input),
        method: (init?.method ?? 'GET').toUpperCase(),
        auth: new Headers(init?.headers).get('authorization'),
        aborted: Boolean(init?.signal?.aborted),
        resolve,
      };
      init?.signal?.addEventListener('abort', () => { rec.aborted = true; }, { once: true });
      reqs.push(rec);
      onSyncFetch?.();
    });

    // (a) Cookie-mode fetch & json initiate synchronously (0 pre-fetch microtask) and fire abort synchronously.
    const cl = createImpClient({ fetch: syncTrackFetch });
    const fAc = new AbortController();
    const fp = cl.fetch('/api/sync-fx', { signal: fAc.signal });
    assert.equal(reqs.length, 1, 'cookie client.fetch must invoke fetch synchronously');
    assert.equal(reqs[0]!.aborted, false);
    fAc.abort();
    assert.equal(reqs[0]!.aborted, true, 'cookie client.fetch abort must propagate synchronously');
    await assert.rejects(() => fp, { name: 'AbortError' });

    const jAc1 = new AbortController();
    const jAc2 = new AbortController();
    const jp1 = cl.json<{ ok: number }>('/api/sync-sf', { signal: jAc1.signal });
    const jp2 = cl.json<{ ok: number }>('/api/sync-sf', { signal: jAc2.signal });
    assert.equal(reqs.length, 2, 'cookie single-flight client.json must invoke 1 fetch synchronously');
    jAc1.abort();
    assert.equal(reqs[1]!.aborted, false, 'first caller sync abort must not abort shared fetch');
    jAc2.abort();
    assert.equal(reqs[1]!.aborted, true, 'last caller sync abort must abort shared fetch synchronously');
    await assert.rejects(() => jp1, { name: 'AbortError' });
    await assert.rejects(() => jp2, { name: 'AbortError' });

    // Immediate same-turn retry after sync all-abort dispatches a fresh sync fetch; no-store & POST also start sync.
    const jpRetry = cl.json<{ ok: number }>('/api/sync-sf');
    assert.equal(reqs.length, 3, 'all-abort must evict single-flight entry synchronously');
    const jpNs = cl.json<{ ok: number }>('/api/sync-sf', { cache: 'no-store' });
    assert.equal(reqs.length, 4, 'cookie no-store client.json must start fetch synchronously');
    const jpPost = cl.json<{ ok: number }>('/api/sync-sf', { method: 'POST', body: '{}' });
    assert.equal(reqs.length, 5, 'cookie POST client.json must start fetch synchronously');
    for (let idx = 2; idx <= 4; idx += 1) reqs[idx]!.resolve(new Response('{"ok":1}', { status: 200 }));
    assert.deepEqual(await Promise.all([jpRetry, jpNs, jpPost]), [{ ok: 1 }, { ok: 1 }, { ok: 1 }]);

    // Re-entrant caller abort fired synchronously inside o.fetch rejects, aborts underlying signal, and evicts sf.
    const reAc = new AbortController();
    onSyncFetch = () => { onSyncFetch = null; reAc.abort(); };
    const reP = cl.json('/api/reentrant', { signal: reAc.signal });
    assert.equal(reqs.length, 6);
    assert.equal(reqs[5]!.aborted, true);
    await assert.rejects(() => reP, { name: 'AbortError' });

    // (b) Bearer own-origin waits for async token (respects abort during wait & coalesces), while non-own runs synchronously.
    let releaseTok!: (t: string) => void;
    const bearer = createImpClient({
      baseUrl: 'https://box.example.ts.net/imp',
      auth: { kind: 'bearer', getAccessToken: () => new Promise<string>((r) => { releaseTok = r; }) },
      fetch: syncTrackFetch,
    });
    const extAc1 = new AbortController();
    const extAc2 = new AbortController();
    const ext1 = bearer.json('/api/ext', { signal: extAc1.signal });
    assert.equal(reqs.length, 6, 'own bearer GET must await getAccessToken');
    const off1 = bearer.json('https://other.example/pub', { signal: extAc2.signal });
    const off2 = bearer.json('https://other.example/pub', { signal: extAc2.signal });
    assert.equal(reqs.length, 7, 'non-own GET on bearer client must initiate and coalesce synchronously');
    assert.equal(reqs[6]!.auth, null);
    extAc2.abort();
    assert.equal(reqs[6]!.aborted, true, 'non-own sync abort must propagate synchronously');
    await assert.rejects(() => off1, { name: 'AbortError' });
    await assert.rejects(() => off2, { name: 'AbortError' });

    // Abort own bearer caller while awaiting getAccessToken -> 0 own fetches fired.
    extAc1.abort();
    releaseTok('tok-a');
    await assert.rejects(() => ext1, { name: 'AbortError' });
    assert.equal(reqs.length, 7, 'caller aborted during bearer prep must not invoke fetch');

    // Concurrent own bearer GETs coalesce with matching token.
    const tokGates: Array<(t: string) => void> = [];
    const bearer2 = createImpClient({
      baseUrl: 'https://box.example.ts.net',
      auth: { kind: 'bearer', getAccessToken: () => new Promise<string>((r) => tokGates.push(r)) },
      fetch: syncTrackFetch,
    });
    const bg1 = bearer2.json<{ v: number }>('/api/b');
    const bg2 = bearer2.json<{ v: number }>('/api/b');
    assert.equal(reqs.length, 7);
    assert.equal(tokGates.length, 2);
    for (const g of tokGates) g('tok-shared');
    await waitFor(() => reqs.length === 8, 'coalesced bearer fetch');
    assert.equal(reqs[7]!.auth, 'Bearer tok-shared');
    reqs[7]!.resolve(new Response('{"v":7}', { status: 200 }));
    assert.deepEqual(await Promise.all([bg1, bg2]), [{ v: 7 }, { v: 7 }]);

    // (c) Cookie client with active 401 refresh (`inf`) gates own GETs until refresh settles, then resumes sync fast path.
    let releaseRefresh!: (ok: boolean) => void;
    const refreshing = createImpClient({
      baseUrl: 'https://box.example.ts.net',
      auth: { kind: 'cookie', refreshSession: () => new Promise<boolean>((r) => { releaseRefresh = r; }) },
      fetch: syncTrackFetch,
    });
    const r401 = refreshing.fetch('/api/trigger');
    assert.equal(reqs.length, 9, 'pre-refresh cookie fetch is synchronous');
    reqs[8]!.resolve(new Response('{}', { status: 401 }));
    await waitFor(() => typeof releaseRefresh === 'function', '401 refresh started');

    const waitAbort = new AbortController();
    const gatedAbort = refreshing.json('/api/during', { signal: waitAbort.signal });
    const gated1 = refreshing.json<{ ok: boolean }>('/api/during');
    const gated2 = refreshing.json<{ ok: boolean }>('/api/during');
    assert.equal(reqs.length, 9, 'own cookie GETs during active 401 refresh must await inf');
    const offDuring = refreshing.fetch('https://other.example/ping');
    assert.equal(reqs.length, 10, 'non-own fetch during active 401 refresh stays synchronous');
    reqs[9]!.resolve(new Response('pong', { status: 200 }));
    await offDuring;

    waitAbort.abort();
    releaseRefresh(true);
    await assert.rejects(() => gatedAbort, { name: 'AbortError' });
    await waitFor(() => reqs.length === 12, 'retry + 1 coalesced post-refresh GET');
    for (const r of reqs.slice(10, 12)) r.resolve(new Response('{"ok":true}', { status: 200 }));
    assert.equal((await r401).status, 200);
    assert.deepEqual(await Promise.all([gated1, gated2]), [{ ok: true }, { ok: true }]);

    const postInf = refreshing.json<{ ok: boolean }>('/api/after-inf');
    assert.equal(reqs.length, 13, 'cookie client resumes synchronous initiation after inf settles');
    reqs[12]!.resolve(new Response('{"ok":true}', { status: 200 }));
    assert.deepEqual(await postInf, { ok: true });

    // (d) Already-aborted signal & synchronous throw in o.fetch never throw synchronously and never leak sf or mi.
    const dead = new AbortController();
    dead.abort();
    let throwNext = false;
    let throwCalls = 0;
    const throwCl = createImpClient({
      fetch: () => {
        throwCalls += 1;
        if (throwNext) {
          throwNext = false;
          throw new Error('sync-fetch-boom');
        }
        return Promise.resolve(new Response(JSON.stringify({ n: throwCalls }), { status: 200 }));
      },
    });
    const deadFx = throwCl.fetch('/api/x', { signal: dead.signal });
    const deadJson = throwCl.json('/api/x', { signal: dead.signal });
    assert.equal(throwCalls, 0);
    await assert.rejects(() => deadFx, { name: 'AbortError' });
    await assert.rejects(() => deadJson, { name: 'AbortError' });

    throwNext = true;
    const syncFailJson = throwCl.json('/api/throw-sf');
    const syncRecover1 = throwCl.json<{ n: number }>('/api/throw-sf');
    const syncRecover2 = throwCl.json<{ n: number }>('/api/throw-sf');
    await assert.rejects(() => syncFailJson, /sync-fetch-boom/);
    assert.deepEqual(await Promise.all([syncRecover1, syncRecover2]), [{ n: 2 }, { n: 2 }]);

    throwNext = true;
    const syncFailMut = throwCl.fetch('/api/throw-mut', { method: 'POST', body: '{}' });
    const postMut1 = throwCl.json<{ n: number }>('/api/after-mut');
    const postMut2 = throwCl.json<{ n: number }>('/api/after-mut');
    await assert.rejects(() => syncFailMut, /sync-fetch-boom/);
    assert.deepEqual(await Promise.all([postMut1, postMut2]), [{ n: 4 }, { n: 4 }]);
  });
});

describe('Multi-store SSE cursor vectors & StoreTransport ImpClient wiring', () => {
  it('parses and formats multi-store cursor vectors and legacy scalar Last-Event-ID', () => {
    const vec = formatCursorVector([
      { storeId: 'zeta', storeUid: 'uz', sinceSeq: 3, schemaVersion: 2 },
      { storeId: 'alpha.team', storeUid: 'ua', sinceSeq: 9, schemaVersion: 1 },
    ]);
    assert.equal(vec, 'alpha.team.ua.9@1,zeta.uz.3@2');
    assert.deepEqual(parseCursorVector(vec), [
      { storeId: 'alpha.team', storeUid: 'ua', sinceSeq: 9, schemaVersion: 1 },
      { storeId: 'zeta', storeUid: 'uz', sinceSeq: 3, schemaVersion: 2 },
    ]);
    assert.deepEqual(parseLastEventId('alpha.ua.4'), {
      cursors: [{ storeId: 'alpha', storeUid: 'ua', sinceSeq: 4 }],
    });
    assert.deepEqual(parseLastEventId('  17 '), { sinceSeq: 17, cursors: [] });
    assert.deepEqual(parseLastEventId(''), { cursors: [] });
    assert.deepEqual(parseLastEventId('bad.onlytwo'), { cursors: [] });
    assert.deepEqual(parseLastEventId('a.u.notnum@1'), { cursors: [] });
    assert.deepEqual(parseLastEventId('a.u.1@bad'), { cursors: [] });
  });

  it('applies init baseUrl, tracks multi-store SSE lastEventId vectors, and forwards Last-Event-ID on reopen', () => {
    const streams: FakeEventSource[] = [];
    const hub = createSseMuxHub({
      heartbeatMs: 0,
      createEventSource: (u, opts) => {
        const s = new FakeEventSource(u, opts?.lastEventId);
        streams.push(s);
        return s;
      },
      probeAuth: async () => false,
    });
    const msgs: SseWorkerMsg[] = [];
    const port: MuxPort = { onmessage: null, postMessage: (m) => msgs.push(m) };
    hub.attachPort(port);
    const send = (m: SseClientMsg): void => port.onmessage?.({ data: m } as MessageEvent);
    send({ type: 'init', baseUrl: '/imp/', instanceId: 'inst_abc' });
    send({
      type: 'subscribe',
      tabId: 't1',
      cursors: [
        { storeId: 'alpha', storeUid: 'ua', sinceSeq: 1, schemaVersion: 1 },
        { storeId: 'beta', storeUid: 'ub', sinceSeq: 0, schemaVersion: 1 },
      ],
    });
    assert.equal(streams.length, 1);
    assert.ok(streams[0]!.url.startsWith('/imp/api/events?'), streams[0]!.url);
    assert.equal(streams[0]!.lastEventId, 'alpha.ua.1@1,beta.ub.0@1');

    // Event on alpha carries a multi-store vector advancing beta too (e.g. handle-filtered beta events).
    streams[0]!.emit(
      'store_event',
      { store_id: 'alpha', seq: 2, kind: 'note.ping', actor: 'human:a', target: 'node:n1', payload: {}, created_at: 1 },
      'alpha.ua.2@1,beta.ub.5@1',
    );
    // Resync on beta with lower head_seq must not be overwritten back to 5 by stale lastEventId.
    streams[0]!.emit(
      'resync',
      { store_id: 'beta', store_uid: 'ub', schema_version: 1, head_seq: 3, reason: 'cursor_ahead' },
      'alpha.ua.2@1,beta.ub.5@1',
    );
    send({ type: 'retry', force: true });
    assert.equal(streams.length, 2);
    assert.equal(streams[1]!.lastEventId, 'alpha.ua.2@1,beta.ub.3@1');
    assert.ok(decodeURIComponent(streams[1]!.url).includes('cursors=alpha.ua.2@1,beta.ub.3@1'));
    hub.dispose();
  });

  it('scopes SharedWorker by instanceId/baseUrl in cookie mode and forces direct fetch-SSE in bearer mode', async () => {
    const swCalls: Array<{ url: string; name: string | undefined; msgs: SseClientMsg[] }> = [];
    const cookieCl = createImpClient({ baseUrl: '/imp', instanceId: 'inst_42', fetch: async () => new Response('{}') });
    const trCookie = createStoreTransport({
      client: cookieCl,
      createSharedWorker: (url, opts): SharedWorkerLike => {
        const entry = { url, name: opts?.name, msgs: [] as SseClientMsg[] };
        swCalls.push(entry);
        return { port: { onmessage: null, postMessage: (m) => entry.msgs.push(m), start() {}, close() {} } };
      },
    });
    const ac1 = new AbortController();
    trCookie.connect({ storeId: 'default', sinceSeq: 0 }, () => {}, ac1.signal);
    assert.equal(trCookie.mode, 'shared-worker');
    assert.equal(swCalls[0]?.name, 'imp-sse-v2:inst_42');
    assert.equal(swCalls[0]?.url, '/imp/core/host/sse_worker.js');
    assert.deepEqual(swCalls[0]?.msgs[0], { type: 'init', baseUrl: '/imp', instanceId: 'inst_42' });
    ac1.abort();
    trCookie.close();

    // Bearer mode skips SharedWorker even if createSharedWorker is provided, and streams with Bearer + Last-Event-ID.
    const s = makeControlledStream();
    const seen: Array<{ url: string; auth: string | null; lastId: string | null }> = [];
    const bearerCl = createImpClient({
      baseUrl: 'https://box.example.ts.net/imp',
      instanceId: 'inst_42',
      auth: { kind: 'bearer', getAccessToken: async () => 'tok-b' },
      fetch: async (input, init) => {
        const h = new Headers(init?.headers);
        seen.push({ url: String(input), auth: h.get('authorization'), lastId: h.get('last-event-id') });
        if (String(input).includes('/api/events')) return new Response(s.stream, { status: 200 });
        return new Response(JSON.stringify({ SyncMeta: { store_uid: 'u1', schema_version: 1, head_seq: 4, events_floor_seq: 0 } }), { status: 200 });
      },
    });
    let swInvoked = false;
    const trBearer = createStoreTransport({
      client: bearerCl,
      createSharedWorker: () => { swInvoked = true; throw new Error('must not be called'); },
    });
    const evs: InboundSyncEvent[] = [];
    const ac2 = new AbortController();
    trBearer.connect({ storeId: 'default', storeUid: 'u1', sinceSeq: 4, schemaVersion: 1 }, (e) => evs.push(e), ac2.signal);
    assert.equal(trBearer.mode, 'direct');
    assert.equal(swInvoked, false);
    await waitFor(() => seen.length === 1, 'bearer SSE fetch');
    assert.equal(seen[0]?.auth, 'Bearer tok-b');
    assert.equal(seen[0]?.lastId, 'default.u1.4@1');
    assert.ok(seen[0]!.url.startsWith('https://box.example.ts.net/imp/api/events?'));
    const meta = await trBearer.read('default', { kind: 'sync_meta' }, ac2.signal);
    assert.equal(meta.asOfSeq, 4);
    assert.equal(seen[1]?.url, 'https://box.example.ts.net/imp/api/read');
    assert.equal(seen[1]?.auth, 'Bearer tok-b');
    ac2.abort();
    trBearer.close();
    await waitFor(() => s.cancelled, 'bearer SSE cancelled on close');
  });
});

describe('Frontend /api/* hygiene gate (M1.4)', () => {
  it('rejects bare fetch("/api/...") and new EventSource("/api/...") in frontend sources', () => {
    const roots = [
      join(REPO_ROOT, 'clients', 'web', 'core'),
      join(REPO_ROOT, 'clients', 'web', 'components'),
      join(REPO_ROOT, 'clients', 'web', 'theme'),
      join(REPO_ROOT, 'clients', 'web', 'gallery'),
      join(REPO_ROOT, 'agent', 'ui'),
    ];
    const pluginsDir = join(REPO_ROOT, 'packages');
    if (existsSync(pluginsDir)) {
      for (const ent of readdirSync(pluginsDir, { withFileTypes: true })) {
        if (ent.isDirectory()) roots.push(join(pluginsDir, ent.name, 'ui'));
      }
    }
    const files = roots.flatMap((r) => collectTsSources(r));
    assert.ok(files.length > 20, `expected frontend TS sources, found ${files.length}`);

    const bareFetchRe = /(?<![.\w$])(?:(?:globalThis|window|self)\.)?fetch\s*\(\s*['"`]\/api\//g;
    const bareEsRe = /\bnew\s+(?:(?:globalThis|window|self)\.)?EventSource\s*\(\s*['"`]\/api\//g;
    const anyEsRe = /\bnew\s+(?:(?:globalThis|window|self)\.)?EventSource\s*\(/g;
    const esAllowlist = new Set(['clients/web/core/host/client.ts', 'clients/web/core/host/sse_worker.ts']);
    const violations: string[] = [];
    const lineOf = (src: string, idx: number): number => src.slice(0, idx).split('\n').length;

    for (const file of files) {
      const rel = relative(REPO_ROOT, file).replaceAll('\\', '/');
      const cleaned = stripComments(readFileSync(file, 'utf8'));
      for (const m of cleaned.matchAll(bareFetchRe)) {
        violations.push(`${rel}:${lineOf(cleaned, m.index!)}: bare fetch('/api/...') forbidden; use ImpClient`);
      }
      const bareEsIdx = new Set<number>();
      for (const m of cleaned.matchAll(bareEsRe)) {
        bareEsIdx.add(m.index!);
        violations.push(`${rel}:${lineOf(cleaned, m.index!)}: bare new EventSource('/api/...') forbidden; use ImpClient.openSse`);
      }
      if (!esAllowlist.has(rel)) {
        for (const m of cleaned.matchAll(anyEsRe)) {
          if (!bareEsIdx.has(m.index!)) {
            violations.push(`${rel}:${lineOf(cleaned, m.index!)}: direct new EventSource(...) forbidden outside ImpClient/sse_worker`);
          }
        }
      }
    }
    assert.deepEqual(violations, []);
  });
});
