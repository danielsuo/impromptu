// <imp-menu> — Top-Layer dropdown & context menu w/ roving focus, typeahead, check/radio, submenus & chords (ui/SPEC.md §7.3 #95).
import { type DrivableHandle, attachDrivable } from '../core/drivable';
import { type Placement, attachFloating, computeFloatingPosition, resolveSafeWorkRect } from '../core/floating';
import { attachRovingFocus, getResponderChain, isEditableElement, isElementInert, isElementVisible, pushFocusScope, setAnchorOwner } from '../core/focus';
import { type KeyEngine, formatChord } from '../core/key';
import { presence } from '../core/motion';
import { attachPress } from '../core/press';

export interface MenuActionItem { readonly kind?: 'action'; readonly id: string; readonly label: string; readonly chord?: string; readonly command?: string; readonly tone?: 'neutral' | 'danger'; readonly disabled?: boolean; readonly onSelect?: () => void; }
export interface MenuCheckboxItem { readonly kind: 'checkbox'; readonly id: string; readonly label: string; readonly checked: boolean; readonly chord?: string; readonly disabled?: boolean; }
export interface MenuRadioItem { readonly kind: 'radio'; readonly id: string; readonly group: string; readonly label: string; readonly checked: boolean; readonly chord?: string; readonly disabled?: boolean; }
export interface MenuSubmenuItem { readonly kind: 'submenu'; readonly id: string; readonly label: string; readonly items: readonly MenuItem[]; readonly disabled?: boolean; }
export interface MenuSeparatorItem { readonly kind: 'separator'; readonly id?: string; }
export type MenuItem = MenuActionItem | MenuCheckboxItem | MenuRadioItem | MenuSubmenuItem | MenuSeparatorItem;
export interface ContextPoint { readonly x: number; readonly y: number; }
export type MenuTrigger = 'click' | 'manual';
type LeafItem = MenuActionItem | MenuCheckboxItem | MenuRadioItem;

const SEL = ':scope > [role="menuitem"],:scope > [role="menuitemcheckbox"],:scope > [role="menuitemradio"]';
const EN = `:is(${SEL}):not([disabled])`;
let seq = 0;
const uid = (el: HTMLElement, p: string): string => el.id || (el.id = `imp-${p}-${++seq}`);
const topOn = (el: HTMLElement): void => { try { if (el.showPopover && !el.matches(':popover-open')) el.showPopover(); } catch { /* noop */ } };
const topOff = (el: HTMLElement): void => { try { if (el.hidePopover && el.matches(':popover-open')) el.hidePopover(); } catch { /* noop */ } };
const isEsc = (e: KeyboardEvent): boolean => e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && e.keyCode !== 229 && !e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey;
const ESEQ = Symbol.for('imp.overlay.escSeq');
const stampEsc = (el: HTMLElement): void => { const g = globalThis as Record<symbol, number | undefined>; el.dataset['impEsc'] = String((g[ESEQ] = (g[ESEQ] ?? 0) + 1)); };
const isTopEsc = (r: HTMLElement): boolean => !isElementInert(r) && !Array.from(r.ownerDocument.querySelectorAll<HTMLElement>('[data-imp-esc]')).some((p) => p !== r && !isElementInert(p) && Number(p.dataset['impEsc']) > Number(r.dataset['impEsc']));
const isRtl = (el: HTMLElement): boolean => (el.closest('[dir]')?.getAttribute('dir')?.toLowerCase() ?? el.ownerDocument.defaultView?.getComputedStyle?.(el).direction) === 'rtl';
const mkSig = () => { let v = false; const s = new Set<(b: boolean) => void>(); return { get value() { return v; }, peek: () => v, set(n: boolean) { if (v !== n) { v = n; s.forEach((f) => f(v)); } }, subscribe(f: (b: boolean) => void) { s.add(f); return () => { s.delete(f); }; } }; };
const upgrade = (el: object, ks: readonly string[]): void => { const r = el as Record<string, unknown>; for (const k of ks) if (Object.prototype.hasOwnProperty.call(r, k)) { const v = r[k]; delete r[k]; r[k] = v; } };
const swallowClick = (doc: Document, pid: number, sig: AbortSignal | null): void => {
  const ac = new AbortController(), opt = { capture: true, signal: ac.signal } as const;
  let tm: ReturnType<typeof setTimeout> | undefined;
  const done = (): void => { clearTimeout(tm); ac.abort(); };
  sig?.addEventListener('abort', done, { once: true, signal: ac.signal });
  doc.addEventListener('click', (ce) => {
    done();
    if (ce.target instanceof Element && ce.target.closest('[data-imp-preserve-overlays]')) return;
    ce.preventDefault(); ce.stopImmediatePropagation();
  }, opt);
  doc.addEventListener('pointerup', (ue) => { if (ue.pointerId === pid) { ue.stopPropagation(); clearTimeout(tm); tm = setTimeout(done, 400); } }, opt);
  doc.addEventListener('pointercancel', (ce) => { if (ce.pointerId === pid) done(); }, opt);
  doc.addEventListener('pointerdown', (de) => { if (de.isPrimary || de.pointerId === pid) done(); }, opt);
  doc.addEventListener('keydown', done, opt);
  doc.defaultView?.addEventListener('blur', done, { signal: ac.signal });
};

export class ImpMenu extends HTMLElement {
  static readonly observedAttributes = ['open', 'anchor', 'placement', 'trigger', 'disabled', 'loading'] as const;
  private _items: readonly MenuItem[] = [];
  private _anchorEl: HTMLElement | null = null; private _pt: ContextPoint | null = null; private _keys: KeyEngine | null = null;
  private _ac: AbortController | null = null; private _itemAc: AbortController | null = null; private _trigAc: AbortController | null = null;
  private _scopeAc: AbortController | null = null; private _floatAc: AbortController | null = null;
  private _sub: { el: ImpMenu; btn: HTMLButtonElement; id: string } | null = null;
  private _parent: ImpMenu | null = null; private _drv: DrivableHandle | null = null; private _sync = false;
  private readonly _sig = mkSig();

  get items(): readonly MenuItem[] { return this._items; }
  set items(v: readonly MenuItem[]) { this._items = Array.isArray(v) ? [...v] : []; if (this._ac) this._render(); this._drv?.bumpEpoch(); }
  get open(): boolean { return this.hasAttribute('open'); }
  set open(v: boolean) { this._setOpen(Boolean(v), false); }
  get anchor(): HTMLElement | string | null { return this._anchorEl ?? this.getAttribute('anchor'); }
  set anchor(v: HTMLElement | string | null) {
    this._anchorEl = v instanceof HTMLElement ? v : null;
    if (typeof v === 'string') this.setAttribute('anchor', v); else if (v === null) { this.removeAttribute('anchor'); setAnchorOwner(this, null); }
    if (this._ac) { this._bindTrigger(); if (this.open) this._place(); }
  }
  get contextPoint(): ContextPoint | null { return this._pt; }
  set contextPoint(v: ContextPoint | null) { this._pt = v; if (this._ac && this.open) this._place(); }
  get placement(): Placement { return (this.getAttribute('placement') as Placement | null) ?? 'bottom-start'; }
  set placement(v: Placement) { this.setAttribute('placement', v); }
  get trigger(): MenuTrigger { return this.getAttribute('trigger') === 'manual' ? 'manual' : 'click'; } set trigger(v: MenuTrigger) { this.setAttribute('trigger', v); }
  get disabled(): boolean { return this.hasAttribute('disabled'); }
  set disabled(v: boolean) { this.toggleAttribute('disabled', Boolean(v)); }
  get loading(): boolean { return this.hasAttribute('loading'); }
  set loading(v: boolean) { this.toggleAttribute('loading', Boolean(v)); }
  get keyEngine(): KeyEngine | null { return this._keys; }
  set keyEngine(v: KeyEngine | null) { this._keys = v; if (this._ac) this._render(); }
  get activeSubmenu(): ImpMenu | null { return this._sub?.el ?? null; }

  connectedCallback(): void {
    upgrade(this, ['items', 'anchor', 'contextPoint', 'keyEngine', 'placement', 'trigger', 'disabled', 'loading', 'open']);
    this._ac?.abort(); const ac = (this._ac = new AbortController());
    this.setAttribute('popover', 'manual'); this.setAttribute('role', 'menu'); uid(this, 'menu');
    if (this.loading) this.setAttribute('aria-busy', 'true');
    this._sig.set(false);
    presence(this, this._sig, { keepAlive: true, onExited: () => { if (!this.open) { this._floatAc?.abort(); this._floatAc = null; topOff(this); if (this._parent) this.remove(); } }, signal: ac.signal });
    attachRovingFocus(this, { selector: SEL, orientation: 'vertical', loop: true, typeahead: true, signal: ac.signal });
    this.addEventListener('keydown', (e) => this._onKey(e), { signal: ac.signal });
    for (const ev of ['pointerdown', 'click'] as const) this.addEventListener(ev, (e) => e.stopPropagation(), { signal: ac.signal });
    if (!this._parent) this._drv = attachDrivable(this, {
      kind: 'menu', label: () => this.getAttribute('aria-label') ?? 'Menu',
      state: () => ({ open: this.open, disabled: this.disabled, loading: this.loading, itemCount: this._items.length }),
      commands: [
        { id: 'menu.open', title: 'Open menu', description: 'Opens menu', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.show(); return { value: true, undo: () => this.hide() }; } },
        { id: 'menu.close', title: 'Close menu', description: 'Closes menu', door: 'two-way', capabilities: ['ui.navigate'], run: () => { this.hide(); return { value: false, undo: () => this.show() }; } },
        { id: 'menu.invoke', title: 'Invoke item', description: 'Activates item by id', door: 'two-way', capabilities: ['ui.select'],
          argsSchema: { type: 'object', required: ['id'], properties: { id: { type: 'string' } }, additionalProperties: false },
          run: (a) => ({ value: this.invokeItem(String(a['id'] ?? '')) }) },
      ],
    }, { signal: ac.signal });
    this._render(); this._bindTrigger();
    if (this.open) { if (!this.disabled) this._activate(); else { this._sync = true; this.removeAttribute('open'); this._sync = false; } }
  }

  connectedMoveCallback(): void { /* moveBefore() safe */ }
  disconnectedCallback(): void {
    delete this.dataset['impEsc']; this._closeSub(true); this._itemAc?.abort(); this._scopeAc?.abort(); this._floatAc?.abort(); this._trigAc?.abort(); this._ac?.abort();
    this._itemAc = this._scopeAc = this._floatAc = this._trigAc = this._ac = null; topOff(this);
  }
  attributeChangedCallback(n: string, o: string | null, v: string | null): void {
    if (o === v || !this._ac || this._sync) return;
    if (n === 'open') { if (!this.open) this._deactivate(); else if (!this.disabled) this._activate(); else { this._sync = true; this.removeAttribute('open'); this._sync = false; } }
    else if (n === 'anchor' || n === 'trigger') { this._bindTrigger(); if (this.open) this._place(); }
    else if (n === 'placement' && this.open) this._place();
    else if (n === 'loading') { if (this.loading) this.setAttribute('aria-busy', 'true'); else this.removeAttribute('aria-busy'); this._drv?.bumpEpoch(); }
    else if (n === 'disabled' && this.disabled && this.open) this.hide();
  }

  show(anchor?: HTMLElement | null): void {
    const p = anchor !== undefined ? this._resolveAnchor() : null;
    if (anchor !== undefined) { if (p && p !== anchor && !this._parent) p.setAttribute('aria-expanded', 'false'); this._pt = null; this._anchorEl = anchor; if (anchor === null) setAnchorOwner(this, null); if (this._ac) this._bindTrigger(); }
    if (!this.disabled) { if (this.open) { if (this._ac) { if (anchor !== undefined && p !== anchor) this._activate(Boolean(anchor)); else this._place(); } } else this._setOpen(true, true, Boolean(anchor)); }
  }
  showAt(x: number, y: number): void { this._pt = { x, y }; if (!this.disabled) { if (this.open) { if (this._ac) this._place(); } else this._setOpen(true, true); } }
  hide(): void { this._setOpen(false, true); }
  toggle(anchor?: HTMLElement | null): void { if (this.open && (anchor === undefined || anchor === this._resolveAnchor())) this.hide(); else this.show(anchor); }
  invokeItem(id: string): boolean {
    if (this.disabled) return false;
    const hit = this._apply(this._items, id); if (!hit) return false;
    this._items = hit.list; if (this._ac) this._render(); this._drv?.bumpEpoch();
    const { item } = hit;
    if (item.kind === 'checkbox') this.dispatchEvent(new CustomEvent('imp-change', { detail: { id: item.id, checked: item.checked, items: this._items }, bubbles: true, composed: true }));
    else if (item.kind === 'radio') this.dispatchEvent(new CustomEvent('imp-change', { detail: { id: item.id, group: item.group, value: item.id, items: this._items }, bubbles: true, composed: true }));
    this.dispatchEvent(new CustomEvent('imp-action', { detail: { id: item.id }, bubbles: true, composed: true }));
    if (!item.kind || item.kind === 'action') item.onSelect?.();
    this.hide(); return true;
  }

  private _root(): ImpMenu { return this._parent ? this._parent._root() : this; }
  private _resolveAnchor(): HTMLElement | null {
    if (this._anchorEl?.isConnected) return this._anchorEl;
    const id = this.getAttribute('anchor')?.trim().replace(/^#/, '');
    return id ? this.ownerDocument.getElementById(id) : null;
  }
  private _bindTrigger(): void {
    this._trigAc?.abort(); this._trigAc = null;
    const anc = this._parent ? null : this._resolveAnchor(); if (!anc) return;
    anc.setAttribute('aria-haspopup', 'menu'); anc.setAttribute('aria-controls', this.id); anc.setAttribute('aria-expanded', String(this.open));
    if (this.trigger === 'manual') return;
    const sig = (this._trigAc = new AbortController()).signal, flip = (): void => { if (this.open) this.hide(); else this._setOpen(true, true, true); };
    if (anc.tagName === 'IMP-BUTTON' && typeof customElements !== 'undefined' && customElements.get('imp-button')) anc.addEventListener('imp-action', (e) => { if (e.target === anc && !this.disabled) flip(); }, { signal: sig });
    else attachPress(anc, { signal: sig, disabled: () => this.disabled, onPress: flip });
    anc.addEventListener('keydown', (e) => { if (!this.open && !this.disabled && !e.defaultPrevented && !e.isComposing && !e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey && !anc.hasAttribute('disabled') && anc.getAttribute('aria-disabled') !== 'true' && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) { e.preventDefault(); this._setOpen(true, true, true); } }, { signal: sig });
  }
  private _render(): void {
    this._closeSub(); this._itemAc?.abort(); const isig = this._ac ? (this._itemAc = new AbortController()).signal : null;
    const [doc, out] = [this.ownerDocument, [] as Node[]];
    for (const it of this._items) {
      if (it.kind === 'separator') { const s = doc.createElement('div'); s.className = 'imp-menu-sep'; s.setAttribute('role', 'separator'); out.push(s); continue; }
      const [btn, mk, lb, tr] = [doc.createElement('button'), doc.createElement('span'), doc.createElement('span'), doc.createElement('span')];
      btn.type = 'button'; btn.className = 'imp-menu-item'; btn.dataset['itemId'] = it.id; btn.tabIndex = -1;
      btn.setAttribute('role', it.kind === 'checkbox' ? 'menuitemcheckbox' : it.kind === 'radio' ? 'menuitemradio' : 'menuitem');
      if (it.kind === 'checkbox' || it.kind === 'radio') btn.setAttribute('aria-checked', String(it.checked));
      if (it.kind === 'submenu') { btn.setAttribute('aria-haspopup', 'menu'); btn.setAttribute('aria-expanded', 'false'); }
      if ((!it.kind || it.kind === 'action') && it.tone === 'danger') btn.dataset['tone'] = 'danger';
      if (it.disabled) { btn.disabled = true; btn.setAttribute('aria-disabled', 'true'); }
      mk.className = 'imp-menu-mark'; mk.setAttribute('aria-hidden', 'true');
      lb.className = 'imp-menu-label'; lb.textContent = it.label; tr.className = 'imp-menu-trail'; tr.setAttribute('aria-hidden', 'true');
      const keys = this._root()._keys;
      const ch = it.kind === 'submenu' ? '' : it.chord ?? ((!it.kind || it.kind === 'action') && it.command ? keys?.chordsFor(it.command)[0] : undefined) ?? '';
      if (it.kind === 'submenu') { tr.textContent = '›'; tr.dataset['submenu'] = 'true'; }
      else if (ch) { tr.textContent = keys ? keys.formatChord(ch) : formatChord(ch); btn.setAttribute('aria-keyshortcuts', ch); }
      btn.append(mk, lb, tr);
      if (isig) {
        attachPress(btn, { signal: isig, disabled: () => Boolean(it.disabled), onPress: () => { if (it.kind === 'submenu') this._openSub(it, btn); else this._root().invokeItem(it.id); } });
        btn.addEventListener('pointerenter', (e) => { if (e.pointerType !== 'touch' && !it.disabled) { if (it.kind === 'submenu') this._openSub(it, btn); else if (this._sub) this._closeSub(); } }, { signal: isig });
      }
      out.push(btn);
    }
    if (!out.length) { const e = doc.createElement('div'); e.className = 'imp-menu-empty'; e.dataset['slot'] = 'empty'; e.textContent = 'No actions'; out.push(e); }
    const first = out.find((n): n is HTMLButtonElement => n instanceof HTMLButtonElement && !n.disabled);
    if (first) first.tabIndex = 0;
    this.replaceChildren(...out);
  }
  private _apply(list: readonly MenuItem[], id: string): { list: MenuItem[]; item: LeafItem } | null {
    for (let i = 0; i < list.length; i++) {
      const it = list[i]!; if (it.kind === 'separator') continue;
      if (it.kind === 'submenu') { if (it.disabled) continue; const s = this._apply(it.items, id); if (s) { const c = [...list]; c[i] = { ...it, items: s.list }; return { list: c, item: s.item }; } }
      else if (it.id === id && !it.disabled) {
        if (it.kind === 'checkbox') { const nx = { ...it, checked: !it.checked }; const c = [...list]; c[i] = nx; return { list: c, item: nx }; }
        if (it.kind === 'radio') return { list: list.map((x) => (x.kind === 'radio' && x.group === it.group ? { ...x, checked: x.id === id } : x)), item: { ...it, checked: true } };
        return { list: [...list], item: it };
      }
    }
    return null;
  }
  private _openSub(it: MenuSubmenuItem, btn: HTMLButtonElement): void {
    if (this._sub?.id === it.id && this._sub.el.open) { this._sub.el.querySelector<HTMLElement>(EN)?.focus({ preventScroll: true }); return; }
    this._closeSub();
    const sub = this.ownerDocument.createElement('imp-menu') as ImpMenu;
    sub._parent = this; sub._keys = this._root()._keys; sub.placement = 'end-start'; sub.setAttribute('aria-label', it.label);
    if (isRtl(this)) sub.setAttribute('dir', 'rtl');
    (this.closest('dialog[open]') ?? this._resolveAnchor()?.closest('dialog[open]') ?? this.ownerDocument.body).append(sub); sub.items = it.items;
    btn.setAttribute('aria-expanded', 'true'); btn.setAttribute('aria-controls', sub.id);
    this._sub = { el: sub, btn, id: it.id }; sub.show(btn);
  }
  private _closeSub(now = false): void {
    if (!this._sub) return; const { el, btn } = this._sub; this._sub = null; btn.setAttribute('aria-expanded', 'false');
    if (now || !el.open) { topOff(el); el.remove(); } else el.hide();
  }
  private _onKey(e: KeyboardEvent): void {
    if (e.isComposing || e.keyCode === 229 || e.altKey || e.ctrlKey || e.metaKey) return;
    if (e.key === 'Tab') { this._root().hide(); return; }
    if (e.defaultPrevented) return;
    const [ok, ck] = isRtl(this) ? ['ArrowLeft', 'ArrowRight'] : ['ArrowRight', 'ArrowLeft'];
    if (e.key === ok) {
      const raw = e.target instanceof HTMLButtonElement ? e.target : this.ownerDocument.activeElement;
      const btn = raw instanceof HTMLButtonElement && raw.parentElement === this ? raw : null;
      const it = btn ? this._items.find((x): x is MenuSubmenuItem => x.kind === 'submenu' && x.id === btn.dataset['itemId'] && !x.disabled) : undefined;
      if (it && btn) { e.preventDefault(); e.stopPropagation(); this._openSub(it, btn); }
    } else if (e.key === ck && this._parent) { e.preventDefault(); e.stopPropagation(); this._parent._closeSub(); }
  }
  private _place(): void {
    this._floatAc?.abort(); const [ac, anc] = [(this._floatAc = new AbortController()), this._resolveAnchor()];
    if (anc) setAnchorOwner(this, anc);
    if (this._pt) {
      const upd = (): void => {
        const { x, y } = this._pt!;
        Object.assign(this.style, { position: 'fixed', inset: 'auto', margin: '0', left: '0px', top: '0px', maxInlineSize: '', maxBlockSize: '' });
        const p = computeFloatingPosition({ anchorRect: { x, y, width: 0, height: 0, top: y, right: x, bottom: y, left: x }, floatingSize: { width: this.offsetWidth, height: this.offsetHeight }, safeRect: resolveSafeWorkRect(anc ?? this), placement: this.placement, offset: 2, rtl: isRtl(this) });
        Object.assign(this.style, { left: `${p.x}px`, top: `${p.y}px`, maxInlineSize: `${p.maxWidth}px`, maxBlockSize: `${p.maxHeight}px` });
        this.style.setProperty('--imp-transform-origin', p.transformOrigin); this.dataset['placement'] = p.placement; this.dataset['side'] = p.side;
      };
      upd(); this.ownerDocument.defaultView?.addEventListener('resize', upd, { passive: true, signal: ac.signal });
    } else if (anc) {
      if (!this._parent) anc.setAttribute('aria-expanded', 'true');
      attachFloating(anc, this, { placement: this.placement, offset: this._parent ? 4 : 6, flip: true, shift: true, signal: ac.signal });
    }
  }
  private _setOpen(next: boolean, emit: boolean, focusAnc = false): void {
    if ((next && this.disabled) || next === this.open) return;
    this._sync = true; this.toggleAttribute('open', next); this._sync = false;
    if (this._ac) { if (next) this._activate(focusAnc); else this._deactivate(); }
    this._drv?.bumpEpoch();
    if (emit) { this.dispatchEvent(new CustomEvent('imp-open-change', { detail: { open: next }, bubbles: true, composed: true })); if (!next) this.dispatchEvent(new CustomEvent('imp-close', { bubbles: true, composed: true })); }
  }
  private _activate(focusAnc = false): void {
    this._scopeAc?.abort(); const sc = (this._scopeAc = new AbortController());
    this.hidden = false; this.inert = false; topOn(this); this._place(); this._sig.set(true); this.style.pointerEvents = '';
    const shut = (): void => { if (this._parent) this._parent._closeSub(); else this.hide(); };
    // Menus anchored inside a modal <dialog> remain Top-Layer & Esc-dismissible even when portaled to <body>; mount inside dialog[open] for native focus/pointer.
    const anc = focusAnc && !this._parent && !this._pt ? this._resolveAnchor() : null;
    if (anc && anc.tabIndex >= 0 && !anc.hasAttribute('disabled') && this.ownerDocument.activeElement !== anc && !isElementInert(anc) && !isEditableElement(anc) && isElementVisible(anc)) anc.focus({ preventScroll: true });
    pushFocusScope(this, { layer: 'popover', trap: false, modal: false, restoreFocus: true, initialFocus: () => this.querySelector<HTMLElement>(EN) ?? this, onDismiss: shut, signal: sc.signal });
    stampEsc(this);
    this.ownerDocument.addEventListener('keydown', (e) => { if (isEsc(e) && this.open && !this._sub?.el.open && isTopEsc(this)) { e.preventDefault(); e.stopImmediatePropagation(); shut(); } }, { signal: sc.signal });
    if (!this._parent) this.ownerDocument.addEventListener('pointerdown', (e) => {
      const t = e.target instanceof Element ? e.target : null;
      if (!t || t.closest('[data-imp-preserve-overlays]') || this.contains(t) || this._resolveAnchor()?.contains(t) || getResponderChain(t).includes(this)) return;
      if (!isElementInert(this) && e.button <= 0) { e.preventDefault(); e.stopPropagation(); swallowClick(this.ownerDocument, e.pointerId, this._ac?.signal ?? null); }
      this.hide();
    }, { capture: true, signal: sc.signal });
  }
  private _deactivate(): void { delete this.dataset['impEsc']; this._closeSub(); const a = this._resolveAnchor(); if (a && !this._parent) a.setAttribute('aria-expanded', 'false'); this._scopeAc?.abort(); this._scopeAc = null; this._sig.set(false); }
}
if (typeof customElements !== 'undefined' && !customElements.get('imp-menu')) customElements.define('imp-menu', ImpMenu);
