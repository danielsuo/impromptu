// Document-wide LRU pool for sandboxed chat `<imp-frame>` embeds across split `swarm.feed` + `swarm.thread`.
// Caps concurrent live iframes/MessageChannels to `MAX_LIVE_CHAT_EMBED_FRAMES`, preserving measured heights
// across eviction and supporting explicit click/keyboard activation with zero module-scope DOM access.

import type {ImpButton} from '@imp/components/button.js';
import type {FrameHostBridge, ImpFrame} from '@imp/components/frame.js';
import {DEFAULT_FRAME_CAPABILITIES} from '@imp/components/frame.js';
import type {IconName, ImpIcon} from '@imp/components/icon.js';
import {type IdleDeadlineLike, type Queue, createQueue} from '@imp/core/queue.js';
import {type ReadonlySignal, computed, effect, untrack} from '@imp/core/reactive.js';
import type {WidgetContext} from '@imp/core/widgets.js';

import {
  type SwarmCachePartition,
  type SwarmOfflineCacheLike,
  cacheMatchesStore,
  formatSwarmPartitionKey,
  getSharedOfflineCache,
  getSwarmWipeEpoch,
  isSwarmAuthBlocked,
  registerEmbedPoolApi,
  resolveSwarmPartition,
  watchSwarmCacheScope,
} from './channel_mute.js';
import {MAIN_CHANNEL} from './channels.js';
import type {GraphMessage} from './graph.js';
import {
  DEFAULT_HISTORY_PAGE_SIZE,
  type HistoryPager,
  type HistoryScope,
  type SwarmHistoryApiClient,
  historyScopeKey,
  shouldAutoFetchHistory,
} from './history.js';
import {
  SWARM_PREFETCH_DWELL_MS,
  SWARM_PREFETCH_FRESH_MS,
  SWARM_PREFETCH_IDLE_TOP_N,
  SWARM_PREFETCH_MAX_CONCURRENCY,
  SWARM_PREFETCH_NAV_YIELD_MS,
  type SwarmPrefetchDwellSource,
  clearHydratedThreads,
  peekWarmThread,
  pickTopUnreadThreads,
  recordHydratedThread,
  recordWarmThread,
  resolveThreadPrefetchTarget,
  retainWarmThreadLru,
  warmThreadLruSize,
} from './mentions.js';
import {
  buildSandboxFramePayload,
  MAX_INLINE_FRAME_PX,
  MIN_INLINE_FRAME_PX,
} from './tokens.js';

/** Document-wide live `<imp-frame>` ceiling across split `swarm.feed` + `swarm.thread`. */
export const MAX_LIVE_CHAT_EMBED_FRAMES = 8;

const DEFAULT_EMBED_PX = 160;
const EMBED_BORDER_PX = 2;
const MAX_EMBED_HEIGHT_CACHE = 256;
const SCROLL_OVERFLOW_RE = /^(?:auto|scroll|overlay)$/;
const THREAD_CONTEXT_EVENT = 'swarm:thread-context';

/** Supported sandboxed HTML embed tag kinds rendered inside chat messages and `aux://` overlays. */
export type EmbedKind = 'html-inline' | 'html-widget';

/** Escape or global-shortcut chord forwarded out of a sandboxed `<imp-frame>` to the host shell. */
export interface FrameChordDetail {
  readonly chord: 'Mod+Shift+p' | 'Mod+Shift+f' | 'Escape';
  readonly frame: ImpFrame;
  readonly event?: Event;
}

/** Host callbacks, optional bridge, and lifecycle abort signal wired into each embed frame. */
export interface EmbedFrameHooks {
  readonly onFrameChord: (detail: FrameChordDetail) => void;
  readonly frameBridge?: FrameHostBridge;
  readonly signal: AbortSignal;
}

interface IoBucket {
  readonly io: IntersectionObserver;
  readonly root: Element | null;
  refs: number;
}

interface EmbedSlot {
  readonly el: HTMLDivElement;
  readonly key: string;
  readonly ordinal: number;
  readonly kind: EmbedKind;
  readonly html: string;
  readonly title: string;
  readonly hooks: EmbedFrameHooks;
  readonly maxHeight: number;
  readonly order: number;
  frame: ImpFrame | null;
  innerPx: number;
  outerPx: number;
  measured: boolean;
  hovered: boolean;
  pin: number;
  pinFresh: boolean;
  seen: boolean;
  probes: number;
  ioBucket: IoBucket | null;
}

interface EmbedCandidate {
  readonly slot: EmbedSlot;
  readonly prot: boolean;
  readonly live: boolean;
  readonly tier: number;
  readonly dist: number;
  readonly band: number;
  readonly inThread: boolean;
}

interface EmbedPool {
  readonly heights: Map<string, readonly [number, number]>;
  add(slot: EmbedSlot): void;
  activate(slot: EmbedSlot, focus: boolean): void;
  schedule(): void;
}

const chatEmbedPools = new WeakMap<Document, EmbedPool>();
let embedOrderSeq = 0;

function clampEmbedPx(v: number, maxPx: number): number {
  return Math.max(MIN_INLINE_FRAME_PX, Math.min(Math.max(MIN_INLINE_FRAME_PX, maxPx), Math.round(v)));
}

function hashEmbedHtml(s: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 0x01000193);
  return `${s.length.toString(36)}_${(h >>> 0).toString(36)}`;
}

function makeEmbedIcon(doc: Document, name: IconName): ImpIcon {
  const ic = doc.createElement('imp-icon') as ImpIcon;
  ic.setAttribute('name', name);
  ic.setAttribute('aria-hidden', 'true');
  ic.className = 'swarm-embed-icon';
  return ic;
}

function findEmbedScroller(el: HTMLElement, doc: Document): Element | null {
  const imp = el.closest?.('imp-scroll');
  if (imp) return imp;
  const css = doc.defaultView?.getComputedStyle;
  if (typeof css !== 'function') return null;
  for (let p = el.parentElement; p && p !== doc.body && p !== doc.documentElement; p = p.parentElement) {
    const st = css(p);
    if (SCROLL_OVERFLOW_RE.test(st.overflowY) || SCROLL_OVERFLOW_RE.test(st.overflowX)) return p;
  }
  return null;
}

function findEmbedListRoot(el: HTMLElement): Element | null {
  return el.closest?.('.imp-feed-list') ?? el.closest?.('.swarm-entry')?.parentElement ?? el.parentElement;
}

function isEmbedProtected(slot: EmbedSlot, doc: Document, visible: boolean): boolean {
  const f = slot.frame;
  if (!f || !slot.el.isConnected) return false;
  const ae = doc.activeElement;
  if (ae && (ae === f || ae === slot.el || slot.el.contains?.(ae))) return true;
  if (!visible) return false;
  if (slot.hovered) return true;
  try { return Boolean(f.matches?.(':hover')); } catch { return false; }
}

function measureEmbed(
  slot: EmbedSlot,
  doc: Document,
  sc: Element | null,
): readonly [visible: boolean, dist: number, band: number, inThread: boolean] | null {
  if (slot.el.closest?.('[hidden]')) return null;
  const inThread = Boolean(slot.el.closest?.('.swarm-thread'));
  if (typeof slot.el.getBoundingClientRect !== 'function') return [true, 0, 0, inThread];
  const r = slot.el.getBoundingClientRect();
  if (r.width <= 0 && r.height <= 0) return null;
  const win = doc.defaultView;
  const winH = win?.innerHeight ?? 0;
  const winW = win?.innerWidth ?? 0;
  let top = 0;
  let bottom = winH;
  let left = 0;
  let right = winW;
  if (sc && typeof sc.getBoundingClientRect === 'function') {
    const sr = sc.getBoundingClientRect();
    if (sr.height <= 0 || sr.width <= 0) return null;
    top = winH > 0 ? Math.max(0, sr.top) : sr.top;
    bottom = winH > 0 ? Math.min(winH, sr.bottom) : sr.bottom;
    left = winW > 0 ? Math.max(0, sr.left) : sr.left;
    right = winW > 0 ? Math.min(winW, sr.right) : sr.right;
  } else if (winH <= 0 && winW <= 0) {
    return [true, 0, 0, inThread];
  }
  if (bottom <= top || right <= left) return null;
  const dy = r.bottom <= top ? top - r.bottom : (r.top >= bottom ? r.top - bottom : 0);
  const dx = r.right <= left ? left - r.right : (r.left >= right ? r.left - right : 0);
  const visible = r.bottom > top && r.top < bottom && r.right > left && r.left < right;
  const band = Math.floor(Math.abs((r.top + r.bottom) - (top + bottom)) / 32);
  return [visible, Math.round(dy + dx), band, inThread];
}

function compareCandidates(a: EmbedCandidate, b: EmbedCandidate): number {
  if (a.prot !== b.prot) return a.prot ? -1 : 1;
  if (a.tier !== b.tier) return a.tier - b.tier;
  if (a.tier === 0) return (b.slot.pin - a.slot.pin) || (a.slot.order - b.slot.order);
  if (a.inThread !== b.inThread) return a.inThread ? -1 : 1;
  if (a.tier === 1) {
    return (b.slot.pin - a.slot.pin)
      || (a.slot.ordinal - b.slot.ordinal)
      || (a.live !== b.live ? (a.live ? -1 : 1) : 0)
      || (a.band - b.band)
      || (a.slot.order - b.slot.order);
  }
  return (a.dist - b.dist)
    || (a.slot.ordinal - b.slot.ordinal)
    || (a.live !== b.live ? (a.live ? -1 : 1) : 0)
    || (a.slot.order - b.slot.order);
}

function makeEmbedPlaceholder(doc: Document, pool: EmbedPool, slot: EmbedSlot): ImpButton {
  const widget = slot.kind === 'html-widget';
  const action = widget ? 'Load widget' : 'Load card';
  const btn = doc.createElement('imp-button') as ImpButton;
  btn.className = 'swarm-embed-placeholder';
  btn.variant = 'outline';
  btn.size = 'sm';
  btn.dataset['part'] = 'embed-placeholder';
  btn.dataset['action'] = 'load-embed';
  btn.dataset['embedKind'] = slot.kind;
  btn.style.inlineSize = '100%';
  btn.style.minInlineSize = '0';
  btn.style.maxInlineSize = '100%';
  btn.style.blockSize = `${slot.outerPx}px`;
  btn.style.overflow = 'hidden';
  btn.setAttribute('aria-label', `${action}: ${slot.title}`);
  const icon = makeEmbedIcon(doc, widget ? 'play' : 'code');
  icon.dataset['slot'] = 'leading';
  const label = Object.assign(doc.createElement('span'), {
    className: 'swarm-aux-title',
    textContent: `${slot.title} · ${action}`,
  });
  label.style.alignSelf = 'center';
  btn.append(icon, label);
  btn.addEventListener('imp-action', (ev) => {
    ev.stopPropagation();
    const mod = (ev as CustomEvent<{ readonly modality?: string }>).detail?.modality;
    if (!slot.hooks.signal.aborted && !slot.frame) pool.activate(slot, mod === 'keyboard');
  });
  btn.addEventListener('click', (ev) => {
    ev.stopPropagation();
    if (!slot.hooks.signal.aborted && !slot.frame) pool.activate(slot, (ev as Partial<MouseEvent>).detail === 0);
  });
  return btn;
}

function acquireChatEmbedPool(doc: Document): EmbedPool {
  const hit = chatEmbedPools.get(doc);
  if (hit) return hit;

  const slots = new Set<EmbedSlot>();
  const signals = new WeakSet<AbortSignal>();
  const heights = new Map<string, readonly [number, number]>();
  const ios = new Map<Element | null, IoBucket>();
  const watchedLists = new Set<Element>();
  const watchedScrollers = new Set<Element>();
  let listMo: MutationObserver | null = null;
  let scrollerRo: ResizeObserver | null = null;
  let pinSeq = 0;
  let threadEpoch = 0;
  let listening = false;
  let micro = false;
  let rafId: number | null = null;
  let focusSlot: EmbedSlot | null = null;

  const saveHeight = (slot: EmbedSlot, innerRaw: number, outerRaw?: number): void => {
    const rectH = outerRaw ?? Math.round(slot.frame?.getBoundingClientRect?.().height ?? 0);
    slot.innerPx = clampEmbedPx(innerRaw, slot.maxHeight);
    slot.outerPx = clampEmbedPx(rectH >= MIN_INLINE_FRAME_PX ? rectH : slot.innerPx + EMBED_BORDER_PX, slot.maxHeight + 4);
    slot.measured = true;
    heights.delete(slot.key);
    heights.set(slot.key, [slot.innerPx, slot.outerPx]);
    if (heights.size > MAX_EMBED_HEIGHT_CACHE) heights.delete(heights.keys().next().value!);
  };

  const unobserve = (slot: EmbedSlot): void => {
    const b = slot.ioBucket;
    if (!b) return;
    slot.ioBucket = null;
    b.io.unobserve(slot.el);
    if (--b.refs <= 0) {
      b.io.disconnect();
      if (ios.get(b.root) === b) ios.delete(b.root);
    }
  };

  const observe = (slot: EmbedSlot, root: Element | null): void => {
    if (typeof IntersectionObserver === 'function' && slot.ioBucket?.root !== root) {
      unobserve(slot);
      let b = ios.get(root);
      if (!b) {
        const opts: IntersectionObserverInit = root
          ? { root, rootMargin: '240px 0px', threshold: 0 }
          : { rootMargin: '240px 0px', threshold: 0 };
        b = { io: new IntersectionObserver(() => schedule(), opts), root, refs: 0 };
        ios.set(root, b);
      }
      b.io.observe(slot.el);
      b.refs++;
      slot.ioBucket = b;
    }
    if (root && typeof ResizeObserver === 'function' && !watchedScrollers.has(root)) {
      scrollerRo ??= new ResizeObserver(() => schedule());
      scrollerRo.observe(root);
      watchedScrollers.add(root);
    }
    const listRoot = findEmbedListRoot(slot.el);
    if (listRoot && typeof MutationObserver === 'function' && !watchedLists.has(listRoot)) {
      listMo ??= new MutationObserver(() => schedule());
      listMo.observe(listRoot, { childList: true });
      watchedLists.add(listRoot);
    }
  };

  const pruneContainers = (): void => {
    if (watchedScrollers.size > 0) {
      for (const sc of watchedScrollers) {
        if (!sc.isConnected) { scrollerRo?.unobserve(sc); watchedScrollers.delete(sc); }
      }
    }
    if (watchedLists.size > 0) {
      let dirty = false;
      for (const lr of watchedLists) {
        if (!lr.isConnected) { watchedLists.delete(lr); dirty = true; }
      }
      if (dirty && listMo) {
        listMo.disconnect();
        for (const lr of watchedLists) listMo.observe(lr, { childList: true });
      }
    }
  };

  const onScroll = (ev: Event): void => {
    const t = ev.target;
    const el = t && typeof (t as Partial<Element>).contains === 'function' ? (t as Element) : null;
    for (const s of slots) {
      if (s.pinFresh && s.frame && (t === doc || el?.contains(s.el))) s.pinFresh = false;
    }
    schedule();
  };

  const setListening = (on: boolean): void => {
    if (listening === on) return;
    listening = on;
    const win = doc.defaultView;
    if (on) {
      doc.addEventListener?.('scroll', onScroll, { capture: true, passive: true });
      doc.addEventListener?.('focusin', schedule);
      doc.addEventListener?.(THREAD_CONTEXT_EVENT, schedule);
      doc.addEventListener?.('visibilitychange', schedule);
      win?.addEventListener?.('resize', schedule, { passive: true });
    } else {
      doc.removeEventListener?.('scroll', onScroll, true);
      doc.removeEventListener?.('focusin', schedule);
      doc.removeEventListener?.(THREAD_CONTEXT_EVENT, schedule);
      doc.removeEventListener?.('visibilitychange', schedule);
      win?.removeEventListener?.('resize', schedule);
      if (rafId !== null) { win?.cancelAnimationFrame?.(rafId); rafId = null; }
      for (const b of ios.values()) b.io.disconnect();
      ios.clear();
      listMo?.disconnect();
      listMo = null;
      watchedLists.clear();
      scrollerRo?.disconnect();
      scrollerRo = null;
      watchedScrollers.clear();
    }
  };

  const drop = (slot: EmbedSlot): void => {
    unobserve(slot);
    slot.hovered = false;
    slot.pinFresh = false;
    slot.pin = 0;
    slot.frame?.remove?.();
    slot.frame = null;
    slots.delete(slot);
  };

  const reconcile = (): void => {
    let retry = false;
    // Advance threadEpoch before scoring so earlier-inserted feed pins yield immediately when a thread opens.
    if (pinSeq > threadEpoch) {
      for (const slot of slots) {
        if (!slot.seen && !slot.hooks.signal.aborted && slot.el.isConnected && slot.el.closest?.('.swarm-thread')) {
          threadEpoch = pinSeq;
          break;
        }
      }
    }
    const cands: EmbedCandidate[] = [];
    for (const slot of slots) {
      if (slot.hooks.signal.aborted) { drop(slot); continue; }
      if (!slot.el.isConnected) {
        if (!slot.seen && slot.probes++ < 2) retry = true;
        else drop(slot);
        continue;
      }
      slot.seen = true;
      const sc = findEmbedScroller(slot.el, doc);
      observe(slot, sc);
      const m = measureEmbed(slot, doc, sc);
      if (!m) {
        if (!slot.pinFresh) slot.pin = 0;
        continue;
      }
      const [visible, dist, band, inThread] = m;
      if (!visible) slot.hovered = false;
      if (slot.pin > 0 && !slot.pinFresh && !visible) slot.pin = 0;
      const live = slot.frame !== null;
      const freshPin = slot.pin > threadEpoch && (visible || slot.pinFresh);
      cands.push({
        slot,
        prot: live && isEmbedProtected(slot, doc, visible),
        live,
        tier: freshPin ? 0 : visible ? 1 : 2,
        dist,
        band,
        inThread,
      });
    }
    pruneContainers();
    if (slots.size === 0) { setListening(false); return; }

    cands.sort(compareCandidates);
    const keep = new Set<EmbedSlot>();
    for (const c of cands) {
      if (keep.size >= MAX_LIVE_CHAT_EMBED_FRAMES) break;
      keep.add(c.slot);
    }

    // Evict strictly before mounting so live `<imp-frame>` count never transiently exceeds `MAX_LIVE_CHAT_EMBED_FRAMES`.
    for (const slot of slots) {
      if (!slot.frame || keep.has(slot)) continue;
      const rectH = Math.round(slot.frame.getBoundingClientRect?.().height ?? 0);
      if (rectH >= MIN_INLINE_FRAME_PX) {
        saveHeight(slot, slot.measured ? slot.innerPx : rectH - EMBED_BORDER_PX, rectH);
      }
      slot.frame = null;
      slot.hovered = false;
      slot.pin = 0;
      slot.pinFresh = false;
      slot.el.dataset['embedState'] = 'deferred';
      slot.el.replaceChildren(makeEmbedPlaceholder(doc, pool, slot));
    }

    for (const c of cands) {
      const slot = c.slot;
      if (slot.frame || !keep.has(slot) || slot.hooks.signal.aborted) continue;
      const frame = createSandboxedEmbedFrame(doc, slot.kind, slot.html, slot.title, slot.hooks, slot.maxHeight);
      frame.addEventListener('imp-resize', (ev) => {
        const h = (ev as CustomEvent<{ readonly height?: unknown }>).detail?.height;
        if (slot.frame === frame && typeof h === 'number' && Number.isFinite(h)) saveHeight(slot, h);
      });
      if (focusSlot === slot) {
        focusSlot = null;
        slot.el.tabIndex = -1;
        slot.el.focus?.({ preventScroll: true });
        slot.el.addEventListener('blur', () => slot.el.removeAttribute('tabindex'), { once: true });
        frame.addEventListener('imp-ready', () => {
          if (slot.frame === frame && doc.activeElement === slot.el) {
            slot.el.removeAttribute('tabindex');
            frame.querySelector<HTMLElement>('iframe')?.focus?.({ preventScroll: true });
          }
        }, { once: true });
      }
      slot.frame = frame;
      slot.el.dataset['embedState'] = 'live';
      slot.el.replaceChildren(frame);
      if (slot.measured) frame.style.setProperty?.('--_frame-h', `${slot.innerPx}px`);
    }
    if (retry) schedule();
  };

  function schedule(): void {
    if (slots.size === 0) return;
    const win = doc.defaultView;
    if (typeof win?.requestAnimationFrame === 'function') {
      if (rafId === null) rafId = win.requestAnimationFrame(() => { rafId = null; reconcile(); });
    } else if (!micro) {
      micro = true;
      queueMicrotask(() => { micro = false; reconcile(); });
    }
  }

  const bindSignal = (sig: AbortSignal): void => {
    if (signals.has(sig)) return;
    signals.add(sig);
    sig.addEventListener('abort', () => {
      let freed = false;
      for (const s of slots) {
        if (s.hooks.signal.aborted || (s.seen && !s.el.isConnected)) {
          freed ||= s.frame !== null;
          drop(s);
        }
      }
      if (slots.size === 0) setListening(false);
      else if (freed) schedule();
      else pruneContainers();
    }, { once: true });
  };

  const pool: EmbedPool = {
    heights,
    add(slot) {
      if (slot.hooks.signal.aborted) return;
      slots.add(slot);
      bindSignal(slot.hooks.signal);
      setListening(true);
      schedule();
    },
    activate(slot, focus) {
      if (slot.hooks.signal.aborted || !slot.el.isConnected) return;
      if (!slots.has(slot)) {
        slots.add(slot);
        bindSignal(slot.hooks.signal);
        setListening(true);
      }
      slot.seen = true;
      slot.pinFresh = true;
      slot.pin = ++pinSeq;
      focusSlot = focus ? slot : null;
      reconcile();
      focusSlot = null;
    },
    schedule,
  };
  chatEmbedPools.set(doc, pool);
  return pool;
}

/** Creates a pooled chat embed slot that mounts `<imp-frame>` within the document-wide `<= 8` budget. */
export function createPooledChatEmbed(
  doc: Document,
  messageId: string,
  ordinal: number,
  kind: EmbedKind,
  html: string,
  title: string,
  hooks: EmbedFrameHooks,
): HTMLDivElement {
  const pool = acquireChatEmbedPool(doc);
  const key = `${messageId}\x1f${ordinal}\x1f${hashEmbedHtml(html)}`;
  const cached = pool.heights.get(key);
  const innerPx = clampEmbedPx(cached ? cached[0] : DEFAULT_EMBED_PX, MAX_INLINE_FRAME_PX);
  const outerPx = cached ? clampEmbedPx(cached[1], MAX_INLINE_FRAME_PX + 4) : innerPx + EMBED_BORDER_PX;
  const el = doc.createElement('div');
  el.className = 'swarm-embed-slot';
  el.dataset['embedKind'] = kind;
  el.dataset['embedState'] = 'deferred';
  const slot: EmbedSlot = {
    el,
    key,
    ordinal,
    kind,
    html,
    title,
    hooks,
    maxHeight: MAX_INLINE_FRAME_PX,
    order: ++embedOrderSeq,
    frame: null,
    innerPx,
    outerPx,
    measured: cached !== undefined,
    hovered: false,
    pin: 0,
    pinFresh: false,
    seen: false,
    probes: 0,
    ioBucket: null,
  };
  const clearHover = (): void => {
    if (slot.hovered) {
      slot.hovered = false;
      pool.schedule();
    }
  };
  el.addEventListener('pointerenter', (ev) => {
    if ((ev as Partial<PointerEvent>).pointerType !== 'touch') slot.hovered = true;
  });
  el.addEventListener('pointerleave', clearHover);
  el.addEventListener('pointercancel', clearHover);
  el.addEventListener('focusout', () => pool.schedule());
  el.appendChild(makeEmbedPlaceholder(doc, pool, slot));
  pool.add(slot);
  return el;
}

/** Creates an isolated `<imp-frame>` (`capabilities: [], tainted: true`, `[48, 720]`, 1-paint theme sync & chord escape). */
export function createSandboxedEmbedFrame(
  doc: Document,
  kind: EmbedKind,
  rawHtml: string,
  title: string,
  hooks: EmbedFrameHooks,
  maxHeight = MAX_INLINE_FRAME_PX,
): ImpFrame {
  const frame = doc.createElement('imp-frame') as ImpFrame;
  frame.className = 'swarm-embed-frame';
  frame.dataset['embedKind'] = kind;
  frame.title = title;
  frame.protocol = 'imp';
  frame.capabilities = DEFAULT_FRAME_CAPABILITIES;
  frame.maxHeight = maxHeight;
  if (hooks.frameBridge) frame.hostBridge = hooks.frameBridge;

  const payload = buildSandboxFramePayload(kind, rawHtml, { maxHeight });
  if (!hooks.signal.aborted) {
    frame.addEventListener('imp-frame-chord', (ev) => {
      if (hooks.signal.aborted) return;
      const chord = (ev as CustomEvent<{ readonly chord?: unknown }>).detail?.chord;
      if (chord === 'Mod+Shift+p' || chord === 'Mod+Shift+f' || chord === 'Escape') {
        hooks.onFrameChord({ chord, frame, event: ev });
      }
    });
  }

  frame.srcHtml = payload.srcHtml;
  frame.srcModule = payload.srcModule;
  return frame;
}

// Bounded 2-way low-priority intent (80 ms dwell / 0 ms pointerdown) & P2 idle prefetcher.

const MAX_INTENT_QUEUE = 8;
const MAX_COOLDOWN_KEYS = 64;
const SLOW_EFFECTIVE_TYPES = new Set(['slow-2g', '2g', '3g']);

type EffectOwner = NonNullable<Parameters<typeof effect>[1]>['owner'];

/** Minimal Network Information API shape inspected for `saveData` and slow-link gating. */
export interface SwarmNetworkConnectionLike {
  readonly saveData?: boolean;
  readonly effectiveType?: string;
  addEventListener?(type: string, fn: () => void, opts?: { readonly signal?: AbortSignal }): void;
  removeEventListener?(type: string, fn: () => void): void;
}

/** Shared concurrency pool capping speculative prefetches across sibling Swarm widgets on one bus. */
export interface SwarmPrefetchPool {
  readonly max: number;
  active: number;
  readonly waiters: Set<() => void>;
}

const poolsByBus = new WeakMap<object, SwarmPrefetchPool>();

/** Returns the shared 2-way prefetch concurrency pool for `bus`. */
export function getSwarmPrefetchPool(bus: object): SwarmPrefetchPool {
  let p = poolsByBus.get(bus);
  if (!p) {
    p = { max: SWARM_PREFETCH_MAX_CONCURRENCY, active: 0, waiters: new Set() };
    poolsByBus.set(bus, p);
  }
  return p;
}

/** Minimal environment inputs checked by `canSwarmPrefetch`. */
export interface SwarmPrefetchGateInput {
  readonly doc?: Pick<Document, 'hidden' | 'visibilityState'> | null | undefined;
  readonly hidden?: boolean | undefined;
  readonly online?: boolean | undefined;
  readonly sync?: { readonly phase?: string; readonly authRequired?: boolean } | null | undefined;
  readonly authBlocked?: boolean | undefined;
  readonly paused?: boolean | undefined;
  readonly connection?: SwarmNetworkConnectionLike | null | undefined;
}

/** Returns true strictly when online, visible, unconstrained (no `saveData` / `<= 3g`), live, and unblocked. */
export function canSwarmPrefetch(inp: SwarmPrefetchGateInput = {}): boolean {
  if (inp.paused || inp.authBlocked || inp.online === false) return false;
  if (globalThis.navigator?.onLine === false) return false;
  const d = 'doc' in inp ? inp.doc : (typeof document !== 'undefined' ? document : null);
  const hidden = inp.hidden !== undefined
    ? inp.hidden
    : Boolean(d && (d.hidden === true || d.visibilityState === 'hidden'));
  if (hidden) return false;
  const s = inp.sync;
  if (s && (isSwarmAuthBlocked(s) || (s.phase !== undefined && s.phase !== 'live'))) return false;
  const conn = 'connection' in inp
    ? inp.connection
    : (globalThis.navigator as { readonly connection?: SwarmNetworkConnectionLike } | undefined)?.connection;
  if (conn) {
    if (conn.saveData === true) return false;
    const et = typeof conn.effectiveType === 'string' ? conn.effectiveType.trim().toLowerCase() : '';
    if (SLOW_EFFECTIVE_TYPES.has(et)) return false;
  }
  return true;
}

/** Single speculative prefetch unit scheduled on a `SwarmPrefetcher`. */
export interface SwarmPrefetchTask {
  readonly key: string;
  readonly isFresh?: () => boolean;
  readonly run: (signal: AbortSignal) => Promise<boolean | void> | boolean | void;
}

/** Options configuring `createSwarmPrefetcher`. */
export interface SwarmPrefetcherOptions {
  readonly doc?: Document | null;
  readonly sync?: ReadonlySignal<{
    readonly storeId?: string;
    readonly phase?: string;
    readonly storeEpoch?: number;
    readonly authRequired?: boolean;
  }> | undefined;
  readonly getStoreId?: () => string;
  readonly getViewer?: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getCache?: () => SwarmOfflineCacheLike | null;
  readonly isOnline?: () => boolean;
  readonly isAuthBlocked?: () => boolean;
  readonly isPaused?: () => boolean;
  readonly isBusy?: () => boolean;
  readonly isHidden?: () => boolean;
  readonly getConnection?: () => SwarmNetworkConnectionLike | null | undefined;
  readonly isInputPending?: () => boolean;
  readonly maxConcurrency?: number;
  readonly maxIdle?: number;
  readonly dwellMs?: number;
  readonly navYieldMs?: number;
  readonly idleFallbackMs?: number;
  readonly idleTimeoutMs?: number;
  readonly cooldownMs?: number;
  readonly now?: () => number;
  readonly pool?: SwarmPrefetchPool;
  readonly signal: AbortSignal;
  readonly owner?: EffectOwner;
  readonly onWipe?: () => void;
}

/** Bounded 2-way speculative prefetcher with dwell/pointerdown intent, P2 idle, and sync scope/auth cancel. */
export interface SwarmPrefetcher {
  readonly activeCount: number;
  readonly queuedCount: number;
  readonly pendingDwellCount: number;
  canPrefetch(): boolean;
  syncScope(): boolean;
  dwell(task: SwarmPrefetchTask, source?: SwarmPrefetchDwellSource): void;
  cancelDwell(source?: SwarmPrefetchDwellSource, key?: string): void;
  prefetchNow(task: SwarmPrefetchTask): boolean;
  scheduleIdle(tasks: readonly SwarmPrefetchTask[]): void;
  deferIdle(ms?: number): void;
  yieldToNavigation(opts?: { readonly keepKey?: string; readonly ms?: number }): void;
  setPaused(paused: boolean): void;
  cancelAll(clearCooldown?: boolean): void;
  dispose(): void;
}

interface ActivePrefetch {
  readonly ac: AbortController;
  readonly idle: boolean;
  released: boolean;
}

type IdleWin = {
  readonly requestIdleCallback?: (cb: (d: IdleDeadlineLike) => void, o?: { readonly timeout: number }) => number;
  readonly cancelIdleCallback?: (id: number) => void;
};

/** Creates a tenant-fenced, network-gated, bounded 2-way intent & P2 idle prefetcher. */
export function createSwarmPrefetcher(opts: SwarmPrefetcherOptions): SwarmPrefetcher {
  const ac = new AbortController();
  const sig = ac.signal;
  const doc = opts.doc !== undefined ? opts.doc : (typeof document !== 'undefined' ? document : null);
  const win = doc?.defaultView ?? null;
  const now = opts.now ?? (() => Date.now());
  const maxIdle = Math.max(0, Math.trunc(opts.maxIdle ?? SWARM_PREFETCH_IDLE_TOP_N));
  const dwellMs = Math.max(0, Math.trunc(opts.dwellMs ?? SWARM_PREFETCH_DWELL_MS));
  const navYieldMs = Math.max(0, Math.trunc(opts.navYieldMs ?? SWARM_PREFETCH_NAV_YIELD_MS));
  const idleFb = Math.max(0, Math.trunc(opts.idleFallbackMs ?? 250));
  const idleTo = Math.max(idleFb, Math.trunc(opts.idleTimeoutMs ?? 1_500));
  const cooldownMs = Math.max(0, Math.trunc(opts.cooldownMs ?? SWARM_PREFETCH_FRESH_MS));
  const pool: SwarmPrefetchPool = opts.pool ?? {
    max: Math.max(1, Math.trunc(opts.maxConcurrency ?? SWARM_PREFETCH_MAX_CONCURRENCY)),
    active: 0,
    waiters: new Set(),
  };

  const dwells = new Map<SwarmPrefetchDwellSource, { readonly key: string; readonly t: ReturnType<typeof setTimeout> }>();
  const inflight = new Map<string, ActivePrefetch>();
  const cooldown = new Map<string, number>();
  let intentQ: SwarmPrefetchTask[] = [];
  let idlePending: SwarmPrefetchTask[] = [];
  let idleQ: Queue | null = null;
  let idleDelayT: ReturnType<typeof setTimeout> | null = null;
  let yieldT: ReturnType<typeof setTimeout> | null = null;
  let yieldUntil = 0;
  let paused = false;
  let disposed = false;
  let curScopeKey: string | null = null;
  let curCache: object | null = null;
  let boundConn: SwarmNetworkConnectionLike | null | undefined;

  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.getCache ? opts.getCache() : getSharedOfflineCache();
  const readScope = () => untrack(() => {
    const c = cacheOf();
    const sid = opts.getStoreId?.().trim() || opts.sync?.peek().storeId?.trim() || 'default';
    const part = resolveSwarmPartition(c, sid, opts.getPartition?.());
    return { c, key: formatSwarmPartitionKey(part, opts.getViewer?.()) };
  });
  const getConn = (): SwarmNetworkConnectionLike | null | undefined =>
    opts.getConnection
      ? opts.getConnection()
      : (globalThis.navigator as { readonly connection?: SwarmNetworkConnectionLike } | undefined)?.connection;

  const isAllowed = (): boolean => !disposed && !sig.aborted && canSwarmPrefetch({
    doc,
    ...(opts.isHidden ? { hidden: opts.isHidden() } : {}),
    ...(opts.isOnline ? { online: opts.isOnline() } : {}),
    sync: opts.sync?.peek(),
    authBlocked: opts.isAuthBlocked?.() === true,
    paused: paused || opts.isPaused?.() === true,
    connection: getConn(),
  });

  const cancelDwell = (source?: SwarmPrefetchDwellSource, key?: string): void => {
    if (source) {
      const d = dwells.get(source);
      if (d && (!key || d.key === key)) { clearTimeout(d.t); dwells.delete(source); }
      return;
    }
    for (const [src, d] of [...dwells]) {
      if (!key || d.key === key) { clearTimeout(d.t); dwells.delete(src); }
    }
  };

  const stopIdle = (): void => {
    if (idleDelayT !== null) { clearTimeout(idleDelayT); idleDelayT = null; }
    if (idleQ) { const q = idleQ; idleQ = null; q.dispose(); }
  };

  const stopYield = (): void => {
    if (yieldT !== null) { clearTimeout(yieldT); yieldT = null; }
  };

  const notifyPool = (): void => {
    for (const w of [...pool.waiters]) {
      if (pool.active >= pool.max) break;
      w();
    }
  };

  const releaseSlot = (key: string, ent: ActivePrefetch, abort: boolean): void => {
    if (ent.released) return;
    ent.released = true;
    if (inflight.get(key) === ent) inflight.delete(key);
    pool.active = Math.max(0, pool.active - 1);
    if (abort) ent.ac.abort();
  };

  const cancelAll = (clearCooldown = false): void => {
    cancelDwell();
    stopIdle();
    stopYield();
    yieldUntil = 0;
    intentQ = [];
    idlePending = [];
    if (clearCooldown) cooldown.clear();
    const had = inflight.size > 0;
    for (const [k, ent] of [...inflight]) releaseSlot(k, ent, true);
    if (had) notifyPool();
  };

  const syncScope = (): boolean => {
    if (disposed) return false;
    const next = readScope();
    const changed = curScopeKey !== null && (curScopeKey !== next.key || (curCache !== null && next.c !== curCache));
    curScopeKey = next.key;
    curCache = next.c;
    if (changed) { cancelAll(true); opts.onWipe?.(); }
    return changed;
  };

  const inCooldown = (key: string): boolean => {
    const exp = cooldown.get(key);
    if (exp === undefined) return false;
    if (now() < exp) return true;
    cooldown.delete(key);
    return false;
  };

  const markCooldown = (key: string): void => {
    if (cooldownMs <= 0) return;
    cooldown.delete(key);
    cooldown.set(key, now() + cooldownMs);
    while (cooldown.size > MAX_COOLDOWN_KEYS) {
      const first = cooldown.keys().next().value;
      if (first === undefined) break;
      cooldown.delete(first);
    }
  };

  const skipTask = (task: SwarmPrefetchTask): boolean =>
    !task.key || inflight.has(task.key) || inCooldown(task.key) || task.isFresh?.() === true;

  const armYield = (): void => {
    if (disposed || yieldT !== null || (intentQ.length === 0 && idlePending.length === 0)) return;
    const rem = yieldUntil - now();
    if (rem <= 0) return;
    yieldT = setTimeout(() => {
      yieldT = null;
      if (disposed || !isAllowed()) return;
      pump(false);
      armIdle();
    }, rem);
  };

  const armIdle = (): void => {
    if (disposed || idlePending.length === 0 || idleQ || idleDelayT !== null || pool.active >= pool.max) return;
    if (!isAllowed()) { cancelAll(); return; }
    if (now() < yieldUntil) { armYield(); return; }
    if (opts.isBusy?.()) {
      idleDelayT = setTimeout(() => { idleDelayT = null; armIdle(); }, navYieldMs || 50);
      return;
    }
    const iw = (win ?? globalThis) as IdleWin;
    const ric = typeof iw.requestIdleCallback === 'function' ? iw.requestIdleCallback.bind(iw) : undefined;
    const cic = typeof iw.cancelIdleCallback === 'function' ? iw.cancelIdleCallback.bind(iw) : undefined;
    const q = createQueue({
      idleFallbackMs: idleFb,
      idleTimeoutMs: idleTo,
      onError: () => undefined,
      host: {
        now,
        requestIdleCallback: ric,
        cancelIdleCallback: cic,
        isHidden: () => opts.isHidden ? opts.isHidden() : Boolean(doc && (doc.hidden === true || doc.visibilityState === 'hidden')),
        onVisibilityChange: () => () => {},
        ...(opts.isInputPending ? { isInputPending: opts.isInputPending } : {}),
      },
    });
    idleQ = q;
    q.schedule('P2', () => {
      if (idleQ === q) { idleQ = null; q.dispose(); }
      if (disposed || syncScope()) return;
      if (!isAllowed()) { cancelAll(); return; }
      if (now() < yieldUntil || opts.isBusy?.()) { armIdle(); return; }
      pump(true);
    }, { key: 'idle', droppable: true, signal: sig });
  };

  const launch = (task: SwarmPrefetchTask, idle: boolean): boolean => {
    if (skipTask(task)) return false;
    const ent: ActivePrefetch = { ac: new AbortController(), idle, released: false };
    const myEpoch = getSwarmWipeEpoch();
    const myScope = curScopeKey;
    inflight.set(task.key, ent);
    pool.active += 1;
    let res: Promise<boolean | void> | boolean | void;
    try {
      res = task.run(ent.ac.signal);
    } catch (err) {
      res = Promise.reject(err);
    }
    Promise.resolve(res).then(
      (ok) => {
        if (ok === false && !ent.ac.signal.aborted && getSwarmWipeEpoch() === myEpoch && curScopeKey === myScope) {
          markCooldown(task.key);
        }
      },
      (err: unknown) => {
        const aborted = ent.ac.signal.aborted
          || (Boolean(err) && typeof err === 'object' && (err as { name?: unknown }).name === 'AbortError');
        if (!aborted && getSwarmWipeEpoch() === myEpoch && curScopeKey === myScope) markCooldown(task.key);
      },
    ).finally(() => {
      if (ent.released) return;
      releaseSlot(task.key, ent, false);
      if (!disposed) {
        if (intentQ.length > 0) pump(false);
        else if (idlePending.length > 0) armIdle();
      }
      notifyPool();
    });
    return true;
  };

  const pump = (allowIdle: boolean): void => {
    if (disposed) return;
    syncScope();
    if (!isAllowed()) {
      if (inflight.size || intentQ.length || idlePending.length || dwells.size || idleQ) cancelAll();
      return;
    }
    if (now() < yieldUntil) { armYield(); return; }
    while (pool.active < pool.max && intentQ.length > 0) {
      launch(intentQ.shift()!, false);
    }
    if (allowIdle && !opts.isBusy?.()) {
      while (pool.active < pool.max && idlePending.length > 0) {
        if (opts.isInputPending?.()) break;
        launch(idlePending.shift()!, true);
      }
    }
    if (pool.active < pool.max && idlePending.length > 0) armIdle();
  };

  const enqueueIntent = (task: SwarmPrefetchTask, front: boolean): boolean => {
    if (skipTask(task)) return false;
    intentQ = intentQ.filter((t) => t.key !== task.key);
    idlePending = idlePending.filter((t) => t.key !== task.key);
    if (front) intentQ.unshift(task);
    else intentQ.push(task);
    if (intentQ.length > MAX_INTENT_QUEUE) {
      if (front) intentQ.pop();
      else intentQ.shift();
    }
    if (front && pool.active >= pool.max) {
      let victim: [string, ActivePrefetch] | null = null;
      for (const pair of inflight) if (pair[1].idle) victim = pair;
      if (victim) releaseSlot(victim[0], victim[1], true);
    }
    pump(false);
    return true;
  };

  const deferIdle = (ms = navYieldMs): void => {
    if (disposed || (idlePending.length === 0 && !idleQ && idleDelayT === null)) return;
    stopIdle();
    if (idlePending.length === 0 || !isAllowed()) return;
    idleDelayT = setTimeout(() => { idleDelayT = null; armIdle(); }, Math.max(0, Math.trunc(ms)));
  };

  const onGate = (): void => { if (!isAllowed()) cancelAll(); };
  const onPoolFree = (): void => {
    if (disposed || !isAllowed()) return;
    if (intentQ.length > 0) pump(false);
    else if (idlePending.length > 0) armIdle();
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    pool.waiters.delete(onPoolFree);
    boundConn?.removeEventListener?.('change', onGate);
    boundConn = null;
    cancelAll(true);
    opts.signal.removeEventListener('abort', dispose);
    ac.abort();
  };

  if (opts.signal.aborted) {
    disposed = true;
    ac.abort();
  } else {
    const init = readScope();
    curScopeKey = init.key;
    curCache = init.c;
    pool.waiters.add(onPoolFree);
    opts.signal.addEventListener('abort', dispose, { once: true });
    doc?.addEventListener?.('visibilitychange', onGate, { signal: sig });
    win?.addEventListener?.('offline', () => cancelAll(), { signal: sig });
    win?.addEventListener?.('pagehide', () => cancelAll(), { signal: sig });
    boundConn = getConn();
    boundConn?.addEventListener?.('change', onGate, { signal: sig });
    watchSwarmCacheScope({
      sync: opts.sync,
      getStoreId: opts.getStoreId ?? (() => ''),
      ...(opts.getViewer ? { getViewer: opts.getViewer } : {}),
      ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
      getCache: cacheOf,
      signal: sig,
      ...(opts.owner !== undefined ? { owner: opts.owner } : {}),
      onWipe: (reason) => {
        const next = readScope();
        curScopeKey = next.key;
        curCache = next.c;
        cancelAll(true);
        if (reason !== 'unmount') opts.onWipe?.();
      },
    });
    if (opts.sync) {
      effect(() => {
        const s = opts.sync!.value;
        const auth = isSwarmAuthBlocked(s);
        if (auth || (s.phase !== undefined && s.phase !== 'live')) {
          untrack(() => cancelAll(auth));
        }
      }, { signal: sig, ...(opts.owner !== undefined ? { owner: opts.owner } : {}) });
    }
  }

  return {
    get activeCount() { return inflight.size; },
    get queuedCount() { return intentQ.length + idlePending.length; },
    get pendingDwellCount() { return dwells.size; },
    canPrefetch: isAllowed,
    syncScope,
    dwell(task, source = 'pointer') {
      if (disposed || !task.key) { cancelDwell(source); return; }
      syncScope();
      if (!isAllowed() || skipTask(task)) { cancelDwell(source); return; }
      const cur = dwells.get(source);
      if (cur?.key === task.key) return;
      if (cur) clearTimeout(cur.t);
      const t = setTimeout(() => {
        const active = dwells.get(source);
        if (active?.t === t) dwells.delete(source);
        if (disposed || syncScope()) return;
        if (!isAllowed()) { cancelAll(); return; }
        enqueueIntent(task, false);
      }, dwellMs);
      dwells.set(source, { key: task.key, t });
    },
    cancelDwell,
    prefetchNow(task) {
      if (disposed || !task.key) return false;
      syncScope();
      cancelDwell(undefined, task.key);
      if (!isAllowed()) { cancelAll(); return false; }
      stopYield();
      yieldUntil = 0;
      const ok = enqueueIntent(task, true);
      if (idlePending.length > 0 || idleQ) deferIdle();
      return ok;
    },
    scheduleIdle(tasks) {
      if (disposed) return;
      syncScope();
      stopIdle();
      idlePending = [];
      if (!isAllowed() || maxIdle <= 0) return;
      const seen = new Set<string>();
      for (const task of tasks) {
        if (seen.size >= maxIdle) break;
        if (!task.key || seen.has(task.key)) continue;
        seen.add(task.key);
        if (intentQ.some((q) => q.key === task.key) || skipTask(task)) continue;
        idlePending.push(task);
      }
      if (idlePending.length > 0) armIdle();
    },
    deferIdle,
    yieldToNavigation(yOpts) {
      if (disposed) return;
      const keep = yOpts?.keepKey;
      cancelDwell();
      stopIdle();
      stopYield();
      intentQ = [];
      if (keep) idlePending = idlePending.filter((t) => t.key !== keep);
      let freed = false;
      for (const [k, ent] of [...inflight]) {
        if (k !== keep) { releaseSlot(k, ent, true); freed = true; }
      }
      const ms = Math.max(0, Math.trunc(yOpts?.ms ?? navYieldMs));
      yieldUntil = ms > 0 ? now() + ms : 0;
      if (yieldUntil > 0) armYield();
      if (freed) notifyPool();
    },
    setPaused(next) {
      if (disposed || paused === next) return;
      paused = next;
      if (paused) {
        cancelDwell();
        stopIdle();
        stopYield();
        let freed = false;
        for (const [k, ent] of [...inflight]) {
          if (ent.idle) { releaseSlot(k, ent, true); freed = true; }
        }
        if (freed) notifyPool();
      } else if (isAllowed()) {
        pump(false);
        armIdle();
      }
    },
    cancelAll,
    dispose,
  };
}

/** Binds delegated `80 ms` hover/focus dwell and `0 ms` primary `pointerdown` intent listeners onto `host`. */
export function bindIntentPrefetch(opts: {
  readonly host: EventTarget;
  readonly prefetcher: SwarmPrefetcher;
  readonly resolve: (target: EventTarget | null, kind: SwarmPrefetchDwellSource) => string;
  readonly makeTask: (key: string) => SwarmPrefetchTask | null;
  readonly signal: AbortSignal;
}): void {
  const { host, prefetcher: pf, resolve, makeTask, signal: sig } = opts;
  if (sig.aborted) return;
  const lo = { passive: true, signal: sig };
  const arm = (target: EventTarget | null, kind: SwarmPrefetchDwellSource): void => {
    const k = resolve(target, kind);
    const t = k ? makeTask(k) : null;
    if (t) pf.dwell(t, kind);
    else pf.cancelDwell(kind);
  };
  const leave = (ev: Event, kind: SwarmPrefetchDwellSource): void => {
    const k = resolve(ev.target, kind);
    if (!k) return;
    const rel = (ev as { readonly relatedTarget?: EventTarget | null }).relatedTarget ?? null;
    if (resolve(rel, kind) !== k) pf.cancelDwell(kind, k);
  };
  host.addEventListener('pointerover', (ev) => {
    if ((ev as Partial<PointerEvent>).pointerType === 'touch') return;
    arm(ev.target, 'pointer');
  }, lo);
  host.addEventListener('pointerout', (ev) => leave(ev, 'pointer'), lo);
  host.addEventListener('pointerleave', () => pf.cancelDwell('pointer'), lo);
  host.addEventListener('pointerdown', (ev) => {
    const btn = (ev as Partial<PointerEvent>).button;
    if (btn !== undefined && btn !== 0) return;
    const k = resolve(ev.target, 'pointer');
    if (!k) return;
    pf.cancelDwell(undefined, k);
    const t = makeTask(k);
    if (t) pf.prefetchNow(t);
  }, lo);
  host.addEventListener('focusin', (ev) => arm(ev.target, 'focus'), lo);
  host.addEventListener('focusout', (ev) => leave(ev, 'focus'), lo);
}

/** Feed snapshot fields inspected when building a thread-history prefetch task. */
export interface FeedPrefetchSnapshot {
  readonly channelMessages: readonly GraphMessage[];
  readonly graph: {
    readonly messagesById: ReadonlyMap<string, GraphMessage>;
    readonly repliesByRoot: ReadonlyMap<string, readonly GraphMessage[]>;
  };
  readonly completeness: string;
  readonly queryHasMore: boolean | undefined;
  readonly queryNextCursor: string | null | undefined;
}

/** Formats a compact revision fingerprint for a thread root message. */
export function threadPrefetchRev(snap: FeedPrefetchSnapshot, rootId: string): string {
  const m = snap.graph.messagesById.get(rootId);
  return m ? `${m.replyCount}:${m.lastReplyAt ?? ''}:${m.version}` : '';
}

/** Creates a partition-fenced thread-history prefetch task factory warming L1 LRU + `offline_cache` `pages`. */
export function createThreadPrefetchTaskFactory(opts: {
  readonly bus: object;
  readonly api: SwarmHistoryApiClient;
  readonly limit: number;
  readonly defaultChannel: string;
  readonly signal: AbortSignal;
  readonly now: () => number;
  readonly getCache: () => SwarmOfflineCacheLike | null;
  readonly getSync: () => { readonly storeId?: string; readonly storeEpoch?: number; readonly phase?: string; readonly authRequired?: boolean } | undefined;
  readonly getStoreId: () => string;
  readonly getViewer: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getActiveThread: () => string;
  readonly getSnapshot: () => FeedPrefetchSnapshot;
  readonly canFetch?: () => boolean;
}): (rootId: string) => SwarmPrefetchTask | null {
  const { bus, api, limit, signal: sig, now } = opts;
  const envOf = () => untrack(() => {
    const raw = opts.getCache();
    const scSid = opts.getStoreId().trim();
    const sync = opts.getSync();
    const ov = opts.getPartition?.();
    const sid = scSid || sync?.storeId?.trim() || 'default';
    const part = resolveSwarmPartition(raw, sid, scSid && ov ? { ...ov, storeId: scSid } : ov);
    const ok = cacheMatchesStore(raw, part.storeId)
      && (!raw?.partition || (raw.partition.instanceId === part.instanceId && raw.partition.principalHash === part.principalHash));
    const v = opts.getViewer();
    const seq = typeof sync?.storeEpoch === 'number' ? sync.storeEpoch : 0;
    return { raw, c: ok ? raw : null, scSid, part, v, seq, pKey: formatSwarmPartitionKey(part, v) };
  });
  const canFetchThread = (snap: FeedPrefetchSnapshot, rootId: string): boolean => {
    if (!rootId || rootId === opts.getActiveThread()) return false;
    const msg = snap.graph.messagesById.get(rootId);
    if (msg && (msg.pending || msg.status === 'failed')) return false;
    const loaded = snap.graph.repliesByRoot.get(rootId)?.length ?? 0;
    if (loaded >= limit) return false;
    if (opts.canFetch) return opts.canFetch();
    const complete = snap.completeness === 'complete';
    if (shouldAutoFetchHistory(null, snap.queryHasMore, snap.queryNextCursor, complete, false)) return true;
    return complete && snap.queryNextCursor == null && Boolean(msg && msg.replyCount > loaded);
  };
  const peekHost = (scope: HistoryScope, env: ReturnType<typeof envOf>) =>
    !api.peekPage || (env.raw && !env.c) ? null : api.peekPage({ scope, cursor: null, limit });

  return (rootId: string): SwarmPrefetchTask | null => {
    if (!canFetchThread(untrack(opts.getSnapshot), rootId)) return null;
    return {
      key: rootId,
      isFresh: () => {
        const cur = untrack(opts.getSnapshot);
        if (!canFetchThread(cur, rootId)) return true;
        const env = envOf();
        const scope: HistoryScope = { kind: 'thread', threadRootId: rootId, ...(env.scSid ? { storeId: env.scSid } : {}) };
        const warm = peekHost(scope, env);
        const bw = peekWarmThread(bus, historyScopeKey(scope), env.part, env.v, env.raw, warm);
        const t = now();
        if (bw) return bw.rev === threadPrefetchRev(cur, rootId) && t - bw.at < SWARM_PREFETCH_FRESH_MS;
        if (warm && !warm.stale && !warm.page.notFound) {
          const m = cur.graph.messagesById.get(rootId);
          if (m && !warm.page.hasMore && warm.page.items.length < m.replyCount) return false;
          if (warm.fetchedAt === undefined) return true;
          return t - warm.fetchedAt < SWARM_PREFETCH_FRESH_MS && (m?.lastReplyAt ?? 0) <= warm.fetchedAt;
        }
        return false;
      },
      async run(reqSig) {
        const before = envOf();
        const myEpoch = getSwarmWipeEpoch();
        const rev = threadPrefetchRev(untrack(opts.getSnapshot), rootId);
        const scope: HistoryScope = { kind: 'thread', threadRootId: rootId, ...(before.scSid ? { storeId: before.scSid } : {}) };
        const page = await api.fetchPage({ scope, cursor: null, limit, signal: reqSig, priority: 'low' });
        if (reqSig.aborted || sig.aborted || getSwarmWipeEpoch() !== myEpoch || isSwarmAuthBlocked(opts.getSync())) return;
        const after = envOf();
        if (after.pKey !== before.pKey || (before.raw !== null && after.raw !== before.raw)) return;
        if (page.notFound) return false;
        const warm = peekHost(scope, after);
        recordWarmThread(bus, {
          key: historyScopeKey(scope),
          scope,
          part: after.part,
          viewer: after.v,
          cacheRef: after.raw,
          entry: {
            page,
            at: now(),
            seq: before.seq,
            rev,
            ...(warm ? { cacheKey: warm.cacheKey, payloadRef: warm.payloadRef } : {}),
            skipReval: opts.getActiveThread() !== rootId,
          },
        });
        const nodes = page.root ? [page.root, ...page.items] : page.items;
        if (nodes.length > 0) {
          recordHydratedThread(bus, rootId, page.rootId ?? rootId, page.channel || opts.defaultChannel, nodes);
        }
        return true;
      },
    };
  };
}

export {
  SWARM_PREFETCH_DWELL_MS,
  SWARM_PREFETCH_FRESH_MS,
  SWARM_PREFETCH_IDLE_TOP_N,
  SWARM_PREFETCH_MAX_CONCURRENCY,
  SWARM_PREFETCH_NAV_YIELD_MS,
  pickTopUnreadThreads,
  resolveThreadPrefetchTarget,
  warmThreadLruSize,
};

const INACTIVE_PANE_SEL = '[hidden],[data-pane-inactive="true"],[data-detail-hidden="true"]';

/** Wires `80 ms` hover/focus/`j,k` dwell, `0 ms` `pointerdown`, and P2 idle top-5 unread thread prefetch on `swarm.feed`. */
export function attachFeedThreadPrefetch(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly feed: HTMLElement;
  readonly ctx: Pick<WidgetContext, 'state' | 'signal' | 'owner'>;
  readonly bus: object;
  readonly history: Pick<HistoryPager, 'api' | 'state'> & { readonly hasCache?: boolean };
  readonly inChatSig: ReadonlySignal<boolean>;
  readonly activeThreadSig: ReadonlySignal<string>;
  readonly activeChannelSig: ReadonlySignal<string>;
  readonly unreadCounts: ReadonlySignal<ReadonlyMap<string, number>>;
  readonly getStoreId: () => string;
  readonly getViewer: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getCache?: () => SwarmOfflineCacheLike | null;
  readonly getSnapshot: () => FeedPrefetchSnapshot;
  readonly canFetch?: () => boolean;
  readonly pageSize?: number;
  readonly now?: () => number;
  readonly idleFallbackMs?: number;
  readonly navYieldMs?: number;
  readonly getConnection?: () => SwarmNetworkConnectionLike | null | undefined;
}): SwarmPrefetcher {
  const { doc, wrap, feed, ctx, bus, history, inChatSig, activeThreadSig, activeChannelSig, unreadCounts } = opts;
  const sig = ctx.signal;
  const limit = Math.max(1, Math.min(100, Math.trunc(opts.pageSize ?? DEFAULT_HISTORY_PAGE_SIZE)));
  const now = opts.now ?? (() => Date.now());
  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.getCache ? opts.getCache() : (history.hasCache === false ? null : getSharedOfflineCache());
  retainWarmThreadLru(bus, sig);

  const isInactive = (): boolean =>
    !inChatSig.peek() || Boolean(wrap.hidden || wrap.closest?.(INACTIVE_PANE_SEL));
  const makeTask = createThreadPrefetchTaskFactory({
    bus,
    api: history.api,
    limit,
    defaultChannel: MAIN_CHANNEL,
    signal: sig,
    now,
    getCache: cacheOf,
    getSync: () => ctx.state.sync?.peek(),
    getStoreId: opts.getStoreId,
    getViewer: opts.getViewer,
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
    getActiveThread: () => activeThreadSig.peek().trim(),
    getSnapshot: opts.getSnapshot,
    ...(opts.canFetch ? { canFetch: opts.canFetch } : {}),
  });

  let lastIdleSig = '';
  const pf = createSwarmPrefetcher({
    doc,
    sync: ctx.state.sync,
    getStoreId: opts.getStoreId,
    getViewer: opts.getViewer,
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
    getCache: cacheOf,
    isPaused: isInactive,
    isBusy: () => history.state.peek().loading,
    pool: getSwarmPrefetchPool(bus),
    now,
    ...(opts.idleFallbackMs !== undefined ? { idleFallbackMs: opts.idleFallbackMs } : {}),
    ...(opts.navYieldMs !== undefined ? { navYieldMs: opts.navYieldMs } : {}),
    ...(opts.getConnection ? { getConnection: opts.getConnection } : {}),
    signal: sig,
    ...(ctx.owner !== undefined ? { owner: ctx.owner } : {}),
    onWipe: () => { lastIdleSig = ''; clearHydratedThreads(bus); },
  });

  bindIntentPrefetch({
    host: feed,
    prefetcher: pf,
    resolve: (t, kind) => resolveThreadPrefetchTarget(t, kind, untrack(opts.getSnapshot).graph.messagesById),
    makeTask,
    signal: sig,
  });
  feed.addEventListener('imp-select', (ev) => {
    const raw = (ev as CustomEvent<{ readonly keys?: readonly string[] }>).detail?.keys?.[0]?.trim() ?? '';
    const msgs = untrack(opts.getSnapshot).graph.messagesById;
    const m = raw ? msgs.get(raw) : undefined;
    const rootId = m ? (m.rootId || m.id) : '';
    const root = rootId ? (msgs.get(rootId) ?? m) : undefined;
    const task = root && root.replyCount > 0 ? makeTask(rootId) : null;
    if (task) pf.dwell(task, 'focus');
    else pf.cancelDwell('focus');
  }, { signal: sig });
  const defer = (): void => pf.deferIdle();
  feed.addEventListener('scroll', defer, { capture: true, passive: true, signal: sig });
  feed.addEventListener('wheel', defer, { passive: true, signal: sig });
  feed.addEventListener('keydown', defer, { passive: true, signal: sig });

  const scheduleTop = (force = false): void => {
    if (sig.aborted || !pf.canPrefetch()) { lastIdleSig = ''; return; }
    const snap = untrack(opts.getSnapshot);
    const ch = activeChannelSig.peek();
    const open = activeThreadSig.peek().trim();
    const top = pickTopUnreadThreads(snap.channelMessages, unreadCounts.peek(), open, SWARM_PREFETCH_IDLE_TOP_N);
    const tasks: SwarmPrefetchTask[] = [];
    const parts: string[] = [];
    for (const id of top) {
      const t = makeTask(id);
      if (t) { tasks.push(t); parts.push(`${id}@${threadPrefetchRev(snap, id)}`); }
    }
    const nextSig = `${ch}\0${parts.join(',')}`;
    if (!force && nextSig === lastIdleSig) return;
    lastIdleSig = nextSig;
    pf.scheduleIdle(tasks);
  };

  const syncGateSig = computed<'live' | 'auth' | 'off'>(() => {
    const s = ctx.state.sync?.value;
    return isSwarmAuthBlocked(s) ? 'auth' : ((s?.phase ?? 'live') === 'live' ? 'live' : 'off');
  });
  let prevInChat: boolean | null = null;
  let prevCh: string | null = null;
  let prevThread: string | null = null;
  effect(() => {
    const inChat = inChatSig.value;
    const ch = activeChannelSig.value;
    const th = activeThreadSig.value.trim();
    const counts = unreadCounts.value;
    const snap = opts.getSnapshot();
    const gate = syncGateSig.value;
    void counts;
    void snap.completeness;
    void snap.queryHasMore;
    void snap.queryNextCursor;
    const navChanged = prevInChat !== null && (prevInChat !== inChat || prevCh !== ch || prevThread !== th);
    const keepKey = prevInChat !== null && inChat && prevCh === ch && th && th !== prevThread ? th : undefined;
    prevInChat = inChat;
    prevCh = ch;
    prevThread = th;
    untrack(() => {
      if (!inChat || gate !== 'live') {
        lastIdleSig = '';
        pf.cancelAll(gate === 'auth');
        return;
      }
      if (navChanged) pf.yieldToNavigation(keepKey ? { keepKey } : undefined);
      scheduleTop(navChanged);
    });
  }, { signal: sig, ...(ctx.owner !== undefined ? { owner: ctx.owner } : {}) });

  doc.addEventListener?.('visibilitychange', () => {
    if (!doc.hidden && doc.visibilityState !== 'hidden') scheduleTop(true);
  }, { signal: sig });

  return pf;
}

registerEmbedPoolApi({ createPooledChatEmbed, createSandboxedEmbedFrame });
