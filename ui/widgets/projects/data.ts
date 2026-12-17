import {
  deriveNodeHeadline as deriveNodeHeadlineCore,
  humanizeNodeStatus as humanizeNodeStatusCore,
  stripInlineMarkdown,
  stripRawNodeId,
} from '@imp/components';
import type {
  ProjectHealthSummary,
  ProjectItem,
  ProjectStats,
  ProjectsHostAdapter,
} from './types';

export function storeBasename(path: string): string {
  const clean = path.replace(/\\/g, '/').replace(/\/+$/, '');
  const file = clean.split('/').pop() || clean;
  return file.replace(/\.(db|sqlite|sqlite3)$/i, '') || 'store';
}

export function formatDisplayPath(raw: string): string {
  const clean = String(raw || '').trim();
  if (!clean) return '';
  return clean
    .replace(/^\/usr\/local\/google\/home\/[^/]+(\/|$)/, '~$1')
    .replace(/^\/home\/[^/]+(\/|$)/, '~$1')
    .replace(/^\/Users\/[^/]+(\/|$)/, '~$1');
}

export function humanizeStatusLabel(host: ProjectsHostAdapter, raw: string): string {
  const fmt = host.nodeFormatter();
  return fmt ? fmt.humanizeNodeStatus(raw) : humanizeNodeStatusCore(raw);
}

function stripUiContextFooter(raw: string): string {
  return raw.replace(/(?:\r?\n)*\s*\[ui_context:[^\]]*\]\s*$/gi, '').trimEnd();
}

export function deriveWorkNodeHeadline(
  host: ProjectsHostAdapter,
  n: StoreNode,
): { headline: string; subtitle: string } {
  const fmt = host.nodeFormatter();
  const rawHeadline = fmt
    ? fmt.deriveNodeHeadline(n, { defaultKind: 'task' })
    : deriveNodeHeadlineCore(n, { defaultKind: 'task' });
  const ntags = Array.isArray(n.tags) ? n.tags : [];
  const headline = stripRawNodeId(stripUiContextFooter(rawHeadline)) || `Untitled ${String(ntags[0] || 'item')}`;
  const subParts: string[] = [];
  if (ntags.some((t) => t.toLowerCase() === 'report')) {
    const b = n.body && typeof n.body === 'object' ? (n.body as Record<string, unknown>) : {};
    const rawSnippet = [b.summary, b.description, b.body, b.message].find(
      (v) => typeof v === 'string' && v.trim(),
    );
    if (typeof rawSnippet === 'string') {
      const line = stripInlineMarkdown(stripUiContextFooter(rawSnippet).trim().split(/\r?\n/)[0].trim());
      if (line && line !== headline) subParts.push(line.length > 96 ? `${line.slice(0, 95)}…` : line);
    }
  }
  if (n.owner && !headline.includes(`@${n.owner}`)) subParts.push(`@${n.owner}`);
  if (n.updated_at) subParts.push(host.relTime(n.updated_at));
  return { headline, subtitle: subParts.join(' · ') };
}

const INTERNAL_NON_WORK_TAGS = new Set([
  'actor',
  'agent',
  'human',
  'model',
  'message',
  'ui_tmux_state',
  'onboarding_state',
  'feedback',
]);

function isCatalogKind(kind: string): boolean {
  return (
    kind === 'window' ||
    kind === 'health' ||
    kind === 'feature' ||
    kind === 'roadmap' ||
    kind === 'project'
  );
}

interface CachedProjectsEntry {
  nodes: StoreState['nodes'];
  nodesLen: number;
  projSig: string;
  storePath: StoreState['store_path'];
  activeStoreId: StoreState['active_store_id'];
  mountedStores: StoreState['mounted_stores'];
  mountedLen: number;
  availableStores: StoreState['available_stores'];
  availableLen: number;
  items: ProjectItem[];
}

let cachedProjects: CachedProjectsEntry | null = null;

export function collectProjects(st: StoreState): ProjectItem[] {
  const nodesLen = Array.isArray(st.nodes) ? st.nodes.length : 0;
  const mountedLen = Array.isArray(st.mounted_stores) ? st.mounted_stores.length : 0;
  const availableLen = Array.isArray(st.available_stores) ? st.available_stores.length : 0;
  const projSig = Array.isArray(st.nodes)
    ? st.nodes
        .filter((n) => !n.deleted && Array.isArray(n.tags) && n.tags.includes('project'))
        .map((n) => `${n.id}:${n.version || 0}:${n.updated_ms || 0}`)
        .join(',')
    : '';
  if (
    cachedProjects &&
    cachedProjects.nodes === st.nodes &&
    cachedProjects.nodesLen === nodesLen &&
    cachedProjects.projSig === projSig &&
    cachedProjects.storePath === st.store_path &&
    cachedProjects.activeStoreId === st.active_store_id &&
    cachedProjects.mountedStores === st.mounted_stores &&
    cachedProjects.mountedLen === mountedLen &&
    cachedProjects.availableStores === st.available_stores &&
    cachedProjects.availableLen === availableLen
  ) {
    return cachedProjects.items;
  }
  const out: ProjectItem[] = [];
  const seenIds = new Set<string>();
  const seenSlugs = new Set<string>();
  const seenPaths = new Set<string>();
  const activeStorePath = String(st.store_path || '');
  const activeStoreId = String(st.active_store_id || '');
  const nodes = (st.nodes || []).filter((n) => !n.deleted);

  for (const n of nodes) {
    if (!Array.isArray(n.tags) || !n.tags.includes('project')) continue;
    const b = n.body && typeof n.body === 'object' ? n.body : {};
    const slug = String(b.slug || b.id || n.id.replace(/^project-/, '') || n.id);
    const sp = typeof b.store_path === 'string' ? b.store_path : '';
    const isActive =
      !n.store_id ||
      n.store_id === activeStoreId ||
      Boolean(sp && activeStorePath && sp === activeStorePath);
    const item: ProjectItem = {
      id: n.id,
      slug,
      title: String(b.title || n.title || slug),
      summary: String(b.summary || b.description || ''),
      status: String(b.status || n.status || 'active'),
      workspace: typeof b.workspace === 'string' ? b.workspace : '',
      store_path: sp || (isActive ? activeStorePath : ''),
      store_id: String(n.store_id || b.store_id || (isActive ? activeStoreId : '')),
      health_node_id: typeof b.health_node_id === 'string' ? b.health_node_id : '',
      roadmap_node_id: typeof b.roadmap_node_id === 'string' ? b.roadmap_node_id : '',
      windows: Array.isArray(b.windows)
        ? b.windows.map((w) => String(w))
        : ['Impromptu', 'Project Work', 'Projects', 'Agents'],
      source: 'store',
      is_active_store: isActive,
      node: n,
    };
    seenIds.add(item.id);
    seenSlugs.add(item.slug.toLowerCase());
    if (item.store_path) seenPaths.add(item.store_path);
    out.push(item);
  }

  if (!seenIds.has('project-impromptu') && !seenSlugs.has('impromptu') && !seenSlugs.has('default')) {
    const hasHealth = nodes.some(
      (n) => n.id === 'impromptu-health' || (Array.isArray(n.tags) && n.tags.includes('health')),
    );
    const hasRoadmap = nodes.some(
      (n) => n.id === 'impromptu-roadmap' || (Array.isArray(n.tags) && n.tags.includes('roadmap')),
    );
    out.unshift({
      id: 'project-impromptu',
      slug: 'impromptu',
      title: 'Impromptu',
      summary: 'Modular Rust + TypeScript agent swarm, Store ORM, and tmux web workspace.',
      status: 'active',
      workspace: '',
      store_path: activeStorePath,
      store_id: activeStoreId || 'default',
      health_node_id: hasHealth ? 'impromptu-health' : '',
      roadmap_node_id: hasRoadmap ? 'impromptu-roadmap' : '',
      windows: ['Impromptu', 'Projects', 'Agents'],
      source: 'workspace',
      is_active_store: true,
    });
    seenSlugs.add('impromptu');
    if (activeStorePath) seenPaths.add(activeStorePath);
  }

  for (const m of st.mounted_stores || []) {
    if (m.active || m.primary || !m.path || seenPaths.has(m.path)) continue;
    const stem = m.store_id || storeBasename(m.path);
    if (seenSlugs.has(stem.toLowerCase())) continue;
    seenPaths.add(m.path);
    seenSlugs.add(stem.toLowerCase());
    out.push({
      id: `store:${stem}`,
      slug: stem,
      title: stem,
      summary: 'Mounted workspace',
      status: 'active',
      workspace: '',
      store_path: m.path,
      store_id: m.store_id,
      health_node_id: '',
      roadmap_node_id: '',
      windows: ['Work', 'Agents'],
      source: 'mounted',
      is_active_store: false,
    });
  }

  for (const sp of st.available_stores || []) {
    if (!sp || sp === activeStorePath || seenPaths.has(sp)) continue;
    const stem = storeBasename(sp);
    if (stem === 'traces' || seenSlugs.has(stem.toLowerCase())) continue;
    seenPaths.add(sp);
    seenSlugs.add(stem.toLowerCase());
    out.push({
      id: `store:${stem}`,
      slug: stem,
      title: stem,
      summary: 'Local workspace on disk',
      status: 'available',
      workspace: '',
      store_path: sp,
      store_id: stem,
      health_node_id: '',
      roadmap_node_id: '',
      windows: ['Work', 'Agents'],
      source: 'discovered',
      is_active_store: false,
    });
  }

  cachedProjects = {
    nodes: st.nodes,
    nodesLen,
    projSig,
    storePath: st.store_path,
    activeStoreId: st.active_store_id,
    mountedStores: st.mounted_stores,
    mountedLen,
    availableStores: st.available_stores,
    availableLen,
    items: out,
  };
  return out;
}

export function pickSelectedProject(pane: TmuxPane, projects: ProjectItem[]): ProjectItem | null {
  const want = pane.spec && typeof pane.spec.project_id === 'string' ? pane.spec.project_id : '';
  return (
    (want ? projects.find((p) => p.id === want || p.slug === want) : undefined) ||
    projects.find((p) => p.id === 'project-impromptu' || p.slug === 'impromptu') ||
    projects[0] ||
    null
  );
}

export function summarizeProjectStats(
  host: ProjectsHostAdapter,
  p: ProjectItem,
  st: StoreState,
): ProjectStats {
  const nodes = (st.nodes || []).filter((n) => !n.deleted);
  const workNodes = p.is_active_store
    ? nodes.filter((n) => {
        const ts = Array.isArray(n.tags) ? n.tags : [];
        return (
          !ts.some((t) => INTERNAL_NON_WORK_TAGS.has(t)) &&
          !ts.some((t) => isCatalogKind(t))
        );
      })
    : [];
  let openWork = 0;
  let activeWork = 0;
  let doneWork = 0;
  for (const n of workNodes) {
    const b = n.body && typeof n.body === 'object' ? n.body : {};
    const s = String(b.status || n.status || 'open').toLowerCase();
    if (s === 'resolved' || s === 'done' || s === 'closed') doneWork += 1;
    else if (s === 'in_progress' || s === 'active' || s === 'working') activeWork += 1;
    else openWork += 1;
  }

  const agents = p.is_active_store && Array.isArray(st.agents) ? st.agents : [];
  const liveAgents = agents.filter((a) => !a.offline && !a.stale).length;

  const healthNode = p.is_active_store
    ? nodes.find(
        (n) =>
          n.id === (p.health_node_id || 'impromptu-health') ||
          (Array.isArray(n.tags) && n.tags.includes('health')),
      )
    : undefined;
  const health =
    healthNode?.body && typeof healthNode.body === 'object'
      ? (healthNode.body as ProjectHealthSummary)
      : undefined;

  const roadmapNode = p.is_active_store
    ? nodes.find(
        (n) =>
          n.id === (p.roadmap_node_id || 'impromptu-roadmap') ||
          (Array.isArray(n.tags) && n.tags.includes('roadmap')),
      )
    : undefined;
  const rb = roadmapNode?.body && typeof roadmapNode.body === 'object' ? roadmapNode.body : {};
  const shippedCount =
    (Array.isArray(rb.features) ? rb.features.length : 0) +
    nodes.filter((n) => Array.isArray(n.tags) && n.tags.includes('feature')).length;
  const plannedCount =
    (Array.isArray(rb.items) ? rb.items.length : 0) +
    nodes.filter((n) => Array.isArray(n.tags) && n.tags.includes('roadmap')).length;

  const latestTs = workNodes.reduce((mx, n) => Math.max(mx, n.updated_at || 0), p.node?.updated_at || 0);
  let subtitle = p.summary || formatDisplayPath(p.store_path) || p.id;
  if (p.is_active_store) {
    const totalItems = workNodes.length;
    const parts = [
      `${host.fmtNumber(totalItems)} ${totalItems === 1 ? 'item' : 'items'}`,
      `${host.fmtNumber(openWork + activeWork)} open`,
      `${host.fmtNumber(doneWork)} done`,
    ];
    if (latestTs) parts.push(`Updated ${host.relTime(latestTs)}`);
    if (health?.crate_count) parts.push(`${host.fmtNumber(health.crate_count)} crates`);
    if (agents.length) parts.push(`${host.fmtNumber(liveAgents)}/${host.fmtNumber(agents.length)} agents`);
    subtitle = parts.join(' · ');
  } else if (p.store_path) {
    subtitle = formatDisplayPath(p.store_path);
  }

  return {
    openWork,
    activeWork,
    doneWork,
    workNodes,
    liveAgents,
    totalAgents: agents.length,
    health,
    shippedCount,
    plannedCount,
    latestTs,
    subtitle,
  };
}
