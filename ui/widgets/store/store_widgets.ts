import {
  createBadge,
  createComposer,
  createDetailKV,
  createFeed,
  createFeedComposer,
  createField,
  createItemRow,
  createStateCard,
  createStatusDot,
  createStreamLog,
  createToolbar,
  deferHiddenPaneRender,
  deriveNodeHeadline,
  humanizeNodeStatus,
  shortNodeRef,
} from '@imp/components';
import type {StoreHostAdapter} from './types';

function regWidget(
  host: StoreHostAdapter,
  kind: string,
  title: string,
  opts: {preserveDom?: boolean; splitMenu?: boolean},
  render: (
    body: HTMLElement,
    pane: TmuxPane,
    ctx: WidgetMountContext,
  ) => void | Promise<void>,
): void {
  host.registerWidget({
    kind,
    title,
    ...opts,
    render: render as unknown as WidgetDescriptor['render'],
  });
}

export function registerStoreWidgetsFeature(host: StoreHostAdapter): void {
  if (!document.getElementById('imp-store-widgets-css')) {
    const css = document.createElement('style');
    css.id = 'imp-store-widgets-css';
    css.textContent = `
      .w-conv-composer-wrap {
        display: flex; flex-direction: column; gap: 4px; flex-shrink: 0; padding-top: 2px;
      }
      .w-conv-composer-wrap .imp-cmp-actions {
        border-top: 1px solid var(--imp-hairline, var(--bd));
        padding: 4px 8px 6px;
      }
      .w-conv-composer-meta {
        display: inline-flex; flex-wrap: wrap; align-items: center; gap: 8px;
        font-size: var(--imp-fs-xs, 12px); max-width: 100%;
      }
      .w-conv-composer-meta select { font-size: var(--imp-fs-xs, 12px); min-height: 26px; max-width: 100%; }
      .w-conv-msg-body { font-size: 13px; line-height: 1.45; }
      .w-conv-msg-body .w-slack-post-body { font-size: 13px; line-height: 1.45; }
      .pane[data-pane-kind="node-detail"] > .pane-body { scrollbar-gutter: stable; }
    `;
    document.head.appendChild(css);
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

  function nodeTagsOf(n: StoreNode): string[] {
    return Array.isArray(n.tags) ? n.tags : [];
  }

  function isWorkNode(n: StoreNode): boolean {
    return (
      !n.deleted && !nodeTagsOf(n).some((t) => INTERNAL_NON_WORK_TAGS.has(t))
    );
  }

  function pickNode(pane: TmuxPane, st: StoreState): StoreNode | null {
    const want = pane.spec && pane.spec.node_id;
    const list = (st.nodes || []).filter(isWorkNode);
    return (
      list.find((n) => n.id === want) ||
      (st.nodes || []).find((n) => n.id === want) ||
      list[0] ||
      null
    );
  }

  function resolveNodeAgents(n: StoreNode, st: StoreState): string[] {
    const seen = new Set<string>();
    const out: string[] = [];
    const agents = (st && st.agents) || [];
    const edges = (st && st.edges) || [];
    const push = (aid: string): void => {
      if (aid && !seen.has(aid)) {
        seen.add(aid);
        out.push(aid);
      }
    };
    for (const a of agents) {
      if (a.working_on === n.id) push(a.id);
    }
    for (const e of edges) {
      if (e.src === n.id && String(e.dst || '').startsWith('agent:')) {
        push(String(e.dst).slice(6));
      }
    }
    if (n.owner && agents.some((a) => a.id === n.owner)) push(n.owner);
    return out;
  }

  const MAX_PANE_DOM_CACHE = 12;
  function setBoundedPaneCache<T>(
    cache: Map<string, T>,
    key: string,
    value: T,
  ): void {
    if (cache.has(key)) cache.delete(key);
    cache.set(key, value);
    while (cache.size > MAX_PANE_DOM_CACHE) {
      const oldest = cache.keys().next().value;
      if (oldest === undefined) break;
      cache.delete(oldest);
    }
  }
  function paneStoreCacheKey(st: StoreState, paneId: string): string {
    return `${typeof st.active_store_id === 'string' ? st.active_store_id : ''}:${paneId}`;
  }

  interface NodesDomCache {
    composer: HTMLElement;
    list: HTMLElement;
    nodesRef: StoreNode[] | undefined;
    nodesLen: number;
    agentsRef: StoreState['agents'];
    edgesRef: StoreEdge[] | undefined;
    selId: string;
    builtAllBase: boolean;
    rowById: Map<string, {sig: string; el: HTMLElement}>;
    paneId: string;
    winId: string;
    ctx: WidgetMountContext;
  }
  const nodesDomCache = new WeakMap<HTMLElement, NodesDomCache>();
  const nodesDomCacheByPaneId = new Map<string, NodesDomCache>();

  function setImpRowSelected(row: HTMLElement, selected: boolean): void {
    row.classList.toggle('selected', selected);
    const btn = row.querySelector<HTMLElement>('.imp-row-trigger');
    if (btn && btn.hasAttribute('aria-pressed')) {
      btn.setAttribute('aria-pressed', selected ? 'true' : 'false');
    }
  }

  regWidget(
    host,
    'nodes',
    'Nodes',
    {preserveDom: true},
    (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      if (body.dataset.preserveDom !== 'nodes')
        body.dataset.preserveDom = 'nodes';
      if (body.dataset.widget !== 'nodes') body.dataset.widget = 'nodes';
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      const st = host.state();
      const rawNodes = st.nodes || [];
      const nodesCacheKey = paneStoreCacheKey(st, pane.id);
      const existing =
        nodesDomCache.get(body) ?? nodesDomCacheByPaneId.get(nodesCacheKey);
      if (
        existing &&
        (existing.composer.parentElement !== body ||
          existing.list.parentElement !== body)
      ) {
        body.replaceChildren(existing.composer, existing.list);
        nodesDomCache.set(body, existing);
      }
      const activeScope =
        body.dataset.impNodesScope ||
        (pane.spec && typeof pane.spec.scope === 'string'
          ? pane.spec.scope
          : 'all');
      const tagFilterActive = Boolean(
        body.dataset.impNodesTagActive === '1' ||
        (pane.spec &&
          typeof pane.spec.tag_filter === 'string' &&
          pane.spec.tag_filter),
      );
      const ownedByDecorator = body.dataset.impNodesOwned === '1';
      const needsBaseRestore = Boolean(
        !ownedByDecorator &&
        existing &&
        (activeScope !== 'outstanding' || tagFilterActive) &&
        (!existing.builtAllBase ||
          existing.list.dataset.impOwnedScope === 'outstanding'),
      );
      const dataUnchanged = Boolean(
        existing &&
        !needsBaseRestore &&
        existing.composer.parentElement === body &&
        existing.list.parentElement === body &&
        existing.nodesRef === st.nodes &&
        existing.nodesLen === rawNodes.length &&
        existing.agentsRef === st.agents &&
        existing.edgesRef === st.edges,
      );

      if (dataUnchanged && existing) {
        existing.paneId = pane.id;
        existing.winId = ctx.win.id;
        existing.ctx = ctx;
        const specSel =
          pane.spec && typeof pane.spec.node_id === 'string'
            ? pane.spec.node_id
            : '';
        const selId = specSel || existing.selId;
        if (selId !== existing.selId) {
          existing.selId = selId;
          for (const ch of Array.from(existing.list.children)) {
            if (ch instanceof HTMLElement && ch.tagName === 'IMP-ROW') {
              setImpRowSelected(ch, ch.dataset.nodeId === selId);
            }
          }
        }
        return;
      }

      const nodes = rawNodes.filter(isWorkNode);
      const selId =
        (pane.spec &&
          typeof pane.spec.node_id === 'string' &&
          pane.spec.node_id) ||
        (nodes[0] && nodes[0].id) ||
        '';

      const composer =
        existing?.composer ??
        createComposer({
          placeholder: 'New node title',
          submitLabel: '+ Node',
          draftKey: 'nodes:quick',
          onSubmit: async (title) => {
            const res = await host.api<{error?: string}>('/api/node', {
              body: {tags: ['task'], body: {title, status: 'open'}},
            });
            host.toast(
              res.ok
                ? `Created node: ${title}`
                : res.data?.error || 'Create failed',
              res.ok ? 'ok' : 'err',
            );
            return res.ok;
          },
        });

      const list = existing?.list ?? host.el('div', {class: 'w-list'});
      delete list.dataset.impOwnedScope;
      const prevRows =
        existing?.rowById ?? new Map<string, {sig: string; el: HTMLElement}>();
      const nextRows = new Map<string, {sig: string; el: HTMLElement}>();
      const useInitial20 =
        !existing && activeScope === 'outstanding' && !tagFilterActive;
      const initialCap = ownedByDecorator ? 0 : useInitial20 ? 20 : 60;
      const cacheRef: NodesDomCache = existing ?? {
        composer,
        list,
        nodesRef: st.nodes,
        nodesLen: rawNodes.length,
        agentsRef: st.agents,
        edgesRef: st.edges,
        selId,
        builtAllBase: !ownedByDecorator && !useInitial20,
        rowById: nextRows,
        paneId: pane.id,
        winId: ctx.win.id,
        ctx,
      };
      cacheRef.nodesRef = st.nodes;
      cacheRef.nodesLen = rawNodes.length;
      cacheRef.agentsRef = st.agents;
      cacheRef.edgesRef = st.edges;
      cacheRef.selId = selId;
      cacheRef.builtAllBase = !ownedByDecorator && !useInitial20;
      cacheRef.rowById = nextRows;
      cacheRef.paneId = pane.id;
      cacheRef.winId = ctx.win.id;
      cacheRef.ctx = ctx;

      const desired: Node[] = [];
      for (const n of nodes.slice(0, initialCap)) {
        const b = n.body && typeof n.body === 'object' ? n.body : {};
        const status = String(b.status || n.status || 'open');
        const linked = resolveNodeAgents(n, st);
        const rowSig = `${n.version || 0}:${status}:${linked.join(',')}:${n.store_id || ''}`;
        const hit = prevRows.get(n.id);
        let row: HTMLElement;
        if (hit && hit.sig === rowSig) {
          row = hit.el;
          setImpRowSelected(row, n.id === selId);
        } else {
          const headline = deriveNodeHeadline(n);
          const tags = [createBadge(nodeTagsOf(n)[0] || 'node')];
          if (linked.length) tags.push(createBadge(`@${linked[0]}`));
          row = createItemRow({
            selected: n.id === selId,
            leading: createStatusDot(status),
            title: n.id,
            tags,
            trailing: createBadge(humanizeNodeStatus(status), {
              variant: 'state',
              state: status,
            }),
            subtitle: headline !== n.id ? headline : undefined,
            onClick: (e) => {
              e.stopPropagation();
              void cacheRef.ctx.emit(
                'pane.select',
                {window: cacheRef.winId, pane: cacheRef.paneId, node_id: n.id},
                10,
              );
            },
          });
          row.dataset.nodeId = n.id;
        }
        nextRows.set(n.id, {sig: rowSig, el: row});
        desired.push(row);
      }
      if (!ownedByDecorator && !nodes.length) {
        desired.push(
          createStateCard({
            state: 'empty',
            title: 'No nodes in Store',
            message: 'Use the composer above to add a task node.',
          }),
        );
      }

      if (!ownedByDecorator) {
        const cur = list.children;
        const sameOrder =
          cur.length === desired.length &&
          desired.every((el, i) => cur[i] === el);
        if (!sameOrder) {
          const frag = document.createDocumentFragment();
          for (const el of desired) frag.appendChild(el);
          list.replaceChildren(frag);
        }
      }

      if (
        !existing ||
        composer.parentElement !== body ||
        list.parentElement !== body
      ) {
        body.replaceChildren(composer, list);
      }
      nodesDomCache.set(body, cacheRef);
      setBoundedPaneCache(nodesDomCacheByPaneId, nodesCacheKey, cacheRef);
    },
  );

  interface NodeDetailDomCache {
    hdr: HTMLElement;
    kv: HTMLElement;
    rawDetails: HTMLElement;
    rawPre: HTMLElement;
    rawBody: unknown;
    rawDirty: boolean;
    replyBox: HTMLElement & {config: ComposerConfig};
    currentNodeId: string;
    lastSig: string;
  }
  const nodeDetailDomCache = new WeakMap<HTMLElement, NodeDetailDomCache>();
  const nodeDetailDomCacheByPaneId = new Map<string, NodeDetailDomCache>();

  regWidget(
    host,
    'node-detail',
    'Node Detail',
    {preserveDom: true},
    (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      if (body.dataset.preserveDom !== 'node-detail')
        body.dataset.preserveDom = 'node-detail';
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      const st = host.state();
      const n = pickNode(pane, st);
      const detailCacheKey = paneStoreCacheKey(st, pane.id);
      const existing =
        nodeDetailDomCache.get(body) ??
        nodeDetailDomCacheByPaneId.get(detailCacheKey);
      if (!n) {
        nodeDetailDomCache.delete(body);
        nodeDetailDomCacheByPaneId.delete(detailCacheKey);
        body.replaceChildren(
          createStateCard({
            state: 'info',
            title: 'No node selected',
            message: 'Select a node from the list to inspect its details.',
          }),
        );
        return;
      }
      const b = n.body && typeof n.body === 'object' ? n.body : {};
      const status = String(b.status || n.status || 'open');
      const headline = deriveNodeHeadline(n);
      const linked = resolveNodeAgents(n, st);
      const detailSig = `${n.id}:${n.version || 0}:${status}:${headline}:${linked.join(',')}:${pane.id}:${ctx.win.id}`;
      if (existing && existing.lastSig === detailSig) {
        if (
          existing.hdr.parentElement !== body ||
          existing.kv.parentElement !== body ||
          existing.rawDetails.parentElement !== body ||
          existing.replyBox.parentElement !== body
        ) {
          body.replaceChildren(
            existing.hdr,
            existing.kv,
            existing.rawDetails,
            existing.replyBox,
          );
          nodeDetailDomCache.set(body, existing);
        }
        return;
      }

      const nextStatus =
        status === 'resolved' || status === 'done' ? 'open' : 'resolved';
      const toggleBtn = host.el(
        'button',
        {type: 'button', class: 'imp-btn'},
        nextStatus === 'resolved' ? 'Resolve' : 'Reopen',
      );
      toggleBtn.onclick = async () => {
        const nb = {...b, status: nextStatus};
        const res = await host.api<{error?: string}>('/api/node', {
          body: {
            id: n.id,
            tags: nodeTagsOf(n),
            body: nb,
            expected_version: n.version,
          },
        });
        host.toast(
          res.ok
            ? `${headline}: ${humanizeNodeStatus(nextStatus)}`
            : res.data?.error || 'Update failed',
          res.ok ? 'ok' : 'err',
        );
      };
      const hdrItems: HTMLElement[] = [
        host.el('strong', {title: n.id}, headline),
        createBadge(`v${host.fmtNumber(n.version || 1)}`),
        createBadge(humanizeNodeStatus(status), {
          variant: 'state',
          state: status,
        }),
      ];
      const hdr = createToolbar(hdrItems, [toggleBtn]);
      let agentVal: HTMLElement | null = null;
      if (linked.length) {
        const wrap = host.el('span', {
          style: 'display:inline-flex;flex-wrap:wrap;gap:6px',
        });
        for (const aid of linked) {
          const btn = host.el(
            'button',
            {type: 'button', class: 'w-link'},
            `@${aid}`,
          );
          btn.onclick = () => {
            if (ctx && typeof ctx.emit === 'function') {
              void ctx.emit(
                'pane.select',
                {
                  window: ctx.win.id,
                  pane: pane.id,
                  node_id: n.id,
                  agent_id: aid,
                },
                10,
              );
            }
          };
          wrap.appendChild(btn);
        }
        agentVal = wrap;
      }
      const kvItems: DetailKVPair[] = [
        ['Tags', nodeTagsOf(n).join(', ') || 'node'],
        ['ID', n.id],
        ['Title', b.title || n.title || ''],
        ['Owner', n.owner || ''],
      ];
      if (agentVal) kvItems.push(['Agents', agentVal]);
      const kv = createDetailKV(kvItems);

      if (
        existing &&
        existing.rawDetails.isConnected &&
        existing.replyBox.isConnected
      ) {
        if (existing.hdr.isConnected) existing.hdr.replaceWith(hdr);
        else body.prepend(hdr);
        if (existing.kv.isConnected) existing.kv.replaceWith(kv);
        else hdr.insertAdjacentElement('afterend', kv);
        existing.hdr = hdr;
        existing.kv = kv;
        existing.rawBody = b;
        existing.rawDirty = true;
        if ((existing.rawDetails as HTMLDetailsElement).open) {
          existing.rawPre.textContent = JSON.stringify(b, null, 2);
          existing.rawDirty = false;
        }
        existing.currentNodeId = n.id;
        existing.lastSig = detailSig;
        const ed = existing.replyBox.querySelector<HTMLElement>(
          '.imp-cmp-editor, textarea',
        );
        const hasDraft = Boolean(
          ed &&
          (ed instanceof HTMLTextAreaElement
            ? ed.value.trim()
            : (ed.textContent || '').trim()),
        );
        if (hasDraft) {
          existing.replyBox.config = {
            rich: true,
            placeholder: `Reply on ${headline}`,
            submitLabel: 'Reply',
            draftKey: `reply:${n.id}`,
            getMentions: buildConvMentions,
            getTags: buildConvTags,
            onSubmit: async (text, _raw, attachments) => {
              const targetId = existing.currentNodeId;
              const finalBody = await appendUploadedAttachments(
                text,
                attachments,
              );
              if (finalBody === null) return false;
              const res = await host.api<{error?: string}>(
                `/api/nodes/${encodeURIComponent(targetId)}/reply`,
                {body: {text: finalBody}},
              );
              host.toast(
                res.ok
                  ? `Replied on ${targetId}`
                  : res.data?.error || 'Reply failed',
                res.ok ? 'ok' : 'err',
              );
              return res.ok;
            },
          };
        } else if (ed) {
          if (ed instanceof HTMLTextAreaElement)
            ed.placeholder = `Reply on ${headline}`;
          else ed.setAttribute('data-placeholder', `Reply on ${headline}`);
        }
        return;
      }

      const rawPre = host.el('pre', {class: 'w-pre'}, '');
      const rawDetails = host.el(
        'details',
        {class: 'w-raw-details', 'data-node-raw-json': '1'},
        host.el('summary', {}, 'Raw JSON'),
        rawPre,
      ) as HTMLDetailsElement;
      const cacheObj: NodeDetailDomCache = {
        hdr,
        kv,
        rawDetails,
        rawPre,
        rawBody: b,
        rawDirty: true,
        replyBox: null as unknown as HTMLElement & {config: ComposerConfig},
        currentNodeId: n.id,
        lastSig: detailSig,
      };
      rawDetails.ontoggle = () => {
        if (rawDetails.open && cacheObj.rawDirty) {
          cacheObj.rawPre.textContent = JSON.stringify(
            cacheObj.rawBody,
            null,
            2,
          );
          cacheObj.rawDirty = false;
        }
      };
      const replyBox = createComposer({
        rich: true,
        placeholder: `Reply on ${headline}`,
        submitLabel: 'Reply',
        draftKey: `reply:${n.id}`,
        getMentions: buildConvMentions,
        getTags: buildConvTags,
        onSubmit: async (text, _raw, attachments) => {
          const targetId = cacheObj.currentNodeId;
          const finalBody = await appendUploadedAttachments(text, attachments);
          if (finalBody === null) return false;
          const res = await host.api<{error?: string}>(
            `/api/nodes/${encodeURIComponent(targetId)}/reply`,
            {body: {text: finalBody}},
          );
          host.toast(
            res.ok
              ? `Replied on ${targetId}`
              : res.data?.error || 'Reply failed',
            res.ok ? 'ok' : 'err',
          );
          return res.ok;
        },
      }) as HTMLElement & {config: ComposerConfig};
      cacheObj.replyBox = replyBox;
      nodeDetailDomCache.set(body, cacheObj);
      setBoundedPaneCache(nodeDetailDomCacheByPaneId, detailCacheKey, cacheObj);
      body.replaceChildren(hdr, kv, rawDetails, replyBox);
    },
  );

  function buildConvMentions(): ComposerMentionCandidate[] {
    const st = host.state();
    const agents = Array.isArray(st.agents) ? st.agents : [];
    const seen = new Set<string>();
    const out: ComposerMentionCandidate[] = [];
    for (const a of agents) {
      const id = String(a?.id || '').trim();
      if (!id || seen.has(`agent:${id}`)) continue;
      seen.add(`agent:${id}`);
      const role = String(a.role || 'worker');
      out.push({
        label: `@${id}`,
        insert: `@${id}`,
        handle: `agent:${id}`,
        kind: String(a.live_status || (a.online ? 'idle' : 'offline')),
        detail: `role:${role}`,
      });
    }
    for (const role of ['lead', 'worker', 'reviewer']) {
      const h = `role:${role}`;
      if (seen.has(h)) continue;
      seen.add(h);
      out.push({
        label: `@${h}`,
        insert: `@${h}`,
        handle: h,
        kind: 'role',
        detail: 'role broadcast',
      });
    }
    return out;
  }

  function buildConvTags(): ComposerTagCandidate[] {
    const st = host.state();
    const counts = new Map<string, number>();
    const nodes = Array.isArray(st.nodes) ? st.nodes : [];
    for (const node of nodes) {
      if (!Array.isArray(node.tags)) continue;
      for (const raw of node.tags) {
        const tag = String(raw || '').trim();
        if (
          !tag ||
          tag === 'replies_to' ||
          tag === 'parent' ||
          tag.startsWith('read:')
        )
          continue;
        counts.set(tag, (counts.get(tag) || 0) + 1);
      }
    }
    const tags = Array.isArray(st.tags) ? st.tags : [];
    for (const t of tags) {
      const name = String(t?.name || '').trim();
      if (
        !name ||
        name === 'replies_to' ||
        name === 'parent' ||
        name.startsWith('read:')
      )
        continue;
      if (!counts.has(name)) counts.set(name, Number(t.count || 0));
    }
    return Array.from(counts.entries())
      .map(([name, count]) => ({
        name,
        label: `#${name}`,
        insert: `#${name}`,
        detail: count ? `${count} post${count === 1 ? '' : 's'}` : 'tag',
      }))
      .sort((a, b) => a.name.localeCompare(b.name));
  }

  async function appendUploadedAttachments(
    text: string,
    attachments?: ComposerPendingAttachment[],
  ): Promise<string | null> {
    if (!attachments || attachments.length === 0) return text;
    const links: string[] = [];
    for (const att of attachments) {
      const up = await host.uploadBlob!(att);
      if (!up.ok) {
        host.toast(up.error || `Failed to upload ${att.name}`, 'err');
        return null;
      }
      const lbl = up.item.filename || att.name;
      links.push(
        up.item.is_image
          ? `![${lbl}](${up.item.url})`
          : `[${lbl}](${up.item.url})`,
      );
    }
    return text ? `${text}\n${links.join('\n')}` : links.join('\n');
  }

  const convScope = new Map<string, string>();
  const convTarget = new Map<string, string>();
  const convLinkNode = new Map<string, boolean>();

  function msgMatchesAgent(m: ConversationMessage, aid: string): boolean {
    if (!aid) return false;
    if (m.author === aid) return true;
    return (
      Array.isArray(m.to) && m.to.some((h) => h === aid || h === `agent:${aid}`)
    );
  }

  interface ConvDomCache {
    hdrWrap: HTMLElement;
    hdrSig: string;
    feed: HTMLElement & {config: FeedConfig; items: readonly FeedItemConfig[]};
    toSel: HTMLSelectElement;
    toOptsSig: string;
    metaRow: HTMLElement;
    linkWrap: HTMLElement | null;
    linkChk: HTMLInputElement | null;
    linkNodeId: string;
    composer: HTMLElement & {config: ComposerConfig};
    actions: HTMLElement;
    feedComposer: HTMLElement;
    lastAllMsgs: ConversationMessage[] | undefined;
    lastAllMsgsLen: number;
    lastAgents: StoreState['agents'];
    lastNodes: StoreNode[] | undefined;
    lastTotalMsgCount: number;
    lastShownMsgs: ConversationMessage[];
    lastFeedItems: FeedItemConfig[];
    lastFeedSig: string;
    bodyByKey: Map<string, string>;
    selThread: string;
    selNode: string;
    selAgent: string;
    mode: string;
    focusActive: boolean;
    paneId: string;
    winId: string;
    ctx: WidgetMountContext;
    hasPendingStubs: boolean;
    hydrateRafId: number;
    hydrateTimerId: number;
  }
  const INITIAL_SYNC_CONV_MSGS = 12;
  const INITIAL_SYNC_CONV_CHARS = 8000;
  const CONV_HYDRATE_CHUNK_MSGS = 12;
  const CONV_HYDRATE_CHUNK_CHARS = 16000;
  const CONV_LONG_MD_CHARS = 8000;
  const CONV_LONG_MD_TAIL_CHARS = 6000;
  const CONV_STUB_PREFIX = 'stub:';
  const CONV_FEED_EMPTY = {
    state: 'empty' as const,
    title: 'No conversation messages yet',
    message: 'Raw model and tool traces stay in Agent Detail.',
  };
  const convDomCache = new WeakMap<HTMLElement, ConvDomCache>();
  const convDomCacheByPaneId = new Map<string, ConvDomCache>();

  const cancelConvHydrate = (cache: ConvDomCache): void => {
    if (cache.hydrateRafId && typeof cancelAnimationFrame === 'function') {
      cancelAnimationFrame(cache.hydrateRafId);
    }
    cache.hydrateRafId = 0;
    if (cache.hydrateTimerId) clearTimeout(cache.hydrateTimerId);
    cache.hydrateTimerId = 0;
  };

  const buildConvFeedSig = (items: readonly FeedItemConfig[]): string =>
    items
      .map((it) => `${it.signature || it.key}:${it.selected ? 1 : 0}`)
      .join('|');

  const scheduleConvHydrate = (
    cache: ConvDomCache,
    waitTwoFrames: boolean,
  ): void => {
    cancelConvHydrate(cache);
    if (!cache.hasPendingStubs) return;
    const step = (): void => {
      cache.hydrateTimerId = 0;
      if (!cache.hasPendingStubs || !cache.feed.isConnected) return;
      const md = host.slackMarkdown?.() ?? null;
      const renderRich =
        md && typeof md.renderRichPostBody === 'function'
          ? md.renderRichPostBody.bind(md)
          : null;
      const items = cache.lastFeedItems;
      let added = 0;
      let chars = 0;
      let remaining = false;
      for (let i = items.length - 1; i >= 0; i -= 1) {
        const it = items[i];
        const sig = it.signature || '';
        if (!sig.startsWith(CONV_STUB_PREFIX)) continue;
        if (
          added >= CONV_HYDRATE_CHUNK_MSGS ||
          (added >= 1 && chars >= CONV_HYDRATE_CHUNK_CHARS)
        ) {
          remaining = true;
          break;
        }
        const raw = cache.bodyByKey.get(String(it.key)) || '';
        it.signature = sig.slice(CONV_STUB_PREFIX.length);
        it.body = renderRich
          ? markLongMdOffscreenBlocks(
              renderRich(raw, (c: string) => c, () => {}),
              raw.length,
            )
          : raw;
        added += 1;
        chars += raw.length;
      }
      cache.hasPendingStubs = remaining;
      if (added > 0) {
        cache.lastFeedSig = buildConvFeedSig(items);
        cache.feed.config = {
          className: 'w-conv-feed',
          ariaLabel: 'Agent thread conversation',
          stickToBottom: true,
          empty: CONV_FEED_EMPTY,
          items,
        };
      }
      if (remaining) scheduleConvHydrate(cache, false);
    };
    const queueTimer = (): void => {
      cache.hydrateRafId = 0;
      cache.hydrateTimerId = window.setTimeout(step, 0);
    };
    if (waitTwoFrames && typeof requestAnimationFrame === 'function') {
      cache.hydrateRafId = requestAnimationFrame(() => {
        cache.hydrateRafId = requestAnimationFrame(queueTimer);
      });
    } else {
      queueTimer();
    }
  };

  const markLongMdOffscreenBlocks = (node: Node, rawLen: number): Node => {
    if (rawLen < CONV_LONG_MD_CHARS || !(node instanceof HTMLElement)) {
      return node;
    }
    const kids = node.children;
    if (kids.length < 4) return node;
    let tailChars = 0;
    for (let i = kids.length - 1; i >= 0; i -= 1) {
      const ch = kids[i];
      if (!(ch instanceof HTMLElement)) continue;
      const len = (ch.textContent || '').length;
      if (tailChars < CONV_LONG_MD_TAIL_CHARS) {
        tailChars += len;
        continue;
      }
      const tag = ch.tagName;
      if (
        tag === 'UL' ||
        tag === 'OL' ||
        tag === 'BLOCKQUOTE' ||
        ch.classList.contains('imp-md-codeblock-wrap')
      ) {
        ch.dataset.cvBlock = '1';
        const estPx = Math.max(48, Math.round((len / 52) * 19));
        ch.style.containIntrinsicSize = `auto ${estPx}px`;
      }
    }
    return node;
  };

  const computeConvHydrateStart = (
    msgs: readonly ConversationMessage[],
  ): number => {
    let start = msgs.length;
    let added = 0;
    let chars = 0;
    while (start > 0 && added < INITIAL_SYNC_CONV_MSGS) {
      start -= 1;
      added += 1;
      chars += (msgs[start].body || '').length;
      if (chars >= INITIAL_SYNC_CONV_CHARS) break;
    }
    return start;
  };

  regWidget(
    host,
    'conversation',
    'Thread',
    {preserveDom: true},
    (body: HTMLElement, pane: TmuxPane, ctx: WidgetMountContext) => {
      if (body.dataset.preserveDom !== 'conversation')
        body.dataset.preserveDom = 'conversation';
      if (deferHiddenPaneRender(body, () => host.rerender())) return;
      const st = host.state();
      const allMsgs = Array.isArray(st.conversation) ? st.conversation : [];
      const agents = Array.isArray(st.agents) ? st.agents : [];
      const allNodes = Array.isArray(st.nodes) ? st.nodes : [];
      const spec = (pane && pane.spec) || {};
      const selThread = spec.thread_id ? String(spec.thread_id) : '';
      const selNode = spec.node_id ? String(spec.node_id) : '';
      const selAgent = spec.agent_id ? String(spec.agent_id) : '';
      const mode = convScope.get(pane.id) || 'all';
      const focusActive =
        !selThread && mode === 'focus' && Boolean(selNode || selAgent);

      const convCacheKey = paneStoreCacheKey(st, pane.id);
      const existing =
        convDomCache.get(body) ?? convDomCacheByPaneId.get(convCacheKey);
      if (existing && existing.feedComposer.parentElement !== body) {
        body.replaceChildren(existing.feedComposer);
        convDomCache.set(body, existing);
      }
      const existingMounted = Boolean(
        existing &&
        existing.feedComposer.parentElement === body &&
        existing.feedComposer.contains(existing.feed),
      );
      const sameStoreSlices = Boolean(
        existingMounted &&
        existing &&
        existing.lastAllMsgs === st.conversation &&
        existing.lastAllMsgsLen === allMsgs.length &&
        existing.lastAgents === st.agents &&
        existing.lastNodes === st.nodes,
      );

      if (
        sameStoreSlices &&
        existing &&
        existing.selThread === selThread &&
        existing.selNode === selNode &&
        existing.selAgent === selAgent &&
        existing.focusActive === focusActive &&
        existing.mode === mode &&
        existing.paneId === pane.id
      ) {
        existing.ctx = ctx;
        existing.winId = ctx.win.id;
        if (
          existing.hasPendingStubs &&
          !existing.hydrateRafId &&
          !existing.hydrateTimerId
        ) {
          scheduleConvHydrate(existing, true);
        }
        return;
      }

      const nodeById = new Map<string, StoreNode>(
        allNodes.map((n) => [n.id, n]),
      );
      const findNodeLabel = (nid: string): string => {
        const hit = nodeById.get(nid);
        return hit ? deriveNodeHeadline(hit) : shortNodeRef(nid);
      };

      const syncHeader = (cache: ConvDomCache, msgCount: number): void => {
        const hdrSig = `${msgCount}:${selThread}:${selAgent}:${selNode}:${focusActive ? 1 : 0}:${allNodes.length}`;
        if (cache.hdrSig === hdrSig && cache.hdrWrap.childElementCount > 0)
          return;
        cache.hdrSig = hdrSig;
        const leftHdr: Node[] = [
          host.el(
            'span',
            {class: 'w-count imp-num'},
            `${host.fmtNumber(msgCount)} ${msgCount === 1 ? 'message' : 'messages'}`,
          ),
        ];
        if (selThread) {
          leftHdr.push(
            createBadge(`Thread ${shortNodeRef(selThread)}`, {
              title: selThread,
            }),
          );
        } else if (selAgent || selNode) {
          const tag = [
            selAgent ? `@${selAgent}` : '',
            selNode ? findNodeLabel(selNode) : '',
          ]
            .filter(Boolean)
            .join(' · ');
          leftHdr.push(
            host.el(
              'span',
              {class: 'w-muted', ...(selNode ? {title: selNode} : {})},
              tag,
            ),
          );
        }
        const rightHdr: Node[] = [];
        if (selThread) {
          const clr = host.el(
            'button',
            {type: 'button', class: 'imp-btn'},
            'All threads',
          );
          clr.onclick = () => {
            void cache.ctx.emit(
              'pane.select',
              {window: cache.winId, pane: cache.paneId, thread_id: null},
              10,
            );
          };
          rightHdr.push(clr);
        } else if (selNode || selAgent) {
          const tog = host.el(
            'button',
            {type: 'button', class: 'imp-btn'},
            focusActive ? 'Show all' : 'Focus',
          );
          tog.onclick = () => {
            convScope.set(cache.paneId, focusActive ? 'all' : 'focus');
            host.rerender();
          };
          rightHdr.push(tog);
        }
        cache.hdrWrap.replaceChildren(createToolbar(leftHdr, rightHdr));
      };

      const syncLinkCheckbox = (cache: ConvDomCache): void => {
        if (!selNode) {
          if (cache.linkWrap) {
            cache.linkWrap.remove();
            cache.linkWrap = null;
            cache.linkChk = null;
          }
          cache.linkNodeId = '';
          return;
        }
        if (
          cache.linkNodeId === selNode &&
          cache.linkWrap &&
          cache.linkWrap.parentElement === cache.metaRow
        )
          return;
        if (cache.linkWrap) cache.linkWrap.remove();
        const checked = convLinkNode.has(pane.id)
          ? convLinkNode.get(pane.id)!
          : true;
        const selNodeLbl = findNodeLabel(selNode);
        const shortLinkLbl =
          selNodeLbl.length > 36 ? `${selNodeLbl.slice(0, 33)}…` : selNodeLbl;
        const fld = createField({
          type: 'checkbox',
          label: `Link ${shortLinkLbl}`,
          checked,
          onChange: (val) => {
            convLinkNode.set(cache.paneId, val === 'true');
          },
        });
        fld.title = selNode;
        cache.linkWrap = fld;
        cache.linkChk = fld.controlEl as HTMLInputElement | null;
        cache.linkNodeId = selNode;
        cache.metaRow.appendChild(fld);
      };

      // Fast selection-only path in 'all' mode when messages/agents/nodes didn't change.
      if (
        sameStoreSlices &&
        existing &&
        !selThread &&
        existing.selThread === '' &&
        !focusActive &&
        !existing.focusActive
      ) {
        existing.ctx = ctx;
        existing.winId = ctx.win.id;
        existing.paneId = pane.id;
        existing.selNode = selNode;
        existing.selAgent = selAgent;
        syncHeader(existing, existing.lastTotalMsgCount);
        syncLinkCheckbox(existing);
        const shown = existing.lastShownMsgs;
        const domByKey = new Map<string, HTMLElement>();
        for (const ch of Array.from(existing.feed.children)) {
          if (ch instanceof HTMLElement && ch.dataset.feedKey) {
            domByKey.set(ch.dataset.feedKey, ch);
          }
        }
        for (let i = 0; i < shown.length; i += 1) {
          const m = shown[i];
          const isMatch = Boolean(
            (selNode && m.node_id === selNode) || msgMatchesAgent(m, selAgent),
          );
          if (existing.lastFeedItems[i])
            existing.lastFeedItems[i].selected = isMatch;
          const itemEl = domByKey.get(String(m.id));
          if (itemEl) itemEl.classList.toggle('is-selected', isMatch);
        }
        if (
          existing.hasPendingStubs &&
          !existing.hydrateRafId &&
          !existing.hydrateTimerId
        ) {
          scheduleConvHydrate(existing, true);
        }
        return;
      }

      let msgs = allMsgs;
      if (selThread) {
        msgs = allMsgs.filter(
          (m) => m.thread_id === selThread || m.id === selThread,
        );
      } else if (focusActive) {
        msgs = allMsgs.filter(
          (m) =>
            (selNode && m.node_id === selNode) || msgMatchesAgent(m, selAgent),
        );
      }
      const shownMsgs = msgs.slice(-80);
      const slackMd = host.slackMarkdown?.() ?? null;

      const existingFeedElByKey = new Map<string, HTMLElement>();
      if (existing && existingMounted) {
        for (const ch of Array.from(existing.feed.children)) {
          if (ch instanceof HTMLElement && ch.dataset.feedKey) {
            existingFeedElByKey.set(ch.dataset.feedKey, ch);
          }
        }
      }

      const nextBodyByKey = new Map<string, string>();
      const prevBodyByKey = existing?.bodyByKey;
      const hashStr = (s: string): number => {
        let h = 2166136261;
        for (let i = 0; i < s.length; i += 1) {
          h ^= s.charCodeAt(i);
          h = Math.imul(h, 16777619);
        }
        return h >>> 0;
      };
      const hasRichMd = Boolean(
        slackMd && typeof slackMd.renderRichPostBody === 'function',
      );
      const agentIds = new Set(agents.map((a) => a.id));
      const hydrateStart = hasRichMd ? computeConvHydrateStart(shownMsgs) : 0;
      let hasPendingStubs = false;
      const feedItems: FeedItemConfig[] = shownMsgs.map((m, idx) => {
        const key = String(m.id);
        const bodyStr = m.body || '';
        nextBodyByKey.set(key, bodyStr);
        const isMatch = Boolean(
          (selNode && m.node_id === selNode) || msgMatchesAgent(m, selAgent),
        );
        const authorIsAgent = agentIds.has(m.author || '');
        const authorId = m.author ? String(m.author) : '';
        const nodeLbl = m.node_id ? findNodeLabel(m.node_id) : '';
        const msgSig = `${key}:${m.created_at || 0}:${authorIsAgent ? 1 : 0}:${authorId}:${(m.to || []).join(',')}:${m.node_id || ''}:${nodeLbl}:${m.thread_id || ''}:${bodyStr.length}:${hashStr(bodyStr)}`;
        const hitEl = existingFeedElByKey.get(key);
        const sameBody = Boolean(
          prevBodyByKey && prevBodyByKey.get(key) === bodyStr,
        );
        const reuseBody = Boolean(
          sameBody &&
          hitEl &&
          hitEl.dataset.feedSig === msgSig &&
          hitEl.firstElementChild,
        );

        const chips: FeedChip[] = [];
        for (const h of m.to || []) {
          const handle = String(h);
          if (handle.startsWith('agent:')) {
            const aid = handle.slice(6);
            chips.push({
              label: `To @${aid}`,
              tone: 'accent',
              onClick: () => {
                const targetCache = convDomCache.get(body);
                const c = targetCache?.ctx || ctx;
                const wId = targetCache?.winId || ctx.win.id;
                const pId = targetCache?.paneId || pane.id;
                if (c && typeof c.emit === 'function') {
                  void c.emit(
                    'pane.select',
                    {window: wId, pane: pId, agent_id: aid},
                    10,
                  );
                }
              },
            });
          } else {
            chips.push({label: `To ${handle}`, tone: 'neutral'});
          }
        }
        if (m.node_id) {
          const nodeId = m.node_id;
          chips.push({
            label: nodeLbl,
            title: nodeId,
            tone: 'neutral',
            onClick: () => {
              const targetCache = convDomCache.get(body);
              const c = targetCache?.ctx || ctx;
              const wId = targetCache?.winId || ctx.win.id;
              const pId = targetCache?.paneId || pane.id;
              if (c && typeof c.emit === 'function') {
                void c.emit(
                  'pane.select',
                  {window: wId, pane: pId, node_id: nodeId},
                  10,
                );
              }
            },
          });
        }
        if (m.thread_id) {
          const threadId = m.thread_id;
          chips.push({
            label: `Thread ${shortNodeRef(threadId)}`,
            title: threadId,
            tone: 'neutral',
            onClick: () => {
              const targetCache = convDomCache.get(body);
              const c = targetCache?.ctx || ctx;
              const wId = targetCache?.winId || ctx.win.id;
              const pId = targetCache?.paneId || pane.id;
              if (c && typeof c.emit === 'function') {
                void c.emit(
                  'pane.select',
                  {window: wId, pane: pId, thread_id: threadId},
                  10,
                );
              }
            },
          });
        }
        const deferBody = !reuseBody && hasRichMd && idx < hydrateStart;
        if (deferBody) hasPendingStubs = true;
        const itemSig = deferBody ? `${CONV_STUB_PREFIX}${msgSig}` : msgSig;
        const renderedBody: Node | string =
          reuseBody || deferBody
            ? ''
            : slackMd && typeof slackMd.renderRichPostBody === 'function'
              ? markLongMdOffscreenBlocks(
                  slackMd.renderRichPostBody(
                    bodyStr,
                    (c: string) => c,
                    () => {},
                  ),
                  bodyStr.length,
                )
              : bodyStr;
        return {
          key,
          signature: itemSig,
          author:
            authorIsAgent && authorId ? `@${authorId}` : authorId || 'human',
          avatarKind: authorIsAgent ? 'agent' : 'human',
          role: authorIsAgent ? 'agent' : 'human',
          timestampText: host.relTime(m.created_at),
          selected: isMatch,
          chips,
          bodyClassName: 'w-conv-msg-body',
          body: renderedBody,
          ...(authorIsAgent && authorId
            ? {
                onAuthorClick: () => {
                  const targetCache = convDomCache.get(body);
                  const c = targetCache?.ctx || ctx;
                  const wId = targetCache?.winId || ctx.win.id;
                  const pId = targetCache?.paneId || pane.id;
                  if (c && typeof c.emit === 'function') {
                    void c.emit(
                      'pane.select',
                      {window: wId, pane: pId, agent_id: authorId},
                      10,
                    );
                  }
                },
              }
            : {}),
        };
      });

      const feedCfg: FeedConfig = {
        className: 'w-conv-feed',
        ariaLabel: 'Agent thread conversation',
        stickToBottom: true,
        empty: CONV_FEED_EMPTY,
        items: feedItems,
      };

      const feedSig = buildConvFeedSig(feedItems);

      if (existing && existingMounted) {
        const prevThread = existing.selThread;
        existing.lastAllMsgs = st.conversation;
        existing.lastAllMsgsLen = allMsgs.length;
        existing.lastAgents = st.agents;
        existing.lastNodes = st.nodes;
        existing.lastTotalMsgCount = msgs.length;
        existing.lastShownMsgs = shownMsgs;
        existing.lastFeedItems = feedItems;
        existing.bodyByKey = nextBodyByKey;
        existing.selThread = selThread;
        existing.selNode = selNode;
        existing.selAgent = selAgent;
        existing.mode = mode;
        existing.focusActive = focusActive;
        existing.paneId = pane.id;
        existing.winId = ctx.win.id;
        existing.ctx = ctx;
        existing.hasPendingStubs = hasPendingStubs;

        syncHeader(existing, msgs.length);
        if (existing.lastFeedSig !== feedSig) {
          existing.lastFeedSig = feedSig;
          existing.feed.config = feedCfg;
        }
        if (hasPendingStubs) {
          scheduleConvHydrate(existing, true);
        } else {
          cancelConvHydrate(existing);
        }

        const savedTo = convTarget.get(pane.id) || '';
        const toOptsSig = `${agents.map((a) => a.id).join(',')}|${savedTo}`;
        if (existing.toOptsSig !== toOptsSig) {
          existing.toOptsSig = toOptsSig;
          const opts: Array<[string, string]> = [['', 'To: default']];
          for (const a of agents) opts.push([`agent:${a.id}`, `To: @${a.id}`]);
          opts.push(['role:lead', 'To: @role:lead']);
          if (savedTo && !opts.some(([v]) => v === savedTo))
            opts.push([savedTo, `To: ${savedTo}`]);
          const frag = document.createDocumentFragment();
          for (const [val, lbl] of opts) {
            const o = host.el('option', {value: val}, lbl);
            if (val === savedTo) o.selected = true;
            frag.appendChild(o);
          }
          existing.toSel.replaceChildren(frag);
        }
        syncLinkCheckbox(existing);
        if (prevThread !== selThread) {
          existing.composer.config = {
            rich: true,
            placeholder: selThread
              ? `Reply on thread ${shortNodeRef(selThread)}`
              : 'Message agents…',
            submitLabel: 'Send',
            draftKey: `conversation:${selThread || 'main'}`,
            getMentions: buildConvMentions,
            getTags: buildConvTags,
            onSubmit: async (text, _raw, attachments) => {
              const finalBody = await appendUploadedAttachments(
                text,
                attachments,
              );
              if (finalBody === null) return false;
              const reqBody: {
                body: string;
                thread_id?: string;
                node_id?: string;
                to?: string[];
              } = {body: finalBody};
              if (existing.selThread) reqBody.thread_id = existing.selThread;
              if (
                existing.selNode &&
                (!existing.linkChk || existing.linkChk.checked)
              )
                reqBody.node_id = existing.selNode;
              if (existing.toSel.value) reqBody.to = [existing.toSel.value];
              const res = await host.api<{error?: string}>('/api/reply', {
                body: reqBody,
              });
              host.toast(
                res.ok ? 'Message sent' : res.data?.error || 'Reply failed',
                res.ok ? 'ok' : 'err',
              );
              return res.ok;
            },
          };
          existing.composer.appendChild(existing.actions);
        }
        return;
      }

      const hdrWrap = host.el('div');
      const list = createFeed(feedCfg);
      list.style.flex = '1';
      list.style.minHeight = '80px';

      const toSel = host.el('select', {'aria-label': 'Recipient'});
      const opts: Array<[string, string]> = [['', 'To: default']];
      for (const a of agents) opts.push([`agent:${a.id}`, `To: @${a.id}`]);
      opts.push(['role:lead', 'To: @role:lead']);
      const savedTo = convTarget.get(pane.id) || '';
      const toOptsSig = `${agents.map((a) => a.id).join(',')}|${savedTo}`;
      if (savedTo && !opts.some(([v]) => v === savedTo))
        opts.push([savedTo, `To: ${savedTo}`]);
      for (const [val, lbl] of opts) {
        const o = host.el('option', {value: val}, lbl);
        if (val === savedTo) o.selected = true;
        toSel.appendChild(o);
      }

      const metaRow = host.el('div', {class: 'w-conv-composer-meta'});
      metaRow.appendChild(toSel);

      const actions = host.el('div', {class: 'imp-cmp-actions'}, metaRow);
      const cacheObj: ConvDomCache = {
        hdrWrap,
        hdrSig: '',
        feed: list,
        toSel,
        toOptsSig,
        metaRow,
        linkWrap: null,
        linkChk: null,
        linkNodeId: '',
        composer: null as unknown as HTMLElement & {config: ComposerConfig},
        actions,
        feedComposer: null as unknown as HTMLElement,
        lastAllMsgs: st.conversation,
        lastAllMsgsLen: allMsgs.length,
        lastAgents: st.agents,
        lastNodes: st.nodes,
        lastTotalMsgCount: msgs.length,
        lastShownMsgs: shownMsgs,
        lastFeedItems: feedItems,
        lastFeedSig: feedSig,
        bodyByKey: nextBodyByKey,
        selThread,
        selNode,
        selAgent,
        mode,
        focusActive,
        paneId: pane.id,
        winId: ctx.win.id,
        ctx,
        hasPendingStubs,
        hydrateRafId: 0,
        hydrateTimerId: 0,
      };
      toSel.onchange = () => {
        convTarget.set(cacheObj.paneId, toSel.value);
      };
      syncHeader(cacheObj, msgs.length);
      syncLinkCheckbox(cacheObj);

      const composer = createComposer({
        rich: true,
        placeholder: selThread
          ? `Reply on thread ${shortNodeRef(selThread)}`
          : 'Message agents…',
        submitLabel: 'Send',
        draftKey: `conversation:${selThread || 'main'}`,
        getMentions: buildConvMentions,
        getTags: buildConvTags,
        onSubmit: async (text, _raw, attachments) => {
          const finalBody = await appendUploadedAttachments(text, attachments);
          if (finalBody === null) return false;
          const reqBody: {
            body: string;
            thread_id?: string;
            node_id?: string;
            to?: string[];
          } = {body: finalBody};
          if (cacheObj.selThread) reqBody.thread_id = cacheObj.selThread;
          if (
            cacheObj.selNode &&
            (!cacheObj.linkChk || cacheObj.linkChk.checked)
          )
            reqBody.node_id = cacheObj.selNode;
          if (toSel.value) reqBody.to = [toSel.value];
          const res = await host.api<{error?: string}>('/api/reply', {
            body: reqBody,
          });
          host.toast(
            res.ok ? 'Message sent' : res.data?.error || 'Reply failed',
            res.ok ? 'ok' : 'err',
          );
          return res.ok;
        },
      }) as HTMLElement & {config: ComposerConfig};
      composer.appendChild(actions);
      const feedComposer = createFeedComposer({
        header: hdrWrap,
        feed: list,
        composer,
        dockClass: 'w-conv-composer-wrap',
      });
      cacheObj.composer = composer;
      cacheObj.feedComposer = feedComposer;
      convDomCache.set(body, cacheObj);
      setBoundedPaneCache(convDomCacheByPaneId, convCacheKey, cacheObj);
      body.replaceChildren(feedComposer);
      if (hasPendingStubs) scheduleConvHydrate(cacheObj, true);
    },
  );

  regWidget(host, 'edges', 'Edges', {}, (body: HTMLElement) => {
    const edges = (host.state().edges || []).slice(0, 60);
    body.appendChild(
      createStreamLog<StoreEdge>({
        mono: true,
        entries: edges,
        emptyText: 'No edges.',
        renderEntry: (e) =>
          host.el('div', {class: 'imp-stream-line'}, `${e.src} → ${e.dst}`),
      }),
    );
  });

  regWidget(host, 'events', 'Events', {}, (body: HTMLElement) => {
    const events = [...(host.state().events || [])].reverse().slice(0, 50);
    body.appendChild(
      createStreamLog<StoreEventRow>({
        mono: true,
        entries: events,
        emptyText: 'No Store events.',
        renderEntry: (ev) =>
          host.el(
            'div',
            {class: 'imp-stream-line'},
            `#${host.fmtNumber(ev.seq)} ${ev.kind} (${ev.actor || '?'} to ${ev.target || '*'}) ${JSON.stringify(
              ev.payload || {},
            )}`,
          ),
      }),
    );
  });
}
