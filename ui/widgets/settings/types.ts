export interface ConfigSourceDesc {
  id: string;
  kind: string;
  path?: string | null;
  loaded: boolean;
  format?: string;
  summary?: string;
}

export interface ConfigFieldSchema {
  key: string;
  type: string;
  nullable?: boolean;
  secret?: boolean;
  restart_required?: boolean;
  default?: unknown;
  description?: string;
}

export interface ConfigSectionSchema {
  section: string;
  title: string;
  is_array?: boolean;
  fields?: ConfigFieldSchema[];
}

export interface ConfigResponse {
  ok?: boolean;
  error?: string;
  config_path?: string | null;
  exists?: boolean;
  writable?: boolean;
  format?: string;
  config?: Record<string, unknown>;
  schema?: ConfigSectionSchema[];
  toml?: string;
  sources?: ConfigSourceDesc[];
  runtime_summary?: Record<string, unknown>;
  restart_required_keys?: string[];
  saved_at_ms?: number;
}

export type EditorMode = 'structured' | 'plugins' | 'graph' | 'inspector' | 'raw';
export type RawFormat = 'toml' | 'json';

export interface SettingsBannerState {
  kind: 'ok' | 'err' | 'info';
  text: string;
}

export interface DirtyGuardEntry {
  isDirty: () => boolean;
  discardDraft: () => void;
}

export interface KeyedSlotSpec<T extends HTMLElement> {
  key: string;
  create: () => T;
  update: (el: T) => void;
}

export interface SectionTreeNode {
  path: string;
  parts: string[];
  title: string;
  isStoreArray: boolean;
  isObjSection: boolean;
  scalarKeys: string[];
  schemaFields: Map<string, ConfigFieldSchema>;
  storesArr: Array<Record<string, unknown>>;
  children: SectionTreeNode[];
  descendantPaths: string[];
  selfOrTitleMatch: boolean;
  matchedFields: Set<string>;
  matchedStores: Set<number>;
  anyMatch: boolean;
  matchCount: number;
}

export interface FieldSlotState {
  ftype: string;
  baseLabel: string;
  onUpdate: (next: unknown) => void;
}

export interface SkillsPathsAdapter {
  mount: (opts: {
    shortenPath: (raw: string) => string;
    formatError: (status: number, serverErr: string | undefined, action: string) => string;
    onBanner: (b: SettingsBannerState) => void;
    onMutated: () => Promise<void>;
  }) => { card: HTMLElement; update: (rows: SkillPathRow[]) => void };
}

export interface PluginGraphAdapter {
  render: (
    mount: HTMLElement,
    opts: {
      plugins: PluginRecordRow[];
      graph: PluginGraphPayload | null;
      recentEvents?: PluginLiveWireEvent[];
      selectedNodeId: string | null;
      filterKind: string;
      scopeFilter?: string;
      groupKindFilter?: string;
      onlyIssues?: boolean;
      searchQuery: string;
      pendingPlugins: Set<string>;
      onSelectNode: (nodeId: string | null) => void;
      onFilterKind: (kind: string) => void;
      onScopeFilter?: (scope: string) => void;
      onGroupKindFilter?: (groupKind: string) => void;
      onOnlyIssues?: (only: boolean) => void;
      onSearchQuery: (query: string) => void;
      onTogglePlugin: (name: string, enabled: boolean) => void;
      onSaveGroupConfig?: (group: string, scope: string, patch: Record<string, unknown>) => void;
      onToggleGroup?: (
        group: string,
        enabled: boolean,
        opts?: { scope?: string; force?: boolean; coToggle?: boolean },
      ) => void;
      onRunCheck?: () => void;
      onRestartPlugin: (name: string) => void;
      onRemovePlugin: (name: string) => void;
    },
  ) => void;
}

export interface SettingsHostAdapter {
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
  extractPanes: (root: Record<string, unknown> | null | undefined) => TmuxPane[];
  registerWidget: (desc: WidgetDescriptor) => void;
  tmuxState: () => { state?: { active_session?: string; sessions?: TmuxSessionRef[] } } | undefined;
  runTmuxCmd: (payload: TmuxCmdPayload) => Promise<unknown>;
  activateWindow: (id: string) => Promise<boolean>;
  optimisticSelectWindow?: (winId: string) => () => void;
  applySnapshot: (data: unknown, initial?: boolean) => void;
  isDevMode: () => boolean;
  setDevMode: (next: boolean) => void;
  setShortcuts: (next: Partial<UiShortcutsMap>) => void;
  openSettingsChordHint: () => string;
  openUpdateDialog: (opts: { mode?: 'inspect' | 'upgrade' | 'restart'; anchor?: HTMLElement | null }) => void;
  skillsPaths: () => SkillsPathsAdapter | null;
  pluginGraph: () => PluginGraphAdapter | null;
}
