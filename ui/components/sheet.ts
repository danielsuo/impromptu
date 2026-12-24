// <imp-sheet> — Bottom/side detent sheet w/ velocity projectSnap, rubber-band, spring().retarget() & safe-area/VK clamp (ui/SPEC.md §7.3 #99).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { resolveSafeWorkRect } from '../core/floating';
import { isElementInert, pushFocusScope } from '../core/focus';
import { attachDrag, projectSnap, rubberBand } from '../core/gesture';
import { type SpringController, hapticTick, isReducedMotion, presence, spring } from '../core/motion';
import { attachPress } from '../core/press';
import { attachKeyboardScrollAnchor, readVisualViewportInsets } from './scroll_helpers';

export type SheetSide = 'bottom' | 'top' | 'start' | 'end';
export type SheetCloseReason = 'escape' | 'backdrop' | 'swipe' | 'close-button' | 'programmatic';

const DEFAULTS: readonly number[] = Object.freeze([0.5, 0.92]);
type LockMap = WeakMap<Document, { n: number; ov: string }>;
let seq = 0;
const [LOCK, ESEQ] = [Symbol.for('imp.overlay.scrollLock'), Symbol.for('imp.overlay.escSeq')];
const setLock = (d: Document, on: boolean): void => {
  const m = (((globalThis as Record<symbol, LockMap | undefined>)[LOCK]) ??= new WeakMap()); const c = m.get(d); const h = d.documentElement;
  if (on) { if (c) c.n++; else m.set(d, { n: 1, ov: h.style.overflow }); h.style.overflow = 'hidden'; }
  else if (c && --c.n <= 0) { h.style.overflow = c.ov; m.delete(d); }
};
const norm = (r: readonly number[]): number[] => {
  const c = [...new Set(r.filter(Number.isFinite).map((n) => Math.min(1, Math.max(0.15, Number(n)))))].sort((a, b) => a - b);
  return c.length ? c : [...DEFAULTS];
};
const near = (v: number, l: readonly number[]): number => l.reduce((b, d) => (Math.abs(d - v) < Math.abs(b - v) ? d : b), l[0]!);
const isRtl = (el: HTMLElement): boolean => (el.closest('[dir]')?.getAttribute('dir')?.toLowerCase() ?? el.ownerDocument.defaultView?.getComputedStyle?.(el).direction) === 'rtl';
const mkSig = () => { let v = false; const s = new Set<(b: boolean) => void>(); return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } }; };
const upgrade = (el: object, ks: readonly string[]): void => { const r = el as Record<string, unknown>; for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; } };

export class ImpSheet extends HTMLElement {
  static readonly observedAttributes = ['open', 'side', 'title', 'dismissible', 'modal', 'active-detent'] as const;
  private _detents: number[] = [...DEFAULTS]; private _active = DEFAULTS[0]!; private _title = '';
  private _scrim: HTMLDivElement | null = null; private _handle: HTMLButtonElement | null = null;
  private _titleEl: HTMLHeadingElement | null = null; private _closeBtn: HTMLButtonElement | null = null;
  private _sp: SpringController | null = null; private _ac: AbortController | null = null; private _scopeAc: AbortController | null = null;
  private _drv: DrivableHandle | null = null; private _ext = 0; private _epoch = 0; private _rTok = 0; private _rest = 0; private _slack = 0;
  private _locked = false; private _settled = true; private _sync = false;
  private readonly _sig = mkSig();

  get open(): boolean { return this.hasAttribute('open'); }
  set open(v: boolean) { this._setOpen(Boolean(v), 'programmatic', false); }
  get side(): SheetSide { const s = this.getAttribute('side'); return s === 'top' || s === 'start' || s === 'end' ? s : 'bottom'; }
  set side(v: SheetSide) { this.setAttribute('side', v); }
  get detents(): readonly number[] { return this._detents; }
  set detents(v: readonly number[]) { this._detents = norm(Array.isArray(v) ? v : DEFAULTS); this._active = near(this._active, this._detents); if (this._ac && this.open) this._layout('animate'); this._drv?.bumpEpoch(); }
  get activeDetent(): number { return this._active; }
  set activeDetent(v: number) { this.snapTo(v, false); }
  override get title(): string { return this._title || (this.getAttribute('title') ?? ''); }
  override set title(v: string) { this._title = v ?? ''; if (this.hasAttribute('title')) this.removeAttribute('title'); this._syncChrome(); this._drv?.bumpEpoch(); }
  get dismissible(): boolean { return this.getAttribute('dismissible') !== 'false'; }
  set dismissible(v: boolean) { this.setAttribute('dismissible', v ? 'true' : 'false'); }
  get modal(): boolean { return this.getAttribute('modal') !== 'false'; }
  set modal(v: boolean) { this.setAttribute('modal', v ? 'true' : 'false'); }
  get handleElement(): HTMLButtonElement | null { return this._handle; }

  connectedCallback(): void {
    upgrade(this, ['detents', 'activeDetent', 'side', 'title', 'dismissible', 'modal', 'open']);
    if (this.hasAttribute('title')) { this._title = this.getAttribute('title') ?? ''; this.removeAttribute('title'); }
    if (this.hasAttribute('active-detent')) this._active = near(Number(this.getAttribute('active-detent')), this._detents);
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this.setAttribute('role', 'dialog'); this._buildChrome(ac.signal);
    this._sp = spring(0, { preset: 'spatial', root: this, signal: ac.signal, onUpdate: (v) => this._applyOff(v), effects: () => {
      const s = this.side, d = (s === 'end' ? 1 : -1) * (isRtl(this) ? -1 : 1), tf = (v: number): string => s === 'bottom' ? `translate3d(0, ${Math.round(v * 100) / 100}px, 0)` : s === 'top' ? `translate3d(0, ${-Math.round(v * 100) / 100}px, 0)` : `translate3d(${Math.round(d * v * 100) / 100}px, 0, 0)`;
      return this._scrim?.isConnected ? [{ element: this, transform: tf }, { element: this._scrim, opacity: (v) => 1 - v / Math.max(1, this._ext) }] : [{ element: this, transform: tf }];
    } });
    this._sig.set(false); presence(this, this._sig, { keepAlive: true, signal: ac.signal });
    this._drv = attachDrivable(this, {
      kind: 'sheet', label: () => this._title || this.getAttribute('aria-label') || 'Sheet',
      state: () => ({ open: this.open, side: this.side, activeDetent: this._active, detents: this._detents, dismissible: this.dismissible, modal: this.modal }),
      commands: [
        { id: 'sheet.open', title: 'Open sheet', description: 'Opens sheet', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.show(); return { value: true, undo: () => this.close() }; } },
        { id: 'sheet.close', title: 'Close sheet', description: 'Closes sheet', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.close(); return { value: false, undo: () => this.show() }; } },
        { id: 'sheet.snap', title: 'Snap sheet', description: 'Snaps to nearest detent', door: 'two-way', capabilities: ['ui.layout'],
          argsSchema: { type: 'object', required: ['detent'], properties: { detent: { type: 'number', minimum: 0.1, maximum: 1 } }, additionalProperties: false },
          run: (a) => { const prev = this._active; return { value: this.snapTo(Number(a['detent']), true), undo: () => { this.snapTo(prev, true); } }; } },
      ],
    }, { signal: ac.signal });
    if (this.open) this._activate();
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    delete this.dataset['impEsc']; this._epoch++; this._rTok++; this._scopeAc?.abort(); this._ac?.abort(); this._scopeAc = this._ac = null; this._sp = null;
    this._scrim?.remove(); this._scrim = null; if (this._locked) { this._locked = false; setLock(this.ownerDocument, false); }
  }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._sync) return;
    if (n === 'title' && v !== null) { this._title = v; this.removeAttribute('title'); this._syncChrome(); }
    else if (n === 'active-detent' && v !== null) this.snapTo(Number(v), false);
    else if (n === 'open') { if (this.open) this._activate(); else this._deactivate(); }
    else { this._syncChrome(); if (this.open) { if (n === 'modal') this._activate(); else this._layout('snap'); } }
    this._drv?.bumpEpoch();
  }

  show(): void { this._setOpen(true, 'programmatic', true); }
  close(reason: SheetCloseReason = 'programmatic', vel?: number): void { this._setOpen(false, reason, true, vel); }
  snapTo(detent: number, emit = true, vel?: number): number {
    const next = near(Number.isFinite(detent) ? detent : this._active, this._detents);
    const ch = next !== this._active; this._active = next;
    this._handle?.setAttribute('aria-valuenow', String(Math.round(this._active * 100)));
    if (this._ac && this.open) void this._go(this._offFor(next), true, vel);
    this._drv?.bumpEpoch();
    if (ch && emit) { hapticTick('selection'); this.dispatchEvent(new CustomEvent('imp-change', { detail: { detent: next }, bubbles: true, composed: true })); }
    return next;
  }

  private _horiz(): boolean { return this.side === 'start' || this.side === 'end'; }
  private _span(): number { const r = resolveSafeWorkRect(this); return Math.max(120, this._horiz() ? r.width : r.height); }
  private _offFor(d: number): number { return Math.max(0, Math.round(this._ext - this._span() * d)); }
  private _setRest(v: number): void { if (this._rest !== v) { this._rest = v; this.style.setProperty('--_sheet-rest', `${v}px`); } }
  private _go(tgt: number, anim: boolean, vel?: number): Promise<void> | undefined { const rt = ++this._rTok, nr = Math.max(0, Math.round(tgt - this._slack));
    if (!anim || isReducedMotion(this) || !this._sp) { this._setRest(nr); this._sp?.set(tgt); return; }
    if (nr < this._rest) this._setRest(nr); return this._sp.retarget(tgt, vel !== undefined ? { velocity: vel } : undefined).then(() => { if (rt === this._rTok && this.open) this._setRest(nr); }); }

  private _buildChrome(sig: AbortSignal): void {
    if (!this._handle) {
      const doc = this.ownerDocument;
      const [grip, pill, head, h, x] = [doc.createElement('button'), doc.createElement('span'), doc.createElement('div'), doc.createElement('h2'), doc.createElement('button')];
      grip.type = 'button'; grip.className = 'imp-sheet-handle'; grip.style.touchAction = 'none'; grip.setAttribute('data-imp-chrome', '');
      grip.setAttribute('role', 'slider'); grip.setAttribute('aria-label', 'Sheet size'); grip.setAttribute('aria-valuemin', '0'); grip.setAttribute('aria-valuemax', '100');
      pill.className = 'imp-sheet-pill'; pill.setAttribute('aria-hidden', 'true'); grip.append(pill);
      head.className = 'imp-sheet-head'; head.setAttribute('data-imp-chrome', '');
      h.className = 'imp-sheet-title'; h.id = `imp-sht-t-${++seq}`;
      x.type = 'button'; x.className = 'imp-sheet-close'; x.setAttribute('aria-label', 'Close'); x.textContent = '×';
      head.append(h, x); this._handle = grip; this._titleEl = h; this._closeBtn = x; this.prepend(grip, head);
    }
    attachPress(this._closeBtn!, { signal: sig, disabled: () => !this.dismissible, onPress: () => this.close('close-button') });
    this._handle.addEventListener('keydown', (e) => this._onKey(e), { signal: sig });
    let o0 = 0;
    attachDrag(this._handle, { signal: sig, role: 'sheet', axis: 'both', onFrame: (f) => {
      if (!this.open || !this._sp) return;
      const [s, rtl] = [this.side, isRtl(this)];
      const d = s === 'bottom' ? f.dy : s === 'top' ? -f.dy : s === 'end' ? f.inlineDx : -f.inlineDx;
      const vel = s === 'bottom' ? f.vy : s === 'top' ? -f.vy : (s === 'end' ? 1 : -1) * (rtl ? -f.vx : f.vx);
      if (f.phase === 'start') { this._rTok++; this._setRest(0); o0 = this._sp.value.peek(); this._sp.stop(); return; }
      let pos = o0 + d; const floor = this._offFor(this._detents[0]!);
      if (pos < 0) pos = -rubberBand(-pos, this._ext); else if (!this.dismissible && pos > floor) pos = floor + rubberBand(pos - floor, this._ext);
      if (f.phase === 'move') { this._applyOff(pos); return; }
      this._sp.set(pos);
      if (f.phase === 'cancel') { void this._go(this._offFor(this._active), true); return; }
      const stops = this._detents.map((x) => this._offFor(x));
      const hit = projectSnap(pos, vel, this.dismissible ? [...stops, this._ext] : stops);
      if (this.dismissible && hit === this._ext && (pos > floor || vel > 0.5)) { this.close('swipe', vel); return; }
      this.snapTo(this._detents[Math.max(0, stops.indexOf(hit))]!, true, vel);
    } });
    this._syncChrome();
  }
  private _onKey(e: KeyboardEvent): void {
    const [idx, rtl, max] = [this._detents.indexOf(this._active), isRtl(this), this._detents[this._detents.length - 1]!];
    const grow = this.side === 'bottom' ? e.key === 'ArrowUp' : this.side === 'top' ? e.key === 'ArrowDown' : e.key === ((this.side === 'end') !== rtl ? 'ArrowLeft' : 'ArrowRight');
    const shrink = this.side === 'bottom' ? e.key === 'ArrowDown' : this.side === 'top' ? e.key === 'ArrowUp' : e.key === ((this.side === 'end') !== rtl ? 'ArrowRight' : 'ArrowLeft');
    if (grow && idx < this._detents.length - 1) { e.preventDefault(); this.snapTo(this._detents[idx + 1]!); }
    else if (shrink) { e.preventDefault(); if (idx > 0) this.snapTo(this._detents[idx - 1]!); else if (this.dismissible) this.close('escape'); }
    else if (e.key === 'Home') { e.preventDefault(); this.snapTo(this._detents[0]!); }
    else if (e.key === 'End') { e.preventDefault(); this.snapTo(max); }
  }
  private _syncChrome(): void {
    if (!this._titleEl || !this._closeBtn) return;
    this._titleEl.textContent = this._title; this._titleEl.hidden = !this._title;
    if (this._title) this.setAttribute('aria-labelledby', this._titleEl.id); else this.removeAttribute('aria-labelledby');
    if (this.modal) this.setAttribute('aria-modal', 'true'); else this.removeAttribute('aria-modal');
    this._closeBtn.hidden = !this.dismissible;
    this._handle?.setAttribute('aria-valuenow', String(Math.round(this._active * 100)));
  }
  private _layout(mode: 'snap' | 'animate' | 'measure'): void {
    const [safe, win, max, rtl] = [resolveSafeWorkRect(this), this.ownerDocument.defaultView, this._detents[this._detents.length - 1]!, isRtl(this)];
    const [l, r, bot] = [safe.left, (win?.innerWidth ?? safe.right) - safe.right, (win?.innerHeight ?? safe.bottom) - safe.bottom];
    const cs = win?.getComputedStyle(this), vvB = readVisualViewportInsets(this.ownerDocument, win, false, this).bottom;
    const [inT, inB] = [parseFloat(cs?.getPropertyValue('--imp-inset-top') ?? '') || 0, parseFloat(cs?.getPropertyValue('--imp-inset-bottom') ?? '') || 0];
    const [bleedT, bleedB] = [inT > 0 && safe.top <= inT + 0.5 ? inT : 0, inB > 0 && bot <= inB + 0.5 ? inB : 0];
    this._ext = Math.max(120, Math.round((this._horiz() ? safe.width : safe.height) * max)); this._slack = this.modal && this.side === 'bottom' ? Math.max(0, Math.round(bot) - Math.round(vvB + inB)) : 0;
    for (const [k, v] of [['extent', this._ext], ['top', safe.top], ['bottom', bot], ['is', rtl ? r : l], ['ie', rtl ? l : r], ['bleed-t', bleedT], ['bleed-b', bleedB]] as const) this.style.setProperty(`--_sheet-${k}`, `${Math.max(0, Math.round(v))}px`);
    if (mode !== 'measure') void this._go(this._offFor(this._active), mode === 'animate');
  }
  private _applyOff(off: number): void {
    const [tx, ty] = this.side === 'bottom' ? [0, off] : this.side === 'top' ? [0, -off] : [((this.side === 'end' ? 1 : -1) * (isRtl(this) ? -1 : 1)) * off, 0];
    this.style.setProperty('--_sheet-x', `${Math.round(tx * 100) / 100}px`); this.style.setProperty('--_sheet-y', `${Math.round(ty * 100) / 100}px`);
    this._scrim?.style.setProperty('--_sheet-scrim', String(Math.round(Math.max(0, Math.min(1, 1 - off / Math.max(1, this._ext))) * 1000) / 1000));
  }
  private _setOpen(next: boolean, reason: SheetCloseReason, emit: boolean, vel?: number): void {
    if (next === this.open) return;
    this._sync = true; this.toggleAttribute('open', next); this._sync = false;
    if (this._ac) { if (next) this._activate(); else this._deactivate(vel); }
    this._drv?.bumpEpoch();
    if (emit) { this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: next }, bubbles: true, composed: true })); if (!next) this.dispatchEvent(new CustomEvent('imp-close', { detail: { reason }, bubbles: true, composed: true })); }
  }
  private _activate(): void {
    const tok = ++this._epoch; const wasOpen = Boolean(this._scopeAc);
    this._scopeAc?.abort(); const sc = (this._scopeAc = new AbortController());
    if (this.modal && !this._locked) { setLock(this.ownerDocument, true); this._locked = true; }
    else if (!this.modal && this._locked) { this._locked = false; setLock(this.ownerDocument, false); }
    if (this.modal) {
      if (!this._scrim) { this._scrim = this.ownerDocument.createElement('div'); this._scrim.className = 'imp-sheet-scrim'; this._scrim.setAttribute('data-imp-sheet-scrim', ''); this._scrim.setAttribute('data-focus-live', 'scrim'); this._scrim.setAttribute('aria-hidden', 'true'); }
      this._scrim.style.pointerEvents = '';
      if (!this._scrim.isConnected && this.parentNode) this.parentNode.insertBefore(this._scrim, this);
      this._scrim.addEventListener('click', () => { if (this.open && this.modal && this.dismissible && !isElementInert(this)) this.close('backdrop'); }, { signal: sc.signal });
    } else { this._scrim?.remove(); this._scrim = null; }
    const mid = !this._settled && this._sp !== null;
    this._settled = false; this.hidden = false; this.inert = false; this.style.pointerEvents = '';
    this._layout('measure'); const tgt = this._offFor(this._active);
    if (isReducedMotion(this) || wasOpen) { this._go(tgt, false); this._sig.set(true); }
    else { if (mid) this.dataset['state'] = 'entering'; else { this._setRest(Math.max(0, Math.round(tgt - this._slack))); this._sp?.set(this._ext); } this._sig.set(true); void this._go(tgt, true)?.then(() => { if (tok === this._epoch) this.dataset['state'] = 'open'; }); }
    const [win, upd] = [this.ownerDocument.defaultView, (): void => { if (this.open) this._layout('snap'); }];
    win?.addEventListener('resize', upd, { passive: true, signal: sc.signal });
    for (const ev of ['resize', 'scroll'] as const) win?.visualViewport?.addEventListener(ev, upd, { passive: true, signal: sc.signal });
    attachKeyboardScrollAnchor(this, { signal: sc.signal });
    if (this.dismissible) { const g = globalThis as Record<symbol, number | undefined>; this.dataset['impEsc'] = String((g[ESEQ] = (g[ESEQ] ?? 0) + 1)); } else delete this.dataset['impEsc'];
    pushFocusScope(this, { layer: this.modal ? 'modal' : 'drawer', trap: this.modal, modal: this.modal, restoreFocus: true, ...(this.dismissible ? { onDismiss: () => this.close('escape') } : {}), signal: sc.signal });
  }
  private _deactivate(vel?: number): void {
    const tok = ++this._epoch; this._rTok++; delete this.dataset['impEsc'];
    this._scopeAc?.abort(); this._scopeAc = null;
    if (this._scrim) this._scrim.style.pointerEvents = 'none';
    this.inert = true; this.style.pointerEvents = 'none'; this.dataset['state'] = 'exiting';
    const done = (): void => {
      if (tok !== this._epoch || this.open) return;
      this._settled = true; this._sig.set(false); this.hidden = true; this.dataset['state'] = 'closed';
      this._scrim?.remove(); if (this._locked) { this._locked = false; setLock(this.ownerDocument, false); }
    };
    if (isReducedMotion(this) || !this._sp) { this._sp?.set(this._ext); done(); } else void this._sp.retarget(this._ext, vel !== undefined ? { velocity: vel } : undefined).then(done);
  }
}
if (typeof customElements !== 'undefined' && !customElements.get('imp-sheet')) customElements.define('imp-sheet', ImpSheet);
