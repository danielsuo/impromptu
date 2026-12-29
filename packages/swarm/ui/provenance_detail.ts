// In-modal expanded provenance node view, DAG inspection, Back/Escape stack & lazy /api/read hydration.

import type { BadgeTone, ImpBadge } from '@imp/components/badge.js';
import type { ImpButton } from '@imp/components/button.js';
import type { ImpClient } from '@imp/core/host/client.js';
import { getTopFocusLayer, isElementInert, registerEscapePreemptor } from '@imp/core/focus.js';
import { formatRelativeTime } from '@imp/core/format.js';
import type { EdgeRecord, Handle, NodeRecord } from '@imp/core/state.js';
import { swarmJson } from './channel_mute.js';
import { type AgentLinkOptions, RAW_INTERNAL_ID_RE, bindButtonRole, setMentionText } from './tokens.js';
import { type WaitTargetView, parseWaitingOn, readNodeWaiting } from './waiting.js';
import {
  DAG_EDGE_KINDS,
  HUMAN_WORK_ID_RE,
  NO_BLOCKER_REASON,
  type TaskDepRef,
  WAIT_RANK,
  type WorkBanner,
  type WorkItemLike,
  cleanStr as str,
  cleanStrList,
  clipText,
  extractBlockerFields,
  fmtWaitTarget,
  formatBlockedByTasks,
  formatUnblocksTasks,
  formatWorkMeta,
  isRec,
  makeBadge,
  makeIcon,
  mergeSeededWorkRef,
  mkEl,
  reconcileDomChildren,
  registerProvenanceDetailApi,
  resolveTaskBlocker,
  safeHumanTitle,
  safeSnippet,
  setAttr,
  setCodeMentionTitle,
  setData,
  setHidden,
  setText,
  stripInlineMd,
  stripNodeRef as stripNode,
  summarizeBlockerError,
} from './task_blocker.js';

export {
  DAG_EDGE_KINDS,
  HUMAN_WORK_ID_RE,
  formatWorkMeta,
  makeBadge,
  makeIcon,
  mkEl,
  safeHumanTitle,
  safeSnippet,
  setAttr,
  setData,
  setHidden,
  setText,
};

const WORK_REF_RE = /(?<![a-z0-9_-])((?:task|goal)-\d+)(?![a-z0-9_-])/gi;
const MAX_REASON = 1200;
const MAX_STACK = 16;
const MAX_NEIGHBORS = 32;
const MAX_STEPS = 8;
const MAX_DETAILS = 800;
const STEP_DONE_RE = /^\[\s*[xX]\s*\]\s*/;
const STEP_WIP_RE = /^\[\s*~\s*\]\s*/;
const STEP_TODO_RE = /^\[\s*\]\s*/;

const isModEv = (e: { metaKey?: boolean; ctrlKey?: boolean; shiftKey?: boolean; altKey?: boolean; button?: number }): boolean =>
  Boolean(e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || (typeof e.button === 'number' && e.button !== 0));

interface WorkRefLinks {
  resolve(id: string): string | null;
  onInspect(id: string): void;
}

/** Extracts unique standalone `task-N`/`goal-N` mentions (ignoring hyphenated agent/attempt IDs). */
export function extractWorkMentions(text: string, excludeId?: string): string[] {
  if (!text) return [];
  const ex = excludeId?.toLowerCase() ?? '';
  const out: string[] = [];
  for (const m of text.matchAll(WORK_REF_RE)) {
    const id = m[1]!.toLowerCase();
    if (id !== ex && !out.includes(id)) out.push(id);
  }
  return out;
}

/** Renders inline `` `code` ``, `@mention` links, and optional resolved `task-N`/`goal-N` links. */
export function setFormattedTitle(el: HTMLElement, text: string, linkOpts?: AgentLinkOptions, refs?: WorkRefLinks): void {
  if (!refs) { setCodeMentionTitle(el, text, linkOpts); return; }
  const refSig = extractWorkMentions(text).map((id) => `${id}=${refs.resolve(id) ?? ''}`).join('|');
  const sig = refSig ? `${text}\0${refSig}` : text;
  if (el.dataset['raw'] === sig) return;
  el.dataset['raw'] = sig;
  while (el.firstChild) el.removeChild(el.firstChild);
  el.textContent = '';
  const parts = text.split(/`([^`]+)`/);
  const hasRef = Boolean(refSig && refSig.split('|').some((p) => !p.endsWith('=')));
  if (parts.length === 1 && !hasRef) { setMentionText(el, parts[0]!.replace(/\*\*|__|~~/g, ''), linkOpts); return; }
  const doc = el.ownerDocument;
  const pushSpan = (v: string): void => {
    if (!v) return;
    const s = mkEl(doc, 'span');
    setMentionText(s, v, linkOpts);
    el.appendChild(s);
  };
  for (let i = 0; i < parts.length; i++) {
    const v = i % 2 ? parts[i]! : parts[i]!.replace(/\*\*|__|~~/g, '');
    if (!v) continue;
    if (i % 2) { const c = mkEl(doc, 'code'); c.textContent = v; el.appendChild(c); continue; }
    if (!hasRef) { pushSpan(v); continue; }
    let pos = 0;
    for (const m of v.matchAll(WORK_REF_RE)) {
      const id = m[1]!.toLowerCase();
      const href = refs.resolve(id);
      if (!href) continue;
      const idx = m.index ?? 0;
      pushSpan(v.slice(pos, idx));
      const a = mkEl(doc, 'a');
      a.setAttribute('href', href);
      a.dataset['workRef'] = id;
      a.textContent = m[0];
      a.addEventListener('click', (e) => { e.stopPropagation(); if (!isModEv(e)) { e.preventDefault(); refs.onInspect(id); } });
      a.addEventListener('keydown', (e) => {
        if (e.key !== 'Enter' && e.key !== ' ') return;
        e.stopPropagation();
        if (e.key === 'Enter' && isModEv(e)) return;
        e.preventDefault();
        refs.onInspect(id);
      });
      el.appendChild(a);
      pos = idx + m[0].length;
    }
    pushSpan(v.slice(pos));
  }
}

/** Builds the full unclipped blocker, decision, dependency, queued-failure, or waiting banner. */
export function buildWorkBanner(
  item: WorkItemLike,
  bucket: string,
  node: NodeRecord | null,
  deps: readonly TaskDepRef[],
): WorkBanner | null {
  if (bucket === 'done') return null;
  const b = node && isRec(node.body) ? node.body : {};
  const f = extractBlockerFields(b, node?.tags);
  const allW = (item.waitingOn ?? (node ? readNodeWaiting(node) : undefined) ?? parseWaitingOn(b['waiting_on']))
    .filter((w) => w.id.trim())
    .sort((a, c) => (WAIT_RANK[a.kind] ?? 4) - (WAIT_RANK[c.kind] ?? 4));
  const nonAgW = allW.filter((w) => w.kind !== 'agent');
  const lines: string[] = [];
  const push = (raw: string): void => {
    const t = clipText(raw, MAX_REASON);
    if (t && !lines.some((x) => x.toLowerCase().includes(t.toLowerCase()))) lines.push(t);
  };
  const pushFail = (prefix: boolean): void => {
    if (!f.fail) return;
    const msg = f.fail.raw
      ? summarizeBlockerError(f.fail.raw, 600)
      : (f.circuitOpen ? '' : (f.fail.stage === 'canary' ? 'Canary check failed.' : 'Stopped after stage error.'));
    if (msg) push(prefix ? `${f.fail.label}: ${msg}` : msg);
  };
  const pushWait = (ws: readonly WaitTargetView[]): void => {
    if (!ws.length) return;
    const who = `Waiting on ${ws.map(fmtWaitTarget).join(', ')}`;
    push(f.decQ ? `${who}: ${f.decQ}` : who);
  };

  if (bucket === 'blocked') {
    const nb = node
      ? resolveTaskBlocker({ status: item.status, body: b, tags: node.tags, waitingOn: allW, deps })
      : null;
    const blk = nb && (nb.category !== 'other' || !item.blocker || deps.length) ? nb : (item.blocker ?? nb ?? undefined);
    const head = blk && blk.label !== 'Blocked' ? `Why blocked \u00b7 ${blk.label}` : 'Why blocked';
    pushWait(nonAgW.length ? nonAgW : (blk?.category === 'waiting' ? allW : []));
    push(f.decQ);
    push(blk?.category === 'parked' ? f.explicitBlocked.replace(/^parked:\s*/i, '') : f.explicitBlocked);
    push(f.explicitParked.replace(/^parked:\s*/i, ''));
    if (f.isStopped && !f.explicitParked) push('Stopped by operator.');
    if (f.hasCancelled && !f.explicitParked) push('Cancelled.');
    pushFail(blk?.label !== f.fail?.label);
    if (f.circuitOpen) push('Retry limit reached (circuit open).');
    if (!lines.length && deps.length) push(`${formatBlockedByTasks(deps.length)} below.`);
    if (!lines.length) push(blk?.summary || item.summary || NO_BLOCKER_REASON);
    return { tone: 'danger', head, lines, ...(blk ? { blk } : {}) };
  }
  if (bucket === 'needs_decision') {
    pushWait(nonAgW.length ? nonAgW : allW);
    push(f.decQ); push(f.explicitBlocked); push(f.explicitParked);
    if (!lines.length) push(item.summary || 'Waiting on owner decision or input.');
    return { tone: 'warn', head: 'Needs decision', lines };
  }
  const qFail = bucket === 'queued' && (f.circuitOpen || Boolean(f.fail));
  if (deps.length || item.blocker?.category === 'dependency') {
    push(f.explicitBlocked); push(f.explicitParked.replace(/^parked:\s*/i, ''));
    if (qFail) { pushFail(true); if (f.circuitOpen) push('Retry limit reached (circuit open).'); }
    if (!lines.length) push(deps.length ? `${formatBlockedByTasks(deps.length)} below.` : (item.blocker?.summary ?? ''));
    return { tone: qFail ? 'warn' : 'info', head: 'Blocked by prerequisites', lines, ...(item.blocker ? { blk: item.blocker } : {}) };
  }
  if (qFail || (bucket === 'queued' && (f.explicitParked || f.explicitBlocked))) {
    push(f.explicitBlocked); push(f.explicitParked.replace(/^parked:\s*/i, ''));
    pushFail(false);
    if (f.circuitOpen) push('Retry limit reached (circuit open).');
    return { tone: 'warn', head: f.fail ? `Last attempt \u00b7 ${f.fail.label}` : 'Parked', lines };
  }
  if (nonAgW.length) {
    push(f.decQ || f.explicitBlocked || f.explicitParked);
    return { tone: 'warn', head: `Waiting on ${nonAgW.map(fmtWaitTarget).join(', ')}`, lines };
  }
  return null;
}

export interface WorkReadSnapshot {
  readonly node: NodeRecord | null;
  readonly edges: readonly EdgeRecord[];
  readonly nodes: readonly NodeRecord[];
  readonly missingIds: readonly string[];
}

function asNodeRec(raw: unknown): NodeRecord | null {
  if (!isRec(raw) || !str(raw['id']) || !Array.isArray(raw['tags']) || !isRec(raw['body'])) return null;
  return raw as unknown as NodeRecord;
}

function asDagEdges(raw: unknown, out: EdgeRecord[], seen: Set<string>): void {
  if (!Array.isArray(raw)) return;
  for (const e of raw) {
    if (!isRec(e)) continue;
    const src = str(e['src']), dst = str(e['dst']), kind = str(e['kind']);
    if (!src || !dst || !DAG_EDGE_KINDS.has(kind)) continue;
    const k = `${src}\0${kind}\0${dst}`;
    if (seen.has(k)) continue;
    seen.add(k);
    out.push({ src, dst: dst as Handle, kind, created_at: typeof e['created_at'] === 'number' ? e['created_at'] : 0 });
  }
}

const cleanGoalRef = (v: unknown): string => {
  const g = stripNode(v);
  return g && !/^(?:new|none)$/i.test(g) ? g : '';
};

/** Lazily loads one work node, its typed DAG edges, and up to 32 uncached neighbors via `/api/read`. */
export async function loadWorkReadSnapshot(
  client: ImpClient,
  id: string,
  opts: { readonly storeId?: string; readonly signal: AbortSignal; readonly hasNode: (id: string) => boolean },
): Promise<WorkReadSnapshot> {
  const sid = opts.storeId?.trim();
  const url = !sid || sid === 'default' ? '/api/read' : `/api/read?store_id=${encodeURIComponent(sid)}`;
  const post = async (reads: readonly unknown[]): Promise<readonly unknown[]> => {
    const res = await swarmJson<unknown>(client, url, {
      method: 'POST',
      cache: 'no-store',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ Snapshot: { reads } }),
      signal: opts.signal,
    });
    const snap = isRec(res) && isRec(res['Snapshot']) ? res['Snapshot']['results'] : null;
    if (!Array.isArray(snap)) throw new Error('Invalid /api/read Snapshot');
    return snap;
  };
  const r1 = await post([
    { Node: { id } },
    { Edges: { src: id, dst: null } },
    { Edges: { src: null, dst: `node:${id}` } },
  ]);
  const node = isRec(r1[0]) ? asNodeRec(r1[0]['Node']) : null;
  const edges: EdgeRecord[] = [];
  const eSeen = new Set<string>();
  if (isRec(r1[1])) asDagEdges(r1[1]['Edges'], edges, eSeen);
  if (isRec(r1[2])) asDagEdges(r1[2]['Edges'], edges, eSeen);

  const want: string[] = [];
  const add = (raw: string): void => {
    const nid = stripNode(raw);
    if (nid && nid !== id && !opts.hasNode(nid) && !want.includes(nid) && want.length < MAX_NEIGHBORS) want.push(nid);
  };
  for (const e of edges) add(stripNode(e.src) === id ? e.dst : e.src);
  if (node && isRec(node.body)) {
    const b = node.body;
    add(cleanGoalRef(b['goal_id']));
    add(cleanGoalRef(b['parent_id']));
    const dec = isRec(b['decision']) ? str(b['decision']['question']) : '';
    for (const m of extractWorkMentions([str(b['blocked_reason']), str(b['parked_reason']), str(b['blocker']), dec].join(' '), id)) add(m);
  }
  const nodes: NodeRecord[] = [];
  const missingIds: string[] = [];
  if (want.length) {
    const r2 = await post(want.map((nid) => ({ Node: { id: nid } })));
    for (let i = 0; i < want.length; i++) {
      const ri = r2[i];
      const n = isRec(ri) ? asNodeRec(ri['Node']) : null;
      if (n && !n.deleted) nodes.push(n);
      else missingIds.push(want[i]!);
    }
  }
  return { node, edges, nodes, missingIds };
}

export interface WorkDetailHost<T extends WorkItemLike> {
  readonly doc: Document;
  readonly linkOpts: AgentLinkOptions;
  readonly formatStatus: (status: string) => { readonly bucket: string; readonly label: string; readonly tone: BadgeTone };
  readonly statusRank: (status: string) => number;
  readonly summarizeNode: (node: NodeRecord) => T | null;
  readonly getBody: () => HTMLElement;
  readonly getListRow: (id: string) => HTMLElement | undefined;
  readonly getCloseBtn: () => HTMLElement;
  readonly onRender: () => void;
  readonly onOpenThread: (item: T) => void;
  readonly onOpenTask?: ((id: string) => void) | undefined;
  readonly canOpenTask?: (() => boolean) | undefined;
  readonly onOpenDiff?: ((change: string, taskId: string) => void) | undefined;
  readonly canOpenDiff?: (() => boolean) | undefined;
  readonly getWorkById?: (() => ReadonlyMap<string, T>) | undefined;
  readonly getWorkNode?: ((id: string) => NodeRecord | null | undefined) | undefined;
  readonly getWorkEdges?: ((id: string) => readonly EdgeRecord[]) | undefined;
  readonly loadWorkSnapshot?: ((id: string, signal: AbortSignal) => Promise<WorkReadSnapshot | null> | null) | undefined;
  readonly now?: (() => number) | undefined;
}

type RelKind = 'blocked_by' | 'mentioned' | 'unblocks' | 'done_deps' | 'parent' | 'children' | 'related';
interface RelSlot {
  readonly row: HTMLElement;
  readonly badge: ImpBadge;
  readonly meta: HTMLElement;
  readonly title: HTMLElement;
  readonly clickable: boolean;
  targetId: string;
}

const isDeadNode = (n: NodeRecord): boolean => {
  if (n.deleted || n.tags.includes('superseded')) return true;
  const b = isRec(n.body) ? n.body : {};
  const st = (n.tags.find((t) => t.startsWith('status:'))?.slice(7) || str(b['status'])).trim().toLowerCase();
  return st === 'superseded' || Boolean(str(b['superseded_by']));
};

export const changeRef = (v: unknown): string => {
  if (typeof v === 'string') { const t = v.trim(); return t === '0' ? '' : t; }
  return typeof v === 'number' && Number.isFinite(v) && v > 0 ? String(Math.trunc(v)) : '';
};

export const leadPara = (raw: string): string => {
  for (const p of raw.split(/\r?\n\s*\r?\n/)) {
    const t = p.trim().replace(/^#{1,6}\s+[^\r\n]*\r?\n?/, '').trim();
    if (t) return t;
  }
  return '';
};

const workMeta = formatWorkMeta;

const shortLabel = (id: string, kind?: 'task' | 'goal'): string =>
  HUMAN_WORK_ID_RE.test(id) ? id : (kind === 'goal' ? 'Goal details' : 'Task details');

const isTopPopover = (pop: HTMLElement, doc: Document): boolean => {
  const layer = getTopFocusLayer(doc);
  if (layer === 'drawer' || layer === 'modal' || layer === 'confirm' || isElementInert(pop)) return false;
  if (typeof doc.querySelectorAll !== 'function' || !pop.dataset['impEsc']) return true;
  const mine = Number(pop.dataset['impEsc']);
  return !Array.from(doc.querySelectorAll<HTMLElement>('[data-imp-esc]'))
    .some((p) => p !== pop && !isElementInert(p) && Number(p.dataset['impEsc']) > mine);
};

/** Manages the in-modal expanded provenance node view, Back/Escape stack, and lazy DAG cache. */
export function createWorkDetailView<T extends WorkItemLike>(h: WorkDetailHost<T>) {
  const { doc } = h;
  const stack: Array<{ id: string; scroll: number; inList: boolean }> = [];
  const cache = new Map<string, WorkReadSnapshot>();
  const cNodes = new Map<string, NodeRecord>();
  const cMiss = new Set<string>();
  const relSecs = new Map<RelKind, HTMLElement>();
  const relHeads = new Map<RelKind, HTMLElement>();
  const relSlots = new Map<string, RelSlot>();
  let listScroll = 0;
  let loadAc: AbortController | null = null;
  let loadingId = '';
  let failedId = '';
  let curItem: T | null = null;
  let curChange = '';
  let curRefs: WorkRefLinks | null = null;

  const back = mkEl(doc, 'button');
  back.type = 'button';
  back.dataset['action'] = 'back-popover';
  back.setAttribute('aria-label', 'Back');
  back.hidden = true;
  back.appendChild(makeIcon(doc, 'arrow-left'));

  const foot = mkEl(doc, 'div', 'swarm-prov-pop-bar');
  foot.dataset['slot'] = 'footer';
  foot.hidden = true;
  const footNote = mkEl(doc, 'div', 'swarm-prov-pop-meta');
  footNote.textContent = 'Current thread';
  footNote.hidden = true;
  const mkCta = (action: string, label: string, onRun: () => void): ImpButton => {
    const b = doc.createElement('imp-button') as ImpButton;
    b.setAttribute('size', 'sm');
    b.dataset['action'] = action;
    b.textContent = label;
    b.hidden = true;
    b.addEventListener('imp-action', onRun);
    return b;
  };
  const openDiff = mkCta('open-diff', 'Open diff', () => { if (curItem && curChange) h.onOpenDiff?.(curChange, curItem.id); });
  openDiff.setAttribute('variant', 'secondary');
  const openTask = mkCta('open-task', 'Open task', () => { if (curItem) h.onOpenTask?.(curItem.id); });
  const openThread = mkCta('open-thread', 'Open thread', () => { if (curItem?.threadId) h.onOpenThread(curItem); });
  openThread.setAttribute('variant', 'primary');
  foot.append(footNote, openDiff, openTask, openThread);

  const card = mkEl(doc, 'div', 'swarm-prov-pop-item');
  card.dataset['part'] = 'work-detail';
  const top = mkEl(doc, 'span', 'swarm-prov-pop-row');
  const badge = makeBadge(doc, '', 'neutral');
  const meta = mkEl(doc, 'span', 'swarm-prov-pop-sub');
  top.append(badge, meta);
  const title = mkEl(doc, 'span', 'swarm-prov-pop-title');
  const doing = mkEl(doc, 'div', 'swarm-prov-pop-sub');
  doing.dataset['part'] = 'work-doing';
  const facts = mkEl(doc, 'div', 'swarm-prov-pop-sub');
  facts.dataset['part'] = 'work-facts';
  card.append(top, title, doing, facts);

  const blkEl = mkEl(doc, 'div', 'swarm-prov-pop-note');
  blkEl.dataset['part'] = 'work-blocker';
  const blkHead = mkEl(doc, 'strong');
  let blkLines: HTMLElement[] = [];
  const loadEl = mkEl(doc, 'div', 'swarm-prov-pop-sub');
  loadEl.dataset['part'] = 'work-loading';
  loadEl.textContent = 'Loading dependencies\u2026';
  const errEl = mkEl(doc, 'div', 'swarm-prov-pop-sub');
  errEl.dataset['part'] = 'work-load-error';
  errEl.textContent = "Couldn't load latest dependencies.";
  const stepsSec = mkEl(doc, 'section');
  const stepsHead = mkEl(doc, 'div', 'swarm-prov-pop-head');
  const stepsCard = mkEl(doc, 'div', 'swarm-prov-pop-item');
  stepsCard.dataset['part'] = 'work-steps';
  stepsSec.append(stepsHead, stepsCard);
  let stepEls: HTMLElement[] = [];
  const sumSec = mkEl(doc, 'section');
  const sumHead = mkEl(doc, 'div', 'swarm-prov-pop-head');
  sumHead.textContent = 'Details';
  const sumCard = mkEl(doc, 'div', 'swarm-prov-pop-item');
  sumCard.dataset['part'] = 'work-summary';
  const sumText = mkEl(doc, 'div', 'swarm-prov-pop-sub');
  sumCard.appendChild(sumText);
  sumSec.append(sumHead, sumCard);

  const stopLoad = (): void => {
    loadAc?.abort();
    loadAc = null;
    loadingId = '';
  };

  const hideChrome = (): void => {
    setHidden(back, true);
    setHidden(foot, true);
  };

  const reset = (): void => {
    stopLoad();
    stack.length = 0;
    listScroll = 0;
    failedId = '';
    curItem = null;
    cache.clear();
    cNodes.clear();
    cMiss.clear();
    relSlots.clear();
    hideChrome();
  };

  const startLoad = (id: string): void => {
    stopLoad();
    failedId = '';
    if (!h.loadWorkSnapshot || cache.has(id)) return;
    const ac = new AbortController();
    let p: Promise<WorkReadSnapshot | null> | null;
    try { p = h.loadWorkSnapshot(id, ac.signal); } catch { failedId = id; return; }
    if (!p) return;
    loadAc = ac;
    loadingId = id;
    void p.then((snap) => {
      if (ac.signal.aborted || loadAc !== ac) return;
      loadAc = null;
      loadingId = '';
      if (snap) {
        cache.set(id, snap);
        if (snap.node) cNodes.set(snap.node.id, snap.node);
        for (const n of snap.nodes) cNodes.set(n.id, n);
        for (const m of snap.missingIds) cMiss.add(m);
      }
      h.onRender();
    }, () => {
      if (ac.signal.aborted || loadAc !== ac) return;
      loadAc = null;
      loadingId = '';
      failedId = id;
      h.onRender();
    });
  };

  const open = (id: string, inList = false): void => {
    if (!id || stack[stack.length - 1]?.id === id) return;
    const body = h.getBody();
    if (stack.length) stack[stack.length - 1]!.scroll = body.scrollTop;
    else listScroll = body.scrollTop;
    if (stack.length >= MAX_STACK) stack.splice(1, stack.length - MAX_STACK + 1);
    stack.push({ id, scroll: 0, inList });
    startLoad(id);
    h.onRender();
    if (stack.length) {
      body.scrollTop = 0;
      back.focus?.({ preventScroll: true });
    }
  };

  const goBack = (): boolean => {
    if (!stack.length) return false;
    const popped = stack.pop()!;
    stopLoad();
    failedId = '';
    const next = stack[stack.length - 1];
    if (next) startLoad(next.id);
    h.onRender();
    const body = h.getBody();
    if (stack.length) {
      body.scrollTop = stack[stack.length - 1]!.scroll;
      back.focus?.({ preventScroll: true });
    } else {
      body.scrollTop = listScroll;
      (h.getListRow(popped.id) ?? h.getCloseBtn()).focus?.({ preventScroll: true });
    }
    return true;
  };
  back.addEventListener('click', () => { goBack(); });

  const resolve = (id: string, list: readonly T[], map: ReadonlyMap<string, T> | undefined, inList = false) => {
    const ln = h.getWorkNode?.(id) ?? null;
    if (ln && isDeadNode(ln)) return { ref: null, node: null, dead: true };
    const cn = cache.get(id)?.node ?? cNodes.get(id) ?? null;
    if (!ln && cn && isDeadNode(cn)) return { ref: null, node: null, dead: true };
    const lr = list.find((x) => x.id === id) ?? map?.get(id) ?? null;
    if (inList && !lr && !ln) return { ref: null, node: null, dead: true };
    const node = ln && cn ? (ln.updated_at >= cn.updated_at ? ln : cn) : (ln ?? cn);
    const nr = node ? h.summarizeNode(node) : null;
    const ref = nr && lr
      ? (nr.updatedAt >= lr.updatedAt ? mergeSeededWorkRef(nr, lr) : mergeSeededWorkRef(lr, nr))
      : (nr ?? lr);
    return { ref, node, dead: !ref && cMiss.has(id) };
  };

  const syncRel = (kind: RelKind, id: string, ref: T | null, loading: boolean, seen: Set<string>): HTMLElement => {
    const clickable = Boolean(ref);
    const key = `${kind}:${id}:${clickable ? 1 : 0}`;
    seen.add(key);
    let s = relSlots.get(key);
    if (!s) {
      const row = mkEl(doc, 'div', clickable ? 'swarm-prov-pop-item imp-control' : 'swarm-prov-pop-item');
      const rTop = mkEl(doc, 'span', 'swarm-prov-pop-row');
      const rBadge = makeBadge(doc, '', 'neutral');
      const rMeta = mkEl(doc, 'span', 'swarm-prov-pop-meta');
      rTop.append(rBadge, rMeta);
      if (clickable) rTop.appendChild(makeIcon(doc, 'chevron-right'));
      const rTitle = mkEl(doc, 'span', 'swarm-prov-pop-title');
      row.append(rTop, rTitle);
      const c: RelSlot = { row, badge: rBadge, meta: rMeta, title: rTitle, clickable, targetId: id };
      if (clickable) bindButtonRole(row, () => open(c.targetId));
      relSlots.set(key, (s = c));
    }
    s.targetId = id;
    setData(s.row, 'rel', kind);
    setData(s.row, 'workId', id);
    if (ref) {
      const st = h.formatStatus(ref.status);
      const mt = workMeta(ref);
      const raw = safeHumanTitle(ref.title, ref.kind);
      setData(s.row, 'missing', '');
      setAttr(s.badge, 'tone', st.tone);
      setText(s.badge, st.label);
      setMentionText(s.meta, mt, h.linkOpts);
      setHidden(s.meta, !mt);
      setFormattedTitle(s.title, raw, h.linkOpts);
      const lbl = [st.label, mt, stripInlineMd(raw)].filter(Boolean).join(' \u2014 ');
      setAttr(s.row, 'aria-label', lbl);
      setAttr(s.row, 'title', lbl);
    } else {
      const hid = HUMAN_WORK_ID_RE.test(id) ? id : '';
      setData(s.row, 'missing', loading ? '' : 'true');
      setAttr(s.badge, 'tone', 'neutral');
      setText(s.badge, loading ? 'Loading' : 'Unavailable');
      setText(s.meta, hid);
      setHidden(s.meta, !hid);
      setText(s.title, loading ? 'Loading prerequisite\u2026' : 'Prerequisite unavailable');
      setAttr(s.row, 'title', '');
    }
    return s.row;
  };

  const render = (list: readonly T[], listTitle: string, curThread: string): { title: string; sub: string; nodes: HTMLElement[] } | null => {
    const map = h.getWorkById?.();
    let hit: { ref: T; node: NodeRecord | null } | null = null;
    let dropped = false;
    while (stack.length) {
      const ent = stack[stack.length - 1]!;
      const r = resolve(ent.id, list, map, ent.inList);
      if (r.ref) { hit = { ref: r.ref, node: r.node }; break; }
      stack.pop();
      dropped = true;
      stopLoad();
      failedId = '';
    }
    if (!hit) {
      curItem = null;
      const hadBackFocus = doc.activeElement === back;
      hideChrome();
      if (hadBackFocus) h.getCloseBtn().focus?.({ preventScroll: true });
      return null;
    }
    if (dropped) startLoad(hit.ref.id);
    const { ref: item, node } = hit;
    curItem = item;
    const id = item.id;
    const st = h.formatStatus(item.status);
    const b = node && isRec(node.body) ? node.body : {};
    const loading = loadingId === id;

    const edges: EdgeRecord[] = [];
    const eSeen = new Set<string>();
    asDagEdges(h.getWorkEdges?.(id), edges, eSeen);
    asDagEdges(cache.get(id)?.edges, edges, eSeen);

    const depIds = new Set<string>(), unbIds = new Set<string>(), parIds = new Set<string>(),
      kidIds = new Set<string>(), relIds = new Set<string>();
    for (const e of edges) {
      const src = stripNode(e.src), dst = stripNode(e.dst);
      if (src === id && dst && dst !== id) {
        if (e.kind === 'depends_on') depIds.add(dst);
        else if (e.kind === 'subtask_of' || e.kind === 'step_of') parIds.add(dst);
        else if (e.kind === 'relates_to') relIds.add(dst);
      } else if (dst === id && src && src !== id) {
        if (e.kind === 'depends_on') unbIds.add(src);
        else if (e.kind === 'subtask_of' || e.kind === 'step_of') kidIds.add(src);
        else if (e.kind === 'relates_to') relIds.add(src);
      }
    }
    for (const pid of [item.goalId, cleanGoalRef(b['goal_id']), cleanGoalRef(b['parent_id'])]) {
      if (pid && pid !== id) parIds.add(pid);
    }
    const scanKids = (it: T): void => { if (it.id !== id && it.goalId === id) kidIds.add(it.id); };
    for (const it of list) scanKids(it);
    if (map) for (const it of map.values()) scanKids(it);

    const sortRefs = (xs: T[]): T[] => xs.sort((a, c) => h.statusRank(a.status) - h.statusRank(c.status) || a.id.localeCompare(c.id));
    const pickLive = (ids: Iterable<string>): T[] => {
      const xs: T[] = [];
      for (const x of ids) { const r = resolve(x, list, map); if (r.ref) xs.push(r.ref); }
      return sortRefs(xs);
    };

    const blockedBy: Array<{ id: string; ref: T | null; dead: boolean }> = [];
    const doneDeps: T[] = [];
    for (const did of depIds) {
      const r = resolve(did, list, map);
      if (r.ref && r.ref.status.toLowerCase() === 'done') doneDeps.push(r.ref);
      else blockedBy.push({ id: did, ref: r.ref, dead: r.dead });
    }
    blockedBy.sort((a, c) => (a.ref ? h.statusRank(a.ref.status) : 99) - (c.ref ? h.statusRank(c.ref.status) : 99) || a.id.localeCompare(c.id));
    sortRefs(doneDeps);
    const unblocks = pickLive(unbIds);
    const parents = pickLive(parIds);
    const children = pickLive(kidIds);
    const typed = new Set<string>([...depIds, ...unbIds, ...parIds, ...kidIds]);
    const related = pickLive(Array.from(relIds).filter((x) => !typed.has(x)));
    for (const x of relIds) typed.add(x);

    const depRefs: TaskDepRef[] = blockedBy.map((d) => (d.ref ? { id: d.id, title: d.ref.title } : { id: d.id }));
    const banner = buildWorkBanner(item, st.bucket, node, depRefs);
    const canTask = Boolean(h.onOpenTask && (h.canOpenTask ? h.canOpenTask() : true));
    curRefs = {
      resolve: (rid) => {
        if (rid === id.toLowerCase()) return null;
        const r = resolve(rid, list, map).ref;
        if (!r) return null;
        if (canTask) return `/?view=tasks&task=${encodeURIComponent(r.id)}`;
        if (r.threadId) {
          const ch = r.channel ? `&channel=${encodeURIComponent(r.channel)}` : '';
          return `/?view=chat${ch}&thread=${encodeURIComponent(r.threadId)}`;
        }
        return `#${encodeURIComponent(r.id)}`;
      },
      onInspect: (rid) => open(rid),
    };

    const mentioned = banner
      ? pickLive(extractWorkMentions(banner.lines.join(' '), id).filter((x) => !typed.has(x)))
      : [];

    setData(card, 'workId', id);
    setData(card, 'kind', item.kind);
    setAttr(badge, 'tone', st.tone);
    setText(badge, st.label);
    const mt = workMeta(item, banner?.blk ?? item.blocker);
    setMentionText(meta, mt, h.linkOpts);
    setHidden(meta, !mt);
    setFormattedTitle(title, safeHumanTitle(item.title, item.kind), h.linkOpts);

    const gated = st.bucket === 'blocked' || blockedBy.length > 0 || item.blocker?.category === 'dependency';
    const doingRaw = !gated && (st.bucket === 'working' || st.bucket === 'in_review') ? (item.activeForm ?? '') : '';
    const doingTxt = doingRaw && !RAW_INTERNAL_ID_RE.test(doingRaw) ? `Now: ${clipText(doingRaw, 400)}` : '';
    setFormattedTitle(doing, doingTxt, h.linkOpts);
    setHidden(doing, !doingTxt);

    const pri = typeof b['priority'] === 'number' && Number.isInteger(b['priority']) && b['priority'] >= 0 && b['priority'] <= 9
      ? `P${b['priority']}` : '';
    const ch = item.channel && item.channel.toLowerCase() !== 'main' ? item.channel : '';
    const subCh = changeRef(b['submitted_change']), pendCh = changeRef(b['pending_change']);
    const chg = subCh ? `Landed ${subCh}` : (pendCh ? `Pending change ${pendCh}` : '');
    const upd = item.updatedAt > 0 ? `Updated ${formatRelativeTime(item.updatedAt, { now: h.now?.() ?? Date.now(), style: 'short' })}` : '';
    const factTxt = [pri, ch, chg, upd].filter(Boolean).join(' \u00b7 ');
    setText(facts, factTxt);
    setHidden(facts, !factTxt);

    const out: HTMLElement[] = [card];
    if (banner) {
      setData(blkEl, 'tone', banner.tone);
      setText(blkHead, banner.head);
      blkLines = banner.lines.map((ln, i) => {
        const el = blkLines[i] ?? mkEl(doc, 'div');
        setFormattedTitle(el, ln, h.linkOpts, curRefs!);
        return el;
      });
      reconcileDomChildren(blkEl, [blkHead, ...blkLines]);
      out.push(blkEl);
    }

    const seen = new Set<string>();
    const addGroup = (kind: RelKind, label: string, rows: HTMLElement[]): void => {
      if (!rows.length) return;
      let sec = relSecs.get(kind);
      if (!sec) { sec = mkEl(doc, 'section'); relSecs.set(kind, sec); }
      let hd = relHeads.get(kind);
      if (!hd) { hd = mkEl(doc, 'div', 'swarm-prov-pop-head'); hd.dataset['relHead'] = kind; relHeads.set(kind, hd); }
      setText(hd, label);
      reconcileDomChildren(sec, [hd, ...rows]);
      out.push(sec);
    };
    const liveRows = (kind: RelKind, xs: readonly T[]) => xs.map((r) => syncRel(kind, r.id, r, false, seen));
    addGroup('blocked_by', formatBlockedByTasks(blockedBy.length), blockedBy.map((d) => syncRel('blocked_by', d.id, d.ref, loading && !d.dead, seen)));
    addGroup('mentioned', `Mentioned in reason (${mentioned.length})`, liveRows('mentioned', mentioned));
    addGroup('unblocks', formatUnblocksTasks(unblocks.length), liveRows('unblocks', unblocks));
    addGroup('done_deps', `Completed prerequisites (${doneDeps.length})`, liveRows('done_deps', doneDeps));
    addGroup('parent', parents.length > 1 ? `Parent (${parents.length})` : 'Parent', liveRows('parent', parents));
    addGroup('children', `Subtasks (${children.length})`, liveRows('children', children));
    addGroup('related', `Related (${related.length})`, liveRows('related', related));
    for (const k of relSlots.keys()) if (!seen.has(k)) relSlots.delete(k);

    if (loading) out.push(loadEl);
    else if (failedId === id) out.push(errEl);

    const steps = cleanStrList(b['steps']);
    if (steps.length) {
      const doneN = steps.filter((s) => STEP_DONE_RE.test(s)).length;
      setText(stepsHead, `Progress (${doneN}/${steps.length})`);
      const shown = steps.slice(0, MAX_STEPS).map((s) =>
        STEP_DONE_RE.test(s) ? `\u2713 ${s.replace(STEP_DONE_RE, '')}`
          : STEP_WIP_RE.test(s) ? `\u25d0 ${s.replace(STEP_WIP_RE, '')}`
            : STEP_TODO_RE.test(s) ? `\u25cb ${s.replace(STEP_TODO_RE, '')}` : s);
      if (steps.length > MAX_STEPS) shown.push(`+${steps.length - MAX_STEPS} more`);
      stepEls = shown.map((ln, i) => {
        const el = stepEls[i] ?? mkEl(doc, 'div', 'swarm-prov-pop-sub');
        setFormattedTitle(el, clipText(ln, 300), h.linkOpts);
        return el;
      });
      reconcileDomChildren(stepsCard, stepEls);
      out.push(stepsSec);
    }

    const rawSum = str(b['summary']) || leadPara(str(b['description'])) || (!node && !item.blocker ? (item.summary ?? '') : '');
    const det = rawSum && !RAW_INTERNAL_ID_RE.test(rawSum) ? clipText(rawSum, MAX_DETAILS) : '';
    const dup = !det || det === doingRaw || Boolean(banner?.lines.some((l) => l === det));
    if (!dup) {
      setFormattedTitle(sumText, det, h.linkOpts, curRefs);
      out.push(sumSec);
    }

    const isSelf = Boolean(item.threadId && item.threadId === curThread);
    const canThread = Boolean(item.threadId && !isSelf);
    curChange = subCh || pendCh;
    const diffOk = h.canOpenDiff
      ? h.canOpenDiff()
      : Boolean(doc.querySelector?.('[data-wb-view="diff"]:not([data-wb-disabled="true"])'));
    const canDiff = Boolean(curChange && h.onOpenDiff && diffOk);
    setHidden(footNote, !isSelf);
    setHidden(openDiff, !canDiff);
    setHidden(openThread, !canThread);
    setHidden(openTask, !canTask);
    setAttr(openTask, 'variant', canThread ? 'secondary' : 'primary');
    setHidden(foot, !isSelf && !canThread && !canTask && !canDiff);

    const prev = stack.length > 1 ? stack[stack.length - 2]! : null;
    const prevLbl = prev ? shortLabel(prev.id, resolve(prev.id, list, map).ref?.kind) : listTitle;
    setHidden(back, false);
    setAttr(back, 'aria-label', `Back to ${prevLbl}`);
    return { title: shortLabel(id, item.kind), sub: prev ? `From ${prevLbl}` : listTitle, nodes: out };
  };

  const bindEscape = (pop: HTMLElement & { readonly open: boolean }, signal: AbortSignal): void => {
    const tryPop = (): boolean => Boolean(pop.open && stack.length && isTopPopover(pop, doc) && goBack());
    registerEscapePreemptor(tryPop, signal);
    pop.addEventListener('keydown', (e) => {
      if (e.key !== 'Escape' || e.defaultPrevented || e.isComposing || e.keyCode === 229 || isModEv(e)) return;
      if (tryPop()) { e.preventDefault(); e.stopPropagation(); }
    }, { signal });
  };

  return {
    back,
    foot,
    isActive: () => stack.length > 0,
    getListScroll: () => listScroll,
    reset,
    hideChrome,
    open,
    render,
    bindEscape,
  };
}

registerProvenanceDetailApi({ createWorkDetailView, loadWorkReadSnapshot });
