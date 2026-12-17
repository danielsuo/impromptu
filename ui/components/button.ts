import {createIcon} from './icon';

/** Accessible button custom element (`<imp-button>`). */
export class ImpButton extends HTMLElement {
  private _built = false;
  private _cfg: ButtonConfig = {label: ''};
  private _btnEl: HTMLButtonElement | null = null;

  connectedCallback(): void {
    this.classList.add('imp-button-host');
    if (!this._built) this.render();
  }

  set config(cfg: ButtonConfig) {
    this._cfg = cfg || {label: ''};
    this.render();
  }

  get config(): ButtonConfig {
    return this._cfg;
  }

  get buttonElement(): HTMLButtonElement | null {
    return this._btnEl;
  }

  override click(): void {
    if (this._btnEl) {
      this._btnEl.click();
    } else {
      super.click();
    }
  }

  setLoading(loading: boolean): void {
    this._cfg = {...this._cfg, loading};
    this.render();
  }

  setPressed(pressed: boolean | undefined): void {
    this._cfg = {...this._cfg, pressed};
    this.render();
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {label: ''};
    const variant = cfg.variant || 'tonal';
    const size = cfg.size || 'md';
    const btn = this._btnEl || document.createElement('button');
    this._btnEl = btn;
    btn.type = cfg.type || 'button';
    btn.className = `imp-btn imp-btn-${variant} imp-btn-${size}`;
    if (cfg.className) {
      for (const token of cfg.className.split(/\s+/).filter(Boolean)) {
        btn.classList.add(token);
      }
    }
    if (cfg.id) btn.id = cfg.id;
    btn.disabled = Boolean(cfg.disabled || cfg.loading);
    btn.classList.toggle('is-loading', Boolean(cfg.loading));
    if (cfg.loading) {
      btn.setAttribute('aria-busy', 'true');
    } else {
      btn.removeAttribute('aria-busy');
    }
    if (typeof cfg.pressed === 'boolean') {
      btn.setAttribute('aria-pressed', cfg.pressed ? 'true' : 'false');
    } else {
      btn.removeAttribute('aria-pressed');
    }
    if (cfg.ariaLabel) btn.setAttribute('aria-label', cfg.ariaLabel);
    else btn.removeAttribute('aria-label');
    if (cfg.title) btn.title = cfg.title;
    else btn.removeAttribute('title');
    btn.onclick = (e: MouseEvent) => {
      if (btn.disabled) return;
      if (typeof cfg.onClick === 'function') cfg.onClick(e);
    };

    btn.replaceChildren();
    if (cfg.loading) {
      btn.appendChild(createIcon('loading', size === 'sm' ? 14 : 16));
    } else if (cfg.icon) {
      if (cfg.icon instanceof Node) {
        btn.appendChild(cfg.icon);
      } else {
        btn.appendChild(createIcon(cfg.icon, size === 'sm' ? 14 : 16));
      }
    }
    if (cfg.label) {
      const span = document.createElement('span');
      span.className = 'imp-btn-label';
      span.textContent = String(cfg.label);
      btn.appendChild(span);
    }

    if (btn.parentElement !== this) {
      this.replaceChildren(btn);
    }
  }
}

/**
 * Create an accessible `<imp-button>` primitive with tonal/filled/outlined/ghost/danger variants.
 * @param {!Object} cfg Button configuration options.
 * @return {!ImpButton} Button custom element.
 */
export function createButton(cfg: ButtonConfig): ImpButton {
  const el = document.createElement('imp-button') as ImpButton;
  el.config = cfg;
  return el;
}
