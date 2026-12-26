// Unit + Light-DOM interaction tests for `tasks.board` & `tasks.detail` (`specs/tasks.md`).
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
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
  pointerType: string | undefined;
  isPrimary: boolean | undefined;
  relatedTarget: FakeElement | null = null;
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
    if (typeof init['pointerType'] === 'string') this.pointerType = init['pointerType'];
    if (typeof init['isPrimary'] === 'boolean') this.isPrimary = init['isPrimary'];
    if (init['relatedTarget'] instanceof FakeElement) this.relatedTarget = init['relatedTarget'];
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
  hidden = false;
  visibilityState: 'visible' | 'hidden' = 'visible';
  readonly body: FakeElement;
  readonly documentElement: FakeElement;
  defaultView: {
    innerWidth: number;
    navigator?: { onLine?: boolean; connection?: Record<string, unknown> | null };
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

// Eagerly initialize Node's lazy MessageEvent before stubbing globalThis.Event so BroadcastChannel works.
void globalThis.MessageEvent;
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

const [keyMod, reactive, widgetsMod, tasksMod, boardMod] = await Promise.all([
  import('@imp/core/key'),
  import('@imp/core/reactive'),
  import('@imp/core/widgets'),
  import('../index.ts'),
  import('../tasks_board.ts'),
]);

const TASKS_SHORTCUTS = JSON.parse(
  execFileSync(
    'python3',
    ['-c', 'import json,sys,tomllib; print(json.dumps(tomllib.loads(open(sys.argv[1]).read()).get("ui",{}).get("shortcuts",[])))', resolve(REPO_ROOT, 'plugins/tasks/plugin.toml')],
    { encoding: 'utf8' },
  ),
) as Array<{ command: string; chord: string; when?: string }>;

function makeKeyHost(sig: AbortSignal) {
  const cmds = new Map<string, import('@imp/core/dispatch').CommandSpec>();
  const keyEngine = keyMod.createKeyEngine({
    preset: 'minimal',
    target: currentFakeDoc as unknown as EventTarget,
    signal: sig,
    getDoor: (id) => cmds.get(id)?.door ?? 'read',
    onDispatch: (req) => {
      void cmds.get(req.command)?.run(
        (req.args ?? {}) as Record<string, unknown>,
        { source: 'keyboard', target: req.target } as import('@imp/core/dispatch').CommandContext,
      );
    },
  });
  keyEngine.setContext('view.id', 'tasks');
  keyEngine.register(
    TASKS_SHORTCUTS.filter((s) => s.chord).map((s) => ({
      chord: s.chord,
      command: s.command,
      ...(s.when ? { when: s.when } : {}),
      layer: 'plugin' as const,
    })),
    { signal: sig },
  );
  const registerCommand = (raw: unknown, cmdSig?: AbortSignal): (() => void) => {
    const spec = raw as import('@imp/core/dispatch').CommandSpec;
    cmds.set(spec.id, spec);
    const off = () => { if (cmds.get(spec.id) === spec) cmds.delete(spec.id); };
    cmdSig?.addEventListener('abort', off, { once: true });
    return off;
  };
  return { keyEngine, registerCommand };
}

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
  const scopedListeners = new Set<(ev: { kind: 'delta'; storeId: string; ops: readonly unknown[] }) => void>();
  const emitTaskDelta = (id = 'task-1', tags: readonly string[] = ['task'], storeId = syncSig.peek().storeId) => {
    const ev = { kind: 'delta' as const, storeId, ops: [{ op: 'node.put', id, tags }] };
    for (const fn of [...scopedListeners]) fn(ev);
  };
  const ctx = {
    paneId: 'pane:tasks',
    params: paramsSig,
    state: { sync: syncSig } as unknown as import('@imp/core/mount').UiState,
    subscribeScopedDelta: (_f: unknown, fn: (ev: { kind: 'delta'; storeId: string; ops: readonly unknown[] }) => void) => {
      scopedListeners.add(fn);
      return () => { scopedListeners.delete(fn); };
    },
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
  return { ctx: ctx as unknown as import('@imp/core/widgets').WidgetContext, ac, paramsSig, syncSig, dispatches, emitTaskDelta };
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

  it('2. resolves 3-tab Global | Explore | Pipeline default_tab, redirects legacy tabs, and keeps latched tab stable across SSE', async () => {
    // Legacy auto/attention/unknown normalize to global; explicit explore and pipeline win.
    assert.equal(tasksMod.resolveInitialTasksTab('', 'auto', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'attention', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'explore', null), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('attention', 'explore', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('pipeline', 'explore', null), 'pipeline');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'pipeline', null), 'pipeline');
    assert.equal(tasksMod.resolveInitialTasksTab('unknown', 'explore', null), 'global');
    assert.equal(tasksMod.resolveInitialTasksTab('explore', 'global', null), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'global', null, 'ws-1'), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('', 'global', null, 'batch:83'), 'global');
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'attention' }).needsTabRedirect, true);
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'unknown' }).needsTabRedirect, true);
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'pipeline' }).needsTabRedirect, undefined);
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'explore' }).needsTabRedirect, undefined);
    const exploreSummary = tasksMod.parseTasksSummaryPayload({ preset: 'needs_you', count: 4, default_tab: 'explore' });
    assert.equal(tasksMod.resolveInitialTasksTab('', null, exploreSummary), 'explore');
    assert.equal(tasksMod.resolveInitialTasksTab('global', null, exploreSummary), 'global');

    // Live 0 <-> 1 flip never yanks the user off their latched tab; legacy tab=attention redirects via replace.
    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const { ctx, syncSig, ac } = makeCtx({ tab: 'attention' });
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

    // Non-flywheel fallback group when mergeTrain is null (no duplicate "— expand" suffix).
    const gpNoTrain = tasksMod.projectGlobalView(tasks, { nowMs: now, mergeTrain: null });
    assert.equal(gpNoTrain.approvedBatches[0]!.label, '2 approved \u00b7 awaiting close');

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
    const detailRule = /^\s*\.imp-tasks-detail\s*\{([^}]*)\}/m.exec(css)?.[1] ?? '';
    assert.match(detailRule, /flex:\s*1\s+1\s+0%/);
    assert.match(detailRule, /overflow-y:\s*auto\b/);
    assert.match(detailRule, /overflow-x:\s*hidden\b/);
    assert.match(detailRule, /min-block-size:\s*0\b/);
    assert.match(detailRule, /max-block-size:\s*100%/);
    assert.match(detailRule, /overscroll-behavior:\s*contain\b/);
    assert.match(detailRule, /-webkit-overflow-scrolling:\s*touch\b/);
    assert.match(detailRule, /touch-action:\s*pan-y\b/);
    assert.match(detailRule, /--imp-reserve-bottom/);
    const drawerRule = /\.imp-tasks-inline-drawer\s*\{([^}]*)\}/.exec(css)?.[1] ?? '';
    assert.doesNotMatch(drawerRule, /overflow-y:\s*(?:auto|scroll)\b/, 'avoid nested scroller around .imp-tasks-detail');
    assert.match(drawerRule, /min-block-size:\s*0\b/);
    const hostDrawerRule = /imp-drawer\.imp-tasks-detail-drawer\s*\{([^}]*)\}/.exec(css)?.[1] ?? '';
    assert.match(hostDrawerRule, /flex:\s*1\s+1\s+0%/);
    assert.match(hostDrawerRule, /overflow:\s*clip\b/);
    assert.match(hostDrawerRule, /overscroll-behavior:\s*auto\b/);
    assert.match(hostDrawerRule, /touch-action:\s*auto\b/);
    assert.match(hostDrawerRule, /contain:\s*none\b/);
    const mobileCloseRule = /\[data-mobile-detail='true'\]\s+\.imp-tasks-detail\s+\[data-action='close-detail'\]\s*\{([^}]*)\}/.exec(css)?.[1] ?? '';
    assert.match(mobileCloseRule, /display:\s*none\b/);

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
    const { ctx, paramsSig, syncSig, ac, emitTaskDelta } = makeCtx({ task: 't-1' });
    const handle = tasksMod.mountTasksDetail(hostEl, ctx, { client: mockClient });
    await new Promise((r) => setTimeout(r, 25));

    const shell = (hostEl as unknown as FakeElement).querySelector('.imp-tasks-detail');
    assert.ok(shell, 'expected .imp-tasks-detail root');
    assert.equal(shell.getAttribute('data-part'), 'scroll', 'matches workbench findViewScrollContainer');
    assert.equal(shell.tabIndex, 0, 'keyboard-focusable scroll container');

    const replaceArities: number[] = [];
    const removedChildren: FakeElement[] = [];
    const origReplace = shell.replaceChildren.bind(shell);
    shell.replaceChildren = (...nodes: FakeElement[]) => {
      replaceArities.push(nodes.length);
      origReplace(...nodes);
      // Simulate a browser clamping scrollTop to 0 during child replacement.
      shell.scrollTop = 0;
    };
    const origRemove = shell.removeChild.bind(shell);
    shell.removeChild = (node: FakeElement) => {
      removedChildren.push(node);
      const out = origRemove(node);
      // Simulate a browser clamping scrollTop to 0 while swapping the detail body.
      shell.scrollTop = 0;
      return out;
    };

    const head1 = shell.querySelector('.imp-tasks-detail-head');
    const body1 = shell.querySelector('.imp-tasks-detail-body');
    const footer1 = shell.querySelector('.imp-tasks-detail-footer');
    const hist1 = shell.querySelector('.imp-tasks-collapsible');
    assert.ok(head1 && body1 && footer1 && hist1);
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

    // Changed SSE refresh swaps only body in place (head/footer stay connected) and restores scrollTop + open <details>.
    t1Version = 2;
    t1Active = 'Updated step';
    syncSig.value = { state: 'live', lastSeq: 3, pendingOps: 0, storeId: 'default', lastError: null };
    emitTaskDelta('task:t-1');
    await new Promise((r) => setTimeout(r, 240));
    assert.deepEqual(replaceArities, [], 'changed same-task payload must not wipe shell via replaceChildren');
    assert.deepEqual(removedChildren, [body1], 'only prior body is removed; head and footer stay connected');
    assert.equal(shell.querySelector('.imp-tasks-detail-head'), head1);
    assert.equal(shell.querySelector('.imp-tasks-detail-footer'), footer1);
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

  it('5c. task-fw-f09431b91a41eb29: tasks.detail filters heartbeat SSE, scopes actor sig, defers mid-touch swaps, uses passive pointerdown & tags close-detail', async () => {
    const baseTs = Date.now() - 60_000;
    let ver = 1;
    let active = 'Step 1';
    let failNext = false;
    let fetches = 0;
    let serverSeq = 10;
    let deltaListener: ((ev: Record<string, unknown>) => void) | null = null;
    const actorsSig = reactive.signal<{ items: Array<{ id: string; tags: string[]; body: Record<string, unknown> }> }>({
      items: [{ id: 'agent:alice', tags: ['actor', 'agent'], body: {} }],
    });
    const makePayload = (id: string) => ({
      ok: true,
      store_id: 'default',
      task: {
        id,
        title: `Task ${id}`,
        description: 'Ping @alice and [docs](https://example.com)',
        status: 'in_progress',
        priority: 1,
        active_form: id === 't-d1' ? active : 'Other',
        tags: ['ui'],
        version: id === 't-d1' ? ver : 1,
        updated_at: baseTs,
      },
      discussion_thread_id: 'th-d1',
      activity_thread_id: 'act-d1',
      ancestors: [],
      children: [],
      origins: [],
      prerequisites: [],
      readiness: { ready: true, unblocks_count: 0 },
      timeline: [],
      thread: [],
    });
    const pointerOpts: Array<{ type: string; passive: boolean | undefined }> = [];
    const origAdd = FakeElement.prototype.addEventListener;
    FakeElement.prototype.addEventListener = function (
      this: FakeElement,
      type: string,
      fn: (ev: FakeEvent) => void,
      opts?: { once?: boolean; signal?: AbortSignal; passive?: boolean },
    ): void {
      if (type === 'pointerdown' || type === 'pointerup') {
        pointerOpts.push({ type, passive: opts?.passive });
      }
      origAdd.call(this, type, fn, opts);
    };
    const { ctx, paramsSig, syncSig, ac } = makeCtx({ task: 't-d1' });
    syncSig.value = { phase: 'live', lastSeq: 10, pendingCount: 0, storeId: 'default' };
    const hostEl = currentFakeDoc.createElement('div') as unknown as HTMLElement;
    const mockClient = {
      fetch: async (url: string) => {
        fetches += 1;
        if (failNext) {
          return new Response(JSON.stringify({ error: 'boom' }), { status: 500 });
        }
        const id = url.includes('/t-d2') ? 't-d2' : 't-d1';
        return new Response(JSON.stringify(makePayload(id)), {
          status: 200,
          headers: {
            'content-type': 'application/json',
            etag: `W/"u:${serverSeq}:v:h${ver}"`,
          },
        });
      },
    };
    let handle: ReturnType<typeof tasksMod.mountTasksDetail>;
    try {
      handle = tasksMod.mountTasksDetail(hostEl, ctx, {
        client: mockClient,
        minRefreshIntervalMs: 0,
        state: {
          sync: syncSig as never,
          query: (spec: { anyTags?: readonly string[] }) =>
            (spec.anyTags?.includes('actor') ? actorsSig : reactive.signal({ items: [] })) as never,
        },
        subscribeStoreDelta: (fn: (ev: never) => void) => {
          deltaListener = fn as unknown as (ev: Record<string, unknown>) => void;
          return () => { deltaListener = null; };
        },
      });
      await new Promise((r) => setTimeout(r, 30));
    } finally {
      FakeElement.prototype.addEventListener = origAdd;
    }

    const shell = (hostEl as unknown as FakeElement).querySelector('.imp-tasks-detail')!;
    assert.ok(shell);
    assert.equal(fetches, 1, 'initial load fetches once');
    assert.ok(pointerOpts.length > 0 && pointerOpts.every((o) => o.passive === true), `expected passive pointer listeners, got ${JSON.stringify(pointerOpts)}`);
    assert.ok(shell.querySelector('[data-action="close-detail"]'), 'header close tagged');

    // Heartbeat SSE + unrelated chat message + seq bump ahead of serverSeq fire 0 reloads.
    serverSeq = 10;
    for (let i = 1; i <= 5; i += 1) {
      deltaListener?.({
        kind: 'delta',
        lastSeq: 10 + i,
        ops: [
          { kind: 'put_node', node: { id: `agent:worker-${i}`, tags: ['actor', 'agent', 'task:t-d1'], body: {} } },
          { kind: 'put_node', node: { id: `msg-other-${i}`, tags: ['message'], body: { thread_id: 'th-other', text: 'hi' } } },
        ],
      });
      syncSig.value = { phase: 'live', lastSeq: 10 + i, pendingCount: 0, storeId: 'default' };
    }
    await new Promise((r) => setTimeout(r, 240));
    assert.equal(fetches, 1, 'heartbeat and unrelated message deltas must not reload tasks.detail');

    // Unrelated actor joining/leaving must not rebuild the detail body DOM.
    const bodyBeforeActor = shell.querySelector('.imp-tasks-detail-body');
    actorsSig.value = {
      items: [
        { id: 'agent:alice', tags: ['actor', 'agent'], body: {} },
        { id: 'agent:worker-unrelated-99', tags: ['actor', 'agent'], body: {} },
      ],
    };
    assert.equal(shell.querySelector('.imp-tasks-detail-body'), bodyBeforeActor, 'unrelated actor churn keeps body DOM');

    // Message targeting the open task's discussion thread reloads once (no heartbeat-driven pendingReload loop).
    deltaListener?.({
      kind: 'delta',
      lastSeq: 16,
      ops: [{ kind: 'put_node', node: { id: 'msg-rel-1', tags: ['message'], body: { thread_id: 'th-d1', text: 'update' } } }],
    });
    syncSig.value = { phase: 'live', lastSeq: 16, pendingCount: 0, storeId: 'default' };
    await new Promise((r) => setTimeout(r, 260));
    assert.equal(fetches, 2, 'active-thread message reloads once without looping on stale serverSeq');

    // Offline -> live recovery reloads even without a delta event.
    syncSig.value = { phase: 'offline', lastSeq: 16, pendingCount: 0, storeId: 'default' };
    syncSig.value = { phase: 'live', lastSeq: 17, pendingCount: 0, storeId: 'default' };
    await new Promise((r) => setTimeout(r, 260));
    assert.equal(fetches, 3, 'recoveredLive triggers detail reload');

    // Active touch gesture defers same-task DOM swap (including multi-touch) and flushes on final touchend.
    shell.scrollTop = 310;
    const bodyBeforeTouch = shell.querySelector('.imp-tasks-detail-body');
    shell.dispatchEvent(new FakeEvent('touchstart', { bubbles: true }));
    ver = 2;
    active = 'Step 2';
    await handle.refresh();
    assert.equal(shell.querySelector('.imp-tasks-detail-body'), bodyBeforeTouch, 'body swap deferred during touch');
    assert.equal(shell.textContent.includes('Step 1'), true);
    const partialEnd = new FakeEvent('touchend', { bubbles: true }) as FakeEvent & { touches?: unknown[] };
    partialEnd.touches = [{ identifier: 2 }];
    shell.dispatchEvent(partialEnd);
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(shell.querySelector('.imp-tasks-detail-body'), bodyBeforeTouch, 'still deferred while a finger remains');
    const finalEnd = new FakeEvent('touchend', { bubbles: true }) as FakeEvent & { touches?: unknown[] };
    finalEnd.touches = [];
    shell.dispatchEvent(finalEnd);
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(shell.textContent.includes('Step 2'), true, 'deferred update flushes on touchend');
    assert.equal(shell.scrollTop, 310, 'scrollTop preserved after deferred flush');

    // Error and offline-uncached Close buttons also carry data-action="close-detail" (and task switch renders during touch).
    shell.dispatchEvent(new FakeEvent('touchstart', { bubbles: true }));
    failNext = true;
    paramsSig.value = { task: 't-d2' };
    await new Promise((r) => setTimeout(r, 30));
    assert.ok(shell.querySelector('.imp-tasks-error')?.querySelector('[data-action="close-detail"]'), 'error close tagged');
    shell.dispatchEvent(new FakeEvent('touchcancel', { bubbles: true }));
    syncSig.value = { phase: 'offline', lastSeq: 17, pendingCount: 0, storeId: 'default' };
    paramsSig.value = { task: 't-d3' };
    await new Promise((r) => setTimeout(r, 30));
    assert.ok(shell.querySelector('imp-state-card')?.querySelector('[data-action="close-detail"]'), 'offline close tagged');

    ac.abort();
    assert.equal(deltaListener, null, 'dispose unsubscribes delta listener');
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
      assert.deepEqual(firstTabs.items.map((i) => i.id), ['global', 'explore', 'pipeline']);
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
    assert.equal(byId.get('scope:waiting:me')?.icon, 'hourglass');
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

    const { ctx, paramsSig, syncSig, ac, emitTaskDelta } = makeCtx({ view: 'tasks' });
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
    emitTaskDelta('task:t-1');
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

    const wMention = tasksMod.createTaskWaitingBadge(
      currentFakeDoc as unknown as Document,
      { kind: 'agent', target: 'agent:lead-f-2db5ef', label: 'Waiting on @lead-f-2db5ef review' },
      opts,
    ) as unknown as FakeElement;
    assert.equal(wMention.textContent, 'Waiting on @lead-f-2db5ef review');
    for (const pill of [wAgent, wHuman, wSelf, wRole, wExt, wExtPrefixed, wMention]) {
      const ic = pill.children[0];
      assert.equal(ic?.tagName, 'IMP-ICON', 'waiting badge starts with imp-icon');
      assert.equal(ic?.getAttribute('name'), 'hourglass', 'waiting badge uses canonical hourglass icon');
      assert.equal(ic?.getAttribute('aria-hidden'), 'true');
      assert.notEqual(pill.variant, 'dot', 'waiting badge never uses rotated-diamond dot variant');
    }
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

    // IME / Shift+Escape never close detail; closed focused <imp-select> DOES close detail on Escape.
    detailShell.dispatchEvent(Object.assign(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }), { keyCode: 229 }));
    detailShell.dispatchEvent(Object.assign(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }), { isComposing: true }));
    detailShell.dispatchEvent(Object.assign(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }), { shiftKey: true }));
    assert.equal(closedCount, 0, 'IME and Shift+Escape must not close task detail');
    statusSel.focus();
    assert.equal(statusSel.open, false);
    statusSel.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    assert.equal(closedCount, 1, 'Escape on closed focused <imp-select> closes task detail');

    // Inline title edit cancels on first Escape without closing detail; second Escape closes detail.
    const titleEl = fakeDetail.querySelector('.imp-tasks-detail-title')!;
    titleEl.dispatchEvent(new FakeEvent('dblclick', { bubbles: true }));
    const editInp = fakeDetail.querySelector('input[aria-label="Edit task title"]')!;
    assert.ok(editInp, 'dblclick opens inline title editor');
    editInp.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    assert.equal(fakeDetail.querySelector('input[aria-label="Edit task title"]'), null, 'first Escape cancels title edit');
    assert.equal(closedCount, 1, 'canceling title edit must not close detail');
    detailShell.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    assert.equal(closedCount, 2, 'second Escape closes detail');

    // Non-empty detail input blurs on first Escape (preserving text); empty input closes detail immediately.
    const depInp = fakeDetail.querySelector('input')!;
    depInp.value = 'task-99';
    depInp.focus();
    depInp.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    assert.equal(closedCount, 2, 'first Escape on non-empty input does not close detail');
    assert.equal(depInp.value, 'task-99', 'first Escape preserves typed input value');
    depInp.value = '';
    depInp.focus();
    depInp.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    assert.equal(closedCount, 3, 'Escape on empty detail input closes detail');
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
    const { TASK_SEARCH_TAGS } = await import('../tasks_model.ts');
    assert.equal(TASK_SEARCH_TAGS.find((t) => t.tag === 'waiting:me')?.icon, 'hourglass');
    assert.equal(TASK_SEARCH_TAGS.find((t) => t.tag === 'waiting')?.icon, 'hourglass');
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
    assert.deepEqual(retryBtns.map((b) => b.textContent), ['Retry', 'Unblock', 'Details', 'Park', 'Defer 4h']);
    assert.equal((retryBtns[0] as unknown as { variant: string }).variant, 'primary');

    // Live-worker idle card (even from a cached stalled payload with actor_state=working)
    // is excluded from Stalled / Failed and placed inside the collapsed Auto-handling disclosure.
    const stalledBucket = hostEl.querySelector('[data-bucket="stalled"]')!;
    assert.ok(stalledBucket, 'keeps Stalled / Failed bucket for halted tasks');
    assert.ok(stalledBucket.textContent.includes('Action needed'));
    assert.equal(stalledBucket.querySelector('[data-task-id="t-st-live"]'), null, 'excludes live worker from Stalled / Failed');
    assert.equal(stalledBucket.querySelectorAll('[data-task-id]').length, 4, 'only 4 halted tasks remain in Stalled / Failed');
    const autoSec = hostEl.querySelector('[data-part="auto-handling"]')!;
    assert.ok(autoSec, 'renders calm Auto-handling disclosure');
    assert.equal(autoSec.getAttribute('data-bucket'), null, 'Auto-handling is not a Needs You bucket');
    assert.equal(hostEl.querySelector('[data-part="needs-you"]')?.querySelector('[data-part="auto-handling"]'), null);
    const autoToggle = autoSec.querySelector('[data-part="auto-handling-toggle"]')!;
    assert.equal(autoToggle.getAttribute('aria-expanded'), 'false', 'collapsed by default');
    assert.ok(autoToggle.textContent.includes('Auto-handling'));
    assert.ok(autoToggle.textContent.includes('No action needed'));
    assert.equal(autoSec.querySelector('[data-task-id="t-st-live"]'), null, 'hidden while collapsed');
    autoToggle.click();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(autoSec.querySelector('[data-part="auto-handling-toggle"]')?.getAttribute('aria-expanded'), 'true');
    const liveCard = autoSec.querySelector('[data-task-id="t-st-live"]')!;
    const liveBox = liveCard.querySelector('.imp-tasks-stall')!;
    assert.equal(liveBox.getAttribute('data-tone'), 'info');
    assert.ok(liveCard.textContent.includes('Long-running'));
    assert.ok(liveBox.textContent.includes('No action needed'));
    assert.ok(liveBox.textContent.includes('30m threshold'));
    assert.ok(liveBox.textContent.includes('still running (edit_file)'));
    assert.ok(liveBox.textContent.includes('Prior error'));
    assert.ok(liveBox.textContent.includes('1/2 steps done'));
    const liveBtns = actionBtns(liveCard);
    assert.deepEqual(liveBtns.map((b) => b.textContent), ['Details', 'Unblock', 'Retry', 'Park', 'Defer 4h']);
    for (const b of liveBtns) {
      assert.notEqual((b as unknown as { variant: string }).variant, 'primary', 'no nagging primary CTA on auto-handled card');
    }

    // Idle in_review card: ignores stale dispatch error, exposes Unblock lead-nudge, omits Retry -> todo.
    const revStallCard = hostEl.querySelector('[data-task-id="t-st-rev"]')!;
    assert.ok(!revStallCard.textContent.includes('step limit') && !revStallCard.textContent.includes('step cap'));
    assert.deepEqual(
      actionBtns(revStallCard).map((b) => b.textContent),
      ['Details', 'Unblock', 'Defer 4h', 'Park'],
    );
    assert.equal(revStallCard.querySelector('[data-action="nudge-unblock"]')?.textContent, 'Unblock');

    // Blocked legacy circuit-open card: hides stale active_form, keeps Resume (status) + Unblock (nudge) distinct.
    const blkCard = hostEl.querySelector('[data-task-id="t-st-blk"]')!;
    assert.ok(!blkCard.textContent.includes('Stale blocked step should stay hidden'));
    assert.ok(blkCard.textContent.includes('No error message was recorded'));
    assert.equal(blkCard.querySelector('[data-action="unblock"]')?.textContent, 'Resume');
    assert.equal(blkCard.querySelector('[data-action="nudge-unblock"]')?.textContent, 'Unblock');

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
    assert.equal(card.querySelector('[data-part="triage-eyebrow"]'), null, 'stacked triage eyebrow removed');
    assert.equal(card.querySelector('.imp-tasks-triage-eyebrow'), null, 'triage eyebrow class removed');
    assert.ok(card.querySelector('[data-part="triage-source"]')?.textContent.includes('Coordination Axioms'));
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

    // Optimistic 0ms dismiss removes only fw-b-coord (even across sibling 409 reload) while fw-b-ext stays active.
    const deferCoordBtn = expandedCard.querySelector('[data-action="defer"]')!;
    deferCoordBtn.click();
    assert.equal(Boolean(fakeHost.querySelector('[data-triage-id="fw-b-coord"]')), false, 'fw-b-coord disappears at 0ms before POST settles');
    assert.equal(Boolean(fakeHost.querySelector('[data-triage-id="fw-b-ext"]')!.querySelector('[data-action="accept"]')!.disabled), false);
    // Double-firing the detached button while in flight is ignored.
    deferCoordBtn.click();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(posts.filter((p) => p.path.endsWith('/fw-b-coord')).length, 1);

    fakeHost.querySelector('[data-triage-id="fw-b-ext"]')!.querySelector('[data-action="accept"]')!.click();
    assert.equal(Boolean(fakeHost.querySelector('[data-triage-id="fw-b-ext"]')), false, 'fw-b-ext disappears at 0ms before 409 settles');
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(fakeHost.querySelector('.imp-tasks-banner')?.textContent.includes('Item updated'));
    assert.equal(Boolean(fakeHost.querySelector('[data-triage-id="fw-b-coord"]')), false, 'sibling 409 reload must not resurrect in-flight fw-b-coord');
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

    // 2. Click 1-tap Retry on card A: dismisses from Needs You at 0ms, sibling cards stay intact & enabled.
    const retryA = btnByAction(cardA, 'retry');
    retryA.click();
    assert.equal(pendingPatches.length, 1);
    assert.equal(
      hostEl.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-cap-a"]'),
      null,
      'retry_capped task leaves Needs You synchronously at 0ms before PATCH settles',
    );
    assert.equal(hostEl.querySelector('[data-task-id="t-cap-b"]'), cardB, 'sibling card DOM preserved');
    for (const other of [cardB, triageCard, propCard, inboxCard, decCard0]) {
      for (const b of other.querySelectorAll('imp-button')) {
        assert.equal(Boolean(b.disabled), false, `sibling button ${b.textContent} must stay enabled`);
        assert.equal(isLoading(b), false, `sibling button ${b.textContent} must not show loading`);
      }
    }

    // Clicking the options row (e.g. pointer-events:none click-through on disabled button) must not open drawer.
    const navsBefore = dispatches.length;
    cardB.querySelector('.imp-tasks-options-row')!.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    assert.equal(dispatches.length, navsBefore, 'action row click must not open task drawer');

    // Mid-flight SSE refresh with changed unrelated task keeps A hidden and all siblings enabled.
    serverTasks = serverTasks.map((t) => (t.id === 't-dec' ? { ...t, updated_at: now - 1_000 } : t));
    await board.refresh();
    assert.equal(
      hostEl.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-cap-a"]'),
      null,
      'mid-flight refresh must not resurrect pending retried task',
    );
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

    // 5. Inline reply dismisses at 0ms; draft stays intact and panel re-opens on 500 rollback.
    const decCard = hostEl.querySelector('[data-task-id="t-dec"]')!;
    btnByAction(decCard, 'decide').click();
    const inp = decCard.querySelector('input')!;
    inp.value = 'Keep my draft';
    inp.dispatchEvent(new FakeEvent('input', { bubbles: true }));
    btnByText(decCard, 'Send').click();
    const patchDec = pendingPatches.at(-1)!;
    assert.equal(
      hostEl.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-dec"]'),
      null,
      'decision reply dismisses card synchronously at 0ms',
    );
    patchDec.resolve(jsonRes({ ok: false, error: 'server boom' }, 500));
    await new Promise((r) => setTimeout(r, 15));
    const inpAfter = hostEl.querySelector('[data-task-id="t-dec"]')!.querySelector('input')!;
    assert.ok(inpAfter, 'reply form stays open on 500');
    assert.equal(inpAfter.value, 'Keep my draft');
    assert.equal(Boolean(inpAfter.disabled), false);
    assert.equal(isLoading(btnByText(hostEl.querySelector('[data-task-id="t-dec"]')!, 'Send')), false);

    // 6. conflict_peeled stays visible with scoped in-place loading (0 contentEl wipe); single GET after mutation.
    holdGets = true;
    const getsBeforePeel = getCount;
    const abortsBeforePeel = abortedGets;
    const replacesBeforePeel = contentReplaces;
    const peelCard = hostEl.querySelector('[data-task-id="t-peel"]')!;
    const retryPeel = btnByAction(peelCard, 'retry');
    retryPeel.click();
    assert.equal(contentReplaces, replacesBeforePeel, 'in-place conflict_peeled Retry must not wipe contentEl');
    assert.equal(isLoading(retryPeel), true, 'clicked Retry shows loading immediately');
    assert.equal(Boolean(retryPeel.disabled), false, 'loading button stays loading (not disabled-dimmed)');
    assert.equal(Boolean(btnByAction(peelCard, 'defer').disabled), true);
    assert.equal(Boolean(btnByAction(peelCard, 'park').disabled), true);
    assert.equal(Boolean(btnByAction(peelCard, 'inspect').disabled), false, 'Details stays clickable');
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

    // 7. Store switch while PATCH on default is in flight: stale 200 cannot touch secondary or its overlay/token.
    btnByAction(hostEl.querySelector('[data-task-id="t-cap-a"]')!, 'retry').click();
    const staleDefaultPatch = pendingPatches.at(-1)!;
    syncSig.value = { ...syncSig.peek(), storeId: 'secondary', lastSeq: 0 };
    await new Promise((r) => setTimeout(r, 20));
    const secCard = hostEl.querySelector('[data-task-id="t-cap-a"]')!;
    assert.equal(isLoading(btnByAction(secCard, 'retry')), false, 'secondary card starts clean');
    assert.equal(Boolean(btnByAction(secCard, 'defer').disabled), false, 'secondary card starts unlocked');
    staleDefaultPatch.resolve(jsonRes({ ok: true, store_id: 'default', node_version: 2 }));
    await new Promise((r) => setTimeout(r, 15));
    const secCardStill = hostEl.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-cap-a"]')!;
    assert.ok(secCardStill, 'stale default PATCH must not dismiss secondary task');
    btnByAction(secCardStill, 'retry').click();
    const secPatch = pendingPatches.at(-1)!;
    assert.equal(hostEl.querySelector('[data-part="needs-you"]')?.querySelector('[data-task-id="t-cap-a"]') ?? null, null);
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
    const { ctx, ac, syncSig, emitTaskDelta } = makeCtx({ view: 'tasks', tab: 'global' });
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
    emitTaskDelta('task:t-1');
    await new Promise((r) => setTimeout(r, 190));
    syncSig.value = { ...syncSig.peek(), lastSeq: 3 };
    emitTaskDelta('task:t-1');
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

  it('M2.3: lazy 0:1 discussion, SSE preserveDom, 1:N scoping, origins stub, collapsed Activity, and mobile non-autofocus', async () => {
    const now = Date.now() - 30_000;
    const prevView = currentFakeDoc.defaultView;
    currentFakeDoc.defaultView = {
      ...prevView,
      innerWidth: 443,
      addEventListener: () => {},
      removeEventListener: () => {},
      matchMedia: (q: string) => ({
        matches: q.includes('coarse') || q.includes('hover: none'),
        media: q,
        addEventListener: () => {},
        removeEventListener: () => {},
      }),
    } as typeof prevView;
    try {
      let threadId: string | null = null;
      let sharedThread = false;
      let taskVersion = 1;
      let threadMsgs: Array<Record<string, unknown>> = [];
      let origins: Array<Record<string, unknown>> = [];
      let originMsgId: string | null = null;
      let activityThreadId: string | null = null;
      let activityMsgs: Array<Record<string, unknown>> = [];
      const writes: Array<{ url: string; method: string; body: Record<string, unknown> }> = [];
      const targetEvents: Array<{ taskId: string; threadId: string | null }> = [];
      const navs: Array<Record<string, unknown>> = [];

      const client = {
        fetch: async (url: string, init?: RequestInit) => {
          const method = init?.method ?? 'GET';
          if (method !== 'GET') {
            const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
            writes.push({ url, method, body });
            if (method === 'PATCH' && typeof body['reply'] === 'string') {
              const mid = `msg-${threadMsgs.length + 1}`;
              if (!threadId) {
                threadId = mid;
                taskVersion += 1;
              }
              threadMsgs = [
                ...threadMsgs,
                { id: mid, author: 'human:owner', body: body['reply'], thread_id: threadId, node_id: 't-m23', waiting_on: [], created_at: now + 1000 },
              ];
              return new Response(JSON.stringify({ ok: true, reply_id: mid, discussion_thread_id: threadId, task: { id: 't-m23', version: taskVersion } }), {
                status: 200,
                headers: { 'content-type': 'application/json' },
              });
            }
          }
          return new Response(JSON.stringify({
            ok: true,
            store_id: 'default',
            task: {
              id: 't-m23',
              title: 'Lazy thread task',
              status: 'in_progress',
              priority: 2,
              channel: 'ops',
              version: taskVersion,
              updated_at: now,
              tags: ['ui'],
              origin_message_id: originMsgId,
              discussion_thread_id: threadId,
              activity_thread_id: activityThreadId,
              origins,
            },
            ancestors: [],
            children: [],
            origins,
            prerequisites: [],
            thread_id: threadId,
            discussion_thread_id: threadId,
            thread_channel: threadId ? 'main' : 'ops',
            shared_thread: sharedThread,
            thread: threadMsgs,
            activity_thread_id: activityThreadId,
            activity_thread: activityMsgs,
            readiness: { ready: true, unblocks_count: 0 },
            timeline: [{ id: 'ev-1', kind: 'task.created', actor: 'agent:lead', ts: now }],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        },
      };

      currentFakeDoc.activeElement = null;
      const hostEl = document.createElement('div') as unknown as FakeElement;
      hostEl.addEventListener(tasksMod.WORKBENCH_TASK_TARGET_EVENT, (ev) => {
        const d = ev.detail as { taskId: string; threadId: string | null };
        targetEvents.push({ taskId: d.taskId, threadId: d.threadId });
      });
      const { ctx, ac, syncSig, emitTaskDelta } = makeCtx({ view: 'tasks', task: 't-m23' });
      const handle = tasksMod.mountTasksDetail(hostEl as unknown as HTMLElement, ctx, {
        client,
        navigate: (next) => navs.push(next),
      });
      await new Promise((r) => setTimeout(r, 20));

      // Opening a 0:1 task creates zero writes/threads and never autofocuses on mobile.
      assert.equal(writes.length, 0, 'opening 0:1 task must not create an empty thread');
      assert.equal(currentFakeDoc.activeElement, null, 'mobile open must not autofocus editable input');
      const threadSec = hostEl.querySelector('[data-part="thread"]')!;
      assert.ok(threadSec, 'inline Discussion section always mounts for 0:1 tasks');
      assert.equal(threadSec.querySelector('[data-part="thread-empty"]')?.hidden, false);
      assert.equal(threadSec.querySelector('[data-action="open-thread-chat"]')?.hidden, true);
      assert.equal(threadSec.querySelector('[data-action="toggle-thread-scope"]')?.hidden, true);
      assert.deepEqual(targetEvents.at(-1), { taskId: 't-m23', threadId: null });

      // Activity trail starts collapsed with count + latest event kind.
      const actEl = hostEl.querySelector('[data-part="activity"]')!;
      assert.equal(actEl.open, false, 'Activity trail collapsed by default');
      assert.ok(actEl.querySelector('summary')?.textContent.includes('Activity (1)'));

      // First send posts reply without expected_version, lazily creates thread, and blurs on mobile.
      const replyInput = threadSec.querySelector('[data-part="thread-reply"]')!;
      replyInput.focus();
      replyInput.value = 'Kick off discussion';
      threadSec.querySelector('form')!.requestSubmit();
      await new Promise((r) => setTimeout(r, 30));
      assert.equal(writes.length, 1);
      assert.equal(writes[0]!.method, 'PATCH');
      assert.equal(writes[0]!.body['reply'], 'Kick off discussion');
      assert.equal(writes[0]!.body['expected_version'], undefined);
      assert.equal(replyInput.value, '');
      assert.equal(currentFakeDoc.activeElement, null, 'mobile send blurs thread reply input');
      assert.deepEqual(targetEvents.at(-1), { taskId: 't-m23', threadId: 'msg-1' });
      const openChatBtn = threadSec.querySelector('[data-action="open-thread-chat"]')!;
      assert.equal(openChatBtn.hidden, false);
      openChatBtn.click();
      assert.deepEqual(navs.at(-1), { view: 'chat', channel: 'main', thread: 'msg-1' });

      // Incoming unscoped Chat reply over SSE stays visible in 0:1/1:1 thread and preserves DOM + draft + scroll.
      const shellEl = hostEl.querySelector('.imp-tasks-detail')!;
      const headBefore = shellEl.children[0];
      const bodyBefore = shellEl.children[1];
      const row1Before = threadSec.querySelector('[data-msg-id="msg-1"]')!;
      let replaceCount = 0;
      const origReplace = shellEl.replaceChildren.bind(shellEl);
      shellEl.replaceChildren = (...nodes: FakeElement[]) => {
        replaceCount += 1;
        origReplace(...nodes);
      };
      shellEl.scrollTop = 140;
      replyInput.value = 'unsent draft';
      threadMsgs = [
        ...threadMsgs,
        { id: 'msg-2', author: 'agent:lead', body: 'Reply from Chat', thread_id: 'msg-1', node_id: null, waiting_on: [], created_at: now + 2000 },
      ];
      syncSig.value = { ...syncSig.peek(), lastSeq: 2 };
      emitTaskDelta('msg:msg-2', ['message']);
      await new Promise((r) => setTimeout(r, 240));
      assert.equal(replaceCount, 0, 'SSE thread delta must not replace detail shell DOM');
      assert.equal(shellEl.children[0], headBefore);
      assert.equal(shellEl.children[1], bodyBefore);
      assert.equal(threadSec.querySelector('[data-msg-id="msg-1"]'), row1Before, 'existing message row preserved');
      assert.ok(threadSec.querySelector('[data-msg-id="msg-2"]'), 'unscoped Chat reply shown in 1:1 thread');
      assert.equal(replyInput.value, 'unsent draft', 'unsent draft preserved across SSE update');
      assert.equal(shellEl.scrollTop, 140, 'scroll offset preserved');

      // 1:N shared thread scopes to node_id === task.id + origin; Show full thread toggles all;
      // N:1 origins render primary + "Also linked from" + calm deleted-origin stub; activity_thread stays collapsed.
      taskVersion += 1;
      sharedThread = true;
      originMsgId = 'msg-orig';
      origins = [
        { handle: 'node:msg-gone', id: 'msg-gone', exists: false, deleted: true },
        { handle: 'node:msg-orig', id: 'msg-orig', exists: true, deleted: false, title: 'Original ask', channel: 'main', thread_id: 'msg-1', text: 'Please split this.' },
      ];
      threadMsgs = [
        { id: 'msg-orig', author: 'human:alice', body: 'Please split this.', thread_id: 'msg-1', node_id: null, waiting_on: [], created_at: now },
        ...threadMsgs,
        { id: 'msg-3', author: 'agent:w2', body: 'Sibling task note', thread_id: 'msg-1', node_id: 't-other', waiting_on: [], created_at: now + 3000 },
      ];
      activityThreadId = 'act-1';
      activityMsgs = [
        { id: 'act-m1', author: 'agent:w1', body: 'Internal worker log', thread_id: 'act-1', node_id: 't-m23', waiting_on: [], created_at: now + 500 },
      ];
      await handle.refresh();
      const shownScoped = threadSec.querySelectorAll('.imp-tasks-thread-msg').map((el) => el.dataset['msgId']);
      assert.deepEqual(shownScoped, ['msg-orig', 'msg-1']);
      assert.equal(threadSec.querySelector('[data-msg-id="msg-1"]')?.dataset['scoped'], 'true');
      const scopeBtn = threadSec.querySelector('[data-action="toggle-thread-scope"]')!;
      assert.equal(scopeBtn.hidden, false);
      assert.equal(scopeBtn.textContent, 'Show full thread (4)');
      scopeBtn.click();
      assert.deepEqual(
        threadSec.querySelectorAll('.imp-tasks-thread-msg').map((el) => el.dataset['msgId']),
        ['msg-orig', 'msg-1', 'msg-2', 'msg-3'],
      );
      assert.equal(scopeBtn.textContent, 'Scope to task');

      const originRows = hostEl.querySelectorAll('.imp-tasks-origin-row');
      assert.equal(originRows[0]?.dataset['originId'], 'msg-orig');
      assert.equal(originRows[0]?.dataset['primary'], 'true');
      assert.equal(hostEl.querySelector('[data-part="origins-also-linked"]')?.textContent, 'Also linked from');
      assert.equal(originRows[1]?.querySelector('[data-part="origin-stub"]')?.textContent, 'Origin message deleted');

      const act2 = hostEl.querySelector('[data-part="activity"]')!;
      assert.equal(act2.open, false);
      assert.ok(act2.querySelector('summary')?.textContent.includes('Activity (2)'));
      assert.equal(act2.querySelector('[data-part="activity-msg"]')?.dataset['msgId'], 'act-m1');
      assert.ok(act2.querySelector('[data-part="activity-thread-link"]'));

      // Offline reply queue skips coalescing and uses additive mergePolicy when expected_version is omitted.
      const queued: Array<Record<string, unknown>> = [];
      const fakeOutbox = {
        sync: reactive.signal({ phase: 'offline', lastSeq: 2, storeId: 'default' }),
        outbox: reactive.signal([]),
        enqueue: async (tx: Record<string, unknown>) => { queued.push(tx); return { ...tx, status: 'queued' }; },
      };
      await tasksMod.submitTaskUpdate({
        client,
        outbox: fakeOutbox as never,
        taskId: 't-m23',
        input: { reply: 'Offline note' },
      });
      assert.equal(queued[0]?.['coalesceKey'], undefined);
      assert.equal(queued[0]?.['mergePolicy'], 'additive');

      handle.dispose();
      assert.deepEqual(targetEvents.at(-1), { taskId: '', threadId: null });
      ac.abort();
    } finally {
      currentFakeDoc.defaultView = prevView;
    }
  });

  it('M2.3: renders and resolves 3-part decision cards across Global Needs You and tasks.detail', async () => {
    const now = Date.now() - 10_000;
    const decTask = {
      id: 't-3p',
      title: 'Pick storage format',
      status: 'needs_decision',
      priority: 1,
      version: 3,
      updated_at: now,
      tags: ['tasks'],
      attention_reason: 'decision',
      attention: {
        reason: 'decision',
        ask: 'Schema change affects rollback.',
        unblocks_count: 2,
        since_ms: now,
        inline_actions: ['decide', 'defer'],
      },
      waiting_on: [{ kind: 'human', id: 'alice', target: 'human:alice' }],
      decision: {
        id: 'dec-3p',
        kind: 'choice',
        question: 'Schema change affects rollback.',
        why_blocked: 'Schema change affects rollback.',
        options: ['Keep v1', 'Adopt v2'],
        recommendation: 'Adopt v2 — preserves forward compatibility',
        decider: 'human:alice',
        requested_by: 'agent:worker-1',
        requested_at_ms: now,
        resume_status: 'in_progress',
      },
    };
    const posts: Array<{ url: string; body: Record<string, unknown> }> = [];
    const client = {
      fetch: async (url: string, init?: RequestInit) => {
        const method = init?.method ?? 'GET';
        if (method !== 'GET') {
          const body = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
          posts.push({ url, body });
          return new Response(JSON.stringify({ ok: true, task: { ...decTask, status: 'in_progress', decision: null, version: 4 } }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        if (url.includes('/api/tasks/summary')) {
          return new Response(JSON.stringify({ ok: true, count: 1, hidden: false, preset: 'needs_you', tone: 'warn', cap: 99, total: 1 }), {
            status: 200,
            headers: { 'content-type': 'application/json' },
          });
        }
        if (url.includes('/api/tasks/t-3p')) {
          return new Response(JSON.stringify({
            ok: true,
            store_id: 'default',
            task: decTask,
            ancestors: [],
            children: [],
            origins: [],
            prerequisites: [],
            readiness: { ready: true, unblocks_count: 2 },
            timeline: [],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({
          ok: true,
          store_id: 'default',
          tasks: [decTask],
          proposals: [],
          triage_items: [],
          inbox_items: [],
          total: 1,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };

    // Board: Global -> Needs You -> Decision card shows Why blocked + Recommendation (no duplicate
    // question row when identical) and highlights the matched option while keeping exact button text.
    const boardEl = document.createElement('div') as unknown as FakeElement;
    const bCtx = makeCtx({ view: 'tasks', tab: 'global' });
    const board = tasksMod.mountTasksBoard(boardEl as unknown as HTMLElement, bCtx.ctx, { client });
    await new Promise((r) => setTimeout(r, 25));
    const bPkt = boardEl.querySelector('[data-part="decision-packet"]')!;
    assert.ok(bPkt, 'board renders structured 3-part decision packet');
    assert.ok(bPkt.querySelector('[data-part="decision-why-blocked"]')?.textContent.includes('Schema change affects rollback.'));
    assert.equal(bPkt.querySelector('[data-part="decision-question"]'), null, 'identical question not duplicated');
    assert.ok(bPkt.querySelector('[data-part="decision-recommendation"]')?.textContent.includes('Adopt v2'));
    const bOpt0 = boardEl.querySelector('[data-action="option:0"]')!;
    const bOpt1 = boardEl.querySelector('[data-action="option:1"]')!;
    const btnVariant = (el: FakeElement | undefined): string | null =>
      (el as unknown as { variant?: string } | undefined)?.variant ?? el?.getAttribute('variant') ?? null;
    assert.equal(bOpt0.textContent, 'Keep v1');
    assert.equal(btnVariant(bOpt0), 'secondary');
    assert.equal(bOpt0.dataset['recommended'], undefined);
    assert.equal(bOpt1.textContent, 'Adopt v2');
    assert.equal(btnVariant(bOpt1), 'primary');
    assert.equal(bOpt1.dataset['recommended'], 'true');
    bOpt1.click();
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(posts[0]?.url, '/api/tasks/t-3p/decide');
    assert.equal(posts[0]?.body['action'], 'resolve');
    assert.equal(posts[0]?.body['decision_id'], 'dec-3p');
    assert.equal(posts[0]?.body['answer'], 'Adopt v2');
    board.dispose();
    bCtx.ac.abort();

    // Detail: embedded 3-part packet, decider metadata, recommended option, and free-form reply resolve.
    const detEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(detEl);
    const dCtx = makeCtx({ view: 'tasks', task: 't-3p' });
    const det = tasksMod.mountTasksDetail(detEl as unknown as HTMLElement, dCtx.ctx, { client });
    await new Promise((r) => setTimeout(r, 25));
    const dPkt = detEl.querySelector('[data-part="decision-packet"]')!;
    assert.equal(dPkt.dataset['embedded'], 'true');
    assert.ok(dPkt.querySelector('.imp-tasks-decision-question'));
    assert.ok(dPkt.querySelector('[data-part="decision-recommendation"]')?.textContent.includes('forward compatibility'));
    assert.ok(detEl.querySelector('.imp-tasks-decision-meta')?.textContent.includes('alice'));
    const dOpts = detEl.querySelector('[data-part="decision-options"]')!.children;
    assert.equal(btnVariant(dOpts[0]), 'secondary');
    assert.equal(btnVariant(dOpts[1]), 'primary');
    assert.equal(dOpts[1]?.dataset['recommended'], 'true');
    const decInput = detEl.querySelector('[data-part="decision-reply"]')!;
    decInput.value = 'Adopt v2 after snapshot';
    decInput.parentNode!.requestSubmit();
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(posts[1]?.url, '/api/tasks/t-3p/decide');
    assert.equal(posts[1]?.body['answer'], 'Adopt v2 after snapshot');
    assert.equal(detEl.querySelector('[data-part="decision-reply"]')?.value, '');
    det.dispose();
    detEl.remove();
    dCtx.ac.abort();

    // Ambiguous / unmatched recommendation falls back to -1; distinct question stays separate.
    assert.equal(tasksMod.matchRecommendedOptionIndex(['Ship', 'Ship'], 'Ship'), -1);
    assert.equal(tasksMod.matchRecommendedOptionIndex(['Ship', 'Hold'], 'Wait for metrics'), -1);
    const distinct = tasksMod.resolveTaskDecisionCard({
      question: 'Which option?',
      why_blocked: 'Quota exhausted.',
      options: ['A', 'B'],
      recommendation: 'B: lower cost',
    });
    assert.equal(distinct.recommendedIndex, 1);
    assert.equal(distinct.structured, true);
  });

  it('isTasksRelevantDelta ignores agent heartbeats, plain messages, and quota churn while firing on task mutations', async () => {
    const detailMod = await import('../tasks_detail.ts');
    type TasksDelta = Parameters<typeof detailMod.isTasksRelevantDelta>[0];
    const check = (ev: Record<string, unknown>): boolean =>
      detailMod.isTasksRelevantDelta(ev as unknown as TasksDelta);
    for (let i = 0; i < 25; i++) {
      const noise = {
        kind: 'delta',
        lastSeq: 100 + i,
        ops: [
          {
            kind: 'put_node',
            node: { id: `agent:w${i % 5}`, tags: ['actor', 'agent', 'busy', 'waiting:agent:pm-1', 'task:task-9'], body: { heartbeat_ms: i }, version: i + 1, created_at: 1, updated_at: i, deleted: false },
          },
          {
            kind: 'put_node',
            node: { id: `msg-${i}`, tags: ['message', 'channel:general'], body: { text: 'hello' }, version: 1, created_at: 1, updated_at: i, deleted: false },
          },
          { kind: 'patch_node', id: `agent:w${i % 5}`, patch: { heartbeat_ms: i }, version: i + 2, updated_at: i },
          { kind: 'set_tags', id: `agent:w${i % 5}`, tags: ['busy'], version: i + 3, updated_at: i },
          { kind: 'table_put', row: { table: 'usage_events', pk: `u-${i}`, fields: {} } },
          { kind: 'table_patch', table: 'quota_snapshots', pk: `q-${i}`, fields: {} },
          { kind: 'emit_event', eventKind: 'table.put', target: `usage_events:u-${i}`, payload: { table: 'usage_events', pk: `u-${i}` } },
          { kind: 'emit_event', eventKind: 'table.patch', target: `quota_snapshots:q-${i}`, payload: { table: 'quota_snapshots', pk: `q-${i}`, fields: ['used'] } },
          { kind: 'emit_event', eventKind: 'quota.updated', target: 'models' },
        ],
      };
      assert.equal(check(noise), false);
    }

    // Real task mutations, dependency/claim edges, flywheel/merge-train nodes, task events, and resync -> true.
    assert.equal(
      check({
        kind: 'delta',
        lastSeq: 200,
        ops: [{
          kind: 'put_node',
          node: { id: 'task-42', tags: ['task', 'status:in_progress'], body: { title: 'Ship fix' }, version: 1, created_at: 1, updated_at: 200, deleted: false },
        }],
      }),
      true,
    );
    assert.equal(
      check({
        kind: 'delta',
        lastSeq: 201,
        ops: [{ kind: 'set_tags', id: 'task-42', tags: ['status:in_review'], version: 2, updated_at: 201 }],
      }),
      true,
    );
    assert.equal(
      check({
        kind: 'delta',
        lastSeq: 202,
        ops: [{ kind: 'put_edge', edge: { src: 'agent:w1', dst: 'task-42', kind: 'working_on', created_at: 202 } }],
      }),
      true,
    );
    assert.equal(
      check({
        kind: 'delta',
        lastSeq: 203,
        ops: [{ kind: 'emit_event', eventKind: 'task.updated', target: 'task-42' }],
      }),
      true,
    );
    assert.equal(
      check({
        kind: 'delta',
        lastSeq: 204,
        ops: [{
          kind: 'put_node',
          node: { id: 'msg-wait-1', tags: ['message', 'waiting:human:owner'], body: { text: 'Need sign-off' }, version: 1, created_at: 1, updated_at: 204, deleted: false },
        }],
      }),
      true,
    );
    assert.equal(
      check({
        kind: 'delta',
        lastSeq: 205,
        ops: [{
          kind: 'put_node',
          node: { id: 'msg-attn-1', tags: ['message', 'attention:blocked'], body: { text: 'Blocked' }, version: 1, created_at: 1, updated_at: 205, deleted: false },
        }],
      }),
      true,
    );
    assert.equal(check({ kind: 'resync', reason: 'reconnect' }), true);
  });

  const makeS4bCache = (instanceId: string): import('../tasks_offline.js').TasksOfflineCacheLike => {
    const pages = new Map<string, { payload: import('@imp/core/state').JsonValue; stale?: boolean }>();
    const partition = { instanceId, principalHash: 'ph-alice', storeId: 'default', dbName: `imp-ui-v2:${instanceId}:ph-alice:default` };
    const read = (k: string) => { const h = pages.get(k); return h ? { payload: h.payload as never, ...(h.stale ? { stale: true } : {}) } : null; };
    return {
      partition,
      peekPage: (k, o) => ((o?.instanceId && o.instanceId !== partition.instanceId) || (o?.principalHash && o.principalHash !== partition.principalHash) || (o?.storeId && o.storeId !== partition.storeId)) ? null : read(k),
      getPage: async (k) => read(k),
      putPage: async (i) => { pages.set(i.key, { payload: i.payload, ...(i.stale ? { stale: true } : {}) }); return true; },
      deletePage: async (k) => { pages.delete(k); },
      handleAuthRequired: async () => { pages.clear(); },
    };
  };

  it('S4b: frame-0 peekPage SWR, 4-way 0-120ms quiet->skeleton, filtered-only Clear filters & ETag/304 across Tasks views', async () => {
    const now = Date.now() - 15_000;
    const cache = makeS4bCache('inst-s4b');
    const scope = tasksMod.resolveTasksCacheScope({ cache, storeId: 'default', viewer: 'alice' });
    const tDec = {
      id: 't-s4b-dec', title: 'Approve cache contract', status: 'needs_decision', priority: 1, owner: 'agent:w1',
      version: 2, updated_at: now, tags: ['tasks'], attention_reason: 'decision',
      attention: { reason: 'decision', ask: 'Ship SWR?', unblocks_count: 1, since_ms: now, inline_actions: ['decide'] },
    };
    const tExp = { id: 't-s4b-exp', title: 'Explore stream root', status: 'in_progress', priority: 1, owner: 'agent:w2', is_container: true, children_ids: ['t-s4b-exp-1'], version: 1, updated_at: now, tags: ['tasks'] };
    const tExpChild = { id: 't-s4b-exp-1', parent_id: 't-s4b-exp', title: 'Explore child leaf', status: 'in_progress', priority: 2, owner: 'agent:w2', version: 1, updated_at: now, tags: ['tasks'] };
    const gfk = tasksMod.tasksListFilterKey(false, 'default'), efk = `${gfk}&mode=explore&completed=0`;
    const putList = (fk: string, list: import('@imp/core/state').JsonValue[], etag: string) => tasksMod.putTasksPage(null, cache, scope, {
      key: tasksMod.tasksListPageKey(fk, 500, null), scopeKey: tasksMod.tasksListScopeKey(fk), kind: 'tasks', etag,
      raw: { ok: true, store_id: 'default', tasks: list, proposals: [], triage_items: [], inbox_items: [], total: list.length },
    });
    await tasksMod.putTasksPage(null, cache, scope, {
      key: tasksMod.tasksSummaryCacheKey('default'), scopeKey: 'snap', kind: 'snap', etag: 'W/"tasks:alice:sum1"',
      raw: { ok: true, count: 1, hidden: false, preset: 'needs_you', default_tab: 'global', total: 1 },
    });
    await putList(gfk, [tDec], 'W/"tasks:alice:g1"');
    await putList(efk, [tExp, tExpChild], 'W/"tasks:alice:e1"');

    // 1) Warm frame-0 mount across global, attention, needs_you, all, and explore (0 flashes, ETag/304).
    const warmReqs: Array<{ url: string; inm: string | null }> = [];
    const warmClient = {
      async fetch(url: string, init?: RequestInit) {
        const inm = new Headers(init?.headers).get('if-none-match');
        warmReqs.push({ url, inm });
        await new Promise((r) => setTimeout(r, 15));
        if (inm) return new Response(null, { status: 304, headers: { etag: inm } });
        throw new Error(`expected conditional If-None-Match on ${url}`);
      },
    };
    const origCreate = currentFakeDoc.createElement.bind(currentFakeDoc);
    let createdStateCards = 0;
    let createdSkeletons = 0;
    currentFakeDoc.createElement = (tag: string) => {
      if (tag === 'imp-state-card') createdStateCards += 1;
      if (tag === 'imp-skeleton') createdSkeletons += 1;
      return origCreate(tag);
    };
    try {
      for (const initParams of [
        { view: 'tasks', tab: 'global' },
        { view: 'tasks', tab: 'attention' },
        { view: 'tasks', tab: 'global', filter: 'needs_you' },
        { view: 'tasks', tab: 'global', status: 'all', scope: 'all' },
        { view: 'tasks', tab: 'explore' },
      ]) {
        const el = currentFakeDoc.createElement('div');
        const c = makeCtx(initParams);
        const b = tasksMod.mountTasksBoard(el as unknown as HTMLElement, c.ctx, {
          client: warmClient,
          offlineCache: cache,
          getViewerUserName: () => 'alice',
        });
        const sh = el.querySelector('.imp-tasks-shell')!;
        assert.equal(sh.dataset['loadState'], 'content', `frame-0 content for ${JSON.stringify(initParams)}`);
        const expected = initParams.tab === 'explore' ? 'Explore stream root' : 'Approve cache contract';
        assert.ok(el.textContent.includes(expected), `frame-0 row visible for ${JSON.stringify(initParams)}`);
        assert.equal(el.textContent.includes('Loading tasks'), false);
        assert.equal(el.querySelector('imp-state-card'), null);
        assert.equal(el.querySelector('imp-skeleton'), null);
        const firstCard = el.querySelector('article') ?? el.querySelector('.imp-tasks-workstream');
        assert.ok(firstCard, 'expected rendered card or workstream on frame 0');
        await new Promise((r) => setTimeout(r, 30));
        assert.equal(el.querySelector('article') ?? el.querySelector('.imp-tasks-workstream'), firstCard, '304 preserves frame-0 DOM');
        if (initParams.filter === 'needs_you') {
          // Warm needs_you -> explore transition paints Explore synchronously on frame 0 with 0 flash.
          b.setTab('explore');
          assert.equal(sh.dataset['loadState'], 'content');
          assert.ok(el.textContent.includes('Explore stream root'));
          assert.equal(el.querySelector('imp-state-card'), null);
          assert.equal(el.querySelector('imp-skeleton'), null);
          await new Promise((r) => setTimeout(r, 30));
        }
        b.dispose();
        c.ac.abort();
      }
      assert.equal(createdStateCards, 0, 'zero transient imp-state-card created during warm mounts/switches');
      assert.equal(createdSkeletons, 0, 'zero transient imp-skeleton created during warm mounts/switches');
      assert.ok(warmReqs.some((r) => r.url.includes('view=all') && r.inm === 'W/"tasks:alice:g1"'));
      assert.ok(warmReqs.some((r) => r.url.includes('view=explore') && r.inm === 'W/"tasks:alice:e1"'));
    } finally {
      currentFakeDoc.createElement = origCreate;
    }

    // 2) Cold uncached filtered load stays quiet for 0-120ms (no empty card, no Clear filters), then shows skeleton.
    let resolveCold: ((r: Response) => void) | null = null;
    const emptyList = { ok: true, store_id: 'default', tasks: [], proposals: [], triage_items: [], inbox_items: [], total: 0 };
    const coldClient = {
      fetch(url: string) {
        if (url.includes('/summary')) {
          return Promise.resolve(new Response(JSON.stringify({ ok: true, count: 0, default_tab: 'global' }), {
            status: 200, headers: { 'content-type': 'application/json' },
          }));
        }
        if (resolveCold === null) {
          return new Promise<Response>((res) => { resolveCold = res; });
        }
        return Promise.resolve(new Response(JSON.stringify(emptyList), {
          status: 200, headers: { 'content-type': 'application/json' },
        }));
      },
    };
    const coldEl = currentFakeDoc.createElement('div');
    const coldCtx = makeCtx({ view: 'tasks', tab: 'global', q: 'missing-needle' });
    const coldBoard = tasksMod.mountTasksBoard(coldEl as unknown as HTMLElement, coldCtx.ctx, {
      client: coldClient,
      offlineCache: null,
    });
    const coldShell = coldEl.querySelector('.imp-tasks-shell')!;
    const clearBtns = () => coldEl.querySelectorAll('imp-button').filter((b) => /clear filter/i.test(b.textContent));
    assert.equal(coldShell.dataset['loadState'], 'quiet');
    assert.equal(coldEl.querySelector('imp-skeleton'), null, 'no skeleton at frame 0');
    assert.equal(coldEl.querySelector('imp-state-card'), null, 'no empty card at frame 0');
    assert.equal(clearBtns().length, 0, 'no Clear filters while cold-loading');
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(coldShell.dataset['loadState'], 'quiet', 'still quiet at 60ms');
    assert.equal(coldEl.querySelector('imp-skeleton'), null);
    await new Promise((r) => setTimeout(r, 90));
    assert.equal(coldShell.dataset['loadState'], 'skeleton', 'skeleton shown after >=120ms');
    assert.ok(coldEl.querySelectorAll('imp-skeleton').length >= 1);
    assert.equal(coldEl.querySelector('imp-state-card'), null);

    // Resolve empty while filtered -> empty_filtered with Clear filters.
    resolveCold!(new Response(JSON.stringify(emptyList), { status: 200, headers: { 'content-type': 'application/json' } }));
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(coldShell.dataset['loadState'], 'empty_filtered');
    assert.equal(clearBtns().length, 1);

    // Empty / whitespace / 'all' / Explore 'completed' filters -> genuine empty, zero Clear filters.
    for (const p of [
      { view: 'tasks', tab: 'global' },
      { view: 'tasks', tab: 'global', q: '   ', status: 'all', scope: 'all', filter: '' },
      { view: 'tasks', tab: 'explore' },
      { view: 'tasks', tab: 'explore', q: '  ', status: 'all', scope: 'all', filter: 'completed' },
    ]) {
      coldCtx.paramsSig.value = p;
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(coldShell.dataset['loadState'], 'empty', `genuine empty for ${JSON.stringify(p)}`);
      assert.equal(clearBtns().length, 0, `no Clear filters for ${JSON.stringify(p)}`);
    }
    // Explore with active non-empty filter shows Clear filters.
    coldCtx.paramsSig.value = { view: 'tasks', tab: 'explore', filter: 'needs_you' };
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(coldShell.dataset['loadState'], 'empty_filtered');
    assert.ok(clearBtns().length >= 1);
    coldBoard.dispose();
    coldCtx.ac.abort();
  });

  it('S4b: board-row seeding, 8-item LRU, version/optimistic/draft safety, 0 dup deep-link GETs & scoped wipe', async () => {
    const { purgeInstance } = await import('@imp/core/idb');
    const now = Date.now() - 20_000;
    const mkRow = (id: string, version: number, extra: Record<string, unknown> = {}) => ({
      id, title: `Title ${id} v${version}`, summary: `Summary ${id}`, status: 'in_progress',
      priority: 1, owner: 'agent:worker-1', channel: 'main', version, updated_at: now, tags: ['ui'], ...extra,
    });
    const mkDetailJson = (id: string, version: number, storeId = 'default', extra: Record<string, unknown> = {}) => ({
      ok: true, store_id: storeId, children: [], origins: [], prerequisites: [],
      task: mkRow(id, version, { description: `Full description ${id} v${version}`, ...extra }),
      ancestors: id === 't-1' ? [mkRow('t-parent', 1, { is_container: true })] : [],
      discussion_thread_id: `th-${id}`, thread_id: `th-${id}`, readiness: { ready: true, unblocks_count: 0 },
      thread: [{ id: `m-${id}`, author: 'agent:lead', body: `Note for ${id}`, thread_id: `th-${id}`, node_id: null, waiting_on: [], created_at: now }],
      timeline: [{ id: `ev-${id}`, kind: 'task.created', actor: 'agent:lead', ts: now }],
    });

    // 1) Deep-link /?view=tasks&task=t-1 in Workbench batch() order fires exactly 1 GET each (summary, list, detail).
    const sync = reactive.signal({
      storeId: 'default', phase: 'hydrating' as 'hydrating' | 'live' | 'reconnecting' | 'offline', lastSeq: 0,
      pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, lastSyncedAt: null as number | null, authRequired: false,
    });
    const view = reactive.signal('tasks');
    const settingsSnapshot = reactive.signal<unknown>(null);
    const outboxSig = reactive.signal<readonly import('@imp/core/state').OutboxEntry[]>([]);
    const hostState = { sync, outbox: outboxSig, enqueue: async (tx: import('@imp/core/state').MutateInput) => ({ ...tx, status: 'queued' }) as never };
    const cache = makeS4bCache('inst-dl');

    const getLog: Array<{ url: string; inm: string | null; signal?: AbortSignal }> = [];
    const heldDetails = new Map<string, Array<(r: Response) => void>>();
    let holdDetailIds = new Set<string>();
    let return401 = false;
    let detailVerOverride: Record<string, number> = {};
    const json = (body: unknown, etag?: string, status = 200) =>
      new Response(JSON.stringify(body), {
        status,
        headers: { 'content-type': 'application/json', ...(etag ? { etag } : {}) },
      });
    const client = {
      fetch(url: string, init?: RequestInit) {
        const method = init?.method ?? 'GET';
        if (method !== 'GET') return Promise.resolve(json({ ok: true, node_version: 5 }));
        const inm = new Headers(init?.headers).get('if-none-match');
        getLog.push({ url, inm, ...(init?.signal ? { signal: init.signal } : {}) });
        if (return401) return Promise.resolve(json({ error: 'expired' }, undefined, 401));
        if (url.includes('/api/tasks/summary')) {
          const et = 'W/"tasks:alice:s1"';
          if (inm === et) return Promise.resolve(new Response(null, { status: 304, headers: { etag: et } }));
          return Promise.resolve(json({ ok: true, count: 2, default_tab: 'global', preset: 'in_progress', in_progress_count: 2 }, et));
        }
        const m = /^\/api\/tasks\/([^?]+)/.exec(url);
        if (m?.[1]) {
          const id = decodeURIComponent(m[1]);
          if (holdDetailIds.has(id)) {
            return new Promise<Response>((res) => {
              const q = heldDetails.get(id) ?? [];
              q.push(res);
              heldDetails.set(id, q);
            });
          }
          const ver = detailVerOverride[id] ?? 2;
          const et = `W/"uid1:10:alice:0000000${ver}"`;
          if (inm === et) return Promise.resolve(new Response(null, { status: 304, headers: { etag: et } }));
          const sid = url.includes('store_id=sec') ? 'sec' : 'default';
          return Promise.resolve(json(mkDetailJson(id, ver, sid), et));
        }
        const et = 'W/"tasks:alice:l1"';
        if (inm === et) return Promise.resolve(new Response(null, { status: 304, headers: { etag: et } }));
        return Promise.resolve(json({
          ok: true,
          store_id: url.includes('store_id=sec') ? 'sec' : 'default',
          tasks: [
            mkRow('t-parent', 1, { is_container: true, children_ids: ['t-1'] }),
            mkRow('t-1', 2, { parent_id: 't-parent', parent_title: 'Title t-parent v1' }),
            mkRow('t-2', 3, { parent_id: 't-parent', parent_title: 'Title t-parent v1', owner: 'agent:worker-2' }),
          ],
          proposals: [],
          triage_items: [],
          inbox_items: [],
          total: 3,
        }, et));
      },
    };

    const factories = new Map<string, (root: HTMLElement, ctx: import('@imp/core/widgets').WidgetContext) => void>();
    const fakeReg = {
      register(manifest: { kind: string }, opts: { factory: (root: HTMLElement, ctx: import('@imp/core/widgets').WidgetContext) => void }) {
        factories.set(manifest.kind, opts.factory);
        return () => {};
      },
    };
    const pluginAc = new AbortController();
    const wbShell = currentFakeDoc.createElement('div');
    wbShell.dataset['widget'] = 'workbench.shell';
    const boardSlot = currentFakeDoc.createElement('div');
    boardSlot.dataset['widgetSlot'] = 'tasks.board';
    const detailSlot = currentFakeDoc.createElement('div');
    detailSlot.dataset['widgetSlot'] = 'tasks.detail';
    wbShell.append(boardSlot, detailSlot);
    currentFakeDoc.body.appendChild(wbShell);

    const bCtx = makeCtx({ view: 'tasks', task: 't-1', selfId: 'alice' });
    const dCtx = makeCtx({ view: 'tasks', task: 't-1', selfId: 'alice' });
    let navDispose: () => void = () => {};
    reactive.batch(() => {
      tasksMod.registerWidgets(fakeReg as never, {
        signal: pluginAc.signal,
        client,
        state: hostState as never,
        offlineCache: cache,
        navigate: (next) => {
          const merged = { ...bCtx.paramsSig.peek(), ...next };
          bCtx.paramsSig.value = merged;
          dCtx.paramsSig.value = merged;
        },
      });
      const nav = tasksMod.createTasksNavPlugin({
        client,
        state: { sync },
        offlineCache: cache,
        settingsSnapshot,
        view,
        registerPlugin: () => () => {},
      });
      navDispose = nav.dispose;
    });
    factories.get('tasks.board')!(boardSlot as unknown as HTMLElement, bCtx.ctx);
    factories.get('tasks.detail')!(detailSlot as unknown as HTMLElement, dCtx.ctx);
    // Simulate boot SSE status + hello + initial settings hydration.
    sync.value = { ...sync.value, phase: 'live', lastSeq: 0, lastSyncedAt: null };
    sync.value = { ...sync.value, phase: 'live', lastSeq: 10, lastSyncedAt: 1000 };
    settingsSnapshot.value = { sections: [{ id: 'tasks', fields: [{ path: 'plugins.tasks.badge.preset', effectiveValue: 'in_progress' }] }] };
    await new Promise((r) => setTimeout(r, 230));

    const sumGets = getLog.filter((g) => g.url === '/api/tasks/summary');
    const listGets = getLog.filter((g) => g.url.startsWith('/api/tasks?'));
    const detGets = getLog.filter((g) => g.url === '/api/tasks/t-1');
    assert.equal(sumGets.length, 1, `expected 1 summary GET, got ${sumGets.length}`);
    assert.equal(listGets.length, 1, `expected 1 list GET, got ${listGets.length}`);
    assert.equal(detGets.length, 1, `expected 1 detail GET, got ${detGets.length}`);

    // 2) Type inline discussion draft on t-1, then click board row t-2 (cold detail, held) -> frame-0 board-row seed!
    const detShell = detailSlot.querySelector('.imp-tasks-detail')!;
    const replyInp = detailSlot.querySelector('[data-part="thread-reply"]')!;
    replyInp.value = 'draft for t-1';

    holdDetailIds = new Set(['t-2']);
    const t2TitleBtn = boardSlot.querySelector('[data-task-id="t-2"]')!.querySelector('.imp-tasks-card-title-btn')!;
    t2TitleBtn.click();
    assert.equal(detShell.dataset['loadState'], 'content', 'seeded detail renders content on frame 0');
    assert.equal(detShell.dataset['seeded'], 'true');
    assert.ok(detShell.textContent.includes('Title t-2 v3'));
    assert.ok(detShell.textContent.includes('Summary t-2'));
    assert.ok(detShell.textContent.includes('worker-2'));
    assert.ok(detShell.textContent.includes('Title t-parent v1'), 'ancestor breadcrumb seeded on frame 0');
    assert.equal(detShell.textContent.includes('Fetching task details'), false);
    assert.equal(detShell.querySelector('imp-skeleton'), null, 'seed skeleton stays quiet at frame 0');
    assert.equal(replyInp.value, '', 't-2 starts with clean draft');
    replyInp.value = 'draft for t-2';

    await new Promise((r) => setTimeout(r, 150));
    assert.ok(
      detShell.querySelectorAll('.imp-tasks-detail-seed-slot').some((s) => !s.hidden && s.querySelector('imp-skeleton') !== null),
      'delayed seed skeleton after >=120ms',
    );

    // Join a shared single-flight caller on t-2, then switch back to t-1: shared caller must NOT be aborted!
    const scopeAlice = tasksMod.resolveTasksCacheScope({ client, cache, storeId: 'default', viewer: 'alice' });
    const t2CallsBefore = getLog.filter((g) => g.url === '/api/tasks/t-2').length;
    const sharedT2 = tasksMod.requestTaskDetail(client, 't-2', 'default', undefined, { scope: scopeAlice, cache });
    assert.equal(getLog.filter((g) => g.url === '/api/tasks/t-2').length, t2CallsBefore, 'shared caller joins in-flight t-2 GET');

    // Warm revisit t-1 paints full detail + restores draft on frame 0 with 0 flash and sends If-None-Match.
    dCtx.paramsSig.value = { view: 'tasks', task: 't-1', selfId: 'alice' };
    assert.equal(detShell.dataset['loadState'], 'content');
    assert.equal(detShell.dataset['seeded'], undefined);
    assert.ok(detShell.textContent.includes('Full description t-1 v2'));
    assert.ok(detShell.textContent.includes('Note for t-1'));
    assert.equal(detShell.querySelector('imp-skeleton'), null);
    assert.equal(detShell.textContent.includes('Fetching task details'), false);
    assert.equal(replyInp.value, 'draft for t-1', 't-1 inline discussion draft restored');

    // Resolve t-2 for shared caller: succeeds cleanly and does not clobber t-1.
    heldDetails.get('t-2')!.shift()!(json(mkDetailJson('t-2', 3), 'W/"uid1:10:alice:00000003"'));
    const sharedRes = await sharedT2;
    assert.equal(sharedRes.parsed.task.id, 't-2');
    assert.ok(detShell.textContent.includes('Full description t-1 v2'));
    await new Promise((r) => setTimeout(r, 20));
    const t1Reval = getLog.filter((g) => g.url === '/api/tasks/t-1').at(-1);
    assert.equal(t1Reval?.inm, 'W/"uid1:10:alice:00000002"');

    // 3) Version & optimistic safety: stale v1 server/seed response never overwrites t-2 v3 seed, draft, or outbox overlay.
    holdDetailIds = new Set();
    detailVerOverride = { 't-2': 1 };
    dCtx.paramsSig.value = { view: 'tasks', task: 't-2', selfId: 'alice' };
    await new Promise((r) => setTimeout(r, 25));
    assert.ok(detShell.textContent.includes('Title t-2 v3'), 'stale v1 response must not overwrite v3 board seed');
    assert.equal(replyInp.value, 'draft for t-2', 't-2 draft preserved across seed->full hydration');
    outboxSig.value = [{
      clientOpId: 'op-opt-1',
      storeId: 'default',
      status: 'queued',
      attempts: 0,
      createdAt: now + 5000,
      ops: [],
      action: { kind: 'task.update', payload: { id: 't-2', body: { title: 'Optimistic t-2', status: 'done' } } },
    } as unknown as import('@imp/core/state').OutboxEntry];
    assert.ok(detShell.textContent.includes('Optimistic t-2'), 'outbox overlay wins over seed/L1');
    assert.ok(detShell.textContent.includes('Note for t-2'), 'outbox overlay preserves discussion thread');
    outboxSig.value = [];

    // 4) Principal (selfId) switch clears 8-item LRU & rendered detail synchronously (zero cross-tenant bleed).
    assert.ok(tasksMod.getTasksDetailLruKeys(client, scopeAlice).includes('t-1'));
    holdDetailIds = new Set(['t-1']);
    bCtx.paramsSig.value = { view: 'tasks', task: 't-1', selfId: 'bob' };
    dCtx.paramsSig.value = { view: 'tasks', task: 't-1', selfId: 'bob' };
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client), [], 'viewer switch wipes LRU synchronously');
    assert.equal(detShell.textContent.includes('Full description t-1 v2'), false, 'no cross-tenant detail bleed');
    assert.equal(replyInp.value, '', 'no cross-tenant draft bleed');
    await new Promise((r) => setTimeout(r, 10));
    heldDetails.get('t-1')?.shift()?.(json(mkDetailJson('t-1', 2), 'W/"uid1:10:bob:00000002"'));
    await new Promise((r) => setTimeout(r, 25));
    holdDetailIds = new Set();

    // 5) Store switch clears LRU synchronously.
    sync.value = { ...sync.value, storeId: 'sec', lastSeq: 1 };
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client), [], 'store switch wipes LRU synchronously');
    await new Promise((r) => setTimeout(r, 25));

    // 6) HTTP 401 wipes LRU, board, and detail synchronously.
    assert.ok(tasksMod.getTasksDetailLruKeys(client).length >= 1);
    return401 = true;
    dCtx.paramsSig.value = { view: 'tasks', task: 't-9', selfId: 'bob' };
    await new Promise((r) => setTimeout(r, 25));
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client), [], '401 wipes LRU');
    assert.equal(detShell.dataset['loadState'], 'error');
    assert.equal(boardSlot.querySelector('.imp-tasks-shell')?.dataset['loadState'], 'error');
    return401 = false;

    // 7) Sign-out purgeInstance wipes synchronously; teardown cleans up.
    const purgeP = purgeInstance('inst-dl', { indexedDB: null, localStorage: null, sessionStorage: null });
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(client), []);
    await purgeP;
    dCtx.ac.abort();
    bCtx.ac.abort();
    navDispose();
    pluginAc.abort();
    wbShell.remove();
  });

  it('S6b: retires rebuildDataSig and diffs every feed, same-version enrichment & outbox overlay in O(N)', () => {
    for (const file of ['tasks_board.ts', 'tasks_model.ts', 'tasks_views.ts']) {
      const src = readFileSync(resolve(TASKS_UI, file), 'utf8');
      assert.equal(/\brebuildDataSig\b/.test(src), false, `${file}: rebuildDataSig retired`);
      assert.equal(/\bJSON\.stringify\b/.test(src), false, `${file}: zero JSON.stringify`);
    }
    const badRe = new RegExp('@' + 'ts-|:\\s*any\\b|\\bas\\s+any\\b|//[^\\n]*\\u00a7');
    for (const file of ['index.ts', 'tasks_model.ts', 'tasks_offline.ts', 'tasks_views.ts', 'tasks_board.ts', 'tasks_detail.ts']) {
      const src = readFileSync(resolve(TASKS_UI, file), 'utf8');
      assert.equal(badRe.test(src), false, `${file}: hygiene clean`);
    }

    // Structural guard: every tracked interface stays plain-data (no non-enumerable
    // container/object types) so recursive O(1)-allocation `sameTaskValue` covers
    // every field automatically, and every declared field is mutated at runtime below.
    const modelSrc = readFileSync(resolve(TASKS_UI, 'tasks_model.ts'), 'utf8');
    const nonPlainRe = /\b(?:Map|Set|ReadonlyMap|ReadonlySet|WeakMap|WeakSet|Date|RegExp|Function|Promise|ArrayBuffer|Uint8Array)\b|=>/;
    const trackedIfaces = [
      'TaskRow', 'TaskWaitingEntry', 'TaskOriginEntry', 'TaskPrereqEntry', 'TaskFrontierItem',
      'TaskRollup', 'TaskBlocker', 'TaskDecision', 'TaskDecisionRecord', 'TaskStallInfo',
      'TaskAttention', 'TaskAutoHandling', 'TaskReviewView', 'TaskDiffStat', 'TaskChangeView',
      'TaskEdgesView', 'TaskProposalMember', 'TaskProposal', 'TaskTriageFinding',
      'TaskTriageRelatedTask', 'TaskTriageLink', 'TaskTriageContext', 'TaskTriageItem',
      'TaskInboxItem', 'TaskPendingApproval', 'CriticalBlockerView', 'WorkstreamOriginThread',
      'WorkstreamView', 'ResolvedTaskPrincipals',
    ] as const;
    const ifaceFields = new Map<string, readonly string[]>();
    for (const iface of trackedIfaces) {
      const im = new RegExp(`export interface ${iface} \\{([\\s\\S]*?)\\n\\}`).exec(modelSrc);
      assert.ok(im, `missing interface ${iface}`);
      assert.equal(nonPlainRe.test(im[1]!), false, `${iface} must stay plain-data for sameTaskValue`);
      const fields = [...im[1]!.matchAll(/^\s*readonly ([a-zA-Z0-9_]+)\??:/gm)].map((m) => m[1]!);
      assert.ok(fields.length > 0, `${iface} has fields`);
      ifaceFields.set(iface, fields);
    }

    const ts = 1_798_000_000_000;
    const rawPayload = {
      ok: true,
      store_id: 'default',
      total: 1,
      dag_epoch: 1,
      tasks: [{
        id: 't-1', title: 'Alpha', summary: 'Sum', description: 'Desc', status: 'in_review', priority: 1,
        owner: 'agent:w1', assignee: 'agent:w1', channel: 'main', active_form: 'Step 1',
        blocked_kind: 'external', blocked_reason: 'br', parked_reason: 'pr', parked_stage: 'review',
        circuit_open: false, resolution: null, superseded_by: null,
        acceptance: ['a1'], steps: ['s1'], file_scopes: ['plugins/tasks/ui/**'],
        is_container: false, tags: ['ui'], version: 5, updated_at: ts, created_ms: ts,
        children_ids: ['c1'], depends_on: ['d1'], derived_from: ['node:m1'],
        origins: [{ handle: 'node:m1', id: 'm1', exists: true, deleted: false, title: 'Orig', channel: 'main' }],
        prerequisites: [{ id: 'd1', exists: true, deleted: false, title: 'Dep', status: 'in_progress', resolved: false }],
        rollup: {
          direct_counts: { todo: 1 }, leaf_counts: { todo: 1, done: 1 }, leaf_done: 1, leaf_total: 2,
          active_leaves: 1, live: true, own_decision: false, descendant_decisions: 0,
          frontier: [{ id: 'c1', title: 'Child', status: 'in_progress', active_form: 'Run' }],
        },
        blocker: { category: 'waiting', label: 'Waiting', summary: 'Wait CI', dependency_count: 1, circuit_open: false },
        decision: { id: 'dec-1', kind: 'choice', question: 'Pick?', options: ['A', 'B'], requested_by: 'agent:w1', requested_at_ms: ts },
        decision_history: [{ id: 'dh-1', kind: 'choice', question: 'Old?', answer: 'A', resolved_by: 'human:alice', resolved_at_ms: ts }],
        waiting_on: [{ kind: 'human', target: 'human:alice', label: 'alice', since_ms: ts }],
        descendant_waiting: [{ kind: 'agent', target: 'agent:w2', since_ms: ts }],
        unblocks_count: 2, attention_reason: 'review',
        attention: {
          reason: 'review', ask: 'Please review', unblocks_count: 2, since_ms: ts, stall_kind: 'idle_past_sla',
          inline_actions: ['approve'],
          stall: { stage: 'review', cause: 'slow', count: 1, limit: 3, conflict_files: ['a.ts'], actor: 'agent:r1', actor_state: 'idle' },
        },
        areas: ['ui'],
        review: { reviewers: ['human:alice'], round: 1, approvals: 0, required_approvals: 1 },
        change: { pending_change: 'chg-1', batch_id: 'b1', batch_phase: 'queued', peel_count: 0, conflict_files: ['x.ts'], diff_stat: { additions: 10, deletions: 2, files: 1 } },
        edges: { parent_id: 'p1', child_ids: ['c1'], depends_on: ['d1'], unblocks: ['u1'], derived_from: ['node:m1'], relates_to: [], assigned_to: ['agent:w1'], review_by: ['human:alice'], working_on: ['agent:w1'] },
      }],
      proposals: [{
        id: 'prop-1', title: 'Group', rule: 'area', score: 0.8, area: 'ui', member_ids: ['t-1'],
        members: [{ id: 't-1', exists: true, title: 'Alpha', status: 'in_review' }], updated_at: ts, node_version: 2,
      }],
      triage_items: [{
        id: 'tr-1', title: 'Triage', ask: 'Check', source: 'audit', kind: 'finding', author: 'bot',
        trusted: true, priority: 1, areas: ['ui'], action_path: '/api/triage/tr-1', expected_revision: 'e1', updated_at: ts,
        context: {
          automated: true, severity: 'warn', headline: 'H', summary: 'S',
          findings: [{ summary: 'f1', location: 'a.ts:1', detail: 'd1' }],
          file_scopes: ['a.ts'],
          related_tasks: [{ id: 't-1', exists: true, title: 'Alpha', status: 'in_review' }],
          related_links: [{ label: 'L', view: 'tasks', params: { tab: 'global' } }],
        },
      }],
      inbox_items: [{
        id: 'ib-1', reason: 'decision', kind: 'prompt', title: 'Confirm', ask: 'Proceed?',
        options: ['Yes', 'No'], recommendation: 'Yes', requester: 'agent:w1', since_ms: ts, one_way: false,
      }],
      pending_approvals: [{
        id: 'ap-1', node_version: 3, status: 'pending', agent: 'agent:w1', tool: 'run_shell_command',
        scope: 'net', action: 'net', target: 'example.com', domain: 'example.com', command: 'fetch',
        reason: 'docs', ttl_secs: 600, task_id: 't-1', task_title: 'Alpha', updated_ms: ts,
      }],
      workstreams: [{
        id: 'ws-1', kind: 'container', title: 'WS', done_count: 1, total_count: 2,
        leaf_counts: { done: 1, in_review: 1 }, active_agents: ['agent:w1'],
        critical_blocker: { task_id: 't-1', title: 'Alpha', status: 'in_review', attention_reason: 'review', unblocks_count: 2, chain_len: 1, external: false, missing: false },
        areas: ['ui'], origin_thread: { id: 'th-1', channel: 'main', title: 'Thread' },
        completed: false, task_ids: ['t-1'], updated_at: ts, priority: 1,
      }],
      completed_workstream_count: 0,
    };
    const parseInput = (
      mut?: (draft: typeof rawPayload) => void,
      doneOverride?: Record<string, unknown>,
      pending: ReadonlyMap<string, string> = new Map([['t-1', 'queued']]),
    ): import('../tasks_model.js').TasksBoardDataInput => {
      const draft = structuredClone(rawPayload);
      mut?.(draft);
      const p = tasksMod.parseTasksListResponse(draft)!;
      const done = [mkTask({ id: 'd-1', status: 'done', version: 2, updated_at: ts, ...doneOverride })];
      return {
        tasks: p.tasks, doneTasks: done, proposals: p.proposals, triageItems: p.triage_items,
        inboxItems: p.inbox_items, pendingApprovals: p.pending_approvals,
        workstreams: p.workstreams, completedWorkstreamCount: p.completed_workstream_count,
        pendingById: pending,
      };
    };

    const origStringify = JSON.stringify;
    let stringifyCalls = 0;
    JSON.stringify = ((...args: Parameters<typeof JSON.stringify>) => {
      stringifyCalls += 1;
      return origStringify(...args);
    }) as typeof JSON.stringify;
    try {
      const mutablePending = new Map<string, string>([['t-1', 'queued']]);
      const baseIn = parseInput(undefined, undefined, mutablePending);
      const r1 = tasksMod.diffTasksBoardRevision(null, baseIn);
      assert.equal(r1.changed, true);
      assert.ok(r1.sig.length < 64, `compact sig: ${r1.sig}`);
      const r2 = tasksMod.diffTasksBoardRevision(r1, parseInput());
      assert.equal(r2.changed, false);
      assert.equal(r2.rev, r1.rev);
      assert.equal(r2.sig, r1.sig);
      assert.equal(tasksMod.diffTasksBoardRevision(r2, parseInput()), r2, 'reuses frozen unchanged revision');

      type RevKey = 'tasksRev' | 'doneRev' | 'proposalsRev' | 'triageRev' | 'inboxRev' | 'approvalsRev' | 'workstreamsRev' | 'pendingRev';
      const allRevKeys: readonly RevKey[] = ['tasksRev', 'doneRev', 'proposalsRev', 'triageRev', 'inboxRev', 'approvalsRev', 'workstreamsRev', 'pendingRev'];
      const expectOnly = (label: string, key: RevKey, nextIn: import('../tasks_model.js').TasksBoardDataInput) => {
        const rn = tasksMod.diffTasksBoardRevision(r2, nextIn);
        assert.equal(rn.changed, true, `${label} must trigger change`);
        assert.notEqual(rn.sig, r2.sig, `${label} must bump sig`);
        for (const k of allRevKeys) {
          assert.equal(rn[k], r2[k] + (k === key ? 1 : 0), `${label}: ${k}`);
        }
      };

      const taskMuts: ReadonlyArray<readonly [string, (t: (typeof rawPayload)['tasks'][0]) => void]> = [
        ['title', (t) => { t.title = 'Beta'; }],
        ['status', (t) => { t.status = 'approved'; }],
        ['active_form', (t) => { t.active_form = 'Step 2'; }],
        ['description', (t) => { t.description = 'Desc2'; }],
        ['tags', (t) => { t.tags = ['ui', 'perf']; }],
        ['parked_reason', (t) => { t.parked_reason = 'pr2'; }],
        ['circuit_open', (t) => { t.circuit_open = true; }],
        ['resolution', (t) => { (t as Record<string, unknown>)['resolution'] = 'duplicate'; }],
        ['superseded_by', (t) => { (t as Record<string, unknown>)['superseded_by'] = 't-9'; }],
        ['unblocks_count', (t) => { t.unblocks_count = 3; }],
        ['attention_reason null', (t) => { (t as Record<string, unknown>)['attention_reason'] = null; }],
        ['attention_reason absent', (t) => { delete (t as Record<string, unknown>)['attention_reason']; }],
        ['attention.ask', (t) => { t.attention.ask = 'Updated ask'; }],
        ['attention.stall.cause', (t) => { t.attention.stall.cause = 'timeout'; }],
        ['attention.stall.conflict_files', (t) => { t.attention.stall.conflict_files = ['b.ts']; }],
        ['blocker.summary', (t) => { t.blocker.summary = 'Wait review'; }],
        ['review.approvals', (t) => { t.review.approvals = 1; }],
        ['review.round', (t) => { t.review.round = 2; }],
        ['change.batch_phase', (t) => { t.change.batch_phase = 'verifying'; }],
        ['change.diff_stat.additions', (t) => { t.change.diff_stat.additions = 11; }],
        ['change.conflict_files', (t) => { t.change.conflict_files = ['y.ts']; }],
        ['rollup.leaf_done', (t) => { t.rollup.leaf_done = 2; }],
        ['rollup.leaf_counts val', (t) => { t.rollup.leaf_counts.done = 2; }],
        ['rollup.leaf_counts extra', (t) => { (t.rollup.leaf_counts as Record<string, number>)['blocked'] = 1; }],
        ['rollup.frontier.active_form', (t) => { t.rollup.frontier[0]!.active_form = 'Verify'; }],
        ['decision.options', (t) => { t.decision.options = ['A', 'C']; }],
        ['decision_history.answer', (t) => { t.decision_history[0]!.answer = 'B'; }],
        ['waiting_on.target', (t) => { t.waiting_on[0]!.target = 'human:bob'; }],
        ['waiting_on.label', (t) => { t.waiting_on[0]!.label = 'Alice'; }],
        ['waiting_on.since_ms', (t) => { t.waiting_on[0]!.since_ms = ts + 1; }],
        ['descendant_waiting.target', (t) => { t.descendant_waiting[0]!.target = 'agent:w3'; }],
        ['edges.working_on', (t) => { t.edges.working_on = ['agent:w9']; }],
        ['prerequisites.resolved', (t) => { t.prerequisites[0]!.resolved = true; }],
        ['origins.deleted', (t) => { t.origins[0]!.deleted = true; }],
      ];
      for (const [label, fn] of taskMuts) expectOnly(`task.${label}`, 'tasksRev', parseInput((d) => fn(d.tasks[0]!)));
      const rNullAtt = tasksMod.diffTasksBoardRevision(null, parseInput((d) => { (d.tasks[0] as Record<string, unknown>)['attention_reason'] = null; }));
      assert.equal(tasksMod.diffTasksBoardRevision(rNullAtt, parseInput((d) => { delete (d.tasks[0] as Record<string, unknown>)['attention_reason']; })).changed, true);
      expectOnly('done.resolution', 'doneRev', parseInput(undefined, { resolution: 'already_shipped' }));
      expectOnly('proposal.title', 'proposalsRev', parseInput((d) => { d.proposals[0]!.title = 'Group 2'; }));
      expectOnly('proposal.score', 'proposalsRev', parseInput((d) => { d.proposals[0]!.score = 0.9; }));
      expectOnly('proposal.member.status', 'proposalsRev', parseInput((d) => { d.proposals[0]!.members[0]!.status = 'done'; }));
      expectOnly('triage.expected_revision', 'triageRev', parseInput((d) => { d.triage_items[0]!.expected_revision = 'e2'; }));
      expectOnly('triage.trusted', 'triageRev', parseInput((d) => { d.triage_items[0]!.trusted = false; }));
      expectOnly('triage.context.severity', 'triageRev', parseInput((d) => { d.triage_items[0]!.context.severity = 'error'; }));
      expectOnly('triage.context.finding.detail', 'triageRev', parseInput((d) => { d.triage_items[0]!.context.findings[0]!.detail = 'd2'; }));
      expectOnly('triage.context.related_task.status', 'triageRev', parseInput((d) => { d.triage_items[0]!.context.related_tasks[0]!.status = 'done'; }));
      expectOnly('triage.context.link.params', 'triageRev', parseInput((d) => { d.triage_items[0]!.context.related_links[0]!.params.tab = 'explore'; }));
      expectOnly('inbox.ask', 'inboxRev', parseInput((d) => { d.inbox_items[0]!.ask = 'Now?'; }));
      expectOnly('inbox.options', 'inboxRev', parseInput((d) => { d.inbox_items[0]!.options = ['Yes']; }));
      expectOnly('inbox.one_way', 'inboxRev', parseInput((d) => { d.inbox_items[0]!.one_way = true; }));
      expectOnly('inbox.recommendation', 'inboxRev', parseInput((d) => { d.inbox_items[0]!.recommendation = 'No'; }));
      expectOnly('approval.status', 'approvalsRev', parseInput((d) => { d.pending_approvals[0]!.status = 'approved'; }));
      expectOnly('approval.target', 'approvalsRev', parseInput((d) => { d.pending_approvals[0]!.target = 'other.com'; }));
      expectOnly('approval.ttl_secs', 'approvalsRev', parseInput((d) => { d.pending_approvals[0]!.ttl_secs = 1200; }));
      expectOnly('approval.command', 'approvalsRev', parseInput((d) => { d.pending_approvals[0]!.command = 'curl'; }));
      expectOnly('approval.task_title', 'approvalsRev', parseInput((d) => { d.pending_approvals[0]!.task_title = 'Beta'; }));
      expectOnly('ws.done_count', 'workstreamsRev', parseInput((d) => { d.workstreams[0]!.done_count = 2; }));
      expectOnly('ws.leaf_counts', 'workstreamsRev', parseInput((d) => { d.workstreams[0]!.leaf_counts.done = 2; }));
      expectOnly('ws.active_agents', 'workstreamsRev', parseInput((d) => { d.workstreams[0]!.active_agents = ['agent:w2']; }));
      expectOnly('ws.critical_blocker', 'workstreamsRev', parseInput((d) => { d.workstreams[0]!.critical_blocker.unblocks_count = 4; }));
      expectOnly('ws.origin_thread', 'workstreamsRev', parseInput((d) => { d.workstreams[0]!.origin_thread.title = 'T2'; }));
      expectOnly('ws.completedCount 0->1', 'workstreamsRev', parseInput((d) => { d.completed_workstream_count = 1; }));
      expectOnly('ws.completedCount 0->undef', 'workstreamsRev', { ...baseIn, completedWorkstreamCount: undefined });
      const rWsEmpty = tasksMod.diffTasksBoardRevision(null, { ...baseIn, workstreams: [] });
      assert.equal(tasksMod.diffTasksBoardRevision(rWsEmpty, { ...baseIn, workstreams: undefined }).changed, true);

      mutablePending.set('t-1', 'inflight');
      expectOnly('pending mutate in place', 'pendingRev', { ...baseIn, pendingById: mutablePending });
      expectOnly('pending flip conflict', 'pendingRev', { ...baseIn, pendingById: new Map([['t-1', 'conflict']]) });
      expectOnly('pending add', 'pendingRev', { ...baseIn, pendingById: new Map([['t-1', 'queued'], ['t-2', 'queued']]) });
      expectOnly('pending remove', 'pendingRev', { ...baseIn, pendingById: new Map() });

      const pm1 = new Map([['t-1', { primary: 'a', owner: 'a', worker: 'a', reviewer: 'r', assignee: '', reviewers: ['r'] }]]);
      const pm2 = new Map([['t-1', { primary: 'a', owner: 'a', worker: 'a', reviewer: 'r', assignee: '', reviewers: ['r'] }]]);
      const pm3 = new Map([['t-1', { primary: 'a', owner: 'a', worker: 'a', reviewer: 'r', assignee: '', reviewers: ['r', 'r2'] }]]);
      assert.equal(tasksMod.sameTaskPrincipalsMap(pm1, pm2), true);
      assert.equal(tasksMod.sameTaskPrincipalsMap(pm1, pm3), false);

      // Runtime field-coverage check across every declared field of all 29 tracked interfaces.
      const baseTaskWithAuto = {
        ...baseIn.tasks[0]!,
        auto_handling: {
          kind: 'long_running' as const, label: 'Long-running', summary: 'Still running',
          unblocks_count: 1, since_ms: ts, stall_kind: 'idle_past_sla' as const,
          stall: baseIn.tasks[0]!.attention!.stall!, inline_actions: ['defer'],
        },
      };
      const checkIface = <T>(
        iface: (typeof trackedIfaces)[number],
        root: T,
        path: readonly (string | number)[],
        eq: (a: T, b: T) => boolean,
      ) => {
        assert.equal(eq(root, structuredClone(root)), true, `${iface} clone must match`);
        for (const f of ifaceFields.get(iface)!) {
          const clone = structuredClone(root);
          let cur: unknown = clone;
          for (const seg of path) cur = (cur as Record<string | number, unknown>)[seg];
          const rec = cur as Record<string, unknown>;
          assert.ok(rec && typeof rec === 'object', `${iface} target missing at ${path.join('.')}`);
          const prev = rec[f];
          rec[f] = typeof prev === 'number' ? prev + 1
            : typeof prev === 'boolean' ? !prev
              : Array.isArray(prev) ? [...prev, '__s6b_mut__']
                : prev && typeof prev === 'object' ? { ...prev, __s6b_mut__: 1 }
                  : prev === '__s6b_mut__' ? '__s6b_mut_2__' : '__s6b_mut__';
          assert.equal(eq(root, clone), false, `${iface}.${f} mutation must be detected`);
        }
      };
      const taskPaths: ReadonlyArray<readonly [(typeof trackedIfaces)[number], readonly (string | number)[]]> = [
        ['TaskRow', []],
        ['TaskWaitingEntry', ['waiting_on', 0]],
        ['TaskOriginEntry', ['origins', 0]],
        ['TaskPrereqEntry', ['prerequisites', 0]],
        ['TaskFrontierItem', ['rollup', 'frontier', 0]],
        ['TaskRollup', ['rollup']],
        ['TaskBlocker', ['blocker']],
        ['TaskDecision', ['decision']],
        ['TaskDecisionRecord', ['decision_history', 0]],
        ['TaskStallInfo', ['attention', 'stall']],
        ['TaskAttention', ['attention']],
        ['TaskAutoHandling', ['auto_handling']],
        ['TaskReviewView', ['review']],
        ['TaskDiffStat', ['change', 'diff_stat']],
        ['TaskChangeView', ['change']],
        ['TaskEdgesView', ['edges']],
      ];
      for (const [iface, path] of taskPaths) checkIface(iface, baseTaskWithAuto, path, tasksMod.sameTaskRow);
      checkIface('TaskProposal', baseIn.proposals[0]!, [], tasksMod.sameTaskProposal);
      checkIface('TaskProposalMember', baseIn.proposals[0]!, ['members', 0], tasksMod.sameTaskProposal);
      checkIface('TaskTriageItem', baseIn.triageItems[0]!, [], tasksMod.sameTaskTriageItem);
      checkIface('TaskTriageContext', baseIn.triageItems[0]!, ['context'], tasksMod.sameTaskTriageItem);
      checkIface('TaskTriageFinding', baseIn.triageItems[0]!, ['context', 'findings', 0], tasksMod.sameTaskTriageItem);
      checkIface('TaskTriageRelatedTask', baseIn.triageItems[0]!, ['context', 'related_tasks', 0], tasksMod.sameTaskTriageItem);
      checkIface('TaskTriageLink', baseIn.triageItems[0]!, ['context', 'related_links', 0], tasksMod.sameTaskTriageItem);
      checkIface('TaskInboxItem', baseIn.inboxItems[0]!, [], tasksMod.sameTaskInboxItem);
      checkIface('TaskPendingApproval', baseIn.pendingApprovals[0]!, [], tasksMod.sameTaskPendingApproval);
      checkIface('WorkstreamView', baseIn.workstreams![0]!, [], tasksMod.sameWorkstreamView);
      checkIface('CriticalBlockerView', baseIn.workstreams![0]!, ['critical_blocker'], tasksMod.sameWorkstreamView);
      checkIface('WorkstreamOriginThread', baseIn.workstreams![0]!, ['origin_thread'], tasksMod.sameWorkstreamView);
      checkIface('ResolvedTaskPrincipals', pm1.get('t-1')!, [], (a, b) =>
        tasksMod.sameTaskPrincipalsMap(new Map([['t-1', a]]), new Map([['t-1', b]])));
      assert.equal(tasksMod.sameTaskValue(Object.assign(Object.create(null), { a: 1 }), Object.assign(Object.create(null), { a: 1 })), true);
      assert.equal(tasksMod.sameTaskValue(Object.assign(Object.create(null), { a: 1 }), Object.assign(Object.create(null), { a: 2 })), false);
      assert.equal(tasksMod.sameTaskValue({ a: null }, {}), false);
      assert.equal(tasksMod.sameTaskValue({ a: undefined }, {}), false);
      assert.equal(tasksMod.sameTaskValue(Number.NaN, Number.NaN), true);
      assert.equal(tasksMod.sameTaskValue({ toString: Object.prototype.toString }, {}), false);

      // 1,000-task fresh-parsed diff allocates zero JSON strings and detects last-row/reorder changes.
      const mk1k = () => Array.from({ length: 1000 }, (_, i) => mkTask({
        id: `t-${i}`, title: `Task ${i}`, status: 'in_progress', version: 3, updated_at: ts + i,
        tags: ['ui'], active_form: `Step ${i % 5}`,
      }));
      const emptyIn = { doneTasks: [], proposals: [], triageItems: [], inboxItems: [], pendingApprovals: [], workstreams: undefined, completedWorkstreamCount: undefined, pendingById: new Map<string, string>() };
      const listA = mk1k();
      const listB = mk1k();
      const rk1 = tasksMod.diffTasksBoardRevision(null, { ...emptyIn, tasks: listA });
      assert.equal(tasksMod.diffTasksBoardRevision(rk1, { ...emptyIn, tasks: listB }).changed, false);
      const listSwap = [...listB];
      [listSwap[998], listSwap[999]] = [listSwap[999]!, listSwap[998]!];
      assert.equal(tasksMod.diffTasksBoardRevision(rk1, { ...emptyIn, tasks: listSwap }).changed, true);
      assert.equal(stringifyCalls, 0, 'zero JSON.stringify calls across all revision diffs');
    } finally {
      JSON.stringify = origStringify;
    }
  });

  it('S6b: 0-churn SWR, same-version keyed row update, outbox overlay, small-list parity & AbortSignal teardown', async () => {
    const omniHelpers = await import('@imp/components/omnibox_helpers');
    const ts = Date.now() - 3.5 * 3_600_000;
    const origStringify = JSON.stringify;
    const mkResp = (body: unknown, status = 200, etag?: string) =>
      new Response(status === 304 ? null : origStringify(body), {
        status,
        headers: { 'content-type': 'application/json', ...(etag ? { etag } : {}) },
      });
    const sumBody = (n: number) => ({
      ok: true, store_id: 'default', preset: 'in_progress', count: n, default_tab: 'global',
      running_count: n, done_30m_count: 0, done_24h_count: 0,
      stage_counts: { blocked: 0, in_progress: n, in_review: 0, approved: 0, todo: 0, done: 0 },
    });

    // Small list (<= TASKS_VIRTUAL_THRESHOLD) and empty/filtered-empty: zero vlist/vspacer elements.
    const smallHost = currentFakeDoc.createElement('div');
    const smallCtx = makeCtx({ view: 'tasks', tab: 'global' });
    const smallRows = Array.from({ length: tasksMod.TASKS_VIRTUAL_THRESHOLD }, (_, i) => ({
      id: `sm-${i}`, title: `Small ${i}`, status: 'in_progress', priority: 2, version: 1, updated_at: ts - i * 1000, attention: null,
    }));
    let smallPayload = smallRows;
    const smallBoard = tasksMod.mountTasksBoard(smallHost as unknown as HTMLElement, smallCtx.ctx, {
      client: {
        fetch: async (url: string) => url.includes('/summary')
          ? mkResp(sumBody(smallPayload.length))
          : mkResp({ ok: true, store_id: 'default', tasks: smallPayload, total: smallPayload.length, proposals: [], dag_epoch: 1 }),
      },
      navigate: (next) => { smallCtx.paramsSig.value = { ...smallCtx.paramsSig.value, ...next }; },
    });
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(smallHost.querySelectorAll('.imp-tasks-card').length, 30);
    assert.equal(smallHost.querySelectorAll('.imp-tasks-vlist').length, 0);
    assert.equal(smallHost.querySelectorAll('.imp-tasks-vspacer').length, 0);
    assert.equal(smallHost.textContent.includes('Clear filters'), false);
    smallCtx.paramsSig.value = { view: 'tasks', tab: 'global', q: 'no-such-task' };
    assert.equal(smallHost.querySelectorAll('.imp-tasks-vspacer').length, 0);
    assert.equal(smallHost.textContent.includes('Clear filters'), true);
    smallPayload = [];
    smallCtx.paramsSig.value = { view: 'tasks', tab: 'global' };
    await smallBoard.refresh();
    assert.equal(smallHost.querySelectorAll('.imp-tasks-vspacer').length, 0);
    assert.equal(smallHost.textContent.includes('Clear filters'), false);
    smallCtx.ac.abort();

    // 500-task board with ResizeObserver + JSON.stringify instrumentation.
    const g = globalThis as Record<string, unknown>;
    const prevRo = g['ResizeObserver'];
    let roCreated = 0;
    let roActive = 0;
    class FakeRo {
      private dead = false;
      constructor(_cb: () => void) { roCreated += 1; }
      observe(): void { if (!this.dead) roActive += 1; }
      unobserve(): void {}
      disconnect(): void { if (!this.dead) { this.dead = true; roActive = Math.max(0, roActive - 1); } }
    }
    g['ResizeObserver'] = FakeRo;

    const rows: Array<Record<string, unknown>> = Array.from({ length: 500 }, (_, i) => ({
      id: `task-${i + 1}`,
      title: `Task ${i + 1}`,
      status: i < 450 ? 'in_progress' : 'done',
      priority: 2,
      version: 1,
      updated_at: ts - i * 1000,
      ...(i >= 450 ? { completed_at_ms: ts - i * 1000 } : {}),
      active_form: `Working ${i + 1}`,
      areas: ['ui'],
      tags: ['area:ui'],
      attention: null,
    }));
    const proposals = [{ id: 'p-1', title: 'Group UI', rule: 'area', score: 0.9, area: 'ui', member_ids: ['task-1'], members: [], updated_at: ts, node_version: 1 }];
    const triage = [{ id: 'tr-1', title: 'Triage UI', ask: 'Inspect', source: 'audit', kind: 'finding', trusted: true, priority: 2, areas: ['ui'], updated_at: ts }];
    let etag = 'W/"u:1:alice:00000001"';
    let allow304 = false;
    let boardStringify = 0;
    JSON.stringify = ((...args: Parameters<typeof JSON.stringify>) => {
      boardStringify += 1;
      return origStringify(...args);
    }) as typeof JSON.stringify;

    const wb = currentFakeDoc.createElement('div');
    wb.dataset['widget'] = 'workbench.shell';
    const hostEl = currentFakeDoc.createElement('div');
    const detSlot = currentFakeDoc.createElement('div');
    detSlot.dataset['widgetSlot'] = 'tasks.detail';
    wb.append(hostEl, detSlot);
    currentFakeDoc.body.appendChild(wb);
    const bCtx = makeCtx({ view: 'tasks', tab: 'global' });
    const outboxSig = reactive.signal<readonly import('@imp/core/state').OutboxEntry[]>([]);
    const client = {
      fetch: async (url: string, init?: RequestInit) => {
        const hdrs = new Headers(init?.headers);
        if (url.includes('/summary')) return mkResp(sumBody(450));
        if (allow304 && hdrs.get('if-none-match') === etag) return mkResp(null, 304, etag);
        return mkResp({ ok: true, store_id: 'default', tasks: rows, total: rows.length, proposals, triage_items: triage, dag_epoch: 1 }, 200, etag);
      },
    };
    const navs: Array<Record<string, unknown>> = [];
    try {
      const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, bCtx.ctx, {
        client,
        getViewerUserName: () => 'alice',
        state: {
          sync: bCtx.syncSig as unknown as import('@imp/core/reactive').ReadonlySignal<import('@imp/core/state').SyncStatus>,
          outbox: outboxSig,
          enqueue: async () => { throw new Error('unused'); },
        } as unknown as import('../tasks_detail.js').TasksReadableState,
        navigate: (next) => {
          navs.push(next);
          bCtx.paramsSig.value = { ...bCtx.paramsSig.value, ...next };
        },
        ...makeKeyHost(bCtx.ac.signal),
      });
      await new Promise((r) => setTimeout(r, 30));

      const shell = hostEl.querySelector('.imp-tasks-shell')!;
      const scrollEl = hostEl.querySelector('.imp-tasks-scroll')!;
      const countEls = (n: FakeElement): number => 1 + n.children.reduce((s, c) => s + countEls(c), 0);
      assert.equal(scrollEl.dataset['hasVirtual'], 'true');
      assert.ok(hostEl.querySelectorAll('.imp-tasks-card').length < 40, 'only window + overscan mounted');
      assert.ok(countEls(shell) <= 1200, `mounted elements=${countEls(shell)}`);
      assert.ok(roCreated >= 1 && roActive === 1, `single active ResizeObserver: created=${roCreated} active=${roActive}`);

      // Unchanged 200 & 304 SWR refresh: 0 DOM churn, preserves card identity, focus, selection, scrollTop.
      const secBefore = hostEl.querySelector('[data-stage="in_progress"]')!;
      const c1 = hostEl.querySelector('[data-task-id="task-1"]')!;
      const c2 = hostEl.querySelector('[data-task-id="task-2"]')!;
      bCtx.paramsSig.value = { view: 'tasks', tab: 'global', task: 'task-1' };
      c1.focus();
      scrollEl.scrollTop = 42;
      let domOps = 0;
      const origCreate = currentFakeDoc.createElement.bind(currentFakeDoc);
      const origIns = FakeElement.prototype.insertBefore;
      const origRem = FakeElement.prototype.removeChild;
      currentFakeDoc.createElement = (t: string) => { domOps += 1; return origCreate(t); };
      FakeElement.prototype.insertBefore = function (n, r) { domOps += 1; return origIns.call(this, n, r); };
      FakeElement.prototype.removeChild = function (n) { domOps += 1; return origRem.call(this, n); };
      try {
        await board.refresh(); // 200 identical payload
        allow304 = true;
        await board.refresh(); // 304 Not Modified
      } finally {
        currentFakeDoc.createElement = origCreate;
        FakeElement.prototype.insertBefore = origIns;
        FakeElement.prototype.removeChild = origRem;
        allow304 = false;
      }
      assert.equal(domOps, 0, '0 DOM churn on unchanged 200/304 SWR refresh');
      assert.equal(hostEl.querySelector('[data-task-id="task-1"]'), c1);
      assert.equal(c1.classList.contains('is-selected'), true);
      assert.equal(currentFakeDoc.activeElement, c1);
      assert.equal(scrollEl.scrollTop, 42);

      // Same-version / same-updated_at enrichment updates only task-1, preserving shell & sibling c2.
      rows[0] = { ...rows[0]!, active_form: 'Enriched step', unblocks_count: 4 };
      etag = 'W/"u:2:alice:00000002"';
      await board.refresh();
      assert.equal(hostEl.querySelector('[data-stage="in_progress"]'), secBefore);
      assert.equal(hostEl.querySelector('[data-task-id="task-2"]'), c2, 'sibling card reused');
      const c1After = hostEl.querySelector('[data-task-id="task-1"]')!;
      assert.ok(c1After.textContent.includes('Enriched step'));
      assert.ok(c1After.textContent.includes('4'));

      // Optimistic outbox queued -> conflict -> failed -> cleared invalidates only task-1 immediately.
      const mkOp = (status: 'queued' | 'conflict' | 'failed') => [{
        clientOpId: 'op-s6b', storeId: 'default', status, attempts: 0, createdAt: ts + 10, ops: [],
        action: { kind: 'task.update', payload: { id: 'task-1', body: { title: 'Opt 1' } } },
      } as unknown as import('@imp/core/state').OutboxEntry];
      for (const st of ['queued', 'conflict', 'failed'] as const) {
        outboxSig.value = mkOp(st);
        const lbl = tasksMod.outboxStatusBadge(st)!.label;
        assert.ok(hostEl.querySelector('[data-task-id="task-1"]')!.textContent.includes(lbl), `badge ${lbl}`);
        assert.equal(hostEl.querySelector('[data-task-id="task-2"]'), c2);
      }
      outboxSig.value = [];
      assert.equal(hostEl.querySelector('[data-task-id="task-1"]')!.textContent.includes('Opt 1'), false);

      // PageSearchSource indexes all 500 tasks + 2 peers; jumps to off-screen task-420, collapsed Done task-490 & peers.
      const src = omniHelpers.findPageSearch(shell as unknown as Element)!;
      const items = src.getItems();
      assert.equal(items.length, 502, 'all 500 tasks + proposal + triage indexed');
      const hit420 = items.find((it) => it.id === 'item:task-420')!;
      const el420 = await hit420.resolveTarget!() as unknown as FakeElement;
      assert.equal(el420.dataset['taskId'], 'task-420');
      assert.equal(el420.dataset['cursor'], 'true');
      const hit490 = items.find((it) => it.id === 'item:task-490')!;
      const el490 = await hit490.resolveTarget!() as unknown as FakeElement;
      assert.equal(el490.dataset['taskId'], 'task-490');
      assert.equal(hostEl.querySelector('.imp-tasks-achieved')!.open, true, 'Done auto-expanded');
      const hitProp = items.find((it) => it.id === 'item:p-1')!;
      assert.equal((await hitProp.resolveTarget!() as unknown as FakeElement).dataset['proposalId'], 'p-1');
      const hitTr = items.find((it) => it.id === 'item:triage:tr-1')!;
      assert.equal((await hitTr.resolveTarget!() as unknown as FakeElement).dataset['navKey'], 'triage:tr-1');

      // j/k navigation across virtualized rows + Enter opens drawer with board-row detail seed.
      await hit420.resolveTarget!();
      for (let i = 0; i < 3; i += 1) {
        currentFakeDoc.dispatchEvent(new FakeEvent('keydown', { key: 'j', code: 'KeyJ', bubbles: true, cancelable: true }));
      }
      assert.equal(currentFakeDoc.activeElement?.dataset['taskId'], 'task-423');
      currentFakeDoc.dispatchEvent(new FakeEvent('keydown', { key: 'k', code: 'KeyK', bubbles: true, cancelable: true }));
      assert.equal(currentFakeDoc.activeElement?.dataset['taskId'], 'task-422');
      currentFakeDoc.dispatchEvent(new FakeEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      assert.equal(navs.at(-1)?.['task'], 'task-422');
      const scope = tasksMod.resolveTasksCacheScope({ client, storeId: 'default', viewer: 'alice' });
      const seed = tasksMod.resolveInitialTaskDetail(client, scope, 'task-422', null);
      assert.equal(seed?.detail.task.id, 'task-422');
      assert.equal(seed?.isSeed, true);

      // Hide disconnects ResizeObserver & sets data-pane-hidden; reveal re-attaches; abort tears down all.
      bCtx.paramsSig.value = { view: 'chat' };
      assert.equal(shell.dataset['paneHidden'], 'true');
      assert.equal(roActive, 0, 'observer paused while inactive');
      bCtx.paramsSig.value = { view: 'tasks', tab: 'global' };
      assert.equal(shell.dataset['paneHidden'], undefined);
      assert.equal(roActive, 1, 'observer re-attached on reveal');
      bCtx.ac.abort();
      assert.equal(roActive, 0, 'observer disconnected on AbortSignal');
      assert.equal(scrollEl.listeners.get('scroll')?.length ?? 0, 0, 'scroll listeners removed on AbortSignal');
      assert.equal(boardStringify, 0, 'zero JSON.stringify calls inside mounted tasks.board');
    } finally {
      JSON.stringify = origStringify;
      if (prevRo === undefined) delete g['ResizeObserver'];
      else g['ResizeObserver'] = prevRo;
      bCtx.ac.abort();
      wb.remove();
    }
  });

  it('dismisses triage, triage-task, proposal, and deferred cards at 0ms with in-place toast morphing, stale-GET fencing, rollback, undo, offline, and store-switch safety', async () => {
    const toastMod = await import('@imp/components/toast');
    toastMod.clearToasts(currentFakeDoc as unknown as Document);
    const activeToasts = () =>
      (currentFakeDoc.querySelectorAll('imp-toast') as unknown as Array<import('@imp/components/toast').ImpToast>)
        .filter((t) => !t.dismissed);
    const now = Date.now();
    const jsonRes = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

    const mkTriage = (id: string, title: string, rev: string, prio = 1) => ({
      id,
      kind: 'shift_left_ratchet',
      source: 'shift_left',
      trusted: true,
      priority: prio,
      title,
      ask: `Review ${title}`,
      areas: ['ui'],
      updated_at: now - 30_000,
      expected_revision: rev,
      action_path: `/api/flywheel/triage/${encodeURIComponent(id)}`,
      context: { headline: title, detail: `Detail for ${title}` },
    });
    const mkTriageTask = (id: string, title: string, version = 3) =>
      mkTask({
        id,
        title,
        status: 'todo',
        priority: 1,
        version,
        updated_at: now - 20_000,
        tags: ['triage', 'waiting:human:alice'],
        waiting_on: [{ kind: 'human', target: 'human:alice', since_ms: now - 20_000 }],
        attention_reason: 'triage',
        attention: { reason: 'triage', ask: `Triage ${title}`, unblocks_count: 0, since_ms: now - 20_000, inline_actions: ['accept', 'reject', 'defer'] },
      });

    let serverTriage = [
      mkTriage('flywheel_binding:a', 'Add safety guard', 'rev-a1', 1),
      mkTriage('flywheel_binding:b', 'Fix flaky timer', 'rev-b1', 1),
      mkTriage('flywheel_binding:c', 'Already gone item', 'rev-c1', 2),
    ];
    let serverTasks = [
      mkTriageTask('t-tri-1', 'Triage task one', 3),
      mkTriageTask('t-tri-2', 'Triage task two', 4),
    ];
    let serverProposals = [
      {
        id: 'prop-opt-1', title: 'Group UI fixes', rule: 'area', score: 0.9, area: 'ui',
        member_ids: ['t-tri-1'], members: [{ id: 't-tri-1', exists: true, title: 'Triage task one', status: 'todo' }],
        updated_at: now - 10_000, node_version: 2,
      },
      {
        id: 'prop-opt-2', title: 'Group offline fixes', rule: 'area', score: 0.8, area: 'ui',
        member_ids: ['t-tri-2'], members: [{ id: 't-tri-2', exists: true, title: 'Triage task two', status: 'todo' }],
        updated_at: now - 5_000, node_version: 1,
      },
    ];
    const secondaryTriage = [mkTriage('flywheel_binding:a', 'Secondary binding A', 'rev-sec-1', 1)];
    const payloadFor = (sid: string) => ({
      ok: true,
      store_id: sid,
      tasks: sid === 'secondary' ? [] : serverTasks,
      total: sid === 'secondary' ? 0 : serverTasks.length,
      next_cursor_ts: null,
      next_cursor_id: null,
      proposals: sid === 'secondary' ? [] : serverProposals,
      triage_items: sid === 'secondary' ? secondaryTriage : serverTriage,
      default_defer_ms: 14_400_000,
      dag_epoch: 1,
    });

    const pendingWrites: Array<{ method: string; url: string; body: Record<string, unknown>; resolve: (r: Response) => void }> = [];
    const pendingGets: Array<{ url: string; resolve: (r: Response) => void }> = [];
    let holdGets = false;
    const summary = tasksMod.parseTasksSummaryPayload({ ok: true, preset: 'in_progress', count: 0, default_tab: 'global' });
    const outboxSig = reactive.signal<readonly import('@imp/core/state').OutboxEntry[]>([]);
    const { ctx, ac, syncSig } = makeCtx({ view: 'tasks', tab: 'global' });
    syncSig.value = { ...syncSig.peek(), phase: 'live' } as typeof syncSig.value;
    const obExecutors = new Map<string, import('@imp/core/state').OutboxActionExecutor>();
    const obDrain = (entry: import('@imp/core/state').OutboxEntry): void => {
      const fn = entry.action ? obExecutors.get(entry.action.kind) : undefined;
      if (!fn || syncSig.peek().phase !== 'live') return;
      const inflight = { ...entry, status: 'inflight' as const, attempts: entry.attempts + 1 };
      outboxSig.value = outboxSig.peek().map((e) => (e.clientOpId === entry.clientOpId ? inflight : e));
      void fn(inflight, {
        storeId: syncSig.peek().storeId,
        signal: ac.signal,
        getBlob: async () => null,
        resolveId: (id: string) => id,
      }).then((res) => {
        if (ac.signal.aborted) return;
        if (res.ok) {
          outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== entry.clientOpId);
        } else if (res.kind === 'backend' || res.kind === 'network') {
          outboxSig.value = outboxSig.peek().map((e) => e.clientOpId === entry.clientOpId
            ? { ...inflight, status: 'queued' as const, needsProbe: true, error: { kind: 'backend' as const, message: res.message } }
            : e);
        } else {
          outboxSig.value = outboxSig.peek().map((e) => e.clientOpId === entry.clientOpId
            ? { ...inflight, status: res.kind === 'precondition' ? 'conflict' as const : 'failed' as const, error: { kind: res.kind === 'precondition' ? 'precondition' as const : 'validation' as const, message: res.message } }
            : e);
        }
      });
    };
    const stateWithOutbox = {
      ...ctx.state,
      outbox: outboxSig,
      enqueue: async (tx: { clientOpId?: string; action?: { kind: string; payload: Record<string, unknown> }; ops?: readonly unknown[]; dependsOn?: readonly string[] }) => {
        const entry = {
          clientOpId: tx.clientOpId ?? 'ob-prop-1',
          createdAt: Date.now(),
          status: 'queued',
          attempts: 0,
          dependsOn: tx.dependsOn ?? [],
          ops: tx.ops ?? [],
          ...(tx.action ? { action: tx.action } : {}),
        } as unknown as import('@imp/core/state').OutboxEntry;
        outboxSig.value = [...outboxSig.peek(), entry];
        queueMicrotask(() => obDrain(entry));
        return entry;
      },
      registerActionExecutor: (kind: string, fn: import('@imp/core/state').OutboxActionExecutor) => {
        obExecutors.set(kind, fn);
        return () => { if (obExecutors.get(kind) === fn) obExecutors.delete(kind); };
      },
    };
    const client = {
      fetch(url: string, init?: RequestInit) {
        const u = String(url);
        const method = (init?.method ?? 'GET').toUpperCase();
        if (method === 'GET') {
          const sid = u.includes('store_id=secondary') ? 'secondary' : 'default';
          if (holdGets) return new Promise<Response>((resolve) => pendingGets.push({ url: u, resolve }));
          return Promise.resolve(jsonRes(payloadFor(sid)));
        }
        const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
        return new Promise<Response>((resolve) => pendingWrites.push({ method, url: u, body, resolve }));
      },
    };

    const hostEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(hostEl);
    tasksMod.registerTaskOutboxExecutors({
      state: stateWithOutbox as unknown as import('../tasks_offline.ts').TasksOutboxState,
      client,
      signal: ac.signal,
    });
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, {
      client,
      state: stateWithOutbox as unknown as import('../tasks_offline.ts').TasksOutboxState,
      getSummary: () => summary,
      getViewerUserName: () => 'alice',
    });
    await new Promise((r) => setTimeout(r, 25));

    const triageBucket = () => hostEl.querySelector('[data-bucket="triage"]');
    const bucketCount = () => triageBucket()?.querySelector('.imp-tasks-bucket-head')?.querySelector('imp-badge')?.textContent ?? '0';
    const triageCard = (id: string) => hostEl.querySelector(`[data-triage-id="${id}"]`);
    const nyTaskCard = (id: string) => hostEl.querySelector('[data-part="needs-you"]')?.querySelector(`[data-task-id="${id}"]`) ?? null;
    const propCard = (id: string) => hostEl.querySelector(`[data-proposal-id="${id}"]`);
    const offlineMod = await import('../tasks_offline.ts');
    assert.equal(bucketCount(), '7');

    // 1. Focus handoff + 0ms Accept on triage card A + working toast; stale GET cannot resurrect; 200 morphs same toast with Undo.
    const cardA = triageCard('flywheel_binding:a')!;
    const navBefore = hostEl.querySelectorAll('[data-nav-key]').map((el) => el.dataset['navKey']);
    const idxA = navBefore.indexOf('triage:flywheel_binding:a');
    const expectedNextKey = navBefore[idxA + 1] ?? navBefore[idxA - 1];
    const acceptA = cardA.querySelector('[data-action="accept"]')!;
    acceptA.focus();
    acceptA.click();
    assert.equal(Boolean(triageCard('flywheel_binding:a')), false, 'triage card disappears at 0ms');
    assert.equal(bucketCount(), '6', 'triage bucket count decrements at 0ms');
    assert.equal(currentFakeDoc.activeElement?.dataset['navKey'], expectedNextKey, 'focus hands off to adjacent row');
    const toastA = activeToasts().at(-1);
    assert.ok(toastA, 'working toast cued synchronously at 0ms');
    assert.equal(toastA.tone, 'info');
    assert.equal(toastA.duration, 0);
    assert.match(toastA.message, /Accepting/i);
    assert.equal(pendingWrites.length, 1);

    // Concurrent Accept on expanded triage card B gets its own non-clobbered toast; mid-flight refresh updates B's title without resurrecting A or B.
    triageCard('flywheel_binding:b')!.querySelector('[data-part="triage-toggle"]')!.click();
    assert.ok(triageCard('flywheel_binding:b')!.querySelector('[data-part="triage-details"]'));
    triageCard('flywheel_binding:b')!.querySelector('[data-action="accept"]')!.click();
    assert.equal(Boolean(triageCard('flywheel_binding:b')), false, 'triage card B disappears at 0ms');
    assert.equal(bucketCount(), '5');
    const toastB = activeToasts().at(-1)!;
    assert.equal(toastB !== toastA, true, 'distinct sibling accepts do not share one toast');

    serverTriage = serverTriage.map((it) =>
      it.id === 'flywheel_binding:b'
        ? { ...it, title: 'Fix flaky timer (SSE v2)', context: { headline: 'Fix flaky timer (SSE v2)', detail: 'Updated detail' } }
        : it,
    );
    await board.refresh();
    assert.equal(Boolean(triageCard('flywheel_binding:a')), false, 'mid-flight GET keeps A hidden');
    assert.equal(Boolean(triageCard('flywheel_binding:b')), false, 'mid-flight GET keeps B hidden');

    // Start a stale GET before A resolves 200; A stays hidden across stale GET and morphs toastA in place with Undo.
    holdGets = true;
    void board.refresh();
    assert.equal(pendingGets.length, 1);
    const staleSnap = payloadFor('default');
    pendingWrites.find((w) => w.url.includes('flywheel_binding%3Aa'))!.resolve(jsonRes({
      ok: true,
      receipt: {
        door: 'two_way',
        undo: {
          action: 'reopen',
          label: 'Undo triage',
          endpoint: '/api/flywheel/triage/flywheel_binding:a',
          payload: { action: 'reopen', expected_revision: 'rev-a1' },
        },
      },
    }));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(toastA.message, 'Accepted \u2014 task queued');
    assert.equal(toastA.tone, 'ok');
    assert.ok(toastA.duration > 0, 'settled toast arms auto-dismiss timer');
    assert.equal(toastA.undo, true, 'two-way receipt attaches Undo');
    assert.equal(toastB.tone, 'info', 'sibling toast B remains working');
    pendingGets.shift()!.resolve(jsonRes(staleSnap));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(Boolean(triageCard('flywheel_binding:a')), false, 'stale pre-200 GET must not resurrect A');
    serverTriage = serverTriage.filter((it) => it.id !== 'flywheel_binding:a');
    pendingGets.shift()!.resolve(jsonRes(payloadFor('default')));
    await new Promise((r) => setTimeout(r, 15));
    holdGets = false;

    // 2. B fails with 500: restores from latest SSE snapshot, preserves expanded state, morphs toastB to danger with Retry.
    pendingWrites.find((w) => w.url.includes('flywheel_binding%3Ab'))!.resolve(jsonRes({ ok: false, error: 'rpc timeout' }, 500));
    await new Promise((r) => setTimeout(r, 15));
    const restoredB = triageCard('flywheel_binding:b')!;
    assert.ok(restoredB, '500 restores triage card B');
    assert.equal(restoredB.querySelector('[data-part="triage-headline"]')?.textContent, 'Fix flaky timer (SSE v2)');
    assert.ok(restoredB.querySelector('[data-part="triage-details"]'), '500 preserves expanded state');
    assert.equal(toastB.tone, 'danger');
    assert.equal(toastB.action, 'Retry');

    // Undo on A posts reopen to the encoded actionPath and restores A.
    const writesBeforeUndo = pendingWrites.length;
    assert.equal(toastA.triggerUndo(), true);
    assert.equal(pendingWrites.length, writesBeforeUndo + 1);
    const undoWrite = pendingWrites.at(-1)!;
    assert.equal(undoWrite.url, '/api/flywheel/triage/flywheel_binding%3Aa');
    assert.equal(undoWrite.body['action'], 'reopen');
    assert.equal(undoWrite.body['expected_revision'], 'rev-a1');
    serverTriage = [mkTriage('flywheel_binding:a', 'Add safety guard', 'rev-a1', 1), ...serverTriage];
    undoWrite.resolve(jsonRes({ ok: true }));
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(triageCard('flywheel_binding:a'));

    // 3. C returns 404: stays hidden and reloads cleanly without flashing back.
    triageCard('flywheel_binding:c')!.querySelector('[data-action="reject"]')!.click();
    assert.equal(Boolean(triageCard('flywheel_binding:c')), false, 'triage card C disappears at 0ms');
    serverTriage = serverTriage.filter((it) => it.id !== 'flywheel_binding:c');
    pendingWrites.find((w) => w.url.includes('flywheel_binding%3Ac'))!.resolve(jsonRes({ ok: false, error: 'not found' }, 404));
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(Boolean(triageCard('flywheel_binding:c')), false, '404 keeps triage card C hidden');

    // 4. Triage-task Accept dismisses at 0ms, does NOT poison detail seed/LRU version on 500, and restores with version 3.
    const scopeAlice = offlineMod.resolveTasksCacheScope({ storeId: 'default', viewer: 'alice' });
    offlineMod.putTaskDetailLru(client, scopeAlice, offlineMod.buildTaskDetailSeed(serverTasks[0]!, undefined, 'default'));
    nyTaskCard('t-tri-1')!.querySelector('[data-action="accept"]')!.click();
    assert.equal(Boolean(nyTaskCard('t-tri-1')), false, 'triage task leaves Needs You at 0ms');
    const triTaskToast = activeToasts().at(-1)!;
    assert.equal(triTaskToast.tone, 'info');
    pendingWrites.find((w) => w.url.endsWith('/api/tasks/t-tri-1'))!.resolve(jsonRes({ ok: false, error: 'db busy' }, 500));
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(nyTaskCard('t-tri-1'), '500 restores triage task');
    assert.equal(triTaskToast.tone, 'danger');
    assert.equal(
      offlineMod.resolveInitialTaskDetail(client, scopeAlice, 't-tri-1', null)?.detail.task.version,
      3,
      'failed optimistic task patch must not advance L1 detail version',
    );
    // Retry Accept succeeds and uses expected_version 3.
    nyTaskCard('t-tri-1')!.querySelector('[data-action="accept"]')!.click();
    const triTaskRetry = pendingWrites.at(-1)!;
    assert.equal(triTaskRetry.body['expected_version'], 3);
    serverTasks = serverTasks.map((t) =>
      t.id === 't-tri-1' ? { ...t, version: 4, tags: [], waiting_on: [], attention: null, attention_reason: null } : t,
    );
    triTaskRetry.resolve(jsonRes({ ok: true, node_version: 4 }));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(Boolean(nyTaskCard('t-tri-1')), false, 'triage task stays gone after 200');

    // 5. Outbox-first (SP-1): task Defer dismisses at 0ms and parks Queued on retryable 500 (restoring on non-retryable 400);
    //    proposal Accept restores on 403 with Needs review; proposal Defer parks Queued on 500 and restores on 400.
    nyTaskCard('t-tri-2')!.querySelector('[data-action="defer"]')!.click();
    assert.equal(Boolean(nyTaskCard('t-tri-2')), false, 'deferred task leaves Needs You at 0ms');
    const deferToast = activeToasts().at(-1)!;
    assert.equal(deferToast.tone, 'info');
    await Promise.resolve();
    pendingWrites.find((w) => w.url.endsWith('/api/tasks/t-tri-2'))!.resolve(jsonRes({ ok: false, error: 'defer failed' }, 500));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(Boolean(nyTaskCard('t-tri-2')), false, 'retryable 500 keeps deferred task queued in outbox');
    assert.match(deferToast.message, /\(queued\)$/);
    const deferOp = outboxSig.peek().find((e) => e.action?.payload['id'] === 't-tri-2')!;
    assert.equal(deferOp.status, 'queued');
    assert.equal(deferOp.needsProbe, true);
    obDrain(deferOp);
    pendingWrites.at(-1)!.resolve(jsonRes({ ok: false, error: 'bad defer' }, 400));
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(nyTaskCard('t-tri-2'), 'non-retryable 400 restores deferred task');
    assert.equal(nyTaskCard('t-tri-2')!.querySelector('[data-part="outbox-badge"]')?.textContent, 'Needs review');
    outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== deferOp.clientOpId);

    propCard('prop-opt-1')!.querySelector('[data-action="accept"]')!.click();
    assert.equal(Boolean(propCard('prop-opt-1')), false, 'proposal leaves Needs You at 0ms');
    const propToast = activeToasts().at(-1)!;
    assert.equal(propToast.tone, 'info');
    await Promise.resolve();
    pendingWrites.at(-1)!.resolve(jsonRes({ ok: false, error: 'forbidden' }, 403));
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(propCard('prop-opt-1'), '403 restores proposal');
    assert.equal(propCard('prop-opt-1')!.querySelector('[data-part="outbox-badge"]')?.textContent, 'Needs review');
    assert.equal(propToast.tone, 'danger');
    outboxSig.value = outboxSig.peek().filter((e) => e.action?.payload['id'] !== 'prop-opt-1');

    propCard('prop-opt-1')!.querySelector('[data-action="defer"]')!.click();
    assert.equal(Boolean(propCard('prop-opt-1')), false, 'deferred proposal leaves Needs You at 0ms');
    const propDeferToast = activeToasts().at(-1)!;
    await Promise.resolve();
    pendingWrites.at(-1)!.resolve(jsonRes({ ok: false, error: 'boom' }, 500));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(Boolean(propCard('prop-opt-1')), false, 'retryable 500 keeps deferred proposal queued');
    assert.equal(propDeferToast.message, 'Proposal deferred (queued)');
    const propDeferOp = outboxSig.peek().find((e) => e.action?.payload['id'] === 'prop-opt-1')!;
    obDrain(propDeferOp);
    pendingWrites.at(-1)!.resolve(jsonRes({ ok: false, error: 'bad defer' }, 400));
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(propCard('prop-opt-1'), 'non-retryable 400 restores deferred proposal');
    outboxSig.value = outboxSig.peek().filter((e) => e.clientOpId !== propDeferOp.clientOpId);

    // 6. Offline: triage item stays put with warn toast (0 POSTs); proposal Accept queues via outbox with "(queued)" toast.
    syncSig.value = { ...syncSig.peek(), phase: 'offline' };
    await new Promise((r) => setTimeout(r, 15));
    const writesBeforeOffline = pendingWrites.length;
    triageCard('flywheel_binding:b')!.querySelector('[data-action="accept"]')!.click();
    assert.ok(triageCard('flywheel_binding:b'), 'offline triage does not flash away');
    assert.equal(pendingWrites.length, writesBeforeOffline);
    assert.equal(activeToasts().at(-1)?.tone, 'warn');

    propCard('prop-opt-2')!.querySelector('[data-action="accept"]')!.click();
    assert.equal(Boolean(propCard('prop-opt-2')), false, 'offline proposal hides at 0ms');
    const offPropToast = activeToasts().at(-1)!;
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(offPropToast.message, 'Proposal accepted (queued)');
    assert.equal(Boolean(propCard('prop-opt-2')), false, 'outbox overlay keeps queued proposal hidden');

    // 7. Store switch clears working toast & isolates stale in-flight triage completion; 401 dismisses working toast.
    syncSig.value = { ...syncSig.peek(), phase: 'live', lastSeq: 2 };
    await new Promise((r) => setTimeout(r, 20));
    triageCard('flywheel_binding:a')!.querySelector('[data-action="accept"]')!.click();
    const staleWrite = pendingWrites.at(-1)!;
    const staleToast = activeToasts().at(-1)!;
    assert.equal(staleToast.duration, 0);
    syncSig.value = { ...syncSig.peek(), storeId: 'secondary', lastSeq: 0 };
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(staleToast.dismissed, true, 'store switch dismisses persistent working toast');
    assert.ok(triageCard('flywheel_binding:a'), 'secondary binding starts visible');
    staleWrite.resolve(jsonRes({ ok: true }));
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(triageCard('flywheel_binding:a'), 'stale default 200 must not hide secondary binding');

    triageCard('flywheel_binding:a')!.querySelector('[data-action="accept"]')!.click();
    const authToast = activeToasts().at(-1)!;
    pendingWrites.at(-1)!.resolve(jsonRes({ ok: false, error: 'expired' }, 401));
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(authToast.dismissed, true, '401 dismisses working toast');
    assert.equal(hostEl.querySelector('.imp-tasks-shell')?.dataset['loadState'], 'error');

    board.dispose();
    ac.abort();
    toastMod.clearToasts(currentFakeDoc as unknown as Document);
    hostEl.remove();
  });

  it('S7b: canTasksPrefetch & createTasksDetailPrefetcher enforce gates, 2-way P2 idle, preemption, TTL/seq freshness & sync abort/no-leak wipes', async () => {
    const { purgeInstance } = await import('@imp/core/idb');
    const flushMicro = async () => {
      await new Promise<void>((r) => setImmediate(r));
      await new Promise<void>((r) => setImmediate(r));
    };
    const mkDetailJson = (id: string, version = 1, storeId = 'default') => ({
      ok: true, store_id: storeId, children: [], ancestors: [], origins: [], prerequisites: [],
      task: { id, title: `Task ${id}`, description: `Body ${id} v${version}`, status: 'in_progress', priority: 1, version, updated_at: 1_000, tags: [] },
      discussion_thread_id: `th-${id}`, thread_id: `th-${id}`, readiness: { ready: true, unblocks_count: 0 },
      thread: [{ id: `m-${id}`, author: 'agent:lead', body: `Msg ${id}`, thread_id: `th-${id}`, node_id: null, waiting_on: [], created_at: 1_000 }],
      timeline: [],
    });
    const mkRes = (body: unknown, status = 200, etag?: string) =>
      new Response(status === 304 ? null : JSON.stringify(body), {
        status,
        headers: { 'content-type': 'application/json', ...(etag ? { etag } : {}) },
      });
    const mkCache = (instanceId: string, principalHash = 'ph-alice') => {
      const pages = new Map<string, { payload: import('@imp/core/state').JsonValue; kind: string; scopeKey: string; stale?: boolean }>();
      let puts = 0;
      let authWipes = 0;
      const partition = { instanceId, principalHash, storeId: 'default', dbName: `imp-ui-v2:${instanceId}:${principalHash}:default` };
      const read = (k: string) => { const h = pages.get(k); return h ? { payload: h.payload as never, ...(h.stale ? { stale: true } : {}) } : null; };
      const cache: import('../tasks_offline.js').TasksOfflineCacheLike = {
        partition,
        peekPage: (k, o) => ((o?.instanceId && o.instanceId !== partition.instanceId) || (o?.principalHash && o.principalHash !== partition.principalHash) || (o?.storeId && o.storeId !== partition.storeId)) ? null : read(k),
        getPage: async (k) => read(k),
        putPage: async (i) => { puts += 1; pages.set(i.key, { payload: i.payload, kind: i.kind, scopeKey: i.scopeKey, ...(i.stale ? { stale: true } : {}) }); return true; },
        deletePage: async (k) => { pages.delete(k); },
        handleAuthRequired: async () => { authWipes += 1; pages.clear(); },
      };
      return { cache, pages, partition, get puts() { return puts; }, get authWipes() { return authWipes; } };
    };
    const mkConn = (init: Record<string, unknown> = { saveData: false, effectiveType: '4g' }) => {
      const fns = new Set<() => void>();
      return {
        ...init,
        addEventListener(type: string, fn: () => void, opts?: { signal?: AbortSignal }) {
          if (type !== 'change') return;
          fns.add(fn);
          opts?.signal?.addEventListener('abort', () => fns.delete(fn), { once: true });
        },
        removeEventListener(_type: string, fn: () => void) { fns.delete(fn); },
        emit() { for (const fn of [...fns]) fn(); },
      } as import('../tasks_offline.js').TasksNetworkConnectionLike & { saveData?: boolean; effectiveType?: string; emit: () => void };
    };
    const mkDocWin = () => {
      const doc = new FakeDocument();
      const winFns = new Map<string, Set<() => void>>();
      const win = {
        innerWidth: 1440,
        addEventListener(type: string, fn: () => void, opts?: { signal?: AbortSignal }) {
          let s = winFns.get(type);
          if (!s) { s = new Set(); winFns.set(type, s); }
          s.add(fn);
          opts?.signal?.addEventListener('abort', () => s!.delete(fn), { once: true });
        },
        removeEventListener(type: string, fn: () => void) { winFns.get(type)?.delete(fn); },
        emit(type: string) { for (const fn of [...(winFns.get(type) ?? [])]) fn(); },
      };
      doc.defaultView = win;
      return { doc, win };
    };

    // 1) M2.2: legacy S7b canTasksPrefetch/ad-hoc pool removed; shared @imp/core/prefetch governs gates & budget.
    assert.equal('canTasksPrefetch' in tasksMod, false);
    const { createPrefetchScheduler } = await import('@imp/core/prefetch.js');
    const prevNavDesc = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    const conn = mkConn();
    const nav = { onLine: true, connection: conn };
    Object.defineProperty(globalThis, 'navigator', { value: nav, configurable: true });

    // 2) @imp/core/prefetch-governed detail + linked-thread prefetch, offline_cache persistence, preemption, TTL/seq/304.
    interface ReqRec { url: string; priority?: string; inm: string | null; signal?: AbortSignal; aborted: boolean; resolve: (r: Response) => void }
    const mkMockClient = () => {
      const reqs: ReqRec[] = [];
      const threadReqs: string[] = [];
      let cur = 0;
      let maxInFlight = 0;
      const client = {
        fetch(url: string, init?: RequestInit) {
          if (url.startsWith('/api/feed?')) {
            threadReqs.push(url);
            return Promise.resolve(mkRes({ ok: true, items: [] }));
          }
          cur += 1;
          if (cur > maxInFlight) maxInFlight = cur;
          let done = false;
          const finish = () => { if (!done) { done = true; cur -= 1; } };
          return new Promise<Response>((res) => {
            const rec: ReqRec = {
              url,
              ...(init?.priority ? { priority: init.priority } : {}),
              inm: new Headers(init?.headers).get('if-none-match'),
              ...(init?.signal ? { signal: init.signal } : {}),
              aborted: Boolean(init?.signal?.aborted),
              resolve: (r) => { finish(); res(r); },
            };
            init?.signal?.addEventListener('abort', () => { rec.aborted = true; finish(); }, { once: true });
            reqs.push(rec);
          });
        },
      };
      return { client, reqs, threadReqs, get maxInFlight() { return maxInFlight; } };
    };

    const mock = mkMockClient();
    const oc = mkCache('inst-s7b-1');
    const { doc } = mkDocWin();
    const pane = doc.createElement('div');
    doc.body.appendChild(pane);
    const sync = reactive.signal<import('../tasks_offline.js').TasksSyncSnapshot>({ storeId: 'default', phase: 'live', storeEpoch: 1, authRequired: false });
    const rowMeta = new Map<string, { readonly version: number }>();
    let clock = 100_000;
    let activeId = 't-open';
    let disabled = false;
    const ac = new AbortController();
    const hostAc = new AbortController();
    const scopeA = tasksMod.resolveTasksCacheScope({ client: mock.client, cache: oc.cache, storeId: 'default', viewer: 'alice' });
    const relLease = tasksMod.acquireTasksCacheLease(mock.client, 'board', { scope: scopeA });
    const pf = tasksMod.createTasksDetailPrefetcher({
      client: mock.client,
      signal: ac.signal,
      hostSignal: hostAc.signal,
      doc: doc as unknown as Document,
      el: pane as unknown as HTMLElement,
      sync,
      getCache: () => oc.cache,
      getScope: (cache, storeId) => tasksMod.resolveTasksCacheScope({ client: mock.client, cache, ...(storeId ? { storeId } : {}), viewer: 'alice' }),
      getActiveTaskId: () => activeId,
      isDisabled: () => disabled,
      getRowMeta: (id) => rowMeta.get(id) ?? null,
      freshMs: 1_000,
      now: () => clock,
    });
    const sibAc = new AbortController();
    const h2Sched = createPrefetchScheduler({ client: mock.client, http2Loopback: true, now: () => clock, minFreshMs: 1_000 });
    try {
    // Gate suppression issues 0 GETs across dwell/prefetchNow (M2.1 gates offline/saveData/slow-2g/2g).
    for (const [apply, restore] of [
      [() => { nav.onLine = false; }, () => { nav.onLine = true; }],
      [() => { conn.saveData = true; }, () => { conn.saveData = false; }],
      [() => { conn.effectiveType = 'slow-2g'; }, () => { conn.effectiveType = '4g'; }],
      [() => { conn.effectiveType = '2g'; }, () => { conn.effectiveType = '4g'; }],
      [() => { doc.hidden = true; }, () => { doc.hidden = false; }],
      [() => { pane.dataset['paneHidden'] = 'true'; }, () => { delete pane.dataset['paneHidden']; }],
      [() => { pane.dataset['paneInactive'] = 'true'; }, () => { delete pane.dataset['paneInactive']; }],
      [() => { disabled = true; }, () => { disabled = false; }],
      [() => { sync.value = { ...sync.peek(), phase: 'hydrating' }; }, () => { sync.value = { ...sync.peek(), phase: 'live' }; }],
      [() => { sync.value = { ...sync.peek(), phase: 'reconnecting' }; }, () => { sync.value = { ...sync.peek(), phase: 'live' }; }],
      [() => { sync.value = { ...sync.peek(), phase: 'offline' }; }, () => { sync.value = { ...sync.peek(), phase: 'live' }; }],
      [() => { sync.value = { ...sync.peek(), phase: 'paused_auth' }; }, () => { sync.value = { ...sync.peek(), phase: 'live' }; }],
    ] as const) {
      apply();
      pf.dwell('t-1');
      assert.equal(pf.prefetchNow('t-1'), false);
      assert.equal(pf.scheduler.stats().inFlight, 0);
      assert.equal(pf.scheduler.stats().queued, 0);
      restore();
    }
    assert.equal(mock.reqs.length, 0, 'all blocked gates issue 0 GETs');
    assert.equal(pf.prefetchNow('t-open'), false, 'active open task skipped');

    // Warm t-1 and t-2 at priority: 'low' (HTTP/1.1 cap = 1) and persist to offline_cache.
    assert.equal(pf.prefetchNow('t-1'), true);
    assert.equal(mock.reqs.length, 1);
    assert.equal(mock.reqs[0]!.url, '/api/tasks/t-1');
    assert.equal(mock.reqs[0]!.priority, 'low');
    mock.reqs[0]!.resolve(mkRes(mkDetailJson('t-1'), 200, 'W/"u1:10:alice:0001"'));
    await flushMicro();
    assert.equal(pf.prefetchNow('t-2'), true);
    assert.equal(mock.reqs[1]!.url, '/api/tasks/t-2');
    assert.equal(mock.reqs[1]!.priority, 'low');
    mock.reqs[1]!.resolve(mkRes(mkDetailJson('t-2'), 200, 'W/"u1:12:alice:0002"')); // serverSeq ahead of syncSeq 10
    await flushMicro();
    assert.equal(mock.maxInFlight, 1, 'HTTP/1.1 shared scheduler caps concurrency at 1');
    assert.equal(oc.pages.get('tasks:detail:t-1')?.kind, 'tasks');
    assert.equal(oc.pages.get('tasks:detail:t-1')?.scopeKey, 'tasks:detail');
    assert.equal(oc.puts, 2);
    assert.equal(pf.prefetchNow('t-1'), false, 'fresh L1 entry skipped');
    assert.deepEqual(mock.threadReqs, [
      '/api/feed?thread_root_id=th-t-1&limit=30',
      '/api/feed?thread_root_id=th-t-2&limit=30',
    ], 'linked thread (<= 30 replies) warmed via lookahead after task detail');

    // consumePrefetch returns freshPrefetch once at matching seq; serverSeq=12 covers <=12 and rejects >12.
    assert.equal(tasksMod.resolveInitialTaskDetail(mock.client, scopeA, 't-1', oc.cache, 'default', { curSeq: 11, nowMs: clock, freshMs: 1_000 })?.freshPrefetch, undefined);
    assert.equal(tasksMod.resolveInitialTaskDetail(mock.client, scopeA, 't-2', oc.cache, 'default', { curSeq: 13, nowMs: clock, freshMs: 1_000 })?.freshPrefetch, undefined);
    assert.equal(tasksMod.resolveInitialTaskDetail(mock.client, scopeA, 't-2', oc.cache, 'default', { curSeq: 12, nowMs: clock, freshMs: 1_000 })?.freshPrefetch, true);
    assert.equal(tasksMod.resolveInitialTaskDetail(mock.client, scopeA, 't-1', oc.cache, 'default', { curSeq: 10, nowMs: clock, freshMs: 1_000, consumePrefetch: true })?.freshPrefetch, true);
    assert.equal(tasksMod.resolveInitialTaskDetail(mock.client, scopeA, 't-1', oc.cache, 'default', { curSeq: 10, nowMs: clock, freshMs: 1_000, consumePrefetch: true })?.freshPrefetch, undefined);
    pf.consume('t-1');
    pf.consume('t-2');
    assert.equal(pf.prefetchNow('t-1'), false, 'consumed L1 entry stays fresh against duplicate prefetch');

    // TTL expiry revalidates with If-None-Match; 304 avoids duplicate offline_cache putPage.
    clock += 1_001;
    assert.equal(pf.prefetchNow('t-1'), true);
    assert.equal(mock.reqs[2]!.inm, 'W/"u1:10:alice:0001"');
    mock.reqs[2]!.resolve(mkRes(null, 304, 'W/"u1:10:alice:0001"'));
    await flushMicro();
    assert.equal(oc.puts, 2, '304 on already-persisted detail skips redundant putPage');
    // Scoped row version advance + fresh window revalidates with If-None-Match (t-1 v1 -> v2).
    rowMeta.set('t-1', { version: 2 });
    clock += 1_001;
    assert.equal(pf.prefetchNow('t-1'), true);
    assert.equal(mock.reqs[3]!.inm, 'W/"u1:10:alice:0001"');
    mock.reqs[3]!.resolve(mkRes(null, 304, 'W/"u1:11:alice:0001"'));
    await flushMicro();
    rowMeta.delete('t-1');
    // Mutation generation invalidates freshness + drops ETag.
    tasksMod.invalidateTasksClientEtags(mock.client);
    clock += 1_001;
    assert.equal(pf.prefetchNow('t-1'), true);
    assert.equal(mock.reqs[4]!.inm, null, 'invalidated ETag not resurrected from offline_cache');
    mock.reqs[4]!.resolve(mkRes(mkDetailJson('t-1', 2), 200, 'W/"u1:11:alice:0009"'));
    await flushMicro();

    // 0ms prefetchNow preempts in-flight hover work; yieldToNavigation consumes & keeps keepKey.
    pf.dwell('t-bg', 'pointer');
    await new Promise((r) => setTimeout(r, 100));
    const bgReq = mock.reqs.at(-1)!;
    assert.equal(bgReq.url, '/api/tasks/t-bg');
    assert.equal(pf.prefetchNow('t-urgent'), true);
    const urgentReq = mock.reqs.at(-1)!;
    assert.equal(urgentReq.url, '/api/tasks/t-urgent');
    assert.equal(bgReq.aborted, true, 'hover slot preempted for 0ms pointerdown');
    pf.yieldToNavigation({ keepKey: 't-urgent' });
    assert.equal(urgentReq.aborted, false, 'keepKey stays alive across navigation');
    assert.ok(pf.scheduler.stats().hits >= 1, 'yieldToNavigation records consume() hit');
    urgentReq.resolve(mkRes(mkDetailJson('t-urgent'), 200, 'W/"u1:11:alice:000a"'));
    await flushMicro();
    pf.cancelAll();

    // 3) Transition aborts + late-response no-leak checks (connection, visibility, sync, store, principal, 401, BC, plugin disable, unmount).
    const assertAbortNoLeak = async (id: string, trigger: () => void | Promise<void>, restore?: () => void | Promise<void>) => {
      const putsBefore = oc.puts;
      assert.equal(pf.prefetchNow(id), true, `expected ${id} prefetch to start`);
      const rec = mock.reqs.at(-1)!;
      assert.equal(rec.url, `/api/tasks/${id}`);
      assert.equal(rec.aborted, false);
      await trigger();
      assert.equal(rec.aborted, true, `${id} must abort on transition`);
      assert.equal(pf.scheduler.stats().inFlight, 0);
      assert.equal(pf.scheduler.stats().queued, 0);
      rec.resolve(mkRes(mkDetailJson(id, 9), 200, 'W/"u1:11:alice:9999"'));
      await flushMicro();
      assert.equal(tasksMod.getTasksDetailLruKeys(mock.client).includes(id), false, `${id} late response must not leak to L1`);
      assert.equal(oc.puts, putsBefore, `${id} late response must not leak to offline_cache`);
      if (restore) await restore();
    };

    await assertAbortNoLeak('t-ab-sd', () => { conn.saveData = true; conn.emit(); }, () => { conn.saveData = false; });
    await assertAbortNoLeak('t-ab-2g', () => { conn.effectiveType = '2g'; conn.emit(); }, () => { conn.effectiveType = '4g'; });
    await assertAbortNoLeak('t-ab-vis', () => { doc.hidden = true; doc.dispatchEvent(new FakeEvent('visibilitychange')); }, () => { doc.hidden = false; });
    await assertAbortNoLeak('t-ab-sync-off', () => { sync.value = { storeId: 'default', phase: 'offline', lastSeq: 11, authRequired: false }; }, () => { sync.value = { storeId: 'default', phase: 'live', lastSeq: 11, authRequired: false }; });
    await assertAbortNoLeak('t-ab-store', () => { sync.value = { storeId: 'sec', phase: 'live', lastSeq: 1, authRequired: false }; }, () => { sync.value = { storeId: 'default', phase: 'live', lastSeq: 11, authRequired: false }; });
    await assertAbortNoLeak('t-ab-prin', () => {
      tasksMod.syncTasksCacheScope(mock.client, tasksMod.resolveTasksCacheScope({ client: mock.client, scope: { instanceId: 'inst-s7b-1', principalHash: 'ph-bob', storeId: 'default' }, viewer: 'bob' }));
    }, () => { pf.syncScope(); });
    await assertAbortNoLeak('t-ab-inst', () => {
      tasksMod.syncTasksCacheScope(mock.client, tasksMod.resolveTasksCacheScope({ client: mock.client, scope: { instanceId: 'inst-s7b-other', principalHash: 'ph-alice', storeId: 'default' }, viewer: 'alice' }));
    }, () => { pf.syncScope(); });
    await assertAbortNoLeak('t-ab-auth-sync', () => {
      sync.value = { storeId: 'default', phase: 'live', lastSeq: 11, authRequired: true };
    }, () => {
      sync.value = { storeId: 'default', phase: 'live', lastSeq: 11, authRequired: false };
    });
    assert.ok(oc.authWipes >= 1, 'authRequired wiped host offlineCache');

    // HTTP 401 on one prefetch cancels queued/sibling prefetch, wipes L1 + offlineCache, blocks until foreground 200.
    const wipesBefore401 = oc.authWipes;
    const putsBefore401 = oc.puts;
    assert.equal(pf.prefetchNow('t-401-a'), true);
    assert.equal(pf.prefetchNow('t-401-b'), true);
    const r401a = mock.reqs.at(-1)!;
    assert.equal(r401a.url, '/api/tasks/t-401-a');
    r401a.resolve(mkRes({ error: 'expired' }, 401));
    await flushMicro();
    assert.equal(mock.reqs.some((r) => r.url === '/api/tasks/t-401-b'), false, '401 purges queued sibling prefetch');
    assert.equal(oc.authWipes, wipesBefore401 + 1);
    assert.equal(pf.prefetchNow('t-after-401'), false, '401 blocks subsequent prefetches');
    assert.deepEqual(tasksMod.getTasksDetailLruKeys(mock.client), []);
    assert.equal(oc.puts, putsBefore401);
    // Foreground 200 clears auth block after re-auth (including owned scheduler auth state).
    const fgP = tasksMod.singleFlightTasksGet(mock.client, '/api/tasks/summary', { scope: scopeA });
    mock.reqs.at(-1)!.resolve(mkRes({ ok: true }));
    await fgP;
    assert.equal(pf.canPrefetch(), true);

    // purgeInstance + BroadcastChannel (imp-ui-v2:purge & imp-ui-v2:cache-purge) abort matching instance only.
    const sibClient = mkMockClient();
    const sibScope = tasksMod.resolveTasksCacheScope({ client: sibClient.client, scope: { instanceId: 'inst-s7b-sib', principalHash: 'ph-alice', storeId: 'default' }, viewer: 'alice' });
    const sibSched = createPrefetchScheduler({ client: sibClient.client, http2Loopback: true, now: () => clock });
    const sibPf = tasksMod.createTasksDetailPrefetcher({
      client: sibClient.client, signal: sibAc.signal, doc: doc as unknown as Document,
      getScope: () => sibScope, prefetch: sibSched,
    });
    const pfH2Ac = new AbortController();
    const pfH2 = tasksMod.createTasksDetailPrefetcher({
      client: mock.client, signal: pfH2Ac.signal, doc: doc as unknown as Document,
      getCache: () => oc.cache, getScope: () => scopeA, prefetch: h2Sched,
    });
    assert.equal(sibPf.prefetchNow('t-sib'), true);
    const sibReq = sibClient.reqs[0]!;

    assert.equal(pfH2.prefetchNow('t-ab-purge'), true);
    const purgeReq = mock.reqs.at(-1)!;
    void purgeInstance('inst-s7b-1', { indexedDB: null, localStorage: null, sessionStorage: null });
    assert.equal(purgeReq.aborted, true, 'matching purgeInstance aborts in-flight prefetch');
    assert.equal(sibReq.aborted, false, 'sibling instance untouched by purgeInstance');

    for (const [id, chan, msg] of [
      ['t-ab-bc-purge', 'imp-ui-v2:purge', { instanceId: 'inst-s7b-1' }],
      ['t-ab-bc-cache', 'imp-ui-v2:cache-purge', { dbName: oc.partition.dbName, instanceId: 'inst-s7b-1' }],
    ] as const) {
      assert.equal(pfH2.prefetchNow(id), true);
      const bcReq = mock.reqs.at(-1)!;
      const bc = new BroadcastChannel(chan);
      bc.postMessage(msg);
      bc.close();
      const dl = Date.now() + 1_000;
      while (!bcReq.aborted && Date.now() < dl) await new Promise((r) => setTimeout(r, 5));
      assert.equal(bcReq.aborted, true, `${id} aborted by ${chan}`);
      assert.equal(sibReq.aborted, false, `sibling instance untouched by ${chan}`);
    }
    pfH2Ac.abort();
    sibAc.abort();
    sibSched.dispose();
    assert.equal(sibReq.aborted, true, 'AbortSignal unmount aborts in-flight prefetch');

    // Plugin disable (hostSignal) synchronously aborts (and proves owned scheduler recovered from 401).
    await assertAbortNoLeak('t-ab-disable', () => { hostAc.abort(); });
    assert.equal(pf.prefetchNow('t-post-disable'), false);
    } finally {
      h2Sched.dispose();
      sibAc.abort();
      activeId = '';
      ac.abort();
      relLease();
      if (prevNavDesc) Object.defineProperty(globalThis, 'navigator', prevNavDesc);
      else delete (globalThis as Record<string, unknown>)['navigator'];
    }
  });

  it('S7b: mounted board & detail handle 10+ row virtualized sweep, 80ms dwell, action exclusion, 0ms pointerdown coalescing & P2 idle needs_you', async (t) => {
    const flushMicro = async () => {
      await new Promise<void>((r) => setImmediate(r));
      await new Promise<void>((r) => setImmediate(r));
    };
    const baseNow = 1_700_000_000_000;
    t.mock.timers.enable({ apis: ['setTimeout', 'Date'], now: baseNow });
    const toastMod = await import('@imp/components/toast');
    toastMod.clearToasts(currentFakeDoc as unknown as Document);
    const prevView = currentFakeDoc.defaultView;
    const winFns = new Map<string, Set<() => void>>();
    const conn = { saveData: false, effectiveType: '4g', addEventListener() {}, removeEventListener() {} };
    const nav = { onLine: true, connection: conn };
    currentFakeDoc.defaultView = {
      innerWidth: 1440,
      navigator: nav,
      addEventListener(type, fn, opts) {
        let s = winFns.get(type);
        if (!s) { s = new Set(); winFns.set(type, s); }
        s.add(fn);
        opts?.signal?.addEventListener('abort', () => s!.delete(fn), { once: true });
      },
      removeEventListener(type, fn) { winFns.get(type)?.delete(fn); },
    };

    const mkRow = (id: string, i: number, extra: Record<string, unknown> = {}) => ({
      id, title: `Row ${id}`, summary: `Sum ${id}`, status: 'in_progress', priority: 1,
      owner: 'agent:w1', channel: 'main', version: 2, updated_at: baseNow - i * 1_000, tags: ['ui'], ...extra,
    });
    const mkDetail = (id: string, extra: Record<string, unknown> = {}) => ({
      ok: true, store_id: 'default', children: [], ancestors: [], origins: [], prerequisites: [],
      task: mkRow(id, 1, { description: `Full body for ${id}`, ...extra }),
      discussion_thread_id: `th-${id}`, thread_id: `th-${id}`, readiness: { ready: true, unblocks_count: 0 },
      thread: [{ id: `m-${id}`, author: 'agent:lead', body: `Thread note ${id}`, thread_id: `th-${id}`, node_id: null, waiting_on: [], created_at: baseNow - 500 }],
      timeline: [],
    });
    const jsonRes = (body: unknown, etag?: string) =>
      new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json', ...(etag ? { etag } : {}) } });

    // 1) Virtualized 45-row board (> 30 threshold): fast pointer & j/k sweeps, touch ignore, 80ms hover/j dwell, 0ms pointerdown coalescing.
    const rows = Array.from({ length: 45 }, (_, i) => mkRow(`t-${i + 1}`, i + 1, i === 0 ? { title: 'Ping @agent:lead on row 1' } : {}));
    const baseCache = makeS4bCache('inst-s7b-board');
    let holdGetPage: (() => void) | null = null;
    let slowGetPageFor = '';
    const cache: import('../tasks_offline.js').TasksOfflineCacheLike = {
      ...baseCache,
      getPage: async (k) => {
        if (slowGetPageFor && k.endsWith(slowGetPageFor)) {
          await new Promise<void>((r) => { holdGetPage = r; });
        }
        return baseCache.getPage(k);
      },
    };
    const detReqs: Array<{ id: string; priority?: string; aborted: boolean; resolve: (r: Response) => void }> = [];
    const client = {
      fetch(url: string, init?: RequestInit) {
        const m = /^\/api\/tasks\/([^?]+)/.exec(url);
        if (m?.[1] && m[1] !== 'summary') {
          const id = decodeURIComponent(m[1]);
          return new Promise<Response>((resolve) => {
            const rec = { id, ...(init?.priority ? { priority: init.priority } : {}), aborted: false, resolve };
            init?.signal?.addEventListener('abort', () => { rec.aborted = true; }, { once: true });
            detReqs.push(rec);
          });
        }
        if (url.includes('/summary')) return Promise.resolve(jsonRes({ ok: true, count: 45, default_tab: 'global', preset: 'in_progress' }));
        return Promise.resolve(jsonRes({ ok: true, store_id: 'default', tasks: rows, total: rows.length, proposals: [], triage_items: [], inbox_items: [] }));
      },
    };

    const wb = currentFakeDoc.createElement('div');
    wb.dataset['widget'] = 'workbench.shell';
    const bSlot = currentFakeDoc.createElement('div');
    bSlot.dataset['widgetSlot'] = 'tasks.board';
    const dSlot = currentFakeDoc.createElement('div');
    dSlot.dataset['widgetSlot'] = 'tasks.detail';
    wb.append(bSlot, dSlot);
    currentFakeDoc.body.appendChild(wb);
    const sync = reactive.signal<import('../tasks_offline.js').TasksSyncSnapshot>({ storeId: 'default', phase: 'live', lastSeq: 5, authRequired: false });
    const bCtx = makeCtx({ view: 'tasks', tab: 'global', selfId: 'alice' });
    const dCtx = makeCtx({ view: 'tasks', tab: 'global', selfId: 'alice' });
    const navigate = (next: Readonly<Record<string, unknown>>) => {
      const merged = { ...bCtx.paramsSig.peek(), ...next };
      bCtx.paramsSig.value = merged;
      dCtx.paramsSig.value = merged;
    };
    const pluginAc = new AbortController();
    const board = tasksMod.mountTasksBoard(bSlot as unknown as HTMLElement, bCtx.ctx, {
      client, signal: pluginAc.signal, state: { sync } as never, offlineCache: cache, navigate,
      ...makeKeyHost(bCtx.ac.signal),
    });
    const detail = tasksMod.mountTasksDetail(dSlot as unknown as HTMLElement, dCtx.ctx, {
      client, signal: pluginAc.signal, state: { sync } as never, offlineCache: cache, navigate,
    });

    try {
      await flushMicro();
      const scrollEl = bSlot.querySelector('.imp-tasks-scroll')!;
      const contentEl = bSlot.querySelector('.imp-tasks-content')!;
      const detShell = dSlot.querySelector('.imp-tasks-detail')!;
      assert.equal(scrollEl.dataset['hasVirtual'], 'true', '45 rows activate S6b virtualization');

      // Pointer sweep across 12 virtualized rows with 40ms (< 80ms) dwell each -> 0 GETs.
      const mounted = contentEl.querySelectorAll('.imp-tasks-card');
      assert.ok(mounted.length >= 10, `expected >= 10 mounted rows, got ${mounted.length}`);
      for (let i = 0; i < 12; i += 1) {
        const card = mounted[i % mounted.length]!;
        const next = mounted[(i + 1) % mounted.length]!;
        card.dispatchEvent(new FakeEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
        t.mock.timers.tick(40);
        card.dispatchEvent(new FakeEvent('pointerout', { bubbles: true, relatedTarget: i === 11 ? null : next }));
      }
      contentEl.dispatchEvent(new FakeEvent('pointerleave', { bubbles: false }));
      t.mock.timers.tick(200);
      assert.equal(detReqs.length, 0, '12-row < 80ms pointer sweep fires 0 GETs');

      // Touch pointerover ignored; inline <a> inside title button ignored; secondary/modifier pointerdown ignored.
      const row1 = contentEl.querySelector('[data-task-id="t-1"]')!;
      row1.dispatchEvent(new FakeEvent('pointerover', { bubbles: true, pointerType: 'touch' }));
      t.mock.timers.tick(150);
      const titleLink = row1.querySelector('.imp-tasks-card-title-btn')!.querySelector('a')!;
      assert.ok(titleLink, 'expected inline @mention anchor in row 1 title');
      titleLink.dispatchEvent(new FakeEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
      t.mock.timers.tick(150);
      titleLink.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0 }));
      row1.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 2 }));
      row1.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0, isPrimary: false }));
      row1.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0, metaKey: true }));
      assert.equal(detReqs.length, 0, 'touch hover, inline link & non-primary pointerdown fire 0 GETs');

      // Fast j sweep across 35 virtualized rows (past index 30) at 40ms each -> 0 GETs; then focusout cancels last.
      for (let i = 0; i < 35; i += 1) {
        currentFakeDoc.dispatchEvent(new FakeEvent('keydown', { key: 'j', code: 'KeyJ', bubbles: true, cancelable: true }));
        t.mock.timers.tick(40);
      }
      assert.equal(detReqs.length, 0, '35-row < 80ms j sweep fires 0 GETs');
      const curRow = currentFakeDoc.activeElement!;
      assert.ok(curRow.dataset['taskId'], 'cursor landed on virtualized task row');
      curRow.dispatchEvent(new FakeEvent('focusout', { bubbles: true }));
      t.mock.timers.tick(200);
      assert.equal(detReqs.length, 0, 'focusout before 80ms cancels j dwell');

      // >= 80ms hover dwell (79ms = 0, 80ms = 1) -> frame-0 open with 0 skeleton & 0 duplicate GET.
      const hoverCard = contentEl.querySelectorAll('.imp-tasks-card')[0]!;
      const hoverId = hoverCard.dataset['taskId']!;
      hoverCard.dispatchEvent(new FakeEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
      t.mock.timers.tick(79);
      assert.equal(detReqs.length, 0, '79ms hover stays quiet');
      t.mock.timers.tick(1);
      assert.equal(detReqs.length, 1, '80ms hover triggers 1 GET');
      assert.equal(detReqs[0]!.id, hoverId);
      assert.equal(detReqs[0]!.priority, 'low');
      detReqs[0]!.resolve(jsonRes(mkDetail(hoverId), 'W/"u1:5:alice:0001"'));
      await flushMicro();
      hoverCard.click();
      assert.equal(detShell.dataset['loadState'], 'content');
      assert.equal(detShell.dataset['seeded'], undefined);
      assert.ok(detShell.textContent.includes(`Full body for ${hoverId}`));
      assert.ok(detShell.textContent.includes(`Thread note ${hoverId}`));
      assert.equal(detShell.querySelector('imp-skeleton'), null);
      await flushMicro();
      assert.equal(detReqs.filter((r) => r.id === hoverId).length, 1, '0 duplicate GET on prefetched click');
      t.mock.timers.tick(250); // clear nav yield window

      // >= 120ms j/k keyboard dwell (via @imp/core/prefetch) -> 1 GET -> Enter opens on frame 0 with 0 duplicate GET.
      currentFakeDoc.dispatchEvent(new FakeEvent('keydown', { key: 'j', code: 'KeyJ', bubbles: true, cancelable: true }));
      const jkId = currentFakeDoc.activeElement!.dataset['taskId']!;
      assert.notEqual(jkId, hoverId);
      t.mock.timers.tick(119);
      assert.equal(detReqs.filter((r) => r.id === jkId).length, 0);
      t.mock.timers.tick(1);
      assert.equal(detReqs.filter((r) => r.id === jkId).length, 1);
      detReqs.at(-1)!.resolve(jsonRes(mkDetail(jkId), 'W/"u1:5:alice:0002"'));
      await flushMicro();
      currentFakeDoc.dispatchEvent(new FakeEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true, cancelable: true }));
      assert.equal(detShell.dataset['loadState'], 'content');
      assert.equal(detShell.dataset['seeded'], undefined);
      assert.ok(detShell.textContent.includes(`Full body for ${jkId}`));
      assert.equal(detShell.querySelector('imp-skeleton'), null);
      await flushMicro();
      assert.equal(detReqs.filter((r) => r.id === jkId).length, 1, '0 duplicate GET on prefetched Enter');

      // 0ms primary pointerdown on title button + immediate click joins exact same GET even while IDB getPage is slow.
      const pdCard = contentEl.querySelectorAll('.imp-tasks-card').find((c) => c.dataset['taskId'] !== hoverId && c.dataset['taskId'] !== jkId)!;
      const pdId = pdCard.dataset['taskId']!;
      const pdTitle = pdCard.querySelector('.imp-tasks-card-title-btn')!;
      slowGetPageFor = pdId;
      pdTitle.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'touch', isPrimary: true }));
      assert.equal(detReqs.filter((r) => r.id === pdId).length, 1, '0ms primary touch pointerdown warms immediately');
      const pdReq = detReqs.at(-1)!;
      assert.equal(pdReq.priority, 'low');
      pdTitle.click();
      await flushMicro();
      assert.equal(detReqs.filter((r) => r.id === pdId).length, 1, 'click joins in-flight pointerdown GET');
      assert.equal(pdReq.aborted, false, '0 abort-and-refetch on click-through');
      pdReq.resolve(jsonRes(mkDetail(pdId), 'W/"u1:5:alice:0003"'));
      await flushMicro();
      assert.ok(detShell.textContent.includes(`Full body for ${pdId}`), 'detail renders without waiting on slow IDB');
      assert.equal(detReqs.filter((r) => r.id === pdId).length, 1);
      (holdGetPage as (() => void) | null)?.();
      slowGetPageFor = '';

      // Plugin disable (host.signal) synchronously aborts in-flight board prefetch.
      const disCard = contentEl.querySelectorAll('.imp-tasks-card').find((c) => ![hoverId, jkId, pdId].includes(c.dataset['taskId']!))!;
      disCard.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0 }));
      const disReq = detReqs.at(-1)!;
      assert.equal(disReq.id, disCard.dataset['taskId']);
      pluginAc.abort();
      assert.equal(disReq.aborted, true, 'plugin disable aborts in-flight board prefetch synchronously');

      // AbortSignal unmount cleans up all delegated intent & scroll listeners.
      bCtx.ac.abort();
      dCtx.ac.abort();
      for (const ev of ['pointerover', 'pointerout', 'pointerleave', 'pointerdown', 'focusin', 'focusout']) {
        assert.equal(contentEl.listeners.get(ev)?.length ?? 0, 0, `${ev} listener removed on unmount`);
      }
      assert.equal(scrollEl.listeners.get('scroll')?.length ?? 0, 0);

      // 2) Needs You board: action-button exclusion + 0ms optimistic dismiss, scroll/keydown idle defer, top-5 P2 idle (<=2), view-hide abort.
      const nyTasks = Array.from({ length: 7 }, (_, i) => mkRow(`ny-${i + 1}`, i + 1, {
        status: 'todo',
        attention_reason: 'triage',
        attention: { reason: 'triage', ask: `Triage ${i + 1}`, unblocks_count: 10 - i, since_ms: baseNow - (10 - i) * 1_000, inline_actions: ['accept', 'defer'] },
      }));
      const nyReqs: Array<{ id: string; priority?: string; aborted: boolean; resolve: (r: Response) => void }> = [];
      let nyCur = 0;
      let nyMax = 0;
      const nyWrites: Array<{ url: string; resolve: (r: Response) => void }> = [];
      const nyClient = {
        fetch(url: string, init?: RequestInit) {
          const method = (init?.method ?? 'GET').toUpperCase();
          if (method !== 'GET') return new Promise<Response>((resolve) => nyWrites.push({ url, resolve }));
          const m = /^\/api\/tasks\/([^?]+)/.exec(url);
          if (m?.[1] && m[1] !== 'summary') {
            nyCur += 1;
            if (nyCur > nyMax) nyMax = nyCur;
            let done = false;
            const end = () => { if (!done) { done = true; nyCur -= 1; } };
            return new Promise<Response>((res) => {
              const rec = { id: decodeURIComponent(m[1]!), ...(init?.priority ? { priority: init.priority } : {}), aborted: false, resolve: (r: Response) => { end(); res(r); } };
              init?.signal?.addEventListener('abort', () => { rec.aborted = true; end(); }, { once: true });
              nyReqs.push(rec);
            });
          }
          if (url.includes('/summary')) return Promise.resolve(jsonRes({ ok: true, count: 7, default_tab: 'global', preset: 'needs_you' }));
          return Promise.resolve(jsonRes({
            ok: true, store_id: 'default', tasks: nyTasks, total: 7, proposals: [], inbox_items: [],
            triage_items: [{ id: 'tr-s7b', kind: 'feedback', source: 'user', trusted: true, priority: 1, title: 'Triage item', ask: 'Accept?', areas: ['ui'], updated_at: baseNow, expected_revision: 'r1', action_path: '/api/flywheel/triage/tr-s7b' }],
          }));
        },
      };
      const nyHost = currentFakeDoc.createElement('div');
      currentFakeDoc.body.appendChild(nyHost);
      const nySync = reactive.signal<import('../tasks_offline.js').TasksSyncSnapshot>({ storeId: 'default', phase: 'live', lastSeq: 1, authRequired: false });
      const nyCtx = makeCtx({ view: 'tasks', tab: 'global', selfId: 'alice' });
      const nyBoard = tasksMod.mountTasksBoard(nyHost as unknown as HTMLElement, nyCtx.ctx, {
        client: nyClient, state: { sync: nySync } as never, offlineCache: null,
      });
      await flushMicro();
      const nyScroll = nyHost.querySelector('.imp-tasks-scroll')!;
      const nyCard1 = nyHost.querySelector('[data-task-id="ny-1"]')!;
      const menuEl = currentFakeDoc.createElement('div');
      menuEl.setAttribute('role', 'menu');
      nyCard1.appendChild(menuEl);
      const acceptBtn = nyCard1.querySelector('[data-action="accept"]')!;
      const deferBtn = nyCard1.querySelector('[data-action="defer"]')!;
      const trAccept = nyHost.querySelector('[data-triage-id="tr-s7b"]')!.querySelector('[data-action="accept"]')!;
      // Hover (100ms) & pointerdown on Accept/Defer/menu/triage buttons (keeping idle deferred via scroll) -> 0 GETs.
      for (const ctrl of [acceptBtn, deferBtn, menuEl, trAccept]) {
        nyScroll.dispatchEvent(new FakeEvent('scroll'));
        ctrl.dispatchEvent(new FakeEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
        t.mock.timers.tick(100);
        ctrl.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0 }));
      }
      assert.equal(nyReqs.length, 0, 'inline Accept/Defer/menu/triage controls fire 0 prefetches & scroll defers idle');

      // M2.2: no competing ad-hoc top-5 idle warmer inside Tasks (Workbench owns top-3 idleWarm).
      t.mock.timers.tick(3_000);
      await flushMicro();
      assert.equal(nyReqs.length, 0, 'Tasks does not run a competing ad-hoc top-5 idle warmer');

      // Hovering ny-1 warms it; switching away to chat sets data-pane-hidden='true' and synchronously aborts.
      nyCard1.dispatchEvent(new FakeEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
      t.mock.timers.tick(80);
      assert.equal(nyReqs.length, 1);
      assert.equal(nyReqs[0]!.id, 'ny-1');
      assert.equal(nyReqs[0]!.priority, 'low');
      nyCtx.paramsSig.value = { view: 'chat', selfId: 'alice' };
      assert.equal(nyHost.querySelector('.imp-tasks-shell')!.dataset['paneHidden'], 'true');
      assert.equal(nyReqs[0]!.aborted, true);
      nyCard1.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0 }));
      t.mock.timers.tick(600);
      assert.equal(nyReqs.length, 1, '0 prefetches while pane is hidden');
      assert.equal(nyMax, 1);

      // Return to tasks: intent prefetch resumes cleanly.
      nyCtx.paramsSig.value = { view: 'tasks', tab: 'global', selfId: 'alice' };
      nyCard1.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0 }));
      assert.equal(nyReqs.length, 2);
      nyReqs[1]!.resolve(jsonRes(mkDetail(nyReqs[1]!.id)));
      await flushMicro();
      assert.equal(nyMax, 1);

      // 0ms optimistic dismiss on unprefetched ny-7 Accept still works with 0 detail GET.
      const nyCard7 = nyHost.querySelector('[data-task-id="ny-7"]')!;
      const acc7 = nyCard7.querySelector('[data-action="accept"]')!;
      acc7.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, button: 0 }));
      acc7.click();
      assert.equal(nyHost.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="ny-7"]'), null, '0ms optimistic dismiss intact');
      assert.equal(nyReqs.some((r) => r.id === 'ny-7'), false, '0 spurious ny-7 detail GET');
      assert.equal(nyWrites.length, 1);

      nyBoard.dispose();
      nyCtx.ac.abort();
      nyHost.remove();
    } finally {
      board.dispose();
      detail.dispose();
      bCtx.ac.abort();
      dCtx.ac.abort();
      pluginAc.abort();
      wb.remove();
      toastMod.clearToasts(currentFakeDoc as unknown as Document);
      currentFakeDoc.defaultView = prevView;
      t.mock.timers.reset();
    }
  });

  it('task-353: 0ms optimistic approvals, inbox, review, offline decision (queued), imp-triage-sync, and tasks.detail mutations', async () => {
    const toastMod = await import('@imp/components/toast');
    toastMod.clearToasts(currentFakeDoc as unknown as Document);
    const activeToasts = () =>
      (currentFakeDoc.querySelectorAll('imp-toast') as unknown as Array<import('@imp/components/toast').ImpToast>)
        .filter((t) => !t.dismissed);
    const now = Date.now();
    const jsonRes = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

    let serverTasks = [
      mkTask({
        id: 't-rev-1', title: 'Review patch', status: 'in_review', priority: 1, version: 3, updated_at: now - 5000,
        review: { reviewers: ['human:alice'], round: 1, approvals: 0, required_approvals: 1 },
        waiting_on: [{ kind: 'human', target: 'human:alice', since_ms: now - 5000 }],
        attention_reason: 'review',
        attention: { reason: 'review', ask: 'Approve patch?', unblocks_count: 0, since_ms: now - 5000, inline_actions: ['approve', 'decide', 'defer'] },
      }),
      mkTask({
        id: 't-dec-1', title: 'Pick mode', status: 'needs_decision', priority: 1, version: 2, updated_at: now - 4000,
        decision: { id: 'dec-1', question: 'Ship now?', options: ['Yes', 'No'], resume_status: 'in_progress' },
        waiting_on: [{ kind: 'human', target: 'human:alice', since_ms: now - 4000 }],
        attention_reason: 'decision',
        attention: { reason: 'decision', ask: 'Ship now?', options: ['Yes', 'No'], unblocks_count: 0, since_ms: now - 4000, inline_actions: ['decide', 'defer'] },
      }),
      mkTask({
        id: 't-tri-d', title: 'Drawer triage', status: 'todo', priority: 1, version: 4, updated_at: now - 3000,
        tags: ['triage'],
        waiting_on: [{ kind: 'human', target: 'human:alice', since_ms: now - 3000 }],
        attention_reason: 'triage',
        attention: { reason: 'triage', ask: 'Accept?', unblocks_count: 0, since_ms: now - 3000, inline_actions: ['accept', 'reject', 'defer'] },
      }),
    ];
    let serverApprovals = [{
      id: 'ap-1', node_version: 1, kind: 'tool_access_request', inbox_kind: 'tool_access_request', status: 'pending',
      agent: 'agent:w1', tool: 'run_shell_command', scope: 'net:example.com', action: 'net', target: 'example.com',
      domain: 'example.com', command: 'curl https://example.com', reason: 'Fetch spec', ttl_secs: 1800,
      task_id: null, task_title: null, updated_ms: now - 2000,
    }];
    let serverInbox = [
      { id: 'ib-1', reason: 'decision', kind: 'question', title: 'Pick lane', ask: 'Fast?', options: ['Fast', 'Safe'], one_way: false, updated_at: now - 1500 },
      { id: 'el-1', reason: 'decision', kind: 'elevation_request', title: 'Elevate', ask: 'Need admin', one_way: true, updated_at: now - 1000 },
    ];
    let serverTriage = [{
      id: 'fw-sync-1', kind: 'health_finding', source: 'health', trusted: true, priority: 2,
      title: 'Sync me', ask: 'Fix', areas: ['ui'], updated_at: now - 900,
      expected_revision: 'rs-1', action_path: '/api/flywheel/triage/fw-sync-1',
    }];
    const writes: Array<{ url: string; body: Record<string, unknown>; resolve: (r: Response) => void }> = [];
    let listGets = 0, detailGets = 0;
    const outboxSig = reactive.signal<readonly import('@imp/core/state').OutboxEntry[]>([]);
    const { ctx, ac, syncSig } = makeCtx({ view: 'tasks', tab: 'global' });
    syncSig.value = { ...syncSig.peek(), phase: 'live' } as typeof syncSig.value;
    const stateWithOutbox = {
      ...ctx.state,
      outbox: outboxSig,
      enqueue: async (tx: { clientOpId?: string; action?: { kind: string; payload: Record<string, unknown> }; ops?: readonly unknown[] }) => {
        const entry = {
          clientOpId: tx.clientOpId ?? 'ob-dec-1', createdAt: Date.now(), status: 'queued', attempts: 0,
          ops: tx.ops ?? [], ...(tx.action ? { action: tx.action } : {}),
        } as unknown as import('@imp/core/state').OutboxEntry;
        outboxSig.value = [...outboxSig.peek(), entry];
        return entry;
      },
      registerActionExecutor: () => () => {},
    };
    const client = {
      fetch(url: string, init?: RequestInit) {
        const u = String(url), method = (init?.method ?? 'GET').toUpperCase();
        if (method === 'GET' && u.startsWith('/api/tasks/t-tri-d')) {
          detailGets++;
          return Promise.resolve(jsonRes({
            ok: true, store_id: 'default', task: serverTasks.find((t) => t.id === 't-tri-d'),
            ancestors: [], children: [], unblocks: [], relates_to: [], readiness: { ready: true, unblocks_count: 0 },
            reviews: [], thread_id: 'th-d', thread: [], timeline: [],
          }));
        }
        if (method === 'GET') {
          listGets++;
          return Promise.resolve(jsonRes({
            ok: true, store_id: 'default', tasks: serverTasks, total: serverTasks.length,
            next_cursor_ts: null, next_cursor_id: null, proposals: [], triage_items: serverTriage,
            inbox_items: serverInbox, pending_approvals: serverApprovals,
            pending_tool_access_count: serverApprovals.length, default_defer_ms: 14_400_000, dag_epoch: 1,
          }));
        }
        const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
        return new Promise<Response>((resolve) => writes.push({ url: u, body, resolve }));
      },
    };
    const syncEvents: string[] = [];
    const onSync = (ev: Event) => {
      const d = (ev as CustomEvent<{ kind?: string; id?: string }>).detail;
      if (d?.id === 'fw-sync-1') syncEvents.push(String(d.kind));
    };
    (currentFakeDoc as unknown as Document).addEventListener('imp-triage-sync', onSync);

    const hostEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(hostEl);
    const summary = tasksMod.parseTasksSummaryPayload({ ok: true, preset: 'in_progress', count: 0, default_tab: 'global' });
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, {
      client,
      state: stateWithOutbox as unknown as import('../tasks_offline.ts').TasksOutboxState,
      getSummary: () => summary,
      getViewerUserName: () => 'alice',
    });
    await new Promise((r) => setTimeout(r, 25));

    // 1. Approval: 0ms dismiss + working toast -> 500 rollback + danger + Retry.
    hostEl.querySelector('[data-approval-id="ap-1"]')!.querySelector('[data-decision="allow_once"]')!.click();
    assert.equal(hostEl.querySelector('[data-approval-id="ap-1"]'), null);
    const apToast = activeToasts().at(-1)!;
    assert.equal(apToast.tone, 'info');
    assert.equal(apToast.duration, 0);
    writes.shift()!.resolve(jsonRes({ ok: false, error: 'net down' }, 500));
    await new Promise((r) => setTimeout(r, 20));
    assert.ok(hostEl.querySelector('[data-approval-id="ap-1"]'));
    assert.equal(apToast.tone, 'danger');
    assert.equal(apToast.action, 'Retry');

    // 2. Inbox two-way: 0ms dismiss -> 409 rollback + warn + reload; then 200 ok.
    hostEl.querySelector('[data-inbox-id="ib-1"]')!.querySelector('[data-action="option:0"]')!.click();
    assert.equal(hostEl.querySelector('[data-inbox-id="ib-1"]'), null);
    const ibToast = activeToasts().at(-1)!;
    assert.equal(ibToast.tone, 'info');
    const lg0 = listGets;
    writes.shift()!.resolve(jsonRes({ ok: false, error: 'stale inbox' }, 409));
    await new Promise((r) => setTimeout(r, 20));
    assert.ok(hostEl.querySelector('[data-inbox-id="ib-1"]'));
    assert.equal(ibToast.tone, 'warn');
    assert.ok(listGets > lg0);

    // 3. Review Approve: 0ms dismiss from Needs You -> 409 rollback + warn.
    hostEl.querySelector('[data-task-id="t-rev-1"]')!.querySelector('[data-action="approve"]')!.click();
    assert.equal(hostEl.querySelector('[data-part="needs-you"]')?.querySelector('[data-task-id="t-rev-1"]') ?? null, null);
    const revToast = activeToasts().at(-1)!;
    assert.equal(revToast.tone, 'info');
    writes.shift()!.resolve(jsonRes({ ok: false, error: 'cas' }, 409));
    await new Promise((r) => setTimeout(r, 20));
    assert.ok(hostEl.querySelector('[data-part="needs-you"]')?.querySelector('[data-task-id="t-rev-1"]'));
    assert.equal(revToast.tone, 'warn');

    // 4. imp-triage-sync fires pending -> rollback on 500, and pending -> resolved on 200.
    hostEl.querySelector('[data-triage-id="fw-sync-1"]')!.querySelector('[data-action="accept"]')!.click();
    assert.deepEqual(syncEvents, ['pending']);
    writes.shift()!.resolve(jsonRes({ ok: false, error: 'boom' }, 500));
    await new Promise((r) => setTimeout(r, 20));
    assert.deepEqual(syncEvents, ['pending', 'rollback']);
    serverTriage = [];
    hostEl.querySelector('[data-triage-id="fw-sync-1"]')!.querySelector('[data-action="accept"]')!.click();
    writes.shift()!.resolve(jsonRes({ ok: true }));
    await new Promise((r) => setTimeout(r, 20));
    assert.deepEqual(syncEvents, ['pending', 'rollback', 'pending', 'resolved']);

    // 5. Offline: approval & one-way inbox fail closed (E_OFFLINE_ONE_WAY); decision queues with (queued).
    syncSig.value = { ...syncSig.peek(), phase: 'offline' } as typeof syncSig.value;
    await new Promise((r) => setTimeout(r, 15));
    const wBefore = writes.length;
    hostEl.querySelector('[data-approval-id="ap-1"]')!.querySelector('[data-decision="allow_once"]')!.click();
    assert.ok(hostEl.querySelector('[data-approval-id="ap-1"]'));
    assert.match(activeToasts().at(-1)?.description ?? '', /E_OFFLINE_ONE_WAY/);
    hostEl.querySelector('[data-inbox-id="el-1"]')!.querySelector('[data-action="approve"]')!.click();
    assert.ok(hostEl.querySelector('[data-inbox-id="el-1"]'));
    assert.match(activeToasts().at(-1)?.description ?? '', /E_OFFLINE_ONE_WAY/);
    assert.equal(writes.length, wBefore);
    hostEl.querySelector('[data-task-id="t-dec-1"]')!.querySelector('[data-action="option:0"]')!.click();
    assert.equal(hostEl.querySelector('[data-part="needs-you"]')?.querySelector('[data-task-id="t-dec-1"]') ?? null, null);
    const decToast = activeToasts().at(-1)!;
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(decToast.message, 'Decision sent for t-dec-1 (queued)');
    assert.equal(hostEl.querySelector('[data-part="needs-you"]')?.querySelector('[data-task-id="t-dec-1"]') ?? null, null);

    // 6. tasks.detail in-drawer triage Accept: 0ms overlay + working toast -> 409 rollback + warn + reload.
    syncSig.value = { ...syncSig.peek(), phase: 'live' } as typeof syncSig.value;
    const detEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(detEl);
    const dCtx = makeCtx({ view: 'tasks', task: 't-tri-d' });
    const det = tasksMod.mountTasksDetail(detEl as unknown as HTMLElement, dCtx.ctx, { client, getViewerUserName: () => 'alice' });
    await new Promise((r) => setTimeout(r, 25));
    const findAccept = () => detEl.querySelectorAll('imp-button').find((b) => b.textContent.trim() === 'Accept') ?? null;
    assert.ok(findAccept(), 'detail Accept button present');
    findAccept()!.click();
    assert.equal(findAccept(), null, 'detail Accept clears triage banner at 0ms');
    const detToast = activeToasts().at(-1)!;
    assert.equal(detToast.tone, 'info');
    const dg0 = detailGets;
    writes.at(-1)!.resolve(jsonRes({ ok: false, error: 'version mismatch' }, 409));
    await new Promise((r) => setTimeout(r, 25));
    assert.ok(findAccept(), '409 restores detail Accept button');
    assert.equal(detToast.tone, 'warn');
    assert.ok(detailGets > dg0, '409 reloads detail');

    (currentFakeDoc as unknown as Document).removeEventListener('imp-triage-sync', onSync);
    det.dispose(); dCtx.ac.abort(); detEl.remove();
    board.dispose(); ac.abort();
    toastMod.clearToasts(currentFakeDoc as unknown as Document);
    hostEl.remove();
  });

  it('task-fw-c4040adaa46c3252: Unblock lead-nudge works at 0ms on stalled/blocked cards & detail with cooldown, rollback, offline, and Resume separation', async () => {
    const toastMod = await import('@imp/components/toast');
    toastMod.clearToasts(currentFakeDoc as unknown as Document);
    const activeToasts = () =>
      (currentFakeDoc.querySelectorAll('imp-toast') as unknown as Array<import('@imp/components/toast').ImpToast>)
        .filter((t) => !t.dismissed);
    const now = Date.now();
    const jsonRes = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

    let nudgeEnabled = true;
    let serverTasks = [
      mkTask({
        id: 't-nr', title: 'Quiet review', status: 'in_review', priority: 1, version: 3, updated_at: now - 7_200_000,
        attention_reason: 'stalled',
        attention: {
          reason: 'stalled', ask: 'No task update for 2h while in review (30m threshold)',
          unblocks_count: 0, since_ms: now - 7_200_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'in_review', label: 'Quiet in review', sla_ms: 1_800_000 },
          inline_actions: ['defer', 'park'],
        },
      }),
      mkTask({
        id: 't-na', title: 'Quiet approved', status: 'approved', priority: 1, version: 2, updated_at: now - 7_200_000,
        attention_reason: 'stalled',
        attention: {
          reason: 'stalled', ask: 'No task update for 2h while approved',
          unblocks_count: 0, since_ms: now - 7_200_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'approved', label: 'Waiting to land', sla_ms: 1_800_000 },
          inline_actions: ['defer', 'park'],
        },
      }),
      mkTask({
        id: 't-nb-ext', title: 'External stall', status: 'blocked', blocked_kind: 'external',
        blocked_reason: 'Registry down', priority: 1, version: 5, updated_at: now - 600_000,
        attention_reason: 'stalled',
        attention: {
          reason: 'stalled', ask: 'Blocked on an external failure',
          unblocks_count: 1, since_ms: now - 600_000, stall_kind: 'retry_capped',
          stall: { stage: 'external', label: 'External failure', cause: 'Registry down' },
          inline_actions: ['unblock', 'retry', 'park', 'defer'],
        },
      }),
      mkTask({
        id: 't-nb-row', title: 'Blocked stage row', status: 'blocked', blocked_kind: 'dependency',
        blocked_reason: 'Waiting on upstream', priority: 2, version: 1, updated_at: now - 120_000,
        attention: null,
      }),
      mkTask({
        id: 't-nexp', title: 'Expiring cooldown', status: 'todo', priority: 2, version: 4, updated_at: now - 600_000,
        last_nudged_at_ms: now - 5 * 60 * 1_000 + 150,
        attention_reason: 'stalled',
        attention: {
          reason: 'stalled', ask: 'Stopped after 2 of 2 worker attempts',
          unblocks_count: 0, since_ms: now - 600_000, stall_kind: 'retry_capped',
          inline_actions: ['retry', 'park', 'defer'],
        },
      }),
    ];
    const writes: Array<{ method: string; url: string; headers: Record<string, string>; body: Record<string, unknown>; resolve: (r: Response) => void }> = [];
    let listGets = 0;
    const client = {
      fetch(url: RequestInfo | URL, init?: RequestInit) {
        const u = String(url), method = (init?.method ?? 'GET').toUpperCase();
        if (method === 'GET' && u.startsWith('/api/tasks/') && !u.startsWith('/api/tasks/summary')) {
          const id = decodeURIComponent(u.slice('/api/tasks/'.length).split('?')[0]!);
          const found = serverTasks.find((t) => t.id === id);
          return Promise.resolve(jsonRes({
            ok: true, store_id: 'default', task: found, nudge_enabled: nudgeEnabled,
            ancestors: [], children: [], unblocks: [], relates_to: [], readiness: { ready: false, unblocks_count: 0 },
            reviews: [], thread_id: null, thread: [], timeline: [],
          }));
        }
        if (method === 'GET') {
          listGets++;
          return Promise.resolve(jsonRes({
            ok: true, store_id: 'default', tasks: serverTasks, total: serverTasks.length,
            next_cursor_ts: null, next_cursor_id: null, proposals: [],
            default_defer_ms: 14_400_000, nudge_enabled: nudgeEnabled, dag_epoch: 1,
          }));
        }
        const headers = (init?.headers ?? {}) as Record<string, string>;
        const body = init?.body ? JSON.parse(String(init.body)) as Record<string, unknown> : {};
        return new Promise<Response>((resolve) => writes.push({ method, url: u, headers, body, resolve }));
      },
    };

    const hostEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(hostEl);
    const { ctx, ac, syncSig } = makeCtx({ view: 'tasks', tab: 'global' });
    syncSig.value = { ...syncSig.peek(), phase: 'live' } as typeof syncSig.value;
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, { client });
    await new Promise((r) => setTimeout(r, 25));

    // All stalled statuses (in_review, approved, blocked, todo) and blocked stage row render Unblock.
    const findNudge = (id: string) => hostEl.querySelector(`[data-task-id="${id}"]`)?.querySelector('[data-action="nudge-unblock"]') ?? null;
    for (const id of ['t-nr', 't-na', 't-nb-ext', 't-nb-row', 't-nexp']) {
      assert.ok(findNudge(id), `${id} has Unblock`);
    }
    const expBtn = findNudge('t-nexp')!;
    assert.equal(expBtn.textContent, 'Nudged');
    assert.equal(expBtn.disabled, true);

    // 1. 0ms optimistic nudge on Quiet in review: preserves card/button DOM, blocks double-tap, morphs toast on 200.
    const nrCard = hostEl.querySelector('[data-task-id="t-nr"]')!;
    const nrBtn = nrCard.querySelector('[data-action="nudge-unblock"]')!;
    nrBtn.click();
    nrBtn.click();
    assert.equal(hostEl.querySelector('[data-task-id="t-nr"]'), nrCard, 'card preserved at 0ms');
    assert.equal(nrCard.querySelector('[data-action="nudge-unblock"]'), nrBtn, 'button preserved at 0ms');
    assert.equal(nrBtn.textContent, 'Nudged');
    assert.equal(nrBtn.disabled, true);
    assert.equal(nrBtn.dataset['nudged'], 'true');
    assert.equal(writes.length, 1, 'double-tap sends only one POST');
    assert.equal(writes[0]!.method, 'POST');
    assert.equal(writes[0]!.url, '/api/tasks/t-nr/nudge');
    assert.ok(typeof writes[0]!.body['client_op_id'] === 'string' && writes[0]!.body['client_op_id'].length > 0);
    assert.equal(writes[0]!.headers['idempotency-key'], writes[0]!.body['client_op_id']);
    const t1 = activeToasts().at(-1)!;
    assert.equal(t1.tone, 'info');
    const nudgedAt = Date.now();
    serverTasks = serverTasks.map((t) => t.id === 't-nr' ? { ...t, version: 4, last_nudged_at_ms: nudgedAt } : t);
    writes[0]!.resolve(jsonRes({ ok: true, nudged: true, cooldown: false, last_nudged_at_ms: nudgedAt, node_version: 4 }));
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(t1.tone, 'ok');
    assert.equal(t1.message, 'Nudged lead to unblock t-nr');
    const nrBtnAfter = findNudge('t-nr')!;
    assert.equal(nrBtnAfter.textContent, 'Nudged');
    assert.equal(nrBtnAfter.disabled, true);

    // 2. 409 rollback -> warn toast + reload; 500 & 404 rollback -> danger toast.
    const naBtn = findNudge('t-na')!;
    naBtn.click();
    assert.equal(naBtn.textContent, 'Nudged');
    const t409 = activeToasts().at(-1)!;
    const g0 = listGets;
    writes.at(-1)!.resolve(jsonRes({ ok: false, error: 'cannot nudge closed task' }, 409));
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(naBtn.textContent, 'Unblock');
    assert.equal(naBtn.disabled, false);
    assert.equal(t409.tone, 'warn');
    assert.ok(listGets > g0, '409 reloads list');

    for (const code of [500, 404]) {
      naBtn.click();
      const te = activeToasts().at(-1)!;
      writes.at(-1)!.resolve(jsonRes({ ok: false, error: `err ${code}` }, code));
      await new Promise((r) => setTimeout(r, 20));
      assert.equal(naBtn.textContent, 'Unblock', `${code} rolls back label`);
      assert.equal(naBtn.disabled, false, `${code} re-enables button`);
      assert.equal(te.tone, 'danger', `${code} shows danger toast`);
    }

    // 3. Offline fails fast with warn toast and zero writes.
    syncSig.value = { ...syncSig.peek(), phase: 'offline' } as typeof syncSig.value;
    const wOff = writes.length;
    naBtn.click();
    assert.equal(writes.length, wOff);
    assert.equal(naBtn.textContent, 'Unblock');
    assert.equal(activeToasts().at(-1)?.tone, 'warn');
    syncSig.value = { ...syncSig.peek(), phase: 'live' } as typeof syncSig.value;

    // 4. Direct Resume on external blocked stall still PATCHes status -> in_progress without calling /nudge.
    const extResume = hostEl.querySelector('[data-task-id="t-nb-ext"]')!.querySelector('[data-action="unblock"]')!;
    assert.equal(extResume.textContent, 'Resume');
    extResume.click();
    assert.equal(writes.at(-1)!.method, 'PATCH');
    assert.equal(writes.at(-1)!.url, '/api/tasks/t-nb-ext');
    assert.equal(writes.at(-1)!.body['status'], 'in_progress');
    writes.at(-1)!.resolve(jsonRes({ ok: false, error: 'keep blocked' }, 500));
    await new Promise((r) => setTimeout(r, 20));

    // 5. Blocked stage row cooldown response settles to neutral toast and stays Nudged; t-nexp auto-expires.
    const rowBtn = findNudge('t-nb-row')!;
    rowBtn.click();
    assert.equal(rowBtn.textContent, 'Nudged');
    const tCd = activeToasts().at(-1)!;
    const rowAt = Date.now();
    serverTasks = serverTasks.map((t) => t.id === 't-nb-row' ? { ...t, last_nudged_at_ms: rowAt } : t);
    writes.at(-1)!.resolve(jsonRes({ ok: true, nudged: false, cooldown: true, last_nudged_at_ms: rowAt, node_version: 1 }));
    await new Promise((r) => setTimeout(r, 60));
    assert.equal(tCd.tone, 'neutral');
    assert.equal(tCd.message, 'Lead already nudged recently');
    assert.equal(rowBtn.textContent, 'Nudged');
    for (let i = 0; i < 20 && expBtn.textContent !== 'Unblock'; i++) {
      await new Promise((r) => setTimeout(r, 25));
    }
    assert.equal(expBtn.textContent, 'Unblock', 'cooldown expiry re-enables button in place');
    assert.equal(expBtn.disabled, false);

    // 6. Detail drawer shows Unblock on non-stalled blocked task and nudges at 0ms -> 200 ok; hides when nudge_enabled=false.
    serverTasks = serverTasks.map((t) => t.id === 't-nb-row' ? { ...t, last_nudged_at_ms: null } : t);
    const detEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(detEl);
    const dCtx = makeCtx({ view: 'tasks', task: 't-nb-row' });
    const det = tasksMod.mountTasksDetail(detEl as unknown as HTMLElement, dCtx.ctx, { client });
    await new Promise((r) => setTimeout(r, 25));
    const findDetNudge = () => detEl.querySelector('.imp-tasks-detail-blocker')?.querySelector('[data-action="nudge-unblock"]') ?? null;
    const detBtn = findDetNudge()!;
    assert.ok(detBtn, 'detail blocker card exposes Unblock');
    detBtn.click();
    const detBtn0 = findDetNudge()!;
    assert.equal(detBtn0.textContent, 'Nudged');
    assert.equal(detBtn0.disabled, true);
    const tDet = activeToasts().at(-1)!;
    assert.equal(tDet.tone, 'info');
    const dAt = Date.now();
    serverTasks = serverTasks.map((t) => t.id === 't-nb-row' ? { ...t, version: 2, last_nudged_at_ms: dAt } : t);
    writes.at(-1)!.resolve(jsonRes({ ok: true, nudged: true, cooldown: false, last_nudged_at_ms: dAt, node_version: 2 }));
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(tDet.tone, 'ok');
    assert.equal(findDetNudge()?.textContent, 'Nudged');

    nudgeEnabled = false;
    await board.refresh();
    await det.refresh();
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(hostEl.querySelectorAll('[data-action="nudge-unblock"]').length, 0, 'board hides Unblock when swarm disabled');
    assert.equal(detEl.querySelectorAll('[data-action="nudge-unblock"]').length, 0, 'detail hides Unblock when swarm disabled');

    det.dispose(); dCtx.ac.abort(); detEl.remove();
    board.dispose(); ac.abort();
    toastMod.clearToasts(currentFakeDoc as unknown as Document);
    hostEl.remove();
  });

  it('createTasksSyncTracker catches first storeEpoch undefined -> 1 reset & subscribeTasksScoped aligns domain tags (P1-1/P1-5)', async () => {
    const { createTasksSyncTracker, subscribeTasksScoped } = await import('../dist/tasks_offline.js');
    // Unwrapped `state.sync` omits `storeEpoch` at epoch 0, then bumps `undefined -> 1` on first resync.
    const tr = createTasksSyncTracker({ storeId: 'default', phase: 'live' });
    tr.markFetchSucceeded(1_000);
    assert.equal(tr.observe({ storeId: 'default', phase: 'live' }, 1_100).action, 'none');
    assert.equal(tr.observe({ storeId: 'default', phase: 'live', storeEpoch: 1 }, 1_200).action, 'store_changed');
    assert.equal(tr.observe({ storeId: 'default', phase: 'live', storeEpoch: 1 }, 1_300).action, 'none');
    assert.equal(tr.observe({ storeId: 'default', phase: 'live', storeEpoch: 2 }, 1_400).action, 'store_changed');

    let captured: Record<string, unknown> | null = null;
    const ac = new AbortController();
    subscribeTasksScoped((f) => { captured = f as Record<string, unknown>; return () => {}; }, [], [], () => {}, ac.signal);
    assert.ok(captured);
    const tags = captured!['tags'] as string[];
    for (const must of ['task', 'task_proposal', 'waiting:', 'attention:', 'approval', 'review', 'decision', 'status:']) {
      assert.equal(tags.includes(must), true, `missing tasks scoped tag ${must}`);
    }
    assert.equal((captured!['tables'] as string[]).includes('tool_access_requests'), true);
    assert.equal((captured!['eventKinds'] as string[]).includes('task.'), true);
    ac.abort();
  });

  it('task-fw-e7dc8830aaba34c7: separates auto-handled tasks from Stalled / Failed across counts, filters, stages, and detail banner', async () => {
    const now = Date.now();
    const {
      TASK_SEARCH_TAGS,
      collectTaskSearchTags,
      matchesTaskFilter,
      parseTaskRow,
      resolveTaskAttention,
      resolveTaskAutoHandling,
      sameTaskRow,
    } = await import('../tasks_model.ts');
    const { buildNeedsYou, buildTaskFilterShortcuts, projectGlobalView } = await import('../tasks_views.ts');

    const stalledTag = TASK_SEARCH_TAGS.find((t) => t.tag === 'reason:stalled');
    const autoTag = TASK_SEARCH_TAGS.find((t) => t.tag === 'auto_handling');
    assert.ok(stalledTag?.description.toLowerCase().includes('action needed'));
    assert.ok(autoTag?.description.toLowerCase().includes('no action needed'));

    const rawAuto = [
      {
        id: 't-ah-run', title: 'Long build', status: 'in_progress', priority: 1, version: 2,
        updated_at: now - 2_400_000, attention_reason: null, attention: null,
        auto_handling: {
          kind: 'long_running', label: 'Long-running',
          summary: 'Still running — no task update for 40m (30m threshold)',
          unblocks_count: 1, since_ms: now - 2_400_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'in_progress', label: 'Long-running', sla_ms: 1_800_000, actor: 'agent:w-1', actor_state: 'working', actor_tool: 'run_shell_command' },
          inline_actions: ['retry', 'park', 'defer'],
        },
      },
      {
        id: 't-ah-rev', title: 'Deep review', status: 'in_review', priority: 1, version: 3,
        updated_at: now - 2_400_000, attention_reason: null, attention: null,
        auto_handling: {
          kind: 'long_running', label: 'Long-running review',
          summary: 'Still in review — no task update for 40m (30m threshold)',
          unblocks_count: 0, since_ms: now - 2_400_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'in_review', label: 'Long-running review', sla_ms: 1_800_000, actor: 'agent:r-1', actor_state: 'working', actor_tool: 'read_file' },
          inline_actions: ['defer', 'park'],
        },
      },
      {
        id: 't-ah-retry', title: 'Queued retry', status: 'in_progress', priority: 2, version: 4,
        updated_at: now - 2_400_000, attention_reason: null, attention: null,
        auto_handling: {
          kind: 'auto_retrying', label: 'Auto-retrying',
          summary: 'Queued for automatic retry (1 of 2 attempts failed)',
          unblocks_count: 0, since_ms: now - 2_400_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'dispatch', label: 'Auto-retrying', cause: 'transient exit 1', count: 1, limit: 2 },
          inline_actions: ['retry', 'park', 'defer'],
        },
      },
      {
        id: 't-ah-rebase', title: 'Rebasing peel', status: 'in_progress', priority: 1, version: 5,
        updated_at: now - 600_000, attention_reason: null, attention: null,
        change: { pending_change: 'chg-55', peel_count: 2, conflict_files: ['ui/src/api.rs'] },
        auto_handling: {
          kind: 'auto_rebasing', label: 'Auto-rebasing',
          summary: 'Rebasing automatically after 2 merge-train conflicts',
          unblocks_count: 0, since_ms: now - 600_000, stall_kind: 'conflict_peeled',
          stall: { stage: 'merge_train', label: 'Auto-rebasing', count: 2, limit: 2, conflict_files: ['ui/src/api.rs'], actor: 'agent:w-2', actor_state: 'working' },
          inline_actions: ['retry', 'park', 'defer'],
        },
      },
      {
        id: 't-ah-land', title: 'Awaiting train', status: 'approved', priority: 2, version: 6,
        updated_at: now - 1_500_000, attention_reason: null, attention: null,
        change: { pending_change: 'chg-77', batch_id: '83', batch_phase: 'verifying', conflict_files: [] },
        auto_handling: {
          kind: 'auto_landing', label: 'Auto-landing',
          summary: 'In merge train batch #83 (verifying)',
          unblocks_count: 0, since_ms: now - 1_500_000, stall_kind: 'idle_past_sla',
          stall: { stage: 'approved', label: 'Auto-landing', sla_ms: 900_000 },
          inline_actions: ['defer', 'park'],
        },
      },
    ];
    const rawHalted = {
      id: 't-halt-co', title: 'Circuit open halt', status: 'todo', priority: 1, version: 7,
      tags: ['task', 'status:todo', 'circuit-open'], circuit_open: true,
      updated_at: now - 300_000, attention_reason: 'stalled', auto_handling: null,
      attention: {
        reason: 'stalled', ask: 'Stopped after 2 of 2 worker attempts: boom',
        unblocks_count: 0, since_ms: now - 300_000, stall_kind: 'retry_capped',
        stall: { stage: 'dispatch', label: 'Dispatch failed', cause: 'boom', count: 2, limit: 2, circuit_open: true, actor: 'agent:w-dead', actor_state: 'offline' },
        inline_actions: ['retry', 'park', 'defer'],
      },
    };
    // Cached payload with circuit_open + working actor must still stay stalled.
    const legacyCircuit = parseTaskRow({
      id: 't-leg-co', title: 'Legacy circuit open', status: 'in_progress', priority: 1, version: 1,
      tags: ['task', 'circuit-open'], updated_at: now - 300_000, attention_reason: 'stalled',
      attention: {
        reason: 'stalled', ask: 'Stopped after 2 of 2 worker attempts', unblocks_count: 0, since_ms: now - 300_000,
        stall_kind: 'retry_capped', stall: { stage: 'dispatch', circuit_open: true, actor: 'agent:w-9', actor_state: 'working' },
        inline_actions: ['retry', 'park', 'defer'],
      },
    })!;
    assert.equal(resolveTaskAttention(legacyCircuit)?.reason, 'stalled');
    assert.equal(resolveTaskAutoHandling(legacyCircuit), null);

    // Explicit server `auto_handling: null` is respected without client override.
    const explicitNull = parseTaskRow({
      id: 't-exp-null', title: 'Server halted', status: 'in_progress', priority: 1, version: 1,
      updated_at: now - 2_400_000, attention_reason: 'stalled', auto_handling: null,
      attention: {
        reason: 'stalled', ask: 'No task update for 40m', unblocks_count: 0, since_ms: now - 2_400_000,
        stall_kind: 'idle_past_sla', stall: { stage: 'in_progress', actor: 'agent:w-9', actor_state: 'working' },
        inline_actions: ['retry', 'park', 'defer'],
      },
    })!;
    assert.equal(resolveTaskAttention(explicitNull)?.reason, 'stalled');
    assert.equal(resolveTaskAutoHandling(explicitNull), null);

    const rows = [...rawAuto, rawHalted].map((r) => parseTaskRow(r)!);
    assert.equal(sameTaskRow(rows[0]!, parseTaskRow(rawAuto[0]!)!), true);
    assert.equal(sameTaskRow(rows[0]!, parseTaskRow({ ...rawAuto[0]!, auto_handling: { ...rawAuto[0]!.auto_handling, label: 'Changed' } })!), false);

    const ny = buildNeedsYou(rows, { nowMs: now });
    assert.equal(ny.counts.stalled, 1);
    assert.equal(ny.counts.total, 1);
    assert.deepEqual(ny.stalled.map((e) => e.key), ['task:t-halt-co']);
    const shortcuts = buildTaskFilterShortcuts(rows, ny, { tab: 'global', scope: '', status: 'all', filter: '', q: '' });
    assert.equal(shortcuts.find((s) => s.id === 'needs_you')?.count, 1);
    assert.equal(shortcuts.find((s) => s.id === 'reason:stalled')?.count, 1);

    for (const r of rows.slice(0, 5)) {
      const tags = collectTaskSearchTags(r);
      assert.ok(tags.includes('auto_handling'), `${r.id} has #auto_handling`);
      assert.ok(!tags.includes('needs_you') && !tags.includes('reason:stalled'), `${r.id} excluded from needs_you/stalled tags`);
      assert.equal(matchesTaskFilter(r, { scope: '', status: 'all', filter: 'needs_you', q: '' }), false);
      assert.equal(matchesTaskFilter(r, { scope: '', status: 'all', filter: '', q: '#reason:stalled' }), false);
      assert.equal(matchesTaskFilter(r, { scope: '', status: 'all', filter: '', q: '#auto_handling' }), true);
    }

    const gp = projectGlobalView(rows, { filter: { scope: '', status: 'all', filter: '', q: '' }, nowMs: now });
    assert.equal(gp.autoHandling.length, 5);
    assert.equal(gp.inProgress.rows.length, 3, 'auto-handled tasks remain visible in lifecycle stages');
    assert.equal(gp.inReview.rows.length, 1);
    assert.equal(gp.approved.rows.length, 1);
    const gpNy = projectGlobalView(rows, { filter: { scope: '', status: 'all', filter: 'needs_you', q: '' }, nowMs: now });
    assert.equal(gpNy.autoHandling.length, 0);
    assert.equal(gpNy.needsYou.total, 1);

    // Detail drawer for auto-rebasing task: calm info banner, no attention-badge, no danger peel badge, no primary CTA.
    const detHost = currentFakeDoc.createElement('div');
    const detCtx = makeCtx({ view: 'tasks', task: 't-ah-rebase' });
    const det = tasksMod.mountTasksDetail(detHost as unknown as HTMLElement, detCtx.ctx, {
      client: {
        fetch: async () => new Response(JSON.stringify({
          ok: true, store_id: 'default', task: rawAuto[3],
          ancestors: [], children: [], origins: [], prerequisites: [],
          readiness: { ready: true, unblocks_count: 0 }, timeline: [],
        }), { status: 200, headers: { 'content-type': 'application/json' } }),
      },
    });
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(detHost.querySelector('[data-part="attention-badge"]'), null);
    assert.equal(detHost.querySelector('.imp-tasks-detail-decision'), null);
    const ahBadge = detHost.querySelector('[data-part="auto-handling-badge"]')!;
    assert.ok(ahBadge);
    assert.equal(ahBadge.textContent, 'Auto-rebasing');
    assert.equal((ahBadge as unknown as { tone: string }).tone, 'info');
    const banner = detHost.querySelector('[data-part="auto-handling-banner"]')!;
    assert.ok(banner);
    assert.equal(banner.getAttribute('data-tone'), 'info');
    assert.ok(banner.textContent.includes('Auto-rebasing \u2014 no action needed'));
    assert.ok(banner.textContent.includes('No action needed'));
    assert.equal(banner.querySelector('[data-part="decision-reply"]'), null);
    for (const b of banner.querySelectorAll('imp-button')) {
      assert.notEqual((b as unknown as { variant: string }).variant, 'primary');
    }
    const peelBadge = detHost.querySelector('[data-part="change-card"]')?.querySelectorAll('imp-badge').find((b) => b.textContent.includes('peeled 2x'));
    assert.ok(peelBadge);
    assert.equal((peelBadge as unknown as { tone: string }).tone, 'info', 'no danger peel badge on auto-rebasing task');
    det.dispose();
    detCtx.ac.abort();
  });

  it('renders a single disclosure for single-group Approved and collapsed Todo, and genuinely collapses multi-batch Approved', async () => {
    const omniHelpers = await import('@imp/components/omnibox_helpers');
    const viewsMod = await import('../tasks_views.ts');
    assert.equal('formatTodoCollapsedLabel' in viewsMod, false, 'dead formatTodoCollapsedLabel removed');
    const css = readFileSync(resolve(TASKS_UI, 'tasks.css'), 'utf8');
    assert.equal(css.includes('.imp-tasks-todo-pill'), false, 'dead .imp-tasks-todo-pill CSS removed');
    assert.match(css, /\.imp-tasks-chevron:dir\(rtl\)\s*\{\s*transform:\s*scaleX\(-1\);/);

    const now = Date.now();
    const tRev = mkTask({ id: 't-rev-1', title: 'Review item', status: 'in_review', priority: 1, updated_at: now - 10_000 });
    const mkApp = (id: string, extra: Record<string, unknown> = {}) =>
      mkTask({ id, title: `Approved ${id}`, status: 'approved', priority: 1, updated_at: now - 20_000, ...extra });
    const mkTodo = (i: number, waiting: boolean) => mkTask({
      id: `t-td-${i}`,
      title: `Todo ${i}`,
      status: 'todo',
      priority: 2,
      created_ms: now - (100 - i) * 1_000,
      updated_at: now - (100 - i) * 1_000,
      ...(waiting ? {
        depends_on: ['t-rev-1'],
        prerequisites: [{ id: 't-rev-1', exists: true, title: 'Review item', status: 'in_review', resolved: false }],
      } : {}),
    });
    const todos = [mkTodo(1, false), mkTodo(2, false), mkTodo(3, true), mkTodo(4, true), mkTodo(5, true), mkTodo(6, true)];
    const decAtt = {
      attention_reason: 'decision',
      attention: { reason: 'decision', ask: 'Confirm?', unblocks_count: 0, since_ms: now - 5_000, inline_actions: ['decide'] },
    };

    let listTasks = [tRev, mkApp('t-a1'), mkApp('t-a2'), mkApp('t-a3'), ...todos];
    let mergeTrain: Record<string, unknown> | null = { in_train_count: 3, unbatched_count: 3, batches: [] };
    const hostEl = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(hostEl);
    const { ctx, ac, paramsSig } = makeCtx({ view: 'tasks', tab: 'global' });
    const board = tasksMod.mountTasksBoard(hostEl as unknown as HTMLElement, ctx, {
      client: {
        fetch: async (input: RequestInfo | URL) => {
          const url = String(input);
          if (url.includes('/summary')) {
            return new Response(JSON.stringify({
              ok: true, store_id: 'default', preset: 'in_progress', count: 1, default_tab: 'global',
              running_count: 1, done_30m_count: 0, done_24h_count: 0, merge_train: mergeTrain,
            }), { status: 200, headers: { 'content-type': 'application/json' } });
          }
          return new Response(JSON.stringify({
            ok: true, store_id: 'default', tasks: listTasks, total: listTasks.length,
            next_cursor_ts: null, next_cursor_id: null, proposals: [], merge_train: mergeTrain, dag_epoch: 1,
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        },
      },
      ...makeKeyHost(ac.signal),
    });
    const sendKey = (key: string, code: string) =>
      currentFakeDoc.dispatchEvent(new FakeEvent('keydown', { key, code, bubbles: true, cancelable: true }));
    const appSec = () => hostEl.querySelector('[data-stage="approved"]')!;
    const appHdr = () => appSec().querySelector('.imp-tasks-stage-toggle')!;
    const todoSec = () => hostEl.querySelector('[data-stage="todo"]')!;
    const todoHdr = () => todoSec().querySelector('.imp-tasks-stage-toggle')!;

    try {
      await new Promise((r) => setTimeout(r, 25));

      // 1. Single fallback with active merge_train (empty batches) + collapsed Todo (> 5 with active work).
      assert.equal(appSec().querySelectorAll('[aria-expanded]').length, 1, 'exactly one Approved disclosure');
      assert.equal(appSec().querySelectorAll('.imp-tasks-batch-pill').length, 0, 'no duplicate fallback batch pill');
      assert.equal(appSec().querySelectorAll('article').length, 0, 'Approved starts collapsed');
      assert.equal(appHdr().getAttribute('aria-expanded'), 'false');
      assert.equal(appHdr().querySelector('.imp-tasks-chevron')?.textContent, '▸');
      assert.equal(appHdr().querySelector('.imp-tasks-section-label')?.textContent, 'Approved \u2192 Merge Train (3)');
      assert.equal(appHdr().querySelector('.imp-tasks-stage-note')?.textContent, '· awaiting close');
      assert.equal(appHdr().dataset['batchKey'], 'fallback');
      assert.equal(appHdr().dataset['navKey'], 'batch:fallback');
      assert.equal(appSec().textContent.includes('expand'), false);

      assert.equal(todoSec().querySelectorAll('[aria-expanded]').length, 1, 'exactly one Todo disclosure');
      assert.equal(todoSec().querySelectorAll('.imp-tasks-todo-pill').length, 0, 'no duplicate Todo pill');
      assert.equal(todoSec().querySelectorAll('article').length, 0, 'Todo starts collapsed');
      assert.equal(todoHdr().getAttribute('aria-expanded'), 'false');
      assert.equal(todoHdr().querySelector('.imp-tasks-section-label')?.textContent, 'Todo (6)');
      assert.equal(todoHdr().querySelector('.imp-tasks-stage-note')?.textContent, '· 2 ready, 4 waiting on deps');
      assert.equal(todoHdr().dataset['navKey'], 'pill:todo');
      assert.equal(todoSec().textContent.includes('expand'), false);

      // Keyboard j/k + Enter keeps cursor & focus anchored on header, then j enters first row.
      currentFakeDoc.activeElement = null;
      sendKey('j', 'KeyJ');
      assert.equal(currentFakeDoc.activeElement?.dataset['navKey'], 'task:t-rev-1');
      sendKey('j', 'KeyJ');
      assert.equal(currentFakeDoc.activeElement, appHdr());
      sendKey('Enter', 'Enter');
      assert.equal(appHdr().getAttribute('aria-expanded'), 'true');
      assert.equal(appHdr().querySelector('.imp-tasks-chevron')?.textContent, '▾');
      assert.equal(appSec().querySelectorAll('article').length, 3);
      assert.equal(appSec().querySelectorAll('.imp-tasks-batch-pill').length, 0);
      assert.equal(currentFakeDoc.activeElement, appHdr(), 'focus stays on Approved header');
      sendKey('j', 'KeyJ');
      assert.equal(currentFakeDoc.activeElement?.dataset['navKey'], 'task:t-a1', 'next j enters first approved row');
      sendKey('k', 'KeyK');
      sendKey('Enter', 'Enter');
      assert.equal(appHdr().getAttribute('aria-expanded'), 'false');
      assert.equal(appSec().querySelectorAll('article').length, 0);

      sendKey('j', 'KeyJ');
      assert.equal(currentFakeDoc.activeElement, todoHdr());
      sendKey('Enter', 'Enter');
      assert.equal(todoHdr().getAttribute('aria-expanded'), 'true');
      assert.equal(todoHdr().querySelector('.imp-tasks-stage-note'), null, 'expanded Todo drops collapsed summary');
      assert.equal(todoSec().querySelectorAll('article').length, 6);
      assert.equal(currentFakeDoc.activeElement, todoHdr(), 'focus stays on Todo header');
      sendKey('j', 'KeyJ');
      assert.equal(currentFakeDoc.activeElement?.dataset['navKey'], 'task:t-td-1', 'next j enters first todo row');
      sendKey('k', 'KeyK');
      sendKey('Enter', 'Enter');
      assert.equal(todoHdr().getAttribute('aria-expanded'), 'false');
      assert.equal(todoSec().querySelectorAll('article').length, 0);

      // 2. Partial and full Needs You promotion (plus disabled header clears nav/batch/cursor).
      listTasks = [tRev, mkApp('t-a1', decAtt), mkApp('t-a2'), mkApp('t-a3'), ...todos, mkTask({ id: 't-td-ny', title: 'Todo NY', status: 'todo', ...decAtt })];
      await board.refresh();
      assert.equal(appHdr().querySelector('.imp-tasks-section-label')?.textContent, 'Approved \u2192 Merge Train (3)');
      assert.equal(appHdr().querySelector('.imp-tasks-stage-note')?.textContent, '· 1 in Needs You · 2 awaiting close');
      assert.equal(todoHdr().querySelector('.imp-tasks-stage-note')?.textContent, '· 1 in Needs You · 2 ready, 4 waiting on deps');

      listTasks = [tRev, mkApp('t-a1', decAtt), mkTask({ id: 't-td-ny', title: 'Todo NY', status: 'todo', ...decAtt })];
      await board.refresh();
      assert.equal(appHdr().disabled, true);
      assert.equal(appHdr().querySelector('.imp-tasks-chevron')?.textContent, '·');
      assert.equal(appHdr().querySelector('.imp-tasks-stage-note')?.textContent, '· 1 in Needs You');
      assert.equal(appHdr().dataset['navKey'], undefined);
      assert.equal(appHdr().dataset['batchKey'], undefined);
      assert.equal(todoHdr().disabled, true);
      assert.equal(todoHdr().dataset['navKey'], undefined);
      assert.equal(todoHdr().dataset['cursor'], undefined, 'stale data-cursor cleared when navKey removed');

      // 3. Single active batch -> 1 disclosure, then 1 -> 2 multi-batch clears batchKey & cursor, 2 -> 1 restores focus.
      listTasks = [tRev, mkApp('t-a1'), mkApp('t-a2'), mkApp('t-a3'), ...todos];
      mergeTrain = {
        in_train_count: 3,
        unbatched_count: 1,
        batches: [{ batch_id: '83', phase: 'verifying', task_ids: ['t-a1', 't-a2'], count: 2, started_at_ms: now }],
      };
      await board.refresh();
      assert.equal(appSec().querySelectorAll('[aria-expanded]').length, 1);
      assert.equal(appSec().querySelectorAll('.imp-tasks-batch-pill').length, 0);
      assert.equal(appHdr().querySelector('.imp-tasks-stage-note')?.textContent, '· batch:83 \u00b7 2 verifying \u00b7 +1 queued');
      assert.equal(appHdr().dataset['batchKey'], 'batch:83');
      assert.equal(appHdr().dataset['navKey'], 'batch:batch:83');
      // Move cursor onto single-batch Approved header (from pill:todo -> k).
      sendKey('k', 'KeyK');
      assert.equal(appHdr().dataset['cursor'], 'true');

      // Transition 1 -> 2 batches + 1 unbatched (3 batch pills).
      mergeTrain = {
        in_train_count: 3,
        unbatched_count: 1,
        batches: [
          { batch_id: '83', phase: 'verifying', task_ids: ['t-a1'], count: 1, started_at_ms: now },
          { batch_id: '84', phase: 'promoting -> main', task_ids: ['t-a2'], count: 1, started_at_ms: now },
        ],
      };
      await board.refresh();
      assert.equal(appHdr().getAttribute('aria-expanded'), 'true', 'multi-batch header defaults open');
      assert.equal(appHdr().querySelector('.imp-tasks-chevron')?.textContent, '▾');
      assert.equal(appHdr().querySelector('.imp-tasks-stage-note'), null, 'open multi-batch omits summary note');
      assert.equal(appHdr().dataset['batchKey'], undefined, 'stale batchKey cleared on 1 -> 2');
      assert.equal(appHdr().dataset['navKey'], 'pill:approved');
      assert.equal(appHdr().dataset['cursor'], undefined, 'stale cursor cleared from header on 1 -> 2');
      const pills = appSec().querySelectorAll('.imp-tasks-batch-pill');
      assert.equal(pills.length, 3);
      assert.equal(pills[0]!.dataset['cursor'], 'true', 'cursor follows batch:83 pill');
      assert.equal(pills[0]!.getAttribute('aria-expanded'), 'false');

      // Expand batch:83, focus its pill, drop to 1 batch -> focus restores to single-batch header.
      pills[0]!.focus();
      pills[0]!.click();
      assert.equal(appSec().querySelectorAll('article').length, 1);
      mergeTrain = {
        in_train_count: 2,
        unbatched_count: 0,
        batches: [{ batch_id: '83', phase: 'verifying', task_ids: ['t-a1', 't-a2'], count: 2, started_at_ms: now }],
      };
      listTasks = [tRev, mkApp('t-a1'), mkApp('t-a2'), ...todos];
      await board.refresh();
      assert.equal(currentFakeDoc.activeElement, appHdr(), '2 -> 1 restores focus to header via data-nav-key');
      assert.equal(appHdr().getAttribute('aria-expanded'), 'true');
      assert.equal(appSec().querySelectorAll('article').length, 2);

      // Back to 2 batches + 1 unbatched; collapse stage header -> hides pills & stays collapsed on 2 -> 1.
      listTasks = [tRev, mkApp('t-a1'), mkApp('t-a2'), mkApp('t-a3'), ...todos];
      mergeTrain = {
        in_train_count: 3,
        unbatched_count: 1,
        batches: [
          { batch_id: '83', phase: 'verifying', task_ids: ['t-a1'], count: 1, started_at_ms: now },
          { batch_id: '84', phase: 'promoting -> main', task_ids: ['t-a2'], count: 1, started_at_ms: now },
        ],
      };
      await board.refresh();
      appHdr().click();
      assert.equal(appHdr().getAttribute('aria-expanded'), 'false');
      assert.equal(appHdr().querySelector('.imp-tasks-chevron')?.textContent, '▸');
      assert.equal(appHdr().querySelector('.imp-tasks-stage-note')?.textContent, '· 2 batches · +1 queued');
      assert.equal(appSec().querySelectorAll('.imp-tasks-batch-pill').length, 0, 'collapsed multi-batch hides pills');
      assert.equal(appSec().querySelectorAll('article').length, 0);

      listTasks = [tRev, mkApp('t-a1'), ...todos];
      mergeTrain = {
        in_train_count: 1,
        unbatched_count: 0,
        batches: [{ batch_id: '83', phase: 'verifying', task_ids: ['t-a1'], count: 1, started_at_ms: now }],
      };
      await board.refresh();
      assert.equal(appHdr().getAttribute('aria-expanded'), 'false', 'stays collapsed when dropping 2 -> 1');
      assert.equal(appSec().querySelectorAll('article').length, 0);

      // Clicking single-batch header reopens even after prior multi-batch collapse.
      appHdr().click();
      assert.equal(appHdr().getAttribute('aria-expanded'), 'true');
      assert.equal(appSec().querySelectorAll('article').length, 1);

      // 4. Auto-expand from collapsed multi-batch: filters, focus=batch, PageSearchSource, and empty-strip link.
      listTasks = [tRev, mkApp('t-a1'), mkApp('t-a2'), ...todos];
      mergeTrain = {
        in_train_count: 2,
        unbatched_count: 0,
        batches: [
          { batch_id: '83', phase: 'verifying', task_ids: ['t-a1'], count: 1, started_at_ms: now },
          { batch_id: '84', phase: 'queued', task_ids: ['t-a2'], count: 1, started_at_ms: now },
        ],
      };
      await board.refresh();
      appHdr().click();
      assert.equal(appHdr().querySelector('.imp-tasks-stage-note')?.textContent, '· 2 batches');
      assert.equal(appSec().querySelectorAll('.imp-tasks-batch-pill').length, 0);

      for (const patch of [
        { status: 'approved' },
        { filter: 'stage:merge_train' },
        { focus: 'batch:84' },
      ] as const) {
        paramsSig.value = { view: 'tasks', tab: 'global', ...patch };
        assert.equal(appHdr().getAttribute('aria-expanded'), 'true', `auto-expands for ${JSON.stringify(patch)}`);
        assert.ok(appSec().querySelectorAll('article').length >= 1, `shows rows for ${JSON.stringify(patch)}`);
      }
      paramsSig.value = { view: 'tasks', tab: 'global', status: 'todo' };
      assert.equal(todoHdr().getAttribute('aria-expanded'), 'true');
      assert.equal(todoSec().querySelectorAll('article').length, 6);
      paramsSig.value = { view: 'tasks', tab: 'global', filter: 'stage:queued' };
      assert.equal(todoHdr().getAttribute('aria-expanded'), 'true');
      paramsSig.value = { view: 'tasks', tab: 'global' };
      assert.equal(appHdr().getAttribute('aria-expanded'), 'false', 'returns collapsed once explicit filter clears');

      // PageSearchSource reveals already-expanded batch:83 task hidden inside collapsed multi-batch stage.
      const shell = hostEl.querySelector('.imp-tasks-shell')!;
      const src = omniHelpers.findPageSearch(shell as unknown as Element)!;
      const hitA1 = src.getItems().find((it) => it.id === 'item:t-a1')!;
      const elA1 = await hitA1.resolveTarget!() as unknown as FakeElement;
      assert.equal(elA1.dataset['taskId'], 't-a1');
      assert.equal(appHdr().getAttribute('aria-expanded'), 'true');

      // Re-collapse and click empty-strip "2 in merge train" -> expands stage and all batches.
      appHdr().click();
      assert.equal(appSec().querySelectorAll('.imp-tasks-batch-pill').length, 0);
      const stripLinks = hostEl.querySelector('[data-part="needs-you-empty"]')!.querySelectorAll('.imp-tasks-strip-link');
      const trainLink = stripLinks.find((b) => b.textContent.includes('merge train'))!;
      trainLink.click();
      assert.equal(appHdr().getAttribute('aria-expanded'), 'true');
      assert.equal(appSec().querySelectorAll('article').length, 2);
    } finally {
      board.dispose();
      ac.abort();
      hostEl.remove();
    }

    // 5. Flywheel disabled (merge_train: null): domain-neutral single Approved header.
    const soloHost = currentFakeDoc.createElement('div');
    currentFakeDoc.body.appendChild(soloHost);
    const soloCtx = makeCtx({ view: 'tasks', tab: 'global' });
    const soloBoard = tasksMod.mountTasksBoard(soloHost as unknown as HTMLElement, soloCtx.ctx, {
      client: {
        fetch: async () => new Response(JSON.stringify({
          ok: true, store_id: 'default', tasks: [mkApp('t-s1'), mkApp('t-s2')], total: 2,
          next_cursor_ts: null, next_cursor_id: null, proposals: [], merge_train: null, dag_epoch: 1,
        }), { status: 200, headers: { 'content-type': 'application/json' } }),
      },
    });
    try {
      await new Promise((r) => setTimeout(r, 25));
      const sec = soloHost.querySelector('[data-stage="approved"]')!;
      const hdr = sec.querySelector('.imp-tasks-stage-toggle')!;
      assert.equal(sec.querySelectorAll('[aria-expanded]').length, 1);
      assert.equal(sec.querySelectorAll('.imp-tasks-batch-pill').length, 0);
      assert.equal(hdr.querySelector('.imp-tasks-section-label')?.textContent, 'Approved (2)');
      assert.equal(hdr.querySelector('.imp-tasks-stage-note')?.textContent, '· awaiting close');
      hdr.click();
      assert.equal(hdr.getAttribute('aria-expanded'), 'true');
      assert.equal(sec.querySelectorAll('article').length, 2);
    } finally {
      soloBoard.dispose();
      soloCtx.ac.abort();
      soloHost.remove();
    }
  });
});
