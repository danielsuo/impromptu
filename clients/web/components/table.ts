// Flagship Exemplar #11: <imp-table> — CSS-Grid 100k virtualized data grid (clients/web/SPEC.md).

import type { CommandSpec, JsonSchema } from '../core/dispatch';
import { type Capability, defaultUndoStack } from '../core/doors';
import { type DrivableHandle, type JsonObject, type JsonValue, attachDrivable } from '../core/drivable';
import { isEditableElement, isElementInert, registerEscapePreemptor } from '../core/focus';
import { type FormatKind, MISSING_VALUE, copyText, formatNumber, formatValue } from '../core/format';
import { isProtoKey, own } from '../core/layout';
import type { QueryCompleteness, QueryResult } from '../core/mount';
import { attachPress } from '../core/press';
import { type Virtualizer, createVirtualizer } from '../core/virtual';
import { createVisibleResizeObserver, isInInactivePane } from './scroll_helpers';

export type { FormatKind, JsonObject, JsonValue, QueryCompleteness, QueryResult };
export const IMP_TABLE_TAG = 'imp-table';
export type TableSelectionMode = 'none' | 'single' | 'multi';
export type TableSortDir = 'asc' | 'desc';
export interface TableSortKey { readonly id: string; readonly dir: TableSortDir; }

export interface TableColumn<T = JsonObject> {
  readonly id: string;
  readonly header: string;
  readonly field?: string;
  readonly width?: number | 'flex';
  readonly minWidth?: number;
  readonly maxWidth?: number;
  readonly align?: 'start' | 'end';
  readonly format?: FormatKind;
  readonly unit?: string;
  readonly tz?: 'local' | 'utc' | string;
  readonly pin?: 'start' | 'end';
  readonly sortable?: boolean;
  readonly editable?: boolean;
  readonly resizable?: boolean;
  readonly cell?: (row: T) => HTMLElement | string;
}

export interface TableProps<T = JsonObject> {
  readonly columns: readonly TableColumn<T>[];
  readonly rows: readonly T[] | QueryResult<T>;
  readonly rowKey?: string;
  readonly sort?: readonly TableSortKey[];
  readonly selection?: TableSelectionMode;
  readonly selectedKeys?: readonly string[];
  readonly rowHeight?: number;
  readonly loading?: boolean;
  readonly error?: string | null;
  readonly emptyLabel?: string;
}

export interface TableSortDetail { readonly sort: readonly TableSortKey[]; }
export interface TableSelectDetail { readonly keys: readonly string[]; }
export interface TableActivateDetail { readonly id: 'activate'; readonly itemKey: string; }
export interface TableEditDetail {
  readonly itemKey: string; readonly columnId: string; readonly field: string;
  readonly value: JsonValue; readonly previousValue: JsonValue; readonly undo: () => void;
}
export interface TableCopyDetail { readonly tsv: string; readonly rowCount: number; readonly copied: boolean; }
export interface TableLoadMoreDetail { readonly totalKnown: number; readonly nextCursor: string | null; readonly completeness: QueryCompleteness; }

interface PinInfo { readonly side: 'start' | 'end'; readonly offset: number; readonly edge: boolean; }
interface ColWindow { readonly pins: ReadonlyMap<string, PinInfo>; readonly template: string; readonly minWidth: number; }
interface LiveRow { readonly el: HTMLDivElement; cells: HTMLDivElement[]; }
interface ActiveEdit { readonly key: string; readonly colId: string; readonly input: HTMLInputElement; readonly ac: AbortController; }

const NUMERIC_FORMATS = new Set<FormatKind>(['number', 'compact', 'si', 'bytes', 'iec', 'percent', 'rate', 'duration']);
const FORMULA_PREFIX = /^\s*[=+@-]/;
const SIGNED_NUMBER = /^\s*[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?\s*$/;
const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: 'variant' });
const ElementBase: typeof HTMLElement = typeof HTMLElement !== 'undefined' ? HTMLElement : (class {} as unknown as typeof HTMLElement);
let undoSeq = 0;

const isMissing = (v: unknown): boolean => v == null || (typeof v === 'number' && Number.isNaN(v));
const isNumericCol = <T>(c: TableColumn<T>): boolean => Boolean(c.format && NUMERIC_FORMATS.has(c.format));
const asRecord = (v: unknown): Record<string, unknown> => (v && typeof v === 'object' ? (v as Record<string, unknown>) : {});
const clamp = (v: number, lo: number, hi: number): number => Math.min(hi, Math.max(lo, v));

function readField(row: unknown, field: string): unknown {
  const rec = asRecord(row);
  if (isProtoKey(field)) return undefined;
  if (own(rec, field)) return rec[field];
  if (!field.includes('.')) return undefined;
  let cur: unknown = rec;
  for (const seg of field.split('.')) {
    if (!seg || isProtoKey(seg) || !cur || typeof cur !== 'object' || !own(cur, seg)) return undefined;
    cur = (cur as Record<string, unknown>)[seg];
  }
  return cur;
}

function attr(el: Element, name: string, value: string | null): void {
  if (value === null) el.removeAttribute(name);
  else if (el.getAttribute(name) !== value) el.setAttribute(name, value);
}

function el<K extends keyof HTMLElementTagNameMap>(doc: Document, tag: K, part?: string, role?: string, text?: string): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  if (part) node.dataset['part'] = part;
  if (role) node.setAttribute('role', role);
  if (text !== undefined) node.textContent = text;
  return node;
}

export function clampColumnWidth(px: number, minWidth = 64, maxWidth = 960): number {
  const lo = minWidth > 24 ? Math.round(minWidth) : 64, hi = maxWidth >= lo ? Math.round(maxWidth) : Math.max(lo, 960);
  return clamp(Number.isFinite(px) ? Math.round(px) : lo, lo, hi);
}

export function compareCellValues(a: unknown, b: unknown, dir: TableSortDir = 'asc'): number {
  const ma = isMissing(a), mb = isMissing(b);
  if (ma || mb) return ma === mb ? 0 : ma ? 1 : -1;
  const rank = (v: unknown): number => (typeof v === 'number' ? 0 : typeof v === 'boolean' ? 1 : 2);
  const diff = rank(a) - rank(b) || (
    typeof a === 'number' ? (a < (b as number) ? -1 : a > (b as number) ? 1 : 0)
    : typeof a === 'boolean' ? Number(a) - Number(b)
    : collator.compare(String(a), String(b))
  );
  return dir === 'desc' ? -diff : diff;
}

export function nextSortState(current: readonly TableSortKey[], id: string, append: boolean): TableSortKey[] {
  const idx = current.findIndex((s) => s.id === id);
  if (!append) return current.length === 1 && idx === 0 ? (current[0]!.dir === 'asc' ? [{ id, dir: 'desc' }] : []) : [{ id, dir: 'asc' }];
  if (idx < 0) return [...current, { id, dir: 'asc' }];
  return current[idx]!.dir === 'asc' ? current.map((s, i) => (i === idx ? { id, dir: 'desc' } : s)) : current.filter((_, i) => i !== idx);
}

export function sortTableIndices(count: number, keys: readonly { readonly dir: TableSortDir; readonly get: (index: number) => unknown }[]): Int32Array {
  const out = Int32Array.from({ length: count }, (_, i) => i);
  if (count < 2 || !keys.length) return out;
  const cols = keys.map((k) => [k.dir, Array.from({ length: count }, (_, i) => k.get(i))] as const);
  return out.sort((a, b) => cols.reduce((d, [dir, vs]) => d || compareCellValues(vs[a], vs[b], dir), 0) || a - b);
}

export function sanitizeTsvCell(value: unknown): string {
  if (value == null) return '';
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  const clean = String(value).replace(/\r\n|[\r\n\t]/g, ' ');
  return FORMULA_PREFIX.test(clean) && !SIGNED_NUMBER.test(clean) ? `'${clean}` : clean;
}

export function formatTableTsv<T>(
  columns: readonly TableColumn<T>[],
  rows: readonly T[],
  readCell: (row: T, col: TableColumn<T>, index: number) => unknown = (r, c) => readField(r, c.field ?? c.id),
  includeHeader = true,
): string {
  const lines = includeHeader ? [columns.map((c) => sanitizeTsvCell(c.header)).join('\t')] : [];
  rows.forEach((row, i) => lines.push(columns.map((c) => sanitizeTsvCell(readCell(row, c, i))).join('\t')));
  return lines.join('\n');
}

export function describeCompleteness<T>(r: QueryResult<T>): { readonly text: string; readonly ariaRowCount: number; readonly exact: boolean } {
  const known = Math.max(r.items.length, r.totalKnown ?? 0), c = r.completeness;
  if (c === 'complete' && !r.hasMore && typeof r.totalExact === 'number' && Number.isFinite(r.totalExact)) {
    const n = Math.max(r.items.length, Math.floor(r.totalExact));
    return { text: `${formatNumber(n)} row${n === 1 ? '' : 's'}`, ariaRowCount: n + 1, exact: true };
  }
  const tag = c === 'partial-cache' ? 'cached' : c === 'stale-offline' ? 'offline' : c === 'loading' ? 'loading…' : 'rows';
  return { text: c === 'loading' && !known ? 'Loading…' : `${formatNumber(known)}+ ${tag}`, ariaRowCount: -1, exact: false };
}

export class ImpTable<T = JsonObject> extends ElementBase {
  static readonly observedAttributes = ['row-key', 'selection', 'row-height', 'loading', 'error', 'empty-label'] as const;
  private _columns: readonly TableColumn<T>[] = [];
  private _ordered: TableColumn<T>[] = [];
  private _items: readonly T[] = [];
  private _sort: TableSortKey[] = [];
  private _selected = new Set<string>();
  private _widths = new Map<string, number>();
  private _edits = new Map<string, Map<string, JsonValue>>();
  private _mounted = new Map<string, LiveRow>();
  private _lastTop = 0; private _lastLeft = 0; private _hidden = false;
  declare private _query: QueryResult<T> | undefined;
  declare private _order: Int32Array | undefined;
  declare private _indexByKey: Map<string, number> | undefined;
  declare private _anchorKey: string | undefined;
  declare private _focusKey: string | undefined;
  declare private _focusCol: string | undefined;
  declare private _headerFocus: boolean | undefined;
  declare private _edit: ActiveEdit | undefined;
  declare private _moreTag: string | undefined;
  declare private _moreBusy: boolean | undefined;
  declare private _headerSig: string | undefined;
  declare private _ac: AbortController | undefined;
  declare private _hac: AbortController | undefined;
  declare private _dragAc: AbortController | undefined;
  declare private _virt: Virtualizer | undefined;
  declare private _drivable: DrivableHandle | undefined;
  declare private _viewport: HTMLDivElement;
  declare private _header: HTMLDivElement;
  declare private _topPad: HTMLDivElement;
  declare private _body: HTMLDivElement;
  declare private _botPad: HTMLDivElement;
  declare private _status: HTMLDivElement;
  declare private _footer: HTMLDivElement;
  declare private _summary: HTMLSpanElement;
  declare private _moreBtn: HTMLButtonElement;

  get columns(): readonly TableColumn<T>[] { return this._columns; }
  set columns(next: readonly TableColumn<T>[]) {
    this._cancelEdit(false);
    const anchor = this._captureAnchor(), cols = (this._columns = Array.isArray(next) ? [...next] : []);
    this._ordered = [...cols.filter((c) => c.pin === 'start'), ...cols.filter((c) => !c.pin), ...cols.filter((c) => c.pin === 'end')];
    if (this._focusCol && !this._col(this._focusCol)) this._focusCol = this._ordered[0]?.id;
    for (const r of this._mounted.values()) r.el.remove();
    this._mounted.clear(); this._headerSig = ''; this._resort();
    this._render(false, this._sort.length ? this._resetVirt(anchor) : undefined); this._drivable?.bumpEpoch();
  }
  get rows(): readonly T[] | QueryResult<T> { return this._query ?? this._items; }
  set rows(next: readonly T[] | QueryResult<T>) {
    this._cancelEdit(false);
    const anchor = this._captureAnchor();
    const q = next && !Array.isArray(next) && Array.isArray((next as QueryResult<T>).items) ? (next as QueryResult<T>) : undefined;
    this._query = q; this._items = q ? q.items : Array.isArray(next) ? next : [];
    this._moreTag = ''; this._edits.clear(); this._resort(); this._render(true, this._resetVirt(anchor)); this._drivable?.bumpEpoch();
  }
  get rowKey(): string { return this.getAttribute('row-key') || 'id'; }
  set rowKey(v: string) { attr(this, 'row-key', v || 'id'); }
  get sort(): readonly TableSortKey[] { return this._sort; }
  set sort(v: readonly TableSortKey[]) { this._applySort(Array.isArray(v) ? v.filter((s) => s?.dir === 'asc' || s?.dir === 'desc') : [], false); }
  get selection(): TableSelectionMode { const v = this.getAttribute('selection'); return v === 'single' || v === 'multi' ? v : 'none'; }
  set selection(v: TableSelectionMode) { attr(this, 'selection', v); }
  get selectedKeys(): readonly string[] { return [...this._selected]; }
  set selectedKeys(v: readonly string[]) { this._applySelect(Array.isArray(v) ? v.map(String) : [], false); }
  get rowHeight(): number | undefined { const n = Number(this.getAttribute('row-height')); return n > 0 ? Math.round(n) : undefined; }
  set rowHeight(v: number | undefined) { attr(this, 'row-height', v && v > 0 ? String(Math.round(v)) : null); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }
  get error(): string | null { return this.getAttribute('error'); }
  set error(v: string | null) { attr(this, 'error', v || null); }
  get emptyLabel(): string { return this.getAttribute('empty-label') || 'No rows'; }
  set emptyLabel(v: string) { attr(this, 'empty-label', v || null); }
  get focusedItemKey(): string | null { return this._focusKey ?? null; }
  get isEditing(): boolean { return Boolean(this._edit); }

  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next || !this._ac) return;
    if (name === 'row-key' || name === 'row-height') {
      const anchor = this._captureAnchor(), eh = `${this._estHeight()}px`;
      this._viewport.style.setProperty('--_row-h', eh); this._viewport.style.setProperty('--_header-h', eh);
      this._resort(); this._render(false, this._resetVirt(anchor)); return;
    }
    this._render(false);
  }

  connectedCallback(): void {
    if (this._ac) return;
    const bag = asRecord(this);
    for (const k of ['columns', 'rows', 'rowKey', 'sort', 'selection', 'selectedKeys', 'rowHeight', 'loading', 'error', 'emptyLabel']) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const v = bag[k]; delete bag[k]; bag[k] = v; }
    }
    const { signal } = (this._ac = new AbortController()), doc = this.ownerDocument;
    if (!this._viewport) {
      this._viewport = el(doc, 'div', 'viewport', 'grid');
      this._header = el(doc, 'div', 'header', 'row'); attr(this._header, 'aria-rowindex', '1'); this._header.dataset['sticky'] = '';
      this._topPad = el(doc, 'div', 'spacer-top', 'presentation'); attr(this._topPad, 'aria-hidden', 'true');
      this._botPad = el(doc, 'div', 'spacer-bottom', 'presentation'); attr(this._botPad, 'aria-hidden', 'true');
      this._body = el(doc, 'div', 'rows', 'rowgroup');
      this._status = el(doc, 'div', 'status');
      this._footer = el(doc, 'div', 'footer', 'status'); attr(this._footer, 'aria-live', 'polite');
      this._status.hidden = this._footer.hidden = true;
      this._summary = el(doc, 'span', 'completeness');
      this._moreBtn = el(doc, 'button', 'load-more', undefined, 'Load more'); this._moreBtn.type = 'button';
      this._footer.append(this._summary, this._moreBtn);
      this._viewport.append(this._header, this._topPad, this._body, this._botPad, this._status);
      this.prepend(this._viewport); this.append(this._footer);
    }
    this._virt = createVirtualizer({ count: this._items.length, estimateSize: this._estHeight(), keyFor: (i) => this._keyAt(i), overscan: 6, signal });
    this._lastTop = 0; this._lastLeft = 0; this._hidden = this._isHidden();
    const onViewport = (): void => {
      if (signal.aborted) return;
      if (this._isHidden()) { this._hidden = true; return; }
      const vp = this._viewport;
      if (this._hidden) {
        this._hidden = false;
        if (this._lastTop > 0 && vp.scrollTop === 0) { this._syncViewport(this._lastTop); this._renderRows(false); vp.scrollTop = this._lastTop; }
        if (this._lastLeft !== 0 && vp.scrollLeft === 0) vp.scrollLeft = this._lastLeft;
      }
      this._syncViewport(); this._renderRows(false); this._maybeLoadMore();
    };
    this._moreBtn.addEventListener('click', () => void this._loadMore(true), { signal });
    this._viewport.addEventListener('scroll', onViewport, { passive: true, signal });
    this._viewport.addEventListener('keydown', (e) => this._onKeyDown(e), { signal });
    this._body.addEventListener('click', (e) => this._onBodyClick(e, false), { signal });
    this._body.addEventListener('dblclick', (e) => this._onBodyClick(e, true), { signal });
    createVisibleResizeObserver(this, onViewport, { probe: this._viewport, onHide: () => { this._hidden = true; }, onResume: onViewport, signal }).observe(this._viewport);
    this._syncViewport(); this._render(false); this._attachDrivable(signal);
  }

  disconnectedCallback(): void {
    this._cancelEdit(false); this._hac?.abort(); this._dragAc?.abort(); this._ac?.abort();
    this._hac = this._dragAc = this._ac = this._virt = this._drivable = undefined;
    for (const r of this._mounted.values()) r.el.remove();
    this._mounted.clear(); this._headerSig = '';
  }

  measureRow(itemKey: string, heightPx: number): number {
    const i = this._indexOf(itemKey);
    if (!this._virt || i < 0 || !(heightPx > 0) || !Number.isFinite(heightPx)) return 0;
    this._syncViewport();
    const d = this._virt.measureIndex(i, Math.round(heightPx)), top = this._virt.scrollOffset;
    this._renderRows(true); if (d) this._setTop(top); return d;
  }

  scrollToRow(itemKey: string, align: 'start' | 'center' | 'end' | 'nearest' = 'nearest'): number | null {
    const i = this._indexOf(itemKey);
    if (!this._virt || i < 0) return null;
    this._syncViewport();
    const top = this._virt.scrollToIndex(i, { align });
    this._renderRows(false); this._setTop(top); this._maybeLoadMore(); return top;
  }

  resizeColumn(columnId: string, widthPx: number): number | null {
    const col = this._col(columnId);
    if (!col || col.resizable === false) return null;
    const hadFocus = this.contains(this.ownerDocument?.activeElement ?? null);
    const width = clampColumnWidth(widthPx, col.minWidth, col.maxWidth);
    this._widths.set(columnId, width); this._render(true);
    if (hadFocus && !this._edit) this._moveFocus(this._headerFocus ? null : this._focusKey ?? null, this._focusCol);
    this._emit('imp-column-resize', { id: columnId, width });
    return width;
  }

  async copySelectionTsv(opts?: { readonly keys?: readonly string[]; readonly includeHeader?: boolean }): Promise<TableCopyDetail> {
    const explicit = opts?.keys !== undefined;
    const pick = new Set(explicit ? opts.keys : this._selected.size ? this._selected : this._focusKey ? [this._focusKey] : []);
    const filter = explicit || pick.size > 0, rg = this._virt?.range();
    const lo = filter ? 0 : rg?.startIndex ?? 0, hi = filter ? (pick.size ? this._items.length : 0) : rg?.endIndex ?? this._items.length;
    const ids: number[] = [];
    for (let i = lo; i < hi; i++) if (!filter || pick.has(this._keyAt(i))) ids.push(i);
    const tsv = formatTableTsv(this._ordered, ids.map((i) => this._itemAt(i)), (r, c, i) => this._readCell(r, this._keyAt(ids[i]!), c), opts?.includeHeader !== false);
    const detail: TableCopyDetail = { tsv, rowCount: ids.length, copied: await copyText(tsv) };
    this._emit('imp-copy', detail); return detail;
  }

  private _col(id: string | null | undefined): TableColumn<T> | undefined { return this._ordered.find((c) => c.id === id); }
  private _estHeight(): number { return this.rowHeight ?? (this.ownerDocument?.defaultView?.matchMedia?.('(any-pointer: coarse)').matches ? 44 : 34); }
  private _isRtl(): boolean { const d = this.closest('[dir]')?.getAttribute('dir'); return d === 'rtl' || (d !== 'ltr' && this.ownerDocument?.defaultView?.getComputedStyle?.(this)?.direction === 'rtl'); }
  private _itemAt(i: number): T { return this._items[this._order ? this._order[i]! : i]!; }
  private _rawKey(r: T, raw: number): string { const v = asRecord(r)[this.rowKey]; return v != null && v !== '' ? String(v) : String(raw); }
  private _keyAt(i: number): string { const raw = this._order ? this._order[i]! : i; return this._rawKey(this._items[raw]!, raw); }
  private _indexOf(key: string): number {
    if (!this._indexByKey) {
      this._indexByKey = new Map();
      for (let i = 0; i < this._items.length; i++) { const k = this._keyAt(i); if (!this._indexByKey.has(k)) this._indexByKey.set(k, i); }
    }
    return this._indexByKey.get(key) ?? -1;
  }
  private _readCell(row: T, key: string, col: TableColumn<T>): unknown {
    const f = col.field ?? col.id, m = this._edits.get(key);
    return m?.has(f) ? m.get(f) : readField(row, f);
  }
  private _colWidth(c: TableColumn<T>): number {
    return clampColumnWidth(this._widths.get(c.id) ?? (typeof c.width === 'number' ? c.width : c.pin ? 144 : 120), c.minWidth, c.maxWidth);
  }
  private _isHidden(): boolean { return isInInactivePane(this) || this._viewport.clientHeight <= 0; }
  private _setTop(top?: number): void {
    if (top === undefined) return;
    if (this._isHidden()) { this._hidden = true; this._lastTop = top; return; }
    this._hidden = false; this._viewport.scrollTop = top; this._syncViewport();
  }
  private _syncViewport(topOv?: number): void {
    if (this._isHidden()) { this._hidden = true; return; }
    const vp = this._viewport, hh = this._header?.getBoundingClientRect().height || this._estHeight(), top = topOv ?? vp.scrollTop;
    this._virt?.setViewport(top, Math.max(0, vp.clientHeight - hh));
    if (topOv === undefined) { this._lastTop = top; this._lastLeft = vp.scrollLeft; }
    const maxX = vp.scrollWidth - vp.clientWidth, x = Math.abs(vp.scrollLeft);
    this.toggleAttribute('data-scroll-start', maxX > 1 && x > 0.5);
    this.toggleAttribute('data-scroll-end', maxX > 1 && x < maxX - 0.5);
  }
  private _syncPin(): void {
    const p = this._edit?.key ?? (this._focusKey && this._indexOf(this._focusKey) >= 0 ? this._focusKey : null);
    if (this._virt && this._virt.pinnedKey !== p) this._virt.setPinnedKey(p);
  }
  private _resort(): void {
    this._indexByKey = undefined;
    const keys = this._sort.flatMap((s) => { const c = this._col(s.id); return c ? [{ dir: s.dir, get: (i: number) => this._readCell(this._items[i]!, this._rawKey(this._items[i]!, i), c) }] : []; });
    this._order = keys.length && this._items.length > 1 ? sortTableIndices(this._items.length, keys) : undefined;
  }
  private _captureAnchor(): readonly [string, number] | null {
    const v = this._virt, top = this._viewport ? (this._isHidden() ? this._lastTop : this._viewport.scrollTop) : 0, i = v && this._items.length && top > 0 ? v.indexAtOffset(top) : -1;
    return i >= 0 ? [this._keyAt(i), top - v!.offsetOf(i)] : null;
  }
  private _resetVirt(anchor: readonly [string, number] | null): number | undefined {
    const v = this._virt;
    if (!v) return undefined;
    this._syncViewport(); v.setItems({ count: this._items.length, estimateSize: this._estHeight(), keyFor: (i) => this._keyAt(i) }); this._syncPin();
    const ai = anchor ? this._indexOf(anchor[0]) : -1, base = this._isHidden() ? this._lastTop : this._viewport.scrollTop;
    const top = clamp(ai >= 0 ? v.offsetOf(ai) + anchor![1] : base, 0, Math.max(0, v.totalSize - v.viewportSize));
    v.setViewport(top, v.viewportSize);
    return top;
  }

  private _colWindow(): ColWindow {
    const all = this._ordered, ws = all.map((c) => this._colWidth(c)), pins = new Map<string, PinInfo>();
    for (const side of ['start', 'end'] as const) {
      const idx = all.flatMap((c, i) => (c.pin === side ? [i] : []));
      if (side === 'end') idx.reverse();
      let offset = 0;
      idx.forEach((ci, k) => { pins.set(all[ci]!.id, { side, offset, edge: k === idx.length - 1 }); offset += ws[ci]!; });
    }
    const template = all.map((c, i) => (this._widths.has(c.id) || typeof c.width === 'number' || c.pin ? `${ws[i]}px` : `minmax(${ws[i]}px, 1fr)`)).join(' ') || 'minmax(0, 1fr)';
    return { pins, template, minWidth: ws.reduce((a, b) => a + b, 0) };
  }

  private _applyPin(node: HTMLElement, pin?: PinInfo): void {
    attr(node, 'data-pin', pin?.side ?? null);
    attr(node, 'data-pin-edge', pin?.edge ? pin.side : null);
    if (pin) node.style.setProperty('--_pin-offset', `${pin.offset}px`); else node.style.removeProperty('--_pin-offset');
  }

  private _makeCell(role: 'columnheader' | 'gridcell', col: TableColumn<T>, colIndex: number): HTMLDivElement {
    const node = el(this.ownerDocument, 'div', undefined, role);
    attr(node, 'aria-colindex', String(colIndex + 1));
    node.dataset['colId'] = col.id;
    node.dataset['align'] = col.align ?? (isNumericCol(col) ? 'end' : 'start');
    return node;
  }

  private _render(dirty: boolean, scrollTop?: number): void {
    if (!this._ac) return;
    const vp = this._viewport, eh = `${this._estHeight()}px`, q = this._query, busy = this.loading || q?.completeness === 'loading';
    const info = q ? describeCompleteness(q) : null, err = this.error, win = this._colWindow();
    for (const [k, v] of [['--_row-h', eh], ['--_header-h', eh], ['--_grid-cols', win.template], ['--_grid-min-w', `${win.minWidth}px`]] as const) vp.style.setProperty(k, v);
    attr(vp, 'aria-colcount', String(this._ordered.length)); attr(vp, 'aria-label', this.getAttribute('aria-label'));
    attr(vp, 'aria-busy', busy ? 'true' : null); attr(this, 'aria-busy', busy ? 'true' : null);
    attr(vp, 'aria-multiselectable', this.selection === 'multi' ? 'true' : null);
    attr(vp, 'aria-rowcount', String(info ? info.ariaRowCount : this._items.length + 1));
    if (!this._focusCol) this._focusCol = this._ordered[0]?.id;
    if (!this._focusKey || this._indexOf(this._focusKey) < 0) this._focusKey = this._items.length ? this._keyAt(0) : undefined;
    this._syncPin(); this._renderHeader(win);
    const state = err ? 'error' : !this._items.length ? (busy ? 'loading' : 'empty') : '';
    let slotted = false;
    for (const ch of this.children) {
      const s = (ch as HTMLElement).dataset?.['slot'];
      if (s === 'empty' || s === 'loading' || s === 'error') { (ch as HTMLElement).hidden = s !== state; slotted ||= s === state; }
    }
    if (!(this._status.hidden = !state || slotted)) {
      this._status.dataset['state'] = state; attr(this._status, 'role', state === 'error' ? 'alert' : 'status');
      this._status.textContent = err ?? (state === 'loading' ? 'Loading…' : this.emptyLabel);
    }
    if (!(this._footer.hidden = !info) && q && info) {
      this._summary.dataset['completeness'] = q.completeness; this._summary.textContent = info.text;
      this._moreBtn.hidden = !(q.hasMore || (q.loadMore && q.completeness === 'partial-cache'));
      this._moreBtn.disabled = Boolean(this._moreBusy || q.completeness === 'loading');
    }
    if (scrollTop === undefined) this._syncViewport();
    this._renderRows(dirty, win); this._setTop(scrollTop);
  }

  private _renderHeader(win: ColWindow): void {
    const sig = `${this._ordered.map((c) => `${c.id}\0${c.header}\0${c.align ?? ''}\0${c.format ?? ''}\0${c.sortable ? 1 : 0}\0${c.resizable !== false ? 1 : 0}`)}#${this._sort.map((s) => s.id + s.dir)}`;
    if (this._headerSig !== sig || this._header.childElementCount !== this._ordered.length) {
      this._headerSig = sig; this._hac?.abort();
      const doc = this.ownerDocument, { signal } = (this._hac = new AbortController());
      this._header.replaceChildren(...this._ordered.map((col, i) => {
        const cell = this._makeCell('columnheader', col, i);
        cell.append(el(doc, 'span', 'header-label', undefined, col.header));
        if (col.sortable) {
          const si = this._sort.findIndex((s) => s.id === col.id), d = this._sort[si]?.dir;
          cell.dataset['sortable'] = ''; attr(cell, 'aria-sort', d === 'asc' ? 'ascending' : d === 'desc' ? 'descending' : 'none');
          attr(cell.appendChild(el(doc, 'span', 'sort-glyph', undefined, d === 'asc' ? '↑' : d === 'desc' ? '↓' : '')), 'aria-hidden', 'true');
          if (d && this._sort.length > 1) cell.append(el(doc, 'span', 'sort-rank', undefined, String(si + 1)));
          attachPress(cell, { signal, onPress: (e) => { this._focusCol = col.id; this._applySort(nextSortState(this._sort, col.id, e.shiftKey), true); if (this._headerFocus) this._moveFocus(null, col.id); } });
        }
        if (col.resizable !== false) {
          const h = cell.appendChild(el(doc, 'div', 'resizer', 'separator'));
          h.tabIndex = -1; attr(h, 'aria-orientation', 'vertical'); attr(h, 'aria-label', `Resize ${col.header}`);
          h.addEventListener('pointerdown', (e) => this._startResize(e, col, h), { signal });
          h.addEventListener('click', (e) => e.stopPropagation(), { signal });
        }
        return cell;
      }));
    }
    const hf = Boolean(this._headerFocus || !this._items.length);
    this._ordered.forEach((col, i) => {
      const ch = this._header.children[i] as HTMLElement;
      ch.tabIndex = hf && this._focusCol === col.id ? 0 : -1;
      this._applyPin(ch, win.pins.get(col.id));
    });
  }

  private _startResize(ev: PointerEvent, col: TableColumn<T>, handle: HTMLDivElement): void {
    if (ev.button || !this._ac) return;
    ev.preventDefault(); ev.stopPropagation(); this._dragAc?.abort();
    const ac = (this._dragAc = new AbortController()), { signal } = ac, pid = ev.pointerId;
    const x0 = ev.clientX, w0 = handle.parentElement?.getBoundingClientRect().width || this._colWidth(col), dir = this._isRtl() ? -1 : 1;
    this._ac.signal.addEventListener('abort', () => ac.abort(), { once: true, signal });
    handle.dataset['dragging'] = '';
    const win = this.ownerDocument.defaultView ?? handle;
    win.addEventListener('pointermove', (e: Event) => { if ((e as PointerEvent).pointerId === pid) this.resizeColumn(col.id, w0 + ((e as PointerEvent).clientX - x0) * dir); }, { signal });
    const end = (e: Event): void => { if ((e as PointerEvent).pointerId === pid) { delete handle.dataset['dragging']; ac.abort(); } };
    win.addEventListener('pointerup', end, { signal }); win.addEventListener('pointercancel', end, { signal });
  }

  private _maybeLoadMore(): void {
    const v = this._virt;
    if (v && !this._moreBtn.hidden && this._items.length && v.totalSize - v.scrollOffset - v.viewportSize <= this._estHeight() * 3) void this._loadMore();
  }
  private async _loadMore(manual = false): Promise<void> {
    if (manual && !this._moreBusy) this._moreTag = '';
    const q = this._query, tag = q ? `${this._items.length}|${q.nextCursor ?? ''}` : '';
    if (!q || this._moreBusy || this._moreTag === tag) return;
    this._moreTag = tag; this._moreBusy = this._moreBtn.disabled = true;
    this._emit<TableLoadMoreDetail>('imp-load-more', { totalKnown: Math.max(this._items.length, q.totalKnown ?? 0), nextCursor: q.nextCursor ?? null, completeness: q.completeness });
    try { await q.loadMore?.(); } catch { this._moreTag = ''; } finally { this._moreBusy = false; this._moreBtn.disabled = this._query?.completeness === 'loading'; }
  }

  private _renderRows(dirty: boolean, win = this._colWindow()): void {
    if (!this._virt) return;
    const rg = this.error ? { startIndex: 0, endIndex: 0, offsetBefore: 0, offsetAfter: 0, items: [] } : this._virt.range();
    this._topPad.style.setProperty('--_space-top', `${rg.offsetBefore}px`);
    this._botPad.style.setProperty('--_space-bottom', `${rg.offsetAfter}px`);
    const keep = new Set(rg.items.map((x) => String(x.key))), eh = this._estHeight(), hh = isInInactivePane(this) ? eh : (this._header.getBoundingClientRect().height || eh), sel = this.selection !== 'none';
    for (const [k, r] of this._mounted) if (!keep.has(k)) { r.el.remove(); this._mounted.delete(k); }
    let cur = this._body.firstChild;
    for (const it of rg.items) {
      const key = String(it.key), pin = it.pinned && (it.index < rg.startIndex || it.index >= rg.endIndex);
      let row = this._mounted.get(key);
      if (!row) this._mounted.set(key, (row = { el: el(this.ownerDocument, 'div', 'row', 'row'), cells: [] }));
      const fresh = row.cells.length !== this._ordered.length;
      if (fresh) {
        row.el.replaceChildren(...(row.cells = this._ordered.map((col, i) => {
          const c = this._makeCell('gridcell', col, i);
          c.toggleAttribute('data-numeric', isNumericCol(col) || col.align === 'end');
          attr(c, 'aria-readonly', col.editable ? 'false' : null);
          return c;
        })));
      }
      if (dirty || fresh) {
        const data = this._itemAt(it.index);
        this._ordered.forEach((col, i) => {
          const c = row!.cells[i]!;
          this._applyPin(c, win.pins.get(col.id));
          if (this._edit?.key === key && this._edit.colId === col.id) { c.dataset['editing'] = ''; if (this._edit.input.parentElement !== c) c.replaceChildren(this._edit.input); return; }
          delete c.dataset['editing']; c.toggleAttribute('data-cell-custom', Boolean(col.cell));
          if (col.cell) { delete c.dataset['null']; delete c.dataset['nan']; c.replaceChildren(col.cell(data)); return; }
          const v = this._readCell(data, key, col), nf = typeof v === 'number' && !Number.isFinite(v);
          c.toggleAttribute('data-null', v == null); c.toggleAttribute('data-nan', nf);
          if (typeof v === 'number' && !nf) c.dataset['numeric'] = '';
          c.textContent = v == null ? MISSING_VALUE : nf ? (v > 0 ? '∞' : v < 0 ? '-∞' : 'NaN')
            : col.format ? formatValue(v, col.format, { ...(col.unit ? { unit: col.unit } : {}), ...(col.tz ? { tz: col.tz } : {}) }) : String(v);
        });
      }
      row.el.dataset['itemKey'] = key; attr(row.el, 'aria-rowindex', String(it.index + 2));
      row.el.toggleAttribute('data-selectable', sel); attr(row.el, 'aria-selected', sel ? String(this._selected.has(key)) : null);
      for (const c of row.cells) c.tabIndex = !this._headerFocus && this._focusKey === key && c.dataset['colId'] === this._focusCol ? 0 : -1;
      if (it.size !== eh) row.el.style.setProperty('--_item-h', `${it.size}px`); else row.el.style.removeProperty('--_item-h');
      if ((row.el.toggleAttribute('data-offscreen-pin', pin), pin)) row.el.style.setProperty('--_pin-y', `${hh + it.start}px`); else row.el.style.removeProperty('--_pin-y');
      if (row.el === cur) cur = cur.nextSibling; else this._body.insertBefore(row.el, cur);
    }
  }

  private _onBodyClick(ev: MouseEvent, dbl: boolean): void {
    const t = ev.target instanceof Element ? ev.target : null, key = t?.closest<HTMLElement>('[data-part="row"]')?.dataset['itemKey'];
    if (!key || (this._edit && t === this._edit.input)) return;
    this._cancelEdit(false);
    const colId = t?.closest<HTMLElement>('[role="gridcell"]')?.dataset['colId'] ?? this._focusCol;
    if (dbl) { if (colId) this._startEdit(key, colId); return; }
    this._moveFocus(key, colId, false);
    if (this.selection !== 'none') this._selectKey(key, ev.shiftKey, ev.metaKey || ev.ctrlKey);
  }

  private _selectKey(key: string, range: boolean, toggle: boolean): void {
    const m = this.selection, a = range && this._anchorKey ? this._indexOf(this._anchorKey) : -1, b = a >= 0 ? this._indexOf(key) : -1;
    if (m === 'single') { this._anchorKey = key; this._applySelect(toggle && this._selected.has(key) ? [] : [key], true); }
    else if (m !== 'multi') return;
    else if (b >= 0) this._applySelect(Array.from({ length: Math.abs(b - a) + 1 }, (_, i) => this._keyAt(Math.min(a, b) + i)), true);
    else {
      this._anchorKey = key;
      this._applySelect(toggle ? (this._selected.has(key) ? [...this._selected].filter((k) => k !== key) : [...this._selected, key]) : [key], true);
    }
  }

  private _applySelect(keys: readonly string[], emit: boolean): void {
    const mode = this.selection;
    this._selected = new Set(mode === 'none' ? [] : mode === 'single' ? keys.slice(0, 1) : keys);
    this._renderRows(false); this._drivable?.bumpEpoch();
    if (emit) this._emit<TableSelectDetail>('imp-select', { keys: [...this._selected] });
  }

  private _applySort(next: readonly TableSortKey[], emit: boolean): void {
    this._cancelEdit(false);
    const keep = Boolean(!this._headerFocus && this._focusKey && this._body?.contains(this.ownerDocument?.activeElement ?? null));
    this._sort = next.map((s) => ({ id: s.id, dir: s.dir }));
    this._resort(); this._render(true, this._resetVirt(null));
    if (keep && this._focusKey) this._moveFocus(this._focusKey, this._focusCol);
    this._drivable?.bumpEpoch();
    if (emit) this._emit<TableSortDetail>('imp-sort', { sort: [...this._sort] });
  }

  private _moveFocus(key: string | null, colId: string | null | undefined, focus = true): void {
    const cid = colId ?? this._ordered[0]?.id;
    this._headerFocus = key === null; if (key !== null) this._focusKey = key; this._focusCol = cid; this._syncPin();
    if (focus && key !== null) this.scrollToRow(key);
    this._renderHeader(this._colWindow()); this._renderRows(false);
    const pool = key === null ? [...this._header.children] : this._mounted.get(key)?.cells ?? [];
    const target = focus && cid ? pool.find((n): n is HTMLElement => n instanceof HTMLElement && n.dataset['colId'] === cid) : undefined;
    if (target && !target.dataset['pin']) {
      const vr = this._viewport.getBoundingClientRect(), cr = target.getBoundingClientRect(), rtl = this._isRtl();
      const pad = (s: 'start' | 'end'): number => this._ordered.reduce((n, c) => n + (c.pin === s ? this._colWidth(c) : 0), 0);
      const lo = vr.left + pad(rtl ? 'end' : 'start'), hi = vr.right - pad(rtl ? 'start' : 'end');
      this._viewport.scrollLeft += cr.left < lo ? cr.left - lo : cr.right > hi ? cr.right - hi : 0;
    }
    target?.focus({ preventScroll: true });
  }

  private _onKeyDown(ev: KeyboardEvent): void {
    if (ev.defaultPrevented || ev.isComposing || this._edit || isEditableElement(ev.target as Element) || !this._ordered.length) return;
    const cols = this._ordered, n = this._items.length, k = ev.key, mod = ev.metaKey || ev.ctrlKey, shift = ev.shiftKey;
    const ci = Math.max(0, cols.findIndex((c) => c.id === this._focusCol)), col = cols[ci]!, edge = k === 'Home' ? 0 : k === 'End' ? cols.length - 1 : -1;
    const dx = (k === 'ArrowRight' ? 1 : k === 'ArrowLeft' ? -1 : 0) * (this._isRtl() ? -1 : 1), nextCol = dx ? cols[clamp(ci + dx, 0, cols.length - 1)]!.id : edge >= 0 ? cols[edge]!.id : '';
    const take = (): true => (ev.preventDefault(), true);
    if (ev.altKey && dx) { if (col.resizable !== false && take()) this.resizeColumn(col.id, this._colWidth(col) + (shift ? 32 : 8) * dx); return; }
    if (mod) {
      const ch = k.toLowerCase();
      if (ch === 'c' && n && !this.ownerDocument.defaultView?.getSelection?.()?.toString() && take()) void this.copySelectionTsv();
      else if (ch === 'a' && this.selection === 'multi' && n && take()) this._applySelect(Array.from({ length: n }, (_, i) => this._keyAt(i)), true);
      else if (!this._headerFocus && n && edge >= 0 && take()) this._moveFocus(this._keyAt(k === 'End' ? n - 1 : 0), nextCol);
      return;
    }
    if (this._headerFocus) {
      if (nextCol && take()) this._moveFocus(null, nextCol);
      else if (k === 'ArrowDown' && n && take()) this._moveFocus(this._keyAt(0), col.id);
      return;
    }
    if (!n) return;
    const ri = Math.max(0, this._focusKey ? this._indexOf(this._focusKey) : 0), rk = this._keyAt(ri);
    const page = Math.max(1, Math.floor((this._virt?.viewportSize || 340) / this._estHeight()));
    const dy = k === 'ArrowDown' ? 1 : k === 'ArrowUp' ? -1 : k === 'PageDown' ? page : k === 'PageUp' ? -page : 0;
    if (nextCol && take()) this._moveFocus(rk, nextCol);
    else if (k === 'ArrowUp' && !ri && !shift && take()) this._moveFocus(null, col.id);
    else if (dy && take()) {
      const nk = this._keyAt(clamp(ri + dy, 0, n - 1));
      if (shift && this.selection === 'multi') { this._anchorKey ??= rk; this._selectKey(nk, true, false); }
      this._moveFocus(nk, col.id);
    } else if (k === ' ' && this.selection !== 'none' && take()) this._selectKey(rk, shift && this.selection === 'multi', !(shift && this.selection === 'multi'));
    else if ((k === 'F2' || k === 'Enter') && take()) {
      if (col.editable) this._startEdit(rk, col.id); else if (k === 'Enter') this._emit<TableActivateDetail>('imp-action', { id: 'activate', itemKey: rk });
    }
  }

  private _startEdit(key: string, colId: string): void {
    const col = this._col(colId), idx = this._indexOf(key);
    if (!col?.editable || idx < 0 || !this._ac) return;
    this._cancelEdit(false); this._focusKey = key; this._focusCol = colId; this._headerFocus = false; this.scrollToRow(key);
    const prior = (this._readCell(this._itemAt(idx), key, col) ?? null) as JsonValue, ac = new AbortController();
    const input = Object.assign(el(this.ownerDocument, 'input', 'editor'), { type: 'text', value: prior == null ? '' : String(prior) });
    attr(input, 'aria-label', col.header);
    this._edit = { key, colId, input, ac }; this._syncPin();
    registerEscapePreemptor(() => (this._edit && !isElementInert(this) ? (this._cancelEdit(true), true) : false), ac.signal);
    input.addEventListener('blur', (e) => { if (isElementInert(this) || (e.relatedTarget instanceof Element && e.relatedTarget.closest('[data-imp-preserve-overlays]'))) return; if (this._edit?.input === input) this._cancelEdit(false); }, { signal: ac.signal });
    input.addEventListener('keydown', (e) => {
      if (e.isComposing || (e.key !== 'Escape' && e.key !== 'Enter')) return;
      e.preventDefault(); e.stopImmediatePropagation();
      if (e.key === 'Escape') { this._cancelEdit(true); return; }
      const raw = input.value, t = raw.trim();
      const val: JsonValue = typeof prior === 'number' || isNumericCol(col)
        ? (!t ? null : Number.isFinite(Number(t)) ? Number(t) : raw)
        : typeof prior === 'boolean' && (raw === 'true' || raw === 'false') ? raw === 'true' : prior == null && !raw ? null : raw;
      this._cancelEdit(false);
      if (!Object.is(val, prior)) {
        const undo = this._commitCell(key, colId, val);
        defaultUndoStack.push({ id: `edit-${++undoSeq}`, commandId: 'table.edit_cell', label: col.header, timestamp: Date.now(), source: 'keyboard', undo, redo: () => void this._commitCell(key, colId, val) });
      }
      this._moveFocus(key, colId);
    }, { signal: ac.signal });
    this._renderRows(true); input.focus({ preventScroll: true });
  }

  private _cancelEdit(restoreFocus: boolean): void {
    const cur = this._edit;
    if (!cur) return;
    this._edit = undefined; cur.ac.abort(); this._syncPin(); this._renderRows(true);
    if (restoreFocus) this._moveFocus(cur.key, cur.colId);
  }

  private _commitCell(itemKey: string, columnId: string, value: JsonValue): () => void {
    const col = this._col(columnId), idx = this._indexOf(itemKey);
    if (!col?.editable || idx < 0) throw new Error(`Cell '${itemKey}.${columnId}' not editable`);
    const row = this._itemAt(idx), field = col.field ?? col.id, previousValue = (this._readCell(row, itemKey, col) ?? null) as JsonValue;
    let map = this._edits.get(itemKey);
    if (Object.is(value, readField(row, field) ?? null)) { map?.delete(field); if (!map?.size) this._edits.delete(itemKey); }
    else { if (!map) this._edits.set(itemKey, (map = new Map())); map.set(field, value); }
    const top = this._sort.some((s) => s.id === columnId) ? (this._resort(), this._resetVirt(null)) : undefined;
    this._syncPin(); this._renderRows(true); this._setTop(top); this._drivable?.bumpEpoch();
    const undo = (): void => { this._commitCell(itemKey, columnId, previousValue); };
    this._emit<TableEditDetail>('imp-change', { itemKey, columnId, field, value, previousValue, undo });
    return undo;
  }

  private _attachDrivable(signal: AbortSignal): void {
    const S: JsonSchema = { type: 'string' }, B: JsonSchema = { type: 'boolean' }, SA: JsonSchema = { type: 'array', items: S };
    const must = (k: unknown): string => { const s = String(k); if (this._indexOf(s) < 0) throw new Error(`Missing '${s}'`); return s; };
    const keysOf = (a: Record<string, unknown>): string[] | undefined => Array.isArray(a['keys']) ? a['keys'].map(must) : a['itemKey'] != null ? [must(a['itemKey'])] : undefined;
    const cmd = (id: string, title: string, description: string, door: 'read' | 'two-way', cap: Capability, properties: Record<string, JsonSchema>, run: CommandSpec['run'], required?: string[]): CommandSpec => ({
      id, title, description, door, capabilities: [cap], expose: { omnibox: false, webmcp: 'inspect' },
      argsSchema: { type: 'object', properties, additionalProperties: false, ...(required ? { required } : {}) }, run,
    });
    this._drivable = attachDrivable(this, {
      kind: IMP_TABLE_TAG, key: () => this.getAttribute('data-key') ?? this.id, label: () => this.getAttribute('aria-label') ?? 'Table', expose: 'inspect',
      state: (): JsonObject => {
        const rg = this._virt?.range(), q = this._query, info = q ? describeCompleteness(q) : null, n = this._items.length;
        return {
          completeness: q?.completeness ?? 'complete', totalKnown: Math.max(n, q?.totalKnown ?? n),
          totalExact: q ? (info?.exact ? info.ariaRowCount - 1 : null) : n, selection: this.selection,
          selectedKeys: [...this._selected].slice(0, 24), sort: this._sort.map((s) => ({ id: s.id, dir: s.dir })),
          focusedKey: this._focusKey ?? null, visibleRange: { start: rg?.startIndex ?? 0, end: rg?.endIndex ?? 0 },
        };
      },
      commands: [
        cmd('table.sort', 'Sort table', 'Sort rows by column id and direction', 'two-way', 'ui.navigate', { id: S, dir: S, append: B }, (a) => {
          const id = String(a['id']), d = a['dir'], ap = Boolean(a['append']), col = this._col(id), prev = [...this._sort], base = ap ? prev.filter((s) => s.id !== id) : [];
          if (!col || (d !== 'none' && !col.sortable) || (d != null && d !== 'asc' && d !== 'desc' && d !== 'none')) throw new Error(`Bad sort '${id}'`);
          const next = d == null ? nextSortState(prev, id, ap) : d === 'none' ? base : [...base, { id, dir: d as TableSortDir }];
          this._applySort(next, true); return { value: next, undo: () => this._applySort(prev, true), redo: () => this._applySort(next, true) };
        }, ['id']),
        cmd('table.select', 'Select rows', 'Update selected row keys', 'two-way', 'ui.select', { itemKey: S, keys: SA, mode: S }, (a) => {
          const prev = [...this._selected], m = a['mode'];
          if (this.selection === 'none' || (m != null && m !== 'set' && m !== 'add' && m !== 'toggle' && m !== 'clear')) throw new Error('Bad select');
          const ks = m === 'clear' ? [] : keysOf(a) ?? [];
          const next = m === 'add' ? (this.selection === 'single' ? (ks.length ? ks.slice(-1) : prev) : [...new Set([...prev, ...ks])])
            : m === 'toggle' ? [...prev.filter((k) => !ks.includes(k)), ...ks.filter((k) => !prev.includes(k))] : ks;
          this._applySelect(next, true); return { value: [...this._selected], undo: () => this._applySelect(prev, true), redo: () => this._applySelect(next, true) };
        }),
        cmd('table.edit_cell', 'Edit cell', 'Set an editable cell value by itemKey and columnId', 'two-way', 'state.write', { itemKey: S, columnId: S, value: {} }, (a) => {
          const k = must(a['itemKey']), c = String(a['columnId']), v = a['value'] as JsonValue;
          if (v !== null && typeof v !== 'string' && typeof v !== 'boolean' && !(typeof v === 'number' && Number.isFinite(v))) throw new Error('Bad value');
          return { value: v, undo: this._commitCell(k, c, v), redo: () => void this._commitCell(k, c, v) };
        }, ['itemKey', 'columnId', 'value']),
        cmd('table.copy_tsv', 'Copy TSV', 'Copy selected or specified rows as TSV', 'read', 'ui.clipboard', { itemKey: S, keys: SA, includeHeader: B }, (a) => {
          const keys = keysOf(a); return this.copySelectionTsv({ ...(keys ? { keys } : {}), includeHeader: a['includeHeader'] !== false });
        }),
      ],
    }, { signal });
  }

  private _emit<D>(name: string, detail: D): void { this.dispatchEvent(new CustomEvent<D>(name, { detail, bubbles: true, composed: true })); }
}

export function defineTable(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_TABLE_TAG)) customElements.define(IMP_TABLE_TAG, ImpTable);
}
defineTable();
