export interface ProjectItem {
  id: string;
  slug: string;
  title: string;
  summary: string;
  status: string;
  workspace: string;
  store_path: string;
  store_id: string;
  health_node_id: string;
  roadmap_node_id: string;
  windows: string[];
  source: 'store' | 'workspace' | 'mounted' | 'discovered';
  is_active_store: boolean;
  node?: StoreNode;
}

export interface ProjectsPaneState {
  query: string;
  showNewForm: boolean;
}

export interface ProjectHealthSummary {
  crate_count?: number;
  total_prod_loc?: number;
  strict_arch?: boolean;
}

export interface ProjectStats {
  openWork: number;
  activeWork: number;
  doneWork: number;
  workNodes: StoreNode[];
  liveAgents: number;
  totalAgents: number;
  health?: ProjectHealthSummary;
  shippedCount: number;
  plannedCount: number;
  latestTs: number;
  subtitle: string;
}

export interface ProjectNodeFormatter {
  humanizeNodeStatus: (raw: string) => string;
  deriveNodeHeadline: (node: StoreNode, opts?: { defaultKind?: string }) => string;
}

export interface ProjectsHostAdapter {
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
  relTime: (ms: number | null | undefined) => string;
  fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) => string;
  extractPanes: (root: Record<string, unknown> | null | undefined) => TmuxPane[];
  registerWidget: (desc: WidgetDescriptor) => void;
  optimisticSelectWindow: (target: string) => (() => void) | undefined;
  windowsCache: () => StoreWindowDesc[];
  applySnapshot: (data: unknown, initial?: boolean) => void;
  stageEl: () => HTMLElement | null;
  nodeFormatter: () => ProjectNodeFormatter | null;
  tmuxState?: () => { active_session?: string; sessions?: TmuxSessionRef[] } | null | undefined;
}
