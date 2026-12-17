import {attachSlidingIndicator} from './motion';

/** Roving-tabindex accessible tablist custom element (`<imp-tabs>`). */
export class ImpTabs extends HTMLElement {
  private _built = false;
  private _cfg: TabsConfig = {items: []};
  private _activeId = '';
  private _tablistEl: HTMLDivElement | null = null;
  private _indicator: SlidingIndicatorHandle | null = null;
  private _syncRaf = 0;

  connectedCallback(): void {
    if (!this._built) {
      this.render();
    } else if (!this._indicator && this._tablistEl) {
      this._attachIndicator();
    } else {
      this._scheduleIndicatorSync(true);
    }
  }

  disconnectedCallback(): void {
    if (this._syncRaf && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(this._syncRaf);
    }
    this._syncRaf = 0;
    this._indicator?.destroy();
    this._indicator = null;
  }

  private _syncInstant: boolean | null = null;

  private _scheduleIndicatorSync(instant = true): void {
    if (!this._indicator) return;
    if (typeof this._indicator.scheduleSync === 'function') {
      this._indicator.scheduleSync(instant);
      return;
    }
    if (typeof requestAnimationFrame !== 'function') {
      this._indicator.sync(instant);
      return;
    }
    this._syncInstant =
      this._syncInstant === null ? instant : this._syncInstant && instant;
    if (this._syncRaf) return;
    this._syncRaf = requestAnimationFrame(() => {
      this._syncRaf = 0;
      const useInstant = this._syncInstant ?? true;
      this._syncInstant = null;
      if (this.isConnected) this._indicator?.sync(useInstant);
    });
  }

  private _attachIndicator(): void {
    if (!this._tablistEl) return;
    const variant = this._cfg.variant === 'pills' ? 'pills' : 'tabs';
    this._indicator?.destroy();
    this._indicator = attachSlidingIndicator({
      container: this._tablistEl,
      activeSelector: '.imp-tab.is-active',
      mode: variant === 'pills' ? 'pill' : 'underline',
    });
    this._scheduleIndicatorSync(true);
  }

  set config(cfg: TabsConfig) {
    this._cfg = cfg || {items: []};
    const items = Array.isArray(this._cfg.items) ? this._cfg.items : [];
    const fallback = items.find((it) => !it.disabled)?.id || items[0]?.id || '';
    this._activeId = this._cfg.activeId || fallback;
    this.render();
  }

  get config(): TabsConfig {
    return this._cfg;
  }

  setActive(id: string): void {
    this._activeId = id;
    if (!this._built || !this._tablistEl) {
      this.render();
      return;
    }
    const buttons = Array.from(
      this._tablistEl.querySelectorAll<HTMLButtonElement>('[role="tab"]'),
    );
    let activeFound = false;
    for (const btn of buttons) {
      const isAct = btn.dataset.tabId === id && !btn.disabled;
      if (isAct) activeFound = true;
      btn.classList.toggle('is-active', isAct);
      btn.setAttribute('aria-selected', isAct ? 'true' : 'false');
      btn.tabIndex = isAct ? 0 : -1;
    }
    if (!activeFound && buttons.length > 0) {
      const firstEnabled = buttons.find((b) => !b.disabled);
      if (firstEnabled) firstEnabled.tabIndex = 0;
    }
    this._scheduleIndicatorSync(false);
  }

  private _moveFocus(
    fromBtn: HTMLButtonElement,
    delta: number | 'home' | 'end',
  ): void {
    if (!this._tablistEl) return;
    const enabled = Array.from(
      this._tablistEl.querySelectorAll<HTMLButtonElement>(
        '[role="tab"]:not([disabled])',
      ),
    );
    if (!enabled.length) return;
    const idx = enabled.indexOf(fromBtn);
    let nextIdx = 0;
    if (delta === 'home') nextIdx = 0;
    else if (delta === 'end') nextIdx = enabled.length - 1;
    else {
      const base = idx >= 0 ? idx : 0;
      nextIdx = (base + delta + enabled.length) % enabled.length;
    }
    const next = enabled[nextIdx];
    const nextId = next.dataset.tabId || '';
    this.setActive(nextId);
    next.focus();
    if (nextId && typeof this._cfg.onSelect === 'function') {
      this._cfg.onSelect(nextId);
    }
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {items: []};
    const items = Array.isArray(cfg.items) ? cfg.items : [];
    const variant = cfg.variant === 'pills' ? 'pills' : 'tabs';

    this._indicator?.destroy();
    this._indicator = null;
    this.innerHTML = '';
    this.className = `imp-tabs is-${variant}`;

    const tablist = document.createElement('div');
    tablist.className = 'imp-tablist';
    tablist.setAttribute('role', 'tablist');
    tablist.setAttribute('aria-label', cfg.ariaLabel || 'Tabs');
    this._tablistEl = tablist;

    const enabledIds = items.filter((it) => !it.disabled).map((it) => it.id);
    if (!enabledIds.includes(this._activeId)) {
      this._activeId = enabledIds[0] || '';
    }

    for (const item of items) {
      const isAct = item.id === this._activeId && !item.disabled;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.role = 'tab';
      btn.className = `imp-tab${isAct ? ' is-active' : ''}`;
      btn.dataset.tabId = item.id;
      btn.setAttribute('aria-selected', isAct ? 'true' : 'false');
      btn.tabIndex = isAct ? 0 : -1;
      if (item.disabled) btn.disabled = true;
      if (item.title) btn.title = item.title;

      const lbl = document.createElement('span');
      lbl.textContent = item.label;
      btn.appendChild(lbl);

      if (
        item.badge !== undefined &&
        item.badge !== null &&
        item.badge !== ''
      ) {
        const b = document.createElement('span');
        b.className = 'imp-tab-badge imp-num';
        b.textContent = String(item.badge);
        btn.appendChild(b);
      }

      btn.addEventListener('click', () => {
        if (item.disabled) return;
        this.setActive(item.id);
        if (typeof cfg.onSelect === 'function') cfg.onSelect(item.id);
      });
      btn.addEventListener('keydown', (e: KeyboardEvent) => {
        if (e.key === 'ArrowRight' || e.key === 'ArrowDown') {
          e.preventDefault();
          this._moveFocus(btn, 1);
        } else if (e.key === 'ArrowLeft' || e.key === 'ArrowUp') {
          e.preventDefault();
          this._moveFocus(btn, -1);
        } else if (e.key === 'Home') {
          e.preventDefault();
          this._moveFocus(btn, 'home');
        } else if (e.key === 'End') {
          e.preventDefault();
          this._moveFocus(btn, 'end');
        }
      });

      tablist.appendChild(btn);
    }

    this.appendChild(tablist);
    this._attachIndicator();

    const actions = (cfg.actions || []).filter((a): a is Node => Boolean(a));
    if (actions.length) {
      const actWrap = document.createElement('div');
      actWrap.className = 'imp-tabs-actions';
      for (const a of actions) actWrap.appendChild(a);
      this.appendChild(actWrap);
    }
  }
}

/**
 * Create an accessible roving-tabindex tablist with optional external trailing actions.
 * @param {!Object} cfg Tablist configuration.
 * @return {!ImpTabs} Tabs custom element.
 */
export function createTabs(cfg: TabsConfig): ImpTabs {
  const el = document.createElement('imp-tabs') as ImpTabs;
  el.config = cfg;
  return el;
}

/**
 * Create a toggleable filter chip button (`<button class="imp-chip">`) with `aria-pressed`.
 * @param {!Object} cfg Chip configuration.
 * @return {!HTMLButtonElement} Styled filter chip button.
 */
export function createChip(cfg: ChipConfig): HTMLButtonElement {
  const btn = document.createElement('button');
  btn.type = 'button';
  const pressed = Boolean(cfg.pressed);
  btn.className = `imp-chip${pressed ? ' active' : ''}`;
  btn.setAttribute('aria-pressed', pressed ? 'true' : 'false');
  if (cfg.disabled) btn.disabled = true;
  if (cfg.title) btn.title = cfg.title;
  btn.textContent = cfg.label || '';
  if (typeof cfg.onClick === 'function') {
    btn.addEventListener('click', cfg.onClick);
  }
  return btn;
}
