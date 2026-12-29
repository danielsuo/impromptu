// Focused unit tests for consistent, sanitized markdown rendering & CSS contract in packages/tasks/ui.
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

class FakeEvent {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  readonly detail: unknown;
  key = '';
  button: number | undefined;
  metaKey = false;
  ctrlKey = false;
  shiftKey = false;
  altKey = false;
  target: FakeNode | null = null;
  currentTarget: FakeNode | null = null;
  defaultPrevented = false;
  propagationStopped = false;
  constructor(type: string, init: Record<string, unknown> = {}) {
    this.type = type;
    this.bubbles = Boolean(init['bubbles']);
    this.cancelable = Boolean(init['cancelable']);
    this.detail = init['detail'];
    if (typeof init['key'] === 'string') this.key = init['key'];
    if (typeof init['button'] === 'number') this.button = init['button'];
    this.metaKey = Boolean(init['metaKey']);
    this.ctrlKey = Boolean(init['ctrlKey']);
    this.shiftKey = Boolean(init['shiftKey']);
    this.altKey = Boolean(init['altKey']);
  }
  preventDefault(): void {
    if (this.cancelable) this.defaultPrevented = true;
  }
  stopPropagation(): void {
    this.propagationStopped = true;
  }
  stopImmediatePropagation(): void {
    this.propagationStopped = true;
  }
}

class FakeClassList {
  private readonly host: FakeNode;
  constructor(host: FakeNode) {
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

const ceRegistry = new Map<string, new () => FakeNode>();

function notifyLifecycle(node: FakeNode, connected: boolean): void {
  if (node.nodeType !== 1) return;
  // Drive real <imp-markdown> lifecycle; keep sibling UI controls lightweight stubs.
  if (node.tagName === 'IMP-MARKDOWN') {
    const fn = connected ? node.connectedCallback : node.disconnectedCallback;
    if (typeof fn === 'function') fn.call(node);
  }
  for (const c of [...node.childNodes]) notifyLifecycle(c, connected);
}

class FakeNode {
  nodeType = 1;
  tagName: string;
  ownerDocument: FakeDocument;
  parentNode: FakeNode | null = null;
  childNodes: FakeNode[] = [];
  className = '';
  id = '';
  classList = new FakeClassList(this);
  style: Record<string, string> & {
    setProperty: (k: string, v: string) => void;
    removeProperty: (k: string) => void;
    getPropertyValue: (k: string) => string;
  } = Object.assign(
    {},
    {
      setProperty(this: Record<string, string>, k: string, v: string) { this[k] = v; },
      removeProperty(this: Record<string, string>, k: string) { delete this[k]; },
      getPropertyValue(this: Record<string, string>, k: string) { return this[k] ?? ''; },
    },
  );
  dataset: Record<string, string> = {};
  attrs = new Map<string, string>();
  listeners = new Map<string, ((ev: FakeEvent) => void)[]>();
  hidden = false;
  disabled = false;
  checked = false;
  indeterminate = false;
  selected = false;
  required = false;
  tabIndex = 0;
  type = '';
  rows = 0;
  placeholder = '';
  title = '';
  alt = '';
  target = '';
  rel = '';
  open = false;
  scrollTop = 0;
  variant = '';
  size = '';
  tone = '';
  tabs: unknown[] = [];
  declare connectedCallback?: () => void;
  declare disconnectedCallback?: () => void;
  private _text = '';
  private _value = '';

  constructor(tag = 'div', doc?: FakeDocument, nodeType = 1) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc ?? currentDoc;
    this.nodeType = nodeType;
  }
  get parentElement(): FakeNode | null { return this.parentNode; }
  get children(): FakeNode[] { return this.childNodes.filter((c) => c.nodeType === 1); }
  get firstElementChild(): FakeNode | null { return this.children[0] ?? null; }
  get firstChild(): FakeNode | null { return this.childNodes[0] ?? null; }
  get isConnected(): boolean {
    let cur: FakeNode | null = this;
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
    const wasConn = this.isConnected;
    for (const c of this.childNodes) {
      c.parentNode = null;
      if (wasConn) notifyLifecycle(c, false);
    }
    this._text = v ?? '';
    this.childNodes = [];
  }
  get value(): string { return this._value; }
  set value(v: string) { this._value = v ?? ''; }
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
  insertBefore(node: FakeNode, ref: FakeNode | null): FakeNode {
    if (node.parentNode) node.parentNode.removeChild(node);
    node.parentNode = this;
    const idx = ref ? this.childNodes.indexOf(ref) : -1;
    if (idx >= 0) this.childNodes.splice(idx, 0, node);
    else this.childNodes.push(node);
    if (this.isConnected) notifyLifecycle(node, true);
    return node;
  }
  appendChild(node: FakeNode): FakeNode {
    return this.insertBefore(node, null);
  }
  removeChild(node: FakeNode): FakeNode {
    const idx = this.childNodes.indexOf(node);
    if (idx >= 0) {
      const wasConn = this.isConnected;
      this.childNodes.splice(idx, 1);
      node.parentNode = null;
      if (wasConn) notifyLifecycle(node, false);
    }
    return node;
  }
  append(...nodes: FakeNode[]): void {
    for (const n of nodes) this.appendChild(n);
  }
  replaceChildren(...nodes: FakeNode[]): void {
    const wasConn = this.isConnected;
    for (const c of this.childNodes) {
      c.parentNode = null;
      if (wasConn) notifyLifecycle(c, false);
    }
    this.childNodes = [];
    this._text = '';
    for (const n of nodes) this.appendChild(n);
  }
  remove(): void { this.parentNode?.removeChild(this); }
  addEventListener(type: string, fn: (ev: FakeEvent) => void): void {
    const arr = this.listeners.get(type) ?? [];
    arr.push(fn);
    this.listeners.set(type, arr);
  }
  removeEventListener(type: string, fn: (ev: FakeEvent) => void): void {
    const arr = this.listeners.get(type);
    if (!arr) return;
    const idx = arr.indexOf(fn);
    if (idx >= 0) arr.splice(idx, 1);
  }
  dispatchEvent(ev: FakeEvent): boolean {
    if (!ev.target) ev.target = this;
    let cur: FakeNode | null = this;
    while (cur) {
      ev.currentTarget = cur;
      for (const fn of [...(cur.listeners.get(ev.type) ?? [])]) fn(ev);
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
  focus(): void { this.ownerDocument.activeElement = this; }
  blur(): void { if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = null; }
  contains(other: FakeNode | null): boolean {
    let cur = other;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  matches(sel: string): boolean {
    if (this.nodeType !== 1) return false;
    if (sel.startsWith('.')) return this.classList.contains(sel.slice(1));
    const attrM = /^\[([^=\]]+)(?:="([^"]*)")?\]$/.exec(sel);
    if (attrM) {
      const val = this.getAttribute(attrM[1]!);
      return attrM[2] !== undefined ? val === attrM[2] : this.hasAttribute(attrM[1]!);
    }
    return this.tagName.toLowerCase() === sel.toLowerCase();
  }
  closest(sel: string): FakeNode | null {
    let cur: FakeNode | null = this;
    while (cur) {
      if (cur.matches(sel)) return cur;
      cur = cur.parentNode;
    }
    return null;
  }
  querySelectorAll(sel: string): FakeNode[] {
    const out: FakeNode[] = [];
    const walk = (n: FakeNode): void => {
      for (const c of n.childNodes) {
        if (c.matches(sel)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeNode | null {
    return this.querySelectorAll(sel)[0] ?? null;
  }
}

class FakeDocument {
  activeElement: FakeNode | null = null;
  readonly documentElement: FakeNode;
  readonly body: FakeNode;
  readonly defaultView = null;
  constructor() {
    this.documentElement = new FakeNode('html', this);
    this.body = new FakeNode('body', this);
    this.documentElement.appendChild(this.body);
  }
  createElement(tag: string): FakeNode {
    const low = tag.toLowerCase();
    const Ctor = low === 'imp-markdown' ? ceRegistry.get(low) : undefined;
    const el = Ctor ? new Ctor() : new FakeNode(low, this, 1);
    el.tagName = low.toUpperCase();
    el.ownerDocument = this;
    return el;
  }
  createElementNS(_ns: string, tag: string): FakeNode {
    return this.createElement(tag);
  }
  createTextNode(text: string): FakeNode {
    const n = new FakeNode('#text', this, 3);
    n.textContent = text;
    return n;
  }
  addEventListener(): void {}
  removeEventListener(): void {}
}

const currentDoc = new FakeDocument();
Object.assign(globalThis, {
  document: currentDoc,
  HTMLElement: FakeNode,
  Element: FakeNode,
  Node: FakeNode,
  CustomEvent: FakeEvent,
  Event: FakeEvent,
  customElements: {
    get: (tag: string) => ceRegistry.get(tag),
    define: (tag: string, ctor: new () => FakeNode) => { ceRegistry.set(tag, ctor); },
  },
});

const [reactive, tasksMod] = await Promise.all([
  import('@imp/core/reactive'),
  import('../index.ts'),
]);

function makeCtx(initParams: Record<string, unknown> = {}) {
  const ac = new AbortController();
  let cur = initParams;
  const subs = new Set<(v: Record<string, unknown>) => void>();
  const paramsSig = {
    get value() { return cur; },
    set value(next: Record<string, unknown>) { cur = next; for (const fn of [...subs]) fn(cur); },
    peek: () => cur,
    subscribe: (fn: (v: Record<string, unknown>) => void) => { subs.add(fn); return () => { subs.delete(fn); }; },
  };
  const syncSig = reactive.signal({ state: 'live' as const, lastSeq: 1, pendingOps: 0, storeId: 'default', lastError: null });
  const dispatches: { cmd: string; args?: Record<string, unknown> }[] = [];
  const ctx = {
    paneId: 'pane:tasks',
    params: paramsSig,
    state: { sync: syncSig } as unknown as import('@imp/core/mount').UiState,
    theme: reactive.signal({
      id: 'terminal-one-dark', scheme: 'dark' as const, contrast: 'normal' as const,
      density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false,
    }),
    owner: { id: 'tasks', onError: () => {} },
    signal: ac.signal,
    registerCommand: () => {},
    dispatch: async (cmd: string, args?: Record<string, unknown>) => {
      dispatches.push({ cmd, ...(args ? { args } : {}) });
      return { ok: true, value: undefined } as never;
    },
  };
  return { ctx: ctx as unknown as import('@imp/core/widgets').WidgetContext, ac, paramsSig, dispatches };
}

function mountHost(): FakeNode {
  const host = currentDoc.createElement('div');
  currentDoc.body.appendChild(host);
  return host;
}

describe('packages/tasks/ui markdown rendering & uniform typography contract', () => {
  it('1. normalizes double-escaped markdown while preserving inline code escapes, real newlines, and Windows paths', () => {
    const doubleEscaped =
      'Regression in `rpc_server.rs`:\\n\\n```text\\nfiles_over_limit: 20 [REGRESSED]\\ncalled `unwrap()` on \\"denied\\"\\n```\\n\\n### Scope\\n- Keep `\\n` literal inside code\\n- Tag `to=[\\"role:reviewer\\", \\"role:lead\\"]`';
    const norm = tasksMod.normalizeTaskMarkdown(doubleEscaped);
    assert.equal(
      norm,
      [
        'Regression in `rpc_server.rs`:',
        '',
        '```text',
        'files_over_limit: 20 [REGRESSED]',
        'called `unwrap()` on "denied"',
        '```',
        '',
        '### Scope',
        '- Keep `\\n` literal inside code',
        '- Tag `to=["role:reviewer", "role:lead"]`',
      ].join('\n'),
    );

    // Preserves literal `\n` in inline code, Windows paths, real multiline text, and mixed quotes.
    assert.equal(tasksMod.normalizeTaskMarkdown('Audit escaped `\\n` in descriptions'), 'Audit escaped `\\n` in descriptions');
    assert.equal(tasksMod.normalizeTaskMarkdown('Open C:\\new\\Notes.txt'), 'Open C:\\new\\Notes.txt');
    assert.equal(tasksMod.normalizeTaskMarkdown('See \\n here'), 'See \\n here');
    assert.equal(tasksMod.normalizeTaskMarkdown('Real line\nKeep \\n literal'), 'Real line\nKeep \\n literal');
    assert.equal(tasksMod.normalizeTaskMarkdown('Line A\r\nLine B'), 'Line A\nLine B');
    assert.equal(tasksMod.normalizeTaskMarkdown('Say "hi"\\n\\nKeep \\"escaped\\"'), 'Say "hi"\n\nKeep \\"escaped\\"');
    assert.equal(tasksMod.normalizeTaskMarkdown('Keep \\\\n\\n\\nNext'), 'Keep \\n\n\nNext');
    assert.equal(tasksMod.normalizeTaskMarkdown('Note:\\n> Quoted line'), 'Note:\n> Quoted line');
    assert.equal(tasksMod.normalizeTaskMarkdown('First sentence.\\r\\nSecond sentence.'), 'First sentence.\nSecond sentence.');

    // Inline flattening removes block markers/fences/newlines without losing inline formatting.
    assert.equal(
      tasksMod.normalizeTaskInlineMarkdown('## Heading `x`\\n> **Bold** note\\n- *item*\\n---\\n```sh\\necho ok\\n```'),
      'Heading `x` **Bold** note *item* `echo ok`',
    );
    assert.equal(tasksMod.normalizeTaskInlineMarkdown('`Parent` / '), '`Parent` / ');
    assert.equal(
      tasksMod.formatTaskMarkdownList(['[x] Done `a`', '- [~] Active\n  detail', '[ ] Todo']),
      '- [x] Done `a`\n- [~] Active\n    detail\n- [ ] Todo',
    );
  });

  it('2. sanitizes XSS payloads, unsafe URLs, and inline images, and strips links inside action buttons', () => {
    const inlineHost = mountHost();
    tasksMod.setTaskInlineMarkdown(
      inlineHost as unknown as HTMLElement,
      '<b>raw</b> <script>alert(1)</script> [bad](javascript:alert(1)) [ok](https://example.com/x) ![pic](/a.png) [![badge](/b.png)](https://example.com/y) `code` **bold** *em* ~~old~~',
    );
    assert.equal(inlineHost.querySelectorAll('script').length, 0);
    assert.equal(inlineHost.querySelectorAll('b').length, 0);
    assert.equal(inlineHost.querySelectorAll('img').length, 0, 'inline surfaces replace images with alt text');
    assert.ok(inlineHost.textContent.includes('<script>alert(1)</script>'));
    assert.ok(inlineHost.textContent.includes('pic'));
    assert.ok(inlineHost.textContent.includes('badge'));
    assert.deepEqual(
      inlineHost.querySelectorAll('a').map((a) => a.getAttribute('href')),
      ['https://example.com/x', 'https://example.com/y'],
    );
    assert.equal(inlineHost.querySelector('code')?.textContent, 'code');
    assert.equal(inlineHost.querySelector('strong')?.textContent, 'bold');
    assert.equal(inlineHost.querySelector('em')?.textContent, 'em');
    assert.equal(inlineHost.querySelector('del')?.textContent, 'old');

    const noLinkHost = mountHost();
    tasksMod.setTaskInlineMarkdown(
      noLinkHost as unknown as HTMLElement,
      'Pick `opt-a` ([docs](https://example.com)) for @worker-1',
      { allowLinks: false },
    );
    assert.equal(noLinkHost.querySelectorAll('a').length, 0);
    assert.equal(noLinkHost.querySelector('code')?.textContent, 'opt-a');
    assert.equal(noLinkHost.querySelector('.imp-tasks-md-link-text')?.textContent, 'docs');

    const blockHost = mountHost();
    tasksMod.setTaskBlockMarkdown(
      blockHost as unknown as HTMLElement,
      '<img src=x onerror=alert(1)>\n\n[evil](data:text/html,hi)\n\n| Col |\n| --- |\n| @worker-1 |',
    );
    assert.equal(blockHost.querySelectorAll('img').length, 0);
    assert.deepEqual(
      blockHost.querySelectorAll('a').map((a) => a.getAttribute('href')),
      ['/?view=agents&agent=worker-1'],
    );
    // In-place table update inside <imp-markdown> re-hydrates mentions in the new <table>.
    tasksMod.setTaskBlockMarkdown(
      blockHost as unknown as HTMLElement,
      '<img src=x onerror=alert(1)>\n\n[evil](data:text/html,hi)\n\n| Col |\n| --- |\n| @worker-2 |',
    );
    assert.deepEqual(
      blockHost.querySelectorAll('a').map((a) => a.getAttribute('href')),
      ['/?view=agents&agent=worker-2'],
    );

    inlineHost.remove();
    noLinkHost.remove();
    blockHost.remove();
  });

  it('3. renders markdown across every Tasks board field, isolates link/@mention clicks, and preserves DOM/scroll on SSE', async () => {
    const now = 1_700_000_000_000;
    let activeForm = 'Reviewing with @pm-01a29bbc (1/2)';
    const makeTasks = () => [
      {
        id: 't-root',
        title: 'Epic `core/api` **v2**',
        summary: '## Summary\\nKeep `foo` *fast*',
        status: 'in_progress',
        priority: 1,
        is_container: true,
        children_ids: ['t-child'],
        tags: ['area:ui'],
        updated_at: now,
        rollup: {
          direct_counts: { needs_decision: 1 },
          leaf_counts: { needs_decision: 1 },
          leaf_done: 0,
          leaf_total: 1,
          active_leaves: 1,
          live: true,
          own_decision: false,
          descendant_decisions: 1,
          frontier: [
            { id: 't-child', title: 'Split `rpc.rs`', status: 'needs_decision', active_form: 'Running `doctor.sh`' },
          ],
        },
      },
      {
        id: 't-child',
        parent_id: 't-root',
        title: 'Split `rpc.rs` for @lead-f-12ab ([spec](https://example.com/spec))',
        active_form: activeForm,
        status: 'needs_decision',
        priority: 0,
        tags: ['area:ui'],
        updated_at: now,
        depends_on: ['t-dep'],
        prerequisites: [{ id: 't-dep', exists: true, title: 'Land `auth.rs` [ref](https://example.com/r)', status: 'in_progress', resolved: false }],
        waiting_on: [{ kind: 'human', target: 'alice', since_ms: now }],
        decision: {
          id: 'd-1',
          kind: 'choice',
          question: 'Pick **one**:\\n- Use `auth.rs`\\n- Ask @alice',
          options: ['Use `auth.rs`', 'Keep **flat**'],
          requested_by: 'worker-1',
          requested_at_ms: now,
        },
      },
      {
        id: 't-dep',
        title: 'Land `auth.rs`',
        active_form: activeForm,
        status: 'in_progress',
        priority: 2,
        updated_at: now,
      },
    ];
    const proposals = [
      {
        id: 'p-1',
        title: 'Group `tasks` **UI**',
        rule: 'area',
        score: 0.9,
        area: 'ui',
        member_ids: ['t-dep'],
        members: [{ id: 't-dep', exists: true, title: 'Land `auth.rs`', status: 'in_progress' }],
        updated_at: now,
        node_version: 1,
      },
    ];
    const makePipeline = () => ({
      window: '24h',
      source: 'all',
      executor: 'all',
      now_ms: now,
      warming: false,
      truncated: false,
      control_endpoint: '/api/tasks/pipeline/control',
      capabilities: {
        dispatch_control: false,
        train_control: false,
        swarm_enabled: false,
        flywheel_enabled: false,
        flywheel_running: false,
      },
      summary: {
        active_wip: 1,
        queued: 1,
        ready: 0,
        dag_waiting: 0,
        attention_blocked: 1,
        stopped: 0,
        oldest_ready_age_ms: null,
        working: 1,
        in_review: 0,
        in_flight: 1,
        workers_active: 1,
        workers_max: null,
        reviewers_active: 0,
        approved: 0,
        approved_in_batch: 0,
        approved_waiting_batch: 0,
        submitted: 0,
        promoting_target_tip: null,
        live_promoted_rev: null,
        landed_in_window: 0,
        landed_today: 0,
        landed_last_1h: 0,
        closed_no_change_in_window: 0,
        changes_per_hr: null,
        rolling_changes_per_hr: null,
        bottleneck_stage: null,
        bottleneck_reason: null,
        cycle_sample_count: 0,
        median_cycle_ms: null,
        p90_cycle_ms: null,
      },
      stages: [
        { id: 'queued', label: 'Queued', count: 1, sample_count: 0 },
        { id: 'working', label: 'Working', count: 1, sample_count: 0 },
        { id: 'in_review', label: 'In Review', count: 0, sample_count: 0 },
        { id: 'approved', label: 'Approved', count: 0, sample_count: 0 },
        { id: 'submitted', label: 'Promoting', count: 0, sample_count: 0 },
        { id: 'landed', label: 'Landed', count: 0, sample_count: 0 },
      ],
      lane_health: { circuit_breaker: null, submit_lane: null, promote_lane: null, merge_train: null },
      items: [
        {
          id: 't-child',
          title: 'Split `rpc.rs` for @lead-f-12ab ([spec](https://example.com/spec))',
          owner: null,
          executor_id: 'default',
          executor_label: 'Default',
          source_id: 'tasks',
          source_label: 'Tasks',
          stage: 'queued',
          stage_label: 'Queued',
          raw_status: 'needs_decision',
          priority: 0,
          stage_age_ms: 1000,
          queued_bucket: 'attention_blocked',
          dispatch_parked: false,
          conflict_peeled: false,
          blocks_count: 0,
          tags: ['area:ui'],
        },
        {
          id: 't-dep',
          title: 'Land `auth.rs` [ref](https://example.com/r)',
          owner: 'worker-1',
          executor_id: 'worker-1',
          executor_label: 'worker-1',
          source_id: 'tasks',
          source_label: 'Tasks',
          stage: 'working',
          stage_label: 'Working',
          raw_status: 'in_progress',
          priority: 2,
          stage_age_ms: 2000,
          queued_bucket: null,
          dispatch_parked: false,
          conflict_peeled: false,
          blocks_count: 1,
          tags: ['area:ui'],
        },
      ],
      items_total: 2,
      items_truncated: false,
      sources: [],
      executors: [],
      pressure_buckets: [],
      throughput_buckets: [],
    });
    const client = {
      fetch: async (input: RequestInfo | URL) => {
        const url = String(input);
        if (url.includes('/api/tasks/summary')) {
          return new Response(JSON.stringify({
            ok: true, count: 2, hidden: false, preset: 'needs_decision', tone: 'warn', cap: 99,
            attention_count: 1, proposal_count: 1, pending_tool_access_count: 0,
            needs_you_counts: { decision: 1, review: 0, triage: 1, stalled: 0 },
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        if (url.includes('/api/tasks/pipeline')) {
          return new Response(JSON.stringify(makePipeline()), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({
          ok: true, store_id: 'default', tasks: makeTasks(), total: 3,
          next_cursor_ts: null, next_cursor_id: null, proposals, dag_epoch: 1,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };

    const navs: Record<string, unknown>[] = [];
    const host = mountHost();
    const { ctx, ac, paramsSig } = makeCtx({ tab: 'pipeline' });
    const board = tasksMod.mountTasksBoard(host as unknown as HTMLElement, ctx, {
      client,
      getViewerUserName: () => 'alice',
      navigate: (next) => navs.push({ ...next }),
    });
    await board.refresh();

    // Attention card in Pipeline Needs You strip: parent crumb, title (mention + link -> span[role=button]), prompt, options.
    const nySec = host.querySelector('[data-part="needs-you"]')!;
    assert.ok(nySec, 'Needs You strip mounted above Pipeline');
    const attnCard = nySec.querySelector('[data-task-id="t-child"]')!;
    assert.equal(attnCard.querySelector('.imp-tasks-card-parent')?.querySelector('code')?.textContent, 'core/api');
    const titleCtl = attnCard.querySelector('.imp-tasks-card-title-btn')!;
    assert.equal(titleCtl.tagName, 'SPAN');
    assert.equal(titleCtl.getAttribute('role'), 'button');
    assert.equal(titleCtl.querySelector('code')?.textContent, 'rpc.rs');
    assert.equal(titleCtl.textContent.includes('`'), false);

    const cardHits: string[] = [];
    attnCard.addEventListener('click', () => cardHits.push('click'));
    attnCard.addEventListener('pointerdown', () => cardHits.push('pointerdown'));
    const titleAnchors = titleCtl.querySelectorAll('a');
    assert.deepEqual(titleAnchors.map((a) => a.getAttribute('href')), [
      '/?view=agents&agent=lead-f-12ab',
      'https://example.com/spec',
    ]);
    titleAnchors[0]!.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, cancelable: true }));
    titleAnchors[0]!.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, button: 0 }));
    titleAnchors[1]!.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, button: 0 }));
    assert.deepEqual(cardHits, [], 'link and @mention clicks must not bubble to card/title');
    assert.deepEqual(navs, [{ view: 'agents', agent: 'lead-f-12ab', human: '', focus: '' }]);

    const promptMd = attnCard.querySelector('.imp-tasks-card-prompt')!.querySelector('.imp-tasks-md')!;
    assert.equal(promptMd.querySelectorAll('li').length, 2);
    assert.equal(promptMd.querySelector('code')?.textContent, 'auth.rs');
    assert.equal(promptMd.querySelector('a')?.getAttribute('href'), '/?view=agents&human=alice');

    const optBtn = attnCard.querySelector('.imp-tasks-options-row')!.querySelector('imp-button')!;
    assert.equal(optBtn.querySelector('.imp-tasks-btn-label')?.querySelector('code')?.textContent, 'auth.rs');
    assert.equal(optBtn.querySelectorAll('a').length, 0);

    // Proposal card title + member button.
    const propCard = host.querySelector('[data-proposal-id="p-1"]')!;
    assert.equal(propCard.querySelector('.imp-tasks-proposal-title')?.querySelector('code')?.textContent, 'tasks');
    assert.equal(propCard.querySelector('.imp-tasks-chip-row')?.querySelector('code')?.textContent, 'auth.rs');

    // Pipeline tab: item row inline markdown (plain button, zero nested <a>) & SSE stability.
    const depRow = host.querySelector('[data-pipeline-item="t-dep"]')!;
    assert.equal(depRow.tagName, 'BUTTON');
    assert.equal(depRow.getAttribute('data-task-id'), 't-dep');
    assert.equal(depRow.querySelector('.tp-item-title')?.querySelector('code')?.textContent, 'auth.rs');
    assert.equal(depRow.querySelectorAll('a').length, 0, 'zero nested <a> inside .tp-item-row button');

    const scrollEl = host.querySelector('.imp-tasks-scroll')!;
    const contentEl = host.querySelector('.imp-tasks-content')!;
    const origContentReplace = contentEl.replaceChildren.bind(contentEl);
    contentEl.replaceChildren = (...nodes: FakeNode[]) => {
      origContentReplace(...nodes);
      scrollEl.scrollTop = 0;
    };
    scrollEl.scrollTop = 240;
    const secBefore = host.querySelector('[data-part="needs-you"]')!;
    const subAnchorBefore = attnCard.querySelector('.imp-tasks-card-prompt')!.querySelector('a')!;
    await board.refresh();
    assert.equal(host.querySelector('[data-part="needs-you"]'), secBefore, 'unchanged SSE keeps Needs You section DOM');
    assert.equal(host.querySelector('[data-pipeline-item="t-dep"]'), depRow, 'unchanged SSE keeps pipeline row DOM');
    activeForm = 'Reviewing with @pm-01a29bbc (2/2)';
    await board.refresh();
    assert.equal(host.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-child"]'), attnCard, 'text-only SSE keeps Needs You card DOM');
    assert.equal(attnCard.querySelector('.imp-tasks-card-prompt')!.querySelector('a'), subAnchorBefore, 'keeps @mention <a>');
    assert.equal(host.querySelector('[data-pipeline-item="t-dep"]'), depRow, 'text-only SSE keeps pipeline row DOM');
    assert.equal(scrollEl.scrollTop, 240, 'preserves board scrollTop on same-view refresh');

    // Filtered Pipeline view: Needs You ancestor trail + prereq chip (no nested <a>) & filtered .tp-item-row (no nested <a>).
    paramsSig.value = { tab: 'pipeline', scope: 'area:ui', q: 'Split' };
    const filteredCard = host.querySelector('[data-part="needs-you"]')!.querySelector('[data-task-id="t-child"]')!;
    assert.equal(filteredCard.querySelector('.imp-tasks-card-parent')?.querySelector('code')?.textContent, 'core/api');
    const depChip = filteredCard.querySelector('.imp-tasks-dep-chip')!;
    assert.equal(depChip.querySelector('code')?.textContent, 'auth.rs');
    assert.equal(depChip.querySelectorAll('a').length, 0);
    const filteredPipeRow = host.querySelector('[data-pipeline-item="t-child"]')!;
    assert.equal(filteredPipeRow.querySelector('.tp-item-title')?.querySelector('code')?.textContent, 'rpc.rs');
    assert.equal(filteredPipeRow.querySelectorAll('a').length, 0, 'zero nested <a> inside filtered .tp-item-row');
    assert.equal(host.querySelector('[data-pipeline-item="t-dep"]'), null, 'non-matching item filtered out');

    // Explore focused task (`Task Compass`): breadcrumb, title, summary, and neighbor row inline markdown (no nested <a>).
    paramsSig.value = { tab: 'explore', focus: 't-root' };
    await board.refresh();
    assert.equal(host.querySelector('.imp-tasks-breadcrumbs')?.querySelector('code')?.textContent, 'core/api');
    const compassEl = host.querySelector('[data-part="task-compass"]')!;
    assert.ok(compassEl, 'Task Compass rendered for focus=t-root');
    assert.equal(compassEl.querySelector('.imp-tasks-focus-title')?.querySelector('code')?.textContent, 'core/api');
    const rootSub = compassEl.querySelector('.imp-tasks-card-sub')!;
    assert.equal(rootSub.textContent, 'Summary Keep foo fast');
    assert.equal(rootSub.querySelector('code')?.textContent, 'foo');
    assert.equal(rootSub.querySelector('em')?.textContent, 'fast');
    const compassNbr = compassEl.querySelector('.imp-tasks-compass-neighbor-btn')!;
    assert.equal(compassNbr.querySelector('code')?.textContent, 'rpc.rs');
    assert.equal(compassNbr.querySelectorAll('a').length, 0, 'zero nested <a> inside compass neighbor button');

    // Unfocused Map territory header also renders inline markdown with zero nested <a>.
    paramsSig.value = { tab: 'explore', focus: '' };
    await board.refresh();
    const wsCard = host.querySelector('[data-workstream-id="t-root"]')!;
    const wsHead = wsCard.querySelector('.imp-tasks-ws-head')!;
    assert.equal(wsHead.querySelector('.imp-tasks-focus-title')?.querySelector('code')?.textContent, 'core/api');
    assert.equal(wsHead.querySelectorAll('a').length, 0, 'zero nested <a> inside territory header');

    ac.abort();
    host.remove();
  });

  it('4. renders markdown across every Task detail field and preserves <imp-markdown> + scroll across SSE', async () => {
    const now = 1_700_000_000_000;
    let activeForm = 'Running `./verifiers/doctor.sh` with @worker-a1';
    const makeDetail = () => ({
      ok: true,
      store_id: 'default',
      task: {
        id: 'task-168',
        title: 'P0: Split `packages/store/src/rpc_server.rs` (<2500 LOC) to restore `@HEAD` G10 `prod_rs_files_over_2500_loc`',
        summary: 'Short **summary** with `token` and *note*.',
        description:
          'Intro for `@HEAD` and @HEAD (skip `user@example.com`, @role:lead, @system):\\n\\n```text\\nprod_rs_files_over_2500_loc: 20 [REGRESSED]\\n```\\n\\n### Scope\\n- Extract `auth.rs`\\n- See [guide](https://example.com/guide) and @reviewer-1\\n\\n> Quoted **line**\\n\\n| File | LOC |\\n| --- | ---: |\\n| `auth.rs` | 1502 |\\n\\nTag `to=[\\"role:reviewer\\", \\"role:lead\\"]`.',
        status: 'needs_decision',
        priority: 0,
        channel: 'main',
        active_form: activeForm,
        blocked_reason: 'Waiting on `auth.rs` **check**',
        parked_reason: 'Paused for *upstream* `fix`',
        resolution: 'Superseded by `task-200`',
        acceptance: [
          'Keep `rpc_server.rs` under `2500` LOC and preserve literal `\\n` handling.',
          'Pass **strict** audit with [docs](https://example.com/docs).',
        ],
        steps: [
          '[x] Inspect `rpc_server.rs`',
          '[~] Extract `auth.rs`',
          '[ ] Run **tests**',
        ],
        decision: {
          id: 'd-1',
          kind: 'approval',
          question: 'Approve `auth.rs` split?\\n- Zero API change',
          options: ['Approve `auth.rs`'],
          requested_by: 'worker-a1',
          requested_at_ms: now,
        },
        decision_history: [
          { id: 'd-0', kind: 'question', question: 'Split `rpc.rs`?', answer: '**Yes**, keep `pub` API', resolved_by: 'alice', resolved_at_ms: now },
        ],
        origins: [
          { handle: 'node:m1', id: 'm1', exists: true, deleted: false, title: 'Fix `markdown` **now**', text: '**Feedback:** raw `code`\n\n_Context:_ mobile' },
        ],
        prerequisites: [
          { id: 't-pre', exists: true, title: 'Prereq `base.rs`', status: 'done', resolved: true },
        ],
        tags: ['ui'],
        version: 2,
        updated_at: now,
      },
      ancestors: [{ id: 't-par', title: 'Parent `store` **epic**', status: 'in_progress', priority: 1 }],
      children: [{ id: 't-sub', title: 'Child `auth.rs`', status: 'todo', priority: 2 }],
      relates_to: [],
      readiness: { ready: true, unblocks_count: 1 },
      timeline: [
        { id: 'e1', kind: 'task.updated', actor: 'worker-a1', ts: now, payload: { comment: 'Updated `auth.rs` for @reviewer-1' } },
        { id: 'e2', kind: 'task.reviewed', actor: 'reviewer-1', ts: now, payload: { comment: '### Review\\n- Verified **clean** `diff`' } },
      ],
    });
    const client = {
      fetch: async () => new Response(JSON.stringify(makeDetail()), { status: 200, headers: { 'content-type': 'application/json' } }),
    };

    const host = mountHost();
    const { ctx, ac } = makeCtx({ task: 'task-168' });
    const detail = tasksMod.mountTasksDetail(host as unknown as HTMLElement, ctx, {
      client,
      getViewerUserName: () => 'alice',
    });
    await detail.refresh();

    // Title
    const title = host.querySelector('.imp-tasks-detail-title')!;
    assert.ok(title.classList.contains('imp-tasks-md-inline'));
    assert.deepEqual(
      title.querySelectorAll('code').map((c) => c.textContent),
      ['packages/store/src/rpc_server.rs', '@HEAD', 'prod_rs_files_over_2500_loc'],
    );
    assert.equal(title.textContent.includes('`'), false);

    // Decision question & option button
    const decQ = host.querySelector('.imp-tasks-decision-question')!;
    assert.equal(decQ.querySelector('code')?.textContent, 'auth.rs');
    assert.equal(decQ.querySelectorAll('li').length, 1);
    assert.equal(host.querySelector('.imp-tasks-options-row')?.querySelector('code')?.textContent, 'auth.rs');

    // Meta rows: Active, Blocked, Parked, Resolution
    const metaByKey = new Map(
      host.querySelectorAll('.imp-tasks-meta-row').map((r) => [
        r.querySelector('.imp-tasks-meta-key')?.textContent ?? '',
        r.querySelector('.imp-tasks-meta-val')!,
      ]),
    );
    assert.equal(metaByKey.get('Active')?.querySelector('code')?.textContent, './verifiers/doctor.sh');
    assert.equal(metaByKey.get('Active')?.querySelector('a')?.getAttribute('href'), '/?view=agents&agent=worker-a1');
    assert.equal(metaByKey.get('Blocked')?.querySelector('strong')?.textContent, 'check');
    assert.equal(metaByKey.get('Parked')?.querySelector('em')?.textContent, 'upstream');
    assert.equal(metaByKey.get('Resolution')?.querySelector('code')?.textContent, 'task-200');

    // Summary & description (escaped \n, fence, heading, list, blockquote, table, link, @mention, unescaped quotes)
    const proseEls = host.querySelectorAll('.imp-tasks-prose');
    assert.equal(proseEls.length, 2);
    assert.equal(proseEls[0]!.querySelector('strong')?.textContent, 'summary');
    const descMd = proseEls[1]!.querySelector('.imp-tasks-md')!;
    assert.equal(descMd.querySelector('h3')?.textContent, 'Scope');
    assert.equal(descMd.querySelectorAll('li').length, 2);
    assert.equal(descMd.querySelector('blockquote')?.querySelector('strong')?.textContent, 'line');
    assert.equal(descMd.querySelector('table')?.querySelector('code')?.textContent, 'auth.rs');
    const cb = descMd.querySelector('imp-code-block') as FakeNode & { code?: string; language?: string };
    assert.equal(cb.language, 'text');
    assert.equal(cb.code, 'prod_rs_files_over_2500_loc: 20 [REGRESSED]');
    assert.ok(descMd.querySelectorAll('code').some((c) => c.textContent === 'to=["role:reviewer", "role:lead"]'));
    assert.deepEqual(
      descMd.querySelectorAll('a').map((a) => a.getAttribute('href')),
      ['https://example.com/guide', '/?view=agents&agent=reviewer-1'],
    );
    assert.equal(descMd.textContent.includes('\\n'), false);
    assert.equal(descMd.textContent.includes('###'), false);

    // Acceptance criteria (preserves literal `\n` in code) & Steps ([x]/[ ~ ]/[ ] checkboxes)
    const lists = host.querySelectorAll('.imp-tasks-list-md');
    assert.equal(lists.length, 2);
    assert.ok(lists[0]!.querySelectorAll('code').some((c) => c.textContent === '\\n'));
    assert.equal(lists[0]!.querySelector('a')?.getAttribute('href'), 'https://example.com/docs');
    const stepItems = lists[1]!.querySelectorAll('li');
    assert.deepEqual(stepItems.map((li) => li.getAttribute('data-task')), ['done', 'progress', 'todo']);
    assert.equal(stepItems[0]!.querySelector('input')?.checked, true);
    assert.equal(stepItems[1]!.querySelector('input')?.indeterminate, true);
    assert.equal(stepItems[2]!.querySelector('strong')?.textContent, 'tests');

    // Hierarchy (parent + child) & prerequisites
    const linkBtns = host.querySelectorAll('.imp-tasks-link-btn');
    assert.deepEqual(linkBtns.map((b) => b.querySelector('code')?.textContent), ['store', 'auth.rs', 'base.rs']);

    // Origin title & block text
    assert.equal(host.querySelector('.imp-tasks-origin-title')?.querySelector('code')?.textContent, 'markdown');
    assert.equal(host.querySelector('.imp-tasks-origin-text')?.querySelector('em')?.textContent, 'Context:');

    // Decision history + inline & block timeline/review comments
    const histRows = host.querySelectorAll('.imp-tasks-history-row');
    assert.equal(histRows.length, 3);
    assert.equal(histRows[0]!.querySelector('strong')?.textContent, 'Yes');
    assert.equal(histRows[0]!.querySelector('a')?.getAttribute('href'), '/?view=agents&human=alice');
    assert.equal(histRows[1]!.querySelector('code')?.textContent, 'auth.rs');
    assert.deepEqual(
      histRows[1]!.querySelectorAll('a').map((a) => a.getAttribute('href')),
      ['/?view=agents&agent=worker-a1', '/?view=agents&agent=reviewer-1'],
    );
    assert.equal(histRows[2]!.querySelector('.imp-tasks-history-body')?.querySelector('h3')?.textContent, 'Review');

    // SSE stability: unchanged keeps exact shell children; changed active_form reuses cached <imp-markdown>, scrollTop, & <details open>.
    const shell = host.querySelector('.imp-tasks-detail')!;
    const histDetails = host.querySelector('.imp-tasks-collapsible')!;
    histDetails.open = true;
    shell.scrollTop = 320;
    const headBefore = host.querySelector('.imp-tasks-detail-head')!;
    await detail.refresh();
    assert.equal(host.querySelector('.imp-tasks-detail-head'), headBefore);
    activeForm = 'Finished `./verifiers/doctor.sh`';
    await detail.refresh();
    assert.equal(host.querySelectorAll('.imp-tasks-prose')[1]!.querySelector('.imp-tasks-md'), descMd);
    assert.equal(host.querySelector('.imp-tasks-collapsible')?.open, true);
    assert.equal(shell.scrollTop, 320);

    ac.abort();
    host.remove();
  });

  it('5. enforces single uniform markdown CSS contract and zero unsafe HTML in packages/tasks/ui', () => {
    for (const file of ['index.ts', 'tasks_explore.ts', 'tasks_model.ts', 'tasks_offline.ts', 'tasks_board.ts', 'tasks_detail.ts']) {
      const src = readFileSync(resolve(TASKS_UI, file), 'utf8');
      assert.equal(/\b(innerHTML|outerHTML|insertAdjacentHTML)\b/.test(src), false, `${file}: zero raw HTML injection`);
      assert.equal(/\bResizeObserver\b/.test(src), false, `${file}: zero new ResizeObserver loops`);
    }
    const css = readFileSync(resolve(TASKS_UI, 'tasks.css'), 'utf8');
    assert.match(css, /@scope\s*\(\.imp-tasks-md-inline,\s*\.imp-tasks-md\)\s+to\s+\(\[data-embed\],\s*pre,\s*imp-code-block\)/);
    assert.match(css, /@scope\s*\(\.imp-tasks-md\)\s+to\s+\(\[data-embed\]\)/);
    assert.match(css, /code\s*\{[^}]*padding-block:\s*0;[^}]*padding-inline:\s*var\(--imp-space-0h\);[^}]*border:\s*0;[^}]*font-size:\s*1em;[^}]*line-height:\s*1;/s);
    assert.match(css, /:is\(h1, h2, h3, h4, h5, h6\)\s*\{[^}]*font-size:\s*1em;[^}]*line-height:\s*inherit;[^}]*padding-block-end:\s*0;[^}]*border-block-end:\s*0;/s);
    assert.match(css, /\.imp-tasks-card-title-btn,\s*\.imp-tasks-link-btn,\s*\.imp-tasks-crumb-btn\s*\{[^}]*display:\s*inline;[^}]*min-block-size:\s*0;/s);
    assert.match(css, /:scope\s*>\s*:where\(\[data-md-block\]\)\s*\+\s*:where\(\[data-md-block\]\)\s*\{[^}]*margin-block-start:\s*var\(--imp-space-2\);/s);
    assert.match(css, /:scope\s*>\s*:where\(\[data-md-block\]\)\s*\+\s*:is\(h1, h2, h3, h4, h5, h6\)\s*\{[^}]*margin-block-start:\s*var\(--imp-space-3\);/s);
    assert.match(css, /:scope\s*>\s*:is\(h1, h2, h3, h4, h5, h6\)\s*\+\s*:where\(\[data-md-block\]\)\s*\{[^}]*margin-block-start:\s*var\(--imp-space-1\);/s);
    assert.match(css, /\.imp-cb-line\s*\{[^}]*min-block-size:\s*calc\(var\(--imp-fs-xs\)\s*\*\s*var\(--imp-lh-code\)\);/s);
    assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false, 'zero hardcoded hex colors');
  });
});
