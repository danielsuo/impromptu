// Behavioral unit tests for <imp-sparkline>, <imp-composer>, and clients/web/gallery/index.ts.
import assert from 'node:assert/strict';
import {existsSync, readFileSync} from 'node:fs';
import {registerHooks} from 'node:module';
import {dirname, extname, resolve} from 'node:path';
import {describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(HERE, '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(UI_DIR, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(UI_DIR, 'core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(UI_DIR, 'components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const cand = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(cand)) return nextResolve(pathToFileURL(cand).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

function camelToKebab(s: string): string {
  return s.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`);
}
function kebabToCamel(s: string): string {
  return s.replace(/-([a-z])/g, (_m, c: string) => c.toUpperCase());
}

type Listener = (ev: FakeEvent) => void;

class FakeEvent {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  readonly composed: boolean;
  readonly detail: unknown;
  defaultPrevented = false;
  propagationStopped = false;
  target: unknown = null;
  currentTarget: unknown = null;
  [k: string]: unknown;
  constructor(type: string, init?: Record<string, unknown>) {
    this.type = type;
    this.bubbles = Boolean(init?.['bubbles']);
    this.cancelable = Boolean(init?.['cancelable']);
    this.composed = Boolean(init?.['composed']);
    this.detail = init?.['detail'];
    if (init) {
      for (const [k, v] of Object.entries(init)) {
        if (!(k in this)) this[k] = v;
      }
    }
  }
  preventDefault(): void { if (this.cancelable) this.defaultPrevented = true; }
  stopPropagation(): void { this.propagationStopped = true; }
  stopImmediatePropagation(): void { this.propagationStopped = true; }
  composedPath(): unknown[] { return this.target ? [this.target] : []; }
}

class FakeTarget {
  private readonly _listeners = new Map<string, Array<{ fn: Listener; once: boolean }>>();
  addEventListener(type: string, fn: Listener, opts?: boolean | { once?: boolean; signal?: AbortSignal }): void {
    const o = typeof opts === 'object' && opts ? opts : undefined;
    if (o?.signal?.aborted) return;
    const list = this._listeners.get(type) ?? [];
    list.push({ fn, once: Boolean(o?.once) });
    this._listeners.set(type, list);
    o?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void {
    const list = this._listeners.get(type);
    if (!list) return;
    this._listeners.set(type, list.filter((e) => e.fn !== fn));
  }
  dispatchEvent(raw: FakeEvent | Event): boolean {
    const ev = raw as FakeEvent;
    if (!ev.target) ev.target = this;
    ev.currentTarget = this;
    const list = [...(this._listeners.get(ev.type) ?? [])];
    for (const entry of list) {
      if (entry.once) this.removeEventListener(ev.type, entry.fn);
      entry.fn(ev);
    }
    return !ev.defaultPrevented;
  }
}

class FakeClassList {
  private readonly _s = new Set<string>();
  sync(raw: string): void {
    this._s.clear();
    for (const c of raw.split(/\s+/)) if (c) this._s.add(c);
  }
  toString(): string { return [...this._s].join(' '); }
  add(...cs: string[]): void { for (const c of cs) if (c) this._s.add(c); }
  remove(...cs: string[]): void { for (const c of cs) this._s.delete(c); }
  contains(c: string): boolean { return this._s.has(c); }
  toggle(c: string, force?: boolean): boolean {
    const next = force ?? !this._s.has(c);
    if (next) this._s.add(c); else this._s.delete(c);
    return next;
  }
}

class FakeStyle {
  private readonly _p = new Map<string, string>();
  colorScheme = '';
  height = '';
  overflowY = '';
  [k: string]: unknown;
  setProperty(k: string, v: string): void { this._p.set(k, v); }
  getPropertyValue(k: string): string { return this._p.get(k) ?? ''; }
  removeProperty(k: string): string { const v = this._p.get(k) ?? ''; this._p.delete(k); return v; }
}

let activeDoc: FakeDocument;

class FakeElement extends FakeTarget {
  readonly nodeType = 1;
  tagName: string;
  localName: string;
  ownerDocument: FakeDocument;
  readonly classList = new FakeClassList();
  readonly style = new FakeStyle();
  readonly attrs = new Map<string, string>();
  readonly dataset: Record<string, string>;
  children: FakeElement[] = [];
  parentNode: FakeElement | null = null;
  isConnected = false;
  hidden = false;
  inert = false;
  rel = '';
  href = '';
  type = '';
  title = '';
  name = '';
  accept = '';
  multiple = false;
  tabIndex = 0;
  rows = 1;
  value = '';
  placeholder = '';
  disabled = false;
  files: File[] = [];
  selectionStart: number | null = 0;
  selectionEnd: number | null = 0;
  scrollHeight = 48;
  clientWidth = 400;
  clientHeight = 48;
  offsetWidth = 400;
  offsetHeight = 48;
  sheet: object | null = null;
  private _text = '';

  constructor(tag = 'div', doc: FakeDocument = activeDoc) {
    super();
    this.localName = tag.toLowerCase();
    this.tagName = this.localName.toUpperCase();
    this.ownerDocument = doc;
    if (new.target !== FakeElement) {
      for (const k of ['value', 'placeholder', 'disabled', 'accept']) {
        delete (this as unknown as Record<string, unknown>)[k];
      }
    }
    const attrs = this.attrs;
    this.dataset = new Proxy({} as Record<string, string>, {
      get: (_t, k) => (typeof k === 'string' ? attrs.get(`data-${camelToKebab(k)}`) : undefined),
      set: (_t, k, v) => { if (typeof k === 'string') attrs.set(`data-${camelToKebab(k)}`, String(v)); return true; },
      deleteProperty: (_t, k) => { if (typeof k === 'string') attrs.delete(`data-${camelToKebab(k)}`); return true; },
      has: (_t, k) => typeof k === 'string' && attrs.has(`data-${camelToKebab(k)}`),
      ownKeys: () => [...attrs.keys()].filter((a) => a.startsWith('data-')).map((a) => kebabToCamel(a.slice(5))),
      getOwnPropertyDescriptor: (_t, k) => (typeof k === 'string' && attrs.has(`data-${camelToKebab(k)}`)
        ? { enumerable: true, configurable: true, value: attrs.get(`data-${camelToKebab(k)}`) }
        : undefined),
    });
  }

  get parentElement(): FakeElement | null { return this.parentNode; }
  get firstElementChild(): FakeElement | null { return this.children[0] ?? null; }
  get childElementCount(): number { return this.children.length; }
  get id(): string { return this.attrs.get('id') ?? ''; }
  set id(v: string) { if (v) this.setAttribute('id', v); else this.removeAttribute('id'); }
  get className(): string { return this.classList.toString(); }
  set className(v: string) { this.classList.sync(v); }
  get textContent(): string {
    return this.children.length ? this._text + this.children.map((c) => c.textContent).join('') : this._text;
  }
  set textContent(v: string) { this._text = v ?? ''; this.children = []; }

  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  setAttribute(k: string, v: string): void {
    const prev = this.attrs.get(k) ?? null;
    const next = String(v);
    this.attrs.set(k, next);
    const ctor = this.constructor as unknown as { observedAttributes?: readonly string[] };
    const cb = (this as unknown as { attributeChangedCallback?: (n: string, p: string | null, x: string | null) => void }).attributeChangedCallback;
    if (cb && ctor.observedAttributes?.includes(k)) cb.call(this, k, prev, next);
  }
  removeAttribute(k: string): void {
    const prev = this.attrs.get(k) ?? null;
    if (prev === null) return;
    this.attrs.delete(k);
    const ctor = this.constructor as unknown as { observedAttributes?: readonly string[] };
    const cb = (this as unknown as { attributeChangedCallback?: (n: string, p: string | null, x: string | null) => void }).attributeChangedCallback;
    if (cb && ctor.observedAttributes?.includes(k)) cb.call(this, k, prev, null);
  }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force ?? !this.hasAttribute(k);
    if (next) { if (!this.hasAttribute(k)) this.setAttribute(k, ''); }
    else this.removeAttribute(k);
    return next;
  }

  private _setConn(c: boolean): void {
    this.isConnected = c;
    for (const ch of this.children) ch._setConn(c);
  }
  appendChild<T extends FakeElement>(child: T): T {
    if (typeof child === 'string') { this._text += child; return child; }
    child.parentNode?.removeChild(child);
    child.parentNode = this;
    this.children.push(child);
    child._setConn(this.isConnected);
    return child;
  }
  append(...nodes: Array<FakeElement | string>): void {
    for (const n of nodes) {
      if (typeof n === 'string') {
        const t = new FakeElement('#text', this.ownerDocument);
        t.textContent = n;
        this.appendChild(t);
      } else {
        this.appendChild(n);
      }
    }
  }
  prepend(...nodes: FakeElement[]): void {
    for (const n of [...nodes].reverse()) {
      n.parentNode?.removeChild(n);
      n.parentNode = this;
      this.children.unshift(n);
      n._setConn(this.isConnected);
    }
  }
  removeChild(child: FakeElement): FakeElement {
    const i = this.children.indexOf(child);
    if (i >= 0) { this.children.splice(i, 1); child.parentNode = null; child._setConn(false); }
    return child;
  }
  remove(): void { this.parentNode?.removeChild(this); }
  replaceChildren(...nodes: Array<FakeElement | string>): void {
    for (const ch of this.children) { ch.parentNode = null; ch._setConn(false); }
    this.children = [];
    this._text = '';
    this.append(...nodes);
  }
  contains(other: FakeElement | null): boolean {
    let cur = other;
    while (cur) { if (cur === this) return true; cur = cur.parentNode; }
    return false;
  }
  matches(sel: string): boolean {
    const s = sel.trim();
    if (!s) return false;
    if (s.includes(',')) return s.split(',').some((p) => this.matches(p));
    const m = /^([a-z0-9-]+)?(?:\.([a-z0-9_-]+))?(?:\[([a-z0-9-]+)(?:="([^"]*)")?\])?$/i.exec(s);
    if (!m) return false;
    const [, tag, cls, attr, val] = m;
    if (tag && this.localName !== tag.toLowerCase()) return false;
    if (cls && !this.classList.contains(cls)) return false;
    if (attr) {
      if (!this.attrs.has(attr)) return false;
      if (val !== undefined && this.attrs.get(attr) !== val) return false;
    }
    return true;
  }
  closest(sel: string): FakeElement | null {
    let cur: FakeElement | null = this;
    while (cur) { if (cur.matches(sel)) return cur; cur = cur.parentNode; }
    return null;
  }
  querySelectorAll(sel: string): FakeElement[] {
    const out: FakeElement[] = [];
    const walk = (n: FakeElement): void => {
      for (const ch of n.children) {
        if (ch.matches(sel)) out.push(ch);
        walk(ch);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeElement | null { return this.querySelectorAll(sel)[0] ?? null; }
  focus(): void { this.ownerDocument.activeElement = this; }
  blur(): void { if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = null; }
  click(): void { this.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, detail: 0 })); }
  setSelectionRange(start: number, end: number): void { this.selectionStart = start; this.selectionEnd = end; }
  setRangeText(rep: string, start: number, end: number): void {
    this.value = `${this.value.slice(0, start)}${rep}${this.value.slice(end)}`;
    this.selectionStart = start + rep.length;
    this.selectionEnd = this.selectionStart;
  }
  scrollIntoView(): void {}
  showPopover(): void {}
  hidePopover(): void {}
  getAnimations(): unknown[] { return []; }
  getBoundingClientRect() { return { top: 200, left: 40, right: 440, bottom: 248, width: 400, height: 48, x: 40, y: 200 }; }
  getRootNode(): FakeDocument { return this.ownerDocument; }
  override dispatchEvent(raw: FakeEvent | Event): boolean {
    const ev = raw as FakeEvent;
    if (!ev.target) ev.target = this;
    let cur: FakeElement | null = this;
    while (cur) {
      FakeTarget.prototype.dispatchEvent.call(cur, ev);
      if (!ev.bubbles || ev.propagationStopped) break;
      cur = cur.parentNode;
    }
    return !ev.defaultPrevented;
  }
}

class FakeWindow extends FakeTarget {
  innerWidth = 1280;
  innerHeight = 800;
  location = {
    protocol: 'https:',
    href: 'https://example.test/__gallery',
    pathname: '/__gallery',
    search: '',
    hash: '',
  };
  readonly historyCalls: string[] = [];
  history = {
    replaceState: (_s: unknown, _t: string, url: string) => {
      this.historyCalls.push(url);
      const u = new URL(url, 'https://example.test');
      this.location.href = u.href;
      this.location.pathname = u.pathname;
      this.location.search = u.search;
      this.location.hash = u.hash;
    },
  };
  customElements: { get(n: string): unknown; define(n: string, c: unknown): void };
  constructor(ce: { get(n: string): unknown; define(n: string, c: unknown): void }) {
    super();
    this.customElements = ce;
  }
  matchMedia(query: string) {
    return {
      matches: false,
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    };
  }
  getComputedStyle() {
    return {
      direction: 'ltr',
      overflow: 'visible',
      overflowX: 'visible',
      overflowY: 'visible',
      position: 'static',
      boxSizing: 'border-box',
      borderTopWidth: '0px',
      borderBottomWidth: '0px',
      paddingTop: '0px',
      paddingBottom: '0px',
      transitionProperty: 'none',
      transitionDuration: '0s',
      transitionDelay: '0s',
      animationDuration: '0s',
      animationDelay: '0s',
      getPropertyValue: () => '',
    };
  }
  requestAnimationFrame(fn: () => void): number { fn(); return 1; }
  cancelAnimationFrame(): void {}
}

class FakeDocument extends FakeTarget {
  readonly nodeType = 9;
  readonly documentElement: FakeElement;
  readonly head: FakeElement;
  readonly body: FakeElement;
  activeElement: FakeElement | null = null;
  defaultView: FakeWindow | null;
  constructor(win: FakeWindow | null) {
    super();
    this.defaultView = win;
    this.documentElement = new FakeElement('html', this);
    this.documentElement.isConnected = true;
    this.documentElement.clientWidth = 1280;
    this.documentElement.clientHeight = 800;
    this.head = new FakeElement('head', this);
    this.body = new FakeElement('body', this);
    this.documentElement.append(this.head, this.body);
  }
  createElement(tag: string): FakeElement { return new FakeElement(tag, this); }
  createElementNS(_ns: string, tag: string): FakeElement { return new FakeElement(tag, this); }
  createTextNode(text: string): FakeElement { const t = new FakeElement('#text', this); t.textContent = text; return t; }
  createDocumentFragment(): FakeElement { return new FakeElement('#fragment', this); }
  querySelector(sel: string): FakeElement | null { return this.documentElement.querySelector(sel); }
  querySelectorAll(sel: string): FakeElement[] { return this.documentElement.querySelectorAll(sel); }
  getElementById(id: string): FakeElement | null { return this.querySelector(`[id="${id}"]`); }
  execCommand(): boolean { return false; }
}

const ceReg = new Map<string, unknown>();
const fakeCe = {
  get: (n: string) => ceReg.get(n),
  define: (n: string, c: unknown) => { ceReg.set(n, c); },
};
const storageMap = new Map<string, string>();
const fakeStorage = {
  getItem: (k: string) => storageMap.get(k) ?? null,
  setItem: (k: string, v: string) => { storageMap.set(k, String(v)); },
  removeItem: (k: string) => { storageMap.delete(k); },
  clear: () => { storageMap.clear(); },
};
const win = new FakeWindow(fakeCe);
activeDoc = new FakeDocument(win);

const g = globalThis as Record<string, unknown>;
g['Node'] = FakeElement;
g['Element'] = FakeElement;
g['HTMLElement'] = FakeElement;
g['HTMLTextAreaElement'] = FakeElement;
g['HTMLInputElement'] = FakeElement;
g['HTMLButtonElement'] = FakeElement;
g['SVGElement'] = FakeElement;
g['CustomEvent'] = FakeEvent;
g['customElements'] = fakeCe;
g['document'] = activeDoc;
g['window'] = win;
g['localStorage'] = fakeStorage;
g['sessionStorage'] = fakeStorage;
g['getComputedStyle'] = () => win.getComputedStyle();
g['matchMedia'] = (q: string) => win.matchMedia(q);
g['requestAnimationFrame'] = (fn: () => void) => { fn(); return 1; };
g['cancelAnimationFrame'] = () => {};

const [sparkMod, compMod, galleryMod] = await Promise.all([
  import('../components/sparkline.ts'),
  import('../components/composer.ts'),
  import('../gallery/index.ts'),
]);

describe('<imp-sparkline> behavioral unit tests', () => {
  it('renders empty, line, area, bar, gap-split, single-point, zero-baseline, threshold & upgraded properties', () => {
    sparkMod.defineSparkline();
    assert.equal(fakeCe.get('imp-sparkline'), sparkMod.ImpSparkline);

    const el = new sparkMod.ImpSparkline() as unknown as FakeElement & InstanceType<typeof sparkMod.ImpSparkline>;
    el.localName = 'imp-sparkline';
    el.tagName = 'IMP-SPARKLINE';
    // Pre-upgrade own property + attribute values.
    Object.defineProperty(el, 'label', { value: 'Latency', configurable: true, writable: true });
    activeDoc.body.appendChild(el);
    el.connectedCallback();

    assert.equal(el.getAttribute('role'), 'img');
    assert.equal(el.hasAttribute('data-empty'), true);
    assert.equal(el.getAttribute('aria-label'), 'Latency: no data');
    const svg = el.children[0]!;
    assert.equal(svg.children[0]?.dataset['part'], 'empty');

    // Values via attribute with null gap and area + threshold + zero baseline + tone normalization.
    el.setAttribute('values', '10, 20, , 5, 15');
    el.kind = 'area';
    el.baseline = 'zero';
    el.tone = 'warn';
    assert.equal(el.tone, 'warn');
    el.tone = 'invalid' as unknown as typeof el.tone;
    assert.equal(el.tone, 'accent');
    el.threshold = 25;
    assert.equal(el.threshold, 25);
    assert.equal(el.hasAttribute('data-empty'), false);
    assert.match(el.getAttribute('aria-label') ?? '', /^Latency: 15 \(min 5, max 20\)$/);
    const parts = svg.children.map((c) => c.dataset['part']);
    assert.deepEqual(parts, ['threshold', 'area', 'line', 'area', 'line', 'dot']);

    // Lower threshold + negative-only bar chart + null/NaN skipping.
    el.threshold = -20;
    el.kind = 'bar';
    el.values = [-5, null, -10, Number.NaN, -2];
    assert.deepEqual(svg.children.map((c) => c.dataset['part']), ['threshold', 'bar', 'bar', 'bar']);

    // Single-point line (flat span -> centered dot, no path), clear threshold & label, empty values attr.
    el.threshold = undefined;
    assert.equal(el.threshold, undefined);
    el.label = '';
    el.kind = 'line';
    el.baseline = 'auto';
    el.values = new Float32Array([7]);
    assert.deepEqual(svg.children.map((c) => c.dataset['part']), ['dot']);
    assert.equal(svg.children[0]?.getAttribute('cx'), '48.00');
    assert.equal(svg.children[0]?.getAttribute('cy'), '12.00');
    assert.match(el.getAttribute('aria-label') ?? '', /^Sparkline: 7/);

    el.setAttribute('values', '');
    assert.equal(el.hasAttribute('data-empty'), true);
    el.attributeChangedCallback('kind', 'line', 'line');
    el.values = null as unknown as typeof el.values;
    assert.equal(el.values.length, 0);

    // Initial values attribute parsed on connectedCallback when _vals is empty.
    const el2 = new sparkMod.ImpSparkline() as unknown as FakeElement & InstanceType<typeof sparkMod.ImpSparkline>;
    el2.attrs.set('values', '1, , 3');
    activeDoc.body.appendChild(el2);
    el2.connectedCallback();
    assert.deepEqual(el2.values, [1, null, 3]);
  });
});

describe('<imp-composer> behavioral unit tests', () => {
  it('handles drafts, target switching, attachments (accept/size/drag/paste/remove), @// combobox, IME & submit', () => {
    storageMap.clear();
    compMod.defineComposer();
    assert.equal(fakeCe.get('imp-composer'), compMod.ImpComposer);

    const c = new compMod.ImpComposer() as unknown as FakeElement & InstanceType<typeof compMod.ImpComposer>;
    c.localName = 'imp-composer';
    c.tagName = 'IMP-COMPOSER';
    c.setAttribute('id', 'comp-unit');
    const events: Array<{ type: string; detail: Record<string, unknown> }> = [];
    for (const t of ['imp-input', 'imp-change', 'imp-action', 'imp-select']) {
      c.addEventListener(t, (ev) => events.push({ type: t, detail: (ev.detail ?? {}) as Record<string, unknown> }));
    }
    activeDoc.body.appendChild(c);
    c.connectedCallback();
    c.connectedMoveCallback();

    const ta = c.inputElement as unknown as FakeElement;
    assert.ok(ta);
    // Match HTMLTextAreaElement.value spec: programmatic assignment moves caret to end.
    let taVal = ta.value;
    Object.defineProperty(ta, 'value', {
      configurable: true,
      get: () => taVal,
      set: (v: string) => { taVal = String(v); ta.selectionStart = taVal.length; ta.selectionEnd = taVal.length; },
    });
    c.focus();
    assert.equal(activeDoc.activeElement, ta);
    assert.equal(c.placeholder, 'Write a reply…');
    c.placeholder = 'Ask anything';
    assert.equal(ta.placeholder, 'Ask anything');
    c.placeholder = '';
    assert.equal(c.placeholder, 'Write a reply…');
    c.submitKey = 'mod-enter';
    assert.equal(c.submitKey, 'mod-enter');
    c.submitKey = 'enter';
    assert.equal(c.submitKey, 'enter');

    // Empty submit returns false.
    assert.equal(c.submit(), false);

    // Draft persistence across target switches.
    c.target = { id: 't1', label: 'Thread 1' };
    c.value = 'draft one';
    c.target = { id: 't2', label: 'Thread 2' };
    assert.equal(c.value, '');
    c.target = { id: 't1', label: 'Thread 1' };
    assert.equal(c.value, 'draft one');

    // Attachment filtering (extension, wildcard MIME, exact MIME, size limit) + remove + focus handoff.
    c.accept = '.md, image/*, text/plain';
    c.maxBytes = 10;
    assert.equal(c.maxBytes, 10);
    const added = c.addFiles([
      new File(['hi'], 'note.md', { type: '' }),
      new File(['png'], 'pic.png', { type: 'image/png' }),
      new File(['ok'], 'a.txt', { type: 'text/plain' }),
      new File(['bad'], 'run.exe', { type: 'application/octet-stream' }),
      new File(['0123456789012345'], 'big.txt', { type: 'text/plain' }),
    ]);
    assert.equal(added, 3);
    assert.equal(c.attachments.length, 3);
    const rejects = events.filter((e) => e.type === 'imp-action' && e.detail['id'] === 'attachment-reject');
    assert.deepEqual(rejects.map((r) => r.detail['reason']), ['type', 'size']);
    const notice = c.querySelector('[data-part="notice"]')!;
    assert.equal(notice.hidden, false);
    assert.match(notice.textContent, /big\.txt/);

    assert.equal(c.removeAttachment('missing'), false);
    const firstId = c.attachments[0]!.id;
    assert.equal(c.removeAttachment(firstId, true), true);
    assert.equal(c.attachments.length, 2);

    // Remove via chip button click, paste, file-input change, and drag/drop.
    const rmBtn = c.querySelector('button[data-part="chip-remove"]')!;
    rmBtn.click();
    assert.equal(c.attachments.length, 1);

    c.maxBytes = 0;
    assert.equal(c.maxBytes, 10 * 1024 * 1024);
    c.accept = '';
    ta.dispatchEvent(new FakeEvent('paste', { cancelable: true, clipboardData: { files: [new File(['p'], 'p.bin')] } }));
    assert.equal(c.attachments.length, 2);
    const fileIn = c.querySelector('[data-part="file-input"]')!;
    fileIn.files = [new File(['f'], 'f.bin')];
    fileIn.dispatchEvent(new FakeEvent('change'));
    assert.equal(c.attachments.length, 3);

    const box = c.querySelector('[data-part="box"]')!;
    box.dispatchEvent(new FakeEvent('dragenter', { cancelable: true, dataTransfer: { types: ['Files'] } }));
    assert.equal(c.hasAttribute('data-drop-active'), true);
    box.dispatchEvent(new FakeEvent('dragover', { cancelable: true, dataTransfer: { types: ['Files'] } }));
    box.dispatchEvent(new FakeEvent('dragleave'));
    assert.equal(c.hasAttribute('data-drop-active'), false);
    box.dispatchEvent(new FakeEvent('drop', { cancelable: true, dataTransfer: { files: [new File(['d'], 'd.bin')] } }));
    assert.equal(c.attachments.length, 4);

    // Disabled / loading block addFiles and submit.
    c.disabled = true;
    assert.equal(c.addFiles([new File(['x'], 'x.txt')]), 0);
    assert.equal(c.submit(), false);
    c.disabled = false;
    c.loading = true;
    assert.equal(c.submit(), false);
    c.loading = false;

    // @mention combobox: open, keyboard nav, IME guard, Escape dismiss, click pick.
    c.mentions = [
      { id: 'alice', label: 'alice', description: 'Lead', trigger: '@' },
      { id: 'alex', label: 'alex', trigger: '@' },
      { id: 'help', label: 'help', trigger: '/' },
    ];
    ta.value = 'hi @al';
    ta.selectionStart = 6;
    ta.selectionEnd = 6;
    ta.dispatchEvent(new FakeEvent('input'));
    assert.equal(ta.getAttribute('aria-expanded'), 'true');
    const popup = c.querySelector('[data-part="popup"]')!;
    assert.equal(popup.children.length, 2);

    ta.dispatchEvent(new FakeEvent('keydown', { key: 'ArrowDown', cancelable: true }));
    ta.dispatchEvent(new FakeEvent('keydown', { key: 'End', cancelable: true }));
    ta.dispatchEvent(new FakeEvent('keydown', { key: 'Home', cancelable: true }));
    ta.dispatchEvent(new FakeEvent('keydown', { key: 'ArrowUp', cancelable: true }));
    ta.dispatchEvent(new FakeEvent('compositionstart'));
    ta.dispatchEvent(new FakeEvent('keydown', { key: 'Enter', cancelable: true }));
    ta.dispatchEvent(new FakeEvent('compositionend'));
    ta.dispatchEvent(new FakeEvent('keydown', { key: 'Enter', cancelable: true }));
    assert.equal(ta.getAttribute('aria-expanded'), 'false');
    assert.match(c.value, /^hi @al(ex|ice) $/);
    assert.ok(events.some((e) => e.type === 'imp-select'));

    // Re-open with '/' and dismiss via Escape, then re-open and dismiss via outside pointerdown.
    ta.value = '/he';
    ta.selectionStart = 3;
    ta.selectionEnd = 3;
    ta.dispatchEvent(new FakeEvent('input'));
    assert.equal(ta.getAttribute('aria-expanded'), 'true');
    ta.dispatchEvent(new FakeEvent('keydown', { key: 'Escape', cancelable: true }));
    assert.equal(ta.getAttribute('aria-expanded'), 'false');

    ta.value = '/h';
    ta.selectionStart = 2;
    ta.selectionEnd = 2;
    ta.dispatchEvent(new FakeEvent('input'));
    assert.equal(ta.getAttribute('aria-expanded'), 'true');
    activeDoc.dispatchEvent(new FakeEvent('pointerdown', { target: activeDoc.body }));
    assert.equal(ta.getAttribute('aria-expanded'), 'false');

    // Submit via Enter clears value & attachments; clear() resets state; disconnect cleans up.
    c.setAttribute('value', 'ship it');
    ta.dispatchEvent(new FakeEvent('keydown', { key: 'Enter', cancelable: true }));
    const sub = events.find((e) => e.type === 'imp-action' && e.detail['id'] === 'submit');
    assert.equal(sub?.detail['value'], 'ship it');
    assert.equal(c.value, '');
    assert.equal(c.attachments.length, 0);

    c.attachments = [{ id: 'a1', name: 'x.txt', size: 1, type: 'text/plain' }];
    c.value = 'temp';
    c.clear();
    assert.equal(c.value, '');
    assert.equal(c.attachments.length, 0);
    c.disconnectedCallback();
  });
});

describe('clients/web/gallery/index.ts behavioral unit tests', () => {
  it('extracts CEM 2.1.0 entries, normalizes all fixture styles, manages stylesheets, and mounts/sweeps gallery', async () => {
    const realCem = JSON.parse(readFileSync(resolve(UI_DIR, 'dist/custom-elements.json'), 'utf8')) as Parameters<typeof galleryMod.extractGalleryEntries>[0];
    const entries = galleryMod.extractGalleryEntries(realCem);
    const expectedDefs = (realCem.modules ?? []).reduce(
      (n, m) => n + ((m.exports ?? []).filter((ex) => ex.kind === 'custom-element-definition').length),
      0,
    );
    assert.ok(entries.length >= 56, `expected >= 56 gallery entries, got ${entries.length}`);
    assert.equal(entries.length, expectedDefs);
    const tags = new Set(entries.map((e) => e.tag));
    assert.ok(tags.has('imp-sparkline'));
    assert.ok(tags.has('imp-composer'));
    assert.ok(tags.has('imp-grid'));

    // Rejects wrong schemaVersion and duplicate tags; handles fallback className/paths & non-component modules.
    assert.throws(() => galleryMod.extractGalleryEntries({ schemaVersion: '1.0.0', modules: [] }), /2\.1\.0/);
    assert.throws(() => galleryMod.extractGalleryEntries({
      schemaVersion: '2.1.0',
      modules: [
        { path: 'ui/components/a.js', declarations: [{ customElement: true, tagName: 'imp-dup' }] },
        { path: 'ui/components/b.js', declarations: [{ customElement: true, tagName: 'imp-dup' }] },
      ],
    }), /Duplicate custom element tag/);

    const miniCem = {
      schemaVersion: '2.1.0',
      modules: [
        { path: 'ui/core/ignore.js', declarations: [] },
        { path: 'ui/components/empty.js', declarations: [{ customElement: false, tagName: 'div' }] },
        {
          path: 'ui/components/sparkline.js',
          declarations: [{
            customElement: true,
            tagName: 'imp-sparkline',
            description: 'Micro chart',
            attributes: [{ name: 'kind' }],
            events: [{ name: 'imp-change' }],
            custom: { drivable: { commands: [{ id: 'spark.noop' }] } },
          }],
        },
        {
          path: 'ui/components/alpha_box.js',
          declarations: [{ customElement: true, tagName: 'imp-alpha-box' }],
        },
      ],
    };
    const miniEntries = galleryMod.extractGalleryEntries(miniCem);
    assert.deepEqual(miniEntries.map((e) => e.stem), ['alpha_box', 'sparkline']);
    assert.equal(miniEntries[0]?.className, 'ImpAlphaBox');
    assert.deepEqual(miniEntries[1]?.commandIds, ['spark.noop']);

    // normalizeFixtureModule: render (with dispose & toggle), scenarios (with destroy), cases, element return, errors.
    let disposed = 0;
    let destroyed = 0;
    let toggled: boolean | null = null;
    const host = activeDoc.createElement('div') as unknown as HTMLElement;
    const fxRender = galleryMod.normalizeFixtureModule({
      sparklineFixture: {
        tag: 'imp-sparkline',
        title: 'Sparkline',
        cohort: 'M3d',
        exemplar: 2,
        states: [galleryMod.GALLERY_STATES[0], 'bogus-state'],
        render(h: FakeElement) {
          const sp = new sparkMod.ImpSparkline() as unknown as FakeElement;
          sp.localName = 'imp-sparkline';
          sp.tagName = 'IMP-SPARKLINE';
          h.appendChild(sp);
          return { element: sp, toggle: (v: boolean) => { toggled = v; }, dispose: () => { disposed += 1; } };
        },
      },
    }, miniEntries[1]!);
    const hr = fxRender.render(host);
    hr.toggle?.(true);
    assert.equal(toggled, true);
    hr.dispose();
    assert.equal(disposed, 1);

    const fxScen = galleryMod.normalizeFixtureModule({
      default: {
        scenarios: [
          null,
          { id: 'skip' },
          {
            render(h: FakeElement) {
              const wrap = activeDoc.createElement('div');
              const inner = activeDoc.createElement('imp-alpha-box');
              wrap.appendChild(inner);
              h.appendChild(wrap);
              return { element: wrap, destroy: () => { destroyed += 1; } };
            },
          },
        ],
      },
    }, miniEntries[0]!);
    assert.equal(fxScen.scenarios[0]?.id, 'scenario-1');
    const hs = fxScen.render(host);
    assert.equal(hs.element?.tagName, 'IMP-ALPHA-BOX');
    hs.dispose();
    assert.equal(destroyed, 1);

    const fxCase = galleryMod.normalizeFixtureModule({
      customFixture: {
        cases: [
          { id: 'c1', title: 'Case 1', mount: (h: FakeElement) => { const d = activeDoc.createElement('span'); h.appendChild(d); return d; } },
        ],
      },
    }, miniEntries[0]!);
    assert.equal(fxCase.scenarios[0]?.label, 'Case 1');
    const hc = fxCase.render(host);
    assert.equal(hc.element?.tagName, 'SPAN');
    hc.dispose();

    assert.throws(() => galleryMod.normalizeFixtureModule({}, miniEntries[0]!), /missing exported/);
    assert.throws(() => galleryMod.normalizeFixtureModule({ default: { scenarios: [] } }, miniEntries[0]!), /no runnable/);

    // ensureComponentStylesheets is idempotent.
    const gWin = new FakeWindow(fakeCe);
    gWin.location.href = 'https://example.test/__gallery?component=imp-sparkline';
    gWin.location.search = '?component=imp-sparkline';
    const gDoc = new FakeDocument(gWin);
    const links1 = galleryMod.ensureComponentStylesheets(gDoc as unknown as Document, miniEntries, (p) => `/static/${p}`);
    const links2 = galleryMod.ensureComponentStylesheets(gDoc as unknown as Document, miniEntries);
    assert.equal(links1.length, 2);
    assert.equal(links2.length, 0);
    for (const l of links1) (l as unknown as FakeElement).remove();

    // mountGalleryIndex requires manifest or loadManifest.
    const root = gDoc.createElement('div');
    gDoc.body.appendChild(root);
    await assert.rejects(() => galleryMod.mountGalleryIndex(root as unknown as HTMLElement, {}), /requires options\.manifest/);

    // Mount with loadManifest + stylesheet load event + URL sync + sweepAll + popstate + dispose.
    const origCreate = gDoc.createElement.bind(gDoc);
    gDoc.createElement = (tag: string) => {
      const el = origCreate(tag);
      if (tag === 'link') queueMicrotask(() => el.dispatchEvent(new FakeEvent('load')));
      return el;
    };
    const handle = await galleryMod.mountGalleryIndex(root as unknown as HTMLElement, {
      loadManifest: async () => miniCem,
      showControls: false,
      showStateGrid: false,
      importFixture: async (entry) => ({
        default: {
          tag: entry.tag,
          title: entry.stem,
          ...(entry.stem === 'sparkline' ? { exemplar: 1 } : {}),
          render(h: FakeElement) {
            if (entry.tag === 'imp-sparkline') {
              const sp = new sparkMod.ImpSparkline() as unknown as FakeElement;
              sp.localName = 'imp-sparkline';
              sp.tagName = 'IMP-SPARKLINE';
              h.appendChild(sp);
              return sp;
            }
            const b = gDoc.createElement(entry.tag);
            h.appendChild(b);
            return b;
          },
        },
      }),
    });
    assert.equal(handle.entries.length, 2);
    const visited: string[] = [];
    const swept = await handle.sweepAll((fx) => { visited.push(fx.tag); });
    assert.deepEqual(visited, ['imp-alpha-box', 'imp-sparkline']);
    assert.equal(swept.find((s) => s.tag === 'imp-sparkline')?.upgraded, true);
    assert.equal(swept.find((s) => s.tag === 'imp-alpha-box')?.upgraded, false);

    handle.select('imp-alpha-box');
    assert.equal(handle.harness.getFixture()?.tag, 'imp-alpha-box');
    // UI-driven navigation updates URL via writeUrlSelection (both GALLERY_ALL and specific tag).
    const backBtn = root.querySelectorAll('button').find((b) => b.textContent.includes('All (2)'));
    assert.ok(backBtn);
    backBtn.click();
    assert.equal(handle.harness.isOverview(), true);
    assert.ok(gWin.historyCalls.some((u) => u === '/__gallery'));
    const cardBtn = root.querySelectorAll('button').find((b) => b.textContent.includes('alpha_box'));
    assert.ok(cardBtn);
    cardBtn.click();
    assert.ok(gWin.historyCalls.some((u) => u.includes('c=imp-alpha-box')));
    // Non-HTTP protocol skips history.replaceState.
    gWin.location.protocol = 'file:';
    const callsBefore = gWin.historyCalls.length;
    root.querySelectorAll('button').find((b) => b.textContent.includes('All (2)'))?.click();
    assert.equal(gWin.historyCalls.length, callsBefore);
    gWin.location.protocol = 'https:';
    handle.select('imp-alpha-box');
    gWin.location.search = '';
    gWin.location.hash = '';
    gWin.dispatchEvent(new FakeEvent('popstate'));
    assert.equal(handle.harness.isOverview(), true);
    gWin.location.hash = '#imp-sparkline';
    gWin.dispatchEvent(new FakeEvent('hashchange'));
    assert.equal(handle.harness.getFixture()?.tag, 'imp-sparkline');

    handle.dispose();
    assert.equal(gDoc.head.querySelectorAll('link').length, 0);
  });
});
