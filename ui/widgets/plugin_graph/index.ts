import {
  createButton,
  createKpiStrip,
  createStateCard,
  createTabs,
} from '@imp/components';
import {renderInspector} from './inspector';
import {
  buildGraphLayout,
  buildNeighborIndex,
  computeEdgePath,
  eventTopicMatchesPattern,
  shortKindBadge,
  svgEl,
  truncateLabel,
} from './layout';
import {ensurePluginGraphStyles} from './styles';
import type {
  PluginGraphHostAdapter,
  PluginGraphRenderOptions,
} from './types';

export {ensurePluginGraphStyles} from './styles';
export type {
  GroupToggleOptions,
  PluginGraphHostAdapter,
  PluginGraphRenderOptions,
  PositionedNode,
} from './types';

export interface PluginGraphFeatureHandle {
  render: (mount: HTMLElement, opts: PluginGraphRenderOptions) => void;
}

interface MountLiveState {
  scopeFilter: string;
  groupKindFilter: string;
  onlyIssues: boolean;
  wirePaused: boolean;
  events: PluginLiveWireEvent[];
  seenKeys: Set<string>;
  cleanup?: () => void;
}

const MAX_LIVE_WIRE_EVENTS = 80;
const graphZoomByMount = new WeakMap<HTMLElement, number>();
const liveStateByMount = new WeakMap<HTMLElement, MountLiveState>();

function getMountState(mount: HTMLElement): MountLiveState {
  let st = liveStateByMount.get(mount);
  if (!st) {
    st = {
      scopeFilter: 'all',
      groupKindFilter: 'all',
      onlyIssues: false,
      wirePaused: false,
      events: [],
      seenKeys: new Set<string>(),
    };
    liveStateByMount.set(mount, st);
  }
  return st;
}

function wireEventKey(ev: PluginLiveWireEvent): string {
  return ev.seq != null
    ? `s:${ev.seq}:${ev.kind}`
    : `t:${ev.kind}:${String(ev.created_at ?? '')}:${String(ev.actor ?? '')}`;
}

function recordWireEvent(st: MountLiveState, ev: PluginLiveWireEvent): boolean {
  if (!ev || typeof ev.kind !== 'string' || !ev.kind.trim()) return false;
  const key = wireEventKey(ev);
  if (st.seenKeys.has(key)) return false;
  st.seenKeys.add(key);
  st.events.push(ev);
  if (st.events.length > MAX_LIVE_WIRE_EVENTS) {
    const evicted = st.events.splice(0, st.events.length - MAX_LIVE_WIRE_EVENTS);
    for (const old of evicted) {
      st.seenKeys.delete(wireEventKey(old));
    }
  }
  return true;
}

export function renderPluginGraph(
  host: PluginGraphHostAdapter,
  mount: HTMLElement,
  opts: PluginGraphRenderOptions,
): void {
  ensurePluginGraphStyles();
  const liveState = getMountState(mount);
  liveState.cleanup?.();
  liveState.cleanup = undefined;
  if (opts.scopeFilter !== undefined) liveState.scopeFilter = opts.scopeFilter;
  if (opts.groupKindFilter !== undefined) liveState.groupKindFilter = opts.groupKindFilter;
  if (opts.onlyIssues !== undefined) liveState.onlyIssues = opts.onlyIssues;
  for (const ev of opts.recentEvents || []) recordWireEvent(liveState, ev);
  mount.innerHTML = '';

  const pluginMap = new Map<string, PluginRecordRow>(opts.plugins.map((p) => [p.name, p]));
  const rawGraph: PluginGraphPayload = opts.graph || {
    nodes: [],
    edges: [],
    stats: {
      plugins: opts.plugins.length,
      running_plugins: 0,
      events: 0,
      tools: 0,
      tables: 0,
      widgets: 0,
      layouts: 0,
      skills: 0,
      models: 0,
      edges: 0,
      warnings: 0,
    },
  };
  const syncedNodes: PluginGraphNode[] = rawGraph.nodes.map((n) => {
    if (n.kind !== 'plugin') return n;
    const p = pluginMap.get(n.label);
    if (!p) return n;
    const nextStatus = p.config_disabled
      ? 'disabled'
      : !p.enabled
        ? 'disabled'
        : p.runtime?.state || n.status || 'stopped';
    return {
      ...n,
      status: nextStatus,
      meta: {
        ...(n.meta || {}),
        enabled: p.enabled,
        config_disabled: Boolean(p.config_disabled),
      },
    };
  });
  const liveRunningPlugins = opts.plugins.filter((p) => {
    const st = p.config_disabled ? 'disabled' : !p.enabled ? 'disabled' : p.runtime?.state || (p.source === 'builtin' ? 'running' : 'stopped');
    return st === 'running';
  }).length;
  const graph: PluginGraphPayload = {
    ...rawGraph,
    nodes: syncedNodes,
    edges: rawGraph.edges,
    stats: {
      ...rawGraph.stats,
      plugins: opts.plugins.length || rawGraph.stats.plugins,
      running_plugins: opts.plugins.length ? liveRunningPlugins : rawGraph.stats.running_plugins,
    },
  };

  const shell = host.el('div', { class: 'pg-shell', 'data-plugin-graph-panel': '1' });

  if (opts.plugins.length === 0 && graph.nodes.length === 0) {
    const emptyCard = createStateCard({
      state: 'empty',
      title: 'No plugins registered yet',
      message:
        'Add a plugin directory or plugin.toml in Plugins & Skills to visualize bus events, tools, Store tables, widgets, and skills.',
      actionLabel: 'Add plugin',
      onAction: () => {
        if (typeof opts.onOpenPlugins === 'function') {
          opts.onOpenPlugins();
          return;
        }
        const pane = mount.closest('.w-settings-pane');
        pane?.querySelector<HTMLElement>('[data-settings-mode="plugins"]')?.click();
        requestAnimationFrame(() => {
          pane?.querySelector<HTMLInputElement>('[data-plugin-path-input="1"]')?.focus();
        });
      },
    });
    emptyCard.setAttribute('data-plugin-graph-empty', '1');
    emptyCard.querySelector('button')?.setAttribute('data-action', 'graph-add-plugin');
    shell.appendChild(emptyCard);
    mount.appendChild(shell);
    return;
  }

  const kpiItems: Array<{ label: string; value: number; tone?: 'warn' }> = [
    { label: 'plugins', value: graph.stats.plugins },
    { label: 'running', value: graph.stats.running_plugins },
  ];
  if ((graph.stats.groups || 0) > graph.stats.plugins) {
    kpiItems.push({ label: 'groups', value: graph.stats.groups || 0 });
  }
  kpiItems.push(
    { label: 'events', value: graph.stats.events },
    { label: 'tools', value: graph.stats.tools },
    { label: 'tables', value: graph.stats.tables },
    { label: 'widgets', value: graph.stats.widgets },
    { label: 'skills', value: graph.stats.skills },
    { label: 'edges', value: graph.stats.edges },
  );
  if ((graph.stats.state_keys || 0) > 0) {
    kpiItems.push({ label: 'state keys', value: graph.stats.state_keys || 0 });
  }
  const issueCount = (graph.stats.errors || 0) + graph.stats.warnings;
  if (issueCount > 0) kpiItems.push({ label: 'warnings', value: issueCount, tone: 'warn' });
  const kpis = createKpiStrip({ items: kpiItems });
  kpis.setAttribute('data-plugin-graph-kpis', '1');
  shell.appendChild(kpis);

  const rerenderSelf = (patch: Partial<PluginGraphRenderOptions> = {}): void => {
    renderPluginGraph(host, mount, {
      ...opts,
      scopeFilter: liveState.scopeFilter,
      groupKindFilter: liveState.groupKindFilter,
      onlyIssues: liveState.onlyIssues,
      ...patch,
    });
  };

  // Top-of-view 6-check Contract Health Strip.
  const checks = rawGraph.checks || [];
  if (checks.length) {
    const strip = host.el('div', {
      class: 'pg-health-strip',
      'data-plugin-graph-health': '1',
      role: 'region',
      'aria-label': 'Contract health checks',
    });
    for (const chk of checks) {
      const count = (chk.errors || 0) + (chk.warnings || 0);
      const pill = host.el(
        'button',
        {
          type: 'button',
          class: 'pg-health-pill',
          'data-contract-check': chk.id,
          'data-passed': chk.passed ? '1' : '0',
          title: chk.passed
            ? `${chk.label}: clean (0 issues)`
            : `${chk.label}: ${count} issue(s) — click to isolate issues`,
        },
        host.el('span', { class: 'pg-health-dot' }),
        `${chk.label}${count > 0 ? ` (${count})` : ''}`,
      );
      pill.onclick = () => {
        if (!chk.passed) {
          liveState.onlyIssues = true;
          if (opts.onOnlyIssues) opts.onOnlyIssues(true);
          else rerenderSelf();
        } else if (liveState.onlyIssues) {
          liveState.onlyIssues = false;
          if (opts.onOnlyIssues) opts.onOnlyIssues(false);
          else rerenderSelf();
        }
      };
      strip.appendChild(pill);
    }
    if (opts.onRunCheck) {
      const actions = host.el('div', { class: 'pg-health-actions' });
      const checkBtn = createButton({
        label: 'Check Contracts',
        variant: 'outlined',
        size: 'sm',
        title: 'Run strict 6-check contract audit (/api/plugin_graph/check)',
        onClick: () => opts.onRunCheck?.(),
      });
      checkBtn.querySelector('button')?.setAttribute('data-action', 'graph-run-check');
      actions.appendChild(checkBtn);
      strip.appendChild(actions);
    }
    shell.appendChild(strip);
  }

  // Orthogonal Scope / Group-kind / Only-issues filter bar.
  const scopeFilter = liveState.scopeFilter || 'all';
  const groupKindFilter = liveState.groupKindFilter || 'all';
  const onlyIssues = Boolean(liveState.onlyIssues);
  const filterBar = host.el('div', { class: 'pg-filter-bar', 'data-plugin-graph-filters': '1' });
  const scopeTabs = createTabs({
    variant: 'pills',
    items: [
      { id: 'all', label: 'All Scopes' },
      { id: 'agent', label: 'Agent' },
      { id: 'store', label: 'Store' },
    ],
    activeId: scopeFilter,
    ariaLabel: 'Filter graph scope',
    onSelect: (id: string) => {
      liveState.scopeFilter = id;
      if (opts.onScopeFilter) opts.onScopeFilter(id);
      else rerenderSelf();
    },
  });
  for (const tab of Array.from(scopeTabs.querySelectorAll<HTMLButtonElement>('[role="tab"]'))) {
    if (tab.dataset.tabId) tab.setAttribute('data-graph-scope', tab.dataset.tabId);
  }
  const groupKindSelect = host.el('select', {
    class: 'pg-kind-select',
    'aria-label': 'Filter plugin group kind',
    'data-graph-group-kind': '1',
  }) as HTMLSelectElement;
  for (const [val, label] of [
    ['all', 'All group kinds'],
    ['capability', 'Capability'],
    ['policy', 'Policy'],
    ['rule', 'Rule'],
    ['service', 'Service'],
    ['adapter', 'Adapter'],
    ['provider', 'Provider'],
  ] as const) {
    const opt = host.el('option', { value: val }, label) as HTMLOptionElement;
    if (val === groupKindFilter) opt.selected = true;
    groupKindSelect.appendChild(opt);
  }
  groupKindSelect.onchange = () => {
    liveState.groupKindFilter = groupKindSelect.value;
    if (opts.onGroupKindFilter) opts.onGroupKindFilter(groupKindSelect.value);
    else rerenderSelf();
  };
  const issuesBtn = createButton({
    label: issueCount > 0 ? `Only issues (${issueCount})` : 'Only issues',
    variant: onlyIssues ? 'filled' : 'outlined',
    size: 'sm',
    title: 'Show only dangling listeners, orphan writers, schema mismatches, and broken requires',
    onClick: () => {
      const next = !liveState.onlyIssues;
      liveState.onlyIssues = next;
      if (opts.onOnlyIssues) opts.onOnlyIssues(next);
      else rerenderSelf();
    },
  });
  const issuesInner = issuesBtn.querySelector('button');
  issuesInner?.setAttribute('data-graph-only-issues', '1');
  issuesInner?.setAttribute('aria-pressed', onlyIssues ? 'true' : 'false');
  filterBar.append(scopeTabs, groupKindSelect, issuesBtn);

  const toolbar = host.el('div', { class: 'pg-toolbar' });
  const filterKinds: Array<[string, string]> = [
    ['all', 'All'],
    ['plugin', 'Plugins'],
    ['group', 'Groups'],
    ['event', 'Events'],
    ['state_key', 'State'],
    ['tool', 'Tools'],
    ['table', 'Tables'],
    ['widget', 'Widgets'],
    ['skill', 'Skills'],
    ['model', 'Models'],
  ];
  const filters = createTabs({
    variant: 'pills',
    items: filterKinds.map(([id, label]) => ({ id, label })),
    activeId: opts.filterKind,
    ariaLabel: 'Filter graph node types',
    onSelect: (id: string) => opts.onFilterKind(id),
  });
  for (const tab of Array.from(filters.querySelectorAll<HTMLButtonElement>('[role="tab"]'))) {
    if (tab.dataset.tabId) tab.setAttribute('data-graph-filter-kind', tab.dataset.tabId);
  }
  const searchInput = host.el('input', {
    type: 'search',
    class: 'pg-search',
    value: opts.searchQuery,
    placeholder: 'Filter graph (plugin, event, tool, table)…',
    'aria-label': 'Filter plugin dependency graph',
    'data-plugin-graph-filter': '1',
  }) as HTMLInputElement;
  searchInput.value = opts.searchQuery;
  searchInput.oninput = () => opts.onSearchQuery(searchInput.value);

  let zoomLevel = graphZoomByMount.get(mount) ?? 1;
  let currentSvg: SVGSVGElement | null = null;
  let zoomFitLabelEl: HTMLElement | null = null;
  const applyZoom = (next: number): void => {
    zoomLevel = Math.max(0.6, Math.min(2, Number(next.toFixed(2))));
    graphZoomByMount.set(mount, zoomLevel);
    if (zoomFitLabelEl) zoomFitLabelEl.textContent = zoomLevel === 1 ? 'Fit' : `${Math.round(zoomLevel * 100)}%`;
    if (currentSvg) currentSvg.style.width = `${Math.round(zoomLevel * 100)}%`;
  };
  const zoomOutBtn = createButton({ label: '−', variant: 'outlined', size: 'sm', title: 'Zoom out', onClick: () => applyZoom(zoomLevel - 0.2) });
  zoomOutBtn.querySelector('button')?.setAttribute('data-graph-zoom-out', '1');
  const zoomFitBtn = createButton({ label: 'Fit', variant: 'outlined', size: 'sm', title: 'Fit graph to pane', onClick: () => applyZoom(1) });
  zoomFitBtn.querySelector('button')?.setAttribute('data-graph-zoom-fit', '1');
  zoomFitLabelEl = zoomFitBtn.querySelector('.imp-btn-label') || zoomFitBtn.querySelector('button');
  const zoomInBtn = createButton({ label: '+', variant: 'outlined', size: 'sm', title: 'Zoom in', onClick: () => applyZoom(zoomLevel + 0.2) });
  zoomInBtn.querySelector('button')?.setAttribute('data-graph-zoom-in', '1');
  const zoomGroup = host.el('div', { class: 'pg-zoom-group' }, zoomOutBtn, zoomFitBtn, zoomInBtn);

  toolbar.append(filters, searchInput, zoomGroup);
  const legend = host.el(
    'div',
    { class: 'pg-legend', 'data-plugin-graph-legend': '1' },
    host.el('span', { class: 'pg-legend-item' }, host.el('span', { class: 'pg-legend-swatch is-bus' }), 'Events / Bus'),
    host.el('span', { class: 'pg-legend-item' }, host.el('span', { class: 'pg-legend-swatch is-state' }), 'State Keys'),
    host.el('span', { class: 'pg-legend-item' }, host.el('span', { class: 'pg-legend-swatch is-tbl' }), 'Store Tables'),
    host.el('span', { class: 'pg-legend-item' }, host.el('span', { class: 'pg-legend-swatch is-cap' }), 'Tools / Widgets / Skills'),
    host.el('span', { class: 'pg-legend-item' }, host.el('span', { class: 'pg-legend-swatch is-bad' }), 'Requires / Issues'),
  );
  shell.append(filterBar, toolbar, legend);

  const nodeMap = new Map<string, PluginGraphNode>(graph.nodes.map((n) => [n.id, n]));
  const q = opts.searchQuery.trim().toLowerCase();

  // Compute issue-bearing nodes for the "Only issues" filter and visual badges.
  const issueNodeIds = new Set<string>();
  const groupToPlugin = new Map<string, string>();
  const markGroupIssue = (scope: string, grp: string): void => {
    const gid = `group:${scope}:${grp}`;
    if (nodeMap.has(gid)) issueNodeIds.add(gid);
    const parent = groupToPlugin.get(`${scope}:${grp}`);
    if (parent && nodeMap.has(`plugin:${parent}`)) issueNodeIds.add(`plugin:${parent}`);
    if (nodeMap.has(`plugin:${grp}`)) issueNodeIds.add(`plugin:${grp}`);
  };
  for (const gd of rawGraph.groups || []) {
    if (gd.parent_plugin) groupToPlugin.set(`${gd.scope}:${gd.name}`, gd.parent_plugin);
    if ((gd.findings?.length || 0) > 0) markGroupIssue(gd.scope, gd.name);
  }
  for (const f of rawGraph.report?.findings || []) {
    if (f.plugin) markGroupIssue(f.scope, f.plugin);
    for (const rel of f.related_plugins || []) markGroupIssue(f.scope, rel);
    if (f.subject) {
      const addSubject = (s: string): void => {
        if (nodeMap.has(`event:${s}`)) issueNodeIds.add(`event:${s}`);
        if (nodeMap.has(`state:${f.scope}:${s}`)) issueNodeIds.add(`state:${f.scope}:${s}`);
        if (nodeMap.has(`state_key:${s}`)) issueNodeIds.add(`state_key:${s}`);
        markGroupIssue(f.scope, s);
      };
      addSubject(f.subject);
      const colon = f.subject.indexOf(':');
      if (colon > 0) addSubject(f.subject.slice(colon + 1));
    }
  }
  for (const n of graph.nodes) {
    if (n.status === 'orphan' || n.status === 'warning' || n.status === 'error' || n.status === 'failed') {
      issueNodeIds.add(n.id);
    }
  }
  for (const e of graph.edges) {
    if (e.meta?.permitted === false) {
      issueNodeIds.add(e.src);
      issueNodeIds.add(e.dst);
    }
  }
  for (const [pname, prow] of pluginMap) {
    if ((prow.details?.contract_warnings?.length || 0) > 0) issueNodeIds.add(`plugin:${pname}`);
  }

  const nodeMatchesScope = (n: PluginGraphNode): boolean => {
    if (scopeFilter === 'all') return true;
    const rawScope =
      (typeof n.meta?.scope === 'string' ? n.meta.scope : '') ||
      (n.plugin ? pluginMap.get(n.plugin)?.details?.scope || '' : '');
    if (!rawScope) return false;
    return rawScope === scopeFilter || rawScope === 'both';
  };

  const nodeMatchesGroupKind = (n: PluginGraphNode): boolean => {
    if (groupKindFilter === 'all') return true;
    if (n.kind === 'group') return n.meta?.group_kind === groupKindFilter;
    if (n.kind === 'plugin') {
      const gs = pluginMap.get(n.label)?.details?.groups || [];
      return gs.some((g) => g.kind === groupKindFilter);
    }
    return false;
  };

  const matchesFilter = (n: PluginGraphNode): boolean => {
    const kindOk = opts.filterKind === 'all' || n.kind === opts.filterKind;
    const scopeOk = nodeMatchesScope(n);
    const gkOk = nodeMatchesGroupKind(n);
    const issueOk = !onlyIssues || issueNodeIds.has(n.id);
    const qOk =
      !q ||
      n.label.toLowerCase().includes(q) ||
      n.sublabel.toLowerCase().includes(q) ||
      n.id.toLowerCase().includes(q) ||
      (n.plugin || '').toLowerCase().includes(q);
    return kindOk && scopeOk && gkOk && issueOk && qOk;
  };

  const hasActiveFilter =
    opts.filterKind !== 'all' ||
    Boolean(q) ||
    scopeFilter !== 'all' ||
    groupKindFilter !== 'all' ||
    onlyIssues;

  const directIds = new Set<string>(graph.nodes.filter(matchesFilter).map((n) => n.id));
  const isOppositeScopeGroup = (id: string): boolean => {
    if (scopeFilter === 'all') return false;
    const n = nodeMap.get(id);
    if (!n || (n.kind !== 'plugin' && n.kind !== 'group')) return false;
    return !nodeMatchesScope(n);
  };
  const visibleEdges = graph.edges.filter((e) => {
    if (!hasActiveFilter) return true;
    if (
      e.kind !== 'cross_scope_relay' &&
      (isOppositeScopeGroup(e.src) || isOppositeScopeGroup(e.dst))
    ) {
      return false;
    }
    if (onlyIssues && !directIds.has(e.src) && !directIds.has(e.dst)) return false;
    return directIds.has(e.src) || directIds.has(e.dst);
  });
  const visibleIds = new Set<string>(directIds);
  for (const e of visibleEdges) {
    visibleIds.add(e.src);
    visibleIds.add(e.dst);
  }
  const visibleNodes = graph.nodes.filter((n) => visibleIds.has(n.id));
  const neighborIndex = buildNeighborIndex(visibleEdges);

  const split = host.el('div', { class: 'pg-split' });
  const canvasCard = host.el('div', { class: 'pg-canvas-card', 'data-plugin-graph': '1' });
  const tooltip = host.el('div', {
    class: 'pg-tooltip',
    'data-plugin-graph-tooltip': '1',
    hidden: 'hidden',
  });

  const nodeEls = new Map<string, SVGGElement>();
  const edgeEls = new Map<string, SVGPathElement>();
  const pulseTimers = new WeakMap<Element, number>();

  const triggerPulse = (el: Element): void => {
    const prev = pulseTimers.get(el);
    if (prev !== undefined) window.clearTimeout(prev);
    el.classList.add('is-pulsing');
    const tid = window.setTimeout(() => {
      el.classList.remove('is-pulsing');
      pulseTimers.delete(el);
    }, 1800);
    pulseTimers.set(el, tid);
  };

  const pulseTopicOnGraph = (topic: string): string | null => {
    if (!topic) return null;
    const matchedEvents: string[] = [];
    for (const n of visibleNodes) {
      if (n.kind === 'event' && eventTopicMatchesPattern(n.label, topic)) {
        matchedEvents.push(n.id);
        const g = nodeEls.get(n.id);
        if (g) triggerPulse(g);
      }
    }
    if (!matchedEvents.length) return null;
    const evSet = new Set<string>(matchedEvents);
    for (const e of visibleEdges) {
      if ((e.kind === 'emits' || e.kind === 'listens') && (evSet.has(e.src) || evSet.has(e.dst))) {
        const path = edgeEls.get(e.id);
        if (path) triggerPulse(path);
      }
    }
    const exact = matchedEvents.find((id) => id === `event:${topic}`);
    return exact || matchedEvents[0];
  };

  const applyHighlight = (focusId: string | null, hoverEdge?: PluginGraphEdge | null): void => {
    const effectiveId = focusId || opts.selectedNodeId;
    if (hoverEdge) {
      for (const [id, el] of edgeEls) {
        el.classList.toggle('is-highlighted', id === hoverEdge.id);
        el.classList.toggle('is-dimmed', id !== hoverEdge.id);
      }
      for (const [id, el] of nodeEls) {
        const keep = id === hoverEdge.src || id === hoverEdge.dst;
        el.classList.toggle('is-highlighted', keep);
        el.classList.toggle('is-dimmed', !keep);
      }
      return;
    }
    if (!effectiveId) {
      for (const el of edgeEls.values()) el.classList.remove('is-highlighted', 'is-dimmed');
      for (const el of nodeEls.values()) el.classList.remove('is-highlighted', 'is-dimmed');
      return;
    }
    const entry = neighborIndex.get(effectiveId);
    const keepNodes = new Set<string>([effectiveId, ...(entry ? entry.neighbors : [])]);
    const keepEdges = entry ? entry.edgeIds : new Set<string>();
    for (const [id, el] of edgeEls) {
      el.classList.toggle('is-highlighted', keepEdges.has(id));
      el.classList.toggle('is-dimmed', !keepEdges.has(id));
    }
    for (const [id, el] of nodeEls) {
      el.classList.toggle('is-highlighted', keepNodes.has(id));
      el.classList.toggle('is-dimmed', !keepNodes.has(id));
    }
  };

  const showTooltip = (title: string, sub: string, detail: string): void => {
    tooltip.innerHTML = '';
    tooltip.append(
      host.el('div', { style: 'font-weight:700;font-family:ui-monospace,monospace;' }, title),
      host.el('div', { class: 'w-muted' }, sub),
    );
    if (detail) tooltip.appendChild(host.el('div', { style: 'margin-top:3px;' }, detail));
    tooltip.hidden = false;
  };

  if (!visibleNodes.length) {
    const emptyCard = createStateCard({
      state: 'empty',
      title: 'No matching graph nodes',
      message: 'No plugins or graph nodes match the current filter. Add a plugin above or clear filters.',
    });
    emptyCard.setAttribute('data-plugin-graph-empty', '1');
    canvasCard.appendChild(emptyCard);
  } else {
    const layout = buildGraphLayout(visibleNodes);
    const svg = svgEl('svg', {
      class: 'pg-svg',
      viewBox: `0 0 ${layout.width} ${layout.height}`,
      role: 'img',
      'aria-label': 'Plugin dependency graph',
    });
    currentSvg = svg;
    applyZoom(zoomLevel);

    const laneTitles = ['Events, State & Sources', 'Plugins & Groups', 'Tools, Widgets & Skills', 'Store Tables'];
    layout.laneXs.forEach((lx, idx) => {
      svg.appendChild(svgEl('text', { x: lx + 4, y: 18, class: 'pg-lane-hdr' }, laneTitles[idx]));
      if (idx > 0) {
        svg.appendChild(
          svgEl('line', { x1: lx - 24, y1: 8, x2: lx - 24, y2: layout.height - 8, class: 'pg-lane-sep' }),
        );
      }
    });

    const edgeLayer = svgEl('g', { class: 'pg-edges' });
    for (const e of visibleEdges) {
      const src = layout.positioned.get(e.src);
      const dst = layout.positioned.get(e.dst);
      if (!src || !dst) continue;
      const denied = e.meta?.permitted === false;
      const path = svgEl('path', {
        d: computeEdgePath(src, dst),
        class: `pg-edge kind-${e.kind}${denied ? ' is-denied' : ''}`,
        'data-graph-edge': e.id,
        'data-edge-kind': e.kind,
      });
      path.addEventListener('mouseenter', () => {
        applyHighlight(null, e);
        showTooltip(
          `${src.node.label} → ${dst.node.label}`,
          `${e.kind} · ${e.label}`,
          denied ? 'Blocked by [plugins] policy' : 'Click an endpoint node to inspect',
        );
      });
      path.addEventListener('mouseleave', () => {
        tooltip.hidden = true;
        applyHighlight(null, null);
      });
      edgeLayer.appendChild(path);
      edgeEls.set(e.id, path);
    }
    svg.appendChild(edgeLayer);

    const nodeLayer = svgEl('g', { class: 'pg-nodes' });
    for (const pn of layout.positioned.values()) {
      const n = pn.node;
      const isDisabled = n.status === 'disabled' || n.meta?.enabled === false;
      const isIssue = issueNodeIds.has(n.id);
      const g = svgEl('g', {
        class: `pg-node kind-${n.kind}${isDisabled ? ' is-disabled' : ''}${isIssue ? ' is-issue' : ''}`,
        tabindex: 0,
        role: 'button',
        'aria-label': `${n.kind} ${n.label}`,
        'data-graph-node': n.id,
        'data-node-kind': n.kind,
        'data-selected': opts.selectedNodeId === n.id ? '1' : '0',
      });
      g.appendChild(
        svgEl('rect', {
          x: pn.x,
          y: pn.y,
          width: pn.w,
          height: pn.h,
          rx: 8,
          ry: 8,
          class: 'pg-node-rect',
        }),
      );
      g.appendChild(
        svgEl('circle', {
          cx: pn.x + 12,
          cy: pn.y + 15,
          r: 4,
          class: `pg-dot ${n.status || 'active'}`,
        }),
      );
      const badgeText = shortKindBadge(n.kind);
      const badgeReserve = badgeText.length * 7.8 + 16;
      const maxTitleChars = Math.max(8, Math.floor((pn.w - 22 - badgeReserve) / 7.5));
      const maxSubChars = Math.max(16, Math.floor((pn.w - 24) / 6.5));
      g.appendChild(
        svgEl('text', { x: pn.x + 22, y: pn.y + 18, class: 'pg-node-title' }, truncateLabel(n.label, maxTitleChars)),
      );
      g.appendChild(
        svgEl(
          'text',
          { x: pn.x + pn.w - 8, y: pn.y + 15, 'text-anchor': 'end', class: 'pg-node-badge' },
          badgeText,
        ),
      );
      g.appendChild(
        svgEl(
          'text',
          { x: pn.x + 12, y: pn.y + 35, class: 'pg-node-sub' },
          truncateLabel(n.sublabel || n.status || '', maxSubChars),
        ),
      );

      const onHover = (): void => {
        applyHighlight(n.id, null);
        const deg = neighborIndex.get(n.id);
        const connCount = deg ? deg.neighbors.size : 0;
        const desc =
          typeof n.meta?.description === 'string' && n.meta.description
            ? n.meta.description
            : `${connCount} ${connCount === 1 ? 'connection' : 'connections'} · Click to inspect`;
        showTooltip(`${shortKindBadge(n.kind)}: ${n.label}`, n.sublabel || n.status || '', desc);
      };
      g.addEventListener('mouseenter', onHover);
      g.addEventListener('focus', onHover);
      g.addEventListener('mouseleave', () => {
        tooltip.hidden = true;
        applyHighlight(null, null);
      });
      g.addEventListener('blur', () => {
        tooltip.hidden = true;
        applyHighlight(null, null);
      });
      g.addEventListener('click', () => opts.onSelectNode(n.id));
      g.addEventListener('keydown', (ev: KeyboardEvent) => {
        if (ev.key === 'Enter' || ev.key === ' ') {
          ev.preventDefault();
          opts.onSelectNode(n.id);
        }
      });
      nodeLayer.appendChild(g);
      nodeEls.set(n.id, g);
    }
    svg.appendChild(nodeLayer);
    canvasCard.append(svg, tooltip);
    applyHighlight(null, null);
  }

  const inspector = host.el('div', { class: 'pg-inspector', 'data-plugin-inspector': '1' });
  const activeNode =
    (opts.selectedNodeId ? nodeMap.get(opts.selectedNodeId) || null : null) ||
    (opts.plugins[0] ? nodeMap.get(`plugin:${opts.plugins[0].name}`) || null : null);
  const inspPluginName = activeNode?.kind === 'plugin' ? activeNode.label : activeNode?.plugin || null;
  renderInspector(host, inspector, {
    node: activeNode,
    pluginRow: inspPluginName ? pluginMap.get(inspPluginName) || null : null,
    graph,
    nodeMap,
    pendingPlugins: opts.pendingPlugins,
    liveEvents: liveState.events,
    wirePaused: liveState.wirePaused,
    onToggleWirePause: () => {
      liveState.wirePaused = !liveState.wirePaused;
      rerenderSelf();
    },
    onSelectNode: opts.onSelectNode,
    onTogglePlugin: opts.onTogglePlugin,
    onToggleGroup: opts.onToggleGroup,
    onSaveGroupConfig: opts.onSaveGroupConfig,
    onRestartPlugin: opts.onRestartPlugin,
    onRemovePlugin: opts.onRemovePlugin,
  });

  split.append(canvasCard, inspector);
  shell.appendChild(split);

  // Compact bottom Live Event Wire Strip driven by recent + live Store SSE frames.
  const wireStrip = host.el('div', {
    class: 'pg-live-wire',
    'data-plugin-graph-live-wire': '1',
    role: 'region',
    'aria-label': 'Live Store event wire',
  });
  const wireTitle = host.el('span', { class: 'pg-live-wire-title' }, 'Live Wire');
  const wireStream = host.el('div', { class: 'pg-live-wire-stream', 'data-live-wire-stream': '1' });
  const wireControls = host.el('div', { class: 'pg-zoom-group' });

  const renderWireStream = (): void => {
    wireStream.innerHTML = '';
    const slice = liveState.events.slice(-18).reverse();
    if (!slice.length) {
      wireStream.appendChild(
        host.el(
          'span',
          { class: 'w-muted', 'data-live-wire-empty': '1' },
          liveState.wirePaused ? 'Paused' : 'Listening for live Store events…',
        ),
      );
      return;
    }
    for (const ev of slice) {
      const label = ev.actor ? `${ev.kind} · ${ev.actor}` : ev.kind;
      const chip = host.el(
        'button',
        {
          type: 'button',
          class: 'pg-wire-chip',
          'data-wire-event': ev.kind,
          title: `${ev.kind}${ev.actor ? ` (${ev.actor})` : ''} — click to highlight emitter & listener path`,
        },
        label,
      );
      chip.onclick = () => {
        const hit = pulseTopicOnGraph(ev.kind);
        if (hit && nodeMap.has(hit)) opts.onSelectNode(hit);
      };
      wireStream.appendChild(chip);
    }
  };

  let pauseLabelEl: HTMLElement | null = null;
  const pauseBtn = createButton({
    label: liveState.wirePaused ? 'Resume' : 'Pause',
    variant: 'outlined',
    size: 'sm',
    title: 'Pause or resume live Store event pulses',
    onClick: () => {
      liveState.wirePaused = !liveState.wirePaused;
      if (pauseLabelEl) pauseLabelEl.textContent = liveState.wirePaused ? 'Resume' : 'Pause';
      pauseInner?.setAttribute('aria-pressed', liveState.wirePaused ? 'true' : 'false');
      renderWireStream();
    },
  });
  const pauseInner = pauseBtn.querySelector('button');
  pauseInner?.setAttribute('data-wire-pause', '1');
  pauseInner?.setAttribute('aria-pressed', liveState.wirePaused ? 'true' : 'false');
  pauseLabelEl = pauseBtn.querySelector('.imp-btn-label') || pauseInner;

  const clearBtn = createButton({
    label: 'Clear',
    variant: 'outlined',
    size: 'sm',
    title: 'Clear buffered live events',
    onClick: () => {
      liveState.events = [];
      liveState.seenKeys.clear();
      renderWireStream();
    },
  });
  clearBtn.querySelector('button')?.setAttribute('data-wire-clear', '1');

  wireControls.append(pauseBtn, clearBtn);
  wireStrip.append(wireTitle, wireStream, wireControls);
  renderWireStream();
  shell.appendChild(wireStrip);

  const defaultSubscribe = (cb: (ev: PluginLiveWireEvent) => void): (() => void) => {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') {
      return () => {};
    }
    const handler = (raw: Event): void => {
      const detail = (raw as CustomEvent<Record<string, unknown> | null>).detail;
      if (!detail || typeof detail.kind !== 'string') return;
      cb({
        seq: typeof detail.seq === 'number' ? detail.seq : undefined,
        kind: detail.kind,
        actor: typeof detail.actor === 'string' ? detail.actor : undefined,
        created_at:
          typeof detail.created_at === 'string' || typeof detail.created_at === 'number'
            ? detail.created_at
            : undefined,
        payload: detail.payload,
      });
    };
    window.addEventListener('imp-store-event', handler);
    return () => window.removeEventListener('imp-store-event', handler);
  };
  const subscribe = opts.subscribeLiveEvents ?? defaultSubscribe;
  liveState.cleanup = subscribe((ev: PluginLiveWireEvent) => {
    if (!mount.isConnected) {
      liveState.cleanup?.();
      liveState.cleanup = undefined;
      return;
    }
    if (liveState.wirePaused) return;
    if (!recordWireEvent(liveState, ev)) return;
    pulseTopicOnGraph(ev.kind);
    renderWireStream();
  });

  mount.appendChild(shell);
}

export function registerPluginGraphFeature(host: PluginGraphHostAdapter): PluginGraphFeatureHandle {
  ensurePluginGraphStyles();
  return {
    render: (mount, opts) => renderPluginGraph(host, mount, opts),
  };
}
