// Focused unit tests for Swarm Chat/Thread bottom-pin, acked-outbox continuity,
// batched live SSE deltas, and short-unread thread open positioning (task-447).

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'core', sub)).href, context);
    }
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme', sub)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', sub)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const baseDir = dirname(fileURLToPath(context.parentURL));
      if (specifier.endsWith('.js')) {
        const ts = resolve(baseDir, specifier.replace(/\.js$/, '.ts'));
        if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
      } else if (!extname(specifier)) {
        const ts = resolve(baseDir, `${specifier}.ts`);
        if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

Object.assign(globalThis, { HTMLElement: class {} });

import type { NodeRecord, OutboxEntry } from '../../../../clients/web/core/state.ts';
const { effect, signal } = await import('../../../../clients/web/core/reactive.ts');
const graphMod = await import('../graph.ts');
const busMod = await import('../bus.ts');
const feedReadMod = await import('../feed_read.ts');
const actMod = await import('../activity_preview.ts') as Record<string, unknown>;
const scrollHelpers = await import('../../../../clients/web/components/scroll_helpers.ts');

describe('task-447: Swarm Chat & Thread scroll-pin & continuity', () => {
  it('retains acked outbox entries awaiting SSE echo (ackSeq set) as sent with zero flicker or duplication', () => {
    const t0 = Date.UTC(2026, 11, 25, 12, 0, 0);
    const ops = graphMod.buildSendMessageOps({
      id: 'msg-live-1',
      clientOpId: 'op-live-1',
      text: 'Hello live stream',
      author: 'human:alice',
      createdAt: t0 + 100,
    });
    const baseEntry: OutboxEntry = {
      clientOpId: 'op-live-1',
      storeId: 'default',
      door: 'two-way',
      dependsOn: [],
      preconditions: [],
      ops,
      baseSnapshot: {},
      status: 'inflight',
      attempts: 1,
      createdAt: t0 + 100,
    };

    const gInflight = graphMod.projectStoreGraph([], [], { outbox: [baseEntry], selfId: 'alice' });
    assert.equal(gInflight.omniMessages.length, 1);
    assert.equal(gInflight.omniMessages[0]!.pending, true);

    // HTTP commit acked (ackSeq=42) before SSE echo reaches bus.liveMessages: row must NOT vanish.
    const ackedEntry: OutboxEntry = { ...baseEntry, status: 'acked', ackSeq: 42 };
    const gAcked = graphMod.projectStoreGraph([], [], { outbox: [ackedEntry], selfId: 'alice' });
    assert.equal(gAcked.omniMessages.length, 1, 'acked entry awaiting SSE echo must stay rendered');
    assert.equal(gAcked.omniMessages[0]!.status, 'sent');
    assert.equal(gAcked.omniMessages[0]!.pending, false);
    assert.equal(gAcked.omniMessages[0]!.pendingStatus, undefined);
    assert.equal(gAcked.headSeq, 0, 'un-echoed acked entry must not inflate headSeq');

    // SSE echo arrives while acked entry is still in outbox -> 0 duplicates, same stabilized row ref.
    const srvNode: NodeRecord = {
      id: 'msg-live-1',
      version: 1,
      updated_at: t0 + 120,
      owner: 'human:alice',
      deleted: false,
      tags: ['message'],
      body: { body: 'Hello live stream', author: 'human:alice', created_at: t0 + 100, client_op_id: 'op-live-1', seq: 42 },
    };
    const gEcho = graphMod.projectStoreGraph([srvNode], [], { outbox: [ackedEntry], selfId: 'alice' });
    assert.equal(gEcho.omniMessages.length, 1);
    const stab = busMod.createStreamRowStabilizer();
    const kn = new Map();
    const rAck = stab.stabilize(graphMod.buildOmniRows(gAcked.omniMessages, { selfId: 'alice' }).rows, kn);
    const rEcho = stab.stabilize(graphMod.buildOmniRows(gEcho.omniMessages, { selfId: 'alice' }).rows, kn);
    assert.strictEqual(rAck, rEcho, 'acked -> SSE echo must preserve stabilized StreamRow identity');

    // Legacy acked entry without ackSeq is not resurrected; server-reassigned ID dedups by clientOpId.
    const gNoSeq = graphMod.projectStoreGraph([], [], { outbox: [{ ...baseEntry, status: 'acked' }], selfId: 'alice' });
    assert.equal(gNoSeq.omniMessages.length, 0);
    const gReassigned = graphMod.projectStoreGraph([{ ...srvNode, id: 'msg-srv-1' }], [], { outbox: [ackedEntry], selfId: 'alice' });
    assert.deepEqual(gReassigned.omniMessages.map((m) => m.id), ['msg-srv-1']);
  });

  it('batches live SSE put_node + put_edge in attachSwarmLiveStream so thread replies never flash as roots', () => {
    const ac = new AbortController();
    const bus = busMod.acquireSwarmBus({ defaultView: null } as unknown as Document, ac.signal);
    let listener: ((ev: unknown) => void) | null = null;
    busMod.attachSwarmLiveStream(bus, (fn) => { listener = fn as (ev: unknown) => void; return () => { listener = null; }; }, ac.signal);
    assert.ok(listener);

    const t0 = Date.UTC(2026, 11, 25, 12, 0, 0);
    const root: NodeRecord = {
      id: 'msg-root', version: 1, updated_at: t0, owner: 'human:alice', deleted: false,
      tags: ['message', 'channel:main'], body: { body: 'Root', created_at: t0, channel: 'main' },
    };
    const seenRootCounts: number[] = [];
    effect(() => {
      const g = graphMod.projectStoreGraph([root, ...bus.liveMessages.value.items], bus.liveEdges.value, { selfId: 'alice' });
      seenRootCounts.push(g.omniMessages.length);
    }, { signal: ac.signal });
    assert.deepEqual(seenRootCounts, [1]);

    listener!({
      kind: 'delta',
      storeId: 'default',
      txSeq: 1,
      lastSeq: 10,
      ops: [
        {
          kind: 'put_node',
          node: {
            id: 'rep-edge-1', version: 1, updated_at: t0 + 1000, owner: 'agent:lead', deleted: false,
            tags: ['message', 'channel:main'], body: { body: 'Edge-only reply', created_at: t0 + 1000, channel: 'main' },
          },
        },
        { kind: 'put_edge', edge: { src: 'rep-edge-1', kind: 'replies_to', dst: 'node:msg-root' } },
      ],
    });
    assert.deepEqual(seenRootCounts, [1, 1], 'edge-only reply must never transiently appear as a 2nd root');
    ac.abort();
  });

  it('positionThreadOnOpen stays pinned at bottom when short unread tail + New divider fit, and scrolls up when tall', () => {
    const mkFeed = (divDocTop: number, rowDocTop: number, sh = 2400, ch = 800, scrollPadTop = 0) => {
      const pinned = signal(true);
      let top = 0;
      let scrollToItemCalls = 0;
      let scrollEvents = 0;
      const sc = {
        clientHeight: ch,
        clientWidth: 400,
        scrollHeight: sh,
        ownerDocument: { defaultView: { getComputedStyle: () => ({ paddingTop: '0px', scrollPaddingTop: `${scrollPadTop}px` }) } },
        get scrollTop() { return top; },
        set scrollTop(v: number) { top = Math.max(0, Math.min(sh - ch, v)); },
        getBoundingClientRect: () => ({ top: 0, bottom: ch, height: ch }),
        dispatchEvent: () => { scrollEvents++; pinned.value = sh - ch - top <= 24; return true; },
      } as unknown as HTMLElement;
      const feed = {
        scrollerElement: sc,
        pinned,
        jumpToLatest() { top = sh - ch; pinned.value = true; },
        scrollToItem() {
          scrollToItemCalls++;
          // Simulate padded/clamped target above true bottom when unread is tall or reserve exists.
          top = Math.max(0, Math.min(sh - ch - 96, rowDocTop));
          pinned.value = sh - ch - top <= 24;
          return true;
        },
        querySelector(sel: string) {
          if (sel !== '.imp-feed-unread') return null;
          return { getBoundingClientRect: () => ({ top: divDocTop - top, bottom: divDocTop + 24 - top, height: 24 }) };
        },
      };
      return { feed, getTop: () => top, getCalls: () => scrollToItemCalls, getEvents: () => scrollEvents, pinned };
    };

    // 1 short unread reply: at bottom (top=1600), divider is at y=2240 -> viewport y=640 >= 12.
    const short = mkFeed(2240, 2264);
    assert.equal(feedReadMod.positionThreadOnOpen(short.feed as never, 'rep-31', 24), true);
    assert.equal(short.getTop(), 1600, 'short unread tail must stay at true bottom');
    assert.equal(short.pinned.peek(), true);
    assert.equal(short.getCalls(), 0, 'must not jump upward via scrollToItem when divider already fits');

    // Tall unread tail: at bottom (top=1600), divider is at y=1400 -> viewport y=-200 < 12.
    const tall = mkFeed(1400, 1424);
    assert.equal(feedReadMod.positionThreadOnOpen(tall.feed as never, 'rep-129', 24), true);
    assert.equal(tall.getCalls(), 1);
    assert.equal(tall.getTop(), 1388, 'tall unread tail reveals New divider 12px below top edge');
    assert.equal(tall.pinned.peek(), false);

    // Divider tucked under iOS scrollPaddingTop (44px): at bottom (top=1600), div y=1620 -> 20 < 44+12.
    const iosClip = mkFeed(1620, 1644, 2400, 800, 44);
    assert.equal(feedReadMod.positionThreadOnOpen(iosClip.feed as never, 'rep-20', 24), true);
    assert.equal(iosClip.getCalls(), 1);
    assert.equal(iosClip.pinned.peek(), false);
  });

  it('preserveFeedBottom trusts feed.pinned.peek() across pending growth and rebases KB anchor when unpinned', () => {
    const preserve = actMod['preserveFeedBottom'] as ((
      feed: { pinned: { peek(): boolean }; scrollerElement: HTMLElement | null; jumpToLatest(): void },
      mutate: () => boolean,
      opts?: { visible?: boolean; rebase?: boolean; bottomPx?: number },
    ) => boolean) | undefined;
    assert.equal(typeof preserve, 'function', 'preserveFeedBottom must be exported from activity_preview.ts');

    const pinned = signal(true);
    let jumps = 0;
    let shReads = 0;
    const sc = {
      hidden: false,
      parentElement: null,
      clientHeight: 723,
      clientWidth: 375,
      _sh: 3191,
      scrollTop: 2414, // dist = 54 > 24 (row grew before bar hid, while still pinned!)
      ownerDocument: {
        activeElement: { tagName: 'TEXTAREA', getAttribute: () => null },
        documentElement: { clientWidth: 375, clientHeight: 812 },
        defaultView: {
          innerWidth: 375,
          innerHeight: 812,
          visualViewport: null,
          getComputedStyle: () => ({ getPropertyValue: () => '' }),
          matchMedia: () => ({ matches: true }),
          addEventListener() {},
          removeEventListener() {},
        },
        addEventListener() {},
        removeEventListener() {},
      },
      get scrollHeight() { shReads++; return this._sh; },
      hasAttribute: () => false,
      getAttribute: () => null,
      contains: () => false,
      closest: () => null,
    };
    const feed = {
      pinned,
      scrollerElement: sc as unknown as HTMLElement,
      jumpToLatest() { jumps++; sc.scrollTop = Math.max(0, sc._sh - sc.clientHeight); pinned.value = true; },
    };

    // No-op mutation while pinned performs 0 scrollHeight reads and 0 jumps.
    assert.equal(preserve!(feed, () => false, { rebase: true }), false);
    assert.equal(shReads, 0);
    assert.equal(jumps, 0);

    // Pinned with pending dist=54 when activityBar hides -> flushes to bottom synchronously.
    assert.equal(preserve!(feed, () => { sc.clientHeight = 824; sc._sh = 3251; return true; }, { rebase: true }), true);
    assert.equal(jumps, 1);
    assert.equal(sc.scrollTop, 2427);

    // Unpinned (dist=100) on focused mobile -> activityBar opens -> rebases KB anchor with 0 jump/drift.
    const ac = new AbortController();
    pinned.value = false;
    sc.clientHeight = 812; sc._sh = 3689; sc.scrollTop = 2777;
    scrollHelpers.attachKeyboardScrollAnchor(sc as unknown as HTMLElement, { signal: ac.signal, manual: true });
    assert.equal(preserve!(feed, () => { sc.clientHeight = 670; sc._sh = 3588; return true; }, { rebase: true }), true);
    assert.equal(jumps, 1);
    assert.equal(scrollHelpers.syncKeyboardScroll(sc as unknown as HTMLElement), false);
    assert.equal(sc.scrollTop, 2777);

    // Unpinned with a pending real KB resize (670 -> 470) before a row-only change:
    // syncs the KB shift first instead of swallowing it via rebaseKeyboardScroll.
    sc.ownerDocument.defaultView.innerHeight = 612;
    sc.clientHeight = 470;
    assert.equal(preserve!(feed, () => { sc._sh = 3620; return true; }, { rebase: true }), true);
    assert.equal(jumps, 1);
    assert.equal(sc.scrollTop, 2977, 'pending KB resize must be synced before row-only mutation');
    ac.abort();
  });

  it('wraps main-Chat bindFeedProvenance/bindFeedWaiting and attachFeedThreadUnread in preserveBottom', async () => {
    const provMod = await import('../provenance.ts');
    const msgBodyMod = await import('../message_body.ts');
    const ac = new AbortController();
    const doc = {
      addEventListener() {},
      removeEventListener() {},
      createElement: () => ({
        dataset: {}, style: {}, hidden: false, className: '', textContent: '',
        setAttribute() {}, removeAttribute() {}, getAttribute: () => null,
        appendChild() {}, append() {}, remove() {}, addEventListener() {},
        querySelector: () => null, querySelectorAll: () => [],
      }),
    };
    const host = {
      ownerDocument: doc,
      querySelector: () => null,
      querySelectorAll: () => [],
      appendChild() {},
      addEventListener() {},
      removeEventListener() {},
    };
    const bus = busMod.acquireSwarmBus(doc as unknown as Document, ac.signal);
    const syncSig = signal({ storeId: 'default', phase: 'live' });
    const ctx = {
      state: {
        sync: syncSig,
        node: () => signal(undefined),
        local: () => signal(null),
        query: () => signal({ items: [], completeness: 'complete' }),
      } as never,
      dispatch: async () => ({ ok: true }) as never,
      signal: ac.signal,
      owner: null as never,
    };
    const pane = provMod.bindFeedProvenance({
      doc: doc as unknown as Document,
      host: host as unknown as HTMLElement,
      feed: host as unknown as ParentNode,
      ctx,
      bus,
      getThread: () => '',
      getSelf: () => 'alice',
      getMsgs: () => new Map(),
    });
    let provWraps = 0;
    const emptyGraph = graphMod.projectStoreGraph([], [], { selfId: 'alice' });
    const proj = signal({ graph: emptyGraph, completeness: 'complete', selfId: 'alice' });
    (pane.start as (...a: unknown[]) => void)(
      signal({ items: [] }),
      signal({ items: [] }),
      proj,
      signal({ derivedGoals: new Map(), threadOrigins: [] }),
      () => {},
      (fn: () => boolean) => { provWraps++; return fn(); },
    );
    assert.equal(provWraps, 2, 'both bindFeedProvenance and bindFeedWaiting effects must invoke preserveBottom');

    let unreadWraps = 0;
    msgBodyMod.attachFeedThreadUnread({
      ctx,
      bus,
      feed: host as unknown as ParentNode,
      projection: proj,
      activeChannel: signal('main'),
      registered: signal([]),
      getSeedWatermark: () => null,
      now: () => 1000,
      onChange: () => {},
      preserveBottom: (fn: () => boolean) => { unreadWraps++; return fn(); },
    } as Parameters<typeof msgBodyMod.attachFeedThreadUnread>[0]);
    assert.equal(unreadWraps, 1, 'attachFeedThreadUnread row sync must invoke preserveBottom');

    // P3: syncInlineOutboxBar clears the bar (never flashing 'Queued') when an entry is acked
    // before feed.ts clears msg.pending in a split P1 frame.
    const hcMod = await import('../history_cache.ts');
    let removed = false;
    const prevBar = { dataset: { part: 'outbox-bar' }, remove() { removed = true; } };
    const art = {
      isConnected: false,
      dataset: {},
      querySelector: () => (removed ? null : prevBar),
      appendChild() { throw new Error('acked entry must not append a Queued outbox bar'); },
    };
    const t0 = Date.UTC(2026, 11, 25, 12, 0, 0);
    const ackedOb: OutboxEntry = {
      clientOpId: 'op-ack-1',
      storeId: 'default',
      door: 'two-way',
      status: 'acked',
      ackSeq: 9,
      createdAt: t0,
      attempts: 1,
      needsProbe: false,
      dependsOn: [],
      preconditions: [],
      ops: [],
      baseSnapshot: {},
    };
    hcMod.syncInlineOutboxBar(
      doc as unknown as Document,
      art as unknown as HTMLElement,
      { id: 'm-ack', pending: true, status: 'sending', pendingStatus: 'inflight', clientOpId: 'op-ack-1' } as never,
      {
        signal: ac.signal,
        outboxState: { outbox: signal([ackedOb]), sync: signal({ phase: 'live' }) } as never,
      } as never,
    );
    assert.equal(removed, true, 'acked outbox entry must remove stale inline outbox bar');
    ac.abort();
  });

  it('task-487: preserveFeedBottom never snaps back via jumpToLatest during active upward touch/wheel gesture inside <=24px', () => {
    const preserve = actMod['preserveFeedBottom'] as (
      feed: { pinned: { peek(): boolean }; scrollerElement: HTMLElement | null; jumpToLatest(): void },
      mutate: () => boolean,
      opts?: { visible?: boolean; rebase?: boolean; bottomPx?: number },
    ) => boolean;
    const pinned = signal(true);
    let jumps = 0;
    const listeners = new Map<string, Set<(ev: unknown) => void>>();
    const docListeners = new Map<string, Set<(ev: unknown) => void>>();
    const mkAdd = (m: Map<string, Set<(ev: unknown) => void>>) =>
      (type: string, fn: (ev: unknown) => void, opts?: AddEventListenerOptions) => {
        if (opts?.signal?.aborted) return;
        let s = m.get(type); if (!s) { s = new Set(); m.set(type, s); }
        s.add(fn);
        opts?.signal?.addEventListener('abort', () => s?.delete(fn), { once: true });
      };
    const emit = (m: Map<string, Set<(ev: unknown) => void>>, type: string, ev: Record<string, unknown>) => {
      for (const fn of [...(m.get(type) ?? [])]) fn(ev);
    };
    const doc = {
      activeElement: null,
      documentElement: { clientWidth: 375, clientHeight: 812 },
      defaultView: {
        innerWidth: 375,
        innerHeight: 812,
        visualViewport: null,
        getComputedStyle: () => ({ getPropertyValue: () => '' }),
        matchMedia: () => ({ matches: true }),
        addEventListener() {},
        removeEventListener() {},
      },
      addEventListener: mkAdd(docListeners),
      removeEventListener() {},
    };
    const sc = {
      hidden: false,
      parentElement: null,
      clientHeight: 700,
      clientWidth: 375,
      _sh: 2400,
      scrollTop: 1692, // dist = 8px (<= 24px) during active pull-down!
      ownerDocument: doc,
      get scrollHeight() { return this._sh; },
      hasAttribute: () => false,
      getAttribute: () => null,
      contains: () => false,
      closest: () => null,
      addEventListener: mkAdd(listeners),
      removeEventListener() {},
    };
    const ac = new AbortController();
    let lastSh = sc._sh;
    let lastCh = sc.clientHeight;
    const guard = scrollHelpers.attachBottomPinGuard(sc as unknown as HTMLElement, {
      signal: ac.signal,
      isAuto: () => false,
      onLayout: () => {},
      isUserUp: (bp, holdRest) => {
        const dist = sc._sh - sc.clientHeight - sc.scrollTop;
        return dist > bp || Boolean(holdRest && dist > 1 && dist <= bp && sc._sh === lastSh && sc.clientHeight === lastCh);
      },
    });
    guard.setActive(true);
    const feed = {
      pinned,
      scrollerElement: sc as unknown as HTMLElement,
      jumpToLatest() { jumps++; sc.scrollTop = Math.max(0, sc._sh - sc.clientHeight); pinned.value = true; },
    };

    // Active touch pull-down at dist=8px (<= 24px): preserveFeedBottom MUST NOT snap back!
    emit(listeners, 'touchstart', { touches: [{ clientX: 180, clientY: 620 }], target: sc });
    emit(docListeners, 'touchmove', { touches: [{ clientX: 180, clientY: 632 }], target: sc });
    assert.equal(preserve(feed, () => { sc._sh = 2440; return true; }, { rebase: true }), true);
    assert.equal(jumps, 0, 'preserveFeedBottom must not call jumpToLatest during active touch drag inside <=24px');
    assert.equal(sc.scrollTop, 1692);

    // End touch and reset to bottom with no active gesture -> idle preserveFeedBottom still flushes.
    emit(docListeners, 'touchend', { touches: [] });
    guard.drain(true);
    sc.scrollTop = sc._sh - sc.clientHeight;
    assert.equal(preserve(feed, () => { sc._sh = 2480; return true; }, { rebase: true }), true);
    assert.equal(jumps, 1, 'idle pinned preserveFeedBottom must still call jumpToLatest');
    assert.equal(sc.scrollTop, 1780);

    // Pinned mutation that did NOT increase distBottom (> 0.5px) skips redundant jumpToLatest.
    assert.equal(preserve(feed, () => true, { rebase: false }), true);
    assert.equal(jumps, 1, 'preserveFeedBottom skips redundant jumpToLatest when already flush at bottom');

    // Resting 1 < dist <= 24px after scrollend: zero-height-change mutation (e.g. status label swap)
    // skips jumpToLatest, while genuine scrollHeight growth still flushes to bottom.
    lastSh = sc._sh;
    lastCh = sc.clientHeight;
    sc.scrollTop = sc._sh - sc.clientHeight - 12;
    assert.equal(preserve(feed, () => true, { rebase: false }), true);
    assert.equal(jumps, 1, 'preserveFeedBottom must not snap resting dist=12px on unchanged geometry');
    assert.equal(sc.scrollTop, 1768);
    assert.equal(preserve(feed, () => { sc._sh = 2490; return true; }, { rebase: false }), true);
    assert.equal(jumps, 2, 'preserveFeedBottom must still flush resting dist=12px on genuine growth');
    assert.equal(sc.scrollTop, 1790);
    ac.abort();
  });

  it('task-918: skips repliesSettled positionOnOpen after explicit jumpToLatest or user scroll, while preserving untouched unread/pendingScroll positioning', async () => {
    const [{ createState }, { createMemoryTransport }, threadMod, { acquireThreadReadStore }] = await Promise.all([
      import('../../../../clients/web/core/state.ts'),
      import('../../../../clients/web/core/transports/memory.ts'),
      import('../thread.ts'),
      import('../message_status.ts'),
    ]);

    type EvHandler = (ev: Record<string, unknown>) => void;
    const mkListeners = () => {
      const m = new Map<string, Set<EvHandler>>();
      return {
        add(type: string, fn: EvHandler, opts?: AddEventListenerOptions | boolean) {
          const sig = typeof opts === 'object' ? opts?.signal : undefined;
          if (sig?.aborted) return;
          let s = m.get(type);
          if (!s) { s = new Set(); m.set(type, s); }
          s.add(fn);
          sig?.addEventListener('abort', () => s?.delete(fn), { once: true });
        },
        remove(type: string, fn: EvHandler) { m.get(type)?.delete(fn); },
        emit(type: string, ev: Record<string, unknown> = {}) {
          for (const fn of [...(m.get(type) ?? [])]) fn({ type, ...ev });
        },
      };
    };

    const ROW_H = 80;
    const VIEW_H = 400;
    const makeDom = () => {
      const docL = mkListeners();
      const winL = mkListeners();
      let feedRef: Record<string, unknown> | null = null;
      const mkEl = (tag: string): Record<string, unknown> => {
        const l = mkListeners();
        const attrs = new Map<string, string>();
        const children: Array<Record<string, unknown>> = [];
        const el: Record<string, unknown> = {
          tagName: tag.toUpperCase(),
          nodeType: 1,
          className: '',
          hidden: false,
          tabIndex: -1,
          textContent: '',
          isConnected: true,
          clientHeight: VIEW_H,
          clientWidth: 400,
          dataset: {} as Record<string, string>,
          style: {} as Record<string, string>,
          children,
          parentElement: null as Record<string, unknown> | null,
          parentNode: null as Record<string, unknown> | null,
          ownerDocument: null as unknown,
          setAttribute(k: string, v: string) { attrs.set(k, v); if (k === 'hidden') el['hidden'] = true; },
          removeAttribute(k: string) { attrs.delete(k); if (k === 'hidden') el['hidden'] = false; },
          getAttribute(k: string) { return attrs.get(k) ?? null; },
          hasAttribute(k: string) { return attrs.has(k); },
          toggleAttribute(k: string, force?: boolean) {
            const on = force === undefined ? !attrs.has(k) : Boolean(force);
            if (on) attrs.set(k, ''); else attrs.delete(k);
            return on;
          },
          appendChild(c: Record<string, unknown>) {
            c['parentElement'] = el; c['parentNode'] = el; children.push(c); return c;
          },
          append(...cs: Array<Record<string, unknown>>) { for (const c of cs) (el['appendChild'] as (x: Record<string, unknown>) => void)(c); },
          insertBefore(c: Record<string, unknown>, ref: Record<string, unknown> | null) {
            c['parentElement'] = el; c['parentNode'] = el;
            const i = ref ? children.indexOf(ref) : -1;
            if (i >= 0) children.splice(i, 0, c); else children.push(c);
            return c;
          },
          replaceChildren(...cs: Array<Record<string, unknown>>) {
            children.length = 0;
            for (const c of cs) (el['appendChild'] as (x: Record<string, unknown>) => void)(c);
          },
          remove() {
            const p = el['parentElement'] as { children?: Array<Record<string, unknown>> } | null;
            if (p?.children) { const i = p.children.indexOf(el); if (i >= 0) p.children.splice(i, 1); }
            el['parentElement'] = null; el['parentNode'] = null;
          },
          contains(other: Record<string, unknown> | null) {
            for (let p = other; p; p = (p['parentElement'] as Record<string, unknown> | null) ?? null) if (p === el) return true;
            return false;
          },
          closest(sel: string) {
            if (sel === '[hidden]') {
              for (let p: Record<string, unknown> | null = el; p; p = (p['parentElement'] as Record<string, unknown> | null) ?? null) {
                if (p['hidden']) return p;
              }
            }
            return null;
          },
          matches: () => false,
          focus() { doc['activeElement'] = el; },
          blur() { if (doc['activeElement'] === el) doc['activeElement'] = doc['body']; },
          getBoundingClientRect: () => ({ top: 0, bottom: VIEW_H, height: VIEW_H, left: 0, right: 400, width: 400 }),
          querySelector: () => null,
          querySelectorAll: () => [],
          addEventListener: l.add,
          removeEventListener: l.remove,
          dispatchEvent(ev: Record<string, unknown>) { l.emit(String(ev['type']), ev); return true; },
        };
        el['ownerDocument'] = doc;
        if (tag.toLowerCase() === 'imp-feed') {
          const pinned = signal(true);
          const scL = mkListeners();
          let items: Array<{ key: string }> = [];
          let scrollTop = 0;
          let unreadAfterKey: string | null = null;
          const scrollToCalls: string[] = [];
          let jumpCalls = 0;
          let extraHeight = 0;
          const maxTop = () => Math.max(0, items.length * ROW_H + extraHeight - VIEW_H);
          const scroller: Record<string, unknown> = {
            tagName: 'IMP-SCROLL',
            nodeType: 1,
            hidden: false,
            isConnected: true,
            clientHeight: VIEW_H,
            clientWidth: 400,
            ownerDocument: null as unknown,
            parentElement: el,
            get scrollHeight() { return items.length * ROW_H + extraHeight; },
            get scrollTop() { return scrollTop; },
            set scrollTop(v: number) { scrollTop = Math.max(0, Math.min(maxTop(), v)); },
            getBoundingClientRect: () => ({ top: 0, bottom: VIEW_H, height: VIEW_H }),
            closest: () => null,
            contains: () => false,
            hasAttribute: () => false,
            getAttribute: () => null,
            addEventListener: scL.add,
            removeEventListener: scL.remove,
            dispatchEvent(ev: Record<string, unknown>) {
              const t = String(ev['type']);
              const atBot = maxTop() - scrollTop <= 24;
              if (pinned.peek() !== atBot) {
                pinned.value = atBot;
                l.emit('imp-pin-change', { detail: { pinned: atBot } });
              }
              scL.emit(t, { target: scroller, ...ev });
              l.emit(t, { target: scroller, ...ev });
              return true;
            },
          };
          scroller['ownerDocument'] = doc;
          Object.defineProperties(el, {
            items: {
              configurable: true,
              get() { return items; },
              set(next: Array<{ key: string }>) {
                items = Array.isArray(next) ? next : [];
                if (pinned.peek()) scrollTop = maxTop();
              },
            },
            unreadAfterKey: {
              configurable: true,
              get() { return unreadAfterKey; },
              set(v: string | null) { unreadAfterKey = v; },
            },
          });
          Object.assign(el, {
            pinned,
            scrollerElement: scroller,
            jumpToLatest() {
              jumpCalls += 1;
              scrollTop = maxTop();
              if (!pinned.peek()) {
                pinned.value = true;
                l.emit('imp-pin-change', { detail: { pinned: true } });
              }
            },
            scrollToItem(keyOrIdx: string | number) {
              const idx = typeof keyOrIdx === 'number' ? keyOrIdx : items.findIndex((r) => r.key === keyOrIdx);
              if (idx < 0) return false;
              scrollToCalls.push(String(keyOrIdx));
              scrollTop = Math.min(maxTop(), idx * ROW_H);
              const atBot = maxTop() - scrollTop <= 24;
              if (pinned.peek() !== atBot) {
                pinned.value = atBot;
                l.emit('imp-pin-change', { detail: { pinned: atBot } });
              }
              return true;
            },
            saveScroll: () => ({ pinned: pinned.peek(), anchors: [], top: scrollTop }),
            restoreScroll(st: { pinned: boolean; top: number } | null) {
              if (!st) return false;
              scrollTop = Math.max(0, Math.min(maxTop(), st.top));
              pinned.value = st.pinned;
              return true;
            },
            querySelector(sel: string) {
              if (sel !== '.imp-feed-unread' || !unreadAfterKey) return null;
              const idx = items.findIndex((r) => r.key === unreadAfterKey);
              if (idx < 0) return null;
              const divTop = (idx + 1) * ROW_H - scrollTop;
              return { getBoundingClientRect: () => ({ top: divTop, bottom: divTop + 24, height: 24 }) };
            },
            _scrollToCalls: scrollToCalls,
            _getJumpCalls: () => jumpCalls,
            _simulatePinnedRowGrowth(deltaPx: number) {
              extraHeight += deltaPx;
              if (pinned.peek()) {
                scrollTop = maxTop();
                scL.emit('scroll', { target: scroller });
                l.emit('scroll', { target: scroller });
              }
            },
          });
          feedRef = el;
        }
        return el;
      };
      const win = {
        innerWidth: 1440,
        innerHeight: 900,
        getComputedStyle: () => ({ direction: 'ltr', paddingTop: '0px', scrollPaddingTop: '0px', getPropertyValue: () => '' }),
        matchMedia: () => ({ matches: false }),
        addEventListener: winL.add,
        removeEventListener: winL.remove,
      };
      const doc: Record<string, unknown> = {
        visibilityState: 'visible',
        activeElement: null as unknown,
        body: null as unknown,
        documentElement: { dataset: {}, clientWidth: 1440, clientHeight: 900 },
        defaultView: win,
        createElement: mkEl,
        createTextNode: (txt: string) => ({ nodeType: 3, textContent: txt, parentElement: null, parentNode: null }),
        querySelector: () => null,
        querySelectorAll: () => [],
        addEventListener: docL.add,
        removeEventListener: docL.remove,
        dispatchEvent(ev: Record<string, unknown>) { docL.emit(String(ev['type']), ev); return true; },
      };
      doc['body'] = mkEl('body');
      doc['activeElement'] = doc['body'];
      return { doc, root: mkEl('div'), getFeed: () => feedRef! };
    };

    const t0 = Date.UTC(2026, 11, 25, 12, 0, 0);
    const makeThreadNodes = (prefix: string, baseSeq: number) => {
      const nodes: NodeRecord[] = [{
        id: `${prefix}-root`, version: 1, updated_at: t0 + baseSeq * 1000, owner: 'human:alice', deleted: false,
        tags: ['message', 'channel:main'],
        body: { body: `${prefix} root`, author: 'human:alice', channel: 'main', created_at: t0 + baseSeq * 1000, seq: baseSeq },
      }];
      const edges: Array<{ src: string; kind: string; dst: string }> = [];
      for (let i = 1; i <= 20; i++) {
        const id = `${prefix}-r${String(i).padStart(2, '0')}`;
        const seq = baseSeq + i;
        nodes.push({
          id, version: 1, updated_at: t0 + seq * 1000, owner: 'agent:lead', deleted: false,
          tags: ['message', 'channel:main'],
          body: { body: `${prefix} reply ${i}`, author: 'agent:lead', channel: 'main', reply_to: `${prefix}-root`, thread_id: `${prefix}-root`, created_at: t0 + seq * 1000, seq },
        });
        edges.push({ src: id, kind: 'replies_to', dst: `node:${prefix}-root` });
      }
      return { nodes, edges };
    };

    const thA = makeThreadNodes('th-a', 100);
    const thB = makeThreadNodes('th-b', 200);
    const thC = makeThreadNodes('th-c', 300);
    const allNodes = [...thA.nodes, ...thB.nodes, ...thC.nodes];
    const allEdges = [...thA.edges, ...thB.edges, ...thC.edges];
    const byRoot = new Map([['th-a-root', thA], ['th-b-root', thB], ['th-c-root', thC]]);

    const resolvers = new Map<string, () => void>();
    const historyApi = {
      fetchPage(req: { scope: { kind: string; threadRootId?: string } }) {
        const tid = req.scope.threadRootId ?? '';
        const data = byRoot.get(tid)!;
        return new Promise<Record<string, unknown>>((resolve) => {
          resolvers.set(tid, () => resolve({
            items: data.nodes.slice(1),
            root: data.nodes[0],
            rootId: tid,
            channel: 'main',
            edges: data.edges,
            hasMore: false,
            nextCursor: null,
          }));
        });
      },
    };

    const transport = createMemoryTransport({ initialNodes: allNodes, initialEdges: allEdges });
    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null });
    await state.ready;
    const ac = new AbortController();
    const { doc, root, getFeed } = makeDom();
    const bus = busMod.acquireSwarmBus(doc as unknown as Document, ac.signal);
    bus.liveStreamActive.value = true;
    bus.liveMessages.value = { items: allNodes, completeness: 'complete', hasMore: true, nextCursor: null };
    bus.liveEdges.value = allEdges;
    const readStore = acquireThreadReadStore(bus);
    // Mark baseline read before all 3 threads so r01..r20 are unread in every thread.
    readStore.restore({ v: 1, b: 50, t: {} });

    let curParams: Record<string, unknown> = { view: 'chat', thread: 'th-a-root', selfId: 'alice' };
    const paramSubs = new Set<(p: Record<string, unknown>) => void>();
    const setParams = (next: Record<string, unknown>) => {
      curParams = next;
      for (const fn of paramSubs) fn(curParams);
    };
    const ctx = {
      state,
      params: {
        get value() { return curParams; },
        peek: () => curParams,
        subscribe: (fn: (p: Record<string, unknown>) => void) => { paramSubs.add(fn); return () => paramSubs.delete(fn); },
      },
      dispatch: async () => ({ ok: true }),
      registerCommand: () => () => {},
      signal: ac.signal,
      owner: undefined,
    };

    const mount = threadMod.createSwarmThreadFactory({
      historyApi: historyApi as never,
      getEdges: () => allEdges as never,
    });
    try {
      mount(root as unknown as HTMLElement, ctx as never);
      await new Promise((r) => setTimeout(r, 10));

      const feed = getFeed() as unknown as {
        items: Array<{ key: string }>;
        pinned: { peek(): boolean };
        scrollerElement: { scrollTop: number; scrollHeight: number; clientHeight: number; dispatchEvent(e: Record<string, unknown>): boolean };
        jumpToLatest(): void;
        scrollToItem(k: string): boolean;
        _scrollToCalls: string[];
      };
      assert.ok(feed.items.length >= 20, 'th-a replies already rendered while hydrating');
      assert.ok(resolvers.has('th-a-root'), 'th-a history fetch in flight');

      // 1. Explicit jumpToLatest() during hydration must NOT be yanked back to r01 on repliesSettled.
      const bottomA = feed.scrollerElement.scrollHeight - feed.scrollerElement.clientHeight;
      feed.jumpToLatest();
      assert.equal(feed.scrollerElement.scrollTop, bottomA);
      assert.equal(feed.pinned.peek(), true);
      feed._scrollToCalls.length = 0;
      resolvers.get('th-a-root')!();
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(feed._scrollToCalls.length, 0, 'repliesSettled must skip positionOnOpen after explicit jumpToLatest()');
      assert.equal(feed.scrollerElement.scrollTop, bottomA, 'thread stays pinned at bottom after repliesSettled');
      assert.equal(feed.pinned.peek(), true);

      // 2. Explicit user scroll-up during hydration must stay at user scrollTop on repliesSettled (not yanked to r01 or bottom).
      setParams({ view: 'chat', thread: 'th-b-root', selfId: 'alice' });
      await new Promise((r) => setTimeout(r, 10));
      assert.ok(resolvers.has('th-b-root'), 'th-b history fetch in flight');
      feed.scrollerElement.scrollTop = 320;
      feed.scrollerElement.dispatchEvent({ type: 'scroll' });
      assert.equal(feed.pinned.peek(), false);
      feed._scrollToCalls.length = 0;
      resolvers.get('th-b-root')!();
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(feed._scrollToCalls.length, 0, 'repliesSettled must skip positionOnOpen after user scroll-up');
      assert.equal(feed.scrollerElement.scrollTop, 320, 'thread preserves user scrollTop on repliesSettled');
      assert.equal(feed.pinned.peek(), false);

      // 3. Switching to untouched thread th-c resets the guard; automatic ResizeObserver bottom-flush
      // while pinned does NOT count as user scroll, so repliesSettled still positions on firstUnreadKey (th-c-r01).
      setParams({ view: 'chat', thread: 'th-c-root', selfId: 'alice' });
      await new Promise((r) => setTimeout(r, 10));
      assert.ok(resolvers.has('th-c-root'), 'th-c history fetch in flight');
      (feed as unknown as { _simulatePinnedRowGrowth(px: number): void })._simulatePinnedRowGrowth(120);
      feed._scrollToCalls.length = 0;
      resolvers.get('th-c-root')!();
      await new Promise((r) => setTimeout(r, 20));
      assert.deepEqual(feed._scrollToCalls, ['th-c-r01'], 'untouched hydrating thread still positions on firstUnreadKey after auto bottom-flush');
      assert.equal(feed.pinned.peek(), false);
    } finally {
      ac.abort();
      state.dispose();
    }
  });
});
