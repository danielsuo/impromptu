import {createStateCard} from './state';

/**
 * Reconcile ordered child elements in-place without detaching/re-attaching
 * unchanged siblings, preserving DOM identity, focus, and nested scroll offsets.
 */
export function syncOrderedChildren(
  parent: HTMLElement,
  desired: readonly HTMLElement[],
): void {
  const active =
    typeof document !== 'undefined' ? document.activeElement : null;
  const desiredSet = new Set<Node>(desired);
  for (let i = parent.childNodes.length - 1; i >= 0; i--) {
    const ch = parent.childNodes[i];
    if (!desiredSet.has(ch)) {
      parent.removeChild(ch);
    }
  }
  for (let i = 0; i < desired.length; i++) {
    const target = desired[i];
    const cur = parent.children[i] as HTMLElement | undefined;
    if (cur !== target) {
      const hadFocus = Boolean(active && target.contains(active));
      parent.insertBefore(target, cur || null);
      if (hadFocus && active instanceof HTMLElement && document.activeElement !== active) {
        try {
          active.focus({preventScroll: true});
        } catch {
          // Ignore focus failures on detached/unfocusable nodes.
        }
      }
    }
  }
}

/** Configuration options for `<imp-list>` keyed rendering and empty/loading states. */
export interface ListConfig<T = unknown> {
  items: readonly T[];
  getKey: (item: T, index: number) => string;
  renderItem: (item: T, index: number) => Node;
  empty?: StateCardConfig | string;
  loading?: boolean;
  loadingText?: string;
  className?: string;
  ariaLabel?: string;
  gap?: 'none' | 'sm' | 'md';
}

/** Keyed list container custom element (`<imp-list>`) with empty/loading states. */
export class ImpList<T = unknown> extends HTMLElement {
  private _built = false;
  private _cfg: ListConfig<T> = {
    items: [],
    getKey: (_item, idx) => String(idx),
    renderItem: (item) => document.createTextNode(String(item)),
  };
  private _nodeByKey = new Map<string, HTMLElement>();

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: ListConfig<T>) {
    this._cfg = cfg || this._cfg;
    this.render();
  }

  get config(): ListConfig<T> {
    return this._cfg;
  }

  set items(items: readonly T[]) {
    this._cfg = {...this._cfg, items: items || []};
    this.render();
  }

  get items(): readonly T[] {
    return this._cfg.items;
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg;
    const nextCls = [
      'imp-list',
      cfg.gap ? `imp-list-gap-${cfg.gap}` : '',
      cfg.className || '',
    ]
      .filter(Boolean)
      .join(' ');
    if (this.className !== nextCls) this.className = nextCls;
    if (this.getAttribute('role') !== 'list') this.setAttribute('role', 'list');
    if (cfg.ariaLabel) {
      if (this.getAttribute('aria-label') !== cfg.ariaLabel) {
        this.setAttribute('aria-label', cfg.ariaLabel);
      }
    } else if (this.hasAttribute('aria-label')) {
      this.removeAttribute('aria-label');
    }

    if (cfg.loading) {
      this._nodeByKey.clear();
      this.replaceChildren(
        createStateCard({
          state: 'loading',
          title: cfg.loadingText || 'Loading…',
        }),
      );
      return;
    }

    const items = cfg.items || [];
    if (!items.length) {
      this._nodeByKey.clear();
      const emptyCfg: StateCardConfig =
        typeof cfg.empty === 'string'
          ? {state: 'empty', title: cfg.empty}
          : cfg.empty || {state: 'empty', title: 'Nothing here yet'};
      this.replaceChildren(createStateCard(emptyCfg));
      return;
    }

    const nextMap = new Map<string, HTMLElement>();
    const ordered: HTMLElement[] = [];
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      const key = String(cfg.getKey(item, i));
      let wrapper = this._nodeByKey.get(key);
      const rendered = cfg.renderItem(item, i);
      if (!wrapper) {
        wrapper = document.createElement('div');
        wrapper.className = 'imp-list-item';
        wrapper.setAttribute('role', 'listitem');
        wrapper.dataset.listKey = key;
      }
      if (
        rendered instanceof HTMLElement &&
        rendered.parentElement === wrapper
      ) {
        // Reused child node in place.
      } else {
        wrapper.replaceChildren(rendered);
      }
      nextMap.set(key, wrapper);
      ordered.push(wrapper);
    }

    this._nodeByKey = nextMap;
    syncOrderedChildren(this, ordered);
  }
}

/**
 * Create a keyed `<imp-list>` container with empty and loading states.
 * @param {!Object} cfg List configuration options.
 * @return {!ImpList} List custom element.
 */
export function createList<T = unknown>(cfg: ListConfig<T>): ImpList<T> {
  const el = document.createElement('imp-list') as ImpList<T>;
  el.config = cfg;
  return el;
}
