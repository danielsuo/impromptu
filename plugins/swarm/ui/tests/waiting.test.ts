// Focused unit tests for Chat typed `waiting_on` filtering, rollup dedup, preserveDom indicators,
// idempotent clear/resolve, and live SSE open/resolve reactivity (task-194).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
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

import type { EdgeRecord, NodeRecord, SyncStatus } from '../../../../ui/core/state.ts';
import type { ActiveWaitsSnapshot, RolledWait, WaitTargetView, WaitingApiClient } from '../waiting.ts';

// Verify bare-Node import of waiting.ts with zero DOM globals.
assert.equal(typeof globalThis.HTMLElement, 'undefined');
const waiting = await import('../waiting.ts');
assert.equal(typeof waiting.projectWaiting, 'function');

Object.assign(globalThis, { HTMLElement: class {} });

const [reactive, graphMod, agentSync, histMod, provMod, busMod] = await Promise.all([
  import('../../../../ui/core/reactive.ts'),
  import('../graph.ts'),
  import('../agent_sync.ts'),
  import('../history.ts'),
  import('../provenance.ts'),
  import('../bus.ts'),
]);

const { computed, signal } = reactive;

const wt = (kind: WaitTargetView['kind'], id: string, since_ms?: number): WaitTargetView => ({
  kind,
  id,
  wait_target: `${kind}:${id}`,
  ...(since_ms !== undefined ? { since_ms } : {}),
});

const mkNode = (id: string, tags: string[], body: Record<string, unknown>, seq = 1, version = 1): NodeRecord => ({
  id,
  tags,
  owner: typeof body['author'] === 'string' ? body['author'] : 'agent:lead',
  body: body as never,
  version,
  updated_at: seq * 1_000,
});

const mkSync = (over: Partial<SyncStatus> = {}): SyncStatus => ({
  storeId: 'default',
  phase: 'live',
  lastSeq: 1,
  pendingCount: 0,
  conflictCount: 0,
  unknownCount: 0,
  uiUpdateAvailable: null,
  ...over,
});

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

class FakeEl {
  tagName: string;
  ownerDocument: FakeDoc;
  type = '';
  className = '';
  textContent = '';
  hidden = false;
  dataset: Record<string, string> = {};
  parentElement: FakeEl | null = null;
  children: FakeEl[] = [];
  private attrs = new Map<string, string>();
  private listeners = new Map<string, Array<(ev: Record<string, unknown>) => void>>();

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  get firstChild(): FakeEl | null { return this.children[0] ?? null; }
  get firstElementChild(): FakeEl | null { return this.children[0] ?? null; }
  setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  addEventListener(type: string, fn: (ev: Record<string, unknown>) => void): void {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), fn]);
  }
  removeEventListener(): void {}
  dispatch(type: string, extra: Record<string, unknown> = {}): { stopped: boolean; prevented: boolean } {
    const state = { stopped: false, prevented: false };
    const ev = {
      type,
      target: this,
      ...extra,
      stopPropagation: () => { state.stopped = true; },
      preventDefault: () => { state.prevented = true; },
    };
    let cur: FakeEl | null = this;
    while (cur) {
      for (const fn of cur.listeners.get(type) ?? []) fn(ev);
      if (state.stopped) break;
      cur = cur.parentElement;
    }
    return state;
  }
  click(): { stopped: boolean; prevented: boolean } { return this.dispatch('click'); }
  focus(): void { this.ownerDocument.activeElement = this; }
  contains(other: unknown): boolean {
    if (other === this) return true;
    return this.children.some((c) => c.contains(other));
  }
  appendChild(c: FakeEl): FakeEl {
    if (c.parentElement) c.remove();
    c.parentElement = this;
    this.children.push(c);
    return c;
  }
  insertBefore(c: FakeEl, ref: FakeEl | null): FakeEl {
    if (c.parentElement) c.remove();
    c.parentElement = this;
    const idx = ref ? this.children.indexOf(ref) : -1;
    if (idx < 0) this.children.push(c);
    else this.children.splice(idx, 0, c);
    return c;
  }
  append(...cs: FakeEl[]): void { for (const c of cs) this.appendChild(c); }
  removeChild(c: FakeEl): FakeEl { c.remove(); return c; }
  remove(): void {
    if (!this.parentElement) return;
    this.parentElement.children = this.parentElement.children.filter((x) => x !== this);
    this.parentElement = null;
  }
  hasClass(cls: string): boolean { return this.className.split(/\s+/).includes(cls); }
  findAll(cls: string): FakeEl[] {
    const out: FakeEl[] = [];
    for (const c of this.children) {
      if (c.hasClass(cls)) out.push(c);
      out.push(...c.findAll(cls));
    }
    return out;
  }
  allText(): string { return this.textContent + this.children.map((c) => c.allText()).join(''); }
  querySelector(sel: string): FakeEl | null {
    const m = /^article\.swarm-entry\[data-message-id="(.+)"\]$/.exec(sel.trim());
    if (m) return this.findAll('swarm-entry').find((e) => e.dataset['messageId'] === m[1]) ?? null;
    if (sel.startsWith(':scope > .')) return this.children.find((c) => c.hasClass(sel.slice(10))) ?? null;
    if (sel.startsWith('.')) return this.findAll(sel.slice(1))[0] ?? null;
    return null;
  }
}

class FakeDoc {
  defaultView = null;
  visibilityState = 'visible';
  activeElement: FakeEl | null = null;
  hasManifest = false;
  private listeners = new Map<string, Array<(ev: unknown) => void>>();
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  querySelector(sel: string): unknown {
    return sel === 'meta[name="imp-asset-manifest"]' && this.hasManifest ? {} : null;
  }
  addEventListener(type: string, fn: (ev: unknown) => void): void {
    this.listeners.set(type, [...(this.listeners.get(type) ?? []), fn]);
  }
  removeEventListener(): void {}
  emit(type: string, ev: unknown = {}): void {
    for (const fn of this.listeners.get(type) ?? []) fn(ev);
  }
}

describe('task-194 Chat typed waiting_on filter, rollup, indicator & SSE reactivity', () => {
  it('consumes typed WaitTargetView only (zero raw waiting:* tag parsing) and deduplicates root/reply/task rollups', () => {
    const src = readFileSync(resolve(SWARM_UI_ROOT, 'waiting.ts'), 'utf8');
    assert.doesNotMatch(src, /tags\.[^;]*waiting:/, 'waiting.ts must never parse raw waiting:* node tags');
    const filterBoxCss = readFileSync(resolve(UI_ROOT, 'components/filter_box.css'), 'utf8');
    assert.match(filterBoxCss, /\[data-part='shortcut-count'\][\s\S]*?tabular-nums/);

    // Malformed / string / mismatched wait_target entries are ignored.
    assert.deepEqual(
      waiting.parseWaitingOn([
        'waiting:human:alice',
        { kind: 'bogus', id: 'alice', wait_target: 'bogus:alice' },
        { kind: 'human', id: 'alice', wait_target: 'agent:alice' },
        wt('external', 'ci', 500),
        wt('human', 'alice', 300),
        wt('human', 'alice', 100),
      ]),
      [wt('human', 'alice', 100), wt('external', 'ci', 500)],
    );

    // Viewer matching: human:<selfId> + generic human:owner match; other concrete humans do not.
    assert.equal(waiting.isWaitingOnViewer(wt('human', 'alice'), 'alice'), true);
    assert.equal(waiting.isWaitingOnViewer(wt('human', 'owner'), 'alice'), true);
    assert.equal(waiting.isWaitingOnViewer(wt('human', 'bob'), 'alice'), false);
    assert.equal(waiting.isWaitingOnViewer(wt('human', 'bob'), 'user'), false);
    assert.equal(waiting.isWaitingOnViewer(wt('human', 'owner'), 'user'), true);
    assert.equal(waiting.isWaitingOnViewer(wt('agent', 'alice'), 'alice'), false);

    // Message carrying ONLY a raw tag (no typed waiting_on) is never treated as waiting.
    const rawOnly = mkNode('m-raw', ['message', 'waiting:human:alice'], {
      author: 'agent:lead', text: 'raw tag only', seq: 1, created_at: 1_000,
    }, 1);
    const root = mkNode('m-1', ['message'], { author: 'agent:lead', text: 'approve release', seq: 2, created_at: 2_000 }, 2);
    const reply = mkNode('r-1', ['message'], { author: 'agent:worker-1', text: 'ping', reply_to: 'm-1', seq: 3, created_at: 3_000 }, 3);
    const mUnopened = mkNode('m-2', ['message'], { author: 'agent:lead', text: 'old thread', seq: 4, created_at: 4_000 }, 4);
    const mDone = mkNode('m-done', ['message'], { author: 'agent:lead', text: 'shipped', seq: 5, created_at: 5_000 }, 5);
    const mAgent = mkNode('m-agent', ['message'], { author: 'human:alice', text: 'check fork', seq: 6, created_at: 6_000 }, 6);
    const mBob = mkNode('m-bob', ['message'], { author: 'agent:lead', text: 'ask bob', seq: 7, created_at: 7_000 }, 7);
    const graph = graphMod.projectStoreGraph([rawOnly, root, reply, mUnopened, mDone, mAgent, mBob], [], { selfId: 'alice' });

    const activeTask = mkNode('task-1', ['task', 'status:in_progress'], { status: 'in_progress', origin_message_id: 'm-1' }, 2);
    const doneTask = mkNode('task-done', ['task', 'status:done'], { status: 'done', origin_message_id: 'm-done' }, 5);
    const store = waiting.createWaitingStore();
    store.applySnapshot({
      asOfSeq: 10,
      items: [
        { nodeId: 'm-1', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alice', 400), wt('external', 'ci', 200)] },
        { nodeId: 'r-1', version: 1, kind: 'message', threadId: 'm-1', linkedMessageIds: [], waitingOn: [wt('human', 'owner', 250), wt('role', 'eng/reviewer', 300)] },
        { nodeId: 'task-1', version: 1, kind: 'task', linkedMessageIds: ['m-1'], waitingOn: [wt('human', 'alice', 150), wt('external', 'ci', 180)] },
        // Unopened reply not present in messagesById still rolls up via server-resolved threadId.
        { nodeId: 'r-hidden', version: 1, kind: 'message', threadId: 'm-2', linkedMessageIds: [], waitingOn: [wt('human', 'alice', 900)] },
        // Stale snapshot entry for a task that just closed in live SSE is excluded immediately.
        { nodeId: 'task-done', version: 1, kind: 'task', linkedMessageIds: ['m-done'], waitingOn: [wt('human', 'alice', 100)] },
        { nodeId: 'm-agent', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('agent', 'lead-f-2db5ef', 600)] },
        { nodeId: 'm-bob', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'bob', 700)] },
      ],
    });

    const proj = waiting.projectWaiting({
      messagesById: graph.messagesById,
      workNodes: [activeTask, doneTask],
      derivedByThread: new Map([
        ['m-1', [{ id: 'task-1', status: 'in_progress', waitingOn: [wt('human', 'alice', 150)] }]],
        ['m-done', [{ id: 'task-done', status: 'done', waitingOn: [wt('human', 'alice', 100)] }]],
      ]),
      storeState: store.state.value,
      selfId: 'alice',
    });

    assert.equal(proj.byThread.has('m-raw'), false);
    assert.equal(proj.byThread.has('m-done'), false);
    const m1Waits = proj.byThread.get('m-1')!;
    assert.deepEqual(m1Waits.map((w) => w.key), ['me', 'role:eng/reviewer', 'external:ci']);
    assert.equal(m1Waits[0]!.sinceMs, 150);
    assert.deepEqual(m1Waits[0]!.sources, [
      { nodeId: 'm-1', waitTarget: 'human:alice' },
      { nodeId: 'r-1', waitTarget: 'human:owner' },
      { nodeId: 'task-1', waitTarget: 'human:alice' },
    ]);
    assert.deepEqual(m1Waits[2]!.sources, [
      { nodeId: 'm-1', waitTarget: 'external:ci' },
      { nodeId: 'task-1', waitTarget: 'external:ci' },
    ]);

    // Filter composition: shortcuts OR, waiting:* + free-text AND, exact @handle matching.
    const run = (q: string, sc = { unread: false, mentions: false, working: false, waiting: false }) =>
      agentSync.filterChatMessages(graph.omniMessages, q, sc, {
        repliesByRoot: graph.repliesByRoot,
        unreadIds: new Set(['m-bob']),
        workingIds: new Set(['m-agent']),
        waitingByThread: proj.byThread,
        selfId: 'alice',
      }).map((m) => m.id).sort();

    assert.deepEqual(run('', { unread: false, mentions: false, working: false, waiting: true }), ['m-1', 'm-2']);
    assert.deepEqual(run('waiting:me'), ['m-1', 'm-2']);
    assert.deepEqual(run('waiting:me release'), ['m-1']);
    assert.deepEqual(run('waiting:human:alice'), ['m-1', 'm-2'], 'raw-tag-only m-raw must not match');
    assert.deepEqual(run('waiting:@lead-f-2db5ef'), ['m-agent']);
    assert.deepEqual(run('waiting:@lead'), [], 'exact handle: @lead must not match @lead-f-2db5ef');
    assert.deepEqual(run('waiting:@bob'), ['m-bob']);
    assert.deepEqual(run('waiting:role:eng/reviewer'), ['m-1']);
    assert.deepEqual(run('waiting:external:ci'), ['m-1']);
    assert.deepEqual(run('waiting:me waiting:external:ci'), ['m-1']);
    assert.deepEqual(run('waiting:external:missing'), []);
    assert.deepEqual(run('', { unread: true, mentions: false, working: false, waiting: true }), ['m-1', 'm-2', 'm-bob']);
    assert.deepEqual(run('', { unread: false, mentions: false, working: true, waiting: true }), ['m-1', 'm-2', 'm-agent']);
    assert.deepEqual(run('waiting:me', { unread: true, mentions: false, working: false, waiting: false }), []);
    assert.deepEqual(run('fork', { unread: false, mentions: false, working: true, waiting: true }), ['m-agent']);

    // Calm empty-state copy & shortcut descriptor.
    assert.equal(
      agentSync.describeEmptyChatFilter('', { unread: false, mentions: false, working: false, waiting: true }),
      'Nothing is waiting on you in this channel.',
    );
    assert.equal(
      agentSync.describeEmptyChatFilter('waiting:me', { unread: false, mentions: false, working: false, waiting: false }),
      'Nothing is waiting on you in this channel.',
    );
    assert.equal(
      agentSync.describeEmptyChatFilter('deploy', { unread: false, mentions: false, working: false, waiting: true }),
      'No messages waiting on you matched "deploy".',
    );
    assert.equal(
      agentSync.describeEmptyChatFilter('', { unread: true, mentions: false, working: true, waiting: true }),
      'No unread, working, or waiting-on-you messages in this channel.',
    );
    assert.deepEqual(
      agentSync.buildChatFilterShortcuts(
        { unread: false, mentions: false, working: false, waiting: true },
        { unread: 1, mentions: 0, working: 0, waiting: 2 },
      ),
      [
        { id: 'unread', label: 'Unread', icon: 'inbox', active: false, count: 1 },
        { id: 'mentions', label: 'Mentions', icon: 'message-circle', active: false },
        { id: 'working', label: 'Working', icon: 'bot', active: false },
        { id: 'waiting', label: 'Waiting on me', icon: 'user', active: true, count: 2 },
      ],
    );
    assert.ok(agentSync.serializeChatFilter({ unread: true, mentions: true, working: true, waiting: true }).length <= 64);
  });

  it('seeds typed waiting_on from /api/feed posts, replies, and derived_goals without mutating NodeRecord keys', async () => {
    const ac = new AbortController();
    const api = histMod.createHttpHistoryApi({
      fetchFn: (async () => new Response(JSON.stringify({
        ok: true,
        channel: 'main',
        thread_root_id: 'm-1',
        root: {
          id: 'm-1', tags: ['message'], owner: 'agent:lead', version: 2, updated_at: 1_000,
          body: { author: 'agent:lead', text: 'root', created_at: 1_000 },
          waiting_on: [wt('human', 'alice', 1_000)],
        },
        replies: [{
          id: 'r-1', tags: ['message'], owner: 'agent:worker-1', version: 1, updated_at: 1_500,
          body: { author: 'agent:worker-1', text: 'rep', reply_to: 'm-1', created_at: 1_500 },
          waiting_on: [wt('agent', 'reviewer-task-9', 1_500)],
        }],
        edges: [],
        has_more: false,
        next_cursor: null,
        derived_goals: {
          'm-1': [{
            id: 'task-9', kind: 'task', title: 'Ship', status: 'in_review', updated_at: 2_000,
            waiting_on: [wt('human', 'alice', 1_200), wt('external', 'tap', 1_800)],
          }],
        },
      }), { status: 200, headers: { 'content-type': 'application/json' } })) as typeof fetch,
    });
    const page = await api.fetchPage({ scope: { kind: 'thread', threadRootId: 'm-1' }, cursor: null, limit: 50, signal: ac.signal });
    assert.equal('waiting_on' in page.root!, false);
    assert.deepEqual(waiting.readNodeWaiting(page.root!), [wt('human', 'alice', 1_000)]);
    assert.deepEqual(waiting.readNodeWaiting(page.items[0]!), [wt('agent', 'reviewer-task-9', 1_500)]);

    // Live work node at same updated_at without inline waiting_on preserves seeded derived_goals waitingOn.
    const liveTask = mkNode('task-9', ['task', 'status:in_review'], { title: 'Ship', status: 'in_review', origin_message_id: 'm-1' }, 2);
    const graph = graphMod.projectStoreGraph([page.root!, ...page.items], [], { selfId: 'alice' });
    const prov = provMod.projectDerivedWork({
      workNodes: [liveTask],
      edges: [] as EdgeRecord[],
      messagesById: graph.messagesById,
      repliesByRoot: graph.repliesByRoot,
      seededByMessage: page.derivedGoals!,
    });
    const wp = waiting.projectWaiting({
      messagesById: graph.messagesById,
      workNodes: [liveTask],
      derivedByThread: prov.byThread,
      seededNodes: [page.root!, ...page.items],
      selfId: 'alice',
    });
    assert.deepEqual(wp.byThread.get('m-1')!.map((w) => w.key), ['me', 'agent:reviewer-task-9', 'external:tap']);
    assert.equal(wp.byThread.get('m-1')![0]!.sources.length, 2);

    // Once a live work node closes (status:done), its seeded waits drop immediately.
    const closedTask = mkNode('task-9', ['task', 'status:done'], { title: 'Ship', status: 'done', origin_message_id: 'm-1' }, 3, 2);
    const wpClosed = waiting.projectWaiting({
      messagesById: graph.messagesById,
      workNodes: [closedTask],
      derivedByThread: prov.byThread,
      seededNodes: [page.root!, ...page.items],
      selfId: 'alice',
    });
    assert.deepEqual(wpClosed.byThread.get('m-1')!.map((w) => w.key), ['me', 'agent:reviewer-task-9']);
    ac.abort();
  });

  it('wires Waiting on me shortcut tap-dismiss, URL sync, persistence restore, and live SSE open/resolve reactivity', async () => {
    const ac = new AbortController();
    const doc = new FakeDoc();
    const boxListeners = new Map<string, Array<(ev: unknown) => void>>();
    const boxInput = { focus: () => {}, blur: () => {} };
    const closeReasons: string[] = [];
    const observedSig = signal(false);
    const box = {
      id: '',
      className: '',
      size: 'sm',
      placeholder: '',
      value: '',
      open: false,
      hidden: true,
      active: false,
      get observed() { return observedSig.value; },
      shortcuts: [] as Array<{ id: string; label: string; active: boolean; count?: number }>,
      activeShortcuts: [] as string[],
      inputElement: boxInput,
      setAttribute: () => {},
      addEventListener: (t: string, fn: (ev: unknown) => void) => {
        boxListeners.set(t, [...(boxListeners.get(t) ?? []), fn]);
      },
      close: (reason: string) => {
        closeReasons.push(reason);
        box.open = false;
        box.hidden = true;
        return true;
      },
      emit: (t: string, detail: unknown) => {
        for (const fn of boxListeners.get(t) ?? []) fn({ detail, preventDefault: () => {} });
      },
    };
    const origCreate = doc.createElement.bind(doc);
    doc.createElement = (tag: string) => (tag === 'imp-filter-box' ? (box as unknown as FakeEl) : origCreate(tag));

    const viewActions: Array<Record<string, unknown>> = [];
    const wrap = {
      dataset: {} as Record<string, string>,
      closest: (s: string) => (s === '[data-widget="workbench.shell"]' ? {} : null),
      dispatchEvent: (ev: CustomEvent<Record<string, unknown>>) => { viewActions.push(ev.detail); return true; },
    };
    const bar = { hidden: true };

    const syncSig = signal<SyncStatus>(mkSync({ lastSeq: 1 }));
    const m1 = mkNode('m1', ['message'], { author: 'agent:lead', text: 'first', seq: 1, created_at: 1_000 }, 1, 1);
    const m2 = mkNode('m2', ['message'], { author: 'agent:lead', text: 'second', seq: 2, created_at: 2_000 }, 2, 1);
    const msgQuery = signal({ items: [m1, m2], completeness: 'complete', hasMore: false, nextCursor: null });
    const taskQuery = signal({ items: [] as NodeRecord[], completeness: 'complete', hasMore: false, nextCursor: null });
    const goalQuery = signal({ items: [] as NodeRecord[], completeness: 'complete', hasMore: false, nextCursor: null });
    const paramsSig = signal<Record<string, unknown>>({ view: 'chat', q: '', filter: '' });
    const paramSubs = new Set<(p: Record<string, unknown>) => void>();
    const setParams = (patch: Record<string, unknown>) => {
      const next = { ...paramsSig.peek(), ...patch };
      paramsSig.value = next;
      for (const fn of paramSubs) fn(next);
    };
    const navCalls: Array<Record<string, unknown>> = [];
    const ctx = {
      signal: ac.signal,
      owner: undefined,
      state: {
        sync: syncSig,
        query: () => goalQuery,
      },
      params: {
        peek: () => paramsSig.peek(),
        subscribe: (fn: (p: Record<string, unknown>) => void) => { paramSubs.add(fn); return () => paramSubs.delete(fn); },
      },
      dispatch: async (_id: string, args: Record<string, unknown>) => {
        navCalls.push(args);
        setParams({
          ...(typeof args['view'] === 'string' ? { view: args['view'] } : {}),
          ...(typeof args['q'] === 'string' ? { q: args['q'] } : {}),
          ...(typeof args['filter'] === 'string' ? { filter: args['filter'] } : {}),
        });
        return {};
      },
    };

    const bus = busMod.acquireSwarmBus(doc as unknown as Document, ac.signal);
    const wStore = waiting.acquireWaitingStore(bus);
    let serverSnap: ActiveWaitsSnapshot = {
      asOfSeq: 1,
      items: [{ nodeId: 'm1', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alice', 1_000)] }],
    };
    let listCalls = 0;
    const api: WaitingApiClient = {
      async listActive() { listCalls += 1; return serverSnap; },
      async clearNode({ nodeId }) { return { nodeId, version: 2, changed: true, waitingOn: [] }; },
    };
    wStore.configure({ api, fastDebounceMs: 5, seqDebounceMs: 10 });
    wStore.watch({ doc: doc as unknown as Document, ctx: ctx as never, nodeQueries: [msgQuery, taskQuery, goalQuery] });

    const inChatSig = computed(() => paramsSig.value['view'] === 'chat');
    const activeThreadSig = computed(() => '');
    const fc = agentSync.createFeedFilterController({
      doc: doc as never,
      wrap: wrap as never,
      bar: bar as never,
      ctx: ctx as never,
      bus,
      paramsSig: paramsSig as never,
      inChatSig,
      activeThreadSig,
      taskQuery: taskQuery as never,
    });
    const graphSig = computed(() => graphMod.projectStoreGraph(msgQuery.value.items, [], { selfId: 'alice' }));
    const model = computed(() => fc.filterMessages({
      messages: graphSig.value.omniMessages,
      graph: graphSig.value,
      wm: null,
      selfId: 'alice',
      activeChannel: 'main',
    }));
    fc.start(() => ({
      messages: graphSig.value.omniMessages,
      graph: graphSig.value,
      wm: null,
      selfId: 'alice',
      activeChannel: 'main',
    }));

    await sleep(25);
    assert.ok(listCalls >= 1);

    // In shell, Chat emits zero topbar search buttons; observing via omnibox `?` populates live Waiting count.
    const latestActions = () => viewActions[viewActions.length - 1]!['actions'] as Array<Record<string, unknown>>;
    assert.deepEqual(latestActions(), []);
    observedSig.value = true;
    assert.equal(box.open, false);
    const chip = (id: string) => box.shortcuts.find((s) => s.id === id)!;
    assert.equal(chip('waiting').count, 1);

    // Tap Waiting on me -> keeps docked box collapsed + URL ?filter=waiting + hasFilterSig active.
    box.active = true;
    box.activeShortcuts = ['waiting'];
    box.emit('imp-toggle', { id: 'waiting', active: true, activeShortcuts: ['waiting'], hasActive: true });
    observedSig.value = false;
    await sleep(0);
    assert.deepEqual(closeReasons, []);
    assert.equal(box.open, false);
    assert.equal(bar.hidden, true);
    assert.equal(fc.hasFilterSig.value, true);
    assert.deepEqual(latestActions(), []);
    assert.equal(paramsSig.peek()['filter'], 'waiting');
    assert.equal(navCalls[navCalls.length - 1]!['filter'], 'waiting');
    assert.deepEqual(model.value.filtered.map((m) => m.id), ['m1']);
    const initialFilterKey = model.value.filterKey;

    // Live SSE opens a wait on m2 (node tag change + lastSeq advance) -> m2 enters without changing filterKey.
    serverSnap = {
      asOfSeq: 2,
      items: [
        { nodeId: 'm1', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alice', 1_000)] },
        { nodeId: 'm2', version: 2, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'owner', 2_000)] },
      ],
    };
    msgQuery.value = { ...msgQuery.peek(), items: [m1, { ...m2, version: 2, tags: ['message', 'updated'] }] };
    syncSig.value = mkSync({ lastSeq: 2 });
    await sleep(30);
    assert.deepEqual(model.value.filtered.map((m) => m.id).sort(), ['m1', 'm2']);
    assert.equal(model.value.filterKey, initialFilterKey);

    // Live SSE human reply resolves m1 (via wait.resolved event with reason=replied) -> m1 drops immediately.
    assert.equal(wStore.ingestEvent({
      kind: 'wait.resolved',
      seq: 3,
      target: 'm1',
      payload: { node_id: 'm1', wait_target: 'human:alice', target_kind: 'human', reason: 'replied' },
    }), true);
    assert.deepEqual(model.value.filtered.map((m) => m.id), ['m2']);

    // Stale snapshot (seq 2) cannot resurrect m1; identical seq-4 snapshot keeps state ref stable.
    assert.equal(wStore.applySnapshot(serverSnap), false);
    serverSnap = { asOfSeq: 4, items: [] };
    syncSig.value = mkSync({ lastSeq: 4 });
    await sleep(35);
    assert.deepEqual(model.value.filtered, []);
    assert.equal(model.value.hasFilter, true);
    const refAfter4 = wStore.state.peek();
    assert.equal(wStore.applySnapshot({ asOfSeq: 5, items: [] }), false);
    assert.equal(wStore.state.peek(), refAfter4, 'no-op snapshot must not churn reactive state');

    // View switch away & Workbench per-view filter restore (task-181) preserves ?filter=waiting & ?q=
    // without re-opening the docked <imp-filter-box> in shell (task-220).
    setParams({ view: 'tasks', q: '', filter: '' });
    assert.equal(fc.hasFilterSig.value, false);
    setParams({ view: 'chat', q: 'waiting:@lead-f-1', filter: 'waiting' });
    assert.deepEqual(fc.shortcutsSig.value, { unread: false, mentions: false, working: false, waiting: true });
    assert.equal(box.value, 'waiting:@lead-f-1');
    assert.equal(box.open, false);
    assert.equal(bar.hidden, true);
    assert.equal(fc.hasFilterSig.value, true);
    assert.deepEqual(latestActions(), []);

    // One-tap clear resets both q and filter.
    fc.clearAll(true);
    await sleep(0);
    assert.equal(paramsSig.peek()['filter'], '');
    assert.equal(paramsSig.peek()['q'], '');
    assert.equal(fc.hasFilterSig.value, false);

    // Without imp-asset-manifest or custom api, watch() does zero background fetches.
    const origFetch = globalThis.fetch;
    let strayFetches = 0;
    globalThis.fetch = (async () => { strayFetches += 1; throw new Error('unexpected'); }) as typeof fetch;
    try {
      const memStore = waiting.createWaitingStore();
      memStore.watch({ doc: new FakeDoc() as unknown as Document, ctx: ctx as never, nodeQueries: [msgQuery] });
      await sleep(15);
      assert.equal(strayFetches, 0);
    } finally {
      globalThis.fetch = origFetch;
    }
    ac.abort();
  });

  it('renders preserveDom wait pills with clickable @agent/@human links and idempotent clear with rollback', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = 'm-1';
    let rowClicks = 0;
    art.addEventListener('click', () => { rowClicks += 1; });
    host.appendChild(art);

    const opened: string[] = [];
    const cleared: RolledWait[] = [];
    const linkOpts = {
      onOpenAgent: (h: string) => opened.push(`agent:${h}`),
      onOpenHuman: (h: string) => opened.push(`human:${h}`),
    };
    const rwMe: RolledWait = {
      key: 'me', target: wt('human', 'alice'), targets: [wt('human', 'alice')], isMe: true,
      sources: [{ nodeId: 'm-1', waitTarget: 'human:alice' }, { nodeId: 'task-1', waitTarget: 'human:alice' }],
    };
    const rwAgent: RolledWait = {
      key: 'agent:lead-f-2db5ef', target: wt('agent', 'lead-f-2db5ef'), targets: [wt('agent', 'lead-f-2db5ef')], isMe: false,
      sources: [{ nodeId: 'm-1', waitTarget: 'agent:lead-f-2db5ef' }],
    };
    const rwBob: RolledWait = {
      key: 'human:bob', target: wt('human', 'bob'), targets: [wt('human', 'bob')], isMe: false,
      sources: [{ nodeId: 'm-1', waitTarget: 'human:bob' }],
    };

    const map1 = new Map([['m-1', [rwMe, rwAgent]]]);
    assert.equal(waiting.syncMountedWaiting(host as never, new Map(), map1, (rw) => cleared.push(rw), linkOpts), true);
    const slot = art.querySelector(':scope > .swarm-entry-waiting')!;
    const [pillMe, pillAgent] = slot.children;
    assert.equal(pillMe!.dataset['tone'], 'warn');
    assert.equal(pillMe!.querySelector('.swarm-wait-label')!.allText(), 'Waiting on you');
    assert.equal(pillMe!.querySelector('.swarm-wait-clear')!.getAttribute('aria-label'), 'Clear waiting on you');
    const agentLink = pillAgent!.querySelector('.swarm-agent-ref')!;
    assert.equal(agentLink.getAttribute('href'), '/?view=agents&agent=lead-f-2db5ef');
    assert.equal(agentLink.textContent, '@lead-f-2db5ef');

    // Re-syncing identical state is a strict no-op; adding a 3rd pill preserves existing DOM nodes.
    assert.equal(waiting.syncMountedWaiting(host as never, map1, map1, (rw) => cleared.push(rw), linkOpts), false);
    const map2 = new Map([['m-1', [rwMe, rwBob, rwAgent]]]);
    assert.equal(waiting.syncMountedWaiting(host as never, map1, map2, (rw) => cleared.push(rw), linkOpts), true);
    assert.equal(art.querySelector(':scope > .swarm-entry-waiting'), slot);
    assert.equal(slot.children[0], pillMe);
    assert.equal(slot.children[2], pillAgent);
    assert.equal(pillAgent!.querySelector('.swarm-agent-ref'), agentLink);

    // Click isolation on @agent, @human, and clear button.
    agentLink.click();
    slot.children[1]!.querySelector('.swarm-agent-ref')!.click();
    pillMe!.querySelector('.swarm-wait-clear')!.click();
    assert.deepEqual(opened, ['agent:lead-f-2db5ef', 'human:bob']);
    assert.equal(cleared.length, 1);
    assert.equal(rowClicks, 0);

    // Clearing removes the slot cleanly.
    assert.equal(waiting.syncMountedWaiting(host as never, map2, new Map(), () => {}, linkOpts), true);
    assert.equal(art.querySelector(':scope > .swarm-entry-waiting'), null);

    // Idempotent in-flight clear dedup, multi-source grouping, 404 handling, and failure rollback.
    const calls: Array<{ nodeId: string; remove: readonly string[] }> = [];
    let release!: () => void;
    const gate = new Promise<void>((r) => { release = r; });
    let failTask = false;
    const store = waiting.createWaitingStore({
      api: {
        async listActive() { return { asOfSeq: 1, items: [] }; },
        async clearNode({ nodeId, remove }) {
          calls.push({ nodeId, remove });
          await gate;
          if (nodeId === 'task-1' && failTask) throw new Error('boom');
          if (nodeId === 'gone') return { nodeId, version: 0, changed: false, waitingOn: [], notFound: true };
          return { nodeId, version: 2, changed: true, waitingOn: [] };
        },
      },
    });
    store.applySnapshot({
      asOfSeq: 1,
      items: [
        { nodeId: 'm-1', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alice'), wt('human', 'owner')] },
        { nodeId: 'task-1', version: 1, kind: 'task', linkedMessageIds: ['m-1'], waitingOn: [wt('human', 'alice')] },
        { nodeId: 'gone', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alice')] },
      ],
    });
    const sources = [
      { nodeId: 'm-1', waitTarget: 'human:alice' },
      { nodeId: 'm-1', waitTarget: 'human:owner' },
      { nodeId: 'task-1', waitTarget: 'human:alice' },
      { nodeId: 'gone', waitTarget: 'human:alice' },
    ];
    failTask = true;
    const p1 = store.clearSources(sources);
    const p2 = store.clearSources(sources);
    assert.equal(calls.length, 3, 'concurrent double-clear deduplicates per node');
    assert.equal(store.state.peek().pendingClears.size, 4, 'optimistically hidden while in flight');
    release();
    assert.equal(await p1, false);
    assert.equal(await p2, false);
    assert.equal(store.state.peek().pendingClears.size, 0);
    // m-1 and gone stayed cleared; failed task-1 rolled back and remains visible.
    const after = waiting.projectWaiting({
      messagesById: new Map([['m-1', { id: 'm-1', rootId: 'm-1', about: [] }]]),
      storeState: store.state.peek(),
      selfId: 'alice',
    });
    assert.deepEqual(after.byThread.get('m-1')![0]!.sources, [{ nodeId: 'task-1', waitTarget: 'human:alice' }]);
    assert.equal(after.byThread.has('gone'), false);

    // Retry succeeds; stale snapshot at version 1 cannot resurrect cleared version 2.
    failTask = false;
    assert.equal(await store.clearSources([{ nodeId: 'task-1', waitTarget: 'human:alice' }]), true);
    store.applySnapshot({
      asOfSeq: 2,
      items: [{ nodeId: 'task-1', version: 1, kind: 'task', linkedMessageIds: ['m-1'], waitingOn: [wt('human', 'alice')] }],
    });
    const afterStale = waiting.projectWaiting({
      messagesById: new Map([['m-1', { id: 'm-1', rootId: 'm-1', about: [] }]]),
      storeState: store.state.peek(),
      selfId: 'alice',
    });
    assert.equal(afterStale.byThread.size, 0);

    // Stale clear response (v2) cannot clobber a newer snapshot (v3); orphan reply still uses threadId hint.
    let releaseSlow!: () => void;
    const slowGate = new Promise<void>((r) => { releaseSlow = r; });
    store.configure({
      api: {
        async listActive() { return { asOfSeq: 3, items: [] }; },
        async clearNode({ nodeId }) { await slowGate; return { nodeId, version: 2, changed: true, waitingOn: [] }; },
      },
    });
    store.applySnapshot({
      asOfSeq: 3,
      items: [{ nodeId: 'r-orphan', version: 1, kind: 'message', threadId: 'm-1', linkedMessageIds: [], waitingOn: [wt('human', 'alice')] }],
    });
    const slowClear = store.clearSources([{ nodeId: 'r-orphan', waitTarget: 'human:alice' }]);
    store.applySnapshot({
      asOfSeq: 4,
      items: [{ nodeId: 'r-orphan', version: 3, kind: 'message', threadId: 'm-1', linkedMessageIds: [], waitingOn: [wt('human', 'alice')] }],
    });
    releaseSlow();
    assert.equal(await slowClear, true);
    const afterNewer = waiting.projectWaiting({
      messagesById: new Map([
        ['m-1', { id: 'm-1', rootId: 'm-1', about: [] }],
        ['r-orphan', { id: 'r-orphan', rootId: 'r-orphan', about: [] }],
      ]),
      storeState: store.state.peek(),
      selfId: 'alice',
    });
    assert.deepEqual(afterNewer.byThread.get('m-1')!.map((w) => w.key), ['me']);
    assert.equal(afterNewer.byThread.has('r-orphan'), false);

    // HTTP client retries 409 once and maps 404 to notFound.
    let attempt = 0;
    const httpApi = waiting.createHttpWaitingApi({
      fetchFn: (async (url: string) => {
        if (url.includes('missing')) return new Response('{}', { status: 404 });
        attempt += 1;
        if (attempt === 1) return new Response('{}', { status: 409 });
        return new Response(JSON.stringify({ ok: true, version: 3, changed: false, waiting_on: [] }), { status: 200 });
      }) as typeof fetch,
    });
    const retried = await httpApi.clearNode({ nodeId: 'm-1', remove: ['human:alice'], storeId: 'team-a' });
    assert.equal(attempt, 2);
    assert.equal(retried.version, 3);
    assert.equal((await httpApi.clearNode({ nodeId: 'missing', remove: ['human:alice'] })).notFound, true);
  });

  it('surfaces pm-shepherded goal + child reply waits on origin_thread_id and clears immediately on wait.resolved SSE', () => {
    const root = mkNode('msg-root', ['message'], {
      author: 'human:alice', body: 'Ship server and app', seq: 1, created_at: 1_000,
    }, 1);
    const pmAsk = mkNode('msg-ask', ['message'], {
      author: 'agent:pm-goal-3', body: 'Switch defaults now?', thread_id: 'msg-root', seq: 2, created_at: 2_000,
    }, 2);
    const goal = mkNode('goal-3', ['goal', 'status:waiting_on_human'], {
      title: 'Ship server and app', status: 'waiting_on_human', owner: 'agent:pm-goal-3', origin_thread_id: 'msg-root',
    }, 2);
    const graph = graphMod.projectStoreGraph([root, pmAsk], [], { selfId: 'alice' });

    const store = waiting.createWaitingStore();
    store.applySnapshot({
      asOfSeq: 10,
      items: [
        { nodeId: 'msg-ask', version: 1, kind: 'message', threadId: 'msg-root', linkedMessageIds: [], waitingOn: [wt('human', 'owner', 2_000)] },
        { nodeId: 'goal-3', version: 2, kind: 'goal', linkedMessageIds: ['msg-root'], waitingOn: [wt('human', 'owner', 2_000), wt('external', 'ci', 1_500)] },
      ],
    });

    const before = waiting.projectWaiting({
      messagesById: graph.messagesById,
      workNodes: [goal],
      storeState: store.state.peek(),
      selfId: 'alice',
    });
    assert.equal(waiting.hasViewerWait(before.byThread.get('msg-root')), true);
    assert.equal(waiting.hasViewerWait(before.byMessage.get('msg-ask')), true);
    assert.equal(waiting.matchesWaitingToken(before.byThread.get('msg-root'), 'waiting:me', 'alice'), true);
    assert.equal(waiting.formatWaitingLabel(before.byThread.get('msg-root')![0]!), 'Waiting on you');
    assert.deepEqual(
      before.byThread.get('msg-root')![0]!.sources.map((s) => s.nodeId),
      ['goal-3', 'msg-ask'],
    );

    // Paired `wait.resolved` SSE events clear the viewer wait immediately while keeping external:ci.
    assert.equal(store.ingestEvent({
      kind: 'wait.resolved', seq: 11, target: 'msg-ask',
      payload: { node_id: 'msg-ask', wait_target: 'human:owner', target_kind: 'human', reason: 'replied' },
    }), true);
    assert.equal(store.ingestEvent({
      kind: 'wait.resolved', seq: 12, target: 'goal-3',
      payload: { node_id: 'goal-3', wait_target: 'human:owner', target_kind: 'human', reason: 'replied' },
    }), true);

    const after = waiting.projectWaiting({
      messagesById: graph.messagesById,
      workNodes: [goal],
      storeState: store.state.peek(),
      selfId: 'alice',
    });
    assert.equal(waiting.hasViewerWait(after.byThread.get('msg-root')), false);
    assert.equal(after.byMessage.has('msg-ask'), false);
    assert.deepEqual(after.byThread.get('msg-root')!.map((w) => w.key), ['external:ci']);
  });
});
