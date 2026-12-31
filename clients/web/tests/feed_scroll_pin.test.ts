// Deterministic unit tests for shared <imp-scroll> / <imp-feed> bottom-pin invariants (task-447).
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const UI_DIR = resolve(TEST_DIR, '..');
const COMP_DIST = join(UI_DIR, 'components', 'dist');
const CORE_DIST = join(UI_DIR, 'core', 'dist');

interface ListenerRec {
  readonly fn: (ev: unknown) => void;
  readonly once: boolean;
}

interface MoRec {
  readonly type: 'childList' | 'attributes' | 'characterData';
  readonly target: FakeEl;
  readonly attributeName?: string;
  readonly addedNodes: FakeEl[];
}

interface MoObs {
  readonly target: FakeEl;
  readonly opts: MutationObserverInit;
}

interface RoEntry {
  readonly target: FakeEl;
  readonly borderBoxSize?: ReadonlyArray<{ readonly inlineSize: number; readonly blockSize: number }>;
  readonly contentBoxSize?: ReadonlyArray<{ readonly inlineSize: number; readonly blockSize: number }>;
}

class FakeTarget {
  private readonly _ls = new Map<string, Set<ListenerRec>>();
  addEventListener(type: string, fn: (ev: unknown) => void, opts?: AddEventListenerOptions | boolean): void {
    const o = typeof opts === 'object' && opts !== null ? opts : undefined;
    if (o?.signal?.aborted) return;
    let set = this._ls.get(type);
    if (!set) { set = new Set(); this._ls.set(type, set); }
    const rec: ListenerRec = { fn, once: Boolean(o?.once) };
    set.add(rec);
    o?.signal?.addEventListener('abort', () => { set?.delete(rec); }, { once: true });
  }
  removeEventListener(type: string, fn: (ev: unknown) => void): void {
    const set = this._ls.get(type);
    if (!set) return;
    for (const r of [...set]) if (r.fn === fn) set.delete(r);
  }
  listenerCount(): number {
    let n = 0;
    for (const s of this._ls.values()) n += s.size;
    return n;
  }
  emitLocal(ev: { type: string; target?: unknown; bubbles?: boolean; _stopped?: boolean; stopPropagation?: () => void }): void {
    const set = this._ls.get(ev.type);
    if (!set) return;
    for (const r of [...set]) {
      if (r.once) set.delete(r);
      r.fn(ev);
    }
  }
}

class FakeEl extends FakeTarget {
  nodeType = 1;
  tagName = 'DIV';
  isConnected = true;
  hidden = false;
  inert = false;
  className = '';
  type = '';
  textContent = '';
  tabIndex = -1;
  scrollLeft = 0;
  scrollWidth = 0;
  clientWidth = 400;
  offsetHeight = 0;
  offsetTop = 0;
  offsetParent: FakeEl | null = null;
  _ch = 400;
  _sh = 1400;
  _top = 0;
  _padTop = 0;
  _padBot = 0;
  _rectTop = 0;
  _rectH = 0;
  _topWrites = 0;
  _topReads = 0;
  _shReads = 0;
  _topLog: number[] | null = null;
  _autoSh: (() => number) | null = null;
  _autoRect: (() => { top: number; bottom: number; height: number; width: number; left: number; right: number }) | null = null;
  dataset: Record<string, string> = {};
  style: Record<string, string> & {
    getPropertyValue(k: string): string;
    setProperty(k: string, v: string): void;
    removeProperty(k: string): void;
  } = Object.assign({} as Record<string, string>, {
    getPropertyValue(this: Record<string, string>, k: string): string { return this[k] ?? ''; },
    setProperty(this: Record<string, string>, k: string, v: string): void { this[k] = v; },
    removeProperty(this: Record<string, string>, k: string): void { delete this[k]; },
  });
  attrs = new Map<string, string>();
  children: FakeEl[] = [];
  parentElement: FakeEl | null = null;
  ownerDocument: FakeDoc;

  constructor(doc?: FakeDoc, tag = 'DIV') {
    super();
    this.ownerDocument = doc ?? activeDoc!;
    this.tagName = tag.toUpperCase();
  }
  get parentNode(): FakeEl | null { return this.parentElement; }
  get firstChild(): FakeEl | null { return this.children[0] ?? null; }
  get lastChild(): FakeEl | null { return this.children[this.children.length - 1] ?? null; }
  get previousSibling(): FakeEl | null {
    const p = this.parentElement; if (!p) return null;
    const i = p.children.indexOf(this); return i > 0 ? p.children[i - 1]! : null;
  }
  get previousElementSibling(): FakeEl | null { return this.previousSibling; }
  get nextSibling(): FakeEl | null {
    const p = this.parentElement; if (!p) return null;
    const i = p.children.indexOf(this); return i >= 0 && i + 1 < p.children.length ? p.children[i + 1]! : null;
  }
  _rawSh(): number { return this._autoSh ? this._autoSh() : this._sh; }
  get scrollHeight(): number { this._shReads++; return this._rawSh(); }
  get clientHeight(): number { return this.hidden ? 0 : this._ch; }
  // Prototype accessor matches browser Element.prototype.scrollTop so `_top` mimics layout clamps.
  get scrollTop(): number { this._topReads++; return this._top; }
  set scrollTop(v: number) {
    this._topWrites++;
    const max = Math.max(0, this._rawSh() - this.clientHeight);
    this._top = Math.max(0, this.clientHeight > 0 ? Math.min(max, v) : v);
    this._topLog?.push(this._top);
  }
  scrollTo(a?: ScrollToOptions | number, b?: number): void {
    const raw = typeof a === 'object' && a !== null ? a.top : b;
    if (raw === undefined) return;
    const max = Math.max(0, this._rawSh() - this.clientHeight);
    this._top = Math.max(0, this.clientHeight > 0 ? Math.min(max, Number(raw)) : Number(raw));
  }
  scrollBy(a?: ScrollToOptions | number, b?: number): void {
    const raw = typeof a === 'object' && a !== null ? a.top : b;
    if (raw === undefined) return;
    this.scrollTo(0, this._top + Number(raw));
  }
  clampTop(): void {
    const max = Math.max(0, this._rawSh() - this.clientHeight);
    if (this._top > max) this._top = max;
  }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  setAttribute(k: string, v: string): void {
    const prev = this.attrs.get(k) ?? null;
    const next = String(v);
    this.attrs.set(k, next);
    const self = this as unknown as { attributeChangedCallback?: (n: string, o: string | null, v: string | null) => void };
    if (prev !== next) self.attributeChangedCallback?.(k, prev, next);
  }
  removeAttribute(k: string): void {
    const prev = this.attrs.get(k) ?? null;
    this.attrs.delete(k);
    const self = this as unknown as { attributeChangedCallback?: (n: string, o: string | null, v: string | null) => void };
    if (prev !== null) self.attributeChangedCallback?.(k, prev, null);
  }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  toggleAttribute(k: string, on?: boolean): boolean {
    const n = on ?? !this.attrs.has(k);
    if (n) this.setAttribute(k, ''); else this.removeAttribute(k);
    return n;
  }
  appendChild(n: FakeEl): FakeEl { return this.insertBefore(n, null); }
  append(...ns: FakeEl[]): void { for (const n of ns) this.insertBefore(n, null); }
  replaceChildren(...ns: FakeEl[]): void {
    for (const c of [...this.children]) c.parentElement = null;
    this.children = [];
    this.append(...ns);
  }
  insertBefore(n: FakeEl, ref: FakeEl | null): FakeEl {
    const wasParent = n.parentElement;
    if (wasParent) {
      const i = wasParent.children.indexOf(n);
      if (i >= 0) wasParent.children.splice(i, 1);
    }
    n.parentElement = this;
    n.isConnected = this.isConnected;
    const ri = ref ? this.children.indexOf(ref) : -1;
    if (ri >= 0) this.children.splice(ri, 0, n); else this.children.push(n);
    const self = n as unknown as { connectedCallback?: () => void; _didConnect?: boolean };
    if (this.isConnected && !wasParent && !self._didConnect && self.connectedCallback) {
      self._didConnect = true;
      self.connectedCallback();
    }
    return n;
  }
  remove(): void {
    if (!this.parentElement) return;
    const i = this.parentElement.children.indexOf(this);
    if (i >= 0) this.parentElement.children.splice(i, 1);
    this.parentElement = null;
    this.isConnected = false;
  }
  contains(n: unknown): boolean { return n === this || this.children.some((c) => c.contains(n)); }
  closest(sel: string): FakeEl | null {
    for (let c: FakeEl | null = this; c; c = c.parentElement) {
      if (sel === 'imp-shell' && c.tagName === 'IMP-SHELL') return c;
      if (sel === '[hidden]' && c.hidden) return c;
    }
    return null;
  }
  querySelector(sel: string): FakeEl | null {
    if (sel === ':scope > [data-slot="bottombar"]') return this.children.find((c) => c.dataset['slot'] === 'bottombar') ?? null;
    if (sel === ':scope > [data-slot="topbar"]') return this.children.find((c) => c.dataset['slot'] === 'topbar') ?? null;
    return null;
  }
  querySelectorAll(sel?: string): FakeEl[] {
    if (sel !== '[data-key]') return [];
    const out: FakeEl[] = [];
    const walk = (n: FakeEl): void => {
      for (const c of n.children) {
        if (c.dataset['key'] !== undefined) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  getBoundingClientRect(): { top: number; bottom: number; height: number; width: number; left: number; right: number } {
    if (this._autoRect) return this._autoRect();
    return { top: this._rectTop, bottom: this._rectTop + this._rectH, height: this._rectH, width: this.clientWidth, left: 0, right: this.clientWidth };
  }
  dispatchEvent(ev: { type: string; target?: unknown; bubbles?: boolean; detail?: number; _stopped?: boolean; stopPropagation?: () => void; stopImmediatePropagation?: () => void; preventDefault?: () => void }): boolean {
    ev.target ??= this;
    ev.stopPropagation ??= () => { ev._stopped = true; };
    ev.stopImmediatePropagation ??= () => { ev._stopped = true; };
    ev.preventDefault ??= () => {};
    let cur: FakeEl | null = this;
    while (cur) {
      cur.emitLocal(ev);
      if (!ev.bubbles || ev._stopped) break;
      cur = cur.parentElement;
    }
    return true;
  }
  focus(): void {}
  getAnimations(): unknown[] { return []; }
}

class FakeDoc extends FakeTarget {
  documentElement!: FakeEl;
  body!: FakeEl;
  activeElement: FakeEl | null = null;
  hidden = false;
  defaultView: FakeWin;
  registry = new Map<string, new () => FakeEl>();
  constructor(win: FakeWin) {
    super();
    this.defaultView = win;
    this.documentElement = new FakeEl(this, 'HTML');
    this.body = new FakeEl(this, 'BODY');
    this.documentElement.appendChild(this.body);
  }
  createElement(tag: string): FakeEl {
    const Ctor = this.registry.get(tag.toLowerCase());
    if (Ctor) {
      const el = new Ctor();
      el.tagName = tag.toUpperCase();
      return el;
    }
    return new FakeEl(this, tag);
  }
  querySelector(): null { return null; }
}

class FakeWin extends FakeTarget {
  innerWidth = 1280;
  innerHeight = 800;
  visualViewport: (FakeTarget & { height: number; offsetTop: number; scale: number; width: number }) | null = null;
  matchMedia(): { matches: boolean } { return { matches: false }; }
  getComputedStyle(el: FakeEl): Record<string, unknown> {
    return {
      paddingTop: `${el._padTop}px`,
      paddingBottom: `${el._padBot}px`,
      transitionDuration: '0s',
      transitionDelay: '0s',
      animationDuration: '0s',
      animationDelay: '0s',
      getPropertyValue: (k: string) => el.style[k] ?? '',
    };
  }
}

let activeDoc: FakeDoc | null = null;
let modSeq = 0;

async function withFakeDom<R>(fn: (env: {
  doc: FakeDoc;
  win: FakeWin;
  mos: Set<FakeMo>;
  ros: Set<FakeRo>;
  emitMo: (rec: MoRec) => void;
  flushMo: () => void;
  flushRaf: () => void;
  helpers: Record<string, unknown>;
  ImpScroll: new () => FakeEl & Record<string, unknown>;
  ImpFeed: new () => FakeEl & Record<string, unknown>;
}) => Promise<R> | R): Promise<R> {
  const tag = `t447_${++modSeq}`;
  const omniStub = `data:text/javascript,${encodeURIComponent(`
    export function emitImp(el, name, detail) { el.dispatchEvent(new CustomEvent(name, { bubbles: true, composed: true, detail })); }
    export function isImeComposing() { return false; }
    export function makeEl(doc, tag, cls, part, text) {
      const el = doc.createElement(tag);
      if (cls) el.className = cls;
      if (part) el.dataset.part = part;
      if (text !== undefined) el.textContent = text;
      return el;
    }
    export function makeIcon(doc, name) { const el = doc.createElement('span'); el.dataset.icon = name; return el; }
    export function upgradeProps() {}
  `)}`;
  const noopStub = `data:text/javascript,${encodeURIComponent('export function defineIcon() {} export function defineMessage() {}')}`;
  const hook = registerHooks({
    resolve(specifier, context, nextResolve) {
      if (specifier.startsWith('../core/') && context.parentURL?.includes('/clients/web/components/')) {
        return nextResolve(pathToFileURL(join(CORE_DIST, `${specifier.slice(8).replace(/\.js$/, '')}.js`)).href, context);
      }
      if (context.parentURL?.includes('/clients/web/components/dist/')) {
        if (specifier === './omnibox.js') return { url: omniStub, shortCircuit: true };
        if (specifier === './icon.js' || specifier === './message.js') return { url: noopStub, shortCircuit: true };
        if (specifier === './scroll.js' || specifier === './scroll_helpers.js') {
          return nextResolve(`${pathToFileURL(join(COMP_DIST, specifier.slice(2))).href}?${tag}`, context);
        }
      }
      return nextResolve(specifier, context);
    },
  });

  const win = new FakeWin();
  const doc = new FakeDoc(win);
  activeDoc = doc;
  const mos = new Set<FakeMo>();
  const ros = new Set<FakeRo>();
  const rafs = new Map<number, () => void>();
  let rafId = 0;

  class LocalMo {
    readonly cb: (ms: MoRec[]) => void;
    obs: MoObs[] = [];
    queue: MoRec[] = [];
    constructor(cb: (ms: MoRec[]) => void) { this.cb = cb; }
    observe(target: FakeEl, opts: MutationObserverInit = {}): void {
      this.obs.push({ target, opts });
      mos.add(this);
    }
    disconnect(): void { this.obs = []; this.queue = []; mos.delete(this); }
    takeRecords(): MoRec[] { const out = this.queue; this.queue = []; return out; }
    matches(rec: MoRec): boolean {
      for (const { target, opts } of this.obs) {
        const hit = rec.target === target || (Boolean(opts.subtree) && target.contains(rec.target));
        if (!hit) continue;
        if (rec.type === 'childList' && opts.childList) return true;
        if (rec.type === 'characterData' && opts.characterData) return true;
        if (rec.type === 'attributes' && opts.attributes) {
          if (!opts.attributeFilter || (rec.attributeName && opts.attributeFilter.includes(rec.attributeName))) return true;
        }
      }
      return false;
    }
  }

  class LocalRo {
    readonly cb: (es: RoEntry[]) => void;
    targets = new Set<FakeEl>();
    constructor(cb: (es: RoEntry[]) => void) { this.cb = cb; }
    observe(t: FakeEl): void { this.targets.add(t); ros.add(this); }
    unobserve(t: FakeEl): void { this.targets.delete(t); }
    disconnect(): void { this.targets.clear(); ros.delete(this); }
  }

  const emitMo = (rec: MoRec): void => {
    for (const m of mos) if (m.matches(rec)) m.queue.push(rec);
  };
  const flushMo = (): void => {
    for (const m of [...mos]) {
      if (!m.queue.length) continue;
      const batch = m.takeRecords();
      m.cb(batch);
    }
  };
  const flushRaf = (): void => {
    const entries = [...rafs.entries()];
    rafs.clear();
    for (const [, cb] of entries) cb();
  };

  const g = globalThis as Record<string, unknown>;
  const keys = ['Element', 'HTMLElement', 'CustomEvent', 'MutationObserver', 'ResizeObserver', 'requestAnimationFrame', 'cancelAnimationFrame'];
  const saved = new Map<string, unknown>(keys.map((k) => [k, g[k]]));
  g['Element'] = FakeEl;
  g['HTMLElement'] = FakeEl;
  g['CustomEvent'] = class {
    type: string; bubbles: boolean; detail: unknown;
    constructor(type: string, init?: { bubbles?: boolean; detail?: unknown }) {
      this.type = type; this.bubbles = Boolean(init?.bubbles); this.detail = init?.detail;
    }
  };
  g['MutationObserver'] = LocalMo;
  g['ResizeObserver'] = LocalRo;
  g['requestAnimationFrame'] = (cb: () => void): number => { const id = ++rafId; rafs.set(id, cb); return id; };
  g['cancelAnimationFrame'] = (id: number): void => { rafs.delete(id); };

  try {
    const helpers = await import(`${pathToFileURL(join(COMP_DIST, 'scroll_helpers.js')).href}?${tag}`) as Record<string, unknown>;
    const scrollMod = await import(`${pathToFileURL(join(COMP_DIST, 'scroll.js')).href}?${tag}`) as { ImpScroll: new () => FakeEl & Record<string, unknown> };
    const feedMod = await import(`${pathToFileURL(join(COMP_DIST, 'feed.js')).href}?${tag}`) as { ImpFeed: new () => FakeEl & Record<string, unknown> };
    doc.registry.set('imp-scroll', scrollMod.ImpScroll);
    doc.registry.set('imp-feed', feedMod.ImpFeed);
    return await fn({ doc, win, mos, ros, emitMo, flushMo, flushRaf, helpers, ImpScroll: scrollMod.ImpScroll, ImpFeed: feedMod.ImpFeed });
  } finally {
    activeDoc = null;
    hook.deregister();
    for (const [k, v] of saved) { if (v === undefined) delete g[k]; else g[k] = v; }
  }
}

interface FakeMo {
  readonly cb: (ms: MoRec[]) => void;
  queue: MoRec[];
  takeRecords(): MoRec[];
  matches(rec: MoRec): boolean;
}
interface FakeRo {
  readonly cb: (es: RoEntry[]) => void;
  targets: Set<FakeEl>;
}

describe('task-447: shared <imp-scroll> & <imp-feed> bottom-pin invariants', () => {
  it('rebaseKeyboardScroll ignores sibling-bar height changes on focused mobile while preserving real KB dismiss', async () => {
    await withFakeDom(({ doc, win, helpers }) => {
      const attach = helpers['attachKeyboardScrollAnchor'] as (el: FakeEl, opts: Record<string, unknown>) => { dispose(): void };
      const sync = helpers['syncKeyboardScroll'] as (el: FakeEl) => boolean;
      const rebase = helpers['rebaseKeyboardScroll'] as ((el: FakeEl) => void) | undefined;
      assert.equal(typeof rebase, 'function', 'rebaseKeyboardScroll must be exported from scroll_helpers');

      win.innerWidth = 375;
      win.innerHeight = 812;
      const vv = Object.assign(new FakeTarget(), { height: 812, offsetTop: 0, scale: 1, width: 375 });
      win.visualViewport = vv;
      const inp = new FakeEl(doc, 'TEXTAREA');
      doc.activeElement = inp;

      const sc = new FakeEl(doc, 'DIV');
      sc._ch = 812; sc._sh = 3689; sc._top = 2777; // scrolled up 100px
      doc.body.appendChild(sc);
      const ac = new AbortController();
      attach(sc, { signal: ac.signal, manual: true });

      // Sibling activityBar opens (ch 812 -> 670, reserve 101 -> 0 so sh 3689 -> 3588): rebase keeps top=2777.
      sc._ch = 670; sc._sh = 3588;
      rebase!(sc);
      assert.equal(sync(sc), false);
      assert.equal(sc._top, 2777, 'scrolled-up reader must not drift or snap to bottom on activityBar show');

      // Real virtual keyboard opens (300px) -> shifts bottom edge by +300px (2777 -> 3077).
      vv.height = 512; sc._ch = 370;
      assert.equal(sync(sc), true);
      assert.equal(sc._top, 3077);

      // ActivityBar hides while KB is open (ch 370 -> 512, sh 3588 -> 3689): rebase preserves kbShrink=300.
      sc._ch = 512; sc._sh = 3689;
      rebase!(sc);
      assert.equal(sync(sc), false);
      assert.equal(sc._top, 3077);

      // Real virtual keyboard dismisses (512 -> 812) -> restores exact 2777.
      doc.activeElement = null;
      vv.height = 812; sc._ch = 812;
      assert.equal(sync(sc), true);
      assert.equal(sc._top, 2777);
      ac.abort();
      assert.equal(doc.listenerCount(), 0);
    });
  });

  it('ImpScroll suppresses shrink-clamp loadMore, recovers same-tick layout clamps, and honors user/explicit/scrollIntoView scroll-up', async () => {
    await withFakeDom(async ({ doc, mos, ros, emitMo, flushMo, flushRaf, ImpScroll }) => {
      const shell = new FakeEl(doc, 'IMP-SHELL');
      const main = new FakeEl(doc, 'DIV');
      const bot = new FakeEl(doc, 'DIV');
      bot.dataset['slot'] = 'bottombar';
      shell.append(main, bot);
      doc.body.appendChild(shell);

      const sc = new ImpScroll() as FakeEl & {
        atBottom: { peek(): boolean };
        onLoadMore: (() => void) | null;
        scrollToBottom(): void;
        disconnectedCallback(): void;
      };
      sc.tagName = 'IMP-SCROLL';
      sc.setAttribute('pin', 'bottom');
      sc.setAttribute('load-dir', 'start');
      sc.setAttribute('has-more', '');
      sc._ch = 400; sc._sh = 462;
      let loadMoreCalls = 0;
      sc.onLoadMore = () => { loadMoreCalls++; };
      const log = new FakeEl(doc, 'DIV');
      const row = new FakeEl(doc, 'DIV');
      log.appendChild(row);
      sc.appendChild(log);
      main.appendChild(sc);
      assert.equal(sc._top, 62);
      assert.equal(sc.atBottom.peek(), true);

      // 1. Short feed shrink clamp (462 -> 400, top 62 -> 0, dist 0) must NOT fire loadMore.
      sc._sh = 400; sc.clampTop();
      emitMo({ type: 'attributes', target: main, attributeName: 'style', addedNodes: [] });
      sc.dispatchEvent({ type: 'scroll' });
      await Promise.resolve();
      assert.equal(loadMoreCalls, 0, 'pinned shrink clamp into top 64px must not trigger loadMore');
      assert.equal(sc.atBottom.peek(), true);

      // 2. Same-tick ancestor style shrink-clamp-grow (1400 -> 1300 -> 1400) recovers in MO microtask.
      sc._sh = 1400; sc.scrollToBottom();
      assert.equal(sc._top, 1000);
      const writesBefore = sc._topWrites;
      sc.scrollToBottom();
      assert.equal(sc._topWrites, writesBefore, 'scrollToBottom skips redundant write when already at bottom');

      sc._sh = 1300; sc.clampTop();
      emitMo({ type: 'attributes', target: main, attributeName: 'style', addedNodes: [] });
      sc._sh = 1400;
      emitMo({ type: 'attributes', target: main, attributeName: 'style', addedNodes: [] });
      flushMo();
      assert.equal(sc._top, 1000, 'ancestor shrink-grow clamp must restore bottom before rAF');
      assert.equal(sc.atBottom.peek(), true);

      // 3. Same-tick bottombar DOM mutation clamping clientHeight (400 -> 500 -> 400) recovers in MO microtask.
      sc._ch = 500; sc.clampTop();
      emitMo({ type: 'childList', target: bot, addedNodes: [new FakeEl(doc, 'SPAN')] });
      sc._ch = 400;
      flushMo();
      assert.equal(sc._top, 1000, 'bottombar reflow clamp must restore bottom before rAF');
      assert.equal(sc.atBottom.peek(), true);

      // 4. Explicit sc.scrollTop = 500 + childList mutation before scroll event stays unpinned (no snap-back).
      sc.scrollTop = 500;
      sc._sh = 1500;
      emitMo({ type: 'childList', target: log, addedNodes: [new FakeEl(doc, 'DIV')] });
      flushMo();
      flushRaf();
      assert.equal(sc._top, 500, 'explicit scroll-up must not be snapped back by _onMutate/_followRaf');
      assert.equal(sc.atBottom.peek(), false);

      // 5. Wheel scroll-up during streaming _onMutate / _followRaf stays unpinned.
      sc.scrollToBottom();
      assert.equal(sc._top, 1100);
      sc._sh = 1540;
      emitMo({ type: 'childList', target: log, addedNodes: [new FakeEl(doc, 'DIV')] });
      flushMo(); // schedules _followRaf
      assert.equal(sc._top, 1140);
      sc.dispatchEvent({ type: 'wheel', deltaY: -120 } as unknown as { type: string });
      sc._top = 980; // compositor scrolled up before scroll event
      flushRaf();
      assert.equal(sc._top, 980, 'wheel scroll-up must not be snapped back by _followRaf');
      assert.equal(sc.atBottom.peek(), false);

      // 6. Unmutated upward scroll (e.g. child.scrollIntoView) unpins cleanly without snapping back.
      sc.scrollToBottom();
      sc.dispatchEvent({ type: 'scrollend' });
      sc._top = 600;
      sc.dispatchEvent({ type: 'scroll' });
      assert.equal(sc._top, 600);
      assert.equal(sc.atBottom.peek(), false);

      // 7. Genuine scroll-up into top 64px still triggers loadMore.
      sc.scrollTop = 20;
      sc.dispatchEvent({ type: 'scroll' });
      await Promise.resolve();
      assert.equal(loadMoreCalls, 1);

      // 8. Disconnect leaks 0 listeners, MOs, or ROs.
      sc.disconnectedCallback();
      assert.equal(mos.size, 0);
      assert.equal(ros.size, 0);
      assert.equal(sc.listenerCount(), 0);
      assert.equal(shell.listenerCount(), 0);
      assert.equal(doc.listenerCount(), 0);
    });
  });

  it('ImpFeed keeps bottom-pin across log shrink-grow, safe-rect shrink, unread divider, tall reply & padded scrollToItem', async () => {
    await withFakeDom(async ({ doc, ros, emitMo, ImpFeed }) => {
      const shell = new FakeEl(doc, 'IMP-SHELL');
      const main = new FakeEl(doc, 'DIV');
      shell.appendChild(main);
      doc.body.appendChild(shell);

      type Item = { id: string; h: number };
      const feed = new ImpFeed() as FakeEl & {
        items: Item[];
        pin: string;
        unreadAfterKey: string | null;
        renderItem: (it: Item) => FakeEl;
        pinned: { peek(): boolean };
        unreadCount: { peek(): number };
        scrollerElement: FakeEl & { atBottom: { peek(): boolean }; scrollToBottom(): void; disconnectedCallback(): void };
        jumpToLatest(): void;
        scrollToItem(k: string | number, opts?: { align?: string }): boolean;
        onLoadOlder: (() => Promise<void>) | null;
        loadOlder(): Promise<void>;
        disconnectedCallback(): void;
      };
      feed.tagName = 'IMP-FEED';
      feed.renderItem = (it) => {
        const el = new FakeEl(doc, 'ARTICLE');
        el._rectH = it.h;
        return el;
      };
      main.appendChild(feed);
      const sc = feed.scrollerElement;
      const log = sc.children.find((c) => c.dataset['part'] === 'log')!;
      sc._ch = 400;
      sc._autoRect = () => ({ top: 0, bottom: sc._ch, height: sc._ch, width: 400, left: 0, right: 400 });
      log._padTop = 4;
      log._padBot = 140;
      const childH = (c: FakeEl): number => {
        if (c.dataset['part'] === 'spacer-top' || c.dataset['part'] === 'spacer-bottom') {
          return Number.parseFloat(c.style['blockSize'] ?? '0') || 0;
        }
        if (c.dataset['part'] === 'unread-divider') return 24;
        return c.children[0]?._rectH ?? 72;
      };
      sc._autoSh = () => {
        let sum = log._padTop + log._padBot;
        for (const c of log.children) sum += childH(c);
        return sum;
      };
      const origInsert = log.insertBefore.bind(log);
      log.insertBefore = (n: FakeEl, ref: FakeEl | null) => {
        n._autoRect = () => {
          let y = log._padTop;
          for (const c of log.children) {
            if (c === n) break;
            y += childH(c);
          }
          const h = childH(n);
          return { top: y - sc._top, bottom: y + h - sc._top, height: h, width: 400, left: 0, right: 400 };
        };
        return origInsert(n, ref);
      };
      const fireFeedRo = (targets: FakeEl[]): void => {
        for (const ro of [...ros]) {
          const hits = targets.filter((t) => ro.targets.has(t));
          if (!hits.length) continue;
          ro.cb(hits.map((t) => ({
            target: t,
            borderBoxSize: [{ inlineSize: 400, blockSize: t === log ? sc.scrollHeight : t === sc ? sc._ch : childH(t) }],
            contentBoxSize: [{ inlineSize: 400, blockSize: t === sc ? sc._ch : 100 }],
          })));
        }
      };

      const base: Item[] = Array.from({ length: 20 }, (_, i) => ({ id: `m${i}`, h: 60 }));
      feed.items = base;
      const dist = (): number => sc.scrollHeight - sc.clientHeight - sc.scrollTop;
      assert.equal(dist(), 0);
      assert.equal(feed.pinned.peek(), true);

      // T1: log shrinks (140 -> 60), RO fires at dist=0, then grows (60 -> 100) before scroll event.
      log._padBot = 60; sc.clampTop();
      fireFeedRo([log]);
      log._padBot = 100;
      sc.dispatchEvent({ type: 'scroll' });
      assert.equal(feed.pinned.peek(), true, 'T1: log shrink-RO-grow must not drop feed pin');
      assert.equal(sc.atBottom.peek(), true, 'T1: log shrink-RO-grow must not drop scroller pin');
      fireFeedRo([log]);
      assert.equal(dist(), 0);

      // T2: imp-safe-rect-change shrinks reserve (100 -> 20), then row grows 50px before scroll event.
      log._padBot = 20; sc.clampTop();
      shell.dispatchEvent({ type: 'imp-safe-rect-change', bubbles: true });
      const lastWrap = log.children.find((c) => c.dataset['key'] === 'm19')!;
      lastWrap.children[0]!._rectH = 110;
      sc.dispatchEvent({ type: 'scroll' });
      assert.equal(feed.pinned.peek(), true, 'T2: safe-rect shrink + row grow must not drop feed pin');
      fireFeedRo([lastWrap, log]);
      assert.equal(dist(), 0);

      // S2: same-tick shrink-clamp-grow + reply append before MO/RO/scroll.
      log._padBot = 140; feed.jumpToLatest();
      log._padBot = 40; sc.clampTop();
      emitMo({ type: 'attributes', target: main, attributeName: 'style', addedNodes: [] });
      log._padBot = 96;
      emitMo({ type: 'attributes', target: main, attributeName: 'style', addedNodes: [] });
      let stbCalls = 0;
      const origStb = sc.scrollToBottom.bind(sc);
      sc.scrollToBottom = () => { stbCalls++; origStb(); };
      feed.items = [...base, { id: 'm20', h: 900 }];
      sc.scrollToBottom = origStb;
      assert.equal(feed.pinned.peek(), true, 'S2: same-tick shrink-grow + reply must stay pinned');
      assert.equal(feed.unreadCount.peek(), 0);
      assert.equal(dist(), 0);
      assert.equal(stbCalls, 1, '_flushBottom should issue a single scrollToBottom write for a tall reply');

      // S8: unread-after-key toggle while pinned stays at dist=0 synchronously.
      feed.unreadAfterKey = 'm19';
      assert.equal(dist(), 0, 'S8: inserting unread divider while pinned stays flush at bottom');
      feed.unreadAfterKey = null;
      assert.equal(dist(), 0);

      // E4: scrollToItem(last, { align: 'end' | 'start' }) clears paddingTop + paddingBottom + divider.
      log._padTop = 44; log._padBot = 101;
      feed.unreadAfterKey = 'm19';
      feed.scrollToItem('m20', { align: 'end' });
      assert.equal(dist(), 0, 'E4: scrollToItem(last, end) must reach true bottom including reserve padding');
      assert.equal(feed.pinned.peek(), true);
      feed.items = [...feed.items, { id: 'm21', h: 50 }];
      feed.scrollToItem('m21', { align: 'start' });
      assert.equal(dist(), 0, 'E4: scrollToItem(short last, start) must clamp to true bottom');
      assert.equal(feed.pinned.peek(), true);

      // Sync explicit scroll-up before append (no scroll event yet) unpins, stays anchored,
      // and exposes a clickable (non-inert, non-closed) Jump to latest pill even while P1 effects are deferred.
      const { setEffectScheduler } = await import(pathToFileURL(join(CORE_DIST, 'reactive.js')).href) as {
        setEffectScheduler: (s: { schedule(e: { lane: string; disposed: boolean; run(): void }): void } | null) => unknown;
      };
      const jumpWrap = feed.children.find((c) => c.dataset['part'] === 'jump-wrap')!;
      const jumpBtn = jumpWrap.children.find((c) => c.dataset['part'] === 'jump')!;
      const deferredP1: Array<{ disposed: boolean; run(): void }> = [];
      const prevSched = setEffectScheduler({
        schedule(e) { if (e.lane === 'P0') e.run(); else deferredP1.push(e); },
      });
      try {
        sc.scrollTop = 200;
        feed.items = [...feed.items, { id: 'm22', h: 120 }];
        assert.equal(feed.pinned.peek(), false);
        assert.equal(sc.scrollTop, 200);
        assert.equal(feed.unreadCount.peek(), 1);
        assert.equal(jumpBtn.hidden, false);
        assert.equal(jumpBtn.inert, false, 'jump pill must not stay inert while P1 effects are queued');
        assert.notEqual(jumpBtn.dataset['state'], 'closed', 'jump pill presence must open synchronously on P0');
        jumpBtn.dispatchEvent({ type: 'click', detail: 0, bubbles: true });
        assert.equal(feed.pinned.peek(), true, 'clicking jump pill must re-pin immediately before P1 flush');
        assert.equal(dist(), 0);
        assert.equal(jumpBtn.hidden, true);
        assert.equal(jumpBtn.inert, true);
      } finally {
        setEffectScheduler(prevSched as null);
        for (const e of deferredP1) if (!e.disposed) e.run();
      }
      sc.scrollTop = 200;
      sc.dispatchEvent({ type: 'scroll' });
      assert.equal(feed.pinned.peek(), false);

      // Re-pinning while loadOlder is in flight must not yank scrollTop back up on settle
      // (both hasMore=false direct path and hasMore=true ImpScroll.loadMore() path, incl. active intent).
      // Use 12 items (measured upfront) so the captured start anchor stays mounted at bottom
      // and scrolling back down does not inflate spacer-top and mask a missing _moreAnchored.
      log._padTop = 0; log._padBot = 0;
      feed.unreadAfterKey = null;
      feed.items = Array.from({ length: 12 }, (_, i) => ({ id: `lo${i}`, h: 60 }));
      const runRepinLoadOlder = async (hasMore: boolean, withIntent: boolean): Promise<void> => {
        if (hasMore) (feed as unknown as { hasMore: boolean }).hasMore = true;
        sc.scrollTop = 100;
        sc.dispatchEvent({ type: 'scroll' });
        fireFeedRo(log.children.filter((c) => c.dataset['key'] !== undefined));
        assert.equal(feed.pinned.peek(), false);
        let resolveOlder!: () => void;
        feed.onLoadOlder = () => new Promise<void>((r) => { resolveOlder = r; });
        const olderP = feed.loadOlder();
        await Promise.resolve();
        await Promise.resolve();
        const botTop = sc._rawSh() - sc.clientHeight;
        sc.scrollTop = botTop;
        sc.dispatchEvent({ type: 'scroll' });
        assert.equal(dist(), 0, 'manual scroll back to bottom must reach exact bottom before settle');
        fireFeedRo([log]);
        assert.equal(feed.pinned.peek(), true);
        if (withIntent) sc.dispatchEvent({ type: 'wheel', deltaY: -1 } as unknown as { type: string });
        const writes: number[] = [];
        sc._topLog = writes;
        resolveOlder();
        await olderP;
        sc._topLog = null;
        assert.ok(
          writes.every((t) => Math.abs(t - botTop) <= 1),
          `hasMore=${hasMore} intent=${withIntent}: intermediate loadOlder yank writes=${JSON.stringify(writes)} bot=${botTop}`,
        );
        assert.equal(dist(), 0, `hasMore=${hasMore} intent=${withIntent}: loadOlder settle must stay at bottom`);
        assert.equal(feed.pinned.peek(), true);
        assert.equal(sc.atBottom.peek(), true, `hasMore=${hasMore} intent=${withIntent}: scroller must stay atBottom`);
      };
      await runRepinLoadOlder(false, false);
      await runRepinLoadOlder(true, false);
      await runRepinLoadOlder(true, true);

      feed.disconnectedCallback();
      sc.disconnectedCallback();
    });
  });

  it('preserves resting/incremental <=24px scroll-up, reconciles unflushed <=24px growth, and bounds explicit intent', async () => {
    await withFakeDom(async ({ doc, emitMo, flushMo, helpers, ImpScroll }) => {
      const hasIntent = helpers['hasScrollIntent'] as (el: FakeEl) => boolean;
      const shell = new FakeEl(doc, 'IMP-SHELL');
      const topbar = new FakeEl(doc, 'DIV');
      topbar.dataset['slot'] = 'topbar';
      const tbLabel = new FakeEl(doc, 'SPAN');
      topbar.appendChild(tbLabel);
      const main = new FakeEl(doc, 'DIV');
      const bot = new FakeEl(doc, 'DIV');
      bot.dataset['slot'] = 'bottombar';
      shell.append(topbar, main, bot);
      doc.body.appendChild(shell);

      const sc = new ImpScroll() as FakeEl & {
        pin: string;
        atBottom: { peek(): boolean };
        scrollToBottom(): void;
        disconnectedCallback(): void;
      };
      sc.tagName = 'IMP-SCROLL';
      sc.setAttribute('pin', 'bottom');
      sc._ch = 400; sc._sh = 1400;
      const log = new FakeEl(doc, 'DIV');
      const row = new FakeEl(doc, 'DIV');
      log.appendChild(row);
      sc.appendChild(log);
      main.appendChild(sc);
      assert.equal(sc._top, 1000);

      // P1-1a: resting dist=10px (both before and after scrollend) is not snapped back by unrelated mutations.
      sc.scrollTop = 990;
      sc.dispatchEvent({ type: 'scroll' });
      emitMo({ type: 'childList', target: tbLabel, addedNodes: [new FakeEl(doc, 'SPAN')] });
      emitMo({ type: 'attributes', target: row, attributeName: 'style', addedNodes: [] });
      flushMo();
      assert.equal(sc._top, 990, 'dist=10px with active intent must not snap back');
      sc.dispatchEvent({ type: 'scrollend' });
      assert.equal(hasIntent(sc), false);
      emitMo({ type: 'childList', target: topbar, addedNodes: [new FakeEl(doc, 'SPAN')] });
      emitMo({ type: 'attributes', target: row, attributeName: 'style', addedNodes: [] });
      emitMo({ type: 'characterData', target: row, addedNodes: [] });
      flushMo();
      assert.equal(sc._top, 990, 'resting dist=10px on unchanged geometry must not snap back');

      // P1-1b: incremental 12px wheel steps interleaved with style/topbar mutations unpin cleanly.
      sc.scrollToBottom();
      for (let i = 1; i <= 3; i++) {
        sc.dispatchEvent({ type: 'wheel', deltaY: -12 } as unknown as { type: string });
        sc._top -= 12;
        sc.dispatchEvent({ type: 'scroll' });
        emitMo({ type: 'attributes', target: row, attributeName: 'style', addedNodes: [] });
        emitMo({ type: 'childList', target: tbLabel, addedNodes: [new FakeEl(doc, 'SPAN')] });
        flushMo();
        assert.equal(sc._top, 1000 - i * 12, `step ${i} must not snap back`);
      }
      assert.equal(sc.atBottom.peek(), false, '3x12px incremental scroll-up must unpin');

      // P1-1c: genuine unflushed <=24px growth followed by a stale scroll event still reconciles to bottom.
      sc.scrollToBottom();
      sc._sh = 1416;
      sc.dispatchEvent({ type: 'scroll' });
      shell.dispatchEvent({ type: 'imp-safe-rect-change', bubbles: true });
      assert.equal(sc._top, 1016, 'unflushed 16px growth must still reconcile after stale scroll event');

      // P1-1d: same-tick <=24px shrink-clamp-grow while pinned at dist=0 still restores bottom.
      sc._sh = 1401; sc.clampTop();
      emitMo({ type: 'attributes', target: main, attributeName: 'style', addedNodes: [] });
      sc._sh = 1416;
      flushMo();
      assert.equal(sc._top, 1016, 'same-tick 15px shrink-clamp-grow must still restore bottom');

      // P1-2: childList-only mutation inside el reads scrollHeight once (no duplicate onLayout read).
      sc._sh = 1460;
      emitMo({ type: 'childList', target: row, addedNodes: [new FakeEl(doc, 'SPAN')] });
      sc._shReads = 0;
      flushMo();
      assert.equal(sc._top, 1060);
      assert.equal(sc._shReads, 1, 'childList on el must not trigger duplicate scrollHeight read');

      // P1-4: no-op, downward, horizontal, and cur=0 negative calls never latch intent.
      sc.scrollToBottom();
      sc.scrollTo({ top: sc._rawSh() });
      assert.equal(hasIntent(sc), false, 'downward/no-op scrollTo(opts) must not mark intent');
      sc.scrollTo(0, sc._rawSh());
      assert.equal(hasIntent(sc), false, 'downward/no-op scrollTo(x, y) must not mark intent');
      sc.scrollTo({ left: 40 });
      assert.equal(hasIntent(sc), false, 'horizontal scrollTo must not mark intent');
      sc.scrollBy({ top: 50 });
      sc.scrollBy(10, 0);
      sc.scrollBy({ left: -20 });
      assert.equal(hasIntent(sc), false, 'downward/horizontal scrollBy must not mark intent');

      sc._sh = 300; sc.scrollToBottom();
      assert.equal(sc._top, 0);
      sc.scrollTop = -1;
      assert.equal(hasIntent(sc), false, 'scrollTop = -1 at cur=0 must not mark intent');
      sc.scrollBy({ top: -10 });
      sc.scrollTo({ top: -5 });
      assert.equal(hasIntent(sc), false, 'negative scrollBy/scrollTo at cur=0 must not mark intent');

      // P1-4: inactive scrollTop write skips getter read and leaves intent false.
      sc._sh = 1400; sc.scrollToBottom();
      sc.pin = 'none';
      sc._topReads = 0;
      sc.scrollTop = 200;
      assert.equal(sc._topReads, 0, 'inactive scrollTop setter must not read scrollTop');
      assert.equal(hasIntent(sc), false);

      // P1-4: upward scrollTo/scrollBy marks intent, clears on setActive(false), and expires without scrollend.
      sc.scrollTop = 1000;
      sc.pin = 'bottom';
      sc.scrollTo({ top: 990 });
      assert.equal(hasIntent(sc), true, 'upward scrollTo must mark intent');
      sc.pin = 'none';
      assert.equal(hasIntent(sc), false, 'setActive(false) must clear explicit intent');
      sc.scrollTop = 1000;
      sc.pin = 'bottom';

      const realNow = Date.now;
      let fakeNow = 1_000_000;
      Date.now = () => fakeNow;
      try {
        sc.scrollBy({ top: -10 });
        assert.equal(hasIntent(sc), true, 'upward scrollBy must mark intent');
        fakeNow += 900;
        assert.equal(hasIntent(sc), false, 'explicit intent must expire without scrollend');
        // Clamp recovery works again after expiry.
        sc._sh = 1300; sc.clampTop();
        emitMo({ type: 'attributes', target: main, attributeName: 'style', addedNodes: [] });
        sc._sh = 1400;
        flushMo();
        assert.equal(sc._top, 1000);
        assert.equal(sc.atBottom.peek(), true);
      } finally {
        Date.now = realNow;
      }

      sc.disconnectedCallback();
    });
  });

  it('ImpFeed keeps pin on same-tick childList/characterData shrink-clamp-grow and guards streaming/_schedWindow', async () => {
    await withFakeDom(async ({ doc, ros, emitMo, flushRaf, ImpFeed }) => {
      type Item = { id: string; h: number };
      const feed = new ImpFeed() as FakeEl & {
        items: Item[];
        streaming: boolean;
        renderItem: (it: Item) => FakeEl;
        pinned: { peek(): boolean };
        unreadCount: { peek(): number };
        scrollerElement: FakeEl & { atBottom: { peek(): boolean }; disconnectedCallback(): void };
        jumpToLatest(): void;
        disconnectedCallback(): void;
      };
      feed.tagName = 'IMP-FEED';
      feed.renderItem = (it) => { const el = new FakeEl(doc, 'ARTICLE'); el._rectH = it.h; return el; };
      doc.body.appendChild(feed);
      const sc = feed.scrollerElement;
      const log = sc.children.find((c) => c.dataset['part'] === 'log')!;
      sc._ch = 400;
      sc._autoRect = () => ({ top: 0, bottom: sc._ch, height: sc._ch, width: 400, left: 0, right: 400 });
      const childH = (c: FakeEl): number =>
        (c.dataset['part'] === 'spacer-top' || c.dataset['part'] === 'spacer-bottom')
          ? (Number.parseFloat(c.style['blockSize'] ?? '0') || 0)
          : (c.children[0]?._rectH ?? 72);
      sc._autoSh = () => log.children.reduce((s, c) => s + childH(c), 0);
      const origInsert = log.insertBefore.bind(log);
      log.insertBefore = (n: FakeEl, ref: FakeEl | null) => {
        n._autoRect = () => {
          let y = 0;
          for (const c of log.children) { if (c === n) break; y += childH(c); }
          const h = childH(n);
          return { top: y - sc._top, bottom: y + h - sc._top, height: h, width: 400, left: 0, right: 0 };
        };
        return origInsert(n, ref);
      };
      const dist = (): number => sc._rawSh() - sc.clientHeight - sc._top;

      // P1-2: same-tick childList & characterData shrink-reflow-grow + feed.items append.
      const base: Item[] = Array.from({ length: 20 }, (_, i) => ({ id: `c${i}`, h: 60 }));
      feed.items = base;
      for (const [kind, nextId] of [['childList', 'c20'], ['characterData', 'c21']] as const) {
        const lastArt = log.children.find((c) => c.dataset['key'] === 'c19')!.children[0]!;
        lastArt._rectH = 20;
        emitMo({ type: kind, target: lastArt, addedNodes: [] });
        sc.clampTop();
        lastArt._rectH = 60;
        emitMo({ type: kind, target: lastArt, addedNodes: kind === 'childList' ? [new FakeEl(doc, 'SPAN')] : [] });
        feed.items = [...feed.items, { id: nextId, h: 60 }];
        assert.equal(feed.pinned.peek(), true, `${kind} shrink-clamp-grow + append must stay pinned`);
        assert.equal(sc.atBottom.peek(), true);
        assert.equal(feed.unreadCount.peek(), 0);
        assert.equal(dist(), 0);
      }

      // P2-1a: sync scroll-up before streaming=true + items append must not snap back.
      sc.scrollTop = 200;
      feed.streaming = true;
      feed.items = [...feed.items, { id: 'c22', h: 60 }];
      assert.equal(sc._top, 200, 'streaming=true must not snap back pending user scroll-up');
      assert.equal(feed.pinned.peek(), false);
      assert.equal(feed.unreadCount.peek(), 1);
      feed.streaming = false;

      // P2-1b: _schedWindow() rAF must _syncPin() before _flushBottom().
      sc.scrollTop = 0;
      sc.dispatchEvent({ type: 'scroll' });
      sc._ch = 700;
      for (const ro of [...ros]) {
        if (ro.targets.has(sc)) ro.cb([{ target: sc, borderBoxSize: [{ inlineSize: 400, blockSize: 700 }] }]);
      }
      // Move back to bottom so feed re-pins while _winRaf is pending, then sync scroll-up before rAF.
      sc._ch = 400;
      sc.scrollTop = sc._rawSh() - sc._ch;
      (feed as unknown as { _setPinned(v: boolean): void })._setPinned(true);
      sc.scrollTop = 200;
      flushRaf();
      assert.equal(sc._top, 200, '_schedWindow must not snap back pending user scroll-up');
      assert.equal(feed.pinned.peek(), false);

      feed.disconnectedCallback();
      sc.disconnectedCallback();
    });
  });

  it('task-487: active touch pull-down inside <=24px never snaps back on RO/MO/append/update/divider/streaming, touch pointercancel keeps hold, and plain tap reconciles', async () => {
    await withFakeDom(async ({ doc, ros, emitMo, flushMo, flushRaf, helpers, ImpScroll, ImpFeed }) => {
      const hasIntent = helpers['hasScrollIntent'] as (el: FakeEl) => boolean;
      const shell = new FakeEl(doc, 'IMP-SHELL');
      const main = new FakeEl(doc, 'DIV');
      shell.appendChild(main);
      doc.body.appendChild(shell);

      // 1. Standalone <imp-scroll pin="bottom">: touchstart + touch pointerdown/pointercancel + pull-down inside <=24px
      //    with concurrent childList growth, attribute change, and imp-safe-rect-change never snaps scrollTop back!
      const sc0 = new ImpScroll() as FakeEl & {
        atBottom: { peek(): boolean };
        scrollToBottom(): void;
        disconnectedCallback(): void;
      };
      sc0.tagName = 'IMP-SCROLL';
      sc0.setAttribute('pin', 'bottom');
      sc0._ch = 400; sc0._sh = 1400;
      const inner0 = new FakeEl(doc, 'DIV');
      sc0.appendChild(inner0);
      main.appendChild(sc0);
      assert.equal(sc0._top, 1000);

      // Browser sequence when tapping scroller padding directly: touchstart -> pointerdown(touch) -> touchmove -> pointercancel!
      sc0.dispatchEvent({ type: 'touchstart', touches: [{ clientX: 180, clientY: 360 }], bubbles: true } as unknown as { type: string });
      sc0.dispatchEvent({ type: 'pointerdown', pointerType: 'touch', button: 0, target: sc0, bubbles: true } as unknown as { type: string });
      doc.emitLocal({ type: 'touchmove', touches: [{ clientX: 180, clientY: 368 }], target: sc0 } as unknown as { type: string });
      doc.emitLocal({ type: 'pointercancel', pointerType: 'touch', target: sc0 } as unknown as { type: string });
      assert.equal(hasIntent(sc0), true, 'touch pointercancel must not clear active touch hold');

      // Pull down 1px then 4px (still <= 24px!) while content grows +40px and safe-rect fires.
      sc0._top = 999; sc0.dispatchEvent({ type: 'scroll' });
      sc0._top = 996; sc0.dispatchEvent({ type: 'scroll' });
      sc0._sh = 1440;
      emitMo({ type: 'childList', target: inner0, addedNodes: [new FakeEl(doc, 'DIV')] });
      flushMo();
      shell.dispatchEvent({ type: 'imp-safe-rect-change', bubbles: true });
      flushRaf();
      assert.equal(sc0._top, 996, 'ImpScroll must not snap back to bottom on childList/safe-rect growth during active pull-down');
      // Continue past 24px -> unpins cleanly with 0 snap-back.
      sc0._top = 960; sc0.dispatchEvent({ type: 'scroll' });
      doc.emitLocal({ type: 'touchend', touches: [] } as unknown as { type: string });
      assert.equal(sc0._top, 960);
      assert.equal(sc0.atBottom.peek(), false);

      // Pure tap (no drag) while content grows defers during finger-down and reconciles to bottom on touchend.
      sc0.scrollToBottom();
      assert.equal(sc0._top, 1040);
      sc0.dispatchEvent({ type: 'touchstart', touches: [{ clientX: 180, clientY: 360 }], bubbles: true } as unknown as { type: string });
      sc0._sh = 1480;
      emitMo({ type: 'childList', target: inner0, addedNodes: [new FakeEl(doc, 'DIV')] });
      flushMo();
      assert.equal(sc0._top, 1040, 'no snap while finger is resting down');
      doc.emitLocal({ type: 'touchend', touches: [] } as unknown as { type: string });
      flushRaf();
      assert.equal(sc0._top, 1080, 'plain tap without drag must reconcile deferred pinned growth on touchend');
      sc0.disconnectedCallback();
      sc0.remove();

      // 2. <imp-feed>: active pull-down inside <=24px with concurrent RO row growth, reserve change,
      //    items append, updateItem, unreadAfterKey, streaming, and _schedWindow rAF never snaps back.
      type Item = { id: string; h: number };
      const feed = new ImpFeed() as FakeEl & {
        items: Item[];
        streaming: boolean;
        unreadAfterKey: string | null;
        renderItem: (it: Item) => FakeEl;
        updateItem(k: string, it: Item): boolean;
        pinned: { peek(): boolean };
        unreadCount: { peek(): number };
        scrollerElement: FakeEl & { atBottom: { peek(): boolean }; disconnectedCallback(): void };
        jumpToLatest(): void;
        disconnectedCallback(): void;
      };
      feed.tagName = 'IMP-FEED';
      feed.renderItem = (it) => { const el = new FakeEl(doc, 'ARTICLE'); el._rectH = it.h; return el; };
      main.appendChild(feed);
      const sc = feed.scrollerElement;
      const log = sc.children.find((c) => c.dataset['part'] === 'log')!;
      sc._ch = 500;
      sc._autoRect = () => ({ top: 0, bottom: sc._ch, height: sc._ch, width: 375, left: 0, right: 375 });
      log._padTop = 4; log._padBot = 8;
      const childH = (c: FakeEl): number => {
        if (c.dataset['part'] === 'spacer-top' || c.dataset['part'] === 'spacer-bottom') {
          return Number.parseFloat(c.style['blockSize'] ?? '0') || 0;
        }
        if (c.dataset['part'] === 'unread-divider') return 24;
        return c.children[0]?._rectH ?? 72;
      };
      sc._autoSh = () => log._padTop + log._padBot + log.children.reduce((s, c) => s + childH(c), 0);
      const origInsert = log.insertBefore.bind(log);
      log.insertBefore = (n: FakeEl, ref: FakeEl | null) => {
        n._autoRect = () => {
          let y = log._padTop;
          for (const c of log.children) { if (c === n) break; y += childH(c); }
          const h = childH(n);
          return { top: y - sc._top, bottom: y + h - sc._top, height: h, width: 375, left: 0, right: 375 };
        };
        return origInsert(n, ref);
      };
      const fireFeedRo = (targets: FakeEl[]): void => {
        for (const ro of [...ros]) {
          const hits = targets.filter((t) => ro.targets.has(t));
          if (!hits.length) continue;
          ro.cb(hits.map((t) => ({
            target: t,
            borderBoxSize: [{ inlineSize: 375, blockSize: t === log ? sc._rawSh() : t === sc ? sc._ch : childH(t) }],
            contentBoxSize: [{ inlineSize: 375, blockSize: t === sc ? sc._ch : 100 }],
          })));
        }
      };

      // Setup with top visible row ~8px clipped so a 10px pull crosses startIndex (28 -> 27) WHILE dist <= 24px!
      feed.items = Array.from({ length: 40 }, (_, i) => ({
        id: `m${i}`,
        h: i < 29 ? 300 : i === 32 ? 24 : 68,
      }));
      const topStart = sc._top;
      assert.equal(sc._rawSh() - sc._ch - sc._top, 0);

      // Start touch drag on bottom row and pull down by 1px, 5px, 9px, 13px (crossing window boundary at ~10px!).
      const lastWrap = log.children.find((c) => c.dataset['key'] === 'm39')!;
      lastWrap.dispatchEvent({ type: 'touchstart', touches: [{ clientX: 180, clientY: 420 }], bubbles: true } as unknown as { type: string });
      doc.emitLocal({ type: 'touchmove', touches: [{ clientX: 180, clientY: 426 }], target: lastWrap } as unknown as { type: string });

      // Sub-1px/1px steps must not let RO snap back on last-row growth or log reserve change.
      sc._top = topStart - 1; sc.dispatchEvent({ type: 'scroll' });
      sc._top = topStart - 5; sc.dispatchEvent({ type: 'scroll' });
      const lastArt = lastWrap.children[0]!;
      lastArt._rectH = 84; // +16px row height mutation (e.g. reaction/activity/status)
      fireFeedRo([lastWrap, log]);
      assert.equal(sc._top, topStart - 5, 'RO row growth during active pull-down inside <=24px must not snap scrollTop back to bottom');
      log._padBot = 92; // +84px --imp-reserve-bottom change
      fireFeedRo([log]);
      assert.equal(sc._top, topStart - 5, 'RO reserve-bottom growth during active pull-down inside <=24px must not snap scrollTop back');
      log._padBot = 8;
      lastArt._rectH = 68;
      fireFeedRo([lastWrap, log]);

      // Now cross the virtualizer upper-window boundary at dist=13px (STILL <= 24px!) mounting unmeasured m27 (300px vs 72px est -> adj=+228px).
      sc._top = topStart - 13;
      const lastYBeforeCross = lastWrap.getBoundingClientRect().top;
      sc.dispatchEvent({ type: 'scroll' });
      const m27Wrap = log.children.find((c) => c.dataset['key'] === 'm27');
      assert.ok(m27Wrap, 'm27 must mount when crossing upper boundary at dist=13px');
      fireFeedRo([m27Wrap!, log]);
      const lastYAfterMeasure = lastWrap.getBoundingClientRect().top;
      assert.ok(
        Math.abs(lastYAfterMeasure - lastYBeforeCross) <= 1,
        `upper-window mount inside <=24px must compensate via adj instead of _flushBottom (lastY ${lastYBeforeCross} -> ${lastYAfterMeasure}, dist=${sc._rawSh() - sc._ch - sc._top})`,
      );
      assert.ok(
        sc._rawSh() - sc._ch - sc._top >= 12,
        `upper-window mount inside <=24px must preserve pulled-down dist (~13px), got ${sc._rawSh() - sc._ch - sc._top}`,
      );

      // Concurrent items append, updateItem, unreadAfterKey, streaming=true during active upward drag must NOT snap back.
      const topBeforeMut = sc._top;
      feed.streaming = true;
      feed.unreadAfterKey = 'm38';
      feed.updateItem('m39', { id: 'm39', h: 90 });
      feed.items = [...feed.items, { id: 'm40', h: 72 }];
      flushRaf();
      assert.equal(sc._top, topBeforeMut, 'streaming/divider/updateItem/append during active pull-down must not snap scrollTop toward bottom');

      // touchcancel after an upward drag preserves upward fling hold instead of snapping back to bottom.
      doc.emitLocal({ type: 'touchcancel', touches: [] } as unknown as { type: string });
      feed.items = [...feed.items, { id: 'm41', h: 72 }];
      flushRaf();
      assert.equal(sc._top, topBeforeMut, 'touchcancel after upward drag must keep fling hold and not snap scrollTop back');

      // Wheel scroll-up inside <=24px followed by concurrent items append must also hold instead of snapping back.
      feed.jumpToLatest();
      const topWheelBase = sc._top;
      sc.dispatchEvent({ type: 'wheel', deltaY: -8, ctrlKey: false } as unknown as { type: string });
      sc._top = topWheelBase - 8;
      sc.dispatchEvent({ type: 'scroll' });
      feed.items = [...feed.items, { id: 'm42', h: 72 }];
      flushRaf();
      assert.equal(sc._top, topWheelBase - 8, 'wheel scroll-up inside <=24px must hold across concurrent items append');

      feed.disconnectedCallback();
      sc.disconnectedCallback();
    });
  });

  it('task-487: KeyboardScrollAnchor skips onPinnedResize during active touch drag so KB dismiss mid-pull-down never snaps back', async () => {
    await withFakeDom(({ doc, win, helpers }) => {
      const attach = helpers['attachKeyboardScrollAnchor'] as (el: FakeEl, opts: Record<string, unknown>) => { dispose(): void };
      const sync = helpers['syncKeyboardScroll'] as (el: FakeEl) => boolean;
      win.innerWidth = 375;
      win.innerHeight = 812;
      const vv = Object.assign(new FakeTarget(), { height: 532, offsetTop: 0, scale: 1, width: 375 });
      win.visualViewport = vv;
      const inp = new FakeEl(doc, 'TEXTAREA');
      doc.activeElement = inp;

      const sc = new FakeEl(doc, 'DIV');
      sc._ch = 416; sc._sh = 3004; sc._top = 2588;
      const row = new FakeEl(doc, 'ARTICLE');
      sc.appendChild(row);
      doc.body.appendChild(sc);

      let pinnedResizes = 0;
      const ac = new AbortController();
      attach(sc, {
        signal: ac.signal,
        manual: true,
        isPinned: () => true,
        onPinnedResize: () => {
          pinnedResizes++;
          sc.scrollTop = Math.max(0, sc._sh - sc._ch);
        },
      });

      // User starts pulling down on row; keyboard blurs and dismisses (ch 416 -> 696 -> 648).
      doc.emitLocal({ type: 'touchstart', touches: [{ clientX: 180, clientY: 380 }], target: row } as unknown as { type: string });
      doc.emitLocal({ type: 'touchmove', touches: [{ clientX: 180, clientY: 392 }], target: row } as unknown as { type: string });
      sc._top = 2305; // browser clamped + user pulled up 3px (dist = 3px)
      doc.activeElement = null;
      vv.height = 812;
      sc._ch = 648; // bottombar restored, ch shrunk 696 -> 648 while still dragging
      sync(sc);
      assert.equal(pinnedResizes, 0, 'onPinnedResize must not fire during active touch drag');
      assert.equal(sc._top, 2305, 'scrollTop must not snap forward to 2356 during active touch drag');

      // Post-release upward fling must still hold off onPinnedResize until scrollend settles.
      doc.emitLocal({ type: 'touchend', touches: [] } as unknown as { type: string });
      sc._ch = 630;
      sync(sc);
      assert.equal(pinnedResizes, 0, 'onPinnedResize must remain held during post-release upward fling');

      // Once scrollend settles, idle pinned resize still fires onPinnedResize.
      doc.emitLocal({ type: 'scrollend', target: sc } as unknown as { type: string });
      sc._ch = 600;
      sync(sc);
      assert.equal(pinnedResizes, 1, 'idle pinned resize after scrollend must still fire onPinnedResize');
      ac.abort();
    });
  });

  it('replaceItems followBottom jumps cleanly from scrolled-up and avoids measuring unchanged rows on pinned append', async () => {
    await withFakeDom(async ({ doc, ros, helpers, ImpFeed }) => {
      const shell = new FakeEl(doc, 'IMP-SHELL');
      const main = new FakeEl(doc, 'DIV');
      shell.appendChild(main);
      doc.body.appendChild(shell);

      type Item = { id: string; h: number; v?: number };
      const feed = new ImpFeed() as FakeEl & {
        items: Item[];
        pin: string;
        unreadAfterKey: string | null;
        readonly mountedCount: number;
        renderItem: (it: Item, idx: number, prev?: FakeEl) => FakeEl;
        pinned: { peek(): boolean };
        unreadCount: { peek(): number };
        scrollerElement: FakeEl & { atBottom: { peek(): boolean }; scrollToBottom(): void; disconnectedCallback(): void };
        replaceItems(next: readonly Item[], opts?: { unreadAfterKey?: string | null; anchorKey?: string | null; followBottom?: boolean }): boolean;
        updateItem(key: string, next: Item): boolean;
        jumpToLatest(): void;
        disconnectedCallback(): void;
      };
      feed.tagName = 'IMP-FEED';
      feed.renderItem = (it, _idx, prev) => {
        const el = prev ?? new FakeEl(doc, 'ARTICLE');
        el._rectH = it.h;
        return el;
      };
      main.appendChild(feed);
      const sc = feed.scrollerElement;
      const log = sc.children.find((c) => c.dataset['part'] === 'log')!;
      sc._ch = 400;
      sc._autoRect = () => ({ top: 0, bottom: sc._ch, height: sc._ch, width: sc.clientWidth, left: 0, right: sc.clientWidth });
      const childH = (c: FakeEl): number => {
        if (c.dataset['part'] === 'spacer-top' || c.dataset['part'] === 'spacer-bottom') {
          return Number.parseFloat(c.style['blockSize'] ?? '0') || 0;
        }
        if (c.dataset['part'] === 'unread-divider') return 24;
        return c.children[0]?._rectH ?? 72;
      };
      sc._autoSh = () => {
        let sum = 0;
        for (const c of log.children) sum += childH(c);
        return sum;
      };
      let itemRectReads = 0;
      const origInsert = log.insertBefore.bind(log);
      log.insertBefore = (n: FakeEl, ref: FakeEl | null) => {
        n._autoRect = () => {
          if (n.className.includes('imp-feed-item')) itemRectReads++;
          let y = 0;
          for (const c of log.children) { if (c === n) break; y += childH(c); }
          const h = childH(n);
          return { top: y - sc._top, bottom: y + h - sc._top, height: h, width: sc.clientWidth, left: 0, right: sc.clientWidth };
        };
        return origInsert(n, ref);
      };

      const base: Item[] = Array.from({ length: 40 }, (_, i) => ({ id: `m${i + 1}`, h: 72 }));
      feed.items = base;
      assert.equal(feed.pinned.peek(), true);
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0);

      // 1. Appending a new item while pinned measures only the fresh row(s), not all mounted rows,
      //    and writes scrollTop once with zero intermediate bounce.
      itemRectReads = 0;
      const writesBeforeAppend = sc._topWrites;
      const next1 = [...base, { id: 'm41', h: 88 }];
      feed.replaceItems(next1, { unreadAfterKey: null, followBottom: true });
      assert.equal(sc._topWrites - writesBeforeAppend, 1, 'pinned followBottom append writes scrollTop exactly once');
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0);
      assert.ok(itemRectReads >= 1 && itemRectReads <= 2,
        `pinned append should measure only fresh rows, got itemRectReads=${itemRectReads}`);

      // 2. Sending while scrolled up (unpinned) with an active unread divider clears the divider and
      //    jumps directly to bottom in one write without intermediate anchor-restore jump back up.
      feed.unreadAfterKey = 'm35';
      sc._top = 1200;
      sc.dispatchEvent({ type: 'scroll' });
      assert.equal(feed.pinned.peek(), false);
      assert.equal(feed.unreadAfterKey, 'm35');

      const writesBeforeUnpinnedSend = sc._topWrites;
      const next2 = [...next1, { id: 'm42', h: 80 }];
      feed.replaceItems(next2, { unreadAfterKey: null, followBottom: true });
      assert.equal(feed.pinned.peek(), true, 'followBottom re-pins feed');
      assert.equal(feed.unreadAfterKey, null, 'atomic replaceItems clears unread divider');
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0, 'lands flush at bottom');
      assert.equal(sc._topWrites - writesBeforeUnpinnedSend, 1, 'unpinned followBottom writes scrollTop once (no anchor-restore bounce)');

      // 3. Same-width ResizeObserver scroller height change while pinned measures only newly mounted rows (not all mounted rows).
      const mountedBefore = feed.mountedCount;
      itemRectReads = 0;
      sc._ch = 440;
      for (const ro of [...ros]) {
        if (!ro.targets.has(sc)) continue;
        ro.cb([{ target: sc, borderBoxSize: [{ inlineSize: 400, blockSize: 440 }], contentBoxSize: [{ inlineSize: 400, blockSize: 440 }] }]);
      }
      assert.ok(itemRectReads < mountedBefore,
        `same-width scroller resize must not re-measure all ${mountedBefore} mounted rows, got ${itemRectReads}`);
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0);

      // 4. Resting 1 < dist <= 24px after scrollend stays put on zero-height-change replaceItems/updateItem
      //    (queued -> inflight -> sent), still flushes on genuine <= 24px growth, and still flushes on followBottom/jumpToLatest.
      const botTop = sc._top;
      sc.dispatchEvent({ type: 'wheel', deltaY: -12 } as unknown as { type: string });
      sc._top = botTop - 12;
      sc.dispatchEvent({ type: 'scroll' });
      sc.dispatchEvent({ type: 'scrollend' });
      assert.equal(feed.pinned.peek(), true);
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 12);
      const hasUserScrollUp = helpers['hasUserScrollUp'] as (el: FakeEl, bp: number, holdRest?: boolean) => boolean;
      const shReadsBefore = sc._shReads;
      assert.equal(hasUserScrollUp(sc, 24), false, 'default hasUserScrollUp stays false without reading scrollHeight when pinned & no intent');
      assert.equal(sc._shReads, shReadsBefore, 'default hasUserScrollUp must not read scrollHeight on idle pinned feed');
      assert.equal(hasUserScrollUp(sc, 24, true), true, 'holdRest hasUserScrollUp reports resting dist=12px on unchanged geometry');
      const writesBeforeRest = sc._topWrites;
      const next2Inflight = [...next1, { id: 'm42', h: 80, v: 1 }];
      feed.replaceItems(next2Inflight, { unreadAfterKey: null, followBottom: false });
      assert.equal(sc._top, botTop - 12, 'zero-height-change replaceItems must preserve resting dist=12px after scrollend');
      assert.equal(sc._topWrites, writesBeforeRest);
      feed.updateItem('m42', { id: 'm42', h: 80, v: 2 });
      assert.equal(sc._top, botTop - 12, 'zero-height-change updateItem must preserve resting dist=12px after scrollend');
      assert.equal(sc._topWrites, writesBeforeRest);

      // Genuine +10px growth (still <= 24px total dist=22px) flushes to bottom.
      const next2Grown = [...next1, { id: 'm42', h: 90, v: 3 }];
      feed.replaceItems(next2Grown, { unreadAfterKey: null, followBottom: false });
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0, 'genuine <=24px growth must flush to bottom');

      // Explicit followBottom and jumpToLatest still flush from resting dist=12px.
      sc.dispatchEvent({ type: 'wheel', deltaY: -12 } as unknown as { type: string });
      sc._top -= 12;
      sc.dispatchEvent({ type: 'scroll' });
      sc.dispatchEvent({ type: 'scrollend' });
      feed.replaceItems([...next1, { id: 'm42', h: 90, v: 4 }], { unreadAfterKey: null, followBottom: true });
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0, 'followBottom must flush resting dist=12px');

      sc.dispatchEvent({ type: 'wheel', deltaY: -12 } as unknown as { type: string });
      sc._top -= 12;
      sc.dispatchEvent({ type: 'scroll' });
      sc.dispatchEvent({ type: 'scrollend' });
      feed.jumpToLatest();
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0, 'jumpToLatest must flush resting dist=12px');

      // Unflushed +16px external growth followed by a stale scroll event still flushes on replaceItems.
      const lastArt = log.children.find((c) => c.dataset['key'] === 'm42')!.children[0]!;
      lastArt._rectH = 106;
      sc.dispatchEvent({ type: 'scroll' });
      feed.replaceItems([...next1, { id: 'm42', h: 106, v: 5 }], { unreadAfterKey: null, followBottom: false });
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0, 'unflushed <=24px growth after stale scroll must flush');

      // 5. Incremental 4x -10px wheel steps (with scrollend + zero-height replaceItems between steps) unpin cleanly at dist=40px.
      const startTop = sc._top;
      for (let step = 1; step <= 4; step++) {
        sc.dispatchEvent({ type: 'wheel', deltaY: -10 } as unknown as { type: string });
        sc._top -= 10;
        sc.dispatchEvent({ type: 'scroll' });
        sc.dispatchEvent({ type: 'scrollend' });
        feed.replaceItems([...next1, { id: 'm42', h: 106, v: 10 + step }], { unreadAfterKey: null, followBottom: false });
        assert.equal(sc._top, startTop - step * 10, `wheel step ${step} must not lose -10px to snap-back`);
      }
      assert.equal(feed.pinned.peek(), false);

      feed.disconnectedCallback();
      sc.disconnectedCallback();
    });
  });

  it('jumpToLatest and replaceItems re-measure all mounted rows on hidden->visible reveal and width change', async () => {
    await withFakeDom(async ({ doc, ImpFeed }) => {
      type Item = { id: string; h: number };
      const feed = new ImpFeed() as FakeEl & {
        items: Item[];
        readonly mountedCount: number;
        renderItem: (it: Item, idx: number, prev?: FakeEl) => FakeEl;
        scrollerElement: FakeEl & { disconnectedCallback(): void };
        replaceItems(next: readonly Item[], opts?: { followBottom?: boolean }): boolean;
        jumpToLatest(): void;
        disconnectedCallback(): void;
      };
      feed.tagName = 'IMP-FEED';
      let heightOverride: number | null = null;
      feed.renderItem = (it, _idx, prev) => {
        const el = prev ?? new FakeEl(doc, 'ARTICLE');
        el._rectH = it.h;
        return el;
      };
      doc.body.appendChild(feed);
      const sc = feed.scrollerElement;
      const log = sc.children.find((c) => c.dataset['part'] === 'log')!;
      const childH = (c: FakeEl): number => {
        if (c.dataset['part'] === 'spacer-top' || c.dataset['part'] === 'spacer-bottom') {
          return Number.parseFloat(c.style['blockSize'] ?? '0') || 0;
        }
        return heightOverride ?? c.children[0]?._rectH ?? 72;
      };
      sc._autoSh = () => (sc.clientHeight <= 0 ? 0 : log.children.reduce((s, c) => s + childH(c), 0));
      sc._autoRect = () => ({ top: 0, bottom: sc.clientHeight, height: sc.clientHeight, width: sc.clientWidth, left: 0, right: sc.clientWidth });
      let itemRectReads = 0;
      const origInsert = log.insertBefore.bind(log);
      log.insertBefore = (n: FakeEl, ref: FakeEl | null) => {
        n._autoRect = () => {
          if (n.className.includes('imp-feed-item')) itemRectReads++;
          let y = 0;
          for (const c of log.children) { if (c === n) break; y += childH(c); }
          const h = sc.clientHeight <= 0 ? 0 : childH(n);
          return { top: y - sc._top, bottom: y + h - sc._top, height: h, width: sc.clientWidth, left: 0, right: sc.clientWidth };
        };
        return origInsert(n, ref);
      };

      // Mount 40 short (24px) rows while hidden (display: none -> clientHeight = 0).
      sc._ch = 0;
      sc.clientWidth = 0;
      const shortRows: Item[] = Array.from({ length: 40 }, (_, i) => ({ id: `s${i}`, h: 24 }));
      feed.items = shortRows;

      // Reveal at 400x400 and call jumpToLatest() synchronously (before ResizeObserver).
      sc._ch = 400;
      sc.clientWidth = 400;
      itemRectReads = 0;
      feed.jumpToLatest();
      const mountedItems = () => log.children.filter((c) => c.className.includes('imp-feed-item'));
      const firstTop = mountedItems()[0]!.getBoundingClientRect().top;
      assert.ok(feed.mountedCount >= 17, `expected >=17 24px rows mounted to fill 400px viewport, got ${feed.mountedCount}`);
      assert.ok(firstTop <= 0, `hidden->visible jumpToLatest must leave 0 blank top gap, got firstTop=${firstTop}`);
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0);

      // Width change (400 -> 260) grows existing rows to 120px; jumpToLatest() must re-measure all mounted rows
      // and shrink mountedCount / update spacer height, plus clear stale cached sizes across stream swap.
      const beforeWidthMounted = feed.mountedCount;
      sc.clientWidth = 260;
      heightOverride = 120;
      itemRectReads = 0;
      feed.jumpToLatest();
      assert.ok(itemRectReads >= beforeWidthMounted,
        `width-change jumpToLatest must re-measure all ${beforeWidthMounted} mounted rows, got ${itemRectReads}`);
      assert.ok(feed.mountedCount < beforeWidthMounted,
        `width-change to 120px rows should shrink window from ${beforeWidthMounted}, got ${feed.mountedCount}`);
      const spTop = log.children.find((c) => c.dataset['part'] === 'spacer-top')!;
      assert.ok((Number.parseFloat(spTop.style['blockSize'] ?? '0') || 0) > 0);
      assert.equal(sc.scrollHeight - sc._ch - sc._top, 0);

      // Width change (260 -> 800) with rows back to 24px during replaceItems also re-measures all mounted rows.
      const beforeWidenMounted = feed.mountedCount;
      sc.clientWidth = 800;
      heightOverride = 24;
      itemRectReads = 0;
      feed.replaceItems(shortRows, { followBottom: false });
      assert.ok(itemRectReads >= beforeWidenMounted,
        `width-change replaceItems must re-measure all ${beforeWidenMounted} mounted rows, got ${itemRectReads}`);
      assert.ok(mountedItems()[0]!.getBoundingClientRect().top <= 0, 'width-change replaceItems must fill viewport top');

      // Also verify 200px rows mounted while hidden are measured on reveal (no stale 72px estimate).
      sc._ch = 0;
      sc.clientWidth = 0;
      heightOverride = null;
      const tallRows: Item[] = Array.from({ length: 40 }, (_, i) => ({ id: `t${i}`, h: 200 }));
      feed.items = tallRows;
      sc._ch = 400;
      sc.clientWidth = 400;
      feed.jumpToLatest();
      assert.ok(feed.mountedCount <= 6, `200px rows should be measured on reveal (not 72px estimate), got mountedCount=${feed.mountedCount}`);

      feed.disconnectedCallback();
      sc.disconnectedCallback();
    });
  });
});
