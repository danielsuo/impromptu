// Pure DOM hit-testing, scoped Select All & passive unoccupied-surface long-press helpers for message rows.
import { getActiveModalRoot, isEditableElement, isElementInert } from '../core/focus';
import { detectPlatform, eventToStroke } from '../core/key';

const DEFAULT_SURFACE_IGNORE_SELECTOR =
  'a[href],button,input,textarea,select,summary,label,[role="button"],[role="link"],' +
  '[contenteditable]:not([contenteditable="false"]),[data-action],' +
  'imp-button,imp-avatar,imp-badge,imp-chip,imp-code-block,imp-frame,imp-plot,' +
  'pre,code,kbd,samp,table,img,video,audio,picture,canvas,svg,iframe,' +
  '.imp-message-author,.imp-message-avatar,.imp-message-streaming,[data-part="author"],[data-part="avatar"],' +
  '[data-part="provenance"],[data-provenance],[data-slot="attachments"]>*,[data-embed]';
const DEFAULT_TEXT_PAD_X = 4;
const DEFAULT_TEXT_PAD_Y = 3;
const DEFAULT_SURFACE_DELAY_MS = 450;
const DEFAULT_SURFACE_SLOP_PX = 9;
const DEFAULT_CONTEXT_GUARD_MS = 300;
const DEFAULT_POST_SUPPRESS_MS = 650;

export interface UnoccupiedSurfaceOptions {
  /** Extra selector for distinct/interactive sub-elements that reject row-surface hits. */
  readonly ignoreSelector?: string;
  /** Selector for prose containers whose rendered text runs (`Range.getClientRects()`) reject hits. */
  readonly proseSelector?: string;
  /** Horizontal padding (px) around rendered text/child rects to absorb touch jitter. */
  readonly textPadX?: number;
  /** Vertical padding (px) around rendered text/child rects to absorb touch jitter. */
  readonly textPadY?: number;
}

export interface SurfaceLongPressEvent {
  readonly row: HTMLElement;
  readonly clientX: number;
  readonly clientY: number;
  readonly pointerType: 'touch' | 'pen';
}

export interface SurfaceLongPressOptions extends UnoccupiedSurfaceOptions {
  readonly signal: AbortSignal;
  /** Selector matching candidate row elements inside `host`. */
  readonly rowSelector: string;
  readonly canStart?: (row: HTMLElement, ev: PointerEvent) => boolean;
  /** Optional camelCase `dataset` key stamped `'true'` on the row while the gesture owns it. */
  readonly pressingDataKey?: string;
  readonly delayMs?: number;
  readonly moveSlopPx?: number;
  readonly contextMenuGuardMs?: number;
  readonly postSuppressMs?: number;
  readonly onLongPress: (ev: SurfaceLongPressEvent) => void;
}

export interface SurfaceLongPressHandle {
  clearClickSuppression(): void;
  cancel(): void;
}

function surfaceNowMs(): number {
  return typeof performance !== 'undefined' ? performance.now() : Date.now();
}

function asSurfaceElement(target: EventTarget | null): Element | null {
  const node = target as Node | null;
  if (!node) return null;
  if (node.nodeType === 1 || typeof (node as Element).closest === 'function') return node as Element;
  return node.parentElement ?? null;
}

function rectsContain(
  rects: ArrayLike<DOMRectReadOnly>,
  x: number,
  y: number,
  padX: number,
  padY: number,
): boolean {
  for (let i = 0; i < rects.length; i++) {
    const r = rects[i]!;
    if (
      r.width > 0 &&
      r.height > 0 &&
      x >= r.left - padX &&
      x <= r.right + padX &&
      y >= r.top - padY &&
      y <= r.bottom + padY
    ) {
      return true;
    }
  }
  return false;
}

function hitsProseContent(
  el: Element,
  x: number,
  y: number,
  range: Range,
  blockedSel: string,
  padX: number,
  padY: number,
): boolean {
  const children = el.childNodes;
  for (let i = 0; i < children.length; i++) {
    const node = children[i]!;
    if (node.nodeType === 3) {
      const value = node.nodeValue ?? '';
      const first = /\S/.exec(value);
      if (!first) continue;
      range.setStart(node, first.index);
      range.setEnd(node, value.trimEnd().length);
      if (rectsContain(range.getClientRects(), x, y, padX, padY)) return true;
    } else if (node.nodeType === 1) {
      const child = node as Element;
      if (
        rectsContain(child.getClientRects(), x, y, padX, padY) &&
        (child.matches(blockedSel) || hitsProseContent(child, x, y, range, blockedSel, padX, padY))
      ) {
        return true;
      }
    }
  }
  return false;
}

/**
 * Returns `true` when `(x, y)` lands on unoccupied message-row surface inside `root` rather
 * than interactive/distinct sub-elements or rendered prose text glyphs (so trailing
 * whitespace beside a short `<p>` or `<li>` line still counts as unoccupied surface).
 */
export function isUnoccupiedSurface(
  root: Element,
  target: EventTarget | null,
  x: number,
  y: number,
  opts?: UnoccupiedSurfaceOptions,
): boolean {
  const el = asSurfaceElement(target);
  if (!el || !root.contains(el) || !Number.isFinite(x) || !Number.isFinite(y)) return false;
  const blocked = opts?.ignoreSelector
    ? `${DEFAULT_SURFACE_IGNORE_SELECTOR},${opts.ignoreSelector}`
    : DEFAULT_SURFACE_IGNORE_SELECTOR;
  const hit = el.closest(blocked);
  if (hit && root.contains(hit)) return false;
  const proseSel = opts?.proseSelector ?? 'imp-markdown,.imp-message-body';
  const prose = el.closest(proseSel);
  if (!prose || !root.contains(prose)) return true;
  const doc = el.ownerDocument;
  if (typeof doc?.createRange !== 'function') return false;
  return !hitsProseContent(
    el,
    x,
    y,
    doc.createRange(),
    blocked,
    opts?.textPadX ?? DEFAULT_TEXT_PAD_X,
    opts?.textPadY ?? DEFAULT_TEXT_PAD_Y,
  );
}

/**
 * Delegated passive touch/pen long-press on unoccupied message-row surfaces. Leaves native
 * text selection and interactive sub-elements untouched, cancels on slop/scroll/multi-touch/
 * `pointercancel`/selection, and suppresses stray `selectstart`, `contextmenu`, and ghost
 * clicks strictly while an unoccupied-surface press owns the gesture.
 */
export function attachSurfaceLongPress(
  host: HTMLElement,
  opts: SurfaceLongPressOptions,
): SurfaceLongPressHandle {
  const { signal } = opts;
  const doc = host.ownerDocument;
  const win = doc.defaultView;
  const delayMs = Math.max(0, opts.delayMs ?? DEFAULT_SURFACE_DELAY_MS);
  const slopPx = opts.moveSlopPx ?? DEFAULT_SURFACE_SLOP_PX;
  const ctxGuardMs = opts.contextMenuGuardMs ?? DEFAULT_CONTEXT_GUARD_MS;
  const postSuppressMs = opts.postSuppressMs ?? DEFAULT_POST_SUPPRESS_MS;
  const pressingKey = opts.pressingDataKey;

  let timer: ReturnType<typeof setTimeout> | null = null;
  let trackCtrl: AbortController | null = null;
  let activeId: number | null = null;
  let activeRow: HTMLElement | null = null;
  let startX = 0;
  let startY = 0;
  let startedAt = 0;
  let fired = false;
  let ignoreEvent: Event | null = null;
  let suppressContextUntil = 0;
  let suppressClickUntil = 0;

  const hasTextSelection = (): boolean => {
    const sel = win?.getSelection?.();
    return Boolean(sel && !sel.isCollapsed && sel.toString().trim().length > 0);
  };

  const clearSelection = (): void => {
    const sel = win?.getSelection?.();
    if (!sel || sel.rangeCount <= 0) return;
    const inHost =
      !sel.anchorNode ||
      host.contains(sel.anchorNode) ||
      Boolean(sel.focusNode && host.contains(sel.focusNode));
    if (inHost) sel.removeAllRanges();
  };

  const armPostSuppress = (): void => {
    const until = surfaceNowMs() + postSuppressMs;
    suppressContextUntil = until;
    suppressClickUntil = until;
  };

  const cancel = (): void => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    if (activeRow) {
      if (pressingKey) delete activeRow.dataset[pressingKey];
      activeRow = null;
    }
    activeId = null;
    startedAt = 0;
    fired = false;
    if (trackCtrl !== null) {
      const ctrl = trackCtrl;
      trackCtrl = null;
      ctrl.abort();
    }
  };

  if (signal.aborted) {
    return { clearClickSuppression: () => undefined, cancel };
  }

  host.addEventListener(
    'pointerdown',
    (ev: PointerEvent) => {
      suppressClickUntil = 0;
      suppressContextUntil = 0;
      if (ev === ignoreEvent) {
        ignoreEvent = null;
        return;
      }
      ignoreEvent = null;
      if (ev.pointerType !== 'touch' && ev.pointerType !== 'pen') return;
      if (activeId !== null) {
        const stop = !fired || !ev.isPrimary;
        cancel();
        if (stop) return;
      }
      if (!ev.isPrimary || ev.button > 0) return;
      const target = asSurfaceElement(ev.target);
      const row = target?.closest<HTMLElement>(opts.rowSelector) ?? null;
      if (!target || !row || !host.contains(row)) return;
      if (opts.canStart && !opts.canStart(row, ev)) return;
      if (hasTextSelection() || !isUnoccupiedSurface(row, target, ev.clientX, ev.clientY, opts)) return;

      const pointerType = ev.pointerType;
      activeId = ev.pointerId;
      activeRow = row;
      startX = ev.clientX;
      startY = ev.clientY;
      startedAt = surfaceNowMs();
      fired = false;
      if (pressingKey) row.dataset[pressingKey] = 'true';

      const ctrl = (trackCtrl = new AbortController());
      const capPassive: AddEventListenerOptions = { capture: true, passive: true, signal: ctrl.signal };
      doc.addEventListener(
        'pointerdown',
        (raw: Event) => {
          if ((raw as PointerEvent).pointerId !== activeId) {
            if (!fired) ignoreEvent = raw;
            cancel();
          }
        },
        capPassive,
      );
      doc.addEventListener(
        'pointermove',
        (raw: Event) => {
          const move = raw as PointerEvent;
          if (timer !== null && move.pointerId === activeId && Math.hypot(move.clientX - startX, move.clientY - startY) > slopPx) {
            cancel();
          }
        },
        capPassive,
      );
      doc.addEventListener(
        'pointerup',
        (raw: Event) => {
          if ((raw as PointerEvent).pointerId === activeId) {
            if (fired) armPostSuppress();
            cancel();
          }
        },
        capPassive,
      );
      doc.addEventListener(
        'pointercancel',
        (raw: Event) => {
          if ((raw as PointerEvent).pointerId === activeId) {
            if (fired) armPostSuppress();
            cancel();
          }
        },
        capPassive,
      );
      doc.addEventListener(
        'touchstart',
        (raw: Event) => {
          const touches = (raw as TouchEvent).touches;
          if (touches && touches.length > 1) cancel();
        },
        capPassive,
      );
      doc.addEventListener('scroll', () => { if (timer !== null) cancel(); }, capPassive);
      doc.addEventListener(
        'selectionchange',
        () => {
          if (timer !== null && hasTextSelection()) cancel();
          else if (fired && hasTextSelection()) clearSelection();
        },
        { signal: ctrl.signal },
      );
      doc.addEventListener('visibilitychange', () => { if (doc.hidden) cancel(); }, { passive: true, signal: ctrl.signal });
      win?.addEventListener?.('blur', cancel, { passive: true, signal: ctrl.signal });

      const px = startX;
      const py = startY;
      timer = setTimeout(() => {
        timer = null;
        const pressed = activeRow;
        if (!pressed || !pressed.isConnected || signal.aborted || hasTextSelection()) {
          cancel();
          return;
        }
        fired = true;
        clearSelection();
        opts.onLongPress({ row: pressed, clientX: px, clientY: py, pointerType });
        armPostSuppress();
      }, delayMs);
    },
    { passive: true, signal },
  );

  host.addEventListener(
    'selectstart',
    (ev: Event) => {
      if (activeRow !== null || surfaceNowMs() < suppressContextUntil) ev.preventDefault();
    },
    { capture: true, signal },
  );

  host.addEventListener(
    'contextmenu',
    (ev: MouseEvent) => {
      const t = surfaceNowMs();
      const holding = activeRow !== null && (fired || (t - startedAt >= ctxGuardMs && !hasTextSelection()));
      if (t < suppressContextUntil || holding) {
        ev.preventDefault();
        ev.stopPropagation();
      }
    },
    { signal },
  );

  host.addEventListener(
    'click',
    (ev: MouseEvent) => {
      if (surfaceNowMs() < suppressClickUntil) {
        suppressClickUntil = 0;
        ev.preventDefault();
        ev.stopImmediatePropagation();
      }
    },
    { capture: true, signal },
  );

  signal.addEventListener('abort', cancel, { once: true });

  return {
    clearClickSuppression: () => { suppressClickUntil = 0; },
    cancel,
  };
}

const GENERIC_HUMAN_AUTHOR_RE = /^(?:human|owner|local|user|you)$/i;

/** Formats a message author handle for display, stripping principal prefixes and `@domain` suffixes. */
export function displayMessageAuthor(doc: Document, raw: string): string {
  const s = (typeof raw === 'string' ? raw : '').trim();
  if (!s || /\s/.test(s)) return s;
  const resolveFallback = (): string => {
    const metaUser = (doc.querySelector('meta[name="imp-user-name"]')?.getAttribute('content') ?? '')
      .trim().replace(/^@+/, '').split('@')[0]!.toLowerCase().replace(/[^a-z0-9._-]/g, '');
    return metaUser && !GENERIC_HUMAN_AUTHOR_RE.test(metaUser) ? metaUser : 'user';
  };
  if (s.includes(':')) {
    if (/^human:/i.test(s)) {
      const h = s.slice(6).trim().replace(/^@+/, '').split('@')[0]!.toLowerCase().replace(/[^a-z0-9._-]/g, '');
      return !h || GENERIC_HUMAN_AUTHOR_RE.test(h) ? resolveFallback() : h;
    }
    if (/^(?:agent|system|store):/i.test(s)) return s.replace(/^(?:agent|system|store):/i, '') || s;
  }
  if (s.includes('@')) {
    const h = s.replace(/^@+/, '').split('@')[0]!.toLowerCase().replace(/[^a-z0-9._-]/g, '');
    return h ? (GENERIC_HUMAN_AUTHOR_RE.test(h) ? resolveFallback() : h) : s;
  }
  return GENERIC_HUMAN_AUTHOR_RE.test(s) ? resolveFallback() : s;
}

const authorBoundSig = new WeakMap<HTMLElement, AbortSignal>();

function bindAuthorTrigger(btn: HTMLButtonElement, signal: AbortSignal, onActivate: () => void): void {
  if (authorBoundSig.get(btn) === signal) return;
  authorBoundSig.set(btn, signal);
  btn.addEventListener('click', (ev: MouseEvent) => {
    ev.stopPropagation();
    onActivate();
  }, { signal });
  btn.addEventListener('keydown', (ev: KeyboardEvent) => {
    if ((ev.key !== 'Enter' && ev.key !== ' ') || ev.metaKey || ev.ctrlKey || ev.altKey || ev.isComposing) return;
    ev.preventDefault();
    ev.stopPropagation();
    if (!ev.repeat) onActivate();
  }, { signal });
  btn.addEventListener('keyup', (ev: KeyboardEvent) => {
    if (ev.key !== 'Enter' && ev.key !== ' ') return;
    ev.preventDefault();
    ev.stopPropagation();
  }, { signal });
}

/**
 * Syncs opt-in interactive `<button>` semantics onto a message's avatar and author label
 * in place (zero DOM churn on steady-state updates; non-interactive when disabled or empty).
 */
export function syncMessageAuthor(
  host: HTMLElement,
  av: HTMLElement,
  authorEl: HTMLElement,
  author: string,
  interactive: boolean,
  signal: AbortSignal | null,
  onActivate: () => void,
): HTMLElement {
  const doc = host.ownerDocument;
  const label = author || 'Unknown';
  const active = interactive && Boolean(author);
  const aria = `View ${label} profile`;
  const isBtn = authorEl.tagName === 'BUTTON';
  let nextAuthor = authorEl;
  if (active !== isBtn) {
    nextAuthor = doc.createElement(active ? 'button' : 'span');
    nextAuthor.className = authorEl.className;
    nextAuthor.dataset['part'] = 'author';
    if (active) (nextAuthor as HTMLButtonElement).type = 'button';
    authorEl.parentNode?.replaceChild(nextAuthor, authorEl);
  }
  if (nextAuthor.textContent !== label) nextAuthor.textContent = label;
  if (active) {
    if (nextAuthor.getAttribute('aria-label') !== aria) nextAuthor.setAttribute('aria-label', aria);
    if (signal) bindAuthorTrigger(nextAuthor as HTMLButtonElement, signal, onActivate);
  }
  const parent = av.parentElement;
  const wrapped = parent !== null && parent !== host && parent.tagName === 'BUTTON' && parent.dataset['part'] === 'avatar-btn';
  if (active) {
    let wrap = wrapped ? (parent as HTMLButtonElement) : null;
    if (!wrap) {
      wrap = doc.createElement('button');
      wrap.type = 'button';
      wrap.dataset['impChrome'] = '';
      wrap.dataset['part'] = 'avatar-btn';
      host.insertBefore(wrap, av);
      wrap.appendChild(av);
    }
    if (wrap.getAttribute('aria-label') !== aria) wrap.setAttribute('aria-label', aria);
    if (av.getAttribute('aria-hidden') !== 'true') av.setAttribute('aria-hidden', 'true');
    if (signal) bindAuthorTrigger(wrap, signal, onActivate);
  } else if (wrapped && parent) {
    host.insertBefore(av, parent);
    parent.remove();
    av.removeAttribute('aria-hidden');
  }
  return nextAuthor;
}

const SELECT_SCOPE_SEL = 'imp-message,[data-imp-select-scope]';
const SKIP_BODY_SLOTS = new Set(['actions', 'attachments']);
const SKIP_TEXT_TAGS = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'TEXTAREA', 'INPUT', 'SELECT', 'OPTION', 'IFRAME', 'SVG']);
const SHIFT_NAV_KEYS = new Set(['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown']);

interface BodyBounds {
  readonly outer: Range;
  readonly first: Text;
  readonly firstIdx: number;
  readonly last: Text;
  readonly lastIdx: number;
}
interface RangeSnap { readonly sc: Node; readonly so: number; readonly ec: Node; readonly eo: number; }
interface ScopeEntry { readonly ac: AbortController; readonly signals: Set<AbortSignal>; }

const docSelectScopes = new WeakMap<Document, ScopeEntry>();
const getDocSelection = (doc: Document): Selection | null => doc.defaultView?.getSelection?.() ?? doc.getSelection?.() ?? null;
const inDoc = (doc: Document, n: Node): boolean => n === doc || (typeof doc.contains === 'function' ? doc.contains(n) : Boolean(n.isConnected));
const scopeOfNode = (node: EventTarget | Node | null): HTMLElement | null => asSurfaceElement(node)?.closest<HTMLElement>(SELECT_SCOPE_SEL) ?? null;

function isEditableTarget(node: EventTarget | Node | null): boolean {
  const el = asSurfaceElement(node);
  if (!el) return false;
  if (isEditableElement(el) || el.closest?.('imp-composer,imp-omnibox')) return true;
  const ce = el.closest?.('[contenteditable]')?.getAttribute('contenteditable');
  return ce === '' || ce === 'true' || ce === 'plaintext-only';
}

function scopeOfFocus(el: Element | null): HTMLElement | null {
  if (!el) return null;
  const direct = el.closest<HTMLElement>(SELECT_SCOPE_SEL);
  if (direct) return direct;
  if (!el.classList?.contains('imp-feed-item')) return null;
  const found = el.querySelectorAll<HTMLElement>(SELECT_SCOPE_SEL);
  return found.length === 1 ? found[0]! : null;
}

function isScopeUsable(scope: HTMLElement | null, doc: Document): scope is HTMLElement {
  if (!scope || !scope.isConnected || !inDoc(doc, scope) || isElementInert(scope)) return false;
  const modal = getActiveModalRoot(doc);
  return !modal || modal.contains(scope);
}

function selectionScope(sel: Selection): HTMLElement | null {
  const a = scopeOfNode(sel.anchorNode);
  return a && a === scopeOfNode(sel.focusNode) ? a : null;
}

function isAncestorSelectable(el: Element | null, win: Window | null): boolean {
  for (let cur = el; cur; cur = cur.parentElement) {
    const s = win?.getComputedStyle?.(cur);
    const us = s ? (s.userSelect || s.webkitUserSelect || 'auto') : 'auto';
    if (us !== 'auto') return us !== 'none';
  }
  return true;
}

function findEdgeText(node: Node, rev: boolean, parentSel: boolean, win: Window | null): Text | null {
  if (node.nodeType === 3) return parentSel && /\S/.test(node.nodeValue ?? '') ? (node as Text) : null;
  if (node.nodeType !== 1) return null;
  const el = node as HTMLElement;
  const tag = el.tagName.toUpperCase();
  if (SKIP_TEXT_TAGS.has(tag) || el.hidden || el.hasAttribute('hidden') || el.inert || el.hasAttribute('inert') || isEditableTarget(el)) return null;
  const s = win?.getComputedStyle?.(el);
  if (s && (s.display === 'none' || s.contentVisibility === 'hidden')) return null;
  // Do not prune user-select:none subtrees; descendants may opt back in with user-select:text.
  const us = s ? (s.userSelect || s.webkitUserSelect || 'auto') : 'auto';
  const sel = us === 'none' ? false : us === 'auto' ? parentSel : true;
  const vis = !s || (s.visibility !== 'hidden' && s.visibility !== 'collapse');
  const closedDetails = tag === 'DETAILS' && !el.hasAttribute('open');
  const kids = el.childNodes;
  for (let i = rev ? kids.length - 1 : 0; rev ? i >= 0 : i < kids.length; i += rev ? -1 : 1) {
    const ch = kids[i]!;
    if (closedDetails && (ch.nodeType !== 1 || (ch as Element).tagName !== 'SUMMARY')) continue;
    if (ch.nodeType === 3 && !vis) continue;
    const hit = findEdgeText(ch, rev, sel, win);
    if (hit) return hit;
  }
  return null;
}

function resolveBodyBounds(scope: HTMLElement): BodyBounds | null {
  const doc = scope.ownerDocument;
  if (!doc || typeof doc.createRange !== 'function') return null;
  const isMsg = scope.tagName === 'IMP-MESSAGE';
  const nodes: Node[] = [];
  if (isMsg) {
    for (let i = 0; i < scope.childNodes.length; i++) {
      const n = scope.childNodes[i]!;
      if (n.nodeType === 3) {
        if (/\S/.test(n.nodeValue ?? '')) nodes.push(n);
      } else if (n.nodeType === 1) {
        const el = n as HTMLElement;
        if (el.hidden || el.hasAttribute('hidden')) continue;
        if (el.hasAttribute('data-imp-chrome')) {
          if (el.dataset['part'] === 'markdown') nodes.push(el);
        } else if (!SKIP_BODY_SLOTS.has(el.dataset['slot'] ?? '')) {
          nodes.push(el);
        }
      }
    }
  } else {
    nodes.push(scope);
  }
  if (!nodes.length) return null;
  const win = doc.defaultView;
  const parentSel = isAncestorSelectable(isMsg ? scope : scope.parentElement, win);
  let first: Text | null = null;
  let last: Text | null = null;
  for (let i = 0; i < nodes.length && !first; i++) first = findEdgeText(nodes[i]!, false, parentSel, win);
  if (!first) return null;
  for (let i = nodes.length - 1; i >= 0 && !last; i--) last = findEdgeText(nodes[i]!, true, parentSel, win);
  if (!last) return null;
  const outer = doc.createRange();
  outer.setStartBefore(nodes[0]!);
  outer.setEndAfter(nodes[nodes.length - 1]!);
  return {
    outer,
    first,
    firstIdx: Math.max(0, (first.nodeValue ?? '').search(/\S/)),
    last,
    lastIdx: (last.nodeValue ?? '').trimEnd().length,
  };
}

function applyBounds(doc: Document, sel: Selection, b: BodyBounds): RangeSnap | null {
  const endLen = (b.last.nodeValue ?? '').length;
  if (typeof sel.setBaseAndExtent === 'function') {
    sel.setBaseAndExtent(b.first, 0, b.last, endLen);
  } else {
    const r = doc.createRange();
    r.setStart(b.first, 0);
    r.setEnd(b.last, endLen);
    sel.removeAllRanges();
    sel.addRange(r);
  }
  if (sel.rangeCount <= 0) return null;
  const cur = sel.getRangeAt(0);
  return { sc: cur.startContainer, so: cur.startOffset, ec: cur.endContainer, eo: cur.endOffset };
}

function coversDocEdges(doc: Document, r: Range): boolean {
  if (!doc.body) return false;
  const win = doc.defaultView;
  const first = findEdgeText(doc.body, false, true, win);
  const last = first ? findEdgeText(doc.body, true, true, win) : null;
  if (!first || !last) return false;
  const fi = Math.max(0, (first.nodeValue ?? '').search(/\S/));
  const li = (last.nodeValue ?? '').trimEnd().length;
  return r.comparePoint(first, fi) >= 0 && r.comparePoint(last, li) <= 0;
}

function escapesBothSides(doc: Document, el: HTMLElement, r: Range): boolean {
  const box = doc.createRange();
  box.setStartBefore(el);
  box.setEndAfter(el);
  return box.comparePoint(r.startContainer, r.startOffset) < 0 && box.comparePoint(r.endContainer, r.endOffset) > 0;
}

function isRangeInBody(scope: HTMLElement, r: Range): boolean {
  const b = resolveBodyBounds(scope);
  return Boolean(b && b.outer.comparePoint(r.startContainer, r.startOffset) >= 0 && b.outer.comparePoint(r.endContainer, r.endOffset) <= 0);
}

/** Selects strictly the rendered selectable body text of an `<imp-message>` or `[data-imp-select-scope]`. */
export function selectMessageBody(scope: HTMLElement): boolean {
  const doc = scope.ownerDocument;
  const sel = doc ? getDocSelection(doc) : null;
  const b = sel ? resolveBodyBounds(scope) : null;
  if (!doc || !sel || !b) return false;
  applyBounds(doc, sel, b);
  return true;
}

/**
 * Installs a ref-counted per-document Select All guard for `<imp-message>` and
 * `[data-imp-select-scope]` elements. Handles platform `Mod+A` and clamps native
 * desktop/mobile menu Select All (since `user-select: contain` lacks broad support).
 */
export function attachMessageSelectScope(doc: Document, signal: AbortSignal): void {
  if (!doc || !signal || signal.aborted || typeof doc.addEventListener !== 'function') return;
  let entry = docSelectScopes.get(doc);
  if (!entry) {
    const ac = new AbortController();
    const sig = ac.signal;
    entry = { ac, signals: new Set() };
    docSelectScopes.set(doc, entry);

    let lastScope: HTMLElement | null = isEditableTarget(doc.activeElement) ? null : scopeOfFocus(doc.activeElement);
    let prevInBody = false;
    let lastApplied: RangeSnap | null = null;
    let applying = false;
    let pointerDown = false;
    let mouseDown = false;
    let downX = 0;
    let downY = 0;
    let manualUntil = 0;

    const clampTo = (sel: Selection, scope: HTMLElement, b: BodyBounds): void => {
      applying = true;
      try { lastApplied = applyBounds(doc, sel, b); } finally { applying = false; }
      lastScope = scope;
      prevInBody = true;
    };

    const endPointer = (ev?: Event): void => {
      if (mouseDown && ev && ev.type === 'pointerup') {
        const pe = ev as PointerEvent;
        if (Math.hypot(pe.clientX - downX, pe.clientY - downY) > 4) manualUntil = surfaceNowMs() + 150;
      }
      pointerDown = false;
      mouseDown = false;
    };

    const capPassive: AddEventListenerOptions = { capture: true, passive: true, signal: sig };
    doc.addEventListener('pointerdown', (raw: Event) => {
      const ev = raw as PointerEvent;
      pointerDown = true;
      if (ev.pointerType === 'mouse' && ev.button === 0) {
        mouseDown = true;
        downX = ev.clientX;
        downY = ev.clientY;
      }
      if (isEditableTarget(ev.target)) { lastScope = null; prevInBody = false; return; }
      const next = scopeOfNode(ev.target);
      if (ev.shiftKey) {
        manualUntil = surfaceNowMs() + 300;
        if (next !== lastScope) { lastScope = null; prevInBody = false; }
        return;
      }
      if (next !== lastScope) { lastScope = next; prevInBody = false; }
    }, capPassive);
    doc.addEventListener('pointerup', endPointer, capPassive);
    doc.addEventListener('pointercancel', endPointer, capPassive);
    doc.addEventListener('contextmenu', endPointer, capPassive);
    doc.defaultView?.addEventListener?.('blur', endPointer, { passive: true, signal: sig });

    doc.addEventListener('focusin', (ev: Event) => {
      const el = asSurfaceElement(ev.target);
      if (isEditableTarget(el)) { lastScope = null; prevInBody = false; return; }
      const fs = scopeOfFocus(el);
      if (fs) {
        if (fs !== lastScope) { lastScope = fs; prevInBody = false; }
      } else if (!(pointerDown && lastScope && el?.contains(lastScope))) {
        lastScope = null;
        prevInBody = false;
      }
    }, capPassive);

    doc.addEventListener('keydown', (raw: Event) => {
      const ev = raw as KeyboardEvent;
      if (ev.shiftKey && SHIFT_NAV_KEYS.has(ev.key)) { manualUntil = surfaceNowMs() + 300; return; }
      if (ev.defaultPrevented) return;
      const plat = detectPlatform();
      if (eventToStroke(ev, plat) !== (plat === 'mac' ? 'Meta+a' : 'Ctrl+a')) return;
      const ae = doc.activeElement;
      if (isEditableTarget(ev.target) || isEditableTarget(ae)) return;
      const sel = getDocSelection(doc);
      if (!sel) return;
      const hasSel = sel.rangeCount > 0;
      if (hasSel && isEditableTarget(sel.anchorNode) && isEditableTarget(sel.focusNode)) return;
      const focusScope = scopeOfFocus(ae);
      const selScope = hasSel ? selectionScope(sel) : null;
      if (hasSel && !sel.isCollapsed && !selScope && (!focusScope || lastScope !== focusScope)) return;
      const cand = (selScope && lastScope === selScope ? selScope : null)
        ?? focusScope
        ?? (selScope && (!ae || ae.contains(selScope)) ? selScope : null);
      if (!isScopeUsable(cand, doc)) return;
      const b = resolveBodyBounds(cand);
      if (!b) return;
      ev.preventDefault();
      clampTo(sel, cand, b);
    }, { signal: sig });

    doc.addEventListener('selectionchange', () => {
      if (applying) return;
      const sel = getDocSelection(doc);
      const ae = doc.activeElement;
      if (!sel || sel.rangeCount <= 0) {
        lastApplied = null;
        lastScope = isEditableTarget(ae) ? null : scopeOfFocus(ae);
        prevInBody = false;
        return;
      }
      if (isEditableTarget(ae) || (isEditableTarget(sel.anchorNode) && isEditableTarget(sel.focusNode))) {
        lastApplied = null;
        lastScope = null;
        prevInBody = false;
        return;
      }
      const r = sel.getRangeAt(0);
      if (!inDoc(doc, r.startContainer) || !inDoc(doc, r.endContainer)) return;
      if (lastApplied && r.startContainer === lastApplied.sc && r.startOffset === lastApplied.so && r.endContainer === lastApplied.ec && r.endOffset === lastApplied.eo) return;
      lastApplied = null;

      const selScope = selectionScope(sel);
      if (sel.isCollapsed) {
        lastScope = selScope;
        prevInBody = Boolean(selScope && isRangeInBody(selScope, r));
        return;
      }
      const cand = isScopeUsable(lastScope, doc) ? lastScope : null;
      if (cand && !mouseDown && surfaceNowMs() >= manualUntil) {
        const b = resolveBodyBounds(cand);
        if (b) {
          const before = b.outer.comparePoint(r.startContainer, r.startOffset) < 0;
          const after = b.outer.comparePoint(r.endContainer, r.endOffset) > 0;
          if (!before && !after) { lastScope = cand; prevInBody = true; return; }
          if (r.comparePoint(b.first, b.firstIdx) >= 0 && r.comparePoint(b.last, b.lastIdx) <= 0) {
            const bothOutside = prevInBody ? before && after : escapesBothSides(doc, cand, r);
            if (bothOutside || coversDocEdges(doc, r)) { clampTo(sel, cand, b); return; }
          }
        }
      }
      lastScope = selScope;
      prevInBody = Boolean(selScope && isRangeInBody(selScope, r));
    }, { passive: true, signal: sig });
  }

  if (entry.signals.has(signal)) return;
  const active = entry;
  active.signals.add(signal);
  signal.addEventListener('abort', () => {
    active.signals.delete(signal);
    if (active.signals.size === 0) {
      docSelectScopes.delete(doc);
      active.ac.abort();
    }
  }, { once: true });
}
