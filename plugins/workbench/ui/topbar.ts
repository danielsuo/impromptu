// workbench.topbar — Passive eyes-top strip: calm breadcrumb caption, <=2 icon-only status slots, always-visible refresh icon, and fixed feedback trigger.
import type { Dispatcher } from '@imp/core/dispatch';
import { type ReadonlySignal, effect, untrack } from '@imp/core/reactive';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import { createLogoMarkSvg } from './settings';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import '@imp/components/tooltip';
import type { ImpTooltip } from '@imp/components/tooltip';
import { FEEDBACK_BUTTON_ID, FEEDBACK_DIALOG_ID, attachFeedbackTriggerGuard, makeFeedbackBugIcon } from './feedback';

export type ChromeRegion = 'top-status' | 'bottom-nav' | 'bottom-actions';

export type ChromeIndicatorTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface ChromeSecondaryBadge {
  readonly tone: ChromeIndicatorTone;
  readonly count: number;
  readonly cap?: number;
}

export interface ChromeIndicator {
  readonly tone: ChromeIndicatorTone;
  readonly glyph?: 'dot' | 'triangle' | 'ring';
  readonly count?: number;
  readonly cap?: number;
  /** Optional secondary count badge anchored at the icon's bottom-end corner (hidden when `count < 1`). */
  readonly secondary?: ChromeSecondaryBadge;
  readonly sprite?: () => SVGSVGElement;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export interface ChromeSlotContribution {
  readonly id: 'tasks' | 'flywheel' | 'quota' | 'agents' | 'back' | 'chat' | 'feedback' | 'settings' | `${string}.${string}`;
  readonly plugin: string;
  readonly region: ChromeRegion;
  readonly order: number;
  readonly icon: string;
  readonly ariaLabel: string;
  readonly disabled?: ReadonlySignal<boolean>;
  readonly action:
    | { readonly kind: 'view'; readonly viewId: string }
    | { readonly kind: 'command'; readonly commandId: string };
  readonly indicator?: ReadonlySignal<ChromeIndicator | null>;
  readonly renderPopover?: (root: HTMLElement, ctx: { readonly close: () => void; readonly signal: AbortSignal }) => void;
  /** Optional v2 widget mount for self-contained icon-only chrome slots (e.g. `models.quota_pill`, `swarm.agents_pet`). */
  readonly mountWidget?: (host: HTMLElement, signal: AbortSignal) => void | (() => void);
}

export const MAX_TOP_STATUS_SLOTS = 2;

const VIEW_TITLES: Readonly<Record<string, string>> = Object.freeze({
  chat: 'Chat',
  tasks: 'Tasks',
  flywheel: 'Flywheel',
  quota: 'Quota',
  agents: 'Agents',
  settings: 'Settings',
});

/** Popup role surfaced on an interactive root breadcrumb trigger. */
export type BreadcrumbPopupKind = 'dialog' | 'menu' | 'listbox';

/** Formats a non-negative navigation/breadcrumb badge count (`''` when `< 1`, capped at `cap+`, default `99`). */
export function formatNavBadgeCount(count: number, cap = 99): string {
  if (!Number.isFinite(count) || count < 1) return '';
  const n = Math.floor(count);
  const c = Number.isFinite(cap) ? Math.max(1, Math.min(999, Math.floor(cap))) : 99;
  return n > c ? `${c}+` : String(n);
}

/** Generic plugin-supplied action bound to the active view's root or leaf breadcrumb control. */
export interface BreadcrumbAction {
  readonly onActivate: (trigger: HTMLButtonElement) => void;
  readonly hasPopup?: BreadcrumbPopupKind;
  readonly expanded?: boolean;
  readonly pressed?: boolean;
  readonly controls?: string;
  readonly ariaLabel?: string;
  readonly title?: string;
  /** Subtle non-shifting indicator dot (e.g. unread activity in a sibling section). */
  readonly indicator?: boolean;
  readonly indicatorCount?: number;
  /** Optional direct unread mention count in sibling sections (upgrades indicator to `@`). */
  readonly indicatorMentions?: number;
  /** Optional unread count pill rendered beside the root trigger when it is the sole breadcrumb (depth 1). */
  readonly badgeCount?: number;
  /** Optional direct unread mention count pill paired with `badgeCount` at depth 1. */
  readonly mentionBadgeCount?: number;
  readonly focusKey?: string;
  /** Optional callback receiving the live mounted trigger `<button>` (or `null` when detached). */
  readonly onTriggerChange?: (trigger: HTMLButtonElement | null) => void;
}

/** Single segment rendered in the Workbench top-bar `<nav aria-label="Breadcrumb">`. */
export interface BreadcrumbSegment {
  readonly label: string;
  readonly title?: string;
  readonly meta?: string;
  readonly badge?: number;
  readonly mentionBadge?: number;
  readonly onActivate?: () => void;
  readonly action?: BreadcrumbAction;
}

/** Generic plugin-supplied icon-only page action rendered inline in `#pane-topbar` left of status/reload/feedback. */
export interface TopbarViewAction {
  readonly id: string;
  readonly icon: string;
  readonly ariaLabel: string;
  readonly title?: string;
  readonly action?: string;
  readonly part?: string;
  readonly disabled?: boolean;
  readonly loading?: boolean;
  readonly active?: boolean;
  readonly pressed?: boolean;
  readonly hasPopup?: BreadcrumbPopupKind;
  readonly expanded?: boolean;
  readonly controls?: string;
  readonly indicator?: boolean;
  readonly onActivate: (trigger: HTMLButtonElement) => void;
  /** Optional callback receiving the live mounted trigger `<button>` (or `null` when detached). */
  readonly onTriggerChange?: (trigger: HTMLButtonElement | null) => void;
}

/** Single compact tab item rendered inline beside a depth-1 view title in `#pane-topbar`. */
export interface TopbarViewTabItem {
  readonly id: string;
  readonly label: string;
  readonly count?: string;
}

/** Generic plugin-supplied compact inline sub-navigation strip for depth-1 top-level views. */
export interface TopbarViewTabs {
  readonly ariaLabel: string;
  readonly value: string;
  readonly items: readonly TopbarViewTabItem[];
  readonly onChange: (id: string) => void;
}

let topbarActionSeq = 0;

/** Optional reactive wiring for the fixed top-right feedback icon button. */
export interface WorkbenchTopbarFeedbackOptions {
  readonly enabled: ReadonlySignal<boolean>;
  readonly open: ReadonlySignal<boolean>;
  readonly opening?: ReadonlySignal<boolean>;
  readonly queuedCount?: ReadonlySignal<number>;
  readonly chord?: ReadonlySignal<string>;
  readonly onOpen?: (trigger: HTMLButtonElement, source: 'pointer' | 'keyboard') => void | Promise<unknown>;
}

export interface WorkbenchTopbarOptions {
  readonly view: ReadonlySignal<string>;
  readonly breadcrumbs?: ReadonlySignal<readonly BreadcrumbSegment[]>;
  readonly viewActions?: ReadonlySignal<readonly TopbarViewAction[]>;
  readonly viewTabs?: ReadonlySignal<TopbarViewTabs | null>;
  readonly slots: ReadonlySignal<readonly ChromeSlotContribution[]>;
  readonly navigateView: (viewId: string) => void;
  readonly dispatcher: Dispatcher;
  readonly signal: AbortSignal;
  readonly updateAvailable?: ReadonlySignal<string | null>;
  readonly onReload?: () => void | Promise<boolean | void>;
  readonly onOpenSwitcher?: () => void;
  readonly feedback?: WorkbenchTopbarFeedbackOptions;
}

export function selectTopStatusSlots(all: readonly ChromeSlotContribution[]): readonly ChromeSlotContribution[] {
  return [...all]
    .filter((s) => s.region === 'top-status')
    .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id))
    .slice(0, MAX_TOP_STATUS_SLOTS);
}

export function attachBarRoving(
  container: HTMLElement,
  getButtons: () => readonly HTMLButtonElement[],
  signal: AbortSignal,
): () => void {
  const syncTabStops = (preferred?: HTMLButtonElement): void => {
    const enabled = getButtons().filter((b) => !b.disabled && !b.hidden && !b.inert);
    const active = preferred && enabled.includes(preferred)
      ? preferred
      : enabled.find((b) => b.tabIndex === 0) ?? enabled[0] ?? null;
    for (const btn of getButtons()) {
      btn.tabIndex = btn === active ? 0 : -1;
    }
  };

  container.addEventListener('focusin', (ev) => {
    const btn = ev.target instanceof HTMLButtonElement ? ev.target : null;
    if (btn && getButtons().includes(btn) && !btn.disabled) syncTabStops(btn);
  }, { signal });

  container.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.ctrlKey || ev.metaKey || ev.altKey || ev.shiftKey) return;
    const vertical = container.dataset['orientation'] === 'vertical';
    const isPrev = vertical ? ev.key === 'ArrowUp' : ev.key === 'ArrowLeft';
    const isNext = vertical ? ev.key === 'ArrowDown' : ev.key === 'ArrowRight';
    if (!isPrev && !isNext && ev.key !== 'Home' && ev.key !== 'End') return;
    const cur = ev.target instanceof HTMLButtonElement ? ev.target : null;
    if (!cur || !getButtons().includes(cur)) return;
    const enabled = getButtons().filter((b) => !b.disabled && !b.hidden && !b.inert);
    if (enabled.length < 2) return;
    const idx = enabled.indexOf(cur);
    if (idx < 0) return;
    const rtl = !vertical && (container.ownerDocument.documentElement.dir === 'rtl' ||
      getComputedStyle(container).direction === 'rtl');
    let nextIdx = idx;
    if (ev.key === 'Home') nextIdx = 0;
    else if (ev.key === 'End') nextIdx = enabled.length - 1;
    else {
      const step = isNext !== rtl ? 1 : -1;
      nextIdx = (idx + step + enabled.length) % enabled.length;
    }
    const target = enabled[nextIdx];
    if (target && target !== cur) {
      ev.preventDefault();
      syncTabStops(target);
      target.focus();
    }
  }, { signal });

  return () => syncTabStops();
}

export function mountWorkbenchTopbar(root: HTMLElement, opts: WorkbenchTopbarOptions): void {
  defineIcon();

  const doc = root.ownerDocument;
  const bar = doc.createElement('div');
  bar.className = 'imp-wb-topbar';
  bar.dataset['widget'] = 'workbench.topbar';

  const brandMark = createLogoMarkSvg(doc, 20, { kind: 'brand' });
  brandMark.setAttribute('class', 'imp-wb-brand-mark');
  brandMark.setAttribute('data-part', 'brand-mark');

  const titleEl = doc.createElement('nav');
  titleEl.className = 'imp-wb-topbar-title';
  titleEl.dataset['part'] = 'context-title';
  titleEl.setAttribute('aria-label', 'Breadcrumb');

  const crumbListEl = doc.createElement('ol');
  crumbListEl.className = 'imp-wb-breadcrumb-list';
  titleEl.appendChild(crumbListEl);

  const rightEl = doc.createElement('div');
  rightEl.className = 'imp-wb-topbar-right';

  const reloadBtn = doc.createElement('button');
  reloadBtn.type = 'button';
  reloadBtn.className = 'imp-wb-icon-btn imp-wb-reload-btn';
  reloadBtn.dataset['action'] = 'reload-ui';
  reloadBtn.setAttribute('aria-label', 'Refresh');
  reloadBtn.title = 'Refresh';

  const reloadIcon = doc.createElement('imp-icon') as ImpIcon;
  reloadIcon.name = 'refresh-cw';
  reloadIcon.size = 'md';
  reloadIcon.setAttribute('aria-hidden', 'true');

  const reloadPip = doc.createElement('span');
  reloadPip.className = 'imp-wb-slot-pip';
  reloadPip.dataset['part'] = 'update-indicator';
  reloadPip.setAttribute('aria-hidden', 'true');
  reloadPip.hidden = true;

  reloadBtn.append(reloadIcon, reloadPip);
  reloadBtn.addEventListener('click', (ev) => {
    ev.preventDefault();
    if (reloadBtn.disabled || reloadBtn.hidden) return;
    reloadBtn.disabled = true;
    reloadBtn.setAttribute('aria-busy', 'true');
    reloadBtn.dataset['loading'] = 'true';
    if (opts.onReload) {
      const res = opts.onReload();
      if (res && typeof res.then === 'function') {
        const reset = (): void => {
          if (!opts.signal.aborted) {
            reloadBtn.disabled = false;
            reloadBtn.removeAttribute('aria-busy');
            delete reloadBtn.dataset['loading'];
          }
        };
        void res.then((reloaded) => {
          if (reloaded === false) reset();
        }, reset);
      }
    } else {
      const source = ev.detail === 0 ? 'keyboard' : 'pointer';
      void opts.dispatcher.dispatch('workbench.reload', undefined, { source, target: reloadBtn });
    }
  }, { signal: opts.signal });

  let switcherBtn: HTMLButtonElement | null = null;
  if (opts.onOpenSwitcher) {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-wb-icon-btn imp-wb-switcher-btn';
    btn.dataset['action'] = 'open-instance-switcher';
    btn.setAttribute('aria-label', 'Switch server');
    btn.title = 'Switch server';
    const icon = doc.createElement('imp-icon') as ImpIcon;
    icon.name = 'chevrons-up-down';
    icon.size = 'md';
    icon.setAttribute('aria-hidden', 'true');
    btn.append(icon);
    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      opts.onOpenSwitcher?.();
    }, { signal: opts.signal });
    switcherBtn = btn;
  }

  const actionsEl = doc.createElement('div');
  actionsEl.className = 'imp-wb-topbar-actions';
  actionsEl.dataset['part'] = 'view-actions';
  actionsEl.setAttribute('role', 'toolbar');
  actionsEl.setAttribute('aria-label', 'Page actions');

  const tabsEl = doc.createElement('div');
  tabsEl.className = 'imp-wb-topbar-tabs';
  tabsEl.dataset['part'] = 'view-tabs';
  tabsEl.setAttribute('role', 'tablist');

  const statusEl = doc.createElement('div');
  statusEl.className = 'imp-wb-topbar-status';
  statusEl.dataset['part'] = 'top-status';
  statusEl.setAttribute('role', 'toolbar');
  statusEl.setAttribute('aria-label', 'Status');

  let feedbackBtn: HTMLButtonElement | null = null;
  let feedbackPip: HTMLSpanElement | null = null;
  let feedbackMounted = false;
  let feedbackPending = false;
  const fbOpts = opts.feedback;

  const syncFeedbackBusy = (): void => {
    if (!feedbackBtn || !fbOpts) return;
    const busy = feedbackPending || Boolean(fbOpts.opening?.peek());
    if (busy) feedbackBtn.setAttribute('aria-busy', 'true');
    else feedbackBtn.removeAttribute('aria-busy');
  };

  const ensureFeedbackButton = (): HTMLButtonElement => {
    if (feedbackBtn) return feedbackBtn;
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = FEEDBACK_BUTTON_ID;
    btn.className = 'imp-wb-icon-btn imp-wb-feedback-btn';
    btn.dataset['action'] = 'open-feedback';
    btn.dataset['part'] = 'feedback-trigger';
    btn.setAttribute('data-imp-preserve-overlays', '');
    btn.setAttribute('aria-haspopup', 'dialog');
    btn.setAttribute('aria-expanded', 'false');
    btn.setAttribute('aria-label', 'Send feedback');
    btn.title = 'Send feedback';

    const icon = makeFeedbackBugIcon(doc);
    icon.setAttribute('aria-hidden', 'true');

    const pip = doc.createElement('span');
    pip.className = 'imp-wb-slot-pip';
    pip.dataset['part'] = 'indicator';
    pip.setAttribute('aria-hidden', 'true');
    pip.hidden = true;

    const isFeedbackActive = (): boolean =>
      Boolean(fbOpts && feedbackMounted && !btn.disabled && !btn.hidden && fbOpts.enabled.peek() && !fbOpts.open.peek());

    const activateFeedback = (source: 'pointer' | 'keyboard'): void | PromiseLike<unknown> => {
      if (!fbOpts || !isFeedbackActive() || fbOpts.opening?.peek() || feedbackPending) return;
      const pending = fbOpts.onOpen
        ? fbOpts.onOpen(btn, source)
        : opts.dispatcher.dispatch('workbench.feedback.open', undefined, { source, target: btn });
      if (pending && typeof (pending as PromiseLike<unknown>).then === 'function') {
        feedbackPending = true;
        syncFeedbackBusy();
        const clearPending = (): void => {
          feedbackPending = false;
          syncFeedbackBusy();
        };
        void Promise.resolve(pending).then(clearPending, clearPending);
        return pending;
      }
      return undefined;
    };

    btn.append(icon, pip);
    attachFeedbackTriggerGuard({
      button: btn,
      isActive: isFeedbackActive,
      onActivate: activateFeedback,
      signal: opts.signal,
    });
    btn.addEventListener('click', (ev) => {
      ev.preventDefault();
      const source: 'pointer' | 'keyboard' = ev.detail === 0 ? 'keyboard' : 'pointer';
      void activateFeedback(source);
    }, { signal: opts.signal });

    feedbackBtn = btn;
    feedbackPip = pip;
    return btn;
  };

  if (switcherBtn) rightEl.append(statusEl, switcherBtn, reloadBtn);
  else rightEl.append(statusEl, reloadBtn);
  bar.append(brandMark, titleEl, rightEl);
  root.replaceChildren(bar);

  interface MountedTopSlotEntry {
    readonly id: string;
    readonly getButton: () => HTMLButtonElement | null;
    readonly dispose: () => void;
  }

  let mounted: MountedTopSlotEntry[] = [];
  const syncRoving = attachBarRoving(
    statusEl,
    () => mounted.map((m) => m.getButton()).filter((b): b is HTMLButtonElement => b !== null),
    opts.signal,
  );

  const clearMounted = (): void => {
    for (const m of mounted) m.dispose();
    mounted = [];
    statusEl.replaceChildren();
  };

  const buildSlot = (slot: ChromeSlotContribution): MountedTopSlotEntry => {
    const slotAc = new AbortController();
    if (slot.mountWidget) {
      const host = doc.createElement('div');
      host.className = 'imp-wb-slot-host';
      host.dataset['slotHost'] = slot.id;
      host.dataset['plugin'] = slot.plugin;
      statusEl.append(host);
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
      const stopActive = effect(() => {
        const isActive = slot.action.kind === 'view' && opts.view.value === slot.action.viewId;
        const btn = resolvePrimaryBtn();
        if (btn) {
          btn.dataset['active'] = isActive ? 'true' : 'false';
          if (isActive) btn.setAttribute('aria-current', 'page');
          else btn.removeAttribute('aria-current');
        }
        host.dataset['active'] = isActive ? 'true' : 'false';
        syncRoving();
      });
      return {
        id: slot.id,
        getButton: resolvePrimaryBtn,
        dispose() {
          stopActive();
          slotAc.abort();
          try { cleanup?.(); } catch { /* ignore teardown error */ }
          host.remove();
        },
      };
    }

    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = `imp-wb-top-${slot.id.replace(/[^a-z0-9_-]/gi, '-')}`;
    btn.className = 'imp-wb-icon-btn';
    btn.dataset['slotId'] = slot.id;
    btn.dataset['plugin'] = slot.plugin;
    btn.setAttribute('aria-label', slot.ariaLabel);

    const icon = doc.createElement('imp-icon') as ImpIcon;
    icon.name = slot.icon;
    icon.size = 'md';
    icon.setAttribute('aria-hidden', 'true');

    const pip = doc.createElement('span');
    pip.className = 'imp-wb-slot-pip';
    pip.dataset['part'] = 'indicator';
    pip.setAttribute('aria-hidden', 'true');
    pip.hidden = true;

    btn.append(icon, pip);

    const tip = doc.createElement('imp-tooltip') as ImpTooltip;
    tip.setAttribute('anchor', btn.id);
    tip.setAttribute('placement', 'bottom-end');
    tip.setAttribute('text', slot.ariaLabel);

    let pop: ImpPopover | null = null;
    let popAc: AbortController | null = null;
    const closePop = (): void => {
      if (pop && pop.open) {
        pop.open = false;
        btn.focus();
      }
      popAc?.abort();
      popAc = null;
    };
    const openPop = (): void => {
      if (!slot.renderPopover || btn.disabled) return;
      if (!pop) {
        pop = doc.createElement('imp-popover') as ImpPopover;
        pop.trigger = 'manual';
        pop.placement = 'bottom-end';
        pop.anchor = btn;
        statusEl.append(pop);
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
      btn.setAttribute('aria-label', label);
      tip.setAttribute('text', tipText);

      if (ind?.sprite) {
        const nextSprite = ind.sprite();
        nextSprite.setAttribute('aria-hidden', 'true');
        if (spriteEl) spriteEl.replaceWith(nextSprite);
        else btn.insertBefore(nextSprite, pip);
        spriteEl = nextSprite;
        icon.hidden = true;
      } else {
        spriteEl?.remove();
        spriteEl = null;
        icon.hidden = false;
      }

      if (ind?.glyph) {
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

    statusEl.append(btn, tip);
    return {
      id: slot.id,
      getButton: () => btn,
      dispose() {
        stopSlot();
        popAc?.abort();
        slotAc.abort();
        pop?.remove();
        tip.remove();
        btn.remove();
      },
    };
  };

  let lastCrumbSig = '';
  let crumbActions: Array<(() => void) | undefined> = [];
  const rootActionBtnId = `imp-wb-view-action-${++topbarActionSeq}`;
  let rootActionLi: HTMLLIElement | null = null;
  let rootActionBtn: HTMLButtonElement | null = null;
  let rootActionLabel: HTMLSpanElement | null = null;
  let rootActionDot: HTMLSpanElement | null = null;
  let rootActionSep: HTMLSpanElement | null = null;
  let currentRootAction: BreadcrumbAction | null = null;
  let currentLeafAction: BreadcrumbAction | null = null;
  let lastTriggerCb: ((trigger: HTMLButtonElement | null) => void) | undefined;
  let lastTriggerEl: HTMLButtonElement | null = null;

  const syncAttr = (el: HTMLElement, name: string, value: string | undefined): void => {
    if (value !== undefined && value !== '') {
      if (el.getAttribute(name) !== value) el.setAttribute(name, value);
    } else if (el.hasAttribute(name)) {
      el.removeAttribute(name);
    }
  };

  const notifyRootTrigger = (
    cb: ((trigger: HTMLButtonElement | null) => void) | undefined,
    el: HTMLButtonElement | null,
  ): void => {
    const prevCb = lastTriggerCb;
    const prevEl = lastTriggerEl;
    if (prevCb === cb && prevEl === el) return;
    lastTriggerCb = cb;
    lastTriggerEl = el;
    untrack(() => {
      if (prevCb && prevCb !== cb && prevEl !== null) prevCb(null);
      if (cb && (cb !== prevCb || el !== prevEl)) cb(el);
    });
  };

  const ensureRootActionNodes = (): void => {
    if (rootActionLi && rootActionBtn && rootActionLabel && rootActionDot && rootActionSep) return;
    const li = doc.createElement('li');
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.id = rootActionBtnId;
    btn.className = 'imp-wb-breadcrumb-link imp-wb-breadcrumb-trigger';
    btn.dataset['crumbIndex'] = '0';
    btn.dataset['viewAction'] = 'true';

    const lbl = doc.createElement('span');
    lbl.className = 'imp-wb-breadcrumb-label';

    const dot = doc.createElement('span');
    dot.className = 'imp-wb-breadcrumb-dot';
    dot.dataset['part'] = 'breadcrumb-indicator';
    dot.setAttribute('aria-hidden', 'true');
    dot.hidden = true;

    btn.append(lbl, dot);
    btn.addEventListener(
      'click',
      (ev) => {
        ev.preventDefault();
        currentRootAction?.onActivate(btn);
      },
      { signal: opts.signal },
    );

    const sep = doc.createElement('span');
    sep.className = 'imp-wb-breadcrumb-sep';
    sep.setAttribute('aria-hidden', 'true');
    sep.textContent = '›';

    li.appendChild(btn);
    rootActionLi = li;
    rootActionBtn = btn;
    rootActionLabel = lbl;
    rootActionDot = dot;
    rootActionSep = sep;
  };

  const buildCrumbNodes = (list: readonly BreadcrumbSegment[], startIdx: number): HTMLLIElement[] => {
    const nodes: HTMLLIElement[] = [];
    for (let i = startIdx; i < list.length; i++) {
      const seg = list[i]!;
      const isLast = i === list.length - 1;
      const li = doc.createElement('li');
      li.className = isLast
        ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-leaf'
        : i === 0
          ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-root'
          : 'imp-wb-breadcrumb-item imp-wb-breadcrumb-mid';

      const tooltip = (seg.title || seg.label).trim();
      if (!isLast && seg.onActivate) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-breadcrumb-link';
        btn.dataset['part'] = i === 0 ? 'breadcrumb-parent' : 'breadcrumb-ancestor';
        btn.dataset['crumbIndex'] = String(i);
        btn.textContent = seg.label;
        btn.title = `Back to ${tooltip}`;
        const idx = i;
        btn.addEventListener(
          'click',
          (ev) => {
            ev.preventDefault();
            crumbActions[idx]?.();
          },
          { signal: opts.signal },
        );
        li.appendChild(btn);
      } else if (isLast) {
        const leafAct = seg.action;
        const cur = doc.createElement(leafAct ? 'button' : 'span');
        if (leafAct) {
          const btn = cur as HTMLButtonElement;
          btn.type = 'button';
          btn.className = 'imp-wb-breadcrumb-link imp-wb-breadcrumb-current imp-wb-breadcrumb-toggle';
          btn.dataset['crumbIndex'] = String(i);
          btn.addEventListener(
            'click',
            (ev) => {
              ev.preventDefault();
              currentLeafAction?.onActivate(btn);
            },
            { signal: opts.signal },
          );
        } else {
          cur.className = 'imp-wb-breadcrumb-current';
        }
        cur.dataset['part'] = 'breadcrumb-current';
        cur.setAttribute('aria-current', 'page');
        cur.textContent = seg.label;
        if (!leafAct && list.length > 1) cur.title = tooltip;
        li.appendChild(cur);
        if (seg.meta) {
          const metaEl = doc.createElement('span');
          metaEl.className = 'imp-wb-breadcrumb-meta';
          metaEl.dataset['part'] = 'breadcrumb-meta';
          metaEl.textContent = seg.meta;
          li.appendChild(metaEl);
        }
      } else {
        const span = doc.createElement('span');
        span.className = 'imp-wb-breadcrumb-text';
        span.textContent = seg.label;
        span.title = tooltip;
        li.appendChild(span);
      }

      if (!isLast) {
        const sep = doc.createElement('span');
        sep.className = 'imp-wb-breadcrumb-sep';
        sep.setAttribute('aria-hidden', 'true');
        sep.textContent = '›';
        li.appendChild(sep);
      }
      nodes.push(li);
    }
    return nodes;
  };

  const floorPos = (raw: number | undefined): number =>
    typeof raw === 'number' && Number.isFinite(raw) && raw >= 1 ? Math.floor(raw) : 0;

  const applyCrumbBadge = (
    li: HTMLElement,
    existing: ImpBadge | null,
    beforeEl: Element | null,
    part: string,
    className: string,
    tone: 'accent' | 'warn',
    variant: 'soft' | 'solid',
    text: string,
    aria: string,
  ): ImpBadge | null => {
    if (!text) {
      if (existing) {
        if (!existing.hidden) existing.hidden = true;
        if (existing.textContent !== '') existing.textContent = '';
        existing.removeAttribute('aria-label');
      }
      return existing;
    }
    let badge = existing;
    if (!badge) {
      defineBadge();
      badge = doc.createElement('imp-badge') as ImpBadge;
      badge.className = className;
      badge.tone = tone;
      badge.variant = variant;
      badge.size = 'sm';
      badge.dataset['part'] = part;
      if (beforeEl) li.insertBefore(badge, beforeEl);
      else li.appendChild(badge);
    }
    if (badge.textContent !== text) badge.textContent = text;
    if (badge.getAttribute('aria-label') !== aria) badge.setAttribute('aria-label', aria);
    if (badge.hidden) badge.hidden = false;
    return badge;
  };

  const syncCrumbBadge = (li: HTMLElement | null, rawCount: number | undefined, rawMentions?: number): void => {
    if (!li) return;
    const total = floorPos(rawCount);
    const rawM = floorPos(rawMentions);
    const mentions = rawCount === undefined ? rawM : Math.min(rawM, total);
    const other = rawCount === undefined ? 0 : total - mentions;
    let mentionBadge: ImpBadge | null = null;
    let badge: ImpBadge | null = null;
    let beforeEl: Element | null = null;
    for (let i = 0; i < li.children.length; i++) {
      const ch = li.children[i] as HTMLElement;
      const part = ch.dataset?.['part'];
      if (part === 'breadcrumb-mention-badge') mentionBadge = ch as ImpBadge;
      else if (part === 'breadcrumb-badge') badge = ch as ImpBadge;
      else if (!beforeEl && (part === 'breadcrumb-meta' || ch.className === 'imp-wb-breadcrumb-sep')) beforeEl = ch;
    }
    const mText = mentions > 0 ? `@${formatNavBadgeCount(mentions)}` : '';
    const mAria = mentions > 0 ? `${mentions} unread ${mentions === 1 ? 'mention' : 'mentions'}` : '';
    applyCrumbBadge(
      li, mentionBadge, badge ?? beforeEl,
      'breadcrumb-mention-badge', 'imp-wb-breadcrumb-badge imp-wb-breadcrumb-mention',
      'warn', 'solid', mText, mAria,
    );
    const uText = formatNavBadgeCount(other);
    const uAria = other > 0 ? `${other}${mentions > 0 ? ' other' : ''} unread` : '';
    applyCrumbBadge(
      li, badge, beforeEl,
      'breadcrumb-badge', 'imp-wb-breadcrumb-badge',
      'accent', 'soft', uText, uAria,
    );
  };

  const crumbSig = (s: BreadcrumbSegment, isLast: boolean): string =>
    `${s.label}\0${s.title ?? ''}\0${s.meta ?? ''}\0${!isLast && s.onActivate ? 1 : 0}\0${isLast && s.action ? 1 : 0}`;

  const syncLeafAction = (li: HTMLElement | null, seg: BreadcrumbSegment): void => {
    const act = seg.action ?? null;
    currentLeafAction = act;
    const btn = (li?.children[0] as HTMLButtonElement | undefined) ?? null;
    if (!act || !btn || btn.tagName !== 'BUTTON') return;
    syncAttr(btn, 'aria-pressed', typeof act.pressed === 'boolean' ? String(act.pressed) : undefined);
    syncAttr(btn, 'aria-haspopup', act.hasPopup);
    syncAttr(btn, 'aria-expanded', typeof act.expanded === 'boolean' ? String(act.expanded) : undefined);
    syncAttr(btn, 'aria-controls', act.controls);
    syncAttr(btn, 'aria-label', act.ariaLabel);
    syncAttr(btn, 'data-focus-key', act.focusKey);
    const wantTitle = (act.title || seg.title || seg.label).trim();
    if (btn.title !== wantTitle) btn.title = wantTitle;
  };

  const renderBreadcrumbs = (rawSegments: readonly BreadcrumbSegment[], fallbackTitle: string): void => {
    const list: readonly BreadcrumbSegment[] =
      rawSegments.length > 0 ? rawSegments : [{ label: fallbackTitle }];
    crumbActions = list.map((s) => s.onActivate);
    const rootSeg = list[0]!;
    const rootAction = rootSeg.action ?? null;

    if (rootAction) {
      ensureRootActionNodes();
      const li = rootActionLi!;
      const btn = rootActionBtn!;
      const lbl = rootActionLabel!;
      const dot = rootActionDot!;
      const sep = rootActionSep!;
      currentRootAction = rootAction;

      // Update the root action button in place so live state/tail updates preserve DOM identity & focus.
      const isOnly = list.length === 1;
      const wantLiClass = isOnly
        ? 'imp-wb-breadcrumb-item imp-wb-breadcrumb-leaf'
        : 'imp-wb-breadcrumb-item imp-wb-breadcrumb-root';
      if (li.className !== wantLiClass) li.className = wantLiClass;
      const wantPart = isOnly ? 'breadcrumb-current' : 'breadcrumb-parent';
      if (btn.dataset['part'] !== wantPart) btn.dataset['part'] = wantPart;
      syncAttr(btn, 'aria-current', isOnly ? 'page' : undefined);
      if (lbl.textContent !== rootSeg.label) lbl.textContent = rootSeg.label;
      syncAttr(btn, 'aria-haspopup', rootAction.hasPopup);
      syncAttr(
        btn,
        'aria-expanded',
        typeof rootAction.expanded === 'boolean' ? (rootAction.expanded ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-controls', rootAction.controls);
      syncAttr(btn, 'aria-label', rootAction.ariaLabel);
      syncAttr(btn, 'data-focus-key', rootAction.focusKey);
      const wantTitle = (rootAction.title || rootSeg.title || rootSeg.label).trim();
      if (btn.title !== wantTitle) btn.title = wantTitle;
      const showInd = rootAction.indicator === true;
      const indCount = typeof rootAction.indicatorCount === 'number' && Number.isFinite(rootAction.indicatorCount)
        ? Math.max(0, Math.floor(rootAction.indicatorCount))
        : undefined;
      const rawIndMentions = floorPos(rootAction.indicatorMentions);
      const indMentions = indCount !== undefined ? Math.min(rawIndMentions, indCount) : rawIndMentions;
      const showMentionInd = showInd && indMentions > 0;
      if (dot.hidden !== !showInd) dot.hidden = !showInd;
      const dotText = showMentionInd ? '@' : '';
      if (dot.textContent !== dotText) dot.textContent = dotText;
      syncAttr(dot, 'data-kind', showMentionInd ? 'mention' : (showInd ? 'unread' : undefined));
      btn.toggleAttribute('data-has-indicator', showInd);
      btn.toggleAttribute('data-has-mention-indicator', showMentionInd);
      syncAttr(btn, 'data-indicator-count', indCount !== undefined ? String(indCount) : undefined);
      syncAttr(btn, 'data-indicator-mentions', indMentions > 0 ? String(indMentions) : undefined);

      if (!isOnly && sep.parentNode !== li) li.appendChild(sep);
      else if (isOnly && sep.parentNode === li) sep.remove();

      const tailSig = `A\x01${list.slice(1).map((s, j) => crumbSig(s, j + 1 === list.length - 1)).join('\x01')}`;
      if (tailSig !== lastCrumbSig || crumbListEl.firstElementChild !== li) {
        lastCrumbSig = tailSig;
        titleEl.dataset['depth'] = String(list.length);
        const tail = buildCrumbNodes(list, 1);
        if (crumbListEl.firstElementChild !== li) {
          crumbListEl.replaceChildren(li, ...tail);
        } else {
          while (li.nextSibling) li.nextSibling.remove();
          if (tail.length > 0) crumbListEl.append(...tail);
        }
      }
      if (isOnly) {
        currentLeafAction = null;
        syncCrumbBadge(li, rootAction.badgeCount ?? rootSeg.badge, rootAction.mentionBadgeCount ?? rootSeg.mentionBadge);
      } else {
        syncCrumbBadge(li, 0, 0);
        const leafLi = (crumbListEl.children[crumbListEl.children.length - 1] as HTMLElement | undefined) ?? null;
        const leafSeg = list[list.length - 1]!;
        syncLeafAction(leafLi, leafSeg);
        syncCrumbBadge(leafLi, leafSeg.badge, leafSeg.mentionBadge);
      }
      if (titleEl.dataset['rootAction'] !== 'true') titleEl.dataset['rootAction'] = 'true';
      notifyRootTrigger(rootAction.onTriggerChange, btn);
      return;
    }

    currentRootAction = null;
    if (titleEl.dataset['rootAction'] !== undefined) delete titleEl.dataset['rootAction'];
    const sig = `P\x01${list.map((s, idx) => crumbSig(s, idx === list.length - 1)).join('\x01')}`;
    if (sig !== lastCrumbSig) {
      lastCrumbSig = sig;
      titleEl.dataset['depth'] = String(list.length);
      crumbListEl.replaceChildren(...buildCrumbNodes(list, 0));
    }
    const leafLi = (crumbListEl.children[crumbListEl.children.length - 1] as HTMLElement | undefined) ?? null;
    const leafSeg = list[list.length - 1]!;
    syncLeafAction(leafLi, leafSeg);
    syncCrumbBadge(leafLi, leafSeg.badge, leafSeg.mentionBadge);
    notifyRootTrigger(undefined, null);
  };

  interface MountedViewActionEntry {
    readonly key: string;
    readonly btn: HTMLButtonElement;
    readonly icon: ImpIcon;
    readonly pip: HTMLSpanElement;
    spec: TopbarViewAction;
    lastCb: ((trigger: HTMLButtonElement | null) => void) | undefined;
    lastEl: HTMLButtonElement | null;
  }

  let mountedActions: MountedViewActionEntry[] = [];
  let currentHasUpdate = false;
  const syncReloadVisibility = (): void => {
    const hasViewRefresh = mountedActions.some(
      (entry) => entry.spec.icon === 'refresh-cw' || entry.spec.id === 'refresh',
    );
    // Avoid rendering two adjacent `refresh-cw` icons (view-local refresh + shell reload-ui)
    // when the active view owns its refresh action and no UI update is waiting to reload.
    reloadBtn.hidden = hasViewRefresh && !currentHasUpdate;
  };
  const syncActionsRoving = attachBarRoving(
    actionsEl,
    () => mountedActions.map((m) => m.btn),
    opts.signal,
  );

  const notifyActionTrigger = (
    entry: MountedViewActionEntry,
    cb: ((trigger: HTMLButtonElement | null) => void) | undefined,
    el: HTMLButtonElement | null,
  ): void => {
    const prevCb = entry.lastCb;
    const prevEl = entry.lastEl;
    if (prevCb === cb && prevEl === el) return;
    entry.lastCb = cb;
    entry.lastEl = el;
    untrack(() => {
      if (prevCb && prevCb !== cb && prevEl !== null) prevCb(null);
      if (cb && (cb !== prevCb || el !== prevEl)) cb(el);
    });
  };

  const clearMountedActions = (): void => {
    for (const entry of mountedActions) {
      notifyActionTrigger(entry, undefined, null);
      entry.btn.remove();
    }
    mountedActions = [];
    if (actionsEl.parentNode === rightEl) actionsEl.remove();
    syncReloadVisibility();
  };

  const renderViewActions = (viewId: string, list: readonly TopbarViewAction[]): void => {
    if (list.length === 0) {
      if (mountedActions.length > 0 || actionsEl.parentNode === rightEl) clearMountedActions();
      return;
    }
    const prevByKey = new Map<string, MountedViewActionEntry>();
    for (const entry of mountedActions) prevByKey.set(entry.key, entry);
    const nextEntries: MountedViewActionEntry[] = [];
    const seenKeys = new Set<string>();

    for (const spec of list) {
      const key = `${viewId}\0${spec.id}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      let entry = prevByKey.get(key);
      if (!entry) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-icon-btn imp-wb-view-action-btn';
        const icon = doc.createElement('imp-icon') as ImpIcon;
        icon.size = 'md';
        icon.setAttribute('aria-hidden', 'true');
        const pip = doc.createElement('span');
        pip.className = 'imp-wb-slot-pip';
        pip.dataset['part'] = 'action-indicator';
        pip.setAttribute('aria-hidden', 'true');
        pip.hidden = true;
        btn.append(icon, pip);
        const created: MountedViewActionEntry = {
          key,
          btn,
          icon,
          pip,
          spec,
          lastCb: undefined,
          lastEl: null,
        };
        btn.addEventListener('click', (ev) => {
          ev.preventDefault();
          if (btn.disabled || btn.hidden || created.spec.disabled || created.spec.loading) return;
          created.spec.onActivate(btn);
        }, { signal: opts.signal });
        entry = created;
      } else {
        prevByKey.delete(key);
        entry.spec = spec;
      }

      const { btn, icon, pip } = entry;
      if (icon.name !== spec.icon) icon.name = spec.icon;
      btn.dataset['viewActionId'] = spec.id;
      syncAttr(btn, 'data-action', spec.action);
      syncAttr(btn, 'data-part', spec.part);
      const label = spec.ariaLabel.trim() || spec.id;
      syncAttr(btn, 'aria-label', label);
      const wantTitle = (spec.title || label).trim();
      if (btn.title !== wantTitle) btn.title = wantTitle;
      const isLoading = spec.loading === true;
      const isDisabled = spec.disabled === true;
      // Keep loading-only actions focusable (aria-disabled + click guard) so keyboard/pointer
      // activation does not drop focus to <body> while an action is in flight.
      btn.disabled = isDisabled;
      syncAttr(btn, 'aria-busy', isLoading ? 'true' : undefined);
      syncAttr(btn, 'aria-disabled', isLoading && !isDisabled ? 'true' : undefined);
      if (isLoading) btn.dataset['loading'] = 'true';
      else delete btn.dataset['loading'];
      const isActive = spec.active === true || spec.pressed === true;
      btn.dataset['active'] = isActive ? 'true' : 'false';
      syncAttr(
        btn,
        'aria-pressed',
        typeof spec.pressed === 'boolean' ? (spec.pressed ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-haspopup', spec.hasPopup);
      syncAttr(
        btn,
        'aria-expanded',
        typeof spec.expanded === 'boolean' ? (spec.expanded ? 'true' : 'false') : undefined,
      );
      syncAttr(btn, 'aria-controls', spec.controls);
      pip.hidden = spec.indicator !== true;
      nextEntries.push(entry);
    }

    for (const stale of prevByKey.values()) {
      notifyActionTrigger(stale, undefined, null);
      stale.btn.remove();
    }

    const orderChanged =
      nextEntries.length !== mountedActions.length
      || nextEntries.some((e, i) => mountedActions[i] !== e);
    mountedActions = nextEntries;
    syncReloadVisibility();
    if (orderChanged) {
      actionsEl.replaceChildren(...nextEntries.map((e) => e.btn));
    }
    if (actionsEl.parentNode !== rightEl) {
      rightEl.insertBefore(actionsEl, statusEl);
    }
    syncActionsRoving();
    for (const entry of nextEntries) {
      notifyActionTrigger(entry, entry.spec.onTriggerChange, entry.btn);
    }
  };

  interface MountedViewTabEntry {
    readonly key: string;
    readonly id: string;
    readonly btn: HTMLButtonElement;
    readonly labelEl: HTMLSpanElement;
    readonly countEl: HTMLSpanElement;
  }

  let mountedTabs: MountedViewTabEntry[] = [];
  let currentViewTabs: TopbarViewTabs | null = null;
  let lastTabsViewId = '';
  let lastSelectedTabKey = '';
  let pendingTabReveal = false;
  const syncTabsRoving = attachBarRoving(
    tabsEl,
    () => mountedTabs.map((t) => t.btn),
    opts.signal,
  );

  const syncTabsFade = (): void => {
    if (tabsEl.parentNode !== bar) return;
    const clientW = tabsEl.clientWidth ?? 0;
    const scrollW = tabsEl.scrollWidth ?? 0;
    if (clientW <= 0 || scrollW <= clientW + 1) {
      tabsEl.removeAttribute('data-fade-start');
      tabsEl.removeAttribute('data-fade-end');
      return;
    }
    const start = Math.abs(tabsEl.scrollLeft ?? 0);
    const end = scrollW - clientW - start;
    tabsEl.toggleAttribute('data-fade-start', start > 1);
    tabsEl.toggleAttribute('data-fade-end', end > 1);
  };

  const revealTab = (btn: HTMLButtonElement | null): void => {
    if (!btn || tabsEl.parentNode !== bar) return;
    const clientW = tabsEl.clientWidth ?? 0;
    if (clientW <= 0) {
      pendingTabReveal = true;
      return;
    }
    pendingTabReveal = false;
    if ((tabsEl.scrollWidth ?? 0) > clientW + 1) {
      btn.scrollIntoView?.({ block: 'nearest', inline: 'nearest', behavior: 'instant' });
    }
    syncTabsFade();
  };

  let tabsPointerActive = false;
  tabsEl.addEventListener('scroll', syncTabsFade, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointerdown', () => { tabsPointerActive = true; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointerup', () => { tabsPointerActive = false; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('pointercancel', () => { tabsPointerActive = false; }, { passive: true, signal: opts.signal });
  tabsEl.addEventListener('keydown', () => { tabsPointerActive = false; }, { signal: opts.signal });
  tabsEl.addEventListener('focusin', (ev) => {
    const fromPointer = tabsPointerActive;
    tabsPointerActive = false;
    const entry = mountedTabs.find((t) => t.btn === ev.target);
    // Avoid scrolling a partially visible tab out from under the pointer between pointerdown and click;
    // selection change reveals it after click, while keyboard focus reveals immediately.
    if (!entry || (fromPointer && !entry.btn.matches?.(':focus-visible'))) return;
    revealTab(entry.btn);
  }, { signal: opts.signal });
  const tabsRo = typeof ResizeObserver === 'function'
    ? new ResizeObserver(() => {
        if (pendingTabReveal && currentViewTabs) {
          const sel = mountedTabs.find((t) => t.id === currentViewTabs?.value)?.btn ?? null;
          revealTab(sel);
        } else {
          syncTabsFade();
        }
      })
    : null;
  tabsRo?.observe(tabsEl);

  const clearMountedTabs = (): void => {
    currentViewTabs = null;
    lastTabsViewId = '';
    lastSelectedTabKey = '';
    pendingTabReveal = false;
    if (mountedTabs.length > 0) {
      mountedTabs = [];
      tabsEl.replaceChildren();
    }
    tabsEl.removeAttribute('data-fade-start');
    tabsEl.removeAttribute('data-fade-end');
    if (tabsEl.parentNode === bar) tabsEl.remove();
    if (bar.dataset['hasTabs'] !== undefined) delete bar.dataset['hasTabs'];
  };

  const renderViewTabs = (viewId: string, tabs: TopbarViewTabs | null, depth: number): void => {
    if (!tabs || tabs.items.length === 0 || depth > 1) {
      clearMountedTabs();
      return;
    }
    currentViewTabs = tabs;
    syncAttr(tabsEl, 'aria-label', tabs.ariaLabel.trim() || 'View sections');
    const prevByKey = new Map<string, MountedViewTabEntry>();
    for (const entry of mountedTabs) prevByKey.set(entry.key, entry);
    const nextEntries: MountedViewTabEntry[] = [];
    const seenKeys = new Set<string>();
    let selectedBtn: HTMLButtonElement | null = null;

    for (const item of tabs.items) {
      const key = `${viewId}\0${item.id}`;
      if (seenKeys.has(key)) continue;
      seenKeys.add(key);
      let entry = prevByKey.get(key);
      if (!entry) {
        const btn = doc.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-wb-topbar-tab';
        btn.setAttribute('role', 'tab');
        btn.dataset['tabId'] = item.id;
        const labelEl = doc.createElement('span');
        labelEl.className = 'imp-wb-topbar-tab-label';
        const countEl = doc.createElement('span');
        countEl.className = 'imp-wb-topbar-tab-count';
        countEl.hidden = true;
        btn.append(labelEl, countEl);
        const itemId = item.id;
        btn.addEventListener('click', (ev) => {
          ev.preventDefault();
          currentViewTabs?.onChange(itemId);
        }, { signal: opts.signal });
        entry = { key, id: itemId, btn, labelEl, countEl };
      } else {
        prevByKey.delete(key);
      }

      if (entry.labelEl.textContent !== item.label) entry.labelEl.textContent = item.label;
      if (item.count !== undefined && item.count !== '') {
        if (entry.countEl.textContent !== item.count) entry.countEl.textContent = item.count;
        entry.countEl.hidden = false;
      } else {
        entry.countEl.hidden = true;
      }
      const selected = item.id === tabs.value;
      syncAttr(entry.btn, 'aria-selected', selected ? 'true' : 'false');
      entry.btn.dataset['active'] = selected ? 'true' : 'false';
      if (selected) selectedBtn = entry.btn;
      nextEntries.push(entry);
    }

    for (const stale of prevByKey.values()) stale.btn.remove();
    const orderChanged =
      nextEntries.length !== mountedTabs.length
      || nextEntries.some((e, i) => mountedTabs[i] !== e);
    mountedTabs = nextEntries;
    if (orderChanged) {
      tabsEl.replaceChildren(...nextEntries.map((e) => e.btn));
    }
    if (tabsEl.parentNode !== bar) {
      bar.insertBefore(tabsEl, rightEl);
    }
    if (bar.dataset['hasTabs'] !== 'true') bar.dataset['hasTabs'] = 'true';
    const focusInside = nextEntries.some((e) => e.btn === doc.activeElement);
    if (!focusInside && selectedBtn) {
      for (const e of nextEntries) e.btn.tabIndex = e.btn === selectedBtn ? 0 : -1;
    } else {
      syncTabsRoving();
    }
    const viewChanged = viewId !== lastTabsViewId;
    const selectedKey = selectedBtn ? `${viewId}\0${tabs.value}` : '';
    const selectionChanged = selectedKey !== lastSelectedTabKey;
    lastTabsViewId = viewId;
    lastSelectedTabKey = selectedKey;
    if (viewChanged && tabsEl.scrollLeft) tabsEl.scrollLeft = 0;
    if ((viewChanged || selectionChanged) && selectedBtn) {
      revealTab(selectedBtn);
    } else {
      syncTabsFade();
    }
  };

  const stopTitle = effect(() => {
    const v = opts.view.value;
    const fallback = VIEW_TITLES[v] ?? 'Impromptu';
    const rawSegments = opts.breadcrumbs?.value ?? [];
    renderBreadcrumbs(rawSegments, fallback);
  });

  const stopViewActions = opts.viewActions
    ? effect(() => {
        const v = opts.view.value;
        const list = opts.viewActions!.value;
        untrack(() => renderViewActions(v, list));
      })
    : null;

  const stopViewTabs = opts.viewTabs
    ? effect(() => {
        const v = opts.view.value;
        const tabs = opts.viewTabs!.value;
        const depth = Math.max(1, opts.breadcrumbs?.value.length ?? 1);
        untrack(() => renderViewTabs(v, tabs, depth));
      })
    : null;

  // Isolated from stopTitle so reactive update-ready state changes never rebuild breadcrumbs or disturb focus.
  const stopUpdate = effect(() => {
    const hasUpdate = Boolean(opts.updateAvailable?.value?.trim());
    currentHasUpdate = hasUpdate;
    const label = hasUpdate ? 'Reload to update' : 'Refresh';
    syncAttr(reloadBtn, 'aria-label', label);
    if (reloadBtn.title !== label) reloadBtn.title = label;
    reloadPip.hidden = !hasUpdate;
    if (hasUpdate) {
      reloadBtn.dataset['updateReady'] = 'true';
    } else {
      delete reloadBtn.dataset['updateReady'];
    }
    syncReloadVisibility();
  });

  // Fixed trailing feedback trigger: stays anchored rightmost immediately after reloadBtn,
  // and detaches cleanly when feedback is disabled or unconfigured.
  const stopFeedback = fbOpts
    ? effect(() => {
        const enabled = fbOpts.enabled.value;
        const isOpen = fbOpts.open.value;
        const isOpening = Boolean(fbOpts.opening?.value);
        const queued = fbOpts.queuedCount?.value ?? 0;
        const chord = fbOpts.chord?.value.trim() ?? '';
        if (!enabled) {
          if (feedbackMounted && feedbackBtn) {
            feedbackBtn.remove();
            feedbackMounted = false;
          }
          return;
        }
        const btn = ensureFeedbackButton();
        const ariaLabel = queued > 0 ? `Send feedback (${queued} queued)` : 'Send feedback';
        btn.setAttribute('aria-label', ariaLabel);
        btn.title = chord ? `${ariaLabel} (${chord})` : ariaLabel;
        btn.setAttribute('aria-expanded', isOpen ? 'true' : 'false');
        if (isOpen) {
          btn.setAttribute('aria-controls', FEEDBACK_DIALOG_ID);
          btn.dataset['active'] = 'true';
        } else {
          btn.removeAttribute('aria-controls');
          btn.dataset['active'] = 'false';
        }
        if (isOpening || feedbackPending) btn.setAttribute('aria-busy', 'true');
        else btn.removeAttribute('aria-busy');
        if (feedbackPip) feedbackPip.hidden = queued <= 0;
        if (!feedbackMounted || btn.parentNode !== rightEl) {
          rightEl.append(btn);
          feedbackMounted = true;
        }
      })
    : null;

  const stopSlots = effect(() => {
    const next = selectTopStatusSlots(opts.slots.value);
    untrack(() => {
      clearMounted();
      mounted = next.map(buildSlot);
      syncRoving();
    });
  });

  opts.signal.addEventListener('abort', () => {
    stopTitle();
    stopViewActions?.();
    stopViewTabs?.();
    stopUpdate();
    stopFeedback?.();
    stopSlots();
    tabsRo?.disconnect();
    currentRootAction = null;
    currentLeafAction = null;
    notifyRootTrigger(undefined, null);
    clearMountedActions();
    clearMountedTabs();
    clearMounted();
  }, { once: true });
}
