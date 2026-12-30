// Deterministic pure-Node unit tests for goal-1454 M1.4:
// - Global P0/P1/P2 frame scheduler (clients/web/core/{queue,reactive,widgets}.ts)
// - 3-state view lifecycle (active / warm-frozen / hibernated) & < 64 KiB snapshot clamping
// - Domain-agnostic ui/core/ boundary & plugin timer/poll inactive-pane guards

import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {dirname, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';

import type {WorkbenchViewportStamp} from '../../../packages/workbench/ui/pages.ts';
import type {IdleDeadlineLike, QueueHost} from '../core/queue.ts';
import type {RunnableEffect} from '../core/reactive.ts';
import type {UiState} from '../core/state.ts';
import type {ResolvedTheme} from '../theme/index.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/platform/')) {
      const sub = specifier.slice('@imp/platform/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/platform', `${sub}.ts`)).href, context);
    }
    if (
      (specifier.startsWith('./') || specifier.startsWith('../'))
      && context.parentURL?.startsWith(pathToFileURL(REPO_ROOT).href)
    ) {
      if (specifier.endsWith('.js')) {
        return nextResolve(`${specifier.slice(0, -3)}.ts`, context);
      }
      if (!/\.[a-z]+$/i.test(specifier)) {
        return nextResolve(`${specifier}.ts`, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const { createQueue } = await import('../core/queue.ts');
const {
  batch,
  createScope,
  effect,
  setEffectScheduler,
  signal,
} = await import('../core/reactive.ts');
const { createWidgetRegistry } = await import('../core/widgets.ts');
const {
  MAX_HIBERNATED_SNAPSHOT_BYTES,
  MAX_HIBERNATED_VIEWS,
  MAX_WARM_FROZEN_VIEWS,
  MAX_WARM_FROZEN_VIEWS_MOBILE,
  WARM_FROZEN_HEAP_LIMIT_BYTES,
  WARM_FROZEN_HEAP_LIMIT_MOBILE_BYTES,
  WARM_FROZEN_IDLE_TTL_MS,
  WARM_FROZEN_NODE_LIMIT,
  WARM_FROZEN_NODE_LIMIT_MOBILE,
  WORKBENCH_VIEW_LIFECYCLE_EVENT,
  clampWorkbenchViewSnapshot,
  createWorkbenchViewLifecycle,
} = await import('../../../packages/workbench/ui/pages.ts');


function makeFakeHost(opts?: { readonly withRic?: boolean; readonly withYield?: boolean }) {
  let clock = 0;
  let seq = 0;
  let hidden = false;
  let inputPending = false;
  const rafs = new Map<number, (ts: number) => void>();
  const rics = new Map<number, { cb: (d: IdleDeadlineLike) => void; timeout: number }>();
  const timers = new Map<number, { cb: () => void; ms: number }>();
  const yields: Array<{ id: number; cb: () => void; cancelled: boolean }> = [];
  const visCbs = new Set<() => void>();

  const host: Partial<QueueHost> = {
    now: () => clock,
    requestAnimationFrame: (cb) => { const id = ++seq; rafs.set(id, cb); return id; },
    cancelAnimationFrame: (id) => { rafs.delete(id); },
    requestIdleCallback: opts?.withRic === false
      ? undefined
      : (cb, o) => { const id = ++seq; rics.set(id, { cb, timeout: o?.timeout ?? 0 }); return id; },
    cancelIdleCallback: opts?.withRic === false ? undefined : (id) => { rics.delete(id); },
    yieldMacrotask: opts?.withYield
      ? (cb) => {
          const item = { id: ++seq, cb, cancelled: false };
          yields.push(item);
          return () => { item.cancelled = true; };
        }
      : undefined,
    setTimeout: (cb, ms) => { const id = ++seq; timers.set(id, { cb, ms }); return id; },
    clearTimeout: (id) => { timers.delete(id); },
    isHidden: () => hidden,
    onVisibilityChange: (cb) => { visCbs.add(cb); return () => visCbs.delete(cb); },
    isInputPending: () => inputPending,
  };

  return {
    host,
    rafs,
    rics,
    timers,
    yields,
    advance: (ms: number) => { clock += ms; },
    setInputPending: (v: boolean) => { inputPending = v; },
    setHidden: (v: boolean) => { hidden = v; for (const cb of visCbs) cb(); },
    flushRaf: () => {
      const list = [...rafs.values()];
      rafs.clear();
      for (const cb of list) cb(clock);
      return list.length;
    },
    flushRic: (dl: IdleDeadlineLike = { didTimeout: false, timeRemaining: () => 50 }) => {
      const list = [...rics.values()];
      rics.clear();
      for (const it of list) it.cb(dl);
      return list.length;
    },
    flushTimers: () => {
      const list = [...timers.values()];
      timers.clear();
      for (const it of list) it.cb();
      return list.length;
    },
    flushYield: () => {
      const active = yields.splice(0).filter((y) => !y.cancelled);
      for (const y of active) y.cb();
      return active.length;
    },
  };
}

const VP_1440: WorkbenchViewportStamp = { width: 1440, height: 900, themeKey: 'default:dark:normal:cozy:1:0' };
const VP_1024: WorkbenchViewportStamp = { width: 1024, height: 768, themeKey: 'default:dark:normal:cozy:1:0' };
const VP_LIGHT: WorkbenchViewportStamp = { width: 1440, height: 900, themeKey: 'default:light:normal:cozy:1:0' };

describe('M1.4 P0/P1/P2 frame scheduler (clients/web/core/{queue,reactive,widgets}.ts)', () => {
  it('runs P0 synchronously, coalesces P1 effects once per rAF with per-entity latest-wins keys, and isolates panes', () => {
    const fh = makeFakeHost({ withRic: true });
    const q = createQueue({ host: fh.host });
    const sched = q.createEffectScheduler({ install: true });
    const log: string[] = [];
    try {
      const inputSig = signal('a');
      const e1 = signal(0);
      const e2 = signal(0);
      const e3 = signal(0);
      const stopP0 = effect(() => { log.push(`p0:${inputSig.value}`); }, { lane: 'P0' });
      const stopE1 = effect(() => { log.push(`e1:${e1.value}`); }, { lane: 'P1', key: 'entity:42' });
      const stopE2 = effect(() => { log.push(`e2:${e2.value}`); }, { lane: 'P1', key: 'entity:42' });
      const stopE3 = effect(() => { log.push(`e3:${e3.value}`); }, { lane: 'P1', key: 'entity:99' });
      log.length = 0;

      // Multiple P1 updates before rAF coalesce per entity key (latest wins); P0 executes inline immediately.
      e1.value = 1;
      e1.value = 2;
      e2.value = 7;
      e3.value = 10;
      e3.value = 11;
      assert.deepEqual(log, [], 'P1 effects must wait for rAF');
      assert.equal(q.stats().p1Pending, 2, 'entity:42 and entity:99 coalesce to 2 pending P1 entries');
      assert.equal(fh.rafs.size, 1, 'single rAF armed for the batch');

      inputSig.value = 'b';
      assert.deepEqual(log, ['p0:b'], 'P0 effect executes synchronously ahead of pending P1');

      // Direct queue.schedule P1 keys are scoped per paneId so pane-a and pane-b do not clobber each other.
      q.schedule('P1', () => log.push('pa:old'), { paneId: 'pane-a', key: 'entity:42' });
      q.schedule('P1', () => log.push('pa:new'), { paneId: 'pane-a', key: 'entity:42' });
      q.schedule('P1', () => log.push('pb:new'), { paneId: 'pane-b', key: 'entity:42' });
      q.cancelPane('pane-b');

      fh.flushRaf();
      assert.equal(log.includes('e1:1'), false);
      assert.equal(log.includes('e1:2'), false, 'superseded same-key P1 effect dropped (latest wins)');
      assert.equal(log.includes('e2:7'), true);
      assert.equal(log.includes('e3:11'), true);
      assert.equal(log.includes('pa:old'), false);
      assert.equal(log.includes('pa:new'), true);
      assert.equal(log.includes('pb:new'), false, 'cancelPane drops only the cancelled pane');
      assert.equal(q.stats().p1Pending, 0);

      stopP0();
      stopE1();
      stopE2();
      stopE3();
    } finally {
      sched.detach();
      q.dispose();
    }
  });

  it('caps P2 idle slices at <= 8 ms by default (even inside 50 ms rIC) and yields on isInputPending and P0 preemption', () => {
    const fh = makeFakeHost({ withRic: true, withYield: true });
    const q = createQueue({ host: fh.host });
    const order: string[] = [];
    try {
      for (let i = 1; i <= 5; i++) {
        q.schedule('P2', () => {
          order.push(`p2:${i}`);
          fh.advance(4);
        });
      }
      assert.equal(fh.rics.size, 1);
      // Even though rIC reports 50 ms remaining, default idleSliceMs=8 stops after 2 x 4 ms = 8 ms.
      fh.flushRic({ didTimeout: false, timeRemaining: () => 50 });
      assert.deepEqual(order, ['p2:1', 'p2:2']);
      assert.equal(q.stats().idleYields, 1);
      assert.equal(q.stats().p2Pending, 3);
      assert.equal(fh.yields.filter((y) => !y.cancelled).length, 1, 'continuation yields via macrotask');

      // Pending input before/during a slice yields immediately and re-arms rIC instead of spinning macrotasks.
      fh.setInputPending(true);
      fh.flushYield();
      assert.deepEqual(order, ['p2:1', 'p2:2'], 'zero P2 work runs while isInputPending() is true');
      assert.equal(q.stats().idleYields, 2);
      assert.equal(fh.rics.size, 1);

      // P0 scheduled synchronously during a P2 slice executes immediately and preempts remaining P2 work.
      fh.setInputPending(false);
      const q2 = createQueue({ host: fh.host });
      const p0Order: string[] = [];
      try {
        q2.schedule('P2', () => {
          p0Order.push('p2:a');
          fh.advance(1);
          q2.schedule('P0', () => p0Order.push('p0:escape'));
        });
        q2.schedule('P2', () => {
          p0Order.push('p2:b');
          fh.advance(1);
        });
        fh.flushRic({ didTimeout: false, timeRemaining: () => 50 });
        assert.deepEqual(p0Order, ['p2:a', 'p0:escape'], 'P0 runs inline and stops P2 slice before p2:b');
        assert.equal(q2.stats().p2Pending, 1);
        assert.equal(q2.stats().idleYields, 1);
        fh.flushYield();
        assert.deepEqual(p0Order, ['p2:a', 'p0:escape', 'p2:b']);
      } finally {
        q2.dispose();
      }
      assert.deepEqual(order, ['p2:1', 'p2:2', 'p2:3', 'p2:4', 'p2:5']);
      assert.equal(q.stats().p2Pending, 0);
    } finally {
      q.dispose();
    }
  });

  it('uses real MessageChannel macrotask fallback when rIC and navigator.scheduling.isInputPending are absent (Safari/WKWebView)', async () => {
    let clock = 0;
    const ran: Array<{ id: number; turn: number }> = [];
    let turn = 0;
    const q = createQueue({
      idleFallbackMs: 0,
      idleSliceMs: 8,
      host: {
        now: () => clock,
        requestIdleCallback: undefined,
        cancelIdleCallback: undefined,
        isHidden: () => false,
        onVisibilityChange: () => () => {},
        isInputPending: () => false,
      },
    });
    const done = new Promise<void>((resolve) => {
      for (let i = 1; i <= 4; i++) {
        q.schedule('P2', () => {
          ran.push({ id: i, turn });
          // Bump turn on microtask boundary after each macrotask slice.
          const cur = turn;
          queueMicrotask(() => { if (turn === cur) turn += 1; });
          clock += 5;
          if (i === 4) resolve();
        });
      }
    });
    const t0 = performance.now();
    await done;
    const elapsed = performance.now() - t0;
    q.dispose();
    assert.deepEqual(ran.map((r) => r.id), [1, 2, 3, 4]);
    // Slice 1 runs tasks 1 (0->5ms) and 2 (5->10ms >= 8ms), then yields via MessageChannel to a new turn for 3 & 4.
    assert.equal(ran[0]!.turn, ran[1]!.turn);
    assert.ok(ran[2]!.turn > ran[1]!.turn, `expected macrotask yield between slices: ${JSON.stringify(ran)}`);
    assert.equal(ran[2]!.turn, ran[3]!.turn);
    assert.ok(elapsed < 500, `MessageChannel yield should be prompt, got ${elapsed}ms`);

    // Cancelling/disposing while a MessageChannel continuation is armed must not fire after dispose.
    let firedAfterDispose = false;
    let c2 = 0;
    const q2 = createQueue({
      idleFallbackMs: 0,
      idleSliceMs: 8,
      host: {
        now: () => c2,
        requestIdleCallback: undefined,
        cancelIdleCallback: undefined,
        isHidden: () => false,
        onVisibilityChange: () => () => {},
        isInputPending: () => false,
      },
    });
    await new Promise<void>((resolve) => {
      q2.schedule('P2', () => {
        c2 += 10;
        queueMicrotask(() => { q2.dispose(); resolve(); });
      });
      q2.schedule('P2', () => { firedAfterDispose = true; });
    });
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(firedAfterDispose, false);
  });

  it('propagates createScope owner.id as effect paneId and tags widgets.ts subscribeScopedDelta with req.paneId', async () => {
    const seenEffects: Array<{ paneId: string | undefined; lane: string; key: string | undefined }> = [];
    const seenDeltaPanes: Array<string | undefined> = [];
    const prev = setEffectScheduler({
      schedule(e: RunnableEffect) {
        seenEffects.push({ paneId: e.paneId, lane: e.lane, key: e.key });
        e.run();
      },
    });
    const ac = new AbortController();
    try {
      const s = signal(1);
      const scope = createScope({ signal: ac.signal, owner: { id: 'slot:alpha', onError: () => {} } });
      scope.run(() => {
        effect(() => { Number(s.value); }, { key: 'row:1' });
      });
      s.value = 2;
      assert.deepEqual(seenEffects, [{ paneId: 'slot:alpha', lane: 'P1', key: 'row:1' }]);
      seenEffects.length = 0;

      const theme = signal<ResolvedTheme>({
        id: 'default',
        scheme: 'dark',
        contrast: 'normal',
        density: 'cozy',
        textScale: 1,
        forcedColors: false,
      } as unknown as ResolvedTheme);
      const reg = createWidgetRegistry({
        state: {} as unknown as UiState,
        theme,
        allowFirstParty: true,
        subscribeScopedDelta: (_filter, _fn, _sig, paneId) => {
          seenDeltaPanes.push(paneId);
          return () => {};
        },
      });
      const ws = signal(10);
      reg.register(
        {
          schemaVersion: 1,
          kind: 'unit.panel',
          title: 'Unit Panel',
          mode: 'module',
          capabilities: { capabilities: ['state.read', 'state.read:unit'], reads: ['unit'] },
        },
        {
          trust: 'first-party',
          factory(_root, ctx) {
            effect(() => { Number(ws.value); }, { key: 'item:7' });
            ctx.subscribeScopedDelta?.({ tags: ['unit'] }, () => {});
          },
        },
      );
      const root = {
        replaceChildren: () => {},
        setAttribute: () => {},
        removeAttribute: () => {},
        getAttribute: () => null,
        closest: () => null,
        dataset: {},
        addEventListener: () => {},
        removeEventListener: () => {},
      } as unknown as HTMLElement;
      const mw = await reg.mount({ kind: 'unit.panel', paneId: 'slot:unit.panel', root, signal: ac.signal });
      batch(() => { ws.value = 11; });
      assert.deepEqual(seenEffects, [{ paneId: 'slot:unit.panel:unit.panel', lane: 'P1', key: 'item:7' }]);
      assert.deepEqual(seenDeltaPanes, ['slot:unit.panel']);
      mw.unmount();
    } finally {
      ac.abort();
      setEffectScheduler(prev);
    }
  });
});

describe('M1.4 3-state view lifecycle & < 64 KiB snapshot clamping (packages/workbench/ui/pages.ts)', () => {
  it('enforces A -> B -> C -> D LRU (1 active, bounded warm-frozen, A hibernated), frame immediate eviction, and dirty carry-over', () => {
    assert.equal(MAX_WARM_FROZEN_VIEWS, 6);
    assert.equal(MAX_WARM_FROZEN_VIEWS_MOBILE, 4);
    assert.equal(MAX_HIBERNATED_SNAPSHOT_BYTES, 64 * 1024);
    assert.equal(MAX_HIBERNATED_VIEWS, 32);
    assert.equal(WORKBENCH_VIEW_LIFECYCLE_EVENT, 'imp-wb-view-lifecycle');

    const lc = createWorkbenchViewLifecycle({ maxWarm: 2 });
    const tA = lc.activate('a', VP_1440);
    assert.equal(tA.fromState, 'cold');
    assert.equal(tA.freeze, null);
    assert.deepEqual(tA.evict, []);
    assert.equal(lc.markDirty('a'), false, 'active view is never marked dirty');

    const tB = lc.activate('b', VP_1440);
    assert.equal(tB.freeze, 'a');
    assert.deepEqual(lc.inspect().warmFrozen, ['a']);
    assert.equal(lc.markDirty('a'), true);

    const tC = lc.activate('c', VP_1440);
    assert.equal(tC.freeze, 'b');
    assert.deepEqual(tC.evict, []);
    assert.deepEqual(lc.inspect().warmFrozen, ['b', 'a']);

    // Opening D keeps D active, C & B warm-frozen, and evicts dirty A to hibernated.
    const tD = lc.activate('d', VP_1440);
    assert.equal(tD.freeze, 'c');
    assert.deepEqual(tD.evict, ['a']);
    assert.equal(tD.evictedDirty.has('a'), true);
    assert.deepEqual(lc.inspect().warmFrozen, ['c', 'b']);
    assert.deepEqual(lc.inspect().hibernated, ['a']);
    assert.equal(lc.getState('a'), 'hibernated');
    assert.equal(lc.isDirty('a'), true);

    const stored = lc.storeSnapshot('a', {
      pageId: 'a',
      streamKey: 'a:main',
      primaryScrollTop: 420.5,
      detailScrollTop: 88,
      detailValue: 'item-3',
      fields: [{ key: 'p:textarea:draft', value: 'unsent note', selectionStart: 3, selectionEnd: 6 }],
      openDetails: ['p:sec-1'],
      viewport: VP_1440,
      capturedAtMs: 1234,
    });
    assert.ok(stored && stored.dirty === true);
    assert.ok(stored.bytes < MAX_HIBERNATED_SNAPSHOT_BYTES);
    assert.equal(lc.storeSnapshot('d', { pageId: 'd', streamKey: '', primaryScrollTop: 0, detailScrollTop: null, detailValue: '', viewport: VP_1440 }), null);
    assert.equal(lc.storeSnapshot('c', { pageId: 'c', streamKey: '', primaryScrollTop: 0, detailScrollTop: null, detailValue: '', viewport: VP_1440 }), null);

    // Opaque-origin frame page hibernates immediately without displacing warm-frozen C & B.
    const tFrame = lc.activate('frame1', VP_1440);
    assert.deepEqual(tFrame.evict, ['b']);
    assert.deepEqual(lc.inspect().warmFrozen, ['d', 'c']);
    const tBackA = lc.activate('a', VP_1440, { prevCanWarm: false });
    assert.equal(tBackA.fromState, 'hibernated');
    assert.equal(tBackA.freeze, null);
    assert.deepEqual(tBackA.evict, ['frame1']);
    assert.deepEqual(lc.inspect().warmFrozen, ['d', 'c'], 'frame page did not evict warm module views');
    assert.equal(tBackA.wasDirty, true);
    assert.equal(tBackA.snapshot?.primaryScrollTop, 420.5);
    assert.equal(tBackA.snapshot?.fields?.[0]?.value, 'unsent note');
    assert.equal(tBackA.snapshot?.fields?.[0]?.selectionStart, 3);
    assert.equal(tBackA.snapshot?.fields?.[0]?.selectionEnd, 6);
    assert.equal(lc.getSnapshot('a'), null, 'snapshot consumed on reactivation');
  });

  it('defaults to 6 warm-frozen desktop / 4 mobile, keeps chat pinned, and evicts on node/heap/idle pressure', () => {
    let clock = 1_000;
    const lc = createWorkbenchViewLifecycle({ pinned: ['chat'], now: () => clock });
    for (const v of ['chat', 'tasks', 'agents', 'flywheel', 'models', 'views', 'settings']) {
      const tr = lc.activate(v, VP_1440);
      assert.deepEqual(tr.evict, [], `7-view tour stays warm on desktop (${v})`);
      clock += 1_000;
    }
    assert.deepEqual(lc.inspect().warmFrozen, ['views', 'models', 'flywheel', 'agents', 'tasks', 'chat']);
    // 8th view evicts oldest unpinned ('tasks'), keeping 'chat' pinned.
    lc.markDirty('tasks');
    const t8 = lc.activate('diff', VP_1440);
    assert.deepEqual(t8.evict, ['tasks']);
    assert.equal(t8.evictedDirty.has('tasks'), true);
    assert.deepEqual(lc.inspect().warmFrozen, ['settings', 'views', 'models', 'flywheel', 'agents', 'chat']);

    // Node-pressure eviction sheds oldest unpinned until total <= ceiling, preserving 'chat'.
    const nodes: Record<string, number> = { chat: 2_000, agents: 4_000, flywheel: 4_000, models: 2_000, views: 1_000, settings: 1_000 };
    const byNodes = lc.evictWarm({ maxNodes: WARM_FROZEN_NODE_LIMIT, countNodes: (id) => nodes[id] ?? 0 });
    assert.deepEqual(byNodes.evict, ['agents']);
    assert.ok(lc.isWarmFrozen('chat'));

    // Extended idle TTL evicts only stale unpinned views (flywheel froze at 5_000, chat at 2_000).
    clock = 5_000 + WARM_FROZEN_IDLE_TTL_MS;
    const byIdle = lc.evictWarm({ maxIdleMs: WARM_FROZEN_IDLE_TTL_MS });
    assert.deepEqual(byIdle.evict, ['flywheel']);
    assert.ok(lc.isWarmFrozen('chat'));

    // Heap-pressure eviction sheds one oldest unpinned view per pass; explicit maxWarm: 0
    // (OS memory warning) clears all remaining unpinned warm views while keeping 'chat' pinned.
    lc.markDirty('models');
    const byHeap = lc.evictWarm({ heapBytes: WARM_FROZEN_HEAP_LIMIT_BYTES + 1, maxHeapBytes: WARM_FROZEN_HEAP_LIMIT_BYTES });
    assert.deepEqual(byHeap.evict, ['models']);
    assert.equal(byHeap.evictedDirty.has('models'), true);
    assert.deepEqual(lc.inspect().warmFrozen, ['settings', 'views', 'chat']);
    const byWarn = lc.evictWarm({ maxWarm: 0 });
    assert.deepEqual(byWarn.evict, ['views', 'settings']);
    assert.deepEqual(lc.inspect().warmFrozen, ['chat']);

    // Mobile cap (4) + mobile ceilings.
    const mob = createWorkbenchViewLifecycle({ maxWarm: MAX_WARM_FROZEN_VIEWS_MOBILE, pinned: ['chat'] });
    for (const v of ['chat', 'tasks', 'agents', 'flywheel', 'models', 'settings']) mob.activate(v, VP_1440);
    assert.deepEqual(mob.inspect().warmFrozen, ['models', 'flywheel', 'agents', 'chat']);
    assert.deepEqual(mob.inspect().hibernated, ['tasks']);
    assert.ok(WARM_FROZEN_HEAP_LIMIT_MOBILE_BYTES < 35 * 1024 * 1024);
    assert.ok(WARM_FROZEN_NODE_LIMIT_MOBILE < WARM_FROZEN_NODE_LIMIT);
  });

  it('tracks viewport resize & theme toggle while warm-frozen (zero-relayout when unchanged, 1 sync when changed)', () => {
    const lc = createWorkbenchViewLifecycle();
    lc.activate('a', VP_1440);
    lc.activate('b', VP_1440);

    // Unchanged viewport & theme -> needsLayoutSync = false.
    const same = lc.activate('a', VP_1440);
    assert.equal(same.fromState, 'warm-frozen');
    assert.equal(same.viewportChanged, false);
    assert.equal(same.themeChanged, false);
    assert.equal(same.needsLayoutSync, false);

    // Resize while b is warm-frozen -> viewportChanged = true, needsLayoutSync = true.
    const resized = lc.activate('b', VP_1024);
    assert.equal(resized.fromState, 'warm-frozen');
    assert.equal(resized.viewportChanged, true);
    assert.equal(resized.themeChanged, false);
    assert.equal(resized.needsLayoutSync, true);

    // Theme toggle while a is warm-frozen (frozen at VP_1440) -> themeChanged = true, needsLayoutSync = true.
    lc.activate('a', VP_1440);
    lc.activate('b', VP_1440);
    const themed = lc.activate('a', VP_LIGHT);
    assert.equal(themed.viewportChanged, false);
    assert.equal(themed.themeChanged, true);
    assert.equal(themed.needsLayoutSync, true);

    // Same-view re-activation is a no-op.
    const noop = lc.activate('a', VP_LIGHT);
    assert.equal(noop.fromState, 'active');
    assert.equal(noop.freeze, null);
    assert.equal(noop.needsLayoutSync, false);
  });

  it('clamps snapshots strictly < 64 KiB UTF-8 with surrogate safety, circular-JSON resilience, proto filtering, and LRU/purge bounds', () => {
    const enc = new TextEncoder();
    const emojiDraft = '🚀'.repeat(40_000); // 160 KB UTF-8 (surrogate pairs)
    const circular: Record<string, unknown> = { a: 1 };
    circular['self'] = circular;

    const snap = clampWorkbenchViewSnapshot({
      pageId: 'alpha',
      streamKey: 'alpha:s1',
      primaryScrollTop: 912.345,
      detailScrollTop: -5,
      detailValue: 'd-9',
      extra: circular as unknown as null,
      openDetails: Array.from({ length: 100 }, (_, i) => `p:det-${i}`),
      fields: [{ key: 'p:textarea:msg', value: emojiDraft, selectionStart: 70_000, selectionEnd: 79_999 }],
      params: Object.assign(Object.create(null), { q: 'hi', ['__proto__']: 'bad', constructor: 'bad', prototype: 'bad' }),
      dirty: false,
      viewport: VP_1440,
      capturedAtMs: 9999,
    });
    const actualBytes = enc.encode(JSON.stringify(snap)).byteLength;
    assert.equal(snap.bytes, actualBytes, 'reported bytes matches exact serialized UTF-8 byte length');
    assert.ok(actualBytes < MAX_HIBERNATED_SNAPSHOT_BYTES, `expected < 65536, got ${actualBytes}`);
    assert.equal(snap.truncated, true);
    assert.equal(snap.extra, undefined);
    assert.equal(snap.openDetails, undefined, 'openDetails dropped before truncating draft fields');
    assert.equal(snap.primaryScrollTop, 912.35);
    assert.equal(snap.detailScrollTop, null);
    assert.deepEqual(Object.keys(snap.params ?? {}), ['q']);
    const kept = snap.fields?.[0];
    assert.ok(kept && kept.value.length > 0, 'draft prefix preserved within budget');
    const lastCode = kept.value.charCodeAt(kept.value.length - 1);
    assert.ok(lastCode < 0xd800 || lastCode > 0xdbff, 'must not split a UTF-16 surrogate pair');
    assert.ok((kept.selectionStart ?? 0) <= kept.value.length);
    assert.ok((kept.selectionEnd ?? 0) <= kept.value.length);

    // Oversized extra is dropped first while preserving full small draft & openDetails.
    const snap2 = clampWorkbenchViewSnapshot({
      pageId: 'beta',
      streamKey: 'beta:s1',
      primaryScrollTop: 120,
      detailScrollTop: null,
      detailValue: '',
      extra: { blob: 'x'.repeat(80_000) },
      openDetails: ['p:keep'],
      fields: [{ key: 'p:input:q', value: 'keep me', selectionStart: 2, selectionEnd: 4 }],
      viewport: VP_1440,
    });
    assert.equal(snap2.truncated, true);
    assert.equal(snap2.extra, undefined);
    assert.deepEqual(snap2.openDetails, ['p:keep']);
    assert.equal(snap2.fields?.[0]?.value, 'keep me');
    assert.ok(snap2.bytes < MAX_HIBERNATED_SNAPSHOT_BYTES);

    // Flipping dirty on a stored snapshot keeps exact byte accounting and stays < maxSnapshotBytes.
    const lc = createWorkbenchViewLifecycle({ maxWarm: 0, maxHibernated: 2 });
    lc.activate('v1', VP_1440);
    lc.activate('v2', VP_1440);
    const s1 = lc.storeSnapshot('v1', { pageId: 'v1', streamKey: '', primaryScrollTop: 10, detailScrollTop: null, detailValue: '', dirty: false, viewport: VP_1440 })!;
    assert.equal(lc.markDirty('v1'), true);
    const s1d = lc.getSnapshot('v1')!;
    assert.equal(s1d.dirty, true);
    assert.equal(s1d.bytes, enc.encode(JSON.stringify(s1d)).byteLength);
    assert.ok(s1d.bytes <= s1.bytes);

    // maxHibernated LRU evicts oldest snapshot; clearSnapshots wipes all on auth/store rotation.
    lc.activate('v3', VP_1440);
    lc.storeSnapshot('v2', { pageId: 'v2', streamKey: '', primaryScrollTop: 20, detailScrollTop: null, detailValue: '', viewport: VP_1440 });
    lc.activate('v4', VP_1440);
    lc.storeSnapshot('v3', { pageId: 'v3', streamKey: '', primaryScrollTop: 30, detailScrollTop: null, detailValue: '', viewport: VP_1440 });
    assert.equal(lc.getSnapshot('v1'), null);
    assert.ok(lc.getSnapshot('v2') && lc.getSnapshot('v3'));
    lc.clearSnapshots();
    assert.equal(lc.inspect().totalSnapshotBytes, 0);
    assert.deepEqual(lc.inspect().dirty, []);
    lc.remove('v4');
    assert.equal(lc.inspect().active, null);
  });

  it('keeps edited ui/core/ modules 100% domain-agnostic and guards un-pausable plugin timers', () => {
    const forbidden = /\b(workbench|flywheel|swarm|quota|omnibox|kanban|agents_panel|imp-wb-)\b/i;
    for (const rel of ['clients/web/core/queue.ts', 'clients/web/core/reactive.ts', 'clients/web/core/widgets.ts']) {
      const src = readFileSync(resolve(REPO_ROOT, rel), 'utf8');
      const m = forbidden.exec(src);
      assert.equal(m, null, `${rel} leaked domain symbol: ${m?.[0]}`);
    }
    for (const rel of [
      'packages/flywheel/ui/index.ts',
      'packages/agents/ui/agents_panel.ts',
      'packages/swarm/ui/activity_preview.ts',
      'packages/swarm/ui/agents.ts',
      'packages/models/ui/index.ts',
    ]) {
      const src = readFileSync(resolve(REPO_ROOT, rel), 'utf8');
      assert.ok(src.includes('[data-pane-inactive="true"]'), `${rel} must guard timer/poll on inactive pane`);
    }
    const fw = readFileSync(resolve(REPO_ROOT, 'packages/flywheel/ui/index.ts'), 'utf8');
    assert.ok(fw.includes(WORKBENCH_VIEW_LIFECYCLE_EVENT), 'flywheel must pause/resume schedulers on view lifecycle');
  });
});
