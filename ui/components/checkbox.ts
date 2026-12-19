// V0 Component #11: <imp-checkbox> — Light-DOM native checkbox w/ indeterminate & custom vector glyph (ui/SPEC.md §§2.5, 7.3 #11).

import type { DrivableSpec, JsonObject } from '../core/drivable';
import { ImpElement, type PropSpec, controlLabel, defineComponent, svgEl, syncControlName } from './element';

export const IMP_CHECKBOX_TAG = 'imp-checkbox' as const;
export interface CheckboxChangeDetail { readonly checked: boolean; readonly indeterminate: boolean; readonly value: string; }

export class ImpCheckbox extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    checked: { kind: 'boolean' }, indeterminate: { kind: 'boolean' },
    value: { kind: 'string', default: 'on' }, name: { kind: 'string', default: '' },
    disabled: { kind: 'boolean' }, invalid: { kind: 'boolean' }, required: { kind: 'boolean' },
  });
  static readonly observedAttributes: readonly string[] = ['aria-label', 'aria-labelledby'];

  declare checked: boolean; declare indeterminate: boolean; declare value: string; declare name: string;
  declare disabled: boolean; declare invalid: boolean; declare required: boolean;

  #input: HTMLInputElement | null = null; #box: HTMLSpanElement | null = null;
  #defaultChecked = false; #hasDefault = false;

  get inputElement(): HTMLInputElement | null { return this.#input; }
  get defaultChecked(): boolean { return this.#defaultChecked; }
  set defaultChecked(v: boolean) { this.#defaultChecked = Boolean(v); this.#hasDefault = true; }

  override attributeChangedCallback(attr: string, oldVal: string | null, newVal: string | null): void {
    super.attributeChangedCallback(attr, oldVal, newVal);
    if (this.#input && (attr === 'aria-label' || attr === 'aria-labelledby')) syncControlName(this, this.#input);
  }

  #buildDom(): void {
    const doc = this.ownerDocument;
    this.#input ??= this.querySelector(':scope > [data-part="control"]') as HTMLInputElement | null;
    this.#box ??= this.querySelector(':scope > [data-part="box"]') as HTMLSpanElement | null;
    if (!this.#input) { this.#input = doc.createElement('input'); this.#input.type = 'checkbox'; this.#input.setAttribute('data-part', 'control'); }
    if (!this.#box) {
      const box = doc.createElement('span'), ico = svgEl(doc, 'svg', { viewBox: '0 0 16 16' });
      box.setAttribute('data-part', 'box'); box.setAttribute('aria-hidden', 'true');
      ico.append(svgEl(doc, 'polyline', { points: '3.4 8.3 6.6 11.5 12.6 4.9', 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'data-glyph': 'check' }),
        svgEl(doc, 'line', { x1: '4', y1: '8', x2: '12', y2: '8', 'stroke-linecap': 'round', 'data-glyph': 'dash' }));
      box.appendChild(ico); this.#box = box;
    }
    if (this.#input.parentElement !== this) this.insertBefore(this.#input, this.firstChild);
    if (this.#box.parentElement !== this) this.insertBefore(this.#box, this.#input.nextSibling);
    syncControlName(this, this.#input);
  }

  protected override setup(signal: AbortSignal): void {
    if (!this.#hasDefault) { this.#defaultChecked = this.checked; this.#hasDefault = true; }
    this.#buildDom();
    const inp = this.#input!;
    this.effect(() => {
      const chk = this.checked, ind = this.indeterminate, inv = this.invalid;
      inp.checked = chk; inp.indeterminate = ind;
      if (ind) this.dataset['lastGlyph'] = 'dash'; else if (chk) delete this.dataset['lastGlyph'];
      inp.setAttribute('aria-checked', ind ? 'mixed' : chk ? 'true' : 'false');
      inp.value = this.value; inp.name = this.name; inp.disabled = this.disabled; inp.required = this.required;
      if (inv) inp.setAttribute('aria-invalid', 'true');
      else if (!this.closest('imp-field[data-invalid]')) inp.removeAttribute('aria-invalid');
    });
    const mo = new MutationObserver(() => syncControlName(this, inp));
    mo.observe(this, { childList: true, characterData: true, subtree: true });
    signal.addEventListener('abort', () => mo.disconnect(), { once: true });
    inp.addEventListener('change', () => {
      if (this.disabled) { inp.checked = this.checked; inp.indeterminate = this.indeterminate; return; }
      this.#commit(this.indeterminate ? true : inp.checked, false);
    }, { signal });
    this.addEventListener('click', (ev) => {
      if (this.disabled || ev.target === inp || (ev.target instanceof Element && ev.target.closest('a[href], button'))) return;
      ev.preventDefault(); this.toggle(); inp.focus();
    }, { signal });
    const nativeForm = this.closest('form');
    if (nativeForm && !this.closest('imp-form')) {
      nativeForm.addEventListener('reset', () => queueMicrotask(() => {
        if (signal.aborted) return;
        const d = this.#defaultChecked; this.indeterminate = false; this.checked = d;
        inp.indeterminate = false; inp.checked = d; inp.setAttribute('aria-checked', d ? 'true' : 'false');
      }), { signal });
    }
  }

  #commit(nextChecked: boolean, nextIndeterminate: boolean): void {
    this.indeterminate = nextIndeterminate; this.checked = nextChecked;
    const detail: CheckboxChangeDetail = { checked: nextChecked, indeterminate: nextIndeterminate, value: this.value };
    this.emit<CheckboxChangeDetail>('imp-input', detail); this.emit<CheckboxChangeDetail>('imp-change', detail);
  }
  toggle(): boolean {
    if (this.disabled) return this.checked;
    const next = this.indeterminate ? true : !this.checked;
    this.#commit(next, false); return next;
  }
  override focus(options?: FocusOptions): void { if (this.#input) this.#input.focus(options); else super.focus(options); }
  override blur(): void { if (this.#input) this.#input.blur(); else super.blur(); }

  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'checkbox', key: () => this.dataset['key'] ?? (this.id || this.name),
      label: () => controlLabel(this, this.#input, this.name || 'checkbox', true),
      state: () => ({ checked: this.checked, indeterminate: this.indeterminate, value: this.value, name: this.name, disabled: this.disabled, invalid: this.invalid }),
      commands: [
        { id: 'checkbox.toggle', title: 'Toggle checkbox', description: 'Toggle checked state with undo.', door: 'two-way', capabilities: ['ui.select'],
          run: () => {
            if (this.disabled) return this.checked;
            const prevC = this.checked, prevI = this.indeterminate, next = this.toggle();
            return { value: next, undo: () => this.#commit(prevC, prevI), redo: () => this.#commit(next, false) };
          } },
        { id: 'checkbox.set', title: 'Set checkbox', description: 'Set checked/indeterminate state with undo.', door: 'two-way', capabilities: ['ui.select'],
          argsSchema: { type: 'object', properties: { checked: { type: 'boolean' }, indeterminate: { type: 'boolean' } }, required: ['checked'], additionalProperties: false },
          run: (args) => {
            if (this.disabled) return this.checked;
            const prevC = this.checked, prevI = this.indeterminate;
            const nextC = Boolean(args['checked']), nextI = Boolean(args['indeterminate']);
            this.#commit(nextC, nextI);
            return { value: nextC, undo: () => this.#commit(prevC, prevI), redo: () => this.#commit(nextC, nextI) };
          } },
      ],
    };
  }
}

export const defineCheckbox = (): typeof ImpCheckbox => defineComponent(IMP_CHECKBOX_TAG, ImpCheckbox);
defineCheckbox();
