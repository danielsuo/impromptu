// <imp-section> — 0fr->1fr presence() disclosure, exclusive accordion & hierarchical sticky sections.
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type Signal, effect, signal } from '../core/reactive';

export type SectionBodyFactory = () => Node | readonly Node[];
export interface StickySectionsOptions { readonly signal?: AbortSignal; readonly observeResize?: boolean; readonly maxMobileLevels?: number; readonly maxDesktopLevels?: number; readonly onMeasure?: (maxStackPx: number) => void; }
export interface StickySectionsHandle { measure(): void; syncStuck(): void; setActive(active: boolean): void; setObserveResize(observe: boolean): void; anchorCollapse(head: HTMLElement): boolean; getActiveStackHeight(forEl?: Element | null): number; destroy(): void; }
let sectionSeq = 0;
const findScroller = (el: Element): HTMLElement | null => { const win = el.ownerDocument?.defaultView; for (let p = el.parentElement; p && p !== el.ownerDocument?.documentElement; p = p.parentElement) if (/auto|scroll|overlay/.test(win?.getComputedStyle?.(p)?.overflowY ?? '')) return p; return null; };
const isStickyOpen = (sec: HTMLElement, head: HTMLElement): boolean => {
  if (sec.hidden || head.hidden) return false;
  if (sec.tagName === 'DETAILS') return Boolean((sec as HTMLDetailsElement).open);
  if (sec.tagName === 'IMP-SECTION') return sec.hasAttribute('open');
  if (head.getAttribute('aria-expanded') === 'false') return false;
  const trig = head.querySelector?.(':scope > [data-part="heading"] > [data-part="trigger"], :scope > [aria-expanded]'); return trig ? trig.getAttribute('aria-expanded') !== 'false' : true;
};
const ownStickyHead = (sec: HTMLElement): HTMLElement | null => { const want = sec.tagName === 'IMP-SECTION'; for (const c of Array.from(sec.children)) { const el = c as HTMLElement; if (want ? el.dataset?.['part'] === 'header' : el.hasAttribute?.('data-imp-sticky-head')) return el; } return null; };
const readPx = (cs: CSSStyleDeclaration | null | undefined, n: string): number => { const v = Number.parseFloat(cs?.getPropertyValue(n) ?? ''); return Number.isFinite(v) && v > 0 ? v : 0; };
let stickyUsesContentBox: boolean | null = null;
const detectStickyContentBox = (doc: Document | null | undefined): boolean => {
  if (stickyUsesContentBox !== null) return stickyUsesContentBox;
  if (!doc?.body || typeof doc.createElement !== 'function') return false;
  const d = doc.createElement('div'), s = doc.createElement('div'), h = doc.createElement('div');
  if (typeof d.getBoundingClientRect !== 'function' || !d.style) return false;
  d.style.cssText = 'position:fixed;inset-block-start:-999px;block-size:20px;inline-size:20px;padding-block-start:10px;overflow-y:auto;visibility:hidden;pointer-events:none;';
  s.style.blockSize = '100px'; h.style.cssText = 'position:sticky;inset-block-start:0;block-size:10px;'; s.appendChild(h); d.appendChild(s); doc.body.appendChild(d); d.scrollTop = 20;
  stickyUsesContentBox = h.getBoundingClientRect().top - d.getBoundingClientRect().top >= 8; d.remove(); return stickyUsesContentBox;
};
const stickyLabel = (el: HTMLElement): string => (el.dataset['impStickyLabel'] || el.querySelector?.('[data-part="title"], h1, h2, h3, h4')?.textContent || el.textContent || '').replace(/^[▸▾]\s*/, '').trim().slice(0, 28);
export function anchorCollapsedStickyHeader(head: HTMLElement, scroller?: HTMLElement | null, knownTopPx?: number): boolean {
  const sc = scroller ?? findScroller(head), sec = (head.closest?.('[data-imp-sticky-section], imp-section[sticky]') as HTMLElement | null) ?? head.parentElement;
  if (!sc || !sec || typeof sc.getBoundingClientRect !== 'function' || typeof sec.getBoundingClientRect !== 'function') return false;
  const win = head.ownerDocument?.defaultView, cs = win?.getComputedStyle?.(head), scCs = win?.getComputedStyle?.(sc), padAdj = detectStickyContentBox(sc.ownerDocument) ? readPx(scCs, 'padding-block-start') : 0;
  const inset = typeof knownTopPx === 'number' && Number.isFinite(knownTopPx) ? knownTopPx : ((Number.parseFloat(cs?.insetBlockStart || cs?.top || '0') || 0) + padAdj);
  const sr = sc.getBoundingClientRect(), cr = sec.getBoundingClientRect(), target = sr.top + (typeof sc.clientTop === 'number' ? sc.clientTop : 0) + inset;
  if (cr.top >= target - 1) return false; sc.scrollTop = Math.max(0, sc.scrollTop + (cr.top - target)); return true;
}

export function attachStickySections(scroller: HTMLElement, opts: StickySectionsOptions = {}): StickySectionsHandle {
  const win = scroller.ownerDocument?.defaultView ?? null, ac = new AbortController(), sig = ac.signal, roObs = new Set<Element>();
  opts.signal?.addEventListener('abort', () => ac.abort(), { once: true, signal: sig });
  let active = true, wantRo = opts.observeResize !== false, ro: ResizeObserver | null = null, rafId = 0, roRaf = 0, lastBase = -1, lastPad = -1;
  let tracked: Array<{ head: HTMLElement; sec: HTMLElement; topPx: number; h: number; covers: HTMLElement[] }> = [];
  const stopRaf = (): void => { if (rafId && win?.cancelAnimationFrame) { win.cancelAnimationFrame(rafId); rafId = 0; } if (roRaf && win?.cancelAnimationFrame) { win.cancelAnimationFrame(roRaf); roRaf = 0; } };
  const stopRo = (): void => { ro?.disconnect(); ro = null; roObs.clear(); };
  const schedMeasure = (): void => { if (!roRaf) { if (win?.requestAnimationFrame) roRaf = win.requestAnimationFrame(() => { roRaf = 0; measure(); }); else measure(); } };
  const syncStuck = (): void => {
    rafId = 0; if (!active || sig.aborted || !tracked.length || scroller.clientHeight <= 0 || scroller.clientWidth <= 0 || typeof scroller.getBoundingClientRect !== 'function') return;
    const scCs = typeof win?.getComputedStyle === 'function' ? win.getComputedStyle(scroller) : null, curBase = readPx(scCs, '--imp-sticky-base') || readPx(scCs, '--_sticky-base'), curPad = detectStickyContentBox(scroller.ownerDocument) ? readPx(scCs, 'padding-block-start') : 0;
    if (curBase !== lastBase || curPad !== lastPad) { measure(); return; }
    const scTop = scroller.getBoundingClientRect().top + (typeof scroller.clientTop === 'number' ? scroller.clientTop : 0), scScroll = scroller.scrollTop ?? 0;
    const reads = tracked.map((t) => ({ t, hr: t.head.getBoundingClientRect(), sr: t.sec.getBoundingClientRect() }));
    let drift = false; const covered = new Set<HTMLElement>(), stuckSet = new Set<HTMLElement>();
    for (const { t, hr, sr } of reads) { if (hr.height > 0 && Math.abs(hr.height - t.h) >= 0.75) drift = true; if (scScroll > 0.5 && hr.height > 0 && sr.top < scTop + t.topPx - 0.5 && hr.top <= scTop + t.topPx + 2 && sr.bottom > scTop + t.topPx + 2) { stuckSet.add(t.head); for (const c of t.covers) covered.add(c); } }
    for (const { t } of reads) { const fld = covered.has(t.head) ? 'true' : 'false', v = !covered.has(t.head) && stuckSet.has(t.head) ? 'true' : 'false'; if (t.head.dataset['impStickyFolded'] !== fld) t.head.dataset['impStickyFolded'] = fld; if (t.head.dataset['impStickyStuck'] !== v) t.head.dataset['impStickyStuck'] = v; }
    if (drift) schedMeasure();
  };
  const onScroll = (): void => { if (active && !sig.aborted && tracked.length) { if (win?.requestAnimationFrame) { if (!rafId) rafId = win.requestAnimationFrame(syncStuck); } else syncStuck(); } };
  const syncRoTargets = (): void => { if (!ro) return; const want = new Set<Element>([scroller]); for (const t of tracked) want.add(t.head); for (const el of roObs) if (!want.has(el)) { ro.unobserve(el); roObs.delete(el); } for (const el of want) if (!roObs.has(el)) { ro.observe(el); roObs.add(el); } };
  const measure = (): void => {
    if (!active || sig.aborted || typeof scroller.querySelectorAll !== 'function') return;
    const secs = Array.from(scroller.querySelectorAll<HTMLElement>('[data-imp-sticky-section], imp-section[sticky]')), scCs = typeof win?.getComputedStyle === 'function' ? win.getComputedStyle(scroller) : null;
    const basePx = readPx(scCs, '--imp-sticky-base') || readPx(scCs, '--_sticky-base'), maxLvl = Math.max(1, (scroller.clientWidth || win?.innerWidth || 1024) <= 768 ? (opts.maxMobileLevels ?? 2) : (opts.maxDesktopLevels ?? 3));
    const canRect = scroller.clientHeight > 0 && scroller.clientWidth > 0 && typeof scroller.getBoundingClientRect === 'function';
    const rawPadTop = canRect ? readPx(scCs, 'padding-block-start') : 0, padAdj = rawPadTop > 0 && detectStickyContentBox(scroller.ownerDocument) ? rawPadTop : 0; lastBase = basePx; lastPad = padAdj;
    const items: Array<{ sec: HTMLElement; head: HTMLElement; open: boolean; parent: HTMLElement | null; h: number }> = [], bySec = new Map<HTMLElement, (typeof items)[number]>();
    for (const sec of secs) { const head = ownStickyHead(sec); if (!head) continue; const open = isStickyOpen(sec, head); let parent: HTMLElement | null = null; for (let p = sec.parentElement; p && p !== scroller; p = p.parentElement) if (bySec.has(p)) { parent = p; break; } const rec = { sec, head, open, parent, h: open && canRect ? Math.round(head.getBoundingClientRect().height * 10) / 10 : 0 }; items.push(rec); bySec.set(sec, rec); }
    const next: typeof tracked = []; let maxStack = 0;
    for (const it of items) {
      const chain: typeof items = []; for (let cur: (typeof items)[number] | undefined = it; cur; cur = cur.parent ? bySec.get(cur.parent) : undefined) if (cur.open) chain.unshift(cur);
      const keep = chain.length > maxLvl ? [...chain.slice(0, maxLvl - 1), it] : chain, foldedAnc = chain.length > maxLvl ? chain.slice(maxLvl - 1, -1) : [], lvl = it.open ? keep.length : 0;
      let off = 0; for (let i = 0; i < keep.length - 1; i += 1) off += keep[i]!.h;
      if (it.open && off + it.h > maxStack) maxStack = off + it.h;
      const col = it.open ? 'false' : 'true', trail = foldedAnc.map((a) => stickyLabel(a.head)).filter(Boolean).join(' \u203a ');
      if (it.head.dataset['impStickyCollapsed'] !== col) it.head.dataset['impStickyCollapsed'] = col;
      if (it.head.dataset['impStickyFolded'] !== 'false') it.head.dataset['impStickyFolded'] = 'false';
      if (trail) { if (it.head.dataset['impStickyTrail'] !== trail) it.head.dataset['impStickyTrail'] = trail; } else if ('impStickyTrail' in it.head.dataset) delete it.head.dataset['impStickyTrail'];
      if (it.open) {
        if (it.head.dataset['impStickyLevel'] !== String(lvl)) it.head.dataset['impStickyLevel'] = String(lvl);
        const cssOff = Math.round((off - padAdj) * 10) / 10, topV = cssOff !== 0 ? `calc(var(--_sticky-base, var(--imp-sticky-base, 0px)) + ${cssOff}px)` : 'var(--_sticky-base, var(--imp-sticky-base, 0px))';
        const zV = lvl <= 1 ? 'calc(var(--imp-z-sticky) + 2)' : lvl === 2 ? 'calc(var(--imp-z-sticky) + 1)' : 'var(--imp-z-sticky)';
        if (it.head.style.getPropertyValue('--_sticky-top') !== topV) it.head.style.setProperty('--_sticky-top', topV);
        if (it.head.style.getPropertyValue('--_sticky-z') !== zV) it.head.style.setProperty('--_sticky-z', zV);
        next.push({ head: it.head, sec: it.sec, topPx: basePx + off, h: it.h, covers: foldedAnc.map((a) => a.head) });
      } else if (it.head.dataset['impStickyStuck'] !== 'false') it.head.dataset['impStickyStuck'] = 'false';
    }
    tracked = next; syncRoTargets(); const sh = `${Math.round(maxStack)}px`;
    if (scroller.style.getPropertyValue('--_sticky-stack-h') !== sh) scroller.style.setProperty('--_sticky-stack-h', sh);
    opts.onMeasure?.(maxStack); if (canRect) syncStuck();
  };
  const ensureRo = (): void => { if (!active || !wantRo || sig.aborted || typeof ResizeObserver !== 'function') { stopRo(); return; } if (!ro) { ro = new ResizeObserver(schedMeasure); syncRoTargets(); } };
  scroller.addEventListener('scroll', onScroll, { passive: true, signal: sig }); scroller.addEventListener('imp-open-change', () => measure(), { signal: sig }); ensureRo();
  sig.addEventListener('abort', () => { stopRaf(); stopRo(); tracked = []; }, { once: true });
  return { measure, syncStuck, setActive(v) { active = v; if (!v) { stopRaf(); stopRo(); } else { ensureRo(); measure(); } }, setObserveResize(v) { wantRo = v; ensureRo(); }, anchorCollapse(h) { const m = anchorCollapsedStickyHeader(h, scroller, tracked.find((t) => t.head === h)?.topPx); measure(); return m; }, getActiveStackHeight(forEl) { if (!active || !tracked.length || typeof scroller.getBoundingClientRect !== 'function') return 0; const scTop = scroller.getBoundingClientRect().top + (typeof scroller.clientTop === 'number' ? scroller.clientTop : 0); let lo = scTop; for (const t of tracked) { if (forEl && (t.head.contains(forEl) || !t.sec.contains(forEl))) continue; if (t.head.dataset['impStickyFolded'] === 'true') continue; const r = t.head.getBoundingClientRect(); if (r.height > 0 && r.top <= lo + 2) lo = Math.max(lo, r.bottom); } return Math.max(0, lo - scTop); }, destroy() { ac.abort(); } };
}

export class ImpSection extends HTMLElement {
  static readonly observedAttributes = ['title', 'open', 'group', 'lazy', 'disabled', 'sticky'];
  private readonly _uid = `imp-sec-${++sectionSeq}`; private readonly _openSig: Signal<boolean> = signal(false);
  private _ac: AbortController | null = null; private _drivable: DrivableHandle | null = null; private _hdr: HTMLDivElement | null = null; private _btn: HTMLButtonElement | null = null; private _titleEl: HTMLSpanElement | null = null; private _panel: HTMLDivElement | null = null; private _inner: HTMLDivElement | null = null; private _renderBody: SectionBodyFactory | null = null; private _bodyMounted = false; private _ready = false; private _syncing = false;
  override get title(): string { return this.getAttribute('title') ?? ''; } override set title(v: string) { if (v) this.setAttribute('title', v); else this.removeAttribute('title'); }
  get open(): boolean { return this.hasAttribute('open'); } set open(v: boolean) { this._setOpen(v, false); }
  get group(): string { return this.getAttribute('group')?.trim() ?? ''; } set group(v: string) { const t = v.trim(); if (t) this.setAttribute('group', t); else this.removeAttribute('group'); }
  get lazy(): boolean { return this.hasAttribute('lazy') && this.getAttribute('lazy') !== 'false'; } set lazy(v: boolean) { this.toggleAttribute('lazy', v); }
  get disabled(): boolean { return this.hasAttribute('disabled'); } set disabled(v: boolean) { this.toggleAttribute('disabled', v); }
  get sticky(): boolean { return this.hasAttribute('sticky') && this.getAttribute('sticky') !== 'false'; } set sticky(v: boolean) { this.toggleAttribute('sticky', v); }
  get renderBody(): SectionBodyFactory | null { return this._renderBody; } set renderBody(fn: SectionBodyFactory | null) { this._renderBody = fn; if (fn && this.isConnected && (!this.lazy || this.open) && !this._bodyMounted) this._mountLazy(); }
  get bodyMounted(): boolean { return this._bodyMounted; }
  toggle(force?: boolean): boolean { if (!this.disabled) this._setOpen(force ?? !this.open, true); return this.open; }
  connectedCallback(): void {
    for (const k of ['renderBody', 'lazy', 'group', 'title', 'disabled', 'sticky', 'open'] as const) if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    if (!this._panel) {
      const ex = Array.from(this.childNodes), hdr = document.createElement('div'), h = document.createElement('h3'), btn = document.createElement('button'), chev = document.createElement('span'), ttl = document.createElement('span'), panel = document.createElement('div'), inner = document.createElement('div');
      hdr.dataset['part'] = 'header'; h.dataset['part'] = 'heading'; btn.type = 'button'; btn.id = `${this._uid}-btn`; btn.dataset['part'] = 'trigger'; chev.dataset['part'] = 'chevron'; chev.setAttribute('aria-hidden', 'true'); chev.textContent = '▸'; ttl.dataset['part'] = 'title';
      panel.id = `${this._uid}-panel`; panel.dataset['part'] = 'panel'; panel.setAttribute('role', 'region'); panel.setAttribute('aria-labelledby', btn.id); btn.setAttribute('aria-controls', panel.id); inner.dataset['part'] = 'body'; btn.append(chev, ttl); h.appendChild(btn); hdr.appendChild(h); panel.appendChild(inner);
      let direct = false; for (const n of ex) { if (n instanceof HTMLTemplateElement && (!n.dataset['slot'] || n.dataset['slot'] === 'body')) continue; if (n instanceof HTMLElement && n.dataset['slot'] === 'actions') hdr.appendChild(n); else { inner.appendChild(n); if (n.nodeType === 1 || (n.nodeType === 3 && (n.textContent ?? '').trim())) direct = true; } }
      this.append(hdr, panel); for (const n of ex) if (n instanceof HTMLTemplateElement && !n.isConnected) this.appendChild(n);
      this._hdr = hdr; this._btn = btn; this._titleEl = ttl; this._panel = panel; this._inner = inner; if (direct && !this.lazy) this._bodyMounted = true;
    }
    this._ac?.abort(); const ac = (this._ac = new AbortController()), isOpen = this.open; if (isOpen || !this.lazy) this._mountLazy(); this._openSig.value = isOpen;
    presence(this._panel, this._openSig, { keepAlive: true, effect, signal: ac.signal }); attachPress(this._btn!, { signal: ac.signal, disabled: () => this.disabled, onPress: () => { this.toggle(); } });
    this._drivable = attachDrivable(this, { kind: 'section', label: () => this.title || 'Section', state: () => ({ open: this.open, group: this.group, lazy: this.lazy, sticky: this.sticky, bodyMounted: this._bodyMounted, disabled: this.disabled }), commands: [{ id: 'section.toggle', title: 'Toggle section', description: 'Expand or collapse this disclosure section.', door: 'two-way', capabilities: ['ui.navigate'], argsSchema: { type: 'object', properties: { open: { type: 'boolean' } }, additionalProperties: false }, run: (a) => { if (this.disabled) return { value: this.open }; const prev = this.open, next = typeof a['open'] === 'boolean' ? a['open'] : !prev; this._setOpen(next, true); return { value: this.open, undo: () => this._setOpen(prev, true), redo: () => this._setOpen(next, true) }; } }] }, { signal: ac.signal });
    this._ready = true; this._syncChrome(); if (isOpen && this.group) this._closeSiblings(false);
  }
  disconnectedCallback(): void { this._ac?.abort(); this._ac = null; this._drivable = null; this._ready = false; }
  attributeChangedCallback(name: string, prev: string | null, next: string | null): void { if (prev === next || !this._ready || this._syncing) return; if (name === 'open') this._applyOpen(next !== null, false); else if (name === 'group' && this.open && this.group) this._closeSiblings(false); else this._syncChrome(); }
  private _setOpen(next: boolean, emit: boolean): void { if (next === this.open) return; if (!next && emit && this.sticky && this._hdr) anchorCollapsedStickyHeader(this._hdr); this._syncing = true; try { this.toggleAttribute('open', next); } finally { this._syncing = false; } if (this._ready) this._applyOpen(next, emit); }
  private _applyOpen(next: boolean, emit: boolean): void { if (next) { this._mountLazy(); if (this.group) this._closeSiblings(true); } this._openSig.value = next; this._syncChrome(); this._drivable?.bumpEpoch(); if (emit) this.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, composed: true, detail: { open: next } })); }
  private _closeSiblings(emit: boolean): void { const g = this.group, p = this.parentElement; if (!g || !p) return; for (const s of Array.from(p.children)) if (s !== this && s instanceof ImpSection && s.group === g && s.open) s._setOpen(false, emit); }
  private _mountLazy(): void { if (this._bodyMounted || !this._inner) return; let m = false; for (const ch of Array.from(this.children)) if (ch instanceof HTMLTemplateElement && (!ch.dataset['slot'] || ch.dataset['slot'] === 'body')) { this._inner.appendChild(ch.content.cloneNode(true)); m = true; } if (this._renderBody) { const out = this._renderBody(); if (Array.isArray(out)) this._inner.append(...(out as readonly Node[])); else this._inner.appendChild(out as Node); m = true; } if (m || Array.from(this._inner.childNodes).some((n) => n.nodeType === 1 || Boolean(n.textContent?.trim()))) this._bodyMounted = true; }
  private _syncChrome(): void { if (this._btn && this._titleEl) { this._titleEl.textContent = this.title; this._btn.disabled = this.disabled; this._btn.setAttribute('aria-expanded', this.open ? 'true' : 'false'); } if (this._hdr) { if (this.sticky) { this._hdr.dataset['impStickyHead'] = '1'; this._hdr.dataset['impStickyCollapsed'] = this.open ? 'false' : 'true'; } else { delete this._hdr.dataset['impStickyHead']; delete this._hdr.dataset['impStickyCollapsed']; delete this._hdr.dataset['impStickyStuck']; } } }
}
export function defineSection(): void { if (typeof customElements !== 'undefined' && !customElements.get('imp-section')) customElements.define('imp-section', ImpSection); }
defineSection();
