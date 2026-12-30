// Unit tests for overlay-preserving feedback trigger hit-testing, native auto-popover hold,
// capture-phase trigger guard lifecycle, and [data-imp-preserve-overlays] contracts (task-187).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');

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

const { attachFeedbackTriggerGuard, holdAutoPopovers, isFeedbackTriggerHit } = await import('../feedback.ts');

interface Rect { left: number; top: number; right: number; bottom: number; width: number; height: number }
const rect = (left: number, top: number, width: number, height: number): Rect => ({
  left, top, right: left + width, bottom: top + height, width, height,
});

interface FakeEvent {
  type: string;
  target: unknown;
  clientX?: number;
  clientY?: number;
  button?: number;
  detail?: number;
  pointerId?: number;
  isPrimary?: boolean;
  touches?: Array<{ clientX: number; clientY: number }>;
  defaultPrevented: boolean;
  stopped: boolean;
  preventDefault(): void;
  stopImmediatePropagation(): void;
}

function mkEv(type: string, target: unknown, init: Partial<FakeEvent> = {}): FakeEvent {
  const ev: FakeEvent = {
    type,
    target,
    button: 0,
    detail: 1,
    pointerId: 1,
    isPrimary: true,
    defaultPrevented: false,
    stopped: false,
    preventDefault() { ev.defaultPrevented = true; },
    stopImmediatePropagation() { ev.stopped = true; },
    ...init,
  };
  return ev;
}

type Handler = (ev: FakeEvent) => void;
class FakeBus {
  private readonly map = new Map<string, Array<{ fn: Handler; capture: boolean }>>();
  addEventListener(type: string, fn: Handler, opts?: boolean | { capture?: boolean; signal?: AbortSignal }): void {
    const capture = typeof opts === 'boolean' ? opts : Boolean(opts?.capture);
    const sig = typeof opts === 'object' ? opts?.signal : undefined;
    if (sig?.aborted) return;
    const list = this.map.get(type) ?? [];
    list.push({ fn, capture });
    this.map.set(type, list);
    sig?.addEventListener('abort', () => this.removeEventListener(type, fn, capture), { once: true });
  }
  removeEventListener(type: string, fn: Handler, opts?: boolean | { capture?: boolean }): void {
    const capture = typeof opts === 'boolean' ? opts : Boolean(opts?.capture);
    const list = this.map.get(type);
    if (!list) return;
    this.map.set(type, list.filter((e) => !(e.fn === fn && e.capture === capture)));
  }
  count(): number {
    let n = 0;
    for (const list of this.map.values()) n += list.length;
    return n;
  }
  emit(ev: FakeEvent, captureOnly?: boolean): void {
    for (const e of [...(this.map.get(ev.type) ?? [])]) {
      if (captureOnly !== undefined && e.capture !== captureOnly) continue;
      e.fn(ev);
      if (ev.stopped) break;
    }
  }
}

class FakeNode extends FakeBus {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly attrs = new Map<string, string>();
  readonly children: FakeNode[] = [];
  parentElement: FakeNode | null = null;
  isConnected = true;
  hidden = false;
  disabled = false;
  inert = false;
  textContent = '';
  scrollTop = 0;
  scrollLeft = 0;
  popoverOpen = false;
  modal = false;
  box: Rect = rect(0, 0, 0, 0);
  styleMap: Record<string, string> = { display: 'block', visibility: 'visible', opacity: '1', backgroundColor: 'transparent', backgroundImage: 'none', position: 'static', pointerEvents: 'auto' };
  backdropStyle: Record<string, string> = { backgroundColor: 'oklch(0.04 0.002 265 / 0.64)', backgroundImage: 'none', opacity: '1' };

  constructor(tag: string, doc: FakeDoc) {
    super();
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  get childElementCount(): number { return this.children.length; }
  append(...kids: FakeNode[]): void {
    for (const k of kids) { k.parentElement = this; this.children.push(k); }
  }
  contains(other: unknown): boolean {
    for (let n = other as FakeNode | null; n; n = n.parentElement) if (n === this) return true;
    return false;
  }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  setAttribute(k: string, v: string): void {
    const prev = this.attrs.get(k);
    this.attrs.set(k, v);
    if (k === 'popover' && prev !== v && this.popoverOpen) {
      this.popoverOpen = false;
      this.scrollTop = 0;
      this.ownerDocument.dispatch(mkEv('beforetoggle', this));
      if (this.ownerDocument.activeElement && this.contains(this.ownerDocument.activeElement)) {
        const blurred = this.ownerDocument.activeElement;
        this.ownerDocument.activeElement = this.ownerDocument.body;
        this.ownerDocument.dispatch(mkEv('blur', blurred));
      }
    }
  }
  showPopover(): void {
    if (!this.popoverOpen) {
      this.popoverOpen = true;
      this.ownerDocument.dispatch(mkEv('beforetoggle', this));
    }
  }
  focus(): void { this.ownerDocument.activeElement = this; }
  getBoundingClientRect(): Rect { return this.box; }
  matches(sel: string): boolean {
    if (sel === ':popover-open') return this.popoverOpen;
    if (sel === ':modal') return this.modal;
    return false;
  }
  closest(sel: string): FakeNode | null {
    if (sel === '[data-widget="workbench.feedback"]') {
      for (let n: FakeNode | null = this; n; n = n.parentElement) {
        if (n.getAttribute('data-widget') === 'workbench.feedback') return n;
      }
    }
    return null;
  }
}

class FakeWin extends FakeBus {
  innerWidth = 443;
  innerHeight = 862;
  gcsCalls = 0;
  getComputedStyle(el: FakeNode, pseudo?: string): Record<string, string> {
    this.gcsCalls++;
    return pseudo === '::backdrop' ? el.backdropStyle : el.styleMap;
  }
}

class FakeDoc extends FakeBus {
  readonly defaultView = new FakeWin();
  readonly documentElement: FakeNode;
  readonly body: FakeNode;
  activeElement: FakeNode | null = null;
  surfaces: FakeNode[] = [];
  popovers: FakeNode[] = [];
  hitStack: FakeNode[] = [];
  constructor() {
    super();
    this.documentElement = new FakeNode('html', this);
    this.body = new FakeNode('body', this);
    this.documentElement.append(this.body);
    this.activeElement = this.body;
  }
  getElementById(): null { return null; }
  querySelectorAll(sel: string): FakeNode[] {
    if (sel === ':popover-open') return this.popovers.filter((p) => p.popoverOpen);
    return this.surfaces;
  }
  elementsFromPoint(): FakeNode[] { return this.hitStack; }
  dispatch(ev: FakeEvent): FakeEvent {
    this.defaultView.emit(ev, true);
    if (!ev.stopped) this.emit(ev, true);
    if (!ev.stopped && ev.target instanceof FakeNode) ev.target.emit(ev);
    return ev;
  }
}

function makeScene() {
  const doc = new FakeDoc();
  const shell = new FakeNode('div', doc);
  const btn = new FakeNode('button', doc);
  btn.box = rect(391, 4, 44, 44);
  const icon = new FakeNode('svg', doc);
  btn.append(icon);
  shell.append(btn);
  doc.body.append(shell);
  doc.hitStack = [btn, shell, doc.body, doc.documentElement];
  return { doc, shell, btn, icon, asBtn: btn as unknown as HTMLElement, asDoc: doc as unknown as Document };
}

describe('feedback overlay preservation (task-187)', () => {
  it('hit-tests direct, translucent scrim, modal ::backdrop, and inert backdrop without hijacking covering surfaces', () => {
    const { doc, shell, btn, icon, asBtn } = makeScene();
    assert.equal(isFeedbackTriggerHit(asBtn, btn as unknown as EventTarget, 413, 26), true);
    assert.equal(isFeedbackTriggerHit(asBtn, icon as unknown as EventTarget, 413, 26), true);
    assert.equal(isFeedbackTriggerHit(asBtn, btn as unknown as EventTarget, 100, 26, true), false, 'dragged-out release');

    // Start-side drawer scrim over inert shell.
    shell.inert = true;
    const scrim = new FakeNode('div', doc);
    scrim.box = rect(0, 0, 443, 862);
    scrim.styleMap = { ...scrim.styleMap, position: 'fixed', backgroundColor: 'oklch(0.04 0.002 265 / 0.64)' };
    const startDrawer = new FakeNode('imp-drawer', doc);
    startDrawer.box = rect(0, 0, 272, 862);
    doc.body.append(scrim, startDrawer);
    doc.surfaces = [startDrawer];
    doc.hitStack = [scrim, doc.body, doc.documentElement];
    assert.equal(isFeedbackTriggerHit(asBtn, scrim as unknown as EventTarget, 413, 26), true, 'generic translucent scrim');
    doc.defaultView.gcsCalls = 0;
    assert.equal(isFeedbackTriggerHit(asBtn, scrim as unknown as EventTarget, 300, 200), false, 'outside button rect');
    assert.equal(doc.defaultView.gcsCalls, 0, 'outside-rect pointer hit must not walk ancestor getComputedStyle');

    // Opaque scrim or scrim with content is not treated as pass-through.
    scrim.styleMap['backgroundColor'] = 'rgb(10, 10, 10)';
    assert.equal(isFeedbackTriggerHit(asBtn, scrim as unknown as EventTarget, 413, 26), false, 'opaque cover');
    scrim.styleMap['backgroundColor'] = 'rgba(0, 0, 0, 0.5)';
    scrim.textContent = 'Banner';
    assert.equal(isFeedbackTriggerHit(asBtn, scrim as unknown as EventTarget, 413, 26), false, 'non-empty cover');
    scrim.textContent = '';

    // Scrimless inert modal (e.g. modal <imp-popover>) falls through to body.
    doc.hitStack = [doc.body, doc.documentElement];
    assert.equal(isFeedbackTriggerHit(asBtn, doc.body as unknown as EventTarget, 413, 26), true, 'inert ancestor');

    // Modal <dialog> ::backdrop passes through, unless dialog box or an inert end drawer covers the button.
    const dlg = new FakeNode('dialog', doc);
    dlg.setAttribute('open', '');
    dlg.modal = true;
    dlg.box = rect(40, 200, 360, 300);
    doc.body.append(dlg);
    doc.surfaces = [startDrawer, dlg];
    doc.hitStack = [dlg, doc.documentElement];
    assert.equal(isFeedbackTriggerHit(asBtn, dlg as unknown as EventTarget, 413, 26), true, 'modal dialog ::backdrop');

    const endDrawer = new FakeNode('imp-drawer', doc);
    endDrawer.inert = true;
    endDrawer.box = rect(143, 0, 300, 862);
    doc.body.append(endDrawer);
    doc.surfaces = [endDrawer, dlg];
    assert.equal(isFeedbackTriggerHit(asBtn, dlg as unknown as EventTarget, 413, 26), false, 'inert end drawer occludes button');

    doc.surfaces = [dlg];
    dlg.box = rect(0, 0, 443, 862);
    assert.equal(isFeedbackTriggerHit(asBtn, dlg as unknown as EventTarget, 413, 26), false, 'inside dialog surface');
  });

  it('ref-count-holds nested auto/hint popovers while muting flip events and preserving scroll + focus', () => {
    const { doc, asDoc } = makeScene();
    const p1 = new FakeNode('div', doc);
    p1.setAttribute('popover', 'auto');
    p1.popoverOpen = true;
    p1.scrollTop = 64;
    const inp = new FakeNode('input', doc);
    const p2 = new FakeNode('div', doc);
    p2.setAttribute('popover', '');
    p2.popoverOpen = true;
    p1.append(inp, p2);
    const manual = new FakeNode('div', doc);
    manual.setAttribute('popover', 'manual');
    manual.popoverOpen = true;
    doc.body.append(p1, manual);
    doc.popovers = [p2, p1, manual];
    doc.activeElement = inp;

    const seen: string[] = [];
    p1.addEventListener('beforetoggle', () => seen.push('p1'));
    p2.addEventListener('beforetoggle', () => seen.push('p2'));
    inp.addEventListener('blur', () => seen.push('blur'));

    const rel1 = holdAutoPopovers(asDoc);
    const rel2 = holdAutoPopovers(asDoc);
    assert.equal(p1.getAttribute('popover'), 'manual');
    assert.equal(p2.getAttribute('popover'), 'manual');
    assert.equal(p1.popoverOpen && p2.popoverOpen, true);
    assert.equal(p1.scrollTop, 64);
    assert.equal(doc.activeElement, inp);
    assert.deepEqual(seen, []);

    rel1();
    rel1(); // idempotent
    assert.equal(p1.getAttribute('popover'), 'manual', 'still held by second caller');

    rel2();
    assert.equal(p1.getAttribute('popover'), 'auto');
    assert.equal(p2.getAttribute('popover'), '');
    assert.equal(manual.getAttribute('popover'), 'manual');
    assert.equal(p1.popoverOpen && p2.popoverOpen, true);
    assert.equal(p1.scrollTop, 64);
    assert.equal(doc.activeElement, inp);
    assert.deepEqual(seen, []);
    assert.equal(doc.defaultView.count(), 0, 'no leaked mute listeners');
  });

  it('intercepts scrim taps, swallows drag-off without opening or dismissing, honors abort, and keeps contracts', async () => {
    const { doc, shell, btn, asBtn } = makeScene();
    shell.inert = true;
    const scrim = new FakeNode('div', doc);
    scrim.setAttribute('data-focus-live', 'scrim');
    scrim.box = rect(0, 0, 443, 862);
    doc.body.append(scrim);
    doc.hitStack = [scrim, doc.body, doc.documentElement];

    const ac = new AbortController();
    const activations: string[] = [];
    let docDowns = 0;
    let scrimClicks = 0;
    let resolveOpen: (() => void) | null = null;
    attachFeedbackTriggerGuard({
      button: asBtn,
      isActive: () => true,
      onActivate: (src) => {
        activations.push(src);
        return new Promise<void>((r) => { resolveOpen = r; });
      },
      signal: ac.signal,
    });
    doc.addEventListener('pointerdown', () => { docDowns++; }, true);
    scrim.addEventListener('click', () => { scrimClicks++; });

    // Drag-off starting on scrim over button and releasing outside: neither opens nor dismisses.
    const pd1 = doc.dispatch(mkEv('pointerdown', scrim, { clientX: 413, clientY: 26, pointerId: 3 }));
    assert.equal(pd1.defaultPrevented && pd1.stopped, true);
    doc.dispatch(mkEv('pointerup', scrim, { clientX: 200, clientY: 200, pointerId: 3 }));
    doc.dispatch(mkEv('click', scrim, { clientX: 200, clientY: 200, detail: 1 }));
    assert.deepEqual({ activations, docDowns, scrimClicks }, { activations: [], docDowns: 0, scrimClicks: 0 });

    // Clean tap through scrim over button activates feedback and suppresses scrim/doc dismiss.
    const pop = new FakeNode('div', doc);
    pop.setAttribute('popover', 'auto');
    pop.popoverOpen = true;
    doc.popovers = [pop];
    doc.dispatch(mkEv('pointerdown', scrim, { clientX: 413, clientY: 26, pointerId: 4 }));
    assert.equal(pop.getAttribute('popover'), 'manual');
    doc.dispatch(mkEv('pointerup', scrim, { clientX: 413, clientY: 26, pointerId: 4 }));
    doc.dispatch(mkEv('click', scrim, { clientX: 413, clientY: 26, detail: 1 }));
    assert.deepEqual({ activations, docDowns, scrimClicks }, { activations: ['pointer'], docDowns: 0, scrimClicks: 0 });
    assert.equal(pop.getAttribute('popover'), 'manual', 'held while async activation is pending');
    resolveOpen!();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(pop.getAttribute('popover'), 'auto', 'released once activation settles');

    // Programmatic/keyboard click on button reports keyboard; outside scrim tap passes through.
    doc.dispatch(mkEv('click', btn, { detail: 0, clientX: 0, clientY: 0 }));
    resolveOpen!();
    doc.dispatch(mkEv('pointerdown', scrim, { clientX: 300, clientY: 300, pointerId: 5 }));
    doc.dispatch(mkEv('click', scrim, { clientX: 300, clientY: 300, detail: 1 }));
    assert.deepEqual({ activations, docDowns, scrimClicks }, { activations: ['pointer', 'keyboard'], docDowns: 1, scrimClicks: 1 });

    // Abort removes all guard listeners cleanly.
    ac.abort();
    assert.equal(doc.defaultView.count(), 0);
    assert.equal(btn.count(), 0);

    // Every in-scope dismiss handler honors [data-imp-preserve-overlays].
    for (const rel of [
      'packages/workbench/ui/omnibox.ts',
      'clients/web/components/popover.ts',
      'clients/web/components/tooltip.ts',
      'clients/web/components/split.ts',
      'clients/web/components/table.ts',
      'clients/web/components/menu.ts',
      'clients/web/components/select.ts',
      'clients/web/components/toolbar.ts',
      'clients/web/components/composer.ts',
      'clients/web/components/omnibox.ts',
    ]) {
      const src = readFileSync(resolve(REPO_ROOT, rel), 'utf8');
      assert.match(src, /data-imp-preserve-overlays/, `${rel} must honor [data-imp-preserve-overlays]`);
    }
  });
});
