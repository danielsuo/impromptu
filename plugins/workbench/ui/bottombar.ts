// workbench.bottombar — Unified icon-only navigation (vertical start rail >=600px, mobile grid <600px) + standalone Omnibox bar.
import type { Dispatcher } from '@imp/core/dispatch';
import { type ReadonlySignal, effect, untrack } from '@imp/core/reactive';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers';
import '@imp/components/tooltip';
import type { ImpTooltip } from '@imp/components/tooltip';
import { type ChromeSlotContribution, attachBarRoving, formatNavBadgeCount } from './topbar';

export { formatNavBadgeCount };

/** Viewport width threshold where navigation promotes from phone bottom row to a vertical start rail. */
export const RAIL_BREAKPOINT_PX = 600;

const BUILTIN_NAV_IDS: ReadonlySet<string> = new Set(['back', 'chat', 'settings']);

/** Returns plugin chrome slots registered for the unified primary nav bar (`region === 'bottom-nav'`). */
export function selectNavSlots(all: readonly ChromeSlotContribution[]): readonly ChromeSlotContribution[] {
  return [...all]
    .filter((s) => s.region === 'bottom-nav' && !BUILTIN_NAV_IDS.has(s.id))
    .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id));
}

export interface WorkbenchBottombarOptions {
  readonly view: ReadonlySignal<string>;
  readonly canGoBack: ReadonlySignal<boolean>;
  readonly unreadMention: ReadonlySignal<boolean>;
  readonly unreadCount?: ReadonlySignal<number>;
  readonly unreadMentionCount?: ReadonlySignal<number>;
  readonly pendingRestartCount: ReadonlySignal<number>;
  readonly keyboardOpen: ReadonlySignal<boolean>;
  readonly slots?: ReadonlySignal<readonly ChromeSlotContribution[]>;
  readonly navigateView: (viewId: string) => void;
  readonly dispatcher: Dispatcher;
  readonly signal: AbortSignal;
  /** Optional `<imp-shell>` `[data-slot='rail']` pane hosting the vertical nav cluster at `>= 600px`. */
  readonly railRoot?: HTMLElement;
  /** Optional callback fired when nav placement switches between `'rail'` and `'bottom'`. */
  readonly onModeChange?: (mode: 'rail' | 'bottom') => void;
}

export interface MountedWorkbenchBottombar {
  readonly element: HTMLElement;
  readonly navElement: HTMLElement;
  readonly omniboxHost: HTMLElement;
  readonly buttons: Readonly<Record<'back' | 'chat' | 'settings', HTMLButtonElement>>;
}

interface BottomButtonHandle {
  readonly button: HTMLButtonElement;
  readonly tooltip: ImpTooltip;
  readonly pip: HTMLSpanElement;
  readonly badge: ImpBadge | null;
}

function makeIconSlot(
  doc: Document,
  id: 'back' | 'chat' | 'settings',
  iconName: string,
  label: string,
): BottomButtonHandle {
  const button = doc.createElement('button');
  button.type = 'button';
  button.id = `imp-wb-btn-${id}`;
  button.className = 'imp-wb-icon-btn';
  button.dataset['slotId'] = id;
  button.dataset['icon'] = iconName;
  button.setAttribute('aria-label', label);

  const icon = doc.createElement('imp-icon') as ImpIcon;
  icon.name = iconName;
  icon.size = 'md';
  icon.setAttribute('aria-hidden', 'true');

  const pip = doc.createElement('span');
  pip.className = 'imp-wb-slot-pip';
  pip.dataset['part'] = 'indicator';
  pip.setAttribute('aria-hidden', 'true');
  pip.hidden = true;

  let badge: ImpBadge | null = null;
  if (id === 'chat') {
    const wrap = doc.createElement('span');
    wrap.className = 'imp-wb-icon-wrap';
    badge = doc.createElement('imp-badge') as ImpBadge;
    badge.className = 'imp-wb-nav-badge';
    badge.variant = 'soft';
    badge.tone = 'accent';
    badge.size = 'sm';
    badge.dataset['corner'] = 'top-end';
    badge.dataset['part'] = 'count';
    badge.setAttribute('aria-hidden', 'true');
    badge.hidden = true;
    wrap.append(icon, badge);
    button.append(wrap, pip);
  } else {
    button.append(icon, pip);
  }

  const tooltip = doc.createElement('imp-tooltip') as ImpTooltip;
  tooltip.setAttribute('anchor', button.id);
  tooltip.setAttribute('placement', 'top');
  tooltip.setAttribute('text', label);

  return { button, tooltip, pip, badge };
}

function moveChildPreservingFocus(parent: HTMLElement, child: HTMLElement, doc: Document): void {
  if (child.parentNode === parent) return;
  const active = doc.activeElement instanceof HTMLElement && child.contains(doc.activeElement)
    ? doc.activeElement
    : null;
  const withMoveBefore = parent as HTMLElement & { moveBefore?: (node: Node, ref: Node | null) => void };
  if (typeof withMoveBefore.moveBefore === 'function' && child.isConnected && parent.isConnected) {
    try {
      withMoveBefore.moveBefore(child, null);
    } catch {
      parent.append(child);
    }
  } else {
    parent.append(child);
  }
  if (active && doc.activeElement !== active) {
    active.focus({ preventScroll: true });
  }
}

export function mountWorkbenchBottombar(
  root: HTMLElement,
  opts: WorkbenchBottombarOptions,
): MountedWorkbenchBottombar {
  defineBadge();
  defineIcon();

  const doc = root.ownerDocument;
  const bar = doc.createElement('div');
  bar.className = 'imp-wb-bottombar';
  bar.dataset['widget'] = 'workbench.bottombar';

  const nav = doc.createElement('nav');
  nav.className = 'imp-wb-nav';
  nav.dataset['part'] = 'nav';
  nav.dataset['widget'] = 'workbench.nav';
  nav.setAttribute('aria-label', 'Navigation');

  const back = makeIconSlot(doc, 'back', 'arrow-left', 'Back');
  const chat = makeIconSlot(doc, 'chat', 'message-circle', 'Chat');
  const settings = makeIconSlot(doc, 'settings', 'settings', 'Settings');

  const handles: readonly BottomButtonHandle[] = [back, chat, settings];
  nav.append(
    back.button,
    chat.button,
    settings.button,
    back.tooltip,
    chat.tooltip,
    settings.tooltip,
  );
  attachKeyboardScrollAnchor(nav, { signal: opts.signal, enabled: () => nav.dataset['orientation'] === 'vertical' });

  const omniboxHost = doc.createElement('div');
  omniboxHost.dataset['part'] = 'omnibox-host';

  bar.append(omniboxHost);
  root.replaceChildren(bar);

  interface MountedNavSlotEntry {
    readonly id: string;
    readonly getButton: () => HTMLButtonElement | null;
    readonly syncPlacement: (mode: 'rail' | 'bottom') => void;
    readonly dispose: () => void;
  }

  let mountedSlots: MountedNavSlotEntry[] = [];
  const getOrderedButtons = (): readonly HTMLButtonElement[] => [
    back.button,
    chat.button,
    ...mountedSlots.map((m) => m.getButton()).filter((b): b is HTMLButtonElement => b !== null),
    settings.button,
  ];
  const syncRoving = attachBarRoving(nav, getOrderedButtons, opts.signal);

  const applyFloatingPlacement = (container: HTMLElement, mode: 'rail' | 'bottom'): void => {
    const tipPlacement = mode === 'rail' ? 'end' : 'top';
    const popPlacement = mode === 'rail' ? 'end-start' : 'top';
    for (const tip of container.querySelectorAll('imp-tooltip')) {
      if (tip.getAttribute('placement') !== tipPlacement) {
        tip.setAttribute('placement', tipPlacement);
      }
    }
    for (const pop of container.querySelectorAll('imp-popover')) {
      if (pop.getAttribute('placement') !== popPlacement) {
        pop.setAttribute('placement', popPlacement);
      }
    }
  };

  back.button.addEventListener('click', (ev) => {
    ev.preventDefault();
    if (back.button.disabled) return;
    void opts.dispatcher.dispatch('workbench.nav.back', undefined, { source: 'pointer', target: back.button });
  }, { signal: opts.signal });

  chat.button.addEventListener('click', (ev) => {
    ev.preventDefault();
    opts.navigateView('chat');
  }, { signal: opts.signal });

  settings.button.addEventListener('click', (ev) => {
    ev.preventDefault();
    opts.navigateView('settings');
  }, { signal: opts.signal });

  const isPhoneViewport = (): boolean =>
    (doc.defaultView?.innerWidth ?? 1280) < RAIL_BREAKPOINT_PX;

  let currentMode: 'rail' | 'bottom' | null = null;
  let currentCollapseIcons = false;

  const syncLayoutAndKb = (kbOpen: boolean): void => {
    const useRail = Boolean(opts.railRoot) && !isPhoneViewport();
    const nextMode: 'rail' | 'bottom' = useRail ? 'rail' : 'bottom';
    const modeChanged = nextMode !== currentMode;
    currentMode = nextMode;

    if (useRail && opts.railRoot) {
      opts.railRoot.hidden = false;
      opts.railRoot.dataset['navMode'] = 'rail';
      nav.dataset['orientation'] = 'vertical';
      moveChildPreservingFocus(opts.railRoot, nav, doc);
      for (const h of handles) h.tooltip.setAttribute('placement', 'end');
    } else {
      if (opts.railRoot) {
        opts.railRoot.hidden = true;
        opts.railRoot.dataset['navMode'] = 'bottom';
      }
      nav.dataset['orientation'] = 'horizontal';
      moveChildPreservingFocus(bar, nav, doc);
      for (const h of handles) h.tooltip.setAttribute('placement', 'top');
    }

    for (const entry of mountedSlots) entry.syncPlacement(nextMode);

    bar.dataset['navMode'] = nextMode;
    bar.dataset['kbOpen'] = kbOpen ? 'true' : 'false';
    const collapseIcons = kbOpen && nextMode === 'bottom' && isPhoneViewport();
    currentCollapseIcons = collapseIcons;
    nav.dataset['kbHidden'] = collapseIcons ? 'true' : 'false';
    for (const btn of getOrderedButtons()) {
      btn.inert = collapseIcons;
    }
    syncRoving();
    if (modeChanged) {
      opts.onModeChange?.(nextMode);
    }
  };

  const clearMountedSlots = (): void => {
    for (const entry of mountedSlots) entry.dispose();
    mountedSlots = [];
  };

  const buildNavSlot = (slot: ChromeSlotContribution): MountedNavSlotEntry => {
    const slotAc = new AbortController();
    const modeNow = (): 'rail' | 'bottom' => currentMode ?? (isPhoneViewport() ? 'bottom' : 'rail');

    if (slot.mountWidget) {
      const host = doc.createElement('div');
      host.className = 'imp-wb-slot-host';
      host.dataset['slotHost'] = slot.id;
      host.dataset['plugin'] = slot.plugin;
      nav.insertBefore(host, settings.button);

      let cleanup: (() => void) | null = null;
      const ret = slot.mountWidget(host, slotAc.signal);
      if (typeof ret === 'function') cleanup = ret;

      const resolvePrimaryBtn = (): HTMLButtonElement | null => {
        const btn = host.querySelector('button');
        if (btn instanceof HTMLButtonElement) {
          btn.dataset['slotId'] = slot.id;
          btn.dataset['plugin'] = slot.plugin;
          return btn;
        }
        return null;
      };

      const syncSlotDom = (): void => {
        const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
        const btn = resolvePrimaryBtn();
        if (btn) {
          btn.dataset['active'] = isActive ? 'true' : 'false';
          btn.inert = currentCollapseIcons;
          if (isActive) btn.setAttribute('aria-current', 'page');
          else btn.removeAttribute('aria-current');
        }
        host.dataset['active'] = isActive ? 'true' : 'false';
        applyFloatingPlacement(host, modeNow());
        syncRoving();
      };

      const stopActive = effect(syncSlotDom);
      let obs: MutationObserver | null = null;
      if (typeof MutationObserver === 'function') {
        obs = new MutationObserver(() => untrack(syncSlotDom));
        obs.observe(host, { childList: true, subtree: true });
      }

      return {
        id: slot.id,
        getButton: resolvePrimaryBtn,
        syncPlacement: (mode) => applyFloatingPlacement(host, mode),
        dispose() {
          obs?.disconnect();
          obs = null;
          stopActive();
          slotAc.abort();
          try { cleanup?.(); } catch { /* ignore teardown error */ }
          host.remove();
        },
      };
    }

    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = `imp-wb-nav-${slot.id.replace(/[^a-z0-9_-]/gi, '-')}`;
    btn.className = 'imp-wb-icon-btn';
    btn.dataset['slotId'] = slot.id;
    btn.dataset['plugin'] = slot.plugin;
    btn.dataset['icon'] = slot.icon;
    btn.setAttribute('aria-label', slot.ariaLabel);
    btn.inert = currentCollapseIcons;

    const icon = doc.createElement('imp-icon') as ImpIcon;
    icon.name = slot.icon;
    icon.size = 'md';
    icon.setAttribute('aria-hidden', 'true');

    const wrap = doc.createElement('span');
    wrap.className = 'imp-wb-icon-wrap';
    const makeCornerBadge = (corner: 'top-end' | 'bottom-end', part: string, tone: 'accent' | 'danger'): ImpBadge => {
      const el = doc.createElement('imp-badge') as ImpBadge;
      el.className = 'imp-wb-nav-badge';
      el.variant = 'solid';
      el.tone = tone;
      el.size = 'sm';
      el.dataset['corner'] = corner;
      el.dataset['part'] = part;
      el.setAttribute('aria-hidden', 'true');
      el.hidden = true;
      return el;
    };
    const badge = makeCornerBadge('top-end', 'count', 'accent');
    const secondaryBadge = makeCornerBadge('bottom-end', 'secondary-count', 'danger');
    wrap.append(icon, badge, secondaryBadge);

    const pip = doc.createElement('span');
    pip.className = 'imp-wb-slot-pip';
    pip.dataset['part'] = 'indicator';
    pip.setAttribute('aria-hidden', 'true');
    pip.hidden = true;

    btn.append(wrap, pip);

    const tip = doc.createElement('imp-tooltip') as ImpTooltip;
    tip.setAttribute('anchor', btn.id);
    tip.setAttribute('placement', modeNow() === 'rail' ? 'end' : 'top');
    tip.setAttribute('text', slot.ariaLabel);

    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      tip.removeAttribute('open');
      if (slot.action.kind === 'view') {
        opts.navigateView(slot.action.viewId);
      } else {
        void opts.dispatcher.dispatch(slot.action.commandId, undefined, { source: 'pointer', target: btn });
      }
    }, { signal: slotAc.signal });

    let spriteEl: SVGSVGElement | null = null;
    const stopSlot = effect(() => {
      const ind = slot.indicator?.value ?? null;
      const isDisabled = slot.disabled?.value ?? false;
      const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
      btn.disabled = isDisabled;
      btn.dataset['active'] = isActive ? 'true' : 'false';
      if (isActive) btn.setAttribute('aria-current', 'page');
      else btn.removeAttribute('aria-current');

      const label = (ind?.ariaLabel || slot.ariaLabel).trim() || slot.id;
      const tipText = (ind?.tooltip || label).trim();
      if (btn.getAttribute('aria-label') !== label) btn.setAttribute('aria-label', label);
      if (tip.getAttribute('text') !== tipText) tip.setAttribute('text', tipText);

      if (ind?.sprite) {
        const nextSprite = ind.sprite();
        nextSprite.setAttribute('aria-hidden', 'true');
        if (spriteEl) spriteEl.replaceWith(nextSprite);
        else wrap.insertBefore(nextSprite, badge);
        spriteEl = nextSprite;
        icon.hidden = true;
      } else {
        spriteEl?.remove();
        spriteEl = null;
        icon.hidden = false;
      }

      const rawCount = ind?.count ?? 0;
      const badgeText = formatNavBadgeCount(rawCount, ind?.cap);
      const hideBadge = badgeText === '';
      const badgeTone = ind?.tone ?? 'accent';
      if (badge.tone !== badgeTone) badge.tone = badgeTone;
      if (badge.hidden !== hideBadge) badge.hidden = hideBadge;
      if (badge.textContent !== badgeText) badge.textContent = badgeText;

      const sec = ind?.secondary;
      const secText = sec ? formatNavBadgeCount(sec.count, sec.cap ?? ind?.cap) : '';
      const hideSec = secText === '';
      const secTone = sec?.tone ?? 'danger';
      if (secondaryBadge.tone !== secTone) secondaryBadge.tone = secTone;
      if (secondaryBadge.hidden !== hideSec) secondaryBadge.hidden = hideSec;
      if (secondaryBadge.textContent !== secText) secondaryBadge.textContent = secText;

      if (!hideBadge && !hideSec) {
        if (wrap.dataset['dualBadge'] !== 'true') wrap.dataset['dualBadge'] = 'true';
      } else if (wrap.dataset['dualBadge'] !== undefined) {
        delete wrap.dataset['dualBadge'];
      }

      if (ind?.glyph && hideBadge) {
        pip.hidden = false;
        pip.dataset['glyph'] = ind.glyph;
        pip.dataset['tone'] = ind.tone;
      } else {
        pip.hidden = true;
        delete pip.dataset['glyph'];
        delete pip.dataset['tone'];
      }
      syncRoving();
    });

    nav.insertBefore(btn, settings.button);
    nav.append(tip);

    return {
      id: slot.id,
      getButton: () => btn,
      syncPlacement: (mode) => tip.setAttribute('placement', mode === 'rail' ? 'end' : 'top'),
      dispose() {
        stopSlot();
        slotAc.abort();
        tip.remove();
        btn.remove();
      },
    };
  };

  const stopSlots = opts.slots
    ? effect(() => {
        const next = selectNavSlots(opts.slots!.value);
        untrack(() => {
          clearMountedSlots();
          mountedSlots = next.map(buildNavSlot);
          syncRoving();
        });
      })
    : null;

  doc.defaultView?.addEventListener('resize', () => syncLayoutAndKb(opts.keyboardOpen.peek()), {
    passive: true,
    signal: opts.signal,
  });

  const stopSync = effect(() => {
    const v = opts.view.value;
    const canBack = opts.canGoBack.value;
    const unread = opts.unreadMention.value;
    const rawUnreadCount = opts.unreadCount?.value ?? 0;
    const unreadCount = Number.isFinite(rawUnreadCount) && rawUnreadCount >= 1 ? Math.floor(rawUnreadCount) : 0;
    const rawMentionCount = opts.unreadMentionCount?.value ?? 0;
    const mentionCount = Number.isFinite(rawMentionCount) && rawMentionCount >= 1
      ? Math.min(unreadCount, Math.floor(rawMentionCount))
      : 0;
    const restartCount = opts.pendingRestartCount.value;
    const kbOpen = opts.keyboardOpen.value;

    // Back stays mounted in the exact same slot when disabled -> 0.0px shift.
    back.button.disabled = !canBack;
    back.button.setAttribute('aria-disabled', canBack ? 'false' : 'true');
    back.button.dataset['active'] = 'false';

    const onChat = v === 'chat';
    chat.button.dataset['active'] = onChat ? 'true' : 'false';
    if (onChat) chat.button.setAttribute('aria-current', 'page');
    else chat.button.removeAttribute('aria-current');
    const showMentionPip = !onChat && unread && unreadCount === 0;
    let chatLabel = 'Chat';
    if (mentionCount > 0) {
      const mp = `${mentionCount} unread ${mentionCount === 1 ? 'mention' : 'mentions'}`;
      const other = unreadCount - mentionCount;
      chatLabel = other > 0
        ? `Chat \u00b7 ${mp}, ${other} other unread ${other === 1 ? 'message' : 'messages'}`
        : `Chat \u00b7 ${mp}`;
    } else if (unreadCount > 0) {
      chatLabel = `Chat \u00b7 ${unreadCount} unread ${unreadCount === 1 ? 'message' : 'messages'}`;
    } else if (showMentionPip) {
      chatLabel = 'Chat \u00b7 unread mention';
    }
    if (chat.button.getAttribute('aria-label') !== chatLabel) chat.button.setAttribute('aria-label', chatLabel);
    if (chat.tooltip.getAttribute('text') !== chatLabel) chat.tooltip.setAttribute('text', chatLabel);
    if (chat.badge) {
      const hasMention = mentionCount > 0;
      const badgeText = hasMention ? `@${formatNavBadgeCount(mentionCount)}` : formatNavBadgeCount(unreadCount);
      const hideBadge = badgeText === '';
      const wantTone = hasMention ? 'warn' : 'accent';
      const wantVariant = hasMention ? 'solid' : 'soft';
      const wantKind = hasMention ? 'mention' : (hideBadge ? '' : 'unread');
      if (chat.badge.tone !== wantTone) chat.badge.tone = wantTone;
      if (chat.badge.variant !== wantVariant) chat.badge.variant = wantVariant;
      if (wantKind) {
        if (chat.badge.dataset['kind'] !== wantKind) chat.badge.dataset['kind'] = wantKind;
      } else if (chat.badge.dataset['kind'] !== undefined) {
        delete chat.badge.dataset['kind'];
      }
      if (chat.badge.hidden !== hideBadge) chat.badge.hidden = hideBadge;
      if (chat.badge.textContent !== badgeText) chat.badge.textContent = badgeText;
    }
    chat.pip.hidden = !showMentionPip;
    chat.pip.dataset['tone'] = 'warn';
    chat.pip.dataset['glyph'] = 'diamond';

    const onSettings = v === 'settings';
    settings.button.dataset['active'] = onSettings ? 'true' : 'false';
    if (onSettings) settings.button.setAttribute('aria-current', 'page');
    else settings.button.removeAttribute('aria-current');
    const settingsLabel = restartCount > 0 ? 'Settings \u00b7 restart pending' : 'Settings';
    settings.button.setAttribute('aria-label', settingsLabel);
    settings.tooltip.setAttribute('text', settingsLabel);
    settings.pip.hidden = restartCount <= 0;
    settings.pip.dataset['tone'] = 'warn';

    syncLayoutAndKb(kbOpen);
  });

  opts.signal.addEventListener('abort', () => {
    stopSync();
    stopSlots?.();
    clearMountedSlots();
  }, { once: true });

  return {
    element: bar,
    navElement: nav,
    omniboxHost,
    buttons: Object.freeze({
      back: back.button,
      chat: chat.button,
      settings: settings.button,
    }),
  };
}
