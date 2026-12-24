// Cohort-S Component #8: <imp-textarea> — IME-safe, 0px-jump auto-growing Light-DOM textarea (ui/SPEC.md §§2.5, 7.1, 7.3 #8).
import type { DrivableSpec, JsonObject } from '../core/drivable';
import { announce } from '../core/focus';
import { ImpElement, type PropSpec, controlLabel, defineComponent } from './element';

export const IMP_TEXTAREA_TAG = 'imp-textarea' as const;
export interface TextareaValueDetail { readonly value: string; }

const DEF_ROWS = 3, FWD = ['minlength', 'autocomplete', 'spellcheck', 'enterkeyhint', 'wrap'] as const;
const UPGRADE = ['autoResize', 'maxRows', 'readOnly', 'readonly', 'maxLength', 'defaultValue'] as const;
const isIme = (e: KeyboardEvent, on: boolean): boolean => on || e.isComposing || e.keyCode === 229 || e.key === 'Process' || e.key === 'Dead';
const clampRows = (n: number): number => (Number.isFinite(n) && n >= 1 ? Math.trunc(n) : DEF_ROWS);
const optInt = (r: string | null, min: number): number | undefined => { const n = r !== null && r.trim() ? Number(r) : NaN; return Number.isFinite(n) && n >= min ? Math.trunc(n) : undefined; };

export class ImpTextarea extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    value: { kind: 'string', default: '', reflect: false }, placeholder: { kind: 'string', default: '' },
    rows: { kind: 'number', default: DEF_ROWS }, name: { kind: 'string', default: '' },
    invalid: { kind: 'boolean' }, disabled: { kind: 'boolean' }, required: { kind: 'boolean' }, loading: { kind: 'boolean' },
  });
  static readonly observedAttributes: readonly string[] = [...FWD, 'auto-resize', 'max-rows', 'maxlength', 'readonly', 'aria-label', 'aria-labelledby', 'aria-describedby'];
  declare value: string; declare placeholder: string; declare rows: number; declare name: string;
  declare invalid: boolean; declare disabled: boolean; declare required: boolean; declare loading: boolean;
  #ta: HTMLTextAreaElement | null = null; #ro: ResizeObserver | null = null;
  #defaultValue = ''; #hasDefault = false; #composing = false; #lastW = -1; #raf = 0; #roRaf = 0;

  get autoResize(): boolean { return this.getAttribute('auto-resize') !== 'false'; }
  set autoResize(v: boolean) { if (v) this.removeAttribute('auto-resize'); else this.setAttribute('auto-resize', 'false'); }
  get maxRows(): number | undefined { return optInt(this.getAttribute('max-rows'), 1); }
  set maxRows(v: number | undefined) { this.#setInt('max-rows', v, 1); }
  get readOnly(): boolean { return this.hasAttribute('readonly'); }
  set readOnly(v: boolean) { this.toggleAttribute('readonly', Boolean(v)); }
  get readonly(): boolean { return this.readOnly; }
  set readonly(v: boolean) { this.readOnly = v; }
  get maxLength(): number | undefined { return optInt(this.getAttribute('maxlength'), 0); }
  set maxLength(v: number | undefined) { this.#setInt('maxlength', v, 0); }
  get textareaElement(): HTMLTextAreaElement | null { return this.#ta; }
  get composing(): boolean { return this.#composing; }
  get defaultValue(): string { return this.#defaultValue; }
  set defaultValue(v: string) { this.#defaultValue = String(v ?? ''); this.#hasDefault = true; }
  #setInt(a: string, v: number | undefined, min: number): void { if (v !== undefined && Number.isFinite(v) && v >= min) this.setAttribute(a, String(Math.trunc(v))); else this.removeAttribute(a); }
  #syncMax(): void { const ml = this.maxLength; if (!this.#ta) return; if (ml !== undefined) this.#ta.setAttribute('maxlength', String(ml)); else this.#ta.removeAttribute('maxlength'); }
  #fwd(a: string): void {
    const ta = this.#ta, v = this.getAttribute(a); if (!ta) return;
    if (a === 'aria-labelledby' || a === 'aria-describedby') {
      const fld = (ta.getAttribute(a) ?? '').split(/\s+/).filter((t) => t.startsWith('imp-fld-'));
      const ids = [...new Set([...fld, ...(v ? v.split(/\s+/).filter(Boolean) : [])])].join(' ');
      if (ids) ta.setAttribute(a, ids); else ta.removeAttribute(a); return;
    }
    if (v !== null) ta.setAttribute(a, v); else ta.removeAttribute(a);
  }

  override connectedCallback(): void {
    const bag = this as unknown as Record<string, unknown>;
    for (const k of UPGRADE) if (Object.prototype.hasOwnProperty.call(this, k)) { const v = bag[k]; delete bag[k]; bag[k] = v; }
    super.connectedCallback();
  }
  override attributeChangedCallback(a: string, o: string | null, n: string | null): void {
    if (o === n) return;
    super.attributeChangedCallback(a, o, n); if (!this.#ta) return;
    if (a === 'auto-resize' || a === 'max-rows') { this.resize(); this.bumpEpoch(); }
    else if (a === 'readonly') { this.#ta.readOnly = this.readOnly; this.bumpEpoch(); }
    else if (a === 'maxlength') { this.#syncMax(); this.bumpEpoch(); }
    else if ((FWD as readonly string[]).includes(a) || a.startsWith('aria-')) this.#fwd(a);
  }

  resize(): void {
    const ta = this.#ta; if (!ta || !this.isConnected) return;
    const minR = clampRows(this.rows); if (ta.rows !== minR) ta.rows = minR;
    if (!this.autoResize) { ta.style.blockSize = ''; ta.style.overflowY = 'auto'; this.removeAttribute('data-scrollable'); return; }
    if (this.#lastW <= 0 && this.closest('[hidden]')) return;
    const cs = this.ownerDocument.defaultView?.getComputedStyle(ta);
    const lh = (cs ? parseFloat(cs.lineHeight) : NaN) || ((cs ? parseFloat(cs.fontSize) : 14) || 14) * 1.4;
    const bdr = cs ? (parseFloat(cs.borderBlockStartWidth) || 0) + (parseFloat(cs.borderBlockEndWidth) || 0) : 0;
    const pad = bdr + (cs ? (parseFloat(cs.paddingBlockStart) || 0) + (parseFloat(cs.paddingBlockEnd) || 0) : 0);
    const minH = Math.ceil(minR * lh + pad), maxH = this.maxRows !== undefined ? Math.ceil(Math.max(minR, this.maxRows) * lh + pad) : Infinity;
    const prevTop = ta.scrollTop, prevMin = this.style.minBlockSize, hostH = this.offsetHeight;
    if (hostH > 0) this.style.minBlockSize = `${hostH}px`;
    ta.style.overflowY = 'hidden'; ta.style.blockSize = '0px';
    const raw = Math.ceil(ta.scrollHeight + bdr), scrolls = Number.isFinite(maxH) && raw > maxH + 1;
    ta.style.blockSize = raw <= bdr ? '' : `${Math.min(maxH, Math.max(minH, raw))}px`;
    this.style.minBlockSize = prevMin; ta.style.overflowY = scrolls ? 'auto' : 'hidden';
    if (scrolls && prevTop > 0) ta.scrollTop = prevTop;
    this.toggleAttribute('data-scrollable', scrolls);
  }

  protected override setup(signal: AbortSignal): void {
    if (!this.#hasDefault) { this.#defaultValue = this.value; this.#hasDefault = true; }
    const ta = (this.#ta ??= this.querySelector<HTMLTextAreaElement>(':scope > [data-part="control"]') ?? this.ownerDocument.createElement('textarea'));
    ta.dataset['part'] = 'control'; if (ta.parentElement !== this) this.appendChild(ta);
    for (const a of [...FWD, 'aria-label', 'aria-labelledby', 'aria-describedby']) this.#fwd(a);
    this.#syncMax();
    this.effect(() => {
      const v = this.value, busy = this.loading;
      if (!this.#composing && ta.value !== v) ta.value = v;
      ta.placeholder = this.placeholder; ta.name = this.name; ta.rows = clampRows(this.rows);
      ta.disabled = this.disabled; ta.readOnly = this.readOnly; ta.required = this.required;
      if (this.invalid) ta.setAttribute('aria-invalid', 'true'); else if (!this.closest('imp-field[data-invalid]')) ta.removeAttribute('aria-invalid');
      if (busy) { this.setAttribute('aria-busy', 'true'); ta.setAttribute('aria-busy', 'true'); } else { this.removeAttribute('aria-busy'); ta.removeAttribute('aria-busy'); }
      this.toggleAttribute('data-empty', !v.length); this.resize();
    });
    if (typeof ResizeObserver !== 'undefined') {
      this.#lastW = this.closest('[hidden]') ? 0 : Math.round(this.clientWidth);
      (this.#ro = new ResizeObserver(() => { const w = Math.round(this.clientWidth); if (signal.aborted || !this.isConnected || w === this.#lastW) return; this.#lastW = w; const v = this.ownerDocument.defaultView; if (!v?.requestAnimationFrame) { this.resize(); return; } if (!this.#roRaf) this.#roRaf = v.requestAnimationFrame(() => { this.#roRaf = 0; if (!signal.aborted && this.isConnected) this.resize(); }); })).observe(this);
    }
    const onIme = (): void => { this.#composing = true; };
    ta.addEventListener('compositionstart', onIme, { signal }); ta.addEventListener('compositionupdate', onIme, { signal });
    ta.addEventListener('compositionend', () => { this.#composing = false; this.value = ta.value; this.resize(); this.emit<TextareaValueDetail>('imp-input', { value: this.value }); }, { signal });
    ta.addEventListener('input', (e) => { if (this.#composing || (e as InputEvent).isComposing) { this.resize(); return; } this.value = ta.value; this.resize(); this.emit<TextareaValueDetail>('imp-input', { value: this.value }); }, { signal });
    ta.addEventListener('change', () => { if (!this.#composing) { this.value = ta.value; this.emit<TextareaValueDetail>('imp-change', { value: this.value }); } }, { signal });
    ta.addEventListener('keydown', (e) => { if (isIme(e, this.#composing) && (e.key === 'Enter' || e.key === 'Escape')) e.stopPropagation(); }, { signal });
    this.addEventListener('pointerdown', (e) => {
      if (this.disabled || e.target === ta) return;
      if (this.#raf) cancelAnimationFrame(this.#raf);
      this.#raf = requestAnimationFrame(() => { this.#raf = 0; if (!signal.aborted && this.isConnected && !this.disabled && this.ownerDocument.activeElement !== ta) ta.focus(); });
    }, { signal });
    const form = this.closest('form');
    if (form && !this.closest('imp-form')) form.addEventListener('reset', () => queueMicrotask(() => { if (!signal.aborted) { this.#composing = false; this.value = this.#defaultValue; if (this.#ta) this.#ta.value = this.#defaultValue; this.resize(); } }), { signal });
  }
  protected override teardown(): void { if (this.#raf) cancelAnimationFrame(this.#raf); if (this.#roRaf) this.ownerDocument.defaultView?.cancelAnimationFrame?.(this.#roRaf); this.#raf = this.#roRaf = 0; this.#ro?.disconnect(); this.#ro = null; this.#composing = false; this.#lastW = -1; }
  #commit(raw: string): string {
    const next = this.maxLength !== undefined ? raw.slice(0, this.maxLength) : raw;
    this.value = next; if (this.#ta && this.#ta.value !== next) this.#ta.value = next;
    this.resize(); this.emit<TextareaValueDetail>('imp-input', { value: next }); this.emit<TextareaValueDetail>('imp-change', { value: next }); return next;
  }
  clear(): boolean { if (this.disabled || this.readOnly || !this.value) return false; this.#commit(''); announce('Cleared', 'polite', this.ownerDocument); return true; }
  override focus(o?: FocusOptions): void { if (this.#ta) this.#ta.focus(o); else super.focus(o); }
  override blur(): void { if (this.#ta) this.#ta.blur(); else super.blur(); }
  select(): void { this.#ta?.select(); }

  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'imp-textarea', key: () => this.dataset['key'] ?? (this.id || this.name),
      label: () => controlLabel(this, this.#ta, this.name || this.placeholder || 'Textarea'),
      state: (): JsonObject => ({ value: this.value, placeholder: this.placeholder, rows: clampRows(this.rows), autoResize: this.autoResize,
        maxRows: this.maxRows ?? null, maxLength: this.maxLength ?? null, name: this.name, invalid: this.invalid, disabled: this.disabled, readOnly: this.readOnly }),
      commands: [
        { id: 'textarea.set_value', title: 'Set textarea value', description: 'Replaces textarea value with undo.', door: 'two-way', capabilities: ['ui.select'],
          argsSchema: { type: 'object', additionalProperties: false, required: ['value'], properties: { value: { type: 'string' } } },
          run: (a) => { if (this.disabled || this.readOnly) return this.value; const prev = this.value, next = this.#commit(String(a['value'] ?? '')); return { value: next, undo: () => { this.#commit(prev); }, redo: () => { this.#commit(next); } }; } },
        { id: 'textarea.clear', title: 'Clear textarea', description: 'Clears textarea value with undo.', door: 'two-way', capabilities: ['ui.select'],
          run: () => { if (this.disabled || this.readOnly || !this.value) return this.value; const prev = this.value; this.clear(); return { value: '', undo: () => { this.#commit(prev); }, redo: () => { this.#commit(''); } }; } },
      ],
    };
  }
}

export const defineTextarea = (): typeof ImpTextarea => defineComponent(IMP_TEXTAREA_TAG, ImpTextarea);
defineTextarea();

