// workbench.topbar — Passive 36px eyes-top strip: calm context caption + <=2 icon-only top-right status slots.
import type { Dispatcher } from '@imp/core/dispatch';
import { type ReadonlySignal, effect, untrack } from '@imp/core/reactive';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import '@imp/components/popover';
import type { ImpPopover } from '@imp/components/popover';
import '@imp/components/tooltip';
import type { ImpTooltip } from '@imp/components/tooltip';

export type ChromeRegion = 'top-status' | 'bottom-nav' | 'bottom-actions';

export interface ChromeIndicator {
  readonly tone: 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';
  readonly glyph?: 'dot' | 'triangle' | 'ring';
  readonly sprite?: () => SVGSVGElement;
  readonly tooltip: string;
  readonly ariaLabel: string;
}

export interface ChromeSlotContribution {
  readonly id: 'quota' | 'agents' | 'back' | 'chat' | 'feedback' | 'settings' | `${string}.${string}`;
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
  quota: 'Quota',
  agents: 'Agents',
  settings: 'Settings',
});

export interface WorkbenchTopbarOptions {
  readonly view: ReadonlySignal<string>;
  readonly slots: ReadonlySignal<readonly ChromeSlotContribution[]>;
  readonly navigateView: (viewId: string) => void;
  readonly dispatcher: Dispatcher;
  readonly signal: AbortSignal;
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

  const titleEl = doc.createElement('span');
  titleEl.className = 'imp-wb-topbar-title';
  titleEl.dataset['part'] = 'context-title';

  const statusEl = doc.createElement('div');
  statusEl.className = 'imp-wb-topbar-status';
  statusEl.dataset['part'] = 'top-status';
  statusEl.setAttribute('role', 'toolbar');
  statusEl.setAttribute('aria-label', 'Status');

  bar.append(titleEl, statusEl);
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

  const stopTitle = effect(() => {
    const v = opts.view.value;
    titleEl.textContent = VIEW_TITLES[v] ?? 'Impromptu';
  });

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
    stopSlots();
    clearMounted();
  }, { once: true });
}
