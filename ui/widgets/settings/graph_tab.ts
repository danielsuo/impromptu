import {createBadge, createCard} from '@imp/components';
import {mkSettingsBtn, pluralSettings} from './toml';
import type {EditorMode, SettingsHostAdapter} from './types';

export interface GraphTabContext {
  host: SettingsHostAdapter;
  getPlugins: () => PluginRecordRow[];
  getGraph: () => PluginGraphPayload | null;
  getSelectedNodeId: () => string | null;
  setSelectedNodeId: (id: string | null) => void;
  getFilterKind: () => string;
  setFilterKind: (kind: string) => void;
  getSearchQuery: () => string;
  setSearchQuery: (q: string) => void;
  getPendingPlugins: () => Set<string>;
  onSwitchMode: (mode: EditorMode) => Promise<void>;
  onRefreshMeta: (force: boolean) => Promise<void>;
  onMarkPluginsDirty: () => void;
  onRenderView: () => void;
  onTogglePlugin: (name: string, enabled: boolean) => void;
  onToggleGroup: (
    groupId: string,
    enabled: boolean,
    opts?: { scope?: string; coToggle?: boolean; force?: boolean },
  ) => void;
  onSaveGroupConfig: (groupId: string, scope: string, patch: Record<string, unknown>) => void;
  onRunCheck: () => void;
  onRestartPlugin: (name: string) => void;
  onRemovePlugin: (name: string) => void;
}

export function createGraphTabController(ctx: GraphTabContext): {
  patch: (panel: HTMLElement) => void;
  invalidate: () => void;
} {
  let refs: { countPill: HTMLElement; graphMount: HTMLElement } | null = null;
  let lastGraphSig = '';

  return {
    invalidate(): void {
      lastGraphSig = '';
    },
    patch(panel: HTMLElement): void {
      if (!refs) {
        const countPill = createBadge('0 plugins');
        const graphMount = document.createElement('div');
        graphMount.dataset.pluginGraphMount = '1';
        const card = createCard({
          elevation: 'low',
          title: 'Plugin Dependency Graph',
          actions: [
            countPill,
            mkSettingsBtn(ctx.host, 'Manage Plugins & Skills', { 'data-action': 'graph-open-plugins' }, () => {
              void ctx.onSwitchMode('plugins');
            }),
            mkSettingsBtn(ctx.host, 'Reload', { 'data-action': 'graph-reload' }, () => {
              void ctx.onRefreshMeta(true);
            }),
          ],
          body: graphMount,
        });
        card.dataset.pluginGraphCard = '1';
        panel.appendChild(card);
        refs = { countPill, graphMount };
      }

      const plugins = ctx.getPlugins();
      const graphData = ctx.getGraph();
      const countText = pluralSettings(plugins.length, 'plugin');
      if (refs.countPill.textContent !== countText) refs.countPill.textContent = countText;

      const sig = `${plugins.map((p) => `${p.name}:${p.enabled ? 1 : 0}:${p.config_disabled ? 1 : 0}:${p.runtime?.state || ''}`).join('|')}#${ctx.getSelectedNodeId() || ''}#${ctx.getFilterKind()}#${ctx.getSearchQuery()}#${Array.from(ctx.getPendingPlugins()).join(',')}#${graphData ? `${graphData.nodes?.length || 0}:${graphData.edges?.length || 0}:${graphData.stats?.running_plugins || 0}:${graphData.stats?.disabled_groups || 0}:${graphData.stats?.errors || 0}:${graphData.stats?.warnings || 0}:${graphData.nodes?.filter((n) => n.kind === 'group' && n.meta?.enabled === false).length || 0}` : -1}`;
      if (sig === lastGraphSig) return;
      lastGraphSig = sig;

      const rawEvents = ctx.host.state()?.events;
      const recentEvents: PluginLiveWireEvent[] = Array.isArray(rawEvents)
        ? rawEvents
            .filter((ev) => ev && typeof ev.kind === 'string' && ev.kind !== 'ui_tmux_state')
            .slice(-18)
            .map((ev) => ({
              seq: typeof ev.seq === 'number' ? ev.seq : undefined,
              kind: String(ev.kind),
              actor: typeof ev.actor === 'string' ? ev.actor : undefined,
              created_at:
                typeof ev.created_at === 'string' || typeof ev.created_at === 'number'
                  ? ev.created_at
                  : undefined,
              payload: ev.payload,
            }))
        : [];

      const renderGraphMount = (): void => {
        if (!refs) return;
        ctx.host.pluginGraph()?.render(refs.graphMount, {
          plugins,
          graph: graphData,
          selectedNodeId: ctx.getSelectedNodeId(),
          filterKind: ctx.getFilterKind(),
          searchQuery: ctx.getSearchQuery(),
          recentEvents,
          pendingPlugins: ctx.getPendingPlugins(),
          onSelectNode: (nodeId) => {
            ctx.setSelectedNodeId(nodeId);
            lastGraphSig = '';
            ctx.onMarkPluginsDirty();
            ctx.onRenderView();
          },
          onFilterKind: (kind) => {
            ctx.setFilterKind(kind);
            lastGraphSig = '';
            renderGraphMount();
          },
          onSearchQuery: (query) => {
            ctx.setSearchQuery(query);
            lastGraphSig = '';
            renderGraphMount();
            const inp = refs?.graphMount.querySelector<HTMLInputElement>('[data-plugin-graph-filter]');
            if (inp) {
              inp.focus();
              inp.setSelectionRange(query.length, query.length);
            }
          },
          onTogglePlugin: (name, enabled) => ctx.onTogglePlugin(name, enabled),
          onToggleGroup: (groupId, enabled, opts) => ctx.onToggleGroup(groupId, enabled, opts),
          onSaveGroupConfig: (groupId, scope, patch) =>
            ctx.onSaveGroupConfig(groupId, scope, patch),
          onRunCheck: () => ctx.onRunCheck(),
          onRestartPlugin: (name) => ctx.onRestartPlugin(name),
          onRemovePlugin: (name) => ctx.onRemovePlugin(name),
        });
      };
      renderGraphMount();
    },
  };
}
