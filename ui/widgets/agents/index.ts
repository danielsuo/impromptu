import {
  createBadge,
  createButton,
  createDetailKV,
  createFeedComposer,
  createKpiStrip,
  createStateCard,
  createToolbar,
  type ImpFeedComposer,
} from '@imp/components';
import {
  animateHeight,
  attachPullToRefresh,
  createPullToRefreshStatus,
} from '@imp/motion';
import {
  agentKey,
  confirmAndDeleteAgents,
  createWorkerAgent,
  runBulkAgentAction,
} from './actions';
import {
  DONE_NODE_STATUSES,
  agentLastSeenMs,
  agentMatchesQuery,
  agentStatusBucket,
  agentStatusText,
  buildStatusGroupSpec,
  classifyAgentAttention,
  formatPickerTriggerFallback,
  reconcileKeyedChildren,
  resolveStoreAgentUsageSummary,
} from './groups';
import {ensureAgentsStyles} from './styles';
import type {
  AgentStatusBucket,
  AgentsHostAdapter,
  AmPaneState,
  OptimisticModelEntry,
  OptimisticSelectionEntry,
  OptimisticStatusEntry,
} from './types';

export {agentLastSeenMs} from './groups';
export {ensureAgentsStyles} from './styles';
export type {
  AgentAttentionInfo,
  AgentHeadroom,
  AgentStatusBucket,
  AgentsHostAdapter,
  AmPaneState,
  BulkApiResponse,
  ModelPickerAdapter,
} from './types';

export interface AgentsFeatureHandle {
  lastSeenMs: (a: AgentSummary) => number;
  renderAgentManager: (
    body: HTMLElement,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ) => void;
  renderAgentDetail: (
    body: HTMLElement,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ) => void;
}

const amPaneStates = new Map<string, AmPaneState>();
const IDLE_RELTIME_REFRESH_MS = 15_000;
const amRenderMemo = new WeakMap<
  HTMLElement,
  {
    st: StoreState;
    agentsRef: StoreState['agents'];
    nodesRef: StoreState['nodes'];
    edgesRef: StoreState['edges'];
    switchRef: StoreState['switch_plan'];
    convRef: StoreState['conversation'];
    usageRef: StoreState['usage_summary'];
    quotaRef: StoreState['quota_buckets'];
    modelsRef: StoreState['models'];
    storesRef: StoreState['mounted_stores'];
    activeStoreId: StoreState['active_store_id'];
    swarmOnline: StoreState['swarm_online'];
    defaultModel: StoreState['default_model'];
    isWarm: StoreState['is_warm_snapshot'];
    selId: string;
    storeScope: string;
    agentsLen: number;
    at: number;
  }
>();
const optimisticModels = new Map<string, OptimisticModelEntry>();
const optimisticStatuses = new Map<string, OptimisticStatusEntry>();
const optimisticSelections = new Map<string, OptimisticSelectionEntry>();
const steeringAgents = new Set<string>();
const mountedDetailRefreshers = new Map<HTMLElement, () => void>();
const ptrHandles = new WeakMap<HTMLElement, PullToRefreshHandle>();
const registeredHosts = new WeakSet<AgentsHostAdapter>();

function getAmState(paneId: string): AmPaneState {
  let s = amPaneStates.get(paneId);
  if (!s) {
    s = {
      selected: new Set<string>(),
      query: '',
      collapsedGroups: new Set<string>(),
      modelDrafts: new Map<string, string>(),
      inFlight: new Map<string, string>(),
      bulkTargetModel: '',
      bulkBusy: false,
      bulkResult: null,
      createPrincipal: '',
      createRole: 'worker',
      createModel: '',
      createStoreId: '',
      showCreateForm: false,
    };
    amPaneStates.set(paneId, s);
  }
  return s;
}

function notifyDetailWidgets(): void {
  for (const [body, fn] of Array.from(mountedDetailRefreshers.entries())) {
    if (!body.isConnected) {
      mountedDetailRefreshers.delete(body);
      continue;
    }
    fn();
  }
}

function resolveAgentsSelection(
  pane: TmuxPane,
  agents: AgentSummary[],
): string {
  const rawSpec =
    pane.spec && typeof pane.spec.agent_id === 'string'
      ? pane.spec.agent_id
      : '';
  const opt = optimisticSelections.get(pane.id);
  if (opt) {
    if (
      rawSpec === opt.selectedId ||
      (rawSpec !== opt.rawAtClick && rawSpec !== '')
    ) {
      optimisticSelections.delete(pane.id);
    } else {
      return opt.selectedId;
    }
  }
  return rawSpec || (agents[0] && agents[0].id) || '';
}

function modelSlugsFromState(st: StoreState): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const m of st.models || []) {
    const slug =
      typeof m === 'string' ? m : String(m.slug || m.id || m.name || '');
    if (slug && !seen.has(slug)) {
      seen.add(slug);
      out.push(slug);
    }
  }
  if (st.default_model && !seen.has(st.default_model))
    out.unshift(st.default_model);
  return out;
}

function isTargetStoreOnline(
  st: StoreState,
  targetStoreId: string,
  defaultOnline: boolean,
): boolean {
  const stores = Array.isArray(st.mounted_stores) ? st.mounted_stores : [];
  const hit = targetStoreId
    ? stores.find((ms) => ms.store_id === targetStoreId)
    : undefined;
  if (
    hit &&
    typeof (hit as {swarm_online?: boolean}).swarm_online === 'boolean'
  ) {
    return Boolean((hit as {swarm_online?: boolean}).swarm_online);
  }
  if (hit && st.active_store_id && hit.store_id !== st.active_store_id)
    return true;
  return defaultOnline;
}

function syncAmCreateControls(
  host: AgentsHostAdapter,
  st: StoreState,
  amState: AmPaneState,
  modelSel: HTMLSelectElement,
  storeSel: HTMLSelectElement,
  createBtn: HTMLButtonElement | null,
  swarmOnline: boolean,
): void {
  const models = modelSlugsFromState(st);
  const modelsSig = `${st.default_model || ''}|${models.join(',')}`;
  if (modelSel.dataset.amModelsSig !== modelsSig) {
    modelSel.dataset.amModelsSig = modelsSig;
    const prevM = amState.createModel || modelSel.value;
    modelSel.innerHTML = '';
    modelSel.appendChild(
      host.el('option', {value: ''}, `Model: ${st.default_model || 'default'}`),
    );
    for (const m of models)
      modelSel.appendChild(host.el('option', {value: m}, m));
    if (prevM && models.includes(prevM)) {
      modelSel.value = prevM;
      amState.createModel = prevM;
    }
  }
  const stores = Array.isArray(st.mounted_stores) ? st.mounted_stores : [];
  const storesSig = `${stores.map((ms) => ms.store_id).join(',')}|${amState.createStoreId ? '' : st.active_store_id || ''}`;
  if (storeSel.dataset.amStoresSig !== storesSig) {
    storeSel.dataset.amStoresSig = storesSig;
    const prevS = amState.createStoreId || storeSel.value;
    storeSel.innerHTML = '';
    for (const ms of stores)
      storeSel.appendChild(
        host.el('option', {value: ms.store_id}, `@${ms.store_id}`),
      );
    storeSel.hidden = stores.length <= 1;
    if (prevS && stores.some((ms) => ms.store_id === prevS)) {
      storeSel.value = prevS;
      amState.createStoreId = prevS;
    } else if (st.active_store_id) {
      storeSel.value = st.active_store_id;
    }
  }
  if (createBtn) {
    const targetId = storeSel.value || st.active_store_id || '';
    const online = isTargetStoreOnline(st, targetId, swarmOnline);
    const nextClass = online
      ? 'imp-btn is-primary w-btn-primary'
      : 'imp-btn am-btn-muted';
    if (createBtn.className !== nextClass) createBtn.className = nextClass;
    const nextDisabled = online ? 'false' : 'true';
    if (createBtn.getAttribute('aria-disabled') !== nextDisabled) {
      createBtn.setAttribute('aria-disabled', nextDisabled);
    }
    const nextTitle = online
      ? 'Create worker in selected Store'
      : 'Start root supervisor or switch to an active store before creating workers';
    if (createBtn.title !== nextTitle) createBtn.title = nextTitle;
  }
}

function createAmCreateForm(
  host: AgentsHostAdapter,
  amState: AmPaneState,
  errHost: HTMLElement,
): HTMLFormElement {
  const form = host.el('form', {class: 'w-inline-form', 'data-am-create': '1'});
  form.hidden = !amState.showCreateForm;
  const nameIn = host.el('input', {
    type: 'text',
    placeholder: 'Principal (auto workerN)',
    'aria-label': 'Agent principal name',
    'data-am-principal': '1',
    value: amState.createPrincipal,
    style: 'flex:1;min-width:130px;',
  });
  nameIn.oninput = () => {
    amState.createPrincipal = nameIn.value;
  };
  const roleSel = host.el('select', {
    'aria-label': 'Agent role',
    'data-am-role': '1',
  });
  for (const r of ['worker', 'lead', 'reviewer', 'chat'])
    roleSel.appendChild(host.el('option', {value: r}, `Role: ${r}`));
  roleSel.value = amState.createRole || 'worker';
  roleSel.onchange = () => {
    amState.createRole = roleSel.value;
  };
  const modelSel = host.el('select', {
    'aria-label': 'Agent model',
    'data-am-create-model': '1',
  });
  modelSel.onchange = () => {
    amState.createModel = modelSel.value;
  };
  const storeSel = host.el('select', {
    'aria-label': 'Target store',
    'data-am-store': '1',
  });
  const createBtn = host.el(
    'button',
    {
      type: 'submit',
      class: 'imp-btn is-primary w-btn-primary',
      'data-action': 'create-worker',
    },
    '+ Create worker',
  );
  storeSel.onchange = () => {
    amState.createStoreId = storeSel.value;
    errHost.hidden = true;
    errHost.textContent = '';
    const st = host.state();
    const online = isTargetStoreOnline(
      st,
      storeSel.value,
      Boolean(st.swarm_online),
    );
    createBtn.className = online
      ? 'imp-btn is-primary w-btn-primary'
      : 'imp-btn am-btn-muted';
    createBtn.setAttribute('aria-disabled', online ? 'false' : 'true');
  };
  form.onsubmit = async (e: SubmitEvent) => {
    e.preventDefault();
    createBtn.disabled = true;
    errHost.hidden = true;
    errHost.textContent = '';
    try {
      const payload: Record<string, string> = {role: roleSel.value || 'worker'};
      const principal = nameIn.value.trim();
      const targetStore = storeSel.value || host.state().active_store_id || '';
      if (principal) payload.principal = principal;
      if (modelSel.value) payload.model = modelSel.value;
      if (targetStore) payload.store_id = targetStore;
      const r = await createWorkerAgent(host, payload);
      if (r.ok) {
        nameIn.value = '';
        amState.createPrincipal = '';
        host.toast(
          `Requested worker ${r.data?.principal || principal || 'new'}`,
          'ok',
        );
        void host.refresh();
      } else {
        const msg =
          r.data?.error ||
          `Create worker failed (HTTP ${r.status || 'network'})`;
        errHost.textContent = msg;
        errHost.hidden = false;
        host.toast(msg, 'err');
      }
    } finally {
      createBtn.disabled = false;
    }
  };
  form.append(nameIn, roleSel, modelSel, storeSel, createBtn);
  return form;
}

function renderAgentManagerList(
  host: AgentsHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const st = host.state();
  const amState = getAmState(pane.id);
  const agents = Array.isArray(st.agents) ? st.agents : [];
  let liveCount = 0;
  const bucketOf = new Map<AgentSummary, AgentStatusBucket>();
  const attentionList: AgentSummary[] = [];
  let workingCount = 0;
  let waitingCount = 0;
  let stoppedCount = 0;
  for (const a of agents) {
    if (!a.offline && !a.stale) liveCount++;
    const b = agentStatusBucket(host, a, st);
    bucketOf.set(a, b);
    if (b === 'attention') attentionList.push(a);
    else if (b === 'working') workingCount++;
    else if (b === 'waiting') waitingCount++;
    else stoppedCount++;
  }
  const attentionCount = attentionList.length;
  const attentionHasErr = attentionList.some(
    (a) => classifyAgentAttention(host, a, st).isError,
  );
  const swarmOnline =
    typeof st.swarm_online === 'boolean'
      ? st.swarm_online
      : agents.length === 0 || liveCount > 0;

  const summaryHost = body.querySelector<HTMLElement>('[data-am-summary]')!;
  const offlineNote = body.querySelector<HTMLElement>(
    '[data-am-offline-note]',
  )!;
  const listHost = body.querySelector<HTMLElement>('[data-am-list]')!;
  const bulkBar = body.querySelector<HTMLElement>('[data-am-bulk-bar]')!;
  const bulkCountEl = body.querySelector<HTMLElement>('[data-am-sel-count]')!;
  const bulkResEl = body.querySelector<HTMLElement>('[data-am-bulk-result]')!;

  syncAmCreateControls(
    host,
    st,
    amState,
    body.querySelector<HTMLSelectElement>('[data-am-create-model]')!,
    body.querySelector<HTMLSelectElement>('[data-am-store]')!,
    body.querySelector<HTMLButtonElement>('[data-action="create-worker"]'),
    swarmOnline,
  );

  const createForm = body.querySelector<HTMLFormElement>('[data-am-create]');
  const nextCreateHidden = !amState.showCreateForm;
  if (createForm && createForm.hidden !== nextCreateHidden)
    createForm.hidden = nextCreateHidden;
  const toggleCreateBtn = body.querySelector<HTMLButtonElement>(
    '[data-action="toggle-create-worker"]',
  );
  if (toggleCreateBtn) {
    const nextExp = amState.showCreateForm ? 'true' : 'false';
    if (toggleCreateBtn.getAttribute('aria-expanded') !== nextExp) {
      toggleCreateBtn.setAttribute('aria-expanded', nextExp);
    }
    const nextCls = swarmOnline
      ? 'imp-btn imp-btn-tonal imp-btn-sm am-create-toggle'
      : 'imp-btn imp-btn-tonal imp-btn-sm am-create-toggle am-btn-muted';
    if (toggleCreateBtn.className !== nextCls)
      toggleCreateBtn.className = nextCls;
    const nextTitle = swarmOnline
      ? 'Show or hide new worker form'
      : 'Supervisor offline — start root supervisor or select another store in form';
    if (toggleCreateBtn.title !== nextTitle) toggleCreateBtn.title = nextTitle;
  }

  const validKeys = new Set(agents.map(agentKey));
  for (const sk of Array.from(amState.selected))
    if (!validKeys.has(sk)) amState.selected.delete(sk);

  const summarySig = `${liveCount}|${agents.length}|${attentionCount}|${attentionHasErr ? 1 : 0}|${workingCount}|${waitingCount}|${stoppedCount}|${swarmOnline ? 1 : 0}|${st.default_model || ''}`;
  if (
    summaryHost.dataset.amSummarySig !== summarySig ||
    summaryHost.childElementCount === 0
  ) {
    summaryHost.dataset.amSummarySig = summarySig;
    summaryHost.innerHTML = '';
    const kpis: KpiItemConfig[] = [];
    if (attentionCount > 0) {
      kpis.push({
        label: 'Needs attention',
        value: host.fmtNumber(attentionCount),
        tone: attentionHasErr ? 'bad' : 'warn',
      });
    }
    kpis.push(
      {
        label: 'Agents',
        value: `${host.fmtNumber(liveCount)}/${host.fmtNumber(agents.length)}`,
        delta:
          agents.length === 0
            ? `0/0 live${st.default_model ? ` · default: ${st.default_model}` : ''}`
            : st.default_model
              ? `Default: ${st.default_model}`
              : undefined,
        tone: liveCount > 0 ? 'ok' : 'default',
      },
      {label: 'Working', value: host.fmtNumber(workingCount), tone: 'ok'},
      {label: 'Waiting', value: host.fmtNumber(waitingCount), tone: 'accent'},
      {label: 'Stopped', value: host.fmtNumber(stoppedCount), tone: 'default'},
    );
    if (!swarmOnline)
      kpis.push({
        label: 'Supervisor',
        value: 'Offline',
        delta: 'no supervisor',
        tone: 'warn',
      });
    const stripEl = createKpiStrip({items: kpis});
    stripEl.dataset.kpiCount = String(kpis.length);
    summaryHost.appendChild(stripEl);
  }
  const nextOfflineHidden = swarmOnline || agents.length === 0;
  if (offlineNote.hidden !== nextOfflineHidden)
    offlineNote.hidden = nextOfflineHidden;
  if (!swarmOnline && agents.length > 0) {
    const staleCount = attentionList.filter(
      (a) => classifyAgentAttention(host, a, st).kind === 'stale',
    ).length;
    const nextNote =
      staleCount > 0
        ? `No live swarm supervisor — ${host.fmtNumber(staleCount)} ${staleCount === 1 ? 'agent' : 'agents'} stale (no heartbeat). Start swarm (imp --ui spawn --keep-alive) or switch stores.`
        : 'No live swarm supervisor on this Store — start swarm (imp --ui spawn --keep-alive) or switch stores.';
    if (offlineNote.textContent !== nextNote)
      offlineNote.textContent = nextNote;
  }

  const visibleAgents = agents.filter((a) =>
    agentMatchesQuery(host, a, st, amState.query),
  );
  const selectedVisible = agents.filter((a) =>
    amState.selected.has(agentKey(a)),
  );
  const nextBulkHidden = selectedVisible.length === 0;
  if (bulkBar.hidden !== nextBulkHidden) bulkBar.hidden = nextBulkHidden;
  const nextBulkCount = `${selectedVisible.length} selected`;
  if (bulkCountEl.textContent !== nextBulkCount)
    bulkCountEl.textContent = nextBulkCount;
  for (const btn of Array.from(
    body.querySelectorAll<HTMLButtonElement>('[data-am-bulk-action]'),
  )) {
    const nextDis = amState.bulkBusy || selectedVisible.length === 0;
    if (btn.disabled !== nextDis) btn.disabled = nextDis;
  }
  if (amState.bulkResult) {
    if (bulkResEl.hidden) bulkResEl.hidden = false;
    const nextCls = `am-bulk-res ${amState.bulkResult.ok ? 'ok' : 'err'}`;
    if (bulkResEl.className !== nextCls) bulkResEl.className = nextCls;
    const txtEl = bulkResEl.querySelector<HTMLElement>(
      '[data-am-bulk-result-text]',
    );
    if (txtEl && txtEl.textContent !== amState.bulkResult.text)
      txtEl.textContent = amState.bulkResult.text;
  } else {
    if (!bulkResEl.hidden) bulkResEl.hidden = true;
  }

  if (!agents.length || !visibleAgents.length) {
    const emptySig = `${agents.length === 0 ? 'none' : 'nomatch'}|${swarmOnline ? 1 : 0}|${amState.query}`;
    if (
      listHost.dataset.amEmptySig === emptySig &&
      listHost.childElementCount > 0
    ) {
      return;
    }
    listHost.dataset.amEmptySig = emptySig;
    listHost.innerHTML = '';
    const emptyMsg = !agents.length
      ? swarmOnline
        ? 'No agents registered in this Store. Use "+ New worker" above or switch stores in the window bar.'
        : 'No agents registered in this Store. Start root imp --ui spawn --keep-alive on this Store or switch to an active store before creating workers.'
      : `No agents match "${amState.query}".`;
    listHost.appendChild(
      createStateCard({
        state: 'empty',
        title: !agents.length ? 'No agents registered' : 'No matching agents',
        message: emptyMsg,
        ...(amState.query
          ? {
              actionLabel: 'Clear filter',
              onAction: () => {
                amState.query = '';
                const fIn =
                  body.querySelector<HTMLInputElement>('[data-am-filter]');
                if (fIn) fIn.value = '';
                renderAgentManagerList(host, body, pane, ctx);
              },
            }
          : {}),
      }),
    );
    return;
  }

  delete listHost.dataset.amEmptySig;
  const selId = resolveAgentsSelection(pane, agents);
  const rerender = (): void => {
    amRenderMemo.delete(body);
    renderAgentManagerList(host, body, pane, ctx);
  };
  const onSelectAgent = (pid: string, aid: string, rawSpec: string): void => {
    if (!aid) optimisticSelections.delete(pid);
    else
      optimisticSelections.set(pid, {
        selectedId: aid,
        prevId: selId,
        rawAtClick: rawSpec,
      });
  };
  const visAttention = visibleAgents.filter(
    (a) => bucketOf.get(a) === 'attention',
  );
  const visAttErr = visAttention.some(
    (a) => classifyAgentAttention(host, a, st).isError,
  );
  const statusSections: Array<{
    key: AgentStatusBucket;
    label: string;
    state: string;
    hasError?: boolean;
  }> = [
    {
      key: 'attention',
      label: 'Needs Attention',
      state: visAttErr ? 'error' : 'blocked',
      hasError: visAttErr,
    },
    {key: 'working', label: 'Working', state: 'working'},
    {key: 'waiting', label: 'Waiting / Idle', state: 'idle'},
    {key: 'stopped', label: 'Offline / Stopped', state: 'offline'},
  ];
  const statusSpecs = statusSections
    .map((sec) => ({
      sec,
      inStatus: visibleAgents.filter((a) => bucketOf.get(a) === sec.key),
    }))
    .filter((x) => x.inStatus.length > 0)
    .map((x) =>
      buildStatusGroupSpec(
        host,
        x.sec,
        x.inStatus,
        st,
        selId,
        amState,
        pane,
        ctx,
        onSelectAgent,
        rerender,
      ),
    );
  reconcileKeyedChildren(listHost, statusSpecs);
}

function createAmToolbar(
  host: AgentsHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
  amState: AmPaneState,
): HTMLElement {
  const toolbar = host.el('div', {
    class: 'am-toolbar',
    'data-am-controls': '1',
  });
  const filterIn = host.el('input', {
    type: 'search',
    class: 'am-filter',
    'data-am-filter': '1',
    placeholder: 'Filter agents (ID, role, model)…',
    'aria-label': 'Filter agents',
    value: amState.query,
  });
  const rerender = (): void => {
    amRenderMemo.delete(body);
    renderAgentManagerList(host, body, pane, ctx);
  };
  filterIn.oninput = () => {
    amState.query = filterIn.value;
    rerender();
  };
  const mkTbBtn = (
    label: string,
    action: string,
    opts: {
      variant?: 'filled' | 'tonal' | 'outlined' | 'ghost' | 'danger';
      className?: string;
      bulk?: boolean;
      ariaExpanded?: string;
    } = {},
    onClick?: () => void,
  ): HTMLElement => {
    const wrap = createButton({
      label,
      variant: opts.variant || 'outlined',
      size: 'sm',
      className: opts.className,
      onClick,
    });
    const inner = wrap.querySelector('button');
    if (inner) {
      inner.setAttribute('data-action', action);
      if (opts.bulk) inner.setAttribute('data-am-bulk-action', '1');
      if (opts.ariaExpanded !== undefined)
        inner.setAttribute('aria-expanded', opts.ariaExpanded);
    }
    return wrap;
  };

  const toggleCreateBtn = mkTbBtn(
    '+ New worker',
    'toggle-create-worker',
    {
      variant: 'tonal',
      className: 'am-create-toggle',
      ariaExpanded: amState.showCreateForm ? 'true' : 'false',
    },
    () => {
      amState.showCreateForm = !amState.showCreateForm;
      const form = body.querySelector<HTMLFormElement>('[data-am-create]');
      if (form) {
        if (form.isConnected)
          void animateHeight(form, amState.showCreateForm, {durationMs: 185});
        else form.hidden = !amState.showCreateForm;
      }
      toggleCreateBtn
        .querySelector('button')
        ?.setAttribute(
          'aria-expanded',
          amState.showCreateForm ? 'true' : 'false',
        );
      if (amState.showCreateForm)
        body.querySelector<HTMLInputElement>('[data-am-principal]')?.focus();
    },
  );

  const selectedTargets = (): AgentSummary[] =>
    (Array.isArray(host.state().agents) ? host.state().agents : []).filter(
      (a) => amState.selected.has(agentKey(a)),
    );

  const selAllBtn = mkTbBtn('Select all', 'bulk-select-all', {}, () => {
    const st = host.state();
    for (const a of st.agents || [])
      if (agentMatchesQuery(host, a, st, amState.query))
        amState.selected.add(agentKey(a));
    rerender();
  });

  const mainRow = host.el('div', {class: 'am-toolbar-main'});
  const mainBtns = host.el(
    'div',
    {class: 'am-toolbar-btns'},
    toggleCreateBtn,
    selAllBtn,
  );
  mainRow.append(filterIn, mainBtns);

  const bulkBar = host.el('div', {
    class: 'am-bulk-bar',
    'data-am-bulk-bar': '1',
  });
  const selCount = host.el(
    'span',
    {class: 'w-muted imp-num', 'data-am-sel-count': '1'},
    '0 selected',
  );
  const selNoneBtn = mkTbBtn('Select none', 'bulk-select-none', {}, () => {
    amState.selected.clear();
    rerender();
  });
  const bulkModelBtn = mkTbBtn(
    'Set model',
    'bulk-set-model',
    {variant: 'filled', bulk: true},
    () => {
      const targets = selectedTargets();
      if (!targets.length) return;
      host.modelPicker()?.open({
        mode: 'bulk',
        title: `Bulk set model (${targets.length} ${targets.length === 1 ? 'agent' : 'agents'})`,
        current: amState.bulkTargetModel,
        anchor: bulkModelBtn.querySelector('button') || bulkModelBtn,
        onSelect: async (slug: string) => {
          amState.bulkTargetModel = slug;
          await runBulkAgentAction(
            host,
            amState,
            'set_model',
            targets,
            slug,
            rerender,
          );
        },
      });
    },
  );
  const bulkStartBtn = mkTbBtn(
    'Start',
    'bulk-start',
    {bulk: true},
    () =>
      void runBulkAgentAction(
        host,
        amState,
        'start',
        selectedTargets(),
        undefined,
        rerender,
      ),
  );
  const bulkStopBtn = mkTbBtn(
    'Stop',
    'bulk-stop',
    {bulk: true},
    () =>
      void runBulkAgentAction(
        host,
        amState,
        'stop',
        selectedTargets(),
        undefined,
        rerender,
      ),
  );
  const bulkDelBtn = mkTbBtn(
    'Delete',
    'bulk-delete',
    {variant: 'danger', bulk: true},
    () => {
      const t = selectedTargets();
      if (t.length)
        void confirmAndDeleteAgents(host, t, () =>
          runBulkAgentAction(host, amState, 'delete', t, undefined, rerender),
        );
    },
  );
  bulkBar.append(
    selCount,
    selNoneBtn,
    bulkModelBtn,
    bulkStartBtn,
    bulkStopBtn,
    bulkDelBtn,
  );
  bulkBar.hidden = true;
  toolbar.append(mainRow, bulkBar);
  return toolbar;
}

function ensureAmPullToRefresh(
  host: AgentsHostAdapter,
  body: HTMLElement,
  paneId: string,
  statusEl: HTMLElement | null,
): void {
  const existing = ptrHandles.get(body);
  if (existing) {
    if (
      existing.pill.isConnected &&
      (!statusEl || existing.statusEl === statusEl)
    ) {
      existing.syncStatus();
      return;
    }
    existing.destroy();
    ptrHandles.delete(body);
  }
  const handle = attachPullToRefresh({
    container: body,
    scroller: body,
    key: `agents:${paneId}`,
    statusEl,
    mouseDrag: true,
    labels: {idleHint: 'Pull to refresh'},
    onRefresh: async () => {
      await host.refresh();
    },
  });
  ptrHandles.set(body, handle);
}

export function renderAgentManagerPane(
  host: AgentsHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const amState = getAmState(pane.id);
  if (
    body.dataset.amMounted === '1' &&
    body.querySelector('[data-am-list]') &&
    body.querySelector('[data-am-summary]')
  ) {
    const st = host.state();
    const agents = Array.isArray(st.agents) ? st.agents : [];
    const selId = resolveAgentsSelection(pane, agents);
    const storeScope =
      pane.spec && typeof pane.spec.store_id === 'string'
        ? pane.spec.store_id
        : '';
    const prev = amRenderMemo.get(body);
    const now = Date.now();
    const sameSlices = Boolean(
      prev &&
      (prev.st === st ||
        (prev.agentsRef === st.agents &&
          prev.nodesRef === st.nodes &&
          prev.edgesRef === st.edges &&
          prev.switchRef === st.switch_plan &&
          prev.convRef === st.conversation &&
          prev.usageRef === st.usage_summary &&
          prev.quotaRef === st.quota_buckets &&
          prev.modelsRef === st.models &&
          prev.storesRef === st.mounted_stores &&
          prev.activeStoreId === st.active_store_id &&
          prev.swarmOnline === st.swarm_online &&
          prev.defaultModel === st.default_model &&
          prev.isWarm === st.is_warm_snapshot)),
    );
    if (
      prev &&
      optimisticModels.size === 0 &&
      optimisticStatuses.size === 0 &&
      sameSlices &&
      prev.selId === selId &&
      prev.storeScope === storeScope &&
      prev.agentsLen === agents.length &&
      now - prev.at < IDLE_RELTIME_REFRESH_MS
    ) {
      return;
    }
    amRenderMemo.set(body, {
      st,
      agentsRef: st.agents,
      nodesRef: st.nodes,
      edgesRef: st.edges,
      switchRef: st.switch_plan,
      convRef: st.conversation,
      usageRef: st.usage_summary,
      quotaRef: st.quota_buckets,
      modelsRef: st.models,
      storesRef: st.mounted_stores,
      activeStoreId: st.active_store_id,
      swarmOnline: st.swarm_online,
      defaultModel: st.default_model,
      isWarm: st.is_warm_snapshot,
      selId,
      storeScope,
      agentsLen: agents.length,
      at: now,
    });
    ensureAmPullToRefresh(
      host,
      body,
      pane.id,
      body.querySelector<HTMLElement>('[data-am-refresh-status]'),
    );
    renderAgentManagerList(host, body, pane, ctx);
    return;
  }
  body.dataset.amMounted = '1';
  body.dataset.preserveDom = pane.kind || 'agent-manager';
  body.innerHTML = '';
  const wrap = host.el('div', {
    class: 'w-stack',
    'data-widget': 'agent-manager',
  });
  const summaryHost = host.el('div', {'data-am-summary': '1'});
  const refreshBar = host.el('div', {class: 'am-refresh-bar'});
  const ptrStatus = createPullToRefreshStatus('Pull to refresh');
  ptrStatus.dataset.amRefreshStatus = '1';
  refreshBar.appendChild(ptrStatus);
  const offlineNote = host.el(
    'div',
    {class: 'am-notice is-warn', 'data-am-offline-note': '1'},
    'No live swarm supervisor on this Store — start swarm on this Store or switch stores before creating workers.',
  );
  offlineNote.hidden = true;
  const errHost = host.el('div', {
    class: 'am-notice is-bad',
    'data-am-error': '1',
  });
  errHost.hidden = true;
  const bulkResEl = host.el('div', {
    class: 'am-bulk-res',
    'data-am-bulk-result': '1',
  });
  bulkResEl.hidden = true;
  const bulkResText = host.el('span', {'data-am-bulk-result-text': '1'});
  const bulkResClose = host.el(
    'button',
    {
      type: 'button',
      class: 'am-bulk-close',
      'aria-label': 'Dismiss bulk status',
    },
    '✕',
  );
  bulkResClose.onclick = () => {
    amState.bulkResult = null;
    bulkResEl.hidden = true;
  };
  bulkResEl.append(bulkResText, bulkResClose);
  wrap.append(
    summaryHost,
    refreshBar,
    createAmCreateForm(host, amState, errHost),
    createAmToolbar(host, body, pane, ctx, amState),
    bulkResEl,
    offlineNote,
    errHost,
    host.el('div', {class: 'w-list', 'data-am-list': '1'}),
  );
  body.appendChild(wrap);
  const initSt = host.state();
  const initAgents = Array.isArray(initSt.agents) ? initSt.agents : [];
  amRenderMemo.set(body, {
    st: initSt,
    agentsRef: initSt.agents,
    nodesRef: initSt.nodes,
    edgesRef: initSt.edges,
    switchRef: initSt.switch_plan,
    convRef: initSt.conversation,
    usageRef: initSt.usage_summary,
    quotaRef: initSt.quota_buckets,
    modelsRef: initSt.models,
    storesRef: initSt.mounted_stores,
    activeStoreId: initSt.active_store_id,
    swarmOnline: initSt.swarm_online,
    defaultModel: initSt.default_model,
    isWarm: initSt.is_warm_snapshot,
    selId: resolveAgentsSelection(pane, initAgents),
    storeScope:
      pane.spec && typeof pane.spec.store_id === 'string'
        ? pane.spec.store_id
        : '',
    agentsLen: initAgents.length,
    at: Date.now(),
  });
  ensureAmPullToRefresh(host, body, pane.id, ptrStatus);
  renderAgentManagerList(host, body, pane, ctx);
}

type ImpComposerHost = HTMLElement & {config: ComposerConfig};
interface AgentDetailDomRefs {
  emptyEl: HTMLElement;
  wrapEl: HTMLElement;
  titleEl: HTMLElement;
  statusBadge: HTMLElement;
  steerBadge: HTMLElement;
  handlesBadge: HTMLElement;
  workingValEl: HTMLElement;
  workingBtn: HTMLButtonElement;
  modelValEl: HTMLElement;
  seenValEl: HTMLElement;
  usageValEl: HTMLElement;
  pickerBtn: HTMLButtonElement;
  intBtn: HTMLButtonElement;
  feedComposer: ImpFeedComposer;
  trajToolbarEl: HTMLElement;
  trajCtrl: {setAgent: (aid: string) => void; destroy: () => void} | null;
  steerBox: ImpComposerHost;
  currentAgentId: string;
  lastPane: TmuxPane;
  lastCtx: TmuxWidgetContext;
  lastAgent: AgentSummary | null;
  lastCurModel: string;
  lastPickerSig: string;
  lastRenderSt: StoreState | null;
  lastAgentsRef: StoreState['agents'] | undefined;
  lastNodesRef: StoreState['nodes'] | undefined;
  lastEdgesRef: StoreState['edges'] | undefined;
  lastUsageRef: StoreState['usage_summary'] | undefined;
  lastStoresRef: StoreState['mounted_stores'] | undefined;
  lastModelsRef: StoreState['models'] | undefined;
  lastDefaultModel: StoreState['default_model'] | undefined;
  lastIsWarm: StoreState['is_warm_snapshot'] | undefined;
  lastRenderKey: string;
  lastRenderAt: number;
}
const detailDomMap = new WeakMap<HTMLElement, AgentDetailDomRefs>();

function pickDetailAgent(pane: TmuxPane, st: StoreState): AgentSummary | null {
  const want =
    pane.spec && typeof pane.spec.agent_id === 'string'
      ? pane.spec.agent_id
      : '';
  const list = st.agents || [];
  return list.find((a) => a.id === want) || list[0] || null;
}

function effectiveDetailStatus(a: AgentSummary): string {
  const raw = agentStatusText(a);
  const opt = optimisticStatuses.get(a.id);
  if (!opt) return raw;
  if (!opt.pending && (raw === opt.status || raw !== opt.prevStatus)) {
    optimisticStatuses.delete(a.id);
    return raw;
  }
  return opt.status;
}

function rawDetailModel(a: AgentSummary): string {
  return (a.spec && a.spec.model) || (a.meta && a.meta.model) || '';
}

function effectiveDetailModel(a: AgentSummary, st: StoreState): string {
  const raw = rawDetailModel(a);
  const opt = optimisticModels.get(a.id);
  if (opt) {
    if (
      !opt.pending &&
      (raw === opt.model || (raw !== '' && raw !== opt.prevModel))
    )
      optimisticModels.delete(a.id);
    else return opt.model;
  }
  return raw || st.default_model || '';
}

function resolveWorkingNode(
  a: AgentSummary | null,
  st: StoreState,
): {id: string; title: string; status: string} | null {
  const nodes = (st && st.nodes) || [];
  const edges = (st && st.edges) || [];
  let nid = a && a.working_on ? String(a.working_on).trim() : '';
  if (!nid && a && a.id) {
    const dst = `agent:${a.id}`;
    for (const e of edges) {
      if (e.dst !== dst) continue;
      const cand = nodes.find((n) => n.id === e.src && !n.deleted);
      if (cand && cand.kind !== 'message' && cand.kind !== 'note') {
        nid = cand.id;
        const stStr = cand.body && cand.body.status;
        if (!DONE_NODE_STATUSES.has(String(stStr || '').toLowerCase())) break;
      }
    }
  }
  if (!nid) return null;
  const node =
    nodes.find((n) => n.id === nid && !n.deleted) ||
    nodes.find((n) => n.id === nid);
  const b = node && node.body && typeof node.body === 'object' ? node.body : {};
  const title = String(b.title || (node && node.title) || nid);
  const status = String(
    b.status ||
      (node && node.status) ||
      (node && Array.isArray(node.tags) && node.tags[0]) ||
      '',
  );
  return {id: nid, title, status};
}

function buildAgentDetailRefs(
  host: AgentsHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): AgentDetailDomRefs {
  body.innerHTML = '';
  const emptyEl = host.el('div', {class: 'w-muted'}, 'Select an agent.');
  emptyEl.hidden = true;
  const wrapEl = host.el('div', {
    class: 'ad-wrap',
    'data-agent-detail-wrap': '1',
  });
  const titleEl = host.el('strong', {}, '');
  const statusBadge = createBadge('idle', {variant: 'state', state: 'idle'});
  statusBadge.setAttribute('data-agent-detail-status', '1');
  const steerBadge = createBadge('steering…', {
    variant: 'state',
    state: 'working',
  });
  steerBadge.setAttribute('data-agent-detail-steering', '1');
  steerBadge.hidden = true;
  const handlesBadge = createBadge('no handles');
  const hdr = createToolbar([titleEl, statusBadge, steerBadge, handlesBadge]);
  const kv = createDetailKV([
    ['Working On', '(none)'],
    ['Model', '(default)'],
    ['Last Seen', 'never'],
    ['Usage', '—'],
  ]);
  const valEls = kv.querySelectorAll<HTMLElement>('.imp-kv-val');
  const workingBtn = host.el('button', {type: 'button', class: 'w-link'}, '');
  const pickerBtn = host.el('button', {
    type: 'button',
    class: 'row-model-sel',
    'data-action': 'open-model-picker',
    'aria-label': 'Pick model',
  }) as HTMLButtonElement;
  const intBtn = host.el(
    'button',
    {type: 'button', 'data-action': 'interrupt-agent'},
    'Interrupt',
  ) as HTMLButtonElement;
  const modelBar = createToolbar([pickerBtn, intBtn]);
  const trajToolbarEl = host.el('div', {
    class: 'ad-traj-bar',
    'data-agent-detail-traj-bar': '1',
  });
  trajToolbarEl.hidden = !host.mountTrajectoryFeed;
  const topHeader = host.el(
    'div',
    {class: 'ad-top', 'data-agent-detail-header': '1'},
    hdr,
    kv,
    modelBar,
    trajToolbarEl,
  );
  const feedComposer = createFeedComposer({
    header: topHeader,
    feed: {items: []},
    feedClass: 'ad-traj-feed w-traj-log',
    composer: {
      rich: true,
      placeholder: 'Steer agent...',
      submitLabel: 'Steer',
    },
  });
  const steerBox = feedComposer.composer as unknown as ImpComposerHost;
  wrapEl.append(feedComposer);
  body.append(emptyEl, wrapEl);

  const refs: AgentDetailDomRefs = {
    emptyEl,
    wrapEl,
    titleEl,
    statusBadge,
    steerBadge,
    handlesBadge,
    workingValEl: valEls[0],
    workingBtn,
    modelValEl: valEls[1],
    seenValEl: valEls[2],
    usageValEl: valEls[3],
    pickerBtn,
    intBtn,
    feedComposer,
    trajToolbarEl,
    trajCtrl: null,
    steerBox,
    currentAgentId: '',
    lastPane: pane,
    lastCtx: ctx,
    lastAgent: null,
    lastCurModel: '',
    lastPickerSig: '',
    lastRenderSt: null,
    lastAgentsRef: undefined,
    lastNodesRef: undefined,
    lastEdgesRef: undefined,
    lastUsageRef: undefined,
    lastStoresRef: undefined,
    lastModelsRef: undefined,
    lastDefaultModel: undefined,
    lastIsWarm: undefined,
    lastRenderKey: '',
    lastRenderAt: 0,
  };

  pickerBtn.onclick = () => {
    const a = refs.lastAgent;
    const picker = host.modelPicker();
    if (!a) return;
    if (!picker) {
      host.toast('Model picker unavailable', 'warn');
      return;
    }
    const aid = a.id;
    const curModel = refs.lastCurModel;
    picker.open({
      mode: 'row',
      agentId: aid,
      current: curModel,
      anchor: pickerBtn,
      onSelect: async (slug: string) => {
        const prevModel = effectiveDetailModel(a, host.state());
        optimisticModels.set(aid, {model: slug, prevModel, pending: true});
        pickerBtn.disabled = true;
        formatPickerTriggerFallback(host, pickerBtn, slug, true);
        notifyDetailWidgets();
        try {
          const res = await host.api<{error?: string}>(
            `/api/agents/${encodeURIComponent(aid)}/model`,
            {body: {model: slug}},
          );
          if (res.ok) {
            optimisticModels.set(aid, {model: slug, prevModel, pending: false});
            formatPickerTriggerFallback(host, pickerBtn, slug, false);
            host.toast(`Model for ${aid} -> ${slug}`, 'ok');
          } else {
            if (prevModel === rawDetailModel(a)) optimisticModels.delete(aid);
            else
              optimisticModels.set(aid, {
                model: prevModel,
                prevModel,
                pending: false,
              });
            formatPickerTriggerFallback(host, pickerBtn, prevModel, false);
            host.toast(res.data?.error || 'Set model failed', 'err');
          }
        } catch {
          if (prevModel === rawDetailModel(a)) optimisticModels.delete(aid);
          else
            optimisticModels.set(aid, {
              model: prevModel,
              prevModel,
              pending: false,
            });
          formatPickerTriggerFallback(host, pickerBtn, prevModel, false);
          host.toast('Set model failed', 'err');
        } finally {
          pickerBtn.disabled = false;
          notifyDetailWidgets();
        }
      },
    });
  };

  intBtn.onclick = async () => {
    const a = refs.lastAgent;
    if (!a) return;
    const aid = a.id;
    const prevStatus = effectiveDetailStatus(a);
    optimisticStatuses.set(aid, {
      status: 'interrupting',
      prevStatus,
      pending: true,
    });
    intBtn.disabled = true;
    intBtn.textContent = 'Interrupting…';
    notifyDetailWidgets();
    try {
      const res = await host.api<{error?: string}>(
        `/api/agents/${encodeURIComponent(aid)}/interrupt`,
        {
          body: a.store_id ? {store_id: a.store_id} : {},
        },
      );
      if (res.ok) {
        optimisticStatuses.set(aid, {
          status: 'idle',
          prevStatus,
          pending: false,
        });
        host.toast(`Interrupted ${aid}`, 'warn');
      } else {
        optimisticStatuses.delete(aid);
        host.toast(res.data?.error || 'Interrupt failed', 'err');
      }
    } catch {
      optimisticStatuses.delete(aid);
      host.toast('Interrupt failed', 'err');
    } finally {
      intBtn.disabled = false;
      intBtn.textContent = 'Interrupt';
      notifyDetailWidgets();
    }
  };
  return refs;
}

export function renderAgentDetailPane(
  host: AgentsHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const nextPreserve = pane.kind || 'agent-detail';
  if (body.dataset.preserveDom !== nextPreserve)
    body.dataset.preserveDom = nextPreserve;
  let refs = detailDomMap.get(body);
  if (!refs) {
    refs = buildAgentDetailRefs(host, body, pane, ctx);
    detailDomMap.set(body, refs);
  } else {
    refs.lastPane = pane;
    refs.lastCtx = ctx;
  }

  const renderDetail = (): void => {
    if (!refs) return;
    const st = host.state();
    const a = pickDetailAgent(refs.lastPane, st);
    refs.lastAgent = a;
    if (!a) {
      refs.lastRenderSt = st;
      refs.lastRenderKey = '';
      if (refs.emptyEl.hidden) refs.emptyEl.hidden = false;
      if (!refs.wrapEl.hidden) refs.wrapEl.hidden = true;
      refs.trajCtrl?.setAgent('');
      return;
    }
    const live = effectiveDetailStatus(a);
    const curModel = effectiveDetailModel(a, st);
    const modelPending = Boolean(optimisticModels.get(a.id)?.pending);
    const intPending = Boolean(optimisticStatuses.get(a.id)?.pending);
    const steerPending = steeringAgents.has(a.id);
    const renderKey = `${a.id}|${live}|${curModel}|${steerPending ? 1 : 0}|${intPending ? 1 : 0}|${modelPending ? 1 : 0}`;
    const now = Date.now();
    const sameDetailSlices =
      refs.lastRenderSt === st ||
      (refs.lastAgentsRef === st.agents &&
        refs.lastNodesRef === st.nodes &&
        refs.lastEdgesRef === st.edges &&
        refs.lastUsageRef === st.usage_summary &&
        refs.lastStoresRef === st.mounted_stores &&
        refs.lastModelsRef === st.models &&
        refs.lastDefaultModel === st.default_model &&
        refs.lastIsWarm === st.is_warm_snapshot);
    if (
      sameDetailSlices &&
      refs.lastRenderKey === renderKey &&
      now - refs.lastRenderAt < IDLE_RELTIME_REFRESH_MS
    ) {
      return;
    }
    refs.lastRenderSt = st;
    refs.lastAgentsRef = st.agents;
    refs.lastNodesRef = st.nodes;
    refs.lastEdgesRef = st.edges;
    refs.lastUsageRef = st.usage_summary;
    refs.lastStoresRef = st.mounted_stores;
    refs.lastModelsRef = st.models;
    refs.lastDefaultModel = st.default_model;
    refs.lastIsWarm = st.is_warm_snapshot;
    refs.lastRenderKey = renderKey;
    refs.lastRenderAt = now;
    if (!refs.emptyEl.hidden) refs.emptyEl.hidden = true;
    if (refs.wrapEl.hidden) refs.wrapEl.hidden = false;

    const modelDisplay = curModel || 'Default';
    const handlesText = (a.handles || []).join(', ') || '—';
    const clampedNowMs = Math.min(st.server_now_ms || Date.now(), Date.now());
    const seenMs = agentLastSeenMs(a, clampedNowMs);
    const seenText = seenMs ? host.relTime(seenMs) : 'never';

    refs.lastCurModel = curModel;
    if (refs.titleEl.textContent !== a.id) refs.titleEl.textContent = a.id;
    if (
      refs.statusBadge.getAttribute('state') !== live ||
      refs.statusBadge.textContent !== live
    ) {
      refs.statusBadge.setAttribute('state', live);
      refs.statusBadge.textContent = live;
    }
    if (refs.steerBadge.hidden !== !steerPending)
      refs.steerBadge.hidden = !steerPending;
    if (refs.handlesBadge.textContent !== handlesText)
      refs.handlesBadge.textContent = handlesText;

    const wn = resolveWorkingNode(a, st);
    if (!wn) {
      if (refs.workingBtn.parentElement === refs.workingValEl)
        refs.workingBtn.remove();
      if (refs.workingValEl.textContent !== 'None')
        refs.workingValEl.textContent = 'None';
    } else {
      const label = wn.status
        ? `${wn.title} (${wn.status}) · ${wn.id}`
        : `${wn.title} · ${wn.id}`;
      if (refs.workingBtn.parentElement !== refs.workingValEl) {
        refs.workingValEl.textContent = '';
        refs.workingValEl.appendChild(refs.workingBtn);
      }
      if (refs.workingBtn.textContent !== label)
        refs.workingBtn.textContent = label;
      if (refs.workingBtn.title !== wn.id) refs.workingBtn.title = wn.id;
      refs.workingBtn.onclick = () => {
        if (refs?.lastCtx && typeof refs.lastCtx.emit === 'function') {
          void refs.lastCtx.emit(
            'pane.select',
            {
              window: refs.lastCtx.win.id,
              pane: refs.lastPane.id,
              agent_id: a.id,
              node_id: wn.id,
            },
            10,
          );
        }
      };
    }

    if (refs.modelValEl.textContent !== modelDisplay)
      refs.modelValEl.textContent = modelDisplay;
    if (refs.seenValEl.textContent !== seenText)
      refs.seenValEl.textContent = seenText;
    const usageSummary = resolveStoreAgentUsageSummary(host, a, st);
    const usageParts: string[] = [];
    if (a.store_id) usageParts.push(`@${a.store_id}`);
    usageParts.push(usageSummary ? usageSummary.text : '0 req (24h)');
    const ctxTok =
      a.meta?.context_tokens != null ? Number(a.meta.context_tokens) : null;
    const ctxLim =
      a.meta?.context_limit != null
        ? Number(a.meta.context_limit)
        : ctxTok !== null
          ? 200_000
          : null;
    if (ctxTok !== null && ctxLim !== null && ctxLim > 0)
      usageParts.push(
        `ctx ${host.fmtCompact(ctxTok)}/${host.fmtCompact(ctxLim)}`,
      );
    const usageText = usageParts.join(' · ') || '—';
    if (refs.usageValEl.textContent !== usageText)
      refs.usageValEl.textContent = usageText;
    const usageTitle =
      usageSummary?.title || 'No store-local requests in the last 24h';
    if (refs.usageValEl.title !== usageTitle)
      refs.usageValEl.title = usageTitle;
    const pickerAria = `Pick model for ${a.id}`;
    if (refs.pickerBtn.getAttribute('aria-label') !== pickerAria)
      refs.pickerBtn.setAttribute('aria-label', pickerAria);
    if (refs.pickerBtn.disabled !== modelPending)
      refs.pickerBtn.disabled = modelPending;
    const pickerSig = `${curModel}|${modelPending ? 1 : 0}|${host.modelPicker() ? 1 : 0}`;
    if (refs.lastPickerSig !== pickerSig) {
      refs.lastPickerSig = pickerSig;
      formatPickerTriggerFallback(host, refs.pickerBtn, curModel, modelPending);
    }
    if (refs.intBtn.disabled !== intPending) refs.intBtn.disabled = intPending;
    const intLabel = intPending ? 'Interrupting…' : 'Interrupt';
    if (refs.intBtn.textContent !== intLabel)
      refs.intBtn.textContent = intLabel;

    const syncTrajectory = (aid: string): void => {
      if (refs.trajToolbarEl.hidden !== !host.mountTrajectoryFeed) {
        refs.trajToolbarEl.hidden = !host.mountTrajectoryFeed;
      }
      const feedEl = refs.feedComposer.feed;
      if (!feedEl) return;
      if (refs.trajCtrl) {
        refs.trajCtrl.setAgent(aid);
        return;
      }
      const ctrl = host.mountTrajectoryFeed
        ? host.mountTrajectoryFeed({
            host: refs.wrapEl,
            feedEl,
            toolbarHost: refs.trajToolbarEl,
            agentId: aid,
            compact: true,
          })
        : null;
      if (ctrl) {
        refs.trajCtrl = ctrl;
      } else if (!feedEl.childElementCount) {
        feedEl.appendChild(
          createStateCard({
            state: 'loading',
            title: 'Loading trajectory',
            message: `Waiting for trajectory stream for ${aid}`,
          }),
        );
      }
    };
    const isHiddenPane = Boolean(body.closest('.split-child.is-hidden'));
    if (!refs.trajCtrl && typeof window !== 'undefined') {
      const aidNow = a.id;
      const runDeferred = () => {
        if (!body.isConnected || !refs || refs.lastAgent?.id !== aidNow) return;
        syncTrajectory(aidNow);
      };
      if (isHiddenPane) {
        window.setTimeout(runDeferred, 140);
      } else if (typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => window.setTimeout(runDeferred, 0));
      } else {
        syncTrajectory(a.id);
      }
    } else {
      syncTrajectory(a.id);
    }

    if (refs.currentAgentId !== a.id) {
      refs.currentAgentId = a.id;
      const aid = a.id;
      refs.steerBox.config = {
        rich: true,
        placeholder: `Steer ${aid}... (Enter to send, Shift+Enter newline)`,
        submitLabel: 'Steer',
        draftKey: `steer:${aid}`,
        getMentions: () => {
          const agents = Array.isArray(host.state().agents)
            ? host.state().agents
            : [];
          return agents.map((ag) => ({
            label: `@${ag.id}`,
            insert: `@${ag.id}`,
            handle: `agent:${ag.id}`,
            kind: String(ag.live_status || (ag.online ? 'idle' : 'offline')),
            detail: `role:${String(ag.role || 'worker')}`,
          }));
        },
        onSubmit: async (msg, _raw, attachments) => {
          let finalMsg = msg;
          if (attachments && attachments.length > 0) {
            const links: string[] = [];
            for (const att of attachments) {
              const up = await host.uploadBlob(att);
              if (!up.ok) {
                host.toast(up.error || `Failed to upload ${att.name}`, 'err');
                return false;
              }
              const lbl = up.item.filename || att.name;
              links.push(
                up.item.is_image
                  ? `![${lbl}](${up.item.url})`
                  : `[${lbl}](${up.item.url})`,
              );
            }
            finalMsg = finalMsg
              ? `${finalMsg}\n${links.join('\n')}`
              : links.join('\n');
          }
          steeringAgents.add(aid);
          notifyDetailWidgets();
          try {
            const res = await host.api<{error?: string}>('/api/steer', {
              body: {target: aid, message: finalMsg},
            });
            host.toast(
              res.ok ? `Steered ${aid}` : res.data?.error || 'Steer failed',
              res.ok ? 'ok' : 'err',
            );
            return res.ok;
          } catch {
            host.toast('Steer failed', 'err');
            return false;
          } finally {
            steeringAgents.delete(aid);
            notifyDetailWidgets();
          }
        },
      };
    }
  };
  mountedDetailRefreshers.set(body, renderDetail);
  renderDetail();
}

export function registerAgentsFeature(
  host: AgentsHostAdapter,
): AgentsFeatureHandle {
  ensureAgentsStyles();
  if (!registeredHosts.has(host)) {
    registeredHosts.add(host);
    host.registerWidget({
      kind: 'agent-manager',
      title: 'Agent Manager',
      splitMenu: true,
      preserveDom: true,
      render: (body, pane, ctx) =>
        renderAgentManagerPane(host, body, pane, ctx),
    });
    host.registerWidget({
      kind: 'agents',
      title: 'Agents',
      splitMenu: false,
      preserveDom: true,
      render: (body, pane, ctx) =>
        renderAgentManagerPane(host, body, pane, ctx),
    });
    host.registerWidget({
      kind: 'agent-detail',
      title: 'Agent Detail',
      splitMenu: true,
      preserveDom: true,
      render: (body, pane, ctx) => renderAgentDetailPane(host, body, pane, ctx),
    });
  }
  return {
    lastSeenMs: agentLastSeenMs,
    renderAgentManager: (body, pane, ctx) =>
      renderAgentManagerPane(host, body, pane, ctx),
    renderAgentDetail: (body, pane, ctx) =>
      renderAgentDetailPane(host, body, pane, ctx),
  };
}
