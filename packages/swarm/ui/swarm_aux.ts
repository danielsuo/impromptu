// Lazy auxiliary-view projections and reactive bindings for swarm's `chat` and `agents` pages.
// Excluded from `index.js` static closure so cold root boot pays 0 requests for aux rendering.
import { MISSING_VALUE } from '@imp/core/format.js';
import type { ImpClient } from '@imp/core/host/client.js';
import type { QueryResult } from '@imp/core/mount.js';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive.js';
import type { JsonObject, NodeRecord, SyncTransport, TransportCommitResult } from '@imp/core/state.js';
import type { SwarmVerbIo } from './brief_sources.js';
import { isCosDraftLinkedDecision, projectCanonicalDecisionNode, projectLegacyDecisionNode } from '@imp/components/decision_commit.js';
import type { BriefAction, BriefDecideItem, BriefDecideKind, BriefLinks, BriefReplyTarget, BriefSnapshot } from './brief.js';
import { STATE_BADGE_TONE, getAgentsPetMoodSignal } from './agents_pet.js';
import { type AnyUiState, acquireSwarmBus, hasNonActorTag } from './bus.js';
import {
  acquireChannelMuteStore,
  cacheMatchesStore,
  fetchSwarmSnap,
  getSharedOfflineCache,
  invalidateSwarmGet,
  isSwarmAuthBlocked,
  peekSwarmSnap,
  watchSwarmCacheScope,
  wipeSwarmAuth,
} from './channel_mute.js';
import {
  type ChatChannelItem,
  MAIN_CHANNEL,
  buildVisibleChannels,
  mergeChannelNodes,
  projectPluginChannels,
  projectUserChannels,
} from './channels.js';
import type { AgentsMoodResult } from './graph.js';
import { getBusChannelMentions, getBusChannelUnread } from './history.js';

export type SwarmAuxTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface SwarmAuxViewRow {
  readonly key: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly value?: string;
  readonly badge?: string;
  readonly tone?: SwarmAuxTone;
  readonly params?: Readonly<Record<string, string>>;
}

export interface SwarmAuxViewSnapshot {
  readonly state: 'ready' | 'loading' | 'empty' | 'offline' | 'error';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: SwarmAuxTone;
  readonly kpi?: string;
  readonly kpiTone?: 'ok' | 'warn' | 'danger';
  readonly sub?: string;
  readonly rows?: readonly SwarmAuxViewRow[];
  readonly totalRows?: number;
  readonly emptyText?: string;
  readonly meta?: string;
  readonly actionLabel: string;
}

export interface SwarmAuxRenderContext {
  readonly signal: AbortSignal;
  readonly update: (snapshot: SwarmAuxViewSnapshot | null) => void;
}

export interface SwarmChatAuxSource {
  readonly chQuery: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly state: AnyUiState;
  readonly read: () => readonly ChatChannelItem[];
}

export interface ChatAuxInput {
  readonly channels: readonly ChatChannelItem[];
  readonly activeChannel: string;
  readonly unreadTotal: number;
  readonly mentionsTotal: number;
  readonly unreadKnown: boolean;
  readonly offline: boolean;
  readonly getUnread: (channelId: string) => number;
  readonly getMentions: (channelId: string) => number;
  readonly isMuted: (channelId: string) => boolean;
}

/** Projects unread/mention counts and up to 5 active channels into a dense Chat auxiliary snapshot. */
export function buildChatAuxSnapshot(i: ChatAuxInput): SwarmAuxViewSnapshot {
  const kn = i.unreadKnown, off = i.offline, cs = i.channels, n = cs.length;
  const nn = (v: number) => Math.max(0, Math.trunc(v));
  const pl = (k: number, w: string) => `${k} ${w}${k === 1 ? '' : 's'}`;
  const rows: SwarmAuxViewRow[] = cs
    .map((c, x) => ({ c, x, u: kn ? nn(i.getUnread(c.id)) : 0, m: kn ? nn(i.getMentions(c.id)) : 0, mu: i.isMuted(c.id), ac: c.id === i.activeChannel }))
    .sort((a, b) => +(b.m > 0 && !b.mu) - +(a.m > 0 && !a.mu) || +(b.u > 0 && !b.mu) - +(a.u > 0 && !a.mu) || +b.ac - +a.ac || b.u - a.u || a.x - b.x)
    .slice(0, 5)
    .map(({ c, u, m, mu, ac }) => {
      const s = ac ? 'Active' : mu ? 'Muted' : c.source === 'plugin' ? 'Plugin' : '';
      const b = { key: c.id, label: c.label || c.id, ...(s ? { subtitle: s } : {}), params: { channel: c.id } };
      return !kn ? { ...b, value: MISSING_VALUE }
        : m > 0 ? { ...b, badge: `@${m}`, tone: mu ? 'neutral' : 'warn' }
        : u > 0 ? { ...b, badge: String(u), tone: mu ? 'neutral' : 'accent' }
        : { ...b, value: '0' };
    });
  const ut = kn ? nn(i.unreadTotal) : 0, mt = kn ? nn(i.mentionsTotal) : 0, cl = pl(n, 'channel');
  const sub = mt > 0 ? `${pl(mt, 'mention')} · ${cl}` : n > 0 ? cl : '';
  return {
    state: rows.length ? 'ready' : off ? 'offline' : 'empty',
    title: 'Chat',
    ...(mt > 0 ? { badge: `@${mt}`, badgeTone: 'warn' as const } : ut > 0 ? { badge: `${ut} unread`, badgeTone: 'accent' as const } : off ? { badge: 'Offline', badgeTone: 'neutral' as const } : {}),
    kpi: !kn ? MISSING_VALUE : ut > 0 ? `${ut} unread` : 'All caught up',
    ...(sub ? { sub } : {}),
    rows,
    totalRows: n,
    emptyText: off ? 'Chat unavailable offline.' : 'No active channels.',
    actionLabel: 'Open Chat',
  };
}

/** Projects `AgentsMoodResult` into a `<= 5`-row auxiliary view aligned with `swarm.agents_pet`. */
export function buildAgentsAuxSnapshot(
  m: AgentsMoodResult | null,
  opts?: { readonly offline?: boolean },
): SwarmAuxViewSnapshot {
  const off = !!opts?.offline, base = { title: 'Agents', actionLabel: 'Open Agents' };
  if (!m) return { ...base, state: off ? 'offline' : 'loading', emptyText: off ? 'Agents unavailable offline.' : 'Loading agents…' };
  const c = m.counts;
  const rows: SwarmAuxViewRow[] = m.priorityAgents.slice(0, 5).map((a) => {
    const rt = STATE_BADGE_TONE[a.state], d = a.attentionReason || a.activeForm || a.activitySummary || a.role || a.stateLabel;
    return {
      key: a.id,
      label: a.id,
      ...(d ? { subtitle: d } : {}),
      badge: a.stateLabel,
      tone: rt === 'info' || (off && rt === 'ok') ? 'neutral' : rt,
      params: { agent: a.id, human: '', focus: '' },
    };
  });
  return {
    ...base,
    state: rows.length ? 'ready' : 'empty',
    ...(c.attention > 0
      ? { badge: `${c.attention} attn`, badgeTone: (c.error > 0 || c.throttled > 0 ? 'danger' : 'warn') as 'danger' | 'warn' }
      : off ? { badge: 'Offline', badgeTone: 'neutral' as const }
      : c.working > 0 ? { badge: `${c.working} working`, badgeTone: 'ok' as const } : {}),
    kpi: m.headline,
    rows,
    totalRows: c.online,
    emptyText: 'No active agents.',
  };
}

type SyncSig = ReadonlySignal<{ readonly phase?: string }> | undefined;

/** Lazily binds the `chat` page's auxiliary view (`unreadRev > 0` signals a known unread count). */
export function bindChatAux(
  doc: Document | null,
  unread: ReadonlySignal<{ readonly count: number; readonly mentions?: number }>,
  unreadRev: ReadonlySignal<number>,
  srcSig: ReadonlySignal<SwarmChatAuxSource | null> | null,
  sync: SyncSig,
  ctx: SwarmAuxRenderContext,
): void {
  if (ctx.signal.aborted) return;
  const bus = doc ? acquireSwarmBus(doc, ctx.signal) : null;
  const mutes = bus ? acquireChannelMuteStore(bus) : null;
  effect(() => {
    const rev = unreadRev.value;
    const u = unread.value;
    const src = srcSig ? srcSig.value : null;
    const overlay = bus ? bus.channelOverlay.value : undefined;
    const chItems = src && overlay ? mergeChannelNodes(src.chQuery.value.items, overlay) : (src ? src.chQuery.value.items : []);
    const channels = buildVisibleChannels(projectPluginChannels(chItems, bus?.disabledPlugins.value), projectUserChannels(chItems));
    const muted = mutes ? mutes.muted.value : null;
    const offline = (sync?.value.phase ?? src?.state.sync?.value.phase) === 'offline';
    const snap = buildChatAuxSnapshot({
      channels,
      activeChannel: bus ? bus.activeChannel.value : MAIN_CHANNEL,
      unreadTotal: u.count,
      mentionsTotal: u.mentions ?? 0,
      unreadKnown: rev > 0,
      offline,
      getUnread: (id) => (bus ? getBusChannelUnread(bus, id, true) : 0),
      getMentions: (id) => (bus ? getBusChannelMentions(bus, id) : 0),
      isMuted: (id) => Boolean(muted?.has(id)),
    });
    untrack(() => ctx.update(snap));
  }, { signal: ctx.signal });
}

/** Lazily binds the `agents` page's auxiliary view to the live `swarm.agents_pet` mood signal. */
export function bindAgentsAux(
  doc: Document | null,
  sync: SyncSig,
  ctx: SwarmAuxRenderContext,
): void {
  if (ctx.signal.aborted) return;
  const moodSig = doc ? getAgentsPetMoodSignal(doc) : null;
  effect(() => {
    const snap = buildAgentsAuxSnapshot(moodSig ? moodSig.value : null, {
      offline: sync?.value.phase === 'offline',
    });
    untrack(() => ctx.update(snap));
  }, { signal: ctx.signal });
}

export interface BriefAuxInput {
  readonly decide_count: number;
  readonly decide: readonly {
    readonly id: string;
    readonly kind: string;
    readonly title: string;
    readonly summary: string;
  }[];
  readonly active?: readonly { readonly id: string }[];
}

const BRIEF_AUX_KIND: Readonly<Record<string, readonly [string, SwarmAuxTone]>> = {
  approval: ['Approve', 'warn'],
  decision: ['Decision', 'accent'],
  blocked: ['Blocked', 'danger'],
  review: ['Review', 'neutral'],
  triage: ['Triage', 'neutral'],
};

/** Projects a Brief snapshot into a `<= 5`-row auxiliary view ordered Needs you (decisions first), with active count. */
export function buildBriefAuxSnapshot(
  b: BriefAuxInput | null,
  opts?: { readonly offline?: boolean; readonly error?: boolean },
): SwarmAuxViewSnapshot {
  const off = !!opts?.offline, base = { title: 'Brief', actionLabel: 'Open Brief' };
  if (!b) {
    return opts?.error
      ? { ...base, state: 'error', emptyText: 'Could not load Brief.' }
      : { ...base, state: off ? 'offline' : 'loading', emptyText: off ? 'Brief unavailable offline.' : 'Loading Brief\u2026' };
  }
  const n = Math.max(0, Math.trunc(b.decide_count));
  const w: BriefAuxInput['decide'][number][] = [], a: BriefAuxInput['decide'][number][] = [];
  for (const d of b.decide) (d.kind === 'approval' || d.kind === 'decision' || d.kind === 'review' ? w : a).push(d);
  const rows: SwarmAuxViewRow[] = [...w, ...a].slice(0, 5).map((d) => {
    const [badge, tone] = BRIEF_AUX_KIND[d.kind] ?? ['Item', 'neutral'];
    return { key: d.id, label: d.title, ...(d.summary ? { subtitle: d.summary } : {}), badge, tone, params: { item: d.id } };
  });
  const ac = b.active?.length ?? 0;
  const kpi = [n ? `${n} ${n === 1 ? 'needs' : 'need'} you` : '', ac ? `${ac} active` : ''].filter(Boolean).join(' \u00b7 ');
  return {
    ...base,
    state: rows.length ? 'ready' : 'empty',
    ...(n > 0 ? { badge: String(n), badgeTone: 'warn' as const } : off ? { badge: 'Offline', badgeTone: 'neutral' as const } : {}),
    kpi: kpi || BRIEF_EMPTY_TITLE,
    rows,
    totalRows: n,
    emptyText: `${BRIEF_EMPTY_TITLE}.`,
  };
}

/** Lazily binds the `brief` page's auxiliary view without pulling `brief.js` into Chat/Agents hover. */
export function bindBriefAux(
  doc: Document | null,
  client: Pick<ImpClient, 'fetch'> | null,
  sync: ReadonlySignal<{ readonly phase?: string; readonly storeId?: string; readonly storeEpoch?: number; readonly authRequired?: boolean }> | undefined,
  ctx: SwarmAuxRenderContext,
): void {
  if (ctx.signal.aborted) return;
  const local = signal<BriefAuxInput | null>(null);
  const failed = signal(false);
  const getSid = (): string => sync?.peek().storeId?.trim() || 'default';
  const getCache = () => getSharedOfflineCache();
  void import('./brief.js').then((m) => {
    if (ctx.signal.aborted) return;
    const live = m.getBriefController(doc);
    if (live) {
      effect(() => {
        const snap = buildBriefAuxSnapshot(live.projected.value, {
          offline: sync?.value.phase === 'offline',
          error: Boolean(live.error.value && !live.loading.value),
        });
        untrack(() => ctx.update(snap));
      }, { signal: ctx.signal });
      if (!live.projected.peek() && !live.loading.peek()) void live.refresh();
      return;
    }
    let auxEp = 0;
    const load = (): void => {
      if (ctx.signal.aborted || isSwarmAuthBlocked(sync?.peek())) return;
      const sid = getSid(), cache = getCache(), myEp = auxEp;
      const peeked = peekSwarmSnap(cache, m.BRIEF_SNAP_NAME, sid, m.parseBriefResponse);
      if (peeked) { local.value = peeked; failed.value = false; }
      if (sync?.peek().phase === 'offline') return;
      void fetchSwarmSnap({
        client,
        url: m.withStoreId(m.BRIEF_API_PATH, sid),
        snapName: m.BRIEF_SNAP_NAME,
        storeId: sid,
        cache,
        signal: ctx.signal,
        fallbackOnError: !local.peek(),
        getSeq: (d) => d?.head_seq,
        map: m.parseBriefResponse,
      }).then((r) => {
        if (ctx.signal.aborted || myEp !== auxEp) return;
        if (!r.ok && r.status === 401) { auxEp++; wipeSwarmAuth(cache, sid); local.value = null; failed.value = true; return; }
        if (!r.ok && r.status === 403) {
          auxEp++;
          const del = cacheMatchesStore(cache, sid)
            ? (cache as (typeof cache & { readonly deletePage?: (k: string) => Promise<void> }) | null)?.deletePage
            : undefined;
          if (typeof del === 'function') void del.call(cache, `snap:${m.BRIEF_SNAP_NAME}`).catch(() => undefined);
          if (client) invalidateSwarmGet(client, m.BRIEF_API_PATH);
          local.value = null;
          failed.value = true;
          return;
        }
        if (r.ok && r.data) { local.value = r.data; failed.value = false; }
        else if (!local.peek()) failed.value = true;
      }).catch(() => { if (!ctx.signal.aborted && myEp === auxEp && !local.peek()) failed.value = true; });
    };
    watchSwarmCacheScope({
      sync, getStoreId: getSid, getCache, signal: ctx.signal,
      onWipe: (why) => {
        auxEp++; local.value = null;
        failed.value = why === 'auth' || why === 'purge';
        if (why === 'scope' || why === 'reset') load();
      },
      onLive: load,
    });
    effect(() => {
      const snap = buildBriefAuxSnapshot(local.value, { offline: sync?.value.phase === 'offline', error: failed.value });
      untrack(() => ctx.update(snap));
    }, { signal: ctx.signal });
    load();
  }, () => {
    if (!ctx.signal.aborted) ctx.update(buildBriefAuxSnapshot(null, { offline: sync?.peek().phase === 'offline', error: true }));
  });
}


import {
  type StoreRawNode,
  type SwarmResolvedDirectStore,
  SWARM_BRIEF_ACTIONS_PATH,
  SWARM_NODES_PREFIX,
  SWARM_REPLY_PATH,
  TERMINAL_BINDING_PHASE_TAGS,
  TERMINAL_TASK_TAGS,
  dsIsRec,
  dsNumOf,
  dsStrArr,
  dsStrOf,
  jsonResp,
  resolveSwarmDirectStore,
  v1Post,
  v1QueryNodes,
  v1ReadNode,
} from './swarm_direct.js';
export {
  type StoreRawEdge,
  type StoreRawNode,
  type SwarmCompositeEtagMeta,
  type SwarmDirectStoreConfig,
  type SwarmResolvedDirectStore,
  type V1QueryNodesOptions,
  DS_ENC,
  SWARM_BRIEF_ACTIONS_PATH,
  SWARM_NODES_PREFIX,
  SWARM_REPLY_PATH,
  TERMINAL_BINDING_PHASE_TAGS,
  TERMINAL_TASK_TAGS,
  V1_MAX_BODY_BYTES,
  deriveSwarmCompositeMeta,
  dispatchSwarmDirectCommand,
  dsIsRec,
  dsNumOf,
  dsStrArr,
  dsStrOf,
  jsonResp,
  opMetaFor,
  probeSwarmDirectOp,
  resolveSwarmDirectStore,
  respondWithCompositeEtag,
  sha256HexCanonicalJson,
  v1CacheOnlyFetch,
  v1Post,
  v1QueryIncomingTree,
  v1QueryNodes,
  v1ReadEdges,
  v1ReadNode,
  v1TableQuery,
} from './swarm_direct.js';
const TERMINAL_TASK_STATUS = new Set(['done', 'archived', 'cancelled']);
const TERMINAL_BINDING_PHASES = new Set(['landed', 'cancelled', 'canceled']);
const NON_PENDING_TRIAGE_TAGS = new Set(['triage:resolved', 'triage:accepted', 'triage:rejected', 'triage:deferred']);
const TERMINAL_INBOX_TAGS = new Set([
  'status:responded', 'status:resolved', 'status:cancelled', 'status:archived',
  'status:expired', 'status:approved', 'status:denied', 'status:rejected',
]);
const APPROVAL_INBOX_KINDS = new Set(['tool_access_request', 'approval_request', 'agent_permission', 'elevation_request', 'confirm_request']);
const OPEN_DECISION_STATUS = new Set(['', 'open', 'clarifying']);
import {
  BRIEF_EMPTY_TITLE,
  type BriefActiveItem,
  allowBriefBinding,
  allowBriefInbox,
  allowBriefTask,
  appendBriefContributors,
  isChatPermissionInbox,
  isNoticeDismissed,
  isStandingLeadActor,
  isUserChatTask,
  projectBriefActiveTask,
  readBriefPlugins,
  resolveBriefSources,
  sortBriefActive,
} from './brief_sources.js';
export {
  type BriefSourceContributor,
  DEFAULT_BRIEF_SOURCES,
  buildModelCatalog,
  canonicalIdFromBriefItemId,
  isNoticeDismissed,
  isUserChatTask,
  registerBriefSource,
  resolveBriefSources,
} from './brief_sources.js';

function inboxSnoozeUntil(n: StoreRawNode): number {
  const b = n.body;
  const pkt = dsIsRec(b['decision_packet']) ? b['decision_packet'] : null;
  return Math.max(dsNumOf(b['snoozed_until_ms'], 0), dsNumOf(pkt?.['snoozed_until_ms'], 0));
}

function isOpenInboxNode(n: StoreRawNode): boolean {
  const b = n.body;
  if (dsStrOf(b['status'], 'pending') !== 'pending' || b['resolved'] === true) return false;
  if (n.tags.some((t) => TERMINAL_INBOX_TAGS.has(t))) return false;
  return OPEN_DECISION_STATUS.has(dsStrOf(b['decision_status']).trim().toLowerCase());
}

export function openInboxClearResp(n: StoreRawNode): Response | null {
  return isOpenInboxNode(n)
    ? jsonResp(409, { ok: false, code: 'E_LINKED_DECISION_OPEN', decision_id: n.id, error: 'Resolve or cancel linked decision first' })
    : null;
}

/** Projects Direct-Store waiting items across tasks, messages, and open permission inbox nodes. */
export function buildWaitingItems(
  tasks: readonly StoreRawNode[],
  msgs: readonly StoreRawNode[],
  inbox: readonly StoreRawNode[],
  mapRawNodeToWire: (n: StoreRawNode) => Record<string, unknown>,
  nodeChannelOf: (n: StoreRawNode) => string,
  extractWaitingOnFromNode: (n: StoreRawNode) => Record<string, unknown>[],
): Record<string, unknown>[] {
  const items: Record<string, unknown>[] = [];
  const clean = (v: unknown): string => dsStrOf(v).trim().replace(/^node:/, '');
  const taskById = new Map<string, StoreRawNode>();
  for (const n of tasks) taskById.set(n.id, n);
  for (const n of [...tasks, ...msgs]) {
    const waits = extractWaitingOnFromNode(n);
    if (!waits.length) continue;
    const isTask = n.tags.includes('task');
    const tid = dsStrOf(n.body['thread_id']).trim();
    const links = isTask
      ? [...new Set([tid, dsStrOf(n.body['origin_message_id']).trim(), dsStrOf(n.body['message_id']).trim()].filter(Boolean))]
      : [];
    items.push({
      ...mapRawNodeToWire(n),
      node_id: n.id,
      kind: isTask ? 'task' : 'message',
      channel: nodeChannelOf(n),
      ...(tid ? { thread_id: tid } : {}),
      ...(links.length ? { linked_message_ids: links } : {}),
      waiting_on: waits,
    });
  }
  for (const n of inbox) {
    if (!isOpenInboxNode(n)) continue;
    const b = n.body;
    const ik = dsStrOf(b['inbox_kind'], n.tags.find((t) => t.startsWith('inbox_kind:'))?.slice(11) ?? '').trim().toLowerCase();
    const kind: BriefDecideKind = APPROVAL_INBOX_KINDS.has(ik) ? 'approval' : 'decision';
    const taskId = clean(b['task_id']);
    if (!isChatPermissionInbox(n, kind, Boolean(taskId), false)) continue;
    const tk = taskId ? taskById.get(taskId) : undefined;
    const tagTid = clean(n.tags.find((t) => t.startsWith('thread:'))?.slice(7));
    const tid = clean(b['thread_id']) || clean(b['origin_thread_id']) || tagTid;
    const tkLink = tk ? (clean(tk.body['thread_id']) || clean(tk.body['origin_message_id']) || clean(tk.body['message_id'])) : '';
    const link = tid || clean(b['origin_message_id']) || clean(b['message_id']) || tkLink;
    const rawWaits = extractWaitingOnFromNode(n);
    const waits = rawWaits.some((w) => w['kind'] === 'human' || w['wait_target'] === 'role:human')
      ? rawWaits
      : [{ kind: 'role', id: 'human', wait_target: 'role:human' }];
    const hasCh = Boolean(dsStrOf(b['channel']).trim() || n.tags.some((t) => t.startsWith('channel:') && t.length > 8));
    items.push({
      ...mapRawNodeToWire(n),
      node_id: n.id,
      kind: 'other',
      channel: hasCh ? nodeChannelOf(n) : (tk ? nodeChannelOf(tk) : 'main'),
      ...(tid ? { thread_id: tid } : {}),
      ...(link ? { linked_message_ids: [link] } : {}),
      waiting_on: waits,
    });
  }
  return items;
}

function isPendingTriageBinding(bn: StoreRawNode): boolean {
  const b = bn.body;
  if (dsStrOf(b['status'], 'pending').trim().toLowerCase() !== 'pending') return false;
  if (TERMINAL_BINDING_PHASE_TAGS.some((t) => bn.tags.includes(t))) return false;
  if (bn.tags.some((t) => NON_PENDING_TRIAGE_TAGS.has(t))) return false;
  if (TERMINAL_BINDING_PHASES.has(dsStrOf(b['execution_phase']).trim().toLowerCase())) return false;
  const rawTs = b['triage_state'];
  const ts = dsIsRec(rawTs) ? dsStrOf(rawTs['state'], 'pending') : dsStrOf(rawTs, 'pending');
  const normTs = ts.trim().toLowerCase();
  return normTs === '' || normTs === 'pending';
}

export function collectActiveSnoozes(
  overlayNode: StoreRawNode | null,
  now: number,
  inboxNodes: readonly StoreRawNode[] = [],
  taskNodes: readonly StoreRawNode[] = [],
  bindingNodes: readonly StoreRawNode[] = [],
): { readonly ids: string[]; readonly nextExpiryMs: number | null } {
  const snoozed = dsIsRec(overlayNode?.body['snoozed']) ? overlayNode.body['snoozed'] : {};
  const set = new Set<string>();
  let nextExpiryMs: number | null = null;
  const add = (id: string, until: number): void => {
    if (until <= now) return;
    set.add(id);
    if (nextExpiryMs === null || until < nextExpiryMs) nextExpiryMs = until;
  };
  for (const [id, raw] of Object.entries(snoozed)) {
    if (dsIsRec(raw)) add(id, dsNumOf(raw['until_ms'], 0));
  }
  for (const n of inboxNodes) {
    if (isOpenInboxNode(n)) add(n.id, inboxSnoozeUntil(n));
  }
  for (const n of taskNodes) {
    const st = dsStrOf(n.body['status'], n.tags.find((t) => t.startsWith('status:'))?.slice(7) ?? 'todo').trim().toLowerCase();
    if (!TERMINAL_TASK_STATUS.has(st) && !TERMINAL_TASK_TAGS.some((t) => n.tags.includes(t))) {
      add(n.id, dsNumOf(n.body['snoozed_until_ms'], 0));
    }
  }
  for (const n of bindingNodes) {
    if (isPendingTriageBinding(n)) add(n.id, Math.max(dsNumOf(n.body['snoozed_until_ms'], 0), dsNumOf(n.body['deferred_until_ms'], 0)));
  }
  return { ids: [...set].sort(), nextExpiryMs };
}

const briefChOf = (n: StoreRawNode): string => {
  const b = dsStrOf(n.body['channel']).trim();
  if (b) return b;
  const t = n.tags.find((x) => x.startsWith('channel:') && x.length > 8);
  return t ? t.slice(8) : '';
};
const safeRoute = (raw: string, fb: string): string => (raw.startsWith('/?') && !/[\r\n\\]/.test(raw) ? raw : fb);
const mkSnoozeAct = (itemId: string): BriefAction => ({
  id: 'snooze', label: 'Snooze', door: 'two_way', method: 'POST',
  path: SWARM_BRIEF_ACTIONS_PATH, body: { action: 'snooze', item_id: itemId }, requires_input: true,
});
const mkOpenAct = (route: string, label = 'Open'): BriefAction => ({
  id: 'open', label, door: 'read', method: 'GET', path: route,
});

function parseDeferredUntilMs(body: Record<string, unknown>): number | null {
  const raw = body['deferred_until_ms'];
  return typeof raw === 'number' && Number.isFinite(raw) && raw > 0 ? raw : null;
}

function hasExternalHold(body: Record<string, unknown>): boolean {
  const raw = body['external_hold'];
  if (!dsIsRec(raw)) return false;
  const target = dsStrOf(raw['target']).trim();
  const reason = dsStrOf(raw['reason']).trim();
  if (!target || !reason) return false;
  const setAt = raw['set_at_ms'];
  if (setAt !== undefined && setAt !== null && (typeof setAt !== 'number' || !Number.isFinite(setAt) || setAt <= 0)) return false;
  return true;
}

function isStoppedTask(n: StoreRawNode, status: string, blockedKind: string): boolean {
  const b = n.body;
  const tagsLc = n.tags.map((t) => t.toLowerCase());
  if (status === 'stopped' || blockedKind === 'stopped' || b['stopped'] === true) return true;
  if (tagsLc.includes('stopped') || tagsLc.includes('user-stopped')) return true;
  const pStage = dsStrOf(b['parked_stage']).trim().toLowerCase();
  if (pStage === 'stopped') return true;
  const pReason = dsStrOf(b['parked_reason']).trim().toLowerCase();
  if (pReason === 'stopped' || pReason.startsWith('stopped by ') || pReason.startsWith('operator stopped')) return true;
  return false;
}

function isParkedTask(n: StoreRawNode, blockedKind: string): boolean {
  return blockedKind === 'parked'
    || n.body['parked'] === true
    || n.tags.some((t) => t.toLowerCase() === 'parked');
}

function isTaskDeferred(body: Record<string, unknown>, now: number): number | null {
  const until = parseDeferredUntilMs(body);
  if (until === null || until <= now) return null;
  const defAtRaw = body['deferred_at_ms'];
  const defAt = typeof defAtRaw === 'number' && Number.isFinite(defAtRaw) && defAtRaw > 0 ? defAtRaw : null;
  if (defAt !== null) {
    for (const k of ['last_peeled_ms', 'last_failure_ms', 'circuit_opened_at_ms']) {
      const v = body[k];
      if (typeof v === 'number' && Number.isFinite(v) && v > defAt) return null;
    }
  }
  return until;
}

function isTaskContainerNode(n: StoreRawNode): boolean {
  return n.tags.some((t) => t.toLowerCase() === 'task:container') || (n.body['rollup'] !== undefined && n.body['rollup'] !== null);
}

function buildViewerHandles(principal: string): ReadonlySet<string> {
  const out = new Set<string>(['owner', 'human']);
  const lc = principal.trim().replace(/^@+/, '').toLowerCase();
  if (!lc) return out;
  if (lc.startsWith('human:')) {
    const bare = lc.slice('human:'.length).trim();
    if (bare && !bare.includes(':')) out.add(bare);
  } else if (!lc.includes(':')) {
    out.add(lc);
  }
  return out;
}

function matchesViewerPrincipal(raw: string, handles: ReadonlySet<string>): boolean {
  const lc = raw.trim().replace(/^@+/, '').toLowerCase();
  if (!lc) return false;
  if (lc === 'role:human') return true;
  const bare = lc.startsWith('human:') ? lc.slice('human:'.length).trim() : (lc.includes(':') ? '' : lc);
  return bare.length > 0 && !bare.includes(':') && handles.has(bare);
}

function hasOpenEmbeddedDecision(body: Record<string, unknown>): boolean {
  const dec = body['decision'];
  if (!dsIsRec(dec)) return false;
  const st = dsStrOf(dec['status'], dsStrOf(dec['decision_status'])).trim().toLowerCase();
  return st === '' || st === 'open' || st === 'clarifying';
}

export function buildBriefPayload(
  tasks: readonly StoreRawNode[],
  bindings: readonly StoreRawNode[],
  inbox: readonly StoreRawNode[],
  overlayNode: StoreRawNode | null,
  now: number,
  snoozedIds: readonly string[],
  nextExpiryMs: number | null,
  extractWaits: (n: StoreRawNode) => readonly Record<string, unknown>[],
  ctx: { readonly storeId: string; readonly principal: string; readonly headSeq: number; readonly truncated?: boolean; readonly sources?: readonly string[] },
): BriefSnapshot {
  const plugins = readBriefPlugins();
  const sources = resolveBriefSources(ctx.sources, null, { plugins });
  const chatTaskIds = new Set<string>();
  for (const tn of tasks) if (isUserChatTask(tn)) chatTaskIds.add(tn.id);
  const dismissed = dsIsRec(overlayNode?.body['dismissed']) ? overlayNode.body['dismissed'] : {};
  const snoozedSet = new Set(snoozedIds);
  let dismissedCount = 0;
  let extraSnoozedCount = 0;
  let minExpiryMs: number | null = typeof nextExpiryMs === 'number' && Number.isFinite(nextExpiryMs) && nextExpiryMs > now
    ? nextExpiryMs
    : null;
  const foldExpiry = (until: number): void => {
    if (Number.isFinite(until) && until > now && (minExpiryMs === null || until < minExpiryMs)) minExpiryMs = until;
  };
  const isDismissed = (itemId: string, rawId: string, rev: string): boolean => {
    for (const k of [itemId, rawId]) {
      const dis = dsIsRec(dismissed[k]) ? dismissed[k] : null;
      if (dis && dsStrOf(dis['revision']) === rev) { dismissedCount += 1; return true; }
    }
    return false;
  };
  const isSnoozedInSet = (itemId: string, rawId: string): boolean => snoozedSet.has(itemId) || snoozedSet.has(rawId);
  const isHidden = (itemId: string, rawId: string, rev: string): boolean =>
    isDismissed(itemId, rawId, rev) || isSnoozedInSet(itemId, rawId);
  const viewerHandles = buildViewerHandles(ctx.principal);
  const coveredDecisionTargets = new Set<string>();
  const decide: BriefDecideItem[] = [];
  const active: BriefActiveItem[] = [];
  for (const n of inbox) {
    if (!isOpenInboxNode(n)) continue;
    const b = n.body, meta = dsIsRec(b['metadata']) ? b['metadata'] : null;
    const ik = dsStrOf(b['inbox_kind'], n.tags.find((t) => t.startsWith('inbox_kind:'))?.slice(11) ?? '').trim().toLowerCase();
    const kind: BriefDecideKind = APPROVAL_INBOX_KINDS.has(ik) ? 'approval' : 'decision';
    const itemId = `${kind}:inbox:${n.id}`, rev = String(n.version);
    const tid = dsStrOf(b['thread_id']).trim();
    const targetRef = dsStrOf(b['target_ref']).trim().replace(/^node:/, '');
    const inboxForIds = n.outEdges
      .filter((e) => e.kind === 'inbox_for')
      .map((e) => e.dst.trim().replace(/^node:/, ''))
      .filter(Boolean);
    const taskId = dsStrOf(b['task_id']).trim().replace(/^node:/, '')
      || (targetRef.startsWith('task-') ? targetRef : '')
      || inboxForIds.find((id) => id.startsWith('task-'))
      || '';
    const bindingId = dsStrOf(meta?.['binding_id'], dsStrOf(b['binding_id'])).trim().replace(/^node:/, '')
      || (targetRef.startsWith('flywheel_binding:') ? targetRef : '')
      || inboxForIds.find((id) => id.startsWith('flywheel_binding:'))
      || '';
    const src = dsStrOf(meta?.['source'], dsStrOf(b['source'], 'inbox')).trim() || 'inbox';
    if (!allowBriefInbox(sources, chatTaskIds, n, kind, src, taskId, bindingId, targetRef)) continue;
    // Record coverage before snooze/dismiss filtering so hiding a canonical open decision
    // does not immediately resurrect its duplicate task or triage-binding card.
    if (kind === 'decision') {
      for (const ref of [taskId, bindingId, targetRef, ...inboxForIds]) {
        if (ref) coveredDecisionTargets.add(ref);
      }
    }
    if (isHidden(itemId, n.id, rev)) continue;
    const snz = inboxSnoozeUntil(n);
    const canonDec = projectCanonicalDecisionNode(n, snz);
    const legacyDec = !canonDec && kind === 'decision' && ik === 'decision_request' ? projectLegacyDecisionNode(n, snz) : undefined;
    const dec = canonDec ?? legacyDec;
    const ch = briefChOf(n);
    const route = safeRoute(
      dsStrOf(b['route']).trim(),
      tid ? `/?view=chat&thread=${encodeURIComponent(tid)}`
        : taskId ? `/?view=tasks&task=${encodeURIComponent(taskId)}`
          : src === 'flywheel' ? '/?view=flywheel' : `/?view=brief&item=${encodeURIComponent(itemId)}`,
    );
    const since = Math.max(0, dsNumOf(meta?.['since_ms'], dsNumOf(b['created_at'], dsNumOf(b['updated_at_ms'], n.updated_at))));
    const blocks = Math.max(0, Math.trunc(dsNumOf(b['blocks_count'], dsNumOf(meta?.['waiting_count'], 0))));
    const reqBy = dsStrOf(b['requested_by'], dsStrOf(b['requester'], dsStrOf(b['principal'], n.owner))).trim();
    const links: BriefLinks = {
      inbox_id: n.id,
      node_id: n.id,
      ...(tid ? { thread_id: tid } : {}),
      ...(taskId ? { task_id: taskId } : {}),
      ...(bindingId ? { binding_id: bindingId } : {}),
      ...(ch ? { channel: ch } : {}),
    };
    const inbDetail: Record<string, unknown> = {
      id: n.id, version: n.version,
      ...(reqBy ? { requester: reqBy } : {}),
      ...(legacyDec ? { legacy_decision: true } : {}),
    };
    for (const k of ['tool', 'action', 'target', 'command', 'reason', 'prompt', 'question', 'inbox_kind']) {
      if (b[k] !== undefined && b[k] !== null && b[k] !== '') inbDetail[k] = b[k];
    }
    const opts = dec ? dec.options.map((o) => o.label) : dsStrArr(b['options']);
    const defOpt = dec?.recommended_option_id ? dec.options.find((o) => o.id === dec.recommended_option_id)?.label : undefined;
    const replyTarget: BriefReplyTarget | undefined = tid
      ? { method: 'POST', path: SWARM_REPLY_PATH, field: 'body', thread_id: tid, node_id: n.id, ...(ch ? { channel: ch } : {}), source_view: 'brief' }
      : undefined;
    decide.push({
      id: itemId,
      revision: rev,
      kind,
      source: src,
      priority: dsNumOf(b['priority'], kind === 'approval' ? 0 : 1),
      blocks_count: blocks,
      since_ms: since,
      age_ms: since > 0 ? Math.max(0, now - since) : 0,
      title: dec?.headline || dsStrOf(b['title'], dsStrOf(b['prompt'], n.id)),
      summary: dec?.context || dsStrOf(b['reason'], dsStrOf(b['context'], dsStrOf(b['summary']))),
      ...(opts.length ? { options: opts } : {}),
      ...(defOpt ? { default_option: defOpt } : {}),
      route,
      links,
      ...(replyTarget ? { reply_target: replyTarget } : {}),
      actions: [mkOpenAct(route), mkSnoozeAct(itemId)],
      detail: { inbox: inbDetail, ...(meta ? { metadata: meta } : {}) },
      ...(dec ? { decision: dec } : {}),
    });
  }
  for (const tn of tasks) {
    if (!allowBriefTask(sources, chatTaskIds, tn)) continue;
    const b = tn.body;
    const status = dsStrOf(b['status'], tn.tags.find((t) => t.startsWith('status:'))?.slice(7) ?? 'todo').trim().toLowerCase();
    if (
      TERMINAL_TASK_STATUS.has(status)
      || TERMINAL_TASK_TAGS.some((t) => tn.tags.includes(t))
      || tn.tags.some((t) => t.toLowerCase() === 'superseded')
    ) continue;
    const waits = extractWaits(tn);
    const viewerWaits: Record<string, unknown>[] = [];
    let hasOtherHumanWait = false;
    let hasAutoWait = false;
    for (const w of waits) {
      const target = dsStrOf(w['wait_target']).trim();
      const wk = dsStrOf(w['kind']).trim().toLowerCase();
      if (target === 'role:human' || (wk === 'human' && matchesViewerPrincipal(target || dsStrOf(w['id']), viewerHandles))) {
        viewerWaits.push(w);
      } else if (wk === 'human') {
        hasOtherHumanWait = true;
      } else if (wk === 'agent' || wk === 'role') {
        hasAutoWait = true;
      }
    }
    const hasViewerWait = viewerWaits.length > 0;
    const otherHumanOnly = hasOtherHumanWait && !hasViewerWait;
    const isContainer = isTaskContainerNode(tn);
    const blockedKind = dsStrOf(b['blocked_kind']).trim().toLowerCase();
    if (isStoppedTask(tn, status, blockedKind)) continue;
    const openEmbeddedDec = hasOpenEmbeddedDecision(b);
    const viewerReviewer = dsStrArr(b['reviewers']).some((r) => matchesViewerPrincipal(r, viewerHandles))
      || tn.outEdges.some((e) => e.kind === 'review_by' && matchesViewerPrincipal(e.dst.replace(/^node:/, ''), viewerHandles));
    const isReview = !isContainer && status === 'in_review' && !openEmbeddedDec && !otherHumanOnly && (hasViewerWait || viewerReviewer);
    const isNeedsDecision = !otherHumanOnly && (openEmbeddedDec || (!isContainer && status === 'needs_decision'));
    const isDecision = hasViewerWait || (isNeedsDecision && !hasAutoWait);
    const parked = isParkedTask(tn, blockedKind);
    const extHold = hasExternalHold(b);
    const isOwnerBlocked = !isContainer && status === 'blocked' && blockedKind === 'owner' && !hasAutoWait && !otherHumanOnly;
    const isExternalBlocked = !isContainer && status === 'blocked' && blockedKind === 'external' && !extHold && !hasAutoWait && !otherHumanOnly;
    const isPlainBlocked = !isContainer && status === 'blocked' && !blockedKind && !extHold && !parked && !hasAutoWait && !otherHumanOnly;

    let kind: BriefDecideKind | null = null;
    if (isReview) {
      kind = 'review';
    } else if (isDecision) {
      kind = 'decision';
    } else if (!parked && !extHold && (isOwnerBlocked || isExternalBlocked || isPlainBlocked)) {
      kind = 'blocked';
    }
    if (!kind) {
      if (!isContainer && !parked && !extHold && !coveredDecisionTargets.has(tn.id)
        && !isNoticeDismissed(b, tn.version) && isTaskDeferred(b, now) === null
        && dsNumOf(b['snoozed_until_ms'], 0) <= now && !snoozedSet.has(tn.id)) {
        active.push(projectBriefActiveTask(tn, status, briefChOf(tn)));
      }
      continue;
    }
    if (coveredDecisionTargets.has(tn.id) && (kind === 'decision' || isOwnerBlocked)) continue;

    const itemId = `${kind}:task:${tn.id}`, rev = String(tn.version);
    if (isNoticeDismissed(b, tn.version)) { dismissedCount += 1; continue; }
    if (isDismissed(itemId, tn.id, rev)) continue;

    const deferredUntil = isTaskDeferred(b, now);
    const taskSnz = dsNumOf(b['snoozed_until_ms'], 0);
    const alreadySnoozed = isSnoozedInSet(itemId, tn.id);
    if (deferredUntil !== null || taskSnz > now) {
      if (deferredUntil !== null) foldExpiry(deferredUntil);
      if (taskSnz > now) foldExpiry(taskSnz);
      if (!alreadySnoozed) extraSnoozedCount += 1;
      continue;
    }
    if (alreadySnoozed) continue;

    const tid = dsStrOf(b['thread_id']).trim(), ch = briefChOf(tn);
    const route = `/?view=tasks&task=${encodeURIComponent(tn.id)}`;
    const since = Math.max(0, dsNumOf(b['updated_at_ms'], dsNumOf(b['updated_at'], tn.updated_at)));
    const blocks = Math.max(0, Math.trunc(dsNumOf(b['blocks_count'], dsNumOf(b['unblocks_count'], 0))));
    const remove = viewerWaits.map((w) => dsStrOf(w['wait_target']).trim()).filter(Boolean);
    const nodeBase = `${SWARM_NODES_PREFIX}${encodeURIComponent(tn.id)}`;
    const actions: BriefAction[] = [
      ...(kind === 'decision' ? [{ id: 'reply', label: 'Reply', door: 'two_way' as const, method: 'POST', path: SWARM_REPLY_PATH, requires_input: true, primary: true }] : [mkOpenAct(route, 'Open task')]),
      ...(remove.length ? [{ id: 'clear_wait', label: 'Clear wait', door: 'two_way' as const, method: 'POST', path: `${nodeBase}/waiting`, body: { remove } }] : []),
      mkSnoozeAct(itemId),
    ];
    const replyTarget: BriefReplyTarget = tid
      ? { method: 'POST', path: SWARM_REPLY_PATH, field: 'body', thread_id: tid, node_id: tn.id, ...(ch ? { channel: ch } : {}), source_view: 'brief' }
      : { method: 'POST', path: `${nodeBase}/reply`, field: 'body', node_id: tn.id, ...(ch ? { channel: ch } : {}), source_view: 'brief' };
    const blockedReason = dsStrOf(b['blocked_reason']).trim();
    decide.push({
      id: itemId,
      revision: rev,
      kind,
      source: 'tasks',
      priority: dsNumOf(b['priority'], 2),
      blocks_count: blocks,
      since_ms: since,
      age_ms: since > 0 ? Math.max(0, now - since) : 0,
      title: dsStrOf(b['title'], tn.id),
      summary: blockedReason || dsStrOf(b['summary'], dsStrOf(b['description'])),
      route,
      links: { task_id: tn.id, node_id: tn.id, ...(tid ? { thread_id: tid } : {}), ...(ch ? { channel: ch } : {}) },
      reply_target: replyTarget,
      actions,
      detail: { status, ...(blockedReason ? { blocked_reason: blockedReason } : {}), ...(since ? { updated_at_ms: since } : {}) },
    });
  }
  for (const bn of bindings) {
    if (!isPendingTriageBinding(bn) || coveredDecisionTargets.has(bn.id)) continue;
    const b = bn.body;
    const src = dsStrOf(b['source'], dsStrOf(b['source_plugin'], 'triage')).trim() || 'triage';
    if (!allowBriefBinding(sources, src, bn.id.startsWith('flywheel_binding:') || bn.tags.includes('flywheel_binding'))) continue;
    const itemId = `triage:binding:${bn.id}`, rev = dsStrOf(b['revision'], String(bn.version));
    if (isHidden(itemId, bn.id, rev)) continue;
    const bSnz = Math.max(dsNumOf(b['snoozed_until_ms'], 0), dsNumOf(b['deferred_until_ms'], 0));
    if (bSnz > now) { foldExpiry(bSnz); extraSnoozedCount += 1; continue; }
    const tid = dsStrOf(b['thread_id']).trim(), ch = briefChOf(bn);
    const route = safeRoute(dsStrOf(b['route']).trim(), src === 'flywheel' ? '/?view=flywheel' : (tid ? `/?view=chat&thread=${encodeURIComponent(tid)}` : '/?view=flywheel'));
    const since = Math.max(0, dsNumOf(b['updated_at_ms'], dsNumOf(b['created_at'], bn.updated_at)));
    decide.push({
      id: itemId,
      revision: rev,
      kind: 'triage',
      source: src,
      priority: dsNumOf(b['priority'], 2),
      blocks_count: Math.max(0, Math.trunc(dsNumOf(b['blocks_count'], 0))),
      since_ms: since,
      age_ms: since > 0 ? Math.max(0, now - since) : 0,
      title: dsStrOf(b['title'], bn.id),
      summary: dsStrOf(b['summary'], dsStrOf(b['headline'])),
      route,
      links: { binding_id: bn.id, node_id: bn.id, ...(tid ? { thread_id: tid } : {}), ...(ch ? { channel: ch } : {}) },
      actions: [mkOpenAct(route), mkSnoozeAct(itemId)],
      detail: { ...(dsIsRec(b['context']) ? { context: b['context'] } : {}), ...(dsStrOf(b['external_url']) ? { external_url: b['external_url'] } : {}) },
    });
  }
  appendBriefContributors(decide, sources, isSnoozedInSet, { tasks, bindings, inbox, now, principal: ctx.principal, storeId: ctx.storeId });
  return {
    ok: true,
    schema_version: 1,
    store_id: ctx.storeId,
    viewer_principal: ctx.principal,
    now_ms: now,
    head_seq: ctx.headSeq,
    ...(overlayNode ? { state_version: overlayNode.version } : {}),
    plugins,
    decide_count: decide.length,
    decide_truncated: Boolean(ctx.truncated),
    snoozed_count: snoozedSet.size + extraSnoozedCount,
    dismissed_count: dismissedCount,
    next_expiry_ms: minExpiryMs,
    decide,
    ...(active.length ? { active: sortBriefActive(active) } : {}),
    sources: [...sources].sort(),
  };
}

const HOST_CMD_ASSIGNEE = 'agent:lead';
const AGENT_ID_RE = /^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/;
const AGENT_MANAGED_TAGS: ReadonlySet<string> = new Set([
  'actor', 'agent', 'human', 'offline', 'retired', 'standing', 'user_created', 'ephemeral',
  'tool', 'disabled', 'pinned',
]);
const AGENT_MANAGED_PREFIXES = ['role:', 'model:', 'host:', 'ephemeral_for:', 'spawned_by:', 'status:'] as const;

function isManagedAgentTag(t: string): boolean {
  const low = t.trim().toLowerCase();
  return AGENT_MANAGED_TAGS.has(low) || AGENT_MANAGED_PREFIXES.some((p) => low.startsWith(p));
}

const auxJson = (status: number, body: unknown): Response =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

const mergePatchObj = (base: Record<string, unknown>, patch: Record<string, unknown>): Record<string, unknown> => {
  const out: Record<string, unknown> = { ...base };
  for (const [k, v] of Object.entries(patch)) {
    if (v === null) delete out[k];
    else out[k] = v;
  }
  return out;
};

/** Dispatches `setup.models` to `agent:lead` and awaits its persisted command outcome. */
export async function dispatchSetupModels(
  io: SwarmVerbIo,
  plugin: string,
  body: Record<string, unknown>,
  timeoutMs = 15_000,
): Promise<Response> {
  const name = plugin.trim();
  if (!name) return auxJson(400, { ok: false, error: 'Provider plugin name is required.' });
  let lastCommit: { readonly resp: Response; readonly data: Record<string, unknown> } | null = null;
  const tx: SyncTransport = {
    connect() {},
    read() { return Promise.reject(new Error('Unsupported read')); },
    async commit(req, cs): Promise<TransportCommitResult> {
      lastCommit = await io.commit({
        preconditions: req.preconditions,
        ops: req.ops,
        client_op_id: req.clientOpId,
      }, cs);
      if (lastCommit.resp.ok) {
        return {
          ok: true,
          headSeq: dsNumOf(lastCommit.data['head_seq'], 0),
          ...(lastCommit.data['deduped'] === true ? { deduplicated: true } : {}),
        };
      }
      return {
        ok: false,
        kind: 'backend',
        message: dsStrOf(lastCommit.data['error'], `HTTP ${lastCommit.resp.status}`),
        sent: true,
      };
    },
  };
  const { dispatchCommand, awaitCommandResult } = await import('@imp/core/commands.js');
  const storeId = io.storeId || 'default';
  const dispatched = await dispatchCommand(tx, {
    storeId,
    op: 'setup.models',
    door: 'two_way',
    params: { ...body, plugin: name } as JsonObject,
    clientOpId: io.clientOpId,
    assignee: HOST_CMD_ASSIGNEE,
  }, io.signal);
  if (lastCommit && !(lastCommit as { resp: Response }).resp.ok) {
    const lc = lastCommit as { resp: Response; data: Record<string, unknown> };
    return auxJson(lc.resp.status, lc.data);
  }
  if (!dispatched.commit.ok) {
    return auxJson(500, { ok: false, error: dispatched.commit.message || 'Could not dispatch setup.models.' });
  }
  try {
    const outcome = await awaitCommandResult({
      async read(_sid, q, rs) {
        const rd = await io.readNode(q.id, rs);
        const n = rd.node;
        const rec: NodeRecord | null = n ? {
          id: n.id,
          tags: n.tags,
          owner: n.owner,
          body: n.body as JsonObject,
          version: n.version,
          updated_at: n.updated_at,
          deleted: false,
        } : null;
        return { kind: 'node', node: rec, asOfSeq: dsNumOf(rd.data['head_seq'], 0) };
      },
    }, storeId, dispatched.commandId, io.signal, { timeoutMs, sinceSeq: dispatched.commit.headSeq });
    if (outcome.status === 'succeeded') {
      const res = dsIsRec(outcome.result) ? outcome.result : { ok: true, plugin: name };
      return auxJson(200, res);
    }
    const errObj = dsIsRec(outcome.error) ? outcome.error : {};
    const details = dsIsRec(errObj['details']) ? errObj['details'] : {};
    const rawSt = dsNumOf(details['status'], dsNumOf(errObj['status'], 0));
    const status = rawSt >= 400 && rawSt < 600 ? rawSt : (outcome.status === 'expired' ? 504 : 400);
    const msg = dsStrOf(errObj['message'], dsStrOf(errObj['error'], `setup.models ${outcome.status}`));
    const code = dsStrOf(errObj['code']);
    return auxJson(status, { ok: false, error: msg, ...(code ? { code } : {}) });
  } catch (err: unknown) {
    const isTimeout = err instanceof Error && (err as { code?: unknown }).code === 'E_COMMAND_TIMEOUT';
    const msg = isTimeout ? '' : (err instanceof Error ? err.message : String(err));
    return auxJson(504, { ok: false, error: msg || 'Timed out waiting for setup.models.' });
  }
}

async function readActorNode(io: SwarmVerbIo, id: string) {
  const first = await io.readNode(`agent:${id}`, io.signal);
  if (!first.resp.ok || first.node) return first;
  return io.readNode(`actor:${id}`, io.signal);
}

/** Maps a raw Store actor node into the `/api/agents*` wire shape, preferring `spec` fields. */
export function mapActorToAgentRecord(n: StoreRawNode): Record<string, unknown> {
  const b = n.body;
  const sp = dsIsRec(b['spec']) ? b['spec'] : null;
  const mt = dsIsRec(b['meta']) ? b['meta'] : null;
  const id = dsStrOf(b['id'], n.id.replace(/^actor:|^agent:/, ''));
  const roleTag = n.tags.find((t) => t.startsWith('role:'))?.slice(5);
  const typeTag = n.tags.find((t) => t.startsWith('type:'))?.slice(5);
  return {
    id,
    actor_id: n.id,
    name: dsStrOf(b['name'], id),
    role: dsStrOf(sp?.['role']) || dsStrOf(b['role'], roleTag ?? 'worker'),
    agent_type: dsStrOf(b['agent_type'], typeTag ?? dsStrOf(b['kind'], 'codex')),
    model: dsStrOf(sp?.['model']) || dsStrOf(b['model']) || dsStrOf(mt?.['model']),
    status: dsStrOf(b['status'], n.tags.includes('status:stopped') ? 'stopped' : 'idle'),
    tags: n.tags,
    owner: n.owner,
    version: n.version,
    updated_at: n.updated_at,
    ...(sp ? { spec: sp } : {}),
    ...(mt ? { meta: mt } : {}),
    ...(Array.isArray(b['endpoints']) ? { endpoints: b['endpoints'] } : {}),
    ...(typeof b['heartbeat_ms'] === 'number' ? { heartbeat_ms: b['heartbeat_ms'] } : {}),
  };
}

/** Direct-Store `GET /api/agents`: merges `actor`, `agent`, and active `lease:actor:*` peers. */
export async function fetchDirectAgentsList(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  sig?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<Response> {
  const [aRes, gRes, lRes, rRes] = await Promise.all([
    v1QueryNodes(client, ds, ['actor'], sig, 200, fx),
    v1QueryNodes(client, ds, ['agent'], sig, 200, fx),
    v1QueryNodes(client, ds, ['lease'], sig, 100, fx),
    v1QueryNodes(client, ds, ['agent_runtime'], sig, 200, fx),
  ]);
  for (const r of [aRes, gRes, rRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
  if (!lRes.resp.ok && lRes.resp.status !== 403 && lRes.resp.status !== 404) {
    return jsonResp(lRes.resp.status, lRes.data);
  }
  const seenIds = new Set<string>();
  const merged: StoreRawNode[] = [];
  for (const n of [...aRes.nodes, ...gRes.nodes]) {
    if (seenIds.has(n.id) || hasNonActorTag(n.tags)) continue;
    seenIds.add(n.id);
    merged.push(n);
  }
  if (lRes.resp.ok && lRes.nodes.length > 0) {
    const { leaseActorDedupeKey, leaseNodeToActorNode } = await import('./role_pool.js');
    const seenAgentKeys = new Set<string>();
    for (const n of merged) {
      const k = leaseActorDedupeKey(n.id, n.tags);
      if (k) seenAgentKeys.add(k);
    }
    const nowMs = Date.now();
    for (const lease of lRes.nodes) {
      const ln = leaseNodeToActorNode(lease, nowMs);
      if (!ln) continue;
      const k = leaseActorDedupeKey(ln.id, ln.tags);
      if (!k || seenAgentKeys.has(k)) continue;
      seenAgentKeys.add(k);
      merged.push({
        id: ln.id,
        owner: ln.owner,
        tags: ln.tags,
        body: ln.body as Record<string, unknown>,
        version: ln.version,
        updated_at: ln.updated_at,
        outEdges: [],
        inEdges: [],
      });
    }
  }
  return jsonResp(200, {
    ok: true,
    agents: merged.map(mapActorToAgentRecord),
    agent_types: rRes.nodes.map((n) => ({
      id: dsStrOf(n.body['runtime_id'], n.id),
      label: dsStrOf(n.body['display_name'], n.id),
      ui_order: dsNumOf(n.body['ui_order'], 0),
    })),
  });
}

/** Persists Direct-Store `POST /api/agents`, `PATCH /api/agents/:id`, and `POST /api/agents/:id/model`. */
export async function commitAgentMutation(
  io: SwarmVerbIo,
  op: 'create' | 'update' | 'model',
  target: string,
  body: Record<string, unknown>,
): Promise<Response> {
  const mapAgent = mapActorToAgentRecord;
  if (op === 'create') {
    const id = dsStrOf(body['id']).trim().replace(/^agent:/, '');
    if (!AGENT_ID_RE.test(id)) {
      return auxJson(400, { ok: false, error: `Invalid agent ID '${id}'.` });
    }
    const role = dsStrOf(body['role'], 'worker').trim() || 'worker';
    const model = dsStrOf(body['model']).trim();
    const host = dsStrOf(body['host']).trim();
    const spec: Record<string, unknown> = { role, keep_alive: Boolean(body['keep_alive']) };
    for (const k of ['model', 'display_name', 'description', 'cwd', 'host'] as const) {
      const v = dsStrOf(body[k]).trim();
      if (v) spec[k] = v;
    }
    const meta: Record<string, unknown> = {
      status: 'offline',
      created_by: io.principal,
      created_at_ms: io.tsMs,
      ...(model ? { model } : {}),
    };
    const customTags = Array.isArray(body['tags'])
      ? [...new Set(body['tags'].map((t) => (typeof t === 'string' ? t.trim() : '')).filter((t) => t && !isManagedAgentTag(t)))]
      : [];
    // Omit the `offline` tag on create so ProtectedWrites never pins a newly created actor offline.
    const tags = ['actor', 'agent', 'standing', 'user_created', `role:${role}`, ...(host ? [`host:${host}`] : []), ...customTags];
    const nodeId = `agent:${id}`;
    const nodeBody: Record<string, unknown> = { spec, meta };
    const cr = await io.commit({
      preconditions: [{ NodeVersion: { id: nodeId, expected: 0 } }],
      ops: [{ PutNode: { id: nodeId, tags, body: nodeBody } }],
      client_op_id: io.clientOpId,
    }, io.signal);
    if (!cr.resp.ok) return auxJson(cr.resp.status, cr.data);
    const created: StoreRawNode = {
      id: nodeId,
      owner: io.principal,
      tags,
      body: nodeBody,
      version: 1,
      updated_at: io.tsMs,
      outEdges: [],
      inEdges: [],
    };
    return auxJson(201, {
      ok: true,
      head_seq: dsNumOf(cr.data['head_seq'], 0),
      agent: mapAgent(created),
      ...(body['spawn'] === true ? { spawned: false, warning: 'Agent registered; start it from the host supervisor when ready.' } : {}),
    });
  }

  const id = target.trim().replace(/^agent:|^actor:/, '');
  if (!id) return auxJson(400, { ok: false, error: 'Agent ID is required.' });
  const rd = await readActorNode(io, id);
  if (!rd.resp.ok) return auxJson(rd.resp.status, rd.data);
  if (!rd.node) return auxJson(404, { ok: false, error: `Agent '${id}' not found.` });
  const n = rd.node;
  const expVer = typeof body['expected_version'] === 'number' && Number.isFinite(body['expected_version'])
    ? body['expected_version']
    : n.version;

  const specPatch: Record<string, unknown> = {};
  let nextModel: string | undefined;
  let nextRole: string | undefined;
  let nextHost: string | undefined;
  if (op === 'model') {
    const m = dsStrOf(body['model']).trim();
    if (!m) return auxJson(400, { ok: false, error: 'Model ID is required.' });
    nextModel = m;
    specPatch['model'] = m;
  } else {
    if ('role' in body) {
      const r = dsStrOf(body['role']).trim();
      if (r) { nextRole = r; specPatch['role'] = r; }
    }
    if ('model' in body) {
      nextModel = dsStrOf(body['model']).trim();
      specPatch['model'] = nextModel || null;
    }
    for (const k of ['display_name', 'description', 'cwd', 'host'] as const) {
      if (k in body) {
        const v = dsStrOf(body[k]).trim();
        specPatch[k] = v || null;
        if (k === 'host') nextHost = v;
      }
    }
    if (typeof body['keep_alive'] === 'boolean') specPatch['keep_alive'] = body['keep_alive'];
  }

  const patch: Record<string, unknown> = {};
  if (Object.keys(specPatch).length) patch['spec'] = specPatch;
  const prevSpec = dsIsRec(n.body['spec']) ? n.body['spec'] : {};
  const prevMeta = dsIsRec(n.body['meta']) ? n.body['meta'] : null;
  const metaPatch: Record<string, unknown> = {};
  if (nextModel !== undefined) {
    if ('model' in n.body) patch['model'] = nextModel || null;
    if (prevMeta && 'model' in prevMeta) metaPatch['model'] = nextModel || null;
  }
  if (op === 'update' && 'display_name' in body) {
    const nextName = dsStrOf(body['display_name']).trim();
    if (nextName && nextName !== dsStrOf(prevSpec['display_name']).trim()) {
      metaPatch['display_name_custom'] = true;
    } else if (!nextName && prevMeta && 'display_name_custom' in prevMeta) {
      metaPatch['display_name_custom'] = null;
    }
  }
  const hasMetaPatch = Object.keys(metaPatch).length > 0;
  if (hasMetaPatch) patch['meta'] = metaPatch;
  if (nextRole !== undefined && 'role' in n.body) patch['role'] = nextRole;

  const remSet = new Set<string>();
  const addSet = new Set<string>();
  if (nextModel !== undefined) {
    for (const t of n.tags) if (t.startsWith('model:')) remSet.add(t);
  }
  if (nextRole !== undefined) {
    const want = `role:${nextRole}`;
    for (const t of n.tags) if (t.startsWith('role:') && t !== want) remSet.add(t);
    if (!n.tags.includes(want)) addSet.add(want);
  }
  if (nextHost !== undefined) {
    const want = nextHost ? `host:${nextHost}` : '';
    for (const t of n.tags) if (t.startsWith('host:') && t !== want) remSet.add(t);
    if (want && !n.tags.includes(want)) addSet.add(want);
  }
  if (op === 'update' && Array.isArray(body['tags'])) {
    const wantCustom = new Set(body['tags'].map((t) => (typeof t === 'string' ? t.trim() : '')).filter((t) => t && !isManagedAgentTag(t)));
    for (const t of n.tags) if (!isManagedAgentTag(t) && !wantCustom.has(t)) remSet.add(t);
    for (const t of wantCustom) if (!n.tags.includes(t)) addSet.add(t);
  }

  const ops: Record<string, unknown>[] = [];
  if (Object.keys(patch).length) ops.push({ PatchNode: { id: n.id, patch } });
  if (remSet.size) ops.push({ RemoveTags: { id: n.id, tags: [...remSet] } });
  if (addSet.size) ops.push({ AddTags: { id: n.id, tags: [...addSet] } });
  if (!ops.length) {
    return auxJson(200, { ok: true, head_seq: dsNumOf(rd.data['head_seq'], 0), agent: mapAgent(n) });
  }

  const cr = await io.commit({
    preconditions: [{ NodeVersion: { id: n.id, expected: expVer } }],
    ops,
    client_op_id: io.clientOpId,
  }, io.signal);
  if (!cr.resp.ok) return auxJson(cr.resp.status, cr.data);

  const nextBody: Record<string, unknown> = { ...n.body };
  if (Object.keys(specPatch).length) nextBody['spec'] = mergePatchObj(prevSpec, specPatch);
  if (hasMetaPatch) nextBody['meta'] = mergePatchObj(prevMeta ?? {}, metaPatch);
  if ('model' in patch) {
    if (patch['model'] === null) delete nextBody['model'];
    else nextBody['model'] = patch['model'];
  }
  if ('role' in patch) nextBody['role'] = patch['role'];
  const nextTags = [...n.tags.filter((t) => !remSet.has(t)), ...addSet];
  let committedVer = 0;
  if (Array.isArray(cr.data['nodes'])) {
    for (const item of cr.data['nodes']) {
      if (dsIsRec(item) && item['id'] === n.id) {
        const v = dsNumOf(item['version'], 0);
        if (v > committedVer) committedVer = v;
      }
    }
  }
  const updated: StoreRawNode = {
    ...n,
    tags: nextTags,
    body: nextBody,
    version: committedVer > 0 ? committedVer : (cr.data['deduped'] === true ? n.version : n.version + ops.length),
    updated_at: io.tsMs,
  };

  let warning = '';
  if (id === 'lead' && nextModel) {
    const sep = nextModel.search(/[/:]/);
    const plugin = sep > 0 ? nextModel.slice(0, sep).trim() : '';
    if (plugin) {
      const ps = await io.readNode(`plugin_setup:${plugin}`, io.signal);
      if (
        ps.resp.ok
        && ps.node
        && ps.node.owner.trim() === HOST_CMD_ASSIGNEE
        && ps.node.body['is_harness_provider'] === true
        && ps.node.body['enabled'] === true
        && ps.node.body['state'] === 'ready'
      ) {
        const cfgResp = await dispatchSetupModels(
          { ...io, clientOpId: `${io.clientOpId}-cfg` },
          plugin,
          { action: 'set_default', model: nextModel },
          8_000,
        );
        if (!cfgResp.ok) {
          let detail = `HTTP ${cfgResp.status}`;
          try {
            const j: unknown = await cfgResp.json();
            if (dsIsRec(j) && dsStrOf(j['error'])) detail = dsStrOf(j['error']);
          } catch { /* ignore */ }
          warning = `Saved on @lead, but could not sync default model config: ${detail}`;
        }
      }
    }
  }

  return auxJson(200, {
    ok: true,
    head_seq: dsNumOf(cr.data['head_seq'], 0),
    agent: mapAgent(updated),
    ...(warning ? { warning } : {}),
  });
}

/** Plans a CAS `DeleteNode` co-commit for Direct-Store `DELETE /api/agents/:id`, refusing supervisor-managed actors. */
export async function planAgentDelete(
  io: SwarmVerbIo,
  target: string,
): Promise<
  | { readonly err: Response }
  | { readonly ops: Array<Record<string, unknown>>; readonly pre: Array<Record<string, unknown>> }
> {
  const id = target.trim().replace(/^agent:|^actor:/, '');
  if (!id) return { err: auxJson(400, { ok: false, error: 'Agent ID is required.' }) };
  const rd = await readActorNode(io, id);
  if (!rd.resp.ok) return { err: auxJson(rd.resp.status, rd.data) };
  if (!rd.node || !rd.node.tags.includes('actor')) return { ops: [], pre: [] };
  const meta = dsIsRec(rd.node.body['meta']) ? rd.node.body['meta'] : null;
  if (meta && dsStrOf(meta['managed_by']).trim().toLowerCase() === 'agents') {
    const deploy = dsStrOf(meta['standing_deploy']).trim() || id;
    return {
      err: auxJson(403, {
        ok: false,
        code: 'E_MANAGED_AGENT',
        error: `Agent '@${id}' is managed by the agents supervisor; remove [deploy.${deploy}] in config.toml instead.`,
      }),
    };
  }
  return {
    ops: [{ DeleteNode: { id: rd.node.id } }],
    pre: [{ NodeVersion: { id: rd.node.id, expected: rd.node.version } }],
  };
}

const TOOL_ACCESS_DECISIONS = new Set(['allow_once', 'allow_session', 'deny']);
const TERMINAL_INBOX_STATUSES = new Set([
  'responded', 'approved', 'denied', 'resolved', 'cancelled', 'canceled', 'expired', 'dropped', 'consumed',
]);

/** Direct-Store CAS handler for standalone `tool_access_request` / `agent_permission` inbox responds. */
export async function commitToolAccessRespond(
  io: SwarmVerbIo,
  node: StoreRawNode,
  body: Readonly<Record<string, unknown>>,
): Promise<Response> {
  const nb = node.body, id = node.id;
  const fail = (st: number, code: string, error: string, extra?: Record<string, unknown>): Response =>
    auxJson(st, { ok: false, code, error, ...extra });
  if (nb['body_truncated'] === true) return fail(409, 'E_BODY_TRUNCATED', `Inbox body '${id}' was truncated`);
  const { hasQuorumOrCommandPolicy } = await import('./thread_prompts.js');
  if (hasQuorumOrCommandPolicy(nb) || isCosDraftLinkedDecision(node)) {
    return fail(400, 'E_VALIDATION', `Approval '${id}' requires a quorum/command policy handler`);
  }
  const decision = dsStrOf(body['decision']).trim().toLowerCase();
  const rawCh = Array.isArray(nb['choices']) ? nb['choices'] : (Array.isArray(nb['options']) ? nb['options'] : []);
  const choices = rawCh
    .map((e) => (typeof e === 'string' ? e.trim() : (dsIsRec(e) ? dsStrOf(e['id']).trim() : '')).toLowerCase())
    .filter(Boolean);
  if (!TOOL_ACCESS_DECISIONS.has(decision) || (choices.length > 0 && !choices.includes(decision))) {
    return fail(400, 'E_VALIDATION', `Unsupported approval decision '${decision}'`);
  }
  const opId = dsStrOf(body['client_op_id']).trim() || io.clientOpId;
  const tagSt = node.tags.find((t) => t.toLowerCase().startsWith('status:'))?.slice(7).trim().toLowerCase() ?? '';
  const curStatus = dsStrOf(nb['status']).trim().toLowerCase() || tagSt || 'pending';
  const termTag = node.tags
    .map((t) => t.toLowerCase())
    .find((l) => l.startsWith('status:') && TERMINAL_INBOX_STATUSES.has(l.slice(7).trim()))
    ?.slice(7).trim() ?? '';
  if (termTag || (curStatus !== 'pending' && curStatus !== 'open')) {
    const effStatus = termTag || curStatus;
    if (opId && dsStrOf(nb['resolution_client_op_id']).trim() === opId && dsStrOf(nb['decision']).trim().toLowerCase() === decision) {
      return auxJson(200, { ok: true, id, status: effStatus, decision, version: node.version, deduped: true });
    }
    return fail(409, 'E_CONFLICT', `Approval '${id}' is already ${effStatus}`, { status: effStatus });
  }
  const expVer = body['expected_version'];
  if (typeof expVer === 'number' && Number.isFinite(expVer) && expVer !== node.version) {
    return fail(409, 'E_CONFLICT', `Version conflict on '${id}'`);
  }
  const { resp, data } = await io.commit({
    preconditions: node.version > 0 ? [{ NodeVersion: { id, expected: node.version } }] : [],
    ops: [
      { PatchNode: { id, patch: { status: 'resolved', decision, ...(opId ? { resolution_client_op_id: opId } : {}) } } },
      { RemoveTags: { id, tags: ['status:pending'] } },
      { AddTags: { id, tags: ['status:resolved'] } },
    ],
    client_op_id: opId,
  }, io.signal);
  if (!resp.ok) return auxJson(resp.status, data);
  return auxJson(200, { ok: true, id, status: 'resolved', decision, version: node.version + 1, head_seq: dsNumOf(data['head_seq'], 0) });
}

/**
 * Dispatches Direct-Store `session.turn_cancel` (`assignee: 'agent:lead'`) and awaits its
 * persisted outcome when a matching `agent_session` ID is known or discoverable; returns `null`
 * when the caller should fall back.
 */
export async function tryDirectSessionTurnCancel(opts: {
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly fetchFn?: typeof fetch | undefined;
  readonly storeId: string;
  readonly clientOpId: string;
  readonly handle: string;
  readonly sessionId: string | null;
  readonly turnId: string | null;
  readonly rootId: string;
  readonly channel?: string | undefined;
  readonly signal: AbortSignal;
  readonly timeoutMs?: number | undefined;
}): Promise<{ readonly ok: true; readonly mode: 'turn_cancel' } | { readonly ok: false; readonly error: string } | null> {
  const { client, fetchFn, storeId, signal } = opts;
  const baseDs = await resolveSwarmDirectStore(client, undefined, fetchFn);
  if (!baseDs) return null;
  const ds = storeId && storeId !== 'default' && baseDs.storeId !== storeId ? { ...baseDs, storeId } : baseDs;
  let sessionId = opts.sessionId;
  if (!sessionId) {
    const bare = (v: string): string => v.trim().replace(/^@+/, '').replace(/^agent:/i, '').toLowerCase();
    const qr = await v1QueryNodes(client, ds, ['agent_session'], signal, 50, fetchFn);
    if (qr.resp.ok) {
      const h = bare(opts.handle);
      const isExact = (n: StoreRawNode): boolean =>
        bare(dsStrOf(n.body['principal'])) === h || bare(dsStrOf(n.body['agent_id'])) === h;
      const cands = qr.nodes.filter((n) => {
        const st = dsStrOf(n.body['status']).trim().toLowerCase();
        if (st !== 'running' && st !== 'waiting_interaction') return false;
        const nt = dsStrOf(n.body['thread_id']).trim();
        if (nt && opts.rootId && nt !== opts.rootId) return false;
        return isExact(n) || (h === 'lead' && isStandingLeadActor(bare(dsStrOf(n.body['agent_id']))));
      });
      cands.sort((a, b) => {
        const at = dsStrOf(a.body['thread_id']).trim() === opts.rootId ? 1 : 0;
        const bt = dsStrOf(b.body['thread_id']).trim() === opts.rootId ? 1 : 0;
        return bt - at || (isExact(b) ? 1 : 0) - (isExact(a) ? 1 : 0) || b.updated_at - a.updated_at;
      });
      const hit = cands[0];
      if (hit) sessionId = dsStrOf(hit.body['session_id']).trim() || hit.id;
    }
  }
  if (!sessionId) return null;
  const transport: SyncTransport = {
    connect() {},
    read() { return Promise.reject(new Error('Unsupported read')); },
    async commit(req, s): Promise<TransportCommitResult> {
      const last = await v1Post(client, ds, 'commit', {
        preconditions: req.preconditions,
        ops: req.ops,
        client_op_id: req.clientOpId,
      }, s, fetchFn);
      if (last.resp.ok) {
        return { ok: true, headSeq: dsNumOf(last.data['head_seq'], 0), ...(last.data['deduped'] === true ? { deduplicated: true } : {}) };
      }
      return { ok: false, kind: 'backend', message: dsStrOf(last.data['error']).trim() || `HTTP ${last.resp.status}`, sent: true };
    },
  };
  const params: Record<string, unknown> = {
    session_id: sessionId,
    reason: 'user_requested',
    ...(opts.turnId ? { turn_id: opts.turnId } : {}),
    ...(opts.rootId ? { thread_id: opts.rootId } : {}),
    ...(opts.channel ? { channel: opts.channel } : {}),
  };
  const { dispatchCommand, awaitCommandResult } = await import('@imp/core/commands.js');
  const sid = ds.storeId || 'default';
  const out = await dispatchCommand(transport, {
    storeId: sid,
    op: 'session.turn_cancel',
    door: 'two_way',
    params: params as JsonObject,
    clientOpId: opts.clientOpId,
    assignee: HOST_CMD_ASSIGNEE,
    preconditions: [],
  }, signal);
  if (!out.commit.ok) return { ok: false, error: out.commit.message || 'Could not cancel turn.' };
  try {
    const outcome = await awaitCommandResult({
      async read(_s, q, rs) {
        const rd = await v1ReadNode(client, ds, q.id, rs, fetchFn);
        const n = rd.node;
        const rec: NodeRecord | null = n ? {
          id: n.id, tags: n.tags, owner: n.owner, body: n.body as JsonObject,
          version: n.version, updated_at: n.updated_at, deleted: false,
        } : null;
        return { kind: 'node', node: rec, asOfSeq: dsNumOf(rd.data['head_seq'], 0) };
      },
    }, sid, out.commandId, signal, { timeoutMs: opts.timeoutMs ?? 10_000, sinceSeq: out.commit.headSeq });
    if (outcome.status === 'succeeded') return { ok: true, mode: 'turn_cancel' };
    const errObj = dsIsRec(outcome.error) ? outcome.error : {};
    return { ok: false, error: dsStrOf(errObj['message'], dsStrOf(errObj['error'], `Could not cancel turn (${outcome.status}).`)) };
  } catch (err: unknown) {
    if (signal.aborted) throw err;
    const isTimeout = err instanceof Error && (err as { code?: unknown }).code === 'E_COMMAND_TIMEOUT';
    const msg = isTimeout ? '' : (err instanceof Error ? err.message : String(err));
    return { ok: false, error: msg || 'Timed out waiting for turn cancellation.' };
  }
}
