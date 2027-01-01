// swarm.agents — Live attention-first agent roster + deep-linkable Agent Detail page + cross-links to Omni-Chat & Quota.

import type { ImpClient } from '@imp/core/host/client.js';
import { type CommandSpec, type JsonSchema } from '@imp/core/dispatch.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { computed, effect, signal, untrack } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory } from '@imp/core/widgets.js';
import { type AvatarStatus, defineAvatar } from '@imp/components/avatar.js';
import { defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import { type FilterBoxChangeDetail, type FilterBoxQueryDetail, type ImpFilterBox, defineFilterBox } from '@imp/components/filter_box.js';
import { type IconName, defineIcon } from '@imp/components/icon.js';
import { type ImpList, type ListActivateDetail, type ListSelectDetail, defineList } from '@imp/components/list.js';
import { defineRow } from '@imp/components/row.js';
import type { ImpSelect } from '@imp/components/select.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import { type ToastOptions, showToast } from '@imp/components/toast.js';
import {
  type AgentActiveThread,
  type AgentState,
  type AgentStatusFilter,
  type ClassifiedAgent,
  type ClassifyAgentOptions,
  isGenericHumanHandle,
  normalizeUserHandle,
  projectStoreGraph,
  resolveViewerHandle,
} from './graph.js';
import {
  SWARM_AGENTS_KIND,
  SWARM_AGENTS_MANIFEST,
  SWARM_AGENTS_PARAMS_SCHEMA,
} from './mention_mask.js';
import {
  ROLE_POOL_KEY_PREFIX,
  classifyAgentsMood,
  compareRosterRows,
  projectAgents,
  projectRolePoolRows,
  resolveAgentActiveThread,
  resolveAgentFilterQuery,
} from './mood.js';
import {
  type AgentDeletePayload,
  type AgentMutationPayload,
  type AgentsApiClient,
  type ModelCatalogSnapshot,
  type RolePoolMutationPayload,
  catalogDigest,
  commitInlineModelChange,
  createAgentCrudController,
  createHttpAgentsApi,
  syncRowModelControls,
} from './agent_crud.js';
import {
  applyLifecycleToRows,
  collectLiveAgentIds,
  createAgentLifecycleController,
  decorateDetailForLifecycle,
  projectResumableWorkerRows,
  resolveRosterLifecycle,
} from './agent_lifecycle.js';
import { createDelayedLoader } from './channel_mute.js';
import { actorNodeKey, collectAgentDetailEdges, createAgentsSyncController, createAgentsTopbarSync, filterAgentsWithTags as filterAgents } from './agent_sync.js';
import { type ProfileResolveContext, collectProfileContext } from './tokens.js';
import {
  type AgentNavTarget,
  cleanPreviewText,
  createAgentDetailView,
  normalizeAgentKey,
  projectAgentDetail,
  stripAgentId,
} from './agent_detail.js';
import { bindRosterRowActions, openAgentNavTarget } from './agent_detail_rows.js';
import {
  attachAgentDetailPrefetch,
  createAgentDetailCache,
  createAgentDetailDockController,
  readAgentPrefetchRoute,
  resolveAgentsRosterState,
  resolveSelectedAgentNodeId,
  scheduleRosterFocusRestore,
  syncAgentsStateCard,
  syncRosterSelection,
} from './agent_pane.js';
import { lookupHydratedNode, resolveHistoryStoreId } from './history.js';
import {
  ACTOR_LEASE_QUERY_LIMIT,
  type AgentRowHandle,
  type AgentTaskWork,
  applyPoolDataset,
  createAgentRow,
  indexAgentTasks,
  mergeLeaseActorNodes,
  mergeRolePoolMutation,
  parsePoolDetailKey,
  patchAgentRow,
  projectHumanDetail,
  resolveAgentTaskWork,
  resolveRosterRow,
} from './role_pool.js';
import {
  acquireSwarmBus,
  collectGraphEdges,
  lazyQueryNodes,
  makeIconEl,
  navigateSwarm,
  observeParams,
  queryActors,
  queryNodes,
  readRouteParam,
} from './message_body.js';

export { SWARM_AGENTS_KIND, SWARM_AGENTS_MANIFEST, SWARM_AGENTS_PARAMS_SCHEMA };
let agentsFilterSeq = 0;

const VALID_STATUS = new Set<string>(['all', 'attention', 'working', 'idle', 'offline']);
function parseStatusFilter(raw: string): AgentStatusFilter {
  const clean = raw.trim().toLowerCase();
  return VALID_STATUS.has(clean) ? (clean as AgentStatusFilter) : 'all';
}

const AVATAR_STATUS: Readonly<Record<AgentState, AvatarStatus>> = {
  error: 'busy', throttled: 'busy', blocked: 'busy', stale: 'idle',
  working: 'online', idle: 'idle', offline: 'offline',
};

interface RosterToken {
  readonly nodeId: string;
}

interface RosterEntry {
  readonly token: RosterToken;
  row: ClassifiedAgent;
  taskWork: AgentTaskWork | null;
  activeThread: AgentActiveThread | null;
  handle: AgentRowHandle | null;
  modelSel?: ImpSelect;
  modelDis?: boolean;
  quotaBtn?: ImpButton;
}

export interface SwarmAgentsMountOptions extends ClassifyAgentOptions {
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly getEdges?: () => readonly EdgeRecord[];
  readonly getViewerUserName?: () => string;
  readonly client?: ImpClient;
  readonly api?: AgentsApiClient;
  readonly getStoreId?: () => string;
  readonly loadCatalog?: boolean;
}

export function createSwarmAgentsFactory(mountOpts: SwarmAgentsMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineFilterBox(); defineList(); defineRow();
    defineAvatar(); defineBadge(); defineButton(); defineIcon();
    defineStateCard();

    const doc = root.ownerDocument;
    const win = doc.defaultView;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const paramsSig = observeParams(ctx);
    // Keep the shared swarm route aligned with Workbench-managed params (e.g. goBack / in-memory URL driver).
    const unsubRouteSync = ctx.params.subscribe((next) => {
      if (typeof next['view'] !== 'string') return;
      const nextAgent = typeof next['agent'] === 'string' ? next['agent'] : '';
      const nextFocus = typeof next['focus'] === 'string' ? next['focus'] : '';
      const nextStatus = typeof next['status'] === 'string' ? (next['status'] || 'all') : 'all';
      const nextQ = typeof next['q'] === 'string' ? next['q'] : '';
      const nextFilter = typeof next['filter'] === 'string' ? next['filter'] : '';
      const cur = bus.route.peek();
      if (cur.view !== next['view'] || cur.agent !== nextAgent || cur.focus !== nextFocus
          || cur.status !== nextStatus || cur.q !== nextQ || cur.filter !== nextFilter) {
        bus.route.value = {
          ...cur,
          view: next['view'],
          agent: nextAgent,
          focus: nextFocus,
          status: nextStatus,
          q: nextQ,
          filter: nextFilter,
        };
      }
    });
    sig.addEventListener('abort', unsubRouteSync, { once: true });

    const readNow = (): number => {
      const p = paramsSig.peek()['now'];
      return typeof p === 'number' && Number.isFinite(p) ? p : (mountOpts.now ?? Date.now)();
    };
    const nowSig = signal<number>(readNow());
    const tickMs = mountOpts.tickMs ?? 15_000;
    if (tickMs > 0 && win) {
      const iv = win.setInterval(() => {
        if (
          doc.visibilityState === 'hidden'
          || (typeof root.closest === 'function' && root.closest('[hidden],[data-pane-inactive="true"]'))
        ) return;
        nowSig.value = readNow();
      }, tickMs);
      sig.addEventListener('abort', () => win.clearInterval(iv), { once: true });
    }

    const isMobile = signal<boolean>((win?.innerWidth ?? 1280) < 768);
    const coarseMql = typeof win?.matchMedia === 'function'
      ? win.matchMedia('(any-pointer: coarse), (pointer: coarse)')
      : null;
    const isCoarse = signal<boolean>(Boolean(coarseMql?.matches));
    coarseMql?.addEventListener?.('change', (e) => { isCoarse.value = e.matches; }, { signal: sig });

    const getStoreId = (): string =>
      resolveHistoryStoreId(mountOpts.getStoreId, paramsSig.peek()) || ctx.state.sync?.peek().storeId?.trim() || '';
    const selfIdSig = computed(() => {
      const s = paramsSig.value['selfId'];
      return resolveViewerHandle(typeof s === 'string' && s.trim() ? s : mountOpts.getViewerUserName?.());
    });
    const syncPhaseSig = computed(() => ctx.state.sync?.value.phase ?? 'live');
    const actOffSig = computed(() => {
      const s = ctx.state.sync?.value as { phase?: string; authRequired?: boolean } | undefined;
      return s?.phase === 'offline' || s?.phase === 'reconnecting' || s?.authRequired === true;
    });
    const offlineNowSig = computed<number | null>(() => {
      const s = ctx.state.sync?.value;
      return s?.phase === 'offline' && typeof s.lastSyncedAt === 'number' && Number.isFinite(s.lastSyncedAt)
        ? s.lastSyncedAt
        : null;
    });
    const isOffline = (): boolean => actOffSig.peek();
    const api = mountOpts.api ?? createHttpAgentsApi({
      ...(mountOpts.client ? { client: mountOpts.client } : {}),
      getStoreId,
      isOffline,
    });
    const autoLoadCatalog = mountOpts.loadCatalog !== false;
    const syncCtrl = createAgentsSyncController({
      ctx,
      doc,
      api,
      autoLoadCatalog,
      ...(mountOpts.getStoreId ? { getStoreId: mountOpts.getStoreId } : {}),
      onCatalog: (next) => crud.syncCatalog(next),
    });
    const catalogSig = syncCtrl.catalog;
    const refreshCatalog = syncCtrl.refreshCatalog;
    const refreshRolePools = syncCtrl.refreshRolePools;

    const wrap = doc.createElement('section');
    wrap.className = 'swarm-agents';
    wrap.dataset['surface'] = SWARM_AGENTS_KIND;
    wrap.setAttribute('aria-label', 'Agents');

    // Search filter bar: hidden backing state in workbench.shell (page-scoped omnibox owns the UI),
    // always visible with inline Add agent button when mounted standalone.
    const bar = doc.createElement('div');
    bar.className = 'swarm-agents-bar';

    const filterBox = doc.createElement('imp-filter-box') as ImpFilterBox;
    filterBox.id = `swarm-agents-filter-${++agentsFilterSeq}`;
    filterBox.className = 'swarm-agents-search';
    filterBox.size = 'sm';
    filterBox.placeholder = 'Filter @agent, status:, role:, model:';
    filterBox.setAttribute('aria-label', 'Filter agents');

    const addBtn = doc.createElement('imp-button') as ImpButton;
    addBtn.type = 'button';
    addBtn.variant = 'primary';
    addBtn.size = 'sm';
    addBtn.iconOnly = true;
    addBtn.dataset['action'] = 'add-agent';
    addBtn.setAttribute('aria-label', 'New agent');
    addBtn.setAttribute('aria-haspopup', 'dialog');
    addBtn.title = 'New agent';
    addBtn.appendChild(makeIconEl(doc, 'plus'));

    const tools = doc.createElement('div');
    tools.className = 'swarm-agents-tools';
    tools.append(filterBox, addBtn);

    const spacePillsBar = doc.createElement('div');
    spacePillsBar.className = 'swarm-agents-space-pills';
    spacePillsBar.dataset['part'] = 'space-pills';
    spacePillsBar.hidden = true;
    spacePillsBar.style.display = 'none';
    spacePillsBar.style.flexWrap = 'wrap';
    spacePillsBar.style.gap = '6px';
    spacePillsBar.style.paddingInline = 'var(--imp-space-4)';
    spacePillsBar.style.paddingTop = '4px';

    const degradedSlot = doc.createElement('div');
    degradedSlot.hidden = true;

    bar.append(tools, spacePillsBar, degradedSlot);

    // Honest <imp-state-card> empty/offline states (hidden while initial snapshot hydrates).
    const stateCard = doc.createElement('imp-state-card') as ImpStateCard;
    stateCard.className = 'swarm-agents-state';
    stateCard.hidden = true;
    const clearBtn = doc.createElement('imp-button') as ImpButton;
    clearBtn.variant = 'secondary';
    clearBtn.size = 'sm';
    clearBtn.dataset['action'] = 'clear-filters';
    clearBtn.textContent = 'Clear filter';
    clearBtn.hidden = true;

    let lastRosterFocus: HTMLElement | null = null;
    let lastOpenedAgentId = '';
    let pendingDetailFocus = false;
    let pendingRosterFocus = false;

    const currentDetailKey = (): string => {
      const params = paramsSig.peek();
      const route = bus.route.peek();
      const humanRaw = readRouteParam(params, route, 'human', '').trim();
      if (humanRaw) return `human:${normalizeUserHandle(humanRaw) || humanRaw.toLowerCase()}`;
      const activeView = readRouteParam(params, route, 'view', 'agents');
      const raw = readRouteParam(params, route, 'agent', '')
        || (activeView === 'agents' ? readRouteParam(params, route, 'focus', '') : '');
      return normalizeAgentKey(raw) || stripAgentId(raw).toLowerCase();
    };

    // Editing or clearing the search input folds any deep-linked `?status=` filter into `q` (or clears both).
    const setQueryFilter = (next: string): void => {
      navigateSwarm(doc, bus, ctx, { view: 'agents', status: 'all', q: next }, { replace: true });
    };
    const openModelQuota = (model: string): void => {
      const slug = model.trim();
      if (!slug) return;
      // Push history entry so Back returns to Agents with filter intact.
      navigateSwarm(doc, bus, ctx, { view: 'quota', tab: 'models', q: slug, agent: '', human: '' });
    };
    const openDetailTarget = (target: AgentNavTarget): void => {
      openAgentNavTarget(doc, bus, ctx, target, { onOpenAgent: openAgentDetail, onOpenHuman: openHumanDetail });
    };
    const jumpToAgentChat = (agent: ClassifiedAgent): void => {
      const target = rowEntries.get(agent.nodeId)?.activeThread?.target;
      if (target) {
        openDetailTarget(target);
      } else if (agent.activeThreadId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', thread: agent.activeThreadId, agent: '', human: '', q: '' });
      } else if (agent.activeMessageId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', focus: agent.activeMessageId, agent: '', human: '', q: '' });
      } else {
        navigateSwarm(doc, bus, ctx, { view: 'chat', agent: '', human: '', q: `@${agent.id}` });
      }
    };
    const mentionAgent = (agentId: string): void => {
      const id = stripAgentId(agentId);
      if (!id) return;
      const text = `@${id} `;
      bus.mentionDraft.value = { text, seq: (bus.mentionDraft.peek()?.seq ?? 0) + 1 };
      doc.dispatchEvent(new CustomEvent('swarm:insert-mention', { detail: { agentId: id, text } }));
      void ctx.dispatch('workbench.omnibox.insert', { mention: id }).then((r) => {
        if (!r.ok && r.code === 'E_NOT_FOUND') {
          void ctx.dispatch('workbench.omnibox.focus').then((r2) => {
            if (!r2.ok && r2.code === 'E_NOT_FOUND') void ctx.dispatch('omnibox.focus');
          });
        }
      });
    };
    const openAgentDetail = (agentId: string): void => {
      const id = stripAgentId(agentId);
      if (!id) return;
      const nextKey = normalizeAgentKey(id) || id.toLowerCase();
      if (nextKey === currentDetailKey()) return;
      const seed = findAgentById(id);
      if (seed) detailCache.seedRow(seed, rowEntries.get(seed.nodeId)?.activeThread ?? undefined);
      const ae = doc.activeElement;
      lastRosterFocus = ae instanceof HTMLElement && wrap.contains(ae) && !detailView.element.contains(ae) ? ae : null;
      lastOpenedAgentId = id;
      pendingDetailFocus = true;
      pendingRosterFocus = false;
      navigateSwarm(doc, bus, ctx, { view: 'agents', agent: id, human: '', focus: '' });
    };
    const openHumanDetail = (human: string): void => {
      const id = normalizeUserHandle(human);
      if (!id || `human:${id}` === currentDetailKey()) return;
      pendingDetailFocus = true;
      pendingRosterFocus = false;
      navigateSwarm(doc, bus, ctx, { view: 'agents', agent: '', human: id, focus: '' });
    };
    const closeAgentDetail = (): void => {
      if (readRouteParam(paramsSig.peek(), bus.route.peek(), 'human', '').trim()) {
        void ctx.dispatch('workbench.nav.back').then((r) => {
          if (!r.ok && r.code === 'E_NOT_FOUND') {
            navigateSwarm(doc, bus, ctx, { view: 'chat', agent: '', human: '', focus: '' });
          }
        });
        return;
      }
      pendingRosterFocus = true;
      navigateSwarm(doc, bus, ctx, { view: 'agents', agent: '', human: '', focus: '' });
    };

    filterBox.addEventListener('imp-input', (e: Event) => {
      const d = (e as CustomEvent<FilterBoxQueryDetail>).detail;
      setQueryFilter(typeof d?.value === 'string' ? d.value : filterBox.value);
    }, { signal: sig });
    filterBox.addEventListener('imp-change', (e: Event) => {
      const d = (e as CustomEvent<FilterBoxChangeDetail>).detail;
      const val = typeof d?.value === 'string' ? d.value : filterBox.value;
      const vm = viewModel.peek();
      if (val !== vm.q || (val === '' && vm.status !== 'all')) setQueryFilter(val);
    }, { signal: sig });
    clearBtn.addEventListener('click', () => {
      filterBox.value = '';
      navigateSwarm(doc, bus, ctx, { view: 'agents', status: 'all', q: '' }, { replace: true });
    }, { signal: sig });

    const findRawActorNode = (agentId: string): NodeRecord | null => {
      const key = actorNodeKey(agentId);
      if (!key) return null;
      return viewModel.peek().actorNodes.find((n) => actorNodeKey(n.id) === key) ?? null;
    };
    const findAgentById = (agentId: string): ClassifiedAgent | null => {
      const vm = viewModel.peek();
      return resolveRosterRow(agentId, vm.rosterAgents, vm.poolRows, actorNodeKey);
    };
    const applyPoolUpdate = (payload: RolePoolMutationPayload, emit?: (o: ToastOptions) => void): void => {
      const next = mergeRolePoolMutation(syncCtrl.rolePools.peek(), payload);
      if (next) syncCtrl.recordRolePools(next);
      const o: ToastOptions = {
        tone: 'ok',
        message: `Updated default model for @${payload.role} to ${payload.model}`,
      };
      if (emit) emit(o); else showToast({ ...o, document: doc });
    };
    const applyUpsert = (payload: AgentMutationPayload, mode: 'create' | 'edit' | 'model', emit?: (o: ToastOptions) => void): void => {
      syncCtrl.recordUpsert(payload, mode, findRawActorNode(payload.agent.id || ''), actorsQuery.peek().items);
      const label = stripAgentId(payload.agent.id || '');
      const msg = mode === 'create'
        ? `Created @${label}`
        : (mode === 'model' ? `Updated model for @${label}` : `Saved @${label}`);
      const o: ToastOptions = {
        tone: payload.warning ? 'warn' : 'ok',
        message: payload.warning ? `${msg} — ${payload.warning}` : msg,
      };
      if (emit) emit(o); else showToast({ ...o, document: doc });
    };
    const applyDelete = (agentId: string, prevVersion: number, result?: AgentDeletePayload): void => {
      const poolRole = parsePoolDetailKey(agentId);
      if (poolRole) {
        const wasOpen = viewModel.peek().detail?.key === `${ROLE_POOL_KEY_PREFIX}${poolRole}`;
        const cur = syncCtrl.rolePools.peek();
        const next = result?.snapshot ?? (cur ? { ...cur, pools: cur.pools.filter((p) => p.role !== poolRole) } : null);
        if (next) syncCtrl.recordRolePools(next);
        if (wasOpen) closeAgentDetail();
        showToast({ document: doc, tone: 'ok', message: `Deleted @${poolRole} pool` });
        return;
      }
      syncCtrl.recordDelete(agentId, prevVersion, actorsQuery.peek().items);
      const curKey = currentDetailKey();
      if (curKey && curKey === (normalizeAgentKey(agentId) || stripAgentId(agentId).toLowerCase())) {
        closeAgentDetail();
      }
      showToast({ document: doc, tone: 'ok', message: `Deleted @${stripAgentId(agentId)}` });
    };

    const lifecycle = createAgentLifecycleController(doc, sig, {
      api,
      isOffline,
      now: () => viewModel.peek().nowMs,
      onSettled: (data) => {
        if (data.snapshot) syncCtrl.recordRolePools(data.snapshot);
        else if (autoLoadCatalog && api.getRolePools) void refreshRolePools();
      },
    });

    const crud = createAgentCrudController(doc, sig, {
      api,
      isOffline,
      getCatalog: () => catalogSig.peek(),
      refreshCatalog,
      getExistingIds: () => viewModel.peek().all.map((a) => a.id),
      getStoreId: () => getStoreId() || ctx.state.sync?.peek().storeId || '',
      onUpserted: applyUpsert,
      onPoolUpdated: applyPoolUpdate,
      onDeleted: applyDelete,
      onInspect: openAgentDetail,
      onMention: mentionAgent,
      onOpenQuota: openModelQuota,
      onOpenProviders: () => {
        const applyLocal = (): void => {
          const win = doc.defaultView;
          if (!win) return;
          try {
            const url = new URL(win.location.href);
            url.searchParams.set('view', 'settings');
            url.searchParams.set('section', 'providers');
            for (const k of ['agent', 'human', 'focus']) url.searchParams.delete(k);
            win.history.pushState(win.history.state, '', `${url.pathname}${url.search}${url.hash}`);
          } catch { /* opaque/non-history environment */ }
        };
        const args = { view: 'settings', section: 'providers', agent: '', human: '', focus: '' };
        let p: Promise<Awaited<ReturnType<typeof ctx.dispatch>>>;
        try { p = Promise.resolve(untrack(() => ctx.dispatch('workbench.navigate', args))); }
        catch (err) { p = Promise.reject(err); }
        void p.then((res) => { if (!res || (!res.ok && res.code === 'E_NOT_FOUND')) applyLocal(); }).catch(applyLocal);
        if (doc.defaultView) doc.dispatchEvent(new CustomEvent('imp-navigate', { bubbles: true, detail: args }));
      },
      getLifecycleMenuItems: (agent) =>
        lifecycle.menuItems(resolveRosterLifecycle(agent.isPool ? agent.nodeId : agent.id, viewModel.peek())),
    });
    const [formDlg, delDlg, rowMenu] = crud.elements;
    const overlays: HTMLElement[] = rowMenu ? [rowMenu] : [];
    let dlgsMounted = false;
    const ensureOverlays = (): void => {
      if (dlgsMounted) return;
      dlgsMounted = true;
      const extra = [formDlg, delDlg, ...lifecycle.elements].filter((x): x is HTMLElement => Boolean(x));
      overlays.push(...extra);
      dockCtl.visibleHost().append(...extra);
    };
    const openCreate = (): void => { ensureOverlays(); crud.openCreate(); };
    addBtn.addEventListener('imp-action', openCreate, { signal: sig });

    const mkIconBtn = (action: string, agentId: string, icon: IconName, label: string): ImpButton => {
      const b = doc.createElement('imp-button') as ImpButton;
      b.variant = 'ghost';
      b.size = 'sm';
      b.iconOnly = true;
      b.dataset['action'] = action;
      b.dataset['agentId'] = agentId;
      b.setAttribute('aria-label', label);
      b.title = label;
      b.appendChild(makeIconEl(doc, icon));
      return b;
    };

    const makeMenuBtn = (entry: RosterEntry): ImpButton => {
      const init = entry.row;
      const b = mkIconBtn('agent-menu', init.id, 'more-horizontal', `Actions for @${init.id}`);
      applyPoolDataset(b, init);
      b.setAttribute('aria-haspopup', 'menu');
      b.setAttribute('aria-expanded', 'false');
      return b;
    };

    const mkQuotaBtn = (id: string, lbl: string): ImpButton => mkIconBtn('open-model-quota', id, 'gauge', lbl);
    const rowEntries = new Map<string, RosterEntry>();
    let lastOrderSig = '';
    let latestProfileCtx: ProfileResolveContext | undefined;
    const getProfileContext = (): ProfileResolveContext | undefined => latestProfileCtx;
    const mkCatKey = (c: ModelCatalogSnapshot): string => `${catalogDigest(c)}|${isOffline() ? 1 : 0}`;
    const syncEntryRow = (entry: RosterEntry, interactive: boolean, cat: ModelCatalogSnapshot, catKey: string): void => {
      if (!entry.handle) return;
      patchAgentRow(entry.handle, entry.row, {
        avatarStatus: AVATAR_STATUS,
        interactive: interactive && (!entry.row.isEphemeral || entry.row.state !== 'offline' || entry.row.version > 0),
        catalogKey: catKey,
        taskWork: entry.taskWork,
        activeThread: entry.activeThread,
        signal: sig,
        onOpenAgent: openAgentDetail,
        onOpenHuman: openHumanDetail,
        getProfileContext,
        buildModelControls: (r) => syncRowModelControls(doc, entry, r, cat, api, isOffline(), mkQuotaBtn),
        onDeferredModelSync: () => {
          const curCat = catalogSig.peek();
          syncEntryRow(entry, !isMobile.peek() && !isCoarse.peek(), curCat, mkCatKey(curCat));
        },
      });
    };

    const rosterList = doc.createElement('imp-list') as ImpList<RosterToken>;
    rosterList.className = 'swarm-agents-list';
    rosterList.selection = 'single';
    rosterList.estimateSize = 56;
    rosterList.setAttribute('aria-label', 'Agents');
    rosterList.itemKey = (token) => token.nodeId;
    rosterList.renderItem = (token, _idx, st) => {
      const entry = rowEntries.get(token.nodeId);
      if (!entry) return doc.createElement('imp-row');
      entry.handle ??= createAgentRow(doc, sig, makeMenuBtn(entry));
      const cat = catalogSig.peek();
      syncEntryRow(entry, !isMobile.peek() && !isCoarse.peek(), cat, mkCatKey(cat));
      entry.handle.el.selected = st.selected;
      if (multiSpaceMod) {
        const sid = (findRawActorNode(token.nodeId) as { readonly storeId?: string } | null)?.storeId;
        const meta = (sid ? multiActorMeta.get(`${sid}\0${token.nodeId}`) : undefined) ?? multiActorUnique.get(token.nodeId) ?? undefined;
        multiSpaceMod.attachSpaceBadgeToRow(doc, entry.handle.el, {
          ...(meta ?? {}),
          activeSpaceId: activeSpaceIdSig.peek(),
        });
      }
      return entry.handle.el;
    };
    const rowFor = (k: string) => {
      const e = rowEntries.get(k);
      return e ? (findAgentById(e.token.nodeId) ?? e.row) : undefined;
    };
    bindRosterRowActions(rosterList, sig, {
      onMenu: (k, btn) => {
        const cur = rowFor(k);
        if (cur) { ensureOverlays(); crud.openRowMenu(btn, cur, cur.isPool ? null : findRawActorNode(cur.id)); }
      },
      onQuota: openModelQuota,
      onJumpChat: (k) => { const cur = rowFor(k); if (cur) jumpToAgentChat(cur); },
      onModelChange: (k, sel, ev) => {
        const e = rowEntries.get(k);
        const cur = rowFor(k);
        if (e && cur) commitInlineModelChange(sel as ImpSelect, ev, sig, cur, api, cur.model, Boolean(e.modelDis), (d, s) => applyUpsert(d, 'model', s), applyPoolUpdate);
      },
    });

    const detailView = createAgentDetailView(doc, sig, {
      onBack: closeAgentDetail,
      onMessage: mentionAgent,
      onOpenModel: openModelQuota,
      onOpenTarget: openDetailTarget,
      onOpenSettings: () => { navigateSwarm(doc, bus, ctx, { view: 'settings', agent: '', human: '', focus: '' }); },
      onOpenAgent: openAgentDetail,
      onOpenHuman: openHumanDetail,
      getProfileContext,
      onChangeModel: (agentId) => {
        const a = findAgentById(agentId);
        if (a && (!a.isPool || a.poolModelEditable !== false)) {
          crud.openModel(a, a.isPool ? null : findRawActorNode(a.id));
        }
      },
      onEdit: (agentId) => {
        const a = findAgentById(agentId);
        if (a && !a.isPool) crud.openEdit(a, findRawActorNode(agentId));
      },
      onDelete: (agentId) => {
        const a = findAgentById(agentId);
        if (a && (!a.isPool || a.poolWritable !== false)) {
          crud.openDelete(a, a.isPool ? null : findRawActorNode(agentId));
        }
      },
    });

    const detailLifecycleCtl = lifecycle.attachDetail(detailView.element);

    const loader = createDelayedLoader(doc, 5, false, sig, wrap);
    const detailCache = createAgentDetailCache({
      ctx,
      getStoreId: () => resolveHistoryStoreId(mountOpts.getStoreId, paramsSig.value),
      getViewer: () => selfIdSig.value,
      onWipe: () => {
        rowEntries.clear();
        lastOrderSig = '';
        rosterList.items = [];
        detailView.reset();
      },
    });
    wrap.append(bar, loader.el, stateCard, rosterList, detailView.element, ...overlays);
    root.replaceChildren(wrap);
    const dockCtl = createAgentDetailDockController({
      doc, wrap, detailEl: detailView.element, overlays, signal: sig, onClose: closeAgentDetail,
    });

    const checkPaneVisibility = (): void => syncCtrl.checkPaneVisibility(root, dockCtl.visibleHost());
    const onResize = (): void => {
      isMobile.value = (win?.innerWidth || 1280) < 768;
      if (coarseMql) isCoarse.value = coarseMql.matches;
      checkPaneVisibility();
    };
    win?.addEventListener('resize', onResize, { passive: true, signal: sig });
    doc.addEventListener('visibilitychange', checkPaneVisibility, { signal: sig });
    if (typeof ResizeObserver === 'function') {
      const ro = new ResizeObserver(() => {
        if (!sig.aborted) checkPaneVisibility();
      });
      ro.observe(wrap);
      sig.addEventListener('abort', () => ro.disconnect(), { once: true });
    } else {
      queueMicrotask(checkPaneVisibility);
    }

    rosterList.addEventListener('imp-select', (e: Event) => {
      const d = (e as CustomEvent<ListSelectDetail<RosterToken>>).detail;
      const id = d.key ?? d.selectedKeys[0];
      if (id) openAgentDetail(id);
    }, { signal: sig });
    rosterList.addEventListener('imp-activate', (e: Event) => {
      const d = (e as CustomEvent<ListActivateDetail<RosterToken>>).detail;
      if (d.key) openAgentDetail(d.key);
    }, { signal: sig });

    const actorsQuery = queryActors(ctx.state, sig);
    // Keep `queryActors` untouched so boot actor/agent reads stay deduplicated; watch
    // bounded `lease` nodes here so `imp agent` peers holding `lease:actor:*` populate.
    const leaseQuery = queryNodes(ctx.state, ['lease'], sig, undefined, { limit: ACTOR_LEASE_QUERY_LIMIT });
    type AgentsMultiMod = typeof import('./multi_space.js');
    type AgentsMultiSnap = import('./multi_space.js').MultiSpaceSwarmSnapshot;
    type AgentsMultiMeta = import('./multi_space.js').MultiSpaceMessageMeta;
    let multiSpaceMod: AgentsMultiMod | null = null;
    let multiSpaceModP: Promise<AgentsMultiMod> | null = null;
    const multiSnapSig = signal<AgentsMultiSnap | null>(null);
    const multiActorMeta = new Map<string, AgentsMultiMeta>();
    const multiActorUnique = new Map<string, AgentsMultiMeta | null>();
    const multiActorCache = new Map<string, readonly import('@imp/core/state.js').NodeRecord[]>();
    const activeSpaceIdSig = computed(() => {
      const st = ctx.state as { readonly activeSpaceId?: { readonly value: string } };
      const raw = st.activeSpaceId?.value ?? paramsSig.value['store'];
      if (typeof raw !== 'string') return '';
      const s = raw.trim().toLowerCase();
      return !s || s === 'all' ? '' : s;
    });
    const loadAgentsMultiSpace = (): Promise<AgentsMultiMod> => multiSpaceMod
      ? Promise.resolve(multiSpaceMod)
      : (multiSpaceModP ?? (multiSpaceModP = import('./multi_space.js').then((m) => (multiSpaceMod = m), (e) => { multiSpaceModP = null; throw e; })));
    const refreshAgentsMultiSpace = (): void => {
      if (sig.aborted) return;
      const stSpaces = (ctx.state as { readonly spaces?: { readonly value: readonly unknown[] } }).spaces?.value;
      const gCfg = (globalThis as { readonly __impDirectStoreConfig?: { readonly stores?: readonly unknown[] } }).__impDirectStoreConfig;
      const hasMulti = (Array.isArray(stSpaces) && stSpaces.length >= 2)
        || (Array.isArray(gCfg?.stores) && gCfg.stores.length >= 2)
        || activeSpaceIdSig.peek().length > 0;
      if (!hasMulti || !mountOpts.client) return;
      const client = mountOpts.client;
      void loadAgentsMultiSpace().then(async (m) => {
        if (sig.aborted) return;
        const spaces = await m.discoverMultiSpaces({ client, stateSpaces: stSpaces ?? null, signal: sig });
        if (sig.aborted || spaces.length < 2) {
          multiSnapSig.value = null;
          spacePillsBar.hidden = true;
          spacePillsBar.style.display = 'none';
          degradedSlot.hidden = true;
          return;
        }
        // Fetch across all attached spaces so All-spaces summary pills show accurate counts.
        const snap = await m.fetchMultiSpaceSwarmData({
          client,
          spaces,
          activeSpaceId: '',
          cachedByStore: multiActorCache,
          onRevokeStore: (sid) => { multiActorCache.delete(sid); },
          signal: sig,
        });
        if (sig.aborted) return;
        const liveByStore = new Map<string, import('@imp/core/state.js').NodeRecord[]>();
        for (const n of snap.nodes) {
          if (n.cached) continue;
          let b = liveByStore.get(n.storeId);
          if (!b) { b = []; liveByStore.set(n.storeId, b); }
          b.push(n);
        }
        for (const [sid, list] of liveByStore) multiActorCache.set(sid, list);
        multiActorMeta.clear();
        multiActorUnique.clear();
        for (const a of snap.actors) {
          const meta: AgentsMultiMeta = {
            storeId: a.storeId,
            storeLabel: a.storeLabel,
            isShared: a.isShared,
            ...(a.storeUid ? { storeUid: a.storeUid } : {}),
            ...(a.cached ? { cached: true } : {}),
          };
          multiActorMeta.set(`${a.storeId}\0${a.id}`, meta);
          if (!multiActorUnique.has(a.id)) multiActorUnique.set(a.id, meta);
          else if (multiActorUnique.get(a.id)?.storeId !== a.storeId) multiActorUnique.set(a.id, null);
        }
        multiSnapSig.value = snap;
        const deg = m.renderDegradedSpacesBar(doc, snap.degradedStores);
        degradedSlot.replaceChildren(...(deg ? [deg] : []));
        degradedSlot.hidden = !deg;
      }, () => undefined);
    };
    effect(() => {
      void activeSpaceIdSig.value;
      void (ctx.state as { readonly spaces?: { readonly value: readonly unknown[] } }).spaces?.value;
      refreshAgentsMultiSpace();
    }, { signal: sig, owner: ctx.owner });
    const recentOrder = { field: 'updated_at' as const, dir: 'desc' as const };
    const live = Boolean(mountOpts.client && bus.liveStreamActive.peek());
    const msgLazy = live
      ? lazyQueryNodes(ctx.state, ['message'], sig, undefined, { limit: 25, orderBy: recentOrder, fallback: bus.liveMessages })
      : null;
    const msgQuery = msgLazy ? msgLazy.query : queryNodes(ctx.state, ['message'], sig, undefined, { limit: 25, orderBy: recentOrder });
    const taskQuery = queryNodes(ctx.state, undefined, sig, ['task', 'review'], {
      limit: 50,
      orderBy: recentOrder,
      omitBody: ['acceptance', 'description', 'file_scopes'],
    });
    const goalLazy = lazyQueryNodes(ctx.state, undefined, sig, ['goal'], {
      limit: 25,
      orderBy: recentOrder,
      fallback: bus.liveGoals,
    });
    const goalQuery = goalLazy.query;
    effect(() => {
      const p = paramsSig.value;
      const r = bus.route.value;
      const av = readRouteParam(p, r, 'view', 'agents');
      const hasDetail = Boolean(
        readRouteParam(p, r, 'human', '').trim()
        || readRouteParam(p, r, 'agent', '').trim()
        || (av === 'agents' && readRouteParam(p, r, 'focus', '').trim()),
      );
      if (hasDetail) {
        msgLazy?.ensure();
        goalLazy.ensure();
      }
    }, { signal: sig, owner: ctx.owner });
    syncCtrl.bind({
      actorsQuery,
      leasesQuery: leaseQuery,
      paramsSig,
      readActiveView: () => readRouteParam(paramsSig.value, bus.route.value, 'view', 'agents'),
      bus,
      onResume: checkPaneVisibility,
    });

    const graphState = computed(() => {
      const aq = actorsQuery.value;
      const lq = leaseQuery.value;
      const fb = syncCtrl.fallbackAgents.value;
      const mq = msgQuery.value;
      void detailCache.scopeSig.value;
      const selfId = selfIdSig.value;
      const msSnap = multiSnapSig.value;
      const activeSid = activeSpaceIdSig.value;
      const isMulti = Boolean(msSnap && multiSpaceMod && msSnap.spaces.length >= 2);
      const liveComplete = aq.completeness === 'complete' && (aq.items.length > 0 || lq.completeness !== 'loading');
      const useFallback = !isMulti && !liveComplete && fb !== null;
      const rosterCompleteness = isMulti
        ? aq.completeness
        : (liveComplete || useFallback ? 'complete' : (aq.completeness === 'complete' ? 'loading' : aq.completeness));
      let baseActorItems = useFallback ? fb! : aq.items;
      if (msSnap && multiSpaceMod && msSnap.spaces.length >= 2) {
        const proj = multiSpaceMod.projectMultiSpaceAgents({
          actors: msSnap.actors,
          spaces: msSnap.spaces,
          activeSpaceId: activeSid,
          viewerId: selfId,
        });
        baseActorItems = proj.visibleActors;
        if (proj.summaryPills.length > 0) {
          const pills = proj.summaryPills.map((pill) => {
            const btn = doc.createElement('imp-button') as ImpButton;
            btn.variant = 'secondary';
            btn.size = 'sm';
            btn.dataset['spacePill'] = pill.storeId;
            const total = pill.agentCount + pill.humanCount;
            btn.textContent = `👥 ${pill.storeLabel} · ${total}`;
            btn.addEventListener('imp-action', () => {
              navigateSwarm(doc, bus, ctx, { view: 'agents', store: pill.storeId } as Record<string, string>);
            }, { signal: sig });
            return btn;
          });
          spacePillsBar.replaceChildren(...pills);
          spacePillsBar.hidden = false;
          spacePillsBar.style.display = 'flex';
        } else {
          spacePillsBar.replaceChildren();
          spacePillsBar.hidden = true;
          spacePillsBar.style.display = 'none';
        }
      }
      const { actorNodes, deletes } = syncCtrl.project(
        detailCache.resolveActors(baseActorItems, rosterCompleteness),
        aq.completeness === 'complete',
      );
      const rawEdges = collectGraphEdges(ctx.state, mq.items, actorNodes, undefined, mountOpts.getEdges, live ? bus.liveEdges.value : undefined);
      const edges = syncCtrl.filterEdges(rawEdges, deletes);
      const graph = projectStoreGraph(mq.items, edges, { selfId });
      latestProfileCtx = collectProfileContext(actorNodes, graph.messagesById.values(), selfId);
      return { aq, lq, mq, selfId, actorNodes, deletes, edges, graph, isMulti, rosterCompleteness };
    });

    const viewModel = computed(() => {
      const { aq, lq, mq, selfId, actorNodes: rawActorNodes, deletes, edges, graph, isMulti, rosterCompleteness } = graphState.value;
      const tq = taskQuery.value;
      const params = paramsSig.value;
      const route = bus.route.value;
      const syncPhase = syncPhaseSig.value;
      const offline = syncPhase === 'offline';
      const pNow = typeof params['now'] === 'number' && Number.isFinite(params['now']) ? params['now'] : null;
      const syncedNow = offlineNowSig.value;
      const nowMs = pNow ?? syncedNow ?? nowSig.value;
      const actorNodes = isMulti ? rawActorNodes : mergeLeaseActorNodes(rawActorNodes, lq.items, nowMs, deletes);
      const staleAfterMs = typeof params['staleAfterMs'] === 'number' ? params['staleAfterMs'] : mountOpts.staleAfterMs;
      const offlineTtlMs = typeof params['offlineTtlMs'] === 'number' ? params['offlineTtlMs'] : mountOpts.offlineTtlMs;
      const all = projectAgents(actorNodes, edges, nowMs, {
        ...(staleAfterMs !== undefined ? { staleAfterMs } : {}),
        ...(offlineTtlMs !== undefined ? { offlineTtlMs } : {}),
        activityById: graph.agentActivityById,
      });
      const mood = classifyAgentsMood(all, nowMs);
      const rolePools = syncCtrl.rolePools.value;
      const rolePoolsLoaded = syncCtrl.rolePoolsLoaded.value;
      const actorsComplete = aq.completeness === 'complete';
      const knownActorIds = new Set<string>();
      const actorByKey = new Map<string, NodeRecord>();
      for (const n of actorNodes) {
        if (!n.deleted) {
          const k = n.id.replace(/^agent:/i, '').trim().toLowerCase();
          knownActorIds.add(k);
          actorByKey.set(k, n);
        }
      }
      const lookupNode = (id: string): NodeRecord | undefined =>
        (ctx.state.node?.(id).peek() as unknown as NodeRecord | undefined) ?? lookupHydratedNode(bus, id);
      const activeThreads = new Map<string, AgentActiveThread>();
      for (const row of all) {
        const at = resolveAgentActiveThread(
          row.state, row.workingOn, actorByKey.get(row.id.toLowerCase()),
          graph.messagesById, lookupNode,
        );
        if (at) activeThreads.set(row.nodeId, at);
      }
      const rawPoolRows = projectRolePoolRows(rolePools, all, { actorsComplete, knownActorIds });
      const liveAgentIds = collectLiveAgentIds(all, actorNodes);
      const resumableRows = projectResumableWorkerRows(actorNodes, tq.items, all, liveAgentIds, rolePools);
      const baseAgents = resumableRows.length > 0 ? [...all, ...resumableRows] : all;
      const lcOverlay = lifecycle.overlay.value;
      const rosterAgents = applyLifecycleToRows(baseAgents, actorNodes, lcOverlay, nowMs);
      const poolRows = rawPoolRows.length > 0 ? applyLifecycleToRows(rawPoolRows, [], lcOverlay, nowMs) : rawPoolRows;
      const roster = poolRows.length > 0 ? [...rosterAgents, ...poolRows] : rosterAgents;

      const activeView = readRouteParam(params, route, 'view', 'agents');
      const inShellNow = wrap.dataset['inShell'] === 'true' || Boolean(wrap.closest('[data-widget="workbench.shell"]'));
      const inOtherShellView = inShellNow && activeView !== 'agents';
      const taskIndex = indexAgentTasks(actorNodes, tq.items);
      const status = inOtherShellView ? 'all' : parseStatusFilter(readRouteParam(params, route, 'status', 'all'));
      const rawQ = inOtherShellView ? '' : readRouteParam(params, route, 'q', '');
      const q = resolveAgentFilterQuery(status, rawQ);
      const workText = (row: ClassifiedAgent): string => {
        if (row.state === 'offline') return '';
        const tw = resolveAgentTaskWork(row, taskIndex);
        const twLabel = tw && (row.state === 'working' || row.attention || row.workingOn === tw.taskId) ? tw.label : '';
        const at = activeThreads.get(row.nodeId);
        return [twLabel, at?.loaded ? at.text : ''].filter(Boolean).join(' ');
      };
      const matched = filterAgents(roster, 'all', q, workText);
      const filtered = (poolRows.length > 0 || resumableRows.length > 0) ? [...matched].sort(compareRosterRows) : matched;

      const humanRequested = readRouteParam(params, route, 'human', '').trim();
      const agentParam = humanRequested ? '' : readRouteParam(params, route, 'agent', '').trim();
      const detailRequested = humanRequested ? '' : (
        agentParam || (activeView === 'agents' ? readRouteParam(params, route, 'focus', '') : '')
      ).trim();

      let detail = null;
      let detailLoading = false;
      const gq = (humanRequested || detailRequested) ? goalQuery.value : null;
      const workNodes = gq && gq.items.length > 0 ? [...tq.items, ...gq.items] : tq.items;
      const anyQLoad = Boolean(gq && (
        aq.completeness === 'loading' || mq.completeness === 'loading'
        || tq.completeness === 'loading' || gq.completeness === 'loading'
      ));
      if (humanRequested && gq) {
        const hKey = normalizeUserHandle(humanRequested) || 'owner';
        const hIds = new Set([`human:${hKey}`, hKey]);
        if (selfId && (isGenericHumanHandle(hKey) || hKey === selfId)) {
          hIds.add(`human:${selfId}`);
          hIds.add('human:owner');
        }
        const detailEdges = syncCtrl.filterEdges(
          collectAgentDetailEdges(ctx.state, edges, hIds, workNodes),
          deletes,
        );
        const detailOffline = offline || (mq.completeness === 'stale-offline' && aq.completeness === 'stale-offline');
        detailLoading = !detailOffline && (anyQLoad || (syncPhase === 'hydrating' && mq.completeness !== 'complete'));
        detail = projectHumanDetail({
          requested: humanRequested,
          actorNodes,
          messageNodes: mq.items,
          messagesById: graph.messagesById,
          workNodes,
          edges: detailEdges,
          loading: detailLoading,
          offline: detailOffline,
          selfId,
          cleanPreview: cleanPreviewText,
        });
      } else if (detailRequested && gq) {
        const dKey = normalizeAgentKey(detailRequested);
        const rawId = dKey ? stripAgentId(detailRequested) : '';
        const detailEdges = dKey
          ? syncCtrl.filterEdges(
              collectAgentDetailEdges(ctx.state, edges, new Set([`agent:${dKey}`, dKey, `agent:${rawId}`, rawId]), workNodes),
              deletes,
            )
          : edges;
        const reqPoolRole = parsePoolDetailKey(detailRequested);
        const hasMatchingActor = Boolean(dKey) && knownActorIds.has(dKey);
        const detailOffline = offline || aq.completeness === 'stale-offline';
        detailLoading = !detailOffline && (
          anyQLoad
          || (syncPhase === 'hydrating' && aq.completeness !== 'complete')
          || (!rolePoolsLoaded && (reqPoolRole !== null || !hasMatchingActor))
        );
        detail = projectAgentDetail({
          requested: detailRequested,
          agents: all,
          actorNodes,
          taskAndReviewNodes: workNodes,
          messagesById: graph.messagesById,
          edges: detailEdges,
          loading: detailLoading,
          offline: detailOffline,
          selfId,
          rolePools,
          actorsComplete,
          knownActorIds,
          lookupNode,
        });
      }
      detail = detailCache.resolveDetail({
        detail, loading: detailLoading, requested: humanRequested || detailRequested,
        isHuman: Boolean(humanRequested), deletes, rosterAgents, poolRows, activeThreads,
      });
      const baseDetail = detail;

      let detailLifecycle = null;
      if (detail && detail.kind === 'ready' && !detail.isHuman) {
        const lcId = detail.isPool ? detail.key : detail.id;
        detailLifecycle = resolveRosterLifecycle(
          lcId,
          { baseAgents, poolRows: rawPoolRows, actorNodes, taskNodes: tq.items, liveAgentIds, rolePools },
          detail.forkOf,
        );
        detail = decorateDetailForLifecycle(detail, detailLifecycle, lcOverlay.get(lcId.toLowerCase()), nowMs);
      }

      return {
        all, baseAgents, rosterAgents, poolRows, actorNodes, taskNodes: tq.items, liveAgentIds, rolePools,
        edges, deletes, messagesById: graph.messagesById, knownActorIds, lookupNode,
        mood, status, rawQ, q, filtered, taskIndex, activeThreads, detail, baseDetail, detailLoading, detailLifecycle,
        humanRequested, detailRequested, activeView, hasAgentParam: Boolean(agentParam), completeness: rosterCompleteness, nowMs,
      };
    });

    attachAgentDetailPrefetch({
      doc, wrap, list: rosterList, ctx, bus, cache: detailCache, api, autoLoad: autoLoadCatalog,
      onRolePools: (next) => syncCtrl.recordRolePools(next),
      filterEdges: syncCtrl.filterEdges,
      getStoreId: () => resolveHistoryStoreId(mountOpts.getStoreId, paramsSig.value),
      getViewer: () => selfIdSig.value,
      getRoute: () => readAgentPrefetchRoute(paramsSig.value, bus.route.value),
      getSnapshot: () => {
        const aq = actorsQuery.peek(), gq = goalQuery.peek();
        return {
          ...viewModel.peek(),
          rawActors: aq.items,
          goalNodes: gq.items,
          rolePoolsLoaded: syncCtrl.rolePoolsLoaded.peek(),
          catalogLoaded: catalogSig.peek().loaded,
          actorsComplete: aq.completeness === 'complete',
          queriesLoading: [aq, msgQuery.peek(), taskQuery.peek(), gq].some((x) => x.completeness === 'loading'),
          selfId: selfIdSig.peek(),
        };
      },
    });

    const drv = attachDrivable(wrap, {
      kind: SWARM_AGENTS_KIND,
      key: SWARM_AGENTS_KIND,
      label: 'Agents',
      state: () => {
        const vm = viewModel.peek();
        return {
          total: vm.mood.counts.total,
          working: vm.mood.counts.working,
          attention: vm.mood.counts.attention,
          idle: vm.mood.counts.idle,
          offline: vm.mood.counts.offline,
          visible: vm.filtered.length,
          status: vm.status,
          q: vm.q,
          selectedAgent: vm.detail?.id ?? null,
          mode: wrap.dataset['mode'] ?? (vm.detail ? 'detail' : 'roster'),
          mobile: isMobile.peek(),
        };
      },
    }, { signal: sig });

    const topbarSync = createAgentsTopbarSync({
      wrap, bar, tools, addBtn, filterBox,
      signal: sig,
      getQuery: () => viewModel.peek().q,
      onAdd: openCreate,
      search: { list: rosterList as unknown as ImpList<unknown>, viewModel, setQuery: setQueryFilter },
    });

    let lastRouteQ = '';
    effect(() => {
      const vm = viewModel.value;
      const mobile = isMobile.value;
      const coarse = isCoarse.value;
      const cat = catalogSig.value;
      const syncPhase = syncPhaseSig.value;
      const actOff = actOffSig.value;
      crud.syncOffline();
      const liveAq = actorsQuery.peek();
      detailCache.record({
        actors: liveAq.items,
        actorsComplete: liveAq.completeness === 'complete',
        detail: vm.baseDetail,
        detailLoading: vm.detailLoading,
        requested: vm.humanRequested || vm.detailRequested,
        isHuman: Boolean(vm.humanRequested),
      });
      const filtered = vm.status !== 'all' || vm.q.trim().length > 0;
      const { offlineEmpty, loading, empty } = resolveAgentsRosterState({
        hasRows: vm.rosterAgents.length > 0 || vm.poolRows.length > 0,
        visibleCount: vm.filtered.length,
        completeness: vm.completeness,
        syncPhase,
        authBlocked: detailCache.authBlockedSig.value,
        poolsLoaded: syncCtrl.rolePoolsLoaded.value,
        filtered,
      });

      if (lifecycle.overlay.peek().size > 0) {
        queueMicrotask(() => {
          if (sig.aborted) return;
          const cur = viewModel.peek();
          lifecycle.reconcile(
            (key) => resolveRosterLifecycle(key, cur),
            cur.nowMs,
            cur.rolePools?.paused === true || cur.rolePools?.canaryCircuitOpen === true,
          );
        });
      }

      // Sync filter input only when `vm.q` changes so unfocused clears are not clobbered.
      if (vm.q !== lastRouteQ) {
        lastRouteQ = vm.q;
        untrack(() => {
          if (filterBox.value !== vm.q && doc.activeElement !== filterBox.inputElement) {
            filterBox.value = vm.q;
          }
        });
      }

      if (vm.detail) ensureOverlays();
      const ds = dockCtl.sync({
        detail: vm.detail, humanRequested: vm.humanRequested, hasAgentParam: vm.hasAgentParam, mobile, activeView: vm.activeView,
      });
      wrap.dataset['mode'] = ds.mode;
      if (vm.detail) {
        if (!detailView.element.hidden) {
          detailView.update(vm.detail, vm.nowMs, actOff);
          detailLifecycleCtl.sync(vm.detail, vm.detailLifecycle, vm.nowMs);
          if (pendingDetailFocus && vm.detail.kind !== 'loading') {
            pendingDetailFocus = false;
            queueMicrotask(() => { if (!sig.aborted && !detailView.element.hidden) detailView.focusHeading(); });
          }
        }
        if (!ds.keepRoster) {
          bar.hidden = rosterList.hidden = true;
          syncAgentsStateCard(stateCard, clearBtn, false, false, false);
          loader.sync(false, rosterList);
          loader.setState({ hasContent: vm.detail.kind === 'ready', loading: vm.detail.kind === 'loading', offlineEmpty: vm.detail.kind === 'offline', hasFilter: false });
          topbarSync.syncDetail();
          drv.bumpEpoch();
          return;
        }
      } else {
        if (ds.justClosed) {
          detailView.reset();
          detailLifecycleCtl.sync(null, null, vm.nowMs);
        }
        pendingDetailFocus = false;
      }
      topbarSync.syncRoster(actOff);

      const wasHidden = rosterList.hidden;
      syncAgentsStateCard(stateCard, clearBtn, offlineEmpty, empty, filtered);
      rosterList.hidden = loading || offlineEmpty || empty;
      loader.sync(loading, rosterList);
      loader.setState({ hasContent: !rosterList.hidden, loading, offlineEmpty, hasFilter: filtered });

      if (offlineEmpty || empty) {
        rowEntries.clear();
        lastOrderSig = '';
        rosterList.items = [];
      } else if (!loading) {
        const interactive = !mobile && !coarse;
        const catKey = interactive ? mkCatKey(cat) : '';
        const keep = new Set<string>();
        const nextTokens: RosterToken[] = [];
        for (const row of vm.filtered) {
          keep.add(row.nodeId);
          const taskWork = resolveAgentTaskWork(row, vm.taskIndex);
          const activeThread = vm.activeThreads.get(row.nodeId) ?? null;
          let entry = rowEntries.get(row.nodeId);
          if (!entry) {
            entry = { token: { nodeId: row.nodeId }, row, taskWork, activeThread, handle: null };
            rowEntries.set(row.nodeId, entry);
          } else {
            entry.row = row;
            entry.taskWork = taskWork;
            entry.activeThread = activeThread;
            syncEntryRow(entry, interactive, cat, catKey);
          }
          nextTokens.push(entry.token);
        }
        for (const key of rowEntries.keys()) {
          if (!keep.has(key)) rowEntries.delete(key);
        }
        const orderSig = vm.filtered.map((r) => r.nodeId).join('\0');
        if (orderSig !== lastOrderSig || wasHidden) {
          lastOrderSig = orderSig;
          rosterList.items = nextTokens;
        }
        syncRosterSelection(rosterList, resolveSelectedAgentNodeId(vm.detail, vm.rosterAgents, vm.poolRows), keep);
      }

      if (!vm.detail && (pendingRosterFocus || ds.restoreFocus)) {
        pendingRosterFocus = false;
        const targetId = ds.lastAgentId || lastOpenedAgentId;
        const targetEl = targetId === lastOpenedAgentId ? lastRosterFocus : null;
        lastRosterFocus = null;
        scheduleRosterFocusRestore(wrap, sig, targetEl, targetId);
      }

      drv.bumpEpoch();
    }, { signal: sig, owner: ctx.owner });

    const requireAgent = (raw: unknown): ClassifiedAgent => {
      const id = String(raw ?? '').trim().replace(/^@/, '');
      const hit = viewModel.peek().all.find((a) => a.id === id || a.nodeId === id);
      if (!hit) throw new Error(`Unknown agent '${id}'`);
      return hit;
    };

    const agentIdSchema: JsonSchema = {
      type: 'object',
      additionalProperties: false,
      required: ['agentId'],
      properties: { agentId: { type: 'string', maxLength: 128 } },
    };

    const filterCmd: CommandSpec = {
      id: 'swarm.agents.filter',
      title: 'Filter agents',
      description: 'Filters the live Agents roster by status bucket and query string.',
      category: 'Agents',
      icon: 'search',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: {
        type: 'object',
        additionalProperties: false,
        properties: {
          status: { type: 'string', enum: ['all', 'attention', 'working', 'idle', 'offline'] },
          q: { type: 'string', maxLength: 256 },
        },
      },
      run: (args) => {
        const vm = viewModel.peek();
        const prevStatus = vm.status;
        const prevQ = vm.rawQ;
        const nextStatus = typeof args['status'] === 'string' ? parseStatusFilter(args['status']) : prevStatus;
        const nextQ = typeof args['q'] === 'string' ? args['q'] : prevQ;
        const apply = (s: AgentStatusFilter, q: string): void => {
          filterBox.value = resolveAgentFilterQuery(s, q);
          navigateSwarm(doc, bus, ctx, { view: 'agents', status: s, q }, { replace: true });
        };
        apply(nextStatus, nextQ);
        return {
          value: { status: nextStatus, q: nextQ },
          undo: () => apply(prevStatus, prevQ),
          redo: () => apply(nextStatus, nextQ),
        };
      },
    };

    const inspectCmd: CommandSpec = {
      id: 'swarm.agent.inspect',
      title: 'Inspect agent',
      description: 'Opens the detail page for an agent in the live Agents roster.',
      category: 'Agents',
      icon: 'info',
      door: 'read',
      capabilities: ['ui.select', 'state.read'],
      argsSchema: agentIdSchema,
      run: (args) => {
        const rawId = String(args['agentId'] ?? '').trim().replace(/^@/, '');
        const hit = findAgentById(rawId) ?? requireAgent(args['agentId']);
        openAgentDetail(hit.isPool ? `${ROLE_POOL_KEY_PREFIX}${hit.role}` : hit.id);
        return { agentId: hit.id, state: hit.state };
      },
    };

    const closeCmd: CommandSpec = {
      id: 'swarm.agent.close',
      title: 'Close agent details',
      description: 'Returns from the agent detail page to the Agents roster and restores focus.',
      category: 'Agents',
      icon: 'x',
      door: 'two-way',
      capabilities: ['ui.select'],
      argsSchema: { type: 'object', additionalProperties: false },
      run: () => {
        const prev = viewModel.peek().detail?.id ?? '';
        if (prev) closeAgentDetail();
        return { closed: prev };
      },
    };

    const jumpCmd: CommandSpec = {
      id: 'swarm.agent.jump',
      title: 'Open agent in Chat',
      description: 'Cross-links from an agent to its active reply thread or Omni-Chat messages.',
      category: 'Agents',
      icon: 'message-circle',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: agentIdSchema,
      run: (args) => {
        const a = requireAgent(args['agentId']);
        jumpToAgentChat(a);
        return { agentId: a.id, threadId: a.activeThreadId, messageId: a.activeMessageId };
      },
    };

    const mentionCmd: CommandSpec = {
      id: 'swarm.agent.mention',
      title: 'Mention agent in omnibox',
      description: 'Inserts @agent into the unified omnibox ready to send.',
      category: 'Agents',
      icon: 'send',
      door: 'two-way',
      capabilities: ['ui.navigate'],
      argsSchema: agentIdSchema,
      run: (args) => {
        const a = requireAgent(args['agentId']);
        mentionAgent(a.id);
        return { agentId: a.id, insertText: `@${a.id} ` };
      },
    };

    for (const cmd of [filterCmd, inspectCmd, closeCmd, jumpCmd, mentionCmd]) {
      ctx.registerCommand(cmd);
    }
    if (autoLoadCatalog && !detailCache.authBlockedSig.peek()) {
      void refreshCatalog();
      if (api.getRolePools) void refreshRolePools();
    }
  };
}

export const mountSwarmAgents: WidgetFactory = createSwarmAgentsFactory();
