import {
  createBadge,
  createButton,
  createItemRow,
  createMenu,
  createSection,
  createStatusDot,
} from '@imp/components';
import { agentKey, confirmAndDeleteAgents, runAgentAction } from './actions';
import type {
  AgentAttentionInfo,
  AgentHeadroom,
  AgentStatusBucket,
  AgentsHostAdapter,
  AmPaneState,
  KeyedChildSpec,
} from './types';

const ERROR_STATUSES = new Set(['error', 'erroring', 'model_error', 'fatal_exit', 'aborted', 'failed']);
const THROTTLED_STATUSES = new Set(['throttled', '429_exhausted', 'cooldown', 'backoff']);
export const DONE_NODE_STATUSES = new Set([
  'done',
  'resolved',
  'closed',
  'completed',
  'archived',
  'cancelled',
  'canceled',
]);

function parseEpochSec(ts: unknown): number {
  if (ts == null || ts === '') return 0;
  if (typeof ts === 'number') {
    if (!Number.isFinite(ts) || ts <= 0) return 0;
    return ts > 1e12 ? ts / 1000 : ts;
  }
  const str = String(ts).trim();
  if (!str) return 0;
  if (/^\d+(\.\d+)?$/.test(str)) {
    const n = Number(str);
    if (!Number.isFinite(n) || n <= 0) return 0;
    return n > 1e12 ? n / 1000 : n;
  }
  const iso =
    /^\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}/.test(str) && !/[zZ]|[+-]\d{2}:?\d{2}$/.test(str)
      ? `${str.replace(' ', 'T')}Z`
      : str;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) && ms > 0 ? ms / 1000 : 0;
}

function stripActorPrefix(raw: unknown): string {
  return String(raw || '').trim().replace(/^@+/, '').replace(/^agent:/i, '');
}

const AGENT_MENTION_RE_CACHE = new Map<string, RegExp>();

function textMentionsAgent(text: string, agentId: string): boolean {
  if (!text || !agentId) return false;
  let re = AGENT_MENTION_RE_CACHE.get(agentId);
  if (!re) {
    const esc = agentId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    re = new RegExp(`(?:^|[^A-Za-z0-9_.-])@${esc}(?![A-Za-z0-9_.-])`, 'i');
    if (AGENT_MENTION_RE_CACHE.size > 256) AGENT_MENTION_RE_CACHE.clear();
    AGENT_MENTION_RE_CACHE.set(agentId, re);
  }
  return re.test(text);
}

interface ParsedMsgEntry {
  sec: number;
  storeId: string;
  authLc: string;
  toLc: string[];
  body: string;
  tid: string;
}

interface ParsedReviewNode {
  id: string;
  storeId: string;
  updSec: number;
  revsLc: string[];
  reviews: Array<{ reviewerLc: string; verdict: unknown; atSec: number }>;
}

interface ParsedWaitingNode {
  id: string;
  storeId: string;
  updSec: number;
  waitStr: string;
}

interface StoreAttentionIndex {
  convRef: unknown;
  convLen: number;
  nodesRef: unknown;
  nodesLen: number;
  edgesRef: unknown;
  edgesLen: number;
  agentsRef: unknown;
  agentsLen: number;
  switchRef: unknown;
  switchLen: number;
  owners: Set<string>;
  sortedMsgs: ParsedMsgEntry[];
  reviewNodes: ParsedReviewNode[];
  waitingNodes: ParsedWaitingNode[];
  edgesBySrc: Map<string, Array<{ dst: string; dstLc: string; isAgentDst: boolean; storeId: string }>>;
  switchByAgent: Map<string, Array<{ store_id?: string; severity?: string; reason?: string }>>;
}

const STORE_ATTENTION_CACHE = new WeakMap<StoreState, StoreAttentionIndex>();

function getStoreAttentionIndex(host: AgentsHostAdapter, st: StoreState): StoreAttentionIndex {
  const convArr = Array.isArray(st.conversation) ? st.conversation : [];
  const nodesArr = Array.isArray(st.nodes) ? st.nodes : [];
  const edgesArr = Array.isArray(st.edges) ? st.edges : [];
  const agentsArr = Array.isArray(st.agents) ? st.agents : [];
  const switchArr = Array.isArray(st.switch_plan) ? st.switch_plan : [];

  const cached = STORE_ATTENTION_CACHE.get(st);
  if (
    cached &&
    cached.convRef === convArr &&
    cached.convLen === convArr.length &&
    cached.nodesRef === nodesArr &&
    cached.nodesLen === nodesArr.length &&
    cached.edgesRef === edgesArr &&
    cached.edgesLen === edgesArr.length &&
    cached.agentsRef === agentsArr &&
    cached.agentsLen === agentsArr.length &&
    cached.switchRef === switchArr &&
    cached.switchLen === switchArr.length
  ) {
    return cached;
  }

  const owners = new Set<string>(['human', 'owner', 'user']);
  for (const ag of agentsArr) {
    if (host.agentRole(ag).toLowerCase() === 'owner' && ag.id) {
      owners.add(String(ag.id).toLowerCase());
    }
  }

  const sortedMsgs: ParsedMsgEntry[] = [];
  for (const m of convArr) {
    if (!m) continue;
    sortedMsgs.push({
      sec: parseEpochSec(m.created_at),
      storeId: String((m as { store_id?: string }).store_id || ''),
      authLc: stripActorPrefix(m.author).toLowerCase(),
      toLc: Array.isArray(m.to) ? m.to.map((t) => stripActorPrefix(t).toLowerCase()) : [],
      body: String(m.body || ''),
      tid: String(m.thread_id || m.node_id || m.id || ''),
    });
  }
  sortedMsgs.sort((x, y) => x.sec - y.sec);

  const reviewNodes: ParsedReviewNode[] = [];
  const waitingNodes: ParsedWaitingNode[] = [];
  for (const n of nodesArr) {
    if (!n || n.deleted) continue;
    const body = n.body && typeof n.body === 'object' ? n.body : {};
    const nst = String(body.status ?? n.status ?? '').trim().toLowerCase();
    if (!nst || DONE_NODE_STATUSES.has(nst)) continue;
    if (nst !== 'in_review' && nst !== 'blocked') continue;
    const updSec = parseEpochSec(body.updated_at ?? n.updated_at ?? n.created_at);
    const storeId = String(n.store_id || '');
    if (nst === 'in_review') {
      const revsLc = Array.isArray(body.reviewers)
        ? body.reviewers.map((r) => stripActorPrefix(r).toLowerCase())
        : [];
      const rawReviews = Array.isArray(body.reviews) ? body.reviews : [];
      const reviews: ParsedReviewNode['reviews'] = [];
      for (const r of rawReviews) {
        if (!r || typeof r !== 'object') continue;
        const rec = r as Record<string, unknown>;
        reviews.push({
          reviewerLc: stripActorPrefix(rec.reviewer).toLowerCase(),
          verdict: rec.verdict,
          atSec: parseEpochSec(rec.at),
        });
      }
      reviewNodes.push({ id: n.id, storeId, updSec, revsLc, reviews });
    }
    const waitStr = String(body.waiting_on ?? '');
    if (waitStr) {
      waitingNodes.push({ id: n.id, storeId, updSec, waitStr });
    }
  }

  const edgesBySrc = new Map<
    string,
    Array<{ dst: string; dstLc: string; isAgentDst: boolean; storeId: string }>
  >();
  for (const e of edgesArr) {
    if (!e) continue;
    let list = edgesBySrc.get(e.src);
    if (!list) {
      list = [];
      edgesBySrc.set(e.src, list);
    }
    const dst = String(e.dst || '');
    list.push({
      dst,
      dstLc: stripActorPrefix(dst).toLowerCase(),
      isAgentDst: /^agent:/i.test(dst),
      storeId: String((e as { store_id?: string }).store_id || ''),
    });
  }

  const switchByAgent = new Map<string, Array<{ store_id?: string; severity?: string; reason?: string }>>();
  for (const r of switchArr) {
    if (!r || !r.agent_id) continue;
    let list = switchByAgent.get(r.agent_id);
    if (!list) {
      list = [];
      switchByAgent.set(r.agent_id, list);
    }
    list.push(r);
  }

  const idx: StoreAttentionIndex = {
    convRef: convArr,
    convLen: convArr.length,
    nodesRef: nodesArr,
    nodesLen: nodesArr.length,
    edgesRef: edgesArr,
    edgesLen: edgesArr.length,
    agentsRef: agentsArr,
    agentsLen: agentsArr.length,
    switchRef: switchArr,
    switchLen: switchArr.length,
    owners,
    sortedMsgs,
    reviewNodes,
    waitingNodes,
    edgesBySrc,
    switchByAgent,
  };
  STORE_ATTENTION_CACHE.set(st, idx);
  return idx;
}

function classifyStoreAttention(
  host: AgentsHostAdapter,
  a: AgentSummary,
  idx: StoreAttentionIndex,
  raw: string,
  nowSec: number,
): AgentAttentionInfo | null {
  const agentId = String(a.id || '');
  const agentLc = agentId.toLowerCase();
  const aStoreId = String(a.store_id || '');
  const sameStore = (sid: string): boolean => !sid || !aStoreId || sid === aStoreId;

  const { owners, sortedMsgs, reviewNodes, waitingNodes, edgesBySrc } = idx;
  for (let i = sortedMsgs.length - 1; i >= 0; i--) {
    const m = sortedMsgs[i];
    if (m.sec <= 0) continue;
    const age = nowSec - m.sec;
    if (age > 600) break;
    if (age < -60) continue;
    if (!sameStore(m.storeId) || !owners.has(m.authLc)) continue;
    const toHit = m.toLc.includes(agentLc);
    if (!toHit && !textMentionsAgent(m.body, agentId)) continue;
    let replied = false;
    for (let j = i + 1; j < sortedMsgs.length; j++) {
      const m2 = sortedMsgs[j];
      if (!sameStore(m2.storeId)) continue;
      if (m2.tid === m.tid && m2.authLc === agentLc) {
        replied = true;
        break;
      }
    }
    if (!replied) {
      return {
        bucket: 'attention',
        severity: 2,
        kind: 'owner_mention',
        reason: `owner @mention (${host.relTime(Math.round((nowSec - age) * 1000))})`,
        isError: false,
      };
    }
  }

  const isWorking = raw === 'working' || Boolean(a.working_on) || Boolean(a.meta?.active_turn);
  const agentRoleLc = host.agentRole(a).toLowerCase();

  for (const n of reviewNodes) {
    if (!sameStore(n.storeId)) continue;
    const cardAge = n.updSec > 0 ? nowSec - n.updSec : 0;
    if (cardAge <= 1800) continue;
    let isAssigned = n.revsLc.includes(agentLc);
    if (!isAssigned && n.revsLc.length === 0) {
      const nEdges = edgesBySrc.get(n.id);
      if (nEdges) {
        let hasAgentEdge = false;
        let hasAnyAgentEdge = false;
        let hasRoleReviewer = false;
        for (const e of nEdges) {
          if (!sameStore(e.storeId)) continue;
          if (e.dstLc === agentLc) hasAgentEdge = true;
          if (e.isAgentDst) hasAnyAgentEdge = true;
          if (e.dst === 'role:reviewer') hasRoleReviewer = true;
        }
        isAssigned = hasAgentEdge || (agentRoleLc === 'reviewer' && !hasAnyAgentEdge && hasRoleReviewer);
      }
    }
    if (!isAssigned) continue;
    const hasFreshApprove = n.reviews.some(
      (r) =>
        r.reviewerLc === agentLc &&
        r.verdict === 'approve' &&
        (!n.updSec || !r.atSec || r.atSec >= n.updSec),
    );
    if (!hasFreshApprove) {
      return {
        bucket: 'attention',
        severity: 3,
        kind: 'review_overdue',
        reason: `review ${Math.floor(cardAge / 60)}m (${n.id})`,
        isError: false,
      };
    }
  }

  if (!isWorking) {
    for (const n of waitingNodes) {
      if (!sameStore(n.storeId)) continue;
      const cardAge = n.updSec > 0 ? nowSec - n.updSec : 0;
      if (cardAge <= 1800) continue;
      if (textMentionsAgent(n.waitStr, agentId)) {
        return {
          bucket: 'attention',
          severity: 4,
          kind: 'waiting_overdue',
          reason: `waiting ${Math.floor(cardAge / 60)}m (${n.id})`,
          isError: false,
        };
      }
    }
  }
  return null;
}

export function agentRawStatus(a: AgentSummary): string {
  return String(a.live_status || a.meta?.status || a.meta?.state || '').trim().toLowerCase();
}

export function agentLastError(a: AgentSummary): string {
  return String(a.meta?.last_error || a.meta?.error || '').trim();
}

export function agentStatusText(a: AgentSummary): string {
  const raw = agentRawStatus(a);
  if (ERROR_STATUSES.has(raw) || agentLastError(a)) return 'error';
  if (THROTTLED_STATUSES.has(raw) || Boolean(a.meta?.throttled)) return 'throttled';
  if (a.offline) return 'offline';
  if (a.stale) return 'stale';
  if (a.live_status) return a.live_status;
  if (a.working_on || a.meta?.active_turn) return 'working';
  return 'idle';
}

export function classifyAgentAttention(host: AgentsHostAdapter, a: AgentSummary, st: StoreState): AgentAttentionInfo {
  const raw = agentRawStatus(a);
  const lastErr = agentLastError(a);
  if (ERROR_STATUSES.has(raw) || lastErr) {
    return {
      bucket: 'attention',
      severity: 0,
      kind: 'error',
      reason: lastErr || (raw === 'error' ? 'Agent error' : raw),
      isError: true,
    };
  }
  const cnt429 = Number(a.meta?.recent_429_count || 0);
  const nowMs = st.server_now_ms || Date.now();
  const cooldownUntil = Number(a.meta?.cooldown_until || a.meta?.backoff_until_ms || 0);
  const inCooldown = Number.isFinite(cooldownUntil) && cooldownUntil > nowMs;
  const isThrottled = THROTTLED_STATUSES.has(raw) || Boolean(a.meta?.throttled) || inCooldown;
  if (isThrottled || (!a.offline && cnt429 > 0)) {
    const parts: string[] = [];
    if (cnt429 > 0) parts.push(`${cnt429}× 429`);
    if (inCooldown) parts.push('cooldown');
    return {
      bucket: 'attention',
      severity: 1,
      kind: 'throttled',
      reason: parts.length ? `Throttled (${parts.join(', ')})` : 'Throttled',
      isError: false,
    };
  }
  if (a.offline || raw === 'offline' || raw === 'stopped') {
    return { bucket: 'stopped', severity: 30, kind: 'stopped', reason: '', isError: false };
  }
  if (a.stale || raw === 'stale') {
    return { bucket: 'attention', severity: 2, kind: 'stale', reason: 'Presence stale (no heartbeat)', isError: false };
  }
  const idx = getStoreAttentionIndex(host, st);
  const storeAtt = classifyStoreAttention(host, a, idx, raw, Math.floor(nowMs / 1000));
  if (storeAtt) return storeAtt;
  const rec = (idx.switchByAgent.get(a.id) || []).find(
    (r) => !r.store_id || !a.store_id || r.store_id === a.store_id,
  );
  if (rec) {
    const isP0 = rec.severity === 'P0';
    return {
      bucket: 'attention',
      severity: isP0 ? 1.5 : 3,
      kind: isP0 ? 'degraded' : 'low_quota',
      reason: rec.reason || (isP0 ? 'Model degraded' : 'Low bucket headroom'),
      isError: isP0,
    };
  }
  if (raw === 'working' || a.working_on || a.meta?.active_turn) {
    return { bucket: 'working', severity: 10, kind: 'working', reason: '', isError: false };
  }
  return { bucket: 'waiting', severity: 20, kind: 'idle', reason: '', isError: false };
}

export function agentStatusBucket(host: AgentsHostAdapter, a: AgentSummary, st: StoreState): AgentStatusBucket {
  return classifyAgentAttention(host, a, st).bucket;
}

export function agentEffectiveModel(a: AgentSummary, st: StoreState): string {
  return String(a.meta?.runtime_model || a.spec?.model || a.model || a.meta?.model || st.default_model || '').trim();
}

/**
 * Resolve the latest heartbeat/activity timestamp in epoch ms for an agent.
 * Falls back to uptime-derived activity or `nowMs` when the agent is live/online.
 */
export function agentLastSeenMs(a: AgentSummary, nowMs: number = Date.now()): number {
  const meta = (a.meta || {}) as Record<string, unknown>;
  const rawRec = a as unknown as Record<string, unknown>;
  for (const cand of [
    a.last_seen_ms,
    a.heartbeat_ms,
    meta.last_seen_ms,
    meta.heartbeat_ms,
    meta.status_at_ms,
    rawRec.last_heartbeat_ms,
    a.updated_at,
  ]) {
    const sec = parseEpochSec(cand);
    if (sec > 0) return Math.min(nowMs, Math.round(sec * 1000));
  }
  const uptimeSecs = Number(rawRec.uptime_secs ?? meta.uptime_secs ?? 0);
  if (Number.isFinite(uptimeSecs) && uptimeSecs > 0) {
    return Math.max(1, Math.round(nowMs - uptimeSecs * 1000));
  }
  const st = String(a.live_status || meta.status || meta.state || '').trim().toLowerCase();
  if (!a.offline && st !== 'offline' && st !== 'stopped') {
    return nowMs;
  }
  return 0;
}

export function resolveAgentHeadroom(host: AgentsHostAdapter, a: AgentSummary, effModel: string, st: StoreState): AgentHeadroom {
  const resolved = effModel ? host.modelPicker()?.resolveModel(effModel) : null;
  const rawMetaBkt = typeof a.meta?.bucket_key === 'string' ? a.meta.bucket_key : '';
  const bucketKey = rawMetaBkt || resolved?.bucketKey || '';
  const buckets = Array.isArray(st.quota_buckets) ? st.quota_buckets : [];
  const b = bucketKey ? buckets.find((x) => x.bucket_key === bucketKey || x.bucket_id === bucketKey) : undefined;
  const noLimit = Boolean(b?.no_limit || resolved?.noLimit);
  const pct = noLimit ? 100 : (b?.remaining_pct ?? resolved?.quotaPct ?? null);
  return {
    bucketKey,
    noLimit,
    pct: pct !== null && Number.isFinite(Number(pct)) ? Number(pct) : null,
  };
}

export function agentMatchesQuery(host: AgentsHostAdapter, a: AgentSummary, st: StoreState, rawQuery: string): boolean {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return true;
  const role = host.agentRole(a) || 'agent';
  const status = agentStatusText(a);
  const att = classifyAgentAttention(host, a, st);
  const effModel = agentEffectiveModel(a, st);
  const hr = resolveAgentHeadroom(host, a, effModel, st);
  const hay = [
    a.id,
    role,
    status,
    att.bucket === 'attention' ? 'needs attention' : att.bucket,
    att.kind,
    att.reason,
    agentLastError(a),
    a.store_id || '',
    effModel,
    hr.bucketKey,
    a.working_on || '',
  ]
    .join(' ')
    .toLowerCase();
  return hay.includes(q);
}

export function formatPickerTriggerFallback(
  host: AgentsHostAdapter,
  btn: HTMLButtonElement,
  modelSlug: string,
  busy: boolean,
): void {
  const picker = host.modelPicker();
  if (picker) {
    picker.formatTrigger(btn, modelSlug, { busy });
    const parts = Array.from(btn.querySelectorAll('span'))
      .filter((el) => !el.querySelector('span'))
      .map((el) => (el.textContent || '').trim())
      .filter(Boolean);
    btn.title = busy ? 'Switching model...' : parts.join(' · ') || modelSlug || 'Select model';
    return;
  }
  const label = busy ? 'Switching...' : modelSlug || 'Select model';
  btn.textContent = label;
  btn.title = label;
}

export function reconcileKeyedChildren(parent: HTMLElement, specs: KeyedChildSpec[]): void {
  const existing = new Map<string, HTMLElement>();
  for (const child of Array.from(parent.children)) {
    if (!(child instanceof HTMLElement)) {
      child.remove();
      continue;
    }
    const k = child.dataset.rkey;
    if (k && !existing.has(k)) existing.set(k, child);
    else child.remove();
  }
  const keepKeys = new Set(specs.map((s) => s.key));
  for (const [k, node] of existing.entries()) {
    if (!keepKeys.has(k)) {
      node.remove();
      existing.delete(k);
    }
  }
  specs.forEach((spec, idx) => {
    let node = existing.get(spec.key);
    if (!node) {
      node = spec.render();
      node.dataset.rkey = spec.key;
    }
    spec.update(node);
    const curAtIdx = parent.children[idx] || null;
    if (curAtIdx !== node) parent.insertBefore(node, curAtIdx);
  });
}

function renderAgentCardNode(
  host: AgentsHostAdapter,
  a: AgentSummary,
  amState: AmPaneState,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
  onSelectAgent: (paneId: string, agentId: string, rawSpec: string) => void,
  onRefreshUi: () => void,
): HTMLElement {
  const k = agentKey(a);
  const chk = host.el('input', { type: 'checkbox', 'data-am-select-agent': a.id, 'aria-label': `Select ${a.id}` });
  chk.onchange = () => {
    if (chk.checked) amState.selected.add(k);
    else amState.selected.delete(k);
    onRefreshUi();
  };
  const dotHost = host.el('span', { 'data-am-dot': '1' });
  const leadWrap = host.el('span', { class: 'am-row-lead' });
  leadWrap.append(chk, dotHost);

  const badgesHost = host.el('span', { class: 'am-row-badges', 'data-am-badges': '1' });
  const seenEl = host.el('span', { class: 'w-muted imp-num am-seen', 'data-am-seen': '1' });
  const extraWrap = host.el('div', { class: 'am-row-extra' });
  extraWrap.hidden = true;
  const attentionRow = host.el('div', { class: 'am-attention-row', 'data-am-attention': '1' });
  attentionRow.hidden = true;
  const telemetryRow = host.el('div', { class: 'am-telemetry', 'data-am-telemetry': '1' });
  telemetryRow.hidden = true;
  const advisorRow = host.el('div', { class: 'am-advisor', 'data-am-advisor': '1' });
  advisorRow.hidden = true;

  const trailingWrap = host.el('div', { class: 'am-row-trailing', 'data-am-actions': '1' });
  const pickerBtn = host.el('button', {
    type: 'button',
    class: 'row-model-sel',
    'data-action': 'open-model-picker',
    'aria-label': `Pick model for ${a.id}`,
  });
  const moreWrap = createButton({
    label: '⋯',
    variant: 'outlined',
    size: 'sm',
    className: 'am-more-btn',
    ariaLabel: `More actions for ${a.id}`,
    title: 'More actions',
  });
  const moreInner = moreWrap.querySelector('button');
  if (moreInner) {
    moreInner.setAttribute('data-action', 'agent-more');
    moreInner.setAttribute('aria-haspopup', 'menu');
    moreInner.setAttribute('aria-expanded', 'false');
  }
  trailingWrap.append(seenEl, pickerBtn, moreWrap);
  extraWrap.append(attentionRow, telemetryRow, advisorRow);

  const row = createItemRow({
    leading: leadWrap,
    title: a.id,
    monoTitle: true,
    tags: [badgesHost],
    trailing: trailingWrap,
    extra: extraWrap,
    onClick: (e) => {
      e.stopPropagation();
      const rawSpec = pane.spec && typeof pane.spec.agent_id === 'string' ? pane.spec.agent_id : '';
      onSelectAgent(pane.id, a.id, rawSpec);
      onRefreshUi();
      void Promise.resolve(ctx.emit('pane.select', { window: ctx.win.id, pane: pane.id, agent_id: a.id }, 10)).catch(() => {
        onSelectAgent(pane.id, '', '');
        onRefreshUi();
        host.toast(`Failed to select ${a.id}`, 'err');
      });
    },
  });
  row.classList.add('am-agent-row');
  row.dataset.agentId = a.id;
  const trigger = row.querySelector<HTMLButtonElement>('.imp-row-trigger');
  if (trigger) trigger.dataset.action = 'select-agent';
  return row;
}

/** Formatted store-local usage summary for an agent card or detail row. */
export interface StoreAgentUsageSummary {
  text: string;
  title: string;
  sig: string;
}

/**
 * Formats store-scoped agent usage from `per_store_agent`, distinguishing active
 * 15m burn rate from historical 24h cumulative totals so idle agents do not
 * display misleading `tok/m` rates or external-swarm collector usage.
 */
export function resolveStoreAgentUsageSummary(
  host: AgentsHostAdapter,
  a: AgentSummary,
  st: StoreState,
): StoreAgentUsageSummary | null {
  const perStore = st.usage_summary?.per_store_agent;
  const storeRec = perStore?.[a.id];
  const agUsage = perStore !== undefined ? storeRec : st.usage_summary?.per_agent?.[a.id];
  if (!agUsage) return null;
  const reqs15m = Number(storeRec?.requests_15m || 0);
  const tokPm15m = Number(storeRec?.tokens_per_min_15m || 0);
  const reqs24h = Number(agUsage.requests || 0);
  const totTok24h = Number(
    agUsage.total_tokens ??
      Number(agUsage.tokens_in || 0) +
        Number(agUsage.tokens_out || 0) +
        Number(agUsage.tokens_thought || 0),
  );
  if (reqs15m <= 0 && reqs24h <= 0 && totTok24h <= 0) return null;
  const hasRecentRate = reqs15m > 0 || tokPm15m > 0;
  const text = hasRecentRate
    ? `15m: ${host.fmtNumber(reqs15m)} req · ${host.fmtCompact(tokPm15m)} tok/m`
    : `24h: ${host.fmtNumber(reqs24h)} req · ${host.fmtCompact(totTok24h)} tok`;
  const lastStr = storeRec?.last_ts_ms ? `last ${host.relTime(storeRec.last_ts_ms)} · ` : '';
  const title =
    `${lastStr}24h store usage: ${host.fmtNumber(reqs24h)} req · ` +
    `in ${host.fmtCompact(Number(agUsage.tokens_in || 0))} · ` +
    `cached ${host.fmtCompact(Number(agUsage.tokens_cached || 0))} · ` +
    `out ${host.fmtCompact(Number(agUsage.tokens_out || 0))}`;
  const sig = hasRecentRate ? `15m:${reqs15m}:${Math.round(tokPm15m)}` : `24h:${reqs24h}:${totTok24h}`;
  return { text, title, sig };
}

function updateCardTelemetry(
  host: AgentsHostAdapter,
  card: HTMLElement,
  a: AgentSummary,
  effModel: string,
  st: StoreState,
): AgentHeadroom {
  const telemetryRow = card.querySelector<HTMLElement>('[data-am-telemetry]')!;
  const hr = resolveAgentHeadroom(host, a, effModel, st);
  const ctxTok = a.meta?.context_tokens != null ? Number(a.meta.context_tokens) : null;
  const ctxLim = a.meta?.context_limit != null ? Number(a.meta.context_limit) : ctxTok !== null ? 200_000 : null;
  const cnt429 = Number(a.meta?.recent_429_count || 0);
  const usageSummary = resolveStoreAgentUsageSummary(host, a, st);
  const resolvedPicker = effModel ? host.modelPicker()?.resolveModel(effModel) : null;
  const pickerShowsHeadroom = Boolean(resolvedPicker && (resolvedPicker.noLimit || resolvedPicker.quotaPct !== null));
  const telSig = `${effModel}|${hr.bucketKey}|${hr.noLimit}|${hr.pct}|${pickerShowsHeadroom}|${ctxTok}|${ctxLim}|${cnt429}|${usageSummary?.sig || ''}`;
  if (telemetryRow.dataset.sig === telSig) return hr;

  telemetryRow.dataset.sig = telSig;
  telemetryRow.innerHTML = '';
  const mkMpPill = (text: string, opts: { cls?: string; state?: string; title?: string } = {}): HTMLElement => {
    const b = createBadge(text, {
      ...(opts.state ? { variant: 'state', state: opts.state } : {}),
      title: opts.title,
    });
    b.classList.add('mp-pill');
    if (opts.cls) {
      for (const t of opts.cls.split(/\s+/).filter(Boolean)) b.classList.add(t);
    }
    return b;
  };
  if (hr.bucketKey) telemetryRow.appendChild(mkMpPill(hr.bucketKey, { cls: 'am-tel-bucket', title: 'Quota bucket' }));
  if (!pickerShowsHeadroom) {
    if (hr.noLimit) telemetryRow.appendChild(mkMpPill('Unmetered', { cls: 'am-tel-headroom nolimit', title: 'Unmetered quota' }));
    else if (hr.pct !== null) {
      const cls = hr.pct <= 10 ? 'bad' : hr.pct <= 35 ? 'warn' : 'ok';
      telemetryRow.appendChild(mkMpPill(`${host.fmtPct(hr.pct, 1)} left`, { cls: `am-tel-headroom ${cls}`, state: cls, title: 'Bucket headroom remaining' }));
    }
  }
  if (ctxTok !== null && ctxLim !== null && ctxLim > 0) {
    const pct = Math.min(100, Math.max(0, Math.round((ctxTok / ctxLim) * 100)));
    const fillCls = pct >= 85 ? 'bad' : pct >= 65 ? 'warn' : '';
    const wrap = host.el('span', { class: 'am-ctx-wrap', title: `Context: ${host.fmtNumber(ctxTok)} / ${host.fmtNumber(ctxLim)} (${host.fmtPct(pct, 0)})` });
    const track = host.el('span', { class: 'am-ctx-track' });
    track.appendChild(host.el('span', { class: `am-ctx-fill${fillCls ? ` ${fillCls}` : ''}`, style: `transform:scaleX(${(pct / 100).toFixed(4)})` }));
    wrap.append(track, host.el('span', { class: 'w-muted imp-num' }, `ctx ${host.fmtCompact(ctxTok)}/${host.fmtCompact(ctxLim)}`));
    telemetryRow.appendChild(wrap);
  }
  if (cnt429 > 0) telemetryRow.appendChild(mkMpPill(`429: ${host.fmtNumber(cnt429)}`, { cls: 'am-tel-429 imp-num warn', state: 'warn', title: 'Recent 429 rate-limit count' }));
  if (usageSummary) {
    telemetryRow.appendChild(
      mkMpPill(usageSummary.text, {
        cls: 'am-tel-usage imp-num',
        title: usageSummary.title,
      }),
    );
  }
  telemetryRow.hidden = telemetryRow.childElementCount === 0;
  return hr;
}

function updateCardAdvisor(
  host: AgentsHostAdapter,
  card: HTMLElement,
  a: AgentSummary,
  st: StoreState,
  amState: AmPaneState,
  onRefreshUi: () => void,
): void {
  const k = agentKey(a);
  const inFlight = amState.inFlight.get(k) || '';
  const advisorRow = card.querySelector<HTMLElement>('[data-am-advisor]')!;
  const rec = (st.switch_plan || []).find(
    (r) => r.agent_id === a.id && (!r.store_id || !a.store_id || r.store_id === a.store_id),
  );
  if (!rec) {
    advisorRow.hidden = true;
    return;
  }
  const advSig = `${rec.severity}|${rec.reason}|${rec.recommended_model || ''}|${rec.recommended_headroom_pct ?? ''}|${inFlight}`;
  advisorRow.className = `am-advisor${rec.severity === 'P0' ? ' is-p0' : ''}`;
  if (advisorRow.dataset.sig !== advSig) {
    advisorRow.dataset.sig = advSig;
    advisorRow.innerHTML = '';
    const left = host.el('span', { style: 'display:inline-flex;align-items:center;gap:6px;flex-wrap:wrap;' });
    const sevTone = rec.severity === 'P0' ? 'bad' : 'warn';
    const sevBadge = createBadge(rec.severity || 'WARN', { variant: 'state', state: sevTone });
    sevBadge.classList.add('mp-pill', sevTone);
    left.appendChild(sevBadge);
    left.appendChild(host.el('span', {}, rec.reason));
    advisorRow.appendChild(left);
    if (rec.recommended_model) {
      const targetModel = rec.recommended_model;
      const pctLabel = rec.recommended_headroom_pct != null ? ` (${host.fmtPct(rec.recommended_headroom_pct, 0)})` : '';
      const swWrap = createButton({
        label: `Switch to ${targetModel}${pctLabel}`,
        variant: 'filled',
        size: 'sm',
        className: 'w-btn-primary',
        disabled: Boolean(inFlight),
        onClick: () =>
          void runAgentAction(
            host,
            amState,
            k,
            'setting',
            `/api/agents/${encodeURIComponent(a.id)}/model`,
            { body: { model: targetModel, store_id: a.store_id } },
            `${a.id} switched -> ${targetModel}`,
            'Switch failed',
            onRefreshUi,
            () => { amState.modelDrafts.delete(k); },
          ),
      });
      swWrap.querySelector('button')?.setAttribute('data-action', 'quick-switch');
      advisorRow.appendChild(swWrap);
    }
  }
  advisorRow.hidden = false;
}

function updateCardActions(
  host: AgentsHostAdapter,
  card: HTMLElement,
  a: AgentSummary,
  st: StoreState,
  effModel: string,
  hr: AgentHeadroom,
  amState: AmPaneState,
  onRefreshUi: () => void,
): void {
  const k = agentKey(a);
  const cfgModel = String(a.spec?.model || a.model || a.meta?.model || st.default_model || '');
  const inFlight = amState.inFlight.get(k) || '';
  const activeVal = amState.modelDrafts.get(k) || effModel || cfgModel || 'default';

  const applyModel = (targetModel: string): Promise<void> =>
    targetModel
      ? runAgentAction(
          host,
          amState,
          k,
          'setting',
          `/api/agents/${encodeURIComponent(a.id)}/model`,
          { body: { model: targetModel, store_id: a.store_id } },
          `${a.id} model -> ${targetModel}`,
          'Set model failed',
          onRefreshUi,
          () => { amState.modelDrafts.delete(k); },
        )
      : Promise.resolve();

  const pickerBtn = card.querySelector<HTMLButtonElement>('[data-action="open-model-picker"]')!;
  pickerBtn.disabled = Boolean(inFlight);
  const trigSig = `${activeVal}|${inFlight}|${hr.bucketKey}|${hr.pct}|${hr.noLimit}|${host.modelPicker() ? 1 : 0}`;
  if (pickerBtn.dataset.sig !== trigSig) {
    pickerBtn.dataset.sig = trigSig;
    formatPickerTriggerFallback(host, pickerBtn, activeVal, inFlight === 'setting');
  }
  pickerBtn.onclick = () => {
    host.modelPicker()?.open({
      mode: 'row',
      agentId: a.id,
      current: activeVal,
      anchor: pickerBtn,
      onSelect: async (slug: string) => {
        amState.modelDrafts.set(k, slug);
        await applyModel(slug);
      },
    });
  };

  const status = agentStatusText(a);
  const isStopped = Boolean(a.offline || status === 'offline' || status === 'stopped');
  const isWorking = status === 'working';
  const swarmOnline = typeof st.swarm_online === 'boolean' ? st.swarm_online : !isStopped;
  const cannotSignal = isStopped || !swarmOnline || Boolean(a.stale);

  const moreMenus = card.querySelector<HTMLElement>('[data-am-actions]')!;
  const moreBtn = card.querySelector<HTMLButtonElement>('[data-action="agent-more"]')!;
  moreBtn.disabled = Boolean(inFlight);
  let menuEl = moreMenus.querySelector<ImpMenuElement>('[data-am-more-menu]');
  const menuSig = `${a.id}|${inFlight}|${isWorking ? 1 : 0}|${cannotSignal ? 1 : 0}|${activeVal}|${a.store_id || ''}`;
  if (!menuEl || menuEl.dataset.amMenuSig !== menuSig) {
    const startAction = () =>
      void runAgentAction(
        host,
        amState,
        k,
        'starting',
        `/api/agents/${encodeURIComponent(a.id)}/start`,
        { body: { model: activeVal !== 'default' ? activeVal : undefined, store_id: a.store_id } },
        `Start requested for ${a.id}`,
        'Start failed',
        onRefreshUi,
      );
    const stopAction = () =>
      void runAgentAction(
        host,
        amState,
        k,
        'stopping',
        `/api/agents/${encodeURIComponent(a.id)}/stop`,
        { body: { store_id: a.store_id } },
        `Stop requested for ${a.id}`,
        'Stop failed',
        onRefreshUi,
      );
    const interruptAction = async () => {
      amState.inFlight.set(k, 'interrupting');
      onRefreshUi();
      try {
        const r = await host.api<{ error?: string }>(`/api/agents/${encodeURIComponent(a.id)}/interrupt`, {
          body: { store_id: a.store_id },
        });
        host.toast(r.ok ? `Interrupted ${a.id}` : r.data?.error || 'Interrupt failed', r.ok ? 'warn' : 'err');
        if (r.ok) void host.refresh();
      } finally {
        amState.inFlight.delete(k);
        onRefreshUi();
      }
    };
    const deleteAction = () => {
      void confirmAndDeleteAgents(host, [a], async () => {
        const q = a.store_id ? `?store_id=${encodeURIComponent(a.store_id)}` : '';
        await runAgentAction(
          host,
          amState,
          k,
          'deleting',
          `/api/agents/${encodeURIComponent(a.id)}${q}`,
          { method: 'DELETE' },
          `Deleted ${a.id}`,
          'Delete failed',
          onRefreshUi,
          () => { amState.selected.delete(k); },
        );
      });
    };
    const menuCfg: MenuConfig = {
      anchor: moreBtn,
      positionMode: 'fixed',
      ariaLabel: `Actions for ${a.id}`,
      items: [
        {
          id: 'start',
          label: 'Start',
          disabled: Boolean(inFlight) || isWorking,
          attrs: { 'data-action': 'start-agent' },
          onSelect: startAction,
        },
        {
          id: 'stop',
          label: 'Stop',
          disabled: Boolean(inFlight) || cannotSignal,
          attrs: { 'data-action': 'stop-agent' },
          onSelect: stopAction,
        },
        {
          id: 'interrupt',
          label: 'Interrupt',
          disabled: Boolean(inFlight) || cannotSignal,
          attrs: { 'data-action': 'interrupt-agent' },
          onSelect: () => { void interruptAction(); },
        },
        {
          id: 'delete',
          label: 'Delete agent…',
          danger: true,
          disabled: Boolean(inFlight),
          attrs: { 'data-action': 'delete-agent' },
          onSelect: deleteAction,
        },
      ],
    };
    if (!menuEl) {
      menuEl = createMenu(menuCfg);
      menuEl.setAttribute('data-am-more-menu', '1');
      menuEl.dataset.amMenuSig = menuSig;
      moreMenus.appendChild(menuEl);
    } else {
      menuEl.dataset.amMenuSig = menuSig;
      menuEl.config = menuCfg;
    }
  }
  moreBtn.onclick = (e: MouseEvent) => {
    e.stopPropagation();
    menuEl?.toggle(moreBtn);
  };
}

function updateAgentCardNode(
  host: AgentsHostAdapter,
  card: HTMLElement,
  a: AgentSummary,
  st: StoreState,
  selId: string,
  amState: AmPaneState,
  _ctx: TmuxWidgetContext,
  onRefreshUi: () => void,
  hoistedStaleReason = '',
): void {
  const k = agentKey(a);
  const status = agentStatusText(a);
  const att = classifyAgentAttention(host, a, st);
  const visualState = att.kind === 'error' ? 'error' : att.kind === 'throttled' ? 'blocked' : status;
  const effModel = agentEffectiveModel(a, st);

  const isSelected = a.id === selId;
  if (card.classList.contains('selected') !== isSelected) card.classList.toggle('selected', isSelected);
  if (card.dataset.agentId !== a.id) card.dataset.agentId = a.id;
  if (card.dataset.attentionBucket !== att.bucket) card.dataset.attentionBucket = att.bucket;
  const trigger = card.querySelector<HTMLButtonElement>('.imp-row-trigger');
  const nextPressed = isSelected ? 'true' : 'false';
  if (trigger && trigger.getAttribute('aria-pressed') !== nextPressed) {
    trigger.setAttribute('aria-pressed', nextPressed);
  }

  const chk = card.querySelector<HTMLInputElement>('[data-am-select-agent]')!;
  const isChecked = amState.selected.has(k);
  if (chk.checked !== isChecked) chk.checked = isChecked;

  const dotHost = card.querySelector<HTMLElement>('[data-am-dot]')!;
  if (dotHost.dataset.lastStatus !== visualState) {
    dotHost.dataset.lastStatus = visualState;
    dotHost.innerHTML = '';
    dotHost.appendChild(createStatusDot(visualState));
  }

  const isFederated = Boolean(a.store_id) && (st.agents || []).some((o) => Boolean(o.store_id) && o.store_id !== a.store_id);
  const badgesHost = card.querySelector<HTMLElement>('[data-am-badges]')!;
  const badgeSig = `${status}|${visualState}|${isFederated ? a.store_id || '' : ''}`;
  if (badgesHost.dataset.sig !== badgeSig) {
    badgesHost.dataset.sig = badgeSig;
    badgesHost.innerHTML = '';
    const stBadge = createBadge(status, { variant: 'state', state: visualState });
    stBadge.setAttribute('data-agent-row-status', a.id);
    badgesHost.appendChild(stBadge);
    if (isFederated && a.store_id) badgesHost.appendChild(createBadge(`@${a.store_id}`));
  }

  const seenEl = card.querySelector<HTMLElement>('[data-am-seen]')!;
  const clampedNowMs = Math.min(st.server_now_ms || Date.now(), Date.now());
  const seenMs = agentLastSeenMs(a, clampedNowMs);
  const seenTxt = seenMs ? `seen ${host.relTime(seenMs)}` : 'seen never';
  if (seenEl.textContent !== seenTxt) seenEl.textContent = seenTxt;

  const hr = updateCardTelemetry(host, card, a, effModel, st);
  updateCardAdvisor(host, card, a, st, amState, onRefreshUi);
  const telemetryRow = card.querySelector<HTMLElement>('[data-am-telemetry]')!;
  const advisorRow = card.querySelector<HTMLElement>('[data-am-advisor]')!;
  const attentionRow = card.querySelector<HTMLElement>('[data-am-attention]')!;
  const advisorVisible = !advisorRow.hidden;
  const swarmOnline = typeof st.swarm_online === 'boolean' ? st.swarm_online : (st.agents || []).some((ag) => !ag.offline && !ag.stale);
  const staleHoisted = Boolean(hoistedStaleReason && att.kind === 'stale' && att.reason === hoistedStaleReason);
  const staleSuppressed = att.kind === 'stale' && (!swarmOnline || staleHoisted);
  const showAttentionRow =
    att.bucket === 'attention' && !staleSuppressed && (!advisorVisible || att.kind === 'error' || att.kind === 'throttled' || att.kind === 'stale');
  const showAttentionTelemetry = (att.bucket === 'attention' && !staleSuppressed) || advisorVisible;
  const nextTelHidden = !showAttentionTelemetry || telemetryRow.childElementCount === 0;
  if (telemetryRow.hidden !== nextTelHidden) telemetryRow.hidden = nextTelHidden;
  if (showAttentionRow) {
    const attSig = `${att.kind}|${att.isError}|${att.reason}`;
    const nextAttCls = `am-attention-row${att.isError ? ' is-err' : ''}`;
    if (attentionRow.className !== nextAttCls) attentionRow.className = nextAttCls;
    if (attentionRow.dataset.sig !== attSig) {
      attentionRow.dataset.sig = attSig;
      attentionRow.innerHTML = '';
      const attTone = att.isError ? 'bad' : 'warn';
      const attBadge = createBadge(att.kind.toUpperCase(), { variant: 'state', state: attTone });
      attBadge.classList.add('mp-pill', attTone);
      attentionRow.appendChild(attBadge);
      attentionRow.appendChild(host.el('span', { class: 'am-attention-msg', title: att.reason }, att.reason));
    }
    if (attentionRow.hidden) attentionRow.hidden = false;
  } else {
    if (!attentionRow.hidden) attentionRow.hidden = true;
  }
  const extraWrap = card.querySelector<HTMLElement>('.am-row-extra');
  if (extraWrap) {
    const nextExtraHidden = attentionRow.hidden && telemetryRow.hidden && advisorRow.hidden;
    if (extraWrap.hidden !== nextExtraHidden) extraWrap.hidden = nextExtraHidden;
  }
  updateCardActions(host, card, a, st, effModel, hr, amState, onRefreshUi);
}

function buildCollapsibleGroupSpec(
  host: AgentsHostAdapter,
  opts: {
    groupKey: string;
    groupClass: string;
    bodyClass: string;
    chkAttr: string;
    title: string;
    ariaLabel: string;
    agents: AgentSummary[];
    amState: AmPaneState;
    rerender: () => void;
    renderBadge: () => HTMLElement | null;
    sig: string;
    renderChildren: (bodyEl: HTMLElement) => void;
  },
): KeyedChildSpec {
  return {
    key: opts.groupKey,
    render: () => {
      const collapsed = opts.amState.collapsedGroups.has(opts.groupKey);
      const badgeHost = host.el('span', { 'data-am-grp-badge': '1' });
      const secEl = createSection({
        title: opts.title,
        collapsible: true,
        collapsed,
        badge: badgeHost,
        onToggle: (isCollapsed: boolean) => {
          if (isCollapsed) opts.amState.collapsedGroups.add(opts.groupKey);
          else opts.amState.collapsedGroups.delete(opts.groupKey);
          opts.rerender();
        },
      });
      secEl.className = `imp-section ${opts.groupClass}${collapsed ? ' is-collapsed' : ''}`;
      secEl.dataset.groupKey = opts.groupKey;
      const hdr = secEl.querySelector<HTMLElement>('.imp-section-hdr');
      const tog = secEl.querySelector<HTMLButtonElement>('.imp-section-toggle');
      if (tog) {
        tog.dataset.action = 'toggle-group';
        tog.dataset.toggleKey = opts.groupKey;
      }
      if (hdr && tog) {
        const chk = host.el('input', { type: 'checkbox', [opts.chkAttr]: opts.groupKey, 'aria-label': opts.ariaLabel });
        hdr.insertBefore(chk, tog);
      }
      const bodyEl = secEl.bodyEl!;
      bodyEl.className = `imp-section-body ${opts.bodyClass}`;
      bodyEl.dataset.amGrpBody = '1';
      return secEl;
    },
    update: (grpEl: HTMLElement) => {
      const secEl = grpEl as ImpSectionElement;
      const collapsed = opts.amState.collapsedGroups.has(opts.groupKey);
      if (grpEl.classList.contains('is-collapsed') !== collapsed) secEl.setCollapsed(collapsed);
      const nextCls = `imp-section ${opts.groupClass}${collapsed ? ' is-collapsed' : ''}`;
      if (grpEl.className !== nextCls) grpEl.className = nextCls;

      const chk = grpEl.querySelector<HTMLInputElement>(`[${opts.chkAttr}]`)!;
      const allSel = opts.agents.length > 0 && opts.agents.every((a) => opts.amState.selected.has(agentKey(a)));
      chk.disabled = opts.agents.length === 0;
      chk.checked = allSel;
      chk.indeterminate = !allSel && opts.agents.some((a) => opts.amState.selected.has(agentKey(a)));
      chk.onchange = () => {
        for (const a of opts.agents) {
          if (chk.checked) opts.amState.selected.add(agentKey(a));
          else opts.amState.selected.delete(agentKey(a));
        }
        opts.rerender();
      };

      const ttlEl = grpEl.querySelector<HTMLElement>('.imp-section-title');
      if (ttlEl && ttlEl.textContent !== opts.title) ttlEl.textContent = opts.title;

      const badgeHost = grpEl.querySelector<HTMLElement>('[data-am-grp-badge]');
      if (badgeHost && badgeHost.dataset.sig !== opts.sig) {
        badgeHost.dataset.sig = opts.sig;
        badgeHost.innerHTML = '';
        const b = opts.renderBadge();
        if (b) badgeHost.appendChild(b);
      }
      opts.renderChildren(secEl.bodyEl || grpEl.querySelector<HTMLElement>('[data-am-grp-body]')!);
    },
  };
}

export function buildStatusGroupSpec(
  host: AgentsHostAdapter,
  sec: { key: AgentStatusBucket; label: string; state: string; hasError?: boolean },
  inStatus: AgentSummary[],
  st: StoreState,
  selId: string,
  amState: AmPaneState,
  pane: TmuxPane,
  ctx: TmuxWidgetContext,
  onSelectAgent: (paneId: string, agentId: string, rawSpec: string) => void,
  rerender: () => void,
): KeyedChildSpec {
  const byRole = new Map<string, AgentSummary[]>();
  for (const a of inStatus) {
    const r = (host.agentRole(a) || 'agent').toLowerCase();
    const arr = byRole.get(r) || [];
    arr.push(a);
    byRole.set(r, arr);
  }
  const swarmOnline = typeof st.swarm_online === 'boolean' ? st.swarm_online : inStatus.some((a) => !a.offline && !a.stale);
  const staleReasons = sec.key === 'attention'
    ? inStatus.map((a) => classifyAgentAttention(host, a, st)).filter((att) => att.kind === 'stale').map((att) => att.reason)
    : [];
  const hoistedStaleReason = swarmOnline && staleReasons.length > 1 && new Set(staleReasons).size === 1 ? staleReasons[0] : '';
  const hoistedStaleCount = hoistedStaleReason ? staleReasons.length : 0;
  const roles = Array.from(byRole.keys()).sort((a, b) => a.localeCompare(b));
  const grpCls = sec.key === 'attention' ? `am-group is-attention${sec.hasError ? ' is-err' : ''}` : 'am-group';
  return buildCollapsibleGroupSpec(host, {
    groupKey: `status:${sec.key}`,
    groupClass: grpCls,
    bodyClass: 'am-group-body',
    chkAttr: 'data-am-group-select',
    title: sec.label,
    ariaLabel: `Select all ${sec.label} agents`,
    agents: inStatus,
    amState,
    rerender,
    sig: `${inStatus.length}|${sec.state}|${Boolean(sec.hasError)}|${hoistedStaleCount}`,
    renderBadge: () => createBadge(`${inStatus.length}`, { variant: 'state', state: sec.state }),
    renderChildren: (gBody) => {
      const specs: KeyedChildSpec[] = [];
      if (hoistedStaleReason) {
        const bannerText = `${hoistedStaleReason} — ${host.fmtNumber(hoistedStaleCount)} agents`;
        specs.push({
          key: 'stale-group-banner',
          render: () => host.el('div', { class: 'am-notice is-warn', 'data-am-stale-group-banner': '1' }, bannerText),
          update: (el) => { if (el.textContent !== bannerText) el.textContent = bannerText; },
        });
      }
      for (const role of roles) {
        const roleAgents = (byRole.get(role) || []).slice().sort((a, b) => {
          const sa = classifyAgentAttention(host, a, st).severity;
          const sb = classifyAgentAttention(host, b, st).severity;
          return sa !== sb ? sa - sb : a.id.localeCompare(b.id);
        });
        specs.push(
          buildCollapsibleGroupSpec(host, {
            groupKey: `role:${sec.key}:${role}`,
            groupClass: 'am-role-group',
            bodyClass: 'am-role-body',
            chkAttr: 'data-am-role-select',
            title: `role: ${role} (${roleAgents.length})`,
            ariaLabel: `Select all ${role} agents`,
            agents: roleAgents,
            amState,
            rerender,
            sig: `${role}|${roleAgents.length}|${hoistedStaleReason}`,
            renderBadge: () => null,
            renderChildren: (rBody) =>
              reconcileKeyedChildren(
                rBody,
                roleAgents.map((a) => ({
                  key: `agent:${agentKey(a)}`,
                  render: () => renderAgentCardNode(host, a, amState, pane, ctx, onSelectAgent, rerender),
                  update: (el) => updateAgentCardNode(host, el, a, st, selId, amState, ctx, rerender, hoistedStaleReason),
                })),
              ),
          }),
        );
      }
      reconcileKeyedChildren(gBody, specs);
    },
  });
}
