// Seven-layer focus stack, CloseWatcher, RTL roving nav, F6 ring, announce & WCAG 2.4.11 (clients/web/SPEC.md).

export type FocusLayer = 'base' | 'pane' | 'float' | 'popover' | 'drawer' | 'modal' | 'confirm';
export const FOCUS_LAYERS: readonly FocusLayer[] = Object.freeze([
  'base', 'pane', 'float', 'popover', 'drawer', 'modal', 'confirm',
]);

export interface FocusScopeOptions {
  readonly layer: FocusLayer;
  readonly trap: boolean;
  readonly modal: boolean;
  readonly initialFocus?: HTMLElement | (() => HTMLElement | null);
  readonly restoreFocus?: boolean;
  readonly onDismiss?: () => void;
  readonly signal: AbortSignal;
}

export interface RovingFocusOptions {
  readonly selector: string;
  readonly orientation: 'horizontal' | 'vertical' | 'both' | 'grid';
  readonly loop?: boolean;
  readonly typeahead?: boolean;
  readonly rtlAware?: boolean;
  readonly signal: AbortSignal;
}

export interface FocusRect {
  readonly left: number; readonly top: number; readonly right: number;
  readonly bottom: number; readonly width: number; readonly height: number;
}
export interface SafeRect extends FocusRect { readonly x: number; readonly y: number; }
export type ViewportTier = 'wide' | 'medium' | 'compact' | 'mobile';
export type FloatAnchor = 'top-start' | 'top-center' | 'top-end' | 'bottom-start' | 'bottom-center' | 'bottom-end' | 'free';
export type ShellSlot = 'topbar' | 'rail' | 'main' | 'drawer' | 'bottombar' | 'float';
export interface ReservedInsets { readonly top: number; readonly bottom: number; readonly start: number; readonly end: number; }
export interface ChromeRect { readonly slot: Exclude<ShellSlot, 'main' | 'drawer'>; readonly rect: SafeRect; readonly anchor?: FloatAnchor; }
export interface SafeWorkRectOptions { readonly chrome?: readonly ChromeRect[]; readonly safeArea?: Partial<ReservedInsets>; readonly keyboardPx?: number; readonly rtl?: boolean; }
export type ResponderCommandSink = (scope: Element | null, spec: unknown, signal: AbortSignal) => void;

type CWCtor = new (o?: { signal?: AbortSignal }) => EventTarget & { destroy(): void };
interface Scope {
  root: HTMLElement; doc: Document; layer: FocusLayer; rank: number;
  trap: boolean; modal: boolean; onClose: (() => void) | null; cw: boolean; last: HTMLElement | null;
}

const TAB = 'a[href],button:not([disabled]),input:not([disabled]):not([type="hidden"]),select:not([disabled]),textarea:not([disabled]),summary,[contenteditable]:not([contenteditable="false"]),[tabindex]';
const LAND = 'header,nav,main,aside,footer,[role="region"][aria-label],[role="region"][aria-labelledby]';
const COLS = new Set(['grid', 'treegrid', 'listbox', 'tree', 'menu', 'menubar', 'tablist']);
const BTNS = new Set(['button', 'checkbox', 'color', 'file', 'hidden', 'image', 'radio', 'range', 'reset', 'submit']);

const scopes: Scope[] = [];
const inerted = new Set<HTMLElement>();
const typeaheads = new Set<HTMLElement>();
const regions = new Set<HTMLElement>();
const preemptors = new Set<() => boolean>();
const escMap = new Map<Document, (e: KeyboardEvent) => void>();
let skipRestore: ((el: HTMLElement) => boolean) | null = null;
let [annAt, annKey, cwBusy] = [-1e9, '', false];
let annT: ReturnType<typeof setTimeout> | undefined;

const AO = 'data-anchor-owner';
let owners = new WeakMap<Element, Element>(), aSeq = 0;

const isEl = (v: unknown): v is Element => Boolean(v && typeof v === 'object' && (v as Node).nodeType === 1);

/** Links a portaled overlay to its owning anchor with a collision-free `data-anchor-owner` ID. */
export function setAnchorOwner(el: Element, o: Element | null): void {
  const d = el.ownerDocument;
  if (!o) { owners.delete(el); el.removeAttribute(AO); }
  else {
    const od = o.ownerDocument ?? d;
    if (!o.id) { let i = ''; do i = `imp-anc-${++aSeq}`; while (od?.getElementById?.(i)); o.id = i; }
    owners.set(el, o); el.setAttribute(AO, o.id);
  }
  if (d && scopes.some((s) => s.root === el)) syncInert(d);
}

export function getResponderChain(start: Element | null): Element[] {
  const out: Element[] = [];
  const seen = new Set<Element>();
  for (let el: Element | null = isEl(start) ? start : null; el && !seen.has(el); ) {
    seen.add(el);
    out.push(el);
    const id = el.getAttribute(AO)?.trim(), w = id ? owners.get(el) : null;
    const o = w?.isConnected && w.id === id ? w : id ? el.ownerDocument?.getElementById(id) ?? null : null;
    el = o && o !== el && o.isConnected ? o : el.parentElement;
  }
  return out;
}

export const resolvePaneId = (el: Element | null): string | null => {
  for (const n of getResponderChain(el)) { const id = n.getAttribute('data-pane-id'); if (id) return id; }
  return null;
};

export const isElementInert = (el: Element, ignoreModal = false): boolean => {
  if (!isEl(el)) return false;
  for (let n: Element | null = el; n; n = n.parentElement) {
    if (((n as HTMLElement).inert || n.hasAttribute('inert')) && !(ignoreModal && inerted.has(n as HTMLElement))) return true;
  }
  return false;
};

export function isElementVisible(el: Element): boolean {
  if (!isEl(el) || !el.isConnected) return false;
  for (let n: Element | null = el; n; n = n.parentElement) if ((n as HTMLElement).hidden || n.hasAttribute('hidden')) return false;
  const v = el.ownerDocument?.defaultView;
  if (!v?.getComputedStyle) return true;
  for (let n: Element | null = el; n; n = n.parentElement) {
    const s = v.getComputedStyle(n);
    if (s && (s.display === 'none' || s.visibility === 'hidden' || s.visibility === 'collapse')) return false;
  }
  return true;
}

export function isEditableElement(el: Element | null): boolean {
  if (!isEl(el)) return false;
  const t = el.tagName.toLowerCase();
  if (t === 'textarea' || t === 'select') return !(el as HTMLTextAreaElement).disabled;
  if (t === 'input') return !(el as HTMLInputElement).disabled && !BTNS.has(((el as HTMLInputElement).type || 'text').toLowerCase());
  const ce = el.getAttribute('contenteditable');
  return Boolean((el as HTMLElement).isContentEditable || (ce !== null && ce !== 'false') ||
    el.closest?.('[data-focus-editable]') || /^(textbox|searchbox|spinbutton)$/.test(el.getAttribute('role') ?? ''));
}

const isDis = (el: Element): boolean => Boolean((el as HTMLButtonElement).disabled || el.hasAttribute('disabled'));
const isOk = (el: HTMLElement | null): el is HTMLElement => Boolean(el && !isDis(el) && !isElementInert(el) && isElementVisible(el));
const tabs = (r: HTMLElement): HTMLElement[] => isOk(r) ? [...r.querySelectorAll<HTMLElement>(TAB)].filter((e) => e.tabIndex >= 0 && isOk(e)) : [];
const go = (el: HTMLElement): void => { el.focus({ preventScroll: true }); ensureFocusVisible(el); };
const goIn = (r: HTMLElement, guard?: ((el: HTMLElement) => boolean) | null): boolean => {
  if (!isOk(r)) return false;
  const f = tabs(r).find((e) => !guard?.(e));
  if (f) return (go(f), true);
  if (!r.hasAttribute('tabindex') && r.tabIndex < 0) r.setAttribute('tabindex', '-1');
  go(r);
  return r.ownerDocument.activeElement === r;
};

const above = (s: Scope, b: Scope): boolean => s.rank >= b.rank || inside(s.root, b.root);
const topOf = (p: (s: Scope) => boolean, nest = false): Scope | null => {
  let b: Scope | null = null;
  for (const s of scopes) {
    if (s.root.isConnected && p(s) && (!b || (nest ? (above(s, b) && !inside(b.root, s.root)) : s.rank >= b.rank))) b = s;
  }
  return b;
};
const topDismiss = (doc: Document): Scope | null => topOf((s) => s.doc === doc && Boolean(s.onClose) && !isElementInert(s.root), true);
const inside = (el: Element | null, r: HTMLElement): boolean => Boolean(isEl(el) && (r.contains(el) || getResponderChain(el).includes(r)));

function syncInert(doc: Document): void {
  for (const el of inerted) if (!el.isConnected || el.ownerDocument === doc) {
    if (el.getAttribute('data-state') !== 'exiting') { el.inert = false; el.removeAttribute('inert'); }
    inerted.delete(el);
  }
  const m = topOf((s) => s.modal && s.doc === doc);
  if (!m) return;
  const keep = [m.root, ...scopes.filter((s) => s.doc === doc && s.root.isConnected && (s.rank > m.rank || inside(s.root, m.root))).map((s) => s.root)];
  const visited = new Set<HTMLElement>();
  for (const k of keep) {
    if (keep.some((r) => r !== k && r.contains(k))) continue;
    for (let n: HTMLElement | null = k; n && n !== doc.body && n !== doc.documentElement; n = n.parentElement) {
      const p = n.parentElement;
      if (!p || visited.has(p)) continue;
      visited.add(p);
      for (const c of p.children) {
        const h = c as HTMLElement;
        if (!h.hasAttribute('data-focus-live') && !h.inert && !h.hasAttribute('inert') &&
            !keep.some((r) => h === r || h.contains(r) || r.contains(h))) {
          h.inert = true; h.setAttribute('inert', ''); inerted.add(h);
        }
      }
    }
  }
}

export function registerEscapePreemptor(fn: () => boolean, signal?: AbortSignal): void {
  if (signal?.aborted) return;
  preemptors.add(fn);
  signal?.addEventListener('abort', () => { preemptors.delete(fn); }, { once: true });
}
const preempt = (): boolean => [...preemptors].some((f) => f());
export const setFocusRestoreGuard = (fn: ((el: HTMLElement) => boolean) | null): void => { skipRestore = fn; };

export const isRovingTypeaheadActive = (el: Element | null): boolean => {
  for (let n = isEl(el) ? el : null; n; n = n.parentElement) if (typeaheads.has(n as HTMLElement)) return true;
  return false;
};
export function getTopFocusLayer(doc = typeof document !== 'undefined' ? document : undefined): FocusLayer {
  return topOf((s) => !doc || s.doc === doc)?.layer ?? (doc?.activeElement && resolvePaneId(doc.activeElement) ? 'pane' : 'base');
}
export const getActiveModalRoot = (doc?: Document): HTMLElement | null => topOf((s) => s.modal && (!doc || s.doc === doc))?.root ?? null;
export const isInConfirmScope = (el: Element | null): boolean => Boolean(el && scopes.some((s) => s.layer === 'confirm' && s.root.isConnected && inside(el, s.root)));
export const hasOpenOverlay = (doc?: Document): boolean => Boolean(topOf((s) => s.rank >= 3 && (!doc || s.doc === doc)));

/** Topmost open overlay (popover and above), or `null`. `modal` overlays block the page behind them. */
export function getTopOverlay(doc = typeof document !== 'undefined' ? document : undefined): { readonly root: HTMLElement; readonly modal: boolean } | null {
  const top = topOf((s) => s.rank >= 3 && (!doc || s.doc === doc) && !isElementInert(s.root), true);
  return top ? { root: top.root, modal: top.modal } : null;
}
/** Dismisses only the topmost open overlay, as `Escape` would. Returns `false` when it cannot be dismissed. */
export function dismissTopOverlay(doc: Document = document): boolean {
  const top = getTopOverlay(doc);
  const owner = top && scopes.filter((s) => s.root === top.root && s.onClose).pop();
  owner?.onClose!();
  return Boolean(owner);
}
/**
 * For hosts whose Back gesture arrives as `popstate` rather than through `CloseWatcher` (iOS): closes the
 * topmost overlay instead of leaving the page. `keepPage(root)` restores the page URL, or returns `false`
 * when the overlay's own route should handle Back. On fine pointers only modal overlays take Back.
 */
export function dismissOverlayOnBack(doc: Document, keepPage: (root: HTMLElement) => boolean): boolean {
  const top = getTopOverlay(doc);
  if (!top || (!top.modal && !doc.defaultView?.matchMedia?.('(pointer: coarse)').matches) || !keepPage(top.root)) return false;
  dismissTopOverlay(doc);
  return true;
}

export function pushFocusScope(root: HTMLElement, opts: FocusScopeOptions): void {
  if (opts.signal.aborted) return;
  const doc = root.ownerDocument;
  const rank = FOCUS_LAYERS.indexOf(opts.layer);
  if (!escMap.has(doc)) {
    const onEsc = (e: KeyboardEvent): void => {
      if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.ctrlKey || e.metaKey || e.altKey || e.shiftKey) return;
      if (preempt()) { e.preventDefault(); e.stopImmediatePropagation(); return; }
      const top = topDismiss(doc);
      if (top && !top.cw) { e.preventDefault(); e.stopImmediatePropagation(); top.onClose!(); }
    };
    escMap.set(doc, onEsc);
    doc.addEventListener('keydown', onEsc, true);
  }

  const opener = doc.activeElement && doc.activeElement !== doc.body ? (doc.activeElement as HTMLElement) : null;
  const fkey = opener?.getAttribute('data-focus-key') ?? null;
  const pane = (getResponderChain(opener).find((e) => e.hasAttribute('data-pane-id')) as HTMLElement | undefined) ?? null;
  let sibs: HTMLElement[] = [];
  for (let c = opener?.parentElement ?? null; c; c = c.parentElement) {
    if (c.hasAttribute('data-focus-collection') || COLS.has(c.getAttribute('role') ?? '')) {
      const a = [...c.querySelectorAll<HTMLElement>(TAB)].filter((e) => !isDis(e));
      const i = a.indexOf(opener!);
      if (i >= 0) sibs = [...a.slice(i + 1), ...a.slice(0, i).reverse()];
      break;
    }
  }

  let shut = false;
  const close = opts.onDismiss ? (): void => { if (!shut && !opts.signal.aborted) { shut = true; opts.onDismiss!(); } } : null;
  const CW = (doc.defaultView as (Window & { CloseWatcher?: CWCtor }) | null)?.CloseWatcher;
  let w: (EventTarget & { destroy(): void }) | null = null;
  const entry: Scope = { root, doc, layer: opts.layer, rank, trap: opts.trap, modal: opts.modal, onClose: close, cw: false, last: null };
  const arm = (): boolean => {
    if (!close || opts.signal.aborted || typeof CW !== 'function' || rank < 3) return false;
    try {
      w = new CW({ signal: opts.signal });
      w.addEventListener('cancel', (e) => { if (preempt() || cwBusy) e.preventDefault(); }, { signal: opts.signal });
      w.addEventListener('close', () => {
        if (cwBusy || topDismiss(doc) !== entry) {
          w = null; entry.cw = false; setTimeout(() => { entry.cw = arm(); }, 0); return;
        }
        cwBusy = true; setTimeout(() => { cwBusy = false; }, 0); close();
      }, { signal: opts.signal });
      return true;
    } catch { w = null; return false; }
  };
  entry.cw = arm();
  scopes.push(entry);
  const deferInert = opts.modal && inerted.size === 0;
  if (!deferInert) syncInert(doc);

  const topTrap = (): Scope | null => topOf((s) => s.doc === doc && s.trap && !isElementInert(s.root), true);
  const onTab = (e: KeyboardEvent): void => {
    if (!opts.trap || e.key !== 'Tab' || e.ctrlKey || e.metaKey || e.altKey || topTrap() !== entry) return;
    const sub = scopes.filter((s) => s !== entry && s.doc === doc && !s.trap && s.root.isConnected && !root.contains(s.root) && inside(s.root, root));
    const a = [...new Set([...tabs(root), ...sub.flatMap((s) => tabs(s.root))])];
    e.preventDefault();
    if (!a.length) { goIn(root); return; }
    const i = a.indexOf(doc.activeElement as HTMLElement);
    go(entry.last = a[e.shiftKey ? (i <= 0 ? a.length - 1 : i - 1) : (i < 0 || i >= a.length - 1 ? 0 : i + 1)]!);
  };
  const onIn = (e: FocusEvent): void => {
    const t = isEl(e.target) ? (e.target as HTMLElement) : null;
    if (t && inside(t, root)) entry.last = t;
    else if (opts.trap && topTrap() === entry) {
      if (isOk(entry.last) && inside(entry.last, root)) go(entry.last); else goIn(root);
    }
  };
  doc.addEventListener('keydown', onTab, { capture: true, signal: opts.signal });
  doc.addEventListener('focusin', onIn, { capture: true, signal: opts.signal });

  const init = typeof opts.initialFocus === 'function' ? opts.initialFocus() : opts.initialFocus ?? null;
  const syncAfter = deferInert && (!init || inside(init, root));
  if (deferInert && !syncAfter) syncInert(doc);
  if (isOk(init)) go(entry.last = init);
  else if (opts.trap || opts.modal || opts.initialFocus !== undefined) { goIn(root); entry.last = doc.activeElement as HTMLElement | null; }
  if (syncAfter && !opts.signal.aborted) syncInert(doc);

  opts.signal.addEventListener('abort', () => {
    try { w?.destroy(); } catch { /* noop */ }
    const i = scopes.indexOf(entry);
    if (i >= 0) scopes.splice(i, 1);
    if (!scopes.some((s) => s.doc === doc)) { const h = escMap.get(doc); if (h) { doc.removeEventListener('keydown', h, true); escMap.delete(doc); } }
    const restore = opts.restoreFocus !== false;
    // Probe opener visibility before syncInert toggles inherited `inert` across siblings.
    const openerVis = restore && opener && !isDis(opener) && !isElementInert(opener, true) && isElementVisible(opener);
    syncInert(doc);
    if (!restore) return;
    const up = topTrap();
    const ae = isEl(doc.activeElement) ? (doc.activeElement as HTMLElement) : null;
    if (up && ae && inside(ae, up.root) && !inside(ae, root) && isOk(ae)) return;
    if (!up && opener && skipRestore?.(opener)) { if (opts.modal && ae === opener) opener.blur(); return; }
    const allow = (el: HTMLElement | null): el is HTMLElement => Boolean(el && (!up || inside(el, up.root)));
    if (openerVis && allow(opener) && !isElementInert(opener) && !skipRestore?.(opener) && opener.matches(TAB)) { go(opener); return; }
    const ok = (el: HTMLElement | null): el is HTMLElement => allow(el) && isOk(el) && !skipRestore?.(el);
    if (fkey) {
      const esc = typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(fkey) : fkey.replace(/["\\]/g, '\\$&');
      const scope: ParentNode = up?.root ?? doc;
      const keyed = [...scope.querySelectorAll<HTMLElement>(`[data-focus-key="${esc}"]`)].find((e) => e.matches(TAB) && ok(e));
      if (keyed) { go(keyed); return; }
    }
    for (const c of sibs) if (c.matches(TAB) && ok(c)) { go(c); return; }
    for (const r of [pane, doc.querySelector<HTMLElement>('main,[role="main"]'), up?.root ?? null]) if (allow(r) && goIn(r, skipRestore)) return;
  }, { once: true });
}

const isRtl = (el: HTMLElement): boolean => {
  const d = el.closest('[dir]')?.getAttribute('dir')?.toLowerCase();
  return d === 'rtl' || d === 'ltr' ? d === 'rtl' : el.ownerDocument.defaultView?.getComputedStyle?.(el)?.direction === 'rtl';
};

const gridOf = (c: HTMLElement, a: HTMLElement[]): HTMLElement[][] => {
  const m = new Map<Element, HTMLElement[]>();
  for (const x of a) { const r = x.closest('[role="row"],tr,[data-roving-row]'); if (r && c.contains(r)) m.set(r, [...(m.get(r) ?? []), x]); }
  if (m.size) return [...m.values()];
  const n = Number(c.getAttribute('data-grid-cols') ?? c.getAttribute('aria-colcount')) || 0;
  return n > 1 ? Array.from({ length: Math.ceil(a.length / n) }, (_, i) => a.slice(i * n, i * n + n)) : [a];
};

export function attachRovingFocus(container: HTMLElement, opts: RovingFocusOptions): void {
  if (opts.signal.aborted) return;
  const [loop, rtlOn, ahead, ori] = [opts.loop ?? opts.orientation !== 'grid', opts.rtlAware !== false, opts.typeahead !== false, opts.orientation];
  let [cur, col, buf]: [HTMLElement | null, number, string] = [null, 0, ''];
  let t: ReturnType<typeof setTimeout> | undefined;

  const clr = (): void => { buf = ''; typeaheads.delete(container); clearTimeout(t); t = undefined; };
  const list = (): HTMLElement[] => [...container.querySelectorAll<HTMLElement>(opts.selector)].filter(isOk);
  const sync = (a = list(), move = false): HTMLElement | null => {
    if (!a.length) return (cur = null);
    if (!cur || !a.includes(cur)) cur = a.find((e) => e.getAttribute('tabindex') === '0') ?? a[0]!;
    for (const e of a) e.setAttribute('tabindex', e === cur ? '0' : '-1');
    if (move) go(cur);
    return cur;
  };
  const step = (i: number, d: number, n: number): number => (loop ? (i + d + n) % n : Math.max(0, Math.min(n - 1, i + d)));
  sync();

  const syncCol = (a: HTMLElement[], el: HTMLElement): void => {
    if (ori !== 'grid') return;
    const row = gridOf(container, a).find((r) => r.includes(el));
    if (row) col = row.indexOf(el);
  };
  const onIn = (e: FocusEvent): void => {
    const t = isEl(e.target) ? (e.target as HTMLElement) : null;
    const a = t ? list() : [];
    if (t && a.includes(t)) { if (t !== cur) syncCol(a, t); cur = t; sync(a); }
  };
  const onKey = (e: KeyboardEvent): void => {
    const et = isEl(e.target) ? e.target : null;
    if (e.defaultPrevented || e.isComposing || e.keyCode === 229 || e.ctrlKey || e.metaKey || e.altKey || isEditableElement(et)) return;
    const a = list();
    const ac = sync(a);
    if (!ac) return;
    const [idx, dir, k] = [a.indexOf(ac), rtlOn && isRtl(container) ? -1 : 1, e.key];
    const [dx, dy] = [(k === 'ArrowRight' ? 1 : k === 'ArrowLeft' ? -1 : 0) * dir, k === 'ArrowDown' ? 1 : k === 'ArrowUp' ? -1 : 0];
    let next: HTMLElement | null = k === 'Home' ? a[0]! : k === 'End' ? a[a.length - 1]! : null;
    if (next) syncCol(a, next);
    else if (ori === 'grid' && (dx || dy)) {
      const rows = gridOf(container, a);
      const r = Math.max(0, rows.findIndex((row) => row.includes(ac)));
      const c = Math.max(0, rows[r]!.indexOf(ac));
      if (dx) next = rows[r]![col = step(c, dx, rows[r]!.length)]!;
      else { const nr = rows[step(r, dy, rows.length)]!; next = nr[Math.min(Math.max(col, c), nr.length - 1)]!; }
    } else if (dx && (ori === 'horizontal' || ori === 'both')) next = a[step(idx, dx, a.length)]!;
    else if (dy && (ori === 'vertical' || ori === 'both')) next = a[step(idx, dy, a.length)]!;
    if (next) { e.preventDefault(); clr(); cur = next; sync(a, true); return; }
    if (ahead && k.length === 1 && (k !== ' ' || buf)) {
      const q = buf + k.toLowerCase();
      const same = q.length > 1 && new Set(q).size === 1;
      const start = !buf || same ? (idx + 1) % a.length : idx;
      buf = q; typeaheads.add(container); clearTimeout(t); t = setTimeout(clr, 500);
      for (let o = 0; o < a.length; o++) {
        const it = a[(start + o) % a.length]!;
        if ((it.getAttribute('aria-label') ?? it.textContent ?? '').trim().toLowerCase().startsWith(same ? q[0]! : q)) {
          e.preventDefault(); cur = it; syncCol(a, it); sync(a, true); break;
        }
      }
    }
  };
  container.addEventListener('focusin', onIn, { signal: opts.signal });
  container.addEventListener('keydown', onKey, { signal: opts.signal });
  opts.signal.addEventListener('abort', clr, { once: true });
}

export function registerFocusRegion(el: HTMLElement, signal: AbortSignal): void {
  if (!signal.aborted) { regions.add(el); signal.addEventListener('abort', () => { regions.delete(el); }, { once: true }); }
}

export function cycleFocusRegion(dir: 1 | -1 = 1, doc = typeof document !== 'undefined' ? document : undefined): HTMLElement | null {
  if (!doc) return null;
  const m = topOf((s) => s.modal && s.doc === doc);
  const a = [...new Set<HTMLElement>([...doc.querySelectorAll<HTMLElement>(LAND), ...regions])].filter((e) => e.ownerDocument === doc && isOk(e) && (!m || inside(e, m.root)))
    .sort((x, y) => (x.compareDocumentPosition(y) & 2 ? 1 : -1));
  const cur = getResponderChain(doc.activeElement).reduce((r, e) => (r >= 0 ? r : a.indexOf(e as HTMLElement)), -1);
  for (let o = 1; o <= a.length; o++) {
    const el = a[cur < 0 ? (dir > 0 ? o - 1 : a.length - o) : (cur + dir * o + a.length * 2) % a.length]!;
    if (goIn(el)) return el;
  }
  return null;
}

export function announce(message: string, politeness: 'polite' | 'assertive' = 'polite', doc = typeof document !== 'undefined' ? document : undefined): void {
  const text = message.replace(/\s+/g, ' ').trim();
  if (!doc?.body || !text) return;
  const [key, dt] = [`${politeness}:${text}`, Date.now() - annAt];
  if (key === annKey && dt < 400) return;
  const put = (): void => {
    let el = doc.querySelector<HTMLElement>(`[data-focus-live="${politeness}"]`);
    if (!el) {
      el = doc.createElement('div');
      el.style.cssText = 'position:fixed;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)';
      el.setAttribute('data-focus-live', politeness);
      el.setAttribute('aria-live', politeness);
      el.setAttribute('aria-atomic', 'true');
      doc.body.appendChild(el);
    }
    el.textContent = el.textContent === text ? `${text}\u200b` : text;
    annAt = Date.now(); annKey = key;
  };
  clearTimeout(annT);
  if (politeness === 'assertive' || dt >= 400) put(); else annT = setTimeout(put, 400 - dt);
}

export const resolveViewportTier = (w: number): ViewportTier => (w >= 1280 ? 'wide' : w >= 1024 ? 'medium' : w >= 768 ? 'compact' : 'mobile');

export function computeSafeWorkRect(vp: { readonly width: number; readonly height: number }, o: SafeWorkRectOptions = {}): { readonly rect: SafeRect; readonly insets: ReservedInsets } {
  const sa = o.safeArea ?? {};
  let [top, bottom, start, end] = [Math.max(0, sa.top ?? 0), Math.max(0, (sa.bottom ?? 0) + Math.max(0, o.keyboardPx ?? 0)), Math.max(0, sa.start ?? 0), Math.max(0, sa.end ?? 0)];
  for (const { slot, rect: r, anchor } of o.chrome ?? []) {
    if (slot === 'topbar' || (slot === 'float' && anchor?.startsWith('top-'))) top = Math.max(top, r.top + r.height);
    else if (slot === 'bottombar' || (slot === 'float' && anchor?.startsWith('bottom-'))) bottom = Math.max(bottom, vp.height - r.top);
    else if (slot === 'rail') {
      if (o.rtl ? r.left + r.width >= vp.width / 2 : r.left <= vp.width / 2) start = Math.max(start, o.rtl ? vp.width - r.left : r.left + r.width);
      else end = Math.max(end, o.rtl ? r.left + r.width : vp.width - r.left);
    }
  }
  const [left, width, height] = [o.rtl ? end : start, Math.max(0, vp.width - start - end), Math.max(0, vp.height - top - bottom)];
  return { rect: { x: left, y: top, left, top, width, height, right: left + width, bottom: top + height }, insets: { top, bottom, start, end } };
}

const isRectObj = (v: unknown): v is FocusRect =>
  typeof v === 'object' && v !== null && ['left', 'top', 'width', 'height'].every((k) => typeof (v as Record<string, unknown>)[k] === 'number');

function baseSafeRect(doc?: Document): { left: number; top: number; right: number; bottom: number } {
  const d = doc ?? (typeof document !== 'undefined' ? document : null);
  const win = d?.defaultView ?? (typeof window !== 'undefined' ? window : null);
  if (!d || !win) return { left: 0, top: 0, right: 0, bottom: 0 };
  const sh = (d.querySelector?.('[data-safe-work-rect]')) as ({ readonly safeWorkRect?: unknown } & Element) | null;
  const sw = sh?.safeWorkRect;
  const cr = isRectObj(sw) ? sw : (typeof sw === 'object' && sw !== null && isRectObj((sw as { value?: unknown }).value) ? (sw as { value: FocusRect }).value : null);
  if (cr) return { left: cr.left, top: cr.top, right: cr.left + Math.max(0, cr.width), bottom: cr.top + Math.max(0, cr.height) };
  const vv = win.visualViewport;
  const [vl, vt] = [vv?.offsetLeft ?? 0, vv?.offsetTop ?? 0];
  const [vr, vb] = [vl + (vv?.width ?? win.innerWidth), vt + (vv?.height ?? win.innerHeight)];
  const st = win.getComputedStyle?.(sh ?? d.documentElement);
  const pv = (k: string): number => { const x = st ? Number.parseFloat(st.getPropertyValue(`--imp-${k}`)) : 0; return Number.isFinite(x) && x > 0 ? x : 0; };
  const [rtl, rs, re] = [st?.direction === 'rtl', pv('reserve-start'), pv('reserve-end')];
  const left = vl + Math.max(rtl ? re : rs, pv('inset-left'));
  const top = vt + Math.max(pv('reserve-top'), pv('inset-top'));
  const kb = Math.max(0, pv('inset-kb') - Math.max(0, win.innerHeight - vb));
  return { left, top, right: Math.max(left, vr - Math.max(rtl ? rs : re, pv('inset-right'))), bottom: Math.max(top, vb - Math.max(pv('reserve-bottom'), pv('inset-bottom')) - kb) };
}

export function getSafeWorkRect(doc = typeof document !== 'undefined' ? document : undefined): FocusRect {
  let { left, top, right, bottom } = baseSafeRect(doc);
  for (const c of doc?.querySelectorAll<HTMLElement>('[data-focus-obstruction]') ?? []) {
    if (!isElementVisible(c)) continue;
    const r = c.getBoundingClientRect();
    if (r.width >= (right - left) * 0.5) { if (r.top <= top + 2) top = Math.max(top, r.bottom); else if (r.bottom >= bottom - 2) bottom = Math.min(bottom, r.top); }
    else if (r.height >= (bottom - top) * 0.5) { if (r.left <= left + 2) left = Math.max(left, r.right); else if (r.right >= right - 2) right = Math.min(right, r.left); }
  }
  return { left, top, right, bottom, width: Math.max(0, right - left), height: Math.max(0, bottom - top) };
}

export function ensureFocusVisible(el: HTMLElement): void {
  if (!isEl(el) || !el.isConnected) return;
  const doc = el.ownerDocument;
  const safe = getSafeWorkRect(doc);
  const r0 = el.getBoundingClientRect();
  if ((!r0.width && !r0.height) || safe.width <= 0 || safe.height <= 0) { el.scrollIntoView?.({ block: 'nearest', inline: 'nearest' }); return; }
  const shift = (a: number, b: number, lo: number, hi: number): number => (a < lo ? a - lo : b > hi ? Math.min(b - hi, a - lo) : 0);
  const win = doc.defaultView;
  for (let p = el.parentElement; p && p !== doc.body && p !== doc.documentElement; p = p.parentElement) {
    const cs = win?.getComputedStyle?.(p);
    const sx = p.scrollWidth > p.clientWidth && /auto|scroll|overlay/.test(cs?.overflowX ?? '');
    const sy = p.scrollHeight > p.clientHeight && /auto|scroll|overlay/.test(cs?.overflowY ?? '');
    if (!sx && !sy) continue;
    const pr = p.getBoundingClientRect();
    let [lo, hi] = [Math.max(pr.top, safe.top), Math.min(pr.bottom, safe.bottom)];
    const cand = !sy ? [] : p.children.length <= 32 ? [...p.children]
      : [...p.querySelectorAll(':scope>[data-sticky],:scope>thead,:scope>header,:scope>footer,:scope>[style*="sticky"]')];
    if (sy) {
      const anc: Element[] = [];
      for (let a = el.parentElement; a && a !== p; a = a.parentElement) anc.push(a);
      for (let i = anc.length - 1; i >= 0; i--) {
        for (const c of Array.from(anc[i]!.children)) if (c.hasAttribute('data-imp-sticky-head') && !cand.includes(c)) cand.push(c);
      }
    }
    const er = el.getBoundingClientRect();
    for (const ch of cand) {
      if (!ch.contains(el) && win?.getComputedStyle?.(ch)?.position === 'sticky') {
        const cr = ch.getBoundingClientRect();
        if (cr.top <= lo + 2 && cr.bottom < hi) {
          lo = cr.bottom > lo ? Math.max(lo, cr.bottom) : (er.top < lo && ch.hasAttribute('data-imp-sticky-head') ? lo + cr.height : lo);
        } else if (cr.bottom >= hi - 2 && cr.top > lo) hi = Math.min(hi, cr.top);
      }
    }
    if (sx) p.scrollLeft += shift(er.left, er.right, Math.max(pr.left, safe.left), Math.min(pr.right, safe.right));
    if (sy) p.scrollTop += shift(er.top, er.bottom, lo, hi);
  }
  const er = el.getBoundingClientRect();
  const [dx, dy] = [shift(er.left, er.right, safe.left, safe.right), shift(er.top, er.bottom, safe.top, safe.bottom)];
  if (dx || dy) win?.scrollBy?.(dx, dy);
}

export function resetFocusState(): void {
  scopes.length = 0;
  for (const [d, h] of escMap) d.removeEventListener('keydown', h, true);
  for (const el of inerted) { el.inert = false; el.removeAttribute('inert'); }
  for (const s of [escMap, inerted, typeaheads, regions, preemptors]) s.clear();
  owners = new WeakMap();
  clearTimeout(annT); annT = undefined; annAt = -1e9; annKey = ''; cwBusy = false;
}

const CMD_RE = /^[a-z][a-z0-9_-]*(\.[a-z][a-z0-9_-]*)+$/;
interface QueuedCmd { s: Element | null; c: unknown; g: AbortSignal; d: () => void; f: (() => void) | undefined; }
let cmdSink: ResponderCommandSink | null = null;
let cmdRt: unknown = null;
const cmdQ = new Set<QueuedCmd>();

export const getDefaultCommandRuntime = (): unknown => cmdRt;

export function setDefaultCommandSink(sink: ResponderCommandSink, runtime?: unknown): void {
  if (cmdSink || typeof sink !== 'function') throw new TypeError('Command sink sealed');
  cmdSink = sink; cmdRt = runtime ?? null;
  for (const q of [...cmdQ]) {
    q.g.removeEventListener('abort', q.d); cmdQ.delete(q);
    if (!q.g.aborted) { try { sink(q.s, q.c, q.g); } catch (e) { q.f?.(); globalThis.reportError?.(e); } }
  }
}

export function registerResponderCommand(
  s: Element | null, c: { readonly id: string; readonly description: string; readonly door: string; readonly confirm?: unknown },
  g: AbortSignal, onFail?: () => void,
): void {
  if (cmdSink) { cmdSink(s, c, g); return; }
  if (!CMD_RE.test(c.id) || c.description.length > 200 || /[\x00-\x1f\x7f]/.test(c.description) || (c.door === 'one-way' && typeof c.confirm !== 'function')) {
    throw new TypeError(`Bad command '${c.id}'`);
  }
  if (g.aborted) return;
  const q: QueuedCmd = { s, c, g, d: () => { cmdQ.delete(q); }, f: onFail };
  cmdQ.add(q); g.addEventListener('abort', q.d, { once: true });
}
