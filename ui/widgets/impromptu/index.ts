import { renderHealthPane, renderRoadmapPane } from './catalog_views';
import {
  createConversationDecorator,
  createNodeDetailDecorator,
  createNodesDecorator,
  jumpToNodeInWork,
} from './nodes_views';
import { ensureImpromptuStyles } from './styles';
import type { ImpromptuHostAdapter } from './types';

export type {
  HealthCrateStat,
  HealthSummaryBody,
  ImpromptuHostAdapter,
  ImpromptuNodeFormatter,
  ImpromptuTagSupport,
  NodesScope,
  RoadmapEntry,
  RoadmapPaneState,
} from './types';
export { ensureImpromptuStyles } from './styles';
export {
  createConversationDecorator,
  createNodeDetailDecorator,
  createNodesDecorator,
  jumpToNodeInWork,
} from './nodes_views';
export { renderHealthPane, renderRoadmapPane } from './catalog_views';

export interface ImpromptuFeatureHandle {
  renderHealth: (body: HTMLElement, pane: TmuxPane) => void;
  renderRoadmap: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
  jumpToNode: (ctx: TmuxWidgetContext, nodeId: string) => Promise<void>;
}

const registeredHosts = new WeakSet<ImpromptuHostAdapter>();

export function registerImpromptuFeature(host: ImpromptuHostAdapter): ImpromptuFeatureHandle {
  ensureImpromptuStyles();
  if (!registeredHosts.has(host)) {
    registeredHosts.add(host);
    host.registerDecorator(createNodesDecorator(host));
    host.registerDecorator(createNodeDetailDecorator(host));
    host.registerDecorator(createConversationDecorator(host));
    host.registerWidget({
      kind: 'health',
      title: 'Code Health',
      splitMenu: true,
      preserveDom: true,
      render: (body, pane) => renderHealthPane(host, body, pane),
    });
    host.registerWidget({
      kind: 'roadmap',
      title: 'Roadmap',
      splitMenu: true,
      preserveDom: true,
      render: (body, pane, ctx) => renderRoadmapPane(host, body, pane, ctx),
    });
  }
  return {
    renderHealth: (body, pane) => renderHealthPane(host, body, pane),
    renderRoadmap: (body, pane, ctx) => renderRoadmapPane(host, body, pane, ctx),
    jumpToNode: (ctx, nodeId) => jumpToNodeInWork(host, ctx, nodeId),
  };
}
