// V0 Component #13: <imp-switch> — Light-DOM role="switch" w/ crisp thumb glide, RTL mirror & touch drag (ui/SPEC.md §§2.5, 7.3 #13).

import type { DrivableSpec, JsonObject } from '../core/drivable';
import { projectSnap } from '../core/gesture';
import { hapticTick } from '../core/motion';
import { ImpElement, type PropSpec, controlLabel, defineComponent, syncControlName } from './element';

export const IMP_SWITCH_TAG = 'imp-switch' as const;
export type SwitchSize = 'sm' | 'md';
export interface SwitchChangeDetail { readonly checked: boolean; readonly value: string; }

const TAP_SLOP_PX = 4;
interface DragState {
  readonly id: number; readonly startX: number; readonly startChecked: boolean; readonly rtl: boolean; readonly travel: number;
  lastX: number; lastT: number; vx: number; pos: number; maxMove: number;
}

export class ImpSwitch extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    checked: { kind: 'boolean' }, size: { kind: 'string', default: 'md', values: ['sm', 'md'] },
    name: { kind: 'string', default: '' }, value: { kind: 'string', default: 'on' },
    disabled: { kind: 'boolean' }, invalid: { kind: 'boolean' }, required: { kind: 'boolean' },
  });
  static readonly observedAttributes: readonly string[] = ['aria-label', 'aria-labelledby'];

  declare checked: boolean; declare size: SwitchSize; declare name: string; declare value: string;
  declare disabled: boolean; declare invalid: boolean; declare required: boolean;

  #btn: HTMLButtonElement | null = null; #thumb: HTMLSpanElement | null = null; #hidden: HTMLInputElement | null = null;
  #defaultChecked = false; #hasDefault = false; #drag: DragState | null = null;
  #suppressClick = false; #suppressTimer: ReturnType<typeof setTimeout> | null = null;

  get controlElement(): HTMLButtonElement | null { return this.#btn; }
  get defaultChecked(): boolean { return this.#defaultChecked; }
  set defaultChecked(v: boolean) { this.#defaultChecked = Boolean(v); this.#hasDefault = true; }

  #clearSuppress(): void {
    this.#suppressClick = false;
    if (this.#suppressTimer !== null) { clearTimeout(this.#suppressTimer); this.#suppressTimer = null; }
  }
  override attributeChangedCallback(attr: string, oldVal: string | null, newVal: string | null): void {
    super.attributeChangedCallback(attr, oldVal, newVal);
    if (this.#btn && (attr === 'aria-label' || attr === 'aria-labelledby')) syncControlName(this, this.#btn);
  }
  #buildDom(): void {
    const doc = this.ownerDocument;
    this.#btn ??= this.querySelector(':scope > [data-part="control"]') as HTMLButtonElement | null;
    this.#thumb = this.#btn?.querySelector('[data-part="thumb"]') as HTMLSpanElement | null;
    this.#hidden ??= this.querySelector(':scope > [data-part="form-value"]') as HTMLInputElement | null;
    if (!this.#btn) {
      const btn = doc.createElement('button'), thumb = doc.createElement('span');
      btn.type = 'button'; btn.setAttribute('role', 'switch'); btn.setAttribute('data-part', 'control');
      thumb.setAttribute('data-part', 'thumb'); thumb.setAttribute('aria-hidden', 'true');
      btn.appendChild(thumb); this.#btn = btn; this.#thumb = thumb;
    } else if (!this.#thumb) {
      const thumb = doc.createElement('span'); thumb.setAttribute('data-part', 'thumb'); thumb.setAttribute('aria-hidden', 'true');
      this.#btn.appendChild(thumb); this.#thumb = thumb;
    }
    if (!this.#hidden) { this.#hidden = doc.createElement('input'); this.#hidden.type = 'hidden'; this.#hidden.setAttribute('data-part', 'form-value'); }
    if (this.#btn.parentElement !== this) this.insertBefore(this.#btn, this.firstChild);
    if (this.#hidden.parentElement !== this) this.appendChild(this.#hidden);
    syncControlName(this, this.#btn);
  }

  #isRtl(): boolean {
    return this.ownerDocument.defaultView?.getComputedStyle?.(this).direction === 'rtl'
      || this.closest('[dir]')?.getAttribute('dir')?.toLowerCase() === 'rtl';
  }

  #travelPx(): number {
    if (this.#btn && this.#thumb) {
      const bw = this.#btn.getBoundingClientRect().width, tw = this.#thumb.getBoundingClientRect().width;
      const cs = this.ownerDocument.defaultView?.getComputedStyle?.(this.#btn);
      const pad = cs ? parseFloat(cs.borderInlineStartWidth || '0') + parseFloat(cs.borderInlineEndWidth || '0')
        + parseFloat(cs.paddingInlineStart || '0') + parseFloat(cs.paddingInlineEnd || '0') : 4;
      if (bw - tw - pad > 2) return bw - tw - pad;
    }
    return this.size === 'sm' ? 12 : 16;
  }

  #endDrag(cancel: boolean): void {
    const d = this.#drag;
    if (!d) return;
    this.#drag = null; this.removeAttribute('data-dragging'); this.#btn?.style.removeProperty('--_sw-drag');
    if (cancel || this.disabled) return;
    const next = d.maxMove < TAP_SLOP_PX ? !d.startChecked : projectSnap(d.pos, Math.abs(d.vx) > 0.25 ? d.vx : 0, [0, d.travel]) >= d.travel * 0.5;
    if (next !== d.startChecked) { hapticTick('selection'); this.#commit(next); }
  }

  protected override setup(signal: AbortSignal): void {
    if (!this.#hasDefault) { this.#defaultChecked = this.checked; this.#hasDefault = true; }
    this.#buildDom();
    const btn = this.#btn!, hid = this.#hidden!;
    this.effect(() => {
      const chk = this.checked, dis = this.disabled, nm = this.name;
      void this.size;
      btn.setAttribute('aria-checked', chk ? 'true' : 'false'); btn.disabled = dis;
      if (this.required) btn.setAttribute('aria-required', 'true'); else btn.removeAttribute('aria-required');
      if (this.invalid) btn.setAttribute('aria-invalid', 'true'); else if (!this.closest('imp-field[data-invalid]')) btn.removeAttribute('aria-invalid');
      hid.name = nm; hid.value = this.value; hid.disabled = dis || !chk || !nm;
    });
    const mo = new MutationObserver(() => syncControlName(this, btn));
    mo.observe(this, { childList: true, characterData: true, subtree: true });
    signal.addEventListener('abort', () => mo.disconnect(), { once: true });
    btn.addEventListener('pointerdown', (ev) => {
      this.#clearSuppress();
      if (this.disabled || !ev.isPrimary || (ev.pointerType === 'mouse' ? ev.button !== 0 : ev.button > 0)) return;
      const travel = this.#travelPx();
      this.#drag = { id: ev.pointerId, startX: ev.clientX, startChecked: this.checked, rtl: this.#isRtl(), travel,
        lastX: ev.clientX, lastT: ev.timeStamp || performance.now(), vx: 0, pos: this.checked ? travel : 0, maxMove: 0 };
      try { btn.setPointerCapture(ev.pointerId); } catch { /* synthetic */ }
    }, { signal });
    btn.addEventListener('pointermove', (ev) => {
      const d = this.#drag;
      if (!d || ev.pointerId !== d.id) return;
      const rawDx = ev.clientX - d.startX, sgn = d.rtl ? -1 : 1, now = ev.timeStamp || performance.now(), dt = now - d.lastT;
      d.maxMove = Math.max(d.maxMove, Math.abs(rawDx));
      if (dt > 0) d.vx = (sgn * (ev.clientX - d.lastX)) / dt;
      d.lastX = ev.clientX; d.lastT = now;
      d.pos = Math.max(0, Math.min(d.travel, (d.startChecked ? d.travel : 0) + sgn * rawDx));
      if (d.maxMove >= TAP_SLOP_PX) { this.setAttribute('data-dragging', ''); btn.style.setProperty('--_sw-drag', `${d.pos.toFixed(2)}px`); }
    }, { signal });
    const finish = (ev: PointerEvent, cancel: boolean): void => {
      if (!this.#drag || ev.pointerId !== this.#drag.id) return;
      try { if (btn.hasPointerCapture?.(ev.pointerId)) btn.releasePointerCapture(ev.pointerId); } catch { /* noop */ }
      this.#clearSuppress();
      if (!cancel) { this.#suppressClick = true; this.#suppressTimer = setTimeout(() => { this.#suppressTimer = null; this.#suppressClick = false; }, 0); }
      this.#endDrag(cancel);
    };
    btn.addEventListener('pointerup', (ev) => finish(ev, false), { signal });
    btn.addEventListener('pointercancel', (ev) => finish(ev, true), { signal });
    btn.addEventListener('lostpointercapture', (ev) => finish(ev, true), { signal });
    btn.addEventListener('keydown', (ev) => {
      this.#clearSuppress();
      if (!this.disabled && !ev.isComposing && ev.keyCode !== 229 && (ev.key === ' ' || ev.key === 'Enter')) { ev.preventDefault(); this.toggle(); }
    }, { signal });
    btn.addEventListener('click', (ev) => {
      const sup = this.#suppressClick; this.#clearSuppress();
      if (sup && ev.detail > 0) { ev.preventDefault(); return; }
      if (this.disabled) { ev.preventDefault(); return; }
      this.toggle();
    }, { signal });
    this.addEventListener('click', (ev) => {
      if (this.disabled || ev.target === btn || btn.contains(ev.target as Node)) return;
      if (ev.target instanceof Element && ev.target.closest('a[href], button')) return;
      ev.preventDefault(); this.toggle(); btn.focus();
    }, { signal });
    const nf = this.closest('form');
    if (nf && !this.closest('imp-form')) nf.addEventListener('reset', () => queueMicrotask(() => { if (!signal.aborted) this.checked = this.#defaultChecked; }), { signal });
  }

  protected override teardown(): void { this.#endDrag(true); this.#clearSuppress(); }
  #commit(next: boolean): void {
    this.checked = next;
    const d: SwitchChangeDetail = { checked: next, value: this.value };
    this.emit<SwitchChangeDetail>('imp-input', d); this.emit<SwitchChangeDetail>('imp-change', d);
  }
  toggle(): boolean { if (this.disabled) return this.checked; const n = !this.checked; hapticTick('selection'); this.#commit(n); return n; }
  override focus(options?: FocusOptions): void { if (this.#btn) this.#btn.focus(options); else super.focus(options); }
  override blur(): void { if (this.#btn) this.#btn.blur(); else super.blur(); }

  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'switch', key: () => this.dataset['key'] ?? (this.id || this.name),
      label: () => controlLabel(this, this.#btn, this.name || 'switch', true),
      state: () => ({ checked: this.checked, size: this.size, name: this.name, value: this.value, disabled: this.disabled }),
      commands: [
        { id: 'switch.toggle', title: 'Toggle switch', description: 'Toggle switch on/off with undo.', door: 'two-way', capabilities: ['ui.select'],
          run: () => {
            if (this.disabled) return this.checked;
            const prev = this.checked, next = this.toggle();
            return { value: next, undo: () => this.#commit(prev), redo: () => this.#commit(next) };
          } },
        { id: 'switch.set', title: 'Set switch', description: 'Set switch checked state with undo.', door: 'two-way', capabilities: ['ui.select'],
          argsSchema: { type: 'object', properties: { checked: { type: 'boolean' } }, required: ['checked'], additionalProperties: false },
          run: (args) => {
            if (this.disabled) return this.checked;
            const prev = this.checked, next = Boolean(args['checked']);
            if (prev !== next) this.#commit(next);
            return { value: next, undo: () => this.#commit(prev), redo: () => this.#commit(next) };
          } },
      ],
    };
  }
}

export const defineSwitch = (): typeof ImpSwitch => defineComponent(IMP_SWITCH_TAG, ImpSwitch);
defineSwitch();
