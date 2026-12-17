import {createIcon} from './icon';
import {syncOrderedChildren} from './list';
import {createStateCard} from './state';

/** Column descriptor for `<imp-table>` cells, sorting, and formatting. */
export interface TableColumn<T = Record<string, unknown>> {
  key: string;
  label: string;
  numeric?: boolean;
  sortable?: boolean;
  align?: 'left' | 'center' | 'right';
  width?: string;
  value?: (row: T) => string | number | boolean | null | undefined;
  render?: (row: T) => Node | string | number | null | undefined;
}

/** Configuration options for `<imp-table>` data, sorting, and row callbacks. */
export interface TableConfig<T = Record<string, unknown>> {
  columns: ReadonlyArray<TableColumn<T>>;
  rows: readonly T[];
  getKey?: (row: T, index: number) => string;
  rowClass?: (row: T, index: number) => string | readonly string[] | undefined;
  sortKey?: string;
  sortDir?: 'asc' | 'desc';
  onSort?: (key: string, dir: 'asc' | 'desc') => void;
  onRowClick?: (row: T, index: number) => void;
  emptyText?: string;
  caption?: string;
  className?: string;
}

/** Responsive, sortable table custom element (`<imp-table>`) with tabular numerals and honest nulls. */
export class ImpTable<T = Record<string, unknown>> extends HTMLElement {
  private _built = false;
  private _cfg: TableConfig<T> = {columns: [], rows: []};
  private _sortKey = '';
  private _sortDir: 'asc' | 'desc' = 'asc';
  private _tableEl: HTMLTableElement | null = null;
  private _captionEl: HTMLTableCaptionElement | null = null;
  private _theadEl: HTMLTableSectionElement | null = null;
  private _tbodyEl: HTMLTableSectionElement | null = null;
  private _emptyEl: HTMLElement | null = null;
  private _colSig = '';
  private _sortControls = new Map<
    string,
    {th: HTMLTableCellElement; iconSlot: HTMLSpanElement}
  >();
  private _rowByKey = new Map<string, HTMLTableRowElement>();
  private _rowMeta = new Map<string, {row: T; index: number}>();

  connectedCallback(): void {
    if (!this._built) this.render();
  }

  set config(cfg: TableConfig<T>) {
    this._cfg = cfg || {columns: [], rows: []};
    this._sortKey = this._cfg.sortKey || '';
    this._sortDir = this._cfg.sortDir || 'asc';
    this.render();
  }

  get config(): TableConfig<T> {
    return this._cfg;
  }

  set rows(rows: readonly T[]) {
    this._cfg = {...this._cfg, rows: rows || []};
    this.render();
  }

  private _rawValue(
    col: TableColumn<T>,
    row: T,
  ): string | number | boolean | null | undefined {
    if (typeof col.value === 'function') return col.value(row);
    if (row && typeof row === 'object') {
      const rec = row as Record<string, unknown>;
      const v = rec[col.key];
      if (
        typeof v === 'string' ||
        typeof v === 'number' ||
        typeof v === 'boolean' ||
        v == null
      ) {
        return v;
      }
      return String(v);
    }
    return undefined;
  }

  private _sortedRows(): readonly T[] {
    const rows = this._cfg.rows || [];
    if (!this._sortKey || typeof this._cfg.onSort === 'function') return rows;
    const col = this._cfg.columns.find((c) => c.key === this._sortKey);
    if (!col) return rows;
    const dir = this._sortDir === 'desc' ? -1 : 1;
    return [...rows].sort((a, b) => {
      const av = this._rawValue(col, a);
      const bv = this._rawValue(col, b);
      if (av == null && bv == null) return 0;
      if (av == null) return 1;
      if (bv == null) return -1;
      if (typeof av === 'number' && typeof bv === 'number') {
        return (av - bv) * dir;
      }
      return (
        String(av).localeCompare(String(bv), undefined, {numeric: true}) * dir
      );
    });
  }

  private _buildThead(cfg: TableConfig<T>): HTMLTableSectionElement {
    const thead = document.createElement('thead');
    const hdrRow = document.createElement('tr');
    this._sortControls.clear();
    for (const col of cfg.columns) {
      const th = document.createElement('th');
      th.scope = 'col';
      if (col.width) th.style.width = col.width;
      const align = col.align || (col.numeric ? 'right' : 'left');
      th.dataset.align = align;
      if (col.numeric) th.classList.add('is-numeric');

      if (col.sortable) {
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'imp-table-sort-btn';
        const lbl = document.createElement('span');
        lbl.textContent = col.label;
        const iconSlot = document.createElement('span');
        iconSlot.className = 'imp-table-sort-icon';
        btn.append(lbl, iconSlot);
        btn.onclick = () => {
          const nextDir: 'asc' | 'desc' =
            this._sortKey === col.key && this._sortDir === 'asc'
              ? 'desc'
              : 'asc';
          this._sortKey = col.key;
          this._sortDir = nextDir;
          if (typeof this._cfg.onSort === 'function') {
            this._cfg.onSort(col.key, nextDir);
          } else {
            this.render();
          }
        };
        th.appendChild(btn);
        this._sortControls.set(col.key, {th, iconSlot});
      } else {
        th.textContent = col.label;
      }
      hdrRow.appendChild(th);
    }
    thead.appendChild(hdrRow);
    return thead;
  }

  private _syncSortHeaders(): void {
    for (const [key, ctrl] of this._sortControls) {
      const activeSort = this._sortKey === key;
      const ariaSort = activeSort
        ? this._sortDir === 'desc'
          ? 'descending'
          : 'ascending'
        : 'none';
      if (ctrl.th.getAttribute('aria-sort') !== ariaSort) {
        ctrl.th.setAttribute('aria-sort', ariaSort);
      }
      const nextDirKey =
        activeSort && this._sortDir === 'desc' ? 'desc' : 'asc';
      if (ctrl.iconSlot.dataset.sortIcon !== nextDirKey) {
        ctrl.iconSlot.dataset.sortIcon = nextDirKey;
        ctrl.iconSlot.replaceChildren(
          createIcon(
            nextDirKey === 'desc' ? 'chevron-down' : 'chevron-right',
            12,
          ),
        );
      }
    }
  }

  private _updateRow(
    tr: HTMLTableRowElement,
    key: string,
    row: T,
    index: number,
    cfg: TableConfig<T>,
  ): void {
    tr.dataset.rowKey = key;

    const classes: string[] = [];
    if (typeof cfg.rowClass === 'function') {
      const extra = cfg.rowClass(row, index);
      const clsList = Array.isArray(extra)
        ? extra
        : typeof extra === 'string'
          ? extra.split(/\s+/)
          : [];
      for (const c of clsList) {
        if (c) classes.push(c);
      }
    }
    const clickable = typeof cfg.onRowClick === 'function';
    if (clickable) classes.push('is-clickable');
    const nextClass = classes.join(' ');
    if (tr.className !== nextClass) tr.className = nextClass;

    if (clickable) {
      if (tr.tabIndex !== 0) tr.tabIndex = 0;
      if (!tr.onclick) {
        tr.onclick = () => {
          const m = this._rowMeta.get(key);
          if (m) this._cfg.onRowClick?.(m.row, m.index);
        };
        tr.onkeydown = (e: KeyboardEvent) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            const m = this._rowMeta.get(key);
            if (m) this._cfg.onRowClick?.(m.row, m.index);
          }
        };
      }
    } else if (tr.onclick) {
      tr.removeAttribute('tabindex');
      tr.onclick = null;
      tr.onkeydown = null;
    }

    const cols = cfg.columns;
    while (tr.children.length > cols.length) {
      tr.lastElementChild?.remove();
    }
    for (let c = 0; c < cols.length; c++) {
      const col = cols[c];
      let td = tr.children[c] as HTMLTableCellElement | undefined;
      if (!td) {
        td = document.createElement('td');
        tr.appendChild(td);
      }
      if (td.dataset.colLabel !== col.label) td.dataset.colLabel = col.label;
      const align = col.align || (col.numeric ? 'right' : 'left');
      if (td.dataset.align !== align) td.dataset.align = align;
      td.classList.toggle('is-numeric', Boolean(col.numeric));
      td.classList.toggle('imp-num', Boolean(col.numeric));

      const rendered =
        typeof col.render === 'function'
          ? col.render(row)
          : this._rawValue(col, row);
      if (rendered instanceof Node) {
        if (rendered.parentElement !== td) {
          td.replaceChildren(rendered);
        }
      } else if (rendered == null || rendered === '') {
        if (
          !(
            td.childElementCount === 1 &&
            td.firstElementChild?.classList.contains('imp-null')
          )
        ) {
          const dash = document.createElement('span');
          dash.className = 'imp-null';
          dash.textContent = '—';
          td.replaceChildren(dash);
        }
      } else {
        const text = String(rendered);
        if (td.childElementCount > 0 || td.textContent !== text) {
          td.textContent = text;
        }
      }
    }
  }

  render(): void {
    this._built = true;
    const cfg = this._cfg;
    const nextWrapClass = ['imp-table-wrap', cfg.className || '']
      .filter(Boolean)
      .join(' ');
    if (this.className !== nextWrapClass) this.className = nextWrapClass;

    const rows = this._sortedRows();
    if (!rows.length) {
      this._rowByKey.clear();
      this._rowMeta.clear();
      this._tableEl = null;
      this._captionEl = null;
      this._theadEl = null;
      this._tbodyEl = null;
      this._colSig = '';
      this._sortControls.clear();
      const emptyTitle = cfg.emptyText || 'No rows to display';
      if (!this._emptyEl) {
        this._emptyEl = createStateCard({
          state: 'empty',
          title: emptyTitle,
        });
      } else {
        const titleEl = this._emptyEl.querySelector('.imp-state-title');
        if (titleEl && titleEl.textContent !== emptyTitle) {
          titleEl.textContent = emptyTitle;
        }
      }
      syncOrderedChildren(this, [this._emptyEl]);
      return;
    }

    this._emptyEl = null;
    if (!this._tableEl) {
      this._tableEl = document.createElement('table');
      this._tableEl.className = 'imp-table';
    }
    const table = this._tableEl;

    if (cfg.caption) {
      if (!this._captionEl) {
        this._captionEl = document.createElement('caption');
        this._captionEl.className = 'imp-table-caption';
      }
      if (this._captionEl.textContent !== cfg.caption) {
        this._captionEl.textContent = cfg.caption;
      }
    } else {
      this._captionEl = null;
    }

    const colSig = cfg.columns
      .map(
        (c) =>
          `${c.key}|${c.label}|${c.sortable ? 1 : 0}|${c.numeric ? 1 : 0}|${c.align || ''}|${c.width || ''}`,
      )
      .join('\0');
    if (!this._theadEl || this._colSig !== colSig) {
      this._colSig = colSig;
      this._theadEl = this._buildThead(cfg);
    }
    this._syncSortHeaders();

    if (!this._tbodyEl) {
      this._tbodyEl = document.createElement('tbody');
    }
    const tbody = this._tbodyEl;
    const nextRowMap = new Map<string, HTMLTableRowElement>();
    const nextMetaMap = new Map<string, {row: T; index: number}>();
    const orderedRows: HTMLTableRowElement[] = [];

    for (let i = 0; i < rows.length; i++) {
      const row = rows[i];
      const baseKey = cfg.getKey ? String(cfg.getKey(row, i)) : String(i);
      let key = baseKey;
      if (nextRowMap.has(key)) {
        key = `${baseKey}#${i}`;
      }
      let tr = this._rowByKey.get(key);
      if (!tr) {
        tr = document.createElement('tr');
      }
      nextMetaMap.set(key, {row, index: i});
      this._updateRow(tr, key, row, i, cfg);
      nextRowMap.set(key, tr);
      orderedRows.push(tr);
    }
    this._rowByKey = nextRowMap;
    this._rowMeta = nextMetaMap;
    syncOrderedChildren(tbody, orderedRows);

    const tableChildren: HTMLElement[] = [];
    if (this._captionEl) tableChildren.push(this._captionEl);
    tableChildren.push(this._theadEl, tbody);
    syncOrderedChildren(table, tableChildren);
    syncOrderedChildren(this, [table]);
  }
}

/**
 * Create a responsive sortable `<imp-table>` custom element.
 * @param {!Object} cfg Table configuration options.
 * @return {!ImpTable} Table custom element.
 */
export function createTable<T = Record<string, unknown>>(
  cfg: TableConfig<T>,
): ImpTable<T> {
  const el = document.createElement('imp-table') as ImpTable<T>;
  el.config = cfg;
  return el;
}
