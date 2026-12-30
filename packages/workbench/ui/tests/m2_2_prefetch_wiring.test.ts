// M2.2 deterministic unit + real Chromium CDP integration suite for wiring
// @imp/core/prefetch across Workbench, Swarm, Tasks, Flywheel, Models, Views,
// and Diff Mode (specs/instant-local-ui.md M2.2).

import assert from 'node:assert/strict';
import {type ChildProcess, spawn} from 'node:child_process';
import {existsSync, mkdtempSync, readdirSync, readFileSync, rmSync} from 'node:fs';
import {createServer, type Server, type ServerResponse} from 'node:http';
import {registerHooks} from 'node:module';
import {createServer as createNetServer} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';

import {type CdpClient, connectCdp, findChromeBin, resolveTmpParent} from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..', '..');
const CHROME_BIN = process.env['IMP_SKIP_CDP'] === '1' ? null : findChromeBin();

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme' || specifier.startsWith('@imp/theme/')) {
      const sub = specifier === '@imp/theme' ? 'index' : specifier.slice('@imp/theme/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if ((specifier.startsWith('./') || specifier.startsWith('../')) && context.parentURL?.startsWith('file:')) {
      const base = dirname(fileURLToPath(context.parentURL));
      const clean = specifier.replace(/\.js$/, '');
      const ts = resolve(base, `${clean}.ts`);
      if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
    }
    return nextResolve(specifier, context);
  },
});

const gAny = globalThis as Record<string, unknown>;
if (typeof gAny['HTMLElement'] === 'undefined') gAny['HTMLElement'] = class extends EventTarget {};
if (typeof gAny['Element'] === 'undefined') gAny['Element'] = gAny['HTMLElement'];
if (typeof gAny['customElements'] === 'undefined') {
  const defs = new Map<string, unknown>();
  gAny['customElements'] = {
    get: (n: string) => defs.get(n),
    define: (n: string, c: unknown) => { defs.set(n, c); },
    whenDefined: async () => undefined,
  };
}

const PLUGINS = ['workbench', 'swarm', 'tasks', 'flywheel', 'models', 'views', 'diff'] as const;

function listRuntimeTs(plugin: string): string[] {
  const dir = resolve(REPO_ROOT, 'packages', plugin, 'ui');
  return readdirSync(dir)
    .filter((f) => f.endsWith('.ts') && !f.endsWith('.d.ts'))
    .sort()
    .map((f) => join(dir, f));
}

function flush(): Promise<void> {
  return new Promise<void>((r) => setImmediate(() => setImmediate(r)));
}

function jsonRes(body: unknown, status = 200, headers: Record<string, string> = {}): Response {
  return new Response(status === 304 ? null : JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

function makeFakeEl(
  attrs: Record<string, string>,
  parent: FakeEl | null = null,
): FakeEl {
  const dataset: Record<string, string> = {};
  for (const [k, v] of Object.entries(attrs)) {
    if (k.startsWith('data-')) {
      const camel = k.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      dataset[camel] = v;
    }
  }
  const matchesSimple = (el: FakeEl, sel: string): boolean => {
    const parts = [...sel.matchAll(/\[([^\]=^]+)(?:(\^?=)"([^"]*)")?\]/g)];
    if (!parts.length) return false;
    return parts.every((m) => {
      const val = el.attrs[m[1]!];
      if (val === undefined) return false;
      if (!m[2]) return true;
      return m[2] === '^=' ? val.startsWith(m[3]!) : val === m[3]!;
    });
  };
  const matchesCompound = (el: FakeEl, sel: string): boolean => {
    const chain = sel.trim().split(/\s+/).filter(Boolean);
    if (!chain.length || !matchesSimple(el, chain[chain.length - 1]!)) return false;
    let cur: FakeEl | null = el.parent;
    for (let i = chain.length - 2; i >= 0; i--) {
      while (cur && !matchesSimple(cur, chain[i]!)) cur = cur.parent;
      if (!cur) return false;
      cur = cur.parent;
    }
    return true;
  };
  const self: FakeEl = {
    attrs,
    dataset,
    parent,
    contains(node: Node | null): boolean {
      let cur = node as unknown as FakeEl | null;
      while (cur) {
        if (cur === self) return true;
        cur = cur.parent;
      }
      return false;
    },
    closest(selector: string): FakeEl | null {
      const alts = selector.split(',');
      let cur: FakeEl | null = self;
      while (cur) {
        for (const alt of alts) {
          if (matchesCompound(cur, alt)) return cur;
        }
        cur = cur.parent;
      }
      return null;
    },
  };
  return self;
}

interface FakeEl {
  readonly attrs: Record<string, string>;
  readonly dataset: Record<string, string>;
  readonly parent: FakeEl | null;
  contains(node: Node | null): boolean;
  closest(selector: string): FakeEl | null;
}

async function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.once('error', rej);
    s.listen(0, '127.0.0.1', () => {
      const addr = s.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      s.close((err) => (err ? rej(err) : res(port)));
    });
  });
}

async function waitUntil(fn: () => Promise<boolean> | boolean, label: string, timeoutMs = 10_000): Promise<void> {
  const dl = Date.now() + timeoutMs;
  while (Date.now() < dl) {
    if (await fn()) return;
    await new Promise((r) => setTimeout(r, 25));
  }
  throw new Error(`timed out waiting for ${label}`);
}

describe('M2.2 @imp/core/prefetch wiring across all 7 plugin UIs', () => {
  it('1. deletes legacy S5e/S7a/S7b/navDwell ad-hoc prefetch code and wires @imp/core/prefetch across all 7 plugins', async () => {
    const legacyRe = /\b(createSwarmPrefetcher|getSwarmPrefetchPool|canSwarmPrefetch|pickTopUnreadThreads|canTasksPrefetch|DIFF_PREFETCH_MAX_CONCURRENCY|DIFF_PREFETCH_MAX_QUEUE|pumpPrefetch|dwellTimers|pfQueue|pfActive|navDwellTimer|navPrefetchEpoch)\b|\bscheduleIdle\(/;
    const hits: string[] = [];
    for (const plugin of PLUGINS) {
      let importsPrefetch = false;
      for (const file of listRuntimeTs(plugin)) {
        const src = readFileSync(file, 'utf8');
        if (/'@imp\/core\/prefetch(?:\.js)?'/.test(src)) importsPrefetch = true;
        const m = legacyRe.exec(src);
        if (m) hits.push(`${plugin}/${file.split('/').pop()}: ${m[0]}`);
      }
      assert.equal(importsPrefetch, true, `packages/${plugin}/ui must import @imp/core/prefetch`);
    }
    assert.deepEqual(hits, [], `legacy ad-hoc prefetch symbols remain: ${hits.join(', ')}`);

    // Runtime entry stubs for views and diff remain free of eager @imp/core/prefetch imports;
    // shell.js must keep sync_engine.js strictly lazy (0 static import, dynamic import() only).
    const viewsEntry = readFileSync(resolve(REPO_ROOT, 'packages/views/ui/dist/index.js'), 'utf8');
    const diffEntry = readFileSync(resolve(REPO_ROOT, 'packages/diff/ui/dist/index.js'), 'utf8');
    const shellEntry = readFileSync(resolve(REPO_ROOT, 'packages/workbench/ui/dist/shell.js'), 'utf8');
    assert.doesNotMatch(viewsEntry, /prefetch/);
    assert.doesNotMatch(diffEntry, /prefetch/);
    assert.doesNotMatch(shellEntry, /^import\s+.*sync_engine/m);
    assert.match(shellEntry, /import\(['"]\.\/sync_engine\.js['"]\)/);

    const [oc, warm, mentions, tasks, embedPool, diffTypes] = await Promise.all([
      import('../offline_cache.ts'),
      import('../ios_shell_warm.ts'),
      import('../../../swarm/ui/mentions.ts'),
      import('../../../tasks/ui/index.ts'),
      import('../../../swarm/ui/embed_pool.ts'),
      import('../../../diff/ui/diff_types.ts'),
    ]);
    assert.equal(oc.PREFETCH_SYMBOL, Symbol.for('imp.prefetch.v1'));
    assert.equal(oc.PREFETCH_SYMBOL, warm.PREFETCH_SCHEDULER_SYMBOL);
    assert.equal(warm.PREFETCH_HINT_SYMBOL, Symbol.for('imp.prefetch.hint.v1'));
    assert.equal(mentions.SWARM_PREFETCH_THREAD_LIMIT, 75);
    assert.equal(tasks.TASKS_PREFETCH_THREAD_LIMIT, 75);
    assert.equal('createSwarmPrefetcher' in embedPool, false);
    assert.equal('canTasksPrefetch' in tasks, false);
    assert.equal('DIFF_PREFETCH_MAX_CONCURRENCY' in diffTypes, false);
    assert.equal('DIFF_PREFETCH_MAX_QUEUE' in diffTypes, false);
  });

  it('2. resolves scoped primary projection URLs and caps selectIdleWarmTargets strictly to top-3 safe transitions', async () => {
    const [oc, shell, channels, tasks, viewsApi] = await Promise.all([
      import('../offline_cache.ts'),
      import('../shell.ts'),
      import('../../../swarm/ui/channels.ts'),
      import('../../../tasks/ui/index.ts'),
      import('../../../views/ui/views_api.ts'),
    ]);

    assert.equal(oc.resolveChannelHeadUrl('ops'), '/api/feed?channel=ops&limit=75');
    assert.equal(oc.resolveChannelHeadUrl('ops', 'default'), '/api/feed?channel=ops&limit=75');
    assert.equal(oc.resolveChannelHeadUrl('ops', 's2'), '/api/feed?channel=ops&limit=75&store_id=s2');
    assert.equal(channels.channelHeadPrefetchUrl('ops', 's2'), oc.resolveChannelHeadUrl('ops', 's2'));
    assert.equal(tasks.buildTaskLinkedThreadUrl('th-9'), '/api/feed?thread_root_id=th-9&limit=75');
    assert.equal(tasks.buildTaskLinkedThreadUrl('th-9', 's2'), '/api/feed?store_id=s2&thread_root_id=th-9&limit=75');
    assert.equal(viewsApi.viewsClassDetailUrl('vc-1'), '/api/views/classes/vc-1?include_revisions=true');
    assert.equal(viewsApi.viewsClassDetailUrl('vc-1', 's2'), '/api/views/classes/vc-1?store_id=s2&include_revisions=true');

    const tz = Math.max(-840, Math.min(840, -new Date().getTimezoneOffset() | 0));
    assert.equal(Object.is(tz, -0), false);
    assert.equal(oc.resolveViewProjectionUrl('chat', { channel: 'dev' }), '/api/feed?channel=dev&limit=75');
    assert.equal(oc.resolveViewProjectionUrl('tasks'), `/api/tasks/pipeline?tz_offset_min=${tz}&window=24h`);
    assert.equal(oc.resolveViewProjectionUrl('tasks', { storeId: 's2' }), `/api/tasks/pipeline?tz_offset_min=${tz}&window=24h&store_id=s2`);
    assert.equal(oc.resolveViewProjectionUrl('goals'), oc.resolveViewProjectionUrl('tasks'));
    assert.equal(
      oc.classifyReadRoute(oc.resolveViewProjectionUrl('tasks'))?.canonicalUrl,
      oc.classifyReadRoute(tasks.buildTasksPipelineUrl({ window: '24h', tzOffsetMin: tz }))?.canonicalUrl,
    );
    assert.equal(
      oc.classifyReadRoute(oc.resolveViewProjectionUrl('tasks', { storeId: 's2' }))?.canonicalUrl,
      oc.classifyReadRoute(tasks.buildTasksPipelineUrl({ window: '24h', tzOffsetMin: tz, storeId: 's2' }))?.canonicalUrl,
    );
    assert.equal(oc.resolveViewProjectionUrl('flywheel'), '/api/flywheel/health');
    assert.equal(oc.resolveViewProjectionUrl('models'), '/api/models/catalog?include_unavailable=true');
    assert.equal(oc.resolveViewProjectionUrl('quota'), '/api/quota/summary?window=5m');
    assert.equal(oc.resolveViewProjectionUrl('views'), '/api/views/classes?include_trashed=true&limit=200');
    assert.equal(oc.resolveViewProjectionUrl('diff'), '/api/diff/changes?limit=50&scope=incoming');
    assert.equal(oc.resolveViewProjectionUrl('waiting', { storeId: 's2' }), '/api/waiting?store_id=s2');
    assert.equal(oc.resolveViewProjectionUrl('unknown-view'), '');

    // Top-3: MRU secondary route, top unread channel, top needs_you item.
    assert.deepEqual(
      shell.selectIdleWarmTargets({
        activeView: 'chat',
        activeChannel: 'main',
        mruRouteKey: 'view:tasks',
        topUnreadChannel: 'Alerts',
        topNeedsYouUrl: '/api/tasks/t-42',
        storeId: 's2',
      }),
      ['view:tasks', '/api/feed?channel=alerts&limit=75&store_id=s2', '/api/tasks/t-42'],
    );
    // Excludes active view, active channel, duplicates, and unsafe/logout URLs.
    assert.deepEqual(
      shell.selectIdleWarmTargets({
        activeView: 'tasks',
        activeChannel: 'main',
        mruRouteKey: 'view:tasks',
        topUnreadChannel: 'MAIN',
        topNeedsYouUrl: '/api/auth/logout',
      }),
      [],
    );
    for (const bad of ['https://evil.example/api/x', '/api//evil', '/api/sign-out?x=1', '/api/x y', '/api/x\\y', '/not-api/x']) {
      assert.deepEqual(
        shell.selectIdleWarmTargets({ activeView: 'chat', activeChannel: 'main', topNeedsYouUrl: bad }),
        [],
        `must reject ${bad}`,
      );
    }
    assert.deepEqual(
      shell.selectIdleWarmTargets({
        activeView: 'chat',
        activeChannel: 'main',
        mruRouteKey: '/api/waiting',
        topNeedsYouUrl: '/api/waiting',
      }),
      ['/api/waiting'],
    );
  });

  it('3. shares one governor across Swarm, Tasks & Diff: fast sweep, L1 (domain_rev, viewer_rev) skip, budget, H2, zero-cascade cancel, consume & scope/auth purge', async (t) => {
    const [{ createPrefetchScheduler }, { signal }, oc, embedPool, tasks, diffApi] = await Promise.all([
      import('@imp/core/prefetch.js'),
      import('@imp/core/reactive.js'),
      import('../offline_cache.ts'),
      import('../../../swarm/ui/embed_pool.ts'),
      import('../../../tasks/ui/index.ts'),
      import('../../../diff/ui/diff_api.ts'),
    ]);

    t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: 1_700_000_000_000 });
    interface Req { url: string; priority?: string; aborted: boolean; resolve: (r: Response) => void; }
    const reqs: Req[] = [];
    let active = 0;
    let maxActive = 0;
    const client = {
      baseUrl: 'http://127.0.0.1:7700',
      instanceId: 'inst-m22',
      fetch(url: string, init?: RequestInit): Promise<Response> {
        active += 1;
        if (active > maxActive) maxActive = active;
        let settled = false;
        const done = () => { if (!settled) { settled = true; active -= 1; } };
        return new Promise<Response>((res) => {
          const rec: Req = {
            url,
            ...(init?.priority ? { priority: init.priority } : {}),
            aborted: Boolean(init?.signal?.aborted),
            resolve: (r) => { done(); res(r); },
          };
          init?.signal?.addEventListener('abort', () => { rec.aborted = true; done(); }, { once: true });
          reqs.push(rec);
        });
      },
      fetchBlobObjectUrl: async () => 'blob:unused',
    };

    const freshUrls = new Map<string, { fresh: boolean; domain: string }>();
    const dRevs = new Map<string, number>([['tasks', 1], ['diff', 1], ['feed:ops', 1]]);
    const vRevs = new Map<string, number>([['tasks', 1], ['diff', 1], ['feed:ops', 1]]);
    const shared = createPrefetchScheduler({
      client,
      cache: {
        peek: (u, _sid) => freshUrls.get(u) ?? null,
        domainRev: (d) => dRevs.get(d),
        viewerRev: (d) => vRevs.get(d),
        stats: () => ({ revConfirmed: true }),
      },
      scope: { instanceId: 'inst-m22', principal: 'ph-alice', storeId: 'default' },
      authState: 'authenticated',
      http2Loopback: true,
    });

    const gSym = globalThis as Record<symbol, unknown>;
    const prev = gSym[oc.PREFETCH_SYMBOL];
    gSym[oc.PREFETCH_SYMBOL] = shared;
    const ac = new AbortController();
    const sync = signal({ storeId: 'default', phase: 'live', storeEpoch: 1, authRequired: false });
    const fakeDoc = Object.assign(new EventTarget(), { hidden: false, visibilityState: 'visible' as const });

    const swarmPf = embedPool.bindSwarmPrefetchScope({
      doc: fakeDoc,
      sync,
      getStoreId: () => 'default',
      getViewer: () => 'alice',
      getCache: () => null,
      signal: ac.signal,
    });
    const tasksPf = tasks.createTasksDetailPrefetcher({
      client,
      signal: ac.signal,
      doc: fakeDoc as unknown as Document,
      sync,
      getCache: () => null,
    });
    const diff = diffApi.createDiffApi(
      client as unknown as Parameters<typeof diffApi.createDiffApi>[0],
      () => 'default',
      { offlineCache: null, signal: ac.signal },
    );

    try {
      // All 3 pick up the exact same host scheduler (no private pools).
      assert.equal(swarmPf.scheduler, shared);
      assert.equal(tasksPf.scheduler, shared);
      assert.equal(swarmPf.hasFetch, true);

      // Fast diagonal pointer sweep (> 0.75 px/ms) suppresses hover dwell until pointer leaves -> 0 GETs.
      shared.recordPointer(0, 0, Date.now());
      t.mock.timers.tick(20);
      shared.recordPointer(120, 90, Date.now()); // 150 px / 20 ms = 7.5 px/ms
      const opsUrl = oc.resolveChannelHeadUrl('ops');
      swarmPf.intent({ key: opsUrl, domain: 'feed:ops', run: (c) => c.fetch(opsUrl) }, 'hover');
      t.mock.timers.tick(80);
      assert.equal(reqs.length, 0, 'fast diagonal sweep holds hover prefetch past 80 ms');
      swarmPf.cancelSource('pointer', opsUrl);
      t.mock.timers.tick(300);
      assert.equal(reqs.length, 0, 'leaving after fast sweep emits 0 wasted GETs');

      // L1 fresh hit skips prefetch with 0 GETs across Swarm & Tasks; rev bump re-enables.
      freshUrls.set(opsUrl, { fresh: true, domain: 'feed:ops' });
      freshUrls.set('/api/tasks/t-fresh', { fresh: true, domain: 'tasks' });
      assert.equal(swarmPf.intent({ key: opsUrl, domain: 'feed:ops', run: (c) => c.fetch(opsUrl) }, 'pointerdown'), false);
      assert.equal(tasksPf.prefetchNow('t-fresh'), false);
      assert.equal(reqs.length, 0);
      assert.equal(shared.stats().skippedFresh, 2);
      freshUrls.delete(opsUrl);

      // Dual-source (pointer + focus) on same key: leaving pointer keeps focus alive.
      swarmPf.intent({ key: opsUrl, domain: 'feed:ops', run: (c) => c.fetch(opsUrl) }, 'hover');
      swarmPf.intent({ key: opsUrl, domain: 'feed:ops', run: (c) => c.fetch(opsUrl) }, 'keyboard');
      swarmPf.cancelSource('pointer', opsUrl);
      t.mock.timers.tick(120);
      assert.equal(reqs.length, 1);
      assert.equal(reqs[0]!.url, opsUrl);
      assert.equal(reqs[0]!.priority, 'low');

      // Shared H2 cap = 2 across Swarm (1 active) + Tasks (1 active) + Diff (queued).
      assert.equal(tasksPf.prefetchNow('t-1'), true);
      assert.equal(reqs.length, 2);
      assert.equal(reqs[1]!.url, '/api/tasks/t-1');
      diff.dwellPrefetch('next', () => [0, 1, 2].map((i) => ({
        kind: 'file' as const, changeRef: 'git:HEAD', snapHash: 'sh-1', path: `d${i}.rs`,
      })));
      assert.equal(reqs.length, 2, 'Diff lookahead waits behind Swarm + Tasks on shared H2 cap=2');
      assert.equal(shared.stats().queued, 3);
      assert.equal(maxActive, 2);

      // Canceling Swarm's own key does NOT cancel Tasks' in-flight prefetch, and starts 1 Diff lookahead.
      swarmPf.cancel();
      assert.equal(reqs[0]!.aborted, true);
      assert.equal(reqs[1]!.aborted, false, 'Swarm cancel() only cancels Swarm-owned keys');
      assert.equal(reqs.length, 3);
      assert.match(reqs[2]!.url, /path=d0\.rs/);

      // Diff batch cancelDwell('next') cancels d0 + queued d1/d2 with ZERO cascading d1/d2 starts.
      diff.cancelDwell('next');
      assert.equal(reqs[2]!.aborted, true);
      assert.equal(reqs.length, 3, 'batch cancelDwell must not cascade-start queued d1/d2');
      assert.equal(shared.stats().queued, 0);

      // Resolve Tasks t-1 (with linked thread) -> warms /api/feed?thread_root_id=th-1&limit=75 & charges shared budget.
      reqs[1]!.resolve(jsonRes({
        ok: true, store_id: 'default', children: [], ancestors: [], origins: [], prerequisites: [],
        task: { id: 't-1', title: 'T1', description: 'Body', status: 'todo', priority: 1, version: 1, updated_at: 1, tags: [] },
        discussion_thread_id: 'th-1', thread_id: 'th-1', readiness: { ready: true, unblocks_count: 0 },
        thread: [], timeline: [],
      }));
      await flush();
      assert.equal(reqs.length, 4);
      assert.equal(reqs[3]!.url, '/api/feed?thread_root_id=th-1&limit=75');
      assert.equal(reqs[3]!.priority, 'low');
      reqs[3]!.resolve(jsonRes({ ok: true, items: [] }));
      await flush();
      assert.ok(shared.stats().windowBytes > 0, 'ctx.fetch charges shared 256 KiB/min byte budget');
      tasksPf.consume('t-1');
      assert.equal(shared.stats().hits, 2, 'consume(taskId) counts both detail and linked thread');

      // (domain_rev, viewer_rev) skip & invalidation on Swarm channel head.
      assert.equal(swarmPf.intent({ key: opsUrl, domain: 'feed:ops', run: (c) => c.fetch(opsUrl) }, 'pointerdown'), true);
      reqs.at(-1)!.resolve(jsonRes({ ok: true, messages: [] }));
      await flush();
      assert.equal(swarmPf.intent({ key: opsUrl, domain: 'feed:ops', run: (c) => c.fetch(opsUrl) }, 'pointerdown'), false, 'same (domain_rev, viewer_rev) skipped');
      vRevs.set('feed:ops', 2);
      assert.equal(swarmPf.intent({ key: opsUrl, domain: 'feed:ops', run: (c) => c.fetch(opsUrl) }, 'pointerdown'), true, 'viewer_rev bump re-enables prefetch');
      const vReq = reqs.at(-1)!;

      // Explicit empty setScope('') on logout aborts in-flight, resets to anon/default, and purges counters.
      assert.equal(shared.setScope({ principal: '', storeId: '' }), true);
      shared.setAuthState('expired');
      assert.equal(vReq.aborted, true);
      assert.deepEqual(shared.scope, { instanceId: 'inst-m22', principal: 'anon', storeId: 'default' });
      assert.equal(shared.stats().completed, 0);
      assert.equal(shared.stats().hits, 0);
      assert.equal(tasksPf.prefetchNow('t-2'), false);
    } finally {
      ac.abort();
      diff.dispose();
      shared.dispose();
      gSym[oc.PREFETCH_SYMBOL] = prev;
      t.mock.timers.reset();
    }
  });

  it('4. resolves Flywheel & Models intent targets accurately and routes Flywheel/Views/Models through shared ctx.fetch', async () => {
    const [fw, models, viewsApi, { createPrefetchScheduler }] = await Promise.all([
      import('../../../flywheel/ui/index.ts'),
      import('../../../models/ui/quota_model.ts'),
      import('../../../views/ui/views_api.ts'),
      import('@imp/core/prefetch.js'),
    ]);

    // Flywheel targets (health?detail=full on tab/filter/suite, triage, task, mutating exclusion, out-of-root).
    const fwRoot = makeFakeEl({ 'data-root': 'fw' });
    const suiteTab = makeFakeEl({ 'data-suite-tab': 'findings' }, fwRoot);
    const healthFilter = makeFakeEl({ 'data-health-filter': 'failing' }, fwRoot);
    const loadFull = makeFakeEl({ 'data-health-action': 'load-full' }, fwRoot);
    const openSuite = makeFakeEl({ 'data-triage-action': 'open-suite' }, fwRoot);
    const fwSuite = makeFakeEl({ 'data-fw-nav': 'suite:oss_gates' }, fwRoot);
    const fwTriage = makeFakeEl({ 'data-finding-action': 'inspect-triage' }, fwRoot);
    const fwTask = makeFakeEl({ 'data-finding-action': 'view-task', 'data-task-id': 'task-77' }, fwRoot);
    const fwTaskRef = makeFakeEl({ 'data-finding-action': 'inspect-task-ref', 'data-task-id': 'task-88' }, fwRoot);
    const fwAccept = makeFakeEl({ 'data-finding-action': 'accept' }, fwSuite);
    const fwRunAll = makeFakeEl({ 'data-health-action': 'run-all' }, fwSuite);
    const fwOutside = makeFakeEl({ 'data-suite-tab': 'findings' });

    for (const el of [suiteTab, healthFilter, loadFull, openSuite, fwSuite]) {
      const t = fw.resolveFlywheelPrefetchTarget(el as unknown as EventTarget, fwRoot);
      assert.deepEqual(t, { kind: 'health', url: '/api/flywheel/health?detail=full', domain: 'flywheel' });
    }
    assert.deepEqual(
      fw.resolveFlywheelPrefetchTarget(fwTriage as unknown as EventTarget, fwRoot),
      { kind: 'triage', url: '/api/flywheel/triage?status=all', domain: 'flywheel' },
    );
    assert.deepEqual(
      fw.resolveFlywheelPrefetchTarget(fwTask as unknown as EventTarget, fwRoot),
      { kind: 'task', url: '/api/tasks/task-77', domain: 'tasks' },
    );
    assert.deepEqual(
      fw.resolveFlywheelPrefetchTarget(fwTaskRef as unknown as EventTarget, fwRoot),
      { kind: 'task', url: '/api/tasks/task-88', domain: 'tasks' },
    );
    assert.equal(fw.resolveFlywheelPrefetchTarget(fwAccept as unknown as EventTarget, fwRoot), null);
    assert.equal(fw.resolveFlywheelPrefetchTarget(fwRunAll as unknown as EventTarget, fwRoot), null);
    assert.equal(fw.resolveFlywheelPrefetchTarget(fwOutside as unknown as EventTarget, fwRoot), null);

    // Models targets (slot window tab, drawer window tab w/ slots_only, active skip, bucket/slot inspect, store_id).
    const mRoot = makeFakeEl({ 'data-root': 'models' });
    const slotTabs = makeFakeEl({ 'data-part': 'slot-window-tabs' }, mRoot);
    const tab5m = makeFakeEl({ role: 'tab', 'data-tab-id': '5m' }, slotTabs);
    const tab1h = makeFakeEl({ role: 'tab', 'data-tab-id': '1h' }, slotTabs);
    const drawerTabs = makeFakeEl({ 'data-part': 'drawer-window-tabs' }, mRoot);
    const dTab24h = makeFakeEl({ role: 'tab', 'data-tab-id': '24h' }, drawerTabs);
    const inspectBtn = makeFakeEl({ 'data-part': 'inspect-btn', 'data-bucket-key': 'slot-a' }, mRoot);
    const slotCard = makeFakeEl({ 'data-bucket-key': 'slot-b' }, mRoot);
    const slotTitle = makeFakeEl({ 'data-part': 'slot-title-btn' }, slotCard);

    assert.equal(models.resolveModelsPrefetchTarget(tab5m as unknown as EventTarget, mRoot, { window: '5m' }), null);
    assert.deepEqual(
      models.resolveModelsPrefetchTarget(tab1h as unknown as EventTarget, mRoot, { window: '5m', storeId: 's2' }),
      { kind: 'window', window: '1h', url: '/api/quota/summary?window=1h&store_id=s2' },
    );
    assert.deepEqual(
      models.resolveModelsPrefetchTarget(dTab24h as unknown as EventTarget, mRoot, {
        window: '5m', detailOpen: true, activeBucketKey: 'slot-a', isSharedSlotKey: (k) => k === 'slot-a',
      }),
      { kind: 'bucket', window: '24h', bucketKey: 'slot-a', slotsOnly: true, url: '/api/usage/series?window=24h&bucket=slot-a&slots_only=1' },
    );
    assert.equal(
      models.resolveModelsPrefetchTarget(inspectBtn as unknown as EventTarget, mRoot, {
        window: '5m', detailOpen: true, activeBucketKey: 'slot-a',
      }),
      null,
    );
    assert.deepEqual(
      models.resolveModelsPrefetchTarget(slotTitle as unknown as EventTarget, mRoot, {
        window: '1h', isSharedSlotKey: () => false,
      }),
      { kind: 'bucket', window: '1h', bucketKey: 'slot-b', slotsOnly: false, url: '/api/usage/series?window=1h&bucket=slot-b' },
    );

    // Views hub fetchDetail routes through ctx.fetch and charges the shared scheduler.
    const seen: Array<{ url: string; priority?: string }> = [];
    const pf = createPrefetchScheduler({
      client: {
        fetch: async (url, init) => {
          seen.push({ url, ...(init?.priority ? { priority: init.priority } : {}) });
          return jsonRes({ ok: true, class: { id: 'vc-1', name: 'Board', version: 1 }, revisions: [] });
        },
      },
    });
    const ac = new AbortController();
    const { signal } = await import('@imp/core/reactive.js');
    const fakeDoc = Object.assign(new EventTarget(), { hidden: false, visibilityState: 'visible' as const }) as unknown as Document;
    const fakeState: Parameters<typeof viewsApi.acquireViewsHub>[1] = {
      sync: signal({ storeId: 's2', phase: 'live', authRequired: false }),
    } as unknown as Parameters<typeof viewsApi.acquireViewsHub>[1];
    const fakeHost: Parameters<typeof viewsApi.acquireViewsHub>[2] = {
      client: {
        get: async () => ({ classes: [], instances: [] }),
        post: async () => ({}),
        patch: async () => ({}),
        delete: async () => ({}),
      },
      offlineCache: null,
    } as unknown as Parameters<typeof viewsApi.acquireViewsHub>[2];
    const hub = viewsApi.acquireViewsHub(fakeDoc, fakeState, fakeHost, ac.signal);
    try {
      const key = viewsApi.viewsClassDetailUrl('vc-1', 's2');
      assert.equal(pf.intent(key, (c) => hub.fetchDetail('vc-1', c.signal, { fetch: c.fetch }), { source: 'pointerdown', domain: 'views' }), true);
      await flush();
      assert.deepEqual(seen, [{ url: '/api/views/classes/vc-1?store_id=s2&include_revisions=true', priority: 'low' }]);
      assert.ok(hub.getCachedDetail('vc-1'));
      pf.consume(key);
      assert.equal(pf.stats().hits, 1);
    } finally {
      ac.abort();
      pf.dispose();
    }
  });

  it('5. live Chromium CDP: mountWorkbench nav-rail {entry.bundle.js, style.bundle.css} + projection, fast sweep, L1 skip, top-3 idleWarm >= 1500ms, M2.4 hint & signOut purge', { skip: !CHROME_BIN }, async () => {
    const MIME: Record<string, string> = {
      '.js': 'text/javascript; charset=utf-8',
      '.css': 'text/css; charset=utf-8',
      '.json': 'application/json; charset=utf-8',
      '.svg': 'image/svg+xml',
    };
    const sha = (c: string) => c.repeat(16);
    const sseWorkerJs = readFileSync(resolve(REPO_ROOT, 'clients/web/core/host/dist/sse_worker.js'));
    const swJs = readFileSync(resolve(REPO_ROOT, 'clients/web/core/host/dist/sw.js'));
    const swCoreJs = readFileSync(resolve(REPO_ROOT, 'clients/web/core/dist/sw.js'));
    const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
      .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
      .sort()
      .map((f) => `<link rel="stylesheet" href="/repo/clients/web/components/${f}">`)
      .join('');
    const wbCss = readdirSync(resolve(REPO_ROOT, 'packages/workbench/ui'))
      .filter((f) => f.endsWith('.css'))
      .sort()
      .map((f) => `<link rel="stylesheet" href="/repo/packages/workbench/ui/${f}">`)
      .join('');

    const mkPlugin = (name: string, ch: string, title: string, order: number, pageId = name) => ({
      name,
      sha16: sha(ch),
      trust: 'first-party',
      ring: 'ring1b',
      entryUrl: `/plugin-assets/${name}/${sha(ch)}/ui/dist/entry.bundle.js`,
      styleBundleUrl: `/plugin-assets/${name}/${sha(ch)}/ui/dist/style.bundle.css`,
      pages: [{
        id: pageId,
        plugin: name,
        title,
        icon: 'activity',
        nav: 'primary',
        mode: 'module',
        layout: 'pane',
        widget: `${name}.main`,
        navOrder: order,
        ...(pageId === 'chat' ? { defaultPriority: 10 } : {}),
      }],
    });
    const manifest = {
      ui_version: 'm22-v1',
      enabled: [
        mkPlugin('swarm', 'a', 'Chat', 10, 'chat'),
        mkPlugin('tasks', 'b', 'Tasks', 20),
        mkPlugin('flywheel', 'c', 'Flywheel', 30),
        mkPlugin('diff', 'd', 'Diff', 40),
        mkPlugin('views', 'e', 'Views', 50),
        mkPlugin('models', 'f', 'Models', 60),
      ],
      disabled: [],
      attachment_sources: [],
    };
    const revs = { channels: 1, 'feed:main': 1, 'feed:alerts': 1, tasks: 1, flywheel: 1, diff: 1, views: 1, models: 1, waiting: 1, settings: 1, plugins: 1 };
    const vrevs = { channels: 1, 'feed:main': 1, 'feed:alerts': 1, tasks: 1, flywheel: 1, diff: 1, views: 1, models: 1, waiting: 1, settings: 1, plugins: 1 };

    const hits: Array<{ url: string; at: number }> = [];
    const sseClients = new Set<ServerResponse>();
    const sendJson = (res: ServerResponse, body: unknown, etag?: string): void => {
      const buf = Buffer.from(JSON.stringify(body));
      res.writeHead(200, {
        'content-type': 'application/json; charset=utf-8',
        'content-length': String(buf.length),
        'cache-control': 'private, no-cache',
        ...(etag ? { etag } : {}),
      });
      res.end(buf);
    };

    const html = (mode: string) => `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-motion="reduce">
<head>
<meta charset="utf-8">
<meta name="imp-instance-id" content="m22">
<meta name="imp-schema-version" content="9">
<link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
<link rel="stylesheet" href="/repo/clients/web/dist/boot.css">${compCss}${wbCss}
<script type="importmap">{"imports":{"@imp/theme":"/assets/ui/theme/index.js","@imp/theme/":"/assets/ui/theme/","@imp/core/":"/assets/ui/core/","@imp/components/":"/assets/ui/components/"}}</script>
</head>
<body><div id="imp-root"></div>
<script type="module">
window.__errs = [];
window.__hostPf = [];
window.__setterCalls = [];
window.addEventListener('error', (e) => window.__errs.push(String(e.message || e)));
window.addEventListener('unhandledrejection', (e) => window.__errs.push(String(e.reason || e)));
const pfSym = Symbol.for('imp.prefetch.v1');
const hintSym = Symbol.for('imp.prefetch.hint.v1');
let slot;
Object.defineProperty(globalThis, pfSym, {
  configurable: true,
  get: () => slot,
  set: (v) => { slot = v; window.__setterCalls.push(v === undefined ? 'cleared' : 'set'); },
});
if (${JSON.stringify(mode)} === 'lowdata') {
  globalThis[hintSym] = Object.freeze({ lowData: true, lowPower: false });
}
import * as wb from '/repo/packages/workbench/ui/dist/index.js';
window.__wb = wb;
window.__mode = ${JSON.stringify(mode)};
window.__h = wb.mountWorkbench(document.getElementById('imp-root'), {
  connectEvents: true,
  loadPlugins: true,
  userName: 'alice',
});
window.__ready = true;
</script></body></html>`;

    const server: Server = createServer((req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const p = u.pathname;
      if (p === '/') {
        const buf = Buffer.from(html(u.searchParams.get('mode') ?? 'nav'));
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': String(buf.length) });
        res.end(buf);
        return;
      }
      if (p === '/sw.js') { res.writeHead(200, { 'content-type': MIME['.js']!, 'service-worker-allowed': '/' }); res.end(swCoreJs); return; }
      if (p === '/core/host/sw.js') { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(swJs); return; }
      if (p === '/core/sw.js') { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(swCoreJs); return; }
      if (p === '/sse_worker.js' || p === '/core/host/sse_worker.js') { res.writeHead(200, { 'content-type': MIME['.js']! }); res.end(sseWorkerJs); return; }
      if (p.startsWith('/assets/ui/')) {
        const rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
        const slash = rel.lastIndexOf('/');
        const abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
        if (!abs.startsWith(`${REPO_ROOT}/`) || !existsSync(abs)) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      if (p.startsWith('/repo/')) {
        const abs = resolve(REPO_ROOT, decodeURIComponent(p.slice('/repo/'.length)));
        if (!abs.startsWith(`${REPO_ROOT}/`) || !existsSync(abs)) { res.writeHead(404); res.end(); return; }
        res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
        res.end(readFileSync(abs));
        return;
      }
      const pm = /^\/plugin-assets\/([a-z]+)\/[0-9a-f]{16}\/ui\/dist\/(entry\.bundle\.js|style\.bundle\.css)$/.exec(p);
      if (pm) {
        const [, name, file] = pm;
        hits.push({ url: p, at: Date.now() });
        if (file === 'style.bundle.css') {
          res.writeHead(200, { 'content-type': MIME['.css']! });
          res.end(`/* ${name} */ .m22-${name} { display: block; }`);
          return;
        }
        res.writeHead(200, { 'content-type': MIME['.js']! });
        res.end(`
          export function registerWidgets(_reg, host) {
            window.__hostPf.push({ name: ${JSON.stringify(name)}, same: host?.prefetch === globalThis[Symbol.for('imp.prefetch.v1')], hasHint: typeof host?.setIdleWarmHint === 'function' });
            if (${JSON.stringify(name)} === 'swarm' && window.__mode === 'idle') {
              host?.setIdleWarmHint?.('unread_channel', 'alerts');
              host?.setIdleWarmHint?.('needs_you', '/api/tasks/t-top');
            }
          }
          export function registerWorkbenchPlugin(wb) {
            return wb.registerPlugin({
              plugin: ${JSON.stringify(name)},
              widgets: {
                ${JSON.stringify(`${name}.main`)}: (el) => { el.textContent = ${JSON.stringify(`${name}-ok`)}; },
              },
            });
          }
        `);
        return;
      }
      if (p === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
        res.write(`event: hello\ndata: ${JSON.stringify({ store_id: 'default', store_uid: 'u12345678901', schema_version: 9, head_seq: 10, events_floor_seq: 0 })}\n\n`);
        sseClients.add(res);
        req.on('close', () => sseClients.delete(res));
        return;
      }
      hits.push({ url: `${p}${u.search}`, at: Date.now() });
      if (p === '/api/mvp/plugins') { sendJson(res, manifest, 'W/"pl-1"'); return; }
      if (p === '/api/boot') {
        sendJson(res, {
          as_of_seq: 10, store_uid: 'u12345678901', schema_version: 9,
          domain_revs: revs, viewer_revs: vrevs,
          chrome_summary: { seq: 10, store_id: 'default', waiting_count: 0, waiting_for_me_count: 0, open_approvals: 0, active_tasks: 0, tasks: null },
          active_seed: { view: 'chat', channel: 'main', channels: [{ id: 'main', unread: 0 }], feed: { channel: 'main', limit: 75, has_more: false, messages: [] } },
        }, 'W/"boot-1"');
        return;
      }
      if (p === '/api/settings') {
        sendJson(res, {
          view: 'values', schemaHash: 'sh1',
          file: { path: '/tmp/c.toml', exists: true, revision: 'r1' },
          values: { 'ui.user_name': 'alice' },
          sections: [],
        }, 'W/"set-1"');
        return;
      }
      if (p === '/api/auth/logout' || p === '/api/auth/status') { sendJson(res, { ok: true, auth_required: false }); return; }
      const et = (d: string, q = 'q1') => `W/"${encodeURIComponent(d)}:u12345678901:anon:1:1:${q}"`;
      if (p === '/api/tasks/pipeline') { sendJson(res, { ok: true, window: '24h', items: [], stages: [], summary: {}, lane_health: {} }, et('tasks')); return; }
      if (p === '/api/tasks') { sendJson(res, { ok: true, tasks: [], total: 0 }, et('tasks')); return; }
      if (p === '/api/tasks/t-top') { sendJson(res, { ok: true, task: { id: 't-top' } }, et('tasks', 'q2')); return; }
      if (p === '/api/flywheel/health') { sendJson(res, { ok: true, suites: [] }, et('flywheel')); return; }
      if (p === '/api/diff/changes') { sendJson(res, { ok: true, items: [] }, et('diff')); return; }
      if (p === '/api/views/classes') { sendJson(res, { ok: true, classes: [] }, et('views')); return; }
      if (p === '/api/models/catalog') { sendJson(res, { ok: true, models: [] }, et('models')); return; }
      if (p === '/api/feed') { sendJson(res, { ok: true, messages: [], has_more: false }, et(`feed:${u.searchParams.get('channel') || 'main'}`)); return; }
      sendJson(res, { ok: true, items: [], sources: [], stores: [] });
    });

    const port = await allocPort();
    await new Promise<void>((r) => server.listen(port, '127.0.0.1', r));
    const baseUrl = `http://127.0.0.1:${port}`;
    const cdpPort = await allocPort();
    const userDir = mkdtempSync(join(resolveTmpParent(), 'imp-m22-cdp-'));
    const chrome: ChildProcess = spawn(CHROME_BIN!, [
      '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
      `--remote-debugging-port=${cdpPort}`, `--user-data-dir=${userDir}`, 'about:blank',
    ], { stdio: 'ignore' });
    let cdp: CdpClient | null = null;
    const evalAsync = async <T>(body: string): Promise<T> => {
      const r = await cdp!.send('Runtime.evaluate', {
        expression: `(async () => { ${body} })()`,
        awaitPromise: true,
        returnByValue: true,
      }) as { result?: { value: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } };
      if (r.exceptionDetails) {
        throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP eval failed');
      }
      return r.result!.value;
    };

    try {
      let wsUrl = '';
      await waitUntil(async () => {
        try {
          const tabs = (await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
          wsUrl = tabs.find((x) => x.type === 'page')?.webSocketDebuggerUrl ?? '';
        } catch { /* retry */ }
        return Boolean(wsUrl);
      }, 'Chrome CDP ready');
      cdp = await connectCdp(wsUrl);
      await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

      // (a) M2.4 0-ms hostConstraints hint + configurable setter preservation on destroy().
      await cdp.send('Page.navigate', { url: `${baseUrl}/?mode=lowdata` });
      await waitUntil(async () => {
        try {
          return await evalAsync<boolean>(`return Boolean(window.__ready && document.querySelector('[data-slot-id="tasks"]'));`);
        } catch { return false; }
      }, 'lowdata shell ready', 6_000).catch(async (err: unknown) => {
        const diag = await evalAsync(`return { ready: window.__ready, errs: window.__errs, slots: [...document.querySelectorAll('[data-slot-id]')].map((e) => e.getAttribute('data-slot-id')) };`).catch(() => null);
        throw new Error(`${String(err)} diag=${JSON.stringify(diag)} hits=${JSON.stringify(hits.map((h) => h.url))}`);
      });
      const lowRes = await evalAsync<{ blocked: boolean; same: boolean; setter: string[]; stillHasSetter: boolean }>(`
        const pf = window.__h.prefetch;
        const same = pf === globalThis[Symbol.for('imp.prefetch.v1')];
        const blocked = pf.intent('/api/tasks/probe', () => {}, { source: 'pointerdown' }) === false;
        window.__h.destroy();
        const desc = Object.getOwnPropertyDescriptor(globalThis, Symbol.for('imp.prefetch.v1'));
        return { blocked, same, setter: window.__setterCalls, stillHasSetter: typeof desc?.set === 'function' };
      `);
      assert.equal(lowRes.same, true);
      assert.equal(lowRes.blocked, true, 'imp.prefetch.hint.v1 lowData blocks prefetch at 0 ms');
      assert.deepEqual(lowRes.setter, ['set', 'cleared']);
      assert.equal(lowRes.stillHasSetter, true, 'destroy() clears to undefined without deleting M2.4 setter hook');

      // (b) Nav-rail hover dwell / fast diagonal sweep / keyboard focus / pointerdown / consume / L1 skip.
      hits.length = 0;
      await cdp.send('Page.navigate', { url: `${baseUrl}/?mode=nav` });
      await waitUntil(() => evalAsync<boolean>(`
        return Boolean(
          window.__ready
          && document.querySelector('[data-widget="workbench.shell"]')?.dataset.activePluginReady === 'true'
          && document.querySelector('button[data-slot-id="tasks"]')
          && document.querySelector('button[data-slot-id="flywheel"]')
          && document.querySelector('button[data-slot-id="diff"]')
          && window.__h.inspect().readCache?.revConfirmed
        );
      `), 'nav shell ready');

      const hasHit = (sub: string) => hits.some((h) => h.url.includes(sub));
      const countHit = (sub: string) => hits.filter((h) => h.url.includes(sub)).length;
      for (const p of ['tasks', 'flywheel', 'diff', 'views', 'models']) {
        assert.equal(hasHit(`/plugin-assets/${p}/`), false, `cold boot must not fetch inactive ${p}`);
      }
      assert.equal(await evalAsync<boolean>(`return window.__hostPf.some((x) => x.name === 'swarm' && x.same);`), true);

      // Fast diagonal sweep + short hover/leave on tasks -> 0 prefetches.
      await evalAsync(`
        const btn = document.querySelector('button[data-slot-id="tasks"]');
        document.dispatchEvent(new PointerEvent('pointermove', { clientX: 10, clientY: 10, pointerType: 'mouse' }));
        await new Promise((r) => setTimeout(r, 15));
        document.dispatchEvent(new PointerEvent('pointermove', { clientX: 210, clientY: 160, pointerType: 'mouse' }));
        btn.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
        await new Promise((r) => setTimeout(r, 90));
        btn.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, pointerType: 'mouse', relatedTarget: document.body }));
        await new Promise((r) => setTimeout(r, 220));
      `);
      assert.equal(hasHit('/plugin-assets/tasks/'), false, 'fast diagonal sweep must not prefetch tasks');

      // Hover dwell >= 80 ms on tasks -> {entry.bundle.js, style.bundle.css} + primary projection.
      await evalAsync(`
        document.querySelector('button[data-slot-id="tasks"]').dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
      `);
      const expectedTasksUrl = `/api/tasks/pipeline?tz_offset_min=${Math.max(-840, Math.min(840, -new Date().getTimezoneOffset() | 0))}&window=24h`;
      await waitUntil(async () =>
        hasHit(`/plugin-assets/tasks/${sha('b')}/ui/dist/entry.bundle.js`)
        && hasHit(`/plugin-assets/tasks/${sha('b')}/ui/dist/style.bundle.css`)
        && hasHit(expectedTasksUrl)
        && await evalAsync<boolean>(`return window.__h.prefetch.stats().inFlight === 0;`),
        'tasks hover prefetch bundle + css + projection',
      );

      // Keyboard focus dwell >= 120 ms on flywheel -> {entry.bundle.js, style.bundle.css} + /api/flywheel/health.
      await evalAsync(`
        document.querySelector('button[data-slot-id="flywheel"]').dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
      `);
      await waitUntil(() =>
        hasHit(`/plugin-assets/flywheel/${sha('c')}/ui/dist/entry.bundle.js`)
        && hasHit(`/plugin-assets/flywheel/${sha('c')}/ui/dist/style.bundle.css`)
        && hasHit('/api/flywheel/health'),
        'flywheel focus prefetch bundle + css + projection',
      );

      // pointerdown 0 ms on diff -> {entry.bundle.js, style.bundle.css} + /api/diff/changes.
      await evalAsync(`
        document.querySelector('button[data-slot-id="diff"]').dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse', isPrimary: true }));
      `);
      await waitUntil(() =>
        hasHit(`/plugin-assets/diff/${sha('d')}/ui/dist/entry.bundle.js`)
        && hasHit(`/plugin-assets/diff/${sha('d')}/ui/dist/style.bundle.css`)
        && hasHit('/api/diff/changes?limit=50&scope=incoming'),
        'diff pointerdown prefetch bundle + css + projection',
      );

      // Navigating to tasks records consume() hit and persists MRU secondary route; re-hovering skips L1-fresh projection.
      const tasksBefore = countHit(expectedTasksUrl);
      const navStats = await evalAsync<{ hits: number; skippedFresh: number; completed: number; aborted: number; mruKeys: string[]; principal: string }>(`
        window.__h.navigateView('tasks');
        await new Promise((r) => setTimeout(r, 40));
        window.__h.navigateView('chat');
        await new Promise((r) => setTimeout(r, 40));
        const btn = document.querySelector('button[data-slot-id="tasks"]');
        btn.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
        await new Promise((r) => setTimeout(r, 140));
        const st = window.__h.prefetch.stats();
        const mruKeys = Object.keys(localStorage).filter((k) => k.startsWith('imp-ui-v2:mru:'));
        return { hits: st.hits, skippedFresh: st.skippedFresh, completed: st.completed, aborted: st.aborted, mruKeys, principal: window.__h.prefetch.scope.principal };
      `);
      assert.ok(navStats.hits >= 1, `expected consume() hit >= 1, got ${JSON.stringify(navStats)}`);
      assert.equal(countHit(expectedTasksUrl), tasksBefore, 'L1-fresh tasks re-hover emits 0 duplicate GETs');
      assert.ok(navStats.skippedFresh >= 1, 'L1-fresh re-hover increments skippedFresh');
      assert.equal(navStats.mruKeys.length, 1, 'MRU secondary route persisted under scoped key');

      // (c) Top-3 idleWarm >= 1,500 ms after boot quiescence (MRU=tasks, top unread=alerts, top needs_you=/api/tasks/t-top).
      //     Set MRU to 'views' so we verify views warms while tasks/flywheel/diff/models stay cold.
      await evalAsync(`localStorage.setItem(${JSON.stringify(navStats.mruKeys[0]!)}, 'views');`);
      hits.length = 0;
      const navStart = Date.now();
      await cdp.send('Page.navigate', { url: `${baseUrl}/?mode=idle` });
      await waitUntil(() => evalAsync<boolean>(`
        return Boolean(
          window.__ready
          && document.querySelector('[data-widget="workbench.shell"]')?.dataset.activePluginReady === 'true'
          && window.__h.inspect().readCache?.revConfirmed
        );
      `), 'idle shell ready');
      const readyAt = Date.now();
      await new Promise((r) => setTimeout(r, 400));
      assert.equal(hasHit('/plugin-assets/views/'), false, 'idleWarm must not fire before 1,500 ms post-boot');
      assert.equal(hasHit('/api/feed?channel=alerts'), false, 'idleWarm must not fire before 1,500 ms post-boot');
      assert.equal(hasHit('/api/tasks/t-top'), false, 'idleWarm must not fire before 1,500 ms post-boot');

      await waitUntil(() =>
        hasHit(`/plugin-assets/views/${sha('e')}/ui/dist/entry.bundle.js`)
        && hasHit(`/plugin-assets/views/${sha('e')}/ui/dist/style.bundle.css`)
        && hasHit('/api/views/classes?include_trashed=true&limit=200')
        && hasHit('/api/feed?channel=alerts&limit=75')
        && hasHit('/api/tasks/t-top'),
        'top-3 idleWarm completed',
        8_000,
      );
      const firstIdleAt = Math.min(
        ...hits.filter((h) => h.url.includes('/plugin-assets/views/') || h.url.includes('channel=alerts') || h.url.includes('/api/tasks/t-top')).map((h) => h.at),
      );
      assert.ok(firstIdleAt - navStart >= 1_500 && firstIdleAt - readyAt >= 1_000, `idleWarm fired too early: +${firstIdleAt - navStart}ms`);
      // 4th+ inactive plugins stay untouched.
      assert.equal(hasHit('/plugin-assets/models/'), false, 'idleWarm must not warm 4th plugin (models)');
      assert.equal(hasHit('/plugin-assets/tasks/'), false, 'idleWarm must not warm non-MRU plugin (tasks)');

      // (d) dispatcher.dispatch consumes matching cmd:* prefetch intent (P2-2).
      const cmdHits = await evalAsync<{ before: number; after: number }>(`
        const pf = window.__h.prefetch;
        pf.intent('cmd:m22.noop', () => Promise.resolve(), { source: 'pointerdown' });
        await new Promise((r) => setTimeout(r, 10));
        const before = pf.stats().hits;
        await Promise.resolve(window.__h.dispatcher.dispatch('m22.noop')).catch(() => undefined);
        return { before, after: pf.stats().hits };
      `);
      assert.equal(cmdHits.after, cmdHits.before + 1, 'dispatcher.dispatch must consume cmd:* intent');

      // (e) signOut resets scope with explicit '' -> anon/default, clears MRU, purges stats, blocks prefetch.
      const outRes = await evalAsync<{ scope: { instanceId: string; principal: string; storeId: string }; completed: number; blocked: boolean; mruLeft: number; errs: string[] }>(`
        await window.__h.signOut({ navigate: false });
        const pf = window.__h.prefetch;
        return {
          scope: pf.scope,
          completed: pf.stats().completed,
          blocked: pf.intent('/api/tasks/after-logout', () => {}, { source: 'pointerdown' }) === false,
          mruLeft: Object.keys(localStorage).filter((k) => k.startsWith('imp-ui-v2:mru:')).length,
          errs: window.__errs,
        };
      `);
      assert.deepEqual(outRes.scope, { instanceId: 'm22', principal: 'anon', storeId: 'default' });
      assert.equal(outRes.completed, 0);
      assert.equal(outRes.blocked, true);
      assert.equal(outRes.mruLeft, 0);
      assert.deepEqual(outRes.errs, []);
    } finally {
      cdp?.close();
      if (chrome.exitCode === null) {
        const exited = new Promise<void>((r) => chrome.once('exit', () => r()));
        chrome.kill('SIGKILL');
        await Promise.race([exited, new Promise<void>((r) => setTimeout(r, 2_000))]);
      }
      for (const s of sseClients) s.end();
      await new Promise<void>((r) => server.close(() => r()));
      try { rmSync(userDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }); } catch { /* ignore */ }
    }
  });

  it('6. promotes coalesced Swarm & Models foreground joins, consumes cursor lookaheads without false backoff, and omits store_id=default', async () => {
    const [pfMod, clientMod, oc, agentCrud, histCache, histMod, embedPool, modelsMod, tasksMod] = await Promise.all([
      import('@imp/core/prefetch.js'),
      import('@imp/core/host/client.js'),
      import('../offline_cache.ts'),
      import('../../../swarm/ui/agent_crud.ts'),
      import('../../../swarm/ui/history_cache.ts'),
      import('../../../swarm/ui/history.ts'),
      import('../../../swarm/ui/embed_pool.ts'),
      import('../../../models/ui/quota_model.ts'),
      import('../../../tasks/ui/index.ts'),
    ]);

    const jsonRes = (body: unknown): Response => {
      const s = JSON.stringify(body);
      return new Response(s, {
        status: 200,
        headers: { 'content-type': 'application/json', 'content-length': String(Buffer.byteLength(s)) },
      });
    };
    interface PendingReq {
      readonly url: string;
      aborted: boolean;
      resolve: (r: Response) => void;
    }
    const makeHarness = () => {
      const pending: PendingReq[] = [];
      const raw = clientMod.createImpClient({
        readCoalescer: false,
        fetch: ((input: RequestInfo | URL, init?: RequestInit) => {
          const url = input instanceof Request ? input.url : String(input);
          return new Promise<Response>((resolve, reject) => {
            const rec: PendingReq = { url, aborted: false, resolve };
            const sig = init?.signal;
            const onAbort = (): void => {
              rec.aborted = true;
              reject(new DOMException('Aborted', 'AbortError'));
            };
            if (sig?.aborted) {
              onAbort();
              return;
            }
            sig?.addEventListener('abort', onAbort, { once: true });
            pending.push(rec);
          });
        }) as typeof fetch,
      });
      const rc = oc.createReadCache({ client: raw, defaultStoreId: 'default', isOnline: () => true });
      const client = oc.wrapImpClientWithReadCache(raw, rc);
      const pf = pfMod.createPrefetchScheduler({
        client,
        cache: rc,
        scope: { instanceId: 'r2', principal: 'alice', storeId: 'default' },
        authState: 'authenticated',
        bootQuiescent: true,
        http2Loopback: false,
      });
      return { pending, client, rc, pf };
    };
    const tick = async (): Promise<void> => {
      await new Promise<void>((r) => setTimeout(r, 0));
      await new Promise<void>((r) => setTimeout(r, 0));
    };

    // (a) P1-1a: Swarm singleFlightGet / fetchSwarmSnap promotes on foreground join (not prefetch join),
    //     surviving both pf.cancel() and an unrelated foreground client.fetch() over wrapImpClientWithReadCache.
    {
      const h = makeHarness();
      const agents = agentCrud.createHttpAgentsApi({ client: h.client, cache: null });
      let promotes = 0;
      const pfKey = 'swarm:agent:worker1';
      let capturedFetch: ((p: string, i?: RequestInit) => Promise<Response>) | undefined;
      assert.equal(h.pf.intent(pfKey, (pCtx) => {
        capturedFetch = pCtx.fetch;
        return agents.getRolePools!(pCtx.signal, pCtx.fetch, () => {
          promotes += 1;
          void h.pf.consume(pfKey);
        });
      }, { source: 'pointerdown', domain: 'agents' }), true);
      await tick();
      assert.equal(h.pending.length, 1);
      // A second prefetch-tagged join must not promote.
      const pfJoin = agents.getRolePools!(new AbortController().signal, capturedFetch);
      assert.equal(promotes, 0);
      // Foreground join promotes strictly once.
      const fgAc = new AbortController();
      const fg1 = agents.getRolePools!(fgAc.signal);
      const fg2 = agents.getRolePools!(fgAc.signal);
      assert.equal(promotes, 1);
      assert.equal(h.pending.length, 1, 'foreground coalesces onto singleFlightGet');
      // Cancel + unrelated foreground fetch must not abort the promoted flight.
      h.pf.cancel(pfKey);
      const other = h.client.fetch('/api/models/catalog');
      await tick();
      assert.equal(h.pending[0]!.aborted, false);
      assert.equal(fgAc.signal.aborted, false);
      h.pending[0]!.resolve(jsonRes({ pools: [] }));
      h.pending[1]!.resolve(jsonRes({ models: [] }));
      const [r1, r2, rp] = await Promise.all([fg1, fg2, pfJoin, other]);
      assert.equal(r1.ok, true);
      assert.equal(r1.status, 200);
      assert.equal(r2.ok, true);
      assert.equal(rp.ok, true);
      assert.equal(h.pf.stats().hits, 1);
      h.pf.dispose();
      h.rc.dispose();
    }

    // (b) P1-1b: Feed-tail lookahead joined by foreground fetchPage survives unrelated foreground read.
    {
      const h = makeHarness();
      const api = histCache.createHttpHistoryApi({ client: h.client, cache: null, isOnline: () => true });
      const scope = { kind: 'channel' as const, channel: 'main' };
      const cursor = { beforeTs: 1000, beforeId: 'm-100' };
      const key = histCache.buildFeedPrefetchKey(scope, cursor, 75);
      let promotes = 0;
      assert.equal(h.pf.lookahead(key, (pCtx) => api.fetchPage({
        scope,
        cursor,
        limit: 75,
        signal: pCtx.signal,
        priority: 'low',
        fetch: pCtx.fetch,
        onPromote: () => {
          promotes += 1;
          void h.pf.consume(key);
        },
      }), { domain: 'feed:main', remaining: 100, viewport: 400 }), true);
      await tick();
      assert.equal(h.pending.length, 1);
      const fgAc = new AbortController();
      const fgPage = api.fetchPage({ scope, cursor, limit: 75, signal: fgAc.signal });
      const inbox = h.client.fetch('/api/inbox?limit=40');
      await tick();
      assert.equal(promotes, 1);
      assert.equal(h.pending[0]!.aborted, false);
      assert.equal(fgAc.signal.aborted, false);
      h.pending[0]!.resolve(jsonRes({ channel: 'main', posts: [], has_more: false, next_cursor: null }));
      h.pending[1]!.resolve(jsonRes({ items: [] }));
      const [page] = await Promise.all([fgPage, inbox]);
      assert.equal(page.hasMore, false);
      assert.equal(h.pf.stats().hits, 1);
      h.pf.dispose();
      h.rc.dispose();
    }

    // (c) P1-1c: 10 completed cursor-page lookaheads (5 via fetchPage, 5 via pager peekPage cache hit)
    //     record 10/10 hits with backedOff === false; raw api.peekPage (isFresh) does not consume.
    {
      const h = makeHarness();
      const pages = new Map<string, { payload: unknown; stale: boolean; fetchedAt: number }>();
      const memCache: NonNullable<Parameters<typeof histCache.createHttpHistoryApi>[0]>['cache'] = {
        partition: { instanceId: 'r2', principalHash: 'alice', storeId: 'default', schemaVersion: 9 },
        peekPage: (k: string) => pages.get(k) ?? null,
        getPage: async (k: string) => pages.get(k) ?? null,
        putPage: async (rec: { key: string; payload: unknown }) => {
          pages.set(rec.key, { payload: rec.payload, stale: false, fetchedAt: Date.now() });
          return true;
        },
      } as unknown as NonNullable<Parameters<typeof histCache.createHttpHistoryApi>[0]>['cache'];
      const api = histCache.createHttpHistoryApi({ client: h.client, cache: memCache, isOnline: () => true });
      const ac = new AbortController();
      const pager = histMod.createHistoryPager({ api, cache: memCache, pageSize: 75, isOnline: () => true, signal: ac.signal });
      const scope = { kind: 'channel' as const, channel: 'main', storeId: 'default' };
      const mkNode = (i: number) => ({ id: `m-${i}`, kind: 'message', created_at: 2000 - i, body: { text: `p${i}` } });
      pager.setScope(scope);
      // Seed initial head page (cursor -> page 0).
      const headP = pager.loadMore();
      await tick();
      h.pending.pop()!.resolve(jsonRes({
        channel: 'main',
        posts: [mkNode(0)],
        has_more: true,
        next_cursor: { before_ts: 1999, before_id: 'm-1' },
      }));
      await headP;

      // 5 pages consumed via createHistoryPager.loadMore() hitting peekPage synchronously.
      for (let i = 1; i <= 5; i++) {
        const cursor = { beforeTs: 2000 - i, beforeId: `m-${i}` };
        const key = histCache.buildFeedPrefetchKey(scope, cursor, 75);
        assert.equal(key.includes('store_id='), false);
        assert.equal(h.pf.lookahead(key, (pCtx) => api.fetchPage({
          scope,
          cursor,
          limit: 75,
          signal: pCtx.signal,
          priority: 'low',
          fetch: pCtx.fetch,
          onPromote: () => { void h.pf.consume(key); },
        }), { domain: 'feed:main', remaining: 50, viewport: 400 }), true);
        await tick();
        h.pending.pop()!.resolve(jsonRes({
          channel: 'main',
          posts: [mkNode(i)],
          has_more: true,
          next_cursor: { before_ts: 1999 - i, before_id: `m-${i + 1}` },
        }));
        await tick();
        // Raw api.peekPage (used by lookahead isFresh) must not prematurely consume.
        assert.ok(api.peekPage?.({ scope, cursor, limit: 75 }));
        assert.equal(h.pf.stats().hits, i - 1);
        await pager.loadMore();
        assert.equal(h.pf.stats().hits, i);
      }

      // 5 more pages consumed directly via foreground api.fetchPage (with shared scheduler fallback, no onPromote).
      const gSym = globalThis as Record<symbol, unknown>;
      const prevPf = gSym[oc.PREFETCH_SYMBOL];
      gSym[oc.PREFETCH_SYMBOL] = h.pf;
      try {
        for (let i = 6; i <= 10; i++) {
          const cursor = { beforeTs: 2000 - i, beforeId: `m-${i}` };
          const key = histCache.buildFeedPrefetchKey(scope, cursor, 75);
          assert.equal(h.pf.lookahead(key, (pCtx) => api.fetchPage({
            scope,
            cursor,
            limit: 75,
            signal: pCtx.signal,
            priority: 'low',
            fetch: pCtx.fetch,
          }), { domain: 'feed:main', remaining: 50, viewport: 400 }), true);
          await tick();
          h.pending.pop()!.resolve(jsonRes({
            channel: 'main',
            posts: [mkNode(i)],
            has_more: i < 10,
            next_cursor: i < 10 ? { before_ts: 1999 - i, before_id: `m-${i + 1}` } : null,
          }));
          await tick();
          assert.equal(h.pf.stats().hits, i - 1);
          await api.fetchPage({ scope, cursor, limit: 75, signal: ac.signal });
          assert.equal(h.pf.stats().hits, i);
        }
      } finally {
        gSym[oc.PREFETCH_SYMBOL] = prevPf;
        ac.abort();
      }
      const st = h.pf.stats();
      assert.equal(st.completed, 10);
      assert.equal(st.hits, 10);
      assert.equal(st.backedOff, false);
      h.pf.dispose();
      h.rc.dispose();
    }

    // (d) P2-1: Models ensureBucketHistory promotes in-flight prefetch on foreground historyInFlight join,
    //     and replaces an already-aborted queued prefetch with a fresh foreground request.
    {
      const h = makeHarness();
      const ac = new AbortController();
      const src = modelsMod.createHttpQuotaFeedSource({
        client: h.client,
        offlineCache: null,
        isOffline: () => false,
        isAuthRequired: () => false,
        document: null,
        signal: ac.signal,
      });
      let promotes = 0;
      const key = '/api/usage/series?window=24h&bucket=pool-a';
      assert.equal(h.pf.intent(key, (pCtx) => src.ensureBucketHistory('pool-a', '24h', false, {
        signal: pCtx.signal,
        request: pCtx.fetch,
        onPromote: () => {
          promotes += 1;
          void h.pf.consume(key);
        },
      }), { source: 'pointerdown', domain: 'quota' }), true);
      await tick();
      assert.equal(h.pending.length, 1);
      const fg1 = src.ensureBucketHistory('pool-a', '24h');
      const fg2 = src.ensureBucketHistory('pool-a', '24h');
      assert.equal(promotes, 1);
      // Queue a second bucket prefetch behind pool-a, abort it before pool-a finishes, then join from foreground.
      const deadAc = new AbortController();
      const deadPf = src.ensureBucketHistory('pool-b', '24h', false, {
        signal: deadAc.signal,
        request: (p, i) => h.client.fetch(p, i),
        onPromote: () => { throw new Error('must not promote aborted queued prefetch'); },
      });
      deadAc.abort();
      const fgB = src.ensureBucketHistory('pool-b', '24h');
      // Cancel pool-a prefetch + fire unrelated foreground fetch: pool-a must survive and populate historySamples.
      h.pf.cancel(key);
      const other = h.client.fetch('/api/inbox?limit=40');
      await tick();
      assert.equal(h.pending[0]!.aborted, false);
      h.pending[0]!.resolve(jsonRes({ quota_snapshots: [{ bucket: 'pool-a', ts: 1 }], quota_profiles: [], slot_rollups: [] }));
      h.pending[1]!.resolve(jsonRes({ items: [] }));
      await Promise.all([fg1, fg2, deadPf, other]);
      await tick();
      const reqB = h.pending.find((r) => r.url.includes('bucket=pool-b'));
      assert.ok(reqB, 'foreground pool-b must issue fresh fetch instead of reusing aborted queued prefetch');
      reqB.resolve(jsonRes({ quota_snapshots: [{ bucket: 'pool-b', ts: 2 }], quota_profiles: [], slot_rollups: [] }));
      await fgB;
      assert.equal(src.historySamples.peek().length, 2);
      assert.equal(h.pf.stats().hits, 1);
      ac.abort();
      h.pf.dispose();
      h.rc.dispose();
    }

    // (e) P3-1: Explicit storeId='default' omits store_id=default consistently with buildTaskLinkedThreadUrl.
    {
      const ac = new AbortController();
      const api = histCache.createHttpHistoryApi({ cache: null, isOnline: () => true });
      let sid = 'default';
      const snap: ReturnType<Parameters<typeof embedPool.createThreadPrefetchTaskFactory>[0]['getSnapshot']> = {
        graph: { messagesById: new Map(), repliesByRoot: new Map() },
        completeness: 'complete',
        queryHasMore: false,
        queryNextCursor: null,
      } as unknown as ReturnType<Parameters<typeof embedPool.createThreadPrefetchTaskFactory>[0]['getSnapshot']>;
      const mkTask = embedPool.createThreadPrefetchTaskFactory({
        bus: {},
        api,
        limit: embedPool.SWARM_PREFETCH_THREAD_LIMIT,
        defaultChannel: 'main',
        signal: ac.signal,
        now: () => 1_000,
        getCache: () => null,
        getSync: () => ({ storeId: sid, phase: 'live', authRequired: false }),
        getStoreId: () => sid,
        getViewer: () => 'alice',
        getActiveThread: () => '',
        getSnapshot: () => snap,
        canFetch: () => true,
      });
      assert.equal(mkTask('th-1')?.key, '/api/feed?thread_root_id=th-1&limit=75');
      assert.equal(mkTask('th-1')?.key, tasksMod.buildTaskLinkedThreadUrl('th-1', 'default'));
      sid = 's2';
      assert.equal(mkTask('th-1')?.key, '/api/feed?store_id=s2&thread_root_id=th-1&limit=75');
      ac.abort();
    }
  });
});
