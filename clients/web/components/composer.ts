// <imp-composer> — Multi-line auto-growing reply composer with drafts, @// combobox & attachments (clients/web/SPEC.md).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { attachFloating } from '../core/floating';
import { isElementInert, registerEscapePreemptor } from '../core/focus';
import { formatBytes } from '../core/format';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type Signal, effect, signal } from '../core/reactive';
import { defineIcon } from './icon';
import {
  type OmniboxTarget, type OmniboxTrigger, type TriggerMatch, emitImp, hidePopoverSafe, installComposerFocusRestoreGuard, isImeComposing, loadTargetDraft,
  makeEl, makeIcon, matchTrigger, prefersEnterNewline, resolveEnterKeyAction, resolveEnterKeyHint, saveTargetDraft,
  scoreFuzzyQuery, setComboboxAria, showPopoverSafe, syncAutoGrow, syncTargetPill, upgradeProps, watchEnterNewline,
} from './omnibox';
import { attachSendFocusGuard, deleteTextareaRange, matchTokenBackspaceRange, settleComposerFocusAfterSend } from './omnibox_helpers';

export type ComposerTarget = OmniboxTarget;
export type ComposerSubmitKey = 'enter' | 'mod-enter';
export interface ComposerMention {
  readonly id: string; readonly label: string; readonly description?: string; readonly trigger?: '@' | '/';
  readonly insertText?: string; readonly icon?: string; readonly keywords?: readonly string[];
}
export interface ComposerAttachment {
  readonly id: string; readonly name: string; readonly size: number; readonly type: string; readonly file?: File;
}

const DRAFTS_KEY = 'imp.composer.drafts.v2', DEFAULT_PLACEHOLDER = 'Write a reply…';
const DEFAULT_MAX_BYTES = 10 * 1024 * 1024, MAX_HEIGHT_PX = 200;
const TRIGGERS = new Set<OmniboxTrigger>(['@', '/']);
let compUid = 0, attUid = 0;

function matchesAccept(file: { readonly name: string; readonly type: string }, spec: string): boolean {
  const rules = spec.split(',').map((s) => s.trim().toLowerCase()).filter(Boolean);
  if (!rules.length) return true;
  const mime = file.type.toLowerCase(), name = file.name.toLowerCase();
  return rules.some((r) => r.startsWith('.') ? name.endsWith(r) : r.endsWith('/*') ? mime.startsWith(r.slice(0, -1)) : mime === r);
}

export class ImpComposer extends HTMLElement {
  static readonly observedAttributes = ['value', 'placeholder', 'loading', 'disabled', 'accept', 'max-bytes', 'submit-key'] as const;
  private readonly _uid = ++compUid; private readonly _popOpen: Signal<boolean> = signal(false);
  private _scope = ''; private _value = ''; private _explicit = false; private _dismissed: string | null = null;
  private _target: ComposerTarget | null = null; private _mentions: readonly ComposerMention[] = [];
  private _attachments: readonly ComposerAttachment[] = []; private _matches: ComposerMention[] = []; private _match: TriggerMatch | null = null;
  private _activeIdx = -1; private _composing = false; private _dragDepth = 0;
  private _ac: AbortController | null = null; private _floatAc: AbortController | null = null; private _drivable: DrivableHandle | null = null;
  private _box: HTMLDivElement | null = null; private _pill: HTMLSpanElement | null = null; private _pillTxt: HTMLSpanElement | null = null;
  private _pillClr: HTMLButtonElement | null = null; private _input: HTMLTextAreaElement | null = null; private _chips: HTMLDivElement | null = null;
  private _notice: HTMLDivElement | null = null; private _fileIn: HTMLInputElement | null = null; private _attachBtn: HTMLButtonElement | null = null;
  private _sendBtn: HTMLButtonElement | null = null; private _popup: HTMLDivElement | null = null;

  get value(): string { return this._value; }
  set value(v: string) { this._explicit = true; this._setValue(typeof v === 'string' ? v : '', false, true); }
  get placeholder(): string { return this.getAttribute('placeholder') ?? DEFAULT_PLACEHOLDER; }
  set placeholder(v: string) { if (v) this.setAttribute('placeholder', v); else this.removeAttribute('placeholder'); }
  get target(): ComposerTarget | null { return this._target; }
  set target(next: ComposerTarget | null) {
    const pId = this._target?.id ?? '', nId = next?.id ?? '';
    if (pId !== nId && this._ac) saveTargetDraft(DRAFTS_KEY, `${this._scope}:${pId}`, this._value);
    this._target = next ? { ...next } : null; this._syncTarget();
    if (pId !== nId && this._ac) { this._closePopup(); this._dismissed = null; this._setValue(loadTargetDraft(DRAFTS_KEY, `${this._scope}:${nId}`), false, false); }
    this._drivable?.bumpEpoch();
  }
  get mentions(): readonly ComposerMention[] { return this._mentions; }
  set mentions(v: readonly ComposerMention[]) { this._mentions = Array.isArray(v) ? v : []; if (this._ac) this._evalTrigger(); }
  get attachments(): readonly ComposerAttachment[] { return this._attachments; }
  set attachments(v: readonly ComposerAttachment[]) { this._attachments = Array.isArray(v) ? v.map((a) => ({ ...a })) : []; this._renderChips(); this._syncState(); this._drivable?.bumpEpoch(); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', Boolean(v)); }
  get accept(): string { return this.getAttribute('accept') ?? ''; }
  set accept(v: string) { if (v) this.setAttribute('accept', v); else this.removeAttribute('accept'); }
  get maxBytes(): number { const n = Number(this.getAttribute('max-bytes')); return Number.isFinite(n) && n > 0 ? Math.trunc(n) : DEFAULT_MAX_BYTES; }
  set maxBytes(v: number) { if (Number.isFinite(v) && v > 0) this.setAttribute('max-bytes', String(Math.trunc(v))); else this.removeAttribute('max-bytes'); }
  get submitKey(): ComposerSubmitKey { return this.getAttribute('submit-key') === 'mod-enter' ? 'mod-enter' : 'enter'; }
  set submitKey(v: ComposerSubmitKey) { this.setAttribute('submit-key', v === 'mod-enter' ? 'mod-enter' : 'enter'); }
  get inputElement(): HTMLTextAreaElement | null { return this._input; }
  override focus(options?: FocusOptions): void { this._input?.focus(options); }

  addFiles(files: Iterable<File>): number {
    if (this.disabled || this.loading) return 0;
    const added: ComposerAttachment[] = [], max = this.maxBytes, acc = this.accept;
    let err = '';
    for (const f of files) {
      const bad = acc && !matchesAccept(f, acc) ? 'type' : f.size > max ? 'size' : null;
      if (bad) {
        err = bad === 'type' ? `${f.name} is not an accepted file type (${acc}).` : `${f.name} (${formatBytes(f.size)}) exceeds the ${formatBytes(max)} limit.`;
        emitImp(this, 'imp-action', { id: 'attachment-reject', reason: bad, name: f.name, size: f.size, type: f.type, maxBytes: max });
      } else added.push({ id: `att-${++attUid}`, name: f.name, size: f.size, type: f.type || 'application/octet-stream', file: f });
    }
    this._setNotice(err);
    if (added.length) { this._attachments = [...this._attachments, ...added]; this._renderChips(); this._syncState(); this._emitChange(); this._drivable?.bumpEpoch(); }
    return added.length;
  }
  removeAttachment(id: string, handoffFocus = false): boolean {
    const idx = this._attachments.findIndex((a) => a.id === id); if (idx < 0) return false;
    this._attachments = this._attachments.filter((a) => a.id !== id); this._renderChips(); this._syncState();
    if (handoffFocus) { const bs = this._chips?.querySelectorAll<HTMLButtonElement>('button[data-part="chip-remove"]'); (bs?.length ? bs[Math.min(idx, bs.length - 1)] : this._input)?.focus({ preventScroll: true }); }
    this._emitChange(); this._drivable?.bumpEpoch(); return true;
  }
  submit(): boolean {
    if (this.loading || this.disabled || (!this._value.trim() && !this._attachments.length)) return false;
    const wasFocused = this._input !== null && this.ownerDocument.activeElement === this._input; this._closePopup();
    const ok = emitImp(this, 'imp-action', { id: 'submit', value: this._value, target: this._target, attachments: [...this._attachments] }, true);
    if (ok) { this._attachments = []; this._renderChips(); this._setNotice(''); this._setValue('', false, true); settleComposerFocusAfterSend(this._input, this._sendBtn, wasFocused); }
    this._drivable?.bumpEpoch(); return ok;
  }
  clear(): void { this._closePopup(); this._attachments = []; this._renderChips(); this._setNotice(''); this._setValue('', true, true); this._emitChange(); }

  connectedCallback(): void {
    defineIcon(); installComposerFocusRestoreGuard();
    const initAttr = this.getAttribute('value');
    if (!this._scope) this._scope = this.getAttribute('id') || 'default';
    upgradeProps(this, ['placeholder', 'loading', 'disabled', 'accept', 'maxBytes', 'submitKey', 'target', 'mentions', 'attachments', 'value']);
    if (!this.id) this.id = `imp-composer-${this._uid}`;
    this._ac?.abort();
    const ac = (this._ac = new AbortController()), cmd = { door: 'two-way', capabilities: ['ui.select'], expose: { omnibox: false } } as const;
    this._ensureDom(ac.signal);
    if (!this._explicit) this._value = initAttr ?? loadTargetDraft(DRAFTS_KEY, `${this._scope}:${this._target?.id ?? ''}`);
    this._syncTarget(); this._syncInput(); this._renderChips(); this._syncState();
    this._drivable = attachDrivable(this, {
      kind: 'composer', label: () => this.getAttribute('aria-label') ?? this.placeholder,
      state: () => ({ value: this._value, target: this._target ? { id: this._target.id, label: this._target.label, clearable: this._target.clearable !== false } : null,
        attachmentCount: this._attachments.length, attachments: this._attachments.map((a) => ({ id: a.id, name: a.name, size: a.size, type: a.type })),
        loading: this.loading, disabled: this.disabled, popupOpen: this._popOpen.peek() }),
      commands: [
        { ...cmd, id: 'composer.set_value', title: 'Set composer text', description: 'Sets the draft text in the composer.',
          argsSchema: { type: 'object', additionalProperties: false, required: ['value'], properties: { value: { type: 'string' } } },
          run: (a: { readonly value?: unknown }) => { const p = this._value; this._setValue(typeof a.value === 'string' ? a.value : '', true, true); return { value: this._value, undo: () => this._setValue(p, true, true) }; } },
        { ...cmd, id: 'composer.submit', title: 'Submit composer', description: 'Submits the current draft and attachments.', run: () => ({ value: this.submit() }) },
        { ...cmd, id: 'composer.remove_attachment', title: 'Remove attachment', description: 'Removes an attached file by id.',
          argsSchema: { type: 'object', additionalProperties: false, required: ['id'], properties: { id: { type: 'string' } } },
          run: (a: { readonly id?: unknown }) => { const p = this._attachments, ok = typeof a.id === 'string' && this.removeAttachment(a.id, false); return { value: ok, undo: () => { if (ok) this.attachments = p; } }; } },
        { ...cmd, id: 'composer.clear', title: 'Clear composer', description: 'Clears composer text and attachments.',
          run: () => { const pv = this._value, pa = this._attachments; this.clear(); return { value: true, undo: () => { this._attachments = pa; this._renderChips(); this._setValue(pv, true, true); } }; } },
      ],
    }, { signal: ac.signal });
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { this._closePopup(); this._ac?.abort(); this._ac = null; this._drivable = null; this._dragDepth = 0; }
  attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
    if (oldVal === newVal || !this._ac) return;
    if (name === 'value') this._setValue(newVal ?? '', false, true);
    else if (name === 'placeholder' || name === 'submit-key') this._syncInput();
    else if (name === 'accept' && this._fileIn) this._fileIn.accept = this.accept;
    else this._syncState();
    this._drivable?.bumpEpoch();
  }

  private _ensureDom(sig: AbortSignal): void {
    const doc = this.ownerDocument, popId = `imp-composer-pop-${this._uid}`;
    if (!this._box) {
      const box = makeEl(doc, 'div', 'imp-composer-box', 'box'), pill = Object.assign(makeEl(doc, 'span', 'imp-composer-target', 'target'), { hidden: true });
      const pTxt = makeEl(doc, 'span', 'imp-composer-target-label'), pClr = Object.assign(makeEl(doc, 'button', 'imp-composer-icon-btn', 'target-clear'), { type: 'button' as const });
      box.dataset['impChrome'] = ''; pClr.appendChild(makeIcon(doc, 'x')); pill.append(pTxt, pClr);
      const ta = Object.assign(makeEl(doc, 'textarea', 'imp-composer-input', 'input'), { rows: 2 }); setComboboxAria(ta, popId);
      const chips = Object.assign(makeEl(doc, 'div', 'imp-composer-chips', 'attachments'), { hidden: true }), notice = Object.assign(makeEl(doc, 'div', 'imp-composer-notice', 'notice'), { hidden: true });
      chips.setAttribute('role', 'list'); chips.setAttribute('aria-label', 'Attachments'); notice.setAttribute('role', 'status'); notice.setAttribute('aria-live', 'polite');
      const foot = makeEl(doc, 'div', 'imp-composer-footer', 'footer'), fileIn = Object.assign(makeEl(doc, 'input', '', 'file-input'), { type: 'file', multiple: true, hidden: true, tabIndex: -1 });
      const attBtn = Object.assign(makeEl(doc, 'button', 'imp-composer-icon-btn', 'attach'), { type: 'button' as const }), send = Object.assign(makeEl(doc, 'button', 'imp-composer-send', 'submit'), { type: 'button' as const });
      attBtn.setAttribute('aria-label', 'Attach files'); attBtn.appendChild(makeIcon(doc, 'plus')); send.setAttribute('aria-label', 'Send'); send.appendChild(makeIcon(doc, 'arrow-up'));
      foot.append(fileIn, attBtn, send); box.append(pill, ta, chips, notice, foot);
      const pop = Object.assign(makeEl(doc, 'div', 'imp-composer-popup', 'popup'), { id: popId, hidden: true }); pop.dataset['impChrome'] = '';
      pop.setAttribute('popover', 'manual'); pop.setAttribute('role', 'listbox'); pop.setAttribute('aria-label', 'Suggestions');
      Object.assign(this, { _box: box, _pill: pill, _pillTxt: pTxt, _pillClr: pClr, _input: ta, _chips: chips, _notice: notice, _fileIn: fileIn, _attachBtn: attBtn, _sendBtn: send, _popup: pop });
      this.append(box, pop);
    }
    this._popup!.setAttribute('data-anchor-owner', this.id); this._fileIn!.accept = this.accept;
    presence(this._popup!, this._popOpen, { keepAlive: true, effect, signal: sig, onExited: () => { if (!this._popOpen.peek()) hidePopoverSafe(this._popup); } });
    registerEscapePreemptor(() => !this._composing && !isElementInert(this) && this._popOpen.peek() && (this._dismissPopup(), true), sig);
    attachPress(this._pillClr!, { signal: sig, onPress: () => this._clearTarget() });
    attachPress(this._attachBtn!, { signal: sig, onPress: () => { if (!this.disabled && !this.loading) this._fileIn?.click(); } });
    const takeFocus = attachSendFocusGuard(this._sendBtn!, () => this._input, sig); attachPress(this._sendBtn!, { signal: sig, onPress: (ev) => { const keep = takeFocus() && ev.modality !== 'virtual'; if (this.submit()) settleComposerFocusAfterSend(this._input, this._sendBtn, keep); } });
    const ta = this._input!, box = this._box!, pop = this._popup!, hasFiles = (ev: DragEvent): boolean => Array.from(ev.dataTransfer?.types ?? []).includes('Files');
    const rowIdx = (ev: Event): number => Number((ev.target as Element | null)?.closest<HTMLElement>('[data-index]')?.dataset['index'] ?? -1);
    ta.addEventListener('compositionstart', () => { this._composing = true; }, { signal: sig });
    ta.addEventListener('compositionend', () => { this._composing = false; this._evalTrigger(); }, { signal: sig });
    ta.addEventListener('beforeinput', (ev: InputEvent) => { if (ev.inputType === 'deleteContentBackward' && ev.cancelable && !ev.defaultPrevented && !this._composing && !ev.isComposing) this._deleteToken(ev); }, { signal: sig });
    ta.addEventListener('input', () => { this._dismissed = null; this._setValue(ta.value, true, true); }, { signal: sig });
    ta.addEventListener('keydown', (ev: KeyboardEvent) => this._onKeyDown(ev), { signal: sig });
    ta.addEventListener('focus', () => this._syncEnterHint(), { signal: sig });
    watchEnterNewline(doc.defaultView, () => this._syncEnterHint(), sig);
    ta.addEventListener('paste', (ev: ClipboardEvent) => { const fs = Array.from(ev.clipboardData?.files ?? []); if (fs.length) { ev.preventDefault(); this.addFiles(fs); } }, { signal: sig });
    this._fileIn!.addEventListener('change', () => { const fs = Array.from(this._fileIn?.files ?? []); if (fs.length) this.addFiles(fs); if (this._fileIn) this._fileIn.value = ''; }, { signal: sig });
    this._chips!.addEventListener('click', (ev: MouseEvent) => {
      const id = (ev.target as Element | null)?.closest<HTMLButtonElement>('button[data-part="chip-remove"]')?.closest<HTMLElement>('[data-id]')?.dataset['id'];
      if (id && !this.disabled && !this.loading) this.removeAttachment(id, true);
    }, { signal: sig });
    box.addEventListener('dragenter', (ev: DragEvent) => { if (hasFiles(ev) && !this.disabled) { ev.preventDefault(); this._dragDepth++; this.toggleAttribute('data-drop-active', true); } }, { signal: sig });
    box.addEventListener('dragover', (ev: DragEvent) => { if (hasFiles(ev) && !this.disabled) ev.preventDefault(); }, { signal: sig });
    box.addEventListener('dragleave', () => { if (this._dragDepth > 0 && --this._dragDepth === 0) this.removeAttribute('data-drop-active'); }, { signal: sig });
    box.addEventListener('drop', (ev: DragEvent) => { this._dragDepth = 0; this.removeAttribute('data-drop-active'); const fs = Array.from(ev.dataTransfer?.files ?? []); if (fs.length && !this.disabled) { ev.preventDefault(); this.addFiles(fs); } }, { signal: sig });
    pop.addEventListener('pointerdown', (ev: PointerEvent) => ev.preventDefault(), { signal: sig });
    pop.addEventListener('pointerover', (ev: PointerEvent) => { const i = rowIdx(ev); if (i >= 0 && i < this._matches.length && i !== this._activeIdx) { this._activeIdx = i; this._renderPopup(); } }, { signal: sig });
    pop.addEventListener('click', (ev: MouseEvent) => { const hit = this._matches[rowIdx(ev)]; if (hit) this._pickMention(hit); }, { signal: sig });
    doc.addEventListener('pointerdown', (ev: PointerEvent) => { if (this._popOpen.peek() && !this.contains(ev.target as Node | null) && !(ev.target instanceof Element && ev.target.closest('[data-imp-preserve-overlays]'))) this._dismissPopup(); }, { capture: true, signal: sig });
  }

  private _syncTarget(): void { syncTargetPill(this._pill, this._pillTxt, this._pillClr, this._target); }
  private _clearTarget(): void {
    const t = this._target; if (!t || t.clearable === false || this.disabled) return;
    if (emitImp(this, 'imp-action', { id: 'clear-target', itemKey: t.id, target: t }, true)) this.target = null;
    this._input?.focus({ preventScroll: true });
  }
  private _enterNewline(): boolean { return this.submitKey === 'mod-enter' || prefersEnterNewline(this.ownerDocument?.defaultView); }
  private _syncEnterHint(): void { this._input?.setAttribute('enterkeyhint', resolveEnterKeyHint({ enterNewline: this._enterNewline() })); }
  private _syncInput(): void {
    const ta = this._input; if (!ta) return;
    if (ta.value !== this._value) ta.value = this._value;
    ta.placeholder = this.placeholder; ta.setAttribute('aria-label', this.getAttribute('aria-label') ?? this.placeholder);
    this._syncEnterHint(); syncAutoGrow(ta, MAX_HEIGHT_PX);
  }
  private _syncState(): void {
    const busy = this.loading, off = this.disabled, ok = !busy && !off && (this._value.trim().length > 0 || this._attachments.length > 0);
    this._box?.setAttribute('aria-busy', String(busy));
    if (this._input) this._input.disabled = off;
    if (this._attachBtn) this._attachBtn.disabled = off || busy;
    if (this._pillClr) this._pillClr.disabled = off;
    for (const b of this._chips?.querySelectorAll<HTMLButtonElement>('button[data-part="chip-remove"]') ?? []) b.disabled = off || busy;
    if (this._sendBtn) { this._sendBtn.disabled = !ok; this._sendBtn.toggleAttribute('data-ready', ok); this._sendBtn.setAttribute('aria-busy', String(busy)); }
    if (off) this._closePopup();
  }
  private _setNotice(msg: string): void { if (this._notice) { this._notice.textContent = msg; this._notice.hidden = !msg; } }
  private _setValue(next: string, emit: boolean, persist: boolean): void {
    this._value = next; this._syncInput();
    if (persist && this._ac) saveTargetDraft(DRAFTS_KEY, `${this._scope}:${this._target?.id ?? ''}`, next);
    this._evalTrigger(); this._syncState(); this._drivable?.bumpEpoch(); if (emit) emitImp(this, 'imp-input', { value: next });
  }
  private _emitChange(): void { emitImp(this, 'imp-change', { value: this._value, attachments: [...this._attachments] }); }
  private _renderChips(): void {
    const wrap = this._chips, doc = this.ownerDocument; if (!wrap) return;
    wrap.hidden = !this._attachments.length;
    wrap.replaceChildren(...this._attachments.map((a) => {
      const chip = makeEl(doc, 'span', 'imp-composer-chip', 'chip'), rm = Object.assign(makeEl(doc, 'button', 'imp-composer-chip-rm', 'chip-remove'), { type: 'button' as const, disabled: this.disabled || this.loading });
      chip.dataset['id'] = a.id; chip.setAttribute('role', 'listitem'); rm.setAttribute('aria-label', `Remove ${a.name}`); rm.appendChild(makeIcon(doc, 'x'));
      chip.append(makeEl(doc, 'span', 'imp-composer-chip-name', undefined, a.name), makeEl(doc, 'span', 'imp-composer-chip-size', undefined, formatBytes(a.size)), rm);
      return chip;
    }));
  }
  private _evalTrigger(): void {
    if (!this._input || this._composing || this.disabled || !this._mentions.length) { this._closePopup(); return; }
    const m = matchTrigger(this._value, this._input.selectionStart ?? this._value.length, TRIGGERS, true);
    if (!m || `${m.start}:${m.trigger}:${m.query}` === this._dismissed) { this._closePopup(); return; }
    const scored: { m: ComposerMention; s: number }[] = [];
    for (const c of this._mentions) if ((c.trigger ?? '@') === m.trigger) { const s = scoreFuzzyQuery(m.query, c); if (s !== null) scored.push({ m: c, s }); }
    scored.sort((a, b) => b.s - a.s || a.m.label.localeCompare(b.m.label));
    if (!scored.length) { this._closePopup(); return; }
    this._match = m; this._matches = scored.slice(0, 24).map((x) => x.m); this._activeIdx = 0; this._openPopup(); this._renderPopup();
  }
  private _openPopup(): void {
    const pop = this._popup, box = this._box; if (!pop || !box || this._popOpen.peek()) return;
    pop.hidden = false; showPopoverSafe(pop); this._popOpen.value = true; this._input?.setAttribute('aria-expanded', 'true');
    this._floatAc?.abort(); this._floatAc = new AbortController();
    attachFloating(box, pop, { placement: 'top-start', offset: 6, flip: true, shift: true, matchWidth: true, signal: this._floatAc.signal });
  }
  private _dismissPopup(): void { if (this._match) this._dismissed = `${this._match.start}:${this._match.trigger}:${this._match.query}`; this._closePopup(); }
  private _closePopup(): void {
    this._floatAc?.abort(); this._floatAc = null; this._match = null; this._matches = []; this._activeIdx = -1;
    this._input?.setAttribute('aria-expanded', 'false'); this._input?.removeAttribute('aria-activedescendant');
    if (this._popOpen.peek()) { this._popOpen.value = false; hidePopoverSafe(this._popup); }
    if (this._popup) this._popup.hidden = true;
  }
  private _renderPopup(): void {
    const pop = this._popup, doc = this.ownerDocument; if (!pop) return;
    pop.replaceChildren(...this._matches.map((m, i) => {
      const opt = Object.assign(makeEl(doc, 'div', 'imp-composer-opt', 'option'), { id: `imp-composer-opt-${this._uid}-${i}` }), act = i === this._activeIdx;
      opt.dataset['index'] = String(i); opt.setAttribute('role', 'option'); opt.setAttribute('aria-selected', String(act)); opt.toggleAttribute('data-active', act);
      opt.appendChild(makeEl(doc, 'span', 'imp-composer-opt-label', undefined, `${m.trigger ?? '@'}${m.label}`));
      if (m.description) opt.appendChild(makeEl(doc, 'span', 'imp-composer-opt-desc', undefined, m.description));
      return opt;
    }));
    const active = this._activeIdx >= 0 ? pop.children[this._activeIdx] as HTMLElement | undefined : undefined;
    if (active) { this._input?.setAttribute('aria-activedescendant', active.id); active.scrollIntoView?.({ block: 'nearest' }); }
  }
  private _pickMention(m: ComposerMention): void {
    const tr = this._match, ta = this._input; if (!tr) return;
    const ins = `${m.insertText ?? `${m.trigger ?? '@'}${m.label}`} `, pos = tr.start + ins.length;
    this._closePopup(); this._setValue(`${this._value.slice(0, tr.start)}${ins}${this._value.slice(tr.end)}`, true, true);
    if (ta) { ta.focus({ preventScroll: true }); ta.setSelectionRange(pos, pos); }
    emitImp(this, 'imp-select', { keys: [m.id], item: m });
  }
  private _deleteToken(ev: Event): boolean {
    const ta = this._input, del = ta && !this.disabled ? matchTokenBackspaceRange(ta.value, ta.selectionStart ?? 0, ta.selectionEnd ?? 0, TRIGGERS, true) : null;
    if (!ta || !del) return false;
    ev.preventDefault(); this._dismissed = null;
    if (!deleteTextareaRange(ta, del.start, del.end) || this._value !== ta.value) this._setValue(ta.value, true, true);
    return true;
  }
  private _onKeyDown(ev: KeyboardEvent): void {
    if (isImeComposing(ev, this._composing)) return;
    const n = this._popOpen.peek() ? this._matches.length : 0, mod = ev.metaKey || ev.ctrlKey, plain = !mod && !ev.altKey;
    if (n && plain && !ev.shiftKey) {
      const jmp = ev.key === 'ArrowDown' ? (this._activeIdx + 1) % n : ev.key === 'ArrowUp' ? (this._activeIdx - 1 + n) % n : ev.key === 'Home' ? 0 : ev.key === 'End' ? n - 1 : -1;
      if (jmp >= 0) { ev.preventDefault(); this._activeIdx = jmp; this._renderPopup(); return; }
      if (ev.key === 'Enter' || ev.key === 'Tab') { ev.preventDefault(); const h = this._matches[this._activeIdx]; if (h) this._pickMention(h); return; }
      if (ev.key === 'Escape') { ev.preventDefault(); ev.stopPropagation(); this._dismissPopup(); return; }
    }
    if (ev.key === 'Backspace' && plain && !ev.shiftKey && !ev.defaultPrevented && this._deleteToken(ev)) return;
    if (resolveEnterKeyAction(ev, { enterNewline: this._enterNewline(), composing: this._composing }) === 'submit') { ev.preventDefault(); this.submit(); }
  }
}

export function defineComposer(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-composer')) customElements.define('imp-composer', ImpComposer);
}
defineComposer();
