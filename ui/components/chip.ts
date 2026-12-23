// <imp-chip> — Interactive filter/tag pill with attachPress, aria-pressed, removable action & focus handoff (ui/SPEC.md §7.3 #32).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { announce, isElementVisible } from '../core/focus';
import { type InputModality, attachPress } from '../core/press';
import { renderIconSvg } from './icon';

export type ChipTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';
export type ChipSize = 'sm' | 'md' | 'lg';
const TONES = new Set<string>(['neutral', 'accent', 'ok', 'warn', 'danger', 'info']);
const SIZES = new Set<string>(['sm', 'md', 'lg']);
const FOCUSABLE = 'button:not([disabled]),a[href],input:not([disabled]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])';

function findNextFocus(chip: ImpChip): HTMLElement | null {
  const parent = chip.parentElement; if (!parent) return null;
  const kids = Array.from(parent.children), idx = kids.indexOf(chip);
  for (const sib of [...kids.slice(idx + 1), ...kids.slice(0, Math.max(0, idx)).reverse()]) {
    if (sib instanceof ImpChip && !sib.disabled && !sib.hidden && sib.buttonElement && isElementVisible(sib.buttonElement)) return sib.buttonElement;
    const cand = sib instanceof HTMLElement && sib.matches(FOCUSABLE) ? sib : sib.querySelector<HTMLElement>(FOCUSABLE);
    if (cand && isElementVisible(cand)) return cand;
  }
  return parent.tabIndex >= 0 ? parent : null;
}

export class ImpChip extends HTMLElement {
  static readonly observedAttributes = ['selected', 'removable', 'disabled', 'loading', 'invalid', 'value', 'tone', 'size', 'aria-label'] as const;
  private _ac: AbortController | null = null; private _mo: MutationObserver | null = null;
  private _drv: DrivableHandle | null = null; private _btn: HTMLButtonElement | null = null; private _rm: HTMLButtonElement | null = null;

  get selected(): boolean { return this.hasAttribute('selected'); }
  set selected(v: boolean) { this.toggleAttribute('selected', Boolean(v)); }
  get removable(): boolean { return this.hasAttribute('removable'); }
  set removable(v: boolean) { this.toggleAttribute('removable', Boolean(v)); }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', Boolean(v)); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }
  get invalid(): boolean { return this.hasAttribute('invalid'); }
  set invalid(v: boolean) { this.toggleAttribute('invalid', Boolean(v)); }
  get value(): string { return this.getAttribute('value') ?? ''; }
  set value(v: string) { if (v) this.setAttribute('value', v); else this.removeAttribute('value'); }
  get tone(): ChipTone { const v = this.getAttribute('tone'); return v && TONES.has(v) ? (v as ChipTone) : 'neutral'; }
  set tone(v: ChipTone) { this.setAttribute('tone', TONES.has(v) ? v : 'neutral'); }
  get size(): ChipSize { const v = this.getAttribute('size'); return v && SIZES.has(v) ? (v as ChipSize) : 'md'; }
  set size(v: ChipSize) { this.setAttribute('size', SIZES.has(v) ? v : 'md'); }
  get buttonElement(): HTMLButtonElement | null { return this._btn; }
  get removeButtonElement(): HTMLButtonElement | null { return this._rm; }

  connectedCallback(): void {
    for (const k of ['selected', 'removable', 'disabled', 'loading', 'invalid', 'value', 'tone', 'size'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const r = this as unknown as Record<string, unknown>, v = r[k]; delete r[k]; r[k] = v; }
    }
    this._ac?.abort(); const ac = (this._ac = new AbortController()), doc = this.ownerDocument;
    if (!this._btn) {
      const kids = Array.from(this.childNodes);
      this._btn = Object.assign(doc.createElement('button'), { type: 'button' as const, className: 'imp-chip-btn' });
      this._btn.dataset['part'] = 'button'; this._btn.append(...kids);
      this._rm = Object.assign(doc.createElement('button'), { type: 'button' as const, className: 'imp-chip-remove' });
      this._rm.dataset['part'] = 'remove'; this._rm.appendChild(renderIconSvg(doc, 'x', 'sm'));
      this.append(this._btn, this._rm);
    }
    this._mo?.disconnect();
    if (typeof MutationObserver === 'function') {
      this._mo = new MutationObserver(() => { for (const c of Array.from(this.childNodes)) if (c !== this._btn && c !== this._rm) this._btn!.appendChild(c); this._sync(); });
      this._mo.observe(this, { childList: true });
    }
    const blocked = (): boolean => this.disabled || this.loading;
    attachPress(this._btn, { signal: ac.signal, disabled: blocked, onPress: (ev) => this._toggle(undefined, ev.modality) });
    attachPress(this._rm!, { signal: ac.signal, disabled: () => blocked() || !this.removable, onPress: () => this.requestRemove() });
    this.addEventListener('keydown', (e) => {
      if ((e.key === 'Backspace' || e.key === 'Delete') && this.removable && !blocked() && !e.ctrlKey && !e.metaKey && !e.altKey) { e.preventDefault(); this.requestRemove(); }
    }, { signal: ac.signal });
    this._drv = attachDrivable(this, {
      kind: 'chip', label: () => this._label() || 'Chip',
      state: () => ({ selected: this.selected, removable: this.removable, disabled: this.disabled, loading: this.loading, value: this.value, tone: this.tone }),
      commands: [
        { id: 'chip.toggle', title: 'Toggle chip', description: 'Toggles chip selection state', door: 'two-way', capabilities: ['ui.select'],
          run: () => { if (blocked()) return false; const prev = this.selected; this.toggle(); return { value: this.selected, undo: () => { this.selected = prev; } }; } },
        { id: 'chip.remove', title: 'Remove chip', description: 'Requests removal of a removable chip', door: 'two-way', capabilities: ['ui.select'],
          run: () => { if (blocked() || !this.removable) return false; this.requestRemove(); return true; } },
      ],
    }, { signal: ac.signal });
    this._sync();
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._mo?.disconnect(); this._mo = null; this._ac?.abort(); this._ac = null; this._drv = null; }
  attributeChangedCallback(_n: string, o: string | null, v: string | null): void { if (o !== v && this._ac) { this._sync(); this._drv?.bumpEpoch(); } }

  toggle(force?: boolean): boolean { return this._toggle(force); }
  private _toggle(force?: boolean, modality?: InputModality): boolean {
    if (this.disabled || this.loading) return this.selected;
    const next = force ?? !this.selected;
    if (next !== this.selected) {
      this.selected = next;
      const detail = { selected: next, value: this.value, ...(modality ? { modality } : {}) };
      this.dispatchEvent(new CustomEvent('imp-change', { detail, bubbles: true, composed: true }));
    }
    return next;
  }
  requestRemove(): void {
    if (!this.removable || this.disabled || this.loading) return;
    const doc = this.ownerDocument, label = this._label(), val = this.value, hadFocus = this.contains(doc.activeElement);
    const fallback = hadFocus ? findNextFocus(this) : null;
    const ev = new CustomEvent('imp-remove', { detail: { value: val, label }, bubbles: true, composed: true, cancelable: true });
    if (!this.dispatchEvent(ev)) return;
    this.dispatchEvent(new CustomEvent('imp-action', { detail: val ? { id: 'remove', itemKey: val } : { id: 'remove' }, bubbles: true, composed: true }));
    this.dispatchEvent(new CustomEvent('imp-close', { detail: { value: val }, bubbles: true, composed: true }));
    announce(`Removed ${label || 'item'}`, 'polite', doc);
    if (hadFocus) (fallback ?? (this.isConnected && !this.hidden ? this._btn : null))?.focus({ preventScroll: true });
  }

  private _label(): string { return (this._btn?.textContent ?? '').trim() || this.value; }
  private _sync(): void {
    const [btn, rm] = [this._btn, this._rm]; if (!btn || !rm) return;
    const label = this._label(), al = this.getAttribute('aria-label');
    this.dataset['tone'] = this.tone; this.toggleAttribute('data-empty', label === '');
    btn.setAttribute('aria-pressed', this.selected ? 'true' : 'false'); btn.disabled = this.disabled;
    if (this.loading) { btn.setAttribute('aria-busy', 'true'); btn.setAttribute('aria-disabled', 'true'); }
    else { btn.removeAttribute('aria-busy'); btn.removeAttribute('aria-disabled'); }
    if (this.invalid) btn.setAttribute('aria-invalid', 'true'); else btn.removeAttribute('aria-invalid');
    if (al) btn.setAttribute('aria-label', al); else btn.removeAttribute('aria-label');
    rm.hidden = !this.removable; rm.disabled = this.disabled || this.loading;
    rm.setAttribute('aria-label', `Remove ${label || 'item'}`);
  }
}

export function defineChip(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-chip')) customElements.define('imp-chip', ImpChip);
}
defineChip();
