import {
  buildStoreQuery,
  createBadge,
  createButton,
  createCard,
  createDrawerHost,
  createList,
  createSection,
  createSkeleton,
  createStateCard,
  createToolbar,
} from '@imp/components';

import {ensureFrictionPaneStyles} from './styles';
import type {
  ContextualTip,
  FrictionApiResponse,
  FrictionHostAdapter,
  FrictionPaneApi,
  FrictionSignal,
  LearningSuggestion,
} from './types';

const storeQuery = (
  host: FrictionHostAdapter,
  extra?: Record<string, string | undefined>,
): string => buildStoreQuery(host.getStoreId?.(), extra);

/** Creates the collapsible Friction Diagnosis & Learning Insights drawer and inline widget. */
export function createFrictionController(host: FrictionHostAdapter): {
  api: FrictionPaneApi;
  mountInto: (container: HTMLElement, mode: 'drawer' | 'inline') => () => void;
} {
  ensureFrictionPaneStyles();

  let open = false;
  let showDismissed = false;
  let loading = false;
  let loadSeq = 0;
  let data: FrictionApiResponse | null = null;
  const drawerHost = createDrawerHost({
    ariaLabel: 'Learning & Friction Insights',
    width: 'min(540px, 95vw)',
    className: 'w-friction-backdrop',
    cardClassName: 'w-friction-drawer',
    dataAttr: 'frictionDrawer',
    mountInto,
    onClose: () => api.close(),
  });
  const inFlightKeys = new Set<string>();
  const listeners = new Set<() => void>();

  const notify = (): void => {
    for (const fn of listeners) fn();
  };

  async function fetchFriction(): Promise<void> {
    const seq = ++loadSeq;
    loading = true;
    notify();
    try {
      const qs = storeQuery(host, {
        include_dismissed: showDismissed ? 'true' : undefined,
      });
      const resp = await host.api<FrictionApiResponse>(`/api/friction${qs}`);
      if (seq !== loadSeq) return;
      data = resp;
      host.onCountChange?.(
        resp.active_count ?? 0,
        resp.report?.friction_score ?? 0,
      );
    } catch (err) {
      if (seq !== loadSeq) return;
      host.toast(
        `Failed to load friction insights: ${String((err as Error)?.message || err)}`,
        'err',
      );
    } finally {
      if (seq === loadSeq) {
        loading = false;
        notify();
      }
    }
  }

  async function dismissItem(
    key: string,
    kind: string,
    title: string,
    undismiss = false,
  ): Promise<void> {
    if (inFlightKeys.has(key)) return;
    inFlightKeys.add(key);
    notify();
    try {
      await host.api(`/api/friction/dismiss${storeQuery(host)}`, {
        method: 'POST',
        body: {key, kind, title, undismiss},
      });
      host.toast(undismiss ? 'Restored insight' : 'Dismissed insight', 'ok');
      await fetchFriction();
    } catch (err) {
      host.toast(
        `Dismiss failed: ${String((err as Error)?.message || err)}`,
        'err',
      );
    } finally {
      inFlightKeys.delete(key);
      notify();
    }
  }

  async function crystallizeSuggestion(s: LearningSuggestion): Promise<void> {
    if (inFlightKeys.has(s.key)) return;
    inFlightKeys.add(s.key);
    notify();
    try {
      const res = await host.api<{node?: {id?: string}}>(
        `/api/friction/crystallize${storeQuery(host)}`,
        {
          method: 'POST',
          body: {
            title: s.title,
            rationale: s.rationale,
            action_hint: s.action_hint,
            suggestion_kind: s.kind,
            signal_kinds: s.signal_kinds,
            dismiss_key: s.key,
          },
        },
      );
      host.toast(
        `Crystallized to Decision${res?.node?.id ? ` (${res.node.id})` : ''}`,
        'ok',
      );
      await fetchFriction();
    } catch (err) {
      host.toast(
        `Crystallize failed: ${String((err as Error)?.message || err)}`,
        'err',
      );
    } finally {
      inFlightKeys.delete(s.key);
      notify();
    }
  }

  function renderTipCard(tip: ContextualTip): HTMLElement {
    const busy = inFlightKeys.has(tip.key);
    const dismissBtn = createButton({
      label: tip.dismissed ? 'Restore' : 'Dismiss',
      variant: 'ghost',
      size: 'sm',
      disabled: busy,
      onClick: () =>
        void dismissItem(tip.key, 'tip', tip.title, Boolean(tip.dismissed)),
    });
    dismissBtn.dataset.frictionDismissTip = tip.key;
    const footerBar = createToolbar([], [dismissBtn], {
      ariaLabel: `${tip.title} actions`,
    });
    footerBar.classList.add('w-friction-actions');

    const card = createCard({
      elevation: 'low',
      className: `w-friction-card${tip.dismissed ? ' is-dismissed' : ''}`,
      title: tip.title,
      actions: [createBadge(tip.category, {variant: 'state', state: 'idle'})],
      body: tip.body,
      footer: footerBar,
    });
    card.dataset.frictionTipKey = tip.key;
    return card;
  }

  function renderSuggestionCard(s: LearningSuggestion): HTMLElement {
    const busy = inFlightKeys.has(s.key);
    const dismissBtn = createButton({
      label: s.dismissed ? 'Restore' : 'Dismiss',
      variant: 'ghost',
      size: 'sm',
      disabled: busy,
      onClick: () =>
        void dismissItem(s.key, s.kind, s.title, Boolean(s.dismissed)),
    });
    dismissBtn.dataset.frictionDismissSuggestion = s.key;

    const actionBtns: Node[] = [dismissBtn];
    if (!s.dismissed) {
      const crystalBtn = createButton({
        label: busy ? 'Saving…' : 'Crystallize to Decision',
        variant: 'filled',
        size: 'sm',
        loading: busy,
        disabled: busy,
        onClick: () => void crystallizeSuggestion(s),
      });
      crystalBtn.dataset.frictionCrystallize = s.key;
      actionBtns.push(crystalBtn);
    }
    const footerBar = createToolbar([], actionBtns, {
      ariaLabel: `${s.title} actions`,
    });
    footerBar.classList.add('w-friction-actions');

    const bodyNodes: Node[] = [document.createTextNode(s.rationale)];
    if (s.action_hint) {
      const hint = document.createElement('p');
      hint.className = 'w-friction-card-hint';
      hint.textContent = s.action_hint;
      bodyNodes.push(hint);
    }

    const card = createCard({
      elevation: 'low',
      className: `w-friction-card${s.dismissed ? ' is-dismissed' : ''}`,
      title: s.title,
      actions: [
        createBadge(s.kind, {variant: 'state', state: 'idle'}),
        createBadge(`${s.confidence}%`),
      ],
      body: bodyNodes,
      footer: footerBar,
    });
    card.dataset.frictionSuggestionKey = s.key;
    return card;
  }

  function renderSignalCard(sigItem: FrictionSignal): HTMLElement {
    const bodyNodes: Node[] = [document.createTextNode(sigItem.summary)];
    if (Array.isArray(sigItem.samples) && sigItem.samples.length > 0) {
      const sampleList = createList<string>({
        items: sigItem.samples,
        gap: 'none',
        className: 'w-friction-samples',
        ariaLabel: 'Observed signal samples',
        getKey: (_sample, idx) => String(idx),
        renderItem: (sample) => document.createTextNode(sample),
      });
      bodyNodes.push(sampleList);
    }
    const card = createCard({
      elevation: 'low',
      className: 'w-friction-card',
      title: sigItem.tool_or_target
        ? `${sigItem.kind} · ${sigItem.tool_or_target}`
        : sigItem.kind,
      actions: [createBadge(`${sigItem.occurrences}× · ${sigItem.confidence}%`)],
      body: bodyNodes,
    });
    card.dataset.frictionSignalKind = sigItem.kind;
    return card;
  }

  function mountInto(
    container: HTMLElement,
    mode: 'drawer' | 'inline',
  ): () => void {
    const root = document.createElement('div');
    root.className = 'w-friction-inline';
    root.dataset.frictionRoot = mode;

    const titleEl = document.createElement('h2');
    titleEl.className = 'w-friction-title';
    titleEl.textContent = 'Learning & Friction';
    const scoreBadge = createBadge('0/100', {variant: 'state', state: 'ok'});
    scoreBadge.dataset.frictionScore = '1';

    const refreshBtn = createButton({
      label: 'Refresh',
      variant: 'ghost',
      size: 'sm',
      onClick: () => void fetchFriction(),
    });
    let closeBtn: HTMLElement | null = null;
    if (mode === 'drawer') {
      closeBtn = createButton({
        label: 'Collapse',
        variant: 'ghost',
        size: 'sm',
        ariaLabel: 'Collapse Learning & Friction Drawer',
        onClick: () => api.close(),
      });
      closeBtn.dataset.frictionClose = '1';
    }
    const hdr = createToolbar(
      [titleEl, scoreBadge],
      [refreshBtn, closeBtn],
      {ariaLabel: 'Learning and Friction header'},
    );
    hdr.classList.add('w-friction-hdr');

    const summaryBar = createToolbar([], [], {ariaLabel: 'Friction summary'});
    summaryBar.classList.add('w-friction-summary');

    const scroll = document.createElement('div');
    scroll.className = 'w-friction-scroll';

    root.append(hdr, summaryBar, scroll);
    container.replaceChildren(root);

    let lastSig = '';
    const draw = (): void => {
      if (!root.isConnected) {
        listeners.delete(draw);
        return;
      }
      const rep = data?.report ?? null;
      const score = rep?.friction_score ?? 0;
      scoreBadge.textContent = `${score}/100`;
      scoreBadge.setAttribute('state', score >= 70 ? 'bad' : score >= 30 ? 'warn' : 'ok');

      const sig = JSON.stringify({
        loading,
        showDismissed,
        score,
        summary: rep?.summary ?? '',
        busy: Array.from(inFlightKeys).sort(),
        active: data?.active_count ?? 0,
        dismissed: data?.dismissed_count ?? 0,
        tips: rep?.tips?.map((t) => `${t.key}:${t.dismissed ? 1 : 0}`) ?? [],
        sugs:
          rep?.suggestions?.map((s) => `${s.key}:${s.dismissed ? 1 : 0}`) ?? [],
        sigs: rep?.signals?.map((s) => `${s.kind}:${s.occurrences}`) ?? [],
      });
      if (sig === lastSig) return;
      lastSig = sig;

      const summaryText =
        rep?.summary ||
        (loading
          ? 'Analyzing session traces…'
          : 'No friction detected in this session.');
      let toggleBtn: HTMLElement | null = null;
      if ((data?.dismissed_count ?? 0) > 0 || showDismissed) {
        toggleBtn = createButton({
          label: showDismissed
            ? 'Hide dismissed'
            : `Show dismissed (${data?.dismissed_count ?? 0})`,
          variant: 'ghost',
          size: 'sm',
          onClick: () => {
            showDismissed = !showDismissed;
            void fetchFriction();
          },
        });
        toggleBtn.dataset.frictionToggleDismissed = '1';
      }
      summaryBar.setItems([summaryText], [toggleBtn], {
        ariaLabel: 'Friction summary',
      });
      summaryBar.classList.add('w-friction-summary');

      if (loading && !rep) {
        scroll.replaceChildren(
          createSkeleton({variant: 'list', lines: 4}),
          createStateCard({
            state: 'loading',
            title: 'Analyzing session traces…',
          }),
        );
        return;
      }

      const tips = Array.isArray(rep?.tips) ? rep.tips : [];
      const suggestions = Array.isArray(rep?.suggestions)
        ? rep.suggestions
        : [];
      const signals = Array.isArray(rep?.signals) ? rep.signals : [];

      if (
        tips.length === 0 &&
        suggestions.length === 0 &&
        signals.length === 0
      ) {
        scroll.replaceChildren(
          createStateCard({
            state: 'empty',
            title: 'No active friction signals',
            message:
              'Session looks healthy — no active friction signals or pending tips.',
          }),
        );
        return;
      }

      const sections: Node[] = [];
      if (suggestions.length > 0) {
        sections.push(
          createSection({
            title: 'Suggested Actions',
            count: suggestions.length,
            collapsible: false,
            content: createList<LearningSuggestion>({
              items: suggestions,
              gap: 'sm',
              ariaLabel: 'Suggested actions',
              getKey: (s) => s.key,
              renderItem: renderSuggestionCard,
            }),
          }),
        );
      }

      if (tips.length > 0) {
        sections.push(
          createSection({
            title: 'Contextual Tips',
            count: tips.length,
            collapsible: false,
            content: createList<ContextualTip>({
              items: tips,
              gap: 'sm',
              ariaLabel: 'Contextual tips',
              getKey: (t) => t.key,
              renderItem: renderTipCard,
            }),
          }),
        );
      }

      if (signals.length > 0) {
        sections.push(
          createSection({
            title: 'Observed Signals',
            count: signals.length,
            collapsible: false,
            content: createList<FrictionSignal>({
              items: signals,
              gap: 'sm',
              ariaLabel: 'Observed signals',
              getKey: (s, idx) => `${s.kind}:${s.tool_or_target || ''}:${idx}`,
              renderItem: renderSignalCard,
            }),
          }),
        );
      }
      scroll.replaceChildren(...sections);
    };

    listeners.add(draw);
    draw();
    return () => {
      listeners.delete(draw);
    };
  }

  const api: FrictionPaneApi = {
    async open(): Promise<void> {
      drawerHost.ensure();
      open = true;
      drawerHost.open();
      await fetchFriction();
    },
    close(): void {
      if (!open) return;
      open = false;
      drawerHost.close();
    },
    toggle(): void {
      if (open) api.close();
      else void api.open();
    },
    isOpen: () => open,
    refresh: () => fetchFriction(),
    activeCount: () => data?.active_count ?? 0,
  };

  return {api, mountInto};
}
