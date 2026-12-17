export type AgentStatusBucket = 'attention' | 'working' | 'waiting' | 'stopped';

export interface AgentAttentionInfo {
  bucket: AgentStatusBucket;
  severity: number;
  kind: string;
  reason: string;
  isError: boolean;
}

export interface OptimisticModelEntry {
  model: string;
  prevModel: string;
  pending: boolean;
}

export interface OptimisticStatusEntry {
  status: string;
  prevStatus: string;
  pending: boolean;
}

export interface OptimisticSelectionEntry {
  selectedId: string;
  prevId: string;
  rawAtClick: string;
}

export interface AmPaneState {
  selected: Set<string>;
  query: string;
  collapsedGroups: Set<string>;
  modelDrafts: Map<string, string>;
  inFlight: Map<string, string>;
  bulkTargetModel: string;
  bulkBusy: boolean;
  bulkResult: { ok: boolean; text: string } | null;
  createPrincipal: string;
  createRole: string;
  createModel: string;
  createStoreId: string;
  showCreateForm: boolean;
}

export interface KeyedChildSpec {
  key: string;
  render: () => HTMLElement;
  update: (el: HTMLElement) => void;
}

export interface BulkApiResponse {
  ok?: boolean;
  action?: string;
  total?: number;
  succeeded?: number;
  failed?: number;
  results?: Array<{ agent_id?: string; store_id?: string; ok?: boolean; error?: string }>;
  error?: string;
}

export interface AgentHeadroom {
  bucketKey: string;
  noLimit: boolean;
  pct: number | null;
}

export interface ModelPickerAdapter {
  formatTrigger: (btn: HTMLButtonElement, slug: string, opts?: { busy?: boolean }) => void;
  resolveModel: (slug: string) => { bucketKey?: string; noLimit?: boolean; quotaPct?: number | null } | null;
  open: (opts: {
    mode: 'row' | 'bulk';
    agentId?: string;
    title?: string;
    current?: string;
    anchor: HTMLElement;
    onSelect: (slug: string) => Promise<void> | void;
  }) => void;
}

export interface AgentsHostAdapter {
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
  refresh: () => Promise<void> | void;
  relTime: (ms: number | null | undefined) => string;
  agentRole: (a: AgentSummary) => string;
  fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) => string;
  fmtCompact: (v: unknown) => string;
  fmtPct: (v: unknown, digits?: number) => string;
  registerWidget: (desc: WidgetDescriptor) => void;
  jumpToNode: (ctx: TmuxWidgetContext, nodeId: string) => Promise<void>;
  modelPicker: () => ModelPickerAdapter | null;
  mountTrajectoryFeed?: (opts: {
    host: HTMLElement;
    feedEl: HTMLElement;
    toolbarHost?: HTMLElement | null;
    agentId: string;
    compact?: boolean;
  }) => { setAgent: (aid: string) => void; destroy: () => void } | null;
  uploadBlob: (
    att: ComposerPendingAttachment,
  ) => Promise<{ ok: true; item: SlackAttachment } | { ok: false; error: string }>;
}
