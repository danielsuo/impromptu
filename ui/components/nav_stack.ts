// Cohort-S Component #98: <imp-nav-stack> — mobile live-child push/pop stack w/ RTL edge swipe-back, CloseWatcher & keepAlive (ui/SPEC.md §§3.1, 7.3 #98).
import { type DrivableHandle, type JsonObject, attachDrivable } from '../core/drivable';
import { getActiveModalRoot, getResponderChain, hasOpenOverlay, isEditableElement, isElementInert, isElementVisible, registerEscapePreemptor } from '../core/focus';
import { APP_EDGE_BACK_MAX_PX, OS_EDGE_GUARD_PX, attachDrag } from '../core/gesture';
import { type SpringController, isReducedMotion, spring } from '../core/motion';
import { emitEvent, moveChild } from './element';
import { shouldSuppressAutoFocus } from './omnibox_helpers';

export const IMP_NAV_STACK_TAG = 'imp-nav-stack' as const;
export type NavPopReason = 'swipe' | 'escape' | 'close-watcher' | 'popstate' | 'command' | 'programmatic';
export interface NavStackEntry { readonly id: string; readonly title?: string; readonly view?: HTMLElement | (() => HTMLElement); }
export interface NavStackPopDetail { readonly id: string; readonly index: number; readonly reason: NavPopReason; }
export type NavStackOnPop = (detail: NavStackPopDetail) => void | boolean;
type CWCtor = new (opts?: { signal?: AbortSignal }) => EventTarget & { destroy(): void };
type ScrollSnap = readonly (readonly [HTMLElement, number, number])[];

const BaseEl = (typeof HTMLElement !== 'undefined' ? HTMLElement : class {}) as typeof HTMLElement;
const DEF_EDGE = 24, COMMIT_RATIO = 0.3, MIN_COMMIT = 56, COMMIT_VEL = 0.55;
const UPGRADE = ['stack', 'onPop', 'edgeWidth', 'keepAlive', 'history'] as const;
const FOCUSABLE = 'a[href],button:not([disabled]),input:not([disabled]):not([type="hidden"]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';
const NO_SWIPE = 'input[type="range"],[role="slider"],imp-slider,imp-canvas-annotator,iframe,imp-frame,[data-no-edge-swipe]';
const SHEETS = 'imp-drawer[open]:not([pin="docked"]),imp-sheet[open]';
const inertMap = new WeakMap<HTMLElement, { n: number; wasInert: boolean; wasAria: string | null }>();
const clampEdge = (n: number): number => (Number.isFinite(n) ? Math.min(APP_EDGE_BACK_MAX_PX, Math.max(OS_EDGE_GUARD_PX, Math.round(n))) : DEF_EDGE);
const isRtl = (el: HTMLElement): boolean => (el.ownerDocument.defaultView?.getComputedStyle(el).direction ?? el.closest('[dir]')?.getAttribute('dir')) === 'rtl';

function setRefInert(el: HTMLElement, on: boolean, owned: Set<HTMLElement>): void {
  if (on === owned.has(el)) return;
  if (on) {
    owned.add(el); const c = inertMap.get(el);
    if (c) c.n++; else inertMap.set(el, { n: 1, wasInert: el.inert || el.hasAttribute('inert'), wasAria: el.getAttribute('aria-hidden') });
    el.inert = true; el.setAttribute('inert', ''); el.setAttribute('aria-hidden', 'true'); return;
  }
  owned.delete(el); const c = inertMap.get(el); if (!c || --c.n > 0) return;
  inertMap.delete(el);
  if (!c.wasInert) { el.inert = false; el.removeAttribute('inert'); }
  if (c.wasAria !== null) el.setAttribute('aria-hidden', c.wasAria); else el.removeAttribute('aria-hidden');
}
/** Returns `true` when `target` lies inside a horizontally scrollable descendant, frame, or drag control of `host`. */
export function isInHorizontalScroller(host: HTMLElement, target: EventTarget | null): boolean {
  if (!target || typeof target !== 'object' || (target as Partial<Element>).nodeType !== 1) return false;
  const el0 = target as Element;
  const hit = typeof el0.closest === 'function' ? el0.closest(NO_SWIPE) : null;
  if (hit && hit !== host && (typeof host.contains !== 'function' || host.contains(hit))) return true;
  const win = host.ownerDocument?.defaultView;
  for (let el: Element | null = el0; el && el !== host; el = el.parentElement) {
    const ox = el.scrollWidth > el.clientWidth + 1 && win ? win.getComputedStyle(el).overflowX : '';
    if (ox === 'auto' || ox === 'scroll') return true;
  }
  return false;
}
const yieldsEsc = (doc: Document, ae: Element | null): boolean => Boolean(doc.querySelector('imp-tooltip[open],imp-omnibox [data-part="popup"]:not([hidden]):not([data-state="exiting"]),imp-composer [data-part="popup"]:not([hidden]):not([data-state="exiting"])') || (ae instanceof HTMLElement && ((ae instanceof HTMLTextAreaElement && ae.value.length > 0) || (ae.dataset['part'] === 'input' && Boolean((ae.closest('imp-omnibox') as { value?: string } | null)?.value))) && ae.closest('imp-omnibox')) || (ae instanceof HTMLInputElement && (ae.dataset['part'] === 'editor' || (!ae.readOnly && ae.value.length > 0 && ae.closest('imp-input[clearable],imp-input[type="search"]')))));
const liveSheets = (doc: Document): HTMLElement[] => [...doc.querySelectorAll<HTMLElement>(SHEETS)].filter((s) => !isElementInert(s));
const inOverlay = (host: HTMLElement): boolean => Boolean(getActiveModalRoot(host.ownerDocument)?.contains(host) || liveSheets(host.ownerDocument).some((s) => s.contains(host)));
function isBlocked(host: HTMLElement): boolean {
  const doc = host.ownerDocument, modal = getActiveModalRoot(doc), sheets = liveSheets(doc);
  if ((modal && !modal.contains(host)) || sheets.some((s) => host.contains(s))) return true;
  const topSh = sheets.reduce<HTMLElement | null>((b, s) => (!b || Number(s.dataset['impEsc'] ?? 0) >= Number(b.dataset['impEsc'] ?? 0) ? s : b), null);
  if ((topSh && !topSh.contains(host) && (!modal || modal.contains(topSh))) || (!modal && hasOpenOverlay(doc) && !topSh?.contains(host))) return true;
  for (const d of doc.querySelectorAll<HTMLDialogElement>('dialog[open]')) if (host.contains(d)) return true;
  const enc = Boolean(modal || topSh?.contains(host));
  for (const p of doc.querySelectorAll<HTMLElement>(':popover-open')) if (!p.hasAttribute('data-imp-toast-region') && !p.hasAttribute('data-hud') && !isElementInert(p) && (host.contains(p) || getResponderChain(p).includes(host) || !enc)) return true;
  return false;
}
function focusInto(view: HTMLElement, pref?: HTMLElement | null): void {
  const skipEdit = shouldSuppressAutoFocus(view.ownerDocument?.defaultView);
  const ok = (el: HTMLElement | null | undefined): el is HTMLElement =>
    Boolean(el?.isConnected && !isElementInert(el) && isElementVisible(el) && (!skipEdit || (!isEditableElement(el) && !el.closest?.('imp-omnibox, imp-composer'))));
  if (ok(pref)) { pref.focus({ preventScroll: true }); return; }
  const af = view.querySelector<HTMLElement>('[autofocus]');
  const t = (ok(af) ? af : null) ?? [...view.querySelectorAll<HTMLElement>(FOCUSABLE)].find(ok);
  if (t) t.focus({ preventScroll: true }); else { if (!view.hasAttribute('tabindex')) view.tabIndex = -1; view.focus({ preventScroll: true }); }
}

export class ImpNavStack extends BaseEl {
  static readonly observedAttributes = ['edge-width', 'keep-alive', 'history'] as const;
  #stack: readonly NavStackEntry[] = []; #prevIds: string[] = []; #onPop: NavStackOnPop | null = null;
  readonly #views = new Map<string, HTMLElement>(); readonly #decl = new WeakSet<HTMLElement>();
  readonly #saved = new Map<string, { opener: HTMLElement | null; scrolls: ScrollSnap }>(); readonly #inert = new Set<HTMLElement>();
  #ac: AbortController | null = null; #cwAc: AbortController | null = null; #cwTimer: ReturnType<typeof setTimeout> | undefined; #escTimer: ReturnType<typeof setTimeout> | undefined;
  #drv: DrivableHandle | null = null; #anim: SpringController | null = null; #exiting: HTMLElement | null = null; #ver = 0; #swiping = false; #inPop = false; #escLock = false; #cwSkip = false; #deferCw = false;

  get stack(): readonly NavStackEntry[] { return this.#stack; }
  set stack(v: readonly NavStackEntry[]) {
    const prev = this.#stack.length; this.#ver++; this.#stack = Array.isArray(v) ? v.filter((e): e is NavStackEntry => Boolean(e && typeof e.id === 'string' && e.id)) : [];
    if (this.#stack.length >= prev) this.#escLock = false;
    if (this.#ac) { this.#sync(true); this.#drv?.bumpEpoch(); }
  }
  get onPop(): NavStackOnPop | null { return this.#onPop; }
  set onPop(fn: NavStackOnPop | null) { this.#onPop = typeof fn === 'function' ? fn : null; }
  get edgeWidth(): number { const r = this.getAttribute('edge-width'); return r !== null && r.trim() ? clampEdge(Number(r)) : DEF_EDGE; }
  set edgeWidth(v: number) { this.setAttribute('edge-width', String(clampEdge(v))); }
  get keepAlive(): boolean { return this.getAttribute('keep-alive') !== 'false'; }
  set keepAlive(v: boolean) { if (v) this.removeAttribute('keep-alive'); else this.setAttribute('keep-alive', 'false'); }
  get history(): boolean { return this.hasAttribute('history'); }
  set history(v: boolean) { this.toggleAttribute('history', Boolean(v)); }
  get canPop(): boolean { return this.#stack.length > 1; }
  get activeId(): string | null { return this.#stack[this.#stack.length - 1]?.id ?? null; }

  connectedCallback(): void {
    const bag = this as unknown as Record<string, unknown>;
    for (const k of UPGRADE) if (Object.prototype.hasOwnProperty.call(this, k)) { const v = bag[k]; delete bag[k]; bag[k] = v; }
    if (this.#ac && !this.#ac.signal.aborted) return;
    const ac = (this.#ac = new AbortController()), doc = this.ownerDocument;
    if (!this.hasAttribute('role')) this.setAttribute('role', 'region');
    if (!this.hasAttribute('aria-label') && !this.hasAttribute('aria-labelledby')) this.setAttribute('aria-label', 'Navigation');
    this.#sync(false);
    attachDrag(this, {
      signal: ac.signal, role: 'swipe-row', axis: 'x',
      canStart: (ev) => {
        if (!this.canPop || isElementInert(this) || isBlocked(this) || isInHorizontalScroller(this, ev.target)) return false;
        const r = this.getBoundingClientRect(), d = isRtl(this) ? r.right - ev.clientX : ev.clientX - r.left;
        return r.width > 0 && d >= 0 && d <= this.edgeWidth;
      },
      onFrame: (f) => this.#onDrag(f.phase, f.inlineDx, f.vx),
    });
    registerEscapePreemptor(() => (inOverlay(this) && this.#canEsc() ? this.pop('escape') : false), ac.signal);
    doc.defaultView?.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape') return;
      this.#cwSkip = false; queueMicrotask(() => { if (e.defaultPrevented && !this.#escLock && this.#ac && !this.#ac.signal.aborted) { this.#cwSkip = true; clearTimeout(this.#escTimer); this.#escTimer = setTimeout(() => { this.#escTimer = undefined; this.#cwSkip = false; }, 0); } });
    }, { capture: true, signal: ac.signal });
    doc.addEventListener('keydown', (e) => { if (e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && this.#canEsc() && this.pop('escape')) { e.preventDefault(); e.stopImmediatePropagation(); } }, { signal: ac.signal });
    doc.defaultView?.addEventListener('popstate', () => { if (this.history && this.canPop && !isElementInert(this) && !isBlocked(this)) this.pop('popstate'); }, { signal: ac.signal });
    this.#drv = attachDrivable(this, {
      kind: 'imp-nav-stack', key: () => this.dataset['key'] ?? this.id, label: () => this.getAttribute('aria-label')?.trim() || 'Navigation stack',
      state: (): JsonObject => ({ depth: this.#stack.length, activeId: this.activeId, canPop: this.canPop, ids: this.#stack.map((s) => s.id), edgeWidth: this.edgeWidth, keepAlive: this.keepAlive, history: this.history }),
      commands: [{ id: 'nav_stack.pop', title: 'Pop view', description: 'Pops the top pushed view.', door: 'two-way', capabilities: ['ui.navigate'],
        run: () => {
          if (!this.canPop) return false;
          const top = this.#stack[this.#stack.length - 1]!, unc = this.#onPop === null, ok = this.pop('command');
          return ok ? (unc ? { value: top.id, undo: () => this.push(top), redo: () => { this.pop('command'); } } : { value: top.id }) : false;
        } }],
    }, { signal: ac.signal });
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    if (this.isConnected) return;
    clearTimeout(this.#cwTimer); clearTimeout(this.#escTimer); this.#cwTimer = this.#escTimer = undefined; this.#cwSkip = false;
    this.#stopAnim(); this.#cwAc?.abort(); this.#cwAc = null;
    for (const el of [...this.#inert]) setRefInert(el, false, this.#inert);
    this.#ac?.abort(); this.#ac = null; this.#drv = null; this.#swiping = false; this.#prevIds = [];
  }
  attributeChangedCallback(name: string, o: string | null, n: string | null): void { if (o !== n && this.#ac) { if (name === 'keep-alive') this.#sync(false); this.#drv?.bumpEpoch(); } }

  push(entry: NavStackEntry): void { this.stack = [...this.#stack, entry]; }
  pop(reason: NavPopReason = 'programmatic', fromPx = 0, vel = 0): boolean {
    const isEsc = reason === 'escape' || reason === 'close-watcher';
    if (!this.canPop || this.#inPop || (isEsc && this.#escLock)) return false;
    const index = this.#stack.length - 1, top = this.#stack[index]!, topEl = this.#views.get(top.id), d: NavStackPopDetail = { id: top.id, index, reason };
    if (isEsc) { this.#escLock = true; queueMicrotask(() => { this.#escLock = false; }); }
    const ver = this.#ver; this.#inPop = true; this.#deferCw = reason === 'escape' && this.#cwAc !== null;
    try {
      if ((this.#onPop && this.#onPop(d) === false) || (emitEvent(this, 'imp-pop', d, { cancelable: true }).defaultPrevented && this.#ver === ver)) { if (topEl) this.#snap(topEl, fromPx); return false; }
      if (this.#ver === ver) this.stack = this.#stack.slice(0, -1);
    } finally { this.#inPop = false; this.#deferCw = false; }
    if (fromPx > 0 && topEl && this.#exiting === topEl) this.#animate(topEl, fromPx, this.#w(), () => this.#endExit(topEl), vel);
    return true;
  }
  #w(): number { return Math.max(1, this.clientWidth || Math.round(this.getBoundingClientRect().width) || 320); }
  #place(el: HTMLElement, px: number): void { el.style.transform = Math.abs(px) < 0.5 ? '' : `translate3d(${isRtl(this) ? -px : px}px, 0, 0)`; }
  #stopAnim(): void { this.#anim?.stop(); this.#anim = null; if (this.#exiting) this.#endExit(this.#exiting); }
  #endExit(el: HTMLElement): void {
    if (this.#exiting === el) this.#exiting = null;
    el.style.transform = ''; delete el.dataset['navState'];
    if (this.#stack.some((s) => this.#views.get(s.id) === el)) return;
    if (this.#decl.has(el)) { el.hidden = true; setRefInert(el, true, this.#inert); } else { setRefInert(el, false, this.#inert); el.remove(); }
  }
  #animate(el: HTMLElement, from: number, to: number, done?: () => void, vel = 0): void {
    this.#anim?.stop(); this.#anim = null;
    if (isReducedMotion(this) || Math.abs(from - to) < 0.5) { this.#place(el, to); done?.(); return; }
    this.#place(el, from);
    const sgn = isRtl(this) ? -1 : 1, fx = [{ element: el, transform: (v: number) => `translate3d(${Math.round(sgn * v * 100) / 100}px, 0, 0)` }];
    const ctrl = (this.#anim = spring(from, { preset: 'spatial', root: this, effects: fx, ...(this.#ac ? { signal: this.#ac.signal } : {}), onUpdate: (v) => { if (this.#anim === ctrl) this.#place(el, v); } }));
    void ctrl.retarget(to, vel ? { velocity: vel } : undefined).then(() => { if (this.#anim === ctrl) { this.#anim = null; this.#place(el, to); done?.(); } });
  }
  #snap(el: HTMLElement, from: number): void { this.#animate(el, from, 0, () => { const u = this.#stack.length > 1 ? this.#views.get(this.#stack[this.#stack.length - 2]!.id) : undefined; if (u && !this.keepAlive) u.hidden = true; }); }
  #onDrag(phase: 'start' | 'move' | 'end' | 'cancel', inlineDx: number, vx: number): void {
    const top = this.#stack[this.#stack.length - 1], topEl = top ? this.#views.get(top.id) : undefined;
    if (!topEl || !this.canPop) return;
    const w = this.#w(), px = Math.max(0, Math.min(w, inlineDx)), under = this.#views.get(this.#stack[this.#stack.length - 2]!.id);
    if (phase === 'start' || phase === 'move') {
      if (!this.#swiping) { if (px <= 0) return; this.#stopAnim(); this.#swiping = true; this.setAttribute('data-swiping', ''); if (under) under.hidden = false; }
      this.#place(topEl, px); return;
    }
    if (!this.#swiping) return;
    this.#swiping = false; this.removeAttribute('data-swiping');
    const ivx = isRtl(this) ? -vx : vx, thr = Math.min(w * 0.5, Math.max(MIN_COMMIT, w * COMMIT_RATIO));
    if (phase === 'end' && (px >= thr || (px >= 24 && ivx >= COMMIT_VEL))) this.pop('swipe', px, Math.max(0, ivx)); else this.#snap(topEl, px);
  }
  #canEsc(): boolean {
    const doc = this.ownerDocument, ok = (s: ImpNavStack): boolean => s.canPop && !isElementInert(s) && !isBlocked(s);
    if (!ok(this) || yieldsEsc(doc, doc.activeElement) || [...this.querySelectorAll<ImpNavStack>(IMP_NAV_STACK_TAG)].some(ok)) return false;
    for (let n = doc.activeElement; n; n = n.parentElement) if (n instanceof ImpNavStack && ok(n)) return n === this;
    const open = [...doc.querySelectorAll<ImpNavStack>(IMP_NAV_STACK_TAG)].filter(ok);
    return open[open.length - 1] === this;
  }
  #resolve(entry: NavStackEntry): HTMLElement {
    const hit = this.#views.get(entry.id);
    if (hit && (typeof entry.view !== 'object' || entry.view === hit)) return hit;
    let el: HTMLElement | null = typeof entry.view === 'function' ? entry.view() : (entry.view ?? null);
    if (hit && hit !== el) { this.#views.delete(entry.id); this.#endExit(hit); }
    if (!el) { const q = typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(entry.id) : entry.id; el = this.querySelector<HTMLElement>(`:scope > [data-view="${q}"], :scope > [data-nav-id="${q}"], :scope > #${q}`); if (el) this.#decl.add(el); }
    el ??= this.ownerDocument.createElement('div'); el.dataset['part'] = 'view'; el.dataset['navId'] = entry.id;
    if (entry.title && !el.hasAttribute('aria-label') && !el.hasAttribute('aria-labelledby')) el.setAttribute('aria-label', entry.title);
    this.#views.set(entry.id, el); return el;
  }
  #armCw(): void {
    if (this.#cwTimer !== undefined) { clearTimeout(this.#cwTimer); this.#cwTimer = undefined; }
    if (this.#deferCw) { this.#cwTimer = setTimeout(() => { this.#cwTimer = undefined; if (this.#ac && !this.#ac.signal.aborted) this.#armCw(); }, 0); return; }
    this.#cwAc?.abort(); this.#cwAc = null;
    const CW = (this.ownerDocument.defaultView as (Window & { CloseWatcher?: CWCtor }) | null)?.CloseWatcher;
    if (!this.canPop || typeof CW !== 'function' || !this.#ac || this.#ac.signal.aborted) return;
    const ac = (this.#cwAc = new AbortController());
    try {
      const cw = new CW({ signal: ac.signal });
      const blocked = (): boolean => this.#escLock || this.#cwSkip || !this.#canEsc();
      cw.addEventListener('cancel', (e) => { if (blocked()) e.preventDefault(); }, { signal: ac.signal });
      cw.addEventListener('close', () => { this.#cwAc = null; if (!blocked()) this.pop('close-watcher'); else if (this.canPop) queueMicrotask(() => { if (this.#ac && !this.#ac.signal.aborted && !this.#cwAc) this.#armCw(); }); }, { signal: ac.signal });
    } catch { this.#cwAc = null; }
  }

  #sync(animate: boolean): void {
    this.#stopAnim();
    const doc = this.ownerDocument, prev = this.#prevIds, next = this.#stack.map((s) => s.id), prevTop = prev[prev.length - 1], nextTop = next[next.length - 1];
    const pushed = animate && prev.length > 0 && next.length > prev.length && nextTop !== prevTop;
    const popped = animate && prev.length > next.length && prevTop !== undefined && !next.includes(prevTop);
    if (prevTop && prevTop !== nextTop && next.includes(prevTop)) {
      const prevEl = this.#views.get(prevTop), ae = doc.activeElement, scrolls: [HTMLElement, number, number][] = [];
      if (prevEl) for (const el of [prevEl, ...prevEl.querySelectorAll<HTMLElement>('*')]) if (el.scrollTop || el.scrollLeft) scrolls.push([el, el.scrollTop, el.scrollLeft]);
      this.#saved.set(prevTop, { opener: ae instanceof HTMLElement && ae !== doc.body && prevEl?.contains(ae) ? ae : (this.#saved.get(prevTop)?.opener ?? null), scrolls });
    }
    const keep = this.keepAlive, live = new Set(next);
    for (let i = 0; i < this.#stack.length; i++) {
      const el = this.#resolve(this.#stack[i]!), isTop = i === this.#stack.length - 1;
      el.style.zIndex = String(i + 1); el.dataset['navState'] = isTop ? 'active' : 'under'; el.style.transform = '';
      if (el.parentElement !== this) moveChild(this, el, null);
      setRefInert(el, !isTop, this.#inert); el.hidden = !isTop && !keep;
    }
    for (const [id, el] of [...this.#views]) {
      if (live.has(id)) continue;
      this.#saved.delete(id); if (!this.#decl.has(el)) this.#views.delete(id);
      if (popped && id === prevTop && !isReducedMotion(this)) {
        this.#exiting = el; el.dataset['navState'] = 'exiting'; el.style.zIndex = String(this.#stack.length + 2);
        setRefInert(el, true, this.#inert); this.#animate(el, 0, this.#w(), () => this.#endExit(el));
      } else this.#endExit(el);
    }
    for (const ch of [...this.children]) if (ch instanceof HTMLElement && ch !== this.#exiting && ch.hasAttribute('data-view') && !live.has(ch.getAttribute('data-view') ?? '')) {
      this.#decl.add(ch); ch.hidden = true; setRefInert(ch, true, this.#inert);
    }
    this.dataset['depth'] = String(this.#stack.length); this.#prevIds = next; this.#armCw();
    const topEl = nextTop ? this.#views.get(nextTop) : undefined;
    if (topEl && pushed) { this.#animate(topEl, this.#w(), 0); focusInto(topEl); }
    else if (topEl && popped) {
      const sv = nextTop ? this.#saved.get(nextTop) : undefined;
      for (const [el, t, l] of sv?.scrolls ?? []) if (el.isConnected) { if (el.scrollTop !== t) el.scrollTop = t; if (el.scrollLeft !== l) el.scrollLeft = l; }
      focusInto(topEl, sv?.opener);
    }
  }
}

export function defineNavStack(): typeof ImpNavStack { if (typeof customElements !== 'undefined' && !customElements.get(IMP_NAV_STACK_TAG)) customElements.define(IMP_NAV_STACK_TAG, ImpNavStack); return ImpNavStack; }
defineNavStack();

