export interface PositionedNode {
  node: PluginGraphNode;
  x: number;
  y: number;
  w: number;
  h: number;
  lane: number;
}

/** Options for single-group, forced, or atomic coupled-group enable/disable toggles. */
export interface GroupToggleOptions {
  scope?: string;
  force?: boolean;
  coToggle?: boolean;
}

export interface PluginGraphRenderOptions {
  plugins: PluginRecordRow[];
  graph: PluginGraphPayload | null;
  recentEvents?: PluginLiveWireEvent[];
  subscribeLiveEvents?: (cb: (ev: PluginLiveWireEvent) => void) => () => void;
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
  onToggleGroup?: (group: string, enabled: boolean, opts?: GroupToggleOptions) => void;
  onSaveGroupConfig?: (group: string, scope: string, patch: Record<string, unknown>) => void;
  onRunCheck?: () => void;
  onRestartPlugin: (name: string) => void;
  onRemovePlugin: (name: string) => void;
  onOpenPlugins?: () => void;
}

export interface PluginGraphHostAdapter {
  el: <K extends keyof HTMLElementTagNameMap>(
    tag: K,
    attrs?: Record<string, string>,
    ...children: Array<Node | string | null | undefined>
  ) => HTMLElementTagNameMap[K];
}

