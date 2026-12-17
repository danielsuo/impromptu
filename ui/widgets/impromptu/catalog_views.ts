import {
  appendInlineMarkdown,
  createBadge,
  createKpiStrip,
  createSection,
  createStateCard,
  deferHiddenPaneRender,
  isPaneBodyVisible,
} from '@imp/components';
import { TwoWay, propose } from '@imp/doors';
import { jumpToNodeInWork } from './nodes_views';
import type {
  HealthSummaryBody,
  ImpromptuHostAdapter,
  RoadmapEntry,
  RoadmapPaneState,
} from './types';

function storePaneCacheKey(st: StoreState, paneId: string, ctx?: TmuxWidgetContext): string {
  const scope = st.active_store_id || st.store_path || ctx?.sess?.id || '';
  return `${scope}\x1f${paneId}`;
}

function setBoundedCache<K, V>(map: Map<K, V>, key: K, val: V, max = 32): void {
  if (map.has(key)) map.delete(key);
  else if (map.size >= max) {
    const oldest = map.keys().next().value;
    if (oldest !== undefined) map.delete(oldest);
  }
  map.set(key, val);
}

const autoCollapsedEmptyPanes = new Set<string>();
const roadmapState = new Map<string, RoadmapPaneState>();
const healthSigByBody = new WeakMap<HTMLElement, string>();
const healthCacheByPaneId = new Map<string, { sig: string; wrap: HTMLElement; complete: boolean }>();
const healthChunkCancelByBody = new WeakMap<HTMLElement, () => void>();
const roadmapCacheByPaneId = new Map<
  string,
  {
    wrap: HTMLElement;
    listHost: HTMLElement;
    search: HTMLInputElement;
    syncTabs: (activeId: RoadmapPaneState['tab']) => void;
    paneState: RoadmapPaneState;
    ctx: TmuxWidgetContext;
  }
>();
const roadmapListSigByHost = new WeakMap<HTMLElement, string>();
const roadmapFastKeyByHost = new WeakMap<
  HTMLElement,
  { nodesRef: StoreNode[] | undefined; nodesLen: number; tab: RoadmapPaneState['tab']; q: string }
>();
const roadmapEntriesMemo = new WeakMap<StoreNode[], { len: number; entries: RoadmapEntry[] }>();
const roadmapChunkCancelByHost = new WeakMap<HTMLElement, () => void>();
const STALE_WORKSPACE_SNAPSHOT_RE = /\bnot found under\s+(?:WORKSPACE_ROOT=)?\S+/i;

function scheduleEmptyPaneAutoCollapse(body: HTMLElement, pane: TmuxPane): void {
  if (typeof window === 'undefined' || window.innerWidth < 768 || window.innerWidth > 1180) return;
  if (document.body.dataset.viewportMode === 'phone') return;
  if (autoCollapsedEmptyPanes.has(pane.id)) return;
  autoCollapsedEmptyPanes.add(pane.id);
  requestAnimationFrame(() => {
    const paneEl = body.closest<HTMLElement>('.pane');
    if (!paneEl || paneEl.classList.contains('is-collapsed')) return;
    const btn = paneEl.querySelector<HTMLButtonElement>(':scope > .pane-hdr [data-action="pane-collapse"]');
    if (btn) {
      paneEl.dataset.skipCollapseFlip = '1';
      btn.click();
    }
  });
}

export function renderHealthPane(
  host: ImpromptuHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
): void {
  if (deferHiddenPaneRender(body, () => host.rerender())) {
    healthChunkCancelByBody.get(body)?.();
    healthChunkCancelByBody.delete(body);
    return;
  }
  const st = host.state();
  const nodes = (st.nodes || []).filter(
    (n) =>
      !n.deleted &&
      (n.id === 'impromptu-health' || (Array.isArray(n.tags) && n.tags.includes('health'))),
  );
  const node = nodes.find((n) => n.id === 'impromptu-health') || nodes[0];
  const healthSig = node
    ? `${node.id}|${node.version || 0}|${node.updated_at || 0}`
    : 'empty';
  if (
    healthSigByBody.get(body) === healthSig &&
    body.querySelector('[data-widget="health"]')
  ) {
    return;
  }
  const healthCacheKey = storePaneCacheKey(st, pane.id);
  const cachedHealth = healthCacheByPaneId.get(healthCacheKey);
  if (cachedHealth && cachedHealth.sig === healthSig && cachedHealth.complete) {
    healthSigByBody.set(body, healthSig);
    if (cachedHealth.wrap.parentElement !== body) {
      body.replaceChildren(cachedHealth.wrap);
    }
    if (!node) scheduleEmptyPaneAutoCollapse(body, pane);
    return;
  }
  healthSigByBody.set(body, healthSig);
  if (!node) {
    const wrap = host.el('div', { class: 'w-stack', 'data-widget': 'health', 'data-empty-pane': '1' });
    wrap.appendChild(host.el('div', { class: 'w-empty-compact' }, 'No code health snapshot yet.'));
    setBoundedCache(healthCacheByPaneId, healthCacheKey, { sig: healthSig, wrap, complete: true });
    body.replaceChildren(wrap);
    scheduleEmptyPaneAutoCollapse(body, pane);
    return;
  }
  const b = (node.body && typeof node.body === 'object' ? node.body : {}) as HealthSummaryBody;
  const wrap = host.el('div', { class: 'w-stack', 'data-widget': 'health' });
  const hdr = host.el('div', { class: 'w-view-hdr' });
  const strictOk = b.strict_arch !== false;
  const testsOk = b.tests_passed !== false;
  hdr.appendChild(createBadge(strictOk ? 'STRICT ARCH PASS' : 'STRICT ARCH FAIL', { variant: 'state', state: strictOk ? 'done' : 'err' }));
  hdr.appendChild(createBadge(testsOk ? 'TESTS PASS' : 'TESTS PENDING', { variant: 'state', state: testsOk ? 'done' : 'warn' }));
  if (b.oss_purity !== false) hdr.appendChild(createBadge('OSS PURITY PASS', { variant: 'state', state: 'done' }));
  hdr.appendChild(host.el('span', { class: 'w-muted', style: 'margin-left:auto;' }, b.updated_at ? `Updated ${b.updated_at}` : host.relTime(node.updated_at)));
  wrap.appendChild(hdr);

  const dupGroups = b.dup_body_groups ?? 0;
  const unusedPub = b.unused_pub_items ?? 0;
  const clippyAllows = b.clippy_allows ?? 0;
  const handRolled = b.hand_rolled ?? 0;
  wrap.appendChild(
    createKpiStrip({
      items: [
        { label: 'Prod LOC', value: host.fmtNumber(b.total_prod_loc) },
        { label: 'Test LOC', value: host.fmtNumber(b.total_test_loc) },
        { label: 'Crates', value: host.fmtNumber(b.crate_count ?? b.crates?.length) },
        { label: 'TS Files', value: b.ts_files != null ? host.fmtNumber(b.ts_files) : '—' },
        { label: 'Duplicate Body Groups', value: host.fmtNumber(dupGroups), tone: dupGroups > 0 ? 'warn' : 'ok' },
        { label: 'Unused Public Items', value: host.fmtNumber(unusedPub), tone: unusedPub > 0 ? 'warn' : 'ok' },
        { label: 'Lint Suppressions', value: host.fmtNumber(clippyAllows), tone: clippyAllows > 0 ? 'bad' : 'ok' },
        { label: 'Hand-Rolled Helpers', value: host.fmtNumber(handRolled), tone: handRolled > 0 ? 'bad' : 'ok' },
      ],
    }),
  );

  const warns = Array.isArray(b.warnings) ? b.warnings : [];
  const findings = Array.isArray(b.findings) ? b.findings : [];
  const actionableMsgs = [...findings, ...warns].filter(
    (m) => !STALE_WORKSPACE_SNAPSHOT_RE.test(String(m)),
  );
  const hasStaleSnapshotMsg = actionableMsgs.length < findings.length + warns.length;
  for (const msg of actionableMsgs) {
    wrap.appendChild(host.el('div', { class: 'w-warn-box' }, String(msg)));
  }

  const crates = Array.isArray(b.crates) ? [...b.crates] : [];
  if (hasStaleSnapshotMsg && actionableMsgs.length === 0 && crates.length === 0 && !b.total_prod_loc) {
    wrap.appendChild(
      createStateCard({
        state: 'info',
        title: 'Workspace snapshot unavailable',
        message: 'Run doctor locally to refresh code health metrics.',
      }),
    );
  }
  crates.sort((a, z) => (z.prod_loc || 0) - (a.prod_loc || 0));
  healthChunkCancelByBody.get(body)?.();
  healthChunkCancelByBody.delete(body);
  const healthCacheEntry = { sig: healthSig, wrap, complete: crates.length <= 3 || typeof window === 'undefined' };
  setBoundedCache(healthCacheByPaneId, healthCacheKey, healthCacheEntry);
  if (crates.length > 0) {
    const tbl = host.el('table', { class: 'w-table' });
    tbl.appendChild(
      host.el(
        'thead',
        {},
        host.el(
          'tr',
          {},
          host.el('th', { scope: 'col' }, 'Crate'),
          host.el('th', { scope: 'col', class: 'imp-num' }, 'Prod LOC'),
          host.el('th', { scope: 'col', class: 'imp-num' }, 'Test LOC'),
          host.el('th', { scope: 'col', class: 'imp-num' }, 'Files'),
        ),
      ),
    );
    const tb = host.el('tbody');
    const buildCrateRow = (cr: (typeof crates)[number]): HTMLElement =>
      host.el(
        'tr',
        {},
        host.el('td', {}, cr.crate),
        host.el('td', { class: 'imp-num' }, host.fmtNumber(cr.prod_loc ?? 0)),
        host.el('td', { class: 'imp-num' }, host.fmtNumber(cr.test_loc ?? 0)),
        host.el('td', { class: 'imp-num' }, host.fmtNumber(cr.files ?? 0)),
      );
    const initialCrateCap = 3;
    const deferCrates = crates.length > initialCrateCap && typeof window !== 'undefined';
    const syncCrates = deferCrates ? crates.slice(0, initialCrateCap) : crates;
    const initFrag = document.createDocumentFragment();
    for (const cr of syncCrates) initFrag.appendChild(buildCrateRow(cr));
    tb.appendChild(initFrag);
    tbl.appendChild(tb);
    wrap.appendChild(createSection({ title: 'Crate Breakdown', count: host.fmtNumber(crates.length), content: tbl }));
    if (deferCrates) {
      let timerId = 0;
      let cancelled = false;
      healthChunkCancelByBody.set(body, () => {
        cancelled = true;
        if (timerId) window.clearTimeout(timerId);
        timerId = 0;
      });
      timerId = window.setTimeout(() => {
        timerId = 0;
        if (cancelled || !tb.isConnected) return;
        if (!isPaneBodyVisible(body)) {
          healthSigByBody.delete(body);
          body.dataset.impDeferredDirty = '1';
          healthChunkCancelByBody.delete(body);
          return;
        }
        const frag = document.createDocumentFragment();
        for (let i = initialCrateCap; i < crates.length; i++) frag.appendChild(buildCrateRow(crates[i]));
        tb.appendChild(frag);
        healthCacheEntry.complete = true;
        healthChunkCancelByBody.delete(body);
      }, 120);
    }
  }
  body.replaceChildren(wrap);
}

function collectRoadmapEntries(st: StoreState): RoadmapEntry[] {
  const rawNodes = Array.isArray(st.nodes) ? st.nodes : [];
  const cached = roadmapEntriesMemo.get(rawNodes);
  if (cached && cached.len === rawNodes.length) return cached.entries;
  const out: RoadmapEntry[] = [];
  const seen = new Set<string>();
  const docNode = rawNodes.find((n) => !n.deleted && n.id === 'impromptu-roadmap');
  if (docNode && docNode.body && typeof docNode.body === 'object') {
    const rawItems = Array.isArray(docNode.body.items) ? docNode.body.items : [];
    for (const raw of rawItems) {
      if (!raw || typeof raw !== 'object') continue;
      const r = raw as Record<string, unknown>;
      const id = String(r.id || r.title || '');
      if (!id || seen.has(id)) continue;
      seen.add(id);
      out.push({
        id,
        title: String(r.title || id),
        detail: String(r.detail || r.summary || ''),
        phase: typeof r.phase === 'string' ? r.phase : undefined,
        status: typeof r.status === 'string' ? r.status : 'planned',
        kind: 'roadmap',
      });
    }
    const rawFeats = Array.isArray(docNode.body.features) ? docNode.body.features : [];
    for (const raw of rawFeats) {
      if (!raw || typeof raw !== 'object') continue;
      const r = raw as Record<string, unknown>;
      const id = String(r.id || r.title || '');
      if (!id || seen.has(id)) continue;
      seen.add(id);
      out.push({
        id,
        title: String(r.title || id),
        detail: String(r.detail || r.summary || ''),
        phase: typeof r.phase === 'string' ? r.phase : 'Shipped v0.0.1',
        status: typeof r.status === 'string' ? r.status : 'done',
        kind: 'feature',
      });
    }
  }
  for (const n of rawNodes) {
    if (n.deleted || n.id === 'impromptu-roadmap') continue;
    const ntags = Array.isArray(n.tags) ? n.tags : [];
    const isFeature = ntags.includes('feature');
    if (!isFeature && !ntags.includes('roadmap')) continue;
    if (seen.has(n.id)) continue;
    seen.add(n.id);
    const b = n.body && typeof n.body === 'object' ? n.body : {};
    out.push({
      id: n.id,
      title: String(b.title || n.title || n.id),
      detail: String(b.body || b.detail || b.summary || ''),
      phase: typeof b.phase === 'string' ? b.phase : undefined,
      status: String(b.status || n.status || (isFeature ? 'done' : 'planned')),
      kind: isFeature ? 'feature' : 'roadmap',
    });
  }
  roadmapEntriesMemo.set(rawNodes, { len: rawNodes.length, entries: out });
  return out;
}

function renderRoadmapList(
  host: ImpromptuHostAdapter,
  listHost: HTMLElement,
  paneState: RoadmapPaneState,
  ctx: TmuxWidgetContext,
): void {
  const st = host.state();
  const q = paneState.query.trim().toLowerCase();
  const rawNodes = Array.isArray(st.nodes) ? st.nodes : undefined;
  const rawLen = rawNodes ? rawNodes.length : -1;
  const fastPrev = roadmapFastKeyByHost.get(listHost);
  if (
    fastPrev &&
    fastPrev.nodesRef === rawNodes &&
    fastPrev.nodesLen === rawLen &&
    fastPrev.tab === paneState.tab &&
    fastPrev.q === q &&
    listHost.childElementCount > 0
  ) {
    return;
  }
  roadmapFastKeyByHost.set(listHost, {
    nodesRef: rawNodes,
    nodesLen: rawLen,
    tab: paneState.tab,
    q,
  });
  const entries = collectRoadmapEntries(st);
  const taskBySource = new Map<string, StoreNode>();
  const standaloneNodeById = new Map<string, StoreNode>();
  let roadmapNode: StoreNode | undefined;
  let featuresNode: StoreNode | undefined;
  for (const n of rawNodes || []) {
    if (n.deleted) continue;
    if (n.id === 'impromptu-roadmap') roadmapNode = n;
    else if (n.id === 'impromptu-features') featuresNode = n;
    const ntags = Array.isArray(n.tags) ? n.tags : [];
    if (ntags.includes('roadmap') || ntags.includes('feature')) standaloneNodeById.set(n.id, n);
    if (!ntags.includes('task')) continue;
    const src =
      n.body && typeof n.body === 'object' && typeof n.body.source_roadmap_id === 'string'
        ? n.body.source_roadmap_id
        : '';
    if (src) taskBySource.set(src, n);
  }

  const filtered = entries.filter((item) => {
    if (paneState.tab !== 'all' && item.kind !== paneState.tab) return false;
    if (!q) return true;
    return (
      item.title.toLowerCase().includes(q) ||
      item.detail.toLowerCase().includes(q) ||
      (item.phase || '').toLowerCase().includes(q)
    );
  });

  const docRevSig = `${roadmapNode?.version || 0}:${roadmapNode?.updated_at || 0}|${featuresNode?.version || 0}:${featuresNode?.updated_at || 0}`;
  const listSig = `${paneState.tab}|${q}|${entries.length}|${docRevSig}|${filtered
    .map((item) => {
      const linked = taskBySource.get(item.id);
      const standalone = standaloneNodeById.get(item.id);
      const standaloneRev = standalone ? `${standalone.version || 0}:${standalone.updated_at || 0}` : '';
      return `${item.id}:${item.kind}:${item.status || ''}:${standaloneRev}:${linked ? `${linked.id}:${linked.version || 0}:${linked.updated_at || 0}` : ''}`;
    })
    .join(',')}`;
  if (roadmapListSigByHost.get(listHost) === listSig && listHost.childElementCount > 0) {
    return;
  }
  roadmapListSigByHost.set(listHost, listSig);

  roadmapChunkCancelByHost.get(listHost)?.();
  roadmapChunkCancelByHost.delete(listHost);
  listHost.innerHTML = '';
  if (!filtered.length) {
    if (!entries.length) {
      listHost.appendChild(host.el('div', { class: 'w-empty-compact' }, 'No roadmap or feature items yet.'));
    } else {
      listHost.appendChild(
        createStateCard({
          state: 'empty',
          title: 'No matching roadmap or feature items',
          message: 'Clear the filter query or switch tabs.',
        }),
      );
    }
    return;
  }

  const promoteDoor = TwoWay<RoadmapEntry, ApiResponse<{ node?: StoreNode; error?: string }>>({
    id: 'roadmap.promote',
    label: 'Promote roadmap item to task',
    capabilities: ['store.write'],
    run: (item) =>
      host.api<{ node?: StoreNode; error?: string }>('/api/node', {
        body: {
          tags: ['task'],
          body: {
            title: item.title,
            body: item.detail,
            status: 'open',
            phase: item.phase || 'Roadmap',
            source_roadmap_id: item.id,
          },
        },
      }),
  });

  const buildRoadmapCard = (item: RoadmapEntry): HTMLElement => {
    const existingTask = taskBySource.get(item.id);
    const card = host.el('div', {
      class: 'w-card',
      'data-roadmap-id': item.id,
      'data-roadmap-kind': item.kind,
    });
    const top = host.el('div', { class: 'w-card-top' });
    const titleEl = host.el('strong', { style: 'flex:1;font-size:12px;' });
    appendInlineMarkdown(titleEl, item.title);
    top.appendChild(titleEl);
    if (item.phase) top.appendChild(createBadge(item.phase));
    top.appendChild(
      createBadge(item.kind === 'feature' ? 'Shipped' : item.status || 'Planned', {
        variant: 'state',
        state: item.kind === 'feature' ? 'done' : item.status || 'open',
      }),
    );
    card.appendChild(top);
    if (item.detail) {
      const detailEl = host.el('div', { class: 'w-muted' });
      appendInlineMarkdown(detailEl, item.detail);
      card.appendChild(detailEl);
    }
    if (item.kind === 'roadmap') {
      const actions = host.el('div', { class: 'w-card-actions' });
      if (existingTask) {
        const openBtn = host.el(
          'button',
          { type: 'button', class: 'imp-btn', 'data-action': 'open-promoted-task' },
          `Open Task (${existingTask.id})`,
        );
        openBtn.onclick = () => {
          void jumpToNodeInWork(host, ctx, existingTask.id);
        };
        actions.appendChild(openBtn);
      } else {
        const promoBtn = host.el(
          'button',
          {
            type: 'button',
            class: 'imp-btn is-primary w-btn-primary',
            'data-action': 'promote-to-task',
          },
          'Promote to Task',
        );
        promoBtn.onclick = async () => {
          promoBtn.disabled = true;
          const outcome = await propose(promoteDoor, item);
          promoBtn.disabled = false;
          if (!outcome.ok) return;
          const res = outcome.value;
          if (!res.ok) {
            host.toast(res.data?.error || 'Promote failed', 'err');
            return;
          }
          host.toast(`Promoted to task: ${item.title}`, 'ok');
          const nid = res.data?.node?.id;
          if (nid) {
            await ctx.emit('pane.select', { window: ctx.win.id, pane: ctx.win.active_pane || 'p2', node_id: nid }, 10);
          }
        };
        actions.appendChild(promoBtn);
      }
      card.appendChild(actions);
    }
    return card;
  };

  const initialCap = 2;
  const deferTail = filtered.length > initialCap && typeof window !== 'undefined';
  const syncItems = deferTail ? filtered.slice(0, initialCap) : filtered;
  const initFrag = document.createDocumentFragment();
  for (const item of syncItems) initFrag.appendChild(buildRoadmapCard(item));
  listHost.appendChild(initFrag);

  if (deferTail) {
    let timerId = 0;
    let cancelled = false;
    roadmapChunkCancelByHost.set(listHost, () => {
      cancelled = true;
      if (timerId) window.clearTimeout(timerId);
      timerId = 0;
    });
    const appendChunk = (start: number): void => {
      if (cancelled) return;
      if (!listHost.isConnected) {
        roadmapListSigByHost.delete(listHost);
        roadmapFastKeyByHost.delete(listHost);
        roadmapChunkCancelByHost.delete(listHost);
        return;
      }
      const paneBody = listHost.closest<HTMLElement>('.pane-body');
      if (paneBody && !isPaneBodyVisible(paneBody)) {
        roadmapListSigByHost.delete(listHost);
        roadmapFastKeyByHost.delete(listHost);
        paneBody.dataset.impDeferredDirty = '1';
        roadmapChunkCancelByHost.delete(listHost);
        return;
      }
      const end = Math.min(filtered.length, start + 4);
      const frag = document.createDocumentFragment();
      for (let i = start; i < end; i++) frag.appendChild(buildRoadmapCard(filtered[i]));
      listHost.appendChild(frag);
      if (end < filtered.length) {
        timerId = window.setTimeout(() => {
          timerId = 0;
          appendChunk(end);
        }, 20);
      } else {
        roadmapChunkCancelByHost.delete(listHost);
      }
    };
    timerId = window.setTimeout(() => {
      timerId = 0;
      appendChunk(initialCap);
    }, 120);
  }
}

export function renderRoadmapPane(
  host: ImpromptuHostAdapter,
  body: HTMLElement,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
): void {
  if (deferHiddenPaneRender(body, () => host.rerender())) {
    const existingList = body.querySelector<HTMLElement>('[data-roadmap-list]');
    if (existingList) {
      roadmapChunkCancelByHost.get(existingList)?.();
      roadmapChunkCancelByHost.delete(existingList);
    }
    return;
  }
  const st = host.state();
  const state = roadmapState.get(pane.id) || { tab: 'all', query: '' };
  roadmapState.set(pane.id, state);
  const hasEntries = collectRoadmapEntries(st).length > 0;
  const roadmapCacheKey = storePaneCacheKey(st, pane.id, ctx);
  const cachedRoadmap = roadmapCacheByPaneId.get(roadmapCacheKey);
  if (cachedRoadmap) cachedRoadmap.ctx = ctx;
  const mounted =
    body.dataset.roadmapMounted === '1' && Boolean(body.querySelector('[data-roadmap-list]'));
  if (mounted) {
    const listHost = body.querySelector<HTMLElement>('[data-roadmap-list]')!;
    const wrapEl = body.querySelector<HTMLElement>('[data-widget="roadmap"]');
    if (wrapEl) {
      if (hasEntries) {
        if (wrapEl.hasAttribute('data-empty-pane')) wrapEl.removeAttribute('data-empty-pane');
      } else if (wrapEl.getAttribute('data-empty-pane') !== '1') {
        wrapEl.setAttribute('data-empty-pane', '1');
      }
    }
    renderRoadmapList(host, listHost, state, ctx);
    if (!hasEntries) scheduleEmptyPaneAutoCollapse(body, pane);
    return;
  }

  if (cachedRoadmap && cachedRoadmap.paneState === state) {
    body.dataset.roadmapMounted = '1';
    body.dataset.preserveDom = pane.kind || 'roadmap';
    if (hasEntries) cachedRoadmap.wrap.removeAttribute('data-empty-pane');
    else cachedRoadmap.wrap.setAttribute('data-empty-pane', '1');
    if (cachedRoadmap.search.value !== state.query) cachedRoadmap.search.value = state.query;
    cachedRoadmap.syncTabs(state.tab);
    if (cachedRoadmap.wrap.parentElement !== body) {
      body.replaceChildren(cachedRoadmap.wrap);
    }
    renderRoadmapList(host, cachedRoadmap.listHost, state, cachedRoadmap.ctx);
    if (!hasEntries) scheduleEmptyPaneAutoCollapse(body, pane);
    return;
  }

  body.dataset.roadmapMounted = '1';
  body.dataset.preserveDom = pane.kind || 'roadmap';
  body.innerHTML = '';

  const wrap = host.el('div', { class: 'w-stack', 'data-widget': 'roadmap' });
  if (!hasEntries) wrap.setAttribute('data-empty-pane', '1');
  const hdr = host.el('div', { class: 'w-view-hdr' });
  const listHost = host.el('div', { class: 'w-list', 'data-roadmap-list': '1' });

  const tabs: Array<{ id: 'all' | 'roadmap' | 'feature'; label: string }> = [
    { id: 'all', label: 'All' },
    { id: 'roadmap', label: 'Roadmap' },
    { id: 'feature', label: 'Shipped' },
  ];
  const tabNav = host.el('div', {
    class: 'w-pill-row',
    role: 'group',
    'aria-label': 'Roadmap filter',
  });
  const tabBtns: HTMLButtonElement[] = [];
  const syncTabs = (activeId: RoadmapPaneState['tab']): void => {
    for (const btn of tabBtns) {
      const isAct = btn.dataset.roadmapTab === activeId;
      btn.classList.toggle('active', isAct);
      btn.setAttribute('aria-pressed', isAct ? 'true' : 'false');
    }
  };
  const search = host.el('input', {
    type: 'search',
    placeholder: 'Filter roadmap…',
    'aria-label': 'Filter roadmap / features',
    value: state.query,
    style: 'margin-left:auto;min-width:112px;flex:1;max-width:220px;',
  }) as HTMLInputElement;
  const roadmapEntry = { wrap, listHost, search, syncTabs, paneState: state, ctx };
  for (const t of tabs) {
    const isAct = state.tab === t.id;
    const btn = host.el(
      'button',
      {
        type: 'button',
        class: `w-pill-btn${isAct ? ' active' : ''}`,
        'data-tab-id': t.id,
        'data-roadmap-tab': t.id,
        'aria-pressed': isAct ? 'true' : 'false',
      },
      t.label,
    ) as HTMLButtonElement;
    btn.onclick = () => {
      if (state.tab === t.id) return;
      state.tab = t.id;
      syncTabs(t.id);
      renderRoadmapList(host, listHost, state, roadmapEntry.ctx);
    };
    tabBtns.push(btn);
    tabNav.appendChild(btn);
  }
  tabNav.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.key !== 'ArrowLeft' && ev.key !== 'ArrowRight' && ev.key !== 'Home' && ev.key !== 'End') return;
    const idx = tabBtns.findIndex((b) => b.dataset.roadmapTab === state.tab);
    if (idx < 0) return;
    ev.preventDefault();
    const nextIdx =
      ev.key === 'Home'
        ? 0
        : ev.key === 'End'
          ? tabBtns.length - 1
          : (idx + (ev.key === 'ArrowRight' ? 1 : -1) + tabBtns.length) % tabBtns.length;
    const nextBtn = tabBtns[nextIdx];
    if (nextBtn) {
      nextBtn.click();
      nextBtn.focus();
    }
  });

  search.oninput = () => {
    state.query = search.value;
    renderRoadmapList(host, listHost, state, roadmapEntry.ctx);
  };

  hdr.append(tabNav, search);
  wrap.append(hdr, listHost);
  setBoundedCache(roadmapCacheByPaneId, roadmapCacheKey, roadmapEntry);
  body.appendChild(wrap);
  renderRoadmapList(host, listHost, state, roadmapEntry.ctx);
  if (!hasEntries) scheduleEmptyPaneAutoCollapse(body, pane);
}
