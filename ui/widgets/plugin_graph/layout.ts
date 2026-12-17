import type { PositionedNode } from './types';

const SVG_NS = 'http://www.w3.org/2000/svg';

export function svgEl<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs: Record<string, string | number>,
  text?: string,
): SVGElementTagNameMap[K] {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [k, v] of Object.entries(attrs)) {
    node.setAttribute(k, String(v));
  }
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Maps a graph node to its horizontal swimlane index in 3-lane or 4-lane layout mode. */
export function laneForNode(node: PluginGraphNode, threeLaneScope: boolean): number {
  const kind = node.kind;
  const scope = typeof node.meta?.scope === 'string' ? node.meta.scope : '';
  if (threeLaneScope) {
    if (kind === 'event' || kind === 'state_key' || kind === 'core' || kind === 'source') return 1;
    if (kind === 'table' || scope === 'store') return 2;
    return 0;
  }
  if (kind === 'core' || kind === 'source' || kind === 'event' || kind === 'state_key') return 0;
  if (kind === 'plugin' || kind === 'group') return 1;
  if (kind === 'table') return 3;
  return 2;
}

/** Returns whether a live event topic matches a plugin callback or subscription glob pattern. */
export function eventTopicMatchesPattern(pattern: string, topic: string): boolean {
  const p = pattern.trim();
  const t = topic.trim();
  if (!p || !t) return false;
  if (p === '*') return !t.startsWith('trace.');
  if (p === t) return true;
  if (p.endsWith('.*')) {
    const prefix = p.slice(0, -2);
    return t.startsWith(`${prefix}.`);
  }
  if (p.startsWith('*.')) {
    const suffix = p.slice(2);
    return t.endsWith(`.${suffix}`);
  }
  return false;
}

export function shortKindBadge(kind: string): string {
  switch (kind) {
    case 'plugin':
      return 'PLUGIN';
    case 'group':
      return 'GROUP';
    case 'event':
      return 'EVENT';
    case 'state_key':
      return 'STATE';
    case 'tool':
      return 'TOOL';
    case 'table':
      return 'TABLE';
    case 'widget':
      return 'WIDGET';
    case 'layout':
      return 'LAYOUT';
    case 'skill':
      return 'SKILL';
    case 'model':
      return 'MODEL';
    case 'source':
      return 'SOURCE';
    default:
      return 'CORE';
  }
}

export function truncateLabel(s: string, maxLen: number): string {
  return s.length > maxLen ? `${s.slice(0, maxLen - 1)}…` : s;
}

export function buildGraphLayout(
  nodes: PluginGraphNode[],
): {
  positioned: Map<string, PositionedNode>;
  width: number;
  height: number;
  laneXs: number[];
  laneTitles: string[];
} {
  const hasAgentScope = nodes.some(
    (n) => (n.kind === 'plugin' || n.kind === 'group') && n.meta?.scope === 'agent',
  );
  const hasStoreScope = nodes.some(
    (n) => (n.kind === 'plugin' || n.kind === 'group') && n.meta?.scope === 'store',
  );
  const threeLaneScope = hasAgentScope && hasStoreScope;
  const laneXs = threeLaneScope ? [16, 368, 720] : [16, 276, 548, 816];
  const laneTitles = threeLaneScope
    ? ['Agent Context', 'Event, State & Relay Bus', 'Store Context & Tables']
    : ['Bus, State & Sources', 'Plugins & Groups', 'Tools, Widgets & Skills', 'Store Tables'];
  const nodeW = threeLaneScope ? 280 : 220;
  const nodeH = 48;
  const gapY = 12;
  const topY = 34;

  const lanes: PluginGraphNode[][] = laneXs.map(() => []);
  for (const n of nodes) {
    lanes[laneForNode(n, threeLaneScope)].push(n);
  }
  const kindOrder: Record<string, number> = {
    core: 0,
    source: 1,
    plugin: 2,
    group: 3,
    event: 4,
    state_key: 5,
    tool: 6,
    widget: 7,
    layout: 8,
    skill: 9,
    model: 10,
    table: 11,
  };
  for (const lane of lanes) {
    lane.sort((a, b) => {
      const ia = a.meta?.is_issue === true ? 0 : 1;
      const ib = b.meta?.is_issue === true ? 0 : 1;
      if (ia !== ib) return ia - ib;
      const ka = kindOrder[a.kind] ?? 99;
      const kb = kindOrder[b.kind] ?? 99;
      return ka !== kb ? ka - kb : a.label.localeCompare(b.label);
    });
  }

  const positioned = new Map<string, PositionedNode>();
  let maxRows = 1;
  lanes.forEach((lane, laneIdx) => {
    maxRows = Math.max(maxRows, lane.length);
    lane.forEach((node, idx) => {
      positioned.set(node.id, {
        node,
        x: laneXs[laneIdx],
        y: topY + idx * (nodeH + gapY),
        w: nodeW,
        h: nodeH,
        lane: laneIdx,
      });
    });
  });

  const width = threeLaneScope ? 1024 : 1052;
  const height = Math.max(356, topY + maxRows * (nodeH + gapY) + 24);
  return { positioned, width, height, laneXs, laneTitles };
}

export function computeEdgePath(src: PositionedNode, dst: PositionedNode): string {
  if (src.lane === dst.lane) {
    const x = src.x + src.w;
    const y1 = src.y + src.h / 2;
    const y2 = dst.y + dst.h / 2;
    const arc = Math.min(96, 36 + Math.abs(y2 - y1) * 0.25);
    return `M ${x} ${y1} C ${x + arc} ${y1}, ${x + arc} ${y2}, ${x} ${y2}`;
  }
  const forward = src.lane < dst.lane;
  const x1 = forward ? src.x + src.w : src.x;
  const x2 = forward ? dst.x : dst.x + dst.w;
  const y1 = src.y + src.h / 2;
  const y2 = dst.y + dst.h / 2;
  const dx = Math.max(32, Math.abs(x2 - x1) * 0.45);
  const c1x = forward ? x1 + dx : x1 - dx;
  const c2x = forward ? x2 - dx : x2 + dx;
  return `M ${x1} ${y1} C ${c1x} ${y1}, ${c2x} ${y2}, ${x2} ${y2}`;
}

export function buildNeighborIndex(
  edges: PluginGraphEdge[],
): Map<string, { neighbors: Set<string>; edgeIds: Set<string> }> {
  const idx = new Map<string, { neighbors: Set<string>; edgeIds: Set<string> }>();
  const ensure = (id: string) => {
    let entry = idx.get(id);
    if (!entry) {
      entry = { neighbors: new Set<string>(), edgeIds: new Set<string>() };
      idx.set(id, entry);
    }
    return entry;
  };
  for (const e of edges) {
    const a = ensure(e.src);
    const b = ensure(e.dst);
    a.neighbors.add(e.dst);
    a.edgeIds.add(e.id);
    b.neighbors.add(e.src);
    b.edgeIds.add(e.id);
  }
  return idx;
}
