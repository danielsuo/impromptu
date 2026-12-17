export interface HealthCrateStat {
  crate: string;
  prod_loc?: number;
  test_loc?: number;
  files?: number;
}

export interface HealthSummaryBody {
  status?: string;
  strict_arch?: boolean;
  tests_passed?: boolean;
  oss_purity?: boolean;
  total_prod_loc?: number;
  total_test_loc?: number;
  crate_count?: number;
  ts_files?: number;
  oss_export_files?: number;
  copybara_files?: number;
  dup_body_groups?: number;
  unused_pub_items?: number;
  clippy_allows?: number;
  hand_rolled?: number;
  third_party_crates?: number;
  warnings?: string[];
  findings?: string[];
  crates?: HealthCrateStat[];
  updated_at?: string;
  workspace?: string;
}

export interface RoadmapEntry {
  id: string;
  title: string;
  detail: string;
  phase?: string;
  status?: string;
  kind: 'roadmap' | 'feature';
}

export interface RoadmapPaneState {
  tab: 'all' | 'roadmap' | 'feature';
  query: string;
}

export type NodesScope = 'outstanding' | 'work' | 'all' | 'task' | 'catalog';

export interface ImpromptuNodeFormatter {
  humanizeNodeStatus: (raw: string) => string;
  deriveNodeHeadline: (node: StoreNode) => string;
  deriveNodeSubtitle: (node: StoreNode, headline: string) => string;
}

export interface ImpromptuTagSupport {
  applyNodeRowTags: (
    row: HTMLElement,
    pane: TmuxPane,
    nodeId: string,
    st: StoreState,
  ) => boolean;
}

export interface ImpromptuHostAdapter {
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
  rerender: () => void;
  registerWidget: (desc: WidgetDescriptor) => void;
  registerDecorator: (dec: WidgetDecorator) => void;
  nodeFormatter: () => ImpromptuNodeFormatter | null;
  tagSupport: () => ImpromptuTagSupport | null;
}
