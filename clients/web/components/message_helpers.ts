// Pure DOM hit-testing, scoped Select All & passive unoccupied-surface long-press helpers for message rows.
import { getActiveModalRoot, hasOpenOverlay, isEditableElement, isElementInert } from '../core/focus';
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
const NON_HUMAN_AUTHOR_PFX_RE = /^(?:agent|system|store|role|node):/i;
const PROFILE_BLOB_MARKER = '/api/v1/blobs/';
const PROFILE_BLOB_HEX_RE = /^[0-9a-f]{64}$/i;
const PROFILE_PATH_SEG_RE = /^[A-Za-z0-9._-]+$/;
const MAX_PROFILE_AVATAR_LEN = 256;

/** Editable display profile projected from a canonical `human:<id>` actor node. */
export interface AuthorProfile {
  readonly displayName?: string;
  readonly handle?: string;
  readonly title?: string;
  readonly bio?: string;
  readonly avatar?: string;
  readonly version?: number;
}

/** Minimal actor-node shape accepted by {@link syncDocumentAuthorProfiles}. */
export interface AuthorProfileNodeLike {
  readonly id: string;
  readonly tags?: readonly string[];
  readonly body?: Readonly<Record<string, unknown>>;
  readonly version?: number;
  readonly deleted?: boolean;
}

interface AuthorOverride {
  readonly profile: AuthorProfile | null;
  readonly minVersion: number;
}

interface DocAuthorState {
  base: Map<string, AuthorProfile>;
  overrides: Map<string, AuthorOverride>;
  ownerAlias: string;
  sig: string;
  listeners: Set<() => void>;
}

const docAuthors = new WeakMap<Document, DocAuthorState>();

const cleanAuthorHandle = (v: string): string =>
  v.trim().replace(/^@+/, '').split('@')[0]!.toLowerCase().replace(/[^a-z0-9._-]/g, '');

const trimOpt = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');

/** Returns `true` iff `raw` is a same-origin Store blob path matching CSP `img-src 'self'`. */
export function isSafeProfileAvatarPath(raw: string): boolean {
  if (typeof raw !== 'string' || !raw || raw.length > MAX_PROFILE_AVATAR_LEN || raw !== raw.trim()) return false;
  const idx = raw.lastIndexOf(PROFILE_BLOB_MARKER);
  if (idx < 0) return false;
  const digest = raw.slice(idx + PROFILE_BLOB_MARKER.length);
  if (!PROFILE_BLOB_HEX_RE.test(digest)) return false;
  const prefix = raw.slice(0, idx);
  if (!prefix) return true;
  if (!prefix.startsWith('/')) return false;
  const segs = prefix.slice(1).split('/');
  return segs.length >= 2
    && segs[segs.length - 2] === 'stores'
    && segs.every((seg) => seg !== '.' && seg !== '..' && PROFILE_PATH_SEG_RE.test(seg));
}

function getDocAuthorState(doc: Document): DocAuthorState {
  let st = docAuthors.get(doc);
  if (!st) {
    st = { base: new Map(), overrides: new Map(), ownerAlias: '', sig: '', listeners: new Set() };
    docAuthors.set(doc, st);
  }
  return st;
}

function encodeProfile(p: AuthorProfile | null | undefined): string {
  if (!p) return '';
  return `${p.displayName ?? ''}\x01${p.handle ?? ''}\x01${p.title ?? ''}\x01${p.bio ?? ''}\x01${p.avatar ?? ''}\x01${p.version ?? ''}`;
}

function flushDocAuthors(st: DocAuthorState): void {
  const keys = new Set<string>([...st.base.keys(), ...st.overrides.keys()]);
  const parts: string[] = [st.ownerAlias];
  for (const k of Array.from(keys).sort()) {
    const eff = st.overrides.has(k) ? st.overrides.get(k)!.profile : st.base.get(k);
    if (eff) parts.push(`${k}\x02${encodeProfile(eff)}`);
  }
  const nextSig = parts.join('\x03');
  if (nextSig === st.sig) return;
  st.sig = nextSig;
  for (const fn of Array.from(st.listeners)) fn();
}

/**
 * Syncs the Document-scoped human author profile map from live `actor` nodes.
 * `ownerAlias` binds a non-generic viewer handle (e.g. `[ui].user_name`) to `human:owner`
 * only on solo Stores or when the authenticated principal is `human:owner`.
 */
export function syncDocumentAuthorProfiles(
  doc: Document,
  nodes: readonly AuthorProfileNodeLike[],
  ownerAlias = '',
): void {
  const next = new Map<string, AuthorProfile>();
  const seenVersions = new Map<string, number>();
  for (const n of nodes) {
    if (!n || n.deleted || typeof n.id !== 'string' || !n.id.startsWith('human:')) continue;
    if (n.tags && (n.tags.includes('message') || n.tags.includes('task') || n.tags.includes('goal'))) continue;
    const key = cleanAuthorHandle(n.id.slice(6));
    if (!key) continue;
    const ver = typeof n.version === 'number' && Number.isSafeInteger(n.version) && n.version > 0 ? n.version : 0;
    if (ver > 0) seenVersions.set(key, Math.max(seenVersions.get(key) ?? 0, ver));
    const b = n.body;
    if (!b || typeof b !== 'object') continue;
    const displayName = trimOpt(b['display_name']);
    const handle = trimOpt(b['handle']);
    const title = trimOpt(b['title']);
    const bio = trimOpt(b['bio']);
    const rawAv = trimOpt(b['avatar']);
    const avatar = rawAv && isSafeProfileAvatarPath(rawAv) ? rawAv : '';
    if (!displayName && !handle && !title && !bio && !avatar) continue;
    next.set(key, {
      ...(displayName ? { displayName } : {}),
      ...(handle ? { handle } : {}),
      ...(title ? { title } : {}),
      ...(bio ? { bio } : {}),
      ...(avatar ? { avatar } : {}),
      ...(ver > 0 ? { version: ver } : {}),
    });
  }
  const cleanAlias = cleanAuthorHandle(ownerAlias);
  const effAlias = cleanAlias && !GENERIC_HUMAN_AUTHOR_RE.test(cleanAlias) ? cleanAlias : '';
  const prev = docAuthors.get(doc);
  if (!prev && next.size === 0 && !effAlias) return;
  const st = prev ?? getDocAuthorState(doc);
  st.base = next;
  st.ownerAlias = effAlias;
  for (const [k, ov] of Array.from(st.overrides.entries())) {
    const sv = seenVersions.get(k);
    if (sv !== undefined && sv >= ov.minVersion) st.overrides.delete(k);
  }
  flushDocAuthors(st);
}

/**
 * Applies or clears a `0 ms` optimistic human profile override on `doc`.
 * Pass `undefined` to remove the override (rollback), or `null` to optimistically clear it.
 */
export function setDocumentAuthorProfileOverride(
  doc: Document,
  principal: string,
  profile: AuthorProfile | null | undefined,
  minVersion = Number.POSITIVE_INFINITY,
  ownerAlias?: string,
): void {
  const raw = typeof principal === 'string' ? principal.trim() : '';
  if (!raw || NON_HUMAN_AUTHOR_PFX_RE.test(raw)) return;
  const key = cleanAuthorHandle(raw.replace(/^human:/i, ''));
  if (!key) return;
  const st = getDocAuthorState(doc);
  if (profile === undefined) st.overrides.delete(key);
  else st.overrides.set(key, { profile, minVersion });
  if (ownerAlias !== undefined && key === 'owner') {
    const ca = cleanAuthorHandle(ownerAlias);
    st.ownerAlias = ca && !GENERIC_HUMAN_AUTHOR_RE.test(ca) ? ca : '';
  }
  flushDocAuthors(st);
}

/** Clears all Document-scoped human author profiles and optimistic overrides (e.g. on sign-out). */
export function clearDocumentAuthorProfiles(doc: Document): void {
  const st = docAuthors.get(doc);
  if (!st) return;
  st.base.clear();
  st.overrides.clear();
  st.ownerAlias = '';
  flushDocAuthors(st);
}

/** Subscribes `fn` to Document-scoped human author profile changes until `signal` aborts. */
export function watchDocumentAuthorProfiles(doc: Document, fn: () => void, signal: AbortSignal): void {
  if (signal.aborted) return;
  const st = getDocAuthorState(doc);
  st.listeners.add(fn);
  signal.addEventListener('abort', () => { st.listeners.delete(fn); }, { once: true });
}

function readViewerFallbackHandle(doc: Document): string {
  const u = cleanAuthorHandle(doc.querySelector('meta[name="imp-user-name"]')?.getAttribute('content') ?? '');
  return u && !GENERIC_HUMAN_AUTHOR_RE.test(u) ? u : 'user';
}

/** Resolves the active human {@link AuthorProfile} for `raw`, returning `null` for non-human authors. */
export function resolveMessageAuthorProfile(doc: Document, raw: string, nonHuman = false): AuthorProfile | null {
  if (nonHuman) return null;
  const st = docAuthors.get(doc);
  if (!st || (st.base.size === 0 && st.overrides.size === 0)) return null;
  const s = (typeof raw === 'string' ? raw : '').trim();
  if (!s || /\s/.test(s) || NON_HUMAN_AUTHOR_PFX_RE.test(s)) return null;
  const bare = /^human:/i.test(s) ? s.slice(6) : s;
  if (bare.includes(':')) return null;
  const h = cleanAuthorHandle(bare);
  if (!h) return null;
  const lookup = (k: string): AuthorProfile | null =>
    st.overrides.has(k) ? st.overrides.get(k)!.profile : (st.base.get(k) ?? null);
  if (GENERIC_HUMAN_AUTHOR_RE.test(h)) {
    if (h === 'owner') return lookup('owner');
    const fb = readViewerFallbackHandle(doc);
    if (fb !== 'user') {
      const hit = lookup(fb);
      if (hit !== null || st.overrides.has(fb)) return hit;
    }
    return fb === 'user' || Boolean(st.ownerAlias) ? lookup('owner') : null;
  }
  const direct = lookup(h);
  if (direct !== null || st.overrides.has(h)) return direct;
  if (st.ownerAlias && h === st.ownerAlias) return lookup('owner');
  return null;
}

/** Formats a message author handle for display, stripping principal prefixes and `@domain` suffixes. */
export function displayMessageAuthor(doc: Document, raw: string, nonHuman = false): string {
  const s = (typeof raw === 'string' ? raw : '').trim();
  if (!s || /\s/.test(s)) return s;
  const prof = resolveMessageAuthorProfile(doc, s, nonHuman);
  if (prof?.displayName) return prof.displayName;
  if (s.includes(':')) {
    if (/^human:/i.test(s)) {
      const h = cleanAuthorHandle(s.slice(6));
      return !h || GENERIC_HUMAN_AUTHOR_RE.test(h) ? readViewerFallbackHandle(doc) : h;
    }
    if (/^(?:agent|system|store):/i.test(s)) return s.replace(/^(?:agent|system|store):/i, '') || s;
  }
  if (s.includes('@')) {
    const h = cleanAuthorHandle(s);
    return h ? (GENERIC_HUMAN_AUTHOR_RE.test(h) ? readViewerFallbackHandle(doc) : h) : s;
  }
  return GENERIC_HUMAN_AUTHOR_RE.test(s) ? readViewerFallbackHandle(doc) : s;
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
const SELECT_ROW_SEL = '.imp-feed-item,[data-imp-select-row],article';
const SELECT_SURFACE_SEL = 'imp-feed,[data-imp-select-surface]';
const SELECT_CONTAINER_SEL =
  `${SELECT_SURFACE_SEL},imp-pane,[data-pane-id],imp-split,.imp-wb-page-split,[data-slot="main"],main,imp-shell`;
const SELECT_ACTIVE_SEL = `${SELECT_SCOPE_SEL},${SELECT_SURFACE_SEL}`;
const SHARED_OVERLAY_SEL =
  'dialog[open],imp-dialog[open],imp-drawer[open]:not([pin="docked"]),imp-sheet[open],imp-popover[open]';
const DIALOG_OVERLAY_SEL = `${SHARED_OVERLAY_SEL},[role="dialog"],[role="alertdialog"]`;
const OPEN_OVERLAY_SEL =
  `${SHARED_OVERLAY_SEL},imp-confirm-gate[open],imp-menu[open],imp-select[open],imp-tooltip[open],` +
  'imp-omnibox[open],imp-omnibox[data-page-search],imp-omnibox [data-part="input"][aria-expanded="true"]';
const SKIP_TEXT_RE = /^(?:SCRIPT|STYLE|NOSCRIPT|TEMPLATE|TEXTAREA|INPUT|SELECT|OPTION|IFRAME|SVG|CANVAS|AUDIO|VIDEO|OBJECT)$/;
const SHIFT_NAV_RE = /^(?:Arrow(?:Left|Right|Up|Down)|Home|End|Page(?:Up|Down))$/;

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
const rowKeyOf = (el: HTMLElement | null): string => el?.dataset['key'] ?? el?.dataset['messageId'] ?? '';
const isSkipBodySlot = (el: HTMLElement): boolean => el.dataset['slot'] === 'actions' || el.dataset['slot'] === 'attachments';
const isHiddenVis = (v: string | undefined): boolean => v === 'hidden' || v === 'collapse';
const isDispNone = (s: CSSStyleDeclaration | null | undefined): boolean =>
  Boolean(s && (s.display === 'none' || s.contentVisibility === 'hidden'));

function findSingleScope(row: Element | null): HTMLElement | null {
  if (!row || typeof row.querySelectorAll !== 'function') return null;
  const found = row.querySelectorAll<HTMLElement>(SELECT_SCOPE_SEL);
  return found.length === 1 ? found[0]! : null;
}

function scopeOfElement(el: Element | null): HTMLElement | null {
  if (!el) return null;
  return el.closest?.<HTMLElement>(SELECT_SCOPE_SEL)
    ?? findSingleScope(el.classList?.contains('imp-feed-item') ? el : (el.closest?.<HTMLElement>(SELECT_ROW_SEL) ?? null));
}

const scopeOfNode = (node: EventTarget | Node | null): HTMLElement | null => scopeOfElement(asSurfaceElement(node));

function isEditableTarget(node: EventTarget | Node | null): boolean {
  const el = asSurfaceElement(node);
  if (!el) return false;
  if (isEditableElement(el)) return true;
  const ce = el.closest?.('[contenteditable]')?.getAttribute('contenteditable');
  return ce === '' || ce === 'true' || ce === 'plaintext-only';
}

function isElementInactive(el: Element, tag = el.tagName.toUpperCase()): boolean {
  const h = el as HTMLElement;
  if (
    h.hidden || el.hasAttribute('hidden') || h.inert || el.hasAttribute('inert')
    || el.getAttribute('data-pane-inactive') === 'true'
    || (tag !== 'IMP-SPLIT' && el.getAttribute('data-detail-hidden') === 'true')
    || (tag === 'DIALOG' && !el.hasAttribute('open'))
  ) return true;
  if (!el.hasAttribute('popover')) return false;
  try { return !el.matches(':popover-open'); } catch { return false; }
}

function isScopeUsable(scope: HTMLElement | null, doc: Document): scope is HTMLElement {
  if (!scope || !scope.isConnected || !inDoc(doc, scope)) return false;
  const modal = getActiveModalRoot(doc);
  if (modal && !modal.contains(scope)) return false;
  const win = doc.defaultView;
  for (let cur: Element | null = scope; cur && cur !== doc.documentElement; cur = cur.parentElement) {
    if (isElementInactive(cur)) return false;
    const s = win?.getComputedStyle?.(cur);
    if (isDispNone(s) || isHiddenVis(s?.visibility)) return false;
  }
  return true;
}

function selectionScope(sel: Selection): HTMLElement | null {
  const a = scopeOfNode(sel.anchorNode);
  return a && a === scopeOfNode(sel.focusNode) ? a : null;
}

function ancestorFlags(el: Element | null, win: Window | null): [boolean, boolean] {
  let sel: boolean | null = null;
  let vis = true;
  for (let cur = el; cur; cur = cur.parentElement) {
    const s = win?.getComputedStyle?.(cur);
    if (!s) continue;
    if (sel === null) {
      const us = s.userSelect || s.webkitUserSelect || 'auto';
      if (us !== 'auto') sel = us !== 'none';
    }
    if (isHiddenVis(s.visibility)) vis = false;
  }
  return [sel ?? true, vis];
}

function safeComparePoint(r: Range, n: Node, off: number): number {
  try { return r.comparePoint(n, off); } catch { return Number.NaN; }
}

function findEdgeText(
  node: Node,
  rev: boolean,
  parentSel: boolean,
  parentVis: boolean,
  win: Window | null,
  inBody: boolean,
): Text | null {
  if (node.nodeType === 3) return parentSel && parentVis && /\S/.test(node.nodeValue ?? '') ? (node as Text) : null;
  if (node.nodeType !== 1) return null;
  const el = node as HTMLElement;
  const tag = el.tagName.toUpperCase();
  if (SKIP_TEXT_RE.test(tag) || isElementInactive(el, tag) || isEditableTarget(el)) return null;
  if (inBody) {
    if (
      el.hasAttribute('data-embed')
      || (el.hasAttribute('data-imp-chrome') && el.dataset['part'] !== 'markdown')
      || isSkipBodySlot(el)
      || (el.dataset['part'] === 'header' && el.parentElement?.tagName === 'IMP-CODE-BLOCK')
    ) return null;
  } else if (
    tag === 'IMP-OMNIBOX'
    || tag === 'IMP-COMPOSER'
    || el.hasAttribute('popover')
    || el.hasAttribute('data-focus-live')
    || el.hasAttribute('data-imp-toast-region')
    || el.getAttribute('aria-hidden') === 'true'
    || el.dataset['part'] === 'skip-link'
  ) {
    return null;
  }
  const s = win?.getComputedStyle?.(el);
  if (isDispNone(s) || (!inBody && s?.clipPath?.includes('inset(50%'))) return null;
  // Do not prune user-select:none subtrees; descendants may opt back in with user-select:text.
  const us = s ? (s.userSelect || s.webkitUserSelect || 'auto') : 'auto';
  const sel = us === 'none' ? false : us === 'auto' ? parentSel : true;
  const vis = s?.visibility ? !isHiddenVis(s.visibility) : parentVis;
  const closedDetails = tag === 'DETAILS' && !el.hasAttribute('open');
  const kids = el.childNodes;
  for (let i = rev ? kids.length - 1 : 0; rev ? i >= 0 : i < kids.length; i += rev ? -1 : 1) {
    const ch = kids[i]!;
    if (closedDetails && (ch.nodeType !== 1 || (ch as Element).tagName !== 'SUMMARY')) continue;
    if (ch.nodeType === 3 && !vis) continue;
    const hit = findEdgeText(ch, rev, sel, vis, win, inBody);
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
    for (const n of scope.childNodes) {
      if (n.nodeType === 3) {
        if (/\S/.test(n.nodeValue ?? '')) nodes.push(n);
      } else if (n.nodeType === 1) {
        const el = n as HTMLElement;
        if (el.hidden || el.hasAttribute('hidden')) continue;
        if (el.hasAttribute('data-imp-chrome')) {
          if (el.dataset['part'] === 'markdown') nodes.push(el);
        } else if (!isSkipBodySlot(el)) {
          nodes.push(el);
        }
      }
    }
  } else {
    nodes.push(scope);
  }
  if (!nodes.length) return null;
  const win = doc.defaultView;
  const [parentSel, parentVis] = ancestorFlags(isMsg ? scope : scope.parentElement, win);
  let first: Text | null = null;
  let last: Text | null = null;
  for (let i = 0; i < nodes.length && !first; i++) first = findEdgeText(nodes[i]!, false, parentSel, parentVis, win, true);
  if (!first) return null;
  for (let i = nodes.length - 1; i >= 0 && !last; i--) last = findEdgeText(nodes[i]!, true, parentSel, parentVis, win, true);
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

function coversContainerEdges(root: Element | null, r: Range, exclude?: BodyBounds): boolean {
  if (!root) return false;
  const win = root.ownerDocument?.defaultView ?? null;
  const [parentSel, parentVis] = ancestorFlags(root.parentElement, win);
  const first = findEdgeText(root, false, parentSel, parentVis, win, false);
  const last = first ? findEdgeText(root, true, parentSel, parentVis, win, false) : null;
  if (!first || !last || (exclude && first === exclude.first && last === exclude.last)) return false;
  return safeComparePoint(r, first, Math.max(0, (first.nodeValue ?? '').search(/\S/))) === 0
    && safeComparePoint(r, last, (last.nodeValue ?? '').trimEnd().length) === 0;
}

function coversAnyScopeContainer(doc: Document, cand: HTMLElement, r: Range, b: BodyBounds): boolean {
  for (let cur = cand.parentElement; cur && cur !== doc.body; cur = cur.parentElement) {
    if (cur.matches?.(SELECT_CONTAINER_SEL) && coversContainerEdges(cur, r, b)) return true;
  }
  return coversContainerEdges(doc.body, r);
}

function isRangeInBody(scope: HTMLElement, r: Range): boolean {
  const b = resolveBodyBounds(scope);
  return Boolean(
    b
    && safeComparePoint(b.outer, r.startContainer, r.startOffset) >= 0
    && safeComparePoint(b.outer, r.endContainer, r.endOffset) <= 0,
  );
}

function hasActiveMessageSurface(doc: Document, ae: Element | null, target: EventTarget | Node | null): boolean {
  const ov = ae?.closest?.<HTMLElement>(DIALOG_OVERLAY_SEL)
    ?? asSurfaceElement(target)?.closest?.<HTMLElement>(DIALOG_OVERLAY_SEL)
    ?? null;
  const root = ov ?? getActiveModalRoot(doc) ?? doc.body;
  if (!root || typeof root.querySelectorAll !== 'function') return false;
  for (const n of root.querySelectorAll<HTMLElement>(SELECT_ACTIVE_SEL)) {
    if (isScopeUsable(n, doc)) return true;
  }
  return false;
}

function hasBlockingEscapeOverlay(doc: Document): boolean {
  if (hasOpenOverlay(doc)) return true;
  if (typeof doc.querySelector !== 'function') return false;
  try { return Boolean(doc.querySelector(OPEN_OVERLAY_SEL)); } catch { return false; }
}

function isModA(ev: KeyboardEvent): boolean {
  const mac = detectPlatform() === 'mac';
  return eventToStroke(ev, mac ? 'mac' : 'other') === (mac ? 'Meta+a' : 'Ctrl+a')
    || (!ev.isComposing && ev.keyCode !== 229 && !ev.altKey && !ev.shiftKey
      && ev.code === 'KeyA' && !/^[a-z]$/i.test(ev.key ?? '')
      && (mac ? ev.metaKey && !ev.ctrlKey : ev.ctrlKey && !ev.metaKey));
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

    let lastScope: HTMLElement | null = null;
    let lastRow: HTMLElement | null = null;
    let lastKey = '';
    let lastFeed: HTMLElement | null = null;
    let lastApplied: RangeSnap | null = null;
    let applying = false;
    let pointerDown = false;
    let mouseDown = false;
    let downX = 0;
    let downY = 0;
    let downSelScope: HTMLElement | null = null;
    let downTargetScope: HTMLElement | null = null;
    let manualUntil = 0;

    const usable = (s: HTMLElement | null): HTMLElement | null => (isScopeUsable(s, doc) ? s : null);
    const setLastScope = (scope: HTMLElement | null): void => {
      lastScope = scope;
      const row = scope?.closest?.<HTMLElement>(SELECT_ROW_SEL) ?? null;
      lastRow = row;
      lastKey = scope ? (rowKeyOf(row) || scope.dataset['key'] || '') : '';
      lastFeed = scope?.closest?.<HTMLElement>('imp-feed') ?? null;
    };

    if (!isEditableTarget(doc.activeElement)) setLastScope(scopeOfElement(doc.activeElement));

    const resolveActiveLastScope = (): HTMLElement | null => {
      if (isScopeUsable(lastScope, doc)) return lastScope;
      let rebuilt: HTMLElement | null = null;
      if (lastRow?.isConnected && inDoc(doc, lastRow) && !isElementInert(lastRow) && (!lastKey || rowKeyOf(lastRow) === lastKey)) {
        rebuilt = usable(findSingleScope(lastRow));
      }
      if (!rebuilt && lastKey && isScopeUsable(lastFeed, doc) && typeof lastFeed.querySelectorAll === 'function') {
        for (const row of lastFeed.querySelectorAll<HTMLElement>('[data-key],[data-message-id]')) {
          if (rowKeyOf(row) === lastKey && (rebuilt = usable(findSingleScope(row)))) break;
        }
      }
      if (rebuilt) setLastScope(rebuilt);
      return rebuilt;
    };

    const clearSelection = (sel: Selection): void => {
      applying = true;
      try { sel.removeAllRanges(); } finally { applying = false; }
      lastApplied = null;
    };

    const clampTo = (sel: Selection, scope: HTMLElement, b: BodyBounds): void => {
      applying = true;
      try { lastApplied = applyBounds(doc, sel, b); } finally { applying = false; }
      setLastScope(scope);
    };

    const endPointer = (ev?: Event): void => {
      if (ev?.type === 'pointerup') {
        const pe = ev as PointerEvent;
        const dist = Math.hypot(pe.clientX - downX, pe.clientY - downY);
        if (mouseDown && dist > 4) manualUntil = surfaceNowMs() + 150;
        // Tap/click outside an active message selection (e.g. user-select:none chrome or empty surface) clears selection cleanly.
        if (downSelScope && downTargetScope !== downSelScope && dist <= 6 && !pe.shiftKey && pe.button <= 0 && !isEditableTarget(pe.target)) {
          const sel = getDocSelection(doc);
          if (sel && !sel.isCollapsed && selectionScope(sel) === downSelScope) clearSelection(sel);
        }
      }
      pointerDown = mouseDown = false;
      downSelScope = downTargetScope = null;
    };

    const on = (type: string, fn: (ev: Event) => void, opts: AddEventListenerOptions): void => {
      doc.addEventListener(type, fn, opts);
    };
    const capPassive: AddEventListenerOptions = { capture: true, passive: true, signal: sig };
    const cap: AddEventListenerOptions = { capture: true, signal: sig };

    on('pointerdown', (raw) => {
      const ev = raw as PointerEvent;
      pointerDown = true;
      downX = ev.clientX;
      downY = ev.clientY;
      if (ev.pointerType === 'mouse' && ev.button === 0) mouseDown = true;
      const sel = getDocSelection(doc);
      downSelScope = sel && !sel.isCollapsed ? selectionScope(sel) : null;
      if (isEditableTarget(ev.target)) { downTargetScope = null; setLastScope(null); return; }
      const next = scopeOfNode(ev.target);
      downTargetScope = next;
      if (ev.shiftKey) {
        manualUntil = surfaceNowMs() + 300;
        if (next !== lastScope) setLastScope(null);
        return;
      }
      if (next !== lastScope) { lastApplied = null; setLastScope(next); }
    }, capPassive);
    on('pointerup', endPointer, capPassive);
    on('pointercancel', endPointer, capPassive);
    on('contextmenu', (raw) => {
      if (!isEditableTarget(raw.target)) {
        const next = scopeOfNode(raw.target);
        if (next && next !== lastScope) { lastApplied = null; setLastScope(next); }
      }
      endPointer(raw);
    }, capPassive);
    doc.defaultView?.addEventListener?.('blur', endPointer, { passive: true, signal: sig });

    on('focusin', (ev) => {
      const el = asSurfaceElement(ev.target);
      if (isEditableTarget(el)) { setLastScope(null); return; }
      const fs = scopeOfElement(el);
      if (fs) { if (fs !== lastScope) setLastScope(fs); return; }
      const active = resolveActiveLastScope();
      if (!(active && el && (el === doc.body || el === doc.documentElement || el.contains(active)))) setLastScope(null);
    }, capPassive);

    // Clear active message selection on plain Escape before view/thread Escape handlers unwind panes.
    on('keydown', (raw) => {
      const ev = raw as KeyboardEvent;
      if (ev.key !== 'Escape' || ev.defaultPrevented || ev.isComposing || ev.keyCode === 229 || ev.ctrlKey || ev.metaKey || ev.altKey || ev.shiftKey) return;
      const ae = doc.activeElement;
      if (isEditableTarget(ev.target) || isEditableTarget(ae) || hasBlockingEscapeOverlay(doc)) return;
      const sel = getDocSelection(doc);
      if (!sel || sel.rangeCount <= 0 || sel.isCollapsed) return;
      const selSc = selectionScope(sel);
      const active = selSc ?? resolveActiveLastScope();
      if (!active || (!selSc && !isRangeInBody(active, sel.getRangeAt(0)))) return;
      ev.preventDefault();
      ev.stopPropagation();
      clearSelection(sel);
    }, cap);

    const handleSelectAll = (ev: Event): void => {
      const ae = doc.activeElement;
      if (isEditableTarget(ev.target) || isEditableTarget(ae)) return;
      const sel = getDocSelection(doc);
      if (!sel) return;
      const hasSel = sel.rangeCount > 0;
      if (hasSel && isEditableTarget(sel.anchorNode) && isEditableTarget(sel.focusNode)) return;

      const focusScope = usable(scopeOfElement(ae));
      const selScope = hasSel ? usable(selectionScope(sel)) : null;
      const activeLast = resolveActiveLastScope();
      const loose = !ae || ae === doc.body || ae === doc.documentElement || Boolean(ae.closest?.(SELECT_CONTAINER_SEL));
      const ok = (s: HTMLElement | null): HTMLElement | null => (s && (loose || ae!.contains(s)) ? s : null);
      const cand = (selScope && activeLast === selScope ? selScope : null) ?? focusScope ?? ok(selScope) ?? ok(activeLast);

      // Never allow Select All to select an entire Chat/Thread/message view or page chrome when no message is targeted.
      const hasSurf = !cand && hasActiveMessageSurface(doc, ae, ev.target);
      if (!cand && !hasSurf) return;
      ev.preventDefault();
      const target = cand ?? (hasSel && !sel.isCollapsed ? usable(scopeOfNode(sel.anchorNode)) : null);
      const b = target ? resolveBodyBounds(target) : null;
      if (target && b) clampTo(sel, target, b);
      else if (hasSel && (!cand || !sel.isCollapsed)) clearSelection(sel);
    };

    // Intercept native document-level Select All (Edit -> Select All, context menu, execCommand('selectAll'),
    // and OS touch-callout Select All) before Chromium collapses/expands across unfocused contenteditable inputs.
    on('selectstart', (ev) => {
      if (applying || ev.defaultPrevented || pointerDown || mouseDown || surfaceNowMs() < manualUntil) return;
      if (ev.target === doc.body || ev.target === doc.documentElement) handleSelectAll(ev);
    }, cap);

    on('keydown', (raw) => {
      const ev = raw as KeyboardEvent;
      if (ev.shiftKey && SHIFT_NAV_RE.test(ev.key)) { manualUntil = surfaceNowMs() + 300; return; }
      if (!ev.defaultPrevented && isModA(ev)) handleSelectAll(ev);
    }, { signal: sig });

    on('selectionchange', () => {
      if (applying) return;
      const sel = getDocSelection(doc);
      const ae = doc.activeElement;
      if (!sel || sel.rangeCount <= 0) {
        lastApplied = null;
        if (isEditableTarget(ae)) setLastScope(null);
        else {
          const fs = scopeOfElement(ae);
          if (fs) setLastScope(fs);
          else if (!resolveActiveLastScope()) setLastScope(null);
        }
        return;
      }
      if (isEditableTarget(ae) || (isEditableTarget(sel.anchorNode) && isEditableTarget(sel.focusNode))) {
        lastApplied = null;
        setLastScope(null);
        return;
      }
      const r = sel.getRangeAt(0);
      if (!inDoc(doc, r.startContainer) || !inDoc(doc, r.endContainer)) return;
      if (
        lastApplied
        && r.startContainer === lastApplied.sc && r.startOffset === lastApplied.so
        && r.endContainer === lastApplied.ec && r.endOffset === lastApplied.eo
      ) return;
      lastApplied = null;

      const selScope = selectionScope(sel);
      if (sel.isCollapsed) {
        if (selScope || !pointerDown) setLastScope(selScope);
        return;
      }

      const cand = usable(resolveActiveLastScope() ?? scopeOfElement(ae));
      if (!mouseDown && surfaceNowMs() >= manualUntil) {
        if (cand) {
          const b = resolveBodyBounds(cand);
          if (b) {
            const before = safeComparePoint(b.outer, r.startContainer, r.startOffset) < 0;
            const after = safeComparePoint(b.outer, r.endContainer, r.endOffset) > 0;
            if (!before && !after) { setLastScope(cand); return; }
            if (
              safeComparePoint(r, b.first, b.firstIdx) === 0
              && safeComparePoint(r, b.last, b.lastIdx) === 0
              && ((before && after) || coversAnyScopeContainer(doc, cand, r, b))
            ) {
              clampTo(sel, cand, b);
              return;
            }
          } else if (coversContainerEdges(doc.body, r)) {
            clearSelection(sel);
            return;
          }
        } else if (hasActiveMessageSurface(doc, ae, r.startContainer)) {
          const c = asSurfaceElement(r.startContainer)?.closest?.<HTMLElement>(SELECT_CONTAINER_SEL) ?? null;
          if (coversContainerEdges(doc.body, r) || coversContainerEdges(c, r)) {
            clearSelection(sel);
            return;
          }
        }
      }
      setLastScope(selScope);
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

/** Disjoint per-item attention bucket in strict priority order: `waiting > mention > unread`. */
export type AttentionBucket = 'waiting' | 'mention' | 'unread';

export interface AttentionSigilSpec {
  readonly bucket: AttentionBucket;
  readonly icon: 'hourglass' | 'at-sign' | 'mail';
  readonly tone: 'warn' | 'accent';
  readonly variant: 'soft' | 'solid';
}

export const ATTENTION_SIGIL_SIZE = '12' as const;

/** Canonical 3-sigil visual metadata ordered by priority (`waiting > mention > unread`). */
export const ATTENTION_SIGILS = Object.freeze({
  waiting: Object.freeze({ bucket: 'waiting', icon: 'hourglass', tone: 'warn', variant: 'soft' } as const),
  mention: Object.freeze({ bucket: 'mention', icon: 'at-sign', tone: 'warn', variant: 'solid' } as const),
  unread: Object.freeze({ bucket: 'unread', icon: 'mail', tone: 'accent', variant: 'soft' } as const),
});

export const ATTENTION_SIGIL_ORDER: readonly AttentionSigilSpec[] = Object.freeze([
  ATTENTION_SIGILS.waiting,
  ATTENTION_SIGILS.mention,
  ATTENTION_SIGILS.unread,
]);

/** Classifies one item into at most one disjoint bucket: `waiting > mention > unread`. */
export function classifyAttentionBucket(
  waiting: boolean,
  unread: boolean,
  mention: boolean,
): AttentionBucket | null {
  if (waiting) return 'waiting';
  if (!unread) return null;
  return mention ? 'mention' : 'unread';
}

/** Syncs an `<imp-badge>`'s `[<imp-icon>, <span>]` (or plain-text) children in place (`preserveDom`). */
export function syncIconCountBadge(
  badge: HTMLElement | undefined | null,
  text: string,
  iconName?: string,
  opts?: { readonly dir?: 'ltr'; readonly onCreateIcon?: () => void; readonly doc?: Document },
): boolean {
  if (!badge) return false;
  const kids = badge.children;
  let changed = false;
  if (iconName) {
    let ic = kids[0] as HTMLElement | undefined;
    let cnt = kids[1] as HTMLElement | undefined;
    if (!ic || ic.tagName !== 'IMP-ICON' || !cnt || cnt.tagName !== 'SPAN' || kids.length !== 2) {
      if (!text) {
        if (kids.length > 0) { badge.replaceChildren(); changed = true; }
        if (badge.textContent !== '') { badge.textContent = ''; changed = true; }
        return changed;
      }
      opts?.onCreateIcon?.();
      const doc = opts?.doc ?? badge.ownerDocument;
      ic = doc.createElement('imp-icon');
      ic.setAttribute('name', iconName);
      ic.setAttribute('size', ATTENTION_SIGIL_SIZE);
      ic.setAttribute('aria-hidden', 'true');
      cnt = doc.createElement('span');
      badge.replaceChildren(ic, cnt);
      changed = true;
    } else if (ic.getAttribute('name') !== iconName) {
      ic.setAttribute('name', iconName);
      changed = true;
    }
    if (opts?.dir && badge.getAttribute('dir') !== opts.dir) {
      badge.setAttribute('dir', opts.dir);
      changed = true;
    }
    if (cnt.textContent !== text) { cnt.textContent = text; changed = true; }
    return changed;
  }
  if (kids.length > 0) { badge.replaceChildren(); changed = true; }
  if (badge.textContent !== text) { badge.textContent = text; changed = true; }
  return changed;
}

type AttentionBadgeEl = HTMLElement & { tone?: string; variant?: string; size?: string };
type CountSidecars = [Map<string, number> | undefined, Map<string, number> | undefined, Map<string, number> | undefined];

const LTR_SIGIL_OPTS = Object.freeze({ dir: 'ltr' as const });
const EMPTY_COUNT_MAP: ReadonlyMap<string, number> = new Map();
const countSidecars = new WeakMap<ReadonlyMap<string, number>, CountSidecars>();
const mentionCompanions = new WeakMap<HTMLElement, AttentionBadgeEl>();
const waitingCompanions = new WeakMap<HTMLElement, AttentionBadgeEl>();

/** Clamps a raw numeric count to a non-negative integer bounded by `max`. */
export function clampAttentionCount(raw: number | undefined, max = Infinity): number {
  if (typeof raw !== 'number' || !Number.isFinite(raw) || raw < 1 || max <= 0) return 0;
  return Math.min(max, Math.floor(raw));
}

/** Formats a compact capped badge count (`''` when `< 1`, `'99+'` above 99). */
export function capAttentionCount(count: number): string {
  const n = clampAttentionCount(count);
  return n <= 0 ? '' : n > 99 ? '99+' : String(n);
}

/** Formats accessible copy for disjoint waiting, unread mentions, and other unread counts. */
export function formatAttentionSummary(unread: number, mentions = 0, waiting = 0): string {
  const w = clampAttentionCount(waiting);
  const u = clampAttentionCount(unread);
  const m = clampAttentionCount(mentions, u);
  const other = u - m;
  const parts: string[] = [];
  if (w > 0) parts.push(`${w} waiting on you`);
  if (m > 0) parts.push(`${m} unread ${m === 1 ? 'mention' : 'mentions'}`);
  if (other > 0) parts.push(m > 0 ? `${other} other unread` : `${other} unread`);
  return parts.join(', ');
}

/** Returns `true` when two string-keyed count maps hold identical entries. */
export function sameCountMap(a: ReadonlyMap<string, number>, b: ReadonlyMap<string, number>): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const [k, v] of a) if (b.get(k) !== v) return false;
  return true;
}

/** Returns `true` when two string ID sets contain identical entries. */
export function sameIdSet(a: ReadonlySet<string>, b: ReadonlySet<string>): boolean {
  if (a === b) return true;
  if (a.size !== b.size) return false;
  for (const id of a) if (!b.has(id)) return false;
  return true;
}

/** Adds `delta` to a paired attention sidecar slot (`0` mention, `1` waiting, `2` waiting-unread). */
export function addAttentionSidecar(counts: Map<string, number>, slot: 0 | 1 | 2, key: string, delta: number): void {
  if (delta <= 0) return;
  let row = countSidecars.get(counts);
  if (!row) { row = [undefined, undefined, undefined]; countSidecars.set(counts, row); }
  const m = (row[slot] ??= new Map());
  m.set(key, (m.get(key) ?? 0) + delta);
}

/** Reads a paired attention sidecar slot (`0` mention requires non-empty `counts`). */
export function getAttentionSidecar(counts: ReadonlyMap<string, number> | null | undefined, slot: 0 | 1 | 2): ReadonlyMap<string, number> {
  if (!counts || (slot === 0 && counts.size === 0)) return EMPTY_COUNT_MAP;
  return countSidecars.get(counts)?.[slot] ?? EMPTY_COUNT_MAP;
}

/** Returns total genuinely unread count (primary count plus waiting-unread slot `2`) for `key`. */
export function getRawAttentionCount(counts: ReadonlyMap<string, number> | null | undefined, key: string): number {
  return counts ? (counts.get(key) ?? 0) + (countSidecars.get(counts)?.[2]?.get(key) ?? 0) : 0;
}

/** Returns `true` when `counts` or either of its waiting sidecar slots (`1`, `2`) is non-empty. */
export function hasAttentionCountData(counts: ReadonlyMap<string, number>): boolean {
  if (counts.size > 0) return true;
  const row = countSidecars.get(counts);
  return Boolean(row?.[1]?.size || row?.[2]?.size);
}

/** Returns `true` when primary counts, mention slot, and waiting-unread slot all match. */
export function sameAttentionCounts(a: ReadonlyMap<string, number>, b: ReadonlyMap<string, number>): boolean {
  return sameCountMap(a, b)
    && sameCountMap(getAttentionSidecar(a, 0), getAttentionSidecar(b, 0))
    && sameCountMap(getAttentionSidecar(a, 2), getAttentionSidecar(b, 2));
}

/** Sets or clears a boolean `'true'` dataset flag, returning whether it changed. */
export function setDataFlag(el: HTMLElement, key: string, on: boolean): boolean {
  if (on) {
    if (el.dataset[key] === 'true') return false;
    el.dataset[key] = 'true';
    return true;
  }
  if (!(key in el.dataset)) return false;
  delete el.dataset[key];
  return true;
}

/** Creates a compact `size="sm"` `<imp-badge>` element with explicit tone, variant, and `data-part`. */
export function makeSmallBadge(
  doc: Document,
  cls: string,
  part: string,
  tone: string,
  variant: string,
  ariaHidden: boolean,
): HTMLElement {
  const b = doc.createElement('imp-badge') as AttentionBadgeEl;
  b.className = cls;
  b.tone = tone;
  b.variant = variant;
  b.size = 'sm';
  b.dataset['part'] = part;
  if (ariaHidden) b.setAttribute('aria-hidden', 'true');
  return b;
}

/** Inserts or repositions `el` strictly before `before` inside `parent` (`preserveDom`). */
export function placeElementBefore(parent: HTMLElement, el: HTMLElement, before: Element | null): boolean {
  if ((el.parentElement ?? el.parentNode) === parent) {
    if (!before || !parent.children || typeof parent.insertBefore !== 'function') return false;
    const beforeIdx = Array.prototype.indexOf.call(parent.children, before);
    if (beforeIdx < 0 || Array.prototype.indexOf.call(parent.children, el) < beforeIdx) return false;
    parent.insertBefore(el, before);
    return true;
  }
  if (before && typeof parent.insertBefore === 'function') parent.insertBefore(el, before);
  else parent.appendChild(el);
  return true;
}

/** Syncs a compact `<imp-badge>`'s icon+count content, `hidden` state, and optional `aria-label`. */
export function syncAttentionBadge(badge: HTMLElement | null, text: string, aria?: string, iconName?: string): boolean {
  if (!badge) return false;
  let changed = syncIconCountBadge(badge, text, iconName, iconName ? LTR_SIGIL_OPTS : undefined);
  if (text) {
    if (aria !== undefined && badge.getAttribute('aria-label') !== aria) {
      badge.setAttribute('aria-label', aria);
      changed = true;
    }
    if (badge.hidden) { badge.hidden = false; changed = true; }
  } else {
    if (!badge.hidden) { badge.hidden = true; changed = true; }
    if (aria !== undefined && badge.getAttribute('aria-label') !== null) {
      badge.removeAttribute('aria-label');
      changed = true;
    }
  }
  return changed;
}

function ensureCompanion(
  map: WeakMap<HTMLElement, AttentionBadgeEl>,
  key: HTMLElement,
  parent: HTMLElement | null,
  before: Element | null,
  need: boolean,
  cls: string,
  part: string,
  spec: AttentionSigilSpec,
  ariaHidden: boolean,
): AttentionBadgeEl | null {
  let b = map.get(key) ?? null;
  if (need && !b && parent && key.ownerDocument) {
    b = makeSmallBadge(key.ownerDocument, cls, part, spec.tone, spec.variant, ariaHidden) as AttentionBadgeEl;
    map.set(key, b);
  }
  if (b && parent) placeElementBefore(parent, b, before);
  return b;
}

/** Syncs `[waiting, mention, unread]` companion badges anchored before an existing `unreadBadge`. */
export function syncAttentionPair(
  key: HTMLElement,
  parent: HTMLElement | null,
  unreadBadge: HTMLElement,
  clsPrefix: string,
  partPrefix: string,
  waitingPart: string,
  texts: readonly [string, string, string],
  ariaHidden: boolean,
  arias?: readonly [string, string, string],
  muted?: boolean,
): void {
  const { waiting: ws, mention: ms, unread: us } = ATTENTION_SIGILS;
  const mBadge = ensureCompanion(mentionCompanions, key, parent, unreadBadge, Boolean(texts[1]), `${clsPrefix}-mention`, `${partPrefix}-mention`, ms, ariaHidden);
  const wBadge = ensureCompanion(waitingCompanions, key, parent, mBadge ?? unreadBadge, Boolean(texts[0]), `${clsPrefix}-waiting`, waitingPart, ws, ariaHidden);
  syncAttentionBadge(wBadge, texts[0], arias?.[0], ws.icon);
  if (muted !== undefined) {
    if (mBadge) { mBadge.tone = ms.tone; mBadge.variant = muted ? 'soft' : ms.variant; }
    const ub = unreadBadge as AttentionBadgeEl;
    ub.tone = muted ? 'neutral' : us.tone;
    ub.variant = us.variant;
  }
  syncAttentionBadge(mBadge, texts[1], arias?.[1], ms.icon);
  syncAttentionBadge(unreadBadge, texts[2], arias?.[2], us.icon);
}

/** Syncs a `[waiting, mention, unread, count]` pill's dataset, flags, badges, and a11y copy in place. */
export function syncAttentionBar(
  row: HTMLElement,
  bar: HTMLElement,
  countSpan: HTMLElement | null,
  clsPrefix: string,
  partPrefix: string,
  counts: readonly [number, number, number, number],
  countLabel: string,
  texts: readonly [string, string, string],
  ariaLabel: string,
  title: string,
): boolean {
  let changed = false;
  const setNum = (k: string, v: number): void => {
    const s = String(v);
    if (bar.dataset[k] !== s) { bar.dataset[k] = s; changed = true; }
  };
  const [count, waiting, unread, mentions] = counts;
  setNum('replyCount', count);
  setNum('waitingCount', waiting);
  setNum('unreadCount', unread);
  setNum('mentionCount', mentions);
  for (const [k, on] of [['hasWait', waiting > 0], ['hasUnread', unread > 0], ['hasMention', mentions > 0]] as const) {
    changed = setDataFlag(row, k, on) || changed;
    changed = setDataFlag(bar, k, on) || changed;
  }
  if (countSpan) {
    if (countSpan.textContent !== countLabel) { countSpan.textContent = countLabel; changed = true; }
    const hide = count === 0;
    if (Boolean(countSpan.hidden) !== hide) { countSpan.hidden = hide; changed = true; }
  }
  let anchor: Element | null = countSpan;
  for (let i = ATTENTION_SIGIL_ORDER.length - 1; i >= 0; i--) {
    const spec = ATTENTION_SIGIL_ORDER[i]!;
    const cls = `${clsPrefix}-${spec.bucket}`;
    const txt = texts[i]!;
    let b = bar.querySelector<HTMLElement>(`:scope > .${cls}`);
    if (txt && !b) b = makeSmallBadge(bar.ownerDocument, cls, `${partPrefix}-${spec.bucket}`, spec.tone, spec.variant, true);
    if (b) {
      changed = placeElementBefore(bar, b, anchor) || changed;
      anchor = b;
      changed = syncAttentionBadge(b, txt, undefined, spec.icon) || changed;
    }
  }
  if (bar.getAttribute('aria-label') !== ariaLabel) { bar.setAttribute('aria-label', ariaLabel); changed = true; }
  if (title) {
    if (bar.title !== title) { bar.title = title; changed = true; }
  } else if (bar.title || bar.hasAttribute('title')) {
    bar.title = '';
    bar.removeAttribute('title');
    changed = true;
  }
  return changed;
}
