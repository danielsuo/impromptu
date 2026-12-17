import {
  appendInlineMarkdown,
  createBadge,
  createButton,
  createCard,
  createDetailKV,
  createItemRow,
  createKpiStrip,
  createSection,
  createStateCard,
  createStatusDot,
  createToolbar,
} from '@imp/components';
import { TwoWay, propose } from '@imp/doors';
import {
  collectProjects,
  deriveWorkNodeHeadline,
  formatDisplayPath,
  humanizeStatusLabel,
  pickSelectedProject,
  summarizeProjectStats,
} from './data';
import {
  jumpToWindow,
  jumpToWorkNode,
  openProjectLayout,
  openChannelsLayout,
  openWorkLayout,
} from './navigation';
import { ensureProjectsStyles } from './styles';
import type {
  ProjectItem,
  ProjectStats,
  ProjectsHostAdapter,
  ProjectsPaneState,
} from './types';

export type {
  ProjectHealthSummary,
  ProjectItem,
  ProjectNodeFormatter,
  ProjectsHostAdapter,
  ProjectsPaneState,
  ProjectStats,
} from './types';
export { ensureProjectsStyles } from './styles';

export interface ProjectsFeatureHandle {
  renderProjects: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
  renderProjectDetail: (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => void;
}

const projectsUiState = new Map<string, ProjectsPaneState>();
const registeredHosts = new WeakSet<ProjectsHostAdapter>();
const lastProjectsListSig = new WeakMap<HTMLElement, string>();
const lastProjectDetailSig = new WeakMap<HTMLElement, string>();

async function withButtonBusy(btn: HTMLButtonElement, fn: () => Promise<void>): Promise<void> {
  if (btn.getAttribute('aria-busy') === 'true') return;
  btn.classList.add('is-activating');
  btn.setAttribute('aria-busy', 'true');
  try {
    await fn();
  } finally {
    btn.classList.remove('is-activating');
    btn.removeAttribute('aria-busy');
  }
}

function makeCopyPathValue(host: ProjectsHostAdapter, raw: string): HTMLElement {
  const wrap = host.el('span', { class: 'w-proj-path-val' });
  const code = host.el('code', { class: 'w-proj-path-code', title: raw }, formatDisplayPath(raw));
  const copyBtn = createButton({
    label: 'Copy',
    variant: 'outlined',
    size: 'sm',
    className: 'w-proj-copy-btn',
    title: `Copy full path: ${raw}`,
    onClick: async (e: MouseEvent) => {
      e.stopPropagation();
      try {
        await navigator.clipboard?.writeText(raw);
        host.toast('Copied path to clipboard', 'ok');
      } catch {
        host.toast(raw, 'info');
      }
    },
  });
  copyBtn.querySelector('button')?.setAttribute('data-action', 'copy-project-path');
  wrap.append(code, copyBtn);
  return wrap;
}

function renderProjectsList(
  host: ProjectsHostAdapter,
  listHost: HTMLElement,
  countHost: HTMLElement,
  state: ProjectsPaneState,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const st = host.state();
  const projects = collectProjects(st);
  const sel = pickSelectedProject(pane, projects);
  const q = state.query.trim().toLowerCase();
  const filtered = q
    ? projects.filter(
        (p) =>
          p.title.toLowerCase().includes(q) ||
          p.id.toLowerCase().includes(q) ||
          p.summary.toLowerCase().includes(q) ||
          p.store_path.toLowerCase().includes(q),
      )
    : projects;

  countHost.className = 'w-muted imp-num';
  const countText = `${host.fmtNumber(projects.length)} project${projects.length === 1 ? '' : 's'}`;
  if (countHost.textContent !== countText) countHost.textContent = countText;

  const rows = filtered.map((p) => ({ p, stats: summarizeProjectStats(host, p, st) }));
  const listSig = `${sel?.id || ''}|${q}|${(st.nodes || []).length}|${(st.agents || []).length}|${rows
    .map(
      ({ p, stats }) =>
        `${p.id}:${p.title}:${p.status}:${p.is_active_store ? 1 : 0}:${p.node?.updated_ms || 0}:${stats.openWork}:${stats.activeWork}:${stats.doneWork}:${stats.liveAgents}:${stats.totalAgents}:${stats.latestTs}`,
    )
    .join(',')}`;
  if (lastProjectsListSig.get(listHost) === listSig) return;
  lastProjectsListSig.set(listHost, listSig);
  listHost.innerHTML = '';

  if (!rows.length) {
    listHost.appendChild(
      createStateCard({
        state: 'empty',
        title: 'No projects matching filter',
        message: 'Adjust your search query or create a new project.',
      }),
    );
    return;
  }

  const frag = document.createDocumentFragment();
  for (const { p, stats } of rows) {
    const tags: HTMLElement[] = [createBadge(p.source === 'store' ? 'project' : p.source)];
    if (p.is_active_store) tags.push(createBadge('active store'));
    const row = createItemRow({
      selected: sel?.id === p.id,
      leading: createStatusDot(p.status),
      title: p.title,
      tags,
      trailing: createBadge(p.status, { variant: 'state', state: p.status }),
      subtitle: stats.subtitle,
      onClick: (e) => {
        e.stopPropagation();
        void ctx.emit('pane.select', { window: ctx.win.id, pane: pane.id, project_id: p.id }, 10);
      },
    });
    row.setAttribute('data-project-id', p.id);
    frag.appendChild(row);
  }
  listHost.appendChild(frag);
}

export function renderProjectsPane(
  host: ProjectsHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const state = projectsUiState.get(pane.id) || { query: '', showNewForm: false };
  projectsUiState.set(pane.id, state);

  if (body.dataset.projectsMounted === '1' && body.querySelector('[data-projects-list]')) {
    renderProjectsList(
      host,
      body.querySelector<HTMLElement>('[data-projects-list]')!,
      body.querySelector<HTMLElement>('[data-projects-count]')!,
      state,
      pane,
      ctx,
    );
    return;
  }

  body.dataset.projectsMounted = '1';
  body.dataset.preserveDom = pane.kind || 'projects';
  body.innerHTML = '';

  const wrap = host.el('div', { class: 'w-stack', 'data-widget': 'projects' });
  const hdr = host.el('div', { class: 'w-view-hdr' });
  const countHost = host.el('span', { class: 'w-muted imp-num', 'data-projects-count': '1' }, '');
  const search = host.el('input', {
    type: 'search',
    placeholder: 'Filter projects',
    value: state.query,
    'aria-label': 'Filter projects',
    style: 'flex:1;min-width:120px;',
  });
  const newBtn = createButton({
    label: '+ New project',
    variant: 'outlined',
    size: 'sm',
  });
  const newBtnInner = newBtn.querySelector('button')!;
  newBtnInner.setAttribute('data-action', 'toggle-new-project');
  newBtnInner.setAttribute('aria-expanded', state.showNewForm ? 'true' : 'false');
  hdr.append(countHost, search, newBtn);

  const form = host.el('form', { class: 'w-inline-form', 'data-projects-create': '1' });
  form.hidden = !state.showNewForm;
  const titleIn = host.el('input', {
    type: 'text',
    placeholder: 'Project title (e.g. jax)',
    'aria-label': 'Project title',
    'data-proj-title': '1',
    style: 'flex:1;min-width:130px;',
  });
  const summaryIn = host.el('input', {
    type: 'text',
    placeholder: 'Summary (optional)',
    'aria-label': 'Project summary',
    'data-proj-summary': '1',
    style: 'flex:1;min-width:150px;',
  });
  const createSubmitWrap = createButton({
    label: 'Create',
    type: 'submit',
    variant: 'filled',
    size: 'sm',
    className: 'is-primary w-btn-primary',
  });
  const createSubmit = createSubmitWrap.querySelector('button')!;
  createSubmit.setAttribute('data-action', 'create-project');
  form.append(titleIn, summaryIn, createSubmitWrap);

  newBtnInner.onclick = () => {
    state.showNewForm = !state.showNewForm;
    form.hidden = !state.showNewForm;
    newBtnInner.setAttribute('aria-expanded', state.showNewForm ? 'true' : 'false');
    if (state.showNewForm) titleIn.focus();
  };

  const listHost = host.el('div', { class: 'w-list', 'data-projects-list': '1' });
  search.oninput = () => {
    state.query = search.value;
    renderProjectsList(host, listHost, countHost, state, pane, ctx);
  };

  const createProjectDoor = TwoWay<
    { id: string; slug: string; title: string; summary: string },
    ApiResponse<{ node?: StoreNode; error?: string }>
  >({
    id: 'projects.create',
    label: 'Create project',
    capabilities: ['store.write'],
    run: ({ id, slug, title, summary }) =>
      host.api<{ node?: StoreNode; error?: string }>('/api/node', {
        body: {
          id,
          tags: ['project'],
          title,
          body: { slug, title, summary, status: 'active', windows: [title, 'Projects', 'Agents'] },
        },
      }),
  });

  form.onsubmit = async (e: SubmitEvent) => {
    e.preventDefault();
    const title = titleIn.value.trim();
    if (!title) {
      host.toast('Project title is required', 'warn');
      return;
    }
    const slug = title.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'project';
    const id = `project-${slug}`;
    createSubmit.disabled = true;
    try {
      const outcome = await propose(createProjectDoor, {
        id,
        slug,
        title,
        summary: summaryIn.value.trim(),
      });
      if (!outcome.ok) return;
      const res = outcome.value;
      if (!res.ok) {
        host.toast(res.data?.error || 'Create project failed', 'err');
        return;
      }
      titleIn.value = '';
      summaryIn.value = '';
      state.showNewForm = false;
      form.hidden = true;
      host.toast(`Created project: ${title}`, 'ok');
      await ctx.emit(
        'pane.select',
        { window: ctx.win.id, pane: pane.id, project_id: res.data?.node?.id || id },
        10,
      );
    } finally {
      createSubmit.disabled = false;
    }
  };

  wrap.append(hdr, form, listHost);
  body.appendChild(wrap);
  renderProjectsList(host, listHost, countHost, state, pane, ctx);
}

function buildProjectToolbar(host: ProjectsHostAdapter, p: ProjectItem): HTMLElement {
  const leftHdr: HTMLElement[] = [
    host.el('strong', {}, p.title),
    createBadge(humanizeStatusLabel(host, p.status), { variant: 'state', state: p.status }),
    createBadge(p.source === 'store' ? 'project' : p.source),
  ];
  const rightBtns: HTMLElement[] = [];
  if (!p.is_active_store && p.store_path) {
    const switchDoor = TwoWay<void, ApiResponse<{ error?: string }>>({
      id: 'projects.switch_store',
      label: `Switch workspace to ${p.title}`,
      capabilities: ['store.write'],
      run: () => host.api<{ error?: string }>('/api/store', { body: { path: p.store_path } }),
    });
    const switchWrap = createButton({
      label: 'Switch workspace',
      variant: 'filled',
      size: 'sm',
      className: 'is-primary w-btn-primary',
      onClick: async (e: MouseEvent) => {
        e.stopPropagation();
        const switchBtn = switchWrap.querySelector('button')!;
        switchBtn.disabled = true;
        try {
          const outcome = await propose(switchDoor, undefined);
          if (!outcome.ok) return;
          const res = outcome.value;
          host.toast(
            res.ok ? `Switched workspace to ${p.title}` : res.data?.error || 'Workspace switch failed',
            res.ok ? 'ok' : 'err',
          );
        } finally {
          switchBtn.disabled = false;
        }
      },
    });
    switchWrap.querySelector('button')?.setAttribute('data-action', 'switch-project-store');
    rightBtns.push(switchWrap);
  }
  return createToolbar(leftHdr, rightBtns);
}

function renderActiveProjectBody(
  host: ProjectsHostAdapter,
  wrap: HTMLElement,
  p: ProjectItem,
  stats: ProjectStats,
  ctx: TmuxWidgetContext,
): void {
  const kpiItems: KpiItemConfig[] = [
    { label: 'Open work', value: host.fmtNumber(stats.openWork + stats.activeWork) },
    { label: 'Done work', value: host.fmtNumber(stats.doneWork) },
    { label: 'Agents', value: `${host.fmtNumber(stats.liveAgents)}/${host.fmtNumber(stats.totalAgents)}` },
  ];
  if (stats.health) {
    const strictOk = stats.health.strict_arch !== false;
    kpiItems.push(
      { label: 'Prod LOC', value: host.fmtNumber(stats.health.total_prod_loc) },
      { label: 'Crates', value: host.fmtNumber(stats.health.crate_count) },
      { label: 'Strict arch', value: strictOk ? 'PASS' : 'FAIL', tone: strictOk ? 'ok' : 'bad' },
    );
  }
  if (stats.shippedCount || stats.plannedCount) {
    kpiItems.push(
      { label: 'Shipped', value: host.fmtNumber(stats.shippedCount) },
      { label: 'Planned', value: host.fmtNumber(stats.plannedCount) },
    );
  }
  wrap.appendChild(createKpiStrip({ items: kpiItems }));

  const layoutGrid = host.el('div', { class: 'w-proj-layout-grid' });

  const makeLayoutCard = (spec: {
    viewName: string;
    title: string;
    subtitle: string;
    paneAttr: string;
    panes: Array<{ label: string; kinds: string[] }>;
    onPane: (kinds: string[]) => Promise<void>;
    openLabel: string;
    openAction: string;
    onOpen: () => Promise<void>;
  }): HTMLElement => {
    const paneRow = host.el('div', { class: 'w-pane-chips' });
    for (const item of spec.panes) {
      const chipWrap = createButton({
        label: item.label,
        variant: 'outlined',
        size: 'sm',
        className: 'w-pane-chip',
        onClick: (e: MouseEvent) => {
          e.stopPropagation();
          void withButtonBusy(chipWrap.querySelector('button')!, () => spec.onPane(item.kinds));
        },
      });
      chipWrap.querySelector('button')?.setAttribute(spec.paneAttr, item.kinds[0]);
      paneRow.appendChild(chipWrap);
    }
    const openWrap = createButton({
      label: spec.openLabel,
      variant: 'outlined',
      size: 'sm',
      onClick: (e: MouseEvent) => {
        e.stopPropagation();
        void withButtonBusy(openWrap.querySelector('button')!, spec.onOpen);
      },
    });
    openWrap.querySelector('button')?.setAttribute('data-action', spec.openAction);
    const card = createCard({
      elevation: 'low',
      title: spec.title,
      subtitle: spec.subtitle,
      body: paneRow,
      footer: openWrap,
    });
    card.setAttribute('data-project-view', spec.viewName);
    return card;
  };

  layoutGrid.append(
    makeLayoutCard({
      viewName: 'Project Layout',
      title: `${p.title} (5 panes)`,
      subtitle: `${host.fmtNumber(stats.openWork + stats.activeWork)} open work · ${host.fmtNumber(stats.health?.crate_count ?? 0)} crates · ${host.fmtNumber(stats.plannedCount)} planned · ${host.fmtNumber(stats.shippedCount)} shipped`,
      paneAttr: 'data-project-pane',
      panes: [
        { label: 'Requests & Tasks', kinds: ['nodes'] },
        { label: 'Ideas & Detail', kinds: ['node-detail'] },
        { label: 'Discussion', kinds: ['conversation'] },
        { label: 'Code Health', kinds: ['health'] },
        { label: 'Features & Roadmap', kinds: ['roadmap'] },
      ],
      onPane: (kinds) => openProjectLayout(host, ctx, p, kinds),
      openLabel: `Open ${p.title} layout`,
      openAction: 'open-project-work',
      onOpen: () => openProjectLayout(host, ctx, p),
    }),
    makeLayoutCard({
      viewName: 'Project Work',
      title: 'Project Work (3 panes)',
      subtitle: `${host.fmtNumber(stats.openWork + stats.activeWork)} outstanding · Task / Detail · Conversations`,
      paneAttr: 'data-work-pane',
      panes: [
        { label: 'Outstanding Tasks', kinds: ['nodes'] },
        { label: 'Task / Detail', kinds: ['node-detail'] },
        { label: 'Conversations', kinds: ['conversation'] },
      ],
      onPane: (kinds) => openWorkLayout(host, ctx, p, kinds),
      openLabel: 'Open work layout',
      openAction: 'open-work-layout-card',
      onOpen: () => openWorkLayout(host, ctx, p),
    }),
    makeLayoutCard({
      viewName: 'Agents',
      title: 'Agents (3 panes)',
      subtitle: `${host.fmtNumber(stats.liveAgents)}/${host.fmtNumber(stats.totalAgents)} live · Agent Manager · Agent Detail · Trajectory`,
      paneAttr: 'data-agents-pane',
      panes: [
        { label: 'Agent Manager', kinds: ['agent-manager', 'agents'] },
        { label: 'Agent Detail', kinds: ['agent-detail'] },
        { label: 'Trajectory', kinds: ['trajectory'] },
      ],
      onPane: (kinds) => jumpToWindow(host, ctx, ['Agents'], kinds),
      openLabel: 'Open agents',
      openAction: 'open-agents-layout-card',
      onOpen: () => jumpToWindow(host, ctx, ['Agents'], ['agent-manager', 'agents']),
    }),
    makeLayoutCard({
      viewName: 'Channels',
      title: 'Channel View (3 panes)',
      subtitle: 'Channels · Channel · Thread',
      paneAttr: 'data-channels-pane',
      panes: [
        { label: 'Channels', kinds: ['channels'] },
        { label: 'Channel', kinds: ['channel-feed'] },
        { label: 'Thread', kinds: ['thread'] },
      ],
      onPane: (kinds) => openChannelsLayout(host, ctx, kinds),
      openLabel: 'Open Channels',
      openAction: 'open-channels-layout-card',
      onOpen: () => openChannelsLayout(host, ctx),
    }),
  );

  wrap.appendChild(createSection({ title: `${p.title} layout`, content: layoutGrid }));

  const workList = host.el('div', { class: 'w-list' });
  const recentWork = [...stats.workNodes].sort((a, b) => (b.updated_at || 0) - (a.updated_at || 0)).slice(0, 6);
  if (!recentWork.length) {
    workList.appendChild(
      createStateCard({
        state: 'empty',
        title: '0 items · 0 open · 0 done',
        message: 'No requests or tasks recorded in this workspace yet.',
        actionLabel: 'Open Project Work',
        onAction: () => {
          void openWorkLayout(host, ctx, p);
        },
      }),
    );
  } else {
    for (const n of recentWork) {
      const nb = n.body && typeof n.body === 'object' ? n.body : {};
      const nStatus = String(nb.status || n.status || 'open');
      const { headline, subtitle } = deriveWorkNodeHeadline(host, n);
      const ntags = Array.isArray(n.tags) ? n.tags : [];
      const kindStr = String(ntags[0] || 'task');
      const hideTodo =
        ntags.some((t) => ['report', 'review', 'post'].includes(t.toLowerCase())) &&
        ['open', 'todo'].includes(nStatus.toLowerCase());
      const row = createItemRow({
        leading: createStatusDot(nStatus),
        title: headline,
        tags: [createBadge(kindStr)],
        trailing: hideTodo ? undefined : createBadge(humanizeStatusLabel(host, nStatus), { variant: 'state', state: nStatus }),
        subtitle: subtitle || undefined,
        onClick: () => {
          void jumpToWorkNode(host, ctx, n.id);
        },
      });
      const rowTitleEl = row.querySelector<HTMLElement>('.imp-row-title');
      if (rowTitleEl) {
        rowTitleEl.replaceChildren();
        appendInlineMarkdown(rowTitleEl, headline);
      }
      row.setAttribute('data-node-id', n.id);
      workList.appendChild(row);
    }
  }
  wrap.appendChild(
    createSection({
      title: 'Recent requests & tasks',
      count: host.fmtNumber(recentWork.length),
      content: workList,
    }),
  );
}

export function renderProjectDetailPane(
  host: ProjectsHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  const st = host.state();
  const p = pickSelectedProject(pane, collectProjects(st));
  if (!p) {
    const emptySig = 'empty';
    if (lastProjectDetailSig.get(body) === emptySig && body.querySelector('[data-widget="project-detail"]')) {
      return;
    }
    lastProjectDetailSig.set(body, emptySig);
    body.innerHTML = '';
    const empty = createStateCard({
      state: 'info',
      title: 'No project selected',
      message: 'Select a project from the Projects list.',
    });
    empty.setAttribute('data-widget', 'project-detail');
    body.appendChild(empty);
    return;
  }
  const stats = summarizeProjectStats(host, p, st);
  const detailSig = `${p.id}|${p.status}|${p.summary}|${p.workspace}|${p.store_path}|${p.is_active_store ? 1 : 0}|${stats.openWork}|${stats.activeWork}|${stats.doneWork}|${stats.latestTs}|${(st.windows || []).length}|${ctx.win.id}`;
  if (lastProjectDetailSig.get(body) === detailSig && body.querySelector('[data-widget="project-detail"]')) {
    return;
  }
  lastProjectDetailSig.set(body, detailSig);
  body.innerHTML = '';
  const wrap = host.el('div', { class: 'w-stack', 'data-widget': 'project-detail', 'data-project-id': p.id });
  wrap.appendChild(buildProjectToolbar(host, p));
  const kvPairs: DetailKVPair[] = [
    ['ID', p.id],
    ['Status', humanizeStatusLabel(host, p.status)],
  ];
  const summaryText =
    p.summary ||
    `${host.fmtNumber(stats.workNodes.length)} ${stats.workNodes.length === 1 ? 'item' : 'items'} · ${host.fmtNumber(stats.openWork + stats.activeWork)} open · ${host.fmtNumber(stats.doneWork)} done`;
  kvPairs.push(['Summary', summaryText]);
  if (p.workspace) kvPairs.push(['Workspace', makeCopyPathValue(host, p.workspace)]);
  if (p.store_path) kvPairs.push(['Store', makeCopyPathValue(host, p.store_path)]);
  if (stats.latestTs) kvPairs.push(['Updated', host.relTime(stats.latestTs)]);
  wrap.appendChild(createDetailKV(kvPairs));
  if (p.is_active_store) renderActiveProjectBody(host, wrap, p, stats, ctx);
  body.appendChild(wrap);
}

export function registerProjectsFeature(host: ProjectsHostAdapter): ProjectsFeatureHandle {
  ensureProjectsStyles();
  if (!registeredHosts.has(host)) {
    registeredHosts.add(host);
    host.registerWidget({
      kind: 'projects',
      title: 'Projects',
      preserveDom: true,
      render: (body, pane, ctx) => renderProjectsPane(host, body, pane, ctx),
    });
    host.registerWidget({
      kind: 'project-detail',
      title: 'Project Details',
      preserveDom: true,
      render: (body, pane, ctx) => renderProjectDetailPane(host, body, pane, ctx),
    });
  }
  return {
    renderProjects: (body, pane, ctx) => renderProjectsPane(host, body, pane, ctx),
    renderProjectDetail: (body, pane, ctx) => renderProjectDetailPane(host, body, pane, ctx),
  };
}
