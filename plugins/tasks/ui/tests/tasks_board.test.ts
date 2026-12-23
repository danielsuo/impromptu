// Unit + Light-DOM interaction tests for `tasks.board` & `tasks.detail` (`specs/tasks.md` §§7, 10.1 M2.2, 11.3).
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const TASKS_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(TASKS_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/components', `${sub}.ts`)).href, context);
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

// Minimal Light-DOM harness before importing `@imp/components/*` so customElements stubs work in pure Node.
class FakeEvent {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  readonly detail: unknown;
  key = '';
  code = '';
  keyCode = 0;
  isComposing = false;
  repeat = false;
  button: number | undefined;
  metaKey = false;
  ctrlKey = false;
  shiftKey = false;
  altKey = false;
  target: FakeElement | null = null;
  currentTarget: FakeElement | null = null;
  defaultPrevented = false;
  propagationStopped = false;
  constructor(type: string, init: Record<string, unknown> = {}) {
    this.type = type;
    this.bubbles = Boolean(init['bubbles']);
    this.cancelable = Boolean(init['cancelable']);
    this.detail = init['detail'];
    if (typeof init['key'] === 'string') this.key = init['key'];
    if (typeof init['code'] === 'string') this.code = init['code'];
    if (typeof init['keyCode'] === 'number') this.keyCode = init['keyCode'];
    this.isComposing = Boolean(init['isComposing']);
    this.repeat = Boolean(init['repeat']);
    if (typeof init['button'] === 'number') this.button = init['button'];
    this.metaKey = Boolean(init['metaKey']);
    this.ctrlKey = Boolean(init['ctrlKey']);
    this.shiftKey = Boolean(init['shiftKey']);
    this.altKey = Boolean(init['altKey']);
  }
  getModifierState(): boolean {
    return false;
  }
  stopImmediatePropagation(): void {
    this.propagationStopped = true;
  }
  preventDefault(): void {
    if (this.cancelable) this.defaultPrevented = true;
  }
  stopPropagation(): void {
    this.propagationStopped = true;
  }
}

const ceRegistry = new Map<string, new () => FakeElement>();

class FakeClassList {
  private readonly host: FakeElement;
  constructor(host: FakeElement) {
    this.host = host;
  }
  private set(): Set<string> {
    return new Set(this.host.className.split(/\s+/).filter(Boolean));
  }
  add(...tokens: string[]): void {
    const s = this.set();
    for (const t of tokens) if (t) s.add(t);
    this.host.className = [...s].join(' ');
  }
  remove(...tokens: string[]): void {
    const s = this.set();
    for (const t of tokens) s.delete(t);
    this.host.className = [...s].join(' ');
  }
  contains(t: string): boolean {
    return this.set().has(t);
  }
  toggle(t: string, force?: boolean): boolean {
    const next = force ?? !this.contains(t);
    if (next) this.add(t);
    else this.remove(t);
    return next;
  }
}

function notifyMarkdownLifecycle(node: FakeElement, connected: boolean): void {
  if (node.nodeType !== 1) return;
  if (node.tagName === 'IMP-MARKDOWN') {
    const fn = connected ? node.connectedCallback : node.disconnectedCallback;
    if (typeof fn === 'function') fn.call(node);
  }
  for (const c of [...node.childNodes]) notifyMarkdownLifecycle(c, connected);
}

class FakeElement {
  nodeType = 1;
  tagName: string;
  ownerDocument: FakeDocument;
  parentNode: FakeElement | null = null;
  childNodes: FakeElement[] = [];
  className = '';
  id = '';
  scrollTop = 0;
  classList = new FakeClassList(this);
  style: Record<string, string> & {
    setProperty: (k: string, v: string) => void;
    removeProperty: (k: string) => void;
    getPropertyValue: (k: string) => string;
  } = Object.assign(
    {},
    {
      setProperty(this: Record<string, string>, k: string, v: string) {
        this[k] = v;
      },
      removeProperty(this: Record<string, string>, k: string) {
        delete this[k];
      },
      getPropertyValue(this: Record<string, string>, k: string) {
        return this[k] ?? '';
      },
    },
  );
  dataset: Record<string, string> = {};
  attrs = new Map<string, string>();
  listeners = new Map<string, ((ev: FakeEvent) => void)[]>();
  hidden = false;
  disabled = false;
  selected = false;
  required = false;
  tabIndex = 0;
  type = '';
  rows = 0;
  placeholder = '';
  title = '';
  open = false;
  private _text = '';
  private _value = '';
  variant = '';
  size = '';
  tone = '';
  tabs: unknown[] = [];
  clickable = false;
  checked = false;
  indeterminate = false;
  target = '';
  rel = '';
  declare connectedCallback?: () => void;
  declare disconnectedCallback?: () => void;

  constructor(tag = 'div', doc?: FakeDocument, nodeType = 1) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc ?? currentFakeDoc;
    this.nodeType = nodeType;
  }
  get parentElement(): FakeElement | null {
    return this.parentNode;
  }
  get children(): FakeElement[] {
    return this.childNodes.filter((c) => c.nodeType === 1);
  }
  get firstElementChild(): FakeElement | null {
    return this.children[0] ?? null;
  }
  get isConnected(): boolean {
    let cur: FakeElement | null = this;
    while (cur) {
      if (cur === this.ownerDocument.body) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  get textContent(): string {
    if (this.childNodes.length === 0) return this._text;
    return this._text + this.childNodes.map((c) => c.textContent).join('');
  }
  set textContent(v: string) {
    this._text = v ?? '';
    this.childNodes = [];
  }
  get value(): string {
    return this._value;
  }
  set value(v: string) {
    this._value = v ?? '';
  }
  private _datasetKey(k: string): string | null {
    if (!k.startsWith('data-')) return null;
    return k.slice(5).replace(/-([a-z])/g, (_, ch: string) => ch.toUpperCase());
  }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, String(v));
    const dk = this._datasetKey(k);
    if (dk) this.dataset[dk] = String(v);
    if (k === 'class') this.className = String(v);
    if (k === 'hidden') this.hidden = true;
    if (k === 'open') this.open = true;
  }
  getAttribute(k: string): string | null {
    if (k === 'class') return this.className || null;
    const dk = this._datasetKey(k);
    if (dk && Object.prototype.hasOwnProperty.call(this.dataset, dk)) return String(this.dataset[dk]);
    return this.attrs.get(k) ?? null;
  }
  hasAttribute(k: string): boolean {
    if (k === 'hidden') return this.hidden;
    if (k === 'open') return this.open;
    const dk = this._datasetKey(k);
    if (dk && Object.prototype.hasOwnProperty.call(this.dataset, dk)) return true;
    return this.attrs.has(k);
  }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
    const dk = this._datasetKey(k);
    if (dk) delete this.dataset[dk];
    if (k === 'hidden') this.hidden = false;
    if (k === 'open') this.open = false;
  }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force ?? !this.hasAttribute(k);
    if (next) this.setAttribute(k, '');
    else this.removeAttribute(k);
    return next;
  }
  insertBefore(node: FakeElement, ref: FakeElement | null): FakeElement {
    if (node.parentNode) node.parentNode.removeChild(node);
    node.parentNode = this;
    const idx = ref ? this.childNodes.indexOf(ref) : -1;
    if (idx >= 0) this.childNodes.splice(idx, 0, node);
    else this.childNodes.push(node);
    if (this.isConnected) notifyMarkdownLifecycle(node, true);
    return node;
  }
  appendChild(node: FakeElement): FakeElement {
    return this.insertBefore(node, null);
  }
  removeChild(node: FakeElement): FakeElement {
    const idx = this.childNodes.indexOf(node);
    if (idx >= 0) {
      const wasConn = this.isConnected;
      this.childNodes.splice(idx, 1);
      node.parentNode = null;
      if (wasConn) notifyMarkdownLifecycle(node, false);
    }
    return node;
  }
  append(...nodes: FakeElement[]): void {
    for (const n of nodes) this.appendChild(n);
  }
  replaceChildren(...nodes: FakeElement[]): void {
    const wasConn = this.isConnected;
    for (const c of this.childNodes) {
      c.parentNode = null;
      if (wasConn) notifyMarkdownLifecycle(c, false);
    }
    this.childNodes = [];
    this._text = '';
    if (nodes.length === 0) this.scrollTop = 0;
    for (const n of nodes) this.appendChild(n);
  }
  remove(): void {
    this.parentNode?.removeChild(this);
  }
  addEventListener(type: string, fn: (ev: FakeEvent) => void, opts?: { once?: boolean; signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    const wrapped = opts?.once
      ? (ev: FakeEvent) => {
          this.removeEventListener(type, wrapped);
          fn(ev);
        }
      : fn;
    const arr = this.listeners.get(type) ?? [];
    arr.push(wrapped);
    this.listeners.set(type, arr);
    opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, wrapped), { once: true });
  }
  removeEventListener(type: string, fn: (ev: FakeEvent) => void): void {
    const arr = this.listeners.get(type);
    if (!arr) return;
    const idx = arr.indexOf(fn);
    if (idx >= 0) arr.splice(idx, 1);
  }
  dispatchEvent(ev: FakeEvent): boolean {
    if (!ev.target) ev.target = this;
    let cur: FakeElement | null = this;
    while (cur) {
      ev.currentTarget = cur;
      for (const fn of [...(cur.listeners.get(ev.type) ?? [])]) {
        fn(ev);
      }
      if (!ev.bubbles || ev.propagationStopped) break;
      cur = cur.parentNode;
    }
    return !ev.defaultPrevented;
  }
  click(): void {
    if (this.disabled || (this as unknown as { loading?: boolean }).loading) return;
    this.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    if (this.tagName === 'IMP-BUTTON') {
      this.dispatchEvent(
        new FakeEvent('imp-action', {
          bubbles: true,
          cancelable: false,
          detail: { id: this.dataset['action'] || this.type || 'button' },
        }),
      );
    }
  }
  focus(): void {
    this.ownerDocument.activeElement = this;
  }
  blur(): void {
    if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = null;
  }
  contains(other: FakeElement | null): boolean {
    let cur = other;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  requestSubmit(): void {
    this.dispatchEvent(new FakeEvent('submit', { bubbles: true, cancelable: true }));
  }
  show(): void {
    this.open = true;
  }
  showModal(): void {
    this.open = true;
  }
  close(): void {
    this.open = false;
  }
  matches(sel: string): boolean {
    if (sel.startsWith('.')) return this.classList.contains(sel.slice(1));
    const attrM = /^([a-z0-9-]+)?\[([^=\]]+)(?:="([^"]*)")?\]$/i.exec(sel);
    if (attrM) {
      if (attrM[1] && this.tagName.toLowerCase() !== attrM[1].toLowerCase()) return false;
      const val = this.getAttribute(attrM[2]!);
      return attrM[3] !== undefined ? val === attrM[3] : this.hasAttribute(attrM[2]!);
    }
    return this.tagName.toLowerCase() === sel.toLowerCase();
  }
  closest(sel: string): FakeElement | null {
    let cur: FakeElement | null = this;
    while (cur) {
      if (cur.matches(sel)) return cur;
      cur = cur.parentNode;
    }
    return null;
  }
  querySelectorAll(sel: string): FakeElement[] {
    const out: FakeElement[] = [];
    const walk = (n: FakeElement): void => {
      for (const c of n.childNodes) {
        if (c.matches(sel)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeElement | null {
    return this.querySelectorAll(sel)[0] ?? null;
  }
}

class FakeDocument {
  activeElement: FakeElement | null = null;
  readonly body: FakeElement;
  readonly documentElement: FakeElement;
  defaultView: {
    innerWidth: number;
    addEventListener: (type: string, fn: () => void, opts?: { signal?: AbortSignal }) => void;
    removeEventListener: (type: string, fn: () => void) => void;
  } | null = null;
  constructor() {
    this.documentElement = new FakeElement('html', this);
    this.body = new FakeElement('body', this);
    this.documentElement.appendChild(this.body);
  }
  createElement(tag: string): FakeElement {
    const low = tag.toLowerCase();
    const Ctor = ceRegistry.get(low);
    const el = Ctor ? new Ctor() : new FakeElement(low, this);
    el.tagName = low.toUpperCase();
    el.ownerDocument = this;
    return el;
  }
  createElementNS(_ns: string, tag: string): FakeElement {
    return this.createElement(tag);
  }
  createTextNode(text: string): FakeElement {
    const n = new FakeElement('#text', this, 3);
    n.textContent = text;
    return n;
  }
  private readonly docListeners = new Map<string, Set<(ev: FakeEvent) => void>>();
  addEventListener(type: string, fn: (ev: FakeEvent) => void, opts?: { signal?: AbortSignal }): void {
    let set = this.docListeners.get(type);
    if (!set) { set = new Set(); this.docListeners.set(type, set); }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => set!.delete(fn), { once: true });
  }
  removeEventListener(type: string, fn: (ev: FakeEvent) => void): void {
    this.docListeners.get(type)?.delete(fn);
  }
  dispatchEvent(ev: FakeEvent): boolean {
    for (const fn of [...(this.docListeners.get(ev.type) ?? [])]) fn(ev);
    return true;
  }
  querySelectorAll(sel: string): FakeElement[] {
    return this.body.querySelectorAll(sel);
  }
  querySelector(sel: string): FakeElement | null {
    return this.body.querySelector(sel);
  }
}

const currentFakeDoc = new FakeDocument();
Object.assign(globalThis, {
  document: currentFakeDoc,
  HTMLElement: FakeElement,
  Element: FakeElement,
  Node: FakeElement,
  CustomEvent: FakeEvent,
  Event: FakeEvent,
  customElements: {
    get: (tag: string) => ceRegistry.get(tag),
    define: (tag: string, ctor: new () => FakeElement) => {
      ceRegistry.set(tag, ctor);
    },
  },
});

const [reactive, widgetsMod, tasksMod, boardMod] = await Promise.all([
  import('@imp/core/reactive'),
  import('@imp/core/widgets'),
  import('../index.ts'),
  import('../tasks_board.ts'),
]);

function makeCtx(initParams: Record<string, unknown> = {}) {
  const ac = new AbortController();
  let curParams: Record<string, unknown> = initParams;
  const subs = new Set<(v: Record<string, unknown>) => void>();
  const paramsSig = {
    get value() {
      return curParams;
    },
    set value(next: Record<string, unknown>) {
      curParams = next;
      for (const fn of [...subs]) fn(curParams);
    },
    peek: () => curParams,
    subscribe: (fn: (v: Record<string, unknown>) => void) => {
      subs.add(fn);
      return () => {
        subs.delete(fn);
      };
    },
  };
  const dispatches: { cmd: string; args?: Record<string, unknown> }[] = [];
  const syncSig = reactive.signal({
    state: 'live' as const,
    lastSeq: 1,
    pendingOps: 0,
    storeId: 'default',
    lastError: null,
  });
  const ctx = {
    paneId: 'pane:tasks',
    params: paramsSig,
    state: { sync: syncSig } as unknown as import('@imp/core/mount').UiState,
    theme: reactive.signal({
      id: 'dark',
      scheme: 'dark' as const,
      contrast: 'normal' as const,
      density: 1,
      textScale: 1,
      motionScale: 1,
      reducedMotion: false,
      forcedColors: false,
    }),
    owner: { id: 'tasks', onError: () => {} },
    signal: ac.signal,
    registerCommand: () => {},
    dispatch: async (cmd: string, args?: Record<string, unknown>) => {
      dispatches.push({ cmd, ...(args ? { args } : {}) });
      return { ok: true, value: undefined } as never;
    },
  };
  return { ctx: ctx as unknown as import('@imp/core/widgets').WidgetContext, ac, paramsSig, syncSig, dispatches };
}

function mkTask(overrides: Record<string, unknown>): import('../tasks_model.js').TaskRow {
  return tasksMod.parseTaskRow({
    id: 't-1',
    title: 'Sample task',
    status: 'todo',
    priority: 2,
    is_container: false,
    tags: [],
    version: 1,
    updated_at: Date.now(),
    children_ids: [],
    depends_on: [],
    derived_from: [],
    origins: [],
    prerequisites: [],
    ...overrides,
  })!;
}

describe('plugins/tasks/ui M2.2 board & detail', () => {
  it('1. maintains strict isolation, zero goals symbols, zero raw waiting: hacks, and token-only CSS', () => {
    for (const file of ['index.ts', 'tasks_model.ts', 'tasks_offline.ts', 'tasks_views.ts', 'tasks_board.ts', 'tasks_detail.ts']) {
      const src = readFileSync(resolve(TASKS_UI, file), 'utf8');
      assert.equal(/\.\.\/\.\.\/(swarm|models|workbench|flywheel)\b/.test(src), false, `${file}: zero cross-plugin imports`);
      assert.equal(/import\s+[^;]*\bfrom\s+['"]@plugin\//.test(src), false, `${file}: zero @plugin/* imports`);
      assert.equal(/\bgoals\b/i.test(src), false, `${file}: zero goals symbols`);
      assert.equal(/['"]imp-click['"]/.test(src), false, `${file}: use imp-action, never nonexistent imp-click`);
    }
    const css = readFileSync(resolve(TASKS_UI, 'tasks.css'), 'utf8');
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false, 'tasks.css uses --imp-* tokens only (zero hardcoded hex colors)');
    assert.equal(/\bgoals\b/i.test(css), false, 'tasks.css has zero goals symbols');
    assert.equal(/\.imp-tasks-inline-error\[hidden\]/.test(css), true, 'tasks.css hides [hidden] inline error in @layer widgets');
  });

  it('2. resolves 2-tab Global | Explore default_tab, redirects legacy tabs, and keeps latched tab stable across SSE', async () => {
    // Legacy auto/attention/pipeline/unknown normalize strictly to global; explicit explore wins.
    assert.equal(tasksMod.resolveInitialTasksTab('', 'auto', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'attention', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'explore', null), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('attention', 'explore', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('pipeline', 'explore', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('unknown', 'explore', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('explore', 'global', null), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'global', null, 'ws-1'), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'global', null, 'batch:83'), 'global');
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'attention' }).needsTabRedirect, true);
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'pipeline' }).needsTabRedirect, true);
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'explore' }).needsTabRedirect, undefined);
    const exploreSummary = tasksMod.parseTasksSummaryPayload({ preset: 'needs_you', count: 4, default_tab: 'explore' });
    assert.equal(tasksMod.resolveInitialTasksTab('', null, exploreSummary), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('global', null, exploreSummary), 'global');

    // Live 0 <-> 1 flip never yanks the user off their latched tab; legacy tab=pipeline redirects via replace.
    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, syncSig, ac } = makeCtx({ tab: 'pipeline' });
    const navs: Array<{ next: Record<string, unknown>; replace: boolean }> = [];
    let payloadTasks: Record<string, unknown>[] = [];
    const mockClient = {
      fetch: async () =>
        new Response(
          JSON.stringify({
            ok: true,
            store_id: 'default',
            tasks: payloadTasks,
            total: payloadTasks.length,
            next_cursor_ts: null,
            next_cursor_id: null,
            proposals: [],
            dag_epoch: 1,
          }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        ),
    };
    const board = tasksMod.mountTasksBoard(hostEl, ctx, {
      client: mockClient,
      navigate: (next, opts) => navs.push({ next: { ...next }, replace: Boolean(opts?.replace) }),
    });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(board.getActiveTab(), 'global');
    assert.deepEqual(navs[0], { next: { view: 'tasks', tab: 'global' }, replace: true });
    board.setTab('explore');

    // Simulate a new waiting decision arriving over SSE (`lastSeq` bump) -> tab stays latched on `explore`
    payloadTasks = [
      {
        id: 't-dec-1',
        title: 'Pick rollout strategy',
        status: 'needs_decision',
        priority: 0,
        waiting_on: [{ kind: 'human', target: 'alice', since_ms: 1_000 }],
        decision: { id: 'd1', kind: 'choice', question: 'Ship now?', options: ['Ship', 'Hold'], requested_by: 'worker1', requested_at_ms: 1_000 },
      },
    ];
    syncSig.value = { ...syncSig.peek(), lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 200));
    assert.equal(board.getActiveTab(), 'explore', 'live badge flip must not yank user off latched tab');
    ac.abort();
  });

  it('3. partitions 4 typed Needs You buckets, ranks by unblocksCount -> priority -> sinceMs, and enforces strict noise rule', () => {
    const now = 1_700_000_000_000;
    const tasks = [
      mkTask({
        id: 't-low-unblock',
        title: 'Unblocks nothing (P0, older)',
        status: 'in_progress',
        priority: 0,
        updated_at: now - 10_000,
        waiting_on: [{ kind: 'human', target: 'alice', since_ms: now - 10_000 }],
      }),
      mkTask({
        id: 't-high-unblock',
        title: 'Unblocks 2 downstream tasks',
        status: 'in_progress',
        priority: 2,
        updated_at: now - 1_000,
        change: { pending_change: 'chg-draft', conflict_files: [] },
        waiting_on: [{ kind: 'human', target: 'alice', since_ms: now - 1_000 }],
      }),
      mkTask({ id: 't-mid', title: 'Depends on high-unblock', status: 'todo', depends_on: ['t-high-unblock'], updated_at: now }),
      mkTask({ id: 't-leaf', title: 'Transitively unblocked', status: 'todo', depends_on: ['t-mid'], updated_at: now }),
      mkTask({
        id: 't-rev-human',
        title: 'Human UX review',
        status: 'in_review',
        priority: 1,
        updated_at: now - 2_000,
        waiting_on: [{ kind: 'human', target: 'alice', since_ms: now - 2_000 }],
      }),
      mkTask({
        id: 't-triage',
        title: 'External intake',
        status: 'todo',
        tags: ['triage', 'origin:external'],
        updated_at: now - 3_000,
        waiting_on: [{ kind: 'human', target: 'alice', since_ms: now - 3_000 }],
      }),
      mkTask({
        id: 't-ext-block',
        title: 'Circuit open failure',
        status: 'blocked',
        blocked_kind: 'external',
        blocked_reason: 'Upstream failed',
        tags: ['circuit-open'],
        priority: 1,
        updated_at: now - 5_000,
      }),
      mkTask({
        id: 't-peeled',
        title: 'Repeated conflict peel',
        status: 'in_progress',
        priority: 2,
        updated_at: now - 4_000,
        change: { peel_count: 2, conflict_files: ['ui/src/api.rs'] },
      }),
      mkTask({
        id: 't-idle-auto',
        title: 'Idle past SLA in review',
        status: 'in_review',
        priority: 3,
        updated_at: now - 2_400_000,
        waiting_on: [{ kind: 'role', target: 'role:reviewer', since_ms: now - 2_400_000 }],
      }),
      // Noise-rule exclusions:
      mkTask({ id: 't-auto-worker', status: 'in_progress', updated_at: now - 60_000, waiting_on: [{ kind: 'agent', target: 'agent:worker-1' }] }),
      mkTask({ id: 't-auto-rev', status: 'in_review', updated_at: now - 60_000, waiting_on: [{ kind: 'role', target: 'role:reviewer' }] }),
      mkTask({ id: 't-auto-mt', status: 'approved', updated_at: now - 60_000, waiting_on: [{ kind: 'role', target: 'role:merge-train' }] }),
      mkTask({ id: 't-other-human', status: 'in_progress', updated_at: now - 3_600_000, waiting_on: [{ kind: 'human', target: 'bob' }] }),
      mkTask({ id: 't-dep-blk', status: 'blocked', blocked_kind: 'dependency', updated_at: now - 3_600_000 }),
      mkTask({ id: 't-ext-ok', status: 'in_progress', updated_at: now - 3_600_000, waiting_on: [{ kind: 'external', target: 'external:ci' }] }),
      mkTask({ id: 't-snoozed', status: 'in_progress', updated_at: now, deferred_until_ms: now + 60_000, waiting_on: [{ kind: 'human', target: 'alice' }] }),
      mkTask({ id: 't-parked', status: 'blocked', blocked_kind: 'external', tags: ['circuit-open', 'parked'], updated_at: now }),
    ];
    const ny = tasksMod.buildNeedsYou(tasks, { nowMs: now, viewerHandle: 'alice', sla: tasksMod.DEFAULT_TASK_SLA });
    assert.deepEqual(ny.decision.map((i) => i.key), ['task:t-high-unblock', 'task:t-low-unblock']);
    assert.equal(ny.decision[0]!.unblocksCount, 2);
    assert.deepEqual(ny.review.map((i) => i.key), ['task:t-rev-human']);
    assert.deepEqual(ny.triage.map((i) => i.key), ['task:t-triage']);
    assert.deepEqual(ny.stalled.map((i) => i.key), ['task:t-ext-block', 'task:t-peeled', 'task:t-idle-auto']);
    assert.equal(ny.total, 7);

    // Calm empty strip with merge train, non-flywheel approved fallback, and zero approved.
    assert.equal(
      tasksMod.formatNeedsYouEmptyStrip(3, { in_train_count: 2, unbatched_count: 0, batches: [] }, 2).text,
      'Nothing needs you \u2014 3 running, 2 in merge train',
    );
    assert.equal(tasksMod.formatNeedsYouEmptyStrip(3, null, 2).text, 'Nothing needs you \u2014 3 running, 2 approved');
    assert.equal(tasksMod.formatNeedsYouEmptyStrip(3, null, 0).text, 'Nothing needs you \u2014 3 running');
  });

  it('4. projects Global split stages, batch pill, Done 30m/24h rollup, and Explore workstream mini-DAG + facets', () => {
    const now = new Date(2026, 11, 21, 18, 0, 0).getTime();
    const tasks = [
      mkTask({ id: 'root-live', title: 'Tasks Nav', status: 'in_progress', is_container: true, children_ids: ['c-w1', 'c-w2', 'c-app', 'c-done'], updated_at: now }),
      mkTask({ id: 'root-ready', title: 'Ready root leaf', status: 'todo', priority: 1, updated_at: now }),
      mkTask({ id: 'root-gated', title: 'Gated root leaf', status: 'todo', priority: 0, depends_on: ['root-ready'], updated_at: now }),
      mkTask({ id: 'root-done-30m', title: 'Shipped 10m ago', status: 'done', completed_at_ms: now - 600_000, updated_at: now - 600_000 }),
      mkTask({ id: 'root-done-24h', title: 'Shipped 1h ago', status: 'done', completed_at_ms: now - 3_600_000, updated_at: now - 3_600_000 }),
      mkTask({ id: 'other-branch', title: 'Shared CSS tokens', status: 'in_progress', updated_at: now }),
      mkTask({
        id: 'c-w1',
        title: 'Build model',
        parent_id: 'root-live',
        status: 'in_progress',
        tags: ['area:ui'],
        updated_at: now,
        depends_on: ['other-branch'],
        prerequisites: [{ id: 'other-branch', exists: true, title: 'Shared CSS tokens', status: 'in_progress', resolved: false }],
      }),
      mkTask({
        id: 'c-w2',
        title: 'Build board',
        parent_id: 'root-live',
        status: 'todo',
        tags: ['area:store'],
        updated_at: now,
        depends_on: ['c-w1', 'deleted-prereq'],
        prerequisites: [
          { id: 'c-w1', exists: true, title: 'Build model', status: 'in_progress', resolved: false },
          { id: 'deleted-prereq', exists: false, deleted: true, stub: 'Deleted prereq (deleted-prereq)' },
        ],
      }),
      mkTask({ id: 'c-app', title: 'Approved nested leaf', parent_id: 'root-live', status: 'approved', tags: ['area:ui'], updated_at: now }),
      mkTask({ id: 'root-app-q', title: 'Queued approved', status: 'approved', updated_at: now }),
      mkTask({ id: 'c-done', title: 'Spec review', parent_id: 'root-live', status: 'done', completed_at_ms: now - 10 * 86_400_000, updated_at: now - 10 * 86_400_000 }),
    ];

    const gp = tasksMod.projectGlobalView(tasks, {
      nowMs: now,
      mergeTrain: {
        in_train_count: 2,
        unbatched_count: 1,
        batches: [{ batch_id: '83', phase: 'assembling/verifying', task_ids: ['c-app'], count: 1, started_at_ms: now }],
      },
    });
    assert.deepEqual(gp.inProgress.rows.map((i) => i.task.id).sort(), ['c-w1', 'other-branch']);
    assert.equal(gp.approved.totalCount, 2);
    assert.equal(gp.approvedBatches[0]!.label, 'batch:83 \u00b7 1 assembling/verifying \u00b7 +1 queued');
    assert.deepEqual(gp.todo.rows.map((i) => i.task.id), ['root-ready', 'root-gated', 'c-w2']);
    assert.equal(gp.done30mCount, 1);
    assert.equal(gp.done24hCount, 2);
    assert.equal(tasksMod.formatDoneRollupLabel(gp.done30mCount, gp.done24hCount, false), '1 landed (30m) \u00b7 2 (24h) \u2014 expand');

    // Non-flywheel fallback pill when mergeTrain is null.
    const gpNoTrain = tasksMod.projectGlobalView(tasks, { nowMs: now, mergeTrain: null });
    assert.equal(gpNoTrain.approvedBatches[0]!.label, '2 approved \u00b7 awaiting close \u2014 expand');

    // Explore workstreams: active-only by default, linear chain + cross-workstream & deleted stubs + facet dimming.
    const ep = tasksMod.projectExploreView(tasks, { nowMs: now, focus: 'root-live', filter: { scope: 'store', status: '', filter: '', q: '' } });
    assert.equal(ep.focusedWorkstreamId, 'root-live');
    assert.equal(ep.completedCount, 1);
    const rootWs = ep.workstreams.find((w) => w.id === 'root-live')!;
    assert.equal(rootWs.done_count, 1);
    assert.equal(rootWs.total_count, 4);
    const dag = tasksMod.projectWorkstreamDag(rootWs, ep.byId, ep.wsByTaskId, {
      attentions: ep.attentions,
      matchedTaskIds: ep.matchedTaskIds,
      hasTaskFilter: ep.hasTaskFilter,
    });
    const chain = dag.components.find((c) => c.isLinear)!;
    assert.deepEqual(chain.waves.map((w) => w.nodes[0]!.task.id), ['c-w1', 'c-w2']);
    assert.equal(chain.waves[0]!.nodes[0]!.dimmed, true, 'unmatched on-chain ancestor stays dimmed');
    assert.equal(chain.waves[1]!.nodes[0]!.dimmed, false, 'matched node stays highlighted');
    assert.deepEqual(dag.externalStubs.map((s) => s.id).sort(), ['deleted-prereq', 'other-branch']);
    assert.equal(dag.externalStubs.find((s) => s.id === 'deleted-prereq')?.missing, true);

    // Filtered Global keeps ancestorTrail on nested leaf.
    const filtered = tasksMod.projectGlobalView(tasks, { filter: { scope: 'area:ui', status: '', q: 'Build' }, nowMs: now });
    assert.deepEqual(filtered.inProgress.rows.map((i) => i.task.id), ['c-w1']);
    assert.deepEqual(filtered.inProgress.rows[0]!.ancestorTrail.map((a) => a.id), ['root-live']);
  });

  it('5. dispatches inline decision & proposal accept mutations and renders tasks.detail cleanly', async () => {
    const calls: { url: string; method: string; body: Record<string, unknown> | null }[] = [];
    const mockClient = {
      fetch: async (url: string, init?: RequestInit) => {
        const method = init?.method ?? 'GET';
        const body = typeof init?.body === 'string' ? (JSON.parse(init.body) as Record<string, unknown>) : null;
        calls.push({ url, method, body });
        if (method === 'GET' && url.startsWith('/api/tasks/t-dec-1')) {
          return new Response(
            JSON.stringify({
              ok: true,
              store_id: 'default',
              task: {
                id: 't-dec-1',
                title: 'Approve UI rollouts',
                summary: 'Confirm shipping tasks.board',
                status: 'needs_decision',
                priority: 0,
                version: 3,
                updated_at: Date.now(),
                decision: {
                  id: 'dec-1',
                  kind: 'approval',
                  question: 'Ship M2.2 now?',
                  options: ['Ship now', 'Wait'],
                  requested_by: 'worker6480',
                  requested_at_ms: 1_000,
                },
                origins: [{ handle: 'node:msg-gone', id: 'msg-gone', exists: false, deleted: true, stub: 'Deleted origin (msg-gone)' }],
              },
              children: [],
              ancestors: [],
              depends_on: [],
              relates_to: [],
              derived_from: ['node:msg-gone'],
              origins: [{ handle: 'node:msg-gone', id: 'msg-gone', exists: false, deleted: true, stub: 'Deleted origin (msg-gone)' }],
              prerequisites: [],
              readiness: { task_id: 't-dec-1', ready: true, blocking: [], unblocks_count: 1 },
              timeline: [],
            }),
            { status: 200, headers: { 'content-type': 'application/json' } },
          );
        }
        if (method === 'GET') {
          return new Response(
            JSON.stringify({
              ok: true,
              store_id: 'default',
              tasks: [
                {
                  id: 't-dec-1',
                  title: 'Approve UI rollouts',
                  status: 'needs_decision',
                  priority: 0,
                  version: 3,
                  updated_at: Date.now(),
                  waiting_on: [{ kind: 'human', target: 'alice', since_ms: 1_000 }],
                  decision: {
                    id: 'dec-1',
                    kind: 'approval',
                    question: 'Ship M2.2 now?',
                    options: ['Ship now', 'Wait'],
                    requested_by: 'worker6480',
                    requested_at_ms: 1_000,
                  },
                },
              ],
              total: 1,
              next_cursor_ts: null,
              next_cursor_id: null,
              proposals: [
                {
                  id: 'prop-1',
                  title: 'Tasks UI cleanup',
                  rule: 'area',
                  score: 0.9,
                  area: 'ui',
                  member_ids: ['t-dec-1', 't-gone'],
                  members: [
                    { id: 't-dec-1', exists: true, title: 'Approve UI rollouts', status: 'needs_decision' },
                    { id: 't-gone', exists: false },
                  ],
                  updated_at: Date.now(),
                  node_version: 2,
                },
              ],
              dag_epoch: 1,
            }),
            { status: 200, headers: { 'content-type': 'application/json' } },
          );
        }
        return new Response(JSON.stringify({ ok: true, task: { id: 't-dec-1', version: 4 } }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    };

    let summaryRefreshed = 0;
    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, ac } = makeCtx({ tab: 'attention' });
    tasksMod.mountTasksBoard(hostEl, ctx, {
      client: mockClient,
      getViewerUserName: () => 'alice',
      onRefreshSummary: () => {
        summaryRefreshed += 1;
      },
    });
    await new Promise((r) => setTimeout(r, 25));

    const fakeHost = hostEl as unknown as FakeElement;
    const decideBtn = fakeHost
      .querySelectorAll('imp-button')
      .find((b) => b.textContent === 'Ship now');
    assert.ok(decideBtn, 'expected inline decision option button');
    decideBtn.click();
    await new Promise((r) => setTimeout(r, 25));

    const decideCall = calls.find((c) => c.method === 'POST' && c.url.endsWith('/api/tasks/t-dec-1/decide'));
    assert.ok(decideCall, 'expected POST /api/tasks/t-dec-1/decide');
    assert.equal(decideCall.body?.['action'], 'resolve');
    assert.equal(decideCall.body?.['decision_id'], 'dec-1');
    assert.equal(decideCall.body?.['answer'], 'Ship now');
    assert.equal(decideCall.body?.['expected_version'], 3);
    assert.ok(summaryRefreshed >= 1, 'badge summary refresh triggered after decision');

    const acceptBtn = fakeHost
      .querySelector('[data-proposal-id="prop-1"]')
      ?.querySelectorAll('imp-button')
      .find((b) => b.textContent === 'Accept');
    assert.ok(acceptBtn, 'expected proposal Accept button');
    acceptBtn.click();
    await new Promise((r) => setTimeout(r, 25));

    const propCall = calls.find((c) => c.method === 'POST' && c.url.endsWith('/api/tasks/proposals/prop-1/resolve'));
    assert.ok(propCall, 'expected POST /api/tasks/proposals/prop-1/resolve');
    assert.equal(propCall.body?.['action'], 'accept');
    assert.equal('node_version' in (propCall.body ?? {}), false, 'strict deny_unknown_fields omits node_version');

    // Verify `tasks.detail` standalone widget mounts cleanly & renders deleted-origin stub
    const detailEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const dCtx = makeCtx({ task: 't-dec-1' });
    tasksMod.mountTasksDetail(detailEl, dCtx.ctx, { client: mockClient });
    await new Promise((r) => setTimeout(r, 25));
    assert.ok(
      (detailEl as unknown as FakeElement).textContent.includes('Deleted origin (msg-gone)'),
      'deleted origin renders muted stub without throwing',
    );
    ac.abort();
    dCtx.ac.abort();
  });

  it('5b. task-172 regression: tasks.detail single bounded scroller, SSE preserveDom, scrollTop stability & task-switch reset', async () => {
    const css = readFileSync(resolve(TASKS_UI, 'tasks.css'), 'utf8');
    const detailRule = /\.imp-tasks-detail\s*\{([^}]*)\}/.exec(css)?.[1] ?? '';
    assert.match(detailRule, /overflow-y:\s*auto\b/);
    assert.match(detailRule, /overflow-x:\s*clip\b/);
    assert.match(detailRule, /min-block-size:\s*0\b/);
    assert.match(detailRule, /overscroll-behavior:\s*contain\b/);
    assert.match(detailRule, /-webkit-overflow-scrolling:\s*touch\b/);
    assert.match(detailRule, /touch-action:\s*pan-y\b/);
    assert.match(detailRule, /--imp-reserve-bottom/);
    const drawerRule = /\.imp-tasks-inline-drawer\s*\{([^}]*)\}/.exec(css)?.[1] ?? '';
    assert.doesNotMatch(drawerRule, /overflow-y:\s*(?:auto|scroll)\b/, 'avoid nested scroller around .imp-tasks-detail');
    assert.match(drawerRule, /min-block-size:\s*0\b/);

    const baseTs = Date.now() - 60_000;
    let t1Version = 1;
    let t1Active = 'Initial step';
    const makeDetail = (id: string, storeId: string) => ({
      ok: true,
      store_id: storeId,
      task: {
        id,
        title: `Task ${id} (${storeId})`,
        description: 'Long body '.repeat(40),
        status: 'in_progress',
        priority: 1,
        active_form: id === 't-1' ? t1Active : 'Other step',
        steps: ['[x] One', '[~] Two'],
        tags: ['ui'],
        version: id === 't-1' ? t1Version : 1,
        updated_at: baseTs,
      },
      ancestors: [],
      children: [],
      origins: [],
      prerequisites: [],
      readiness: { ready: true, unblocks_count: 0 },
      timeline: [{ kind: 'task.updated', actor: 'agent:worker', ts: baseTs }],
    });
    const mockClient = {
      fetch: async (url: string) => {
        const storeId = url.includes('store_id=secondary') ? 'secondary' : 'default';
        const id = url.includes('/t-2') ? 't-2' : 't-1';
        return new Response(JSON.stringify(makeDetail(id, storeId)), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    };

    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, paramsSig, syncSig, ac } = makeCtx({ task: 't-1' });
    const handle = tasksMod.mountTasksDetail(hostEl, ctx, { client: mockClient });
    await new Promise((r) => setTimeout(r, 25));

    const shell = (hostEl as unknown as FakeElement).querySelector('.imp-tasks-detail');
    assert.ok(shell, 'expected .imp-tasks-detail root');
    assert.equal(shell.getAttribute('data-part'), 'scroll', 'matches workbench findViewScrollContainer');
    assert.equal(shell.tabIndex, 0, 'keyboard-focusable scroll container');

    const replaceArities: number[] = [];
    const origReplace = shell.replaceChildren.bind(shell);
    shell.replaceChildren = (...nodes: FakeElement[]) => {
      replaceArities.push(nodes.length);
      origReplace(...nodes);
      // Simulate a browser clamping scrollTop to 0 during child replacement.
      shell.scrollTop = 0;
    };

    const head1 = shell.querySelector('.imp-tasks-detail-head');
    const body1 = shell.querySelector('.imp-tasks-detail-body');
    const hist1 = shell.querySelector('.imp-tasks-collapsible');
    assert.ok(head1 && body1 && hist1);
    hist1.open = true;
    shell.scrollTop = 420;

    // Unchanged SSE refresh preserves exact DOM nodes (0 pre/post-fetch wipes), scrollTop, and open <details>,
    // while updating relative-age labels in place.
    const origNow = Date.now;
    Date.now = () => baseTs + 5 * 60_000;
    try {
      await handle.refresh();
      syncSig.value = { state: 'live', lastSeq: 2, pendingOps: 0, storeId: 'default', lastError: null };
      await new Promise((r) => setTimeout(r, 240));
    } finally {
      Date.now = origNow;
    }
    assert.deepEqual(replaceArities, [], 'unchanged SSE refresh must not wipe or replace DOM');
    assert.equal(shell.querySelector('.imp-tasks-detail-head'), head1);
    assert.equal(shell.querySelector('.imp-tasks-detail-body'), body1);
    assert.equal(shell.scrollTop, 420);
    assert.equal(hist1.open, true);
    assert.ok(shell.textContent.includes('5m ago'), 'relative age updated in place');

    // Changed SSE refresh swaps atomically (never 0-arg wipe) and restores scrollTop + open <details>.
    t1Version = 2;
    t1Active = 'Updated step';
    syncSig.value = { state: 'live', lastSeq: 3, pendingOps: 0, storeId: 'default', lastError: null };
    await new Promise((r) => setTimeout(r, 240));
    assert.deepEqual(replaceArities, [3], 'changed payload swaps head/body/footer atomically once');
    assert.ok(shell.textContent.includes('Updated step'));
    assert.equal(shell.scrollTop, 420, 'scrollTop preserved across same-task SSE update');
    assert.equal(shell.querySelector('.imp-tasks-collapsible')?.open, true, 'history <details> stays open');

    // Non-task param change keeps scrollTop intact.
    paramsSig.value = { task: 't-1', q: 'filter' };
    assert.equal(shell.scrollTop, 420);

    // Switching to a different task resets scrollTop to 0 immediately and after load, and closes history.
    paramsSig.value = { task: 't-2' };
    assert.equal(shell.scrollTop, 0);
    await new Promise((r) => setTimeout(r, 25));
    assert.ok(shell.textContent.includes('Task t-2 (default)'));
    assert.equal(shell.scrollTop, 0);
    assert.equal(shell.querySelector('.imp-tasks-collapsible')?.open, false);

    // Switching storeId also resets scrollTop to 0 for the reloaded task.
    shell.scrollTop = 260;
    syncSig.value = { state: 'live', lastSeq: 0, pendingOps: 0, storeId: 'secondary', lastError: null };
    assert.equal(shell.scrollTop, 0);
    await new Promise((r) => setTimeout(r, 25));
    assert.ok(shell.textContent.includes('Task t-2 (secondary)'));
    assert.equal(shell.scrollTop, 0);

    ac.abort();
  });

  it('6. registerWidgets registers both tasks.board and tasks.detail in WidgetRegistry', () => {
    const reg = widgetsMod.createWidgetRegistry({
      state: { sync: reactive.signal({ state: 'live', lastSeq: 0, pendingOps: 0, storeId: 'default', lastError: null }) } as never,
      theme: reactive.signal({
        id: 'dark',
        scheme: 'dark',
        contrast: 'normal',
        density: 1,
        textScale: 1,
        motionScale: 1,
        reducedMotion: false,
        forcedColors: false,
      }),
      allowFirstParty: true,
    });
    tasksMod.registerWidgets(reg);
    assert.equal(reg.has('tasks.board'), true);
    assert.equal(reg.has('tasks.detail'), true);
  });

  it('7. P1-1 regression: cold-load summary latch, default_tab wiring & ?focus= route', async () => {
    const legacyAttnSummary = tasksMod.parseTasksSummaryPayload({
      preset: 'needs_decision',
      default_tab: 'attention',
      count: 2,
      needs_decision_count: 2,
    });
    assert.equal(tasksMod.resolveInitialTasksTab('', null, legacyAttnSummary), 'global');

    const exploreSummary = tasksMod.parseTasksSummaryPayload({
      preset: 'needs_you',
      default_tab: 'explore',
      count: 0,
    });
    assert.equal(tasksMod.resolveInitialTasksTab('', null, exploreSummary), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'global', legacyAttnSummary, 'root-1'), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'global', legacyAttnSummary, 'batch:83'), 'global');

    // Cold-load race: summarySignal starts null, then resolves with default_tab=explore -> latches explore;
    // subsequent summary flip stays latched on explore; later ?focus=batch:83 switches to global, ?focus=root-1 to explore.
    const summarySig = reactive.signal<import('../index.js').TasksSummarySnapshot | null>(null);
    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, paramsSig, ac } = makeCtx({});
    const mockClient = {
      fetch: async (url: string) => {
        if (url.includes('/summary')) {
          return new Response(JSON.stringify({ ok: false }), { status: 404 });
        }
        return new Response(
          JSON.stringify({
            ok: true,
            store_id: 'default',
            tasks: [
              { id: 'root-1', title: 'Root epic', status: 'in_progress', priority: 1, is_container: true, children_ids: ['sub-1'] },
              { id: 'sub-1', title: 'Subtask', parent_id: 'root-1', status: 'todo', priority: 1 },
            ],
            total: 2,
            next_cursor_ts: null,
            next_cursor_id: null,
            proposals: [],
            dag_epoch: 1,
          }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      },
    };
    const board = tasksMod.mountTasksBoard(hostEl, ctx, {
      client: mockClient,
      summarySignal: summarySig,
      getSummary: () => summarySig.peek(),
    });
    assert.equal(board.getActiveTab(), 'global', 'temporary pre-summary render starts on global');

    summarySig.value = tasksMod.parseTasksSummaryPayload({ preset: 'needs_you', default_tab: 'explore', count: 2 });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(board.getActiveTab(), 'explore', 'cold summary arrival latches default_tab=explore');

    summarySig.value = tasksMod.parseTasksSummaryPayload({ preset: 'needs_you', default_tab: 'global', count: 0 });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(board.getActiveTab(), 'explore', 'subsequent live summary flip stays latched on explore');

    paramsSig.value = { focus: 'batch:83' };
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(board.getActiveTab(), 'global', '?focus=batch:83 without &tab= opens global');

    paramsSig.value = { focus: 'root-1' };
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(board.getActiveTab(), 'explore', '?focus=<id> without &tab= opens explore');
    ac.abort();
  });

  it('8. P1-2 regression: limit=500, truncation banner across Attention/Global, and storeId switch reload', async () => {
    const requestedUrls: string[] = [];
    const summarySig = reactive.signal<import('../index.js').TasksSummarySnapshot | null>(
      tasksMod.parseTasksSummaryPayload({
        preset: 'needs_decision',
        default_tab: 'attention',
        count: 1,
        needs_decision_count: 1,
        total: 600,
        truncated: true,
      }),
    );
    const mockClient = {
      fetch: async (url: string) => {
        requestedUrls.push(url);
        return new Response(
          JSON.stringify({
            ok: true,
            store_id: url.includes('store_id=secondary') ? 'secondary' : 'default',
            tasks: [
              { id: 't-1', title: 'Task page 1', status: 'todo', priority: 1 },
            ],
            total: 600,
            next_cursor_ts: 12345,
            next_cursor_id: 't-1',
            proposals: [],
            dag_epoch: 1,
          }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      },
    };
    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, syncSig, ac } = makeCtx({ tab: 'attention' });
    tasksMod.mountTasksBoard(hostEl, ctx, {
      client: mockClient,
      summarySignal: summarySig,
      getSummary: () => summarySig.peek(),
      getBadgeCount: () => 1,
    });
    await new Promise((r) => setTimeout(r, 25));

    assert.ok(requestedUrls.some((u) => u.includes('limit=500')), `expected limit=500 in ${JSON.stringify(requestedUrls)}`);
    const banner = (hostEl as unknown as FakeElement).querySelector('.imp-tasks-banner');
    assert.ok(banner && !banner.hidden, 'truncation banner must be visible on Attention view');
    assert.ok(banner.textContent.includes('Showing 1 of 600 tasks'), `unexpected banner text: ${banner.textContent}`);
    assert.ok(banner.textContent.includes('summary truncated at 500+'));
    assert.ok(
      banner.querySelectorAll('imp-button').some((b) => b.textContent === 'Load more'),
      'truncation banner includes Load more button when cursor is present',
    );

    // Multi-store switch with lastSeq === 0 still triggers reload for store_id=secondary
    syncSig.value = { state: 'live', lastSeq: 0, pendingOps: 0, storeId: 'secondary', lastError: null };
    await new Promise((r) => setTimeout(r, 25));
    assert.ok(
      requestedUrls.some((u) => u.includes('store_id=secondary')),
      `expected store_id=secondary reload on store switch, got ${JSON.stringify(requestedUrls)}`,
    );
    ac.abort();
  });

  it('8b. task-176 regression: New Task triggers use imp-action, validate, block double-submit, surface errors, and survive SSE', async () => {
    const serverTasks: Record<string, unknown>[] = [];
    const postedPayloads: Record<string, unknown>[] = [];
    const navs: Record<string, unknown>[] = [];
    let failNextPost = true;
    let releasePost: (() => void) | null = null;
    const mockClient = {
      fetch: async (url: string, init?: RequestInit) => {
        if ((init?.method ?? 'GET') === 'POST' && typeof init?.body === 'string') {
          const body = JSON.parse(init.body) as Record<string, unknown>;
          postedPayloads.push(body);
          if (failNextPost) {
            failNextPost = false;
            return new Response(JSON.stringify({ ok: false, error: 'parent task not found' }), {
              status: 400,
              headers: { 'content-type': 'application/json' },
            });
          }
          await new Promise<void>((res) => {
            releasePost = res;
          });
          const created = {
            id: 't-created-1',
            title: body['title'],
            summary: body['summary'] ?? '',
            status: 'todo',
            priority: body['priority'] ?? 2,
            tags: body['tags'] ?? [],
            version: 1,
            updated_at: Date.now(),
          };
          serverTasks.push(created);
          return new Response(JSON.stringify({ ok: true, created: true, task: created }), {
            status: 201,
            headers: { 'content-type': 'application/json' },
          });
        }
        if (url.includes('/api/tasks/summary')) {
          return new Response(
            JSON.stringify({ ok: true, count: 0, hidden: true, preset: 'needs_decision', tone: 'warn', cap: 99, total: serverTasks.length }),
            { status: 200, headers: { 'content-type': 'application/json' } },
          );
        }
        return new Response(
          JSON.stringify({
            ok: true,
            store_id: 'default',
            tasks: serverTasks,
            total: serverTasks.length,
            next_cursor_ts: null,
            next_cursor_id: null,
            proposals: [],
            dag_epoch: serverTasks.length,
          }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      },
    };

    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, syncSig, ac } = makeCtx({ tab: 'global' });
    tasksMod.mountTasksBoard(hostEl, ctx, {
      client: mockClient,
      navigate: (next) => navs.push({ ...next }),
    });
    await new Promise((r) => setTimeout(r, 25));

    const fakeHost = hostEl as unknown as FakeElement;
    const dlg = fakeHost.querySelector('imp-dialog');
    const createForm = fakeHost.querySelector('.imp-tasks-create-form');
    const errBox = fakeHost.querySelector('.imp-tasks-inline-error');
    assert.ok(dlg && createForm && errBox, 'expected dialog, form, and inline error');
    assert.equal(dlg.open, false);
    assert.equal(errBox.hidden, true);
    assert.equal(errBox.getAttribute('role'), 'alert');

    // Both header and empty-state `+ New Task` buttons open via `imp-action`, never `imp-click`.
    const newBtns = fakeHost.querySelectorAll('imp-button').filter((b) => b.textContent === '+ New Task');
    assert.equal(newBtns.length, 2, 'expected header and empty-state + New Task buttons');
    newBtns[0]!.dispatchEvent(new FakeEvent('imp-click', { bubbles: true }));
    assert.equal(dlg.open, false, 'must not depend on nonexistent imp-click event');

    newBtns[1]!.dispatchEvent(new FakeEvent('imp-action', { bubbles: true, detail: { id: 'button' } }));
    assert.equal(dlg.open, true, 'empty-state + New Task opens dialog on imp-action');
    await new Promise((r) => setTimeout(r, 35));

    const inputs = createForm.querySelectorAll('input');
    const titleInp = inputs[0]!;
    const areaInp = inputs[1]!;
    const summaryInp = createForm.querySelector('textarea')!;
    const prioSel = createForm.querySelector('.imp-tasks-select')!;
    const cancelBtn = createForm.querySelectorAll('imp-button').find((b) => b.textContent === 'Cancel')!;
    const submitBtn = createForm.querySelectorAll('imp-button').find((b) => b.textContent === 'Create Task')!;
    assert.equal(currentFakeDoc.activeElement, titleInp, 'title input receives focus on open');

    // Cancel closes the dialog via `imp-action`.
    cancelBtn.dispatchEvent(new FakeEvent('imp-action', { bubbles: true, detail: { id: 'button' } }));
    assert.equal(dlg.open, false, 'Cancel closes dialog on imp-action');

    // Header `+ New Task` opens dialog; whitespace-only title surfaces inline error without POSTing.
    newBtns[0]!.dispatchEvent(new FakeEvent('imp-action', { bubbles: true, detail: { id: 'button' } }));
    assert.equal(dlg.open, true, 'header + New Task opens dialog on imp-action');
    titleInp.value = '   ';
    submitBtn.dispatchEvent(new FakeEvent('imp-action', { bubbles: true, detail: { id: 'button' } }));
    assert.equal(postedPayloads.length, 0);
    assert.equal(errBox.hidden, false);
    assert.match(errBox.textContent, /title/i);

    // Typing clears error; SSE refresh keeps the same dialog open with draft + focus intact.
    titleInp.value = 'Ship real button';
    titleInp.dispatchEvent(new FakeEvent('input', { bubbles: true }));
    assert.equal(errBox.hidden, true);
    summaryInp.value = 'Line 1\r\nLine 2';
    areaInp.value = 'area: ui';
    prioSel.value = '1';
    titleInp.focus();
    syncSig.value = { ...syncSig.peek(), lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 200));
    assert.equal(fakeHost.querySelector('imp-dialog'), dlg, 'dialog DOM node preserved across SSE refresh');
    assert.equal(dlg.open, true);
    assert.equal(titleInp.value, 'Ship real button');
    assert.equal(currentFakeDoc.activeElement, titleInp);

    // Failed POST keeps dialog open, surfaces server error, and re-enables submit.
    submitBtn.dispatchEvent(new FakeEvent('imp-action', { bubbles: true, detail: { id: 'button' } }));
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(postedPayloads.length, 1);
    assert.equal(dlg.open, true);
    assert.equal(errBox.hidden, false);
    assert.equal(errBox.textContent, 'parent task not found');
    assert.equal(submitBtn.disabled, false);

    // Enter key submits, blocks rapid double-submit + Cancel while in flight, then reflects & navigates.
    titleInp.dispatchEvent(new FakeEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    titleInp.dispatchEvent(new FakeEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    submitBtn.click();
    createForm.requestSubmit();
    cancelBtn.dispatchEvent(new FakeEvent('imp-action', { bubbles: true, detail: { id: 'button' } }));
    assert.equal(postedPayloads.length, 2, 'in-flight guard blocks double-submit');
    assert.equal(submitBtn.disabled, true);
    assert.equal(cancelBtn.disabled, true);
    assert.equal(dlg.open, true, 'Cancel cannot close while POST is in flight');
    assert.equal(postedPayloads[1]?.['summary'], 'Line 1\nLine 2', 'CRLF normalized for backend clean_multiline');
    assert.deepEqual(postedPayloads[1]?.['tags'], ['area:ui']);
    assert.equal(postedPayloads[1]?.['priority'], 1);

    assert.ok(releasePost, 'expected pending POST resolver');
    (releasePost as () => void)();
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(dlg.open, false);
    assert.equal(submitBtn.disabled, false);
    assert.equal(fakeHost.textContent.includes('Ship real button'), true, 'created task reflected in board');
    assert.deepEqual(navs, [{ view: 'tasks', task: 't-created-1' }]);
    ac.abort();
  });

  it('9. P1-3 regression: + New Task preserves P0 (priority 0) and archived prereqs stay unresolved', async () => {
    const postedPayloads: Record<string, unknown>[] = [];
    const mockClient = {
      fetch: async (url: string, init?: RequestInit) => {
        if ((init?.method ?? 'GET') === 'POST' && typeof init?.body === 'string') {
          postedPayloads.push(JSON.parse(init.body) as Record<string, unknown>);
          return new Response(JSON.stringify({ ok: true, task: { id: 't-new-p0', version: 1 } }), {
            status: 201,
            headers: { 'content-type': 'application/json' },
          });
        }
        return new Response(
          JSON.stringify({
            ok: true,
            store_id: 'default',
            tasks: [],
            total: 0,
            next_cursor_ts: null,
            next_cursor_id: null,
            proposals: [],
            dag_epoch: 1,
          }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      },
    };
    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, ac } = makeCtx({ tab: 'global' });
    tasksMod.mountTasksBoard(hostEl, ctx, { client: mockClient });
    await new Promise((r) => setTimeout(r, 20));

    const fakeHost = hostEl as unknown as FakeElement;
    const newTaskBtn = fakeHost.querySelectorAll('imp-button').find((b) => b.textContent === '+ New Task');
    assert.ok(newTaskBtn, 'expected + New Task button');
    newTaskBtn.click();

    const createForm = fakeHost.querySelector('.imp-tasks-create-form');
    assert.ok(createForm, 'expected create form');
    const titleInp = createForm.querySelectorAll('input')[0];
    assert.equal(fakeHost.querySelectorAll('select').length, 0, 'board must render zero raw <select> elements');
    const prioSel = createForm.querySelectorAll('imp-select')[0];
    assert.ok(titleInp && prioSel);
    assert.equal(prioSel.parentElement?.tagName, 'DIV', 'imp-select must not be wrapped in an implicit <label>');
    titleInp.value = 'Critical P0 blocker';
    prioSel.value = '0';
    createForm.requestSubmit();
    await new Promise((r) => setTimeout(r, 20));

    assert.equal(postedPayloads.length, 1);
    assert.equal(postedPayloads[0]?.['priority'], 0, 'P0 must serialize as priority 0, not 2');

    // Archived prerequisite remains unresolved in both prerequisites[] and fallback depends_on
    const archivedDep = mkTask({ id: 'dep-arch', title: 'Archived dep', status: 'archived' });
    const blockedChild = mkTask({
      id: 'child-wait',
      parent_id: 'root-x',
      title: 'Child waiting on archived dep',
      status: 'todo',
      depends_on: ['dep-arch'],
      prerequisites: [
        { id: 'dep-arch', exists: true, deleted: false, title: 'Archived dep', status: 'archived', state: 'unresolved' },
      ],
    });
    assert.equal(blockedChild.prerequisites[0]?.resolved, false);
    const byId = tasksMod.buildTaskIndex([archivedDep, blockedChild]);
    const unresolved = tasksMod.unresolvedPrereqsOf(blockedChild, byId);
    assert.equal(unresolved.length, 1);
    assert.equal(unresolved[0]?.id, 'dep-arch');

    const fallbackOnlyChild = mkTask({
      id: 'child-wait-2',
      title: 'Fallback depends_on archived check',
      status: 'todo',
      depends_on: ['dep-arch'],
    });
    assert.equal(tasksMod.unresolvedPrereqsOf(fallbackOnlyChild, byId).length, 1);
    ac.abort();
  });

  it('10. publishes New task + topbar action in workbench.shell, hides inline button, and scopes mobile detail', async () => {
    const mockClient = {
      fetch: async () =>
        new Response(
          JSON.stringify({
            ok: true,
            store_id: 'default',
            tasks: [{ id: 't-1', title: 'Existing task', status: 'todo', priority: 2, version: 1, updated_at: Date.now() }],
            total: 1,
            next_cursor_ts: null,
            next_cursor_id: null,
            proposals: [],
            dag_epoch: 1,
          }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        ),
    };

    // Standalone mount keeps the inline button and emits zero topbar events.
    const standaloneHost = currentFakeDoc.createElement('div');
    const standaloneEvents: unknown[] = [];
    standaloneHost.addEventListener('imp-workbench-view-actions', (ev) => standaloneEvents.push(ev.detail));
    const standalone = makeCtx({ tab: 'global' });
    tasksMod.mountTasksBoard(standaloneHost as unknown as HTMLElement, standalone.ctx, { client: mockClient });
    await new Promise((r) => setTimeout(r, 20));
    const standaloneShell = standaloneHost.querySelector('.imp-tasks-shell');
    const standaloneBtn = standaloneHost.querySelector('.imp-tasks-new-btn');
    assert.equal(standaloneShell?.dataset['inShell'], 'false');
    assert.equal(standaloneBtn?.hidden, false);
    assert.equal(standaloneBtn?.dataset['action'], 'new-task');
    assert.equal(standaloneEvents.length, 0);
    standalone.ac.abort();

    // In-shell mount publishes canonical `[new-task]` topbar action (no search button) and hides the inline button.
    const resizeListeners = new Set<() => void>();
    const fakeWin = {
      innerWidth: 1440,
      addEventListener: (type: string, fn: () => void, opts?: { signal?: AbortSignal }) => {
        if (type !== 'resize') return;
        resizeListeners.add(fn);
        opts?.signal?.addEventListener('abort', () => resizeListeners.delete(fn), { once: true });
      },
      removeEventListener: (type: string, fn: () => void) => {
        if (type === 'resize') resizeListeners.delete(fn);
      },
    };
    const prevView = currentFakeDoc.defaultView;
    currentFakeDoc.defaultView = fakeWin;
    try {
      const wbShell = currentFakeDoc.createElement('div');
      wbShell.setAttribute('data-widget', 'workbench.shell');
      const slot = currentFakeDoc.createElement('div');
      wbShell.appendChild(slot);
      const events: Record<string, unknown>[] = [];
      wbShell.addEventListener('imp-workbench-view-actions', (ev) => {
        events.push(ev.detail as Record<string, unknown>);
      });

      const { ctx, ac, paramsSig } = makeCtx({ tab: 'global' });
      const handle = tasksMod.mountTasksBoard(slot as unknown as HTMLElement, ctx, { client: mockClient });
      await new Promise((r) => setTimeout(r, 20));
      await handle.refresh();
      handle.setTab('global');

      const boardShell = slot.querySelector('.imp-tasks-shell');
      const inlineBtn = slot.querySelector('.imp-tasks-new-btn');
      assert.equal(boardShell?.dataset['inShell'], 'true');
      assert.equal(inlineBtn?.hidden, true, 'inline button is hidden inside workbench.shell');
      assert.equal(inlineBtn?.dataset['action'], undefined, 'avoids duplicate [data-action="new-task"] in DOM');

      assert.equal(events.length, 1, 'deduplicates identical topbar action registrations across renders');
      const first = events[0]!;
      assert.equal(first['view'], 'tasks');
      const firstTabs = first['tabs'] as { value: string; items: Array<{ id: string; label: string }> };
      assert.equal(firstTabs.value, 'global');
      assert.deepEqual(firstTabs.items.map((i) => i.id), ['global', 'explore']);
      const regSig = first['signal'] as AbortSignal;
      assert.ok(regSig instanceof AbortSignal && !regSig.aborted);
      const actions = first['actions'] as Record<string, unknown>[];
      assert.deepEqual(actions.map((a) => a['id']), ['new-task']);
      const act = actions[0]!;
      assert.equal(act['id'], 'new-task');
      assert.equal(act['icon'], 'plus');
      assert.equal(act['action'], 'new-task');
      assert.equal(act['ariaLabel'], 'New task');
      assert.equal(act['title'], 'New task');
      assert.equal(act['hasPopup'], 'dialog');
      const onActivate = act['onActivate'] as (trigger: HTMLElement) => void;
      assert.equal(typeof onActivate, 'function');

      // Switching Explore <-> Global updates topbar tab value while keeping `[new-task]` & stable callback.
      handle.setTab('explore');
      const expActions = events.at(-1)!['actions'] as Record<string, unknown>[];
      assert.deepEqual(expActions.map((a) => a['id']), ['new-task']);
      assert.equal((events.at(-1)!['tabs'] as { value: string }).value, 'explore');
      assert.equal(expActions[0]!['onActivate'], onActivate);
      handle.setTab('global');
      const globalActions = events.at(-1)!['actions'] as Record<string, unknown>[];
      assert.deepEqual(globalActions.map((a) => a['id']), ['new-task']);
      assert.equal((events.at(-1)!['tabs'] as { value: string }).value, 'global');
      assert.equal(globalActions[0]!['onActivate'], onActivate);
      const baseCount = events.length;

      // Activating from the topbar button opens the create dialog, ignores the trigger arg, and focuses title.
      const triggerBtn = currentFakeDoc.createElement('button') as unknown as HTMLElement;
      onActivate(triggerBtn);
      await new Promise((r) => setTimeout(r, 35));
      const dlg = slot.querySelector('imp-dialog');
      const formInputs = slot.querySelector('.imp-tasks-create-form')?.querySelectorAll('input') ?? [];
      assert.equal(dlg?.open, true, 'topbar + opens create-task dialog');
      assert.equal(formInputs[2]?.value, '', 'trigger button must not leak into parent ID prefill');
      assert.equal(currentFakeDoc.activeElement, formInputs[0], 'title input receives focus');

      // Drilled container keeps `[filter, new-task]` and preserves parent ID prefill.
      paramsSig.value = { tab: 'global', focus: 'parent-1' };
      onActivate(triggerBtn);
      assert.equal(formInputs[2]?.value, 'parent-1');
      assert.equal(events.length, baseCount);

      // Desktop split detail keeps `[filter, new-task]` visible while the board remains side-by-side.
      paramsSig.value = { tab: 'global', task: 't-1' };
      assert.equal(events.length, baseCount);

      // Resizing into mobile detail (<768px) clears topbar actions while keeping inline button hidden.
      fakeWin.innerWidth = 443;
      for (const fn of [...resizeListeners]) fn();
      assert.equal(events.length, baseCount + 1);
      assert.deepEqual(events[baseCount]?.['actions'], []);
      assert.equal(events[baseCount]?.['tabs'], null);
      assert.equal(inlineBtn?.hidden, true);

      // Returning to mobile list restores `[new-task]` with a stable `+` callback reference.
      paramsSig.value = { tab: 'global', task: '' };
      assert.equal(events.length, baseCount + 2);
      const restoredActions = events[baseCount + 1]?.['actions'] as Record<string, unknown>[];
      assert.deepEqual(restoredActions.map((a) => a['id']), ['new-task']);
      assert.equal(restoredActions[0]?.['onActivate'], onActivate);

      // Entering mobile detail alongside an archived status switch clears immediately without waiting on fetch.
      paramsSig.value = { tab: 'global', task: 't-1', status: 'archived' };
      assert.equal(events.length, baseCount + 3);
      assert.deepEqual(events[baseCount + 2]?.['actions'], []);

      ac.abort();
      assert.equal(regSig.aborted, true, 'dispose aborts registered topbar signal');
      assert.equal(resizeListeners.size, 0, 'dispose removes resize listener');
    } finally {
      currentFakeDoc.defaultView = prevView;
    }
  });

  it('11. builds live task filter shortcuts, applies toggles, and filters Attention + terminal queries', () => {
    const tasks = [
      mkTask({
        id: 't-wait',
        title: 'Approve rollout',
        status: 'needs_decision',
        channel: 'ops',
        waiting_on: [{ kind: 'human', target: 'alice', since_ms: 1_000 }],
      }),
      mkTask({ id: 't-ip', title: 'Build filter', status: 'in_progress', channel: 'ops' }),
      mkTask({ id: 't-rev', title: 'Review patch', status: 'in_review', channel: 'ui' }),
      mkTask({ id: 't-app', title: 'Ready to land', status: 'approved', channel: 'ui' }),
      mkTask({ id: 't-blk', title: 'External wait', status: 'blocked', blocked_kind: 'external', channel: 'ops' }),
      mkTask({ id: 't-done', title: 'Shipped item', status: 'done', channel: 'ops' }),
      mkTask({ id: 't-arch', title: 'Old archived', status: 'archived', channel: 'ops' }),
    ];
    const proposals: import('../tasks_model.js').TaskProposal[] = [
      {
        id: 'p-1',
        title: 'Group UI filters',
        rule: 'area',
        score: 0.8,
        area: 'ui',
        member_ids: ['t-rev'],
        members: [{ id: 't-rev', exists: true, title: 'Review patch', status: 'in_review' }],
        updated_at: 1_000,
        node_version: 1,
      },
    ];
    const queue = tasksMod.buildNeedsYou(tasks, { proposals, viewerHandle: 'alice' });
    const shortcuts = tasksMod.buildTaskFilterShortcuts(tasks, queue, {
      tab: 'global',
      scope: '',
      status: 'in_progress',
      filter: '',
      q: '',
    });
    const byId = new Map(shortcuts.map((s) => [s.id, s]));
    assert.equal(byId.get('needs_you')?.count, 3);
    assert.equal(byId.get('needs_you')?.active, false);
    assert.equal(byId.get('reason:decision')?.count, 1);
    assert.equal(byId.get('reason:triage')?.count, 1);
    assert.equal(byId.get('reason:stalled')?.count, 1);
    assert.equal(byId.get('scope:waiting:me')?.count, 1);
    assert.equal(byId.get('status:in_progress')?.count, 1);
    assert.equal(byId.get('status:in_progress')?.active, true);
    assert.equal(byId.get('status:in_review')?.count, 1);
    assert.equal(byId.get('status:approved')?.count, 1);
    assert.equal(byId.get('status:blocked')?.count, 1);
    assert.equal(byId.get('status:todo'), undefined, 'empty optional status stays hidden');
    assert.equal(byId.get('status:done')?.count, 1);
    assert.equal(byId.get('status:archived')?.count, 1);
    assert.equal(byId.get('scope:channel:ops')?.count, 3);
    assert.equal(byId.get('scope:channel:ui')?.count, 2);

    // Single scope covering 100% of open tasks is omitted unless actively selected.
    const singleScope = [mkTask({ id: 's-1', status: 'in_progress', channel: 'ops' })];
    const singleQueue = tasksMod.buildNeedsYou(singleScope);
    const singleSc = tasksMod.buildTaskFilterShortcuts(singleScope, singleQueue, {
      tab: 'global', scope: '', status: '', filter: '', q: '',
    });
    assert.equal(singleSc.some((s) => s.id === 'scope:channel:ops'), false);
    assert.equal(singleSc.find((s) => s.id === 'status:done')?.count, undefined);
    const deepSc = tasksMod.buildTaskFilterShortcuts(singleScope, singleQueue, {
      tab: 'global', scope: 'area:core', status: 'needs_decision', filter: '', q: '',
    });
    assert.equal(deepSc.find((s) => s.id === 'scope:area:core')?.active, true);
    assert.equal(deepSc.find((s) => s.id === 'status:needs_decision')?.active, true);

    // Toggle transitions keep status/scope mutually exclusive within each axis and compose with q & filter.
    const s1 = tasksMod.applyTaskFilterShortcutToggle(
      { tab: 'global', scope: '', status: '', filter: '', q: 'filter' },
      'status:in_progress',
      true,
    );
    assert.deepEqual(s1, { tab: 'global', scope: '', status: 'in_progress', filter: '', q: 'filter' });
    const s2 = tasksMod.applyTaskFilterShortcutToggle(s1, 'scope:channel:ops', true);
    assert.deepEqual(s2, { tab: 'global', scope: 'channel:ops', status: 'in_progress', filter: '', q: 'filter' });
    const s3 = tasksMod.applyTaskFilterShortcutToggle(s2, 'status:blocked', true);
    assert.deepEqual(s3, { tab: 'global', scope: 'channel:ops', status: 'blocked', filter: '', q: 'filter' });
    const s4 = tasksMod.applyTaskFilterShortcutToggle(s3, 'needs_you', true);
    assert.deepEqual(s4, { tab: 'global', scope: 'channel:ops', status: '', filter: 'needs_you', q: 'filter' });
    const s5 = tasksMod.applyTaskFilterShortcutToggle(s4, 'needs_you', false);
    assert.deepEqual(s5, { tab: 'global', scope: 'channel:ops', status: '', filter: '', q: 'filter' });
    assert.equal(tasksMod.parseTasksBoardParams({ filter: 'waiting_on_me' }).filter, 'reason:decision,reason:review');

    // Needs You query filtering & terminal fetch predicate.
    const filteredQ = tasksMod.filterNeedsYou(queue, { scope: '', status: '', filter: '', q: 'area:ui' }, 'alice');
    assert.equal(filteredQ.decision.length, 0);
    assert.deepEqual(filteredQ.triage.map((e) => e.key), ['proposal:p-1']);
    assert.equal(tasksMod.needsTerminalTaskFetch('done'), true);
    assert.equal(tasksMod.needsTerminalTaskFetch('archived'), true);
    assert.equal(tasksMod.needsTerminalTaskFetch('', 'status:done foo'), true);
    assert.equal(tasksMod.needsTerminalTaskFetch('', '', 'stage:done'), true);
    assert.equal(tasksMod.needsTerminalTaskFetch('in_progress', 'done'), false);
    assert.equal(tasksMod.matchesTaskFilter(tasks[6]!, { scope: '', status: '', q: '' }), false);
    assert.equal(tasksMod.matchesTaskFilter(tasks[6]!, { scope: '', status: '', q: 'status:archived' }), true);
  });

  it('12. replaces inline header/filter with topbar [filter, new-task], dismisses on shortcut, syncs URL & live SSE', async () => {
    const wbShell = currentFakeDoc.createElement('div');
    wbShell.setAttribute('data-widget', 'workbench.shell');
    const hostEl = currentFakeDoc.createElement('div');
    wbShell.appendChild(hostEl);
    const events: Record<string, unknown>[] = [];
    wbShell.addEventListener('imp-workbench-view-actions', (ev) => {
      events.push(ev.detail as Record<string, unknown>);
    });

    let activeTasks: Record<string, unknown>[] = [
      { id: 't-1', title: 'Alpha build', status: 'in_progress', priority: 1, updated_at: 100 },
      { id: 't-2', title: 'Beta review', status: 'in_review', priority: 2, updated_at: 200 },
    ];
    let doneTasks: Record<string, unknown>[] = [
      { id: 't-3', title: 'Gamma shipped', status: 'done', priority: 2, updated_at: 300 },
    ];
    const requestedUrls: string[] = [];
    const mockClient = {
      fetch: async (url: string) => {
        requestedUrls.push(url);
        if (url.includes('/summary')) {
          return new Response(
            JSON.stringify({ ok: true, count: 0, hidden: true, preset: 'needs_decision', default_tab: 'auto' }),
            { status: 200, headers: { 'content-type': 'application/json' } },
          );
        }
        const rows = url.includes('include_archived=true') ? [...activeTasks, ...doneTasks] : activeTasks;
        return new Response(
          JSON.stringify({
            ok: true,
            store_id: 'default',
            tasks: rows,
            total: rows.length,
            next_cursor_ts: null,
            next_cursor_id: null,
            proposals: [],
            dag_epoch: 1,
          }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      },
    };

    const { ctx, paramsSig, syncSig, ac } = makeCtx({ view: 'tasks' });
    const navCalls: { next: Record<string, unknown>; replace: boolean }[] = [];
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, {
      client: mockClient,
      navigate: (next, opts) => {
        navCalls.push({ next: { ...next }, replace: Boolean(opts?.replace) });
        const merged: Record<string, unknown> = { ...paramsSig.peek(), ...next };
        for (const [k, v] of Object.entries(merged)) {
          if (v === '' || (k === 'status' && v === 'all')) delete merged[k];
        }
        paramsSig.value = merged;
      },
    });
    await new Promise((r) => setTimeout(r, 25));

    // Inline header, tabs, scope pills, and raw filter <select> are completely removed; rows sit right under topbar.
    assert.equal(hostEl.querySelector('.imp-tasks-header'), null);
    assert.equal(hostEl.querySelector('imp-tabs'), null);
    assert.equal(hostEl.querySelector('.imp-tasks-scope-pills'), null);
    assert.equal(hostEl.querySelector('.imp-tasks-status-filter'), null);
    const filterBar = hostEl.querySelector('.imp-tasks-filter-bar')!;
    const filterBox = hostEl.querySelector('imp-filter-box') as unknown as import('@imp/components/filter_box').ImpFilterBox;
    const inlineNewBtn = hostEl.querySelector('.imp-tasks-new-btn')!;
    assert.ok(filterBar && filterBox && inlineNewBtn);
    assert.equal(filterBar.querySelectorAll('select').length, 0);
    assert.equal(filterBar.hidden, true, 'filter bar starts collapsed in shell');
    assert.equal(filterBox.open, false);
    assert.equal(inlineNewBtn.hidden, true, 'inline + New Task stays hidden in shell');

    const latestActions = () => (events.at(-1)!['actions'] as Record<string, unknown>[]);
    assert.deepEqual(latestActions().map((a) => a['id']), ['new-task']);
    const [addAct] = latestActions();
    assert.equal(addAct!['icon'], 'plus');
    assert.equal(addAct!['ariaLabel'], 'New task');
    assert.equal(addAct!['hasPopup'], 'dialog');
    const omniHelpers = await import('@imp/components/omnibox_helpers');
    const pageSrc = omniHelpers.findPageSearch(hostEl.querySelector('.imp-tasks-shell') as unknown as Element)!;
    assert.ok(pageSrc, 'tasks.board registers PageSearchSource for omnibox ?');
    assert.equal(pageSrc.filterActive?.peek(), false);

    // Toggle `In progress` shortcut (as driven by omnibox ?) -> applies, keeps docked bar collapsed & lights filterActive.
    filterBox.toggleShortcut('status:in_progress', true);
    assert.equal(filterBar.hidden, true, 'shortcut toggle keeps docked filter bar collapsed');
    assert.equal(filterBox.open, false);
    assert.equal(pageSrc.filterActive?.peek(), true, 'PageSearchSource filterActive stays lit');
    assert.deepEqual(latestActions().map((a) => a['id']), ['new-task']);
    assert.deepEqual(navCalls.at(-1), { next: { view: 'tasks', status: 'in_progress' }, replace: true });
    const cardIds = () => hostEl.querySelectorAll('article').map((a) => a.getAttribute('data-task-id'));
    assert.deepEqual(cardIds(), ['t-1']);

    // Compose free-text query with active shortcut via PageSearchSource.applyFilter (docked bar stays collapsed).
    pageSrc.applyFilter!('Alpha');
    assert.equal(filterBar.hidden, true, 'applying filter keeps docked bar collapsed in shell');
    assert.deepEqual(cardIds(), ['t-1']);
    assert.equal(paramsSig.peek()['q'], 'Alpha');
    assert.equal(paramsSig.peek()['status'], 'in_progress');

    // Unchanged SSE refresh preserves existing card DOM node & filterBox identity.
    const firstCard = hostEl.querySelector('article');
    syncSig.value = { ...syncSig.peek(), lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 200));
    assert.equal(hostEl.querySelector('article'), firstCard, 'unchanged SSE refresh preserves card DOM');
    assert.equal(hostEl.querySelector('imp-filter-box'), filterBox as unknown as FakeElement);

    // Live SSE status transition moves t-1 out of in_progress -> updates counts & shows calm empty state with Clear.
    activeTasks = [
      { id: 't-1', title: 'Alpha build', status: 'in_review', priority: 1, updated_at: 400 },
      { id: 't-2', title: 'Beta review', status: 'in_review', priority: 2, updated_at: 200 },
    ];
    syncSig.value = { ...syncSig.peek(), lastSeq: 3 };
    await new Promise((r) => setTimeout(r, 200));
    assert.deepEqual(cardIds(), []);
    assert.equal(filterBox.shortcuts.find((s) => s.id === 'status:in_progress')?.count, undefined);
    assert.equal(filterBox.shortcuts.find((s) => s.id === 'status:in_review')?.count, 2);
    assert.equal(pageSrc.filterActive?.peek(), true, 'active filter stays engaged at 0 matches');
    const clearBtn = hostEl.querySelectorAll('imp-button').find((b) => b.textContent === 'Clear filters');
    assert.ok(clearBtn, 'expected filtered-empty Clear filters button');
    clearBtn.click();
    assert.equal(filterBar.hidden, true);
    assert.equal(filterBox.value, '');
    assert.equal(pageSrc.filterActive?.peek(), false);
    assert.deepEqual(cardIds(), ['t-1', 't-2']);

    // Selecting `Done` fetches include_archived=true, shows live done count, and expands Achieved.
    filterBox.toggleShortcut('status:done', true);
    await new Promise((r) => setTimeout(r, 25));
    assert.ok(requestedUrls.some((u) => u.includes('view=all') && u.includes('include_archived=true')));
    assert.deepEqual(cardIds(), ['t-3']);
    assert.equal(hostEl.querySelector('.imp-tasks-achieved')?.open, true);
    assert.equal(filterBox.shortcuts.find((s) => s.id === 'status:done')?.count, 1);
    assert.equal(filterBox.shortcuts.find((s) => s.id === 'status:in_review')?.count, 2);

    // Clearing via PageSearchSource.clearFilter resets filterActive while keeping the docked box collapsed.
    pageSrc.clearFilter!();
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(filterBar.hidden, true);
    assert.equal(pageSrc.filterActive?.peek(), false);

    // Legacy ?tab=attention redirects to ?tab=global via replace; ?filter=needs_you lights filterActive with box collapsed.
    paramsSig.value = { view: 'tasks', tab: 'attention' };
    assert.equal(board.getActiveTab(), 'global');
    assert.deepEqual(navCalls.at(-1), { next: { view: 'tasks', tab: 'global' }, replace: true });
    assert.equal(filterBar.hidden, true, 'legacy ?tab=attention keeps docked filter box collapsed in shell');
    assert.equal(filterBox.open, false);
    paramsSig.value = { view: 'tasks', tab: 'global', filter: 'needs_you' };
    assert.equal(pageSrc.filterActive?.peek(), true);
    assert.equal(filterBox.open, false);
    paramsSig.value = { view: 'tasks' };
    assert.equal(board.getActiveTab(), 'global');
    assert.equal(filterBar.hidden, true);
    assert.equal(pageSrc.filterActive?.peek(), false);

    // Tab round-trip with an active shortcut and external clear keep the docked filter box collapsed (task-220).
    filterBox.toggleShortcut('status:in_review', true);
    assert.equal(filterBar.hidden, true);
    assert.equal(pageSrc.filterActive?.peek(), true);
    paramsSig.value = { view: 'chat' };
    assert.equal(filterBar.hidden, true);
    assert.deepEqual(latestActions(), []);
    paramsSig.value = { view: 'tasks', status: 'in_review' };
    assert.equal(filterBar.hidden, true, 'returning to Tasks with active filter keeps docked box hidden');
    assert.equal(filterBox.open, false);
    assert.equal(pageSrc.filterActive?.peek(), true);
    assert.equal(filterBox.clear('button'), true);
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(filterBar.hidden, true, 'external clear on hidden box must not pop it open');
    assert.equal(pageSrc.filterActive?.peek(), false);

    // Leaving Tasks clears topbar actions; returning restores `[new-task]`.
    paramsSig.value = { view: 'chat' };
    assert.equal(filterBar.hidden, true);
    assert.deepEqual(latestActions(), []);
    paramsSig.value = { view: 'tasks' };
    assert.equal(filterBar.hidden, true);
    assert.deepEqual(latestActions().map((a) => a['id']), ['new-task']);

    // Topbar `+` opens the create dialog.
    const dlg = hostEl.querySelector('imp-dialog')!;
    (latestActions()[0]!['onActivate'] as () => void)();
    assert.equal(dlg.open, true);

    // Mobile full-screen task detail clears topbar actions while keeping filter state intact.
    const syncEvents: Record<string, unknown>[] = [];
    const syncWrap = currentFakeDoc.createElement('div');
    wbShell.appendChild(syncWrap);
    syncWrap.addEventListener('imp-workbench-view-actions', (ev) => {
      ev.stopPropagation();
      syncEvents.push(ev.detail as Record<string, unknown>);
    });
    const syncBar = currentFakeDoc.createElement('div');
    const syncAdd = currentFakeDoc.createElement('button');
    const syncBox = currentFakeDoc.createElement('imp-filter-box') as unknown as import('@imp/components/filter_box').ImpFilterBox;
    const sync = boardMod.createTasksTopbarSync({
      wrap: syncWrap as unknown as HTMLElement,
      bar: syncBar as unknown as HTMLElement,
      addBtn: syncAdd as unknown as HTMLElement,
      filterBox: syncBox,
      signal: ac.signal,
      isActive: () => true,
      onAdd: () => {},
    });
    assert.equal(sync.sync({ inTasks: true, hideTrigger: false }), false);
    assert.deepEqual((syncEvents.at(-1)!['actions'] as Record<string, unknown>[]).map((a) => a['id']), ['new-task']);
    assert.equal(sync.sync({ inTasks: true, hideTrigger: true }), false);
    assert.deepEqual(syncEvents.at(-1)!['actions'], []);

    // Standalone (outside workbench.shell) keeps inline filter bar and + New Task visible.
    const soloHost = currentFakeDoc.createElement('div');
    const soloCtx = makeCtx({ view: 'tasks' });
    tasksMod.mountTasksBoard(soloHost as unknown as HTMLElement, soloCtx.ctx, { client: mockClient });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(soloHost.querySelector('.imp-tasks-filter-bar')?.hidden, false);
    assert.equal(soloHost.querySelector('.imp-tasks-new-btn')?.hidden, false);
    assert.equal(soloHost.querySelector('.imp-tasks-new-btn')?.dataset['action'], 'new-task');

    // Dead inline header/filter CSS selectors are removed.
    const css = readFileSync(resolve(TASKS_UI, 'tasks.css'), 'utf8');
    for (const dead of ['.imp-tasks-header', '.imp-tasks-title', '.imp-tasks-status-strip', '.imp-tasks-scope-pills', '.imp-tasks-search-box']) {
      assert.equal(css.includes(dead), false, `expected dead CSS selector ${dead} removed`);
    }

    soloCtx.ac.abort();
    ac.abort();
  });

  it('13. resolves exact concrete principals, differentiates human/role/external, and parses inline @mentions safely', () => {
    const handles = [
      'lead-f-2db5ef',
      'worker-task-142-a4',
      'reviewer-task-162',
      'pm-01a29bbc-c311-728e-82ac-3c5eadad9c14',
      'worker.v2_1-a3',
    ];
    for (const h of handles) {
      const target = tasksMod.resolveTaskProfileTarget(`agent:${h}`);
      assert.deepEqual(target, { kind: 'agent', id: h });
      assert.equal(tasksMod.taskProfileHref(target!), `/?view=agents&agent=${encodeURIComponent(h)}`);
      assert.deepEqual(tasksMod.taskProfileRoute(target!), { view: 'agents', agent: h, human: '', focus: '' });
    }

    const pCtx = tasksMod.collectTaskProfileContext({
      viewerHandle: 'alice',
      actors: [
        { id: 'human:sam', tags: ['actor', 'human'] },
        { id: 'agent:lead-f-2db5ef', tags: ['actor', 'agent'] },
      ],
    });
    assert.deepEqual(tasksMod.resolveTaskProfileTarget('human:sam', undefined, pCtx), { kind: 'human', id: 'sam' });
    assert.equal(tasksMod.taskProfileHref({ kind: 'human', id: 'sam' }), '/?view=agents&human=sam');
    assert.deepEqual(tasksMod.resolveTaskProfileTarget('@sam', undefined, pCtx), { kind: 'human', id: 'sam' });
    assert.deepEqual(tasksMod.resolveTaskProfileTarget('human:owner', undefined, pCtx), { kind: 'human', id: 'alice' });
    assert.deepEqual(tasksMod.resolveTaskProfileTarget('@alice', undefined, pCtx), { kind: 'human', id: 'alice' });
    for (const inert of ['role:reviewer', '@role:lead', 'external:ci', '@external:gh', 'system', 'store', 'unknown', 'node:t-1']) {
      assert.equal(tasksMod.resolveTaskProfileTarget(inert, undefined, pCtx), null, `${inert} must not resolve to a profile`);
    }

    // Dispatched/working instance wins over generic owner; reviewer wins when in_review.
    const inProg = mkTask({ id: 'p-1', status: 'in_progress', owner: 'agent:lead', dispatched_worker: 'worker-task-142-a4' });
    assert.equal(tasksMod.resolveTaskAssignee(inProg), 'worker-task-142-a4');
    const inRev = mkTask({
      id: 'p-2',
      status: 'in_review',
      owner: 'agent:lead',
      dispatched_worker: 'worker-task-142-a4',
      dispatched_reviewer: 'reviewer-task-162',
    });
    assert.equal(tasksMod.resolveTaskAssignee(inRev), 'reviewer-task-162');
    const viaOverlay = mkTask({ id: 'p-3', status: 'in_progress', owner: 'agent:lead' });
    assert.equal(
      tasksMod.resolveTaskAssignee(viaOverlay, { body: { dispatched_worker: 'worker-task-162' } }),
      'worker-task-162',
    );
    assert.equal(
      tasksMod.resolveTaskAssignee(viaOverlay, { workingOn: ['agent:lead-f-2db5ef'] }),
      'agent:lead-f-2db5ef',
    );

    // Inline @mention linkification handles punctuation & skips emails, URLs, and code spans/blocks.
    const el = currentFakeDoc.createElement('p');
    const prose = [
      'Ping @lead-f-2db5ef, (@worker-task-142-a4), @pm-01a29bbc-c311-728e-82ac-3c5eadad9c14. and @worker.v2_1-a3!',
      'Also @sam, @human:pat, @role:reviewer, @external:ci, @system.',
      'Skip user@example.com, https://example.com/@url-agent, https://example.com/a,@url-two, mailto:a@b.com.',
      'Skip `@inline-code` and ``@double-code`` and waiting:@filter-tok.',
      '```ts',
      'const x = "@fenced-backtick";',
      '```',
      '~~~',
      '@fenced-tilde',
      '~~~',
    ].join('\n');
    const opened: string[] = [];
    const opts = {
      onOpenProfile: (t: { kind: string; id: string }) => opened.push(`${t.kind}:${t.id}`),
      getProfileContext: () => pCtx,
    };
    assert.equal(tasksMod.setTaskMentionText(el as unknown as HTMLElement, prose, opts), true);
    assert.equal(el.textContent, prose);
    const links = el.querySelectorAll('a');
    assert.deepEqual(
      links.map((a) => [a.textContent, a.getAttribute('href')]),
      [
        ['@lead-f-2db5ef', '/?view=agents&agent=lead-f-2db5ef'],
        ['@worker-task-142-a4', '/?view=agents&agent=worker-task-142-a4'],
        ['@pm-01a29bbc-c311-728e-82ac-3c5eadad9c14', '/?view=agents&agent=pm-01a29bbc-c311-728e-82ac-3c5eadad9c14'],
        ['@worker.v2_1-a3', '/?view=agents&agent=worker.v2_1-a3'],
        ['@sam', '/?view=agents&human=sam'],
        ['@human:pat', '/?view=agents&human=pat'],
      ],
    );

    // In-place update preserves the exact <a> nodes when link signature is unchanged.
    assert.equal(tasksMod.setTaskMentionText(el as unknown as HTMLElement, prose, opts), false);
    assert.equal(el.querySelectorAll('a')[0], links[0]);
    const updatedProse = prose.replace('Ping ', 'Updated: ');
    assert.equal(tasksMod.setTaskMentionText(el as unknown as HTMLElement, updatedProse, opts), true);
    assert.equal(el.querySelectorAll('a')[0], links[0]);
    assert.equal(el.textContent, updatedProse);

    // Waiting badges differentiate agent / human / role / external (including prefixed targets).
    const wAgent = tasksMod.createTaskWaitingBadge(
      currentFakeDoc as unknown as Document,
      { kind: 'agent', target: 'agent:lead-f-2db5ef' },
      opts,
    ) as unknown as FakeElement;
    assert.equal(wAgent.tagName, 'A');
    assert.equal(wAgent.textContent, 'Waiting on @lead-f-2db5ef');
    assert.equal(wAgent.getAttribute('href'), '/?view=agents&agent=lead-f-2db5ef');

    const wHuman = tasksMod.createTaskWaitingBadge(
      currentFakeDoc as unknown as Document,
      { kind: 'agent', target: 'human:sam' },
      opts,
    ) as unknown as FakeElement;
    assert.equal(wHuman.tagName, 'A');
    assert.equal(wHuman.textContent, 'Waiting on @sam');
    assert.equal(wHuman.getAttribute('href'), '/?view=agents&human=sam');

    const wSelf = tasksMod.createTaskWaitingBadge(
      currentFakeDoc as unknown as Document,
      { kind: 'human', target: 'human:alice' },
      opts,
    ) as unknown as FakeElement;
    assert.equal(wSelf.tagName, 'A');
    assert.equal(wSelf.textContent, 'Waiting on you');
    assert.equal(wSelf.getAttribute('href'), '/?view=agents&human=alice');

    const wRole = tasksMod.createTaskWaitingBadge(
      currentFakeDoc as unknown as Document,
      { kind: 'agent', target: 'role:reviewer' },
      opts,
    ) as unknown as FakeElement;
    assert.equal(wRole.tagName, 'IMP-BADGE');
    assert.equal(wRole.textContent, 'Waiting on role:reviewer');
    assert.equal(wRole.querySelectorAll('a').length, 0);

    const wExt = tasksMod.createTaskWaitingBadge(
      currentFakeDoc as unknown as Document,
      { kind: 'external', target: 'external:ci' },
      opts,
    ) as unknown as FakeElement;
    assert.equal(wExt.tagName, 'IMP-BADGE');
    assert.equal(wExt.querySelectorAll('a').length, 0);

    const wExtPrefixed = tasksMod.createTaskWaitingBadge(
      currentFakeDoc as unknown as Document,
      { kind: 'external', target: 'agent:not-an-agent' },
      opts,
    ) as unknown as FakeElement;
    assert.equal(wExtPrefixed.tagName, 'IMP-BADGE');
  });

  it('14. renders clickable, isolated @agent/@human links in board & detail and preserves DOM across SSE updates', async () => {
    const now = 1_700_000_000_000;
    let activeForm = 'Reviewing with @pm-01a29bbc-c311 (1/2)';
    const makeBoardTask = () => ({
      id: 't-link',
      title: 'Handoff from @lead-f-2db5ef to `@skip`',
      summary: 'Coordinate with @sam and dev@example.com',
      description: 'See https://example.com/@nope and ask @worker.v2_1-a3.',
      status: 'in_progress',
      priority: 1,
      owner: 'agent:lead',
      reviewers: ['agent:reviewer-task-162', 'role:reviewer'],
      active_form: activeForm,
      steps: ['[x] Check with @lead-f-2db5ef'],
      is_container: false,
      tags: ['area:ui'],
      version: 2,
      updated_at: now,
      children_ids: [],
      depends_on: [],
      derived_from: [],
      origins: [
        { handle: 'node:msg-1', id: 'msg-1', exists: true, deleted: false, title: 'Request', author: 'human:sam', text: 'Ask @worker-task-142-a4' },
      ],
      prerequisites: [],
      decision: {
        id: 'd-1',
        kind: 'question',
        question: 'Approve patch from @worker-task-142-a4?',
        options: ['Approve'],
        requested_by: 'agent:lead-f-2db5ef',
        requested_at_ms: now,
      },
      decision_history: [
        { id: 'd-0', kind: 'question', question: 'Prior @lead-f-2db5ef', answer: 'Yes', resolved_by: 'human:sam', resolved_at_ms: now },
      ],
      waiting_on: [
        { kind: 'agent', target: 'agent:worker-task-142-a4' },
        { kind: 'human', target: 'human:sam' },
        { kind: 'role', target: 'role:reviewer' },
        { kind: 'external', target: 'external:ci' },
      ],
    });

    const storeNodes = new Map<string, { id: string; tags: string[]; body: Record<string, unknown> }>([
      ['t-link', { id: 't-link', tags: ['task'], body: { dispatched_worker: 'worker-task-162' } }],
      ['human:sam', { id: 'human:sam', tags: ['actor', 'human'], body: {} }],
    ]);
    const hostState = {
      node: (id: string) => reactive.signal(storeNodes.get(id)),
    };

    const client = {
      fetch: async (url: string) => {
        if (url.includes('/api/tasks/t-link')) {
          return new Response(
            JSON.stringify({
              ok: true,
              store_id: 'default',
              task: makeBoardTask(),
              children: [],
              ancestors: [],
              relates_to: [],
              readiness: { ready: true, unblocks_count: 0 },
              timeline: [
                {
                  seq: 1,
                  kind: 'task.updated',
                  actor: 'agent:worker-task-162',
                  created_at: now,
                  payload: { comment: 'Pinged @reviewer-task-162 and @sam' },
                },
                { seq: 2, kind: 'task.created', actor: 'system', created_at: now, payload: {} },
              ],
            }),
            { status: 200, headers: { 'content-type': 'application/json' } },
          );
        }
        return new Response(
          JSON.stringify({
            ok: true,
            store_id: 'default',
            tasks: [makeBoardTask()],
            total: 1,
            next_cursor_ts: null,
            next_cursor_id: null,
            proposals: [],
            dag_epoch: 1,
          }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      },
    };

    // Board: exact dispatched worker badge from Store overlay, clickable title mention without firing card/title click.
    const boardEl = currentFakeDoc.createElement('div');
    const boardCtx = makeCtx({ tab: 'global' });
    const navs: Record<string, unknown>[] = [];
    const board = tasksMod.mountTasksBoard(boardEl as unknown as HTMLElement, boardCtx.ctx, {
      client,
      state: hostState,
      getViewerUserName: () => 'alice',
      navigate: (next) => navs.push({ ...next }),
    });
    await new Promise((r) => setTimeout(r, 20));

    const card = boardEl.querySelector('[data-task-id="t-link"]')!;
    assert.ok(card);
    const parentHits: string[] = [];
    for (const evName of ['pointerdown', 'pointerup', 'click', 'dblclick', 'keydown', 'keyup']) {
      card.addEventListener(evName, () => parentHits.push(evName));
    }

    const titleControl = card.querySelector('.imp-tasks-card-title-btn')!;
    assert.equal(titleControl.tagName, 'SPAN', 'title containing <a> uses <span role="button"> for valid HTML');
    assert.equal(titleControl.getAttribute('role'), 'button');
    const titleLink = titleControl.querySelector('a')!;
    assert.equal(titleLink.textContent, '@lead-f-2db5ef');
    assert.equal(titleLink.getAttribute('href'), '/?view=agents&agent=lead-f-2db5ef');

    // Click/pointer/keyboard isolation + modifier click keeps native navigation.
    titleLink.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, cancelable: true }));
    titleLink.dispatchEvent(new FakeEvent('pointerup', { bubbles: true, cancelable: true }));
    titleLink.dispatchEvent(new FakeEvent('dblclick', { bubbles: true, cancelable: true }));
    const clickEv = new FakeEvent('click', { bubbles: true, cancelable: true, button: 0 });
    titleLink.dispatchEvent(clickEv);
    assert.equal(clickEv.defaultPrevented, true);
    const enterEv = new FakeEvent('keydown', { bubbles: true, cancelable: true, key: 'Enter' });
    titleLink.dispatchEvent(enterEv);
    assert.equal(enterEv.defaultPrevented, true);
    const spaceEv = new FakeEvent('keydown', { bubbles: true, cancelable: true, key: ' ' });
    titleLink.dispatchEvent(spaceEv);
    assert.equal(spaceEv.defaultPrevented, true);
    titleLink.dispatchEvent(new FakeEvent('keyup', { bubbles: true, cancelable: true, key: ' ' }));
    const metaEv = new FakeEvent('click', { bubbles: true, cancelable: true, button: 0, metaKey: true });
    titleLink.dispatchEvent(metaEv);
    assert.equal(metaEv.defaultPrevented, false, 'Meta-click preserves native new-tab navigation');
    assert.deepEqual(parentHits, [], 'parent card handlers must not fire');
    assert.deepEqual(navs, [
      { view: 'agents', agent: 'lead-f-2db5ef', human: '', focus: '' },
      { view: 'agents', agent: 'lead-f-2db5ef', human: '', focus: '' },
      { view: 'agents', agent: 'lead-f-2db5ef', human: '', focus: '' },
    ]);

    // Board badges: @worker-task-162 (preferred over agent:lead), Waiting on @worker-task-142-a4, Waiting on @sam; role/external inert.
    const badgeLinks = card.querySelectorAll('.imp-tasks-principal-badge');
    assert.deepEqual(
      badgeLinks.map((a) => [a.textContent, a.getAttribute('href')]),
      [
        ['@worker-task-162', '/?view=agents&agent=worker-task-162'],
        ['Waiting on @worker-task-142-a4', '/?view=agents&agent=worker-task-142-a4'],
        ['Waiting on @sam', '/?view=agents&human=sam'],
      ],
    );
    badgeLinks[2]!.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, button: 0 }));
    assert.deepEqual(navs.at(-1), { view: 'agents', agent: '', human: 'sam', focus: '' });

    // SSE refresh with unchanged payload keeps section, card, and <a> nodes; active_form edit keeps card & <a> node.
    const sectionBefore = boardEl.querySelector('.imp-tasks-section');
    const subLinkBefore = card.querySelector('.imp-tasks-card-sub')!.querySelector('a')!;
    assert.equal(subLinkBefore.getAttribute('href'), '/?view=agents&agent=pm-01a29bbc-c311');
    await board.refresh();
    assert.equal(boardEl.querySelector('.imp-tasks-section'), sectionBefore);
    assert.equal(boardEl.querySelector('[data-task-id="t-link"]'), card);
    activeForm = 'Reviewing with @pm-01a29bbc-c311 (2/2)';
    await board.refresh();
    assert.equal(boardEl.querySelector('[data-task-id="t-link"]'), card);
    assert.equal(card.querySelector('.imp-tasks-card-sub')!.querySelector('a'), subLinkBefore);
    assert.equal(card.querySelector('.imp-tasks-card-sub')!.textContent, activeForm);
    boardCtx.ac.abort();

    // Detail: worker/owner/reviewer meta, decision, summary/description, waiting, steps, origin, history/timeline + workbench.navigate fallback.
    const detailEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(detailEl);
    const detailCtx = makeCtx({ task: 't-link' });
    const detail = tasksMod.mountTasksDetail(detailEl as unknown as HTMLElement, detailCtx.ctx, {
      client,
      state: hostState,
      getViewerUserName: () => 'alice',
    });
    await detail.refresh();

    const metaRows = detailEl.querySelectorAll('.imp-tasks-meta-row').map((r) => [
      r.querySelector('.imp-tasks-meta-key')?.textContent,
      r.querySelector('.imp-tasks-meta-val')?.textContent,
    ]);
    assert.deepEqual(metaRows.slice(0, 3), [
      ['Worker', '@worker-task-162'],
      ['Owner', '@lead'],
      ['Reviewers', '@reviewer-task-162, role:reviewer'],
    ]);
    const detailAnchors = detailEl.querySelectorAll('a');
    const profileHrefs = new Set(
      detailAnchors
        .filter((a) => a.classList.contains('imp-tasks-principal-ref'))
        .map((a) => a.getAttribute('href')),
    );
    for (const expected of [
      '/?view=agents&agent=worker-task-162',
      '/?view=agents&agent=lead',
      '/?view=agents&agent=reviewer-task-162',
      '/?view=agents&agent=lead-f-2db5ef',
      '/?view=agents&agent=worker-task-142-a4',
      '/?view=agents&agent=pm-01a29bbc-c311',
      '/?view=agents&agent=worker.v2_1-a3',
      '/?view=agents&human=sam',
    ]) {
      assert.equal(profileHrefs.has(expected), true, `expected detail profile link ${expected}`);
    }
    for (const forbidden of ['skip', 'nope', 'example.com', 'system', 'role', 'external']) {
      assert.equal(
        [...profileHrefs].some((h) => (h ?? '').includes(forbidden)),
        false,
        `unexpected detail profile link containing ${forbidden}`,
      );
    }
    assert.deepEqual(
      detailAnchors
        .filter((a) => !a.classList.contains('imp-tasks-principal-ref'))
        .map((a) => a.getAttribute('href')),
      ['https://example.com/@nope'],
      'only the bare markdown URL autolink should render as a non-profile anchor',
    );
    assert.equal(
      detailEl.querySelector('.imp-tasks-list-md')?.querySelector('.imp-tasks-principal-ref')?.getAttribute('href'),
      '/?view=agents&agent=lead-f-2db5ef',
    );
    assert.equal(
      detailEl.querySelector('.imp-tasks-origin-text')?.querySelector('.imp-tasks-principal-ref')?.getAttribute('href'),
      '/?view=agents&agent=worker-task-142-a4',
    );

    const firstDetailAnchor = detailEl.querySelector('a')!;
    const replyInput = detailEl.querySelector('.imp-tasks-input')!;
    replyInput.value = 'draft reply';
    await detail.refresh();
    assert.equal(detailEl.querySelector('a'), firstDetailAnchor, 'unchanged detail refresh preserves <a> DOM node');
    assert.equal(detailEl.querySelector('.imp-tasks-input')?.value, 'draft reply', 'unchanged detail refresh preserves input draft');

    firstDetailAnchor.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, button: 0 }));
    assert.deepEqual(detailCtx.dispatches.at(-1), {
      cmd: 'workbench.navigate',
      args: { view: 'agents', agent: 'lead-f-2db5ef', human: '', focus: '' },
    });

    // Late Store actor lookup flips cached <imp-markdown> mention from agent to human.
    storeNodes.set('human:worker.v2_1-a3', { id: 'human:worker.v2_1-a3', tags: ['actor', 'human'], body: {} });
    await detail.refresh();
    assert.equal(
      detailEl.querySelectorAll('.imp-tasks-prose')[1]?.querySelector('.imp-tasks-principal-ref')?.getAttribute('href'),
      '/?view=agents&human=worker.v2_1-a3',
    );
    detailCtx.ac.abort();
    detailEl.remove();
  });

  it('15. renders <imp-select> for create priority & task detail status/priority, preserves open/focused menu on SSE, and guards Escape', async () => {
    let serverTask = {
      id: 't-sel-1',
      title: 'Initial title',
      status: 'approved',
      priority: 0,
      version: 3,
      tags: ['ui'],
    };
    const patches: Record<string, unknown>[] = [];
    const mockClient = {
      fetch: async (url: string, init?: RequestInit) => {
        if (init?.method === 'PATCH' && typeof init.body === 'string') {
          const body = JSON.parse(init.body) as Record<string, unknown>;
          patches.push(body);
          if (typeof body['status'] === 'string') serverTask = { ...serverTask, status: body['status'] };
          if (typeof body['priority'] === 'number') serverTask = { ...serverTask, priority: body['priority'] };
          serverTask = { ...serverTask, version: serverTask.version + 1 };
          return new Response(JSON.stringify({ ok: true, task: serverTask }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        if (url.includes('/t-sel-1')) {
          return new Response(
            JSON.stringify({ ok: true, store_id: 'default', task: serverTask, origins: [], history: [] }),
            { status: 200, headers: { 'content-type': 'application/json' } },
          );
        }
        return new Response(
          JSON.stringify({ ok: true, store_id: 'default', tasks: [serverTask], total: 1, proposals: [], dag_epoch: 1 }),
          { status: 200, headers: { 'content-type': 'application/json' } },
        );
      },
    };

    // Board renders 0 raw <select> and uses <imp-select> for New Task priority (P0..P4, default P2).
    const boardEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const bCtx = makeCtx({ tab: 'global' });
    tasksMod.mountTasksBoard(boardEl, bCtx.ctx, { client: mockClient });
    await new Promise((r) => setTimeout(r, 20));
    const fakeBoard = boardEl as unknown as FakeElement;
    assert.equal(fakeBoard.querySelectorAll('select').length, 0);
    const createPrioSel = fakeBoard.querySelector('imp-select[aria-label="Priority"]') as unknown as FakeElement & {
      selectValue: (v: string) => boolean;
      options: readonly { value: string; label: string }[];
    };
    assert.ok(createPrioSel, 'expected New Task priority <imp-select>');
    assert.equal(createPrioSel.parentElement?.tagName, 'DIV');
    assert.deepEqual(createPrioSel.options.map((o) => o.value), ['0', '1', '2', '3', '4']);
    assert.equal(createPrioSel.value, '2');
    assert.equal(createPrioSel.selectValue('1'), true);
    assert.equal(createPrioSel.value, '1');
    bCtx.ac.abort();

    // Detail pane uses persistent <imp-select> for status & priority (0 raw <select>).
    const detailEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const dCtx = makeCtx({ task: 't-sel-1' });
    let closedCount = 0;
    const handle = tasksMod.mountTasksDetail(
      detailEl,
      dCtx.ctx,
      { client: mockClient },
      { onClose: () => { closedCount += 1; } },
    );
    await new Promise((r) => setTimeout(r, 20));
    const fakeDetail = detailEl as unknown as FakeElement;
    const detailShell = fakeDetail.querySelector('.imp-tasks-detail')!;
    assert.ok(detailShell);
    assert.equal(fakeDetail.querySelectorAll('select').length, 0);
    type SelFake = FakeElement & { selectValue: (v: string) => boolean; show: () => void; hide: () => void };
    const statusSel = fakeDetail.querySelector('imp-select[aria-label="Task status"]') as unknown as SelFake;
    const prioSel = fakeDetail.querySelector('imp-select[aria-label="Task priority"]') as unknown as SelFake;
    assert.ok(statusSel && prioSel);
    assert.equal(statusSel.value, 'approved');
    assert.equal(prioSel.value, '0');
    assert.equal(patches.length, 0, 'initial programmatic value sync must not PATCH');

    // Open status dropdown -> SSE refresh defers re-render, keeping menu open & same DOM node.
    const origReplace = detailShell.replaceChildren.bind(detailShell);
    detailShell.replaceChildren = (...nodes: FakeElement[]) => {
      origReplace(...nodes);
      detailShell.scrollTop = 0;
    };
    detailShell.scrollTop = 180;
    statusSel.focus();
    statusSel.show();
    assert.equal(statusSel.open, true);
    serverTask = { ...serverTask, title: 'Updated via SSE', version: 4 };
    await handle.refresh();
    assert.equal(statusSel.open, true, 'open <imp-select> stays open across refresh');
    assert.equal(fakeDetail.querySelector('imp-select[aria-label="Task status"]'), statusSel);
    assert.equal(fakeDetail.textContent.includes('Initial title'), true, 're-render deferred while menu open');
    assert.equal(patches.length, 0);

    // Escape while dropdown is open/focused must NOT close the task detail pane.
    statusSel.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    assert.equal(closedCount, 0);

    // Closing the dropdown flushes the deferred SSE render and restores focus + scrollTop.
    statusSel.hide();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(fakeDetail.textContent.includes('Updated via SSE'), true);
    assert.equal(currentFakeDoc.activeElement, statusSel);
    assert.equal(detailShell.scrollTop, 180);
    assert.equal(fakeDetail.querySelector('imp-select[aria-label="Task status"]'), statusSel);
    assert.equal(patches.length, 0);

    // Committing status after a deferred SSE refresh uses the latest expected_version.
    statusSel.show();
    serverTask = { ...serverTask, version: 5 };
    await handle.refresh();
    statusSel.hide();
    assert.equal(statusSel.selectValue('done'), true);
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(patches.length, 1);
    assert.equal(patches[0]?.['status'], 'done');
    assert.equal(patches[0]?.['expected_version'], 5);

    // Committing priority sends PATCH with numeric priority.
    assert.equal(prioSel.selectValue('2'), true);
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(patches.length, 2);
    assert.equal(patches[1]?.['priority'], 2);
    assert.equal(patches[1]?.['expected_version'], 6);
    dCtx.ac.abort();
  });

  it('surfaces pending_approvals in Needs You (deduped, DOM-stable, XSS/bidi-safe) with one-tap actions, 409, error & sync removal', async () => {
    const now = Date.now();
    const mkApproval = (id: string, extra: Record<string, unknown> = {}) => ({
      id,
      node_version: 1,
      kind: 'tool_access_request',
      inbox_kind: 'tool_access_request',
      status: 'pending',
      agent: 'agent:worker-net',
      tool: 'run_shell_command',
      scope: 'net:api.example.com',
      action: 'net',
      target: 'api.example.com',
      domain: 'api.example.com',
      command: 'curl -fsSL https://api.example.com/v1',
      reason: 'Fetch <img src=x onerror=alert(1)>\u202E',
      ttl_secs: 1800,
      task_id: null,
      task_title: null,
      updated_ms: now - 1000,
      ...extra,
    });

    // Parser dedupes inbox_items overlapping pending_approvals.
    const parsed = tasksMod.parseTasksListResponse({
      ok: true,
      store_id: 'default',
      tasks: [],
      total: 0,
      pending_approvals: [mkApproval('ap-1'), mkApproval('ap-1')],
      inbox_items: [
        { id: 'ap-1', reason: 'decision', kind: 'tool_access_request', title: 'dup', ask: 'dup', one_way: true },
        { id: 'el-1', reason: 'decision', kind: 'elevation_request', title: 'Elevate', ask: 'Need admin', one_way: true },
      ],
      pending_tool_access_count: 1,
      dag_epoch: 1,
    })!;
    assert.equal(parsed.pending_approvals.length, 1);
    assert.equal(parsed.pending_tool_access_count, 1);
    assert.deepEqual(parsed.inbox_items.map((i) => i.id), ['el-1']);

    // Projection attaches to eligible non-terminal task, keeps review-bucket task's approval standalone.
    const revTask = mkTask({
      id: 't-rev',
      status: 'in_review',
      attention: { reason: 'review', ask: 'Review CL', unblocks_count: 0, since_ms: now, inline_actions: ['approve', 'decide', 'defer'] },
    });
    const buckets = tasksMod.buildNeedsYou([revTask], {
      pendingApprovals: [tasksMod.parseTaskPendingApproval(mkApproval('ap-rev', { task_id: 't-rev', task_title: 'Rev' }))!],
      nowMs: now,
    });
    assert.equal(buckets.review.length, 1);
    assert.equal(buckets.decision.length, 1);
    assert.equal(buckets.decision[0]?.kind, 'inbox');

    let serverApprovals: Array<Record<string, unknown>> = [
      mkApproval('ap-linked', { task_id: 't-net', task_title: 'Sync releases' }),
      mkApproval('ap-solo', { domain: 'solo.example.org', target: 'solo.example.org', scope: 'net:solo.example.org', ttl_secs: 7200, reason: 'Check mirror' }),
      mkApproval('ap-sse', { domain: 'sse.example.org', target: 'sse.example.org', scope: 'net:sse.example.org', ttl_secs: 600, reason: 'Ping' }),
    ];
    let failLinkedOnce = true;
    let extraTaskVersion = 1;
    const posts: Array<{ url: string; body: Record<string, unknown> }> = [];
    const client = {
      fetch: async (url: string, init?: RequestInit) => {
        const method = init?.method ?? 'GET';
        if (method === 'POST') {
          const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          posts.push({ url, body });
          if (url.includes('/ap-linked/respond') && failLinkedOnce) {
            failLinkedOnce = false;
            return new Response(JSON.stringify({ error: 'upstream timeout' }), { status: 503, headers: { 'content-type': 'application/json' } });
          }
          if (url.includes('/ap-solo/respond')) {
            serverApprovals = serverApprovals.filter((a) => a['id'] !== 'ap-solo');
            return new Response(JSON.stringify({ error: 'already resolved' }), { status: 409, headers: { 'content-type': 'application/json' } });
          }
          if (url.includes('/ap-linked/respond')) {
            serverApprovals = serverApprovals.filter((a) => a['id'] !== 'ap-linked');
            return new Response(JSON.stringify({ ok: true, item: { ...mkApproval('ap-linked'), status: 'approved', decision: body['decision'] } }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
        }
        if (url.includes('/api/tasks/summary')) {
          return new Response(JSON.stringify({
            ok: true, preset: 'needs_decision', count: serverApprovals.length, hidden: serverApprovals.length === 0,
            pending_tool_access_count: serverApprovals.length,
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        const hasLinked = serverApprovals.some((a) => a['id'] === 'ap-linked');
        return new Response(JSON.stringify({
          ok: true,
          store_id: 'default',
          tasks: [
            {
              id: 't-net',
              title: 'Sync releases',
              status: 'in_progress',
              priority: 1,
              version: 1,
              updated_at: now - 2000,
              attention: hasLinked
                ? { reason: 'decision', ask: 'Network access: api.example.com', unblocks_count: 0, since_ms: now - 1000, inline_actions: ['allow_once', 'allow_session', 'deny'] }
                : null,
            },
            { id: 't-other', title: `Other v${extraTaskVersion}`, status: 'in_progress', priority: 2, version: extraTaskVersion, updated_at: now - 500, attention: null },
          ],
          total: 2,
          proposals: [],
          triage_items: [],
          inbox_items: [],
          pending_approvals: serverApprovals,
          pending_tool_access_count: serverApprovals.length,
          dag_epoch: extraTaskVersion,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };

    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, ac, syncSig } = makeCtx({ tab: 'global' });
    tasksMod.mountTasksBoard(hostEl, ctx, { client, getViewerUserName: () => 'alice' });
    await new Promise((r) => setTimeout(r, 30));

    const fakeHost = hostEl as unknown as FakeElement;
    const linkedBlock = fakeHost.querySelector('[data-approval-id="ap-linked"]');
    assert.ok(linkedBlock, 'linked approval attached inside Needs You');
    assert.equal(linkedBlock.dataset['attached'], 'true');
    assert.equal(fakeHost.querySelector('[data-inbox-id="ap-linked"]'), null, 'no duplicate standalone card');
    assert.ok(linkedBlock.textContent.includes('<img src=x onerror=alert(1)>\\u{202E}'));
    assert.equal(linkedBlock.querySelectorAll('img').length, 0);
    assert.deepEqual(
      linkedBlock.querySelectorAll('imp-button').map((b) => b.textContent),
      ['Allow once', 'Allow 30m', 'Deny'],
    );
    const soloCardBefore = fakeHost.querySelector('[data-inbox-id="ap-solo"]');
    assert.ok(soloCardBefore);
    assert.ok(soloCardBefore.textContent.includes('Allow 2h'));

    // Unrelated SSE refresh preserves standalone approval card DOM identity via cardCache.
    extraTaskVersion = 2;
    syncSig.value = { ...syncSig.value, lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 220));
    assert.equal(fakeHost.querySelector('[data-inbox-id="ap-solo"]'), soloCardBefore, 'approvalCardCache preserves standalone DOM node');
    assert.equal(fakeHost.querySelector('[data-approval-id="ap-linked"]'), linkedBlock, 'approvalCardCache preserves linked DOM node');
    assert.equal(linkedBlock.parentNode?.querySelector('.imp-tasks-card-prompt') ?? null, null, 'approval-only card omits redundant prompt');

    // Transient 503 keeps card and re-enables buttons; retry succeeds and clears linked task from Needs You.
    fakeHost.querySelector('[data-approval-id="ap-linked"]')!.querySelectorAll('imp-button')[0]!.click();
    await new Promise((r) => setTimeout(r, 30));
    const afterErr = fakeHost.querySelector('[data-approval-id="ap-linked"]')!;
    assert.ok(afterErr, 'card preserved after 503');
    assert.equal(Boolean(afterErr.querySelectorAll('imp-button')[0]!.disabled), false);

    afterErr.querySelectorAll('imp-button')[1]!.click();
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(posts.at(-1)?.body['decision'], 'allow_session');
    assert.equal(fakeHost.querySelector('[data-approval-id="ap-linked"]'), null);

    // 409 dismisses standalone card cleanly.
    fakeHost.querySelector('[data-approval-id="ap-solo"]')!.querySelectorAll('imp-button')[2]!.click();
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(posts.at(-1)?.body['decision'], 'deny');
    assert.equal(fakeHost.querySelector('[data-approval-id="ap-solo"]'), null);

    // Live sync event from Workbench SSE removes remaining card immediately (before reload).
    serverApprovals = [];
    currentFakeDoc.dispatchEvent(new FakeEvent(tasksMod.TASKS_TOOL_ACCESS_SYNC_EVENT, {
      detail: { kind: 'resolved', id: 'ap-sse', storeId: 'default', source: 'workbench' },
    }));
    assert.equal(fakeHost.querySelector('[data-approval-id="ap-sse"]'), null);

    ac.abort();
  });

  it('16. projects unified # search tags from typed waiting_on only and applies/clears without reopening filter box (task-222)', async () => {
    const helpers = await import('@imp/components/omnibox_helpers');
    const t1 = mkTask({
      id: 't-ui-1',
      title: 'Fix layout spacing',
      status: 'in_progress',
      priority: 1,
      channel: 'imp::flywheel',
      tags: ['task', 'ui', 'bug', 'area:ui', 'wl:lease', '_internal', 'secret:tok', 'waiting:human:bogus', 'status:done', 'priority:9'],
      waiting_on: [
        { kind: 'human', target: 'alice', since_ms: 100 },
        { kind: 'role', target: 'role:reviewer', since_ms: 200 },
      ],
    });
    const tRawOnly = mkTask({
      id: 't-raw',
      title: 'Raw tag only layout',
      status: 'todo',
      priority: 2,
      tags: ['task', 'ui', 'waiting:human:alice', 'token:abc'],
    });
    const tags1 = tasksMod.collectTaskSearchTags(t1, 'alice');
    for (const want of ['in_progress', 'status:in_progress', 'priority:1', 'attention', 'working', 'waiting', 'waiting:me', 'waiting:human:alice', 'waiting:role:reviewer', 'channel:imp::flywheel', 'ui', 'bug', 'area:ui']) {
      assert.equal(tags1.includes(want), true, `missing expected tag ${want} in ${JSON.stringify(tags1)}`);
    }
    for (const banned of ['task', 'wl:lease', '_internal', 'secret:tok', 'waiting:human:bogus', 'status:done', 'priority:9']) {
      assert.equal(tags1.includes(banned), false, `leaked banned tag ${banned}`);
    }
    const tagsRaw = tasksMod.collectTaskSearchTags(tRawOnly, 'alice');
    assert.equal(tagsRaw.some((t) => t.startsWith('waiting')), false, 'raw waiting:* tag never emitted without typed waiting_on');
    assert.equal(tagsRaw.includes('token:abc'), false);

    assert.equal(tasksMod.matchesTaskFilter(t1, { scope: '', status: '', q: '#waiting:me #ui #priority:1 layout' }, 'alice'), true);
    assert.equal(tasksMod.matchesTaskFilter(t1, { scope: '', status: '', q: '#waiting:human:alice #status:in_progress' }, 'alice'), true);
    assert.equal(tasksMod.matchesTaskFilter(t1, { scope: '', status: '', q: '#waiting:human:bogus' }, 'alice'), false);
    assert.equal(tasksMod.matchesTaskFilter(tRawOnly, { scope: '', status: '', q: '#waiting:human:alice' }, 'alice'), false);
    assert.equal(tasksMod.matchesTaskFilter(tRawOnly, { scope: '', status: '', q: '#waiting' }, 'alice'), false);
    assert.equal(tasksMod.matchesTaskFilter(t1, { scope: '', status: '', q: '#secret:tok' }, 'alice'), false);
    assert.equal(tasksMod.needsTerminalTaskFetch('', '#done'), true);
    assert.equal(tasksMod.needsTerminalTaskFetch('', '#status:archived'), true);
    assert.equal(tasksMod.needsTerminalTaskFetch('', '#in_progress'), false);

    const tArch = mkTask({ id: 't-arch', title: 'Old item', status: 'archived' });
    assert.equal(tasksMod.matchesTaskFilter(tArch, { scope: '', status: '', q: '#archived' }), true);
    assert.equal(tasksMod.matchesTaskFilter(tArch, { scope: '', status: '', q: 'old' }), false);

    // Mounted board registers PageSearchSource; applyFilter/clearFilter keep in-shell <imp-filter-box> dismissed.
    const wbShell = currentFakeDoc.createElement('div');
    wbShell.setAttribute('data-widget', 'workbench.shell');
    const hostEl = currentFakeDoc.createElement('div');
    wbShell.appendChild(hostEl);
    const { ctx, ac } = makeCtx({ view: 'tasks', tab: 'global' });
    const mockClient = {
      fetch: async () => new Response(JSON.stringify({
        ok: true, store_id: 'default', tasks: [t1, tRawOnly], total: 2,
        next_cursor_ts: null, next_cursor_id: null, proposals: [], dag_epoch: 1,
      }), { status: 200, headers: { 'content-type': 'application/json' } }),
    };
    tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, { client: mockClient, getViewerHandle: () => 'alice' });
    await new Promise((r) => setTimeout(r, 20));
    const src = helpers.findPageSearch(hostEl.querySelector('.imp-tasks-shell') as unknown as Element);
    assert.ok(src, 'tasks.board registers PageSearchSource');
    assert.equal(src.id, 'tasks.board');
    const items = src.getItems();
    assert.equal(items.length, 2);
    assert.equal(items.find((i) => i.id === 'item:t-ui-1')?.tags?.includes('waiting:me'), true);
    src.applyFilter!('#in_progress #ui');
    assert.equal(src.getFilter!(), '#in_progress #ui');
    assert.equal(src.filterActive?.peek(), true);
    assert.equal(hostEl.querySelector('.imp-tasks-filter-bar')?.hidden, true, 'legacy filter bar stays hidden after applyFilter');
    assert.deepEqual(src.getItems().map((i) => i.id), ['item:t-ui-1']);
    src.clearFilter!();
    assert.equal(src.getFilter!(), '');
    assert.equal(src.filterActive?.peek(), false);
    assert.equal(hostEl.querySelector('.imp-tasks-filter-bar')?.hidden, true, 'legacy filter bar stays hidden after clearFilter');
    assert.equal(src.getItems().length, 2);
    ac.abort();
  });

  it('17. renders Superseded, Already shipped, and Duplicate badges on done tasks and links superseded_by (task-244)', async () => {
    const now = new Date(2026, 5, 15, 12, 0, 0).getTime();
    assert.equal(tasksMod.taskResolutionLabel('superseded'), 'Superseded');
    assert.equal(tasksMod.taskResolutionLabel('ALREADY_SHIPPED'), 'Already shipped');
    assert.equal(tasksMod.taskResolutionLabel('duplicate'), 'Duplicate');
    assert.equal(tasksMod.taskResolutionLabel('Superseded by `task-200`'), null);

    let supTarget = 'node:t-new';
    const makeRows = () => [
      { id: 't-landed', title: 'Real landing', status: 'done', priority: 1, updated_at: now - 1_000 },
      { id: 't-sup', title: 'Old draft', status: 'done', priority: 1, resolution: 'superseded', superseded_by: supTarget, tags: ['task', 'status:done', 'superseded'], updated_at: now - 2_000 },
      { id: 't-ship', title: 'Already in HEAD', status: 'done', priority: 2, resolution: 'already_shipped', updated_at: now - 3_000 },
      { id: 't-dup', title: 'Dup card', status: 'done', priority: 2, resolution: 'duplicate', updated_at: now - 4_000 },
      { id: 't-rev', title: 'Pending 0-diff review', status: 'in_review', priority: 2, resolution: 'already_shipped', updated_at: now - 5_000 },
    ];

    const parsed = makeRows().map((r) => mkTask(r));
    const gp = tasksMod.projectGlobalView(parsed, { nowMs: now });
    assert.equal(gp.done30mCount, 1, 'non-shipped done resolutions do not inflate done30mCount');
    assert.equal(gp.done24hCount, 1, 'non-shipped done resolutions do not inflate done24hCount');
    assert.equal(gp.doneTotalCount, 4, 'superseded/already_shipped/duplicate remain in doneTotalCount');
    assert.equal(gp.doneLoadedCount, 4, 'superseded/already_shipped/duplicate remain visible in Done');

    const client = {
      fetch: async (url: string) => {
        if (url.includes('/api/tasks/t-sup')) {
          return new Response(JSON.stringify({
            ok: true,
            store_id: 'default',
            task: makeRows()[1],
            children: [
              { id: 't-child-dup', title: 'Child dup', status: 'done', priority: 2, resolution: 'duplicate', updated_at: now },
            ],
            ancestors: [],
            relates_to: [],
            readiness: { ready: true, unblocks_count: 0 },
            timeline: [],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({
          ok: true, store_id: 'default', tasks: makeRows(), total: 5,
          next_cursor_ts: null, next_cursor_id: null, proposals: [], dag_epoch: 1,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };

    const boardEl = currentFakeDoc.createElement('div');
    const boardCtx = makeCtx({ view: 'tasks', tab: 'global' });
    const boardNavs: Record<string, unknown>[] = [];
    const board = tasksMod.mountTasksBoard(boardEl as unknown as HTMLElement, boardCtx.ctx, {
      client,
      navigate: (next) => boardNavs.push({ ...next }),
    });
    await new Promise((r) => setTimeout(r, 20));

    assert.equal(boardEl.querySelector('[data-task-id="t-landed"]')?.querySelector('.imp-tasks-resolution-badge'), null);
    assert.equal(boardEl.querySelector('[data-task-id="t-rev"]')?.querySelector('.imp-tasks-resolution-badge'), null);

    const supCard = boardEl.querySelector('[data-task-id="t-sup"]')!;
    const supBadge = supCard.querySelector('.imp-tasks-resolution-badge')!;
    assert.equal(supBadge.tagName, 'A');
    assert.equal(supBadge.textContent, 'Superseded → t-new');
    assert.equal(supBadge.getAttribute('href'), '/?view=tasks&task=t-new');
    assert.equal(supBadge.getAttribute('data-resolution'), 'superseded');
    assert.equal(supBadge.getAttribute('data-superseded-by'), 't-new');

    let cardClicked = false;
    supCard.addEventListener('click', () => { cardClicked = true; });
    const clickEv = new FakeEvent('click', { bubbles: true, cancelable: true, button: 0 });
    supBadge.dispatchEvent(clickEv);
    assert.equal(clickEv.defaultPrevented, true);
    assert.equal(cardClicked, false, 'superseded_by badge click stays isolated from card');
    assert.equal(boardNavs.at(-1)?.['task'], 't-new');

    const shipBadge = boardEl.querySelector('[data-task-id="t-ship"]')?.querySelector('.imp-tasks-resolution-badge')!;
    assert.equal(shipBadge.tagName, 'IMP-BADGE');
    assert.equal(shipBadge.textContent, 'Already shipped');
    assert.equal(shipBadge.getAttribute('data-resolution'), 'already_shipped');

    const dupBadge = boardEl.querySelector('[data-task-id="t-dup"]')?.querySelector('.imp-tasks-resolution-badge')!;
    assert.equal(dupBadge.tagName, 'IMP-BADGE');
    assert.equal(dupBadge.textContent, 'Duplicate');
    assert.equal(dupBadge.getAttribute('data-resolution'), 'duplicate');

    // Updating superseded_by invalidates the cached cardKey on refresh.
    supTarget = 't-newer';
    await board.refresh();
    assert.equal(
      boardEl.querySelector('[data-task-id="t-sup"]')?.querySelector('.imp-tasks-resolution-badge')?.getAttribute('data-superseded-by'),
      't-newer',
    );
    board.dispose();
    boardCtx.ac.abort();

    // Detail renders resolution badge in header, Resolution metadata row, and done child row.
    const detailEl = currentFakeDoc.createElement('div');
    const detailCtx = makeCtx({ view: 'tasks', task: 't-sup' });
    const detailNavs: Record<string, unknown>[] = [];
    const detail = tasksMod.mountTasksDetail(detailEl as unknown as HTMLElement, detailCtx.ctx, {
      client,
      navigate: (next) => detailNavs.push({ ...next }),
    });
    await new Promise((r) => setTimeout(r, 20));
    const headBadge = detailEl.querySelector('.imp-tasks-detail-head')?.querySelector('.imp-tasks-resolution-badge')!;
    const metaBadge = detailEl.querySelector('.imp-tasks-meta-grid')?.querySelector('.imp-tasks-resolution-badge')!;
    const childBadge = detailEl.querySelector('.imp-tasks-sublist')?.querySelector('.imp-tasks-resolution-badge')!;
    assert.equal(headBadge.getAttribute('data-superseded-by'), 't-newer');
    assert.equal(metaBadge.textContent, 'Superseded → t-newer');
    assert.equal(childBadge.textContent, 'Duplicate');
    const metaClick = new FakeEvent('click', { bubbles: true, cancelable: true, button: 0 });
    metaBadge.dispatchEvent(metaClick);
    assert.equal(metaClick.defaultPrevented, true);
    assert.equal(detailNavs.at(-1)?.['task'], 't-newer');
    detail.dispose();
    detailCtx.ac.abort();
  });

  it('18. Offline M2.5: caches tasks:* + snap:tasks_summary, renders uncached offline cards, and overlays queued/conflict tasks', async () => {
    const [{ createState }, { createMemoryTransport }] = await Promise.all([
      import('@imp/core/state'),
      import('@imp/core/transports/memory'),
    ]);
    const pages = new Map<string, { payload: import('@imp/core/state').JsonValue; kind: string; scopeKey: string; stale?: boolean }>();
    const cache: import('../tasks_offline.js').TasksOfflineCacheLike = {
      async getPage(key) {
        const hit = pages.get(key);
        return hit ? { payload: structuredClone(hit.payload) as never, ...(hit.stale ? { stale: true } : {}) } : null;
      },
      async putPage(input) {
        pages.set(input.key, {
          payload: structuredClone(input.payload),
          kind: input.kind,
          scopeKey: input.scopeKey,
          ...(input.stale ? { stale: true } : {}),
        });
        return true;
      },
    };
    const jsonRes = (status: number, body: unknown) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

    // 1) Uncached offline board & detail show calm <imp-state-card kind="offline"> with zero network calls.
    let offlineFetches = 0;
    const offlineClient = {
      fetch: async () => {
        offlineFetches += 1;
        throw new TypeError('Failed to fetch');
      },
    };
    const trOff = createMemoryTransport();
    trOff.setFaults({ offline: true });
    const stOff = createState({
      storeId: 'default',
      instanceId: 'inst_tasks_m25',
      principalHash: 'p1',
      transport: trOff,
      channelFactory: null,
    });
    await stOff.ready;
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(stOff.sync.peek().phase, 'offline');

    const bEmptyEl = currentFakeDoc.createElement('div');
    const bEmptyCtx = makeCtx({ tab: 'global' });
    tasksMod.mountTasksBoard(bEmptyEl as unknown as HTMLElement, bEmptyCtx.ctx, {
      client: offlineClient,
      state: stOff,
      offlineCache: cache,
    });
    const dEmptyEl = currentFakeDoc.createElement('div');
    const dEmptyCtx = makeCtx({ task: 't-missing' });
    tasksMod.mountTasksDetail(dEmptyEl as unknown as HTMLElement, dEmptyCtx.ctx, {
      client: offlineClient,
      state: stOff,
      offlineCache: cache,
    });
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(offlineFetches, 0, 'offline uncached mounts must not hit network');
    const bCard = bEmptyEl.querySelector('imp-state-card') as unknown as { kind?: string; getAttribute(k: string): string | null } | null;
    assert.ok(bCard, 'expected offline state card on uncached board');
    assert.equal(bCard.kind, 'offline');
    assert.equal(bCard.getAttribute('title'), 'Tasks not cached yet');
    const dCard = dEmptyEl.querySelector('imp-state-card') as unknown as { kind?: string; getAttribute(k: string): string | null } | null;
    assert.ok(dCard, 'expected offline state card on uncached detail');
    assert.equal(dCard.kind, 'offline');
    assert.equal(dCard.getAttribute('title'), 'Task not available offline');
    bEmptyCtx.ac.abort();
    dEmptyCtx.ac.abort();

    // 2) Online board, detail, and summary watcher populate tasks:list:*, tasks:detail:*, and snap:tasks_summary.
    const t1 = {
      id: 't-cached-1',
      title: 'Cached alpha task',
      status: 'in_progress',
      priority: 1,
      tags: ['task', 'status:in_progress', 'area:ui'],
      version: 2,
      updated_at: 1_700_000_000_000,
    };
    const onlineClient = {
      fetch: async (url: string) => {
        if (url.includes('/api/tasks/summary')) {
          return jsonRes(200, { ok: true, count: 1, hidden: false, preset: 'in_progress', tone: 'accent', cap: 99, total: 2 });
        }
        if (url.includes('/api/tasks/t-cached-1')) {
          return jsonRes(200, {
            ok: true, store_id: 'default', task: t1, ancestors: [], children: [],
            origins: [], prerequisites: [], readiness: { ready: true, unblocks_count: 0 }, timeline: [],
          });
        }
        return jsonRes(200, {
          ok: true, store_id: 'default', tasks: [t1], total: 2,
          next_cursor_ts: 1_699_000_000_000, next_cursor_id: 't-older-1', proposals: [], dag_epoch: 1,
        });
      },
    };
    const bOnEl = currentFakeDoc.createElement('div');
    const bOnCtx = makeCtx({ tab: 'global' });
    tasksMod.mountTasksBoard(bOnEl as unknown as HTMLElement, bOnCtx.ctx, { client: onlineClient, offlineCache: cache });
    const dOnEl = currentFakeDoc.createElement('div');
    const dOnCtx = makeCtx({ task: 't-cached-1' });
    tasksMod.mountTasksDetail(dOnEl as unknown as HTMLElement, dOnCtx.ctx, { client: onlineClient, offlineCache: cache });
    await new Promise((r) => setTimeout(r, 30));
    const listKey = tasksMod.tasksListPageKey(tasksMod.tasksListFilterKey(false), 500, null);
    assert.equal(pages.get(listKey)?.kind, 'tasks');
    assert.equal(pages.get('tasks:detail:t-cached-1')?.kind, 'tasks');
    assert.equal(pages.get('snap:tasks_summary')?.kind, 'snap');
    bOnCtx.ac.abort();
    dOnCtx.ac.abort();

    // 3) Offline reload serves cached summary/board/detail, shows uncached older-page note, and overlays queued create + detail.
    const watcher = tasksMod.createTasksSummaryWatcher({
      client: offlineClient,
      state: stOff,
      offlineCache: cache,
      pollOnSeq: false,
    });
    await watcher.refresh();
    assert.equal(watcher.summary.peek()?.count, 1);
    watcher.dispose();

    const created = await tasksMod.submitTaskCreate({
      client: offlineClient,
      outbox: stOff,
      input: { title: 'Offline parent task', priority: 2 },
    });
    assert.equal(created.queued, true);
    assert.match(created.taskId!, /^task-[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    await tasksMod.submitTaskUpdate({
      client: offlineClient,
      outbox: stOff,
      taskId: 't-cached-1',
      input: { expected_version: 2, status: 'done' },
    });

    const bOffEl = currentFakeDoc.createElement('div');
    const bOffCtx = makeCtx({ tab: 'global' });
    tasksMod.mountTasksBoard(bOffEl as unknown as HTMLElement, bOffCtx.ctx, {
      client: offlineClient,
      state: stOff,
      offlineCache: cache,
    });
    const dQueuedEl = currentFakeDoc.createElement('div');
    const dQueuedCtx = makeCtx({ task: created.taskId! });
    tasksMod.mountTasksDetail(dQueuedEl as unknown as HTMLElement, dQueuedCtx.ctx, {
      client: offlineClient,
      state: stOff,
      offlineCache: cache,
    });
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(offlineFetches, 0, 'cached & queued offline reads must stay local');
    assert.ok(bOffEl.textContent.includes('Cached alpha task'));
    assert.ok(bOffEl.textContent.includes('Offline parent task'));
    assert.ok(bOffEl.textContent.includes('Queued'));
    assert.ok(dQueuedEl.textContent.includes('Offline parent task'));
    assert.ok(dQueuedEl.textContent.includes('Queued'));

    const loadMoreBtn = bOffEl.querySelectorAll('imp-button').find((b) => b.textContent === 'Load more');
    assert.ok(loadMoreBtn, 'expected Load more button for cached cursor');
    loadMoreBtn.click();
    await new Promise((r) => setTimeout(r, 25));
    assert.ok(bOffEl.textContent.includes('Older tasks unavailable offline'));
    assert.equal(offlineFetches, 0);

    // 4) Reconnect with 409 CAS on t-cached-1 pauses in conflict and surfaces Needs review badge without blanking.
    tasksMod.registerTaskOutboxExecutors({
      state: stOff,
      client: {
        fetch: async (url: string, init?: RequestInit) => {
          const method = init?.method ?? 'GET';
          if (method === 'POST') return jsonRes(201, { ok: true, task: { id: created.taskId } });
          if (method === 'PATCH') return jsonRes(409, { ok: false, code: 'E_CAS_CONFLICT', error: 'CAS version conflict: expected 2, got 4' });
          if (url.includes('/api/tasks/t-cached-1')) {
            return jsonRes(200, {
              ok: true, store_id: 'default', task: { ...t1, version: 4, status: 'blocked' },
              ancestors: [], children: [], origins: [], prerequisites: [], readiness: { ready: false, unblocks_count: 0 }, timeline: [],
            });
          }
          return jsonRes(404, { error: 'not found' });
        },
      },
    });
    trOff.clearFaults();
    const dl = Date.now() + 2_000;
    while (Date.now() < dl && !stOff.outbox.peek().some((e) => e.status === 'conflict')) {
      await new Promise((r) => setTimeout(r, 15));
    }
    const cf = stOff.outbox.peek().find((e) => e.status === 'conflict');
    assert.ok(cf, 'expected CAS conflict entry');
    assert.equal(cf.conflict?.serverVersion, 4);
    assert.match(cf.conflict?.reason ?? '', /CAS version conflict/);
    await new Promise((r) => setTimeout(r, 20));
    assert.ok(bOffEl.textContent.includes('Needs review'));

    bOffCtx.ac.abort();
    dQueuedCtx.ac.abort();
    stOff.dispose();
  });

  it('resolves typed blocker precedence, hides stale active_form, expands detail, and uses explicit task nouns', async () => {
    assert.equal(tasksMod.formatTasksBlocked(0), '0 tasks blocked');
    assert.equal(tasksMod.formatTasksBlocked(1), '1 task blocked');
    assert.equal(tasksMod.formatTasksBlocked(3), '3 tasks blocked');
    assert.equal(tasksMod.formatBlockedByTasks(1), 'Blocked by 1 task');
    assert.equal(tasksMod.formatBlockedByTasks(3), 'Blocked by 3 tasks');
    assert.equal(tasksMod.formatUnblocksTasks(1), 'Unblocks 1 task');
    assert.equal(tasksMod.formatUnblocksTasks(3), 'Unblocks 3 tasks');

    const probeErr = 'stage_dev exited 1\nError: "ephemeral UI server failed (failed health probes (1.8s): GET /api/models returned HTTP 404; server log tail:\\nok)"';
    const submitErr = 'submit failed: Error: "auto-rebase aborted: 3-way merge conflict in file(s): a/x.ts, b/y.ts, c/z.ts; run `git rebase`"';
    const dispatchErr = "worker 'w-1' exited: [turn step cap reached: step 101 exceeds max_steps_per_turn 100]";

    const tPre = mkTask({ id: 't-pre', title: 'Publish schema', status: 'in_progress', active_form: 'Writing schema' });
    const tWait = mkTask({
      id: 't-wait',
      title: 'Merge spec',
      status: 'blocked',
      active_form: 'Awaiting 1/1 review on change 10',
      waiting_on: [{ kind: 'human', id: 'alice', wait_target: 'human:alice' }],
      blocked_reason: 'Confirm retention window',
      last_promote_error: probeErr,
    });
    const tDep = mkTask({
      id: 't-dep',
      title: 'Wire host',
      status: 'blocked',
      active_form: 'Awaiting 1/1 review on change 11',
      depends_on: ['t-pre'],
      parked_reason: 'Sequenced after t-pre',
    });
    const tPark = mkTask({
      id: 't-park',
      title: 'Add guard',
      status: 'blocked',
      active_form: 'Awaiting 1/1 review on change 12',
      tags: ['parked'],
      parked_reason: 'Superseded by continuation task-99',
      parked_stage: 'submit',
      circuit_open: true,
      last_submit_error: submitErr,
    });
    const tFail = mkTask({
      id: 't-fail',
      title: 'Bridge route',
      status: 'blocked',
      active_form: 'Awaiting 1/1 review on change 13',
      parked_stage: 'submit',
      parked_reason: submitErr,
      circuit_open: true,
      last_submit_error: submitErr,
      last_dispatch_error: dispatchErr,
    });
    const tDisp = mkTask({
      id: 't-disp',
      title: 'Retry worker',
      status: 'blocked',
      active_form: 'Awaiting 1/1 review on change 14',
      last_dispatch_error: dispatchErr,
    });
    const tGated = mkTask({
      id: 't-gated',
      title: 'Follow-up docs',
      status: 'todo',
      depends_on: ['t-pre'],
    });
    const byId = tasksMod.buildTaskIndex([tPre, tWait, tDep, tPark, tFail, tDisp, tGated]);

    assert.equal(
      tasksMod.resolveTaskBlocker(tWait, { byId, viewerHandle: 'alice' })?.summary,
      'Waiting on you: Confirm retention window',
    );
    assert.equal(
      tasksMod.resolveTaskBlocker(tDep, { byId })?.summary,
      'Blocked by 1 task: Publish schema',
    );
    assert.equal(
      tasksMod.resolveTaskBlocker(tPark, { byId })?.summary,
      'Parked: Superseded by continuation task-99',
    );
    const failBlk = tasksMod.resolveTaskBlocker(tFail, { byId, includeDetail: true })!;
    assert.equal(failBlk.category, 'failure');
    assert.equal(failBlk.label, 'Submit failed');
    assert.equal(failBlk.summary, 'Submit failed: merge conflict in x.ts, y.ts (+1 more)');
    assert.ok(failBlk.detail?.includes('Last dispatch error:'));
    assert.equal(
      tasksMod.resolveTaskBlocker(tDisp, { byId })?.summary,
      'Dispatch failed: turn step cap reached: step 101 exceeds max_steps_per_turn 100',
    );
    assert.equal(tasksMod.resolveTaskBlocker(tGated, { byId })?.summary, 'Blocked by 1 task: Publish schema');
    assert.equal(tasksMod.resolveTaskSubtitle(tFail), '');
    assert.equal(tasksMod.resolveTaskSubtitle(tPre), 'Writing schema');

    // Board renders blocker line, suppresses stale active_form, and labels counts with task nouns.
    const hostEl = currentFakeDoc.createElement('div');
    const { ctx, ac } = makeCtx({ view: 'tasks', tab: 'global' });
    const listTasks = [tPre, tDep, tPark, tFail, tGated];
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, {
      client: {
        fetch: async () => new Response(JSON.stringify({
          ok: true, store_id: 'default', tasks: listTasks, total: listTasks.length,
          next_cursor_ts: null, next_cursor_id: null, proposals: [], dag_epoch: 1,
        }), { status: 200, headers: { 'content-type': 'application/json' } }),
      },
    });
    await new Promise((r) => setTimeout(r, 25));
    const failCard = hostEl.querySelector('[data-task-id="t-fail"]')!;
    assert.ok(failCard, 'renders blocked card');
    assert.equal(failCard.querySelector('.imp-tasks-card-sub'), null, 'blocked card omits stale active_form subtitle');
    assert.equal(
      failCard.querySelector('.imp-tasks-card-blocker')?.getAttribute('data-category'),
      'failure',
    );
    assert.ok(
      failCard.querySelector('.imp-tasks-card-blocker')?.textContent?.includes('Submit failed: merge conflict in x.ts, y.ts (+1 more)'),
    );
    assert.ok(!hostEl.textContent?.includes('Awaiting 1/1 review'), 'never displays stale active_form on blocked cards');
    assert.ok(hostEl.textContent?.includes('3 tasks blocked'), `expected explicit '3 tasks blocked' lane label, got: ${hostEl.textContent}`);
    assert.ok(hostEl.textContent?.includes('Unblocks 2 tasks'), 'expected explicit Unblocks 2 tasks badge');
    assert.ok(
      hostEl.querySelector('[data-task-id="t-gated"]')?.querySelector('.imp-tasks-card-blocker')?.textContent?.includes('Blocked by 1 task: Publish schema'),
    );
    board.dispose();
    ac.abort();

    // Detail renders top `Why blocked` callout with expandable full error, preserves open state,
    // and labels stale active_form as `Last active`.
    const detHost = currentFakeDoc.createElement('div');
    const detCtx = makeCtx({ view: 'tasks', task: 't-fail' });
    let detVer = 1;
    const det = tasksMod.mountTasksDetail(detHost as unknown as HTMLElement, detCtx.ctx, {
      client: {
        fetch: async () => new Response(JSON.stringify({
          ok: true,
          store_id: 'default',
          task: { ...tFail, version: detVer, updated_at: 1000 + detVer },
          ancestors: [],
          children: [],
          origins: [],
          prerequisites: [{ id: 't-pre', exists: true, title: 'Publish schema', status: 'in_progress', state: 'unresolved' }],
          readiness: { ready: false, unblocks_count: 1 },
          timeline: [],
        }), { status: 200, headers: { 'content-type': 'application/json' } }),
      },
    });
    await new Promise((r) => setTimeout(r, 25));
    const callout = detHost.querySelector('.imp-tasks-detail-blocker')!;
    assert.ok(callout, 'renders top-of-detail blocker callout');
    assert.ok(callout.textContent?.includes('Why blocked'));
    assert.ok(callout.textContent?.includes('Blocked by 1 task: Publish schema'));
    const detEl = callout.querySelector('.imp-tasks-blocker-details') as unknown as { open: boolean };
    assert.ok(detEl, 'renders expandable full blocker details');
    assert.ok(callout.querySelector('.imp-tasks-blocker-pre')?.textContent?.includes('Last dispatch error:'));
    detEl.open = true;
    detVer = 2;
    await det.refresh();
    assert.equal(
      (detHost.querySelector('.imp-tasks-blocker-details') as unknown as { open: boolean })?.open,
      true,
      'preserves expanded blocker details across SSE refresh',
    );
    const metaKeys = detHost.querySelectorAll('.imp-tasks-meta-key').map((n) => n.textContent);
    assert.ok(metaKeys.includes('Last active') && !metaKeys.includes('Active'), `expected Last active, got ${metaKeys.join(',')}`);
    assert.ok(detHost.textContent?.includes('Depends on · Blocked by 1 task'));
    det.dispose();
    detCtx.ac.abort();
  });

  it('renders plain-English stalled diagnosis, 1-tap contextual actions, and non-blocked detail error', async () => {
    const now = Date.now();
    const rawStepErr = "worker 'worker-256-a2' exited without completing review handoff: [turn step cap reached: step 101 exceeds max_steps_per_turn 100]";
    const tRetry = mkTask({
      id: 't-st-retry',
      title: 'Align wire contract',
      status: 'todo',
      priority: 1,
      version: 16,
      parent_id: 'ws-long',
      parent_title: 'Build Diff Mode and showcase the prototype live',
      dispatched_worker: 'worker-256-a2',
      active_form: 'Wiring provider seams',
      steps: ['[x] Align schema', '[~] Wire seams', '[ ] Run tests'],
      parked_stage: 'dispatch',
      circuit_open: true,
      unblocks_count: 2,
      updated_at: now - 3_400_000,
      attention_reason: 'stalled',
      attention: {
        reason: 'stalled',
        ask: 'Stopped after 2 of 2 worker attempts: turn step cap reached: step 101 exceeds max_steps_per_turn 100',
        unblocks_count: 2,
        since_ms: now - 3_400_000,
        stall_kind: 'retry_capped',
        stall: {
          stage: 'dispatch',
          label: 'Dispatch failed',
          cause: 'turn step cap reached: step 101 exceeds max_steps_per_turn 100',
          count: 2,
          limit: 2,
          circuit_open: true,
          actor: 'agent:worker-256-a2',
          actor_state: 'offline',
        },
        inline_actions: ['retry', 'park', 'defer'],
      },
    });
    const tLive = mkTask({
      id: 't-st-live',
      title: 'Author views spec',
      status: 'in_progress',
      priority: 1,
      version: 7,
      dispatched_worker: 'worker-302',
      active_form: 'Drafting lifecycle section',
      steps: ['[x] Audit specs', '[~] Draft doc'],
      updated_at: now - 1_800_000,
      attention_reason: 'stalled',
      attention: {
        reason: 'stalled',
        ask: 'No task update for 30m while in progress (30m threshold)',
        unblocks_count: 1,
        since_ms: now - 1_800_000,
        stall_kind: 'idle_past_sla',
        stall: {
          stage: 'in_progress',
          label: 'No recent update',
          cause: 'worker spawn failed: supervisor is shutting down',
          sla_ms: 1_800_000,
          actor: 'agent:worker-302',
          actor_state: 'working',
          actor_tool: 'edit_file',
        },
        inline_actions: ['retry', 'park', 'defer'],
      },
    });
    const tIdleRev = mkTask({
      id: 't-st-rev',
      title: 'Quiet review item',
      status: 'in_review',
      priority: 2,
      version: 3,
      last_dispatch_error: rawStepErr,
      updated_at: now - 2_400_000,
      attention_reason: 'stalled',
      attention: {
        reason: 'stalled',
        ask: 'No task update for 40m while in review (30m threshold)',
        unblocks_count: 0,
        since_ms: now - 2_400_000,
        stall_kind: 'idle_past_sla',
        stall: { stage: 'in_review', label: 'Quiet in review', sla_ms: 1_800_000 },
        inline_actions: ['defer', 'park'],
      },
    });
    const tBlkEmpty = mkTask({
      id: 't-st-blk',
      title: 'Blocked with no error',
      status: 'blocked',
      priority: 2,
      version: 2,
      tags: ['circuit-open'],
      active_form: 'Stale blocked step should stay hidden',
      updated_at: now - 300_000,
      attention_reason: 'stalled',
      attention: {
        reason: 'stalled',
        ask: 'circuit-open',
        unblocks_count: 0,
        since_ms: now - 300_000,
        stall_kind: 'retry_capped',
        inline_actions: ['decide', 'defer'],
      },
    });
    const tPeel = mkTask({
      id: 't-st-peel',
      title: 'Conflicting patch',
      status: 'in_progress',
      priority: 2,
      version: 4,
      change: { peel_count: 2, conflict_files: ['a.rs', 'b.rs', 'c.rs', 'd.rs'] },
      updated_at: now - 600_000,
      attention_reason: 'stalled',
      attention: {
        reason: 'stalled',
        ask: 'peeled 2x · a.rs',
        unblocks_count: 0,
        since_ms: now - 600_000,
        stall_kind: 'conflict_peeled',
        inline_actions: ['decide', 'defer'],
      },
    });
    const tDec = mkTask({
      id: 't-ny-dec',
      title: 'Pick rollout mode',
      status: 'needs_decision',
      priority: 1,
      version: 1,
      updated_at: now - 60_000,
      attention_reason: 'decision',
      attention: { reason: 'decision', ask: 'Keep rollout gated behind opt-in?', unblocks_count: 0, since_ms: now - 60_000, inline_actions: ['decide', 'defer'] },
    });
    const tRev = mkTask({
      id: 't-ny-rev',
      title: 'Sign off spec',
      status: 'in_review',
      priority: 1,
      version: 1,
      updated_at: now - 60_000,
      attention_reason: 'review',
      attention: { reason: 'review', ask: 'Review updated spec', unblocks_count: 0, since_ms: now - 60_000, inline_actions: ['approve', 'decide', 'defer'] },
    });

    const calls: { method: string; url: string; body: Record<string, unknown> | null }[] = [];
    const listTasks = [tRetry, tLive, tIdleRev, tBlkEmpty, tPeel, tDec, tRev];
    const hostEl = currentFakeDoc.createElement('div');
    const { ctx, ac } = makeCtx({ view: 'tasks', tab: 'global' });
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, {
      client: {
        fetch: async (input: RequestInfo | URL, init?: RequestInit) => {
          const url = String(input);
          const method = (init?.method ?? 'GET').toUpperCase();
          if (method !== 'GET') {
            calls.push({ method, url, body: init?.body ? JSON.parse(String(init.body)) : null });
            return new Response(JSON.stringify({ ok: true, task: { id: 't-st-retry', version: 17 } }), {
              status: 200, headers: { 'content-type': 'application/json' },
            });
          }
          return new Response(JSON.stringify({
            ok: true, store_id: 'default', tasks: listTasks, total: listTasks.length,
            next_cursor_ts: null, next_cursor_id: null, proposals: [], default_defer_ms: 14_400_000, dag_epoch: 1,
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        },
      },
    });
    await new Promise((r) => setTimeout(r, 25));

    // Retry-capped card: plain-English diagnosis, no duplicate ws-chip, 1-tap Retry (no Decide gate).
    const retryCard = hostEl.querySelector('[data-task-id="t-st-retry"]')!;
    const retryBox = retryCard.querySelector('.imp-tasks-stall')!;
    assert.ok(retryBox, 'renders structured stall box');
    assert.equal(retryBox.getAttribute('data-tone'), 'danger');
    assert.ok(retryBox.textContent.includes('Stopped after 2 of 2 worker attempts'));
    assert.ok(retryBox.textContent.includes('100-step turn limit (step 101)'));
    assert.ok(retryBox.textContent.includes('stopped (offline)'));
    assert.ok(retryBox.textContent.includes('1/3 steps done'));
    assert.ok(retryBox.textContent.includes('Wiring provider seams'));
    assert.ok(retryBox.textContent.includes('Auto-retries are paused'));
    assert.equal(retryCard.querySelector('.imp-tasks-ws-chip'), null, 'omits duplicate ws-chip matching parentTitle');
    const actionBtns = (card: FakeElement) =>
      card.querySelector('.imp-tasks-options-row')?.querySelectorAll('imp-button') ?? [];
    const retryBtns = actionBtns(retryCard);
    assert.deepEqual(retryBtns.map((b) => b.textContent), ['Retry', 'Details', 'Park', 'Defer 4h']);
    assert.equal((retryBtns[0] as unknown as { variant: string }).variant, 'primary');

    // Live-worker idle card: warn tone, Prior error label, Defer 4h is primary ahead of Retry.
    const liveCard = hostEl.querySelector('[data-task-id="t-st-live"]')!;
    const liveBox = liveCard.querySelector('.imp-tasks-stall')!;
    assert.equal(liveBox.getAttribute('data-tone'), 'warn');
    assert.ok(liveBox.textContent.includes('30m threshold'));
    assert.ok(liveBox.textContent.includes('still running (edit_file)'));
    assert.ok(liveBox.textContent.includes('Prior error'));
    assert.ok(liveBox.textContent.includes('1/2 steps done'));
    const liveBtns = actionBtns(liveCard);
    assert.deepEqual(liveBtns.map((b) => b.textContent), ['Defer 4h', 'Details', 'Retry', 'Park']);
    assert.equal((liveBtns[0] as unknown as { variant: string }).variant, 'primary');
    assert.notEqual((liveBtns[2] as unknown as { variant: string }).variant, 'primary');

    // Idle in_review card: ignores stale dispatch error and omits Retry -> todo.
    const revStallCard = hostEl.querySelector('[data-task-id="t-st-rev"]')!;
    assert.ok(!revStallCard.textContent.includes('step limit') && !revStallCard.textContent.includes('step cap'));
    assert.deepEqual(
      actionBtns(revStallCard).map((b) => b.textContent),
      ['Details', 'Defer 4h', 'Park'],
    );

    // Blocked legacy circuit-open card: hides stale active_form, honest missing-error fallback, exposes Unblock.
    const blkCard = hostEl.querySelector('[data-task-id="t-st-blk"]')!;
    assert.ok(!blkCard.textContent.includes('Stale blocked step should stay hidden'));
    assert.ok(blkCard.textContent.includes('No error message was recorded'));
    assert.ok(actionBtns(blkCard).some((b) => b.textContent === 'Unblock'));

    // Legacy conflict-peeled card: shows 3 conflict paths + (+1 more).
    const peelCard = hostEl.querySelector('[data-task-id="t-st-peel"]')!;
    assert.ok(peelCard.textContent.includes('Pulled from merge train 2 times'));
    assert.ok(peelCard.textContent.includes('a.rs, b.rs, c.rs (+1 more)'));

    // Decision & review cards use explicit Reply / Request changes + Defer 4h labels and clamped prompt.
    const decCard = hostEl.querySelector('[data-task-id="t-ny-dec"]')!;
    assert.deepEqual(actionBtns(decCard).map((b) => b.textContent), ['Reply', 'Defer 4h']);
    assert.ok(decCard.querySelector('.imp-tasks-card-prompt')?.className.includes('is-clamped'));
    const revCard = hostEl.querySelector('[data-task-id="t-ny-rev"]')!;
    assert.deepEqual(actionBtns(revCard).map((b) => b.textContent), ['Approve', 'Request changes', 'Defer 4h']);

    // Direct 1-tap Retry sends PATCH without opening a Decide sub-row first.
    retryBtns[0]!.click();
    await new Promise((r) => setTimeout(r, 25));
    const retryCall = calls.find((c) => c.method === 'PATCH' && c.url.endsWith('/api/tasks/t-st-retry'));
    assert.ok(retryCall, '1-tap Retry triggers PATCH');
    assert.equal(retryCall.body?.['status'], 'todo');
    board.dispose();
    ac.abort();

    // Detail drawer for non-blocked stalled task shows stall box, expandable verbatim error (open preserved),
    // Last active label, and omits the misleading decision reply form.
    const detHost = currentFakeDoc.createElement('div');
    const detCtx = makeCtx({ view: 'tasks', task: 't-st-retry' });
    let detVer = 16;
    const det = tasksMod.mountTasksDetail(detHost as unknown as HTMLElement, detCtx.ctx, {
      client: {
        fetch: async () => new Response(JSON.stringify({
          ok: true,
          store_id: 'default',
          task: { ...tRetry, version: detVer, last_dispatch_error: rawStepErr },
          ancestors: [],
          children: [],
          origins: [],
          prerequisites: [],
          readiness: { ready: true, unblocks_count: 2 },
          timeline: [],
        }), { status: 200, headers: { 'content-type': 'application/json' } }),
      },
    });
    await new Promise((r) => setTimeout(r, 25));
    const decBanner = detHost.querySelector('.imp-tasks-detail-decision')!;
    assert.ok(decBanner.querySelector('.imp-tasks-stall'), 'detail renders stall diagnosis box');
    assert.equal(decBanner.querySelector('[data-part="decision-reply"]'), null, 'omits decision reply input on non-decision stall');
    const stallDet = decBanner.querySelector('[data-part="stall-details"]') as unknown as { open: boolean };
    assert.ok(stallDet, 'renders expandable full error on non-blocked stalled task');
    assert.ok(decBanner.querySelector('.imp-tasks-blocker-pre')?.textContent.includes(rawStepErr));
    stallDet.open = true;
    detVer = 17;
    await det.refresh();
    assert.equal(
      (detHost.querySelector('[data-part="stall-details"]') as unknown as { open: boolean })?.open,
      true,
      'preserves expanded stall details across refresh',
    );
    const metaKeys = detHost.querySelectorAll('.imp-tasks-meta-key').map((n) => n.textContent);
    assert.ok(metaKeys.includes('Last active') && !metaKeys.includes('Active'));
    det.dispose();
    detCtx.ac.abort();
  });

  it('renders context-rich expandable triage cards, escapes untrusted intake, preserves SSE expand, and isolates per-card busy + 409 reload', async () => {
    const now = Date.now();
    let extraVer = 1;
    let releaseFirstPost: (() => void) | null = null;
    let conflictOnUntrusted = true;
    const posts: Array<{ path: string; body: Record<string, unknown> }> = [];
    const navs: Array<Record<string, unknown>> = [];
    let serverTriage: Array<Record<string, unknown>> = [
      {
        id: 'fw-b-coord',
        title: '[health:coordination-axioms/dag-prose-only-parked-reason] 4 error findings',
        ask: 'task-125 cites task-88 without typed depends_on edge',
        source: 'health:coordination-axioms',
        kind: 'health_finding',
        author: 'health:coordination-axioms',
        trusted: true,
        priority: 1,
        areas: ['tasks'],
        action_path: '/api/flywheel/triage/fw-b-coord',
        expected_revision: 'rev-coord-1',
        updated_at: now - 3_600_000,
        context: {
          kind_label: 'Health check',
          source_label: 'Coordination Axioms',
          source_description: 'Bounded sweep of typed Store edges and task DAG links.',
          automated: true,
          blocks_landing: false,
          rule_id: 'dag-prose-only-parked-reason',
          rule_label: 'Missing dependency links',
          severity: 'error',
          headline: '4 tasks cite blockers without dependency links',
          summary: 'task `task-125` cites `task-88` in parked text only.',
          why_it_matters: 'Tasks cannot auto-unblock when prerequisites finish.',
          recommendation: 'Add typed depends_on edges instead of prose-only blockers.',
          caveat: 'Share exceeds 100% in an older snapshot; re-run before accepting.',
          scope_label: 'plugins/tasks',
          finding_count: 4,
          occurrence: 1,
          findings: [
            { summary: 'task `task-125` cites `task-88`', location: 'plugins/tasks' },
            { summary: 'task `task-239` cites `task-240`', location: 'plugins/tasks', detail: 'extra detail' },
          ],
          file_scopes: ['plugins/tasks'],
          related_tasks: [
            { id: 'task-125', exists: true, title: 'Receipt dedup', status: 'blocked' },
            { id: 'task-88', exists: true, title: 'Fast lane', status: 'blocked' },
            { id: 'task-239', exists: true, title: 'Page gate', status: 'blocked' },
            { id: 'task-999', exists: false },
          ],
          related_links: [
            { label: 'Flywheel health', view: 'flywheel', plugin: 'flywheel' },
            { label: 'Bad', view: 'javascript:evil' },
          ],
          last_seen_at: now - 600_000,
          accept_hint: 'Creates a P1 task to investigate and fix this finding.',
          reject_hint: 'Closes this occurrence without creating a task.',
        },
      },
      {
        id: 'fw-b-ext',
        title: '<img src=x onerror=alert(1)> `raw`\u202E',
        ask: 'External <script>bad()</script> body',
        source: 'github_issues',
        kind: 'issue',
        author: 'ext\u202Euser',
        trusted: false,
        priority: 2,
        areas: [],
        url: 'http://insecure.example.com/1',
        action_path: '/api/flywheel/triage/fw-b-ext',
        expected_revision: 'rev-ext-1',
        updated_at: now - 1_200_000,
        context: {
          kind_label: 'Issue',
          source_label: 'GitHub Issues',
          automated: false,
          re_triage_reason: 'defer_expired',
          why_it_matters: 'External issue awaiting sign-off before dispatch.',
          detail: 'Full <img src=y> detail',
        },
      },
    ];

    const client = {
      fetch: async (url: string, init?: RequestInit) => {
        const u = new URL(url, 'http://127.0.0.1');
        if (init?.method === 'POST' && u.pathname.startsWith('/api/flywheel/triage/')) {
          const body = JSON.parse(String(init.body ?? '{}')) as Record<string, unknown>;
          posts.push({ path: u.pathname, body });
          if (u.pathname.endsWith('/fw-b-coord')) {
            await new Promise<void>((res) => { releaseFirstPost = res; });
            serverTriage = serverTriage.filter((i) => i['id'] !== 'fw-b-coord');
            return new Response(JSON.stringify({ ok: true }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          if (conflictOnUntrusted) {
            conflictOnUntrusted = false;
            serverTriage = serverTriage.map((i) => (i['id'] === 'fw-b-ext' ? { ...i, expected_revision: 'rev-ext-2' } : i));
            return new Response(JSON.stringify({ ok: false, code: 'revision_conflict', error: 'Item updated since you started reviewing it.' }), {
              status: 409,
              headers: { 'content-type': 'application/json' },
            });
          }
          return new Response(JSON.stringify({ ok: true }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        if (u.pathname === '/api/tasks/summary') {
          return new Response(JSON.stringify({
            ok: true, store_id: 'default', preset: 'in_progress', count: 1, default_tab: 'global',
            needs_you_counts: { total: serverTriage.length, decision: 0, review: 0, triage: serverTriage.length, stalled: 0 },
            default_defer_ms: 14_400_000,
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({
          ok: true,
          store_id: 'default',
          tasks: [{ id: 't-bg', title: `Bg v${extraVer}`, status: 'in_progress', priority: 2, version: extraVer, updated_at: now, attention: null }],
          total: 1,
          proposals: [],
          triage_items: serverTriage,
          default_defer_ms: 14_400_000,
          dag_epoch: extraVer,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };

    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, ac, syncSig } = makeCtx({ tab: 'global' });
    const handle = tasksMod.mountTasksBoard(hostEl, ctx, {
      client,
      getViewerUserName: () => 'alice',
      navigate: (next) => { navs.push(next); },
    });
    await new Promise((r) => setTimeout(r, 30));

    const fakeHost = hostEl as unknown as FakeElement;
    const hint = fakeHost.querySelector('[data-part="triage-hint"]');
    assert.ok(hint?.textContent.includes('4h'), `expected triage bucket hint with 4h, got ${hint?.textContent}`);

    const card = fakeHost.querySelector('[data-triage-id="fw-b-coord"]')!;
    assert.ok(card);
    assert.equal(card.querySelector('[data-part="triage-headline"]')?.textContent, '4 tasks cite blockers without dependency links');
    assert.ok(card.querySelector('[data-part="triage-eyebrow"]')?.textContent.includes('Coordination Axioms'));
    assert.ok(card.querySelector('[data-part="triage-why"]')?.textContent.includes('cannot auto-unblock'));
    assert.ok(card.querySelector('[data-part="triage-caveat"]')?.textContent.includes('100%'));
    assert.ok(card.textContent.includes('Health check') && card.textContent.includes('Non-blocking'));
    assert.equal(card.textContent.includes('health_finding'), false, 'no raw snake_case kind badge');
    assert.equal(card.textContent.includes('· trusted'), false, 'no redundant trusted chip on automated check');
    assert.equal(card.querySelector('[data-part="triage-details"]'), null, 'starts collapsed');
    assert.equal(card.querySelectorAll('[data-view-link]').length, 1, 'invalid view slug dropped');
    assert.deepEqual(
      card.querySelector('.imp-tasks-triage-actions')!.querySelectorAll('imp-button').map((b) => b.textContent),
      ['Accept', 'Reject', 'Defer 4h'],
    );

    // Related task chip & view link navigate cleanly.
    card.querySelector('[data-task-link="task-125"]')!.click();
    card.querySelector('[data-view-link="flywheel"]')!.click();
    assert.deepEqual(navs, [{ view: 'tasks', task: 'task-125' }, { view: 'flywheel' }]);

    // Expand details and verify SSE refresh preserves expanded state & card DOM identity.
    card.querySelector('[data-part="triage-toggle"]')!.click();
    const expandedCard = fakeHost.querySelector('[data-triage-id="fw-b-coord"]')!;
    assert.equal(expandedCard.dataset['expanded'], 'true');
    const details = expandedCard.querySelector('[data-part="triage-details"]')!;
    assert.ok(details.textContent.includes('Showing 2 of 4 findings'));
    assert.ok(details.textContent.includes('Add typed depends_on edges'));
    assert.ok(details.textContent.includes('Receipt dedup'));
    assert.ok(details.textContent.includes('Missing (task-999)'));
    assert.ok(details.textContent.includes('Creates a P1 task'));

    extraVer = 2;
    syncSig.value = { ...syncSig.value, lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 220));
    assert.equal(fakeHost.querySelector('[data-triage-id="fw-b-coord"]'), expandedCard, 'SSE preserves expanded card DOM');

    // Untrusted card shows Untrusted + Snooze ended, escapes HTML/bidi, and strips non-https URL.
    const ext = fakeHost.querySelector('[data-triage-id="fw-b-ext"]')!;
    assert.ok(ext.textContent.includes('Untrusted'));
    assert.ok(ext.textContent.includes('Snooze ended'));
    assert.ok(ext.textContent.includes('<img src=x onerror=alert(1)> `raw`\\u{202E}'));
    assert.equal(ext.querySelectorAll('img').length, 0);
    assert.equal(ext.querySelectorAll('.imp-tasks-ext-link').length, 0);

    // Search/filter matches rule_label and related task ID.
    const parsed = tasksMod.parseTasksListResponse({ ok: true, store_id: 'default', tasks: [], total: 0, triage_items: serverTriage })!;
    const ny = tasksMod.buildNeedsYou([], { triageItems: parsed.triage_items });
    assert.deepEqual(
      tasksMod.filterNeedsYou(ny, { scope: '', status: '', filter: '', q: 'task-239' }).triage.map((e) => e.key),
      ['triage:fw-b-coord'],
    );

    // Per-card busy disables only fw-b-coord while fw-b-ext can still fire and reload on 409.
    expandedCard.querySelector('[data-action="defer"]')!.click();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(Boolean(fakeHost.querySelector('[data-triage-id="fw-b-coord"]')!.querySelector('[data-action="accept"]')!.disabled), true);
    assert.equal(Boolean(fakeHost.querySelector('[data-triage-id="fw-b-ext"]')!.querySelector('[data-action="accept"]')!.disabled), false);

    fakeHost.querySelector('[data-triage-id="fw-b-ext"]')!.querySelector('[data-action="accept"]')!.click();
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(fakeHost.querySelector('.imp-tasks-banner')?.textContent.includes('Item updated'));
    // Retry uses refreshed rev-ext-2.
    fakeHost.querySelector('[data-triage-id="fw-b-ext"]')!.querySelector('[data-action="accept"]')!.click();
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(posts.at(-1)?.body['expected_revision'], 'rev-ext-2');

    releaseFirstPost?.();
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(fakeHost.querySelector('[data-triage-id="fw-b-coord"]'), null);
    assert.equal(posts[0]?.body['action'], 'defer');
    assert.equal(typeof posts[0]?.body['defer_until_ms'], 'number');

    handle.dispose();
    ac.abort();
  });

  it('22. toggles Decide in place, scopes busy/loading per card & button, preserves drafts on error, and handles 409/store-switch', async () => {
    const now = Date.now();
    const jsonRes = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
    const makeStalled = (id: string, stallKind: 'retry_capped' | 'conflict_peeled', version = 1) =>
      mkTask({
        id,
        title: `Stalled ${id}`,
        status: 'todo',
        priority: 1,
        version,
        updated_at: now - 60_000,
        attention_reason: 'stalled',
        attention: {
          reason: 'stalled',
          ask: stallKind === 'retry_capped' ? 'retry-capped (2/2)' : 'peeled 2x · a.rs',
          unblocks_count: 1,
          since_ms: now - 60_000,
          stall_kind: stallKind,
          inline_actions: ['decide', 'defer'],
        },
      });
    const tDec = mkTask({
      id: 't-dec',
      title: 'Decision task',
      status: 'needs_decision',
      priority: 1,
      version: 2,
      updated_at: now - 60_000,
      attention_reason: 'decision',
      attention: { reason: 'decision', ask: 'Pick one', unblocks_count: 0, since_ms: now - 60_000, inline_actions: ['decide', 'defer'] },
    });
    let serverTasks = [
      makeStalled('t-cap-a', 'retry_capped', 1),
      makeStalled('t-cap-b', 'retry_capped', 1),
      makeStalled('t-peel', 'conflict_peeled', 1),
      tDec,
    ];
    const secondaryTasks = [makeStalled('t-cap-a', 'retry_capped', 10)];
    const proposals = [{
      id: 'p-1', title: 'Group tasks', rule: 'area', score: 0.8, area: 'ui',
      member_ids: ['t-cap-a'], members: [{ id: 't-cap-a', exists: true, title: 'Stalled t-cap-a', status: 'todo' }],
      updated_at: now, node_version: 1,
    }];
    const triageItems = [{
      id: 'tr-1', kind: 'health_finding', source: 'health:test', trusted: true, priority: 1,
      title: 'Finding 1', ask: 'Check it', areas: ['ui'], updated_at: now,
      action_path: '/api/flywheel/triage/tr-1',
    }];
    const inboxItems = [{
      id: 'ib-1', kind: 'input_request', reason: 'decision', title: 'Inbox Q', ask: 'Answer?',
      requester: 'agent:lead', since_ms: now, one_way: false, options: ['Yes'],
    }];
    const listPayload = (storeId: string) => ({
      ok: true,
      store_id: storeId,
      tasks: storeId === 'secondary' ? secondaryTasks : serverTasks,
      total: storeId === 'secondary' ? secondaryTasks.length : serverTasks.length,
      next_cursor_ts: null,
      next_cursor_id: null,
      proposals: storeId === 'secondary' ? [] : proposals,
      triage_items: storeId === 'secondary' ? [] : triageItems,
      inbox_items: storeId === 'secondary' ? [] : inboxItems,
      dag_epoch: 1,
    });

    const summary = tasksMod.parseTasksSummaryPayload({
      ok: true, preset: 'in_progress', count: 1, default_tab: 'global',
    });
    const pendingPatches: Array<{ url: string; body: Record<string, unknown>; resolve: (r: Response) => void }> = [];
    const pendingGets: Array<{ url: string; signal?: AbortSignal; resolve: (r: Response) => void }> = [];
    let holdGets = false;
    let getCount = 0;
    let abortedGets = 0;

    const hostEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(hostEl);
    const { ctx, ac, syncSig, dispatches } = makeCtx({ view: 'tasks', tab: 'global' });
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, {
      getSummary: () => summary,
      client: {
        fetch(url, init) {
          const u = String(url);
          const method = (init?.method ?? 'GET').toUpperCase();
          if (method === 'GET') {
            getCount += 1;
            init?.signal?.addEventListener('abort', () => { abortedGets += 1; }, { once: true });
            const sid = u.includes('store_id=secondary') ? 'secondary' : 'default';
            if (holdGets) {
              return new Promise<Response>((resolve) => {
                pendingGets.push({ url: u, ...(init?.signal ? { signal: init.signal } : {}), resolve });
              });
            }
            return Promise.resolve(jsonRes(listPayload(sid)));
          }
          const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
          return new Promise<Response>((resolve) => {
            pendingPatches.push({ url: u, body, resolve });
          });
        },
      },
    });
    await new Promise((r) => setTimeout(r, 25));

    const contentEl = hostEl.querySelector('.imp-tasks-content')!;
    let contentReplaces = 0;
    const origReplace = contentEl.replaceChildren.bind(contentEl);
    contentEl.replaceChildren = (...nodes: FakeElement[]) => {
      contentReplaces += 1;
      origReplace(...nodes);
    };
    const btnByText = (root: FakeElement, text: string) =>
      root.querySelectorAll('imp-button').find((b) => b.textContent.trim() === text)!;
    const isLoading = (b: FakeElement) => Boolean((b as unknown as { loading?: boolean }).loading);

    const btnByAction = (root: FakeElement, action: string) =>
      root.querySelectorAll('imp-button').find((b) => b.dataset['action'] === action)!;

    // 1. Toggle inline Reply (data-action="decide") in place: 0 contentEl wipes, preserves card & sibling DOM identity, sets aria-expanded.
    const cardA = hostEl.querySelector('[data-task-id="t-cap-a"]')!;
    const cardB = hostEl.querySelector('[data-task-id="t-cap-b"]')!;
    const decCard0 = hostEl.querySelector('[data-task-id="t-dec"]')!;
    const triageCard = hostEl.querySelector('[data-triage-id="tr-1"]')!;
    const propCard = hostEl.querySelector('[data-proposal-id="p-1"]')!;
    const inboxCard = hostEl.querySelector('[data-inbox-id="ib-1"]')!;
    const replyDec = btnByAction(decCard0, 'decide');
    assert.equal(replyDec.getAttribute('aria-expanded'), 'false');
    replyDec.click();
    assert.equal(contentReplaces, 0, 'opening Reply panel must not wipe contentEl');
    assert.equal(hostEl.querySelector('[data-task-id="t-dec"]'), decCard0);
    assert.equal(hostEl.querySelector('[data-task-id="t-cap-a"]'), cardA);
    assert.equal(hostEl.querySelector('[data-triage-id="tr-1"]'), triageCard);
    assert.equal(hostEl.querySelector('[data-proposal-id="p-1"]'), propCard);
    assert.equal(hostEl.querySelector('[data-inbox-id="ib-1"]'), inboxCard);
    assert.equal(replyDec.getAttribute('aria-expanded'), 'true');
    assert.ok(decCard0.querySelector('input'));

    // Escape closes inline Reply panel in place with 0 contentEl wipes (focus trigger outside input).
    replyDec.focus();
    currentFakeDoc.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    assert.equal(contentReplaces, 0, 'Escape closing Reply panel must not wipe contentEl');
    assert.equal(replyDec.getAttribute('aria-expanded'), 'false');
    assert.equal(decCard0.querySelector('input'), null);

    // 2. Click 1-tap Retry on card A: immediate t=0ms loading on Retry only, sibling cards stay enabled.
    const retryA = btnByAction(cardA, 'retry');
    retryA.click();
    assert.equal(contentReplaces, 0, 'starting mutation must not wipe contentEl');
    assert.equal(pendingPatches.length, 1);
    assert.equal(isLoading(retryA), true, 'clicked Retry shows loading immediately');
    assert.equal(Boolean(retryA.disabled), false, 'loading button stays loading (not disabled-dimmed)');
    assert.equal(Boolean(btnByAction(cardA, 'defer').disabled), true);
    assert.equal(Boolean(btnByAction(cardA, 'park').disabled), true);
    assert.equal(Boolean(btnByAction(cardA, 'inspect').disabled), false, 'Details stays clickable');
    for (const other of [cardB, triageCard, propCard, inboxCard, decCard0]) {
      for (const b of other.querySelectorAll('imp-button')) {
        assert.equal(Boolean(b.disabled), false, `sibling button ${b.textContent} must stay enabled`);
        assert.equal(isLoading(b), false, `sibling button ${b.textContent} must not show loading`);
      }
    }

    // Clicking the options row (e.g. pointer-events:none click-through on disabled button) must not open drawer.
    const navsBefore = dispatches.length;
    cardA.querySelector('.imp-tasks-options-row')!.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    assert.equal(dispatches.length, navsBefore, 'action row click must not open task drawer');

    // Mid-flight SSE refresh with changed unrelated task keeps A busy and all siblings enabled.
    serverTasks = serverTasks.map((t) => (t.id === 't-dec' ? { ...t, updated_at: now - 1_000 } : t));
    await board.refresh();
    const cardAAfter = hostEl.querySelector('[data-task-id="t-cap-a"]')!;
    assert.equal(isLoading(btnByAction(cardAAfter, 'retry')), true);
    assert.equal(Boolean(btnByAction(hostEl.querySelector('[data-task-id="t-cap-b"]')!, 'retry').disabled), false);
    assert.equal(Boolean(btnByText(hostEl.querySelector('[data-triage-id="tr-1"]')!, 'Accept').disabled), false);

    // 3. Concurrent Retry on card B while A is still in flight + stale in-flight GET must not resurrect B.
    holdGets = true;
    void board.refresh(); // starts stale GET #1 before B resolves
    assert.equal(pendingGets.length, 1);
    const staleSnapshot = listPayload('default');

    const cardBCur = hostEl.querySelector('[data-task-id="t-cap-b"]')!;
    btnByAction(cardBCur, 'retry').click();
    assert.equal(pendingPatches.length, 2, 'card B mutates concurrently while card A is in flight');
    const patchB = pendingPatches.find((p) => p.url.includes('/t-cap-b'))!;
    assert.deepEqual(
      {
        status: patchB.body['status'],
        parked_reason: patchB.body['parked_reason'],
        remove_tags: patchB.body['remove_tags'],
        comment: patchB.body['comment'],
      },
      {
        status: 'todo',
        parked_reason: '',
        remove_tags: ['parked', 'circuit-open'],
        comment: 'Retry requested',
      },
      'UI Retry must clear both parked and circuit-open tags plus parked_reason',
    );
    const offlineMod = await import('../tasks_offline.ts');
    let capturedOps: readonly unknown[] = [];
    await offlineMod.enqueueTaskUpdate(
      {
        sync: { value: 'offline' },
        outbox: { value: [] },
        enqueue: async (req: { ops: readonly unknown[] }) => {
          capturedOps = req.ops;
          return { ...req, id: 'ob-1', created_at: 1, attempts: 0, status: 'pending' };
        },
      } as unknown as Parameters<typeof offlineMod.enqueueTaskUpdate>[0],
      't-cap-b',
      offlineMod.buildTaskRetryUpdate(),
    );
    const retryPatch = (capturedOps[0] as { PatchNode: { patch: Record<string, unknown> } }).PatchNode.patch;
    assert.equal(retryPatch['parked'], null);
    assert.equal(retryPatch['parked_stage'], null);
    assert.equal(retryPatch['parked_reason'], null);
    assert.equal(retryPatch['circuit_open'], null);
    assert.equal(retryPatch['blocked_kind'], null);
    patchB.resolve(jsonRes({ ok: true, store_id: 'default', node_version: 2 }));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(
      hostEl.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-cap-b"]'),
      null,
      'retry_capped task leaves Needs You immediately on 200 before reload finishes',
    );
    assert.equal(abortedGets, 0, 'post-mutation refresh must not abort in-flight GET');
    assert.equal(pendingGets.length, 1, 'post-mutation refresh coalesces behind active GET');

    // Resolve stale GET #1: B must stay out of Needs You, and exactly 1 trailing GET starts.
    pendingGets.shift()!.resolve(jsonRes(staleSnapshot));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(
      hostEl.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-cap-b"]'),
      null,
      'stale pre-mutation GET must not resurrect locally retried task',
    );
    assert.equal(pendingGets.length, 1, 'exactly one trailing GET runs after stale GET');
    serverTasks = serverTasks.map((t) =>
      t.id === 't-cap-b' ? { ...t, version: 2, attention: null, attention_reason: null } : t,
    );
    pendingGets.shift()!.resolve(jsonRes(listPayload('default')));
    await new Promise((r) => setTimeout(r, 15));
    holdGets = false;

    // 4. Card A fails with 409: re-enables immediately and triggers reload.
    const getsBefore409 = getCount;
    const patchA = pendingPatches.find((p) => p.url.includes('/t-cap-a'))!;
    patchA.resolve(jsonRes({ ok: false, error: 'version conflict' }, 409));
    await new Promise((r) => setTimeout(r, 15));
    const cardA409 = hostEl.querySelector('[data-task-id="t-cap-a"]')!;
    assert.equal(isLoading(btnByAction(cardA409, 'retry')), false);
    assert.equal(Boolean(btnByAction(cardA409, 'defer').disabled), false);
    assert.equal(Boolean(btnByAction(cardA409, 'park').disabled), false);
    assert.ok(getCount > getsBefore409, '409 triggers reload');

    // 5. Inline reply draft stays intact and panel stays open on 500 error.
    const decCard = hostEl.querySelector('[data-task-id="t-dec"]')!;
    btnByAction(decCard, 'decide').click();
    const inp = decCard.querySelector('input')!;
    inp.value = 'Keep my draft';
    inp.dispatchEvent(new FakeEvent('input', { bubbles: true }));
    btnByText(decCard, 'Send').click();
    const patchDec = pendingPatches.at(-1)!;
    assert.equal(isLoading(btnByText(decCard, 'Send')), true);
    assert.equal(Boolean(inp.disabled), true);
    patchDec.resolve(jsonRes({ ok: false, error: 'server boom' }, 500));
    await new Promise((r) => setTimeout(r, 15));
    const inpAfter = hostEl.querySelector('[data-task-id="t-dec"]')!.querySelector('input')!;
    assert.ok(inpAfter, 'reply form stays open on 500');
    assert.equal(inpAfter.value, 'Keep my draft');
    assert.equal(Boolean(inpAfter.disabled), false);
    assert.equal(isLoading(btnByText(hostEl.querySelector('[data-task-id="t-dec"]')!, 'Send')), false);

    // 6. conflict_peeled is NOT optimistically hidden on 200; single GET (no self-cancel) after mutation.
    holdGets = true;
    const getsBeforePeel = getCount;
    const abortsBeforePeel = abortedGets;
    const peelCard = hostEl.querySelector('[data-task-id="t-peel"]')!;
    btnByAction(peelCard, 'retry').click();
    pendingPatches.at(-1)!.resolve(jsonRes({ ok: true, store_id: 'default', node_version: 2 }));
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(
      hostEl.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-peel"]'),
      'conflict_peeled stays visible until server reload reconciles',
    );
    assert.equal(getCount - getsBeforePeel, 1, 'mutation triggers exactly 1 GET (no epoch double-fetch)');
    assert.equal(abortedGets - abortsBeforePeel, 0, 'mutation reload must not self-cancel');
    pendingGets.shift()!.resolve(jsonRes(listPayload('default')));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(getCount - getsBeforePeel, 1, 'no redundant trailing GET from self-bumped epoch');
    holdGets = false;

    // 7. Store switch while PATCH on default is in flight: stale 200 cannot touch secondary or its busy token.
    btnByAction(hostEl.querySelector('[data-task-id="t-cap-a"]')!, 'retry').click();
    const staleDefaultPatch = pendingPatches.at(-1)!;
    syncSig.value = { ...syncSig.peek(), storeId: 'secondary', lastSeq: 0 };
    await new Promise((r) => setTimeout(r, 20));
    const secCard = hostEl.querySelector('[data-task-id="t-cap-a"]')!;
    assert.equal(isLoading(btnByAction(secCard, 'retry')), false, 'secondary card starts clean');
    assert.equal(Boolean(btnByAction(secCard, 'defer').disabled), false, 'secondary card starts unlocked');
    btnByAction(secCard, 'retry').click();
    const secPatch = pendingPatches.at(-1)!;
    staleDefaultPatch.resolve(jsonRes({ ok: true, store_id: 'default', node_version: 2 }));
    await new Promise((r) => setTimeout(r, 15));
    const secCardStill = hostEl.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-cap-a"]')!;
    assert.ok(secCardStill, 'stale default PATCH must not dismiss secondary task');
    assert.equal(isLoading(btnByAction(secCardStill, 'retry')), true, 'stale default PATCH must not clear secondary token');
    secPatch.resolve(jsonRes({ ok: true, store_id: 'secondary', node_version: 11 }));
    await new Promise((r) => setTimeout(r, 15));

    // 8. CSS tap-highlight & fine-pointer hover guard.
    const css = readFileSync(resolve(TASKS_UI, 'tasks.css'), 'utf8');
    assert.match(css, /-webkit-tap-highlight-color:\s*transparent;/);
    assert.match(css, /@media\s*\(hover:\s*hover\)\s*and\s*\(pointer:\s*fine\)\s*\{\s*\.imp-tasks-card:hover\s*\{/);

    board.dispose();
    ac.abort();
    hostEl.remove();
  });

  it('23. coalesces board SSE reloads without abort-starvation and skips actor-heartbeat overlay churn', async () => {
    const jsonRes = (body: unknown) =>
      new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
    const summary = tasksMod.parseTasksSummaryPayload({ ok: true, preset: 'in_progress', count: 0, default_tab: 'global' });
    const calls: Array<{ url: string; signal?: AbortSignal; resolve: (r: Response) => void }> = [];
    const hostEl = currentFakeDoc.createElement('div');
    const { ctx, ac, syncSig } = makeCtx({ view: 'tasks', tab: 'global' });
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, {
      getSummary: () => summary,
      client: {
        fetch(url, init) {
          return new Promise<Response>((resolve) => {
            calls.push({ url: String(url), ...(init?.signal ? { signal: init.signal } : {}), resolve });
          });
        },
      },
    });
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls.length, 1);

    // Two SSE bursts past the 160ms debounce while initial GET is still in flight.
    syncSig.value = { ...syncSig.peek(), lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 190));
    syncSig.value = { ...syncSig.peek(), lastSeq: 3 };
    await new Promise((r) => setTimeout(r, 190));
    assert.equal(calls.length, 1, 'must not start overlapping same-scope board GET');
    assert.equal(calls[0]!.signal?.aborted, false, 'must not abort in-flight same-scope board GET');

    const payload = (title: string) => ({
      ok: true, store_id: 'default',
      tasks: [mkTask({ id: 't-1', title, status: 'in_progress', priority: 1, updated_at: 1000 })],
      total: 1, next_cursor_ts: null, next_cursor_id: null, proposals: [], dag_epoch: 1,
    });
    calls[0]!.resolve(jsonRes(payload('First')));
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(hostEl.textContent.includes('First'));
    assert.equal(calls.length, 2, 'runs exactly one coalesced trailing GET');

    // Mode change (global -> explore) aborts the in-flight trailing GET immediately.
    board.setTab('explore');
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(calls[1]!.signal?.aborted, true, 'mode switch aborts stale in-flight GET');
    assert.equal(calls.length, 3);
    assert.ok(calls[2]!.url.includes('view=explore'));
    calls[2]!.resolve(jsonRes(payload('Explore')));
    await new Promise((r) => setTimeout(r, 15));
    board.dispose();
    ac.abort();

    // Actor-heartbeat overlay reader skips onChange when (id, deleted, human/agent) is unchanged.
    const detailMod = await import('../tasks_detail.ts');
    const actorSig = reactive.signal({
      items: [{ id: 'agent:w1', tags: ['actor', 'agent'], body: { heartbeat_ms: 1 } }],
    });
    const rAc = new AbortController();
    let changes = 0;
    const reader = detailMod.createTaskStoreOverlayReader(
      makeCtx({ view: 'tasks' }).ctx,
      {
        state: {
          node: () => reactive.signal({ id: 't-1', tags: ['task'], body: {} }),
          query: () => actorSig,
        } as never,
      },
      rAc.signal,
      () => { changes += 1; },
    );
    reader.ensureHydrated(['t-1']);
    assert.equal(changes, 0);
    // Heartbeat-only update (new object/body, same id & kind) -> 0 onChange calls.
    actorSig.value = { items: [{ id: 'agent:w1', tags: ['actor', 'agent', 'busy'], body: { heartbeat_ms: 2 } }] };
    assert.equal(changes, 0, 'actor heartbeat must not trigger board re-render');
    // New actor -> fires onChange.
    actorSig.value = {
      items: [
        { id: 'agent:w1', tags: ['actor', 'agent'], body: { heartbeat_ms: 2 } },
        { id: 'human:alice', tags: ['actor', 'human'], body: {} },
      ],
    };
    assert.equal(changes, 1);
    reader.dispose();
    rAc.abort();
  });
});
