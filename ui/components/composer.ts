import {
  CMP_FMT_BUTTONS,
  CMP_TOOL_ICONS,
  cmpApplyFormat,
  cmpAutoGrow,
  cmpBuildDictateBtn,
  cmpBuildSendMenu,
  cmpContinueListOnShiftEnter,
  cmpCursorInCode,
  cmpDispatchInput,
  cmpFmtBytes,
  cmpInsertAtCursor,
  cmpMakeEl,
  cmpMakeStrokeSvg,
  cmpMatchAutocomplete,
  cmpMatchAutocompleteText,
  cmpPopulateAcPopup,
  type BrowserSpeechRecognition,
  type ComposerAcMatch,
  type ComposerDraft,
} from './composer_helpers';
import {
  cmpGetActiveRichBlock,
  cmpGetTextBeforeCaretIn,
  cmpNormalizeEmptyRich,
  cmpPlaceCaretAtEnd,
  cmpResolveCaretTextNode,
  cmpRichApplyInlineUndo,
  cmpRichApplyToolbarFormat,
  cmpRichHandleBackspaceUnwrap,
  cmpRichHandleShiftEnter,
  cmpRichInsertText,
  cmpRichTryBlockTrigger,
  cmpRichTryInlineTrigger,
} from './composer_rich';
import {
  cmpCleanRichText,
  cmpSweepEditorSentinels,
  renderMarkdownToRichDom,
  serializeRichToMarkdown,
  type RichInlineUndo,
} from './composer_rich_md';
import {cmpFindEmojiByShortcode, cmpRecordRecentEmoji} from './emoji_data';
import {cmpBuildEmojiPopover, cmpDismissPopover} from './emoji_picker';
import {createIcon} from './icon';
import {animateEnter, animateHeight, cancelMotion} from './motion';
import {
  isFeedbackInteractionTarget,
  isFeedbackOverlayActive,
  setPopoverOrigin,
} from './popup';

const COMPOSER_DRAFTS = new Map<string, ComposerDraft>();
const COMPOSER_DRAFTS_STORAGE_KEY = 'imp_composer_drafts_v1';
const MAX_PERSISTED_DRAFTS = 40;
const DRAFT_MAX_AGE_MS = 7 * 24 * 60 * 60 * 1000;
let activeComposerKey: string | null = null;

interface PersistedComposerDraft {
  value: string;
  start: number | null;
  end: number | null;
  toolbarOpen?: boolean;
  updatedAt: number;
}

/**
 * Reads and prunes persisted composer drafts from localStorage.
 * @return {!Object<string, !PersistedComposerDraft>} Draft entries keyed by composer draft key.
 */
function readPersistedDraftMap(): Record<string, PersistedComposerDraft> {
  if (typeof window === 'undefined' || !window.localStorage) return {};
  try {
    const raw = window.localStorage.getItem(COMPOSER_DRAFTS_STORAGE_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as unknown;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      return {};
    }
    const now = Date.now();
    const out: Record<string, PersistedComposerDraft> = {};
    for (const [k, v] of Object.entries(parsed as Record<string, unknown>)) {
      if (!v || typeof v !== 'object') continue;
      const rec = v as Record<string, unknown>;
      const value = typeof rec.value === 'string' ? rec.value : '';
      const toolbarOpen =
        typeof rec.toolbarOpen === 'boolean' ? rec.toolbarOpen : undefined;
      const updatedAt =
        typeof rec.updatedAt === 'number' && Number.isFinite(rec.updatedAt)
          ? rec.updatedAt
          : now;
      if (now - updatedAt > DRAFT_MAX_AGE_MS) continue;
      if (!value && !toolbarOpen) continue;
      out[k] = {
        value,
        start:
          typeof rec.start === 'number' && Number.isFinite(rec.start)
            ? rec.start
            : null,
        end:
          typeof rec.end === 'number' && Number.isFinite(rec.end)
            ? rec.end
            : null,
        ...(toolbarOpen !== undefined ? {toolbarOpen} : {}),
        updatedAt,
      };
    }
    return out;
  } catch {
    return {};
  }
}

/**
 * Writes bounded composer drafts back to localStorage.
 * @param {!Object<string, !PersistedComposerDraft>} map Draft entries keyed by draft key.
 */
function writePersistedDraftMap(
  map: Record<string, PersistedComposerDraft>,
): void {
  if (typeof window === 'undefined' || !window.localStorage) return;
  try {
    const entries = Object.entries(map)
      .filter(([, d]) => Boolean(d.value) || Boolean(d.toolbarOpen))
      .sort((a, b) => b[1].updatedAt - a[1].updatedAt)
      .slice(0, MAX_PERSISTED_DRAFTS);
    if (entries.length === 0) {
      window.localStorage.removeItem(COMPOSER_DRAFTS_STORAGE_KEY);
      return;
    }
    const next: Record<string, PersistedComposerDraft> = {};
    for (const [k, d] of entries) next[k] = d;
    window.localStorage.setItem(
      COMPOSER_DRAFTS_STORAGE_KEY,
      JSON.stringify(next),
    );
  } catch {
    // Ignore storage quota or sandbox restrictions.
  }
}

/**
 * Returns a composer draft from memory or localStorage.
 * @param {string} draftKey Scoped composer draft key.
 * @return {?ComposerDraft} Hydrated draft if present and unexpired, or undefined.
 */
function getComposerDraft(draftKey: string): ComposerDraft | undefined {
  const mem = COMPOSER_DRAFTS.get(draftKey);
  if (mem) return mem;
  const persisted = readPersistedDraftMap()[draftKey];
  if (!persisted) return undefined;
  const hydrated: ComposerDraft = {
    value: persisted.value,
    start: persisted.start,
    end: persisted.end,
    ...(persisted.toolbarOpen !== undefined
      ? {toolbarOpen: persisted.toolbarOpen}
      : {}),
    attachments: [],
  };
  COMPOSER_DRAFTS.set(draftKey, hydrated);
  return hydrated;
}

/**
 * Persists a composer draft in memory and localStorage.
 * @param {string} draftKey Scoped composer draft key.
 * @param {!ComposerDraft} draft Draft snapshot to persist.
 */
function setComposerDraft(draftKey: string, draft: ComposerDraft): void {
  COMPOSER_DRAFTS.set(draftKey, draft);
  const map = readPersistedDraftMap();
  if (draft.value || draft.toolbarOpen) {
    map[draftKey] = {
      value: draft.value,
      start: draft.start,
      end: draft.end,
      ...(draft.toolbarOpen !== undefined
        ? {toolbarOpen: draft.toolbarOpen}
        : {}),
      updatedAt: Date.now(),
    };
  } else {
    delete map[draftKey];
  }
  writePersistedDraftMap(map);
}

/**
 * Removes a submitted or cleared composer draft from memory and localStorage.
 * @param {string} draftKey Scoped composer draft key.
 */
function deleteComposerDraft(draftKey: string): void {
  COMPOSER_DRAFTS.delete(draftKey);
  const map = readPersistedDraftMap();
  if (Object.prototype.hasOwnProperty.call(map, draftKey)) {
    delete map[draftKey];
    writePersistedDraftMap(map);
  }
}

/**
 * Return true when running on a mobile-width or coarse-pointer viewport.
 * @return {boolean} True when mobile/coarse-pointer rules apply.
 */
function cmpIsMobileViewport(): boolean {
  return (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function' &&
    window.matchMedia('(max-width: 768px), (pointer: coarse)').matches
  );
}

/** Auto-growing multi-line composer custom element (`<imp-composer>`). */
export class ImpComposer extends HTMLElement {
  private _built = false;
  private _cfg: ComposerConfig = {};
  private _ta: HTMLTextAreaElement | null = null;
  private _ed: HTMLElement | null = null;
  private _attachments: ComposerPendingAttachment[] = [];
  private _acMatch: ComposerAcMatch | null = null;
  private _acIndex = 0;
  private _toolbarOpen = false;
  private _recognition: BrowserSpeechRecognition | null = null;
  private _docAbort: AbortController | null = null;
  private _lastInlineUndo: RichInlineUndo | null = null;
  private _savedRichRange: Range | null = null;
  private _isComposing = false;
  private _wasDetached = false;
  private _syncSendBtn: (() => void) | null = null;
  private _saveDraftFn: (() => void) | null = null;
  private _bindDocListeners: (() => void) | null = null;
  private _dismissPopovers: (() => void) | null = null;
  private _syncFromDraft: (() => void) | null = null;
  onSubmit?: ComposerConfig['onSubmit'];

  connectedCallback(): void {
    if (!this._built) {
      this.render();
      return;
    }
    this._bindDocListeners?.();
    if (this._wasDetached) {
      this._wasDetached = false;
      this._syncFromDraft?.();
    }
  }

  disconnectedCallback(): void {
    this._wasDetached = true;
    this._dismissPopovers?.();
    this._cleanupTransient(true);
  }

  private _cleanupTransient(preserveDraftBlobs = false): void {
    if (this._docAbort) {
      this._docAbort.abort();
      this._docAbort = null;
    }
    if (this._recognition) {
      try {
        this._recognition.stop();
      } catch {
        // Ignore stop errors.
      }
      this._recognition = null;
    }
    const dk = this._cfg.draftKey ?? this.getAttribute('draft-key') ?? null;
    const keepInDraft = preserveDraftBlobs && dk && COMPOSER_DRAFTS.has(dk);
    if (!keepInDraft) {
      for (const att of this._attachments) {
        if (att.previewUrl && att.previewUrl.startsWith('blob:')) {
          URL.revokeObjectURL(att.previewUrl);
        }
      }
    }
    this._attachments = [];
  }

  private _draftKey(): string | null {
    return this._cfg.draftKey ?? this.getAttribute('draft-key') ?? null;
  }

  set config(cfg: ComposerConfig) {
    this._cfg = cfg || {};
    this.render();
  }

  setTargetConfig(cfg: ComposerConfig): void {
    const next = cfg || {};
    if (!this._built || Boolean(next.rich) !== Boolean(this._cfg.rich)) {
      this.config = next;
      return;
    }
    const prevKey = this._draftKey();
    const wasFocused = Boolean(
      (this._ed && document.activeElement === this._ed) ||
        (this._ta && document.activeElement === this._ta),
    );
    if (prevKey) this._saveDraftFn?.();
    this._cfg = next;
    const nextKey = this._draftKey();
    if (wasFocused) {
      activeComposerKey = nextKey;
    } else if (nextKey && activeComposerKey === nextKey) {
      activeComposerKey = null;
    }
    const placeholder =
      next.placeholder ??
      this.getAttribute('placeholder') ??
      'Write a message...';
    const submitLabel =
      next.submitLabel ?? this.getAttribute('submit-label') ?? 'Send';
    if (this._ed) {
      this._ed.setAttribute('data-placeholder', placeholder);
      this._ed.setAttribute('aria-label', placeholder);
    } else if (this._ta) {
      this._ta.placeholder = placeholder;
      this._ta.setAttribute('aria-label', placeholder);
    }
    const btn = this.querySelector(
      '[data-composer-send="1"]',
    ) as HTMLButtonElement | null;
    if (btn) {
      btn.setAttribute('aria-label', submitLabel);
      btn.setAttribute('title', submitLabel);
      if (!next.rich) btn.textContent = submitLabel;
    }
    this._dismissPopovers?.();
    if (prevKey !== nextKey) {
      if (nextKey) {
        this._syncFromDraft?.();
      } else {
        this._lastInlineUndo = null;
        if (this._ed) {
          this._ed.innerHTML = '';
          cmpNormalizeEmptyRich(this._ed);
        } else if (this._ta) {
          this._ta.value = '';
          cmpAutoGrow(this._ta, this._maxEditorPx());
        }
        this._clearAttachments(true);
        this._syncSendBtn?.();
      }
    } else {
      this._syncSendBtn?.();
    }
  }

  get config(): ComposerConfig {
    return this._cfg || {};
  }

  get value(): string {
    if (this._ed) return serializeRichToMarkdown(this._ed);
    return this._ta ? this._ta.value : '';
  }

  private _maxEditorPx(): number {
    const rich = Boolean(this._cfg?.rich);
    if (
      typeof window !== 'undefined' &&
      window.innerHeight > 0 &&
      window.innerHeight <= 520
    ) {
      return rich ? 120 : 100;
    }
    return rich ? 180 : 140;
  }

  set value(v: string) {
    const next = v || '';
    this._lastInlineUndo = null;
    if (this._ed) {
      const wasFocused = document.activeElement === this._ed;
      renderMarkdownToRichDom(next, this._ed);
      cmpNormalizeEmptyRich(this._ed);
      if (wasFocused) cmpPlaceCaretAtEnd(this._ed);
      this._saveDraftFn?.();
      this._syncSendBtn?.();
      return;
    }
    if (this._ta) {
      this._ta.value = next;
      cmpAutoGrow(this._ta, this._maxEditorPx());
      this._saveDraftFn?.();
      this._syncSendBtn?.();
    }
  }

  private _focusEditor(): void {
    (this._ed || this._ta)?.focus();
  }

  /** Inserts plain text at the current caret across rich contenteditable and textarea modes. */
  insertText(text: string): void {
    this._insertText(text);
    this._focusEditor();
  }

  /** Dismisses any open autocomplete, tools, emoji, or send popovers on this composer. */
  dismissPopovers(): void {
    this._dismissPopovers?.();
  }

  private _insertText(text: string): void {
    this._lastInlineUndo = null;
    if (this._ed) {
      const saved = this._savedRichRange;
      this._savedRichRange = null;
      cmpRichInsertText(this._ed, text, saved);
      cmpNormalizeEmptyRich(this._ed);
      this._ed.dispatchEvent(new Event('input', {bubbles: true}));
      return;
    }
    if (this._ta) cmpInsertAtCursor(this._ta, text);
  }

  render(): void {
    this._dismissPopovers?.();
    this._cleanupTransient(true);
    this._wasDetached = false;
    this._bindDocListeners = null;
    this._dismissPopovers = null;
    this._syncFromDraft = null;
    this._built = true;
    this._lastInlineUndo = null;
    const cfg = this._cfg || {};
    const rich = Boolean(cfg.rich);
    const placeholder =
      cfg.placeholder ??
      this.getAttribute('placeholder') ??
      'Write a message...';
    const submitLabel =
      cfg.submitLabel ?? this.getAttribute('submit-label') ?? 'Send';
    const draftKey = cfg.draftKey ?? this.getAttribute('draft-key') ?? null;
    const maxPx = this._maxEditorPx();

    this.innerHTML = '';
    this.className = rich ? 'imp-composer is-rich' : 'imp-composer';

    const savedDraft = draftKey ? getComposerDraft(draftKey) : undefined;
    this._toolbarOpen =
      savedDraft && typeof savedDraft.toolbarOpen === 'boolean'
        ? savedDraft.toolbarOpen
        : Boolean(cfg.toolbarOpen);
    this._attachments = savedDraft?.attachments
      ? savedDraft.attachments.slice()
      : [];

    let ta: HTMLTextAreaElement | null = null;
    let ed: HTMLElement | null = null;
    const enterHint = cmpIsMobileViewport() ? 'enter' : 'send';
    if (rich) {
      ed = cmpMakeEl('div', {
        class: 'imp-composer-input imp-composer-editor',
        contenteditable: 'true',
        role: 'textbox',
        'aria-multiline': 'true',
        'aria-label': placeholder,
        enterkeyhint: enterHint,
        'data-placeholder': placeholder,
        'data-cmp-editor': '1',
      });
      this._ed = ed;
      this._ta = null;
    } else {
      ta = document.createElement('textarea');
      ta.rows = 1;
      ta.className = 'imp-composer-input';
      ta.placeholder = placeholder;
      ta.setAttribute('aria-label', placeholder);
      ta.setAttribute('enterkeyhint', enterHint);
      this._ta = ta;
      this._ed = null;
    }

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = rich ? 'imp-composer-btn is-icon-only' : 'imp-composer-btn';
    btn.setAttribute('data-composer-send', '1');
    if (rich) {
      btn.setAttribute('aria-label', submitLabel);
      btn.setAttribute('title', submitLabel);
      btn.append(cmpMakeStrokeSvg(CMP_TOOL_ICONS.send, 15));
    } else {
      btn.textContent = submitLabel;
    }

    const acPopup = cmpMakeEl('div', {
      class: 'imp-cmp-ac-popup hidden',
      role: 'listbox',
      'data-cmp-ac': '1',
      'data-motion-gate': 'instant',
    });
    let pointerInAc = false;
    let pointerAcTimer = 0;
    acPopup.addEventListener(
      'pointerdown',
      () => {
        pointerInAc = true;
        if (pointerAcTimer) window.clearTimeout(pointerAcTimer);
        pointerAcTimer = window.setTimeout(() => {
          pointerInAc = false;
          pointerAcTimer = 0;
        }, 400);
      },
      {capture: true},
    );
    acPopup.addEventListener(
      'pointerup',
      () => {
        if (pointerAcTimer) window.clearTimeout(pointerAcTimer);
        pointerAcTimer = window.setTimeout(() => {
          pointerInAc = false;
          pointerAcTimer = 0;
        }, 120);
      },
      {capture: true},
    );

    const saveDraft = (): void => {
      const dk = this._draftKey();
      if (!dk) return;
      setComposerDraft(dk, {
        value: this.value,
        start: ta ? ta.selectionStart : null,
        end: ta ? ta.selectionEnd : null,
        toolbarOpen: this._toolbarOpen,
        attachments: this._attachments.slice(),
      });
    };
    this._saveDraftFn = saveDraft;

    const syncSendClass = (): void => {
      const hasContent =
        Boolean(this.value.trim()) || this._attachments.length > 0;
      btn.classList.toggle('is-empty', !hasContent);
      btn
        .closest('.imp-cmp-send-group')
        ?.classList.toggle('is-empty', !hasContent);
    };
    this._syncSendBtn = syncSendClass;

    const closeAc = (): void => {
      this._acMatch = null;
      this._acIndex = 0;
      acPopup.classList.add('hidden');
      acPopup.innerHTML = '';
    };

    const acceptAc = (idx: number): void => {
      const m = this._acMatch;
      if (!m || !m.items[idx]) return;
      const item = m.items[idx];
      if (m.trigger === ':') cmpRecordRecentEmoji(item.insert);
      if (ed) {
        this._acceptRichAc(ed, m, item.insert);
        closeAc();
        cmpNormalizeEmptyRich(ed);
        ed.dispatchEvent(new Event('input', {bubbles: true}));
        return;
      }
      if (ta) {
        const val = ta.value || '';
        const before = val.slice(0, m.start);
        const after = val.slice(m.end);
        const ins = item.insert + (after.startsWith(' ') ? '' : ' ');
        ta.value = before + ins + after;
        closeAc();
        cmpDispatchInput(
          ta,
          before.length + ins.length,
          before.length + ins.length,
        );
      }
    };

    const renderAc = (): void => {
      const liveCfg = this._cfg || {};
      const m = ed
        ? this._matchRichAc(ed, liveCfg)
        : ta
          ? cmpMatchAutocomplete(ta, liveCfg)
          : null;
      if (!m) {
        closeAc();
        return;
      }
      this._acMatch = m;
      if (this._acIndex >= m.items.length) this._acIndex = 0;
      cmpPopulateAcPopup(acPopup, m, this._acIndex, acceptAc);
    };

    const submit = async (): Promise<void> => {
      await this._runSubmit(
        ta,
        ed,
        btn,
        this._draftKey(),
        maxPx,
        closeAc,
        syncSendClass,
      );
    };

    const handleInputBlur = (ev: FocusEvent, closeAc: () => void): void => {
      if (
        isFeedbackOverlayActive() ||
        isFeedbackInteractionTarget(document.activeElement) ||
        isFeedbackInteractionTarget(ev.relatedTarget)
      ) {
        return;
      }
      const dk = this._draftKey();
      if (dk && activeComposerKey === dk) activeComposerKey = null;
      if (ev.relatedTarget instanceof Node && this.contains(ev.relatedTarget)) {
        return;
      }
      const delayMs = pointerInAc ? 140 : 0;
      window.setTimeout(() => {
        if (
          isFeedbackOverlayActive() ||
          isFeedbackInteractionTarget(document.activeElement)
        ) {
          return;
        }
        if (!this.contains(document.activeElement)) closeAc();
      }, delayMs);
    };

    this._restoreDraft(ta, ed, draftKey, savedDraft, maxPx);
    if (ed) {
      this._bindRichHandlers(
        ed,
        btn,
        saveDraft,
        renderAc,
        closeAc,
        acceptAc,
        syncSendClass,
        submit,
        (ev) => handleInputBlur(ev, closeAc),
      );
    } else if (ta) {
      this._bindInputHandlers(
        ta,
        btn,
        rich,
        maxPx,
        saveDraft,
        renderAc,
        closeAc,
        acceptAc,
        syncSendClass,
        submit,
        (ev) => handleInputBlur(ev, closeAc),
      );
    }

    const syncDraftText = (saved: ComposerDraft | undefined): void => {
      const dk = this._draftKey();
      const nextVal = saved?.value ?? '';
      if (nextVal !== this.value) {
        this._lastInlineUndo = null;
        if (ed) {
          renderMarkdownToRichDom(nextVal, ed);
          cmpNormalizeEmptyRich(ed);
        } else if (ta) {
          ta.value = nextVal;
          requestAnimationFrame(() => {
            if (this.isConnected) cmpAutoGrow(ta, this._maxEditorPx());
          });
        }
      }
      if (saved && dk && activeComposerKey === dk) {
        requestAnimationFrame(() => {
          if (!this.isConnected || activeComposerKey !== dk) return;
          if (ed) {
            ed.focus();
            cmpPlaceCaretAtEnd(ed);
          } else if (ta) {
            ta.focus();
            const s = saved.start ?? ta.value.length;
            const end = saved.end ?? s;
            try {
              ta.setSelectionRange(s, end);
            } catch {
              // Selection range may throw if detached before RAF runs.
            }
          }
        });
      }
    };

    if (!rich && ta) {
      this._dismissPopovers = () => closeAc();
      this._syncFromDraft = () => {
        const dk = this._draftKey();
        if (!dk) return;
        syncDraftText(getComposerDraft(dk));
        syncSendClass();
      };
      syncSendClass();
      this.append(acPopup, ta, btn);
      return;
    }

    const fmtBar = this._buildFmtBar(ta, ed, saveDraft, syncSendClass);
    const attachBar = cmpMakeEl('div', {
      class: 'imp-cmp-attach-bar hidden',
      'data-cmp-attach-bar': '1',
    });
    const inputTarget = (ed || ta)!;
    const {mainRow, toolsPop, emojiPop, sendMenu, fmtToggle, closeToolsPop} =
      this._buildRichRowAndTools(
        ta,
        ed,
        inputTarget,
        fmtBar,
        btn,
        submit,
        saveDraft,
        syncSendClass,
      );
    const hiddenInput = this._wireAttachments(
      inputTarget,
      attachBar,
      toolsPop,
      saveDraft,
      syncSendClass,
    );
    if (this._attachments.length) {
      this._renderAttachmentBar(attachBar, saveDraft, syncSendClass, false);
    }

    const closeSendMenu = (): void => {
      const menuEl = sendMenu as ImpMenuElement;
      if (typeof menuEl.close === 'function') menuEl.close(false);
      else cmpDismissPopover(sendMenu);
    };

    this._dismissPopovers = (): void => {
      closeAc();
      closeToolsPop(true);
      cancelMotion(emojiPop);
      emojiPop.classList.add('hidden');
      const menuEl = sendMenu as ImpMenuElement;
      if (typeof menuEl.close === 'function') menuEl.close(false);
      else cancelMotion(sendMenu);
      sendMenu.classList.add('hidden');
      this.classList.remove('is-dragover');
      this._savedRichRange = null;
    };

    this._bindDocListeners = (): void => {
      if (this._docAbort) return;
      const docAbort = new AbortController();
      this._docAbort = docAbort;
      this.addEventListener(
        'keydown',
        (e: KeyboardEvent) => {
          if (e.key === 'Escape' && !toolsPop.classList.contains('hidden')) {
            e.preventDefault();
            e.stopPropagation();
            closeToolsPop();
          }
        },
        {signal: docAbort.signal},
      );
      document.addEventListener(
        'mousedown',
        (e) => {
          if (
            isFeedbackInteractionTarget(e.target) ||
            isFeedbackOverlayActive()
          ) {
            return;
          }
          if (!this.contains(e.target as Node | null)) {
            closeAc();
            closeToolsPop(true);
            cmpDismissPopover(emojiPop);
            closeSendMenu();
          }
        },
        {signal: docAbort.signal},
      );
      if (
        typeof window !== 'undefined' &&
        typeof window.matchMedia === 'function'
      ) {
        const mql = window.matchMedia('(max-width: 768px), (pointer: coarse)');
        const syncEnterHint = (): void => {
          const hint = mql.matches ? 'enter' : 'send';
          const target = ed || ta;
          if (target && target.getAttribute('enterkeyhint') !== hint) {
            target.setAttribute('enterkeyhint', hint);
          }
        };
        syncEnterHint();
        mql.addEventListener('change', syncEnterHint, {
          signal: docAbort.signal,
        });
      }
    };
    if (this.isConnected) this._bindDocListeners();

    this._syncFromDraft = (): void => {
      const dk = this._draftKey();
      if (!dk) {
        if (
          !this._attachments.length &&
          (attachBar.childElementCount > 0 ||
            !attachBar.classList.contains('hidden'))
        ) {
          attachBar.replaceChildren();
          attachBar.classList.add('hidden');
        }
        syncSendClass();
        return;
      }
      const saved = getComposerDraft(dk);
      syncDraftText(saved);
      const nextToolbar =
        saved && typeof saved.toolbarOpen === 'boolean'
          ? saved.toolbarOpen
          : Boolean(this._cfg.toolbarOpen);
      if (nextToolbar !== this._toolbarOpen) {
        this._toolbarOpen = nextToolbar;
        cancelMotion(fmtBar);
        fmtBar.classList.toggle('hidden', !nextToolbar);
        fmtToggle.classList.toggle('active', nextToolbar);
        fmtToggle.setAttribute('aria-pressed', nextToolbar ? 'true' : 'false');
      }
      this._attachments = saved?.attachments ? saved.attachments.slice() : [];
      if (this._attachments.length > 0) {
        this._renderAttachmentBar(attachBar, saveDraft, syncSendClass, false);
        return;
      }
      if (
        attachBar.childElementCount > 0 ||
        !attachBar.classList.contains('hidden')
      ) {
        attachBar.replaceChildren();
        attachBar.classList.add('hidden');
      }
      syncSendClass();
    };

    syncSendClass();
    this.append(
      acPopup,
      toolsPop,
      emojiPop,
      sendMenu,
      fmtBar,
      attachBar,
      mainRow,
      hiddenInput,
    );
  }

  private _matchRichAc(
    ed: HTMLElement,
    cfg: ComposerConfig,
  ): ComposerAcMatch | null {
    const sel = window.getSelection();
    if (!sel || sel.rangeCount === 0 || !sel.isCollapsed) return null;
    const resolved = cmpResolveCaretTextNode(ed, sel.getRangeAt(0));
    if (!resolved) return null;
    const el = resolved.node.parentElement;
    if (el?.closest('pre, code, a')) return null;
    const block = cmpGetActiveRichBlock(ed, resolved.node) || ed;
    const pre = document.createRange();
    pre.selectNodeContents(block);
    pre.setEnd(resolved.node, resolved.offset);
    const before = cmpCleanRichText(pre.toString());
    return cmpMatchAutocompleteText(before, before.length, cfg);
  }

  private _acceptRichAc(
    ed: HTMLElement,
    m: ComposerAcMatch,
    insert: string,
  ): void {
    const sel = window.getSelection();
    if (!sel || sel.rangeCount === 0) return;
    const resolved = cmpResolveCaretTextNode(ed, sel.getRangeAt(0));
    if (!resolved) return;
    const tn = resolved.node;
    const off = resolved.offset;
    const tokLen = m.end - m.start;
    if (tokLen <= 0 || off < tokLen) return;
    const before = tn.data.slice(0, off - tokLen);
    const after = tn.data.slice(off);
    const needsSpace = !after.startsWith(' ') && !after.startsWith('\u00A0');
    const ins = insert + (needsSpace ? ' ' : '');
    tn.data = before + ins + after;
    const nextOff = before.length + ins.length;
    const nr = document.createRange();
    nr.setStart(tn, nextOff);
    nr.collapse(true);
    sel.removeAllRanges();
    sel.addRange(nr);
  }

  private _restoreDraft(
    ta: HTMLTextAreaElement | null,
    ed: HTMLElement | null,
    draftKey: string | null,
    savedDraft: ComposerDraft | undefined,
    maxPx: number,
  ): void {
    if (!savedDraft) {
      if (ta) requestAnimationFrame(() => cmpAutoGrow(ta, maxPx));
      return;
    }
    if (ed) {
      renderMarkdownToRichDom(savedDraft.value || '', ed);
      cmpNormalizeEmptyRich(ed);
      requestAnimationFrame(() => {
        if (activeComposerKey === draftKey) {
          ed.focus();
          cmpPlaceCaretAtEnd(ed);
        }
      });
      return;
    }
    if (!ta) return;
    ta.value = savedDraft.value || '';
    requestAnimationFrame(() => {
      cmpAutoGrow(ta, maxPx);
      if (activeComposerKey === draftKey) {
        ta.focus();
        const s = savedDraft.start ?? ta.value.length;
        const e = savedDraft.end ?? s;
        try {
          ta.setSelectionRange(s, e);
        } catch {
          // Selection range may throw if detached before RAF runs.
        }
      }
    });
  }

  private async _runSubmit(
    ta: HTMLTextAreaElement | null,
    ed: HTMLElement | null,
    btn: HTMLButtonElement,
    draftKey: string | null,
    maxPx: number,
    closeAc: () => void,
    syncSendClass: () => void,
  ): Promise<void> {
    const raw = this.value;
    const trimmed = raw.trim();
    const pending = this._attachments.slice();
    const isDisabled = ta ? ta.disabled : btn.disabled;
    if ((!trimmed && pending.length === 0) || isDisabled) return;
    const onSubmit = this._cfg.onSubmit || this.onSubmit;
    const backupDraft: ComposerDraft | null = draftKey
      ? {
          value: raw,
          start: ta ? ta.selectionStart : null,
          end: ta ? ta.selectionEnd : null,
          toolbarOpen: this._toolbarOpen,
          attachments: pending,
        }
      : null;
    if (draftKey) deleteComposerDraft(draftKey);
    closeAc();
    this._lastInlineUndo = null;
    if (ed) {
      ed.innerHTML = '';
    } else if (ta) {
      ta.value = '';
      cmpAutoGrow(ta, maxPx);
      ta.disabled = true;
    }
    this._clearAttachments(true);
    syncSendClass();
    btn.disabled = true;
    const restoreFailed = (): void => {
      if (draftKey && backupDraft) setComposerDraft(draftKey, backupDraft);
      if (this.isConnected) {
        if (ed) {
          renderMarkdownToRichDom(raw, ed);
          cmpNormalizeEmptyRich(ed);
        } else if (ta) {
          ta.value = raw;
          cmpAutoGrow(ta, maxPx);
        }
        this._attachments = pending.slice();
        const bar = this.querySelector(
          '[data-cmp-attach-bar]',
        ) as HTMLElement | null;
        if (bar && this._attachments.length) {
          this._renderAttachmentBar(bar, () => {}, syncSendClass);
        }
        syncSendClass();
      }
    };
    try {
      let ok = true;
      if (typeof onSubmit === 'function') {
        const res = await onSubmit(trimmed, raw, pending);
        if (res === false) ok = false;
      } else {
        this.dispatchEvent(
          new CustomEvent('imp-submit', {
            detail: {value: trimmed, raw, attachments: pending},
            bubbles: true,
          }),
        );
      }
      if (ok) {
        for (const att of pending) {
          if (att.previewUrl && att.previewUrl.startsWith('blob:')) {
            URL.revokeObjectURL(att.previewUrl);
          }
        }
      } else {
        restoreFailed();
      }
    } catch (err) {
      restoreFailed();
      throw err;
    } finally {
      if (ed) ed.setAttribute('contenteditable', 'true');
      if (ta) ta.disabled = false;
      btn.disabled = false;
    }
  }

  private _bindRichHandlers(
    ed: HTMLElement,
    btn: HTMLButtonElement,
    saveDraft: () => void,
    renderAc: () => void,
    closeAc: () => void,
    acceptAc: (idx: number) => void,
    syncSendClass: () => void,
    submit: () => Promise<void>,
    onBlur: (ev: FocusEvent) => void,
  ): void {
    ed.addEventListener('focus', () => {
      const dk = this._draftKey();
      if (dk) activeComposerKey = dk;
    });
    ed.addEventListener('blur', onBlur);
    ed.addEventListener('compositionstart', () => {
      this._isComposing = true;
    });
    ed.addEventListener('compositionend', () => {
      this._isComposing = false;
      ed.dispatchEvent(new Event('input', {bubbles: true}));
    });
    ed.addEventListener('input', () => {
      if (this._isComposing) return;
      cmpSweepEditorSentinels(ed);
      const convertedBlock = cmpRichTryBlockTrigger(
        ed,
        false,
        Boolean(this._cfg.disableLeadingQuoteTrigger),
      );
      if (convertedBlock) {
        this._lastInlineUndo = null;
      } else {
        const undo = cmpRichTryInlineTrigger(ed);
        if (undo) this._lastInlineUndo = undo;
      }
      cmpNormalizeEmptyRich(ed);
      saveDraft();
      renderAc();
      syncSendClass();
    });
    ed.addEventListener('keyup', saveDraft);
    ed.addEventListener('mouseup', () => {
      this._lastInlineUndo = null;
      saveDraft();
    });
    ed.addEventListener('keydown', (e: KeyboardEvent) => {
      if (this._acMatch && this._acMatch.items.length > 0) {
        const len = this._acMatch.items.length;
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          this._acIndex = (this._acIndex + 1) % len;
          renderAc();
          return;
        }
        if (e.key === 'ArrowUp') {
          e.preventDefault();
          this._acIndex = (this._acIndex - 1 + len) % len;
          renderAc();
          return;
        }
        if (e.key === 'Enter' || e.key === 'Tab') {
          e.preventDefault();
          acceptAc(this._acIndex);
          return;
        }
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          closeAc();
          return;
        }
      }
      if (e.key === 'Backspace') {
        if (this._lastInlineUndo) {
          const undo = this._lastInlineUndo;
          this._lastInlineUndo = null;
          if (cmpRichApplyInlineUndo(undo)) {
            e.preventDefault();
            cmpNormalizeEmptyRich(ed);
            saveDraft();
            renderAc();
            syncSendClass();
            return;
          }
        }
        if (cmpRichHandleBackspaceUnwrap(ed)) {
          e.preventDefault();
          saveDraft();
          renderAc();
          syncSendClass();
          return;
        }
      } else if (
        e.key !== 'Shift' &&
        e.key !== 'Control' &&
        e.key !== 'Meta' &&
        e.key !== 'Alt'
      ) {
        this._lastInlineUndo = null;
      }
      const mobileNewline =
        e.key === 'Enter' &&
        !e.shiftKey &&
        !e.metaKey &&
        !e.ctrlKey &&
        cmpIsMobileViewport();
      if (e.key === 'Enter' && (e.shiftKey || mobileNewline)) {
        e.preventDefault();
        if (
          !cmpRichTryBlockTrigger(
            ed,
            true,
            Boolean(this._cfg.disableLeadingQuoteTrigger),
          )
        ) {
          cmpRichHandleShiftEnter(ed);
        }
        cmpNormalizeEmptyRich(ed);
        saveDraft();
        renderAc();
        syncSendClass();
        return;
      }
      if (e.key === 'Enter' && (!e.shiftKey || e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        if (
          !e.shiftKey &&
          !e.metaKey &&
          !e.ctrlKey &&
          cmpRichTryBlockTrigger(
            ed,
            true,
            Boolean(this._cfg.disableLeadingQuoteTrigger),
          )
        ) {
          saveDraft();
          syncSendClass();
          return;
        }
        void submit();
      }
    });
    btn.addEventListener('click', () => {
      void submit();
    });
  }

  private _bindInputHandlers(
    ta: HTMLTextAreaElement,
    btn: HTMLButtonElement,
    rich: boolean,
    maxPx: number,
    saveDraft: () => void,
    renderAc: () => void,
    closeAc: () => void,
    acceptAc: (idx: number) => void,
    syncSendClass: () => void,
    submit: () => Promise<void>,
    onBlur: (ev: FocusEvent) => void,
  ): void {
    ta.addEventListener('focus', () => {
      const dk = this._draftKey();
      if (dk) activeComposerKey = dk;
    });
    ta.addEventListener('blur', onBlur);
    ta.addEventListener('input', () => {
      const val = ta.value || '';
      const cur =
        typeof ta.selectionStart === 'number' ? ta.selectionStart : val.length;
      const selEnd =
        typeof ta.selectionEnd === 'number' ? ta.selectionEnd : cur;
      if (cur === selEnd && !cmpCursorInCode(val.slice(0, cur))) {
        const scM = val
          .slice(0, cur)
          .match(/(^|[\s(\[{])(:([a-zA-Z0-9_+-]+):)$/);
        if (scM) {
          const hit = cmpFindEmojiByShortcode(scM[3]);
          if (hit) {
            const start = cur - scM[2].length;
            ta.value = val.slice(0, start) + hit.emoji + val.slice(cur);
            const nextPos = start + hit.emoji.length;
            try {
              ta.setSelectionRange(nextPos, nextPos);
            } catch {
              // Ignore selection errors.
            }
            cmpRecordRecentEmoji(hit.emoji);
          }
        }
      }
      cmpAutoGrow(ta, maxPx);
      saveDraft();
      renderAc();
      syncSendClass();
    });
    ta.addEventListener('keyup', saveDraft);
    ta.addEventListener('mouseup', saveDraft);
    ta.addEventListener('keydown', (e: KeyboardEvent) => {
      if (this._acMatch && this._acMatch.items.length > 0) {
        const len = this._acMatch.items.length;
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          this._acIndex = (this._acIndex + 1) % len;
          renderAc();
          return;
        }
        if (e.key === 'ArrowUp') {
          e.preventDefault();
          this._acIndex = (this._acIndex - 1 + len) % len;
          renderAc();
          return;
        }
        if (e.key === 'Enter' || e.key === 'Tab') {
          e.preventDefault();
          acceptAc(this._acIndex);
          return;
        }
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          closeAc();
          return;
        }
      }
      const mobileNewline =
        e.key === 'Enter' &&
        rich &&
        !e.shiftKey &&
        !e.metaKey &&
        !e.ctrlKey &&
        cmpIsMobileViewport();
      if (
        e.key === 'Enter' &&
        (e.shiftKey || mobileNewline) &&
        rich &&
        cmpContinueListOnShiftEnter(ta)
      ) {
        e.preventDefault();
        return;
      }
      if (e.key === 'Enter' && mobileNewline) {
        e.preventDefault();
        cmpInsertAtCursor(ta, '\n');
        return;
      }
      if (e.key === 'Enter' && (!e.shiftKey || e.metaKey || e.ctrlKey)) {
        e.preventDefault();
        void submit();
      }
    });
    btn.addEventListener('click', () => {
      void submit();
    });
  }

  private _wireAttachments(
    inputEl: HTMLElement,
    attachBar: HTMLElement,
    actionBar: HTMLElement,
    saveDraft: () => void,
    syncSendClass: () => void,
  ): HTMLInputElement {
    const addFiles = (files: FileList | File[]): void => {
      for (const file of Array.from(files)) {
        const mimeType = file.type || 'application/octet-stream';
        const isImage = mimeType.startsWith('image/');
        const previewUrl =
          isImage && typeof URL.createObjectURL === 'function'
            ? URL.createObjectURL(file)
            : undefined;
        this._attachments.push({
          id: `${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
          file,
          name: file.name || 'attachment',
          mimeType,
          size: file.size,
          isImage,
          previewUrl,
        });
      }
      this._renderAttachmentBar(attachBar, saveDraft, syncSendClass);
    };

    const hiddenInput = cmpMakeEl('input', {
      type: 'file',
      multiple: '1',
      class: 'imp-cmp-file-input',
      hidden: '1',
    });
    hiddenInput.addEventListener('change', () => {
      if (hiddenInput.files && hiddenInput.files.length) {
        addFiles(hiddenInput.files);
        hiddenInput.value = '';
      }
    });
    const attachBtn = actionBar.querySelector(
      '[data-cmp-act="attach"]',
    ) as HTMLButtonElement | null;
    if (attachBtn)
      attachBtn.addEventListener('click', () => hiddenInput.click());

    this.addEventListener('dragenter', (e) => {
      e.preventDefault();
      this.classList.add('is-dragover');
    });
    this.addEventListener('dragover', (e) => {
      e.preventDefault();
      this.classList.add('is-dragover');
    });
    this.addEventListener('dragleave', (e) => {
      if (!this.contains(e.relatedTarget as Node | null))
        this.classList.remove('is-dragover');
    });
    this.addEventListener('drop', (e) => {
      e.preventDefault();
      this.classList.remove('is-dragover');
      if (e.dataTransfer?.files?.length) addFiles(e.dataTransfer.files);
    });
    inputEl.addEventListener('paste', (e: ClipboardEvent) => {
      const files: File[] = [];
      for (const item of Array.from(e.clipboardData?.items || [])) {
        if (item.kind === 'file') {
          const f = item.getAsFile();
          if (f) files.push(f);
        }
      }
      if (files.length) {
        e.preventDefault();
        addFiles(files);
        return;
      }
      if (this._ed) {
        const plain = e.clipboardData?.getData('text/plain');
        if (typeof plain === 'string' && plain.length > 0) {
          e.preventDefault();
          this._insertText(plain);
        }
      }
    });
    return hiddenInput;
  }

  private _clearAttachments(preserveBlobs = false): void {
    if (!preserveBlobs) {
      for (const att of this._attachments) {
        if (att.previewUrl && att.previewUrl.startsWith('blob:')) {
          URL.revokeObjectURL(att.previewUrl);
        }
      }
    }
    this._attachments = [];
    const bar = this.querySelector(
      '[data-cmp-attach-bar]',
    ) as HTMLElement | null;
    if (bar) {
      bar.innerHTML = '';
      bar.classList.add('hidden');
    }
  }

  private _renderAttachmentBar(
    bar: HTMLElement,
    saveDraft: () => void,
    syncSendClass: () => void,
    persist = true,
  ): void {
    bar.innerHTML = '';
    if (!this._attachments.length) {
      bar.classList.add('hidden');
      if (persist) saveDraft();
      syncSendClass();
      return;
    }
    bar.classList.remove('hidden');
    this._attachments.forEach((att, idx) => {
      const chip = cmpMakeEl('div', {
        class: 'imp-cmp-attach-chip',
        'data-attach-idx': String(idx),
      });
      if (att.isImage && att.previewUrl) {
        chip.appendChild(
          cmpMakeEl('img', {
            class: 'imp-cmp-attach-thumb',
            src: att.previewUrl,
            alt: att.name,
          }),
        );
      } else {
        chip.appendChild(
          cmpMakeEl('span', {class: 'imp-cmp-attach-kind'}, 'FILE'),
        );
      }
      chip.append(
        cmpMakeEl('span', {class: 'imp-cmp-attach-name'}, att.name),
        cmpMakeEl(
          'span',
          {class: 'imp-cmp-attach-size'},
          cmpFmtBytes(att.size),
        ),
      );
      const rm = cmpMakeEl(
        'button',
        {
          type: 'button',
          class: 'imp-cmp-attach-rm',
          'data-remove-attach': String(idx),
          'aria-label': `Remove ${att.name}`,
        },
        '×',
      );
      rm.addEventListener('click', () => {
        const [removed] = this._attachments.splice(idx, 1);
        if (removed?.previewUrl?.startsWith('blob:'))
          URL.revokeObjectURL(removed.previewUrl);
        this._renderAttachmentBar(bar, saveDraft, syncSendClass);
      });
      chip.appendChild(rm);
      bar.appendChild(chip);
    });
    if (persist) saveDraft();
    syncSendClass();
  }

  private _buildFmtBar(
    ta: HTMLTextAreaElement | null,
    ed: HTMLElement | null,
    saveDraft: () => void,
    syncSendClass: () => void,
  ): HTMLElement {
    const bar = cmpMakeEl('div', {
      class: `imp-cmp-fmt-bar${this._toolbarOpen ? '' : ' hidden'}`,
      role: 'toolbar',
      'aria-label': 'Formatting options',
      'data-cmp-fmt-bar': '1',
    });
    for (const def of CMP_FMT_BUTTONS) {
      const b = cmpMakeEl('button', {
        type: 'button',
        class: `imp-cmp-fmt-btn imp-cmp-fmt-${def.kind}`,
        'data-fmt': def.kind,
        title: def.title,
        'aria-label': def.title,
      });
      if (def.svgPaths && def.svgPaths.length) {
        b.appendChild(cmpMakeStrokeSvg(def.svgPaths, 14));
      } else {
        b.textContent = def.label;
      }
      b.addEventListener('mousedown', (e) => e.preventDefault());
      b.addEventListener('click', () => {
        this._lastInlineUndo = null;
        if (ed) {
          cmpRichApplyToolbarFormat(ed, def.kind);
          cmpNormalizeEmptyRich(ed);
          saveDraft();
          syncSendClass();
        } else if (ta) {
          cmpApplyFormat(ta, def.kind);
        }
      });
      bar.appendChild(b);
      if (def.sepAfter)
        bar.appendChild(cmpMakeEl('span', {class: 'imp-cmp-sep'}));
    }
    return bar;
  }

  private _buildRichRowAndTools(
    ta: HTMLTextAreaElement | null,
    ed: HTMLElement | null,
    inputTarget: HTMLElement,
    fmtBar: HTMLElement,
    sendBtn: HTMLButtonElement,
    submit: () => Promise<void>,
    saveDraft: () => void,
    syncSendClass: () => void,
  ): {
    mainRow: HTMLElement;
    toolsPop: HTMLElement;
    emojiPop: HTMLElement;
    sendMenu: HTMLElement;
    fmtToggle: HTMLButtonElement;
    closeToolsPop: (immediate?: boolean) => void;
  } {
    const mainRow = cmpMakeEl('div', {
      class: 'imp-cmp-main-row',
      'data-cmp-main-row': '1',
    });
    const toolsPop = cmpMakeEl('div', {
      class: 'imp-cmp-tools-pop hidden',
      role: 'toolbar',
      'aria-label': 'Composer tools',
      'data-cmp-tools-pop': '1',
    });

    const moreBtn = cmpMakeEl('button', {
      type: 'button',
      class: 'imp-cmp-tool-btn imp-cmp-more-btn',
      'data-cmp-act': 'more',
      'aria-haspopup': 'toolbar',
      'aria-expanded': 'false',
      title: 'More tools (attach, emoji, mention, voice)',
      'aria-label': 'More composer tools',
    });
    moreBtn.appendChild(cmpMakeStrokeSvg(CMP_TOOL_ICONS.more));

    const closeToolsPop = (immediate = false): void => {
      moreBtn.classList.remove('is-open');
      moreBtn.setAttribute('aria-expanded', 'false');
      if (immediate) {
        cancelMotion(toolsPop);
        toolsPop.classList.add('hidden');
      } else {
        cmpDismissPopover(toolsPop);
      }
    };

    const attachBtn = cmpMakeEl('button', {
      type: 'button',
      class: 'imp-cmp-tool-btn',
      'data-cmp-act': 'attach',
      title: 'Attach image or file',
      'aria-label': 'Attach image or file',
    });
    attachBtn.appendChild(cmpMakeStrokeSvg(CMP_TOOL_ICONS.attach));
    attachBtn.addEventListener('click', () => closeToolsPop(true));

    const fmtToggle = cmpMakeEl('button', {
      type: 'button',
      class: `imp-cmp-tool-btn${this._toolbarOpen ? ' active' : ''}`,
      'data-cmp-act': 'fmt',
      'aria-pressed': this._toolbarOpen ? 'true' : 'false',
      title: 'Toggle formatting toolbar',
      'aria-label': 'Toggle formatting toolbar',
    });
    fmtToggle.appendChild(cmpMakeStrokeSvg(CMP_TOOL_ICONS.fmt));
    fmtToggle.addEventListener('mousedown', (e) => e.preventDefault());
    fmtToggle.addEventListener('click', () => {
      closeToolsPop(true);
      this._toolbarOpen = !this._toolbarOpen;
      if (fmtBar.isConnected) {
        void animateHeight(fmtBar, this._toolbarOpen, {
          durationMs: this._toolbarOpen ? 160 : 140,
          hiddenClass: 'hidden',
        });
      } else {
        fmtBar.classList.toggle('hidden', !this._toolbarOpen);
      }
      fmtToggle.classList.toggle('active', this._toolbarOpen);
      fmtToggle.setAttribute(
        'aria-pressed',
        this._toolbarOpen ? 'true' : 'false',
      );
      saveDraft();
    });

    const {emojiPop, resetEmojiPop} = cmpBuildEmojiPopover(
      (ch) => this._insertText(ch),
      () => this._focusEditor(),
    );
    const emojiBtn = cmpMakeEl('button', {
      type: 'button',
      class: 'imp-cmp-tool-btn',
      'data-cmp-act': 'emoji',
      title: 'Insert emoji',
      'aria-label': 'Insert emoji',
    });
    emojiBtn.appendChild(cmpMakeStrokeSvg(CMP_TOOL_ICONS.emoji));

    const mentionBtn = cmpMakeEl('button', {
      type: 'button',
      class: 'imp-cmp-tool-btn',
      'data-cmp-act': 'mention',
      title: 'Mention agent or role (@)',
      'aria-label': 'Mention agent or role',
    });
    mentionBtn.appendChild(cmpMakeStrokeSvg(CMP_TOOL_ICONS.mention));
    mentionBtn.addEventListener('mousedown', (e) => e.preventDefault());
    mentionBtn.addEventListener('click', () => {
      closeToolsPop(true);
      if (ed) {
        const block =
          cmpGetActiveRichBlock(
            ed,
            window.getSelection()?.anchorNode || null,
          ) || ed;
        const before = cmpGetTextBeforeCaretIn(block) || '';
        this._insertText(before && !/[\s(\[{]$/.test(before) ? ' @' : '@');
      } else if (ta) {
        const pos =
          typeof ta.selectionStart === 'number'
            ? ta.selectionStart
            : ta.value.length;
        const before = ta.value.slice(0, pos);
        cmpInsertAtCursor(ta, before && !/[\s(\[{]$/.test(before) ? ' @' : '@');
      }
    });

    const dictateBtn = cmpBuildDictateBtn(
      (text) =>
        this._insertText(
          (this.value && !/\s$/.test(this.value) ? ' ' : '') + text,
        ),
      (rec) => {
        this._recognition = rec;
      },
      () => this._recognition,
      (recording) => {
        moreBtn.classList.toggle('is-recording', recording);
      },
    );
    toolsPop.append(attachBtn, emojiBtn, mentionBtn, dictateBtn);

    const sendMenu = cmpBuildSendMenu((act) => {
      if (act === 'send') void submit();
      else if (act === 'newline') {
        if (ed) {
          ed.focus();
          cmpRichHandleShiftEnter(ed);
          saveDraft();
          syncSendClass();
        } else if (ta) {
          cmpInsertAtCursor(ta, '\n');
        }
      } else if (act === 'clear') {
        this.value = '';
        this._clearAttachments();
        saveDraft();
        syncSendClass();
      }
    });

    moreBtn.addEventListener('mousedown', (e) => e.preventDefault());
    moreBtn.addEventListener('click', () => {
      cmpDismissPopover(emojiPop);
      const menuEl = sendMenu as ImpMenuElement;
      if (typeof menuEl.close === 'function') menuEl.close(false);
      else cmpDismissPopover(sendMenu);
      const willOpen =
        toolsPop.classList.contains('hidden') ||
        toolsPop.dataset.motionLeaving === '1';
      if (willOpen) {
        cancelMotion(toolsPop);
        toolsPop.classList.remove('hidden');
        setPopoverOrigin(toolsPop, moreBtn);
        moreBtn.classList.add('is-open');
        moreBtn.setAttribute('aria-expanded', 'true');
        animateEnter(toolsPop, 'pop', {direction: 'up'});
      } else {
        closeToolsPop();
      }
    });

    emojiBtn.addEventListener('mousedown', (e) => e.preventDefault());
    emojiBtn.addEventListener('click', () => {
      const originTarget = emojiBtn.offsetWidth > 0 ? emojiBtn : moreBtn;
      closeToolsPop(true);
      const menuEl = sendMenu as ImpMenuElement;
      if (typeof menuEl.close === 'function') menuEl.close(false);
      else cmpDismissPopover(sendMenu);
      const willOpen =
        emojiPop.classList.contains('hidden') ||
        emojiPop.dataset.motionLeaving === '1';
      if (willOpen && ed) {
        const sel = window.getSelection();
        this._savedRichRange =
          sel && sel.rangeCount > 0 && ed.contains(sel.anchorNode)
            ? sel.getRangeAt(0).cloneRange()
            : null;
      }
      if (willOpen) {
        cancelMotion(emojiPop);
        emojiPop.classList.remove('hidden');
        setPopoverOrigin(emojiPop, originTarget);
        resetEmojiPop();
        animateEnter(emojiPop, 'pop', {direction: 'up'});
      } else {
        cmpDismissPopover(emojiPop);
      }
    });

    const caretBtn = cmpMakeEl('button', {
      type: 'button',
      class: 'imp-cmp-send-caret',
      'data-cmp-act': 'send-menu',
      title: 'Send options',
      'aria-label': 'Send options',
      'aria-haspopup': 'menu',
      'aria-expanded': 'false',
    });
    caretBtn.appendChild(createIcon('chevron-down', 13));
    caretBtn.addEventListener('click', () => {
      if (cmpIsMobileViewport()) return;
      closeToolsPop(true);
      cmpDismissPopover(emojiPop);
      const menuEl = sendMenu as ImpMenuElement;
      if (
        typeof menuEl.open === 'function' &&
        typeof menuEl.close === 'function'
      ) {
        if (menuEl.isOpen()) {
          menuEl.close();
        } else {
          sendMenu.classList.remove('hidden');
          menuEl.open(caretBtn);
        }
        return;
      }
      const willOpen =
        sendMenu.classList.contains('hidden') ||
        sendMenu.dataset.motionLeaving === '1';
      if (willOpen) {
        cancelMotion(sendMenu);
        sendMenu.classList.remove('hidden');
        setPopoverOrigin(sendMenu, caretBtn);
        animateEnter(sendMenu, 'pop', {direction: 'up'});
      } else {
        cmpDismissPopover(sendMenu);
      }
    });

    const sendGroup = cmpMakeEl('div', {class: 'imp-cmp-send-group'});
    sendGroup.append(sendBtn, caretBtn);
    const rowEnd = cmpMakeEl('div', {class: 'imp-cmp-row-end'});
    rowEnd.append(fmtToggle, sendGroup);
    mainRow.append(moreBtn, inputTarget, rowEnd);
    return {mainRow, toolsPop, emojiPop, sendMenu, fmtToggle, closeToolsPop};
  }
}

/**
 * Create an auto-growing multi-line composer element.
 * @param {!Object} cfg Composer configuration options.
 * @return {!HTMLElement} Composer custom element.
 */
export function createComposer(cfg: ComposerConfig): ImpComposer {
  const el = document.createElement('imp-composer') as ImpComposer;
  el.config = cfg;
  return el;
}
