// Pure Store graph projection, single Omni-Chat / Thread row builder & idempotent send ops (WORKBENCH.md §§2.3, 5.2, 5.4).
// Zero channels in MVP, zero DOM dependencies, zero I/O, zero cross-plugin imports.

import {
  type CanonicalWriteEdgeKind, type CommitOp, type EdgeRecord, type Handle, type JsonValue,
  type NodeRecord, type OutboxEntry, type PendingStatus, putEdge, putRepliesToEdge,
} from '@imp/core/state.js';
import {
  type KnowledgeDoc,
  type KnowledgeFormat,
  type KnowledgeKind,
  RAW_INTERNAL_ID_RE,
  extractAuxRefs,
  extractMentions,
  formatHumanPrincipal,
  humanizeAuxFallback,
  isGenericHumanHandle,
  isSelfMentionTarget,
  isSyntheticPrincipal,
  maskCodeSpans,
  normalizePrincipal,
  normalizeUserHandle,
  resolveViewerHandle,
  shortMessageId,
} from './tokens.js';
import type { AgentGraphActivity } from './mood.js';
export * from './tokens.js';
export * from './mood.js';

const LEGACY_EDGE_REPLY_TO = 'reply_to';
export const EDGE_REPLIES_TO = 'replies_to' satisfies CanonicalWriteEdgeKind;
export const EDGE_MENTIONS = 'mentions' satisfies CanonicalWriteEdgeKind;
export const EDGE_ABOUT = 'about' satisfies CanonicalWriteEdgeKind;
export const EDGE_CITES = 'cites' satisfies CanonicalWriteEdgeKind;
export const EDGE_PRODUCES = 'produces';
export const EDGE_WORKING_ON = 'working_on' satisfies CanonicalWriteEdgeKind;
export const EDGE_DERIVED_FROM = 'derived_from' satisfies CanonicalWriteEdgeKind;

export const AUTHOR_GROUP_WINDOW_MS = 5 * 60_000;
/** Max trimmed character length (~1 desktop measure line) eligible to drop the author header in a grouped non-human run. */
export const COMPACT_GROUP_MAX_CHARS = 80;

const COMPACT_BLOCK_MD_RE = /^(?:#{1,6}(?:\s|$)|>|`{3}|~{3}|(?:[-*+]|\d{1,9}[.)])\s|(?:-\s*){3,}$|(?:\*\s*){3,}$|(?:_\s*){3,}$|\|.+\|$)|<html-(?:inline|widget)\b|<br\s*\/?>|!\[[^\]]*\]\([^)]+\)/i;

function isCompactGroupable(msg: GraphMessage): boolean {
  // Always keep full author headers on human messages so follow-ups never drop the user's username.
  if (msg.authorKind === 'human' || msg.attachments.length > 0 || msg.tainted) return false;
  const text = msg.body.trim();
  if (text.length === 0 || text.length > COMPACT_GROUP_MAX_CHARS || text.includes('\n') || text.includes('\r')) {
    return false;
  }
  return !COMPACT_BLOCK_MD_RE.test(text);
}

const SHA256_RE = /^[0-9a-f]{64}$/i;
const KNOWLEDGE_KINDS = new Set(['doc', 'report', 'plot', 'dataset', 'snapshot', 'decision', 'runbook', 'note', 'artifact', 'knowledge']);
const AUDIT_TAGS = new Set(['audit', 'system', 'lifecycle']);


export type MessageDelivery = 'sending' | 'sent' | 'streaming' | 'failed' | 'edited';

export interface MessageAttachment {
  readonly blobId: string;
  readonly name: string;
  readonly mime: string;
  readonly size?: number;
  readonly width?: number;
  readonly height?: number;
  readonly url: string;
}

export interface GraphMessage {
  readonly id: string;
  readonly shortId: string;
  readonly seq: number;
  readonly author: string;
  readonly authorKind: 'human' | 'agent' | 'system';
  readonly avatar?: string;
  readonly body: string;
  readonly createdAt: number;
  readonly updatedAt: number;
  readonly version: number;
  readonly tags: readonly string[];
  readonly channel?: string;
  readonly replyTo: string | null;
  readonly rootId: string | null;
  readonly mentions: readonly string[];
  readonly about: readonly string[];
  readonly cites: readonly string[];
  readonly attachments: readonly MessageAttachment[];
  readonly replyCount: number;
  readonly replyAuthors: readonly string[];
  readonly lastReplyAt: number | null;
  readonly status: MessageDelivery;
  readonly pending: boolean;
  readonly pendingStatus?: PendingStatus;
  readonly clientOpId?: string;
  readonly errorMessage?: string;
  readonly tainted: boolean;
  readonly isAudit: boolean;
}

export interface StoreGraphProjection {
  readonly messagesById: ReadonlyMap<string, GraphMessage>;
  readonly omniMessages: readonly GraphMessage[];
  readonly repliesByRoot: ReadonlyMap<string, readonly GraphMessage[]>;
  readonly knowledgeById: ReadonlyMap<string, KnowledgeDoc>;
  readonly agentActivityById: ReadonlyMap<string, AgentGraphActivity>;
  readonly headSeq: number;
  readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
}

export type StreamRow =
  | { readonly kind: 'message'; readonly key: string; readonly message: GraphMessage; readonly compact: boolean; readonly isRoot?: boolean }
  | { readonly kind: 'audit'; readonly key: string; readonly message: GraphMessage }
  | { readonly kind: 'audit-cluster'; readonly key: string; readonly messages: readonly GraphMessage[]; readonly expanded: boolean }
  | { readonly kind: 'replies-divider'; readonly key: string; readonly count: number };

export interface OmniRowBuildOptions {
  readonly unreadWatermarkSeq?: number | null;
  readonly isUnread?: ((msg: GraphMessage) => boolean) | null;
  readonly selfId?: string;
  readonly groupWindowMs?: number;
  readonly expandedAuditKeys?: ReadonlySet<string>;
}

export interface OmniRowBuildResult {
  readonly rows: readonly StreamRow[];
  readonly unreadAfterKey: string | null;
  readonly unreadCount: number;
  readonly unreadMentionCount: number;
}

/** Compact per-reply metadata from `/api/feed` `reply_summaries[root].replies` for evicted unread/mention counts. */
export interface ReplySummaryEntry {
  readonly id: string;
  readonly seq: number;
  readonly author: string;
  readonly mentions?: readonly string[];
}

export interface ReplySummary {
  readonly count: number;
  readonly lastReplyAt: number | null;
  readonly lastReplyId?: string;
  readonly authors: readonly string[];
  readonly replies?: readonly ReplySummaryEntry[];
  readonly repliesTruncated?: boolean;
}

export interface ProjectGraphOptions {
  readonly outbox?: readonly OutboxEntry[];
  readonly selfId?: string;
  readonly replySummaries?: ReadonlyMap<string, ReplySummary>;
}

export interface SendMessageInput {
  readonly id: string;
  readonly clientOpId: string;
  readonly text: string;
  readonly author?: string;
  readonly createdAt: number;
  readonly replyTo?: string | null;
  readonly channel?: string | null;
  readonly attachments?: readonly { readonly blobId: string; readonly name: string; readonly mime: string; readonly size?: number; readonly width?: number; readonly height?: number }[];
  readonly about?: readonly string[];
  readonly tags?: readonly string[];
  readonly knownRoles?: ReadonlySet<string>;
}

const isObj = (v: unknown): v is Record<string, JsonValue> => typeof v === 'object' && v !== null && !Array.isArray(v);
const asStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const asNum = (v: unknown): number | null => (typeof v === 'number' && Number.isFinite(v) ? v : null);
const asBool = (v: unknown): boolean => v === true;
const cleanLine = (s: string, max: number): string => {
  const flat = s.replace(/[\x00-\x1f\x7f]+/g, ' ').replace(/\s+/g, ' ').trim();
  return flat.length <= max ? flat : `${flat.slice(0, Math.max(1, max - 1)).trimEnd()}…`;
};
const addUniq = (arr: string[], v: string): void => { if (v && !arr.includes(v)) arr.push(v); };

function stripHandle(h: Handle | string): { readonly prefix: string; readonly id: string } {
  const i = h.indexOf(':');
  return i > 0 ? { prefix: h.slice(0, i), id: h.slice(i + 1) } : { prefix: 'node', id: h };
}


function parseAttachments(raw: unknown): readonly MessageAttachment[] {
  if (!Array.isArray(raw)) return [];
  const out: MessageAttachment[] = [];
  for (const item of raw) {
    if (!isObj(item)) continue;
    const blobId = asStr(item['blobId'] ?? item['blob_id'] ?? item['sha256']);
    if (!blobId || !/^[a-z0-9][a-z0-9_-]{0,127}$/i.test(blobId)) continue;
    const name = cleanLine(asStr(item['name'] ?? item['filename'] ?? item['title']) || blobId.slice(0, 12), 120);
    const mime = asStr(item['mime'] ?? item['mime_type'] ?? item['content_type']) || 'application/octet-stream';
    const size = asNum(item['size'] ?? item['size_bytes'] ?? item['bytes']);
    const width = asNum(item['width']);
    const height = asNum(item['height']);
    out.push({
      blobId,
      name,
      mime,
      url: `/api/blobs/${encodeURIComponent(blobId)}`,
      ...(size !== null && size >= 0 ? { size } : {}),
      ...(width !== null && width > 0 ? { width } : {}),
      ...(height !== null && height > 0 ? { height } : {}),
    });
  }
  return out;
}

/** Selects the most specific author principal between `body.author` and `node.owner`. */
function pickRawAuthor(bodyAuthor: string | undefined, nodeOwner: string | undefined, fallback: string): string {
  const ba = typeof bodyAuthor === 'string' ? bodyAuthor.trim() : '';
  const no = typeof nodeOwner === 'string' ? nodeOwner.trim() : '';
  if (!ba) return no || fallback;
  const baHuman = /^human:/i.test(ba) || isGenericHumanHandle(ba);
  if (baHuman && isGenericHumanHandle(normalizeUserHandle(ba)) && /^human:/i.test(no)) {
    const noHandle = normalizeUserHandle(no);
    if (noHandle && !isGenericHumanHandle(noHandle)) return no;
  }
  return ba;
}

/** Projects a Store knowledge/artifact node into a `KnowledgeDoc`, resolving generic human authors to `viewerName`. */
function parseKnowledgeNode(node: NodeRecord, viewerName?: string): KnowledgeDoc | null {
  if (node.deleted) return null;
  const b = node.body;
  const tagSet = new Set(node.tags.map((t) => t.toLowerCase()));
  if (tagSet.has('message') || tagSet.has('actor') || tagSet.has('artifact_version')) return null;
  const rawKind = asStr(b['kind']).toLowerCase();
  const isKn = node.id.startsWith('kn-')
    || tagSet.has('knowledge')
    || tagSet.has('artifact')
    || tagSet.has('aux')
    || KNOWLEDGE_KINDS.has(rawKind);
  if (!isKn) return null;
  const kind: KnowledgeKind = (KNOWLEDGE_KINDS.has(rawKind) && rawKind !== 'knowledge'
    ? rawKind
    : tagSet.has('report') ? 'report'
    : tagSet.has('plot') ? 'plot'
    : tagSet.has('decision') ? 'decision'
    : tagSet.has('runbook') ? 'runbook'
    : tagSet.has('note') ? 'note'
    : tagSet.has('dataset') ? 'dataset'
    : tagSet.has('snapshot') ? 'snapshot'
    : tagSet.has('artifact') ? 'artifact'
    : 'doc') as KnowledgeKind;
  const title = cleanLine(asStr(b['title'] ?? b['name']) || humanizeAuxFallback('aux', node.id), 160);
  const summary = cleanLine(asStr(b['summary'] ?? b['description']), 280);
  const author = normalizePrincipal(pickRawAuthor(asStr(b['author']), node.owner, 'unknown'), viewerName).id;
  const rawFmt = asStr(b['format']).toLowerCase();
  const mime = asStr(b['mime'] ?? b['content_type']).toLowerCase();
  const format: KnowledgeFormat = rawFmt === 'plot-json' ? 'plot-json'
    : rawFmt === 'html' ? 'html'
    : mime.startsWith('image/') ? 'image'
    : rawFmt === 'text' || mime.startsWith('text/plain') ? 'text'
    : 'markdown';
  const body = typeof b['body'] === 'string' ? b['body'] : typeof b['content'] === 'string' ? b['content'] : '';
  const blobId = asStr(b['blob_id'] ?? b['blobId'] ?? b['sha256']);
  const links = isObj(b['links']) ? b['links'] : null;
  const firstBlob = !blobId && links && Array.isArray(links['blobs']) ? asStr(links['blobs'][0]) : blobId;
  const version = Math.max(1, Math.trunc(asNum(b['version']) ?? node.version ?? 1));
  return {
    id: node.id,
    uri: `aux://${node.id}`,
    kind,
    title,
    summary,
    author,
    version,
    format,
    body,
    ...(firstBlob ? { blobId: firstBlob } : {}),
    updatedAt: node.updated_at,
    tags: node.tags,
  };
}

interface RawMsgDraft {
  id: string;
  seq: number;
  explicitSeq: number | null;
  isOptimisticOnly: boolean;
  author: string;
  authorKind: 'human' | 'agent' | 'system';
  avatar: string;
  body: string;
  createdAt: number;
  updatedAt: number;
  version: number;
  tags: readonly string[];
  channel: string;
  replyTo: string | null;
  threadRef: string;
  parentRef: string;
  mentions: string[];
  about: string[];
  cites: string[];
  attachments: readonly MessageAttachment[];
  status: MessageDelivery;
  pending: boolean;
  pendingStatus: PendingStatus | undefined;
  clientOpId: string;
  errorMessage: string;
  tainted: boolean;
  isAudit: boolean;
}

const EXCLUDED_CHAT_POST_TAGS = new Set([
  'actor', 'agent', 'blob_ref', 'human', 'model', 'window', 'health', 'roadmap', 'project',
  'tool', 'state', 'lock', 'branch', 'feedback', 'idea', 'onboarding_state', 'ui_tmux_state',
  'ui_construction', 'task', 'goal', 'review', 'channel', 'artifact_version',
  'knowledge', 'artifact', 'aux', 'doc', 'report', 'plot', 'dataset', 'snapshot', 'decision', 'runbook', 'note',
]);

function isMessageNode(node: NodeRecord): boolean {
  if (node.deleted) return false;
  let hasPost = false;
  let excluded = false;
  for (const t of node.tags) {
    if (t === 'message') return true;
    if (t === 'post') hasPost = true;
    else if (EXCLUDED_CHAT_POST_TAGS.has(t)) excluded = true;
  }
  return hasPost && !excluded;
}

/** Threshold below which explicit `body.seq` values represent monotonic sequence counters rather than epoch-ms timestamps. */
const MONOTONIC_SEQ_MAX = 1e11;

function compareIds(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

function compareDrafts(a: RawMsgDraft, b: RawMsgDraft): number {
  if (a.pending !== b.pending && a.createdAt !== b.createdAt) return a.createdAt - b.createdAt;
  if (a.explicitSeq !== null && b.explicitSeq !== null && a.explicitSeq !== b.explicitSeq) {
    return a.explicitSeq - b.explicitSeq;
  }
  if (a.explicitSeq === null || b.explicitSeq === null) {
    if (a.createdAt !== b.createdAt) return a.createdAt - b.createdAt;
    if (a.explicitSeq !== null && b.explicitSeq === null) return -1;
    if (a.explicitSeq === null && b.explicitSeq !== null) return 1;
    return compareIds(a.id, b.id);
  }
  return (a.seq - b.seq) || (a.createdAt - b.createdAt) || compareIds(a.id, b.id);
}

/**
 * Normalizes `seq` on mixed monotonic-`seq` streams (where committed server messages carry `body.seq = 1, 2, 3`
 * while locally committed client messages carry only `created_at` epoch-ms) so `headSeq` and `lastRead` watermarks
 * never jump into epoch-ms and silence future `seq = 4, 5, ...` messages.
 */
function normalizeMonotonicSeqs(list: readonly RawMsgDraft[]): void {
  let runSeq = 0;
  let subIdx = 0;
  for (const d of list) {
    if (d.explicitSeq !== null && d.explicitSeq < MONOTONIC_SEQ_MAX) {
      if (d.explicitSeq >= runSeq) {
        runSeq = d.explicitSeq;
        subIdx = 0;
      }
      d.seq = d.explicitSeq;
    } else {
      // Strictly monotonic fractional slot in `(runSeq, runSeq + 1)` — never reaches `runSeq + 1`.
      subIdx++;
      d.seq = runSeq + (1 - 1 / (subIdx + 1));
    }
  }
}

/** Projects Store graph nodes, typed edges, and pending outbox entries into the single Omni-Chat graph (`0` channels). */
export function projectStoreGraph(
  nodes: readonly NodeRecord[],
  edges: readonly EdgeRecord[],
  opts: ProjectGraphOptions = {},
): StoreGraphProjection {
  const knowledgeById = new Map<string, KnowledgeDoc>();
  const drafts = new Map<string, RawMsgDraft>();
  const deletedVersions = new Map<string, number>();
  const confirmedOpIds = new Set<string>();
  const outboxByNodeId = new Map<string, OutboxEntry>();
  const selfId = resolveViewerHandle(opts.selfId);

  // Index active outbox message sends for optimistic delivery state + zero-duplicate reconciliation.
  const outbox = opts.outbox ?? [];
  for (const entry of outbox) {
    for (const op of entry.ops) {
      if ('PutNode' in op && op.PutNode.id && (op.PutNode.tags?.includes('message') || op.PutNode.tags?.includes('post'))) {
        outboxByNodeId.set(op.PutNode.id, entry);
      }
    }
  }

  let headSeq = 0;
  let hasMonotonicSeq = false;
  let hasMissingSeq = false;
  for (const node of nodes) {
    if (node.deleted) {
      const prevDel = deletedVersions.get(node.id);
      if (prevDel === undefined || node.version > prevDel) deletedVersions.set(node.id, node.version);
      const existing = drafts.get(node.id);
      if (existing && existing.version <= node.version) drafts.delete(node.id);
      const existingDoc = knowledgeById.get(node.id);
      if (existingDoc && existingDoc.version <= node.version) {
        knowledgeById.delete(node.id);
        if (existingDoc.blobId && knowledgeById.get(`blob:${existingDoc.blobId}`) === existingDoc) {
          knowledgeById.delete(`blob:${existingDoc.blobId}`);
        }
      }
      continue;
    }
    const delVer = deletedVersions.get(node.id);
    if (delVer !== undefined && node.version <= delVer) continue;
    if (!isMessageNode(node)) {
      const doc = parseKnowledgeNode(node, selfId);
      if (doc) {
        const prevDoc = knowledgeById.get(doc.id);
        if (prevDoc && prevDoc.version > doc.version) continue;
        knowledgeById.set(doc.id, doc);
        if (doc.blobId && SHA256_RE.test(doc.blobId) && !knowledgeById.has(`blob:${doc.blobId}`)) {
          knowledgeById.set(`blob:${doc.blobId}`, doc);
        }
      }
      continue;
    }
    const prevDraft = drafts.get(node.id);
    if (prevDraft && prevDraft.version > node.version) continue;
    const b = node.body;
    // Channel-posted `feedback` messages keep optional raw details in `body` and full formatted markdown in `text`.
    const rawBody = node.tags.includes('feedback') && typeof b['text'] === 'string' && b['text'].trim()
      ? b['text']
      : typeof b['body'] === 'string' && b['body'].trim()
        ? b['body']
        : typeof b['text'] === 'string' ? b['text'] : '';
    const attachments = parseAttachments(b['attachments']);
    if (!rawBody.trim() && attachments.length === 0) {
      if (prevDraft) drafts.delete(node.id);
      continue;
    }

    const rawAuthor = pickRawAuthor(asStr(b['author']) || asStr(b['from']), node.owner, 'human');
    const norm = normalizePrincipal(rawAuthor, selfId);
    const createdAt = asNum(b['created_at'] ?? b['createdAt'] ?? b['created_ms'] ?? b['createdMs']) ?? node.updated_at;
    const explicitSeq = asNum(b['seq']);
    const seq = explicitSeq ?? createdAt;
    const opId = asStr(b['client_op_id'] ?? b['clientOpId']);
    const ob = outboxByNodeId.get(node.id);
    const baseVer = ob?.preconditions?.find(
      (p): p is { readonly NodeVersion: { readonly id: string; readonly expected: number } } =>
        'NodeVersion' in p && p.NodeVersion.id === node.id,
    )?.NodeVersion.expected ?? 0;
    const isOptimisticOnly = ob !== undefined && ob.status !== 'acked' && explicitSeq === null && node.version <= baseVer;
    if (!isOptimisticOnly && opId) confirmedOpIds.add(opId);
    if (!isOptimisticOnly && explicitSeq !== null && explicitSeq < MONOTONIC_SEQ_MAX) {
      hasMonotonicSeq = true;
    } else if (!isOptimisticOnly && (explicitSeq === null || explicitSeq >= MONOTONIC_SEQ_MAX)) {
      hasMissingSeq = true;
    }

    const mentions: string[] = [];
    if (Array.isArray(b['to'])) {
      for (const t of b['to']) {
        const ts = asStr(t).replace(/^@/, '');
        if (ts) addUniq(mentions, ts.startsWith('agent:') ? ts.slice(6) : ts);
      }
    }
    for (const m of extractMentions(rawBody)) addUniq(mentions, m);
    const about: string[] = [];
    const nodeRef = asStr(b['node_id'] ?? b['nodeId'] ?? b['about']);
    if (nodeRef) addUniq(about, nodeRef.replace(/^node:/, ''));
    const taskRef = asStr(b['task_id'] ?? b['taskId']);
    if (taskRef) addUniq(about, taskRef.replace(/^node:/, ''));
    if (Array.isArray(b['about'])) {
      for (const x of b['about']) { const xs = asStr(x).replace(/^node:/, ''); if (xs) addUniq(about, xs); }
    }
    const cites: string[] = [];
    if (Array.isArray(b['cites'])) {
      for (const x of b['cites']) { const xs = asStr(x).replace(/^(?:node:|aux:\/\/|artifact:\/\/)/, ''); if (xs) addUniq(cites, xs); }
    }
    for (const r of extractAuxRefs(rawBody)) addUniq(cites, r.id);

    const parentRef = asStr(b['parent_id'] ?? b['parentId']).replace(/^node:/, '');
    const threadRef = asStr(b['thread_id'] ?? b['threadId']).replace(/^node:/, '');
    const explicitReply = asStr(
      b['reply_to'] ?? b['replyTo'] ?? b['parent_id'] ?? b['parentId'] ?? b['thread_id'] ?? b['threadId'],
    ).replace(/^node:/, '');
    const streaming = asBool(b['streaming']);
    const edited = asBool(b['edited']) || asNum(b['edited_at']) !== null;
    const isFailed = isOptimisticOnly && (ob.status === 'failed' || ob.status === 'conflict');
    const isPending = isOptimisticOnly && !isFailed;
    const status: MessageDelivery = isFailed ? 'failed'
      : isPending ? 'sending'
      : streaming ? 'streaming'
      : edited ? 'edited'
      : 'sent';
    const isAudit = norm.kind === 'system'
      || asBool(b['audit'])
      || asStr(b['kind']) === 'audit'
      || node.tags.some((t) => AUDIT_TAGS.has(t));

    const mergedTags = Array.isArray(b['tags'])
      ? (() => {
          const out = [...node.tags];
          for (const bt of b['tags']) {
            const clean = asStr(bt).trim().toLowerCase();
            if (clean && !out.includes(clean)) out.push(clean);
          }
          return out;
        })()
      : node.tags;

    drafts.set(node.id, {
      id: node.id,
      seq,
      explicitSeq,
      isOptimisticOnly,
      author: norm.id,
      authorKind: norm.kind,
      avatar: asStr(b['avatar']),
      body: rawBody,
      createdAt,
      updatedAt: node.updated_at,
      version: node.version,
      tags: mergedTags,
      channel: asStr(b['channel']),
      replyTo: explicitReply && explicitReply !== node.id ? explicitReply : null,
      threadRef,
      parentRef,
      mentions,
      about,
      cites,
      attachments,
      status,
      pending: isPending,
      pendingStatus: isOptimisticOnly ? ob?.status : undefined,
      clientOpId: ob?.clientOpId ?? opId,
      errorMessage: isOptimisticOnly ? (ob?.error?.message ?? ob?.conflict?.reason ?? '') : '',
      tainted: asBool(b['tainted']) || node.tags.includes('tainted'),
      isAudit,
    });
  }

  // Synthesize optimistic rows for queued/inflight/failed outbox entries not yet reflected in `nodes` (deduped by clientOpId & id).
  for (const entry of outbox) {
    if (entry.status === 'acked' || confirmedOpIds.has(entry.clientOpId)) continue;
    for (const op of entry.ops) {
      if (!('PutNode' in op)) continue;
      const pn = op.PutNode;
      if (!pn.tags?.includes('message') && !pn.tags?.includes('post')) continue;
      const id = pn.id ?? `pending-${entry.clientOpId}`;
      const opId = asStr(pn.body['client_op_id'] ?? pn.body['clientOpId']) || entry.clientOpId;
      if (confirmedOpIds.has(opId)) {
        // Confirmed server node with a different server-assigned ID already arrived — suppress optimistic copy.
        const existing = drafts.get(id);
        if (existing && (existing.pending || existing.status === 'failed')) drafts.delete(id);
        continue;
      }
      if (drafts.has(id) || deletedVersions.has(id)) continue;
      const rawBody = typeof pn.body['body'] === 'string' ? pn.body['body'] : typeof pn.body['text'] === 'string' ? pn.body['text'] : '';
      const attachments = parseAttachments(pn.body['attachments']);
      if (!rawBody.trim() && attachments.length === 0) continue;
      const norm = normalizePrincipal(asStr(pn.body['author']) || selfId, selfId);
      const createdAt = asNum(pn.body['created_at'] ?? pn.body['createdAt']) ?? entry.createdAt;
      const parentRef = asStr(pn.body['parent_id'] ?? pn.body['parentId']).replace(/^node:/, '');
      const threadRef = asStr(pn.body['thread_id'] ?? pn.body['threadId']).replace(/^node:/, '');
      const replyRef = asStr(pn.body['reply_to'] ?? pn.body['replyTo'] ?? pn.body['thread_id'] ?? pn.body['threadId']).replace(/^node:/, '');
      const isFailed = entry.status === 'failed' || entry.status === 'conflict';
      const mentions: string[] = [];
      const about: string[] = [];
      const cites: string[] = [];
      for (const eop of entry.ops) {
        if (!('PutEdge' in eop) || eop.PutEdge.src !== id) continue;
        const ek: string = eop.PutEdge.kind;
        const dst = stripHandle(eop.PutEdge.dst);
        if (ek === EDGE_MENTIONS) addUniq(mentions, dst.prefix === 'role' ? `role:${dst.id}` : dst.id);
        else if (ek === EDGE_ABOUT) addUniq(about, dst.id);
        else if (ek === EDGE_CITES || ek === EDGE_PRODUCES) addUniq(cites, dst.id);
      }
      const pendingTags = Array.isArray(pn.body['tags'])
        ? (() => {
            const out = [...pn.tags];
            for (const bt of pn.body['tags']) {
              const clean = asStr(bt).trim().toLowerCase();
              if (clean && !out.includes(clean)) out.push(clean);
            }
            return out;
          })()
        : pn.tags;
      drafts.set(id, {
        id,
        seq: createdAt,
        explicitSeq: null,
        isOptimisticOnly: true,
        author: norm.id,
        authorKind: norm.kind,
        avatar: asStr(pn.body['avatar']),
        body: rawBody,
        createdAt,
        updatedAt: createdAt,
        version: 0,
        tags: pendingTags,
        channel: asStr(pn.body['channel']),
        replyTo: replyRef && replyRef !== id ? replyRef : null,
        threadRef,
        parentRef,
        mentions,
        about,
        cites,
        attachments,
        status: isFailed ? 'failed' : 'sending',
        pending: !isFailed,
        pendingStatus: entry.status,
        clientOpId: opId,
        errorMessage: entry.error?.message ?? entry.conflict?.reason ?? '',
        tainted: false,
        isAudit: false,
      });
    }
  }

  // Drop any optimistic node whose clientOpId was echoed on a server-assigned message ID.
  if (confirmedOpIds.size > 0) {
    for (const [id, d] of drafts) {
      if ((d.pending || d.status === 'failed') && d.clientOpId && confirmedOpIds.has(d.clientOpId)) {
        drafts.delete(id);
      }
    }
  }

  // Apply typed Store graph edges (reply_to / replies_to, mentions, about, cites, produces).
  const agentLinkedNodes = new Map<string, string[]>();
  for (const edge of edges) {
    const k = edge.kind;
    const d = drafts.get(edge.src);
    if (d) {
      const dst = stripHandle(edge.dst);
      if (k === LEGACY_EDGE_REPLY_TO || k === EDGE_REPLIES_TO) {
        if (dst.id && dst.id !== d.id) d.replyTo = dst.id;
      } else if (k === EDGE_MENTIONS) {
        addUniq(d.mentions, dst.prefix === 'role' || dst.prefix === 'human' ? `${dst.prefix}:${dst.id}` : dst.id);
      } else if (k === EDGE_ABOUT) {
        addUniq(d.about, dst.id);
        if (dst.prefix === 'agent') {
          const list = agentLinkedNodes.get(dst.id) ?? [];
          addUniq(list, d.id);
          agentLinkedNodes.set(dst.id, list);
        }
      } else if (k === EDGE_CITES || k === EDGE_PRODUCES) {
        addUniq(d.cites, dst.id);
      }
      continue;
    }
    if (k === EDGE_WORKING_ON && edge.src.startsWith('agent:')) {
      const aid = edge.src.slice(6);
      const dst = stripHandle(edge.dst);
      const list = agentLinkedNodes.get(aid) ?? [];
      addUniq(list, dst.id);
      agentLinkedNodes.set(aid, list);
    }
  }

  // Resolve root thread anchors (cycle-safe) and group replies chronologically.
  const rootCache = new Map<string, string | null>();
  const resolveRoot = (d: RawMsgDraft): string | null => {
    if (!d.replyTo) return null;
    const cached = rootCache.get(d.id);
    if (cached !== undefined) return cached;
    let cur = d.replyTo;
    let hops = 0;
    while (hops++ < 32) {
      const parent = drafts.get(cur);
      if (!parent || !parent.replyTo || parent.replyTo === d.id || parent.replyTo === cur) break;
      cur = parent.replyTo;
    }
    rootCache.set(d.id, cur);
    return cur;
  };

  const replyDraftsByRoot = new Map<string, RawMsgDraft[]>();
  const rootDrafts: RawMsgDraft[] = [];
  for (const d of drafts.values()) {
    const rootId = resolveRoot(d);
    if (rootId) {
      let bucket = replyDraftsByRoot.get(rootId);
      if (!bucket) { bucket = []; replyDraftsByRoot.set(rootId, bucket); }
      bucket.push(d);
    } else {
      rootDrafts.push(d);
    }
  }

  rootDrafts.sort(compareDrafts);
  for (const bucket of replyDraftsByRoot.values()) bucket.sort(compareDrafts);

  if (hasMonotonicSeq && (hasMissingSeq || outbox.length > 0)) {
    // Normalize across the full stream in causal order so fractional seq slots stay strictly below the next `body.seq`.
    const allSorted = [...drafts.values()].sort(compareDrafts);
    normalizeMonotonicSeqs(allSorted);
  }
  for (const d of drafts.values()) {
    if (!d.isOptimisticOnly && d.seq > headSeq) headSeq = d.seq;
  }

  const replySummaries = opts.replySummaries;
  const toGraphMsg = (d: RawMsgDraft, rootId: string | null, replies: readonly RawMsgDraft[] | undefined): GraphMessage => {
    const localCount = replies?.length ?? 0;
    const summary = rootId === null ? replySummaries?.get(d.id) : undefined;
    let replyCount = localCount;
    let lastReplyAt: number | null = summary?.lastReplyAt ?? null;
    const replyAuthors: string[] = [];
    if (summary && summary.count > 0) {
      for (const raw of summary.authors) {
        if (replyAuthors.length >= 3) break;
        const normId = normalizePrincipal(raw, selfId).id;
        if (normId && !replyAuthors.includes(normId)) replyAuthors.push(normId);
      }
      let newerLive = 0;
      if (replies && localCount > 0) {
        const sTs = summary.lastReplyAt;
        const sId = summary.lastReplyId;
        for (const r of replies) {
          if (r.isOptimisticOnly) {
            newerLive += 1;
          } else if (sTs !== null && r.id !== sId) {
            // `version === 1` `updatedAt` matches the server commit timestamp stored on the reply
            // edge; edited replies fall back to `createdAt` so edits never inflate `replyCount`.
            const rTs = r.version === 1 && r.updatedAt > 0 ? r.updatedAt : r.createdAt;
            if (rTs > sTs || (rTs === sTs && sId !== undefined && r.id > sId)) newerLive += 1;
          }
        }
      }
      replyCount = Math.max(localCount, summary.count + newerLive);
    }
    if (replies && localCount > 0) {
      for (const r of replies) {
        if (lastReplyAt === null || r.createdAt > lastReplyAt) lastReplyAt = r.createdAt;
        if (replyAuthors.length < 3 && !replyAuthors.includes(r.author)) replyAuthors.push(r.author);
      }
    }
    return {
      id: d.id,
      shortId: shortMessageId(d.id),
      seq: d.seq,
      author: d.author,
      authorKind: d.authorKind,
      ...(d.avatar ? { avatar: d.avatar } : {}),
      body: d.body,
      createdAt: d.createdAt,
      updatedAt: d.updatedAt,
      version: d.version,
      tags: d.tags,
      ...(d.channel ? { channel: d.channel } : {}),
      replyTo: d.replyTo,
      rootId,
      mentions: d.mentions,
      about: d.about.length === 0
        ? d.about
        : d.about.filter((aid) => (
            aid !== d.id
            && aid !== d.replyTo
            && aid !== rootId
            && aid !== d.threadRef
            && aid !== d.parentRef
            && !drafts.has(aid)
          )),
      cites: d.cites,
      attachments: d.attachments,
      replyCount,
      replyAuthors,
      lastReplyAt,
      status: d.status,
      pending: d.pending,
      ...(d.pendingStatus ? { pendingStatus: d.pendingStatus } : {}),
      ...(d.clientOpId ? { clientOpId: d.clientOpId } : {}),
      ...(d.errorMessage ? { errorMessage: d.errorMessage } : {}),
      tainted: d.tainted,
      isAudit: d.isAudit,
    };
  };

  const messagesById = new Map<string, GraphMessage>();
  const omniMessages: GraphMessage[] = new Array(rootDrafts.length);
  for (let i = 0; i < rootDrafts.length; i++) {
    const rd = rootDrafts[i]!;
    const msg = toGraphMsg(rd, null, replyDraftsByRoot.get(rd.id));
    omniMessages[i] = msg;
    messagesById.set(msg.id, msg);
  }

  const repliesByRoot = new Map<string, readonly GraphMessage[]>();
  for (const [rootId, bucket] of replyDraftsByRoot) {
    const list: GraphMessage[] = new Array(bucket.length);
    for (let i = 0; i < bucket.length; i++) {
      const msg = toGraphMsg(bucket[i]!, rootId, undefined);
      list[i] = msg;
      messagesById.set(msg.id, msg);
    }
    repliesByRoot.set(rootId, list);
  }

  // Build per-agent activity cross-links for `swarm.agents` -> Omni-Chat projection jumps.
  const actAcc = new Map<string, { last: GraphMessage | null; recent: string[]; linked: string[] }>();
  const recordAct = (agentId: string, msg: GraphMessage, isAuthor: boolean): void => {
    if (!agentId || agentId.startsWith('role:')) return;
    let a = actAcc.get(agentId);
    if (!a) { a = { last: null, recent: [], linked: agentLinkedNodes.get(agentId)?.slice() ?? [] }; actAcc.set(agentId, a); }
    if (isAuthor || !a.last || msg.createdAt >= a.last.createdAt) {
      if (!a.last || msg.createdAt >= a.last.createdAt) a.last = msg;
    }
    a.recent.push(msg.id);
    for (const ab of msg.about) addUniq(a.linked, ab);
  };

  for (const msg of messagesById.values()) {
    if (msg.isAudit) continue;
    if (msg.authorKind === 'agent') recordAct(msg.author, msg, true);
    for (const ab of msg.about) {
      if (actAcc.has(ab) || agentLinkedNodes.has(ab)) recordAct(ab, msg, false);
    }
  }
  const agentActivityById = new Map<string, AgentGraphActivity>();
  for (const [agentId, a] of actAcc) {
    const sortedRecent = a.recent
      .slice()
      .sort((x, y) => (messagesById.get(y)!.createdAt - messagesById.get(x)!.createdAt))
      .slice(0, 5);
    const last = a.last;
    const lastThreadId = last ? (last.rootId ?? (last.replyCount > 0 ? last.id : null)) : null;
    agentActivityById.set(agentId, {
      agentId,
      lastMessageId: last?.id ?? null,
      lastThreadId,
      lastMessageAt: last?.createdAt ?? null,
      lastPreview: last ? cleanLine(last.body.replace(/<html-(?:inline|widget)[\s\S]*?<\/html-(?:inline|widget)>/gi, '[widget]'), 80) : '',
      recentMessageIds: sortedRecent,
      linkedNodeIds: a.linked,
    });
  }

  return {
    messagesById, omniMessages, repliesByRoot, knowledgeById, agentActivityById, headSeq,
    ...(replySummaries && replySummaries.size > 0 ? { replySummaries } : {}),
  };
}

/** Returns `msg.about` refs eligible for trailing entity chips, hiding self, parent/thread, raw message/node IDs, and inline `about:` duplicates. */
export function visibleAboutRefs(
  msg: Pick<GraphMessage, 'id' | 'body' | 'replyTo' | 'rootId' | 'about'>,
  knowledge?: ReadonlyMap<string, KnowledgeDoc>,
): readonly string[] {
  if (msg.about.length === 0) return [];
  const out: string[] = [];
  for (const raw of msg.about) {
    const aid = raw.trim().replace(/^node:/i, '');
    if (!aid || aid === msg.id || aid === msg.replyTo || aid === msg.rootId) continue;
    if (RAW_INTERNAL_ID_RE.test(aid) && !knowledge?.has(aid)) continue;
    if (msg.body.includes(`about:${aid}`) || out.includes(aid)) continue;
    out.push(aid);
  }
  return out;
}

function messageMatchesToken(msg: GraphMessage, tok: string): boolean {
  if (tok.startsWith('@')) {
    const who = tok.slice(1);
    if (!who) return true;
    return msg.author.toLowerCase() === who
      || msg.author.toLowerCase().includes(who)
      || msg.mentions.some((m) => m.toLowerCase() === who || m.toLowerCase().includes(who));
  }
  if (tok.startsWith('from:')) {
    const who = tok.slice(5);
    return !who || msg.author.toLowerCase().includes(who);
  }
  if (tok.startsWith('about:')) {
    const target = tok.slice(6);
    return !target || msg.about.some((a) => a.toLowerCase() === target || a.toLowerCase().includes(target));
  }
  if (tok.startsWith('cites:') || tok.startsWith('aux:') || tok.startsWith('artifact:')) {
    const raw = tok.startsWith('cites:') ? tok.slice(6) : tok.startsWith('artifact:') ? tok.slice(9) : tok.slice(4);
    const target = raw.replace(/^(?:(?:aux|artifact):)?\/\//, '');
    return !target || msg.cites.some((c) => c.toLowerCase().includes(target)) || msg.body.toLowerCase().includes(target);
  }
  if (tok.startsWith('tag:') || tok.startsWith('#')) {
    const target = tok.startsWith('tag:') ? tok.slice(4) : tok.slice(1);
    return !target || msg.tags.some((t) => t.toLowerCase() === target || t.toLowerCase().includes(target));
  }
  return msg.body.toLowerCase().includes(tok)
    || msg.author.toLowerCase().includes(tok)
    || msg.id.toLowerCase() === tok
    || msg.about.some((a) => a.toLowerCase().includes(tok))
    || msg.cites.some((c) => c.toLowerCase().includes(tok))
    || msg.mentions.some((m) => m.toLowerCase().includes(tok))
    || msg.tags.some((t) => t !== 'message' && t.toLowerCase().includes(tok));
}

export interface FilterOmniOptions {
  /** Optional predicate for `is:working` (live agent turn or active linked task/goal). */
  readonly isWorking?: (msg: GraphMessage) => boolean;
}

/** Instant projection filter over the single Omni-Chat stream (`?q=` text, `@agent`, `about:`, `cites:`, `tag:`, `is:working`). */
export function filterOmniMessages(
  omniMessages: readonly GraphMessage[],
  rawQuery: string,
  repliesByRoot?: ReadonlyMap<string, readonly GraphMessage[]>,
  opts?: FilterOmniOptions,
): readonly GraphMessage[] {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return omniMessages;
  const rawTokens = q.split(/\s+/).filter(Boolean);
  if (rawTokens.length === 0) return omniMessages;
  const wantWorking = Boolean(opts?.isWorking) && rawTokens.includes('is:working');
  const tokens = wantWorking ? rawTokens.filter((t) => t !== 'is:working') : rawTokens;
  const out: GraphMessage[] = [];
  for (const msg of omniMessages) {
    if (wantWorking && !opts!.isWorking!(msg)) continue;
    if (tokens.length === 0) { out.push(msg); continue; }
    const rootHit = tokens.every((t) => messageMatchesToken(msg, t));
    if (rootHit) { out.push(msg); continue; }
    const replies = repliesByRoot?.get(msg.id);
    if (replies && replies.some((r) => tokens.every((t) => messageMatchesToken(r, t)))) {
      out.push(msg);
    }
  }
  return out;
}

/** Builds Fenwick-virtualizable rows with 5-min consecutive non-human author grouping, audit clustering & frozen unread divider. */
export function buildOmniRows(messages: readonly GraphMessage[], opts: OmniRowBuildOptions = {}): OmniRowBuildResult {
  const n = messages.length;
  if (n === 0) return { rows: [], unreadAfterKey: null, unreadCount: 0, unreadMentionCount: 0 };

  const watermark = typeof opts.unreadWatermarkSeq === 'number' && Number.isFinite(opts.unreadWatermarkSeq)
    ? opts.unreadWatermarkSeq
    : null;
  const selfLower = normalizeUserHandle(opts.selfId ?? '') || 'user';
  const winMs = opts.groupWindowMs ?? AUTHOR_GROUP_WINDOW_MS;
  const expanded = opts.expandedAuditKeys;
  const tzOffMs = new Date().getTimezoneOffset() * 60_000;
  const dayOf = (ms: number): number => Math.floor((ms - tzOffMs) / 86_400_000);

  const rows: StreamRow[] = [];
  let lastReadRowKey: string | null = null;
  let sawRead = false;
  let unreadCount = 0;
  let unreadMentionCount = 0;
  let prevMsg: GraphMessage | null = null;
  let prevDay = 0;
  let prevWasRead = false;

  const checkUnread = opts.isUnread ?? null;
  const msgUnread = (m: GraphMessage): boolean => checkUnread
    ? checkUnread(m)
    : (watermark !== null && !m.pending && m.status !== 'failed' && m.author.toLowerCase() !== selfLower && m.seq > watermark);

  for (let i = 0; i < n; i++) {
    const msg = messages[i]!;
    const isUnread = msgUnread(msg);

    if (msg.isAudit) {
      // Cluster consecutive audit events that stay on the same side of the unread watermark.
      let j = i + 1;
      while (j < n && messages[j]!.isAudit) {
        if (msgUnread(messages[j]!) !== isUnread) break;
        j++;
      }
      if (j - i >= 2) {
        const slice = messages.slice(i, j);
        const key = `audit:${msg.id}`;
        const isExp = expanded?.has(key) === true;
        rows.push({ kind: 'audit-cluster', key, messages: slice, expanded: isExp });
        if (isExp) {
          for (const am of slice) rows.push({ kind: 'audit', key: am.id, message: am });
        }
        const tailKey = isExp ? slice[slice.length - 1]!.id : key;
        if (!isUnread) { sawRead = true; if (unreadCount === 0) lastReadRowKey = tailKey; }
        else unreadCount += slice.length;
        prevMsg = null;
        i = j - 1;
        continue;
      }
      rows.push({ kind: 'audit', key: msg.id, message: msg });
      if (!isUnread) { sawRead = true; if (unreadCount === 0) lastReadRowKey = msg.id; }
      else unreadCount++;
      prevMsg = null;
      continue;
    }

    if (isUnread) {
      unreadCount++;
      if (selfLower && msg.mentions.some((m) => isSelfMentionTarget(m, selfLower))) unreadMentionCount++;
    } else {
      sawRead = true;
      if (unreadCount === 0) lastReadRowKey = msg.id;
    }

    const day = dayOf(msg.createdAt);
    const crossesUnread = prevWasRead && isUnread;
    const compact = prevMsg !== null
      && !crossesUnread
      && prevMsg.author === msg.author
      && prevMsg.authorKind === msg.authorKind
      && prevMsg.replyCount === 0
      && prevMsg.status !== 'failed'
      && msg.status !== 'failed'
      && day === prevDay
      && msg.createdAt >= prevMsg.createdAt
      && msg.createdAt - prevMsg.createdAt <= winMs
      && isCompactGroupable(prevMsg)
      && isCompactGroupable(msg);

    rows.push({ kind: 'message', key: msg.id, message: msg, compact });
    prevMsg = msg;
    prevDay = day;
    prevWasRead = !isUnread;
  }

  const unreadAfterKey = (checkUnread !== null || watermark !== null) && sawRead && unreadCount > 0 ? lastReadRowKey : null;
  return { rows, unreadAfterKey, unreadCount, unreadMentionCount };
}

/** Builds chronological rows for `swarm.thread`: root anchor + `N replies` divider + compact-grouped replies. */
export function buildThreadRows(
  root: GraphMessage,
  replies: readonly GraphMessage[],
  groupWindowMs = AUTHOR_GROUP_WINDOW_MS,
  expandedAuditKeys?: ReadonlySet<string>,
): readonly StreamRow[] {
  const rows: StreamRow[] = [
    { kind: 'message', key: `root:${root.id}`, message: root, compact: false, isRoot: true },
    { kind: 'replies-divider', key: `divider:${root.id}`, count: replies.length },
  ];
  const sub = buildOmniRows(replies, { groupWindowMs, ...(expandedAuditKeys ? { expandedAuditKeys } : {}) });
  for (const r of sub.rows) rows.push(r);
  return rows;
}

/** Builds atomic two-way Store `CommitOp[]` for an Omni-Chat or thread-reply message with typed graph edges. */
export function buildSendMessageOps(input: SendMessageInput): readonly CommitOp[] {
  const mentions = extractMentions(input.text);
  const auxRefs = extractAuxRefs(input.text);
  const replyTo = input.replyTo?.trim() || null;
  const author = formatHumanPrincipal(input.author);
  // Keep `PutNode.tags` strictly `['message']` so capability-scoped `opScopes` never rejects topic tags;
  // persist extra user topic tags in `body.tags` (merged back on projection for `#tag` / `tag:` filtering).
  const extraTags: string[] = [];
  for (const t of input.tags ?? []) {
    const clean = t.trim().toLowerCase();
    if (clean && clean !== 'message' && !extraTags.includes(clean)) extraTags.push(clean);
  }
  const cleanAbout: string[] = [];
  for (const ab of input.about ?? []) {
    const clean = ab.trim().replace(/^node:/, '');
    if (clean && !cleanAbout.includes(clean)) cleanAbout.push(clean);
  }

  const attJson: JsonValue[] = (input.attachments ?? []).map((a) => ({
    blobId: a.blobId,
    name: a.name,
    mime: a.mime,
    ...(typeof a.size === 'number' ? { size: a.size } : {}),
    ...(typeof a.width === 'number' ? { width: a.width } : {}),
    ...(typeof a.height === 'number' ? { height: a.height } : {}),
  }));

  const rawChannel = input.channel?.trim().toLowerCase() ?? '';
  const channel = rawChannel.startsWith('channel:') ? rawChannel.slice(8).trim() : rawChannel.replace(/^#/, '').trim();
  const body: Record<string, JsonValue> = {
    body: input.text,
    author,
    created_at: input.createdAt,
    client_op_id: input.clientOpId,
    ...(channel && channel !== 'main' ? { channel } : {}),
    ...(mentions.length > 0 ? { to: [...mentions] } : {}),
    ...(replyTo ? { thread_id: replyTo, reply_to: replyTo } : {}),
    ...(cleanAbout.length > 0 ? { about: [...cleanAbout] } : {}),
    ...(auxRefs.length > 0 ? { cites: auxRefs.map((r) => r.id) } : {}),
    ...(extraTags.length > 0 ? { tags: [...extraTags] } : {}),
    ...(attJson.length > 0 ? { attachments: attJson } : {}),
  };

  const nodeTags = channel && channel !== 'main' ? ['message', `channel:${channel}`] : ['message'];
  const ops: CommitOp[] = [
    { PutNode: { id: input.id, tags: nodeTags, body } },
  ];
  if (replyTo) {
    ops.push(putRepliesToEdge(input.id, replyTo));
  }
  for (const m of mentions) {
    const ml = m.toLowerCase();
    const dst: Handle = ml.startsWith('role:')
      ? `role:${ml.slice(5)}`
      : input.knownRoles?.has(ml)
      ? `role:${ml}`
      : `agent:${m}`;
    ops.push(putEdge(input.id, dst, EDGE_MENTIONS));
  }
  for (const ref of auxRefs) {
    ops.push(putEdge(input.id, `node:${ref.id}`, EDGE_CITES));
  }
  for (const clean of cleanAbout) {
    ops.push(putEdge(input.id, `node:${clean}`, EDGE_ABOUT));
  }
  ops.push({
    EmitEvent: {
      kind: 'message',
      target: replyTo ?? input.id,
      payload: {
        message_id: input.id,
        client_op_id: input.clientOpId,
        ...(replyTo ? { reply_to: replyTo } : {}),
        ...(mentions.length > 0 ? { to: [...mentions] } : {}),
      },
    },
  });
  return ops;
}

/** Pre-rewrites `[label](aux://id)` links into bare `aux://id` outside fenced/inline code so `<imp-markdown>` passes them cleanly to chip hydration. */
export function normalizeMarkdownAuxLinks(mdText: string): string {
  const low = mdText.toLowerCase();
  if (!low.includes('](aux://') && !low.includes('](artifact://')) return mdText;
  const masked = maskCodeSpans(mdText);
  const re = /\[([^\]\n]{1,160})\]\((aux|artifact):\/\/([a-z0-9][a-z0-9._-]{0,63})\)/gi;
  let out = '';
  let cursor = 0;
  let m: RegExpExecArray | null;
  while ((m = re.exec(masked)) !== null) {
    out += `${mdText.slice(cursor, m.index)}${m[2]!.toLowerCase()}://${m[3]!}`;
    cursor = m.index + m[0].length;
  }
  return cursor === 0 ? mdText : `${out}${mdText.slice(cursor)}`;
}

function pickPrincipalField(body: Readonly<Record<string, unknown>>, key: string): string {
  const v = body[key];
  if (typeof v === 'string') return v.trim();
  if (Array.isArray(v)) {
    for (let i = v.length - 1; i >= 0; i--) {
      const item = v[i];
      if (typeof item === 'string' && item.trim()) return item.trim();
    }
  }
  return '';
}

/**
 * Picks the most concrete active principal from a task/goal body, preferring dispatched
 * reviewer (when `in_review`) or dispatched worker/agent/PM instances over generic role/owner fields.
 */
export function resolveWorkAssignee(
  body: Readonly<Record<string, unknown>> | null | undefined,
  status?: string,
  opts?: { readonly preferReviewer?: boolean },
): string {
  if (!body) return '';
  const st = (status ?? '').trim().toLowerCase();
  const prefRev = opts?.preferReviewer ?? (st === 'in_review' || st === 'review');
  const rev = pickPrincipalField(body, 'dispatched_reviewer') || pickPrincipalField(body, 'dispatched_reviewers');
  const wrk = pickPrincipalField(body, 'dispatched_worker')
    || pickPrincipalField(body, 'dispatched_workers')
    || pickPrincipalField(body, 'dispatched_agent')
    || pickPrincipalField(body, 'dispatched_pm');
  const asg = pickPrincipalField(body, 'assignee');
  const own = pickPrincipalField(body, 'owner');
  const order = prefRev
    ? [rev, wrk, asg, own]
    : [wrk, asg, own, ...(opts?.preferReviewer === false ? [] : [rev])];
  return order.find((c) => !isSyntheticPrincipal(c)) ?? order.find(Boolean) ?? '';
}

