// swarm.agents — Live attention-first agent roster page + detail drawer + cross-links to Omni-Chat & Quota (WORKBENCH.md §5.6).

import { type CommandSpec, type JsonSchema } from '@imp/core/dispatch.js';
import type { Capability } from '@imp/core/doors.js';
import { attachDrivable } from '@imp/core/drivable.js';
import { MISSING_VALUE, formatDate, formatRelativeTime } from '@imp/core/format.js';
import { computed, effect, signal } from '@imp/core/reactive.js';
import type { EdgeRecord } from '@imp/core/state.js';
import type { WidgetContext, WidgetFactory, WidgetManifest } from '@imp/core/widgets.js';
import { type AvatarStatus, type ImpAvatar, defineAvatar } from '@imp/components/avatar.js';
import { type BadgeTone, type ImpBadge, defineBadge } from '@imp/components/badge.js';
import { type ImpButton, defineButton } from '@imp/components/button.js';
import '@imp/components/drawer.js';
import type { ImpDrawer } from '@imp/components/drawer.js';
import { defineIcon } from '@imp/components/icon.js';
import { type ImpInput, type InputValueDetail, defineInput } from '@imp/components/input.js';
import { type ImpKpi, defineKpi } from '@imp/components/kpi.js';
import { type ImpList, type ListActivateDetail, defineList } from '@imp/components/list.js';
import { type ImpRow, defineRow } from '@imp/components/row.js';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card.js';
import {
  type ImpTable,
  type TableActivateDetail,
  type TableColumn,
  type TableSelectDetail,
  type TableSortDetail,
  type TableSortKey,
  defineTable,
} from '@imp/components/table.js';
import {
  type AgentState,
  type AgentStatusFilter,
  type ClassifiedAgent,
  type ClassifyAgentOptions,
  type GraphMessage,
  classifyAgentsMood,
  compareClassifiedAgents,
  filterAgents,
  projectAgents,
  projectStoreGraph,
  shortMessageId,
} from './graph.js';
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
  description: 'Live agent projection roster with attention sorting, instant filters, detail drawer, and Omni-Chat links.',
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

const STATE_TONE: Readonly<Record<AgentState, BadgeTone>> = {
  error: 'danger', throttled: 'danger', blocked: 'warn', stale: 'warn',
  working: 'ok', idle: 'neutral', offline: 'neutral',
};

const AVATAR_STATUS: Readonly<Record<AgentState, AvatarStatus>> = {
  error: 'busy', throttled: 'busy', blocked: 'busy', stale: 'idle',
  working: 'online', idle: 'idle', offline: 'offline',
};

const STATE_RANK: Readonly<Record<AgentState, number>> = {
  error: 0, throttled: 1, blocked: 2, stale: 3, working: 4, idle: 5, offline: 6,
};

function makeStateCell(doc: Document, agent: ClassifiedAgent): HTMLElement {
  const wrap = doc.createElement('span');
  wrap.className = 'swarm-agent-state';
  wrap.dataset['state'] = agent.state;

  const badge = doc.createElement('imp-badge') as ImpBadge;
  badge.variant = 'dot';
  badge.size = 'sm';
  badge.tone = STATE_TONE[agent.state];
  badge.textContent = agent.stateLabel;
  wrap.appendChild(badge);

  if (agent.attention && agent.attentionReason) {
    wrap.appendChild(Object.assign(doc.createElement('span'), {
      className: 'swarm-agent-reason',
      textContent: agent.attentionReason,
    }));
  }
  return wrap;
}

function sortAgents(rows: readonly ClassifiedAgent[], sort: readonly TableSortKey[]): readonly ClassifiedAgent[] {
  const top = sort[0];
  if (!top) return rows;
  const dir = top.dir === 'desc' ? -1 : 1;
  const copy = [...rows];
  copy.sort((a, b) => {
    let cmp = 0;
    switch (top.id) {
      case 'agent': cmp = a.id.localeCompare(b.id); break;
      case 'role': cmp = (a.role || '\uffff').localeCompare(b.role || '\uffff'); break;
      case 'state': cmp = STATE_RANK[a.state] - STATE_RANK[b.state]; break;
      case 'model': cmp = (a.model || '\uffff').localeCompare(b.model || '\uffff'); break;
      case 'activity': cmp = (a.activeForm || a.activitySummary || '\uffff').localeCompare(b.activeForm || b.activitySummary || '\uffff'); break;
      case 'lastActive': cmp = (a.lastActiveMs ?? -1) - (b.lastActiveMs ?? -1); break;
      default: break;
    }
    return cmp !== 0 ? cmp * dir : compareClassifiedAgents(a, b);
  });
  return copy;
}

export interface SwarmAgentsMountOptions extends ClassifyAgentOptions {
  readonly now?: () => number;
  readonly tickMs?: number;
  readonly getEdges?: () => readonly EdgeRecord[];
}

export function createSwarmAgentsFactory(mountOpts: SwarmAgentsMountOptions = {}): WidgetFactory {
  return (root: HTMLElement, ctx: WidgetContext): void => {
    defineKpi(); defineInput(); defineTable(); defineList(); defineRow();
    defineAvatar(); defineBadge(); defineButton(); defineIcon();
    defineStateCard();

    const doc = root.ownerDocument;
    const win = doc.defaultView;
    const sig = ctx.signal;
    const bus = acquireSwarmBus(doc, sig);
    const paramsSig = observeParams(ctx);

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
    win?.addEventListener('resize', () => { isMobile.value = (win.innerWidth || 1280) < 768; }, { passive: true, signal: sig });

    const wrap = doc.createElement('section');
    wrap.className = 'swarm-agents';
    wrap.dataset['surface'] = SWARM_AGENTS_KIND;
    wrap.setAttribute('aria-label', 'Agents');

    // Summary <imp-kpi> cards (Working, Needs attention, Idle) with tabular-nums and honest loading nulls.
    const kpiStrip = doc.createElement('div');
    kpiStrip.className = 'swarm-agents-kpis';
    const makeKpi = (key: string, label: string): ImpKpi => {
      const el = doc.createElement('imp-kpi') as ImpKpi;
      el.className = 'swarm-agents-kpi';
      el.dataset['kpi'] = key;
      el.label = label;
      return el;
    };
    const kpiWorking = makeKpi('working', 'Working');
    const kpiAttention = makeKpi('attention', 'Needs attention');
    const kpiIdle = makeKpi('idle', 'Idle');
    kpiStrip.append(kpiWorking, kpiAttention, kpiIdle);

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

    bar.append(pills, filterInput);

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

    const inspectedId = signal<string>('');
    const sortKeys = signal<readonly TableSortKey[]>([]);

    const setStatusFilter = (next: AgentStatusFilter): void => {
      navigateSwarm(doc, bus, ctx, { view: 'agents', status: next }, { replace: true });
    };
    const setQueryFilter = (next: string): void => {
      navigateSwarm(doc, bus, ctx, { view: 'agents', q: next }, { replace: true });
    };
    const openModelQuota = (model: string): void => {
      const slug = model.trim();
      if (!slug) return;
      inspectedId.value = '';
      // Push history entry so bottom-left `<-` Back returns to Agents with filter intact (WORKBENCH.md §5.6 & EC#4).
      navigateSwarm(doc, bus, ctx, { view: 'quota', tab: 'models', q: slug });
    };
    const jumpToAgentChat = (agent: ClassifiedAgent): void => {
      inspectedId.value = '';
      if (agent.activeThreadId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', thread: agent.activeThreadId, q: '' });
      } else if (agent.activeMessageId) {
        navigateSwarm(doc, bus, ctx, { view: 'chat', focus: agent.activeMessageId, q: '' });
      } else {
        navigateSwarm(doc, bus, ctx, { view: 'chat', q: `@${agent.id}` });
      }
    };
    const mentionAgent = (agent: ClassifiedAgent): void => {
      inspectedId.value = '';
      const text = `@${agent.id} `;
      bus.mentionDraft.value = { text, seq: (bus.mentionDraft.peek()?.seq ?? 0) + 1 };
      doc.dispatchEvent(new CustomEvent('swarm:insert-mention', { detail: { agentId: agent.id, text } }));
      void ctx.dispatch('workbench.omnibox.insert', { mention: agent.id }).then((r) => {
        if (!r.ok && r.code === 'E_NOT_FOUND') {
          void ctx.dispatch('workbench.omnibox.focus').then((r2) => {
            if (!r2.ok && r2.code === 'E_NOT_FOUND') void ctx.dispatch('omnibox.focus');
          });
        }
      });
    };
    const openDrawer = (agentId: string): void => {
      inspectedId.value = agentId.trim().replace(/^@/, '');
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

    // Desktop virtualized <imp-table> (WORKBENCH.md §5.6).
    const table = doc.createElement('imp-table') as ImpTable<ClassifiedAgent>;
    table.className = 'swarm-agents-table';
    table.rowKey = 'id';
    table.selection = 'single';
    table.rowHeight = 44;

    const columns: readonly TableColumn<ClassifiedAgent>[] = [
      {
        id: 'agent',
        header: 'Agent',
        width: 180,
        minWidth: 140,
        pin: 'start',
        sortable: true,
        cell: (row) => {
          const cell = doc.createElement('div');
          cell.className = 'swarm-agent-cell';
          const av = doc.createElement('imp-avatar') as ImpAvatar;
          av.size = 'sm';
          av.name = row.id;
          if (row.avatar) av.src = row.avatar;
          av.status = AVATAR_STATUS[row.state];
          cell.append(av, Object.assign(doc.createElement('span'), { className: 'swarm-agent-id', textContent: `@${row.id}` }));
          return cell;
        },
      },
      {
        id: 'role',
        header: 'Role',
        width: 112,
        minWidth: 88,
        sortable: true,
        cell: (row) => {
          if (!row.role) {
            return Object.assign(doc.createElement('span'), { className: 'swarm-agent-missing', textContent: MISSING_VALUE });
          }
          const b = doc.createElement('imp-badge') as ImpBadge;
          b.size = 'sm';
          b.tone = 'neutral';
          b.textContent = row.role;
          return b;
        },
      },
      {
        id: 'state',
        header: 'State',
        width: 210,
        minWidth: 150,
        sortable: true,
        cell: (row) => makeStateCell(doc, row),
      },
      {
        id: 'model',
        header: 'Model',
        width: 168,
        minWidth: 120,
        sortable: true,
        cell: (row) => {
          if (!row.model) {
            return Object.assign(doc.createElement('span'), { className: 'swarm-agent-missing', textContent: MISSING_VALUE });
          }
          const btn = doc.createElement('button');
          btn.type = 'button';
          btn.className = 'swarm-agent-link swarm-agent-model-link';
          btn.dataset['action'] = 'open-model-quota';
          btn.dataset['model'] = row.model;
          if (row.poolRisk) {
            const dot = doc.createElement('imp-badge') as ImpBadge;
            dot.variant = 'dot';
            dot.size = 'sm';
            dot.tone = row.poolRisk;
            dot.textContent = row.model;
            btn.appendChild(dot);
          } else {
            btn.textContent = row.model;
          }
          btn.addEventListener('click', (ev) => { ev.stopPropagation(); openModelQuota(row.model); }, { signal: sig });
          return btn;
        },
      },
      {
        id: 'activity',
        header: 'Activity',
        width: 'flex',
        minWidth: 200,
        sortable: true,
        cell: (row) => {
          const summary = row.activeForm || row.workingOn || row.activitySummary;
          const hasLink = Boolean(row.activeThreadId || row.activeMessageId);
          if (!summary && !hasLink) {
            return Object.assign(doc.createElement('span'), { className: 'swarm-agent-missing', textContent: MISSING_VALUE });
          }
          const cell = doc.createElement('div');
          cell.className = 'swarm-agent-activity';
          if (hasLink) {
            const link = doc.createElement('button');
            link.type = 'button';
            link.className = 'swarm-agent-link swarm-agent-activity-link';
            link.dataset['action'] = 'jump-agent-chat';
            link.dataset['agentId'] = row.id;
            const threadTag = row.activeThreadId ? `#${shortMessageId(row.activeThreadId)}` : '';
            link.textContent = summary && threadTag ? `${summary} · ${threadTag}` : (summary || threadTag);
            link.addEventListener('click', (ev) => { ev.stopPropagation(); jumpToAgentChat(row); }, { signal: sig });
            cell.appendChild(link);
          } else {
            cell.appendChild(Object.assign(doc.createElement('span'), { className: 'swarm-agent-activity-text', textContent: summary }));
          }
          return cell;
        },
      },
      {
        id: 'lastActive',
        header: 'Last active',
        width: 128,
        minWidth: 104,
        align: 'end',
        sortable: true,
        cell: (row) => {
          if (row.lastActiveMs === null) {
            return Object.assign(doc.createElement('span'), { className: 'swarm-agent-missing', textContent: MISSING_VALUE });
          }
          return Object.assign(doc.createElement('span'), {
            className: 'swarm-agent-num',
            textContent: formatRelativeTime(row.lastActiveMs, { now: nowSig.peek(), style: 'short' }),
            title: formatDate(row.lastActiveMs),
          });
        },
      },
      {
        id: 'actions',
        header: '',
        width: 84,
        minWidth: 84,
        align: 'end',
        cell: (row) => {
          const box = doc.createElement('div');
          box.className = 'swarm-agent-row-actions';

          const atBtn = doc.createElement('imp-button') as ImpButton;
          atBtn.variant = 'ghost';
          atBtn.size = 'sm';
          atBtn.iconOnly = true;
          atBtn.dataset['action'] = 'mention-agent';
          atBtn.dataset['agentId'] = row.id;
          atBtn.setAttribute('aria-label', `Mention @${row.id}`);
          atBtn.appendChild(makeIconEl(doc, 'send'));
          atBtn.addEventListener('click', (ev) => { ev.stopPropagation(); mentionAgent(row); }, { signal: sig });

          const infoBtn = doc.createElement('imp-button') as ImpButton;
          infoBtn.variant = 'ghost';
          infoBtn.size = 'sm';
          infoBtn.iconOnly = true;
          infoBtn.dataset['action'] = 'inspect-agent';
          infoBtn.dataset['agentId'] = row.id;
          infoBtn.setAttribute('aria-label', `Inspect @${row.id}`);
          infoBtn.appendChild(makeIconEl(doc, 'info'));
          infoBtn.addEventListener('click', (ev) => { ev.stopPropagation(); openDrawer(row.id); }, { signal: sig });

          box.append(atBtn, infoBtn);
          return box;
        },
      },
    ];
    table.columns = columns;

    // Mobile (< 768px) stacked <imp-list> of <imp-row> — 0px horizontal scroll down to 320px, >= 44px touch targets.
    const mobileList = doc.createElement('imp-list') as ImpList<ClassifiedAgent>;
    mobileList.className = 'swarm-agents-list';
    mobileList.selection = 'single';
    mobileList.setAttribute('aria-label', 'Agents');
    mobileList.itemKey = (row) => row.id;
    mobileList.renderItem = (row) => {
      const el = doc.createElement('imp-row') as ImpRow;
      el.className = 'swarm-agents-mobile-row';
      el.dataset['agentId'] = row.id;
      el.dataset['state'] = row.state;
      el.interactive = true;

      const av = doc.createElement('imp-avatar') as ImpAvatar;
      av.dataset['slot'] = 'leading';
      av.size = 'sm';
      av.name = row.id;
      if (row.avatar) av.src = row.avatar;
      av.status = AVATAR_STATUS[row.state];

      const body = doc.createElement('div');
      body.className = 'swarm-agents-mobile-main';
      body.appendChild(Object.assign(doc.createElement('span'), { className: 'swarm-agent-id', textContent: `@${row.id}` }));
      const sub = [
        row.attention ? row.attentionReason : '',
        row.activeForm || row.activitySummary,
        row.role,
        row.lastActiveMs !== null ? formatRelativeTime(row.lastActiveMs, { now: nowSig.peek(), style: 'short' }) : '',
      ].filter(Boolean).join(' · ') || MISSING_VALUE;
      body.appendChild(Object.assign(doc.createElement('span'), { className: 'swarm-agents-mobile-sub', textContent: sub }));

      const badge = doc.createElement('imp-badge') as ImpBadge;
      badge.dataset['slot'] = 'trailing';
      badge.variant = 'dot';
      badge.size = 'sm';
      badge.tone = STATE_TONE[row.state];
      badge.textContent = row.stateLabel;

      el.append(av, body, badge);
      return el;
    };

    // Row-click <imp-drawer side="end"> detail drawer (profile, tags, recent messages, 2-way model override, 1-way Stop agent).
    const drawer = doc.createElement('imp-drawer') as ImpDrawer;
    drawer.className = 'swarm-agent-drawer';
    drawer.side = 'end';
    drawer.setAttribute('aria-label', 'Agent details');
    const drawerBody = doc.createElement('div');
    drawerBody.className = 'swarm-agent-detail';
    drawer.appendChild(drawerBody);

    wrap.append(kpiStrip, bar, stateCard, table, mobileList, drawer);
    root.replaceChildren(wrap);

    table.addEventListener('imp-sort', (e: Event) => {
      sortKeys.value = (e as CustomEvent<TableSortDetail>).detail.sort;
    }, { signal: sig });
    table.addEventListener('imp-select', (e: Event) => {
      const id = (e as CustomEvent<TableSelectDetail>).detail.keys[0];
      if (id) openDrawer(id);
    }, { signal: sig });
    table.addEventListener('imp-action', (e: Event) => {
      const d = (e as CustomEvent<TableActivateDetail>).detail;
      if (d.id === 'activate' && d.itemKey) openDrawer(d.itemKey);
    }, { signal: sig });
    mobileList.addEventListener('imp-activate', (e: Event) => {
      const d = (e as CustomEvent<ListActivateDetail<ClassifiedAgent>>).detail;
      if (d.key) openDrawer(d.key);
    }, { signal: sig });

    let drawerSyncing = false;
    drawer.addEventListener('imp-close', () => {
      if (!drawerSyncing) {
        inspectedId.value = '';
        if (bus.route.peek().focus) navigateSwarm(doc, bus, ctx, { focus: '' }, { replace: true });
      }
    }, { signal: sig });

    const actorsQuery = queryNodes(ctx.state, undefined, sig, ['actor', 'agent']);
    const msgQuery = queryNodes(ctx.state, ['message'], sig);

    const viewModel = computed(() => {
      const aq = actorsQuery.value;
      const mq = msgQuery.value;
      const params = paramsSig.value;
      const route = bus.route.value;
      const pNow = typeof params['now'] === 'number' && Number.isFinite(params['now']) ? params['now'] : null;
      const nowMs = pNow ?? nowSig.value;
      const staleAfterMs = typeof params['staleAfterMs'] === 'number' ? params['staleAfterMs'] : mountOpts.staleAfterMs;
      const offlineTtlMs = typeof params['offlineTtlMs'] === 'number' ? params['offlineTtlMs'] : mountOpts.offlineTtlMs;

      const edges = collectGraphEdges(ctx.state, mq.items, aq.items, undefined, mountOpts.getEdges);
      const graph = projectStoreGraph(mq.items, edges);
      const all = projectAgents(aq.items, edges, nowMs, {
        ...(staleAfterMs !== undefined ? { staleAfterMs } : {}),
        ...(offlineTtlMs !== undefined ? { offlineTtlMs } : {}),
        activityById: graph.agentActivityById,
      });
      const mood = classifyAgentsMood(all, nowMs);

      const status = parseStatusFilter(readRouteParam(params, route, 'status', 'all'));
      const q = readRouteParam(params, route, 'q', '');
      const filtered = sortAgents(filterAgents(all, status, q), sortKeys.value);

      const focus = readRouteParam(params, route, 'focus', '').replace(/^@/, '');
      const selKey = inspectedId.value || focus;
      const selected = selKey ? (all.find((a) => a.id === selKey || a.nodeId === selKey) ?? null) : null;
      const recent: GraphMessage[] = [];
      if (selected) {
        for (const mid of selected.recentMessageIds.slice(0, 6)) {
          const m = graph.messagesById.get(mid);
          if (m) recent.push(m);
        }
      }

      return { all, mood, status, q, filtered, selected, recent, completeness: aq.completeness, nowMs };
    });

    let lastRenderedDrawerKey = '';
    const renderDrawer = (
      agent: ClassifiedAgent,
      recent: readonly GraphMessage[],
      nowMs: number,
    ): void => {
      drawerBody.replaceChildren();

      const head = doc.createElement('header');
      head.className = 'swarm-agent-detail-head';
      const av = doc.createElement('imp-avatar') as ImpAvatar;
      av.size = 'md';
      av.name = agent.id;
      if (agent.avatar) av.src = agent.avatar;
      av.status = AVATAR_STATUS[agent.state];

      const titles = doc.createElement('div');
      titles.className = 'swarm-agent-detail-titles';
      titles.append(
        Object.assign(doc.createElement('h2'), { className: 'swarm-agent-detail-name', textContent: `@${agent.id}` }),
        makeStateCell(doc, agent),
      );
      const subBits = [agent.role, agent.host].filter(Boolean);
      if (subBits.length > 0) {
        titles.appendChild(Object.assign(doc.createElement('p'), { className: 'swarm-agent-detail-meta', textContent: subBits.join(' · ') }));
      }
      head.append(av, titles);
      drawerBody.appendChild(head);

      const actions = doc.createElement('div');
      actions.className = 'swarm-agent-detail-actions';

      const atBtn = doc.createElement('imp-button') as ImpButton;
      atBtn.variant = 'secondary';
      atBtn.size = 'sm';
      atBtn.dataset['action'] = 'drawer-mention';
      atBtn.append(makeIconEl(doc, 'send'), doc.createTextNode('Mention'));
      atBtn.addEventListener('click', () => mentionAgent(agent), { signal: sig });

      const chatBtn = doc.createElement('imp-button') as ImpButton;
      chatBtn.variant = 'secondary';
      chatBtn.size = 'sm';
      chatBtn.dataset['action'] = 'drawer-jump-chat';
      chatBtn.append(
        makeIconEl(doc, 'message-circle'),
        doc.createTextNode(agent.activeThreadId ? `Thread #${shortMessageId(agent.activeThreadId)}` : 'View in Chat'),
      );
      chatBtn.addEventListener('click', () => jumpToAgentChat(agent), { signal: sig });

      actions.append(atBtn, chatBtn);
      drawerBody.appendChild(actions);

      const dl = doc.createElement('dl');
      dl.className = 'swarm-agent-detail-kv';
      const addKv = (term: string, content: string | HTMLElement): void => {
        const dd = doc.createElement('dd');
        if (typeof content === 'string') dd.textContent = content; else dd.appendChild(content);
        dl.append(Object.assign(doc.createElement('dt'), { textContent: term }), dd);
      };

      addKv('Current work', agent.activeForm || agent.workingOn || MISSING_VALUE);
      if (agent.model) {
        const mLink = Object.assign(doc.createElement('button'), {
          type: 'button',
          className: 'swarm-agent-link',
          textContent: agent.model,
        });
        mLink.dataset['action'] = 'drawer-model-quota';
        mLink.addEventListener('click', () => openModelQuota(agent.model), { signal: sig });
        addKv('Model', mLink);
      } else {
        addKv('Model', MISSING_VALUE);
      }
      addKv(
        'Last active',
        agent.lastActiveMs !== null ? formatRelativeTime(agent.lastActiveMs, { now: nowMs }) : MISSING_VALUE,
      );
      if (agent.host) addKv('Host', agent.host);
      drawerBody.appendChild(dl);

      const visibleTags = agent.tags.filter((t) => t !== 'actor' && t !== 'agent' && !t.startsWith('wl:'));
      if (visibleTags.length > 0) {
        const tagRow = doc.createElement('div');
        tagRow.className = 'swarm-agent-detail-tags';
        for (const t of visibleTags) {
          const b = doc.createElement('imp-badge') as ImpBadge;
          b.size = 'sm';
          b.tone = 'neutral';
          b.textContent = t;
          tagRow.appendChild(b);
        }
        drawerBody.appendChild(tagRow);
      }

      const sec = doc.createElement('section');
      sec.className = 'swarm-agent-recent';
      sec.appendChild(Object.assign(doc.createElement('h3'), { className: 'swarm-agent-section-title', textContent: 'Recent activity' }));
      if (recent.length === 0) {
        sec.appendChild(Object.assign(doc.createElement('p'), { className: 'swarm-agent-empty-note', textContent: 'No recent messages.' }));
      } else {
        const list = doc.createElement('div');
        list.className = 'swarm-agent-recent-list';
        for (const m of recent) {
          const item = doc.createElement('button');
          item.type = 'button';
          item.className = 'swarm-agent-recent-item';
          item.dataset['messageId'] = m.id;
          const preview = m.body.replace(/\s+/g, ' ').trim().slice(0, 120) || '(attachment)';
          item.append(
            Object.assign(doc.createElement('span'), { className: 'swarm-agent-recent-text', textContent: preview }),
            Object.assign(doc.createElement('span'), {
              className: 'swarm-agent-recent-time',
              textContent: formatRelativeTime(m.createdAt, { now: nowMs, style: 'short' }),
            }),
          );
          item.addEventListener('click', () => {
            inspectedId.value = '';
            navigateSwarm(doc, bus, ctx, {
              view: 'chat',
              focus: m.id,
              ...(m.rootId ? { thread: m.rootId } : {}),
              q: '',
            });
          }, { signal: sig });
          list.appendChild(item);
        }
        sec.appendChild(list);
      }
      drawerBody.appendChild(sec);
    };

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
          selectedAgent: vm.selected?.id ?? null,
          mobile: isMobile.peek(),
        };
      },
    }, { signal: sig });

    effect(() => {
      const vm = viewModel.value;
      const mobile = isMobile.value;
      const syncPhase = ctx.state.sync?.value.phase ?? 'live';
      const offline = syncPhase === 'offline';
      const c = vm.mood.counts;
      const offlineEmpty = vm.all.length === 0 && (offline || vm.completeness === 'stale-offline');
      const loading = vm.all.length === 0 && vm.completeness !== 'complete' && !offlineEmpty;

      kpiWorking.value = loading ? null : c.working;
      kpiAttention.value = loading ? null : c.attention;
      kpiAttention.dataset['alert'] = c.attention > 0 ? 'true' : 'false';
      kpiIdle.value = loading ? null : c.idle;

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

      const filtered = vm.status !== 'all' || vm.q.trim().length > 0;
      const empty = !loading && !offlineEmpty && vm.filtered.length === 0;

      stateCard.hidden = !offlineEmpty && !empty;
      table.hidden = loading || offlineEmpty || empty || mobile;
      mobileList.hidden = loading || offlineEmpty || empty || !mobile;

      if (offlineEmpty) {
        stateCard.kind = 'offline';
        stateCard.icon = 'wifi-off';
        stateCard.setAttribute('title', 'Offline');
        stateCard.description = 'Live agent status resumes automatically when the connection returns.';
        clearBtn.hidden = true;
      } else if (empty) {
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
        if (mobile) {
          mobileList.items = vm.filtered;
          mobileList.selectedKeys = vm.selected ? [vm.selected.id] : [];
        } else {
          table.rows = vm.filtered;
          table.selectedKeys = vm.selected ? [vm.selected.id] : [];
        }
      }

      drawerSyncing = true;
      try {
        if (vm.selected) {
          const dKey = `${vm.selected.id}:${vm.selected.version}:${vm.selected.state}:${vm.selected.attentionReason}:${vm.selected.model}:${vm.recent.length}:${offline}`;
          if (dKey !== lastRenderedDrawerKey) {
            lastRenderedDrawerKey = dKey;
            renderDrawer(vm.selected, vm.recent, vm.nowMs);
          }
          if (!drawer.open) drawer.open = true;
        } else {
          lastRenderedDrawerKey = '';
          if (drawer.open) drawer.open = false;
        }
      } finally {
        drawerSyncing = false;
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
      description: 'Opens the detail drawer for an agent in the live Agents roster.',
      category: 'Agents',
      icon: 'info',
      door: 'read',
      capabilities: ['ui.select', 'state.read'],
      argsSchema: agentIdSchema,
      run: (args) => {
        const a = requireAgent(args['agentId']);
        openDrawer(a.id);
        return { agentId: a.id, state: a.state };
      },
    };

    const closeCmd: CommandSpec = {
      id: 'swarm.agent.close',
      title: 'Close agent details',
      description: 'Closes the open agent detail drawer and restores roster focus.',
      category: 'Agents',
      icon: 'x',
      door: 'two-way',
      capabilities: ['ui.select'],
      argsSchema: { type: 'object', additionalProperties: false },
      run: () => {
        const prev = inspectedId.peek();
        inspectedId.value = '';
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
        mentionAgent(a);
        return { agentId: a.id, insertText: `@${a.id} ` };
      },
    };

    for (const cmd of [filterCmd, inspectCmd, closeCmd, jumpCmd, mentionCmd]) {
      ctx.registerCommand(cmd);
    }
  };
}

export const mountSwarmAgents: WidgetFactory = createSwarmAgentsFactory();
