// workbench.bottombar — Unified navigation (collapsible vertical start rail >=600px, expanded by default >=1024px, icon-only mobile grid <600px) + standalone Omnibox bar.
import type { Dispatcher } from '@imp/core/dispatch';
import { announce, hasOpenOverlay } from '@imp/core/focus';
import { attachDrag, attachLongPress } from '@imp/core/gesture';
import { type SpringController, hapticTick, isHydrating, isReducedMotion, spring } from '@imp/core/motion';
import type { NavDropSession, NavDropTarget } from '@imp/core/mount';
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
  type NavSlotBox,
  type WorkbenchNavLayout,
  type WorkbenchPageDescriptor,
  type WorkbenchPageRuntimeHook,
  isInNavOsEdge,
  resolveMobileNavCapacity,
  resolveNavDropSlot,
  resolvePageAuxView,
  resolveWorkbenchNav,
  splitMobileNavItems,
} from './pages';
import {
  type ChromeIndicatorTone,
  type ChromeSlotContribution,
  type ChromeSlotVisual,
  type SlotAuxPopoverHandle,
  attachBarRoving,
  attachExclusivePopovers,
  attachSlotAuxPopover,
  dismissTooltipNow,
  formatNavBadgeCount,
  setTooltipSuppressed,
  syncChromeSlotIcon,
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

/** Perpendicular distance (px) past the nav bar edge required to enter the drag-off removal zone. */
export const NAV_REMOVE_DISTANCE_PX = 40;

/** Hysteresis distance (px) below which an active drag-off disarms and resumes live slot reorder. */
export const NAV_REMOVE_HYSTERESIS_PX = 24;

/** Hold duration (ms) in the off-bar zone required to arm navigation icon removal. */
export const NAV_REMOVE_HOLD_MS = 450;

const RAIL_NAV_ID = 'imp-wb-nav';
const TIP_SUPPRESSED_ATTR = 'data-wb-tip-suppressed';
const MOBILE_OVERFLOW_MAX_PX = 768;
const MOBILE_BAR_INLINE_PAD_PX = 16;
const NAV_LONG_PRESS_MS = 420;
const TOUCH_CTX_SUPPRESS_MS = 800;
const NAV_DETACH_PREVIEW_PX = 8;

const BUILTIN_NAV_IDS: ReadonlySet<string> = new Set(['back', SETTINGS_PAGE_ID]);

export interface NavOffBarRect {
  readonly left: number;
  readonly right: number;
  readonly top: number;
  readonly bottom: number;
}

export interface NavOffBarInput {
  readonly vertical: boolean;
  readonly rtl: boolean;
  readonly barRect: NavOffBarRect;
  readonly clientX: number;
  readonly clientY: number;
}

export function computeNavOffBarDistance(input: NavOffBarInput): number {
  const { vertical, rtl, barRect: b, clientX: x, clientY: y } = input;
  if (![x, y, b.left, b.right, b.top, b.bottom].every(Number.isFinite)) return 0;
  return Math.max(0, vertical ? (rtl ? b.left - x : x - b.right) : b.top - y);
}

/** Evaluates hysteresis-stabilized off-bar removal zone membership. */
export function nextNavRemoveZone(
  prevInZone: boolean,
  distancePx: number,
  armThresholdPx = NAV_REMOVE_DISTANCE_PX,
  disarmThresholdPx = NAV_REMOVE_HYSTERESIS_PX,
): boolean {
  return Number.isFinite(distancePx) && distancePx >= (prevInZone ? disarmThresholdPx : armThresholdPx);
}

export interface NavDragStartInput {
  readonly vertical: boolean;
  readonly editing: boolean;
  readonly pointerType: string;
  readonly offX: number;
  readonly offY: number;
  readonly rtl?: boolean;
}

/** Returns `true` when pointer motion may start a nav reorder or perpendicular drag-off gesture. */
export function canStartNavDragOff(input: NavDragStartInput): boolean {
  const { vertical, editing, pointerType, offX: x, offY: y, rtl = false } = input;
  if (pointerType === 'touch') return true;
  if (vertical) return Math.abs(x) <= Math.abs(y) * 2 || (rtl ? x < 0 : x > 0);
  return Math.abs(y) <= Math.abs(x) * 2 || (editing && y < 0);
}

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
  readonly waiting?: number;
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
  /** Optional lazy hover-popover renderer for pages declaring `[[ui.pages.aux_views]]` with `hover`. */
  readonly renderPageAuxHover?: (
    page: WorkbenchPageDescriptor,
  ) => ChromeSlotContribution['renderPopover'] | undefined;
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
  /** Optional callback fired just before a bottombar/nav overlay opens. */
  readonly onWillOpenOverlay?: () => void;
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
  /** Starts a cross-surface drag-to-nav drop-target session over the active rail or bottom bar. */
  beginDrop(pageId: string, signal?: AbortSignal): NavDropSession | null;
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
  readonly wrap: HTMLSpanElement;
  readonly icon: ImpIcon;
  readonly badge: ImpBadge;
  readonly secondaryBadge: ImpBadge;
  readonly labelEl: HTMLSpanElement;
}

interface NavAttentionSummary {
  readonly count: number;
  readonly mentions: number;
  readonly waiting: number;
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

const setAria = (el: Element, label: string): void => el.setAttribute('aria-label', label);
const hideAria = (el: Element): void => el.setAttribute('aria-hidden', 'true');
const focusQuiet = (el: HTMLElement | null | undefined): void => el?.focus({ preventScroll: true });

function makeEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls?: string,
  part?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const el = doc.createElement(tag);
  if (cls) el.className = cls;
  if (part) el.dataset['part'] = part;
  if (text !== undefined) el.textContent = text;
  return el;
}

function makeBadgeEl(
  doc: Document,
  tone: BadgeTone,
  variant: 'solid' | 'soft',
  text = '',
  kind = '',
): ImpBadge {
  const el = doc.createElement('imp-badge') as ImpBadge;
  el.size = 'sm';
  el.tone = tone;
  el.variant = variant;
  if (kind) el.dataset['kind'] = kind;
  if (text) el.textContent = text;
  return el;
}

function makeCornerBadge(
  doc: Document,
  corner: 'top-end' | 'bottom-end',
  part: string,
  tone: 'accent' | 'danger',
): ImpBadge {
  const el = makeBadgeEl(doc, tone, 'solid');
  el.className = 'imp-wb-nav-badge';
  Object.assign(el.dataset, { corner, part });
  hideAria(el);
  el.hidden = true;
  return el;
}

function makeIcon(doc: Document, name: string, size: 'sm' | 'md' = 'md', slot?: string): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.name = name;
  ic.size = size;
  if (slot) ic.dataset['slot'] = slot;
  hideAria(ic);
  return ic;
}

function makePip(doc: Document): HTMLSpanElement {
  const pip = makeEl(doc, 'span', 'imp-wb-slot-pip', 'indicator');
  hideAria(pip);
  pip.hidden = true;
  return pip;
}

function makeTooltip(doc: Document, anchor: string, text: string, placement?: string): ImpTooltip {
  const tip = doc.createElement('imp-tooltip') as ImpTooltip;
  tip.setAttribute('anchor', anchor);
  if (placement) tip.setAttribute('placement', placement);
  tip.setAttribute('text', text);
  return tip;
}

function makeMiniIconBtn(
  doc: Document,
  iconName: string,
  action: string,
  ariaLabel: string,
  title = ariaLabel,
): HTMLButtonElement {
  const btn = makeEl(doc, 'button', 'imp-wb-icon-btn');
  btn.type = 'button';
  btn.dataset['action'] = action;
  setAria(btn, ariaLabel);
  btn.title = title;
  btn.append(makeIcon(doc, iconName, 'sm'));
  return btn;
}

function makeNavSection(doc: Document, part: string) {
  const sec = makeEl(doc, 'section', 'imp-wb-nav-section');
  const label = makeEl(doc, 'h3', 'imp-wb-nav-section-label');
  const list = makeEl(doc, 'div', 'imp-wb-nav-list', part);
  list.setAttribute('role', 'list');
  sec.append(label, list);
  return { sec, label, list };
}

function makePageRow(
  doc: Document,
  page: WorkbenchPageDescriptor,
  buttons: readonly HTMLElement[],
  active: boolean,
  onOpen: () => void,
  sig: AddEventListenerOptions,
  iconSize: 'sm' | 'md' = 'sm',
  ariaShortcuts = '',
): HTMLDivElement {
  const item = makeEl(doc, 'div', 'imp-wb-nav-item');
  item.dataset['pageId'] = page.id;
  item.setAttribute('role', 'listitem');
  const row = doc.createElement('imp-row') as ImpRow;
  row.dataset['action'] = 'nav-open';
  row.dataset['key'] = page.id;
  row.title = page.title;
  row.interactive = true;
  row.selected = active;
  if (active) row.setAttribute('aria-current', 'page');
  if (ariaShortcuts) row.setAttribute('aria-keyshortcuts', ariaShortcuts);
  row.append(makeIcon(doc, page.icon, iconSize, 'leading'));
  row.addEventListener('imp-action', (ev) => { if (ev.target === row) onOpen(); }, sig);
  item.append(row);
  if (buttons.length) {
    const trail = makeEl(doc, 'div', 'imp-wb-nav-row-actions');
    trail.append(...buttons);
    item.append(trail);
  }
  return item;
}

function floorCount(n: number | undefined): number {
  return n !== undefined && Number.isFinite(n) && n >= 1 ? Math.floor(n) : 0;
}

function readUnreadCounts(unread: WorkbenchPageUnreadState | null, isActive: boolean) {
  const count = floorCount(unread?.count);
  const rawM = floorCount(unread?.mentions);
  const mentions = count > 0 ? Math.min(count, rawM) : rawM;
  const waiting = floorCount(unread?.waiting);
  return { count, mentions, waiting, pip: !isActive && Boolean(unread?.mentionPip) && !count && !mentions && !waiting };
}

function syncData(el: HTMLElement, key: string, value: string): void {
  if (value) { if (el.dataset[key] !== value) el.dataset[key] = value; }
  else if (el.dataset[key] !== undefined) delete el.dataset[key];
}

function syncBadge(
  badge: ImpBadge,
  text: string,
  tone?: BadgeTone,
  variant?: 'solid' | 'soft',
  kind = '',
  seeded?: boolean,
): void {
  if (seeded !== undefined) syncData(badge, 'seeded', seeded ? 'true' : '');
  if (tone !== undefined && badge.tone !== tone) badge.tone = tone;
  if (variant !== undefined && badge.variant !== variant) badge.variant = variant;
  syncData(badge, 'kind', kind);
  const hide = seeded ? false : text === '';
  if (badge.hidden !== hide) badge.hidden = hide;
  if (badge.textContent !== text) badge.textContent = text;
}

function syncPip(pip: HTMLElement, glyph = '', tone = ''): void {
  const hide = !glyph;
  if (pip.hidden !== hide) pip.hidden = hide;
  syncData(pip, 'glyph', glyph);
  syncData(pip, 'tone', hide ? '' : tone);
}

function makeIconWrap(doc: Document, iconName: string) {
  const wrap = makeEl(doc, 'span', 'imp-wb-icon-wrap');
  const icon = makeIcon(doc, iconName);
  const badge = makeCornerBadge(doc, 'top-end', 'count', 'accent');
  const secondaryBadge = makeCornerBadge(doc, 'bottom-end', 'secondary-count', 'danger');
  wrap.append(icon, badge, secondaryBadge);
  return { wrap, icon, badge, secondaryBadge };
}

function makeCustomizeSlot(doc: Document): CustomizeButtonHandle {
  const button = makeEl(doc, 'button', 'imp-wb-icon-btn imp-wb-nav-customize', 'nav-customize');
  button.type = 'button';
  button.id = NAV_CUSTOMIZE_BUTTON_ID;
  Object.assign(button.dataset, { icon: 'sliders', overflow: 'false', overflowCount: '0', active: 'false' });
  setAria(button, 'Customize navigation');
  button.setAttribute('aria-haspopup', 'dialog');
  button.setAttribute('aria-expanded', 'false');
  const parts = makeIconWrap(doc, 'sliders');
  const pip = makePip(doc);
  const labelEl = makeNavLabel(doc, 'Customize');
  button.append(parts.wrap, pip, labelEl);
  return { button, tooltip: makeTooltip(doc, button.id, 'Customize navigation', 'top'), pip, ...parts, labelEl };
}

function readSpecAttention(
  spec: NavRenderSpec,
  activeView: string,
  restartCount: number,
): NavAttentionSummary {
  if (spec.id === SETTINGS_PAGE_ID) {
    const on = restartCount > 0;
    return { count: 0, mentions: 0, waiting: 0, fromIndicator: on, tone: on ? 'warn' : 'neutral', pipGlyph: on ? 'dot' : '' };
  }
  const ind = spec.indicator?.value ?? null;
  if (ind) {
    const c1 = ind.gauge !== undefined ? 0 : floorCount(ind.count);
    const c2 = floorCount(ind.secondary?.count);
    const tone = c2 > 0
      ? pickHigherTone(toBadgeTone(ind.tone), toBadgeTone(ind.secondary?.tone ?? 'danger'))
      : toBadgeTone(ind.tone);
    return {
      count: c1 + c2,
      mentions: 0,
      waiting: 0,
      fromIndicator: true,
      tone,
      pipGlyph: c1 + c2 === 0 && ind.glyph ? ind.glyph : '',
    };
  }
  const isActive = spec.action.kind === 'view' && activeView === spec.action.viewId;
  const { count, mentions, waiting, pip } = readUnreadCounts(spec.getUnread?.() ?? null, isActive);
  return {
    count,
    mentions,
    waiting,
    fromIndicator: false,
    tone: mentions > 0 || waiting > 0 || pip ? 'warn' : (count > 0 ? 'accent' : 'neutral'),
    pipGlyph: pip ? 'diamond' : '',
  };
}

function makePanelBtn(
  doc: Document,
  label: string,
  action: string,
  variant: 'primary' | 'secondary' | 'ghost' = 'secondary',
): HTMLButtonElement {
  const btn = makeEl(doc, 'button', 'imp-wb-nav-btn', undefined, label);
  btn.type = 'button';
  btn.dataset['action'] = action;
  if (variant !== 'secondary') btn.dataset['variant'] = variant;
  return btn;
}

function makeNavLabel(doc: Document, text: string): HTMLSpanElement {
  const el = makeEl(doc, 'span', 'imp-wb-nav-label', 'nav-label', text);
  hideAria(el);
  return el;
}

function syncTooltipState(tip: Element, mode: 'rail' | 'bottom', expanded: boolean): void {
  syncOptAttr(tip, 'placement', mode === 'rail' ? 'end' : 'top');
  setTooltipSuppressed(tip, mode === 'rail' && expanded);
}

function syncOptAttr(el: Element, name: string, value: string): void {
  if (value) { if (el.getAttribute(name) !== value) el.setAttribute(name, value); }
  else if (el.getAttribute(name) !== null) el.removeAttribute(name);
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
  syncOptAttr(btn, 'title', expandedRail && hint?.label ? `${baseLabel} (${hint.label})` : '');
}

function makeIconSlot(doc: Document, id: 'settings', iconName: string, label: string): BottomButtonHandle {
  const button = makeEl(doc, 'button', 'imp-wb-icon-btn');
  button.type = 'button';
  button.id = `imp-wb-btn-${id}`;
  Object.assign(button.dataset, { slotId: id, icon: iconName });
  setAria(button, label);
  const pip = makePip(doc);
  button.append(makeIcon(doc, iconName), pip, makeNavLabel(doc, label));
  return { button, tooltip: makeTooltip(doc, button.id, label, 'top'), pip };
}

function moveChildPreservingFocus(parent: HTMLElement, child: HTMLElement, doc: Document): void {
  if (child.parentNode === parent) return;
  const active = doc.activeElement instanceof HTMLElement && child.contains(doc.activeElement) ? doc.activeElement : null;
  const mb = (parent as HTMLElement & { moveBefore?: (node: Node, ref: Node | null) => void }).moveBefore;
  if (typeof mb === 'function' && child.isConnected && parent.isConnected) {
    try { mb.call(parent, child, null); } catch { parent.append(child); }
  } else {
    parent.append(child);
  }
  if (active && doc.activeElement !== active) focusQuiet(active);
}

function formatUnreadAriaLabel(
  baseLabel: string,
  unreadCount: number,
  mentionCount: number,
  showMentionPip: boolean,
  waitingCount = 0,
): string {
  const pl = (n: number, w: string): string => `${n} ${w}${n === 1 ? '' : 's'}`;
  const parts: string[] = [];
  if (mentionCount > 0) parts.push(pl(mentionCount, 'unread mention'));
  if (waitingCount > 0) parts.push(`${waitingCount} waiting on you`);
  const rem = mentionCount > 0 ? Math.max(0, unreadCount - mentionCount) : unreadCount;
  if (rem > 0) parts.push(pl(rem, mentionCount > 0 ? 'other unread message' : 'unread message'));
  return parts.length ? `${baseLabel} \u00b7 ${parts.join(', ')}` : (showMentionPip ? `${baseLabel} \u00b7 unread mention` : baseLabel);
}

type SeededBadgeKind = 'unread' | 'attention';

interface SeededCornerBadge {
  readonly text: string;
  readonly tone: ImpBadge['tone'];
  readonly variant: 'solid' | 'soft';
  readonly kind?: SeededBadgeKind;
}

interface SeededNavBadge extends SeededCornerBadge {
  readonly secondary?: SeededCornerBadge;
}

const SEEDED_BADGE_TEXT_RE = /^[0-9]{1,3}\+?$/;
const SEEDED_BADGE_TONES = new Set<string>(['neutral', 'accent', 'ok', 'warn', 'danger', 'info']);
const MAX_SEEDED_BADGES = 32;

const isRec = (v: unknown): v is Record<string, unknown> => Boolean(v && typeof v === 'object' && !Array.isArray(v));
const mkCorner = (text: string, tone: ImpBadge['tone'], variant: 'solid' | 'soft', kind?: SeededBadgeKind | ''): SeededCornerBadge =>
  kind ? { text, tone, variant, kind } : { text, tone, variant };
const syncDual = (wrap: HTMLElement, a: HTMLElement, b: HTMLElement): void =>
  syncData(wrap, 'dualBadge', !a.hidden && !b.hidden ? 'true' : '');

function parseSeededCorner(raw: unknown): SeededCornerBadge | null {
  if (!isRec(raw)) return null;
  const text = typeof raw['text'] === 'string' && SEEDED_BADGE_TEXT_RE.test(raw['text']) ? raw['text'] : '';
  if (!text) return null;
  const t = raw['tone'], k = raw['kind'];
  if (k === 'waiting') return null;
  return mkCorner(
    text,
    (typeof t === 'string' && SEEDED_BADGE_TONES.has(t) ? t : 'accent') as ImpBadge['tone'],
    raw['variant'] === 'soft' ? 'soft' : 'solid',
    k === 'unread' ? 'unread' : (k === 'attention' || k === 'mention' ? 'attention' : ''),
  );
}

const sameSeededCorner = (a?: SeededCornerBadge, b?: SeededCornerBadge): boolean =>
  a === b || Boolean(a && b && a.text === b.text && a.tone === b.tone && a.variant === b.variant && a.kind === b.kind);

function readSeededBadges(
  storage: Storage | null | undefined,
  key: string | undefined,
): { readonly map: Map<string, SeededNavBadge>; readonly dirty: boolean } {
  const map = new Map<string, SeededNavBadge>();
  let dirty = false;
  if (!storage || !key) return { map, dirty };
  try {
    const raw = storage.getItem(key);
    if (!raw || raw.length > 4096) return { map, dirty };
    const parsed: unknown = JSON.parse(raw);
    if (!isRec(parsed)) return { map, dirty: true };
    for (const [id, val] of Object.entries(parsed)) {
      if (map.size >= MAX_SEEDED_BADGES) { dirty = true; break; }
      if (!id || id.length > 64 || !isRec(val)) { dirty = true; continue; }
      const rawSec = val['secondary'];
      if (val['kind'] === 'waiting' || (isRec(rawSec) && rawSec['kind'] === 'waiting')) { dirty = true; continue; }
      if (val['kind'] === 'mention' || (isRec(rawSec) && rawSec['kind'] === 'mention')) dirty = true;
      const pri = parseSeededCorner(val), sec = parseSeededCorner(rawSec);
      if ((!pri && val['text'] !== undefined && val['text'] !== '') || (rawSec !== undefined && !sec)) dirty = true;
      if (pri || sec) map.set(id, { ...(pri ?? mkCorner('', 'accent', 'solid')), ...(sec ? { secondary: sec } : {}) });
      else dirty = true;
    }
  } catch { /* ignore unavailable/corrupt L1 storage */ }
  return { map, dirty };
}

export function mountWorkbenchBottombar(
  root: HTMLElement,
  opts: WorkbenchBottombarOptions,
): MountedWorkbenchBottombar {
  defineBadge();
  defineIcon();

  const badgeStorage = opts.badgeCache?.storage ?? null;
  const badgeCacheKey = opts.badgeCache?.key ?? '';
  const initialBadges = readSeededBadges(badgeStorage, badgeCacheKey);
  const seededBadges = initialBadges.map;
  let badgeCacheDirty = initialBadges.dirty;
  const seededBadgesRev = signal(0);
  let badgeCacheDisabled = false;
  const clearSeededBadges = (clearOpts?: { readonly disable?: boolean }): void => {
    if (clearOpts?.disable) badgeCacheDisabled = true;
    const had = seededBadges.size > 0;
    seededBadges.clear();
    badgeCacheDirty = false;
    if (badgeStorage && badgeCacheKey) {
      try { badgeStorage.removeItem(badgeCacheKey); } catch { /* ignore */ }
    }
    if (had) seededBadgesRev.value = seededBadgesRev.peek() + 1;
  };
  const persistSeededBadge = (slotId: string, next: SeededNavBadge | null): void => {
    if (badgeCacheDisabled || !badgeStorage || !badgeCacheKey || opts.signal.aborted) return;
    const prev = seededBadges.get(slotId) ?? null;
    const unchanged = prev === next
      || Boolean(prev && next && sameSeededCorner(prev, next) && sameSeededCorner(prev.secondary, next.secondary));
    if (unchanged && !badgeCacheDirty) return;
    if (!unchanged) {
      if (next) {
        if (seededBadges.size >= MAX_SEEDED_BADGES && !seededBadges.has(slotId)) return;
        seededBadges.set(slotId, next);
      } else {
        seededBadges.delete(slotId);
      }
    }
    badgeCacheDirty = false;
    try {
      if (seededBadges.size === 0) badgeStorage.removeItem(badgeCacheKey);
      else badgeStorage.setItem(badgeCacheKey, JSON.stringify(Object.fromEntries(seededBadges)));
    } catch { /* ignore quota/private-mode errors */ }
  };

  const doc = root.ownerDocument;
  const bar = makeEl(doc, 'div', 'imp-wb-bottombar');
  bar.dataset['widget'] = 'workbench.bottombar';

  const nav = makeEl(doc, 'nav', 'imp-wb-nav', 'nav');
  nav.id = RAIL_NAV_ID;
  nav.dataset['widget'] = 'workbench.nav';
  setAria(nav, 'Navigation');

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
    railHeader = makeEl(doc, 'div', 'imp-wb-rail-header', 'rail-header');
    // Scope resolveSafeWorkRect() so the toggle tooltip anchors beside the hamburger, not clamped into main.
    railHeader.setAttribute('data-safe-work-rect', '');

    railToggle = makeEl(doc, 'button', 'imp-wb-icon-btn imp-wb-rail-toggle', 'rail-toggle');
    railToggle.type = 'button';
    railToggle.id = RAIL_TOGGLE_BUTTON_ID;
    railToggle.setAttribute('aria-controls', RAIL_NAV_ID);
    railToggle.setAttribute('aria-expanded', 'true');
    setAria(railToggle, 'Collapse navigation');

    railToggle.append(makeIcon(doc, 'menu'));
    railToggleTip = makeTooltip(doc, RAIL_TOGGLE_BUTTON_ID, 'Collapse navigation', 'end');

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

  const omniboxHost = makeEl(doc, 'div', '', 'omnibox-host');

  bar.append(omniboxHost);
  root.replaceChildren(bar);

  interface MountedNavSlotEntry {
    readonly key: string;
    readonly id: string;
    readonly isPage: boolean;
    readonly cluster: 'primary' | 'actions';
    readonly order: number;
    readonly rootEl: HTMLElement;
    readonly tipEl?: ImpTooltip;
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
    const tipP = mode === 'rail' ? 'end' : 'top', popP: ImpPopover['placement'] = mode === 'rail' ? 'end-start' : 'top';
    const suppress = mode === 'rail' && expanded;
    for (const tip of container.querySelectorAll('imp-tooltip')) {
      if (tip.closest('imp-popover')) continue;
      syncOptAttr(tip, 'placement', tipP);
      if (chord !== null) syncOptAttr(tip, 'chord', chord);
      if (suppress) {
        syncOptAttr(tip, TIP_SUPPRESSED_ATTR, 'true');
        setTooltipSuppressed(tip, true);
      } else if (tip.getAttribute(TIP_SUPPRESSED_ATTR) === 'true') {
        tip.removeAttribute(TIP_SUPPRESSED_ATTR);
        setTooltipSuppressed(tip, Boolean(primaryBtn?.disabled) || Boolean(container.querySelector('imp-popover[open]')));
      }
    }
    for (const pop of container.querySelectorAll<ImpPopover>('imp-popover')) syncOptAttr(pop, 'placement', popP);
  };

  let sPop: SlotAuxPopoverHandle | null = null, sAc: AbortController | null = null, sKey = '';
  const clearSAux = (): void => {
    sPop?.dispose(); sPop = null; sAc?.abort(); sAc = null; sKey = '';
    settings.button.removeAttribute('aria-haspopup');
    settings.button.removeAttribute('aria-expanded');
  };
  const syncAux = (p: SlotAuxPopoverHandle | null, t: ImpTooltip, m: 'rail' | 'bottom'): void => {
    if (p?.isOpen()) setTooltipSuppressed(t, true);
    p?.setPlacement(m === 'rail' ? 'end-start' : 'top');
  };
  settings.button.addEventListener('click', (ev) => {
    ev.preventDefault();
    settings.tooltip.removeAttribute('open');
    sPop?.close(false);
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
  let editing = false;
  let enterEditModeRef: (() => void) | null = null;
  let cancelDragRef: (() => void) | null = null;
  let closeOverlaysRef: (() => void) | null = null;
  let dirtyDropRef: (() => void) | null = null;
  let beginDropImpl = (_pageId: string, _signal?: AbortSignal): NavDropSession | null => null;
  const syncNavTouch = (): void => {
    if (navLayout && nav.style) nav.style.touchAction = editing || modeNow() !== 'rail' ? 'none' : 'pan-y';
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

    if (opts.railRoot) {
      opts.railRoot.hidden = !useRail;
      syncData(opts.railRoot, 'navMode', nextMode);
      syncData(opts.railRoot, 'expanded', expandedAttr);
      syncData(opts.railRoot, 'kbOpen', kbAttr);
    }
    syncData(nav, 'orientation', useRail ? 'vertical' : 'horizontal');
    syncData(nav, 'expanded', expandedAttr);
    syncNavTouch();
    if (useRail && opts.railRoot) moveChildPreservingFocus(opts.railRoot, nav, doc);
    if (railHeader && railToggle && railToggleTip) {
      railHeader.hidden = railToggle.hidden = railToggle.inert = !useRail;
      if (useRail) {
        const toggleLabel = nextExpanded ? 'Collapse navigation' : 'Expand navigation';
        syncOptAttr(railToggle, 'aria-expanded', expandedAttr);
        syncOptAttr(railToggle, 'aria-label', toggleLabel);
        if (modeChanged || expandedChanged) {
          dismissTooltipNow(railToggleTip);
          syncTooltipState(railToggleTip, 'rail', false);
        }
        syncOptAttr(railToggleTip, 'text', toggleLabel);
      } else if (modeChanged || expandedChanged) {
        setTooltipSuppressed(railToggleTip, true);
      }
    }
    if (!useRail) moveChildPreservingFocus(bar, nav, doc);

    const railParent = opts.railRoot?.parentElement;
    if (
      opts.railRoot && railParent
      && (opts.railRoot.dataset['slot'] || opts.railRoot.getAttribute('slot')) === 'rail'
      && opts.railRoot.dataset['side'] !== 'end'
    ) {
      if (useRail) { if (railParent.getAttribute('data-has-rail-start') === null) railParent.setAttribute('data-has-rail-start', ''); }
      else railParent.removeAttribute('data-has-rail-start');
    }

    if (modeChanged || expandedChanged) {
      clearRailSlide();
      for (const h of handles) syncTooltipState(h.tooltip, nextMode, nextExpanded);
      syncAux(sPop, settings.tooltip, nextMode);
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
            const wrap = makeEl(doc, 'div', '', 'rail-slide-veil');
            const veil = doc.createElement('div');
            hideAria(wrap);
            wrap.inert = true;
            wrap.style.inlineSize = `${deltaW}px`;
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

    syncData(bar, 'navMode', nextMode);
    syncData(bar, 'kbOpen', kbAttr);
    syncData(root, 'kbOpen', kbAttr);
    const collapseIcons = kbOpen && nextMode === 'bottom' && vw < RAIL_BREAKPOINT_PX;
    const collapseChanged = collapseIcons !== currentCollapseIcons;
    currentCollapseIcons = collapseIcons;
    syncData(nav, 'kbHidden', collapseIcons ? 'true' : 'false');
    if (collapseIcons && editing) cancelDragRef?.();
    if (modeChanged || expandedChanged || collapseChanged) {
      dirtyDropRef?.();
      cancelDragRef?.();
    }
    if (modeChanged) closeOverlaysRef?.();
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
      focusQuiet(
        ordered.find((b) => b.dataset['active'] === 'true' && !b.disabled && !b.hidden && !b.inert)
        ?? ordered.find((b) => !b.disabled && !b.hidden && !b.inert),
      );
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
  const bindAuxPop = (
    button: HTMLButtonElement,
    tip: ImpTooltip,
    label: string,
    render: NonNullable<ChromeSlotContribution['renderPopover']>,
    signal: AbortSignal,
  ): SlotAuxPopoverHandle =>
    attachSlotAuxPopover({
      container: nav,
      button,
      label,
      render,
      getPlacement: () => (modeNow() === 'rail' ? 'end-start' : 'top'),
      signal,
      onOpenChange: (open) => { setTooltipSuppressed(tip, open || (modeNow() === 'rail' && expandedNow())); },
    });

  const buildNavSlot = (slot: NavRenderSpec): MountedNavSlotEntry => {
    const slotAc = new AbortController();
    const slotLabelText = (slot.label?.trim() || slot.ariaLabel.trim()) || slot.id;

    if (slot.mountWidget) {
      const host = doc.createElement('div');
      host.className = 'imp-wb-slot-host';
      host.dataset['slotHost'] = slot.id;
      host.dataset['plugin'] = slot.plugin;
      host.dataset['icon'] = slot.icon;
      if (slot.isPage) host.dataset['navPage'] = 'true';
      if (slot.navWidget) host.dataset['navWidget'] = slot.navWidget;

      // Zero-shift declarative fallback button shown only until the widget attaches its own button.
      const fallbackBtn = makeEl(doc, 'button', 'imp-wb-icon-btn');
      fallbackBtn.type = 'button';
      Object.assign(fallbackBtn.dataset, {
        slotId: slot.id,
        plugin: slot.plugin,
        icon: slot.icon,
        navFallback: 'true',
        ...(slot.navWidget ? { navWidget: slot.navWidget } : {}),
      });
      setAria(fallbackBtn, slot.ariaLabel);
      fallbackBtn.append(makeIcon(doc, slot.icon));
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
          syncData(btn, 'slotId', slot.id);
          syncData(btn, 'plugin', slot.plugin);
          if (slot.navWidget) syncData(btn, 'navWidget', slot.navWidget);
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
          syncData(btn, 'active', activeAttr);
          if (btn.inert !== currentCollapseIcons) btn.inert = currentCollapseIcons;
          syncOptAttr(btn, 'aria-current', isActive ? 'page' : '');
          if (labelEl.parentNode !== btn) btn.append(labelEl);
        }
        syncData(host, 'active', activeAttr);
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

      const touchMask = (node: Node): number => {
        if (node === labelEl) return 1;
        if (node.nodeType !== 1) return 0;
        const el = node as Element, tag = el.tagName;
        if (tag === 'BUTTON') return 1;
        if (tag === 'IMP-TOOLTIP' || tag === 'IMP-POPOVER') return 2 | (el.querySelector?.('button') ? 1 : 0);
        if (!el.firstElementChild || typeof el.querySelector !== 'function') return 0;
        return (el.querySelector('button') ? 1 : 0) | (el.querySelector('imp-tooltip, imp-popover') ? 2 : 0);
      };

      const stopActive = effect(() => syncSlotDom(false));
      let obs: MutationObserver | null = null;
      if (typeof MutationObserver === 'function') {
        obs = new MutationObserver((records) => {
          untrack(() => {
            let m = lastBtn && (!lastBtn.isConnected || labelEl.parentNode !== lastBtn) ? 1 : 0;
            for (const r of records) {
              if (r.type === 'childList') {
                if ((m & 3) === 3) continue;
                for (let i = 0; i < r.addedNodes.length; i += 1) m |= touchMask(r.addedNodes[i]!);
                for (let i = 0; i < r.removedNodes.length; i += 1) m |= touchMask(r.removedNodes[i]!) & 1;
              } else if (r.type === 'attributes') {
                if (r.target === lastBtn) m |= 8;
                else if (r.target.nodeType === 1 && (r.target as Element).tagName === 'IMP-TOOLTIP' && (r.target as Element).getAttribute('disabled') === null) m |= 4;
              }
            }
            const fl = Boolean((m & 2) || ((m & 4) && expandedNow()));
            if (m & 9) syncSlotDom(fl);
            else if (fl) {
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

    const btn = makeEl(doc, 'button', 'imp-wb-icon-btn');
    btn.type = 'button';
    btn.id = `imp-wb-nav-${slot.id.replace(/[^a-z0-9_-]/gi, '-')}`;
    Object.assign(btn.dataset, {
      slotId: slot.id,
      plugin: slot.plugin,
      icon: slot.icon,
      ...(slot.isPage ? { navPage: 'true' } : {}),
      ...(slot.navWidget ? { navWidget: slot.navWidget } : {}),
    });
    setAria(btn, slot.ariaLabel);
    btn.inert = currentCollapseIcons;
    const { wrap, icon, badge, secondaryBadge } = makeIconWrap(doc, slot.icon);
    const pip = makePip(doc);
    btn.append(wrap, pip, makeNavLabel(doc, slotLabelText));

    const tip = makeTooltip(doc, btn.id, slot.ariaLabel);
    syncTooltipState(tip, modeNow(), expandedNow());

    const auxPop = slot.renderPopover
      ? bindAuxPop(btn, tip, slot.ariaLabel, slot.renderPopover, slotAc.signal)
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

    const vis: ChromeSlotVisual = { sprite: null, gauge: null };
    let lastDisabled: boolean | null = null;
    let slotSawLiveBadge = false;
    const stopSlot = effect(() => {
      const ind = slot.indicator?.value ?? null;
      const hasGauge = ind !== null && ind.gauge !== undefined;
      const unread = slot.getUnread?.() ?? null;
      const badgesSettled = opts.badgeCache?.settled ? opts.badgeCache.settled.value : true;
      const hasLiveSignal = Boolean(
        badgesSettled
        || hasGauge
        || (ind && ((ind.count ?? 0) > 0 || (ind.secondary?.count ?? 0) > 0))
        || (unread && ((unread.count ?? 0) > 0 || (unread.mentions ?? 0) > 0 || (unread.waiting ?? 0) > 0)),
      );
      if (hasLiveSignal) slotSawLiveBadge = true;
      const isDisabled = slot.disabled?.value ?? false;
      const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
      const activeAttr = isActive ? 'true' : 'false';
      if (btn.disabled !== isDisabled) {
        btn.disabled = isDisabled;
        if (isDisabled) auxPop?.close(false);
      }
      syncData(btn, 'active', activeAttr);
      syncOptAttr(btn, 'aria-current', isActive ? 'page' : '');

      const {
        count: unreadCount,
        mentions: mentionCount,
        waiting: waitingCount,
        pip: showMentionPip,
      } = readUnreadCounts(unread, isActive);
      const hasUnreadDisplay = !ind && (unreadCount > 0 || mentionCount > 0 || waitingCount > 0 || showMentionPip);

      const baseLabel = (ind?.ariaLabel || slot.ariaLabel).trim() || slot.id;
      const label = hasUnreadDisplay
        ? formatUnreadAriaLabel(slot.ariaLabel, unreadCount, mentionCount, showMentionPip, waitingCount)
        : baseLabel;
      const tipText = hasUnreadDisplay ? label : (ind?.tooltip || label).trim();
      const hint = slot.isPage ? opts.pageChords?.value.get(slot.id) : undefined;
      syncOptAttr(btn, 'aria-label', label);
      syncOptAttr(tip, 'text', tipText);
      syncNavChordHint(btn, tip, hint, tipText, modeNow() === 'rail' && expandedNow());

      syncChromeSlotIcon(doc, wrap, badge, vis, ind, icon, btn);

      if (!slotSawLiveBadge) void seededBadgesRev.value;
      const seeded = !slotSawLiveBadge ? (seededBadges.get(slot.id) ?? null) : null;
      if (seeded) {
        const s = seeded.secondary;
        syncBadge(badge, seeded.text, seeded.tone, seeded.variant, seeded.kind ?? '', seeded.text !== '');
        syncBadge(secondaryBadge, s?.text ?? '', s?.tone ?? 'danger', s?.variant ?? 'solid', s?.kind ?? '', Boolean(s));
      } else {
        const attentionCount = mentionCount + waitingCount;
        const useUnread = !ind && (unreadCount > 0 || attentionCount > 0);
        const hasAttention = useUnread && attentionCount > 0;
        const plain = useUnread && !hasAttention && unreadCount > 0;
        const text = hasAttention ? formatNavBadgeCount(attentionCount)
          : plain ? formatNavBadgeCount(unreadCount)
            : (!useUnread && !hasGauge ? formatNavBadgeCount(ind?.count ?? 0, ind?.cap) : '');
        const tone: BadgeTone = hasAttention ? 'warn' : plain ? 'accent' : (ind?.tone ?? 'accent');
        const variant: 'solid' | 'soft' = plain ? 'soft' : 'solid';
        const kind: SeededBadgeKind | '' = hasAttention ? 'attention' : plain ? 'unread' : '';
        const sec = ind?.secondary;
        const secText = sec ? formatNavBadgeCount(sec.count, sec.cap ?? ind?.cap) : '';
        const secTone: BadgeTone = sec?.tone ?? 'danger';
        syncBadge(badge, text, tone, variant, kind, false);
        syncBadge(secondaryBadge, secText, secTone, 'solid', '', false);
        if (slotSawLiveBadge) {
          persistSeededBadge(
            slot.id,
            text || secText
              ? { ...mkCorner(text, tone, variant, kind), ...(secText ? { secondary: mkCorner(secText, secTone, 'solid') } : {}) }
              : null,
          );
        }
      }
      const noBadge = badge.hidden && secondaryBadge.hidden;
      syncDual(wrap, badge, secondaryBadge);
      if (noBadge && showMentionPip) syncPip(pip, 'diamond', 'warn');
      else if (noBadge && ind?.glyph) syncPip(pip, ind.glyph, ind.tone);
      else syncPip(pip);
      if (lastDisabled !== isDisabled) {
        lastDisabled = isDisabled;
        syncRoving();
      }
    });

    return {
      key: slot.key,
      id: slot.id,
      isPage: slot.isPage,
      cluster: slot.cluster,
      order: slot.order,
      rootEl: btn,
      tipEl: tip,
      getButton: () => btn,
      syncPlacement: (mode, expanded) => {
        syncTooltipState(tip, mode, expanded);
        syncAux(auxPop, tip, mode);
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

    const pickHover = (
      pg: WorkbenchPageDescriptor | undefined,
      hk: WorkbenchPageRuntimeHook | undefined,
    ): readonly [ChromeSlotContribution['renderPopover'] | undefined, string] => {
      if (hk?.renderPopover) return [hk.renderPopover, 'p'];
      const ax = resolvePageAuxView(pg, 'hover');
      const fn = ax && pg ? opts.renderPageAuxHover?.(pg) : undefined;
      return fn && ax ? [fn, `a:${ax.id}`] : [undefined, ''];
    };
    let nextSettingsLabel = 'Settings';
    let sPage: WorkbenchPageDescriptor | undefined;
    const pageIds = new Set<string>();
    for (const page of pages) {
      pageIds.add(page.id);
      if (page.id === SETTINGS_PAGE_ID) {
        nextSettingsLabel = page.ariaLabel || page.title || 'Settings';
        sPage = page;
      }
    }

    const mkSettingsSpec = (
      plugin = 'workbench',
      cluster: 'primary' | 'actions' = 'actions',
      order = 100,
      icon = 'settings',
      title = 'Settings',
      ariaLabel = 'Settings',
    ): NavRenderSpec => ({
      key: `builtin:${SETTINGS_PAGE_ID}`, id: SETTINGS_PAGE_ID, plugin, isPage: true,
      cluster, order, icon, title, label: title, ariaLabel,
      action: { kind: 'view', viewId: SETTINGS_PAGE_ID },
    });

    const toPageSpec = (page: WorkbenchPageDescriptor): NavRenderSpec => {
      if (page.id === SETTINGS_PAGE_ID) {
        return mkSettingsSpec(
          page.plugin, page.nav === 'primary' ? 'primary' : 'actions', page.navOrder,
          page.icon || 'settings', page.title || 'Settings', nextSettingsLabel,
        );
      }
      const hook = hooks?.get(page.id);
      const mountWidget =
        page.navWidget && opts.resolveNavWidget
          ? opts.resolveNavWidget(page.navWidget, page)
          : undefined;
      const [renderPopover, popTag] = pickHover(mountWidget ? undefined : page, hook);
      const widgetTag = mountWidget ? `w:${page.navWidget}` : 'd';
      const hookTag = `${hook?.indicator ? 'i' : ''}${hook?.unread ? 'u' : ''}${popTag}`;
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
          const fromHook = hook?.unread?.value as WorkbenchPageUnreadState | undefined;
          const fromEvent = opts.pageUnread?.value.get(page.id);
          if (!fromHook && !fromEvent) return null;
          if (fromHook && (!fromEvent || fromHook.count > 0 || (fromHook.mentions ?? 0) > 0 || (fromHook.waiting ?? 0) > 0)) {
            return fromEvent?.mentionPip ? { ...fromHook, mentionPip: true } : fromHook;
          }
          return fromEvent ?? null;
        },
        ...(renderPopover !== undefined ? { renderPopover } : {}),
        ...(mountWidget !== undefined ? { mountWidget } : {}),
      };
    };

    const byOrder = (a: NavRenderSpec, b: NavRenderSpec): number =>
      a.order - b.order || a.id.localeCompare(b.id);

    const orderedSpecs: NavRenderSpec[] = [];
    if (opts.pages === undefined) {
      orderedSpecs.push(mkSettingsSpec());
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
      const [sFn, wKey] = hasSettings ? pickHover(sPage, hooks?.get(SETTINGS_PAGE_ID)) : [undefined, ''];
      if (wKey !== sKey) {
        clearSAux();
        if (sFn) {
          sAc = new AbortController();
          sPop = bindAuxPop(settings.button, settings.tooltip, nextSettingsLabel, sFn, sAc.signal);
          sKey = wKey;
        }
      }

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

      for (const [h, show] of [[settings, settingsVisible], [customize, wantCustomize]] as const) {
        if (!show && h.button.parentNode === nav) {
          h.button.remove();
          h.tooltip.remove();
        } else if (show && h.tooltip.parentNode !== nav) {
          syncTooltipState(h.tooltip, modeNow(), expandedNow());
          if (h === customize) h.button.inert = currentCollapseIcons;
          nav.append(h.tooltip);
        }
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
      // Append newly created slot tooltips only after their anchor buttons are connected so
      // `imp-tooltip`'s `connectedCallback` binds cleanly even when added to a collapsed rail.
      for (const m of allMountedSlots()) {
        if (m.tipEl && m.tipEl.parentNode !== nav) nav.append(m.tipEl);
      }

      const prevOv = overflowSpecs.peek();
      const sameOv = prevOv.length === split.overflow.length
        && prevOv.every((s, i) => s.key === split.overflow[i]!.key);
      if (!sameOv) overflowSpecs.value = Object.freeze([...split.overflow]);
      dirtyDropRef?.();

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
        if (target && doc.activeElement !== target) focusQuiet(target);
      }
    });
  };

  const stopOverflow = effect(() => {
    const ov = overflowSpecs.value;
    const btn = customize.button;
    const badge = customize.badge;
    const pip = customize.pip;
    const setChrome = (ic: string, hasOv: boolean, cnt: string, act: boolean, text: string, label: string): void => {
      if (customize.icon.name !== ic) customize.icon.name = ic;
      syncData(btn, 'icon', ic);
      syncData(btn, 'overflow', hasOv ? 'true' : 'false');
      syncData(btn, 'overflowCount', cnt);
      syncData(btn, 'active', act ? 'true' : 'false');
      if (customize.labelEl.textContent !== text) customize.labelEl.textContent = text;
      syncOptAttr(btn, 'aria-label', label);
      syncOptAttr(customize.tooltip, 'text', label);
    };
    const clearMore = (): void => { syncBadge(badge, ''); syncBadge(customize.secondaryBadge, ''); syncData(customize.wrap, 'dualBadge', ''); };
    if (!ov.length) {
      clearMore();
      syncPip(pip);
      setChrome('sliders', false, '0', false, 'Customize', 'Customize navigation');
      return;
    }
    const activeView = opts.view.value, restartCount = opts.pendingRestartCount.value;
    let anyActive = false, totalCount = 0, totalMentions = 0, totalWaiting = 0, hasIndCount = false;
    let badgeTone: BadgeTone = 'neutral', pipGlyph = '', pipTone: BadgeTone = 'neutral';
    for (const spec of ov) {
      if (spec.action.kind === 'view' && spec.action.viewId === activeView) anyActive = true;
      const att = readSpecAttention(spec, activeView, restartCount);
      totalCount += att.count; totalMentions += att.mentions; totalWaiting += att.waiting;
      if (att.count || att.mentions || att.waiting) {
        if (att.fromIndicator) hasIndCount = true;
        badgeTone = pickHigherTone(badgeTone, att.tone);
      }
      if (att.pipGlyph) {
        if (!pipGlyph || (TONE_RANK[att.tone] ?? 0) > (TONE_RANK[pipTone] ?? 0)) pipGlyph = att.pipGlyph;
        pipTone = pickHigherTone(pipTone, att.tone);
      }
    }
    const totalAttention = totalMentions + totalWaiting;
    let label = `More views (${ov.length}${anyActive ? ', active' : ''})`;
    if (totalAttention || totalCount) {
      const hasA = totalAttention > 0;
      syncBadge(
        badge,
        formatNavBadgeCount(hasA ? totalAttention : totalCount),
        hasA ? 'warn' : (hasIndCount ? badgeTone : 'accent'),
        hasA || hasIndCount ? 'solid' : 'soft',
        hasA ? 'attention' : (hasIndCount ? '' : 'unread'),
      );
      syncBadge(customize.secondaryBadge, '');
      syncData(customize.wrap, 'dualBadge', '');
      pip.hidden = true;
      label = hasIndCount && !hasA
        ? `${label} \u00b7 ${totalCount} item${totalCount === 1 ? '' : 's'}`
        : formatUnreadAriaLabel(label, totalCount, totalMentions, false, totalWaiting);
    } else {
      clearMore();
      syncPip(pip, pipGlyph, pipTone);
      if (pipGlyph) label = `${label} \u00b7 needs attention`;
    }
    setChrome('more-horizontal', true, String(ov.length), anyActive, 'More', label);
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

  const mountOverlayShell = async (
    kind: 'more' | 'customize',
    part: string,
    title: string,
    detent: number,
    anchor?: HTMLElement | null,
  ): Promise<{ readonly host: ImpSheet | ImpPopover; readonly isSheet: boolean; readonly signal: AbortSignal; readonly close: () => void } | null> => {
    cancelDragRef?.();
    opts.onWillOpenOverlay?.();
    closeOverlays();
    dismissNavAux();
    const seq = overlaySeq;
    const isSheet = readViewportWidth() <= MOBILE_OVERFLOW_MAX_PX;
    await Promise.all([
      import('@imp/components/row'),
      ...(isSheet ? [import('@imp/components/sheet')] : []),
    ]);
    if (opts.signal.aborted || seq !== overlaySeq || !doc.body) return null;
    const ovAc = new AbortController();
    let el: ImpSheet | ImpPopover;
    if (isSheet) {
      const sheet = doc.createElement('imp-sheet') as ImpSheet;
      Object.assign(sheet, { side: 'bottom' as const, title, detents: [detent], activeDetent: detent, modal: true, dismissible: true });
      el = sheet;
    } else {
      const pop = doc.createElement('imp-popover') as ImpPopover;
      Object.assign(pop, {
        className: 'imp-wb-nav-popover', trigger: 'manual' as const,
        placement: (modeNow() === 'rail' ? 'end-end' : 'top-end') as ImpPopover['placement'],
        anchor: anchor?.isConnected && !anchor.hidden ? anchor : (customizeMounted ? customize.button : nav),
      });
      pop.setAttribute('role', 'dialog');
      setAria(pop, title);
      el = pop;
    }
    el.dataset['part'] = part;
    if (isNavRtl()) el.setAttribute('dir', 'rtl');
    let closed = false;
    const teardown = (): void => {
      if (closed) return;
      closed = true;
      ovAc.abort();
      if (activeOverlayClose === close) {
        activeOverlayClose = activeOverlayKind = null;
        customize.button.setAttribute('aria-expanded', 'false');
      }
      el.remove();
    };
    const close = (): void => {
      if (closed) return;
      if (isSheet) (el as ImpSheet).close('programmatic'); else (el as ImpPopover).hide();
      teardown();
    };
    el.addEventListener('imp-close', teardown, { once: true, signal: ovAc.signal });
    activeOverlayClose = close;
    activeOverlayKind = kind;
    customize.button.setAttribute('aria-expanded', 'true');
    return { host: el, isSheet, signal: ovAc.signal, close };
  };

  const openOverlayView = (close: () => void, viewId: string): void => {
    if (nav.dataset['dragging'] === 'true') return;
    cancelDragRef?.();
    close();
    opts.navigateView(viewId);
  };

  const openCustomize = async (anchor?: HTMLElement | null): Promise<boolean> => {
    if (!navLayout || opts.signal.aborted || !doc.body) return false;
    const shell = await mountOverlayShell('customize', 'nav-customize-overlay', 'Customize navigation', 0.85, anchor);
    if (!shell) return false;
    const sig = { signal: shell.signal };

    const panel = makeEl(doc, 'div', 'imp-wb-nav-panel');
    if (!shell.isSheet) {
      const head = makeEl(doc, 'div', 'imp-wb-nav-panel-head');
      const closeBtn = makeMiniIconBtn(doc, 'x', 'nav-close', 'Close');
      closeBtn.addEventListener('click', shell.close, sig);
      head.append(makeEl(doc, 'h2', 'imp-wb-nav-panel-title', undefined, 'Customize navigation'), closeBtn);
      panel.append(head);
    }

    const pinnedSec = makeNavSection(doc, 'nav-customize-pinned');
    const availSec = makeNavSection(doc, 'nav-customize-available');
    pinnedSec.list.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (!ev.altKey || ev.ctrlKey || ev.metaKey || ev.shiftKey || (ev.key !== 'ArrowUp' && ev.key !== 'ArrowDown')) return;
      const pid = ev.target instanceof HTMLElement ? ev.target.closest<HTMLElement>('[data-page-id]')?.dataset['pageId'] : undefined;
      if (!pid) return;
      ev.preventDefault(); ev.stopPropagation();
      navLayout.onStep(pid, ev.key === 'ArrowUp' ? -1 : 1);
    }, sig);

    const actions = makeEl(doc, 'div', 'imp-wb-nav-panel-actions');
    const resetBtn = makePanelBtn(doc, 'Reset to default', 'nav-reset', 'ghost');
    resetBtn.addEventListener('click', () => { navLayout.onReset(); }, sig);
    const editBtn = makePanelBtn(doc, 'Edit bar', 'nav-edit-bar');
    editBtn.addEventListener('click', () => { shell.close(); enterEditModeRef?.(); }, sig);
    const doneBtn = makePanelBtn(doc, 'Done', 'nav-done', 'primary');
    doneBtn.addEventListener('click', () => { cancelDragRef?.(); shell.close(); }, sig);
    actions.append(resetBtn, editBtn, doneBtn);
    panel.append(pinnedSec.sec, availSec.sec, actions);

    const stopRender = effect(() => {
      const curLayout = navLayout.layout.value;
      const resolved = resolveWorkbenchNav(opts.pages?.value ?? [], curLayout);
      const activeView = opts.view.value, chords = opts.pageChords?.value;
      const activeEl = doc.activeElement instanceof HTMLElement && panel.contains(doc.activeElement) ? doc.activeElement : null;
      const focusPid = activeEl?.closest<HTMLElement>('[data-page-id]')?.dataset['pageId'] ?? '';
      const focusAct = activeEl?.dataset['action'] ?? '';
      const mkAct = (ic: string, act: string, lbl: string, dis: boolean, fn: () => void, tip = lbl) => {
        const b = makeMiniIconBtn(doc, ic, act, lbl, tip);
        b.disabled = dis;
        b.addEventListener('click', fn, sig);
        return b;
      };

      pinnedSec.label.textContent = `Pinned (${resolved.pinned.length})`;
      pinnedSec.list.replaceChildren(...resolved.pinned.map((page, idx) => {
        const unpinLbl = `Unpin ${page.title} from nav`;
        return makePageRow(
          doc, page,
          [
            mkAct('chevron-up', 'nav-move-up', `Move ${page.title} up`, idx === 0, () => { navLayout.onStep(page.id, -1); }),
            mkAct('chevron-down', 'nav-move-down', `Move ${page.title} down`, idx === resolved.pinned.length - 1, () => { navLayout.onStep(page.id, 1); }),
            mkAct('pin-off', 'nav-unpin', unpinLbl, !resolved.canUnpin, () => { navLayout.onSetPinned(page.id, false); }, resolved.canUnpin ? unpinLbl : 'Keep at least one view pinned'),
          ],
          page.id === activeView, () => openOverlayView(shell.close, page.id), sig, 'sm', chords?.get(page.id)?.aria ?? '',
        );
      }));

      availSec.label.textContent = `Available (${resolved.unpinned.length})`;
      availSec.list.replaceChildren(...(resolved.unpinned.length
        ? resolved.unpinned.map((page) => makePageRow(
            doc, page,
            [mkAct('pin', 'nav-pin', `Pin ${page.title} to nav`, false, () => { navLayout.onSetPinned(page.id, true); })],
            page.id === activeView, () => openOverlayView(shell.close, page.id), sig, 'sm', chords?.get(page.id)?.aria ?? '',
          ))
        : [makeEl(doc, 'p', 'imp-wb-nav-empty', undefined, 'All views are pinned.')]));

      resetBtn.disabled = !resolved.customized && curLayout === null;
      if (focusPid) {
        const nextRow = panel.querySelector<HTMLElement>(`[data-page-id="${focusPid}"]`);
        focusQuiet(
          (focusAct ? nextRow?.querySelector<HTMLElement>(`[data-action="${focusAct}"]:not([disabled])`) : null)
          ?? nextRow?.querySelector<HTMLButtonElement>('button:not(:disabled)')
          ?? doneBtn,
        );
      }
      if (!shell.isSheet && shell.host.isConnected) (shell.host as ImpPopover).updatePosition();
    });
    shell.signal.addEventListener('abort', stopRender, { once: true });

    shell.host.append(panel);
    doc.body.append(shell.host);
    shell.host.show();
    return true;
  };

  const openMore = async (anchor?: HTMLElement | null): Promise<boolean> => {
    if (opts.signal.aborted || !doc.body || overflowSpecs.peek().length === 0) return false;
    const shell = await mountOverlayShell('more', 'nav-more-overlay', 'More views', 0.65, anchor);
    if (!shell) return false;
    const sig = { signal: shell.signal };

    const panel = makeEl(doc, 'div', 'imp-wb-nav-panel');
    const list = makeEl(doc, 'div', 'imp-wb-nav-list', 'nav-more-list');
    panel.append(list);
    if (navLayout) {
      const availSec = makeNavSection(doc, 'nav-more-available');
      const actions = makeEl(doc, 'div', 'imp-wb-nav-panel-actions');
      const custBtn = makePanelBtn(doc, 'Customize navigation', 'open-nav-customize', 'secondary');
      custBtn.addEventListener('click', () => { void openCustomize(customize.button); }, sig);
      actions.append(custBtn);
      panel.append(availSec.sec, actions);
      // Separate effect keeps unpinned row DOM stable across overflowed badge/indicator ticks.
      const stopAvail = effect(() => {
        const unpinned = resolveWorkbenchNav(opts.pages?.value ?? [], navLayout.layout.value).unpinned;
        const activeView = opts.view.value;
        const chords = opts.pageChords?.value;
        availSec.sec.hidden = unpinned.length === 0;
        availSec.label.textContent = `Available (${unpinned.length})`;
        availSec.list.replaceChildren(...unpinned.map((page) =>
          makePageRow(doc, page, [], page.id === activeView, () => openOverlayView(shell.close, page.id), sig, 'md', chords?.get(page.id)?.aria ?? ''),
        ));
        if (!shell.isSheet && shell.host.isConnected) (shell.host as ImpPopover).updatePosition();
      });
      shell.signal.addEventListener('abort', stopAvail, { once: true });
    }

    const stopRender = effect(() => {
      const ov = overflowSpecs.value;
      if (ov.length === 0) {
        queueMicrotask(shell.close);
        return;
      }
      const activeView = opts.view.value;
      const restartCount = opts.pendingRestartCount.value;
      const chords = opts.pageChords?.value;
      list.replaceChildren(...ov.map((spec) => {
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
        const ind = spec.indicator?.value ?? null;
        if (ind && ind.gauge !== undefined && !ind.sprite) {
          const lead = makeEl(doc, 'span');
          lead.dataset['slot'] = 'leading';
          syncChromeSlotIcon(doc, lead, null, { sprite: null, gauge: null }, ind);
          row.append(lead);
          if (ind.ariaLabel) setAria(row, ind.ariaLabel);
        } else {
          row.append(makeIcon(doc, spec.icon, 'md', 'leading'));
        }
        const att = readSpecAttention(spec, activeView, restartCount);
        const attTotal = att.mentions + att.waiting;
        if (attTotal || att.count || att.pipGlyph) {
          if (!att.fromIndicator) {
            setAria(row, formatUnreadAriaLabel(spec.title, att.count, att.mentions, att.pipGlyph === 'diamond', att.waiting));
          }
          const trail = attTotal
            ? makeBadgeEl(doc, 'warn', 'solid', formatNavBadgeCount(attTotal), 'attention')
            : makeBadgeEl(doc, att.tone, att.fromIndicator ? 'solid' : 'soft', att.count ? formatNavBadgeCount(att.count) : '!', att.fromIndicator ? '' : 'unread');
          trail.dataset['slot'] = 'trailing';
          row.append(trail);
        }
        row.addEventListener('imp-action', () => {
          if (spec.action.kind === 'view') openOverlayView(shell.close, spec.action.viewId);
          else {
            shell.close();
            void opts.dispatcher.dispatch(spec.action.commandId, undefined, { source: 'pointer', target: customize.button });
          }
        }, sig);
        return row;
      }));
    });
    shell.signal.addEventListener('abort', stopRender, { once: true });

    shell.host.append(panel);
    doc.body.append(shell.host);
    shell.host.show();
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
    const hasPt = Boolean(pt && (pt.x !== 0 || pt.y !== 0));
    const x = hasPt ? pt!.x : (rect ? (vertical ? (rtl ? rect.left : rect.right) : rect.left + rect.width / 2) : 0);
    const y = hasPt ? pt!.y : (rect ? rect.top : 0);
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
      setAria(menu, 'Navigation options');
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
  const toEl = (target: EventTarget | null): Element | null =>
    target instanceof HTMLElement
      ? target
      : (typeof Element === 'function' && target instanceof Element ? target : null);

  const isTouchEdge = (ev: { readonly pointerType: string; readonly clientX: number }): boolean =>
    ev.pointerType === 'touch' && isInNavOsEdge(ev.clientX, doc.defaultView?.visualViewport?.width ?? readViewportWidth());

  const findPageItemForTarget = (target: EventTarget | null): VisibleNavItem | null => {
    const el = toEl(target);
    if (!el || el.closest?.('imp-popover, imp-tooltip, [popover]') || customize.button.contains(el)) return null;
    for (const item of visibleItems) {
      if (item.isPage && item.rootEl.contains(el)) return item;
    }
    return null;
  };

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

  const armClickSuppress = (touch = false): void => {
    if (touch) suppressTouchCtxUntil = Date.now() + TOUCH_CTX_SUPPRESS_MS;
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

  const say = (msg: string): void => { if (doc.body) announce(msg, 'polite', doc); };

  const exitEditMode = (): void => {
    if (!editing) return;
    editing = false;
    editEscAc?.abort();
    editEscAc = null;
    delete nav.dataset['editing'];
    syncNavTouch();
  };
  cancelDragRef = exitEditMode;

  const enterEditMode = (): void => {
    if (!navLayout || editing || currentCollapseIcons || opts.signal.aborted) return;
    editing = true;
    nav.dataset['editing'] = 'true';
    syncNavTouch();
    const escAc = (editEscAc = new AbortController());
    const dismiss = (): void => { cancelDragRef?.(); };
    doc.addEventListener?.('keydown', (ev: KeyboardEvent) => {
      if (ev.key !== 'Escape' || ev.defaultPrevented || ev.isComposing || nav.dataset['dragging'] === 'true' || hasOpenOverlay(doc)) return;
      ev.preventDefault(); ev.stopPropagation(); dismiss();
    }, { capture: true, signal: escAc.signal });
    doc.addEventListener?.('pointerdown', (ev: PointerEvent) => {
      if (nav.dataset['dragging'] === 'true' || hasOpenOverlay(doc)) return;
      const el = toEl(ev.target);
      if (el?.closest?.('[data-imp-preserve-overlays]')) return;
      if (!ev.isPrimary || ev.button > 0 || (ev.pointerType === 'mouse' && ev.button !== 0) || isTouchEdge(ev) || !findPageItemForTarget(el)) dismiss();
    }, { capture: true, passive: true, signal: escAc.signal });
    doc.defaultView?.addEventListener('blur', dismiss, { passive: true, signal: escAc.signal });
    doc.addEventListener?.('visibilitychange', () => { if (doc.hidden) dismiss(); }, { passive: true, signal: escAc.signal });
    say('Editing navigation. Drag to reorder, pull off bar and hold to remove. Release or press Escape to finish.');
  };
  enterEditModeRef = enterEditMode;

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
        if (btn && doc.activeElement !== btn) focusQuiet(btn);
        say(idx >= 0 ? `Moved ${prevLbl} to position ${idx + 1}` : `Moved ${prevLbl} into More`);
      }
    }, { signal: opts.signal });

    nav.addEventListener('pointerdown', () => {
      clearClickSuppress();
    }, { capture: true, passive: true, signal: opts.signal });

    nav.addEventListener('click', (ev: MouseEvent) => {
      exitEditMode();
      if (suppressNextClick && ev.detail !== 0) {
        clearClickSuppress();
        ev.preventDefault();
        ev.stopImmediatePropagation();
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
        exitEditMode();
        ev.preventDefault();
      }
    }, { signal: opts.signal });

    if (nav.style && typeof nav.getBoundingClientRect === 'function') {
      interface SlotBox extends NavSlotBox {
        readonly item: VisibleNavItem;
        readonly size: number;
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
        readonly rtl: boolean;
        readonly touch: boolean;
        readonly allowRemove: boolean;
        readonly canUnpin: boolean;
        readonly boxes: readonly SlotBox[];
        readonly fromIdx: number;
        readonly barRect: NavOffBarRect;
        readonly lockOffset: number;
        readonly lockX: number;
        readonly lockY: number;
        readonly minDelta: number;
        readonly maxDelta: number;
        readonly title: string;
        readonly iconName: string;
        readonly escAc: AbortController;
        toIdx: number;
        delta: number;
        detached: boolean;
        inZone: boolean;
        armed: boolean;
        protSaid: boolean;
        timer: ReturnType<typeof setTimeout> | null;
        ghost: HTMLElement | null;
        cue: HTMLElement | null;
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

      const stopTimer = (d: ActiveDrag): void => {
        if (d.timer !== null) { clearTimeout(d.timer); d.timer = null; }
      };

      const dropGhost = (d: ActiveDrag): void => {
        const g = d.ghost;
        d.ghost = d.cue = null;
        if (!g) return;
        try { if (g.matches(':popover-open')) g.hidePopover?.(); } catch { /* noop */ }
        g.remove();
      };

      const resetDragStyles = (boxes: readonly SlotBox[], skipEl?: HTMLElement): void => {
        delete nav.dataset['dragging'];
        delete nav.dataset['dragRemove'];
        const toRestore: HTMLElement[] = [];
        for (const b of boxes) {
          const el = b.item.rootEl;
          for (const k of ['dragging', 'dragShift', 'dragDetached', 'removeArmed']) delete el.dataset[k];
          if (el === skipEl) continue;
          el.style.transition = 'none';
          el.style.transform = '';
          toRestore.push(el);
        }
        const raf = doc.defaultView?.requestAnimationFrame;
        const clear = (): void => { for (const el of toRestore) if (el.style.transition === 'none') el.style.transition = ''; };
        // Double rAF holds transition:none across the current frame's style+paint step.
        if (typeof raf === 'function') raf(() => raf(clear)); else clear();
      };

      const measureBoxes = (items: readonly VisibleNavItem[], vertical: boolean): SlotBox[] =>
        items.map((item) => {
          const r = item.rootEl.getBoundingClientRect();
          const start = vertical ? r.top : r.left;
          const end = vertical ? r.bottom : r.right;
          return { item, start, end, size: end - start, center: (start + end) * 0.5 };
        });

      const isRtlBoxes = (vertical: boolean, boxes: readonly SlotBox[]): boolean =>
        !vertical && (boxes.length > 1 ? boxes[1]!.center < boxes[0]!.center : isNavRtl());

      const cancelDrag = (): void => {
        if (pending && !pending.ignored) {
          if (pending.longPressed) armClickSuppress(true);
          pending.ignored = true;
          pending.ac.abort();
        }
        const d = activeDrag;
        if (d) {
          activeDrag = null;
          stopTimer(d);
          dropGhost(d);
          d.escAc.abort();
          resetDragStyles(d.boxes);
          armClickSuppress();
        }
        exitEditMode();
      };
      cancelDragRef = cancelDrag;

      const getGhost = (d: ActiveDrag): HTMLElement | null => {
        if (d.ghost || !doc.body) return d.ghost;
        const g = makeEl(doc, 'div', 'imp-wb-nav-drag-ghost', 'nav-drag-preview');
        Object.assign(g.dataset, { dragging: 'true', hud: 'true' });
        g.setAttribute('popover', 'manual');
        hideAria(g);
        g.inert = true;
        const cue = makeEl(doc, 'span', 'imp-wb-nav-drag-cue', 'nav-remove-cue');
        cue.append(makeIcon(doc, 'pin-off', 'sm'), doc.createElement('span'));
        cue.hidden = true;
        g.append(makeIcon(doc, d.iconName, 'sm'), makeEl(doc, 'span', 'imp-wb-nav-drag-label', undefined, d.title), cue);
        d.ghost = g; d.cue = cue;
        doc.body.appendChild(g);
        try { g.showPopover?.(); } catch { /* noop */ }
        return g;
      };

      const setCue = (d: ActiveDrag, state: string, icon?: string, text?: string): void => {
        syncData(nav, 'dragRemove', state);
        const g = state ? getGhost(d) : d.ghost;
        if (g) syncData(g, 'removeState', state);
        if (d.cue) {
          d.cue.hidden = !(icon && text);
          if (icon && text) {
            (d.cue.firstChild as ImpIcon).name = icon;
            (d.cue.lastChild as HTMLElement).textContent = text;
          }
        }
      };

      const shiftNeighbors = (d: ActiveDrag, collapseGap: boolean): void => {
        const fromBox = d.boxes[d.fromIdx]!;
        const span = d.boxes.length > 1 ? Math.abs(d.boxes[1]!.center - d.boxes[0]!.center) : fromBox.size;
        const sgn = isRtlBoxes(d.vertical, d.boxes) ? -1 : 1;
        for (let i = 0; i < d.boxes.length; i += 1) {
          if (i === d.fromIdx) continue;
          const shift = collapseGap
            ? (i > d.fromIdx ? -span * sgn : 0)
            : d.fromIdx < d.toIdx && i > d.fromIdx && i <= d.toIdx ? -span * sgn
            : d.fromIdx > d.toIdx && i >= d.toIdx && i < d.fromIdx ? span * sgn
            : 0;
          d.boxes[i]!.item.rootEl.style.transform = shift === 0 ? '' : fmtTf(d.vertical, shift);
        }
      };

      const clamp = (v: number, lo: number, hi: number): number => Math.max(lo, Math.min(hi, v));

      const applyDragFrame = (d: ActiveDrag, rawDelta: number, cx: number, cy: number): void => {
        const fromBox = d.boxes[d.fromIdx]!;
        const fromEl = fromBox.item.rootEl;
        const offDist = d.allowRemove ? computeNavOffBarDistance({ vertical: d.vertical, rtl: d.rtl, barRect: d.barRect, clientX: cx, clientY: cy }) : 0;
        const nextZone = d.allowRemove && nextNavRemoveZone(d.inZone, offDist);
        if (nextZone && !d.inZone) {
          d.inZone = true;
          if (!d.canUnpin) {
            setCue(d, 'protected', 'lock', 'Keep 1');
            hapticTick('selection');
            if (!d.protSaid) { d.protSaid = true; say('Keep at least one view pinned in navigation.'); }
          } else {
            setCue(d, 'holding', 'pin-off', 'Hold to remove');
            stopTimer(d);
            d.timer = setTimeout(() => {
              d.timer = null;
              if (activeDrag !== d || !d.inZone || d.armed) return;
              d.armed = true;
              fromEl.dataset['removeArmed'] = 'true';
              setCue(d, 'armed', 'pin-off', 'Remove');
              shiftNeighbors(d, true);
              hapticTick('threshold');
              say(`Release to remove ${d.title} from navigation`);
            }, NAV_REMOVE_HOLD_MS);
          }
        } else if (!nextZone && d.inZone) {
          stopTimer(d);
          const wasArmed = d.armed;
          d.armed = false; d.inZone = false;
          delete fromEl.dataset['removeArmed'];
          setCue(d, '');
          if (wasArmed) say('Removal cancelled');
        }

        if (d.allowRemove && (nextZone || offDist >= NAV_DETACH_PREVIEW_PX)) {
          if (!d.detached) {
            d.detached = true;
            fromEl.dataset['dragDetached'] = 'true';
            fromEl.style.transform = '';
          }
          const g = getGhost(d);
          if (g) {
            const vw = doc.documentElement?.clientWidth || readViewportWidth() || 375;
            const vh = doc.documentElement?.clientHeight || doc.defaultView?.innerHeight || 812;
            const gw = g.offsetWidth || 140, gh = g.offsetHeight || 36;
            const tx = clamp(Math.round(cx - gw * 0.5), 8, Math.max(8, vw - gw - 8));
            const ty = clamp(Math.round(cy - (d.touch ? 48 : gh * 0.5)), 8, Math.max(8, vh - gh - 8));
            g.style.transform = `translate3d(${d.rtl ? -(vw - tx - gw) : tx}px, ${ty}px, 0)`;
          }
        } else if (d.detached) {
          d.detached = false;
          delete fromEl.dataset['dragDetached'];
          dropGhost(d);
        }

        if (d.armed) { shiftNeighbors(d, true); return; }
        if (d.inZone) { d.toIdx = d.fromIdx; d.delta = 0; shiftNeighbors(d, false); return; }

        const delta = clamp(rawDelta, d.minDelta, d.maxDelta);
        d.delta = delta;
        const nextTo = resolveNavDropSlot(d.boxes, fromBox.center + delta, isRtlBoxes(d.vertical, d.boxes), d.fromIdx).index;
        if (nextTo !== d.toIdx) { d.toIdx = nextTo; hapticTick('selection'); }
        if (!d.detached) fromEl.style.transform = fmtTf(d.vertical, delta);
        shiftNeighbors(d, false);
      };

      const startDrag = (p: PendingDrag, dx: number, dy: number): boolean => {
        const vertical = modeNow() === 'rail';
        const rtl = isNavRtl();
        const offX = p.lastX - p.downX, offY = p.lastY - p.downY;
        if (!canStartNavDragOff({ vertical, editing, pointerType: p.pointerType, offX, offY, rtl })) return false;
        const pageItems = visibleItems.filter((it) => it.isPage);
        const fromIdx = pageItems.findIndex((it) => it.id === p.item.id);
        const allowRemove = vertical || editing;
        if (fromIdx < 0 || (!allowRemove && pageItems.length < 2)) return false;
        clearDropSpring();
        const boxes = measureBoxes(pageItems, vertical);
        const fromBox = boxes[fromIdx]!;
        const barRect = (vertical && opts.railRoot ? opts.railRoot : nav).getBoundingClientRect();
        const canUnpin = opts.pages ? resolveWorkbenchNav(opts.pages.peek(), navLayout.layout.peek()).canUnpin : pageItems.length > 1;
        const btn = p.item.getButton();
        const title = btn?.querySelector('.imp-wb-nav-label')?.textContent?.trim() || btn?.getAttribute('aria-label')?.trim() || p.item.id;
        let minStart = fromBox.start, maxEnd = fromBox.end;
        for (const b of boxes) { if (b.start < minStart) minStart = b.start; if (b.end > maxEnd) maxEnd = b.end; }
        closeContextMenu();
        dismissNavAux();
        nav.dataset['dragging'] = 'true';
        for (let i = 0; i < boxes.length; i += 1) {
          boxes[i]!.item.rootEl.dataset[i === fromIdx ? 'dragging' : 'dragShift'] = 'true';
        }
        const escAc = new AbortController();
        doc.addEventListener('keydown', (ev: KeyboardEvent) => {
          if (ev.key !== 'Escape') return;
          ev.preventDefault(); ev.stopImmediatePropagation(); cancelDrag();
        }, { capture: true, signal: escAc.signal });
        doc.defaultView?.addEventListener('blur', cancelDrag, { passive: true, signal: escAc.signal });
        doc.addEventListener('visibilitychange', () => { if (doc.hidden) cancelDrag(); }, { passive: true, signal: escAc.signal });
        const lockX = p.lastX - dx, lockY = p.lastY - dy;
        const lockOffset = vertical ? lockY - p.downY : lockX - p.downX;
        activeDrag = {
          vertical, rtl, touch: p.pointerType === 'touch', allowRemove, canUnpin, boxes, fromIdx, barRect,
          lockOffset, lockX, lockY,
          minDelta: minStart - fromBox.start, maxDelta: maxEnd - fromBox.end,
          title, iconName: btn?.dataset['icon'] || p.item.rootEl.dataset['icon'] || 'file', escAc,
          toIdx: fromIdx, delta: 0, detached: false, inZone: false, armed: false, protSaid: false,
          timer: null, ghost: null, cue: null,
        };
        stepDrag(activeDrag, dx, dy);
        return true;
      };

      const stepDrag = (d: ActiveDrag, dx: number, dy: number): void => {
        applyDragFrame(d, d.lockOffset + (d.vertical ? dy : dx), d.lockX + dx, d.lockY + dy);
      };

      // Seed mode-aware touch-action before attachDrag('sortable'): none on horizontal bar, pan-y on idle rail.
      syncNavTouch();
      attachDrag(nav, {
        signal: opts.signal,
        role: 'sortable',
        axis: 'both',
        canStart: (ev) => {
          clearPending();
          if (isTouchEdge(ev)) return false;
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
            if ((me as PointerEvent).pointerId !== p.pointerId || activeDrag) return;
            if (p.longPressed || editing) armClickSuppress(p.longPressed);
            clearPending();
            exitEditMode();
          };
          ptrTarget.addEventListener('pointerup', endP, { passive: true, signal: pac.signal });
          ptrTarget.addEventListener('pointercancel', endP, { passive: true, signal: pac.signal });
          return true;
        },
        onFrame: (f) => {
          const p = pending;
          if (f.phase === 'start' || f.phase === 'move') {
            if (!p || p.ignored || !p.touchArmed) {
              if (p && !p.ignored) {
                p.ignored = true;
                try { if (nav.hasPointerCapture?.(p.pointerId)) nav.releasePointerCapture(p.pointerId); } catch { /* noop */ }
              }
              return;
            }
            if (activeDrag) stepDrag(activeDrag, f.dx, f.dy);
            else startDrag(p, f.dx, f.dy);
            return;
          }
          if (f.phase === 'cancel') { cancelDrag(); clearPending(); return; }
          const d = activeDrag;
          if (!d) { clearPending(); exitEditMode(); return; }
          stepDrag(d, f.dx, f.dy);
          const shouldRemove = d.armed && d.canUnpin;
          const wasOff = d.inZone;
          stopTimer(d);
          dropGhost(d);
          activeDrag = null;
          d.escAc.abort();
          clearPending();
          armClickSuppress(d.touch);
          exitEditMode();
          const fromBox = d.boxes[d.fromIdx]!;
          if (shouldRemove) {
            resetDragStyles(d.boxes);
            if (navLayout.onSetPinned(fromBox.item.id, false)) say(`Removed ${d.title} from navigation. Undo available.`);
            return;
          }
          const toBox = d.boxes[d.toIdx]!;
          let committed = false;
          if (!wasOff && d.toIdx !== d.fromIdx) {
            const nextOrder = d.boxes.map((b) => b.item.id);
            nextOrder.splice(d.fromIdx, 1);
            nextOrder.splice(d.toIdx, 0, fromBox.item.id);
            committed = navLayout.onReorder(nextOrder);
          }
          const targetStart = committed ? toBox.start : fromBox.start;
          const residual = wasOff ? 0 : (fromBox.start + d.delta) - targetStart;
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
            void sp.retarget(0, { durationMs: PANE_ENTER_MS }).then(() => { if (dropSpring === sp) clearDropSpring(); });
          }
        },
      });

      attachLongPress(nav, {
        signal: opts.signal,
        delayMs: NAV_LONG_PRESS_MS,
        onLongPress: (ev) => {
          if (ev.pointerType !== 'touch' || !pending || pending.ignored || isTouchEdge(ev)) return;
          pending.touchArmed = true;
          pending.longPressed = true;
          ev.lockScroll(pending.ac.signal);
          armClickSuppress(true);
          hapticTick('threshold');
          enterEditMode();
        },
      });

      let activeDropCancel: (() => void) | null = null;
      beginDropImpl = (pageId, sig) => {
        if (opts.signal.aborted || sig?.aborted || currentCollapseIcons) return null;
        activeDropCancel?.();
        const id = pageId.trim().toLowerCase();
        const sac = new AbortController();
        const ind = makeEl(doc, 'span', 'imp-wb-nav-drop-ind', 'nav-drop-indicator');
        ind.dataset['dragging'] = 'true';
        hideAria(ind);
        let done = false, lastKey = '';
        const readSnap = () => {
          const mode = modeNow(), v = mode === 'rail';
          const pane = v && opts.railRoot ? opts.railRoot : root;
          const pr = pane.getBoundingClientRect(), nr = nav.getBoundingClientRect();
          const boxes = measureBoxes(visibleItems.filter((it) => it.isPage), v);
          const ov = overflowSpecs.peek().filter((s) => s.isPage);
          const cr = ov.length && customizeMounted ? customize.button.getBoundingClientRect() : null;
          const pinned = [...boxes.map((b) => b.item.id), ...ov.map((s) => s.id)];
          return { mode, v, pane, pr, nr, boxes, cr, rtl: isRtlBoxes(v, boxes), from: pinned.indexOf(id), total: pinned.length, st: nav.scrollTop || 0, sh: nav.scrollHeight || nr.height };
        };
        let snap: ReturnType<typeof readSnap> | null = readSnap();
        const markDirty = (): void => { snap = null; ind.remove(); };
        dirtyDropRef = markDirty;
        const setState = (pane: HTMLElement | null, st: string): void => {
          for (const el of [nav, root, opts.railRoot]) {
            if (!el) continue;
            if (st && (el === nav || el === pane)) el.dataset['dropTarget'] = st;
            else delete el.dataset['dropTarget'];
          }
        };
        const cancel = (): void => {
          if (done) return;
          done = true;
          if (activeDropCancel === cancel) { activeDropCancel = null; dirtyDropRef = null; }
          sac.abort();
          ind.remove();
          delete customize.button.dataset['dropOver'];
          setState(null, '');
        };
        const evalAt = (x: number, y: number, paint: boolean): NavDropTarget | null => {
          if (done || currentCollapseIcons || !Number.isFinite(x) || !Number.isFinite(y)) {
            if (paint && !done) { ind.remove(); delete customize.button.dataset['dropOver']; setState(null, ''); }
            return null;
          }
          const s = (snap ??= readSnap());
          const { pr, nr, boxes, v, rtl, from, cr } = s;
          const over = nr.width > 0 && nr.height > 0 && x >= pr.left && x <= pr.right && y >= pr.top && y <= pr.bottom;
          if (!over) {
            if (paint) { lastKey = ''; ind.remove(); delete customize.button.dataset['dropOver']; setState(s.pane, 'ready'); }
            return null;
          }
          const coord = v ? y : x;
          const onMore = Boolean(cr && (v ? y >= cr.top : (rtl ? x <= cr.right : x >= cr.left)));
          const hit = onMore
            ? { slot: boxes.length, index: from >= 0 ? s.total - 1 : s.total }
            : resolveNavDropSlot(boxes, coord, rtl, from);
          const cap = mobileCap.peek();
          const overflow = onMore || (cap > 0 && hit.index >= cap - 1 - (visibleItems.length - boxes.length));
          if (paint) {
            const key = `${hit.slot}:${+onMore}`;
            if (!lastKey) { closeContextMenu(); dismissNavAux(); }
            if (key !== lastKey) { lastKey = key; hapticTick('selection'); }
            setState(s.pane, 'over');
            if (onMore) {
              customize.button.dataset['dropOver'] = 'true';
              ind.remove();
            } else {
              delete customize.button.dataset['dropOver'];
              const n = boxes.length, lead = (b: SlotBox) => (rtl ? b.end : b.start), trail = (b: SlotBox) => (rtl ? b.start : b.end);
              const edge = !n ? (v ? nr.top + 4 : (rtl ? nr.right : nr.left))
                : hit.slot === 0 ? lead(boxes[0]!) - (v ? 2 : 0)
                : hit.slot >= n ? trail(boxes[n - 1]!) + (v ? 2 : 0)
                : (trail(boxes[hit.slot - 1]!) + lead(boxes[hit.slot]!)) * 0.5;
              const max = Math.max(0, (v ? s.sh : nr.width) - 2);
              const pos = v ? clamp(edge - nr.top + s.st - 1, 0, max)
                : rtl ? clamp(edge - nr.right + 1, -max, 0)
                : clamp(edge - nr.left - 1, 0, max);
              ind.dataset['slot'] = String(hit.slot);
              ind.style.transform = fmtTf(v, pos);
              if (ind.parentNode !== nav) nav.append(ind);
            }
          }
          return { index: hit.index, slot: hit.slot, overflow, mode: s.mode };
        };
        activeDropCancel = cancel;
        nav.addEventListener('scroll', markDirty, { passive: true, signal: sac.signal });
        doc.defaultView?.addEventListener('resize', markDirty, { passive: true, signal: sac.signal });
        sig?.addEventListener('abort', cancel, { once: true, signal: sac.signal });
        setState(modeNow() === 'rail' && opts.railRoot ? opts.railRoot : root, 'ready');
        return {
          move: (x, y) => evalAt(x, y, true),
          drop: (x, y) => { const r = evalAt(x, y, false); cancel(); if (r) armClickSuppress(); return r; },
          cancel,
        };
      };

      opts.signal.addEventListener('abort', () => {
        activeDropCancel?.();
        cancelDrag();
        clearPending();
      }, { once: true });
    }
  }

  const stopSlots =
    opts.pages || opts.slots || navLayout
      ? effect(reconcileNav)
      : null;

  // iOS 27 WebKit can emit window.resize with the pre-rotation innerWidth and only fire
  // visualViewport.resize once innerWidth flips to the new orientation.
  const onResize = (): void => syncLayoutAndKb(opts.keyboardOpen.peek());
  const resizeOpts = { passive: true, signal: opts.signal } as const;
  doc.defaultView?.addEventListener('resize', onResize, resizeOpts);
  doc.defaultView?.visualViewport?.addEventListener?.('resize', onResize, resizeOpts);

  const stopSync = effect(() => {
    const v = opts.view.value;
    const restartCount = opts.pendingRestartCount.value;
    const kbOpen = opts.keyboardOpen.value;
    const desktopCollapsed = opts.railCollapsed?.value ?? false;
    const compactExpanded = opts.compactRailExpanded?.value ?? false;

    const onSettings = v === SETTINGS_PAGE_ID;
    settings.button.dataset['active'] = onSettings ? 'true' : 'false';
    syncOptAttr(settings.button, 'aria-current', onSettings ? 'page' : '');
    const settingsLabel = restartCount > 0 ? `${settingsBaseLabel} \u00b7 restart pending` : settingsBaseLabel;
    const settingsHint = opts.pageChords?.value.get(SETTINGS_PAGE_ID);
    setAria(settings.button, settingsLabel);
    settings.tooltip.setAttribute('text', settingsLabel);
    settings.pip.hidden = restartCount <= 0;
    settings.pip.dataset['tone'] = 'warn';

    syncLayoutAndKb(kbOpen, desktopCollapsed, compactExpanded);
    syncNavChordHint(settings.button, settings.tooltip, settingsHint, settingsLabel, modeNow() === 'rail' && expandedNow());
  }, { lane: 'P0' });

  opts.signal.addEventListener('abort', () => {
    clearRailSlide();
    clearDropSpring();
    clearClickSuppress();
    closeOverlays();
    exitEditMode();
    stopSync();
    stopSlots?.();
    stopOverflow();
    clearSAux();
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
    beginDrop: (pageId, sig) => beginDropImpl(pageId, sig),
    clearSeededBadges,
  };
}
