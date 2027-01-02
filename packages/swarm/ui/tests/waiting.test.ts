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

import type { EdgeRecord, NodeRecord, SyncStatus } from '../../../../clients/web/core/state.ts';
import type { ActiveWaitsSnapshot, RolledWait, WaitTargetView, WaitingApiClient } from '../waiting.ts';

// Verify bare-Node import of waiting.ts with zero DOM globals.
assert.equal(typeof globalThis.HTMLElement, 'undefined');
const waiting = await import('../waiting.ts');
assert.equal(typeof waiting.projectWaiting, 'function');

Object.assign(globalThis, { HTMLElement: class {} });

const [reactive, graphMod, agentSync, histMod, provMod, busMod] = await Promise.all([
  import('../../../../clients/web/core/reactive.ts'),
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

    // Viewer matching: human:<selfId>, generic human:owner, and role:human match; other principals do not.
    assert.equal(waiting.isWaitingOnViewer(wt('human', 'alice'), 'alice'), true);
    assert.equal(waiting.isWaitingOnViewer(wt('human', 'owner'), 'alice'), true);
    assert.equal(waiting.isWaitingOnViewer(wt('role', 'human'), 'alice'), true);
    assert.equal(waiting.isWaitingOnViewer(wt('role', 'human'), 'user'), true);
    assert.equal(waiting.isWaitingOnViewer(wt('role', 'lead'), 'alice'), false);
    assert.equal(waiting.isWaitingOnViewer(wt('role', 'eng/reviewer'), 'alice'), false);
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
      'Nothing needs you in this channel.',
    );
    assert.equal(
      agentSync.describeEmptyChatFilter('waiting:me', { unread: false, mentions: false, working: false, waiting: false }),
      'Nothing needs you in this channel.',
    );
    assert.equal(
      agentSync.describeEmptyChatFilter('deploy', { unread: false, mentions: false, working: false, waiting: true }),
      'No messages needing you matched "deploy".',
    );
    assert.equal(
      agentSync.describeEmptyChatFilter('', { unread: true, mentions: false, working: true, waiting: true }),
      'No unread, working, or needs-you messages in this channel.',
    );
    assert.deepEqual(
      agentSync.buildChatFilterShortcuts(
        { unread: false, mentions: false, working: false, waiting: true },
        { unread: 1, mentions: 0, working: 0, waiting: 2 },
      ),
      [
        { id: 'waiting', label: 'Needs you', icon: 'hourglass', active: true, count: 2 },
        { id: 'mentions', label: 'Mentions', icon: 'at-sign', active: false },
        { id: 'unread', label: 'Unread', icon: 'mail', active: false, count: 1 },
        { id: 'working', label: 'Working', icon: 'bot', active: false },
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
    const scopedListeners = new Set<{ filter: Record<string, unknown>; fn: (ev: { kind: 'delta'; storeId: string; ops: readonly unknown[] }) => void }>();
    const ctx = {
      signal: ac.signal,
      owner: undefined,
      subscribeScopedDelta: (f: Record<string, unknown>, fn: (ev: { kind: 'delta'; storeId: string; ops: readonly unknown[] }) => void) => {
        const entry = { filter: f, fn };
        scopedListeners.add(entry);
        return () => { scopedListeners.delete(entry); };
      },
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
    for (const { filter, fn } of scopedListeners) {
      assert.equal(Array.isArray(filter['excludePrefixes']) && (filter['excludePrefixes'] as string[]).includes('agent:'), false, 'agent:* wait tag transitions must not be excluded');
      assert.equal(Array.isArray(filter['tags']) && (filter['tags'] as string[]).includes('waiting:'), true, 'waiting: namespace prefix required');
      fn({
        kind: 'delta',
        storeId: 'default',
        ops: [{ kind: 'put_node', node: { id: 'm2', tags: ['message', 'waiting:owner'], owner: 'human:a', body: {}, version: 2, updated_at: 2_000 } }],
      });
    }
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

    // Stale snapshot (seq 2) cannot resurrect m1; raw lastSeq tick alone must NOT trigger a global
    // refetch (task-6772), while a scoped waiting delta refreshes cleanly to seq-4 empty snapshot.
    assert.equal(wStore.applySnapshot(serverSnap), false);
    serverSnap = { asOfSeq: 4, items: [] };
    syncSig.value = mkSync({ lastSeq: 4 });
    await sleep(35);
    assert.deepEqual(model.value.filtered.map((m) => m.id), ['m2']);
    for (const { fn } of scopedListeners) {
      fn({ kind: 'delta', storeId: 'default', ops: [{ kind: 'emit_event', eventKind: 'wait.resolved', target: 'm2' }] });
    }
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
    assert.equal(pillMe!.dataset['bucket'], undefined, 'waiting pill must not carry rotated-diamond bucket');
    assert.equal(pillMe!.querySelector('.swarm-prov-dot'), null, 'waiting pill drops rotated-diamond dot');
    assert.equal(pillMe!.querySelector('.swarm-wait-icon')!.getAttribute('name'), 'hourglass');
    assert.equal(pillAgent!.querySelector('.swarm-wait-icon')!.getAttribute('name'), 'hourglass');
    assert.equal(pillMe!.querySelector('.swarm-wait-label')!.allText(), 'Needs you');
    assert.equal(pillMe!.querySelector('.swarm-wait-clear')!.getAttribute('aria-label'), 'Clear needs you');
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
    const conflictApi = waiting.createHttpWaitingApi({
      fetchFn: (async () => new Response('{}', { status: 409 })) as typeof fetch,
    });
    await assert.rejects(
      () => conflictApi.clearNode({ nodeId: 'm-1', remove: ['human:alice'] }),
      (e: unknown) => (e as { status?: number }).status === 409,
    );

    // task-7478: 409 with linked decision_id does NOT retry and surfaces decisionId + imp:open-decision.
    let linkedCalls = 0;
    const linkedApi = waiting.createHttpWaitingApi({
      fetchFn: (async () => {
        linkedCalls += 1;
        return new Response(JSON.stringify({ error: 'linked open decision', decision_id: 'inb-99' }), { status: 409 });
      }) as typeof fetch,
    });
    await assert.rejects(
      () => linkedApi.clearNode({ nodeId: 'm-linked', remove: ['human:alice'] }),
      (e: unknown) => (e as { status?: number; decisionId?: string }).status === 409
        && (e as { decisionId?: string }).decisionId === 'inb-99',
    );
    assert.equal(linkedCalls, 1, 'linked-decision 409 must not blindly retry');
    const openedDecisions: Array<Record<string, unknown>> = [];
    const fakeDoc = new EventTarget();
    fakeDoc.addEventListener('imp:open-decision', (ev: Event) => {
      openedDecisions.push((ev as CustomEvent<Record<string, unknown>>).detail);
    });
    const linkedStore = waiting.createWaitingStore({ api: linkedApi });
    const linkedCleared = await linkedStore.clearSources(
      [{ nodeId: 'm-linked', waitTarget: 'human:alice' }],
      { doc: fakeDoc as unknown as Document },
    );
    assert.equal(linkedCleared, false);
    assert.deepEqual(openedDecisions, [{ decisionId: 'inb-99', nodeId: 'm-linked' }]);

    // Persistent 409 rolls back pendingClears and schedules a fresh listActive re-sync.
    let resyncs = 0;
    let release409!: () => void;
    const gate409 = new Promise<void>((r) => { release409 = r; });
    store.configure({
      minIntervalMs: 0,
      api: {
        async listActive() {
          resyncs += 1;
          return { asOfSeq: 5, items: [{ nodeId: 'r-orphan', version: 5, kind: 'message', threadId: 'm-1', linkedMessageIds: [], waitingOn: [wt('human', 'alice')] }] };
        },
        async clearNode() {
          await gate409;
          throw Object.assign(new Error('conflict'), { status: 409 });
        },
      },
    });
    const p409 = store.clearSources([{ nodeId: 'r-orphan', waitTarget: 'human:alice' }], { storeId: 'team-a' });
    assert.equal(store.state.peek().pendingClears.size, 1, 'hidden at 0ms before 409');
    release409();
    assert.equal(await p409, false);
    assert.equal(store.state.peek().pendingClears.size, 0, 'rolled back on 409');
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(resyncs, 1, '409 schedules authoritative re-sync');
    assert.equal(store.state.peek().byNode.get('r-orphan')?.version, 5);
    store.reset();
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
    assert.equal(waiting.formatWaitingLabel(before.byThread.get('msg-root')![0]!), 'Needs you');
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

  it('uses shared subscribeStoreDelta with zero polling and zero heartbeat refetches (incl. waiting: agent tags)', async () => {
    let waitingFetches = 0;
    let serverSnap: ActiveWaitsSnapshot = {
      asOfSeq: 1,
      items: [{
        nodeId: 'task-wait-1',
        version: 1,
        kind: 'task',
        linkedMessageIds: [],
        waitingOn: [wt('human', 'owner', 1_000)],
      }],
    };
    const api: WaitingApiClient = {
      async listActive() { waitingFetches += 1; return serverSnap; },
      async clearNode({ nodeId }) { return { nodeId, version: 2, changed: true, waitingOn: [] }; },
    };

    type SubFn = Parameters<ReturnType<typeof waiting.acquireWaitingStore>['attachStoreDelta']>[0];
    type DeltaEv = Parameters<Parameters<SubFn>[0]>[0];
    const listeners = new Set<(ev: DeltaEv) => void>();
    const subscribeStoreDelta: SubFn = (fn, sig) => {
      listeners.add(fn);
      const off = () => { listeners.delete(fn); };
      sig?.addEventListener('abort', off, { once: true });
      return off;
    };
    const emit = (ev: Record<string, unknown>) => {
      for (const fn of [...listeners]) fn(ev as unknown as DeltaEv);
    };

    const ac = new AbortController();
    const doc = new FakeDoc();
    const syncSig = signal({ phase: 'live' as const, storeId: 'default', lastSeq: 1 });
    const emptyQuery = signal({ items: [] as NodeRecord[] });
    const bus = busMod.acquireSwarmBus(doc as unknown as Document, ac.signal);
    const store = waiting.acquireWaitingStore(bus);
    store.configure({ api, fastDebounceMs: 5, seqDebounceMs: 10, minIntervalMs: 10 });
    store.attachStoreDelta(subscribeStoreDelta, ac.signal);
    type WatchCtx = Parameters<typeof store.watch>[0]['ctx'];
    store.watch({
      doc: doc as unknown as Document,
      ctx: { signal: ac.signal, owner: undefined, state: { sync: syncSig } } as unknown as WatchCtx,
      nodeQueries: [emptyQuery],
    });
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(waitingFetches, 1, 'exactly 1 initial /api/waiting fetch (no poll timer)');
    assert.equal(store.state.peek().byNode.has('task-wait-1'), true);

    // 20 irrelevant deltas + advancing sync.lastSeq -> 0 refetches.
    for (let i = 0; i < 20; i++) {
      syncSig.value = { phase: 'live', storeId: 'default', lastSeq: 10 + i };
      emit({
        kind: 'delta',
        lastSeq: 10 + i,
        ops: [
          {
            kind: 'put_node',
            node: { id: `agent:w${i % 4}`, tags: ['actor', 'agent'], body: { heartbeat_ms: 1000 + i }, version: i + 1, created_at: 1, updated_at: i, deleted: false },
          },
          {
            kind: 'put_node',
            node: { id: `msg-${i}`, tags: ['message', 'channel:general'], body: { text: 'hi' }, version: 1, created_at: 1, updated_at: i, deleted: false },
          },
          {
            kind: 'put_edge',
            edge: { src: `task-other-${i}`, dst: 'task-other-root', kind: 'blocks', created_at: i },
          },
          { kind: 'emit_event', eventKind: 'usage.recorded', target: 'agent:w1' },
          { kind: 'table_put', table: 'quota_snapshots', pk: `q-${i}`, row: { id: `q-${i}` } },
        ],
      });
    }
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(waitingFetches, 1, 'irrelevant heartbeats/messages must trigger zero /api/waiting refetches');

    // `wait.resolved` triggers one coalesced confirmation fetch and clears the wait.
    serverSnap = { asOfSeq: 50, items: [] };
    emit({
      kind: 'delta',
      lastSeq: 50,
      ops: [{
        kind: 'emit_event',
        eventKind: 'wait.resolved',
        target: 'node:task-wait-1',
        payload: { node_id: 'task-wait-1', version: 2, waiting_on: [], removed: ['human:owner'], reason: 'done' },
      }],
    });
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(waitingFetches, 2, 'single coalesced /api/waiting confirmation after wait.resolved');
    assert.equal(store.state.peek().byNode.has('task-wait-1'), false);

    // Canonical `waiting:*` and `attention:*` tags (not `waiting_on:`) trigger refreshes.
    serverSnap = {
      asOfSeq: 51,
      items: [{
        nodeId: 'msg-ask-2',
        version: 1,
        kind: 'message',
        linkedMessageIds: [],
        waitingOn: [wt('human', 'owner', 2_000)],
      }],
    };
    emit({
      kind: 'delta',
      lastSeq: 51,
      ops: [{
        kind: 'put_node',
        node: { id: 'msg-ask-2', tags: ['message', 'waiting:human:owner'], body: {}, version: 1, created_at: 2, updated_at: 2, deleted: false },
      }],
    });
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(waitingFetches, 3);
    assert.equal(store.state.peek().byNode.has('msg-ask-2'), true);

    emit({
      kind: 'delta',
      lastSeq: 52,
      ops: [{
        kind: 'set_tags',
        id: 'msg-attn-1',
        tags: ['message', 'attention:blocked'],
        version: 2,
        updated_at: 3,
      }],
    });
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(waitingFetches, 4, 'attention:* tag triggers /api/waiting refresh');

    // `agent:*` carrying `waiting:*` triggers once on first sight/change, not on repeated heartbeats.
    emit({
      kind: 'delta',
      lastSeq: 53,
      ops: [{
        kind: 'put_node',
        node: { id: 'agent:w-wait', tags: ['actor', 'agent', 'waiting:agent:pm-1'], body: { heartbeat_ms: 1 }, version: 1, created_at: 1, updated_at: 1, deleted: false },
      }],
    });
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(waitingFetches, 5);
    for (let i = 2; i <= 10; i++) {
      emit({
        kind: 'delta',
        lastSeq: 53 + i,
        ops: [{
          kind: 'put_node',
          node: { id: 'agent:w-wait', tags: ['actor', 'agent', 'waiting:agent:pm-1'], body: { heartbeat_ms: i }, version: i, created_at: 1, updated_at: i, deleted: false },
        }],
      });
    }
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(waitingFetches, 5, 'unchanged waiting:* tags on agent:* heartbeat must not refetch');

    emit({ kind: 'resync', reason: 'reconnect' });
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(waitingFetches, 6, 'resync revalidates /api/waiting once');

    ac.abort();
    assert.equal(listeners.size, 0, 'abort cleans up subscribeStoreDelta listener');
  });

  it('task-342: seeds frame-0 peekPage SWR, coalesces concurrent /api/waiting GETs with abort safety, honors ETag/304, and wipes on 401/auth/store switch/unmount', async () => {
    const { createImpClient } = await import('../../../../clients/web/core/host/client.ts');
    const pages = new Map<string, { payload: unknown; stale?: boolean; asOfSeq?: number }>();
    const partition = { instanceId: 'inst-w', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:inst-w:ph-alice:default' };
    let authWipes = 0;
    const cache = {
      partition,
      peekPage: <T,>(k: string, o?: { instanceId?: string; principalHash?: string; storeId?: string }) => {
        if ((o?.instanceId && o.instanceId !== partition.instanceId)
          || (o?.principalHash && o.principalHash !== partition.principalHash)
          || (o?.storeId && o.storeId !== partition.storeId)) return null;
        return (pages.get(k) as { payload: T; stale?: boolean; asOfSeq?: number } | undefined) ?? null;
      },
      getPage: async <T,>(k: string) => (pages.get(k) as { payload: T; stale?: boolean; asOfSeq?: number } | undefined) ?? null,
      putPage: async (inp: { key: string; payload: unknown; asOfSeq?: number }) => {
        pages.set(inp.key, { payload: inp.payload, ...(inp.asOfSeq !== undefined ? { asOfSeq: inp.asOfSeq } : {}) });
        return true;
      },
      acquireBlobUrl: async () => { throw Object.assign(new Error('offline'), { code: 'E_OFFLINE_UNCACHED' }); },
      clearMemory: () => { pages.clear(); },
      handleAuthRequired: async () => { authWipes += 1; pages.clear(); },
    };

    // 1. Concurrent listActive across two API wrappers sharing one ImpClient fires 1 GET; aborting caller 1 keeps caller 2 alive.
    let getCount = 0;
    let upstreamAborted = false;
    let releaseFirst!: () => void;
    const firstGate = new Promise<void>((r) => { releaseFirst = r; });
    const seenInm: Array<string | null> = [];
    let mode: 'ok' | '304' | '401' = 'ok';
    const wire = {
      as_of_seq: 7,
      items: [{ node_id: 'm-1', version: 1, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'alice', 500)] }],
    };
    const client = createImpClient({
      fetch: (async (_url, init) => {
        getCount += 1;
        const h = new Headers(init?.headers);
        seenInm.push(h.get('if-none-match'));
        init?.signal?.addEventListener('abort', () => { upstreamAborted = true; }, { once: true });
        if (getCount === 1) await firstGate;
        if (mode === '401') return new Response('unauthorized', { status: 401 });
        if (mode === '304' && h.get('if-none-match') === 'W/"w-7"') {
          return new Response(null, { status: 304, headers: { etag: 'W/"w-7"' } });
        }
        return new Response(JSON.stringify(wire), { status: 200, headers: { etag: 'W/"w-7"', 'content-type': 'application/json' } });
      }) as typeof fetch,
    });
    const apiA = waiting.createHttpWaitingApi({ client, cache });
    const apiB = waiting.createHttpWaitingApi({ client, cache });
    const ac1 = new AbortController();
    const ac2 = new AbortController();
    const p1 = apiA.listActive({ signal: ac1.signal });
    const p2 = apiB.listActive({ signal: ac2.signal });
    ac1.abort();
    await assert.rejects(p1, (e: Error) => e.name === 'AbortError');
    assert.equal(upstreamAborted, false, 'aborting one caller must not abort shared sibling GET');
    releaseFirst();
    const snap = await p2;
    assert.equal(getCount, 1, 'concurrent /api/waiting GETs must coalesce to 1');
    assert.equal(snap?.asOfSeq, 7);
    assert.equal(apiA.peekActive?.('default')?.asOfSeq, 7);
    assert.equal(apiA.peekActive?.('other-store'), null, 'cross-store peek must fail closed');

    // 2. Frame-0 peekPage seeding + two simultaneous watchers fire exactly 1 background ETag/304 GET (no rerun storm).
    mode = '304';
    const store = waiting.createWaitingStore({ api: apiA, fastDebounceMs: 5, seqDebounceMs: 10 });
    const doc = new FakeDoc();
    const syncSig = signal(mkSync({ storeId: 'default', phase: 'live', lastSeq: 7 }));
    const emptyQ = signal({ items: [] as NodeRecord[] });
    const wAc1 = new AbortController();
    const wAc2 = new AbortController();
    store.watch({ doc: doc as unknown as Document, ctx: { state: { sync: syncSig }, signal: wAc1.signal } as never, nodeQueries: [emptyQ] });
    assert.equal(store.state.peek().snapshotLoaded, true, 'frame-0 sync peekPage seeds waiting snapshot');
    assert.equal(store.state.peek().byNode.has('m-1'), true);
    store.watch({ doc: doc as unknown as Document, ctx: { state: { sync: syncSig }, signal: wAc2.signal } as never, nodeQueries: [emptyQ] });
    const beforeReval = getCount;
    await Promise.all([store.refresh('default'), store.refresh('default')]);
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(getCount - beforeReval, 1, 'dual watchers + concurrent refresh coalesce to 1 GET without duplicate rerun');
    assert.equal(seenInm.at(-1), 'W/"w-7"', 'revalidation sends If-None-Match');
    assert.equal(store.state.peek().byNode.has('m-1'), true, '304 preserves cached waiting snapshot');

    // 3. authRequired and store switch wipe synchronously; unmount of last watcher clears store state.
    syncSig.value = mkSync({ storeId: 'other-store', phase: 'live', lastSeq: 7 });
    assert.equal(store.state.peek().snapshotLoaded, false, 'store switch clears waiting state synchronously');
    syncSig.value = mkSync({ storeId: 'default', phase: 'live', lastSeq: 7 });
    assert.equal(store.state.peek().byNode.has('m-1'), true);
    syncSig.value = mkSync({ storeId: 'default', phase: 'live', lastSeq: 7, authRequired: true });
    assert.equal(store.state.peek().snapshotLoaded, false, 'authRequired wipes waiting state synchronously');
    syncSig.value = mkSync({ storeId: 'default', phase: 'live', lastSeq: 7, authRequired: false });
    assert.equal(store.state.peek().byNode.has('m-1'), true);

    // 4. HTTP 401 wipes both store state and host cache synchronously.
    mode = '401';
    assert.equal(await store.refresh('default'), false);
    assert.equal(store.state.peek().snapshotLoaded, false);
    assert.equal(pages.size, 0);
    assert.equal(authWipes, 1);

    // 5. Last watcher unmount wipes in-memory state.
    store.applySnapshot({ asOfSeq: 9, items: [{ nodeId: 'm-9', version: 1, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'alice')] }] });
    wAc1.abort();
    assert.equal(store.state.peek().snapshotLoaded, true);
    wAc2.abort();
    assert.equal(store.state.peek().snapshotLoaded, false);
  });

  it('first storeEpoch undefined -> 1 reset clears bus optimistic state & swarm cache scope guard; agent:* waiting transitions fire (P1-1/P1-5)', async () => {
    const muteMod = await import('../channel_mute.ts');
    const waitingMod = await import('../waiting.ts');

    // 1. `createOptimisticSlotStore.checkReset` on unwrapped `SyncStatus` (`storeEpoch: undefined -> 1`).
    const rawSync = signal<{ storeId: string; phase: 'live'; lastSeq: number; pendingCount: number; conflictCount: number; unknownCount: number; storeEpoch?: number }>({
      storeId: 'default', phase: 'live', lastSeq: 10, pendingCount: 0, conflictCount: 0, unknownCount: 0,
    });
    const ac = new AbortController();
    const opt = busMod.createOptimisticSlotStore<string>({ sync: rawSync } as never);
    opt.set('k1', 'pending-v1');
    assert.equal(opt.values.peek().get('k1'), 'pending-v1');
    opt.checkReset({ ...rawSync.peek(), lastSeq: 11 }, ac.signal);
    await Promise.resolve();
    assert.equal(opt.values.peek().get('k1'), 'pending-v1', 'normal seq advance keeps optimistic entry');
    opt.checkReset({ ...rawSync.peek(), lastSeq: 2, storeEpoch: 1 }, ac.signal);
    await Promise.resolve();
    assert.equal(opt.values.peek().size, 0, 'first undefined -> 1 storeEpoch reset must clear optimistic map');

    // 2. `watchSwarmCacheScope` (`channel_mute.ts`) on unwrapped `SyncStatus` (`storeEpoch: undefined -> 1`).
    const reasons: string[] = [];
    const scopeSync = signal<{ storeId: string; phase: 'live'; storeEpoch?: number }>({ storeId: 'default', phase: 'live' });
    muteMod.watchSwarmCacheScope({
      sync: scopeSync as never,
      signal: ac.signal,
      getStoreId: () => 'default',
      onWipe: (r) => reasons.push(r),
      onLive: () => {},
    });
    assert.deepEqual(reasons, []);
    scopeSync.value = { storeId: 'default', phase: 'live', storeEpoch: 1 };
    assert.deepEqual(reasons, ['reset'], 'first undefined -> 1 storeEpoch must trigger reset wipe');

    // 3. `isWaitingRelevantDelta` detects cold `agent:w1` waiting removal via `set_tags.delta` and `delete_node.tags`,
    //    while ignoring plain `agent:w1` heartbeats.
    const waitAgents = new Map<string, string>();
    assert.equal(waitingMod.isWaitingRelevantDelta({
      kind: 'delta', ops: [{ kind: 'put_node', node: { id: 'agent:w1', tags: ['actor', 'agent'], owner: 'agent:w1', body: {}, version: 1, updated_at: 1 } }],
    }, new Set(), waitAgents), false);
    assert.equal(waitingMod.isWaitingRelevantDelta({
      kind: 'delta', ops: [{ kind: 'set_tags', id: 'agent:w1', tags: ['actor', 'agent'], delta: ['waiting:human'], version: 2, updated_at: 2 }],
    }, new Set(), waitAgents), true, 'cold set_tags removing waiting:human fires via delta');
    assert.equal(waitingMod.isWaitingRelevantDelta({
      kind: 'delta', ops: [{ kind: 'delete_node', id: 'card-5', tags: ['task', 'waiting:alice'], version: 3 }],
    }, new Set(), waitAgents), true, 'cold delete_node carrying waiting:* fires via inline tags');
    ac.abort();
  });

  it('task-386: Waiting on me chip counts distinct viewer/channel waits, toggles at 0ms, preserves DOM, and wipes cleanly without duplicate /api/waiting GETs', async () => {
    const { createImpClient } = await import('../../../../clients/web/core/host/client.ts');
    const ac = new AbortController();
    const doc = new FakeDoc();
    const boxListeners = new Map<string, Array<(ev: Record<string, unknown>) => void>>();
    const box = {
      id: '', className: '', size: 'sm', placeholder: '', value: '', open: false, hidden: true, observed: false,
      shortcuts: [] as Array<{ id: string; label: string; active: boolean; count?: number }>,
      get activeShortcuts() { return this.shortcuts.filter((s) => s.active).map((s) => s.id); },
      get active() { return this.value.trim().length > 0 || this.activeShortcuts.length > 0; },
      inputElement: {},
      setAttribute: () => {},
      addEventListener: (t: string, fn: (ev: Record<string, unknown>) => void) => {
        boxListeners.set(t, [...(boxListeners.get(t) ?? []), fn]);
      },
      toggleShortcut(id: string, force?: boolean) {
        const cur = this.shortcuts.find((s) => s.id === id);
        if (!cur) return false;
        const next = force ?? !cur.active;
        if (next === cur.active) return next;
        this.shortcuts = this.shortcuts.map((s) => (s.id === id ? { ...s, active: next } : s));
        const activeShortcuts = this.activeShortcuts;
        for (const fn of boxListeners.get('imp-toggle') ?? []) {
          fn({ detail: { id, active: next, activeShortcuts, hasActive: this.active }, preventDefault: () => {} });
        }
        return next;
      },
      close: () => { box.open = false; box.hidden = true; return true; },
      focus: () => {},
    };
    const origCreate = doc.createElement.bind(doc);
    doc.createElement = (tag: string) => (tag === 'imp-filter-box' ? (box as unknown as FakeEl) : origCreate(tag));

    const wrap = { dataset: {} as Record<string, string>, closest: () => ({}), dispatchEvent: () => true };
    const bar = { hidden: true };
    const mRoot = mkNode('m-root', ['message', 'channel:main'], { author: 'agent:lead', text: 'root ask', channel: 'main', seq: 1, created_at: 1_000 }, 1);
    const mRep = mkNode('m-rep', ['message', 'channel:main'], { author: 'agent:lead', text: 'reply parent', channel: 'main', seq: 2, created_at: 2_000 }, 2);
    const rRep = mkNode('r-rep', ['message', 'channel:main'], { author: 'agent:worker', text: 'reply ask', channel: 'main', reply_to: 'm-rep', seq: 3, created_at: 3_000 }, 3);
    const mTask = mkNode('m-task', ['message', 'channel:main'], { author: 'agent:lead', text: 'task origin', channel: 'main', seq: 4, created_at: 4_000 }, 4);
    const mGoal = mkNode('m-goal', ['message', 'channel:main'], { author: 'agent:lead', text: 'goal origin', channel: 'main', seq: 5, created_at: 5_000 }, 5);
    const mOther = mkNode('m-other', ['message', 'channel:main'], { author: 'agent:lead', text: 'other principals', channel: 'main', seq: 6, created_at: 6_000 }, 6);
    const mDone = mkNode('m-done', ['message', 'channel:main'], { author: 'agent:lead', text: 'done task', channel: 'main', seq: 7, created_at: 7_000 }, 7);
    const mOps = mkNode('m-ops', ['message', 'channel:ops'], { author: 'agent:lead', text: 'ops ask', channel: 'ops', seq: 8, created_at: 8_000 }, 8);

    const msgQuery = signal({ items: [mRoot, mRep, rRep, mTask, mGoal, mOther, mDone, mOps], completeness: 'complete', hasMore: false, nextCursor: null });
    const taskQuery = signal({
      items: [
        mkNode('t-1', ['task', 'status:in_progress'], { status: 'in_progress', origin_message_id: 'm-task' }, 4),
        mkNode('t-done', ['task', 'status:done'], { status: 'done', origin_message_id: 'm-done' }, 7),
      ],
      completeness: 'complete', hasMore: false, nextCursor: null,
    });
    const goalQuery = signal({
      items: [mkNode('g-1', ['goal', 'status:active'], { status: 'active', origin_message_id: 'm-goal' }, 5)],
      completeness: 'complete', hasMore: false, nextCursor: null,
    });
    const pages = new Map<string, { payload: unknown; asOfSeq?: number }>();
    const partition = { instanceId: 'inst-386', principalHash: 'ph-alice', storeId: 'default', dbName: 'imp-ui-v2:inst-386:ph-alice:default' };
    const cache = {
      partition,
      peekPage: <T,>(k: string, o?: { storeId?: string }) => (
        o?.storeId && o.storeId !== partition.storeId ? null : ((pages.get(k) as { payload: T; asOfSeq?: number } | undefined) ?? null)
      ),
      getPage: async <T,>(k: string) => (pages.get(k) as { payload: T; asOfSeq?: number } | undefined) ?? null,
      putPage: async (inp: { key: string; payload: unknown; asOfSeq?: number }) => {
        pages.set(inp.key, { payload: inp.payload, ...(inp.asOfSeq !== undefined ? { asOfSeq: inp.asOfSeq } : {}) });
        return true;
      },
      acquireBlobUrl: async () => { throw new Error('offline'); },
      clearMemory: () => { pages.clear(); },
      handleAuthRequired: async () => { pages.clear(); },
    };
    const wire = {
      as_of_seq: 10,
      items: [
        // Duplicate viewer waits on m-root + r-rep count once per distinct thread.
        { node_id: 'm-root', version: 1, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'alice', 100), wt('human', 'owner', 110)] },
        { node_id: 'r-rep', version: 1, kind: 'message', thread_id: 'm-rep', linked_message_ids: [], waiting_on: [wt('human', 'owner', 200)] },
        { node_id: 't-1', version: 1, kind: 'task', linked_message_ids: [], waiting_on: [wt('role', 'human', 300)] },
        { node_id: 'g-1', version: 1, kind: 'goal', linked_message_ids: [], waiting_on: [wt('human', 'alice', 400)] },
        { node_id: 'm-other', version: 1, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'bob'), wt('agent', 'alice'), wt('role', 'lead'), wt('external', 'ci')] },
        { node_id: 't-done', version: 1, kind: 'task', linked_message_ids: ['m-done'], waiting_on: [wt('human', 'alice')] },
        { node_id: 'm-ops', version: 1, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'alice', 500)] },
      ],
    };
    let getCount = 0;
    let mode: 'ok' | '304' | '401' = 'ok';
    const client = createImpClient({
      fetch: (async (_url, init) => {
        getCount += 1;
        const h = new Headers(init?.headers);
        if (mode === '401') return new Response('unauthorized', { status: 401 });
        if (mode === '304' && h.get('if-none-match') === 'W/"w-10"') return new Response(null, { status: 304, headers: { etag: 'W/"w-10"' } });
        return new Response(JSON.stringify(wire), { status: 200, headers: { etag: 'W/"w-10"', 'content-type': 'application/json' } });
      }) as typeof fetch,
    });
    const api = waiting.createHttpWaitingApi({ client, cache });
    await api.listActive({ storeId: 'default', signal: ac.signal });
    getCount = 0;
    mode = '304';

    // Start offline so frame-0 peekActive hydrates synchronously with 0 GETs.
    const syncSig = signal<SyncStatus>(mkSync({ storeId: 'default', phase: 'offline', lastSeq: 10 }));
    const paramsSig = signal<Record<string, unknown>>({ view: 'chat', channel: '', thread: 'm-root', q: '', filter: '' });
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
      subscribeScopedDelta: () => () => {},
      state: { sync: syncSig, query: () => goalQuery },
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
        return { ok: true };
      },
    };
    const bus = busMod.acquireSwarmBus(doc as unknown as Document, ac.signal);
    const wStore = waiting.acquireWaitingStore(bus);
    wStore.configure({ api, fastDebounceMs: 5 });
    const paramStoreId = computed(() => (typeof paramsSig.value['store_id'] === 'string' ? paramsSig.value['store_id'] : ''));
    wStore.watch({ doc: doc as unknown as Document, ctx: ctx as never, nodeQueries: [msgQuery, taskQuery, goalQuery], getStoreId: () => paramStoreId.value });

    const inChatSig = computed(() => paramsSig.value['view'] === 'chat');
    const activeChSig = computed(() => (String(paramsSig.value['channel'] ?? '') || 'main'));
    const chipCtrl = agentSync.createWaitingFilterChip(doc as never, {
      signal: ac.signal,
      onToggle: (next) => { fc.toggleWaiting(next); },
    });
    const fc = agentSync.createFeedFilterController({
      doc: doc as never,
      wrap: wrap as never,
      bar: bar as never,
      ctx: ctx as never,
      bus,
      paramsSig: paramsSig as never,
      inChatSig,
      activeThreadSig: computed(() => String(paramsSig.value['thread'] ?? '')),
      taskQuery: taskQuery as never,
      onWaitingSync: chipCtrl.sync,
    });
    const graphSig = computed(() => graphMod.projectStoreGraph(msgQuery.value.items, [], { selfId: 'alice' }));
    const chMsgsSig = computed(() => graphSig.value.omniMessages.filter((m) => (m.channel || 'main') === activeChSig.value));
    const model = computed(() => fc.filterMessages({
      messages: chMsgsSig.value, graph: graphSig.value, wm: null, selfId: 'alice', activeChannel: activeChSig.value,
    }));
    let unreadSnapReads = 0;
    fc.start((needUnread) => {
      if (needUnread) unreadSnapReads += 1;
      return { messages: chMsgsSig.value, graph: graphSig.value, wm: null, selfId: 'alice', activeChannel: activeChSig.value };
    });

    const chipEl = chipCtrl.chip as unknown as FakeEl & { selected?: boolean; tone?: string; size?: string };
    const [iconRef, labelRef, countRef] = chipEl.children as Array<FakeEl & { name?: string }>;
    assert.equal(chipEl.tagName, 'IMP-CHIP');
    assert.equal(chipEl.size, 'sm');
    assert.equal(chipEl.dataset['quiet'], '');
    assert.equal(chipEl.dataset['action'], 'toggle-waiting');
    // Offline warm peekActive: 4 distinct main threads (root, reply, linked task role:human, linked goal), 0 GETs, idle unread skipped.
    assert.equal(getCount, 0);
    assert.equal(unreadSnapReads, 0);
    assert.equal(fc.waitingCountSig.value, 4);
    assert.equal(chipEl.tone, 'warn');
    assert.equal(chipEl.selected, false);
    assert.equal(chipEl.dataset['hasWaiting'], 'true');
    assert.equal(chipEl.dataset['count'], '4');
    assert.equal(chipEl.getAttribute('aria-label'), 'Needs you (4)');
    assert.equal(iconRef!.name, 'hourglass');
    assert.equal(labelRef!.textContent, 'Needs you');
    assert.equal((countRef as unknown as { variant?: string }).variant, 'solid', 'standalone count badge avoids dot diamond');
    assert.equal(countRef!.hidden, false);
    assert.equal(countRef!.textContent, '4');
    assert.equal(box.shortcuts.find((s) => s.id === 'waiting')?.count, 4);
    assert.equal(box.shortcuts.find((s) => s.id === 'unread')?.count, undefined);
    assert.equal(bar.hidden, true);

    // Going live fires strictly 1 /api/waiting GET (no duplicate from chip or filter toggles).
    syncSig.value = mkSync({ storeId: 'default', phase: 'live', lastSeq: 10 });
    await sleep(25);
    assert.equal(getCount, 1);

    // Channel switch recomputes immediately without firing another /api/waiting GET.
    setParams({ channel: 'ops', q: 'ops', filter: 'unread,mentions,working' });
    assert.equal(fc.waitingCountSig.value, 1);
    assert.equal(countRef!.textContent, '1');
    assert.equal(getCount, 1);

    // Synchronous 0ms toggle preserves channel, thread, q, and sibling filter tokens.
    chipEl.selected = true;
    chipEl.dispatch('imp-change', { detail: { selected: true, value: 'waiting' } });
    assert.equal(paramsSig.peek()['filter'], 'unread,mentions,working,waiting');
    assert.equal(paramsSig.peek()['channel'], 'ops');
    assert.equal(paramsSig.peek()['thread'], 'm-root');
    assert.equal(paramsSig.peek()['q'], 'ops');
    assert.equal(navCalls.at(-1)!['replace'], true);
    assert.equal(chipEl.selected, true);
    assert.equal(iconRef!.name, 'check');
    assert.equal(bar.hidden, true);
    assert.equal(getCount, 1);

    // Syncs with swarm.feed.filter command + undo, and keeps chip pressed when last wait resolves (human reply).
    const cmdRes = fc.command.run({ q: '', filter: 'waiting' }, {} as never) as { undo: () => void };
    assert.deepEqual(model.value.filtered.map((m) => m.id), ['m-ops']);
    assert.equal(wStore.ingestEvent({
      kind: 'wait.resolved', seq: 11, target: 'm-ops',
      payload: { node_id: 'm-ops', wait_target: 'human:alice', target_kind: 'human', reason: 'replied' },
    }), true);
    assert.equal(fc.waitingCountSig.value, 0);
    assert.equal(chipEl.selected, true);
    assert.equal(chipEl.tone, 'neutral');
    assert.equal(chipEl.dataset['hasWaiting'], undefined);
    assert.equal(chipEl.dataset['count'], '0');
    assert.equal(chipEl.getAttribute('aria-label'), 'Needs you');
    assert.equal(countRef!.hidden, true);
    assert.equal(countRef!.textContent, '');
    assert.equal(iconRef!.name, 'check');
    assert.deepEqual(model.value.filtered, []);
    assert.equal(agentSync.describeEmptyChatFilter('', model.value.shortcuts), 'Nothing needs you in this channel.');

    // Toggle off at 0ms restores full channel stream; undo/clearAll stay 1:1 synced.
    chipEl.selected = false;
    chipEl.dispatch('imp-change', { detail: { selected: false, value: 'waiting' } });
    assert.equal(paramsSig.peek()['filter'], '');
    assert.equal(chipEl.selected, false);
    assert.equal(iconRef!.name, 'hourglass');
    assert.deepEqual(model.value.filtered.map((m) => m.id), ['m-ops']);
    cmdRes.undo();
    assert.equal(chipEl.selected, true);
    fc.clearAll(true);
    assert.equal(chipEl.selected, false);
    assert.equal(paramsSig.peek()['q'], '');
    assert.equal(paramsSig.peek()['filter'], '');

    // Live wait.opened while unfiltered bumps count; preserveDom keeps identical child nodes.
    assert.equal(wStore.ingestEvent({
      kind: 'wait.opened', seq: 12, target: 'm-ops',
      payload: { node_id: 'm-ops', wait_target: 'role:human', target_kind: 'role' },
    }), true);
    assert.equal(fc.waitingCountSig.value, 1);
    assert.equal(chipEl.tone, 'warn');
    assert.equal(chipEl.children[0], iconRef);
    assert.equal(chipEl.children[1], labelRef);
    assert.equal(chipEl.children[2], countRef);

    // Store switch (via params.store_id), authRequired (even with inline waiting_on), and HTTP 401 wipe count to 0.
    setParams({ channel: '', store_id: 'other-store' });
    assert.equal(fc.waitingCountSig.value, 0);
    setParams({ store_id: '' });
    assert.equal(fc.waitingCountSig.value, 4);
    const seededTask = waiting.attachNodeWaiting(mkNode('t-inline', ['task', 'status:in_progress'], { status: 'in_progress', origin_message_id: 'm-task' }, 9), [wt('human', 'alice')]);
    taskQuery.value = { ...taskQuery.peek(), items: [...taskQuery.peek().items, seededTask] };
    syncSig.value = mkSync({ storeId: 'default', phase: 'live', lastSeq: 10, authRequired: true });
    assert.equal(fc.waitingCountSig.value, 0);
    taskQuery.value = { ...taskQuery.peek(), items: taskQuery.peek().items.slice(0, 2) };
    syncSig.value = mkSync({ storeId: 'default', phase: 'live', lastSeq: 10, authRequired: false });
    assert.equal(fc.waitingCountSig.value, 4);
    mode = '401';
    assert.equal(await wStore.refresh('default'), false);
    assert.equal(fc.waitingCountSig.value, 0);
    assert.equal(chipEl.dataset['hasWaiting'], undefined);
    assert.equal(countRef!.hidden, true);
    ac.abort();
  });

  it('renders clickable sibling Waiting on you button with isolated clear, hourglass tags & resolveThreadWaitTarget (task-400)', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const art = doc.createElement('article');
    art.className = 'swarm-entry';
    art.dataset['messageId'] = 'm-root';
    let rowEvents = 0;
    for (const ev of ['click', 'pointerdown', 'dblclick', 'keydown', 'keyup']) {
      art.addEventListener(ev, () => { rowEvents += 1; });
    }
    host.appendChild(art);

    const activated: Array<{ key: string; msgId: string | undefined }> = [];
    const cleared: string[] = [];
    const opened: string[] = [];
    const rwMe: RolledWait = {
      key: 'me', target: wt('human', 'alice'), targets: [wt('human', 'alice')], isMe: true,
      sources: [{ nodeId: 'm-root', waitTarget: 'human:alice' }],
    };
    const rwAgent: RolledWait = {
      key: 'agent:lead', target: wt('agent', 'lead'), targets: [wt('agent', 'lead')], isMe: false,
      sources: [{ nodeId: 'm-root', waitTarget: 'agent:lead' }],
    };
    const rwBob: RolledWait = {
      key: 'human:bob', target: wt('human', 'bob'), targets: [wt('human', 'bob')], isMe: false,
      sources: [{ nodeId: 'm-root', waitTarget: 'human:bob' }],
    };
    const map = new Map([['m-root', [rwMe, rwBob, rwAgent]]]);
    const actOpts = {
      onActivate: (rw: RolledWait, msgId?: string) => activated.push({ key: rw.key, msgId }),
      getLabel: () => 'Waiting on you — open thread to reply',
    };
    const linkOpts = {
      onOpenAgent: (h: string) => opened.push(`agent:${h}`),
      onOpenHuman: (h: string) => opened.push(`human:${h}`),
    };

    assert.equal(waiting.syncMountedWaiting(host as never, new Map(), map, (rw) => cleared.push(rw.key), linkOpts, actOpts), true);
    const slot = art.querySelector(':scope > .swarm-entry-waiting')!;
    const [pillMe, pillBob, pillAgent] = slot.children;
    const actBtn = pillMe!.querySelector('.swarm-wait-action')!;
    const clrBtn = pillMe!.querySelector('.swarm-wait-clear')!;
    assert.equal(pillMe!.dataset['clickable'], 'true');
    assert.equal(actBtn.tagName, 'BUTTON');
    assert.equal(actBtn.type, 'button');
    assert.equal(actBtn.dataset['part'], 'waiting-action');
    assert.equal(actBtn.dataset['action'], 'open-waiting');
    assert.equal(actBtn.getAttribute('aria-label'), 'Waiting on you — open thread to reply');
    assert.equal(actBtn.parentElement, pillMe);
    assert.equal(clrBtn.parentElement, pillMe);
    assert.equal(actBtn.contains(clrBtn), false, 'no nested clear button');
    assert.equal(clrBtn.contains(actBtn), false, 'no nested action button');
    assert.equal(actBtn.querySelector('.swarm-wait-icon')!.getAttribute('name'), 'hourglass');
    assert.equal(actBtn.querySelector('.swarm-wait-label')!.allText(), 'Needs you');
    assert.equal(pillBob!.querySelector('.swarm-wait-action'), null, 'other human pill stays non-button');
    assert.equal(pillAgent!.querySelector('.swarm-wait-action'), null, 'agent pill stays non-button');
    assert.equal(pillBob!.dataset['clickable'], undefined);

    // Identical re-sync preserves sibling button DOM identity.
    assert.equal(waiting.syncMountedWaiting(host as never, map, map, (rw) => cleared.push(rw.key), linkOpts, actOpts), false);
    assert.equal(pillMe!.querySelector('.swarm-wait-action'), actBtn);
    assert.equal(pillMe!.querySelector('.swarm-wait-clear'), clrBtn);

    // Isolated activation, keyboard stopPropagation, clear, and @agent/@human links.
    actBtn.dispatch('pointerdown');
    actBtn.dispatch('keydown', { key: 'Enter' });
    actBtn.dispatch('keyup', { key: 'Enter' });
    actBtn.dispatch('keydown', { key: ' ' });
    actBtn.click();
    assert.deepEqual(activated, [{ key: 'me', msgId: 'm-root' }]);
    assert.deepEqual(cleared, []);
    clrBtn.click();
    assert.deepEqual(activated, [{ key: 'me', msgId: 'm-root' }], 'clicking clear never activates');
    assert.deepEqual(cleared, ['me']);
    pillBob!.querySelector('.swarm-agent-ref')!.click();
    pillAgent!.querySelector('.swarm-agent-ref')!.click();
    assert.deepEqual(opened, ['human:bob', 'agent:lead']);
    assert.equal(rowEvents, 0, 'zero events leak to parent article');

    // resolveThreadWaitTarget: root, latest reply, clicked row, mixed msg+task, task-only, goal-only, and multi-task.
    const msgs = new Map<string, { seq?: number; createdAt?: number }>([
      ['m-root', { seq: 1, createdAt: 100 }],
      ['m-r1', { seq: 2, createdAt: 200 }],
      ['m-r2', { seq: 5, createdAt: 500 }],
    ]);
    const kinds: Record<string, 'message' | 'task' | 'goal' | 'other'> = {
      'task-9': 'task',
      'task-10': 'task',
      'goal-1': 'goal',
    };
    const resolve = (nodeIds: string[], rowMessageId?: string) => waiting.resolveThreadWaitTarget(
      { sources: nodeIds.map((nodeId) => ({ nodeId, waitTarget: 'human:alice' })) },
      { rootId: 'm-root', messagesById: msgs, rowMessageId, getNodeKind: (id) => kinds[id] },
    );
    assert.deepEqual(resolve(['m-root']), { kind: 'message', messageId: 'm-root' });
    assert.deepEqual(resolve(['m-root', 'm-r1', 'm-r2']), { kind: 'message', messageId: 'm-r2' });
    assert.deepEqual(resolve(['m-root', 'm-r1', 'm-r2'], 'm-r1'), { kind: 'message', messageId: 'm-r1' });
    assert.deepEqual(resolve(['m-r1', 'task-9']), { kind: 'message', messageId: 'm-r1' });
    assert.deepEqual(resolve(['task-9']), { kind: 'task', taskId: 'task-9' });
    assert.deepEqual(resolve(['task-9', 'task-10']), { kind: 'task', taskId: 'task-9' });
    assert.deepEqual(resolve(['goal-1']), { kind: 'message', messageId: 'm-root' });
    assert.deepEqual(resolve(['goal-1'], 'm-r1'), { kind: 'message', messageId: 'm-r1' });
    assert.deepEqual(resolve(['task-9', 'goal-1']), { kind: 'message', messageId: 'm-root' });

    // Canonical triad icons (at-sign, mail, hourglass) on Chat & Thread search tags.
    const searchTags = await import('../search_tags.ts');
    for (const list of [searchTags.CHAT_SEARCH_TAGS, searchTags.THREAD_SEARCH_TAGS]) {
      assert.equal(list.find((t) => t.tag === 'mention')?.icon, 'at-sign');
      assert.equal(list.find((t) => t.tag === 'unread')?.icon, 'mail');
      assert.equal(list.find((t) => t.tag === 'waiting:me')?.icon, 'hourglass');
      assert.equal(list.find((t) => t.tag === 'waiting')?.icon, 'hourglass');
    }

    // task-482: parseActiveWaitsSnapshot + projectWaiting preserve channel / linked_channels on empty messagesById.
    const parsedCh = waiting.parseActiveWaitsSnapshot({
      as_of_seq: 42,
      items: [
        { node_id: 'cold-main', version: 1, kind: 'message', channel: 'channel:main', waiting_on: [wt('human', 'alice')] },
        { node_id: 'cold-ops-r1', version: 1, kind: 'message', thread_id: 'cold-ops', channel: 'imp::ops', waiting_on: [wt('human', 'alice')] },
        {
          node_id: 'cold-task', version: 1, kind: 'task', channel: 'main',
          linked_channels: { 'cold-t-main': 'main', 'cold-t-ops': 'imp::ops' },
          linked_message_ids: ['cold-t-main', 'cold-t-ops'],
          waiting_on: [wt('human', 'alice')],
        },
      ],
    });
    assert.ok(parsedCh);
    const chStore = waiting.createWaitingStore();
    chStore.applySnapshot(parsedCh);
    const chProj = waiting.projectWaiting({
      messagesById: new Map(),
      storeState: chStore.state.value,
      selfId: 'alice',
    });
    assert.equal(chProj.channelByThread?.get('cold-main'), 'main');
    assert.equal(chProj.channelByThread?.get('cold-ops'), 'imp::ops');
    assert.equal(chProj.channelByThread?.get('cold-t-main'), 'main');
    assert.equal(chProj.channelByThread?.get('cold-t-ops'), 'imp::ops');
  });

  it('fences asOfSeq=0 /api/waiting snapshots with paired set_tags/put_node versions, pre-load buffer, and localUnsub (EC1/EC2)', async () => {
    const muteMod = await import('../channel_mute.ts');
    const parseNoSeq = (items: readonly Record<string, unknown>[]) => {
      const snap = waiting.parseActiveWaitsSnapshot({ items });
      assert.ok(snap);
      assert.equal(snap.asOfSeq, 0, 'omitted as_of_seq parses as 0');
      return snap;
    };

    // EC1: paired set_tags (v3 / v5) + wait.resolved survives stale asOfSeq=0 snapshot (v2 / v4),
    // drops on fresh asOfSeq=0 snapshot, and yields to a later re-open even when wait.opened is dropped.
    type SubFn = Parameters<ReturnType<typeof waiting.createWaitingStore>['attachStoreDelta']>[0];
    type DeltaEv = Parameters<Parameters<SubFn>[0]>[0];
    const listeners = new Set<(ev: DeltaEv) => void>();
    const sub: SubFn = (fn, sig) => {
      listeners.add(fn);
      const off = () => { listeners.delete(fn); };
      sig?.addEventListener('abort', off, { once: true });
      return off;
    };
    const emit = (ev: Record<string, unknown>) => {
      for (const fn of [...listeners]) fn(ev as unknown as DeltaEv);
    };

    const ac = new AbortController();
    const store = waiting.createWaitingStore();
    store.attachStoreDelta(sub, ac.signal);

    const staleSnap = parseNoSeq([
      { node_id: 'msg-ask', version: 2, kind: 'message', thread_id: 'msg-root', linked_message_ids: [], waiting_on: [wt('human', 'owner', 1_000)] },
      { node_id: 'task-1', version: 4, kind: 'task', linked_message_ids: ['msg-root'], waiting_on: [wt('human', 'owner', 1_000), wt('external', 'ci', 900)] },
    ]);
    assert.equal(store.applySnapshot(staleSnap), true);

    emit({
      kind: 'delta',
      lastSeq: 100,
      ops: [
        { kind: 'set_tags', id: 'msg-ask', tags: ['message'], delta: ['waiting:human:owner'], version: 3, updated_at: 2_000 },
        { kind: 'emit_event', eventKind: 'wait.resolved', target: 'node:msg-ask', payload: { node_id: 'msg-ask', wait_target: 'human:owner', target_kind: 'human', reason: 'replied' } },
        { kind: 'set_tags', id: 'task-1', tags: ['task', 'waiting:external:ci'], delta: ['waiting:human:owner'], version: 5, updated_at: 2_001 },
        { kind: 'emit_event', eventKind: 'wait.resolved', target: 'node:task-1', payload: { node_id: 'task-1', wait_target: 'human:owner', target_kind: 'human', reason: 'replied' } },
      ],
    });
    assert.deepEqual(store.state.peek().overrides.get('msg-ask')?.waitingOn, []);
    assert.deepEqual(store.state.peek().overrides.get('task-1')?.waitingOn, [wt('external', 'ci', 900)]);

    // Stale asOfSeq=0 snapshot (v2 / v4) MUST keep both overrides.
    store.applySnapshot(staleSnap);
    assert.deepEqual(store.state.peek().overrides.get('msg-ask')?.waitingOn, [], 'stale v2 snapshot must not resurrect msg-ask');
    assert.deepEqual(store.state.peek().overrides.get('task-1')?.waitingOn, [wt('external', 'ci', 900)], 'stale v4 snapshot must not resurrect task-1 human:owner');

    // A later set_tags/put_node carrying a waiting:* tag WITHOUT a matching wait.* event must NEVER advance override version.
    emit({
      kind: 'delta',
      lastSeq: 101,
      ops: [
        { kind: 'set_tags', id: 'msg-ask', tags: ['message', 'waiting:human:owner'], delta: ['waiting:human:owner'], version: 4, updated_at: 3_000 },
      ],
    });
    const reopenSnap = parseNoSeq([
      { node_id: 'msg-ask', version: 4, kind: 'message', thread_id: 'msg-root', linked_message_ids: [], waiting_on: [wt('human', 'owner', 3_000)] },
      { node_id: 'task-1', version: 5, kind: 'task', linked_message_ids: ['msg-root'], waiting_on: [wt('external', 'ci', 900)] },
    ]);
    store.applySnapshot(reopenSnap);
    assert.equal(store.state.peek().overrides.has('msg-ask'), false, 'later v4 re-open snapshot must supersede v3 clear override');
    assert.deepEqual(store.state.peek().byNode.get('msg-ask')?.waitingOn, [wt('human', 'owner', 3_000)]);
    assert.equal(store.state.peek().overrides.has('task-1'), false, 'fresh v5 snapshot drops exact-version task-1 override');
    assert.deepEqual(store.state.peek().byNode.get('task-1')?.waitingOn, [wt('external', 'ci', 900)]);

    // Fresh asOfSeq=0 snapshot omitting msg-ask after a v5 clear drops the override cleanly.
    emit({
      kind: 'delta',
      lastSeq: 102,
      ops: [
        { kind: 'put_node', node: mkNode('msg-ask', ['message'], { text: 'done' }, 102, 5) },
        { kind: 'emit_event', eventKind: 'wait.resolved', target: 'node:msg-ask', payload: { node_id: 'msg-ask', wait_target: 'human:owner', target_kind: 'human' } },
      ],
    });
    store.applySnapshot(reopenSnap);
    assert.deepEqual(store.state.peek().overrides.get('msg-ask')?.waitingOn, [], 'stale v4 snapshot keeps put_node v5 override');
    store.applySnapshot(parseNoSeq([
      { node_id: 'task-1', version: 5, kind: 'task', linked_message_ids: ['msg-root'], waiting_on: [wt('external', 'ci', 900)] },
    ]));
    assert.equal(store.state.peek().overrides.has('msg-ask'), false, 'fresh snapshot omitting msg-ask drops override');
    assert.equal(store.state.peek().byNode.has('msg-ask'), false);

    // EC2a: missing/delayed set_tags (direct ingestEvent, two tags removed in one commit, subsequent set_tags)
    // and asOfSeq > 0 parity.
    const unvStore = waiting.createWaitingStore();
    const unvAc = new AbortController();
    const unvListeners = new Set<(ev: DeltaEv) => void>();
    unvStore.attachStoreDelta((fn, sig) => {
      unvListeners.add(fn);
      const off = () => { unvListeners.delete(fn); };
      sig?.addEventListener('abort', off, { once: true });
      return off;
    }, unvAc.signal);
    const baseDual = parseNoSeq([
      { node_id: 'm-dual', version: 2, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'owner'), wt('external', 'ci')] },
    ]);
    unvStore.applySnapshot(baseDual);
    assert.equal(unvStore.ingestEvent({
      kind: 'wait.resolved', seq: 20, target: 'm-dual',
      payload: { node_id: 'm-dual', wait_target: 'human:owner', target_kind: 'human' },
    }), true);
    assert.equal(unvStore.ingestEvent({
      kind: 'wait.resolved', seq: 20, target: 'm-dual',
      payload: { node_id: 'm-dual', wait_target: 'external:ci', target_kind: 'external' },
    }), true);
    // Stale asOfSeq=0 snapshot at v2 (<= ov.version) keeps unversioned override.
    unvStore.applySnapshot(baseDual);
    assert.deepEqual(unvStore.state.peek().overrides.get('m-dual')?.waitingOn, []);
    // Delayed set_tags v3 (no waiting:* tag) arrives in a subsequent delta -> upgrades version fence to v3.
    for (const fn of [...unvListeners]) {
      fn({
        kind: 'delta',
        lastSeq: 21,
        ops: [{ kind: 'set_tags', id: 'm-dual', tags: ['message'], delta: ['waiting:human:owner', 'waiting:external:ci'], version: 3, updated_at: 4_000 }],
      } as unknown as DeltaEv);
    }
    unvStore.applySnapshot(baseDual);
    assert.deepEqual(unvStore.state.peek().overrides.get('m-dual')?.waitingOn, [], 'stale v2 still fenced after delayed set_tags');
    // Higher version v4 re-open supersedes override.
    unvStore.applySnapshot(parseNoSeq([
      { node_id: 'm-dual', version: 4, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'owner')] },
    ]));
    assert.equal(unvStore.state.peek().overrides.has('m-dual'), false);
    assert.deepEqual(unvStore.state.peek().byNode.get('m-dual')?.waitingOn, [wt('human', 'owner')]);

    // asOfSeq > 0 parity: snap.asOfSeq >= ov.seq supersedes an unversioned-event override at same version.
    assert.equal(unvStore.ingestEvent({
      kind: 'wait.resolved', seq: 30, target: 'm-dual',
      payload: { node_id: 'm-dual', wait_target: 'human:owner', target_kind: 'human' },
    }), true);
    unvStore.applySnapshot({
      asOfSeq: 29,
      items: [{ nodeId: 'm-dual', version: 4, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'owner')] }],
    });
    assert.deepEqual(unvStore.state.peek().overrides.get('m-dual')?.waitingOn, [], 'stale asOfSeq < ov.seq keeps override');
    unvStore.applySnapshot({
      asOfSeq: 30,
      items: [{ nodeId: 'm-dual', version: 4, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'owner')] }],
    });
    assert.equal(unvStore.state.peek().overrides.has('m-dual'), false, 'fresh asOfSeq >= ov.seq supersedes unversioned override');
    unvAc.abort();

    // EC2b: pre-load registerWaitingStoreDelta buffers set_tags + wait.resolved before waiting.js acquires store,
    // surviving both stale peekActive and stale initial GET (asOfSeq=0).
    const preAc = new AbortController();
    const preDoc = new FakeDoc();
    const preBus = busMod.acquireSwarmBus(preDoc as unknown as Document, preAc.signal);
    const preListeners = new Set<(ev: DeltaEv) => void>();
    muteMod.registerWaitingStoreDelta(preBus, (fn, sig) => {
      preListeners.add(fn);
      const off = () => { preListeners.delete(fn); };
      sig?.addEventListener('abort', off, { once: true });
      return off;
    }, preAc.signal);
    for (const fn of [...preListeners]) {
      fn({
        kind: 'delta',
        lastSeq: 54,
        ops: [
          { kind: 'set_tags', id: 'm-pre-split', tags: ['message'], delta: ['waiting:human:owner'], version: 3, updated_at: 4_999 },
        ],
      } as unknown as DeltaEv);
      fn({
        kind: 'delta',
        lastSeq: 55,
        ops: [
          { kind: 'emit_event', eventKind: 'wait.resolved', target: 'node:m-pre-split', payload: { node_id: 'm-pre-split', wait_target: 'human:owner', target_kind: 'human' } },
        ],
      } as unknown as DeltaEv);
      fn({
        kind: 'delta',
        lastSeq: 56,
        ops: [
          { kind: 'set_tags', id: 'm-pre', tags: ['message'], delta: ['waiting:human:owner'], version: 3, updated_at: 5_000 },
          { kind: 'emit_event', eventKind: 'wait.resolved', target: 'node:m-pre', payload: { node_id: 'm-pre', wait_target: 'human:owner', target_kind: 'human' } },
        ],
      } as unknown as DeltaEv);
    }
    const preStale = parseNoSeq([
      { node_id: 'm-pre', version: 2, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'owner')] },
      { node_id: 'm-pre-split', version: 2, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'owner')] },
    ]);
    let preMode: 'stale' | 'fresh' = 'stale';
    const preStore = waiting.acquireWaitingStore(preBus);
    preStore.configure({
      fastDebounceMs: 5,
      minIntervalMs: 5,
      api: {
        peekActive: () => preStale,
        async listActive() { return preMode === 'stale' ? preStale : parseNoSeq([]); },
        async clearNode({ nodeId }) { return { nodeId, version: 4, changed: true, waitingOn: [] }; },
      },
    });
    const preSync = signal(mkSync({ storeId: 'default', phase: 'live', lastSeq: 56 }));
    preStore.watch({
      doc: preDoc as unknown as Document,
      ctx: { state: { sync: preSync }, signal: preAc.signal } as never,
      nodeQueries: [signal({ items: [] as NodeRecord[] })],
    });
    assert.deepEqual(preStore.state.peek().overrides.get('m-pre')?.waitingOn, [], 'buffered override survives stale peekActive');
    assert.deepEqual(preStore.state.peek().overrides.get('m-pre-split')?.waitingOn, [], 'split set_tags -> wait.resolved buffered override survives stale peekActive');
    await sleep(25);
    assert.deepEqual(preStore.state.peek().overrides.get('m-pre')?.waitingOn, [], 'buffered override survives stale initial GET');
    assert.deepEqual(preStore.state.peek().overrides.get('m-pre-split')?.waitingOn, [], 'split buffered override survives stale initial GET');
    preMode = 'fresh';
    await preStore.refresh('default');
    assert.equal(preStore.state.peek().overrides.has('m-pre'), false, 'fresh GET drops buffered override');
    assert.equal(preStore.state.peek().overrides.has('m-pre-split'), false, 'fresh GET drops split buffered override');
    assert.equal(preStore.state.peek().byNode.has('m-pre'), false);
    assert.equal(preStore.state.peek().byNode.has('m-pre-split'), false);
    preAc.abort();

    // EC2c: localUnsub (!deltaSubs) ingests wait.resolved + paired set_tags version and survives stale asOfSeq=0 snapshot.
    const locAc = new AbortController();
    const locDoc = new FakeDoc();
    const locScoped = new Set<(ev: DeltaEv) => void>();
    const locStale = parseNoSeq([
      { node_id: 'm-loc', version: 2, kind: 'message', linked_message_ids: [], waiting_on: [wt('human', 'owner')] },
    ]);
    const locStore = waiting.createWaitingStore({
      fastDebounceMs: 5,
      minIntervalMs: 5,
      api: {
        async listActive() { return locStale; },
        async clearNode({ nodeId }) { return { nodeId, version: 3, changed: true, waitingOn: [] }; },
      },
    });
    locStore.watch({
      doc: locDoc as unknown as Document,
      ctx: {
        state: { sync: signal(mkSync({ storeId: 'default', phase: 'live', lastSeq: 10 })) },
        signal: locAc.signal,
        subscribeScopedDelta: (_filter: unknown, fn: (ev: DeltaEv) => void, sig?: AbortSignal) => {
          locScoped.add(fn);
          const off = () => { locScoped.delete(fn); };
          sig?.addEventListener('abort', off, { once: true });
          return off;
        },
      } as never,
      nodeQueries: [signal({ items: [] as NodeRecord[] })],
    });
    await sleep(25);
    assert.equal(locStore.state.peek().byNode.get('m-loc')?.version, 2);
    for (const fn of [...locScoped]) {
      fn({
        kind: 'delta',
        lastSeq: 11,
        ops: [
          { kind: 'set_tags', id: 'm-loc', tags: ['message'], delta: ['waiting:human:owner'], version: 3, updated_at: 6_000 },
          { kind: 'emit_event', eventKind: 'wait.resolved', target: 'node:m-loc', payload: { node_id: 'm-loc', wait_target: 'human:owner', target_kind: 'human' } },
        ],
      } as unknown as DeltaEv);
    }
    assert.deepEqual(locStore.state.peek().overrides.get('m-loc')?.waitingOn, [], 'localUnsub ingests wait.resolved at 0ms');
    await sleep(25);
    assert.deepEqual(locStore.state.peek().overrides.get('m-loc')?.waitingOn, [], 'localUnsub paired v3 survives stale v2 GET');
    locAc.abort();
    ac.abort();
  });

  it('propagates x-imp-force-revalidate on delta/resync refreshes, coalesces imp-domain-rev across watchers, and isolates reset/clearOne (EC3/EC4)', async () => {
    const { createImpClient } = await import('../../../../clients/web/core/host/client.ts');
    const pages = new Map<string, { payload: unknown; stale?: boolean; asOfSeq?: number }>();
    const partition = { instanceId: 'inst-r', principalHash: 'ph-owner', storeId: 'default', dbName: 'imp-ui-v2:inst-r:ph-owner:default' };
    const cache = {
      partition,
      peekPage: <T,>(k: string, o?: { storeId?: string }) =>
        (o?.storeId && o.storeId !== partition.storeId ? null : ((pages.get(k) as { payload: T } | undefined) ?? null)),
      getPage: async <T,>(k: string) => (pages.get(k) as { payload: T } | undefined) ?? null,
      putPage: async (inp: { key: string; payload: unknown; asOfSeq?: number }) => {
        pages.set(inp.key, { payload: inp.payload, ...(inp.asOfSeq !== undefined ? { asOfSeq: inp.asOfSeq } : {}) });
        return true;
      },
      acquireBlobUrl: async () => { throw Object.assign(new Error('offline'), { code: 'E_OFFLINE_UNCACHED' }); },
      clearMemory: () => { pages.clear(); },
      handleAuthRequired: async () => { pages.clear(); },
    };

    const staleWire = {
      items: [{ node_id: 'm-1', version: 2, kind: 'message', thread_id: 'm-root', linked_message_ids: [], waiting_on: [wt('human', 'owner', 1_000)] }],
    };
    const freshWire = { items: [] as unknown[] };

    // Simulate a ReadCache-wrapped fetch: L1 holds staleWire until domainRevBumped, non-forced GET hits L1 (0 upstream),
    // forced GET goes upstream (keeping If-None-Match) and can get lagging 304 before domainRevBumped.
    const reqLog: Array<{ force: string | null; inm: string | null; upstream: boolean }> = [];
    let upstreamCount = 0;
    let l1Entry: { body: string; etag: string } | null = null;
    let serverReady = false;
    let l1Invalidated = false;

    const client = createImpClient({
      fetch: (async (_url, init) => {
        const h = new Headers(init?.headers);
        const force = h.get('x-imp-force-revalidate');
        const inm = h.get('if-none-match');
        if (force !== '1' && l1Entry && !l1Invalidated) {
          reqLog.push({ force, inm, upstream: false });
          if (inm && inm === l1Entry.etag) return new Response(null, { status: 304, headers: { etag: l1Entry.etag } });
          return new Response(l1Entry.body, { status: 200, headers: { etag: l1Entry.etag, 'content-type': 'application/json' } });
        }
        upstreamCount += 1;
        reqLog.push({ force, inm, upstream: true });
        if (!serverReady) {
          if (inm === 'W/"w-stale"') return new Response(null, { status: 304, headers: { etag: 'W/"w-stale"' } });
          const body = JSON.stringify(staleWire);
          l1Entry = { body, etag: 'W/"w-stale"' };
          l1Invalidated = false;
          return new Response(body, { status: 200, headers: { etag: 'W/"w-stale"', 'content-type': 'application/json' } });
        }
        const body = JSON.stringify(freshWire);
        l1Entry = { body, etag: 'W/"w-fresh"' };
        l1Invalidated = false;
        return new Response(body, { status: 200, headers: { etag: 'W/"w-fresh"', 'content-type': 'application/json' } });
      }) as typeof fetch,
    });

    const api = waiting.createHttpWaitingApi({ client, cache });
    const store = waiting.createWaitingStore({ api, fastDebounceMs: 5, minIntervalMs: 5 });
    type SubFn = Parameters<typeof store.attachStoreDelta>[0];
    type DeltaEv = Parameters<Parameters<SubFn>[0]>[0];
    const deltaSubs = new Set<(ev: DeltaEv) => void>();
    const ac1 = new AbortController();
    const ac2 = new AbortController();
    const ac3 = new AbortController();
    const doc = new FakeDoc();
    const syncSig = signal(mkSync({ storeId: 'default', phase: 'live', lastSeq: 10 }));
    const emptyQ = signal({ items: [] as NodeRecord[] });
    store.attachStoreDelta((fn, sig) => {
      deltaSubs.add(fn);
      const off = () => { deltaSubs.delete(fn); };
      sig?.addEventListener('abort', off, { once: true });
      return off;
    }, ac1.signal);
    for (const sig of [ac1.signal, ac2.signal, ac3.signal]) {
      store.watch({ doc: doc as unknown as Document, ctx: { state: { sync: syncSig }, signal: sig } as never, nodeQueries: [emptyQ] });
    }
    await sleep(30);
    // Initial load must omit x-imp-force-revalidate and coalesce across 3 watchers.
    assert.equal(upstreamCount, 1);
    assert.equal(reqLog.at(-1)?.force, null, 'initial load omits x-imp-force-revalidate');
    assert.equal(store.state.peek().byNode.has('m-1'), true);

    // Delta wait.resolved + set_tags triggers a forced refresh (with If-None-Match intact); server lags with 304.
    for (const fn of [...deltaSubs]) {
      fn({
        kind: 'delta',
        lastSeq: 11,
        ops: [
          { kind: 'set_tags', id: 'm-1', tags: ['message'], delta: ['waiting:human:owner'], version: 3, updated_at: 2_000 },
          { kind: 'emit_event', eventKind: 'wait.resolved', target: 'node:m-1', payload: { node_id: 'm-1', wait_target: 'human:owner', target_kind: 'human' } },
        ],
      } as unknown as DeltaEv);
    }
    await sleep(30);
    assert.equal(upstreamCount, 2, 'delta refresh forces revalidation past L1');
    assert.equal(reqLog.at(-1)?.force, '1', 'delta refresh sends x-imp-force-revalidate: 1');
    assert.equal(reqLog.at(-1)?.inm, 'W/"w-stale"', 'delta refresh keeps If-None-Match');
    assert.deepEqual(store.state.peek().overrides.get('m-1')?.waitingOn, [], 'lagging 304 does not resurrect m-1');
    assert.equal((pages.get('snap:waiting')?.payload as { items: unknown[] }).items.length, 1, 'snap:waiting is still stale after 304');

    // Unrelated domains and other storeId are ignored by imp-domain-rev.
    const countBeforeIgnore = reqLog.length;
    doc.emit('imp-domain-rev', { detail: { storeId: 'other-store', domains: ['waiting'] } });
    doc.emit('imp-domain-rev', { detail: { storeId: 'default', domains: ['channels', 'feed:main'] } });
    await sleep(25);
    assert.equal(reqLog.length, countBeforeIgnore, 'other storeId and unrelated domains must not refetch');

    // imp-domain-rev for waiting recovers from stale 304 -> fetches fresh 200 (omitting force header),
    // coalesces across 3 watchers into 1 GET, and overwrites stale snap:waiting.
    serverReady = true;
    l1Invalidated = true;
    const upBeforeRev = upstreamCount;
    const reqBeforeRev = reqLog.length;
    doc.emit('imp-domain-rev', { detail: { storeId: 'default', domains: ['waiting'] } });
    await sleep(30);
    assert.equal(upstreamCount - upBeforeRev, 1, 'imp-domain-rev coalesces across 3 watchers to 1 GET');
    assert.equal(reqLog.length - reqBeforeRev, 1);
    assert.equal(reqLog.at(-1)?.force, null, 'imp-domain-rev refresh omits x-imp-force-revalidate');
    assert.equal(store.state.peek().byNode.size, 0);
    assert.equal(store.state.peek().overrides.size, 0);
    assert.equal((pages.get('snap:waiting')?.payload as { items: unknown[] }).items.length, 0, 'snap:waiting overwritten with fresh empty snapshot');

    // When L1 is already fresh, a second imp-domain-rev does 0 upstream network fetches.
    const upFresh = upstreamCount;
    doc.emit('imp-domain-rev', { detail: { storeId: 'default', domains: ['waiting'] } });
    await sleep(25);
    assert.equal(upstreamCount, upFresh, 'fresh L1 imp-domain-rev performs 0 upstream HTTP fetches');

    // Hidden tab defers imp-domain-rev via dirty=true and refreshes on visibilitychange -> visible.
    l1Invalidated = true;
    doc.visibilityState = 'hidden';
    const upHidden = upstreamCount;
    doc.emit('imp-domain-rev', { detail: { storeId: 'default', resync: true } });
    await sleep(25);
    assert.equal(upstreamCount, upHidden, 'hidden tab defers imp-domain-rev');
    doc.visibilityState = 'visible';
    doc.emit('visibilitychange');
    await sleep(25);
    assert.equal(upstreamCount, upHidden + 1, 'visibilitychange flushes deferred imp-domain-rev');

    // Offline / auth-blocked states ignore imp-domain-rev.
    l1Invalidated = true;
    const upOffline = upstreamCount;
    syncSig.value = mkSync({ storeId: 'default', phase: 'offline', lastSeq: 12 });
    doc.emit('imp-domain-rev', { detail: { storeId: 'default', domains: ['waiting'] } });
    await sleep(25);
    assert.equal(upstreamCount, upOffline, 'offline state ignores imp-domain-rev');
    syncSig.value = mkSync({ storeId: 'default', phase: 'live', lastSeq: 12, authRequired: true });
    doc.emit('imp-domain-rev', { detail: { storeId: 'default', domains: ['waiting'] } });
    await sleep(25);
    assert.equal(upstreamCount, upOffline, 'authRequired state ignores imp-domain-rev');

    // Forced refresh arriving while non-forced refresh is in flight preserves forceRevalidate=true on rerun,
    // and resync schedules forced refresh without prematurely flashing stale waits.
    let releaseFirst!: () => void;
    const gate = new Promise<void>((r) => { releaseFirst = r; });
    const forceFlags: boolean[] = [];
    let callN = 0;
    const coalStore = waiting.createWaitingStore({
      fastDebounceMs: 5,
      minIntervalMs: 0,
      api: {
        async listActive(o) {
          callN += 1;
          forceFlags.push(Boolean(o.forceRevalidate));
          if (callN === 1) await gate;
          return { asOfSeq: 0, items: callN <= 2 ? [{ nodeId: 'm-r', version: 2, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'owner')] }] : [] };
        },
        async clearNode({ nodeId }) { return { nodeId, version: 3, changed: true, waitingOn: [] }; },
      },
    });
    const cAc = new AbortController();
    const cDoc = new FakeDoc();
    const cSubs = new Set<(ev: DeltaEv) => void>();
    coalStore.attachStoreDelta((fn, sig) => {
      cSubs.add(fn);
      const off = () => { cSubs.delete(fn); };
      sig?.addEventListener('abort', off, { once: true });
      return off;
    }, cAc.signal);
    coalStore.watch({
      doc: cDoc as unknown as Document,
      ctx: { state: { sync: signal(mkSync({ storeId: 'default', phase: 'live', lastSeq: 1 })) }, signal: cAc.signal } as never,
      nodeQueries: [emptyQ],
    });
    await sleep(10);
    assert.equal(callN, 1, 'non-forced initial GET in flight');
    // Delta arrives while non-forced GET is in flight -> rerun must preserve forceRevalidate=true.
    for (const fn of [...cSubs]) {
      fn({
        kind: 'delta',
        lastSeq: 2,
        ops: [
          { kind: 'set_tags', id: 'm-r', tags: ['message'], delta: ['waiting:human:owner'], version: 3, updated_at: 7_000 },
          { kind: 'emit_event', eventKind: 'wait.resolved', target: 'node:m-r', payload: { node_id: 'm-r', wait_target: 'human:owner', target_kind: 'human' } },
        ],
      } as unknown as DeltaEv);
    }
    releaseFirst();
    await sleep(30);
    assert.deepEqual(forceFlags.slice(0, 2), [false, true], 'forced delta during in-flight non-forced GET preserves forceRevalidate=true on rerun');
    assert.deepEqual(coalStore.state.peek().overrides.get('m-r')?.waitingOn, [], 'override preserved across stale v2 rerun');

    // resync schedules forced refresh without clearing overrides before fresh response lands.
    for (const fn of [...cSubs]) fn({ kind: 'resync', reason: 'gap_exceeded' } as unknown as DeltaEv);
    assert.deepEqual(coalStore.state.peek().overrides.get('m-r')?.waitingOn, [], 'resync does not flash stale wait before fresh GET lands');
    await sleep(30);
    assert.equal(forceFlags[2], true, 'resync schedules forced refresh');
    assert.equal(coalStore.state.peek().byNode.size, 0);
    assert.equal(coalStore.state.peek().overrides.size, 0);

    // Forced delta arriving while a non-forced refresh is scheduled (timer pending) preserves forceRevalidate=true on dueForce.
    coalStore.configure({ fastDebounceMs: 25, minIntervalMs: 30 });
    cDoc.emit('imp-domain-rev', { detail: { storeId: 'default', domains: ['waiting'] } });
    for (const fn of [...cSubs]) {
      fn({
        kind: 'delta',
        lastSeq: 3,
        ops: [{ kind: 'emit_event', eventKind: 'wait.opened', target: 'node:m-sched', payload: { node_id: 'm-sched', wait_target: 'human:owner', target_kind: 'human' } }],
      } as unknown as DeltaEv);
    }
    await sleep(55);
    assert.equal(forceFlags.at(-1), true, 'forced delta while non-forced timer is pending preserves forceRevalidate=true');

    // EC4: clearOne survives stale asOfSeq=0 snapshot, rolls back on error, and updates snap:waiting on imp-domain-rev.
    let failClear = true;
    const clrPages = new Map<string, { payload: unknown }>();
    const clrCache = {
      ...cache,
      peekPage: <T,>(k: string) => (clrPages.get(k) as { payload: T } | undefined) ?? null,
      getPage: async <T,>(k: string) => (clrPages.get(k) as { payload: T } | undefined) ?? null,
      putPage: async (inp: { key: string; payload: unknown }) => { clrPages.set(inp.key, { payload: inp.payload }); return true; },
      clearMemory: () => { clrPages.clear(); },
    };
    let clrCleared = false;
    const clrClient = createImpClient({
      fetch: (async (url: string, init?: RequestInit) => {
        if (init?.method === 'POST') {
          if (failClear) return new Response('err', { status: 500 });
          clrCleared = true;
          return new Response(JSON.stringify({ ok: true, version: 3, changed: true, waiting_on: [] }), {
            status: 200, headers: { 'content-type': 'application/json' },
          });
        }
        const wire = clrCleared ? freshWire : staleWire;
        return new Response(JSON.stringify(wire), {
          status: 200, headers: { etag: clrCleared ? 'W/"c-2"' : 'W/"c-1"', 'content-type': 'application/json' },
        });
      }) as typeof fetch,
    });
    const clrApi = waiting.createHttpWaitingApi({ client: clrClient, cache: clrCache });
    const clrStore = waiting.createWaitingStore({ api: clrApi, fastDebounceMs: 5, minIntervalMs: 0 });
    const clrAc = new AbortController();
    const clrDoc = new FakeDoc();
    const clrSync = signal(mkSync({ storeId: 'default', phase: 'live', lastSeq: 1 }));
    clrStore.watch({ doc: clrDoc as unknown as Document, ctx: { state: { sync: clrSync }, signal: clrAc.signal } as never, nodeQueries: [emptyQ] });
    await sleep(25);
    assert.equal(clrStore.state.peek().byNode.get('m-1')?.version, 2);
    // Error rolls back pendingClears.
    assert.equal(await clrStore.clearSources([{ nodeId: 'm-1', waitTarget: 'human:owner' }]), false);
    assert.equal(clrStore.state.peek().pendingClears.size, 0);
    assert.equal(clrStore.state.peek().overrides.has('m-1'), false);
    // Success sets exact v3 override that survives stale v2 asOfSeq=0 snapshot; imp-domain-rev refreshes snap:waiting.
    failClear = false;
    assert.equal(await clrStore.clearSources([{ nodeId: 'm-1', waitTarget: 'human:owner' }]), true);
    clrStore.applySnapshot(waiting.parseActiveWaitsSnapshot(staleWire)!);
    assert.deepEqual(clrStore.state.peek().overrides.get('m-1')?.waitingOn, [], 'clearOne v3 survives stale asOfSeq=0 v2 snapshot');
    clrDoc.emit('imp-domain-rev', { detail: { storeId: 'default', domains: ['waiting'] } });
    await sleep(25);
    assert.equal((clrPages.get('snap:waiting')?.payload as { items: unknown[] }).items.length, 0, 'imp-domain-rev updates snap:waiting after clearOne');

    // reset() clears tracked nodeVersions and store state cleanly across storeEpoch / store switch / auth / last-watcher abort.
    const isoAc = new AbortController();
    const isoDoc = new FakeDoc();
    const isoSubs = new Set<(ev: DeltaEv) => void>();
    const isoSync = signal(mkSync({ storeId: 'default', phase: 'live', lastSeq: 1 }));
    const isoStore = waiting.createWaitingStore({
      fastDebounceMs: 5,
      minIntervalMs: 0,
      api: {
        async listActive() { return { asOfSeq: 0, items: [] }; },
        async clearNode({ nodeId }) { return { nodeId, version: 2, changed: true, waitingOn: [] }; },
      },
    });
    isoStore.attachStoreDelta((fn, sig) => {
      isoSubs.add(fn);
      const off = () => { isoSubs.delete(fn); };
      sig?.addEventListener('abort', off, { once: true });
      return off;
    }, isoAc.signal);
    isoStore.watch({ doc: isoDoc as unknown as Document, ctx: { state: { sync: isoSync }, signal: isoAc.signal } as never, nodeQueries: [emptyQ] });
    // Record a high tracked version (v10, hasWait: false) on m-iso before storeEpoch reset.
    for (const fn of [...isoSubs]) {
      fn({
        kind: 'delta',
        lastSeq: 50,
        ops: [{ kind: 'set_tags', id: 'm-iso', tags: ['message'], delta: ['waiting:human:owner'], version: 10, updated_at: 8_000 }],
      } as unknown as DeltaEv);
    }
    isoSync.value = mkSync({ storeId: 'default', phase: 'live', lastSeq: 1, storeEpoch: 1 });
    assert.equal(isoStore.state.peek().snapshotLoaded, false, 'storeEpoch reset clears store state');
    // After reset(), stale v10 must NOT linger in tracked nodeVersions:
    // an unversioned wait.resolved on v2 must be superseded by a v3 re-open snapshot (not fenced by stale v10).
    isoStore.applySnapshot({ asOfSeq: 0, items: [{ nodeId: 'm-iso', version: 2, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'owner')] }] });
    isoStore.ingestEvent({
      kind: 'wait.resolved', seq: 2, target: 'm-iso',
      payload: { node_id: 'm-iso', wait_target: 'human:owner', target_kind: 'human' },
    });
    isoStore.applySnapshot({ asOfSeq: 0, items: [{ nodeId: 'm-iso', version: 3, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'owner')] }] });
    assert.equal(isoStore.state.peek().overrides.has('m-iso'), false, 'reset() cleared tracked v10 so v3 re-open wins');
    assert.deepEqual(isoStore.state.peek().byNode.get('m-iso')?.waitingOn, [wt('human', 'owner')]);

    // Store switch, auth block, and last-watcher abort all reset cleanly.
    isoSync.value = mkSync({ storeId: 'other-store', phase: 'live', lastSeq: 1, storeEpoch: 1 });
    assert.equal(isoStore.state.peek().snapshotLoaded, false, 'store switch resets state');
    isoStore.applySnapshot({ asOfSeq: 0, items: [{ nodeId: 'm-iso', version: 3, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'owner')] }] });
    isoSync.value = mkSync({ storeId: 'other-store', phase: 'live', lastSeq: 1, storeEpoch: 1, authRequired: true });
    assert.equal(isoStore.state.peek().snapshotLoaded, false, 'auth block resets state');
    isoStore.applySnapshot({ asOfSeq: 0, items: [{ nodeId: 'm-iso', version: 3, kind: 'message', linkedMessageIds: [], waitingOn: [wt('human', 'owner')] }] });
    isoAc.abort();
    assert.equal(isoStore.state.peek().snapshotLoaded, false, 'last-watcher abort resets state');

    clrAc.abort();
    cAc.abort();
    ac1.abort();
    ac2.abort();
    ac3.abort();
  });

  it('forwards storeId and cancelLinkedDecision on linked-decision 409, opens thread or owning view, and confirms cancel fallback', async () => {
    const calls: Array<{ url: string; body: Record<string, unknown> }> = [];
    let nextStatus = 409;
    let nextDecisionId = 'inb-dec-1';
    const api = waiting.createHttpWaitingApi({
      fetchFn: (async (url: string, init?: RequestInit) => {
        const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        calls.push({ url, body });
        if (body['cancel_linked_decision'] === true) {
          if (nextStatus !== 200) {
            return new Response(JSON.stringify({ ok: false, error: `HTTP ${nextStatus}` }), { status: nextStatus });
          }
          return new Response(JSON.stringify({ ok: true, version: 4, changed: true, waiting_on: [] }), { status: 200 });
        }
        return new Response(JSON.stringify({
          ok: false, code: 'E_LINKED_DECISION_OPEN', error: 'linked open decision', decision_id: nextDecisionId,
        }), { status: 409 });
      }) as typeof fetch,
    });

    // 1. Multi-store 409 forwards storeId in imp:open-decision; cancelLinkedDecision forwards storeId + non-empty reason.
    const events: Array<Record<string, unknown>> = [];
    const evDoc = new EventTarget();
    evDoc.addEventListener('imp:open-decision', (ev: Event) => {
      events.push((ev as CustomEvent<Record<string, unknown>>).detail);
    });
    const store = waiting.createWaitingStore({ api, autoSync: false });
    store.applySnapshot({
      asOfSeq: 1,
      items: [{ nodeId: 'm-dec', version: 2, kind: 'message', threadId: 'th-1', linkedMessageIds: [], waitingOn: [wt('human', 'alice')] }],
    });
    assert.equal(await store.clearSources([{ nodeId: 'm-dec', waitTarget: 'human:alice' }], {
      storeId: 'team-b', doc: evDoc as unknown as Document,
    }), false);
    assert.deepEqual(events, [{ decisionId: 'inb-dec-1', nodeId: 'm-dec', storeId: 'team-b' }]);
    assert.equal(store.state.peek().pendingClears.size, 0, '409 rolls back pendingClears');

    // cancelLinkedDecision 403 rolls back cleanly without clearing override.
    nextStatus = 403;
    assert.equal(await store.clearSources([{ nodeId: 'm-dec', waitTarget: 'human:alice' }], {
      storeId: 'team-b', cancelLinkedDecision: true, reason: '   ',
    }), false);
    assert.equal(calls.at(-1)!.url, '/api/nodes/m-dec/waiting?store_id=team-b');
    assert.equal(calls.at(-1)!.body['cancel_linked_decision'], true);
    assert.ok(typeof calls.at(-1)!.body['reason'] === 'string' && (calls.at(-1)!.body['reason'] as string).trim().length > 0);
    assert.equal('chosen_option_id' in calls.at(-1)!.body, false);
    assert.equal(store.state.peek().pendingClears.size, 0);
    assert.equal(store.state.peek().overrides.has('m-dec'), false);

    // cancelLinkedDecision 200 clears wait and forwards explicit reason + storeId.
    nextStatus = 200;
    assert.equal(await store.clearSources([{ nodeId: 'm-dec', waitTarget: 'human:alice' }], {
      storeId: 'team-b', cancelLinkedDecision: true, reason: 'cancelled from chat',
    }), true);
    assert.equal(calls.at(-1)!.body['reason'], 'cancelled from chat');
    assert.deepEqual(store.state.peek().overrides.get('m-dec')?.waitingOn, []);

    // 2. bindFeedWaiting opens the message thread via onActivateWait on 409 and queues pending decision focus;
    //    for excluded decisions (flywheel / task-only / cos / quorum), routes to owning view when slot exists,
    //    or settles a 6_000ms toast with Cancel decision -> confirmGate -> cancelLinkedDecision.
    const activated: Array<{ key: string; mid: string | undefined }> = [];
    const dispatched: Array<{ cmd: string; args: unknown }> = [];
    const slots = new Set<string>();
    const nodeMap = new Map<string, NodeRecord>();
    const toasts: Array<{ message?: string; tone?: string; durationMs?: number; action?: { label: string; onAction: () => void | Promise<void> } }> = [];
    const confirms: Array<Record<string, unknown>> = [];
    let confirmResult = false;
    class EvFakeDoc extends FakeDoc {
      private et = new EventTarget();
      override addEventListener(type: string, fn: (ev: unknown) => void, opts?: AddEventListenerOptions): void {
        this.et.addEventListener(type, fn as EventListener, opts);
      }
      override removeEventListener(type?: string, fn?: unknown): void {
        if (type && fn) this.et.removeEventListener(type, fn as EventListener);
      }
      dispatchEvent(ev: Event): boolean { return this.et.dispatchEvent(ev); }
      override querySelector(sel: string): unknown {
        const m = /^button\[data-slot-id="([^"]+)"\]/.exec(sel);
        if (m) return slots.has(m[1]!) ? {} : null;
        return super.querySelector(sel);
      }
    }
    const fDoc = new EvFakeDoc();
    const fHost = fDoc.createElement('div');
    const fArt = fDoc.createElement('article');
    fArt.className = 'swarm-entry';
    fArt.dataset['messageId'] = 'th-1';
    fHost.appendChild(fArt);
    const fAc = new AbortController();
    const fBus = busMod.acquireSwarmBus(fDoc as unknown as Document, fAc.signal);
    const fStore = waiting.acquireWaitingStore(fBus);
    fStore.configure({
      api,
      autoSync: false,
      confirm: async (o: Record<string, unknown>) => { confirms.push(o); return confirmResult; },
      onToast: (o: Record<string, unknown>) => { toasts.push(o as typeof toasts[number]); },
    } as never);
    fStore.applySnapshot({
      asOfSeq: 2,
      items: [{ nodeId: 'rep-1', version: 1, kind: 'message', threadId: 'th-1', linkedMessageIds: [], waitingOn: [wt('human', 'alice')] }],
    });
    const emptyQ = signal({ items: [] as NodeRecord[] });
    const fSync = signal(mkSync({ storeId: 'team-b', phase: 'live', lastSeq: 2 }));
    const fPane = waiting.bindFeedWaiting({
      doc: fDoc as unknown as Document,
      feed: fHost as unknown as ParentNode,
      ctx: {
        state: { sync: fSync, node: (id: string) => ({ peek: () => nodeMap.get(id) ?? null }) },
        signal: fAc.signal,
        dispatch: async (cmd: string, args: unknown) => { dispatched.push({ cmd, args }); return { ok: true }; },
      } as never,
      bus: fBus,
      getSelf: () => 'alice',
      getStoreId: () => 'team-b',
      onActivateWait: (rw, mid) => { activated.push({ key: rw.key, mid }); },
    }, undefined, emptyQ);
    fPane.start(
      emptyQ,
      emptyQ,
      signal({ graph: { messagesById: new Map([['th-1', { id: 'th-1', rootId: 'th-1' } as never]]) }, selfId: 'alice' }),
      signal({}),
      signal({ byMessage: new Map(), byThread: new Map() }),
      () => {},
    );
    const clickClear = (): void => {
      const btn = fArt.querySelector('.swarm-wait-clear');
      assert.ok(btn, 'wait clear button mounted');
      btn.click();
    };

    // (a) Inline-eligible decision in feed: opens thread via onActivateWait + 6000ms toast with Open/Cancel action.
    nextDecisionId = 'inb-inline-1';
    clickClear();
    await sleep(30);
    assert.deepEqual(activated, [{ key: 'me', mid: 'th-1' }]);
    const t1 = toasts.at(-1);
    assert.equal(t1?.message, 'Resolve or cancel linked decision first');
    assert.equal(t1?.durationMs, 6_000);
    assert.ok(t1?.action && (t1.action.label === 'Open' || t1.action.label === 'Cancel decision'), `got ${JSON.stringify(t1)}`);
    // Pending focus recorded for team-b, ignored for wrong store.
    const briefSrc = await import('../brief_sources.ts');
    assert.equal(briefSrc.pendingDecisionFocus(fDoc as unknown as Document, 'other')?.decisionId, undefined);
    assert.equal(briefSrc.pendingDecisionFocus(fDoc as unknown as Document, 'team-b')?.decisionId, 'inb-inline-1');

    // (b) Excluded Flywheel decision with flywheel nav slot -> Open navigates to flywheel.
    slots.add('flywheel');
    nextDecisionId = 'inbox_decision_fw_7';
    activated.length = 0;
    clickClear();
    await sleep(30);
    assert.equal(activated.length, 0, 'excluded flywheel decision should not open chat thread');
    const tFw = toasts.at(-1);
    assert.equal(tFw?.durationMs, 6_000);
    assert.equal(tFw?.action?.label, 'Open');
    await tFw!.action!.onAction();
    assert.deepEqual(dispatched.at(-1), { cmd: 'workbench.navigate', args: { view: 'flywheel', focus: 'inbox_decision_fw_7' } });

    // (c) Excluded task-only/quorum decision with tasks nav slot -> Open navigates to tasks?task=task-42.
    slots.clear();
    slots.add('tasks');
    nextDecisionId = 'inb-q-1';
    nodeMap.set('inb-q-1', mkNode('inb-q-1', ['inbox', 'decision:v1', 'status:pending'], {
      inbox_kind: 'decision_request', required_approvals: 2, task_id: 'task-42',
    }));
    clickClear();
    await sleep(30);
    const tTask = toasts.at(-1);
    assert.equal(tTask?.action?.label, 'Open');
    await tTask!.action!.onAction();
    assert.deepEqual(dispatched.at(-1), { cmd: 'workbench.navigate', args: { view: 'tasks', task: 'task-42' } });

    // (d) Excluded decision with no owning nav slot -> Cancel decision -> confirmGate (false = 0 POSTs, true = cancel_linked_decision).
    slots.clear();
    nextDecisionId = 'inbox_decision_fw_8';
    clickClear();
    await sleep(30);
    const tCancel = toasts.at(-1);
    assert.equal(tCancel?.durationMs, 6_000);
    assert.equal(tCancel?.action?.label, 'Cancel decision');
    const beforeCancel = calls.length;
    confirmResult = false;
    await tCancel!.action!.onAction();
    await sleep(10);
    assert.equal(confirms.length, 1);
    assert.equal(calls.length, beforeCancel, 'dismissing confirmGate sends 0 cancel requests');
    confirmResult = true;
    nextStatus = 200;
    await tCancel!.action!.onAction();
    await sleep(20);
    assert.equal(calls.length, beforeCancel + 1);
    assert.equal(calls.at(-1)!.url, '/api/nodes/rep-1/waiting?store_id=team-b');
    assert.equal(calls.at(-1)!.body['cancel_linked_decision'], true);
    assert.ok(String(calls.at(-1)!.body['reason']).trim().length > 0);
    assert.equal('chosen_option_id' in calls.at(-1)!.body, false);

    // (e) Aborting pane cleans up listeners and does not duplicate on remount.
    fAc.abort();
    activated.length = 0;
    fDoc.dispatchEvent(new CustomEvent('imp:open-decision', { detail: { decisionId: 'inb-after', nodeId: 'rep-1', storeId: 'team-b' } }));
    assert.equal(activated.length, 0);
    store.reset();
  });

  it('projects thread-linked pending permission inbox nodes (kind: other) as Needs you, subscribes to inbox-/decision. deltas, and clears on resolve', async () => {
    const snap = waiting.parseActiveWaitsSnapshot({
      as_of_seq: 10,
      items: [
        {
          node_id: 'inbox-s1-perm1',
          version: 1,
          kind: 'other',
          channel: 'ops',
          thread_id: 'msg-root',
          linked_message_ids: ['msg-root'],
          waiting_on: [wt('role', 'human', 500)],
        },
        {
          node_id: 'inbox-s1-unbound',
          version: 1,
          kind: 'other',
          channel: 'main',
          linked_message_ids: [],
          waiting_on: [wt('role', 'human', 600)],
        },
      ],
    });
    assert.ok(snap);
    const store = waiting.createWaitingStore();
    store.applySnapshot(snap);
    const proj = waiting.projectWaiting({
      messagesById: new Map([['msg-root', { id: 'msg-root' }]]),
      storeState: store.state.value,
      selfId: 'alice',
    });
    const tw = proj.byThread.get('msg-root');
    assert.ok(tw && tw.length === 1, 'linked inbox permission must flip thread waiting');
    assert.equal(tw[0]!.isMe, true);
    assert.equal(waiting.formatWaitingLabel(tw[0]!), 'Needs you');
    assert.deepEqual([...(proj.viewerByThread.get('msg-root') ?? [])], ['msg-root']);
    assert.equal(proj.viewerIds.has('msg-root'), true);
    assert.equal(proj.channelByThread?.get('msg-root'), 'ops');
    assert.equal(proj.byThread.has('inbox-s1-unbound'), false, 'unbound inbox must not invent a thread row');

    // Scoped delta filter covers `inbox-`/`inbox_` IDs and `decision.`/`tool_access.` events,
    // and resolving the permission clears Needs you cleanly.
    let capturedFilter: { prefixes?: readonly string[]; eventKinds?: readonly string[] } | null = null;
    let emitDelta: ((ev: unknown) => void) | null = null;
    let fetches = 0;
    let items: Record<string, unknown>[] = [];
    const ac = new AbortController();
    const { signal: mkSig } = await import('@imp/core/reactive.js');
    const w2 = waiting.createWaitingStore({
      fastDebounceMs: 0,
      minIntervalMs: 0,
      api: {
        async listActive() {
          fetches++;
          return waiting.parseActiveWaitsSnapshot({ as_of_seq: 10 + fetches, items });
        },
        async clearNode({ nodeId }) {
          return { nodeId, version: 1, changed: false, waitingOn: [] };
        },
      },
    });
    w2.applySnapshot(snap);
    w2.watch({
      doc: { visibilityState: 'visible', addEventListener() {}, querySelector: () => null } as unknown as Document,
      ctx: {
        state: { sync: mkSig({ phase: 'live', storeId: 'default', storeEpoch: 1 }) } as never,
        signal: ac.signal,
        owner: undefined as never,
        subscribeScopedDelta(filter, fn) {
          capturedFilter = filter as typeof capturedFilter;
          emitDelta = fn as (ev: unknown) => void;
          return () => {};
        },
      },
      nodeQueries: [],
    });
    assert.ok(capturedFilter?.prefixes?.includes('inbox-'), 'filter must include inbox- prefix');
    assert.ok(capturedFilter?.prefixes?.includes('inbox_'), 'filter must include inbox_ prefix');
    assert.ok(capturedFilter?.eventKinds?.includes('decision.'), 'filter must include decision. events');
    assert.ok(capturedFilter?.eventKinds?.includes('tool_access.'), 'filter must include tool_access. events');
    emitDelta!({
      kind: 'delta',
      storeId: 'default',
      lastSeq: 11,
      ops: [{ kind: 'emit_event', eventKind: 'decision.answered', target: 'inbox-s1-perm1', payload: { node_id: 'inbox-s1-perm1' } }],
    });
    await sleep(30);
    assert.ok(fetches >= 1, 'decision.answered delta must refresh /api/waiting');
    const cleared = waiting.projectWaiting({
      messagesById: new Map([['msg-root', { id: 'msg-root' }]]),
      storeState: w2.state.value,
      selfId: 'alice',
    });
    assert.equal(cleared.byThread.size, 0);
    assert.equal(cleared.viewerIds.size, 0);
    ac.abort();
  });

  it('finds the root message of an open thread, whose row key is not its message id', async () => {
    const rows: Record<string, unknown> = { 'root:m-1': { querySelector: () => 'root' }, 'm-2': { querySelector: () => 'reply' } };
    const feed = {
      items: [
        { kind: 'message', key: 'root:m-1', message: { id: 'm-1' } },
        { kind: 'message', key: 'm-2', message: { id: 'm-2' } },
      ],
      scrollToItem() {},
      querySelector: (sel: string) => rows[/data-key="([^"]+)"/.exec(sel)![1]!.replace(/\\/g, '')] ?? null,
    };
    const { resolveFeedMessageTarget } = await import('../search_tags.ts');
    assert.equal(await resolveFeedMessageTarget(feed as never, 'm-1'), 'root');
    assert.equal(await resolveFeedMessageTarget(feed as never, 'm-2'), 'reply');
  });
});
