// Flagship Exemplar #2: <imp-input> — IME-safe, zero-shift Light-DOM input w/ clear & password reveal (ui/SPEC.md §§2.5, 7.1, 7.3 #6).

import type { DrivableSpec, JsonObject } from '../core/drivable';
import { announce } from '../core/focus';
import { ImpElement, type PropSpec, controlLabel, defineComponent, svgEl } from './element';

export const IMP_INPUT_TAG = 'imp-input' as const;
export type InputType = 'text' | 'search' | 'email' | 'url' | 'password' | 'tel' | 'number';
export type InputSize = 'sm' | 'md' | 'lg';
export interface InputValueDetail { readonly value: string; }
interface FormLike extends Element { requestSubmit?: (submitter?: HTMLElement) => unknown; }
const FORWARDED_ATTRS = ['min', 'max', 'step', 'minlength', 'maxlength', 'pattern', 'autocomplete', 'inputmode', 'spellcheck', 'enterkeyhint'] as const;
const isComposingEvent = (ev: KeyboardEvent, active: boolean): boolean =>
  active || ev.isComposing || ev.keyCode === 229 || ev.key === 'Process' || ev.key === 'Dead';

export class ImpInput extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    type: { kind: 'string', default: 'text', values: ['text', 'search', 'email', 'url', 'password', 'tel', 'number'] },
    value: { kind: 'string', default: '', reflect: false }, placeholder: { kind: 'string', default: '' }, name: { kind: 'string', default: '' },
    size: { kind: 'string', default: 'md', values: ['sm', 'md', 'lg'] },
    clearable: { kind: 'boolean' }, invalid: { kind: 'boolean' }, disabled: { kind: 'boolean' },
    readonly: { kind: 'boolean' }, required: { kind: 'boolean' }, loading: { kind: 'boolean' },
  });
  static readonly observedAttributes: readonly string[] = [...FORWARDED_ATTRS, 'aria-label', 'aria-labelledby'];

  declare type: InputType; declare value: string; declare placeholder: string; declare name: string; declare size: InputSize;
  declare clearable: boolean; declare invalid: boolean; declare disabled: boolean; declare readonly: boolean;
  declare required: boolean; declare loading: boolean;

  #input: HTMLInputElement | null = null; #clearBtn: HTMLButtonElement | null = null; #revealBtn: HTMLButtonElement | null = null;
  #defaultValue = ''; #hasDefault = false; #composing = false; #revealed = false; #scrubbing = false; #focusRaf = 0;

  get inputElement(): HTMLInputElement | null { return this.#input; }
  get revealed(): boolean { return this.#revealed; }
  get composing(): boolean { return this.#composing; }
  get defaultValue(): string { return this.#defaultValue; }
  set defaultValue(v: string) { this.#defaultValue = String(v ?? ''); this.#hasDefault = true; }

  #scrubValueAttr(): void {
    if ((this.type !== 'password' && this.getAttribute('type') !== 'password') || !this.hasAttribute('value')) return;
    this.#scrubbing = true; try { this.removeAttribute('value'); } finally { this.#scrubbing = false; }
  }
  override attributeChangedCallback(attr: string, oldVal: string | null, newVal: string | null): void {
    if (attr === 'value' && this.#scrubbing) return;
    super.attributeChangedCallback(attr, oldVal, newVal);
    if ((attr === 'value' && newVal !== null) || attr === 'type') this.#scrubValueAttr();
    if (this.#input && ((FORWARDED_ATTRS as readonly string[]).includes(attr) || attr === 'aria-label' || attr === 'aria-labelledby')) {
      const v = this.getAttribute(attr); if (v !== null) this.#input.setAttribute(attr, v); else this.#input.removeAttribute(attr);
    }
  }

  #buildDom(): void {
    const doc = this.ownerDocument;
    this.#input ??= this.querySelector(':scope > [data-part="control"]') as HTMLInputElement | null;
    this.#clearBtn ??= this.querySelector(':scope > [data-part="clear"]') as HTMLButtonElement | null;
    this.#revealBtn ??= this.querySelector(':scope > [data-part="reveal"]') as HTMLButtonElement | null;
    if (!this.#input) { this.#input = doc.createElement('input'); this.#input.setAttribute('data-part', 'control'); }
    if (!this.#clearBtn) {
      const btn = doc.createElement('button'), ico = svgEl(doc, 'svg', { viewBox: '0 0 16 16' });
      btn.type = 'button'; btn.setAttribute('data-part', 'clear'); btn.setAttribute('aria-label', 'Clear input');
      ico.append(svgEl(doc, 'line', { x1: '4.5', y1: '4.5', x2: '11.5', y2: '11.5', 'stroke-linecap': 'round' }),
        svgEl(doc, 'line', { x1: '11.5', y1: '4.5', x2: '4.5', y2: '11.5', 'stroke-linecap': 'round' }));
      btn.appendChild(ico); this.#clearBtn = btn;
    }
    if (!this.#revealBtn) {
      const btn = doc.createElement('button');
      btn.type = 'button'; btn.setAttribute('data-part', 'reveal');
      const eyeD = 'M1.8 8s2.3-4.2 6.2-4.2S14.2 8 14.2 8s-2.3 4.2-6.2 4.2S1.8 8 1.8 8Z';
      const open = svgEl(doc, 'svg', { viewBox: '0 0 16 16', 'data-icon': 'open' });
      open.append(svgEl(doc, 'path', { d: eyeD, 'stroke-linejoin': 'round' }), svgEl(doc, 'circle', { cx: '8', cy: '8', r: '1.8' }));
      const off = svgEl(doc, 'svg', { viewBox: '0 0 16 16', 'data-icon': 'off' });
      off.append(svgEl(doc, 'path', { d: eyeD, 'stroke-linejoin': 'round' }), svgEl(doc, 'line', { x1: '3', y1: '13', x2: '13', y2: '3', 'stroke-linecap': 'round' }));
      btn.append(open, off); this.#revealBtn = btn;
    }
    for (const part of [this.#input, this.#clearBtn, this.#revealBtn]) if (part.parentElement !== this) this.appendChild(part);
    for (const attr of [...FORWARDED_ATTRS, 'aria-label', 'aria-labelledby']) {
      const v = this.getAttribute(attr);
      if (v !== null) this.#input.setAttribute(attr, v); else this.#input.removeAttribute(attr);
    }
  }

  #syncReveal(): void {
    const btn = this.#revealBtn, inp = this.#input;
    if (!btn || !inp) return;
    const isPw = this.type === 'password';
    if (!isPw) this.#revealed = false;
    const eff: InputType = isPw && this.#revealed ? 'text' : this.type;
    if (inp.type !== eff) inp.type = eff;
    btn.hidden = !isPw; btn.disabled = this.disabled;
    btn.setAttribute('aria-pressed', this.#revealed ? 'true' : 'false');
    btn.setAttribute('aria-label', this.#revealed ? 'Hide password' : 'Show password');
  }

  protected override setup(signal: AbortSignal): void {
    if (!this.#hasDefault) { this.#defaultValue = this.value; this.#hasDefault = true; }
    this.#buildDom();
    const inp = this.#input!, clearBtn = this.#clearBtn!, revealBtn = this.#revealBtn!;

    this.effect(() => {
      const t = this.type, v = this.value, clr = this.clearable, inv = this.invalid, dis = this.disabled, ro = this.readonly, busy = this.loading;
      void this.size;
      this.#scrubValueAttr();
      this.#syncReveal();
      if (!this.#composing && inp.value !== v) inp.value = v;
      inp.placeholder = this.placeholder; inp.name = this.name;
      inp.disabled = dis; inp.readOnly = ro; inp.required = this.required;
      if (inv) inp.setAttribute('aria-invalid', 'true');
      else if (!this.closest('imp-field[data-invalid]')) inp.removeAttribute('aria-invalid');
      if (busy) { this.setAttribute('aria-busy', 'true'); inp.setAttribute('aria-busy', 'true'); }
      else { this.removeAttribute('aria-busy'); inp.removeAttribute('aria-busy'); }
      const showClear = (clr || t === 'search') && v.length > 0 && !dis && !ro;
      clearBtn.hidden = !showClear; clearBtn.disabled = !showClear;
      this.toggleAttribute('data-empty', v.length === 0);
    });

    inp.addEventListener('compositionstart', () => { this.#composing = true; }, { signal });
    inp.addEventListener('compositionupdate', () => { this.#composing = true; }, { signal });
    inp.addEventListener('compositionend', () => {
      this.#composing = false; this.value = inp.value; this.emit<InputValueDetail>('imp-input', { value: this.value });
    }, { signal });
    inp.addEventListener('input', (ev) => {
      if (this.#composing || (ev as InputEvent).isComposing) return;
      this.value = inp.value; this.emit<InputValueDetail>('imp-input', { value: this.value });
    }, { signal });
    inp.addEventListener('change', () => {
      if (this.#composing) return;
      this.value = inp.value; this.emit<InputValueDetail>('imp-change', { value: this.value });
    }, { signal });
    inp.addEventListener('keydown', (ev) => {
      if (isComposingEvent(ev, this.#composing)) {
        if (ev.key === 'Enter' || ev.key === 'Escape') ev.stopPropagation();
        return;
      }
      if (ev.key === 'Escape' && !ev.defaultPrevented && (this.clearable || this.type === 'search') && !this.disabled && !this.readonly && this.value.length > 0) {
        if (ev.metaKey || ev.ctrlKey || ev.altKey || ev.shiftKey) { if (this.type === 'search') ev.preventDefault(); return; }
        ev.preventDefault(); ev.stopPropagation(); this.clear(); return;
      }
      if (ev.key === 'Enter' && !this.disabled && !ev.defaultPrevented) {
        const form = this.closest('imp-form, form') as FormLike | null;
        if (form) { ev.preventDefault(); if (form.tagName === 'IMP-FORM') form.requestSubmit?.(); else (form as HTMLFormElement).requestSubmit(); }
      }
    }, { signal });

    clearBtn.addEventListener('pointerdown', (ev) => ev.preventDefault(), { signal });
    clearBtn.addEventListener('click', (ev) => { ev.preventDefault(); ev.stopPropagation(); this.clear(); inp.focus(); }, { signal });
    revealBtn.addEventListener('pointerdown', (ev) => ev.preventDefault(), { signal });
    revealBtn.addEventListener('click', (ev) => { ev.preventDefault(); ev.stopPropagation(); this.toggleReveal(); }, { signal });
    this.addEventListener('pointerdown', (ev) => {
      const t = ev.target, hit = t instanceof Element ? t.closest('a[href], button, imp-button, [tabindex]') : null;
      if (this.disabled || t === inp || (hit && hit !== this && this.contains(hit))) return;
      if (this.#focusRaf) cancelAnimationFrame(this.#focusRaf);
      this.#focusRaf = requestAnimationFrame(() => {
        this.#focusRaf = 0;
        if (!signal.aborted && this.isConnected && !this.disabled && this.ownerDocument.activeElement !== inp) inp.focus();
      });
    }, { signal });

    const nativeForm = this.closest('form');
    if (nativeForm && !this.closest('imp-form')) {
      nativeForm.addEventListener('reset', () => queueMicrotask(() => {
        if (signal.aborted) return;
        this.#composing = false; this.#revealed = false; this.value = this.#defaultValue;
        if (this.#input) this.#input.value = this.#defaultValue;
        this.#syncReveal();
      }), { signal });
    }
  }

  protected override teardown(): void {
    if (this.#focusRaf) { cancelAnimationFrame(this.#focusRaf); this.#focusRaf = 0; }
    this.#composing = false; if (this.#revealed) { this.#revealed = false; this.#syncReveal(); }
  }
  clear(): boolean {
    if (this.disabled || this.readonly || !this.value) return false;
    this.#commit(''); announce('Cleared', 'polite', this.ownerDocument); return true;
  }
  toggleReveal(force?: boolean): boolean {
    if (this.type !== 'password' || this.disabled) return false;
    const inp = this.#input, hadFocus = Boolean(inp && this.ownerDocument.activeElement === inp);
    const start = inp?.selectionStart ?? null, end = inp?.selectionEnd ?? null, dir = inp?.selectionDirection ?? 'none';
    this.#revealed = force !== undefined ? Boolean(force) : !this.#revealed;
    this.#syncReveal();
    if (inp) {
      if (hadFocus && this.ownerDocument.activeElement !== inp) inp.focus({ preventScroll: true });
      if (start !== null && end !== null) { try { inp.setSelectionRange(start, end, dir); } catch { /* non-selectable */ } }
    }
    this.bumpEpoch(); return this.#revealed;
  }
  #commit(next: string): void {
    this.value = next; if (this.#input) this.#input.value = next;
    this.emit<InputValueDetail>('imp-input', { value: next }); this.emit<InputValueDetail>('imp-change', { value: next });
  }
  override focus(options?: FocusOptions): void { if (this.#input) this.#input.focus(options); else super.focus(options); }
  override blur(): void { if (this.#input) this.#input.blur(); else super.blur(); }
  select(): void { this.#input?.select(); }

  protected override drivable(): DrivableSpec<JsonObject> {
    const mask = (v: string): string => (this.type === 'password' ? '[redacted]' : v);
    return {
      kind: 'input', key: () => this.dataset['key'] ?? (this.id || this.name),
      label: () => controlLabel(this, this.#input, this.name || this.placeholder || 'input'),
      state: (): JsonObject => (this.type === 'password'
        ? { type: 'password', name: this.name, redacted: true, filled: this.value.length > 0, invalid: this.invalid, disabled: this.disabled, readonly: this.readonly }
        : { type: this.type, value: this.value, placeholder: this.placeholder, name: this.name, clearable: this.clearable, invalid: this.invalid, disabled: this.disabled, readonly: this.readonly }),
      commands: [
        { id: 'input.set', title: 'Set input value', description: 'Replace input value with undo.', door: 'two-way', capabilities: ['ui.select'],
          argsSchema: { type: 'object', properties: { value: { type: 'string' } }, required: ['value'], additionalProperties: false },
          run: (args) => {
            if (this.disabled || this.readonly) return mask(this.value);
            const prev = this.value, next = String(args['value'] ?? '');
            this.#commit(next);
            return { value: mask(next), undo: () => this.#commit(prev), redo: () => this.#commit(next) };
          } },
        { id: 'input.clear', title: 'Clear input', description: 'Clear input value with undo.', door: 'two-way', capabilities: ['ui.select'],
          run: () => {
            if (this.disabled || this.readonly || !this.value) return mask(this.value);
            const prev = this.value; this.clear();
            return { value: mask(''), undo: () => this.#commit(prev), redo: () => this.#commit('') };
          } },
        { id: 'input.focus', title: 'Focus input', description: 'Focus this input.', door: 'two-way', capabilities: ['ui.navigate'],
          run: () => { if (this.disabled) return false; this.focus(); return true; } },
      ],
    };
  }
}

export const defineInput = (): typeof ImpInput => defineComponent(IMP_INPUT_TAG, ImpInput);
defineInput();
