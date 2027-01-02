// Focused unit + Light-DOM tests for lazy `tasks_explore.ts` (`Map` lens, `Now | 24h | 7d | All` horizon,
// exact N/N coverage, file_scopes collision radar, S0c fixes, fields=summary merge safety & pagination).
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

class FakeEvent {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  readonly detail: unknown;
  key = '';
  defaultPrevented = false;
  propagationStopped = false;
  target: unknown = null;
  currentTarget: unknown = null;
  constructor(type: string, init?: { bubbles?: boolean; cancelable?: boolean; detail?: unknown; key?: string }) {
    this.type = type;
    this.bubbles = Boolean(init?.bubbles);
    this.cancelable = Boolean(init?.cancelable);
    this.detail = init?.detail;
    if (init?.key) this.key = init.key;
  }
  preventDefault(): void { this.defaultPrevented = true; }
  stopPropagation(): void { this.propagationStopped = true; }
}

class FakeClassList {
  private readonly host: FakeElement;
  constructor(host: FakeElement) { this.host = host; }
  private set(): Set<string> { return new Set(this.host.className.split(/\s+/).filter(Boolean)); }
  private save(s: Set<string>): void { this.host.className = [...s].join(' '); }
  add(...names: string[]): void { const s = this.set(); for (const n of names) s.add(n); this.save(s); }
  remove(...names: string[]): void { const s = this.set(); for (const n of names) s.delete(n); this.save(s); }
  contains(name: string): boolean { return this.set().has(name); }
  toggle(name: string, force?: boolean): boolean {
    const s = this.set();
    const on = force === undefined ? !s.has(name) : force;
    if (on) s.add(name); else s.delete(name);
    this.save(s);
    return on;
  }
}

class FakeNode {
  parentNode: FakeElement | null = null;
  ownerDocument: FakeDocument;
  constructor(doc: FakeDocument) { this.ownerDocument = doc; }
  get isConnected(): boolean {
    let cur: FakeNode | null = this;
    while (cur.parentNode) cur = cur.parentNode;
    return cur === this.ownerDocument.body || cur === this.ownerDocument.documentElement;
  }
  remove(): void {
    if (!this.parentNode) return;
    const idx = this.parentNode.childNodes.indexOf(this);
    if (idx >= 0) this.parentNode.childNodes.splice(idx, 1);
    this.parentNode = null;
  }
}

class FakeText extends FakeNode {
  textContent: string;
  constructor(doc: FakeDocument, text: string) { super(doc); this.textContent = text; }
}

class FakeElement extends FakeNode {
  readonly tagName: string;
  readonly childNodes: FakeNode[] = [];
  className = '';
  id = '';
  scrollTop = 0;
  classList = new FakeClassList(this);
  style: Record<string, string> & {
    setProperty: (k: string, v: string) => void;
    removeProperty: (k: string) => void;
    getPropertyValue: (k: string) => string;
  } = Object.assign({}, {
    setProperty(this: Record<string, string>, k: string, v: string) { this[k] = v; },
    removeProperty(this: Record<string, string>, k: string) { delete this[k]; },
    getPropertyValue(this: Record<string, string>, k: string) { return this[k] ?? ''; },
  });
  dataset: Record<string, string> = {};
  attrs = new Map<string, string>();
  listeners = new Map<string, Array<(ev: FakeEvent) => void>>();
  hidden = false;
  disabled = false;
  tabIndex = 0;
  type = '';
  title = '';
  value = '';
  open = false;
  tabs: unknown = [];
  variant = '';
  trigger = '';
  placement = '';
  anchor: unknown = null;
  tone = '';
  shortcuts: unknown = [];
  constructor(doc: FakeDocument, tag: string) { super(doc); this.tagName = tag.toUpperCase(); }
  get children(): FakeElement[] { return this.childNodes.filter((n): n is FakeElement => n instanceof FakeElement); }
  get textContent(): string {
    return this.childNodes.map((n) => (n instanceof FakeText ? n.textContent : (n as FakeElement).textContent)).join('');
  }
  set textContent(val: string) {
    for (const c of this.childNodes) c.parentNode = null;
    this.childNodes.length = 0;
    if (val) this.append(new FakeText(this.ownerDocument, String(val)));
  }
  append(...nodes: Array<FakeNode | string>): void {
    for (const n of nodes) {
      const node = typeof n === 'string' ? new FakeText(this.ownerDocument, n) : n;
      node.remove();
      node.parentNode = this;
      this.childNodes.push(node);
    }
  }
  appendChild<T extends FakeNode>(node: T): T { this.append(node); return node; }
  removeChild<T extends FakeNode>(node: T): T { node.remove(); return node; }
  prepend(...nodes: Array<FakeNode | string>): void {
    const resolved = nodes.map((n) => (typeof n === 'string' ? new FakeText(this.ownerDocument, n) : n));
    for (const n of resolved) { n.remove(); n.parentNode = this; }
    this.childNodes.unshift(...resolved);
  }
  insertBefore<T extends FakeNode>(node: T, ref: FakeNode | null): T {
    node.remove();
    node.parentNode = this;
    const idx = ref ? this.childNodes.indexOf(ref) : -1;
    if (idx >= 0) this.childNodes.splice(idx, 0, node);
    else this.childNodes.push(node);
    return node;
  }
  replaceChildren(...nodes: Array<FakeNode | string>): void {
    for (const c of this.childNodes) c.parentNode = null;
    this.childNodes.length = 0;
    this.append(...nodes);
  }
  contains(other: unknown): boolean {
    let cur = other as FakeNode | null;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  setAttribute(name: string, val: string): void {
    if (name === 'id') this.id = val;
    if (name === 'class') this.className = val;
    if (name === 'title') this.title = val;
    if (name === 'hidden') this.hidden = true;
    if (name.startsWith('data-')) {
      const key = name.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      this.dataset[key] = val;
    }
    this.attrs.set(name, val);
  }
  getAttribute(name: string): string | null {
    if (name === 'class') return this.className || null;
    if (name === 'id') return this.id || null;
    if (name.startsWith('data-')) {
      const key = name.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      return this.dataset[key] ?? this.attrs.get(name) ?? null;
    }
    return this.attrs.get(name) ?? null;
  }
  hasAttribute(name: string): boolean { return this.getAttribute(name) !== null; }
  removeAttribute(name: string): void {
    if (name === 'hidden') this.hidden = false;
    if (name.startsWith('data-')) {
      const key = name.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      delete this.dataset[key];
    }
    this.attrs.delete(name);
  }
  toggleAttribute(name: string, force?: boolean): boolean {
    const on = force === undefined ? !this.hasAttribute(name) : force;
    if (on) this.setAttribute(name, '');
    else this.removeAttribute(name);
    return on;
  }
  addEventListener(type: string, fn: (ev: FakeEvent) => void, opts?: { signal?: AbortSignal }): void {
    const list = this.listeners.get(type) ?? [];
    list.push(fn);
    this.listeners.set(type, list);
    opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
  }
  removeEventListener(type: string, fn: (ev: FakeEvent) => void): void {
    const list = this.listeners.get(type);
    if (!list) return;
    const idx = list.indexOf(fn);
    if (idx >= 0) list.splice(idx, 1);
  }
  dispatchEvent(ev: FakeEvent): boolean {
    if (!ev.target) ev.target = this;
    let cur: FakeElement | null = this;
    while (cur) {
      ev.currentTarget = cur;
      for (const fn of [...(cur.listeners.get(ev.type) ?? [])]) fn(ev);
      if (ev.propagationStopped || !ev.bubbles) break;
      cur = cur.parentNode;
    }
    if (ev.bubbles && !ev.propagationStopped) {
      this.ownerDocument.dispatchEvent(ev);
    }
    return !ev.defaultPrevented;
  }
  click(): void { this.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true })); }
  focus(): void { this.ownerDocument.activeElement = this; }
  blur(): void { if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = null; }
  show(): void { this.open = true; this.setAttribute('open', ''); }
  hide(): void { this.open = false; this.removeAttribute('open'); }
  toggle(): void { if (this.open) this.hide(); else this.show(); }
  getBoundingClientRect(): { left: number; top: number; right: number; bottom: number; width: number; height: number } {
    return { left: 0, top: 0, right: 200, bottom: 40, width: 200, height: 40 };
  }
  matches(sel: string): boolean {
    for (const alt of sel.split(',').map((s) => s.trim()).filter(Boolean)) {
      let rest = alt.replace(/^:scope\s*>\s*/, '');
      let ok = true;
      const attrMatches = [...rest.matchAll(/\[([a-zA-Z0-9_-]+)(?:=(?:"([^"]*)"|'([^']*)'|([^\]]*)))?\]/g)];
      rest = rest.replace(/\[[^\]]+\]/g, '');
      for (const m of attrMatches) {
        const attr = m[1]!;
        const val = m[2] ?? m[3] ?? m[4];
        const actual = this.getAttribute(attr);
        if (val === undefined ? actual === null : actual !== val) { ok = false; break; }
      }
      if (!ok) continue;
      const clsMatches = [...rest.matchAll(/\.([a-zA-Z0-9_-]+)/g)];
      rest = rest.replace(/\.[a-zA-Z0-9_-]+/g, '');
      for (const m of clsMatches) if (!this.classList.contains(m[1]!)) { ok = false; break; }
      if (!ok) continue;
      const tag = rest.trim();
      if (tag && tag !== '*' && this.tagName !== tag.toUpperCase()) continue;
      return true;
    }
    return false;
  }
  closest(sel: string): FakeElement | null {
    let cur: FakeElement | null = this;
    while (cur) { if (cur.matches(sel)) return cur; cur = cur.parentNode; }
    return null;
  }
  querySelectorAll(sel: string): FakeElement[] {
    const parts = sel.trim().split(/\s+/);
    const out: FakeElement[] = [];
    const walk = (el: FakeElement): void => {
      for (const c of el.children) {
        if (parts.length === 1) {
          if (c.matches(parts[0]!)) out.push(c);
        } else if (c.matches(parts.at(-1)!)) {
          let p = c.parentNode;
          let idx = parts.length - 2;
          while (p && p !== this.parentNode && idx >= 0) {
            if (p.matches(parts[idx]!)) idx -= 1;
            p = p.parentNode;
          }
          if (idx < 0) out.push(c);
        }
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeElement | null { return this.querySelectorAll(sel)[0] ?? null; }
}

class FakeDocument {
  readonly documentElement: FakeElement;
  readonly body: FakeElement;
  readonly defaultView: {
    innerWidth: number;
    innerHeight: number;
    addEventListener: () => void;
    removeEventListener: () => void;
    requestAnimationFrame: (cb: () => void) => number;
    cancelAnimationFrame: () => void;
    matchMedia: (q: string) => { matches: boolean; addEventListener: () => void; removeEventListener: () => void };
  };
  activeElement: FakeElement | null = null;
  listeners = new Map<string, Array<(ev: FakeEvent) => void>>();
  constructor(width = 1440) {
    this.documentElement = new FakeElement(this, 'html');
    this.body = new FakeElement(this, 'body');
    this.documentElement.append(this.body);
    this.defaultView = {
      innerWidth: width,
      innerHeight: 900,
      addEventListener: () => {},
      removeEventListener: () => {},
      requestAnimationFrame: (cb) => { cb(); return 1; },
      cancelAnimationFrame: () => {},
      matchMedia: (q) => ({ matches: q.includes('767') ? this.defaultView.innerWidth < 768 : false, addEventListener: () => {}, removeEventListener: () => {} }),
    };
  }
  createElement(tag: string): FakeElement { return new FakeElement(this, tag); }
  createElementNS(_ns: string, tag: string): FakeElement { return new FakeElement(this, tag); }
  createTextNode(text: string): FakeText { return new FakeText(this, text); }
  getElementById(id: string): FakeElement | null { return this.body.querySelectorAll('*').find((e) => e.id === id) ?? null; }
  addEventListener(type: string, fn: (ev: FakeEvent) => void, opts?: { signal?: AbortSignal }): void {
    const list = this.listeners.get(type) ?? [];
    list.push(fn);
    this.listeners.set(type, list);
    opts?.signal?.addEventListener('abort', () => {
      const cur = this.listeners.get(type);
      if (cur) { const i = cur.indexOf(fn); if (i >= 0) cur.splice(i, 1); }
    }, { once: true });
  }
  dispatchEvent(ev: FakeEvent): boolean {
    for (const fn of [...(this.listeners.get(ev.type) ?? [])]) fn(ev);
    return !ev.defaultPrevented;
  }
}

const fakeDoc = new FakeDocument(1440);
Object.assign(globalThis, {
  document: fakeDoc,
  window: fakeDoc.defaultView,
  HTMLElement: FakeElement,
  Element: FakeElement,
  Node: FakeNode,
  Event: FakeEvent,
  CustomEvent: FakeEvent,
  customElements: {
    get: () => undefined,
    define: () => {},
  },
});

const [reactive, tasksMod, exploreMod, modelMod] = await Promise.all([
  import('@imp/core/reactive'),
  import('../index.ts'),
  import('../tasks_explore.ts'),
  import('../tasks_model.ts'),
]);

function mkParamsHandle(init: Record<string, string>) {
  const sig = reactive.signal<Record<string, string>>(init);
  return {
    get value() { return sig.value; },
    set value(v: Record<string, string>) { sig.value = v; },
    peek: () => sig.peek(),
    subscribe: (fn: (v: Record<string, string>) => void) => reactive.effect(() => fn(sig.value)),
  };
}

function mkTask(overrides: Record<string, unknown>) {
  const row = tasksMod.parseTaskRow({
    id: 'task-1',
    title: 'Sample task',
    status: 'in_progress',
    priority: 1,
    version: 1,
    updated_at: 1_798_400_000_000,
    tags: [],
    file_scopes: [],
    children_ids: [],
    depends_on: [],
    derived_from: [],
    origins: [],
    prerequisites: [],
    ...overrides,
  })!;
  const storeId = typeof overrides['storeId'] === 'string' ? overrides['storeId'] : undefined;
  return storeId !== undefined ? { ...row, storeId } : row;
}

describe('EX2 S1 — lazy tasks_explore.ts, Map lens, horizon & S0c fixes', () => {
  it('EC1: guarantees exact N/N open-leaf territory coverage (0 dropped, 0 double-counted, containers excluded)', () => {
    const now = 1_798_400_000_000;
    const tasks = [
      mkTask({ id: 'c-root', title: 'Views M3', is_container: true, children_ids: ['c-1', 'c-2'], areas: ['views'] }),
      mkTask({ id: 'c-1', parent_id: 'c-root', title: 'Views leaf 1', status: 'in_progress', areas: ['views'] }),
      mkTask({ id: 'c-2', parent_id: 'c-root', title: 'Views leaf 2', status: 'done', completed_at_ms: now - 3_600_000, areas: ['views'] }),
      mkTask({ id: 's-1', title: 'Feedback on views', status: 'in_progress', origin_context: { view: 'views', url: '/?view=views' }, tags: ['source:feedback', 'feedback', 'flywheel'] }),
      mkTask({ id: 's-2', title: 'Multi-area task', status: 'todo', areas: ['swarm', 'tasks'], file_scopes: ['packages/swarm/src/a.rs'] }),
      mkTask({ id: 's-3', title: 'Completely unscoped leaf', status: 'approved', change: { submitted_change: '12345', conflict_files: [] } }),
      mkTask({ id: 's-4', title: 'File scope only', status: 'in_review', file_scopes: ['packages/diff/ui/diff_dom.ts'] }),
      mkTask({ id: 's-sup', title: 'Superseded task', status: 'todo', tags: ['superseded'] }),
    ];

    const proj = exploreMod.projectExploreView(tasks, { nowMs: now, horizon: 'now' });
    assert.equal(proj.pulse.openTotal, 5);
    assert.equal(proj.pulse.coveredOpen, 5);
    assert.equal(proj.pulse.promoting, 1);

    const seen = new Map<string, number>();
    for (const terr of proj.territories) {
      for (const id of terr.openTaskIds) {
        seen.set(id, (seen.get(id) ?? 0) + 1);
      }
    }
    assert.equal(seen.size, 5, 'every open leaf appears in a territory');
    for (const [id, count] of seen) {
      assert.equal(count, 1, `leaf ${id} must appear in exactly 1 primary territory`);
    }
    assert.equal(seen.has('c-root'), false, 'containers excluded from leaf counts');
    assert.equal(seen.has('s-sup'), false, 'superseded tasks excluded');
    const viewsTerr = proj.territories.find((t) => t.id === 'surface:views');
    assert.ok(viewsTerr && viewsTerr.openTaskIds.includes('s-1'));
  });

  it('EC1b: detects file_scopes collisions only on concurrent non-done/non-submitted tasks without depends_on and excludes boilerplate globs', () => {
    const tA = mkTask({ id: 't-a', status: 'in_progress', file_scopes: ['packages/views/ui/index.ts', 'Cargo.lock', 'clients/web/**'] });
    const tB = mkTask({ id: 't-b', status: 'todo', file_scopes: ['packages/views/ui/index.ts', 'Cargo.lock', 'clients/web/dist/**'] });
    const tC = mkTask({ id: 't-c', status: 'in_progress', depends_on: ['t-a', 't-b'], file_scopes: ['packages/views/ui/index.ts'] });
    const tD = mkTask({ id: 't-d', status: 'approved', change: { submitted_change: '999', conflict_files: [] }, file_scopes: ['packages/views/ui/index.ts'] });
    const tE = mkTask({ id: 't-e', status: 'done', file_scopes: ['packages/views/ui/index.ts'] });
    const tF = mkTask({ id: 't-f', status: 'in_progress', file_scopes: ['**/dist/**', '**'] });
    const tG = mkTask({ id: 't-g', status: 'in_progress', file_scopes: ['**/dist/**', '**'] });

    const deps = new Map<string, Set<string>>([['t-c', new Set(['t-a', 't-b'])]]);
    const res = exploreMod.detectFileScopeOverlaps([tA, tB, tC, tD, tE, tF, tG], deps);
    assert.equal(res.overlaps.length, 1);
    assert.equal(res.overlaps[0]!.path, 'packages/views/ui/index.ts');
    assert.deepEqual(res.overlaps[0]!.taskIds, ['t-a', 't-b']);
    assert.equal(res.overlapTaskCount, 2);

    // Multi-space storeId guard: tasks in distinct stores sharing a filename do NOT collide.
    const tSpaceA = mkTask({ id: 't-sa', storeId: 'personal', status: 'in_progress', file_scopes: ['packages/views/ui/index.ts'] });
    const tSpaceB = mkTask({ id: 't-sb', storeId: 'team-shared', status: 'in_progress', file_scopes: ['packages/views/ui/index.ts'] });
    const tSpaceC = mkTask({ id: 't-sc', storeId: 'TEAM-SHARED', status: 'todo', file_scopes: ['packages/views/ui/index.ts'] });
    const msRes = exploreMod.detectFileScopeOverlaps([tSpaceA, tSpaceB, tSpaceC]);
    assert.equal(msRes.overlaps.length, 1);
    assert.deepEqual(msRes.overlaps[0]!.taskIds, ['t-sb', 't-sc'], 'only same-store tasks overlap');
    assert.equal(msRes.overlapTaskCount, 2);
  });

  it('EC2: preserves full detail description/acceptance/steps when fields=summary Explore rows arrive', () => {
    const fullRow = tasksMod.parseTaskRow({
      id: 't-sum',
      title: 'Full task',
      description: 'Full markdown description',
      acceptance: ['AC 1', 'AC 2'],
      steps: ['Step 1'],
      status: 'in_progress',
      priority: 1,
      version: 2,
      updated_at: 1000,
    })!;
    assert.equal(fullRow.description, 'Full markdown description');
    assert.deepEqual(fullRow.acceptance, ['AC 1', 'AC 2']);
    assert.deepEqual(fullRow.steps, ['Step 1']);

    const summaryPayload = tasksMod.parseTasksListResponse({
      ok: true,
      store_id: 'default',
      tasks: [{
        id: 't-sum',
        title: 'Full task (updated)',
        status: 'in_review',
        priority: 1,
        version: 3,
        updated_at: 2000,
      }],
      has_more: true,
      total: 600,
    }, { summaryOnly: true })!;
    assert.equal(summaryPayload.has_more, true);
    const sumRow = summaryPayload.tasks[0]!;
    assert.equal(sumRow.description, undefined);
    assert.equal(sumRow.acceptance, undefined);
    assert.equal(sumRow.steps, undefined);

    const merged = tasksMod.mergeNewerTaskRow(fullRow, sumRow);
    assert.equal(merged.version, 3);
    assert.equal(merged.status, 'in_review');
    assert.equal(merged.description, 'Full markdown description', 'summary row must not wipe cached description');
    assert.deepEqual(merged.acceptance, ['AC 1', 'AC 2'], 'summary row must not wipe cached acceptance');
    assert.deepEqual(merged.steps, ['Step 1'], 'summary row must not wipe cached steps');

    const clearedRow = tasksMod.parseTaskRow({
      id: 't-sum',
      title: 'Cleared task',
      status: 'in_review',
      priority: 1,
      version: 4,
      updated_at: 3000,
    })!;
    assert.equal(clearedRow.description, null);
    assert.deepEqual(clearedRow.acceptance, []);
    assert.deepEqual(clearedRow.steps, []);
  });

  it('EC2b: lazy loader runs 0 times on Pipeline (bare and tab=global), shows retryable error on import failure, and renders frame-0 once loaded', async () => {
    let loadCount = 0;
    let shouldFail = true;
    const hostEl = fakeDoc.createElement('div');
    fakeDoc.body.append(hostEl);
    const paramsSig = mkParamsHandle({ view: 'tasks' });
    const ac = new AbortController();
    const client = {
      fetch: async (url: string) => new Response(JSON.stringify(
        url.includes('/api/tasks/pipeline')
          ? { ok: true, window: '24h', items: [], stages: [], summary: {}, lane_health: {} }
          : {
              ok: true,
              store_id: 'default',
              tasks: [{ id: 't-exp-1', title: 'Explore item', status: 'in_progress', priority: 1, areas: ['views'], version: 1, updated_at: 1000 }],
              total: 1,
              has_more: false,
            },
      ), { status: 200, headers: { 'content-type': 'application/json' } }),
    };
    const board = tasksMod.mountTasksBoard(
      hostEl as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: paramsSig,
        state: { sync: reactive.signal({ phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' }) },
        signal: ac.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      {
        client,
        navigate: () => {},
        loadExploreModule: async () => {
          loadCount += 1;
          if (shouldFail) throw new Error('Chunk network error');
          return exploreMod;
        },
      },
    );
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(loadCount, 0, 'tasks_explore.js must not load on default Pipeline');

    board.setTab('explore');
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(loadCount, 1);
    const shell = hostEl.querySelector('.imp-tasks-shell')!;
    assert.equal(shell.dataset['loadState'], 'error');
    const errCard = hostEl.querySelector('imp-state-card') as (FakeElement & { description?: string }) | null;
    assert.ok(errCard, 'error state card rendered');
    assert.ok(String(errCard.description ?? '').includes('Chunk network error'));

    shouldFail = false;
    const retryBtn = hostEl.querySelectorAll('imp-button').find((b) => b.textContent.trim() === 'Retry');
    assert.ok(retryBtn, 'retry button shown on chunk load error');
    retryBtn.dispatchEvent(new FakeEvent('imp-action', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(loadCount, 2);
    assert.equal(shell.dataset['loadState'], 'content');
    assert.ok(hostEl.textContent.includes('Views'));

    board.dispose();
    ac.abort();
    hostEl.remove();
  });

  it('EC3 & EC4: parses S0b wire contract (promote_state, origins, unblocks, lens/horizon routing, owner dedup, area sync, out: stubs)', () => {
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'explore', lens: 'map', horizon: 'now' }).lens, undefined);
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'explore', lens: 'map', horizon: 'now' }).horizon, undefined);
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'explore', lens: 'flow', horizon: '24h' }).lens, 'flow');
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'explore', lens: 'asks', horizon: '7d' }).lens, 'asks');
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'explore', lens: 'bogus', horizon: '99d' }).lens, undefined);
    assert.equal(tasksMod.parseTasksBoardParams({ tab: 'explore', lens: 'bogus', horizon: '99d' }).horizon, undefined);
    assert.equal(exploreMod.resolveExploreLens('flow'), 'flow', 'flow lens is implemented in S2');
    assert.equal(exploreMod.resolveExploreLens('asks'), 'asks', 'asks lens is implemented in S3');
    assert.equal(exploreMod.resolveExploreLens('unknown-lens'), 'map', 'unknown lens falls back to map');
    assert.equal(exploreMod.resolveExploreHorizon(undefined, 'completed'), 'all', 'legacy filter=completed maps to horizon=all');

    const list = tasksMod.parseTasksListResponse({
      ok: true,
      store_id: 'default',
      has_more: true,
      total: 520,
      promote_state: {
        status: 'failed',
        active: true,
        failed_revs_count: 2,
        failed_revs: [101, 102],
        consecutive_failures: 3,
      },
      tasks: [{
        id: 't-wire',
        title: 'Wire task',
        status: 'approved',
        priority: 1,
        version: 2,
        updated_at: 1000,
        origin_context: { view: 'views', url: '/?view=views' },
        origins: [{
          handle: 'node:fb-1',
          id: 'fb-1',
          exists: true,
          channel: null,
          author: 'human:alice',
          text: 'Fix overlap',
          created_at_ms: 900,
          is_feedback: true,
          context_view: 'views',
          context_url: '/?view=views',
          image_preview: { url: '/api/blobs/abc', mime_type: 'image/png', filename: 'shot.png' },
        }],
        prerequisites: [{
          id: 't-pre',
          exists: true,
          title: 'Pre',
          status: 'done',
          state: 'done',
          resolution: 'superseded',
          superseded_by: 'node:t-new',
        }],
        unblocks: [{
          id: 't-down',
          exists: true,
          deleted: false,
          title: 'Downstream',
          status: 'todo',
          resolution: null,
          superseded_by: null,
        }],
      }],
    })!;
    assert.equal(list.has_more, true);
    assert.equal(list.promote_state?.status, 'failed');
    assert.equal(list.promote_state?.error_summary, undefined);
    assert.equal(exploreMod.shouldShowPromoteGateBanner(list.promote_state!, 1), true);
    const gateDesc = exploreMod.describePromoteGateBanner(list.promote_state!, 1);
    assert.equal(gateDesc.tone, 'danger');
    assert.ok(gateDesc.detail.includes('2 failed revs'));
    assert.equal(exploreMod.shouldShowPromoteGateBanner({ status: 'active', active: true }, 0), false);
    assert.equal(exploreMod.shouldShowPromoteGateBanner({ status: 'active', active: true, failed_revs_count: 1, failed_revs: [55] }, 2), true);

    const row = list.tasks[0]!;
    assert.deepEqual(row.origin_context, { view: 'views', url: '/?view=views' });
    assert.equal(row.origins[0]?.channel, null);
    assert.equal(row.origins[0]?.is_feedback, true);
    assert.equal(row.origins[0]?.image_preview?.url, '/api/blobs/abc');
    assert.equal(row.prerequisites[0]?.state, 'done');
    assert.equal(row.prerequisites[0]?.superseded_by, 't-new');
    assert.equal(row.unblocks?.[0]?.id, 't-down');

    assert.equal(tasksMod.KNOWN_AREA_SLUGS.size, 42);
    assert.equal(tasksMod.KNOWN_AREA_SLUGS.has('pulse'), false);
    assert.equal(tasksMod.KNOWN_AREA_SLUGS.has('spawn'), false);
    assert.equal(tasksMod.KNOWN_AREA_SLUGS.has('views'), true);
    assert.equal(tasksMod.KNOWN_AREA_SLUGS.has('diff'), true);
    const fbTask = mkTask({ id: 't-fb', tags: ['source:human_feedback', 'feedback', 'flywheel', 'area:tasks'] });
    assert.deepEqual(tasksMod.extractTaskAreas(fbTask), ['tasks']);
    const pkgScopeTask = mkTask({ id: 't-pkg-scope', tags: [], file_scopes: ['packages/diff/ui/diff_dom.ts', 'packages/views/src/catalog.rs', 'clients/web/core/dom.ts'] });
    assert.deepEqual(tasksMod.extractTaskAreas(pkgScopeTask), ['diff', 'ui', 'views']);

    const facets = exploreMod.collectExploreFacets([
      mkTask({ id: 'o-1', owner: 'agent:alice' }),
      mkTask({ id: 'o-2', owner: 'alice' }),
      mkTask({ id: 'o-3', owner: 'human:alice' }),
    ], new Map());
    const aliceEntries = facets.owners.filter((o) => o.label.toLowerCase() === '@alice');
    assert.equal(aliceEntries.length, 1, 'deduplicates @alice across agent:/human:/bare');

    const wsA = {
      id: 'ws-a', kind: 'container' as const, title: 'WS A', done_count: 0, total_count: 1,
      leaf_counts: { in_progress: 1 }, active_agents: [], critical_blocker: null, areas: ['tasks'],
      origin_thread: null, completed: false, task_ids: ['t-wire'], updated_at: 1000, priority: 1,
    };
    const compass = exploreMod.projectTaskCompass('t-wire', [row], { wsByTaskId: new Map([['t-wire', wsA]]) })!;
    assert.equal(compass.directUnblocks[0]?.id, 't-down');
    assert.equal(compass.directUnblocks[0]?.exists, true);
    assert.equal(compass.donePrereqs[0]?.id, 't-pre');
    assert.equal(compass.donePrereqs[0]?.supersededBy, 't-new');
    assert.equal(compass.donePrereqs[0]?.stub, 'Superseded by t-new');
  });

  it('EC3b: mobile < 768px Focus in Explore clears task="" and skips refetch when target is already loaded', async () => {
    fakeDoc.defaultView.innerWidth = 443;
    const hostEl = fakeDoc.createElement('div');
    fakeDoc.body.append(hostEl);
    const paramsSig = mkParamsHandle({ view: 'tasks', tab: 'explore', task: 't-1' });
    const navPatches: Array<Record<string, string>> = [];
    let exploreFetches = 0;
    const ac = new AbortController();
    const client = {
      fetch: async (url: string) => {
        if (url.includes('/api/tasks/t-1')) {
          return new Response(JSON.stringify({
            ok: true,
            store_id: 'default',
            task: {
              id: 't-1',
              title: 'Task 1',
              status: 'in_progress',
              priority: 1,
              areas: ['views'],
              depends_on: ['t-2'],
              prerequisites: [{ id: 't-2', exists: true, title: 'Task 2', status: 'todo' }],
              version: 1,
              updated_at: 1000,
            },
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        if (url.includes('view=explore')) exploreFetches += 1;
        return new Response(JSON.stringify({
          ok: true,
          store_id: 'default',
          tasks: [
            {
              id: 't-1',
              title: 'Task 1',
              status: 'in_progress',
              priority: 1,
              areas: ['views'],
              depends_on: ['t-2'],
              prerequisites: [{ id: 't-2', exists: true, title: 'Task 2', status: 'todo' }],
              version: 1,
              updated_at: 1000,
            },
            { id: 't-2', title: 'Task 2', status: 'todo', priority: 1, areas: ['tasks'], version: 1, updated_at: 900 },
          ],
          total: 2,
          has_more: false,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };
    const board = tasksMod.mountTasksBoard(
      hostEl as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: paramsSig,
        state: { sync: reactive.signal({ phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' }) },
        signal: ac.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      {
        client,
        navigate: (next) => {
          navPatches.push(next as Record<string, string>);
          paramsSig.value = { ...paramsSig.peek(), ...(next as Record<string, string>) };
        },
        loadExploreModule: async () => exploreMod,
      },
    );
    await new Promise((r) => setTimeout(r, 40));
    const before = exploreFetches;
    // Click `Focus in Explore` in the mobile inline task detail drawer: must clear `task=""` and skip refetch.
    const focusBtn = hostEl.querySelectorAll('imp-button').find((b) => b.textContent.trim() === 'Focus in Explore');
    assert.ok(focusBtn, 'Focus in Explore button rendered in mobile detail drawer');
    focusBtn.dispatchEvent(new FakeEvent('imp-action', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 30));
    const lastNav = navPatches.at(-1);
    assert.equal(lastNav?.['tab'], 'explore');
    assert.equal(lastNav?.['task'], '', 'mobile Focus in Explore clears task=""');
    assert.equal(exploreFetches, before, 'mobile Focus in Explore skips refetch when target is already loaded');
    const compass = hostEl.querySelector('[data-part="task-compass"]');
    assert.ok(compass, 'Task Compass rendered after mobile Focus in Explore');
    assert.equal(compass.dataset['compassTaskId'], 't-1');

    board.dispose();
    ac.abort();
    hostEl.remove();
    fakeDoc.defaultView.innerWidth = 1440;
  });

  it('EC4b: enforces zero re-export of tasks_explore from index.ts/tasks_model.ts and zero stub lens tabs', () => {
    const idxSrc = readFileSync(resolve(TASKS_UI, 'index.ts'), 'utf8');
    const modelSrc = readFileSync(resolve(TASKS_UI, 'tasks_model.ts'), 'utf8');
    const expSrc = readFileSync(resolve(TASKS_UI, 'tasks_explore.ts'), 'utf8');
    assert.equal(/export\s+[^;]*from\s+['"]\.\/tasks_explore/.test(idxSrc), false, 'index.ts must not re-export tasks_explore');
    assert.equal(/tasks_explore/.test(modelSrc), false, 'tasks_model.ts must not reference tasks_explore');
    assert.equal(/coming soon|\+ Save view/i.test(expSrc), false, 'zero placeholder/stub strings in tasks_explore.ts');
    assert.deepEqual(exploreMod.IMPLEMENTED_EXPLORE_LENSES, ['map', 'flow', 'asks']);
  });
});

describe('EX2 S2 — Flow rail, 0 ms domino simulation, Task Compass & detail Neighborhood', () => {
  it('EC1: diamond/multi-parent BFS, submitted code-unlock semantics, self-loop & multi-node cycles, and 0 ms reset', () => {
    const tA = mkTask({ id: 'g-a', status: 'in_progress' });
    const tB = mkTask({ id: 'g-b', status: 'in_review' });
    const tC = mkTask({ id: 'g-c', status: 'approved', change: { submitted_change: 'cl/101', pending_change: null, promoted_rev: null, state: 'Awaiting promote' } });
    const tD = mkTask({ id: 'g-d', status: 'blocked' });
    // 4-dep diamond: g-c is code-unlocked (`submitted` + `resolved: true`), g-a/g-b/g-d remain open.
    const tJoin = mkTask({
      id: 't-join',
      status: 'todo',
      depends_on: ['g-a', 'g-b', 'g-c', 'g-d'],
      prerequisites: [
        { id: 'g-a', exists: true, title: 'A', status: 'in_progress', state: 'unresolved', resolved: false },
        { id: 'g-b', exists: true, title: 'B', status: 'in_review', state: 'unresolved', resolved: false },
        { id: 'g-c', exists: true, title: 'C', status: 'approved', state: 'submitted', resolved: true },
        { id: 'g-d', exists: true, title: 'D', status: 'blocked', state: 'unresolved', resolved: false },
      ],
    });
    const tAfter = mkTask({ id: 't-after', status: 'todo', depends_on: ['t-join'] });
    // Separate dep requiring live promote (`submitted` + `resolved: false`).
    const tStrictProm = mkTask({
      id: 't-strict',
      status: 'todo',
      depends_on: ['g-c'],
      prerequisites: [{ id: 'g-c', exists: true, title: 'C', status: 'approved', state: 'submitted', resolved: false }],
    });
    // Self-loop + 2-node cycle.
    const tSelf = mkTask({ id: 't-self', status: 'blocked', depends_on: ['t-self'] });
    const tCyc1 = mkTask({ id: 't-cyc-1', status: 'blocked', depends_on: ['t-cyc-2'] });
    const tCyc2 = mkTask({ id: 't-cyc-2', status: 'blocked', depends_on: ['t-cyc-1'] });
    const all = [tA, tB, tC, tD, tJoin, tAfter, tStrictProm, tSelf, tCyc1, tCyc2];

    const s0 = exploreMod.simulateFlowDominoes(all, []);
    assert.deepEqual(s0.cycleTaskIds, ['t-cyc-1', 't-cyc-2', 't-self']);
    assert.deepEqual(s0.byTaskId['t-join']?.remainingBlockerIds, ['g-a', 'g-b', 'g-d'], 'honors g-c code-unlocked state');
    assert.deepEqual(s0.byTaskId['t-join']?.codeUnlockedBy, ['g-c']);
    assert.deepEqual(s0.byTaskId['t-strict']?.remainingBlockerIds, ['g-c'], 'honors resolved:false awaiting live promote');

    // Simulating only g-a and g-b leaves g-d open -> t-join is `partial`, NOT `ready`.
    const sPartial = exploreMod.simulateFlowDominoes(all, ['g-a', 'g-b']);
    assert.equal(sPartial.byTaskId['t-join']?.state, 'partial');
    assert.deepEqual(sPartial.byTaskId['t-join']?.remainingBlockerIds, ['g-d']);
    assert.equal(sPartial.byTaskId['t-after']?.state, 'none');

    // Simulating g-a + g-b + g-d satisfies all remaining open deps -> t-join `ready`, t-after `next` transitively.
    const sFull = exploreMod.simulateFlowDominoes(all, ['g-a', 'g-b', 'g-d']);
    assert.equal(sFull.byTaskId['t-join']?.state, 'ready');
    assert.deepEqual(sFull.directFreedIds, ['t-join']);
    assert.equal(sFull.byTaskId['t-after']?.state, 'next');
    assert.deepEqual(sFull.transitiveFreedIds, ['t-after']);
    assert.equal(sFull.byTaskId['t-cyc-1']?.inCycle, true);
    assert.equal(sFull.byTaskId['t-self']?.inCycle, true);

    // Simulating g-c unlocks strict-promote dependent t-strict.
    const sProm = exploreMod.simulateFlowDominoes(all, ['g-c']);
    assert.equal(sProm.byTaskId['t-strict']?.state, 'ready');

    // Clearing simulation resets transitively to `none` with 0 mutations.
    const sCleared = exploreMod.simulateFlowDominoes(all, []);
    assert.deepEqual(sCleared.simulatedIds, []);
    assert.equal(sCleared.byTaskId['t-join']?.state, 'none');
    assert.equal(sCleared.byTaskId['t-after']?.state, 'none');
  });

  it('EC2: Flow cuts 0 open edges across workstreams, dissolves Map chain workstreams, and renders superseded/deleted stubs cleanly', () => {
    const doneAnc = mkTask({ id: 't-done-anc', status: 'done', completed_at_ms: 900 });
    const g1 = mkTask({
      id: 't-g1',
      status: 'approved',
      areas: ['store'],
      depends_on: ['t-done-anc'],
      change: { submitted_change: 'cl/200', pending_change: null, promoted_rev: null, state: 'Awaiting promote' },
    });
    const d1 = mkTask({
      id: 't-d1',
      status: 'todo',
      areas: ['views'],
      depends_on: ['t-g1', 't-sup', 't-del'],
      prerequisites: [
        { id: 't-g1', exists: true, title: 'G1', status: 'approved', state: 'submitted', resolved: false },
        { id: 't-sup', exists: true, title: 'Old', status: 'done', state: 'done', resolution: 'superseded', superseded_by: 't-g1' },
        { id: 't-del', exists: false, deleted: true, title: 'Gone', status: null, state: 'missing' },
      ],
    });
    const iso = mkTask({ id: 't-iso', status: 'in_progress', areas: ['diff'] });
    const all = [doneAnc, g1, d1, iso];

    // Flow retains 0 cut edges, 100% open-leaf coverage (g1, d1, iso), and collapsed done ancestors.
    const flow = exploreMod.projectFlowView(all);
    assert.equal(flow.cutEdgeCount, 0);
    assert.equal(flow.openEdgeCount, 1);
    assert.equal(flow.coveredOpen, 3);
    assert.equal(flow.openTotal, 3);
    assert.deepEqual(flow.doneAncestors.map((t) => t.id), ['t-done-anc']);
    assert.deepEqual(flow.independent.map((t) => t.id), ['t-iso']);
    assert.equal(flow.groups[0]?.id, 'promote');
    assert.deepEqual(flow.groups[0]?.rows.map((r) => r.task.id), ['t-g1', 't-d1']);

    // Map dissolves `kind: "chain"` workstreams into product-surface territories with exact N/N coverage.
    const chainWs = {
      id: 'chain-1', kind: 'chain' as const, title: 'Cross chain', done_count: 1, total_count: 3,
      leaf_counts: { done: 1, approved: 1, todo: 1 }, active_agents: [], critical_blocker: null,
      areas: ['store', 'views'], origin_thread: null, completed: false,
      task_ids: ['t-done-anc', 't-g1', 't-d1'], updated_at: 1000, priority: 1,
    };
    const mapProj = exploreMod.projectExploreView(all, { workstreams: [chainWs] });
    assert.equal(mapProj.workstreams.some((w) => w.kind === 'chain'), false, 'chain workstreams dissolved out of Map');
    assert.ok(mapProj.workstreams.some((w) => w.id === 'surface:store'));
    assert.ok(mapProj.workstreams.some((w) => w.id === 'surface:views'));
    assert.equal(mapProj.pulse.coveredOpen, mapProj.pulse.openTotal);

    // Compass renders superseded prereq as `Superseded by t-g1` (never `Missing prereq`) and deleted as `Deleted (t-del)`.
    const compass = exploreMod.projectTaskCompass('t-d1', all)!;
    const supEntry = compass.donePrereqs.find((p) => p.id === 't-sup');
    assert.equal(supEntry?.stub, 'Superseded by t-g1');
    const delEntry = compass.openPrereqs.find((p) => p.id === 't-del');
    assert.equal(delEntry?.deleted, true);
    assert.equal(delEntry?.stub, 'Deleted (t-del)');
    assert.equal(compass.rootHold?.kind, 'promote');
    assert.equal(compass.rootHold?.taskId, 't-g1');
  });

  it('EC5: safe-raster ?w=320 thumbnail helper, broken-blob fallback, and detail Neighborhood & unblocks fallback', () => {
    assert.equal(
      exploreMod.resolveSafeRasterThumbUrl({ url: '/api/blobs/b1?store=s2', mime_type: 'image/png' }),
      '/api/blobs/b1?store=s2&w=320',
    );
    assert.equal(
      exploreMod.resolveSafeRasterThumbUrl({ url: '/api/v1/blobs/b2', mime_type: 'image/webp' }),
      '/api/v1/blobs/b2?w=320',
    );
    assert.equal(
      exploreMod.resolveSafeRasterThumbUrl({ url: '/api/blobs/b3?w=640', mime_type: 'image/jpeg' }),
      '/api/blobs/b3?w=640',
    );
    assert.equal(exploreMod.resolveSafeRasterThumbUrl({ url: '//evil.example/a.png', mime_type: 'image/png' }), null);
    assert.equal(exploreMod.resolveSafeRasterThumbUrl({ url: '/\\evil.example/a.png', mime_type: 'image/png' }), null);
    assert.equal(exploreMod.resolveSafeRasterThumbUrl({ url: '/api/blobs/../secret.png', mime_type: 'image/png' }), null);
    assert.equal(exploreMod.resolveSafeRasterThumbUrl({ url: '/api/blobs/x.svg', mime_type: 'image/svg+xml' }), null);

    const wrap = exploreMod.createSafeRasterThumbEl(
      fakeDoc as unknown as Document,
      { url: '/api/blobs/missing-1?store=main', mime_type: 'image/png', filename: 'broken.png' },
      { width: 96, height: 64 },
    )!;
    assert.ok(wrap);
    const img = wrap.querySelector('img') as unknown as FakeElement;
    assert.equal(img.getAttribute('width'), '96');
    assert.equal(img.getAttribute('height'), '64');
    assert.equal(img.getAttribute('loading'), 'lazy');
    assert.equal(img.getAttribute('decoding'), 'async');
    assert.equal((img as unknown as { src: string }).src, '/api/blobs/missing-1?store=main&w=320');
    img.dispatchEvent(new FakeEvent('error'));
    assert.equal(wrap.querySelectorAll('img').length, 0, 'broken <img> replaced by calm fallback stub');
    assert.ok(wrap.querySelector('[data-part="origin-thumb-fallback"]'));

    // parseTaskDetailResponse falls back to baseTask.unblocks only when top-level unblocks is omitted.
    const dFallback = tasksMod.parseTaskDetailResponse({
      task: {
        id: 't-d', title: 'Detail', status: 'in_progress', priority: 1, version: 1, updated_at: 1,
        unblocks: [{ id: 't-u1', exists: true, deleted: false, title: 'U1', status: 'todo' }],
      },
    })!;
    assert.deepEqual(dFallback.unblocks.map((u) => u.id), ['t-u1']);
    const dExplicitEmpty = tasksMod.parseTaskDetailResponse({
      task: {
        id: 't-d', title: 'Detail', status: 'in_progress', priority: 1, version: 1, updated_at: 1,
        unblocks: [{ id: 't-u1', exists: true, deleted: false, title: 'U1', status: 'todo' }],
      },
      unblocks: [],
    })!;
    assert.deepEqual(dExplicitEmpty.unblocks, []);
  });

  it('EC3 & EC5b: mounted Flow domino toggle + Escape clear, Compass recenter, and compact detail Neighborhood', async () => {
    const hostEl = fakeDoc.createElement('div');
    fakeDoc.body.append(hostEl);
    const paramsSig = mkParamsHandle({ view: 'tasks', tab: 'explore', lens: 'flow' });
    const navCalls: Array<{ next: Record<string, string>; replace: boolean }> = [];
    let rpcWrites = 0;
    const ac = new AbortController();
    const client = {
      fetch: async (url: string, init?: RequestInit) => {
        if (init?.method && init.method !== 'GET') rpcWrites += 1;
        if (url.includes('/api/tasks/t-zero')) {
          return new Response(JSON.stringify({
            ok: true,
            store_id: 'default',
            task: { id: 't-zero', title: 'Zero deps', status: 'todo', priority: 2, version: 1, updated_at: 10 },
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({
          ok: true,
          store_id: 'default',
          tasks: [
            {
              id: 't-root-gate', title: 'Gate CL', status: 'approved', priority: 0, version: 1, updated_at: 1000,
              change: { submitted_change: 'cl/777', state: 'Awaiting promote' },
              file_scopes: ['packages/tasks/ui/tasks_explore.ts'],
            },
            {
              id: 't-held', title: 'Dependent slice', status: 'todo', priority: 1, version: 1, updated_at: 900,
              depends_on: ['t-root-gate'],
              prerequisites: [{ id: 't-root-gate', exists: true, title: 'Gate CL', status: 'approved', state: 'submitted', resolved: false }],
            },
          ],
          total: 2,
          has_more: false,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };
    const board = tasksMod.mountTasksBoard(
      hostEl as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: paramsSig,
        state: { sync: reactive.signal({ phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' }) },
        signal: ac.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      {
        client,
        navigate: (next, opts) => {
          navCalls.push({ next: next as Record<string, string>, replace: Boolean(opts?.replace) });
          paramsSig.value = { ...paramsSig.peek(), ...(next as Record<string, string>) };
        },
        loadExploreModule: async () => exploreMod,
      },
    );
    await new Promise((r) => setTimeout(r, 40));

    // Toggle gate simulation -> dependent flips to `ready` with 0 writes/RPCs.
    const simToggle = hostEl.querySelector('[data-part="gate-sim-toggle"][data-gate-id="t-root-gate"]')!;
    assert.ok(simToggle, 'gate simulation toggle rendered');
    simToggle.dispatchEvent(new FakeEvent('click', { bubbles: true }));
    assert.equal(rpcWrites, 0, 'domino simulation triggers 0 writes');
    assert.ok(hostEl.querySelector('[data-part="flow-sim-banner"]'), 'simulation banner shown');
    const heldRow = hostEl.querySelector('.imp-tasks-flow-row[data-task-id="t-held"]')!;
    assert.equal(heldRow.dataset['simState'], 'ready');

    // Escape clears active simulation when !task && !focus without dropping lens=flow.
    fakeDoc.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true }));
    assert.equal(hostEl.querySelector('[data-part="flow-sim-banner"]'), null, 'Escape cleared simulation');
    assert.equal(paramsSig.peek()['lens'], 'flow', 'Escape preserved lens=flow');

    // Click task row -> pushes history to Task Compass (replace: false) -> neighbor click recenters.
    hostEl.querySelector('.imp-tasks-flow-row-main[data-task-id="t-root-gate"]')!.dispatchEvent(new FakeEvent('click', { bubbles: true }));
    assert.equal(paramsSig.peek()['focus'], 't-root-gate');
    assert.equal(navCalls.at(-1)?.replace, false, 'Compass focus pushes history for Back');
    assert.ok(hostEl.querySelector('[data-part="task-compass"][data-compass-task-id="t-root-gate"]'));
    hostEl.querySelector('.imp-tasks-compass-neighbor-btn[data-task-id="t-held"]')!.dispatchEvent(new FakeEvent('click', { bubbles: true }));
    assert.equal(paramsSig.peek()['focus'], 't-held');
    assert.ok(hostEl.querySelector('[data-part="task-compass"][data-compass-task-id="t-held"]'));

    // Detail Neighborhood omitted on a task with 0 deps/unblocks/overlaps/superseded/hold.
    const detHost = fakeDoc.createElement('div');
    fakeDoc.body.append(detHost);
    const detAc = new AbortController();
    tasksMod.mountTasksDetail(
      detHost as unknown as HTMLElement,
      {
        paneId: 'task-detail',
        params: mkParamsHandle({ view: 'tasks', task: 't-zero' }),
        state: {},
        signal: detAc.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      { client },
    );
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(detHost.querySelector('[data-part="detail-neighborhood"]'), null, 'Neighborhood omitted on 0-dep task');

    detAc.abort();
    detHost.remove();
    board.dispose();
    ac.abort();
    hostEl.remove();
  });
});

describe('EX2 S3 — Asks lens, feedback-walk storyboard, true channels, 24h receipts & Map thread dissolve', () => {
  it('EC1: feedback walk <= 20m boundary (unsorted), 20m+1ms split, author/space/unknown/non-feedback isolation, and single-item solo fallback', () => {
    const base = 1_798_400_000_000;
    const GAP = 1_200_000;
    const mkFb = (
      id: string,
      author: string | null | undefined,
      createdMs: number | null,
      view: string,
      extra: Record<string, unknown> = {},
    ) => mkTask({
      id,
      title: `Feedback ${id}`,
      status: 'in_progress',
      origin_message_id: `fb-${id}`,
      origin_context: { view, url: `/?view=${view}` },
      origins: [{
        handle: `node:fb-${id}`,
        id: `fb-${id}`,
        exists: true,
        deleted: false,
        author: author ?? null,
        channel: 'imp::flywheel',
        thread_id: `fb-${id}`,
        created_at_ms: createdMs,
        is_feedback: true,
        context_view: view,
        context_url: `/?view=${view}`,
        image_preview: { url: `/api/blobs/blob-${id}`, mime_type: 'image/png', filename: `${id}.png` },
      }],
      ...extra,
    });

    // Unsorted input: a3 (t+20m), a1 (t+0), a2 (t+10m) chain into 1 walk; a4 (t+40m+1ms) splits -> single item -> solo.
    // Exact 20m gap between a2 (t+10m) and a3 (t+30m) chains; a4 at t+50m+1ms is 20m+1ms after a3 so splits.
    const tasks = [
      mkFb('a3', 'human:alice', base + 30 * 60_000, 'settings'),
      mkFb('a1', 'human:alice', base, 'views'),
      mkFb('a2', 'alice', base + 10 * 60_000, 'views'),
      mkFb('a4', 'human:alice', base + 30 * 60_000 + GAP + 1, 'tasks'),
      // Same timestamp, different human author -> separate walk (2 items for bob).
      mkFb('b1', 'human:bob', base + 60_000, 'flywheel'),
      mkFb('b2', 'human:bob', base + 120_000, 'flywheel'),
      // Same author (alice), different space -> never merges with default-space alice walk.
      mkFb('sp1', 'human:alice', base + 30_000, 'views', { storeId: 'shared-space' }),
      // Missing / blank author -> never merges into a walk.
      mkFb('unk1', '   ', base + 10_000, 'views'),
      mkFb('unk2', null, base + 20_000, 'views'),
      // Automated / agent author -> never joins a human feedback walk.
      mkFb('bot1', 'agent:flywheel-health', base + 15_000, 'flywheel'),
      mkFb('bot2', 'store', base + 25_000, 'flywheel'),
      // Non-feedback origin (`is_feedback: false`) -> never joins a feedback walk.
      mkTask({
        id: 'nf1',
        title: 'Health finding 1',
        status: 'in_progress',
        origins: [{
          handle: 'node:nf-1', id: 'nf-1', exists: true, deleted: false, author: 'human:alice',
          channel: 'main', thread_id: 'nf-1', created_at_ms: base + 5_000, is_feedback: false,
        }],
      }),
      // Missing created_at_ms -> never crashes or merges into a walk.
      mkFb('nots1', 'human:alice', null, 'views'),
    ];

    const asks = exploreMod.projectAsksView(tasks, { nowMs: base + 3_600_000, horizon: 'now' });
    assert.equal(asks.openTotal, tasks.length);
    assert.equal(asks.coveredOpen, tasks.length, 'exact N/N open-leaf coverage');
    assert.equal(
      asks.walksLeafCount + asks.threadsLeafCount + asks.initiativesLeafCount + asks.soloLeafCount,
      asks.openTotal,
      'walks + threads + initiatives + solo = N',
    );
    assert.equal(asks.walks.length, 2, 'only alice (3) and bob (2) form multi-step feedback walks');

    const aliceWalk = asks.walks.find((w) => w.authorKey === 'alice')!;
    assert.ok(aliceWalk, 'alice walk present');
    assert.deepEqual(aliceWalk.items.map((i) => i.task.id), ['a1', 'a2', 'a3'], 'unsorted items sorted chronologically and chained at <= 20m');
    assert.equal(aliceWalk.spanMs, 30 * 60_000);
    assert.deepEqual(aliceWalk.stops.map((s) => `${s.view}:${s.count}`), ['views:2', 'settings:1']);

    const bobWalk = asks.walks.find((w) => w.authorKey === 'bob')!;
    assert.ok(bobWalk, 'bob walk isolated from alice');
    assert.deepEqual(bobWalk.items.map((i) => i.task.id), ['b1', 'b2']);

    const soloIds = asks.solo.map((i) => i.task.id).sort();
    assert.deepEqual(soloIds, ['a4', 'bot1', 'bot2', 'nf1', 'nots1', 'sp1', 'unk1', 'unk2'], 'split/other-space/unknown/agent/non-feedback/missing-ts stay solo');
  });

  it('EC2: deterministic 4-tier N/N precedence (initiatives -> walks -> threads -> solo), legacy wrapper collapse & Map thread dissolve', () => {
    const base = 1_798_400_000_000;
    const tasks = [
      // Multi-child initiative (1 open + 1 done = 2 leaves -> stays intact in Tier 1 even though leaf has feedback origin).
      mkTask({ id: 'init-1', title: 'Explore v2', is_container: true, children_ids: ['i-open', 'i-done'] }),
      mkTask({
        id: 'i-open', parent_id: 'init-1', title: 'Initiative feedback slice', status: 'in_progress',
        origin_thread_id: 'th-shared',
        origins: [{
          handle: 'node:fb-i', id: 'fb-i', exists: true, deleted: false, author: 'human:alice',
          channel: 'main', thread_id: 'th-shared', created_at_ms: base, is_feedback: true, context_view: 'tasks',
        }],
      }),
      mkTask({ id: 'i-done', parent_id: 'init-1', title: 'Initiative done slice', status: 'done', completed_at_ms: base - 10_000 }),
      // Collapsed 1-child legacy wrapper (`goal-auto-*`) -> NOT an initiative; child joins feedback walk!
      mkTask({ id: 'goal-auto-99', title: 'Legacy wrapper', is_container: true, children_ids: ['w-1'] }),
      mkTask({
        id: 'w-1', parent_id: 'goal-auto-99', title: 'Walk item 1', status: 'in_progress',
        origin_thread_id: 'th-shared',
        origins: [{
          handle: 'node:fb-w1', id: 'fb-w1', exists: true, deleted: false, author: 'human:alice',
          channel: 'imp::flywheel', thread_id: 'th-shared', created_at_ms: base + 60_000, is_feedback: true, context_view: 'views',
        }],
      }),
      mkTask({
        id: 'w-2', title: 'Walk item 2', status: 'todo',
        origin_thread_id: 'th-shared',
        origins: [{
          handle: 'node:fb-w2', id: 'fb-w2', exists: true, deleted: false, author: 'human:alice',
          channel: 'imp::flywheel', thread_id: 'th-shared', created_at_ms: base + 120_000, is_feedback: true, context_view: 'tasks',
        }],
      }),
      // Shared #main conversation thread (channel: null -> #main, non-feedback).
      mkTask({
        id: 'th-1', title: 'Thread slice 1', status: 'in_progress', channel: 'imp::flywheel', origin_thread_id: 'msg-main-1',
        origins: [{
          handle: 'node:msg-main-1', id: 'msg-main-1', exists: true, deleted: false, author: 'human:alice',
          channel: null, thread_id: 'msg-main-1', title: 'Views spec discussion', created_at_ms: base - 50_000, is_feedback: false,
        }],
      }),
      mkTask({
        id: 'th-2', title: 'Thread slice 2', status: 'todo', channel: 'imp::flywheel', origin_thread_id: 'msg-main-1',
        origins: [{
          handle: 'node:msg-reply-2', id: 'msg-reply-2', exists: true, deleted: false, author: 'human:alice',
          channel: null, thread_id: 'msg-main-1', text: 'Follow-up reply', created_at_ms: base - 40_000, is_feedback: false,
        }],
      }),
      // Solo unlinked task.
      mkTask({ id: 'solo-1', title: 'Unlinked solo', status: 'todo', areas: ['store'] }),
    ];

    // Server workstream with kind: "thread" and channel: null.
    const serverThreadWs = {
      id: 'thread:msg-main-1', kind: 'thread' as const, title: 'Views spec discussion',
      done_count: 0, total_count: 2, leaf_counts: { in_progress: 1, todo: 1 }, active_agents: [],
      critical_blocker: null, areas: ['views'],
      origin_thread: { id: 'msg-main-1', channel: null, title: 'Views spec discussion' },
      completed: false, task_ids: ['th-1', 'th-2'], updated_at: base, priority: 1,
    };

    const mapProj = exploreMod.projectExploreView(tasks, { workstreams: [serverThreadWs], nowMs: base + 1_000, horizon: 'now' });
    assert.equal(mapProj.workstreams.some((w) => w.kind === 'thread'), false, 'Map dissolves active thread workstreams into territories');
    assert.equal(mapProj.pulse.coveredOpen, mapProj.pulse.openTotal, 'Map retains exact N/N coverage after dissolving thread ws');
    assert.equal(mapProj.originThreadsById.get('msg-main-1')?.channel, null, 'ExploreViewProjection preserves server origin_thread metadata');

    const asks = exploreMod.projectAsksView(tasks, {
      nowMs: base + 1_000,
      horizon: 'now',
      originThreadsById: mapProj.originThreadsById,
    });
    assert.equal(asks.openTotal, 6);
    assert.equal(asks.coveredOpen, 6);
    assert.equal(asks.initiatives.length, 1);
    assert.equal(asks.initiatives[0]!.containerId, 'init-1');
    assert.deepEqual(asks.initiatives[0]!.items.map((i) => i.task.id), ['i-open']);
    assert.equal(asks.walks.length, 1);
    assert.deepEqual(asks.walks[0]!.items.map((i) => i.task.id), ['w-1', 'w-2'], 'collapsed legacy wrapper child joins walk; i-open not double-counted');
    assert.equal(asks.threads.length, 1);
    assert.equal(asks.threads[0]!.threadId, 'msg-main-1');
    assert.equal(asks.threads[0]!.channel, 'main', 'channel: null displays/links as #main (never imp::flywheel)');
    assert.deepEqual(asks.threads[0]!.items.map((i) => i.task.id), ['th-1', 'th-2']);
    assert.deepEqual(asks.solo.map((i) => i.task.id), ['solo-1']);
  });

  it('EC3 & EC4: 24h shipped receipts strictly filter completed_at_ms, calm empty state when 0 shipped, unsafe/deleted origin stubs & Compass Thread true channel', async () => {
    const now = Date.now();
    const tasks = [
      // Active open task with deleted origin + unsafe SVG preview on another task.
      mkTask({
        id: 't-del-orig', title: 'Deleted origin ask', status: 'in_progress', channel: 'imp::flywheel',
        origins: [{ handle: 'node:gone-1', id: 'gone-1', exists: false, deleted: true, stub: 'Origin message deleted' }],
      }),
      mkTask({
        id: 't-unsafe-img', title: 'Unsafe preview ask', status: 'in_progress',
        origins: [{
          handle: 'node:fb-svg', id: 'fb-svg', exists: true, deleted: false, author: 'human:alice',
          channel: null, thread_id: 'fb-svg', created_at_ms: now - 300_000, is_feedback: true,
          image_preview: { url: '/api/blobs/bad-svg', mime_type: 'image/svg+xml', filename: 'x.svg' },
        }],
      }),
      // Shipped within 24h (with submitted_change) + older sibling outside 24h (must NOT leak into 24h receipts!).
      mkTask({
        id: 't-ship-24h', title: 'Shipped ask within 24h', status: 'done', completed_at_ms: now - 3_600_000,
        resolution: 'already_shipped',
        change: { submitted_change: 'chg-999', conflict_files: [] },
        origin_thread_id: 'msg-ship-root',
        channel: 'imp::flywheel',
        origins: [{
          handle: 'node:msg-ship-root', id: 'msg-ship-root', exists: true, deleted: false, author: 'human:alice',
          channel: null, thread_id: 'msg-ship-root', title: 'Shipped #main ask', created_at_ms: now - 7_200_000, is_feedback: false,
        }],
      }),
      mkTask({
        id: 't-ship-old', title: 'Old shipped sibling 3d ago', status: 'done', completed_at_ms: now - 3 * 86_400_000,
        origin_thread_id: 'msg-ship-root',
        change: { submitted_change: 'chg-001', conflict_files: [] },
        origins: [{
          handle: 'node:msg-ship-root', id: 'msg-ship-root', exists: true, deleted: false, author: 'human:alice',
          channel: null, thread_id: 'msg-ship-root', title: 'Shipped #main ask', created_at_ms: now - 4 * 86_400_000, is_feedback: false,
        }],
      }),
    ];

    const asks24h = exploreMod.projectAsksView(tasks, { nowMs: now, horizon: '24h' });
    assert.equal(asks24h.receiptMode, true);
    assert.equal(asks24h.landedInWindowTotal, 1, 'only 24h completed task enters 24h receipts (3d sibling excluded)');
    assert.equal(asks24h.receipts.solo.length, 1);
    assert.equal(asks24h.receipts.solo[0]!.task.id, 't-ship-24h');
    assert.equal(asks24h.receipts.solo[0]!.changeRef, 'chg-999');
    assert.equal(asks24h.receipts.solo[0]!.originChannel, 'main');

    const asks7d = exploreMod.projectAsksView(tasks, { nowMs: now, horizon: '7d' });
    assert.equal(asks7d.landedInWindowTotal, 2, '7d includes both 24h and 3d completed tasks grouped by shared thread');
    assert.equal(asks7d.receipts.threads.length, 1);
    assert.equal(asks7d.receipts.threads[0]!.channel, 'main');

    // Mounted Asks lens: renders 24h receipts, calm stubs, zero nested <a> in <button>, and Compass Thread true-channel navigation.
    const hostEl = fakeDoc.createElement('div');
    fakeDoc.body.append(hostEl);
    const paramsSig = mkParamsHandle({ view: 'tasks', tab: 'explore', lens: 'asks', horizon: '24h' });
    const navCalls: Array<Record<string, string>> = [];
    const ac = new AbortController();
    let payloadTasks = tasks;
    const client = {
      fetch: async () => new Response(JSON.stringify({
        ok: true,
        store_id: 'default',
        tasks: payloadTasks,
        total: payloadTasks.length,
        has_more: false,
      }), { status: 200, headers: { 'content-type': 'application/json' } }),
    };
    const board = tasksMod.mountTasksBoard(
      hostEl as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: paramsSig,
        state: { sync: reactive.signal({ phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' }) },
        signal: ac.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      {
        client,
        navigate: (next) => {
          navCalls.push(next as Record<string, string>);
          paramsSig.value = { ...paramsSig.peek(), ...(next as Record<string, string>) };
        },
        loadExploreModule: async () => exploreMod,
      },
    );
    await new Promise((r) => setTimeout(r, 40));

    assert.ok(hostEl.querySelector('[data-part="asks-receipts"]'), '24h shipped receipts section rendered');
    assert.ok(hostEl.textContent.includes('chg-999'), 'submitted_change surfaced in 24h receipts');
    assert.equal(hostEl.textContent.includes('chg-001'), false, 'older 3d sibling not leaked into 24h receipts');
    assert.equal(hostEl.querySelectorAll('img').length, 0, 'unsafe SVG & deleted origin emit 0 <img> elements');
    assert.ok(hostEl.querySelector('[data-part="origin-thumb-stub"]'), 'calm stub rendered for deleted/unsafe origin');

    // Compass Thread button true-channel fix: #main origin thread navigates to channel="main", not task.channel="imp::flywheel".
    paramsSig.value = { view: 'tasks', tab: 'explore', lens: 'asks', horizon: '24h', focus: 't-ship-24h' };
    await new Promise((r) => setTimeout(r, 30));
    const compassBack = hostEl.querySelector('[data-action="compass-back"]');
    assert.ok(compassBack && compassBack.textContent.includes('Asks'), 'Compass back crumb says Asks when lens=asks');
    const threadBtn = hostEl.querySelectorAll('imp-button').find((b) => b.dataset['action'] === 'open-thread');
    assert.ok(threadBtn, 'Compass Thread action rendered');
    threadBtn.dispatchEvent(new FakeEvent('imp-action', { bubbles: true }));
    const lastNav = navCalls.at(-1);
    assert.equal(lastNav?.['view'], 'chat');
    assert.equal(lastNav?.['channel'], 'main', 'Compass Thread button uses origin #main channel rather than task channel');
    assert.equal(lastNav?.['thread'], 'msg-ship-root');

    // Calm empty state when 0 tasks shipped in 24h, plus has_more load-more append without duplicates.
    client.fetch = async (url: string) => {
      if (url.includes('cursor_id=t-del-orig')) {
        return new Response(JSON.stringify({
          ok: true,
          store_id: 'default',
          tasks: [tasks[0]!, tasks[2]!],
          total: 2,
          has_more: false,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      }
      return new Response(JSON.stringify({
        ok: true,
        store_id: 'default',
        tasks: [tasks[0]!],
        total: 2,
        has_more: true,
        next_cursor_ts: tasks[0]!.updated_at,
        next_cursor_id: 't-del-orig',
      }), { status: 200, headers: { 'content-type': 'application/json' } });
    };
    payloadTasks = [tasks[0]!];
    paramsSig.value = { view: 'tasks', tab: 'explore', lens: 'asks', horizon: '24h', focus: '' };
    await board.refresh(true);
    await new Promise((r) => setTimeout(r, 30));
    assert.ok(hostEl.querySelector('[data-part="asks-receipts-empty"]'), 'calm empty state when 0 shipped in 24h');
    const loadMoreBtn = hostEl.querySelector('[data-part="explore-load-more"] imp-button');
    assert.ok(loadMoreBtn, 'has_more renders Load more tasks button on Asks lens');
    loadMoreBtn.dispatchEvent(new FakeEvent('imp-action', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(hostEl.querySelectorAll('.imp-tasks-asks-row[data-task-id="t-del-orig"]').length, 1, 'load-more appends without duplicating existing tasks');
    assert.equal(hostEl.querySelectorAll('.imp-tasks-asks-row[data-task-id="t-ship-24h"]').length, 1, 'load-more appends new 24h receipt task');
    assert.equal(hostEl.querySelector('[data-part="explore-load-more"]'), null, 'Load more disappears once has_more is false');

    board.dispose();
    ac.abort();
    hostEl.remove();
  });

  it('S4b: renders canonical S4a leaf-count strip in Explore when unfiltered and hides it when filtered', async () => {
    const hostEl = document.createElement('div');
    document.body.appendChild(hostEl);
    const paramsSig = mkParamsHandle({ view: 'tasks', tab: 'explore', lens: 'map' });
    const ac = new AbortController();
    const client = {
      fetch: async () => new Response(JSON.stringify({
        ok: true,
        store_id: 'default',
        tasks: [{ id: 't-1', title: 'Leaf task', status: 'in_progress', priority: 2, version: 1, tags: ['ui'], updated_at: 1_700_000_000_000, created_at: 1_700_000_000_000 }],
        total: 1,
        has_more: false,
        stage_counts: { blocked: 2, in_progress: 1, in_review: 0, approved: 3, submitted: 4, todo: 2, done: 8, cancelled: 1 },
        hold_counts: { waiting_on_dep: 1, held_external: 1, awaiting_decision: 0, failed_parked: 0 },
      }), { status: 200, headers: { 'content-type': 'application/json' } }),
    };
    const board = tasksMod.mountTasksBoard(
      hostEl as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: paramsSig,
        state: { sync: reactive.signal({ phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' }) },
        signal: ac.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      { client, navigate: () => undefined },
    );
    await board.refresh(true);
    await new Promise((r) => setTimeout(r, 30));
    const strip = hostEl.querySelector('[data-part="explore-leaf-counts"]');
    assert.ok(strip, 'explore-leaf-counts rendered when unfiltered');
    assert.equal(strip.textContent, '3 approved \u00b7 4 submitted \u00b7 8 done \u00b7 1 cancelled \u00b7 1 held externally \u00b7 1 on deps');

    paramsSig.value = { view: 'tasks', tab: 'explore', lens: 'map', q: 'Leaf' };
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(hostEl.querySelector('[data-part="explore-leaf-counts"]'), null, 'hidden when filtered');

    board.dispose();
    ac.abort();
    hostEl.remove();
  });
});

describe('EX2 S2b — Scoped detail Neighborhood cache, code-unlocked hold, #main origin & Asks P3 copy', () => {
  const mkDetailClient = (detailPayload: Record<string, unknown>, boardTasks: readonly Record<string, unknown>[] = []) => ({
    fetch: async (url: string) => {
      const body = url.includes('/api/tasks?')
        ? { ok: true, store_id: 'default', tasks: boardTasks, total: boardTasks.length, has_more: false }
        : { ok: true, ...detailPayload };
      return new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
    },
  });

  const mountDetail = (
    client: { fetch: (url: string) => Promise<Response> },
    taskId: string,
    opts?: {
      readonly storeId?: string;
      readonly paramStoreId?: string;
      readonly viewer?: string;
      readonly getViewer?: () => string;
      readonly navigate?: (args: Record<string, string>) => void;
      readonly syncSig?: ReturnType<typeof reactive.signal<{ phase: 'live' | 'offline' | 'auth_required'; lastSeq: number; pendingCount: number; conflictCount: number; unknownCount: number; uiUpdateAvailable: null; storeId: string }>>;
    },
  ) => {
    const el = fakeDoc.createElement('div');
    fakeDoc.body.append(el);
    const ac = new AbortController();
    const sync = opts?.syncSig ?? reactive.signal({
      phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: opts?.storeId ?? 'default',
    });
    const paramsSig = mkParamsHandle({
      view: 'tasks',
      task: taskId,
      ...(opts?.paramStoreId ? { store_id: opts.paramStoreId } : {}),
    });
    const viewerFn = opts?.getViewer ?? (opts?.viewer ? () => opts.viewer! : undefined);
    const handle = tasksMod.mountTasksDetail(
      el as unknown as HTMLElement,
      {
        paneId: 'tasks-detail',
        params: paramsSig,
        state: { sync, ...(opts?.viewer ? { viewer: reactive.signal(opts.viewer) } : {}) },
        signal: ac.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      {
        client,
        ...(opts?.navigate ? { navigate: opts.navigate } : {}),
        ...(viewerFn ? { getViewerUserName: viewerFn } : {}),
      },
    );
    return {
      el,
      sync,
      paramsSig,
      handle,
      dispose: () => { handle.dispose(); ac.abort(); el.remove(); },
    };
  };

  const mountBoard = (
    client: { fetch: (url: string) => Promise<Response> },
    opts?: {
      readonly storeId?: string;
      readonly viewer?: string;
      readonly getViewer?: () => string;
      readonly spaces?: readonly Record<string, unknown>[];
      readonly lens?: string;
      readonly horizon?: string;
      readonly navigate?: (args: Record<string, string>) => void;
      readonly syncSig?: ReturnType<typeof reactive.signal<{ phase: 'live' | 'offline' | 'auth_required'; lastSeq: number; pendingCount: number; conflictCount: number; unknownCount: number; uiUpdateAvailable: null; storeId: string }>>;
    },
  ) => {
    const el = fakeDoc.createElement('div');
    fakeDoc.body.append(el);
    const ac = new AbortController();
    const sync = opts?.syncSig ?? reactive.signal({
      phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: opts?.storeId ?? 'default',
    });
    const paramsSig = mkParamsHandle({
      view: 'tasks', tab: 'explore', lens: opts?.lens ?? 'map', horizon: opts?.horizon ?? 'now',
    });
    const viewerFn = opts?.getViewer ?? (opts?.viewer ? () => opts.viewer! : undefined);
    const handle = tasksMod.mountTasksBoard(
      el as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: paramsSig,
        state: {
          sync,
          ...(opts?.viewer ? { viewer: reactive.signal(opts.viewer) } : {}),
          ...(opts?.spaces ? { spaces: reactive.signal(opts.spaces) } : {}),
        },
        signal: ac.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      {
        client,
        ...(viewerFn ? { getViewerUserName: viewerFn } : {}),
        navigate: (next) => {
          opts?.navigate?.(next as Record<string, string>);
          paramsSig.value = { ...paramsSig.peek(), ...(next as Record<string, string>) };
        },
        loadExploreModule: async () => exploreMod,
      },
    );
    return {
      el,
      sync,
      paramsSig,
      handle,
      dispose: () => { handle.dispose(); ac.abort(); el.remove(); },
    };
  };

  it('EC1: scopes board peer snapshot to client + TasksCacheScope.key, clears on dispose/resetBoardState/onWipe, and preserves sibling mounted board', async () => {
    const sharedFile = 'packages/tasks/ui/index.ts';
    const targetRaw = {
      id: 't-target', title: 'Target task', status: 'in_progress', priority: 1, version: 1,
      updated_at: 1_798_400_000_000, tags: [], file_scopes: [sharedFile],
      depends_on: [], derived_from: [], origins: [], prerequisites: [],
    };
    const peerRaw = {
      id: 't-peer', title: 'Concurrent peer', status: 'todo', priority: 2, version: 1,
      updated_at: 1_798_400_000_000, tags: [], file_scopes: [sharedFile],
      depends_on: [], derived_from: [], origins: [], prerequisites: [],
    };
    const detailPayload = { store_id: 'default', task: targetRaw, children: [], ancestors: [], relates_to: [], timeline: [] };

    const clientA = mkDetailClient(detailPayload, [targetRaw, peerRaw]);
    const clientB = mkDetailClient(detailPayload, []);

    const boardA = mountBoard(clientA, { viewer: 'alice' });
    await new Promise((r) => setTimeout(r, 40));

    // Same client + same scope sees the peer overlap.
    const detailSame = mountDetail(clientA, 't-target', { viewer: 'alice' });
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(detailSame.el.textContent.includes('Overlap: packages/tasks/ui/index.ts'), 'same client + scope shows overlap');
    assert.ok(detailSame.el.textContent.includes('t-peer'), 'same client + scope links peer id');
    detailSame.dispose();

    // Different client sees 0 peers from clientA.
    const detailOtherClient = mountDetail(clientB, 't-target', { viewer: 'alice' });
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(detailOtherClient.el.textContent.includes('Overlap:'), false, 'separate client sees 0 peers from clientA');
    detailOtherClient.dispose();

    // Different scope.key (viewer bob vs alice) on same client sees 0 peers from boardA.
    const detailOtherScope = mountDetail(clientA, 't-target', { viewer: 'bob' });
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(detailOtherScope.el.textContent.includes('Overlap:'), false, 'different scope.key sees 0 peers from boardA');
    detailOtherScope.dispose();

    // Mount sibling board B on same client + same scope; disposing board A keeps board B snapshot intact.
    const boardB = mountBoard(clientA, { viewer: 'alice' });
    await new Promise((r) => setTimeout(r, 40));
    boardA.dispose();
    const detailAfterA = mountDetail(clientA, 't-target', { viewer: 'alice' });
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(detailAfterA.el.textContent.includes('Overlap: packages/tasks/ui/index.ts'), 'disposing boardA leaves sibling boardB peers intact');
    detailAfterA.dispose();

    // Disposing the last board clears peers so both an already-mounted detail (on refresh) and a new detail see 0 stale overlaps.
    const detailStillMounted = mountDetail(clientA, 't-target', { viewer: 'alice' });
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(detailStillMounted.el.textContent.includes('Overlap: packages/tasks/ui/index.ts'), 'pre-dispose mounted detail shows overlap');
    boardB.dispose();
    await detailStillMounted.handle.refresh();
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(detailStillMounted.el.textContent.includes('Overlap:'), false, 'already-mounted detail drops stale overlap on refresh after board dispose()');
    detailStillMounted.dispose();

    const detailAfterB = mountDetail(clientA, 't-target', { viewer: 'alice' });
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(detailAfterB.el.textContent.includes('Overlap:'), false, 'after last board dispose(), detail sees 0 stale overlaps');
    detailAfterB.dispose();

    // Scope change (resetBoardState) clears stale peers from prior scope.
    const syncSig = reactive.signal({
      phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default',
    });
    const clientScope = {
      fetch: async (url: string) => {
        if (url.includes('/api/tasks?')) {
          const isOther = syncSig.peek().storeId === 'team-b';
          const list = isOther ? [targetRaw] : [targetRaw, peerRaw];
          return new Response(JSON.stringify({
            ok: true, store_id: syncSig.peek().storeId, tasks: list, total: list.length, has_more: false,
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({
          ok: true, store_id: syncSig.peek().storeId, task: { ...targetRaw, store_id: syncSig.peek().storeId },
          children: [], ancestors: [], relates_to: [], timeline: [],
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };
    const boardScope = mountBoard(clientScope, { syncSig });
    await new Promise((r) => setTimeout(r, 40));
    syncSig.value = { ...syncSig.peek(), storeId: 'team-b' };
    await new Promise((r) => setTimeout(r, 40));
    const detailPostScope = mountDetail(clientScope, 't-target', { storeId: 'default' });
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(detailPostScope.el.textContent.includes('Overlap:'), false, 'resetBoardState on scope change clears prior scope peers');
    detailPostScope.dispose();
    boardScope.dispose();

    // Dynamic viewer flip before board's sync/params effect calls resetBoardState must not leak lastScopeKey's peers.
    let dynViewer = 'alice';
    const clientDyn = mkDetailClient(detailPayload, [targetRaw, peerRaw]);
    const boardDyn = mountBoard(clientDyn, { getViewer: () => dynViewer });
    await new Promise((r) => setTimeout(r, 40));
    dynViewer = 'bob';
    const detailDyn = mountDetail(clientDyn, 't-target', { getViewer: () => dynViewer });
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(detailDyn.el.textContent.includes('Target task'), 'detail rendered after dynamic viewer flip');
    assert.equal(detailDyn.el.textContent.includes('Overlap:'), false, 'stale lastScopeKey peers hidden before board resets');
    detailDyn.dispose();
    boardDyn.dispose();

    // auth/purge onWipe clears board peers.
    const clientWipe = mkDetailClient(detailPayload, [targetRaw, peerRaw]);
    const boardWipe = mountBoard(clientWipe);
    await new Promise((r) => setTimeout(r, 40));
    tasksMod.clearTasksMemoryCache(clientWipe, 'purge');
    const detailPostPurge = mountDetail(clientWipe, 't-target');
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(detailPostPurge.el.textContent.includes('Target task'), 'post-purge detail actually rendered target task');
    assert.equal(detailPostPurge.el.textContent.includes('Overlap:'), false, 'purge onWipe clears peer cache');
    detailPostPurge.dispose();
    boardWipe.dispose();

    const clientAuth = mkDetailClient(detailPayload, [targetRaw, peerRaw]);
    const boardAuth = mountBoard(clientAuth);
    await new Promise((r) => setTimeout(r, 40));
    tasksMod.clearTasksMemoryCache(clientAuth, 'auth');
    const detailPostAuth = mountDetail(clientAuth, 't-target');
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(detailPostAuth.el.textContent.includes('Target task'), 'post-auth detail actually rendered target task');
    assert.equal(detailPostAuth.el.textContent.includes('Overlap:'), false, 'auth onWipe clears peer cache');
    detailPostAuth.dispose();
    boardAuth.dispose();
  });

  it('EC2: filters detail overlaps by normalized storeId (direct + mounted multi-space & single-space), excludes submitted/superseded/terminal/container/linked peers & boilerplate globs', async () => {
    const mkSec = (label: string) => {
      const s = fakeDoc.createElement('section');
      s.dataset['label'] = label;
      return s as unknown as HTMLElement;
    };
    const mkLink = (label: string, id: string) => {
      const a = fakeDoc.createElement('a');
      a.textContent = label;
      a.dataset['taskId'] = id;
      return a as unknown as HTMLElement;
    };
    const boilerplateScopes = [
      '**', '*', 'clients/web/*', 'clients/web/**', 'clients/web/dist', 'clients/web/dist/**', '**/dist/**',
      'plugins/x/ui/dist/**', 'Cargo.lock', 'package-lock.json', 'pnpm-lock.yaml', 'yarn.lock',
    ];
    const targetDefault = mkTask({
      id: 't-main', status: 'in_progress', file_scopes: ['packages/tasks/ui/index.ts', ...boilerplateScopes],
      depends_on: ['t-linked'],
    });
    const peers = [
      mkTask({ id: 't-same-default', status: 'todo', storeId: 'default', file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-same-empty', status: 'todo', storeId: '', file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-other-store', status: 'todo', storeId: 'team-a', file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-submitted', status: 'approved', storeId: 'default', change: { submitted_change: 'chg-100', conflict_files: [] }, file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-superseded', status: 'todo', storeId: 'default', tags: ['superseded'], file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-cancelled', status: 'cancelled', storeId: 'default', file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-done', status: 'done', storeId: 'default', file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-container', status: 'in_progress', storeId: 'default', is_container: true, children_ids: ['x'], file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-linked', status: 'in_progress', storeId: 'default', file_scopes: ['packages/tasks/ui/index.ts'] }),
      mkTask({ id: 't-boilerplate-only', status: 'todo', storeId: 'default', file_scopes: boilerplateScopes }),
    ];

    const sec = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document,
      targetDefault,
      0,
      peers,
      () => false,
      mkSec,
      mkLink,
      () => undefined,
    );
    assert.ok(sec, 'Neighborhood rendered for valid same-store overlap');
    const text = sec.textContent ?? '';
    assert.ok(text.includes('Overlap: packages/tasks/ui/index.ts'), 'same-store (undefined vs default) overlap shown');
    assert.ok(text.includes('t-same-default'), 'eligible default peer linked');
    assert.ok(text.includes('t-same-empty'), 'eligible empty-storeId peer linked as default');
    for (const excluded of ['t-other-store', 't-submitted', 't-superseded', 't-cancelled', 't-done', 't-container', 't-linked', 't-boilerplate-only']) {
      assert.equal(text.includes(excluded), false, `peer ${excluded} must be excluded`);
    }
    for (const bp of boilerplateScopes) {
      assert.equal(text.includes(`Overlap: ${bp}`), false, `boilerplate scope ${bp} must never trigger overlap`);
    }

    // Same non-default storeId ('team-a' vs 'team-a') matches.
    const targetTeamA = mkTask({ id: 't-ta-1', status: 'in_progress', storeId: 'team-a', file_scopes: ['packages/tasks/ui/index.ts'] });
    const secTeamA = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document,
      targetTeamA,
      0,
      peers,
      () => false,
      mkSec,
      mkLink,
      () => undefined,
    );
    assert.ok(secTeamA && (secTeamA.textContent ?? '').includes('t-other-store'), 'team-a matches team-a peer');
    assert.equal((secTeamA?.textContent ?? '').includes('t-same-default'), false, 'team-a excludes default-store peer');
    assert.equal((secTeamA?.textContent ?? '').includes('t-same-empty'), false, 'team-a excludes empty-storeId peer');

    // Mounted multi-space tasks.detail: parseTaskDetailResponse keeps store_id at top level (task.storeId undefined).
    const sharedFile = 'packages/tasks/ui/index.ts';
    const mkRaw = (id: string, title: string) => ({
      id, title, status: 'in_progress', priority: 1, version: 1,
      updated_at: Date.now() - 5_000, tags: [], file_scopes: [sharedFile],
      depends_on: [], derived_from: [], origins: [], prerequisites: [],
    });
    const defPeer = mkRaw('t-def-peer', 'Default space peer');
    const taTarget = mkRaw('t-ta-1', 'Team A target');
    const taPeer = mkRaw('t-ta-peer', 'Team A peer');
    const multiClient = {
      fetch: async (url: string) => {
        if (url.includes('/api/tasks?')) {
          const isTeamA = url.includes('store_id=team-a');
          const list = isTeamA ? [taTarget, taPeer] : [defPeer];
          return new Response(JSON.stringify({
            ok: true, store_id: isTeamA ? 'team-a' : 'default', tasks: list, total: list.length, has_more: false,
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        if (url.includes('/api/tasks/t-ta-1')) {
          return new Response(JSON.stringify({
            ok: true, store_id: 'team-a', task: taTarget, children: [], ancestors: [], relates_to: [], timeline: [],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({
          ok: true, store_id: 'default', task: mkRaw('t-def-1', 'Default target'),
          children: [], ancestors: [], relates_to: [], timeline: [],
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };
    const multiBoard = mountBoard(multiClient, {
      storeId: 'default',
      spaces: [
        { id: 'default', displayName: 'Personal', isPrimary: true, isShared: false, health: 'live' },
        { id: 'team-a', displayName: 'Team A', isPrimary: false, isShared: true, health: 'live' },
      ],
    });
    await new Promise((r) => setTimeout(r, 60));

    const multiDetailTa = mountDetail(multiClient, 't-ta-1', { storeId: 'default', paramStoreId: 'team-a' });
    await new Promise((r) => setTimeout(r, 60));
    assert.ok(multiDetailTa.el.textContent.includes('Team A target'), 'mounted team-a detail rendered');
    assert.ok(multiDetailTa.el.textContent.includes('t-ta-peer'), 'mounted team-a detail matches tagged team-a peer');
    assert.equal(multiDetailTa.el.textContent.includes('t-def-peer'), false, 'mounted team-a detail excludes default-store peer');
    multiDetailTa.dispose();

    const multiDetailDef = mountDetail(multiClient, 't-def-1', { storeId: 'default' });
    await new Promise((r) => setTimeout(r, 60));
    assert.ok(multiDetailDef.el.textContent.includes('Default target'), 'mounted default detail rendered');
    assert.ok(multiDetailDef.el.textContent.includes('t-def-peer'), 'mounted default detail matches default peer');
    assert.equal(multiDetailDef.el.textContent.includes('t-ta-peer'), false, 'mounted default detail excludes team-a peer');
    multiDetailDef.dispose();
    multiBoard.dispose();

    // Mounted single-space non-default board ('team-b'): untagged board rows still match their own 'team-b' detail task.
    const tbTarget = mkRaw('t-tb-1', 'Team B target');
    const tbPeer = mkRaw('t-tb-peer', 'Team B peer');
    const singleTbClient = {
      fetch: async (url: string) => {
        if (url.includes('/api/tasks?')) {
          return new Response(JSON.stringify({
            ok: true, store_id: 'team-b', tasks: [tbTarget, tbPeer], total: 2, has_more: false,
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response(JSON.stringify({
          ok: true, store_id: 'team-b', task: tbTarget, children: [], ancestors: [], relates_to: [], timeline: [],
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      },
    };
    const tbBoard = mountBoard(singleTbClient, { storeId: 'team-b' });
    await new Promise((r) => setTimeout(r, 40));
    const tbDetail = mountDetail(singleTbClient, 't-tb-1', { storeId: 'team-b' });
    await new Promise((r) => setTimeout(r, 40));
    assert.ok(tbDetail.el.textContent.includes('Team B target'), 'mounted single-space team-b detail rendered');
    assert.ok(tbDetail.el.textContent.includes('t-tb-peer'), 'single-space team-b detail matches untagged team-b peer');
    tbDetail.dispose();
    tbBoard.dispose();
  });

  it('EC3: excludes resolved=true code-unlocked prereqs, preserves !isShown dedup, and collapses/truncates unshown blocked_reason', async () => {
    const mkSec = (label: string) => {
      const s = fakeDoc.createElement('section');
      s.dataset['label'] = label;
      return s as unknown as HTMLElement;
    };
    const mkLink = (label: string, id: string) => {
      const a = fakeDoc.createElement('a');
      a.textContent = label;
      a.dataset['taskId'] = id;
      return a as unknown as HTMLElement;
    };

    // Code-unlocked prereq (state: 'submitted', resolved: true) -> 0/1 prereqs open, no Blocked by.
    const tUnlocked = mkTask({
      id: 't-unlocked', status: 'todo',
      prerequisites: [{ id: 'p-sub-ok', exists: true, title: 'Prereq 1', status: 'approved', state: 'submitted', resolved: true }],
    });
    const secUnlocked = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document, tUnlocked, 0, [], () => false, mkSec, mkLink, () => undefined,
    );
    assert.ok(secUnlocked);
    assert.ok((secUnlocked.textContent ?? '').includes('0/1 prereqs open'), 'resolved=true prereq counts as closed');
    assert.equal((secUnlocked.textContent ?? '').includes('Blocked by p-sub-ok'), false, 'no Blocked by badge for resolved=true prereq');

    // Submitted prereq with resolved: false stays open.
    const tStillBlocked = mkTask({
      id: 't-still-blocked', status: 'blocked',
      prerequisites: [{ id: 'p-sub-hold', exists: true, title: 'Prereq 2', status: 'approved', state: 'submitted', resolved: false }],
    });
    const secStillBlocked = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document, tStillBlocked, 0, [], () => false, mkSec, mkLink, () => undefined,
    );
    assert.ok(secStillBlocked);
    assert.ok((secStillBlocked.textContent ?? '').includes('1/1 prereqs open'), 'resolved=false prereq stays open');
    assert.ok((secStillBlocked.textContent ?? '').includes('Blocked by p-sub-hold'), 'Blocked by badge shown for resolved=false prereq');

    // Submitted prereq with resolved omitted stays open.
    const tOmitted = mkTask({
      id: 't-omitted', status: 'blocked',
      prerequisites: [{ id: 'p-sub-omit', exists: true, title: 'Prereq 3', status: 'approved', state: 'submitted' }],
    });
    const secOmitted = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document, tOmitted, 0, [], () => false, mkSec, mkLink, () => undefined,
    );
    assert.ok(secOmitted);
    assert.ok((secOmitted.textContent ?? '').includes('1/1 prereqs open'), 'omitted resolved stays open');
    assert.ok((secOmitted.textContent ?? '').includes('Blocked by p-sub-omit'));

    // Long multi-line blocked_reason with isShown=() => false -> collapsed to 1 line <= 80 chars ending in '…' with full trimmed text in title.
    const longReason = `  Line one has important context\n\tand line two repeats details ${'x'.repeat(180)}  `;
    const tLongHold = mkTask({ id: 't-long-hold', status: 'blocked', blocked_reason: longReason });
    const secLong = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document, tLongHold, 0, [], () => false, mkSec, mkLink, () => undefined,
    );
    assert.ok(secLong);
    const longBadge = (secLong as unknown as FakeElement).querySelector('imp-badge');
    assert.ok(longBadge, 'rootHold badge rendered when !isShown');
    assert.equal(longBadge.textContent.includes('\n'), false, 'collapsed to 1 line');
    assert.ok(longBadge.textContent.length <= 80, `truncated <= 80 chars (got ${longBadge.textContent.length})`);
    assert.ok(longBadge.textContent.endsWith('\u2026'), 'ends with ellipsis');
    assert.equal(longBadge.title, longReason.trim(), 'badge title holds full trimmed blocked_reason');

    // Short reason verbatim.
    const tShortHold = mkTask({ id: 't-short-hold', status: 'blocked', blocked_reason: 'Waiting on API key' });
    const secShort = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document, tShortHold, 0, [], () => false, mkSec, mkLink, () => undefined,
    );
    const shortBadge = (secShort as unknown as FakeElement | null)?.querySelector('imp-badge');
    assert.ok(shortBadge);
    assert.equal(shortBadge.textContent, 'Waiting on API key');

    // Whitespace-only blocked_reason omitted (returns null when no other neighborhood items exist).
    const tBlankHold = mkTask({ id: 't-blank-hold', status: 'blocked', blocked_reason: '   \n\t  ' });
    const secBlank = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document, tBlankHold, 0, [], () => false, mkSec, mkLink, () => undefined,
    );
    assert.equal(secBlank, null, 'whitespace-only blocked_reason produces null rootHoldLabel');

    // isShown=() => true suppresses duplicate badge.
    const secSuppressed = modelMod.renderWorkNeighborhood(
      fakeDoc as unknown as Document, tShortHold, 0, [], () => true, mkSec, mkLink, () => undefined,
    );
    assert.equal(secSuppressed, null, 'isShown=true suppresses duplicate blocked_reason badge');

    // Mounted tasks.detail already displays Blocked in metaGrid and suppresses duplicate in Neighborhood.
    const detailClient = mkDetailClient({
      store_id: 'default',
      task: {
        id: 't-mounted-hold', title: 'Mounted blocked', status: 'blocked', priority: 1, version: 1,
        updated_at: 1_798_400_000_000, tags: [], file_scopes: [], blocked_reason: 'External vendor outage',
        depends_on: [], derived_from: [], origins: [],
        prerequisites: [{ id: 'p-done', exists: true, title: 'Done prereq', status: 'done', state: 'done', resolved: true }],
      },
      children: [], ancestors: [], relates_to: [], timeline: [],
    });
    const mounted = mountDetail(detailClient, 't-mounted-hold');
    await new Promise((r) => setTimeout(r, 40));
    const nb = mounted.el.querySelector('[data-part="detail-neighborhood"]');
    assert.ok(nb, 'Neighborhood strip mounted');
    assert.equal(nb.textContent.includes('External vendor outage'), false, 'mounted tasks.detail suppresses duplicate blocked_reason in Neighborhood');
    mounted.dispose();
  });

  it('EC4: links live #main origin (channel: null/omitted) to channel=main and named-channel origin to its own channel in tasks.detail', async () => {
    const navCalls: Array<Record<string, string>> = [];
    const client = mkDetailClient({
      store_id: 'default',
      task: {
        id: 't-origin-main', title: 'Task in ops channel', status: 'in_progress', priority: 1, version: 1,
        channel: 'ops', updated_at: 1_798_400_000_000, tags: [], file_scopes: [],
        depends_on: [], derived_from: ['node:msg-main', 'node:msg-omit', 'node:msg-design'],
        origin_message_id: 'msg-main',
        origins: [
          {
            handle: 'node:msg-main', id: 'msg-main', exists: true, deleted: false, author: 'human:alice',
            channel: null, thread_id: 'msg-main', title: 'Main channel ask',
          },
          {
            handle: 'node:msg-omit', id: 'msg-omit', exists: true, deleted: false, author: 'human:carol',
            thread_id: 'msg-omit', title: 'Omitted channel ask',
          },
          {
            handle: 'node:msg-design', id: 'msg-design', exists: true, deleted: false, author: 'human:bob',
            channel: 'design', thread_id: 'msg-design', title: 'Design channel ask',
          },
        ],
        prerequisites: [],
      },
      children: [], ancestors: [], relates_to: [], timeline: [],
    });
    const mounted = mountDetail(client, 't-origin-main', { navigate: (args) => navCalls.push(args) });
    await new Promise((r) => setTimeout(r, 40));

    const links = mounted.el.querySelectorAll('a').filter((a) => a.textContent === 'Open in Chat');
    assert.equal(links.length, 3, 'all three live origins render Open in Chat link');

    links[0]!.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    assert.equal(navCalls.at(-1)?.['view'], 'chat');
    assert.equal(navCalls.at(-1)?.['channel'], 'main', 'live origin with channel: null routes to #main, never task.channel=ops');
    assert.equal(navCalls.at(-1)?.['thread'], 'msg-main');

    links[1]!.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    assert.equal(navCalls.at(-1)?.['view'], 'chat');
    assert.equal(navCalls.at(-1)?.['channel'], 'main', 'live origin with omitted channel routes to #main, never task.channel=ops');
    assert.equal(navCalls.at(-1)?.['thread'], 'msg-omit');

    links[2]!.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    assert.equal(navCalls.at(-1)?.['view'], 'chat');
    assert.equal(navCalls.at(-1)?.['channel'], 'design', 'live origin with channel: design routes to design');
    assert.equal(navCalls.at(-1)?.['thread'], 'msg-design');

    mounted.dispose();
  });

  it('EC5: Asks header shows singular/plural task count, 24h footer shows accurate copy + all-time title, Map footer unchanged, and row glyphs render', async () => {
    const now = Date.now();
    const makeBoardTasks = (threadCount: number, completedCount: number) => {
      const list: Record<string, unknown>[] = [];
      for (let i = 0; i < threadCount; i += 1) {
        list.push({
          id: `th-${i + 1}`, title: `Thread task ${i + 1}`, status: 'in_progress', priority: 1, version: 1,
          channel: 'imp::flywheel', origin_thread_id: 'msg-thread-1', updated_at: now - 10_000, tags: [], file_scopes: [],
          depends_on: [], derived_from: [`node:msg-${i + 1}`],
          origins: [{
            handle: `node:msg-${i + 1}`, id: `msg-${i + 1}`, exists: true, deleted: false, author: 'human:alice',
            channel: null, thread_id: 'msg-thread-1', title: 'Shared ask thread', created_at_ms: now - 20_000, is_feedback: false,
          }],
          prerequisites: [],
        });
      }
      for (let i = 0; i < completedCount; i += 1) {
        list.push({
          id: `done-${i + 1}`, title: `Completed workstream ${i + 1}`, status: 'done', priority: 2, version: 1,
          completed_at_ms: now - 3_600_000, updated_at: now - 3_600_000, tags: [], file_scopes: [],
          depends_on: [], derived_from: [], origins: [], prerequisites: [],
        });
      }
      return list;
    };

    // Case A: 2 thread tasks + 1 completed workstream (singular title).
    let boardPayload = makeBoardTasks(2, 1);
    let completedWsCount = 1;
    const navCalls: Array<Record<string, string>> = [];
    const client = {
      fetch: async () => new Response(JSON.stringify({
        ok: true, store_id: 'default', tasks: boardPayload, total: boardPayload.length, has_more: false,
        completed_workstream_count: completedWsCount,
      }), { status: 200, headers: { 'content-type': 'application/json' } }),
    };
    const board = mountBoard(client, { lens: 'asks', horizon: 'now', navigate: (args) => navCalls.push(args) });
    await new Promise((r) => setTimeout(r, 40));

    const thHeadPlural = board.el.querySelector('[data-part="asks-threads-head"]');
    assert.ok(thHeadPlural, 'asks-threads-head rendered');
    assert.equal(thHeadPlural.textContent.includes('True channel'), false, 'never displays True channel');
    assert.ok(thHeadPlural.textContent.includes('2 tasks'), 'displays plural 2 tasks');

    const foot1 = board.el.querySelector('[data-part="explore-completed-footer"]');
    assert.ok(foot1, 'Asks completed footer rendered');
    assert.equal(foot1.textContent, '\u25b8 Shipped receipts (24h)');
    assert.equal(foot1.title, '1 completed workstream all time');

    // Click footer -> switches horizon to 24h; expand collapsed active thread and assert glyph prefix on both done-1 and open th-1.
    foot1.dispatchEvent(new FakeEvent('click', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(board.paramsSig.peek()['horizon'], '24h', 'Asks completed footer click sets horizon=24h');
    const threadSec = board.el.querySelector('[data-part="asks-thread"]');
    const threadToggle = threadSec?.querySelector('.imp-tasks-asks-toggle');
    assert.ok(threadToggle, 'active thread toggle rendered');
    threadToggle.dispatchEvent(new FakeEvent('click', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 20));
    const doneRow = board.el.querySelectorAll('.imp-tasks-asks-row').find((r) => r.dataset['taskId'] === 'done-1');
    const openRow = board.el.querySelectorAll('.imp-tasks-asks-row').find((r) => r.dataset['taskId'] === 'th-1');
    const doneGlyph = doneRow?.querySelector('.imp-tasks-flow-row-id')?.textContent ?? '';
    const openGlyph = openRow?.querySelector('.imp-tasks-flow-row-id')?.textContent ?? '';
    assert.ok(doneGlyph.trim().length > 0 && doneGlyph.endsWith(' '), `done-1 row renders glyph prefix (got ${JSON.stringify(doneGlyph)})`);
    assert.ok(openGlyph.trim().length > 0 && openGlyph.endsWith(' '), `open th-1 row renders glyph prefix (got ${JSON.stringify(openGlyph)})`);

    // Case B: 12 completed workstreams (plural '12 completed workstreams all time'), plus singular/plural check on asks-threads-head.
    boardPayload = makeBoardTasks(2, 12);
    completedWsCount = 12;
    board.paramsSig.value = { view: 'tasks', tab: 'explore', lens: 'asks', horizon: 'now' };
    await board.handle.refresh(true);
    await new Promise((r) => setTimeout(r, 40));

    const foot12 = board.el.querySelector('[data-part="explore-completed-footer"]');
    assert.ok(foot12);
    assert.equal(foot12.textContent, '\u25b8 Shipped receipts (24h)');
    assert.equal(foot12.title, '12 completed workstreams all time');

    // Tier 3 groups >= 2 open leaves per thread; verify singular/plural grammar in tasks_explore.ts as well as live plural DOM above.
    const exploreSrc = readFileSync(resolve(TASKS_UI, 'tasks_explore.ts'), 'utf8');
    assert.ok(exploreSrc.includes('`${part.threadsLeafCount} task${part.threadsLeafCount === 1 ? \'\' : \'s\'}`'), 'asks-threads-head uses singular/plural task(s) grammar');

    // Map footer remains '▸ Completed · N' and sets horizon='all'.
    board.paramsSig.value = { view: 'tasks', tab: 'explore', lens: 'map', horizon: 'now' };
    await new Promise((r) => setTimeout(r, 40));
    const mapFoot = board.el.querySelector('[data-part="explore-completed-footer"]');
    assert.ok(mapFoot, 'Map completed footer rendered');
    assert.equal(mapFoot.textContent, '\u25b8 Completed \u00b7 12');
    mapFoot.dispatchEvent(new FakeEvent('click', { bubbles: true }));
    await new Promise((r) => setTimeout(r, 30));
    assert.equal(board.paramsSig.peek()['horizon'], 'all', 'Map completed footer sets horizon=all');

    board.dispose();
  });

  it('S6: cleanWorkstreamTitle strips [task] created/meta audit prefixes and rejects status/review audits', () => {
    const clean = exploreMod.cleanWorkstreamTitle;
    assert.equal(clean('  Ship login flow  '), 'Ship login flow');
    assert.equal(clean('[task] task-101 created: Fix sidebar layout by agent:lead'), 'Fix sidebar layout');
    assert.equal(clean('[task] task-102 Created (P1): Tighten badge spacing by @worker-1'), 'Tighten badge spacing');
    assert.equal(clean('[task] task-103 (P0, todo): Restore sync cursor'), 'Restore sync cursor');
    assert.equal(clean('[task] task-104 created: Sort rows by date\nextra body'), 'Sort rows by date');
    assert.equal(clean('[task] task-105 created: Keep trailing by phrase here'), 'Keep trailing by phrase here');
    assert.equal(clean('[task] task-105b created: Review rollout by human:owner'), 'Review rollout');
    assert.equal(clean('[task] task-106 review: approve by reviewer (1/1)'), null);
    assert.equal(clean('[task] task-107 status: in_progress -> done'), null);
    assert.equal(clean('[task] task-108 auto-staffed @worker-2'), null);
    assert.equal(clean('[task] task-109 created: [task] nested'), null);
    assert.equal(clean('   '), null);
    assert.equal(clean(null), null);
  });

  it('S6: Explore ignores drifted shared-thread body/text and strips [task] audit titles; tasks.board omits Health tab & normalizes stale tab=health', async () => {
    const attached: Array<{ ctx: Record<string, unknown>; aborted: () => boolean }> = [];
    const navs: Array<{ args: Record<string, unknown>; replace?: boolean }> = [];
    const cmds: string[] = [];
    const viewActions: Array<Record<string, unknown>> = [];
    let widgetMounts = 0;
    let ensuredPlugins = 0;
    const wbShell = fakeDoc.createElement('div');
    wbShell.dataset['widget'] = 'workbench.shell';
    wbShell.addEventListener('imp-workbench-view-actions', (ev) => {
      viewActions.push((ev as unknown as { detail: Record<string, unknown> }).detail);
    });
    const el = fakeDoc.createElement('div');
    wbShell.append(el);
    fakeDoc.body.append(wbShell);
    const ac = new AbortController();
    const sync = reactive.signal({
      phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default',
    });
    const paramsSig = mkParamsHandle({ view: 'tasks', tab: 'explore', lens: 'map', horizon: 'now' });
    const rawTasks = [
      {
        id: 't-low', title: 'Old done note', status: 'done', priority: 0, version: 1,
        updated_at: 100, tags: [], origin_thread_id: 'post-shared', is_container: false, children_ids: [], file_scopes: [],
        depends_on: [], derived_from: [], prerequisites: [],
        origins: [{ id: 'post-shared', exists: true, channel: 'main', text: 'Hey unrelated drifted chat message from last week' }],
      },
      {
        id: 't-lead', title: 'Stabilize queue retries', status: 'in_progress', priority: 1, version: 1,
        updated_at: 200, tags: [], origin_thread_id: 'post-shared', is_container: false, children_ids: [], file_scopes: [],
        depends_on: [], derived_from: [], prerequisites: [],
        origins: [{ id: 'post-shared', exists: true, channel: 'main', text: 'Hey unrelated drifted chat message from last week' }],
      },
    ];
    const fb = exploreMod.buildFallbackWorkstreams(rawTasks as never, new Map(), new Map());
    const fbShared = fb.find((w) => w.id === 'thread:post-shared');
    assert.ok(fbShared, 'shared-thread fallback workstream built');
    assert.equal(fbShared.title, 'Stabilize queue retries', 'ignores drifted origin.text and terminal P0 task');
    assert.equal(fbShared.origin_thread?.title, undefined, 'omits drifted origin_thread.title');
    const client = {
      fetch: async () => new Response(JSON.stringify({
        items: rawTasks,
        workstreams: [
          {
            id: 'thread:post-audit', kind: 'thread',
            title: '[task] task-55 created (P1): Clean audit group by lead',
            task_ids: ['t-low', 't-lead'], done_count: 1, total_count: 2, completed: false,
            leaf_counts: { done: 1, in_progress: 1, blocked: 1 },
            origin_thread: { id: 'post-audit', channel: 'main', title: '[task] task-55 review: approve by rev' },
          },
        ],
        total: 2,
      }), { status: 200, headers: { 'content-type': 'application/json' } }),
    };
    const handle = tasksMod.mountTasksBoard(
      el as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: paramsSig,
        state: { sync },
        signal: ac.signal,
        dispatch: async () => undefined,
        registerCommand: (spec: { id: string }) => { cmds.push(spec.id); },
      } as unknown as import('@imp/core/widgets').WidgetContext,
      {
        client,
        loadExploreModule: async () => exploreMod,
        navigate: (args: Record<string, unknown>, opts?: { replace?: boolean }) => {
          navs.push({ args, replace: opts?.replace });
        },
        keyEngine: {
          chordsFor: () => [],
          formatChord: (c: string) => c,
          attachContext: (_target: EventTarget, ctx: Record<string, unknown>, opts?: { signal?: AbortSignal }) => {
            attached.push({ ctx, aborted: () => Boolean(opts?.signal?.aborted) });
          },
        } as never,
        ...({
          disabledPlugins: reactive.signal<readonly string[]>([]),
          pages: reactive.signal([{ id: 'tasks' }, { id: 'flywheel' }]),
          widgets: { mount: () => { widgetMounts += 1; return { unmount: () => undefined }; }, has: () => true },
          ensurePlugin: () => { ensuredPlugins += 1; return Promise.resolve(true); },
        } as Record<string, unknown>),
      },
    );
    await new Promise((r) => setTimeout(r, 40));
    assert.equal(attached.length, 0, 'tasks.board must not attach plugin.tasks.* key contexts');
    assert.equal(cmds.includes('tasks.tab.pipeline'), true);
    assert.equal(cmds.includes('tasks.tab.explore'), true);
    assert.equal(cmds.includes('tasks.tab.health'), false, 'tasks.tab.health command removed');
    const lastTabs = viewActions.at(-1)?.['tabs'] as { items?: Array<{ id: string; label: string }> } | undefined;
    assert.deepEqual(lastTabs?.items, [
      { id: 'pipeline', label: 'Pipeline' },
      { id: 'explore', label: 'Explore' },
    ]);
    assert.equal(el.querySelector('[data-tab-id="health"]'), null, 'no Health solo tab');
    assert.equal(el.querySelector('.imp-tasks-health'), null, 'no embedded Health container');

    // Warm stale ?view=tasks&tab=health normalizes via replace to pipeline, clears stale params, preserves task.
    paramsSig.value = {
      view: 'tasks',
      tab: 'health',
      window: '24h',
      focus: 'suite:arch-oss',
      section: 'sources',
      executor: 'local',
      source: 'feedback',
      task: 'task-1',
    };
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(handle.getActiveTab(), 'pipeline');
    assert.deepEqual(navs.at(-1), {
      args: { view: 'tasks', tab: 'pipeline', focus: '', section: '', executor: '', source: '' },
      replace: true,
    });
    assert.equal(widgetMounts, 0, 'never mounts flywheel.dashboard inside Tasks');
    assert.equal(ensuredPlugins, 0, 'never triggers flywheel plugin load from Tasks');
    handle.dispose();
    ac.abort();
    wbShell.remove();

    // Cold stale ?view=tasks&tab=health&task=task-1 also replace-normalizes without clearing task.
    const coldAc = new AbortController();
    const coldEl = fakeDoc.createElement('div');
    fakeDoc.body.append(coldEl);
    const coldNavs: Array<{ args: Record<string, unknown>; replace?: boolean }> = [];
    const coldHandle = tasksMod.mountTasksBoard(
      coldEl as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: mkParamsHandle({
          view: 'tasks',
          tab: 'health',
          window: '24h',
          focus: 'suite:arch-oss',
          section: 'sources',
          executor: 'local',
          source: 'feedback',
          task: 'task-1',
        }),
        state: { sync },
        signal: coldAc.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      {
        client,
        navigate: (args: Record<string, unknown>, opts?: { replace?: boolean }) => {
          coldNavs.push({ args, replace: opts?.replace });
        },
      },
    );
    assert.equal(coldHandle.getActiveTab(), 'pipeline');
    assert.deepEqual(coldNavs, [{
      args: { view: 'tasks', tab: 'pipeline', focus: '', section: '', executor: '', source: '' },
      replace: true,
    }]);
    coldHandle.dispose();
    coldAc.abort();
    coldEl.remove();
  });

  it('EC6: Explore Map rollup line 1 omits duplicate blocked count while line 2 reports it (with tooltip title)', async () => {
    const now = Date.now();
    const tasksPayload = [
      {
        id: 'ws-blk', title: 'Implement multi-space workspace sync and layout', status: 'in_progress', priority: 1,
        version: 1, is_container: true, children_ids: ['t-done-1', 't-done-2', 't-prom-1', 't-blk-1', 't-blk-2', 't-blk-3'],
        updated_at: now, tags: ['area:tasks'], file_scopes: [], depends_on: [], derived_from: [], origins: [], prerequisites: [],
      },
      {
        id: 't-done-1', title: 'Done 1', status: 'done', priority: 1, version: 1, parent_id: 'ws-blk',
        updated_at: now - 1000, completed_at_ms: now - 1000, tags: ['area:tasks'], file_scopes: [], depends_on: [], derived_from: [], origins: [], prerequisites: [],
      },
      {
        id: 't-done-2', title: 'Done 2', status: 'done', priority: 1, version: 1, parent_id: 'ws-blk',
        updated_at: now - 1000, completed_at_ms: now - 1000, tags: ['area:tasks'], file_scopes: [], depends_on: [], derived_from: [], origins: [], prerequisites: [],
      },
      {
        id: 't-prom-1', title: 'Promoting 1', status: 'approved', priority: 1, version: 1, parent_id: 'ws-blk',
        change: { submitted_change: 'rev-123' }, updated_at: now, tags: ['area:tasks'], file_scopes: [], depends_on: [], derived_from: [], origins: [], prerequisites: [],
      },
      {
        id: 't-blk-1', title: 'Blocked 1', status: 'blocked', priority: 1, version: 1, parent_id: 'ws-blk',
        blocked_kind: 'external', blocked_reason: 'Upstream release', updated_at: now, tags: ['area:tasks'], file_scopes: [], depends_on: [], derived_from: [], origins: [], prerequisites: [],
      },
      {
        id: 't-blk-2', title: 'Blocked 2', status: 'blocked', priority: 1, version: 1, parent_id: 'ws-blk',
        blocked_kind: 'external', blocked_reason: 'Upstream release', updated_at: now, tags: ['area:tasks'], file_scopes: [], depends_on: [], derived_from: [], origins: [], prerequisites: [],
      },
      {
        id: 't-blk-3', title: 'Blocked 3', status: 'blocked', priority: 1, version: 1, parent_id: 'ws-blk',
        blocked_kind: 'dependency', updated_at: now, tags: ['area:tasks'], file_scopes: [], depends_on: [], derived_from: [], origins: [], prerequisites: [],
      },
    ];
    const workstreamsPayload = [
      {
        id: 'ws-blk',
        kind: 'container',
        title: 'Implement multi-space workspace sync and layout',
        done_count: 2,
        total_count: 6,
        leaf_counts: { done: 2, approved: 1, blocked: 3 },
        active_agents: [],
        critical_blocker: null,
        areas: ['tasks'],
        origin_thread: null,
        completed: false,
        task_ids: ['t-done-1', 't-done-2', 't-prom-1', 't-blk-1', 't-blk-2', 't-blk-3'],
        updated_at: now,
        priority: 1,
      },
      {
        id: 'ws-done',
        kind: 'container',
        title: 'Completed archive workstream',
        done_count: 4,
        total_count: 4,
        leaf_counts: { done: 4 },
        active_agents: [],
        critical_blocker: null,
        areas: ['tasks'],
        origin_thread: null,
        completed: true,
        task_ids: [],
        updated_at: now - 5000,
        priority: 2,
      },
    ];
    const client = {
      fetch: async () => new Response(JSON.stringify({
        ok: true,
        store_id: 'default',
        tasks: tasksPayload,
        total: tasksPayload.length,
        has_more: false,
        workstreams: workstreamsPayload,
        completed_workstream_count: 1,
      }), { status: 200, headers: { 'content-type': 'application/json' } }),
    };

    const board = mountBoard(client, { lens: 'map', horizon: 'all' });
    await new Promise((r) => setTimeout(r, 40));

    const wsBlkSec = board.el.querySelector('[data-workstream-id="ws-blk"]');
    assert.ok(wsBlkSec, 'ws-blk section rendered');
    const statsEl = wsBlkSec.querySelector('.imp-tasks-rollup-stats');
    assert.ok(statsEl, 'rollup stats rendered');
    assert.equal(statsEl.textContent, '2/6 done', 'line 1 rollup stats does not duplicate blocked count');
    assert.equal(statsEl.textContent.includes('blocked'), false, 'line 1 omits blocked suffix');
    assert.equal(statsEl.title, '2/6 done \u00b7 3 tasks blocked', 'line 1 rollup stats preserves blocked count in tooltip title');

    const subEl = wsBlkSec.querySelector('.imp-tasks-ws-sub');
    assert.ok(subEl, 'line 2 sub text rendered');
    assert.equal(subEl.textContent, '1 promoting \u00b7 3 tasks blocked', 'line 2 reports promoting + blocked counts');
    assert.equal(subEl.title, '1 promoting \u00b7 3 tasks blocked', 'line 2 keeps full sub text accessible via title tooltip');

    const wsDoneSec = board.el.querySelector('[data-workstream-id="ws-done"]');
    assert.ok(wsDoneSec, 'completed ws-done section rendered under horizon=all');
    assert.equal(wsDoneSec.querySelector('.imp-tasks-rollup-stats')?.textContent, '4/4 done');
    assert.equal(wsDoneSec.querySelector('.imp-tasks-ws-sub')?.textContent, '4/4 done');

    board.dispose();
  });

  it('EC7: fetchMultiSpaceTasks sums completed_workstream_count across live spaces preserving undefined vs 0 and excluding cached spaces', async () => {
    const msMod = await import('../tasks_multi_space.ts');
    const spaces = [
      { id: 'personal', displayName: 'Personal', isPrimary: true, isShared: false, health: 'live' as const },
      { id: 'team-a', displayName: 'Team A', isPrimary: false, isShared: true, health: 'live' as const },
      { id: 'team-b', displayName: 'Team B', isPrimary: false, isShared: true, health: 'live' as const },
    ];
    const mkResp = (storeId: string, completedWsCount?: number): import('../tasks_model.js').TasksListResponse => ({
      ok: true,
      store_id: storeId,
      tasks: [],
      total: 0,
      next_cursor_ts: null,
      next_cursor_id: null,
      proposals: [],
      triage_items: [],
      inbox_items: [],
      pending_approvals: [],
      pending_tool_access_count: 0,
      merge_train: null,
      default_defer_ms: null,
      nudge_enabled: false,
      dag_epoch: 1,
      ...(completedWsCount !== undefined ? { completed_workstream_count: completedWsCount } : {}),
    });

    // (1) All spaces define numeric counts (including fractional/negative inputs clamped via Math.max(0, Math.floor(v))).
    const allPresent = await msMod.fetchMultiSpaceTasks({
      spaces,
      fetchSpace: async (sp) => {
        if (sp.id === 'personal') return mkResp(sp.id, 3);
        if (sp.id === 'team-a') return mkResp(sp.id, 2.9);
        return mkResp(sp.id, -4);
      },
    });
    assert.equal(allPresent.completed_workstream_count, 5, 'sums clamped non-negative integer counts (3 + 2 + 0)');

    // (2) Mixed present / omitted / non-finite: sums only finite numeric counts.
    const mixed = await msMod.fetchMultiSpaceTasks({
      spaces,
      fetchSpace: async (sp) => {
        if (sp.id === 'personal') return mkResp(sp.id, 4);
        if (sp.id === 'team-a') return mkResp(sp.id, Number.NaN);
        return mkResp(sp.id);
      },
    });
    assert.equal(mixed.completed_workstream_count, 4, 'sums present finite count when sibling spaces omit or emit NaN');

    // (3) All omitted -> property omitted (`undefined`) so Explore falls back to completedWsAll.length.
    const allOmitted = await msMod.fetchMultiSpaceTasks({
      spaces,
      fetchSpace: async (sp) => mkResp(sp.id),
    });
    assert.equal(allOmitted.completed_workstream_count, undefined, 'omits completed_workstream_count when no space defines it');
    assert.equal('completed_workstream_count' in allOmitted, false, 'key is absent when no space provides it');

    // (4) Explicit 0 preserved (not coerced to undefined).
    const explicitZero = await msMod.fetchMultiSpaceTasks({
      spaces: spaces.slice(0, 2),
      fetchSpace: async (sp) => mkResp(sp.id, 0),
    });
    assert.equal(explicitZero.completed_workstream_count, 0, 'preserves explicit 0 across live spaces');
    assert.equal('completed_workstream_count' in explicitZero, true, 'key is present for explicit 0');

    // (5) Cached/degraded space handling: excluded consistently with `!r.cached` for `total`.
    const degradedSpaces = [
      { id: 'personal', displayName: 'Personal', isPrimary: true, isShared: false, health: 'live' as const },
      { id: 'team-a', displayName: 'Team A', isPrimary: false, isShared: true, health: 'offline' as const, error: 'down' },
    ];
    const cachedByStore = new Map([['team-a', mkResp('team-a', 9)]]);
    const withDegradedLive = await msMod.fetchMultiSpaceTasks({
      spaces: degradedSpaces,
      cachedByStore,
      fetchSpace: async (sp) => mkResp(sp.id, 2),
    });
    assert.equal(withDegradedLive.completed_workstream_count, 2, 'excludes cached degraded space count consistently with !r.cached total');

    const withOnlyCachedCount = await msMod.fetchMultiSpaceTasks({
      spaces: degradedSpaces,
      cachedByStore,
      fetchSpace: async (sp) => mkResp(sp.id),
    });
    assert.equal(withOnlyCachedCount.completed_workstream_count, undefined, 'does not emit cached-only count when live spaces omit it');
  });
});

describe('Leaf-count summary strip wrapping helper (renderLeafCountsSummary)', () => {
  const renderLeaf = () =>
    (modelMod as unknown as { renderLeafCountsSummary?: (el: HTMLElement, summary: string) => void }).renderLeafCountsSummary;

  it('renders intact per-phrase child spans with exact textContent parity to formatLeafCountsSummary', () => {
    const fn = renderLeaf();
    assert.equal(typeof fn, 'function', 'tasks_model.ts must export renderLeafCountsSummary');
    const summary = modelMod.formatLeafCountsSummary(
      { blocked: 2, in_progress: 1, in_review: 0, approved: 9, submitted: 2, todo: 6, done: 1010, cancelled: 1 },
      { held_external: 10, waiting_on_dep: 6, failed_parked: 0, awaiting_decision: 0 },
    );
    const el = fakeDoc.createElement('div');
    fn!(el as unknown as HTMLElement, summary);
    assert.equal(el.textContent, summary, 'exact textContent parity including ASCII spaces and middle dots');
    const items = el.querySelectorAll('[data-part="leaf-count-item"]');
    const phrases = el.querySelectorAll('[data-part="leaf-count-phrase"]');
    assert.equal(items.length, 6);
    assert.deepEqual(
      phrases.map((n) => n.textContent),
      ['9 approved', '2 submitted', '1010 done', '1 cancelled', '10 held externally', '6 on deps'],
    );
    const seps = el.querySelectorAll('[data-part="leaf-count-sep"]');
    assert.equal(seps.length, items.length - 1, 'separator span count equals items.length - 1');
    for (const sep of seps) assert.equal(sep.textContent, ' \u00b7 ');
    const list = el.querySelector('[data-part="leaf-counts-list"]');
    assert.ok(list, 'renders inner list wrapper so padding-inline never leaks clipped separators');
  });

  it('renders zero separators for single-item and empty summaries and clears cleanly', () => {
    const fn = renderLeaf();
    assert.equal(typeof fn, 'function');
    const el = fakeDoc.createElement('div');
    fn!(el as unknown as HTMLElement, '4 done');
    assert.equal(el.textContent, '4 done');
    assert.equal(el.querySelectorAll('[data-part="leaf-count-item"]').length, 1);
    assert.equal(el.querySelectorAll('[data-part="leaf-count-sep"]').length, 0);

    fn!(el as unknown as HTMLElement, '');
    assert.equal(el.textContent, '');
    assert.equal(el.childNodes.length, 0, 'empty summary clears DOM children cleanly');
  });

  it('is a no-op on identical repeated summary and updates cleanly when counts change', () => {
    const fn = renderLeaf();
    assert.equal(typeof fn, 'function');
    const el = fakeDoc.createElement('div');
    const first = '2 approved \u00b7 1 submitted \u00b7 5 done \u00b7 0 cancelled';
    fn!(el as unknown as HTMLElement, first);
    const listBefore = el.querySelector('[data-part="leaf-counts-list"]');
    const itemsBefore = el.querySelectorAll('[data-part="leaf-count-item"]');
    assert.ok(listBefore);
    assert.equal(itemsBefore.length, 4);

    fn!(el as unknown as HTMLElement, first);
    assert.equal(el.querySelector('[data-part="leaf-counts-list"]'), listBefore, 'preserves list node on unchanged render');
    assert.deepEqual(el.querySelectorAll('[data-part="leaf-count-item"]'), itemsBefore, 'preserves child phrase spans on unchanged render');

    const second = '3 approved \u00b7 1 submitted \u00b7 5 done \u00b7 0 cancelled \u00b7 2 held externally';
    fn!(el as unknown as HTMLElement, second);
    assert.equal(el.textContent, second);
    assert.deepEqual(
      el.querySelectorAll('[data-part="leaf-count-phrase"]').map((n) => n.textContent),
      ['3 approved', '1 submitted', '5 done', '0 cancelled', '2 held externally'],
    );
    assert.equal(el.querySelectorAll('[data-part="leaf-count-sep"]').length, 4);
  });

  it('wires both explore-leaf-counts and pipeline-leaf-counts through renderLeafCountsSummary without innerHTML', async () => {
    const exploreSrc = readFileSync(resolve(TASKS_UI, 'tasks_explore.ts'), 'utf8');
    const pipelineSrc = readFileSync(resolve(TASKS_UI, 'tasks_pipeline.ts'), 'utf8');
    const modelSrc = readFileSync(resolve(TASKS_UI, 'tasks_model.ts'), 'utf8');
    assert.match(exploreSrc, /\brenderLeafCountsSummary\s*\(\s*leafStrip\b/, 'tasks_explore.ts must render leafStrip via renderLeafCountsSummary');
    assert.match(pipelineSrc, /\brenderLeafCountsSummary\s*\(\s*leafStrip\b/, 'tasks_pipeline.ts must render leafStrip via renderLeafCountsSummary');
    assert.doesNotMatch(modelSrc, /\binnerHTML\b/, 'tasks_model.ts must not use innerHTML');

    const hostEl = fakeDoc.createElement('div');
    fakeDoc.body.append(hostEl);
    const ac = new AbortController();
    const paramsSig = mkParamsHandle({ view: 'tasks', tab: 'explore', lens: 'map' });
    const client = {
      fetch: async () => new Response(JSON.stringify({
        ok: true,
        store_id: 'default',
        tasks: [{ id: 't-leaf-1', title: 'Leaf task', status: 'in_progress', priority: 2, version: 1, tags: ['ui'], updated_at: 1_700_000_000_000, created_at: 1_700_000_000_000 }],
        total: 1,
        has_more: false,
        stage_counts: { blocked: 2, in_progress: 1, in_review: 0, approved: 9, submitted: 2, todo: 2, done: 1010, cancelled: 1 },
        hold_counts: { waiting_on_dep: 6, held_external: 10, awaiting_decision: 0, failed_parked: 0 },
      }), { status: 200, headers: { 'content-type': 'application/json' } }),
    };
    const board = tasksMod.mountTasksBoard(
      hostEl as unknown as HTMLElement,
      {
        paneId: 'tasks',
        params: paramsSig,
        state: { sync: reactive.signal({ phase: 'live' as const, lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, uiUpdateAvailable: null, storeId: 'default' }) },
        signal: ac.signal,
        dispatch: async () => undefined,
      } as unknown as import('@imp/core/widgets').WidgetContext,
      { client, navigate: () => undefined },
    );
    await board.refresh(true);
    await new Promise((r) => setTimeout(r, 30));
    const strip = hostEl.querySelector('[data-part="explore-leaf-counts"]');
    assert.ok(strip);
    const want = '9 approved \u00b7 2 submitted \u00b7 1010 done \u00b7 1 cancelled \u00b7 10 held externally \u00b7 6 on deps';
    assert.equal(strip.textContent, want);
    assert.equal(strip.querySelectorAll('[data-part="leaf-count-item"]').length, 6);
    assert.equal(strip.querySelectorAll('[data-part="leaf-count-sep"]').length, 5);
    assert.equal(strip.querySelector('[data-part="leaf-count-sep"]')?.getAttribute('aria-hidden'), 'true');
    board.dispose();
    ac.abort();
    hostEl.remove();
  });
});

describe('buildFallbackWorkstreams — critical_blocker container parity with server workstreams.rs', () => {
  it('(a) excludes an internal blocked container when its leaves are non-blocked (including nested sub-containers)', () => {
    const tasks = [
      mkTask({ id: 'c-root', title: 'Blocked epic', status: 'blocked', is_container: true, children_ids: ['c-sub', 'leaf-1'] }),
      mkTask({ id: 'c-sub', parent_id: 'c-root', title: 'Blocked sub-container', status: 'blocked', is_container: false, children_ids: [] }),
      mkTask({ id: 'leaf-sub', parent_id: 'c-sub', title: 'Nested open leaf', status: 'in_progress' }),
      mkTask({ id: 'leaf-1', parent_id: 'c-root', title: 'Active leaf', status: 'todo' }),
    ];
    const ws = exploreMod.buildFallbackWorkstreams(tasks, new Map(), new Map()).find((w) => w.id === 'c-root');
    assert.ok(ws, 'container workstream built');
    assert.equal(ws.critical_blocker, null, 'internal blocked root and nested sub-container must not self-select as critical_blocker');
  });

  it('(b) selects a blocked leaf over its blocked internal container', () => {
    const tasks = [
      mkTask({ id: 'c-root', title: 'Blocked epic', status: 'blocked', is_container: true, children_ids: ['leaf-ok', 'leaf-blk'] }),
      mkTask({ id: 'leaf-ok', parent_id: 'c-root', title: 'Active leaf', status: 'in_progress' }),
      mkTask({ id: 'leaf-blk', parent_id: 'c-root', title: 'Blocked leaf', status: 'blocked' }),
    ];
    const ws = exploreMod.buildFallbackWorkstreams(tasks, new Map(), new Map()).find((w) => w.id === 'c-root');
    assert.ok(ws);
    assert.ok(ws.critical_blocker, 'blocked leaf surfaces as critical_blocker');
    assert.equal(ws.critical_blocker.task_id, 'leaf-blk');
    assert.equal(ws.critical_blocker.external, false);
  });

  it('(c) still surfaces an internal container with attention_reason, needs_decision, or an unresolved external prereq (including external containers)', () => {
    const withAttTasks = [
      mkTask({ id: 'c-att', title: 'Container needing decision', status: 'blocked', is_container: true, children_ids: ['leaf-a'] }),
      mkTask({ id: 'leaf-a', parent_id: 'c-att', title: 'Open leaf', status: 'in_progress' }),
    ];
    const attMap = new Map<string, import('../index.ts').TaskAttention>([
      ['c-att', { reason: 'decision', detail: 'Needs owner sign-off', priority: 1, unblocks_count: 1 }],
    ]);
    const wsAtt = exploreMod.buildFallbackWorkstreams(withAttTasks, attMap, new Map()).find((w) => w.id === 'c-att');
    assert.equal(wsAtt?.critical_blocker?.task_id, 'c-att', 'internal container with attention_reason surfaces');
    assert.equal(wsAtt?.critical_blocker?.attention_reason, 'decision');

    const withNeedsDecision = [
      mkTask({ id: 'c-nd', title: 'Container in needs_decision', status: 'needs_decision', is_container: true, children_ids: ['leaf-nd'] }),
      mkTask({ id: 'leaf-nd', parent_id: 'c-nd', title: 'Open leaf', status: 'todo' }),
    ];
    const wsNd = exploreMod.buildFallbackWorkstreams(withNeedsDecision, new Map(), new Map()).find((w) => w.id === 'c-nd');
    assert.equal(wsNd?.critical_blocker?.task_id, 'c-nd', 'internal container in needs_decision surfaces');
    assert.equal(wsNd?.critical_blocker?.status, 'needs_decision');

    const withExternalPrereq = [
      mkTask({ id: 'ext-root', title: 'External blocked container', status: 'blocked', is_container: true, children_ids: ['ext-leaf'] }),
      mkTask({ id: 'ext-leaf', parent_id: 'ext-root', title: 'External child', status: 'in_progress' }),
      mkTask({ id: 'c-dep', title: 'Dependent blocked container', status: 'blocked', is_container: true, children_ids: ['dep-leaf'], depends_on: ['ext-root'] }),
      mkTask({ id: 'dep-leaf', parent_id: 'c-dep', title: 'Dependent open leaf', status: 'todo' }),
    ];
    const wsDep = exploreMod.buildFallbackWorkstreams(withExternalPrereq, new Map(), new Map()).find((w) => w.id === 'c-dep');
    assert.ok(wsDep?.critical_blocker, 'unresolved external prereq on internal container still surfaces');
    assert.equal(wsDep.critical_blocker.task_id, 'ext-root');
    assert.equal(wsDep.critical_blocker.external, true);
  });

  it('(d) still surfaces a standalone 0-child blocked leaf as critical_blocker', () => {
    const tasks = [
      mkTask({ id: 'solo-blk', title: 'Standalone blocked leaf', status: 'blocked', is_container: false, children_ids: [] }),
    ];
    const ws = exploreMod.buildFallbackWorkstreams(tasks, new Map(), new Map()).find((w) => w.id === 'standalone');
    assert.ok(ws?.critical_blocker, 'standalone blocked leaf surfaces');
    assert.equal(ws.critical_blocker.task_id, 'solo-blk');
    assert.equal(ws.critical_blocker.external, false);
  });
});
