// Document-wide LRU pool for sandboxed chat `<imp-frame>` embeds across split `swarm.feed` + `swarm.thread`.
// Caps concurrent live iframes/MessageChannels to `MAX_LIVE_CHAT_EMBED_FRAMES`, preserving measured heights
// across eviction and supporting explicit click/keyboard activation with zero module-scope DOM access.

import type {ImpButton} from '@imp/components/button.js';
import type {FrameHostBridge, ImpFrame} from '@imp/components/frame.js';
import type {IconName, ImpIcon} from '@imp/components/icon.js';
import type {Capability, CapabilityManifest} from '@imp/core/doors.js';
import {
  createPrefetchScheduler,
  type LookaheadOptions,
  type PrefetchClient,
  type PrefetchContext,
  type PrefetchIntentSource,
  type PrefetchScheduler,
} from '@imp/core/prefetch.js';
import {type ReadonlySignal, computed, effect, untrack} from '@imp/core/reactive.js';
import type {WidgetContext} from '@imp/core/widgets.js';

import {
  type SwarmCachePartition,
  type SwarmOfflineCacheLike,
  type SwarmScopeWipeReason,
  cacheMatchesStore,
  formatSwarmPartitionKey,
  getSharedOfflineCache,
  getSharedPrefetch,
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
import {buildFeedPageUrl} from './history_cache.js';
import {
  SWARM_PREFETCH_FRESH_MS,
  SWARM_PREFETCH_THREAD_LIMIT,
  type SwarmPrefetchDwellSource,
  clearHydratedThreads,
  peekWarmThread,
  recordHydratedThread,
  recordWarmThread,
  resolveThreadPrefetchTarget,
  retainWarmThreadLru,
  trackInflightWarmThread,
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

/** Escape chord forwarded out of a sandboxed `<imp-frame>` (global shortcuts bubble to Workbench). */
export interface FrameChordDetail {
  readonly chord: 'Escape';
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

const EMBED_FRAME_CAPABILITIES: CapabilityManifest = Object.freeze({
  capabilities: Object.freeze<Capability[]>([]),
  tainted: true,
});
let embedFrameModP: Promise<unknown> | null = null;
function ensureEmbedFrameDefined(): void {
  if (typeof customElements === 'undefined' || customElements.get('imp-frame')) return;
  const p = (embedFrameModP ??= import('@imp/components/frame.js').catch(() => {
    if (embedFrameModP === p) embedFrameModP = null;
  }));
  void p;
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
  ensureEmbedFrameDefined();
  const frame = doc.createElement('imp-frame') as ImpFrame;
  frame.className = 'swarm-embed-frame';
  frame.dataset['embedKind'] = kind;
  frame.title = title;
  frame.protocol = 'imp';
  frame.capabilities = EMBED_FRAME_CAPABILITIES;
  frame.maxHeight = maxHeight;
  if (hooks.frameBridge) frame.hostBridge = hooks.frameBridge;

  const payload = buildSandboxFramePayload(kind, rawHtml, { maxHeight });
  if (!hooks.signal.aborted) {
    frame.addEventListener('imp-frame-chord', (ev) => {
      if (hooks.signal.aborted) return;
      const chord = (ev as CustomEvent<{ readonly chord?: unknown }>).detail?.chord;
      if (chord === 'Escape') {
        hooks.onFrameChord({ chord, frame, event: ev });
      }
    });
  }

  frame.srcHtml = payload.srcHtml;
  frame.srcModule = payload.srcModule;
  return frame;
}

// Swarm speculative prefetch wiring backed by the shared `@imp/core/prefetch` governor.

type EffectOwner = NonNullable<Parameters<typeof effect>[1]>['owner'];

/** Single speculative prefetch unit routed through `@imp/core/prefetch`. */
export interface SwarmPrefetchTask {
  readonly key: string;
  readonly domain?: string;
  readonly isFresh?: () => boolean;
  readonly run: (ctx: PrefetchContext, hasFetch: boolean) => Promise<unknown> | unknown;
}

/** Options configuring a widget-scoped `@imp/core/prefetch` binding. */
export interface SwarmPrefetchScopeOptions {
  readonly doc?: Pick<Document, 'hidden' | 'visibilityState'> & Partial<Pick<EventTarget, 'addEventListener'>>;
  readonly sync?: ReadonlySignal<{
    readonly storeId?: string;
    readonly phase?: string;
    readonly storeEpoch?: number;
    readonly authRequired?: boolean;
  }> | undefined;
  readonly getStoreId: () => string;
  readonly getViewer?: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getCache?: () => SwarmOfflineCacheLike | null;
  readonly isPaused?: () => boolean;
  readonly prefetch?: PrefetchScheduler;
  readonly client?: PrefetchClient;
  readonly now?: () => number;
  readonly signal: AbortSignal;
  readonly owner?: EffectOwner;
  readonly onWipe?: (reason: SwarmScopeWipeReason) => void;
}

/** Widget-scoped handle over the shared `@imp/core/prefetch` scheduler (cancels only its own keys). */
export interface SwarmPrefetchBinding {
  readonly scheduler: PrefetchScheduler;
  readonly hasFetch: boolean;
  canPrefetch(): boolean;
  intent(task: SwarmPrefetchTask, source: PrefetchIntentSource): boolean;
  lookahead(task: SwarmPrefetchTask, opts?: Omit<LookaheadOptions, 'domain'>): boolean;
  cancelSource(source?: SwarmPrefetchDwellSource, key?: string): void;
  cancel(key?: string): void;
  consume(key: string): void;
  dispose(): void;
}

/** Binds a Swarm widget to the host `@imp/core/prefetch` scheduler (or an owned standalone fallback). */
export function bindSwarmPrefetchScope(opts: SwarmPrefetchScopeOptions): SwarmPrefetchBinding {
  const { doc, sync, signal: sig } = opts;
  const shared = opts.prefetch ?? getSharedPrefetch();
  const readScope = () => untrack(() => {
    const c = opts.getCache ? opts.getCache() : null;
    const sid = opts.getStoreId().trim() || sync?.peek().storeId?.trim() || 'default';
    const part = resolveSwarmPartition(c, sid, opts.getPartition?.());
    const viewer = opts.getViewer?.() ?? '';
    return { instanceId: part.instanceId, principal: part.principalHash || viewer, storeId: part.storeId };
  });
  const scheduler = shared ?? createPrefetchScheduler({
    client: opts.client,
    ...(opts.now ? { now: opts.now } : {}),
    scope: readScope(),
  });
  const hasFetch = Boolean(shared || opts.client);
  const ownedKeys = new Set<string>();
  const bySource = new Map<SwarmPrefetchDwellSource, string>();
  let promoted = '';
  let disposed = false;

  const isAllowed = (): boolean => {
    if (disposed || sig.aborted || opts.isPaused?.()) return false;
    if (doc && (doc.hidden || doc.visibilityState === 'hidden')) return false;
    const s = sync?.peek();
    return !isSwarmAuthBlocked(s) && (s?.phase ?? 'live') === 'live';
  };
  const cancel = (key?: string): void => {
    if (key !== undefined) {
      ownedKeys.delete(key);
      if (promoted === key) promoted = '';
      for (const [src, k] of bySource) if (k === key) bySource.delete(src);
      scheduler.cancel(key);
      return;
    }
    const keys = [...ownedKeys].reverse();
    ownedKeys.clear();
    bySource.clear();
    promoted = '';
    for (const k of keys) scheduler.cancel(k);
  };
  const cancelSource = (source?: SwarmPrefetchDwellSource, key?: string): void => {
    const srcs: readonly SwarmPrefetchDwellSource[] = source ? [source] : ['pointer', 'focus'];
    for (const src of srcs) {
      const k = bySource.get(src);
      if (!k || (key !== undefined && k !== key)) continue;
      bySource.delete(src);
      if (k !== promoted && ![...bySource.values()].includes(k)) {
        ownedKeys.delete(k);
        scheduler.cancel(k);
      }
    }
  };
  const consume = (key: string): void => {
    if (!key) return;
    void scheduler.consume(key);
    ownedKeys.delete(key);
    if (promoted === key) promoted = '';
    for (const [src, k] of bySource) if (k === key) bySource.delete(src);
  };
  const wrapRun = (task: SwarmPrefetchTask) => (pCtx: PrefetchContext): Promise<unknown> | undefined => {
    if (!ownedKeys.has(task.key) || !isAllowed() || task.isFresh?.()) { ownedKeys.delete(task.key); return undefined; }
    return Promise.resolve(task.run(pCtx, hasFetch)).finally(() => {
      ownedKeys.delete(task.key);
      if (promoted === task.key) promoted = '';
    });
  };
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    cancel();
    if (!shared) scheduler.dispose();
  };

  watchSwarmCacheScope({
    sync,
    getStoreId: opts.getStoreId,
    ...(opts.getViewer ? { getViewer: opts.getViewer } : {}),
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
    ...(opts.getCache ? { getCache: opts.getCache } : {}),
    signal: sig,
    ...(opts.owner !== undefined ? { owner: opts.owner } : {}),
    onWipe: (reason) => {
      cancel();
      if (!shared && !disposed) {
        if (reason === 'auth') scheduler.setAuthState('expired');
        else if (reason !== 'unmount') {
          if (!scheduler.setScope(readScope())) {
            scheduler.setAuthState('unverified');
            scheduler.setAuthState('authenticated');
          }
        }
      }
      opts.onWipe?.(reason);
    },
    onLive: () => {
      if (!shared && !disposed && !isSwarmAuthBlocked(sync?.peek())) {
        scheduler.setAuthState('authenticated');
      }
    },
  });
  doc?.addEventListener?.('visibilitychange', () => {
    if (doc.hidden || doc.visibilityState === 'hidden') cancel();
  }, { signal: sig });
  if (sig.aborted) dispose();
  else sig.addEventListener('abort', dispose, { once: true });

  return {
    scheduler,
    hasFetch,
    canPrefetch: isAllowed,
    intent(task, source) {
      if (!isAllowed() || task.isFresh?.()) return false;
      const src: SwarmPrefetchDwellSource | null = source === 'hover' ? 'pointer' : source === 'keyboard' ? 'focus' : null;
      if (src) {
        const prev = bySource.get(src);
        if (prev && prev !== task.key) cancelSource(src);
        if (prev === task.key && ownedKeys.has(task.key)) return true;
      } else {
        promoted = task.key;
      }
      const had = ownedKeys.has(task.key);
      ownedKeys.add(task.key);
      const ok = scheduler.intent(task.key, wrapRun(task), { source, domain: task.domain });
      if (ok) {
        if (src) bySource.set(src, task.key);
      } else {
        if (!had) ownedKeys.delete(task.key);
        if (!src && promoted === task.key) promoted = '';
      }
      return ok;
    },
    lookahead(task, lo) {
      if (!isAllowed() || task.isFresh?.()) return false;
      const had = ownedKeys.has(task.key);
      ownedKeys.add(task.key);
      const ok = scheduler.lookahead(task.key, wrapRun(task), { ...lo, domain: task.domain });
      if (!ok && !had) ownedKeys.delete(task.key);
      return ok;
    },
    cancelSource,
    cancel,
    consume,
    dispose,
  };
}

/** Binds delegated hover/keyboard dwell and `0 ms` primary `pointerdown` intent listeners onto `host`. */
export function bindIntentPrefetch(opts: {
  readonly host: EventTarget;
  readonly binding: SwarmPrefetchBinding;
  readonly resolve: (target: EventTarget | null, kind: SwarmPrefetchDwellSource) => string;
  readonly makeTask: (key: string) => SwarmPrefetchTask | null;
  readonly signal: AbortSignal;
}): void {
  const { host, binding, resolve, makeTask, signal: sig } = opts;
  if (sig.aborted) return;
  const lo = { passive: true, signal: sig };
  const arm = (target: EventTarget | null, kind: SwarmPrefetchDwellSource): void => {
    const k = resolve(target, kind);
    const t = k ? makeTask(k) : null;
    if (t) binding.intent(t, kind === 'pointer' ? 'hover' : 'keyboard');
    else binding.cancelSource(kind);
  };
  const leave = (ev: Event, kind: SwarmPrefetchDwellSource): void => {
    const k = resolve(ev.target, kind);
    if (!k) return;
    const rel = (ev as { readonly relatedTarget?: EventTarget | null }).relatedTarget ?? null;
    if (resolve(rel, kind) !== k) binding.cancelSource(kind);
  };
  host.addEventListener('pointerover', (ev) => {
    if ((ev as Partial<PointerEvent>).pointerType === 'touch') return;
    arm(ev.target, 'pointer');
  }, lo);
  host.addEventListener('pointerout', (ev) => leave(ev, 'pointer'), lo);
  host.addEventListener('pointerleave', () => binding.cancelSource('pointer'), lo);
  host.addEventListener('pointerdown', (ev) => {
    const btn = (ev as Partial<PointerEvent>).button;
    if (btn !== undefined && btn !== 0) return;
    const k = resolve(ev.target, 'pointer');
    if (!k) return;
    const t = makeTask(k);
    if (t) binding.intent(t, 'pointerdown');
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

/** Creates a partition-fenced thread-history prefetch task factory (`<= 75` replies) warming L1 LRU + `offline_cache`. */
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
  readonly onConsume?: (key: string) => void;
}): (rootId: string) => SwarmPrefetchTask | null {
  const { bus, api, signal: sig, now } = opts;
  const limit = Math.max(1, Math.min(SWARM_PREFETCH_THREAD_LIMIT, Math.trunc(opts.limit)));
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
    const env0 = envOf();
    const rawSid = env0.scSid || env0.part.storeId;
    const urlSid = rawSid && rawSid !== 'default' ? rawSid : '';
    const key = buildFeedPageUrl({ kind: 'thread', threadRootId: rootId, ...(urlSid ? { storeId: urlSid } : {}) }, null, limit);
    return {
      key,
      domain: `thread:${rootId}`,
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
      async run(pCtx, hasFetch) {
        const reqSig = pCtx.signal;
        const before = envOf();
        const myEpoch = getSwarmWipeEpoch();
        const rev = threadPrefetchRev(untrack(opts.getSnapshot), rootId);
        const scope: HistoryScope = { kind: 'thread', threadRootId: rootId, ...(before.scSid ? { storeId: before.scSid } : {}) };
        const onPromote = (): void => {
          if (opts.onConsume) opts.onConsume(key);
          else void getSharedPrefetch()?.consume(key);
        };
        const pageP = api.fetchPage({
          scope, cursor: null, limit, signal: reqSig, priority: 'low',
          ...(hasFetch ? { fetch: pCtx.fetch, onPromote } : {}),
        });
        trackInflightWarmThread(bus, before.pKey, historyScopeKey(scope), pageP, onPromote);
        const page = await pageP;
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
  SWARM_PREFETCH_FRESH_MS,
  SWARM_PREFETCH_THREAD_LIMIT,
  resolveThreadPrefetchTarget,
  warmThreadLruSize,
};

const INACTIVE_PANE_SEL = '[hidden],[data-pane-inactive="true"],[data-detail-hidden="true"]';

/** Wires `@imp/core/prefetch` thread-root intent (`<= 75` replies) and feed-tail lookahead on `swarm.feed`. */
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
  readonly getStoreId: () => string;
  readonly getViewer: () => string;
  readonly getPartition?: () => Partial<SwarmCachePartition> | undefined;
  readonly getCache?: () => SwarmOfflineCacheLike | null;
  readonly getSnapshot: () => FeedPrefetchSnapshot;
  readonly canFetch?: () => boolean;
  readonly pageSize?: number;
  readonly prefetch?: PrefetchScheduler;
  readonly now?: () => number;
  readonly initialPointerDownTarget?: EventTarget | null;
}): SwarmPrefetchBinding {
  const { doc, wrap, feed, ctx, bus, history, inChatSig, activeThreadSig, activeChannelSig } = opts;
  const sig = ctx.signal;
  const limit = Math.max(1, Math.min(SWARM_PREFETCH_THREAD_LIMIT, Math.trunc(opts.pageSize ?? SWARM_PREFETCH_THREAD_LIMIT)));
  const now = opts.now ?? (() => Date.now());
  const cacheOf = (): SwarmOfflineCacheLike | null =>
    opts.getCache ? opts.getCache() : (history.hasCache === false ? null : getSharedOfflineCache());
  retainWarmThreadLru(bus, sig);

  const isInactive = (): boolean =>
    !inChatSig.peek() || Boolean(wrap.hidden || wrap.closest?.(INACTIVE_PANE_SEL));
  const urlSidOf = (): string => untrack(() => {
    const sid = opts.getStoreId().trim() || ctx.state.sync?.peek().storeId?.trim() || 'default';
    return sid !== 'default' ? sid : '';
  });
  const threadKeyOf = (rootId: string): string => {
    const sid = urlSidOf();
    return buildFeedPageUrl({ kind: 'thread', threadRootId: rootId, ...(sid ? { storeId: sid } : {}) }, null, limit);
  };

  const pf = bindSwarmPrefetchScope({
    doc,
    sync: ctx.state.sync,
    getStoreId: opts.getStoreId,
    getViewer: opts.getViewer,
    ...(opts.getPartition ? { getPartition: opts.getPartition } : {}),
    getCache: cacheOf,
    isPaused: isInactive,
    ...(opts.prefetch ? { prefetch: opts.prefetch } : {}),
    ...(history.api.client ? { client: history.api.client } : {}),
    now,
    signal: sig,
    ...(ctx.owner !== undefined ? { owner: ctx.owner } : {}),
    onWipe: () => { clearHydratedThreads(bus); },
  });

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
    onConsume: (k) => pf.consume(k),
  });

  bindIntentPrefetch({
    host: feed,
    binding: pf,
    resolve: (t, kind) => resolveThreadPrefetchTarget(t, kind, untrack(opts.getSnapshot).graph.messagesById),
    makeTask,
    signal: sig,
  });
  if (opts.initialPointerDownTarget) {
    const k = resolveThreadPrefetchTarget(opts.initialPointerDownTarget, 'pointer', untrack(opts.getSnapshot).graph.messagesById);
    const t = k ? makeTask(k) : null;
    if (t) pf.intent(t, 'pointerdown');
  }
  feed.addEventListener('imp-select', (ev) => {
    const raw = (ev as CustomEvent<{ readonly keys?: readonly string[] }>).detail?.keys?.[0]?.trim() ?? '';
    const msgs = untrack(opts.getSnapshot).graph.messagesById;
    const m = raw ? msgs.get(raw) : undefined;
    const rootId = m ? (m.rootId || m.id) : '';
    const root = rootId ? (msgs.get(rootId) ?? m) : undefined;
    const task = root && root.replyCount > 0 ? makeTask(rootId) : null;
    if (task) pf.intent(task, 'keyboard');
    else pf.cancelSource('focus');
  }, { signal: sig });

  // Feed-tail lookahead (within 1.5 viewports of the older-history top edge), deferred to rAF.
  let tailRaf = 0;
  let tailTarget: EventTarget | null = null;
  let lastTailKey = '';
  const win = doc.defaultView;
  const checkTailLookahead = (): void => {
    tailRaf = 0;
    const el = tailTarget as Partial<HTMLElement> | null;
    tailTarget = null;
    if (sig.aborted || !el || typeof el.scrollTop !== 'number' || typeof el.clientHeight !== 'number') return;
    const hs = history.state.peek();
    if (!hs.hasMore || !hs.cursor || hs.loading) return;
    const ch = activeChannelSig.peek() || MAIN_CHANNEL;
    const scSid = untrack(() => opts.getStoreId().trim());
    const scope: HistoryScope = { kind: 'channel', channel: ch, ...(scSid ? { storeId: scSid } : {}) };
    const sid = urlSidOf();
    const key = buildFeedPageUrl({ kind: 'channel', channel: ch, ...(sid ? { storeId: sid } : {}) }, hs.cursor, DEFAULT_HISTORY_PAGE_SIZE);
    if (key === lastTailKey) return;
    const cursor = hs.cursor;
    if (pf.lookahead({
      key,
      domain: `feed:${ch}`,
      isFresh: () => Boolean(history.api.peekPage?.({ scope, cursor, limit: DEFAULT_HISTORY_PAGE_SIZE })),
      run: (pCtx, hasFetch) => history.api.fetchPage({
        scope, cursor, limit: DEFAULT_HISTORY_PAGE_SIZE, signal: pCtx.signal, priority: 'low',
        ...(hasFetch ? { fetch: pCtx.fetch, onPromote: () => pf.consume(key) } : {}),
      }),
    }, { remaining: el.scrollTop, viewport: el.clientHeight })) {
      lastTailKey = key;
    }
  };
  feed.addEventListener('scroll', (ev) => {
    pf.cancelSource('pointer');
    if (!history.state.peek().hasMore || tailRaf) return;
    tailTarget = ev.target;
    if (win?.requestAnimationFrame) tailRaf = win.requestAnimationFrame(checkTailLookahead);
  }, { capture: true, passive: true, signal: sig });
  sig.addEventListener('abort', () => { if (tailRaf && win?.cancelAnimationFrame) win.cancelAnimationFrame(tailRaf); }, { once: true });

  const syncGateSig = computed<'live' | 'off'>(() => {
    const s = ctx.state.sync?.value;
    return !isSwarmAuthBlocked(s) && (s?.phase ?? 'live') === 'live' ? 'live' : 'off';
  });
  let prevInChat: boolean | null = null;
  let prevCh: string | null = null;
  let prevThread: string | null = null;
  effect(() => {
    const inChat = inChatSig.value;
    const ch = activeChannelSig.value;
    const th = activeThreadSig.value.trim();
    const gate = syncGateSig.value;
    const navChanged = prevInChat !== null && (prevInChat !== inChat || prevCh !== ch || prevThread !== th);
    const openedThread = prevInChat !== null && inChat && prevCh === ch && th && th !== prevThread ? th : '';
    const changedCh = prevCh !== null && ch !== prevCh;
    prevInChat = inChat;
    prevCh = ch;
    prevThread = th;
    untrack(() => {
      if (!inChat || gate !== 'live') { pf.cancel(); return; }
      if (openedThread) pf.consume(threadKeyOf(openedThread));
      if (changedCh) lastTailKey = '';
      if (navChanged) pf.cancel();
    });
  }, { signal: sig, ...(ctx.owner !== undefined ? { owner: ctx.owner } : {}) });

  return pf;
}

registerEmbedPoolApi({ createPooledChatEmbed, createSandboxedEmbedFrame });

