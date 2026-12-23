// <imp-dialog> — Native Top-Layer modal <dialog>, FocusLayer 'modal', CloseWatcher, scroll lock & presence() (ui/SPEC.md §7.3 #90).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { getResponderChain, isElementInert, isElementVisible, pushFocusScope } from '../core/focus';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';
import { attachKeyboardScrollAnchor, readVisualViewportInsets } from './scroll_helpers';

export type DialogSize = 'sm' | 'md' | 'lg';
export type DialogCloseReason = 'escape' | 'backdrop' | 'close-button' | 'programmatic';
export interface DialogCloseOptions { readonly restoreFocus?: boolean; readonly onExited?: () => void; }

type LockMap = WeakMap<Document, { n: number; ov: string }>;
let seq = 0;
const LOCK = Symbol.for('imp.overlay.scrollLock');
const setLock = (d: Document, on: boolean): void => {
  const m = (((globalThis as Record<symbol, LockMap | undefined>)[LOCK]) ??= new WeakMap()); const c = m.get(d); const h = d.documentElement;
  if (on) { if (c) c.n++; else m.set(d, { n: 1, ov: h.style.overflow }); h.style.overflow = 'hidden'; }
  else if (c && --c.n <= 0) { h.style.overflow = c.ov; m.delete(d); }
};
const isEsc = (e: KeyboardEvent): boolean => e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
const hasSubPop = (r: HTMLElement): boolean => Array.from(r.ownerDocument.querySelectorAll<HTMLElement>(':popover-open')).some((p) => p !== r && !p.hasAttribute('data-imp-toast-region') && !p.hasAttribute('data-hud') && !isElementInert(p) && (r.contains(p) || getResponderChain(p).includes(r)));
const TAB = 'a[href],button:not([disabled]),input:not([disabled]):not([type="hidden"]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';
const VV_KEYS = ['--_dlg-vv-top', '--_dlg-vv-bottom', '--_dlg-vv-h'] as const;
const mkSig = () => { let v = false; const s = new Set<(b: boolean) => void>(); return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } }; };
const upgrade = (el: object, ks: readonly string[]): void => { const r = el as Record<string, unknown>; for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; } };
const place = (p: HTMLElement, n: Node): void => {
  const mv = (p as HTMLElement & { moveBefore?: (a: Node, b: Node | null) => void }).moveBefore;
  if (typeof mv === 'function' && n.isConnected) { try { mv.call(p, n, null); return; } catch { /* fallback */ } }
  p.appendChild(n);
};

export class ImpDialog extends HTMLElement {
  static readonly observedAttributes = ['open', 'title', 'description', 'size', 'dismissible', 'loading'] as const;
  private _dlg: HTMLDialogElement | null = null; private _titleEl: HTMLHeadingElement | null = null;
  private _descEl: HTMLParagraphElement | null = null; private _closeBtn: HTMLButtonElement | null = null;
  private _mo: MutationObserver | null = null; private _ac: AbortController | null = null;
  private _scopeAc: AbortController | null = null; private _drv: DrivableHandle | null = null;
  private _locked = false; private _sync = false; private _title = '';
  private _restoreFocus = true; private _afterExit: (() => void) | null = null;
  private readonly _sig = mkSig();

  get open(): boolean { return this.hasAttribute('open'); }
  set open(v: boolean) { this._setOpen(Boolean(v), 'programmatic', false); }
  override get title(): string { return this._title || (this.getAttribute('title') ?? ''); }
  override set title(v: string) { this._title = v ?? ''; if (this.hasAttribute('title')) this.removeAttribute('title'); this._syncHead(); this._drv?.bumpEpoch(); }
  get description(): string { return this.getAttribute('description') ?? ''; }
  set description(v: string) { if (v) this.setAttribute('description', v); else this.removeAttribute('description'); }
  get size(): DialogSize { const s = this.getAttribute('size'); return s === 'sm' || s === 'lg' ? s : 'md'; }
  set size(v: DialogSize) { this.setAttribute('size', v); }
  get dismissible(): boolean { return this.getAttribute('dismissible') !== 'false'; }
  set dismissible(v: boolean) { this.setAttribute('dismissible', v ? 'true' : 'false'); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }
  get dialogElement(): HTMLDialogElement | null { return this._dlg; }

  connectedCallback(): void {
    upgrade(this, ['title', 'description', 'size', 'dismissible', 'loading', 'open']);
    if (this.hasAttribute('title')) { this._title = this.getAttribute('title') ?? ''; this.removeAttribute('title'); }
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this._buildDom(ac.signal);
    this._sig.set(false);
    presence(this._dlg!, this._sig, { keepAlive: true, onExited: () => { if (!this.open) this._finish(); }, signal: ac.signal });
    this._drv = attachDrivable(this._dlg!, {
      kind: 'dialog', label: () => this._title || this.getAttribute('aria-label') || 'Dialog',
      state: () => ({ open: this.open, size: this.size, dismissible: this.dismissible, loading: this.loading }),
      commands: [
        { id: 'dialog.open', title: 'Open dialog', description: 'Opens modal dialog', door: 'two-way', capabilities: ['ui.navigate'], run: () => (this.show(), { value: true, undo: () => this.close() }) },
        { id: 'dialog.close', title: 'Close dialog', description: 'Closes modal dialog', door: 'two-way', capabilities: ['ui.navigate'], run: () => (this.close(), { value: false, undo: () => this.show() }) },
      ],
    }, { signal: ac.signal });
    if (this.open) this._activate();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._mo?.disconnect(); this._mo = null; this._afterExit = null; this._finish(); this._ac?.abort(); this._ac = null; }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._sync) return;
    if (n === 'title' && v !== null) { this._title = v; this.removeAttribute('title'); this._syncHead(); }
    else if (n === 'open') { if (this.open) this._activate(); else this._deactivate(); }
    else this._syncHead();
    this._drv?.bumpEpoch();
  }

  show(): void { this._setOpen(true, 'programmatic', true); }
  close(reason: DialogCloseReason = 'programmatic', opts?: DialogCloseOptions): void {
    if (!this.open) return;
    this._restoreFocus = opts?.restoreFocus ?? true;
    this._afterExit = this._ac ? (opts?.onExited ?? null) : null;
    this._setOpen(false, reason, true);
  }
  private _buildDom(sig: AbortSignal): void {
    if (!this._dlg) {
      const [doc, kids] = [this.ownerDocument, Array.from(this.childNodes)];
      const dlg = (this._dlg = doc.createElement('dialog'));
      dlg.className = 'imp-dialog-surface'; dlg.setAttribute('aria-modal', 'true'); dlg.tabIndex = -1;
      const head = doc.createElement('div'); head.className = 'imp-dialog-chrome'; head.setAttribute('data-imp-chrome', '');
      this._titleEl = doc.createElement('h2'); this._titleEl.className = 'imp-dialog-title'; this._titleEl.id = `imp-dlg-t-${++seq}`;
      this._closeBtn = doc.createElement('button'); this._closeBtn.type = 'button'; this._closeBtn.className = 'imp-dialog-close'; this._closeBtn.setAttribute('aria-label', 'Close'); this._closeBtn.textContent = '×';
      this._descEl = doc.createElement('p'); this._descEl.className = 'imp-dialog-desc'; this._descEl.id = `imp-dlg-d-${++seq}`; this._descEl.setAttribute('data-imp-chrome', '');
      head.append(this._titleEl, this._closeBtn); dlg.append(head, this._descEl);
      this.appendChild(dlg);
      for (const n of kids) place(dlg, n);
    }
    this._mo?.disconnect();
    if (typeof MutationObserver === 'function') {
      this._mo = new MutationObserver(() => { for (const c of Array.from(this.childNodes)) if (c !== this._dlg) place(this._dlg!, c); });
      this._mo.observe(this, { childList: true });
    }
    const d = this._dlg;
    d.addEventListener('cancel', (e) => e.preventDefault(), { signal: sig });
    d.addEventListener('keydown', (e) => { if (isEsc(e) && this.open && this.dismissible && !isElementInert(d) && !hasSubPop(d)) { e.preventDefault(); e.stopPropagation(); this.close('escape'); } }, { signal: sig });
    const outside = (e: MouseEvent): boolean => { const r = d.getBoundingClientRect(); return e.target === d && (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom); };
    let armed = false;
    d.addEventListener('pointerdown', (e) => { armed = outside(e); }, { signal: sig });
    d.addEventListener('click', (e) => { if (armed && this.dismissible && outside(e)) this.close('backdrop'); armed = false; }, { signal: sig });
    attachPress(this._closeBtn!, { signal: sig, disabled: () => !this.dismissible, onPress: () => this.close('close-button') });
    this._syncHead();
  }
  private _syncHead(): void {
    const [dlg, h, p, x] = [this._dlg, this._titleEl, this._descEl, this._closeBtn];
    if (!dlg || !h || !p || !x) return;
    h.textContent = this._title; h.hidden = !this._title;
    if (this._title) dlg.setAttribute('aria-labelledby', h.id);
    else { dlg.removeAttribute('aria-labelledby'); const al = this.getAttribute('aria-label'); if (al) dlg.setAttribute('aria-label', al); }
    p.textContent = this.description; p.hidden = !this.description;
    if (this.description) dlg.setAttribute('aria-describedby', p.id); else dlg.removeAttribute('aria-describedby');
    const lockClose = this.loading && !this.dismissible;
    x.hidden = !this.dismissible && !lockClose;
    x.disabled = lockClose;
    if (this.loading) dlg.setAttribute('aria-busy', 'true'); else dlg.removeAttribute('aria-busy');
  }
  private _setOpen(next: boolean, reason: DialogCloseReason, emit: boolean): void {
    if (next === this.open) return;
    this._sync = true; this.toggleAttribute('open', next); this._sync = false;
    if (this._ac) { if (next) this._activate(); else this._deactivate(); }
    this._drv?.bumpEpoch();
    if (emit) { this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: next }, bubbles: true, composed: true })); if (!next) this.dispatchEvent(new CustomEvent('imp-close', { detail: { reason }, bubbles: true, composed: true })); }
  }
  private _syncVv(): void {
    const [dlg, doc] = [this._dlg, this.ownerDocument]; const win = dlg && this.isConnected ? doc.defaultView : null; if (!dlg || !win) return;
    const st = dlg.style, ins = readVisualViewportInsets(doc, win, st.getPropertyValue(VV_KEYS[2]) !== '', this);
    dlg.toggleAttribute('data-kb-open', ins.keyboardOpen);
    if (ins.top > 0 || ins.bottom > 0) { st.setProperty(VV_KEYS[0], `${ins.top}px`); st.setProperty(VV_KEYS[1], `${ins.bottom}px`); st.setProperty(VV_KEYS[2], `${ins.height}px`); } else for (const k of VV_KEYS) st.removeProperty(k);
  }
  private _activate(): void {
    const dlg = this._dlg; if (!dlg) return;
    this._restoreFocus = true; this._afterExit = null;
    this._syncVv();
    if (!this._locked) { setLock(this.ownerDocument, true); this._locked = true; }
    const fresh = !this._scopeAc;
    let sc: AbortController | null = null;
    if (fresh) {
      const [nextSc, win, host, upd] = [(this._scopeAc = new AbortController()), this.ownerDocument.defaultView, this, (): void => { if (this.open) this._syncVv(); }];
      sc = nextSc;
      // `pushFocusScope` reads `restoreFocus` on scope abort; expose a getter so `close(..., { restoreFocus: false })` applies.
      pushFocusScope(dlg, { layer: 'modal', trap: true, modal: true, get restoreFocus() { return host._restoreFocus; }, ...(this.dismissible ? { onDismiss: () => { if (this.open && this.dismissible) this.close('escape'); } } : {}), signal: nextSc.signal });
      win?.addEventListener('resize', upd, { passive: true, signal: nextSc.signal });
      for (const ev of ['resize', 'scroll'] as const) win?.visualViewport?.addEventListener(ev, upd, { passive: true, signal: nextSc.signal });
    }
    dlg.hidden = false; if (!dlg.open) { try { dlg.showModal(); } catch { dlg.setAttribute('open', ''); } }
    this._sig.set(true);
    if (sc) attachKeyboardScrollAnchor(dlg, { signal: sc.signal });
    if (fresh || !dlg.contains(this.ownerDocument.activeElement)) {
      const tgt = dlg.querySelector<HTMLElement>('[autofocus]') ?? Array.from(dlg.querySelectorAll<HTMLElement>(TAB)).find((e) => e !== this._closeBtn && e.tabIndex >= 0 && isElementVisible(e)) ?? (this._closeBtn && !this._closeBtn.hidden ? this._closeBtn : dlg);
      tgt.focus({ preventScroll: true });
    }
  }
  private _deactivate(): void { this._sig.set(false); }
  private _finish(): void {
    const sc = this._scopeAc; this._scopeAc = null;
    const after = this._afterExit; this._afterExit = null;
    if (this._dlg) { for (const k of VV_KEYS) this._dlg.style.removeProperty(k); this._dlg.removeAttribute('data-kb-open'); if (this._dlg.open) { try { this._dlg.close(); } catch { this._dlg.removeAttribute('open'); } } }
    sc?.abort(); if (this._locked) { this._locked = false; setLock(this.ownerDocument, false); }
    this._restoreFocus = true;
    after?.();
  }
}
if (typeof customElements !== 'undefined' && !customElements.get('imp-dialog')) customElements.define('imp-dialog', ImpDialog);
