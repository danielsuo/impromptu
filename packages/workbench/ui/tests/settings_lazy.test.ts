// Unit tests for lazy category/section/chunk mounting, search/filter parity,
// dirty-draft preservation, and IntersectionObserver-free degradation in
// packages/workbench/ui/settings.ts (task-329, Instant Loads S6a).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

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
  getAttribute(k: string): string | null {
    if (this.attrs.has(k)) return this.attrs.get(k)!;
    if (k.startsWith('data-')) {
      const camel = k.slice(5).replace(/-([a-z])/g, (_m, c: string) => c.toUpperCase());
      if (camel in this.dataset) return this.dataset[camel]!;
    }
    return null;
  }
  hasAttribute(k: string): boolean {
    if (this.attrs.has(k)) return true;
    if (k.startsWith('data-')) {
      const camel = k.slice(5).replace(/-([a-z])/g, (_m, c: string) => c.toUpperCase());
      return camel in this.dataset;
    }
    return false;
  }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
    if (k === 'tabindex') this.tabIndex = -1;
  }
  append(...nodes: (FakeNode | string)[]): void {
    for (const raw of nodes) {
      const n: FakeNode = typeof raw === 'string' ? new FakeText(raw) : raw;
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
  replaceChildren(...nodes: (FakeNode | string)[]): void {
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
      if (sel === '[data-imp-sticky-section], imp-section[sticky]') {
        return el.hasAttribute('data-imp-sticky-section')
          || (el.tagName === 'IMP-SECTION' && el.hasAttribute('sticky'));
      }
      if (sel === ':scope > [data-part="heading"] > [data-part="trigger"], :scope > [aria-expanded]') {
        return el.parentNode === this && el.hasAttribute('aria-expanded');
      }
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
    assert.match(restart.textContent, /Pending changes: plugins\.sec_84\.f_0/);
    assert.equal(restart.textContent.includes('Restart required for:'), false);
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

    // Committing the restored draft sends PATCH with the draft value; editing an already-modified field keeps countModifiedFields at 2 (reconciled against inflated overrideCount).
    restoredStr.dispatchEvent({ type: 'imp-change' });
    await flush();
    assert.equal(patches.length, 1);
    assert.deepEqual(patches[0]!.ops, [{ op: 'set', path: 'plugins.sec_80.f_0', value: 'unsaved-edit' }]);
    assert.equal(snap.peek()!.file.overrideCount, 3);
    assert.equal(settings.countModifiedFields(snap.peek()!), 2);
    assert.equal(findAll(root, (el) => el.dataset['action'] === 'toggle-modified')[0]!.textContent, 'Modified (2)');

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

  it('8. task-511: adopts shared @imp/components/section sticky hierarchy across cat->sec->grp, standalone sections & versions without touching shell.ts', () => {
    const base = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: false });
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();
    const snap = signal<SettingsSnapshot | null>(base);
    const query = signal('');
    const modOnly = signal(false);
    const secSig = signal('');
    settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
      api: {
        getSettings: async () => base,
        getRawSettings: async () => ({ file: base.file, toml: '' }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: base }),
        requestRestart: async () => false,
      },
      snapshot: snap,
      query,
      modifiedOnly: modOnly,
      section: secSig,
      offlineShell: {
        state: signal({ phase: 'ready', warmedUiVersion: 'v1' }),
        clearShellCache: async () => {},
      },
      setQuery: (v) => { query.value = v; },
      setModifiedOnly: (v) => { modOnly.value = v; },
      setSection: (v) => { secSig.value = v; },
      onSnapshotCommitted: () => {},
      signal: ac.signal,
    });
    const page = findAll(root, (el) => el.classList.contains('imp-wb-settings'))[0]!;
    const head = findAll(root, (el) => el.classList.contains('imp-wb-settings-head'))[0]!;
    assert.ok(page && head);

    // Collapsed L1 categories carry sticky-section + sticky-head markers in collapsed state.
    const appCat = findAll(root, (el) => el.dataset['category'] === 'appearance')[0]!;
    assert.equal(appCat.dataset['impStickySection'], '1');
    const appHead = appCat.children[0]!;
    assert.equal(appHead.classList.contains('imp-section-sticky-head'), true);
    assert.equal(appHead.dataset['impStickyHead'], '1');
    assert.equal(appHead.dataset['impStickyCollapsed'], 'true');
    assert.equal(appHead.dataset['impStickyLabel'], 'Appearance & Workbench');

    // Expanding L1 -> L2 -> L3 flips collapsed markers to false and registers nested levels.
    discBtn(root, 'cat:appearance')!.click();
    assert.equal(appHead.dataset['impStickyCollapsed'], 'false');
    assert.equal(appHead.dataset['impStickyLevel'], '1');
    assert.equal(appHead.styleProps.get('--_sticky-z'), 'calc(var(--imp-z-sticky) + 2)');

    discBtn(root, 'sec:ui')!.click();
    const uiSec = findAll(appCat, (el) => el.dataset['sectionId'] === 'ui')[0]!;
    assert.equal(uiSec.dataset['impStickySection'], '1');
    const uiHead = uiSec.children[0]!;
    assert.equal(uiHead.classList.contains('imp-section-sticky-head'), true);
    assert.equal(uiHead.dataset['impStickyCollapsed'], 'false');
    assert.equal(uiHead.dataset['impStickyLevel'], '2');
    assert.equal(uiHead.styleProps.get('--_sticky-z'), 'calc(var(--imp-z-sticky) + 1)');

    // Standalone Devices & Offline sections expose compact sticky L2 headers with description moved below header.
    const devCat = findAll(root, (el) => el.dataset['part'] === 'paired-devices')[0]!;
    assert.equal(devCat.dataset['impStickySection'], '1');
    const offCat = findAll(root, (el) => el.dataset['part'] === 'offline-shell')[0]!;
    assert.equal(offCat.dataset['impStickySection'], '1');
    discBtn(root, 'cat:offline-storage')!.click();
    const offSec = findAll(offCat, (el) => el.classList.contains('imp-wb-settings-sec'))[0]!;
    const offSecHead = findAll(offSec, (el) => el.classList.contains('imp-wb-settings-sec-head'))[0]!;
    assert.equal(offSec.dataset['impStickySection'], '1');
    assert.equal(offSecHead.classList.contains('imp-section-sticky-head'), true);
    assert.equal(offSecHead.dataset['impStickyHead'], '1');
    assert.equal(findAll(offSecHead, (el) => el.classList.contains('imp-wb-settings-sec-desc')).length, 0);

    // Collapsing L2 flips collapsed marker back to true.
    discBtn(root, 'sec:ui')!.click();
    assert.equal(uiHead.dataset['impStickyCollapsed'], 'true');
    assert.equal(uiHead.dataset['impStickyStuck'], 'false');

    // Static CSS & chunk-isolation checks: head z-index above L1, scroll-padding, forced-colors, versions sticky, shell untouched.
    const settingsCss = readFileSync(resolve(WB_UI, 'settings.css'), 'utf8');
    assert.match(settingsCss, /\.imp-wb-settings-head\s*\{[^}]*z-index:\s*calc\(var\(--imp-z-sticky\)\s*\+\s*3\);/s);
    assert.match(settingsCss, /scroll-padding-block-start:\s*calc\(var\(--_sticky-base,\s*var\(--imp-sticky-base,\s*0px\)\)\s*\+\s*var\(--_sticky-stack-h,\s*0px\)/);
    assert.match(settingsCss, /forced-colors:\s*active/);
    const versionsSrc = readFileSync(resolve(WB_UI, 'versions.ts'), 'utf8');
    assert.match(versionsSrc, /disc\.sticky\s*=\s*true/);
    const providersSrc = readFileSync(resolve(WB_UI, 'provider_onboarding.ts'), 'utf8');
    assert.match(providersSrc, /imp-section-sticky-head/);
    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    assert.equal(shellSrc.includes('@imp/components/section'), false, 'shell.ts must not import @imp/components/section');

    ac.abort();
  });

  it('9. task-846 (SV S2a): truncates long paths preserving filename, reconciles Modified (N), hides override-caption, isolates string_list chips, fixes One Dark label, and sets desc title', () => {
    // formatSettingsPath preserves short paths verbatim and keeps trailing filename on long POSIX/Windows paths.
    assert.equal(settings.formatSettingsPath('/tmp/config.toml'), '/tmp/config.toml');
    assert.equal(settings.formatSettingsPath('config.toml'), 'config.toml');
    const longPosix = '/opt/impromptu/projects/workspace/nested/.config/impromptu/live_config.toml';
    const truncPosix = settings.formatSettingsPath(longPosix);
    assert.ok(truncPosix.startsWith('\u2026/'), `expected leading ellipsis: ${truncPosix}`);
    assert.ok(truncPosix.endsWith('/live_config.toml'), `expected trailing filename: ${truncPosix}`);
    assert.ok(truncPosix.length <= 32, `expected <= 32 chars: ${truncPosix.length}`);
    const superLongFile = '/opt/impromptu/' + 'very_long_config_filename_segment_'.repeat(3) + 'config.toml';
    const truncFile = settings.formatSettingsPath(superLongFile, 32);
    assert.ok(truncFile.startsWith('\u2026/'));
    assert.ok(truncFile.endsWith('config.toml'));
    assert.ok(truncFile.length <= 32);

    // countModifiedFields returns actual modified schema fields (ignores inflated overrideCount).
    const base = make99Snapshot();
    const inflated: SettingsSnapshot = {
      ...base,
      file: { ...base.file, path: longPosix, overrideCount: 261 },
      sections: base.sections.map((s) =>
        s.id === 'ui'
          ? {
              ...s,
              fields: [
                ...s.fields.map((f) =>
                  f.path === 'ui.theme'
                    ? { ...f, effectiveValue: 'terminal-one-dark', defaultValue: 'terminal-one-dark' }
                    : f,
                ),
                makeField('ui.allowed_paths', 'string_list', {
                  title: 'Allowed paths',
                  description: 'Long description explaining allowed POSIX paths across workspaces and plugins.',
                  effectiveValue: [
                    '/opt/impromptu/workspace/very/long/nested/directory/tree/for/testing/chip/overflow/prevention/rules.toml',
                    'role:lead',
                  ],
                }),
              ],
            }
          : s,
      ),
    };
    assert.equal(settings.countModifiedFields(inflated), 2);
    assert.equal(inflated.file.overrideCount, 261);

    const doc = new FakeDoc({ width: 1440, withIo: false });
    const { root, ac, mounted } = mountHarness(doc, inflated);
    const modBtn = findAll(root, (el) => el.dataset['action'] === 'toggle-modified')[0]!;
    const fileCap = findAll(root, (el) => el.dataset['part'] === 'file-caption')[0]!;
    const overCap = findAll(root, (el) => el.dataset['part'] === 'override-caption')[0]!;
    assert.equal(modBtn.textContent, 'Modified (2)');
    assert.equal(fileCap.textContent, truncPosix);
    assert.equal(fileCap.title, longPosix);
    assert.equal(overCap.hidden, true);

    assert.equal(mounted.materializeSection('ui'), true);

    // Theme palette label uses 'One Dark' (not '6-hue One Dark') alongside 7 swatches.
    const palette = findAll(root, (el) => el.dataset['part'] === 'theme-palette')[0]!;
    assert.equal(findAll(palette, (el) => el.classList.contains('imp-wb-theme-swatch')).length, 7);
    assert.equal(findAll(palette, (el) => el.classList.contains('imp-wb-theme-palette-label'))[0]!.textContent, 'One Dark');

    // string_list chips use inner .imp-wb-setting-chip-text span + title and local .imp-wb-setting-chip-rm button.
    const chipRow = findAll(root, (el) => el.dataset['settingPath'] === 'ui.allowed_paths')[0]!;
    const chipTexts = findAll(chipRow, (el) => el.classList.contains('imp-wb-setting-chip-text'));
    assert.equal(chipTexts.length, 2);
    assert.equal(chipTexts[0]!.title, chipTexts[0]!.textContent);
    assert.equal(findAll(chipRow, (el) => el.classList.contains('imp-wb-setting-chip-rm')).length, 2);
    assert.equal(findAll(chipRow, (el) => el.classList.contains('imp-wb-chip-remove')).length, 0);

    // Description carries full text in title attribute for 2-line clamp disclosure.
    const descEl = findAll(chipRow, (el) => el.classList.contains('imp-wb-setting-desc'))[0]!;
    assert.equal(descEl.title, descEl.textContent);

    ac.abort();
  });

  it('10. task-854 (SV S2b): upgrades Manage plugins to <imp-button>, keeps standalone View TOML in fileRow, formats Raw TOML path, prunes stale CSS, and surfaces tail Config Notices', async () => {
    const base = make99Snapshot();
    const longPath = '/opt/impromptu/projects/nested/.config/impromptu/live_config.toml';
    const withNotices: SettingsSnapshot = {
      ...base,
      file: { ...base.file, path: longPath },
      unmodeledSections: ['spawn_limits', 'stack'],
      warnings: [
        {
          code: 'W_LEGACY_KEY',
          severity: 'warning',
          path: 'ui.legacy_mode',
          message: 'Legacy key ui.legacy_mode is ignored; use ui.theme instead.',
        },
      ],
    };

    // Cold load: Config Notices tail section follows content/loadingEl and stays hidden while loadingEl[data-pending="1"].
    const coldDoc = new FakeDoc({ width: 443, withIo: false });
    const mqlListeners = new Set<() => void>();
    coldDoc.defaultView['matchMedia'] = (q: string) => ({
      matches: q.includes('coarse'),
      addEventListener: (_ev: string, fn: () => void, opt?: { signal?: AbortSignal }) => {
        mqlListeners.add(fn);
        opt?.signal?.addEventListener('abort', () => mqlListeners.delete(fn), { once: true });
      },
      removeEventListener: (_ev: string, fn: () => void) => { mqlListeners.delete(fn); },
    });
    const coldRoot = coldDoc.createElement('div');
    coldDoc.body.append(coldRoot);
    const coldAc = new AbortController();
    const coldSnap = signal<SettingsSnapshot | null>(null);
    const coldQ = signal('');
    const coldMod = signal(false);
    const coldSec = signal('');
    const emptyWb = signal(true);
    let resolveCold!: (s: SettingsSnapshot | null) => void;
    const coldLoad = new Promise<SettingsSnapshot | null>((r) => { resolveCold = r; });

    settings.mountWorkbenchSettings(coldRoot as unknown as HTMLElement, {
      api: {
        getSettings: async () => withNotices,
        getRawSettings: async () => ({ file: withNotices.file, toml: '[ui]\ntheme = "default"\n' }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: withNotices }),
        requestRestart: async () => true,
      },
      snapshot: coldSnap,
      query: coldQ,
      modifiedOnly: coldMod,
      section: coldSec,
      initialLoad: coldLoad,
      emptyWorkbench: emptyWb,
      setQuery: (v) => { coldQ.value = v; },
      setModifiedOnly: (v) => { coldMod.value = v; },
      setSection: (v) => { coldSec.value = v; },
      onSnapshotCommitted: () => {},
      signal: coldAc.signal,
    });

    const bodyEl = findAll(coldRoot, (el) => el.classList.contains('imp-wb-settings-body'))[0]!;
    const loadingEl = findAll(coldRoot, (el) => el.dataset['part'] === 'loading')[0]!;
    const contentEl = findAll(coldRoot, (el) => el.dataset['part'] === 'sections')[0]!;
    const noticesEl = findAll(coldRoot, (el) => el.dataset['part'] === 'config-notices')[0]!;
    assert.ok(noticesEl, 'config-notices tail section must exist');
    assert.equal(noticesEl.dataset['tail'], '1', 'config-notices must carry data-tail="1"');
    assert.ok(
      bodyEl.children.indexOf(noticesEl) > bodyEl.children.indexOf(contentEl),
      'config-notices must sit after content (never above fold)',
    );
    assert.equal(loadingEl.dataset['pending'], '1');
    assert.equal(noticesEl.hidden, true, 'config-notices hidden while snapshot pending');

    // Manage plugins is an <imp-button> bound via imp-action.
    const manageBtn = findAll(coldRoot, (el) => el.dataset['action'] === 'open-plugins-section')[0]!;
    assert.ok(manageBtn);
    assert.equal(manageBtn.tagName, 'IMP-BUTTON', 'Manage plugins must be an <imp-button>');
    coldQ.value = 'foo';
    coldMod.value = true;
    manageBtn.dispatchEvent({ type: 'imp-action', detail: { id: 'open-plugins-section' } });
    assert.equal(coldQ.peek(), '');
    assert.equal(coldMod.peek(), false);
    assert.equal(coldSec.peek(), 'plugins');
    coldSec.value = '';

    // Standalone !inShell View TOML lives inside .imp-wb-settings-file (not wrapping .imp-wb-settings-bar).
    const fileRow = findAll(coldRoot, (el) => el.classList.contains('imp-wb-settings-file'))[0]!;
    const barEl = findAll(coldRoot, (el) => el.classList.contains('imp-wb-settings-bar'))[0]!;
    const tomlInFile = findAll(fileRow, (el) => el.dataset['action'] === 'view-toml');
    const tomlInBar = findAll(barEl, (el) => el.dataset['action'] === 'view-toml');
    assert.equal(tomlInFile.length, 1, 'standalone View TOML sits inline in fileRow');
    assert.equal(tomlInBar.length, 0, 'standalone View TOML must not wrap bar on mobile');

    // Resolve snapshot -> Config Notices becomes visible, collapsed by default, symmetric open/close.
    coldSnap.value = withNotices;
    resolveCold(withNotices);
    await flush();
    assert.equal(noticesEl.hidden, false);
    const noticesBtn = discBtn(coldRoot, 'cat:config-notices')!;
    assert.ok(noticesBtn);
    assert.equal(noticesBtn.getAttribute('aria-expanded'), 'false');
    noticesBtn.click();
    assert.equal(noticesBtn.getAttribute('aria-expanded'), 'true');
    assert.match(noticesEl.textContent, /spawn_limits/);
    assert.match(noticesEl.textContent, /stack/);
    assert.match(noticesEl.textContent, /W_LEGACY_KEY/);
    assert.match(noticesEl.textContent, /Legacy key ui\.legacy_mode is ignored/);
    assert.ok(findAll(noticesEl, (el) => el.dataset['action'] === 'notices-view-toml').length === 1);
    noticesBtn.click();
    assert.equal(noticesBtn.getAttribute('aria-expanded'), 'false');

    // Unrelated section= deep links and modifiedOnly hide Config Notices; section=config-notices shows it.
    coldSec.value = 'appearance';
    assert.equal(noticesEl.hidden, true);
    coldSec.value = 'config-notices';
    assert.equal(noticesEl.hidden, false);
    coldSec.value = '';
    coldMod.value = true;
    assert.equal(noticesEl.hidden, true);
    coldMod.value = false;

    // Empty unmodeledSections + warnings hides Config Notices completely.
    coldSnap.value = { ...base, unmodeledSections: [], warnings: [] };
    assert.equal(noticesEl.hidden, true);

    // Raw TOML dialog formats long path preserving trailing filename and stores full path for copy.
    coldSnap.value = withNotices;
    tomlInFile[0]!.click();
    await flush();
    const rawDlg = findAll(coldDoc.body, (el) => el.id === 'workbench-settings-toml-dialog')[0]!;
    assert.ok(rawDlg);
    const rawPathEl = findAll(rawDlg, (el) => el.classList.contains('imp-wb-settings-path'))[0]!;
    assert.equal(rawPathEl.textContent, settings.formatSettingsPath(longPath));
    assert.equal(rawPathEl.title, longPath);
    assert.equal(rawPathEl.dataset['fullPath'], longPath);
    assert.equal(findAll(rawDlg, (el) => el.classList.contains('imp-wb-toml-actions')).length, 1);

    // Pruned stale CSS rules in settings.css.
    const cssSrc = readFileSync(resolve(WB_UI, 'settings.css'), 'utf8');
    assert.equal(/\.imp-wb-settings-cat\[data-tail\]\s+\[hidden\]/.test(cssSrc), false, 'stale data-tail [hidden] pruned');
    assert.equal(/\.imp-wb-settings-empty-workbench-link\b/.test(cssSrc), false, 'stale empty-workbench-link pruned');

    // Aborting opts.signal removes matchMedia('(any-pointer: coarse)') listener cleanly (EC1).
    assert.equal(mqlListeners.size, 1, 'coarse matchMedia listener registered while mounted');
    coldAc.abort();
    assert.equal(mqlListeners.size, 0, 'coarse matchMedia listener removed on opts.signal abort');
  });

  it('11. task-900 (SV S2c): shortens configured secret placeholder, groups emptyWorkbenchNotice actions via imp-action, gates :hover, relocates .imp-wb-pair-uri, and keeps settings.css <= 4,721 B gz', () => {
    const base = make99Snapshot();
    const withSecrets: SettingsSnapshot = {
      ...base,
      sections: base.sections.map((s) =>
        s.id === 'ui'
          ? {
              ...s,
              fields: [
                ...s.fields,
                makeField('ui.api_key', 'secret', {
                  title: 'Configured secret',
                  source: 'user',
                  modified: true,
                  secretState: { configured: true, source: 'user', sourceLabel: 'config.toml' },
                }),
                makeField('ui.extra_key', 'secret', {
                  title: 'Unconfigured secret',
                  secretState: { configured: false, source: 'none' },
                }),
              ],
            }
          : s,
      ),
    };

    // 3-button emptyWorkbenchNotice: wrapped in .imp-wb-settings-banner-actions, open-cloud-launcher primary, imp-action parity.
    const doc3 = new FakeDoc({ width: 1440, withIo: false });
    const root3 = doc3.createElement('div');
    doc3.body.append(root3);
    const ac3 = new AbortController();
    const snap3 = signal<SettingsSnapshot | null>(withSecrets);
    const q3 = signal('');
    const mod3 = signal(false);
    const sec3 = signal('');
    const empty3 = signal(true);
    let demoCount = 0;
    const cloudSteps: number[] = [];
    const mounted3 = settings.mountWorkbenchSettings(root3 as unknown as HTMLElement, {
      api: {
        getSettings: async () => withSecrets,
        getRawSettings: async () => ({ file: withSecrets.file, toml: '' }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: withSecrets }),
        requestRestart: async () => false,
      },
      snapshot: snap3,
      query: q3,
      modifiedOnly: mod3,
      section: sec3,
      emptyWorkbench: empty3,
      onboarding: { onTryDemo: () => { demoCount += 1; } },
      cloud: { onOpenLauncher: (step = 1) => { cloudSteps.push(step); } },
      setQuery: (v) => { q3.value = v; },
      setModifiedOnly: (v) => { mod3.value = v; },
      setSection: (v) => { sec3.value = v; },
      onSnapshotCommitted: () => {},
      signal: ac3.signal,
    });

    assert.equal(mounted3.materializeSection('ui'), true);
    const cfgInp = findAll(root3, (el) => el.dataset['settingInput'] === 'ui.api_key')[0]!;
    const uncfgInp = findAll(root3, (el) => el.dataset['settingInput'] === 'ui.extra_key')[0]!;
    assert.equal(cfgInp.placeholder, 'New secret\u2026', 'configured secret uses shortened New secret… placeholder');
    assert.equal(uncfgInp.placeholder, 'Enter secret\u2026', 'unconfigured secret keeps Enter secret… placeholder');

    const notice3 = findAll(root3, (el) => el.dataset['part'] === 'empty-workbench-notice')[0]!;
    const actionsWrap3 = notice3.children.find((c) => c.classList.contains('imp-wb-settings-banner-actions'));
    assert.ok(actionsWrap3, 'emptyWorkbenchNotice buttons must be grouped inside .imp-wb-settings-banner-actions');
    assert.equal(notice3.children.length, 2, 'emptyWorkbenchNotice has text + single actions wrapper (no scattered direct buttons)');
    assert.deepEqual(
      actionsWrap3.children.map((b) => b.dataset['action']),
      ['open-plugins-section', 'try-demo', 'open-cloud-launcher'],
    );
    const cloudBtn3 = actionsWrap3.children[2]!;
    assert.equal(cloudBtn3.variant, 'primary', 'open-cloud-launcher keeps variant=primary');
    actionsWrap3.children[1]!.dispatchEvent({ type: 'imp-action', detail: { id: 'try-demo' } });
    cloudBtn3.dispatchEvent({ type: 'imp-action', detail: { id: 'open-cloud-launcher' } });
    assert.equal(demoCount, 1, 'Try Demo responds to imp-action');
    assert.deepEqual(cloudSteps, [1], 'Cloud CTA responds to imp-action with step 1');
    ac3.abort();

    // 1-button emptyWorkbenchNotice stays unpopulated while hidden, then wraps Manage plugins cleanly.
    const doc1 = new FakeDoc({ width: 1440, withIo: false });
    const root1 = doc1.createElement('div');
    doc1.body.append(root1);
    const ac1 = new AbortController();
    const empty1 = signal(false);
    settings.mountWorkbenchSettings(root1 as unknown as HTMLElement, {
      api: {
        getSettings: async () => withSecrets,
        getRawSettings: async () => ({ file: withSecrets.file, toml: '' }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: withSecrets }),
        requestRestart: async () => false,
      },
      snapshot: signal<SettingsSnapshot | null>(withSecrets),
      query: signal(''),
      modifiedOnly: signal(false),
      section: signal(''),
      emptyWorkbench: empty1,
      setQuery: () => {},
      setModifiedOnly: () => {},
      setSection: () => {},
      onSnapshotCommitted: () => {},
      signal: ac1.signal,
    });
    const notice1 = findAll(root1, (el) => el.dataset['part'] === 'empty-workbench-notice')[0]!;
    assert.equal(notice1.hidden, true);
    assert.equal(notice1.children.length, 0, 'emptyWorkbenchNotice defers child DOM until shown');
    empty1.value = true;
    assert.equal(notice1.hidden, false);
    const actionsWrap1 = notice1.children.find((c) => c.classList.contains('imp-wb-settings-banner-actions'));
    assert.ok(actionsWrap1, '1-button emptyWorkbenchNotice wraps Manage plugins in .imp-wb-settings-banner-actions');
    assert.deepEqual(actionsWrap1.children.map((b) => b.dataset['action']), ['open-plugins-section']);
    ac1.abort();

    // Static CSS & budget invariants for settings.css and lazy SETTINGS_EDITOR_CSS.
    const cssSrc = readFileSync(resolve(WB_UI, 'settings.css'), 'utf8');
    const tsSrc = readFileSync(resolve(WB_UI, 'settings.ts'), 'utf8');
    const lazyCss = tsSrc.slice(tsSrc.indexOf('const SETTINGS_EDITOR_CSS'), tsSrc.indexOf('const settingsStyledDocs'));

    // Zero ungated :hover rules in settings.css: removing the @media (hover: hover) and (pointer: fine) block leaves zero :hover.
    const hoverMediaRe = /@media\s*\(hover:\s*hover\)\s*and\s*\(pointer:\s*fine\)\s*\{[\s\S]*?\n  \}/g;
    assert.match(cssSrc, hoverMediaRe, 'settings.css gates :hover inside @media (hover: hover) and (pointer: fine)');
    assert.equal(cssSrc.replace(hoverMediaRe, '').includes(':hover'), false, 'zero ungated :hover rules remain in settings.css');

    // Dialog-only .imp-wb-pair-uri visual styling relocated to lazy SETTINGS_EDITOR_CSS (keeping only the scroll-contract stub in settings.css); secret added to 320px & 47rem stack rules.
    assert.match(lazyCss, /\.imp-wb-pair-uri\s*\{/, '.imp-wb-pair-uri present in lazy SETTINGS_EDITOR_CSS');
    assert.equal(/\.imp-wb-pair-uri\s*\{[^}]*max-block-size/.test(cssSrc), false, '.imp-wb-pair-uri visual rules relocated out of eager settings.css');
    assert.match(lazyCss, /\.imp-wb-pair-field\s*>\s*:is\(imp-input,\s*imp-select\)\s*\{\s*inline-size:\s*100%;/s);
    assert.match(lazyCss, /\.imp-wb-sc\s*>\s*imp-input\s*\{\s*inline-size:\s*100%;/s);
    assert.match(cssSrc, /\[data-setting-control='secret'\]/);

    // Eager settings.css gzipped size stays <= 4,721 B.
    const gzBytes = gzipSync(Buffer.from(cssSrc, 'utf8'), { level: 9 }).length;
    assert.ok(gzBytes <= 4721, `settings.css gzipped must be <= 4,721 B (got ${gzBytes} B)`);
  });

  it('12. task-924 (SV S2d): wraps long notice tokens & dedupes code prefix, reconciles countModifiedFields via stripRawShortcutSections, seals header DPR seam & uses record_map subgrid', () => {
    const base = make99Snapshot();
    const withShortcutMods: SettingsSnapshot = {
      ...base,
      unmodeledSections: ['spawn_limits'],
      warnings: [
        {
          code: 'W_LEGACY_KEY',
          severity: 'warning',
          path: 'ui.legacy_mode',
          message: 'Legacy key ui.legacy_mode is ignored; use ui.theme instead.',
        },
        {
          code: 'W_LEGACY_KEY',
          severity: 'warning',
          path: 'ui.shortcuts.open_palette',
          message: 'W_LEGACY_KEY: legacy \'ui.shortcuts.open_palette\' maps to ui.shortcuts.plugins.workbench."workbench.omnibox.focus"',
        },
        {
          code: 'W_FOO',
          severity: 'warning',
          path: 'ui.foo',
          message: 'W_FOO: ',
        },
      ],
      sections: [
        ...base.sections.map((s) =>
          s.id === 'plugins.sec_28'
            ? {
                ...s,
                enabledField: makeField('plugins.sec_28.enabled', 'boolean', {
                  title: 'Enabled',
                  defaultValue: true,
                  effectiveValue: false,
                  userValue: false,
                  source: 'user',
                  modified: true,
                }),
              }
            : s,
        ),
        {
          id: 'ui.shortcuts',
          category: 'appearance',
          title: 'Keyboard Shortcuts',
          description: 'Customize key bindings.',
          order: 1,
          fields: [
            makeField('ui.shortcuts.preset', 'enum', {
              title: 'Preset',
              defaultValue: 'minimal',
              effectiveValue: 'vim',
              userValue: 'vim',
              source: 'user',
              modified: true,
            }),
            makeField('ui.shortcuts.chord_timeout_ms', 'integer', {
              title: 'Chord timeout',
              defaultValue: 750,
              effectiveValue: 900,
              userValue: 900,
              source: 'user',
              modified: true,
            }),
            makeField('ui.shortcuts.open_palette', 'chord', {
              title: 'Open palette',
              defaultValue: 'Mod+K',
              effectiveValue: 'Mod+P',
              userValue: 'Mod+P',
              source: 'user',
              modified: true,
            }),
          ],
        },
        {
          id: 'ui.shortcuts.plugins',
          category: 'appearance',
          title: 'Plugin Shortcuts',
          description: 'Per-plugin overrides.',
          order: 2,
          fields: [
            makeField('ui.shortcuts.plugins.workbench', 'record_map', {
              title: 'Workbench',
              defaultValue: {},
              effectiveValue: { 'workbench.omnibox.focus': 'Mod+P' },
              userValue: { 'workbench.omnibox.focus': 'Mod+P' },
              source: 'user',
              modified: true,
            }),
          ],
        },
      ],
    };

    // EC2: base has 2 modified fields (sec_80.f_0, sec_84.f_0) + plugins.sec_28.enabled (1) + ui.shortcuts.preset (1) +
    // ui.shortcuts.chord_timeout_ms (1) = 5; stripped legacy ui.shortcuts.open_palette and ui.shortcuts.plugins.* are excluded.
    assert.equal(settings.countModifiedFields(withShortcutMods), 5);

    const doc = new FakeDoc({ width: 375, withIo: false });
    const { root, ac } = mountHarness(doc, withShortcutMods);
    const modBtn = findAll(root, (el) => el.dataset['action'] === 'toggle-modified')[0]!;
    assert.equal(modBtn.textContent, 'Modified (5)', 'Modified (N) matches stripped visible sections');

    // Sum of unfiltered L1 [data-part="disc-mod"] badges equals countModifiedFields.
    const l1ModBadges = findAll(root, (el) => el.dataset['part'] === 'disc-mod');
    let l1ModSum = 0;
    for (const b of l1ModBadges) {
      const m = /^(\d+)\s+mod$/.exec(b.textContent.trim());
      if (m) l1ModSum += Number(m[1]);
    }
    assert.equal(l1ModSum, 5, 'sum of L1 disc-mod badges equals Modified (5)');

    // EC1: Config Notices strips duplicate leading `${w.code}: ` only when trimmed remainder is non-empty.
    discBtn(root, 'cat:config-notices')!.click();
    const items = findAll(root, (el) => el.classList.contains('imp-wb-notices-item'));
    assert.equal(items.length, 3);
    const itemMsgs = items.map((li) => {
      const badge = li.children.find((c) => c.tagName === 'IMP-BADGE')!;
      const msg = li.children.find((c) => c.tagName === 'SPAN')!;
      return { code: badge.textContent, msg: msg.textContent };
    });
    assert.deepEqual(itemMsgs[0], {
      code: 'W_LEGACY_KEY',
      msg: 'Legacy key ui.legacy_mode is ignored; use ui.theme instead.',
    });
    assert.deepEqual(itemMsgs[1], {
      code: 'W_LEGACY_KEY',
      msg: 'legacy \'ui.shortcuts.open_palette\' maps to ui.shortcuts.plugins.workbench."workbench.omnibox.focus"',
    });
    assert.deepEqual(itemMsgs[2], {
      code: 'W_FOO',
      msg: 'W_FOO: ',
    });
    ac.abort();

    // EC1 / EC3 / EC4 static CSS invariants.
    const cssSrc = readFileSync(resolve(WB_UI, 'settings.css'), 'utf8');
    const tsSrc = readFileSync(resolve(WB_UI, 'settings.ts'), 'utf8');
    const lazyCss = tsSrc.slice(tsSrc.indexOf('const SETTINGS_EDITOR_CSS'), tsSrc.indexOf('const settingsStyledDocs'));
    assert.match(lazyCss, /\.imp-wb-notices-item\s*\{[^}]*overflow-wrap:\s*anywhere;/s);
    assert.match(lazyCss, /\.imp-wb-notices-item\s*>\s*:is\(span,\s*code\)\s*\{[^}]*min-inline-size:\s*0;[^}]*max-inline-size:\s*100%;[^}]*overflow-wrap:\s*anywhere;/s);
    assert.match(cssSrc, /\.imp-wb-settings-head\s*\{[^}]*box-shadow:\s*0\s+-2px\s+0\s+var\(--imp-surface-2\);/s);
    assert.match(cssSrc, /@media\s*\(forced-colors:\s*active\)\s*\{[^}]*box-shadow:\s*none;/s);
    assert.match(cssSrc, /\.imp-wb-setting-map\s*\{[^}]*display:\s*grid;[^}]*grid-template-columns:\s*minmax\(0,\s*1fr\)\s+minmax\(0,\s*1fr\)\s+auto;/s);
    assert.match(cssSrc, /grid-template-columns:\s*subgrid;/);
    assert.match(cssSrc, /\.imp-wb-setting-map-val:last-child\s*\{[^}]*grid-column:\s*2\s*\/\s*-1;/s);
  });

  it('13. task-7492: mounts lazy cat:navigation section, toggles ui.nav_rail, saves diverged bar & resets to default', async () => {
    const pagesMod = await import('../pages.ts');
    const mkPg = (id: string, title: string, nav: 'primary' | 'actions' | 'none', navOrder: number) =>
      pagesMod.normalizeWorkbenchPageInput({
        id, plugin: id === 'settings' ? 'workbench' : 'ext', title, icon: 'circle',
        nav, navOrder, defaultPriority: id === 'settings' ? 1000 : navOrder, mode: 'module', layout: 'pane', widget: `ext.${id}`,
      })!;
    const pages = signal([
      mkPg('alpha', 'Alpha', 'primary', 20),
      mkPg('beta', 'Beta', 'primary', 21),
      mkPg('gamma', 'Gamma', 'none', 30),
      pagesMod.SETTINGS_PAGE_DESCRIPTOR,
    ]);
    const layout = signal<ReturnType<typeof pagesMod.normalizeWorkbenchNavLayout>>(null);
    let customizeCalls = 0;
    let resetCalls = 0;
    const patches: Array<readonly { op: string; path: string; value?: unknown }[]> = [];
    const mkSnap = (navRail: Record<string, unknown> | null): SettingsSnapshot => ({
      file: { path: 'policy:store.settings', exists: false, writable: true, baseHash: 'v0', overrideCount: navRail ? 1 : 0 },
      pendingRestartKeys: [],
      allowRestart: true,
      sections: [],
      unmodeledSections: [],
      values: navRail ? { ui: { nav_rail: navRail } } : {},
      meta: { 'ui.nav_rail': navRail ? { source: 'user', modified: true } : { source: 'default', modified: false } },
    });
    const snap = signal<SettingsSnapshot | null>(mkSnap(null));
    const query = signal('');
    const modifiedOnly = signal(false);
    const section = signal('');
    const doc = new FakeDoc({ width: 1200, withIo: true, withRaf: true });
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();

    settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
      api: {
        getSettings: async () => snap.peek()!,
        getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
        patchSettings: async (_base, ops) => {
          patches.push(ops);
          const op = ops[0]!;
          const nextVal = op.op === 'set' ? (op.value as Record<string, unknown>) : null;
          return { ok: true, changedPaths: ['ui.nav_rail'], wrote: true, snapshot: mkSnap(nextVal) };
        },
        requestRestart: async () => false,
      },
      versions: false,
      pluginSetup: false,
      navigation: {
        pages,
        nav: {
          layout,
          reset: () => { resetCalls += 1; layout.value = null; return true; },
          openCustomize: async () => { customizeCalls += 1; return true; },
        },
      },
      snapshot: snap,
      query,
      modifiedOnly,
      section,
      setQuery: (v) => { query.value = v; },
      setModifiedOnly: (v) => { modifiedOnly.value = v; },
      setSection: (v) => { section.value = v; },
      onSnapshotCommitted: (next, changed) => {
        if (changed.includes('ui.nav_rail')) {
          const ui = next.values?.['ui'] as Record<string, unknown> | undefined;
          const nr = ui?.['nav_rail'] as Record<string, unknown> | undefined;
          layout.value = nr ? pagesMod.normalizeWorkbenchNavLayout({ pinned: nr['order'], unpinned: nr['unpinned'] }) : null;
        }
      },
      signal: ac.signal,
    });
    await flush();

    // Collapsed by default with 0 mounted rows.
    const btn = discBtn(root, 'cat:navigation')!;
    assert.equal(btn.getAttribute('aria-expanded'), 'false');
    assert.equal(findAll(root, (el) => el.dataset['part'] === 'navigation-view-row').length, 0);

    // Filter matching.
    assert.equal(settings.matchesNavigationFilter('', true, '', false), false);
    assert.equal(settings.matchesNavigationFilter('', true, '', true), true);
    assert.equal(settings.matchesNavigationFilter('', false, 'navigation', false), true);
    assert.equal(settings.matchesNavigationFilter('', false, 'models', false), false);
    assert.equal(settings.matchesNavigationFilter('pinned', false, '', false), true);

    // Expand and verify rows + Default badges + switches.
    btn.click();
    await flush();
    const rows = findAll(root, (el) => el.dataset['part'] === 'navigation-view-row');
    assert.deepEqual(rows.map((r) => r.dataset['pageId']), ['alpha', 'beta', 'settings', 'gamma']);
    const gammaSw = findAll(root, (el) => el.dataset['part'] === 'navigation-view-toggle' && el.dataset['pageId'] === 'gamma')[0]!;
    assert.equal(gammaSw.checked, false);

    // Toggle gamma ON -> commits ui.nav_rail patch.
    gammaSw.checked = true;
    gammaSw.dispatchEvent(new Event('imp-change'));
    await flush();
    assert.deepEqual(patches[0], [{ op: 'set', path: 'ui.nav_rail', value: { order: ['alpha', 'beta', 'gamma', 'settings'] } }]);
    assert.deepEqual(layout.peek()?.pinned, ['alpha', 'beta', 'gamma', 'settings']);

    // Diverged local layout reveals Save current bar; clicking persists it.
    const saveBtn = findAll(root, (el) => el.dataset['action'] === 'save-nav-config')[0]!;
    assert.equal(saveBtn.hidden, true);
    layout.value = pagesMod.normalizeWorkbenchNavLayout({ pinned: ['gamma', 'alpha', 'beta', 'settings'], unpinned: [] });
    await flush();
    assert.equal(saveBtn.hidden, false);
    saveBtn.dispatchEvent(new Event('imp-action'));
    await flush();
    assert.deepEqual(patches[1], [{ op: 'set', path: 'ui.nav_rail', value: { order: ['gamma', 'alpha', 'beta', 'settings'] } }]);
    assert.equal(saveBtn.hidden, true);

    // Customize order delegates to nav.openCustomize.
    findAll(root, (el) => el.dataset['action'] === 'open-nav-customize')[0]!.dispatchEvent(new Event('imp-action'));
    assert.equal(customizeCalls, 1);

    // Reset to default unsets saved ui.nav_rail; local-only reset calls nav.reset().
    const resetBtn = findAll(root, (el) => el.dataset['action'] === 'reset-nav-config')[0]!;
    resetBtn.dispatchEvent(new Event('imp-action'));
    await flush();
    assert.deepEqual(patches[2], [{ op: 'unset', path: 'ui.nav_rail' }]);
    assert.equal(layout.peek(), null);

    layout.value = pagesMod.normalizeWorkbenchNavLayout({ pinned: ['alpha'], unpinned: ['beta', 'settings'] });
    await flush();
    const alphaSw = findAll(root, (el) => el.dataset['part'] === 'navigation-view-toggle' && el.dataset['pageId'] === 'alpha')[0]!;
    assert.equal(alphaSw.disabled, true, 'last pinned view cannot be toggled off');
    resetBtn.dispatchEvent(new Event('imp-action'));
    await flush();
    assert.equal(resetCalls, 1);
    ac.abort();
  });

  it('14. task-7893: mounts lazy cat:permissions section (0 reads until open), formats Until/active rules, updates autonomy default, and revokes with CAS retry', async () => {
    const nowMs = 1_700_000_000_000;
    const baseSnap: SettingsSnapshot = {
      file: { path: 'policy:store.settings', exists: false, writable: true, baseHash: 'v0', overrideCount: 0 },
      pendingRestartKeys: [],
      allowRestart: true,
      sections: [],
      unmodeledSections: [],
    };
    const rAlways = {
      id: 'r-1', effect: 'allow' as const,
      what: [{ kind: 'class', value: 'two_way' }],
      where: [{ kind: 'channel', value: 'main' }],
      when: { kind: 'always' },
      created_at_ms: nowMs - 5_000, created_by: 'human:owner',
    };
    const rUntil = {
      id: 'r-2', effect: 'allow' as const,
      what: [{ kind: 'shell_prefix', value: 'cargo' }],
      where: [{ kind: 'workspace', value: '/tmp/work/impromptu' }],
      when: { kind: 'until', value: nowMs + 42 * 60_000 },
      created_at_ms: nowMs - 5_000, created_by: 'human:owner',
    };
    const rExpired = {
      id: 'r-exp', effect: 'allow' as const,
      what: [{ kind: 'any' }],
      where: [],
      when: { kind: 'until', value: nowMs - 1 },
      created_at_ms: nowMs - 9_000, created_by: 'human:owner',
    };
    const permUi = await import('../../../permissions/ui/index.ts');
    assert.equal(permUi.formatPermissionRuleRow(rAlways, nowMs).summary, 'two-way · #main · always');
    assert.equal(permUi.formatPermissionRuleRow(rUntil, nowMs).summary, 'cargo * · impromptu · 42m left');
    assert.equal(permUi.formatPermissionRuleRow(rExpired, nowMs).expired, true);

    let loads = 0;
    let storeVer = 1;
    let storePolicy: 'always_ask' | 'auto_allow_read_only' | 'auto_allow_in_workspace' | 'auto_allow_all' | null = null;
    let storeRules = [rAlways, rUntil, rExpired];
    let conflictOnce = true;
    const saves: Array<{ expected: number; defaultPolicy: string | null; ids: string[] }> = [];

    const doc = new FakeDoc({ width: 1200, withIo: true, withRaf: true });
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();
    permUi.registerPermissionsUi(doc as unknown as Document, ac.signal);
    const permEnabled = signal(true);
    const snap = signal<SettingsSnapshot | null>(baseSnap);
    const query = signal('');
    const modifiedOnly = signal(false);
    const section = signal('');

    settings.mountWorkbenchSettings(root as unknown as HTMLElement, {
      api: {
        getSettings: async () => baseSnap,
        getRawSettings: async () => ({ file: baseSnap.file, toml: '' }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: baseSnap }),
        requestRestart: async () => false,
      },
      snapshot: snap,
      query,
      modifiedOnly,
      section,
      permissions: {
        enabled: permEnabled,
        now: () => nowMs,
        api: {
          load: async () => {
            loads += 1;
            return { version: storeVer, defaultPolicy: storePolicy, rules: storeRules.slice() };
          },
          save: async (expected, next) => {
            saves.push({ expected, defaultPolicy: next.defaultPolicy, ids: next.rules.map((r) => r.id) });
            if (conflictOnce) {
              conflictOnce = false;
              storeVer = 2;
              return { ok: false, conflict: true, error: 'stale' };
            }
            storeVer = expected + 1;
            storePolicy = next.defaultPolicy;
            storeRules = next.rules.slice() as typeof storeRules;
            return { ok: true, version: storeVer };
          },
        },
      },
      setQuery: (v) => { query.value = v; },
      setModifiedOnly: (v) => { modifiedOnly.value = v; },
      onSnapshotCommitted: () => {},
      signal: ac.signal,
    });
    const flush = async () => { for (let i = 0; i < 6; i++) await Promise.resolve(); };
    await flush();
    const permSec = findAll(root, (el) => el.dataset['part'] === 'permissions')[0]!;
    assert.equal(permSec.dataset['tail'], '1');
    assert.equal(permSec.hidden, false);
    assert.equal(loads, 0, 'collapsed Permissions disclosure must issue 0 reads');

    // Expand Permissions -> loads once, shows 2 active rules (hides expired), 4 autonomy options.
    const discBtn = findAll(permSec, (el) => el.dataset['discKey'] === 'cat:permissions')[0]!;
    discBtn.dispatchEvent(new Event('click'));
    await flush();
    assert.equal(loads, 1);
    const sel = findAll(permSec, (el) => el.dataset['part'] === 'permissions-default-select')[0]!;
    assert.deepEqual(
      (sel.options as Array<{ value: string; label: string }>).map((o) => [o.value, o.label]),
      [
        ['always_ask', 'Always ask'],
        ['auto_allow_read_only', 'Read-only'],
        ['auto_allow_in_workspace', 'In workspace'],
        ['auto_allow_all', 'Turbo (all)'],
      ],
    );
    assert.equal(sel.value, 'auto_allow_read_only');
    const rows = findAll(permSec, (el) => el.dataset['part'] === 'permission-rule-row');
    assert.deepEqual(rows.map((r) => r.dataset['ruleId']), ['r-1', 'r-2']);

    // Revoke r-1 -> retries once on CAS conflict and removes r-1.
    const rev1 = findAll(rows[0]!, (el) => el.dataset['action'] === 'revoke-permission-rule')[0]!;
    rev1.dispatchEvent(new Event('imp-action'));
    await flush();
    assert.equal(saves.length, 2);
    assert.equal(saves[0]!.expected, 1);
    assert.equal(saves[1]!.expected, 2);
    assert.deepEqual(
      findAll(permSec, (el) => el.dataset['part'] === 'permission-rule-row').map((r) => r.dataset['ruleId']),
      ['r-2'],
    );

    // Switch default autonomy to Turbo (all), then back to configured default (clears override to null).
    sel.value = 'auto_allow_all';
    sel.dispatchEvent(new Event('imp-change'));
    assert.equal(sel.value, 'auto_allow_all', 'autonomy selector must stay optimistic while save is in flight');
    await flush();
    assert.equal(storePolicy, 'auto_allow_all');
    assert.equal(saves[2]!.expected, 3);
    assert.equal(saves[2]!.defaultPolicy, 'auto_allow_all');
    sel.value = 'auto_allow_read_only';
    sel.dispatchEvent(new Event('imp-change'));
    await flush();
    assert.equal(storePolicy, null);
    assert.equal(saves[3]!.defaultPolicy, null);

    // Disabling the permissions plugin hides cat:permissions and disposes its mounted panel.
    permEnabled.value = false;
    await flush();
    assert.equal(permSec.hidden, true);
    assert.equal(findAll(permSec, (el) => el.dataset['part'] === 'permissions-panel').length, 0);
    ac.abort();

    // Load error clears permDirty (no spin-retry on re-render) and retries on collapse -> re-open.
    let errLoads = 0;
    let shouldFail = true;
    const doc2 = new FakeDoc({ width: 1200, withIo: true, withRaf: true });
    const root2 = doc2.createElement('div');
    doc2.body.append(root2);
    const ac2 = new AbortController();
    permUi.registerPermissionsUi(doc2 as unknown as Document, ac2.signal);
    const q2 = signal('');
    settings.mountWorkbenchSettings(root2 as unknown as HTMLElement, {
      api: {
        getSettings: async () => baseSnap,
        getRawSettings: async () => ({ file: baseSnap.file, toml: '' }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: baseSnap }),
        requestRestart: async () => false,
      },
      snapshot: signal<SettingsSnapshot | null>(baseSnap),
      query: q2,
      modifiedOnly: signal(false),
      section: signal(''),
      permissions: {
        now: () => nowMs,
        api: {
          load: async () => {
            errLoads += 1;
            if (shouldFail) throw new Error('boom');
            return { version: 1, defaultPolicy: null, rules: [] };
          },
          save: async () => ({ ok: true, version: 2 }),
        },
      },
      setQuery: (v) => { q2.value = v; },
      setModifiedOnly: () => {},
      onSnapshotCommitted: () => {},
      signal: ac2.signal,
    });
    await flush();
    const dBtn2 = findAll(root2, (el) => el.dataset['discKey'] === 'cat:permissions')[0]!;
    dBtn2.dispatchEvent(new Event('click'));
    await flush();
    assert.equal(errLoads, 1);
    q2.value = 'perm';
    await flush();
    q2.value = '';
    await flush();
    assert.equal(errLoads, 1, 'must not spin-retry failed load on re-render');
    shouldFail = false;
    dBtn2.dispatchEvent(new Event('click')); // collapse
    dBtn2.dispatchEvent(new Event('click')); // re-open
    await flush();
    assert.equal(errLoads, 2, 're-opening after error retries load');
    ac2.abort();
  });
});
