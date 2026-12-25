// Live plugin model-catalog refresh and optimistic actor-overlay reconciliation for `swarm.agents`.

import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ImpChip, defineChip } from '@imp/components/chip.js';
import {
  type FilterBoxDisclosureTarget,
  type FilterBoxQueryDetail,
  type FilterBoxShortcut,
  type FilterBoxToggleDetail,
  type ImpFilterBox,
  createFilterBoxDisclosure,
  defineFilterBox,
} from '@imp/components/filter_box.js';
import { type ImpIcon, defineIcon } from '@imp/components/icon.js';
import type {CommandSpec} from '@imp/core/dispatch.js';
import {batch, computed, effect, type ReadonlySignal, signal, untrack} from '@imp/core/reactive.js';
import type {EdgeRecord, JsonObject, NodeRecord, TableRowRecord} from '@imp/core/state.js';
import type {WidgetContext} from '@imp/core/widgets.js';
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
  type SwarmSharedBus,
  bindSwarmResumeSync,
  collectGraphEdges,
  hasFullEdges,
  navigateSwarm,
  queryNodes,
  queryTableSafe,
  readRouteParam,
} from './bus.js';
import {
  type GraphMessage,
  type RolePoolsSnapshot,
  type StoreGraphProjection,
  filterOmniMessages,
  normalizeUserHandle,
} from './graph.js';
import { acquireChannelReadStore, isRootReadByThread } from './history.js';
import {
  type ChannelUnreadToggle,
  MENTION_BADGE_ICON,
  UNREAD_BADGE_ICON,
  WAITING_BADGE_ICON,
  clampUnreadCount,
  classifyAttentionBucket,
  getUnreadMentions,
  isDirectSelfMention,
} from './mentions.js';
import { type ThreadReadCursor, type ThreadReadStore, acquireThreadReadStore, isThreadReplyUnread } from './message_status.js';
import { type DerivedWorkRef, hasActiveDerivedWork } from './provenance.js';
import type { ImpList } from '@imp/components/list.js';
import { splitSearchTagTokens } from '@imp/components/omnibox_helpers.js';
import {
  type AgentSearchView,
  HAS_UNREAD_TAG_RE,
  HAS_WAITING_TAG_RE,
  HAS_WORKING_TAG_RE,
  filterAgentsWithTags,
  matchesMessageSearchTags,
  registerAgentsPageSearch,
  registerFeedPageSearch,
} from './search_tags.js';
import {
  type RolledWait,
  type WaitingProjection,
  WORK_LINK_EDGE_KINDS,
  WORK_LINK_KEYS,
  acquireWaitingStore,
  hasViewerWait,
  hasWaitingQueryToken,
  isActiveWorkNode,
  matchesWaitingToken,
  projectWaiting,
  splitWaitingQuery,
  waitingProjectionOf,
} from './waiting.js';

export { isActiveWorkNode };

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
}): (force?: boolean) => Promise<ModelCatalogSnapshot> {
  return createCoalescedRefresher({
    signal: opts.signal,
    getCurrent: opts.getCurrent,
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

/** Coordinates live model-catalog refreshes and pruned optimistic actor overlays for one mounted widget. */
export interface AgentsSyncController {
  readonly catalog: ReadonlySignal<ModelCatalogSnapshot>;
  readonly refreshCatalog: () => Promise<ModelCatalogSnapshot>;
  readonly rolePools: ReadonlySignal<RolePoolsSnapshot | null>;
  readonly rolePoolsLoaded: ReadonlySignal<boolean>;
  readonly refreshRolePools: () => Promise<RolePoolsSnapshot | null>;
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

  const refreshCatalog = createCatalogRefresher({
    signal: sig,
    fetchCatalog: (s) => api.getModelCatalog(s),
    getCurrent: () => catalog.peek(),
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

  const clearOverlay = (reseed = false, resetCat = false): void => {
    pendingDeleteInStore.clear();
    if (localUpserts.peek().size > 0) localUpserts.value = new Map();
    if (localDeletes.peek().size > 0) localDeletes.value = new Map();
    poolEpoch++;
    const ok = reseed && autoLoadCatalog && !authBlocked();
    if (resetCat) {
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

  // Watch live `plugins` and `models` tables plus per-row signals for in-place field updates,
  // since `queryTable` only marks a query dirty on insert/delete or filtered/ordered columns.
  const watchTableDigest = (tableName: string): (() => string | null) => {
    if (!autoLoadCatalog || typeof ctx.state.queryTable !== 'function') return () => '';
    try {
      const qSig = queryTableSafe(ctx.state, { kind: 'table', table: tableName }, sig);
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
    bind({ actorsQuery, paramsSig, readActiveView, bus, onResume }) {
      if (bus) {
        bindSwarmResumeSync(doc, ctx, bus, () => {
          onResume?.();
          if (autoLoadCatalog && readActiveView() === 'agents') {
            void refreshCatalog(false);
            if (api.getRolePools) void refreshRolePools(false);
          }
        }, readActiveView);
      }
      const readPluginsDigest = watchTableDigest('plugins');
      const readModelsDigest = watchTableDigest('models');
      const poolStopNode = ctx.state.node?.('state:human:owner:swarm.pool.stopped');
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
        const md = readModelsDigest();
        if (storeSwitched) { prevPd = null; prevMd = null; }
        const digestChanged = (pd !== null && prevPd !== null && pd !== prevPd)
          || (md !== null && prevMd !== null && md !== prevMd);
        if (pd !== null) prevPd = pd;
        if (md !== null) prevMd = md;
        const actorIdsDigest = aq.items
          .map((n) => `${n.id}:${n.deleted ? 1 : 0}:${n.tags.includes('offline') ? 1 : 0}:${n.tags.includes('retired') ? 1 : 0}`)
          .sort()
          .join('\x01');
        const actorsChanged = prevActorIdsDigest !== null && actorIdsDigest !== prevActorIdsDigest;
        prevActorIdsDigest = actorIdsDigest;
        const poolStopVer = (poolStopNode?.value as { readonly version?: number } | undefined)?.version ?? 0;
        const poolStopChanged = prevPoolStopVer !== null && poolStopVer !== prevPoolStopVer;
        prevPoolStopVer = poolStopVer;
        const baseHard = reconnected || storeSwitched || storeReset;
        const hardCat = digestChanged || baseHard;
        const hardPool = baseHard || ((actorsChanged || poolStopChanged || digestChanged) && isAgentsView && rolePools.peek()?.enabled === true);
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

export { filterAgentsWithTags };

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

export interface ChatFilterShortcuts {
  readonly unread: boolean;
  readonly mentions: boolean;
  readonly working: boolean;
  readonly waiting: boolean;
}

export const EMPTY_CHAT_SHORTCUTS: ChatFilterShortcuts = Object.freeze({ unread: false, mentions: false, working: false, waiting: false });
const hasShortcut = (s: ChatFilterShortcuts): boolean => s.unread || s.mentions || s.working || s.waiting;

const IS_WORKING_TOKEN_RE = /(?:^|\s)is:working(?:\s|$)/i;
const stripNodeRef = (raw: string): string => raw.trim().replace(/^node:/i, '');

/** Parses canonical `?filter=unread,mentions,working,waiting` URL parameter into shortcut toggle booleans. */
export function parseChatFilter(raw: string): ChatFilterShortcuts {
  if (!raw) return EMPTY_CHAT_SHORTCUTS;
  let unread = false, mentions = false, working = false, waiting = false;
  for (const tok of raw.toLowerCase().split(/[\s,]+/)) {
    if (tok === 'unread') unread = true;
    else if (tok === 'mentions') mentions = true;
    else if (tok === 'working') working = true;
    else if (tok === 'waiting') waiting = true;
  }
  return unread || mentions || working || waiting ? Object.freeze({ unread, mentions, working, waiting }) : EMPTY_CHAT_SHORTCUTS;
}

/** Serializes Chat shortcut toggles into a deterministic `?filter=` value (`""` when inactive). */
export function serializeChatFilter(s: ChatFilterShortcuts): string {
  const out: string[] = [];
  if (s.unread) out.push('unread');
  if (s.mentions) out.push('mentions');
  if (s.working) out.push('working');
  if (s.waiting) out.push('waiting');
  return out.join(',');
}

/** Collects root message IDs with active in-flight work (live turns, streaming, or active linked tasks/goals). */
export function collectWorkingRootIds(opts: {
  readonly messages: readonly GraphMessage[];
  readonly messagesById: ReadonlyMap<string, Pick<GraphMessage, 'id' | 'rootId'>>;
  readonly repliesByRoot?: ReadonlyMap<string, readonly GraphMessage[]>;
  readonly activeThreadIds?: ReadonlySet<string>;
  readonly workNodes?: readonly NodeRecord[];
  readonly edges?: readonly EdgeRecord[];
  readonly derivedByThread?: ReadonlyMap<string, readonly DerivedWorkRef[]>;
}): ReadonlySet<string> {
  const out = new Set<string>();
  const isCovered = (rootId: string, wid: string): boolean =>
    Boolean(opts.derivedByThread?.get(rootId)?.some((it) => it.id === wid));
  const addRef = (raw: unknown, workId?: string): void => {
    if (typeof raw !== 'string') return;
    const id = stripNodeRef(raw);
    const m = id ? opts.messagesById.get(id) : undefined;
    if (!m) return;
    const rootId = m.rootId || m.id;
    if (workId && isCovered(rootId, workId)) return;
    out.add(rootId);
  };
  if (opts.activeThreadIds) for (const id of opts.activeThreadIds) addRef(id);
  if (opts.derivedByThread) {
    for (const [tid, items] of opts.derivedByThread) {
      if (hasActiveDerivedWork(items)) addRef(tid);
    }
  }
  const activeWork = new Set<string>();
  for (const n of opts.workNodes ?? []) {
    if (!isActiveWorkNode(n)) continue;
    const wid = stripNodeRef(n.id);
    activeWork.add(wid);
    const b = n.body && typeof n.body === 'object' && !Array.isArray(n.body)
      ? (n.body as Record<string, unknown>)
      : null;
    if (!b) continue;
    for (const k of WORK_LINK_KEYS) addRef(b[k], wid);
    for (const ak of ['origin_message_ids', 'origins'] as const) {
      const arr = b[ak];
      if (Array.isArray(arr)) for (const v of arr) addRef(v, wid);
    }
  }
  if (activeWork.size > 0 && opts.edges) {
    for (const e of opts.edges) {
      if (!WORK_LINK_EDGE_KINDS.has(e.kind)) continue;
      const src = stripNodeRef(e.src), dst = stripNodeRef(e.dst);
      if (activeWork.has(src)) addRef(dst, src);
      if (activeWork.has(dst)) addRef(src, dst);
    }
  }
  const hasWorkAbout = (m: GraphMessage, rootId: string): boolean =>
    m.status === 'streaming' || (activeWork.size > 0 && m.about.some((a) => {
      const wid = stripNodeRef(a);
      return activeWork.has(wid) && !isCovered(rootId, wid);
    }));
  for (const m of opts.messages) {
    if (out.has(m.id)) continue;
    if (hasWorkAbout(m, m.id) || opts.repliesByRoot?.get(m.id)?.some((r) => hasWorkAbout(r, m.id))) out.add(m.id);
  }
  return out;
}

/** Returns true when a root message is unread itself or has unread thread replies. */
export function isRootMessageUnread(
  msg: GraphMessage,
  watermark: number | null,
  selfId: string,
  unreadReplies?: ReadonlyMap<string, number>,
  channelCursor?: ThreadReadCursor | null,
  threadStore?: ThreadReadStore | null,
): boolean {
  if ((unreadReplies?.get(msg.id) ?? 0) > 0) return true;
  if (isRootReadByThread(msg, threadStore)) return false;
  if (channelCursor) {
    if (!isThreadReplyUnread(msg, channelCursor, selfId)) return false;
    return watermark === null || msg.seq > watermark;
  }
  if (watermark === null || msg.pending || msg.status === 'failed') return false;
  const selfLower = normalizeUserHandle(selfId) || 'user';
  return msg.author.toLowerCase() !== selfLower && msg.seq > watermark;
}

/** Disjoint `waiting > mention > unread` message counts for a root message and its thread. */
export interface RootAttentionCounts {
  readonly waiting: number;
  readonly mention: number;
  readonly unread: number;
}

/** Computes disjoint `waiting > mention > unread` message counts for one root and its thread replies. */
export function countRootAttention(
  msg: GraphMessage,
  watermark: number | null,
  selfId: string,
  unreadReplies?: ReadonlyMap<string, number>,
  channelCursor?: ThreadReadCursor | null,
  threadStore?: ThreadReadStore | null,
  waiting?: Pick<WaitingProjection, 'viewerIds' | 'viewerByThread'> | null,
): RootAttentionCounts {
  const repTotal = clampUnreadCount(unreadReplies?.get(msg.id));
  let mention = clampUnreadCount(getUnreadMentions(unreadReplies).get(msg.id), repTotal);
  let unread = repTotal - mention;
  const rootW = Boolean(msg.id && waiting?.viewerIds.has(msg.id));
  const rootU = !rootW && isRootMessageUnread(msg, watermark, selfId, undefined, channelCursor, threadStore);
  const b = classifyAttentionBucket(rootW, rootU, rootU && isDirectSelfMention(msg, selfId));
  if (b === 'mention') mention++;
  else if (b === 'unread') unread++;
  return { waiting: waiting?.viewerByThread.get(msg.id)?.size ?? (rootW ? 1 : 0), mention, unread };
}

/** Returns true when a root message is an unread direct viewer mention or has unread mention replies. */
export function isRootMessageMentionUnread(
  msg: GraphMessage,
  watermark: number | null,
  selfId: string,
  unreadReplies?: ReadonlyMap<string, number>,
  channelCursor?: ThreadReadCursor | null,
  threadStore?: ThreadReadStore | null,
  waiting?: Pick<WaitingProjection, 'viewerIds' | 'viewerByThread'> | null,
): boolean {
  return countRootAttention(msg, watermark, selfId, unreadReplies, channelCursor, threadStore, waiting).mention > 0;
}

/** Composes Chat shortcut toggles (OR) AND `waiting:*` + text query over channel root messages. */
export function filterChatMessages(
  messages: readonly GraphMessage[],
  q: string,
  shortcuts: ChatFilterShortcuts,
  opts: {
    readonly repliesByRoot?: ReadonlyMap<string, readonly GraphMessage[]>;
    readonly unreadIds?: ReadonlySet<string>;
    readonly mentionIds?: ReadonlySet<string>;
    readonly workingIds?: ReadonlySet<string>;
    readonly waitingByThread?: ReadonlyMap<string, readonly RolledWait[]>;
    readonly selfId?: string;
  } = {},
): readonly GraphMessage[] {
  let base = hasShortcut(shortcuts)
    ? messages.filter((m) =>
        (shortcuts.unread && Boolean(opts.unreadIds?.has(m.id)))
        || (shortcuts.mentions && Boolean(opts.mentionIds?.has(m.id)))
        || (shortcuts.working && Boolean(opts.workingIds?.has(m.id)))
        || (shortcuts.waiting && hasViewerWait(opts.waitingByThread?.get(m.id))))
    : messages;
  const { tags, rest: afterTags } = splitSearchTagTokens(q);
  if (tags.length > 0) {
    base = base.filter((m) => {
      const waits = opts.waitingByThread?.get(m.id);
      const replies = opts.repliesByRoot?.get(m.id);
      return matchesMessageSearchTags(m, tags, {
        unread: Boolean(opts.unreadIds?.has(m.id)),
        working: Boolean(opts.workingIds?.has(m.id)),
        ...(waits ? { waits } : {}),
        ...(opts.selfId ? { selfId: opts.selfId } : {}),
        ...(replies ? { replies } : {}),
      });
    });
  }
  const { tokens: waitTokens, rest } = splitWaitingQuery(afterTags);
  if (waitTokens.length > 0) {
    base = base.filter((m) => {
      const ws = opts.waitingByThread?.get(m.id);
      return waitTokens.every((t) => matchesWaitingToken(ws, t, opts.selfId));
    });
  }
  return filterOmniMessages(
    base,
    rest,
    opts.repliesByRoot,
    opts.workingIds ? { isWorking: (m) => opts.workingIds!.has(m.id) } : undefined,
  );
}

/** Calm 0-match description for active Chat filter criteria. */
export function describeEmptyChatFilter(q: string, shortcuts: ChatFilterShortcuts): string {
  const trimmed = q.trim();
  const parts: string[] = [];
  if (shortcuts.unread) parts.push('unread');
  if (shortcuts.mentions) parts.push('unread-mention');
  if (shortcuts.working) parts.push('working');
  if (shortcuts.waiting) parts.push('waiting-on-you');
  const scope = parts.length <= 2
    ? parts.join(' or ')
    : `${parts.slice(0, -1).join(', ')}, or ${parts[parts.length - 1]}`;
  if (trimmed) {
    if (parts.length === 0 && trimmed.toLowerCase() === 'waiting:me') return 'Nothing is waiting on you in this channel.';
    if (shortcuts.mentions && parts.length === 1) return `No unread mentions matched "${q}".`;
    if (shortcuts.waiting && parts.length === 1) return `No messages waiting on you matched "${q}".`;
    return scope ? `No ${scope} messages matched "${q}".` : `No messages matched "${q}".`;
  }
  if (shortcuts.mentions && parts.length === 1) return 'No unread mentions in this channel.';
  if (shortcuts.waiting && parts.length === 1) return 'Nothing is waiting on you in this channel.';
  if (shortcuts.working && parts.length === 1) return 'No messages are currently being worked on.';
  return scope ? `No ${scope} messages in this channel.` : 'No messages matched the current filter.';
}

let feedFilterSeq = 0;
const EMPTY_ID_SET: ReadonlySet<string> = new Set();
const EMPTY_WAITING_MAP: ReadonlyMap<string, readonly RolledWait[]> = new Map();

export interface WaitingFilterChipHandle {
  readonly strip: HTMLDivElement;
  readonly chip: ImpChip;
  sync(state: { readonly active: boolean; readonly count: number }): void;
}

function countViewerWaiting(
  messages: readonly GraphMessage[],
  waitingByThread: ReadonlyMap<string, readonly RolledWait[]>,
): number {
  if (waitingByThread.size === 0 || messages.length === 0) return 0;
  const vbt = waitingProjectionOf(waitingByThread)?.viewerByThread;
  const seen = new Set<string>();
  let total = 0;
  for (const m of messages) {
    if (seen.has(m.id)) continue;
    seen.add(m.id);
    if (vbt) total += vbt.get(m.id)?.size ?? 0;
    else if (hasViewerWait(waitingByThread.get(m.id))) total += 1;
  }
  return total;
}

/** Creates the compact single-row `Waiting on me` `<imp-chip>` strip synced to `?filter=waiting`. */
export function createWaitingFilterChip(
  doc: Document,
  opts: { readonly signal: AbortSignal; readonly onToggle: (next: boolean) => void },
): WaitingFilterChipHandle {
  defineChip();
  defineBadge();
  defineIcon();
  const strip = doc.createElement('div');
  strip.className = 'swarm-feed-strip';
  strip.dataset['part'] = 'feed-strip';
  const chip = doc.createElement('imp-chip') as ImpChip;
  chip.className = 'swarm-waiting-chip';
  chip.size = 'sm';
  chip.tone = 'neutral';
  chip.value = 'waiting';
  chip.dataset['quiet'] = '';
  chip.dataset['part'] = 'waiting-chip';
  chip.dataset['action'] = 'toggle-waiting';
  const icon = doc.createElement('imp-icon') as ImpIcon;
  icon.size = 'sm';
  icon.name = 'hourglass';
  icon.setAttribute('aria-hidden', 'true');
  const label = doc.createElement('span');
  label.dataset['part'] = 'waiting-label';
  label.textContent = 'Waiting on me';
  const countEl = doc.createElement('imp-badge') as ImpBadge;
  countEl.dataset['part'] = 'waiting-count';
  countEl.variant = 'solid';
  countEl.tone = 'warn';
  countEl.size = 'sm';
  countEl.setAttribute('aria-hidden', 'true');
  countEl.hidden = true;
  chip.append(icon, label, countEl);
  strip.appendChild(chip);

  let syncing = false;
  let lastLabel = '';
  const sync = ({ active, count }: { readonly active: boolean; readonly count: number }): void => {
    const n = Number.isFinite(count) && count > 0 ? Math.trunc(count) : 0;
    const has = n > 0;
    const tone = has ? 'warn' : 'neutral';
    const iconName = active ? 'check' : 'hourglass';
    const countText = has ? String(n) : '';
    const countAttr = String(n);
    const ariaLabel = has ? `Waiting on me (${n})` : 'Waiting on me';
    syncing = true;
    try {
      if (chip.selected !== active) chip.selected = active;
      if (chip.tone !== tone) chip.tone = tone;
      if (has) {
        if (chip.dataset['hasWaiting'] !== 'true') chip.dataset['hasWaiting'] = 'true';
      } else if ('hasWaiting' in chip.dataset) {
        delete chip.dataset['hasWaiting'];
      }
      if (chip.dataset['count'] !== countAttr) chip.dataset['count'] = countAttr;
      if (icon.name !== iconName) icon.name = iconName;
      if (countEl.textContent !== countText) countEl.textContent = countText;
      if (countEl.hidden !== !has) countEl.hidden = !has;
      if (lastLabel !== ariaLabel) {
        lastLabel = ariaLabel;
        chip.setAttribute('aria-label', ariaLabel);
      }
    } finally {
      syncing = false;
    }
  };
  sync({ active: false, count: 0 });

  chip.addEventListener('imp-change', (ev) => {
    if (syncing || ev.target !== chip) return;
    const d = (ev as CustomEvent<{ readonly selected?: boolean }>).detail;
    opts.onToggle(typeof d?.selected === 'boolean' ? d.selected : chip.selected);
  }, { signal: opts.signal });

  return { strip, chip, sync };
}

/** Builds the `<imp-filter-box>` shortcut descriptors for Chat in `waiting > mention > unread` order. */
export function buildChatFilterShortcuts(
  active: ChatFilterShortcuts,
  counts?: { readonly unread?: number; readonly mentions?: number; readonly working?: number; readonly waiting?: number },
): readonly FilterBoxShortcut[] {
  return ([
    ['waiting', 'Waiting on me', WAITING_BADGE_ICON],
    ['mentions', 'Mentions', MENTION_BADGE_ICON],
    ['unread', 'Unread', UNREAD_BADGE_ICON],
    ['working', 'Working', 'bot'],
  ] as const).map(([id, label, icon]) => {
    const count = counts?.[id] ?? 0;
    return { id, label, icon, active: active[id], ...(count > 0 ? { count } : {}) };
  });
}

/** Keeps `swarm.feed`'s docked `<imp-filter-box>` collapsed in `workbench.shell` (omnibox `?` owns search/filter UI). */
export function createFeedTopbarSync(opts: {
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly filterBox: FilterBoxDisclosureTarget & { readonly id?: string };
  readonly signal: AbortSignal;
  readonly isActive: () => boolean;
}): {
  readonly sync: (state: {
    readonly inChat: boolean;
    readonly hasFilter: boolean;
    readonly hasUnread: boolean;
  }) => boolean;
  readonly reset: () => void;
  readonly dismiss: (expectActive?: boolean) => void;
} {
  const { wrap, bar, filterBox, signal: sig } = opts;
  let lastSig = '';
  const disclosure = createFilterBoxDisclosure(filterBox, {
    signal: sig,
    isActive: opts.isActive,
    isAlwaysOpen: () => false,
    isVisible: () => !bar.hidden,
  });
  const dispatch = (sigKey: string, detail: Record<string, unknown>): void => {
    if (sigKey === lastSig) return;
    lastSig = sigKey;
    wrap.dispatchEvent(new CustomEvent('imp-workbench-view-actions', { bubbles: true, detail }));
  };
  return {
    sync({ inChat, hasFilter, hasUnread }): boolean {
      const inShell = Boolean(wrap.closest('[data-widget="workbench.shell"]'));
      wrap.dataset['inShell'] = inShell ? 'true' : 'false';
      if (!inChat) {
        disclosure.reset();
        untrack(() => disclosure.sync(false, false));
        bar.hidden = true;
        if (inShell) dispatch('C', { view: 'chat', signal: sig, actions: [], tabs: null });
        return false;
      }
      // In shell, omnibox `?` page search owns the filter UI; keep the docked bar collapsed.
      const showFilter = disclosure.sync(!inShell && hasFilter, false);
      bar.hidden = !showFilter && (inShell || !hasUnread);
      if (inShell) dispatch('C', { view: 'chat', signal: sig, actions: [], tabs: null });
      return showFilter;
    },
    reset: () => disclosure.reset(),
    dismiss: (expectActive) => disclosure.dismiss(expectActive),
  };
}

/** Wires `<imp-filter-box>`, URL `?q=`/`?filter=` state, live `Unread`/`Working` projection & topbar trigger for `swarm.feed`. */
export function createFeedFilterController(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly ctx: WidgetContext;
  readonly bus: SwarmSharedBus;
  readonly paramsSig: ReadonlySignal<JsonObject>;
  readonly inChatSig: ReadonlySignal<boolean>;
  readonly activeThreadSig: ReadonlySignal<string>;
  readonly taskQuery: ReturnType<typeof queryNodes>;
  readonly getEdges?: () => readonly EdgeRecord[];
  readonly getDerivedByThread?: () => ReadonlyMap<string, readonly DerivedWorkRef[]>;
  readonly getWaitingByThread?: () => ReadonlyMap<string, readonly RolledWait[]>;
  readonly trackWaiting?: boolean;
  readonly onBeforeWaitingToggle?: (next: boolean) => void;
  readonly onWaitingSync?: (state: { readonly active: boolean; readonly count: number }) => void;
}) {
  defineFilterBox();
  const { doc, wrap, bar, ctx, bus, paramsSig, inChatSig, taskQuery } = opts;
  const sig = ctx.signal;

  const box = doc.createElement('imp-filter-box') as ImpFilterBox;
  box.id = `swarm-feed-filter-${++feedFilterSeq}`;
  box.className = 'swarm-feed-filter';
  box.size = 'sm';
  box.placeholder = 'Filter messages, @agent, waiting:me, tag';
  box.setAttribute('aria-label', 'Filter messages');
  box.shortcuts = buildChatFilterShortcuts(EMPTY_CHAT_SHORTCUTS);

  // Keep shared route aligned when Workbench clears omitted empty params (`q`, `filter`) or navigates Back.
  const unsub = ctx.params.subscribe((next) => {
    if (typeof next['view'] !== 'string') return;
    const nextQ = typeof next['q'] === 'string' ? next['q'] : '';
    const nextFilter = typeof next['filter'] === 'string' ? next['filter'] : '';
    const cur = bus.route.peek();
    if (cur.view !== next['view'] || cur.q !== nextQ || cur.filter !== nextFilter) {
      bus.route.value = { ...cur, view: next['view'], q: nextQ, filter: nextFilter };
    }
  });
  sig.addEventListener('abort', unsub, { once: true });

  const qSig = computed(() => (inChatSig.value ? readRouteParam(paramsSig.value, bus.route.value, 'q', '') : ''));
  const rawFilterSig = computed(() => (inChatSig.value ? readRouteParam(paramsSig.value, bus.route.value, 'filter', '') : ''));
  const shortcutsSig = computed(() => parseChatFilter(rawFilterSig.value));
  const needsUnreadSig = computed(() => shortcutsSig.value.unread || shortcutsSig.value.mentions || HAS_UNREAD_TAG_RE.test(qSig.value));
  const hasFilterSig = computed(() => qSig.value.trim().length > 0 || hasShortcut(shortcutsSig.value));

  const activeThreadsSig = signal<ReadonlySet<string>>(EMPTY_ID_SET);
  const goalQuerySig = signal<ReturnType<typeof queryNodes> | null>(null);
  const hasUnreadSig = signal(false);
  const channelStore = acquireChannelReadStore(bus);
  const threadStore = acquireThreadReadStore(bus);
  const readChannelCursor = (activeChannel: string, wm: number | null): ThreadReadCursor | null =>
    channelStore.state.value ? channelStore.cursorFor(activeChannel, wm) : null;

  let goalStarted = false;
  const ensureGoals = (): void => {
    if (goalStarted || sig.aborted) return;
    goalStarted = true;
    goalQuerySig.value = queryNodes(ctx.state, undefined, sig, ['goal']);
  };

  let lastRouteQ = '';
  let lastRouteFilter = '';
  let uiShortcuts: ChatFilterShortcuts = EMPTY_CHAT_SHORTCUTS;

  const topbar = createFeedTopbarSync({
    wrap,
    bar,
    filterBox: box,
    signal: sig,
    isActive: () => hasFilterSig.peek(),
  });

  const setQuery = (q: string, replace = true): void => {
    if (!box.open && q.trim().length > 0) topbar.reset();
    navigateSwarm(doc, bus, ctx, { view: 'chat', q }, { replace });
  };
  const setFilterState = (q: string, filter: string, replace = true): void => {
    uiShortcuts = parseChatFilter(filter);
    opts.onWaitingSync?.({ active: uiShortcuts.waiting, count: waitingCountSig.peek() });
    if (!box.open && q.trim().length > 0) topbar.reset();
    navigateSwarm(doc, bus, ctx, { view: 'chat', q, filter: serializeChatFilter(uiShortcuts) }, { replace });
  };
  const clearAll = (collapse = false): void => {
    uiShortcuts = EMPTY_CHAT_SHORTCUTS;
    opts.onWaitingSync?.({ active: false, count: waitingCountSig.peek() });
    if (box.value !== '') box.value = '';
    if (Array.isArray(box.shortcuts) && box.shortcuts.some((s) => s.active)) {
      box.shortcuts = box.shortcuts.map((s) => (s.active ? { ...s, active: false } : s));
    }
    if (collapse) topbar.reset();
    navigateSwarm(doc, bus, ctx, { view: 'chat', q: '', filter: '' }, { replace: true });
  };

  box.addEventListener('imp-input', (ev) => {
    const d = (ev as CustomEvent<FilterBoxQueryDetail>).detail;
    setQuery(typeof d?.value === 'string' ? d.value : box.value, true);
  }, { signal: sig });
  box.addEventListener('imp-toggle', (ev) => {
    const d = (ev as CustomEvent<FilterBoxToggleDetail>).detail;
    const ids = d?.activeShortcuts ?? box.activeShortcuts;
    const rawU = ids.includes('unread'), rawM = ids.includes('mentions');
    // Unread and direct-unread mentions switch cleanly while preserving working/waiting.
    const unread = d?.active && d.id === 'mentions' ? false : rawU;
    const mentions = d?.active && d.id === 'unread' ? false : rawM;
    uiShortcuts = Object.freeze({
      unread,
      mentions,
      working: ids.includes('working'),
      waiting: ids.includes('waiting'),
    });
    if (unread !== rawU || mentions !== rawM) {
      box.shortcuts = box.shortcuts.map((s) => (
        s.id === 'unread' ? { ...s, active: unread } : s.id === 'mentions' ? { ...s, active: mentions } : s
      ));
    }
    opts.onWaitingSync?.({ active: uiShortcuts.waiting, count: waitingCountSig.peek() });
    navigateSwarm(doc, bus, ctx, { view: 'chat', filter: serializeChatFilter(uiShortcuts) }, { replace: true });
  }, { signal: sig });
  box.addEventListener('imp-clear', () => {
    uiShortcuts = EMPTY_CHAT_SHORTCUTS;
    opts.onWaitingSync?.({ active: false, count: waitingCountSig.peek() });
    navigateSwarm(doc, bus, ctx, { view: 'chat', q: '', filter: '' }, { replace: true });
  }, { signal: sig });

  const readWorkNodes = (): readonly NodeRecord[] => {
    const tasks = taskQuery.value.items;
    const gq = goalQuerySig.value;
    const goals = gq ? gq.value.items : [];
    return goals.length === 0 ? tasks : [...tasks, ...goals];
  };

  const computeWorkingIds = (messages: readonly GraphMessage[], graph: StoreGraphProjection): ReadonlySet<string> => {
    const activeNodes = readWorkNodes().filter(isActiveWorkNode);
    const edges = activeNodes.length > 0
      ? collectGraphEdges(ctx.state, activeNodes, [], undefined, opts.getEdges)
      : (opts.getEdges ? opts.getEdges() : undefined);
    const derivedByThread = opts.getDerivedByThread?.();
    return collectWorkingRootIds({
      messages,
      messagesById: graph.messagesById,
      repliesByRoot: graph.repliesByRoot,
      activeThreadIds: activeThreadsSig.value,
      workNodes: activeNodes,
      ...(edges ? { edges } : {}),
      ...(derivedByThread ? { derivedByThread } : {}),
    });
  };

  const authBlockedSig = computed(() => isSwarmAuthBlocked(ctx.state.sync?.value));
  const waitingCountSig = signal(0);
  const waitingChannelSig = signal('');
  const setWaiting = (count: number, active: boolean, channel?: string): void => {
    const chChanged = channel !== undefined && waitingChannelSig.peek() !== channel;
    const nChanged = waitingCountSig.peek() !== count;
    if (chChanged || nChanged) {
      batch(() => {
        if (chChanged) waitingChannelSig.value = channel;
        if (nChanged) waitingCountSig.value = count;
      });
    }
    opts.onWaitingSync?.({ active, count });
  };

  const readWaitingByThread = (graph: StoreGraphProjection, selfId: string): ReadonlyMap<string, readonly RolledWait[]> => {
    if (authBlockedSig.value) return EMPTY_WAITING_MAP;
    if (opts.getWaitingByThread) return opts.getWaitingByThread();
    const derivedByThread = opts.getDerivedByThread?.();
    const edges = opts.getEdges?.();
    return projectWaiting({
      messagesById: graph.messagesById,
      ...(graph.replySummaries ? { replySummaries: graph.replySummaries } : {}),
      workNodes: readWorkNodes(),
      ...(edges ? { edges } : {}),
      ...(derivedByThread ? { derivedByThread } : {}),
      storeState: acquireWaitingStore(bus).state.value,
      selfId,
    }).byThread;
  };

  const command: CommandSpec = {
    id: 'swarm.feed.filter',
    title: 'Find in chat',
    description: 'Filters Omni-Chat by text, @agent, waiting:<target>, about:<node>, cites:<doc>, or tag.',
    category: 'Chat',
    icon: 'search',
    door: 'two-way',
    capabilities: ['ui.navigate'],
    argsSchema: {
      type: 'object',
      additionalProperties: false,
      properties: { q: { type: 'string', maxLength: 512 }, filter: { type: 'string', maxLength: 64 } },
    },
    run: (args) => {
      const prevQ = readRouteParam(paramsSig.peek(), bus.route.peek(), 'q', '');
      const prevF = readRouteParam(paramsSig.peek(), bus.route.peek(), 'filter', '');
      const nextQ = typeof args['q'] === 'string' ? args['q'] : (typeof args['filter'] === 'string' ? prevQ : '');
      const nextF = typeof args['filter'] === 'string' ? args['filter'] : prevF;
      const apply = (q: string, f: string): void => { box.value = q; setFilterState(q, f, true); };
      apply(nextQ, nextF);
      return { value: { q: nextQ, filter: nextF }, undo: () => apply(prevQ, prevF), redo: () => apply(nextQ, nextF) };
    },
  };

  const collectUnreadSets = (input: {
    readonly messages: readonly GraphMessage[];
    readonly wm: number | null;
    readonly selfId: string;
    readonly activeChannel: string;
    readonly unreadReplies?: ReadonlySignal<ReadonlyMap<string, number>>;
  }, waitingByThread?: ReadonlyMap<string, readonly RolledWait[]>) => {
    const replies = input.unreadReplies?.value;
    const chCursor = readChannelCursor(input.activeChannel, input.wm);
    void threadStore.state.value;
    const wp = waitingProjectionOf(waitingByThread);
    const unreadIds = new Set<string>(), mentionIds = new Set<string>(), seen = new Set<string>();
    let unreadCount = 0, mentionCount = 0;
    for (const m of input.messages) {
      if (seen.has(m.id)) continue;
      seen.add(m.id);
      const a = countRootAttention(m, input.wm, input.selfId, replies, chCursor, threadStore, wp);
      if (a.unread > 0) { unreadIds.add(m.id); unreadCount += a.unread; }
      if (a.mention > 0) { mentionIds.add(m.id); mentionCount += a.mention; }
    }
    return { unreadIds, mentionIds, unreadCount, mentionCount };
  };
  const toggleWaiting = (force?: boolean): boolean => {
    const next = typeof force === 'boolean' ? force : !shortcutsSig.peek().waiting;
    opts.onBeforeWaitingToggle?.(next);
    return box.toggleShortcut('waiting', force);
  };
  const unreadToggle: Required<ChannelUnreadToggle> = {
    isActive: () => shortcutsSig.peek().unread,
    onToggle: () => { box.toggleShortcut('unread'); },
    isMentionsActive: () => shortcutsSig.peek().mentions,
    onToggleMentions: () => { box.toggleShortcut('mentions'); },
    isWaitingActive: () => shortcutsSig.peek().waiting,
    onToggleWaiting: () => { toggleWaiting(); },
    getWaitingCount: (channelId: string) => (waitingChannelSig.peek() === channelId ? waitingCountSig.peek() : 0),
  };
  const needsWorkQ = (q: string): boolean => IS_WORKING_TOKEN_RE.test(q) || HAS_WORKING_TAG_RE.test(q);
  const needsWaitQ = (q: string): boolean => hasWaitingQueryToken(q) || HAS_WAITING_TAG_RE.test(q);

  return {
    box,
    command,
    qSig,
    shortcutsSig,
    unreadToggle,
    waitingCountSig: waitingCountSig as ReadonlySignal<number>,
    waitingChannelSig: waitingChannelSig as ReadonlySignal<string>,
    toggleWaiting,
    resetWaiting: (): void => setWaiting(0, uiShortcuts.waiting, ''),
    needsUnreadSig,
    hasFilterSig,
    setQuery,
    setFilterState,
    clearAll,
    setHasUnread(v: boolean): void {
      if (hasUnreadSig.peek() !== v) hasUnreadSig.value = v;
    },
    setActiveThreads(byThread: ReadonlyMap<string, unknown>): void {
      const prev = activeThreadsSig.peek();
      if (prev.size === byThread.size) {
        let same = true;
        for (const k of byThread.keys()) if (!prev.has(k)) { same = false; break; }
        if (same) return;
      }
      activeThreadsSig.value = byThread.size === 0 ? EMPTY_ID_SET : new Set(byThread.keys());
    },
    filterMessages(input: {
      readonly messages: readonly GraphMessage[];
      readonly graph: StoreGraphProjection;
      readonly wm: number | null;
      readonly selfId: string;
      readonly activeChannel: string;
      readonly unreadReplies?: ReadonlySignal<ReadonlyMap<string, number>>;
    }) {
      const q = qSig.value;
      const shortcuts = shortcutsSig.value;
      const hasFilter = q.trim().length > 0 || hasShortcut(shortcuts);
      const needUn = needsUnreadSig.value;
      const waitingByThread = needUn || shortcuts.waiting || needsWaitQ(q)
        ? readWaitingByThread(input.graph, input.selfId)
        : undefined;
      const unread = needUn ? collectUnreadSets(input, waitingByThread) : undefined;
      const workingIds = shortcuts.working || needsWorkQ(q) ? computeWorkingIds(input.messages, input.graph) : undefined;
      const filtered = filterChatMessages(input.messages, q, shortcuts, {
        repliesByRoot: input.graph.repliesByRoot,
        ...(unread ? { unreadIds: unread.unreadIds, mentionIds: unread.mentionIds } : {}),
        ...(workingIds ? { workingIds } : {}),
        ...(waitingByThread ? { waitingByThread } : {}),
        selfId: input.selfId,
      });
      return { q, shortcuts, hasFilter, filterKey: `${q}\0${serializeChatFilter(shortcuts)}`, filtered };
    },
    start(readSnapshot: (needUnread?: boolean) => {
      readonly messages: readonly GraphMessage[];
      readonly graph: StoreGraphProjection;
      readonly wm: number | null;
      readonly selfId: string;
      readonly activeChannel: string;
      readonly unreadReplies?: ReadonlySignal<ReadonlyMap<string, number>>;
    }): void {
      registerFeedPageSearch({
        wrap,
        signal: sig,
        filterActive: hasFilterSig,
        getFilter: () => qSig.peek(),
        applyFilter: (q) => {
          topbar.dismiss(q.trim().length > 0 || hasShortcut(shortcutsSig.peek()));
          navigateSwarm(doc, bus, ctx, { view: 'chat', q }, { replace: true });
        },
        clearFilter: () => { topbar.dismiss(false); clearAll(false); },
        onOpen: ensureGoals,
        readState: () => {
          const snap = readSnapshot(true);
          const waitingByThread = readWaitingByThread(snap.graph, snap.selfId);
          const { unreadIds, mentionIds } = collectUnreadSets(snap, waitingByThread);
          const workingIds = computeWorkingIds(snap.messages, snap.graph);
          const messages = filterChatMessages(snap.messages, qSig.value, shortcutsSig.value, {
            repliesByRoot: snap.graph.repliesByRoot, unreadIds, mentionIds, workingIds, waitingByThread, selfId: snap.selfId,
          });
          return { messages, selfId: snap.selfId, repliesByRoot: snap.graph.repliesByRoot, unreadIds, workingIds, waitingByThread };
        },
      });
      effect(() => {
        const inChat = inChatSig.value;
        const q = qSig.value;
        const sc = shortcutsSig.value;
        const rawF = serializeChatFilter(sc);
        const hasFilter = hasFilterSig.value;
        const hasUnread = hasUnreadSig.value;
        if (q !== lastRouteQ) {
          lastRouteQ = q;
          untrack(() => {
            if (box.value !== q && (!inChat || doc.activeElement !== box.inputElement)) box.value = q;
          });
        }
        if (rawF !== lastRouteFilter) {
          lastRouteFilter = rawF;
          uiShortcuts = parseChatFilter(rawF);
        }
        const show = topbar.sync({ inChat, hasFilter, hasUnread });
        const needFull = show || (inChat && (hasFilter || box.observed));
        if (!needFull && !(inChat && (opts.onWaitingSync || opts.trackWaiting))) {
          if (!inChat && authBlockedSig.value) setWaiting(0, false, '');
          else opts.onWaitingSync?.({ active: uiShortcuts.waiting, count: waitingCountSig.peek() });
          box.shortcuts = buildChatFilterShortcuts(uiShortcuts);
          return;
        }
        if (needFull || !opts.getWaitingByThread) ensureGoals();
        const snap = readSnapshot(needFull);
        const waitingByThread = readWaitingByThread(snap.graph, snap.selfId);
        const waiting = countViewerWaiting(snap.messages, waitingByThread);
        setWaiting(waiting, uiShortcuts.waiting, snap.activeChannel);
        if (!needFull) {
          box.shortcuts = buildChatFilterShortcuts(uiShortcuts, { waiting });
          return;
        }
        const { unreadCount, mentionCount } = collectUnreadSets(snap, waitingByThread);
        const workingSet = computeWorkingIds(snap.messages, snap.graph);
        let working = 0;
        for (const m of snap.messages) if (workingSet.has(m.id)) working++;
        box.shortcuts = buildChatFilterShortcuts(uiShortcuts, { unread: unreadCount, mentions: mentionCount, working, waiting });
      }, { signal: sig, owner: ctx.owner });
    },
  };
}
