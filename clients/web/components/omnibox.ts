// <imp-omnibox> — 0ms unified contextual prompt & Top-Layer virtualized combobox (clients/web/SPEC.md).
import { type CommandContext, type CommandSpec, type Dispatcher, defaultDispatcher } from '../core/dispatch';
import type { DoorClass } from '../core/doors';
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { attachFloating } from '../core/floating';
import { getActiveModalRoot, isEditableElement, isElementInert, pushFocusScope, registerEscapePreemptor, setFocusRestoreGuard } from '../core/focus';
import { DEFAULT_CHORD_TIMEOUT_MS, type KeyEngine, detectPlatform, eventToStroke, getPresetBindings } from '../core/key';
import { presence } from '../core/motion';
import { DISMISS_KEYBOARD_ON_SEND_MEDIA, ENTER_NEWLINE_MEDIA, PAGE_SEARCH_HOST_ATTR, SUPPRESS_AUTO_FOCUS_MEDIA, type EnterKeyAction, type EnterKeyEventLike, type MediaQueryViewLike, type OmniboxIngestState, type OmniboxMode, type OmniboxRankedRow, type OmniboxTrigger, type OmniboxTriggerMatch, type PageSearchHostHandler, type PageSearchItem, type PageSearchOpenRequest, type PageSearchQuery, type PageSearchSource, type PageSearchTag, attachOmniboxPlaceholder, attachSendFocusGuard, buildOmniboxFilterBar, clearOmniboxPersistence, emitImp, findPageSearch, flushTargetDrafts, getOmniboxFrecency, groupAndCapOmniboxResults, hasPageSearchHost, hidePopoverSafe, ingestOmniboxItems, isImeComposing, isOmniboxCommandText, keepStickyDismiss, loadTargetDraft, makeEl, makeIcon, matchOmniboxTokenDelete, matchOmniboxTrigger, mergeAsyncOmniboxRows, omniboxDedupKey, parseOmniboxMode, parsePageSearchQuery, pickInitialOmniboxIndex, prefersEnterNewline, recordOmniboxFrecency, registerPageSearch, registerPageSearchHost, renderOmniboxOptionRow, requestPageSearch, resolveEnterKeyAction, resolveEnterKeyHint, resolveOmniboxEmptyText, resolveOmniboxFilterSwitch, resolveOmniboxInlineInsert, resolveOmniboxTabFill, saveTargetDraft, scoreFuzzyQuery, scrollSelectionIntoView, setComboboxAria, setOmniboxPersistenceHost, settleComposerFocusAfterSend, shouldDismissKeyboardOnSend, shouldSuppressAutoFocus, showPopoverSafe, snapshotOmniboxFrecency, syncAutoGrow, syncOmniboxActionButton, syncOmniboxActiveFilterBar, syncOmniboxFilterChips, syncOmniboxGroupHeader, syncOmniboxModeChrome, syncSearchTagHighlights, syncTargetPill, upgradeProps, watchEnterNewline } from './omnibox_helpers';
import { type OmniboxInputElement, type OmniboxMarkdownController, attachOmniboxMarkdownEditor } from './omnibox_markdown';
import { attachPress } from '../core/press';
import { type Signal, effect, signal } from '../core/reactive';
import type { UiState } from '../core/state';
import { type Virtualizer, createVirtualizer } from '../core/virtual';
import { defineBadge } from './badge';
import { defineIcon } from './icon';
import { defineKbd } from './kbd';

export type { EnterKeyAction, EnterKeyEventLike, MediaQueryViewLike, OmniboxInputElement, OmniboxMode, OmniboxTrigger, PageSearchHostHandler, PageSearchItem, PageSearchOpenRequest, PageSearchQuery, PageSearchSource, PageSearchTag };
export interface OmniboxTarget { readonly id: string; readonly label: string; readonly clearable?: boolean; }
export interface OmniboxItem {
  readonly id: string; readonly label: string; readonly description?: string; readonly category?: string; readonly icon?: string;
  readonly badge?: string; readonly keywords?: readonly string[]; readonly commandId?: string; readonly args?: Readonly<Record<string, unknown>>;
  readonly chords?: readonly string[]; readonly door?: DoorClass; readonly insertText?: string; readonly scoreBoost?: number;
  readonly updatedMs?: number; readonly disabled?: boolean; readonly tags?: readonly string[]; readonly replaceRange?: readonly [number, number];
  readonly tagToken?: string; readonly tagActive?: boolean; readonly preferPassive?: boolean; readonly onSelect?: () => void | Promise<void>;
}
export interface OmniboxProviderContext { readonly trigger: OmniboxTrigger; readonly query: string; readonly target: OmniboxTarget | null; readonly signal: AbortSignal; readonly rawQuery?: string; readonly caret?: number; readonly rangeOffset?: number; }
export interface OmniboxProvider { readonly id: string; readonly triggers?: readonly OmniboxTrigger[]; readonly triggerLabels?: Partial<Readonly<Record<OmniboxTrigger, string>>>; readonly pageSearch?: boolean; readonly query: (ctx: OmniboxProviderContext) => readonly OmniboxItem[] | Promise<readonly OmniboxItem[]>; }
export interface OmniboxHostBinding { readonly dispatcher?: Dispatcher; readonly keyEngine?: Pick<KeyEngine, 'chordsFor'> | null; readonly state?: Pick<UiState, 'local'> | null; readonly now?: () => number; readonly signal?: AbortSignal; }
export interface FuzzyCandidate { readonly id: string; readonly label: string; readonly description?: string; readonly category?: string; readonly keywords?: readonly string[]; readonly scoreBoost?: number; }
export type TriggerMatch = OmniboxTriggerMatch;
type RankedItem = OmniboxRankedRow<OmniboxItem>;

const DEFAULT_PLACEHOLDER = 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @';
const DRAFTS_KEY = 'imp.omnibox.drafts.v2';
const ROW_PX = 48;
const MAX_INPUT_PX = 168;
const liveBoxes = new Set<ImpOmnibox>();
let uidSeq = 0, focusCmdAc: AbortController | null = null, focusCmdDisp: Dispatcher | null = null;
let host = { dispatcher: defaultDispatcher as Dispatcher, keyEngine: null as Pick<KeyEngine, 'chordsFor'> | null, state: null as Pick<UiState, 'local'> | null, now: Date.now as () => number };

function primaryOmnibox(doc?: Document): ImpOmnibox | null {
  const d = doc ?? (liveBoxes.values().next().value as ImpOmnibox | undefined)?.ownerDocument, modal = d ? getActiveModalRoot(d) : null;
  for (const el of d?.querySelectorAll<ImpOmnibox>('imp-omnibox') ?? []) if (el.isConnected && !el.hidden && el.mode !== 'search' && (!modal || el.mode === 'modal' || modal.contains(el))) return el;
  return null;
}
function syncFocusCommand(): void {
  if (!liveBoxes.size) { focusCmdAc?.abort(); focusCmdAc = null; focusCmdDisp = null; return; }
  if (focusCmdAc && focusCmdDisp === host.dispatcher) return;
  focusCmdAc?.abort(); focusCmdDisp = host.dispatcher; focusCmdAc = new AbortController();
  if (!focusCmdDisp.resolveCommand('omnibox.focus', null)) focusCmdDisp.registerCommand(null, {
    id: 'omnibox.focus', title: 'Focus omnibox', description: 'Focuses the omnibox input in 0 ms.',
    door: 'read', capabilities: ['ui.navigate'], expose: { omnibox: false },
    run: () => { const box = primaryOmnibox(); box?.openAndFocus(); return Boolean(box); },
  }, focusCmdAc.signal);
}
export function bindOmniboxHost(opts: OmniboxHostBinding): () => void {
  const prev = { ...host };
  host = { dispatcher: opts.dispatcher ?? prev.dispatcher, keyEngine: opts.keyEngine !== undefined ? opts.keyEngine : prev.keyEngine,
    state: opts.state !== undefined ? opts.state : prev.state, now: opts.now ?? prev.now };
  setOmniboxPersistenceHost({ state: host.state, now: host.now });
  syncFocusCommand();
  let done = false;
  const restore = (): void => { if (!done) { done = true; host = prev; setOmniboxPersistenceHost({ state: host.state, now: host.now }); syncFocusCommand(); } };
  opts.signal?.addEventListener('abort', restore, { once: true });
  return restore;
}
export { DISMISS_KEYBOARD_ON_SEND_MEDIA, ENTER_NEWLINE_MEDIA, PAGE_SEARCH_HOST_ATTR, SUPPRESS_AUTO_FOCUS_MEDIA, clearOmniboxPersistence, emitImp, findPageSearch, flushTargetDrafts, getOmniboxFrecency, hasPageSearchHost, hidePopoverSafe, isImeComposing, loadTargetDraft, makeEl, makeIcon, prefersEnterNewline, recordOmniboxFrecency, registerPageSearch, registerPageSearchHost, requestPageSearch, resolveEnterKeyAction, resolveEnterKeyHint, saveTargetDraft, scoreFuzzyQuery, setComboboxAria, shouldDismissKeyboardOnSend, shouldSuppressAutoFocus, showPopoverSafe, syncAutoGrow, syncTargetPill, upgradeProps, watchEnterNewline };
/** Prevents overlay close focus-restore from re-focusing editable/composer controls on mobile/coarse viewports. */
export const installComposerFocusRestoreGuard = (): void => {
  setFocusRestoreGuard((el) => shouldSuppressAutoFocus(el.ownerDocument?.defaultView) && (isEditableElement(el) || Boolean(el.closest?.('imp-omnibox, imp-composer'))));
};
export const matchTrigger = (text: string, caret: number, allowed: ReadonlySet<OmniboxTrigger>, inlineSlash = false): TriggerMatch | null => matchOmniboxTrigger(text, caret, allowed, inlineSlash);
export const isOmniboxFocusStroke = (stroke: string, mac = detectPlatform() === 'mac'): boolean => stroke === (mac ? 'Shift+Meta+p' : 'Ctrl+Shift+p');
const PRESET_CHORDS: ReadonlyMap<string, readonly string[]> = (() => {
  const m = new Map<string, string[]>(); for (const b of getPresetBindings('minimal')) if (b.command) m.set(b.command, [...(m.get(b.command) ?? []), b.chord]); return m;
})();
const chordsOf = (it: OmniboxItem): readonly string[] => {
  if (it.commandId && host.keyEngine) return host.keyEngine.chordsFor(it.commandId);
  return it.chords?.length ? it.chords : (it.commandId ? (PRESET_CHORDS.get(it.commandId) ?? []) : []);
};
const cmdItem = (s: CommandSpec): OmniboxItem => ({ id: `cmd:${s.id}`, label: s.title, description: s.description, commandId: s.id, door: s.door,
  ...(s.category !== undefined ? { category: s.category } : {}), ...(s.icon !== undefined ? { icon: s.icon } : {}) });
const mKey = (m: TriggerMatch): string => `${m.trigger}\0${m.query}\0${m.start}`;

export class ImpOmnibox extends HTMLElement {
  static readonly observedAttributes = ['value', 'placeholder', 'mode', 'loading'] as const;
  private readonly _uid = ++uidSeq; private readonly _rows = new Map<string, HTMLDivElement>(); private readonly _hdrs = new Map<string, HTMLDivElement>();
  private readonly _popOpen: Signal<boolean> = signal(false); private readonly _modalOpen: Signal<boolean> = signal(false);
  private _scope = ''; private _value = ''; private _preCmd = ''; private _dismissed: string | null = null;
  private _target: OmniboxTarget | null = null; private _providers: readonly OmniboxProvider[] = [];
  private _results: RankedItem[] = []; private _match: TriggerMatch | null = null;
  private _activeIdx = -1; private _pendingAsync = 0; private _modKAt = -1e9; private _qSeq = 0; private _srchCaret = -1; private _composing = false; private _explicit = false; private _restoreFocus = true;
  private _ac: AbortController | null = null; private _qAc: AbortController | null = null; private _floatAc: AbortController | null = null; private _modalAc: AbortController | null = null;
  private _drivable: DrivableHandle | null = null; private _virt: Virtualizer | null = null; private _floatUp: (() => void) | null = null; private _md: OmniboxMarkdownController | null = null;
  private _frame: HTMLDivElement | null = null; private _bar: HTMLDivElement | null = null; private _pill: HTMLSpanElement | null = null;
  private _pillTxt: HTMLSpanElement | null = null; private _pillClr: HTMLButtonElement | null = null; private _input: OmniboxInputElement | null = null;
  private _sendBtn: HTMLButtonElement | null = null; private _popup: HTMLDivElement | null = null; private _filtersEl: HTMLDivElement | null = null;
  private _list: HTMLDivElement | null = null; private _spTop: HTMLDivElement | null = null; private _spBot: HTMLDivElement | null = null; private _emptyEl: HTMLDivElement | null = null; private _lastFocus: Element | null = null;

  // Exact 6-prop public surface (clients/web/SPEC.md): value, placeholder, target, providers, mode, loading.
  get value(): string { return this._value; }
  set value(v: string) { this._explicit = true; this._preCmd = ''; this._dismissed = null; this._setValue(typeof v === 'string' ? v : '', false, true); }
  get placeholder(): string { return this.getAttribute('placeholder') ?? (this._isSearch() ? 'Search this page\u2026' : DEFAULT_PLACEHOLDER); }
  set placeholder(v: string) { if (v) this.setAttribute('placeholder', v); else this.removeAttribute('placeholder'); }
  get target(): OmniboxTarget | null { return this._target; }
  set target(next: OmniboxTarget | null) {
    const norm = next && typeof next.id === 'string' && typeof next.label === 'string' ? { ...next } : null, pId = this._target?.id ?? '', nId = norm?.id ?? '';
    if (pId === nId && (this._target?.label ?? '') === (norm?.label ?? '') && (this._target?.clearable ?? true) === (norm?.clearable ?? true)) return;
    if (pId !== nId && this._ac && !this._isSearch()) saveTargetDraft(DRAFTS_KEY, `${this._scope}:${pId}`, this._isCmd(this._value) ? this._preCmd : this._value, { immediate: true });
    this._target = norm; this._dismissed = null; this._syncTarget();
    if (pId !== nId && this._ac && !this._isSearch()) {
      this._preCmd = '';
      const draft = loadTargetDraft(DRAFTS_KEY, `${this._scope}:${nId}`);
      if (draft !== this._value) this._setValue(draft, false, false);
      else if (this._match) this._evalTrigger();
    }
    this._drivable?.bumpEpoch();
  }
  get providers(): readonly OmniboxProvider[] { return this._providers; }
  set providers(v: readonly OmniboxProvider[]) { this._providers = Array.isArray(v) ? [...v] : []; this._syncFilterChips(); const s = this._isSearch(); if (this._ac && (this._match || (s && this._modalOpen.peek()))) this._evalTrigger(s || this._isPageOpen()); this._drivable?.bumpEpoch(); }
  get mode(): OmniboxMode { return parseOmniboxMode(this.getAttribute('mode')); }
  set mode(v: OmniboxMode) { this.setAttribute('mode', parseOmniboxMode(v)); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }
  get inputElement(): OmniboxInputElement | null { return this._input; }
  get popupOpen(): boolean { return this._popOpen.peek(); }
  override focus(opts?: FocusOptions): void { this.openAndFocus(opts); }
  openAndFocus(opts?: FocusOptions): void { if (!this._input) return; this._noteFocus(this.ownerDocument.activeElement); if (this._isOverlay()) this._setModal(true); this._input.focus({ preventScroll: opts?.preventScroll ?? true }); }
  openBrowse(trig: OmniboxTrigger = '?', query?: string): void {
    if (!this._input) return;
    this._dismissed = null;
    this.openAndFocus();
    if (this._isSearch()) return;
    if (query !== undefined || !this._value.startsWith(trig)) {
      if (!this._isCmd(this._value)) this._preCmd = this._value;
      const next = `${trig}${query ?? this._value.replace(/^[?>#/@ ]+/, '')}`;
      if (this._value !== next) this._setValue(next, true, false); else this._evalTrigger();
    } else this._evalTrigger();
    const end = this._value.length;
    this._input.setSelectionRange(end, end);
  }
  closeModal(restoreFocus = true): void { if (this._isPageQuery()) { this._restoreFocus = restoreFocus; this._clearStep(); } this._closePopup(); if (this._isOverlay()) this._setModal(false, restoreFocus); }

  connectedCallback(): void {
    defineIcon(); defineKbd(); defineBadge(); installComposerFocusRestoreGuard();
    const initAttr = this.getAttribute('value');
    if (!this._scope) this._scope = this.getAttribute('id') || 'default';
    upgradeProps(this, ['placeholder', 'mode', 'loading', 'providers', 'target', 'value']);
    if (!this.id) this.id = `imp-omnibox-${this._uid}`;
    this._ac?.abort();
    const ac = (this._ac = new AbortController());
    liveBoxes.add(this); syncFocusCommand(); this._ensureDom(ac.signal);
    if (!this._explicit) this._value = initAttr ?? (this._isSearch() ? '' : loadTargetDraft(DRAFTS_KEY, `${this._scope}:${this._target?.id ?? ''}`));
    this._syncMode(); this._syncTarget(); this._syncLoading(); this._syncInput(); this._bindGlobal(ac.signal);
    const cmd = { door: 'two-way', capabilities: ['ui.select'], expose: { omnibox: false } } as const;
    this._drivable = attachDrivable(this, {
      kind: 'omnibox', expose: 'direct', label: () => this.getAttribute('aria-label') ?? 'Omnibox',
      state: () => ({ value: this._value, placeholder: this.placeholder, mode: this.mode, open: this.mode === 'dock' || this._modalOpen.peek(),
        popupOpen: this._popOpen.peek(), loading: this.loading, targetId: this._target?.id ?? null, targetLabel: this._target?.label ?? null,
        resultCount: this._results.length, activeId: this._results[this._activeIdx]?.item.id ?? null }),
      commands: [
        { ...cmd, id: 'omnibox.set_value', title: 'Set omnibox text', description: 'Sets omnibox text and evaluates triggers.',
          argsSchema: { type: 'object', required: ['value'], properties: { value: { type: 'string' } }, additionalProperties: false },
          run: (a) => { const p = this._value; this._dismissed = null; this._setValue(typeof a['value'] === 'string' ? a['value'] : '', true, true); return { value: this._value, undo: () => this._setValue(p, true, true) }; } },
        { ...cmd, id: 'omnibox.submit', title: 'Submit omnibox', description: 'Submits current or supplied text to active target.',
          argsSchema: { type: 'object', properties: { value: { type: 'string' } }, additionalProperties: false },
          run: (a) => { if (typeof a['value'] === 'string') this._setValue(a['value'], false, true); return { value: this._submit() }; } },
        { ...cmd, id: 'omnibox.run_command', title: 'Run omnibox command', description: 'Runs a registered command or provider item by id.',
          argsSchema: { type: 'object', required: ['id'], properties: { id: { type: 'string' }, args: { type: 'object' } }, additionalProperties: false },
          run: async (a, ctx) => {
            const id = typeof a['id'] === 'string' ? a['id'] : '', args = a['args'] as Readonly<Record<string, unknown>> | undefined;
            const hit = this._results.find((r) => r.item.id === id || r.item.commandId === id)?.item;
            if (hit) return { value: hit.disabled ? false : await this._activate(hit, ctx, args) };
            const rt = this._respTarget(id); if (this._isSearch() || !host.dispatcher.resolveCommand(id, rt)) return { value: false };
            const r = await host.dispatcher.dispatch(id, args, { source: ctx.source, target: rt, manifest: ctx.manifest, signal: ctx.signal, ...(ctx.batchId ? { batchId: ctx.batchId } : {}) });
            if (r.ok) recordOmniboxFrecency(`cmd:${id}`);
            return { value: r.ok };
          } },
        { ...cmd, id: 'omnibox.clear', title: 'Clear omnibox', description: 'Closes suggestion list and clears text.',
          run: () => { const p = this._value; this._closePopup(); this._preCmd = ''; this._setValue('', true, true); return { value: true, undo: () => this._setValue(p, true, true) }; } },
      ],
    }, { signal: ac.signal });
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    flushTargetDrafts(DRAFTS_KEY); liveBoxes.delete(this); syncFocusCommand(); this._closePopup(); this._modalAc?.abort(); this._modalAc = null;
    hidePopoverSafe(this._frame); syncSearchTagHighlights(this._input, ''); this._modalOpen.value = false; this._ac?.abort(); this._ac = null; this._virt = null; this._drivable = null; this._lastFocus = null;
    for (const r of this._rows.values()) r.remove(); this._rows.clear();
    for (const h of this._hdrs.values()) h.remove(); this._hdrs.clear();
  }
  attributeChangedCallback(name: string, oldVal: string | null, newVal: string | null): void {
    if (oldVal === newVal || !this._ac) return;
    if (name === 'value') this._setValue(newVal ?? '', false, true); else if (name === 'placeholder') this._syncInput();
    else if (name === 'mode') this._syncMode(); else if (name === 'loading') this._syncLoading();
    this._drivable?.bumpEpoch();
  }

  private _isSearch(): boolean { return this.mode === 'search'; } private _isOverlay(): boolean { return this.mode !== 'dock'; }
  private _noteFocus(t: unknown): void { const d = this.ownerDocument; if (t instanceof Element && !this.contains(t) && t !== d.body && t !== d.documentElement && !isElementInert(t)) this._lastFocus = t; }
  private _respTarget(id?: string): Element { const t = this._lastFocus; return t && t.isConnected && ((this._modalOpen.peek() && this.mode === 'modal') || !isElementInert(t)) && (!id || host.dispatcher.resolveCommand(id, t)) ? t : this; }
  private _isCmd(s: string): boolean { return !this._isSearch() && isOmniboxCommandText(s, this._allowedTriggers()); } private _clrDismiss(v: string): void { this._dismissed = keepStickyDismiss(this._dismissed, v); }
  private _isPageQuery(s = this._value): boolean { return !this._isOverlay() && s.startsWith('?') && !s.includes('\n') && this._providers.some((p) => p.pageSearch); }
  private _isPageOpen(): boolean { return this._popOpen.peek() && this._isPageQuery(); }
  private _setPageAttr(on: boolean): void { const was = this.hasAttribute('data-page-search'); if (was === on) return; this.toggleAttribute('data-page-search', on); const rf = this._restoreFocus; this._restoreFocus = false; if (!on) emitImp(this, 'imp-close', { restoreFocus: rf }); }

  private _ensureDom(sig: AbortSignal): void {
    const doc = this.ownerDocument, listId = `imp-omnibox-list-${this._uid}`;
    if (!this._frame) {
      const frame = makeEl(doc, 'div', 'imp-omnibox-frame', 'frame'), bar = makeEl(doc, 'div', 'imp-omnibox-bar', 'bar');
      const pill = makeEl(doc, 'span', 'imp-omnibox-target', 'target'), pTxt = makeEl(doc, 'span', 'imp-omnibox-target-label', 'target-label');
      const pClr = Object.assign(makeEl(doc, 'button', 'imp-omnibox-target-clear', 'target-clear'), { type: 'button' as const });
      pill.hidden = true; pClr.appendChild(makeIcon(doc, 'x')); pill.append(pTxt, pClr);
      const actions = makeEl(doc, 'div', 'imp-omnibox-actions', 'actions'), inpEl = makeEl(doc, 'div', 'imp-omnibox-input', 'input');
      const md = attachOmniboxMarkdownEditor(inpEl, { allowQuote: () => !this._isOverlay() && (this._dismissed === '>' || !this._allowedTriggers().has('>')), isMac: () => detectPlatform() === 'mac', onChange: () => {}, onUserEdit: () => this._clrDismiss(this._input?.value ?? ''), matchTokenDelete: (r, text, caret) => matchOmniboxTokenDelete(r, text, caret, this._isSearch(), () => this._allowedTriggers(), this._isPageQuery(text), this._dismissed) });
      const inp = md.element; setComboboxAria(inp, listId);
      const send = Object.assign(makeEl(doc, 'button', 'imp-omnibox-send', 'send'), { type: 'button' as const }), spin = makeEl(doc, 'span', 'imp-omnibox-spinner');
      send.setAttribute('aria-label', 'Send'); spin.setAttribute('aria-hidden', 'true'); send.append(makeIcon(doc, 'arrow-up', 'md'), spin);
      actions.append(send); bar.append(pill, inp, attachOmniboxPlaceholder(inp), actions);
      const pop = Object.assign(makeEl(doc, 'div', 'imp-omnibox-popup', 'popup'), { hidden: true }), filtersEl = buildOmniboxFilterBar(doc); pop.setAttribute('popover', 'manual');
      const list = Object.assign(makeEl(doc, 'div', 'imp-omnibox-list', 'list'), { id: listId }); list.setAttribute('role', 'listbox'); list.setAttribute('aria-label', 'Suggestions');
      const spTop = makeEl(doc, 'div', 'imp-omnibox-spacer'), spBot = makeEl(doc, 'div', 'imp-omnibox-spacer');
      spTop.setAttribute('aria-hidden', 'true'); spBot.setAttribute('aria-hidden', 'true'); list.append(spTop, spBot);
      const empty = Object.assign(makeEl(doc, 'div', 'imp-omnibox-empty', 'empty', 'No matching commands'), { hidden: true }); pop.append(filtersEl, list, empty);
      frame.append(bar, pop);
      Object.assign(this, { _frame: frame, _bar: bar, _pill: pill, _pillTxt: pTxt, _pillClr: pClr, _md: md, _input: inp, _sendBtn: send, _popup: pop, _filtersEl: filtersEl, _list: list, _spTop: spTop, _spBot: spBot, _emptyEl: empty });
      this.replaceChildren(frame);
    }
    this._popup!.setAttribute('data-anchor-owner', this.id); this._frame!.setAttribute('data-anchor-owner', this.id);
    this._virt = createVirtualizer({ count: 0, estimateSize: ROW_PX, overscan: 4, signal: sig });
    presence(this._popup!, this._popOpen, { keepAlive: true, effect, signal: sig, onExited: () => { if (!this._popOpen.peek()) hidePopoverSafe(this._popup); } });
    const takeFocus = attachSendFocusGuard(this._sendBtn!, () => this._input, sig, () => !this._isOverlay() && !this._isPageOpen()); this._sendBtn!.addEventListener('click', (ev) => { if (this._isSearch() || this._isPageOpen()) { ev.preventDefault(); ev.stopPropagation(); } }, { signal: sig });
    attachPress(this._sendBtn!, { signal: sig, disabled: () => !this._isSearch() && !this._isPageOpen() && (this.loading || !this._canSend()), onPress: (ev) => { if (this._isPageOpen()) this.closeModal(true); else if (!this._isSearch()) this._submit(takeFocus() && ev.modality !== 'virtual'); else { if (this._value) { this._value = ''; this._preCmd = ''; this._syncInput(); this._syncSend(); emitImp(this, 'imp-input', { value: '' }); } this._setModal(false); } } });
    attachPress(this._pillClr!, { signal: sig, onPress: () => this._clearTarget() }); this._md?.bindSignal(sig);
    this._syncFilterChips();
    this._filtersEl!.addEventListener('click', (ev) => {
      const next = resolveOmniboxFilterSwitch(ev.target, this._match?.query ?? '');
      if (next === null) return;
      this._dismissed = null;
      this._setValue(next, true, false); this._input?.focus({ preventScroll: true }); this._input?.setSelectionRange(next.length, next.length);
    }, { signal: sig });
    const inp = this._input!, list = this._list!, rowIdx = (ev: Event): number => Number((ev.target as Element | null)?.closest<HTMLElement>('[data-index]')?.dataset['index'] ?? -1);
    inp.addEventListener('compositionstart', () => { this._composing = true; }, { signal: sig });
    inp.addEventListener('compositionend', () => { this._composing = false; this._evalTrigger(); }, { signal: sig });
    inp.addEventListener('input', () => {
      const val = inp.value; this._clrDismiss(val);
      const was = this._isCmd(this._value), now = this._isCmd(val);
      if (!was && now) this._preCmd = this._value; else if (!now) this._preCmd = '';
      this._setValue(val, true, true, undefined, true);
    }, { signal: sig });
    const onCaret = (): void => { if ((this._isSearch() || this._isPageOpen()) && (inp.selectionStart ?? -1) !== this._srchCaret) this._evalTrigger(); };
    inp.addEventListener('keydown', (ev) => this._onKeyDown(ev), { signal: sig });
    inp.addEventListener('keyup', (ev) => { if (ev.key === 'ArrowLeft' || ev.key === 'ArrowRight') onCaret(); }, { signal: sig });
    inp.addEventListener('click', onCaret, { signal: sig });
    inp.addEventListener('focus', () => this._syncSend(), { signal: sig });
    watchEnterNewline(doc.defaultView, () => this._syncSend(), sig);
    list.addEventListener('scroll', () => this._renderList(), { passive: true, signal: sig });
    this._popup!.addEventListener('pointerdown', (ev) => ev.preventDefault(), { signal: sig });
    list.addEventListener('pointerover', (ev) => { const i = rowIdx(ev); if (i >= 0 && i < this._results.length && !this._results[i]!.item.disabled && i !== this._activeIdx) { this._activeIdx = i; this._renderList(); } }, { signal: sig });
    list.addEventListener('click', (ev) => { const h = this._results[rowIdx(ev)]?.item; if (h && !h.disabled) void this._activate(h); }, { signal: sig });
  }
  private _bindGlobal(sig: AbortSignal): void {
    const doc = this.ownerDocument;
    const otherEsc = (): boolean => { const o = doc.activeElement?.closest?.('[data-imp-esc]'); return Boolean(o && !o.contains(this)); };
    registerEscapePreemptor(() => !this._composing && !isElementInert(this) && !otherEsc() && (this._isSearch() && this._modalOpen.peek() ? (this._setModal(false), true) : this._popOpen.peek() ? (this._dismissPopup(true), true) : doc.activeElement === this._input && this._value.length > 0 ? (this._clearStep(true), true) : false), sig);
    doc.addEventListener('focusin', (ev) => this._noteFocus(ev.target), { signal: sig }); doc.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.defaultPrevented || isImeComposing(ev, this._composing) || (ev.target as Element | null)?.closest?.('[data-focus-capture]:not([data-focus-capture="false"])')) return;
      if (ev.key === 'Escape' && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey && this._popOpen.peek() && !isElementInert(this) && !otherEsc()) {
        ev.preventDefault(); ev.stopPropagation(); if (this._isSearch()) this._setModal(false); else this._dismissPopup(true); return;
      }
      const stroke = eventToStroke(ev), mac = detectPlatform() === 'mac';
      if (!stroke) return;
      const live = host.keyEngine?.chordsFor('omnibox.focus');
      if ((!live || live.includes('Mod+Shift+p')) && isOmniboxFocusStroke(stroke, mac)) {
        this._modKAt = -1e9;
        if (primaryOmnibox(doc) === this) { ev.preventDefault(); if (!this._value) this.openBrowse('?'); else this.openAndFocus(); }
        return;
      }
      if ((!live || live.includes('Mod+p')) && stroke === (mac ? 'Meta+p' : 'Ctrl+p')) {
        this._modKAt = -1e9;
        if (primaryOmnibox(doc) === this) { ev.preventDefault(); if (this._value === '?' && this._popOpen.peek()) this._clearStep(); this._closePopup(); this.openAndFocus(); }
        return;
      }
      if ((!live || live.includes('Mod+k Mod+k')) && stroke === (mac ? 'Meta+k' : 'Ctrl+k') && primaryOmnibox(doc) === this) {
        const now = host.now(); ev.preventDefault();
        if (now - this._modKAt <= DEFAULT_CHORD_TIMEOUT_MS) { this._modKAt = -1e9; this.openAndFocus(); } else this._modKAt = now;
        return;
      }
      this._modKAt = -1e9;
    }, { signal: sig });
    doc.defaultView?.addEventListener('pagehide', () => flushTargetDrafts(DRAFTS_KEY), { signal: sig });
    doc.addEventListener('pointerdown', (ev: PointerEvent) => {
      const t = ev.target as Node | null; if (!t || this.contains(t) || (t instanceof Element && t.closest('[data-imp-preserve-overlays]'))) return;
      if (this._popOpen.peek()) this._dismissPopup();
      if (this._isOverlay() && this._modalOpen.peek()) this._setModal(false);
    }, { signal: sig });
  }

  private _syncMode(): void {
    const f = this._frame; if (!f) return;
    if (this._isOverlay()) { f.setAttribute('popover', 'manual'); if (!this._modalOpen.peek()) { f.hidden = true; this.removeAttribute('open'); } }
    else { this._modalAc?.abort(); this._modalAc = null; hidePopoverSafe(f); f.removeAttribute('popover'); f.hidden = false; this._modalOpen.value = false; this.removeAttribute('open'); }
    syncOmniboxModeChrome(f, this._input, this._list, this._emptyEl, this._isSearch(), this.getAttribute('aria-label'));
    this._syncInput(); this._syncSend();
  }
  private _setModal(open: boolean, restoreFocus = true): void {
    const f = this._frame, srch = this._isSearch(); if (!f || !this._isOverlay() || open === this._modalOpen.peek()) return;
    this._modalOpen.value = open; this.toggleAttribute('open', open);
    if (open) { f.hidden = false; showPopoverSafe(f); this._modalAc?.abort(); this._modalAc = new AbortController(); this._restoreFocus = true; const self = this;
      pushFocusScope(f, { layer: srch ? 'popover' : 'modal', trap: true, modal: !srch, get restoreFocus() { return self._restoreFocus; }, initialFocus: this._input!, onDismiss: () => this._setModal(false), signal: this._modalAc.signal });
      if (srch) { this._dismissed = null; this._evalTrigger(); }
    } else { this._restoreFocus = restoreFocus; this._closePopup(); if (srch && this._value) { this._value = ''; this._preCmd = ''; this._syncInput(); this._syncSend(); } const mac = this._modalAc; this._modalAc = null; mac?.abort(); const ae = this.ownerDocument?.activeElement as HTMLElement | null; if (srch && ae && f.contains(ae)) ae.blur(); hidePopoverSafe(f); f.hidden = true; }
    emitImp(this, 'imp-open-change', { open }); if (!open) emitImp(this, 'imp-close'); this._drivable?.bumpEpoch();
  }
  private _syncTarget(): void { syncTargetPill(this._pill, this._pillTxt, this._pillClr, this._target); this.toggleAttribute('data-targeted', Boolean(this._target)); }
  private _clearTarget(): void {
    const t = this._target; if (!t || t.clearable === false) return;
    if (emitImp(this, 'imp-action', { id: 'clear-target', itemKey: t.id, target: t }, true)) this.target = null;
    this._input?.focus({ preventScroll: true });
  }
  private _syncLoading(): void { const b = String(this.loading); this._bar?.setAttribute('aria-busy', b); this._sendBtn?.setAttribute('aria-busy', b); this._syncSend(); }
  private _enterNewline(): boolean { return prefersEnterNewline(this.ownerDocument?.defaultView); }
  private _canSend(): boolean { return !this._isSearch() && this._value.trim().length > 0 && (!this._popOpen.peek() || (!this._isCmd(this._value) && this._activeIdx < 0)); }
  private _syncSend(): void {
    const srch = this._isSearch(), s = srch || this._isPageOpen(), hasText = this._value.trim().length > 0, can = this._canSend(), off = this.loading || !can, enterNewline = !s && this._enterNewline();
    const hasActive = this._activeIdx >= 0 && !this._results[this._activeIdx]?.item.disabled;
    this.toggleAttribute('data-has-text', hasText);
    this._input?.setAttribute('enterkeyhint', resolveEnterKeyHint({ enterNewline, search: s, popupAction: this._popOpen.peek() && !can && (s ? hasActive : (!enterNewline || hasActive)) }));
    syncOmniboxActionButton(this._sendBtn, s, this._value.length > (srch ? 0 : 1), off);
  }
  private _syncFilterChips(): void { syncOmniboxFilterChips(this._filtersEl, this._providers); }
  private _clearStep(esc = false): void { if (esc && this.dataset['preserveDraft'] === 'true' && this.dataset['bareQuery'] !== 'true' && !this._isOverlay() && (!this._isCmd(this._value) || keepStickyDismiss(this._dismissed, this._value) !== null)) { this._input?.blur(); return; } const b = this._isCmd(this._value) ? this._preCmd : ''; this._preCmd = ''; this._setValue(b, true, true); }
  private _setValue(next: string, emit: boolean, persist: boolean, caret?: number, fromInput = false): void { const srch = this._isSearch(), val = srch ? next.replace(/[\r\n]+/g, ' ') : next; this._value = val; if (this._dismissed?.length === 1) this._clrDismiss(val); this._syncInput(fromInput && val === next); if (caret !== undefined) this._input?.setSelectionRange(caret, caret); if (persist && !srch && this._ac) saveTargetDraft(DRAFTS_KEY, `${this._scope}:${this._target?.id ?? ''}`, this._isCmd(val) ? this._preCmd : val); this._evalTrigger(); this._syncSend(); this._drivable?.bumpEpoch(); if (emit) emitImp(this, 'imp-input', { value: val }); }
  private _syncInput(skipDomSync = false): void { const inp = this._input, srch = this._isSearch(), pq = this._isPageQuery(); if (!inp) return; if (!skipDomSync && inp.value !== this._value) this._md?.setValue(this._value); if (srch || pq) syncSearchTagHighlights(inp, this._value, pq ? 1 : 0); else if (inp.dataset['hasTagTokens']) syncSearchTagHighlights(inp, ''); const ph = this.placeholder; if (inp.placeholder !== ph) inp.placeholder = ph; const al = this.getAttribute('aria-label') ?? (srch ? 'Search this page' : 'Message or command'); if (inp.getAttribute('aria-label') !== al) inp.setAttribute('aria-label', al); inp.style.overflowY = !srch && this._value.length > 0 && inp.scrollHeight > MAX_INPUT_PX ? 'auto' : 'hidden'; }
  private _allowedTriggers(): Set<OmniboxTrigger> {
    const allowed = new Set<OmniboxTrigger>(['?', '/']);
    for (const p of this._providers) for (const t of p.triggers ?? ['?', '/']) allowed.add(t);
    return allowed;
  }
  private _evalTrigger(keepCursor = false): void {
    if (!this._input || !this.isConnected || this._composing) return;
    const srch = this._isSearch(), empty = this._value === '';
    if (empty && !srch) { this._closePopup(); return; }
    const caret = empty ? 0 : (this._input.selectionStart ?? this._value.length), rawMatch: TriggerMatch | null = srch ? (this._modalOpen.peek() ? { trigger: '?', query: this._value.trim(), start: 0, end: this._value.length } : null) : matchOmniboxTrigger(this._value, caret, this._allowedTriggers(), false);
    const m: TriggerMatch | null = rawMatch ?? (!srch && this.dataset['bareQuery'] === 'true' && this._value.trim().length > 0 && !this._value.includes('\n') && !this._value.trimStart().startsWith('@') ? { trigger: '?', query: this._value.trim(), start: 0, end: this._value.length } : null);
    if (!m || mKey(m) === this._dismissed || m.trigger === this._dismissed) { this._closePopup(); return; }
    const pg = m.trigger === '?' && this._isPageQuery(), s = srch || pg, off = pg ? 1 : 0, raw = off ? this._value.slice(1) : this._value, rCaret = Math.max(0, caret - off);
    const prevId = keepCursor ? this._results[this._activeIdx]?.item.id : undefined, parsed = s ? parsePageSearchQuery(raw, rCaret) : null;
    const tagOnly = Boolean(pg && parsed && (parsed.tags.length > 0 || parsed.activeTag));
    this._srchCaret = caret; this._match = m; this._qAc?.abort(); this._pendingAsync = 0; this._setPageAttr(pg);
    const qac = (this._qAc = new AbortController()), token = ++this._qSeq, now = host.now();
    const st: OmniboxIngestState = { m, srch, parsed, now, frecencyOf: srch ? () => 0 : snapshotOmniboxFrecency(now), seen: new Set(), seenCmds: new Set(), seenDedup: new Map() };
    const syncDedup = new Map<string, number>(), syncHits: RankedItem[] = [], dedupKeyOf = (it: OmniboxItem): string => omniboxDedupKey(it, m.trigger, srch);
    const gOpts = { maxPerCategory: srch ? 50 : m.trigger === '@' || m.trigger === '#' ? 40 : m.trigger === '?' || m.trigger === '>' ? 12 : 6, ...(pg ? { pageCategoryCap: 50 } : {}), maxTotal: s ? 200 : 40, preserveOrder: s };
    const ctx: OmniboxProviderContext = { trigger: m.trigger, query: m.query, target: this._target, signal: qac.signal, ...(s ? { rawQuery: raw, caret: rCaret, rangeOffset: off } : {}) };
    for (const prov of this._providers) {
      const isPg = pg && Boolean(prov.pageSearch);
      if ((tagOnly && !isPg) || !(prov.triggers ?? ['?', '/']).includes(m.trigger)) continue;
      let res: readonly OmniboxItem[] | Promise<readonly OmniboxItem[]>;
      try { res = prov.query(ctx); } catch { continue; }
      if (Array.isArray(res)) { ingestOmniboxItems(st, res, syncHits, syncDedup, isPg); continue; }
      if (!res || !('then' in res) || typeof res.then !== 'function') continue;
      this._pendingAsync++;
      void res.then((late) => {
        if (qac.signal.aborted || token !== this._qSeq) return;
        this._pendingAsync = Math.max(0, this._pendingAsync - 1);
        const arr: RankedItem[] = []; if (Array.isArray(late)) ingestOmniboxItems(st, late, arr, new Map(), isPg);
        if (arr.length) {
          const mg = mergeAsyncOmniboxRows(this._results, arr, this._activeIdx, dedupKeyOf, gOpts);
          this._results = mg.rows; if (mg.resetActive) this._activeIdx = pickInitialOmniboxIndex(mg.rows);
        }
        this._openPopup(); this._renderList(); this._syncSend(); this._floatUp?.(); this._drivable?.bumpEpoch();
      }, () => { if (!qac.signal.aborted && token === this._qSeq) { this._pendingAsync = Math.max(0, this._pendingAsync - 1); this._renderList(); } });
    }
    if (!srch && !tagOnly && (m.trigger === '?' || m.trigger === '/')) {
      ingestOmniboxItems(st, host.dispatcher.listCommands(this._respTarget()).filter((c) => c.expose?.omnibox !== false && !st.seenCmds.has(c.id)).map(cmdItem), syncHits, syncDedup);
    }
    const grouped = groupAndCapOmniboxResults(syncHits, gOpts);
    const kept = prevId ? grouped.findIndex((r) => r.item.id === prevId && !r.item.disabled) : -1;
    this._results = [...grouped]; this._activeIdx = kept >= 0 ? kept : pickInitialOmniboxIndex(grouped);
    this._openPopup(); if (this._list && !keepCursor) this._list.scrollTop = 0; this._renderList(); if (keepCursor) this._syncSend(); this._floatUp?.();
  }
  private _stepFrom(from: number, step: 1 | -1): number {
    for (let k = 0, n = this._results.length; k < n; k++) { const i = ((from + k * step) % n + n) % n; if (!this._results[i]!.item.disabled) return i; }
    return -1;
  }
  private _openPopup(): void {
    const pop = this._popup; if (!pop || !this._bar || this._popOpen.peek()) return;
    pop.hidden = false; showPopoverSafe(pop); this._floatAc?.abort(); this._floatAc = new AbortController();
    this._floatUp = attachFloating(this._bar, pop, { placement: this._isOverlay() ? 'bottom-start' : 'top-start', offset: 6, flip: !this._isSearch() && !this._isPageQuery(), shift: true, matchWidth: true, signal: this._floatAc.signal }).update;
    this.ownerDocument.addEventListener('imp-safe-rect-change', () => this._floatUp?.(), { signal: this._floatAc.signal });
    this._popOpen.value = true; this._input?.setAttribute('aria-expanded', 'true'); this._syncSend();
  }
  private _dismissPopup(esc = false): void { if (this._isPageOpen()) { this.closeModal(true); return; } const m = this._match; if (m) this._dismissed = esc && (m.trigger === '>' || m.trigger === '#') ? m.trigger : mKey(m); this._closePopup(); }
  private _closePopup(): void {
    this._qAc?.abort(); this._qAc = null; this._qSeq++; this._pendingAsync = 0; this._match = null; this._results = []; this._activeIdx = -1;
    this._floatAc?.abort(); this._floatAc = null; this._floatUp = null;
    if (this._popOpen.peek()) { this._popOpen.value = false; hidePopoverSafe(this._popup); }
    this._input?.setAttribute('aria-expanded', 'false'); this._input?.removeAttribute('aria-activedescendant'); this._syncSend(); this._setPageAttr(false);
  }
  private _renderList(): void {
    const list = this._list, spTop = this._spTop, spBot = this._spBot, empty = this._emptyEl, virt = this._virt;
    if (!list || !spTop || !spBot || !empty || !virt) return;
    const total = this._results.length, doc = this.ownerDocument, active = this._results[this._activeIdx]?.item ?? null, srch = this._isSearch(), s = srch || this.hasAttribute('data-page-search');
    syncOmniboxActiveFilterBar(this._filtersEl, this._match?.start ?? 0, this._match?.trigger ?? '', this._value.includes(' '), srch);
    list.setAttribute('aria-busy', String(this._pendingAsync > 0));
    syncOmniboxModeChrome(null, null, list, empty, s, null);
    empty.textContent = resolveOmniboxEmptyText(this._pendingAsync, s, Boolean((srch ? this._value : this._match?.query ?? '').trim()), this.dataset['emptyText'], this._match?.trigger);
    empty.hidden = total > 0; list.hidden = !total;
    if (!total) {
      for (const r of this._rows.values()) r.remove(); this._rows.clear();
      for (const h of this._hdrs.values()) h.remove(); this._hdrs.clear();
      this._input?.removeAttribute('aria-activedescendant'); return;
    }
    virt.setItems({ count: total, keyFor: (i) => this._results[i]!.item.id, estimateSize: ROW_PX });
    for (let i = 0; i < total; i++) {
      virt.measureIndex(i, this._results[i]!.groupStart && this._results[i]!.groupLabel ? ROW_PX + 24 : ROW_PX);
    }
    virt.setPinnedKey(active?.id ?? null); virt.setViewport(list.scrollTop, Math.max(list.clientHeight, 352));
    const r = virt.range(), keep = new Set<string>(), keepHdrs = new Set<string>();
    spTop.style.blockSize = `${r.offsetBefore}px`; spBot.style.blockSize = `${r.offsetAfter}px`;
    let cur: ChildNode = spTop;
    for (const vi of r.items) {
      const ri = this._results[vi.index], it = ri?.item; if (!ri || !it) continue;
      if (ri.groupStart && ri.groupLabel) {
        cur = syncOmniboxGroupHeader(doc, list, this._hdrs, keepHdrs, cur, vi.index, ri.groupLabel);
      }
      keep.add(it.id);
      let row = this._rows.get(it.id) ?? makeEl(doc, 'div', 'imp-omnibox-option', 'option');
      if (!this._rows.has(it.id)) { row.setAttribute('role', 'option'); this._rows.set(it.id, row); }
      const ch = chordsOf(it)[0], door = it.door ?? (it.commandId ? host.dispatcher.getDoor(it.commandId, this._respTarget(it.commandId)) : undefined);
      renderOmniboxOptionRow(doc, row, {
        uid: this._uid, index: vi.index, active: vi.index === this._activeIdx, item: it, spans: ri.spans,
        ...(ri.groupStart !== undefined ? { groupStart: ri.groupStart } : {}),
        ...(ri.groupLabel !== undefined ? { groupLabel: ri.groupLabel } : {}),
        ...(ch !== undefined ? { chord: ch } : {}), isOneWay: door === 'one-way', ...(ri.page ? { page: true } : {}),
      });
      if (cur.nextSibling !== row) list.insertBefore(row, cur.nextSibling); cur = row;
    }
    for (const [k, row] of this._rows) if (!keep.has(k)) { row.remove(); this._rows.delete(k); }
    for (const [k, hdr] of this._hdrs) if (!keepHdrs.has(k)) { hdr.remove(); this._hdrs.delete(k); }
    if (active) this._input?.setAttribute('aria-activedescendant', `imp-omnibox-opt-${this._uid}-${this._activeIdx}`); else this._input?.removeAttribute('aria-activedescendant');
  }

  private _move(idx: number): void {
    if (idx < 0 || !this._list || !this._virt) return;
    this._activeIdx = idx; this._virt.setViewport(this._list.scrollTop, this._list.clientHeight || 280);
    this._list.scrollTop = this._virt.scrollToIndex(idx, { align: 'nearest' }); this._renderList(); this._syncSend();
    const row = this._rows.get(this._results[idx]?.item.id ?? '');
    row?.scrollIntoView?.({ block: 'nearest' });
  }
  private _onKeyDown(ev: KeyboardEvent): void {
    if (isImeComposing(ev, this._composing)) return;
    const pop = this._popOpen.peek(), plain = !ev.ctrlKey && !ev.metaKey && !ev.altKey, srch = this._isSearch(), pg = this._isPageOpen(), s = srch || pg;
    if (ev.key === 'Escape' && plain && !ev.shiftKey && !ev.defaultPrevented) {
      if (pop || this._value.length || (this._isOverlay() && this._modalOpen.peek())) {
        ev.preventDefault(); ev.stopPropagation();
        if (srch) this._setModal(false); else if (pop) this._dismissPopup(true); else if (this._value.length) this._clearStep(true); else this._setModal(false);
      }
      return;
    }
    if (pop && !srch && plain && ev.key === 'Backspace' && ((pg && this._value === '?') || this._value === '#') && this._preCmd && (this._input?.selectionEnd ?? 1) > 0) { ev.preventDefault(); this._clearStep(); this._closePopup(); const n = this._value.length; this._input?.setSelectionRange(n, n); return; }
    if (pop && this._results.length && plain) {
      const jmp = ev.key === 'ArrowDown' ? this._stepFrom(this._activeIdx < 0 ? 0 : this._activeIdx + 1, 1)
        : ev.key === 'ArrowUp' ? this._stepFrom(this._activeIdx < 0 ? this._results.length - 1 : this._activeIdx - 1, -1)
        : ev.key === 'Home' ? this._stepFrom(0, 1) : ev.key === 'End' ? this._stepFrom(this._results.length - 1, -1) : -2;
      if (jmp !== -2) { ev.preventDefault(); this._move(jmp); return; }
      const targetIdx = this._activeIdx >= 0 ? this._activeIdx : this._stepFrom(0, 1);
      const tabHit = this._results[targetIdx]?.item;
      if (ev.key === 'Tab' && !ev.shiftKey && tabHit && !tabHit.disabled && (!s || (tabHit.tagToken && !tabHit.preferPassive))) {
        ev.preventDefault();
        const m = this._match, fill = s ? null : resolveOmniboxTabFill(this._value, m, tabHit);
        if (fill) {
          this._setValue(fill.next, true, true, fill.pos);
          if (fill.inline && m) { recordOmniboxFrecency(tabHit.id); emitImp(this, 'imp-select', { keys: [tabHit.id], item: tabHit, trigger: m.trigger }); }
          return;
        }
        void this._activate(tabHit); return;
      }
      const h = this._results[this._activeIdx]?.item;
      if (ev.key === 'Enter' && !ev.shiftKey && h && !h.disabled) { ev.preventDefault(); void this._activate(h); return; }
    }
    if ((srch || (pg && !ev.shiftKey)) && ev.key === 'Enter') { ev.preventDefault(); if ((ev.metaKey || ev.ctrlKey) && !ev.altKey && !ev.shiftKey) emitImp(this, 'imp-action', { id: 'apply-filter', value: srch ? this._value : this._value.slice(1) }); return; }
    const act = resolveEnterKeyAction(ev, { enterNewline: this._enterNewline(), composing: this._composing });
    if (act === 'submit') { ev.preventDefault(); if (plain && this._md?.handleEnterKey(pop)) return; if (this._canSend()) this._submit(); }
    else if (act === 'newline') {
      if (!ev.shiftKey && !ev.defaultPrevented) { ev.preventDefault(); if (!this._md?.handleEnterKey(pop)) this._md?.insertNewline(ev); }
      scrollSelectionIntoView(this._input);
    }
  }
  private async _activate(it: OmniboxItem, ctx?: CommandContext, args?: Readonly<Record<string, unknown>>): Promise<boolean> {
    if (!it.commandId && it.door === 'one-way' && ctx) return false;
    const srch = this._isSearch(), s = srch || this._isPageQuery(), m = this._match, noFrec = srch || Boolean(this._results.find((r) => r.item === it)?.page), bump = (): void => { recordOmniboxFrecency(it.id); if (it.commandId && it.id !== `cmd:${it.commandId}`) recordOmniboxFrecency(`cmd:${it.commandId}`); };
    const ins = resolveOmniboxInlineInsert(this._value, m, it, s);
    if (ins) {
      if (!s) this._closePopup();
      this._setValue(ins.next, true, true, ins.pos);
      if (this._input) { this._input.focus({ preventScroll: true }); this._input.setSelectionRange(ins.pos, ins.pos); }
      if (!s) bump(); emitImp(this, 'imp-select', { keys: [it.id], item: it, trigger: ins.trigger }); return true;
    }
    const restore = srch ? '' : this._preCmd, payload = args ?? it.args; this._preCmd = '';
    if (!srch) this._setValue(restore, false, true);
    this._closePopup();
    if (this._isOverlay()) this._setModal(false, !srch);
    emitImp(this, 'imp-select', { keys: [it.id], item: it, trigger: m?.trigger ?? '/' });
    let ok = true;
    if (it.commandId) { const rt = this._respTarget(it.commandId); ok = (await host.dispatcher.dispatch(it.commandId, payload, ctx ? { source: ctx.source, target: rt, manifest: ctx.manifest, signal: ctx.signal, ...(ctx.batchId ? { batchId: ctx.batchId } : {}) } : { source: 'omnibox', target: rt })).ok; }
    else if (it.onSelect) await it.onSelect();
    else emitImp(this, 'imp-action', { id: 'command', itemKey: it.id, item: it, ...(payload ? { args: payload } : {}), target: this._target });
    if (ok && !noFrec) bump(); return ok;
  }
  private _submit(keepFocus = false): boolean {
    if (this.loading || !this._canSend()) return false;
    const wasFocused = keepFocus || (this._input !== null && this.ownerDocument.activeElement === this._input);
    const ok = emitImp(this, 'imp-action', { id: 'submit', value: this._value, target: this._target, ...(this._target ? { itemKey: this._target.id } : {}) }, true);
    if (ok) {
      this._preCmd = ''; this._md?.clearHistory(); this._setValue('', false, true);
      if (this.mode === 'modal') { this._setModal(false); this._input?.blur(); }
      else { (this.closest?.('imp-shell') as (HTMLElement & { measure?: () => void }) | null)?.measure?.(); settleComposerFocusAfterSend(this._input, this._sendBtn, wasFocused); }
    }
    this._drivable?.bumpEpoch(); return ok;
  }
}

export function defineOmnibox(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-omnibox')) customElements.define('imp-omnibox', ImpOmnibox);
}
defineOmnibox();
