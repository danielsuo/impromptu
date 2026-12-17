import {createBadge} from './badge';
import {syncOrderedChildren} from './list';

interface CachedBoardLane {
  col: HTMLElement;
  title: HTMLElement;
  countWrap: HTMLElement;
  body: HTMLElement;
  emptyEl: HTMLElement | null;
  lastCountKey: string;
}

/** Lane column descriptor for `<imp-board>`. */
export interface BoardLane {
  id: string;
  label: string;
  tone?: 'neutral' | 'working' | 'idle' | 'stale' | 'offline';
}

/** Configuration options for `<imp-board>` lanes, items, and rendering. */
export interface BoardConfig<T = unknown> {
  lanes: readonly BoardLane[];
  items: readonly T[];
  getLane: (item: T) => string;
  getKey?: (item: T, index: number) => string;
  renderItem: (item: T, index: number) => Node;
  emptyLaneText?: string;
  className?: string;
  ariaLabel?: string;
}

/** Multi-lane kanban/column board custom element (`<imp-board>`). */
export class ImpBoard<T = unknown> extends HTMLElement {
  private _built = false;
  private _cfg: BoardConfig<T> = {
    lanes: [],
    items: [],
    getLane: () => '',
    renderItem: (item) => document.createTextNode(String(item)),
  };
  private _laneById = new Map<string, CachedBoardLane>();
  private _slotByKey = new Map<string, HTMLElement>();

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: BoardConfig<T>) {
    this._cfg = cfg || this._cfg;
    this.render();
  }

  get config(): BoardConfig<T> {
    return this._cfg;
  }

  set items(items: readonly T[]) {
    this._cfg = {...this._cfg, items: items || []};
    this.render();
  }

  set lanes(lanes: readonly BoardLane[]) {
    this._cfg = {...this._cfg, lanes: lanes || []};
    this.render();
  }

  render(): void {
    this._built = true;
    const activeInside =
      typeof document !== 'undefined' &&
      document.activeElement instanceof HTMLElement &&
      this.contains(document.activeElement)
        ? document.activeElement
        : null;
    const cfg = this._cfg;
    const nextClass = ['imp-board', cfg.className || '']
      .filter(Boolean)
      .join(' ');
    if (this.className !== nextClass) this.className = nextClass;
    this.setAttribute('role', 'region');
    if (cfg.ariaLabel) {
      if (this.getAttribute('aria-label') !== cfg.ariaLabel) {
        this.setAttribute('aria-label', cfg.ariaLabel);
      }
    } else {
      this.removeAttribute('aria-label');
    }

    const buckets = new Map<string, Array<{item: T; index: number}>>();
    for (const lane of cfg.lanes || []) {
      buckets.set(lane.id, []);
    }
    const items = cfg.items || [];
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      const laneId = cfg.getLane(item);
      const list = buckets.get(laneId);
      if (list) list.push({item, index: i});
    }

    const nextLaneMap = new Map<string, CachedBoardLane>();
    const nextSlotMap = new Map<string, HTMLElement>();
    const orderedLanes: HTMLElement[] = [];

    for (const lane of cfg.lanes || []) {
      const laneItems = buckets.get(lane.id) || [];
      let cached = this._laneById.get(lane.id);
      if (!cached) {
        const col = document.createElement('section');
        col.className = 'imp-board-lane';
        col.dataset.laneId = lane.id;

        const hdr = document.createElement('header');
        hdr.className = 'imp-board-lane-hdr';
        const title = document.createElement('span');
        title.className = 'imp-board-lane-title';
        const countWrap = document.createElement('span');
        countWrap.className = 'imp-board-lane-count';
        hdr.append(title, countWrap);

        const body = document.createElement('div');
        body.className = 'imp-board-lane-body';
        body.setAttribute('role', 'list');

        col.append(hdr, body);
        cached = {
          col,
          title,
          countWrap,
          body,
          emptyEl: null,
          lastCountKey: '',
        };
      }

      const nextAria = `${lane.label} (${laneItems.length})`;
      if (cached.col.getAttribute('aria-label') !== nextAria) {
        cached.col.setAttribute('aria-label', nextAria);
      }
      if (cached.title.textContent !== lane.label) {
        cached.title.textContent = lane.label;
      }
      const toneKey =
        lane.tone && lane.tone !== 'neutral' ? lane.tone : 'neutral';
      const countKey = `${laneItems.length}:${toneKey}`;
      if (cached.lastCountKey !== countKey) {
        cached.lastCountKey = countKey;
        cached.countWrap.replaceChildren(
          createBadge(
            String(laneItems.length),
            toneKey !== 'neutral' ? {variant: 'state', state: lane.tone} : {},
          ),
        );
      }

      if (!laneItems.length) {
        const emptyText = cfg.emptyLaneText || 'No items';
        if (!cached.emptyEl) {
          cached.emptyEl = document.createElement('div');
          cached.emptyEl.className = 'imp-board-empty';
        }
        if (cached.emptyEl.textContent !== emptyText) {
          cached.emptyEl.textContent = emptyText;
        }
        syncOrderedChildren(cached.body, [cached.emptyEl]);
      } else {
        cached.emptyEl = null;
        const orderedSlots: HTMLElement[] = [];
        for (let k = 0; k < laneItems.length; k++) {
          const entry = laneItems[k];
          const baseKey = cfg.getKey
            ? String(cfg.getKey(entry.item, entry.index))
            : `${lane.id}:${k}`;
          let key = baseKey;
          if (nextSlotMap.has(key)) {
            key = `${baseKey}#${entry.index}`;
          }
          let slot = this._slotByKey.get(key);
          if (!slot) {
            slot = document.createElement('div');
            slot.className = 'imp-board-item';
            slot.setAttribute('role', 'listitem');
          }
          if (cfg.getKey && slot.dataset.boardKey !== key) {
            slot.dataset.boardKey = key;
          }
          const rendered = cfg.renderItem(entry.item, entry.index);
          if (rendered instanceof Node && rendered.parentElement === slot) {
            // Reused child node in place.
          } else {
            slot.replaceChildren(rendered);
          }
          nextSlotMap.set(key, slot);
          orderedSlots.push(slot);
        }
        syncOrderedChildren(cached.body, orderedSlots);
      }

      nextLaneMap.set(lane.id, cached);
      orderedLanes.push(cached.col);
    }

    this._laneById = nextLaneMap;
    this._slotByKey = nextSlotMap;
    syncOrderedChildren(this, orderedLanes);

    if (
      activeInside &&
      this.contains(activeInside) &&
      document.activeElement !== activeInside
    ) {
      try {
        activeInside.focus({preventScroll: true});
      } catch {
        // Ignore focus restoration errors on non-focusable targets.
      }
    }
  }
}

/**
 * Create a multi-lane `<imp-board>` custom element.
 * @param {!Object} cfg Board configuration options.
 * @return {!ImpBoard} Board custom element.
 */
export function createBoard<T = unknown>(cfg: BoardConfig<T>): ImpBoard<T> {
  const el = document.createElement('imp-board') as ImpBoard<T>;
  el.config = cfg;
  return el;
}
