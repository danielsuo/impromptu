// Pure-Node contract, hysteresis, RTL, pointer/control filtering, reduced-motion,
// and <imp-scroll>.rowSwipe lifecycle tests for shared lazy @imp/components/swipe_helpers.
import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const COMP_DIR = join(UI_DIR, 'components');
const COMP_DIST = join(COMP_DIR, 'dist');
const CORE_DIST = join(UI_DIR, 'core', 'dist');

interface ListenerEntry {
  readonly fn: (ev: unknown) => void;
  readonly capture: boolean;
  readonly once: boolean;
}

class FakeEvent {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  target: unknown = null;
  currentTarget: unknown = null;
  defaultPrevented = false;
  propagationStopped = false;
  immediateStopped = false;
  constructor(type: string, init: { bubbles?: boolean; cancelable?: boolean } = {}) {
    this.type = type;
    this.bubbles = Boolean(init.bubbles);
    this.cancelable = Boolean(init.cancelable);
  }
  preventDefault(): void { if (this.cancelable) this.defaultPrevented = true; }
  stopPropagation(): void { this.propagationStopped = true; }
  stopImmediatePropagation(): void { this.propagationStopped = true; this.immediateStopped = true; }
}

class FakePointerEvent extends FakeEvent {
  readonly pointerId: number;
  readonly pointerType: string;
  readonly clientX: number;
  readonly clientY: number;
  readonly isPrimary: boolean;
  readonly button: number;
  readonly timeStamp: number;
  constructor(type: string, init: {
    pointerId?: number;
    pointerType?: string;
    clientX?: number;
    clientY?: number;
    isPrimary?: boolean;
    button?: number;
    timeStamp?: number;
  } = {}) {
    super(type, { bubbles: true, cancelable: true });
    this.pointerId = init.pointerId ?? 1;
    this.pointerType = init.pointerType ?? 'touch';
    this.clientX = init.clientX ?? 0;
    this.clientY = init.clientY ?? 0;
    this.isPrimary = init.isPrimary ?? true;
    this.button = init.button ?? 0;
    this.timeStamp = init.timeStamp ?? Date.now();
  }
}

class FakeKeyboardEvent extends FakeEvent {
  readonly key: string;
  readonly keyCode: number;
  readonly isComposing: boolean;
  readonly ctrlKey: boolean;
  readonly metaKey: boolean;
  readonly altKey: boolean;
  readonly shiftKey: boolean;
  constructor(type: string, init: {
    key: string;
    keyCode?: number;
    isComposing?: boolean;
    ctrlKey?: boolean;
    metaKey?: boolean;
    altKey?: boolean;
    shiftKey?: boolean;
  }) {
    super(type, { bubbles: true, cancelable: true });
    this.key = init.key;
    this.keyCode = init.keyCode ?? 0;
    this.isComposing = Boolean(init.isComposing);
    this.ctrlKey = Boolean(init.ctrlKey);
    this.metaKey = Boolean(init.metaKey);
    this.altKey = Boolean(init.altKey);
    this.shiftKey = Boolean(init.shiftKey);
  }
}

class FakeTarget {
  readonly _ls = new Map<string, Set<ListenerEntry>>();
  addEventListener(type: string, fn: (ev: unknown) => void, opts?: AddEventListenerOptions | boolean): void {
    const o = typeof opts === 'object' && opts !== null ? opts : undefined;
    if (o?.signal?.aborted) return;
    const capture = typeof opts === 'boolean' ? opts : Boolean(o?.capture);
    const entry: ListenerEntry = { fn, capture, once: Boolean(o?.once) };
    let set = this._ls.get(type);
    if (!set) { set = new Set(); this._ls.set(type, set); }
    set.add(entry);
    o?.signal?.addEventListener('abort', () => { set?.delete(entry); }, { once: true });
  }
  removeEventListener(type: string, fn: (ev: unknown) => void, opts?: EventListenerOptions | boolean): void {
    const capture = typeof opts === 'boolean' ? opts : Boolean(opts?.capture);
    const set = this._ls.get(type);
    if (!set) return;
    for (const e of [...set]) if (e.fn === fn && e.capture === capture) set.delete(e);
  }
  _emitLocal(ev: FakeEvent, capture: boolean): void {
    const set = this._ls.get(ev.type);
    if (!set) return;
    if (ev instanceof FakeEvent) ev.currentTarget = this;
    for (const e of [...set]) {
      if (e.capture !== capture) continue;
      if (e.once) set.delete(e);
      e.fn(ev);
      if (ev.immediateStopped) return;
    }
  }
  dispatchEvent(ev: FakeEvent): boolean {
    if (ev instanceof FakeEvent && !ev.target) ev.target = this;
    this._emitLocal(ev, true);
    if (!ev.immediateStopped) this._emitLocal(ev, false);
    return !ev.defaultPrevented;
  }
}

class FakeStyle {
  private readonly _p = new Map<string, string>();
  transform = '';
  touchAction = '';
  overscrollBehavior = '';
  willChange = '';
  pointerEvents = '';
  overflowX = '';
  overflowY = '';
  direction = '';
  getPropertyValue(k: string): string { return this._p.get(k) ?? ''; }
  setProperty(k: string, v: string): void { this._p.set(k, v); }
  removeProperty(k: string): void { this._p.delete(k); }
}

function camelToDataAttr(prop: string): string {
  return 'data-' + prop.replace(/[A-Z]/g, (c) => `-${c.toLowerCase()}`);
}

function dataAttrToCamel(attr: string): string {
  return attr.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
}

function matchesSingleSelector(el: FakeEl, raw: string): boolean {
  const s = raw.trim();
  if (!s) return false;
  let rest = s;
  const notRe = /:not\(([^)]+)\)/g;
  const nots: string[] = [];
  rest = rest.replace(notRe, (_, inner: string) => { nots.push(inner); return ''; });
  for (const n of nots) if (matchesSingleSelector(el, n)) return false;

  const attrRe = /\[([^\]=]+)(?:=(?:"([^"]*)"|'([^']*)'|([^\]]*)))?\]/g;
  const attrs: Array<[string, string | null]> = [];
  rest = rest.replace(attrRe, (_, name: string, dq?: string, sq?: string, bare?: string) => {
    const val = dq ?? sq ?? bare ?? null;
    attrs.push([name.trim(), val]);
    return '';
  });
  for (const [k, v] of attrs) {
    const cur = el.getAttribute(k);
    if (cur === null) return false;
    if (v !== null && cur !== v) return false;
  }

  const classes: string[] = [];
  rest = rest.replace(/\.([a-zA-Z0-9_-]+)/g, (_, cls: string) => { classes.push(cls); return ''; });
  for (const cls of classes) if (!el.classList.contains(cls)) return false;

  rest = rest.trim();
  if (rest && rest !== '*' && el.tagName.toLowerCase() !== rest.toLowerCase()) return false;
  return true;
}

function matchesSelectorList(el: FakeEl, selector: string): boolean {
  return selector.split(',').some((part) => {
    const tokens = part.trim().split(/\s+/);
    if (!tokens.length) return false;
    if (!matchesSingleSelector(el, tokens[tokens.length - 1]!)) return false;
    let cur = el.parentElement;
    for (let i = tokens.length - 2; i >= 0; i--) {
      while (cur && !matchesSingleSelector(cur, tokens[i]!)) cur = cur.parentElement;
      if (!cur) return false;
      cur = cur.parentElement;
    }
    return true;
  });
}

class FakeEl extends FakeTarget {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly style = new FakeStyle();
  readonly _attrs = new Map<string, string>();
  readonly children: FakeEl[] = [];
  parentElement: FakeEl | null = null;
  hidden = false;
  inert = false;
  scrollWidth = 0;
  clientWidth = 375;
  scrollHeight = 0;
  clientHeight = 64;
  scrollTop = 0;
  scrollLeft = 0;
  private _text = '';
  private readonly _captured = new Set<number>();

  readonly classList = {
    contains: (c: string): boolean => (this.getAttribute('class') ?? '').split(/\s+/).includes(c),
    add: (...cs: string[]): void => {
      const cur = new Set((this.getAttribute('class') ?? '').split(/\s+/).filter(Boolean));
      for (const c of cs) cur.add(c);
      this.setAttribute('class', [...cur].join(' '));
    },
  };

  readonly dataset: Record<string, string | undefined>;

  constructor(doc?: FakeDoc, tag = 'div') {
    super();
    this.ownerDocument = doc ?? ((globalThis as unknown as { document: FakeDoc }).document);
    this.tagName = tag.toUpperCase();
    this.dataset = new Proxy<Record<string, string | undefined>>({}, {
      get: (_t, p) => (typeof p === 'string' ? this.getAttribute(camelToDataAttr(p)) ?? undefined : undefined),
      set: (_t, p, v) => {
        if (typeof p === 'string') {
          if (v === undefined) this.removeAttribute(camelToDataAttr(p));
          else this.setAttribute(camelToDataAttr(p), String(v));
        }
        return true;
      },
      deleteProperty: (_t, p) => {
        if (typeof p === 'string') this.removeAttribute(camelToDataAttr(p));
        return true;
      },
      ownKeys: () => [...this._attrs.keys()].filter((k) => k.startsWith('data-')).map(dataAttrToCamel),
      getOwnPropertyDescriptor: (_t, p) => (typeof p === 'string' && this.hasAttribute(camelToDataAttr(p))
        ? { configurable: true, enumerable: true, value: this.getAttribute(camelToDataAttr(p)) ?? '' }
        : undefined),
    });
  }

  get parentNode(): FakeEl | null { return this.parentElement; }
  get firstChild(): FakeEl | null { return this.children[0] ?? null; }
  get isConnected(): boolean {
    let cur: FakeEl | null = this;
    while (cur) { if (cur === this.ownerDocument.documentElement) return true; cur = cur.parentElement; }
    return false;
  }
  get className(): string { return this.getAttribute('class') ?? ''; }
  set className(v: string) { this.setAttribute('class', v); }
  get textContent(): string { return this._text; }
  set textContent(v: string) { this._text = v; }
  get isContentEditable(): boolean {
    const ce = this.getAttribute('contenteditable');
    return ce !== null && ce !== 'false';
  }
  getAttribute(k: string): string | null { return this._attrs.get(k) ?? null; }
  setAttribute(k: string, v: string): void {
    this._attrs.set(k, String(v));
    if (k === 'inert') this.inert = true;
    if (k === 'hidden') this.hidden = true;
  }
  removeAttribute(k: string): void {
    this._attrs.delete(k);
    if (k === 'inert') this.inert = false;
    if (k === 'hidden') this.hidden = false;
  }
  hasAttribute(k: string): boolean { return this._attrs.has(k); }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force === undefined ? !this.hasAttribute(k) : Boolean(force);
    if (next) this.setAttribute(k, ''); else this.removeAttribute(k);
    return next;
  }
  appendChild(child: FakeEl): FakeEl {
    if (child.parentElement) child.remove();
    child.parentElement = this;
    this.children.push(child);
    return child;
  }
  append(...nodes: FakeEl[]): void { for (const n of nodes) this.appendChild(n); }
  insertBefore(child: FakeEl, ref: FakeEl | null): FakeEl {
    if (child.parentElement) child.remove();
    child.parentElement = this;
    const idx = ref ? this.children.indexOf(ref) : -1;
    if (idx < 0) this.children.push(child); else this.children.splice(idx, 0, child);
    return child;
  }
  replaceChildren(...nodes: FakeEl[]): void {
    for (const c of [...this.children]) c.parentElement = null;
    this.children.length = 0;
    for (const n of nodes) this.appendChild(n);
  }
  remove(): void {
    if (!this.parentElement) return;
    const idx = this.parentElement.children.indexOf(this);
    if (idx >= 0) this.parentElement.children.splice(idx, 1);
    this.parentElement = null;
  }
  contains(node: unknown): boolean {
    let cur = node as FakeEl | null;
    while (cur) { if (cur === this) return true; cur = cur.parentElement; }
    return false;
  }
  matches(sel: string): boolean { return matchesSelectorList(this, sel); }
  closest(sel: string): FakeEl | null {
    for (let cur: FakeEl | null = this; cur; cur = cur.parentElement) if (cur.matches(sel)) return cur;
    return null;
  }
  querySelector(sel: string): FakeEl | null {
    for (const c of this.children) {
      if (c.matches(sel)) return c;
      const hit = c.querySelector(sel);
      if (hit) return hit;
    }
    return null;
  }
  querySelectorAll(sel: string): FakeEl[] {
    const out: FakeEl[] = [];
    const visit = (n: FakeEl): void => {
      for (const c of n.children) { if (c.matches(sel)) out.push(c); visit(c); }
    };
    visit(this);
    return out;
  }
  getBoundingClientRect(): { left: number; top: number; right: number; bottom: number; width: number; height: number } {
    return { left: 0, top: 0, right: this.clientWidth, bottom: this.clientHeight, width: this.clientWidth, height: this.clientHeight };
  }
  focus(): void { /* no-op in pure-Node DOM stub */ }
  blur(): void { /* no-op in pure-Node DOM stub */ }
  setPointerCapture(id: number): void { this._captured.add(id); }
  hasPointerCapture(id: number): boolean { return this._captured.has(id); }
  releasePointerCapture(id: number): void { this._captured.delete(id); }

  override dispatchEvent(ev: FakeEvent): boolean {
    if (ev instanceof FakeEvent && !ev.target) ev.target = this;
    const chain: FakeTarget[] = [];
    for (let cur: FakeEl | null = this; cur; cur = cur.parentElement) chain.push(cur);
    chain.push(this.ownerDocument, this.ownerDocument.defaultView);
    for (let i = chain.length - 1; i >= 0; i--) {
      chain[i]!._emitLocal(ev, true);
      if (ev.propagationStopped) return !ev.defaultPrevented;
    }
    for (let i = 0; i < chain.length; i++) {
      chain[i]!._emitLocal(ev, false);
      if (ev.propagationStopped || (!ev.bubbles && i === 0)) return !ev.defaultPrevented;
    }
    return !ev.defaultPrevented;
  }
}

class FakeStyleSheet {
  cssText = '';
  replaceSync(text: string): void { this.cssText = text; }
}

class FakeVisualViewport extends FakeTarget {
  width = 375;
  height = 812;
  offsetTop = 0;
  offsetLeft = 0;
}

class FakeWin extends FakeTarget {
  innerWidth = 375;
  innerHeight = 812;
  visualViewport: FakeVisualViewport | null = new FakeVisualViewport();
  reducedMotion = false;
  coarsePointer = true;
  selectionText = '';
  selectionNode: FakeEl | null = null;
  readonly CSSStyleSheet = FakeStyleSheet;

  matchMedia(query: string): { matches: boolean } {
    if (query.includes('prefers-reduced-motion: reduce')) return { matches: this.reducedMotion };
    if (query.includes('pointer: coarse')) return { matches: this.coarsePointer };
    return { matches: false };
  }
  getComputedStyle(el: FakeEl): FakeStyle { return el.style; }
  getSelection(): { isCollapsed: boolean; anchorNode: FakeEl | null; focusNode: FakeEl | null; toString: () => string } {
    const t = this.selectionText;
    return {
      isCollapsed: t.length === 0,
      anchorNode: this.selectionNode,
      focusNode: this.selectionNode,
      toString: () => t,
    };
  }
}

class FakeDoc extends FakeTarget {
  readonly defaultView = new FakeWin();
  readonly documentElement: FakeEl;
  readonly body: FakeEl;
  hidden = false;
  activeElement: FakeEl | null = null;
  adoptedStyleSheets: FakeStyleSheet[] = [];
  constructor() {
    super();
    this.documentElement = new FakeEl(this, 'html');
    this.body = new FakeEl(this, 'body');
    this.documentElement.appendChild(this.body);
  }
  createElement(tag: string): FakeEl { return new FakeEl(this, tag); }
  createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(this, tag); }
  querySelector(sel: string): FakeEl | null { return this.documentElement.querySelector(sel); }
  querySelectorAll(sel: string): FakeEl[] { return this.documentElement.querySelectorAll(sel); }
}

interface SwipeMod {
  readonly DEFAULT_SWIPE_SHORT_PX: number;
  readonly DEFAULT_SWIPE_HYSTERESIS_PX: number;
  readonly DEFAULT_SWIPE_CLICK_SUPPRESS_MS: number;
  readonly SWIPE_RAIL_PART: string;
  readonly SWIPE_LABEL_PART: string;
  readonly SWIPE_ICON_PART: string;
  computeSwipeLongThreshold(rowWidth?: number, shortPx?: number, hysteresisPx?: number): number;
  resolveSwipeTier(inlineDx: number, opts?: Record<string, unknown>): 'none' | 'short' | 'long';
  attachRowSwipe(container: HTMLElement, opts: Record<string, unknown>): { cancel(): void; dispose(): void };
}

function dragGesture(
  target: FakeEl,
  points: ReadonlyArray<readonly [number, number]>,
  opts: {
    pointerType?: string;
    pointerId?: number;
    end?: 'up' | 'cancel' | 'none';
    onBeforeEnd?: () => void;
    onAfterPoint?: (idx: number) => void;
  } = {},
): void {
  const win = target.ownerDocument.defaultView;
  const pointerType = opts.pointerType ?? 'touch';
  const pointerId = opts.pointerId ?? 1;
  let ts = 1000;
  const [x0, y0] = points[0]!;
  target.dispatchEvent(new FakePointerEvent('pointerdown', { pointerId, pointerType, clientX: x0, clientY: y0, timeStamp: ts }));
  for (let i = 1; i < points.length; i++) {
    ts += 16;
    const [x, y] = points[i]!;
    win.dispatchEvent(new FakePointerEvent('pointermove', { pointerId, pointerType, clientX: x, clientY: y, timeStamp: ts }));
    opts.onAfterPoint?.(i);
  }
  opts.onBeforeEnd?.();
  const [xe, ye] = points[points.length - 1]!;
  if (opts.end === 'cancel') {
    win.dispatchEvent(new FakePointerEvent('pointercancel', { pointerId, pointerType, clientX: xe, clientY: ye, timeStamp: ts + 16 }));
  } else if (opts.end !== 'none') {
    win.dispatchEvent(new FakePointerEvent('pointerup', { pointerId, pointerType, clientX: xe, clientY: ye, timeStamp: ts + 16 }));
  }
}

describe('shared lazy @imp/components/swipe_helpers & <imp-scroll>.rowSwipe', () => {
  let hook: ReturnType<typeof registerHooks> | null = null;
  let swipeMod: SwipeMod;
  let focusMod: { pushFocusScope: (el: HTMLElement, opts: Record<string, unknown>) => void };
  let origGlobals: Record<string, PropertyDescriptor | undefined> = {};
  let vibrations: Array<number | number[]> = [];

  before(async () => {
    const g = globalThis as Record<string, unknown>;
    for (const k of ['HTMLElement', 'Element', 'Node', 'CSSStyleSheet', 'window', 'document', 'navigator']) {
      origGlobals[k] = Object.getOwnPropertyDescriptor(globalThis, k);
    }
    g['HTMLElement'] = FakeEl;
    g['Element'] = FakeEl;
    g['Node'] = FakeEl;
    g['CSSStyleSheet'] = FakeStyleSheet;

    hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        return nextResolve(specifier, context);
      },
    });

    swipeMod = (await import(pathToFileURL(join(COMP_DIST, 'swipe_helpers.js')).href)) as SwipeMod;
    focusMod = (await import(pathToFileURL(join(CORE_DIST, 'focus.js')).href)) as typeof focusMod;
  });

  after(() => {
    hook?.deregister();
    for (const [k, desc] of Object.entries(origGlobals)) {
      if (desc) Object.defineProperty(globalThis, k, desc);
      else delete (globalThis as Record<string, unknown>)[k];
    }
  });

  function installDocEnv(doc: FakeDoc): void {
    const g = globalThis as Record<string, unknown>;
    vibrations = [];
    g['document'] = doc;
    g['window'] = doc.defaultView;
    Object.defineProperty(g, 'navigator', {
      configurable: true,
      value: { vibrate: (pat: number | number[]) => { vibrations.push(pat); return true; } },
    });
  }

  it('EC1: resolveSwipeTier handles 4-slot thresholds, hysteresis, missing/short-only/long-only slots & non-finite guards', () => {
    assert.equal(swipeMod.DEFAULT_SWIPE_SHORT_PX, 80);
    assert.equal(swipeMod.DEFAULT_SWIPE_HYSTERESIS_PX, 14);
    assert.equal(swipeMod.computeSwipeLongThreshold(375, 80, 14), 176);
    assert.equal(swipeMod.computeSwipeLongThreshold(443, 80, 14), 199);
    assert.equal(swipeMod.computeSwipeLongThreshold(640, 80, 14), 240);
    assert.ok(swipeMod.computeSwipeLongThreshold(375, 220, 16) > 220 + 16);

    // Non-finite and non-positive fail closed.
    for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY, 0]) {
      assert.equal(swipeMod.resolveSwipeTier(bad), 'none');
    }
    assert.equal(swipeMod.resolveSwipeTier(120, { shortThresholdPx: 0 }), 'none');
    assert.equal(swipeMod.resolveSwipeTier(120, { shortThresholdPx: -10 }), 'none');
    assert.equal(swipeMod.resolveSwipeTier(200, { longThresholdPx: 0 }), 'none');
    assert.equal(swipeMod.resolveSwipeTier(120, { hysteresisPx: -1 }), 'none');

    // Advancing & retreating with hysteresis.
    const opts = { rowWidth: 375, hasShort: true, hasLong: true };
    assert.equal(swipeMod.resolveSwipeTier(79.9, opts), 'none');
    assert.equal(swipeMod.resolveSwipeTier(80, opts), 'short');
    assert.equal(swipeMod.resolveSwipeTier(66, { ...opts, currentTier: 'short' }), 'short');
    assert.equal(swipeMod.resolveSwipeTier(65.9, { ...opts, currentTier: 'short' }), 'none');
    assert.equal(swipeMod.resolveSwipeTier(175.9, { ...opts, currentTier: 'short' }), 'short');
    assert.equal(swipeMod.resolveSwipeTier(176, { ...opts, currentTier: 'short' }), 'long');
    assert.equal(swipeMod.resolveSwipeTier(162, { ...opts, currentTier: 'long' }), 'long');
    assert.equal(swipeMod.resolveSwipeTier(161.9, { ...opts, currentTier: 'long' }), 'short');
    assert.equal(swipeMod.resolveSwipeTier(65, { ...opts, currentTier: 'long' }), 'none');

    // Short-only never flips to long; long-only skips short; unconfigured side returns none.
    assert.equal(swipeMod.resolveSwipeTier(260, { rowWidth: 375, hasShort: true, hasLong: false }), 'short');
    assert.equal(swipeMod.resolveSwipeTier(90, { rowWidth: 375, hasShort: false, hasLong: true }), 'none');
    assert.equal(swipeMod.resolveSwipeTier(176, { rowWidth: 375, hasShort: false, hasLong: true }), 'long');
    assert.equal(swipeMod.resolveSwipeTier(161, { rowWidth: 375, hasShort: false, hasLong: true, currentTier: 'long' }), 'none');
    assert.equal(swipeMod.resolveSwipeTier(200, { hasShort: false, hasLong: false }), 'none');

    const startOnly = { start: { short: { id: 'ok', label: 'Accept' } } };
    assert.equal(swipeMod.resolveSwipeTier(90, { config: startOnly }), 'short');
    assert.equal(swipeMod.resolveSwipeTier(-90, { config: startOnly }), 'none');
  });

  it('EC1 + EC3: 4-slot drag transitions, double threshold haptic, RTL negative translate3d & one_way confirm haptic gate', () => {
    const doc = new FakeDoc();
    installDocEnv(doc);
    const list = doc.createElement('div');
    const row = doc.createElement('div');
    row.className = 'swipe-row';
    const surf = doc.createElement('div');
    surf.className = 'swipe-surface';
    row.appendChild(surf);
    list.appendChild(row);
    doc.body.appendChild(list);

    const commits: Array<{ side: string; tier: string; id: string }> = [];
    const h = swipeMod.attachRowSwipe(list as unknown as HTMLElement, {
      rowSelector: '.swipe-row',
      surfaceSelector: '.swipe-surface',
      resolveRow: () => ({
        start: {
          short: { id: 'accept', label: 'Accept', armedLabel: 'Release to accept', icon: 'check', tone: 'ok', door: 'two_way' },
          long: { id: 'clear', label: 'Clear wait', armedLabel: 'Release to clear', icon: 'x', tone: 'accent', door: 'two_way' },
        },
        end: {
          short: { id: 'snooze', label: 'Snooze', tone: 'warn', door: 'two_way' },
          long: { id: 'deny', label: 'Deny', tone: 'danger', door: 'one_way' },
        },
      }),
      onCommit: (d: { side: string; tier: string; action: { id: string } }) => {
        // Surface must already be cleanly reset BEFORE onCommit runs (safe for <imp-confirm-gate>).
        assert.equal(surf.style.transform, '');
        assert.equal(row.dataset['swiping'], undefined);
        commits.push({ side: d.side, tier: d.tier, id: d.action.id });
      },
    });

    // LTR: sub-threshold returns 0 commits.
    dragGesture(surf, [[40, 20], [55, 20], [95, 20]]);
    assert.equal(commits.length, 0);
    assert.equal(vibrations.length, 0);

    // LTR: cross short (80px after lock at 55px -> x=135) then long (176px -> x=235).
    const snaps: Array<{ tier?: string; label: string; tf: string }> = [];
    dragGesture(surf, [[40, 20], [55, 20], [140, 20], [240, 20]], {
      onAfterPoint: (i) => {
        if (i >= 2) {
          const lbl = row.querySelector('[data-part="swipe-label"]')?.textContent ?? '';
          snaps.push({ tier: row.dataset['swipeTier'], label: lbl, tf: surf.style.transform });
        }
      },
    });
    assert.equal(snaps[0]?.tier, 'short');
    assert.equal(snaps[0]?.label, 'Release to accept');
    assert.match(snaps[0]!.tf, /^translate3d\(\d+px, 0, 0\)$/);
    assert.equal(snaps[1]?.tier, 'long');
    assert.equal(snaps[1]?.label, 'Release to clear');
    assert.deepEqual(commits, [{ side: 'start', tier: 'long', id: 'clear' }]);
    // Two threshold ticks (short + long) + one confirm tick (two_way).
    assert.equal(vibrations.length, 3);
    assert.equal(vibrations[0], 10);
    assert.equal(vibrations[1], 10);
    assert.deepEqual(vibrations[2], [8, 24, 12]);

    // LTR end-long (one_way): snaps back cleanly and SKIPS confirm haptic tick!
    vibrations = [];
    dragGesture(surf, [[320, 20], [305, 20], [210, 20], [100, 20]]);
    assert.deepEqual(commits[1], { side: 'end', tier: 'long', id: 'deny' });
    assert.equal(vibrations.length, 2);
    assert.equal(vibrations[0], 10);
    assert.equal(vibrations[1], 10);

    // RTL: dragging physically LEFT arms `start`, reveals inline-start rail, and uses NEGATIVE translate3d!
    doc.documentElement.setAttribute('dir', 'rtl');
    row.style.direction = 'rtl';
    list.style.direction = 'rtl';
    let rtlTf = '';
    let rtlSide: string | undefined;
    dragGesture(surf, [[320, 20], [305, 20], [215, 20]], {
      onAfterPoint: (i) => {
        if (i === 2) { rtlTf = surf.style.transform; rtlSide = row.dataset['swipeSide']; }
      },
    });
    assert.equal(rtlSide, 'start');
    assert.match(rtlTf, /^translate3d\(-\d+px, 0, 0\)$/, `RTL start drag must translate negatively, got ${rtlTf}`);
    assert.deepEqual(commits[2], { side: 'start', tier: 'short', id: 'accept' });

    h.dispose();
  });

  it('EC2: allows configured primary <button> surface, blocks nested controls/mouse/edge/overlay/selection, and suppresses trailing click once', () => {
    const doc = new FakeDoc();
    installDocEnv(doc);
    const list = doc.createElement('div');
    const row = doc.createElement('div');
    row.className = 'card-wrap';
    const card = doc.createElement('imp-decision-card');
    card.className = 'card-surf';
    const mainBtn = doc.createElement('button');
    mainBtn.className = 'imp-decision-card-main';
    const titleSpan = doc.createElement('span');
    mainBtn.appendChild(titleSpan);
    const link = doc.createElement('a');
    link.setAttribute('href', '/detail');
    mainBtn.appendChild(link);
    const actBtn = doc.createElement('button');
    actBtn.className = 'act-btn';
    const impBtn = doc.createElement('imp-button');
    const input = doc.createElement('input');
    const editable = doc.createElement('div');
    editable.setAttribute('contenteditable', 'true');
    const hScroll = doc.createElement('div');
    hScroll.style.overflowX = 'auto';
    hScroll.scrollWidth = 600;
    hScroll.clientWidth = 200;
    const hChild = doc.createElement('span');
    hScroll.appendChild(hChild);
    card.append(mainBtn, actBtn, impBtn, input, editable, hScroll);
    row.appendChild(card);
    list.appendChild(row);
    doc.body.appendChild(list);

    const commits: string[] = [];
    let clicks = 0;
    mainBtn.addEventListener('click', () => { clicks++; });

    const h = swipeMod.attachRowSwipe(list as unknown as HTMLElement, {
      rowSelector: '.card-wrap',
      surfaceSelector: '.card-surf',
      allowSurfaceSelector: 'button.imp-decision-card-main',
      resolveRow: () => ({ start: { short: { id: 'ok', label: 'Accept' } } }),
      onCommit: (d: { action: { id: string } }) => { commits.push(d.action.id); },
    });

    // Blocked targets: mouse, nested buttons, link, input, contenteditable, horizontal scroller, OS edge guard (touch + pen), text selection, overlay, inactive pane.
    dragGesture(titleSpan, [[40, 20], [55, 20], [160, 20]], { pointerType: 'mouse' });
    dragGesture(actBtn, [[40, 20], [55, 20], [160, 20]]);
    dragGesture(impBtn, [[40, 20], [55, 20], [160, 20]]);
    dragGesture(link, [[40, 20], [55, 20], [160, 20]]);
    dragGesture(input, [[40, 20], [55, 20], [160, 20]]);
    dragGesture(editable, [[40, 20], [55, 20], [160, 20]]);
    dragGesture(hChild, [[40, 20], [55, 20], [160, 20]]);
    dragGesture(titleSpan, [[8, 20], [24, 20], [140, 20]], { pointerType: 'touch' });
    dragGesture(titleSpan, [[8, 20], [24, 20], [140, 20]], { pointerType: 'pen' });
    doc.defaultView.selectionText = 'selected text';
    doc.defaultView.selectionNode = titleSpan;
    dragGesture(titleSpan, [[40, 20], [55, 20], [160, 20]]);
    doc.defaultView.selectionText = '';
    doc.defaultView.selectionNode = null;

    const modal = doc.createElement('div');
    doc.body.appendChild(modal);
    const modalAc = new AbortController();
    focusMod.pushFocusScope(modal as unknown as HTMLElement, { layer: 'modal', trap: true, modal: true, signal: modalAc.signal });
    dragGesture(titleSpan, [[40, 20], [55, 20], [160, 20]]);
    modalAc.abort();
    modal.remove();

    list.setAttribute('data-pane-inactive', 'true');
    dragGesture(titleSpan, [[40, 20], [55, 20], [160, 20]]);
    list.removeAttribute('data-pane-inactive');

    assert.equal(commits.length, 0, 'all blocked starts must yield 0 commits');

    // Allowed primary <button> surface with touch and pen.
    dragGesture(titleSpan, [[40, 20], [55, 20], [160, 20]], { pointerType: 'pen' });
    assert.deepEqual(commits, ['ok']);

    // Trailing synthetic click right after swipe is suppressed once.
    mainBtn.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    assert.equal(clicks, 0, 'trailing synthetic click after locked swipe must be suppressed');

    // Fresh tap (pointerdown + pointerup) opens normally and leaves 0 dangling Escape listeners.
    titleSpan.dispatchEvent(new FakePointerEvent('pointerdown', { clientX: 60, clientY: 20 }));
    doc.defaultView.dispatchEvent(new FakePointerEvent('pointerup', { clientX: 60, clientY: 20 }));
    const tapEsc = new FakeKeyboardEvent('keydown', { key: 'Escape' });
    doc.dispatchEvent(tapEsc);
    assert.equal(tapEsc.defaultPrevented, false, 'plain tap must not arm Escape drag-cancel listener');
    mainBtn.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    assert.equal(clicks, 1, 'plain tap must still click normally');

    // Fresh pointerdown immediately clears active suppression even without synthetic click.
    dragGesture(titleSpan, [[40, 20], [55, 20], [160, 20]]);
    titleSpan.dispatchEvent(new FakePointerEvent('pointerdown', { clientX: 60, clientY: 20 }));
    mainBtn.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true }));
    assert.equal(clicks, 2);

    h.dispose();
  });

  it('EC4: Escape, scroll, pointercancel, visibilitychange, row detachment, signal abort & reduced-motion all reset cleanly', () => {
    const doc = new FakeDoc();
    installDocEnv(doc);
    const list = doc.createElement('div');
    const row = doc.createElement('div');
    row.className = 'swipe-row';
    const surf = doc.createElement('div');
    surf.className = 'swipe-surface';
    row.appendChild(surf);
    list.appendChild(row);
    doc.body.appendChild(list);

    const commits: string[] = [];
    const ac = new AbortController();
    swipeMod.attachRowSwipe(list as unknown as HTMLElement, {
      rowSelector: '.swipe-row',
      surfaceSelector: '.swipe-surface',
      signal: ac.signal,
      resolveRow: () => ({ start: { short: { id: 'ok', label: 'Accept' } } }),
      onCommit: (d: { action: { id: string } }) => { commits.push(d.action.id); },
    });

    // Escape mid-drag.
    dragGesture(surf, [[40, 20], [55, 20], [150, 20]], {
      onBeforeEnd: () => {
        const esc = new FakeKeyboardEvent('keydown', { key: 'Escape' });
        doc.dispatchEvent(esc);
        assert.equal(esc.defaultPrevented, true);
        assert.equal(surf.style.transform, '');
        assert.equal(row.dataset['swiping'], undefined);
      },
    });
    // Container scroll mid-drag.
    dragGesture(surf, [[40, 20], [55, 20], [150, 20]], {
      onBeforeEnd: () => {
        list.dispatchEvent(new FakeEvent('scroll'));
        assert.equal(surf.style.transform, '');
        assert.equal(row.dataset['swiping'], undefined);
      },
    });
    // pointercancel mid-drag.
    dragGesture(surf, [[40, 20], [55, 20], [150, 20]], { end: 'cancel' });
    // visibilitychange hidden mid-drag.
    dragGesture(surf, [[40, 20], [55, 20], [150, 20]], {
      onBeforeEnd: () => {
        doc.hidden = true;
        doc.dispatchEvent(new FakeEvent('visibilitychange'));
        doc.hidden = false;
        assert.equal(surf.style.transform, '');
      },
    });
    // SSE mid-drag row detachment.
    dragGesture(surf, [[40, 20], [55, 20], [150, 20]], {
      onBeforeEnd: () => { row.remove(); },
    });
    assert.equal(surf.style.transform, '');
    assert.equal(row.dataset['swiping'], undefined);
    list.appendChild(row);
    assert.equal(commits.length, 0, 'all cancelled/detached drags must yield 0 commits');

    // Reduced motion: skip translate3d + haptics, set data-swipe-reduced="true" and still commit.
    doc.documentElement.setAttribute('data-motion', 'none');
    vibrations = [];
    let reducedTf = 'unset';
    let reducedAttr: string | undefined;
    dragGesture(surf, [[40, 20], [55, 20], [160, 20]], {
      onAfterPoint: (i) => {
        if (i === 2) {
          reducedTf = surf.style.transform;
          reducedAttr = row.dataset['swipeReduced'];
        }
      },
    });
    assert.equal(reducedTf, '');
    assert.equal(reducedAttr, 'true');
    assert.equal(vibrations.length, 0, 'reduced motion must suppress haptics');
    assert.deepEqual(commits, ['ok']);

    // Signal abort mid-drag resets immediately.
    doc.documentElement.removeAttribute('data-motion');
    dragGesture(surf, [[40, 20], [55, 20], [150, 20]], {
      end: 'none',
      onBeforeEnd: () => { ac.abort(); },
    });
    assert.equal(surf.style.transform, '');
    assert.equal(row.dataset['swiping'], undefined);
    assert.equal(commits.length, 1);
  });

  it('EC5: enforces zero paired CSS, zero JSON.stringify/any/@ts-*, lazy adoptedStyleSheets & EXTRA_UI_JS registration', () => {
    assert.equal(existsSync(join(COMP_DIR, 'swipe_helpers.css')), false, 'swipe_helpers must not ship a paired .css');
    const src = readFileSync(join(COMP_DIR, 'swipe_helpers.ts'), 'utf8');
    assert.equal(/JSON\.stringify/.test(src), false, 'swipe_helpers.ts must have 0 JSON.stringify');
    assert.equal(/(?::\s*any\b|<any>|\bas\s+any\b|@ts-)/.test(src), false);
    assert.equal(/!important|#[0-9a-fA-F]{3,8}\b|\b(?:rgb|rgba|hsl|hsla|oklch)\s*\(/.test(src), false);
    assert.equal(/overflow(?:-x|-inline)?\s*:\s*clip\b/.test(src), false);

    const scrollJs = readFileSync(join(COMP_DIST, 'scroll.js'), 'utf8');
    assert.equal(/from\s+['"][^'"]*swipe_helpers/.test(scrollJs), false, 'dist/scroll.js must have 0 static swipe_helpers imports');
    assert.match(scrollJs, /import\(['"]\.\/swipe_helpers\.js['"]\)/, 'dist/scroll.js must lazily import ./swipe_helpers.js');

    const assetPack = readFileSync(join(UI_DIR, 'src', 'asset_pack.rs'), 'utf8');
    assert.match(assetPack, /"ui\/components\/swipe_helpers\.js"/);

    // adoptedStyleSheets attaches once per Document.
    const doc = new FakeDoc();
    installDocEnv(doc);
    const list = doc.createElement('div');
    doc.body.appendChild(list);
    const h1 = swipeMod.attachRowSwipe(list as unknown as HTMLElement, {
      rowSelector: '.r',
      resolveRow: () => null,
      onCommit: () => undefined,
    });
    const h2 = swipeMod.attachRowSwipe(list as unknown as HTMLElement, {
      rowSelector: '.r',
      resolveRow: () => null,
      onCommit: () => undefined,
    });
    assert.equal(doc.adoptedStyleSheets.length, 1);
    assert.match(doc.adoptedStyleSheets[0]!.cssText, /@layer components/);
    assert.match(doc.adoptedStyleSheets[0]!.cssText, /@media \(forced-colors: active\)/);
    h1.dispose();
    h2.dispose();
  });

  it('EC4 + EC5: ImpScroll.rowSwipe handles rejected import() retry, disconnect/replace race, axis gating & zero unreadCount bump', async () => {
    // Verify retry after rejected import() using a separate import hook instance.
    let failFirst = true;
    const retryHook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier === './swipe_helpers.js' && context.parentURL?.includes('scroll.js?retry=1') && failFirst) {
          failFirst = false;
          throw new Error('simulated transient chunk load failure');
        }
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        return nextResolve(specifier, context);
      },
    });
    const doc = new FakeDoc();
    installDocEnv(doc);
    const moCallbacks: Array<(ms: unknown[]) => void> = [];
    const origMo = (globalThis as Record<string, unknown>)['MutationObserver'];
    (globalThis as Record<string, unknown>)['MutationObserver'] = class {
      private readonly _cb: (ms: unknown[]) => void;
      constructor(cb: (ms: unknown[]) => void) { this._cb = cb; moCallbacks.push(cb); }
      observe(): void { /* no-op */ }
      disconnect(): void { /* no-op */ }
      takeRecords(): unknown[] { return []; }
    };
    try {
      const scrollMod = (await import(pathToFileURL(join(COMP_DIST, 'scroll.js')).href + '?retry=1')) as {
        ImpScroll: new () => FakeEl & {
          axis: 'y' | 'x' | 'both';
          pin: 'none' | 'bottom';
          rowSwipe: Record<string, unknown> | null;
          unreadCount: { peek(): number };
          connectedCallback(): void;
          disconnectedCallback(): void;
          attributeChangedCallback(n: string, o: string | null, v: string | null): void;
        };
      };
      const sc = new scrollMod.ImpScroll();
      Object.defineProperty(sc, 'ownerDocument', { configurable: true, value: doc });
      sc.pin = 'bottom';
      sc.scrollHeight = 1000;
      sc.clientHeight = 200;
      sc.scrollTop = 100;
      doc.body.appendChild(sc);
      sc.connectedCallback();

      const row = doc.createElement('div');
      row.className = 'swipe-row';
      const surf = doc.createElement('div');
      surf.className = 'swipe-surface';
      row.appendChild(surf);
      sc.appendChild(row);

      const commits: string[] = [];
      const cfg = {
        rowSelector: '.swipe-row',
        surfaceSelector: '.swipe-surface',
        resolveRow: () => ({ start: { short: { id: 'retry-ok', label: 'Accept' } } }),
        onCommit: (d: { action: { id: string } }) => { commits.push(d.action.id); },
      };

      // 1) First assignment hits simulated import() rejection -> must clear cached promise and stay clean.
      sc.rowSwipe = cfg;
      await new Promise((r) => setTimeout(r, 20));
      dragGesture(surf, [[40, 20], [55, 20], [160, 20]]);
      assert.equal(commits.length, 0, 'failed import leaves 0 commits');

      // 2) Second assignment retries import() cleanly and binds!
      sc.rowSwipe = { ...cfg };
      await new Promise((r) => setTimeout(r, 20));
      dragGesture(surf, [[40, 20], [55, 20], [160, 20]]);
      assert.deepEqual(commits, ['retry-ok'], 'retry after rejected import() binds and commits');

      // 3) Rail-only MutationObserver notifications must NEVER bump unreadCount.
      const rail = row.querySelector('[data-part="swipe-rail"]')!;
      assert.ok(rail, 'swipe-rail created inside row');
      sc.scrollTop = 0;
      sc.dispatchEvent(new FakeEvent('scroll'));
      const unreadBefore = sc.unreadCount.peek();
      const cb = moCallbacks[moCallbacks.length - 1]!;
      cb([{ type: 'childList', target: row, addedNodes: [rail], removedNodes: [] }]);
      cb([{ type: 'characterData', target: rail.querySelector('[data-part="swipe-label"]')!, addedNodes: [], removedNodes: [] }]);
      assert.equal(sc.unreadCount.peek(), unreadBefore, 'swipe-rail mutations must not bump ImpScroll.unreadCount');

      // 4) axis !== 'y' unbinds; switching back to 'y' rebinds.
      sc.setAttribute('axis', 'x');
      sc.attributeChangedCallback('axis', 'y', 'x');
      dragGesture(surf, [[40, 20], [55, 20], [160, 20]]);
      assert.equal(commits.length, 1, 'axis=x must disable rowSwipe');
      sc.setAttribute('axis', 'y');
      sc.attributeChangedCallback('axis', 'x', 'y');
      await new Promise((r) => setTimeout(r, 20));
      dragGesture(surf, [[40, 20], [55, 20], [160, 20]]);
      assert.equal(commits.length, 2, 'switching axis back to y rebinds rowSwipe');

      // 5) Set -> disconnect race before microtask resolves must attach 0 active bindings.
      sc.rowSwipe = { ...cfg };
      sc.disconnectedCallback();
      await new Promise((r) => setTimeout(r, 20));
      dragGesture(surf, [[40, 20], [55, 20], [160, 20]]);
      assert.equal(commits.length, 2, 'disconnected ImpScroll must not bind after async import resolves');
    } finally {
      retryHook.deregister();
      if (origMo === undefined) delete (globalThis as Record<string, unknown>)['MutationObserver'];
      else (globalThis as Record<string, unknown>)['MutationObserver'] = origMo;
    }
  });
});
