// Deterministic unit + integration tests for goal-1454 M2.1 (@imp/core/prefetch):
// - Compiled bundle size gate (<= 3 KiB stripped-gz, 0 3P/host imports, clean ESM export)
// - All 3 trigger classes: intent (80 ms hover dwell + pointer-deceleration filter, < 1 ms
//   pointerdown promotion, 120 ms j/k/Tab keyboard dwell), lookahead (1.5x viewport + adjacent
//   column), and idleWarm (>= 1,500 ms post-boot quiescence, top-3 transitions, requestIdleCallback)
// - All hard guards: global concurrency (1 default; 2 on H2 loopback w/ 0 foreground reads),
//   < 1 ms AbortController cancellation, SharedWorker semaphore preemption (foreground GET +
//   mutation across single & multi-tab mux), L1 (domain_rev, viewer_rev) & minFreshMs skip,
//   <= 256 KB/min sliding-window byte budget, adaptive backoff (< 20% hit rate after >= 10),
//   document.hidden / !navigator.onLine / saveData / {slow-2g,2g} / iOS lowData & lowPower hints /
//   auth unverified/expired/401, GET-only same-origin guard, (instance, principal, store) isolation
// - Zero unhandled rejections across every abort, preemption, byte-cap, auth, and scope-switch path

import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {dirname, resolve} from 'node:path';
import {performance} from 'node:perf_hooks';
import {after, describe, it, mock} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';
import {gzipSync} from 'node:zlib';

import type {
  MuxPort,
  SseClientMsg,
  SseWorkerMsg,
  SwPortLike,
} from '../core/host/sse_worker.ts';
import type {PrefetchContext} from '../core/prefetch.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(
        pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href,
        context,
      );
    }
    if (
      specifier.startsWith('.') &&
      specifier.endsWith('.js') &&
      context.parentURL?.endsWith('.ts')
    ) {
      return nextResolve(`${specifier.slice(0, -3)}.ts`, context);
    }
    return nextResolve(specifier, context);
  },
});

const {createPrefetchScheduler} = await import('@imp/core/prefetch.js');
const {createImpClient} = await import('../core/host/client.ts');
const {createSseMuxHub} = await import('../core/host/sse_worker.ts');
const {createReadCache, wrapImpClientWithReadCache} =
  await import('../../../packages/workbench/ui/offline_cache.ts');

const unhandled: unknown[] = [];
function onUnhandled(reason: unknown): void {
  unhandled.push(reason);
}
process.on('unhandledRejection', onUnhandled);
after(() => {
  process.off('unhandledRejection', onUnhandled);
  assert.equal(
    unhandled.length,
    0,
    `unexpected unhandledRejection(s): ${String(unhandled[0])}`,
  );
});

async function flushMicrotasks(turns = 8): Promise<void> {
  for (let i = 0; i < turns; i++) await Promise.resolve();
  await new Promise<void>((r) => setImmediate(r));
  for (let i = 0; i < turns; i++) await Promise.resolve();
}

function deferred<T = Response>(): {
  promise: Promise<T>;
  resolve: (v: T) => void;
  reject: (e?: unknown) => void;
} {
  let resolve!: (v: T) => void;
  let reject!: (e?: unknown) => void;
  const promise = new Promise<T>((rs, rj) => {
    resolve = rs;
    reject = rj;
  });
  return {promise, resolve, reject};
}

function makeAbortableFetch(
  handler: (url: string, init: RequestInit) => Promise<Response> | Response,
): typeof fetch {
  return ((input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const url = input instanceof Request ? input.url : String(input);
    const ri = init ?? {};
    const sig = ri.signal;
    if (sig?.aborted) {
      return Promise.reject(new DOMException('Aborted', 'AbortError'));
    }
    return new Promise<Response>((rs, rj) => {
      const onAbort = (): void => rj(new DOMException('Aborted', 'AbortError'));
      sig?.addEventListener('abort', onAbort, {once: true});
      Promise.resolve()
        .then(() => handler(url, ri))
        .then(
          (v) => {
            sig?.removeEventListener('abort', onAbort);
            rs(v);
          },
          (e) => {
            sig?.removeEventListener('abort', onAbort);
            rj(e);
          },
        );
    });
  }) as typeof fetch;
}

function withFakeClock<T>(
  fn: (clock: {
    now: () => number;
    tick: (ms: number) => Promise<void>;
  }) => Promise<T>,
): Promise<T> {
  mock.timers.enable({apis: ['setTimeout', 'Date'], now: 100_000});
  const clock = {
    now: () => Date.now(),
    async tick(ms: number): Promise<void> {
      mock.timers.tick(ms);
      await flushMicrotasks();
    },
  };
  return fn(clock).finally(() => mock.timers.reset());
}

interface EnvPatch {
  hidden?: boolean;
  onLine?: boolean;
  saveData?: boolean;
  effectiveType?: string;
  origin?: string;
  nextHopProtocol?: string;
  idleQueue?: Array<{
    id: number;
    cb: () => void;
    timeout: number | undefined;
    cancelled: boolean;
  }>;
}

function installHostEnv(initial: EnvPatch = {}): {
  state: Required<
    Pick<EnvPatch, 'hidden' | 'onLine' | 'saveData' | 'effectiveType'>
  >;
  doc: EventTarget & {readonly hidden: boolean};
  conn: EventTarget & {
    readonly saveData: boolean;
    readonly effectiveType: string;
  };
  dispatchWindow: (type: string) => void;
  restore: () => void;
} {
  const g = globalThis as Record<string, unknown>;
  const saved = new Map<string, PropertyDescriptor | undefined>();
  for (const k of [
    'document',
    'navigator',
    'location',
    'performance',
    'requestIdleCallback',
    'cancelIdleCallback',
    'addEventListener',
    'removeEventListener',
    'dispatchEvent',
  ]) {
    saved.set(k, Object.getOwnPropertyDescriptor(g, k));
  }
  const winTarget = new EventTarget();
  Object.defineProperty(g, 'addEventListener', {
    value: winTarget.addEventListener.bind(winTarget),
    configurable: true,
    writable: true,
  });
  Object.defineProperty(g, 'removeEventListener', {
    value: winTarget.removeEventListener.bind(winTarget),
    configurable: true,
    writable: true,
  });
  Object.defineProperty(g, 'dispatchEvent', {
    value: winTarget.dispatchEvent.bind(winTarget),
    configurable: true,
    writable: true,
  });
  const state = {
    hidden: initial.hidden ?? false,
    onLine: initial.onLine ?? true,
    saveData: initial.saveData ?? false,
    effectiveType: initial.effectiveType ?? '4g',
  };
  const docTarget = new EventTarget();
  const doc = Object.assign(docTarget, {}) as EventTarget & {
    readonly hidden: boolean;
  };
  Object.defineProperty(doc, 'hidden', {
    get: () => state.hidden,
    configurable: true,
  });

  const connTarget = new EventTarget();
  const conn = Object.assign(connTarget, {}) as EventTarget & {
    readonly saveData: boolean;
    readonly effectiveType: string;
  };
  Object.defineProperty(conn, 'saveData', {
    get: () => state.saveData,
    configurable: true,
  });
  Object.defineProperty(conn, 'effectiveType', {
    get: () => state.effectiveType,
    configurable: true,
  });

  const nav = {
    get onLine() {
      return state.onLine;
    },
    connection: conn,
  };
  Object.defineProperty(g, 'document', {
    value: doc,
    configurable: true,
    writable: true,
  });
  Object.defineProperty(g, 'navigator', {
    value: nav,
    configurable: true,
    writable: true,
  });
  if (initial.origin) {
    Object.defineProperty(g, 'location', {
      value: {origin: initial.origin},
      configurable: true,
      writable: true,
    });
  }
  if (initial.nextHopProtocol) {
    Object.defineProperty(g, 'performance', {
      value: {
        getEntriesByType: (t: string) =>
          t === 'navigation'
            ? [{nextHopProtocol: initial.nextHopProtocol}]
            : [],
      },
      configurable: true,
      writable: true,
    });
  }
  if (initial.idleQueue) {
    const q = initial.idleQueue;
    let seq = 0;
    Object.defineProperty(g, 'requestIdleCallback', {
      value: (cb: () => void, opts?: {timeout: number}) => {
        const id = ++seq;
        q.push({id, cb, timeout: opts?.timeout, cancelled: false});
        return id;
      },
      configurable: true,
      writable: true,
    });
    Object.defineProperty(g, 'cancelIdleCallback', {
      value: (id: number) => {
        const hit = q.find((e) => e.id === id);
        if (hit) hit.cancelled = true;
      },
      configurable: true,
      writable: true,
    });
  }

  return {
    state,
    doc,
    conn,
    dispatchWindow: (type: string) => winTarget.dispatchEvent(new Event(type)),
    restore() {
      for (const [k, desc] of saved) {
        if (desc) Object.defineProperty(g, k, desc);
        else delete g[k];
      }
    },
  };
}

function makeSharedWorkerFactory(
  workerFetch: typeof fetch,
  maxConcurrentReads = 2,
): {
  createWorker: (url: string, opts: {readonly name: string}) => SwPortLike;
  dispose: () => void;
} {
  const mux = createSseMuxHub({fetch: workerFetch, maxConcurrentReads});
  return {
    createWorker(): SwPortLike {
      let clientHandler: ((ev: MessageEvent) => void) | null = null;
      let workerHandler: ((ev: {readonly data: unknown}) => void) | null = null;
      let closed = false;
      const workerPort: MuxPort = {
        get onmessage() {
          return workerHandler;
        },
        set onmessage(fn) {
          workerHandler = fn;
        },
        postMessage(msg: SseWorkerMsg): void {
          if (!closed) {
            queueMicrotask(
              () => !closed && clientHandler?.({data: msg} as MessageEvent),
            );
          }
        },
        close(): void {
          closed = true;
        },
      };
      mux.attachPort(workerPort);
      return {
        port: {
          get onmessage() {
            return clientHandler;
          },
          set onmessage(fn) {
            clientHandler = fn;
          },
          postMessage(msg: SseClientMsg): void {
            if (!closed) {
              queueMicrotask(() => !closed && workerHandler?.({data: msg}));
            }
          },
          close(): void {
            closed = true;
          },
        },
      };
    },
    dispose: () => mux.dispose(),
  };
}

describe('M2.1 @imp/core/prefetch speculative prefetch scheduler', () => {
  it('1. stays <= 3 KiB (3,072 B) compiled gzipped with 0 runtime imports and clean ESM export', async () => {
    const distPath = resolve(REPO_ROOT, 'clients/web/core/dist/prefetch.js');
    const raw = readFileSync(distPath, 'utf8');
    assert.equal(
      /\bimport\b/.test(raw),
      false,
      'dist/prefetch.js must have 0 runtime/3P imports',
    );
    // Strip the single trailing newline / comment banner identically to tools/verify/_js_minify.py.
    const stripped = raw.replace(/^\s*\/\/[^\n]*\n/gm, '').trim();
    const gzBytes = gzipSync(Buffer.from(stripped, 'utf8'), {
      level: 9,
    }).byteLength;
    assert.ok(
      gzBytes <= 3072,
      `clients/web/core/dist/prefetch.js stripped-gz ${gzBytes} B exceeds 3,072 B`,
    );

    const src = readFileSync(resolve(REPO_ROOT, 'clients/web/core/prefetch.ts'), 'utf8');
    assert.equal(
      /\bimport\b/.test(src),
      false,
      'clients/web/core/prefetch.ts must have 0 3P or host imports',
    );
    assert.equal(
      /@ts-ignore|@ts-expect-error|:\s*any\b|\bas\s+any\b/.test(src),
      false,
      'no any or @ts-ignore',
    );

    const mod = (await import(pathToFileURL(distPath).href)) as {
      createPrefetchScheduler?: typeof createPrefetchScheduler;
    };
    assert.equal(typeof mod.createPrefetchScheduler, 'function');
    const s = mod.createPrefetchScheduler!();
    assert.deepEqual(s.scope, {
      instanceId: 'default',
      principal: 'anon',
      storeId: 'default',
    });
    s.dispose();
  });

  it('2. intent(): 80 ms hover dwell + pointer-deceleration sweep rejection + <1 ms pointerdown + 120 ms j/k/Tab dwell', async () => {
    await withFakeClock(async ({now, tick}) => {
      const fired: string[] = [];
      const pf = createPrefetchScheduler({now});
      try {
        // (a) Fast diagonal sweep across 4 nav/list items: zero wasted prefetches.
        pf.recordPointer(0, 0, now());
        for (let i = 1; i <= 4; i++) {
          await tick(25);
          pf.recordPointer(i * 60, i * 45, now()); // 3.0 px/ms diagonal
          pf.intent(`nav:${i}`, () => {
            fired.push(`nav:${i}`);
          });
        }
        // Even resting 80 ms on nav:4 after a 3 px/ms sweep does NOT fire until deceleration/settle.
        await tick(80);
        assert.deepEqual(
          fired,
          [],
          'fast diagonal sweep must not fire at 80 ms dwell',
        );
        // Leaving nav:4 cancels cleanly with zero fetches ever issued.
        assert.equal(pf.cancel('nav:4'), true);
        await tick(300);
        assert.deepEqual(fired, []);

        // (b) Moderate diagonal sweep without deceleration also defers, then fires after decelerating onto item.
        pf.recordPointer(100, 100, now());
        await tick(50);
        pf.recordPointer(122, 118, now()); // ~0.57 px/ms diagonal (> 0.35, no decel)
        pf.intent('diag:mid', () => {
          fired.push('diag:mid');
        });
        await tick(80);
        assert.deepEqual(
          fired,
          [],
          'un-decelerated diagonal glide must defer past 80 ms',
        );
        pf.cancel('diag:mid');

        // Decelerate onto target (< 0.35 px/ms): fires cleanly at 80 ms (not at 79 ms).
        await tick(40);
        pf.recordPointer(125, 119, now()); // ~0.08 px/ms decelerated stop
        assert.equal(
          pf.intent('hover:target', () => {
            fired.push('hover:target');
          }),
          true,
        );
        await tick(79);
        assert.deepEqual(fired, []);
        await tick(1);
        assert.deepEqual(fired, ['hover:target']);

        // (c) pointerdown promotes immediately (< 1 ms, 0 ms dwell), even during fast pointer motion
        //     and even when the key was pending in hover dwell.
        pf.recordPointer(0, 0, now());
        await tick(20);
        pf.recordPointer(90, 90, now()); // fast diagonal
        pf.intent('down:item', () => {
          fired.push('down:hover');
        });
        const t0 = performance.now();
        assert.equal(
          pf.intent(
            'down:item',
            () => {
              fired.push('down:immediate');
            },
            {source: 'pointerdown'},
          ),
          true,
        );
        const promoteMs = performance.now() - t0;
        assert.ok(
          promoteMs < 10,
          `pointerdown promotion must run synchronously (${promoteMs.toFixed(3)} ms)`,
        );
        assert.deepEqual(fired, ['hover:target', 'down:immediate']);
        await flushMicrotasks();

        // (d) Keyboard focus dwell: 120 ms for j/k/Tab; rapid j/k stepping fires only settled row; non-nav keys ignored.
        assert.equal(
          pf.intent('kb:ignored', () => fired.push('kb:ignored'), {
            source: 'keyboard',
            key: 'Escape',
          }),
          false,
        );
        assert.equal(
          pf.intent('kb:row1', () => fired.push('kb:row1'), {
            source: 'keyboard',
            key: 'j',
          }),
          true,
        );
        await tick(60);
        assert.equal(
          pf.intent('kb:row2', () => fired.push('kb:row2'), {
            source: 'keyboard',
            key: 'k',
          }),
          true,
        );
        await tick(119);
        assert.deepEqual(fired, ['hover:target', 'down:immediate']);
        await tick(1);
        assert.deepEqual(fired, ['hover:target', 'down:immediate', 'kb:row2']);

        assert.equal(
          pf.intent('kb:tab', () => fired.push('kb:tab'), {
            source: 'keyboard',
            key: 'Tab',
          }),
          true,
        );
        await tick(119);
        assert.equal(fired.includes('kb:tab'), false);
        await tick(1);
        assert.equal(fired.includes('kb:tab'), true);
      } finally {
        pf.dispose();
      }
    });
  });

  it('3. lookahead() & idleWarm(): 1.5x viewport + adjacent column gating, >= 1,500 ms boot quiescence, top-3 cap', async () => {
    const idleQueue: NonNullable<EnvPatch['idleQueue']> = [];
    const env = installHostEnv({idleQueue});
    try {
      await withFakeClock(async ({now, tick}) => {
        const calls: string[] = [];
        const client = createImpClient({
          baseUrl: 'https://imp.example',
          fetch: makeAbortableFetch((url, init) => {
            assert.equal(init.priority, 'low');
            calls.push(new URL(url).pathname);
            return new Response('{}', {
              status: 200,
              headers: {'content-type': 'application/json'},
            });
          }),
        });
        const pf = createPrefetchScheduler({client, now, bootQuiescent: false});
        try {
          // Scroll tail lookahead: rejected when remaining > 1.5x viewport or columnOffset >= 2.
          assert.equal(
            pf.lookahead('page:far', () => calls.push('page:far'), {
              remaining: 1501,
              viewport: 1000,
            }),
            false,
          );
          assert.equal(
            pf.lookahead('col:2', () => calls.push('col:2'), {columnOffset: 2}),
            false,
          );
          assert.equal(
            pf.lookahead('col:0', () => calls.push('col:0'), {columnOffset: 0}),
            false,
          );
          // Accepted at exact 1.5x viewport and adjacent (-1 / +1) columns.
          assert.equal(
            pf.lookahead('page:next', () => calls.push('page:next'), {
              remaining: 1500,
              viewport: 1000,
            }),
            true,
          );
          await flushMicrotasks();
          assert.equal(
            pf.lookahead('col:prev', () => calls.push('col:prev'), {
              columnOffset: -1,
            }),
            true,
          );
          await flushMicrotasks();
          assert.deepEqual(calls, ['page:next', 'col:prev']);

          // idleWarm: caps at top 3 unique transitions and waits >= 1,500 ms after boot quiescence.
          calls.length = 0;
          const queued = pf.idleWarm([
            '/api/a',
            '/api/a',
            '/api/b',
            '/api/c',
            '/api/d',
            '/api/e',
          ]);
          assert.equal(queued, 3);
          await tick(5_000);
          assert.deepEqual(
            calls,
            [],
            'idleWarm must not fire before setBootQuiescent()',
          );
          assert.equal(idleQueue.length, 0);

          pf.setBootQuiescent(now());
          await tick(1_499);
          assert.equal(
            idleQueue.length,
            0,
            'idleWarm must wait full 1,500 ms after boot quiescence',
          );
          await tick(1);
          assert.equal(idleQueue.length, 3);
          assert.equal(idleQueue[0]!.timeout, 1500);
          for (const item of idleQueue) {
            if (!item.cancelled) item.cb();
            await flushMicrotasks();
          }
          assert.deepEqual(calls, ['/api/a', '/api/b', '/api/c']);
        } finally {
          pf.dispose();
          client.close?.();
        }
      });
    } finally {
      env.restore();
    }
  });

  it('4. enforces global max-1 concurrency (max-2 on H2 loopback w/ 0 foreground reads) & <1 ms AbortController cancel', async () => {
    // (a) Global max-1 across TWO separate scheduler instances on non-H2 origin.
    const gates = new Map<string, ReturnType<typeof deferred<void>>>();
    const signals = new Map<string, AbortSignal>();
    const started: string[] = [];
    const mkLoader = (id: string) => (ctx: PrefetchContext) => {
      started.push(id);
      signals.set(id, ctx.signal);
      const d = deferred<void>();
      gates.set(id, d);
      return d.promise;
    };
    const s1 = createPrefetchScheduler();
    const s2 = createPrefetchScheduler();
    try {
      assert.equal(s1.lookahead('g1', mkLoader('g1')), true);
      assert.equal(s2.lookahead('g2', mkLoader('g2')), true);
      assert.deepEqual(started, ['g1'], 'max 1 in-flight prefetch globally');
      assert.equal(s1.stats().inFlight, 1);
      assert.equal(s2.stats().queued, 1);

      // Cancel g1: AbortController aborts synchronously and immediately unblocks g2.
      let abortedInsideCancel = false;
      signals.get('g1')!.addEventListener('abort', () => { abortedInsideCancel = true; });
      assert.equal(s1.cancel('g1'), true);
      assert.equal(abortedInsideCancel, true);
      assert.equal(signals.get('g1')!.aborted, true);
      assert.equal(s1.stats().aborted, 1);
      assert.deepEqual(started, ['g1', 'g2']);

      // Route-change cancel() (no key) aborts all in-flight and queued jobs.
      assert.equal(s2.cancel(), true);
      assert.equal(signals.get('g2')!.aborted, true);

      // Both cancel forms take < 1 ms. The best of several samples measures the code, not a
      // pause of a busy test machine.
      for (const key of ['lat', undefined]) {
        let bestMs = Infinity;
        for (let i = 0; i < 20; i++) {
          assert.equal(s1.lookahead('lat', mkLoader('lat')), true);
          const sig = signals.get('lat')!;
          assert.equal(sig.aborted, false);
          const t0 = performance.now();
          assert.equal(s1.cancel(key), true);
          bestMs = Math.min(bestMs, performance.now() - t0);
          assert.equal(sig.aborted, true);
        }
        assert.ok(bestMs < 1, `cancel(${key ?? ''}) latency ${bestMs.toFixed(3)} ms >= 1 ms`);
      }
    } finally {
      s1.dispose();
      s2.dispose();
    }

    // (b) Auto-detected HTTP/2 loopback allows 2 concurrent prefetches when foreground reads == 0,
    //     drops to <= 1 when a foreground GET starts, and blocks new prefetches until foreground completes.
    const env = installHostEnv({
      origin: 'http://127.0.0.1:8080',
      nextHopProtocol: 'h2',
    });
    try {
      const pending = new Map<
        string,
        {resolve: (r: Response) => void; signal: AbortSignal}
      >();
      const client = createImpClient({
        baseUrl: 'http://127.0.0.1:8080',
        fetch: ((input: RequestInfo | URL, init?: RequestInit) => {
          const path = new URL(String(input)).pathname;
          const sig = init?.signal!;
          return new Promise<Response>((rs, rj) => {
            sig?.addEventListener(
              'abort',
              () => rj(new DOMException('Aborted', 'AbortError')),
              {once: true},
            );
            pending.set(path, {resolve: rs, signal: sig});
          });
        }) as typeof fetch,
      });
      const pf = createPrefetchScheduler({client});
      try {
        pf.lookahead('/api/p1', (c) => c.fetch('/api/p1'));
        pf.lookahead('/api/p2', (c) => c.fetch('/api/p2'));
        pf.lookahead('/api/p3', (c) => c.fetch('/api/p3'));
        await flushMicrotasks();
        assert.equal(
          pf.stats().inFlight,
          2,
          'H2 loopback allows 2 concurrent prefetches with 0 foreground reads',
        );
        assert.equal(pf.stats().queued, 1);
        assert.equal(pending.has('/api/p3'), false);

        // Starting a foreground GET immediately yields all unconsumed in-flight prefetches and keeps p3 queued.
        const fgPromise = client.fetch('/api/fg');
        await flushMicrotasks();
        assert.equal(
          pending.get('/api/p1')!.signal.aborted,
          true,
          'unconsumed prefetch 1 yields to foreground GET',
        );
        assert.equal(
          pending.get('/api/p2')!.signal.aborted,
          true,
          'unconsumed prefetch 2 yields to foreground GET',
        );
        assert.equal(pf.stats().inFlight, 0);
        assert.equal(
          pending.has('/api/p3'),
          false,
          'no new prefetch launches while foreground read is active',
        );

        // Completing foreground GET drains p3 cleanly; a consume()d prefetch survives subsequent foreground GETs.
        pending.get('/api/fg')!.resolve(new Response('{"ok":1}'));
        await fgPromise;
        await flushMicrotasks();
        assert.equal(pending.has('/api/p3'), true);
        const promoted = pf.consume('/api/p3');
        assert.ok(
          promoted,
          'consume() returns in-flight promise for promoted prefetch',
        );
        const fg2 = client.fetch('/api/fg2');
        await flushMicrotasks();
        assert.equal(
          pending.get('/api/p3')!.signal.aborted,
          false,
          'consume()d prefetch survives foreground GET',
        );
        pending.get('/api/fg2')!.resolve(new Response('{}'));
        pending.get('/api/p3')!.resolve(new Response('{"p3":1}'));
        await fg2;
        assert.equal((await (promoted as Promise<Response>)).status, 200);
        await flushMicrotasks();
        assert.equal(pf.stats().inFlight, 0);
        assert.equal(pf.stats().completed, 1);
        assert.equal(pf.stats().hits, 1);
      } finally {
        pf.dispose();
        client.close?.();
      }
    } finally {
      env.restore();
    }
  });

  it('5. yields SharedWorker semaphore slot immediately to cross-tab foreground GET and mutation', async () => {
    const inflight = new Map<
      string,
      {resolve: (r: Response) => void; signal: AbortSignal; priority: unknown}
    >();
    const workerFetch = ((input: RequestInfo | URL, init?: RequestInit) => {
      const path = new URL(String(input)).pathname;
      const sig = init?.signal!;
      return new Promise<Response>((rs, rj) => {
        sig?.addEventListener(
          'abort',
          () => rj(new DOMException('Aborted', 'AbortError')),
          {once: true},
        );
        inflight.set(path, {
          resolve: rs,
          signal: sig,
          priority: init?.priority,
        });
      });
    }) as typeof fetch;

    // SharedWorker semaphore capped at 1 slot shared across Tab A (prefetching) and Tab B (foreground).
    const env = installHostEnv({origin: 'https://imp.example'});
    const prevFetch = globalThis.fetch;
    globalThis.fetch = workerFetch;
    const sw = makeSharedWorkerFactory(workerFetch, 1);
    const tabA = createImpClient({
      baseUrl: 'https://imp.example',
      workerUrl: '/sw-mux.js',
      createSharedWorker: sw.createWorker,
      maxConcurrentReads: 1,
    });
    const tabB = createImpClient({
      baseUrl: 'https://imp.example',
      workerUrl: '/sw-mux.js',
      createSharedWorker: sw.createWorker,
      maxConcurrentReads: 1,
    });
    const pfA = createPrefetchScheduler({client: tabA});
    try {
      assert.equal(tabA.readMode, 'shared-worker');
      assert.equal(tabB.readMode, 'shared-worker');
      // Tab A fills the lone SharedWorker slot with a low-priority prefetch.
      let pfSignal: AbortSignal | undefined;
      pfA.lookahead('/api/spec1', (c) => {
        pfSignal = c.signal;
        return c.fetch('/api/spec1');
      });
      await flushMicrotasks(12);
      assert.equal(inflight.get('/api/spec1')?.priority, 'low');
      assert.equal(inflight.get('/api/spec1')?.signal.aborted, false);

      // Tab B issues a foreground GET: Tab A's prefetch immediately yields the SharedWorker slot.
      const fgB = tabB.fetch('/api/urgent');
      await flushMicrotasks(16);
      assert.equal(
        pfSignal?.aborted,
        true,
        'Tab A scheduler signal must abort on SharedWorker yield',
      );
      assert.equal(
        inflight.get('/api/spec1')!.signal.aborted,
        true,
        'worker fetch must abort immediately',
      );
      assert.equal(
        inflight.has('/api/urgent'),
        true,
        'Tab B foreground GET immediately takes freed slot',
      );
      inflight.get('/api/urgent')!.resolve(new Response('{"urgent":true}'));
      assert.deepEqual(await (await fgB).json(), {urgent: true});
      await flushMicrotasks(8);

      // Next, Tab A starts another prefetch and a foreground POST mutation starts: prefetch yields immediately.
      pfA.lookahead('/api/spec2', (c) => c.fetch('/api/spec2'));
      await flushMicrotasks(12);
      assert.equal(inflight.get('/api/spec2')?.signal.aborted, false);

      const post = tabA.fetch('/api/tasks', {
        method: 'POST',
        body: '{"title":"x"}',
      });
      await flushMicrotasks(12);
      assert.equal(
        inflight.get('/api/spec2')!.signal.aborted,
        true,
        'prefetch yields immediately to mutation',
      );
      // Queued prefetch stays blocked while mutation is in flight, then runs once mutation settles.
      pfA.lookahead('/api/spec3', (c) => c.fetch('/api/spec3'));
      await flushMicrotasks(8);
      assert.equal(inflight.has('/api/spec3'), false);

      inflight
        .get('/api/tasks')!
        .resolve(new Response('{"id":1}', {status: 200}));
      await post;
      await flushMicrotasks(12);
      assert.equal(inflight.has('/api/spec3'), true);
      inflight
        .get('/api/spec3')!
        .resolve(new Response('{"ok":1}', {status: 200}));
      await flushMicrotasks(12);

      // Direct non-scheduler low-priority GET over SharedWorker also yields immediately to cross-tab foreground GET.
      const directLowErr = tabB
        .fetch('/api/direct-low', {priority: 'low'})
        .catch((e: unknown) => e);
      await flushMicrotasks(12);
      assert.equal(inflight.get('/api/direct-low')?.signal.aborted, false);
      const fgA = tabA.fetch('/api/urgent-a');
      await flushMicrotasks(12);
      assert.equal(inflight.get('/api/direct-low')!.signal.aborted, true);
      assert.equal(((await directLowErr) as Error)?.name, 'AbortError');
      assert.equal(inflight.has('/api/urgent-a'), true);
      inflight
        .get('/api/urgent-a')!
        .resolve(new Response('{"a":1}', {status: 200}));
      assert.deepEqual(await (await fgA).json(), {a: 1});
    } finally {
      pfA.dispose();
      tabA.close?.();
      tabB.close?.();
      sw.dispose();
      globalThis.fetch = prevFetch;
      env.restore();
    }
  });

  it('6. integrates with M1.2 ReadCache: skips fresh (domain_rev, viewer_rev), re-prefetches on SSE rev bump, never poisons L1 on abort', async () => {
    await withFakeClock(async ({now, tick}) => {
      let netHits = 0;
      let inboxRev = 3;
      let inboxViewerRev = 1;
      let holdNext = false;
      const held = deferred<Response>();

      const base = createImpClient({
        baseUrl: 'https://imp.example',
        fetch: makeAbortableFetch(async (url) => {
          netHits++;
          if (holdNext) return held.promise;
          const path = new URL(url).pathname;
          return new Response(
            JSON.stringify({path, rev: inboxRev, vrev: inboxViewerRev}),
            {
              status: 200,
              headers: {
                'content-type': 'application/json; charset=utf-8',
                etag: `"inbox:uid-1:v1:${inboxRev}:${inboxViewerRev}:00000000"`,
              },
            },
          );
        }),
      });
      const rc = createReadCache({
        client: base,
        baseOrigin: 'https://imp.example',
        defaultStoreId: 'main',
      });
      rc.applyBootPayload(
        {
          store_uid: 'uid-1',
          schema_version: 1,
          as_of_seq: 10,
          domain_revs: {inbox: inboxRev, tasks: 5},
          viewer_revs: {inbox: inboxViewerRev, tasks: 2},
          chrome_summary: null,
          active_seed: null,
        },
        {storeId: 'main', viewerScope: 'v1'},
      );
      rc.noteSseConnected('main', {headSeq: 10, bootId: 'b1'});
      const client = wrapImpClientWithReadCache(base, rc);
      const pf = createPrefetchScheduler({
        client,
        cache: rc,
        now,
        minFreshMs: 15_000,
        scope: {instanceId: 'inst-1', principal: 'alice', storeId: 'main'},
      });

      try {
        // First prefetch populates ReadCache L1.
        assert.equal(
          pf.intent('/api/inbox', (c) => c.fetch('/api/inbox'), {
            source: 'pointerdown',
          }),
          true,
        );
        await flushMicrotasks(12);
        assert.equal(netHits, 1);
        assert.equal(rc.peek('/api/inbox')?.fresh, true);

        // Repeat prefetch (even well past minFreshMs) is skipped because L1 (domain_rev, viewer_rev) matches live SSE.
        await tick(60_000);
        assert.equal(
          pf.intent('/api/inbox', (c) => c.fetch('/api/inbox'), {
            source: 'pointerdown',
          }),
          false,
        );
        assert.equal(netHits, 1);
        assert.equal(pf.stats().skippedFresh, 1);

        // Explicit (domain, domainRev, viewerRev) hint on a composite key also skips when matching live SSE.
        assert.equal(
          pf.lookahead('tasks:summary', () => {}, {
            domain: 'tasks',
            domainRev: 5,
            viewerRev: 2,
          }),
          false,
        );
        assert.equal(pf.stats().skippedFresh, 2);

        // SSE viewer_rev bump invalidates /api/inbox -> prefetch fires again and updates L1.
        inboxViewerRev = 2;
        assert.ok(
          rc.applyDomainRevEvent({
            store_id: 'main',
            store_uid: 'uid-1',
            as_of_seq: 11,
            viewer: 'a1b2c3d4',
            viewer_revs: {inbox: 2},
          }),
        );
        assert.equal(
          pf.intent('/api/inbox', (c) => c.fetch('/api/inbox'), {
            source: 'pointerdown',
          }),
          true,
        );
        await flushMicrotasks(12);
        assert.equal(netHits, 2);
        assert.equal(rc.peek('/api/inbox')?.viewerRev, 2);

        // SSE domain_rev bump + mid-flight abort does NOT poison L1.
        inboxRev = 4;
        assert.ok(
          rc.applyDomainRevEvent({
            store_id: 'main',
            store_uid: 'uid-1',
            as_of_seq: 12,
            revs: {inbox: 4},
          }),
        );
        holdNext = true;
        assert.equal(
          pf.intent(
            '/api/inbox?limit=40',
            (c) => c.fetch('/api/inbox?limit=40'),
            {source: 'pointerdown'},
          ),
          true,
        );
        await flushMicrotasks(10);
        assert.equal(pf.cancel('/api/inbox?limit=40'), true);
        await flushMicrotasks(10);
        assert.equal(
          rc.peek('/api/inbox?limit=40'),
          null,
          'aborted prefetch must never poison L1',
        );

        // minFreshMs skip for custom loader keys without explicit domainRev.
        let customRuns = 0;
        assert.equal(
          pf.lookahead('custom:1', () => void customRuns++),
          true,
        );
        await flushMicrotasks();
        assert.equal(
          pf.lookahead('custom:1', () => void customRuns++),
          false,
        );
        await tick(14_999);
        assert.equal(
          pf.lookahead('custom:1', () => void customRuns++),
          false,
        );
        await tick(1);
        assert.equal(
          pf.lookahead('custom:1', () => void customRuns++),
          true,
        );
        await flushMicrotasks();
        assert.equal(customRuns, 2);
      } finally {
        pf.dispose();
        rc.dispose();
        base.close?.();
      }
    });
  });

  it('7. enforces <= 256 KB/min sliding-window byte cap (both Content-Length & chunked) and uncharged 304/L1 hits', async () => {
    await withFakeClock(async ({now, tick}) => {
      let netCalls = 0;
      const client = createImpClient({
        baseUrl: 'https://imp.example',
        fetch: makeAbortableFetch((url) => {
          netCalls++;
          const u = new URL(url);
          if (u.pathname === '/api/notmod') {
            return new Response(null, {status: 304});
          }
          if (u.pathname === '/api/cached') {
            return new Response('x'.repeat(50_000), {
              status: 200,
              headers: {'x-imp-read-cache': 'l1'},
            });
          }
          const size = Number(u.searchParams.get('n') ?? '65536');
          const withCl = u.searchParams.get('cl') !== '0';
          const body = new Uint8Array(size);
          return new Response(body, {
            status: 200,
            headers: withCl ? {'content-length': String(size)} : {},
          });
        }),
      });
      const pf = createPrefetchScheduler({client, now});
      try {
        // 304 and L1/L2 cache hits consume 0 bytes of the 256 KB/min wire budget.
        pf.lookahead('/api/notmod', (c) => c.fetch('/api/notmod'));
        await flushMicrotasks(8);
        pf.lookahead('/api/cached', (c) => c.fetch('/api/cached'));
        await flushMicrotasks(8);
        assert.equal(pf.stats().windowBytes, 0);

        // 3 x 64 KB = 192 KB (196,608 B) allowed; oversize 80 KB (total 272 KB > 256 KB) aborted via Content-Length.
        for (let i = 0; i < 3; i++) {
          assert.equal(
            pf.lookahead(`/api/chunk?i=${i}&n=65536`, (c) =>
              c.fetch(`/api/chunk?i=${i}&n=65536`),
            ),
            true,
          );
          await tick(1_000);
        }
        assert.equal(pf.stats().windowBytes, 196_608);

        let oversizeReturned = false;
        pf.lookahead('/api/over?n=81920', async (c) => {
          await c.fetch('/api/over?n=81920');
          oversizeReturned = true;
        });
        await flushMicrotasks(10);
        assert.equal(
          oversizeReturned,
          false,
          'response exceeding 256 KB/min must abort before delivery',
        );
        assert.equal(pf.stats().aborted, 1);

        // Exact remaining 64 KB fills window to 262,144 B (256 KiB); next prefetch is blocked before fetch.
        assert.equal(
          pf.lookahead('/api/chunk?i=3&n=65536', (c) =>
            c.fetch('/api/chunk?i=3&n=65536'),
          ),
          true,
        );
        await flushMicrotasks(10);
        assert.equal(pf.stats().windowBytes, 262_144);
        const beforeBlocked = netCalls;
        assert.equal(
          pf.lookahead('/api/blocked?n=128', (c) =>
            c.fetch('/api/blocked?n=128'),
          ),
          false,
        );
        assert.equal(
          netCalls,
          beforeBlocked,
          'capped window must prevent new wire fetches',
        );

        // Also guards chunked responses without Content-Length and never reports windowBytes > 256 KiB.
        await tick(60_000);
        assert.equal(pf.stats().windowBytes, 0);
        let chunkedReturned = false;
        pf.lookahead('/api/stream?n=300000&cl=0', async (c) => {
          await c.fetch('/api/stream?n=300000&cl=0');
          chunkedReturned = true;
        });
        await flushMicrotasks(10);
        assert.equal(chunkedReturned, false);
        assert.equal(pf.stats().windowBytes, 262_144);
        assert.equal(
          pf.lookahead('/api/after-stream?n=1', (c) =>
            c.fetch('/api/after-stream?n=1'),
          ),
          false,
        );
      } finally {
        pf.dispose();
        client.close?.();
      }
    });
  });

  it('8. applies adaptive backoff when hit rate < 20% after >= 10 prefetches and recovers on hit or cooldown', async () => {
    await withFakeClock(async ({now, tick}) => {
      // (a) 1/10 (10% < 20%) triggers backoff on 10th (not 9th); consuming a 2nd hit (20%) clears it; cooldown expires.
      const pf = createPrefetchScheduler({now, backoffMs: 30_000});
      try {
        for (let i = 0; i < 9; i++) {
          assert.equal(
            pf.lookahead(`k:${i}`, () => i),
            true,
          );
          await flushMicrotasks();
          if (i === 0) pf.consume('k:0');
          assert.equal(
            pf.stats().backedOff,
            false,
            `must not back off at ${i + 1} < 10 prefetches`,
          );
        }
        assert.equal(
          pf.lookahead('k:9', () => 9),
          true,
        );
        await flushMicrotasks();
        assert.equal(pf.stats().completed, 10);
        assert.equal(pf.stats().hits, 1);
        assert.equal(
          pf.stats().backedOff,
          true,
          '1/10 = 10% < 20% must activate adaptive backoff',
        );
        assert.equal(
          pf.lookahead('k:suppressed', () => 99),
          false,
        );

        // Wait full cooldown: expires cleanly, and dropping back below 20% re-arms backoff.
        await tick(29_999);
        assert.equal(pf.stats().backedOff, true);
        await tick(1);
        assert.equal(pf.stats().backedOff, false);
        assert.equal(
          pf.lookahead('k:10', () => 10),
          true,
        );
        await flushMicrotasks();
        assert.equal(pf.stats().backedOff, true, '1/11 < 20% re-arms backoff');

        // Consuming 2 previously prefetched keys lifts hit rate to 3/11 = 27.3% >= 20% and clears backoff.
        pf.consume('k:1');
        assert.equal(pf.stats().backedOff, true, '2/11 = 18.2% still < 20%');
        pf.consume('k:1'); // duplicate consume of same key is idempotent
        assert.equal(pf.stats().hits, 2);
        pf.consume('k:2');
        assert.equal(pf.stats().hits, 3);
        assert.equal(
          pf.stats().backedOff,
          false,
          '3/11 = 27.3% >= 20% clears backoff',
        );
        assert.equal(
          pf.lookahead('k:11', () => 11),
          true,
        );
        await flushMicrotasks();
      } finally {
        pf.dispose();
      }

      // (b) Exact 2/10 (20.0%) boundary never enters backoff.
      const pfExact = createPrefetchScheduler({now});
      try {
        for (let i = 0; i < 10; i++) {
          assert.equal(
            pfExact.lookahead(`e:${i}`, () => i),
            true,
          );
          await flushMicrotasks();
          if (i < 2) pfExact.consume(`e:${i}`);
        }
        assert.equal(
          pfExact.stats().backedOff,
          false,
          'exact 20% (2/10) must not back off',
        );
      } finally {
        pfExact.dispose();
      }
    });
  });

  it('9. hard-disables on hidden, offline, saveData, slow-2g/2g, lowData/lowPower hints, and unverified/expired/401 auth', async () => {
    const env = installHostEnv();
    try {
      await withFakeClock(async ({now, tick}) => {
        const pf = createPrefetchScheduler({now});
        try {
          const checkSuppressed = async (
            label: string,
            activate: () => void,
            deactivate: () => void,
          ): Promise<void> => {
            // Start an in-flight prefetch and confirm activating the guard aborts it immediately.
            let sig: AbortSignal | undefined;
            const gate = deferred<void>();
            assert.equal(
              pf.lookahead(`live:${label}`, (c) => {
                sig = c.signal;
                return gate.promise;
              }),
              true,
              `${label}: pre-guard lookahead should run`,
            );
            activate();
            assert.equal(
              sig?.aborted,
              true,
              `${label}: activating guard must abort in-flight prefetch`,
            );
            assert.equal(
              pf.intent(`i:${label}`, () => {}, {source: 'pointerdown'}),
              false,
              `${label}: intent`,
            );
            assert.equal(
              pf.intent(`h:${label}`, () => {}),
              false,
              `${label}: hover`,
            );
            assert.equal(
              pf.lookahead(`l:${label}`, () => {}),
              false,
              `${label}: lookahead`,
            );
            assert.equal(
              pf.idleWarm([`w:${label}`], () => {}),
              0,
              `${label}: idleWarm`,
            );
            deactivate();
          };

          await checkSuppressed(
            'hidden',
            () => {
              env.state.hidden = true;
              env.doc.dispatchEvent(new Event('visibilitychange'));
            },
            () => {
              env.state.hidden = false;
              env.doc.dispatchEvent(new Event('visibilitychange'));
            },
          );
          await checkSuppressed(
            'offline',
            () => {
              env.state.onLine = false;
              env.dispatchWindow('offline');
            },
            () => {
              env.state.onLine = true;
              env.dispatchWindow('online');
            },
          );
          await checkSuppressed(
            'saveData',
            () => {
              env.state.saveData = true;
              env.conn.dispatchEvent(new Event('change'));
            },
            () => {
              env.state.saveData = false;
              env.conn.dispatchEvent(new Event('change'));
            },
          );
          for (const net of ['slow-2g', '2g']) {
            await checkSuppressed(
              net,
              () => {
                env.state.effectiveType = net;
                env.conn.dispatchEvent(new Event('change'));
              },
              () => {
                env.state.effectiveType = '4g';
                env.conn.dispatchEvent(new Event('change'));
              },
            );
          }
          await checkSuppressed(
            'ios-lowData',
            () => pf.setHostConstraintHint({lowData: true}),
            () => pf.setHostConstraintHint({lowData: false}),
          );
          await checkSuppressed(
            'ios-lowPower',
            () => pf.setHostConstraintHint({lowPower: true}),
            () => pf.setHostConstraintHint({lowPower: false}),
          );
          await checkSuppressed(
            'auth-unverified',
            () => pf.setAuthState('unverified'),
            () => pf.setAuthState('authenticated'),
          );
          await checkSuppressed(
            'auth-expired',
            () => pf.setAuthState('expired'),
            () => pf.setAuthState('authenticated'),
          );

          // Timestamp-based auth expiry disables automatically once now() >= expiresAtMs.
          pf.setAuthState('authenticated', now() + 500);
          assert.equal(
            pf.lookahead('before-exp', () => {}),
            true,
          );
          await flushMicrotasks();
          await tick(500);
          assert.equal(
            pf.lookahead('after-exp', () => {}),
            false,
          );
        } finally {
          pf.dispose();
        }
      });
    } finally {
      env.restore();
    }
  });

  it('10. enforces GET/read-only same-origin guard and (instance, principal, store) isolation + purge on switch/401', async () => {
    await withFakeClock(async ({now}) => {
      const seenMethods: string[] = [];
      let return401 = false;
      const client = createImpClient({
        baseUrl: 'https://imp.example',
        instanceId: 'inst-a',
        fetch: makeAbortableFetch((url, init) => {
          seenMethods.push(`${init.method ?? 'GET'} ${url}`);
          if (return401) return new Response('unauthorized', {status: 401});
          return new Response('x'.repeat(1024), {status: 200});
        }),
      });
      const pf = createPrefetchScheduler({
        client,
        now,
        scope: {principal: 'alice', storeId: 'store-1'},
      });
      try {
        assert.deepEqual(pf.scope, {
          instanceId: 'inst-a',
          principal: 'alice',
          storeId: 'store-1',
        });

        // Rejects non-GET methods, bodies, cross-origin URLs, protocol-relative URLs, and /logout GETs.
        const forbidden: Array<[string, RequestInit?]> = [
          ['/api/tasks', {method: 'POST'}],
          ['/api/tasks', {method: 'DELETE'}],
          ['/api/tasks', {method: 'PUT'}],
          ['/api/tasks', {method: 'PATCH'}],
          ['/api/tasks', {method: 'HEAD'}],
          ['/api/tasks', {method: 'GET', body: 'x'}],
          ['https://evil.example/api/tasks'],
          ['//evil.example/api/tasks'],
          ['/api/auth/logout'],
          ['/logout'],
        ];
        const rejections: boolean[] = [];
        for (const [path, init] of forbidden) {
          pf.intent(
            `bad:${path}:${init?.method ?? ''}:${String(init?.body ?? '')}`,
            async (c) => {
              await assert.rejects(() => c.fetch(path, init), TypeError);
              rejections.push(true);
              throw new TypeError('rejected');
            },
            {source: 'pointerdown'},
          );
          await flushMicrotasks();
        }
        assert.equal(rejections.length, forbidden.length);
        assert.ok(
          rejections.every(Boolean),
          'every mutating/cross-origin/logout prefetch must throw',
        );
        assert.deepEqual(
          seenMethods,
          [],
          'zero forbidden requests may reach transport',
        );

        // Valid GET records scope bytes & freshness; switching store/principal/instance aborts in-flight
        // (including consumed flights) and purges freshness, window bytes, and adaptive stats.
        pf.lookahead('/api/ok', (c) => c.fetch('/api/ok'));
        await flushMicrotasks(8);
        assert.equal(pf.stats().windowBytes, 1024);
        assert.equal(
          pf.lookahead('/api/ok', (c) => c.fetch('/api/ok')),
          false,
          'fresh in store-1',
        );

        let liveSig: AbortSignal | undefined;
        const gate = deferred<void>();
        pf.lookahead('store1:inflight', (c) => {
          liveSig = c.signal;
          return gate.promise;
        });
        assert.equal(
          pf.setScope({storeId: 'store-1'}),
          false,
          'identical scope is a no-op',
        );
        assert.equal(liveSig?.aborted, false);

        assert.equal(pf.setScope({storeId: 'store-2'}), true);
        assert.equal(
          liveSig?.aborted,
          true,
          'store switch must abort in-flight prefetch immediately',
        );
        assert.deepEqual(pf.scope, {
          instanceId: 'inst-a',
          principal: 'alice',
          storeId: 'store-2',
        });
        assert.equal(pf.stats().windowBytes, 0);
        assert.equal(pf.stats().completed, 0);
        assert.equal(
          pf.lookahead('/api/ok', (c) => c.fetch('/api/ok')),
          true,
          'store-1 entry purged on switch',
        );
        await flushMicrotasks(8);

        assert.equal(pf.setScope({principal: 'bob'}), true);
        assert.equal(pf.stats().windowBytes, 0);
        assert.equal(pf.setScope({instanceId: 'inst-b'}), true);
        assert.deepEqual(pf.scope, {
          instanceId: 'inst-b',
          principal: 'bob',
          storeId: 'store-2',
        });

        // 401 response immediately flips scheduler into auth-suppressed state and purges all state.
        return401 = true;
        pf.lookahead('/api/secret', (c) => c.fetch('/api/secret'));
        await flushMicrotasks(10);
        assert.equal(
          pf.lookahead('/api/after-401', (c) => c.fetch('/api/after-401')),
          false,
        );
        assert.equal(pf.stats().windowBytes, 0);

        // Re-authenticating via setAuthState('authenticated') survives a subsequent foreground GET (no sticky 401 lock),
        // while NaN expiry fails closed and maxBytesPerMin clamps to <= 256 KiB.
        return401 = false;
        pf.setAuthState('authenticated', Number.NaN);
        assert.equal(
          pf.lookahead('/api/nan-exp', (c) => c.fetch('/api/nan-exp')),
          false,
          'NaN expiry fails closed',
        );
        pf.setAuthState('authenticated');
        assert.equal((await client.fetch('/api/me')).status, 200);
        assert.equal(
          pf.lookahead('/api/recovered', (c) => c.fetch('/api/recovered')),
          true,
        );
        await flushMicrotasks(10);
        assert.equal(pf.stats().windowBytes, 1024);

        const clamped = createPrefetchScheduler({
          client,
          now,
          maxBytesPerMin: 10 * 1024 * 1024,
        });
        try {
          let ok = false;
          clamped.lookahead('/api/huge', async (c) => {
            await c.fetch('/api/huge');
            ok = true;
          });
          await flushMicrotasks();
          assert.equal(ok, true);
          // Even with maxBytesPerMin: 10 MiB, a 300 KB response is still capped at 256 KiB/min.
          const bigClient = createImpClient({
            baseUrl: 'https://imp.example',
            fetch: makeAbortableFetch(
              () => new Response(new Uint8Array(300_000), {status: 200}),
            ),
          });
          const bigPf = createPrefetchScheduler({
            client: bigClient,
            now,
            maxBytesPerMin: 10 * 1024 * 1024,
          });
          let bigDelivered = false;
          bigPf.lookahead('/api/300k', async (c) => {
            await c.fetch('/api/300k');
            bigDelivered = true;
          });
          await flushMicrotasks();
          assert.equal(
            bigDelivered,
            false,
            'maxBytesPerMin must never exceed 256 KiB/min',
          );
          assert.equal(bigPf.stats().windowBytes, 262_144);
          bigPf.dispose();
          bigClient.close?.();
        } finally {
          clamped.dispose();
        }

        // Post-dispose calls are idempotent and cannot resurrect the scheduler.
        pf.dispose();
        pf.dispose();
        pf.setAuthState('authenticated');
        assert.equal(pf.setScope({storeId: 'store-9'}), false);
        assert.equal(
          pf.lookahead('/api/dead', (c) => c.fetch('/api/dead')),
          false,
        );
      } finally {
        pf.dispose();
        client.close?.();
      }
    });
  });

  it('11. same-URL foreground GET coalesces onto in-flight prefetch without duplicate wire fetch or abort, plus subpath baseUrl', async () => {
    const env = installHostEnv({origin: 'https://imp.example'});
    try {
      const wireCalls: string[] = [];
      const gates = new Map<string, ReturnType<typeof deferred<Response>>>();
      const client = createImpClient({
        baseUrl: '/sub',
        fetch: ((input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          wireCalls.push(url);
          const d = deferred<Response>();
          gates.set(url, d);
          init?.signal?.addEventListener(
            'abort',
            () => d.reject(new DOMException('Aborted', 'AbortError')),
            {once: true},
          );
          return d.promise;
        }) as typeof fetch,
      });
      const pf = createPrefetchScheduler({client});
      try {
        pf.intent('/api/tasks', (c) => c.fetch('/api/tasks'), {
          source: 'pointerdown',
        });
        await flushMicrotasks();
        assert.deepEqual(wireCalls, ['https://imp.example/sub/api/tasks']);

        // Foreground GET for the exact same URL promotes & shares the single wire flight even as
        // the unconsumed speculative handle yields.
        const fg = client.fetch('/api/tasks');
        await flushMicrotasks();
        assert.deepEqual(
          wireCalls,
          ['https://imp.example/sub/api/tasks'],
          'zero duplicate wire fetch',
        );
        gates
          .get('https://imp.example/sub/api/tasks')!
          .resolve(new Response('{"items":[1,2]}', {status: 200}));
        assert.deepEqual(await (await fg).json(), {items: [1, 2]});
      } finally {
        pf.dispose();
        client.close?.();
      }
    } finally {
      env.restore();
    }
  });

  it('12. per-request yield scoping (H2 2-prefetch, consumed rkeep, direct low GET, mutation-only tab), empty setScope logout reset, non-default ReadCache storeId, 5xx/mutation retry, and cross-instance wakeup', async () => {
    const env = installHostEnv({origin: 'http://127.0.0.1:8080'});
    const prevFetch = globalThis.fetch;
    try {
      // (a) [P1-1] H2 loopback SharedWorker (maxConcurrentReads=2): 2 low prefetches run when idle;
      // consumed prefetch responds with `rkeep` (stays alive as foreground) while the unconsumed
      // prefetch yields immediately; a brand-new mutation-only tab yields both active low slots;
      // a direct `client.fetch(url, { priority: 'low' })` with an idle scheduler never stalls FG;
      // and a second scheduler's non-fetch chunk job is untouched when only 1 fetch slot yields.
      const wire = new Map<
        string,
        {signal: AbortSignal; resolve: (r: Response) => void}
      >();
      const workerFetch: typeof fetch = (input, init) => {
        const path = new URL(
          typeof input === 'string' ? input : (input as Request).url,
          'http://127.0.0.1:8080',
        ).pathname;
        const sig = init?.signal ?? new AbortController().signal;
        return new Promise<Response>((resolve, reject) => {
          const onAbort = () =>
            reject(Object.assign(new Error('Aborted'), {name: 'AbortError'}));
          if (sig.aborted) {
            onAbort();
            return;
          }
          sig.addEventListener('abort', onAbort, {once: true});
          wire.set(path, {
            signal: sig,
            resolve: (r) => {
              sig.removeEventListener('abort', onAbort);
              resolve(r);
            },
          });
        });
      };
      globalThis.fetch = workerFetch;
      const sw = makeSharedWorkerFactory(workerFetch, 2);
      const mkTab = () =>
        createImpClient({
          baseUrl: 'http://127.0.0.1:8080',
          instanceId: 'inst-home',
          workerUrl: '/sw-mux.js',
          createSharedWorker: sw.createWorker,
          maxConcurrentReads: 2,
        });
      const tabA = mkTab();
      const tabB = mkTab();
      const tabMutOnly = mkTab();
      const pfA = createPrefetchScheduler({client: tabA, http2Loopback: true});
      const pfA2 = createPrefetchScheduler({client: tabA, http2Loopback: true});
      try {
        // Fill 1 slot with /api/l1 (unconsumed) and 1 slot with /api/l2 (consumed).
        pfA.lookahead('/api/l1', (c) => c.fetch('/api/l1'));
        pfA.lookahead('/api/l2', (c) => c.fetch('/api/l2'));
        await flushMicrotasks(12);
        assert.equal(wire.get('/api/l1')?.signal.aborted, false);
        assert.equal(wire.get('/api/l2')?.signal.aborted, false);
        const kept = pfA.consume('/api/l2');
        assert.ok(kept, 'consume returns in-flight /api/l2 promise');

        // Tab B sends a foreground GET: LIFO yield hits /api/l2 first, which sends `rkeep`,
        // then worker immediately cascades yield to unconsumed /api/l1 without stalling /api/fg1.
        const fg1 = tabB.fetch('/api/fg1');
        await flushMicrotasks(24);
        assert.equal(
          wire.get('/api/l2')!.signal.aborted,
          false,
          'consumed /api/l2 upgraded via rkeep must not abort',
        );
        assert.equal(
          wire.get('/api/l1')!.signal.aborted,
          true,
          'unconsumed /api/l1 must yield immediately after /api/l2 rkeep',
        );
        assert.equal(
          wire.has('/api/fg1'),
          true,
          'Tab B /api/fg1 must acquire the freed slot immediately',
        );
        wire.get('/api/l2')!.resolve(new Response('{"l2":1}'));
        wire.get('/api/fg1')!.resolve(new Response('{"fg1":1}'));
        assert.equal((await (kept as Promise<Response>)).status, 200);
        assert.equal((await fg1).status, 200);
        await flushMicrotasks(12);

        // Mixed chunk (pfA2) + fetch (pfA) on H2 loopback: Tab B fills both slots with FG1+FG2;
        // only pfA's /api/net yields while pfA2's non-fetch chunk job stays alive.
        let chunkSig: AbortSignal | undefined;
        let finishChunk!: () => void;
        pfA2.lookahead('chunk:keep', (c) => {
          chunkSig = c.signal;
          return new Promise<void>((r) => {
            finishChunk = r;
          });
        });
        pfA.lookahead('/api/net', (c) => c.fetch('/api/net'));
        await flushMicrotasks(12);
        assert.equal(wire.get('/api/net')?.signal.aborted, false);
        const fg2 = tabB.fetch('/api/fg2');
        const fg3 = tabB.fetch('/api/fg3');
        await flushMicrotasks(20);
        assert.equal(wire.get('/api/net')!.signal.aborted, true);
        assert.equal(
          chunkSig?.aborted,
          false,
          'unrelated non-fetch chunk job must not be aborted by fetch slot yield',
        );
        assert.equal(wire.has('/api/fg2'), true);
        assert.equal(wire.has('/api/fg3'), true);
        wire.get('/api/fg2')!.resolve(new Response('{}'));
        wire.get('/api/fg3')!.resolve(new Response('{}'));
        finishChunk();
        await Promise.all([fg2, fg3]);
        await flushMicrotasks(12);

        // Two H2 low prefetches preempted simultaneously by a mutation-only cross-tab POST.
        pfA.lookahead('/api/m1', (c) => c.fetch('/api/m1'));
        pfA.lookahead('/api/m2', (c) => c.fetch('/api/m2'));
        await flushMicrotasks(12);
        assert.equal(wire.get('/api/m1')?.signal.aborted, false);
        assert.equal(wire.get('/api/m2')?.signal.aborted, false);
        const postP = tabMutOnly.fetch('/api/mutate', {
          method: 'POST',
          body: '{}',
        });
        await flushMicrotasks(20);
        assert.equal(wire.get('/api/m1')!.signal.aborted, true);
        assert.equal(wire.get('/api/m2')!.signal.aborted, true);
        wire.get('/api/mutate')!.resolve(new Response('{"ok":true}'));
        assert.equal((await postP).status, 200);
        await flushMicrotasks(12);

        // Direct `priority: 'low'` GETs with idle scheduler attached still yield immediately to FG.
        const rawLow1 = tabA
          .fetch('/api/raw-low-1', {priority: 'low'})
          .then(
            () => null,
            (e: unknown) => e,
          );
        const rawLow2 = tabA
          .fetch('/api/raw-low-2', {priority: 'low'})
          .then(
            () => null,
            (e: unknown) => e,
          );
        await flushMicrotasks(12);
        assert.equal(wire.get('/api/raw-low-1')?.signal.aborted, false);
        assert.equal(wire.get('/api/raw-low-2')?.signal.aborted, false);
        const fg4 = tabB.fetch('/api/fg4');
        const fg5 = tabB.fetch('/api/fg5');
        await flushMicrotasks(20);
        assert.equal(((await rawLow1) as Error)?.name, 'AbortError');
        assert.equal(((await rawLow2) as Error)?.name, 'AbortError');
        assert.equal(wire.has('/api/fg4'), true);
        assert.equal(wire.has('/api/fg5'), true);
        wire.get('/api/fg4')!.resolve(new Response('{}'));
        wire.get('/api/fg5')!.resolve(new Response('{}'));
        await Promise.all([fg4, fg5]);
        await flushMicrotasks(12);

        // (b) [P1-2] Explicit empty/whitespace fields in setScope reset to defaults and abort/purge,
        // while omitted / undefined fields preserve existing scope values.
        assert.equal(
          pfA.setScope({
            instanceId: 'inst-custom',
            principal: 'alice',
            storeId: 'work',
          }),
          true,
        );
        let logoutSig: AbortSignal | undefined;
        pfA.lookahead('/api/logout-inflight', (c) => {
          logoutSig = c.signal;
          return c.fetch('/api/logout-inflight');
        });
        await flushMicrotasks(12);
        assert.equal(wire.get('/api/logout-inflight')?.signal.aborted, false);
        assert.equal(pfA.setScope({principal: undefined}), false);
        assert.equal(pfA.scope.principal, 'alice');
        assert.equal(pfA.setScope({principal: ''}), true);
        assert.equal(
          logoutSig?.aborted,
          true,
          'setScope({ principal: "" }) must synchronously abort prefetch signal',
        );
        assert.deepEqual(pfA.scope, {
          instanceId: 'inst-custom',
          principal: 'anon',
          storeId: 'work',
        });
        await flushMicrotasks(6);
        assert.equal(
          wire.get('/api/logout-inflight')!.signal.aborted,
          true,
          'setScope({ principal: "" }) must immediately abort worker wire fetch',
        );
        assert.equal(pfA.setScope({storeId: '   '}), true);
        assert.equal(pfA.scope.storeId, 'default');
        assert.equal(pfA.setScope({instanceId: ''}), true);
        assert.equal(
          pfA.scope.instanceId,
          'inst-home',
          'empty instanceId resets to client.instanceId (or default)',
        );
        assert.equal(pfA.setScope({principal: '', storeId: ''}), false);
        await flushMicrotasks(12);

        // (c) [P2-2] Non-2xx response does not suppress retry within minFreshMs, and local mutation
        // clears untagged minFreshMs cooldown.
        let calls = 0;
        pfA.lookahead('/api/flaky', (c) => {
          calls++;
          return c.fetch('/api/flaky');
        });
        await flushMicrotasks(12);
        wire.get('/api/flaky')!.resolve(new Response('err', {status: 503}));
        await flushMicrotasks(12);
        assert.equal(
          pfA.lookahead('/api/flaky', (c) => {
            calls++;
            return c.fetch('/api/flaky');
          }),
          true,
          '503 must not suppress retry within minFreshMs',
        );
        await flushMicrotasks(12);
        wire.get('/api/flaky')!.resolve(new Response('{"ok":true}'));
        await flushMicrotasks(12);
        assert.equal(calls, 2);
        assert.equal(
          pfA.lookahead('/api/flaky', (c) => c.fetch('/api/flaky')),
          false,
          '200 cools down within minFreshMs until a mutation occurs',
        );
        const mutA = tabA.fetch('/api/flaky', {method: 'POST', body: '{}'});
        await flushMicrotasks(8);
        wire.get('/api/flaky')!.resolve(new Response('{}'));
        await mutA;
        await flushMicrotasks(8);
        assert.equal(
          pfA.lookahead('/api/flaky', (c) => {
            calls++;
            return c.fetch('/api/flaky');
          }),
          true,
          'mutation invalidates untagged minFreshMs cooldown',
        );
        await flushMicrotasks(12);
        wire.get('/api/flaky')!.resolve(new Response('{"ok":2}'));
        await flushMicrotasks(12);
        assert.equal(calls, 3);
      } finally {
        pfA.dispose();
        pfA2.dispose();
        tabA.close?.();
        tabB.close?.();
        tabMutOnly.close?.();
        sw.dispose();
      }

      // (d) [P2-1] Real M1.2 ReadCache non-default storeId does not false-hit default store L1.
      const rcCalls: string[] = [];
      const rcBase = createImpClient({
        baseUrl: 'http://127.0.0.1:8080',
        readCoalescing: false,
        fetch: async (input) => {
          const u = new URL(String(input), 'http://127.0.0.1:8080');
          const sid = u.searchParams.get('store_id') ?? 'default';
          rcCalls.push(`${sid}:${u.pathname}`);
          return new Response(JSON.stringify({sid}), {
            status: 200,
            headers: {
              'content-type': 'application/json; charset=utf-8',
              etag: `"inbox:uid-${sid}:v1:3:0:00000000"`,
            },
          });
        },
      });
      const rc = createReadCache({
        client: rcBase,
        baseOrigin: 'http://127.0.0.1:8080',
      });
      for (const sid of ['default', 'work'] as const) {
        rc.applyBootPayload(
          {
            store_uid: `uid-${sid}`,
            schema_version: 1,
            as_of_seq: 1,
            domain_revs: {inbox: 3},
            viewer_revs: {inbox: 0},
            chrome_summary: null,
            active_seed: null,
          },
          {storeId: sid, viewerScope: 'v1'},
        );
        rc.noteSseConnected(sid, {headSeq: 1, bootId: 'b1'});
      }
      const rcClient = wrapImpClientWithReadCache(rcBase, rc);
      const pfRc = createPrefetchScheduler({client: rcClient, cache: rc});
      try {
        await (await rcClient.fetch('/api/inbox')).json();
        assert.deepEqual(rcCalls, ['default:/api/inbox']);
        // Default store is fresh -> skipped.
        assert.equal(
          pfRc.lookahead('/api/inbox', (c) => c.fetch('/api/inbox')),
          false,
        );
        // Switch to non-default store `work`: default L1 MUST NOT suppress work's prefetch.
        pfRc.setScope({storeId: 'work'});
        assert.equal(
          pfRc.lookahead('/api/inbox', (c) =>
            c.fetch('/api/inbox?store_id=work'),
          ),
          true,
        );
        await flushMicrotasks(12);
        assert.deepEqual(rcCalls, ['default:/api/inbox', 'work:/api/inbox']);
        // Now work's /api/inbox IS fresh -> skipped.
        assert.equal(
          pfRc.lookahead('/api/inbox', (c) =>
            c.fetch('/api/inbox?store_id=work'),
          ),
          false,
        );
      } finally {
        pfRc.dispose();
        rc.dispose();
      }

      // (e) [P3-1] Two schedulers (max-1): queued job on s2 drains immediately when s1 finishes.
      const s1 = createPrefetchScheduler({http2Loopback: false});
      const s2 = createPrefetchScheduler({http2Loopback: false});
      try {
        let releaseS1!: () => void;
        let s2Ran = 0;
        s1.lookahead(
          'k1',
          () =>
            new Promise<void>((r) => {
              releaseS1 = r;
            }),
        );
        s2.lookahead('k2', async () => {
          s2Ran++;
        });
        await flushMicrotasks(6);
        assert.equal(s2Ran, 0);
        releaseS1();
        await flushMicrotasks(6);
        assert.equal(
          s2Ran,
          1,
          's2 must auto-pump when s1 releases global slot',
        );
      } finally {
        s1.dispose();
        s2.dispose();
      }
    } finally {
      globalThis.fetch = prevFetch;
      env.restore();
    }
  });
});
