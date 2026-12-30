// Deterministic unit tests for shared composer send-focus retention and mobile
// touch-scroll keyboard dismissal (task-394).
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { after, before, describe, it } from 'node:test';

type ListenerEntry = {
  readonly fn: (ev: unknown) => void;
  readonly capture: boolean;
  readonly passive: boolean | undefined;
};

class FakeTarget {
  readonly listeners = new Map<string, ListenerEntry[]>();
  readonly added: Array<{ type: string; capture: boolean; passive: boolean | undefined }> = [];

  addEventListener(type: string, fn: (ev: unknown) => void, opts?: AddEventListenerOptions | boolean): void {
    const capture = typeof opts === 'boolean' ? opts : Boolean(opts?.capture);
    const passive = typeof opts === 'object' ? opts?.passive : undefined;
    const signal = typeof opts === 'object' ? opts?.signal : undefined;
    if (signal?.aborted) return;
    const entry: ListenerEntry = { fn, capture, passive };
    const list = this.listeners.get(type) ?? [];
    list.push(entry);
    this.listeners.set(type, list);
    this.added.push({ type, capture, passive });
    signal?.addEventListener('abort', () => this.removeEventListener(type, fn, capture), { once: true });
  }

  removeEventListener(type: string, fn: (ev: unknown) => void, opts?: EventListenerOptions | boolean): void {
    const capture = typeof opts === 'boolean' ? opts : Boolean(opts?.capture);
    const list = this.listeners.get(type);
    if (!list) return;
    const next = list.filter((e) => e.fn !== fn || e.capture !== capture);
    if (next.length) this.listeners.set(type, next);
    else this.listeners.delete(type);
  }

  emit(type: string, ev: Record<string, unknown>, captureOnly?: boolean): void {
    const list = [...(this.listeners.get(type) ?? [])];
    for (const e of list) {
      if (captureOnly !== undefined && e.capture !== captureOnly) continue;
      e.fn(ev);
    }
  }

  listenerCount(): number {
    let n = 0;
    for (const list of this.listeners.values()) n += list.length;
    return n;
  }
}

class FakeEl extends FakeTarget {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly attrs = new Map<string, string>();
  parentElement: FakeEl | null = null;
  ownerDocument: FakeDoc | null = null;
  isConnected = true;
  isContentEditable = false;
  disabled = false;
  type = 'text';
  value = '';
  scrollTop = 0;
  scrollHeight = 0;
  clientHeight = 0;
  overflowY = 'visible';
  blurCount = 0;
  focusCount = 0;
  lastSel: [number, number] | null = null;
  rect = { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };

  constructor(tag: string, attrs: Record<string, string> = {}) {
    super();
    this.tagName = tag.toUpperCase();
    for (const [k, v] of Object.entries(attrs)) this.attrs.set(k, v);
    if (attrs['contenteditable'] === 'true') this.isContentEditable = true;
  }

  append(...kids: FakeEl[]): void {
    for (const k of kids) {
      k.parentElement = this;
      k.ownerDocument = this.ownerDocument;
      k.propagateDoc(this.ownerDocument);
    }
  }

  private propagateDoc(doc: FakeDoc | null): void {
    this.ownerDocument = doc;
  }

  getAttribute(k: string): string | null {
    return this.attrs.get(k) ?? null;
  }

  hasAttribute(k: string): boolean {
    return this.attrs.has(k);
  }

  contains(other: unknown): boolean {
    let cur = other as { parentElement?: FakeEl | null } | null;
    while (cur) {
      if (cur === this) return true;
      cur = cur.parentElement ?? null;
    }
    return false;
  }

  matchesSimple(sel: string): boolean {
    const s = sel.trim();
    if (!s) return false;
    const notM = /^([^:]+):not\(\[([^=\]]+)="([^"]*)"\]\)$/.exec(s);
    if (notM) {
      return this.matchesSimple(notM[1]!) && this.attrs.get(notM[2]!) !== notM[3]!;
    }
    const attrEq = /^\[([^=\]]+)="([^"]*)"\]$/.exec(s);
    if (attrEq) return this.attrs.get(attrEq[1]!) === attrEq[2]!;
    const attrHas = /^\[([^=\]]+)\]$/.exec(s);
    if (attrHas) return this.attrs.has(attrHas[1]!);
    return this.tagName.toLowerCase() === s.toLowerCase();
  }

  closest(selector: string): FakeEl | null {
    const parts = selector.split(',');
    for (let cur: FakeEl | null = this; cur; cur = cur.parentElement) {
      if (parts.some((p) => cur!.matchesSimple(p))) return cur;
    }
    return null;
  }

  focus(): void {
    this.focusCount++;
    if (this.ownerDocument) this.ownerDocument.activeElement = this;
  }

  blur(): void {
    this.blurCount++;
    if (this.ownerDocument?.activeElement === this) {
      this.ownerDocument.activeElement = this.ownerDocument.body;
    }
  }

  setSelectionRange(start: number, end: number): void {
    this.lastSel = [start, end];
  }

  getBoundingClientRect(): { left: number; top: number; right: number; bottom: number; width: number; height: number } {
    return this.rect;
  }
}

class FakeWin extends FakeTarget {
  innerWidth = 375;
  innerHeight = 812;
  coarse = true;
  visualViewport: { width: number; height: number; offsetTop: number; scale: number } | null = null;
  document: FakeDoc | null = null;

  matchMedia(_q: string): { matches: boolean } {
    return { matches: this.coarse };
  }

  getComputedStyle(el: FakeEl): { overflowY: string; getPropertyValue: () => string } {
    return { overflowY: el.overflowY, getPropertyValue: () => '' };
  }
}

class FakeDoc extends FakeTarget {
  readonly documentElement = new FakeEl('html');
  readonly body = new FakeEl('body');
  readonly defaultView: FakeWin;
  activeElement: FakeEl | null = null;
  hidden = false;

  constructor(win: FakeWin) {
    super();
    this.defaultView = win;
    win.document = this;
    this.documentElement.ownerDocument = this;
    this.body.ownerDocument = this;
    this.body.parentElement = this.documentElement;
    this.activeElement = this.body;
  }
}

function mkCancelable(type: string, button = 0): { type: string; button: number; cancelable: boolean; prevented: boolean; preventDefault: () => void } {
  const ev = {
    type,
    button,
    cancelable: true,
    prevented: false,
    preventDefault() { ev.prevented = true; },
  };
  return ev;
}

function mkTouch(x: number, y: number, id = 1): { identifier: number; clientX: number; clientY: number } {
  return { identifier: id, clientX: x, clientY: y };
}

describe('omnibox/composer focus retention & mobile scroll-to-dismiss (task-394)', () => {
  let hook: ReturnType<typeof registerHooks> | null = null;
  let hadHtml = false;
  let hadEl = false;

  before(() => {
    const g = globalThis as Record<string, unknown>;
    hadHtml = 'HTMLElement' in g;
    hadEl = 'Element' in g;
    if (!hadEl) g['Element'] = FakeEl;
    if (!hadHtml) g['HTMLElement'] = FakeEl;
    hook = registerHooks({
      resolve(specifier, context, nextResolve) {
        if (specifier.startsWith('../core/') && specifier.endsWith('.js') && context.parentURL?.includes('/clients/web/components/dist/')) {
          return nextResolve(specifier.replace('../core/', '../../core/dist/'), context);
        }
        return nextResolve(specifier, context);
      },
    });
  });

  after(() => {
    hook?.deregister();
    const g = globalThis as Record<string, unknown>;
    if (!hadHtml) delete g['HTMLElement'];
    if (!hadEl) delete g['Element'];
  });

  it('attachSendFocusGuard prevents focus steal only for primary presses while input is focused and retainComposerFocus never steals from other controls', async () => {
    const helpers = (await import('../components/dist/omnibox_helpers.js')) as Record<string, unknown>;
    const attachSendFocusGuard = helpers['attachSendFocusGuard'] as (
      btn: HTMLElement,
      getInput: () => HTMLElement | null,
      signal: AbortSignal,
      enabled?: () => boolean,
    ) => () => boolean;
    const retainComposerFocus = helpers['retainComposerFocus'] as (
      inp: (HTMLElement & { readonly value: string; setSelectionRange(s: number, e: number): void }) | null,
      sendBtn?: HTMLElement | null,
    ) => void;
    assert.equal(typeof attachSendFocusGuard, 'function', 'omnibox_helpers must export attachSendFocusGuard');
    assert.equal(typeof retainComposerFocus, 'function', 'omnibox_helpers must export retainComposerFocus');

    const win = new FakeWin();
    const doc = new FakeDoc(win);
    const inp = new FakeEl('div', { contenteditable: 'true' });
    const btn = new FakeEl('button');
    const other = new FakeEl('input');
    doc.body.append(inp, btn, other);
    const ac = new AbortController();
    let enabled = true;
    const take = attachSendFocusGuard(
      btn as unknown as HTMLElement,
      () => inp as unknown as HTMLElement,
      ac.signal,
      () => enabled,
    );

    // Unfocused: does not preventDefault or arm.
    const pdUnf = mkCancelable('pointerdown', 0);
    btn.emit('pointerdown', pdUnf);
    assert.equal(pdUnf.prevented, false);
    assert.equal(take(), false);

    // Focused + secondary button: ignored.
    inp.focus();
    const pdRight = mkCancelable('pointerdown', 2);
    btn.emit('pointerdown', pdRight);
    assert.equal(pdRight.prevented, false);
    assert.equal(take(), false);

    // Focused + disabled (e.g. search/modal mode): ignored.
    enabled = false;
    const pdOff = mkCancelable('pointerdown', 0);
    btn.emit('pointerdown', pdOff);
    assert.equal(pdOff.prevented, false);
    assert.equal(take(), false);
    enabled = true;

    // Focused + primary pointerdown & fallback mousedown: both prevented, armed once.
    const pd = mkCancelable('pointerdown', 0);
    const md = mkCancelable('mousedown', 0);
    btn.emit('pointerdown', pd);
    btn.emit('mousedown', md);
    btn.emit('pointerup', { type: 'pointerup' });
    assert.equal(pd.prevented, true);
    assert.equal(md.prevented, true);
    assert.equal(take(), true);
    assert.equal(take(), false, 'consume resets armed state');

    // pointercancel clears armed state.
    btn.emit('pointerdown', mkCancelable('pointerdown', 0));
    btn.emit('pointercancel', { type: 'pointercancel' });
    assert.equal(take(), false);

    // retainComposerFocus keeps caret when focused, recovers from body/sendBtn, and never steals from `other`.
    inp.value = 'abc';
    const focusBefore = inp.focusCount;
    retainComposerFocus(inp as unknown as HTMLTextAreaElement, btn as unknown as HTMLElement);
    assert.equal(inp.focusCount, focusBefore, 'already focused input is not re-focused');
    assert.deepEqual(inp.lastSel, [3, 3]);

    doc.activeElement = btn;
    inp.value = '';
    retainComposerFocus(inp as unknown as HTMLTextAreaElement, btn as unknown as HTMLElement);
    assert.equal(doc.activeElement, inp);
    assert.deepEqual(inp.lastSel, [0, 0]);

    doc.activeElement = doc.body;
    retainComposerFocus(inp as unknown as HTMLTextAreaElement, btn as unknown as HTMLElement);
    assert.equal(doc.activeElement, inp);

    doc.activeElement = other;
    retainComposerFocus(inp as unknown as HTMLTextAreaElement, btn as unknown as HTMLElement);
    assert.equal(doc.activeElement, other, 'must not steal focus from another focused control');

    ac.abort();
    assert.equal(btn.listenerCount(), 0, 'zero leaked listeners on abort');
    assert.equal(doc.body.listenerCount(), 0, 'zero leaked parent listeners on abort');
  });

  it('attachSendFocusGuard keeps focus on disabled/inactive send (parent pass-through, 44x44 corners, touchend, overlay) without arming or stealing focus', async () => {
    const helpers = (await import('../components/dist/omnibox_helpers.js')) as Record<string, unknown>;
    const attachSendFocusGuard = helpers['attachSendFocusGuard'] as (
      btn: HTMLElement,
      getInput: () => HTMLElement | null,
      signal: AbortSignal,
      enabled?: () => boolean,
    ) => () => boolean;

    const win = new FakeWin();
    const doc = new FakeDoc(win);
    const inp = new FakeEl('div', { contenteditable: 'true' });
    const actions = new FakeEl('div', { 'data-part': 'actions' });
    const mic = new FakeEl('button', { 'data-part': 'mic' });
    const btn = new FakeEl('button', { 'data-part': 'send' });
    const other = new FakeEl('button');
    mic.rect = { left: 260, top: 400, right: 304, bottom: 444, width: 44, height: 44 };
    btn.rect = { left: 308, top: 400, right: 352, bottom: 444, width: 44, height: 44 };
    actions.append(mic, btn);
    doc.body.append(inp, actions, other);

    const ac = new AbortController();
    let enabled = true;
    const take = attachSendFocusGuard(
      btn as unknown as HTMLElement,
      () => inp as unknown as HTMLElement,
      ac.signal,
      () => enabled,
    );

    // Every touchstart / touchcancel listener must stay passive: true (never blocks scrolling).
    for (const rec of [...actions.added, ...btn.added]) {
      if (rec.type === 'touchstart' || rec.type === 'touchcancel') {
        assert.equal(rec.passive, true, `${rec.type} listener must be passive: true`);
      }
    }

    const mkPtr = (type: string, target: FakeEl, x: number, y: number, button = 0) => {
      const ev = {
        type, target, clientX: x, clientY: y, button, cancelable: true, prevented: false,
        preventDefault() { ev.prevented = true; },
      };
      return ev;
    };
    const mkTouchEv = (type: string, target: FakeEl, x: number, y: number, id = 1) => {
      const t = mkTouch(x, y, id);
      const ev = {
        type, target, touches: type === 'touchstart' ? [t] : [], changedTouches: [t],
        cancelable: true, prevented: false,
        preventDefault() { ev.prevented = true; },
      };
      return ev;
    };

    // 1. Disabled send with pointer-events: none -> events hit `actions` at center and outer 44x44 corners.
    btn.disabled = true;
    inp.focus();
    for (const [x, y] of [[330, 422], [309, 401], [351, 443]] as const) {
      const pd = mkPtr('pointerdown', actions, x, y, 0);
      const md = mkPtr('mousedown', actions, x, y, 0);
      const ts = mkTouchEv('touchstart', actions, x, y);
      const te = mkTouchEv('touchend', actions, x, y);
      actions.emit('pointerdown', pd, true);
      actions.emit('mousedown', md, true);
      actions.emit('touchstart', ts, true);
      actions.emit('touchend', te, true);
      assert.equal(pd.prevented, true, `disabled pointerdown at (${x},${y}) must preventDefault`);
      assert.equal(md.prevented, true, `disabled mousedown at (${x},${y}) must preventDefault`);
      assert.equal(ts.prevented, false, `passive touchstart at (${x},${y}) must not preventDefault`);
      assert.equal(te.prevented, true, `disabled touchend at (${x},${y}) must preventDefault`);
      assert.equal(take(), false, 'disabled tap must never arm armedUntil');
    }

    // 2. Slight finger jitter (<= 10px) ending just outside rect still cancels touchend; drag (> 10px) does NOT.
    actions.emit('touchstart', mkTouchEv('touchstart', actions, 351, 422), true);
    const teJitter = mkTouchEv('touchend', actions, 355, 422);
    actions.emit('touchend', teJitter, true);
    assert.equal(teJitter.prevented, true, 'sub-slop finger jitter on disabled send keeps focus');
    actions.emit('touchstart', mkTouchEv('touchstart', actions, 330, 422), true);
    const teDrag = mkTouchEv('touchend', actions, 330, 446);
    actions.emit('touchend', teDrag, true);
    assert.equal(teDrag.prevented, false, 'scroll drag >10px must not cancel touchend');

    // 3. Disabled send in overlay/page-search (enabled() === false) and aria-busy="true" still prevent blur without arming.
    enabled = false;
    const pdOverlay = mkPtr('pointerdown', actions, 330, 422, 0);
    const teOverlay = mkTouchEv('touchend', actions, 330, 422);
    actions.emit('pointerdown', pdOverlay, true);
    actions.emit('touchend', teOverlay, true);
    assert.equal(pdOverlay.prevented, true, 'disabled send in overlay/page-search prevents blur');
    assert.equal(teOverlay.prevented, true, 'disabled send touchend in overlay/page-search prevents blur');
    assert.equal(take(), false, 'disabled overlay tap must not arm');
    enabled = true;

    btn.disabled = false;
    btn.attrs.set('aria-busy', 'true');
    const pdBusy = mkPtr('pointerdown', actions, 330, 422, 0);
    const teBusy = mkTouchEv('touchend', actions, 330, 422);
    actions.emit('pointerdown', pdBusy, true);
    actions.emit('touchend', teBusy, true);
    assert.equal(pdBusy.prevented, true, 'aria-busy send prevents blur');
    assert.equal(teBusy.prevented, true, 'aria-busy send touchend prevents blur');
    assert.equal(take(), false, 'aria-busy tap must not arm');
    // Search/page-search close button stays enabled (disabled=false) even while aria-busy="true": do not cancel touchend.
    enabled = false;
    const teSearchBusy = mkTouchEv('touchend', btn, 330, 422);
    actions.emit('touchend', teSearchBusy, true);
    assert.equal(teSearchBusy.prevented, false, 'enabled search close button with aria-busy does not cancel touchend');
    enabled = true;
    btn.attrs.delete('aria-busy');
    btn.disabled = true;

    // 4. Secondary mouse button on disabled send is ignored.
    const pdRight = mkPtr('pointerdown', actions, 330, 422, 2);
    actions.emit('pointerdown', pdRight, true);
    assert.equal(pdRight.prevented, false, 'right-click on disabled send ignored');

    // 5. Sibling button (`mic`) and empty parent space outside `btn` rect are untouched.
    const pdMic = mkPtr('pointerdown', mic, 280, 422, 0);
    const teMic = mkTouchEv('touchend', mic, 280, 422);
    actions.emit('pointerdown', pdMic, true);
    actions.emit('touchend', teMic, true);
    assert.equal(pdMic.prevented, false, 'sibling mic pointerdown untouched');
    assert.equal(teMic.prevented, false, 'sibling mic touchend untouched');

    const pdGap = mkPtr('pointerdown', actions, 200, 422, 0);
    actions.emit('pointerdown', pdGap, true);
    assert.equal(pdGap.prevented, false, 'parent area outside send rect untouched');

    // 6. Hidden/zero-size disabled send (e.g. commands-only mode) does not intercept parent events.
    btn.rect = { left: 0, top: 0, right: 0, bottom: 0, width: 0, height: 0 };
    const pdHidden = mkPtr('pointerdown', actions, 0, 0, 0);
    actions.emit('pointerdown', pdHidden, true);
    assert.equal(pdHidden.prevented, false, 'zero-size hidden send must not intercept');
    btn.rect = { left: 308, top: 400, right: 352, bottom: 444, width: 44, height: 44 };

    // 7. Unfocused input (body or another button focused): never prevents or steals focus.
    doc.activeElement = other;
    const focusBefore = inp.focusCount;
    const pdUnf = mkPtr('pointerdown', actions, 330, 422, 0);
    const teUnf = mkTouchEv('touchend', actions, 330, 422);
    actions.emit('pointerdown', pdUnf, true);
    actions.emit('touchend', teUnf, true);
    assert.equal(pdUnf.prevented, false, 'unfocused disabled send does not preventDefault');
    assert.equal(teUnf.prevented, false, 'unfocused disabled send touchend does not preventDefault');
    assert.equal(doc.activeElement, other, 'unfocused disabled send never steals focus');
    assert.equal(inp.focusCount, focusBefore);

    // 8. Flipping enabled: touchend is NOT canceled on enabled send, and armedUntil works cleanly.
    inp.focus();
    btn.disabled = false;
    assert.equal(take(), false, 'no stale arm carried over from disabled taps');
    const pdEn = mkPtr('pointerdown', btn, 330, 422, 0);
    const teEn = mkTouchEv('touchend', btn, 330, 422);
    actions.emit('pointerdown', pdEn, true);
    btn.emit('pointerdown', pdEn);
    actions.emit('touchend', teEn, true);
    btn.emit('touchend', teEn);
    assert.equal(pdEn.prevented, true, 'enabled send prevents pointerdown focus steal');
    assert.equal(teEn.prevented, false, 'enabled send never cancels touchend (click/attachPress must run)');
    assert.equal(take(), true, 'enabled send arms focus retention');

    ac.abort();
    assert.equal(btn.listenerCount(), 0, 'zero leaked btn listeners on abort');
    assert.equal(actions.listenerCount(), 0, 'zero leaked parent listeners on abort');
  });

  it('shouldDismissKeyboardOnSend & settleComposerFocusAfterSend blur on mobile phones (<=768px coarse) and retain focus on desktop/tablet/fine-pointer', async () => {
    const helpers = (await import('../components/dist/omnibox_helpers.js')) as Record<string, unknown>;
    const DISMISS_KEYBOARD_ON_SEND_MEDIA = helpers['DISMISS_KEYBOARD_ON_SEND_MEDIA'] as string;
    const shouldDismissKeyboardOnSend = helpers['shouldDismissKeyboardOnSend'] as (
      view?: { readonly innerWidth?: number; readonly matchMedia?: (q: string) => { readonly matches: boolean } } | null,
    ) => boolean;
    const dismissComposerFocus = helpers['dismissComposerFocus'] as (
      inp: HTMLElement | null,
      sendBtn?: HTMLElement | null,
    ) => void;
    const settleComposerFocusAfterSend = helpers['settleComposerFocusAfterSend'] as (
      inp: (HTMLElement & { readonly value: string; setSelectionRange(s: number, e: number): void }) | null,
      sendBtn?: HTMLElement | null,
      wasFocused?: boolean,
    ) => void;

    assert.equal(typeof DISMISS_KEYBOARD_ON_SEND_MEDIA, 'string', 'omnibox_helpers must export DISMISS_KEYBOARD_ON_SEND_MEDIA');
    assert.match(DISMISS_KEYBOARD_ON_SEND_MEDIA, /\(max-width:\s*768px\)/);
    assert.match(DISMISS_KEYBOARD_ON_SEND_MEDIA, /\((?:any-)?pointer:\s*coarse\)/);
    assert.equal(typeof shouldDismissKeyboardOnSend, 'function', 'omnibox_helpers must export shouldDismissKeyboardOnSend');
    assert.equal(typeof dismissComposerFocus, 'function', 'omnibox_helpers must export dismissComposerFocus');
    assert.equal(typeof settleComposerFocusAfterSend, 'function', 'omnibox_helpers must export settleComposerFocusAfterSend');

    // Boundary matrix: mobile phone coarse <=768px blurs; desktop, narrow fine-pointer, touch laptop, and tablet keep focus.
    assert.equal(shouldDismissKeyboardOnSend(null), false);
    assert.equal(shouldDismissKeyboardOnSend({}), false);
    assert.equal(shouldDismissKeyboardOnSend({ innerWidth: 375, matchMedia: () => ({ matches: true }) }), true, '375px coarse phone');
    assert.equal(shouldDismissKeyboardOnSend({ innerWidth: 443, matchMedia: () => ({ matches: true }) }), true, '443px coarse phone');
    assert.equal(shouldDismissKeyboardOnSend({ innerWidth: 768, matchMedia: () => ({ matches: true }) }), true, '768px coarse mobile boundary');
    assert.equal(shouldDismissKeyboardOnSend({ innerWidth: 600, matchMedia: () => ({ matches: false }) }), false, 'narrow fine-pointer desktop');
    assert.equal(shouldDismissKeyboardOnSend({ innerWidth: 769, matchMedia: () => ({ matches: true }) }), false, '769px tablet with coarse pointer');
    assert.equal(shouldDismissKeyboardOnSend({ innerWidth: 1024, matchMedia: () => ({ matches: true }) }), false, '1024px tablet / hardware keyboard');
    assert.equal(shouldDismissKeyboardOnSend({ innerWidth: 1440, matchMedia: () => ({ matches: false }) }), false, '1440px desktop fine pointer');
    assert.equal(shouldDismissKeyboardOnSend({ innerWidth: 1440, matchMedia: () => ({ matches: true }) }), false, '1440px desktop touch laptop');

    // Mobile phone (375x812 coarse): settleComposerFocusAfterSend blurs active input or sendBtn once, never steals focus when unfocused or on other controls.
    const mobWin = new FakeWin();
    mobWin.innerWidth = 375;
    mobWin.coarse = true;
    const mobDoc = new FakeDoc(mobWin);
    const mobInp = new FakeEl('div', { contenteditable: 'true' });
    const mobChild = new FakeEl('p');
    mobInp.append(mobChild);
    const mobBtn = new FakeEl('button');
    const mobOther = new FakeEl('input');
    mobDoc.body.append(mobInp, mobBtn, mobOther);

    mobInp.focus();
    settleComposerFocusAfterSend(mobInp as unknown as HTMLTextAreaElement, mobBtn as unknown as HTMLElement, true);
    assert.equal(mobDoc.activeElement, mobDoc.body, 'mobile send blurs focused input');
    assert.equal(mobInp.blurCount, 1);

    // Calling settle again when already blurred is a no-op (no double blur, no focus flash).
    const mobFocusBefore = mobInp.focusCount;
    settleComposerFocusAfterSend(mobInp as unknown as HTMLTextAreaElement, mobBtn as unknown as HTMLElement, false);
    assert.equal(mobDoc.activeElement, mobDoc.body);
    assert.equal(mobInp.blurCount, 1);
    assert.equal(mobInp.focusCount, mobFocusBefore, 'unfocused mobile send never flashes focus');

    // If sendBtn somehow held focus (e.g. synthetic click), dismissComposerFocus blurs it without focusing input.
    mobBtn.focus();
    settleComposerFocusAfterSend(mobInp as unknown as HTMLTextAreaElement, mobBtn as unknown as HTMLElement, true);
    assert.equal(mobDoc.activeElement, mobDoc.body, 'mobile send blurs focused send button');
    assert.equal(mobBtn.blurCount, 1);
    assert.equal(mobInp.focusCount, mobFocusBefore);

    // Unrelated focused control is untouched.
    mobOther.focus();
    settleComposerFocusAfterSend(mobInp as unknown as HTMLTextAreaElement, mobBtn as unknown as HTMLElement, false);
    assert.equal(mobDoc.activeElement, mobOther);
    assert.equal(mobOther.blurCount, 0);

    // Desktop (1440x900 fine): settleComposerFocusAfterSend retains focus & caret with 0 blurs when wasFocused=true, and stays unfocused when wasFocused=false.
    const deskWin = new FakeWin();
    deskWin.innerWidth = 1440;
    deskWin.coarse = false;
    const deskDoc = new FakeDoc(deskWin);
    const deskInp = new FakeEl('textarea');
    const deskBtn = new FakeEl('button');
    deskDoc.body.append(deskInp, deskBtn);

    deskInp.focus();
    deskInp.value = '';
    settleComposerFocusAfterSend(deskInp as unknown as HTMLTextAreaElement, deskBtn as unknown as HTMLElement, true);
    assert.equal(deskDoc.activeElement, deskInp, 'desktop send retains input focus');
    assert.equal(deskInp.blurCount, 0);
    assert.deepEqual(deskInp.lastSel, [0, 0]);

    deskInp.blur();
    const deskFocusCount = deskInp.focusCount;
    settleComposerFocusAfterSend(deskInp as unknown as HTMLTextAreaElement, deskBtn as unknown as HTMLElement, false);
    assert.equal(deskDoc.activeElement, deskDoc.body, 'unfocused desktop send stays unfocused');
    assert.equal(deskInp.focusCount, deskFocusCount);
  });

  it('attachKeyboardScrollDismiss blurs once on downward drag or active scrollTop advance and ignores noise/exclusions/desktop', async () => {
    const mod = (await import('../components/dist/scroll_helpers.js')) as Record<string, unknown>;
    const attach = mod['attachKeyboardScrollDismiss'] as (
      host: HTMLElement,
      opts?: { readonly signal?: AbortSignal; readonly onDismiss?: (el: HTMLElement) => void },
    ) => () => void;
    const isActive = mod['isKeyboardDismissActive'] as (doc: Document | null | undefined) => boolean;
    assert.equal(typeof attach, 'function', 'scroll_helpers must export attachKeyboardScrollDismiss');
    assert.equal(typeof isActive, 'function', 'scroll_helpers must export isKeyboardDismissActive');

    const win = new FakeWin();
    const doc = new FakeDoc(win);
    const shell = new FakeEl('imp-shell');
    const main = new FakeEl('main', { 'data-slot': 'main' });
    const sc = new FakeEl('imp-scroll');
    sc.overflowY = 'auto';
    sc.scrollHeight = 1000;
    sc.clientHeight = 400;
    sc.scrollTop = 600; // at max scroll
    const row = new FakeEl('div');
    const bot = new FakeEl('footer', { 'data-slot': 'bottombar' });
    const omni = new FakeEl('imp-omnibox');
    const inp = new FakeEl('div', { contenteditable: 'true' });
    const popup = new FakeEl('div', { popover: 'manual', 'data-part': 'popup' });
    const tray = new FakeEl('div', { 'data-part': 'attach-tray' });
    const dlg = new FakeEl('imp-dialog');
    const modalDrawer = new FakeEl('imp-drawer');
    const dockedDrawer = new FakeEl('imp-drawer', { pin: 'docked' });
    const dockedRow = new FakeEl('div');
    const listBox = new FakeEl('imp-list', { role: 'listbox' });
    const otherTa = new FakeEl('textarea');

    doc.body.append(shell);
    shell.append(main, bot, dlg, modalDrawer, tray, popup);
    main.append(sc, dockedDrawer, listBox, otherTa);
    sc.append(row);
    dockedDrawer.append(dockedRow);
    bot.append(omni);
    omni.append(inp);

    const ac = new AbortController();
    let callbacks = 0;
    attach(shell as unknown as HTMLElement, { signal: ac.signal, onDismiss: () => { callbacks++; } });

    const start = (target: unknown, x: number, y: number, extra: Array<{ identifier: number; clientX: number; clientY: number }> = []) => {
      shell.emit('touchstart', { target, touches: [mkTouch(x, y, 1), ...extra] }, true);
    };
    const move = (x: number, y: number, extra: Array<{ identifier: number; clientX: number; clientY: number }> = []) => {
      doc.emit('touchmove', { touches: [mkTouch(x, y, 1), ...extra] }, true);
    };
    const end = (type: 'touchend' | 'touchcancel' = 'touchend') => {
      doc.emit(type, { touches: [] }, false);
    };
    const reset = () => {
      inp.blurCount = 0;
      callbacks = 0;
      inp.focus();
      win.innerWidth = 375;
      win.innerHeight = 812;
      win.coarse = true;
      win.visualViewport = { width: 375, height: 512, offsetTop: 0, scale: 1 };
      doc.hidden = false;
    };

    // 1. Programmatic scroll without touch never blurs.
    reset();
    sc.scrollTop = 100;
    shell.emit('scroll', { target: sc }, true);
    sc.scrollTop = 600;
    shell.emit('scroll', { target: sc }, true);
    assert.equal(inp.blurCount, 0);
    assert.equal(isActive(doc as unknown as Document), false);

    // 2. Downward finger drag at max scroll blurs strictly once and holds PTR guard until touchend.
    reset();
    start(row, 180, 200);
    assert.equal(isActive(doc as unknown as Document), true, 'PTR guard armed on capture touchstart');
    move(182, 215); // 15px < 16px slop
    assert.equal(inp.blurCount, 0);
    move(182, 216); // 16px downward drag
    assert.equal(inp.blurCount, 1);
    assert.equal(callbacks, 1);
    assert.equal(isActive(doc as unknown as Document), true, 'PTR guard stays active until touchend');
    inp.focus();
    move(182, 260);
    assert.equal(inp.blurCount, 1, 'blurs at most once per gesture');
    end();
    assert.equal(isActive(doc as unknown as Document), false);

    // 3. Text-node target inside content also dismisses.
    reset();
    start({ nodeType: 3, parentElement: row }, 180, 200);
    move(180, 224);
    assert.equal(inp.blurCount, 1);
    end();

    // 4. Upward drag at max scroll does NOT blur, even if SSE appends and bumps scrollTop.
    reset();
    sc.scrollTop = 600;
    start(row, 180, 300);
    sc.scrollHeight = 1200;
    sc.scrollTop = 800;
    move(180, 260);
    shell.emit('scroll', { target: sc }, true);
    end();
    assert.equal(inp.blurCount, 0);

    // 5. Upward drag on scrollable view with room to scroll down blurs on deferred scroll event.
    reset();
    sc.scrollHeight = 1000;
    sc.scrollTop = 100;
    start(row, 180, 300);
    // SSE scroll while finger is still refreshes baseline without blurring.
    sc.scrollTop = 140;
    shell.emit('scroll', { target: sc }, true);
    assert.equal(inp.blurCount, 0);
    move(180, 270); // dy = -30, scrollTop unchanged since SSE baseline
    assert.equal(inp.blurCount, 0);
    sc.scrollTop = 165; // user scroll advances scrollTop
    shell.emit('scroll', { target: sc }, true);
    assert.equal(inp.blurCount, 1);
    end();

    // 6. Upward drag where scrollTop already advanced before touchmove blurs immediately.
    reset();
    sc.scrollTop = 0;
    start(row, 180, 300);
    sc.scrollTop = 25;
    move(180, 275);
    assert.equal(inp.blurCount, 1);
    end();

    // 7. Horizontal swipe (even curving downward later), diagonal tie, and multi-touch do NOT blur.
    reset();
    start(row, 180, 200);
    move(204, 206);
    move(204, 260);
    end();
    assert.equal(inp.blurCount, 0);

    reset();
    start(row, 180, 200);
    move(196, 216);
    end();
    assert.equal(inp.blurCount, 0);

    reset();
    start(row, 180, 200);
    move(180, 230, [mkTouch(220, 230, 2)]);
    end();
    assert.equal(inp.blurCount, 0);

    // 8. <= 20px OS edges (left, right, top, bottom) do NOT arm or blur.
    for (const [x, y] of [[0, 200], [20, 200], [355, 200], [375, 200], [180, 20], [180, 792]] as const) {
      reset();
      start(row, x, y);
      assert.equal(isActive(doc as unknown as Document), false, `edge (${x},${y}) must not arm`);
      move(x, y + 40);
      end();
      assert.equal(inp.blurCount, 0, `edge (${x},${y}) must not blur`);
    }

    // 9. Excluded targets preserve focus; docked drawer and imp-list[role="listbox"] DO dismiss.
    for (const target of [inp, omni, bot, popup, tray, dlg, modalDrawer, otherTa]) {
      reset();
      start(target, 180, 200);
      assert.equal(isActive(doc as unknown as Document), false, `${target.tagName} must not arm`);
      move(180, 240);
      end();
      assert.equal(inp.blurCount, 0, `${target.tagName} must not blur`);
    }
    for (const target of [dockedRow, listBox]) {
      reset();
      start(target, 180, 200);
      move(180, 240);
      end();
      assert.equal(inp.blurCount, 1, `${target.tagName} should dismiss`);
    }

    // 10. Desktop fine-pointer viewport does NOT blur; coarse tablet (1024px) DOES blur.
    reset();
    win.innerWidth = 1440;
    win.innerHeight = 900;
    win.coarse = false;
    win.visualViewport = null;
    start(row, 400, 300);
    move(400, 360);
    end();
    assert.equal(inp.blurCount, 0);

    reset();
    win.innerWidth = 1024;
    win.innerHeight = 768;
    win.coarse = true;
    win.visualViewport = null;
    start(row, 400, 300);
    move(400, 360);
    end();
    assert.equal(inp.blurCount, 1);

    // 11. Cancellation via touchcancel, window blur, visibilitychange, and abort clears PTR guard & leaks 0 listeners.
    reset();
    start(row, 180, 200);
    end('touchcancel');
    assert.equal(isActive(doc as unknown as Document), false);

    reset();
    start(row, 180, 200);
    win.emit('blur', {});
    assert.equal(isActive(doc as unknown as Document), false);

    reset();
    start(row, 180, 200);
    doc.hidden = true;
    doc.emit('visibilitychange', {});
    assert.equal(isActive(doc as unknown as Document), false);

    reset();
    start(row, 180, 200);
    ac.abort();
    assert.equal(isActive(doc as unknown as Document), false);
    assert.equal(shell.listenerCount(), 0);
    assert.equal(doc.listenerCount(), 0);
    assert.equal(win.listenerCount(), 0);

    for (const rec of [...shell.added, ...doc.added, ...win.added]) {
      assert.equal(rec.passive, true, `listener ${rec.type} must be passive: true`);
    }
  });
});
