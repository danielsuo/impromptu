// Cohort-S Component #83: <imp-list> — keyed Fenwick-virtualized 1D list w/ roving ARIA & itemKey WebMCP (ui/SPEC.md §§5.1, 7.3 #83).
import { type DrivableHandle, type JsonObject, attachDrivable } from '../core/drivable';
import { ensureFocusVisible } from '../core/focus';
import { type ScrollAlign, type VirtualRange, type Virtualizer, createVirtualizer } from '../core/virtual';
import { emitEvent, moveChild } from './element';
import { type ImpRow, defineRow } from './row';
import { type VisibleListVirtualizerHandle, attachKeyboardScrollAnchor, attachVisibleListVirtualizer, isInInactivePane } from './scroll_helpers';

export const IMP_LIST_TAG = 'imp-list' as const;
export type ListSelectionMode = 'none' | 'single' | 'multiple';
export type ListCompleteness = 'exact' | 'partial' | 'stale' | 'unknown';
export interface ListItemState { readonly key: string; readonly selected: boolean; readonly active: boolean; readonly disabled: boolean; }
export type ListKeyFn<T = unknown> = (item: T, index: number) => string;
export type ListRenderFn<T = unknown> = (item: T, index: number, state: ListItemState) => HTMLElement;
export interface ListSelectDetail<T = unknown> { readonly selectedKeys: readonly string[]; readonly key?: string; readonly item?: T; readonly index?: number; }
export interface ListActivateDetail<T = unknown> { readonly key: string; readonly item: T; readonly index: number; }

const BaseEl = (typeof HTMLElement !== 'undefined' ? HTMLElement : class {}) as typeof HTMLElement;
const SELS = new Set<string>(['none', 'single', 'multiple']), COMPS = new Set<string>(['exact', 'partial', 'stale', 'unknown']), ALIGNS = new Set<string>(['start', 'center', 'end', 'nearest']);
const UPGRADE = ['items', 'itemKey', 'selection', 'selectedKeys', 'renderItem', 'estimateSize', 'completeness', 'totalKnown', 'disabled', 'loading'] as const;
const EST = 36, SNAP_CAP = 32, NESTED = 'button,input,textarea,select,summary,a[href],[contenteditable=""],[contenteditable="true"],[contenteditable="plaintext-only"],[role="button"],[role="checkbox"],[role="switch"],[role="link"]';
const isObj = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null;
const isDis = (v: unknown): boolean => isObj(v) && v['disabled'] === true;
const defKey = (v: unknown, i: number): string => { const k = isObj(v) ? (v['id'] ?? v['key']) : undefined; return typeof k === 'string' && k ? k : typeof k === 'number' && Number.isFinite(k) ? String(k) : String(i); };
let listSeq = 0;

function syncRow(row: ImpRow, item: unknown, st: ListItemState): ImpRow {
  row.setAttribute('data-list-managed', '');
  const o = isObj(item), tr = o ? (item['trailing'] ?? item['meta']) : undefined, trail = tr != null ? String(tr) : '';
  row.title = o ? String(item['title'] ?? item['label'] ?? st.key) : (item == null ? '' : String(item));
  row.subtitle = o && typeof item['subtitle'] === 'string' ? item['subtitle'] : o && typeof item['description'] === 'string' ? item['description'] : '';
  row.interactive = true; row.selected = st.selected; row.disabled = st.disabled;
  let sp = row.querySelector<HTMLSpanElement>(':scope > [data-part="row-trailing"]');
  if (trail) { if (!sp) { sp = row.ownerDocument.createElement('span'); sp.dataset['part'] = 'row-trailing'; sp.dataset['slot'] = 'trailing'; row.appendChild(sp); } sp.textContent = trail; } else sp?.remove();
  return row;
}

export class ImpList<T = unknown> extends BaseEl {
  static readonly observedAttributes = ['selection', 'estimate-size', 'completeness', 'total-known', 'disabled', 'loading'] as const;
  #items: readonly T[] = []; #keys: string[] = []; #idx = new Map<string, number>();
  #itemKey: ListKeyFn<T> | null = null; #renderItem: ListRenderFn<T> | null = null;
  readonly #sel = new Set<string>(); readonly #rows = new Map<string, HTMLElement>(); readonly #elKey = new WeakMap<Element, string>();
  readonly #meta = new WeakMap<HTMLElement, { item: T; idx: number; sel: boolean; act: boolean; dis: boolean }>();
  #active: string | null = null; #anchor: string | null = null; #hadItems = false; #uid = ''; #rendering = false;
  #virt: Virtualizer | null = null; #ro: VisibleListVirtualizerHandle | null = null; #ac: AbortController | null = null;
  #drv: DrivableHandle | null = null; #lead: HTMLDivElement | null = null; #trail: HTMLDivElement | null = null;

  get items(): readonly T[] { return this.#items; }
  set items(v: readonly T[]) { this.#items = Array.isArray(v) ? v : []; this.#hadItems = true; this.#rebuild(true); }
  get itemKey(): ListKeyFn<T> | null { return this.#itemKey; }
  set itemKey(fn: ListKeyFn<T> | null) { this.#itemKey = typeof fn === 'function' ? fn : null; this.#rebuild(true); }
  get renderItem(): ListRenderFn<T> | null { return this.#renderItem; }
  set renderItem(fn: ListRenderFn<T> | null) { this.#renderItem = typeof fn === 'function' ? fn : null; this.#clearRows(); this.#rebuild(false); }
  get selection(): ListSelectionMode { const s = this.getAttribute('selection'); return s && SELS.has(s) ? (s as ListSelectionMode) : 'none'; }
  set selection(v: ListSelectionMode) { this.setAttribute('selection', SELS.has(v) ? v : 'none'); }
  get selectedKeys(): readonly string[] { return [...this.#sel]; }
  set selectedKeys(v: Iterable<string>) { this.#setSel(v ? [...v] : [], false); }
  get activeKey(): string | null { return this.#active; }
  get mountedCount(): number { return this.#rows.size; }
  get estimateSize(): number { const n = Number(this.getAttribute('estimate-size')); return Number.isFinite(n) && n > 0 ? n : EST; }
  set estimateSize(v: number) { if (Number.isFinite(v) && v > 0) this.setAttribute('estimate-size', String(v)); else this.removeAttribute('estimate-size'); }
  get completeness(): ListCompleteness { const c = this.getAttribute('completeness'); return c && COMPS.has(c) ? (c as ListCompleteness) : 'exact'; }
  set completeness(v: ListCompleteness) { this.setAttribute('completeness', COMPS.has(v) ? v : 'exact'); }
  get totalKnown(): number | null { const r = this.getAttribute('total-known'), n = r !== null && r.trim() ? Number(r) : NaN; return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : (this.completeness === 'unknown' ? null : this.#items.length); }
  set totalKnown(v: number | null | undefined) { if (typeof v === 'number' && Number.isFinite(v) && v >= 0) this.setAttribute('total-known', String(Math.trunc(v))); else this.removeAttribute('total-known'); }
  get totalExact(): boolean { return this.completeness === 'exact' && this.totalKnown === this.#items.length; }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', Boolean(v)); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }

  connectedCallback(): void {
    const bag = this as unknown as Record<string, unknown>;
    for (const k of UPGRADE) if (Object.prototype.hasOwnProperty.call(this, k)) { const v = bag[k]; delete bag[k]; bag[k] = v; }
    if (this.#ac && !this.#ac.signal.aborted) return;
    defineRow();
    const ac = (this.#ac = new AbortController()), doc = this.ownerDocument;
    do { this.#uid = `imp-lst-${++listSeq}`; } while (doc.getElementById(`${this.#uid}-0`));
    (this.#lead ??= Object.assign(doc.createElement('div'), { ariaHidden: 'true' })).dataset['part'] = 'spacer-before';
    (this.#trail ??= Object.assign(doc.createElement('div'), { ariaHidden: 'true' })).dataset['part'] = 'spacer-after';
    this.prepend(this.#lead); this.append(this.#trail);
    this.#virt = createVirtualizer({ count: this.#items.length, estimateSize: this.estimateSize, keyFor: (i) => this.#keys[i] ?? String(i), overscan: 4, signal: ac.signal });
    this.#ro = attachVisibleListVirtualizer(this, this.#virt, {
      keyOf: (t) => this.#elKey.get(t), isRendering: () => this.#rendering,
      paint: (r) => this.#paint(r), syncSpacers: (b, a) => this.#spacers(b, a), signal: ac.signal,
    });
    this.#rebuild(false); attachKeyboardScrollAnchor(this, { signal: ac.signal });
    this.addEventListener('keydown', (e) => this.#onKey(e), { signal: ac.signal });
    this.addEventListener('click', (e) => this.#onClick(e, false), { signal: ac.signal });
    this.addEventListener('dblclick', (e) => this.#onClick(e, true), { signal: ac.signal });
    this.#wireDrivable(ac.signal);
  }
  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void { if (this.isConnected) return; this.#ro?.disconnect(); this.#ro = null; this.#ac?.abort(); this.#ac = null; this.#virt = null; this.#drv = null; this.#clearRows(); }
  attributeChangedCallback(name: string, o: string | null, n: string | null): void {
    if (o === n || !this.#ac) return;
    if (name === 'selection') { if (this.selection === 'none') this.#sel.clear(); else if (this.selection === 'single' && this.#sel.size > 1) { const f = [...this.#sel][0]!; this.#sel.clear(); this.#sel.add(f); } }
    this.#rebuild(true);
  }
  scrollToKey(key: string, align: ScrollAlign = 'nearest'): number | null { const i = this.#idx.get(key); return i === undefined ? null : this.scrollToIndex(i, align); }
  scrollToIndex(index: number, align: ScrollAlign = 'nearest'): number {
    if (!this.#virt || !this.#items.length) return 0;
    if (this.#virt.viewportSize <= 0) { const hid = isInInactivePane(this); this.#virt.setViewport(hid ? this.#virt.scrollOffset : this.scrollTop, (hid ? 0 : this.clientHeight) || this.estimateSize * 8); }
    return this.#jumpTop(this.#virt.scrollToIndex(Math.max(0, Math.min(this.#items.length - 1, Math.trunc(index))), { align }));
  }
  #jumpTop(top: number): number { if (this.#ro) this.#ro.jump(top); else { this.scrollTop = top; if (this.#virt) { this.#virt.setViewport(top, this.clientHeight || this.#virt.viewportSize); this.#paint(this.#virt.range()); } } return top; }
  #clearRows(): void { for (const el of this.#rows.values()) { this.#ro?.unobserve(el); el.remove(); } this.#rows.clear(); }
  #spacers(b: number, a: number): void { if (this.#lead) this.#lead.style.blockSize = `${Math.max(0, b)}px`; if (this.#trail) this.#trail.style.blockSize = `${Math.max(0, a)}px`; }
  #scan(from: number, step: 1 | -1): number { for (let i = from; i >= 0 && i < this.#items.length; i += step) if (!isDis(this.#items[i])) return i; return -1; }

  #rebuild(bump: boolean): void {
    const kf = this.#itemKey ?? defKey;
    this.#keys = new Array<string>(this.#items.length); this.#idx.clear();
    for (let i = 0; i < this.#items.length; i++) { const k = String(kf(this.#items[i]!, i)); this.#keys[i] = k; if (!this.#idx.has(k)) this.#idx.set(k, i); }
    if (this.#hadItems) for (const k of [...this.#sel]) { const i = this.#idx.get(k); if (i === undefined || isDis(this.#items[i])) this.#sel.delete(k); }
    if (this.#active === null || !this.#idx.has(this.#active) || isDis(this.#items[this.#idx.get(this.#active)!])) {
      const fi = this.#scan(0, 1); this.#active = [...this.#sel][0] ?? (fi >= 0 ? this.#keys[fi]! : null);
    }
    if (!this.#virt || !this.isConnected) { if (bump) this.#drv?.bumpEpoch(); return; }
    const sel = this.selection;
    this.setAttribute('role', sel === 'none' ? 'list' : 'listbox');
    if (sel === 'multiple') this.setAttribute('aria-multiselectable', 'true'); else this.removeAttribute('aria-multiselectable');
    if (this.disabled) this.setAttribute('aria-disabled', 'true'); else this.removeAttribute('aria-disabled');
    if (this.loading) this.setAttribute('aria-busy', 'true'); else this.removeAttribute('aria-busy');
    this.toggleAttribute('data-empty', !this.#items.length);
    this.#virt.setItems({ count: this.#items.length, keyFor: (i) => this.#keys[i] ?? String(i), estimateSize: this.estimateSize });
    if (this.#ro) this.#ro.rebuild(); else { this.#virt.setViewport(this.scrollTop, this.clientHeight); this.#paint(this.#virt.range()); }
    if (bump) this.#drv?.bumpEpoch();
  }

  #paint(r: VirtualRange): void {
    if (!this.#lead || !this.#trail) return;
    this.#rendering = true;
    try {
      const keep = new Set<string>(), isBox = this.selection !== 'none', lDis = this.disabled, setSize = String(this.totalKnown ?? -1), doc = this.ownerDocument;
      let cursor: ChildNode = this.#trail, actIn = false, lost = false;
      for (let p = r.items.length - 1; p >= 0; p--) {
        const idx = r.items[p]!.index, k = this.#keys[idx];
        if (k === undefined || keep.has(k)) continue;
        keep.add(k);
        const item = this.#items[idx]!, dis = lDis || isDis(item), isSel = isBox && this.#sel.has(k), isAct = k === this.#active;
        if (isAct && !dis) actIn = true;
        const st: ListItemState = { key: k, selected: isSel, active: isAct, disabled: dis }, ae = doc.activeElement;
        let el = this.#rows.get(k), refocus = false, sub = -1;
        const m = el && this.#renderItem ? this.#meta.get(el) : undefined;
        if (el && this.#renderItem && (!m || m.item !== item || m.idx !== idx || m.sel !== isSel || m.act !== isAct || m.dis !== dis)) {
          const hadFocus = Boolean(ae && el.contains(ae));
          const prevSub = hadFocus && ae !== el ? [...el.querySelectorAll<HTMLElement>(NESTED)].indexOf(ae as HTMLElement) : -1;
          const next = this.#renderItem(item, idx, st);
          if (next === el) {
            this.#meta.set(el, { item, idx, sel: isSel, act: isAct, dis });
            if (hadFocus && ae !== el && !el.contains(ae)) { sub = prevSub; refocus = true; }
          } else {
            sub = prevSub; refocus = hadFocus; this.#ro?.unobserve(el); el.remove();
            el = next; this.#meta.set(el, { item, idx, sel: isSel, act: isAct, dis });
            this.#elKey.set(el, k); this.#rows.set(k, el); this.#ro?.observe(el);
          }
        } else if (!el) {
          el = this.#renderItem ? this.#renderItem(item, idx, st) : syncRow(doc.createElement('imp-row') as ImpRow, item, st);
          if (this.#renderItem) this.#meta.set(el, { item, idx, sel: isSel, act: isAct, dis });
          this.#elKey.set(el, k); this.#rows.set(k, el); this.#ro?.observe(el);
        } else if (!this.#renderItem) syncRow(el as ImpRow, item, st);
        const setA = (n: string, v: string): void => { if (el!.getAttribute(n) !== v) el!.setAttribute(n, v); };
        const nid = `${this.#uid}-${idx}`; if (el.id !== nid) el.id = nid;
        if (el.dataset['key'] !== k) el.dataset['key'] = k;
        setA('data-list-managed', ''); setA('role', isBox ? 'option' : 'listitem');
        setA('aria-posinset', String(idx + 1)); setA('aria-setsize', setSize);
        if (isBox) setA('aria-selected', isSel ? 'true' : 'false'); else if (el.hasAttribute('aria-selected')) el.removeAttribute('aria-selected');
        if (el.hasAttribute('data-selected') !== isSel) el.toggleAttribute('data-selected', isSel);
        if (el.hasAttribute('data-active') !== isAct) el.toggleAttribute('data-active', isAct);
        if (dis) setA('aria-disabled', 'true'); else if (el.hasAttribute('aria-disabled')) el.removeAttribute('aria-disabled');
        const ti = !lDis && !dis && isAct ? 0 : -1; if (el.tabIndex !== ti) el.tabIndex = ti;
        moveChild(this, el, cursor); cursor = el;
        if (refocus && !dis) ((sub >= 0 ? el.querySelectorAll<HTMLElement>(NESTED)[sub] : undefined) ?? el).focus({ preventScroll: true });
      }
      const ae = doc.activeElement;
      for (const [k, el] of this.#rows) if (!keep.has(k)) { if (ae && el.contains(ae)) lost = true; this.#ro?.unobserve(el); el.remove(); this.#rows.delete(k); }
      this.tabIndex = !lDis && this.#items.length > 0 && !actIn ? 0 : -1;
      if (lost && !lDis && this.#items.length) ((actIn && this.#active !== null ? this.#rows.get(this.#active) : undefined) ?? this).focus({ preventScroll: true });
      this.#spacers(r.offsetBefore, r.offsetAfter);
    } finally { this.#rendering = false; }
  }

  #focusAt(i: number): void { const k = this.#keys[i]; if (k !== undefined) { this.#active = k; this.scrollToIndex(i, 'nearest'); const r = this.#rows.get(k); if (r) { r.focus({ preventScroll: true }); ensureFocusVisible(r); } this.#drv?.bumpEpoch(); } }
  #setSel(keys: readonly string[], emit: boolean, pivot?: string): void {
    const mode = this.selection, next: string[] = [], seen = new Set<string>();
    if (mode !== 'none') for (const raw of keys) {
      const k = String(raw), i = this.#idx.get(k);
      if (!seen.has(k) && (!this.#hadItems || (i !== undefined && !isDis(this.#items[i])))) { seen.add(k); next.push(k); }
    }
    if (mode === 'single' && next.length > 1) next.splice(0, next.length - 1);
    const same = next.length === this.#sel.size && next.every((k) => this.#sel.has(k));
    this.#sel.clear(); for (const k of next) this.#sel.add(k);
    if (pivot !== undefined) this.#active = pivot;
    if (this.#virt) this.#paint(this.#virt.range());
    if (!same) {
      this.#drv?.bumpEpoch();
      if (emit) {
        const pi = pivot !== undefined ? this.#idx.get(pivot) : undefined;
        const d: ListSelectDetail<T> = { selectedKeys: [...this.#sel], ...(pivot !== undefined ? { key: pivot } : {}), ...(pi !== undefined ? { index: pi, item: this.#items[pi]! } : {}) };
        emitEvent(this, 'imp-select', d); emitEvent(this, 'imp-change', d);
      }
    }
  }
  #rangeSel(to: number): void { const a = (this.#anchor !== null ? this.#idx.get(this.#anchor) : undefined) ?? to, s = new Set(this.#sel); for (let i = Math.min(a, to); i <= Math.max(a, to); i++) if (!isDis(this.#items[i])) s.add(this.#keys[i]!); this.#setSel([...s], true, this.#keys[to]); }
  #toggle(k: string): void { this.#anchor = k; const s = new Set(this.#sel); if (s.has(k)) s.delete(k); else s.add(k); this.#setSel([...s], true, k); }
  #activateAt(i: number): boolean { const k = this.#keys[i], item = this.#items[i]; if (this.disabled || k === undefined || item === undefined || isDis(item)) return false; this.#focusAt(i); emitEvent<ListActivateDetail<T>>(this, 'imp-activate', { key: k, item, index: i }); emitEvent(this, 'imp-action', { id: 'activate', itemKey: k, index: i }); return true; }
  #onClick(ev: MouseEvent, dbl: boolean): void {
    if (this.disabled || !(ev.target instanceof Element)) return;
    let row: Element | null = ev.target; while (row && row.parentElement !== this) row = row.parentElement;
    const k = row ? this.#elKey.get(row) : undefined, i = k !== undefined ? this.#idx.get(k) : undefined;
    if (!row || k === undefined || i === undefined || isDis(this.#items[i])) return;
    const ctl = ev.target.closest(NESTED); if (ctl && ctl !== row && row.contains(ctl)) return;
    if (dbl || this.selection === 'none') { this.#activateAt(i); return; }
    this.#focusAt(i); if (this.selection === 'single') { this.#anchor = k; this.#setSel([k], true, k); } else if (ev.shiftKey) this.#rangeSel(i); else this.#toggle(k);
  }
  #onKey(ev: KeyboardEvent): void {
    if (this.disabled || !this.#items.length || ev.isComposing || ev.keyCode === 229 || ev.altKey) return;
    if (ev.target instanceof Element) { const c = ev.target.closest(NESTED); if (c && c.parentElement !== this && this.contains(c)) return; }
    if (ev.metaKey || ev.ctrlKey) {
      if (!ev.shiftKey && ev.key.toLowerCase() === 'a' && this.selection === 'multiple') { ev.preventDefault(); this.#setSel(this.#keys.filter((_, i) => !isDis(this.#items[i])), true, this.#active ?? undefined); }
      return;
    }
    const cur = (this.#active !== null ? this.#idx.get(this.#active) : undefined) ?? 0, last = this.#items.length - 1;
    const pg = Math.max(1, Math.floor((this.clientHeight || this.estimateSize * 6) / this.estimateSize));
    const pd = this.#scan(Math.min(last, cur + pg), 1), pu = this.#scan(Math.max(0, cur - pg), -1);
    const step = ev.key === 'ArrowDown' ? this.#scan(cur + 1, 1) : ev.key === 'ArrowUp' ? this.#scan(cur - 1, -1)
      : ev.key === 'Home' ? this.#scan(0, 1) : ev.key === 'End' ? this.#scan(last, -1)
      : ev.key === 'PageDown' ? (pd >= 0 ? pd : this.#scan(last, -1)) : ev.key === 'PageUp' ? (pu >= 0 ? pu : this.#scan(0, 1)) : -2;
    if (step !== -2) {
      ev.preventDefault(); if (step < 0) return;
      if (ev.shiftKey && this.selection === 'multiple') { this.#anchor ??= this.#keys[cur] ?? null; this.#focusAt(step); this.#rangeSel(step); } else this.#focusAt(step);
      return;
    }
    const k = this.#keys[cur];
    if (ev.key === ' ' && this.selection !== 'none') {
      ev.preventDefault(); if (k === undefined || isDis(this.#items[cur])) return;
      if (this.selection === 'single') { this.#anchor = k; this.#setSel([k], true, k); } else if (ev.shiftKey) this.#rangeSel(cur); else this.#toggle(k);
    } else if (ev.key === 'Enter') {
      ev.preventDefault(); if (k !== undefined && this.selection === 'single' && !isDis(this.#items[cur])) { this.#anchor = k; this.#setSel([k], true, k); }
      this.#activateAt(cur);
    }
  }

  #must(raw: unknown): { key: string; index: number } { if (typeof raw !== 'string' || !raw) throw new Error('itemKey required'); const index = this.#idx.get(raw); if (index === undefined) throw new Error(`Unknown itemKey '${raw}'`); return { key: raw, index }; }
  #wireDrivable(signal: AbortSignal): void {
    const S = { type: 'string' } as const;
    this.#drv = attachDrivable(this, {
      kind: 'imp-list', key: () => this.dataset['key'] ?? this.id, label: () => this.getAttribute('aria-label')?.trim() || 'List',
      state: (): JsonObject => { const all = [...this.#sel]; return { completeness: this.completeness, totalKnown: this.totalKnown, totalExact: this.totalExact, count: this.#items.length, mountedCount: this.#rows.size, selection: this.selection, selectedCount: all.length, selectedKeys: all.slice(0, SNAP_CAP), selectedTruncated: all.length > SNAP_CAP, activeKey: this.#active, disabled: this.disabled, loading: this.loading }; },
      commands: [
        { id: 'list.select', title: 'Select items', description: 'Selects items by itemKey/keys.', door: 'two-way', capabilities: ['ui.select'],
          argsSchema: { type: 'object', additionalProperties: false, properties: { itemKey: S, keys: { type: 'array', items: S }, mode: { type: 'string', enum: ['set', 'replace', 'add', 'remove', 'toggle', 'clear'] } } },
          run: (a) => {
            if (this.disabled || this.selection === 'none') throw new Error('Selection disabled');
            const prev = [...this.#sel], pAct = this.#active, pTop = this.scrollTop, m = typeof a['mode'] === 'string' ? a['mode'] : 'set';
            const raw = m === 'clear' ? [] : Array.isArray(a['keys']) ? a['keys'].map(String) : a['itemKey'] !== undefined ? [String(a['itemKey'])] : [];
            for (const k of raw) { const { index } = this.#must(k); if (raw.length === 1 && isDis(this.#items[index])) throw new Error(`Item '${k}' disabled`); }
            const pv = [...raw].reverse().find((k) => !isDis(this.#items[this.#idx.get(k)!]));
            const next = m === 'clear' ? [] : m === 'add' ? [...new Set([...prev, ...raw])] : m === 'remove' ? prev.filter((k) => !raw.includes(k)) : m === 'toggle' ? [...prev.filter((k) => !raw.includes(k)), ...raw.filter((k) => !prev.includes(k))] : raw;
            if (pv !== undefined) this.scrollToKey(pv, 'nearest');
            this.#setSel(next, true, pv); const out = [...this.#sel];
            return { value: out, undo: () => { this.#setSel(prev, true, pAct ?? undefined); this.#jumpTop(pTop); }, redo: () => { if (pv !== undefined) this.scrollToKey(pv, 'nearest'); this.#setSel(out, true, pv); } };
          } },
        { id: 'list.activate', title: 'Activate item', description: 'Scrolls to and activates itemKey.', door: 'two-way', capabilities: ['ui.select'],
          argsSchema: { type: 'object', additionalProperties: false, required: ['itemKey'], properties: { itemKey: S } },
          run: (a) => { const { key, index } = this.#must(a['itemKey']); if (!this.#activateAt(index)) throw new Error(`Item '${key}' disabled`); return { value: { itemKey: key, index } }; } },
        { id: 'list.scroll_to', title: 'Scroll to item', description: 'Scrolls to itemKey or index.', door: 'two-way', capabilities: ['ui.navigate'],
          argsSchema: { type: 'object', additionalProperties: false, properties: { itemKey: S, index: { type: 'number' }, align: { type: 'string', enum: ['start', 'center', 'end', 'nearest'] } } },
          run: (a) => {
            const align: ScrollAlign = typeof a['align'] === 'string' && ALIGNS.has(a['align']) ? (a['align'] as ScrollAlign) : 'nearest', prev = this.scrollTop;
            const idx = a['itemKey'] !== undefined ? this.#must(a['itemKey']).index : typeof a['index'] === 'number' && Number.isFinite(a['index']) && a['index'] >= 0 && this.#items.length ? Math.min(this.#items.length - 1, Math.trunc(a['index'])) : -1;
            if (idx < 0) throw new Error('itemKey or index required');
            return { value: { scrollTop: this.scrollToIndex(idx, align), index: idx, itemKey: this.#keys[idx] ?? null }, undo: () => { this.#jumpTop(prev); }, redo: () => { this.scrollToIndex(idx, align); } };
          } },
      ],
    }, { signal });
  }
}

export function defineList(): typeof ImpList { if (typeof customElements !== 'undefined' && !customElements.get(IMP_LIST_TAG)) customElements.define(IMP_LIST_TAG, ImpList); return ImpList; }
defineList();
