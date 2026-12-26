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
const UI_ROOT = resolve(REPO_ROOT, 'ui');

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

import type { NodeRecord, OutboxEntry } from '../../../../ui/core/state.ts';
const { effect, signal } = await import('../../../../ui/core/reactive.ts');
const graphMod = await import('../graph.ts');
const busMod = await import('../bus.ts');
const feedReadMod = await import('../feed_read.ts');
const actMod = await import('../activity_preview.ts') as Record<string, unknown>;
const scrollHelpers = await import('../../../../ui/components/scroll_helpers.ts');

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
    const guard = scrollHelpers.attachBottomPinGuard(sc as unknown as HTMLElement, {
      signal: ac.signal,
      isAuto: () => false,
      onLayout: () => {},
      isUserUp: (bp) => sc._sh - sc.clientHeight - sc.scrollTop > bp,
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
    ac.abort();
  });
});
