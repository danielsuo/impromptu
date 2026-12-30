// Deterministic unit tests proving clients/web/core/sw.ts registers event.waitUntil synchronously
// on every navigation path and holds unused navigationPreload responses through body EOF
// (preventing Chromium's net::ERR_ABORTED cancellation race after headers arrive).

import assert from 'node:assert/strict';
import { describe, it } from 'node:test';
import {
  type SwAckMsg,
  type SwController,
  type SwFetchEventLike,
  createSwController,
  dispatchSwFetch,
} from '../core/dist/sw.js';

const ORIGIN = 'https://imp.example';
const V1 = '1111111111111111';
const V2 = '2222222222222222';
const enc = new TextEncoder();

function createMemCacheStorage(): CacheStorage {
  const stores = new Map<string, Map<string, Response>>();
  const keyOf = (req: RequestInfo | URL): string =>
    typeof req === 'string' ? req : req instanceof URL ? req.href : req.url;
  const open = async (name: string): Promise<Cache> => {
    let m = stores.get(name);
    if (!m) { m = new Map(); stores.set(name, m); }
    return {
      match: async (req: RequestInfo | URL) => m!.get(keyOf(req))?.clone(),
      put: async (req: RequestInfo | URL, res: Response) => { m!.set(keyOf(req), res.clone()); },
      delete: async (req: RequestInfo | URL) => m!.delete(keyOf(req)),
      keys: async () => [...m!.keys()].map((u) => new Request(u)),
    } as unknown as Cache;
  };
  return {
    open,
    keys: async () => [...stores.keys()],
    delete: async (name: string) => stores.delete(name),
    has: async (name: string) => stores.has(name),
    match: async (req: RequestInfo | URL) => {
      for (const m of stores.values()) {
        const hit = m.get(keyOf(req));
        if (hit) return hit.clone();
      }
      return undefined;
    },
  } as unknown as CacheStorage;
}

function mkNav(url: string, init?: RequestInit): Request {
  const req = new Request(url, init);
  Object.defineProperty(req, 'mode', { value: 'navigate' });
  return req;
}

function mkControlledPreload(init: ResponseInit = { status: 200, headers: { 'content-type': 'text/html' } }) {
  let ctrl!: ReadableStreamDefaultController<Uint8Array>;
  let cancelled = false;
  const stream = new ReadableStream<Uint8Array>({
    start(c) {
      ctrl = c;
      c.enqueue(enc.encode('<html>part1'));
    },
    cancel() {
      cancelled = true;
    },
  });
  const response = new Response(stream, init);
  return {
    response,
    get cancelled() { return cancelled; },
    push: (s: string) => ctrl.enqueue(enc.encode(s)),
    close: () => ctrl.close(),
    error: (err: unknown) => ctrl.error(err),
  };
}

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((ok, bad) => { resolve = ok; reject = bad; });
  return { promise, resolve, reject };
}

const flush = async (ticks = 8): Promise<void> => {
  for (let i = 0; i < ticks; i++) await Promise.resolve();
};

function track(p: Promise<unknown>) {
  let settled = false;
  let rejected: unknown = null;
  const done = p.then(() => { settled = true; }, (e) => { settled = true; rejected = e; });
  return { get settled() { return settled; }, get rejected() { return rejected; }, done };
}

function dispatchStrict(
  ctrl: Pick<SwController, 'handleFetch'>,
  request: Request,
  preloadResponse?: unknown,
  opts?: { clientId?: string; resultingClientId?: string; throwOnRespond?: boolean },
) {
  let inDispatch = true;
  const waited: Promise<unknown>[] = [];
  const responded: Promise<Response>[] = [];
  const ev: SwFetchEventLike = {
    request,
    clientId: opts?.clientId ?? '',
    resultingClientId: opts?.resultingClientId ?? 'tab-1',
    preloadResponse,
    respondWith(r) {
      assert.equal(inDispatch, true, 'respondWith must be called synchronously');
      if (opts?.throwOnRespond) throw new Error('respondWith boom');
      responded.push(r);
    },
    waitUntil(p) {
      assert.equal(inDispatch, true, 'waitUntil must be called synchronously inside fetch dispatch');
      waited.push(p);
    },
  };
  let returned: Promise<Response> | null = null;
  let thrown: unknown = null;
  try {
    returned = dispatchSwFetch(ctrl, ev);
  } catch (err) {
    thrown = err;
  } finally {
    inDispatch = false;
  }
  return { returned, responded, waited, thrown };
}

function mkCtrl(fetchImpl?: (req: Request) => Promise<Response>) {
  const events: SwAckMsg[] = [];
  const caches = createMemCacheStorage();
  const ctrl = createSwController({
    origin: ORIGIN,
    instanceId: 'preload-test',
    caches,
    indexedDB: null,
    precacheSettleMs: 0,
    broadcast: (m) => { events.push(m); },
    fetch: fetchImpl ?? (async (req) => {
      const u = new URL(req.url);
      if (u.pathname === '/a.js') return new Response('export const a=1;', { status: 200, headers: { 'content-type': 'text/javascript' } });
      return new Response('<html>net-shell</html>', { status: 200, headers: { 'content-type': 'text/html' } });
    }),
  });
  return { ctrl, events, caches };
}

describe('sw.ts navigation preload settlement', () => {
  it('holds waitUntil synchronously through body EOF on every bypass navigation branch', async () => {
    const { ctrl } = mkCtrl();
    const cases: Array<[string, () => Request, boolean]> = [
      ['token query', () => mkNav(`${ORIGIN}/?token=abc`), false],
      ['api path', () => mkNav(`${ORIGIN}/api/tasks`), false],
      ['stores path', () => mkNav(`${ORIGIN}/stores/primary/api/v1/read`), false],
      ['auth path', () => mkNav(`${ORIGIN}/auth/callback`), false],
      ['authorization header', () => mkNav(`${ORIGIN}/`, { headers: { authorization: 'Bearer x' } }), false],
      ['range header', () => mkNav(`${ORIGIN}/`, { headers: { range: 'bytes=0-10' } }), false],
      ['POST navigate', () => mkNav(`${ORIGIN}/`, { method: 'POST' }), false],
      ['cross-origin', () => mkNav('https://other.example/'), false],
      ['authExpired', () => mkNav(`${ORIGIN}/`), true],
    ];

    for (const [label, makeReq, expire] of cases) {
      if (expire) await ctrl.authExpired();
      const pre = mkControlledPreload();
      const d = deferred<Response | undefined>();
      const res = dispatchStrict(ctrl, makeReq(), d.promise);
      assert.equal(res.thrown, null, label);
      assert.equal(res.returned, null, `${label}: bypass returns null`);
      assert.equal(res.responded.length, 0, `${label}: bypass skips respondWith`);
      assert.equal(res.waited.length, 1, `${label}: waitUntil registered synchronously`);

      const w = track(res.waited[0]!);
      await flush();
      assert.equal(w.settled, false, `${label}: pending before preload headers`);

      d.resolve(pre.response);
      await flush();
      assert.equal(w.settled, false, `${label}: stays pending after headers until body EOF`);
      assert.equal(pre.cancelled, false, `${label}: does not prematurely cancel preload body`);

      pre.push('part2</html>');
      pre.close();
      await w.done;
      assert.equal(w.settled, true, `${label}: settles after body EOF`);
      assert.equal(w.rejected, null, `${label}: never rejects waitUntil`);
      assert.equal(pre.cancelled, false, `${label}: drained cleanly without cancel`);
    }
  });

  it('serves cached shell immediately while holding waitUntil until delayed preload body completes (including reval)', async () => {
    const { ctrl, events } = mkCtrl();
    const ack = await ctrl.precache(V1, ['/a.js'], '/', 'tab-0');
    assert.equal(ack.ok, true);

    // 1. Same-version cached reload with delayed headers + delayed body.
    const pre1 = mkControlledPreload();
    const d1 = deferred<Response | undefined>();
    const r1 = dispatchStrict(ctrl, mkNav(`${ORIGIN}/?view=settings&section=providers`), d1.promise);
    assert.equal(r1.responded.length, 1);
    assert.equal(r1.waited.length, 1);
    const w1 = track(r1.waited[0]!);
    const shell1 = await r1.responded[0]!;
    assert.equal(await shell1.text(), '<html>net-shell</html>');
    assert.equal(w1.settled, false, 'still held after cached shell returned');

    d1.resolve(pre1.response);
    await flush();
    assert.equal(w1.settled, false, 'still held after preload headers resolve');
    assert.equal(pre1.cancelled, false, 'reval must not cancel preload body early');
    pre1.close();
    await w1.done;
    assert.equal(w1.rejected, null);

    // 2. Cached reload whose already-resolved preload carries a newer x-imp-ui-build-id (reval runs first).
    const pre2 = mkControlledPreload({
      status: 200,
      headers: { 'content-type': 'text/html', 'x-imp-ui-build-id': V2 },
    });
    const r2 = dispatchStrict(ctrl, mkNav(`${ORIGIN}/`), Promise.resolve(pre2.response));
    assert.equal(r2.waited.length, 1);
    const w2 = track(r2.waited[0]!);
    await r2.responded[0]!;
    await flush();
    assert.equal(w2.settled, false, 'shared drain keeps waitUntil pending when reval triggers first');
    assert.equal(pre2.cancelled, false);
    assert.ok(events.some((e) => e.type === 'UPDATE_READY' && e.uiVersion === V2));
    pre2.close();
    await w2.done;
    assert.equal(w2.rejected, null);
  });

  it('passes uncached preload 200 and 401 responses straight to respondWith without draining them', async () => {
    const { ctrl } = mkCtrl();
    for (const status of [200, 401]) {
      const pre = mkControlledPreload({ status, headers: { 'content-type': 'text/html' } });
      const d = deferred<Response | undefined>();
      const r = dispatchStrict(ctrl, mkNav(`${ORIGIN}/`), d.promise);
      assert.equal(r.responded.length, 1);
      assert.equal(r.waited.length, 1);
      const w = track(r.waited[0]!);

      d.resolve(pre.response);
      const out = await r.responded[0]!;
      assert.equal(out, pre.response);
      await w.done;
      assert.equal(w.rejected, null);
      assert.equal(out.bodyUsed, false, `status ${status}: returned preload body stays unread`);
      assert.equal(out.body?.locked, false, `status ${status}: returned preload body stays unlocked`);
      assert.equal(pre.cancelled, false);
      pre.push('done</html>');
      pre.close();
      assert.equal(await out.text(), '<html>part1done</html>');
    }
  });

  it('settles waitUntil cleanly on fallback (undefined, rejected, bodyUsed, stale epoch) and logout branches', async () => {
    let offline = false;
    const { ctrl } = mkCtrl(async () => {
      if (offline) throw new TypeError('Failed to fetch');
      return new Response('<html>fallback</html>', { status: 200, headers: { 'content-type': 'text/html' } });
    });

    // undefined preload -> network fallback
    const rUndef = dispatchStrict(ctrl, mkNav(`${ORIGIN}/`), Promise.resolve(undefined));
    assert.equal(rUndef.waited.length, 1);
    assert.equal(await (await rUndef.responded[0]!).text(), '<html>fallback</html>');
    await rUndef.waited[0]!;

    // rejected preload + offline network -> 503, waitUntil still resolves
    offline = true;
    const rRej = dispatchStrict(ctrl, mkNav(`${ORIGIN}/`), Promise.reject(new TypeError('preload failed')));
    assert.equal(rRej.waited.length, 1);
    const wRej = track(rRej.waited[0]!);
    assert.equal((await rRej.responded[0]!).status, 503);
    await wRej.done;
    assert.equal(wRej.rejected, null);
    offline = false;

    // already-consumed preload -> network fallback
    const used = new Response('already-read', { status: 200 });
    await used.text();
    const rUsed = dispatchStrict(ctrl, mkNav(`${ORIGIN}/`), Promise.resolve(used));
    assert.equal(rUsed.waited.length, 1);
    assert.equal(await (await rUsed.responded[0]!).text(), '<html>fallback</html>');
    await rUsed.waited[0]!;

    // stale epoch (purgeAuth while preload is in flight) -> fallback + unused preload drained to EOF
    const preStale = mkControlledPreload();
    const dStale = deferred<Response | undefined>();
    const rStale = dispatchStrict(ctrl, mkNav(`${ORIGIN}/`), dStale.promise);
    assert.equal(rStale.waited.length, 1);
    const wStale = track(rStale.waited[0]!);
    await ctrl.purgeAuth();
    dStale.resolve(preStale.response);
    assert.equal(await (await rStale.responded[0]!).text(), '<html>fallback</html>');
    await flush();
    assert.equal(wStale.settled, false);
    assert.equal(preStale.cancelled, false);
    preStale.close();
    await wStale.done;
    assert.equal(wStale.rejected, null);

    // logout navigation -> drains unused preload to EOF
    const preLogout = mkControlledPreload();
    const rLogout = dispatchStrict(ctrl, mkNav(`${ORIGIN}/api/auth/logout`), Promise.resolve(preLogout.response));
    assert.equal(rLogout.responded.length, 1);
    assert.equal(rLogout.waited.length, 1);
    const wLogout = track(rLogout.waited[0]!);
    await rLogout.responded[0]!;
    await flush();
    assert.equal(wLogout.settled, false);
    assert.equal(preLogout.cancelled, false);
    preLogout.close();
    await wLogout.done;
    assert.equal(wLogout.rejected, null);
  });

  it('handles sync throws, SSE, oversized, null-body, errored streams, and skips non-navigate requests', async () => {
    const { ctrl } = mkCtrl();

    // handleFetch throws synchronously -> waitUntil still registered and drains preload
    const preThrow = mkControlledPreload();
    const rThrow = dispatchStrict(
      { handleFetch() { throw new Error('handler boom'); } },
      mkNav(`${ORIGIN}/`),
      Promise.resolve(preThrow.response),
    );
    assert.ok(rThrow.thrown instanceof Error);
    assert.equal(rThrow.waited.length, 1);
    const wThrow = track(rThrow.waited[0]!);
    await flush();
    assert.equal(wThrow.settled, false);
    preThrow.close();
    await wThrow.done;

    // respondWith throws synchronously -> waitUntil still drains even if handleFetch returned preload
    const preRespThrow = mkControlledPreload();
    const rRespThrow = dispatchStrict(
      ctrl,
      mkNav(`${ORIGIN}/`),
      Promise.resolve(preRespThrow.response),
      { throwOnRespond: true },
    );
    assert.ok(rRespThrow.thrown instanceof Error);
    assert.equal(rRespThrow.waited.length, 1);
    const wRespThrow = track(rRespThrow.waited[0]!);
    await flush();
    assert.equal(wRespThrow.settled, false);
    preRespThrow.close();
    await wRespThrow.done;

    // text/event-stream cancels immediately rather than hanging
    const preSse = mkControlledPreload({ status: 200, headers: { 'content-type': 'text/event-stream; charset=utf-8' } });
    const rSse = dispatchStrict(ctrl, mkNav(`${ORIGIN}/api/events`), Promise.resolve(preSse.response));
    await rSse.waited[0]!;
    assert.equal(preSse.cancelled, true);

    // oversized body (> 4 MiB) cancels and settles
    let bigCancelled = false;
    const bigStream = new ReadableStream<Uint8Array>({
      pull(c) { c.enqueue(new Uint8Array(1024 * 1024 + 1)); },
      cancel() { bigCancelled = true; },
    });
    const rBig = dispatchStrict(ctrl, mkNav(`${ORIGIN}/?token=big`), Promise.resolve(new Response(bigStream, { status: 200 })));
    await rBig.waited[0]!;
    assert.equal(bigCancelled, true);

    // null-body 204 settles cleanly
    const r204 = dispatchStrict(ctrl, mkNav(`${ORIGIN}/?token=empty`), Promise.resolve(new Response(null, { status: 204 })));
    await r204.waited[0]!;

    // errored body stream settles without rejecting waitUntil
    const preErr = mkControlledPreload();
    const rErr = dispatchStrict(ctrl, mkNav(`${ORIGIN}/?token=err`), Promise.resolve(preErr.response));
    const wErr = track(rErr.waited[0]!);
    preErr.error(new TypeError('stream reset'));
    await wErr.done;
    assert.equal(wErr.rejected, null);

    // non-navigate request never reads preloadResponse or calls waitUntil
    let touched = false;
    let waited = 0;
    const subEv: SwFetchEventLike = {
      request: new Request(`${ORIGIN}/a.js`),
      get preloadResponse() { touched = true; return Promise.resolve(undefined); },
      respondWith() {},
      waitUntil() { waited++; },
    };
    const subR = dispatchSwFetch(ctrl, subEv);
    assert.ok(subR);
    await subR;
    assert.equal(touched, false);
    assert.equal(waited, 0);
  });
});
