/** Host services injected into `ui/widgets/channels/` by the workspace shell. */
export interface ChannelsHostAdapter {
  state: () => StoreState;
  el: <K extends keyof HTMLElementTagNameMap>(
    tag: K,
    attrs?: Record<string, string>,
    ...children: Array<Node | string | null | undefined>
  ) => HTMLElementTagNameMap[K];
  api: <T = Record<string, unknown>>(
    path: string,
    opts?: ApiRequestOptions,
  ) => Promise<ApiResponse<T>>;
  toast: (text: string, level?: ToastLevel, ms?: number) => void;
  refresh: () => Promise<void>;
  relTime: (ms: number | null | undefined) => string;
  agentRole: (a: AgentSummary) => string;
  extractPanes: (root: Record<string, unknown> | null | undefined) => TmuxPane[];
  popup?: (kind: string, title: string, spec?: Record<string, unknown>) => Promise<void>;
  agentBadgeColors?: (
    id: string,
    role?: string,
  ) => { bg: string; fg: string; border: string } | null;
  registerWidget: (desc: WidgetDescriptor) => void;
  rerender?: () => void;
  tmuxState?: () =>
    | { state?: { active_session?: string; sessions?: Array<{ id: string; windows?: TmuxWindowRef[] }> } }
    | undefined;
  navTrail?: () => Array<{ windowId?: string; focusThreadRootId?: string | null }>;
  navBack?: () => Promise<boolean | void>;
  decorateFeedbackPanes?: (paneEl: HTMLElement, win?: TmuxWindowRef | null) => void;
  uploadBlob: (
    att: ComposerPendingAttachment,
  ) => Promise<{ ok: true; item: SlackAttachment } | { ok: false; error: string }>;
  openTrajectoryStream?: (agentId: string, since: number, limit: number) => EventSource;
  openAux?: (detail: { artifactId?: string; blobSha?: string }) => void | Promise<void>;
  renderRichPostBodyOverride?: () =>
    | NonNullable<Window['IMP_SLACK_MD']>['renderRichPostBody']
    | undefined;
}

let activeHost: ChannelsHostAdapter | null = null;

/** Bind the active host adapter used by the channels widgets. */
export function setChannelsHost(host: ChannelsHostAdapter): void {
  activeHost = host;
}

/** Return the active channels host adapter, throwing if not registered yet. */
export function channelsHost(): ChannelsHostAdapter {
  if (!activeHost) {
    throw new Error(
      'Channels widget host is not initialized; call registerChannelsFeature(host) first',
    );
  }
  return activeHost;
}

