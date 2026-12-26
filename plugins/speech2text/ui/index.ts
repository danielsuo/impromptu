import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client';
import { type CommandSpec, type Dispatcher } from '@imp/core/dispatch';
import { hasOpenOverlay, isElementInert } from '@imp/core/focus';
import type { KeyEngine } from '@imp/core/key';
import { attachPress } from '@imp/core/press';
import { type ReadonlySignal, effect } from '@imp/core/reactive';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import type { ImpOmnibox } from '@imp/components/omnibox';
import {
  type DictationInputElement,
  type DictationTarget,
  observeDictationTargets,
  scrollSelectionIntoView,
} from '@imp/components/omnibox_helpers';
import { toast } from '@imp/components/toast';
import {
  type DictationEnv,
  type DictationUiState,
  type Speech2TextConfig,
  type Speech2TextController,
  type TextInputSurface,
  createSpeech2TextController,
  readSpeech2TextConfig,
} from './dictation';

export * from './dictation';

export interface Speech2TextWorkbenchLike {
  readonly client?: ImpClient;
  readonly omnibox: {
    readonly element?: ImpOmnibox;
    readonly root?: HTMLElement;
  };
  readonly dispatcher: Dispatcher;
  readonly keyEngine?: Pick<KeyEngine, 'chordsFor' | 'formatChord'>;
  readonly settingsSnapshot: ReadonlySignal<unknown>;
  readonly disabledPlugins?: ReadonlySignal<readonly string[]>;
  readonly syncPhase?: ReadonlySignal<string>;
  readonly state?: {
    readonly sync?: ReadonlySignal<{ readonly phase?: string; readonly authRequired?: boolean }>;
  };
  readonly thread: ReadonlySignal<string>;
  readonly toast?: (opts: {
    readonly title: string;
    readonly tone: 'danger' | 'warn' | 'info' | 'ok' | 'neutral';
    readonly durationMs?: number;
  }) => unknown;
  registerPlugin(contribution: {
    readonly plugin: string;
    readonly commands?: readonly CommandSpec[];
  }): () => void;
}

export interface Speech2TextMountHandle {
  readonly controller: Speech2TextController;
  readonly micButton: HTMLButtonElement;
  readonly statusEl: HTMLSpanElement;
  destroy(): void;
}

export interface Speech2TextSurfaceOptions {
  readonly client?: ImpClient;
  readonly initialConfig: Speech2TextConfig;
  readonly env?: DictationEnv;
  readonly statusFallback?: HTMLElement;
  readonly onError?: (message: string) => void;
  readonly onBeforeStart?: () => void;
  readonly getShortcutHint?: () => string;
}

export interface Speech2TextSurfaceHandle extends Speech2TextMountHandle {
  readonly root: HTMLElement;
  getUiState(): DictationUiState;
  toggle(): boolean;
  cancelActive(): boolean;
}

interface FallbackSelection {
  readonly value: string;
  readonly start: number;
  readonly end: number;
}

function scrollDictatedCursorIntoView(inp: DictationInputElement, cursorPos: number, len: number): void {
  const maxScroll = inp.scrollHeight - inp.clientHeight;
  if (maxScroll <= 0) return;
  if (len === 0 || cursorPos >= len) {
    inp.scrollTop = maxScroll;
    return;
  }
  if (inp.isContentEditable && inp.ownerDocument?.activeElement === inp) {
    scrollSelectionIntoView(inp);
    return;
  }
  const approxTop = Math.round((cursorPos / len) * inp.scrollHeight);
  if (approxTop > inp.scrollTop + inp.clientHeight - 24) {
    inp.scrollTop = Math.min(maxScroll, Math.max(0, approxTop - inp.clientHeight + 24));
  } else if (approxTop < inp.scrollTop) {
    inp.scrollTop = Math.max(0, approxTop);
  }
}

function makeSurface(
  getInput: () => DictationInputElement,
  fallbackSel: WeakMap<DictationInputElement, FallbackSelection>,
  setApplying: (applying: boolean) => void,
): TextInputSurface {
  return {
    getValue: () => getInput().value,
    setValue: (next: string, cursorPos: number) => {
      const inp = getInput();
      inp.value = next;
      const actual = inp.value;
      const clamped = Math.max(0, Math.min(actual.length, cursorPos));
      let applied = false;
      try {
        inp.setSelectionRange(clamped, clamped);
        applied = inp.selectionStart === clamped && inp.selectionEnd === clamped;
      } catch {}
      if (applied) {
        fallbackSel.delete(inp);
      } else {
        fallbackSel.set(inp, { value: actual, start: clamped, end: clamped });
      }
      setApplying(true);
      try {
        inp.dispatchEvent(new Event('input', { bubbles: true }));
        scrollDictatedCursorIntoView(inp, clamped, actual.length);
      } finally {
        setApplying(false);
      }
    },
    getSelection: () => {
      const inp = getInput();
      const fb = fallbackSel.get(inp);
      if (fb) {
        const val = inp.value;
        if (fb.value === val) {
          return { start: fb.start, end: fb.end };
        }
        return {
          start: inp.selectionStart ?? val.length,
          end: inp.selectionEnd ?? val.length,
        };
      }
      const start = inp.selectionStart;
      const end = inp.selectionEnd;
      if (start !== null && end !== null) {
        return { start, end };
      }
      const len = inp.value.length;
      return { start: start ?? len, end: end ?? len };
    },
  };
}

/** Attaches the shared microphone button, status indicator, and dictation controller to one composer target. */
export function attachSpeech2TextSurface(
  target: DictationTarget,
  opts: Speech2TextSurfaceOptions,
): Speech2TextSurfaceHandle | null {
  const firstInput = target.inputs[0];
  const actions = target.insertBefore.parentElement;
  if (!firstInput || !actions) return null;

  defineIcon();
  const { root, inputs } = target;
  const doc = root.ownerDocument;
  const ac = new AbortController();
  const fallbackSel = new WeakMap<DictationInputElement, FallbackSelection>();
  const isInputFocused = (el: DictationInputElement): boolean => {
    const ae = doc.activeElement;
    return Boolean(ae && (ae === el || el.contains(ae)));
  };
  const matchInput = (candidate: Element | null): DictationInputElement | undefined =>
    candidate ? inputs.find((el) => el === candidate || el.contains(candidate)) : undefined;
  let activeInput: DictationInputElement = matchInput(doc.activeElement) ?? firstInput;
  let controller: Speech2TextController | null = null;
  const syncActiveInput = (candidate: Element | null = doc.activeElement): DictationInputElement => {
    const match = matchInput(candidate);
    if (match && match !== activeInput) {
      activeInput = match;
      controller?.syncExternalChange(true);
    }
    return activeInput;
  };
  const captureSelection = (inp: DictationInputElement): { readonly start: number; readonly end: number } | null => {
    const start = inp.selectionStart;
    const end = inp.selectionEnd;
    if (start === null || end === null) return null;
    return { start, end };
  };
  const blurInputPreservingSelection = (inp: DictationInputElement): void => {
    const sel = captureSelection(inp);
    inp.blur();
    if (sel) {
      let preserved = inp.selectionStart === sel.start && inp.selectionEnd === sel.end;
      if (!preserved) {
        try {
          inp.setSelectionRange(sel.start, sel.end);
          preserved = inp.selectionStart === sel.start && inp.selectionEnd === sel.end;
        } catch {}
      }
      if (preserved) {
        fallbackSel.delete(inp);
      } else {
        fallbackSel.set(inp, { value: inp.value, start: sel.start, end: sel.end });
      }
    }
  };

  const micBtn = doc.createElement('button');
  micBtn.type = 'button';
  micBtn.className = 'imp-s2t-mic';
  micBtn.dataset['part'] = 'mic';
  micBtn.setAttribute('aria-label', 'Dictate');
  micBtn.setAttribute('aria-pressed', 'false');
  micBtn.title = 'Dictate voice input';
  const micIcon = doc.createElement('imp-icon') as ImpIcon;
  micIcon.name = 'mic';
  micIcon.size = 'md';
  micBtn.appendChild(micIcon);
  actions.insertBefore(micBtn, target.insertBefore);

  const metaEl = target.statusContainer ?? null;
  const statusEl = doc.createElement('span');
  statusEl.className = 'imp-s2t-status';
  statusEl.dataset['part'] = 'speech-status';
  statusEl.setAttribute('role', 'status');
  statusEl.setAttribute('aria-live', 'polite');
  statusEl.hidden = true;
  (metaEl ?? opts.statusFallback ?? root).appendChild(statusEl);

  const syncMetaVisibility = (): void => {
    if (!metaEl) return;
    let allHidden = true;
    for (const child of Array.from(metaEl.children)) {
      if (!(child as HTMLElement).hidden) {
        allHidden = false;
        break;
      }
    }
    metaEl.hidden = allHidden;
  };

  let lastUi: DictationUiState = {
    phase: 'idle',
    enabled: true,
    supported: true,
    message: '',
    errorId: 0,
  };
  let lastToastErrorId = 0;
  let lastActive = false;
  let lastHint = '';

  const applyUiState = (st: DictationUiState): void => {
    lastUi = st;
    const isRec = st.phase === 'recording';
    const isBusy = st.phase === 'transcribing';
    const isErr = st.phase === 'error';
    const isActive = st.enabled && (isRec || isBusy);
    const isOff = st.offline === true;
    micBtn.hidden = !st.enabled;
    root.toggleAttribute('data-dictating', isActive);
    micBtn.disabled = !st.enabled || (!st.supported && !isRec) || isBusy || (isOff && !isRec);
    micBtn.dataset['recording'] = isRec ? 'true' : 'false';
    micBtn.dataset['busy'] = isBusy ? 'true' : 'false';
    micBtn.setAttribute('aria-pressed', isRec ? 'true' : 'false');
    micBtn.setAttribute(
      'aria-label',
      isRec
        ? 'Stop dictation'
        : isOff
          ? 'Dictate (Unavailable offline)'
          : !st.supported
            ? 'Speech recognition unavailable'
            : 'Dictate',
    );
    const hint = opts.getShortcutHint?.() ?? '';
    lastHint = hint;
    const withHint = (base: string): string => (hint ? `${base} (${hint})` : base);
    micBtn.title = isRec
      ? withHint('Stop dictation')
      : isOff
        ? 'Unavailable offline'
        : !st.supported
          ? 'Speech recognition unavailable in this browser'
          : isBusy
            ? 'Transcribing audio…'
            : isErr && st.message
              ? st.message
              : withHint('Dictate voice input');
    micIcon.name = isRec ? 'square' : st.supported && !isOff ? 'mic' : 'mic-off';

    if (isErr && st.errorId > lastToastErrorId) {
      lastToastErrorId = st.errorId;
      opts.onError?.(st.message);
    }

    const statusText = isErr ? '' : st.message;
    statusEl.textContent = statusText;
    statusEl.hidden = !st.enabled || statusText.length === 0;
    statusEl.dataset['tone'] = isRec ? 'recording' : isErr ? 'error' : 'idle';
    syncMetaVisibility();

    if (isActive !== lastActive) {
      lastActive = isActive;
      target.onActiveChange?.(isActive);
    }
  };

  let applyingSurface = false;
  const ctrl = createSpeech2TextController({
    surface: makeSurface(() => syncActiveInput(), fallbackSel, (v) => { applyingSurface = v; }),
    ...(opts.client ? { client: opts.client } : {}),
    ...(opts.env ? { env: opts.env } : {}),
    initialConfig: opts.initialConfig,
    onStateChange: applyUiState,
  });
  controller = ctrl;
  applyUiState(ctrl.getState());

  const toggle = (): boolean => {
    if (!lastUi.enabled || ((!lastUi.supported || lastUi.offline === true) && lastUi.phase !== 'recording')) {
      return false;
    }
    const inp = syncActiveInput();
    const wasActive = ctrl.isActive();
    const hadInputFocus = isInputFocused(inp);
    if (!wasActive) {
      if (hadInputFocus) blurInputPreservingSelection(inp);
      opts.onBeforeStart?.();
    }
    ctrl.toggle();
    if (!wasActive && hadInputFocus && !micBtn.hidden && !micBtn.disabled) {
      micBtn.focus({ preventScroll: true });
    }
    return true;
  };

  const cancelActive = (): boolean => {
    if (!ctrl.isActive()) {
      if (ctrl.isFlushing()) ctrl.cancel();
      return false;
    }
    ctrl.cancel();
    return true;
  };

  micBtn.addEventListener(
    'pointerdown',
    () => {
      const inp = syncActiveInput();
      if (isInputFocused(inp)) {
        const sel = captureSelection(inp);
        if (sel) fallbackSel.set(inp, { value: inp.value, start: sel.start, end: sel.end });
      }
    },
    { passive: true, signal: ac.signal },
  );
  micBtn.addEventListener(
    'click',
    (ev: Event) => {
      ev.stopPropagation();
    },
    { signal: ac.signal },
  );
  attachPress(micBtn, {
    signal: ac.signal,
    disabled: () => micBtn.disabled,
    onPress: () => {
      toggle();
    },
  });

  // Track active-field switches, user edits, and cursor moves without clobbering streaming speech.
  for (const inp of inputs) {
    inp.addEventListener(
      'focus',
      () => {
        fallbackSel.delete(inp);
        syncActiveInput(inp);
      },
      { signal: ac.signal },
    );
    const onExternal = (): void => {
      if (applyingSurface) return;
      fallbackSel.delete(inp);
      if (syncActiveInput() === inp) ctrl.syncExternalChange();
    };
    inp.addEventListener('input', onExternal, { signal: ac.signal });
    inp.addEventListener('keyup', onExternal, { signal: ac.signal });
    inp.addEventListener('pointerup', onExternal, { signal: ac.signal });
    inp.addEventListener('select', onExternal, { signal: ac.signal });
  }
  doc.addEventListener(
    'selectionchange',
    () => {
      const cur = syncActiveInput();
      if (isInputFocused(cur)) {
        fallbackSel.delete(cur);
        ctrl.syncExternalChange();
      }
    },
    { signal: ac.signal },
  );

  // Esc cancels active dictation before focus-scope preemptors or clear-step wipe text,
  // unless the host owns Escape ordering and invokes cancelActive() directly.
  const win = doc.defaultView;
  if (target.handleEscape !== false) {
    const onEscapeKeydown = (ev: KeyboardEvent): void => {
      if (
        ev.key !== 'Escape' ||
        ev.defaultPrevented ||
        ev.isComposing ||
        ev.keyCode === 229 ||
        ev.ctrlKey ||
        ev.metaKey ||
        ev.altKey ||
        ev.shiftKey
      ) {
        return;
      }
      if (!ctrl.isActive()) {
        if (ctrl.isFlushing()) ctrl.cancel();
        return;
      }
      if (isElementInert(root)) return;
      const ae = doc.activeElement;
      const inRoot = ae === syncActiveInput() || (ae !== null && root.contains(ae));
      const atBody = ae === null || ae === doc.body || ae === doc.documentElement;
      if (!inRoot && !(atBody && !hasOpenOverlay(doc))) return;
      ev.preventDefault();
      ev.stopImmediatePropagation();
      ctrl.cancel();
    };
    (win ?? doc).addEventListener('keydown', onEscapeKeydown as EventListener, {
      capture: true,
      signal: ac.signal,
    });
  }
  win?.addEventListener('pagehide', () => ctrl.stopOnSend(), { signal: ac.signal });
  if (opts.getShortcutHint) {
    const getHint = opts.getShortcutHint;
    doc.addEventListener('imp-workbench-keymap', () => {
      if (getHint() !== lastHint) applyUiState(lastUi);
    }, { signal: ac.signal });
  }

  // Stop-on-Send / Command / Close: capture synchronously on the target root itself
  // (ignoring nested popovers/buttons) before draft clears or route switches.
  root.addEventListener(
    'imp-action',
    (ev: Event) => {
      if (ev.target !== root) return;
      const detail = (ev as CustomEvent<{ readonly id?: string }>).detail;
      if (detail?.id === 'submit' || detail?.id === 'command') {
        ctrl.stopOnSend();
      }
    },
    { capture: true, signal: ac.signal },
  );
  root.addEventListener(
    'imp-before-submit',
    (ev: Event) => {
      if (ev.target === root) ctrl.stopOnSend();
    },
    { capture: true, signal: ac.signal },
  );
  root.addEventListener(
    'imp-close',
    (ev: Event) => {
      if (ev.target === root) ctrl.cancel();
    },
    { capture: true, signal: ac.signal },
  );

  let destroyed = false;
  const destroy = (): void => {
    if (destroyed) return;
    destroyed = true;
    ac.abort();
    ctrl.destroy();
    root.removeAttribute('data-dictating');
    micBtn.remove();
    statusEl.remove();
    syncMetaVisibility();
    if (lastActive) {
      lastActive = false;
      target.onActiveChange?.(false);
    }
  };

  return {
    root,
    controller: ctrl,
    micButton: micBtn,
    statusEl,
    getUiState: () => lastUi,
    toggle,
    cancelActive,
    destroy,
  };
}

export function mountSpeech2Text(wb: Speech2TextWorkbenchLike): Speech2TextMountHandle | null {
  const box = wb.omnibox.element;
  if (!box) return null;
  const wrap = wb.omnibox.root ?? box.closest<HTMLElement>('.imp-wb-omnibox') ?? box.parentElement ?? box;
  const inp = box.inputElement;
  const bar = box.querySelector<HTMLElement>('[data-part="bar"]');
  const sendBtn = box.querySelector<HTMLButtonElement>('[data-part="send"]');
  if (!inp || !bar || !sendBtn) return null;

  const doc = box.ownerDocument;
  const win = doc.defaultView;
  const ac = new AbortController();
  const client = wb.client ?? getDefaultImpClient();
  const surfaces = new Set<Speech2TextSurfaceHandle>();

  const isPhaseOffline = (phase: string | undefined): boolean =>
    phase === 'offline' || phase === 'reconnecting';
  const readOffline = (track: boolean): boolean => {
    const wbPhase = wb.syncPhase ? (track ? wb.syncPhase.value : wb.syncPhase.peek()) : undefined;
    const sync = wb.state?.sync ? (track ? wb.state.sync.value : wb.state.sync.peek()) : undefined;
    if (isPhaseOffline(wbPhase) || isPhaseOffline(sync?.phase) || sync?.authRequired === true) return true;
    if (wbPhase === 'live' || sync?.phase === 'live') return false;
    return win?.navigator?.onLine === false;
  };

  const notifyError = (message: string): void => {
    if (!message) return;
    if (wb.toast) {
      wb.toast({ title: message, tone: 'danger', durationMs: 4200 });
      return;
    }
    try {
      toast({ title: message, tone: 'danger', durationMs: 4200, document: doc });
    } catch {}
  };

  const readCfg = (): Speech2TextConfig =>
    readSpeech2TextConfig(wb.settingsSnapshot.peek(), wb.disabledPlugins?.peek());

  const mountSurface = (
    target: DictationTarget,
    statusFallback?: HTMLElement,
  ): Speech2TextSurfaceHandle | null => {
    let handle: Speech2TextSurfaceHandle | null = null;
    handle = attachSpeech2TextSurface(target, {
      client,
      initialConfig: readCfg(),
      env: { isOffline: () => readOffline(false) },
      ...(statusFallback ? { statusFallback } : {}),
      onError: notifyError,
      ...(wb.keyEngine
        ? {
            getShortcutHint: () => {
              const c = wb.keyEngine!.chordsFor('speech2text.toggle')[0] ?? '';
              return c ? wb.keyEngine!.formatChord(c) : '';
            },
          }
        : {}),
      onBeforeStart: () => {
        for (const other of surfaces) {
          if (other !== handle && (other.controller.isActive() || other.controller.isFlushing())) {
            other.controller.stopOnSend();
          }
        }
      },
    });
    if (handle) {
      handle.controller.setOffline(readOffline(false));
      surfaces.add(handle);
    }
    return handle;
  };

  const primary = mountSurface(
    {
      root: box,
      insertBefore: sendBtn,
      statusContainer: wrap.querySelector<HTMLElement>('.imp-wb-omnibox-meta'),
      inputs: [inp],
    },
    wrap,
  );
  if (!primary) {
    ac.abort();
    return null;
  }

  box.addEventListener(
    'imp-select',
    (ev: Event) => {
      if (ev.target !== box) return;
      const detail = (
        ev as CustomEvent<{
          readonly trigger?: string;
          readonly item?: { readonly commandId?: string; readonly onSelect?: unknown };
        }>
      ).detail;
      if (detail?.item?.commandId === 'speech2text.toggle') return;
      if (detail?.trigger === '/' || detail?.item?.commandId || detail?.item?.onSelect) {
        primary.controller.stopOnSend();
      }
    },
    { capture: true, signal: ac.signal },
  );

  // Attach the same shared mic control to any other registered composer surface (e.g. modal dialogs).
  const stopObserving = observeDictationTargets(
    doc,
    (target) => {
      if (target.root === box) return null;
      const handle = mountSurface(target);
      if (!handle) return null;
      return {
        cancelActive: () => handle.cancelActive(),
        destroy: () => {
          surfaces.delete(handle);
          handle.destroy();
        },
      };
    },
    ac.signal,
  );

  // Stop active omnibox dictation when switching thread target so speech does not cross-bleed.
  let prevThread = wb.thread.peek();
  const stopThreadEffect = effect(
    () => {
      const nextThread = wb.thread.value;
      if (nextThread !== prevThread) {
        prevThread = nextThread;
        primary.controller.stopOnSend();
      }
    },
    { lane: 'P0' },
  );

  // Hot-reload settings changes from [plugins.speech2text] and disabledPlugins across all surfaces.
  const stopConfigEffect = effect(
    () => {
      const cfg = readSpeech2TextConfig(
        wb.settingsSnapshot.value,
        wb.disabledPlugins?.value,
      );
      for (const s of surfaces) s.controller.updateConfig(cfg);
    },
    { lane: 'P0' },
  );

  const applyOfflineAll = (off: boolean): void => {
    for (const s of surfaces) s.controller.setOffline(off);
  };
  const stopOfflineEffect = effect(() => {
    applyOfflineAll(readOffline(true));
  });
  if (win && !wb.syncPhase && !wb.state?.sync) {
    win.addEventListener('offline', () => applyOfflineAll(true), { signal: ac.signal });
    win.addEventListener('online', () => applyOfflineAll(readOffline(false)), { signal: ac.signal });
  }

  const unregisterPlugin = wb.registerPlugin({
    plugin: 'speech2text',
    commands: [
      {
        id: 'speech2text.toggle',
        title: 'Dictate',
        description: 'Toggle voice dictation in the Omnibox.',
        category: 'Speech',
        door: 'two-way',
        capabilities: ['ui.read', 'state.read:config'],
        icon: 'mic',
        run: () => {
          const ae = doc.activeElement;
          const allSurfaces = Array.from(surfaces).reverse();
          const activeSurface =
            (ae ? allSurfaces.find((s) => s.root.contains(ae)) : undefined) ??
            allSurfaces.find((s) => s.controller.isActive()) ??
            primary;
          if (readOffline(false) && !activeSurface.controller.isActive()) {
            throw Object.assign(new Error('Unavailable offline'), { code: 'E_OFFLINE_ONE_WAY' });
          }
          const st = activeSurface.getUiState();
          if (!st.enabled || !st.supported) return { value: { ok: false } };
          return { value: { ok: activeSurface.toggle() } };
        },
      },
    ],
  });

  const destroy = (): void => {
    stopObserving();
    ac.abort();
    stopThreadEffect();
    stopConfigEffect();
    stopOfflineEffect();
    unregisterPlugin();
    surfaces.delete(primary);
    primary.destroy();
    for (const s of Array.from(surfaces)) {
      surfaces.delete(s);
      s.destroy();
    }
  };

  return {
    controller: primary.controller,
    micButton: primary.micButton,
    statusEl: primary.statusEl,
    destroy,
  };
}

export function registerWorkbenchPlugin(wb: Speech2TextWorkbenchLike): (() => void) | null {
  const handle = mountSpeech2Text(wb);
  return handle ? () => handle.destroy() : null;
}
