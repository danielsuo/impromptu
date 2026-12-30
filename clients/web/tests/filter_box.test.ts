// Focused Node unit + purity/token tests for reusable <imp-filter-box> (ui/components/filter_box.{ts,css}).

import assert from 'node:assert/strict';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const UI_ROOT = resolve(HERE, '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('.') && !extname(specifier) && context.parentURL?.startsWith('file:')) {
      const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${specifier}.ts`);
      if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
    }
    return nextResolve(specifier, context);
  },
});

// Minimal Light-DOM harness supporting capture/bubble dispatch, attributes, focus & customElements.
interface ListenerRec {
  readonly fn: (ev: FakeEvent) => void;
  readonly capture: boolean;
}

class FakeEvent {
  readonly type: string;
  readonly bubbles: boolean;
  readonly cancelable: boolean;
  readonly composed: boolean;
  readonly detail: unknown;
  key = '';
  keyCode = 0;
  isComposing = false;
  repeat = false;
  metaKey = false;
  ctrlKey = false;
  altKey = false;
  shiftKey = false;
  pointerId = 1;
  pointerType = '';
  isPrimary = true;
  button = 0;
  clientX = 0;
  clientY = 0;
  target: FakeElement | null = null;
  currentTarget: FakeElement | null = null;
  defaultPrevented = false;
  propagationStopped = false;
  constructor(type: string, init: Record<string, unknown> = {}) {
    this.type = type;
    this.bubbles = Boolean(init['bubbles']);
    this.cancelable = Boolean(init['cancelable']);
    this.composed = Boolean(init['composed']);
    this.detail = init['detail'];
    if (typeof init['key'] === 'string') this.key = init['key'];
    if (typeof init['keyCode'] === 'number') this.keyCode = init['keyCode'];
    if (typeof init['isComposing'] === 'boolean') this.isComposing = init['isComposing'];
    if (typeof init['repeat'] === 'boolean') this.repeat = init['repeat'];
    if (typeof init['metaKey'] === 'boolean') this.metaKey = init['metaKey'];
    if (typeof init['ctrlKey'] === 'boolean') this.ctrlKey = init['ctrlKey'];
    if (typeof init['altKey'] === 'boolean') this.altKey = init['altKey'];
    if (typeof init['shiftKey'] === 'boolean') this.shiftKey = init['shiftKey'];
    if (typeof init['pointerId'] === 'number') this.pointerId = init['pointerId'];
    if (typeof init['pointerType'] === 'string') this.pointerType = init['pointerType'];
    if (typeof init['isPrimary'] === 'boolean') this.isPrimary = init['isPrimary'];
    if (typeof init['button'] === 'number') this.button = init['button'];
    if (typeof init['clientX'] === 'number') this.clientX = init['clientX'];
    if (typeof init['clientY'] === 'number') this.clientY = init['clientY'];
  }
  preventDefault(): void { if (this.cancelable) this.defaultPrevented = true; }
  stopPropagation(): void { this.propagationStopped = true; }
  stopImmediatePropagation(): void { this.propagationStopped = true; }
}

const registry = new Map<string, new () => FakeElement>();

class FakeElement {
  tagName = 'DIV';
  ownerDocument!: FakeDocument;
  parentNode: FakeElement | null = null;
  childNodes: FakeElement[] = [];
  dataset: Record<string, string> = {};
  style: Record<string, string> = {};
  className = '';
  textContent = '';
  hidden = false;
  #disabled = false;
  #type = '';
  #value = '';
  #placeholder = '';
  #readOnly = false;
  #required = false;
  #name = '';
  get disabled(): boolean { return this.#disabled; }
  set disabled(v: boolean) { this.#disabled = Boolean(v); }
  get type(): string { return this.#type; }
  set type(v: string) { this.#type = String(v); }
  get value(): string { return this.#value; }
  set value(v: string) { this.#value = String(v); }
  get placeholder(): string { return this.#placeholder; }
  set placeholder(v: string) { this.#placeholder = String(v); }
  get readOnly(): boolean { return this.#readOnly; }
  set readOnly(v: boolean) { this.#readOnly = Boolean(v); }
  get required(): boolean { return this.#required; }
  set required(v: boolean) { this.#required = Boolean(v); }
  get name(): string { return this.#name; }
  set name(v: string) { this.#name = String(v); }
  id = '';
  tabIndex = 0;
  isConnected = false;
  readonly #attrs = new Map<string, string>();
  readonly #listeners = new Map<string, ListenerRec[]>();

  get parentElement(): FakeElement | null { return this.parentNode; }
  get children(): FakeElement[] { return this.childNodes; }
  get firstElementChild(): FakeElement | null { return this.childNodes[0] ?? null; }
  get nextSibling(): FakeElement | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.childNodes.indexOf(this);
    return i >= 0 ? (this.parentNode.childNodes[i + 1] ?? null) : null;
  }

  hasAttribute(k: string): boolean { return this.#attrs.has(k); }
  getAttribute(k: string): string | null { return this.#attrs.get(k) ?? null; }
  setAttribute(k: string, v: string): void {
    const old = this.#attrs.get(k) ?? null;
    const next = String(v);
    this.#attrs.set(k, next);
    if (k === 'hidden') this.hidden = true;
    if (k.startsWith('data-')) {
      const dk = k.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      this.dataset[dk] = next;
    }
    this.attributeChangedCallback?.(k, old, next);
  }
  removeAttribute(k: string): void {
    if (!this.#attrs.has(k)) return;
    const old = this.#attrs.get(k) ?? null;
    this.#attrs.delete(k);
    if (k === 'hidden') this.hidden = false;
    if (k.startsWith('data-')) {
      const dk = k.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      delete this.dataset[dk];
    }
    this.attributeChangedCallback?.(k, old, null);
  }
  toggleAttribute(k: string, force?: boolean): boolean {
    const want = force ?? !this.hasAttribute(k);
    if (want) { if (!this.hasAttribute(k)) this.setAttribute(k, ''); }
    else this.removeAttribute(k);
    return want;
  }

  #setConnected(flag: boolean): void {
    const changed = this.isConnected !== flag;
    this.isConnected = flag;
    if (changed && flag) this.connectedCallback?.();
    for (const c of [...this.childNodes]) c.#setConnected(flag);
    if (changed && !flag) this.disconnectedCallback?.();
  }

  insertBefore(node: FakeElement, ref: FakeElement | null): FakeElement {
    if (node.parentNode) {
      const idx = node.parentNode.childNodes.indexOf(node);
      if (idx >= 0) node.parentNode.childNodes.splice(idx, 1);
    }
    node.parentNode = this;
    const at = ref ? this.childNodes.indexOf(ref) : -1;
    if (at >= 0) this.childNodes.splice(at, 0, node);
    else this.childNodes.push(node);
    if (this.isConnected) node.#setConnected(true);
    return node;
  }
  appendChild(node: FakeElement): FakeElement { return this.insertBefore(node, null); }
  append(...nodes: FakeElement[]): void { for (const n of nodes) this.appendChild(n); }
  replaceChildren(...nodes: FakeElement[]): void {
    for (const c of [...this.childNodes]) c.remove();
    this.append(...nodes);
  }
  remove(): void {
    if (!this.parentNode) return;
    const idx = this.parentNode.childNodes.indexOf(this);
    if (idx >= 0) this.parentNode.childNodes.splice(idx, 1);
    this.parentNode = null;
    this.#setConnected(false);
  }
  contains(node: FakeElement | null): boolean {
    let cur: FakeElement | null = node;
    while (cur) { if (cur === this) return true; cur = cur.parentNode; }
    return false;
  }
  matches(sel: string): boolean {
    if (sel.includes(',')) return sel.split(',').some((s) => this.matches(s.trim()));
    const readAttr = (k: string): string | null => {
      const a = this.getAttribute(k);
      if (a !== null) return a;
      if (k.startsWith('data-')) {
        const dk = k.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
        return dk in this.dataset ? this.dataset[dk]! : null;
      }
      return null;
    };
    const m = /^\[([a-z0-9-]+)=["']([^"']+)["']\]$/i.exec(sel);
    if (m) return readAttr(m[1]!) === m[2]!;
    const attrOnly = /^\[([a-z0-9-]+)\]$/i.exec(sel);
    if (attrOnly) return readAttr(attrOnly[1]!) !== null;
    return this.tagName.toLowerCase() === sel.toLowerCase();
  }
  closest(sel: string): FakeElement | null {
    let cur: FakeElement | null = this;
    while (cur) { if (cur.matches(sel)) return cur; cur = cur.parentNode; }
    return null;
  }
  querySelector(sel: string): FakeElement | null {
    if (sel.startsWith(':scope > ')) {
      const sub = sel.slice(':scope > '.length);
      return this.childNodes.find((c) => c.matches(sub)) ?? null;
    }
    for (const c of this.childNodes) {
      if (c.matches(sel)) return c;
      const hit = c.querySelector(sel);
      if (hit) return hit;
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
  lastFocusOptions: FocusOptions | undefined;
  getBoundingClientRect(): { left: number; top: number; right: number; bottom: number; width: number; height: number } {
    return { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
  }
  focus(opts?: FocusOptions): void {
    this.lastFocusOptions = opts;
    const prev = this.ownerDocument.activeElement;
    this.ownerDocument.activeElement = this;
    if (prev && prev !== this) prev.dispatchEvent(new FakeEvent('blur'));
    this.dispatchEvent(new FakeEvent('focusin', { bubbles: true }));
  }
  blur(): void {
    if (this.ownerDocument.activeElement !== this) return;
    this.ownerDocument.activeElement = null;
    this.dispatchEvent(new FakeEvent('blur'));
  }
  addEventListener(type: string, fn: (ev: FakeEvent) => void, opts?: { capture?: boolean; signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    const rec: ListenerRec = { fn, capture: Boolean(opts?.capture) };
    const list = this.#listeners.get(type) ?? [];
    list.push(rec);
    this.#listeners.set(type, list);
    opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn, opts), { once: true });
  }
  removeEventListener(type: string, fn: (ev: FakeEvent) => void, opts?: { capture?: boolean }): void {
    const list = this.#listeners.get(type);
    if (!list) return;
    const cap = Boolean(opts?.capture);
    this.#listeners.set(type, list.filter((r) => r.fn !== fn || r.capture !== cap));
  }
  dispatchEvent(ev: FakeEvent): boolean {
    ev.target = this;
    const path: FakeElement[] = [];
    let cur: FakeElement | null = this;
    while (cur) { path.push(cur); cur = cur.parentNode; }
    for (let i = path.length - 1; i >= 0 && !ev.propagationStopped; i--) {
      const node = path[i]!;
      ev.currentTarget = node;
      for (const r of [...(node.#listeners.get(ev.type) ?? [])]) {
        if (r.capture) r.fn(ev);
      }
    }
    for (let i = 0; i < path.length && !ev.propagationStopped; i++) {
      if (i > 0 && !ev.bubbles) break;
      const node = path[i]!;
      ev.currentTarget = node;
      for (const r of [...(node.#listeners.get(ev.type) ?? [])]) {
        if (!r.capture) r.fn(ev);
      }
    }
    return !ev.defaultPrevented;
  }
  connectedCallback?(): void;
  disconnectedCallback?(): void;
  attributeChangedCallback?(_n: string, _o: string | null, _v: string | null): void;
}

class FakeDocument {
  activeElement: FakeElement | null = null;
  defaultView = null;
  readonly body: FakeElement;
  readonly #listeners = new Map<string, ListenerRec[]>();
  constructor() {
    this.body = new FakeElement();
    this.body.tagName = 'BODY';
    this.body.ownerDocument = this;
    this.body.isConnected = true;
  }
  addEventListener(type: string, fn: (ev: FakeEvent) => void, opts?: { capture?: boolean; signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    const rec: ListenerRec = { fn, capture: Boolean(opts?.capture) };
    this.#listeners.set(type, [...(this.#listeners.get(type) ?? []), rec]);
    opts?.signal?.addEventListener('abort', () => this.removeEventListener(type, fn, opts), { once: true });
  }
  removeEventListener(type: string, fn: (ev: FakeEvent) => void, opts?: { capture?: boolean }): void {
    const list = this.#listeners.get(type);
    if (!list) return;
    const cap = Boolean(opts?.capture);
    this.#listeners.set(type, list.filter((r) => r.fn !== fn || r.capture !== cap));
  }
  dispatchEvent(ev: FakeEvent): boolean {
    for (const r of [...(this.#listeners.get(ev.type) ?? [])]) r.fn(ev);
    return !ev.defaultPrevented;
  }
  createElement(tag: string): FakeElement {
    const low = tag.toLowerCase();
    const Ctor = registry.get(low) ?? FakeElement;
    const el = new Ctor();
    el.tagName = low.toUpperCase();
    el.ownerDocument = this;
    return el;
  }
  createElementNS(_ns: string, tag: string): FakeElement {
    return this.createElement(tag);
  }
  querySelector(sel: string): FakeElement | null { return this.body.querySelector(sel); }
  getElementById(id: string): FakeElement | null {
    const walk = (n: FakeElement): FakeElement | null => {
      if (n.id === id) return n;
      for (const c of n.childNodes) { const h = walk(c); if (h) return h; }
      return null;
    };
    return walk(this.body);
  }
}

Object.assign(globalThis, {
  Node: FakeElement,
  Element: FakeElement,
  HTMLElement: FakeElement,
  CustomEvent: FakeEvent,
  customElements: {
    get: (tag: string) => registry.get(tag),
    define: (tag: string, ctor: new () => FakeElement) => { registry.set(tag, ctor); },
  },
});

const {
  IMP_FILTER_BOX_TAG,
  createFilterBoxDisclosure,
  defineFilterBox,
  isFilterBoxActive,
  resolveFilterBoxEscape,
} = await import('../components/filter_box.ts');
const { filterBoxFixture } = await import('../gallery/fixtures/filter_box.fixture.ts');
const { effect } = await import('../core/reactive.ts');

// Override FakeElement's own `value`/`disabled`/`placeholder` fields only when custom element defines getters.
function mountBox(doc = new FakeDocument()) {
  defineFilterBox();
  const box = doc.createElement(IMP_FILTER_BOX_TAG) as unknown as InstanceType<ReturnType<typeof defineFilterBox>> & FakeElement;
  doc.body.appendChild(box);
  return { doc, box };
}

function collectThemeTokens(): Set<string> {
  const tokens = new Set<string>();
  const scan = (dir: string): void => {
    for (const ent of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, ent.name);
      if (ent.isDirectory()) scan(p);
      else if (ent.name.endsWith('.css')) {
        for (const m of readFileSync(p, 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) tokens.add(m[1]!);
      }
    }
  };
  scan(join(UI_ROOT, 'theme'));
  return tokens;
}

describe('<imp-filter-box> reusable component', () => {
  it('enforces Light-DOM purity, domain-free source, @layer/@scope, and semantic --imp-* tokens', () => {
    const ts = readFileSync(join(UI_ROOT, 'components/filter_box.ts'), 'utf8');
    const css = readFileSync(join(UI_ROOT, 'components/filter_box.css'), 'utf8');
    assert.doesNotMatch(ts, /\b(?:innerHTML|outerHTML|insertAdjacentHTML|attachShadow|shadowRoot)\b/);
    assert.doesNotMatch(ts, /:\s*any\b|\bas\s+any\b|@ts-ignore|@ts-expect-error/);
    assert.doesNotMatch(ts, /\b(?:swarm|unread|working|quota|channel|packages\/|plugins\/)\b/i);
    assert.match(css, /@layer components\b/);
    assert.match(css, /@scope \(imp-filter-box\)/);
    assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b|\b(?:rgb|hsl|oklch)\(|!important/);
    const tokens = collectThemeTokens();
    for (const m of css.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)) {
      assert.ok(tokens.has(m[1]!), `undefined token ${m[1]} in filter_box.css`);
    }
    assert.equal(filterBoxFixture.tag, 'imp-filter-box');
  });

  it('computes active state and two-stage Escape actions deterministically', () => {
    assert.equal(isFilterBoxActive('', []), false);
    assert.equal(isFilterBoxActive('   ', [{ active: false }]), false);
    assert.equal(isFilterBoxActive('@alice', []), true);
    assert.equal(isFilterBoxActive('', [{ active: true }]), true);

    assert.equal(resolveFilterBoxEscape('abc', [], true), 'clear');
    assert.equal(resolveFilterBoxEscape('   ', [], true), 'clear');
    assert.equal(resolveFilterBoxEscape('', [{ active: true }], true), 'clear');
    assert.equal(resolveFilterBoxEscape('', [{ active: false }], true), 'close');
    assert.equal(resolveFilterBoxEscape('', [], false), 'noop');
  });

  it('syncs query, toggleable shortcut chips (aria-pressed + preserveDom), clear, and two-stage Escape', () => {
    const { doc, box } = mountBox();
    const trigger = doc.createElement('button');
    doc.body.appendChild(trigger);
    box.triggerElement = trigger as unknown as HTMLElement;
    box.setAttribute('aria-label', 'Filter items');
    box.placeholder = 'Filter…';
    box.open = true;

    const events: Array<{ type: string; detail: unknown }> = [];
    for (const t of ['imp-input', 'imp-toggle', 'imp-clear', 'imp-change', 'imp-close']) {
      box.addEventListener(t, (ev) => events.push({ type: t, detail: ev.detail }));
    }

    assert.equal(box.hidden, false);
    assert.equal(box.active, false);
    assert.equal(box.dataset['active'], 'false');
    assert.equal(box.querySelector('[data-part="shortcuts"]')?.hidden, true, 'no shortcut chips hides group');

    box.shortcuts = [
      { id: 'flagged', label: 'Flagged', icon: 'inbox', active: false, count: 2 },
      { id: 'busy', label: 'Busy', icon: 'bot', active: false },
    ];
    const chips1 = box.querySelectorAll('[data-part="shortcut"]');
    assert.equal(chips1.length, 2);
    assert.equal(box.querySelector('[data-part="shortcuts"]')?.hidden, false);
    assert.equal(chips1[0]!.querySelector('[data-part="button"]')?.getAttribute('aria-pressed'), 'false');
    assert.equal(chips1[0]!.querySelector('[data-part="shortcut-count"]')?.textContent, '2');
    assert.equal(chips1[1]!.querySelector('[data-part="shortcut-count"]')?.hidden, true);

    // Updating counts preserves existing chip DOM node identity (preserveDom).
    box.shortcuts = [
      { id: 'flagged', label: 'Flagged', icon: 'inbox', active: false, count: 5 },
      { id: 'busy', label: 'Busy', icon: 'bot', active: false, count: 1 },
    ];
    const chips2 = box.querySelectorAll('[data-part="shortcut"]');
    assert.equal(chips2[0], chips1[0]);
    assert.equal(chips2[1], chips1[1]);
    assert.equal(chips2[0]!.querySelector('[data-part="shortcut-count"]')?.textContent, '5');

    // Toggle shortcut via chip imp-change event -> updates aria-pressed, active state, and Clear button.
    chips1[0]!.dispatchEvent(new FakeEvent('imp-change', { bubbles: true, detail: { selected: true, value: 'flagged' } }));
    assert.equal(box.active, true);
    assert.equal(box.dataset['active'], 'true');
    assert.deepEqual(box.activeShortcuts, ['flagged']);
    assert.equal(chips1[0]!.querySelector('[data-part="button"]')?.getAttribute('aria-pressed'), 'true');
    assert.equal(box.querySelector('[data-part="clear-all"]')?.hidden, false);
    assert.ok(events.some((e) => e.type === 'imp-toggle'));

    // Typing in inner control updates value and emits imp-input without losing focus.
    const ctrl = box.inputElement as unknown as FakeElement;
    assert.ok(ctrl);
    assert.equal(ctrl.getAttribute('aria-label'), 'Filter items');
    ctrl.focus();
    ctrl.value = '@alice';
    ctrl.dispatchEvent(new FakeEvent('input', { bubbles: true }));
    assert.equal(box.value, '@alice');
    assert.equal(doc.activeElement, ctrl);

    // IME composing Escape is ignored.
    const imeEsc = new FakeEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true });
    ctrl.dispatchEvent(imeEsc);
    assert.equal(box.value, '@alice');
    assert.deepEqual(box.activeShortcuts, ['flagged']);

    // First Escape clears BOTH query and active shortcuts while keeping box open and focused.
    const esc1 = new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    ctrl.dispatchEvent(esc1);
    assert.equal(esc1.defaultPrevented, true);
    assert.equal(box.value, '');
    assert.deepEqual(box.activeShortcuts, []);
    assert.equal(box.active, false);
    assert.equal(box.open, true);
    assert.equal(doc.activeElement, ctrl);
    const clearEv = events.find((e) => e.type === 'imp-clear')?.detail as { clearedQuery: boolean; clearedShortcuts: string[]; reason: string };
    assert.deepEqual(clearEv, { value: '', clearedQuery: true, clearedShortcuts: ['flagged'], reason: 'escape' });

    // Second Escape collapses the box and restores focus to triggerElement.
    const esc2 = new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
    ctrl.dispatchEvent(esc2);
    assert.equal(esc2.defaultPrevented, true);
    assert.equal(box.open, false);
    assert.equal(box.hidden, true);
    assert.equal(doc.activeElement, trigger);
  });

  it('createFilterBoxDisclosure auto-expands without autofocus, latches on Escape clear, and focuses on explicit toggle', () => {
    const { doc, box } = mountBox();
    const trigger = doc.createElement('button');
    doc.body.appendChild(trigger);
    const ac = new AbortController();
    let active = true;
    box.value = '@bob';
    const disc = createFilterBoxDisclosure(box, { signal: ac.signal, isActive: () => active });
    disc.setTrigger(trigger as unknown as HTMLElement);
    let shown = false;
    effect(() => { shown = disc.sync(active, false); }, { signal: ac.signal });

    // Deep-linked active filter expands WITHOUT stealing focus (mobile soft keyboard safe).
    assert.equal(shown, true);
    assert.equal(box.open, true);
    assert.equal(doc.activeElement, null);

    // First-stage Escape clear latches the box open even without prior focusin.
    box.addEventListener('imp-clear', () => { active = false; });
    box.clear('escape');
    assert.equal(disc.sync(active, false), true);

    // Escape closes and returns focus to trigger.
    (box.inputElement as unknown as FakeElement).dispatchEvent(new FakeEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    assert.equal(box.open, false);
    assert.equal(doc.activeElement, trigger);

    // Explicit trigger tap opens and focuses the input immediately.
    disc.toggle();
    assert.equal(box.open, true);
    assert.equal(doc.activeElement, box.inputElement as unknown as FakeElement);
    ac.abort();
  });

  it('does not latch a hidden box open on external setQuery/clear, and tracks observe() reactively', () => {
    const { box } = mountBox();
    box.shortcuts = [{ id: 'unread', label: 'Unread', active: true }];
    box.value = '@bob';
    const ac = new AbortController();
    const disc = createFilterBoxDisclosure(box, { signal: ac.signal, isActive: () => box.active });
    let shown = true;
    effect(() => { shown = disc.sync(false, false); }, { signal: ac.signal });
    assert.equal(shown, false);
    assert.equal(box.open, false);
    assert.equal(box.hidden, true);

    const inputs: Array<{ value: string; active: boolean }> = [];
    box.addEventListener('imp-input', (ev) => inputs.push(ev.detail as { value: string; active: boolean }));

    // External setQuery('') clears only the query, preserves active shortcuts, and keeps the box hidden.
    assert.equal(box.setQuery(''), true);
    assert.equal(box.setQuery(''), false);
    assert.equal(box.value, '');
    assert.deepEqual(box.activeShortcuts, ['unread']);
    assert.deepEqual(inputs, [{ value: '', active: true }]);
    assert.equal(shown, false);
    assert.equal(box.open, false);
    assert.equal(box.hidden, true);

    // External clear() on a hidden box clears shortcuts without popping the docked box open.
    assert.equal(box.clear('button'), true);
    assert.equal(box.active, false);
    assert.equal(shown, false);
    assert.equal(box.open, false);
    assert.equal(box.hidden, true);

    // observe() ref-counts external visibility reactively and releases via callback or AbortSignal.
    const seen: boolean[] = [];
    effect(() => { seen.push(box.observed); }, { signal: ac.signal });
    const obsAc = new AbortController();
    const rel1 = box.observe(obsAc.signal);
    const rel2 = box.observe();
    rel1();
    rel1();
    assert.equal(box.observed, true);
    rel2();
    assert.equal(box.observed, false);
    const obsAc2 = new AbortController();
    box.observe(obsAc2.signal);
    assert.equal(box.observed, true);
    obsAc2.abort();
    box.observe(obsAc2.signal);
    assert.equal(box.observed, false);
    assert.deepEqual(seen, [false, true, false, true, false]);
    ac.abort();
  });

  it('dismisses disclosure on shortcut toggle (touch, mouse, Enter, Space; on & off) while keeping text edits open', () => {
    const { doc, box } = mountBox();
    const trigger = doc.createElement('button');
    doc.body.appendChild(trigger);
    box.shortcuts = [
      { id: 'flagged', label: 'Flagged', icon: 'inbox', active: false, count: 3 },
      { id: 'busy', label: 'Busy', icon: 'bot', active: false, count: 1 },
    ];
    const ac = new AbortController();
    let active = false;
    let alwaysOpen = false;
    let shown = false;
    let syncRuns = 0;
    const closeReasons: string[] = [];
    const disc = createFilterBoxDisclosure(box, {
      signal: ac.signal,
      isActive: () => active,
      isAlwaysOpen: () => alwaysOpen,
    });
    disc.setTrigger(trigger as unknown as HTMLElement);
    // Registered AFTER createFilterBoxDisclosure (mirrors host controllers) to prove batched flush order.
    box.addEventListener('imp-toggle', (ev) => {
      active = Boolean((ev.detail as { hasActive: boolean }).hasActive);
    });
    box.addEventListener('imp-input', (ev) => {
      active = Boolean((ev.detail as { active: boolean }).active);
    });
    box.addEventListener('imp-clear', () => { active = false; });
    box.addEventListener('imp-close', (ev) => {
      closeReasons.push((ev.detail as { reason: string }).reason);
    });
    effect(() => {
      syncRuns++;
      shown = disc.sync(active, alwaysOpen);
    }, { signal: ac.signal });

    const chipBtn = (idx: number): FakeElement =>
      box.querySelectorAll('[data-part="shortcut"]')[idx]!.querySelector('[data-part="button"]')!;
    const tap = (btn: FakeElement, pointerType: 'touch' | 'mouse'): void => {
      btn.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, pointerType, pointerId: 7, isPrimary: true, button: 0 }));
      doc.dispatchEvent(new FakeEvent('pointerup', { pointerType, pointerId: 7, isPrimary: true, button: 0 }));
      // Dismiss must wait for click commit (never pointerup) so mobile taps cannot ghost-click underneath.
      assert.equal(box.open, true, `${pointerType} pointerup must not dismiss before click`);
      btn.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, detail: 1, pointerType }));
    };

    // 1. Open via trigger; free-text typing, editing, and clearing stay open.
    disc.toggle();
    const ctrl = box.inputElement as unknown as FakeElement;
    assert.equal(shown, true);
    assert.equal(doc.activeElement, ctrl);
    ctrl.value = 'alpha';
    ctrl.dispatchEvent(new FakeEvent('input', { bubbles: true }));
    assert.equal(disc.sync(active, false), true);
    ctrl.value = '';
    ctrl.dispatchEvent(new FakeEvent('input', { bubbles: true }));
    assert.equal(disc.sync(active, false), true);

    // 2. Touch tap toggles shortcut ON, blurs focused input (no virtual keyboard), does not focus trigger, dismisses in 1 flush.
    const runsBefore = syncRuns;
    tap(chipBtn(0), 'touch');
    assert.equal(active, true);
    assert.deepEqual(box.activeShortcuts, ['flagged']);
    assert.equal(shown, false);
    assert.equal(box.open, false);
    assert.equal(box.hidden, true);
    assert.equal(syncRuns, runsBefore + 1);
    assert.equal(doc.activeElement, null, 'touch tap blurs input without focusing trigger');
    assert.equal(closeReasons.at(-1), 'shortcut');

    // 3. Reopening while active reflects aria-pressed="true"; Enter toggles second shortcut ON & restores focus to trigger.
    disc.toggle();
    assert.equal(shown, true);
    assert.equal(box.open, true);
    assert.equal(chipBtn(0).getAttribute('aria-pressed'), 'true');
    assert.equal(chipBtn(1).getAttribute('aria-pressed'), 'false');
    chipBtn(1).focus();
    chipBtn(1).dispatchEvent(new FakeEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }));
    chipBtn(1).dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, detail: 0 }));
    assert.deepEqual(box.activeShortcuts, ['flagged', 'busy']);
    assert.equal(shown, false);
    assert.equal(box.open, false);
    assert.equal(doc.activeElement, trigger);
    assert.deepEqual(trigger.lastFocusOptions, { preventScroll: true });
    assert.equal(chipBtn(1).hasAttribute('data-pressed'), false, 'blur clears pressed state on dismissed chip');

    // 4. Reopen + mouse click toggles first shortcut OFF while second remains active -> still dismisses.
    disc.toggle();
    tap(chipBtn(0), 'mouse');
    assert.deepEqual(box.activeShortcuts, ['busy']);
    assert.equal(active, true);
    assert.equal(shown, false);
    assert.equal(doc.activeElement, null);

    // 5. Reopen + Space toggles last shortcut OFF -> dismisses, restores focus, and resets dismissal for future auto-expand.
    disc.toggle();
    chipBtn(1).focus();
    chipBtn(1).dispatchEvent(new FakeEvent('keydown', { key: ' ', bubbles: true, cancelable: true }));
    chipBtn(1).dispatchEvent(new FakeEvent('keyup', { key: ' ', bubbles: true, cancelable: true }));
    chipBtn(1).dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, detail: 0 }));
    assert.deepEqual(box.activeShortcuts, []);
    assert.equal(active, false);
    assert.equal(shown, false);
    assert.equal(box.open, false);
    assert.equal(doc.activeElement, trigger);
    assert.equal(disc.sync(true, false), true, 'subsequent external active filter auto-expands again');

    // 6. Always-open (standalone) filter box stays open on shortcut toggle.
    alwaysOpen = true;
    active = false;
    assert.equal(disc.sync(false, true), true);
    tap(chipBtn(0), 'mouse');
    assert.equal(box.open, true);
    assert.deepEqual(box.activeShortcuts, ['flagged']);
    ac.abort();
  });

  it('clears query + shortcuts and dismisses collapsible disclosure on Clear / × while leaving always-open inputs open', () => {
    const { doc, box } = mountBox();
    const trigger = doc.createElement('button');
    doc.body.appendChild(trigger);
    box.shortcuts = [
      { id: 'flagged', label: 'Flagged', icon: 'inbox', active: false, count: 2 },
      { id: 'busy', label: 'Busy', icon: 'bot', active: false },
    ];
    const ac = new AbortController();
    let active = false;
    let deferClear = false;
    let alwaysOpen = false;
    let shown = false;
    let syncRuns = 0;
    let bubbledClicks = 0;
    const closeReasons: string[] = [];
    const disc = createFilterBoxDisclosure(box, {
      signal: ac.signal,
      isActive: () => active,
      isAlwaysOpen: () => alwaysOpen,
    });
    disc.setTrigger(trigger as unknown as HTMLElement);
    // Registered AFTER createFilterBoxDisclosure to prove batched flush order.
    box.addEventListener('imp-clear', () => { if (!deferClear) active = false; });
    box.addEventListener('imp-close', (ev) => {
      closeReasons.push((ev.detail as { reason: string }).reason);
    });
    doc.body.addEventListener('click', () => { bubbledClicks++; });
    effect(() => {
      syncRuns++;
      shown = disc.sync(active, alwaysOpen);
    }, { signal: ac.signal });

    const clearAll = box.querySelector('[data-part="clear-all"]')!;
    const inputClear = box.querySelector('[data-part="clear"]')!;
    const ctrl = box.inputElement as unknown as FakeElement;
    const seedAndOpen = (q = 'alpha', flagged = true): void => {
      box.shortcuts = [
        { id: 'flagged', label: 'Flagged', icon: 'inbox', active: flagged, count: 2 },
        { id: 'busy', label: 'Busy', icon: 'bot', active: false },
      ];
      box.value = q;
      active = Boolean(q || flagged);
      disc.toggle();
      assert.equal(box.open, true);
    };
    const tap = (btn: FakeElement, pointerType: 'touch' | 'mouse'): void => {
      btn.dispatchEvent(new FakeEvent('pointerdown', { bubbles: true, pointerType, pointerId: 9, isPrimary: true, button: 0 }));
      doc.dispatchEvent(new FakeEvent('pointerup', { pointerType, pointerId: 9, isPrimary: true, button: 0 }));
      assert.equal(box.open, true, `${pointerType} pointerup must not dismiss before click`);
      btn.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, detail: 1, pointerType }));
    };

    // 1. Touch tap on Clear chip clears query + shortcuts, blurs input, and dismisses in 1 flush.
    seedAndOpen('alpha', true);
    assert.equal(doc.activeElement, ctrl);
    const runsBefore = syncRuns;
    tap(clearAll, 'touch');
    assert.equal(box.value, '');
    assert.deepEqual(box.activeShortcuts, []);
    assert.equal(active, false);
    assert.equal(shown, false);
    assert.equal(box.open, false);
    assert.equal(box.hidden, true);
    assert.equal(syncRuns, runsBefore + 1);
    assert.equal(doc.activeElement, null, 'touch clear blurs input without focusing trigger');
    assert.equal(closeReasons.at(-1), 'clear');
    assert.equal(bubbledClicks, 0);

    // Stale async sync(true) before route settles stays dismissed; sync(false) resets for future auto-expand.
    seedAndOpen('beta', true);
    deferClear = true;
    tap(clearAll, 'mouse');
    deferClear = false;
    assert.equal(shown, false, 'stays dismissed while async host active is still true');
    assert.equal(disc.sync(true, false), false);
    active = false;
    assert.equal(disc.sync(false, false), false);
    assert.equal(disc.sync(true, false), true);
    box.close('toggle');

    // 2. Keyboard Enter and Space on Clear chip clear, dismiss, and restore focus to trigger.
    for (const key of ['Enter', ' '] as const) {
      seedAndOpen('gamma', true);
      clearAll.focus();
      clearAll.dispatchEvent(new FakeEvent('keydown', { key, bubbles: true, cancelable: true }));
      if (key === ' ') clearAll.dispatchEvent(new FakeEvent('keyup', { key, bubbles: true, cancelable: true }));
      assert.equal(box.value, '');
      assert.deepEqual(box.activeShortcuts, []);
      assert.equal(box.open, false, `${key} dismisses on Clear`);
      assert.equal(doc.activeElement, trigger);
      assert.deepEqual(trigger.lastFocusOptions, { preventScroll: true });
      assert.equal(clearAll.hasAttribute('data-pressed'), false);
    }

    // 3. Inner [data-part="clear"] (×) clears query + shortcuts and dismisses in one tap / keyboard click.
    seedAndOpen('delta', true);
    tap(inputClear, 'touch');
    assert.equal(box.value, '');
    assert.deepEqual(box.activeShortcuts, []);
    assert.equal(box.open, false);
    assert.equal(doc.activeElement, null);
    assert.equal(bubbledClicks, 0);

    seedAndOpen('epsilon', false);
    inputClear.focus();
    inputClear.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, detail: 0 }));
    assert.equal(box.value, '');
    assert.equal(box.open, false);
    assert.equal(doc.activeElement, trigger);

    // 4. Clearing a closed box (e.g. from page-search overlay) never latches it open.
    for (const reason of ['button', 'command'] as const) {
      box.shortcuts = [{ id: 'flagged', label: 'Flagged', active: true }];
      active = true;
      assert.equal(box.open, false);
      assert.equal(box.clear(reason), true);
      assert.equal(disc.sync(false, false), false, `closed clear(${reason}) stays closed`);
    }

    // 5. Always-open (standalone) box stays open and refocuses input on both × and Clear.
    alwaysOpen = true;
    box.shortcuts = [{ id: 'flagged', label: 'Flagged', active: true }];
    box.value = 'zeta';
    active = true;
    assert.equal(disc.sync(true, true), true);
    tap(inputClear, 'mouse');
    assert.equal(box.value, '');
    assert.deepEqual(box.activeShortcuts, ['flagged'], 'always-open × clears only query');
    assert.equal(box.open, true);
    assert.equal(doc.activeElement, ctrl);
    tap(clearAll, 'mouse');
    assert.deepEqual(box.activeShortcuts, []);
    assert.equal(box.open, true);
    assert.equal(doc.activeElement, ctrl);
    ac.abort();

    // 6. Standalone <imp-filter-box> without a disclosure controller stays open on Clear.
    const solo = mountBox();
    solo.box.open = true;
    solo.box.shortcuts = [{ id: 'flagged', label: 'Flagged', active: true }];
    solo.box.value = 'eta';
    const soloClear = solo.box.querySelector('[data-part="clear-all"]')!;
    soloClear.dispatchEvent(new FakeEvent('click', { bubbles: true, cancelable: true, detail: 1 }));
    assert.equal(solo.box.value, '');
    assert.deepEqual(solo.box.activeShortcuts, []);
    assert.equal(solo.box.open, true);
    assert.equal(solo.doc.activeElement, solo.box.inputElement as unknown as FakeElement);
  });
});
