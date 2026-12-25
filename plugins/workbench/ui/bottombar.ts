// workbench.bottombar — Unified navigation (collapsible vertical start rail >=600px, expanded by default >=1024px, icon-only mobile grid <600px) + standalone Omnibox bar.
import type { Dispatcher } from '@imp/core/dispatch';
import { announce, hasOpenOverlay } from '@imp/core/focus';
import { attachDrag, attachLongPress } from '@imp/core/gesture';
import { type SpringController, hapticTick, isHydrating, isReducedMotion, spring } from '@imp/core/motion';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import type { ImpMenu, MenuItem } from '@imp/components/menu';
import { slidePane } from '@imp/components/pane';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import type { ImpRow } from '@imp/components/row';
import { PANE_ENTER_MS, attachKeyboardScrollAnchor, cancelPaneSlide, isRtl } from '@imp/components/scroll_helpers';
import type { ImpSheet } from '@imp/components/sheet';
import '@imp/components/tooltip';
import type { ImpTooltip } from '@imp/components/tooltip';
import {
  SETTINGS_PAGE_ID,
  type WorkbenchNavLayout,
  type WorkbenchPageDescriptor,
  type WorkbenchPageRuntimeHook,
  isInNavOsEdge,
  resolveMobileNavCapacity,
  resolveWorkbenchNav,
  splitMobileNavItems,
} from './pages';
import {
  type ChromeIndicatorTone,
  type ChromeSlotContribution,
  attachBarRoving,
  attachExclusivePopovers,
  attachSlotAuxPopover,
  dismissTooltipNow,
  formatNavBadgeCount,
  setTooltipSuppressed,
} from './topbar';

export { formatNavBadgeCount };

/** Viewport width threshold where navigation promotes from phone bottom row to a vertical start rail. */
export const RAIL_BREAKPOINT_PX = 600;

/** Viewport width threshold where the vertical start rail defaults to expanded (icon + label). */
export const RAIL_EXPAND_BREAKPOINT_PX = 1024;

/** DOM ID of the vertical navigation rail's collapse/expand toggle button. */
export const RAIL_TOGGLE_BUTTON_ID = 'imp-wb-rail-toggle';

/** DOM ID of the trailing Customize navigation / mobile More overflow button. */
export const NAV_CUSTOMIZE_BUTTON_ID = 'imp-wb-nav-customize';

const RAIL_NAV_ID = 'imp-wb-nav';
const TIP_SUPPRESSED_ATTR = 'data-wb-tip-suppressed';
const MOBILE_OVERFLOW_MAX_PX = 768;
const MOBILE_BAR_INLINE_PAD_PX = 16;
const NAV_LONG_PRESS_MS = 420;
const TOUCH_CTX_SUPPRESS_MS = 800;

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

/** Active keyboard shortcut hint for a pinned navigation page (rendered in tooltips/a11y only). */
export interface WorkbenchPageChordHint {
  readonly chord: string;
  readonly label: string;
  readonly aria: string;
}

export interface WorkbenchBottombarNavLayoutOptions {
  readonly layout: ReadonlySignal<WorkbenchNavLayout | null>;
  readonly onSetPinned: (pageId: string, pinned: boolean) => boolean;
  readonly onStep: (pageId: string, delta: -1 | 1) => boolean;
  readonly onReorder: (order: readonly string[]) => boolean;
  readonly onReset: () => boolean;
}

export interface WorkbenchBottombarOptions {
  readonly view: ReadonlySignal<string>;
  readonly pendingRestartCount: ReadonlySignal<number>;
  readonly keyboardOpen: ReadonlySignal<boolean>;
  /** Enabled declarative `[[ui.pages]]` descriptors driving primary and action nav buttons. */
  readonly pages?: ReadonlySignal<readonly WorkbenchPageDescriptor[]>;
  /** Live runtime hooks keyed by owned `page.id` (indicators, unread badges, popovers). */
  readonly pageHooks?: ReadonlySignal<ReadonlyMap<string, WorkbenchPageRuntimeHook>>;
  /** Generic event-driven unread counts keyed by `page.id` (`imp-workbench-view-unread`). */
  readonly pageUnread?: ReadonlySignal<ReadonlyMap<string, WorkbenchPageUnreadState>>;
  /** Live view-slot shortcut hints keyed by pinned `page.id` (tooltips & `aria-keyshortcuts` only). */
  readonly pageChords?: ReadonlySignal<ReadonlyMap<string, WorkbenchPageChordHint>>;
  /** Optional resolver returning a live widget mount for a page's `navWidget` (reactive via `navWidgetsVersion`). */
  readonly resolveNavWidget?: (
    widgetKind: string,
    page: WorkbenchPageDescriptor,
  ) => ((host: HTMLElement, signal: AbortSignal) => void | (() => void)) | undefined;
  readonly navWidgetsVersion?: ReadonlySignal<number>;
  readonly slots?: ReadonlySignal<readonly ChromeSlotContribution[]>;
  /** Optional shared nav layout model enabling drag/keyboard reorder, pin/unpin, picker, and reset. */
  readonly navLayout?: WorkbenchBottombarNavLayoutOptions;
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
  /** Optional L1 storage cache seeding last-known rail badge pills on frame 0 until live data settles. */
  readonly badgeCache?: {
    readonly storage: Storage | null;
    readonly key: string;
    readonly settled?: ReadonlySignal<boolean>;
  };
}

export interface MountedWorkbenchBottombar {
  readonly element: HTMLElement;
  readonly navElement: HTMLElement;
  readonly omniboxHost: HTMLElement;
  readonly buttons: Readonly<Record<'settings', HTMLButtonElement>>;
  readonly railToggle: HTMLButtonElement | null;
  readonly customizeButton: HTMLButtonElement | null;
  openCustomize(anchor?: HTMLElement | null): Promise<boolean>;
  closeOverlays(): void;
  /** Clears in-memory and L1-cached seeded nav badges; `disable` blocks future writes to this scope key. */
  clearSeededBadges(opts?: { readonly disable?: boolean }): void;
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
  readonly isPage: boolean;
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

interface CustomizeButtonHandle extends BottomButtonHandle {
  readonly icon: ImpIcon;
  readonly badge: ImpBadge;
  readonly labelEl: HTMLSpanElement;
}

interface NavAttentionSummary {
  readonly count: number;
  readonly mentions: number;
  readonly fromIndicator: boolean;
  readonly tone: BadgeTone;
  readonly pipGlyph: string;
}

const TONE_RANK: Readonly<Record<string, number>> = {
  neutral: 0,
  ok: 1,
  info: 2,
  accent: 3,
  warn: 4,
  danger: 5,
};

function pickHigherTone(a: BadgeTone, b: BadgeTone): BadgeTone {
  return (TONE_RANK[b] ?? 0) > (TONE_RANK[a] ?? 0) ? b : a;
}

function toBadgeTone(t: ChromeIndicatorTone | undefined): BadgeTone {
  return t ?? 'accent';
}

function makeCornerBadge(
  doc: Document,
  corner: 'top-end' | 'bottom-end',
  part: string,
  tone: 'accent' | 'danger',
): ImpBadge {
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
}

function makeCustomizeSlot(doc: Document): CustomizeButtonHandle {
  const button = doc.createElement('button');
  button.type = 'button';
  button.id = NAV_CUSTOMIZE_BUTTON_ID;
  button.className = 'imp-wb-icon-btn imp-wb-nav-customize';
  button.dataset['part'] = 'nav-customize';
  button.dataset['icon'] = 'sliders';
  button.dataset['overflow'] = 'false';
  button.dataset['overflowCount'] = '0';
  button.dataset['active'] = 'false';
  button.setAttribute('aria-label', 'Customize navigation');
  button.setAttribute('aria-haspopup', 'dialog');
  button.setAttribute('aria-expanded', 'false');

  const wrap = doc.createElement('span');
  wrap.className = 'imp-wb-icon-wrap';
  const icon = doc.createElement('imp-icon') as ImpIcon;
  icon.name = 'sliders';
  icon.size = 'md';
  icon.setAttribute('aria-hidden', 'true');
  const badge = makeCornerBadge(doc, 'top-end', 'count', 'accent');
  wrap.append(icon, badge);

  const pip = doc.createElement('span');
  pip.className = 'imp-wb-slot-pip';
  pip.dataset['part'] = 'indicator';
  pip.setAttribute('aria-hidden', 'true');
  pip.hidden = true;

  const labelEl = makeNavLabel(doc, 'Customize');
  button.append(wrap, pip, labelEl);

  const tooltip = doc.createElement('imp-tooltip') as ImpTooltip;
  tooltip.setAttribute('anchor', button.id);
  tooltip.setAttribute('placement', 'top');
  tooltip.setAttribute('text', 'Customize navigation');

  return { button, tooltip, pip, icon, badge, labelEl };
}

function readSpecAttention(
  spec: NavRenderSpec,
  activeView: string,
  restartCount: number,
): NavAttentionSummary {
  if (spec.id === SETTINGS_PAGE_ID) {
    return restartCount > 0
      ? { count: 0, mentions: 0, fromIndicator: true, tone: 'warn', pipGlyph: 'dot' }
      : { count: 0, mentions: 0, fromIndicator: false, tone: 'neutral', pipGlyph: '' };
  }
  const ind = spec.indicator?.value ?? null;
  if (ind) {
    const c1 = Number.isFinite(ind.count) && (ind.count ?? 0) >= 1 ? Math.floor(ind.count!) : 0;
    const c2 = ind.secondary && Number.isFinite(ind.secondary.count) && ind.secondary.count >= 1
      ? Math.floor(ind.secondary.count)
      : 0;
    const tone = c2 > 0
      ? pickHigherTone(toBadgeTone(ind.tone), toBadgeTone(ind.secondary?.tone ?? 'danger'))
      : toBadgeTone(ind.tone);
    return {
      count: c1 + c2,
      mentions: 0,
      fromIndicator: true,
      tone,
      pipGlyph: c1 + c2 === 0 && ind.glyph ? ind.glyph : '',
    };
  }
  const unread = spec.getUnread?.() ?? null;
  const rawU = unread?.count ?? 0;
  const count = Number.isFinite(rawU) && rawU >= 1 ? Math.floor(rawU) : 0;
  const rawM = unread?.mentions ?? 0;
  const mentions = Number.isFinite(rawM) && rawM >= 1
    ? Math.min(count > 0 ? count : Math.floor(rawM), Math.floor(rawM))
    : 0;
  const isActive = spec.action.kind === 'view' && activeView === spec.action.viewId;
  const pipGlyph = !isActive && Boolean(unread?.mentionPip) && count === 0 && mentions === 0 ? 'diamond' : '';
  return {
    count,
    mentions,
    fromIndicator: false,
    tone: mentions > 0 || pipGlyph ? 'warn' : (count > 0 ? 'accent' : 'neutral'),
    pipGlyph,
  };
}

function makeMiniIconBtn(
  doc: Document,
  iconName: string,
  action: string,
  ariaLabel: string,
  title = ariaLabel,
): HTMLButtonElement {
  const btn = doc.createElement('button');
  btn.type = 'button';
  btn.className = 'imp-wb-icon-btn';
  btn.dataset['action'] = action;
  btn.setAttribute('aria-label', ariaLabel);
  btn.title = title;
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.name = iconName;
  ic.size = 'sm';
  ic.setAttribute('aria-hidden', 'true');
  btn.append(ic);
  return btn;
}

function makePanelBtn(
  doc: Document,
  label: string,
  action: string,
  variant: 'primary' | 'secondary' | 'ghost' = 'secondary',
): HTMLButtonElement {
  const btn = doc.createElement('button');
  btn.type = 'button';
  btn.className = 'imp-wb-nav-btn';
  btn.dataset['action'] = action;
  if (variant !== 'secondary') btn.dataset['variant'] = variant;
  btn.textContent = label;
  return btn;
}

function makeNavLabel(doc: Document, text: string): HTMLSpanElement {
  const el = doc.createElement('span');
  el.className = 'imp-wb-nav-label';
  el.dataset['part'] = 'nav-label';
  el.setAttribute('aria-hidden', 'true');
  el.textContent = text;
  return el;
}

function syncTooltipState(tip: Element, mode: 'rail' | 'bottom', expanded: boolean): void {
  const placement = mode === 'rail' ? 'end' : 'top';
  if (tip.getAttribute('placement') !== placement) tip.setAttribute('placement', placement);
  setTooltipSuppressed(tip, mode === 'rail' && expanded);
}

function syncOptAttr(el: Element, name: string, value: string): void {
  if (value) {
    if (el.getAttribute(name) !== value) el.setAttribute(name, value);
  } else if (el.getAttribute(name) !== null) {
    el.removeAttribute(name);
  }
}

function syncNavChordHint(
  btn: Element | null,
  tip: Element | null,
  hint: WorkbenchPageChordHint | undefined,
  baseLabel: string,
  expandedRail: boolean,
): void {
  if (tip) syncOptAttr(tip, 'chord', hint?.chord ?? '');
  if (!btn) return;
  syncOptAttr(btn, 'aria-keyshortcuts', hint?.aria ?? '');
  // Show a native title only while the expanded rail suppresses <imp-tooltip> to avoid duplicate tooltips.
  syncOptAttr(btn, 'title', expandedRail && hint?.label ? `${baseLabel} (${hint.label})` : '');
}

function makeIconSlot(
  doc: Document,
  id: 'settings',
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
): void {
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

interface SeededNavBadge {
  readonly text: string;
  readonly tone: ImpBadge['tone'];
  readonly variant: 'solid' | 'soft';
  readonly kind?: 'unread' | 'mention';
}

const SEEDED_BADGE_TEXT_RE = /^@?[0-9]{1,3}\+?$/;
const SEEDED_BADGE_TONES = new Set<string>(['neutral', 'accent', 'ok', 'warn', 'danger', 'info']);
const MAX_SEEDED_BADGES = 32;

function readSeededBadges(storage: Storage | null | undefined, key: string | undefined): Map<string, SeededNavBadge> {
  const out = new Map<string, SeededNavBadge>();
  if (!storage || !key) return out;
  try {
    const raw = storage.getItem(key);
    if (!raw || raw.length > 4096) return out;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return out;
    for (const [id, val] of Object.entries(parsed as Record<string, unknown>)) {
      if (out.size >= MAX_SEEDED_BADGES) break;
      if (!id || id.length > 64 || !val || typeof val !== 'object' || Array.isArray(val)) continue;
      const rec = val as Record<string, unknown>;
      const text = typeof rec['text'] === 'string' && SEEDED_BADGE_TEXT_RE.test(rec['text']) ? rec['text'] : '';
      if (!text) continue;
      const tone = (typeof rec['tone'] === 'string' && SEEDED_BADGE_TONES.has(rec['tone'])
        ? rec['tone']
        : 'accent') as ImpBadge['tone'];
      const variant = rec['variant'] === 'soft' ? 'soft' : 'solid';
      const kind = rec['kind'] === 'unread' || rec['kind'] === 'mention' ? rec['kind'] : undefined;
      out.set(id, { text, tone, variant, ...(kind ? { kind } : {}) });
    }
  } catch { /* ignore unavailable/corrupt L1 storage */ }
  return out;
}

export function mountWorkbenchBottombar(
  root: HTMLElement,
  opts: WorkbenchBottombarOptions,
): MountedWorkbenchBottombar {
  defineBadge();
  defineIcon();

  const badgeStorage = opts.badgeCache?.storage ?? null;
  const badgeCacheKey = opts.badgeCache?.key ?? '';
  const seededBadges = readSeededBadges(badgeStorage, badgeCacheKey);
  const seededBadgesRev = signal(0);
  let badgeCacheDisabled = false;
  const clearSeededBadges = (clearOpts?: { readonly disable?: boolean }): void => {
    if (clearOpts?.disable) badgeCacheDisabled = true;
    const had = seededBadges.size > 0;
    seededBadges.clear();
    if (badgeStorage && badgeCacheKey) {
      try { badgeStorage.removeItem(badgeCacheKey); } catch { /* ignore */ }
    }
    if (had) seededBadgesRev.value = seededBadgesRev.peek() + 1;
  };
  const persistSeededBadge = (slotId: string, next: SeededNavBadge | null): void => {
    if (badgeCacheDisabled || !badgeStorage || !badgeCacheKey || opts.signal.aborted) return;
    const prev = seededBadges.get(slotId) ?? null;
    if (
      prev === next
      || (prev && next && prev.text === next.text && prev.tone === next.tone && prev.variant === next.variant && prev.kind === next.kind)
    ) {
      return;
    }
    if (next) {
      if (seededBadges.size >= MAX_SEEDED_BADGES && !seededBadges.has(slotId)) return;
      seededBadges.set(slotId, next);
    } else {
      seededBadges.delete(slotId);
    }
    try {
      if (seededBadges.size === 0) badgeStorage.removeItem(badgeCacheKey);
      else badgeStorage.setItem(badgeCacheKey, JSON.stringify(Object.fromEntries(seededBadges)));
    } catch { /* ignore quota/private-mode errors */ }
  };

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

  const navLayout = opts.navLayout;
  const settings = makeIconSlot(doc, SETTINGS_PAGE_ID, 'settings', 'Settings');
  settings.button.dataset['navPage'] = 'true';
  const customize = makeCustomizeSlot(doc);
  let customizeMounted = false;

  const handles: readonly BottomButtonHandle[] = [settings, customize];
  nav.append(settings.button, settings.tooltip);
  attachKeyboardScrollAnchor(nav, { signal: opts.signal, enabled: () => nav.dataset['orientation'] === 'vertical' });

  let railHeader: HTMLDivElement | null = null;
  let railToggle: HTMLButtonElement | null = null;
  let railToggleTip: ImpTooltip | null = null;
  if (opts.railRoot) {
    railHeader = doc.createElement('div');
    railHeader.className = 'imp-wb-rail-header';
    railHeader.dataset['part'] = 'rail-header';
    // Scope resolveSafeWorkRect() so the toggle tooltip anchors beside the hamburger, not clamped into main.
    railHeader.setAttribute('data-safe-work-rect', '');

    railToggle = doc.createElement('button');
    railToggle.type = 'button';
    railToggle.id = RAIL_TOGGLE_BUTTON_ID;
    railToggle.className = 'imp-wb-icon-btn imp-wb-rail-toggle';
    railToggle.dataset['part'] = 'rail-toggle';
    railToggle.setAttribute('aria-controls', RAIL_NAV_ID);
    railToggle.setAttribute('aria-expanded', 'true');
    railToggle.setAttribute('aria-label', 'Collapse navigation');

    const railToggleIcon = doc.createElement('imp-icon') as ImpIcon;
    railToggleIcon.name = 'menu';
    railToggleIcon.size = 'md';
    railToggleIcon.setAttribute('aria-hidden', 'true');

    railToggle.append(railToggleIcon);

    railToggleTip = doc.createElement('imp-tooltip') as ImpTooltip;
    railToggleTip.setAttribute('anchor', RAIL_TOGGLE_BUTTON_ID);
    railToggleTip.setAttribute('placement', 'end');
    railToggleTip.setAttribute('text', 'Collapse navigation');

    const toggleBtn = railToggle;
    const toggleTip = railToggleTip;
    toggleBtn.addEventListener('click', (ev) => {
      ev.preventDefault();
      if (toggleBtn.disabled || toggleBtn.hidden) return;
      dismissTooltipNow(toggleTip);
      const source = ev.detail === 0 ? 'keyboard' : 'pointer';
      void opts.dispatcher.dispatch('workbench.nav.toggle_rail', undefined, { source, target: toggleBtn });
    }, { signal: opts.signal });

    railHeader.append(railToggle, railToggleTip);
    opts.railRoot.append(railHeader);
  }

  const omniboxHost = doc.createElement('div');
  omniboxHost.dataset['part'] = 'omnibox-host';

  bar.append(omniboxHost);
  root.replaceChildren(bar);

  interface MountedNavSlotEntry {
    readonly key: string;
    readonly id: string;
    readonly isPage: boolean;
    readonly cluster: 'primary' | 'actions';
    readonly order: number;
    readonly rootEl: HTMLElement;
    readonly getButton: () => HTMLButtonElement | null;
    readonly syncPlacement: (mode: 'rail' | 'bottom', expanded: boolean) => void;
    readonly dispose: () => void;
  }

  interface VisibleNavItem {
    readonly id: string;
    readonly isPage: boolean;
    readonly rootEl: HTMLElement;
    readonly getButton: () => HTMLButtonElement | null;
  }

  const settingsVisibleItem: VisibleNavItem = {
    id: SETTINGS_PAGE_ID,
    isPage: true,
    rootEl: settings.button,
    getButton: () => settings.button,
  };

  let mountedSlots: MountedNavSlotEntry[] = [];
  let visibleItems: VisibleNavItem[] = [settingsVisibleItem];
  let settingsVisible = true;
  let settingsBaseLabel = 'Settings';
  const overflowSpecs = signal<readonly NavRenderSpec[]>(Object.freeze([]));

  const allMountedSlots = (): readonly MountedNavSlotEntry[] => mountedSlots;

  const getOrderedButtons = (): readonly HTMLButtonElement[] =>
    visibleItems.map((m) => m.getButton()).filter((b): b is HTMLButtonElement => b !== null);
  const rawSyncRoving = attachBarRoving(nav, getOrderedButtons, opts.signal);
  let reconcilingNav = false;
  let navUserFocused = false;
  nav.addEventListener('focusin', (ev) => {
    const btn = ev.target instanceof HTMLButtonElement ? ev.target : null;
    if (btn && getOrderedButtons().includes(btn) && !btn.disabled) navUserFocused = true;
  }, { signal: opts.signal });
  const syncRoving = (preferred?: HTMLButtonElement): void => {
    if (!reconcilingNav) rawSyncRoving(preferred);
  };
  attachExclusivePopovers(nav, opts.signal);

  const applyFloatingPlacement = (
    container: HTMLElement,
    mode: 'rail' | 'bottom',
    expanded: boolean,
    primaryBtn: HTMLButtonElement | null,
    chord: string | null = null,
  ): void => {
    const tipPlacement = mode === 'rail' ? 'end' : 'top';
    const popPlacement: ImpPopover['placement'] = mode === 'rail' ? 'end-start' : 'top';
    const suppress = mode === 'rail' && expanded;
    for (const tip of container.querySelectorAll('imp-tooltip')) {
      if (tip.closest('imp-popover')) continue;
      if (tip.getAttribute('placement') !== tipPlacement) {
        tip.setAttribute('placement', tipPlacement);
      }
      if (chord !== null) syncOptAttr(tip, 'chord', chord);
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
    for (const pop of container.querySelectorAll<ImpPopover>('imp-popover')) {
      if (pop.getAttribute('placement') !== popPlacement) {
        pop.setAttribute('placement', popPlacement);
      }
    }
  };

  settings.button.addEventListener('click', (ev) => {
    ev.preventDefault();
    opts.navigateView(SETTINGS_PAGE_ID);
  }, { signal: opts.signal });

  const readViewportWidth = (): number => doc.defaultView?.innerWidth ?? 1280;
  const isPhoneViewport = (): boolean => readViewportWidth() < RAIL_BREAKPOINT_PX;
  const isNavRtl = (): boolean => {
    const dir = nav.closest?.('[dir]')?.getAttribute('dir')?.toLowerCase();
    if (dir === 'rtl') return true;
    if (dir === 'ltr') return false;
    return doc.documentElement?.dir?.toLowerCase() === 'rtl' || isRtl(nav);
  };
  const computeMobileCap = (mode: 'rail' | 'bottom', vw: number, measuredW = 0): number => {
    if (mode !== 'bottom' || !Number.isFinite(vw) || vw > MOBILE_OVERFLOW_MAX_PX) return 0;
    const est = Math.max(0, vw - MOBILE_BAR_INLINE_PAD_PX);
    const avail = measuredW > 0 ? Math.min(est, measuredW) : est;
    return resolveMobileNavCapacity(avail);
  };
  const initVw = readViewportWidth();
  const mobileCap = signal<number>(
    computeMobileCap(Boolean(opts.railRoot) && initVw >= RAIL_BREAKPOINT_PX ? 'rail' : 'bottom', initVw),
  );
  let editBarEl: HTMLDivElement | null = null;
  let exitEditModeRef: (() => void) | null = null;
  let cancelDragRef: (() => void) | null = null;
  let closeOverlaysRef: (() => void) | null = null;
  const placeEditBar = (mode: 'rail' | 'bottom'): void => {
    if (!editBarEl) return;
    if (mode === 'rail' && opts.railRoot) {
      if (editBarEl.parentNode !== opts.railRoot) opts.railRoot.append(editBarEl);
    } else if (editBarEl.parentNode !== bar || editBarEl.nextSibling !== nav) {
      bar.insertBefore(editBarEl, nav);
    }
  };

  let currentMode: 'rail' | 'bottom' | null = null;
  let currentExpanded: boolean | null = null;
  let currentVw = 0;
  let currentCollapseIcons = false;
  let railLabelSpring: SpringController | null = null;
  let railVeilWrap: HTMLDivElement | null = null;
  let railVeil: HTMLDivElement | null = null;
  const clearRailSlide = (): void => {
    railLabelSpring?.stop();
    railLabelSpring = null;
    if (railVeil) { cancelPaneSlide(railVeil); railVeil = null; }
    if (railVeilWrap) { railVeilWrap.remove(); railVeilWrap = null; }
  };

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
    const canSlideRail = useRail && !modeChanged && currentExpanded !== null && expandedChanged && currentVw === vw
      && Boolean(opts.railRoot?.isConnected && opts.railRoot.style && typeof opts.railRoot.animate === 'function')
      && !isHydrating() && !isReducedMotion(opts.railRoot);
    const prevRailW = canSlideRail && !nextExpanded ? (opts.railRoot?.offsetWidth ?? 0) : 0;
    const toggleHadFocus = !useRail && Boolean(railToggle && doc.activeElement === railToggle);
    currentMode = nextMode;
    currentExpanded = nextExpanded;
    currentVw = vw;
    const expandedAttr = nextExpanded ? 'true' : 'false';
    const kbAttr = kbOpen ? 'true' : 'false';

    if (useRail && opts.railRoot) {
      if (opts.railRoot.hidden) opts.railRoot.hidden = false;
      if (opts.railRoot.dataset['navMode'] !== 'rail') opts.railRoot.dataset['navMode'] = 'rail';
      if (opts.railRoot.dataset['expanded'] !== expandedAttr) opts.railRoot.dataset['expanded'] = expandedAttr;
      if (opts.railRoot.dataset['kbOpen'] !== kbAttr) opts.railRoot.dataset['kbOpen'] = kbAttr;
      if (nav.dataset['orientation'] !== 'vertical') nav.dataset['orientation'] = 'vertical';
      if (nav.dataset['expanded'] !== expandedAttr) nav.dataset['expanded'] = expandedAttr;
      moveChildPreservingFocus(opts.railRoot, nav, doc);
      if (railHeader && railToggle && railToggleTip) {
        if (railHeader.hidden) railHeader.hidden = false;
        if (railToggle.hidden) railToggle.hidden = false;
        if (railToggle.inert) railToggle.inert = false;
        const toggleLabel = nextExpanded ? 'Collapse navigation' : 'Expand navigation';
        if (railToggle.getAttribute('aria-expanded') !== expandedAttr) {
          railToggle.setAttribute('aria-expanded', expandedAttr);
        }
        if (railToggle.getAttribute('aria-label') !== toggleLabel) {
          railToggle.setAttribute('aria-label', toggleLabel);
        }
        if (modeChanged || expandedChanged) {
          dismissTooltipNow(railToggleTip);
          syncTooltipState(railToggleTip, 'rail', false);
        }
        if (railToggleTip.getAttribute('text') !== toggleLabel) {
          railToggleTip.setAttribute('text', toggleLabel);
        }
      }
    } else {
      if (opts.railRoot) {
        if (!opts.railRoot.hidden) opts.railRoot.hidden = true;
        if (opts.railRoot.dataset['navMode'] !== 'bottom') opts.railRoot.dataset['navMode'] = 'bottom';
        if (opts.railRoot.dataset['expanded'] !== 'false') opts.railRoot.dataset['expanded'] = 'false';
        if (opts.railRoot.dataset['kbOpen'] !== kbAttr) opts.railRoot.dataset['kbOpen'] = kbAttr;
      }
      if (railHeader && railToggle && railToggleTip) {
        if (!railHeader.hidden) railHeader.hidden = true;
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
      clearRailSlide();
      for (const h of handles) syncTooltipState(h.tooltip, nextMode, nextExpanded);
      syncNavChordHint(
        settings.button,
        settings.tooltip,
        opts.pageChords?.peek().get(SETTINGS_PAGE_ID),
        settings.button.getAttribute('aria-label') || settingsBaseLabel,
        nextMode === 'rail' && nextExpanded,
      );
      for (const entry of allMountedSlots()) entry.syncPlacement(nextMode, nextExpanded);
      if (canSlideRail && opts.railRoot) {
        if (nextExpanded) {
          const labels = typeof opts.railRoot.querySelectorAll === 'function'
            ? [...opts.railRoot.querySelectorAll<HTMLElement>('.imp-wb-nav-label')]
            : [];
          if (labels.length > 0) {
            const sgn = isRtl(opts.railRoot) ? 1 : -1;
            const sp = (railLabelSpring = spring(1, {
              preset: 'snappy',
              root: opts.railRoot,
              signal: opts.signal,
              effects: labels.map((element) => ({
                element,
                transform: (v) => `translate3d(${Math.round(sgn * 12 * v * 100) / 100}px, 0, 0)`,
                opacity: (v) => 1 - v,
              })),
            }));
            void sp.retarget(0, { durationMs: PANE_ENTER_MS }).then(() => {
              if (railLabelSpring === sp) railLabelSpring = null;
            });
          }
        } else {
          const deltaW = prevRailW - opts.railRoot.offsetWidth;
          if (deltaW > 0) {
            const wrap = doc.createElement('div');
            const veil = doc.createElement('div');
            wrap.dataset['part'] = 'rail-slide-veil';
            wrap.setAttribute('aria-hidden', 'true');
            wrap.inert = true;
            const ws = wrap.style;
            ws.position = 'absolute';
            ws.insetBlock = '0';
            ws.insetInlineStart = '100%';
            ws.inlineSize = `${deltaW}px`;
            ws.overflow = 'clip';
            ws.pointerEvents = 'none';
            const vs = veil.style;
            vs.inlineSize = '100%';
            vs.blockSize = '100%';
            vs.boxSizing = 'border-box';
            vs.background = 'var(--imp-surface-1)';
            vs.borderInlineEnd = 'var(--imp-border-width) solid var(--imp-border-subtle)';
            vs.pointerEvents = 'none';
            wrap.appendChild(veil);
            opts.railRoot.appendChild(wrap);
            railVeilWrap = wrap;
            railVeil = veil;
            slidePane(veil, false, {
              side: 'start',
              sizePx: deltaW,
              signal: opts.signal,
              onSettled: () => {
                if (railVeilWrap === wrap) { railVeilWrap = null; railVeil = null; }
                wrap.remove();
              },
            });
          }
        }
      }
    }

    if (bar.dataset['navMode'] !== nextMode) bar.dataset['navMode'] = nextMode;
    if (bar.dataset['kbOpen'] !== kbAttr) bar.dataset['kbOpen'] = kbAttr;
    const collapseIcons = kbOpen && nextMode === 'bottom' && vw < RAIL_BREAKPOINT_PX;
    const collapseChanged = collapseIcons !== currentCollapseIcons;
    currentCollapseIcons = collapseIcons;
    const kbHiddenAttr = collapseIcons ? 'true' : 'false';
    if (nav.dataset['kbHidden'] !== kbHiddenAttr) nav.dataset['kbHidden'] = kbHiddenAttr;
    if (collapseIcons && editBarEl) exitEditModeRef?.();
    if (modeChanged) {
      cancelDragRef?.();
      closeOverlaysRef?.();
      placeEditBar(nextMode);
    }
    const measuredW = nextMode === 'bottom' && !collapseIcons && nav.parentNode === bar && typeof nav.clientWidth === 'number'
      ? nav.clientWidth
      : 0;
    const nextCap = computeMobileCap(nextMode, vw, measuredW);
    if (mobileCap.peek() !== nextCap) {
      untrack(() => { mobileCap.value = nextCap; });
    }
    if (collapseChanged || modeChanged) {
      for (const btn of getOrderedButtons()) {
        if (btn.inert !== collapseIcons) btn.inert = collapseIcons;
      }
      if (customize.button.inert !== collapseIcons) customize.button.inert = collapseIcons;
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
    mountedSlots = [];
    visibleItems = [];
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
      if (slot.isPage) host.dataset['navPage'] = 'true';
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
      const syncWidgetChord = (
        btn: HTMLButtonElement | null,
        hint: WorkbenchPageChordHint | undefined,
        mode: 'rail' | 'bottom',
        expanded: boolean,
      ): void => {
        const lbl = btn?.getAttribute('aria-label')?.trim() || slot.ariaLabel;
        syncNavChordHint(btn, null, hint, lbl, mode === 'rail' && expanded);
      };
      const syncSlotDom = (forceFloating = false): void => {
        const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
        const hint = slot.isPage ? opts.pageChords?.value.get(slot.id) : undefined;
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
        const chord = slot.isPage ? (hint?.chord ?? '') : null;
        if (slot.isPage) syncWidgetChord(btn, hint, mode, expanded);
        const placementSig = `${mode}:${expanded ? '1' : '0'}:${chord ?? ''}`;
        if (forceFloating || btn !== lastBtn || placementSig !== lastPlacementSig) {
          lastPlacementSig = placementSig;
          applyFloatingPlacement(host, mode, expanded, btn, chord);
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
              const chord = slot.isPage ? (opts.pageChords?.peek().get(slot.id)?.chord ?? '') : null;
              applyFloatingPlacement(host, modeNow(), expandedNow(), lastBtn ?? resolvePrimaryBtn(), chord);
            }
          });
        });
        obs.observe(host, { childList: true, subtree: true, attributes: true, attributeFilter: ['disabled'] });
      }

      return {
        key: slot.key,
        id: slot.id,
        isPage: slot.isPage,
        cluster: slot.cluster,
        order: slot.order,
        rootEl: host,
        getButton: resolvePrimaryBtn,
        syncPlacement: (mode, expanded) => {
          const hint = slot.isPage ? opts.pageChords?.peek().get(slot.id) : undefined;
          const chord = slot.isPage ? (hint?.chord ?? '') : null;
          const btn = resolvePrimaryBtn();
          lastPlacementSig = `${mode}:${expanded ? '1' : '0'}:${chord ?? ''}`;
          if (slot.isPage) syncWidgetChord(btn, hint, mode, expanded);
          applyFloatingPlacement(host, mode, expanded, btn, chord);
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
    if (slot.isPage) btn.dataset['navPage'] = 'true';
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
    const badge = makeCornerBadge(doc, 'top-end', 'count', 'accent');
    const secondaryBadge = makeCornerBadge(doc, 'bottom-end', 'secondary-count', 'danger');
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

    const auxPop = slot.renderPopover
      ? attachSlotAuxPopover({
          container: nav,
          button: btn,
          label: slot.ariaLabel,
          render: slot.renderPopover,
          getPlacement: () => (modeNow() === 'rail' ? 'end-start' : 'top'),
          signal: slotAc.signal,
          onOpenChange: (open) => {
            setTooltipSuppressed(tip, open || (modeNow() === 'rail' && expandedNow()));
          },
        })
      : null;

    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      tip.removeAttribute('open');
      auxPop?.close(false);
      if (slot.action.kind === 'view') {
        opts.navigateView(slot.action.viewId);
      } else {
        void opts.dispatcher.dispatch(slot.action.commandId, undefined, { source: 'pointer', target: btn });
      }
    }, { signal: slotAc.signal });

    let spriteEl: SVGSVGElement | null = null;
    let lastDisabled: boolean | null = null;
    let slotSawLiveBadge = false;
    const stopSlot = effect(() => {
      const ind = slot.indicator?.value ?? null;
      const unread = slot.getUnread?.() ?? null;
      const badgesSettled = opts.badgeCache?.settled ? opts.badgeCache.settled.value : true;
      const hasLiveSignal = Boolean(
        badgesSettled
        || (ind && ((ind.count ?? 0) > 0 || (ind.secondary?.count ?? 0) > 0))
        || (unread && ((unread.count ?? 0) > 0 || (unread.mentions ?? 0) > 0)),
      );
      if (hasLiveSignal) slotSawLiveBadge = true;
      const isDisabled = slot.disabled?.value ?? false;
      const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
      const activeAttr = isActive ? 'true' : 'false';
      if (btn.disabled !== isDisabled) {
        btn.disabled = isDisabled;
        if (isDisabled) auxPop?.close(false);
      }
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
      const hint = slot.isPage ? opts.pageChords?.value.get(slot.id) : undefined;
      if (btn.getAttribute('aria-label') !== label) btn.setAttribute('aria-label', label);
      if (tip.getAttribute('text') !== tipText) tip.setAttribute('text', tipText);
      syncNavChordHint(btn, tip, hint, tipText, modeNow() === 'rail' && expandedNow());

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

      if (!slotSawLiveBadge) void seededBadgesRev.value;
      const seeded = !slotSawLiveBadge ? (seededBadges.get(slot.id) ?? null) : null;
      if (seeded) {
        if (badge.tone !== seeded.tone) badge.tone = seeded.tone;
        if (badge.variant !== seeded.variant) badge.variant = seeded.variant;
        if (seeded.kind) {
          if (badge.dataset['kind'] !== seeded.kind) badge.dataset['kind'] = seeded.kind;
        } else if (badge.dataset['kind'] !== undefined) {
          delete badge.dataset['kind'];
        }
        badge.dataset['seeded'] = 'true';
        if (badge.hidden) badge.hidden = false;
        if (badge.textContent !== seeded.text) badge.textContent = seeded.text;
      } else if (!ind && (unreadCount > 0 || mentionCount > 0)) {
        if (badge.dataset['seeded'] !== undefined) delete badge.dataset['seeded'];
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
        if (slotSawLiveBadge) {
          persistSeededBadge(slot.id, hideBadge ? null : {
            text: badgeText,
            tone: wantTone,
            variant: wantVariant,
            ...(wantKind ? { kind: wantKind } : {}),
          });
        }
      } else {
        if (badge.dataset['seeded'] !== undefined) delete badge.dataset['seeded'];
        if (badge.variant !== 'solid') badge.variant = 'solid';
        if (badge.dataset['kind'] !== undefined) delete badge.dataset['kind'];
        const rawCount = ind?.count ?? 0;
        const badgeText = formatNavBadgeCount(rawCount, ind?.cap);
        const hideBadge = badgeText === '';
        const badgeTone = ind?.tone ?? 'accent';
        if (badge.tone !== badgeTone) badge.tone = badgeTone;
        if (badge.hidden !== hideBadge) badge.hidden = hideBadge;
        if (badge.textContent !== badgeText) badge.textContent = badgeText;
        if (slotSawLiveBadge) {
          persistSeededBadge(slot.id, hideBadge ? null : {
            text: badgeText,
            tone: badgeTone,
            variant: 'solid',
          });
        }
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
      isPage: slot.isPage,
      cluster: slot.cluster,
      order: slot.order,
      rootEl: btn,
      getButton: () => btn,
      syncPlacement: (mode, expanded) => {
        syncTooltipState(tip, mode, expanded);
        if (auxPop?.isOpen()) setTooltipSuppressed(tip, true);
        auxPop?.setPlacement(mode === 'rail' ? 'end-start' : 'top');
        syncNavChordHint(
          btn,
          tip,
          slot.isPage ? opts.pageChords?.peek().get(slot.id) : undefined,
          tip.getAttribute('text') || slot.ariaLabel,
          mode === 'rail' && expanded,
        );
      },
      dispose() {
        auxPop?.dispose();
        stopSlot();
        slotAc.abort();
        tip.remove();
        btn.remove();
      },
    };
  };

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

  const dismissNavAux = (): void => {
    if (typeof nav.querySelectorAll !== 'function') return;
    for (const tip of nav.querySelectorAll('imp-tooltip')) dismissTooltipNow(tip);
    for (const pop of nav.querySelectorAll<ImpPopover>('imp-popover[open]')) {
      if (typeof pop.hide === 'function') pop.hide();
      else pop.removeAttribute('open');
    }
  };

  const reconcileNav = (): void => {
    const pages = opts.pages?.value ?? [];
    const hooks = opts.pageHooks?.value;
    // Subscribe to widget registrations so declarative `navWidget` upgrades the instant its module loads.
    void opts.navWidgetsVersion?.value;
    const rawSlots = opts.slots?.value ?? [];
    const layout = navLayout?.layout.value ?? null;
    const cap = mobileCap.value;

    let nextSettingsLabel = 'Settings';
    const pageIds = new Set<string>();
    for (const page of pages) {
      pageIds.add(page.id);
      if (page.id === SETTINGS_PAGE_ID) {
        nextSettingsLabel = page.ariaLabel || page.title || 'Settings';
      }
    }

    const toPageSpec = (page: WorkbenchPageDescriptor): NavRenderSpec => {
      if (page.id === SETTINGS_PAGE_ID) {
        return {
          key: `builtin:${SETTINGS_PAGE_ID}`,
          id: SETTINGS_PAGE_ID,
          plugin: page.plugin,
          isPage: true,
          cluster: page.nav === 'primary' ? 'primary' : 'actions',
          order: page.navOrder,
          icon: page.icon || 'settings',
          title: page.title || 'Settings',
          label: page.title || 'Settings',
          ariaLabel: nextSettingsLabel,
          action: { kind: 'view', viewId: SETTINGS_PAGE_ID },
        };
      }
      const hook = hooks?.get(page.id);
      const mountWidget =
        page.navWidget && opts.resolveNavWidget
          ? opts.resolveNavWidget(page.navWidget, page)
          : undefined;
      const widgetTag = mountWidget ? `w:${page.navWidget}` : 'd';
      const hookTag = `${hook?.indicator ? 'i' : ''}${hook?.unread ? 'u' : ''}${hook?.renderPopover ? 'p' : ''}`;
      return {
        key: `page:${page.plugin}:${page.id}:${page.icon}:${page.title}:${page.ariaLabel}:${widgetTag}:${hookTag}`,
        id: page.id,
        plugin: page.plugin,
        isPage: true,
        cluster: page.nav === 'actions' ? 'actions' : 'primary',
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
    };

    const byOrder = (a: NavRenderSpec, b: NavRenderSpec): number =>
      a.order - b.order || a.id.localeCompare(b.id);

    const orderedSpecs: NavRenderSpec[] = [];
    if (opts.pages === undefined) {
      orderedSpecs.push({
        key: `builtin:${SETTINGS_PAGE_ID}`,
        id: SETTINGS_PAGE_ID,
        plugin: 'workbench',
        isPage: true,
        cluster: 'actions',
        order: 100,
        icon: 'settings',
        title: 'Settings',
        label: 'Settings',
        ariaLabel: 'Settings',
        action: { kind: 'view', viewId: SETTINGS_PAGE_ID },
      });
    } else if (navLayout) {
      for (const page of resolveWorkbenchNav(pages, layout).pinned) {
        orderedSpecs.push(toPageSpec(page));
      }
    } else {
      const prim: NavRenderSpec[] = [];
      const act: NavRenderSpec[] = [];
      for (const page of pages) {
        if (page.nav === 'none') continue;
        (page.nav === 'primary' ? prim : act).push(toPageSpec(page));
      }
      prim.sort(byOrder);
      act.sort(byOrder);
      orderedSpecs.push(...prim, ...act);
    }

    for (const slot of selectNavSlots(rawSlots, pageIds)) {
      const slotTag = `${slot.mountWidget ? 'w' : 'd'}:${slot.indicator ? 'i' : ''}:${slot.renderPopover ? 'p' : ''}`;
      const spec: NavRenderSpec = {
        key: `slot:${slot.plugin}:${slot.id}:${slot.icon}:${slot.label ?? ''}:${slot.ariaLabel}:${slotTag}`,
        id: slot.id,
        plugin: slot.plugin,
        isPage: false,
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
      };
      const at = orderedSpecs.findIndex((cur) => cur.cluster === 'actions' || byOrder(spec, cur) < 0);
      if (at >= 0) orderedSpecs.splice(at, 0, spec);
      else orderedSpecs.push(spec);
    }

    const split = cap > 0
      ? splitMobileNavItems(orderedSpecs, cap, Boolean(navLayout))
      : { visible: orderedSpecs, overflow: [] as readonly NavRenderSpec[] };
    const wantCustomize = Boolean(navLayout) || split.overflow.length > 0;
    const hasSettings = split.visible.some((s) => s.id === SETTINGS_PAGE_ID);

    untrack(() => {
      const prevFocused = doc.activeElement instanceof HTMLElement && nav.contains(doc.activeElement)
        ? doc.activeElement
        : null;
      const prevFocusedSlot = prevFocused?.dataset['slotId'] ?? '';
      settingsVisible = hasSettings;
      settingsBaseLabel = nextSettingsLabel;

      const wantedKeys = new Set<string>();
      for (const s of split.visible) {
        if (s.id !== SETTINGS_PAGE_ID) wantedKeys.add(s.key);
      }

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

      // Suppress mid-materialization syncRoving() so buildNavSlot() effects cannot stamp
      // tabindex="0" onto trailing settings before visibleItems is populated.
      reconcilingNav = true;
      try {
        const nextMounted: MountedNavSlotEntry[] = [];
        const nextVisible: VisibleNavItem[] = [];
        for (const spec of split.visible) {
          if (spec.id === SETTINGS_PAGE_ID) {
            nextVisible.push(settingsVisibleItem);
          } else {
            const entry = materialize(spec);
            nextMounted.push(entry);
            nextVisible.push(entry);
          }
        }
        mountedSlots = nextMounted;
        visibleItems = nextVisible;
      } finally {
        reconcilingNav = false;
      }

      // Reconcile DOM button order strictly: visible pinned/slot items -> customize/more? -> tooltips/popovers.
      const orderedEls: HTMLElement[] = visibleItems.map((e) => e.rootEl);
      if (wantCustomize) orderedEls.push(customize.button);

      if (!settingsVisible && settings.button.parentNode === nav) {
        settings.button.remove();
        settings.tooltip.remove();
      } else if (settingsVisible && settings.tooltip.parentNode !== nav) {
        syncTooltipState(settings.tooltip, modeNow(), expandedNow());
        nav.append(settings.tooltip);
      }
      if (!wantCustomize && customize.button.parentNode === nav) {
        customize.button.remove();
        customize.tooltip.remove();
      } else if (wantCustomize && customize.tooltip.parentNode !== nav) {
        syncTooltipState(customize.tooltip, modeNow(), expandedNow());
        customize.button.inert = currentCollapseIcons;
        nav.append(customize.tooltip);
      }
      customizeMounted = wantCustomize;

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

      const prevOv = overflowSpecs.peek();
      const sameOv = prevOv.length === split.overflow.length
        && prevOv.every((s, i) => s.key === split.overflow[i]!.key);
      if (!sameOv) overflowSpecs.value = Object.freeze([...split.overflow]);

      const orderedBtns = getOrderedButtons();
      const keptFocus = prevFocused && nav.contains(prevFocused)
        ? prevFocused
        : (prevFocusedSlot ? (orderedBtns.find((b) => b.dataset['slotId'] === prevFocusedSlot) ?? null) : null);
      const preferred = keptFocus && orderedBtns.includes(keptFocus as HTMLButtonElement)
        ? (keptFocus as HTMLButtonElement)
        : (navUserFocused ? undefined : orderedBtns.find((b) => !b.disabled && !b.hidden && !b.inert));
      syncRoving(preferred);
      if (prevFocused) {
        const target = keptFocus
          ?? orderedBtns.find((b) => !b.disabled && !b.hidden && !b.inert)
          ?? (customizeMounted ? customize.button : null);
        if (target && doc.activeElement !== target) target.focus({ preventScroll: true });
      }
    });
  };

  const stopOverflow = effect(() => {
    const ov = overflowSpecs.value;
    const btn = customize.button;
    const badge = customize.badge;
    const pip = customize.pip;
    if (ov.length === 0) {
      if (customize.icon.name !== 'sliders') customize.icon.name = 'sliders';
      if (btn.dataset['icon'] !== 'sliders') btn.dataset['icon'] = 'sliders';
      if (btn.dataset['overflow'] !== 'false') btn.dataset['overflow'] = 'false';
      if (btn.dataset['overflowCount'] !== '0') btn.dataset['overflowCount'] = '0';
      if (btn.dataset['active'] !== 'false') btn.dataset['active'] = 'false';
      if (customize.labelEl.textContent !== 'Customize') customize.labelEl.textContent = 'Customize';
      if (!badge.hidden) badge.hidden = true;
      if (badge.textContent !== '') badge.textContent = '';
      if (badge.dataset['kind'] !== undefined) delete badge.dataset['kind'];
      if (!pip.hidden) pip.hidden = true;
      if (pip.dataset['glyph'] !== undefined) delete pip.dataset['glyph'];
      if (pip.dataset['tone'] !== undefined) delete pip.dataset['tone'];
      if (btn.getAttribute('aria-label') !== 'Customize navigation') btn.setAttribute('aria-label', 'Customize navigation');
      if (customize.tooltip.getAttribute('text') !== 'Customize navigation') customize.tooltip.setAttribute('text', 'Customize navigation');
      return;
    }
    const activeView = opts.view.value;
    const restartCount = opts.pendingRestartCount.value;
    let anyActive = false;
    let totalCount = 0;
    let totalMentions = 0;
    let hasIndCount = false;
    let badgeTone: BadgeTone = 'neutral';
    let pipGlyph = '';
    let pipTone: BadgeTone = 'neutral';
    for (const spec of ov) {
      if (spec.action.kind === 'view' && spec.action.viewId === activeView) anyActive = true;
      const att = readSpecAttention(spec, activeView, restartCount);
      totalCount += att.count;
      totalMentions += att.mentions;
      if (att.count > 0 || att.mentions > 0) {
        if (att.fromIndicator) hasIndCount = true;
        badgeTone = pickHigherTone(badgeTone, att.tone);
      }
      if (att.pipGlyph) {
        if (!pipGlyph || (TONE_RANK[att.tone] ?? 0) > (TONE_RANK[pipTone] ?? 0)) pipGlyph = att.pipGlyph;
        pipTone = pickHigherTone(pipTone, att.tone);
      }
    }
    const countStr = String(ov.length);
    const activeAttr = anyActive ? 'true' : 'false';
    if (customize.icon.name !== 'more-horizontal') customize.icon.name = 'more-horizontal';
    if (btn.dataset['icon'] !== 'more-horizontal') btn.dataset['icon'] = 'more-horizontal';
    if (btn.dataset['overflow'] !== 'true') btn.dataset['overflow'] = 'true';
    if (btn.dataset['overflowCount'] !== countStr) btn.dataset['overflowCount'] = countStr;
    if (btn.dataset['active'] !== activeAttr) btn.dataset['active'] = activeAttr;
    if (customize.labelEl.textContent !== 'More') customize.labelEl.textContent = 'More';

    let label = anyActive ? `More views (${ov.length}, active)` : `More views (${ov.length})`;
    if (totalMentions > 0 || totalCount > 0) {
      const hasMention = totalMentions > 0;
      const text = hasMention ? `@${formatNavBadgeCount(totalMentions)}` : formatNavBadgeCount(totalCount);
      const wantTone: BadgeTone = hasMention ? 'warn' : (hasIndCount ? badgeTone : 'accent');
      const wantVariant = hasMention || hasIndCount ? 'solid' : 'soft';
      const wantKind = hasMention ? 'mention' : (hasIndCount ? '' : 'unread');
      if (badge.tone !== wantTone) badge.tone = wantTone;
      if (badge.variant !== wantVariant) badge.variant = wantVariant;
      if (wantKind) {
        if (badge.dataset['kind'] !== wantKind) badge.dataset['kind'] = wantKind;
      } else if (badge.dataset['kind'] !== undefined) {
        delete badge.dataset['kind'];
      }
      if (badge.hidden) badge.hidden = false;
      if (badge.textContent !== text) badge.textContent = text;
      if (!pip.hidden) pip.hidden = true;
      label = hasIndCount && !hasMention
        ? `${label} \u00b7 ${totalCount} ${totalCount === 1 ? 'item' : 'items'}`
        : formatUnreadAriaLabel(label, totalCount, totalMentions, false);
    } else {
      if (!badge.hidden) badge.hidden = true;
      if (badge.textContent !== '') badge.textContent = '';
      if (badge.dataset['kind'] !== undefined) delete badge.dataset['kind'];
      if (pipGlyph) {
        if (pip.hidden) pip.hidden = false;
        if (pip.dataset['glyph'] !== pipGlyph) pip.dataset['glyph'] = pipGlyph;
        if (pip.dataset['tone'] !== pipTone) pip.dataset['tone'] = pipTone;
        label = `${label} \u00b7 needs attention`;
      } else {
        if (!pip.hidden) pip.hidden = true;
        if (pip.dataset['glyph'] !== undefined) delete pip.dataset['glyph'];
        if (pip.dataset['tone'] !== undefined) delete pip.dataset['tone'];
      }
    }
    if (btn.getAttribute('aria-label') !== label) btn.setAttribute('aria-label', label);
    if (customize.tooltip.getAttribute('text') !== label) customize.tooltip.setAttribute('text', label);
  });

  // --- Lazy context menu, mobile More overflow, and Customize navigation picker ---
  let overlaySeq = 0;
  let activeOverlayClose: (() => void) | null = null;
  let activeOverlayKind: 'more' | 'customize' | null = null;
  let menuSeq = 0;
  let activeMenu: ImpMenu | null = null;

  const closeContextMenu = (): void => {
    menuSeq += 1;
    const m = activeMenu;
    activeMenu = null;
    if (!m) return;
    if (typeof m.hide === 'function') m.hide();
    m.remove();
  };

  const closeOverlays = (): void => {
    overlaySeq += 1;
    closeContextMenu();
    const fn = activeOverlayClose;
    activeOverlayClose = null;
    activeOverlayKind = null;
    if (customize.button.getAttribute('aria-expanded') !== 'false') {
      customize.button.setAttribute('aria-expanded', 'false');
    }
    fn?.();
  };
  closeOverlaysRef = closeOverlays;

  const mountOverlayShell = async (cfg: {
    readonly kind: 'more' | 'customize';
    readonly part: string;
    readonly title: string;
    readonly detent: number;
    readonly anchor?: HTMLElement | null;
    readonly seq: number;
  }): Promise<{ readonly host: HTMLElement; readonly isSheet: boolean; readonly signal: AbortSignal; readonly close: () => void } | null> => {
    if (opts.signal.aborted || !doc.body) return null;
    const isSheet = readViewportWidth() <= MOBILE_OVERFLOW_MAX_PX;
    await Promise.all([
      import('@imp/components/row'),
      ...(isSheet ? [import('@imp/components/sheet')] : []),
    ]);
    if (opts.signal.aborted || cfg.seq !== overlaySeq || !doc.body) return null;
    const ovAc = new AbortController();
    const rtl = isNavRtl();
    let el: ImpSheet | ImpPopover;
    if (isSheet) {
      const sheet = doc.createElement('imp-sheet') as ImpSheet;
      sheet.dataset['part'] = cfg.part;
      sheet.side = 'bottom';
      sheet.title = cfg.title;
      sheet.detents = [cfg.detent];
      sheet.activeDetent = cfg.detent;
      sheet.modal = true;
      sheet.dismissible = true;
      el = sheet;
    } else {
      const pop = doc.createElement('imp-popover') as ImpPopover;
      pop.className = 'imp-wb-nav-popover';
      pop.dataset['part'] = cfg.part;
      pop.trigger = 'manual';
      pop.placement = modeNow() === 'rail' ? 'end-end' : 'top-end';
      pop.setAttribute('role', 'dialog');
      pop.setAttribute('aria-label', cfg.title);
      const anc = cfg.anchor && cfg.anchor.isConnected && !cfg.anchor.hidden
        ? cfg.anchor
        : (customizeMounted ? customize.button : nav);
      pop.anchor = anc;
      el = pop;
    }
    if (rtl) el.setAttribute('dir', 'rtl');
    let closed = false;
    const teardown = (): void => {
      if (closed) return;
      closed = true;
      ovAc.abort();
      if (activeOverlayClose === close) {
        activeOverlayClose = null;
        activeOverlayKind = null;
        customize.button.setAttribute('aria-expanded', 'false');
      }
      el.remove();
    };
    const close = (): void => {
      if (closed) return;
      if (isSheet) (el as ImpSheet).close('programmatic');
      else (el as ImpPopover).hide();
      teardown();
    };
    el.addEventListener('imp-close', teardown, { once: true, signal: ovAc.signal });
    activeOverlayClose = close;
    activeOverlayKind = cfg.kind;
    customize.button.setAttribute('aria-expanded', 'true');
    return { host: el, isSheet, signal: ovAc.signal, close };
  };

  const openCustomize = async (anchor?: HTMLElement | null): Promise<boolean> => {
    if (!navLayout || opts.signal.aborted || !doc.body) return false;
    closeOverlays();
    dismissNavAux();
    const seq = overlaySeq;
    const shell = await mountOverlayShell({
      kind: 'customize',
      part: 'nav-customize-overlay',
      title: 'Customize navigation',
      detent: 0.85,
      anchor: anchor ?? null,
      seq,
    });
    if (!shell) return false;

    const panel = doc.createElement('div');
    panel.className = 'imp-wb-nav-panel';
    if (!shell.isSheet) {
      const head = doc.createElement('div');
      head.className = 'imp-wb-nav-panel-head';
      const h = doc.createElement('h2');
      h.className = 'imp-wb-nav-panel-title';
      h.textContent = 'Customize navigation';
      const closeBtn = makeMiniIconBtn(doc, 'x', 'nav-close', 'Close');
      closeBtn.addEventListener('click', () => shell.close(), { signal: shell.signal });
      head.append(h, closeBtn);
      panel.append(head);
    }

    const mkSection = (part: string): { readonly sec: HTMLElement; readonly label: HTMLElement; readonly list: HTMLElement } => {
      const sec = doc.createElement('section');
      sec.className = 'imp-wb-nav-section';
      const label = doc.createElement('h3');
      label.className = 'imp-wb-nav-section-label';
      const list = doc.createElement('div');
      list.className = 'imp-wb-nav-list';
      list.dataset['part'] = part;
      list.setAttribute('role', 'list');
      sec.append(label, list);
      return { sec, label, list };
    };

    const pinnedSec = mkSection('nav-customize-pinned');
    const availSec = mkSection('nav-customize-available');
    pinnedSec.list.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (!ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
      if (ev.key !== 'ArrowUp' && ev.key !== 'ArrowDown') return;
      const row = ev.target instanceof HTMLElement ? ev.target.closest<HTMLElement>('[data-page-id]') : null;
      const pid = row?.dataset['pageId'];
      if (!pid) return;
      ev.preventDefault();
      ev.stopPropagation();
      navLayout.onStep(pid, ev.key === 'ArrowUp' ? -1 : 1);
    }, { signal: shell.signal });

    const actions = doc.createElement('div');
    actions.className = 'imp-wb-nav-panel-actions';
    const resetBtn = makePanelBtn(doc, 'Reset to default', 'nav-reset', 'ghost');
    resetBtn.addEventListener('click', () => { navLayout.onReset(); }, { signal: shell.signal });
    const doneBtn = makePanelBtn(doc, 'Done', 'nav-done', 'primary');
    doneBtn.addEventListener('click', () => { exitEditModeRef?.(); shell.close(); }, { signal: shell.signal });
    actions.append(resetBtn, doneBtn);
    panel.append(pinnedSec.sec, availSec.sec, actions);

    const stopRender = effect(() => {
      const pages = opts.pages?.value ?? [];
      const curLayout = navLayout.layout.value;
      const resolved = resolveWorkbenchNav(pages, curLayout);
      const activeEl = doc.activeElement instanceof HTMLElement && panel.contains(doc.activeElement)
        ? doc.activeElement
        : null;
      const focusPid = activeEl?.closest<HTMLElement>('[data-page-id]')?.dataset['pageId'] ?? '';
      const focusAct = activeEl?.dataset['action'] ?? '';

      pinnedSec.label.textContent = `Pinned (${resolved.pinned.length})`;
      const pinnedRows = resolved.pinned.map((page, idx) => {
        const row = doc.createElement('imp-row') as ImpRow;
        row.dataset['pageId'] = page.id;
        row.setAttribute('role', 'listitem');
        row.title = page.title;
        const ic = doc.createElement('imp-icon') as ImpIcon;
        ic.name = page.icon;
        ic.size = 'sm';
        ic.dataset['slot'] = 'leading';
        ic.setAttribute('aria-hidden', 'true');
        const trail = doc.createElement('div');
        trail.className = 'imp-wb-nav-row-actions';
        trail.dataset['slot'] = 'trailing';
        const up = makeMiniIconBtn(doc, 'chevron-up', 'nav-move-up', `Move ${page.title} up`);
        up.disabled = idx === 0;
        up.addEventListener('click', () => { navLayout.onStep(page.id, -1); }, { signal: shell.signal });
        const down = makeMiniIconBtn(doc, 'chevron-down', 'nav-move-down', `Move ${page.title} down`);
        down.disabled = idx === resolved.pinned.length - 1;
        down.addEventListener('click', () => { navLayout.onStep(page.id, 1); }, { signal: shell.signal });
        const unpinTitle = resolved.canUnpin ? `Unpin ${page.title} from nav` : 'Keep at least one view pinned';
        const unpin = makeMiniIconBtn(doc, 'pin-off', 'nav-unpin', `Unpin ${page.title} from nav`, unpinTitle);
        unpin.disabled = !resolved.canUnpin;
        unpin.addEventListener('click', () => { navLayout.onSetPinned(page.id, false); }, { signal: shell.signal });
        trail.append(up, down, unpin);
        row.append(ic, trail);
        return row;
      });
      pinnedSec.list.replaceChildren(...pinnedRows);

      availSec.label.textContent = `Available (${resolved.unpinned.length})`;
      if (resolved.unpinned.length === 0) {
        const empty = doc.createElement('p');
        empty.className = 'imp-wb-nav-empty';
        empty.textContent = 'All views are pinned.';
        availSec.list.replaceChildren(empty);
      } else {
        const availRows = resolved.unpinned.map((page) => {
          const row = doc.createElement('imp-row') as ImpRow;
          row.dataset['pageId'] = page.id;
          row.setAttribute('role', 'listitem');
          row.title = page.title;
          const ic = doc.createElement('imp-icon') as ImpIcon;
          ic.name = page.icon;
          ic.size = 'sm';
          ic.dataset['slot'] = 'leading';
          ic.setAttribute('aria-hidden', 'true');
          const trail = doc.createElement('div');
          trail.className = 'imp-wb-nav-row-actions';
          trail.dataset['slot'] = 'trailing';
          const pin = makeMiniIconBtn(doc, 'plus', 'nav-pin', `Pin ${page.title} to nav`);
          pin.addEventListener('click', () => { navLayout.onSetPinned(page.id, true); }, { signal: shell.signal });
          trail.append(pin);
          row.append(ic, trail);
          return row;
        });
        availSec.list.replaceChildren(...availRows);
      }

      resetBtn.disabled = !resolved.customized && curLayout === null;
      if (focusPid) {
        const nextRow = panel.querySelector<HTMLElement>(`[data-page-id="${focusPid}"]`);
        const nextBtn = (focusAct ? nextRow?.querySelector<HTMLButtonElement>(`button[data-action="${focusAct}"]:not(:disabled)`) : null)
          ?? nextRow?.querySelector<HTMLButtonElement>('button:not(:disabled)')
          ?? doneBtn;
        nextBtn.focus({ preventScroll: true });
      }
      if (!shell.isSheet && shell.host.isConnected) {
        (shell.host as ImpPopover).updatePosition();
      }
    });
    shell.signal.addEventListener('abort', stopRender, { once: true });

    shell.host.append(panel);
    doc.body.append(shell.host);
    if (shell.isSheet) (shell.host as ImpSheet).show();
    else (shell.host as ImpPopover).show();
    return true;
  };

  const openMore = async (anchor?: HTMLElement | null): Promise<boolean> => {
    if (opts.signal.aborted || !doc.body || overflowSpecs.peek().length === 0) return false;
    closeOverlays();
    dismissNavAux();
    const seq = overlaySeq;
    const shell = await mountOverlayShell({
      kind: 'more',
      part: 'nav-more-overlay',
      title: 'More views',
      detent: 0.65,
      anchor: anchor ?? null,
      seq,
    });
    if (!shell) return false;

    const panel = doc.createElement('div');
    panel.className = 'imp-wb-nav-panel';
    const list = doc.createElement('div');
    list.className = 'imp-wb-nav-list';
    list.dataset['part'] = 'nav-more-list';
    panel.append(list);
    if (navLayout) {
      const actions = doc.createElement('div');
      actions.className = 'imp-wb-nav-panel-actions';
      const custBtn = makePanelBtn(doc, 'Customize navigation', 'open-nav-customize', 'secondary');
      custBtn.addEventListener('click', () => { void openCustomize(customize.button); }, { signal: shell.signal });
      actions.append(custBtn);
      panel.append(actions);
    }

    const stopRender = effect(() => {
      const ov = overflowSpecs.value;
      if (ov.length === 0) {
        queueMicrotask(() => shell.close());
        return;
      }
      const activeView = opts.view.value;
      const restartCount = opts.pendingRestartCount.value;
      const chords = opts.pageChords?.value;
      const rows = ov.map((spec) => {
        const isActive = spec.action.kind === 'view' && spec.action.viewId === activeView;
        const row = doc.createElement('imp-row') as ImpRow;
        row.dataset['navOverflowId'] = spec.id;
        row.title = spec.title;
        row.interactive = true;
        row.selected = isActive;
        row.disabled = spec.disabled?.value ?? false;
        if (isActive) row.setAttribute('aria-current', 'page');
        const aria = spec.isPage ? (chords?.get(spec.id)?.aria ?? '') : '';
        if (aria) row.setAttribute('aria-keyshortcuts', aria);
        const ic = doc.createElement('imp-icon') as ImpIcon;
        ic.name = spec.icon;
        ic.size = 'md';
        ic.dataset['slot'] = 'leading';
        ic.setAttribute('aria-hidden', 'true');
        row.append(ic);
        const att = readSpecAttention(spec, activeView, restartCount);
        if (att.mentions > 0 || att.count > 0 || att.pipGlyph) {
          const bd = doc.createElement('imp-badge') as ImpBadge;
          bd.dataset['slot'] = 'trailing';
          bd.size = 'sm';
          bd.tone = att.tone;
          bd.variant = att.mentions > 0 || att.fromIndicator ? 'solid' : 'soft';
          bd.textContent = att.mentions > 0
            ? `@${formatNavBadgeCount(att.mentions)}`
            : (att.count > 0 ? formatNavBadgeCount(att.count) : '!');
          row.append(bd);
        }
        row.addEventListener('imp-action', () => {
          shell.close();
          if (spec.action.kind === 'view') opts.navigateView(spec.action.viewId);
          else void opts.dispatcher.dispatch(spec.action.commandId, undefined, { source: 'pointer', target: customize.button });
        }, { signal: shell.signal });
        return row;
      });
      list.replaceChildren(...rows);
    });
    shell.signal.addEventListener('abort', stopRender, { once: true });

    shell.host.append(panel);
    doc.body.append(shell.host);
    if (shell.isSheet) (shell.host as ImpSheet).show();
    else (shell.host as ImpPopover).show();
    return true;
  };

  const openContextMenu = (pageId: string, anchorEl: HTMLElement, pt?: { readonly x: number; readonly y: number }): boolean => {
    if (!navLayout || opts.signal.aborted || !doc.body) return false;
    closeContextMenu();
    dismissNavAux();
    const seq = menuSeq;
    const rect = typeof anchorEl.getBoundingClientRect === 'function' ? anchorEl.getBoundingClientRect() : null;
    const vertical = modeNow() === 'rail';
    const rtl = isNavRtl();
    const x = pt && (pt.x !== 0 || pt.y !== 0)
      ? pt.x
      : (rect ? (vertical ? (rtl ? rect.left : rect.right) : rect.left + rect.width / 2) : 0);
    const y = pt && (pt.x !== 0 || pt.y !== 0) ? pt.y : (rect ? rect.top : 0);
    void import('@imp/components/menu').then(() => {
      if (opts.signal.aborted || seq !== menuSeq || !doc.body) return;
      const curLayout = navLayout.layout.peek();
      const resolved = resolveWorkbenchNav(opts.pages?.peek() ?? [], curLayout);
      const idx = resolved.pinned.findIndex((p) => p.id === pageId);
      if (idx < 0) return;
      const items: MenuItem[] = [
        {
          id: 'move-prev',
          label: vertical ? 'Move up' : (rtl ? 'Move right' : 'Move left'),
          disabled: idx <= 0,
          onSelect: () => { navLayout.onStep(pageId, -1); },
        },
        {
          id: 'move-next',
          label: vertical ? 'Move down' : (rtl ? 'Move left' : 'Move right'),
          disabled: idx >= resolved.pinned.length - 1,
          onSelect: () => { navLayout.onStep(pageId, 1); },
        },
        {
          id: 'unpin',
          label: 'Unpin from nav',
          disabled: !resolved.canUnpin,
          onSelect: () => { navLayout.onSetPinned(pageId, false); },
        },
        { kind: 'separator' },
        {
          id: 'customize',
          label: 'Customize navigation\u2026',
          onSelect: () => { void openCustomize(customize.button); },
        },
        {
          id: 'reset',
          label: 'Reset to default',
          disabled: !resolved.customized && curLayout === null,
          onSelect: () => { navLayout.onReset(); },
        },
      ];
      const menu = doc.createElement('imp-menu') as ImpMenu;
      menu.dataset['part'] = 'nav-context-menu';
      menu.setAttribute('aria-label', 'Navigation options');
      menu.placement = vertical ? 'end-start' : 'top-start';
      if (rtl) menu.setAttribute('dir', 'rtl');
      menu.addEventListener('imp-close', () => {
        if (activeMenu === menu) activeMenu = null;
        menu.remove();
      }, { once: true, signal: opts.signal });
      doc.body.appendChild(menu);
      menu.items = items;
      activeMenu = menu;
      menu.showAt(x, y);
    }).catch(() => undefined);
    return true;
  };

  customize.button.addEventListener('click', (ev) => {
    ev.preventDefault();
    dismissTooltipNow(customize.tooltip);
    if (activeOverlayKind !== null) {
      closeOverlays();
      return;
    }
    if (overflowSpecs.peek().length > 0) void openMore(customize.button);
    else if (navLayout) void openCustomize(customize.button);
  }, { signal: opts.signal });

  // --- Keyboard Alt+Arrow reorder, pointer drag, and touch long-press edit mode ---
  const findPageItemForTarget = (target: EventTarget | null): VisibleNavItem | null => {
    const el = target instanceof HTMLElement
      ? target
      : (typeof Element === 'function' && target instanceof Element ? target : null);
    if (!el) return null;
    if (typeof el.closest === 'function' && el.closest('imp-popover, imp-tooltip, [popover]')) return null;
    if (customize.button.contains(el)) return null;
    for (const item of visibleItems) {
      if (item.isPage && item.rootEl.contains(el)) return item;
    }
    return null;
  };

  let editing = false;
  let editEscAc: AbortController | null = null;
  let dropSpring: SpringController | null = null;
  let dropSpringEl: HTMLElement | null = null;
  const clearDropSpring = (): void => {
    dropSpring?.stop();
    dropSpring = null;
    if (dropSpringEl) {
      dropSpringEl.style.transform = '';
      dropSpringEl.style.transition = '';
      dropSpringEl = null;
    }
  };
  let suppressNextClick = false;
  let suppressClickTimer: ReturnType<typeof setTimeout> | null = null;
  let suppressTouchCtxUntil = 0;

  const armClickSuppress = (): void => {
    suppressNextClick = true;
    if (suppressClickTimer !== null) clearTimeout(suppressClickTimer);
    suppressClickTimer = setTimeout(() => {
      suppressClickTimer = null;
      suppressNextClick = false;
    }, 300);
  };

  const clearClickSuppress = (): void => {
    suppressNextClick = false;
    if (suppressClickTimer !== null) {
      clearTimeout(suppressClickTimer);
      suppressClickTimer = null;
    }
  };

  const exitEditMode = (): void => {
    if (!editing) return;
    editing = false;
    editEscAc?.abort();
    editEscAc = null;
    delete nav.dataset['editing'];
    if (nav.style) nav.style.touchAction = 'pan-y';
    editBarEl?.remove();
    editBarEl = null;
    opts.onModeChange?.(modeNow());
  };
  exitEditModeRef = exitEditMode;

  const enterEditMode = (): void => {
    if (!navLayout || editing || opts.signal.aborted) return;
    editing = true;
    nav.dataset['editing'] = 'true';
    if (nav.style) nav.style.touchAction = 'none';
    const strip = doc.createElement('div');
    strip.className = 'imp-wb-nav-edit-bar';
    strip.dataset['part'] = 'nav-edit-bar';
    strip.setAttribute('role', 'toolbar');
    strip.setAttribute('aria-label', 'Edit navigation');
    const hint = doc.createElement('span');
    hint.className = 'imp-wb-nav-edit-hint';
    hint.textContent = 'Drag to reorder, tap for options';
    const custBtn = makePanelBtn(doc, 'Customize', 'nav-edit-customize', 'ghost');
    custBtn.addEventListener('click', () => { void openCustomize(customize.button); }, { signal: opts.signal });
    const doneBtn = makePanelBtn(doc, 'Done', 'nav-edit-done', 'primary');
    doneBtn.addEventListener('click', exitEditMode, { signal: opts.signal });
    strip.append(hint, custBtn, doneBtn);
    editBarEl = strip;
    placeEditBar(modeNow());
    const escAc = (editEscAc = new AbortController());
    doc.addEventListener?.('keydown', (ev: KeyboardEvent) => {
      if (ev.key !== 'Escape' || !editing || nav.dataset['dragging'] === 'true' || hasOpenOverlay()) return;
      ev.preventDefault();
      ev.stopPropagation();
      exitEditMode();
    }, { signal: escAc.signal });
    if (doc.body) announce('Editing navigation. Drag to reorder or activate an item for options.', 'polite', doc);
    opts.onModeChange?.(modeNow());
  };

  if (navLayout) {
    nav.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (!ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
      const vertical = nav.dataset['orientation'] === 'vertical';
      const isPrev = vertical ? ev.key === 'ArrowUp' : ev.key === 'ArrowLeft';
      const isNext = vertical ? ev.key === 'ArrowDown' : ev.key === 'ArrowRight';
      if (!isPrev && !isNext) return;
      const item = findPageItemForTarget(ev.target);
      if (!item) return;
      const delta: -1 | 1 = (isNext !== (!vertical && isNavRtl())) ? 1 : -1;
      ev.preventDefault();
      ev.stopPropagation();
      const prevLbl = item.getButton()?.getAttribute('aria-label') || item.id;
      if (navLayout.onStep(item.id, delta)) {
        const idx = visibleItems.findIndex((v) => v.id === item.id);
        const btn = idx >= 0 ? visibleItems[idx]!.getButton() : (customizeMounted ? customize.button : null);
        if (btn && doc.activeElement !== btn) btn.focus({ preventScroll: true });
        if (doc.body) {
          const msg = idx >= 0 ? `Moved ${prevLbl} to position ${idx + 1}` : `Moved ${prevLbl} into More`;
          announce(msg, 'polite', doc);
        }
      }
    }, { signal: opts.signal });

    nav.addEventListener('pointerdown', () => {
      clearClickSuppress();
    }, { capture: true, passive: true, signal: opts.signal });

    nav.addEventListener('click', (ev: MouseEvent) => {
      if (suppressNextClick && ev.detail !== 0) {
        clearClickSuppress();
        ev.preventDefault();
        ev.stopImmediatePropagation();
        return;
      }
      if (editing) {
        const item = findPageItemForTarget(ev.target);
        if (item) {
          ev.preventDefault();
          ev.stopImmediatePropagation();
          openContextMenu(item.id, item.rootEl, { x: ev.clientX, y: ev.clientY });
        }
      }
    }, { capture: true, signal: opts.signal });

    nav.addEventListener('contextmenu', (ev: MouseEvent) => {
      const pt = (ev as PointerEvent).pointerType;
      if (Date.now() < suppressTouchCtxUntil || nav.dataset['dragging'] === 'true' || (editing && pt === 'touch')) {
        ev.preventDefault();
        return;
      }
      if (pt === 'touch') return;
      if (ev.shiftKey && (ev.clientX !== 0 || ev.clientY !== 0)) return;
      const item = findPageItemForTarget(ev.target);
      if (!item) return;
      if (openContextMenu(item.id, item.rootEl, { x: ev.clientX, y: ev.clientY })) {
        ev.preventDefault();
      }
    }, { signal: opts.signal });

    if (nav.style && typeof nav.getBoundingClientRect === 'function') {
      interface SlotBox {
        readonly item: VisibleNavItem;
        readonly start: number;
        readonly end: number;
        readonly size: number;
        readonly center: number;
      }
      interface PendingDrag {
        readonly item: VisibleNavItem;
        readonly pointerId: number;
        readonly pointerType: string;
        readonly downX: number;
        readonly downY: number;
        readonly ac: AbortController;
        lastX: number;
        lastY: number;
        touchArmed: boolean;
        longPressed: boolean;
        ignored: boolean;
      }
      interface ActiveDrag {
        readonly vertical: boolean;
        readonly boxes: readonly SlotBox[];
        readonly fromIdx: number;
        readonly lockOffset: number;
        readonly minDelta: number;
        readonly maxDelta: number;
        readonly escAc: AbortController;
        toIdx: number;
        delta: number;
      }

      let pending: PendingDrag | null = null;
      let activeDrag: ActiveDrag | null = null;
      const ptrTarget: EventTarget = doc.defaultView ?? doc;

      const fmtTf = (vertical: boolean, px: number): string => {
        const r = Math.round(px * 100) / 100;
        return vertical ? `translate3d(0, ${r}px, 0)` : `translate3d(${r}px, 0, 0)`;
      };

      const clearPending = (): void => {
        const p = pending;
        pending = null;
        p?.ac.abort();
      };

      const resetDragStyles = (boxes: readonly SlotBox[], skipEl?: HTMLElement): void => {
        delete nav.dataset['dragging'];
        const toRestore: HTMLElement[] = [];
        for (const b of boxes) {
          const el = b.item.rootEl;
          delete el.dataset['dragging'];
          delete el.dataset['dragShift'];
          if (el === skipEl) continue;
          el.style.transition = 'none';
          el.style.transform = '';
          toRestore.push(el);
        }
        const raf = doc.defaultView?.requestAnimationFrame;
        if (typeof raf === 'function') {
          raf(() => {
            for (const el of toRestore) {
              if (el.style.transition === 'none') el.style.transition = '';
            }
          });
        } else {
          for (const el of toRestore) el.style.transition = '';
        }
      };

      const cancelDrag = (): void => {
        if (pending) pending.ignored = true;
        const d = activeDrag;
        if (!d) return;
        activeDrag = null;
        d.escAc.abort();
        resetDragStyles(d.boxes);
        armClickSuppress();
      };
      cancelDragRef = cancelDrag;

      const applyDragDelta = (d: ActiveDrag, rawDelta: number): void => {
        const delta = Math.max(d.minDelta, Math.min(d.maxDelta, rawDelta));
        d.delta = delta;
        const fromBox = d.boxes[d.fromIdx]!;
        const dragCenter = fromBox.center + delta;
        const rtlHoriz = !d.vertical && d.boxes.length > 1 && d.boxes[1]!.center < d.boxes[0]!.center;
        let nextTo = d.fromIdx;
        if (rtlHoriz ? delta < 0 : delta > 0) {
          for (let i = d.fromIdx + 1; i < d.boxes.length; i += 1) {
            if (rtlHoriz ? dragCenter <= d.boxes[i]!.center : dragCenter >= d.boxes[i]!.center) nextTo = i;
          }
        } else if (rtlHoriz ? delta > 0 : delta < 0) {
          for (let i = d.fromIdx - 1; i >= 0; i -= 1) {
            if (rtlHoriz ? dragCenter >= d.boxes[i]!.center : dragCenter <= d.boxes[i]!.center) nextTo = i;
          }
        }
        if (nextTo !== d.toIdx) {
          d.toIdx = nextTo;
          hapticTick('selection');
        }
        fromBox.item.rootEl.style.transform = fmtTf(d.vertical, delta);
        const stepSpan = d.boxes.length > 1
          ? Math.abs(d.boxes[1]!.center - d.boxes[0]!.center)
          : fromBox.size;
        const dirSign = rtlHoriz ? -1 : 1;
        for (let i = 0; i < d.boxes.length; i += 1) {
          if (i === d.fromIdx) continue;
          let shift = 0;
          if (d.fromIdx < nextTo && i > d.fromIdx && i <= nextTo) shift = -stepSpan * dirSign;
          else if (d.fromIdx > nextTo && i >= nextTo && i < d.fromIdx) shift = stepSpan * dirSign;
          d.boxes[i]!.item.rootEl.style.transform = shift === 0 ? '' : fmtTf(d.vertical, shift);
        }
      };

      const startDrag = (p: PendingDrag, offX: number, offY: number): boolean => {
        const vertical = modeNow() === 'rail';
        if (p.pointerType !== 'touch' && (vertical ? Math.abs(offX) > Math.abs(offY) * 2 : Math.abs(offY) > Math.abs(offX) * 2)) {
          return false;
        }
        const pageItems = visibleItems.filter((it) => it.isPage);
        const fromIdx = pageItems.findIndex((it) => it.id === p.item.id);
        if (pageItems.length < 2 || fromIdx < 0) return false;
        clearDropSpring();
        // Read all slot boxes in one pass before mutating attributes or styles.
        const boxes: SlotBox[] = pageItems.map((item) => {
          const r = item.rootEl.getBoundingClientRect();
          const start = vertical ? r.top : r.left;
          const end = vertical ? r.bottom : r.right;
          return { item, start, end, size: end - start, center: (start + end) * 0.5 };
        });
        const fromBox = boxes[fromIdx]!;
        let minStart = fromBox.start;
        let maxEnd = fromBox.end;
        for (const b of boxes) {
          if (b.start < minStart) minStart = b.start;
          if (b.end > maxEnd) maxEnd = b.end;
        }
        closeContextMenu();
        dismissNavAux();
        nav.dataset['dragging'] = 'true';
        for (let i = 0; i < boxes.length; i += 1) {
          const el = boxes[i]!.item.rootEl;
          if (i === fromIdx) el.dataset['dragging'] = 'true';
          else el.dataset['dragShift'] = 'true';
        }
        const escAc = new AbortController();
        doc.addEventListener('keydown', (ev: KeyboardEvent) => {
          if (ev.key !== 'Escape') return;
          ev.preventDefault();
          ev.stopImmediatePropagation();
          cancelDrag();
        }, { capture: true, signal: escAc.signal });
        const lockOffset = vertical ? offY : offX;
        activeDrag = {
          vertical,
          boxes,
          fromIdx,
          lockOffset,
          minDelta: minStart - fromBox.start,
          maxDelta: maxEnd - fromBox.end,
          escAc,
          toIdx: fromIdx,
          delta: 0,
        };
        applyDragDelta(activeDrag, lockOffset);
        return true;
      };

      // Seed pan-y so attachDrag('sortable') preserves idle vertical rail scroll and horizontal touch drag.
      nav.style.touchAction = 'pan-y';
      attachDrag(nav, {
        signal: opts.signal,
        role: 'sortable',
        axis: 'both',
        canStart: (ev) => {
          clearPending();
          const vw = doc.defaultView?.visualViewport?.width ?? readViewportWidth();
          if (ev.pointerType === 'touch' && isInNavOsEdge(ev.clientX, vw)) return false;
          const item = findPageItemForTarget(ev.target);
          if (!item) return false;
          const pac = new AbortController();
          const p: PendingDrag = {
            item,
            pointerId: ev.pointerId,
            pointerType: ev.pointerType,
            downX: ev.clientX,
            downY: ev.clientY,
            ac: pac,
            lastX: ev.clientX,
            lastY: ev.clientY,
            touchArmed: ev.pointerType !== 'touch' || editing,
            longPressed: false,
            ignored: false,
          };
          pending = p;
          ptrTarget.addEventListener('pointermove', (me) => {
            const pe = me as PointerEvent;
            if (pe.pointerId === p.pointerId) { p.lastX = pe.clientX; p.lastY = pe.clientY; }
          }, { passive: true, signal: pac.signal });
          const endP = (me: Event): void => {
            if ((me as PointerEvent).pointerId === p.pointerId && !activeDrag) {
              if (p.longPressed) {
                suppressTouchCtxUntil = Date.now() + TOUCH_CTX_SUPPRESS_MS;
                armClickSuppress();
              }
              clearPending();
            }
          };
          ptrTarget.addEventListener('pointerup', endP, { passive: true, signal: pac.signal });
          ptrTarget.addEventListener('pointercancel', endP, { passive: true, signal: pac.signal });
          return true;
        },
        onFrame: (f) => {
          const p = pending;
          if (f.phase === 'start') {
            if (!p || p.ignored || !p.touchArmed) {
              if (p) {
                p.ignored = true;
                try { if (nav.hasPointerCapture?.(p.pointerId)) nav.releasePointerCapture(p.pointerId); } catch { /* noop */ }
              }
              return;
            }
            if (!startDrag(p, p.lastX - p.downX, p.lastY - p.downY)) {
              p.ignored = true;
              try { if (nav.hasPointerCapture?.(p.pointerId)) nav.releasePointerCapture(p.pointerId); } catch { /* noop */ }
            }
            return;
          }
          if (f.phase === 'move') {
            if (!activeDrag) return;
            applyDragDelta(activeDrag, activeDrag.lockOffset + (activeDrag.vertical ? f.dy : f.dx));
            return;
          }
          if (f.phase === 'cancel') {
            cancelDrag();
            clearPending();
            return;
          }
          // phase === 'end'
          const d = activeDrag;
          if (!d) {
            clearPending();
            return;
          }
          applyDragDelta(d, d.lockOffset + (d.vertical ? f.dy : f.dx));
          activeDrag = null;
          d.escAc.abort();
          clearPending();
          armClickSuppress();
          const fromBox = d.boxes[d.fromIdx]!;
          const toBox = d.boxes[d.toIdx]!;
          let committed = false;
          if (d.toIdx !== d.fromIdx) {
            const nextOrder = d.boxes.map((b) => b.item.id);
            nextOrder.splice(d.fromIdx, 1);
            nextOrder.splice(d.toIdx, 0, fromBox.item.id);
            committed = navLayout.onReorder(nextOrder);
          }
          const targetStart = committed ? toBox.start : fromBox.start;
          const residual = (fromBox.start + d.delta) - targetStart;
          const dragEl = fromBox.item.rootEl;
          const animateDrop = !isHydrating() && !isReducedMotion(nav) && Math.abs(residual) > 1 && typeof dragEl.animate === 'function';
          resetDragStyles(d.boxes, animateDrop ? dragEl : undefined);
          if (animateDrop) {
            dragEl.style.transition = 'none';
            dragEl.style.transform = fmtTf(d.vertical, residual);
            dropSpringEl = dragEl;
            const sp = (dropSpring = spring(residual, {
              preset: 'snappy',
              root: nav,
              signal: opts.signal,
              onUpdate: (v) => { dragEl.style.transform = v === 0 ? '' : fmtTf(d.vertical, v); },
              effects: [{ element: dragEl, transform: (v) => fmtTf(d.vertical, v) }],
            }));
            void sp.retarget(0, { durationMs: PANE_ENTER_MS }).then(() => {
              if (dropSpring === sp) clearDropSpring();
            });
          }
        },
      });

      attachLongPress(nav, {
        signal: opts.signal,
        delayMs: NAV_LONG_PRESS_MS,
        onLongPress: (ev) => {
          if (ev.pointerType !== 'touch' || !pending || pending.ignored) return;
          const vw = doc.defaultView?.visualViewport?.width ?? readViewportWidth();
          if (isInNavOsEdge(ev.clientX, vw)) return;
          pending.touchArmed = true;
          pending.longPressed = true;
          suppressTouchCtxUntil = Date.now() + TOUCH_CTX_SUPPRESS_MS;
          armClickSuppress();
          hapticTick('threshold');
          enterEditMode();
        },
      });

      opts.signal.addEventListener('abort', () => {
        cancelDrag();
        clearPending();
      }, { once: true });
    }
  }

  const stopSlots =
    opts.pages || opts.slots || navLayout
      ? effect(reconcileNav)
      : null;

  doc.defaultView?.addEventListener('resize', () => syncLayoutAndKb(opts.keyboardOpen.peek()), {
    passive: true,
    signal: opts.signal,
  });

  const stopSync = effect(() => {
    const v = opts.view.value;
    const restartCount = opts.pendingRestartCount.value;
    const kbOpen = opts.keyboardOpen.value;
    const desktopCollapsed = opts.railCollapsed?.value ?? false;
    const compactExpanded = opts.compactRailExpanded?.value ?? false;

    const onSettings = v === SETTINGS_PAGE_ID;
    settings.button.dataset['active'] = onSettings ? 'true' : 'false';
    if (onSettings) settings.button.setAttribute('aria-current', 'page');
    else settings.button.removeAttribute('aria-current');
    const settingsLabel = restartCount > 0 ? `${settingsBaseLabel} \u00b7 restart pending` : settingsBaseLabel;
    const settingsHint = opts.pageChords?.value.get(SETTINGS_PAGE_ID);
    settings.button.setAttribute('aria-label', settingsLabel);
    settings.tooltip.setAttribute('text', settingsLabel);
    settings.pip.hidden = restartCount <= 0;
    settings.pip.dataset['tone'] = 'warn';

    syncLayoutAndKb(kbOpen, desktopCollapsed, compactExpanded);
    syncNavChordHint(settings.button, settings.tooltip, settingsHint, settingsLabel, modeNow() === 'rail' && expandedNow());
  });

  opts.signal.addEventListener('abort', () => {
    clearRailSlide();
    clearDropSpring();
    clearClickSuppress();
    closeOverlays();
    editEscAc?.abort();
    editBarEl?.remove();
    editBarEl = null;
    stopSync();
    stopSlots?.();
    stopOverflow();
    clearMountedSlots();
    railHeader?.remove();
  }, { once: true });

  return {
    element: bar,
    navElement: nav,
    omniboxHost,
    buttons: Object.freeze({
      settings: settings.button,
    }),
    railToggle,
    customizeButton: navLayout ? customize.button : null,
    openCustomize,
    closeOverlays,
    clearSeededBadges,
  };
}
