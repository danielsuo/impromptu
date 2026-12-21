// swarm.agents — Live attention-first agent roster + deep-linkable Agent Detail page + cross-links to Omni-Chat & Quota (WORKBENCH.md §5.6).

import { type CommandSpec, type JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { computed, effect, signal } from '@imp/core/reactive.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest } from '@imp/core/widgets.js';
import { type AvatarStatus, defineAvatar } from '@imp/components/avatar.js';
import { defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import { type IconName, defineIcon } from '@imp/components/icon.js';
import { type ImpInput, type InputValueDetail, defineInput } from '@imp/components/input.js';
import { type ImpList, type ListActivateDetail, type ListSelectDetail, defineList } from '@imp/components/list.js';
import { defineRow } from '@imp/components/row.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import { showToast } from '@imp/components/toast.js';
import {
  type AgentState,
  type AgentStatusFilter,
  type ClassifiedAgent,
  type ClassifyAgentOptions,
  ROLE_POOL_KEY_PREFIX,
  classifyAgentsMood,
  compareRosterRows,
  filterAgents,
  projectAgents,
  projectRolePoolRows,
  projectStoreGraph,
  resolveViewerHandle,
} from './graph.js';
import {
  type AgentMutationPayload,
  type AgentsApiClient,
  type ModelCatalogSnapshot,
  type RolePoolMutationPayload,
  createAgentCrudController,
  createHttpAgentsApi,
  createInlineModelSelect,
} from './agent_crud.js';
import { actorNodeKey, collectAgentDetailEdges, createAgentsSyncController, createAgentsTopbarSync } from './agent_sync.js';
import {
  type AgentNavTarget,
  createAgentDetailView,
  normalizeAgentKey,
  projectAgentDetail,
  stripAgentId,
} from './agent_detail.js';
import {
  type AgentRowHandle,
  type AgentTaskWork,
  applyPoolDataset,
  createAgentRow,
  findRosterFocusTarget,
  indexAgentTasks,
  mergeRolePoolMutation,
  parsePoolDetailKey,
  patchAgentRow,
  resolveAgentTaskWork,
  resolveRosterRow,
} from './role_pool.js';
import {
  acquireSwarmBus,
  collectGraphEdges,
  makeIconEl,
  navigateSwarm,
  observeParams,
  queryNodes,
  readRouteParam,
} from './message_body.js';

export const SWARM_AGENTS_KIND = 'swarm.agents' as const;

const STATUS_PILLS: readonly { readonly id: AgentStatusFilter; readonly label: string }[] = Object.freeze([
  { id: 'all', label: 'All' },
  { id: 'attention', label: 'Attention' },
  { id: 'working', label: 'Working' },
  { id: 'idle', label: 'Idle' },
  { id: 'offline', label: 'Offline' },
]);

const VALID_STATUS = new Set<string>(['all', 'attention', 'working', 'idle', 'offline']);
function parseStatusFilter(raw: string): AgentStatusFilter {
  const clean = raw.trim().toLowerCase();
  return VALID_STATUS.has(clean) ? (clean as AgentStatusFilter) : 'all';
}

export const SWARM_AGENTS_PARAMS_SCHEMA: JsonSchema = Object.freeze({
  type: 'object',
  additionalProperties: true,
  properties: Object.freeze({
    status: Object.freeze({ type: 'string', enum: ['', 'all', 'attention', 'working', 'idle', 'offline'] }),
    q: Object.freeze({ type: 'string', maxLength: 256 }),
    focus: Object.freeze({ type: 'string', maxLength: 128 }),
    agent: Object.freeze({ type: 'string', maxLength: 128 }),
    selfId: Object.freeze({ type: 'string', maxLength: 64 }),
    models: Object.freeze({ type: 'array', maxItems: 64, items: Object.freeze({ type: 'string', maxLength: 128 }) }),
    staleAfterMs: Object.freeze({ type: 'number', minimum: 1_000 }),
    offlineTtlMs: Object.freeze({ type: 'number', minimum: 1_000 }),
    now: Object.freeze({ type: 'number', minimum: 0 }),
  }),
});

export const SWARM_AGENTS_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: SWARM_AGENTS_KIND,
  title: 'Agents',
  description: 'Live agent projection roster with attention sorting, instant filters, deep-linkable detail page, and Omni-Chat links.',
  icon: 'bot',
  mode: 'module',
  entry: 'ui/dist/agents.js',
  slot: 'main',
  order: 20,
  paramsSchema: SWARM_AGENTS_PARAMS_SCHEMA,
  capabilities: Object.freeze({
    capabilities: Object.freeze<readonly Capability[]>([
      'ui.read', 'ui.navigate', 'ui.select', 'state.read',
    ]),
    reads: Object.freeze(['*']),
  }),
});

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
  handle: AgentRowHandle | null;
}

function catalogDigest(cat: ModelCatalogSnapshot): string {
  return `${cat.loaded ? 1 : 0}:${cat.models.map((m) => `${m.id}\x01${m.label}\x01${m.source_plugin}`).join('\x02')}`;
}

export interface SwarmAgentsMountOptions extends ClassifyAgentOptions {
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly getEdges?: () => readonly EdgeRecord[];
  readonly getViewerUserName?: () => string;
  readonly api?: AgentsApiClient;
  readonly getStoreId?: () => string;
  readonly loadCatalog?: boolean;
}

export function createSwarmAgentsFactory(mountOpts: SwarmAgentsMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineInput(); defineList(); defineRow();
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
      const cur = bus.route.peek();
      if (cur.view !== next['view'] || cur.agent !== nextAgent || cur.focus !== nextFocus
          || cur.status !== nextStatus || cur.q !== nextQ) {
        bus.route.value = {
          ...cur,
          view: next['view'],
          agent: nextAgent,
          focus: nextFocus,
          status: nextStatus,
          q: nextQ,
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
      const iv = win.setInterval(() => { nowSig.value = readNow(); }, tickMs);
      sig.addEventListener('abort', () => win.clearInterval(iv), { once: true });
    }

    const isMobile = signal<boolean>((win?.innerWidth ?? 1280) < 768);
    const coarseMql = typeof win?.matchMedia === 'function'
      ? win.matchMedia('(any-pointer: coarse), (pointer: coarse)')
      : null;
    const isCoarse = signal<boolean>(Boolean(coarseMql?.matches));
    coarseMql?.addEventListener?.('change', (e) => { isCoarse.value = e.matches; }, { signal: sig });

    const api = mountOpts.api ?? createHttpAgentsApi({
      getStoreId: () => {
        const fromOpt = mountOpts.getStoreId?.().trim();
        if (fromOpt) return fromOpt;
        const p = paramsSig.peek()['store_id'];
        return typeof p === 'string' ? p.trim() : '';
      },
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
    if (tickMs > 0 && win && autoLoadCatalog && api.getRolePools) {
      const poolIv = win.setInterval(() => {
        if (doc.visibilityState === 'hidden' || wrap.hidden || root.hidden) return;
        const activeView = readRouteParam(paramsSig.peek(), bus.route.peek(), 'view', 'agents');
        if (activeView === 'agents' && syncCtrl.rolePools.peek()?.enabled !== false) {
          void refreshRolePools();
        }
      }, tickMs);
      sig.addEventListener('abort', () => win.clearInterval(poolIv), { once: true });
    }

    const wrap = doc.createElement('section');
    wrap.className = 'swarm-agents';
    wrap.dataset['surface'] = SWARM_AGENTS_KIND;
    wrap.setAttribute('aria-label', 'Agents');

    // Header filter bar: status <imp-button> pills (All / Attention / Working / Idle / Offline) + trailing <imp-input> (param.q).
    const bar = doc.createElement('div');
    bar.className = 'swarm-agents-bar';

    const pills = doc.createElement('div');
    pills.className = 'swarm-agents-pills';
    pills.setAttribute('role', 'group');
    pills.setAttribute('aria-label', 'Filter by agent status');

    const pillButtons = new Map<AgentStatusFilter, { readonly btn: ImpButton; readonly count: HTMLSpanElement }>();
    for (const p of STATUS_PILLS) {
      const btn = doc.createElement('imp-button') as ImpButton;
      btn.className = 'swarm-agents-pill';
      btn.variant = p.id === 'all' ? 'secondary' : 'ghost';
      btn.size = 'sm';
      btn.dataset['statusFilter'] = p.id;
      btn.setAttribute('aria-pressed', p.id === 'all' ? 'true' : 'false');
      const lbl = Object.assign(doc.createElement('span'), { textContent: p.label });
      const cnt = Object.assign(doc.createElement('span'), { className: 'swarm-agents-pill-count', textContent: '0' });
      btn.append(lbl, cnt);
      pills.appendChild(btn);
      pillButtons.set(p.id, { btn, count: cnt });
    }

    const filterInput = doc.createElement('imp-input') as ImpInput;
    filterInput.className = 'swarm-agents-search';
    filterInput.type = 'search';
    filterInput.size = 'sm';
    filterInput.clearable = true;
    filterInput.placeholder = 'Filter @agent, status:, role:, model:';
    filterInput.setAttribute('aria-label', 'Filter agents');

    const addBtn = doc.createElement('imp-button') as ImpButton;
    addBtn.type = 'button';
    addBtn.variant = 'primary';
    addBtn.size = 'sm';
    addBtn.iconOnly = true;
    addBtn.dataset['action'] = 'add-agent';
    addBtn.setAttribute('aria-label', 'Add agent');
    addBtn.title = 'Add agent';
    addBtn.appendChild(makeIconEl(doc, 'plus'));

    const tools = doc.createElement('div');
    tools.className = 'swarm-agents-pills swarm-agents-tools';
    tools.append(filterInput, addBtn);

    bar.append(pills, tools);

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
    stateCard.appendChild(clearBtn);

    let lastRosterFocus: HTMLElement | null = null;
    let lastOpenedAgentId = '';
    let pendingDetailFocus = false;
    let pendingRosterFocus = false;

    const currentDetailKey = (): string => {
      const params = paramsSig.peek();
      const route = bus.route.peek();
      const activeView = readRouteParam(params, route, 'view', 'agents');
      const raw = readRouteParam(params, route, 'agent', '')
        || (activeView === 'agents' ? readRouteParam(params, route, 'focus', '') : '');
      return normalizeAgentKey(raw) || stripAgentId(raw).toLowerCase();
    };

    const setStatusFilter = (next: AgentStatusFilter): void => {
      navigateSwarm(doc, bus, ctx, { view: 'agents', status: next }, { replace: true });
    };
    const setQueryFilter = (next: string): void => {
      navigateSwarm(doc, bus, ctx, { view: 'agents', q: next }, { replace: true });
    };
    const openModelQuota = (model: string): void => {
      const slug = model.trim();
      if (!slug) return;
      // Push history entry so bottom-left `<-` Back returns to Agents with filter intact (WORKBENCH.md §5.6 & EC#4).
      navigateSwarm(doc, bus, ctx, { view: 'quota', tab: 'models', q: slug, agent: '' });
    };
    const openDetailTarget = (target: AgentNavTarget): void => {
      navigateSwarm(doc, bus, ctx, {
        view: 'chat',
        thread: target.threadId ?? '',
        focus: target.focusId ?? '',
        agent: '',
        q: '',
      });
    };
    const jumpToAgentChat = (agent: ClassifiedAgent): void => {
      if (agent.activeThreadId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', thread: agent.activeThreadId, agent: '', q: '' });
      } else if (agent.activeMessageId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', focus: agent.activeMessageId, agent: '', q: '' });
      } else {
        navigateSwarm(doc, bus, ctx, { view: 'chat', agent: '', q: `@${agent.id}` });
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
      if (doc.activeElement instanceof HTMLElement && wrap.contains(doc.activeElement)) {
        lastRosterFocus = doc.activeElement;
      }
      lastOpenedAgentId = id;
      pendingDetailFocus = true;
      navigateSwarm(doc, bus, ctx, { view: 'agents', agent: id, focus: '' });
    };
    const closeAgentDetail = (): void => {
      pendingRosterFocus = true;
      navigateSwarm(doc, bus, ctx, { view: 'agents', agent: '', focus: '' });
    };

    for (const [id, entry] of pillButtons) {
      entry.btn.addEventListener('click', () => setStatusFilter(id), { signal: sig });
    }
    const onInputEvent = (e: Event): void => {
      const d = (e as CustomEvent<InputValueDetail>).detail;
      const val = typeof d?.value === 'string' ? d.value : filterInput.value;
      setQueryFilter(val);
    };
    filterInput.addEventListener('imp-input', onInputEvent, { signal: sig });
    filterInput.addEventListener('imp-change', onInputEvent, { signal: sig });
    clearBtn.addEventListener('click', () => {
      filterInput.value = '';
      navigateSwarm(doc, bus, ctx, { view: 'agents', status: 'all', q: '' }, { replace: true });
    }, { signal: sig });

    const findRawActorNode = (agentId: string): NodeRecord | null => {
      const key = actorNodeKey(agentId);
      if (!key) return null;
      return viewModel.peek().actorNodes.find((n) => actorNodeKey(n.id) === key) ?? null;
    };
    const findAgentById = (agentId: string): ClassifiedAgent | null => {
      const vm = viewModel.peek();
      return resolveRosterRow(agentId, vm.all, vm.poolRows, actorNodeKey);
    };
    const applyPoolUpdate = (payload: RolePoolMutationPayload): void => {
      const next = mergeRolePoolMutation(syncCtrl.rolePools.peek(), payload);
      if (next) syncCtrl.recordRolePools(next);
      showToast({
        document: doc,
        tone: 'ok',
        message: `Updated default model for @${payload.role} to ${payload.model}`,
      });
    };
    const applyUpsert = (payload: AgentMutationPayload, mode: 'create' | 'edit' | 'model'): void => {
      syncCtrl.recordUpsert(payload, mode, findRawActorNode(payload.agent.id || ''), actorsQuery.peek().items);
      const label = stripAgentId(payload.agent.id || '');
      const msg = mode === 'create'
        ? `Created @${label}`
        : (mode === 'model' ? `Updated model for @${label}` : `Saved @${label}`);
      showToast({
        document: doc,
        tone: payload.warning ? 'warn' : 'ok',
        message: payload.warning ? `${msg} — ${payload.warning}` : msg,
      });
    };
    const applyDelete = (agentId: string, prevVersion: number): void => {
      syncCtrl.recordDelete(agentId, prevVersion, actorsQuery.peek().items);
      const curKey = currentDetailKey();
      if (curKey && curKey === (normalizeAgentKey(agentId) || stripAgentId(agentId).toLowerCase())) {
        closeAgentDetail();
      }
      showToast({ document: doc, tone: 'ok', message: `Deleted @${stripAgentId(agentId)}` });
    };

    const crud = createAgentCrudController(doc, sig, {
      api,
      getCatalog: () => catalogSig.peek(),
      refreshCatalog,
      getExistingIds: () => viewModel.peek().all.map((a) => a.id),
      onUpserted: applyUpsert,
      onPoolUpdated: applyPoolUpdate,
      onDeleted: (agentId, prevVersion) => applyDelete(agentId, prevVersion),
      onInspect: openAgentDetail,
      onMention: mentionAgent,
      onOpenQuota: openModelQuota,
    });
    addBtn.addEventListener('imp-action', () => crud.openCreate(), { signal: sig });

    const mkIconBtn = (
      action: string,
      agentId: string,
      icon: IconName,
      label: string,
      onClick: (btn: ImpButton, ev: MouseEvent) => void,
    ): ImpButton => {
      const b = doc.createElement('imp-button') as ImpButton;
      b.variant = 'ghost';
      b.size = 'sm';
      b.iconOnly = true;
      b.dataset['action'] = action;
      b.dataset['agentId'] = agentId;
      b.setAttribute('aria-label', label);
      b.title = label;
      b.appendChild(makeIconEl(doc, icon));
      const stop = (ev: Event): void => { ev.stopPropagation(); };
      b.addEventListener('pointerdown', stop, { passive: true, signal: sig });
      b.addEventListener('dblclick', stop, { signal: sig });
      b.addEventListener('keydown', (ev) => { if (ev.key === 'Enter' || ev.key === ' ') stop(ev); }, { signal: sig });
      b.addEventListener('click', (ev) => { stop(ev); onClick(b, ev); }, { signal: sig });
      return b;
    };

    const makeMenuBtn = (entry: RosterEntry): ImpButton => {
      const init = entry.row;
      const b = mkIconBtn('agent-menu', init.id, 'more-horizontal', `Actions for @${init.id}`, (btn, ev) => {
        ev.stopImmediatePropagation();
        const cur = findAgentById(entry.token.nodeId) ?? entry.row;
        crud.openRowMenu(btn, cur, cur.isPool ? null : findRawActorNode(cur.id));
      });
      applyPoolDataset(b, init);
      b.setAttribute('aria-haspopup', 'menu');
      return b;
    };

    const buildModelControls = (row: ClassifiedAgent, cat: ModelCatalogSnapshot): readonly HTMLElement[] => {
      const out: HTMLElement[] = [
        createInlineModelSelect(
          doc, sig, row, cat, api,
          () => (findAgentById(row.nodeId) ?? row).model,
          (data) => applyUpsert(data, 'model'),
          applyPoolUpdate,
        ),
      ];
      if (row.model) {
        const qBtn = mkIconBtn('open-model-quota', row.id, 'gauge', `View quota for ${row.model}`, () => openModelQuota(row.model));
        qBtn.className = 'swarm-agent-model-link';
        qBtn.dataset['model'] = row.model;
        if (row.poolRisk) qBtn.tone = row.poolRisk;
        out.push(qBtn);
      }
      return out;
    };

    // Unified virtualized <imp-list> of 3-column, 2-line <imp-row> entries across mobile & desktop.
    // Key by `nodeId` (`agent:<id>` vs `pool:<role>`) with stable token identity so live SSE updates
    // patch mounted rows in place without detaching focus, open menus, or open model selects.
    const rowEntries = new Map<string, RosterEntry>();
    let lastOrderSig = '';
    const syncEntryRow = (entry: RosterEntry, interactive: boolean, cat: ModelCatalogSnapshot, catKey: string): void => {
      if (!entry.handle) return;
      patchAgentRow(entry.handle, entry.row, {
        avatarStatus: AVATAR_STATUS,
        interactive,
        catalogKey: catKey,
        taskWork: entry.taskWork,
        signal: sig,
        buildModelControls: (r) => buildModelControls(r, cat),
        onDeferredModelSync: () => {
          const curCat = catalogSig.peek();
          syncEntryRow(entry, !isMobile.peek() && !isCoarse.peek(), curCat, catalogDigest(curCat));
        },
      });
    };

    const rosterList = doc.createElement('imp-list') as ImpList<RosterToken>;
    rosterList.className = 'swarm-agents-list';
    rosterList.selection = 'single';
    rosterList.estimateSize = 56;
    rosterList.setAttribute('aria-label', 'Agents');
    rosterList.itemKey = (token) => token.nodeId;
    rosterList.renderItem = (token) => {
      const entry = rowEntries.get(token.nodeId);
      if (!entry) return doc.createElement('imp-row');
      if (!entry.handle) {
        entry.handle = createAgentRow(doc, sig, makeMenuBtn(entry), () => {
          jumpToAgentChat(findAgentById(entry.token.nodeId) ?? entry.row);
        });
      }
      const cat = catalogSig.peek();
      syncEntryRow(entry, !isMobile.peek() && !isCoarse.peek(), cat, catalogDigest(cat));
      return entry.handle.el;
    };

    // Deep-linkable full-page Agent Detail view (`/?view=agents&agent=<name>`).
    const detailView = createAgentDetailView(doc, sig, {
      onBack: closeAgentDetail,
      onMessage: mentionAgent,
      onOpenModel: openModelQuota,
      onOpenTarget: openDetailTarget,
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
        if (a && !a.isPool) crud.openDelete(a, findRawActorNode(agentId));
      },
    });

    wrap.append(bar, stateCard, rosterList, detailView.element, ...crud.elements);
    root.replaceChildren(wrap);

    const checkPaneVisibility = (): void => syncCtrl.checkPaneVisibility(root, wrap);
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
    }
    checkPaneVisibility();

    rosterList.addEventListener('imp-select', (e: Event) => {
      const d = (e as CustomEvent<ListSelectDetail<RosterToken>>).detail;
      const id = d.key ?? d.selectedKeys[0];
      if (id) openAgentDetail(id);
    }, { signal: sig });
    rosterList.addEventListener('imp-activate', (e: Event) => {
      const d = (e as CustomEvent<ListActivateDetail<RosterToken>>).detail;
      if (d.key) openAgentDetail(d.key);
    }, { signal: sig });

    const actorsQuery = queryNodes(ctx.state, undefined, sig, ['actor', 'agent']);
    const msgQuery = queryNodes(ctx.state, ['message'], sig);
    const taskQuery = queryNodes(ctx.state, undefined, sig, ['task', 'review']);
    syncCtrl.bind({
      actorsQuery,
      paramsSig,
      readActiveView: () => readRouteParam(paramsSig.value, bus.route.value, 'view', 'agents'),
      bus,
      onResume: checkPaneVisibility,
    });

    const viewModel = computed(() => {
      const aq = actorsQuery.value;
      const mq = msgQuery.value;
      const tq = taskQuery.value;
      const params = paramsSig.value;
      const route = bus.route.value;
      const syncPhase = ctx.state.sync?.value.phase ?? 'live';
      const offline = syncPhase === 'offline';
      const pNow = typeof params['now'] === 'number' && Number.isFinite(params['now']) ? params['now'] : null;
      const nowMs = pNow ?? nowSig.value;
      const staleAfterMs = typeof params['staleAfterMs'] === 'number' ? params['staleAfterMs'] : mountOpts.staleAfterMs;
      const offlineTtlMs = typeof params['offlineTtlMs'] === 'number' ? params['offlineTtlMs'] : mountOpts.offlineTtlMs;

      const selfId = typeof params['selfId'] === 'string' && params['selfId'].trim()
        ? resolveViewerHandle(params['selfId'])
        : resolveViewerHandle(mountOpts.getViewerUserName?.());
      const { actorNodes, deletes } = syncCtrl.project(aq.items, aq.completeness === 'complete');
      const rawEdges = collectGraphEdges(ctx.state, mq.items, actorNodes, undefined, mountOpts.getEdges);
      const edges = syncCtrl.filterEdges(rawEdges, deletes);
      const graph = projectStoreGraph(mq.items, edges, { selfId });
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
      for (const n of actorNodes) {
        if (!n.deleted) knownActorIds.add(n.id.replace(/^agent:/i, '').trim().toLowerCase());
      }
      const poolRows = projectRolePoolRows(rolePools, all, { actorsComplete, knownActorIds });
      const roster = poolRows.length > 0 ? [...all, ...poolRows] : all;

      const status = parseStatusFilter(readRouteParam(params, route, 'status', 'all'));
      const q = readRouteParam(params, route, 'q', '');
      const matched = filterAgents(roster, status, q);
      const filtered = poolRows.length > 0 ? [...matched].sort(compareRosterRows) : matched;
      const taskIndex = indexAgentTasks(actorNodes, tq.items);

      const activeView = readRouteParam(params, route, 'view', 'agents');
      const detailRequested = (
        readRouteParam(params, route, 'agent', '')
        || (activeView === 'agents' ? readRouteParam(params, route, 'focus', '') : '')
      ).trim();

      let detail = null;
      if (detailRequested) {
        const dKey = normalizeAgentKey(detailRequested);
        const rawId = dKey ? stripAgentId(detailRequested) : '';
        const detailEdges = dKey
          ? syncCtrl.filterEdges(
              collectAgentDetailEdges(ctx.state, edges, new Set([`agent:${dKey}`, dKey, `agent:${rawId}`, rawId]), tq.items),
              deletes,
            )
          : edges;
        const reqPoolRole = parsePoolDetailKey(detailRequested);
        const hasMatchingActor = Boolean(dKey) && knownActorIds.has(dKey);
        const detailOffline = offline || aq.completeness === 'stale-offline';
        const detailLoading = !detailOffline && (
          aq.completeness === 'loading'
          || mq.completeness === 'loading'
          || tq.completeness === 'loading'
          || (syncPhase === 'hydrating' && aq.completeness !== 'complete')
          || (!rolePoolsLoaded && (reqPoolRole !== null || !hasMatchingActor))
        );
        detail = projectAgentDetail({
          requested: detailRequested,
          agents: all,
          actorNodes,
          taskAndReviewNodes: tq.items,
          messagesById: graph.messagesById,
          edges: detailEdges,
          loading: detailLoading,
          offline: detailOffline,
          selfId,
          rolePools,
          actorsComplete,
          knownActorIds,
        });
      }

      return { all, poolRows, actorNodes, mood, status, q, filtered, taskIndex, detail, completeness: aq.completeness, nowMs };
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
          mode: vm.detail ? 'detail' : 'roster',
          mobile: isMobile.peek(),
        };
      },
    }, { signal: sig });

    let lastDetailCrumbSig = '';
    const emitDetailCrumb = (agentId: string, agentKey: string): void => {
      const cleanId = agentId.trim();
      const sigKey = cleanId ? `${cleanId}\0${agentKey}` : '';
      if (sigKey === lastDetailCrumbSig) return;
      lastDetailCrumbSig = sigKey;
      wrap.dispatchEvent(new CustomEvent('imp-workbench-detail', {
        bubbles: true,
        detail: cleanId
          ? {
              view: 'agents',
              keys: [cleanId, agentKey, `@${cleanId}`].filter(Boolean),
              segments: [{ label: `@${cleanId}` }],
            }
          : { view: 'agents', segments: [] },
      }));
    };

    const topbarSync = createAgentsTopbarSync({
      wrap, bar, pills, tools, addBtn, filterInput,
      statusPills: STATUS_PILLS,
      signal: sig,
      getQuery: () => viewModel.peek().q,
      onAdd: () => { crud.openCreate(); },
      onStatusChange: setStatusFilter,
    });

    effect(() => {
      const vm = viewModel.value;
      const mobile = isMobile.value;
      const coarse = isCoarse.value;
      const cat = catalogSig.value;
      const syncPhase = ctx.state.sync?.value.phase ?? 'live';
      const offline = syncPhase === 'offline';
      const c = vm.mood.counts;
      const offlineEmpty = vm.all.length === 0 && vm.poolRows.length === 0 && (offline || vm.completeness === 'stale-offline');
      const loading = vm.all.length === 0 && vm.poolRows.length === 0 && vm.completeness !== 'complete' && !offlineEmpty;

      const countsByPill: Record<AgentStatusFilter, number> = {
        all: c.total, attention: c.attention, working: c.working, idle: c.idle, offline: c.offline,
      };
      for (const [id, entry] of pillButtons) {
        const active = vm.status === id;
        entry.btn.variant = active ? 'secondary' : 'ghost';
        entry.btn.setAttribute('aria-pressed', active ? 'true' : 'false');
        entry.count.textContent = String(countsByPill[id]);
      }
      if (filterInput.value !== vm.q && doc.activeElement !== filterInput.inputElement) {
        filterInput.value = vm.q;
      }

      if (vm.detail) {
        wrap.dataset['mode'] = 'detail';
        bar.hidden = true;
        stateCard.hidden = true;
        rosterList.hidden = true;
        detailView.element.hidden = false;
        detailView.update(vm.detail, vm.nowMs);
        emitDetailCrumb(vm.detail.id, vm.detail.key);
        topbarSync.syncDetail();
        if (pendingDetailFocus && vm.detail.kind !== 'loading') {
          pendingDetailFocus = false;
          queueMicrotask(() => { if (!sig.aborted && !detailView.element.hidden) detailView.focusHeading(); });
        }
        drv.bumpEpoch();
        return;
      }

      emitDetailCrumb('', '');
      wrap.dataset['mode'] = 'roster';
      topbarSync.syncRoster(vm.q, vm.status, countsByPill);
      if (!detailView.element.hidden) {
        detailView.element.hidden = true;
        detailView.reset();
      }
      pendingDetailFocus = false;

      const filtered = vm.status !== 'all' || vm.q.trim().length > 0;
      const empty = !loading && !offlineEmpty && vm.filtered.length === 0;

      const wasHidden = rosterList.hidden;
      stateCard.hidden = !offlineEmpty && !empty;
      rosterList.hidden = loading || offlineEmpty || empty;

      if (offlineEmpty) {
        rowEntries.clear();
        lastOrderSig = '';
        rosterList.items = [];
        stateCard.kind = 'offline';
        stateCard.icon = 'wifi-off';
        stateCard.setAttribute('title', 'Offline');
        stateCard.description = 'Live agent status resumes automatically when the connection returns.';
        clearBtn.hidden = true;
      } else if (empty) {
        rowEntries.clear();
        lastOrderSig = '';
        rosterList.items = [];
        stateCard.kind = 'empty';
        stateCard.icon = 'bot';
        if (filtered) {
          stateCard.setAttribute('title', 'No matching agents');
          stateCard.description = 'Adjust or clear the current filter to see all agents.';
          clearBtn.hidden = false;
        } else {
          stateCard.setAttribute('title', 'No agents connected');
          stateCard.description = 'Agents appear here automatically as they spawn or register in the Store.';
          clearBtn.hidden = true;
        }
      } else if (!loading) {
        const interactive = !mobile && !coarse;
        const catKey = interactive ? catalogDigest(cat) : '';
        const keep = new Set<string>();
        const nextTokens: RosterToken[] = [];
        for (const row of vm.filtered) {
          keep.add(row.nodeId);
          const taskWork = resolveAgentTaskWork(row, vm.taskIndex);
          let entry = rowEntries.get(row.nodeId);
          if (!entry) {
            entry = { token: { nodeId: row.nodeId }, row, taskWork, handle: null };
            rowEntries.set(row.nodeId, entry);
          } else {
            entry.row = row;
            entry.taskWork = taskWork;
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
        if (rosterList.selectedKeys.length > 0) rosterList.selectedKeys = [];
      }

      if (pendingRosterFocus) {
        pendingRosterFocus = false;
        const targetEl = lastRosterFocus;
        const targetId = lastOpenedAgentId;
        lastRosterFocus = null;
        queueMicrotask(() => {
          if (sig.aborted || wrap.dataset['mode'] !== 'roster') return;
          if (targetEl && targetEl.isConnected && targetEl.offsetParent !== null) {
            targetEl.focus({ preventScroll: true });
            return;
          }
          if (targetId) {
            const row = findRosterFocusTarget(wrap, targetId);
            if (row && row.offsetParent !== null) row.focus({ preventScroll: true });
          }
        });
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
      icon: 'filter',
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
        const prevQ = vm.q;
        const nextStatus = typeof args['status'] === 'string' ? parseStatusFilter(args['status']) : prevStatus;
        const nextQ = typeof args['q'] === 'string' ? args['q'] : prevQ;
        const apply = (s: AgentStatusFilter, q: string): void => {
          filterInput.value = q;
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
    if (autoLoadCatalog) {
      void refreshCatalog();
      if (api.getRolePools) void refreshRolePools();
    }
  };
}

export const mountSwarmAgents: WidgetFactory = createSwarmAgentsFactory();
