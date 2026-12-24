// <imp-select> — Top-Layer single/grouped select w/ typeahead, roving/activedescendant, form value & 0px jitter (ui/SPEC.md §7.3 #15).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { type Placement, attachFloating, resolveSafeWorkRect } from '../core/floating';
import { attachRovingFocus, getResponderChain, isElementInert, pushFocusScope } from '../core/focus';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';

export type SelectSize = 'sm' | 'md' | 'lg';
export interface SelectOption { readonly value: string; readonly label: string; readonly group?: string; readonly disabled?: boolean; readonly description?: string; }
export interface SelectOptionGroup { readonly label: string; readonly options: readonly SelectOption[]; }
export type SelectEntry = SelectOption | SelectOptionGroup;

const isGrp = (e: SelectEntry): e is SelectOptionGroup => 'options' in e && Array.isArray(e.options);
const flat = (l: readonly SelectEntry[]): SelectOption[] => l.flatMap((e) => (isGrp(e) ? e.options.map((o) => ({ ...o, group: e.label })) : [e]));
const KEEP_POP_MAX = 16;
const FLD_DESC_RE = /^imp-fld-\d+-(hint|err)$/;
const BaseEl = (typeof HTMLElement !== 'undefined' ? HTMLElement : class {}) as typeof HTMLElement;
let seq = 0;
const uid = (el: HTMLElement, p: string): string => el.id || (el.id = `imp-${p}-${++seq}`);
const topOn = (el: HTMLElement): void => { try { if (el.showPopover && !el.matches(':popover-open')) el.showPopover(); } catch { /* noop */ } };
const topOff = (el: HTMLElement): void => { try { if (el.hidePopover && el.matches(':popover-open')) el.hidePopover(); } catch { /* noop */ } };
const ESEQ = Symbol.for('imp.overlay.escSeq');
const isEsc = (e: KeyboardEvent): boolean => e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
const isTopEsc = (r: HTMLElement): boolean => !isElementInert(r) && !Array.from(r.ownerDocument.querySelectorAll<HTMLElement>('[data-imp-esc]')).some((p) => p !== r && !isElementInert(p) && Number(p.dataset['impEsc']) > Number(r.dataset['impEsc']));
const mkSig = () => { let v = false; const s = new Set<(b: boolean) => void>(); return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } }; };
const upgrade = (el: object, ks: readonly string[]): void => { const r = el as Record<string, unknown>; for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; } };

export class ImpSelect extends BaseEl {
  static readonly observedAttributes = ['value', 'placeholder', 'name', 'size', 'open', 'disabled', 'invalid', 'loading', 'required', 'placement', 'aria-label', 'aria-labelledby', 'aria-describedby'] as const;
  private _opts: readonly SelectEntry[] = []; private _flat: SelectOption[] = [];
  private _val = ''; private _defVal = ''; private _hasDef = false; private _buf = ''; private _sync = false; private _popReady = false;
  private _btn: HTMLButtonElement | null = null; private _lbl: HTMLSpanElement | null = null;
  private _sizer: HTMLSpanElement | null = null; private _inp: HTMLInputElement | null = null; private _pop: HTMLDivElement | null = null;
  private _ac: AbortController | null = null; private _itemAc: AbortController | null = null;
  private _scopeAc: AbortController | null = null; private _floatAc: AbortController | null = null; private _float: { update(): void } | null = null;
  private _drv: DrivableHandle | null = null; private _bufT: ReturnType<typeof setTimeout> | undefined;
  private readonly _sig = mkSig();

  get options(): readonly SelectEntry[] { return this._opts; }
  set options(v: readonly SelectEntry[]) { const next = Array.isArray(v) ? [...v] : []; const same = this._sameOpts(next); this._opts = next; if (same) return; this._flat = flat(next); if (this._ac) this._render(); this._drv?.bumpEpoch(); }
  get value(): string { return this._val; }
  set value(v: string) { const s = v == null ? '' : String(v); if (this._val !== s) { this._val = s; this._syncBtn(); this._syncSel(); this._drv?.bumpEpoch(); } }
  get placeholder(): string { return this.getAttribute('placeholder') ?? 'Select…'; }
  set placeholder(v: string) { this.setAttribute('placeholder', v); }
  get name(): string { return this.getAttribute('name') ?? ''; }
  set name(v: string) { if (v) this.setAttribute('name', v); else this.removeAttribute('name'); }
  get size(): SelectSize { const s = this.getAttribute('size'); return s === 'sm' || s === 'lg' ? s : 'md'; }
  set size(v: SelectSize) { this.setAttribute('size', v); }
  get placement(): Placement { return (this.getAttribute('placement') as Placement | null) ?? 'bottom-start'; }
  set placement(v: Placement) { this.setAttribute('placement', v); }
  get open(): boolean { return this.hasAttribute('open'); }
  set open(v: boolean) { this._setOpen(Boolean(v), false); }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', Boolean(v)); }
  get invalid(): boolean { return this.hasAttribute('invalid'); }
  set invalid(v: boolean) { this.toggleAttribute('invalid', Boolean(v)); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }
  get required(): boolean { return this.hasAttribute('required'); }
  set required(v: boolean) { this.toggleAttribute('required', Boolean(v)); }
  get form(): HTMLFormElement | null { return this._inp?.form ?? this.closest('form'); }
  get triggerElement(): HTMLButtonElement | null { return this._btn; }
  get popupElement(): HTMLDivElement | null { return this._pop; }
  override focus(options?: FocusOptions): void { if (this._btn) this._btn.focus(options); else super.focus(options); }

  connectedCallback(): void {
    upgrade(this, ['options', 'value', 'placeholder', 'name', 'size', 'placement', 'disabled', 'invalid', 'loading', 'required', 'open']);
    if (!this._val && this.hasAttribute('value')) this._val = this.getAttribute('value') ?? '';
    if (!this._hasDef) { this._defVal = this._val; this._hasDef = true; }
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this._buildDom(ac.signal); this._sig.set(false);
    presence(this._pop!, this._sig, { keepAlive: true, onExited: () => { if (!this.open && this._pop) { this._floatAc?.abort(); this._floatAc = null; this._float = null; topOff(this._pop); this._prunePop(!this._popReady); } }, signal: ac.signal });
    this._pop!.addEventListener('focusin', (e) => { if (e.target instanceof HTMLElement && e.target.getAttribute('role') === 'option' && e.target.id) this._btn?.setAttribute('aria-activedescendant', e.target.id); }, { signal: ac.signal });
    this._pop!.addEventListener('keydown', (e) => { if (e.key === 'Tab') this.hide(); else if (isEsc(e) && this.open && isTopEsc(this._pop!)) { e.preventDefault(); e.stopPropagation(); this.hide(); } }, { signal: ac.signal });
    this._pop!.addEventListener('click', (e) => { if (this.closest('label')) e.preventDefault(); }, { signal: ac.signal });
    this.closest('form')?.addEventListener('reset', () => { this.value = this._defVal; }, { signal: ac.signal });
    this._drv = attachDrivable(this, {
      kind: 'select', label: () => this.getAttribute('aria-label') ?? (this.name || 'Select'),
      state: () => ({ value: this._val, open: this.open, disabled: this.disabled, invalid: this.invalid, loading: this.loading, optionCount: this._flat.length }),
      commands: [
        { id: 'select.open', title: 'Open select', description: 'Opens options', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.show(); return { value: true, undo: () => this.hide() }; } },
        { id: 'select.close', title: 'Close select', description: 'Closes options', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.hide(); return { value: false, undo: () => this.show() }; } },
        { id: 'select.set', title: 'Select value', description: 'Selects option by value', door: 'two-way', capabilities: ['ui.select'],
          argsSchema: { type: 'object', required: ['value'], properties: { value: { type: 'string' } }, additionalProperties: false },
          run: (a) => { const prev = this._val; const ok = this.selectValue(String(a['value'] ?? '')); return { value: ok ? this._val : prev, ...(ok ? { undo: () => {
            if (!this.selectValue(prev) && prev === '' && !this.disabled && !this.loading && this._val !== '') { this.value = ''; this.dispatchEvent(new CustomEvent('imp-change', { detail: { value: '', option: null }, bubbles: true, composed: true })); }
          } } : {}) }; } },
      ],
    }, { signal: ac.signal });
    this._popReady = false; this._syncSizer(); this._syncBtn();
    if (this.open) { if (!this.disabled && !this.loading) this._activate(); else { this._sync = true; this.removeAttribute('open'); this._sync = false; } }
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    clearTimeout(this._bufT); this._prunePop(true); this._scopeAc?.abort(); this._floatAc?.abort(); this._ac?.abort();
    this._scopeAc = this._floatAc = this._ac = null; this._float = null; if (this._pop) { delete this._pop.dataset['impEsc']; topOff(this._pop); }
  }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._sync) return;
    if (n === 'value') { this._val = v ?? ''; this._syncBtn(); this._syncSel(); }
    else if (n === 'open') { if (!this.open) this._deactivate(); else if (!this.disabled && !this.loading) this._activate(); else { this._sync = true; this.removeAttribute('open'); this._sync = false; } }
    else { if ((n === 'disabled' || n === 'loading') && (this.disabled || this.loading) && this.open) this.hide(); this._syncBtn(); if (n === 'placeholder') this._syncSizer(); }
    this._drv?.bumpEpoch();
  }

  show(): void { this._setOpen(true, true); }
  hide(): void { this._setOpen(false, true); }
  toggle(): void { if (this.open) this.hide(); else this.show(); }
  selectValue(next: string): boolean {
    if (this.disabled || this.loading) return false;
    const opt = this._flat.find((o) => o.value === next && !o.disabled);
    if (!opt) return false;
    const ch = this._val !== opt.value; this._val = opt.value;
    this._syncBtn(); this._syncSel(); this._drv?.bumpEpoch();
    if (ch) this.dispatchEvent(new CustomEvent('imp-change', { detail: { value: opt.value, option: opt }, bubbles: true, composed: true }));
    return true;
  }

  private _buildDom(sig: AbortSignal): void {
    if (!this._btn) {
      const doc = this.ownerDocument;
      const btn = (this._btn = doc.createElement('button'));
      btn.type = 'button'; btn.className = 'imp-select-trigger'; btn.setAttribute('data-part', 'trigger'); uid(btn, 'sel-btn');
      btn.setAttribute('role', 'combobox'); btn.setAttribute('aria-haspopup', 'listbox'); btn.setAttribute('aria-autocomplete', 'none');
      const [st, lbl, sz, sp] = [doc.createElement('span'), doc.createElement('span'), doc.createElement('span'), doc.createElement('span')];
      st.className = 'imp-select-stack'; lbl.className = 'imp-select-value'; sz.className = 'imp-select-sizer'; sp.className = 'imp-select-spinner';
      sz.setAttribute('aria-hidden', 'true'); sz.style.whiteSpace = 'pre'; sp.setAttribute('aria-hidden', 'true'); this._lbl = lbl; this._sizer = sz; st.append(lbl, sz);
      const chev = doc.createElementNS('http://www.w3.org/2000/svg', 'svg');
      chev.setAttribute('viewBox', '0 0 16 16'); chev.setAttribute('aria-hidden', 'true'); chev.setAttribute('data-imp-icon', ''); chev.classList.add('imp-select-chevron');
      const p = doc.createElementNS('http://www.w3.org/2000/svg', 'path'); p.setAttribute('d', 'M4 6l4 4 4-4'); p.setAttribute('stroke-linecap', 'round'); p.setAttribute('stroke-linejoin', 'round'); chev.append(p);
      btn.append(st, sp, chev);
      this._inp = doc.createElement('input'); this._inp.type = 'hidden';
      const pop = (this._pop = doc.createElement('div'));
      pop.className = 'imp-select-popup'; pop.setAttribute('popover', 'manual'); pop.setAttribute('role', 'listbox'); pop.tabIndex = -1; uid(pop, 'sel-list');
      pop.setAttribute('data-anchor-owner', btn.id); btn.setAttribute('aria-controls', pop.id);
      this.replaceChildren(btn, this._inp, pop);
    }
    attachPress(this._btn, { signal: sig, disabled: () => this.disabled || this.loading, onPress: () => this.toggle() });
    this._btn.addEventListener('keydown', (e) => this._onKey(e), { signal: sig });
    this._syncBtn();
  }
  private _onKey(e: KeyboardEvent): void {
    if (isEsc(e) && this.open && this._pop && isTopEsc(this._pop)) { e.preventDefault(); e.stopPropagation(); this.hide(); return; }
    if (this.disabled || this.loading || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End') {
      e.preventDefault(); this.show();
      if (e.key === 'Home' || e.key === 'End') { const en = this._pop?.querySelectorAll<HTMLElement>('[role="option"]:not([aria-disabled="true"])'); en?.[e.key === 'Home' ? 0 : en.length - 1]?.focus(); }
      return;
    }
    if (!this.open && e.key.length === 1 && (e.key !== ' ' || this._buf)) {
      const en = this._flat.filter((o) => !o.disabled); if (!en.length) return;
      const q = this._buf + e.key.toLowerCase(); const same = q.length > 1 && new Set(q).size === 1;
      const cur = en.findIndex((o) => o.value === this._val);
      const s = !this._buf || same ? (cur + 1) % en.length : Math.max(0, cur);
      this._buf = q; clearTimeout(this._bufT); this._bufT = setTimeout(() => { this._buf = ''; }, 500);
      for (let i = 0; i < en.length; i++) { const c = en[(s + i) % en.length]!; if (c.label.trim().toLowerCase().startsWith(same ? q[0]! : q)) { e.preventDefault(); this.selectValue(c.value); break; } }
    }
  }
  private _prunePop(all = false): void { this._itemAc?.abort(); this._itemAc = null; this._popReady = false; if (this._pop?.firstChild && (all || this._flat.length > KEEP_POP_MAX)) this._pop.replaceChildren(); }
  private _render(): void { this._syncSizer(); this._syncBtn(); if (this.open) this._renderPop(); else if (this._pop?.dataset['state'] === 'exiting') this._popReady = false; else this._prunePop(true); }
  private _renderPop(): void {
    const pop = this._pop; if (!pop) return;
    const wasReady = this._popReady && !pop.hidden; this._itemAc?.abort(); const isig = this._ac ? (this._itemAc = new AbortController()).signal : null;
    const [doc, groups, top] = [this.ownerDocument, new Map<string, SelectOption[]>(), [] as SelectOption[]];
    const ae = doc.activeElement; const prevScroll = wasReady ? pop.scrollTop : 0;
    const activeVal = wasReady && ae instanceof HTMLElement && pop.contains(ae) && ae.getAttribute('role') === 'option' ? ae.dataset['value'] : undefined;
    const addG = (k: string, os: readonly SelectOption[]) => { let g = groups.get(k); if (!g) groups.set(k, g = []); for (const o of os) g.push(o); };
    for (const e of this._opts) { if (isGrp(e)) addG(e.label, e.options); else if (e.group) addG(e.group, [e]); else top.push(e); }
    const mk = (o: SelectOption): HTMLDivElement => {
      const [r, c, t] = [doc.createElement('div'), doc.createElement('span'), doc.createElement('span')];
      r.className = 'imp-select-option'; r.id = `${pop.id}-o-${++seq}`; r.setAttribute('role', 'option'); r.dataset['value'] = o.value; r.tabIndex = -1;
      r.setAttribute('aria-selected', String(o.value === this._val)); if (o.disabled) r.setAttribute('aria-disabled', 'true');
      c.className = 'imp-select-check'; c.setAttribute('aria-hidden', 'true'); t.className = 'imp-select-opt-label'; t.textContent = o.label; r.append(c, t);
      if (isig) attachPress(r, { signal: isig, disabled: () => Boolean(o.disabled), onPress: () => { this.hide(); this.selectValue(o.value); } });
      return r;
    };
    const out: Node[] = top.map(mk);
    for (const [gl, items] of groups) {
      const [g, h] = [doc.createElement('div'), doc.createElement('div')];
      g.className = 'imp-select-group'; g.setAttribute('role', 'group'); h.className = 'imp-select-group-label'; h.id = `${pop.id}-g-${++seq}`; h.textContent = gl;
      g.setAttribute('aria-labelledby', h.id); g.append(h, ...items.map(mk)); out.push(g);
    }
    if (!out.length) { const e = doc.createElement('div'); e.className = 'imp-select-empty'; e.dataset['slot'] = 'empty'; e.textContent = 'No options'; out.push(e); }
    pop.replaceChildren(...out); this._popReady = true; const tgt = this._syncSel(activeVal);
    if (!wasReady) return;
    pop.scrollTop = prevScroll;
    if (activeVal !== undefined) { (tgt ?? pop).focus({ preventScroll: true }); if (tgt?.id) this._btn?.setAttribute('aria-activedescendant', tgt.id); else this._btn?.removeAttribute('aria-activedescendant'); }
    this._float?.update();
  }
  private _syncSel(preferVal?: string): HTMLElement | null {
    const pop = this._pop; if (!pop?.firstChild) return null;
    const rows = Array.from(pop.querySelectorAll<HTMLElement>('[role="option"]')); const ae = this.open ? this.ownerDocument.activeElement : null;
    const keepVal = preferVal !== undefined ? preferVal : (ae instanceof HTMLElement && pop.contains(ae) && ae.getAttribute('role') === 'option' ? ae.dataset['value'] : undefined);
    let kept: HTMLElement | null = null, selTgt: HTMLElement | null = null;
    for (const r of rows) {
      const sel = r.dataset['value'] === this._val, en = r.getAttribute('aria-disabled') !== 'true';
      r.setAttribute('aria-selected', String(sel));
      if (en && keepVal !== undefined && r.dataset['value'] === keepVal) kept = r;
      if (en && sel) selTgt = r;
    }
    const tgt = kept ?? selTgt ?? rows.find((r) => r.getAttribute('aria-disabled') !== 'true') ?? null;
    for (const r of rows) r.tabIndex = r === tgt ? 0 : -1;
    return tgt;
  }
  private _sameOpts(b: readonly SelectEntry[]): boolean {
    const eq = (a: SelectOption, c: SelectOption, g = false): boolean => a.value === c.value && a.label === c.label && (g || (a.group ?? '') === (c.group ?? '')) && !a.disabled === !c.disabled && (a.description ?? '') === (c.description ?? '');
    return this._opts.length === b.length && this._opts.every((x, i) => { const y = b[i]!; return isGrp(x) ? isGrp(y) && x.label === y.label && x.options.length === y.options.length && x.options.every((o, j) => eq(o, y.options[j]!, true)) : !isGrp(y) && eq(x, y); });
  }
  private _syncSizer(): void { if (!this._sizer) return; const norm = (s: string) => s.replace(/[ \t\n\r\f]+/g, ' ').replace(/^ | $/g, ''); const t = [...new Set([norm(this.placeholder), ...this._flat.map((o) => norm(o.label))])].join('\n'); if (this._sizer.textContent !== t) this._sizer.textContent = t; }
  private _syncBtn(): void {
    const [btn, lbl, inp] = [this._btn, this._lbl, this._inp]; if (!btn || !lbl || !inp) return;
    const sel = this._flat.find((o) => o.value === this._val);
    lbl.textContent = sel ? sel.label : this.placeholder; btn.toggleAttribute('data-placeholder', !sel);
    btn.disabled = this.disabled; btn.setAttribute('aria-expanded', String(this.open));
    if (this.invalid) btn.setAttribute('aria-invalid', 'true'); else if (!this.closest('imp-field[data-invalid]')) btn.removeAttribute('aria-invalid');
    for (const [on, a] of [[this.loading, 'aria-busy'], [this.required, 'aria-required']] as const) {
      if (on) btn.setAttribute(a, 'true'); else btn.removeAttribute(a);
    }
    for (const a of ['aria-label', 'aria-labelledby'] as const) { const v = this.getAttribute(a); if (v) btn.setAttribute(a, v); else btn.removeAttribute(a); }
    const fld = (btn.getAttribute('aria-describedby') ?? '').split(/\s+/).filter((id) => FLD_DESC_RE.test(id));
    const desc = [...new Set([...(this.getAttribute('aria-describedby') ?? '').split(/\s+/).filter(Boolean), ...fld])].join(' ');
    if (desc) btn.setAttribute('aria-describedby', desc); else btn.removeAttribute('aria-describedby');
    if (this.name) inp.name = this.name; else inp.removeAttribute('name');
    inp.value = this._val; inp.disabled = this.disabled;
  }
  private _setOpen(next: boolean, emit: boolean): void {
    if ((next && (this.disabled || this.loading)) || next === this.open) return;
    this._sync = true; this.toggleAttribute('open', next); this._sync = false;
    if (this._ac) { if (next) this._activate(); else this._deactivate(); }
    this._drv?.bumpEpoch();
    if (emit) this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: next }, bubbles: true, composed: true }));
  }
  private _activate(): void {
    const [btn, pop] = [this._btn, this._pop]; if (!btn || !pop) return;
    this._scopeAc?.abort(); this._floatAc?.abort(); this._float = null;
    const [sc, fc] = [(this._scopeAc = new AbortController()), (this._floatAc = new AbortController())];
    attachRovingFocus(pop, { selector: '[role="option"]:not([aria-disabled="true"])', orientation: 'vertical', loop: false, typeahead: true, signal: sc.signal });
    if (!this._popReady) this._renderPop(); else this._syncSel();
    this._syncBtn(); pop.hidden = false; topOn(pop);
    pop.style.inlineSize = ''; pop.style.maxInlineSize = ''; pop.style.maxBlockSize = '';
    const safeRect = () => { const r = resolveSafeWorkRect(btn), mw = `${Math.min(btn.offsetWidth, Math.max(0, Math.floor(r.width - (r.width >= 16 ? 16 : 0))))}px`; if (pop.style.minInlineSize !== mw) pop.style.minInlineSize = mw; return r; };
    this._float = attachFloating(btn, pop, { placement: this.placement, offset: 4, flip: true, shift: true, safeRect, signal: fc.signal });
    this._sig.set(true);
    pushFocusScope(pop, { layer: 'popover', trap: false, modal: false, restoreFocus: true, initialFocus: () => pop.querySelector<HTMLElement>('[role="option"][tabindex="0"]') ?? pop, onDismiss: () => this.hide(), signal: sc.signal });
    const g = globalThis as Record<symbol, number | undefined>; pop.dataset['impEsc'] = String((g[ESEQ] = (g[ESEQ] ?? 0) + 1));
    this.ownerDocument.addEventListener('keydown', (e) => { if (isEsc(e) && this.open && isTopEsc(pop)) { e.preventDefault(); e.stopImmediatePropagation(); this.hide(); } }, { signal: sc.signal });
    this.ownerDocument.addEventListener('pointerdown', (e) => { const t = e.target instanceof Element ? e.target : null; if (t && !t.closest('[data-imp-preserve-overlays]') && !this.contains(t) && !getResponderChain(t).includes(pop)) this.hide(); }, { capture: true, signal: sc.signal });
  }
  private _deactivate(): void { delete this._pop?.dataset['impEsc']; this._btn?.removeAttribute('aria-activedescendant'); this._syncBtn(); this._scopeAc?.abort(); this._scopeAc = null; this._sig.set(false); }
}
export const defineSelect = (): typeof ImpSelect => { if (typeof customElements !== 'undefined' && !customElements.get('imp-select')) customElements.define('imp-select', ImpSelect); return ImpSelect; };
defineSelect();
