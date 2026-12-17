/** Floating action button custom element (`<imp-fab>`). */
export class ImpFab extends HTMLElement {
  private _built = false;
  private _cfg: FabConfig = {};

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: FabConfig) {
    this._cfg = cfg || {};
    this.render();
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {};
    this.innerHTML = '';
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-fab';
    btn.textContent = cfg.label ?? this.getAttribute('label') ?? '+';
    const title = cfg.title ?? this.getAttribute('title') ?? 'New';
    btn.title = title;
    btn.setAttribute('aria-label', title);
    if (typeof cfg.onClick === 'function') {
      btn.onclick = cfg.onClick;
    }
    this.appendChild(btn);
  }
}

/**
 * Create a floating action button element.
 * @param {!Object} cfg Floating action button configuration.
 * @return {!HTMLElement} Floating action button custom element.
 */
export function createFab(cfg: FabConfig): ImpFab {
  const el = document.createElement('imp-fab') as ImpFab;
  el.config = cfg;
  return el;
}
