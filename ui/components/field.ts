// V0 Component #16: <imp-field> — accessible label/hint/error/required wrapper (ui/SPEC.md §§2.5, 7.3 #16).

import type { DrivableSpec, JsonObject } from '../core/drivable';
import { ImpElement, type PropSpec, defineComponent, slotChildren } from './element';

export const IMP_FIELD_TAG = 'imp-field' as const;
export type FieldOrientation = 'vertical' | 'horizontal';

const NATIVE_LABELABLE = 'input:not([type="hidden"]), textarea, select, button';
const FOCUSABLE_CTL = '[data-part="control"], [data-part="trigger"], input:not([type="hidden"]), textarea, select, button:not([data-part="clear"]):not([data-part="reveal"]), [role="combobox"], [role="slider"], [role="spinbutton"], [role="switch"], [role="checkbox"]';
const OWNED_ID_RE = /^imp-fld-\d+-(hint|err)$/;
let fieldSeq = 0;

function nextUid(doc: Document): string {
  for (;;) {
    const uid = `imp-fld-${++fieldSeq}`;
    if (!doc.getElementById(`${uid}-ctl`) && !doc.getElementById(`${uid}-lbl`) && !doc.getElementById(`${uid}-hint`) && !doc.getElementById(`${uid}-err`)) return uid;
  }
}

function isLabelable(el: Element): boolean {
  return el instanceof HTMLSelectElement || el instanceof HTMLTextAreaElement || el instanceof HTMLButtonElement || (el instanceof HTMLInputElement && el.type !== 'hidden');
}
function mergeDescribedBy(el: Element, ownIds: readonly string[], active: readonly string[]): void {
  const kept = (el.getAttribute('aria-describedby') ?? '').split(/\s+/).filter((id) => Boolean(id) && !ownIds.includes(id) && !OWNED_ID_RE.test(id));
  for (const id of active) if (!kept.includes(id)) kept.push(id);
  if (kept.length > 0) el.setAttribute('aria-describedby', kept.join(' ')); else el.removeAttribute('aria-describedby');
}

export class ImpField extends ImpElement {
  static override readonly props: Readonly<Record<string, PropSpec>> = Object.freeze({
    label: { kind: 'string', default: '' }, hint: { kind: 'string', default: '' }, error: { kind: 'string', default: '' },
    required: { kind: 'boolean' }, orientation: { kind: 'string', default: 'vertical', values: ['vertical', 'horizontal'] },
    disabled: { kind: 'boolean' },
  });
  declare label: string; declare hint: string; declare error: string;
  declare required: boolean; declare orientation: FieldOrientation; declare disabled: boolean;

  #uid = ''; #ownedReq = false; #ownedDis = false;
  #labelEl: HTMLLabelElement | null = null; #labelText: HTMLSpanElement | null = null; #reqMark: HTMLSpanElement | null = null;
  #hintEl: HTMLDivElement | null = null; #errEl: HTMLDivElement | null = null;
  #wiredHost: Element | null = null; #wiredCtl: HTMLElement | null = null;
  readonly #watchedTags = new Set<string>();
  #upgraded = new WeakSet<Element>();

  get controlElement(): HTMLElement | null { return this.#wiredCtl; }
  get labelElement(): HTMLLabelElement | null { return this.#labelEl; }
  get hintElement(): HTMLDivElement | null { return this.#hintEl; }
  get errorElement(): HTMLDivElement | null { return this.#errEl; }

  #ensureParts(): void {
    const doc = this.ownerDocument;
    if (!this.#uid) this.#uid = nextUid(doc);
    let lbl = this.#labelEl ?? (this.querySelector(':scope > [data-part="label"]') as HTMLLabelElement | null);
    if (!lbl) {
      lbl = doc.createElement('label'); lbl.setAttribute('data-part', 'label');
      const txt = doc.createElement('span'), req = doc.createElement('span');
      txt.setAttribute('data-part', 'label-text');
      req.setAttribute('data-part', 'required'); req.setAttribute('aria-hidden', 'true'); req.textContent = ' *';
      lbl.append(txt, req);
    }
    lbl.id = `${this.#uid}-lbl`;
    this.#labelEl = lbl; this.#labelText = lbl.querySelector('[data-part="label-text"]'); this.#reqMark = lbl.querySelector('[data-part="required"]');
    let hint = this.#hintEl ?? (this.querySelector(':scope > [data-part="hint"]') as HTMLDivElement | null);
    if (!hint) { hint = doc.createElement('div'); hint.setAttribute('data-part', 'hint'); }
    let err = this.#errEl ?? (this.querySelector(':scope > [data-part="error"]') as HTMLDivElement | null);
    if (!err) {
      err = doc.createElement('div'); err.setAttribute('data-part', 'error');
      err.setAttribute('role', 'alert'); err.setAttribute('aria-live', 'polite'); err.setAttribute('aria-atomic', 'true');
    }
    this.#hintEl = hint; this.#errEl = err;
    if (lbl.parentElement !== this) this.insertBefore(lbl, this.firstChild);
    if (hint.parentElement !== this) this.appendChild(hint);
    if (err.parentElement !== this) this.appendChild(err);
  }

  #findControl(): { host: Element | null; ctl: HTMLElement | null } {
    const slot = slotChildren(this, 'default')[0] ?? null;
    if (!slot) return { host: null, ctl: null };
    if (slot.matches(NATIVE_LABELABLE)) return { host: slot, ctl: slot as HTMLElement };
    const tag = slot.tagName.toLowerCase();
    if (tag.includes('-') && typeof customElements !== 'undefined' && !customElements.get(tag) && !this.#watchedTags.has(tag)) {
      this.#watchedTags.add(tag);
      const sig = this.connectSignal;
      void customElements.whenDefined(tag).then(() => { if (!sig?.aborted && this.isConnected) this.#sync(); });
    }
    const inner = slot.querySelector(FOCUSABLE_CTL) as HTMLElement | null;
    if (!inner && tag.includes('-') && Boolean(globalThis.customElements?.get(tag)) && !this.#upgraded.has(slot)) {
      this.#upgraded.add(slot); const sig = this.connectSignal;
      queueMicrotask(() => { if (!sig?.aborted && this.isConnected) this.#sync(); });
    }
    return { host: slot, ctl: inner ?? (slot instanceof HTMLElement ? slot : null) };
  }

  #unwirePrev(nextHost: Element | null, nextCtl: HTMLElement | null): void {
    const prevCtl = this.#wiredCtl, prevHost = this.#wiredHost;
    if (prevCtl && prevCtl !== nextCtl) {
      mergeDescribedBy(prevCtl, [`${this.#uid}-hint`, `${this.#uid}-err`], []);
      if (prevCtl.getAttribute('aria-errormessage') === `${this.#uid}-err`) prevCtl.removeAttribute('aria-errormessage');
      if (!prevHost?.hasAttribute('invalid')) prevCtl.removeAttribute('aria-invalid');
      if (prevCtl.getAttribute('aria-labelledby') === `${this.#uid}-lbl`) prevCtl.removeAttribute('aria-labelledby');
      if (prevCtl.id === `${this.#uid}-ctl`) prevCtl.removeAttribute('id');
      if (this.#ownedReq && prevHost === nextHost) { prevCtl.removeAttribute('aria-required'); }
    }
    if (prevHost && prevHost !== nextHost) {
      if (this.#ownedReq) {
        if ('required' in prevHost && !(prevHost instanceof HTMLButtonElement)) (prevHost as HTMLInputElement).required = false;
        prevCtl?.removeAttribute('aria-required'); this.#ownedReq = false;
      }
      if (this.#ownedDis) {
        if ('disabled' in prevHost) (prevHost as HTMLInputElement).disabled = false; else prevHost.removeAttribute('disabled');
        this.#ownedDis = false;
      }
    }
    this.#wiredHost = nextHost; this.#wiredCtl = nextCtl;
  }

  #sync(): void {
    if (!this.isConnected) return;
    this.#ensureParts();
    const doc = this.ownerDocument, lbl = this.label.trim(), hnt = this.hint.trim(), err = this.error.trim();
    const req = this.required, dis = this.disabled, hintId = `${this.#uid}-hint`, errId = `${this.#uid}-err`, lblId = `${this.#uid}-lbl`;
    if (this.#labelText) this.#labelText.textContent = lbl;
    if (this.#reqMark) this.#reqMark.hidden = !req || !lbl;
    if (this.#labelEl) this.#labelEl.hidden = !lbl;
    const syncNote = (el: HTMLDivElement | null, text: string, id: string): void => {
      if (!el) return;
      if (text) { el.id = id; el.textContent = text; el.hidden = false; } else { el.textContent = ''; el.hidden = true; el.removeAttribute('id'); }
    };
    syncNote(this.#hintEl, hnt, hintId); syncNote(this.#errEl, err, errId);
    this.toggleAttribute('data-invalid', err.length > 0);
    const { host, ctl } = this.#findControl();
    this.#unwirePrev(host, ctl);
    if (!ctl || !host) { this.#labelEl?.removeAttribute('for'); return; }
    const autoId = `${this.#uid}-ctl`;
    if (!ctl.id || (ctl.id.startsWith('imp-fld-') && ctl.id !== autoId) || doc.querySelectorAll(`#${CSS.escape(ctl.id)}`).length > 1) ctl.id = autoId;
    if (this.#labelEl) {
      if (lbl && ctl.hasAttribute('data-auto-label')) { ctl.removeAttribute('data-auto-label'); ctl.removeAttribute('aria-label'); }
      if (lbl && isLabelable(ctl)) { this.#labelEl.htmlFor = ctl.id; if (ctl.getAttribute('aria-labelledby') === lblId) ctl.removeAttribute('aria-labelledby'); }
      else { this.#labelEl.removeAttribute('for'); if (lbl) ctl.setAttribute('aria-labelledby', lblId); else if (ctl.getAttribute('aria-labelledby') === lblId) ctl.removeAttribute('aria-labelledby'); }
    }
    mergeDescribedBy(ctl, [hintId, errId], [...(hnt ? [hintId] : []), ...(err ? [errId] : [])]);
    if (err) { ctl.setAttribute('aria-invalid', 'true'); ctl.setAttribute('aria-errormessage', errId); }
    else { ctl.removeAttribute('aria-errormessage'); if (!host.hasAttribute('invalid')) ctl.removeAttribute('aria-invalid'); }
    const reqTarget = ('required' in host && !(host instanceof HTMLButtonElement) ? host : ('required' in ctl && !(ctl instanceof HTMLButtonElement) ? ctl : null)) as HTMLInputElement | null;
    if (req) {
      if (reqTarget) { if (!reqTarget.required) { reqTarget.required = true; this.#ownedReq = true; } }
      else if (!ctl.hasAttribute('aria-required')) { ctl.setAttribute('aria-required', 'true'); this.#ownedReq = true; }
    } else if (this.#ownedReq) {
      if (reqTarget) reqTarget.required = false;
      ctl.removeAttribute('aria-required'); this.#ownedReq = false;
    }
    const target = ('disabled' in host ? host : ctl) as HTMLInputElement;
    if (dis) { if (!target.disabled) { target.disabled = true; this.#ownedDis = true; } }
    else if (this.#ownedDis) { target.disabled = false; this.#ownedDis = false; }
  }

  protected override setup(signal: AbortSignal): void {
    this.#ensureParts();
    this.effect(() => { void this.label; void this.hint; void this.error; void this.required; void this.orientation; void this.disabled; this.#sync(); });
    const mo = new MutationObserver(() => this.#sync());
    mo.observe(this, { childList: true }); signal.addEventListener('abort', () => mo.disconnect(), { once: true });
  }
  protected override teardown(): void { this.#watchedTags.clear(); this.#upgraded = new WeakSet(); }
  protected override drivable(): DrivableSpec<JsonObject> {
    return {
      kind: 'field', key: () => this.dataset['key'] ?? this.id, label: () => this.label.trim() || 'field',
      state: () => ({ label: this.label, hint: this.hint, error: this.error, required: this.required,
        orientation: this.orientation, disabled: this.disabled, invalid: this.error.trim().length > 0 }),
      commands: [],
    };
  }
}

export const defineField = (): typeof ImpField => defineComponent(IMP_FIELD_TAG, ImpField);
defineField();
