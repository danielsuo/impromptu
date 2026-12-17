import {channelsHost} from './types';

function I() {
  return channelsHost();
}
const NON_POST_TAGS = new Set([
  'actor',
  'agent',
  'human',
  'branch',
  'feedback',
  'idea',
  'model',
  'onboarding_state',
  'ui_tmux_state',
  'ui_construction',
  'window',
  'health',
  'roadmap',
  'project',
  'tool',
  'state',
  'lock',
]);
const STRUCTURAL_EDGE_TAGS = new Set(['replies_to', 'parent']);
const SYSTEM_ENTITY_TAGS = new Set([
  ...NON_POST_TAGS,
  ...STRUCTURAL_EDGE_TAGS,
  'post',
  'message',
  'task',
  'note',
  'feature',
  'report',
  'artifact',
  'artifact_version',
  'inbox',
  'digest',
  'decision',
  'metric',
  'mentions',
  'forked_from',
]);
const READ_TAG_PREFIX = 'read:';

function nodeTags(n: StoreNode): string[] {
  return Array.isArray(n.tags) ? n.tags.map((t) => String(t || '').toLowerCase()) : [];
}

function isNonChannelTag(tag: string): boolean {
  return (
    !tag ||
    SYSTEM_ENTITY_TAGS.has(tag) ||
    isReadMarkerTag(tag) ||
    tag.startsWith('role:')
  );
}

/**
 * Returns true when a tag marks a node as read by an actor (`read:<actor>`).
 * @param {string} raw Tag name to inspect.
 * @return {boolean} True if `raw` is a `read:<actor>` marker tag.
 */
export function isReadMarkerTag(raw: string): boolean {
    return normalizeChannelName(raw).startsWith(READ_TAG_PREFIX);
  }

/**
 * Extracts the normalized actor from a `read:<actor>` marker tag, or `""`.
 * @param {string} raw Tag name to inspect.
 * @return {string} Normalized actor identifier, or empty string.
 */
export function extractReadActor(raw: string): string {
    const norm = normalizeChannelName(raw);
    return norm.startsWith(READ_TAG_PREFIX) ? norm.slice(READ_TAG_PREFIX.length).trim() : '';
  }

const MAX_NORMALIZED_CHANNEL_CACHE = 2048;
const normalizedChannelCache = new Map<string, string>();

export function normalizeChannelName(raw: string): string {
    const key = typeof raw === 'string' ? raw : String(raw || '');
    const hit = normalizedChannelCache.get(key);
    if (hit !== undefined) return hit;
    const norm = key
      .trim()
      .replace(/^#+/, '')
      .toLowerCase()
      .replace(/\s+/g, '-')
      .replace(/-+/g, '-');
    if (normalizedChannelCache.size >= MAX_NORMALIZED_CHANNEL_CACHE) {
      normalizedChannelCache.clear();
    }
    normalizedChannelCache.set(key, norm);
    return norm;
  }

export function isValidChannelName(name: string): boolean {
    return (
      Boolean(name) &&
      !isReadMarkerTag(name) &&
      /^[a-z0-9][a-z0-9:._/-]*$/.test(name) &&
      !name.includes('::')
    );
  }

export function displayChannel(name: string): string {
    const clean = normalizeChannelName(name) || 'general';
    return `#${clean}`;
  }

  function collectSlackCandidates(st: StoreState): {
    nodesById: Map<string, StoreNode>;
    postCandidates: StoreNode[];
    branchIds: Set<string>;
  } {
    const nodesById = new Map<string, StoreNode>();
    const branchIds = new Set<string>();
    const postCandidates: StoreNode[] = [];
    for (const n of st.nodes || []) {
      if (!n || n.deleted) continue;
      nodesById.set(n.id, n);
      if (nodeTags(n).includes('branch')) {
        branchIds.add(n.id);
      }
    }
    for (const n of st.nodes || []) {
      if (!n || n.deleted) continue;
      if (nodeTags(n).some((t) => NON_POST_TAGS.has(t))) continue;
      const b = n.body && typeof n.body === 'object' ? n.body : {};
      const threadRef = typeof b.thread_id === 'string' ? b.thread_id.trim() : '';
      const replyRef = typeof b.reply_to === 'string' ? b.reply_to.trim() : '';
      const nodeRef = typeof b.node_id === 'string' ? b.node_id.trim() : '';
      // Keep isolated branch replies out of the parent Slack thread & channel feed.
      if (
        (threadRef && branchIds.has(threadRef)) ||
        (replyRef && branchIds.has(replyRef)) ||
        (nodeRef && branchIds.has(nodeRef))
      ) {
        continue;
      }
      postCandidates.push(n);
    }
    return { nodesById, postCandidates, branchIds };
  }

  function linkSlackReplies(
    st: StoreState,
    postCandidates: StoreNode[],
    nodesById: Map<string, StoreNode>,
    branchIds: Set<string>,
  ): {
    replyParentByNode: Map<string, string>;
    mentionsByNode: Map<string, string[]>;
    replyCreatedAtByNode: Map<string, number>;
  } {
    const directParent = new Map<string, string>();
    const replyEdgeCreatedAt = new Map<string, number>();
    const mentionsByNode = new Map<string, string[]>();
    for (const e of st.edges || []) {
      if (!e || !e.src || !e.dst) continue;
      if (e.dst.startsWith('agent:') || e.dst.startsWith('role:')) {
        let mlist = mentionsByNode.get(e.src);
        if (!mlist) {
          mlist = [];
          mentionsByNode.set(e.src, mlist);
        }
        if (!mlist.includes(e.dst)) mlist.push(e.dst);
        continue;
      }
      if (!e.dst.startsWith('node:')) continue;
      const targetId = e.dst.slice('node:'.length);
      if (!targetId || targetId === e.src) continue;
      const ek = String(e.kind || '').trim().toLowerCase();
      if (ek === 'forked_from' || branchIds.has(e.src) || branchIds.has(targetId)) {
        continue;
      }
      if (ek === 'replies_to' || ek === 'parent') {
        directParent.set(e.src, targetId);
        if (typeof e.created_at === 'number' && e.created_at > 0) {
          replyEdgeCreatedAt.set(e.src, e.created_at);
        }
      } else if (
        !directParent.has(e.src) &&
        !ek &&
        nodesById.has(e.src) &&
        nodesById.has(targetId)
      ) {
        directParent.set(e.src, targetId);
        if (typeof e.created_at === 'number' && e.created_at > 0) {
          replyEdgeCreatedAt.set(e.src, e.created_at);
        }
      }
    }
    for (const n of postCandidates) {
      if (directParent.has(n.id)) continue;
      const b = n.body && typeof n.body === 'object' ? n.body : {};
      const replyRef =
        typeof b.reply_to === 'string' && b.reply_to.trim()
          ? b.reply_to.trim()
          : typeof b.node_id === 'string' && b.node_id.trim()
            ? b.node_id.trim()
            : '';
      if (replyRef && replyRef !== n.id && nodesById.has(replyRef)) {
        directParent.set(n.id, replyRef);
      }
    }

    const replyParentByNode = new Map<string, string>();
    for (const srcId of directParent.keys()) {
      let cur = directParent.get(srcId)!;
      const seen = new Set<string>([srcId]);
      while (directParent.has(cur) && !seen.has(cur)) {
        seen.add(cur);
        cur = directParent.get(cur)!;
      }
      replyParentByNode.set(srcId, cur);
    }
    return { replyParentByNode, mentionsByNode, replyCreatedAtByNode: replyEdgeCreatedAt };
  }

  function collectSlackChannels(
    st: StoreState,
    postCandidates: StoreNode[],
    tagsByNode: Map<string, string[]>,
    rootsByChannel: Map<string, StoreNode[]>,
    resolveTag: (raw: string) => string,
    activeChannelTag: string,
  ): Array<{ name: string; rootCount: number }> {
    const channelNames = new Set<string>(['general']);
    if (activeChannelTag) channelNames.add(activeChannelTag);
    for (const t of st.tags || []) {
      if (!t) continue;
      const name = resolveTag(t.name);
      if (isNonChannelTag(name)) continue;
      channelNames.add(name);
    }
    for (const n of postCandidates) {
      for (const tag of tagsByNode.get(n.id) || []) channelNames.add(tag);
    }
    return Array.from(channelNames)
      .map((name) => ({ name, rootCount: (rootsByChannel.get(name) || []).length }))
      .sort((a, b) => {
        if (a.name === 'general' && b.name !== 'general') return -1;
        if (b.name === 'general' && a.name !== 'general') return 1;
        if (b.rootCount !== a.rootCount) return b.rootCount - a.rootCount;
        return a.name.localeCompare(b.name);
      });
  }

const MAX_INDEX_MEMO_SLOTS = 4;
interface SlackIndexMemoEntry {
  activeChannel: string;
  sigA: number;
  sigB: number;
  counts: string;
  index: SlackIndexData;
}
const slackIndexMemos: SlackIndexMemoEntry[] = [];

/**
 * Mix a 32-bit integer into a running FNV-1a hash accumulator.
 * @param {number} h
 * @param {number} v
 * @return {number}
 */
function mixHash(h: number, v: number): number {
  return Math.imul(h ^ v, 16777619) >>> 0;
}

/**
 * Mix a string into an FNV-1a accumulator (full scan up to 128 chars, strided above).
 * @param {number} h
 * @param {string} s
 * @return {number}
 */
function mixStr(h: number, s: string): number {
  const len = s.length;
  let out = mixHash(h, len);
  if (len <= 128) {
    for (let i = 0; i < len; i++) out = mixHash(out, s.charCodeAt(i));
    return out;
  }
  const step = Math.max(2, len >> 5);
  for (let i = 0; i < len; i += step) out = mixHash(out, s.charCodeAt(i));
  return mixHash(out, s.charCodeAt(len - 1));
}

/**
 * Mix every code unit of a short identifier/tag string into an FNV-1a accumulator.
 * @param {number} h
 * @param {string} s
 * @return {number}
 */
function mixStrFull(h: number, s: string): number {
  let out = mixHash(h, s.length);
  for (let i = 0; i < s.length; i++) {
    out = mixHash(out, s.charCodeAt(i));
  }
  return out;
}

/**
 * Compute a lightweight structural and content fingerprint for `buildSlackIndex` memoization.
 * @param {!StoreState} st
 * @return {{sigA: number, sigB: number, counts: string}}
 */
function computeSlackIndexSignature(st: StoreState): {
  sigA: number;
  sigB: number;
  counts: string;
} {
  const nodes = st.nodes || [];
  const nodeTagLinks = st.node_tags || [];
  const edges = st.edges || [];
  const tags = st.tags || [];
  let a = 2166136261 >>> 0;
  let b = 0x9e3779b9 >>> 0;

  for (const n of nodes) {
    if (!n) continue;
    a = mixStrFull(a, n.id || '');
    a = mixHash(a, n.deleted ? 1 : 0);
    const ts = Number(n.updated_at || n.created_at || 0);
    a = mixHash(a, ts | 0);
    b = mixHash(b, Math.floor(ts / 0x100000000) | 0);
    if (typeof n.title === 'string' && n.title) b = mixStr(b, n.title);
    const inlineTags = n.tags;
    if (Array.isArray(inlineTags) && inlineTags.length) {
      a = mixHash(a, inlineTags.length);
      for (const tg of inlineTags) b = mixStrFull(b, String(tg || ''));
    }
    const body = n.body;
    if (body && typeof body === 'object') {
      if (typeof body.text === 'string') b = mixStr(b, body.text);
      else if (typeof body.body === 'string') b = mixStr(b, body.body);
      if (typeof body.reply_to === 'string') a = mixStr(a, body.reply_to);
      if (typeof body.thread_id === 'string') a = mixStr(a, body.thread_id);
      if (typeof body.node_id === 'string') a = mixStr(a, body.node_id);
      if (typeof body.author === 'string') b = mixStr(b, body.author);
      if (Array.isArray(body.attachments)) b = mixHash(b, body.attachments.length);
      if (body.reactions && typeof body.reactions === 'object') {
        const rkeys = Object.keys(body.reactions as Record<string, unknown>);
        b = mixHash(b, rkeys.length);
        for (const rk of rkeys) {
          b = mixStrFull(b, rk);
          const rv = (body.reactions as Record<string, unknown>)[rk];
          if (Array.isArray(rv)) {
            b = mixHash(b, rv.length);
            for (const voter of rv) b = mixStrFull(b, String(voter ?? ''));
          } else if (typeof rv === 'number') {
            b = mixHash(b, rv | 0);
          }
        }
      }
    }
  }
  for (const nt of nodeTagLinks) {
    if (!nt) continue;
    a = mixStrFull(a, nt.node_id || '');
    b = mixStrFull(b, nt.tag || '');
    if (typeof nt.created_at === 'number') a = mixHash(a, nt.created_at | 0);
  }
  for (const e of edges) {
    if (!e) continue;
    a = mixStrFull(a, e.src || '');
    b = mixStrFull(b, e.dst || '');
    if (e.kind) a = mixStr(a, e.kind);
    if (typeof e.created_at === 'number') b = mixHash(b, e.created_at | 0);
  }
  for (const t of tags) {
    if (t?.name) a = mixStrFull(a, t.name);
  }
  return {
    sigA: a,
    sigB: b,
    counts: `${st.active_store_id || ''}|${nodes.length}|${nodeTagLinks.length}|${edges.length}|${tags.length}`,
  };
}

export function buildSlackIndex(st: StoreState, activeChannelTag = 'general'): SlackIndexData {
    const resolveTag = normalizeChannelName;
    const normActive = activeChannelTag ? resolveTag(activeChannelTag) : '';
    const sig = computeSlackIndexSignature(st);
    for (const entry of slackIndexMemos) {
      if (
        entry.activeChannel === normActive &&
        entry.sigA === sig.sigA &&
        entry.sigB === sig.sigB &&
        entry.counts === sig.counts
      ) {
        // Verify exact `StoreNode` object references still match so in-place body edits never go stale.
        let refsMatch = true;
        for (const n of st.nodes || []) {
          if (!n || n.deleted) continue;
          if (entry.index.nodesById.get(n.id) !== n) {
            refsMatch = false;
            break;
          }
        }
        if (refsMatch) return entry.index;
      }
    }
    const { nodesById, postCandidates, branchIds } = collectSlackCandidates(st);
    const { replyParentByNode, mentionsByNode, replyCreatedAtByNode } = linkSlackReplies(
      st,
      postCandidates,
      nodesById,
      branchIds,
    );

    const tagsByNode = new Map<string, string[]>();
    const readersByNode = new Map<string, string[]>();
    const tagCreatedAt = new Map<string, number>();
    for (const nt of st.node_tags || []) {
      if (!nt || !nt.node_id || !nt.tag) continue;
      const tag = resolveTag(nt.tag);
      if (!tag || STRUCTURAL_EDGE_TAGS.has(tag)) continue;
      if (isReadMarkerTag(tag)) {
        const actor = extractReadActor(tag);
        if (actor) {
          let readers = readersByNode.get(nt.node_id);
          if (!readers) {
            readers = [];
            readersByNode.set(nt.node_id, readers);
          }
          if (!readers.includes(actor)) readers.push(actor);
        }
        continue;
      }
      if (isNonChannelTag(tag)) continue;
      let list = tagsByNode.get(nt.node_id);
      if (!list) {
        list = [];
        tagsByNode.set(nt.node_id, list);
      }
      if (!list.includes(tag)) list.push(tag);
      if (typeof nt.created_at === 'number' && nt.created_at > 0) {
        const key = `${nt.node_id}\0${tag}`;
        const prev = tagCreatedAt.get(key) || 0;
        if (nt.created_at > prev) tagCreatedAt.set(key, nt.created_at);
      }
    }

    const rootsByChannel = new Map<string, StoreNode[]>();
    const repliesByRoot = new Map<string, StoreNode[]>();
    const nodeFallbackTs = (n: StoreNode): number => Number(n.created_at || n.updated_at || 0);
    for (const n of postCandidates) {
      const rootId = replyParentByNode.get(n.id);
      if (rootId) {
        let rlist = repliesByRoot.get(rootId);
        if (!rlist) {
          rlist = [];
          repliesByRoot.set(rootId, rlist);
        }
        rlist.push(n);
        continue;
      }
      for (const tag of tagsByNode.get(n.id) || []) {
        let chRoots = rootsByChannel.get(tag);
        if (!chRoots) {
          chRoots = [];
          rootsByChannel.set(tag, chRoots);
        }
        chRoots.push(n);
      }
    }
    for (const [tag, arr] of rootsByChannel.entries()) {
      arr.sort((a, b) => {
        const ta = tagCreatedAt.get(`${a.id}\0${tag}`) || nodeFallbackTs(a);
        const tb = tagCreatedAt.get(`${b.id}\0${tag}`) || nodeFallbackTs(b);
        return ta !== tb ? ta - tb : String(a.id).localeCompare(String(b.id));
      });
    }
    for (const arr of repliesByRoot.values()) {
      arr.sort((a, b) => {
        const ta = replyCreatedAtByNode.get(a.id) || nodeFallbackTs(a);
        const tb = replyCreatedAtByNode.get(b.id) || nodeFallbackTs(b);
        return ta !== tb ? ta - tb : String(a.id).localeCompare(String(b.id));
      });
    }

    const channels = collectSlackChannels(
      st,
      postCandidates,
      tagsByNode,
      rootsByChannel,
      resolveTag,
      normActive,
    );
    const built: SlackIndexData = {
      channels,
      nodesById,
      tagsByNode,
      readersByNode,
      mentionsByNode,
      rootsByChannel,
      repliesByRoot,
      replyParentByNode,
    };
    if (slackIndexMemos.length >= MAX_INDEX_MEMO_SLOTS) {
      slackIndexMemos.shift();
    }
    slackIndexMemos.push({
      activeChannel: normActive,
      sigA: sig.sigA,
      sigB: sig.sigB,
      counts: sig.counts,
      index: built,
    });
    return built;
  }

// Strip trailing `[ui_context: ...]` agent routing metadata from post display strings.
function stripUiContextFooter(raw: string): string {
  return raw.replace(/(?:\r?\n)*\s*\[ui_context:[^\]]*\]\s*$/gi, '').trimEnd();
}

export function extractPostDisplay(n: StoreNode): {
    author: string;
    title: string;
    text: string;
    ts: number;
    attachments: SlackAttachment[];
  } {
    const b = n.body && typeof n.body === 'object' ? n.body : {};
    const author = String(b.author || b.from || n.owner || 'human');
    const rawTitle = stripUiContextFooter(
      typeof b.title === 'string' ? b.title.trim() : typeof n.title === 'string' ? n.title.trim() : '',
    );
    const rawBody = stripUiContextFooter(
      (typeof b.text === 'string' && b.text) ||
        (typeof b.body === 'string' && b.body) ||
        (typeof b.report === 'string' && b.report) ||
        (typeof b.content === 'string' && b.content) ||
        (typeof b.summary === 'string' && b.summary) ||
        (typeof b.description === 'string' && b.description) ||
        '',
    );
    const attachments: SlackAttachment[] = Array.isArray(b.attachments)
      ? (b.attachments as SlackAttachment[]).filter(
          (a) => Boolean(a && typeof a.url === 'string' && a.url.startsWith('/api/blobs/')),
        )
      : [];
    const text = rawBody || rawTitle || (attachments.length ? '' : n.id);
    const title = rawTitle && rawBody && rawTitle !== rawBody ? rawTitle : '';
    const ts = Number(n.created_at || n.updated_at || 0);
    return { author, title, text, ts, attachments };
  }

export function buildMentionCandidates(st: StoreState): ComposerMentionCandidate[] {
    const out: ComposerMentionCandidate[] = [];
    const seen = new Set<string>();
    const roles = new Set<string>(['lead', 'reviewer', 'worker', 'chat']);
    const agents = (st.agents || []).slice().sort((a, b) => {
      const ao = a.online ? 0 : 1;
      const bo = b.online ? 0 : 1;
      return ao !== bo ? ao - bo : String(a.id).localeCompare(String(b.id));
    });
    for (const a of agents) {
      const id = String(a.id || '').trim();
      if (!id || seen.has(`agent:${id}`)) continue;
      seen.add(`agent:${id}`);
      const role = I().agentRole(a);
      if (role) roles.add(role);
      out.push({
        label: `@${id}`,
        insert: `@${id}`,
        handle: `agent:${id}`,
        kind: String(a.live_status || (a.online ? 'idle' : 'offline')),
        detail: role ? `role:${role}` : undefined,
      });
    }
    for (const r of Array.from(roles).sort()) {
      const h = `role:${r}`;
      if (seen.has(h)) continue;
      seen.add(h);
      out.push({
        label: `@role:${r}`,
        insert: `@role:${r}`,
        handle: h,
        kind: 'role',
        detail: 'role broadcast',
      });
    }
    return out;
  }

export function buildTagCandidates(idx: SlackIndexData, st: StoreState): ComposerTagCandidate[] {
    const out: ComposerTagCandidate[] = [];
    const seen = new Set<string>();
    for (const ch of idx.channels) {
      if (seen.has(ch.name)) continue;
      seen.add(ch.name);
      out.push({
        name: ch.name,
        label: `#${ch.name}`,
        insert: `#${ch.name}`,
        detail: ch.rootCount ? `${ch.rootCount} post${ch.rootCount === 1 ? '' : 's'}` : 'channel',
      });
    }
    for (const t of st.tags || []) {
      const name = normalizeChannelName(t.name);
      if (!name || seen.has(name) || isNonChannelTag(name)) {
        continue;
      }
      seen.add(name);
      out.push({
        name,
        label: `#${name}`,
        insert: `#${name}`,
        detail: 'tag',
      });
    }
    return out;
  }

export async function uploadPendingAttachments(
    pending: ComposerPendingAttachment[],
  ): Promise<{ ok: true; items: SlackAttachment[] } | { ok: false; error: string }> {
    const items: SlackAttachment[] = [];
    for (const att of pending) {
      const up = await I().uploadBlob(att);
      if (!up.ok) return up;
      items.push(up.item);
    }
    return { ok: true, items };
  }
