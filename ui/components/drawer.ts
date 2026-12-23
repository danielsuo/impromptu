// <imp-drawer> — RTL-logical start/end drawer (modal/non-modal/docked), 0-reparent slot & edge swipe (ui/SPEC.md §7.3 #91).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { isElementInert, pushFocusScope } from '../core/focus';
import { attachDrag, projectSnap, rubberBand } from '../core/gesture';
import { type SpringController, isReducedMotion, presence, spring } from '../core/motion';
import { attachPress } from '../core/press';
import { attachKeyboardScrollAnchor, readVisualViewportInsets } from './scroll_helpers';

export type DrawerSide = 'start' | 'end';
export type DrawerSize = 'sm' | 'md' | 'lg';
export type DrawerPin = 'none' | 'docked';
export type DrawerCloseReason = 'escape' | 'backdrop' | 'swipe' | 'close-button' | 'programmatic';
export interface DrawerCloseOptions { readonly restoreFocus?: boolean; }

type LockMap = WeakMap<Document, { n: number; ov: string }>;
let seq = 0;
const [LOCK, ESEQ] = [Symbol.for('imp.overlay.scrollLock'), Symbol.for('imp.overlay.escSeq')];
const setLock = (d: Document, on: boolean): void => {
  const m = (((globalThis as Record<symbol, LockMap | undefined>)[LOCK]) ??= new WeakMap()); const c = m.get(d); const h = d.documentElement;
  if (on) { if (c) c.n++; else m.set(d, { n: 1, ov: h.style.overflow }); h.style.overflow = 'hidden'; }
  else if (c && --c.n <= 0) { h.style.overflow = c.ov; m.delete(d); }
};
const isRtl = (el: HTMLElement): boolean => (el.closest('[dir]')?.getAttribute('dir')?.toLowerCase() ?? el.ownerDocument.defaultView?.getComputedStyle?.(el).direction) === 'rtl';
const mkSig = () => { let v = false; const s = new Set<(b: boolean) => void>(); return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } }; };
const upgrade = (el: object, ks: readonly string[]): void => { const r = el as Record<string, unknown>; for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; } };

export class ImpDrawer extends HTMLElement {
  static readonly observedAttributes = ['open', 'side', 'modal', 'size', 'width', 'pin', 'title', 'dismissible', 'loading'] as const;
  private _scrim: HTMLDivElement | null = null; private _titleEl: HTMLHeadingElement | null = null;
  private _closeBtn: HTMLButtonElement | null = null; private _edge: HTMLDivElement | null = null;
  private _sp: SpringController | null = null; private _ac: AbortController | null = null;
  private _scopeAc: AbortController | null = null; private _drv: DrivableHandle | null = null;
  private _title = ''; private _w = 320; private _epoch = 0;
  private _locked = false; private _settled = true; private _sync = false; private _restoreFocus = true;
  private readonly _sig = mkSig();

  get open(): boolean { return this.hasAttribute('open'); }
  set open(v: boolean) { this._setOpen(Boolean(v), 'programmatic', false); }
  get side(): DrawerSide { return this.getAttribute('side') === 'end' ? 'end' : 'start'; }
  set side(v: DrawerSide) { this.setAttribute('side', v); }
  get pin(): DrawerPin { return this.getAttribute('pin') === 'docked' ? 'docked' : 'none'; }
  set pin(v: DrawerPin) { this.setAttribute('pin', v); }
  get modal(): boolean { return this.pin !== 'docked' && this.getAttribute('modal') !== 'false'; }
  set modal(v: boolean) { this.setAttribute('modal', v ? 'true' : 'false'); }
  get size(): DrawerSize { const s = this.getAttribute('size'); return s === 'sm' || s === 'lg' ? s : 'md'; }
  set size(v: DrawerSize) { this.setAttribute('size', v); }
  get width(): string { return this.getAttribute('width') ?? ''; }
  set width(v: string) { if (v) this.setAttribute('width', v); else this.removeAttribute('width'); }
  override get title(): string { return this._title || (this.getAttribute('title') ?? ''); }
  override set title(v: string) { this._title = v ?? ''; if (this.hasAttribute('title')) this.removeAttribute('title'); this._syncChrome(); this._drv?.bumpEpoch(); }
  get dismissible(): boolean { return this.getAttribute('dismissible') !== 'false'; }
  set dismissible(v: boolean) { this.setAttribute('dismissible', v ? 'true' : 'false'); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }
  get dragHandle(): HTMLElement | null { return this._edge; }

  connectedCallback(): void {
    upgrade(this, ['side', 'pin', 'modal', 'size', 'width', 'title', 'dismissible', 'loading', 'open']);
    if (this.hasAttribute('title')) { this._title = this.getAttribute('title') ?? ''; this.removeAttribute('title'); }
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this._buildChrome(ac.signal);
    this._sp = spring(0, { preset: 'spatial', root: this, signal: ac.signal, onUpdate: (v) => this._applyX(v), effects: () => {
      const dir = (this.side === 'end' ? 1 : -1) * (isRtl(this) ? -1 : 1), fx = { element: this as HTMLElement, transform: (v: number) => `translate3d(${Math.round(dir * v * 100) / 100}px, 0, 0)` };
      return this._scrim?.isConnected ? [fx, { element: this._scrim, opacity: (v: number) => 1 - v / Math.max(1, this._w) }] : [fx];
    } });
    this._sig.set(false); presence(this, this._sig, { keepAlive: true, signal: ac.signal });
    this._drv = attachDrivable(this, {
      kind: 'drawer', label: () => this._title || this.getAttribute('aria-label') || 'Drawer',
      state: () => ({ open: this.open, side: this.side, pin: this.pin, modal: this.modal, size: this.size, dismissible: this.dismissible, loading: this.loading }),
      commands: [
        { id: 'drawer.open', title: 'Open drawer', description: 'Opens drawer', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.show(); return { value: true, undo: () => this.close() }; } },
        { id: 'drawer.close', title: 'Close drawer', description: 'Closes drawer', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.close(); return { value: false, undo: () => this.show() }; } },
      ],
    }, { signal: ac.signal });
    if (this.open) this._activate();
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    delete this.dataset['impEsc']; this._epoch++; this._scopeAc?.abort(); this._ac?.abort(); this._scopeAc = this._ac = null; this._sp = null;
    this._scrim?.remove(); this._scrim = null;
    if (this._locked) { this._locked = false; setLock(this.ownerDocument, false); }
  }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._sync) return;
    if (n === 'title' && v !== null) { this._title = v; this.removeAttribute('title'); }
    if (n === 'open') { if (this.open) this._activate(); else this._deactivate(); }
    else { this._syncChrome(); if (this.open) { if (n === 'modal' || n === 'pin') this._activate(); else this._applyX(this._sp?.value.peek() ?? 0); } }
    this._drv?.bumpEpoch();
  }

  show(): void { this._setOpen(true, 'programmatic', true); }
  close(reason: DrawerCloseReason = 'programmatic', vel?: number, opts?: DrawerCloseOptions): void {
    if (!this.open) return;
    this._restoreFocus = opts?.restoreFocus ?? true;
    this._setOpen(false, reason, true, vel);
  }
  toggle(): void { if (this.open) this.close(); else this.show(); }
  togglePin(): DrawerPin {
    const next: DrawerPin = this.pin === 'docked' ? 'none' : 'docked';
    this.pin = next; this.dispatchEvent(new CustomEvent('imp-pin-change', { detail: { pin: next }, bubbles: true, composed: true })); return next;
  }

  private _buildChrome(sig: AbortSignal): void {
    if (!this._edge) {
      const doc = this.ownerDocument;
      this._edge = doc.createElement('div'); this._edge.className = 'imp-drawer-edge'; this._edge.setAttribute('data-imp-chrome', ''); this._edge.setAttribute('aria-hidden', 'true');
      const head = doc.createElement('div'); head.className = 'imp-drawer-head'; head.setAttribute('data-imp-chrome', '');
      this._titleEl = doc.createElement('h2'); this._titleEl.className = 'imp-drawer-title'; this._titleEl.id = `imp-drw-t-${++seq}`;
      this._closeBtn = doc.createElement('button'); this._closeBtn.type = 'button'; this._closeBtn.className = 'imp-drawer-close'; this._closeBtn.setAttribute('aria-label', 'Close'); this._closeBtn.textContent = '×';
      head.append(this._titleEl, this._closeBtn);
      this.prepend(this._edge, head); // 0-reparent: slotted caller nodes stay direct children.
    }
    attachPress(this._closeBtn!, { signal: sig, disabled: () => !this.dismissible, onPress: () => this.close('close-button') });
    let o0 = 0;
    attachDrag(this._edge, { signal: sig, role: 'sheet', axis: 'x', onFrame: (f) => {
      if (!this.open || !this._sp || this.pin === 'docked') return;
      const sign = this.side === 'end' ? 1 : -1;
      const [d, vel] = [sign * f.inlineDx, sign * (isRtl(this) ? -f.vx : f.vx)];
      if (f.phase === 'start') { this._w = Math.max(180, this.offsetWidth || 320); o0 = this._sp.value.peek(); this._sp.stop(); return; }
      let p = o0 + d;
      if (p < 0) p = -rubberBand(-p, this._w); else if (!this.dismissible) p = rubberBand(p, this._w);
      if (f.phase === 'move') { this._applyX(p); return; }
      this._sp.set(p);
      if (f.phase === 'cancel' || !this.dismissible) { void this._sp.retarget(0); return; }
      if (projectSnap(p, vel, [0, this._w]) === this._w) this.close('swipe', vel); else void this._sp.retarget(0, { velocity: vel });
    } });
    this._syncChrome();
  }
  private _syncChrome(): void {
    if (!this._titleEl || !this._closeBtn) return;
    this.setAttribute('role', this.pin === 'docked' ? 'complementary' : 'dialog');
    this._titleEl.textContent = this._title; this._titleEl.hidden = !this._title;
    if (this._title) this.setAttribute('aria-labelledby', this._titleEl.id); else this.removeAttribute('aria-labelledby');
    if (this.modal) this.setAttribute('aria-modal', 'true'); else this.removeAttribute('aria-modal');
    if (this.loading) this.setAttribute('aria-busy', 'true'); else this.removeAttribute('aria-busy');
    if (this.width) this.style.setProperty('--_drawer-w', /^\d+$/.test(this.width) ? `${this.width}px` : this.width); else this.style.removeProperty('--_drawer-w');
    this._closeBtn.hidden = !this.dismissible;
  }
  private _applyX(off: number): void {
    const dir = (this.side === 'end' ? 1 : -1) * (isRtl(this) ? -1 : 1);
    this.style.setProperty('--_drawer-x', `${Math.round(dir * off * 100) / 100}px`);
    this._scrim?.style.setProperty('--_drawer-scrim', String(Math.round(Math.max(0, Math.min(1, 1 - off / Math.max(1, this._w))) * 1000) / 1000));
  }
  private _setOpen(next: boolean, reason: DrawerCloseReason, emit: boolean, vel?: number): void {
    if (next === this.open) return;
    this._sync = true; this.toggleAttribute('open', next); this._sync = false;
    if (this._ac) { if (next) this._activate(); else this._deactivate(vel); }
    this._drv?.bumpEpoch();
    if (emit) { this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: next }, bubbles: true, composed: true })); if (!next) this.dispatchEvent(new CustomEvent('imp-close', { detail: { reason }, bubbles: true, composed: true })); }
  }
  private _syncVv(): void {
    const doc = this.ownerDocument, win = this.isConnected ? doc.defaultView : null, st = this.style;
    if (!win || this.pin === 'docked') { for (const k of ['--_drw-vv-top', '--_drw-vv-bottom', '--_drw-vv-h']) st.removeProperty(k); this.removeAttribute('data-kb-open'); return; }
    const ins = readVisualViewportInsets(doc, win, st.getPropertyValue('--_drw-vv-h') !== '', this);
    this.toggleAttribute('data-kb-open', ins.keyboardOpen);
    if (ins.top > 0 || ins.bottom > 0) { st.setProperty('--_drw-vv-top', `${ins.top}px`); st.setProperty('--_drw-vv-bottom', `${ins.bottom}px`); st.setProperty('--_drw-vv-h', `${ins.height}px`); }
    else for (const k of ['--_drw-vv-top', '--_drw-vv-bottom', '--_drw-vv-h']) st.removeProperty(k);
  }
  private _activate(): void {
    const [tok, wasOpen, mod] = [++this._epoch, Boolean(this._scopeAc), this.modal];
    this._scopeAc?.abort(); const sc = (this._scopeAc = new AbortController());
    if (mod && !this._locked) { setLock(this.ownerDocument, true); this._locked = true; } else if (!mod && this._locked) { this._locked = false; setLock(this.ownerDocument, false); }
    if (mod) {
      if (!this._scrim) { this._scrim = this.ownerDocument.createElement('div'); this._scrim.className = 'imp-drawer-scrim'; this._scrim.setAttribute('data-imp-drawer-scrim', ''); this._scrim.setAttribute('data-focus-live', 'scrim'); this._scrim.setAttribute('aria-hidden', 'true'); }
      this._scrim.style.pointerEvents = '';
      if (!this._scrim.isConnected && this.parentNode) this.parentNode.insertBefore(this._scrim, this);
      this._scrim.addEventListener('click', () => { if (this.open && this.modal && this.dismissible && !isElementInert(this)) this.close('backdrop'); }, { signal: sc.signal });
    } else { this._scrim?.remove(); this._scrim = null; }
    const mid = !this._settled && this._sp !== null;
    this._settled = false; this.hidden = false; this.inert = false; this.style.pointerEvents = ''; this._syncVv();
    const [win, upd] = [this.ownerDocument.defaultView, (): void => { if (this.open) this._syncVv(); }];
    win?.addEventListener('resize', upd, { passive: true, signal: sc.signal });
    for (const ev of ['resize', 'scroll'] as const) win?.visualViewport?.addEventListener(ev, upd, { passive: true, signal: sc.signal });
    attachKeyboardScrollAnchor(this, { signal: sc.signal });
    this._w = Math.max(180, this.offsetWidth || (this.size === 'sm' ? 256 : this.size === 'lg' ? 448 : 320));
    if (isReducedMotion(this) || this.pin === 'docked' || wasOpen) { this._sp?.set(0); this._sig.set(true); }
    else { if (mid) this.dataset['state'] = 'entering'; else this._sp?.set(this._w); this._sig.set(true); void this._sp?.retarget(0).then(() => { if (tok === this._epoch) this.dataset['state'] = 'open'; }); }
    // Ensure inline pointerEvents is always cleared after `presence()` transitions to open.
    this.style.pointerEvents = '';
    if (this.pin !== 'docked' && this.dismissible) { const g = globalThis as Record<symbol, number | undefined>; this.dataset['impEsc'] = String((g[ESEQ] = (g[ESEQ] ?? 0) + 1)); } else delete this.dataset['impEsc'];
    this._restoreFocus = true;
    const host = this;
    if (this.pin !== 'docked') pushFocusScope(this, { layer: 'drawer', trap: mod, modal: mod, initialFocus: () => this.querySelector<HTMLElement>('[autofocus], [data-initial-focus]'), get restoreFocus() { return host._restoreFocus; }, ...(this.dismissible ? { onDismiss: () => this.close('escape') } : {}), signal: sc.signal });
  }
  private _deactivate(vel?: number): void {
    const tok = ++this._epoch; delete this.dataset['impEsc'];
    // Mark exiting & inert before aborting the focus scope so syncInert keeps this drawer inert
    // while an outer modal (e.g. a dialog opened from inside the drawer) finishes closing.
    // Rely on `:scope[data-state='exiting']` + `presence()` for exiting pointer-events so
    // `presence()` never snapshots inline `pointer-events: none` and re-applies it on reopen.
    this.inert = true; this.dataset['state'] = 'exiting';
    this._scopeAc?.abort(); this._scopeAc = null;
    this._restoreFocus = true;
    if (this._scrim) this._scrim.style.pointerEvents = 'none';
    const done = (): void => {
      if (tok !== this._epoch || this.open) return;
      this._settled = true; this._sig.set(false); this.hidden = true; this.dataset['state'] = 'closed';
      for (const k of ['--_drw-vv-top', '--_drw-vv-bottom', '--_drw-vv-h']) this.style.removeProperty(k); this.removeAttribute('data-kb-open');
      this._scrim?.remove(); if (this._locked) { this._locked = false; setLock(this.ownerDocument, false); }
    };
    if (isReducedMotion(this) || this.pin === 'docked' || !this._sp) { this._sp?.set(this._w); done(); }
    else void this._sp.retarget(this._w, vel !== undefined ? { velocity: vel } : undefined).then(done);
  }
}
if (typeof customElements !== 'undefined' && !customElements.get('imp-drawer')) customElements.define('imp-drawer', ImpDrawer);
