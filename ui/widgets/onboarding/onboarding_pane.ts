import {
  buildStoreQuery,
  createBadge,
  createButton,
  createCard,
  createDrawerHost,
  createField,
  createList,
  createSkeleton,
  createToolbar,
} from '@imp/components';

import {ensureOnboardingStyles} from './styles';
import type {
  OnboardingHostAdapter,
  OnboardingPaneApi,
  OnboardingState,
  OnboardingStepId,
} from './types';

interface StepDefinition {
  readonly id: OnboardingStepId;
  readonly title: string;
  readonly shortcut: string;
  readonly description: string;
  readonly actionLabel: string;
  readonly cliHint?: string;
}

const ONBOARDING_STEPS: readonly StepDefinition[] = [
  {
    id: 'palette',
    title: '1. Command Palette & Ask LLM',
    shortcut: 'Cmd+Shift+P / Ctrl+Shift+P',
    description:
      'Jump to any window, run slash commands (/onboarding, /friction, /fork), switch stores, or ask an LLM from a single unified command bar.',
    actionLabel: 'Open Command Palette',
  },
  {
    id: 'inspector',
    title: '2. Store & Live Runtime Inspector',
    shortcut: 'C-h / /inspect',
    description:
      'Inspect live Store nodes, edges, tables, event streams, and active agent state in real time without leaving the workspace.',
    actionLabel: 'Open Live Inspector',
  },
  {
    id: 'windows',
    title: '3. Panes, Splits & Named Windows',
    shortcut: '/split · Layouts',
    description:
      'Compose side-by-side tmux-style splits, resize panes, and switch between named layouts (Impromptu, Models, Usage & Quota, Settings).',
    actionLabel: 'Try Split / Layouts',
  },
  {
    id: 'plugins',
    title: '4. Plugins & Custom Widgets',
    shortcut: 'imp plugin init',
    description:
      'Extend Impromptu with out-of-process JSON-RPC plugins and sandboxed ES2022 widgets, or inspect running plugin statuses in Settings.',
    actionLabel: 'Inspect Plugins',
    cliHint: 'imp plugin init my-plugin  &&  imp ui init-widget my-widget',
  },
];

const LOCAL_CACHE_KEY = 'imp.onboarding.v1';

const storeQuery = (host: OnboardingHostAdapter): string =>
  buildStoreQuery(host.getStoreId?.());

function mirrorLocalState(st: OnboardingState): void {
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(
        LOCAL_CACHE_KEY,
        JSON.stringify({
          dismissed: st.dismissed,
          completed_steps: st.completed_steps,
          updated_ms: st.updated_ms,
        }),
      );
    }
  } catch {
    // Ignore storage quota / private-mode restrictions.
  }
}

/** Creates the collapsible Getting Started / Onboarding tour drawer and inline widget. */
export function createOnboardingController(host: OnboardingHostAdapter): {
  api: OnboardingPaneApi;
  mountInto: (container: HTMLElement, mode: 'drawer' | 'inline') => () => void;
} {
  ensureOnboardingStyles();

  let open = false;
  let busy = false;
  let loading = false;
  let hydrated = false;
  let loadSeq = 0;
  let state: OnboardingState = {
    dismissed: false,
    completed_steps: [],
    total_steps: ONBOARDING_STEPS.length,
    updated_ms: 0,
  };
  const drawerHost = createDrawerHost({
    ariaLabel: 'Getting Started Tour',
    width: 'min(520px, 95vw)',
    className: 'w-onboarding-backdrop',
    cardClassName: 'w-onboarding-drawer',
    dataAttr: 'onboardingDrawer',
    mountInto,
    onClose: () => api.close(),
  });
  const listeners = new Set<() => void>();

  const notify = (): void => {
    for (const fn of listeners) fn();
  };

  function applyState(next: OnboardingState): void {
    state = {
      dismissed: Boolean(next.dismissed),
      completed_steps: Array.isArray(next.completed_steps)
        ? next.completed_steps
        : [],
      total_steps: next.total_steps || ONBOARDING_STEPS.length,
      updated_ms: next.updated_ms || 0,
      store_id: next.store_id,
    };
    mirrorLocalState(state);
    host.onStateChange?.(state);
    notify();
  }

  async function fetchState(): Promise<void> {
    const seq = ++loadSeq;
    loading = true;
    notify();
    try {
      const resp = await host.api<OnboardingState>(
        `/api/onboarding${storeQuery(host)}`,
      );
      if (seq !== loadSeq) return;
      hydrated = true;
      loading = false;
      applyState(resp);
    } catch (err) {
      if (seq !== loadSeq) return;
      hydrated = true;
      loading = false;
      notify();
      host.toast(
        `Failed to load onboarding state: ${String((err as Error)?.message || err)}`,
        'err',
      );
    }
  }

  async function mutateState(payload: Record<string, unknown>): Promise<void> {
    if (busy) return;
    busy = true;
    notify();
    try {
      const resp = await host.api<OnboardingState>(
        `/api/onboarding${storeQuery(host)}`,
        {
          method: 'POST',
          body: payload,
        },
      );
      applyState(resp);
    } catch (err) {
      host.toast(
        `Failed to save onboarding progress: ${String((err as Error)?.message || err)}`,
        'err',
      );
    } finally {
      busy = false;
      notify();
    }
  }

  async function runStepAction(step: StepDefinition): Promise<void> {
    await mutateState({mark_step: step.id});
    if (step.id === 'palette') {
      api.close();
      host.openCommandPalette?.('');
    } else if (step.id === 'inspector') {
      api.close();
      host.openInspector?.('inspector');
    } else if (step.id === 'windows') {
      api.close();
      host.openCommandPalette?.('split');
    } else if (step.id === 'plugins') {
      api.close();
      host.openPlugins?.();
    }
  }

  function mountInto(
    container: HTMLElement,
    mode: 'drawer' | 'inline',
  ): () => void {
    const root = document.createElement('div');
    root.className = 'w-onboarding-inline';
    root.dataset.onboardingRoot = mode;

    const titleEl = document.createElement('h2');
    titleEl.className = 'w-onboarding-title';
    titleEl.textContent = 'Getting Started';
    const countBadge = createBadge('0 / 4', {variant: 'state', state: 'idle'});
    countBadge.dataset.onboardingCount = '1';

    let closeBtn: HTMLElement | null = null;
    if (mode === 'drawer') {
      closeBtn = createButton({
        label: 'Close',
        variant: 'ghost',
        size: 'sm',
        ariaLabel: 'Close Getting Started Tour',
        onClick: () => api.close(),
      });
      closeBtn.dataset.onboardingClose = '1';
    }
    const hdr = createToolbar([titleEl, countBadge], [closeBtn], {
      ariaLabel: 'Getting Started header',
    });
    hdr.classList.add('w-onboarding-hdr');

    const progWrap = document.createElement('div');
    progWrap.className = 'w-onboarding-progress-wrap';
    const progRow = document.createElement('div');
    progRow.className = 'w-onboarding-progress-row';
    const progLabel = document.createElement('span');
    const progStatus = document.createElement('span');
    progStatus.className = 'imp-num';
    progRow.append(progLabel, progStatus);
    const progBar = document.createElement('div');
    progBar.className = 'w-onboarding-bar';
    const progFill = document.createElement('div');
    progFill.className = 'w-onboarding-bar-fill';
    progBar.appendChild(progFill);
    progWrap.append(progRow, progBar);

    const scroll = document.createElement('div');
    scroll.className = 'w-onboarding-scroll';
    const stepList = createList<StepDefinition>({
      items: [],
      gap: 'sm',
      ariaLabel: 'Getting started steps',
      getKey: (step) => step.id,
      renderItem: (step) => document.createTextNode(step.title),
      empty: {
        state: 'empty',
        title: 'No onboarding steps configured',
      },
    });

    const resetBtn = createButton({
      label: 'Reset checklist',
      variant: 'ghost',
      size: 'sm',
      onClick: () => void api.reset(),
    });
    resetBtn.dataset.onboardingReset = '1';

    const dismissBtn = createButton({
      label: "Don't show again",
      variant: 'ghost',
      size: 'sm',
      onClick: () => void api.dismiss(),
    });
    dismissBtn.dataset.onboardingDismiss = '1';

    const footer = createToolbar([resetBtn], [dismissBtn], {
      ariaLabel: 'Onboarding actions',
    });
    footer.classList.add('w-onboarding-footer');

    root.append(hdr, progWrap, scroll, footer);
    container.replaceChildren(root);

    let lastSig = '';
    const draw = (): void => {
      if (!root.isConnected) {
        listeners.delete(draw);
        return;
      }
      const doneSet = new Set<OnboardingStepId>(state.completed_steps);
      const doneCount = doneSet.size;
      const total = ONBOARDING_STEPS.length;
      const isColdLoading = loading && !hydrated;
      const sig = JSON.stringify({
        busy,
        isColdLoading,
        dismissed: state.dismissed,
        steps: Array.from(doneSet).sort(),
      });
      if (sig === lastSig) return;
      lastSig = sig;

      const pct = Math.round((doneCount / total) * 100);
      countBadge.textContent = `${doneCount} / ${total}`;
      countBadge.setAttribute('state', doneCount >= total ? 'ok' : 'idle');
      progLabel.textContent =
        doneCount >= total
          ? 'All quickstart steps completed!'
          : 'Explore Impromptu core workflows at your own pace:';
      progStatus.textContent = `${pct}%`;
      progFill.style.width = `${pct}%`;

      resetBtn.config = {...resetBtn.config, disabled: busy};
      dismissBtn.config = {
        ...dismissBtn.config,
        label: state.dismissed ? 'Welcome pill hidden' : "Don't show again",
        disabled: busy || state.dismissed,
      };

      if (isColdLoading) {
        scroll.replaceChildren(createSkeleton({variant: 'list', lines: 4}));
        return;
      }

      stepList.config = {
        ...stepList.config,
        items: ONBOARDING_STEPS,
        renderItem: (step) => {
          const isDone = doneSet.has(step.id);
          const checkField = createField({
            label: step.title,
            type: 'checkbox',
            checked: isDone,
            disabled: busy,
            onChange: (checked) => {
              void mutateState(
                checked === 'true'
                  ? {mark_step: step.id}
                  : {unmark_step: step.id},
              );
            },
          });
          checkField.classList.add('w-onboarding-step-check');
          if (checkField.controlEl) {
            checkField.controlEl.dataset.onboardingCheck = step.id;
          }

          const stepHead = createToolbar(
            [checkField],
            [createBadge(step.shortcut)],
            {ariaLabel: step.title},
          );
          stepHead.classList.add('w-onboarding-step-actions');

          const bodyNodes: Node[] = [stepHead];
          const desc = document.createElement('p');
          desc.className = 'w-onboarding-step-desc';
          desc.textContent = step.description;
          bodyNodes.push(desc);

          if (step.cliHint) {
            const pre = document.createElement('pre');
            pre.className = 'w-onboarding-code';
            pre.textContent = step.cliHint;
            bodyNodes.push(pre);
          }

          const runBtn = createButton({
            label: isDone ? `${step.actionLabel} ✓` : step.actionLabel,
            variant: isDone ? 'ghost' : 'filled',
            size: 'sm',
            disabled: busy,
            onClick: () => void runStepAction(step),
          });
          runBtn.dataset.onboardingAction = step.id;
          const footerBar = createToolbar([], [runBtn], {
            ariaLabel: `${step.title} actions`,
          });
          footerBar.classList.add('w-onboarding-step-actions');

          const card = createCard({
            elevation: 'low',
            className: `w-onboarding-step${isDone ? ' is-done' : ''}`,
            selected: isDone,
            body: bodyNodes,
            footer: footerBar,
          });
          card.dataset.onboardingStep = step.id;
          return card;
        },
      };
      if (stepList.parentElement !== scroll) {
        scroll.replaceChildren(stepList);
      }
    };

    listeners.add(draw);
    draw();
    return () => {
      listeners.delete(draw);
    };
  }

  const api: OnboardingPaneApi = {
    async open(): Promise<void> {
      drawerHost.ensure();
      open = true;
      host.onOpenChange?.(true);
      drawerHost.open();
      await fetchState();
    },
    close(): void {
      if (!open) return;
      open = false;
      host.onOpenChange?.(false);
      drawerHost.close();
    },
    toggle(): void {
      if (open) api.close();
      else void api.open();
    },
    isOpen: () => open,
    refresh: () => fetchState(),
    async reset(): Promise<void> {
      await mutateState({reset: true});
      host.toast('Onboarding checklist reset', 'ok');
    },
    async dismiss(): Promise<void> {
      await mutateState({dismissed: true});
      api.close();
      host.toast(
        'Getting Started hidden (reopen anytime via /onboarding)',
        'ok',
      );
    },
    getState: () => state,
  };

  return {api, mountInto};
}
