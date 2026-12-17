import {
  appendInlineMarkdown,
  createBadge,
  createItemRow,
  createSection,
  createStateCard,
  createStatusDot,
  deferHiddenPaneRender,
  deriveNodeHeadline as deriveNodeHeadlineCore,
  deriveNodeSubtitle as deriveNodeSubtitleCore,
  humanizeNodeStatus as humanizeNodeStatusCore,
  renderPostMarkdown,
  stripRawNodeId,
} from '@imp/components';
import {TwoWay, propose} from '@imp/doors';
import type {ImpromptuHostAdapter, NodesScope} from './types';

function sessionWindows(ctx: TmuxWidgetContext | undefined): TmuxWindowRef[] {
  if (ctx?.sess?.windows?.length) return ctx.sess.windows;
  const st = ctx?.state as
    | {active_session?: string; sessions?: TmuxSessionRef[]}
    | undefined;
  const sess =
    st?.sessions?.find((s) => s.id === st.active_session) || st?.sessions?.[0];
  return sess?.windows || [];
}

function findPaneInSession(
  host: ImpromptuHostAdapter,
  ctx: TmuxWidgetContext | undefined,
  kinds: string[],
): {winId: string; paneId: string} | null {
  const wins = sessionWindows(ctx);
  for (const kind of kinds) {
    for (const w of wins) {
      const hit = host.extractPanes(w.root).find((p) => p.kind === kind);
      if (hit) return {winId: w.id, paneId: hit.id};
    }
  }
  return null;
}

export async function jumpToNodeInWork(
  host: ImpromptuHostAdapter,
  ctx: TmuxWidgetContext,
  nodeId: string,
): Promise<void> {
  const curHasDetail = host
    .extractPanes(ctx.win?.root)
    .find((p) => p.kind === 'node-detail');
  const dest = curHasDetail
    ? {winId: ctx.win.id, paneId: curHasDetail.id}
    : findPaneInSession(host, ctx, ['node-detail', 'nodes']);
  if (dest && ctx.win?.id !== dest.winId) {
    await ctx.runCmd({cmd: 'select-window', target: dest.winId});
  }
  await ctx.emit(
    'pane.select',
    {
      window: dest?.winId || ctx.win.id,
      pane: dest?.paneId || 'p2',
      node_id: nodeId,
    },
    10,
  );
}

const CATALOG_TAGS = new Set([
  'window',
  'health',
  'feature',
  'roadmap',
  'project',
]);
const CATALOG_NODE_IDS = new Set(['impromptu-health', 'impromptu-roadmap']);
const NON_TODO_BADGE_TAGS = new Set(['report', 'review', 'post']);

function nodeTags(n: StoreNode): string[] {
  return Array.isArray(n.tags) ? n.tags : [];
}

function primaryNodeTag(n: StoreNode, fallback = ''): string {
  const tags = nodeTags(n);
  return tags.find((t) => Boolean(t) && stripRawNodeId(t) === t) || fallback;
}

function nodeScopeClassify(n: StoreNode): 'work' | 'catalog' {
  return CATALOG_NODE_IDS.has(n.id) ||
    nodeTags(n).some((t) => CATALOG_TAGS.has(t))
    ? 'catalog'
    : 'work';
}

function nodeStatusText(n: StoreNode): string {
  const b = n.body && typeof n.body === 'object' ? n.body : {};
  return String(b.status || n.status || 'open')
    .trim()
    .toLowerCase();
}

function nodeDependencies(
  nodeId: string,
  nodes: StoreNode[] | undefined,
  edges: StoreEdge[] | undefined,
  nodeMap?: Map<string, StoreNode>,
): Array<{
  id: string;
  node: StoreNode | null;
  status: string;
  resolved: boolean;
}> {
  if (!nodeId || !Array.isArray(edges) || !edges.length) return [];
  const selfDst = `node:${nodeId}`;
  const seen = new Set<string>();
  for (const e of edges) {
    const pid =
      e.kind === 'depends_on' && e.src === nodeId && e.dst.startsWith('node:')
        ? e.dst.slice(5)
        : e.kind === 'blocks' && e.dst === selfDst
          ? e.src
          : '';
    if (pid) seen.add(pid);
  }
  if (!seen.size) return [];
  const byId =
    nodeMap ??
    new Map((nodes || []).filter((n) => !n.deleted).map((n) => [n.id, n]));
  return Array.from(seen, (id) => {
    const node = byId.get(id) || null;
    const status = node ? nodeStatusText(node) : 'missing';
    return {id, node, status, resolved: status === 'done'};
  });
}

function humanizeStatusLabel(host: ImpromptuHostAdapter, raw: string): string {
  const fmt = host.nodeFormatter();
  return fmt ? fmt.humanizeNodeStatus(raw) : humanizeNodeStatusCore(raw);
}

function stripUiContextFooter(raw: string): string {
  return raw.replace(/(?:\r?\n)*\s*\[ui_context:[^\]]*\]\s*$/gi, '').trimEnd();
}

function deriveNodeHeadline(host: ImpromptuHostAdapter, n: StoreNode): string {
  const fmt = host.nodeFormatter();
  const raw = fmt ? fmt.deriveNodeHeadline(n) : deriveNodeHeadlineCore(n);
  return (
    stripRawNodeId(stripUiContextFooter(raw)) ||
    `Untitled ${primaryNodeTag(n, 'item')}`
  );
}

function deriveNodeSubtitle(
  host: ImpromptuHostAdapter,
  n: StoreNode,
  headline: string,
): string {
  if (nodeTags(n).some((t) => t.toLowerCase() === 'report')) {
    const b =
      n.body && typeof n.body === 'object'
        ? (n.body as Record<string, unknown>)
        : {};
    const snippetRaw = [
      b.summary,
      b.description,
      b.body,
      b.message,
      b.text,
    ].find((v) => typeof v === 'string' && v.trim());
    if (typeof snippetRaw === 'string') {
      const line = stripRawNodeId(
        stripUiContextFooter(snippetRaw).trim().split(/\r?\n/)[0].trim(),
      );
      if (line && line !== headline)
        return line.length > 100 ? `${line.slice(0, 99)}…` : line;
    }
  }
  const fmt = host.nodeFormatter();
  const sub = fmt
    ? fmt.deriveNodeSubtitle(n, headline)
    : deriveNodeSubtitleCore(n, headline);
  return stripRawNodeId(stripUiContextFooter(sub));
}

function isShortNodeRefText(text: string): boolean {
  return text.startsWith('#…') || text.startsWith('#...');
}

function normalizeAddTagLabels(root: HTMLElement): void {
  const containers = root.querySelectorAll<HTMLElement>(
    '[data-node-tags], [data-node-edges]',
  );
  for (const box of Array.from(containers)) {
    for (const el of Array.from(
      box.querySelectorAll<HTMLElement>(
        'button, .w-tag-add-btn, [data-action*="tag"]',
      ),
    )) {
      if ((el.textContent || '').trim() === '+ tag') el.textContent = '+ Tag';
    }
  }
}

function isDoneStatus(s: string): boolean {
  return [
    'done',
    'resolved',
    'closed',
    'completed',
    'archived',
    'cancelled',
    'canceled',
  ].includes(s);
}

function outstandingRank(s: string): number {
  if (s === 'blocked') return 0;
  if (s === 'in_progress' || s === 'active' || s === 'working') return 1;
  if (s === 'in_review' || s === 'review') return 2;
  if (s === 'todo' || s === 'open' || s === 'pending') return 3;
  return 4;
}

function sortOutstandingNodes(nodes: StoreNode[]): StoreNode[] {
  return [...nodes].sort((a, b) => {
    const ra = outstandingRank(nodeStatusText(a));
    const rb = outstandingRank(nodeStatusText(b));
    return ra !== rb ? ra - rb : (b.updated_at || 0) - (a.updated_at || 0);
  });
}

interface DerivedNodesIndex {
  len: number;
  allNodes: StoreNode[];
  nodeMap: Map<string, StoreNode>;
  rankedOutstanding: StoreNode[];
  openCount: number;
  activeCount: number;
  doneCount: number;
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

const derivedNodesCache = new WeakMap<StoreNode[], DerivedNodesIndex>();

function getDerivedNodesIndex(st: StoreState): DerivedNodesIndex {
  const raw = Array.isArray(st.nodes) ? st.nodes : [];
  const hit = derivedNodesCache.get(raw);
  if (hit && hit.len === raw.length) return hit;

  const allNodes: StoreNode[] = [];
  const nodeMap = new Map<string, StoreNode>();
  const outstandingWork: StoreNode[] = [];
  let openCount = 0;
  let activeCount = 0;
  let doneCount = 0;

  for (const n of raw) {
    if (n.deleted) continue;
    if (nodeTags(n).some((t) => INTERNAL_NON_WORK_TAGS.has(t))) continue;
    allNodes.push(n);
    nodeMap.set(n.id, n);
    if (nodeScopeClassify(n) === 'work') {
      const s = nodeStatusText(n);
      if (isDoneStatus(s)) {
        doneCount += 1;
      } else {
        outstandingWork.push(n);
        if (s === 'in_progress' || s === 'active' || s === 'working')
          activeCount += 1;
        else openCount += 1;
      }
    }
  }

  const rankedOutstanding = sortOutstandingNodes(outstandingWork);
  const idx: DerivedNodesIndex = {
    len: raw.length,
    allNodes,
    nodeMap,
    rankedOutstanding,
    openCount,
    activeCount,
    doneCount,
  };
  derivedNodesCache.set(raw, idx);
  return idx;
}

function setRowSelected(row: HTMLElement, selected: boolean): void {
  row.classList.toggle('selected', selected);
  const trigger = row.querySelector<HTMLElement>('.imp-row-trigger');
  if (trigger && trigger.hasAttribute('aria-pressed')) {
    trigger.setAttribute('aria-pressed', selected ? 'true' : 'false');
  }
}

function activeTagBarSignature(body: HTMLElement): string {
  const bar = body.querySelector<HTMLElement>('[data-tags-bar="nodes"]');
  if (!bar) return '';
  const active = bar.querySelectorAll<HTMLElement>('.active');
  if (!active.length) return '';
  return Array.from(active, (el) => el.textContent || '').join('|');
}

function resolveDetailTarget(
  pane: TmuxPane,
  st: StoreState,
  idx: DerivedNodesIndex,
): StoreNode | undefined {
  const want =
    pane.spec && typeof pane.spec.node_id === 'string' ? pane.spec.node_id : '';
  let target = want
    ? idx.nodeMap.get(want) || (st.nodes || []).find((n) => n.id === want)
    : undefined;
  if (!target) {
    target = idx.rankedOutstanding[0] || idx.allNodes[0];
  }
  return target;
}

function reconcileListChildrenInPlace(
  listEl: HTMLElement,
  desired: Element[],
): void {
  const desiredSet = new Set<Element>(desired);
  for (const ch of Array.from(listEl.children)) {
    if (!desiredSet.has(ch)) ch.remove();
  }
  for (let i = 0; i < desired.length; i += 1) {
    const target = desired[i];
    const atIdx = listEl.children[i] || null;
    if (atIdx !== target) listEl.insertBefore(target, atIdx);
  }
}

function storePaneCacheKey(
  st: StoreState,
  paneId: string,
  ctx?: TmuxWidgetContext,
): string {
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

interface NodesDecoratorCache {
  scopeBar: HTMLElement;
  scopeBarSig: string;
  scopePills: HTMLElement;
  scopeButtons: Map<NodesScope, HTMLButtonElement>;
  scopeCountsEl: HTMLElement;
  scopeNewBtn: HTMLButtonElement | null;
  cmpEl: HTMLElement | null;
  listSig: string;
  listFirstChild: Element | null;
  nodesRef: StoreNode[] | undefined;
  nodesLen: number;
  nodeTagsRef: StoreState['node_tags'] | undefined;
  tagsRef: StoreState['tags'] | undefined;
  selId: string;
  outstandingRows: Map<string, {sig: string; el: HTMLElement}>;
  chunkCancel: (() => void) | null;
  chunkComplete: boolean;
  paneId: string;
  winId: string;
  ctx: WidgetMountContext;
}

export function createNodesDecorator(
  host: ImpromptuHostAdapter,
): WidgetDecorator {
  const nodesScopeState = new Map<string, NodesScope>();
  const newNodeComposerOpen = new Map<string, boolean>();
  const decCacheByBody = new WeakMap<HTMLElement, NodesDecoratorCache>();
  const decCacheByPaneId = new Map<string, NodesDecoratorCache>();

  return {
    kind: 'nodes',
    id: 'impromptu-scope-nodes',
    priority: 20,
    beforeRender: (body: HTMLElement, pane: TmuxPane) => {
      const st = host.state();
      const specScope =
        pane.spec && typeof pane.spec.scope === 'string' ? pane.spec.scope : '';
      if (!nodesScopeState.has(pane.id)) {
        nodesScopeState.set(
          pane.id,
          specScope === 'outstanding'
            ? 'outstanding'
            : specScope === 'work'
              ? 'work'
              : 'all',
        );
      }
      const scope = nodesScopeState.get(pane.id) || 'all';
      if (body.dataset.impNodesScope !== scope)
        body.dataset.impNodesScope = scope;
      if (body.dataset.impNodesOwned !== '1') body.dataset.impNodesOwned = '1';
      const hasTagActive = Boolean(
        (pane.spec &&
          typeof pane.spec.tag_filter === 'string' &&
          pane.spec.tag_filter) ||
        body.querySelector('[data-tags-bar="nodes"] .active'),
      );
      if (hasTagActive) {
        if (body.dataset.impNodesTagActive !== '1')
          body.dataset.impNodesTagActive = '1';
      } else if ('impNodesTagActive' in body.dataset) {
        delete body.dataset.impNodesTagActive;
      }
      const idx = getDerivedNodesIndex(st);
      const specNodeId =
        pane.spec && typeof pane.spec.node_id === 'string'
          ? pane.spec.node_id
          : '';
      return scope === 'outstanding' && !specNodeId && idx.rankedOutstanding[0]
        ? {
            ...pane,
            spec: {...(pane.spec || {}), node_id: idx.rankedOutstanding[0].id},
          }
        : pane;
    },
    afterBody: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      const st = host.state();
      const scope = nodesScopeState.get(pane.id) || 'all';
      if (body.dataset.impNodesScope !== scope)
        body.dataset.impNodesScope = scope;
      const idx = getDerivedNodesIndex(st);
      const {
        allNodes,
        nodeMap,
        rankedOutstanding,
        openCount,
        activeCount,
        doneCount,
      } = idx;
      const specNodeId =
        pane.spec && typeof pane.spec.node_id === 'string'
          ? pane.spec.node_id
          : '';

      const listEl = body.querySelector<HTMLElement>('.w-list');
      if (!listEl) return;

      const isNarrowMobile =
        typeof window !== 'undefined' && window.innerWidth <= 768;
      const cmpEl = body.querySelector<HTMLElement>('imp-composer');
      const cmpOpen =
        !isNarrowMobile || Boolean(newNodeComposerOpen.get(pane.id));
      if (cmpEl && cmpEl.hidden !== !cmpOpen) cmpEl.hidden = !cmpOpen;

      const paneCacheKey = storePaneCacheKey(st, pane.id);
      const existingCache =
        decCacheByBody.get(body) ?? decCacheByPaneId.get(paneCacheKey);
      if (existingCache) existingCache.cmpEl = cmpEl;
      const scopeBarSig = `${scope}:${openCount}:${activeCount}:${doneCount}:${isNarrowMobile ? 1 : 0}:${cmpOpen ? 1 : 0}`;
      let scopeBar = existingCache?.scopeBar;
      let scopePills = existingCache?.scopePills;
      let scopeButtons = existingCache?.scopeButtons;
      let scopeCountsEl = existingCache?.scopeCountsEl;
      let scopeNewBtn = existingCache?.scopeNewBtn ?? null;
      if (!scopeBar || !scopePills || !scopeButtons || !scopeCountsEl) {
        body
          .querySelectorAll('[data-nodes-scope-bar]')
          .forEach((el) => el.remove());
        scopeBar = host.el('div', {
          class: 'w-view-hdr',
          'data-nodes-scope-bar': scope,
        });
        scopePills = host.el('div', {class: 'w-pill-row'});
        scopeButtons = new Map<NodesScope, HTMLButtonElement>();
        const scopes: Array<{id: NodesScope; label: string}> = [
          {id: 'outstanding', label: 'Outstanding'},
          {id: 'work', label: 'Work'},
          {id: 'all', label: 'All'},
          {id: 'task', label: 'Tasks'},
          {id: 'catalog', label: 'Catalog'},
        ];
        for (const opt of scopes) {
          const btn = host.el(
            'button',
            {
              type: 'button',
              class: `w-pill-btn${scope === opt.id ? ' active' : ''}`,
              'data-scope': opt.id,
            },
            opt.label,
          ) as HTMLButtonElement;
          btn.onclick = () => {
            nodesScopeState.set(pane.id, opt.id);
            host.rerender();
          };
          scopeButtons.set(opt.id, btn);
          scopePills.appendChild(btn);
        }
        scopeCountsEl = host.el('span', {
          class: 'w-muted imp-num w-nodes-counts',
          style: 'margin-left:auto;',
        });
        scopeBar.append(scopePills, scopeCountsEl);
      }

      const countsText =
        scope === 'outstanding'
          ? `${host.fmtNumber(openCount + activeCount)} outstanding · ${host.fmtNumber(doneCount)} done`
          : `${host.fmtNumber(openCount)} open · ${host.fmtNumber(activeCount)} active · ${host.fmtNumber(doneCount)} done`;
      if (
        !existingCache ||
        existingCache.scopeBarSig !== scopeBarSig ||
        scopeBar.childElementCount === 0
      ) {
        if (scopeBar.getAttribute('data-nodes-scope-bar') !== scope) {
          scopeBar.setAttribute('data-nodes-scope-bar', scope);
        }
        for (const [optId, btn] of scopeButtons.entries()) {
          btn.classList.toggle('active', scope === optId);
        }
        if (scopeCountsEl.textContent !== countsText) {
          scopeCountsEl.textContent = countsText;
        }
        const wantToggle = Boolean(isNarrowMobile && cmpEl);
        if (wantToggle && cmpEl) {
          if (!scopeNewBtn) {
            scopeNewBtn = host.el(
              'button',
              {
                type: 'button',
                class: `w-pill-btn${cmpOpen ? ' active' : ''}`,
                'data-action': 'toggle-new-node',
                'aria-expanded': cmpOpen ? 'true' : 'false',
              },
              cmpOpen ? '× New' : '+ New',
            ) as HTMLButtonElement;
          } else {
            scopeNewBtn.classList.toggle('active', cmpOpen);
            scopeNewBtn.setAttribute(
              'aria-expanded',
              cmpOpen ? 'true' : 'false',
            );
            const nextLbl = cmpOpen ? '× New' : '+ New';
            if (scopeNewBtn.textContent !== nextLbl)
              scopeNewBtn.textContent = nextLbl;
          }
          scopeNewBtn.onclick = () => {
            const next = !newNodeComposerOpen.get(pane.id);
            newNodeComposerOpen.set(pane.id, next);
            const liveCmp =
              decCacheByPaneId.get(paneCacheKey)?.cmpEl ??
              scopeBar?.parentElement?.querySelector<HTMLElement>(
                'imp-composer',
              ) ??
              null;
            if (liveCmp) liveCmp.hidden = !next;
            scopeNewBtn!.textContent = next ? '× New' : '+ New';
            scopeNewBtn!.classList.toggle('active', next);
            scopeNewBtn!.setAttribute('aria-expanded', next ? 'true' : 'false');
            if (next && liveCmp)
              liveCmp.querySelector<HTMLElement>('input, textarea')?.focus();
          };
          if (scopeNewBtn.parentElement !== scopeBar)
            scopeBar.appendChild(scopeNewBtn);
        } else if (scopeNewBtn && scopeNewBtn.parentElement === scopeBar) {
          scopeNewBtn.remove();
          scopeNewBtn = null;
        }
      }
      const anchor = body.querySelector('[data-tags-bar="nodes"]') || listEl;
      for (const stale of Array.from(
        body.querySelectorAll('[data-nodes-scope-bar]'),
      )) {
        if (stale !== scopeBar) stale.remove();
      }
      if (
        scopeBar.parentElement !== body ||
        scopeBar.nextElementSibling !== anchor
      ) {
        body.insertBefore(scopeBar, anchor);
      }

      const multiStore =
        Array.isArray(st.mounted_stores) && st.mounted_stores.length > 1;
      const specTagFilter =
        pane.spec && typeof pane.spec.tag_filter === 'string'
          ? pane.spec.tag_filter
          : '';
      const hasTagFilter = Boolean(specTagFilter);
      const tagBarSig = activeTagBarSignature(body);
      const hasTags = host.tagSupport() ? 1 : 0;
      const listSig = `${scope}:${specTagFilter}:${tagBarSig}:${hasTags}:${multiStore ? 1 : 0}:${(st.mounted_stores || []).length}:${(st.node_tags || []).length}:${(st.tags || []).length}`;
      const selId =
        scope === 'outstanding' && !hasTagFilter
          ? specNodeId ||
            (rankedOutstanding[0] && rankedOutstanding[0].id) ||
            ''
          : specNodeId;

      const cache: NodesDecoratorCache = existingCache ?? {
        scopeBar,
        scopeBarSig,
        scopePills,
        scopeButtons,
        scopeCountsEl,
        scopeNewBtn,
        cmpEl,
        listSig: '',
        listFirstChild: null,
        nodesRef: undefined,
        nodesLen: -1,
        nodeTagsRef: undefined,
        tagsRef: undefined,
        selId: '',
        outstandingRows: new Map(),
        chunkCancel: null,
        chunkComplete: true,
        paneId: pane.id,
        winId: ctx.win.id,
        ctx,
      };
      cache.scopeBar = scopeBar;
      cache.scopeBarSig = scopeBarSig;
      cache.scopePills = scopePills;
      cache.scopeButtons = scopeButtons;
      cache.scopeCountsEl = scopeCountsEl;
      cache.scopeNewBtn = scopeNewBtn;
      cache.cmpEl = cmpEl;
      cache.paneId = pane.id;
      cache.winId = ctx.win.id;
      cache.ctx = ctx;

      const rawLen = Array.isArray(st.nodes) ? st.nodes.length : 0;
      const canFastSelectOnly = Boolean(
        existingCache &&
        cache.listSig === listSig &&
        cache.nodesRef === st.nodes &&
        cache.nodesLen === rawLen &&
        cache.nodeTagsRef === st.node_tags &&
        cache.tagsRef === st.tags &&
        listEl.childElementCount > 0 &&
        cache.listFirstChild === listEl.firstElementChild,
      );

      if (canFastSelectOnly) {
        if (cache.selId !== selId) {
          cache.selId = selId;
          for (const ch of Array.from(listEl.children)) {
            if (ch instanceof HTMLElement && ch.tagName === 'IMP-ROW') {
              setRowSelected(ch, ch.dataset.nodeId === selId);
            }
          }
        }
        decCacheByBody.set(body, cache);
        return;
      }

      const wasChunkIncomplete = Boolean(
        existingCache && !existingCache.chunkComplete,
      );
      if (cache.chunkCancel) {
        cache.chunkCancel();
        cache.chunkCancel = null;
      }
      cache.chunkComplete = true;
      cache.listSig = listSig;
      cache.nodesRef = st.nodes;
      cache.nodesLen = rawLen;
      cache.nodeTagsRef = st.node_tags;
      cache.tagsRef = st.tags;
      cache.selId = selId;

      const tagSup = host.tagSupport();
      const rowById = new Map<string, HTMLElement>();
      let visibleCount = 0;

      const humanizeExistingRow = (row: HTMLElement, node: StoreNode): void => {
        const rowHumanSig = `${node.version || 0}:${node.store_id || ''}:${multiStore ? 1 : 0}`;
        if (row.dataset.impHumanized !== rowHumanSig) {
          const ttl = row.querySelector<HTMLElement>('.imp-row-title');
          const humanTitle = deriveNodeHeadline(host, node);
          const humanSub = deriveNodeSubtitle(host, node, humanTitle);
          if (ttl && ttl.dataset.impMdRaw !== humanTitle) {
            ttl.replaceChildren();
            appendInlineMarkdown(ttl, humanTitle);
            ttl.dataset.impMdRaw = humanTitle;
          }
          const subEl = row.querySelector<HTMLElement>('.imp-row-sub');
          if (humanSub) {
            if (subEl) {
              if (subEl.dataset.impMdRaw !== humanSub) {
                subEl.replaceChildren();
                appendInlineMarkdown(subEl, humanSub);
                subEl.dataset.impMdRaw = humanSub;
              }
            } else {
              const surface =
                row.querySelector<HTMLElement>('.imp-row-surface') || row;
              const extraEl = surface.querySelector<HTMLElement>(
                ':scope > .imp-row-extra',
              );
              const newSub = host.el('div', {class: 'imp-row-sub'});
              appendInlineMarkdown(newSub, humanSub);
              newSub.dataset.impMdRaw = humanSub;
              if (extraEl) surface.insertBefore(newSub, extraEl);
              else surface.appendChild(newSub);
            }
          } else if (subEl) {
            subEl.remove();
          }
          const statusLower = nodeStatusText(node);
          if (
            nodeTags(node).some((t) =>
              NON_TODO_BADGE_TAGS.has(t.toLowerCase()),
            ) &&
            ['open', 'todo'].includes(statusLower)
          ) {
            for (const b of Array.from(
              row.querySelectorAll<HTMLElement>('imp-badge, .imp-badge'),
            )) {
              const txt = (b.textContent || '').trim().toLowerCase();
              if (txt === 'to do' || txt === 'open') {
                b.hidden = true;
                b.style.display = 'none';
              }
            }
          }
          normalizeAddTagLabels(row);
          if (multiStore && node.store_id) {
            const top = row.querySelector('.imp-row-top');
            const spacer = top && top.querySelector('.imp-spacer');
            if (top && !row.querySelector('[data-store-badge]')) {
              const sb = createBadge(`@${node.store_id}`);
              sb.setAttribute('data-store-badge', node.store_id);
              if (spacer) top.insertBefore(sb, spacer);
              else top.appendChild(sb);
            }
          }
          row.dataset.impHumanized = rowHumanSig;
        }

        if (selId) setRowSelected(row, node.id === selId);
      };

      for (const ch of Array.from(listEl.children)) {
        if (!(ch instanceof HTMLElement) || ch.tagName !== 'IMP-ROW') continue;
        const row = ch;
        let nid = row.dataset.nodeId || '';
        if (!nid) {
          const ttl = row.querySelector('.imp-row-title');
          nid = ttl && ttl.textContent ? ttl.textContent.trim() : '';
        }
        const node = nid ? nodeMap.get(nid) : undefined;
        if (!node) continue;
        row.dataset.nodeId = node.id;
        rowById.set(node.id, row);
      }

      const buildNodeRow = (
        n: StoreNode,
        targetMap: Map<string, {sig: string; el: HTMLElement}>,
        prevOutRows?: Map<string, {sig: string; el: HTMLElement}>,
      ): HTMLElement | null => {
        const b = n.body && typeof n.body === 'object' ? n.body : {};
        const stText = String(b.status || n.status || 'open');
        const outSig = `${n.version || 0}:${stText}:${n.store_id || ''}:${multiStore ? 1 : 0}`;
        let row = rowById.get(n.id);
        if (row) {
          humanizeExistingRow(row, n);
        } else {
          const cachedOut = (prevOutRows ?? cache.outstandingRows).get(n.id);
          if (cachedOut && cachedOut.sig === outSig) {
            row = cachedOut.el;
            setRowSelected(row, n.id === cache.selId);
          } else {
            const humanTitle = deriveNodeHeadline(host, n);
            const humanSub = deriveNodeSubtitle(host, n, humanTitle);
            const hideTodo =
              nodeTags(n).some((t) =>
                NON_TODO_BADGE_TAGS.has(t.toLowerCase()),
              ) && ['open', 'todo'].includes(stText.toLowerCase());
            const tags: HTMLElement[] = [
              createBadge(primaryNodeTag(n, 'task')),
            ];
            if (multiStore && n.store_id) {
              const sb = createBadge(`@${n.store_id}`);
              sb.setAttribute('data-store-badge', n.store_id);
              tags.push(sb);
            }
            row = createItemRow({
              selected: n.id === cache.selId,
              leading: createStatusDot(stText),
              title: humanTitle,
              tags,
              trailing: hideTodo
                ? undefined
                : createBadge(humanizeStatusLabel(host, stText), {
                    variant: 'state',
                    state: stText,
                  }),
              subtitle: humanSub || undefined,
              onClick: (e) => {
                e.stopPropagation();
                void cache.ctx.emit(
                  'pane.select',
                  {window: cache.winId, pane: cache.paneId, node_id: n.id},
                  10,
                );
              },
            });
            const rowTitleEl = row.querySelector<HTMLElement>('.imp-row-title');
            if (rowTitleEl) {
              rowTitleEl.replaceChildren();
              appendInlineMarkdown(rowTitleEl, humanTitle);
              rowTitleEl.dataset.impMdRaw = humanTitle;
            }
            const rowSubEl = row.querySelector<HTMLElement>('.imp-row-sub');
            if (rowSubEl && humanSub) {
              rowSubEl.replaceChildren();
              appendInlineMarkdown(rowSubEl, humanSub);
              rowSubEl.dataset.impMdRaw = humanSub;
            }
            row.dataset.nodeId = n.id;
            row.dataset.impHumanized = `${n.version || 0}:${n.store_id || ''}:${multiStore ? 1 : 0}`;
          }
        }
        targetMap.set(n.id, {sig: outSig, el: row});
        if (tagSup) {
          row.style.display = '';
          if (!tagSup.applyNodeRowTags(row, pane, n.id, st)) return null;
        } else if (row.dataset.tagFilteredOut === '1') {
          return null;
        }
        row.style.display = '';
        return row;
      };

      const renderNodeSlice = (
        sourceNodes: StoreNode[],
        ownedScope: string,
      ): void => {
        if (listEl.dataset.impOwnedScope !== ownedScope) {
          listEl.dataset.impOwnedScope = ownedScope;
        }
        const slice60 = sourceNodes.slice(0, 60);
        const initialCap = 4;
        const isFreshList = listEl.childElementCount === 0;
        const deferTail =
          (!existingCache || wasChunkIncomplete || isFreshList) &&
          slice60.length > initialCap &&
          typeof window !== 'undefined';
        const syncNodes = deferTail ? slice60.slice(0, initialCap) : slice60;
        visibleCount = 0;
        const desiredOut: Element[] = [];
        const prevOutRows = cache.outstandingRows;
        const nextOutRows = new Map<string, {sig: string; el: HTMLElement}>();
        cache.outstandingRows = nextOutRows;
        for (const n of syncNodes) {
          const row = buildNodeRow(n, nextOutRows, prevOutRows);
          if (row) {
            desiredOut.push(row);
            visibleCount += 1;
          }
        }
        if (visibleCount === 0) {
          const emptyEl = createStateCard({
            state: 'empty',
            title: `No nodes matching '${scope}' scope`,
            message: "Use Omni below to create a task or switch to 'All'.",
          });
          emptyEl.classList.add('w-scope-empty');
          desiredOut.push(emptyEl);
        }
        const cur = listEl.children;
        const sameOrder =
          cur.length === desiredOut.length &&
          desiredOut.every((el, i) => cur[i] === el);
        if (!sameOrder) {
          reconcileListChildrenInPlace(listEl, desiredOut);
        }
        if (deferTail) {
          cache.chunkComplete = false;
          let timerId = 0;
          let cancelled = false;
          cache.chunkCancel = () => {
            cancelled = true;
            if (timerId) window.clearTimeout(timerId);
            timerId = 0;
          };
          const appendChunk = (start: number): void => {
            if (cancelled || !listEl.isConnected || !body.isConnected) {
              cache.chunkCancel = null;
              return;
            }
            const end = Math.min(slice60.length, start + 8);
            const frag = document.createDocumentFragment();
            for (let i = start; i < end; i += 1) {
              const row = buildNodeRow(slice60[i], nextOutRows, prevOutRows);
              if (row) {
                frag.appendChild(row);
                visibleCount += 1;
              }
            }
            if (frag.childNodes.length) listEl.appendChild(frag);
            if (end < slice60.length) {
              timerId = window.setTimeout(() => {
                timerId = 0;
                appendChunk(end);
              }, 20);
            } else {
              cache.chunkComplete = true;
              cache.chunkCancel = null;
            }
          };
          timerId = window.setTimeout(() => {
            timerId = 0;
            appendChunk(initialCap);
          }, 120);
        }
      };

      if (scope === 'outstanding' && !hasTagFilter) {
        renderNodeSlice(rankedOutstanding, 'outstanding');
      } else {
        const scopeMatches = allNodes.filter((n) => {
          const isWork = nodeScopeClassify(n) === 'work';
          return scope === 'outstanding'
            ? isWork && !isDoneStatus(nodeStatusText(n))
            : scope === 'work' && !hasTagFilter && n.id !== specNodeId
              ? isWork
              : scope === 'task'
                ? nodeTags(n).includes('task')
                : scope === 'catalog'
                  ? !isWork
                  : true;
        });
        if (!hasTagFilter) {
          renderNodeSlice(scopeMatches, scope);
        } else {
          if (listEl.dataset.impOwnedScope !== scope)
            listEl.dataset.impOwnedScope = scope;
          visibleCount = 0;
          const desiredScope: Element[] = [];
          const nextScopeRows = new Map<
            string,
            {sig: string; el: HTMLElement}
          >();
          for (const n of scopeMatches) {
            const row = buildNodeRow(n, nextScopeRows);
            if (row) {
              desiredScope.push(row);
              visibleCount += 1;
              if (visibleCount >= 60) break;
            }
          }
          cache.outstandingRows = nextScopeRows;
          if (visibleCount === 0) {
            const emptyEl = createStateCard({
              state: 'empty',
              title: `No nodes matching '${scope}' scope`,
              message: "Use Omni below to create a task or switch to 'All'.",
            });
            emptyEl.classList.add('w-scope-empty');
            desiredScope.push(emptyEl);
          }
          const cur = listEl.children;
          const sameOrder =
            cur.length === desiredScope.length &&
            desiredScope.every((el, i) => cur[i] === el);
          if (!sameOrder) {
            reconcileListChildrenInPlace(listEl, desiredScope);
          }
        }
      }

      cache.listFirstChild = listEl.firstElementChild;
      decCacheByBody.set(body, cache);
      setBoundedCache(decCacheByPaneId, paneCacheKey, cache);
    },
  };
}

export function createNodeDetailDecorator(
  host: ImpromptuHostAdapter,
): WidgetDecorator {
  const detailSigByBody = new WeakMap<HTMLElement, string>();
  const detailElsByBody = new WeakMap<
    HTMLElement,
    {hdr: Element | null; kv: Element | null}
  >();
  const detailExtrasCacheByPaneId = new Map<
    string,
    {sig: string; extras: HTMLElement[]}
  >();
  const statusDoor = TwoWay<
    {target: StoreNode; body: Record<string, unknown>; nextStatus: string},
    ApiResponse<{error?: string}>
  >({
    id: 'node.status',
    label: 'Update node status',
    capabilities: ['store.write'],
    run: ({target, body, nextStatus}) =>
      host.api<{error?: string}>('/api/node', {
        body: {
          id: target.id,
          tags: nodeTags(target),
          body: {...body, status: nextStatus},
          expected_version: target.version,
        },
      }),
  });

  return {
    kind: 'node-detail',
    id: 'impromptu-status-node-detail',
    priority: 20,
    beforeRender: (_body: HTMLElement, pane: TmuxPane) => {
      const st = host.state();
      const idx = getDerivedNodesIndex(st);
      const want =
        pane.spec && typeof pane.spec.node_id === 'string'
          ? pane.spec.node_id
          : '';
      const target = resolveDetailTarget(pane, st, idx);
      return target && target.id !== want
        ? {...pane, spec: {...(pane.spec || {}), node_id: target.id}}
        : pane;
    },
    afterBody: (body: HTMLElement, pane: TmuxPane) => {
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      const st = host.state();
      const idx = getDerivedNodesIndex(st);
      const target = resolveDetailTarget(pane, st, idx);
      if (!target) {
        detailSigByBody.delete(body);
        return;
      }

      const b =
        target.body && typeof target.body === 'object' ? target.body : {};
      const curStatus = nodeStatusText(target);
      const deps = nodeDependencies(target.id, st.nodes, st.edges, idx.nodeMap);
      const depsSig = deps
        .map(
          (d) =>
            `${d.id}:${d.status}:${d.resolved ? 1 : 0}:${d.node ? d.node.version || d.node.updated_at || '' : ''}`,
        )
        .join(',');
      const detailSig = `${target.id}|${target.version || 0}|${target.updated_at || 0}|${curStatus}|${depsSig}${target.version ? '' : `|${JSON.stringify(b)}`}`;
      const existingCtrl = body.querySelector<HTMLElement>(
        '[data-node-status-controls]',
      );
      const cachedEls = detailElsByBody.get(body);
      if (
        detailSigByBody.get(body) === detailSig &&
        existingCtrl?.getAttribute('data-node-status-controls') === target.id &&
        cachedEls?.hdr?.isConnected &&
        cachedEls?.kv?.isConnected
      ) {
        return;
      }
      const unwrappedPre = body.querySelector<HTMLElement>('.w-pre');
      const hasRawTitleRow = Array.from(
        body.querySelectorAll<HTMLElement>('imp-kv .imp-kv-row'),
      ).some(
        (r) =>
          (r.querySelector('.imp-kv-key')?.textContent || '')
            .trim()
            .toLowerCase() === 'title',
      );
      const hasDupShortRefBadge = Array.from(
        body.querySelectorAll<HTMLElement>(
          '.imp-toolbar imp-badge, .imp-toolbar .imp-badge',
        ),
      ).some((badge) => {
        const titleAttr = badge.getAttribute('title') || '';
        const text = (badge.textContent || '').trim();
        return titleAttr === target.id && isShortNodeRefText(text);
      });
      if (
        detailSigByBody.get(body) === detailSig &&
        existingCtrl?.getAttribute('data-node-status-controls') === target.id &&
        (!unwrappedPre || Boolean(unwrappedPre.closest('details'))) &&
        !hasRawTitleRow &&
        !hasDupShortRefBadge
      ) {
        detailElsByBody.set(body, {
          hdr: body.querySelector('.imp-toolbar'),
          kv: body.querySelector('imp-kv'),
        });
        return;
      }

      const hdrEl = body.querySelector<HTMLElement>('.imp-toolbar');
      const kvEl = body.querySelector<HTMLElement>('imp-kv');
      const detailCacheKey = storePaneCacheKey(st, pane.id);
      const cachedExtrasEntry = detailExtrasCacheByPaneId.get(detailCacheKey);
      if (
        cachedExtrasEntry &&
        cachedExtrasEntry.sig === detailSig &&
        kvEl?.dataset.impKvDecorated === detailSig &&
        hdrEl?.dataset.impHdrDecorated === detailSig
      ) {
        const insertPoint = kvEl || hdrEl;
        const alreadyMounted = cachedExtrasEntry.extras.every(
          (el) => el.parentElement === body,
        );
        if (!alreadyMounted) {
          body
            .querySelectorAll(
              '[data-node-status-controls], [data-node-desc], [data-node-deps], [data-node-steps]',
            )
            .forEach((el) => el.remove());
          if (insertPoint) {
            const frag = document.createDocumentFragment();
            for (const ex of cachedExtrasEntry.extras) frag.appendChild(ex);
            insertPoint.after(frag);
          }
        }
        detailSigByBody.set(body, detailSig);
        detailElsByBody.set(body, {hdr: hdrEl, kv: kvEl});
        return;
      }

      body
        .querySelectorAll(
          '[data-node-status-controls], [data-node-desc], [data-node-deps], [data-node-steps]',
        )
        .forEach((el) => el.remove());

      const statusRow = host.el('div', {
        class: 'w-pill-row',
        'data-node-status-controls': target.id,
      });
      for (const sOpt of [
        'todo',
        'in_progress',
        'in_review',
        'blocked',
        'done',
      ]) {
        const active =
          curStatus === sOpt || (sOpt === 'todo' && curStatus === 'open');
        const btn = host.el(
          'button',
          {
            type: 'button',
            class: `w-pill-btn${active ? ' active' : ''}`,
            'data-status-set': sOpt,
          },
          humanizeStatusLabel(host, sOpt),
        );
        btn.onclick = async () => {
          const outcome = await propose(statusDoor, {
            target,
            body: b,
            nextStatus: sOpt,
          });
          if (!outcome.ok) return;
          const res = outcome.value;
          host.toast(
            res.ok
              ? `${deriveNodeHeadline(host, target)} → ${humanizeStatusLabel(host, sOpt)}`
              : res.data?.error || 'Update failed',
            res.ok ? 'ok' : 'err',
          );
        };
        statusRow.appendChild(btn);
      }

      const pre = unwrappedPre;
      const insertPoint = kvEl || hdrEl;
      const extras: HTMLElement[] = [statusRow];
      const rawDesc = [b.description, b.summary, b.body].find(
        (v) => typeof v === 'string' && v.trim(),
      ) as string | undefined;
      const desc = rawDesc ? stripUiContextFooter(rawDesc) : '';
      if (desc) {
        const descEl = renderPostMarkdown(desc, {
          codeCopyButton: false,
          highlightCode: false,
          className: 'w-node-desc',
        });
        descEl.setAttribute('data-node-desc', target.id);
        descEl.style.fontSize = '12px';
        descEl.style.lineHeight = '1.45';
        extras.push(descEl);
      }
      if (deps.length) {
        const blocking = deps.filter((d) => !d.resolved).length;
        const readyLabel =
          blocking === 0 ? 'Ready' : `Blocked (${blocking}/${deps.length})`;
        const depList = host.el('div', {class: 'w-stack'});
        for (const d of deps) {
          depList.appendChild(
            createItemRow({
              leading: createStatusDot(d.status),
              title: d.node ? deriveNodeHeadline(host, d.node) : d.id,
              trailing: createBadge(humanizeStatusLabel(host, d.status), {
                variant: 'state',
                state: d.status,
              }),
            }),
          );
        }
        const depSec = createSection({
          title: 'Dependencies',
          count: host.fmtNumber(deps.length),
          badge: createBadge(readyLabel, {
            variant: 'state',
            state: blocking === 0 ? 'done' : 'blocked',
          }),
          content: depList,
        });
        depSec.setAttribute('data-node-deps', target.id);
        depSec.setAttribute(
          'data-node-readiness',
          blocking === 0 ? 'ready' : 'blocked',
        );
        extras.push(depSec);
      }
      const steps = Array.isArray(b.steps)
        ? b.steps
        : Array.isArray(b.acceptance)
          ? b.acceptance
          : [];
      if (steps.length) {
        const stepList = host.el('div', {class: 'w-stack'});
        for (const item of steps.slice(0, 10)) {
          const stepEl = host.el('div', {style: 'font-size:12px;'});
          stepEl.append('• ');
          appendInlineMarkdown(stepEl, String(item));
          stepList.appendChild(stepEl);
        }
        const sec = createSection({
          title: Array.isArray(b.steps) ? 'Steps' : 'Acceptance',
          count: host.fmtNumber(steps.length),
          content: stepList,
        });
        sec.setAttribute('data-node-steps', target.id);
        extras.push(sec);
      }
      if (insertPoint) {
        const frag = document.createDocumentFragment();
        for (const ex of extras) frag.appendChild(ex);
        insertPoint.after(frag);
      }
      if (pre && !pre.closest('details')) {
        const det = host.el('details', {class: 'w-muted'});
        const summary = host.el(
          'summary',
          {style: 'cursor:pointer;font-size:var(--imp-fs-xs,12px);'},
          'Raw JSON',
        );
        pre.parentNode?.insertBefore(det, pre);
        det.append(summary, pre);
      }
      let hasCopyIdRow = false;
      for (const kvRow of Array.from(
        body.querySelectorAll<HTMLElement>('imp-kv .imp-kv-row'),
      )) {
        const k = (kvRow.querySelector('.imp-kv-key')?.textContent || '')
          .trim()
          .toLowerCase();
        if (k === 'title') {
          kvRow.remove();
          continue;
        }
        if (k === 'id') {
          hasCopyIdRow = true;
          const valEl = kvRow.querySelector<HTMLElement>('.imp-kv-val');
          if (valEl && !valEl.querySelector('.w-copy-id-btn')) {
            const copyBtn = host.el(
              'button',
              {
                type: 'button',
                class: 'w-copy-id-btn',
                title: 'Click to copy node ID',
              },
              target.id,
            );
            copyBtn.onclick = () => {
              void navigator.clipboard?.writeText(target.id);
              host.toast(`Copied ${target.id}`, 'ok');
            };
            valEl.textContent = '';
            valEl.appendChild(copyBtn);
          }
        }
      }
      if (hasCopyIdRow) {
        for (const badge of Array.from(
          body.querySelectorAll<HTMLElement>(
            '.imp-toolbar imp-badge, .imp-toolbar .imp-badge',
          ),
        )) {
          const titleAttr = badge.getAttribute('title') || '';
          const text = (badge.textContent || '').trim();
          if (titleAttr === target.id && isShortNodeRefText(text)) {
            badge.remove();
          }
        }
      }
      normalizeAddTagLabels(body);
      if (kvEl) kvEl.dataset.impKvDecorated = detailSig;
      if (hdrEl) hdrEl.dataset.impHdrDecorated = detailSig;
      setBoundedCache(detailExtrasCacheByPaneId, detailCacheKey, {
        sig: detailSig,
        extras,
      });
      detailSigByBody.set(body, detailSig);
      detailElsByBody.set(body, {hdr: hdrEl, kv: kvEl});
    },
  };
}

/** Strip leaked `[ui_context: ...]` agent-routing footers in conversation panes before channel markdown loads. */
export function createConversationDecorator(
  host: ImpromptuHostAdapter,
): WidgetDecorator {
  const scannedBodies = new WeakMap<HTMLElement, string>();
  return {
    kind: 'conversation',
    id: 'impromptu-strip-conv-ui-context',
    priority: 20,
    afterBody: (body: HTMLElement) => {
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      for (const msgBody of Array.from(
        body.querySelectorAll<HTMLElement>('.w-conv-msg-body'),
      )) {
        const sig = `${msgBody.closest<HTMLElement>('[data-feed-sig]')?.dataset.feedSig || ''}:${msgBody.childElementCount}`;
        if (scannedBodies.get(msgBody) === sig) continue;
        scannedBodies.set(msgBody, sig);
        const raw = msgBody.textContent || '';
        if (!raw.includes('[ui_context:') && !raw.includes('[UI_CONTEXT:'))
          continue;
        // Strip trailing `[ui_context: ...]` agent routing metadata even before channel_markdown loads.
        if (msgBody.childElementCount === 0) {
          const cleaned = stripUiContextFooter(raw);
          if (cleaned !== raw) msgBody.textContent = cleaned;
          continue;
        }
        const walk = document.createTreeWalker(msgBody, NodeFilter.SHOW_TEXT);
        const textNodes: Text[] = [];
        let node: Node | null;
        while ((node = walk.nextNode())) {
          if (node.nodeType === Node.TEXT_NODE) textNodes.push(node as Text);
        }
        for (const tn of textNodes) {
          const tv = tn.nodeValue || '';
          if (tv.includes('[ui_context:') || tv.includes('[UI_CONTEXT:')) {
            const next = stripUiContextFooter(tv);
            if (next !== tv) tn.nodeValue = next;
          }
        }
      }
    },
  };
}
