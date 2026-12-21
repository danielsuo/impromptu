// <imp-toolbar> — single-row RTL-aware roving toolbar with auto overflow popover (ui/SPEC.md §7.2.5, §7.3 #78).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { attachFloating } from '../core/floating';
import { attachRovingFocus, pushFocusScope } from '../core/focus';
import { movePaneElement } from '../core/layout';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';
import { type Signal, effect, signal } from '../core/reactive';

export type ToolbarDistribute = 'start' | 'even';
const SPACES = new Set(['0', '0h', '1', '2', '3', '4', '5', '6', '8', '10', '11', '12', '16']);
const SAFE_LEN_RE = /^(?:0|\d+(?:\.\d+)?(?:px|rem|em|ch|%)|var\(--imp-space-(?:0h?|\d+)\))$/;
const CTRL = ':is(button,[href],[role="button"],[data-toolbar-item]):not([disabled]):not([aria-disabled="true"])';
const BAR_SEL = `:scope > :not([data-part="overflow-popover"])${CTRL}, :scope > :not([data-part="overflow-popover"]) ${CTRL}`;
const POP_SEL = ':is(button,[href],[role="button"],[role="menuitem"],[data-toolbar-item]):not([disabled]):not([aria-disabled="true"])';
let toolbarSeq = 0;

export class ImpToolbar extends HTMLElement {
  static readonly observedAttributes = ['label', 'gap', 'overflow', 'distribute'];
  private readonly _uid = `imp-tb-${++toolbarSeq}`;
  private readonly _popOpen: Signal<boolean> = signal(false);
  private _items: { readonly el: HTMLElement; width: number }[] = []; private _overflowed = new Set<HTMLElement>();
  private _trigger: HTMLButtonElement | null = null; private _popover: HTMLDivElement | null = null;
  private _ac: AbortController | null = null; private _popAc: AbortController | null = null;
  private _ro: ResizeObserver | null = null; private _mo: MutationObserver | null = null;
  private _drivable: DrivableHandle | null = null; private _mutating = false;

  get label(): string { return this.getAttribute('label') ?? this.getAttribute('aria-label') ?? 'Toolbar'; }
  set label(v: string) { if (v) this.setAttribute('label', v); else this.removeAttribute('label'); }
  get gap(): string { return this.getAttribute('gap') ?? ''; }
  set gap(v: string) { const t = v.trim(); if (t) this.setAttribute('gap', t); else this.removeAttribute('gap'); }
  get overflow(): boolean { return this.getAttribute('overflow') !== 'false'; }
  set overflow(v: boolean) { this.setAttribute('overflow', v ? 'true' : 'false'); }
  get distribute(): ToolbarDistribute { return this.getAttribute('distribute') === 'even' ? 'even' : 'start'; }
  set distribute(v: ToolbarDistribute) { this.setAttribute('distribute', v === 'even' ? 'even' : 'start'); }
  get overflowOpen(): boolean { return this._popOpen.peek(); }
  get overflowCount(): number { return this._overflowed.size; }

  openOverflow(): void {
    if (!this._trigger || !this._popover || !this._overflowed.size || this.overflowOpen) return;
    this._popAc?.abort();
    const pac = (this._popAc = new AbortController());
    this._popOpen.value = true; this._popover.hidden = false; this._trigger.setAttribute('aria-expanded', 'true');
    try { this._popover.showPopover?.(); } catch { /* non-popover env */ }
    attachFloating(this._trigger, this._popover, { placement: 'bottom-end', offset: 6, signal: pac.signal }).update();
    pushFocusScope(this._popover, { layer: 'popover', trap: false, modal: false, restoreFocus: false, onDismiss: () => this.closeOverflow(true), signal: pac.signal });
    const first = Array.from(this._popover.querySelectorAll<HTMLElement>(POP_SEL)).find((e) => !e.hidden && !(e as HTMLButtonElement).disabled && e.getAttribute('aria-disabled') !== 'true');
    if (first) { first.setAttribute('tabindex', '0'); first.focus({ preventScroll: true }); }
    this.ownerDocument.addEventListener('pointerdown', (ev: PointerEvent) => {
      const t = ev.target instanceof Node ? ev.target : null;
      if (t && !(t instanceof Element && t.closest('[data-imp-preserve-overlays]')) && !this._popover?.contains(t) && !this._trigger?.contains(t)) this.closeOverflow(false);
    }, { capture: true, passive: true, signal: pac.signal });
    this._drivable?.bumpEpoch();
    this.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, composed: true, detail: { open: true } }));
  }

  closeOverflow(restoreFocus = true): void {
    if (!this.overflowOpen) return;
    const pac = this._popAc; this._popAc = null;
    this._popOpen.value = false; this._trigger?.setAttribute('aria-expanded', 'false');
    try { this._popover?.hidePopover?.(); } catch { /* already hidden */ }
    pac?.abort();
    if (restoreFocus && this._trigger && !this._trigger.hidden && this._trigger.isConnected) this._trigger.focus({ preventScroll: true });
    this._drivable?.bumpEpoch();
    this.dispatchEvent(new CustomEvent('imp-open-change', { bubbles: true, composed: true, detail: { open: false } }));
  }

  connectedCallback(): void {
    for (const k of ['label', 'gap', 'overflow', 'distribute'] as const) {
      if (Object.prototype.hasOwnProperty.call(this, k)) { const s = this as unknown as Record<string, unknown>, v = s[k]; delete s[k]; s[k] = v; }
    }
    if (!this._trigger) {
      const btn = document.createElement('button'), pop = document.createElement('div');
      btn.type = 'button'; btn.id = `${this._uid}-more`; btn.dataset['part'] = 'overflow-trigger';
      btn.setAttribute('aria-label', 'More actions'); btn.setAttribute('aria-haspopup', 'true');
      btn.setAttribute('aria-expanded', 'false'); btn.setAttribute('aria-controls', `${this._uid}-pop`);
      btn.textContent = '⋯'; btn.hidden = true;
      pop.id = `${this._uid}-pop`; pop.dataset['part'] = 'overflow-popover';
      pop.setAttribute('popover', 'manual'); pop.setAttribute('role', 'group');
      pop.setAttribute('aria-labelledby', btn.id); pop.setAttribute('data-anchor-owner', btn.id); pop.hidden = true;
      this.append(btn, pop); this._trigger = btn; this._popover = pop;
    }
    this.setAttribute('role', 'toolbar'); this.setAttribute('aria-orientation', 'horizontal');
    this._syncAttrs(); this._ac?.abort();
    const ac = (this._ac = new AbortController());
    this._collect();
    presence(this._popover!, this._popOpen, { keepAlive: true, effect, signal: ac.signal });
    attachPress(this._trigger, { signal: ac.signal, onPress: () => { if (this.overflowOpen) this.closeOverflow(true); else this.openOverflow(); } });
    this._popover!.addEventListener('click', (ev: MouseEvent) => { const t = ev.target instanceof Element ? ev.target.closest<HTMLElement>(POP_SEL) : null; if (t && !(t as HTMLButtonElement).disabled && t.getAttribute('aria-disabled') !== 'true') this.closeOverflow(true); }, { signal: ac.signal });
    this._popover!.addEventListener('keydown', (ev: KeyboardEvent) => { if (ev.key === 'Escape' && this.overflowOpen) { ev.preventDefault(); ev.stopPropagation(); this.closeOverflow(true); } }, { signal: ac.signal });
    attachRovingFocus(this, { selector: BAR_SEL, orientation: 'horizontal', loop: true, rtlAware: true, signal: ac.signal });
    attachRovingFocus(this._popover!, { selector: POP_SEL, orientation: 'vertical', loop: true, signal: ac.signal });
    this._layout();
    if (typeof ResizeObserver === 'function') { this._ro = new ResizeObserver(() => this._layout()); this._ro.observe(this); }
    if (typeof MutationObserver === 'function') { this._mo = new MutationObserver(() => { if (!this._mutating) { this._collect(); this._layout(); } }); this._mo.observe(this, { childList: true }); }
    this._drivable = attachDrivable(this, {
      kind: 'toolbar', label: () => this.label,
      state: () => ({ itemCount: this._items.length, overflowCount: this._overflowed.size, overflowOpen: this.overflowOpen, distribute: this.distribute }),
      commands: [{ id: 'toolbar.toggle_overflow', title: 'Toggle overflow', description: 'Open or close overflow popover.', door: 'read', capabilities: ['ui.navigate'],
        run: () => { if (this.overflowOpen) this.closeOverflow(true); else this.openOverflow(); return this.overflowOpen; } }],
    }, { signal: ac.signal });
  }
  disconnectedCallback(): void {
    this.closeOverflow(false); this._ro?.disconnect(); this._ro = null; this._mo?.disconnect(); this._mo = null; this._ac?.abort(); this._ac = null; this._drivable = null;
  }
  attributeChangedCallback(_n: string, prev: string | null, next: string | null): void { if (prev !== next && this.isConnected) { this._syncAttrs(); this._layout(); } }

  private _syncAttrs(): void {
    this.setAttribute('aria-label', this.label);
    const raw = this.getAttribute('gap')?.trim() ?? '', g = SPACES.has(raw) ? `var(--imp-space-${raw})` : SAFE_LEN_RE.test(raw) ? raw : '';
    if (g) this.style.setProperty('--_gap', g); else this.style.removeProperty('--_gap');
  }
  private _collect(): void {
    const prev = new Map(this._items.map((r) => [r.el, r.width]));
    const kept = this._items.filter((r) => r.el.parentElement === this || r.el.parentElement === this._popover);
    const seen = new Set(kept.map((r) => r.el));
    for (const c of Array.from(this.children)) if (c instanceof HTMLElement && !c.dataset['part'] && !seen.has(c)) kept.push({ el: c, width: prev.get(c) ?? 0 });
    this._items = kept;
  }
  private _layout(): void {
    const btn = this._trigger, pop = this._popover;
    if (!btn || !pop) return;
    this._mutating = true;
    try {
      const avail = this.clientWidth;
      if (!this.overflow || this.distribute === 'even' || avail <= 0 || !this._items.length) { this._apply(new Set()); return; }
      const cs = this.ownerDocument?.defaultView?.getComputedStyle?.(this);
      const pad = cs ? (Number.parseFloat(cs.paddingInlineStart) || 0) + (Number.parseFloat(cs.paddingInlineEnd) || 0) : 0;
      const rg = cs ? Number.parseFloat(cs.columnGap) : Number.NaN, gap = Number.isFinite(rg) ? rg : 4, budget = Math.max(0, avail - pad);
      for (const r of this._items) {
        if (r.el.dataset['slot'] === 'spacer') r.width = 0;
        else if (r.el.parentElement === this && !r.el.hidden) { const w = Math.ceil(r.el.getBoundingClientRect().width); if (w > 0) r.width = w; }
        else if (r.width <= 0 && !r.el.hidden) { movePaneElement(this, r.el, btn); r.width = Math.max(1, Math.ceil(r.el.getBoundingClientRect().width)); }
      }
      const active = this._items.map((r, i) => ({ r, i, p: Number(r.el.dataset['priority'] ?? '0') || 0 })).filter(({ r }) => !r.el.hidden);
      const need = (ex: Set<HTMLElement>, bw: number): number => {
        const v = active.filter(({ r }) => !ex.has(r.el)), n = v.length + (bw > 0 ? 1 : 0);
        return v.reduce((s, { r }) => s + r.width, 0) + bw + Math.max(0, n - 1) * gap;
      };
      const next = new Set<HTMLElement>();
      if (need(next, 0) > budget) {
        const hid = btn.hidden; if (hid) btn.hidden = false;
        const bw = Math.max(28, Math.ceil(btn.getBoundingClientRect().width));
        if (hid) btn.hidden = true;
        for (const { r } of active.filter(({ r }) => r.el.dataset['slot'] !== 'spacer').sort((a, b) => b.p - a.p || b.i - a.i)) { if (need(next, bw) <= budget) break; next.add(r.el); }
      }
      this._apply(next);
    } finally { this._mo?.takeRecords(); this._mutating = false; }
  }
  private _apply(next: Set<HTMLElement>): void {
    const btn = this._trigger!, pop = this._popover!;
    this._items.forEach(({ el }, i) => {
      if (next.has(el)) {
        const after = this._items.slice(i + 1).find((r) => next.has(r.el) && r.el.parentElement === pop)?.el ?? null;
        if (el.parentElement !== pop || el.nextSibling !== after) movePaneElement(pop, el, after);
      } else if (el.parentElement !== this || Boolean(btn.compareDocumentPosition(el) & 4)) {
        movePaneElement(this, el, this._items.slice(i + 1).find((r) => !next.has(r.el) && r.el.parentElement === this && !Boolean(btn.compareDocumentPosition(r.el) & 4))?.el ?? btn);
      }
    });
    this._overflowed = next;
    if (!next.size && this.overflowOpen) this.closeOverflow(false);
    btn.hidden = next.size === 0;
    if (next.size) this.dataset['overflowCount'] = String(next.size); else delete this.dataset['overflowCount'];
    const bar = Array.from(this.querySelectorAll<HTMLElement>(BAR_SEL)).filter((e) => !e.hidden && !(e as HTMLButtonElement).disabled && e.getAttribute('aria-disabled') !== 'true');
    const z = bar.filter((e) => e.getAttribute('tabindex') === '0'), keep = bar.find((e) => e === this.ownerDocument.activeElement) ?? z[0] ?? bar[0];
    if (bar.length && z.length !== 1) for (const e of bar) e.setAttribute('tabindex', e === keep ? '0' : '-1');
    this._drivable?.bumpEpoch();
  }
}

export function defineToolbar(): void {
  if (typeof customElements !== 'undefined' && !customElements.get('imp-toolbar')) customElements.define('imp-toolbar', ImpToolbar);
}
defineToolbar();
