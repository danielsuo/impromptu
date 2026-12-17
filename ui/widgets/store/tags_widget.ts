import {
  createBadge,
  createButton,
  createItemRow,
  createStateCard,
  createToolbar,
  deferHiddenPaneRender,
  isPaneBodyVisible,
  stripRawNodeId,
} from '@imp/components';
import type { StoreHostAdapter } from './types';

interface SimilarResponse {
  similar_nodes?: SimilarNodeHit[];
}

/** Formatted, human-readable presentation fields for a single `Similar nodes` row. */
export interface SimilarNodeDisplay {
  nodeId: string;
  label: string;
  tooltip: string;
  sharedTags: string[];
  badgeText: string;
  badgeTitle: string;
}

const INTERNAL_SIMILAR_TAGS = new Set([
  'state',
  'blob_ref',
  'ui_tmux_state',
  'onboarding_state',
  'ui_construct',
  'actor',
  'agent',
  'human',
  'model',
]);

const DETAIL_FALLBACK_EXCLUDED_TAGS = new Set([
  'actor',
  'agent',
  'human',
  'model',
  'message',
  'ui_tmux_state',
  'onboarding_state',
  'feedback',
  'state',
  'blob_ref',
]);

const SIMILAR_DOMAIN_LABELS: ReadonlyArray<readonly [string, string]> = [
  ['feedback', 'Feedback item'],
  ['goal', 'Untitled goal'],
  ['task', 'Untitled task'],
  ['decision', 'Untitled decision'],
  ['idea', 'Untitled idea'],
  ['report', 'Untitled report'],
  ['review', 'Untitled review'],
  ['runbook', 'Untitled runbook'],
  ['doc', 'Untitled doc'],
  ['knowledge', 'Knowledge item'],
  ['artifact', 'Untitled artifact'],
  ['note', 'Untitled note'],
  ['post', 'Untitled post'],
  ['message', 'Message'],
  ['project', 'Untitled project'],
  ['roadmap', 'Roadmap item'],
  ['feature', 'Feature item'],
];

const LEADING_BRACKET_PREFIX_RE = /^(?:\[[A-Za-z0-9][A-Za-z0-9_.:/|-]{0,80}\]\s*)+/;

function isCleanDisplayTag(tag: string): boolean {
  const t = String(tag || '').trim();
  return Boolean(t) && stripRawNodeId(t) === t;
}

function cleanSimilarTitle(raw: string, nodeId: string): string {
  const trimmed = String(raw || '').trim();
  if (!trimmed || trimmed === nodeId) return '';
  const firstLine =
    trimmed
      .replace(/\[AGENTS\.md:[^\]]+\]\s*/g, '')
      .replace(/(?:\r?\n)*\s*\[ui_context:[^\]]*\]\s*$/gi, '')
      .split(/\r?\n/)
      .map((l) => l.trim().replace(/^#+\s*/, ''))
      .find((l) => l.length > 0) || '';
  if (!firstLine || firstLine === nodeId) return '';
  let clean = stripRawNodeId(firstLine);
  if (!clean || clean === nodeId) return '';
  if (LEADING_BRACKET_PREFIX_RE.test(clean)) {
    clean = clean
      .replace(LEADING_BRACKET_PREFIX_RE, '')
      .replace(/^\s*(?:[-–—:|/·]\s*)+/, '')
      .trim();
    if (!clean) return '';
    clean = clean.charAt(0).toUpperCase() + clean.slice(1);
  } else {
    clean = clean.replace(/^\s*(?:[-–—:|/·]\s*)+/, '').trim();
  }
  return !clean || clean === nodeId ? '' : clean;
}

function fallbackSimilarDomainLabel(nodeId: string, tags: ReadonlySet<string>): string {
  const lowerId = nodeId.toLowerCase();
  if (lowerId.startsWith('task-fb-')) return 'Feedback task';
  if (lowerId.startsWith('fb-')) return 'Feedback item';
  if (lowerId.startsWith('art-')) return 'Untitled artifact';
  if (lowerId.startsWith('review-')) return 'Untitled review';
  if (lowerId.startsWith('post-')) return 'Untitled post';
  for (const [tag, label] of SIMILAR_DOMAIN_LABELS) {
    if (tags.has(tag)) return label;
  }
  return '';
}

/** Resolve a `/api/tags/similar` hit into a clean human-readable row, or `null` for internal/unresolvable nodes. */
export function resolveSimilarNodeDisplay(
  hit: SimilarNodeHit,
  storeNode: Pick<StoreNode, 'id' | 'title' | 'tags' | 'body' | 'deleted'> | null | undefined,
  extraTags: readonly string[] = [],
  fmtNum: (n: number) => string = (n) => String(n),
): SimilarNodeDisplay | null {
  const nodeId = String(hit?.node_id || '').trim();
  if (!nodeId || nodeId.startsWith('state:') || nodeId.startsWith('blob:')) return null;
  if (storeNode?.deleted) return null;

  const allTags = new Set<string>();
  const addTags = (arr: readonly string[] | undefined): void => {
    if (!Array.isArray(arr)) return;
    for (const t of arr) {
      const clean = String(t || '').trim().toLowerCase();
      if (clean) allTags.add(clean);
    }
  };
  addTags(hit.shared_tags);
  addTags(hit.tags);
  addTags(storeNode?.tags);
  addTags(extraTags);
  for (const t of allTags) {
    if (INTERNAL_SIMILAR_TAGS.has(t)) return null;
  }

  const sharedTags = (Array.isArray(hit.shared_tags) ? hit.shared_tags : [])
    .map((t) => String(t || '').trim())
    .filter(isCleanDisplayTag);

  const body =
    storeNode?.body && typeof storeNode.body === 'object'
      ? (storeNode.body as Record<string, unknown>)
      : {};
  const candidates: unknown[] = [
    body.title,
    storeNode?.title,
    hit.title,
    body.summary,
    body.text,
    body.content,
    body.description,
    body.body,
    body.message,
  ];
  let fullLabel = '';
  for (const cand of candidates) {
    if (typeof cand !== 'string') continue;
    const cleaned = cleanSimilarTitle(cand, nodeId);
    if (cleaned) {
      fullLabel = cleaned;
      break;
    }
  }
  if (!fullLabel) {
    const cleanId = stripRawNodeId(nodeId);
    if (cleanId && cleanId === nodeId) {
      fullLabel = cleanId;
    } else {
      const domain = fallbackSimilarDomainLabel(nodeId, allTags);
      if (domain) fullLabel = domain;
      else if (storeNode || sharedTags.length > 0) fullLabel = 'Related item';
      else return null;
    }
  }
  const label = fullLabel.length > 96 ? `${fullLabel.slice(0, 95)}…` : fullLabel;
  const pct = `${fmtNum(Math.round((Number.isFinite(hit.score) ? hit.score : 0) * 100))}%`;
  const previewTags = sharedTags.slice(0, 2);
  const overflowCount = sharedTags.length - previewTags.length;
  const tagSummary =
    previewTags.length === 0
      ? ''
      : overflowCount > 0
        ? ` (${previewTags.join(', ')} +${fmtNum(overflowCount)})`
        : ` (${previewTags.join(', ')})`;
  return {
    nodeId,
    label,
    tooltip: fullLabel,
    sharedTags,
    badgeText: `${pct}${tagSummary}`,
    badgeTitle: sharedTags.length ? `${pct} · Shared tags: ${sharedTags.join(', ')}` : pct,
  };
}

interface TagPillOpts {
  active?: boolean;
  title?: string;
  onClick?: (tag: string) => void;
  onRemove?: (tag: string) => void;
}

export function registerTagsWidgetsFeature(host: StoreHostAdapter): NonNullable<Window['IMP_TAGS']> {

  const paneFilters = new Map<string, Set<string>>();
  const edgePaneFilters = new Map<string, Set<string>>();
  const lastSpecFilters = new Map<string, string>();
  const paneCtxByPane = new Map<string, WidgetMountContext>();
  const similarCache = new Map<string, { sig: string; data: SimilarResponse }>();
  const similarInflight = new Set<string>();

  const EDGE_TYPE_HINTS = ['part_of', 'depends_on', 'blocks', 'relates_to', 'assigned_to'];

  function parseCsvTags(raw: string): string[] {
    return raw
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
  }

  function ensureEdgeTypeDatalist(): void {
    if (document.getElementById('imp-edge-type-list')) return;
    const dl = host.el('datalist', { id: 'imp-edge-type-list' });
    for (const hint of EDGE_TYPE_HINTS) dl.appendChild(host.el('option', { value: hint }));
    document.body.appendChild(dl);
  }

  function resolveEdgeDst(raw: string, st: StoreState): string {
    const t = raw.trim();
    if (!t || t === 'human' || t.includes(':')) return t;
    if ((st.agents || []).some((a) => a.id === t)) return `agent:${t}`;
    return `node:${t}`;
  }

  const nodeTagsMapMemo = new WeakMap<
    StoreState,
    { ref: unknown; len: number; map: Map<string, NodeTagLink[]> }
  >();

  function buildNodeTagsMap(st: StoreState): Map<string, NodeTagLink[]> {
    const arrRef = Array.isArray(st && st.node_tags) ? st.node_tags : null;
    const len = arrRef ? arrRef.length : 0;
    const cached = st ? nodeTagsMapMemo.get(st) : undefined;
    if (cached && cached.ref === arrRef && cached.len === len) {
      return cached.map;
    }
    const byNode = new Map<string, NodeTagLink[]>();
    for (const nt of arrRef || []) {
      if (!nt || !nt.node_id || !nt.tag) continue;
      let arr = byNode.get(nt.node_id);
      if (!arr) {
        arr = [];
        byNode.set(nt.node_id, arr);
      }
      arr.push(nt);
    }
    if (st) nodeTagsMapMemo.set(st, { ref: arrRef, len, map: byNode });
    return byNode;
  }

  function buildEdgeKindsMap(st: StoreState): Map<string, string[]> {
    const byEdge = new Map<string, string[]>();
    for (const e of Array.isArray(st && st.edges) ? st.edges : []) {
      const kind = typeof e?.kind === 'string' ? e.kind.trim() : '';
      if (!e || !e.src || !e.dst || !kind) continue;
      const eid = `${e.src}->${e.dst}`;
      let arr = byEdge.get(eid);
      if (!arr) {
        arr = [];
        byEdge.set(eid, arr);
      }
      if (!arr.includes(kind)) arr.push(kind);
    }
    return byEdge;
  }

  function listEdgeKindCounts(byEdge: Map<string, string[]>): Array<{ name: string; count: number }> {
    const counts = new Map<string, number>();
    for (const kinds of byEdge.values()) {
      for (const k of kinds) counts.set(k, (counts.get(k) || 0) + 1);
    }
    return Array.from(counts.entries())
      .map(([name, count]) => ({ name, count }))
      .sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
  }

  async function mutateEdgeKinds(
    edgeId: string,
    kinds: string[],
    method: 'POST' | 'DELETE',
  ): Promise<boolean> {
    const sep = edgeId.indexOf('->');
    if (sep <= 0) return false;
    const src = edgeId.slice(0, sep).trim();
    const dst = edgeId.slice(sep + 2).trim();
    if (!src || !dst || !kinds.length) return false;
    let lastErr = '';
    let allOk = true;
    for (const kind of kinds) {
      const res = await host.api<{ error?: string }>('/api/edge', {
        method,
        body: { src, dst, kind },
      });
      if (!res.ok) {
        allOk = false;
        lastErr = (res.data && res.data.error) || 'Edge update failed';
      }
    }
    host.toast(allOk ? `Updated edge ${edgeId}` : lastErr, allOk ? 'ok' : 'err');
    return allOk;
  }

  function makeTagPill(tag: string, opts: TagPillOpts = {}): HTMLElement {
    const el =
      typeof createBadge === 'function'
        ? createBadge('', {
            variant: opts.active ? 'state' : 'neutral',
            ...(opts.active ? { state: 'working' } : {}),
            title: opts.title || tag,
          })
        : host.el('span', { class: 'imp-badge', title: opts.title || tag });
    el.classList.add('imp-pill');
    el.style.display = 'inline-flex';
    el.style.alignItems = 'center';
    el.style.gap = '4px';
    el.style.cursor = opts.onClick ? 'pointer' : 'default';
    if (opts.active) {
      el.classList.add('active');
      el.style.borderColor = 'var(--accent)';
      el.style.color = 'var(--accent)';
      el.style.fontWeight = '600';
    }
    el.onclick = (e: MouseEvent) => e.stopPropagation();
    const label = opts.onClick
      ? host.el(
          'button',
          {
            type: 'button',
            style:
              'background:none;border:0;padding:0;margin:0;min-height:0;color:inherit;font:inherit;cursor:pointer;line-height:inherit;',
          },
          `#${tag}`,
        )
      : host.el('span', {}, `#${tag}`);
    if (opts.onClick) {
      const onClick = opts.onClick;
      label.onclick = (e: MouseEvent) => {
        e.stopPropagation();
        onClick(tag);
      };
    }
    el.appendChild(label);
    if (opts.onRemove) {
      const onRemove = opts.onRemove;
      const rm = host.el(
        'button',
        {
          type: 'button',
          title: `Remove tag ${tag}`,
          'aria-label': `Remove tag ${tag}`,
          style:
            'border:0;background:transparent;padding:0 2px;font-size:var(--imp-fs-xs,12px);line-height:1;color:var(--muted);cursor:pointer;',
        },
        '×',
      );
      rm.onclick = (e: MouseEvent) => {
        e.stopPropagation();
        onRemove(tag);
      };
      el.appendChild(rm);
    }
    return el;
  }

  async function postApplyTags(payload: {
    node_id: string;
    add?: string[];
    remove?: string[];
  }): Promise<ApiResponse<{ error?: string }>> {
    const res = await host.api<{ error?: string }>('/api/tags/apply', {
      method: 'POST',
      body: payload,
    });
    const target = payload.node_id || 'target';
    host.toast(
      res.ok ? `Updated tags on ${target}` : (res.data && res.data.error) || 'Tag update failed',
      res.ok ? 'ok' : 'err',
    );
    return res;
  }

  async function postMergeTags(
    payload: Record<string, unknown>,
    okMsg: string,
  ): Promise<ApiResponse<{ error?: string }>> {
    const res = await host.api<{ error?: string }>('/api/tags/merge', {
      method: 'POST',
      body: payload,
    });
    host.toast(res.ok ? okMsg : (res.data && res.data.error) || 'Merge failed', res.ok ? 'ok' : 'err');
    return res;
  }

  function fetchSimilarForNode(nodeId: string, sig: string, onLoaded?: () => void): void {
    const key = `${nodeId}:${sig}`;
    if (!nodeId || similarInflight.has(key)) return;
    similarInflight.add(key);
    host
      .api<SimilarResponse>(`/api/tags/similar?node_id=${encodeURIComponent(nodeId)}`)
      .then((res) => {
        similarInflight.delete(key);
        if (res && res.ok && res.data) {
          similarCache.set(nodeId, { sig, data: res.data });
          if (onLoaded) onLoaded();
          else host.rerender();
        }
      })
      .catch(() => {
        similarInflight.delete(key);
      });
  }

  function buildSimilarBox(
    cachedSim: SimilarResponse,
    _node: StoreNode,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ): HTMLElement | null {
    const st = host.state();
    const nodes = Array.isArray(st?.nodes) ? st.nodes : [];
    const byNode = buildNodeTagsMap(st);
    const items: SimilarNodeDisplay[] = [];
    for (const sn of cachedSim.similar_nodes || []) {
      const storeNode = nodes.find((n) => n.id === sn.node_id) || null;
      const extraTags = (byNode.get(sn.node_id) || []).map((nt) => nt.tag);
      const resolved = resolveSimilarNodeDisplay(sn, storeNode, extraTags, (v) =>
        host.fmtNumber(v),
      );
      if (!resolved) continue;
      items.push(resolved);
      if (items.length >= 4) break;
    }
    if (items.length === 0) return null;

    const simBox = host.el('div', {
      'data-similar-box': '1',
      style:
        'display:flex;flex-direction:column;gap:var(--imp-space-2,8px);padding:var(--imp-space-2,8px);border:1px solid var(--imp-hairline,var(--bd));border-radius:var(--imp-radius-sm,6px);background:var(--imp-surface-low,var(--soft));min-width:0;max-width:100%;box-sizing:border-box;',
    });
    simBox.appendChild(host.el('span', { class: 'w-muted' }, 'Similar nodes (tag overlap):'));
    for (const item of items) {
      const row = host.el('div', {
        style:
          'display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-1,4px) 6px;font-size:var(--imp-fs-xs,12px);min-width:0;max-width:100%;',
      });
      const link = host.el(
        'button',
        {
          type: 'button',
          class: 'w-link',
          'data-similar-node-id': item.nodeId,
          title: item.tooltip,
          style:
            'min-width:0;max-width:100%;white-space:normal;overflow-wrap:anywhere;text-align:left;line-height:1.35;cursor:pointer;',
        },
        item.label,
      );
      link.onclick = () => {
        if (ctx && typeof ctx.emit === 'function') {
          void ctx.emit(
            'pane.select',
            { window: ctx.win.id, pane: pane.id, node_id: item.nodeId },
            10,
          );
        }
      };
      const badge = createBadge(item.badgeText, { title: item.badgeTitle });
      badge.style.maxWidth = '100%';
      badge.style.minWidth = '0';
      badge.style.whiteSpace = 'normal';
      badge.style.overflowWrap = 'anywhere';
      badge.style.lineHeight = '1.3';
      badge.style.boxSizing = 'border-box';
      row.append(link, badge);
      simBox.appendChild(row);
    }
    return simBox;
  }

  function rerender(): void {
    host.rerender();
  }

  function syncPaneNodeFilter(pane: TmuxPane): Set<string> {
    const filterSet = paneFilters.get(pane.id) || new Set<string>();
    if (!paneFilters.has(pane.id)) paneFilters.set(pane.id, filterSet);
    const specFilter =
      pane.spec && typeof pane.spec.tag_filter === 'string' ? pane.spec.tag_filter : '';
    const lastSpec = lastSpecFilters.has(pane.id) ? lastSpecFilters.get(pane.id)! : '';
    if (specFilter !== lastSpec) {
      lastSpecFilters.set(pane.id, specFilter);
      filterSet.clear();
      if (specFilter) filterSet.add(specFilter);
    }
    return filterSet;
  }

  function applyNodeRowTags(
    row: HTMLElement,
    pane: TmuxPane,
    nid: string,
    st: StoreState,
  ): boolean {
    const filterSet = syncPaneNodeFilter(pane);
    const ntags = (buildNodeTagsMap(st).get(nid) || []).map((nt) => nt.tag);
    const displayTags = ntags.filter(isCleanDisplayTag);
    const filterSig = Array.from(filterSet).sort().join(',');
    const rowTagsSig = `${nid}|${ntags.join(',')}|${filterSig}`;
    const existingWrap = row.querySelector<HTMLElement>('[data-node-row-tags]');
    if (
      row.dataset.tagsRowSig === rowTagsSig &&
      (displayTags.length === 0 ? !existingWrap : existingWrap?.dataset.nodeRowTags === nid)
    ) {
      return row.dataset.tagFilteredOut !== '1';
    }
    row.dataset.tagsRowSig = rowTagsSig;
    if (filterSet.size > 0 && !Array.from(filterSet).every((ft) => ntags.includes(ft))) {
      if (row.style.display !== 'none') row.style.display = 'none';
      if (row.dataset.tagFilteredOut !== '1') row.dataset.tagFilteredOut = '1';
      return false;
    }
    if (row.dataset.tagFilteredOut) delete row.dataset.tagFilteredOut;
    if (row.style.display === 'none') row.style.display = '';
    const top = row.querySelector('.imp-row-top');
    const spacer = top && top.querySelector('.imp-spacer');
    if (top && displayTags.length > 0) {
      if (existingWrap) existingWrap.remove();
      const wrap = host.el('span', {
        class: 'imp-row-control',
        'data-node-row-tags': nid,
        style: 'display:inline-flex;flex-wrap:wrap;gap:4px;',
      });
      for (const tagName of displayTags.slice(0, 4)) {
        wrap.appendChild(
          makeTagPill(tagName, {
            active: filterSet.has(tagName),
            onClick: (t) => {
              if (filterSet.has(t)) filterSet.delete(t);
              else filterSet.add(t);
              const singleTag = filterSet.size === 1 ? Array.from(filterSet)[0] : null;
              lastSpecFilters.set(pane.id, singleTag ?? '');
              const pCtx = paneCtxByPane.get(pane.id);
              if (pCtx && typeof pCtx.emit === 'function') {
                void pCtx.emit(
                  'pane.select',
                  { window: pCtx.win?.id, pane: pane.id, tag_filter: singleTag, tag: singleTag },
                  10,
                );
              } else if (typeof host.emit === 'function') {
                const activeWinId =
                  (document.querySelector('.w-win-tab.active') as HTMLElement | null)?.dataset
                    .windowId || undefined;
                void host.emit(
                  'pane.select',
                  { window: activeWinId, pane: pane.id, tag_filter: singleTag, tag: singleTag },
                  10,
                );
              }
              rerender();
            },
          }),
        );
      }
      if (spacer) top.insertBefore(wrap, spacer);
      else top.appendChild(wrap);
    } else if (existingWrap) {
      existingWrap.remove();
    }
    return true;
  }


  function registerDec(dec: WidgetDecorator): void {
    host.registerDecorator(dec);
  }

  registerDec({
    kind: 'nodes',
    id: 'store-tags-nodes',
    priority: 10,
    afterBody: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      paneCtxByPane.set(pane.id, ctx);
      const st = host.state();
      const catalog = (Array.isArray(st && st.tags) ? st.tags : []).filter(
        (t) => (t.node_count ?? t.count) > 0,
      );
      const filterSet = syncPaneNodeFilter(pane);
      const listEl = body.querySelector('.w-list');
      if (!listEl) return;

      const filterSig = Array.from(filterSet).sort().join(',');
      const barSig = `${catalog.slice(0, 12).map((t) => `${t.name}:${t.node_count ?? t.count}`).join(',')}|${filterSig}`;
      const existingBar = body.querySelector<HTMLElement>('[data-tags-bar="nodes"]');
      if (!existingBar || existingBar.dataset.tagsBarSig !== barSig) {
        body.querySelectorAll('[data-tags-bar="nodes"]').forEach((el) => el.remove());
        const bar = host.el('div', {
          'data-tags-bar': 'nodes',
          'data-tags-bar-sig': barSig,
          style: 'display:flex;flex-wrap:wrap;align-items:center;gap:4px;padding:4px 0;',
        });
        bar.appendChild(host.el('span', { class: 'w-muted' }, 'Tags:'));
        if (catalog.length === 0 && filterSet.size === 0) {
          bar.appendChild(
            host.el('span', { class: 'w-muted', style: 'font-size:var(--imp-fs-xs,12px);' }, 'none yet (tag in detail)'),
          );
        }
        for (const t of catalog.slice(0, 12)) {
          const active = filterSet.has(t.name);
          const cnt = t.node_count ?? t.count;
          bar.appendChild(
            makeTagPill(`${t.name} (${host.fmtNumber(cnt)})`, {
              active,
              title: `Filter nodes by #${t.name}`,
              onClick: () => {
                if (active) filterSet.delete(t.name);
                else filterSet.add(t.name);
                rerender();
              },
            }),
          );
        }
        if (filterSet.size > 0) {
          const clr = host.el(
            'button',
            { type: 'button', class: 'imp-btn', style: 'font-size:var(--imp-fs-xs,12px);padding:1px 6px;' },
            'Clear',
          );
          clr.onclick = () => {
            filterSet.clear();
            lastSpecFilters.set(pane.id, '');
            if (ctx && typeof ctx.emit === 'function' && pane.spec && pane.spec.tag_filter) {
              void ctx.emit('pane.select', { window: ctx.win.id, pane: pane.id, tag_filter: null }, 10);
            }
            rerender();
          };
          bar.appendChild(clr);
        }
        body.insertBefore(bar, listEl);
      } else if (existingBar.nextElementSibling !== listEl) {
        body.insertBefore(existingBar, listEl);
      }

      if (body.dataset.impNodesOwned === '1') return;
      const rows = Array.from(listEl.querySelectorAll<HTMLElement>('imp-row'));
      for (const row of rows) {
        const ttl = row.querySelector('.imp-row-title');
        const nid = row.dataset.nodeId || (ttl && ttl.textContent ? ttl.textContent.trim() : '');
        if (!nid) continue;
        applyNodeRowTags(row, pane, nid, st);
      }
    },
  });

  function renderInlineEdgeTagForm(edgeId: string, onDone?: () => void): HTMLFormElement {
    ensureEdgeTypeDatalist();
    const form = host.el('form', {
      'data-edge-tag-form': edgeId,
      style: 'display:inline-flex;align-items:center;gap:4px;',
    });
    const stop = (e: Event) => e.stopPropagation();
    form.onclick = stop;
    form.onmousedown = stop;
    const inp = host.el('input', {
      type: 'text',
      'data-edge-tag-input': edgeId,
      list: 'imp-edge-type-list',
      placeholder: 'type/tag (e.g. depends_on)',
      'aria-label': `Tag for edge ${edgeId}`,
      style: 'width:150px;min-width:90px;font-size:var(--imp-fs-xs,12px);padding:2px 6px;',
    });
    inp.onclick = stop;
    inp.onmousedown = stop;
    const btn = host.el(
      'button',
      { type: 'submit', class: 'imp-btn', style: 'font-size:var(--imp-fs-xs,12px);padding:2px 6px;' },
      'Add',
    );
    btn.onclick = stop;
    form.onsubmit = async (e: SubmitEvent) => {
      e.preventDefault();
      e.stopPropagation();
      const add = parseCsvTags(inp.value);
      if (!add.length) return;
      const ok = await mutateEdgeKinds(edgeId, add, 'POST');
      if (ok) {
        inp.value = '';
        onDone?.();
      }
    };
    form.append(inp, btn);
    return form;
  }

  function renderEdgeCreateForm(st: StoreState, defaultSrc?: string): HTMLFormElement {
    ensureEdgeTypeDatalist();
    const form = host.el('form', {
      'data-edge-create-form': defaultSrc ? 'node-detail' : 'edges',
      style: 'display:flex;flex-wrap:wrap;gap:4px;align-items:center;padding:4px 0;',
    });
    const dlId = defaultSrc ? `imp-edge-dst-${defaultSrc}` : 'imp-edge-dst-all';
    const dl = host.el('datalist', { id: dlId });
    for (const n of (st.nodes || []).filter((x) => !x.deleted).slice(0, 60)) {
      dl.appendChild(host.el('option', { value: `node:${n.id}` }));
    }
    for (const a of st.agents || []) {
      dl.appendChild(host.el('option', { value: `agent:${a.id}` }));
    }

    let srcIn: HTMLInputElement | null = null;
    if (!defaultSrc) {
      srcIn = host.el('input', {
        type: 'text',
        name: 'src',
        placeholder: 'Source node ID (e.g. n-task-1)',
        style: 'flex:1;min-width:110px;font-size:12px;',
      });
      form.appendChild(srcIn);
    }
    const dstIn = host.el('input', {
      type: 'text',
      name: 'dst',
      list: dlId,
      placeholder: 'Target ID…',
      title: 'Target (e.g. node:n-2 or agent:lead)',
      'aria-label': 'Target node or agent ID',
      style: 'flex:1;min-width:110px;font-size:12px;',
    });
    const tagsIn = host.el('input', {
      type: 'text',
      name: 'tags',
      list: 'imp-edge-type-list',
      placeholder: 'Relation…',
      title: 'Relationship (e.g. depends_on, blocks)',
      'aria-label': 'Relationship type',
      style: 'flex:1;min-width:110px;font-size:12px;',
    });
    const submitBtn = host.el('button', { type: 'submit', style: 'font-size:12px;' }, '+ Edge');
    form.onsubmit = async (e: SubmitEvent) => {
      e.preventDefault();
      const src = defaultSrc || (srcIn ? srcIn.value.trim() : '');
      const dstRaw = dstIn.value.trim();
      if (!src || !dstRaw) {
        host.toast('src and dst are required', 'warn');
        return;
      }
      const dst = resolveEdgeDst(dstRaw, st);
      const kinds = parseCsvTags(tagsIn.value);
      let ok = true;
      let errMsg = 'Add edge failed';
      if (kinds.length === 0) {
        const res = await host.api<{ error?: string }>('/api/edge', { body: { src, dst } });
        ok = res.ok;
        if (!ok) errMsg = (res.data && res.data.error) || errMsg;
      } else {
        for (const kind of kinds) {
          const res = await host.api<{ error?: string }>('/api/edge', {
            body: { src, dst, kind },
          });
          if (!res.ok) {
            ok = false;
            errMsg = (res.data && res.data.error) || errMsg;
          }
        }
      }
      host.toast(ok ? `Added edge ${src} → ${dst}` : errMsg, ok ? 'ok' : 'err');
      if (ok) {
        if (srcIn) srcIn.value = '';
        dstIn.value = '';
        tagsIn.value = '';
      }
    };
    form.append(dl, dstIn, tagsIn, submitBtn);
    return form;
  }

  registerDec({
    kind: 'edges',
    id: 'store-tags-edges',
    priority: 10,
    afterBody: (body: HTMLElement, pane: TmuxPane) => {
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      const st = host.state();
      const byEdge = buildEdgeKindsMap(st);
      const edgeCatalog = listEdgeKindCounts(byEdge);
      const filterSet = edgePaneFilters.get(pane.id) || new Set<string>();
      if (!edgePaneFilters.has(pane.id)) edgePaneFilters.set(pane.id, filterSet);

      const bar = host.el('div', {
        'data-edge-tags-bar': 'edges',
        style: 'display:flex;flex-wrap:wrap;align-items:center;gap:4px;padding:4px 0;',
      });
      bar.appendChild(host.el('span', { class: 'w-muted' }, 'Edge kinds:'));
      if (edgeCatalog.length === 0 && filterSet.size === 0) {
        bar.appendChild(
          host.el(
            'span',
            { class: 'w-muted', style: 'font-size:var(--imp-fs-xs,12px);' },
            'No edge kinds yet — add a typed relationship with + Edge.',
          ),
        );
      }
      for (const t of edgeCatalog.slice(0, 12)) {
        const active = filterSet.has(t.name);
        bar.appendChild(
          makeTagPill(`${t.name} (${host.fmtNumber(t.count)})`, {
            active,
            title: `Filter edges by #${t.name}`,
            onClick: () => {
              if (active) filterSet.delete(t.name);
              else filterSet.add(t.name);
              rerender();
            },
          }),
        );
      }
      if (filterSet.size > 0) {
        const clr =
          true
            ? createButton({
                label: 'Clear',
                variant: 'ghost',
                size: 'sm',
                onClick: () => {
                  filterSet.clear();
                  rerender();
                },
              })
            : (() => {
                const b = host.el('button', { type: 'button', class: 'imp-btn' }, 'Clear');
                b.onclick = () => {
                  filterSet.clear();
                  rerender();
                };
                return b;
              })();
        bar.appendChild(clr);
      }
      const createForm = renderEdgeCreateForm(st);
      body.insertBefore(createForm, body.firstChild);
      body.insertBefore(bar, createForm);

      const lines = Array.from(body.querySelectorAll<HTMLElement>('.imp-stream-line'));
      for (const line of lines) {
        const raw = (line.textContent || '').trim();
        const parts = raw.split(' → ');
        if (parts.length !== 2) continue;
        const src = parts[0].trim();
        const dst = parts[1].trim();
        const edgeId = `${src}->${dst}`;
        line.dataset.edgeSrc = src;
        line.dataset.edgeDst = dst;
        line.dataset.edgeId = edgeId;
        const tagNames = byEdge.get(edgeId) || [];
        if (filterSet.size > 0 && !Array.from(filterSet).every((ft) => tagNames.includes(ft))) {
          line.style.display = 'none';
          continue;
        }
        line.style.display = 'flex';
        line.style.flexWrap = 'wrap';
        line.style.alignItems = 'center';
        line.style.gap = '6px';
        for (const ek of tagNames) {
          line.appendChild(
            makeTagPill(ek, {
              active: filterSet.has(ek),
              title: `kind: ${ek}`,
              onClick: (t) => {
                if (filterSet.has(t)) filterSet.delete(t);
                else filterSet.add(t);
                rerender();
              },
              onRemove: (kind) => {
                void mutateEdgeKinds(edgeId, [kind], 'DELETE');
              },
            }),
          );
        }
        const onAddEdgeTag = (e: MouseEvent) => {
          e.stopPropagation();
          const existing = line.querySelector<HTMLElement>('[data-edge-tag-form]');
          if (existing) {
            existing.remove();
            return;
          }
          const inlineForm = renderInlineEdgeTagForm(edgeId, () => inlineForm.remove());
          line.appendChild(inlineForm);
          inlineForm.querySelector<HTMLInputElement>('[data-edge-tag-input]')?.focus();
        };
        const addBtn =
          true
            ? createButton({
                label: '+ tag',
                variant: 'outlined',
                size: 'sm',
                title: `Tag edge ${edgeId}`,
                onClick: onAddEdgeTag,
              })
            : (() => {
                const b = host.el('button', { type: 'button', class: 'imp-btn', title: `Tag edge ${edgeId}` }, '+ tag');
                b.onclick = onAddEdgeTag;
                return b;
              })();
        addBtn.style.marginLeft = 'auto';
        (addBtn.querySelector('button') || addBtn).setAttribute('data-edge-add-tag', edgeId);
        line.appendChild(addBtn);
      }
    },
  });

  function jumpToEdgeTarget(
    target: string,
    ctx: TmuxWidgetContext,
    pane: TmuxPane,
    edgeLabel: string,
  ): void {
    const payload: Record<string, unknown> = {
      window: ctx.win.id,
      pane: pane.id,
      edge_label: edgeLabel,
    };
    if (target.startsWith('agent:')) payload.agent_id = target.slice(6);
    else if (target.startsWith('node:')) payload.node_id = target.slice(5);
    else payload.node_id = target;
    void ctx.emit('pane.select', payload, 10);
  }

  function renderNodeDetailEdges(
    node: StoreNode,
    st: StoreState,
    pane: TmuxPane,
    ctx: TmuxWidgetContext,
  ): HTMLElement {
    const byEdge = buildEdgeKindsMap(st);
    const box = host.el('div', {
      'data-node-edges': node.id,
      style:
        'display:flex;flex-direction:column;gap:6px;padding:8px;border:1px solid var(--bd);border-radius:6px;background:var(--soft);',
    });
    box.appendChild(host.el('strong', {}, 'Edges & Types'));
    const nodeHandle = `node:${node.id}`;
    const connected = (st.edges || []).filter(
      (e) => e.src === node.id || e.dst === node.id || e.dst === nodeHandle,
    );
    if (!connected.length) {
      box.appendChild(
        host.el(
          'span',
          { class: 'w-muted' },
          'No connected edges yet. Link this node to another node or agent below.',
        ),
      );
    }
    for (const edge of connected) {
      const edgeId = `${edge.src}->${edge.dst}`;
      const etags = byEdge.get(edgeId) || [];
      const isOutgoing = edge.src === node.id;
      const other = isOutgoing ? edge.dst : edge.src;
      const row = host.el('div', {
        'data-edge-id': edgeId,
        style: 'display:flex;flex-wrap:wrap;align-items:center;gap:6px;font-size:12px;',
      });
      const linkBtn = host.el(
        'button',
        { type: 'button', class: 'w-link' },
        `${isOutgoing ? '→' : '←'} ${other}`,
      );
      linkBtn.onclick = () => jumpToEdgeTarget(other, ctx, pane, `${edge.src} → ${edge.dst}`);
      row.appendChild(linkBtn);
      for (const ek of etags) {
        row.appendChild(
          makeTagPill(ek, {
            title: `kind: ${ek}`,
            onRemove: (kind) => {
              void mutateEdgeKinds(edgeId, [kind], 'DELETE');
            },
          }),
        );
      }
      const onAddNodeEdgeTag = (e: MouseEvent) => {
        e.stopPropagation();
        const existing = row.querySelector<HTMLElement>('[data-edge-tag-form]');
        if (existing) {
          existing.remove();
          return;
        }
        const inlineForm = renderInlineEdgeTagForm(edgeId, () => inlineForm.remove());
        row.appendChild(inlineForm);
        inlineForm.querySelector<HTMLInputElement>('[data-edge-tag-input]')?.focus();
      };
      const addBtn =
        true
          ? createButton({
              label: '+ tag',
              variant: 'outlined',
              size: 'sm',
              onClick: onAddNodeEdgeTag,
            })
          : (() => {
              const b = host.el('button', { type: 'button', class: 'imp-btn' }, '+ tag');
              b.onclick = onAddNodeEdgeTag;
              return b;
            })();
      addBtn.style.marginLeft = 'auto';
      (addBtn.querySelector('button') || addBtn).setAttribute('data-edge-add-tag', edgeId);
      row.appendChild(addBtn);
      box.appendChild(row);
    }
    box.appendChild(renderEdgeCreateForm(st, node.id));
    return box;
  }

  registerDec({
    kind: 'node-detail',
    id: 'store-tags-node-detail',
    priority: 10,
    afterBody: (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      const st = host.state();
      const want = pane.spec && pane.spec.node_id;
      const list = (st.nodes || []).filter(
        (n) =>
          !n.deleted &&
          !(Array.isArray(n.tags) ? n.tags : []).some((t) =>
            DETAIL_FALLBACK_EXCLUDED_TAGS.has(t),
          ),
      );
      const node =
        list.find((n) => n.id === want) ||
        (st.nodes || []).find((n) => n.id === want) ||
        list[0];
      if (!node) return;

      const byNode = buildNodeTagsMap(st);
      const ntags = byNode.get(node.id) || [];
      const byEdge = buildEdgeKindsMap(st);
      const nodeHandle = `node:${node.id}`;
      const connectedEdgesSig = (st.edges || [])
        .filter((e) => e.src === node.id || e.dst === node.id || e.dst === nodeHandle)
        .map((e) => {
          const eid = `${e.src}->${e.dst}`;
          return `${e.src}->${e.dst}:${e.kind || ''}:${(byEdge.get(eid) || []).join(',')}`;
        })
        .join(';');
      const simSig = `${node.version}:${ntags.map((x) => x.tag).join(',')}:${(st.node_tags || []).length}`;
      const cachedEntry = similarCache.get(node.id);
      const cachedSim = cachedEntry && cachedEntry.sig === simSig ? cachedEntry.data : null;
      const detailDecSig = `${node.id}|${simSig}|${connectedEdgesSig}`;
      const existingTagsBoxes = Array.from(body.querySelectorAll<HTMLElement>('[data-node-tags]'));
      const existingEdgesBoxes = Array.from(body.querySelectorAll<HTMLElement>('[data-node-edges]'));
      const existingTagsBox = existingTagsBoxes[0] || null;
      const existingEdgesBox = existingEdgesBoxes[0] || null;

      // Mount async similar-nodes results in a trailing slot at the bottom of
      // node-detail so late `/api/tags/similar` hydration never shifts edges,
      // raw JSON, or the composer below `[data-node-tags]`.
      const syncSimilarHost = (): void => {
        const existingSimHosts = Array.from(body.querySelectorAll<HTMLElement>('[data-sim-node]'));
        for (let i = 1; i < existingSimHosts.length; i += 1) existingSimHosts[i].remove();
        let simHost = existingSimHosts[0] || null;
        if (!simHost) {
          simHost = host.el('div', {
            'data-sim-node': node.id,
            'data-sim-sig': simSig,
            style: 'display:none;',
          });
        } else {
          const sameNode = simHost.dataset.simNode === node.id;
          if (!sameNode) {
            simHost.dataset.simNode = node.id;
            delete simHost.dataset.simLoadedSig;
            if (simHost.childElementCount > 0) simHost.replaceChildren();
            if (simHost.style.display !== 'none') simHost.style.display = 'none';
          }
          if (simHost.dataset.simSig !== simSig) {
            simHost.dataset.simSig = simSig;
          }
        }
        if (ntags.length === 0) {
          delete simHost.dataset.simLoadedSig;
          if (simHost.childElementCount > 0) simHost.replaceChildren();
          if (simHost.style.display !== 'none') simHost.style.display = 'none';
        } else if (cachedSim) {
          if (simHost.dataset.simLoadedSig !== simSig) {
            const simBox =
              Array.isArray(cachedSim.similar_nodes) && cachedSim.similar_nodes.length > 0
                ? buildSimilarBox(cachedSim, node, pane, ctx)
                : null;
            if (simBox) {
              simHost.replaceChildren(simBox);
              if (simHost.style.display !== '') simHost.style.display = '';
            } else {
              if (simHost.childElementCount > 0) simHost.replaceChildren();
              if (simHost.style.display !== 'none') simHost.style.display = 'none';
            }
            simHost.dataset.simLoadedSig = simSig;
          }
        } else {
          fetchSimilarForNode(node.id, simSig, () => {
            const entry = similarCache.get(node.id);
            if (!entry || entry.sig !== simSig) return;
            const hasHits = Boolean(entry.data.similar_nodes?.length);
            for (const liveHost of Array.from(document.querySelectorAll<HTMLElement>('[data-sim-node]'))) {
              if (
                liveHost.dataset.simNode !== node.id ||
                liveHost.dataset.simSig !== simSig ||
                liveHost.dataset.simLoadedSig === simSig ||
                !liveHost.isConnected ||
                !isPaneBodyVisible(liveHost.parentElement || liveHost)
              ) {
                continue;
              }
              const simBox = hasHits ? buildSimilarBox(entry.data, node, pane, ctx) : null;
              if (simBox) {
                liveHost.replaceChildren(simBox);
                if (liveHost.style.display !== '') liveHost.style.display = '';
              } else {
                if (liveHost.childElementCount > 0) liveHost.replaceChildren();
                if (liveHost.style.display !== 'none') liveHost.style.display = 'none';
              }
              liveHost.dataset.simLoadedSig = simSig;
            }
          });
        }
        if (simHost.parentElement !== body || body.lastElementChild !== simHost) {
          body.appendChild(simHost);
        }
      };

      if (
        existingTagsBoxes.length === 1 &&
        existingEdgesBoxes.length === 1 &&
        existingTagsBox?.dataset.nodeDetailTagsSig === detailDecSig &&
        existingEdgesBox?.dataset.nodeEdges === node.id
      ) {
        syncSimilarHost();
        return;
      }

      for (let i = 1; i < existingTagsBoxes.length; i += 1) existingTagsBoxes[i].remove();
      for (let i = 1; i < existingEdgesBoxes.length; i += 1) existingEdgesBoxes[i].remove();

      const box = host.el('div', {
        'data-node-tags': node.id,
        'data-node-detail-tags-sig': detailDecSig,
        style:
          'display:flex;flex-direction:column;gap:6px;padding:8px;border:1px solid var(--bd);border-radius:6px;background:var(--soft);',
      });
      const hdrRow = host.el('div', {
        style: 'display:flex;flex-wrap:wrap;align-items:center;gap:6px;',
      });
      hdrRow.appendChild(host.el('strong', {}, 'Tags'));
      for (const nt of ntags) {
        hdrRow.appendChild(
          makeTagPill(nt.tag, {
            title: `#${nt.tag}`,
            onClick: (tag) => {
              if (ctx && typeof ctx.emit === 'function') {
                void ctx.emit(
                  'pane.select',
                  { window: ctx.win.id, pane: pane.id, tag_filter: tag, tag },
                  10,
                );
              }
            },
            onRemove: (tag) => {
              similarCache.delete(node.id);
              void postApplyTags({ node_id: node.id, remove: [tag] });
            },
          }),
        );
      }
      if (!ntags.length) {
        hdrRow.appendChild(host.el('span', { class: 'w-muted' }, 'No tags yet.'));
      }

      const addForm = host.el('form', {
        'data-node-tags-form': node.id,
        style: 'display:flex;gap:6px;align-items:center;',
      });
      const addInput = host.el('input', {
        type: 'text',
        placeholder: 'Add tags…',
        title: 'Add tags (comma-separated, e.g. ui, topic:tags)',
        'aria-label': 'Add tags',
        style: 'flex:1;min-width:100px;',
      });
      const addBtn =
        true
          ? createButton({ label: '+ Tag', type: 'submit', variant: 'outlined', size: 'sm' })
          : host.el('button', { type: 'submit', class: 'imp-btn' }, '+ Tag');
      addForm.onsubmit = async (e: SubmitEvent) => {
        e.preventDefault();
        const add = parseCsvTags(addInput.value);
        if (!add.length) return;
        similarCache.delete(node.id);
        const res = await postApplyTags({ node_id: node.id, add });
        if (res && res.ok) addInput.value = '';
      };
      addForm.append(addInput, addBtn);
      box.append(hdrRow, addForm);

      const edgesBox = renderNodeDetailEdges(node, st, pane, ctx);
      // Replace existing boxes in place so re-renders never jump above sibling
      // decorator sections (e.g., status pills / description) inserted after imp-kv.
      if (existingTagsBox?.parentElement === body && existingEdgesBox?.parentElement === body) {
        existingTagsBox.replaceWith(box);
        existingEdgesBox.replaceWith(edgesBox);
      } else {
        existingTagsBox?.remove();
        existingEdgesBox?.remove();
        const insertPoint = body.querySelector('imp-kv') || body.querySelector('.imp-toolbar');
        if (insertPoint) {
          insertPoint.insertAdjacentElement('afterend', edgesBox);
          insertPoint.insertAdjacentElement('afterend', box);
        } else {
          const preEl = body.querySelector('.w-pre');
          if (preEl) {
            body.insertBefore(box, preEl);
            body.insertBefore(edgesBox, preEl);
          } else {
            body.append(box, edgesBox);
          }
        }
      }
      syncSimilarHost();
    },
  });

  const tagQueries = new Map<string, string>();
  const fmtCount = (n: number, singular: string, plural?: string): string =>
    `${host.fmtNumber(n)} ${n === 1 ? singular : plural || `${singular}s`}`;

  const renderTagsWidget = (body: HTMLElement, pane: TmuxPane, ctx: TmuxWidgetContext) => {
    body.dataset.preserveDom = 'tags';
    const st = host.state();
    const tags = Array.isArray(st && st.tags) ? st.tags : [];
    const byNode = buildNodeTagsMap(st);
    const activeTag = (pane.spec && typeof pane.spec.tag === 'string' && pane.spec.tag) || '';
    const matchedSig = activeTag
      ? Array.from(byNode.entries())
          .filter(([, nts]) => nts.some((nt) => nt.tag === activeTag))
          .map(([nid]) => nid)
          .join(',')
      : '';
    const tagsWidgetSig = `${activeTag}|${matchedSig}|${tags
      .map((t) => `${t.name}:${t.count || 0}:${t.node_count ?? t.count ?? 0}`)
      .join(',')}`;
    if (body.dataset.tagsWidgetSig === tagsWidgetSig && body.querySelector('[data-tags-filter="1"]')) {
      return;
    }
    body.dataset.tagsWidgetSig = tagsWidgetSig;
    body.innerHTML = '';

    const countSpan = host.el('span', { class: 'w-count imp-num', 'data-tags-count': '1' }, fmtCount(tags.length, 'tag'));
    const hdr = createToolbar([
      countSpan,
      activeTag
        ? createBadge(`#${activeTag}`)
        : host.el('span', { class: 'w-muted' }, 'all tags'),
    ]);

    const filterInp = host.el('input', {
      type: 'search',
      value: tagQueries.get(pane.id) || '',
      placeholder: 'Filter tags by name, alias, or description…',
      'aria-label': 'Filter tags',
      'data-tags-filter': '1',
      style: 'width:100%;',
    }) as HTMLInputElement;
    filterInp.value = tagQueries.get(pane.id) || '';

    const mergeForm = host.el('form', {
      style: 'display:flex;flex-wrap:wrap;gap:6px;align-items:center;',
    });
    const srcIn = host.el('input', {
      type: 'text',
      placeholder: 'Source tag',
      'aria-label': 'Source tag',
      style: 'flex:1;min-width:100px;',
    });
    const dstIn = host.el('input', {
      type: 'text',
      placeholder: 'Target canonical tag',
      'aria-label': 'Target canonical tag',
      style: 'flex:1;min-width:100px;',
    });
    const mergeBtn = host.el('button', { type: 'submit', class: 'imp-btn' }, 'Merge / alias');
    mergeForm.onsubmit = async (e: SubmitEvent) => {
      e.preventDefault();
      const s = srcIn.value.trim();
      const d = dstIn.value.trim();
      if (!s || !d) return;
      const res = await postMergeTags(
        { source_tag: s, target_tag: d },
        `Merged tag #${s} to #${d}`,
      );
      if (res && res.ok) {
        srcIn.value = '';
        dstIn.value = '';
      }
    };
    mergeForm.append(srcIn, host.el('span', { class: 'w-muted' }, 'to'), dstIn, mergeBtn);

    const list = host.el('div', { class: 'w-list' });
    const rowItems: Array<{ el: HTMLElement; hay: string }> = [];
    for (const t of tags) {
      const nc = t.node_count ?? t.count ?? 0;
      const sub = fmtCount(nc, 'node');
      const rowEl = createItemRow({
        selected: t.name === activeTag,
        title: `#${t.name}`,
        tags: [],
        trailing: createBadge(`${host.fmtNumber(t.count || 0)}`),
        subtitle: sub,
        onClick: () => {
          if (ctx && typeof ctx.emit === 'function') {
            void ctx.emit(
              'pane.select',
              {
                window: ctx.win.id,
                pane: pane.id,
                tag: t.name,
                tag_filter: t.name,
              },
              10,
            );
          }
        },
      });
      const hay = t.name.toLowerCase();
      rowItems.push({ el: rowEl, hay });
      list.appendChild(rowEl);
    }
    const emptyFilterCard = createStateCard({
      state: 'empty',
      title: 'No matching tags',
      message: 'Try clearing or shortening your tag filter.',
    });
    emptyFilterCard.hidden = true;
    list.appendChild(emptyFilterCard);

    const applyTagFilter = (raw: string): void => {
      const ql = raw.trim().replace(/^#/, '').toLowerCase();
      let shown = 0;
      for (const item of rowItems) {
        const match = !ql || item.hay.includes(ql);
        item.el.hidden = !match;
        if (match) shown += 1;
      }
      emptyFilterCard.hidden = tags.length === 0 || shown > 0;
      countSpan.textContent = ql
        ? `${host.fmtNumber(shown)} of ${fmtCount(tags.length, 'tag')}`
        : fmtCount(tags.length, 'tag');
    };
    filterInp.oninput = () => {
      tagQueries.set(pane.id, filterInp.value);
      applyTagFilter(filterInp.value);
    };
    if (filterInp.value.trim()) applyTagFilter(filterInp.value);

    if (!tags.length) {
      list.appendChild(
        createStateCard({
          state: 'empty',
          title: 'No tags in Store',
          message: 'Add tags to a node or edge to build the tag catalog.',
        }),
      );
    }

    body.append(hdr, filterInp, mergeForm, list);

    if (activeTag) {
      const matchedNodes: string[] = [];
      for (const [nid, nts] of byNode.entries()) {
        if (nts.some((nt) => nt.tag === activeTag)) matchedNodes.push(nid);
      }
      if (matchedNodes.length) {
        const matchesBox = host.el('div', { class: 'w-stack' });
        matchesBox.appendChild(host.el('span', { class: 'w-muted' }, `Nodes tagged #${activeTag}:`));
        for (const nid of matchedNodes) {
          const btn = host.el('button', { type: 'button', class: 'w-link' }, nid);
          btn.onclick = () => {
            if (ctx && typeof ctx.emit === 'function') {
              void ctx.emit('pane.select', { window: ctx.win.id, pane: pane.id, node_id: nid }, 10);
            }
          };
          matchesBox.appendChild(btn);
        }
        body.appendChild(matchesBox);
      }
    }
  };
  host.registerWidget({ kind: 'tags', title: 'Tags', render: renderTagsWidget as unknown as WidgetDescriptor['render'] });
  return { applyNodeRowTags };
}
