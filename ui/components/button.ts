// Flagship Exemplar #1: <imp-button> — zero-shift Light-DOM button, icon-button & 1.5s copy-button (ui/SPEC.md §§2.5, 7.1, 7.3 #1).

import type { DrivableSpec, JsonObject } from '../core/drivable';
import { announce } from '../core/focus';
import { copyText } from '../core/format';
import { LOADING_DELAY_MS, isReducedMotion } from '../core/motion';
import { type InputModality, attachPress } from '../core/press';
import { ImpElement, type PropSpec, defineComponent, svgEl } from './element';

export const IMP_BUTTON_TAG = 'imp-button' as const;
export const COPY_FEEDBACK_MS = 1500;
export type ButtonVariant = 'primary' | 'secondary' | 'outline' | 'ghost' | 'danger';
export type ButtonSize = 'sm' | 'md' | 'lg';
export type ButtonTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger' | 'info';
export type ButtonType = 'button' | 'submit' | 'reset';
export interface ButtonActionDetail { readonly id: string; readonly modality?: InputModality; readonly copied?: boolean; }

interface FormLike extends Element { requestSubmit?: (submitter?: HTMLElement) => unknown; reset?: () => void; }

export class ImpButton extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    variant: { kind: 'string', default: 'secondary', values: ['primary', 'secondary', 'outline', 'ghost', 'danger'] },
    size: { kind: 'string', default: 'md', values: ['sm', 'md', 'lg'] },
    tone: { kind: 'string', default: 'neutral', values: ['neutral', 'accent', 'ok', 'warn', 'danger', 'info'] },
    type: { kind: 'string', default: 'button', values: ['button', 'submit', 'reset'] },
    loading: { kind: 'boolean' },
    disabled: { kind: 'boolean' },
    iconOnly: { kind: 'boolean' },
    copy: { kind: 'string', default: '', reflect: false },
  });

  declare variant: ButtonVariant; declare size: ButtonSize; declare tone: ButtonTone; declare type: ButtonType;
  declare loading: boolean; declare disabled: boolean; declare iconOnly: boolean; declare copy: string;

  #overlay: HTMLSpanElement | null = null;
  #copyTimer: ReturnType<typeof setTimeout> | null = null;
  #loadTimer: ReturnType<typeof setTimeout> | null = null;
  #copying = false; #copied = false;
  #clearLoad(): void { if (this.#loadTimer !== null) { clearTimeout(this.#loadTimer); this.#loadTimer = null; } this.removeAttribute('data-loading-shown'); }

  get copied(): boolean { return this.#copied; }
  get accessibleName(): string {
    const direct = this.getAttribute('aria-label')?.trim();
    if (direct) return direct;
    const by = this.getAttribute('aria-labelledby')?.trim();
    if (by) {
      const joined = by.split(/\s+/).map((id) => this.ownerDocument.getElementById(id)?.textContent?.trim() ?? '').filter(Boolean).join(' ');
      if (joined) return joined;
    }
    return (this.textContent ?? '').replace(/\s+/g, ' ').trim() || this.getAttribute('title')?.trim() || '';
  }

  #ensureOverlay(): void {
    const existing = this.#overlay ?? (this.querySelector(':scope > [data-part="overlay"]') as HTMLSpanElement | null);
    if (existing) { this.#overlay = existing; if (existing.parentElement !== this) this.appendChild(existing); return; }
    const doc = this.ownerDocument, ov = doc.createElement('span');
    ov.setAttribute('data-part', 'overlay'); ov.setAttribute('aria-hidden', 'true');
    const spin = svgEl(doc, 'svg', { viewBox: '0 0 16 16', 'data-part': 'spinner' });
    spin.appendChild(svgEl(doc, 'circle', { cx: '8', cy: '8', r: '5.5', 'stroke-linecap': 'round', 'stroke-dasharray': '22 14' }));
    const chk = svgEl(doc, 'svg', { viewBox: '0 0 16 16', 'data-part': 'check' });
    chk.appendChild(svgEl(doc, 'polyline', { points: '3.2 8.4 6.6 11.8 12.8 4.8', 'stroke-linecap': 'round', 'stroke-linejoin': 'round' }));
    ov.append(spin, chk); this.appendChild(ov); this.#overlay = ov;
  }

  #clearCopy(resetFlag: boolean): void {
    if (this.#copyTimer !== null) { clearTimeout(this.#copyTimer); this.#copyTimer = null; }
    if (resetFlag && this.#copied) { this.#copied = false; this.removeAttribute('data-copied'); this.bumpEpoch(); }
  }

  protected override setup(signal: AbortSignal): void {
    if (!this.hasAttribute('role')) this.setAttribute('role', 'button');
    this.#ensureOverlay();
    this.effect(() => {
      const dis = this.disabled, busy = this.loading, ico = this.iconOnly;
      void this.variant; void this.size; void this.tone; void this.type;
      if (dis || busy) this.removeAttribute('data-pressed');
      if (busy) {
        this.setAttribute('aria-busy', 'true');
        if (!this.hasAttribute('data-loading-shown') && this.#loadTimer === null) {
          this.#loadTimer = isReducedMotion(this) ? (this.setAttribute('data-loading-shown', ''), null)
            : setTimeout(() => { this.#loadTimer = null; if (this.isConnected && this.loading) this.setAttribute('data-loading-shown', ''); }, LOADING_DELAY_MS);
        }
      } else { this.removeAttribute('aria-busy'); this.#clearLoad(); }
      if (dis || busy) this.setAttribute('aria-disabled', 'true'); else this.removeAttribute('aria-disabled');
      this.tabIndex = dis ? -1 : 0;
      const fb = ico && !this.getAttribute('aria-label') && !this.getAttribute('aria-labelledby') ? this.getAttribute('title')?.trim() : '';
      if (fb) this.setAttribute('aria-label', fb);
    });
    const block = (ev: Event): void => { if (this.disabled || this.loading) { ev.preventDefault(); ev.stopImmediatePropagation(); } };
    this.addEventListener('click', block, { capture: true, signal });
    this.addEventListener('keydown', (ev) => { if (ev.key === 'Enter' || ev.key === ' ') block(ev); }, { capture: true, signal });
    attachPress(this, { signal, disabled: () => this.disabled || this.loading, onPress: (ev) => { void this.#activate(ev.modality); } });
  }

  protected override teardown(): void { this.#clearCopy(true); this.#clearLoad(); this.#copying = false; }

  async #activate(modality?: InputModality, allowCopy = true): Promise<boolean> {
    if (this.disabled || this.loading) return false;
    const text = this.copy;
    if (text.length > 0) {
      if (!allowCopy || this.#copying) return false;
      const sig = this.connectSignal;
      this.#copying = true;
      let ok = false;
      try { ok = await copyText(text); } finally { this.#copying = false; }
      if (!this.isConnected || !sig || sig.aborted || this.connectSignal !== sig) return false;
      if (ok) {
        this.#clearCopy(false);
        this.#copied = true; this.setAttribute('data-copied', ''); this.bumpEpoch();
        announce(this.dataset['copyLabel']?.trim() || 'Copied', 'polite', this.ownerDocument);
        this.#copyTimer = setTimeout(() => { this.#copyTimer = null; this.#clearCopy(true); }, COPY_FEEDBACK_MS);
      }
      this.emit<ButtonActionDetail>('imp-action', { id: 'copy', ...(modality ? { modality } : {}), copied: ok });
      return ok;
    }
    this.emit<ButtonActionDetail>('imp-action', { id: this.dataset['action']?.trim() || this.type, ...(modality ? { modality } : {}) });
    const form = (this.type === 'submit' || this.type === 'reset') ? (this.closest('imp-form, form') as FormLike | null) : null;
    if (form) {
      if (this.type === 'submit') { if (form.tagName === 'IMP-FORM') form.requestSubmit?.(this); else (form as HTMLFormElement).requestSubmit(); } else form.reset?.();
    }
    return true;
  }

  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'button', key: () => this.dataset['key'] ?? this.id, label: () => this.accessibleName || 'button',
      state: () => ({
        variant: this.variant, size: this.size, tone: this.tone, type: this.type,
        loading: this.loading, disabled: this.disabled, iconOnly: this.iconOnly, copied: this.#copied,
      }),
      commands: [
        { id: 'button.press', title: 'Press button', description: 'Activate this button (use button.copy for copy buttons).', door: 'two-way', capabilities: ['ui.select'],
          run: async () => (this.disabled || this.loading ? false : this.#activate(undefined, false)) },
        { id: 'button.copy', title: 'Copy text', description: 'Copy the button copy payload.', door: 'two-way', capabilities: ['ui.clipboard'],
          run: async () => (!this.disabled && !this.loading && this.copy.length > 0 ? this.#activate(undefined, true) : false) },
      ],
    };
  }
}

export const defineButton = (): typeof ImpButton => defineComponent(IMP_BUTTON_TAG, ImpButton);
defineButton();
