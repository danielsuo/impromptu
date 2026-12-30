// Deterministic unit tests for packages/workbench/ui/approvals.ts (one-tap network/tool-access card).
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { ToastOptions } from '@imp/components/toast';
import type { ApprovalFetchResult, ApprovalRespondInput, ApprovalRespondOutcome } from '../approvals';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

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
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const ap = await import('../approvals.ts');

type Listener = (ev: Event) => void;

class StubNode {
  readonly tagName: string;
  id = '';
  className = '';
  type = '';
  title = '';
  value = '';
  placeholder = '';
  autocomplete = '';
  variant = '';
  size = '';
  hidden = false;
  disabled = false;
  open = false;
  private ownText = '';
  get textContent(): string {
    return this.ownText + this.children.map((c) => c.textContent).join('');
  }
  set textContent(v: string) {
    this.ownText = v;
    this.children.length = 0;
  }
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly children: StubNode[] = [];
  readonly listeners = new Map<string, Set<Listener>>();
  parent: StubNode | null = null;
  focusCalls = 0;

  constructor(tag: string) {
    this.tagName = tag.toUpperCase();
  }
  setAttribute(k: string, v: string): void { this.attrs.set(k, v); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  appendChild(child: StubNode): StubNode {
    child.parent = this;
    this.children.push(child);
    return child;
  }
  append(...nodes: StubNode[]): void {
    for (const n of nodes) this.appendChild(n);
  }
  remove(): void {
    if (!this.parent) return;
    const i = this.parent.children.indexOf(this);
    if (i >= 0) this.parent.children.splice(i, 1);
    this.parent = null;
  }
  focus(): void { this.focusCalls += 1; }
  addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
  }
  dispatch(type: string, extra: Record<string, unknown> = {}): void {
    const ev = { type, preventDefault() {}, ...extra } as unknown as Event;
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
  }
  find(pred: (n: StubNode) => boolean): StubNode | null {
    if (pred(this)) return this;
    for (const c of this.children) {
      const hit = c.find(pred);
      if (hit) return hit;
    }
    return null;
  }
  totalFocusCalls(): number {
    return this.focusCalls + this.children.reduce((s, c) => s + c.totalFocusCalls(), 0);
  }
}

class StubDoc {
  visibilityState: 'visible' | 'hidden' = 'visible';
  readonly listeners = new Map<string, Set<Listener>>();
  readonly dispatched: Array<{ type: string; detail: unknown }> = [];
  createElement(tag: string): StubNode { return new StubNode(tag); }
  addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
  }
  dispatchEvent(ev: Event): boolean {
    const detail = (ev as CustomEvent<unknown>).detail;
    this.dispatched.push({ type: ev.type, detail });
    for (const fn of [...(this.listeners.get(ev.type) ?? [])]) fn(ev);
    return true;
  }
}

function makeRaw(id: string, overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    id,
    node_version: 1,
    kind: 'tool_access_request',
    inbox_kind: 'tool_access_request',
    status: 'pending',
    agent: 'agent:worker-1',
    tool: 'run_shell_command',
    scope: 'net:api.example.com',
    action: 'net',
    target: 'api.example.com',
    domain: 'api.example.com',
    command: 'curl -fsSL https://api.example.com/v1',
    reason: 'Fetch release metadata',
    ttl_secs: 1800,
    choices: ['allow_once', 'allow_session', 'amend', 'deny'],
    task_id: 'task-42',
    task_title: 'Sync releases',
    updated_ms: 1000,
    ...overrides,
  };
}

describe('packages/workbench/ui/approvals', () => {
  it('escapes control/bidi/invisible chars, formats clamped TTLs, and parses payloads cleanly', () => {
    assert.equal(ap.escapeApprovalText('api.example.com'), 'api.example.com');
    assert.equal(
      ap.escapeApprovalText('a\u202Eb\u200Bc\u0007d\ne\tf\rg\u{E0001}'),
      'a\\u{202E}b\\u{200B}c\\u{7}d\\ne\\tf\\rg\\u{E0001}',
    );
    assert.equal(ap.formatApprovalTtl(null, true), '30m');
    assert.equal(ap.formatApprovalTtl(900, true), '15m');
    assert.equal(ap.formatApprovalTtl(7200, true), '2h');
    assert.equal(ap.formatApprovalTtl(99999, true), '4h');
    assert.equal(ap.formatApprovalTtl(0, true), '1s');
    assert.equal(ap.formatApprovalTtl(86400, false), '1d');
    assert.equal(ap.formatApprovalAgent('agent:worker-7'), '@worker-7');
    assert.equal(ap.buildPendingApprovalsUrl('default'), '/api/inbox?status=pending&kind=tool_access_request');
    assert.equal(ap.buildPendingApprovalsUrl('team/a'), '/api/inbox?status=pending&kind=tool_access_request&store_id=team%2Fa');
    assert.equal(ap.buildApprovalRespondUrl('inbox_aod1', 'team/a'), '/api/inbox/inbox_aod1/respond?store_id=team%2Fa');

    const parsed = ap.parsePendingApprovalsPayload({
      items: [
        makeRaw('inbox_aod1'),
        makeRaw('inbox_aod1'),
        makeRaw('inbox_aod2', { status: 'approved' }),
        { id: 'inbox_input1', kind: 'input_request', status: 'pending' },
        makeRaw('inbox_aod3', { action: null, domain: null, target: null, scope: 'net:cdn.example.org' }),
      ],
    });
    assert.deepEqual(parsed.map((i) => i.id), ['inbox_aod1', 'inbox_aod3']);
    assert.equal(parsed[1]?.action, 'net');
    assert.equal(parsed[1]?.domain, 'cdn.example.org');
    assert.equal(ap.extractApprovalEventId('node:inbox_aod9', {}), 'inbox_aod9');
    assert.equal(ap.extractApprovalEventId('other', { inbox_node_id: 'inbox_aod8' }), 'inbox_aod8');
  });

  it('keeps queue tap-stable, never steals focus, resets amend draft, and handles 200/409/error/SSE/visibility', async () => {
    const doc = new StubDoc();
    const ac = new AbortController();
    const toasts: ToastOptions[] = [];
    const openedTasks: string[] = [];
    const sent: ApprovalRespondInput[] = [];
    let tasksEnabled = true;
    let fetchCount = 0;
    let serverItems = [makeRaw('a1')];
    let holdFetch: ((r: ApprovalFetchResult) => void) | null = null;
    let shouldHoldFetch = false;
    let nextRespond: (input: ApprovalRespondInput) => Promise<ApprovalRespondOutcome> = async () => ({ ok: true, item: null });

    const ctrl = ap.createWorkbenchApprovals({
      doc: doc as unknown as Document,
      signal: ac.signal,
      canOpenTask: () => tasksEnabled,
      onOpenTask: (tid) => openedTasks.push(tid),
      notify: (t) => toasts.push(t),
      fetchPending: async () => {
        fetchCount += 1;
        if (shouldHoldFetch) {
          shouldHoldFetch = false;
          return new Promise<ApprovalFetchResult>((res) => { holdFetch = res; });
        }
        return { ok: true, status: 200, items: ap.parsePendingApprovalsPayload({ items: serverItems }) };
      },
      respond: async (input) => {
        sent.push(input);
        return nextRespond(input);
      },
    });

    const root = ctrl.element as unknown as StubNode;
    assert.equal(root.hidden, true);
    assert.equal(root.getAttribute('role'), 'region');
    assert.equal(root.getAttribute('aria-live'), 'polite');

    await ctrl.refresh();
    assert.equal(root.hidden, false);
    assert.equal(root.dataset['approvalId'], 'a1');
    assert.equal(root.find((n) => n.id === 'imp-wb-approval-title')?.textContent, 'Network access');
    assert.equal(root.find((n) => n.dataset['part'] === 'domain')?.textContent, 'api.example.com');
    assert.equal(root.find((n) => n.dataset['part'] === 'agent')?.textContent, '@worker-1');
    assert.equal(root.find((n) => n.dataset['part'] === 'scope-note')?.hidden, false);
    assert.equal(root.find((n) => n.dataset['decision'] === 'allow_session')?.textContent, 'Allow 30m');
    assert.equal(root.find((n) => n.dataset['part'] === 'pager')?.hidden, true);

    // Task link clickable when enabled, plain text when disabled.
    const taskBtn = root.find((n) => n.dataset['part'] === 'task-link')!;
    const taskText = root.find((n) => n.dataset['part'] === 'task-text')!;
    assert.equal(taskBtn.hidden, false);
    taskBtn.dispatch('click');
    assert.deepEqual(openedTasks, ['task-42']);
    tasksEnabled = false;
    ctrl.syncTaskLink();
    assert.equal(taskBtn.hidden, true);
    assert.equal(taskText.hidden, false);

    // New item arrives at head of server response -> active stays `a1` (1 of 2, tap-stable).
    const amendDetails = root.find((n) => n.dataset['part'] === 'amend')!;
    const amendInput = root.find((n) => n.dataset['part'] === 'amend-input')!;
    amendDetails.open = true;
    amendInput.value = 'narrow.example.com';
    serverItems = [
      makeRaw('a2', {
        action: 'exec',
        scope: 'tool:run_shell_command',
        domain: null,
        target: 'cargo test',
        command: null,
        ttl_secs: 900,
        reason: '<script>alert(1)</script>\u202E',
      }),
      makeRaw('a1'),
    ];
    await ctrl.refresh();
    assert.equal(ctrl.activeId.peek(), 'a1');
    assert.equal(root.find((n) => n.dataset['part'] === 'queue-count')?.textContent, '1 of 2');
    assert.equal(amendInput.value, 'narrow.example.com');

    // Step to a2 -> resets amend draft, shows Tool access, hides scope note & command, escapes bidi.
    ctrl.step(1);
    assert.equal(ctrl.activeId.peek(), 'a2');
    assert.equal(root.find((n) => n.dataset['part'] === 'queue-count')?.textContent, '2 of 2');
    assert.equal(root.find((n) => n.id === 'imp-wb-approval-title')?.textContent, 'Tool access');
    assert.equal(root.find((n) => n.dataset['part'] === 'scope-note')?.hidden, true);
    assert.equal(root.find((n) => n.dataset['part'] === 'command')?.hidden, true);
    assert.equal(root.find((n) => n.dataset['part'] === 'reason')?.textContent, '<script>alert(1)</script>\\u{202E}');
    assert.equal(root.find((n) => n.dataset['decision'] === 'allow_session')?.textContent, 'Allow 15m');
    assert.equal(amendDetails.open, false);
    assert.equal(amendInput.value, 'cargo test');
    assert.equal(root.totalFocusCalls(), 0, 'never calls .focus()');

    // Transient error: dismisses at 0ms + working toast, then rolls back card, re-enables buttons, emits retry toast.
    let releaseResp!: (o: ApprovalRespondOutcome) => void;
    nextRespond = () => new Promise((res) => { releaseResp = res; });
    const pendingSubmit = ctrl.submit('allow_once');
    assert.equal(ctrl.activeId.peek(), 'a1', 'a2 dismissed at 0ms, advancing to a1');
    assert.deepEqual(ctrl.items.peek().map((it) => it.id), ['a1']);
    assert.equal(toasts.at(-1)?.tone, 'info');
    assert.equal(toasts.at(-1)?.durationMs, 0);
    assert.equal(toasts.at(-1)?.title, 'Allowing cargo test once\u2026');
    // Mid-flight refresh must not resurrect a2 while pending.
    await ctrl.refresh();
    assert.deepEqual(ctrl.items.peek().map((it) => it.id), ['a1']);
    releaseResp({ ok: false, status: 0, conflict: false, retryable: true, error: 'offline' });
    await pendingSubmit;
    assert.equal(ctrl.activeId.peek(), 'a2');
    assert.deepEqual(ctrl.items.peek().map((it) => it.id), ['a1', 'a2']);
    assert.equal(root.find((n) => n.dataset['decision'] === 'allow_once')?.disabled, false);
    assert.equal(toasts.at(-1)?.tone, 'danger');
    assert.ok(toasts.at(-1)?.action, 'expected Retry toast action');

    // 409 conflict: dismisses immediately + neutral "Already resolved" toast + resync.
    serverItems = [makeRaw('a1')];
    nextRespond = async () => ({ ok: false, status: 409, conflict: true, retryable: false, error: 'already resolved' });
    await ctrl.submit('allow_once');
    assert.equal(ctrl.activeId.peek(), 'a1');
    assert.equal(toasts.at(-1)?.title, 'Already resolved');
    assert.equal(toasts.at(-1)?.tone, 'neutral');
    await new Promise((r) => setTimeout(r, 10));

    // Stale in-flight fetch must NOT resurrect an item resolved via SSE while fetch was open.
    shouldHoldFetch = true;
    const staleRefresh = ctrl.refresh();
    ctrl.handleEvent('tool_access.resolved', 'a1', { inbox_node_id: 'a1' });
    assert.equal(root.hidden, true);
    holdFetch!({ ok: true, status: 200, items: ap.parsePendingApprovalsPayload({ items: [makeRaw('a1')] }) });
    await staleRefresh;
    assert.equal(root.hidden, true);

    // visibilitychange catches up new pending item; `put_node` expired clears it; `amend` submits.
    serverItems = [makeRaw('a3', { domain: 'pkg.example.com', target: 'pkg.example.com', scope: 'net:pkg.example.com' })];
    const beforeVis = fetchCount;
    doc.visibilityState = 'hidden';
    doc.dispatchEvent(new Event('visibilitychange'));
    assert.equal(fetchCount, beforeVis);
    doc.visibilityState = 'visible';
    doc.dispatchEvent(new Event('visibilitychange'));
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(ctrl.activeId.peek(), 'a3');

    ctrl.handleNode({ id: 'a3', tags: ['inbox', 'status:expired'], body: { kind: 'tool_access_request', status: 'expired' } });
    assert.equal(root.hidden, true);

    serverItems = [makeRaw('a4', { domain: '*.example.com', target: '*.example.com', scope: 'net:*.example.com' })];
    ctrl.handleEvent('tool_access.requested', 'a4', { inbox_node_id: 'a4' });
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(ctrl.activeId.peek(), 'a4');
    nextRespond = async () => ({
      ok: true,
      item: ap.parseToolAccessApprovalItem(makeRaw('a4', { status: 'approved', domain: 'sub.example.com', target: 'sub.example.com', scope: 'net:sub.example.com', ttl_secs: 1800 })),
    });
    await ctrl.submit('amend', 'sub.example.com');
    assert.equal(sent.at(-1)?.decision, 'amend');
    assert.equal(sent.at(-1)?.amendedTarget, 'sub.example.com');
    assert.equal(toasts.at(-1)?.title, 'Allowed sub.example.com for 30m');
    assert.equal(root.hidden, true);
    assert.equal(root.totalFocusCalls(), 0);

    // Cross-surface sync event from Tasks removes matching card without loop.
    serverItems = [makeRaw('a5')];
    await ctrl.refresh();
    assert.equal(ctrl.activeId.peek(), 'a5');
    doc.dispatchEvent(new CustomEvent(ap.WORKBENCH_TOOL_ACCESS_EVENT, {
      detail: { kind: 'resolved', id: 'a5', storeId: 'default', source: 'tasks' },
    }));
    assert.equal(root.hidden, true);

    ctrl.dispose();
  });

  it('stops polling after 404 until forceProbe or tool_access.requested', async () => {
    const doc = new StubDoc();
    const ac = new AbortController();
    let calls = 0;
    let status = 404;
    const ctrl = ap.createWorkbenchApprovals({
      doc: doc as unknown as Document,
      signal: ac.signal,
      notify: () => {},
      fetchPending: async () => {
        calls += 1;
        return { ok: status === 200, status, items: [] };
      },
      respond: async () => ({ ok: true, item: null }),
    });
    await ctrl.refresh();
    await ctrl.refresh();
    assert.equal(calls, 1);
    status = 200;
    ctrl.handleEvent('tool_access.requested', 'a1');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls, 2);
    ctrl.dispose();
  });

  it('tracks modal occlusion only while visible and keeps shell.css free of root :has()', async () => {
    const shellCss = readFileSync(resolve(WB_UI, 'shell.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.doesNotMatch(shellCss, /\b(?:html|body):has\(|:root:has\(/, 'shell.css must avoid root :has() full-tree recalcs');
    assert.match(shellCss, /\.imp-wb-approval\[data-modal-occluded='true'\]\s*\{[^}]*visibility:\s*hidden;[^}]*pointer-events:\s*none;/s);

    let modalOpen = false;
    let observeCalls = 0;
    let disconnectCalls = 0;
    let activeCb: (() => void) | null = null;
    class FakeMo {
      private readonly cb: () => void;
      constructor(cb: () => void) { this.cb = cb; }
      observe(): void { observeCalls += 1; activeCb = this.cb; }
      disconnect(): void { disconnectCalls += 1; if (activeCb === this.cb) activeCb = null; }
    }
    const doc = new StubDoc() as StubDoc & {
      body: { querySelector: (sel: string) => unknown };
      defaultView: { MutationObserver: typeof FakeMo };
    };
    let lastSel = '';
    doc.body = { querySelector: (sel: string) => { lastSel = sel; return modalOpen ? {} : null; } };
    doc.defaultView = { MutationObserver: FakeMo };

    let items: Record<string, unknown>[] = [];
    const ac = new AbortController();
    const ctrl = ap.createWorkbenchApprovals({
      doc: doc as unknown as Document,
      signal: ac.signal,
      notify: () => {},
      fetchPending: async () => ({ ok: true, status: 200, items }),
      respond: async () => ({ ok: true, item: null }),
    });
    const root = ctrl.element as unknown as StubNode & { dataset: Record<string, string>; hidden: boolean };
    assert.equal(observeCalls, 0, 'zero resting observer while card is hidden');

    // Showing card while modal is already open marks occluded and starts 1 observer.
    modalOpen = true;
    items = [makeRaw('m1')];
    await ctrl.refresh();
    assert.equal(root.hidden, false);
    assert.equal(observeCalls, 1);
    assert.equal(root.dataset['modalOccluded'], 'true');
    for (const needle of ['dialog[open]', 'imp-dialog[open]', 'imp-confirm-gate[open]', 'imp-sheet[open]', "imp-drawer[open][aria-modal='true']"]) {
      assert.ok(lastSel.includes(needle), `selector missing ${needle}: ${lastSel}`);
    }

    // Closing & reopening modal toggles attribute; re-render while visible keeps single observer.
    modalOpen = false;
    activeCb!();
    assert.equal(root.dataset['modalOccluded'], undefined);
    modalOpen = true;
    activeCb!();
    assert.equal(root.dataset['modalOccluded'], 'true');
    items = [makeRaw('m1'), makeRaw('m2')];
    await ctrl.refresh();
    assert.equal(observeCalls, 1);

    // Hiding card disconnects observer and clears attribute; dispose also disconnects.
    items = [];
    await ctrl.refresh();
    assert.equal(root.hidden, true);
    assert.equal(disconnectCalls, 1);
    assert.equal(root.dataset['modalOccluded'], undefined);

    items = [makeRaw('m3')];
    await ctrl.refresh();
    assert.equal(observeCalls, 2);
    ctrl.dispose();
    assert.equal(disconnectCalls, 2);
  });

  it('task-353: handles rapid sibling 0ms dismisses, offline E_OFFLINE_ONE_WAY fail-fast, 409 race, and 401 reset', async () => {
    const doc = new StubDoc() as unknown as { defaultView?: { navigator: { onLine: boolean } } } & StubDoc;
    const nav = { onLine: true };
    doc.defaultView = { navigator: nav };
    const ac = new AbortController();
    const toasts: Array<{ title?: string; description?: string; tone?: string; durationMs?: number }> = [];
    let items = [makeRaw('s1'), makeRaw('s2'), makeRaw('s3')];
    const held = new Map<string, (o: ApprovalRespondOutcome) => void>();
    const ctrl = ap.createWorkbenchApprovals({
      doc: doc as unknown as Document,
      signal: ac.signal,
      notify: (t) => { toasts.push(t); },
      fetchPending: async () => ({ ok: true, status: 200, items }),
      respond: (inp) => new Promise((res) => { held.set(inp.id, res); }),
    });
    await ctrl.refresh();
    assert.deepEqual(ctrl.items.peek().map((i) => i.id), ['s1', 's2', 's3']);

    // Offline fails closed without flashing the card away or calling respond.
    nav.onLine = false;
    await ctrl.submit('allow_once');
    assert.equal(held.size, 0);
    assert.deepEqual(ctrl.items.peek().map((i) => i.id), ['s1', 's2', 's3']);
    assert.equal(toasts.at(-1)?.tone, 'warn');
    assert.match(toasts.at(-1)?.description ?? '', /E_OFFLINE_ONE_WAY/);

    // Rapid consecutive sibling dismisses advance independently at 0ms.
    nav.onLine = true;
    const p1 = ctrl.submit('allow_once');
    assert.deepEqual(ctrl.items.peek().map((i) => i.id), ['s2', 's3']);
    const p2 = ctrl.submit('deny');
    assert.deepEqual(ctrl.items.peek().map((i) => i.id), ['s3']);
    // s1 fails 500 -> restores s1 while s2 stays hidden; s2 hits 409 -> stays dismissed & re-syncs.
    held.get('s1')!({ ok: false, status: 500, conflict: false, retryable: true, error: 'boom' });
    await p1;
    assert.deepEqual(ctrl.items.peek().map((i) => i.id), ['s1', 's3']);
    assert.equal(toasts.at(-1)?.tone, 'danger');
    items = [makeRaw('s1'), makeRaw('s3')];
    held.get('s2')!({ ok: false, status: 409, conflict: true, retryable: false, error: 'already' });
    await p2;
    assert.deepEqual(ctrl.items.peek().map((i) => i.id), ['s1', 's3']);
    assert.equal(toasts.at(-1)?.title, 'Already resolved');

    // 401 clears queue cleanly without emitting an error toast.
    const p401 = ctrl.submit('allow_once');
    const countBefore401 = toasts.length;
    held.get('s1')!({ ok: false, status: 401, conflict: false, retryable: false, error: 'expired' });
    await p401;
    assert.deepEqual(ctrl.items.peek(), []);
    assert.equal(toasts.length, countBefore401);
    // Repeated reset() on an already-empty queue keeps the same signal reference (no effect cycle).
    const emptyRef = ctrl.items.peek();
    ctrl.reset();
    assert.strictEqual(ctrl.items.peek(), emptyRef);
    ctrl.dispose();
  });

  it('renders M-of-N quorum progress badge and preserves pending card on partial approval', async () => {
    const doc = new StubDoc();
    const ac = new AbortController();
    const toasts: Array<{ title?: string; description?: string; tone?: string; durationMs?: number }> = [];
    const ctrl = ap.createWorkbenchApprovals({
      doc: doc as unknown as Document,
      signal: ac.signal,
      notify: (t) => { toasts.push(t); },
      fetchPending: async () => ({
        ok: true,
        status: 200,
        items: [ap.parseToolAccessApprovalItem(makeRaw('q1', { required_approvals: 2, approval_count: 0, approvals: [] }))!],
      }),
      respond: async () => ({
        ok: true,
        item: ap.parseToolAccessApprovalItem(makeRaw('q1', { status: 'pending', required_approvals: 2, approval_count: 1, approvals: [{ principal: 'human:alice' }] })),
      }),
    });
    await ctrl.refresh();
    const quorumEl = (ctrl.element as unknown as StubNode).find((n) => n.dataset['part'] === 'quorum');
    assert.ok(quorumEl);
    assert.equal(quorumEl.hidden, false);
    assert.equal(quorumEl.textContent, '0/2 approvals');

    await ctrl.submit('allow_session');
    assert.equal(ctrl.items.peek().length, 1);
    assert.equal(quorumEl.textContent, '1/2 approvals');
    assert.equal(toasts.at(-1)?.title, 'Recorded approval (1/2)');
    ctrl.dispose();
  });

  it('derives majority/everyone quorum from approval_policy and formats reject counts on pending votes', async () => {
    const maj = ap.parseToolAccessApprovalItem(
      makeRaw('q-maj', {
        approval_policy: {
          rule: 'majority',
          candidate_approvers: ['human:a', 'human:b', 'human:c'],
        },
        approval_count: 1,
        reject_count: 0,
      }),
    )!;
    assert.equal(maj.approvalRule, 'majority');
    assert.equal(maj.eligibleCount, 3);
    assert.equal(maj.requiredApprovals, 2);

    const all = ap.parseToolAccessApprovalItem(
      makeRaw('q-all', {
        approval_policy: {
          rule: 'everyone',
          candidate_approvers: ['human:a', 'human:b', 'human:c'],
        },
        approval_count: 1,
        reject_count: 0,
      }),
    )!;
    assert.equal(all.approvalRule, 'everyone');
    assert.equal(all.requiredApprovals, 3);

    const doc = new StubDoc();
    const ac = new AbortController();
    const toasts: Array<{ title?: string; description?: string; tone?: string; durationMs?: number }> = [];
    const ctrl = ap.createWorkbenchApprovals({
      doc: doc as unknown as Document,
      signal: ac.signal,
      notify: (t) => { toasts.push(t); },
      fetchPending: async () => ({
        ok: true,
        status: 200,
        items: [ap.parseToolAccessApprovalItem(makeRaw('q-rej', { required_approvals: 2, approval_count: 1, reject_count: 0 }))!],
      }),
      respond: async () => ({
        ok: true,
        item: ap.parseToolAccessApprovalItem(makeRaw('q-rej', { status: 'pending', required_approvals: 2, approval_count: 1, reject_count: 1 })),
      }),
    });
    await ctrl.refresh();
    await ctrl.submit('deny');
    const quorumEl = (ctrl.element as unknown as StubNode).find((n) => n.dataset['part'] === 'quorum');
    assert.equal(quorumEl?.textContent, '1/2 approvals (1 rejected)');
    assert.equal(toasts.at(-1)?.title, 'Recorded vote (1/2, 1 rejected)');
    ctrl.dispose();
  });

  it('restores >= 44x44px coarse hit targets on approval domain and amend summary while keeping fine desktop compact (F25)', () => {
    const shellCss = readFileSync(resolve(WB_UI, 'shell.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.doesNotMatch(shellCss, /!important\b/, 'shell.css must remain free of !important');
    assert.doesNotMatch(shellCss, /\b(?:html|body):has\(|:root:has\(/, 'shell.css must remain free of root :has()');

    // Fine-pointer base rules stay compact.
    assert.match(shellCss, /\.imp-wb-approval-domain\s*\{[^}]*min-block-size:\s*0;/s);
    assert.match(shellCss, /\.imp-wb-approval-amend-summary\s*\{[^}]*min-block-size:\s*0;/s);

    // Extract the approval `@media (any-pointer: coarse)` block and assert >= --imp-touch-min floor.
    const coarseIdx = shellCss.indexOf('@media (any-pointer: coarse)');
    assert.ok(coarseIdx >= 0, 'expected @media (any-pointer: coarse) block in shell.css');
    const bodyStart = shellCss.indexOf('{', coarseIdx);
    let depth = 0;
    let bodyEnd = -1;
    for (let i = bodyStart; i < shellCss.length; i += 1) {
      if (shellCss[i] === '{') depth += 1;
      else if (shellCss[i] === '}') {
        depth -= 1;
        if (depth === 0) { bodyEnd = i; break; }
      }
    }
    assert.ok(bodyEnd > bodyStart, 'matched closing brace for coarse media block');
    const coarseBlock = shellCss.slice(bodyStart + 1, bodyEnd);

    for (const sel of ['.imp-wb-approval-domain', '.imp-wb-approval-amend-summary']) {
      assert.ok(coarseBlock.includes(sel), `coarse block must style ${sel}`);
      const ruleRe = new RegExp(`([^{}]*${sel.replace('.', '\\.')}[^{}]*)\\{([^}]*)\\}`, 'gs');
      const bodies = [...coarseBlock.matchAll(ruleRe)].map((m) => m[2] ?? '').join('\n');
      assert.match(bodies, /min-block-size:\s*var\(--imp-touch-min\)/, `${sel} needs min-block-size: var(--imp-touch-min) on coarse`);
      assert.match(bodies, /min-inline-size:\s*var\(--imp-touch-min\)/, `${sel} needs min-inline-size: var(--imp-touch-min) on coarse`);
    }
  });
});
