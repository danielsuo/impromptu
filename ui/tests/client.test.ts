/**
 * Deterministic unit & repo-hygiene suite for `ui/core/client.ts` (`ImpClient`),
 * multi-store SSE cursor vector parsing/muxing (`ui/core/transports/{sse_worker,store}.ts`),
 * and the no-bare-`fetch('/api/...')` / `new EventSource('/api/...')` frontend gate (M1.4).
 */

import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import type { EventSourceLike, ImpHttpError } from '../core/client.ts';
import {
  createFetchEventSource,
  createImpClient,
  getDefaultImpClient,
  normalizeBaseUrl,
} from '../core/dist/client.js';
import type { MuxPort, SseClientMsg, SseWorkerMsg } from '../core/transports/sse_worker.ts';
import {
  createSseMuxHub,
  formatCursorVector,
  parseCursorVector,
  parseLastEventId,
} from '../core/transports/dist/sse_worker.js';
import type { InboundSyncEvent, SharedWorkerLike } from '../core/transports/store.ts';
import { createStoreTransport } from '../core/transports/dist/store.js';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..');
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

describe('ImpClient (ui/core/client.ts)', () => {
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
    assert.equal(swCalls[0]?.url, '/imp/core/transports/sse_worker.js');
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
      join(REPO_ROOT, 'ui', 'core'),
      join(REPO_ROOT, 'ui', 'components'),
      join(REPO_ROOT, 'ui', 'theme'),
      join(REPO_ROOT, 'ui', 'gallery'),
    ];
    const pluginsDir = join(REPO_ROOT, 'plugins');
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
    const esAllowlist = new Set(['ui/core/client.ts', 'ui/core/transports/sse_worker.ts']);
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
