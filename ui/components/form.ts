// V0 Component #25: <imp-form> — native + JsonSchema-driven form, sync/async validation, dirty guard & reset (ui/SPEC.md §7.3 #25).

import type { DrivableSpec, JsonObject, JsonValue } from '../core/drivable';
import { announce } from '../core/focus';
import { defineCheckbox } from './checkbox';
import { ImpElement, type PropSpec, defineComponent } from './element';
import { type ImpField, defineField } from './field';
import { defineInput } from './input';
import { type ImpSelect, defineSelect } from './select';

export const IMP_FORM_TAG = 'imp-form' as const;
export type FormValidateOn = 'blur' | 'change' | 'submit';
export type FormValue = string | number | boolean | readonly string[];
export type FormValues = Record<string, FormValue>;
export type FormErrors = Record<string, string>;
export type FormValidator = (values: Readonly<FormValues>, ctx: FormValidateContext) => FormErrors | Promise<FormErrors>;
export interface FormValidateContext { readonly signal: AbortSignal; readonly field?: string; }
export interface FormSubmitDetail { readonly values: FormValues; }
export interface FormInvalidDetail { readonly errors: FormErrors; }
export interface FormDirtyDetail { readonly dirty: boolean; }
export interface FormChangeDetail { readonly name: string; readonly value: FormValue; readonly values: FormValues; }
export interface JsonSchemaProperty {
  readonly type?: 'string' | 'number' | 'integer' | 'boolean'; readonly title?: string; readonly description?: string;
  readonly placeholder?: string; readonly default?: string | number | boolean; readonly readOnly?: boolean;
  readonly enum?: readonly (string | number)[]; readonly enumLabels?: readonly string[];
  readonly format?: 'email' | 'url' | 'password' | 'search' | 'tel'; readonly minLength?: number; readonly maxLength?: number;
  readonly pattern?: string; readonly minimum?: number; readonly maximum?: number; readonly multipleOf?: number;
}
export interface JsonSchema { readonly type?: 'object'; readonly title?: string; readonly properties?: Readonly<Record<string, JsonSchemaProperty>>; readonly required?: readonly string[]; }
interface ControlEl extends HTMLElement {
  name?: string; value?: string | readonly string[]; checked?: boolean; indeterminate?: boolean; disabled?: boolean;
  required?: boolean; invalid?: boolean; type?: string; inputElement?: HTMLInputElement | null;
  controlElement?: HTMLElement | null; triggerElement?: HTMLElement | null; toggleReveal?: (force?: boolean) => boolean;
}
const EMAIL_RE = /^[^\s@]+@[^\s@]+\.[^\s@]+$/, INPUT_FMTS = new Set(['email', 'url', 'password', 'search', 'tel']);
const humanize = (k: string): string => k.replace(/[_-]+/g, ' ').replace(/([a-z])([A-Z])/g, '$1 $2').replace(/^./, (c) => c.toUpperCase());
const sameVal = (a?: FormValue, b?: FormValue): boolean => Array.isArray(a) && Array.isArray(b) ? a.length === b.length && a.every((v, i) => v === b[i]) : Object.is(a, b);
const isCheck = (el: ControlEl): boolean => el.tagName === 'IMP-CHECKBOX' || el.tagName === 'IMP-SWITCH' || (el instanceof HTMLInputElement && el.type === 'checkbox');
const isChecked = (el: ControlEl): boolean => (typeof el.checked === 'boolean' ? el.checked : el.hasAttribute('checked'));
const isSecret = (el: ControlEl): boolean => (el.tagName === 'IMP-INPUT' && (el.type ?? el.getAttribute('type')) === 'password') || (el instanceof HTMLInputElement && el.type === 'password');
const isNumericProp = (p?: JsonSchemaProperty): boolean => p?.type === 'number' || p?.type === 'integer';
const setAttrs = (el: Element, pairs: ReadonlyArray<readonly [string, string | number | boolean | undefined]>): void => {
  for (const [k, v] of pairs) if (v === true) el.setAttribute(k, ''); else if (v !== false && v !== undefined && v !== '') el.setAttribute(k, String(v));
};

export class ImpForm extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    disabled: { kind: 'boolean' }, busy: { kind: 'boolean' }, dirty: { kind: 'boolean' },
    validateOn: { kind: 'string', default: 'blur', values: ['blur', 'change', 'submit'] },
  });
  declare disabled: boolean; declare busy: boolean; declare dirty: boolean; declare validateOn: FormValidateOn;
  validator: FormValidator | null = null;
  onSubmit: ((values: FormValues) => void | Promise<void>) | null = null;
  #schema: JsonSchema | null = null; #seed: FormValues | null = null; #schemaBox: HTMLDivElement | null = null;
  readonly #baseline = new Map<string, FormValue>(); readonly #ownedFields = new Set<ImpField>();
  readonly #ownedDis = new Set<ControlEl>(); readonly #busyBtns = new Set<ControlEl>();
  #errors: FormErrors = {}; #submitting = false; #submitValSeq = 0; #valSeq = 0; #valAc: AbortController | null = null;

  get schema(): JsonSchema | null { return this.#schema; }
  set schema(next: JsonSchema | null) { this.#schema = next; if (this.isConnected) { this.#renderSchema(); this.#syncState(); } }
  get errors(): Readonly<FormErrors> { return { ...this.#errors }; }
  get values(): FormValues { return this.getValues(); }
  set values(next: Readonly<FormValues>) {
    this.#seed = { ...next };
    if (!this.isConnected) return;
    this.#abortValidation();
    const props = this.#schema?.properties ?? {};
    for (const [n, l] of this.#groups(true)) {
      const def = Object.hasOwn(props, n) ? props[n]?.default : undefined;
      this.#writeGroup(l, Object.hasOwn(next, n) ? next[n]! : def !== undefined ? def : (isCheck(l[0]!) ? false : ''));
    }
    this.setErrors({}); this.markClean();
  }

  #renderSchema(): void {
    const schema = this.#schema, doc = this.ownerDocument;
    if (!schema?.properties) { this.#schemaBox?.remove(); this.#schemaBox = null; this.setErrors({}); this.markClean(); return; }
    let box = this.#schemaBox ?? (this.querySelector(':scope > [data-part="schema-fields"]') as HTMLDivElement | null);
    if (!box) { box = doc.createElement('div'); box.setAttribute('data-part', 'schema-fields'); this.insertBefore(box, this.firstChild); }
    this.#schemaBox = box; box.replaceChildren();
    const reqSet = new Set(schema.required ?? []), seed = this.#seed ?? {};
    for (const [name, prop] of Object.entries(schema.properties)) {
      const req = reqSet.has(name), init = Object.hasOwn(seed, name) ? seed[name] : prop.default;
      const field = doc.createElement('imp-field') as ImpField;
      setAttrs(field, [['label', prop.title ?? humanize(name)], ['hint', prop.description], ['required', req]]);
      if (prop.enum) {
        const sel = doc.createElement('imp-select') as ImpSelect, ph = prop.placeholder ?? 'Select…';
        setAttrs(sel, [['name', name], ['data-imp-enum', true], ['placeholder', ph], ['required', req], ['disabled', prop.readOnly]]);
        const opts = prop.enum.map((opt, i) => ({ value: String(opt), label: prop.enumLabels?.[i] ?? String(opt) }));
        sel.options = req || opts.some((o) => o.value === '') ? opts : [{ value: '', label: ph }, ...opts];
        sel.value = init !== undefined && init !== '' ? String(init) : '';
        field.appendChild(sel); box.appendChild(field);
      } else if (prop.type === 'boolean') {
        const cb = doc.createElement('imp-checkbox');
        setAttrs(cb, [['name', name], ['checked', init === true], ['required', req], ['disabled', prop.readOnly]]);
        field.appendChild(cb); box.appendChild(field);
      } else {
        const inp = doc.createElement('imp-input') as ControlEl;
        const itype = isNumericProp(prop) ? 'number' : (prop.format && INPUT_FMTS.has(prop.format) ? prop.format : 'text');
        setAttrs(inp, [['name', name], ['type', itype], ['placeholder', prop.placeholder], ['minlength', prop.minLength],
          ['maxlength', prop.maxLength], ['pattern', prop.pattern], ['min', prop.minimum], ['max', prop.maximum],
          ['step', prop.multipleOf ?? (prop.type === 'integer' ? 1 : prop.type === 'number' ? 'any' : undefined)],
          ['readonly', prop.readOnly], ['required', req]]);
        field.appendChild(inp); box.appendChild(field);
        if (init !== undefined && init !== '') inp.value = String(init);
      }
    }
    this.setErrors({}); this.markClean();
  }

  #controls(all = false): ControlEl[] {
    return [...this.querySelectorAll<ControlEl>('[name]')].filter((el) =>
      el.closest('imp-form') === this && !el.hasAttribute('data-part') && Boolean(el.getAttribute('name'))
      && !(el instanceof HTMLInputElement && el.type === 'hidden')
      && (all || !(el.disabled ?? el.hasAttribute('disabled')) || this.#ownedDis.has(el)));
  }
  #groups(all = false): Map<string, ControlEl[]> {
    const map = new Map<string, ControlEl[]>();
    for (const el of this.#controls(all)) {
      const n = el.name || el.getAttribute('name') || '';
      if (n) { const l = map.get(n); if (l) l.push(el); else map.set(n, [el]); }
    }
    return map;
  }
  #rawValue(list: readonly ControlEl[]): string | boolean | readonly string[] {
    const f = list[0]!;
    if (f instanceof HTMLInputElement && f.type === 'radio') return (list.find(isChecked)?.value as string | undefined) ?? '';
    if (list.length > 1 && list.every(isCheck)) return list.filter(isChecked).map((c) => String(c.value ?? c.getAttribute('value') ?? 'on'));
    if (isCheck(f)) return isChecked(f);
    if (f instanceof HTMLSelectElement && f.multiple) return [...f.selectedOptions].map((o) => o.value);
    const v = f.value !== undefined ? f.value : (f.getAttribute('value') ?? '');
    return Array.isArray(v) ? [...v] : String(v ?? '');
  }
  #propOf(name: string): JsonSchemaProperty | undefined { const p = this.#schema?.properties; return p && Object.hasOwn(p, name) ? p[name] : undefined; }
  #coerce(name: string, raw: string | boolean | readonly string[]): FormValue {
    const p = this.#propOf(name);
    const num = typeof raw === 'string' && raw.trim() !== '' && (isNumericProp(p) || p?.enum?.some((o) => typeof o === 'number' && String(o) === raw)) ? Number(raw) : NaN;
    return Number.isFinite(num) ? num : raw;
  }
  getValues(all = false): FormValues { const o: FormValues = {}; for (const [n, l] of this.#groups(all)) o[n] = this.#coerce(n, this.#rawValue(l)); return o; }
  setValue(name: string, val: FormValue): boolean {
    const l = this.#groups(true).get(name); if (!l) return false;
    if (this.#valAc || this.#submitValSeq) this.#abortValidation(); this.#writeGroup(l, val); this.#syncDirty(); return true;
  }
  #writeGroup(list: readonly ControlEl[], val: FormValue): void {
    const f = list[0]!;
    if (f instanceof HTMLInputElement && f.type === 'radio') { for (const c of list) c.checked = c.value === String(val); return; }
    if (list.length > 1 && list.every(isCheck)) {
      const set = new Set(Array.isArray(val) ? val : []);
      for (const c of list) { c.indeterminate = false; c.checked = set.has(String(c.value ?? 'on')); }
      return;
    }
    if (isCheck(f)) { f.indeterminate = false; f.checked = Boolean(val); return; }
    if (f instanceof HTMLSelectElement && f.multiple) { const s = new Set(Array.isArray(val) ? val : []); for (const o of f.options) o.selected = s.has(o.value); return; }
    (f as ControlEl).toggleReveal?.(false); (f as ControlEl).value = Array.isArray(val) ? [...val] : String(val ?? '');
  }

  markClean(): void { this.#baseline.clear(); for (const [k, v] of Object.entries(this.getValues(true))) this.#baseline.set(k, v); this.#setDirty(false); }
  #syncDirty(): void {
    const cur = this.getValues(true);
    for (const [k, v] of Object.entries(cur)) if (!this.#baseline.has(k)) this.#baseline.set(k, v);
    let d = false; for (const [k, b] of this.#baseline) if (!sameVal(cur[k], b)) { d = true; break; }
    this.#setDirty(d);
  }
  #setDirty(next: boolean): void { if (this.dirty !== next) { this.dirty = next; this.emit<FormDirtyDetail>('imp-dirty', { dirty: next }); } }
  #fieldOf(el: ControlEl): ImpField | null { const f = el.closest('imp-field') as ImpField | null; return f?.closest('imp-form') === this ? f : null; }
  #abortValidation(): void { this.#valSeq++; this.#submitValSeq = 0; if (this.#valAc) { this.#valAc.abort(); this.#valAc = null; } }
  #checkField(name: string, list: readonly ControlEl[], raw: string | boolean | readonly string[]): string {
    const el = list[0]!, field = this.#fieldOf(el), p = this.#propOf(name);
    const req = Boolean(this.#schema?.required?.includes(name) || el.required || el.hasAttribute('required') || field?.required);
    const nat = el.inputElement ?? (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement ? el : null);
    if (nat instanceof HTMLInputElement && nat.type === 'number' && nat.validity?.badInput) return p?.type === 'integer' ? 'Enter a whole number.' : 'Enter a valid number.';
    if (req && (typeof raw === 'boolean' ? !raw : typeof raw === 'string' ? !raw.trim() : !raw.length)) return 'This field is required.';
    if (typeof raw !== 'string' || !raw) return '';
    if (p?.enum && !p.enum.some((o) => String(o) === raw)) return 'Select a valid option.';
    const t = el.type ?? (nat instanceof HTMLInputElement ? nat.type : '');
    if (isNumericProp(p) || t === 'number') {
      const s = raw.trim(), n = Number(s);
      if (!s || !Number.isFinite(n)) return 'Enter a valid number.';
      if (p?.type === 'integer' && !Number.isInteger(n)) return 'Enter a whole number.';
      const mn = p?.minimum ?? (nat instanceof HTMLInputElement && nat.min !== '' ? Number(nat.min) : undefined);
      const mx = p?.maximum ?? (nat instanceof HTMLInputElement && nat.max !== '' ? Number(nat.max) : undefined);
      if (mn !== undefined && n < mn) return `Must be at least ${mn}.`;
      if (mx !== undefined && n > mx) return `Must be at most ${mx}.`;
      if (p?.multipleOf && p.multipleOf > 0 && Math.abs(n / p.multipleOf - Math.round(n / p.multipleOf)) > 1e-9) return `Must be a multiple of ${p.multipleOf}.`;
      return '';
    }
    const minL = p?.minLength ?? (nat && nat.minLength >= 0 ? nat.minLength : undefined);
    const maxL = p?.maxLength ?? (nat && nat.maxLength >= 0 ? nat.maxLength : undefined);
    if (minL !== undefined && raw.length < minL) return `Must be at least ${minL} characters.`;
    if (maxL !== undefined && raw.length > maxL) return `Must be at most ${maxL} characters.`;
    if ((t === 'email' || p?.format === 'email') && !EMAIL_RE.test(raw)) return 'Enter a valid email address.';
    if (t === 'url' || p?.format === 'url') { try { new URL(raw); } catch { return 'Enter a valid URL.'; } }
    const pat = p?.pattern ?? (nat instanceof HTMLInputElement && nat.pattern ? `^(?:${nat.pattern})$` : '');
    if (pat) { try { if (!new RegExp(pat).test(raw)) return 'Invalid format.'; } catch { /* ignore */ } }
    return '';
  }
  setErrors(next: Readonly<FormErrors>): void {
    const clean: FormErrors = {};
    for (const [k, m] of Object.entries(next)) if (m?.trim()) clean[k] = m.trim();
    this.#errors = clean;
    for (const f of [...this.#ownedFields]) { f.error = ''; this.#ownedFields.delete(f); }
    for (const [name, list] of this.#groups(true)) {
      const msg = Object.hasOwn(clean, name) ? (clean[name] ?? '') : '', el = list[0]!, field = this.#fieldOf(el);
      if (field) { if (msg) { field.error = msg; this.#ownedFields.add(field); } }
      else if ('invalid' in el) el.invalid = Boolean(msg);
      else if (msg) el.setAttribute('aria-invalid', 'true'); else el.removeAttribute('aria-invalid');
    }
    this.bumpEpoch();
  }
  async validate(onlyName?: string): Promise<boolean> {
    this.#abortValidation();
    const seq = this.#valSeq, ac = new AbortController(), found: FormErrors = onlyName ? { ...this.#errors } : {};
    this.#valAc = ac; if (onlyName) delete found[onlyName];
    for (const [n, l] of this.#groups()) if (!onlyName || n === onlyName) { const m = this.#checkField(n, l, this.#rawValue(l)); if (m) found[n] = m; }
    if (this.validator) {
      try {
        const extra = await this.validator(this.getValues(), onlyName !== undefined ? { signal: ac.signal, field: onlyName } : { signal: ac.signal });
        if (ac.signal.aborted || seq !== this.#valSeq || !this.isConnected) return false;
        for (const [k, v] of Object.entries(extra ?? {})) if (v?.trim() && (!onlyName || k === onlyName) && !found[k]) found[k] = v.trim();
      } catch (err) {
        if (ac.signal.aborted || seq !== this.#valSeq || (err instanceof DOMException && err.name === 'AbortError')) return false;
        throw err;
      }
    }
    if (this.#valAc === ac) this.#valAc = null;
    this.setErrors(found); return !Object.keys(found).length;
  }
  focusFirstInvalid(): HTMLElement | null {
    for (const [n, l] of this.#groups()) if (Object.hasOwn(this.#errors, n)) { const el = l[0]!; el.focus(); return el.inputElement ?? el.controlElement ?? el.triggerElement ?? el; }
    return null;
  }
  async requestSubmit(_submitter?: HTMLElement): Promise<boolean> {
    if (this.disabled || this.busy || this.#submitting || this.#submitValSeq) return false;
    const runSeq = this.#valSeq + 1;
    try {
      const okP = this.validate(); if (this.#valSeq === runSeq) this.#submitValSeq = runSeq;
      const ok = await okP;
      if (!this.isConnected || this.disabled || this.busy || this.#submitting || this.#valSeq !== runSeq) return false;
      if (!ok) {
        const errors = this.errors; this.emit<FormInvalidDetail>('imp-invalid', { errors }); this.focusFirstInvalid();
        const first = Object.values(errors)[0]; if (first) announce(first, 'assertive', this.ownerDocument);
        return false;
      }
      this.#submitValSeq = 0; this.#submitting = true;
      try {
        const values = this.getValues(), ev = this.emit<FormSubmitDetail>('imp-submit', { values }, { cancelable: true });
        if (!ev.defaultPrevented && this.onSubmit) { this.busy = true; try { await this.onSubmit(values); } finally { this.busy = false; } }
        return !ev.defaultPrevented;
      } finally { this.#submitting = false; }
    } finally { if (this.#submitValSeq === runSeq) this.#submitValSeq = 0; }
  }
  reset(): boolean {
    if (this.disabled || this.busy) return false;
    this.#abortValidation();
    for (const [n, l] of this.#groups(true)) if (this.#baseline.has(n)) this.#writeGroup(l, this.#baseline.get(n)!);
    this.setErrors({}); this.#setDirty(false); this.emit<Record<string, never>>('imp-reset', {}); return true;
  }
  #syncState(): void {
    const dis = this.disabled, busy = this.busy, lock = dis || busy;
    if (busy) this.setAttribute('aria-busy', 'true'); else this.removeAttribute('aria-busy');
    if (dis) this.setAttribute('aria-disabled', 'true'); else this.removeAttribute('aria-disabled');
    for (const el of this.#controls(true)) if (dis) { if (!el.disabled) { el.disabled = true; this.#ownedDis.add(el); } } else if (this.#ownedDis.delete(el)) el.disabled = false;
    for (const b of this.querySelectorAll<ControlEl>('imp-button[type="submit"], imp-button[type="reset"], button[type="submit"], button[type="reset"]')) {
      if (b.closest('imp-form') !== this) continue;
      if (lock) { if (!b.disabled) { b.disabled = true; this.#busyBtns.add(b); } } else if (this.#busyBtns.delete(b)) b.disabled = false;
    }
  }
  #targetName(t: EventTarget | null): string {
    const c = t instanceof Element ? (t.closest('[name]') as ControlEl | null) : null;
    if (!c || c.closest('imp-form') !== this) return '';
    const o = c.hasAttribute('data-part') ? (c.parentElement?.closest('[name]') as ControlEl | null) : c;
    return o?.name || o?.getAttribute('name') || c.getAttribute('name') || '';
  }
  protected override setup(signal: AbortSignal): void {
    if (!this.hasAttribute('role')) this.setAttribute('role', 'form');
    if (this.#schema) this.#renderSchema(); else if (this.#seed) this.values = this.#seed; else this.markClean();
    this.effect(() => { void this.disabled; void this.busy; void this.validateOn; this.#syncState(); });
    const onEdit = (ev: Event): void => {
      if (ev.target === this) return;
      const isCustom = ev.type === 'imp-input' || ev.type === 'imp-change';
      if (!isCustom && ev.target instanceof Element && ev.target.hasAttribute('data-part')) return;
      if (ev.type === 'input' && (ev as InputEvent).isComposing) return;
      this.#syncDirty();
      const n = this.#targetName(ev.target); if (!n) return;
      if (ev.type === 'imp-change' || ev.type === 'change') {
        const vals = this.getValues(); if (Object.hasOwn(vals, n)) this.emit<FormChangeDetail>('imp-change', { name: n, value: vals[n]!, values: vals });
      }
      if (this.validateOn === 'change' || (this.validateOn === 'blur' && Object.hasOwn(this.#errors, n))) void this.validate(n).catch(() => {});
      else if (this.#valAc || this.#submitValSeq) this.#abortValidation();
    };
    for (const t of ['imp-input', 'imp-change', 'input', 'change']) this.addEventListener(t, onEdit, { signal });
    this.addEventListener('focusout', (ev) => {
      if (this.validateOn === 'blur' && !this.disabled && !this.busy && !this.#submitValSeq) { const n = this.#targetName(ev.target); if (n && n !== this.#targetName(ev.relatedTarget)) void this.validate(n).catch(() => {}); }
    }, { signal });
    this.addEventListener('click', (ev) => {
      const b = ev.target instanceof Element ? (ev.target.closest('button[type="submit"], button[type="reset"]') as HTMLButtonElement | null) : null;
      if (b && b.closest('imp-form') === this && !b.hasAttribute('data-part')) { ev.preventDefault(); if (b.type === 'reset') this.reset(); else void this.requestSubmit(b); }
    }, { signal });
  }
  protected override teardown(): void {
    this.#abortValidation(); this.#submitting = false;
    for (const el of [...this.#ownedDis, ...this.#busyBtns]) el.disabled = false;
    this.#ownedDis.clear(); this.#busyBtns.clear(); this.#ownedFields.clear();
  }
  #redacted(): JsonObject {
    const o: Record<string, JsonValue> = {};
    for (const [n, l] of this.#groups(true)) o[n] = l.some(isSecret) ? '[redacted]' : (this.#coerce(n, this.#rawValue(l)) as JsonValue);
    return o;
  }
  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'form', key: () => this.dataset['key'] ?? this.id, label: () => this.getAttribute('aria-label')?.trim() || this.#schema?.title || this.id || 'form',
      state: () => ({ disabled: this.disabled, busy: this.busy, dirty: this.dirty, validateOn: this.validateOn,
        valid: !Object.keys(this.#errors).length, errors: { ...this.#errors }, values: this.#redacted() }),
      commands: [
        { id: 'form.submit', title: 'Submit form', description: 'Validate and submit form.', door: 'two-way', capabilities: ['ui.select'],
          run: async () => this.requestSubmit() },
        { id: 'form.reset', title: 'Reset form', description: 'Reset form controls with undo.', door: 'two-way', capabilities: ['ui.select'],
          run: () => {
            if (this.disabled || this.busy) return false;
            const prev = this.getValues(true);
            if (!this.reset()) return false;
            return { value: true, undo: () => { for (const [n, l] of this.#groups(true)) if (Object.hasOwn(prev, n)) this.#writeGroup(l, prev[n]!); this.#syncDirty(); }, redo: () => { this.reset(); } };
          } },
        { id: 'form.validate', title: 'Validate form', description: 'Validate all form fields.', door: 'two-way', capabilities: ['ui.select'],
          run: async () => ({ valid: await this.validate(), errors: { ...this.#errors } }) },
      ],
    };
  }
}

export const defineForm = (): typeof ImpForm => (defineField(), defineInput(), defineCheckbox(), defineSelect(), defineComponent(IMP_FORM_TAG, ImpForm));
defineForm();
