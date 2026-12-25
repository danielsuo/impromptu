// Unit tests for lazy category/section/chunk mounting, search/filter parity,
// dirty-draft preservation, and IntersectionObserver-free degradation in
// plugins/workbench/ui/settings.ts (task-329, Instant Loads S6a).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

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

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [{ signal }, { findPageSearch }, settings] = await Promise.all([
  import('@imp/core/reactive'),
  import('@imp/components/omnibox_helpers'),
  import('../settings.ts'),
]);

type SettingControlKind = import('../settings.ts').SettingControlKind;
type SettingFieldView = import('../settings.ts').SettingFieldView;
type SettingsCategoryId = import('../settings.ts').SettingsCategoryId;
type SettingsPatchOp = import('../settings.ts').SettingsPatchOp;
type SettingsPatchOutcome = import('../settings.ts').SettingsPatchOutcome;
type SettingsSectionView = import('../settings.ts').SettingsSectionView;
type SettingsSnapshot = import('../settings.ts').SettingsSnapshot;

type Listener = (ev: Record<string, unknown>) => void;

class FakeText {
  readonly nodeType = 3;
  data: string;
  parentNode: FakeEl | null = null;
  constructor(data: string) { this.data = data; }
  get textContent(): string { return this.data; }
  set textContent(v: string) { this.data = v; }
  remove(): void {
    if (!this.parentNode) return;
    this.parentNode.childNodes = this.parentNode.childNodes.filter((c) => c !== this);
    this.parentNode = null;
  }
}

type FakeNode = FakeEl | FakeText;

class FakeEl {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly styleProps = new Map<string, string>();
  readonly listeners = new Map<string, Set<{ fn: Listener; once: boolean }>>();
  readonly classList = {
    add: (c: string) => {
      const parts = new Set(this.className.split(/\s+/).filter(Boolean));
      parts.add(c);
      this.className = [...parts].join(' ');
    },
    remove: (c: string) => {
      this.className = this.className.split(/\s+/).filter((x) => x && x !== c).join(' ');
    },
    contains: (c: string) => this.className.split(/\s+/).includes(c),
    toggle: (c: string) => {
      if (this.classList.contains(c)) { this.classList.remove(c); return false; }
      this.classList.add(c);
      return true;
    },
  };
  readonly style = {
    setProperty: (k: string, v: string) => { this.styleProps.set(k, v); },
    getPropertyValue: (k: string) => this.styleProps.get(k) ?? '',
  };
  childNodes: FakeNode[] = [];
  parentNode: FakeEl | null = null;
  className = '';
  id = '';
  type = '';
  size = '';
  variant = '';
  tone = '';
  kind = '';
  title = '';
  description = '';
  placeholder = '';
  value = '';
  checked = false;
  chord = '';
  confirmLabel = '';
  cancelLabel = '';
  reversibility = '';
  options: unknown[] = [];
  onConfirm: unknown = null;
  onCancel: unknown = null;
  hidden = false;
  disabled = false;
  loading = false;
  clearable = false;
  open = false;
  dismissed = false;
  tabIndex = -1;
  clientHeight = 600;
  clientWidth = 800;
  scrollHeight = 600;
  scrollTop = 0;

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
    if (this.tagName === 'BUTTON' || this.tagName === 'INPUT' || this.tagName === 'TEXTAREA') {
      this.tabIndex = 0;
    }
  }
  get parentElement(): FakeEl | null { return this.parentNode; }
  get isConnected(): boolean {
    let cur: FakeEl | null = this;
    while (cur) {
      if (cur === this.ownerDocument.body) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  get children(): FakeEl[] { return this.childNodes.filter((n): n is FakeEl => n instanceof FakeEl); }
  get textContent(): string { return this.childNodes.map((n) => n.textContent).join(''); }
  set textContent(v: string) {
    for (const c of this.childNodes) c.parentNode = null;
    this.childNodes = v ? [new FakeText(v)] : [];
    for (const c of this.childNodes) c.parentNode = this;
  }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, String(v));
    if (k === 'tabindex') this.tabIndex = Number.parseInt(String(v), 10);
  }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
    if (k === 'tabindex') this.tabIndex = -1;
  }
  append(...nodes: FakeNode[]): void {
    for (const n of nodes) {
      if (n.parentNode) n.remove();
      n.parentNode = this;
      this.childNodes.push(n);
    }
  }
  appendChild<T extends FakeNode>(n: T): T { this.append(n); return n; }
  insertBefore(n: FakeNode, ref: FakeNode | null): FakeNode {
    if (n === ref) return n;
    if (n.parentNode) n.remove();
    n.parentNode = this;
    if (!ref) { this.childNodes.push(n); return n; }
    const idx = this.childNodes.indexOf(ref);
    if (idx < 0) this.childNodes.push(n);
    else this.childNodes.splice(idx, 0, n);
    return n;
  }
  replaceChildren(...nodes: FakeNode[]): void {
    for (const c of this.childNodes) c.parentNode = null;
    this.childNodes = [];
    this.append(...nodes);
  }
  remove(): void {
    if (!this.parentNode) return;
    this.parentNode.childNodes = this.parentNode.childNodes.filter((c) => c !== this);
    this.parentNode = null;
  }
  contains(other: unknown): boolean {
    let cur = other instanceof FakeEl ? other : null;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  compareDocumentPosition(other: FakeEl): number {
    if (this === other) return 0;
    const order: FakeEl[] = [];
    const walk = (el: FakeEl): void => {
      order.push(el);
      for (const c of el.children) walk(c);
    };
    walk(this.ownerDocument.body);
    const a = order.indexOf(this);
    const b = order.indexOf(other);
    if (a < 0 || b < 0) return 1;
    return b > a ? 4 : 2;
  }
  closest(sel: string): FakeEl | null {
    if (sel === '[hidden], [popover]' || sel === '[hidden], [popover], [inert]') {
      let cur: FakeEl | null = this;
      while (cur) {
        if (cur.hidden || cur.hasAttribute('hidden') || cur.hasAttribute('popover') || cur.hasAttribute('inert')) return cur;
        cur = cur.parentNode;
      }
    }
    return null;
  }
  querySelector(sel: string): FakeEl | null { return this.querySelectorAll(sel)[0] ?? null; }
  querySelectorAll(sel: string): FakeEl[] {
    const out: FakeEl[] = [];
    const pathMatch = /^\[data-setting-path="(.+)"\]$/.exec(sel);
    const wantPath = pathMatch ? pathMatch[1]!.replace(/\\(.)/g, '$1') : null;
    const isFocusable = (el: FakeEl): boolean =>
      !el.disabled &&
      !el.hidden &&
      el.getAttribute('aria-disabled') !== 'true' &&
      (el.tagName === 'BUTTON' || (el.tagName === 'INPUT' && el.type !== 'hidden') || el.tagName === 'TEXTAREA' || el.getAttribute('tabindex') === '0');
    const inCtl = (el: FakeEl): boolean => {
      let cur = el.parentNode;
      while (cur && cur !== this) {
        if (cur.classList.contains('imp-wb-setting-ctl')) return true;
        cur = cur.parentNode;
      }
      return false;
    };
    const match = (el: FakeEl): boolean => {
      if (sel === 'imp-select[open]') return el.tagName === 'IMP-SELECT' && el.open;
      if (sel === '[data-imp-page-search]') return el.hasAttribute('data-imp-page-search');
      if (sel === '[data-setting-group="ui.logo"]') return el.dataset['settingGroup'] === 'ui.logo';
      if (wantPath !== null) return el.dataset['settingPath'] === wantPath;
      if (sel.startsWith('.imp-wb-setting-ctl :is(')) return inCtl(el) && isFocusable(el);
      if (sel.includes('button, input:not([type="hidden"])')) return isFocusable(el);
      return false;
    };
    const walk = (el: FakeEl): void => {
      for (const c of el.children) {
        if (match(c)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  addEventListener(type: string, fn: Listener, opts?: { once?: boolean; signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    const rec = { fn, once: Boolean(opts?.once) };
    set.add(rec);
    opts?.signal?.addEventListener('abort', () => set?.delete(rec), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void {
    const set = this.listeners.get(type);
    if (!set) return;
    for (const rec of [...set]) if (rec.fn === fn) set.delete(rec);
  }
  dispatchEvent(ev: Record<string, unknown>): boolean {
    const type = String(ev['type'] ?? '');
    if (!('target' in ev)) ev['target'] = this;
    const bubbles = ev['bubbles'] === true;
    let cur: FakeEl | null = this;
    while (cur) {
      const set = cur.listeners.get(type);
      if (set) {
        for (const rec of [...set]) {
          if (rec.once) set.delete(rec);
          rec.fn(ev);
        }
      }
      if (!bubbles) break;
      cur = cur.parentNode;
    }
    return true;
  }
  click(): void { if (!this.disabled) this.dispatchEvent({ type: 'click', bubbles: true }); }
  focus(): void {
    const prev = this.ownerDocument.activeElement;
    this.ownerDocument.activeElement = this;
    this.dispatchEvent({ type: 'focus', target: this, relatedTarget: prev });
    this.dispatchEvent({ type: 'focusin', target: this, relatedTarget: prev, bubbles: true });
  }
  scrollIntoView(): void {}
  scrollTo(): void {}
  show(): void { this.open = true; }
  close(): void { this.open = false; }
}

interface FakeIoEntry {
  readonly target: FakeEl;
  readonly isIntersecting: boolean;
  readonly boundingClientRect: { top: number; bottom: number; width: number; height: number };
  readonly rootBounds: { top: number; bottom: number; width: number; height: number } | null;
}

class FakeIntersectionObserver {
  static instances: FakeIntersectionObserver[] = [];
  readonly cb: (entries: FakeIoEntry[]) => void;
  readonly opts: IntersectionObserverInit | undefined;
  readonly observed = new Set<FakeEl>();
  disconnected = false;
  constructor(cb: (entries: FakeIoEntry[]) => void, opts?: IntersectionObserverInit) {
    this.cb = cb;
    this.opts = opts;
    FakeIntersectionObserver.instances.push(this);
  }
  observe(el: FakeEl): void { this.observed.add(el); }
  unobserve(el: FakeEl): void { this.observed.delete(el); }
  disconnect(): void {
    this.disconnected = true;
    this.observed.clear();
  }
  trigger(entries: FakeIoEntry[]): void { this.cb(entries); }
}

class FakeDoc {
  readonly documentElement = {
    dir: 'ltr',
    clientWidth: 1440,
    clientHeight: 900,
    getAttribute: () => null,
    hasAttribute: () => false,
    dataset: {} as Record<string, string>,
  };
  readonly body: FakeEl;
  readonly defaultView: Record<string, unknown>;
  readonly rafQueue = new Map<number, () => void>();
  cancelledRafs = 0;
  private nextRaf = 1;
  activeElement: FakeEl | null = null;
  private readonly listeners = new Map<string, Set<Listener>>();

  constructor(opts: { width?: number; withIo?: boolean; withRaf?: boolean } = {}) {
    const width = opts.width ?? 1440;
    this.documentElement.clientWidth = width;
    this.body = new FakeEl('body', this);
    this.defaultView = {
      innerWidth: width,
      innerHeight: width < 768 ? 862 : 900,
      navigator: { onLine: true },
      matchMedia: (q: string) => ({ matches: q.includes('prefers-reduced-motion') }),
      getComputedStyle: () => ({ direction: 'ltr', overflowY: 'visible', position: 'static', getPropertyValue: () => '' }),
      addEventListener: () => {},
      removeEventListener: () => {},
      ...(opts.withIo ? { IntersectionObserver: FakeIntersectionObserver } : {}),
      ...(opts.withRaf ? {
        requestAnimationFrame: (cb: () => void) => {
          const id = this.nextRaf++;
          this.rafQueue.set(id, cb);
          return id;
        },
        cancelAnimationFrame: (id: number) => {
          if (this.rafQueue.delete(id)) this.cancelledRafs++;
        },
      } : {}),
    };
  }
  flushRaf(): void {
    const batch = [...this.rafQueue.entries()];
    this.rafQueue.clear();
    for (const [, cb] of batch) cb();
  }
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
  createTextNode(data: string): FakeText { return new FakeText(data); }
  addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void { this.listeners.get(type)?.delete(fn); }
  dispatchEvent(ev: Record<string, unknown>): void {
    for (const fn of [...(this.listeners.get(String(ev['type'] ?? '')) ?? [])]) fn(ev);
  }
  querySelector(sel: string): FakeEl | null { return this.body.querySelector(sel); }
  querySelectorAll(sel: string): FakeEl[] { return this.body.querySelectorAll(sel); }
}

function findAll(root: FakeEl, pred: (el: FakeEl) => boolean): FakeEl[] {
  const out: FakeEl[] = [];
  const walk = (el: FakeEl): void => {
    if (pred(el)) out.push(el);
    for (const c of el.children) walk(c);
  };
  walk(root);
  return out;
}

function countAllNodes(root: FakeEl): { elements: number; total: number } {
  let elements = 0;
  let total = 0;
  const walk = (n: FakeNode): void => {
    total++;
    if (n instanceof FakeEl) {
      elements++;
      for (const c of n.childNodes) walk(c);
    }
  };
  for (const c of root.childNodes) walk(c);
  return { elements, total };
}

function makeField(
  path: string,
  control: SettingControlKind,
  over: Partial<SettingFieldView> = {},
): SettingFieldView {
  const key = path.split('.').pop() ?? path;
  const def =
    control === 'boolean' ? false
      : control === 'integer' || control === 'number' ? 10
        : control === 'string_list' ? ['alpha']
          : control === 'record_map' ? { existing: 'one' }
            : control === 'enum' ? 'default'
              : control === 'secret' ? null
                : 'base';
  return {
    path,
    key,
    title: over.title ?? `Title ${key}`,
    description: over.description ?? `Description for ${path}`,
    owner: over.owner ?? { kind: 'plugin', id: path.split('.')[0] ?? 'core' },
    control,
    schema: over.schema ?? (control === 'enum'
      ? { type: 'string', enum: ['default', 'warm-paper', 'terminal'] }
      : { type: control === 'string_list' ? 'array' : control === 'record_map' ? 'object' : control }),
    defaultValue: def,
    effectiveValue: control === 'secret' ? undefined : def,
    source: 'default',
    locked: false,
    modified: false,
    reload: 'hot',
    pendingRestart: false,
    door: 'two-way',
    ...over,
  };
}

function make99Snapshot(): SettingsSnapshot {
  const sections: SettingsSectionView[] = [];
  const uiFields: SettingFieldView[] = [
    makeField('ui.theme', 'enum', { title: 'Theme', owner: { kind: 'core', id: 'ui' } }),
    makeField('ui.color_scheme', 'enum', { title: 'Color scheme', schema: { type: 'string', enum: ['system', 'light', 'dark'] }, defaultValue: 'dark', effectiveValue: 'dark' }),
    makeField('ui.density', 'enum', { title: 'Density', schema: { type: 'string', enum: ['compact', 'default', 'comfortable'] } }),
    makeField('ui.contrast', 'enum', { title: 'Contrast', schema: { type: 'string', enum: ['system', 'normal', 'more'] }, defaultValue: 'normal', effectiveValue: 'normal' }),
    makeField('ui.logo_fg', 'string', { title: 'Logo fg', defaultValue: settings.DEFAULT_LOGO_FG, effectiveValue: settings.DEFAULT_LOGO_FG }),
    makeField('ui.logo_bg', 'string', { title: 'Logo bg', defaultValue: settings.DEFAULT_LOGO_BG, effectiveValue: settings.DEFAULT_LOGO_BG }),
    makeField('ui.logo_accent', 'string', { title: 'Logo accent', defaultValue: settings.DEFAULT_LOGO_ACCENT, effectiveValue: settings.DEFAULT_LOGO_ACCENT }),
  ];
  for (let i = 0; i < 20; i++) {
    const k: SettingControlKind = i % 3 === 0 ? 'boolean' : i % 3 === 1 ? 'string' : 'integer';
    uiFields.push(makeField(`ui.extra_${i}`, k));
  }
  sections.push({ id: 'ui', category: 'appearance', title: 'UI', description: 'Core appearance and runtime UI.', order: 10, fields: uiFields });

  const plan: ReadonlyArray<readonly [SettingsCategoryId, number]> = [
    ['appearance', 4],
    ['general', 10],
    ['models', 7],
    ['swarm', 5],
    ['plugins', 72],
  ];
  const kinds: readonly SettingControlKind[] = ['boolean', 'string', 'integer', 'enum', 'string_list', 'record_map'];
  let secNum = 1;
  for (const [cat, count] of plan) {
    for (let s = 0; s < count; s++) {
      secNum++;
      const id = cat === 'models' && s === 0 ? 'models' : `${cat}.sec_${secNum}`;
      const fieldCount = secNum === 99 ? 20 : 6;
      const fields: SettingFieldView[] = [];
      for (let f = 0; f < fieldCount; f++) {
        const path = `${id}.f_${f}`;
        if (secNum === 80 && f === 0) {
          fields.push(makeField(path, 'string', { title: 'Deep Modified', modified: true, source: 'user', effectiveValue: 'custom-mod', userValue: 'custom-mod' }));
        } else if (secNum === 80 && f === 1) {
          fields.push(makeField(path, 'integer', { title: 'Deep Integer' }));
        } else if (secNum === 82 && f === 0) {
          fields.push(makeField(path, 'integer', { title: 'Deep Locked', locked: true, source: 'cli', lockReason: 'Set by --flag' }));
        } else if (secNum === 84 && f === 0) {
          fields.push(makeField(path, 'boolean', { title: 'Deep Restart', reload: 'restart', pendingRestart: true, modified: true, source: 'user', effectiveValue: true, userValue: true }));
        } else if (secNum === 86 && f === 0) {
          fields.push(makeField(path, 'string', { title: 'Deep Advanced', advanced: true, effectiveValue: 'adv-val' }));
        } else if (secNum === 90 && f === 0) {
          fields.push(makeField(path, 'secret', { title: 'Deep Secret', secretState: { configured: true, source: 'user' } }));
        } else {
          fields.push(makeField(path, kinds[(secNum + f) % kinds.length]!));
        }
      }
      sections.push({
        id,
        category: cat,
        title: `Section ${secNum}`,
        description: `Settings for ${id}.`,
        order: 20 + s,
        ...(cat === 'plugins' ? { plugin: `plug_${secNum}` } : {}),
        fields,
      });
    }
  }
  assert.equal(sections.length, 99);
  const totalFields = sections.reduce((acc, s) => acc + s.fields.length, 0);
  assert.ok(totalFields >= 620, `expected >= 620 fields, got ${totalFields}`);
  return {
    file: { path: 'config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 2 },
    pendingRestartKeys: ['plugins.sec_84.f_0'],
    allowRestart: true,
    sections,
    unmodeledSections: [],
  };
}

const flush = async (): Promise<void> => {
  for (let i = 0; i < 6; i++) await Promise.resolve();
};

function mountHarness(
  doc: FakeDoc,
  initial: SettingsSnapshot,
  patchImpl?: (baseHash: string, ops: readonly SettingsPatchOp[]) => Promise<SettingsPatchOutcome>,
) {
  const root = doc.createElement('div');
  doc.body.append(root);
  const ac = new AbortController();
  const snap = signal<SettingsSnapshot | null>(initial);
  const query = signal('');
  const modifiedOnly = signal(false);
  const section = signal('');
  const patches: Array<{ baseHash: string; ops: readonly SettingsPatchOp[] }> = [];
  const mounted = settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
    api: {
      getSettings: async () => snap.peek()!,
      getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
      patchSettings: async (baseHash, ops) => {
        patches.push({ baseHash, ops });
        if (patchImpl) return patchImpl(baseHash, ops);
        const cur = snap.peek()!;
        const next: SettingsSnapshot = {
          ...cur,
          file: { ...cur.file, baseHash: `${cur.file.baseHash}+1`, overrideCount: cur.file.overrideCount + 1 },
          sections: cur.sections.map((s) => ({
            ...s,
            fields: s.fields.map((f) => {
              const op = ops.find((o) => o.path === f.path);
              if (!op) return f;
              return op.op === 'set'
                ? { ...f, effectiveValue: op.value, userValue: op.value, modified: true, source: 'user' }
                : { ...f, effectiveValue: f.defaultValue, modified: false, source: 'default' };
            }),
          })),
        };
        return { ok: true, changedPaths: ops.map((o) => o.path), wrote: true, snapshot: next };
      },
      requestRestart: async () => true,
    },
    snapshot: snap,
    query,
    modifiedOnly,
    section,
    setQuery: (v) => { query.value = v; },
    setModifiedOnly: (v) => { modifiedOnly.value = v; },
    setSection: (v) => { section.value = v; },
    onSnapshotCommitted: () => {},
    signal: ac.signal,
  });
  return { root, ac, snap, query, modifiedOnly, section, patches, mounted };
}

const discBtn = (root: FakeEl, key: string): FakeEl | undefined =>
  findAll(root, (el) => el.dataset['discKey'] === key)[0];

const isHiddenInTree = (el: FakeEl): boolean => {
  let cur: FakeEl | null = el;
  while (cur) {
    if (cur.hidden) return true;
    cur = cur.parentNode;
  }
  return false;
};

describe('Workbench Settings lazy mounting & containment (task-329)', () => {
  it('1. starts all L1 categories collapsed with 0 field rows, mounts chunked rows on expand, and supports explicit materialization', () => {
    const snap0 = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: false });
    const { root, ac, mounted } = mountHarness(doc, snap0);

    const counts = countAllNodes(root);
    assert.ok(counts.total < 300, `expected < 300 initial collapsed DOM nodes, got ${JSON.stringify(counts)}`);
    assert.ok(counts.elements < 200, `expected < 200 initial elements, got ${JSON.stringify(counts)}`);

    // All 5 L1 categories start collapsed; 0 L2 section shells and 0 field rows mount on initial open.
    const catBtns = findAll(root, (el) => el.dataset['action'] === 'toggle-disclosure' && el.dataset['level'] === '1' && !isHiddenInTree(el));
    assert.equal(catBtns.length, 5);
    for (const btn of catBtns) {
      assert.equal(btn.getAttribute('aria-expanded'), 'false');
      const panelId = btn.getAttribute('aria-controls');
      assert.ok(panelId);
      const panel = findAll(root, (el) => el.id === panelId)[0]!;
      assert.equal(panel.hidden, true);
    }
    assert.equal(findAll(root, (el) => el.classList.contains('imp-wb-settings-sec') && Boolean(el.dataset['sectionId'])).length, 0);
    assert.equal(findAll(root, (el) => el.classList.contains('imp-wb-setting-row')).length, 0);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'ui.theme').length, 0);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 0);

    // Restart banner and countModifiedFields stay visible and exact across the full snapshot.
    const restart = findAll(root, (el) => el.dataset['part'] === 'restart-banner')[0]!;
    assert.equal(restart.hidden, false);
    assert.equal(isHiddenInTree(restart), false);
    assert.match(restart.textContent, /Restart required for: plugins\.sec_84\.f_0/);
    assert.equal(settings.countModifiedFields(snap0), 2);
    const modBtn = findAll(root, (el) => el.dataset['action'] === 'toggle-modified')[0]!;
    assert.equal(modBtn.textContent, 'Modified (2)');

    // Expanding L1 Appearance mounts only its 5 collapsed L2 section headers and 0 field rows.
    discBtn(root, 'cat:appearance')!.click();
    assert.equal(discBtn(root, 'cat:appearance')!.getAttribute('aria-expanded'), 'true');
    const appCat = findAll(root, (el) => el.dataset['category'] === 'appearance')[0]!;
    const appSecs = findAll(appCat, (el) => el.classList.contains('imp-wb-settings-sec') && Boolean(el.dataset['sectionId']));
    assert.equal(appSecs.length, 5);
    assert.ok(appSecs.every((s) => s.dataset['expanded'] === 'false' && s.dataset['lazy'] === 'deferred'));
    assert.equal(findAll(root, (el) => el.classList.contains('imp-wb-setting-row')).length, 0);

    // Expanding L2 UI mounts its first chunk (including theme + grouped logo) and leaves tail chunk deferred.
    discBtn(root, 'sec:ui')!.click();
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'ui.theme').length, 1);
    assert.equal(findAll(root, (el) => el.dataset['settingGroup'] === 'ui.logo').length, 1);
    assert.equal(findAll(root, (el) => el.classList.contains('imp-wb-setting-row')).length, 10);

    // Explicit section materialization distinguishes section `models` from category `models`.
    assert.equal(mounted.materializeSection('models'), true);
    assert.equal(mounted.materializeSection('does-not-exist'), false);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'models.f_0').length, 1);
    assert.equal(isHiddenInTree(findAll(root, (el) => el.dataset['settingPath'] === 'models.f_0')[0]!), false);
    const modelSecs = findAll(root, (el) => el.dataset['category'] === 'models')[0]!;
    assert.equal(findAll(modelSecs, (el) => el.dataset['lazy'] === 'deferred').length, 6);
    assert.equal(mounted.materializeCategory('models'), 6);
    assert.equal(findAll(modelSecs, (el) => el.dataset['lazy'] === 'deferred').length, 0);

    // Explicit field materialization expands ancestors and mounts only the chunk containing a deep field.
    const deepRow = mounted.materializeField('plugins.sec_99.f_19');
    assert.ok(deepRow);
    assert.equal(isHiddenInTree(deepRow as unknown as FakeEl), false);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 1);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_0').length, 0);

    // Compact viewport mounts a smaller first-chunk eager row budget on expand while keeping theme + logo.
    const mobDoc = new FakeDoc({ width: 443, withIo: false });
    const mob = mountHarness(mobDoc, snap0);
    discBtn(mob.root, 'cat:appearance')!.click();
    discBtn(mob.root, 'sec:ui')!.click();
    const mobRows = findAll(mob.root, (el) => el.classList.contains('imp-wb-setting-row'));
    const deskDoc2 = new FakeDoc({ width: 1440, withIo: false });
    const desk2 = mountHarness(deskDoc2, snap0);
    discBtn(desk2.root, 'cat:appearance')!.click();
    discBtn(desk2.root, 'sec:ui')!.click();
    const deskRows = findAll(desk2.root, (el) => el.classList.contains('imp-wb-setting-row'));
    assert.ok(mobRows.length < deskRows.length, `expected compact (${mobRows.length}) < desktop (${deskRows.length})`);
    assert.equal(findAll(mob.root, (el) => el.dataset['settingGroup'] === 'ui.logo').length, 1);

    ac.abort();
    mob.ac.abort();
    desk2.ac.abort();
  });

  it('2. indexes unmounted fields in buildSettingsSearchItems, materializes synchronously on page-search select, and restores lazy DOM after #tag/?q= filters clear', () => {
    const snap0 = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: false });
    const { root, ac, query, modifiedOnly, section } = mountHarness(doc, snap0);
    const page = findAll(root, (el) => el.dataset['widget'] === 'workbench.settings')[0]!;

    const src = findPageSearch(page as unknown as Element);
    assert.ok(src, 'page search source registered');
    const items = src.getItems();
    const totalFields = snap0.sections.reduce((a, s) => a + s.fields.length, 0);
    assert.equal(items.length, totalFields);
    const secretItem = items.find((i) => i.id === 'setting:plugins.sec_90.f_0')!;
    assert.equal(secretItem.badge, 'Configured');

    // Selecting an unmounted deep field synchronously expands ancestors, materializes, highlights, and focuses it.
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 0);
    const deepItem = items.find((i) => i.id === 'setting:plugins.sec_99.f_19')!;
    deepItem.onSelect?.();
    const deepRow = findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19')[0];
    assert.ok(deepRow, 'deep row materialized synchronously on select');
    assert.equal(isHiddenInTree(deepRow), false);
    assert.equal(deepRow.hasAttribute('data-imp-search-highlight'), true);
    assert.equal(deepRow.contains(doc.activeElement), true);

    // #tag filters and ?q= search across the full snapshot and auto-expand + mount matching rows immediately.
    const cases: ReadonlyArray<readonly [string, string]> = [
      ['#modified', 'plugins.sec_80.f_0'],
      ['#locked', 'plugins.sec_82.f_0'],
      ['#restart', 'plugins.sec_84.f_0'],
      ['#advanced', 'plugins.sec_86.f_0'],
      ['Deep Secret', 'plugins.sec_90.f_0'],
    ];
    for (const [q, expectedPath] of cases) {
      query.value = q;
      const hit = findAll(root, (el) => el.dataset['settingPath'] === expectedPath);
      assert.equal(hit.length, 1, `filter ${q} mounts ${expectedPath}`);
      assert.equal(isHiddenInTree(hit[0]!), false, `filter ${q} reveals ${expectedPath}`);
    }

    // Broad query auto-expands matching shells with estimated block sizes while staying lazily bounded (< 1,800 nodes).
    query.value = 'f_';
    const broadCounts = countAllNodes(root);
    assert.ok(broadCounts.total < 1800, `broad query stays lazily bounded, got ${JSON.stringify(broadCounts)}`);
    const broadDeferred = findAll(root, (el) => el.classList.contains('imp-wb-settings-sec') && el.dataset['lazy'] === 'deferred');
    assert.ok(broadDeferred.length >= 90, `expected >= 90 deferred shells, got ${broadDeferred.length}`);
    for (const sh of broadDeferred) {
      assert.equal(sh.dataset['expanded'], 'true');
      assert.match(sh.styleProps.get('--_sec-est') ?? '', /^\d+px$/);
    }

    // Modified toggle and section deep-link filter cleanly.
    query.value = '';
    modifiedOnly.value = true;
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_80.f_0').length, 1);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_84.f_0').length, 1);
    modifiedOnly.value = false;
    section.value = 'plugins.sec_99';
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 1);

    // Clearing all filters restores prior expanded state (plugins/sec_99 only, sec_80 collapsed) and lazy DOM (< 1,800 nodes).
    section.value = '';
    assert.equal(discBtn(root, 'cat:plugins')!.getAttribute('aria-expanded'), 'true');
    assert.equal(discBtn(root, 'sec:plugins.sec_99')!.getAttribute('aria-expanded'), 'true');
    assert.equal(discBtn(root, 'sec:plugins.sec_80')!.getAttribute('aria-expanded'), 'false');
    assert.equal(discBtn(root, 'cat:appearance')!.getAttribute('aria-expanded'), 'false');
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 0);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_80.f_0').length, 0);
    assert.ok(countAllNodes(root).total < 1800);

    ac.abort();
  });

  it('3. preserves dirty drafts, validation errors, and mounted sections across collapse/filter/refresh, saves restored drafts, and never caches secret drafts', async () => {
    const snap0 = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: false });
    const { root, ac, snap, query, patches, mounted } = mountHarness(doc, snap0);

    // Expand ui so it consumes the initial eager budget and tracks live snapshot updates.
    discBtn(root, 'cat:appearance')!.click();
    discBtn(root, 'sec:ui')!.click();

    // Edit a deep string field, a string_list add box, a record_map pair, and trigger a validation error on an integer field.
    assert.equal(mounted.materializeSection('plugins.sec_80'), true);
    const strInp = findAll(root, (el) => el.dataset['settingInput'] === 'plugins.sec_80.f_0')[0]!;
    strInp.value = 'unsaved-edit';
    strInp.dispatchEvent({ type: 'imp-input' });

    const listField = snap0.sections.find((s) => s.id === 'plugins.sec_80')!.fields.find((f) => f.control === 'string_list')!;
    const listInp = findAll(root, (el) => el.dataset['settingInput'] === listField.path)[0]!;
    listInp.value = 'pending-chip';
    listInp.dispatchEvent({ type: 'imp-input' });

    const mapField = snap0.sections.find((s) => s.id === 'plugins.sec_80')!.fields.find((f) => f.control === 'record_map')!;
    const mapKey = findAll(root, (el) => el.dataset['settingMapKey'] === mapField.path)[0]!;
    const mapVal = findAll(root, (el) => el.dataset['settingMapValue'] === mapField.path)[0]!;
    mapKey.value = 'X-Draft';
    mapKey.dispatchEvent({ type: 'imp-input' });
    mapVal.value = '42';
    mapVal.dispatchEvent({ type: 'imp-input' });

    const intField = snap0.sections.find((s) => s.id === 'plugins.sec_80')!.fields.find((f) => f.control === 'integer')!;
    const intInp = findAll(root, (el) => el.dataset['settingInput'] === intField.path)[0]!;
    intInp.value = 'not-an-int';
    intInp.dispatchEvent({ type: 'imp-input' });
    intInp.dispatchEvent({ type: 'imp-change' });

    // Secret draft must NOT be retained after filtering away and returning.
    assert.equal(mounted.materializeSection('plugins.sec_90'), true);
    const secInp = findAll(root, (el) => el.dataset['settingInput'] === 'plugins.sec_90.f_0')[0]!;
    secInp.value = 'top-secret-value';
    secInp.dispatchEvent({ type: 'imp-input' });

    // Non-conflicting snapshot refresh keeps sec_80 mounted and preserves unchanged DOM identity + drafts + error.
    const rowBefore = findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_80.f_0')[0]!;
    snap.value = {
      ...snap0,
      file: { ...snap0.file, baseHash: 'h2' },
      sections: snap0.sections.map((s) =>
        s.id === 'ui'
          ? { ...s, fields: s.fields.map((f) => (f.path === 'ui.extra_1' ? { ...f, effectiveValue: 'remote-ui' } : f)) }
          : s,
      ),
    };
    const rowAfter = findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_80.f_0')[0]!;
    assert.equal(rowAfter, rowBefore, 'unchanged mounted section preserves DOM identity across refresh');
    assert.equal(findAll(root, (el) => el.dataset['settingInput'] === 'ui.extra_1')[0]!.value, 'remote-ui');
    assert.equal(findAll(root, (el) => el.dataset['settingInput'] === 'plugins.sec_80.f_0')[0]!.value, 'unsaved-edit');

    // Filter away, clear filter (sec_80 becomes deferred again), then re-materialize.
    query.value = 'ui.theme';
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_80.f_0').length, 0);
    query.value = '';
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_80.f_0').length, 0);
    assert.equal(mounted.materializeSection('plugins.sec_80'), true);

    const restoredStr = findAll(root, (el) => el.dataset['settingInput'] === 'plugins.sec_80.f_0')[0]!;
    assert.equal(restoredStr.value, 'unsaved-edit');
    assert.equal(findAll(root, (el) => el.dataset['settingInput'] === listField.path)[0]!.value, 'pending-chip');
    assert.equal(findAll(root, (el) => el.dataset['settingMapKey'] === mapField.path)[0]!.value, 'X-Draft');
    assert.equal(findAll(root, (el) => el.dataset['settingMapValue'] === mapField.path)[0]!.value, '42');
    const restoredIntRow = findAll(root, (el) => el.dataset['settingPath'] === intField.path)[0]!;
    assert.equal(findAll(restoredIntRow, (el) => el.dataset['settingInput'] === intField.path)[0]!.value, 'not-an-int');
    assert.match(findAll(restoredIntRow, (el) => el.classList.contains('imp-wb-setting-err'))[0]?.textContent ?? '', /valid integer/);

    // Secret field starts blank after unmount/remount.
    assert.equal(mounted.materializeSection('plugins.sec_90'), true);
    assert.equal(findAll(root, (el) => el.dataset['settingInput'] === 'plugins.sec_90.f_0')[0]!.value, '');

    // Committing the restored draft sends PATCH with the draft value and updates countModifiedFields.
    restoredStr.dispatchEvent({ type: 'imp-change' });
    await flush();
    assert.equal(patches.length, 1);
    assert.deepEqual(patches[0]!.ops, [{ op: 'set', path: 'plugins.sec_80.f_0', value: 'unsaved-edit' }]);
    assert.equal(settings.countModifiedFields(snap.peek()!), 3);
    assert.equal(findAll(root, (el) => el.dataset['action'] === 'toggle-modified')[0]!.textContent, 'Modified (3)');

    // Conflicting remote update to a drafted field drops the stale draft.
    const cur = snap.peek()!;
    snap.value = {
      ...cur,
      file: { ...cur.file, baseHash: 'h3' },
      sections: cur.sections.map((s) =>
        s.id === 'plugins.sec_80'
          ? { ...s, fields: s.fields.map((f) => (f.path === intField.path ? { ...f, effectiveValue: 99 } : f)) }
          : s,
      ),
    };
    assert.equal(findAll(root, (el) => el.dataset['settingInput'] === intField.path)[0]!.value, '99');

    ac.abort();
  });

  it('4. skips IntersectionObserver inside collapsed sections, observes expanded deferred panels, supports focus materialization, and cleans up on abort', () => {
    FakeIntersectionObserver.instances = [];
    const snap0 = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: true, withRaf: true });
    const { root, ac, query } = mountHarness(doc, snap0);

    // Initial collapsed open and expanding L1 (collapsed L2 headers) observe 0 targets.
    assert.equal(FakeIntersectionObserver.instances.length, 0);
    discBtn(root, 'cat:plugins')!.click();
    assert.equal(FakeIntersectionObserver.instances.length, 0);

    // Broad filter auto-expands matching sections and observes only expanded deferred panels.
    query.value = 'f_';
    assert.equal(FakeIntersectionObserver.instances.length, 1);
    const io = FakeIntersectionObserver.instances[0]!;
    assert.ok(io.observed.size > 0);
    assert.equal(io.opts?.rootMargin, '240px 0px');

    const panelOf = (sec: FakeEl): FakeEl => sec.children.find((c) => c.dataset['part'] === 'disc-panel')!;
    const sec50 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_50')[0]!;
    const sec51 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_51')[0]!;
    const sec52 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_52')[0]!;
    const sec54 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_54')[0]!;
    const p50 = panelOf(sec50);
    const p51 = panelOf(sec51);
    const p52 = panelOf(sec52);
    const p54 = panelOf(sec54);
    const rb = { top: 0, bottom: 900, width: 800, height: 900 };

    // Collapsing an auto-expanded deferred section unobserves it and ignores IO intersection.
    discBtn(root, 'sec:plugins.sec_54')!.click();
    assert.equal(io.observed.has(p54), false);
    io.trigger([{ target: p54, isIntersecting: true, boundingClientRect: { top: 100, bottom: 200, width: 800, height: 100 }, rootBounds: rb }]);
    assert.equal(doc.rafQueue.size, 0);
    assert.equal(sec54.dataset['lazy'], 'deferred');

    // sec50 enters then exits before rAF (fast fling) -> skipped; sec51 stays -> mounted; 0x0 rootBounds ignored.
    io.trigger([
      { target: p50, isIntersecting: true, boundingClientRect: { top: 100, bottom: 500, width: 800, height: 400 }, rootBounds: rb },
      { target: p51, isIntersecting: true, boundingClientRect: { top: 520, bottom: 920, width: 800, height: 400 }, rootBounds: rb },
      { target: p52, isIntersecting: true, boundingClientRect: { top: 0, bottom: 0, width: 0, height: 0 }, rootBounds: { top: 0, bottom: 0, width: 0, height: 0 } },
    ]);
    io.trigger([
      { target: p50, isIntersecting: false, boundingClientRect: { top: -800, bottom: -400, width: 800, height: 400 }, rootBounds: rb },
    ]);
    assert.equal(doc.rafQueue.size, 1);
    doc.flushRaf();
    assert.equal(sec50.dataset['lazy'], 'deferred');
    assert.equal(sec51.dataset['lazy'], 'mounted');
    assert.equal(sec52.dataset['lazy'], 'deferred');
    assert.equal(io.observed.has(p51), false);

    // Collapsing parent category unobserves descendant deferred panels; re-opening re-observes them.
    discBtn(root, 'cat:plugins')!.click();
    assert.equal(io.observed.has(p50), false);
    assert.equal(io.observed.has(p52), false);
    discBtn(root, 'cat:plugins')!.click();
    assert.equal(io.observed.has(p50), true);
    assert.equal(io.observed.has(p52), true);
    assert.equal(io.observed.has(p54), false);

    // Forward focus into sec52's deferred panel lands on its first focusable key button.
    const sec51Key = findAll(sec51, (el) => el.classList.contains('imp-wb-setting-key'))[0]!;
    sec51Key.focus();
    p52.focus();
    assert.equal(sec52.dataset['lazy'], 'mounted');
    assert.equal(p52.hasAttribute('tabindex'), false);
    const sec52Keys = findAll(sec52, (el) => el.classList.contains('imp-wb-setting-key'));
    assert.equal(doc.activeElement, sec52Keys[0]);

    // Backward focus (from sec52 into sec50's deferred panel) lands on sec50's last focusable row element.
    p50.focus();
    assert.equal(sec50.dataset['lazy'], 'mounted');
    const sec50Focusables = findAll(p50, (el) => el.tagName === 'BUTTON');
    assert.equal(doc.activeElement, sec50Focusables[sec50Focusables.length - 1]);

    // Delegated pointerdown on an expanded deferred panel materializes it synchronously; header does not.
    const sec53 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_53')[0]!;
    discBtn(root, 'sec:plugins.sec_53')!.dispatchEvent({ type: 'pointerdown', bubbles: true });
    assert.equal(sec53.dataset['lazy'], 'deferred');
    panelOf(sec53).dispatchEvent({ type: 'pointerdown', bubbles: true });
    assert.equal(sec53.dataset['lazy'], 'mounted');

    // Abort disconnects IntersectionObserver and cancels pending rAF callbacks.
    const sec60 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_60')[0]!;
    io.trigger([
      { target: panelOf(sec60), isIntersecting: true, boundingClientRect: { top: 100, bottom: 500, width: 800, height: 400 }, rootBounds: rb },
    ]);
    assert.equal(doc.rafQueue.size, 1);
    ac.abort();
    assert.equal(io.disconnected, true);
    assert.equal(doc.rafQueue.size, 0);
    assert.ok(doc.cancelledRafs >= 1);
    assert.equal(sec60.dataset['lazy'], 'deferred');
  });

  it('5. declares contain-intrinsic-block-size, deferred placeholder sizing, and html[data-imp-capture="1"] rules in settings.css', () => {
    const css = readFileSync(resolve(WB_UI, 'settings.css'), 'utf8');
    assert.match(css, /contain-intrinsic-block-size:\s*auto var\(--_cat-est/);
    assert.match(css, /contain-intrinsic-block-size:\s*auto var\(--_sec-est/);
    assert.match(css, /\.imp-wb-settings-sec\[data-lazy='deferred'\][^}]*min-block-size:\s*var\(--_sec-est/s);
    assert.match(css, /\.imp-wb-settings-chunk[^}]*block-size:\s*var\(--_chunk-est/s);
    assert.match(css, /html\[data-imp-capture='1'\][^}]*content-visibility:\s*visible/s);
  });

  it('6. task-353: applies reversible non-appearance fields at 0ms without mutating base snapshot and rolls back on 500/409', async () => {
    const base = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: false });
    const held: Array<{ ops: readonly SettingsPatchOp[]; resolve: (r: SettingsPatchOutcome) => void }> = [];
    const { root, ac, snap, patches } = mountHarness(doc, base, (_h, ops) =>
      new Promise((resolve) => held.push({ ops, resolve })),
    );
    const modBtn = () => findAll(root, (el) => el.dataset['action'] === 'toggle-modified')[0]!.textContent;
    const swOf = (p: string) => findAll(root, (el) => el.dataset['settingInput'] === p)[0]!;
    assert.equal(modBtn(), 'Modified (2)');
    discBtn(root, 'cat:appearance')!.click();
    discBtn(root, 'sec:ui')!.click();

    // 1. Toggle ui.extra_0 (boolean) -> 0ms optimistic modified count & checked state, base snap untouched.
    const sw0 = swOf('ui.extra_0');
    assert.equal(Boolean(sw0.checked), false);
    sw0.checked = true;
    sw0.dispatchEvent({ type: 'imp-change' });
    assert.equal(modBtn(), 'Modified (3)', 'optimistic modified count updates synchronously at 0ms');
    assert.equal(Boolean(swOf('ui.extra_0').checked), true);
    assert.equal(settings.countModifiedFields(snap.peek()!), 2, 'authoritative snapshot stays untouched before 200');
    assert.equal(held.length, 1);

    // 500 rolls back checked state and modified count.
    held.shift()!.resolve({ ok: false, status: 500, code: 'E_INTERNAL', error: 'disk full', diagnostics: [] });
    await flush();
    assert.equal(modBtn(), 'Modified (2)');
    assert.equal(Boolean(swOf('ui.extra_0').checked), false);

    // 2. Rapid sibling toggles: ui.extra_0 and ui.extra_3 both flip at 0ms; 409 on first rolls back both & drops queued second.
    const a = swOf('ui.extra_0'); a.checked = true; a.dispatchEvent({ type: 'imp-change' });
    const b = swOf('ui.extra_3'); b.checked = true; b.dispatchEvent({ type: 'imp-change' });
    assert.equal(modBtn(), 'Modified (4)');
    assert.equal(patches.length, 2, 'second PATCH waits in serialized queue');
    held.shift()!.resolve({ ok: false, status: 409, code: 'E_CONFIG_CHANGED', error: 'changed externally', diagnostics: [] });
    await flush();
    assert.equal(modBtn(), 'Modified (2)');
    assert.equal(Boolean(swOf('ui.extra_0').checked), false);
    assert.equal(Boolean(swOf('ui.extra_3').checked), false);
    assert.equal(patches.length, 2, 'queued PATCH behind 409 is dropped');

    // 3. Commit succeeds and updates authoritative snapshot.
    const c = swOf('ui.extra_0'); c.checked = true; c.dispatchEvent({ type: 'imp-change' });
    assert.equal(modBtn(), 'Modified (3)');
    const nextSnap: SettingsSnapshot = {
      ...base,
      file: { ...base.file, baseHash: 'h2', overrideCount: 3 },
      sections: base.sections.map((s, i) => i !== 0 ? s : {
        ...s,
        fields: s.fields.map((f) => f.path === 'ui.extra_0' ? { ...f, effectiveValue: true, userValue: true, modified: true, source: 'user' as const } : f),
      }),
    };
    held.shift()!.resolve({ ok: true, changedPaths: ['ui.extra_0'], wrote: true, snapshot: nextSnap });
    await flush();
    assert.equal(settings.countModifiedFields(snap.peek()!), 3);
    assert.equal(Boolean(swOf('ui.extra_0').checked), true);
    ac.abort();
  });

  it('gates cold uncached skeleton behind 120ms, paints cached providers & devices synchronously on expand, and scrubs userValue/pairing codes', async () => {
    const [ocMod, provMod] = await Promise.all([
      import('../offline_cache.ts'),
      import('../provider_onboarding.ts'),
    ]);
    const scrubbed = ocMod.redactSettingsForCache({
      sections: [{
        id: 'sec',
        fields: [{ path: 'sec.k', control: 'secret', effectiveValue: 'ev', userValue: 'uv', defaultValue: 'dv' }],
      }],
    });
    assert.equal(scrubbed.sections[0]!.fields[0]!.userValue, '[REDACTED]');

    // Cold uncached mount: 0ms quiet (no Loading settings text, no visible skeleton), reveals after >= 120ms.
    const coldDoc = new FakeDoc({ width: 443, withIo: false });
    const coldRoot = coldDoc.createElement('div');
    coldDoc.body.append(coldRoot);
    const coldAc = new AbortController();
    const coldSnap = signal<SettingsSnapshot | null>(null);
    let resolveLoad!: (s: SettingsSnapshot | null) => void;
    const initialLoad = new Promise<SettingsSnapshot | null>((r) => { resolveLoad = r; });
    settings.mountWorkbenchSettings(coldRoot as unknown as HTMLElement, {
      api: {
        getSettings: async () => (await initialLoad)!,
        getRawSettings: async () => ({ file: make99Snapshot().file, toml: '' }),
        patchSettings: async () => ({ ok: false, status: 500, code: 'E', error: 'e', diagnostics: [] }),
        requestRestart: async () => false,
      },
      snapshot: coldSnap,
      query: signal(''),
      modifiedOnly: signal(false),
      section: signal(''),
      initialLoad,
      setQuery: () => {},
      setModifiedOnly: () => {},
      onSnapshotCommitted: () => {},
      signal: coldAc.signal,
    });
    const loadingEl = findAll(coldRoot, (el) => el.dataset['part'] === 'loading')[0]!;
    const pathEl = findAll(coldRoot, (el) => el.classList.contains('imp-wb-settings-path'))[0]!;
    assert.equal(loadingEl.hidden, true, 'cold skeleton must stay hidden at 0ms');
    assert.equal(loadingEl.dataset['pending'], '1', 'cold pending window holds offline-shell to prevent CLS');
    assert.equal(pathEl.textContent, '', 'cold file caption must not flash Loading settings at 0ms');
    await new Promise((r) => setTimeout(r, 150));
    assert.equal(loadingEl.hidden, false, 'cold skeleton appears after >= 120ms');
    assert.equal(pathEl.textContent, 'Loading settings\u2026');
    const full = make99Snapshot();
    coldSnap.value = full;
    resolveLoad(full);
    assert.equal(loadingEl.hidden, true);
    assert.equal(loadingEl.dataset['pending'], undefined);
    coldAc.abort();

    // Warm cached mount with preloaded providerModule + providerCache + devicesCache:
    // collapsed L1 headers + cached count cues on frame 0 (0 cards/rows, 0 setup GETs), sync mount on expand.
    const warmDoc = new FakeDoc({ width: 443, withIo: false });
    const warmRoot = warmDoc.createElement('div');
    warmDoc.body.append(warmRoot);
    const warmAc = new AbortController();
    const savedDevices: unknown[] = [];
    const savedProviders: unknown[] = [];
    const cachedProv = {
      plugins: [{
        plugin: 'alpha_prov',
        enabled: false,
        default_enabled: false,
        is_harness_provider: true,
        has_setup: true,
        state: 'needs_secret' as const,
        badge: 'Secret Required',
        summary: 'Missing ALPHA_KEY.',
        secrets: [{ key: 'ALPHA_KEY', present: false }],
        checked_at_ms: 100,
      }],
      secret_store: { default_backend: 'vault' as const },
    };
    let peekedProv: unknown = cachedProv;
    let setupCalls = 0;
    let releaseSetup!: () => void;
    const setupGate = new Promise<void>((r) => { releaseSetup = r; });
    const mountOpts = {
      api: {
        getSettings: async () => full,
        getRawSettings: async () => ({ file: full.file, toml: '' }),
        patchSettings: async () => ({ ok: true as const, changedPaths: [], wrote: false, snapshot: full }),
        requestRestart: async () => false,
        getHello: async () => { await setupGate; return { capabilities: ['auth.device_tokens'] }; },
        listDevices: async () => [{
          device_id: 'dev-1', label: 'Phone', platform: 'ios', app_version: '1.0',
          principal: 'human:owner', scopes: ['owner' as const], created_at_ms: 1, last_seen_ms: 2,
          refresh_expires_at_ms: 3, revoked_at_ms: null, revoke_reason: null, current: true,
          code: 'PAIR-LEAK', qr_uri: 'impromptu://pair?code=LEAK', token: 'tok-leak',
        }] as unknown as readonly import('../settings.ts').PairedDeviceSummary[],
      },
      snapshot: signal<SettingsSnapshot | null>(full),
      query: signal(''),
      modifiedOnly: signal(false),
      section: signal(''),
      pluginSetup: {
        listSetup: async () => {
          setupCalls++;
          await setupGate;
          return { ...cachedProv, plugins: [{ ...cachedProv.plugins[0]!, checked_at_ms: 999 }] };
        },
        putSecret: async () => { throw new Error('unused'); },
        verifySetup: async () => { throw new Error('unused'); },
        togglePlugin: async () => {},
      },
      providerModule: provMod,
      providerCache: {
        peek: () => peekedProv,
        save: (v: unknown) => { savedProviders.push(v); },
        clear: () => {},
      },
      devicesCache: {
        peek: () => ({
          enabled: true,
          devices: [{
            device_id: 'dev-1', label: 'Phone', platform: 'ios', app_version: '1.0',
            principal: 'human:owner', scopes: ['owner'], created_at_ms: 1, last_seen_ms: 2,
            refresh_expires_at_ms: 3, revoked_at_ms: null, revoke_reason: null, current: true,
          }],
        }),
        save: (v: unknown) => { savedDevices.push(v); },
        clear: () => {},
      },
      setQuery: () => {},
      setModifiedOnly: () => {},
      onSnapshotCommitted: () => {},
      signal: warmAc.signal,
    };
    const warmMounted = settings.mountWorkbenchSettings(
      warmRoot as unknown as HTMLElement,
      mountOpts as unknown as import('../settings.ts').WorkbenchSettingsOptions,
    );
    const countCue = (btn: FakeEl) => findAll(btn, (el) => el.dataset['part'] === 'disc-count')[0]?.textContent;
    const provSec = findAll(warmRoot, (el) => el.dataset['part'] === 'provider-onboarding')[0]!;
    const provBtn = discBtn(warmRoot, 'cat:providers')!;
    assert.equal(provSec.hidden, false, 'providers L1 header visible synchronously on frame 0');
    assert.equal(provBtn.getAttribute('aria-expanded'), 'false', 'providers starts collapsed');
    assert.equal(countCue(provBtn), '1', 'cached provider count cue shown on frame 0');
    assert.equal(findAll(provSec, (el) => el.dataset['provider'] === 'alpha_prov').length, 0, '0 provider cards while collapsed');
    assert.equal(setupCalls, 0, '0 setup GETs while collapsed');
    const devSec = findAll(warmRoot, (el) => el.dataset['part'] === 'paired-devices')[0]!;
    const devBtn = discBtn(warmRoot, 'cat:paired-devices')!;
    assert.equal(devSec.hidden, false, 'cached paired devices L1 header visible synchronously on frame 0');
    assert.equal(devBtn.getAttribute('aria-expanded'), 'false', 'paired devices starts collapsed');
    assert.equal(countCue(devBtn), '1', 'cached device count cue shown on frame 0');
    assert.equal(findAll(devSec, (el) => el.dataset['deviceId'] === 'dev-1').length, 0, '0 device rows while collapsed');

    // Background refreshProviders while collapsed stays deferred and re-syncs cached cues on invalidation.
    peekedProv = null;
    await warmMounted.refreshProviders();
    assert.equal(setupCalls, 0, 'refreshProviders stays deferred while collapsed');
    assert.equal(countCue(provBtn), undefined, 'invalidated cache clears collapsed provider count cue');
    peekedProv = cachedProv;
    await warmMounted.refreshProviders();
    assert.equal(setupCalls, 0);
    assert.equal(countCue(provBtn), '1');

    // Expanding mounts cached provider card & device row synchronously (0 loading flash) and starts SWR.
    provBtn.click();
    devBtn.click();
    const cardBefore = findAll(provSec, (el) => el.dataset['provider'] === 'alpha_prov')[0];
    assert.ok(cardBefore, 'cached provider card mounted synchronously on expand');
    assert.equal(
      findAll(provSec, (el) => el.classList.contains('imp-wb-devices-loading')).every((el) => el.hidden),
      true,
      '0 Loading providers flash on cached expand',
    );
    assert.equal(setupCalls, 1, 'expand triggers single background setup SWR');
    assert.ok(findAll(devSec, (el) => el.dataset['deviceId'] === 'dev-1')[0]);
    assert.equal(findAll(devSec, (el) => el.dataset['part'] === 'devices-loading')[0]!.hidden, true);

    // Unchanged SWR (only checked_at_ms changed) preserves the exact provider card DOM node and strips pairing codes.
    releaseSetup();
    await flush();
    const cardAfter = findAll(provSec, (el) => el.dataset['provider'] === 'alpha_prov')[0];
    assert.equal(cardAfter, cardBefore, 'unchanged SWR must preserve provider card DOM');
    assert.equal(savedProviders.length, 1);
    assert.equal(savedDevices.length, 1);
    const devJson = JSON.stringify(savedDevices[0]);
    assert.equal(devJson.includes('PAIR-LEAK') || devJson.includes('tok-leak') || devJson.includes('qr_uri'), false);

    // resetRemoteState wipes live provider/device DOM and disclosure count cues.
    peekedProv = null;
    warmMounted.resetRemoteState();
    assert.equal(findAll(provSec, (el) => el.dataset['provider'] === 'alpha_prov').length, 0);
    assert.equal(countCue(provBtn), undefined);
    assert.equal(countCue(devBtn), undefined);
    warmAc.abort();
  });

  it('7. collapses L1->L2->L3+ hierarchically, defers standalone bodies/fetches, restores collapse after filter, and expands on focusField/banner/diagnostic', async () => {
    const hierSnap: SettingsSnapshot = {
      file: { path: 'config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 2 },
      pendingRestartKeys: ['plugins.alpha.media.audio.codec'],
      allowRestart: false,
      unmodeledSections: [],
      sections: [
        {
          id: 'plugins', category: 'general', title: 'Plugin Host', order: 15,
          fields: [makeField('plugins.dir', 'string')],
        },
        {
          id: 'plugins.guard', category: 'general', title: 'Guard Policy', order: 20, plugin: 'guard',
          fields: [makeField('plugins.guard.mode', 'string')],
        },
        {
          id: 'plugins.guard.auto', category: 'general', title: 'Guard Auto', order: 21, plugin: 'guard',
          fields: [makeField('plugins.guard.auto.limit', 'integer')],
        },
        {
          id: 'dev', category: 'general', title: 'Developer', order: 25,
          fields: [
            makeField('dev.a', 'boolean', { advanced: true }),
            makeField('dev.b', 'string', { advanced: true }),
          ],
        },
        {
          id: 'plugins.alpha', category: 'plugins', title: 'Alpha', order: 10, plugin: 'alpha',
          description: 'Alpha plugin controls.',
          enabledField: makeField('plugins.alpha.enabled', 'boolean', { title: 'Enabled', defaultValue: true, effectiveValue: true }),
          fields: [
            makeField('plugins.alpha.name', 'string', { modified: true, source: 'user', effectiveValue: 'custom' }),
            makeField('plugins.alpha.tls.cert', 'string', { key: 'tls.cert' }),
            makeField('plugins.alpha.tls.key_path', 'string', { key: 'tls.key_path' }),
            makeField('plugins.alpha.solo.flag', 'boolean', { key: 'solo.flag' }),
            makeField('plugins.alpha.debug_cmd', 'string', { advanced: true }),
          ],
        },
        {
          id: 'plugins.alpha.media.audio', category: 'plugins', title: 'Alpha Audio', order: 11, plugin: 'alpha',
          fields: [makeField('plugins.alpha.media.audio.codec', 'string', { modified: true, source: 'user', reload: 'restart', pendingRestart: true, effectiveValue: 'opus' })],
        },
        {
          id: 'plugins.alpha.media', category: 'plugins', title: 'Alpha Media', order: 12, plugin: 'alpha',
          fields: [makeField('plugins.alpha.media.fps', 'integer')],
        },
        {
          id: 'plugins.beta', category: 'plugins', title: 'Beta', order: 20, plugin: 'beta',
          enabledField: makeField('plugins.beta.enabled', 'boolean', { title: 'Enabled', defaultValue: false, effectiveValue: false }),
          fields: [],
        },
      ],
    };

    // Pure tree excludes bare `plugins` host as parent, links out-of-order parents, and rolls up counts.
    const genTree = settings.buildSettingsSectionTree(hierSnap.sections.filter((s) => s.category === 'general'), false);
    assert.deepEqual(genTree.map((n) => n.sec.id), ['plugins', 'plugins.guard', 'dev']);
    assert.deepEqual(genTree[1]!.children.map((n) => n.sec.id), ['plugins.guard.auto']);
    const plTree = settings.buildSettingsSectionTree(hierSnap.sections.filter((s) => s.category === 'plugins'), false);
    assert.deepEqual(plTree.map((n) => n.sec.id), ['plugins.alpha', 'plugins.beta']);
    assert.equal(plTree[0]!.totalFields, 8);
    assert.equal(plTree[0]!.totalModified, 2);
    assert.deepEqual(plTree[0]!.children.map((n) => n.sec.id), ['plugins.alpha.media']);
    assert.deepEqual(plTree[0]!.children[0]!.children.map((n) => n.sec.id), ['plugins.alpha.media.audio']);

    const doc = new FakeDoc({ width: 443, withIo: true, withRaf: true });
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();
    const snap = signal<SettingsSnapshot | null>(hierSnap);
    const query = signal('');
    const modifiedOnly = signal(false);
    const section = signal('');
    let setupCalls = 0;
    let versionCalls = 0;
    let storageCalls = 0;
    const heldPatches: Array<(r: SettingsPatchOutcome) => void> = [];
    const mounted = settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
      api: {
        getSettings: async () => snap.peek()!,
        getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
        patchSettings: () => new Promise((resolve) => heldPatches.push(resolve)),
        requestRestart: async () => false,
        getHello: async () => ({ capabilities: ['auth.device_tokens'] }),
        listDevices: async () => [{
          device_id: 'dev-1', label: 'Phone', platform: 'ios', app_version: '1.0',
          principal: 'human:owner', scopes: ['owner'], created_at_ms: 1700000000000,
          last_seen_ms: 1700000010000, refresh_expires_at_ms: 1702000000000,
          revoked_at_ms: null, revoke_reason: null, current: false,
        }],
      },
      versions: {
        getVersion: async () => {
          versionCalls++;
          return { server_version: '0.0.1', ui_version: 'v1', plugins: [] };
        },
      },
      pluginSetup: {
        listSetup: async () => { setupCalls++; return { plugins: [] }; },
        putSecret: async () => ({ ok: true, plugin: 'x', key: 'k', backend: 'vault' }),
        verifySetup: async () => ({ ok: true, plugin: 'x', status: 'verified', latency_ms: 1, message: 'ok' }),
        togglePlugin: async () => {},
      },
      offlineStorage: {
        loadSnapshot: async () => {
          storageCalls++;
          return {
            stats: {
              records: { count: 1, bytes: 64 }, pages: { count: 0, bytes: 0 },
              cachedBlobs: { count: 0, bytes: 0 }, stagedBlobs: { count: 0, bytes: 0 },
              outbox: { count: 0, bytes: 0 }, drafts: { count: 0, bytes: 0 },
            },
            usageBytes: 1024, quotaBytes: 4096, persisted: true,
            visibleOutboxCount: 0, lastSyncedAt: Date.now(), storageDegraded: false,
          };
        },
        clearOfflineCache: async () => {},
        discardQueueAndDrafts: async () => {},
      },
      snapshot: snap,
      query,
      modifiedOnly,
      section,
      setQuery: (v) => { query.value = v; },
      setModifiedOnly: (v) => { modifiedOnly.value = v; },
      setSection: (v) => { section.value = v; },
      onSnapshotCommitted: () => {},
      signal: ac.signal,
    });
    await flush();

    // All standalone L1 sections start collapsed with 0 version/setup/storage calls and 0 child/field DOM.
    assert.equal(versionCalls, 0);
    assert.equal(setupCalls, 0);
    assert.equal(storageCalls, 0);
    assert.equal(discBtn(root, 'cat:versions')!.getAttribute('aria-expanded'), 'false');
    assert.equal(findAll(root, (el) => el.dataset['part'] === 'versions-updates')[0]!.hidden, false);
    assert.equal(findAll(root, (el) => el.dataset['part'] === 'versions-updates')[0]!.dataset['category'], undefined);
    assert.equal(findAll(root, (el) => el.dataset['part'] === 'version-server').length, 0);
    await mounted.refreshVersions();
    assert.equal(versionCalls, 0);
    await mounted.refreshProviders();
    assert.equal(setupCalls, 0);
    assert.equal(discBtn(root, 'cat:providers')!.getAttribute('aria-expanded'), 'false');
    assert.equal(findAll(root, (el) => el.dataset['part'] === 'provider-onboarding')[0]!.hidden, false);
    assert.equal(findAll(root, (el) => el.dataset['part'] === 'provider-onboarding')[0]!.dataset['category'], undefined);
    assert.equal(discBtn(root, 'cat:paired-devices')!.getAttribute('aria-expanded'), 'false');
    assert.equal(findAll(root, (el) => el.dataset['deviceId'] === 'dev-1').length, 0);
    assert.equal(discBtn(root, 'cat:offline-storage')!.getAttribute('aria-expanded'), 'false');
    assert.equal(findAll(root, (el) => el.dataset['part'] === 'offline-storage-quota').length, 0);
    assert.equal(findAll(root, (el) => el.classList.contains('imp-wb-setting-row')).length, 0);

    // Excluded filters do not trigger version or provider setup fetches.
    modifiedOnly.value = true;
    await flush();
    assert.equal(versionCalls, 0);
    assert.equal(setupCalls, 0);
    modifiedOnly.value = false;
    section.value = 'appearance';
    await flush();
    assert.equal(versionCalls, 0);
    assert.equal(setupCalls, 0);
    section.value = 'general';
    await flush();
    await mounted.refreshVersions();
    assert.equal(setupCalls, 0);
    // section=general matches Versions & Updates, Offline & Storage, and Paired Devices; clear restores collapsed.
    assert.equal(discBtn(root, 'cat:versions')!.getAttribute('aria-expanded'), 'true');
    assert.ok(versionCalls >= 1);
    assert.equal(discBtn(root, 'cat:offline-storage')!.getAttribute('aria-expanded'), 'true');
    assert.ok(storageCalls >= 1);
    assert.equal(findAll(root, (el) => el.dataset['deviceId'] === 'dev-1').length, 1);
    section.value = '';
    assert.equal(discBtn(root, 'cat:versions')!.getAttribute('aria-expanded'), 'false');
    assert.equal(discBtn(root, 'cat:offline-storage')!.getAttribute('aria-expanded'), 'false');
    assert.equal(discBtn(root, 'cat:paired-devices')!.getAttribute('aria-expanded'), 'false');
    assert.equal(discBtn(root, 'cat:general')!.getAttribute('aria-expanded'), 'false');

    // L1 Plugins -> L2 Alpha/Beta headers with On/Off, modified, and rolled-up count cues; 0 L3/rows.
    const cue = (key: string, part: string) => findAll(discBtn(root, key)!, (el) => el.dataset['part'] === part)[0]?.textContent;
    assert.equal(cue('cat:plugins', 'disc-count'), '9');
    assert.equal(cue('cat:plugins', 'disc-mod'), '2 mod');
    discBtn(root, 'cat:plugins')!.click();
    assert.equal(cue('sec:plugins.alpha', 'disc-status'), 'On');
    assert.equal(cue('sec:plugins.alpha', 'disc-mod'), '2 mod');
    assert.equal(cue('sec:plugins.alpha', 'disc-count'), '8');
    assert.equal(cue('sec:plugins.beta', 'disc-status'), 'Off');
    assert.equal(cue('sec:plugins.beta', 'disc-count'), '1');
    assert.equal(discBtn(root, 'sec:plugins.alpha.media'), undefined);
    assert.equal(findAll(root, (el) => el.classList.contains('imp-wb-setting-row')).length, 0);

    // L2 Alpha -> direct rows (enabled, name, solo.flag) + collapsed L3 Tls, Advanced, and Alpha Media.
    discBtn(root, 'sec:plugins.alpha')!.click();
    assert.deepEqual(
      findAll(root, (el) => el.classList.contains('imp-wb-setting-row')).map((r) => r.dataset['settingPath']),
      ['plugins.alpha.enabled', 'plugins.alpha.name', 'plugins.alpha.solo.flag'],
    );
    assert.equal(discBtn(root, 'grp:plugins.alpha:key:tls')!.getAttribute('aria-expanded'), 'false');
    assert.equal(discBtn(root, 'grp:plugins.alpha:advanced')!.getAttribute('aria-expanded'), 'false');
    assert.equal(discBtn(root, 'sec:plugins.alpha.media')!.getAttribute('aria-expanded'), 'false');
    assert.equal(discBtn(root, 'sec:plugins.alpha.media.audio'), undefined);

    // Expand L3 Tls + edit draft -> re-collapse L2 Alpha & L1 Plugins preserves draft and returns focus to trigger.
    discBtn(root, 'grp:plugins.alpha:key:tls')!.click();
    const certInp = findAll(root, (el) => el.dataset['settingInput'] === 'plugins.alpha.tls.cert')[0]!;
    certInp.value = '/etc/cert.pem';
    certInp.dispatchEvent({ type: 'imp-input' });
    certInp.focus();
    discBtn(root, 'sec:plugins.alpha')!.click();
    assert.equal(doc.activeElement, discBtn(root, 'sec:plugins.alpha'));
    assert.equal(isHiddenInTree(certInp), true);
    discBtn(root, 'sec:plugins.alpha')!.click();
    assert.equal(findAll(root, (el) => el.dataset['settingInput'] === 'plugins.alpha.tls.cert')[0]!.value, '/etc/cert.pem');

    // All-advanced section `dev` renders rows directly without a redundant Advanced sub-group.
    discBtn(root, 'cat:general')!.click();
    discBtn(root, 'sec:dev')!.click();
    assert.equal(discBtn(root, 'grp:dev:advanced'), undefined);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'dev.a').length, 1);

    // Filter collapse override does not clobber userOpen; clearing restores exact prior set.
    discBtn(root, 'sec:plugins.alpha')!.click(); // close alpha before filtering
    query.value = 'debug_cmd';
    assert.equal(isHiddenInTree(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.alpha.debug_cmd')[0]!), false);
    discBtn(root, 'cat:plugins')!.click();
    assert.equal(discBtn(root, 'cat:plugins')!.getAttribute('aria-expanded'), 'false');
    query.value = '';
    assert.equal(discBtn(root, 'cat:plugins')!.getAttribute('aria-expanded'), 'true');
    assert.equal(discBtn(root, 'sec:plugins.alpha')!.getAttribute('aria-expanded'), 'false');
    assert.equal(discBtn(root, 'sec:dev')!.getAttribute('aria-expanded'), 'true');

    // focusField('missing') is a no-op; restart-banner jump clears active filter, expands L1->L2->L3->L4, and focuses.
    query.value = 'dev.a';
    assert.equal(mounted.focusField('does.not.exist'), null);
    assert.equal(query.peek(), 'dev.a');
    const jumpBtn = findAll(root, (el) => el.dataset['action'] === 'jump-setting' && el.dataset['jumpPath'] === 'plugins.alpha.media.audio.codec')[0]!;
    jumpBtn.click();
    assert.equal(query.peek(), '');
    const codecRow = findAll(root, (el) => el.dataset['settingPath'] === 'plugins.alpha.media.audio.codec')[0]!;
    assert.equal(isHiddenInTree(codecRow), false);
    assert.equal(codecRow.contains(doc.activeElement), true);

    // focusField into collapsed Advanced L3 sub-group opens it; async diagnostic re-expands collapsed section.
    const advRow = mounted.focusField('plugins.alpha.debug_cmd') as unknown as FakeEl;
    assert.ok(advRow);
    assert.equal(isHiddenInTree(advRow), false);
    const advInp = findAll(advRow, (el) => el.dataset['settingInput'] === 'plugins.alpha.debug_cmd')[0]!;
    advInp.value = 'bad';
    advInp.dispatchEvent({ type: 'imp-change' });
    discBtn(root, 'grp:plugins.alpha:advanced')!.click();
    discBtn(root, 'sec:plugins.alpha')!.click();
    heldPatches.shift()!({
      ok: false, status: 400, code: 'E_INVALID', error: 'bad cmd',
      diagnostics: [{ path: 'plugins.alpha.debug_cmd', code: 'E_INVALID', message: 'must be executable' }],
    });
    await flush();
    const errRow = findAll(root, (el) => el.dataset['settingPath'] === 'plugins.alpha.debug_cmd')[0]!;
    assert.equal(isHiddenInTree(errRow), false);
    assert.match(findAll(errRow, (el) => el.classList.contains('imp-wb-setting-err'))[0]!.textContent, /must be executable/);

    ac.abort();
  });
});
