// workbench.bottombar — Unified navigation (collapsible vertical start rail >=600px, expanded by default >=1024px, icon-only mobile grid <600px) + standalone Omnibox bar.
import type { Dispatcher } from '@imp/core/dispatch';
import { type ReadonlySignal, effect, untrack } from '@imp/core/reactive';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import { attachKeyboardScrollAnchor } from '@imp/components/scroll_helpers';
import '@imp/components/tooltip';
import type { ImpTooltip } from '@imp/components/tooltip';
import {
  SETTINGS_PAGE_ID,
  type WorkbenchPageDescriptor,
  type WorkbenchPageRuntimeHook,
} from './pages';
import { type ChromeSlotContribution, attachBarRoving, formatNavBadgeCount } from './topbar';

export { formatNavBadgeCount };

/** Viewport width threshold where navigation promotes from phone bottom row to a vertical start rail. */
export const RAIL_BREAKPOINT_PX = 600;

/** Viewport width threshold where the vertical start rail defaults to expanded (icon + label). */
export const RAIL_EXPAND_BREAKPOINT_PX = 1024;

/** DOM ID of the vertical navigation rail's collapse/expand toggle button. */
export const RAIL_TOGGLE_BUTTON_ID = 'imp-wb-rail-toggle';

const RAIL_NAV_ID = 'imp-wb-nav';
const TIP_SUPPRESSED_ATTR = 'data-wb-tip-suppressed';

const BUILTIN_NAV_IDS: ReadonlySet<string> = new Set(['back', SETTINGS_PAGE_ID]);

/** Resolves whether the vertical navigation rail renders expanded for the given viewport width and preferences. */
export function resolveRailExpanded(
  viewportWidth: number,
  desktopCollapsed: boolean,
  compactExpanded = false,
): boolean {
  if (!Number.isFinite(viewportWidth) || viewportWidth < RAIL_BREAKPOINT_PX) return false;
  if (viewportWidth >= RAIL_EXPAND_BREAKPOINT_PX) return !desktopCollapsed;
  return Boolean(compactExpanded);
}

/** Returns non-page plugin chrome slots registered for the unified primary nav bar (`region === 'bottom-nav'`). */
export function selectNavSlots(
  all: readonly ChromeSlotContribution[],
  excludeIds?: ReadonlySet<string>,
): readonly ChromeSlotContribution[] {
  return [...all]
    .filter((s) => s.region === 'bottom-nav' && !BUILTIN_NAV_IDS.has(s.id) && !excludeIds?.has(s.id))
    .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id));
}

export interface WorkbenchPageUnreadState {
  readonly count: number;
  readonly mentions?: number;
  readonly mentionPip?: boolean;
}

export interface WorkbenchBottombarOptions {
  readonly view: ReadonlySignal<string>;
  readonly canGoBack: ReadonlySignal<boolean>;
  readonly pendingRestartCount: ReadonlySignal<number>;
  readonly keyboardOpen: ReadonlySignal<boolean>;
  /** Enabled declarative `[[ui.pages]]` descriptors driving primary and action nav buttons. */
  readonly pages?: ReadonlySignal<readonly WorkbenchPageDescriptor[]>;
  /** Live runtime hooks keyed by owned `page.id` (indicators, unread badges, popovers). */
  readonly pageHooks?: ReadonlySignal<ReadonlyMap<string, WorkbenchPageRuntimeHook>>;
  /** Generic event-driven unread counts keyed by `page.id` (`imp-workbench-view-unread`). */
  readonly pageUnread?: ReadonlySignal<ReadonlyMap<string, WorkbenchPageUnreadState>>;
  /** Optional resolver returning a live widget mount for a page's `navWidget` (reactive via `navWidgetsVersion`). */
  readonly resolveNavWidget?: (
    widgetKind: string,
    page: WorkbenchPageDescriptor,
  ) => ((host: HTMLElement, signal: AbortSignal) => void | (() => void)) | undefined;
  readonly navWidgetsVersion?: ReadonlySignal<number>;
  readonly slots?: ReadonlySignal<readonly ChromeSlotContribution[]>;
  /** Persisted desktop (`>= 1024px`) rail collapse preference (`false` = expanded by default). */
  readonly railCollapsed?: ReadonlySignal<boolean>;
  /** Session-local compact/tablet (`600..1023px`) rail expansion override (`false` = compact by default). */
  readonly compactRailExpanded?: ReadonlySignal<boolean>;
  readonly navigateView: (viewId: string) => void;
  readonly dispatcher: Dispatcher;
  readonly signal: AbortSignal;
  /** Optional `<imp-shell>` `[data-slot='rail']` pane hosting the vertical nav cluster at `>= 600px`. */
  readonly railRoot?: HTMLElement;
  /** Optional callback fired when nav placement switches between `'rail'` and `'bottom'`. */
  readonly onModeChange?: (mode: 'rail' | 'bottom') => void;
  /** Optional callback fired when the vertical rail's resolved expanded state changes. */
  readonly onExpandedChange?: (expanded: boolean) => void;
}

export interface MountedWorkbenchBottombar {
  readonly element: HTMLElement;
  readonly navElement: HTMLElement;
  readonly omniboxHost: HTMLElement;
  readonly buttons: Readonly<Record<'back' | 'settings', HTMLButtonElement>>;
  readonly railToggle: HTMLButtonElement | null;
}

interface BottomButtonHandle {
  readonly button: HTMLButtonElement;
  readonly tooltip: ImpTooltip;
  readonly pip: HTMLSpanElement;
}

interface NavRenderSpec {
  readonly key: string;
  readonly id: string;
  readonly plugin: string;
  readonly cluster: 'primary' | 'actions';
  readonly order: number;
  readonly icon: string;
  readonly title: string;
  readonly label?: string;
  readonly ariaLabel: string;
  readonly navWidget?: string;
  readonly action: ChromeSlotContribution['action'];
  readonly disabled?: ReadonlySignal<boolean>;
  readonly indicator?: ChromeSlotContribution['indicator'];
  readonly getUnread?: () => WorkbenchPageUnreadState | null;
  readonly renderPopover?: ChromeSlotContribution['renderPopover'];
  readonly mountWidget?: ChromeSlotContribution['mountWidget'];
}

function makeNavLabel(doc: Document, text: string): HTMLSpanElement {
  const el = doc.createElement('span');
  el.className = 'imp-wb-nav-label';
  el.dataset['part'] = 'nav-label';
  el.setAttribute('aria-hidden', 'true');
  el.textContent = text;
  return el;
}

function setTooltipSuppressed(tip: Element, suppressed: boolean): void {
  if (suppressed) {
    if (tip.getAttribute('disabled') === null) tip.setAttribute('disabled', '');
    if (tip.getAttribute('open') !== null) tip.removeAttribute('open');
    const pop = tip as Element & { hidePopover?: () => void; matches?: (sel: string) => boolean };
    if (typeof pop.hidePopover === 'function' && typeof pop.matches === 'function') {
      try {
        if (pop.matches(':popover-open')) pop.hidePopover();
      } catch {
        /* ignore detached/non-popover element */
      }
    }
  } else if (tip.getAttribute('disabled') !== null) {
    tip.removeAttribute('disabled');
  }
}

function syncTooltipState(tip: Element, mode: 'rail' | 'bottom', expanded: boolean): void {
  const placement = mode === 'rail' ? 'end' : 'top';
  if (tip.getAttribute('placement') !== placement) tip.setAttribute('placement', placement);
  setTooltipSuppressed(tip, mode === 'rail' && expanded);
}

function makeIconSlot(
  doc: Document,
  id: 'back' | 'settings',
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

  const labelEl = makeNavLabel(doc, label);
  button.append(icon, pip, labelEl);

  const tooltip = doc.createElement('imp-tooltip') as ImpTooltip;
  tooltip.setAttribute('anchor', button.id);
  tooltip.setAttribute('placement', 'top');
  tooltip.setAttribute('text', label);

  return { button, tooltip, pip };
}

function moveChildPreservingFocus(
  parent: HTMLElement,
  child: HTMLElement,
  doc: Document,
  before: Node | null = null,
): void {
  if (child.parentNode === parent && (before === null || child.nextSibling === before)) return;
  const active = doc.activeElement instanceof HTMLElement && child.contains(doc.activeElement)
    ? doc.activeElement
    : null;
  const insert = (): void => {
    if (before && before.parentNode === parent) parent.insertBefore(child, before);
    else parent.append(child);
  };
  const withMoveBefore = parent as HTMLElement & { moveBefore?: (node: Node, ref: Node | null) => void };
  if (typeof withMoveBefore.moveBefore === 'function' && child.isConnected && parent.isConnected) {
    try {
      withMoveBefore.moveBefore(child, before && before.parentNode === parent ? before : null);
    } catch {
      insert();
    }
  } else {
    insert();
  }
  if (active && doc.activeElement !== active) {
    active.focus({ preventScroll: true });
  }
}

function formatUnreadAriaLabel(
  baseLabel: string,
  unreadCount: number,
  mentionCount: number,
  showMentionPip: boolean,
): string {
  if (mentionCount > 0) {
    const mp = `${mentionCount} unread ${mentionCount === 1 ? 'mention' : 'mentions'}`;
    const other = Math.max(0, unreadCount - mentionCount);
    return other > 0
      ? `${baseLabel} \u00b7 ${mp}, ${other} other unread ${other === 1 ? 'message' : 'messages'}`
      : `${baseLabel} \u00b7 ${mp}`;
  }
  if (unreadCount > 0) {
    return `${baseLabel} \u00b7 ${unreadCount} unread ${unreadCount === 1 ? 'message' : 'messages'}`;
  }
  if (showMentionPip) {
    return `${baseLabel} \u00b7 unread mention`;
  }
  return baseLabel;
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
  nav.id = RAIL_NAV_ID;
  nav.className = 'imp-wb-nav';
  nav.dataset['part'] = 'nav';
  nav.dataset['widget'] = 'workbench.nav';
  nav.setAttribute('aria-label', 'Navigation');

  const back = makeIconSlot(doc, 'back', 'arrow-left', 'Back');
  const settings = makeIconSlot(doc, SETTINGS_PAGE_ID, 'settings', 'Settings');

  const handles: readonly BottomButtonHandle[] = [back, settings];
  nav.append(
    back.button,
    settings.button,
    back.tooltip,
    settings.tooltip,
  );
  attachKeyboardScrollAnchor(nav, { signal: opts.signal, enabled: () => nav.dataset['orientation'] === 'vertical' });

  let railFooter: HTMLDivElement | null = null;
  let railToggle: HTMLButtonElement | null = null;
  let railToggleIcon: ImpIcon | null = null;
  let railToggleTip: ImpTooltip | null = null;
  if (opts.railRoot) {
    railFooter = doc.createElement('div');
    railFooter.className = 'imp-wb-rail-footer';
    railFooter.dataset['part'] = 'rail-footer';

    railToggle = doc.createElement('button');
    railToggle.type = 'button';
    railToggle.id = RAIL_TOGGLE_BUTTON_ID;
    railToggle.className = 'imp-wb-icon-btn imp-wb-rail-toggle';
    railToggle.dataset['part'] = 'rail-toggle';
    railToggle.setAttribute('aria-controls', RAIL_NAV_ID);
    railToggle.setAttribute('aria-expanded', 'true');
    railToggle.setAttribute('aria-label', 'Collapse navigation');

    railToggleIcon = doc.createElement('imp-icon') as ImpIcon;
    railToggleIcon.name = 'chevron-left';
    railToggleIcon.size = 'md';
    railToggleIcon.setAttribute('aria-hidden', 'true');

    railToggle.append(railToggleIcon, makeNavLabel(doc, 'Collapse'));

    railToggleTip = doc.createElement('imp-tooltip') as ImpTooltip;
    railToggleTip.setAttribute('anchor', RAIL_TOGGLE_BUTTON_ID);
    railToggleTip.setAttribute('placement', 'end');
    railToggleTip.setAttribute('text', 'Collapse navigation');

    const toggleBtn = railToggle;
    const toggleTip = railToggleTip;
    toggleBtn.addEventListener('click', (ev) => {
      ev.preventDefault();
      if (toggleBtn.disabled || toggleBtn.hidden) return;
      toggleTip.removeAttribute('open');
      const source = ev.detail === 0 ? 'keyboard' : 'pointer';
      void opts.dispatcher.dispatch('workbench.nav.toggle_rail', undefined, { source, target: toggleBtn });
    }, { signal: opts.signal });

    railFooter.append(railToggle, railToggleTip);
    opts.railRoot.append(railFooter);
  }

  const omniboxHost = doc.createElement('div');
  omniboxHost.dataset['part'] = 'omnibox-host';

  bar.append(omniboxHost);
  root.replaceChildren(bar);

  interface MountedNavSlotEntry {
    readonly key: string;
    readonly id: string;
    readonly cluster: 'primary' | 'actions';
    readonly order: number;
    readonly rootEl: HTMLElement;
    readonly getButton: () => HTMLButtonElement | null;
    readonly syncPlacement: (mode: 'rail' | 'bottom', expanded: boolean) => void;
    readonly dispose: () => void;
  }

  let mountedPrimary: MountedNavSlotEntry[] = [];
  let mountedActionsBefore: MountedNavSlotEntry[] = [];
  let mountedActionsAfter: MountedNavSlotEntry[] = [];
  let settingsVisible = true;
  let settingsNavOrder = 100;
  let settingsBaseLabel = 'Settings';

  const allMountedSlots = (): readonly MountedNavSlotEntry[] => [
    ...mountedPrimary,
    ...mountedActionsBefore,
    ...mountedActionsAfter,
  ];

  const getOrderedButtons = (): readonly HTMLButtonElement[] => [
    back.button,
    ...mountedPrimary.map((m) => m.getButton()).filter((b): b is HTMLButtonElement => b !== null),
    ...mountedActionsBefore.map((m) => m.getButton()).filter((b): b is HTMLButtonElement => b !== null),
    ...(settingsVisible ? [settings.button] : []),
    ...mountedActionsAfter.map((m) => m.getButton()).filter((b): b is HTMLButtonElement => b !== null),
  ];
  const syncRoving = attachBarRoving(nav, getOrderedButtons, opts.signal);

  const applyFloatingPlacement = (
    container: HTMLElement,
    mode: 'rail' | 'bottom',
    expanded: boolean,
    primaryBtn: HTMLButtonElement | null,
  ): void => {
    const tipPlacement = mode === 'rail' ? 'end' : 'top';
    const popPlacement = mode === 'rail' ? 'end-start' : 'top';
    const suppress = mode === 'rail' && expanded;
    for (const tip of container.querySelectorAll('imp-tooltip')) {
      if (tip.closest('imp-popover')) continue;
      if (tip.getAttribute('placement') !== tipPlacement) {
        tip.setAttribute('placement', tipPlacement);
      }
      if (suppress) {
        if (tip.getAttribute(TIP_SUPPRESSED_ATTR) !== 'true') {
          tip.setAttribute(TIP_SUPPRESSED_ATTR, 'true');
        }
        setTooltipSuppressed(tip, true);
      } else if (tip.getAttribute(TIP_SUPPRESSED_ATTR) === 'true') {
        tip.removeAttribute(TIP_SUPPRESSED_ATTR);
        const keepDisabled = Boolean(primaryBtn?.disabled) || Boolean(container.querySelector('imp-popover[open]'));
        setTooltipSuppressed(tip, keepDisabled);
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

  settings.button.addEventListener('click', (ev) => {
    ev.preventDefault();
    opts.navigateView(SETTINGS_PAGE_ID);
  }, { signal: opts.signal });

  const readViewportWidth = (): number => doc.defaultView?.innerWidth ?? 1280;
  const isPhoneViewport = (): boolean => readViewportWidth() < RAIL_BREAKPOINT_PX;

  let currentMode: 'rail' | 'bottom' | null = null;
  let currentExpanded: boolean | null = null;
  let currentCollapseIcons = false;

  const syncLayoutAndKb = (
    kbOpen: boolean,
    desktopCollapsed = opts.railCollapsed?.peek() ?? false,
    compactExpanded = opts.compactRailExpanded?.peek() ?? false,
  ): void => {
    const vw = readViewportWidth();
    const useRail = Boolean(opts.railRoot) && vw >= RAIL_BREAKPOINT_PX;
    const nextMode: 'rail' | 'bottom' = useRail ? 'rail' : 'bottom';
    const nextExpanded = useRail && resolveRailExpanded(vw, desktopCollapsed, compactExpanded);
    const modeChanged = nextMode !== currentMode;
    const expandedChanged = nextExpanded !== currentExpanded;
    const toggleHadFocus = !useRail && Boolean(railToggle && doc.activeElement === railToggle);
    currentMode = nextMode;
    currentExpanded = nextExpanded;
    const expandedAttr = nextExpanded ? 'true' : 'false';
    const kbAttr = kbOpen ? 'true' : 'false';

    if (useRail && opts.railRoot) {
      if (opts.railRoot.hidden) opts.railRoot.hidden = false;
      if (opts.railRoot.dataset['navMode'] !== 'rail') opts.railRoot.dataset['navMode'] = 'rail';
      if (opts.railRoot.dataset['expanded'] !== expandedAttr) opts.railRoot.dataset['expanded'] = expandedAttr;
      if (opts.railRoot.dataset['kbOpen'] !== kbAttr) opts.railRoot.dataset['kbOpen'] = kbAttr;
      if (nav.dataset['orientation'] !== 'vertical') nav.dataset['orientation'] = 'vertical';
      if (nav.dataset['expanded'] !== expandedAttr) nav.dataset['expanded'] = expandedAttr;
      moveChildPreservingFocus(opts.railRoot, nav, doc, railFooter);
      if (railFooter && railToggle && railToggleIcon && railToggleTip) {
        if (railFooter.hidden) railFooter.hidden = false;
        if (railToggle.hidden) railToggle.hidden = false;
        if (railToggle.inert) railToggle.inert = false;
        const toggleLabel = nextExpanded ? 'Collapse navigation' : 'Expand navigation';
        const toggleIcon = nextExpanded ? 'chevron-left' : 'chevron-right';
        if (railToggle.getAttribute('aria-expanded') !== expandedAttr) {
          railToggle.setAttribute('aria-expanded', expandedAttr);
        }
        if (railToggle.getAttribute('aria-label') !== toggleLabel) {
          railToggle.setAttribute('aria-label', toggleLabel);
        }
        if (railToggleIcon.name !== toggleIcon) railToggleIcon.name = toggleIcon;
        if (railToggleTip.getAttribute('text') !== toggleLabel) {
          railToggleTip.setAttribute('text', toggleLabel);
        }
        if (modeChanged || expandedChanged) syncTooltipState(railToggleTip, 'rail', nextExpanded);
      }
    } else {
      if (opts.railRoot) {
        if (!opts.railRoot.hidden) opts.railRoot.hidden = true;
        if (opts.railRoot.dataset['navMode'] !== 'bottom') opts.railRoot.dataset['navMode'] = 'bottom';
        if (opts.railRoot.dataset['expanded'] !== 'false') opts.railRoot.dataset['expanded'] = 'false';
        if (opts.railRoot.dataset['kbOpen'] !== kbAttr) opts.railRoot.dataset['kbOpen'] = kbAttr;
      }
      if (railFooter && railToggle && railToggleTip) {
        if (!railFooter.hidden) railFooter.hidden = true;
        if (!railToggle.hidden) railToggle.hidden = true;
        if (!railToggle.inert) railToggle.inert = true;
        if (modeChanged || expandedChanged) setTooltipSuppressed(railToggleTip, true);
      }
      if (nav.dataset['orientation'] !== 'horizontal') nav.dataset['orientation'] = 'horizontal';
      if (nav.dataset['expanded'] !== 'false') nav.dataset['expanded'] = 'false';
      moveChildPreservingFocus(bar, nav, doc);
    }

    // Mirror imp-shell's `data-has-rail-start` synchronously so bottombar.css needs no root `:has()`.
    const railParent = opts.railRoot?.parentElement;
    if (
      opts.railRoot &&
      railParent &&
      (opts.railRoot.dataset['slot'] || opts.railRoot.getAttribute('slot')) === 'rail' &&
      opts.railRoot.dataset['side'] !== 'end'
    ) {
      if (useRail) {
        if (railParent.getAttribute('data-has-rail-start') === null) railParent.setAttribute('data-has-rail-start', '');
      } else if (railParent.getAttribute('data-has-rail-start') !== null) {
        railParent.removeAttribute('data-has-rail-start');
      }
    }

    if (modeChanged || expandedChanged) {
      for (const h of handles) syncTooltipState(h.tooltip, nextMode, nextExpanded);
      for (const entry of allMountedSlots()) entry.syncPlacement(nextMode, nextExpanded);
    }

    if (bar.dataset['navMode'] !== nextMode) bar.dataset['navMode'] = nextMode;
    if (bar.dataset['kbOpen'] !== kbAttr) bar.dataset['kbOpen'] = kbAttr;
    const collapseIcons = kbOpen && nextMode === 'bottom' && vw < RAIL_BREAKPOINT_PX;
    const collapseChanged = collapseIcons !== currentCollapseIcons;
    currentCollapseIcons = collapseIcons;
    const kbHiddenAttr = collapseIcons ? 'true' : 'false';
    if (nav.dataset['kbHidden'] !== kbHiddenAttr) nav.dataset['kbHidden'] = kbHiddenAttr;
    if (collapseChanged || modeChanged) {
      for (const btn of getOrderedButtons()) {
        if (btn.inert !== collapseIcons) btn.inert = collapseIcons;
      }
    }
    syncRoving();
    if (toggleHadFocus && !collapseIcons) {
      const ordered = getOrderedButtons();
      const fallback = ordered.find((b) => b.dataset['active'] === 'true' && !b.disabled && !b.hidden && !b.inert)
        ?? ordered.find((b) => !b.disabled && !b.hidden && !b.inert);
      fallback?.focus({ preventScroll: true });
    }
    if (modeChanged) {
      opts.onModeChange?.(nextMode);
    }
    if (expandedChanged) {
      opts.onExpandedChange?.(nextExpanded);
    }
  };

  const entryByKey = new Map<string, MountedNavSlotEntry>();

  const clearMountedSlots = (): void => {
    for (const entry of entryByKey.values()) entry.dispose();
    entryByKey.clear();
    mountedPrimary = [];
    mountedActionsBefore = [];
    mountedActionsAfter = [];
  };

  const buildNavSlot = (slot: NavRenderSpec): MountedNavSlotEntry => {
    const slotAc = new AbortController();
    const slotLabelText = (slot.label?.trim() || slot.ariaLabel.trim()) || slot.id;
    const modeNow = (): 'rail' | 'bottom' =>
      currentMode ?? (Boolean(opts.railRoot) && !isPhoneViewport() ? 'rail' : 'bottom');
    const expandedNow = (): boolean =>
      currentExpanded ?? (
        Boolean(opts.railRoot) &&
        resolveRailExpanded(
          readViewportWidth(),
          opts.railCollapsed?.peek() ?? false,
          opts.compactRailExpanded?.peek() ?? false,
        )
      );

    if (slot.mountWidget) {
      const host = doc.createElement('div');
      host.className = 'imp-wb-slot-host';
      host.dataset['slotHost'] = slot.id;
      host.dataset['plugin'] = slot.plugin;
      if (slot.navWidget) host.dataset['navWidget'] = slot.navWidget;

      // Zero-shift declarative fallback button shown only until the widget attaches its own button.
      const fallbackBtn = doc.createElement('button');
      fallbackBtn.type = 'button';
      fallbackBtn.className = 'imp-wb-icon-btn';
      fallbackBtn.dataset['slotId'] = slot.id;
      fallbackBtn.dataset['plugin'] = slot.plugin;
      if (slot.navWidget) fallbackBtn.dataset['navWidget'] = slot.navWidget;
      fallbackBtn.dataset['icon'] = slot.icon;
      fallbackBtn.dataset['navFallback'] = 'true';
      fallbackBtn.setAttribute('aria-label', slot.ariaLabel);
      const fbIcon = doc.createElement('imp-icon') as ImpIcon;
      fbIcon.name = slot.icon;
      fbIcon.size = 'md';
      fbIcon.setAttribute('aria-hidden', 'true');
      fallbackBtn.append(fbIcon);
      fallbackBtn.addEventListener('click', (ev) => {
        ev.preventDefault();
        if (slot.action.kind === 'view') opts.navigateView(slot.action.viewId);
        else void opts.dispatcher.dispatch(slot.action.commandId, undefined, { source: 'pointer', target: fallbackBtn });
      }, { signal: slotAc.signal });

      const labelEl = makeNavLabel(doc, slotLabelText);
      let cleanup: (() => void) | null = null;
      const ret = slot.mountWidget(host, slotAc.signal);
      if (typeof ret === 'function') cleanup = ret;
      if (!host.querySelector('button')) {
        host.append(fallbackBtn);
      }

      const resolvePrimaryBtn = (): HTMLButtonElement | null => {
        const buttons = Array.from(host.querySelectorAll('button'));
        const widgetBtn = buttons.find((b) => b !== fallbackBtn) ?? null;
        if (widgetBtn && fallbackBtn.isConnected) {
          fallbackBtn.remove();
        }
        const btn = widgetBtn ?? (fallbackBtn.isConnected ? fallbackBtn : null);
        if (btn instanceof HTMLButtonElement) {
          if (btn.dataset['slotId'] !== slot.id) btn.dataset['slotId'] = slot.id;
          if (btn.dataset['plugin'] !== slot.plugin) btn.dataset['plugin'] = slot.plugin;
          if (slot.navWidget && btn.dataset['navWidget'] !== slot.navWidget) btn.dataset['navWidget'] = slot.navWidget;
          return btn;
        }
        return null;
      };

      let lastBtn: HTMLButtonElement | null = null;
      let lastBtnFocusSig = '';
      let lastPlacementSig = '';
      const syncSlotDom = (forceFloating = false): void => {
        const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
        const activeAttr = isActive ? 'true' : 'false';
        const btn = resolvePrimaryBtn();
        if (btn) {
          if (btn.dataset['active'] !== activeAttr) btn.dataset['active'] = activeAttr;
          if (btn.inert !== currentCollapseIcons) btn.inert = currentCollapseIcons;
          if (isActive) {
            if (btn.getAttribute('aria-current') !== 'page') btn.setAttribute('aria-current', 'page');
          } else if (btn.getAttribute('aria-current') !== null) {
            btn.removeAttribute('aria-current');
          }
          if (labelEl.parentNode !== btn) btn.append(labelEl);
        }
        if (host.dataset['active'] !== activeAttr) host.dataset['active'] = activeAttr;
        const mode = modeNow();
        const expanded = expandedNow();
        const placementSig = `${mode}:${expanded ? '1' : '0'}`;
        if (forceFloating || btn !== lastBtn || placementSig !== lastPlacementSig) {
          lastPlacementSig = placementSig;
          applyFloatingPlacement(host, mode, expanded, btn);
        }
        const focusSig = btn ? `${btn.disabled ? 1 : 0}${btn.hidden ? 1 : 0}${btn.inert ? 1 : 0}` : '';
        if (btn !== lastBtn || focusSig !== lastBtnFocusSig) {
          lastBtn = btn;
          lastBtnFocusSig = focusSig;
          syncRoving();
        }
      };

      const nodeTouchesChrome = (node: Node): { btn: boolean; floating: boolean } => {
        if (node === labelEl) return { btn: true, floating: false };
        if (node.nodeType !== 1) return { btn: false, floating: false };
        const el = node as Element;
        const tag = el.tagName;
        if (tag === 'BUTTON') return { btn: true, floating: false };
        if (tag === 'IMP-TOOLTIP' || tag === 'IMP-POPOVER') {
          return { btn: Boolean(el.querySelector?.('button')), floating: true };
        }
        if (!el.firstElementChild || typeof el.querySelector !== 'function') {
          return { btn: false, floating: false };
        }
        return {
          btn: Boolean(el.querySelector('button')),
          floating: Boolean(el.querySelector('imp-tooltip, imp-popover')),
        };
      };

      const stopActive = effect(() => syncSlotDom(false));
      let obs: MutationObserver | null = null;
      if (typeof MutationObserver === 'function') {
        obs = new MutationObserver((records) => {
          untrack(() => {
            let needBtn = Boolean(lastBtn && (!lastBtn.isConnected || labelEl.parentNode !== lastBtn));
            let needFloating = false;
            let needAttrFloating = false;
            let needRoving = false;
            for (const r of records) {
              if (r.type === 'childList') {
                if (needBtn && needFloating) continue;
                for (let i = 0; i < r.addedNodes.length; i += 1) {
                  const hit = nodeTouchesChrome(r.addedNodes[i]!);
                  if (hit.btn) needBtn = true;
                  if (hit.floating) needFloating = true;
                }
                for (let i = 0; i < r.removedNodes.length; i += 1) {
                  const hit = nodeTouchesChrome(r.removedNodes[i]!);
                  if (hit.btn) needBtn = true;
                }
              } else if (r.type === 'attributes') {
                if (r.target === lastBtn) {
                  needRoving = true;
                } else if (
                  r.target.nodeType === 1 &&
                  (r.target as Element).tagName === 'IMP-TOOLTIP' &&
                  (r.target as Element).getAttribute('disabled') === null
                ) {
                  needAttrFloating = true;
                }
              }
            }
            if (needBtn || needRoving) {
              syncSlotDom(needFloating || (needAttrFloating && expandedNow()));
            } else if (needFloating || (needAttrFloating && expandedNow())) {
              applyFloatingPlacement(host, modeNow(), expandedNow(), lastBtn ?? resolvePrimaryBtn());
            }
          });
        });
        obs.observe(host, { childList: true, subtree: true, attributes: true, attributeFilter: ['disabled'] });
      }

      return {
        key: slot.key,
        id: slot.id,
        cluster: slot.cluster,
        order: slot.order,
        rootEl: host,
        getButton: resolvePrimaryBtn,
        syncPlacement: (mode, expanded) => {
          lastPlacementSig = `${mode}:${expanded ? '1' : '0'}`;
          applyFloatingPlacement(host, mode, expanded, resolvePrimaryBtn());
        },
        dispose() {
          obs?.disconnect();
          obs = null;
          stopActive();
          slotAc.abort();
          try { cleanup?.(); } catch { /* ignore teardown error */ }
          labelEl.remove();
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
    if (slot.navWidget) btn.dataset['navWidget'] = slot.navWidget;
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

    btn.append(wrap, pip, makeNavLabel(doc, slotLabelText));

    const tip = doc.createElement('imp-tooltip') as ImpTooltip;
    tip.setAttribute('anchor', btn.id);
    tip.setAttribute('text', slot.ariaLabel);
    syncTooltipState(tip, modeNow(), expandedNow());

    let pop: ImpPopover | null = null;
    let popAc: AbortController | null = null;
    const closePop = (): void => {
      if (pop) pop.open = false;
      popAc?.abort();
      popAc = null;
    };
    const openPop = (): void => {
      if (!slot.renderPopover || btn.disabled) return;
      if (!pop) {
        pop = doc.createElement('imp-popover') as ImpPopover;
        pop.trigger = 'manual';
        pop.placement = modeNow() === 'rail' ? 'end-start' : 'top';
        pop.anchor = btn;
        nav.append(pop);
      }
      popAc?.abort();
      popAc = new AbortController();
      const body = doc.createElement('div');
      slot.renderPopover(body, { close: closePop, signal: popAc.signal });
      pop.replaceChildren(body);
      pop.show(btn);
    };

    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      tip.removeAttribute('open');
      if (pop?.open) pop.open = false;
      if (slot.action.kind === 'view') {
        opts.navigateView(slot.action.viewId);
      } else {
        void opts.dispatcher.dispatch(slot.action.commandId, undefined, { source: 'pointer', target: btn });
      }
    }, { signal: slotAc.signal });

    if (slot.renderPopover) {
      btn.setAttribute('aria-haspopup', 'dialog');
      btn.addEventListener('keydown', (ev) => {
        if (ev.key === 'ArrowDown' && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
          ev.preventDefault();
          openPop();
        }
      }, { signal: slotAc.signal });
    }

    let spriteEl: SVGSVGElement | null = null;
    let lastDisabled: boolean | null = null;
    const stopSlot = effect(() => {
      const ind = slot.indicator?.value ?? null;
      const unread = slot.getUnread?.() ?? null;
      const isDisabled = slot.disabled?.value ?? false;
      const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
      const activeAttr = isActive ? 'true' : 'false';
      if (btn.disabled !== isDisabled) btn.disabled = isDisabled;
      if (btn.dataset['active'] !== activeAttr) btn.dataset['active'] = activeAttr;
      if (isActive) {
        if (btn.getAttribute('aria-current') !== 'page') btn.setAttribute('aria-current', 'page');
      } else if (btn.getAttribute('aria-current') !== null) {
        btn.removeAttribute('aria-current');
      }

      const rawUnread = unread?.count ?? 0;
      const unreadCount = Number.isFinite(rawUnread) && rawUnread >= 1 ? Math.floor(rawUnread) : 0;
      const rawMentions = unread?.mentions ?? 0;
      const mentionCount =
        Number.isFinite(rawMentions) && rawMentions >= 1
          ? Math.min(unreadCount > 0 ? unreadCount : Math.floor(rawMentions), Math.floor(rawMentions))
          : 0;
      const showMentionPip = !isActive && Boolean(unread?.mentionPip) && unreadCount === 0 && mentionCount === 0;
      const hasUnreadDisplay = !ind && (unreadCount > 0 || mentionCount > 0 || showMentionPip);

      const baseLabel = (ind?.ariaLabel || slot.ariaLabel).trim() || slot.id;
      const label = hasUnreadDisplay
        ? formatUnreadAriaLabel(slot.ariaLabel, unreadCount, mentionCount, showMentionPip)
        : baseLabel;
      const tipText = hasUnreadDisplay ? label : (ind?.tooltip || label).trim();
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

      if (!ind && (unreadCount > 0 || mentionCount > 0)) {
        const hasMention = mentionCount > 0;
        const badgeText = hasMention ? `@${formatNavBadgeCount(mentionCount)}` : formatNavBadgeCount(unreadCount);
        const hideBadge = badgeText === '';
        const wantTone = hasMention ? 'warn' : 'accent';
        const wantVariant = hasMention ? 'solid' : 'soft';
        const wantKind = hasMention ? 'mention' : hideBadge ? '' : 'unread';
        if (badge.tone !== wantTone) badge.tone = wantTone;
        if (badge.variant !== wantVariant) badge.variant = wantVariant;
        if (wantKind) {
          if (badge.dataset['kind'] !== wantKind) badge.dataset['kind'] = wantKind;
        } else if (badge.dataset['kind'] !== undefined) {
          delete badge.dataset['kind'];
        }
        if (badge.hidden !== hideBadge) badge.hidden = hideBadge;
        if (badge.textContent !== badgeText) badge.textContent = badgeText;
      } else {
        if (badge.variant !== 'solid') badge.variant = 'solid';
        if (badge.dataset['kind'] !== undefined) delete badge.dataset['kind'];
        const rawCount = ind?.count ?? 0;
        const badgeText = formatNavBadgeCount(rawCount, ind?.cap);
        const hideBadge = badgeText === '';
        const badgeTone = ind?.tone ?? 'accent';
        if (badge.tone !== badgeTone) badge.tone = badgeTone;
        if (badge.hidden !== hideBadge) badge.hidden = hideBadge;
        if (badge.textContent !== badgeText) badge.textContent = badgeText;
      }

      const hideBadge = badge.hidden;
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

      if (showMentionPip && hideBadge) {
        if (pip.hidden) pip.hidden = false;
        if (pip.dataset['glyph'] !== 'diamond') pip.dataset['glyph'] = 'diamond';
        if (pip.dataset['tone'] !== 'warn') pip.dataset['tone'] = 'warn';
      } else if (ind?.glyph && hideBadge) {
        if (pip.hidden) pip.hidden = false;
        if (pip.dataset['glyph'] !== ind.glyph) pip.dataset['glyph'] = ind.glyph;
        if (pip.dataset['tone'] !== ind.tone) pip.dataset['tone'] = ind.tone;
      } else {
        if (!pip.hidden) pip.hidden = true;
        if (pip.dataset['glyph'] !== undefined) delete pip.dataset['glyph'];
        if (pip.dataset['tone'] !== undefined) delete pip.dataset['tone'];
      }
      if (lastDisabled !== isDisabled) {
        lastDisabled = isDisabled;
        syncRoving();
      }
    });

    nav.append(tip);

    return {
      key: slot.key,
      id: slot.id,
      cluster: slot.cluster,
      order: slot.order,
      rootEl: btn,
      getButton: () => btn,
      syncPlacement: (mode, expanded) => {
        syncTooltipState(tip, mode, expanded);
        if (pop) pop.setAttribute('placement', mode === 'rail' ? 'end-start' : 'top');
      },
      dispose() {
        closePop();
        pop?.remove();
        pop = null;
        stopSlot();
        slotAc.abort();
        tip.remove();
        btn.remove();
      },
    };
  };

  const reconcileNav = (): void => {
    const pages = opts.pages?.value ?? [];
    const hooks = opts.pageHooks?.value;
    // Subscribe to widget registrations so declarative `navWidget` upgrades the instant its module loads.
    void opts.navWidgetsVersion?.value;
    const rawSlots = opts.slots?.value ?? [];

    let hasSettings = opts.pages === undefined;
    let nextSettingsOrder = 100;
    let nextSettingsLabel = 'Settings';
    const pageIds = new Set<string>();
    const primarySpecs: NavRenderSpec[] = [];
    const actionSpecs: NavRenderSpec[] = [];

    for (const page of pages) {
      pageIds.add(page.id);
      if (page.id === SETTINGS_PAGE_ID) {
        if (page.nav !== 'none') {
          hasSettings = true;
          nextSettingsOrder = page.navOrder;
          nextSettingsLabel = page.ariaLabel || page.title || 'Settings';
        }
        continue;
      }
      if (page.nav === 'none') continue;
      const hook = hooks?.get(page.id);
      const mountWidget =
        page.navWidget && opts.resolveNavWidget
          ? opts.resolveNavWidget(page.navWidget, page)
          : undefined;
      const widgetTag = mountWidget ? `w:${page.navWidget}` : 'd';
      const hookTag = `${hook?.indicator ? 'i' : ''}${hook?.unread ? 'u' : ''}${hook?.renderPopover ? 'p' : ''}`;
      const spec: NavRenderSpec = {
        key: `page:${page.plugin}:${page.id}:${page.icon}:${page.title}:${page.ariaLabel}:${widgetTag}:${hookTag}`,
        id: page.id,
        plugin: page.plugin,
        cluster: page.nav,
        order: page.navOrder,
        icon: page.icon,
        title: page.title,
        label: page.title,
        ariaLabel: page.ariaLabel,
        ...(page.navWidget !== undefined ? { navWidget: page.navWidget } : {}),
        action: { kind: 'view', viewId: page.id },
        ...(hook?.indicator !== undefined ? { indicator: hook.indicator } : {}),
        getUnread: () => {
          const fromHook = hook?.unread?.value;
          const fromEvent = opts.pageUnread?.value.get(page.id);
          if (!fromHook && !fromEvent) return null;
          if (fromHook && (!fromEvent || fromHook.count > 0 || (fromHook.mentions ?? 0) > 0)) {
            return {
              count: fromHook.count,
              ...(fromHook.mentions !== undefined ? { mentions: fromHook.mentions } : {}),
              ...(fromEvent?.mentionPip ? { mentionPip: true } : {}),
            };
          }
          return fromEvent ?? null;
        },
        ...(hook?.renderPopover !== undefined ? { renderPopover: hook.renderPopover } : {}),
        ...(mountWidget !== undefined ? { mountWidget } : {}),
      };
      if (page.nav === 'primary') primarySpecs.push(spec);
      else actionSpecs.push(spec);
    }

    for (const slot of selectNavSlots(rawSlots, pageIds)) {
      const slotTag = `${slot.mountWidget ? 'w' : 'd'}:${slot.indicator ? 'i' : ''}:${slot.renderPopover ? 'p' : ''}`;
      primarySpecs.push({
        key: `slot:${slot.plugin}:${slot.id}:${slot.icon}:${slot.label ?? ''}:${slot.ariaLabel}:${slotTag}`,
        id: slot.id,
        plugin: slot.plugin,
        cluster: 'primary',
        order: slot.order,
        icon: slot.icon,
        title: slot.label?.trim() || slot.ariaLabel,
        ...(slot.label !== undefined ? { label: slot.label } : {}),
        ariaLabel: slot.ariaLabel,
        action: slot.action,
        ...(slot.disabled !== undefined ? { disabled: slot.disabled } : {}),
        ...(slot.indicator !== undefined ? { indicator: slot.indicator } : {}),
        ...(slot.renderPopover !== undefined ? { renderPopover: slot.renderPopover } : {}),
        ...(slot.mountWidget !== undefined ? { mountWidget: slot.mountWidget } : {}),
      });
    }

    const byOrder = (a: NavRenderSpec, b: NavRenderSpec): number =>
      a.order - b.order || a.id.localeCompare(b.id);
    primarySpecs.sort(byOrder);
    actionSpecs.sort(byOrder);

    untrack(() => {
      settingsVisible = hasSettings;
      settingsNavOrder = nextSettingsOrder;
      settingsBaseLabel = nextSettingsLabel;

      const wantedKeys = new Set<string>();
      for (const s of primarySpecs) wantedKeys.add(s.key);
      for (const s of actionSpecs) wantedKeys.add(s.key);

      for (const [k, existing] of entryByKey) {
        if (!wantedKeys.has(k)) {
          existing.dispose();
          entryByKey.delete(k);
        }
      }

      const materialize = (spec: NavRenderSpec): MountedNavSlotEntry => {
        const hit = entryByKey.get(spec.key);
        if (hit) return hit;
        const created = buildNavSlot(spec);
        entryByKey.set(spec.key, created);
        return created;
      };

      mountedPrimary = primarySpecs.map(materialize);
      const beforeSpecs = actionSpecs.filter(
        (s) => s.order < settingsNavOrder || (s.order === settingsNavOrder && s.id.localeCompare(SETTINGS_PAGE_ID) < 0),
      );
      const afterSpecs = actionSpecs.filter((s) => !beforeSpecs.includes(s));
      mountedActionsBefore = beforeSpecs.map(materialize);
      mountedActionsAfter = afterSpecs.map(materialize);

      // Reconcile DOM button order strictly: back -> primary -> actions(before) -> settings? -> actions(after) -> tooltips.
      const orderedEls: HTMLElement[] = [
        back.button,
        ...mountedPrimary.map((e) => e.rootEl),
        ...mountedActionsBefore.map((e) => e.rootEl),
        ...(settingsVisible ? [settings.button] : []),
        ...mountedActionsAfter.map((e) => e.rootEl),
      ];
      if (!settingsVisible && settings.button.parentNode === nav) {
        settings.button.remove();
        settings.tooltip.remove();
      } else if (settingsVisible && !settings.tooltip.isConnected) {
        nav.append(settings.tooltip);
      }
      let firstTrailing: ChildNode | null = null;
      for (let c = nav.firstChild; c; c = c.nextSibling) {
        const tag = (c as Element).tagName;
        if (tag === 'IMP-TOOLTIP' || tag === 'IMP-POPOVER') {
          firstTrailing = c;
          break;
        }
      }
      let cursor: ChildNode | null = nav.firstChild;
      for (const el of orderedEls) {
        if (el === cursor) {
          cursor = cursor.nextSibling;
          continue;
        }
        nav.insertBefore(el, cursor ?? firstTrailing);
      }
      syncRoving();
    });
  };

  const stopSlots =
    opts.pages || opts.slots
      ? effect(reconcileNav)
      : null;

  doc.defaultView?.addEventListener('resize', () => syncLayoutAndKb(opts.keyboardOpen.peek()), {
    passive: true,
    signal: opts.signal,
  });

  const stopSync = effect(() => {
    const v = opts.view.value;
    const canBack = opts.canGoBack.value;
    const restartCount = opts.pendingRestartCount.value;
    const kbOpen = opts.keyboardOpen.value;
    const desktopCollapsed = opts.railCollapsed?.value ?? false;
    const compactExpanded = opts.compactRailExpanded?.value ?? false;

    // Back stays mounted in the exact same slot when disabled -> 0.0px shift.
    back.button.disabled = !canBack;
    back.button.setAttribute('aria-disabled', canBack ? 'false' : 'true');
    back.button.dataset['active'] = 'false';

    const onSettings = v === SETTINGS_PAGE_ID;
    settings.button.dataset['active'] = onSettings ? 'true' : 'false';
    if (onSettings) settings.button.setAttribute('aria-current', 'page');
    else settings.button.removeAttribute('aria-current');
    const settingsLabel = restartCount > 0 ? `${settingsBaseLabel} \u00b7 restart pending` : settingsBaseLabel;
    settings.button.setAttribute('aria-label', settingsLabel);
    settings.tooltip.setAttribute('text', settingsLabel);
    settings.pip.hidden = restartCount <= 0;
    settings.pip.dataset['tone'] = 'warn';

    syncLayoutAndKb(kbOpen, desktopCollapsed, compactExpanded);
  });

  opts.signal.addEventListener('abort', () => {
    stopSync();
    stopSlots?.();
    clearMountedSlots();
    railFooter?.remove();
  }, { once: true });

  return {
    element: bar,
    navElement: nav,
    omniboxHost,
    buttons: Object.freeze({
      back: back.button,
      settings: settings.button,
    }),
    railToggle,
  };
}
