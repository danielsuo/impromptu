/** M3 surface card custom element (`<imp-card>`). */
export class ImpCard extends HTMLElement {
  private _built = false;
  private _cfg: CardConfig = {};

  connectedCallback(): void {
    this.classList.add('imp-card');
    if (!this._built) this.render();
  }

  set config(cfg: CardConfig) {
    this._cfg = cfg || {};
    this.render();
  }

  get config(): CardConfig {
    return this._cfg;
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {};
    const tier = cfg.elevation || 'base';
    this.classList.add('imp-card');
    this.classList.remove('is-low', 'is-base', 'is-high');
    this.classList.add(`is-${tier}`);
    this.classList.toggle('is-interactive', Boolean(cfg.interactive || cfg.onClick));
    this.classList.toggle('is-selected', Boolean(cfg.selected));
    if (cfg.className) {
      for (const token of cfg.className.split(/\s+/).filter(Boolean)) {
        this.classList.add(token);
      }
    }

    if (cfg.interactive || cfg.onClick) {
      this.tabIndex = cfg.disabled ? -1 : 0;
      this.setAttribute('role', 'button');
      if (cfg.disabled) this.setAttribute('aria-disabled', 'true');
      else this.removeAttribute('aria-disabled');
      this.onclick = (e: MouseEvent) => {
        if (cfg.disabled) return;
        if (typeof cfg.onClick === 'function') cfg.onClick(e);
      };
      this.onkeydown = (e: KeyboardEvent) => {
        if (cfg.disabled) return;
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          this.click();
        }
      };
    } else {
      this.removeAttribute('tabindex');
      this.removeAttribute('role');
      this.onclick = null;
      this.onkeydown = null;
    }

    this.replaceChildren();
    if (cfg.title || cfg.subtitle || cfg.actions) {
      const hdr = document.createElement('div');
      hdr.className = 'imp-card-hdr';
      const headText = document.createElement('div');
      headText.className = 'imp-card-head-text';
      if (cfg.title) {
        const t = document.createElement('div');
        t.className = 'imp-card-title';
        t.textContent = String(cfg.title);
        headText.appendChild(t);
      }
      if (cfg.subtitle) {
        const sub = document.createElement('div');
        sub.className = 'imp-card-subtitle';
        sub.textContent = String(cfg.subtitle);
        headText.appendChild(sub);
      }
      hdr.appendChild(headText);
      if (cfg.actions) {
        const acts = document.createElement('div');
        acts.className = 'imp-card-actions';
        if (Array.isArray(cfg.actions)) {
          for (const node of cfg.actions) {
            if (node instanceof Node) acts.appendChild(node);
          }
        } else if (cfg.actions instanceof Node) {
          acts.appendChild(cfg.actions);
        }
        hdr.appendChild(acts);
      }
      this.appendChild(hdr);
    }

    if (cfg.body != null) {
      const body = document.createElement('div');
      body.className = 'imp-card-body';
      if (cfg.body instanceof Node) {
        body.appendChild(cfg.body);
      } else if (Array.isArray(cfg.body)) {
        for (const item of cfg.body) {
          if (item instanceof Node) body.appendChild(item);
        }
      } else {
        body.textContent = String(cfg.body);
      }
      this.appendChild(body);
    }

    if (cfg.footer != null) {
      const foot = document.createElement('div');
      foot.className = 'imp-card-footer';
      if (cfg.footer instanceof Node) foot.appendChild(cfg.footer);
      else foot.textContent = String(cfg.footer);
      this.appendChild(foot);
    }
  }
}

/**
 * Create an M3 surface `<imp-card>` container.
 * @param {!Object} cfg Card configuration options.
 * @return {!ImpCard} Card custom element.
 */
export function createCard(cfg: CardConfig): ImpCard {
  const el = document.createElement('imp-card') as ImpCard;
  el.config = cfg;
  return el;
}
