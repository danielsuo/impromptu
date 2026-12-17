/** Thin ES2022 loader bridge for `ui/widgets/agents/` (`@imp/*`). */
(() => {
  type ImpWithFmt = ImpApi & {
    fmtNumber?: (v: unknown, opts?: Intl.NumberFormatOptions) => string;
    fmtCompact?: (v: unknown) => string;
    fmtPct?: (v: unknown, digits?: number) => string;
  };
  interface AgentsMod {
    registerAgentsFeature: (host: unknown) => {
      lastSeenMs: (a: AgentSummary) => number;
      renderAgentManager: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
      renderAgentDetail: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
    };
  }
  const W = (window.TMUX_WIDGETS = window.TMUX_WIDGETS || {});
  const I = (): ImpWithFmt => window.IMP as ImpWithFmt;
  const regWidget = (desc: {
    kind: string;
    title: string;
    splitMenu?: boolean;
    preserveDom?: boolean;
    render: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void | Promise<void>;
  }): void => {
    const reg = I()?.registerWidget;
    if (typeof reg === 'function') reg(desc as unknown as WidgetDescriptor);
    else W[desc.kind] = desc.render as unknown as TmuxWidgetFn;
  };
  const fallbackLastSeenMs = (a: AgentSummary): number =>
    Number(a.last_seen_ms || a.heartbeat_ms || (a.meta && a.meta.heartbeat_ms) || a.updated_at || 0);
  window.IMP_AGENT_FMT = { lastSeenMs: fallbackLastSeenMs };

  const host = {
    state: () => I().state(),
    el: <K extends keyof HTMLElementTagNameMap>(
      tag: K,
      attrs?: Record<string, string>,
      ...children: Array<Node | string | null | undefined>
    ) => I().el(tag, attrs, ...children),
    api: <T = Record<string, unknown>>(path: string, opts?: ApiRequestOptions) => I().api<T>(path, opts),
    toast: (text: string, level?: ToastLevel, ms?: number) => I().toast(text, level, ms),
    refresh: () => I().refresh(),
    relTime: (ms: number | null | undefined) => I().relTime(ms),
    agentRole: (a: AgentSummary) => I().agentRole(a),
    fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) =>
      I().fmtNumber ? I().fmtNumber!(v, opts) : String(v ?? 0),
    fmtCompact: (v: unknown) => (I().fmtCompact ? I().fmtCompact!(v) : String(v ?? 0)),
    fmtPct: (v: unknown, digits = 1) =>
      I().fmtPct ? I().fmtPct!(v, digits) : `${Number(v ?? 0).toFixed(digits)}%`,
    registerWidget: (desc: WidgetDescriptor) => I().registerWidget?.(desc),
    jumpToNode: (ctx: TmuxWidgetContext, nodeId: string) =>
      window.IMP_JUMP_TO_NODE ? window.IMP_JUMP_TO_NODE(ctx, nodeId) : Promise.resolve(),
    modelPicker: () => window.IMP_MODEL_PICKER || null,
    mountTrajectoryFeed: (opts: {
      host: HTMLElement;
      feedEl: HTMLElement;
      toolbarHost?: HTMLElement | null;
      agentId: string;
      compact?: boolean;
    }) => (typeof window.IMP_MOUNT_TRAJECTORY_FEED === 'function' ? window.IMP_MOUNT_TRAJECTORY_FEED(opts) : null),
    uploadBlob: (att: ComposerPendingAttachment) => I().uploadBlob!(att),
  };
  type Handle = ReturnType<AgentsMod['registerAgentsFeature']>;
  let handle: Handle | null = null;
  let pending: Promise<Handle> | null = null;
  const featureUrl = '/widgets/agents/index.js';
  const load = (): Promise<Handle> => {
    if (handle) return Promise.resolve(handle);
    if (!pending) {
      pending = (import(featureUrl) as Promise<AgentsMod>)
        .then((m) => {
          handle = m.registerAgentsFeature(host);
          window.IMP_AGENT_FMT = { lastSeenMs: handle.lastSeenMs };
          return handle;
        })
        .catch((err) => {
          pending = null;
          throw err;
        });
    }
    return pending;
  };
  regWidget({
    kind: 'agent-manager',
    title: 'Agent Manager',
    splitMenu: true,
    preserveDom: true,
    render: (b, p, c) => (handle ? handle.renderAgentManager(b, p, c) : load().then((h) => h.renderAgentManager(b, p, c))),
  });
  regWidget({
    kind: 'agents',
    title: 'Agents',
    splitMenu: false,
    preserveDom: true,
    render: (b, p, c) => (handle ? handle.renderAgentManager(b, p, c) : load().then((h) => h.renderAgentManager(b, p, c))),
  });
  regWidget({
    kind: 'agent-detail',
    title: 'Agent Detail',
    splitMenu: true,
    preserveDom: true,
    render: (b, p, c) => (handle ? handle.renderAgentDetail(b, p, c) : load().then((h) => h.renderAgentDetail(b, p, c))),
  });
})();
