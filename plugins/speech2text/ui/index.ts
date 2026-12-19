import { type CommandSpec, type Dispatcher } from '@imp/core/dispatch';
import { attachPress } from '@imp/core/press';
import { type ReadonlySignal, effect } from '@imp/core/reactive';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import type { ImpOmnibox, OmniboxInputElement } from '@imp/components/omnibox';
import { toast } from '@imp/components/toast';
import {
  type DictationUiState,
  type Speech2TextController,
  type TextInputSurface,
  createSpeech2TextController,
  readSpeech2TextConfig,
} from './dictation';

export * from './dictation';

export interface Speech2TextWorkbenchLike {
  readonly omnibox: {
    readonly element?: ImpOmnibox;
    readonly root?: HTMLElement;
  };
  readonly dispatcher: Dispatcher;
  readonly settingsSnapshot: ReadonlySignal<unknown>;
  readonly disabledPlugins?: ReadonlySignal<readonly string[]>;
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

function makeSurface(inp: OmniboxInputElement): TextInputSurface {
  return {
    getValue: () => inp.value,
    setValue: (next: string, cursorPos: number) => {
      inp.value = next;
      const clamped = Math.max(0, Math.min(next.length, cursorPos));
      try {
        inp.setSelectionRange(clamped, clamped);
      } catch {}
      inp.dispatchEvent(new Event('input', { bubbles: true }));
    },
    getSelection: () => ({
      start: inp.selectionStart ?? inp.value.length,
      end: inp.selectionEnd ?? inp.value.length,
    }),
    focus: () => {
      inp.focus({ preventScroll: true });
    },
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

  defineIcon();
  const doc = box.ownerDocument;
  const ac = new AbortController();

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

  const actions = sendBtn.parentElement ?? bar;
  actions.insertBefore(micBtn, sendBtn);

  const metaEl = wrap.querySelector<HTMLElement>('.imp-wb-omnibox-meta');
  const statusEl = doc.createElement('span');
  statusEl.className = 'imp-s2t-status';
  statusEl.dataset['part'] = 'speech-status';
  statusEl.setAttribute('role', 'status');
  statusEl.setAttribute('aria-live', 'polite');
  statusEl.hidden = true;
  if (metaEl) {
    metaEl.appendChild(statusEl);
  } else {
    wrap.appendChild(statusEl);
  }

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

  const applyUiState = (st: DictationUiState): void => {
    lastUi = st;
    const isRec = st.phase === 'recording';
    const isBusy = st.phase === 'transcribing';
    const isErr = st.phase === 'error';
    micBtn.hidden = !st.enabled;
    box.toggleAttribute('data-dictating', st.enabled && (isRec || isBusy));
    micBtn.disabled = !st.enabled || (!st.supported && !isRec) || isBusy;
    micBtn.dataset['recording'] = isRec ? 'true' : 'false';
    micBtn.dataset['busy'] = isBusy ? 'true' : 'false';
    micBtn.setAttribute('aria-pressed', isRec ? 'true' : 'false');
    micBtn.setAttribute(
      'aria-label',
      isRec ? 'Stop dictation' : !st.supported ? 'Speech recognition unavailable' : 'Dictate',
    );
    micBtn.title = !st.supported
      ? 'Speech recognition unavailable in this browser'
      : isRec
        ? 'Stop dictation'
        : isBusy
          ? 'Transcribing audio…'
          : isErr && st.message
            ? st.message
            : 'Dictate voice input';
    micIcon.name = isRec ? 'square' : st.supported ? 'mic' : 'mic-off';

    if (isErr && st.errorId > lastToastErrorId) {
      lastToastErrorId = st.errorId;
      notifyError(st.message);
    }

    const statusText = isErr ? '' : st.message;
    statusEl.textContent = statusText;
    statusEl.hidden = !st.enabled || statusText.length === 0;
    statusEl.dataset['tone'] = isRec ? 'recording' : isErr ? 'error' : 'idle';
    syncMetaVisibility();
  };

  const controller = createSpeech2TextController({
    surface: makeSurface(inp),
    initialConfig: readSpeech2TextConfig(
      wb.settingsSnapshot.peek(),
      wb.disabledPlugins?.peek(),
    ),
    onStateChange: applyUiState,
  });
  applyUiState(controller.getState());

  attachPress(micBtn, {
    signal: ac.signal,
    disabled: () => micBtn.disabled,
    onPress: () => {
      controller.toggle();
      inp.focus({ preventScroll: true });
    },
  });

  // Track user edits and cursor repositioning without clobbering ongoing streaming speech.
  inp.addEventListener('input', () => controller.syncExternalChange(), { signal: ac.signal });
  inp.addEventListener('keyup', () => controller.syncExternalChange(), { signal: ac.signal });
  inp.addEventListener('pointerup', () => controller.syncExternalChange(), { signal: ac.signal });
  inp.addEventListener('select', () => controller.syncExternalChange(), { signal: ac.signal });
  doc.addEventListener(
    'selectionchange',
    () => {
      if (doc.activeElement === inp) {
        controller.syncExternalChange();
      }
    },
    { signal: ac.signal },
  );

  // Esc cancels active dictation before focus-scope preemptors or omnibox clear-step wipe text.
  const win = doc.defaultView;
  const onEscapeKeydown = (ev: KeyboardEvent): void => {
    if (
      ev.key !== 'Escape' ||
      ev.defaultPrevented ||
      ev.isComposing ||
      ev.keyCode === 229 ||
      ev.ctrlKey ||
      ev.metaKey ||
      ev.altKey ||
      ev.shiftKey ||
      !controller.isActive()
    ) {
      return;
    }
    const ae = doc.activeElement;
    const inOmnibox = ae === inp || (ae !== null && box.contains(ae));
    if (!inOmnibox) return;
    ev.preventDefault();
    ev.stopImmediatePropagation();
    controller.cancel();
  };
  if (win) {
    win.addEventListener('keydown', onEscapeKeydown, { capture: true, signal: ac.signal });
    win.addEventListener('pagehide', () => controller.stopOnSend(), { signal: ac.signal });
  } else {
    doc.addEventListener('keydown', onEscapeKeydown, { capture: true, signal: ac.signal });
  }

  // Stop-on-Send / Command / Close: capture synchronously before draft clears or route switches.
  box.addEventListener(
    'imp-action',
    (ev: Event) => {
      const detail = (ev as CustomEvent<{ readonly id?: string }>).detail;
      if (detail?.id === 'submit' || detail?.id === 'command') {
        controller.stopOnSend();
      }
    },
    { capture: true, signal: ac.signal },
  );
  box.addEventListener(
    'imp-select',
    (ev: Event) => {
      const detail = (
        ev as CustomEvent<{
          readonly trigger?: string;
          readonly item?: { readonly commandId?: string; readonly onSelect?: unknown };
        }>
      ).detail;
      if (detail?.item?.commandId === 'speech2text.toggle') return;
      if (detail?.trigger === '/' || detail?.item?.commandId || detail?.item?.onSelect) {
        controller.stopOnSend();
      }
    },
    { capture: true, signal: ac.signal },
  );
  box.addEventListener(
    'imp-before-submit',
    () => {
      controller.stopOnSend();
    },
    { capture: true, signal: ac.signal },
  );
  box.addEventListener(
    'imp-close',
    () => {
      controller.stopOnSend();
    },
    { capture: true, signal: ac.signal },
  );

  // Stop active dictation when switching thread target so speech does not cross-bleed.
  let prevThread = wb.thread.peek();
  const stopThreadEffect = effect(() => {
    const nextThread = wb.thread.value;
    if (nextThread !== prevThread) {
      prevThread = nextThread;
      controller.stopOnSend();
    }
  });

  // Hot-reload settings changes from [plugins.speech2text] and disabledPlugins.
  const stopConfigEffect = effect(() => {
    const cfg = readSpeech2TextConfig(
      wb.settingsSnapshot.value,
      wb.disabledPlugins?.value,
    );
    controller.updateConfig(cfg);
  });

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
          if (!lastUi.enabled || !lastUi.supported) return { value: { ok: false } };
          controller.toggle();
          inp.focus({ preventScroll: true });
          return { value: { ok: true } };
        },
      },
    ],
  });

  const destroy = (): void => {
    ac.abort();
    stopThreadEffect();
    stopConfigEffect();
    unregisterPlugin();
    controller.destroy();
    box.removeAttribute('data-dictating');
    micBtn.remove();
    statusEl.remove();
    syncMetaVisibility();
  };

  return { controller, micButton: micBtn, statusEl, destroy };
}

export function registerWorkbenchPlugin(wb: Speech2TextWorkbenchLike): Speech2TextMountHandle | null {
  return mountSpeech2Text(wb);
}
