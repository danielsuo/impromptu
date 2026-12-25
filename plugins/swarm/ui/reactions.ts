// swarm reactions — Tap-and-hold quick-reaction pill, categorized searchable emoji picker
// (popover / mobile bottom-sheet), and inline timestamp-adjacent reaction chips (100% OSS-pure).

import type { ImpClient } from '@imp/core/host/client.js';
import { attachFloating } from '@imp/core/floating.js';
import { formatDate } from '@imp/core/format.js';
import { type ReadonlySignal, computed, effect, reconcileKeyed, signal } from '@imp/core/reactive.js';
import type { CommitOp, QueryResult, QueryResult as StateQueryResult, TableRowRecord } from '@imp/core/state.js';
import { type SurfaceLongPressHandle, attachSurfaceLongPress, isUnoccupiedSurface } from '@imp/components/message_helpers.js';
import { attachKeyboardScrollAnchor, readVisualViewportInsets } from '@imp/components/scroll_helpers.js';
import { showToast } from '@imp/components/toast.js';
import { type AnyUiState, type OptimisticSlotStore, createOptimisticSlotStore } from './bus.js';
import { queryTableSafe } from './bus.js';
import { EMPTY_RX_QR, applyEmbeddedReactionPage, bindEmbeddedReactionDelta, getEmbeddedReactionHub } from './history_cache.js';
import { bindClientImage } from './history.js';
import { collectPendingReactionKeys, reactionCoalesceKey, submitReactionTx } from './outbox.js';
import {
  MAX_RECENT_REACTIONS,
  type MergedReactionCatalog,
  type OptimisticReaction,
  type ReactionCatalogItem,
  type ReactionSummary,
  SKIN_TONES,
  TABLE_REACTION_CATALOG,
  mergeReactionCatalog,
  TABLE_MESSAGE_REACTIONS,
  applySkinTone,
  defaultCustomShortcode,
  formatReactorLabel,
  isViewerActor,
  normalizeSkinTone,
  parseReactionRow,
  reactionRowPk,
  sanitizeReactionImageUrl,
  sanitizeReactionLabel,
  searchEmojiCatalog,
  summarizeReactions,
  validateReactionKey,
} from './emoji_catalog.js';
import { formatHumanPrincipal } from './tokens.js';

export * from './emoji_catalog.js';

/** Touch tap-and-hold duration (ms) before opening the floating quick-reaction bar. */
export const LONG_PRESS_MS = 450;
/** Maximum pointer travel (px) before a pending touch long-press cancels for native scrolling. */
export const LONG_PRESS_MOVE_PX = 9;
const CONTEXT_MENU_GUARD_MS = 300;
const POST_PRESS_SUPPRESS_MS = 650;
const SHEET_MAX_WIDTH_PX = 600;
const GRID_COLS = 8;
const SVG_NS = 'http://www.w3.org/2000/svg';

const ROW_PROSE_SELECTOR = 'imp-markdown,.imp-message-body,.swarm-msg-md,.swarm-msg-body';
const ROW_IGNORE_SELECTOR =
  '.swarm-mention-chip,.swarm-link-chip,.swarm-aux-chip,' +
  '.swarm-att-thumb,.swarm-msg-attachments>*,.swarm-embed-frame,' +
  '.swarm-rx-chip,.swarm-rx-trigger,.swarm-rx-bar,.swarm-rx-picker,.swarm-row-actions,' +
  '.swarm-reply-bar,.swarm-reply-action,.swarm-entry-actions,.swarm-entry-status,.swarm-fail-bar,.swarm-outbox-bar';

/** True when `(x, y)` hits unoccupied `.swarm-entry` chrome rather than text glyphs or sub-elements. */
export function isRowLongPressSurface(article: Element, target: EventTarget | null, x: number, y: number): boolean {
  return isUnoccupiedSurface(article, target, x, y, {
    ignoreSelector: ROW_IGNORE_SELECTOR,
    proseSelector: ROW_PROSE_SELECTOR,
  });
}

interface SharedReactionStore {
  readonly rxQuery: ReadonlySignal<QueryResult<TableRowRecord>>;
  readonly catalog: ReadonlySignal<MergedReactionCatalog>;
  readonly ensureCatalog: () => void;
  readonly opt: OptimisticSlotStore<OptimisticReaction>;
  readonly ac: AbortController;
  refs: number;
}

const SHARED_STORES = new WeakMap<object, SharedReactionStore>();

function acquireSharedStore(state: AnyUiState, sig: AbortSignal, hubKey?: object): SharedReactionStore {
  const ownerKey = hubKey ?? (state.sync as unknown as object | undefined) ?? (state as unknown as object);
  let shared = SHARED_STORES.get(ownerKey);
  if (!shared) {
    const ac = new AbortController(), h = getEmbeddedReactionHub(hubKey ?? state);
    const tbl = (table: string, col: string, dir: 'asc' | 'desc') =>
      queryTableSafe(state, { kind: 'table', table, orderBy: [{ col, dir }], limit: 200 }, ac.signal) as unknown as ReadonlySignal<StateQueryResult<TableRowRecord>>;
    const rxQuery = h ? h.rxSig : tbl(TABLE_MESSAGE_REACTIONS, 'created_at', 'desc');
    const catRef = signal<ReadonlySignal<StateQueryResult<TableRowRecord>>>({ value: EMPTY_RX_QR, peek: () => EMPTY_RX_QR });
    let loaded = false;
    const ensureCatalog = (): void => { if (!loaded && !ac.signal.aborted) { loaded = true; catRef.value = tbl(TABLE_REACTION_CATALOG, 'sort_order', 'asc'); } };
    const catalog = computed<MergedReactionCatalog>(() => {
      const live = h ? h.catSig.value : EMPTY_RX_QR.items;
      if (!loaded && rxQuery.value.items.some((r) => {
        const k = String(r.fields['reaction_key'] ?? '');
        return k.startsWith('custom:') && !String(r.fields['image_url'] ?? '').trim() && !live.some((c) => c.fields['reaction_key'] === k);
      })) queueMicrotask(ensureCatalog);
      const base = catRef.value.value.items;
      return mergeReactionCatalog(!live.length ? base : !base.length ? live : [...new Map([...base, ...live].map((r) => [r.pk, r])).values()]);
    });
    shared = { rxQuery, catalog, ensureCatalog, opt: createOptimisticSlotStore<OptimisticReaction>(state), ac, refs: 0 };
    SHARED_STORES.set(ownerKey, shared);
  }
  const active = shared;
  active.refs += 1;
  sig.addEventListener('abort', () => {
    active.refs -= 1;
    if (active.refs <= 0 && SHARED_STORES.get(ownerKey) === active) {
      SHARED_STORES.delete(ownerKey);
      active.ac.abort();
    }
  }, { once: true });
  return active;
}

function makeSvgIcon(doc: Document, paths: readonly string[], size = 14): SVGSVGElement {
  const svg = doc.createElementNS(SVG_NS, 'svg');
  svg.setAttribute('viewBox', '0 0 24 24');
  svg.setAttribute('width', String(size));
  svg.setAttribute('height', String(size));
  svg.setAttribute('fill', 'none');
  svg.setAttribute('stroke', 'currentColor');
  svg.setAttribute('stroke-width', '1.75');
  svg.setAttribute('stroke-linecap', 'round');
  svg.setAttribute('stroke-linejoin', 'round');
  svg.setAttribute('aria-hidden', 'true');
  svg.setAttribute('focusable', 'false');
  for (const d of paths) {
    const p = doc.createElementNS(SVG_NS, 'path');
    p.setAttribute('d', d);
    svg.appendChild(p);
  }
  return svg;
}

const SMILE_PLUS_PATHS = [
  'M22 11v1a10 10 0 1 1-9-10',
  'M8 14s1.5 2 4 2 4-2 4-2',
  'M9 9h.01',
  'M15 9h.01',
  'M16 5h6',
  'M19 2v6',
] as const;
const PLUS_PATHS = ['M5 12h14', 'M12 5v14'] as const;
const SEARCH_PATHS = ['M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16Z', 'm21 21-4.3-4.3'] as const;
const CLOCK_PATHS = ['M12 22a10 10 0 1 0 0-20 10 10 0 0 0 0 20Z', 'M12 6v6l4 2'] as const;

function topOn(el: HTMLElement): void {
  try {
    if (typeof el.showPopover === 'function' && !el.matches(':popover-open')) el.showPopover();
  } catch { /* fallback to fixed CSS */ }
}

function topOff(el: HTMLElement): void {
  try {
    if (typeof el.hidePopover === 'function' && el.matches(':popover-open')) el.hidePopover();
  } catch { /* noop */ }
}

function createReactionGlyph(
  doc: Document,
  key: string,
  kind: 'unicode' | 'custom',
  label: string,
  imageUrl: string,
  client?: ImpClient,
  signal?: AbortSignal,
): HTMLElement {
  if (kind === 'custom') {
    const alt = label || defaultCustomShortcode(key);
    const mkFb = (): HTMLSpanElement => Object.assign(doc.createElement('span'), { className: 'swarm-rx-fallback', textContent: alt });
    const safe = sanitizeReactionImageUrl(imageUrl);
    if (safe) {
      const img = Object.assign(doc.createElement('img'), {
        className: 'swarm-rx-img', alt, loading: 'lazy' as const, decoding: 'async' as const, draggable: false,
      });
      const onErr = (): void => img.replaceWith(mkFb());
      img.addEventListener('error', onErr, { once: true });
      if (bindClientImage(img, safe, client, signal, undefined, onErr)) return img;
    }
    return mkFb();
  }
  const span = doc.createElement('span');
  span.className = 'swarm-rx-glyph';
  span.setAttribute('aria-hidden', 'true');
  span.textContent = key;
  return span;
}

function stripSignature(list: readonly ReactionSummary[] | undefined, selfId: string): string {
  if (!list || list.length === 0) return '';
  let s = `${selfId}|`;
  for (const r of list) {
    s += `${r.key}\x01${r.count}\x01${r.viewerReacted ? 1 : 0}\x01${r.label}\x01${r.imageUrl}\x01${r.actors.join(',')}\x02`;
  }
  return s;
}

function readRecents(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  for (const v of raw) {
    if (typeof v !== 'string') continue;
    const ok = validateReactionKey(v);
    if (ok && !out.includes(ok.key)) out.push(ok.key);
    if (out.length >= MAX_RECENT_REACTIONS) break;
  }
  return out;
}

function prefersReducedMotion(win: Window | null): boolean {
  try { return Boolean(win?.matchMedia?.('(prefers-reduced-motion: reduce)').matches); } catch { return false; }
}

interface MountedRowSlot {
  readonly article: HTMLElement;
  readonly strip: HTMLSpanElement;
  readonly chipsHost: HTMLSpanElement;
  readonly compactTime: HTMLTimeElement | null;
  readonly trigger: HTMLButtonElement;
  readonly createdAt: number;
  everConnected: boolean;
  lastSig: string;
}

export interface SwarmReactionsController {
  attachRow(article: HTMLElement, info: { readonly id: string; readonly createdAt: number; readonly compact: boolean; readonly canReact: boolean }): void;
  toggle(messageId: string, reactionKey: string, meta?: { readonly label?: string; readonly imageUrl?: string }): Promise<boolean>;
  openQuickBar(messageId: string, anchor: HTMLElement, opts?: { readonly point?: { readonly x: number; readonly y: number }; readonly focusFirst?: boolean; readonly returnFocus?: HTMLElement | null }): void;
  openPicker(messageId: string, anchor: HTMLElement, opts?: { readonly returnFocus?: HTMLElement | null }): void;
  close(restoreFocus?: boolean): void;
  isOpen(): boolean;
}

export interface CreateReactionsOptions {
  readonly host: HTMLElement;
  readonly state: AnyUiState;
  readonly hubKey?: object;
  readonly getSelfId: () => string;
  readonly selfIdSignal?: ReadonlySignal<string>;
  readonly client?: ImpClient;
  readonly signal: AbortSignal;
}

/** Creates a reaction controller bound to one `swarm.feed` or `swarm.thread` host element. */
export function createSwarmReactionsController(opts: CreateReactionsOptions): SwarmReactionsController {
  const { host, state, signal: sig } = opts;
  const doc = host.ownerDocument;
  const win = doc.defaultView;
  const shared = acquireSharedStore(state, sig, opts.hubKey);

  const recentsSig = state.local<string[]>('persisted', 'swarm.reactions.recents', []);
  const skinToneSig = state.local<string>('persisted', 'swarm.reactions.skinTone', '');

  const summariesSig = computed(() => {
    const selfId = opts.selfIdSignal ? opts.selfIdSignal.value : opts.getSelfId();
    return summarizeReactions(
      shared.rxQuery.value.items,
      selfId,
      shared.opt.values.value,
      shared.catalog.value.byKey,
    );
  });

  const mounted = new Map<string, Set<MountedRowSlot>>();

  const recordRecent = (key: string): void => {
    const cur = readRecents(recentsSig.peek());
    const next = [key, ...cur.filter((k) => k !== key)].slice(0, MAX_RECENT_REACTIONS);
    try { recentsSig.value = next; } catch { /* tainted */ }
  };

  const setSkinTone = (mod: string): void => {
    const clean = normalizeSkinTone(mod);
    try { skinToneSig.value = clean; } catch { /* tainted */ }
  };

  const viewerReactedKeys = (messageId: string): Set<string> => {
    const set = new Set<string>();
    const list = summariesSig.peek().get(messageId);
    if (list) for (const r of list) if (r.viewerReacted) set.add(r.key);
    return set;
  };

  const findExistingViewerPks = (messageId: string, key: string, selfId: string): string[] => {
    const pks: string[] = [];
    for (const rec of shared.rxQuery.peek().items) {
      const r = parseReactionRow(rec);
      if (r && r.messageId === messageId && r.key === key && isViewerActor(r.actor, selfId)) {
        pks.push(r.pk);
      }
    }
    return pks;
  };

  const opt = shared.opt;
  const reconcileOptimistic = (qr: QueryResult<TableRowRecord>, selfId: string): void => {
    if (!opt.values.peek().size) return;
    const present = new Set<string>();
    for (const rec of qr.items) {
      const r = parseReactionRow(rec);
      if (r && isViewerActor(r.actor, selfId)) present.add(`${r.messageId}\0${r.key}`);
    }
    opt.reconcile(qr, (k, v) => present.has(k) === v.desired, sig);
  };

  const toggle = (
    messageId: string,
    rawKey: string,
    meta?: { readonly label?: string; readonly imageUrl?: string },
  ): Promise<boolean> => {
    const msgId = messageId.trim();
    const valid = validateReactionKey(rawKey);
    if (!msgId || !valid || sig.aborted) return Promise.resolve(false);
    const selfId = opts.getSelfId();
    const actor = formatHumanPrincipal(selfId, selfId);
    const { key, kind } = valid;
    const slotKey = `${msgId}\0${key}`;
    const cat = shared.catalog.peek().byKey.get(key);
    const label = sanitizeReactionLabel(meta?.label)
      || (kind === 'custom' ? (cat?.shortcode || defaultCustomShortcode(key)) : '');
    const imageUrl = kind === 'custom'
      ? (sanitizeReactionImageUrl(meta?.imageUrl) || cat?.imageUrl || '')
      : '';

    const currentlyReacted = viewerReactedKeys(msgId).has(key);
    const desired = !currentlyReacted;
    const createdAt = Date.now();
    const gen = (opt.generations.get(slotKey) ?? 0) + 1;
    opt.generations.set(slotKey, gen);

    opt.set(slotKey, { messageId: msgId, key, kind, actor, desired, label, imageUrl, createdAt });

    const prev = opt.queues.get(slotKey) ?? Promise.resolve();
    let markEnqueued: () => void = () => {};
    const enqueued = new Promise<void>((r) => { markEnqueued = r; });
    const run = prev.then(async (): Promise<boolean> => {
      const pk = reactionRowPk(msgId, actor, key);
      const ops: CommitOp[] = [];
      if (desired) {
        ops.push({
          TablePut: {
            table: TABLE_MESSAGE_REACTIONS,
            pk,
            values: {
              id: pk,
              message_id: msgId,
              actor,
              reaction_key: key,
              label,
              image_url: imageUrl,
              source: 'local',
              external_id: '',
              created_at: createdAt,
            },
            silent: false,
          },
        });
      } else {
        const existingPks = findExistingViewerPks(msgId, key, selfId);
        const targets = existingPks.length > 0 ? existingPks : [pk];
        for (const delPk of targets) {
          ops.push({ TableDelete: { table: TABLE_MESSAGE_REACTIONS, pk: delPk, silent: false } });
        }
      }
      const ok = await submitReactionTx({
        state,
        msgId,
        reactionKey: key,
        ops,
        createdAt,
        onEnqueued: markEnqueued,
        onAcked: (res) => {
          if (desired && opt.generations.get(slotKey) === gen) recordRecent(key);
          opt.settle(slotKey, gen, (findExistingViewerPks(msgId, key, selfId).length > 0) === desired, res, shared.rxQuery.peek());
        },
        onFailed: () => {
          if (opt.generations.get(slotKey) === gen) opt.set(slotKey, null);
          if (typeof doc.createElement === 'function' && doc.body) {
            showToast({ message: 'Could not update reaction', tone: 'warn', durationMs: 2_500, document: doc });
          }
        },
      });
      return ok ? desired : !desired;
    });

    opt.queues.set(slotKey, enqueued);
    void run.finally(() => {
      markEnqueued();
      if (opt.queues.get(slotKey) === enqueued) {
        opt.queues.delete(slotKey);
        if (!sig.aborted) reconcileOptimistic(shared.rxQuery.peek(), opts.selfIdSignal ? opts.selfIdSignal.peek() : opts.getSelfId());
      }
    });
    return run;
  };

  const renderSlot = (slot: MountedRowSlot, list: readonly ReactionSummary[] | undefined, selfId: string, msgId = '', pend?: ReadonlySet<string>): void => {
    const pSig = list && pend?.size ? list.map((r) => (pend.has(reactionCoalesceKey(msgId, r.key)) ? '1' : '0')).join('') : '';
    const nextSig = `${stripSignature(list, selfId)}|${pSig}`;
    if (nextSig === slot.lastSig) return;
    slot.lastSig = nextSig;
    const hasAny = Boolean(list && list.length > 0);
    slot.strip.dataset['empty'] = hasAny ? 'false' : 'true';
    if (slot.compactTime) {
      slot.compactTime.hidden = !hasAny;
      if (hasAny && !slot.compactTime.textContent) {
        slot.compactTime.dateTime = new Date(slot.createdAt).toISOString();
        slot.compactTime.textContent = formatDate(slot.createdAt, { style: 'time' });
      }
    }
    if (!hasAny || !list) {
      slot.chipsHost.replaceChildren();
      return;
    }
    const syncChip = (btn: HTMLButtonElement, r: ReactionSummary): void => {
      const cntStr = String(r.count);
      const lbl = formatReactorLabel(r, selfId);
      btn.dataset['count'] = cntStr;
      btn.toggleAttribute('data-pending', Boolean(pend?.has(reactionCoalesceKey(msgId, r.key))));
      btn.setAttribute('aria-pressed', r.viewerReacted ? 'true' : 'false');
      btn.setAttribute('aria-label', lbl);
      btn.title = lbl;
      const gSig = `${r.kind}\0${r.label}\0${r.imageUrl}`;
      if (btn.dataset['glyphSig'] !== gSig) {
        btn.dataset['glyphSig'] = gSig;
        btn.replaceChildren(createReactionGlyph(doc, r.key, r.kind, r.label, r.imageUrl, opts.client, sig));
      }
      let cnt = btn.querySelector<HTMLSpanElement>('.swarm-rx-count');
      if (r.count > 1) {
        if (!cnt) { cnt = doc.createElement('span'); cnt.className = 'swarm-rx-count'; btn.appendChild(cnt); }
        cnt.textContent = cntStr;
      } else cnt?.remove();
    };
    reconcileKeyed(slot.chipsHost, list, (r) => r.key, (r) => {
      const btn = doc.createElement('button');
      btn.type = 'button';
      btn.className = 'swarm-rx-chip';
      btn.dataset['reactionKey'] = r.key;
      syncChip(btn, r);
      return btn;
    }, { update: (el, i) => syncChip(el as HTMLButtonElement, list[i]!) });
  };

  let lastMap: ReadonlyMap<string, readonly ReactionSummary[]> | null = null;
  let lastSelf = '';
  let lastPendSig = '';
  const syncAllMounted = (): void => {
    opt.checkReset(state.sync?.value, shared.ac.signal);
    const qr = shared.rxQuery.value;
    const map = summariesSig.value;
    const selfId = opts.selfIdSignal ? opts.selfIdSignal.value : opts.getSelfId();
    const pend = collectPendingReactionKeys(state, true);
    const pendSig = pend.size ? [...pend].join('\0') : '';
    reconcileOptimistic(qr, selfId);
    if (map === lastMap && selfId === lastSelf && pendSig === lastPendSig) return;
    lastMap = map;
    lastSelf = selfId;
    lastPendSig = pendSig;
    for (const [msgId, slots] of mounted) {
      const list = map.get(msgId);
      if (list?.some((r) => r.kind === 'custom' && !r.imageUrl)) shared.ensureCatalog();
      for (const slot of slots) {
        if (slot.article.isConnected) {
          slot.everConnected = true;
        } else if (slot.everConnected) {
          slots.delete(slot);
          continue;
        }
        renderSlot(slot, list, selfId, msgId, pend);
      }
      if (slots.size === 0) mounted.delete(msgId);
    }
  };

  const stopEffect = effect(syncAllMounted);
  sig.addEventListener('abort', () => { stopEffect(); mounted.clear(); }, { once: true });

  // --- Overlay state (quick bar + full picker) ---
  let overlayAc: AbortController | null = null;
  let activeOverlayEl: HTMLElement | null = null;
  let activeScrimEl: HTMLElement | null = null;
  let activePointAnchor: HTMLElement | null = null;
  let activeArticle: HTMLElement | null = null;
  let activeReturnFocus: HTMLElement | null = null;
  let longPress: SurfaceLongPressHandle | null = null;

  const setOpenAttr = (art: HTMLElement | null, open: boolean): void => {
    if (!art) return;
    if (open) art.dataset['rxOpen'] = 'true';
    else delete art.dataset['rxOpen'];
    art.querySelector('.swarm-rx-trigger')?.setAttribute('aria-expanded', open ? 'true' : 'false');
  };

  const close = (restoreFocus = false): void => {
    if (!overlayAc && !activeOverlayEl) return;
    longPress?.clearClickSuppression();
    overlayAc?.abort();
    overlayAc = null;
    if (activeOverlayEl) { topOff(activeOverlayEl); activeOverlayEl.remove(); activeOverlayEl = null; }
    if (activeScrimEl) { activeScrimEl.remove(); activeScrimEl = null; }
    if (activePointAnchor) { activePointAnchor.remove(); activePointAnchor = null; }
    if (activeArticle) { setOpenAttr(activeArticle, false); activeArticle = null; }
    const rf = activeReturnFocus;
    activeReturnFocus = null;
    if (restoreFocus && rf?.isConnected) {
      try { rf.focus({ preventScroll: true }); } catch { /* noop */ }
    }
  };

  const bindOverlayDismiss = (el: HTMLElement, ac: AbortController): void => {
    doc.addEventListener('pointerdown', (ev: PointerEvent) => {
      const t = ev.target as Node | null;
      if (t && el.contains(t)) return;
      if (t instanceof Element && t.closest('[data-imp-preserve-overlays]')) return;
      // Let clicking the active message's own trigger button toggle the overlay closed cleanly.
      const trig = t instanceof Element ? t.closest('.swarm-rx-trigger') : null;
      if (trig && activeArticle?.contains(trig)) return;
      close(false);
    }, { capture: true, signal: ac.signal });
    doc.addEventListener('keydown', (ev: KeyboardEvent) => {
      if (ev.key === 'Escape' && !ev.isComposing && !ev.ctrlKey && !ev.metaKey && !ev.altKey && !ev.shiftKey) {
        ev.preventDefault();
        ev.stopImmediatePropagation();
        close(true);
      }
    }, { capture: true, signal: ac.signal });
  };

  const findArticle = (messageId: string, anchor: HTMLElement): HTMLElement | null => {
    const closest = anchor.closest<HTMLElement>('.swarm-entry');
    if (closest) return closest;
    for (const slot of mounted.get(messageId) ?? []) if (slot.article.isConnected) return slot.article;
    return null;
  };

  const makePointAnchor = (x: number, y: number): HTMLElement => {
    const vw = win?.visualViewport?.width ?? win?.innerWidth ?? 375;
    const vh = win?.visualViewport?.height ?? win?.innerHeight ?? 667;
    const pin = doc.createElement('span');
    pin.setAttribute('aria-hidden', 'true');
    pin.style.position = 'fixed';
    pin.style.left = `${Math.max(12, Math.min(vw - 12, x))}px`;
    pin.style.top = `${Math.max(12, Math.min(vh - 12, y))}px`;
    pin.style.inlineSize = '1px';
    pin.style.blockSize = '1px';
    pin.style.pointerEvents = 'none';
    doc.body.appendChild(pin);
    return pin;
  };

  const openPicker = (
    messageId: string,
    anchor: HTMLElement,
    pOpts?: { readonly returnFocus?: HTMLElement | null },
  ): void => {
    if (sig.aborted) return;
    close(false);
    const ac = (overlayAc = new AbortController());
    const article = findArticle(messageId, anchor);
    if (article) { setOpenAttr(article, true); activeArticle = article; }
    activeReturnFocus = pOpts?.returnFocus ?? anchor;

    const isSheet = (win?.innerWidth ?? 1024) <= SHEET_MAX_WIDTH_PX;
    shared.ensureCatalog();
    let catalog = shared.catalog.peek();
    const reacted = viewerReactedKeys(messageId);
    let tone = normalizeSkinTone(skinToneSig.peek());

    if (isSheet) {
      const scrim = doc.createElement('div');
      scrim.className = 'swarm-rx-scrim';
      scrim.dataset['part'] = 'rx-scrim';
      scrim.addEventListener('click', () => close(true), { signal: ac.signal });
      doc.body.appendChild(scrim);
      activeScrimEl = scrim;
    }

    const picker = doc.createElement('div');
    picker.className = 'swarm-rx-picker';
    picker.dataset['mode'] = isSheet ? 'sheet' : 'popover';
    picker.dataset['messageId'] = messageId;
    picker.setAttribute('popover', 'manual');
    picker.setAttribute('role', 'dialog');
    picker.setAttribute('aria-label', 'Choose a reaction');
    activeOverlayEl = picker;

    if (isSheet) {
      const handle = doc.createElement('div');
      handle.className = 'swarm-rx-handle';
      handle.setAttribute('aria-hidden', 'true');
      picker.appendChild(handle);
    }

    // Search + skin-tone toggle header
    const head = doc.createElement('div');
    head.className = 'swarm-rx-picker-head';
    const searchWrap = doc.createElement('label');
    searchWrap.className = 'swarm-rx-search-wrap';
    const searchInput = doc.createElement('input');
    searchInput.type = 'search';
    searchInput.className = 'swarm-rx-search';
    searchInput.placeholder = 'Search emojis';
    searchInput.setAttribute('aria-label', 'Search emojis');
    searchInput.autocomplete = 'off';
    searchInput.spellcheck = false;
    searchWrap.append(makeSvgIcon(doc, SEARCH_PATHS, 14), searchInput);

    const toneBtn = doc.createElement('button');
    toneBtn.type = 'button';
    toneBtn.className = 'swarm-rx-tone-btn';
    toneBtn.dataset['action'] = 'toggle-skin-tones';
    toneBtn.setAttribute('aria-label', 'Choose skin tone');
    toneBtn.setAttribute('aria-expanded', 'false');
    const syncToneBtn = (): void => {
      const found = SKIN_TONES.find((t) => t.modifier === tone) ?? SKIN_TONES[0]!;
      toneBtn.textContent = found.sample;
      toneBtn.title = found.label;
    };
    syncToneBtn();
    head.append(searchWrap, toneBtn);

    // Inline skin-tone selector strip
    const tonesRow = doc.createElement('div');
    tonesRow.className = 'swarm-rx-tones';
    tonesRow.setAttribute('role', 'radiogroup');
    tonesRow.setAttribute('aria-label', 'Skin tone');
    tonesRow.hidden = true;
    const toneBtns: HTMLButtonElement[] = [];
    for (const opt of SKIN_TONES) {
      const b = doc.createElement('button');
      b.type = 'button';
      b.className = 'swarm-rx-tone-opt';
      b.dataset['tone'] = opt.id;
      b.setAttribute('role', 'radio');
      b.setAttribute('aria-checked', opt.modifier === tone ? 'true' : 'false');
      b.setAttribute('aria-label', opt.label);
      b.title = opt.label;
      b.textContent = opt.sample;
      b.addEventListener('click', () => {
        tone = opt.modifier;
        setSkinTone(tone);
        syncToneBtn();
        for (const tb of toneBtns) tb.setAttribute('aria-checked', tb.dataset['tone'] === opt.id ? 'true' : 'false');
        tonesRow.hidden = true;
        toneBtn.setAttribute('aria-expanded', 'false');
        renderGrid();
        toneBtn.focus({ preventScroll: true });
      }, { signal: ac.signal });
      toneBtns.push(b);
      tonesRow.appendChild(b);
    }
    toneBtn.addEventListener('click', () => {
      const open = tonesRow.hidden;
      tonesRow.hidden = !open;
      toneBtn.setAttribute('aria-expanded', open ? 'true' : 'false');
      if (open) (toneBtns.find((b) => b.getAttribute('aria-checked') === 'true') ?? toneBtns[0])?.focus({ preventScroll: true });
    }, { signal: ac.signal });

    // Category tabs
    const tabsBar = doc.createElement('div');
    tabsBar.className = 'swarm-rx-tabs';
    tabsBar.setAttribute('role', 'tablist');
    tabsBar.setAttribute('aria-label', 'Emoji categories');

    const scroll = doc.createElement('div');
    scroll.className = 'swarm-rx-scroll';

    const preview = doc.createElement('div');
    preview.className = 'swarm-rx-preview';
    preview.setAttribute('aria-live', 'polite');
    const setPreview = (item: ReactionCatalogItem | null, key?: string): void => {
      if (!item) { preview.textContent = 'Pick a reaction'; return; }
      preview.replaceChildren(
        createReactionGlyph(doc, key ?? item.key, item.kind, item.shortcode, item.imageUrl, opts.client, ac.signal),
        Object.assign(doc.createElement('span'), { className: 'swarm-rx-preview-name', textContent: item.label }),
        Object.assign(doc.createElement('span'), { className: 'swarm-rx-preview-code', textContent: item.shortcode }),
      );
    };
    setPreview(null);

    const makeItemBtn = (item: ReactionCatalogItem, applyTone: boolean): HTMLButtonElement => {
      const key = applyTone && item.kind === 'unicode' ? applySkinTone(item.key, tone, item.toneable) : item.key;
      const b = doc.createElement('button');
      b.type = 'button';
      b.className = 'swarm-rx-item';
      b.dataset['reactionKey'] = key;
      b.setAttribute('aria-pressed', reacted.has(key) ? 'true' : 'false');
      b.setAttribute('aria-label', item.label || item.shortcode || key);
      b.title = item.shortcode || item.label || key;
      b.appendChild(createReactionGlyph(doc, key, item.kind, item.shortcode, item.imageUrl, opts.client, ac.signal));
      b.addEventListener('pointerenter', () => setPreview(item, key), { signal: ac.signal });
      b.addEventListener('focus', () => setPreview(item, key), { signal: ac.signal });
      b.addEventListener('click', () => {
        void toggle(messageId, key, { label: item.shortcode, imageUrl: item.imageUrl });
        close(true);
      }, { signal: ac.signal });
      return b;
    };

    const recentKeys = readRecents(recentsSig.peek());
    const recentItems: ReactionCatalogItem[] = [];
    for (const rk of recentKeys) {
      const base = rk.replace(/[\u{1F3FB}-\u{1F3FF}]/gu, '');
      const found = catalog.byKey.get(rk) ?? catalog.byKey.get(base) ?? catalog.byKey.get(`${base}\uFE0F`);
      if (found) {
        recentItems.push(found.key === rk ? found : { ...found, key: rk });
      } else {
        const v = validateReactionKey(rk);
        if (v && v.kind === 'unicode') {
          recentItems.push({ key: v.key, kind: 'unicode', shortcode: '', label: v.key, category: 'recents', keywords: '', imageUrl: '', toneable: false, provider: 'unicode' });
        }
      }
    }

    const sectionDefs: Array<{ id: string; label: string; icon: string; items: readonly ReactionCatalogItem[]; isRecents?: boolean }> = [];
    if (recentItems.length > 0) sectionDefs.push({ id: 'recents', label: 'Frequently used', icon: '', items: recentItems, isRecents: true });
    for (const s of catalog.sections) sectionDefs.push(s);

    const tabBtns = new Map<string, HTMLButtonElement>();
    const sectionEls = new Map<string, HTMLElement>();
    const setActiveTab = (id: string): void => {
      for (const [tid, tb] of tabBtns) tb.setAttribute('aria-selected', tid === id ? 'true' : 'false');
    };

    for (const [idx, sec] of sectionDefs.entries()) {
      const tb = doc.createElement('button');
      tb.type = 'button';
      tb.className = 'swarm-rx-tab';
      tb.dataset['category'] = sec.id;
      tb.setAttribute('role', 'tab');
      tb.setAttribute('aria-selected', idx === 0 ? 'true' : 'false');
      tb.setAttribute('aria-label', sec.label);
      tb.title = sec.label;
      if (sec.isRecents) tb.appendChild(makeSvgIcon(doc, CLOCK_PATHS, 14));
      else tb.textContent = sec.icon;
      tb.addEventListener('click', () => {
        if (searchInput.value) { searchInput.value = ''; renderGrid(); }
        setActiveTab(sec.id);
        const target = sectionEls.get(sec.id);
        if (target) {
          scroll.scrollTo({ top: target.offsetTop, behavior: prefersReducedMotion(win) ? 'auto' : 'smooth' });
        }
      }, { signal: ac.signal });
      tabBtns.set(sec.id, tb);
      tabsBar.appendChild(tb);
    }

    const renderGrid = (): void => {
      const q = searchInput.value.trim();
      sectionEls.clear();
      tabsBar.hidden = q.length > 0;
      const frag = doc.createDocumentFragment();
      if (q) {
        const hits = searchEmojiCatalog(catalog, q);
        if (hits.length === 0) {
          const empty = doc.createElement('p');
          empty.className = 'swarm-rx-empty';
          empty.textContent = 'No emojis found';
          frag.appendChild(empty);
        } else {
          const grid = doc.createElement('div');
          grid.className = 'swarm-rx-grid';
          for (const it of hits) grid.appendChild(makeItemBtn(it, true));
          frag.appendChild(grid);
        }
      } else {
        for (const sec of sectionDefs) {
          const wrapSec = doc.createElement('section');
          wrapSec.className = 'swarm-rx-section';
          wrapSec.dataset['category'] = sec.id;
          const h = doc.createElement('div');
          h.className = 'swarm-rx-cat-title';
          h.textContent = sec.label;
          const grid = doc.createElement('div');
          grid.className = 'swarm-rx-grid';
          for (const it of sec.items) grid.appendChild(makeItemBtn(it, !sec.isRecents));
          wrapSec.append(h, grid);
          sectionEls.set(sec.id, wrapSec);
          frag.appendChild(wrapSec);
        }
      }
      scroll.replaceChildren(frag);
      scroll.scrollTop = 0;
    };

    renderGrid();

    scroll.addEventListener('scroll', () => {
      if (tabsBar.hidden || sectionEls.size === 0) return;
      const top = scroll.scrollTop + 24;
      let curId = sectionDefs[0]?.id ?? '';
      for (const [id, el] of sectionEls) {
        if (el.offsetTop <= top) curId = id;
      }
      if (curId) setActiveTab(curId);
    }, { passive: true, signal: ac.signal });

    searchInput.addEventListener('input', renderGrid, { signal: ac.signal });
    picker.addEventListener('keydown', (ev: KeyboardEvent) => {
      const t = ev.target as HTMLElement | null;
      if (!t) return;
      if (ev.key === 'ArrowLeft' || ev.key === 'ArrowRight') {
        if (t !== searchInput) ev.stopPropagation();
      }
      const items = (): HTMLButtonElement[] => Array.from(scroll.querySelectorAll<HTMLButtonElement>('.swarm-rx-item'));
      if (t === searchInput) {
        if (ev.key === 'ArrowDown') {
          const first = items()[0];
          if (first) { ev.preventDefault(); first.focus(); }
        } else if (ev.key === 'Enter' && searchInput.value.trim()) {
          const first = items()[0];
          if (first) { ev.preventDefault(); first.click(); }
        }
        return;
      }
      if (t.classList.contains('swarm-rx-tab') && (ev.key === 'ArrowLeft' || ev.key === 'ArrowRight')) {
        const list = Array.from(tabBtns.values());
        const idx = list.indexOf(t as HTMLButtonElement);
        if (idx >= 0) {
          ev.preventDefault();
          const next = list[(idx + (ev.key === 'ArrowRight' ? 1 : -1) + list.length) % list.length];
          next?.focus();
          next?.click();
        }
        return;
      }
      if (t.classList.contains('swarm-rx-item')) {
        const list = items();
        const idx = list.indexOf(t as HTMLButtonElement);
        if (idx < 0) return;
        let nextIdx: number | null = null;
        if (ev.key === 'ArrowRight') nextIdx = Math.min(list.length - 1, idx + 1);
        else if (ev.key === 'ArrowLeft') nextIdx = Math.max(0, idx - 1);
        else if (ev.key === 'ArrowDown') nextIdx = Math.min(list.length - 1, idx + GRID_COLS);
        else if (ev.key === 'ArrowUp') {
          if (idx < GRID_COLS) { ev.preventDefault(); searchInput.focus(); return; }
          nextIdx = idx - GRID_COLS;
        } else if (ev.key === 'Home') nextIdx = 0;
        else if (ev.key === 'End') nextIdx = list.length - 1;
        if (nextIdx !== null) {
          ev.preventDefault();
          list[nextIdx]?.focus();
        }
      }
    }, { signal: ac.signal });

    picker.append(head, tonesRow, tabsBar, scroll, preview);
    doc.body.appendChild(picker);
    topOn(picker);
    if (isSheet) {
      let sheetVvOpen = false;
      const syncSheetVv = (): void => {
        const st = picker.style;
        const ins = readVisualViewportInsets(doc, win, sheetVvOpen, host);
        sheetVvOpen = ins.top > 0 || ins.bottom > 0;
        picker.toggleAttribute('data-kb-open', ins.keyboardOpen);
        st.insetBlockEnd = sheetVvOpen ? `${ins.bottom}px` : '';
        st.maxBlockSize = `calc(${sheetVvOpen ? `${ins.height}px` : '100dvh'} - var(--imp-inset-top, 0px) - var(--imp-space-3))`;
        st.paddingBlockEnd = ins.keyboardOpen
          ? '0px'
          : ins.bottom > 0
            ? `max(0px, var(--imp-inset-bottom, 0px) - ${ins.bottom}px)`
            : '';
      };
      syncSheetVv();
      win?.addEventListener('resize', syncSheetVv, { passive: true, signal: ac.signal });
      for (const ev of ['resize', 'scroll'] as const) win?.visualViewport?.addEventListener(ev, syncSheetVv, { passive: true, signal: ac.signal });
    } else {
      const targetAnchor = anchor.isConnected && anchor.getClientRects().length > 0 ? anchor : (article ?? host);
      attachFloating(targetAnchor, picker, {
        placement: 'bottom-end',
        offset: 6,
        flip: true,
        shift: true,
        signal: ac.signal,
      });
    }
    attachKeyboardScrollAnchor(scroll, { signal: ac.signal });
    bindOverlayDismiss(picker, ac);
    const stopCatWatch = effect(() => {
      const next = shared.catalog.value;
      if (next !== catalog && (next.byKey.size !== catalog.byKey.size || next.sections.length !== catalog.sections.length)) {
        catalog = next;
        sectionDefs.length = 0;
        if (recentItems.length > 0) sectionDefs.push({ id: 'recents', label: 'Frequently used', icon: '', items: recentItems, isRecents: true });
        for (const s of catalog.sections) sectionDefs.push(s);
        renderGrid();
      }
    });
    ac.signal.addEventListener('abort', stopCatWatch, { once: true });
    searchInput.focus({ preventScroll: true });
  };

  const openQuickBar = (
    messageId: string,
    anchor: HTMLElement,
    qOpts?: { readonly point?: { readonly x: number; readonly y: number }; readonly focusFirst?: boolean; readonly returnFocus?: HTMLElement | null },
  ): void => {
    if (sig.aborted) return;
    close(false);
    const ac = (overlayAc = new AbortController());
    const article = findArticle(messageId, anchor);
    if (article) { setOpenAttr(article, true); activeArticle = article; }
    const returnFocus = qOpts?.returnFocus ?? anchor;
    activeReturnFocus = returnFocus;

    shared.ensureCatalog();
    const catalog = shared.catalog.peek();
    const reacted = viewerReactedKeys(messageId);
    const tone = normalizeSkinTone(skinToneSig.peek());

    const bar = doc.createElement('div');
    bar.className = 'swarm-rx-bar';
    bar.dataset['messageId'] = messageId;
    bar.setAttribute('popover', 'manual');
    bar.setAttribute('role', 'toolbar');
    bar.setAttribute('aria-label', 'Quick reactions');
    activeOverlayEl = bar;

    const btns: HTMLButtonElement[] = [];
    for (const rawKey of catalog.quick) {
      const item = catalog.byKey.get(rawKey);
      const kind = item?.kind ?? (rawKey.startsWith('custom:') ? 'custom' : 'unicode');
      const key = kind === 'unicode' ? applySkinTone(rawKey, tone, item?.toneable) : rawKey;
      const label = item?.shortcode || (kind === 'custom' ? defaultCustomShortcode(key) : '');
      const imageUrl = kind === 'custom' ? (item?.imageUrl ?? '') : '';
      const b = doc.createElement('button');
      b.type = 'button';
      b.className = 'swarm-rx-quick';
      b.dataset['reactionKey'] = key;
      const active = reacted.has(key);
      b.setAttribute('aria-pressed', active ? 'true' : 'false');
      const name = item?.label || label || key;
      b.setAttribute('aria-label', active ? `Remove ${name} reaction` : `React with ${name}`);
      b.title = name;
      b.appendChild(createReactionGlyph(doc, key, kind, label, imageUrl, opts.client, ac.signal));
      b.addEventListener('click', () => {
        void toggle(messageId, key, { label, imageUrl });
        close(true);
      }, { signal: ac.signal });
      btns.push(b);
      bar.appendChild(b);
    }

    const more = doc.createElement('button');
    more.type = 'button';
    more.className = 'swarm-rx-quick swarm-rx-more';
    more.dataset['action'] = 'open-emoji-picker';
    more.setAttribute('aria-label', 'More reactions');
    more.setAttribute('aria-haspopup', 'dialog');
    more.title = 'More reactions';
    more.appendChild(makeSvgIcon(doc, PLUS_PATHS, 16));
    more.addEventListener('click', () => {
      openPicker(messageId, anchor.isConnected ? anchor : (article ?? host), { returnFocus });
    }, { signal: ac.signal });
    btns.push(more);
    bar.appendChild(more);

    bar.addEventListener('keydown', (ev: KeyboardEvent) => {
      const idx = btns.indexOf(ev.target as HTMLButtonElement);
      if (idx < 0) return;
      if (ev.key === 'ArrowRight' || ev.key === 'ArrowLeft') {
        ev.preventDefault();
        ev.stopPropagation();
        const next = btns[(idx + (ev.key === 'ArrowRight' ? 1 : -1) + btns.length) % btns.length];
        next?.focus();
      } else if (ev.key === 'Home') {
        ev.preventDefault(); btns[0]?.focus();
      } else if (ev.key === 'End') {
        ev.preventDefault(); btns[btns.length - 1]?.focus();
      }
    }, { signal: ac.signal });

    doc.body.appendChild(bar);
    topOn(bar);
    const floatAnchor = qOpts?.point
      ? (activePointAnchor = makePointAnchor(qOpts.point.x, qOpts.point.y))
      : (anchor.isConnected && anchor.getClientRects().length > 0 ? anchor : (article ?? host));
    attachFloating(floatAnchor, bar, {
      placement: qOpts?.point ? 'top' : 'top-end',
      offset: 8,
      flip: true,
      shift: true,
      signal: ac.signal,
    });
    bindOverlayDismiss(bar, ac);
    if (qOpts?.focusFirst) btns[0]?.focus({ preventScroll: true });
  };

  // --- Delegated click, keyboard & passive touch tap-and-hold on `host` ---
  longPress = attachSurfaceLongPress(host, {
    signal: sig,
    rowSelector: '.swarm-entry',
    ignoreSelector: ROW_IGNORE_SELECTOR,
    proseSelector: ROW_PROSE_SELECTOR,
    pressingDataKey: 'rxPressing',
    delayMs: LONG_PRESS_MS,
    moveSlopPx: LONG_PRESS_MOVE_PX,
    contextMenuGuardMs: CONTEXT_MENU_GUARD_MS,
    postSuppressMs: POST_PRESS_SUPPRESS_MS,
    canStart: (row) => Boolean(row.dataset['messageId']?.trim()) && row.dataset['pending'] !== 'true' && row.dataset['status'] !== 'failed',
    onLongPress: ({ row, clientX, clientY }) => {
      const msgId = row.dataset['messageId']?.trim();
      if (msgId) openQuickBar(msgId, row, { point: { x: clientX, y: clientY }, focusFirst: false, returnFocus: row });
    },
  });

  host.addEventListener('click', (ev: MouseEvent) => {
    const target = ev.target as HTMLElement | null;
    if (!target) return;
    const chip = target.closest<HTMLButtonElement>('.swarm-rx-chip');
    if (chip && host.contains(chip)) {
      const article = chip.closest<HTMLElement>('.swarm-entry');
      const msgId = article?.dataset['messageId']?.trim();
      const key = chip.dataset['reactionKey'];
      if (msgId && key) {
        ev.stopPropagation();
        void toggle(msgId, key);
      }
      return;
    }
    const trig = target.closest<HTMLButtonElement>('.swarm-rx-trigger');
    if (trig && host.contains(trig)) {
      const article = trig.closest<HTMLElement>('.swarm-entry');
      const msgId = article?.dataset['messageId']?.trim();
      if (msgId) {
        ev.stopPropagation();
        if (activeOverlayEl?.dataset['messageId'] === msgId) close(true);
        else openQuickBar(msgId, trig, { focusFirst: ev.detail === 0, returnFocus: trig });
      }
    }
  }, { capture: true, signal: sig });

  host.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.defaultPrevented) return;
    const isMenuKey = ev.key === 'ContextMenu' || (ev.key === 'F10' && ev.shiftKey && !ev.ctrlKey && !ev.metaKey && !ev.altKey);
    if (!isMenuKey) return;
    const target = ev.target as HTMLElement | null;
    if (!target || target.isContentEditable || target.tagName === 'INPUT' || target.tagName === 'TEXTAREA') return;
    const article = target.closest<HTMLElement>('.swarm-entry');
    const msgId = article?.dataset['messageId']?.trim();
    if (!article || !msgId || article.dataset['pending'] === 'true' || article.dataset['status'] === 'failed') return;
    ev.preventDefault();
    const trig = article.querySelector<HTMLElement>('.swarm-rx-trigger') ?? article;
    openQuickBar(msgId, trig, { focusFirst: true, returnFocus: target });
  }, { signal: sig });

  sig.addEventListener('abort', () => { longPress?.cancel(); close(false); }, { once: true });

  const placeInMessageHeader = (im: HTMLElement, strip: HTMLElement): boolean => {
    const header = im.querySelector<HTMLElement>(':scope > .imp-message-header');
    if (!header) return false;
    const anchor = header.querySelector<HTMLElement>(':scope > .imp-message-edited')
      ?? header.querySelector<HTMLElement>(':scope > .imp-message-time');
    if (anchor) anchor.after(strip);
    else header.appendChild(strip);
    return true;
  };

  // Single batched post-insert flush (zero per-row MutationObservers or abort listeners during virtual scroll).
  let pendingSlots: Array<{ readonly slot: MountedRowSlot; readonly im: HTMLElement | null; tries: number }> = [];
  let pendingMicro = false;
  let pendingRaf = 0;
  const flushPending = (): void => {
    pendingMicro = false;
    pendingRaf = 0;
    if (sig.aborted || pendingSlots.length === 0) { pendingSlots = []; return; }
    const batch = pendingSlots;
    pendingSlots = [];
    for (const item of batch) {
      if (item.slot.article.isConnected) item.slot.everConnected = true;
      if (item.im && !item.slot.strip.parentNode) {
        if (!placeInMessageHeader(item.im, item.slot.strip) && item.tries < 2) {
          item.tries += 1;
          pendingSlots.push(item);
        }
      }
    }
    if (pendingSlots.length > 0 && win && typeof win.requestAnimationFrame === 'function') {
      pendingRaf = win.requestAnimationFrame(flushPending);
    }
  };
  const schedulePending = (slot: MountedRowSlot, im: HTMLElement | null): void => {
    pendingSlots.push({ slot, im, tries: 0 });
    if (!pendingMicro) {
      pendingMicro = true;
      queueMicrotask(flushPending);
    }
  };
  sig.addEventListener('abort', () => {
    pendingSlots = [];
    if (pendingRaf && win && typeof win.cancelAnimationFrame === 'function') {
      win.cancelAnimationFrame(pendingRaf);
      pendingRaf = 0;
    }
  }, { once: true });

  let triggerTemplate: HTMLButtonElement | null = null;
  const cloneTrigger = (): HTMLButtonElement => {
    if (!triggerTemplate) {
      const t = doc.createElement('button');
      t.type = 'button';
      t.className = 'swarm-rx-trigger';
      t.dataset['action'] = 'add-reaction';
      t.setAttribute('aria-label', 'Add reaction');
      t.setAttribute('aria-haspopup', 'true');
      t.setAttribute('aria-expanded', 'false');
      t.title = 'Add reaction';
      t.appendChild(makeSvgIcon(doc, SMILE_PLUS_PATHS, 14));
      triggerTemplate = t;
    }
    return triggerTemplate.cloneNode(true) as HTMLButtonElement;
  };
  let attachSincePrune = 0;

  const attachRow: SwarmReactionsController['attachRow'] = (article, info) => {
    if (!info.canReact || !info.id || sig.aborted) return;
    const strip = doc.createElement('span');
    strip.className = info.compact ? 'swarm-reactions swarm-reactions-compact' : 'swarm-reactions';
    strip.dataset['part'] = 'reactions';
    strip.dataset['empty'] = 'true';

    let compactTime: HTMLTimeElement | null = null;
    if (info.compact) {
      compactTime = doc.createElement('time');
      compactTime.className = 'swarm-rx-compact-time';
      compactTime.hidden = true;
      strip.appendChild(compactTime);
    }

    const chipsHost = doc.createElement('span');
    chipsHost.className = 'swarm-rx-chips';
    strip.appendChild(chipsHost);

    const im = info.compact ? null : article.querySelector<HTMLElement>(':scope > imp-message');
    const actionHost = im ?? article;
    let bar = actionHost.querySelector<HTMLElement>(':scope > .swarm-row-actions');
    if (!bar) {
      bar = doc.createElement('div');
      bar.className = 'swarm-row-actions';
      bar.dataset['part'] = 'row-actions';
      bar.dataset['impChrome'] = '';
      bar.setAttribute('role', 'toolbar');
      bar.setAttribute('aria-label', 'Message actions');
      actionHost.insertBefore(bar, actionHost.querySelector(':scope > .swarm-entry-actions'));
    }
    const trigger = bar.querySelector<HTMLButtonElement>(':scope > .swarm-rx-trigger') ?? cloneTrigger();
    if (!trigger.parentNode) bar.appendChild(trigger);
    if (activeOverlayEl?.dataset['messageId'] === info.id) { setOpenAttr(article, true); activeArticle = article; }

    let deferIm: HTMLElement | null = null;
    if (!im) {
      article.appendChild(strip);
    } else if (!placeInMessageHeader(im, strip)) {
      // `<imp-message>` creates `.imp-message-header` synchronously in `connectedCallback()`.
      deferIm = im;
    }

    const slot: MountedRowSlot = {
      article,
      strip,
      chipsHost,
      compactTime,
      trigger,
      createdAt: info.createdAt,
      everConnected: article.isConnected,
      lastSig: '',
    };
    let set = mounted.get(info.id);
    if (!set) { set = new Set(); mounted.set(info.id, set); }
    set.add(slot);
    if (deferIm || !slot.everConnected) schedulePending(slot, deferIm);
    if (++attachSincePrune >= 64 && mounted.size > 128) {
      attachSincePrune = 0;
      for (const [mid, ss] of mounted) {
        for (const s of ss) {
          if (s !== slot && !s.article.isConnected && s.everConnected) ss.delete(s);
        }
        if (ss.size === 0) mounted.delete(mid);
      }
    }
    const initial = summariesSig.peek().get(info.id);
    if (initial && initial.length > 0) renderSlot(slot, initial, opts.getSelfId(), info.id, collectPendingReactionKeys(state, false));
  };

  return {
    attachRow,
    toggle,
    openQuickBar,
    openPicker,
    close,
    isOpen: () => activeOverlayEl !== null,
  };
}

// --- Embedded `/api/feed` reactions + SSE delta hub ---

export const attachReactionStoreDelta = bindEmbeddedReactionDelta;

export function seedEmbeddedReactions(
  state: object,
  raw: Readonly<Record<string, unknown>> | undefined,
  pageIds: readonly string[],
  minLiveSeq = 1 / 0,
): void {
  applyEmbeddedReactionPage(state, raw, pageIds, minLiveSeq, (mid, s, out) => {
    const v = typeof s['key'] === 'string' ? validateReactionKey(s['key']) : null;
    if (!v || !Array.isArray(s['actors'])) return;
    const asS = (x: unknown): string => (typeof x === 'string' ? x : '');
    const label = sanitizeReactionLabel(asS(s['label'])), image_url = v.kind === 'custom' ? sanitizeReactionImageUrl(asS(s['image_url'])) : '';
    const n = s['first_created_at'], created_at = typeof n === 'number' && Number.isFinite(n) ? n : 0;
    for (const a of s['actors']) {
      const actor = typeof a === 'string' && a.trim();
      if (!actor) continue;
      const id = reactionRowPk(mid, actor, v.key);
      out.set(id, { table: TABLE_MESSAGE_REACTIONS, pk: id, fields: { id, message_id: mid, actor, reaction_key: v.key, label, image_url, source: 'local', external_id: '', created_at } });
    }
  });
}
