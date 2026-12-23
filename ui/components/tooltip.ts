// <imp-tooltip> — WCAG 1.4.13 Top-Layer hint: 400ms cold, 0ms warm handoff & single-level Esc (ui/SPEC.md §7.3 #93).
import { type Placement, attachFloating } from '../core/floating';
import { isElementInert, registerEscapePreemptor, setAnchorOwner } from '../core/focus';
import { formatChord } from '../core/key';
import { WARM_HANDOFF_MS, presence } from '../core/motion';

export const TOOLTIP_COLD_DELAY_MS = 400;
const BRIDGE_MS = 120;
let [seq, activeTip, lastClosedAt]: [number, ImpTooltip | null, number] = [0, null, -1e9];
const clk = (): number => (typeof performance !== 'undefined' ? performance.now() : Date.now());
const uid = (el: HTMLElement, p: string): string => el.id || (el.id = `imp-${p}-${++seq}`);
const topOn = (el: HTMLElement): void => { try { if (el.showPopover && !el.matches(':popover-open')) el.showPopover(); } catch { /* noop */ } };
const topOff = (el: HTMLElement): void => { try { if (el.hidePopover && el.matches(':popover-open')) el.hidePopover(); } catch { /* noop */ } };
const isEsc = (e: KeyboardEvent): boolean => e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
const mkSig = () => { let v = false; const s = new Set<(b: boolean) => void>(); return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } }; };
const upgrade = (el: object, ks: readonly string[]): void => { const r = el as Record<string, unknown>; for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; } };
export function resetTooltipHandoff(): void { activeTip = null; lastClosedAt = -1e9; }

export class ImpTooltip extends HTMLElement {
  static readonly observedAttributes = ['text', 'chord', 'placement', 'anchor', 'open', 'disabled', 'arrow'] as const;
  private _ac: AbortController | null = null; private _trigAc: AbortController | null = null;
  private _openAc: AbortController | null = null; private _floatAc: AbortController | null = null;
  private _anchorEl: HTMLElement | null = null; private _linked: HTMLElement | null = null;
  private _openT: ReturnType<typeof setTimeout> | undefined; private _closeT: ReturnType<typeof setTimeout> | undefined;
  private _hovA = false; private _hovS = false; private _focA = false; private _sync = false;
  private readonly _sig = mkSig();

  get text(): string { return this.getAttribute('text') ?? ''; }
  set text(v: string) { this.setAttribute('text', v); }
  get chord(): string { return this.getAttribute('chord') ?? ''; }
  set chord(v: string) { if (v) this.setAttribute('chord', v); else this.removeAttribute('chord'); }
  get placement(): Placement { return (this.getAttribute('placement') as Placement | null) ?? 'top'; }
  set placement(v: Placement) { this.setAttribute('placement', v); }
  get anchor(): HTMLElement | string | null { return this._anchorEl ?? this.getAttribute('anchor'); }
  set anchor(v: HTMLElement | string | null) {
    this._anchorEl = v instanceof HTMLElement ? v : null;
    if (typeof v === 'string') this.setAttribute('anchor', v); else if (v === null) this.removeAttribute('anchor');
    if (this._ac) { this._bind(); if (this.open) this._place(); }
  }
  get open(): boolean { return this.hasAttribute('open'); }
  set open(v: boolean) { this._setOpen(Boolean(v), false); }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', Boolean(v)); }
  get arrow(): boolean { return this.getAttribute('arrow') !== 'false'; }
  set arrow(v: boolean) { this.setAttribute('arrow', v ? 'true' : 'false'); }

  connectedCallback(): void {
    upgrade(this, ['anchor', 'text', 'chord', 'placement', 'disabled', 'arrow', 'open']);
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this.setAttribute('popover', 'manual'); this.setAttribute('role', 'tooltip'); uid(this, 'tip');
    this._render(); this._sig.set(false);
    presence(this, this._sig, { keepAlive: true, onExited: () => { if (!this.open) { this._floatAc?.abort(); this._floatAc = null; topOff(this); } }, signal: ac.signal });
    this._bind();
    if (this.open) { if (!this.disabled && this.text.trim()) this._activate(false); else { this._sync = true; this.removeAttribute('open'); this._sync = false; } }
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    clearTimeout(this._openT); clearTimeout(this._closeT);
    if (activeTip === this) activeTip = null;
    this._unlink();
    this._openAc?.abort(); this._floatAc?.abort(); this._trigAc?.abort(); this._ac?.abort();
    this._openAc = this._floatAc = this._trigAc = this._ac = null; topOff(this);
  }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._sync) return;
    if (n === 'text' || n === 'chord' || n === 'arrow') { this._render(); if (this.open) { if (this.text.trim()) this._place(); else this.hide(); } }
    else if (n === 'anchor') { this._bind(); if (this.open) this._place(); }
    else if (n === 'placement' && this.open) this._place();
    else if (n === 'disabled') { if (this.disabled) this.hide(); else this._bind(); }
    else if (n === 'open') {
      if (!this.open) this._deactivate();
      else if (!this.disabled && this.text.trim()) this._activate(false);
      else { this._sync = true; this.removeAttribute('open'); this._sync = false; }
    }
  }

  private _isWarm(): boolean { return (activeTip !== null && activeTip !== this) || clk() - lastClosedAt <= WARM_HANDOFF_MS; }
  show(opts?: { readonly instant?: boolean }): void {
    clearTimeout(this._openT); clearTimeout(this._closeT);
    if (!this.disabled && this.text.trim()) this._setOpen(true, true, Boolean(opts?.instant) || this._isWarm());
  }
  hide(): void { clearTimeout(this._openT); clearTimeout(this._closeT); this._setOpen(false, true); }

  private _resolveAnchor(): HTMLElement | null {
    if (this._anchorEl?.isConnected) return this._anchorEl;
    const id = this.getAttribute('anchor')?.trim().replace(/^#/, '');
    return id ? this.ownerDocument.getElementById(id) : null;
  }
  private _render(): void {
    const [doc, out] = [this.ownerDocument, [] as Node[]];
    if (this.arrow) { const ar = doc.createElement('span'); ar.className = 'imp-tooltip-arrow'; ar.setAttribute('data-imp-arrow', ''); ar.setAttribute('aria-hidden', 'true'); out.push(ar); }
    const lb = doc.createElement('span'); lb.className = 'imp-tooltip-text'; lb.textContent = this.text; out.push(lb);
    if (this.chord.trim()) { const k = doc.createElement('kbd'); k.className = 'imp-tooltip-kbd'; k.textContent = formatChord(this.chord.trim()); out.push(k); }
    this.replaceChildren(...out);
  }
  private _unlink(): void {
    const a = this._linked; this._linked = null; if (!a || !this.id) return;
    const rest = (a.getAttribute('aria-describedby') ?? '').split(/\s+/).filter((t) => t && t !== this.id);
    if (rest.length) a.setAttribute('aria-describedby', rest.join(' ')); else a.removeAttribute('aria-describedby');
  }
  private _bind(): void {
    this._trigAc?.abort(); this._trigAc = null; this._unlink();
    this._hovA = this._hovS = this._focA = false;
    const anc = this._resolveAnchor(); if (!anc) return;
    this._linked = anc;
    const ids = new Set((anc.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean));
    ids.add(this.id); anc.setAttribute('aria-describedby', [...ids].join(' '));
    const sig = (this._trigAc = new AbortController()).signal;
    const sched = (): void => {
      clearTimeout(this._openT); clearTimeout(this._closeT);
      this._closeT = setTimeout(() => { if (!isElementInert(this) && !this._hovA && !this._hovS && !this._focA) this.hide(); }, BRIDGE_MS);
    };
    anc.addEventListener('pointerenter', (e) => {
      if (e.pointerType === 'touch' || this.disabled || !this.text.trim()) return;
      this._hovA = true; clearTimeout(this._openT); clearTimeout(this._closeT);
      if (this._isWarm()) this._setOpen(true, true, true);
      else this._openT = setTimeout(() => { if (this._hovA) this._setOpen(true, true, false); }, TOOLTIP_COLD_DELAY_MS);
    }, { signal: sig });
    anc.addEventListener('pointerleave', (e) => { if (e.pointerType !== 'touch') { this._hovA = false; sched(); } }, { signal: sig });
    anc.addEventListener('pointerdown', () => { clearTimeout(this._openT); if (this.open) this.hide(); }, { signal: sig });
    anc.addEventListener('focusin', (e) => {
      const t = e.target instanceof Element ? e.target : anc;
      if (this.disabled || !this.text.trim() || !t.matches(':focus-visible')) return;
      this._focA = true; clearTimeout(this._openT); clearTimeout(this._closeT); this._setOpen(true, true, this._isWarm());
    }, { signal: sig });
    anc.addEventListener('focusout', (e) => { if (isElementInert(this) || (e.relatedTarget instanceof Element && e.relatedTarget.closest('[data-imp-preserve-overlays]'))) return; this._focA = false; if (!this._hovA && !this._hovS) this.hide(); }, { signal: sig });
    this.addEventListener('pointerenter', () => { this._hovS = true; clearTimeout(this._closeT); }, { signal: sig });
    this.addEventListener('pointerleave', (e) => { if (e.pointerType !== 'touch') { this._hovS = false; sched(); } }, { signal: sig });
  }
  private _place(): void {
    this._floatAc?.abort(); this._floatAc = null;
    const anc = this._resolveAnchor();
    setAnchorOwner(this, anc);
    if (!anc) return;
    const arrow = this.querySelector<HTMLElement>(':scope > [data-imp-arrow]') ?? undefined;
    attachFloating(anc, this, { placement: this.placement, offset: arrow ? 8 : 6, flip: true, shift: true, ...(arrow ? { arrow } : {}), signal: (this._floatAc = new AbortController()).signal });
  }
  private _setOpen(next: boolean, emit: boolean, warm = false): void {
    if ((next && (this.disabled || !this.text.trim())) || next === this.open) return;
    this._sync = true; this.toggleAttribute('open', next); this._sync = false;
    if (this._ac) { if (next) this._activate(warm); else this._deactivate(); }
    if (emit) this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: next }, bubbles: true, composed: true }));
  }
  private _activate(warm: boolean): void {
    if (activeTip && activeTip !== this) activeTip.hide();
    activeTip = this; this.toggleAttribute('data-warm', warm);
    this._openAc?.abort(); const sc = (this._openAc = new AbortController());
    this.hidden = false; topOn(this); this._place(); this._sig.set(true);
    registerEscapePreemptor(() => (this.open && !isElementInert(this) ? (this.hide(), true) : false), sc.signal);
    this.ownerDocument.addEventListener('keydown', (e) => { if (this.open && !isElementInert(this) && isEsc(e)) { e.preventDefault(); e.stopImmediatePropagation(); this.hide(); } }, { capture: true, signal: sc.signal });
  }
  private _deactivate(): void {
    if (activeTip === this) { activeTip = null; lastClosedAt = clk(); }
    this.removeAttribute('data-warm'); this._openAc?.abort(); this._openAc = null; this._sig.set(false);
  }
}
if (typeof customElements !== 'undefined' && !customElements.get('imp-tooltip')) customElements.define('imp-tooltip', ImpTooltip);
