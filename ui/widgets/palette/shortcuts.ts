import {
  createIcon,
  dismissTopPopup,
  getTopOpenPopup,
  TRANSIENT_POPOVER_SELECTOR,
} from '@imp/components';
import {animateIconAction} from '@imp/motion';
import type {PaletteHostAdapter, ParsedChord} from './types';

const DEFAULT_SHORTCUTS: UiShortcutsMap = {
  toggle_omni: 'Mod+Shift+p',
  toggle_feedback: 'Mod+Shift+f',
  toggle_aux: 'Mod+Shift+a',
  focus_tmux_cmd: 'Mod+;',
  refresh: 'Mod+Shift+r',
  open_settings: 'Mod+,',
  next_window: 'Mod+]',
  prev_window: 'Mod+[',
  dismiss: 'Escape',
};

const ACTION_ORDER: ShortcutAction[] = [
  'toggle_omni',
  'toggle_feedback',
  'toggle_aux',
  'dismiss',
  'focus_tmux_cmd',
  'refresh',
  'open_settings',
  'next_window',
  'prev_window',
];

function isApplePlatform(): boolean {
  const plat =
    typeof navigator !== 'undefined'
      ? navigator.platform || navigator.userAgent || ''
      : '';
  return /Mac|iPhone|iPad|iPod/i.test(plat);
}

function splitChord(raw: string): {mods: string[]; key: string} | null {
  const trimmed = String(raw || '').trim();
  if (!trimmed) return null;
  if (trimmed === '+') return {mods: [], key: '+'};
  if (trimmed.endsWith('++')) {
    const prefix = trimmed.slice(0, -2);
    if (!prefix) return null;
    return {mods: prefix.split('+'), key: '+'};
  }
  const parts = trimmed.split('+');
  if (parts.some((p) => !p.trim())) return null;
  const key = parts.pop() || '';
  return {mods: parts, key};
}

function normalizeNamedKey(raw: string): string {
  switch (raw.trim().toLowerCase()) {
    case 'escape':
    case 'esc':
      return 'Escape';
    case 'enter':
    case 'return':
      return 'Enter';
    case 'tab':
      return 'Tab';
    case 'space':
    case 'spacebar':
      return 'Space';
    case 'backspace':
      return 'Backspace';
    case 'delete':
    case 'del':
      return 'Delete';
    case 'arrowup':
    case 'up':
      return 'ArrowUp';
    case 'arrowdown':
    case 'down':
      return 'ArrowDown';
    case 'arrowleft':
    case 'left':
      return 'ArrowLeft';
    case 'arrowright':
    case 'right':
      return 'ArrowRight';
    default:
      return raw.trim();
  }
}

/** Parses a keyboard shortcut chord string such as `Mod+Shift+p`. */
export function parseChord(raw: string): ParsedChord | null {
  const split = splitChord(raw);
  if (!split) return null;
  let mod = false;
  let ctrl = false;
  let alt = false;
  let shift = false;
  let meta = false;
  for (const m of split.mods) {
    switch (m.trim().toLowerCase()) {
      case 'mod':
        mod = true;
        break;
      case 'ctrl':
      case 'control':
        ctrl = true;
        break;
      case 'alt':
      case 'opt':
      case 'option':
        alt = true;
        break;
      case 'shift':
        shift = true;
        break;
      case 'meta':
      case 'cmd':
      case 'command':
        meta = true;
        break;
      default:
        return null;
    }
  }
  const key = normalizeNamedKey(split.key);
  if (!key) return null;
  return {
    mod,
    ctrl,
    alt,
    shift,
    meta,
    key,
    hasPrimaryMod: mod || ctrl || meta || alt,
  };
}

function matchKey(e: KeyboardEvent, targetKey: string): boolean {
  if (targetKey === 'Space') return e.key === ' ' || e.code === 'Space';
  if (e.key === targetKey) return true;
  const low = targetKey.toLowerCase();
  if (e.key && e.key.toLowerCase() === low) return true;
  if (
    low.length === 1 &&
    low >= 'a' &&
    low <= 'z' &&
    e.code === `Key${low.toUpperCase()}`
  ) {
    return true;
  }
  if (
    low.length === 1 &&
    low >= '0' &&
    low <= '9' &&
    e.code === `Digit${low}`
  ) {
    return true;
  }
  return false;
}

function matchesEvent(e: KeyboardEvent, rawChord: string): ParsedChord | null {
  const chord = parseChord(rawChord);
  if (!chord) return null;
  const apple = isApplePlatform();
  const wantCtrl = chord.ctrl || (chord.mod && !apple);
  const wantMeta = chord.meta || (chord.mod && apple);
  if (e.ctrlKey !== wantCtrl) return null;
  if (e.metaKey !== wantMeta) return null;
  if (e.altKey !== chord.alt) return null;
  if (e.shiftKey !== chord.shift) return null;
  if (!matchKey(e, chord.key)) return null;
  return chord;
}

/** Formats a shortcut chord for display on the current OS platform. */
export function formatChord(raw: string): string {
  const parsed = parseChord(raw);
  if (!parsed) return String(raw || '').trim();
  const apple = isApplePlatform();
  const parts: string[] = [];
  if (parsed.mod) parts.push(apple ? '⌘' : 'Ctrl');
  if (parsed.ctrl) parts.push(apple ? '⌃' : 'Ctrl');
  if (parsed.alt) parts.push(apple ? '⌥' : 'Alt');
  if (parsed.shift) parts.push(apple ? '⇧' : 'Shift');
  if (parsed.meta) parts.push(apple ? '⌘' : 'Meta');
  const k = parsed.key.length === 1 ? parsed.key.toUpperCase() : parsed.key;
  parts.push(k);
  return apple ? parts.join('') : parts.join('+');
}

function isEditableTarget(target: EventTarget | null): boolean {
  const el = target instanceof HTMLElement ? target : null;
  if (!el) return false;
  if (el.isContentEditable) return true;
  const tag = el.tagName;
  return tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT';
}

/** Registers global shortcut listeners, `omni-btn`, and returns `ImpShortcutsApi`. */
export function createShortcutsController(
  host: PaletteHostAdapter,
): ImpShortcutsApi {
  let activeShortcuts: UiShortcutsMap = {...DEFAULT_SHORTCUTS};

  function isMobileOmniViewport(): boolean {
    return (
      typeof window !== 'undefined' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(max-width: 768px)').matches
    );
  }

  function isOmniOpen(): boolean {
    const mobileHost = document.querySelector<HTMLElement>(
      '#floatingLayer [data-mobile-omni="1"]',
    );
    if (mobileHost) {
      return Boolean(
        mobileHost.querySelector(
          '.w-omni-menu:not([hidden]):not([data-motion-leaving="1"]), [data-omni-sources-panel="1"]:not([hidden])',
        ),
      );
    }
    return Boolean(
      document.querySelector('#floatingLayer [data-widget-kind="omni"]'),
    );
  }

  function focusOmniInput(prefill?: string): void {
    const applyPrefill = (inp: HTMLElement): void => {
      const next = prefill !== undefined ? prefill : host.getOmniPrefill?.();
      if (typeof next === 'string' && next.length > 0) {
        host.setOmniPrefill?.(undefined);
        const cmp = inp.closest('imp-composer') as
          | (HTMLElement & {value: string})
          | null;
        const curVal =
          cmp && typeof cmp.value === 'string'
            ? cmp.value
            : inp instanceof HTMLTextAreaElement
              ? inp.value
              : inp.textContent || '';
        if (!curVal || !curVal.startsWith(next)) {
          if (cmp) {
            cmp.value = next;
          } else if (inp instanceof HTMLTextAreaElement) {
            inp.value = next;
          }
          inp.dispatchEvent(new Event('input', {bubbles: true}));
          if (inp instanceof HTMLTextAreaElement) {
            inp.setSelectionRange(next.length, next.length);
          }
        }
      }
    };
    const tryFocus = (attempt: number): void => {
      const inp = document.querySelector<HTMLElement>(
        '#floatingLayer [data-widget-kind="omni"] imp-composer [data-cmp-editor="1"], #floatingLayer [data-widget-kind="omni"] imp-composer textarea',
      );
      if (inp) {
        inp.focus({preventScroll: true});
        applyPrefill(inp);
        return;
      }
      if (attempt < 6) requestAnimationFrame(() => tryFocus(attempt + 1));
    };
    requestAnimationFrame(() => tryFocus(0));
  }

  let mobileOmniAbort: AbortController | null = null;

  function syncMobileOmniDock(
    layerEl?: HTMLElement | null,
    floatingCtx?: TmuxWidgetContext,
  ): HTMLElement | null {
    if (typeof document === 'undefined' || !document.body) return null;
    const layer = layerEl || document.getElementById('floatingLayer');
    if (!layer) return null;
    const existing = layer.querySelector<HTMLElement>(
      '.tmux-floating-widget[data-mobile-omni="1"]',
    );
    if (!isMobileOmniViewport()) {
      if (mobileOmniAbort) {
        mobileOmniAbort.abort();
        mobileOmniAbort = null;
      }
      if (existing) existing.remove();
      document.body.classList.remove('has-mobile-omni');
      document.documentElement.style.removeProperty('--imp-mobile-omni-h');
      return null;
    }
    let hostEl =
      existing ||
      layer.querySelector<HTMLElement>(
        '.tmux-floating-widget[data-widget-kind="omni"]',
      );
    if (!hostEl) {
      hostEl = document.createElement('div');
      hostEl.className = 'tmux-floating-widget';
      hostEl.dataset.floatingId = 'omni';
      hostEl.dataset.widgetKind = 'omni';
      layer.appendChild(hostEl);
    }
    if (hostEl.dataset.dock !== 'bottom') hostEl.dataset.dock = 'bottom';
    if (hostEl.dataset.mobileOmni !== '1') hostEl.dataset.mobileOmni = '1';
    if (!document.body.classList.contains('has-mobile-omni')) {
      document.body.classList.add('has-mobile-omni');
    }
    if (!mobileOmniAbort || mobileOmniAbort.signal.aborted) {
      mobileOmniAbort = new AbortController();
    }
    const baseCtx = floatingCtx || buildLiveTmuxCtx();
    const mountCtx: WidgetMountContext = {
      sess: baseCtx?.sess || {id: 'live', name: 'live', windows: []},
      win: baseCtx?.win || {id: 'w1', name: 'Workspace'},
      state: host.getState() as unknown as WidgetMountContext['state'],
      events: [],
      viewportMode: 'phone',
      isUpdate: Boolean(existing),
      signal: mobileOmniAbort.signal,
      runCmd: async (payload) => {
        if (host.runCmd) await host.runCmd(payload);
      },
      emit: async (kind, payload, ttlMs) => {
        await host.emit(kind, payload, ttlMs);
      },
    };
    host.mountWidget?.(
      hostEl,
      {
        id: 'omni',
        title: 'Omni',
        kind: 'omni',
        spec: {dock: 'bottom', mobilePersistent: true},
        floating: false,
      },
      mountCtx,
    );
    return hostEl;
  }

  async function openOmni(prefill?: string): Promise<void> {
    if (isMobileOmniViewport()) {
      const mobileHost = syncMobileOmniDock();
      if (mobileHost) {
        if (typeof prefill === 'string') host.setOmniPrefill?.(undefined);
        mobileHost.dispatchEvent(
          new CustomEvent('imp:omni-open', {detail: {prefill}}),
        );
        focusOmniInput(prefill);
        return;
      }
    }
    if (typeof prefill === 'string') {
      host.setOmniPrefill?.(prefill);
    }
    if (isOmniOpen()) {
      focusOmniInput(prefill);
      return;
    }
    if (host.runCmd) {
      await host.runCmd({
        cmd: 'display-floating',
        id: 'omni',
        kind: 'omni',
        title: 'Omni',
        spec: {dock: 'modal'},
      });
    }
    focusOmniInput(prefill);
  }

  async function closeOmni(): Promise<void> {
    const mobileHost = document.querySelector<HTMLElement>(
      '#floatingLayer [data-mobile-omni="1"]',
    );
    if (mobileHost) {
      mobileHost.dispatchEvent(new CustomEvent('imp:omni-close'));
      return;
    }
    if (!isOmniOpen()) return;
    if (host.runCmd) {
      await host.runCmd({cmd: 'close-floating', target: 'omni'});
    }
  }

  async function toggleOmni(): Promise<void> {
    if (isOmniOpen()) await closeOmni();
    else await openOmni();
  }

  async function cycleWindow(delta: number): Promise<boolean> {
    const tabs = Array.from(
      document.querySelectorAll<HTMLElement>(
        '.w-window-bar .w-win-tab[data-window-id]',
      ),
    );
    if (tabs.length < 2 || !host.runCmd) return false;
    const curIdx = Math.max(
      0,
      tabs.findIndex((t) => t.classList.contains('active')),
    );
    const nextIdx = (curIdx + delta + tabs.length) % tabs.length;
    const targetId = tabs[nextIdx]?.dataset.windowId;
    if (!targetId) return false;
    await host.runCmd({cmd: 'select-window', target: targetId});
    return true;
  }

  async function openSettingsLayout(): Promise<boolean> {
    if (host.openSettings) {
      return host.openSettings();
    }
    return false;
  }

  function isFeedbackModalOpen(): boolean {
    return Boolean(
      document.querySelector('[data-fb-modal="1"].is-open:not([hidden])') ||
      document.querySelector(
        '#floatingLayer [data-widget-kind="popup"] [data-feedback-pane="1"]',
      ),
    );
  }

  function closeFeedbackModal(): boolean {
    const modal = document.querySelector<HTMLElement>(
      '[data-fb-modal="1"].is-open:not([hidden])',
    );
    if (modal) {
      const closeBtn = modal.querySelector<HTMLElement>('[data-fb-close="1"]');
      if (closeBtn) {
        closeBtn.click();
        return true;
      }
      const fb = host.getFeedbackApi?.();
      if (fb?.close) {
        fb.close();
        return true;
      }
    }
    const popupFeedback = document.querySelector(
      '#floatingLayer [data-widget-kind="popup"] [data-feedback-pane="1"]',
    );
    if (popupFeedback) {
      const popupClose = document.querySelector<HTMLElement>(
        '#floatingLayer [data-widget-kind="popup"] [data-action="popup-close"]',
      );
      if (popupClose) {
        popupClose.click();
        return true;
      }
      if (host.closePopup) {
        void host.closePopup();
        return true;
      }
    }
    return false;
  }

  function focusFeedbackTitle(): void {
    const tryFocus = (attempt: number): void => {
      const modal = document.querySelector<HTMLElement>(
        '[data-fb-modal="1"]:not([hidden])',
      );
      const popupTitle = document.querySelector<HTMLInputElement>(
        '#floatingLayer [data-widget-kind="popup"] [data-fb-title="1"]',
      );
      if (modal) {
        if (modal.contains(document.activeElement)) return;
        if (window.getComputedStyle(modal).visibility !== 'hidden') {
          const title = modal.querySelector<HTMLInputElement>(
            '[data-fb-title="1"]',
          );
          if (title) {
            title.focus();
            if (document.activeElement === title) return;
          }
        }
      } else if (popupTitle) {
        popupTitle.focus();
        if (document.activeElement === popupTitle) return;
      } else if (attempt > 4) {
        return;
      }
      if (attempt < 24) setTimeout(() => tryFocus(attempt + 1), 25);
    };
    requestAnimationFrame(() => tryFocus(0));
  }

  async function toggleFeedbackModal(): Promise<boolean> {
    if (closeFeedbackModal()) return true;
    const fb = host.getFeedbackApi?.();
    if (fb?.isDevMode?.()) {
      fb.open?.();
      focusFeedbackTitle();
      return true;
    }
    host.toast('Enable Developer Mode in Settings to send feedback', 'info');
    return true;
  }

  async function runAction(action: ShortcutAction): Promise<boolean> {
    switch (action) {
      case 'toggle_omni':
        await toggleOmni();
        return true;
      case 'toggle_feedback':
        return toggleFeedbackModal();
      case 'toggle_aux':
        window.dispatchEvent(new CustomEvent('imp:aux-open', { detail: { toggle: true } }));
        return true;
      case 'focus_tmux_cmd': {
        const input = document.querySelector<HTMLInputElement>(
          '#cmdInput, [data-widget="tmux-cmd"] input',
        );
        if (input) {
          input.focus();
          input.select();
          return true;
        }
        await openOmni(': ');
        return true;
      }
      case 'refresh':
        if (host.hardRefresh) {
          await host.hardRefresh();
          return true;
        }
        await host.refresh();
        return true;
      case 'open_settings':
        return openSettingsLayout();
      case 'next_window':
        return cycleWindow(1);
      case 'prev_window':
        return cycleWindow(-1);
      case 'dismiss': {
        // Unified LIFO top-of-stack dismiss across all `<imp-popup>` modals, popups,
        // pane popouts, confirm gates, command palette, feedback modal, and shell drawers.
        const topPopup = getTopOpenPopup();
        if (topPopup?.dataset.omniBackdrop === '1' && isOmniOpen()) {
          topPopup.close();
          await closeOmni();
          return true;
        }
        if (dismissTopPopup()) return true;
        if (closeFeedbackModal()) return true;
        if (isOmniOpen()) {
          await closeOmni();
          return true;
        }
        if (
          host.closePopup &&
          document.querySelector('#floatingLayer [data-widget-kind="popup"]')
        ) {
          await host.closePopup();
          return true;
        }
        const ae = document.activeElement;
        if (ae instanceof HTMLElement && isEditableTarget(ae)) {
          ae.blur();
          return true;
        }
        if (document.querySelector('#stage [data-pane-kind="settings"]')) {
          return openSettingsLayout();
        }
        return false;
      }
      default:
        return false;
    }
  }

  function defaultOmniLabel(): string {
    return formatChord(DEFAULT_SHORTCUTS.toggle_omni);
  }

  function refreshOmniButtonHints(): void {
    const label =
      formatChord(activeShortcuts.toggle_omni) || defaultOmniLabel();
    document
      .querySelectorAll<HTMLElement>('[data-widget="omni-btn"]')
      .forEach((btn) => {
        btn.title = `Command Palette (${label})`;
        btn.setAttribute('aria-label', `Command Palette (${label})`);
        const kbd = btn.querySelector<HTMLElement>('.w-shortcut-kbd');
        if (kbd) kbd.textContent = label;
      });
    const kbdHint = document.querySelector<HTMLElement>(
      '#floatingLayer [data-widget-kind="omni"] .w-omni-bar .w-shortcut-kbd[data-omni-kbd]',
    );
    if (kbdHint) kbdHint.textContent = label;
    const fbLabel = formatChord(activeShortcuts.toggle_feedback);
    const fbTip = fbLabel ? `Send Feedback (${fbLabel})` : 'Send Feedback';
    document
      .querySelectorAll<HTMLElement>('[data-feedback-btn="1"]')
      .forEach((btn) => {
        btn.title = fbTip;
        btn.setAttribute('aria-label', fbTip);
      });
  }

  function buildLiveTmuxCtx(): TmuxWidgetContext | null {
    if (!host.runCmd) return null;
    const tabs = Array.from(
      document.querySelectorAll<HTMLElement>(
        '.w-window-bar .w-win-tab[data-window-id]',
      ),
    );
    const windows: TmuxWindowRef[] = tabs
      .map((t) => ({
        id: t.dataset.windowId || '',
        name: (t.dataset.windowName || t.textContent || '').trim(),
      }))
      .filter((w) => Boolean(w.id));
    const activeTab = tabs.find((t) => t.classList.contains('active'));
    const activeId = activeTab?.dataset.windowId || windows[0]?.id;
    const win: TmuxWindowRef =
      windows.find((w) => w.id === activeId) ||
      windows[0] || {id: 'w1', name: 'Workspace'};
    const runCmd = async (payload: TmuxCmdPayload | string): Promise<void> => {
      await host.runCmd!(payload);
    };
    const emit = async (kind: string, payload?: unknown): Promise<void> => {
      await host.emit(kind, payload);
    };
    return {
      sess: {id: 'live', name: 'live', windows, active_window: activeId},
      win,
      runCmd,
      emit,
    };
  }

  function effectiveCustomBindings(): Array<{target: string; chord: string}> {
    const out = new Map<string, string>();
    const customMap = activeShortcuts.custom;
    if (customMap && typeof customMap === 'object') {
      for (const [target, chord] of Object.entries(customMap)) {
        const t = String(target || '').trim();
        const c = String(chord || '').trim();
        if (t && c) out.set(t, c);
      }
    }
    const cmds = host.getState()?.commands;
    if (cmds && typeof cmds === 'object') {
      for (const [id, spec] of Object.entries(cmds)) {
        if (!spec || typeof spec !== 'object') continue;
        if (customMap && Object.prototype.hasOwnProperty.call(customMap, id)) {
          continue;
        }
        const c = typeof spec.shortcut === 'string' ? spec.shortcut.trim() : '';
        if (c && !out.has(id)) out.set(id, c);
      }
    }
    const tb = host.tmuxState?.()?.state?.bindings;
    if (tb && typeof tb === 'object') {
      for (const b of Object.values(tb)) {
        const cmd = typeof b?.command === 'string' ? b.command.trim() : '';
        const c = typeof b?.chord === 'string' ? b.chord.trim() : '';
        if (cmd && c && !out.has(cmd)) out.set(cmd, c);
      }
    }
    return Array.from(out.entries()).map(([target, chord]) => ({target, chord}));
  }

  async function runCustomShortcutTarget(target: string): Promise<boolean> {
    const trimmed = target.trim();
    if (!trimmed) return false;
    const synthCtx = buildLiveTmuxCtx();
    if (host.runPaletteCommand) {
      if (await host.runPaletteCommand(`cfg:${trimmed}`, synthCtx)) return true;
      if (await host.runPaletteCommand(trimmed, synthCtx)) return true;
    }
    if (host.runCmd) {
      const rawCmd = trimmed.startsWith(':') ? trimmed.slice(1).trim() : trimmed;
      if (rawCmd) {
        await host.runCmd(rawCmd);
        return true;
      }
    }
    return false;
  }

  function setShortcuts(
    next: Partial<UiShortcutsMap> | null | undefined,
  ): UiShortcutsMap {
    const merged: UiShortcutsMap = {...DEFAULT_SHORTCUTS};
    if (next && typeof next === 'object') {
      for (const key of ACTION_ORDER) {
        if (typeof next[key] === 'string') merged[key] = next[key] as string;
      }
      if (next.custom && typeof next.custom === 'object' && !Array.isArray(next.custom)) {
        const cleanCustom: Record<string, string> = {};
        for (const [k, v] of Object.entries(next.custom)) {
          const tk = String(k || '').trim();
          if (tk && typeof v === 'string') cleanCustom[tk] = v.trim();
        }
        if (Object.keys(cleanCustom).length > 0) {
          merged.custom = cleanCustom;
        }
      }
    }
    activeShortcuts = merged;
    refreshOmniButtonHints();
    return {
      ...activeShortcuts,
      ...(activeShortcuts.custom ? {custom: {...activeShortcuts.custom}} : {}),
    };
  }

  const HELP_CHORD_TARGETS: Readonly<Record<string, string>> = {
    f: 'inspector:tools',
    m: 'inspector:methods',
    h: 'inspector:hooks',
    c: 'inspector:config',
    p: 'inspector:plugins',
    t: 'inspector:trace',
    s: 'inspector:scratch',
    i: 'inspector',
  };
  let helpPrefixUntil = 0;

  if (typeof window !== 'undefined') {
    window.addEventListener(
      'keydown',
      (e: KeyboardEvent) => {
        if (e.defaultPrevented || e.isComposing) return;
        const editable = isEditableTarget(e.target);
        const now = Date.now();
        if (helpPrefixUntil > now) {
          if (e.key === 'Control' || e.key === 'Shift' || e.key === 'Alt' || e.key === 'Meta') {
            return;
          }
          helpPrefixUntil = 0;
          if (e.key === 'Escape') {
            e.preventDefault();
            e.stopPropagation();
            return;
          }
          if (!e.ctrlKey && !e.metaKey && !e.altKey) {
            const lk = e.key.toLowerCase();
            const target = HELP_CHORD_TARGETS[lk];
            if (target && (host.openSettingsSection || host.openSettings)) {
              e.preventDefault();
              e.stopPropagation();
              e.stopImmediatePropagation();
              void (host.openSettingsSection
                ? host.openSettingsSection(target)
                : host.openSettings?.());
              return;
            }
            if (lk === '?' || lk === 'b') {
              e.preventDefault();
              e.stopPropagation();
              e.stopImmediatePropagation();
              void openOmni('>inspect ');
              return;
            }
          }
        }
        const inTerminal =
          e.target instanceof Element && Boolean(e.target.closest('.xterm'));
        if (
          !editable &&
          !inTerminal &&
          e.ctrlKey &&
          !e.metaKey &&
          !e.altKey &&
          !e.shiftKey &&
          e.key.toLowerCase() === 'h'
        ) {
          helpPrefixUntil = now + 1800;
          e.preventDefault();
          e.stopPropagation();
          e.stopImmediatePropagation();
          return;
        }
        for (const action of ACTION_ORDER) {
          const chordStr = activeShortcuts[action];
          if (!chordStr) continue;
          const matched = matchesEvent(e, chordStr);
          if (!matched) continue;
          if (editable && action !== 'dismiss' && !matched.hasPrimaryMod) {
            continue;
          }
          if (action === 'dismiss') {
            const topPopup = getTopOpenPopup();
            const openFloatingMenu = Array.from(
              document.querySelectorAll<HTMLElement>('.imp-menu.is-open:not([hidden])'),
            ).some(
              (m) =>
                !m.closest('[inert], [hidden]') &&
                (!topPopup?.config?.topLayer || topPopup.contains(m)),
            );
            const scopedTransient = topPopup
              ? Boolean(topPopup.querySelector(TRANSIENT_POPOVER_SELECTOR))
              : Boolean(document.querySelector(TRANSIENT_POPOVER_SELECTOR));
            const inlineOmniMenu =
              !topPopup &&
              !isOmniOpen() &&
              Boolean(document.querySelector('.w-omni-menu:not([hidden])'));
            const nonModalPopover =
              !topPopup &&
              Boolean(
                document.querySelector(
                  '#impPetPopover:not([hidden]), #impDevRebuildPopup:not([hidden])',
                ),
              );
            const openSourcesPanel = Boolean(
              (topPopup || document).querySelector('[data-omni-sources-panel="1"]:not([hidden])'),
            );
            if (
              openFloatingMenu ||
              scopedTransient ||
              openSourcesPanel ||
              inlineOmniMenu ||
              nonModalPopover
            ) {
              return;
            }
            if (topPopup && topPopup.config.closeOnEsc === false) {
              return;
            }
            if (
              !topPopup &&
              !isOmniOpen() &&
              !isFeedbackModalOpen() &&
              !document.querySelector('#floatingLayer [data-widget-kind="popup"]') &&
              !editable
            ) {
              continue;
            }
          }
          e.preventDefault();
          e.stopPropagation();
          e.stopImmediatePropagation();
          void runAction(action);
          return;
        }
        for (const binding of effectiveCustomBindings()) {
          const matched = matchesEvent(e, binding.chord);
          if (!matched) continue;
          if (editable && !matched.hasPrimaryMod) continue;
          e.preventDefault();
          e.stopPropagation();
          e.stopImmediatePropagation();
          void runCustomShortcutTarget(binding.target);
          return;
        }
      },
      true,
    );
  }

  host.registerWidget({
    kind: 'omni-btn',
    title: 'Command Palette Button',
    splitMenu: false,
    preserveDom: true,
    render: (body: HTMLElement) => {
      const label =
        formatChord(activeShortcuts.toggle_omni) || defaultOmniLabel();
      const tip = `Command Palette (${label})`;
      body.dataset.preserveDom = 'omni-btn';
      const existing =
        body.querySelector<HTMLButtonElement>('button.w-omni-btn');
      if (existing) {
        if (existing.title !== tip) existing.title = tip;
        if (existing.getAttribute('aria-label') !== tip) {
          existing.setAttribute('aria-label', tip);
        }
        const kbdEl = existing.querySelector<HTMLElement>('.w-shortcut-kbd');
        if (kbdEl && kbdEl.textContent !== label) kbdEl.textContent = label;
        return;
      }
      body.innerHTML = '';
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'w-omni-btn';
      btn.dataset.widget = 'omni-btn';
      btn.dataset.action = 'open-omni';
      btn.title = tip;
      btn.setAttribute('aria-label', tip);
      const icon = document.createElement('span');
      icon.className = 'w-omni-btn-icon';
      icon.setAttribute('aria-hidden', 'true');
      icon.appendChild(createIcon('command', 16));
      const lbl = document.createElement('span');
      lbl.className = 'w-omni-btn-label';
      lbl.textContent = 'Command';
      const kbd = document.createElement('kbd');
      kbd.className = 'w-shortcut-kbd';
      kbd.textContent = label;
      btn.append(icon, lbl, kbd);
      btn.addEventListener('click', (ev: MouseEvent) => {
        if (ev.detail > 0) {
          animateIconAction(btn, 'nudge');
        }
      });
      btn.onclick = () => {
        void toggleOmni();
      };
      body.appendChild(btn);
    },
  });

  const st = host.getState();
  if (st && st.shortcuts) setShortcuts(st.shortcuts);

  host.registerFloatingHook?.((layer, fCtx) => {
    syncMobileOmniDock(layer, fCtx);
  });
  if (
    typeof window !== 'undefined' &&
    typeof window.matchMedia === 'function'
  ) {
    const mql = window.matchMedia('(max-width: 768px)');
    const onVpChange = (): void => {
      syncMobileOmniDock();
    };
    mql.addEventListener('change', onVpChange);
    queueMicrotask(() => syncMobileOmniDock());
  }

  return {
    get: () => ({...activeShortcuts}),
    set: setShortcuts,
    format: formatChord,
    isOmniOpen,
    openOmni,
    closeOmni,
    toggleOmni,
    runAction,
  };
}
