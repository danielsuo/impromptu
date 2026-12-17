/** Thin ES2022 loader bridge for `ui/widgets/channels/` (`@imp/*`). */
(() => {
  interface ChannelsMod {
    registerChannelsFeature: (host: unknown) => {
      md: NonNullable<Window['IMP_SLACK_MD']>;
      index: ImpSlackIndexApi;
      live: NonNullable<Window['IMP_SLACK_LIVE']>;
      views: {
        renderChannelsWidget: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
        renderChannelFeedWidget: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
        renderThreadWidget: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
      };
    };
  }

  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const I = (): ImpApi => window.IMP!;
  const regWidget = (
    kind: string,
    title: string,
    render: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void | Promise<void>,
  ): void => {
    const reg = I()?.registerWidget;
    if (typeof reg === 'function') {
      reg({
        kind,
        title,
        splitMenu: true,
        preserveDom: true,
        render: render as unknown as WidgetDescriptor['render'],
      });
    } else {
      W[kind] = render as unknown as TmuxWidgetFn;
      const splitKinds = (window.TMUX_SPLIT_KINDS = window.TMUX_SPLIT_KINDS || []);
      if (!splitKinds.some((k) => k.kind === kind)) {
        splitKinds.push({ kind, title });
      }
    }
  };

  let handle: ReturnType<ChannelsMod['registerChannelsFeature']> | null = null;
  let pending: Promise<ReturnType<ChannelsMod['registerChannelsFeature']>> | null = null;

  const host = {
    state: () => I().state(),
    el: <K extends keyof HTMLElementTagNameMap>(
      tag: K,
      attrs?: Record<string, string>,
      ...children: Array<Node | string | null | undefined>
    ) => I().el(tag, attrs, ...children),
    api: <T = Record<string, unknown>>(path: string, opts?: ApiRequestOptions) => I().api<T>(path, opts),
    toast: (text: string, level?: ToastLevel, ms?: number) => I().toast(text, level, ms),
    refresh: () => Promise.resolve(I().refresh()),
    relTime: (ms: number | null | undefined) => I().relTime(ms),
    agentRole: (a: AgentSummary) => I().agentRole(a),
    extractPanes: (root: Record<string, unknown> | null | undefined) => I().extractPanes(root || undefined),
    popup: (kind: string, title: string, spec?: Record<string, unknown>) =>
      typeof I().popup === 'function' ? I().popup!(kind, title, spec) : Promise.resolve(),
    agentBadgeColors: (id: string, role?: string) => {
      const fn = (I() as unknown as {
        agentBadgeColors?: (id: string, role?: string) => { bg: string; fg: string; border: string } | null;
      }).agentBadgeColors;
      return typeof fn === 'function' ? fn(id, role) : null;
    },
    registerWidget: (desc: WidgetDescriptor) => I().registerWidget?.(desc),
    rerender: () => {
      if (typeof window.TMUX_RERENDER === 'function') window.TMUX_RERENDER();
    },
    tmuxState: () =>
      window.IMP_TMUX_STATE?.() as
        | { state?: { active_session?: string; sessions?: TmuxSessionRef[] } }
        | undefined,
    navTrail: () => window.IMP_NAV?.trail() || [],
    navBack: () => (window.IMP_NAV?.back ? window.IMP_NAV.back() : Promise.resolve(false)),
    decorateFeedbackPanes: (paneEl: HTMLElement, win?: TmuxWindowRef | null) =>
      window.IMP_FEEDBACK?.decoratePanes?.(paneEl, win),
    uploadBlob: (att: ComposerPendingAttachment) => I().uploadBlob!(att),
    openTrajectoryStream: (agentId: string, since: number, limit: number) =>
      new EventSource(`/api/agents/${encodeURIComponent(agentId)}/trajectory?since=${since}&limit=${limit}`),
    openAux: (detail: { artifactId?: string; blobSha?: string }): void => {
      if (detail.artifactId && window.IMP_AUX?.openArtifact) {
        void window.IMP_AUX.openArtifact(detail.artifactId);
        return;
      }
      if (detail.blobSha && window.IMP_AUX?.openBlob) {
        void window.IMP_AUX.openBlob(detail.blobSha);
        return;
      }
      window.dispatchEvent(new CustomEvent('imp:aux-open', { detail }));
    },
    renderRichPostBodyOverride: () => window.IMP_SLACK_MD?.renderRichPostBody,
  };

  const featureUrl = '/widgets/channels/index.js';
  const load = (): Promise<ReturnType<ChannelsMod['registerChannelsFeature']>> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<ChannelsMod>)
        .then((m) => {
          handle = m.registerChannelsFeature(host);
          if (!window.IMP_SLACK_MD) window.IMP_SLACK_MD = handle.md;
          if (!window.IMP_SLACK_INDEX) window.IMP_SLACK_INDEX = handle.index;
          if (!window.IMP_SLACK_LIVE) window.IMP_SLACK_LIVE = handle.live;
          if (
            document.querySelector(
              '#stage [data-pane-kind="channels"], #stage [data-pane-kind="channel-feed"], #stage [data-pane-kind="thread"]',
            )
          ) {
            window.TMUX_RERENDER?.();
          }
          return handle;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };

  regWidget('channels', 'Channels', (b, p, c) =>
    handle ? handle.views.renderChannelsWidget(b, p, c) : load().then((h) => h.views.renderChannelsWidget(b, p, c)),
  );
  regWidget('channel-feed', 'Channel', (b, p, c) =>
    handle
      ? handle.views.renderChannelFeedWidget(b, p, c)
      : load().then((h) => h.views.renderChannelFeedWidget(b, p, c)),
  );
  regWidget('thread', 'Thread', (b, p, c) =>
    handle ? handle.views.renderThreadWidget(b, p, c) : load().then((h) => h.views.renderThreadWidget(b, p, c)),
  );
  void load().catch(() => {});
})();
