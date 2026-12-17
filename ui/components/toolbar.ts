/** Child item accepted by `ImpToolbar.setItems`. */
export type ToolbarItem = Node | string;

/** Flexible left/right toolbar custom element for Impromptu panes. */
export class ImpToolbar extends HTMLElement {
  connectedCallback(): void {
    if (!this.classList.contains('imp-toolbar')) this.classList.add('imp-toolbar');
    if (!this.hasAttribute('role')) this.setAttribute('role', 'toolbar');
    if (!this.hasAttribute('aria-label')) {
      this.setAttribute('aria-label', this.getAttribute('aria-label') || 'Toolbar');
    }
  }

  setItems(
    leftItems: Array<ToolbarItem | null | undefined> = [],
    rightItems: Array<ToolbarItem | null | undefined> = [],
    opts?: ToolbarOptions,
  ): void {
    this.innerHTML = '';
    this.className = 'imp-toolbar';
    this.setAttribute('role', 'toolbar');
    const lbl = opts?.ariaLabel || this.getAttribute('aria-label') || 'Toolbar';
    this.setAttribute('aria-label', lbl);
    for (const item of leftItems) {
      if (item) this.appendChild(typeof item === 'string' ? document.createTextNode(item) : item);
    }
    if (rightItems.length) {
      const sp = document.createElement('span');
      sp.className = 'imp-spacer';
      this.appendChild(sp);
      for (const item of rightItems) {
        if (item) this.appendChild(typeof item === 'string' ? document.createTextNode(item) : item);
      }
    }
  }
}

/**
 * Create a pane toolbar element with left and right-aligned items.
 * @param {!Array<*>=} leftItems Left-aligned toolbar nodes or text.
 * @param {!Array<*>=} rightItems Right-aligned toolbar nodes or text.
 * @param {!Object=} opts Optional toolbar options (`ariaLabel`).
 * @return {!HTMLElement} Toolbar custom element.
 */
export function createToolbar(
  leftItems: Array<ToolbarItem | null | undefined> = [],
  rightItems: Array<ToolbarItem | null | undefined> = [],
  opts?: ToolbarOptions,
): ImpToolbar {
  const el = document.createElement('imp-toolbar') as ImpToolbar;
  el.setItems(leftItems, rightItems, opts);
  return el;
}
