import {createIcon} from './icon';
import {animateDismiss, animateEnter, cancelMotion} from './motion';
import {
  isFeedbackInteractionTarget,
  isFeedbackOverlayActive,
  setPopoverOrigin,
} from './popup';

/** Accessible floating menu/listbox primitive (`<imp-menu>`). */
export class ImpMenu extends HTMLElement {
  private _built = false;
  private _open = false;
  private _cfg: MenuConfig = {items: []};
  private _anchor: HTMLElement | null = null;
  private _abort: AbortController | null = null;
  private _itemEls: HTMLButtonElement[] = [];

  connectedCallback(): void {
    this.classList.add('imp-menu');
    if (!this._built) this.render();
    if (this._open) this._bindOpenListeners();
  }

  disconnectedCallback(): void {
    this._abort?.abort();
    this._abort = null;
  }

  set config(cfg: MenuConfig) {
    this._cfg = cfg || {items: []};
    this._anchor = this._cfg.anchor ?? null;
    this.render();
  }

  get config(): MenuConfig {
    return this._cfg;
  }

  private _resolvedAnchor(): HTMLElement | null {
    return this._anchor || this._cfg.anchor || null;
  }

  isOpen(): boolean {
    return this._open;
  }

  open(anchor?: HTMLElement | null): void {
    if (anchor !== undefined) this._anchor = anchor;
    const resolved = this._resolvedAnchor();
    if (!this._built) this.render();
    cancelMotion(this);
    this._open = true;
    this.hidden = false;
    this.classList.remove('is-leaving');
    this.classList.add('is-open');
    if (resolved) {
      resolved.setAttribute('aria-expanded', 'true');
    }
    this._position();
    this._bindOpenListeners();
    animateEnter(this, 'pop', {
      direction: this.dataset.flipY === 'up' ? 'up' : 'down',
    });
    const first = this._enabledItems()[0];
    if (first) first.focus({preventScroll: true});
  }

  close(restoreFocus = true): void {
    if (!this._open && this.hidden) return;
    this._open = false;
    this.classList.remove('is-open');
    this._abort?.abort();
    this._abort = null;
    const resolved = this._resolvedAnchor();
    if (resolved) {
      resolved.setAttribute('aria-expanded', 'false');
      if (restoreFocus && resolved.isConnected) {
        resolved.focus({preventScroll: true});
      }
    }
    this._cfg.onClose?.();
    if (this.isConnected) {
      void animateDismiss(
        this,
        'pop',
        () => {
          if (!this._open) this.hidden = true;
        },
        {direction: this.dataset.flipY === 'up' ? 'up' : 'down'},
      );
    } else {
      this.hidden = true;
    }
  }

  toggle(anchor?: HTMLElement | null): void {
    if (this._open) this.close();
    else this.open(anchor);
  }

  private _enabledItems(): HTMLButtonElement[] {
    return this._itemEls.filter((b) => !b.disabled);
  }

  private _position(): void {
    const anchor = this._resolvedAnchor();
    if (!anchor || typeof anchor.getBoundingClientRect !== 'function') return;
    setPopoverOrigin(this, anchor);

    const ar = anchor.getBoundingClientRect();
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1024;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 768;
    const pad = 8;

    const useFixed = this._cfg.positionMode === 'fixed';
    if (useFixed) {
      // Reset offsets to (0, 0) before measuring so `mr.left`/`mr.top` reflect
      // any non-viewport `position: fixed` containing block (defense-in-depth).
      this.style.position = 'fixed';
      this.style.left = '0px';
      this.style.top = '0px';
      this.style.right = 'auto';
      this.style.bottom = 'auto';
      this.style.maxHeight = '';
      this.style.overflowY = '';
      const mr = this.getBoundingClientRect();
      const cbLeft = mr.left;
      const cbTop = mr.top;
      const w = mr.width || 180;
      const h = mr.height || 160;

      let maxBottom = vh;
      if (typeof document !== 'undefined') {
        const omni = document.querySelector<HTMLElement>(
          '#floatingLayer .tmux-floating-widget[data-mobile-omni="1"]',
        );
        if (omni && !omni.hasAttribute('hidden')) {
          const omniCs = getComputedStyle(omni);
          if (omniCs.display !== 'none' && omniCs.visibility !== 'hidden') {
            const or = omni.getBoundingClientRect();
            if (or.height > 0 && or.top > pad * 2) {
              maxBottom = Math.min(maxBottom, or.top);
            }
          }
        }
      }

      let left = ar.right - w;
      if (left < pad) left = Math.min(ar.left, Math.max(pad, vw - w - pad));
      left = Math.max(pad, Math.min(left, vw - w - pad));

      const belowTop = ar.bottom + 4;
      const spaceBelow = maxBottom - pad - belowTop;
      const spaceAbove = ar.top - 4 - pad;
      const flipUp = h > spaceBelow && spaceAbove >= spaceBelow;
      let top = belowTop;
      if (flipUp) {
        const clampedH = Math.min(h, Math.max(96, spaceAbove));
        top = Math.max(pad, ar.top - 4 - clampedH);
        if (h > spaceAbove) {
          this.style.maxHeight = `${Math.max(96, Math.floor(spaceAbove))}px`;
          this.style.overflowY = 'auto';
        }
      } else if (h > spaceBelow && spaceBelow > 0) {
        this.style.maxHeight = `${Math.max(96, Math.floor(spaceBelow))}px`;
        this.style.overflowY = 'auto';
      }
      this.style.left = `${Math.round(left - cbLeft)}px`;
      this.style.top = `${Math.round(Math.max(pad, top) - cbTop)}px`;
      this.dataset.flipY = flipUp ? 'up' : 'down';
    } else {
      const mr = this.getBoundingClientRect();
      const w = mr.width || 180;
      const h = mr.height || 160;
      const clipEl = this.closest<HTMLElement>(
        '.pane-body, .imp-popup-body, .imp-feed-composer',
      );
      const clipRect = clipEl ? clipEl.getBoundingClientRect() : null;
      const minTop = clipRect ? Math.max(pad, clipRect.top) : pad;
      const maxBottom = clipRect ? Math.min(vh, clipRect.bottom) : vh;
      const minLeft = clipRect ? Math.max(pad, clipRect.left) : pad;
      const flipUp =
        ar.bottom + 4 + h > maxBottom - pad && ar.top - 4 - h >= minTop;
      this.style.position = 'absolute';
      this.style.top = flipUp ? 'auto' : 'calc(100% + 4px)';
      this.style.bottom = flipUp ? 'calc(100% + 4px)' : 'auto';
      this.dataset.flipY = flipUp ? 'up' : 'down';
      const overflowLeft = ar.right - w < minLeft;
      this.style.right = overflowLeft ? 'auto' : '0';
      this.style.left = overflowLeft ? '0' : 'auto';
    }
  }

  private _bindOpenListeners(): void {
    this._abort?.abort();
    if (typeof window === 'undefined') return;
    this._abort = new AbortController();
    const sig = this._abort.signal;

    window.addEventListener(
      'pointerdown',
      (e: PointerEvent) => {
        if (!this._open) return;
        const target = e.target as Node | null;
        if (
          isFeedbackInteractionTarget(target) ||
          isFeedbackOverlayActive()
        ) {
          return;
        }
        if (
          target &&
          (this.contains(target) || this._resolvedAnchor()?.contains(target))
        ) {
          return;
        }
        this.close(false);
      },
      {capture: true, signal: sig},
    );

    window.addEventListener(
      'keydown',
      (e: KeyboardEvent) => {
        if (!this._open || !this.isConnected || isFeedbackOverlayActive()) return;
        if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          this.close(true);
          return;
        }
        const enabled = this._enabledItems();
        if (!enabled.length) return;
        const cur = document.activeElement as HTMLButtonElement | null;
        const idx = cur ? enabled.indexOf(cur) : -1;
        if (e.key === 'ArrowDown') {
          e.preventDefault();
          enabled[(idx + 1 + enabled.length) % enabled.length].focus({
            preventScroll: true,
          });
        } else if (e.key === 'ArrowUp') {
          e.preventDefault();
          enabled[(idx <= 0 ? enabled.length : idx) - 1].focus({
            preventScroll: true,
          });
        } else if (e.key === 'Home') {
          e.preventDefault();
          enabled[0].focus({preventScroll: true});
        } else if (e.key === 'End') {
          e.preventDefault();
          enabled[enabled.length - 1].focus({preventScroll: true});
        }
      },
      {capture: true, signal: sig},
    );
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {items: []};
    const roleKind = cfg.role === 'listbox' ? 'listbox' : 'menu';
    const itemRole = roleKind === 'listbox' ? 'option' : 'menuitem';

    this.classList.add('imp-menu');
    if (cfg.className) {
      for (const token of cfg.className.split(/\s+/).filter(Boolean)) {
        this.classList.add(token);
      }
    }
    this.setAttribute('role', roleKind);
    if (cfg.ariaLabel) this.setAttribute('aria-label', cfg.ariaLabel);
    this.hidden = !this._open;
    this.classList.toggle('is-open', this._open);

    this.replaceChildren();
    this._itemEls = [];

    for (const item of cfg.items || []) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'imp-menu-item';
      if (item.danger) btn.classList.add('is-danger', 'danger');
      if (item.selected) btn.classList.add('is-selected');
      btn.setAttribute('role', itemRole);
      if (roleKind === 'listbox') {
        btn.setAttribute('aria-selected', item.selected ? 'true' : 'false');
      }
      if (item.id) btn.dataset.menuId = item.id;
      if (item.attrs) {
        for (const [k, v] of Object.entries(item.attrs)) {
          btn.setAttribute(k, v);
        }
      }
      btn.disabled = Boolean(item.disabled);
      btn.tabIndex = -1;

      if (item.icon) {
        const iconSpan = document.createElement('span');
        iconSpan.className = 'imp-menu-item-icon';
        if (item.icon instanceof Node) {
          iconSpan.appendChild(item.icon);
        } else {
          iconSpan.appendChild(createIcon(item.icon, 14));
        }
        btn.appendChild(iconSpan);
      }

      const lbl = document.createElement('span');
      lbl.className = 'imp-menu-item-label';
      lbl.textContent = String(item.label || '');
      btn.appendChild(lbl);

      btn.onclick = (e: MouseEvent) => {
        e.stopPropagation();
        if (btn.disabled) return;
        this.close(cfg.restoreFocusOnSelect === true);
        item.onSelect?.(item);
        cfg.onSelect?.(item);
      };

      this._itemEls.push(btn);
      this.appendChild(btn);
    }
  }
}

/**
 * Create an accessible floating `<imp-menu>` primitive.
 * @param {!Object} cfg Menu configuration options.
 * @return {!ImpMenu} Menu custom element.
 */
export function createMenu(cfg: MenuConfig): ImpMenu {
  const el = document.createElement('imp-menu') as ImpMenu;
  el.config = cfg;
  return el;
}
