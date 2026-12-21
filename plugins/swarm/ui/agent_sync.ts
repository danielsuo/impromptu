// Live plugin model-catalog refresh and optimistic actor-overlay reconciliation for `swarm.agents`.

import {effect, type ReadonlySignal, signal} from '@imp/core/reactive.js';
import type {EdgeRecord, JsonObject, NodeRecord, TableRowRecord} from '@imp/core/state.js';
import type {WidgetContext} from '@imp/core/widgets.js';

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
  hasFullEdges,
  queryTableSafe,
} from './bus.js';
import type {RolePoolsSnapshot} from './graph.js';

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
}): () => Promise<T> {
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
  return () => {
    if (opts.signal.aborted) return Promise.resolve(opts.getCurrent());
    if (inflight) {
      dirty = true;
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
}): () => Promise<ModelCatalogSnapshot> {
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
  const catalog = signal<ModelCatalogSnapshot>(EMPTY_MODEL_CATALOG);
  const rolePools = signal<RolePoolsSnapshot | null>(null);
  const rolePoolsLoaded = signal<boolean>(!autoLoadCatalog || !api.getRolePools);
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

  const clearOverlay = (): void => {
    pendingDeleteInStore.clear();
    if (localUpserts.peek().size > 0) localUpserts.value = new Map();
    if (localDeletes.peek().size > 0) localDeletes.value = new Map();
    poolEpoch++;
    if (rolePools.peek() !== null) rolePools.value = null;
    const initialPoolLoaded = !autoLoadCatalog || !api.getRolePools;
    if (rolePoolsLoaded.peek() !== initialPoolLoaded) rolePoolsLoaded.value = initialPoolLoaded;
  };

  // Watch live `plugins` and `models` tables plus per-row signals for in-place field updates,
  // since `queryTable` only marks a query dirty on insert/delete or filtered/ordered columns.
  const watchTableDigest = (tableName: string): (() => string) => {
    if (!autoLoadCatalog || typeof ctx.state.queryTable !== 'function') return () => '';
    try {
      const qSig = queryTableSafe(ctx.state, { kind: 'table', table: tableName }, sig);
      return () => {
        try {
          const rows: TableRowRecord[] = [];
          for (const item of qSig.value.items) {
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
        void refreshCatalog();
        if (api.getRolePools) void refreshRolePools();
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
            void refreshCatalog();
            if (api.getRolePools) void refreshRolePools();
          }
        }, readActiveView);
      }
      const readPluginsDigest = watchTableDigest('plugins');
      const readModelsDigest = watchTableDigest('models');
      let prevCatalogDigest: string | null = null;
      let prevSyncPhase: string | null = null;
      let prevStoreKey: string | null = null;
      let prevLastSeq: number | null = null;
      let prevAgentsView: boolean | null = null;
      let prevActorIdsDigest: string | null = null;

      effect(() => {
        const sync = ctx.state.sync?.value;
        const params = paramsSig.value;
        const paramStore = typeof params['store_id'] === 'string' ? params['store_id'].trim() : '';
        const storeKey = `${sync?.storeId ?? ''}\x01${paramStore || opts.getStoreId?.().trim() || ''}`;
        const phase = sync?.phase ?? 'live';
        const lastSeq = typeof sync?.lastSeq === 'number' ? sync.lastSeq : null;
        const storeSwitched = prevStoreKey !== null && storeKey !== prevStoreKey;
        const storeReset = !storeSwitched && prevLastSeq !== null && lastSeq !== null && lastSeq < prevLastSeq;
        const reconnected = prevSyncPhase !== null && prevSyncPhase !== 'live' && phase === 'live';
        const isAgentsView = readActiveView() === 'agents';
        const returnedToView = prevAgentsView === false && isAgentsView;
        prevStoreKey = storeKey;
        prevSyncPhase = phase;
        prevLastSeq = lastSeq;
        prevAgentsView = isAgentsView;

        if (storeSwitched || storeReset) clearOverlay();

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

        const digest = `${readPluginsDigest()}\x00${readModelsDigest()}`;
        const digestChanged = prevCatalogDigest !== null && digest !== prevCatalogDigest;
        prevCatalogDigest = digest;
        const actorIdsDigest = aq.items
          .map((n) => `${n.id}:${n.deleted ? 1 : 0}:${n.tags.includes('offline') ? 1 : 0}:${n.tags.includes('retired') ? 1 : 0}`)
          .sort()
          .join('\x01');
        const actorsChanged = prevActorIdsDigest !== null && actorIdsDigest !== prevActorIdsDigest;
        prevActorIdsDigest = actorIdsDigest;
        if (autoLoadCatalog && (digestChanged || reconnected || storeSwitched || storeReset || returnedToView)) {
          void refreshCatalog();
        }
        if (autoLoadCatalog && api.getRolePools
            && (reconnected || storeSwitched || storeReset || returnedToView
              || (actorsChanged && isAgentsView && rolePools.peek()?.enabled === true))) {
          void refreshRolePools();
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
export interface AgentsTopbarSyncOptions<S extends string> {
  readonly wrap: HTMLElement;
  readonly bar: HTMLElement;
  readonly pills: HTMLElement;
  readonly tools: HTMLElement;
  readonly addBtn: HTMLElement;
  readonly filterInput: HTMLElement & { value: string; readonly inputElement?: HTMLElement | null };
  readonly statusPills: ReadonlyArray<{ readonly id: S; readonly label: string }>;
  readonly signal: AbortSignal;
  readonly getQuery: () => string;
  readonly onAdd: () => void;
  readonly onStatusChange: (status: S) => void;
}

/** Syncs `swarm.agents` inline topbar actions/tabs when hosted inside `workbench.shell` (standalone stays unchanged). */
export function createAgentsTopbarSync<S extends string>(opts: AgentsTopbarSyncOptions<S>): {
  readonly syncDetail: () => void;
  readonly syncRoster: (
    q: string,
    status: S,
    counts: Readonly<Record<S, number>>,
  ) => void;
} {
  const { wrap, bar, pills, tools, addBtn, filterInput, statusPills, signal: sig } = opts;
  const filterOpen = signal(false);
  let filterTriggerEl: HTMLButtonElement | null = null;
  let lastSig = '';

  const focusFilter = (): void => {
    (filterInput.inputElement ?? filterInput).focus();
  };

  filterInput.addEventListener('keydown', (e: KeyboardEvent) => {
    if (e.key !== 'Escape' || wrap.dataset['inShell'] !== 'true') return;
    if (filterInput.value.trim().length > 0 || !filterOpen.peek()) return;
    e.stopPropagation();
    filterOpen.value = false;
    filterTriggerEl?.focus();
  }, { signal: sig });

  const onToggleFilter = (): void => {
    if (opts.getQuery().trim().length > 0) {
      filterOpen.value = true;
      focusFilter();
      return;
    }
    const next = !filterOpen.peek();
    filterOpen.value = next;
    if (next) {
      queueMicrotask(() => {
        if (!sig.aborted && !tools.hidden) focusFilter();
      });
    }
  };
  const onFilterTriggerChange = (el: HTMLButtonElement | null): void => {
    filterTriggerEl = el;
  };
  const onTabChange = (id: string): void => {
    const match = statusPills.find((p) => p.id === id);
    if (match) opts.onStatusChange(match.id);
  };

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
      dispatch('D', { view: 'agents', signal: sig, actions: [], tabs: null });
    },
    syncRoster(q, status, counts): void {
      const inShell = detectInShell();
      const wantFilterOpen = filterOpen.value;
      const hasQuery = q.trim().length > 0;
      const showFilter = !inShell || wantFilterOpen || hasQuery;
      addBtn.hidden = inShell;
      if (inShell) delete addBtn.dataset['action'];
      else addBtn.dataset['action'] = 'add-agent';
      pills.hidden = inShell;
      tools.hidden = !showFilter;
      bar.hidden = pills.hidden && tools.hidden;
      if (!inShell) return;
      const sigKey = `R:${showFilter ? 1 : 0}:${hasQuery ? 1 : 0}:${status}:${statusPills.map((p) => counts[p.id]).join(',')}`;
      dispatch(sigKey, {
        view: 'agents',
        signal: sig,
        actions: [
          {
            id: 'filter',
            icon: 'search',
            action: 'toggle-agent-filter',
            ariaLabel: 'Filter agents',
            title: 'Filter agents',
            pressed: showFilter,
            active: showFilter,
            indicator: hasQuery,
            onActivate: onToggleFilter,
            onTriggerChange: onFilterTriggerChange,
          },
          {
            id: 'add-agent',
            icon: 'plus',
            action: 'add-agent',
            ariaLabel: 'Add agent',
            title: 'Add agent',
            hasPopup: 'dialog',
            onActivate: opts.onAdd,
          },
        ],
        tabs: {
          ariaLabel: 'Filter by agent status',
          value: status,
          items: statusPills.map((p) => ({ id: p.id, label: p.label, count: String(counts[p.id]) })),
          onChange: onTabChange,
        },
      });
    },
  };
}
