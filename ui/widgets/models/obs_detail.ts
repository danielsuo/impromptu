import {
  createBadge,
  createCard,
  createField,
  createList,
  createStateCard,
  createToolbar,
  type ImpList,
} from '@imp/components';
import type {
  ModelsImpApi,
  ObsModel,
  ObsModelsDataApi,
  ObsModelsUiPrimitives,
  ObsNormalizedSnapshot,
  ObsStoreState,
} from './obs_types';

type ObsAgent = ObsNormalizedSnapshot['agents'][number];

/**
 * Initializes the standalone Agents & Bulk Model Switch renderer.
 * @return {!Function} Render callback for the `model-agents` widget.
 */
export function initObsDetail(): (body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => void {
  const I = (): ModelsImpApi => window.IMP! as ModelsImpApi;
  const D = (): ObsModelsDataApi =>
    (window as unknown as { __IMP_MODELS_DATA: ObsModelsDataApi }).__IMP_MODELS_DATA;
  const U = (): ObsModelsUiPrimitives =>
    (window as unknown as { __IMP_MODELS_UI: ObsModelsUiPrimitives }).__IMP_MODELS_UI;

  const AGENTS_CSS_ID = 'imp-model-agents-css';

  let selectedModelId = '';
  let switchingAgents = false;
  const selectedAgents = new Set<string>();

  interface AgentRowEntry {
    row: HTMLElement;
    cb: HTMLInputElement;
    statusEl: HTMLElement;
  }
  interface ActiveMount {
    body: HTMLElement;
    pane?: TmuxPane;
    ctx?: TmuxWidgetContext;
  }
  interface AgentsShell {
    root: HTMLElement;
    emptyCard: HTMLElement | null;
    contentWrap: HTMLElement;
    sel: HTMLSelectElement;
    modelsSig: string;
    lastSeenSpecId: string;
    targetEl: HTMLElement;
    applyBtn: HTMLElement;
    agentsList: ImpList<ObsAgent>;
    agentRows: Map<string, AgentRowEntry>;
    state: { m: ObsModel; snap: ObsNormalizedSnapshot; pane?: TmuxPane; ctx?: TmuxWidgetContext } | null;
  }

  const activeMounts = new Map<HTMLElement, ActiveMount>();
  const mountedShells = new WeakMap<HTMLElement, AgentsShell>();

  function rerenderAllMounts(): void {
    for (const [el, entry] of Array.from(activeMounts.entries())) {
      if (!el.isConnected) {
        activeMounts.delete(el);
        continue;
      }
      renderInto(entry.body, entry.pane, entry.ctx);
    }
  }

  function ensureStyles(): void {
    if (document.getElementById(AGENTS_CSS_ID)) return;
    const style = document.createElement('style');
    style.id = AGENTS_CSS_ID;
    style.textContent = `@layer widgets {
      .mdet-root {
        display: flex; flex-direction: column; gap: var(--imp-space-2);
        padding: var(--imp-space-1); min-width: 0; color: var(--fg);
        font-size: var(--imp-fs-sm); font-variant-numeric: tabular-nums;
      }
      .mdet-root [hidden] { display: none; }
      .mdet-content { display: flex; flex-direction: column; gap: var(--imp-space-2); }
      .mdet-card { border-color: var(--imp-hairline, var(--bd)); min-width: 0; }
      .mdet-card .imp-card-body { display: flex; flex-direction: column; gap: var(--imp-space-2); }
      .mdet-card .imp-toolbar { margin-bottom: 0; }
      .mdet-sr-label > .imp-field-label {
        position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%); white-space: nowrap;
      }
      .mdet-slug { font-family: var(--imp-font-mono); overflow-wrap: anywhere; }
      .mdet-select { min-width: 0; max-width: 260px; font-size: var(--imp-fs-xs); }
      .mdet-list .imp-list { display: flex; flex-direction: column; gap: var(--imp-space-1); }
      .mdet-list-row {
        margin-bottom: 0; padding: var(--imp-space-1) var(--imp-space-2);
        border-radius: var(--imp-radius-sm); background: var(--imp-surface-base, var(--surface));
        border: 1px solid var(--imp-hairline, var(--bd)); min-width: 0;
      }
      .mdet-agent-check .imp-field-label { font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
    }`;
    document.head.appendChild(style);
  }

  function patchBtn(btn: HTMLElement, text: string, disabled: boolean): void {
    const inner = btn.querySelector('button');
    if (inner) {
      const lbl = inner.querySelector<HTMLElement>('.imp-btn-label') || inner;
      if (lbl.textContent !== text) lbl.textContent = text;
      inner.disabled = disabled;
      return;
    }
    if (btn.textContent !== text) btn.textContent = text;
    if (btn instanceof HTMLButtonElement) btn.disabled = disabled;
  }

  function resolveModel(snap: ObsNormalizedSnapshot, pane?: TmuxPane, shell?: AgentsShell): ObsModel | null {
    const specId = typeof pane?.spec?.model_id === 'string' ? pane.spec.model_id.trim() : '';
    const prevSpecId = shell ? shell.lastSeenSpecId : '';
    if (specId && specId !== prevSpecId) {
      if (shell) shell.lastSeenSpecId = specId;
      selectedModelId = specId;
    }
    const candidates = [selectedModelId, specId, snap.selectedModelId, snap.defaultModel];
    for (const cand of candidates) {
      if (!cand) continue;
      const found = snap.models.find((m) => m.id === cand || m.slug === cand);
      if (found) return found;
    }
    return snap.models[0] || null;
  }

  function ensureAgentRow(shell: AgentsShell, ag: ObsAgent, m: ObsModel): AgentRowEntry {
    let entry = shell.agentRows.get(ag.id);
    if (!entry) {
      const checkField = createField({
        label: ag.id,
        type: 'checkbox',
        checked: selectedAgents.has(ag.id),
        onChange: () => {
          if (cb.checked) selectedAgents.add(ag.id);
          else selectedAgents.delete(ag.id);
          rerenderAllMounts();
        },
      });
      checkField.classList.add('mdet-agent-check');
      const cb = checkField.controlEl as HTMLInputElement;
      cb.dataset.mdetAgentCheck = ag.id;
      const statusEl = createBadge('', { variant: 'state', state: 'idle' });
      const row = createToolbar([checkField], [statusEl], { ariaLabel: `Agent ${ag.id}` });
      row.classList.add('mdet-list-row');
      row.dataset.mdetAgentRow = ag.id;
      entry = { row, cb, statusEl };
      shell.agentRows.set(ag.id, entry);
    }
    entry.cb.checked = selectedAgents.has(ag.id);
    const onThis = ag.model === m.id || ag.model === m.slug;
    const txt = `${ag.model || '(unset)'}${ag.online ? '' : ' · offline'}`;
    entry.statusEl.setAttribute('state', onThis ? 'ok' : 'idle');
    if (entry.statusEl.textContent !== txt) entry.statusEl.textContent = txt;
    return entry;
  }

  function createShell(body: HTMLElement): AgentsShell {
    const { mkBtn } = U();
    const root = document.createElement('div');
    root.className = 'mdet-root';
    root.dataset.widget = 'model-agents';
    const contentWrap = document.createElement('div');
    contentWrap.className = 'mdet-content';

    const shellRef: { current: AgentsShell | null } = { current: null };
    const selField = createField({
      label: 'Target model for agent switch',
      type: 'select',
      options: [],
      onChange: (val) => {
        const st = shellRef.current?.state;
        if (!val) return;
        selectedModelId = val;
        if (st?.ctx?.emit) {
          Promise.resolve(st.ctx.emit('pane.select', {
            window: st.ctx.win?.id,
            pane: st.pane?.id,
            model_id: val,
          })).catch(() => {});
        }
        rerenderAllMounts();
      },
    });
    selField.classList.add('mdet-sr-label');
    const sel = selField.controlEl as HTMLSelectElement;
    sel.classList.add('mdet-select');
    sel.setAttribute('aria-label', 'Target model for agent switch');

    const targetEl = createBadge('', { variant: 'pill' });
    targetEl.classList.add('mdet-slug');

    const selectAllBtn = mkBtn('Select All', () => {
      const st = shellRef.current?.state;
      if (!st) return;
      for (const ag of st.snap.agents) selectedAgents.add(ag.id);
      rerenderAllMounts();
    }, 'mobs-btn-xs');
    const selectOnModelBtn = mkBtn('On This Model', () => {
      const st = shellRef.current?.state;
      if (!st) return;
      selectedAgents.clear();
      for (const ag of st.snap.agents) {
        if (ag.model === st.m.id || ag.model === st.m.slug) selectedAgents.add(ag.id);
      }
      rerenderAllMounts();
    }, 'mobs-btn-xs');
    const clearBtn = mkBtn('Clear', () => {
      selectedAgents.clear();
      rerenderAllMounts();
    }, 'mobs-btn-xs');
    const applyBtn = mkBtn(
      'Switch Selected (0)',
      async () => {
        const st = shellRef.current?.state;
        if (!st || switchingAgents || selectedAgents.size === 0) return;
        switchingAgents = true;
        rerenderAllMounts();
        try {
          const targets = Array.from(selectedAgents).map((id) => {
            const ag = st.snap.agents.find((a) => a.id === id);
            return { store_id: ag?.storeId || st.snap.activeStoreId || undefined, agent_id: id };
          });
          const res = await I().api<{ ok?: boolean; succeeded?: number; error?: string }>(
            '/api/agents/bulk',
            { body: { action: 'set_model', model: st.m.id, targets } },
          );
          if (res.ok) {
            const cnt = res.data?.succeeded ?? targets.length;
            I().toast(`Switched ${cnt} ${cnt === 1 ? 'agent' : 'agents'} to ${st.m.id}`, 'ok');
            selectedAgents.clear();
            await I().refresh();
          } else {
            I().toast(res.data?.error || 'Bulk switch failed', 'err');
          }
        } catch (err) {
          I().toast(err instanceof Error ? err.message : 'Bulk switch failed', 'err');
        } finally {
          switchingAgents = false;
          rerenderAllMounts();
        }
      },
      'mobs-btn-primary',
      true,
    );
    applyBtn.dataset.mdetApply = '1';

    const controls = createToolbar(
      [selField],
      [selectAllBtn, selectOnModelBtn, clearBtn, applyBtn],
      { ariaLabel: 'Bulk agent model switch controls' },
    );

    const agentsList = createList<ObsAgent>({
      items: [],
      gap: 'sm',
      ariaLabel: 'Registered agents',
      getKey: (ag) => ag.id,
      renderItem: (ag) => {
        const curShell = shellRef.current;
        const curModel = curShell?.state?.m;
        if (!curShell || !curModel) return document.createElement('div');
        return ensureAgentRow(curShell, ag, curModel).row;
      },
      empty: {
        state: 'empty',
        title: 'No agents registered',
        message: 'No agents are registered in the active Store.',
      },
    });
    agentsList.classList.add('mdet-list');

    const card = createCard({
      elevation: 'low',
      className: 'mdet-card',
      title: 'Agents & Bulk Model Switch',
      actions: [targetEl],
      body: [controls, agentsList],
    });
    card.dataset.mdetCard = 'agents';
    contentWrap.appendChild(card);
    root.appendChild(contentWrap);
    body.replaceChildren(root);

    const shell: AgentsShell = {
      root,
      emptyCard: null,
      contentWrap,
      sel,
      modelsSig: '',
      lastSeenSpecId: '',
      targetEl,
      applyBtn,
      agentsList,
      agentRows: new Map(),
      state: null,
    };
    shellRef.current = shell;
    mountedShells.set(body, shell);
    return shell;
  }

  function renderInto(body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext): void {
    ensureStyles();
    activeMounts.set(body, { body, pane, ctx });
    body.dataset.preserveDom = 'model-agents';

    const raw = I().state() as unknown as ObsStoreState;
    const snap = D().normalizeSnapshot(raw);
    const existing = mountedShells.get(body);
    const shell = existing && existing.root.parentElement === body ? existing : createShell(body);
    const m = resolveModel(snap, pane, shell);

    if (!m) {
      shell.contentWrap.hidden = true;
      shell.root.removeAttribute('data-mdet-model');
      if (!shell.emptyCard) {
        shell.emptyCard = createStateCard({
          state: 'empty',
          title: 'No model selected',
          message: 'Refresh the model catalog to switch agents.',
          actionLabel: 'Refresh Models',
          onAction: () => {
            Promise.resolve(I().api('/api/models/refresh', { body: {} }))
              .then((res) => (res?.ok ? I().refresh() : undefined))
              .catch(() => {});
          },
        });
        shell.root.appendChild(shell.emptyCard);
      }
      shell.emptyCard.hidden = false;
      return;
    }

    shell.contentWrap.hidden = false;
    if (shell.emptyCard) shell.emptyCard.hidden = true;
    shell.state = { m, snap, pane, ctx };
    shell.root.setAttribute('data-mdet-model', m.id);
    shell.root.setAttribute('data-mdet-role', 'model-agents');
    selectedModelId = m.id;

    const modelsSig = snap.models.map((x) => x.id).join('|');
    if (shell.modelsSig !== modelsSig) {
      shell.modelsSig = modelsSig;
      shell.sel.replaceChildren(
        ...snap.models.map((item) => {
          const opt = document.createElement('option');
          opt.value = item.id;
          opt.textContent = item.id;
          return opt;
        }),
      );
    }
    if (shell.sel.value !== m.id) shell.sel.value = m.id;

    const targetTxt = `Target: ${m.id}`;
    if (shell.targetEl.textContent !== targetTxt) shell.targetEl.textContent = targetTxt;
    patchBtn(
      shell.applyBtn,
      switchingAgents ? 'Switching…' : `Switch Selected (${selectedAgents.size})`,
      switchingAgents || selectedAgents.size === 0,
    );

    const activeIds = new Set(snap.agents.map((ag) => ag.id));
    for (const id of shell.agentRows.keys()) {
      if (!activeIds.has(id)) shell.agentRows.delete(id);
    }
    for (const ag of snap.agents) {
      ensureAgentRow(shell, ag, m);
    }
    shell.agentsList.items = snap.agents;
  }

  return renderInto;
}
