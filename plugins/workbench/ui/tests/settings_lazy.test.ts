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

describe('Workbench Settings lazy mounting & containment (task-329)', () => {
  it('1. keeps initial 99-section / 620+ field DOM < 1,800 nodes without IntersectionObserver and supports explicit materialization', () => {
    const snap0 = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: false });
    const { root, ac, mounted } = mountHarness(doc, snap0);

    const counts = countAllNodes(root);
    assert.ok(counts.total < 1800, `expected < 1,800 total DOM nodes, got ${JSON.stringify(counts)}`);
    assert.ok(counts.elements < 1200, `expected < 1,200 elements, got ${JSON.stringify(counts)}`);

    // All 99 section shells exist with estimated intrinsic block sizes, while off-screen rows stay deferred.
    const shells = findAll(root, (el) => el.classList.contains('imp-wb-settings-sec') && Boolean(el.dataset['sectionId']));
    assert.equal(shells.length, 99);
    const deferred = shells.filter((el) => el.dataset['lazy'] === 'deferred');
    assert.equal(deferred.length, 98);
    for (const sh of deferred) {
      assert.match(sh.styleProps.get('--_sec-est') ?? '', /^\d+px$/);
      assert.equal(sh.getAttribute('tabindex'), '0');
    }
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'ui.theme').length, 1);
    assert.equal(findAll(root, (el) => el.dataset['settingGroup'] === 'ui.logo').length, 1);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 0);

    // Restart banner and countModifiedFields stay exact across the full snapshot.
    const restart = findAll(root, (el) => el.dataset['part'] === 'restart-banner')[0]!;
    assert.equal(restart.hidden, false);
    assert.match(restart.textContent, /plugins\.sec_84\.f_0/);
    assert.equal(settings.countModifiedFields(snap0), 2);
    const modBtn = findAll(root, (el) => el.dataset['action'] === 'toggle-modified')[0]!;
    assert.equal(modBtn.textContent, 'Modified (2)');

    // Explicit section materialization distinguishes section `models` from category `models`.
    assert.equal(mounted.materializeSection('models'), true);
    assert.equal(mounted.materializeSection('does-not-exist'), false);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'models.f_0').length, 1);
    const modelSecs = findAll(root, (el) => el.dataset['category'] === 'models')[0]!;
    assert.equal(findAll(modelSecs, (el) => el.dataset['lazy'] === 'deferred').length, 6);
    assert.equal(mounted.materializeCategory('models'), 6);
    assert.equal(findAll(modelSecs, (el) => el.dataset['lazy'] === 'deferred').length, 0);

    // Explicit field materialization mounts only the chunk containing a deep field in a large section.
    const deepRow = mounted.materializeField('plugins.sec_99.f_19');
    assert.ok(deepRow);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 1);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_0').length, 0);

    // Compact viewport mounts an even smaller initial eager row budget while keeping theme + logo.
    const mobDoc = new FakeDoc({ width: 443, withIo: false });
    const mob = mountHarness(mobDoc, snap0);
    const mobRows = findAll(mob.root, (el) => el.classList.contains('imp-wb-setting-row'));
    const deskDoc2 = new FakeDoc({ width: 1440, withIo: false });
    const desk2 = mountHarness(deskDoc2, snap0);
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

    // Selecting an unmounted deep field synchronously materializes, highlights, and focuses it.
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 0);
    const deepItem = items.find((i) => i.id === 'setting:plugins.sec_99.f_19')!;
    deepItem.onSelect?.();
    const deepRow = findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19')[0];
    assert.ok(deepRow, 'deep row materialized synchronously on select');
    assert.equal(deepRow.hasAttribute('data-imp-search-highlight'), true);
    assert.equal(deepRow.contains(doc.activeElement), true);

    // #tag filters and ?q= search across the full snapshot and mount matching rows immediately.
    const cases: ReadonlyArray<readonly [string, string]> = [
      ['#modified', 'plugins.sec_80.f_0'],
      ['#locked', 'plugins.sec_82.f_0'],
      ['#restart', 'plugins.sec_84.f_0'],
      ['#advanced', 'plugins.sec_86.f_0'],
      ['Deep Secret', 'plugins.sec_90.f_0'],
    ];
    for (const [q, expectedPath] of cases) {
      query.value = q;
      assert.equal(findAll(root, (el) => el.dataset['settingPath'] === expectedPath).length, 1, `filter ${q} mounts ${expectedPath}`);
    }

    // Broad single-letter query stays lazily bounded (< 1,800 nodes).
    query.value = 'f_';
    assert.ok(countAllNodes(root).total < 1800, 'broad query stays lazily bounded');

    // Modified toggle and section deep-link filter cleanly.
    query.value = '';
    modifiedOnly.value = true;
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_80.f_0').length, 1);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_84.f_0').length, 1);
    modifiedOnly.value = false;
    section.value = 'plugins.sec_99';
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 1);

    // Clearing all filters cleanly restores lazy mounting (< 1,800 nodes).
    section.value = '';
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_99.f_19').length, 0);
    assert.equal(findAll(root, (el) => el.dataset['settingPath'] === 'plugins.sec_80.f_0').length, 0);
    assert.ok(countAllNodes(root).total < 1800);

    ac.abort();
  });

  it('3. preserves dirty drafts, validation errors, and mounted sections across filter/refresh, saves restored drafts, and never caches secret drafts', async () => {
    const snap0 = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: false });
    const { root, ac, snap, query, patches, mounted } = mountHarness(doc, snap0);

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

  it('4. schedules IntersectionObserver mounts, drops exited targets, supports forward/backward focus materialization, and cleans up on abort', () => {
    FakeIntersectionObserver.instances = [];
    const snap0 = make99Snapshot();
    const doc = new FakeDoc({ width: 1440, withIo: true, withRaf: true });
    const { root, ac } = mountHarness(doc, snap0);

    assert.equal(FakeIntersectionObserver.instances.length, 1);
    const io = FakeIntersectionObserver.instances[0]!;
    assert.ok(io.observed.size > 0);
    assert.equal(io.opts?.rootMargin, '240px 0px');

    const sec50 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_50')[0]!;
    const sec51 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_51')[0]!;
    const sec52 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_52')[0]!;
    const rb = { top: 0, bottom: 900, width: 800, height: 900 };

    // sec50 enters then exits before rAF (fast fling) -> skipped; sec51 stays -> mounted; 0x0 rootBounds ignored.
    io.trigger([
      { target: sec50, isIntersecting: true, boundingClientRect: { top: 100, bottom: 500, width: 800, height: 400 }, rootBounds: rb },
      { target: sec51, isIntersecting: true, boundingClientRect: { top: 520, bottom: 920, width: 800, height: 400 }, rootBounds: rb },
      { target: sec52, isIntersecting: true, boundingClientRect: { top: 0, bottom: 0, width: 0, height: 0 }, rootBounds: { top: 0, bottom: 0, width: 0, height: 0 } },
    ]);
    io.trigger([
      { target: sec50, isIntersecting: false, boundingClientRect: { top: -800, bottom: -400, width: 800, height: 400 }, rootBounds: rb },
    ]);
    assert.equal(doc.rafQueue.size, 1);
    doc.flushRaf();
    assert.equal(sec50.dataset['lazy'], 'deferred');
    assert.equal(sec51.dataset['lazy'], 'mounted');
    assert.equal(sec52.dataset['lazy'], 'deferred');
    assert.equal(io.observed.has(sec51), false);

    // Forward focus into sec52 lands on its first focusable key button.
    const sec51Key = findAll(sec51, (el) => el.classList.contains('imp-wb-setting-key'))[0]!;
    sec51Key.focus();
    sec52.focus();
    assert.equal(sec52.dataset['lazy'], 'mounted');
    assert.equal(sec52.hasAttribute('tabindex'), false);
    const sec52Keys = findAll(sec52, (el) => el.classList.contains('imp-wb-setting-key'));
    assert.equal(doc.activeElement, sec52Keys[0]);

    // Backward focus (from sec52 into sec50) lands on sec50's last focusable element.
    sec50.focus();
    assert.equal(sec50.dataset['lazy'], 'mounted');
    const sec50Focusables = findAll(sec50, (el) => el.tagName === 'BUTTON');
    assert.equal(doc.activeElement, sec50Focusables[sec50Focusables.length - 1]);

    // Delegated pointerdown on a deferred shell's child <h3> materializes the section synchronously.
    const sec53 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_53')[0]!;
    const sec53Title = findAll(sec53, (el) => el.tagName === 'H3')[0]!;
    sec53Title.dispatchEvent({ type: 'pointerdown', bubbles: true });
    assert.equal(sec53.dataset['lazy'], 'mounted');

    // Abort disconnects IntersectionObserver and cancels pending rAF callbacks.
    const sec60 = findAll(root, (el) => el.dataset['sectionId'] === 'plugins.sec_60')[0]!;
    io.trigger([
      { target: sec60, isIntersecting: true, boundingClientRect: { top: 100, bottom: 500, width: 800, height: 400 }, rootBounds: rb },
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
});
