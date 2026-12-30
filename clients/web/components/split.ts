// <imp-split> — N-pane resizable split with zero-reparent responsive modes, zoom & edge-peek (clients/web/SPEC.md).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { isElementInert } from '../core/focus';
import { attachDrag } from '../core/gesture';
import type { SplitBreakpoint, SplitMode, SplitOrientation, TrackSize } from '../core/layout';
import { attachPress } from '../core/press';
import { type PaneSlideSide, type VisibleResizeObserver, cancelPaneSlide, createVisibleResizeObserver, isInInactivePane, isRtl, isSelfInactivePane, runPaneSlide, upgradeProps } from './scroll_helpers';
export const [KEY_STEP_PX, KEY_FAST_STEP_PX, COLLAPSE_DRAG_PX] = [24, 96, 48];
const [PEEK_DWELL_MS, SEP_PX] = [140, 1];
const fmtSlide = (x: number, y: number): string => `translate3d(${x}%, ${y}%, 0)`;
type CollapseMode = Exclude<SplitMode, 'split'>;
const CMODES = new Set<string>(['drawer-trail', 'drawer-lead', 'tabs', 'nav-stack']);
const TRACK_RE = /^(\d+(?:\.\d+)?)(px|fr|%)$/;
let splitSeq = 0;

const parseTrack = (t: TrackSize): { value: number; unit: 'px' | 'fr' | '%' } | null => {
  const m = typeof t === 'string' ? TRACK_RE.exec(t.trim()) : null;
  return m && Number.isFinite(+m[1]!) ? { value: +m[1]!, unit: m[2] as 'px' | 'fr' | '%' } : null;
};
const parseSizes = (raw: string | null): TrackSize[] => !raw?.trim() ? [] : raw.trim().split(/[\s,]+/).filter(Boolean).map((tok) =>
  Number.isFinite(+tok) && +tok >= 0 ? +tok : parseTrack(tok) ? tok : 1);
const parseNums = (raw: string | null): number[] => raw ? raw.split(/[\s,]+/).filter(Boolean).map((s) => (Number.isFinite(+s) && +s >= 0 ? +s : 0)) : [];
const toIdxSet = (v: readonly (string | boolean | number)[]): Set<number> => {
  const out = new Set<number>();
  v.forEach((p, i) => { if (p === true || p === 'true') out.add(i); else if (p !== false && p !== 'false' && p !== '' && Number.isInteger(+p) && +p >= 0) out.add(+p); });
  return out;
};
const parseIdxSet = (raw: string | null): Set<number> => (raw ? toIdxSet(raw.split(/[\s,]+/).filter(Boolean)) : new Set());
const toBp = (bp: number, mode: unknown, primary?: unknown): SplitBreakpoint[] =>
  Number.isFinite(bp) && bp > 0 && typeof mode === 'string' && CMODES.has(mode)
    ? [{ belowPx: bp, mode: mode as CollapseMode, ...(typeof primary === 'string' && primary ? { primary } : {}) }] : [];
const parseBps = (raw: string | null): SplitBreakpoint[] => {
  const t = raw?.trim();
  if (!t) return [];
  if (t.startsWith('[')) {
    try {
      const a = JSON.parse(t) as unknown;
      return Array.isArray(a) ? a.flatMap((x) => (x && typeof x === 'object' ? toBp(Number((x as Record<string, unknown>)['belowPx'] ?? (x as Record<string, unknown>)['maxPx']), (x as Record<string, unknown>)['mode'], (x as Record<string, unknown>)['primary']) : [])) : [];
    } catch { return []; }
  }
  return t.split(',').flatMap((s) => { const [k, v, pr] = s.split(':').map((p) => p.trim()); return toBp(Number(k), v, pr); });
};
const isFlex = (t: TrackSize): boolean => typeof t === 'number' || parseTrack(t)?.unit === 'fr';
const flexW = (t: TrackSize): number => (typeof t === 'number' ? Math.max(0, t) : Math.max(0, parseTrack(t)?.value ?? 1));
const fmt = (n: number): number => (Number.isFinite(n) && n >= 0 ? Number(n.toFixed(6)) : 0);

export class ImpSplit extends HTMLElement {
  static readonly observedAttributes = ['orientation', 'sizes', 'min-px', 'collapsible', 'collapsed', 'breakpoints', 'collapse-below', 'active-pane'];
  private readonly _uid = `imp-split-${++splitSeq}`;
  private _sizes: TrackSize[] = []; private _defaults: TrackSize[] = []; private _saved: (TrackSize | undefined)[] = [];
  private _minPx: number[] = []; private _collapsible = new Set<number>(); private _collapsed = new Set<number>();
  private _bps: SplitBreakpoint[] = []; private _mode: SplitMode = 'split'; private _activePane = 0;
  private _zoom: number | null = null; private _peek: number | null = null; private _dragging = false; private _syncing = false;
  private _peekTimer: ReturnType<typeof setTimeout> | null = null; private _peekAc: AbortController | null = null;
  private _seps: HTMLDivElement[] = []; private _sepAxis: SplitOrientation = 'horizontal'; private _sepAc: AbortController | null = null;
  private _peekLead: HTMLButtonElement | null = null; private _peekTrail: HTMLButtonElement | null = null; private _zoomChip: HTMLButtonElement | null = null;
  private _ac: AbortController | null = null; private _ro: VisibleResizeObserver | null = null; private _mo: MutationObserver | null = null;
  private _drivable: DrivableHandle | null = null; private _laidOut = false; private _prevSingle: number | null = null; private _prevZoom: number | null = null; private _vis = new WeakMap<HTMLElement, boolean>(); private _raf: number | null = null; private _rafAnim = true;

  get orientation(): SplitOrientation { return this.getAttribute('orientation') === 'vertical' ? 'vertical' : 'horizontal'; }
  set orientation(v: SplitOrientation) { this.setAttribute('orientation', v === 'vertical' ? 'vertical' : 'horizontal'); }
  get sizes(): readonly TrackSize[] { this._ensureTracks(); return [...this._sizes]; }
  set sizes(v: readonly TrackSize[]) {
    this._sizes = v.map((t) => (typeof t === 'number' ? (Number.isFinite(t) && t >= 0 ? t : 0) : parseTrack(t) ? t : 1));
    if (!this._defaults.length) this._defaults = [...this._sizes];
    this._reflectSizes(); this._layout();
  }
  get minPx(): readonly number[] { return [...this._minPx]; }
  set minPx(v: readonly number[]) { this._minPx = v.map((n) => (Number.isFinite(n) && n >= 0 ? n : 0)); this._layout(); }
  get collapsible(): readonly boolean[] { return this._panes().map((_, i) => this._collapsible.has(i)); }
  set collapsible(v: readonly (boolean | number)[]) { this._collapsible = toIdxSet(v); this._layout(); }
  get collapsed(): readonly boolean[] { return this._panes().map((_, i) => this._collapsed.has(i)); }
  set collapsed(v: readonly (boolean | number)[]) { this._collapsed = toIdxSet(v); this._reflectCollapsed(); this._layout(); }
  get breakpoints(): readonly SplitBreakpoint[] { return [...this._bps]; }
  set breakpoints(v: readonly SplitBreakpoint[]) { this._bps = v.filter((b) => Number.isFinite(b.belowPx) && b.belowPx > 0 && CMODES.has(b.mode)); this._layout(); }
  get collapseBelow(): readonly SplitBreakpoint[] { return this.breakpoints; }
  set collapseBelow(v: readonly SplitBreakpoint[]) { this.breakpoints = v; }
  get mode(): SplitMode { return this._mode; }
  get activePane(): number { return this._activePane; }
  set activePane(v: number) { if (Number.isInteger(v) && v >= 0) { this._activePane = v; this._layout(); } }
  get zoomedIndex(): number | null { return this._zoom; }
  get peekingIndex(): number | null { return this._peek; }
  get dragging(): boolean { return this._dragging; }
  get paneSizesPx(): readonly number[] { return this._solvePx(this._panes().length, this._axisPx()); }

  setCollapsed(idx: number, next: boolean, emit = true): boolean {
    const n = this._panes().length;
    if (idx < 0 || idx >= n || next === this._collapsed.has(idx) || (next && n - this._collapsed.size <= 1)) return false;
    this._ensureTracks(n);
    if (next) { this._saved[idx] = this._sizes[idx]; this._collapsed.add(idx); }
    else {
      this._collapsed.delete(idx);
      if (this._peek === idx) { this._peekAc?.abort(); this._peekAc = null; this._peek = null; }
      if (this._saved[idx] !== undefined) this._sizes[idx] = this._saved[idx]!;
    }
    this._reflectCollapsed(); this._layout(); if (emit) this._emitChange(); return true;
  }
  toggleCollapse(idx: number): boolean { return this.setCollapsed(idx, !this._collapsed.has(idx)); }
  resetSizes(emit = true): void {
    const n = this._panes().length;
    this._collapsed.clear(); this.closePeek();
    this._sizes = this._defaults.length === n ? [...this._defaults] : Array.from({ length: n }, () => 1);
    this._reflectSizes(); this._reflectCollapsed(); this._layout(); if (emit) this._emitChange();
  }
  zoomPane(target: number | HTMLElement | null): number | null {
    const panes = this._panes(), raw = target === null ? null : typeof target === 'number' ? target : panes.indexOf(target);
    const next = raw !== null && raw >= 0 && raw < panes.length ? raw : null;
    if (this._zoom === next) return this._zoom;
    this._zoom = next; this.closePeek(); this._layout();
    this.dispatchEvent(new CustomEvent('imp-zoom', { bubbles: true, composed: true, detail: { index: this._zoom } }));
    return this._zoom;
  }
  toggleZoom(target?: number | HTMLElement): number | null {
    if (this._zoom !== null) return this.zoomPane(null);
    const panes = this._panes(), ae = this.ownerDocument.activeElement;
    return this.zoomPane(target ?? Math.max(0, panes.findIndex((p) => p === ae || Boolean(ae && p.contains(ae)))));
  }
  openPeek(idx: number): boolean {
    const n = this._panes().length;
    if (this._mode !== 'split' || this._zoom !== null || this.orientation !== 'horizontal' || (idx !== 0 && idx !== n - 1) || !this._collapsed.has(idx)) return false;
    this._peek = idx; this._layout(); return true;
  }
  closePeek(): void {
    this._clearPeekTimer(); this._peekAc?.abort(); this._peekAc = null;
    if (this._peek !== null) { this._peek = null; this._layout(); }
  }
  moveSeparator(sepIdx: number, deltaPx: number, emit = true): boolean {
    const n = this._panes().length, pair = this._adjOpen(sepIdx, n);
    if (!pair || !Number.isFinite(deltaPx)) return false;
    const px = this._solvePx(n, this._axisPx());
    this._resizePair(pair[0], pair[1], px[pair[0]]! + deltaPx, px);
    this._reflectSizes(); this._layout(); if (emit) this._emitChange(); return true;
  }

  connectedCallback(): void {
    upgradeProps(this, ['orientation', 'sizes', 'minPx', 'collapsible', 'collapsed', 'breakpoints', 'collapseBelow', 'activePane']);
    const bpAttr = this.getAttribute('breakpoints') ?? this.getAttribute('collapse-below');
    if (!this._sizes.length && this.hasAttribute('sizes')) { this._sizes = parseSizes(this.getAttribute('sizes')); this._defaults = [...this._sizes]; }
    if (!this._minPx.length && this.hasAttribute('min-px')) this._minPx = parseNums(this.getAttribute('min-px'));
    if (!this._collapsible.size && this.hasAttribute('collapsible')) this._collapsible = parseIdxSet(this.getAttribute('collapsible'));
    if (!this._collapsed.size && this.hasAttribute('collapsed')) this._collapsed = parseIdxSet(this.getAttribute('collapsed'));
    if (!this._bps.length && bpAttr) this._bps = parseBps(bpAttr);
    if (this.hasAttribute('active-pane')) { const n = Number(this.getAttribute('active-pane')); if (Number.isInteger(n) && n >= 0) this._activePane = n; }
    if (!this._zoomChip) {
      const mk = (part: string, txt: string): HTMLButtonElement => { const b = document.createElement('button'); b.type = 'button'; b.dataset['part'] = part; b.textContent = txt; b.hidden = true; return b; };
      this._peekLead = mk('peek-edge', ''); this._peekLead.dataset['side'] = 'start'; this._peekLead.tabIndex = -1;
      this._peekTrail = mk('peek-edge', ''); this._peekTrail.dataset['side'] = 'end'; this._peekTrail.tabIndex = -1;
      this._zoomChip = mk('zoom-chip', 'Exit zoom'); this._zoomChip.setAttribute('aria-label', 'Exit single-pane zoom');
      this.append(this._peekLead, this._peekTrail, this._zoomChip);
    }
    this._ac?.abort();
    const ac = (this._ac = new AbortController());
    attachPress(this._zoomChip!, { signal: ac.signal, onPress: () => { this.zoomPane(null); } });
    this._wirePeek(this._peekLead!, () => 0, ac.signal);
    this._wirePeek(this._peekTrail!, () => this._panes().length - 1, ac.signal);
    this.addEventListener('keydown', (ev: KeyboardEvent) => { if (ev.key === 'Escape' && this._peek !== null && !ev.defaultPrevented) { ev.preventDefault(); this.closePeek(); } }, { signal: ac.signal });
    this._ro = createVisibleResizeObserver(this, () => this._layout(), { probe: this, onResume: () => this._schedLayout(false), signal: ac.signal }); this._ro.observe(this);
    if (typeof MutationObserver === 'function') {
      this._mo = new MutationObserver((rs) => { if (!isInInactivePane(this) && rs.some((r) => [...r.addedNodes, ...r.removedNodes].some((nd) => nd instanceof HTMLElement && !nd.dataset['part']))) this._layout(); });
      this._mo.observe(this, { childList: true });
    }
    this._drivable = attachDrivable(this, {
      kind: 'split', label: () => this.getAttribute('aria-label') ?? `${this.orientation} split`,
      state: () => ({ orientation: this.orientation, mode: this._mode, sizes: [...this._sizes], collapsed: this.collapsed, zoomedIndex: this._zoom }),
      commands: [
        { id: 'split.resize', title: 'Resize split', description: 'Set split track sizes.', door: 'two-way', capabilities: ['ui.layout'],
          argsSchema: { type: 'object', required: ['sizes'], additionalProperties: false, properties: { sizes: { type: 'array' } } },
          run: (a) => { const raw = Array.isArray(a['sizes']) ? (a['sizes'] as TrackSize[]) : this._sizes, prev = [...this._sizes]; this.sizes = raw; this._emitChange(); return { value: [...this._sizes], undo: () => { this.sizes = prev; }, redo: () => { this.sizes = raw; } }; } },
        { id: 'split.toggle_collapse', title: 'Collapse pane', description: 'Toggle collapsed state of a split pane.', door: 'two-way', capabilities: ['ui.layout'],
          argsSchema: { type: 'object', required: ['index'], additionalProperties: false, properties: { index: { type: 'integer', minimum: 0 } } },
          run: (a) => { const i = typeof a['index'] === 'number' ? Math.trunc(a['index']) : 0, p = this._collapsed.has(i); this.setCollapsed(i, !p); return { value: this._collapsed.has(i), undo: () => { this.setCollapsed(i, p); }, redo: () => { this.setCollapsed(i, !p); } }; } },
        { id: 'split.toggle_zoom', title: 'Zoom pane', description: 'Toggle single-pane zoom.', door: 'two-way', capabilities: ['ui.layout'],
          argsSchema: { type: 'object', additionalProperties: false, properties: { index: { type: 'integer', minimum: 0 } } },
          run: (a) => { const p = this._zoom, nx = this.toggleZoom(typeof a['index'] === 'number' ? Math.trunc(a['index']) : undefined); return { value: nx, undo: () => { this.zoomPane(p); }, redo: () => { this.zoomPane(nx); } }; } },
        { id: 'split.reset', title: 'Reset split', description: 'Restore default split sizes.', door: 'two-way', capabilities: ['ui.layout'],
          run: () => { const p = [...this._sizes], pc = [...this._collapsed]; this.resetSizes(); return { value: [...this._sizes], undo: () => { this.collapsed = pc; this.sizes = p; }, redo: () => this.resetSizes() }; } },
      ],
    }, { signal: ac.signal });
    this._layout();
  }

  disconnectedCallback(): void {
    this._cancelLayout(); for (const p of this._panes()) cancelPaneSlide(p); this._laidOut = false; this._prevSingle = this._prevZoom = null; this._vis = new WeakMap();
    this._clearPeekTimer(); this._peekAc?.abort(); this._peekAc = null; this._dragging = false; this.removeAttribute('data-dragging');
    this._ro?.disconnect(); this._ro = null; this._mo?.disconnect(); this._mo = null;
    this._sepAc?.abort(); this._sepAc = null; this._ac?.abort(); this._ac = null; this._drivable = null;
  }

  attributeChangedCallback(name: string, prev: string | null, next: string | null): void {
    if (prev === next || this._syncing || !this.isConnected) return;
    if (name === 'sizes') { this._sizes = parseSizes(next); if (!this._defaults.length) this._defaults = [...this._sizes]; }
    else if (name === 'min-px') this._minPx = parseNums(next);
    else if (name === 'collapsible') this._collapsible = parseIdxSet(next);
    else if (name === 'collapsed') this._collapsed = parseIdxSet(next);
    else if (name === 'breakpoints' || name === 'collapse-below') this._bps = parseBps(next);
    else if (name === 'active-pane') { const n = Number(next); if (Number.isInteger(n) && n >= 0) this._activePane = n; }
    this._layout();
  }

  private _panes(): HTMLElement[] { return Array.from(this.children).filter((c): c is HTMLElement => c instanceof HTMLElement && !c.dataset['part'] && !c.hidden); }
  private _axisPx(): number { const r = this.getBoundingClientRect(); return this.orientation === 'vertical' ? r.height : r.width; }
  private _minAt(i: number): number { const v = this._minPx[i] ?? 0; return Number.isFinite(v) && v >= 0 ? v : 0; }
  private _clearPeekTimer(): void { if (this._peekTimer !== null) { clearTimeout(this._peekTimer); this._peekTimer = null; } }
  private _reflectSizes(): void { this._syncing = true; this.setAttribute('sizes', this._sizes.map(String).join(' ')); this._syncing = false; }
  private _reflectCollapsed(): void { if (!this._collapsed.size && !this.hasAttribute('collapsed')) return; this._syncing = true; this.setAttribute('collapsed', [...this._collapsed].sort((a, b) => a - b).join(' ')); this._syncing = false; }
  private _emitChange(): void { this._drivable?.bumpEpoch(); this.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, composed: true, detail: { sizes: [...this._sizes], collapsed: this.collapsed, mode: this._mode } })); }
  private _ensureTracks(count = this._panes().length): void {
    if (count <= 0) return;
    while (this._sizes.length < count) this._sizes.push(1);
    if (this._sizes.length > count) this._sizes.length = count;
    if (this._defaults.length !== count) this._defaults = [...this._sizes];
  }
  private _adjOpen(sepIdx: number, n: number): [number, number] | null {
    let a = sepIdx, b = sepIdx + 1;
    while (a >= 0 && this._collapsed.has(a)) a--;
    while (b < n && this._collapsed.has(b)) b++;
    return a >= 0 && b < n ? [a, b] : null;
  }

  private _solvePx(n: number, axisPx: number): number[] {
    this._ensureTracks(n);
    const out = new Array<number>(n).fill(0);
    const open = Array.from({ length: n }, (_, i) => i).filter((i) => !this._collapsed.has(i));
    const avail = Math.max(0, (Number.isFinite(axisPx) ? axisPx : 0) - Math.max(0, n - 1) * SEP_PX);
    if (!open.length || avail <= 0) return out;
    const mins = open.map((i) => this._minAt(i)), minSum = mins.reduce((a, b) => a + b, 0);
    if (minSum >= avail && minSum > 0) { open.forEach((idx, j) => { out[idx] = mins[j]! * (avail / minSum); }); return out; }
    let fixed = 0;
    const raw = new Array<number>(open.length).fill(0), fi: number[] = [];
    open.forEach((idx, j) => {
      const t = this._sizes[idx]!;
      if (isFlex(t)) fi.push(j);
      else { const p = parseTrack(t), v = !p ? 0 : p.unit === '%' ? (p.value / 100) * avail : p.value; raw[j] = Math.max(mins[j]!, v > 0 ? v : 0); fixed += raw[j]!; }
    });
    if (fixed > avail && fixed > 0) { raw.forEach((v, j) => { raw[j] = v * (avail / fixed); }); fixed = avail; }
    const rem = Math.max(0, avail - fixed);
    if (fi.length) { const ws = fi.map((j) => flexW(this._sizes[open[j]!]!)), wt = ws.reduce((a, b) => a + b, 0); fi.forEach((j, k) => { raw[j] = wt > 0 ? rem * (ws[k]! / wt) : rem / fi.length; }); }
    else raw[open.length - 1] = raw[open.length - 1]! + rem;
    const locked = new Set<number>();
    for (let it = 0; it < open.length; it++) {
      let def = 0, slack = 0;
      for (let j = 0; j < open.length; j++) if (!locked.has(j)) { if (raw[j]! < mins[j]! - 1e-6) { def += mins[j]! - raw[j]!; raw[j] = mins[j]!; locked.add(j); } else slack += raw[j]! - mins[j]!; }
      if (def <= 1e-6) break;
      for (let j = 0; j < open.length; j++) if (!locked.has(j)) raw[j] = mins[j]! + (slack > 0 ? (raw[j]! - mins[j]!) * Math.max(0, 1 - def / slack) : 0);
    }
    open.forEach((idx, j) => { out[idx] = Math.max(0, Number.isFinite(raw[j]) ? raw[j]! : 0); });
    return out;
  }

  private _resizePair(a: number, b: number, desiredA: number, px: readonly number[]): void {
    const pair = px[a]! + px[b]!;
    if (!(pair > 0) || !Number.isFinite(desiredA)) return;
    const lo = Math.min(this._minAt(a), pair), hi = Math.max(lo, pair - this._minAt(b));
    const na = Math.min(hi, Math.max(lo, desiredA)), nb = Math.max(0, pair - na), ta = this._sizes[a]!, tb = this._sizes[b]!;
    if (isFlex(ta) && isFlex(tb)) {
      const ws = flexW(ta) + flexW(tb) || 2, wa = fmt(ws * (na / pair)), wb = fmt(Math.max(0, ws - wa));
      this._sizes[a] = typeof ta === 'number' ? wa : `${wa}fr`; this._sizes[b] = typeof tb === 'number' ? wb : `${wb}fr`;
    } else if (!isFlex(ta) && isFlex(tb)) this._sizes[a] = `${fmt(na)}px`;
    else if (isFlex(ta) && !isFlex(tb)) this._sizes[b] = `${fmt(nb)}px`;
    else { this._sizes[a] = `${fmt(na)}px`; this._sizes[b] = `${fmt(nb)}px`; }
  }

  private _wirePeek(btn: HTMLButtonElement, idxOf: () => number, signal: AbortSignal): void {
    btn.addEventListener('pointerenter', (ev: PointerEvent) => {
      if (this._dragging || ev.buttons !== 0 || !(this.ownerDocument.getSelection?.()?.isCollapsed ?? true)) return;
      this._clearPeekTimer(); this._peekTimer = setTimeout(() => { this._peekTimer = null; this.openPeek(idxOf()); }, PEEK_DWELL_MS);
    }, { signal });
    btn.addEventListener('pointerleave', () => this._clearPeekTimer(), { signal });
    attachPress(btn, { signal, onPress: () => { const i = idxOf(); if (!this.openPeek(i)) this.setCollapsed(i, false); } });
  }

  private _ensureSeps(want: number): void {
    const ori = this.orientation;
    if (this._seps.length === want && this._sepAxis === ori && this._sepAc && !this._sepAc.signal.aborted) return;
    this._sepAxis = ori; this._sepAc?.abort();
    for (const s of this._seps) s.remove();
    this._seps = [];
    if (want <= 0 || !this._ac) return;
    const sac = (this._sepAc = new AbortController());
    for (let i = 0; i < want; i++) {
      const sep = document.createElement('div');
      sep.dataset['part'] = 'separator'; sep.dataset['index'] = String(i); sep.setAttribute('role', 'separator'); sep.tabIndex = 0;
      this._wireSep(sep, i, ori === 'vertical', sac.signal); this.appendChild(sep); this._seps.push(sep);
    }
  }

  private _wireSep(sep: HTMLDivElement, idx: number, vert: boolean, signal: AbortSignal): void {
    let baseS: TrackSize[] = [], baseC: number[] = [], basePx: number[] = [], pair: [number, number] | null = null;
    const setDrag = (on: boolean): void => { this._dragging = on; this.toggleAttribute('data-dragging', on); sep.toggleAttribute('data-active', on); };
    attachDrag(sep, {
      signal, role: 'splitter', axis: vert ? 'y' : 'x', canStart: () => this._mode === 'split' && this._zoom === null,
      onFrame: (f) => {
        const n = this._panes().length;
        if (f.phase === 'start') { setDrag(true); this.closePeek(); baseS = [...this._sizes]; baseC = [...this._collapsed]; basePx = this._solvePx(n, this._axisPx()); pair = this._adjOpen(idx, n); }
        else if (f.phase === 'cancel') { setDrag(false); this._sizes = [...baseS]; this._collapsed = new Set(baseC); this._reflectSizes(); this._reflectCollapsed(); this._layout(); }
        else {
          const d = vert ? f.dy : f.inlineDx;
          if (pair && Number.isFinite(d)) {
            const [a, b] = pair, des = basePx[a]! + d, tot = basePx[a]! + basePx[b]!;
            this._sizes = [...baseS]; this._collapsed = new Set(baseC);
            if (this._collapsible.has(a) && des < this._minAt(a) - COLLAPSE_DRAG_PX && n - this._collapsed.size > 1) { this._saved[a] = baseS[a]; this._collapsed.add(a); }
            else if (this._collapsible.has(b) && tot - des < this._minAt(b) - COLLAPSE_DRAG_PX && n - this._collapsed.size > 1) { this._saved[b] = baseS[b]; this._collapsed.add(b); }
            else this._resizePair(a, b, des, basePx);
            this._reflectSizes(); this._reflectCollapsed(); this._layout();
          }
          if (f.phase === 'end') { setDrag(false); this._emitChange(); }
        }
      },
    });
    const collapseAdj = (): boolean => (this._collapsible.has(idx) && this.setCollapsed(idx, true)) || (this._collapsible.has(idx + 1) && this.setCollapsed(idx + 1, true));
    sep.addEventListener('dblclick', (ev: MouseEvent) => {
      ev.preventDefault();
      if (this.setCollapsed(idx, false) || this.setCollapsed(idx + 1, false)) return;
      const atDef = this._defaults.length === this._sizes.length && this._sizes.every((v, i) => { const d = this._defaults[i]; return v === d || (typeof v === 'number' && typeof d === 'number' && Math.abs(v - d) < 1e-4); });
      if (!atDef || !collapseAdj()) this.resetSizes();
    }, { signal });
    sep.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (this._mode !== 'split' || this._zoom !== null || ev.ctrlKey || ev.metaKey || ev.altKey) return;
      const step = ev.shiftKey ? KEY_FAST_STEP_PX : KEY_STEP_PX;
      const sgn = !vert && isRtl(this) ? -1 : 1;
      if ((!vert && ev.key === 'ArrowRight') || (vert && ev.key === 'ArrowDown')) { ev.preventDefault(); this.moveSeparator(idx, step * sgn); }
      else if ((!vert && ev.key === 'ArrowLeft') || (vert && ev.key === 'ArrowUp')) { ev.preventDefault(); this.moveSeparator(idx, -step * sgn); }
      else if (ev.key === 'Home' || ev.key === 'End') {
        ev.preventDefault();
        const n = this._panes().length, p = this._adjOpen(idx, n);
        if (!p) return;
        const px = this._solvePx(n, this._axisPx()), tot = px[p[0]]! + px[p[1]]!;
        this._resizePair(p[0], p[1], ev.key === 'Home' ? this._minAt(p[0]) : tot - this._minAt(p[1]), px);
        this._reflectSizes(); this._layout(); this._emitChange();
      } else if (ev.key === 'Enter') {
        ev.preventDefault();
        if (!this.setCollapsed(idx, false) && !this.setCollapsed(idx + 1, false) && !collapseAdj()) this.resetSizes();
      }
    }, { signal });
  }

  private _cancelLayout(): void { if (this._raf !== null && typeof cancelAnimationFrame === 'function') cancelAnimationFrame(this._raf); this._raf = null; this._rafAnim = true; }
  private _schedLayout(allowAnim = true): void { if (!allowAnim) this._rafAnim = false; if (this._raf !== null) return; const run = (): void => { const a = this._rafAnim; this._raf = null; this._rafAnim = true; if (this.isConnected) this._layout(a); }; if (typeof requestAnimationFrame === 'function') this._raf = requestAnimationFrame(run); else run(); }
  private _layout(allowAnim = true): void {
    this._cancelLayout(); if (this.isConnected && isInInactivePane(this)) return; const panes = this._panes(), n = panes.length, vert = this.orientation === 'vertical';
    this._ensureTracks(n);
    const rect = this.getBoundingClientRect(), w = rect.width, axis = vert ? rect.height : w;
    let bp: SplitBreakpoint | null = null;
    if (w > 0) for (const b of this._bps) if (w < b.belowPx && (!bp || b.belowPx < bp.belowPx)) bp = b;
    const prevMode = this._mode, prevSingle = this._prevSingle, prevZoom = this._prevZoom;
    this._mode = bp ? bp.mode : 'split';
    const canAnim = allowAnim && this._laidOut && !this._dragging && prevMode === this._mode && prevZoom === this._zoom, sig = this._ac?.signal;
    const prim = bp?.primary ? panes.findIndex((p, i) => p.id === bp.primary || p.dataset['paneId'] === bp.primary || String(i) === bp.primary) : -1;
    const single = this._zoom !== null && this._zoom < n ? this._zoom : this._mode === 'split' ? null
      : prim >= 0 ? prim : this._mode === 'drawer-lead' ? Math.min(n - 1, Math.max(1, this._activePane || 1)) : Math.min(Math.max(0, this._activePane), Math.max(0, n - 1));
    const prevSz = canAnim ? panes.map((p, i) => (this._vis.get(p) === true && (single !== null || n <= 1 ? i !== (single ?? 0) : this._collapsed.has(i) && this._peek !== i) ? (vert ? p.offsetHeight : p.offsetWidth) : 0)) : [];
    if (this.dataset['mode'] !== this._mode) this.dataset['mode'] = this._mode; this.toggleAttribute('data-zoomed', this._zoom !== null);
    this._ensureSeps(Math.max(0, n - 1));
    if (single !== null || n <= 1) {
      if (this.style.gridTemplateColumns !== 'minmax(0, 1fr)') this.style.gridTemplateColumns = 'minmax(0, 1fr)'; if (this.style.gridTemplateRows !== 'minmax(0, 1fr)') this.style.gridTemplateRows = 'minmax(0, 1fr)';
      const nav = canAnim && this._mode === 'nav-stack' && this._zoom === null && prevSingle !== null && single !== null && single !== prevSingle;
      panes.forEach((p, i) => {
        const vis = i === (single ?? 0), pv = this._vis.get(p); this._vis.set(p, vis);
        if (p.dataset['slideState'] !== 'exiting' || (vis && pv === false)) p.style.gridColumn = p.style.gridRow = '1';
        p.toggleAttribute('data-offscreen', !vis); p.toggleAttribute('data-collapsed', false); this._syncPeek(p, false, false, w);
        if (nav && ((vis && single > prevSingle) || (!vis && i === prevSingle && single < prevSingle))) runPaneSlide(p, vis, fmtSlide, { side: 'end', sizePx: prevSz[i]!, ...(sig ? { signal: sig } : {}) });
        else if (!canAnim || (pv !== undefined && pv !== vis)) cancelPaneSlide(p, true);
        if (!vis || (!isSelfInactivePane(p) && p.dataset['slideState'] !== 'exiting')) p.inert = !vis;
      });
      for (const s of this._seps) s.hidden = true;
    } else {
      const px = this._solvePx(n, axis), tracks: string[] = [];
      for (let i = 0; i < n; i++) {
        if (i > 0) tracks.push(`${SEP_PX}px`);
        const t = this._sizes[i]!;
        tracks.push(this._collapsed.has(i) ? '0px' : axis > 0 ? `minmax(0, ${fmt(px[i]!)}px)` : typeof t === 'number' ? `minmax(${this._minAt(i)}px, ${t}fr)` : t);
      }
      const cols = vert ? 'minmax(0, 1fr)' : tracks.join(' '), rows = vert ? tracks.join(' ') : 'minmax(0, 1fr)'; if (this.style.gridTemplateColumns !== cols) this.style.gridTemplateColumns = cols; if (this.style.gridTemplateRows !== rows) this.style.gridTemplateRows = rows;
      panes.forEach((p, i) => {
        const ln = String(i * 2 + 1), col = this._collapsed.has(i), peek = col && this._peek === i, vis = !col || peek, pv = this._vis.get(p), side: PaneSlideSide = vert ? (i === 0 ? 'top' : 'bottom') : (i === 0 ? 'start' : 'end');
        this._vis.set(p, vis);
        if (p.dataset['slideState'] !== 'exiting') { p.style.gridColumn = peek ? '' : vert ? '1' : ln; p.style.gridRow = peek ? '' : vert ? ln : '1'; }
        p.toggleAttribute('data-offscreen', false); p.toggleAttribute('data-collapsed', !vis); this._syncPeek(p, peek, i === n - 1, w);
        if (pv !== undefined && pv !== vis) { if (canAnim) runPaneSlide(p, vis, fmtSlide, { side, sizePx: prevSz[i]!, ...(sig ? { signal: sig } : {}) }); else cancelPaneSlide(p, true); if (vis) { p.style.gridColumn = peek ? '' : vert ? '1' : ln; p.style.gridRow = peek ? '' : vert ? ln : '1'; } }
        else if (!canAnim) cancelPaneSlide(p, true);
        if (!vis || (!isSelfInactivePane(p) && p.dataset['slideState'] !== 'exiting')) p.inert = !vis; if (!p.id) p.id = `${this._uid}-p${i}`;
      });
      this._seps.forEach((sep, i) => {
        const ln = String(i * 2 + 2), p = this._adjOpen(i, n), a = p ? p[0] : i, b = p ? p[1] : i + 1;
        const pa = panes[a], pb = panes[b], tot = (px[a] ?? 0) + (px[b] ?? 0);
        const lo = tot > 0 ? Math.round((this._minAt(a) / tot) * 100) : 0;
        const hi = tot > 0 ? Math.max(lo, Math.round(((tot - this._minAt(b)) / tot) * 100)) : 100;
        const now = tot > 0 ? Math.min(hi, Math.max(lo, Math.round(((px[a] ?? 0) / tot) * 100))) : 50;
        sep.hidden = false; sep.style.gridColumn = vert ? '1' : ln; sep.style.gridRow = vert ? ln : '1';
        sep.setAttribute('aria-orientation', vert ? 'horizontal' : 'vertical');
        if (pa?.id) sep.setAttribute('aria-controls', pa.id);
        sep.setAttribute('aria-valuemin', String(lo)); sep.setAttribute('aria-valuemax', String(hi)); sep.setAttribute('aria-valuenow', String(now));
        sep.setAttribute('aria-label', `Resize ${pa?.getAttribute('label') || `pane ${a + 1}`} and ${pb?.getAttribute('label') || `pane ${b + 1}`}`);
      });
    }
    if (this._zoomChip) this._zoomChip.hidden = this._zoom === null;
    const canPeek = this._mode === 'split' && this._zoom === null && !vert && n >= 2;
    if (this._peekLead) { this._peekLead.hidden = !(canPeek && this._collapsed.has(0) && this._peek !== 0); this._peekLead.setAttribute('aria-label', 'Peek leading pane'); }
    if (this._peekTrail) { this._peekTrail.hidden = !(canPeek && this._collapsed.has(n - 1) && this._peek !== n - 1); this._peekTrail.setAttribute('aria-label', 'Peek trailing pane'); }
    this._laidOut = this.isConnected; this._prevSingle = single; this._prevZoom = this._zoom;
    if (prevMode !== this._mode) { this._drivable?.bumpEpoch(); this.dispatchEvent(new CustomEvent('imp-mode-change', { bubbles: true, composed: true, detail: { mode: this._mode, previous: prevMode } })); }
  }

  private _syncPeek(pane: HTMLElement, on: boolean, trail: boolean, hostW: number): void {
    const had = pane.hasAttribute('data-peeking');
    pane.toggleAttribute('data-peeking', on);
    if (!on) { delete pane.dataset['peekSide']; pane.style.removeProperty('--_peek-w'); return; }
    pane.dataset['peekSide'] = trail ? 'end' : 'start';
    pane.style.setProperty('--_peek-w', `${Math.min(Math.max(this._minAt(trail ? this._panes().length - 1 : 0), 260), Math.max(160, Math.floor(hostW * 0.8)))}px`);
    if (!had) {
      this._peekAc?.abort();
      const pac = (this._peekAc = new AbortController());
      pane.addEventListener('pointerleave', (ev) => { if (ev.pointerType !== 'touch' && !isElementInert(pane) && !pane.matches(':focus-within')) this.closePeek(); }, { signal: pac.signal });
      pane.addEventListener('focusout', (ev: FocusEvent) => { const r = ev.relatedTarget; if (isElementInert(pane) || (r instanceof Element && r.closest('[data-imp-preserve-overlays]'))) return; if (!(r instanceof Node && pane.contains(r)) && !pane.matches(':hover')) this.closePeek(); }, { signal: pac.signal });
    }
  }
}

export function defineSplit(): void { if (typeof customElements !== 'undefined' && !customElements.get('imp-split')) customElements.define('imp-split', ImpSplit); }
defineSplit();
