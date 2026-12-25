// <imp-popover> — Top-Layer anchored popover, hover safe-triangle, aux placement & which-key chord HUD.
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { type Placement, attachFloating, resolveSafeWorkRect } from '../core/floating';
import { announce, getResponderChain, isElementInert, isElementVisible, pushFocusScope, setAnchorOwner } from '../core/focus';
import { type ChordContinuation, type KeyEngine, type SubscribableSignal, formatChord } from '../core/key';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';

export type PopoverTrigger = 'click' | 'hover' | 'manual';
export type PopoverChordSource = SubscribableSignal<ChordContinuation | null> | KeyEngine;
export const WHICH_KEY_DELAY_MS = 220;
export const isCoarseOnlyTouch = (doc?: Document | null): boolean => Boolean(doc?.defaultView?.matchMedia?.('(any-hover: none) and (any-pointer: coarse)').matches);
const isRtl = (a: Element): boolean => (a.ownerDocument?.defaultView?.getComputedStyle?.(a)?.direction || a.closest?.('[dir]')?.getAttribute('dir')?.toLowerCase()) === 'rtl';
export const resolveAuxPlacement = (a: Element | null, fb: Placement = 'bottom-end'): Placement => { const r = a?.closest?.('[data-slot=rail]') ?? a?.closest?.('[data-orientation=vertical]'); return r ? (r.getAttribute('data-side') === 'end' ? 'start-start' : 'end-start') : a?.closest?.('[data-slot=bottombar]') ? 'top' : fb; };
export const resolveAuxOpenKey = (a: Element | null): 'ArrowDown' | 'ArrowLeft' | 'ArrowRight' => { const p = !a || a.closest?.('[data-orientation],[data-slot=rail]')?.getAttribute('data-orientation') === 'horizontal' ? '' : resolveAuxPlacement(a); return a && (p === 'end-start' || p === 'start-start') ? ((p === 'start-start') !== isRtl(a) ? 'ArrowLeft' : 'ArrowRight') : 'ArrowDown'; };
export function clampPopoverSafeRect(a: Element | null): DOMRectReadOnly {
  const s = resolveSafeWorkRect(a), w = a?.ownerDocument?.defaultView, vv = w?.visualViewport; if (!w) return s;
  const [vl, vt] = [vv?.offsetLeft ?? 0, vv?.offsetTop ?? 0], [vr, vb] = [vl + (vv?.width ?? w.innerWidth), vt + (vv?.height ?? w.innerHeight)];
  let [l, t, r, b] = s.width > 0 && s.height > 0 ? [Math.max(vl, s.left), Math.max(vt, s.top), Math.min(vr, s.right), Math.min(vb, s.bottom)] : [vl, vt, vr, vb];
  if (r <= l || b <= t) [l, t, r, b] = [vl, vt, vr, vb];
  const rr = a?.closest?.('[data-slot=rail]')?.getBoundingClientRect();
  if (rr && rr.width > 0 && rr.height > 0) { if (rr.left + rr.width / 2 <= (vl + vr) / 2) l = Math.max(l, rr.right); else r = Math.min(r, rr.left); }
  const [cw, ch] = [Math.max(0, r - l), Math.max(0, b - t)], o = { x: l, y: t, left: l, top: t, width: cw, height: ch, right: l + cw, bottom: t + ch };
  return typeof DOMRectReadOnly === 'function' ? new DOMRectReadOnly(l, t, cw, ch) : { ...o, toJSON: () => ({ ...o }) };
}

let seq = 0;
const uid = (el: HTMLElement, p: string): string => el.id || (el.id = `imp-${p}-${++seq}`);
const topOn = (el: HTMLElement): void => { try { if (el.showPopover && !el.matches(':popover-open')) el.showPopover(); } catch { /* noop */ } };
const topOff = (el: HTMLElement): void => { try { if (el.hidePopover && el.matches(':popover-open')) el.hidePopover(); } catch { /* noop */ } };
const isEsc = (e: KeyboardEvent): boolean => e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
const ESEQ = Symbol.for('imp.overlay.escSeq');
const stampEsc = (el: HTMLElement): void => { const g = globalThis as Record<symbol, number | undefined>; el.dataset['impEsc'] = String((g[ESEQ] = (g[ESEQ] ?? 0) + 1)); };
const isTopEsc = (r: HTMLElement): boolean => !isElementInert(r) && !Array.from(r.ownerDocument.querySelectorAll<HTMLElement>('[data-imp-esc]')).some((p) => p !== r && !isElementInert(p) && Number(p.dataset['impEsc']) > Number(r.dataset['impEsc']));
const s2d = (px: number, py: number, ax: number, ay: number, bx: number, by: number): number => (px - bx) * (ay - by) - (ax - bx) * (py - by);
const inTri = (px: number, py: number, ax: number, ay: number, bx: number, by: number, cx: number, cy: number): boolean => { const [a, b, c] = [s2d(px, py, ax, ay, bx, by), s2d(px, py, bx, by, cx, cy), s2d(px, py, cx, cy, ax, ay)]; return !((a < 0 || b < 0 || c < 0) && (a > 0 || b > 0 || c > 0)); };
const TAB = 'a[href],button:not([disabled]),input:not([disabled]):not([type="hidden"]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';
const mkSig = () => { let v = false; const s = new Set<(b: boolean) => void>(); return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } }; };
const upgrade = (el: object, ks: readonly string[]): void => { const r = el as Record<string, unknown>; for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; } };

export class ImpPopover extends HTMLElement {
  static readonly observedAttributes = ['open', 'anchor', 'placement', 'trigger', 'modal', 'arrow', 'disabled'] as const;
  private _ac: AbortController | null = null; private _trigAc: AbortController | null = null;
  private _scopeAc: AbortController | null = null; private _floatAc: AbortController | null = null;
  private _floatCtl: { update(): void } | null = null; private _anchorEl: HTMLElement | null = null;
  private _chordSrc: PopoverChordSource | null = null; private _chordUnsub: (() => void) | null = null;
  private _hudT: ReturnType<typeof setTimeout> | undefined; private _hovT: ReturnType<typeof setTimeout> | undefined;
  private _drv: DrivableHandle | null = null; private _sync = false; private _ret = false;
  private readonly _sig = mkSig();
  get open(): boolean { return this.hasAttribute('open'); } set open(v: boolean) { this._setOpen(Boolean(v), false); }
  get anchor(): HTMLElement | string | null { return this._anchorEl ?? this.getAttribute('anchor'); }
  set anchor(v: HTMLElement | string | null) {
    this._anchorEl = v instanceof HTMLElement ? v : null;
    if (typeof v === 'string') this.setAttribute('anchor', v); else if (v === null) this.removeAttribute('anchor');
    if (this._ac) { this._bindTrigger(); if (this.open) this._place(); }
  }
  get placement(): Placement { return (this.getAttribute('placement') as Placement | null) ?? 'bottom-start'; } set placement(v: Placement) { this.setAttribute('placement', v); }
  get trigger(): PopoverTrigger { const t = this.getAttribute('trigger'); return t === 'hover' || t === 'manual' ? t : 'click'; } set trigger(v: PopoverTrigger) { this.setAttribute('trigger', v); }
  get modal(): boolean { return this.hasAttribute('modal'); } set modal(v: boolean) { this.toggleAttribute('modal', Boolean(v)); }
  get arrow(): boolean { return this.hasAttribute('arrow'); } set arrow(v: boolean) { this.toggleAttribute('arrow', Boolean(v)); }
  get disabled(): boolean { return this.hasAttribute('disabled'); } set disabled(v: boolean) { this.toggleAttribute('disabled', Boolean(v)); }
  get chordSource(): PopoverChordSource | null { return this._chordSrc; } set chordSource(v: PopoverChordSource | null) { this._chordSrc = v; if (this._ac) this._bindChord(); }

  connectedCallback(): void {
    upgrade(this, ['anchor', 'placement', 'trigger', 'modal', 'arrow', 'disabled', 'chordSource', 'open']);
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this.setAttribute('popover', 'manual'); uid(this, 'pop');
    if (!this.hasAttribute('role')) this.setAttribute('role', this.modal ? 'dialog' : 'group');
    this._sig.set(false);
    presence(this, this._sig, { keepAlive: true, onExited: () => { if (!this.open) { this._floatAc?.abort(); this._floatAc = this._floatCtl = null; topOff(this); } }, signal: ac.signal });
    this._drv = attachDrivable(this, {
      kind: 'popover', label: () => this.getAttribute('aria-label') ?? (this._chordSrc ? 'Key chord help' : 'Popover'),
      state: () => ({ open: this.open, placement: this.dataset['placement'] ?? this.placement, modal: this.modal, hud: Boolean(this._chordSrc) }),
      commands: [
        { id: 'popover.open', title: 'Open popover', description: 'Opens popover', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.show(); return { value: true, undo: () => this.hide() }; } },
        { id: 'popover.close', title: 'Close popover', description: 'Closes popover', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.hide(); return { value: false, undo: () => this.show() }; } },
        { id: 'popover.toggle', title: 'Toggle popover', description: 'Toggles popover', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.toggle(); return { value: this.open, undo: () => this.toggle() }; } },
      ],
    }, { signal: ac.signal });
    this._bindTrigger(); this._bindChord();
    if (this.open && !this._chordSrc) { if (!this.disabled) this._activate(); else { this._sync = true; this.removeAttribute('open'); this._sync = false; } }
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    delete this.dataset['impEsc']; clearTimeout(this._hudT); clearTimeout(this._hovT);
    this._chordUnsub?.(); this._chordUnsub = null;
    this._scopeAc?.abort(); this._floatAc?.abort(); this._trigAc?.abort(); this._ac?.abort();
    this._scopeAc = this._floatAc = this._trigAc = this._ac = null; this._floatCtl = null; topOff(this);
  }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._sync) return;
    if (n === 'open') { if (!this.open) this._deactivate(); else if (!this.disabled) this._activate(); else { this._sync = true; this.removeAttribute('open'); this._sync = false; } }
    else if (n === 'anchor' || n === 'trigger') { this._bindTrigger(); if (this.open) this._place(); }
    else if (n === 'disabled' && this.disabled && this.open) this.hide();
    else if (this.open) this._place();
  }

  show(anchor?: HTMLElement | null): void {
    if (anchor !== undefined) { const p = this._resolveAnchor(); if (p && this.trigger === 'click') p.setAttribute('aria-expanded', 'false'); this._anchorEl = anchor; if (this._ac) this._bindTrigger(); }
    if (!this.disabled) { if (this.open) { if (this._ac) this._place(); } else this._setOpen(true, true); }
  }
  hide(): void { clearTimeout(this._hovT); this._setOpen(false, true); }
  toggle(anchor?: HTMLElement | null): void { if (this.open && (anchor === undefined || anchor === this._resolveAnchor())) this.hide(); else this.show(anchor); }
  updatePosition(): void { if (this._chordSrc) this._placeHud(); else this._floatCtl?.update(); }

  private _resolveAnchor(): HTMLElement | null {
    if (this._anchorEl?.isConnected) return this._anchorEl;
    const id = this.getAttribute('anchor')?.trim().replace(/^#/, '');
    return id ? this.ownerDocument.getElementById(id) : null;
  }
  private _setOpen(next: boolean, emit: boolean): void {
    if ((next && this.disabled) || next === this.open) return;
    this._sync = true; this.toggleAttribute('open', next); this._sync = false;
    if (this._ac) { if (next) this._activate(); else this._deactivate(); }
    this._drv?.bumpEpoch();
    if (emit) { this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: next }, bubbles: true, composed: true })); if (!next) this.dispatchEvent(new CustomEvent('imp-close', { bubbles: true, composed: true })); }
  }
  private _place(): void {
    this._floatAc?.abort(); const ac = (this._floatAc = new AbortController()), upd = (): void => this.updatePosition();
    this.ownerDocument.addEventListener('imp-safe-rect-change', upd, { signal: ac.signal });
    if (this._chordSrc) {
      this._placeHud(); const win = this.ownerDocument.defaultView;
      win?.addEventListener('resize', upd, { passive: true, signal: ac.signal }); win?.visualViewport?.addEventListener('resize', upd, { passive: true, signal: ac.signal }); return;
    }
    let arrow = this.querySelector<HTMLElement>(':scope > [data-imp-arrow]') ?? undefined;
    if (!this.arrow) { arrow?.remove(); arrow = undefined; }
    else if (!arrow) { arrow = this.ownerDocument.createElement('span'); arrow.className = 'imp-popover-arrow'; arrow.setAttribute('data-imp-arrow', ''); arrow.setAttribute('aria-hidden', 'true'); this.prepend(arrow); }
    const anc = this._resolveAnchor(); setAnchorOwner(this, anc); if (!anc) return;
    if (this.trigger === 'click') anc.setAttribute('aria-expanded', 'true');
    this._floatCtl = attachFloating(anc, this, { placement: this.placement, offset: arrow ? 9 : 6, flip: true, shift: true, safeRect: () => clampPopoverSafeRect(anc), ...(arrow ? { arrow } : {}), signal: ac.signal });
  }
  private _activate(): void {
    this._scopeAc?.abort(); this.hidden = false; topOn(this); this._place(); this._sig.set(true);
    if (this._chordSrc) return;
    const [sc, live] = [(this._scopeAc = new AbortController()), this.trigger !== 'hover' && !this.hasAttribute('data-passive')];
    if (this.modal) this.setAttribute('aria-modal', 'true'); else this.removeAttribute('aria-modal');
    pushFocusScope(this, {
      layer: this.modal ? 'modal' : 'popover', trap: this.modal, modal: this.modal, restoreFocus: live,
      ...(live ? { initialFocus: () => Array.from(this.querySelectorAll<HTMLElement>(TAB)).find(isElementVisible) ?? this } : {}),
      onDismiss: () => this.hide(), signal: sc.signal,
    });
    stampEsc(this);
    this.ownerDocument.addEventListener('keydown', (e) => { if (isEsc(e) && this.open && isTopEsc(this)) { e.preventDefault(); e.stopImmediatePropagation(); this.hide(); } }, { signal: sc.signal });
    this.ownerDocument.addEventListener('pointerdown', (e) => {
      const t = e.target instanceof Element ? e.target : null;
      if (t && !t.closest('[data-imp-preserve-overlays]') && !this.contains(t) && !this._resolveAnchor()?.contains(t) && !getResponderChain(t).includes(this)) this.hide();
    }, { capture: true, signal: sc.signal });
  }
  private _deactivate(): void {
    delete this.dataset['impEsc']; clearTimeout(this._hovT); this._ret = this.contains(this.ownerDocument.activeElement); if (this._ret) queueMicrotask(() => { this._ret = false; });
    const anc = this._resolveAnchor(); if (anc && this.trigger === 'click') anc.setAttribute('aria-expanded', 'false');
    this._scopeAc?.abort(); this._scopeAc = null; if (this._ret && anc && (this.trigger === 'hover' || this.hasAttribute('data-passive')) && !isElementInert(anc) && isElementVisible(anc)) anc.focus({ preventScroll: true }); this._sig.set(false);
  }
  private _bindTrigger(): void {
    this._trigAc?.abort(); this._trigAc = null;
    const anc = this._chordSrc || this.trigger === 'manual' ? null : this._resolveAnchor(); if (!anc) return;
    const sig = (this._trigAc = new AbortController()).signal;
    if (this.trigger === 'click') {
      anc.setAttribute('aria-haspopup', this.modal ? 'dialog' : 'true'); anc.setAttribute('aria-controls', this.id); anc.setAttribute('aria-expanded', String(this.open));
      if (anc.tagName === 'IMP-BUTTON' && typeof customElements !== 'undefined' && customElements.get('imp-button')) anc.addEventListener('imp-action', (e) => { if (e.target === anc && !this.disabled) this.toggle(); }, { signal: sig });
      else attachPress(anc, { signal: sig, disabled: () => this.disabled, onPress: () => this.toggle() });
      return;
    }
    let corAc: AbortController | null = null, tf = false;
    const stop = (): void => { corAc?.abort(); corAc = null; clearTimeout(this._hovT); }, noHov = (pt?: string): boolean => pt === 'touch' || isCoarseOnlyTouch(this.ownerDocument);
    sig.addEventListener('abort', stop, { once: true });
    anc.addEventListener('pointerdown', (e) => { tf = noHov(e.pointerType); stop(); }, { passive: true, signal: sig });
    anc.addEventListener('pointerenter', (e) => { if (noHov(e.pointerType)) return; stop(); const d = Number(this.dataset['hoverDelay']) || 0; if (d > 0) this._hovT = setTimeout(() => { if (!this.disabled && !isElementInert(anc) && !noHov()) this.show(); }, d); else this.show(); }, { signal: sig });
    this.addEventListener('pointerenter', stop, { signal: sig });
    this.addEventListener('pointerleave', (e) => { if (e.pointerType === 'touch' || isElementInert(this)) return; stop(); this._hovT = setTimeout(() => { if (!isElementInert(this) && !anc.matches(':hover') && !this.matches(':hover')) this.hide(); }, 90); }, { signal: sig });
    anc.addEventListener('pointerleave', (e) => {
      if (e.pointerType === 'touch' || (this.open && isElementInert(this))) return;
      stop(); if (!this.open) return; const [ox, oy, pr, s] = [e.clientX, e.clientY, this.getBoundingClientRect(), this.dataset['side'] ?? 'bottom'];
      const [bx, by, cx, cy] = s === 'top' ? [pr.left, pr.bottom, pr.right, pr.bottom] : s === 'left' ? [pr.right, pr.top, pr.right, pr.bottom] : s === 'right' ? [pr.left, pr.top, pr.left, pr.bottom] : [pr.left, pr.top, pr.right, pr.top];
      corAc = new AbortController();
      this._hovT = setTimeout(() => { stop(); if (!isElementInert(this) && !this.matches(':hover') && !anc.matches(':hover')) this.hide(); }, 260);
      this.ownerDocument.addEventListener('pointermove', (m) => {
        if (isElementInert(this) || this.matches(':hover') || anc.matches(':hover')) stop();
        else if (!inTri(m.clientX, m.clientY, ox, oy, bx, by, cx, cy)) { stop(); this.hide(); }
      }, { passive: true, signal: corAc.signal });
    }, { signal: sig });
    anc.addEventListener('focusin', (e) => { const skip = tf || this._ret, r = e.relatedTarget instanceof Node ? e.relatedTarget : null; tf = this._ret = false; if (skip || (r && this.contains(r)) || this.hasAttribute('data-imp-aux') || noHov()) return; stop(); this.show(); }, { signal: sig });
    anc.addEventListener('focusout', (e) => { const r = e.relatedTarget instanceof Node ? e.relatedTarget : null; if (isElementInert(this) || (r instanceof Element && r.closest('[data-imp-preserve-overlays]'))) return; if ((!r || (!this.contains(r) && !anc.contains(r))) && !this.matches(':hover')) this.hide(); }, { signal: sig });
  }
  private _bindChord(): void {
    clearTimeout(this._hudT); this._chordUnsub?.(); this._chordUnsub = null;
    const src = this._chordSrc;
    if (!src) { delete this.dataset['hud']; this.querySelector(':scope > [data-imp-hud]')?.remove(); return; }
    this.dataset['hud'] = 'true'; this.setAttribute('role', 'region');
    if (!this.hasAttribute('aria-label')) this.setAttribute('aria-label', 'Active key chord');
    const isEng = (v: PopoverChordSource): v is KeyEngine => 'activeChord' in v;
    const [sig, fmt] = [isEng(src) ? src.activeChord : src, isEng(src) ? (c: string) => src.formatChord(c) : (c: string) => formatChord(c)];
    const onC = (c: ChordContinuation | null): void => {
      clearTimeout(this._hudT);
      if (!c || !c.options.length) { if (this.open) this.hide(); return; }
      const go = (): void => {
        this._renderHud(c, fmt); if (!this.open) this._setOpen(true, true); else this._placeHud();
        announce(`${c.mode === 'hydra' ? c.prefix.join(' ') : fmt(c.prefix.join(' '))}, ${c.options.length} bindings`, 'polite', this.ownerDocument);
      };
      if (c.mode === 'hydra' || c.prefix.length >= 2 || c.prefix[0] === '?' || this.open) go();
      else this._hudT = setTimeout(go, WHICH_KEY_DELAY_MS);
    };
    this._chordUnsub = sig.subscribe(onC); onC(sig.value);
  }
  private _renderHud(c: ChordContinuation, fmt: (s: string) => string): void {
    const doc = this.ownerDocument;
    let box = this.querySelector<HTMLElement>(':scope > [data-imp-hud]');
    if (!box) { box = doc.createElement('div'); box.setAttribute('data-imp-hud', ''); this.append(box); }
    const [head, pre, esc, grid] = [doc.createElement('div'), doc.createElement('kbd'), doc.createElement('span'), doc.createElement('div')];
    head.className = 'imp-popover-hud-head'; pre.className = 'imp-popover-kbd'; esc.className = 'imp-popover-hud-hint'; grid.className = 'imp-popover-hud-grid';
    pre.textContent = c.mode === 'hydra' ? c.prefix.join(' ') : fmt(c.prefix.join(' '));
    esc.textContent = `${fmt('Escape')} cancel`; head.append(pre, esc);
    for (const opt of c.options) {
      const [row, k, lb] = [doc.createElement('div'), doc.createElement('kbd'), doc.createElement('span')];
      row.className = 'imp-popover-hud-row'; k.className = 'imp-popover-kbd'; lb.className = 'imp-popover-hud-label';
      k.textContent = fmt(opt.key); lb.textContent = opt.isGroup ? `${opt.label} +` : opt.label;
      row.append(k, lb); grid.append(row);
    }
    box.replaceChildren(head, grid);
  }
  private _placeHud(): void {
    const [safe, pad, rtl] = [clampPopoverSafeRect(this), 8, isRtl(this)];
    const [maxW, maxH] = [Math.max(0, Math.floor(safe.width - pad * 2)), Math.max(0, Math.floor(safe.height - pad * 2))];
    Object.assign(this.style, { position: 'fixed', inset: 'auto', margin: '0', maxInlineSize: `${maxW}px`, maxBlockSize: `${maxH}px` });
    const [w, h] = [Math.min(this.offsetWidth || 240, maxW), Math.min(this.offsetHeight || 96, maxH)];
    const x = Math.max(safe.left + pad, rtl ? safe.left + pad : safe.right - pad - w);
    let y = Math.max(safe.top + pad, safe.bottom - pad - h);
    const ae = this.ownerDocument.activeElement;
    if (ae instanceof HTMLElement && ae !== this.ownerDocument.body && !this.contains(ae)) {
      const r = ae.getBoundingClientRect();
      if (r.width > 0 && r.height > 0 && x < r.right && x + w > r.left && y < r.bottom && y + h > r.top) {
        if (safe.top + pad + h <= r.top || safe.bottom - r.bottom < r.top - safe.top) y = safe.top + pad;
      }
    }
    this.style.left = `${Math.round(x)}px`; this.style.top = `${Math.round(y)}px`;
    this.style.setProperty('--imp-transform-origin', `${rtl ? 0 : w}px ${h}px`);
  }
}
if (typeof customElements !== 'undefined' && !customElements.get('imp-popover')) customElements.define('imp-popover', ImpPopover);
