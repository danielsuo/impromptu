/**
 * Check whether a DOM node is itself interactive or contains an interactive control.
 * @param {!Node} node Candidate leading, tag, or trailing DOM node.
 * @return {boolean} True when the node contains interactive semantics.
 */
function rowNodeIsInteractive(node: Node): boolean {
  if (!(node instanceof HTMLElement)) return false;
  const tag = node.tagName;
  if (tag === 'BUTTON' || tag === 'A' || tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA') {
    return true;
  }
  if (node.getAttribute('role') === 'button') return true;
  return Boolean(node.querySelector('button, a[href], input, select, textarea, [role="button"]'));
}

/** Selectable list row custom element (`<imp-row>`). */
export class ImpRow extends HTMLElement {
  private _built = false;
  private _cfg: ItemRowConfig = {};
  private _triggerBtn: HTMLButtonElement | null = null;

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: ItemRowConfig) {
    this._cfg = cfg || {};
    this.render();
  }

  override click(): void {
    if (this._triggerBtn) {
      this._triggerBtn.click();
      return;
    }
    super.click();
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg || {};
    this.innerHTML = '';
    this._triggerBtn = null;

    this.className = `imp-row${cfg.selected ? ' selected' : ''}${cfg.onClick ? ' interactive' : ''}`;
    this.removeAttribute('role');
    this.removeAttribute('tabindex');
    this.onclick = null;
    this.onkeydown = null;

    const surface = document.createElement('article');
    surface.className = 'imp-row-surface';

    const top = document.createElement('div');
    top.className = 'imp-row-top';

    if (cfg.onClick) {
      const onClick = cfg.onClick;
      const leadIsInteractive = cfg.leading ? rowNodeIsInteractive(cfg.leading) : false;
      if (cfg.leading && leadIsInteractive) {
        if (cfg.leading instanceof HTMLElement) cfg.leading.classList.add('imp-row-control');
        top.appendChild(cfg.leading);
      }

      const trigger = document.createElement('button');
      trigger.type = 'button';
      trigger.className = 'imp-row-trigger';
      const pressed = cfg.pressed !== undefined ? cfg.pressed : cfg.selected;
      if (pressed !== undefined) {
        trigger.setAttribute('aria-pressed', pressed ? 'true' : 'false');
      }
      if (cfg.ariaLabel) {
        trigger.setAttribute('aria-label', cfg.ariaLabel);
      }
      if (cfg.leading && !leadIsInteractive) {
        trigger.appendChild(cfg.leading);
      }
      if (cfg.title != null) {
        const ttl = document.createElement(cfg.monoTitle ? 'code' : 'strong');
        ttl.className = 'imp-row-title';
        ttl.textContent = String(cfg.title);
        trigger.appendChild(ttl);
      } else if (!cfg.ariaLabel && !cfg.leading) {
        trigger.setAttribute('aria-label', 'Select item');
      }
      trigger.onclick = (e: MouseEvent) => onClick(e);
      this._triggerBtn = trigger;
      top.appendChild(trigger);
    } else {
      if (cfg.leading) top.appendChild(cfg.leading);
      if (cfg.title != null) {
        const ttl = document.createElement(cfg.monoTitle ? 'code' : 'strong');
        ttl.className = 'imp-row-title';
        ttl.textContent = String(cfg.title);
        top.appendChild(ttl);
      }
    }

    if (Array.isArray(cfg.tags)) {
      for (const t of cfg.tags) {
        if (!t) continue;
        if (t instanceof HTMLElement && rowNodeIsInteractive(t)) {
          t.classList.add('imp-row-control');
        }
        top.appendChild(t);
      }
    }

    const sp = document.createElement('span');
    sp.className = 'imp-spacer';
    top.appendChild(sp);

    if (cfg.trailing) {
      if (cfg.trailing instanceof HTMLElement && rowNodeIsInteractive(cfg.trailing)) {
        cfg.trailing.classList.add('imp-row-control');
      }
      top.appendChild(cfg.trailing);
    }

    surface.appendChild(top);

    if (cfg.subtitle) {
      const sub = document.createElement('div');
      sub.className = 'imp-row-sub';
      sub.textContent = String(cfg.subtitle);
      surface.appendChild(sub);
    }
    if (cfg.extra) {
      if (cfg.extra instanceof HTMLElement) {
        cfg.extra.classList.add('imp-row-extra');
        if (rowNodeIsInteractive(cfg.extra)) cfg.extra.classList.add('imp-row-control');
      }
      surface.appendChild(cfg.extra);
    }

    this.appendChild(surface);
  }
}

/**
 * Create a selectable list row element.
 * @param {!Object} cfg List row configuration.
 * @return {!HTMLElement} List row custom element.
 */
export function createItemRow(cfg: ItemRowConfig): ImpRow {
  const el = document.createElement('imp-row') as ImpRow;
  el.config = cfg;
  return el;
}
