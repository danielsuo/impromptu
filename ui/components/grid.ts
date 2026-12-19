// <imp-grid> — 2D responsive CSS Grid primitive with narrow-viewport span clamping (ui/SPEC.md §7.1, §7.3 #75).
const SPACES = new Set(['0', '0h', '1', '2', '3', '4', '5', '6', '8', '10', '11', '12', '16']);
const SAFE_LEN_RE = /^(?:0|\d+(?:\.\d+)?(?:px|rem|em|ch|%)|var\(--imp-space-(?:0h?|\d+)\))$/;
const SAFE_TPL_RE = /^[a-zA-Z0-9\s.,()%_-]+$/;
const INT_RE = /^[1-9]\d*$/;
const MAX_SPAN = 24;

const parseSpan = (raw: string | undefined): number => (raw && INT_RE.test(raw.trim()) ? Math.min(MAX_SPAN, Math.max(1, Number(raw))) : 1);
const toPx = (raw: string, rootFs: number, elFs: number, inline: number): number => {
  const t = raw.trim(), n = Number.parseFloat(t);
  if (!Number.isFinite(n) || n <= 0) return 180;
  return t.endsWith('rem') ? n * rootFs : t.endsWith('em') ? n * elFs : t.endsWith('ch') ? n * elFs * 0.6 : t.endsWith('%') ? (n / 100) * inline : n;
};

export class ImpGrid extends HTMLElement {
  static readonly observedAttributes = ['columns', 'min-col-width', 'gap'];
  private _ro: ResizeObserver | null = null; private _mo: MutationObserver | null = null; private _activeCols = 1;

  get columns(): number | string | undefined { const r = this.getAttribute('columns')?.trim(); return !r ? undefined : INT_RE.test(r) ? Number(r) : r; }
  set columns(v: number | string | undefined) {
    if (v === undefined || v === '' || (typeof v === 'number' && !Number.isFinite(v))) this.removeAttribute('columns');
    else this.setAttribute('columns', typeof v === 'number' ? String(Math.max(1, Math.trunc(v))) : v.trim());
  }
  get minColWidth(): string { return this.getAttribute('min-col-width') ?? '180px'; }
  set minColWidth(v: string) { const t = v.trim(); if (t) this.setAttribute('min-col-width', t); else this.removeAttribute('min-col-width'); }
  get gap(): string { return this.getAttribute('gap') ?? ''; }
  set gap(v: string) { const t = v.trim(); if (t) this.setAttribute('gap', t); else this.removeAttribute('gap'); }
  get activeColumns(): number { return this._activeCols; }

  connectedCallback(): void {
    for (const k of ['columns', 'minColWidth', 'gap'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    }
    this._sync();
    if (typeof ResizeObserver === 'function') { this._ro = new ResizeObserver(() => this._clamp()); this._ro.observe(this); }
    if (typeof MutationObserver === 'function') {
      this._mo = new MutationObserver((ms) => { if (ms.some((m) => (m.type === 'childList' && m.target === this) || (m.type === 'attributes' && m.target.parentElement === this))) this._clamp(); });
      this._mo.observe(this, { childList: true, subtree: true, attributes: true, attributeFilter: ['data-col-span', 'data-row-span'] });
    }
  }
  disconnectedCallback(): void { this._ro?.disconnect(); this._ro = null; this._mo?.disconnect(); this._mo = null; }
  attributeChangedCallback(_n: string, prev: string | null, next: string | null): void { if (prev !== next && this.isConnected) this._sync(); }

  private _sync(): void {
    const raw = this.getAttribute('gap')?.trim() ?? '';
    const gap = SPACES.has(raw) ? `var(--imp-space-${raw})` : SAFE_LEN_RE.test(raw) ? raw : '';
    if (gap) this.style.setProperty('--_gap', gap); else this.style.removeProperty('--_gap');
    const mc = this.minColWidth.trim();
    if (SAFE_LEN_RE.test(mc)) this.style.setProperty('--_min-col', mc); else this.style.removeProperty('--_min-col');
    const cols = this.columns;
    if (typeof cols === 'number') this.style.setProperty('--_cols', `repeat(${Math.min(MAX_SPAN, cols)}, minmax(0, 1fr))`);
    else if (typeof cols === 'string' && SAFE_TPL_RE.test(cols)) this.style.setProperty('--_cols', cols);
    else this.style.removeProperty('--_cols');
    this._clamp();
  }

  private _clamp(): void {
    const win = this.ownerDocument?.defaultView, cs = win?.getComputedStyle?.(this), cols = this.columns;
    let count = 1;
    if (typeof cols === 'number') count = Math.min(MAX_SPAN, Math.max(1, cols));
    else if (typeof cols === 'string') {
      const r = cs?.gridTemplateColumns?.trim() ?? '';
      count = Math.max(1, (r && r !== 'none' ? r : cols).split(/\s+/).filter(Boolean).length);
    } else {
      const pad = cs ? (Number.parseFloat(cs.paddingInlineStart) || 0) + (Number.parseFloat(cs.paddingInlineEnd) || 0) : 0;
      const inline = Math.max(0, this.clientWidth - pad), gapPx = cs ? Number.parseFloat(cs.columnGap) || 0 : 0, mc = this.minColWidth.trim();
      const rawMc = mc.startsWith('var(') && cs ? cs.getPropertyValue(mc.slice(4, -1).trim()) || mc : mc;
      const minPx = toPx(rawMc, win ? Number.parseFloat(win.getComputedStyle(this.ownerDocument.documentElement).fontSize) || 16 : 16, cs ? Number.parseFloat(cs.fontSize) || 16 : 16, inline);
      count = inline > 0 && minPx > 0 ? Math.max(1, Math.floor((inline + gapPx) / (minPx + gapPx))) : 1;
    }
    this._activeCols = count; this.dataset['activeColumns'] = String(count);
    for (let i = 0; i < this.children.length; i++) {
      const ch = this.children[i];
      if (!(ch instanceof HTMLElement)) continue;
      const c = Math.min(count, parseSpan(ch.dataset['colSpan'])), r = parseSpan(ch.dataset['rowSpan']);
      const wc = c > 1 ? `span ${c}` : '', wr = r > 1 ? `span ${r}` : '';
      if (ch.style.gridColumn !== wc) ch.style.gridColumn = wc;
      if (ch.style.gridRow !== wr) ch.style.gridRow = wr;
    }
  }
}

export function defineGrid(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-grid')) customElements.define('imp-grid', ImpGrid);
}
defineGrid();
