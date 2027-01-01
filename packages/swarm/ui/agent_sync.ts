// Live plugin model-catalog refresh, optimistic actor-overlay reconciliation, and agent search for `swarm.agents`.

import {
  type FilterBoxDisclosureTarget,
  type ImpFilterBox,
  createFilterBoxDisclosure,
} from '@imp/components/filter_box.js';
import type { ImpList } from '@imp/components/list.js';
import {
  type PageSearchItem,
  type PageSearchTag,
  type SearchTagExclude,
  matchesSearchTags,
  registerPageSearch,
  sanitizeNodeSearchTag,
  splitSearchTagTokens,
} from '@imp/components/omnibox_helpers.js';
import {computed, effect, type ReadonlySignal, signal, untrack} from '@imp/core/reactive.js';
import type {EdgeRecord, JsonObject, NodeRecord, TableRowRecord} from '@imp/core/state.js';
import type {WidgetContext} from '@imp/core/widgets.js';
import type {SwarmSharedBus} from './bus.js';
import {
  formatSwarmPartitionKey,
  getSharedOfflineCache,
  isSwarmAuthBlocked,
  registerSwarmWipeHook,
  resolveSwarmPartition,
} from './channel_mute.js';

import {
  type AgentMutationPayload,
  type AgentsApiClient,
  type AgentsApiResult,
  EMPTY_MODEL_CATALOG,
  type ModelCatalogSnapshot,
  agentRecordToNode,
} from './agent_crud.js';
import {
  type AnyUiState,
  DIRECT_EDGE_SCAN_LIMIT,
  bindSwarmResumeSync,
  hasFullEdges,
  queryTableSafe,
} from './bus.js';
import type { AgentActiveThread, AgentStatusFilter, ClassifiedAgent, RolePoolsSnapshot } from './graph.js';
import { getBusReadCache } from './mentions.js';
import { TAG_SWARM_WAKE } from './message_status.js';
import { filterAgents } from './mood.js';
import {
  type AgentTaskWork,
  formatAgentType,
  formatAgentWorkLine,
  resolveAgentTaskWork,
} from './role_pool.js';
export {
  type ChatFilterShortcuts,
  EMPTY_CHAT_SHORTCUTS,
  type RootAttentionCounts,
  buildChatFilterShortcuts,
  countRootAttention,
  createFeedFilterController,
  createFeedTopbarSync,
  describeEmptyChatFilter,
  isRootMessageMentionUnread,
  isRootMessageUnread,
  parseChatFilter,
  serializeChatFilter,
} from './feed_read.js';
export {
  type WaitingFilterChipHandle,
  collectWorkingRootIds,
  createWaitingFilterChip,
  filterChatMessages,
} from './search_tags.js';
export { isActiveWorkNode } from './waiting.js';

/** Edge kinds purged locally and server-side when an agent is deleted. */
export const DELETED_AGENT_EDGE_KINDS: ReadonlySet<string> = new Set([
  'assigned_to', 'review_by', 'working_on', 'claims',
]);

/** Normalizes a bare or prefixed agent ID to its `agent:<id>` node key. */
export function actorNodeKey(id: string): string {
  const clean = id.trim().replace(/^@/, '').replace(/^agent:/i, '').trim().toLowerCase();
  return clean ? `agent:${clean}` : '';
}

/** Normalizes an explicit `agent:` (or `node:agent:`) handle; returns `''` for bare/non-agent IDs. */
export function agentHandleKey(ref: string): string {
  const clean = ref.trim().replace(/^node:/i, '').trim();
  if (!/^agent:/i.test(clean)) return '';
  const bare = clean.slice('agent:'.length).trim().toLowerCase();
  return bare ? `agent:${bare}` : '';
}

/** Returns true when `edge` is a managed agent edge touching a locally deleted `agent:` handle. */
export function isDeletedAgentEdge(
  edge: { readonly src: string; readonly kind: string; readonly dst: string },
  deletes: ReadonlyMap<string, number>,
): boolean {
  if (deletes.size === 0 || !DELETED_AGENT_EDGE_KINDS.has(edge.kind)) return false;
  const srcKey = agentHandleKey(edge.src);
  const dstKey = agentHandleKey(edge.dst);
  return (srcKey !== '' && deletes.has(srcKey)) || (dstKey !== '' && deletes.has(dstKey));
}

/** Prunes optimistic agent upserts and deletions once Store actor nodes catch up. */
export function reconcileActorOverlay(
  items: readonly NodeRecord[],
  upserts: ReadonlyMap<string, NodeRecord>,
  deletes: ReadonlyMap<string, number>,
  opts?: { readonly complete?: boolean; readonly seenDeleted?: ReadonlySet<string> },
): {
  readonly upserts: ReadonlyMap<string, NodeRecord>;
  readonly deletes: ReadonlyMap<string, number>;
} {
  if (upserts.size === 0 && deletes.size === 0) return { upserts, deletes };
  const byKey = new Map<string, NodeRecord>();
  for (const node of items) {
    const key = actorNodeKey(node.id);
    if (key) byKey.set(key, node);
  }
  let nextUp: Map<string, NodeRecord> | null = null;
  for (const [key, up] of upserts) {
    const node = byKey.get(key);
    if (node && node.version >= up.version) {
      if (!nextUp) nextUp = new Map(upserts);
      nextUp.delete(key);
    }
  }
  let nextDel: Map<string, number> | null = null;
  for (const [key, delVer] of deletes) {
    const node = byKey.get(key);
    const confirmedAbsent = !node && Boolean(opts?.complete) && (!opts?.seenDeleted || opts.seenDeleted.has(key));
    if ((node && node.version > delVer) || confirmedAbsent) {
      if (!nextDel) nextDel = new Map(deletes);
      nextDel.delete(key);
    }
  }
  return { upserts: nextUp ?? upserts, deletes: nextDel ?? deletes };
}

/** Overlays optimistic agent upserts and deletions onto Store actor nodes. */
export function mergeActorNodes(
  items: readonly NodeRecord[],
  upserts: ReadonlyMap<string, NodeRecord>,
  deletes: ReadonlyMap<string, number>,
): readonly NodeRecord[] {
  if (upserts.size === 0 && deletes.size === 0) return items;
  const out: NodeRecord[] = [];
  const seen = new Set<string>();
  for (const node of items) {
    const key = actorNodeKey(node.id);
    if (!key) { out.push(node); continue; }
    const delVer = deletes.get(key);
    const up = upserts.get(key);
    if (delVer !== undefined && !up && node.version <= delVer) continue;
    seen.add(key);
    out.push(up && node.version < up.version ? up : node);
  }
  for (const [key, up] of upserts) if (!seen.has(key)) out.push(up);
  return out;
}

/** Computes a deterministic content/version digest for live Store table rows. */
export function tableRowsDigest(rows: readonly TableRowRecord[]): string {
  if (rows.length === 0) return '';
  const parts = rows.map((r) => {
    const fields = r.fields ?? {};
    const cols = Object.keys(fields).sort().map((k) => `${k}=${String(fields[k] ?? '')}`).join('\x03');
    return `${String(r.pk)}\x01${r.version ?? ''}\x01${cols}`;
  });
  parts.sort();
  return parts.join('\x02');
}

function createCoalescedRefresher<T>(opts: {
  readonly signal: AbortSignal;
  readonly load: (signal: AbortSignal) => Promise<T>;
  readonly getCurrent: () => T;
  readonly onUpdate: (next: T) => void;
  readonly getEpoch?: () => number;
}): (force?: boolean) => Promise<T> {
  let inflight: Promise<T> | null = null;
  let dirty = false;
  const run = async (): Promise<T> => {
    let latest = opts.getCurrent();
    try {
      while (!opts.signal.aborted) {
        dirty = false;
        const epoch = opts.getEpoch?.() ?? 0;
        const next = await opts.load(opts.signal);
        if (opts.signal.aborted) return opts.getCurrent();
        if (opts.getEpoch && opts.getEpoch() !== epoch) {
          latest = opts.getCurrent();
          if (!dirty) break;
          continue;
        }
        latest = next;
        opts.onUpdate(latest);
        if (!dirty) break;
      }
      return latest;
    } finally {
      inflight = null;
      dirty = false;
    }
  };
  return (force = true) => {
    if (opts.signal.aborted) return Promise.resolve(opts.getCurrent());
    if (inflight) {
      if (force) dirty = true;
      return inflight;
    }
    inflight = run();
    return inflight;
  };
}

/** Creates a coalescing catalog refresh function that re-runs once if triggered mid-flight. */
export function createCatalogRefresher(opts: {
  readonly signal: AbortSignal;
  readonly fetchCatalog: (signal: AbortSignal) => Promise<AgentsApiResult<ModelCatalogSnapshot>>;
  readonly getCurrent: () => ModelCatalogSnapshot;
  readonly onUpdate: (next: ModelCatalogSnapshot) => void;
  readonly getEpoch?: () => number;
}): (force?: boolean) => Promise<ModelCatalogSnapshot> {
  return createCoalescedRefresher({
    signal: opts.signal,
    getCurrent: opts.getCurrent,
    ...(opts.getEpoch ? { getEpoch: opts.getEpoch } : {}),
    onUpdate: opts.onUpdate,
    load: async (s) => {
      const res = await opts.fetchCatalog(s);
      return res.ok ? res.data : { ...opts.getCurrent(), loaded: true, error: res.error };
    },
  });
}

function toTableRow(tableName: string, raw: unknown): TableRowRecord | null {
  if (!raw || typeof raw !== 'object') return null;
  const rec = raw as Record<string, unknown>;
  const pk = rec['pk'];
  if (typeof pk !== 'string' && typeof pk !== 'number') return null;
  const rawFields = rec['fields'];
  const fields = (rawFields && typeof rawFields === 'object' && !Array.isArray(rawFields)
    ? rawFields
    : {}) as TableRowRecord['fields'];
  const version = typeof rec['version'] === 'number' ? rec['version'] : undefined;
  return version !== undefined ? { table: tableName, pk, fields, version } : { table: tableName, pk, fields };
}

const ROLE_POOL_STOPPED_NODE_ID = 'state:human:owner:swarm.pool.stopped';
const AGENTS_FALLBACK_STALLED_MS = 350;
const AGENTS_FALLBACK_LIVE_MS = 1000;

/** Coordinates live model-catalog refreshes and pruned optimistic actor overlays for one mounted widget. */
export interface AgentsSyncController {
  readonly catalog: ReadonlySignal<ModelCatalogSnapshot>;
  readonly refreshCatalog: () => Promise<ModelCatalogSnapshot>;
  readonly rolePools: ReadonlySignal<RolePoolsSnapshot | null>;
  readonly rolePoolsLoaded: ReadonlySignal<boolean>;
  readonly refreshRolePools: () => Promise<RolePoolsSnapshot | null>;
  /** Direct `GET /api/agents` snapshot populated only while live Store queries remain incomplete. */
  readonly fallbackAgents: ReadonlySignal<readonly NodeRecord[] | null>;
  recordRolePools(next: RolePoolsSnapshot): void;
  checkPaneVisibility(root: HTMLElement, wrap: HTMLElement): void;
  recordUpsert(
    payload: AgentMutationPayload,
    mode: 'create' | 'edit' | 'model',
    prev: NodeRecord | null,
    storeItems: readonly NodeRecord[],
  ): void;
  recordDelete(agentId: string, prevVersion: number, storeItems: readonly NodeRecord[]): void;
  project(
    items: readonly NodeRecord[],
    complete: boolean,
  ): { readonly actorNodes: readonly NodeRecord[]; readonly deletes: ReadonlyMap<string, number> };
  filterEdges(rawEdges: readonly EdgeRecord[], deletes: ReadonlyMap<string, number>): readonly EdgeRecord[];
  bind(opts: {
    readonly actorsQuery: ReadonlySignal<{ readonly items: readonly NodeRecord[]; readonly completeness: string }>;
    readonly leasesQuery?: ReadonlySignal<{ readonly items: readonly NodeRecord[]; readonly completeness: string }>;
    readonly paramsSig: ReadonlySignal<JsonObject>;
    readonly readActiveView: () => string;
    readonly bus?: SwarmSharedBus;
    readonly onResume?: () => void;
  }): void;
}

/** Creates an `AgentsSyncController` bound to `ctx.signal` and `ctx.owner`. */
export function createAgentsSyncController(opts: {
  readonly ctx: WidgetContext;
  readonly doc: Document;
  readonly api: AgentsApiClient;
  readonly autoLoadCatalog: boolean;
  readonly getStoreId?: () => string;
  readonly onCatalog: (next: ModelCatalogSnapshot) => void;
}): AgentsSyncController {
  const { ctx, doc, api, autoLoadCatalog } = opts;
  const sig = ctx.signal;
  const authBlocked = (): boolean => isSwarmAuthBlocked(ctx.state.sync?.peek());
  const canPeek = autoLoadCatalog && !authBlocked();
  const warmCat = canPeek ? (api.peekModelCatalog?.() ?? null) : null;
  const warmPools = canPeek ? (api.peekRolePools?.() ?? null) : null;
  const catalog = signal<ModelCatalogSnapshot>(warmCat ?? EMPTY_MODEL_CATALOG);
  const rolePools = signal<RolePoolsSnapshot | null>(warmPools);
  const rolePoolsLoaded = signal<boolean>(!autoLoadCatalog || !api.getRolePools || warmPools !== null);
  const localUpserts = signal<ReadonlyMap<string, NodeRecord>>(new Map());
  const localDeletes = signal<ReadonlyMap<string, number>>(new Map());
  const pendingDeleteInStore = new Set<string>();
  let wasPaneVisible: boolean | null = null;

  let catEpoch = 0;
  const refreshCatalog = createCatalogRefresher({
    signal: sig,
    fetchCatalog: (s) => api.getModelCatalog(s),
    getCurrent: () => catalog.peek(),
    getEpoch: () => catEpoch,
    onUpdate: (next) => {
      catalog.value = next;
      opts.onCatalog(next);
    },
  });

  let poolEpoch = 0;

  const refreshRolePools = createCoalescedRefresher<RolePoolsSnapshot | null>({
    signal: sig,
    getCurrent: () => rolePools.peek(),
    getEpoch: () => poolEpoch,
    onUpdate: (next) => {
      rolePools.value = next;
      rolePoolsLoaded.value = true;
    },
    load: async (s) => {
      if (!api.getRolePools) return rolePools.peek();
      const res = await api.getRolePools(s);
      return res.ok ? res.data : rolePools.peek();
    },
  });

  const fallbackAgents = signal<readonly NodeRecord[] | null>(null);
  let fallbackEpoch = 0;
  let fallbackTimer: ReturnType<typeof setTimeout> | null = null;
  let fallbackDelayMs = 0;
  let fallbackAc: AbortController | null = null;
  let fallbackAttempted = false;
  const cancelFallbackTimer = (): void => {
    if (fallbackTimer !== null) {
      clearTimeout(fallbackTimer);
      fallbackTimer = null;
    }
    fallbackDelayMs = 0;
  };
  const clearFallback = (): void => {
    fallbackEpoch++;
    cancelFallbackTimer();
    if (fallbackAc) {
      fallbackAc.abort();
      fallbackAc = null;
    }
    fallbackAttempted = false;
    if (fallbackAgents.peek() !== null) fallbackAgents.value = null;
  };
  const runFallback = (): void => {
    if (sig.aborted || authBlocked() || !api.listAgents) return;
    if (fallbackAc) fallbackAc.abort();
    const ac = new AbortController();
    fallbackAc = ac;
    const epoch = ++fallbackEpoch;
    fallbackAttempted = true;
    void api.listAgents(ac.signal).then((res) => {
      if (fallbackAc === ac) fallbackAc = null;
      if (sig.aborted || ac.signal.aborted || epoch !== fallbackEpoch || authBlocked()) return;
      if (res.ok) fallbackAgents.value = res.data;
    }, () => {
      if (fallbackAc === ac) fallbackAc = null;
    });
  };
  const scheduleFallback = (delayMs: number): void => {
    if (sig.aborted || fallbackAttempted) return;
    if (fallbackTimer !== null && fallbackDelayMs <= delayMs) return;
    cancelFallbackTimer();
    fallbackDelayMs = delayMs;
    fallbackTimer = setTimeout(() => {
      fallbackTimer = null;
      fallbackDelayMs = 0;
      runFallback();
    }, delayMs);
  };
  sig.addEventListener('abort', () => {
    fallbackEpoch++;
    cancelFallbackTimer();
    fallbackAc?.abort();
    fallbackAc = null;
  }, { once: true });

  const clearOverlay = (reseed = false, resetCat = false): void => {
    clearFallback();
    pendingDeleteInStore.clear();
    if (localUpserts.peek().size > 0) localUpserts.value = new Map();
    if (localDeletes.peek().size > 0) localDeletes.value = new Map();
    poolEpoch++;
    const ok = reseed && autoLoadCatalog && !authBlocked();
    if (resetCat) {
      catEpoch++;
      const nextCat = ok ? (api.peekModelCatalog?.() ?? EMPTY_MODEL_CATALOG) : EMPTY_MODEL_CATALOG;
      if (catalog.peek() !== nextCat) catalog.value = nextCat;
    }
    const nextPools = ok ? (api.peekRolePools?.() ?? null) : null;
    if (rolePools.peek() !== nextPools) rolePools.value = nextPools;
    const initialPoolLoaded = !autoLoadCatalog || !api.getRolePools || nextPools !== null;
    if (rolePoolsLoaded.peek() !== initialPoolLoaded) rolePoolsLoaded.value = initialPoolLoaded;
  };
  let curPart = resolveSwarmPartition(getSharedOfflineCache(), opts.getStoreId?.() || ctx.state.sync?.peek().storeId);
  registerSwarmWipeHook(() => clearOverlay(false, true), () => curPart, sig);

  // Watch the bounded `plugins` table plus per-row signals for in-place field updates,
  // since `queryTable` only marks a query dirty on insert/delete or filtered/ordered columns.
  // Never query `models` here (its `meta` column is multi-MB); watch SSE `domain_rev` instead.
  const watchTableDigest = (tableName: string): (() => string | null) => {
    if (!autoLoadCatalog || typeof ctx.state.queryTable !== 'function') return () => '';
    try {
      const qSig = queryTableSafe(ctx.state, { kind: 'table', table: tableName, limit: 200 }, sig);
      return () => {
        try {
          const q = qSig.value;
          if (q.completeness === 'loading' && q.items.length === 0) return null;
          const rows: TableRowRecord[] = [];
          for (const item of q.items) {
            const base = toTableRow(tableName, item);
            if (!base) continue;
            let live: TableRowRecord | null = null;
            if (typeof ctx.state.row === 'function') {
              try {
                live = toTableRow(tableName, ctx.state.row(tableName, String(base.pk)).value);
              } catch {
                live = null;
              }
            }
            rows.push(live ?? base);
          }
          return tableRowsDigest(rows);
        } catch {
          return '';
        }
      };
    } catch {
      return () => '';
    }
  };

  return {
    catalog,
    refreshCatalog,
    rolePools,
    rolePoolsLoaded,
    refreshRolePools,
    fallbackAgents,
    recordRolePools(next) {
      poolEpoch++;
      rolePools.value = next;
      rolePoolsLoaded.value = true;
    },
    checkPaneVisibility(root, wrap) {
      if (sig.aborted) return;
      const visible = doc.visibilityState !== 'hidden'
        && !wrap.hidden
        && !root.hidden
        && wrap.clientWidth > 0
        && wrap.clientHeight > 0;
      const becameVisible = wasPaneVisible === false && visible;
      wasPaneVisible = visible;
      if (becameVisible && autoLoadCatalog) {
        void refreshCatalog(false);
        if (api.getRolePools) void refreshRolePools(false);
      }
    },
    recordUpsert(payload, mode, prev, storeItems) {
      const node = agentRecordToNode(payload.agent);
      if (!node) return;
      const key = actorNodeKey(node.id);
      const hasServerVersion = typeof payload.agent.version === 'number'
        && Number.isFinite(payload.agent.version)
        && payload.agent.version > 0;
      // Trust authoritative server versions so SSE catch-up at the same version evicts the overlay.
      const nextNode: NodeRecord = !hasServerVersion && prev && node.version <= prev.version && mode !== 'create'
        ? { ...node, version: prev.version + 1, updated_at: Math.max(node.updated_at, prev.updated_at + 1) }
        : node;
      const storeNode = storeItems.find((n) => actorNodeKey(n.id) === key);
      const hadPendingDelete = localDeletes.peek().has(key);
      if (!hadPendingDelete && hasServerVersion && storeNode && storeNode.version >= nextNode.version) {
        if (localUpserts.peek().has(key)) {
          const nextUp = new Map(localUpserts.peek());
          nextUp.delete(key);
          localUpserts.value = nextUp;
        }
      } else {
        const nextUp = new Map(localUpserts.peek());
        nextUp.set(key, nextNode);
        localUpserts.value = nextUp;
      }
      pendingDeleteInStore.delete(key);
      if (hadPendingDelete) {
        const nextDel = new Map(localDeletes.peek());
        nextDel.delete(key);
        localDeletes.value = nextDel;
      }
    },
    recordDelete(agentId, prevVersion, storeItems) {
      const key = actorNodeKey(agentId);
      if (!key) return;
      if (storeItems.some((n) => actorNodeKey(n.id) === key)) {
        pendingDeleteInStore.add(key);
      }
      if (localUpserts.peek().has(key)) {
        const nextUp = new Map(localUpserts.peek());
        nextUp.delete(key);
        localUpserts.value = nextUp;
      }
      const nextDel = new Map(localDeletes.peek());
      nextDel.set(key, Math.max(prevVersion, nextDel.get(key) ?? 0));
      localDeletes.value = nextDel;
    },
    project(items, complete) {
      const overlay = reconcileActorOverlay(items, localUpserts.value, localDeletes.value, {
        complete,
        seenDeleted: pendingDeleteInStore,
      });
      return {
        actorNodes: mergeActorNodes(items, overlay.upserts, overlay.deletes),
        deletes: overlay.deletes,
      };
    },
    filterEdges(rawEdges, deletes) {
      return deletes.size === 0 ? rawEdges : rawEdges.filter((e) => !isDeletedAgentEdge(e, deletes));
    },
    bind({ actorsQuery, leasesQuery, paramsSig, readActiveView, bus, onResume }) {
      const isLiveReady = (
        aq: { readonly items: readonly NodeRecord[]; readonly completeness: string },
        lq?: { readonly items: readonly NodeRecord[]; readonly completeness: string },
      ): boolean => aq.completeness === 'complete' && (aq.items.length > 0 || !lq || lq.completeness !== 'loading');
      if (bus) {
        bindSwarmResumeSync(doc, ctx, bus, () => {
          onResume?.();
          if (autoLoadCatalog && readActiveView() === 'agents') {
            void refreshCatalog(false);
            if (api.getRolePools) void refreshRolePools(false);
            const ph = ctx.state.sync?.peek().phase ?? 'live';
            if (api.listAgents && !authBlocked() && ph !== 'offline' && ph !== 'paused_auth'
              && !isLiveReady(actorsQuery.peek(), leasesQuery?.peek())) {
              fallbackAttempted = false;
              scheduleFallback(ph === 'live' ? AGENTS_FALLBACK_LIVE_MS : AGENTS_FALLBACK_STALLED_MS);
            }
          }
        }, readActiveView);
      }
      const readPluginsDigest = watchTableDigest('plugins');
      const modelsRev = signal(0);
      const readEffSid = (): string => {
        const p = paramsSig.peek()['store_id'];
        return (typeof p === 'string' && p.trim())
          || opts.getStoreId?.().trim()
          || ctx.state.sync?.peek().storeId?.trim()
          || 'default';
      };
      if (autoLoadCatalog) {
        const bumpModelsRev = (): void => { modelsRev.value = modelsRev.peek() + 1; };
        doc.addEventListener?.('imp-domain-rev', (ev: Event) => {
          if (sig.aborted) return;
          const d = (ev as CustomEvent<{
            readonly storeId?: string;
            readonly domains?: readonly string[];
            readonly resync?: boolean;
          } | null>).detail;
          if (!d || typeof d !== 'object') return;
          const evSid = typeof d.storeId === 'string' ? d.storeId.trim() : '';
          if (evSid && evSid !== readEffSid()) return;
          if (d.resync === true || (Array.isArray(d.domains) && (d.domains.includes('models') || d.domains.includes('plugins')))) {
            bumpModelsRev();
          }
        }, { signal: sig });
        const unsubModels = ctx.subscribeScopedDelta?.({ tables: ['models'] }, (ev) => {
          if (sig.aborted) return;
          const sid = readEffSid();
          const evSid = typeof ev.storeId === 'string' ? ev.storeId.trim() : '';
          if (evSid && evSid !== sid) return;
          if (bus && getBusReadCache(bus)?.stats?.(sid)?.revConfirmed) return;
          bumpModelsRev();
        }, sig);
        if (unsubModels) sig.addEventListener('abort', unsubModels, { once: true });
      }
      // Subscribe lazily only while role pools are enabled so non-member 403s on
      // `state:human:owner:*` cannot enter `createState`'s all-or-nothing resync batch.
      let poolStopNode: ReturnType<NonNullable<AnyUiState['node']>> | undefined;
      let prevPd: string | null = null;
      let prevMd: string | null = null;
      let prevSyncPhase: string | null = null;
      let prevStoreKey: string | null = null;
      let prevStoreEpoch: number | null = null;
      let prevAgentsView: boolean | null = null;
      let prevActorIdsDigest: string | null = null;
      let prevPoolStopVer: number | null = null;
      let prevAuth = false;

      effect(() => {
        const sync = ctx.state.sync?.value;
        const params = paramsSig.value;
        const paramStore = typeof params['store_id'] === 'string' ? params['store_id'].trim() : '';
        const effSid = paramStore || opts.getStoreId?.().trim() || sync?.storeId || '';
        curPart = resolveSwarmPartition(getSharedOfflineCache(), effSid);
        const storeKey = `${sync?.storeId ?? ''}\x01${paramStore || opts.getStoreId?.().trim() || ''}\x01${formatSwarmPartitionKey(curPart)}`;
        const phase = sync?.phase ?? 'live';
        const auth = isSwarmAuthBlocked(sync);
        const storeEpoch = typeof sync?.storeEpoch === 'number' ? sync.storeEpoch : 0;
        const storeSwitched = prevStoreKey !== null && storeKey !== prevStoreKey;
        const storeReset = !storeSwitched && prevStoreEpoch !== null && storeEpoch !== prevStoreEpoch;
        const phaseChanged = prevSyncPhase !== null && prevSyncPhase !== phase;
        const reconnected = !auth && ((prevSyncPhase !== null && prevSyncPhase !== 'live' && phase === 'live') || (prevAuth && phase === 'live'));
        const isAgentsView = readActiveView() === 'agents';
        const returnedToView = prevAgentsView === false && isAgentsView;
        const becameAuth = auth && !prevAuth;
        prevStoreKey = storeKey;
        prevSyncPhase = phase;
        prevAuth = auth;
        prevStoreEpoch = storeEpoch;
        prevAgentsView = isAgentsView;

        if (becameAuth) clearOverlay(false, true);
        else if (storeSwitched || storeReset) clearOverlay(storeSwitched, storeSwitched);

        const aq = actorsQuery.value;
        const curUp = localUpserts.peek();
        const curDel = localDeletes.peek();
        if (curUp.size > 0 || curDel.size > 0) {
          for (const n of aq.items) {
            const k = actorNodeKey(n.id);
            if (k && curDel.has(k)) pendingDeleteInStore.add(k);
          }
          const pruned = reconcileActorOverlay(aq.items, curUp, curDel, {
            complete: aq.completeness === 'complete',
            seenDeleted: pendingDeleteInStore,
          });
          if (pruned.upserts !== curUp) localUpserts.value = pruned.upserts;
          if (pruned.deletes !== curDel) {
            for (const k of [...pendingDeleteInStore]) {
              if (!pruned.deletes.has(k)) pendingDeleteInStore.delete(k);
            }
            localDeletes.value = pruned.deletes;
          }
        }

        const pd = readPluginsDigest();
        const rcModelsRev = autoLoadCatalog && bus ? getBusReadCache(bus)?.domainRev?.('models', effSid || 'default') : undefined;
        const md = `${modelsRev.value}:${rcModelsRev ?? ''}`;
        if (storeSwitched) { prevPd = null; prevMd = null; }
        const digestChanged = (pd !== null && prevPd !== null && pd !== prevPd)
          || (prevMd !== null && md !== prevMd);
        if (pd !== null) prevPd = pd;
        prevMd = md;
        const actorIdsDigest = aq.items
          .map((n) => `${n.id}:${n.deleted ? 1 : 0}:${n.tags.includes('offline') ? 1 : 0}:${n.tags.includes('retired') ? 1 : 0}`)
          .sort()
          .join('\x01');
        const actorsChanged = prevActorIdsDigest !== null && actorIdsDigest !== prevActorIdsDigest;
        prevActorIdsDigest = actorIdsDigest;
        const poolsEnabled = rolePools.value?.enabled === true;
        if (poolsEnabled && !poolStopNode) {
          poolStopNode = ctx.state.node?.(ROLE_POOL_STOPPED_NODE_ID);
        }
        const poolStopVer = poolsEnabled
          ? ((poolStopNode?.value as { readonly version?: number } | undefined)?.version ?? 0)
          : null;
        const poolStopChanged = poolStopVer !== null && prevPoolStopVer !== null && poolStopVer !== prevPoolStopVer;
        prevPoolStopVer = poolStopVer;
        const lq = leasesQuery?.value;
        if (storeSwitched || storeReset || returnedToView || (phaseChanged && phase !== 'live')) {
          fallbackAttempted = false;
        }
        if (isLiveReady(aq, lq)) {
          if (fallbackAgents.peek() !== null || fallbackTimer !== null || fallbackAc !== null || fallbackAttempted) {
            clearFallback();
          }
        } else if (autoLoadCatalog && api.listAgents && isAgentsView && !auth && phase !== 'offline' && phase !== 'paused_auth') {
          scheduleFallback(phase === 'live' ? AGENTS_FALLBACK_LIVE_MS : AGENTS_FALLBACK_STALLED_MS);
        } else {
          cancelFallbackTimer();
        }
        const baseHard = reconnected || storeSwitched || storeReset;
        const hardCat = digestChanged || baseHard;
        const hardPool = baseHard || ((actorsChanged || poolStopChanged || digestChanged) && isAgentsView && poolsEnabled);
        if (autoLoadCatalog && !auth && (hardCat || returnedToView)) {
          if (returnedToView) wasPaneVisible = true;
          void refreshCatalog(hardCat);
        }
        if (autoLoadCatalog && !auth && api.getRolePools && (hardPool || returnedToView)) {
          void refreshRolePools(hardPool);
        }
      }, { signal: sig, owner: ctx.owner });
    },
  };
}

/** Collects live agent-detail edges (including outgoing task/review edges so `agent:*` targets stay reactive). */
export function collectAgentDetailEdges(
  state: AnyUiState,
  base: readonly EdgeRecord[],
  ids: Iterable<string>,
  taskNodes: readonly NodeRecord[],
): readonly EdgeRecord[] {
  if (!hasFullEdges(state)) return base;
  const extra: EdgeRecord[] = [...base];
  const seen = new Set(base.map((e) => `${e.src}\0${e.kind}\0${e.dst}`));
  const add = (list: readonly EdgeRecord[]): void => {
    for (const e of list) {
      const ek = `${e.src}\0${e.kind}\0${e.dst}`;
      if (!seen.has(ek)) { seen.add(ek); extra.push(e); }
    }
  };
  for (const id of ids) {
    add(state.edges(id, 'in').value);
    add(state.edges(id, 'out').value);
  }
  if (taskNodes.length <= DIRECT_EDGE_SCAN_LIMIT) {
    for (const t of taskNodes) {
      if (!t.deleted) add(state.edges(t.id, 'out').value);
    }
  }
  return extra;
}

/** Dependencies for syncing `swarm.agents` roster controls into the workbench shell topbar. */
export interface AgentsTopbarSyncOptions {
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly tools: HTMLElement;
  readonly addBtn: HTMLElement;
  readonly filterBox: FilterBoxDisclosureTarget & { readonly id?: string };
  readonly signal: AbortSignal;
  readonly getQuery: () => string;
  readonly onAdd: () => void;
  readonly search?: {
    readonly list: ImpList<unknown>;
    readonly viewModel: ReadonlySignal<AgentSearchView>;
    readonly setQuery: (q: string) => void;
  };
}


/** Syncs `swarm.agents` inline topbar actions when hosted inside `workbench.shell` (standalone keeps inline search + add). */
export function createAgentsTopbarSync(opts: AgentsTopbarSyncOptions): {
  readonly syncDetail: () => void;
  readonly syncRoster: (offline?: boolean) => void;
} {
  const { wrap, bar, tools, addBtn, filterBox, signal: sig } = opts;
  let lastSig = '';
  const disclosure = createFilterBoxDisclosure(filterBox, {
    signal: sig,
    isActive: () => opts.getQuery().trim().length > 0,
    isAlwaysOpen: () => wrap.dataset['inShell'] !== 'true',
    isVisible: () => !tools.hidden && !bar.hidden,
  });
  if (opts.search) {
    const { list, viewModel, setQuery } = opts.search;
    registerAgentsPageSearch({
      wrap,
      list,
      signal: sig,
      viewModel,
      applyFilter: (q) => { disclosure.dismiss(q.trim().length > 0); setQuery(q); },
      clearFilter: () => {
        disclosure.dismiss(false);
        if ('value' in filterBox) (filterBox as ImpFilterBox).value = '';
        setQuery('');
      },
    });
  }

  const detectInShell = (): boolean => {
    const inShell = Boolean(wrap.closest('[data-widget="workbench.shell"]'));
    wrap.dataset['inShell'] = inShell ? 'true' : 'false';
    return inShell;
  };

  const dispatch = (sigKey: string, detail: Record<string, unknown>): void => {
    if (sigKey === lastSig) return;
    lastSig = sigKey;
    wrap.dispatchEvent(new CustomEvent('imp-workbench-view-actions', { bubbles: true, detail }));
  };

  return {
    syncDetail(): void {
      if (!detectInShell()) return;
      disclosure.reset();
      untrack(() => disclosure.sync(false, false));
      dispatch('D', { view: 'agents', signal: sig, actions: [], tabs: null });
    },
    syncRoster(offline = false): void {
      const inShell = detectInShell();
      const showFilter = disclosure.sync(false, !inShell);
      const addLabel = offline ? 'New agent (Unavailable offline)' : 'New agent';
      const addTitle = offline ? 'Unavailable offline' : 'New agent';
      addBtn.hidden = inShell;
      (addBtn as HTMLButtonElement).disabled = offline;
      addBtn.title = addTitle;
      addBtn.setAttribute?.('aria-label', addLabel);
      if (inShell) delete addBtn.dataset['action'];
      else addBtn.dataset['action'] = 'add-agent';
      tools.hidden = !showFilter;
      bar.hidden = !showFilter;
      if (!inShell) return;
      const sigKey = `R:${offline ? 1 : 0}`;
      dispatch(sigKey, {
        view: 'agents',
        signal: sig,
        actions: [
          {
            id: 'add-agent',
            role: 'create',
            icon: 'plus',
            action: 'add-agent',
            ariaLabel: addLabel,
            title: addTitle,
            disabled: offline,
            hasPopup: 'dialog',
            onActivate: opts.onAdd,
          },
        ],
        tabs: null,
      });
    },
  };
}


const MAX_SEARCH_ITEMS = 500;
const AGENT_TAG_EXCLUDE: SearchTagExclude = {
  tags: new Set(['actor', 'agent', 'human', 'waiting', TAG_SWARM_WAKE]),
  prefixes: ['waiting:', 'swarm:', `${TAG_SWARM_WAKE}:`, 'ephemeral_for:'],
};

export const AGENT_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  { tag: 'attention', description: 'Needs attention', icon: 'alert-triangle', alwaysShow: true },
  { tag: 'working', description: 'Working', icon: 'bot', alwaysShow: true },
  { tag: 'idle', description: 'Idle', icon: 'check-circle', alwaysShow: true },
  { tag: 'blocked', description: 'Blocked agents', icon: 'alert-triangle' },
  { tag: 'offline', description: 'Offline', icon: 'wifi-off', alwaysShow: true },
  { tag: 'error', description: 'Error state', icon: 'x-circle' },
  { tag: 'throttled', description: 'Rate-limited or throttled', icon: 'gauge' },
  { tag: 'stale', description: 'Stale heartbeat', icon: 'alert-circle' },
  { tag: 'paused', description: 'Paused role pool', icon: 'square' },
  { tag: 'pool', description: 'Role pool', icon: 'bot' },
  { tag: 'ephemeral', description: 'Ephemeral instance', icon: 'bot' },
  { tag: 'fork', description: 'Prefix fork', icon: 'bot' },
]);

const clip = (s: string, max: number): string => (s.length <= max ? s : `${s.slice(0, max - 1).trimEnd()}\u2026`);
const cssEsc = (v: string): string =>
  typeof CSS !== 'undefined' && typeof CSS.escape === 'function' ? CSS.escape(v) : v.replace(/["\\]/g, '\\$&');
const uniq = (xs: readonly string[]): string[] => {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const raw of xs) {
    const s = raw.trim();
    if (!s || seen.has(s)) continue;
    seen.add(s);
    out.push(s);
  }
  return out;
};
const tick = (): Promise<void> => new Promise((r) => queueMicrotask(r));

function collectRealAgentTags(a: ClassifiedAgent): string[] {
  const out = new Set<string>();
  for (const raw of a.tags) {
    const t = sanitizeNodeSearchTag(raw, AGENT_TAG_EXCLUDE);
    if (t) out.add(t);
  }
  return [...out];
}

/** Collects canonical lowercase `#` tags (state, role, pool, model, and sanitized node tags) for an agent row. */
export function collectAgentSearchTags(a: ClassifiedAgent): readonly string[] {
  const out = new Set<string>();
  const add = (raw: string): void => {
    const t = sanitizeNodeSearchTag(raw, AGENT_TAG_EXCLUDE);
    if (t) out.add(t);
  };
  out.add(a.state);
  out.add(`status:${a.state}`);
  if (a.attention) { out.add('attention'); out.add('status:attention'); }
  if (a.isPool && (a.state === 'blocked' || a.state === 'offline')) { out.add('paused'); out.add('status:paused'); }
  if (a.role) add(`role:${a.role}`);
  if (a.isPool) {
    out.add('pool');
    if (a.role) add(`pool:${a.role}`);
    if (a.poolLifecycle) add(a.poolLifecycle);
  }
  if (a.poolRole) add(`pool:${a.poolRole}`);
  if (a.isEphemeral) out.add('ephemeral');
  if (a.forkOf) out.add('fork');
  if (a.model) add(`model:${a.model}`);
  for (const t of collectRealAgentTags(a)) out.add(t);
  return [...out];
}

/** Filters agents with canonical `#<tag>` (`AND`) support over derived + sanitized tags, delegating remaining tokens to `filterAgents`. */
export function filterAgentsWithTags(
  agents: readonly ClassifiedAgent[],
  statusFilter: AgentStatusFilter = 'all',
  rawQuery = '',
  extraText?: (agent: ClassifiedAgent) => string,
): readonly ClassifiedAgent[] {
  if (!rawQuery.includes('#')) return filterAgents(agents, statusFilter, rawQuery, extraText);
  const { tags, rest } = splitSearchTagTokens(rawQuery);
  const base = tags.length > 0
    ? agents.filter((a) => matchesSearchTags(collectAgentSearchTags(a), tags))
    : agents;
  return filterAgents(base, statusFilter, rest, extraText);
}

export interface AgentSearchView {
  readonly q: string;
  readonly filtered: readonly ClassifiedAgent[];
  readonly taskIndex: Parameters<typeof resolveAgentTaskWork>[1];
  readonly activeThreads: ReadonlyMap<string, AgentActiveThread>;
  readonly detail: unknown;
}

/** Builds page-search items for the `swarm.agents` roster without duplicating state labels in descriptions. */
export function buildAgentSearchItems(
  rows: readonly ClassifiedAgent[],
  opts: {
    readonly category?: string;
    readonly getTaskWork?: (row: ClassifiedAgent) => AgentTaskWork | null;
    readonly activeThreads?: ReadonlyMap<string, AgentActiveThread>;
    readonly list?: ImpList<unknown> | null;
  } = {},
): readonly PageSearchItem[] {
  const out: PageSearchItem[] = [];
  const category = opts.category?.trim() || 'Agents';
  const list = opts.list ?? null;
  for (let i = 0; i < rows.length && out.length < MAX_SEARCH_ITEMS; i++) {
    const row = rows[i]!;
    const badge = formatAgentType(row)?.label || row.state;
    const work = formatAgentWorkLine(row, opts.getTaskWork?.(row) ?? null, opts.activeThreads?.get(row.nodeId) ?? null);
    const desc = clip([row.model || row.poolCommand || '', work.text].filter(Boolean).join(' \u00b7 '), 200);
    const realTags = collectRealAgentTags(row);
    const tags = collectAgentSearchTags(row);
    const kws = uniq([
      row.nodeId, row.id, `@${row.id}`, row.role, row.model, row.host, row.state, row.stateLabel,
      work.text, row.poolCommand ?? '', row.poolTraceId ?? '', row.forkOf ?? '', ...realTags,
    ]);
    out.push({
      id: `list:0:${row.nodeId}`,
      label: clip(`@${row.id}`, 120),
      ...(desc ? { description: desc } : {}),
      category,
      ...(badge ? { badge: clip(badge, 24) } : {}),
      icon: 'bot',
      keywords: kws,
      tags,
      ...(list ? {
        resolveTarget: async () => {
          list.scrollToKey?.(row.nodeId, 'center');
          const find = (): HTMLElement | null => list.querySelector<HTMLElement>(`:scope > [data-key="${cssEsc(row.nodeId)}"]`);
          const hit = find();
          if (hit) return hit;
          await tick();
          return find();
        },
      } : {}),
    });
  }
  return out;
}

/** Registers the `swarm.agents` `PageSearchSource` on `wrap`. */
export function registerAgentsPageSearch(opts: {
  readonly wrap: HTMLElement;
  readonly list: ImpList<unknown>;
  readonly signal: AbortSignal;
  readonly viewModel: ReadonlySignal<AgentSearchView>;
  readonly applyFilter: (q: string) => void;
  readonly clearFilter: () => void;
}): () => void {
  let seq = 0;
  const version = computed(() => { void opts.viewModel.value; return ++seq; });
  const filterActive = computed(() => opts.viewModel.value.q.trim().length > 0);
  return registerPageSearch(opts.wrap, {
    id: 'swarm.agents',
    label: 'Search Agents',
    placeholder: 'Search agents or #tag\u2026',
    version,
    filterActive,
    getTags: () => AGENT_SEARCH_TAGS,
    getFilter: () => opts.viewModel.peek().q,
    applyFilter: opts.applyFilter,
    clearFilter: opts.clearFilter,
    getItems: () => {
      const vm = opts.viewModel.peek();
      if (vm.detail) return [];
      return buildAgentSearchItems(vm.filtered, {
        category: opts.list.getAttribute('aria-label')?.trim() || 'Agents',
        getTaskWork: (r) => resolveAgentTaskWork(r, vm.taskIndex),
        activeThreads: vm.activeThreads,
        list: opts.list,
      });
    },
  }, opts.signal);
}
