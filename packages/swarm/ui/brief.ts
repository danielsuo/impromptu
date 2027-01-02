// swarm.brief — Lazy Chief of Staff Brief view & controller (/?view=brief, specs/brief.md).
// Excluded from index.js static closure; shares lazy DOM/CSS helpers with brief_detail.ts.

import { type CommandContext, type CommandSpec, mintClientOpId } from '@imp/core/dispatch.js';
import { announce, hasOpenOverlay, isEditableElement, isElementInert, isElementVisible } from '@imp/core/focus.js';
import { type ImpClient, createImpClient } from '@imp/core/host/client.js';
import { type ReadonlySignal, batch, computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { WidgetContext, WidgetFactory } from '@imp/core/widgets.js';
import type { ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import { type ConfirmGateOptions, confirmGate } from '@imp/components/confirm_gate.js';
import {
  type AnsweredDecisionData, type CanonicalDecisionData, type ImpDecisionCard,
  buildDecisionSnoozePresets as buildSnoozePresets, normalizeDecisionText,
  renderAnsweredDecisionStrip, resolveDecisionActionIcon as actionIcon, setDecisionLine,
} from '@imp/components/decision_card.js';
import type { ImpIcon } from '@imp/components/icon.js';
import type { MenuItem } from '@imp/components/menu.js';
import {
  type PageSearchItem, matchesSearchTags,
  parseOptionalSourceView, registerPageSearch, splitSearchTagTokens,
} from '@imp/components/omnibox_helpers.js';
import { type ImpScroll, defineScroll } from '@imp/components/scroll.js';
import { type ImpSection, attachStickySections } from '@imp/components/section.js';
import { type ImpStateCard } from '@imp/components/state_card.js';
import { type SwipeAction, type SwipeTone, attachRowSwipe } from '@imp/components/swipe_helpers.js';
import { type ToastOptions, createWorkingToasts } from '@imp/components/toast.js';
import {
  type BriefLocalActionDone, _b, briefActionResolves, buildBriefReplyRequest,
  parseBriefRoute, withStoreId,
} from './brief_detail.js';
import {
  BRIEF_ACTIVE_LABEL, BRIEF_EMPTY_TITLE, BRIEF_SEARCH_TAGS, BRIEF_WAITING_LABEL,
  type BriefActiveItem, type BriefActiveRow, activeSearchItems, bindBriefSourcesPref,
  filterBriefActive, formatBriefSummary, formatBriefZeroDesc, isBriefDelta,
  mountBriefSourcesBar, parseBriefResponse, pickNextDecideId, resolveBriefMountRefresh,
  resolveBriefSources, sameSourceList, syncBriefActiveList, withBriefSources,
} from './brief_sources.js';
import { observeParams } from './bus.js';
import {
  type SwarmOfflineCacheLike, type WaitingSubscribeStoreDelta,
  cacheMatchesStore, createDelayedLoader, fetchSwarmSnap, getSharedOfflineCache, invalidateSwarmGet,
  isSwarmAuthBlocked, peekSwarmSnap, swarmFetch, syncClearFilterAction, watchSwarmCacheScope, wipeSwarmAuth,
} from './channel_mute.js';
import { BRIEF_DECIDE_EVENT, isBriefDecideItemId } from './mention_mask.js';

const [
  KIND_META, resolveBriefCard,
  ensureBriefCss, isRec, isStr, isNum, isArr, safeApi, normAtts, mkEl, onAct, setText, relTime,
  mkBadge, mkBtn, mkSnoozeMenu, armMenuBtn, toggleSnoozeMenu, navBrief, resolveBriefActionUiState,
  applyBriefActionBtnState, invokeBriefAction, syncKeyed, cleanCardText, isOptAct,
  requestDetailReplyFocus, setBriefCtlAcquirer, syncCanon, goRoute, formatDate,
] = _b;

export {
  BRIEF_ACTIVE_LABEL, BRIEF_EMPTY_TITLE, BRIEF_SEARCH_TAGS, BRIEF_WAITING_LABEL,
  briefActionResolves, buildBriefReplyRequest, buildSnoozePresets, isBriefDecideItemId,
  isBriefDelta, parseBriefResponse, parseBriefRoute, pickNextDecideId,
  resolveBriefMountRefresh, withStoreId,
};
const isWaitingKind = (k: BriefDecideKind): boolean => k === 'approval' || k === 'decision' || k === 'review';
const partitionBriefDecide = (items: readonly BriefDecideItem[]) => {
  const waiting: BriefDecideItem[] = [], attention: BriefDecideItem[] = [];
  for (const it of items) (isWaitingKind(it.kind) ? waiting : attention).push(it);
  return { waiting, attention };
};
const orderBriefDecide = (items: readonly BriefDecideItem[]): readonly BriefDecideItem[] => {
  const { waiting, attention } = partitionBriefDecide(items);
  return [...waiting, ...attention];
};

export const BRIEF_SNAP_NAME = 'swarm_brief' as const;
export const BRIEF_API_PATH = '/api/brief' as const;
export const BRIEF_ACTIONS_PATH = '/api/brief/actions' as const;
const OVERLAY_SEL = ':is(imp-dialog,imp-confirm-gate,imp-popover,imp-menu,imp-select,imp-sheet,dialog,imp-omnibox)[open],imp-omnibox[data-page-search],imp-omnibox [data-part="input"][aria-expanded="true"]';
const DOT = ' \u00b7 ';

export type BriefDecideKind = 'approval' | 'decision' | 'blocked' | 'review' | 'triage';
export type BriefDoor = 'read' | 'two_way' | 'one_way';
export interface BriefPlugins { readonly swarm: boolean; readonly tasks: boolean; readonly flywheel: boolean; readonly models: boolean; readonly diff: boolean; readonly views: boolean }
export interface BriefConfirm { readonly title: string; readonly message: string; readonly confirm_label: string }
export interface BriefAction {
  readonly id: string; readonly label: string; readonly door: BriefDoor; readonly method: string; readonly path: string;
  readonly body?: Readonly<Record<string, unknown>>; readonly primary?: boolean; readonly requires_input?: boolean;
  readonly resolves?: boolean; readonly confirm?: BriefConfirm;
}
export interface BriefActionUiState {
  readonly state: 'idle' | 'busy' | 'cooldown' | 'queued';
  readonly label: string;
  readonly disabled: boolean;
  readonly busy: boolean;
  readonly note: string;
}
export interface BriefReplyTarget {
  readonly method: string; readonly path: string; readonly field: string;
  readonly thread_id?: string; readonly node_id?: string; readonly channel?: string; readonly source_view?: string;
}
export interface BriefLinks {
  readonly task_id?: string; readonly thread_id?: string; readonly inbox_id?: string; readonly message_ids?: readonly string[];
  readonly node_id?: string; readonly channel?: string; readonly change_ref?: string; readonly binding_id?: string;
  readonly suite_id?: string; readonly class_id?: string;
}
export interface BriefDecideCard {
  readonly kind_label?: string;
  readonly source_label?: string;
  readonly origin_title?: string;
  readonly requested_by?: string;
  readonly blocks_landing?: boolean;
  readonly why_it_matters?: string;
  readonly question?: string;
  readonly recommendation?: string;
  readonly downsides?: string;
  readonly action_hint?: string;
}
export interface BriefDecideItem {
  readonly id: string; readonly revision: string; readonly kind: BriefDecideKind; readonly source: string;
  readonly priority: number; readonly blocks_count: number; readonly since_ms: number; readonly age_ms: number;
  readonly title: string; readonly summary: string; readonly options?: readonly string[]; readonly default_option?: string;
  readonly route: string; readonly links: BriefLinks; readonly reply_target?: BriefReplyTarget;
  readonly actions: readonly BriefAction[]; readonly detail: Readonly<Record<string, unknown>>;
  readonly card?: BriefDecideCard;
  readonly decision?: CanonicalDecisionData;
}
export type BriefAnsweredItem = AnsweredDecisionData;
export interface BriefSnapshot {
  readonly ok: true; readonly schema_version: 1; readonly store_id: string; readonly viewer_principal: string;
  readonly now_ms: number; readonly head_seq: number; readonly state_version?: number;
  readonly plugins: BriefPlugins; readonly decide_count: number; readonly decide_truncated: boolean;
  readonly snoozed_count: number; readonly dismissed_count?: number; readonly next_expiry_ms: number | null;
  readonly decide: readonly BriefDecideItem[];
  readonly active?: readonly BriefActiveItem[];
  readonly sources?: readonly string[];
  readonly answered?: readonly BriefAnsweredItem[];
}
export interface BriefSyncLike { readonly storeId?: string; readonly phase?: string; readonly storeEpoch?: number; readonly authRequired?: boolean }
export interface BriefChromeSummaryLike { readonly storeId?: string; readonly extras?: Readonly<Record<string, unknown>> }
export interface BriefRouteTarget { readonly view: string; readonly params: Readonly<Record<string, string>>; readonly label: string }
export interface BriefFilteredView {
  readonly hasFilter: boolean;
  readonly waiting: readonly BriefDecideItem[];
  readonly attention: readonly BriefDecideItem[];
  readonly decide: readonly BriefDecideItem[];
  readonly active: readonly BriefActiveItem[];
  readonly totalMatches: number;
}
export interface BriefReplyRequest { readonly method: string; readonly path: string; readonly body: Record<string, unknown>; readonly resolves: boolean; readonly clearWait?: BriefAction }
export interface BriefSnoozePreset { readonly id: string; readonly label: string; readonly untilMs: number }

const dTags = (d: BriefDecideItem): string[] => [isWaitingKind(d.kind) ? 'waiting' : 'attention', d.kind, `p${d.priority}`, d.source];

export function filterBriefView(snap: BriefSnapshot, rawQ: string): BriefFilteredView {
  const q = rawQ.trim();
  const pack = (hasFilter: boolean, items: readonly BriefDecideItem[], active: readonly BriefActiveItem[]): BriefFilteredView => {
    const { waiting, attention } = partitionBriefDecide(items);
    const decide = [...waiting, ...attention];
    return { hasFilter, waiting, attention, decide, active, totalMatches: decide.length + active.length };
  };
  if (!q) return pack(false, snap.decide, snap.active ?? []);
  const { tags, rest } = splitSearchTagTokens(q), nd = rest.trim().toLowerCase();
  return pack(true, snap.decide.filter((d) => {
    if (tags.length && !matchesSearchTags(dTags(d), tags)) return false;
    if (!nd) return true;
    const c = d.card;
    return [d.title, d.summary, d.kind, d.source, ...(d.options ?? []), ...(isRec(c) ? Object.values(c) : [])]
      .some((p) => isStr(p) && p.toLowerCase().includes(nd));
  }), filterBriefActive(snap.active, tags, nd, matchesSearchTags));
}

const EMPTY_HID: ReadonlyMap<string, string> = new Map();

function applyOverlay(b: BriefSnapshot | null, hidden: ReadonlyMap<string, string>): BriefSnapshot | null {
  if (!b || !hidden.size) return b;
  const decide = b.decide.filter((x) => hidden.get(x.id) !== x.revision);
  const decide_count = Math.max(0, b.decide_count - (b.decide.length - decide.length));
  return { ...b, decide_count, decide_truncated: decide_count > decide.length, decide };
}

type AdvFn = (fromId: string, nextId: string, meta: { readonly fromReply: boolean }) => void;
export interface BriefControllerOptions {
  readonly doc: Document; readonly client?: Pick<ImpClient, 'fetch'> | null; readonly cache?: SwarmOfflineCacheLike | null;
  readonly sync?: ReadonlySignal<BriefSyncLike>; readonly chromeSummary?: ReadonlySignal<BriefChromeSummaryLike | null>;
  readonly subscribeStoreDelta?: WaitingSubscribeStoreDelta; readonly getStoreId?: () => string; readonly getViewer?: () => string;
  readonly now?: () => number; readonly signal: AbortSignal; readonly notify?: (o: ToastOptions) => void;
  readonly confirm?: (o: ConfirmGateOptions) => Promise<boolean>; readonly onAdvance?: AdvFn;
}
export interface BriefController {
  readonly projected: ReadonlySignal<BriefSnapshot | null>; readonly loading: ReadonlySignal<boolean>; readonly error: ReadonlySignal<string>;
  readonly actionTick: ReadonlySignal<number>;
  readonly sources: ReadonlySignal<readonly string[] | null>;
  readonly client: Pick<ImpClient, 'fetch'> | null; readonly getStoreId: () => string; readonly getCache: () => SwarmOfflineCacheLike | null;
  readonly now: () => number; readonly isOffline: () => boolean;
  setActive(active: boolean): void;
  setSources(next: readonly string[] | null, refreshNow?: boolean): void;
  setAdvanceHandler(fn: AdvFn | null, sig: AbortSignal, getIds?: () => readonly string[]): void;
  pickNextId(id: string): string;
  getActionState(item: BriefDecideItem, action: BriefAction, nowMs?: number): BriefActionUiState;
  hydrateFromCache(): boolean;
  refresh(opts?: { readonly invalidate?: boolean }): Promise<BriefSnapshot | null>;
  runAction(item: BriefDecideItem, action: BriefAction, onDone?: (json: unknown) => void): Promise<boolean>;
  snooze(item: BriefDecideItem, untilMs: number, label: string): Promise<boolean>;
  replyToItem(itemId: string, body: string, opts?: { readonly mentions?: readonly string[]; readonly attachments?: unknown; readonly sourceView?: string; readonly clientOpId?: string }): Promise<{ readonly clientOpId: string; readonly status: string }>;
}

const ACT_META: Readonly<Record<string, readonly [string, string]>> = {
  nudge: ['Pinging lead\u2026', 'Pinged lead'],
  ask_question: ['Asking\u2026', 'Question sent'],
  start_discussion: ['Starting thread\u2026', 'Discussion thread opened'],
  other_direction: ['Sending decision\u2026', 'Decision sent'],
  kick_train: ['Checking\u2026', 'Check queued'],
  run: ['Re-running\u2026', 'Re-run started'],
  resume_train: ['Resuming\u2026', 'Lane resumed'],
};
export { actionIcon };

/** While Brief is off screen, its count still follows the Store, at most this often. */
const BG_REFRESH_MS = 15_000;

export function createBriefController(opts: BriefControllerOptions): BriefController {
  const { doc, signal: sig } = opts, now = opts.now ?? Date.now;
  const client = opts.client !== undefined ? opts.client : createImpClient();
  const getCache = (): SwarmOfflineCacheLike | null => opts.cache !== undefined ? opts.cache : getSharedOfflineCache();
  const getStoreId = (): string => opts.getStoreId?.().trim() || opts.sync?.peek().storeId?.trim() || 'default';
  const isOffline = (): boolean => opts.sync?.peek().phase === 'offline' || globalThis.navigator?.onLine === false;
  const blocked = (): boolean => sig.aborted || isSwarmAuthBlocked(opts.sync?.peek());
  const toasts = createWorkingToasts(doc, sig, opts.notify);
  const offWarn = (lbl: string, oneWay = false): boolean =>
    isOffline() && (toasts.emit({ title: `${lbl} unavailable offline`, ...(oneWay ? { description: 'E_OFFLINE_ONE_WAY' } : {}), tone: 'warn' }), true);

  const base = signal<BriefSnapshot | null>(null), hidden = signal<ReadonlyMap<string, string>>(EMPTY_HID), loading = signal(false), error = signal('');
  const actionTick = signal(0), sources = signal<readonly string[] | null>(null);
  const projected = computed(() => applyOverlay(base.value, hidden.value));
  const busy = new Set<string>(), inFlight = new Map<string, string>();
  const localDone = new Map<string, BriefLocalActionDone>();
  const actKey = (itemId: string, actionId: string): string => `${itemId}\0${actionId}`;
  const bumpAct = (): void => { actionTick.value++; };
  let active = true, ep = 0, seq = 0, lastBadge: number | null = null, adv = opts.onAdvance ?? null;
  let getVisIds: (() => readonly string[]) | null = null;
  let epAc = new AbortController(), expAtMs: number | null = null;
  if (sig.aborted) epAc.abort(); else sig.addEventListener('abort', () => epAc.abort(), { once: true });
  let fAc: AbortController | null = null, deb: ReturnType<typeof setTimeout> | null = null, exp: ReturnType<typeof setTimeout> | null = null;

  const orderedIds = (): readonly string[] => getVisIds?.() ?? orderBriefDecide(projected.peek()?.decide ?? []).map((d) => d.id);
  const pickNextId = (id: string): string => {
    const ids = orderedIds();
    return ids.includes(id) ? pickNextDecideId(ids, id) : (ids[0] ?? '');
  };

  const emitBadge = (c: number | null, wipeCs = false): void => {
    if ((!wipeCs && c === lastBadge) || typeof doc.dispatchEvent !== 'function') return;
    lastBadge = c;
    doc.dispatchEvent(new CustomEvent(BRIEF_DECIDE_EVENT, { detail: { count: c, storeId: getStoreId(), ...(wipeCs ? { wipe: true } : {}) } }));
  };
  const syncBadge = (): void => {
    const p = projected.peek();
    emitBadge(p && !isSwarmAuthBlocked(opts.sync?.peek()) ? p.decide_count : null);
  };
  const clrT = (): void => { if (deb !== null) { clearTimeout(deb); deb = null; } if (exp !== null) { clearTimeout(exp); exp = null; } };
  const armExp = (ts: number | null, srvNow?: number, fromCache = false): boolean => {
    if (exp !== null) { clearTimeout(exp); exp = null; }
    expAtMs = isNum(ts) ? (!fromCache && isNum(srvNow) ? now() + Math.max(0, ts - srvNow) : ts) : null;
    const expired = fromCache && expAtMs !== null && expAtMs <= now();
    if (!sig.aborted && expAtMs !== null) {
      if (expired) {
        if (!isOffline()) void refresh({ invalidate: true });
      } else {
        exp = setTimeout(() => { exp = null; if (!sig.aborted && !isOffline()) void refresh({ invalidate: true }); }, Math.max(250, Math.min(2_147_000_000, expAtMs - now() + 25)));
      }
    }
    return expired;
  };
  const wipe = (msg = '', wipeCs = false): void => {
    ep++; epAc.abort(); epAc = new AbortController(); if (sig.aborted) epAc.abort();
    fAc?.abort(); fAc = null; clrT(); expAtMs = null; busy.clear(); inFlight.clear(); localDone.clear(); toasts.clear();
    batch(() => { base.value = null; hidden.value = EMPTY_HID; loading.value = false; error.value = msg; actionTick.value++; });
    emitBadge(null, wipeCs);
  };
  const sched = (): void => {
    if (blocked() || isOffline() || deb !== null) return;
    deb = setTimeout(() => {
      deb = null;
      if (!sig.aborted) void refresh(expAtMs !== null && expAtMs <= now() ? { invalidate: true } : undefined);
    }, active ? 180 : BG_REFRESH_MS);
  };
  const setHid = (id: string, rev: string | null): void => {
    const m = new Map(hidden.peek());
    if (rev === null) m.delete(id); else m.set(id, rev);
    hidden.value = m; syncBadge();
  };
  const accept = (d: BriefSnapshot, prune = false, fromCache = false): void => {
    batch(() => {
      base.value = d; error.value = ''; loading.value = false;
      if (prune) {
        const cur = hidden.peek();
        if (cur.size) {
          const m = new Map([...cur].filter(([k]) => busy.has(k)));
          if (m.size !== cur.size) hidden.value = m;
        }
        if (localDone.size) {
          const byId = new Map(d.decide.map((x) => [x.id, x])), ansIds = new Set((d.answered ?? []).map((x) => x.id)), nowMs = Math.max(d.now_ms, now());
          for (const [k, ent] of localDone) {
            const [itemId, actId] = k.split('\0'), live = byId.get(itemId!), det = live && isRec(live.detail) ? live.detail : null;
            if ((!live && !ansIds.has(itemId!)) || ent.untilMs <= nowMs
              || (actId === 'nudge' && det && isNum(det['nudge_cooldown_until_ms']))
              || (actId === 'kick_train' && det && (isNum(det['kick_requested_at_ms']) || !!det['active_prep']))
              || (actId === 'run' && live && live.revision !== ent.rev)) { localDone.delete(k); actionTick.value++; }
          }
        }
      }
    });
    syncBadge(); armExp(d.next_expiry_ms, fromCache ? undefined : d.now_ms, fromCache);
  };

  const hydrateFromCache = (): boolean => {
    if (blocked()) return false;
    const hit = peekSwarmSnap(getCache(), BRIEF_SNAP_NAME, getStoreId(), parseBriefResponse);
    const ov = sources.peek();
    if (!hit || (ov !== null && !sameSourceList(hit.sources, ov))) return false;
    accept(hit, false, true); return true;
  };

  const refresh = async (ro?: { readonly invalidate?: boolean }): Promise<BriefSnapshot | null> => {
    if (blocked()) return null;
    const sid = getStoreId(), cache = getCache();
    if (ro?.invalidate && client) invalidateSwarmGet(client, BRIEF_API_PATH);
    const myEp = ep, mySeq = ++seq, ac = new AbortController(), onAb = (): void => ac.abort();
    fAc?.abort(); fAc = ac; sig.addEventListener('abort', onAb, { once: true });
    loading.value = true;
    try {
      const r = await fetchSwarmSnap<BriefSnapshot | null>({
        client, url: withBriefSources(withStoreId(BRIEF_API_PATH, sid), sources.peek()), snapName: BRIEF_SNAP_NAME, storeId: sid, cache, signal: ac.signal,
        fallbackOnError: !ro?.invalidate && !base.peek(),
        getSeq: (d) => d?.head_seq, map: parseBriefResponse,
      });
      if (!r.ok && r.status === 401 && !sig.aborted && myEp === ep) { wipeSwarmAuth(cache, sid); wipe('Sign in required.', true); return null; }
      if (!r.ok && r.status === 403 && !sig.aborted && myEp === ep) {
        if (cacheMatchesStore(cache, sid)) {
          void (cache as { readonly deletePage?: (k: string) => Promise<void> } | null)?.deletePage?.(`snap:${BRIEF_SNAP_NAME}`)?.catch(() => {});
        }
        if (client) invalidateSwarmGet(client, BRIEF_API_PATH);
        wipe(r.error || 'Access denied.');
        return null;
      }
      if (sig.aborted || myEp !== ep || mySeq !== seq) return null;
      if (r.ok && r.data) { accept(r.data, true, r.status === 304); return r.data; }
      batch(() => { loading.value = false; if (!base.peek()) error.value = r.ok ? 'Invalid Brief response.' : r.error; });
      return null;
    } catch (e: unknown) {
      if (!sig.aborted && myEp === ep && mySeq === seq) {
        batch(() => { loading.value = false; if (!base.peek()) error.value = e instanceof Error ? e.message : String(e); });
      }
      return null;
    } finally {
      sig.removeEventListener('abort', onAb);
      if (fAc === ac) fAc = null;
      if (myEp === ep && mySeq === seq && loading.peek()) loading.value = false;
    }
  };

  const send = async (method: string, path: string, body: Readonly<Record<string, unknown>> | undefined, opId = (isRec(body) && isStr(body['client_op_id']) && body['client_op_id'].trim()) || mintClientOpId(now())) => {
    if (!client || !safeApi(path)) return { ok: false, status: client ? 400 : 0, error: client ? 'Invalid action endpoint.' : 'HTTP transport unavailable.', json: null as unknown };
    const sid = getStoreId(), myEp = ep;
    try {
      const r = await swarmFetch(client, withStoreId(path, sid), {
        method, headers: { 'Content-Type': 'application/json', Accept: 'application/json', 'Idempotency-Key': opId },
        ...(body !== undefined ? { body: JSON.stringify(body) } : {}), signal: epAc.signal,
      });
      const txt = await r.text().catch(() => '');
      let j: unknown = null;
      if (txt) try { j = JSON.parse(txt); } catch {}
      if (r.status === 401 && !sig.aborted && myEp === ep) { wipeSwarmAuth(getCache(), sid); wipe('Sign in required.', true); }
      return { ok: r.ok, status: r.status, error: (isRec(j) && isStr(j['error']) && j['error'].trim()) || txt.trim() || `HTTP ${r.status}`, json: j };
    } catch (e: unknown) {
      return { ok: false, status: 0, error: e instanceof Error ? e.message : String(e), json: null as unknown };
    }
  };

  const fail = (t: ReturnType<typeof toasts.open>, lbl: string, st: number, err: string): void => {
    toasts.settle(t, {
      title: st === 401 ? 'Session expired' : st === 409 ? `${lbl} conflict` : !st && isOffline() ? `${lbl} unavailable offline` : `${lbl} failed`,
      description: err, tone: st === 409 ? 'warn' : 'danger', durationMs: 5000,
    });
  };
  const stale = (t: ReturnType<typeof toasts.open>, lbl: string, myEp: number, r: { status: number; error: string }): boolean => {
    if (!sig.aborted && myEp === ep) return false;
    if (r.status === 401) fail(t, lbl, r.status, r.error); else toasts.dismiss(t);
    return true;
  };
  const mkUndo = (lbl: string, path: string, body: Record<string, unknown>, id: string) => {
    const origEp = ep;
    return async (): Promise<void> => {
      if (sig.aborted || origEp !== ep || offWarn('Undo')) return;
      setHid(id, null);
      const t = toasts.open(`Undoing ${lbl}\u2026`), r = await send('POST', path, body);
      if (stale(t, 'Undo', origEp, r)) return;
      if (!r.ok) fail(t, 'Undo', r.status, r.error);
      await refresh({ invalidate: true });
      if (r.ok) {
        if (!sig.aborted && origEp === ep) toasts.settle(t, { title: 'Restored', tone: 'ok' });
        else toasts.dismiss(t);
      }
    };
  };

  const getActionState = (item: BriefDecideItem, action: BriefAction, nowMs = now()): BriefActionUiState => {
    const k = actKey(item.id, action.id);
    return resolveBriefActionUiState(item, action, inFlight.get(k), localDone.get(k), nowMs);
  };

  const mutate = async (
    item: BriefDecideItem, lbl: string, done: string, method: string, path: string,
    body?: Readonly<Record<string, unknown>>, undo?: () => Promise<void>,
    mo?: { readonly resolves?: boolean; readonly actionId?: string; readonly busyLabel?: string; readonly onDone?: (json: unknown) => void },
  ): Promise<boolean> => {
    const resolves = mo?.resolves !== false, actId = mo?.actionId ?? '', fk = actId ? actKey(item.id, actId) : '';
    if (sig.aborted || busy.has(item.id) || (fk && inFlight.has(fk)) || offWarn(lbl)) return false;
    const inD = resolves && (projected.peek()?.decide.some((d) => d.id === item.id) ?? false), myEp = ep;
    const nextId = inD ? pickNextId(item.id) : '', workLbl = mo?.busyLabel || `${lbl}\u2026`;
    busy.add(item.id);
    if (resolves) setHid(item.id, item.revision); else if (fk) { inFlight.set(fk, workLbl); bumpAct(); }
    const t = toasts.open(workLbl);
    if (inD) adv?.(item.id, nextId, { fromReply: false });
    try {
      const r = await send(method, path, body);
      if (stale(t, lbl, myEp, r)) return false;
      if (!r.ok) {
        if (resolves) setHid(item.id, null);
        fail(t, lbl, r.status, r.error);
        if (r.status === 409) void refresh({ invalidate: true });
        return false;
      }
      let title = done;
      if (!resolves && fk) {
        inFlight.delete(fk);
        const j = isRec(r.json) ? r.json : null, nowMs = now();
        if (actId === 'nudge') {
          const ru = j && isNum(j['cooldown_until_ms']) ? j['cooldown_until_ms'] : 0, rl = j && isNum(j['last_nudged_at_ms']) ? j['last_nudged_at_ms'] : 0;
          localDone.set(fk, { untilMs: ru > nowMs ? ru : (rl > 0 ? rl : nowMs) + 300_000, rev: item.revision });
          if (j?.['cooldown'] === true) title = 'Already pinged recently';
        } else if (actId === 'kick_train' || actId === 'run') {
          localDone.set(fk, { untilMs: nowMs + (actId === 'run' ? 90_000 : 120_000), rev: item.revision });
        }
        bumpAct();
      }
      mo?.onDone?.(r.json);
      toasts.settle(t, { title, ...(!resolves ? { description: 'Stays open until resolved.' } : {}), tone: 'ok', ...(undo ? { undo } : {}) });
      if (await refresh({ invalidate: true }) && myEp === ep && resolves) setHid(item.id, null);
      return true;
    } finally {
      if (myEp === ep) {
        busy.delete(item.id);
        if (fk && inFlight.delete(fk)) bumpAct();
        syncBadge();
      }
    }
  };

  const snooze = (it: BriefDecideItem, untilMs: number, lbl: string): Promise<boolean> =>
    mutate(it, 'Snoozing', `Snoozed (${lbl})`, 'POST', BRIEF_ACTIONS_PATH, { action: 'snooze', item_id: it.id, until_ms: untilMs },
      mkUndo('snooze', BRIEF_ACTIONS_PATH, { action: 'unsnooze', item_id: it.id }, it.id));

  const runAction = async (it: BriefDecideItem, a: BriefAction, onDone?: (json: unknown) => void): Promise<boolean> => {
    const m = a.method.toUpperCase();
    if (sig.aborted || busy.has(it.id) || a.id === 'dismiss' || a.door === 'read' || m === 'GET' || a.requires_input) return false;
    if (offWarn(a.label, a.door === 'one_way')) return false;
    const resolves = briefActionResolves(a);
    if (!resolves && getActionState(it, a).disabled) return false;
    if (a.door === 'one_way') {
      const origEp = ep, opSig = epAc.signal;
      const ok = await (opts.confirm ?? confirmGate)({
        title: a.confirm?.title || `${a.label}?`,
        description: a.confirm?.message || it.summary || it.title || 'This action cannot be undone.',
        confirmLabel: a.confirm?.confirm_label || a.label,
        tone: 'danger', reversibility: 'one-way', signal: opSig, ...(doc.body ? { host: doc.body } : {}),
      });
      if (!ok || sig.aborted || origEp !== ep || offWarn(a.label, true)) return false;
    }
    const rem = a.id === 'clear_wait' && isArr(a.body?.['remove']) ? a.body['remove'] : null;
    const am = ACT_META[a.id];
    return mutate(
      it, a.label, (!resolves || a.id === 'other_direction') && am ? am[1] : `${a.label} done`, m, a.path, a.body,
      rem ? mkUndo(a.label.toLowerCase(), a.path, { add: rem }, it.id) : undefined,
      { resolves, actionId: a.id, busyLabel: am ? am[0] : `${a.label}\u2026`, ...(onDone ? { onDone } : {}) },
    );
  };

  const replyToItem: BriefController['replyToItem'] = async (itemId, rawBody, ro = {}) => {
    const body = rawBody.trim();
    if (!body && !normAtts(ro.attachments).length) throw new Error('Reply cannot be empty');
    if (isOffline()) throw new Error('Unavailable offline');
    const snap = projected.peek() ?? base.peek() ?? await refresh();
    const it = snap?.decide.find((d) => d.id === itemId);
    if (!it) throw new Error('Selected Brief item is no longer open');
    const req = buildBriefReplyRequest(it, body, ro), opId = ro.clientOpId?.trim() || mintClientOpId(now()), myEp = ep;
    if (req.resolves) {
      const nextId = pickNextId(it.id);
      busy.add(it.id); setHid(it.id, it.revision);
      queueMicrotask(() => { if (!sig.aborted && myEp === ep) adv?.(it.id, nextId, { fromReply: true }); });
    }
    const t = toasts.open('Sending reply\u2026');
    try {
      const r = await send(req.method, req.path, req.body, opId);
      if (!r.ok) { if (req.resolves && myEp === ep) setHid(it.id, null); toasts.dismiss(t); throw new Error(r.error); }
      if (req.clearWait && myEp === ep) {
        const cw = await send(req.clearWait.method.toUpperCase(), req.clearWait.path, req.clearWait.body);
        if (!cw.ok && !sig.aborted && myEp === ep) toasts.emit({ title: 'Reply sent; wait not cleared', description: cw.error, tone: 'warn', durationMs: 5000 });
      }
      if (!sig.aborted && myEp === ep) {
        toasts.settle(t, { title: 'Reply sent', tone: 'ok' });
        if (await refresh({ invalidate: true }) && req.resolves && myEp === ep) setHid(it.id, null);
      } else toasts.dismiss(t);
      return { clientOpId: opId, status: 'acked' };
    } finally { if (req.resolves) busy.delete(it.id); if (myEp === ep) syncBadge(); }
  };

  watchSwarmCacheScope({
    sync: opts.sync, getStoreId, ...(opts.getViewer ? { getViewer: opts.getViewer } : {}), getCache, signal: sig,
    onWipe: (why) => {
      wipe(why === 'auth' || why === 'purge' ? 'Sign in required.' : '', why !== 'unmount');
      if (why === 'scope' || why === 'reset') sched();
    },
    onLive: () => { sched(); },
  });
  if (opts.subscribeStoreDelta) sig.addEventListener('abort', opts.subscribeStoreDelta((ev) => { if (isBriefDelta(ev)) sched(); }, sig), { once: true });
  if (opts.chromeSummary) {
    let first = true, last: unknown;
    effect(() => {
      const c = opts.chromeSummary!.value?.extras?.['brief_decide'];
      if (first) { first = false; last = c; } else if (c !== last) { last = c; untrack(sched); }
    }, { signal: sig });
  }

  return {
    projected, loading, error, actionTick, sources, client, getStoreId, getCache, now, isOffline,
    setActive(n) {
      if (active === n) return;
      active = n; syncBadge();
      if (n) {
        if (deb !== null) { clearTimeout(deb); deb = null; }
        const wasExp = expAtMs !== null && expAtMs <= now(); armExp(expAtMs, undefined, wasExp); if (!wasExp) sched(); }
    },
    setSources(next, refreshNow = true) {
      if (sameSourceList(sources.peek(), next)) return;
      sources.value = next;
      if (refreshNow) void refresh({ invalidate: true });
    },
    setAdvanceHandler(fn, hs, getIds) {
      adv = fn; getVisIds = getIds ?? null;
      hs.addEventListener('abort', () => {
        if (adv === fn) adv = opts.onAdvance ?? null;
        if (getVisIds === (getIds ?? null)) getVisIds = null;
      }, { once: true });
    },
    pickNextId, getActionState, hydrateFromCache, refresh, runAction, snooze, replyToItem,
  };
}

export interface SwarmBriefMountOptions {
  readonly client?: ImpClient; readonly cache?: SwarmOfflineCacheLike | null; readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string; readonly subscribeStoreDelta?: WaitingSubscribeStoreDelta;
  readonly chromeSummary?: ReadonlySignal<BriefChromeSummaryLike | null>;
  readonly registerCommand?: (spec: CommandSpec, signal: AbortSignal) => void;
  readonly now?: () => number;
}

const docCtls = new WeakMap<Document, { readonly ctl: BriefController; readonly ac: AbortController; refs: number }>();
export const getBriefController = (doc: Document | null): BriefController | null => doc ? docCtls.get(doc)?.ctl ?? null : null;

export function acquireBriefController(doc: Document, ctx: WidgetContext, o: SwarmBriefMountOptions = {}): BriefController {
  let slot = docCtls.get(doc);
  if (!slot) {
    const ac = new AbortController(), cs = o.chromeSummary ?? (ctx.chromeSummary as ReadonlySignal<BriefChromeSummaryLike | null> | undefined);
    slot = {
      ac, refs: 0,
      ctl: createBriefController({
        doc, signal: ac.signal,
        ...(o.client ? { client: o.client } : {}), ...(o.cache !== undefined ? { cache: o.cache } : {}),
        ...(ctx.state.sync ? { sync: ctx.state.sync as ReadonlySignal<BriefSyncLike> } : {}),
        ...(cs ? { chromeSummary: cs } : {}), ...(o.subscribeStoreDelta ? { subscribeStoreDelta: o.subscribeStoreDelta } : {}),
        ...(o.getStoreId ? { getStoreId: o.getStoreId } : {}), ...(o.getViewerUserName ? { getViewer: o.getViewerUserName } : {}),
        ...(o.now ? { now: o.now } : {}),
      }),
    };
    docCtls.set(doc, slot);
  }
  const cur = slot; cur.refs++;
  const rel = (): void => { if (--cur.refs <= 0 && docCtls.get(doc) === cur) { docCtls.delete(doc); cur.ac.abort(); } };
  if (ctx.signal.aborted) rel(); else ctx.signal.addEventListener('abort', rel, { once: true });
  return cur.ctl;
}

setBriefCtlAcquirer(acquireBriefController);

/** Keeps the nav count live from app start, whether or not Brief has been opened. */
export function watchBriefCount(
  doc: Document,
  host: SwarmBriefMountOptions & { readonly state?: { readonly sync?: unknown } | undefined },
  signal: AbortSignal,
): void {
  if (signal.aborted || getBriefController(doc)) return;
  const ctl = acquireBriefController(doc, { state: host.state ?? {}, signal } as unknown as WidgetContext, host);
  ctl.setActive(false);
  ctl.hydrateFromCache();
  void ctl.refresh();
}

export async function runBriefReplyCommand(
  doc: Document | null, args: Readonly<Record<string, unknown>>, cmdCtx: Pick<CommandContext, 'clientOpId' | 'signal'>,
  fb?: { readonly client?: Pick<ImpClient, 'fetch'> | null; readonly sync?: ReadonlySignal<BriefSyncLike> },
): Promise<unknown> {
  const id = (isStr(args['itemId']) ? args['itemId'] : isStr(args['taskId']) ? args['taskId'] : '').trim();
  if (!id || !isBriefDecideItemId(id)) throw new Error('Select a Decide item to reply');
  const ro = {
    mentions: isArr(args['mentions']) ? args['mentions'].filter(isStr) : [],
    attachments: args['attachments'],
    sourceView: parseOptionalSourceView(args['sourceView']) ?? 'brief',
    clientOpId: (isStr(args['clientOpId']) && args['clientOpId'].trim()) || cmdCtx.clientOpId || mintClientOpId(),
  };
  const body = isStr(args['body']) ? args['body'] : '', live = getBriefController(doc);
  if (live) return live.replyToItem(id, body, ro);
  if (!doc) throw new Error('Brief controller unavailable');
  const ac = new AbortController();
  try {
    return await createBriefController({ doc, signal: ac.signal, ...(fb?.client !== undefined ? { client: fb.client } : {}), ...(fb?.sync ? { sync: fb.sync } : {}) }).replyToItem(id, body, ro);
  } finally { ac.abort(); }
}

export interface ResolvedCardAction {
  readonly dataAction: 'primary' | 'secondary' | 'open-options' | 'clear-wait' | 'snooze';
  readonly label: string;
  readonly variant: ImpButton['variant'];
  readonly mode: 'action' | 'reply' | 'open-detail' | 'options-menu' | 'snooze';
  readonly action?: BriefAction;
}
export interface BriefSwipeSlot extends SwipeAction {
  readonly mode: 'action' | 'reply' | 'open-detail' | 'snooze-tomorrow';
  readonly action?: BriefAction;
}
export interface BriefSwipeConfig {
  readonly start?: { readonly short?: BriefSwipeSlot; readonly long?: BriefSwipeSlot };
  readonly end?: { readonly short?: BriefSwipeSlot; readonly long?: BriefSwipeSlot };
}

const nonOv = (a: BriefAction): boolean => a.id !== 'snooze' && a.id !== 'dismiss';

export function resolveCardActions(d: BriefDecideItem): readonly ResolvedCardAction[] {
  const snz: ResolvedCardAction = { dataAction: 'snooze', label: 'Snooze', variant: 'ghost', mode: 'snooze' };
  const actOf = (a: BriefAction, dataAction: ResolvedCardAction['dataAction'], label = a.label, ghost = false): ResolvedCardAction => ({
    dataAction, label, variant: a.door === 'one_way' ? 'danger' : ghost ? 'ghost' : 'secondary', mode: 'action', action: a,
  });
  const pickPri = (skip = ''): BriefAction | undefined =>
    d.actions.find((a) => a.primary && nonOv(a) && a.id !== skip) ?? d.actions.find((a) => nonOv(a) && a.id !== skip);
  if (d.kind === 'decision') {
    const opts = d.actions.filter(isOptAct);
    const rep = d.actions.find((a) => a.id === 'reply');
    if (opts.length) {
      const pri = opts.find((a) => a.primary);
      const first: ResolvedCardAction = pri
        ? actOf(pri, 'primary')
        : rep || d.reply_target
          ? { dataAction: 'primary', label: 'Reply', variant: 'secondary', mode: 'reply', ...(rep ? { action: rep } : {}) }
          : { dataAction: 'primary', label: 'Open', variant: 'secondary', mode: 'open-detail' };
      return [first, { dataAction: 'open-options', label: 'Options', variant: 'ghost', mode: 'options-menu' }, snz];
    }
    const cw = d.actions.find((a) => a.id === 'clear_wait'), oPri = pickPri('clear_wait');
    const first: ResolvedCardAction = rep || d.reply_target
      ? { dataAction: 'primary', label: 'Reply', variant: 'secondary', mode: 'reply', ...(rep ? { action: rep } : {}) }
      : oPri ? actOf(oPri, 'primary') : { dataAction: 'primary', label: 'Open', variant: 'secondary', mode: 'open-detail' };
    return cw ? [first, snz, actOf(cw, 'clear-wait', cw.label || 'Clear wait', true)] : [first, snz];
  }
  if (d.kind === 'triage') {
    const acc = d.actions.find((a) => a.id === 'accept') ?? pickPri('reject'), rej = d.actions.find((a) => a.id === 'reject');
    return [...(acc ? [actOf(acc, 'primary', acc.label || 'Accept')] : []), snz, ...(rej ? [actOf(rej, 'secondary', rej.label || 'Reject', true)] : [])];
  }
  const pri = pickPri();
  if (d.kind === 'approval') {
    const sec = d.actions.find((a) => nonOv(a) && a !== pri);
    return [...(pri ? [actOf(pri, 'primary')] : []), ...(sec ? [actOf(sec, 'secondary', sec.label, true)] : []), snz];
  }
  return [...(pri ? [actOf(pri, 'primary')] : []), snz];
}

export function resolveBriefSwipeActions(d: BriefDecideItem): BriefSwipeConfig {
  const byId = (id: string): BriefAction | undefined => d.actions.find((a) => a.id === id);
  const cw = byId('clear_wait'), repAct = byId('reply'), hasReply = Boolean(repAct || d.reply_target);
  const openSlot: BriefSwipeSlot = { id: 'open', label: 'Open', icon: 'arrow-right', tone: 'accent', door: 'read', mode: 'open-detail' };
  const replySlot: BriefSwipeSlot = { id: 'reply', label: 'Reply', icon: 'message-circle', tone: 'accent', door: 'read', mode: 'reply', ...(repAct ? { action: repAct } : {}) };
  const snoozeSlot: BriefSwipeSlot = { id: 'snooze', label: 'Snooze', armedLabel: 'Tomorrow 9 AM', icon: 'hourglass', tone: 'warn', door: 'two_way', mode: 'snooze-tomorrow' };
  const fromAct = (a: BriefAction, tone: SwipeTone, label = a.label): BriefSwipeSlot => ({
    id: a.id, label, icon: actionIcon('action', a.id, a), tone, door: a.door, mode: 'action', action: a,
  });
  const isNeg = (a: BriefAction): boolean => a.id === 'deny' || a.id === 'reject';
  const pick = (pred: (a: BriefAction) => boolean): BriefAction | undefined =>
    d.actions.find((a) => a.primary && nonOv(a) && pred(a)) ?? d.actions.find((a) => nonOv(a) && pred(a));
  const priSlot = (a: BriefAction | undefined, label?: string): BriefSwipeSlot =>
    a && a.door !== 'read' && a.method.toUpperCase() !== 'GET' ? fromAct(a, a.door === 'one_way' ? 'warn' : 'ok', label ?? a.label) : openSlot;
  let startShort: BriefSwipeSlot = openSlot, endLong: BriefSwipeSlot | undefined;
  if (d.kind === 'decision') {
    const opts = d.actions.filter(isOptAct);
    if (opts.length) { const p = opts.find((a) => a.primary); startShort = p ? fromAct(p, p.door === 'one_way' ? 'warn' : 'ok') : (hasReply ? replySlot : openSlot); }
    else startShort = hasReply ? replySlot : priSlot(pick((a) => a.id !== 'clear_wait'));
  } else if (d.kind === 'triage') {
    const acc = byId('accept') ?? pick((a) => !isNeg(a)), rej = byId('reject');
    startShort = priSlot(acc, acc?.label || 'Accept');
    if (rej) endLong = fromAct(rej, 'danger', rej.label || 'Reject');
  } else if (d.kind === 'approval') {
    const neg = d.actions.find(isNeg);
    startShort = priSlot(pick((a) => !isNeg(a)));
    if (neg) endLong = fromAct(neg, 'danger');
  } else if (d.kind === 'blocked') {
    startShort = priSlot(byId('retry') ?? pick(() => true));
  }
  const startLong = cw && startShort.id !== 'clear_wait' ? fromAct(cw, 'accent', cw.label || 'Clear wait')
    : startShort.mode !== 'reply' && hasReply ? replySlot
    : startShort.mode !== 'reply' && startShort.mode !== 'open-detail' ? openSlot : undefined;
  return { start: startLong ? { short: startShort, long: startLong } : { short: startShort }, end: endLong ? { short: snoozeSlot, long: endLong } : { short: snoozeSlot } };
}

const matchOptNorm = (label: string, norm: string, isAppr: boolean): boolean =>
  normalizeDecisionText(label) === norm || normalizeDecisionText(cleanCardText(label, isAppr)) === norm;

export function buildProseReplyDraft(d: BriefDecideItem): string {
  if (d.kind !== 'decision' || !d.reply_target || d.actions.some(isOptAct)) return '';
  const rc = resolveBriefCard(d), def = (d.default_option ?? '').trim(), cand = def || rc.recommendation.trim();
  if (!cand) return '';
  const candNorm = normalizeDecisionText(cand);
  const matchOpt = rc.options.find((o) => matchOptNorm(o, candNorm, rc.isApproval));
  const text = matchOpt ?? cand;
  return /^go\s+with\b/i.test(text) ? text : (matchOpt || def ? `Go with ${text}` : text);
}

interface ActRow {
  outer: HTMLDivElement;
  wrap: ImpDecisionCard;
  main: HTMLButtonElement;
  badge: ImpBadge;
  hMeta: HTMLSpanElement;
  age: HTMLSpanElement;
  title: HTMLSpanElement;
  fields: HTMLSpanElement;
  origin: HTMLSpanElement;
  why: HTMLSpanElement;
  prompt: HTMLSpanElement;
  aux: HTMLSpanElement;
  cDec: HTMLDivElement;
  acts: HTMLDivElement;
  pri: ImpButton; priLbl: HTMLSpanElement; priIc: ImpIcon;
  snz: ImpButton;
  sec: ImpButton; secLbl: HTMLSpanElement; secIc: ImpIcon;
  item: BriefDecideItem;
  priSlot: ResolvedCardAction | undefined;
  secSlot: ResolvedCardAction | undefined;
}

export function createSwarmBriefFactory(opts: SwarmBriefMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    const sig = ctx.signal; if (sig.aborted) return;
    const doc = root.ownerDocument; ensureBriefCss(doc); defineScroll();
    const ctl = acquireBriefController(doc, ctx, opts), params = observeParams(ctx);
    ctl.setActive(true);
    const activeItem = computed(() => isStr(params.value['item']) ? params.value['item'].trim() : '');
    const querySig = computed(() => isStr(params.value['q']) ? params.value['q'].trim() : '');
    const setQ = (q: string): void => navBrief(ctx, { view: 'brief', q: q.trim(), replace: true });
    const openItem = (id: string, focusReply = false, replace = false, draft?: string): void => {
      if (focusReply && id) requestDetailReplyFocus(doc, id, draft);
      navBrief(ctx, { view: 'brief', item: id, ...(replace ? { replace: true } : {}) });
    };
    const mkSec = (part: string, body: HTMLElement): ImpSection => {
      const s = mkEl<ImpSection>(doc, 'imp-section', '', part, true);
      s.setAttribute('open', ''); s.setAttribute('sticky', ''); s.appendChild(body); return s;
    };
    const setT = (e: { title: string }, v: string): void => { if (e.title !== v) e.title = v; };
    const closeMenus = (): void => { if (menu.open) menu.hide(); if (optMenu.open) optMenu.hide(); };

    const wrap = mkEl(doc, 'section', 'sb-root swarm-br');
    wrap.dataset['widget'] = 'swarm.brief'; wrap.setAttribute('aria-label', 'Brief');

    const scroll = mkEl<ImpScroll>(doc, 'imp-scroll', 'sb-col sb-g2 sb-scr', 'scroll');
    scroll.onRefresh = async () => { await ctl.refresh({ invalidate: true }); };
    const fBar = mkEl(doc, 'div', 'sb-wrap', 'filter-bar', true), fChips = mkEl(doc, 'div', 'sb-wrap');
    const fClr = mkBtn(doc, 'ghost', 'clear-filter', { label: 'Clear', icon: 'x' }).btn;
    onAct(fClr, () => setQ(''), sig); fBar.append(fChips, fClr);

    const loader = createDelayedLoader(doc, 4, false, sig, wrap);
    const card = mkEl<ImpStateCard>(doc, 'imp-state-card', '', 'state-card', true);
    const cClr = mkBtn(doc, 'secondary', 'clear-filter-empty', { label: 'Clear filter' }).btn;
    const retry = mkBtn(doc, 'secondary', 'retry-brief', { label: 'Retry', icon: 'refresh-cw' }).btn;
    onAct(cClr, () => setQ(''), sig); onAct(retry, () => { void ctl.refresh({ invalidate: true }); }, sig);

    const wList = mkEl(doc, 'div', 'sb-col sb-g2', 'waiting-list'), wSec = mkSec('waiting-section', wList);
    const actList = mkEl(doc, 'div', 'sb-act-list', 'active-list'), actSec = mkSec('active-section', actList);
    const truncNote = mkEl(doc, 'div', 'sb-meta', 'truncation-note', true);
    const zero = mkEl<ImpStateCard>(doc, 'imp-state-card', '', 'zero-state', true);
    zero.kind = 'empty'; zero.icon = 'check-circle'; zero.title = BRIEF_EMPTY_TITLE;
    const ansStrip = mkEl(doc, 'section', 'imp-decision-card-answered-strip', 'answered-strip', true);
    const ansStub = (a: BriefAnsweredItem): BriefDecideItem =>
      ({ id: a.id, revision: 'ans', title: a.headline, summary: '', detail: {} }) as unknown as BriefDecideItem;

    const menu = mkSnoozeMenu(doc, 'brief-snooze-menu', sig);
    const optMenu = mkSnoozeMenu(doc, 'brief-options-menu', sig, 'Decision options');
    const saveSources = bindBriefSourcesPref(ctx.state, ctl.getStoreId, (next, init) => ctl.setSources(next, !init), sig);
    const srcBar = mountBriefSourcesBar(doc, { signal: sig, onChange: saveSources, onOpen: closeMenus });
    scroll.append(srcBar.bar, fBar, loader.el, card, wSec, actSec, truncNote, zero, ansStrip);
    wrap.append(scroll, menu, optMenu, srcBar.pop);
    root.replaceChildren(wrap);
    const sticky = attachStickySections(scroll, { signal: sig });

    const wMap = new Map<string, ActRow>(), actMap = new Map<string, BriefActiveRow>();
    const findRow = (id: string): HTMLElement | null => wMap.get(id)?.main ?? null;

    const focusRow = (id: string, fromDetail = false): void => {
      const edBlk = (): boolean => {
        const ae = doc.activeElement;
        return isEditableElement(ae) && !(fromDetail && ae?.closest?.('[data-widget="swarm.brief_detail"]'));
      };
      if (sig.aborted || !wrap.isConnected || edBlk() || hasOpenOverlay(doc)) return;
      const run = (): void => {
        if (sig.aborted || edBlk() || hasOpenOverlay(doc) || !isElementVisible(wrap) || isElementInert(wrap)) return;
        const t = id ? findRow(id) : null;
        if (t?.isConnected && isElementVisible(t)) { t.focus({ preventScroll: true }); t.scrollIntoView?.({ block: 'nearest' }); }
      };
      const w = doc.defaultView;
      if (w?.requestAnimationFrame) w.requestAnimationFrame(run); else queueMicrotask(run);
    };

    const toggleOptionsMenu = (anchor: HTMLElement, item: BriefDecideItem): void => {
      if (optMenu.open && optMenu.anchor === anchor) { optMenu.hide(); return; }
      if (menu.open) menu.hide();
      const opts = item.actions.filter(isOptAct);
      const rc = resolveBriefCard(item);
      const recNorm = rc.recommendation ? normalizeDecisionText(rc.recommendation) : '';
      const defNorm = item.default_option ? normalizeDecisionText(item.default_option) : '';
      const findOptIdx = (n: string): number => n ? opts.findIndex((a) => matchOptNorm(a.label, n, rc.isApproval)) : -1;
      const rIdx = findOptIdx(recNorm), dIdx = rIdx < 0 ? findOptIdx(defNorm) : -1;
      const recIdx = rIdx >= 0 ? rIdx : dIdx >= 0 ? dIdx : opts.findIndex((a) => a.primary);
      const items: MenuItem[] = opts.map((a, i) => ({
        id: a.id,
        label: i === recIdx && !/\(rec\)\s*$/i.test(a.label) ? `${a.label} (rec)` : a.label,
        ...(a.door === 'one_way' ? { tone: 'danger' as const } : {}),
        onSelect: () => { optMenu.hide(); void ctl.runAction(item, a); },
      }));
      if (items.length) items.push({ kind: 'separator' });
      items.push({
        id: 'reply-detail',
        label: 'Reply in detail\u2026',
        onSelect: () => { optMenu.hide(); openItem(item.id, true); },
      });
      optMenu.items = items;
      optMenu.show(anchor);
    };

    const runSlot = (it: BriefDecideItem, slot: ResolvedCardAction | BriefSwipeSlot | undefined): void => {
      if (!slot) return;
      if (slot.mode === 'snooze-tomorrow') {
        const ps = buildSnoozePresets(ctl.now());
        const tom = ps.find((p) => p.id === 'tomorrow') ?? ps[0]!;
        void ctl.snooze(it, tom.untilMs, tom.label);
        return;
      }
      if (slot.mode === 'reply') { openItem(it.id, true, false, buildProseReplyDraft(it)); return; }
      if (slot.mode === 'open-detail') { openItem(it.id, false); return; }
      const sn = ctl.projected.peek();
      if (sn && slot.action) invokeBriefAction(ctl, ctx, doc, sn, it, slot.action, (id, fb) => openItem(id, fb, false, fb ? buildProseReplyDraft(it) : undefined));
    };

    attachRowSwipe(scroll, {
      rowSelector: '.sb-sw',
      surfaceSelector: 'imp-decision-card.sb-row',
      allowSurfaceSelector: 'button.imp-decision-card-main',
      canStart: () => !menu.open && !optMenu.open && !srcBar.pop.open,
      resolveRow: (rowEl) => {
        const id = rowEl.dataset['key'] ?? '';
        const entry = id ? wMap.get(id) : undefined;
        return entry ? resolveBriefSwipeActions(entry.item) : null;
      },
      onCommit: ({ row, side, tier, action }) => {
        const id = row.dataset['key'] ?? '';
        const entry = id ? wMap.get(id) : undefined;
        if (!entry) return;
        const liveSlot = resolveBriefSwipeActions(entry.item)[side]?.[tier];
        if (liveSlot && liveSlot.id === action.id && liveSlot.door === action.door) runSlot(entry.item, liveSlot);
      },
      signal: sig,
    });

    const syncBtn = (btn: ImpButton, lbl: HTMLSpanElement, ic: ImpIcon, slot: ResolvedCardAction | undefined, item: BriefDecideItem, title: string, actionHint: string, nowMs: number): void => {
      btn.hidden = !slot;
      if (!slot) return;
      const icName = actionIcon(slot.mode, slot.dataAction, slot.action);
      if (ic.name !== icName) ic.name = icName;
      const st = slot.action && slot.mode === 'action' ? ctl.getActionState(item, slot.action, nowMs) : null;
      const text = applyBriefActionBtnState(btn, lbl, st, slot.label, slot.dataAction === 'primary' ? actionHint : '');
      btn.variant = slot.variant; btn.dataset['action'] = slot.dataAction;
      if (slot.action) { btn.dataset['actionId'] = slot.action.id; btn.dataset['door'] = slot.action.door; }
      else { delete btn.dataset['actionId']; delete btn.dataset['door']; }
      btn.setAttribute('aria-label', `${text}: ${title}`);
    };

    const syncActList = (map: Map<string, ActRow>, parent: HTMLElement, items: readonly BriefDecideItem[], sel: string, nowMs: number): void =>
      syncKeyed(map, parent, items, (x) => x.id, (init) => {
        const outer = mkEl(doc, 'div', 'sb-sw');
        outer.dataset['key'] = init.id;
        const rw = mkEl<ImpDecisionCard>(doc, 'imp-decision-card', 'sb-row');
        rw.dataset['itemId'] = init.id;
        const main = mkEl<HTMLButtonElement>(doc, 'button', 'imp-decision-card-main');
        main.type = 'button'; main.dataset['key'] = init.id;
        const hd = mkEl(doc, 'span', 'imp-decision-card-header');
        const badge = mkBadge(doc, 'neutral');
        const hMeta = mkEl<HTMLSpanElement>(doc, 'span', 'imp-decision-card-meta');
        const age = mkEl<HTMLSpanElement>(doc, 'span', 'imp-decision-card-age');
        hd.append(badge, hMeta, age);
        const title = mkEl<HTMLSpanElement>(doc, 'span', 'imp-decision-card-title', 'card-title');
        const fields = mkEl<HTMLSpanElement>(doc, 'span', 'imp-decision-card-fields', 'card-fields', true);
        const origin = mkEl<HTMLSpanElement>(doc, 'span', 'imp-decision-card-line', 'card-origin', true);
        const why = mkEl<HTMLSpanElement>(doc, 'span', 'imp-decision-card-line', 'card-why', true); why.dataset['clamp'] = '2';
        const prompt = mkEl<HTMLSpanElement>(doc, 'span', 'imp-decision-card-line', 'card-prompt', true); prompt.dataset['clamp'] = '2'; prompt.dataset['emphasis'] = 'primary';
        const aux = mkEl<HTMLSpanElement>(doc, 'span', 'imp-decision-card-line', 'card-aux', true);
        fields.append(prompt, why, aux, origin);
        main.append(hd, title, fields);

        const cDec = mkEl(doc, 'div', 'imp-decision-card-body', 'canonical-decision', true);
        const acts = mkEl(doc, 'div', 'imp-decision-card-actions', 'card-actions');
        const p = mkBtn(doc, 'secondary', 'primary', { label: '', icon: 'check' });
        const snz = mkBtn(doc, 'ghost', 'snooze', { label: 'Snooze', icon: 'hourglass' }).btn;
        snz.title = 'Snooze';
        armMenuBtn(snz, menu);
        const s = mkBtn(doc, 'ghost', 'secondary', { label: '', icon: 'check' });
        acts.append(p.btn, snz, s.btn);
        rw.append(main, cDec, acts);
        outer.appendChild(rw);
        const e: ActRow = {
          outer, wrap: rw, main, badge, hMeta, age, title, fields, origin, why, prompt, aux, cDec, acts,
          pri: p.btn, priLbl: p.lbl!, priIc: p.ic!, snz, sec: s.btn, secLbl: s.lbl!, secIc: s.ic!,
          item: init, priSlot: undefined, secSlot: undefined,
        };
        main.addEventListener('click', () => { if (!main.isConnected) return; openItem(e.item.id); }, { signal: sig });
        onAct(p.btn, () => runSlot(e.item, e.priSlot), sig);
        onAct(snz, () => { if (optMenu.open) optMenu.hide(); toggleSnoozeMenu(menu, snz, ctl, e.item); }, sig);
        onAct(s.btn, () => {
          if (e.secSlot?.mode === 'options-menu') toggleOptionsMenu(e.sec, e.item);
          else runSlot(e.item, e.secSlot);
        }, sig);
        return e;
      }, (e, d) => {
        const rc = resolveBriefCard(d), ageStr = relTime(d.since_ms, nowMs), on = sel === d.id;
        e.item = d; e.outer.dataset['key'] = d.id; e.wrap.dataset['kind'] = d.kind; e.wrap.dataset['tone'] = rc.kindTone; e.wrap.dataset['selected'] = String(on);
        e.main.setAttribute('aria-pressed', String(on));
        if (e.badge.tone !== rc.kindTone) e.badge.tone = rc.kindTone;
        setText(e.badge, rc.kindLabel);
        const hmParts = [
          `P${d.priority}`,
          ...(d.blocks_count ? [`blocks ${d.blocks_count}`] : []),
          ...(rc.sourceLabel ? [rc.sourceLabel] : []),
          ...(rc.requestedBy ? [rc.requestedBy] : []),
        ];
        const hm = hmParts.join(DOT);
        setText(e.hMeta, hm); e.hMeta.title = hm;
        setText(e.age, ageStr);
        setText(e.title, rc.title); e.title.title = rc.title;
        const canon = syncCanon(doc, e.cDec, d, ctl, menu, sig, nowMs, rc.requestedBy, () => { if (optMenu.open) optMenu.hide(); }, ctx);
        if (canon) {
          e.wrap.dataset['canonical'] = 'true';
          e.fields.hidden = e.acts.hidden = true;
          if (optMenu.anchor === e.sec) { if (optMenu.open) optMenu.hide(); optMenu.anchor = null; }
          return e.outer;
        }
        delete e.wrap.dataset['canonical'];
        e.acts.hidden = false;
        const hasP = setDecisionLine(doc, e.prompt, rc.promptLabel, rc.prompt);
        const hasW = setDecisionLine(doc, e.why, 'Why:', rc.why);
        const hasA = setDecisionLine(doc, e.aux, rc.auxLabel, rc.aux);
        const hasO = setDecisionLine(doc, e.origin, 'From:', rc.originTitle);
        e.fields.hidden = !(hasP || hasW || hasA || hasO);

        const slots = resolveCardActions(d);
        e.priSlot = slots.find((x) => x.dataAction === 'primary');
        const snzIdx = slots.findIndex((x) => x.dataAction === 'snooze');
        e.secSlot = slots.find((x) => x.dataAction !== 'primary' && x.dataAction !== 'snooze');
        syncBtn(e.pri, e.priLbl, e.priIc, e.priSlot, d, rc.title, rc.actionHint, nowMs);
        syncBtn(e.sec, e.secLbl, e.secIc, e.secSlot, d, rc.title, rc.actionHint, nowMs);
        if (e.secSlot?.mode === 'options-menu') {
          if (!e.sec.hasAttribute('aria-haspopup')) armMenuBtn(e.sec, optMenu);
          else if (optMenu.id) e.sec.setAttribute('aria-controls', optMenu.id);
        } else {
          if (optMenu.anchor === e.sec) { if (optMenu.open) optMenu.hide(); optMenu.anchor = null; }
          for (const a of ['haspopup', 'expanded', 'controls']) e.sec.removeAttribute(`aria-${a}`);
        }
        e.snz.hidden = snzIdx < 0;
        e.snz.setAttribute('aria-label', `Snooze ${rc.title}`);
        if (menu.id && !e.snz.hasAttribute('aria-controls')) e.snz.setAttribute('aria-controls', menu.id);
        const secIdx = e.secSlot ? slots.indexOf(e.secSlot) : -1;
        const order = secIdx >= 0 && snzIdx >= 0 && secIdx < snzIdx ? [e.pri, e.sec, e.snz] : [e.pri, e.snz, e.sec];
        for (let i = 0; i < order.length; i++) if (e.acts.children[i] !== order[i]) e.acts.insertBefore(order[i]!, e.acts.children[i] ?? null);
        return e.outer;
      }, (e) => {
        if (menu.open && menu.anchor && !isStr(menu.anchor) && e.wrap.contains(menu.anchor)) menu.hide();
        if (optMenu.open && optMenu.anchor === e.sec) optMenu.hide();
      });

    const fvSig = computed(() => { const s = ctl.projected.value; return s ? filterBriefView(s, querySig.value) : null; });
    ctl.setAdvanceHandler((fromId, nextId, meta) => {
      if (activeItem.peek() !== fromId) return;
      navBrief(ctx, { view: 'brief', item: nextId, replace: true });
      if (!meta.fromReply) focusRow(nextId);
      if (!nextId) announce(BRIEF_EMPTY_TITLE, 'polite', doc);
    }, sig, () => fvSig.peek()?.decide.map((d) => d.id) ?? []);

    let prevItem = activeItem.peek(), lastQ = '';
    const hideCard = (): void => { syncClearFilterAction(card, cClr, false); syncClearFilterAction(card, retry, false); card.hidden = true; };
    const showCard = (kind: ImpStateCard['kind'], title: string, desc: string, clr: boolean, ret: boolean): void => {
      card.kind = kind; card.title = title; card.description = desc;
      syncClearFilterAction(card, cClr, clr); syncClearFilterAction(card, retry, ret); card.hidden = false;
    };

    effect(() => {
      void ctl.actionTick.value;
      const snap = ctl.projected.value, fv = fvSig.value, isLoad = ctl.loading.value, err = ctl.error.value;
      const q = querySig.value, sel = activeItem.value, off = ctx.state.sync?.value.phase === 'offline';
      const nowMs = snap ? Math.max(snap.now_ms, ctl.now()) : ctl.now();

      fBar.hidden = !q;
      if (q !== lastQ) {
        lastQ = q;
        const { tags, rest } = splitSearchTagTokens(q);
        const chips = tags.map((tg) => { const b = mkBadge(doc, 'accent'); b.dataset['filterTag'] = tg; b.textContent = `#${tg}`; return b; });
        if (rest.trim()) { const b = mkBadge(doc); b.textContent = rest.trim(); chips.push(b); }
        fChips.replaceChildren(...chips);
      }

      const srcOv = ctl.sources.value;
      const selSrc = resolveBriefSources(srcOv ?? snap?.sources ?? null, null, { plugins: snap?.plugins ?? null });
      srcBar.sync(
        snap ? formatBriefSummary(snap.decide_count, snap.active?.length ?? 0, snap.snoozed_count) : '',
        selSrc,
        snap?.plugins ?? null,
      );

      if (!snap || !fv) {
        closeMenus();
        wSec.hidden = actSec.hidden = truncNote.hidden = zero.hidden = true;
        renderAnsweredDecisionStrip(doc, [], { host: ansStrip });
        wMap.clear(); actMap.clear();
        for (const el of [wList, actList]) if (el.firstChild) el.replaceChildren();
        if (err && !isLoad && !off) {
          loader.sync(false, scroll); wrap.dataset['loadState'] = 'error';
          showCard('error', 'Could not load Brief', err, false, true);
        } else {
          const ls = loader.setState({ hasContent: false, loading: isLoad, offlineEmpty: !!off, hasFilter: false });
          loader.sync(isLoad, scroll);
          if (ls === 'offline') showCard('offline', 'Brief unavailable offline', 'Reconnect to load your latest items.', false, true);
          else hideCard();
        }
        prevItem = sel; return;
      }

      loader.sync(false, scroll);
      if (fv.hasFilter && !fv.totalMatches) {
        wrap.dataset['loadState'] = 'empty-filtered';
        showCard('empty', 'No matching items', `Nothing in Brief matches "${q}".`, true, false);
      } else {
        wrap.dataset['loadState'] = !snap.decide_count && !fv.decide.length && !fv.active.length && !fv.hasFilter ? 'empty' : 'content';
        hideCard();
      }

      syncActList(wMap, wList, fv.decide, sel, nowMs);
      wSec.hidden = !fv.decide.length;
      if (fv.decide.length) setT(wSec, `${BRIEF_WAITING_LABEL} (${fv.decide.length})`);

      syncBriefActiveList(doc, actList, actMap, fv.active, nowMs, relTime, (a) => goRoute(ctx, snap, a.route), sig);
      actSec.hidden = !fv.active.length;
      if (fv.active.length) setT(actSec, `${BRIEF_ACTIVE_LABEL} (${fv.active.length})`);

      const isTrunc = (snap.decide_truncated || snap.decide_count > snap.decide.length) && snap.decide.length > 0;
      truncNote.hidden = !isTrunc || (fv.hasFilter && !fv.totalMatches);
      if (!truncNote.hidden) {
        setText(truncNote, fv.hasFilter
          ? `Filtered from ${snap.decide.length} of ${snap.decide_count} items.`
          : `Showing ${snap.decide.length} of ${snap.decide_count} items.`);
      }

      zero.hidden = fv.hasFilter || fv.decide.length > 0 || snap.decide_count > 0 || fv.active.length > 0;
      if (!zero.hidden) {
        const ds = formatBriefZeroDesc(selSrc.size, snap.snoozed_count);
        if (zero.description !== ds) zero.description = ds;
      }

      renderAnsweredDecisionStrip(doc, fv.hasFilter ? [] : (snap.answered ?? []), {
        host: ansStrip, signal: sig,
        formatTime: (ms) => relTime(ms, nowMs),
        formatTitleTime: (ms) => formatDate(ms),
        pingState: (a, act) => ctl.getActionState(ansStub(a), act, nowMs),
        onPingLead: (a, act) => { void ctl.runAction(ansStub(a), act); },
        onOpen: (a) => goRoute(ctx, snap, a.route),
      });

      if (prevItem && !sel) focusRow(prevItem, true);
      prevItem = sel;
      sticky.measure();
    }, { signal: sig });

    let sVer = 0;
    registerPageSearch(wrap, {
      id: 'swarm.brief', label: 'Search Brief', placeholder: 'Search Brief or #tag\u2026',
      version: computed(() => (void fvSig.value, ++sVer)),
      filterActive: computed(() => !!querySig.value),
      getTags: () => BRIEF_SEARCH_TAGS, getFilter: () => querySig.peek(), applyFilter: setQ, clearFilter: () => setQ(''),
      getItems: (): PageSearchItem[] => {
        const s = ctl.projected.peek(); if (!s) return [];
        return [
          ...orderBriefDecide(s.decide).map((d) => {
            const km = KIND_META[d.kind] ?? KIND_META.decision, rc = resolveBriefCard(d);
            return {
              id: d.id, label: rc.title, description: rc.why || rc.prompt || d.summary,
              category: BRIEF_WAITING_LABEL,
              badge: rc.kindLabel, icon: km.icon, tags: dTags(d),
              onSelect: () => openItem(d.id), resolveTarget: () => findRow(d.id),
            };
          }),
          ...activeSearchItems(s.active, (a) => goRoute(ctx, s, a.route), actMap),
        ];
      },
    }, sig);

    const regCmd = opts.registerCommand
      ? (sp: CommandSpec): void => { opts.registerCommand!(sp, sig); }
      : typeof ctx.registerCommand === 'function'
        ? (sp: CommandSpec): void => { ctx.registerCommand(sp); }
        : null;
    if (regCmd) {
      const capSel = '[data-focus-capture]:not([data-focus-capture="false"])';
      for (const [id, title, description, dir] of [
        ['swarm.brief.next', 'Brief: Next item', 'Move to the next visible Brief row.', 1],
        ['swarm.brief.prev', 'Brief: Previous item', 'Move to the previous visible Brief row.', -1],
      ] as const) {
        regCmd({
          id, title, description, category: 'Brief', door: 'read', capabilities: ['ui.navigate'],
          run: (_a: Record<string, unknown>, cc?: CommandContext) => {
            if (sig.aborted || !wrap.isConnected || !isElementVisible(wrap) || isElementInert(wrap)) return { value: false };
            if (cc?.source === 'keyboard') {
              const ae = doc.activeElement, t = cc.target ?? ae;
              if (isEditableElement(ae) || isEditableElement(t) || ae?.closest?.(capSel) || t?.closest?.(capSel) || hasOpenOverlay(doc) || doc.querySelector(OVERLAY_SEL)) return { value: false };
            }
            const fv = fvSig.peek(); if (!fv) return { value: false };
            const ids = fv.decide.map((x) => x.id);
            if (!ids.length) return { value: false };
            const cur = activeItem.peek(), i = cur ? ids.indexOf(cur) : -1;
            const next = ids[dir > 0 ? (i < 0 ? 0 : Math.min(ids.length - 1, i + 1)) : (i < 0 ? ids.length - 1 : Math.max(0, i - 1))]!;
            if (next !== cur) openItem(next, false, !!cur);
            focusRow(next);
            return { value: true };
          },
        });
      }
    }

    ctl.setActive(true);
    const hydrated = ctl.hydrateFromCache();
    const mode = resolveBriefMountRefresh(hydrated, ctl.projected.peek(), ctl.getCache(), ctl.getStoreId(), ctl.now(), ctl.isOffline(), ctl.sources.peek());
    if (mode !== 'skip' && !ctl.loading.peek()) void ctl.refresh(mode === 'invalidate' ? { invalidate: true } : undefined);
  };
}
