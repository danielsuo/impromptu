// Flagship Exemplar #9: <imp-tabs> — Light-DOM roving tabs w/ glide(), 0-reparent keepAlive & WebMCP (clients/web/SPEC.md).

import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { attachRovingFocus, ensureFocusVisible } from '../core/focus';
import { formatNumber } from '../core/format';
import { glide } from '../core/motion';
import { attachPress } from '../core/press';

export const IMP_TABS_TAG = 'imp-tabs';
export type TabsVariant = 'line' | 'pill';
export type TabsOrientation = 'horizontal' | 'vertical';
export type TabsActivation = 'automatic' | 'manual';

export interface TabItem {
  readonly id: string;
  readonly label: string;
  readonly icon?: string;
  readonly badge?: number | string;
  readonly disabled?: boolean;
  readonly closable?: boolean;
  readonly pinned?: boolean;
}

export interface TabsProps {
  readonly tabs: readonly TabItem[];
  readonly value?: string;
  readonly variant?: TabsVariant;
  readonly orientation?: TabsOrientation;
  readonly activation?: TabsActivation;
  readonly keepAlive?: boolean;
  readonly lazy?: boolean;
  readonly disabled?: boolean;
  readonly loading?: boolean;
}

export interface TabsChangeDetail { readonly value: string; readonly previous: string; }
export interface TabsCloseDetail { readonly id: string; }

const UPGRADE = ['tabs', 'value', 'variant', 'orientation', 'activation', 'keepAlive', 'lazy', 'disabled', 'loading'] as const;
const NAV_KEYS = new Set(['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End']);
const Host: typeof HTMLElement = typeof HTMLElement !== 'undefined' ? HTMLElement : (class {} as unknown as typeof HTMLElement);
let seq = 0;

/** Orders pinned tabs at inline-start while preserving relative order in both groups. */
export function orderTabs(tabs: readonly TabItem[]): TabItem[] {
  return [...tabs.filter((t) => t.pinned), ...tabs.filter((t) => !t.pinned)];
}

/** Resolves the active tab id, picking the nearest adjacent enabled tab when `current` is absent or disabled. */
export function resolveActiveTabId(tabs: readonly TabItem[], current: string, priorIdx = -1, disabled = false): string {
  if (disabled || !tabs.length) return '';
  if (tabs.some((t) => t.id === current && !t.disabled)) return current;
  const s = priorIdx >= 0 ? Math.min(priorIdx, tabs.length - 1) : 0;
  for (let i = s; i < tabs.length; i++) if (!tabs[i]!.disabled) return tabs[i]!.id;
  for (let i = s - 1; i >= 0; i--) if (!tabs[i]!.disabled) return tabs[i]!.id;
  return '';
}

/** Updates `data-fade-start` / `data-fade-end` overflow-cue attributes on a horizontal tablist. */
export function syncTablistFade(
  el: Pick<HTMLElement, 'clientWidth' | 'scrollWidth' | 'scrollLeft' | 'hasAttribute' | 'toggleAttribute' | 'removeAttribute'>,
  horizontal = true,
): void {
  const cw = el.clientWidth ?? 0;
  const sw = el.scrollWidth ?? 0;
  if (!horizontal || cw <= 0 || sw <= cw + 1) {
    if (el.hasAttribute('data-fade-start')) el.removeAttribute('data-fade-start');
    if (el.hasAttribute('data-fade-end')) el.removeAttribute('data-fade-end');
    return;
  }
  const s = Math.abs(el.scrollLeft ?? 0);
  const e = sw - cw - s;
  if (el.hasAttribute('data-fade-start') !== (s > 1)) el.toggleAttribute('data-fade-start', s > 1);
  if (el.hasAttribute('data-fade-end') !== (e > 1)) el.toggleAttribute('data-fade-end', e > 1);
}

export class ImpTabs extends Host {
  static readonly observedAttributes = ['value', 'variant', 'orientation', 'activation', 'keep-alive', 'lazy', 'disabled', 'loading', 'dir'] as const;
  private readonly _uid = `imp-tabs-${++seq}`;
  private _tabs: readonly TabItem[] = [];
  private _ord: TabItem[] = [];
  private _val = '';
  private _var: TabsVariant = 'line';
  private _ori: TabsOrientation = 'horizontal';
  private _act: TabsActivation = 'automatic';
  private _keep = true;
  private _lazy = false;
  private _dis = false;
  private _busy = false;
  private _refl = false;
  private _ready = false;
  private _moving = false;
  private _indRaf = 0;
  private _ac: AbortController | null = null;
  private _lac: AbortController | null = null;
  private _gac: AbortController | null = null;
  private _drv: DrivableHandle | null = null;
  private _list: HTMLDivElement | null = null;
  private _ind: HTMLSpanElement | null = null;
  private _btns = new Map<string, HTMLButtonElement>();
  private _ancs = new Map<string, HTMLSpanElement>();
  private _seen = new Set<string>();
  private _scroll = new Map<string, readonly [number, number]>();
  private _parked = new Map<string, { el: HTMLElement; mark: Comment }>();

  get tabs(): readonly TabItem[] { return this._tabs; }
  set tabs(next: readonly TabItem[]) {
    const pIdx = this._ord.findIndex((t) => t.id === this._val);
    const active = this.ownerDocument?.activeElement;
    const hadFocus = Boolean(this._list?.contains(active ?? null));
    const focusedTabId = hadFocus && active instanceof HTMLElement ? active.dataset['tabId'] : undefined;
    this._tabs = Array.isArray(next) ? [...next] : [];
    this._ord = orderTabs(this._tabs);
    const prev = this._val;
    this._val = resolveActiveTabId(this._ord, prev, pIdx, this._dis);
    this._attr('value', this._val || null);
    this._render(true);
    if (hadFocus) {
      const keepManual = this._act === 'manual' && focusedTabId && this._ord.some((t) => t.id === focusedTabId && !t.disabled);
      const targetId = keepManual ? focusedTabId : this._val;
      const b = targetId ? this._btns.get(targetId) : undefined;
      if (b) {
        for (const [tid, tb] of this._btns) tb.tabIndex = tid === targetId ? 0 : -1;
        b.focus({ preventScroll: true }); ensureFocusVisible(b); this._placeInd(true);
      }
    }
    this._drv?.bumpEpoch();
    if (prev && prev !== this._val && pIdx >= 0) this._fire<TabsChangeDetail>('imp-change', { value: this._val, previous: prev });
  }
  get value(): string { return this._val; }
  set value(v: string) { this._select(String(v ?? ''), false, false); }
  get variant(): TabsVariant { return this._var; }
  set variant(v: TabsVariant) { const n = v === 'pill' ? 'pill' : 'line'; if (this._var !== n) { this._var = n; this._attr('variant', n); this._ready = false; this._render(true); } }
  get orientation(): TabsOrientation { return this._ori; }
  set orientation(v: TabsOrientation) { const n = v === 'vertical' ? 'vertical' : 'horizontal'; if (this._ori !== n) { this._ori = n; this._attr('orientation', n); this._ready = false; this._render(true); } }
  get activation(): TabsActivation { return this._act; }
  set activation(v: TabsActivation) { this._act = v === 'manual' ? 'manual' : 'automatic'; this._attr('activation', this._act); }
  get keepAlive(): boolean { return this._keep; }
  set keepAlive(v: boolean) { this._keep = Boolean(v); this._attr('keep-alive', this._keep ? '' : null); this._syncPanels(); }
  get lazy(): boolean { return this._lazy; }
  set lazy(v: boolean) { this._lazy = Boolean(v); this._attr('lazy', this._lazy ? '' : null); this._syncPanels(); }
  get disabled(): boolean { return this._dis; }
  set disabled(v: boolean) {
    const n = Boolean(v);
    if (this._dis === n) return;
    this._dis = n; this._attr('disabled', n ? '' : null);
    if (!n && !this._val) { this._val = resolveActiveTabId(this._ord, this._val, -1, false); this._attr('value', this._val || null); }
    this._render(true); this._drv?.bumpEpoch();
  }
  get loading(): boolean { return this._busy; }
  set loading(v: boolean) { this._busy = Boolean(v); this._attr('loading', this._busy ? '' : null); this._attr('aria-busy', this._busy ? 'true' : null); }

  attributeChangedCallback(n: string, old: string | null, v: string | null): void {
    if (this._refl || old === v) return;
    if (n === 'value') this._select(v ?? '', false, false);
    else if (n === 'variant') this.variant = v === 'pill' ? 'pill' : 'line';
    else if (n === 'orientation') this.orientation = v === 'vertical' ? 'vertical' : 'horizontal';
    else if (n === 'activation') this.activation = v === 'manual' ? 'manual' : 'automatic';
    else if (n === 'keep-alive') this.keepAlive = v !== null && v !== 'false';
    else if (n === 'lazy') this.lazy = v !== null && v !== 'false';
    else if (n === 'disabled') this.disabled = v !== null;
    else if (n === 'loading') this.loading = v !== null;
    else if (n === 'dir') this._placeInd(true);
  }

  connectedCallback(): void {
    if (this._ac) return;
    const bag = this as unknown as Record<string, unknown>;
    for (const k of UPGRADE) if (Object.prototype.hasOwnProperty.call(this, k)) { const v = bag[k]; delete bag[k]; bag[k] = v; }
    const ac = (this._ac = new AbortController());
    if (!this._tabs.length) this._inferTabs();
    this._val = resolveActiveTabId(this._ord, this._val, -1, this._dis);
    this._render(true);
    this._list?.addEventListener('scroll', () => {
      if (this._list) syncTablistFade(this._list, this._ori === 'horizontal');
    }, { passive: true, signal: ac.signal });
    if (typeof ResizeObserver === 'function' && this._list) {
      const ro = new ResizeObserver((entries) => {
        if (ac.signal.aborted) return;
        const cr = entries[0]?.contentRect;
        if (cr && cr.width === 0 && cr.height === 0) { this._ready = false; return; }
        this._placeInd(true);
      });
      ro.observe(this._list);
      ac.signal.addEventListener('abort', () => ro.disconnect(), { once: true });
    }
    this._drv = attachDrivable(this, {
      kind: IMP_TABS_TAG,
      key: () => this.getAttribute('data-key') ?? this.id,
      label: () => this.getAttribute('aria-label') ?? 'Tabs',
      expose: 'inspect',
      state: () => ({
        value: this._val, variant: this._var, orientation: this._ori, activation: this._act, keepAlive: this._keep, disabled: this._dis,
        tabs: this._ord.map((t) => ({ id: t.id, label: t.label, disabled: Boolean(t.disabled), closable: Boolean(t.closable && !t.pinned), pinned: Boolean(t.pinned) })),
      }),
      commands: [
        {
          id: 'tabs.select', title: 'Select tab', description: 'Activate a tab by id', door: 'two-way', capabilities: ['ui.navigate'], expose: { omnibox: false, webmcp: 'inspect' },
          argsSchema: { type: 'object', properties: { id: { type: 'string' } }, required: ['id'], additionalProperties: false },
          run: (a) => {
            const id = String(a['id']), prev = this._val;
            if (!this._select(id, true, true)) throw new Error(`Tab '${id}' unavailable`);
            return { value: { value: this._val, previous: prev }, undo: () => { if (prev) this._select(prev, true, true); }, redo: () => { this._select(id, true, true); } };
          },
        },
        {
          id: 'tabs.close', title: 'Close tab', description: 'Close a closable tab by id', door: 'two-way', capabilities: ['ui.navigate'], expose: { omnibox: false, webmcp: 'inspect' },
          argsSchema: { type: 'object', properties: { id: { type: 'string' } }, required: ['id'], additionalProperties: false },
          run: (a) => {
            const id = String(a['id']), snap = [...this._tabs], prev = this._val;
            const parked = this._parked.get(id);
            const live = !parked && !this._keep ? Array.from(this.children).find((c): c is HTMLElement => c instanceof HTMLElement && c.dataset['panel'] === id) : undefined;
            const anchor = parked ? parked.mark : live, nextSib = anchor?.parentNode === this ? anchor.nextSibling : null;
            if (!this.closeTab(id)) throw new Error(`Tab '${id}' not closable`);
            return {
              value: { closed: id, value: this._val },
              undo: () => {
                const el = parked?.el ?? live;
                if (el && !el.isConnected) {
                  const mark = parked?.mark ?? this.ownerDocument.createComment('');
                  this.insertBefore(mark, nextSib?.parentNode === this ? nextSib : null);
                  this._parked.set(id, { el, mark });
                }
                this.tabs = snap; if (prev) this._select(prev, false, false);
              },
              redo: () => { this.closeTab(id); },
            };
          },
        },
      ],
    }, { signal: ac.signal });
  }

  connectedMoveCallback(): void { this._moving = true; queueMicrotask(() => { this._moving = false; }); }
  disconnectedCallback(): void {
    if (this._moving) return;
    this._cancelIndRaf();
    this._gac?.abort(); this._gac = null;
    this._lac?.abort(); this._lac = null;
    this._ac?.abort(); this._ac = null;
    this._drv = null; this._ready = false;
  }

  closeTab(id: string): boolean {
    const t = this._tabs.find((x) => x.id === id);
    if (!t || !t.closable || t.pinned || this._dis) return false;
    this._scroll.delete(id); this._seen.delete(id);
    this.tabs = this._tabs.filter((x) => x.id !== id);
    const parked = this._parked.get(id);
    if (parked) { parked.mark.remove(); this._parked.delete(id); }
    this._fire<TabsCloseDetail>('imp-close', { id });
    return true;
  }

  private _inferTabs(): void {
    const found: TabItem[] = [];
    for (const c of Array.from(this.children)) {
      if (c instanceof HTMLElement && c.dataset['panel']) found.push({ id: c.dataset['panel'], label: c.dataset['label'] ?? c.getAttribute('aria-label') ?? c.dataset['panel'] });
    }
    if (found.length) { this._tabs = found; this._ord = orderTabs(found); }
  }

  private _select(id: string, emit: boolean, reveal: boolean): boolean {
    const hit = this._ord.find((t) => t.id === id && !t.disabled);
    if (this._ord.length || emit || reveal) { if (this._dis || !hit) return false; }
    const next = hit ? hit.id : id, prev = this._val;
    if (next === prev) { if (reveal) this._placeInd(false); return true; }
    this._val = next;
    this._attr('value', next || null);
    for (const [tid, b] of this._btns) {
      b.setAttribute('aria-selected', tid === next ? 'true' : 'false');
      b.tabIndex = tid === next ? 0 : -1;
    }
    this._syncPanels();
    if (reveal) { const b = this._btns.get(next); if (b) ensureFocusVisible(b); }
    this._placeInd(false);
    this._drv?.bumpEpoch();
    if (emit) this._fire<TabsChangeDetail>('imp-change', { value: next, previous: prev });
    return true;
  }

  private _render(instant: boolean): void {
    this.dataset['variant'] = this._var;
    this.dataset['orientation'] = this._ori;
    if (!this.isConnected || !this._ac) return;
    this._lac?.abort();
    const { signal } = (this._lac = new AbortController());
    const d = this.ownerDocument;
    if (!this._list) {
      const l = (this._list = d.createElement('div'));
      l.setAttribute('role', 'tablist');
      const ind = (this._ind = d.createElement('span'));
      ind.dataset['part'] = 'indicator'; ind.setAttribute('aria-hidden', 'true'); ind.hidden = true;
      this.prepend(l);
    }
    const list = this._list, ind = this._ind!;
    list.setAttribute('aria-orientation', this._ori);
    const lbl = this.getAttribute('aria-label');
    if (lbl) list.setAttribute('aria-label', lbl);
    this._btns.clear(); this._ancs.clear();
    const firstEn = this._ord.find((t) => !t.disabled)?.id ?? '';
    const nodes: HTMLElement[] = [ind];
    for (const t of this._ord) {
      const dis = this._dis || Boolean(t.disabled), sel = !this._dis && t.id === this._val;
      const slot = d.createElement('div');
      slot.dataset['part'] = 'tab-slot';
      const anc = d.createElement('span'); anc.dataset['part'] = 'anchor'; anc.setAttribute('aria-hidden', 'true'); slot.append(anc);
      const btn = d.createElement('button');
      btn.type = 'button'; btn.id = `${this._uid}-tab-${t.id}`; btn.dataset['tabId'] = t.id;
      btn.setAttribute('role', 'tab');
      btn.setAttribute('aria-selected', sel ? 'true' : 'false');
      btn.setAttribute('aria-controls', `${this._uid}-panel-${t.id}`);
      btn.tabIndex = !dis && (sel || (!this._val && t.id === firstEn)) ? 0 : -1;
      if (dis) btn.setAttribute('aria-disabled', 'true');
      if (t.pinned) btn.toggleAttribute('data-pinned', true);
      if (t.icon) { const ic = d.createElement('span'); ic.dataset['part'] = 'icon'; ic.setAttribute('aria-hidden', 'true'); ic.textContent = t.icon; btn.append(ic); }
      const sp = d.createElement('span'); sp.dataset['part'] = 'label'; sp.textContent = t.label; btn.append(sp);
      if (t.badge !== undefined) {
        const bg = d.createElement('span'); bg.dataset['part'] = 'badge';
        bg.textContent = typeof t.badge === 'number' ? formatNumber(t.badge) : String(t.badge);
        btn.append(bg);
      }
      if (!dis) attachPress(btn, { signal, onPress: () => this._select(t.id, true, true) });
      slot.append(btn);
      if (t.closable && !t.pinned) {
        slot.toggleAttribute('data-closable', true);
        const cl = d.createElement('button');
        cl.type = 'button'; cl.dataset['part'] = 'close'; cl.tabIndex = -1; cl.textContent = '×';
        cl.setAttribute('aria-label', `Close ${t.label}`);
        if (dis) cl.disabled = true;
        else attachPress(cl, { signal, onPress: () => { this.closeTab(t.id); } });
        slot.append(cl);
      }
      this._btns.set(t.id, btn); this._ancs.set(t.id, anc);
      nodes.push(slot);
    }
    list.replaceChildren(...nodes);
    // Initial tabIndex is already set above; defer attachRovingFocus until first focus/key
    // so mounting does not synchronously force getComputedStyle() via isElementVisible().
    let roving = false;
    const ensureRoving = (): void => {
      if (roving || signal.aborted) return;
      roving = true;
      attachRovingFocus(list, { orientation: this._ori, selector: '[role="tab"]:not([aria-disabled="true"])', loop: true, signal });
      list.addEventListener('keydown', (e) => {
        if (!NAV_KEYS.has(e.key) || e.isComposing || e.keyCode === 229) return;
        const f = d.activeElement instanceof HTMLElement ? d.activeElement : null;
        if (!f || !list.contains(f) || f.getAttribute('role') !== 'tab') return;
        ensureFocusVisible(f);
        if (this._act === 'automatic' && f.dataset['tabId']) this._select(f.dataset['tabId'], true, false);
      }, { signal });
    };
    this.addEventListener('focusin', ensureRoving, { capture: true, once: true, signal });
    this.addEventListener('keydown', ensureRoving, { capture: true, once: true, signal });
    this._syncPanels();
    if (instant && (!this._ready || this._isHidden())) this._scheduleInd();
    else this._placeInd(instant);
  }

  private _syncPanels(): void {
    const active = this._dis ? '' : this._val;
    if (active) this._seen.add(active);
    for (const [id, entry] of this._parked) {
      if ((this._keep || id === active) && entry.mark.parentNode === this) {
        this.insertBefore(entry.el, entry.mark); entry.mark.remove(); this._parked.delete(id);
      }
    }
    for (const c of Array.from(this.children)) {
      if (!(c instanceof HTMLElement) || !c.dataset['panel']) continue;
      const id = c.dataset['panel'], show = id === active;
      c.id = `${this._uid}-panel-${id}`;
      c.setAttribute('role', 'tabpanel');
      c.setAttribute('aria-labelledby', `${this._uid}-tab-${id}`);
      if (!c.hasAttribute('tabindex')) c.tabIndex = 0;
      if (!show && !c.hidden) this._scroll.set(id, [c.scrollTop, c.scrollLeft]);
      if (!this._keep && !show) {
        const mark = this.ownerDocument.createComment(`panel:${id}`);
        this.insertBefore(mark, c); c.remove(); this._parked.set(id, { el: c, mark });
        continue;
      }
      if (!this._lazy || this._seen.has(id)) c.dataset['activated'] = 'true';
      c.hidden = !show;
      if (show) { const s = this._scroll.get(id); if (s) { c.scrollTop = s[0]; c.scrollLeft = s[1]; } }
    }
  }

  private _isHidden(): boolean {
    return !this.isConnected || Boolean(this.hidden) || Boolean(this.closest?.('[hidden]'));
  }

  private _cancelIndRaf(): void {
    if (!this._indRaf) return;
    this.ownerDocument?.defaultView?.cancelAnimationFrame?.(this._indRaf);
    this._indRaf = 0;
  }

  private _cancelGlide(ind: HTMLSpanElement): void {
    if (!this._gac) return;
    this._gac.abort(); this._gac = null;
    ind.getAnimations?.().forEach((a) => a.cancel());
  }

  private _scheduleInd(): void {
    if (this._isHidden()) {
      this._cancelIndRaf();
      if (this._ind) {
        this._cancelGlide(this._ind);
        if (!this._val || this._dis || !this._ancs.has(this._val)) this._ind.hidden = true;
        if (this._ind.style.transform) this._ind.style.transform = '';
      }
      this._ready = false;
      return;
    }
    const win = this.ownerDocument?.defaultView;
    if (typeof win?.requestAnimationFrame !== 'function') { this._placeInd(true); return; }
    if (this._indRaf) return;
    this._indRaf = win.requestAnimationFrame(() => {
      this._indRaf = 0;
      if (this._ac && !this._ac.signal.aborted) this._placeInd(true);
    });
  }

  private _placeInd(instant: boolean): void {
    const hadRaf = this._indRaf !== 0;
    this._cancelIndRaf();
    const list = this._list, ind = this._ind, anc = this._val && !this._dis ? this._ancs.get(this._val) : undefined;
    if (!list || !ind) return;
    if (!anc) {
      this._cancelGlide(ind);
      if (!ind.hidden) ind.hidden = true;
      if (ind.style.transform) ind.style.transform = '';
      this._ready = false;
      return;
    }
    if (this._isHidden()) {
      const recheck = this._ready || hadRaf;
      this._cancelGlide(ind);
      if (ind.style.transform) ind.style.transform = '';
      this._ready = false;
      // Same-frame hide -> mutate -> unhide keeps _list's box, so ResizeObserver won't fire.
      const win = recheck ? this.ownerDocument?.defaultView : null;
      if (typeof win?.requestAnimationFrame === 'function') {
        this._indRaf = win.requestAnimationFrame(() => {
          this._indRaf = 0;
          if (this._ac && !this._ac.signal.aborted && !this._isHidden()) this._placeInd(true);
        });
      }
      return;
    }
    const lr = list.getBoundingClientRect(), ar = anc.getBoundingClientRect();
    const sized = ar.width > 0 && ar.height > 0;
    if (instant || !this._ready || !sized) {
      // Complete all style/layout reads (and WAAPI cancel) before dirtying `ind`.
      this._cancelGlide(ind);
      if (!sized) {
        if (!ind.hidden) ind.hidden = true;
        if (ind.style.transform) ind.style.transform = '';
        this._ready = false;
        return;
      }
      const d = this.closest('[dir]')?.getAttribute('dir');
      const rtl = d === 'rtl' || (d !== 'ltr' && this.ownerDocument.defaultView?.getComputedStyle?.(list)?.direction === 'rtl');
      const x = rtl ? lr.right - ar.right - list.scrollLeft : ar.left - lr.left + list.scrollLeft;
      const y = ar.top - lr.top + list.scrollTop;
      syncTablistFade(list, this._ori === 'horizontal');
      if (ind.hidden) ind.hidden = false;
      if (ind.style.transform) ind.style.transform = '';
      ind.style.setProperty('--_ind-x', `${x}px`);
      ind.style.setProperty('--_ind-y', `${y}px`);
      ind.style.setProperty('--_ind-w', `${ar.width}px`);
      ind.style.setProperty('--_ind-h', `${ar.height}px`);
      this._ready = true;
      return;
    }
    syncTablistFade(list, this._ori === 'horizontal');
    if (ind.hidden) ind.hidden = false;
    if (!this._gac) {
      const gac = (this._gac = new AbortController());
      this._ac?.signal.addEventListener('abort', () => gac.abort(), { once: true, signal: gac.signal });
    }
    glide(ind, anc, { signal: this._gac.signal });
  }

  private _attr(k: string, v: string | null): void {
    this._refl = true;
    try { if (v === null) this.removeAttribute(k); else if (this.getAttribute(k) !== v) this.setAttribute(k, v); }
    finally { this._refl = false; }
  }

  private _fire<D>(name: string, detail: D): void {
    this.dispatchEvent(new CustomEvent<D>(name, { detail, bubbles: true, composed: true }));
  }
}

export function defineTabs(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_TABS_TAG)) customElements.define(IMP_TABS_TAG, ImpTabs);
}
defineTabs();
