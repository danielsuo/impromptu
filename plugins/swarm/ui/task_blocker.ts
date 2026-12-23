// Typed task blocker summarization, explicit blocked-task count copy, and shared
// provenance/work-row helpers for plugins/swarm/ui (zero raw wait-tag parsing).

import type { BadgeTone } from '@imp/components/badge.js';
import type { DisclosureCheckItem } from '@imp/components/row_helpers.js';
import type { EdgeRecord, NodeRecord } from '@imp/core/state.js';
import type { AgentNavTarget } from './agent_detail.js';
import { type WaitTargetView, parseWaitingOn, readNodeWaiting } from './waiting.js';

export type TaskBlockerCategory = 'waiting' | 'dependency' | 'parked' | 'failure' | 'other';

export interface TaskBlockerInfo {
  readonly category: TaskBlockerCategory;
  readonly label: string;
  readonly summary: string;
  readonly stage?: string;
  readonly target?: string;
  readonly dependencyCount?: number;
  readonly circuitOpen?: boolean;
}

export interface TaskDepRef {
  readonly id: string;
  readonly title?: string;
}

export interface ResolveBlockerInput {
  readonly status: string;
  readonly body: Readonly<Record<string, unknown>>;
  readonly tags?: readonly string[];
  readonly waitingOn?: readonly WaitTargetView[];
  readonly deps?: readonly TaskDepRef[];
  readonly needsDecision?: boolean;
}

const MAX_SUMMARY = 160;
export const NO_BLOCKER_REASON = 'Blocked — no reason recorded';
const VALID_CATS = new Set<TaskBlockerCategory>(['waiting', 'dependency', 'parked', 'failure', 'other']);
const STAGE_LABELS: Readonly<Record<string, readonly [string, string]>> = {
  promote: ['promote', 'Promote failed'],
  canary: ['canary', 'Promote failed'],
  submit: ['submit', 'Submit failed'],
  dispatch: ['dispatch', 'Dispatch failed'],
};
const TERMINAL = new Set(['done', 'archived', 'shipped', 'superseded']);
const WAIT_RANK: Readonly<Record<string, number>> = { human: 0, external: 1, role: 2, agent: 3 };

export const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
export const cleanStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
export const cleanStrList = (v: unknown): string[] => (Array.isArray(v) ? v.map(cleanStr).filter(Boolean) : []);
export const stripNodeRef = (v: unknown): string => cleanStr(v).replace(/^node:/i, '').trim();
export const stripInlineMd = (raw: string): string => raw.replace(/`([^`]+)`/g, '$1').replace(/\*\*|__|~~/g, '');
export const clipText = (raw: string, max: number): string => {
  const c = raw.replace(/\s+/g, ' ').trim();
  return c.length <= max ? c : `${c.slice(0, max).trimEnd()}\u2026`;
};
const str = cleanStr;
const stripNode = stripNodeRef;
const nonNeg = (n: number): number => (Number.isFinite(n) && n > 0 ? Math.floor(n) : 0);

/** Formats an aggregate count of blocked tasks (`1 task blocked`, `3 tasks blocked`). */
export function formatTasksBlocked(count: number): string {
  const n = nonNeg(count);
  return n === 1 ? '1 task blocked' : `${n} tasks blocked`;
}

/** Formats a per-task prerequisite count (`Blocked by 1 task`, `Blocked by 3 tasks`). */
export function formatBlockedByTasks(count: number): string {
  const n = nonNeg(count);
  return n === 1 ? 'Blocked by 1 task' : `Blocked by ${n} tasks`;
}

/** Formats a per-task downstream unblock count (`Unblocks 1 task`, `Unblocks 3 tasks`). */
export function formatUnblocksTasks(count: number): string {
  const n = nonNeg(count);
  return n === 1 ? 'Unblocks 1 task' : `Unblocks ${n} tasks`;
}

/** Maps a blocker category to a semantic badge tone. */
export function blockerBadgeTone(cat: TaskBlockerCategory, fallback: BadgeTone = 'danger'): BadgeTone {
  if (cat === 'failure') return 'danger';
  if (cat === 'waiting') return 'warn';
  if (cat === 'dependency') return 'info';
  if (cat === 'parked') return 'neutral';
  return fallback;
}

function clip(raw: string, max: number): string {
  const t = raw.replace(/\s+/g, ' ').trim();
  if (max <= 0) return '';
  if (t.length <= max) return t;
  return `${t.slice(0, max - 1).trimEnd()}…`;
}

function shortName(tok: string): string {
  const t = tok.trim().replace(/^[`"',;]+|[`"',;]+$/g, '');
  const ci = t.lastIndexOf(':');
  if (ci >= 0 && ci + 1 < t.length) return t.slice(ci + 1);
  const si = t.lastIndexOf('/');
  return si >= 0 && si + 1 < t.length ? t.slice(si + 1) : t;
}

function stripPrefix(raw: string): string {
  let s = raw.trimStart();
  const re = /^(?:promote failed|canary failed|submit failed|dispatch failed|error|caused by):/i;
  while (re.test(s)) {
    s = s.replace(re, '').trim();
    if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) s = s.slice(1, -1);
    else if (s.startsWith('"')) s = s.slice(1);
    s = s.trimStart();
  }
  return s;
}

function trimNoise(raw: string): string {
  let s = raw.trim();
  for (const m of ['; server log tail:', '; run `', '; dev lkg rollback:', ' (initial submit error:']) {
    const i = s.toLowerCase().indexOf(m);
    if (i > 0) s = s.slice(0, i).trim();
  }
  return s.replace(/"$/, '').trim();
}

/** Condenses a multi-line or escaped execution/submit/promote error into one plain line. */
export function summarizeBlockerError(raw: string, max = MAX_SUMMARY): string {
  const trimmed = raw.trim();
  if (!trimmed) return '';
  const rawLines = trimmed.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  const focusRaw = rawLines.find((l) => /^error:/i.test(l))
    ?? rawLines.find((l) => l.toLowerCase().includes(': error:'))
    ?? rawLines[0]
    ?? trimmed;
  const unesc = focusRaw.includes('\\n') || focusRaw.includes('\\"')
    ? focusRaw.replace(/\\n/g, '\n').replace(/\\"/g, '"')
    : focusRaw;
  const focusLines = unesc.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
  const lines = focusLines.length <= 1 && rawLines.length > 1 ? rawLines : focusLines;
  const first = focusLines[0] ?? focusRaw;
  const ei = first.toLowerCase().indexOf(': error:');
  const after = stripPrefix(ei >= 0 ? first.slice(ei + 2) : first);

  const mc = after.toLowerCase().indexOf('merge conflict');
  if (mc >= 0) {
    const clause = (after.slice(mc).split(';')[0] ?? '').trim();
    const ci = clause.indexOf(':');
    if (ci >= 0) {
      const files = clause.slice(ci + 1).split(',').map(shortName).filter(Boolean);
      if (files.length) {
        const shown = files.length <= 2 ? files.join(', ') : `${files[0]}, ${files[1]} (+${files.length - 2} more)`;
        return clip(`merge conflict in ${shown}`, max);
      }
    }
    return clip(clause, max);
  }
  const hp = after.toLowerCase().indexOf('failed health probe');
  if (hp >= 0) {
    const clause = after.slice(hp).split(';')[0] ?? '';
    const ci = clause.indexOf(':');
    const cause = ci >= 0 ? clause.slice(ci + 1).trim().replace(/[")]+$/, '') : '';
    if (cause) return clip(cause, max);
  }
  const sc = after.toLowerCase().indexOf('turn step cap reached');
  if (sc >= 0) {
    const tail = after.slice(sc);
    const end = tail.indexOf(']');
    const clean = (end >= 0 ? tail.slice(0, end) : tail).trim();
    if (clean) return clip(clean, max);
  }
  const targets: string[] = [];
  for (const l of lines) {
    const p = l.split(/\s+/);
    const p0 = p[0] ?? '';
    const p1 = p[1] ?? '';
    if ((p1 === 'FAILED' || p1 === 'TIMEOUT') && (p0.includes(':') || p0.includes('/'))) {
      const n = shortName(p0);
      if (n && !targets.includes(n)) targets.push(n);
    } else if (p0 === 'test' && l.endsWith('... FAILED')) {
      const n = shortName(p1);
      if (n && !targets.includes(n)) targets.push(n);
    }
    if (targets.length >= 4) break;
  }
  let countLine = '';
  for (let i = lines.length - 1; i >= 0; i--) {
    const t = lines[i]!.replace(/"$/, '').trim();
    if (/^executed /i.test(t) && /tests:/i.test(t)) {
      const ci = t.indexOf(':');
      if (ci >= 0) { countLine = t.slice(ci + 1).trim().replace(/\.$/, ''); break; }
    } else if (/^test result: failed\./i.test(t)) {
      countLine = t.replace(/^test result: failed\./i, '').split(';').map((s) => s.trim()).filter(Boolean).slice(0, 2).join(', ');
      if (countLine) break;
    }
  }
  if (targets.length) {
    const shown = targets.length <= 2 ? `${targets.join(', ')} failed` : `${targets[0]} (+${targets.length - 1} more) failed`;
    return clip(countLine ? `${shown} (${countLine})` : shown, max);
  }
  if (countLine) return clip(countLine, max);
  for (let i = lines.length - 1; i >= 0; i--) {
    const m = /^invocation failed with message:(.*)$/i.exec(lines[i]!);
    if (m) {
      const clean = trimNoise(m[1] ?? '');
      if (clean) return clip(clean, max);
    }
  }
  let cand = trimNoise(after);
  const fe = after.toLowerCase().indexOf('failed (exit');
  if (fe >= 0) {
    const tail = after.slice(fe);
    const cmd = after.slice(0, fe).trim().split(/\s+/)[0] ?? '';
    const sep = tail.indexOf('):');
    if (sep >= 0) {
      const rest = trimNoise(tail.slice(sep + 2));
      const exitPart = `${tail.slice(0, sep)})`;
      cand = rest && !rest.includes('PASSED in') ? rest : (cmd ? `${cmd} ${exitPart}` : exitPart);
    } else if (cmd && fe > 48) {
      cand = `${cmd} ${trimNoise(tail)}`;
    }
  }
  return clip(stripPrefix(cand) || trimmed, max);
}

/** Parses a server-projected `TaskBlocker` object (e.g. from `/api/feed` `derived_goals`). */
export function parseTaskBlocker(raw: unknown): TaskBlockerInfo | null {
  if (!isRec(raw)) return null;
  const cat = str(raw['category']).toLowerCase() as TaskBlockerCategory;
  const summary = str(raw['summary']);
  if (!VALID_CATS.has(cat) || !summary) return null;
  const stage = str(raw['stage']);
  const target = str(raw['target']);
  const dep = typeof raw['dependency_count'] === 'number' ? nonNeg(raw['dependency_count']) : 0;
  return Object.freeze({
    category: cat,
    label: str(raw['label']) || 'Blocked',
    summary,
    ...(stage ? { stage } : {}),
    ...(target ? { target } : {}),
    ...(dep > 0 ? { dependencyCount: dep } : {}),
    ...(raw['circuit_open'] === true ? { circuitOpen: true } : {}),
  });
}

function prefixed(prefix: string, body: string): string {
  const c = body.trim();
  if (!c) return clip(prefix, MAX_SUMMARY);
  const head = `${prefix}: `;
  const rem = MAX_SUMMARY - head.length;
  return rem < 12 ? clip(`${head}${c}`, MAX_SUMMARY) : `${head}${clip(c, rem)}`;
}

function fmtWaitTarget(w: WaitTargetView): string {
  const id = w.id.trim().replace(/^@+/, '');
  if (w.kind === 'human') {
    const bare = id.replace(/^human:/i, '');
    return !bare || /^(?:owner|human)$/i.test(bare) ? 'owner' : `@${bare}`;
  }
  if (w.kind === 'agent') return `@${id.replace(/^agent:/i, '')}`;
  if (w.kind === 'role') return `role:${id.replace(/^role:/i, '')}`;
  return id.replace(/^external:/i, '');
}

function fmtWaiting(target: string, ask: string): string {
  const prefix = `Waiting on ${target}`;
  const c = ask.trim();
  if (!c) return clip(prefix, MAX_SUMMARY);
  if (c.toLowerCase().startsWith(prefix.toLowerCase())) return clip(c, MAX_SUMMARY);
  if ((target === 'owner' || target === 'external') && /^waiting on /i.test(c)) return clip(c, MAX_SUMMARY);
  return prefixed(prefix, c);
}

function fmtDeps(deps: readonly TaskDepRef[]): string {
  const head = formatBlockedByTasks(deps.length);
  const shown = deps.slice(0, 2).map((d) => clip(d.title?.trim() || d.id.trim(), 56)).filter(Boolean);
  if (!shown.length) return head;
  return prefixed(head, `${shown.join(', ')}${deps.length > shown.length ? ` (+${deps.length - shown.length} more)` : ''}`);
}

function extractBlockerFields(b: Readonly<Record<string, unknown>>, rawTags?: readonly string[]) {
  const tags = (rawTags ?? []).map((t) => t.toLowerCase());
  const promote = str(b['last_promote_error']);
  const canary = str(b['last_canary_error']);
  const submit = str(b['last_submit_error']);
  const dispatch = str(b['last_dispatch_error']);
  const errs = [promote, canary, submit, dispatch].filter(Boolean);
  const parkedStage = str(b['parked_stage']);
  const isStopped = parkedStage.toLowerCase() === 'stopped';
  const hasCancelled = tags.includes('cancelled') || tags.includes('canceled');
  const circuitOpen = b['circuit_open'] === true || tags.includes('circuit-open');
  const stageMeta = parkedStage ? STAGE_LABELS[parkedStage.toLowerCase()] : undefined;
  const parkedRaw = str(b['parked_reason']);
  const explicitParked = parkedRaw && (
    isStopped || hasCancelled || (!errs.includes(parkedRaw) && !(circuitOpen && stageMeta && !errs.length))
  ) ? parkedRaw : '';
  const blockedRaw = str(b['blocked_reason']) || str(b['blocker']);
  const explicitBlocked = blockedRaw && !errs.includes(blockedRaw) ? blockedRaw : '';
  const decQ = isRec(b['decision']) ? str(b['decision']['question']) : '';

  let fail: { stage: string; label: string; raw: string } | null = null;
  if (stageMeta) {
    const [s, label] = stageMeta;
    const m = s === 'promote' ? (promote || canary) : s === 'canary' ? (canary || promote) : s === 'submit' ? submit : dispatch;
    if (m) fail = { stage: s, label, raw: m };
  }
  if (!fail) {
    if (promote) fail = { stage: 'promote', label: 'Promote failed', raw: promote };
    else if (canary) fail = { stage: 'canary', label: 'Promote failed', raw: canary };
    else if (submit) fail = { stage: 'submit', label: 'Submit failed', raw: submit };
    else if (dispatch) fail = { stage: 'dispatch', label: 'Dispatch failed', raw: dispatch };
    else if (stageMeta) fail = { stage: stageMeta[0], label: stageMeta[1], raw: circuitOpen && !hasCancelled ? parkedRaw : '' };
    else if (circuitOpen) fail = { stage: 'dispatch', label: 'Dispatch failed', raw: '' };
  }
  return { tags, parkedStage, isStopped, hasCancelled, circuitOpen, explicitParked, explicitBlocked, decQ, fail };
}

/** Resolves a typed blocker for a blocked or prerequisite-gated task; never returns `active_form`. */
export function resolveTaskBlocker(input: ResolveBlockerInput): TaskBlockerInfo | null {
  const st = input.status.trim().toLowerCase();
  if (TERMINAL.has(st)) return null;
  const b = input.body;
  const deps = input.deps ?? [];
  const isBlocked = st === 'blocked' || st === 'awaiting_trust' || input.needsDecision === true;
  const parsed = parseTaskBlocker(b['blocker']);
  if (parsed && (isBlocked || parsed.category === 'dependency')) return parsed;
  if (!isBlocked) {
    return deps.length
      ? Object.freeze({ category: 'dependency', label: 'Dependency', summary: fmtDeps(deps), dependencyCount: deps.length })
      : null;
  }

  const { tags, parkedStage, isStopped, hasCancelled, circuitOpen, explicitParked, explicitBlocked, decQ, fail } =
    extractBlockerFields(b, input.tags);
  const failSum = fail ? (() => {
    let cause = fail.raw ? summarizeBlockerError(fail.raw, MAX_SUMMARY - fail.label.length - 2)
      : (circuitOpen ? 'retry limit reached (circuit open)' : (fail.stage === 'canary' ? 'canary check failed' : 'stopped after stage error'));
    if (fail.raw && fail.stage === 'canary' && cause && !/canary/i.test(cause)) cause = `canary — ${cause}`;
    return prefixed(fail.label, cause);
  })() : '';

  const done = (category: TaskBlockerCategory, label: string, summary: string, stage?: string, target?: string): TaskBlockerInfo =>
    Object.freeze({
      category,
      label,
      summary,
      ...(stage ? { stage } : {}),
      ...(target ? { target } : {}),
      ...(deps.length ? { dependencyCount: deps.length } : {}),
      ...(circuitOpen ? { circuitOpen: true } : {}),
    });

  const allWaits = input.waitingOn ?? parseWaitingOn(b['waiting_on']);
  const pickWaits = (withAgents: boolean): WaitTargetView[] =>
    allWaits.filter((w) => w.id.trim() && (withAgents || w.kind !== 'agent'))
      .sort((a, c) => (WAIT_RANK[a.kind] ?? 4) - (WAIT_RANK[c.kind] ?? 4));
  const fmtWaits = (list: readonly WaitTargetView[]): string => {
    const f = fmtWaitTarget(list[0]!);
    return list.length === 1 ? f : (list.length === 2 ? `${f}, ${fmtWaitTarget(list[1]!)}` : `${f} (+${list.length - 1} more)`);
  };

  const waits = pickWaits(false);
  if (waits.length) {
    const target = fmtWaits(waits);
    return done('waiting', 'Waiting', fmtWaiting(target, decQ || explicitBlocked || explicitParked || failSum), undefined, target);
  }
  if (decQ) return done('waiting', 'Waiting', fmtWaiting('owner', decQ), undefined, 'owner');
  const bk = str(b['blocked_kind']).toLowerCase();
  if (explicitBlocked) {
    if (bk === 'owner') return done('waiting', 'Waiting', fmtWaiting('owner', explicitBlocked), undefined, 'owner');
    if (bk === 'external') return done('waiting', 'Waiting', fmtWaiting('external', explicitBlocked), undefined, 'external');
    if (bk === 'parked') return done('parked', 'Parked', prefixed('Parked', explicitBlocked.replace(/^parked:/i, '')), parkedStage || undefined);
    if (bk === 'dependency') return done('dependency', 'Dependency', deps.length ? fmtDeps(deps) : prefixed('Blocked by dependency', explicitBlocked));
    return done('other', 'Blocked', clip(explicitBlocked, MAX_SUMMARY));
  }
  if (isStopped || hasCancelled) {
    const r = (explicitParked || (isStopped ? 'stopped by operator' : 'cancelled')).replace(/^parked:/i, '');
    return done('parked', 'Parked', prefixed('Parked', r), isStopped ? 'stopped' : undefined);
  }
  if (deps.length) return done('dependency', 'Dependency', fmtDeps(deps));
  if (explicitParked) return done('parked', 'Parked', prefixed('Parked', explicitParked.replace(/^parked:/i, '')), parkedStage || undefined);
  if (fail && failSum) return done('failure', fail.label, failSum, fail.stage);
  const legacyWait = str(b['waiting_on']);
  if (legacyWait) return done('waiting', 'Waiting', fmtWaiting(legacyWait, ''), undefined, legacyWait);
  const agentWaits = pickWaits(true);
  if (agentWaits.length) {
    const target = fmtWaits(agentWaits);
    return done('waiting', 'Waiting', fmtWaiting(target, ''), undefined, target);
  }
  if (tags.includes('parked') || bk === 'parked') return done('parked', 'Parked', 'Parked: no reason recorded', parkedStage || undefined);
  if (st === 'awaiting_trust') return done('waiting', 'Waiting', 'Waiting on owner: trust approval needed', undefined, 'owner');
  if (input.needsDecision || bk === 'owner') return done('waiting', 'Waiting', 'Waiting on owner: decision or input needed', undefined, 'owner');
  if (bk === 'external') return done('waiting', 'Waiting', 'Waiting on external input', undefined, 'external');
  if (bk === 'dependency') return done('dependency', 'Dependency', 'Blocked by prerequisite task');
  const rollup = isRec(b['rollup']) && isRec(b['rollup']['leaf_counts']) ? b['rollup']['leaf_counts']['blocked'] : 0;
  if (typeof rollup === 'number' && rollup > 0 && (b['is_container'] === true || tags.includes('task:container'))) {
    const n = Math.floor(rollup);
    return done('dependency', 'Dependency', n === 1 ? '1 subtask blocked' : `${n} subtasks blocked`);
  }
  return done('other', 'Blocked', NO_BLOCKER_REASON);
}

/** Resolves a typed blocker directly from a Store `NodeRecord`. */
export function resolveNodeBlocker(
  node: NodeRecord,
  deps?: readonly TaskDepRef[],
  statusOverride?: string,
): TaskBlockerInfo | null {
  const b = isRec(node.body) ? node.body : {};
  const rawSt = (node.tags.find((t) => t.startsWith('status:'))?.slice(7) || str(b['status']) || 'todo').trim().toLowerCase();
  const waitingOn = readNodeWaiting(node);
  return resolveTaskBlocker({
    status: statusOverride ?? rawSt,
    body: b,
    tags: node.tags,
    ...(waitingOn ? { waitingOn } : {}),
    ...(deps ? { deps } : {}),
    needsDecision: rawSt === 'needs_decision',
  });
}

/** Indexes unresolved `depends_on` prerequisites per task ID from loaded nodes and edges. */
export function indexUnresolvedDeps(
  nodes: readonly NodeRecord[],
  edges: readonly EdgeRecord[],
): ReadonlyMap<string, readonly TaskDepRef[]> {
  let raw: Map<string, string[]> | null = null;
  for (const e of edges) {
    if (e.kind !== 'depends_on') continue;
    const src = stripNode(e.src);
    const dst = stripNode(e.dst);
    if (!src || !dst) continue;
    raw ??= new Map();
    const list = raw.get(src) ?? [];
    if (!list.includes(dst)) list.push(dst);
    raw.set(src, list);
  }
  if (!raw) return new Map();
  const byId = new Map<string, NodeRecord>();
  for (const n of nodes) if (!n.deleted && n.tags.includes('task')) byId.set(n.id, n);
  const out = new Map<string, readonly TaskDepRef[]>();
  for (const [src, ids] of raw) {
    const unresolved: TaskDepRef[] = [];
    for (const id of ids) {
      const dep = byId.get(id);
      if (!dep) { unresolved.push({ id }); continue; }
      const b = isRec(dep.body) ? dep.body : {};
      const st = (dep.tags.find((t) => t.startsWith('status:'))?.slice(7) || str(b['status']) || 'todo').trim().toLowerCase();
      if (st !== 'done') {
        const title = str(b['title']);
        unresolved.push(title ? { id, title } : { id });
      }
    }
    if (unresolved.length) out.set(src, Object.freeze(unresolved));
  }
  return out;
}

/** Returns a task's concise line for roster/profile rows, never showing stale `active_form` when blocked. */
export function resolveTaskWorkLine(
  node: NodeRecord,
  status: string,
  includeSummary = false,
  deps?: readonly TaskDepRef[],
): string {
  const b = isRec(node.body) ? node.body : {};
  const blk = resolveNodeBlocker(node, deps, status);
  if (status === 'blocked' || blk) return blk?.summary ?? NO_BLOCKER_REASON;
  const af = str(b['active_form'] ?? b['activeForm']);
  return af || (includeSummary ? str(b['summary']) : '');
}

/** Resolves summary + typed blocker for a provenance `DerivedWorkRef`. */
export function resolveProvWorkBlocker(
  status: string,
  bucket: string,
  b: Readonly<Record<string, unknown>>,
  waitingOn: readonly WaitTargetView[],
  tags?: readonly string[],
  deps?: readonly TaskDepRef[],
): { readonly summary: string; readonly blocker?: TaskBlockerInfo } {
  const blk = resolveTaskBlocker({
    status,
    body: b,
    waitingOn,
    ...(tags ? { tags } : {}),
    ...(deps ? { deps } : {}),
    needsDecision: bucket === 'needs_decision',
  });
  if (blk && (bucket === 'blocked' || blk.category === 'dependency')) {
    return { summary: blk.summary, blocker: blk };
  }
  if (bucket === 'needs_decision') {
    const legacy = str(b['blocked_reason']) || str(b['blocker']) || str(b['parked_reason']) || str(b['waiting_on']);
    return { summary: legacy || str(b['summary']) || blk?.summary || '' };
  }
  return { summary: str(b['summary']) };
}

/** Formats the concise plain-English explanation pinned at the top of a blocked-chip preview popover. */
export function formatBlockedPreviewNote(
  items: ReadonlyArray<{ readonly status: string; readonly blocker?: TaskBlockerInfo; readonly summary?: string }>,
): string {
  const blocked = items.filter((it) => it.status.toLowerCase() === 'blocked');
  if (!blocked.length) return '';
  if (blocked.length === 1) {
    const it = blocked[0]!;
    const b = it.blocker;
    const reason = stripInlineMd(b?.summary || str(it.summary) || NO_BLOCKER_REASON);
    const body = reason === NO_BLOCKER_REASON ? 'no reason recorded yet.' : reason;
    if (items.length === 1) {
      const cat = b && b.label !== 'Blocked' && !body.toLowerCase().startsWith(b.label.toLowerCase())
        ? `${b.label} — `
        : '';
      return `Why blocked: ${cat}${body}`;
    }
    return `1 task is in Blocked status — ${body}`;
  }
  const counts = new Map<string, number>();
  const bump = (k: string): void => { counts.set(k, (counts.get(k) ?? 0) + 1); };
  for (const it of blocked) {
    const b = it.blocker;
    if (!b || b.category === 'other') bump('other');
    else if (b.category === 'waiting') bump('waiting on input');
    else if (b.category === 'dependency') bump('blocked by prerequisites');
    else if (b.category === 'parked') bump('parked/sequenced');
    else bump(b.label.toLowerCase());
  }
  const order = ['waiting on input', 'blocked by prerequisites', 'parked/sequenced', 'promote failed', 'submit failed', 'dispatch failed', 'other'];
  const parts: string[] = [];
  for (const k of order) {
    const n = counts.get(k);
    if (n) { parts.push(`${n} ${k}`); counts.delete(k); }
  }
  for (const [k, n] of counts) parts.push(`${n} ${k}`);
  return `${blocked.length} tasks are in Blocked status: ${parts.join(', ')}. Counts blocked tasks, not tests or blockers on one task.`;
}

/** Merges seeded provenance fields (goalId, waitingOn, server-projected blocker) onto a live work ref. */
export function mergeSeededWorkRef<T extends {
  readonly status: string;
  readonly updatedAt: number;
  readonly goalId?: string;
  readonly waitingOn?: readonly WaitTargetView[];
  readonly blocker?: TaskBlockerInfo;
  readonly summary?: string;
}>(live: T, seeded: T): T {
  const fresh = live.updatedAt <= seeded.updatedAt;
  const keepG = !live.goalId && seeded.goalId;
  const keepW = fresh && !live.waitingOn && seeded.waitingOn;
  const sb = seeded.blocker;
  const lb = live.blocker;
  const keepB = fresh && live.status === seeded.status && sb && (
    !lb
    || (lb.category === 'other' && sb.category !== 'other')
    || (sb.category === 'waiting' && !live.waitingOn)
    || (sb.category === 'dependency' && lb.category !== 'waiting' && !lb.dependencyCount)
  );
  if (!keepG && !keepW && !keepB) return live;
  return Object.freeze({
    ...live,
    ...(keepG ? { goalId: seeded.goalId } : {}),
    ...(keepW ? { waitingOn: seeded.waitingOn } : {}),
    ...(keepB ? { blocker: sb, summary: sb.summary } : {}),
  });
}

/** Formats a review verdict string into a badge label, tone, and past-tense verb. */
export function formatReviewVerdict(raw: string): { readonly label: string; readonly tone: BadgeTone; readonly verb: string } {
  const v = raw.trim().toLowerCase();
  if (v === 'approve' || v === 'approved' || v === 'approves') {
    return { label: 'Approved', tone: 'ok', verb: 'Approved' };
  }
  if (v === 'changes' || v === 'changes_requested' || v === 'requests_changes' || v === 'request_changes') {
    return { label: 'Changes', tone: 'warn', verb: 'Requested changes on' };
  }
  return { label: 'Review', tone: 'info', verb: 'Reviewed' };
}

/** Counts provenance items per status bucket with explicit `N task(s) blocked` copy. */
export function countProvBuckets<B extends string>(
  buckets: readonly B[],
  order: readonly B[],
  phrases: Readonly<Record<B, string>>,
  fallback: B,
): { readonly counts: Record<B, number>; readonly top: B; readonly label: string } {
  const counts = {} as Record<B, number>;
  for (const b of order) counts[b] = 0;
  for (const b of buckets) counts[b] = (counts[b] ?? 0) + 1;
  const parts: string[] = [];
  let top = fallback;
  for (const b of order) {
    const n = counts[b];
    if (n <= 0) continue;
    if (!parts.length) top = b;
    parts.push(b === 'blocked' ? formatTasksBlocked(n) : `${n} ${phrases[b]}`);
  }
  return { counts, top, label: parts.join(' \u00b7 ') };
}

/** Keyed in-place child reconciliation preserving focused DOM nodes across SSE updates. */
export function reconcileDomChildren(parent: HTMLElement, desired: readonly HTMLElement[]): void {
  const keep = new Set(desired);
  for (const c of Array.from(parent.children) as HTMLElement[]) if (!keep.has(c)) c.remove();
  const active = parent.ownerDocument.activeElement;
  for (let i = 0; i < desired.length; i++) {
    const n = desired[i]!;
    const cur = parent.children[i];
    if (cur === n) continue;
    if (parent.insertBefore) parent.insertBefore(n, cur ?? null);
    else parent.appendChild(n);
    if (active === n) n.focus?.({ preventScroll: true });
  }
}

export interface WorkItemLike {
  readonly id: string;
  readonly kind: 'task' | 'goal';
  readonly title: string;
  readonly status: string;
  readonly activeForm?: string;
  readonly summary?: string;
  readonly assignee?: string;
  readonly threadId?: string;
  readonly channel?: string;
  readonly goalId?: string;
  readonly waitingOn?: readonly WaitTargetView[];
  readonly blocker?: TaskBlockerInfo;
  readonly updatedAt: number;
}

const MAX_REASON = 1200;

export interface WorkBanner {
  readonly tone: 'danger' | 'warn' | 'info';
  readonly head: string;
  readonly lines: readonly string[];
  readonly blk?: TaskBlockerInfo;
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

/** Parsed task checklist summary + bounded step entries. */
export interface ParsedSteps {
  readonly current: string;
  readonly progress: string;
  readonly done: number;
  readonly total: number;
  readonly items: readonly DisclosureCheckItem[];
}

/** Linked or plain subtask/dependency item inside an expanded disclosure drawer. */
export interface WorkSubItem {
  readonly key: string;
  readonly label: string;
  readonly meta?: string;
  readonly target?: AgentNavTarget | null;
}

/** Subtask rollup summary + bounded child items for a parent task or goal. */
export interface SubtaskRollup {
  readonly summary: string;
  readonly total: number;
  readonly items: readonly WorkSubItem[];
}

const WORK_ID_RE = /^(?:task|goal)-[a-z0-9][a-z0-9._-]*$/i;
const STEP_DONE_RE = /^\[\s*[xX]\s*\]\s*/;
const STEP_WIP_RE = /^\[\s*~\s*\]\s*/;
const STEP_TODO_RE = /^\[\s*\]\s*/;
const MAX_STEPS = 8;
const MAX_SUBTASKS = 6;
const MAX_PROSE = 4_000;

/** Human-readable status labels for task/goal disclosure fields and subtask rollups. */
export const WORK_STATUS_LABELS: Readonly<Record<string, string>> = {
  active: 'Active', waiting_on_human: 'Needs input', needs_decision: 'Needs decision',
  in_progress: 'In progress', blocked: 'Blocked', in_review: 'In review',
  approved: 'Approved', todo: 'To do', done: 'Done', completed: 'Done',
  closed: 'Done', shipped: 'Shipped', archived: 'Archived',
};

const SUB_RANK: Readonly<Record<string, number>> = {
  blocked: 0, needs_decision: 0, waiting_on_human: 0, in_progress: 1, active: 1,
  in_review: 2, approved: 3, todo: 4, done: 5, shipped: 5,
};

/** Reads the first trimmed value for a `prefix` tag (e.g. `channel:`). */
export const readTagValue = (tags: readonly string[], prefix: string): string =>
  tags.find((t) => t.startsWith(prefix))?.slice(prefix.length).trim() ?? '';

/** Parses a positive epoch-ms number or ISO date string into epoch ms, or `null`. */
export function parseDetailTs(v: unknown): number | null {
  if (typeof v === 'number' && Number.isFinite(v) && v > 0) return v;
  const s = cleanStr(v);
  if (!s) return null;
  const p = Date.parse(s);
  return Number.isFinite(p) && p > 0 ? p : null;
}

/** Returns `true` when `raw` matches a canonical `task-*` or `goal-*` work identifier. */
export const isWorkId = (raw: string): boolean => WORK_ID_RE.test(raw.trim());

/** Normalizes a channel name for navigation params (`'main'` -> `''`). */
export const normChannelParam = (ch: string): string => (ch.toLowerCase() === 'main' ? '' : ch);

/** Reads a node's channel from `body.channel` or `channel:` tag. */
export const readNodeChannel = (node: Pick<NodeRecord, 'body' | 'tags'>): string =>
  cleanStr(node.body['channel']) || readTagValue(node.tags, 'channel:');

/** Reads raw lowercase status for a task or goal node. */
export function rawWorkStatus(n: NodeRecord): string {
  const isGoal = !n.tags.includes('task') && n.tags.includes('goal');
  return (cleanStr(n.body['status']) || readTagValue(n.tags, 'status:') || (isGoal ? 'active' : 'todo')).toLowerCase();
}

/** Cleans markdown headings, blockquotes, and link syntax while keeping line breaks, `` `code` ``, and `@mentions`. */
export function cleanDetailProse(raw: string): string {
  const t = raw.replace(/\r\n?/g, '\n').trim();
  if (!t) return '';
  const cleaned = t
    .replace(/^#{1,6}\s+/gm, '')
    .replace(/^>\s?/gm, '')
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, '$1')
    .replace(/\[([^\]]+)\]\(([^)\s]+)\)/g, '$1')
    .replace(/\n{3,}/g, '\n\n')
    .trim();
  return cleaned.length <= MAX_PROSE ? cleaned : `${cleaned.slice(0, MAX_PROSE - 1).trimEnd()}\u2026`;
}

/** Parses a task `steps` array into collapsed summary + bounded checklist items. */
export function parseTaskSteps(raw: unknown): ParsedSteps {
  if (!Array.isArray(raw) || raw.length === 0) return { current: '', progress: '', done: 0, total: 0, items: [] };
  let done = 0;
  let total = 0;
  let current = '';
  const items: DisclosureCheckItem[] = [];
  for (const entry of raw) {
    const s = cleanStr(entry);
    if (!s) continue;
    total++;
    let state: DisclosureCheckItem['state'] = 'todo';
    let text = s;
    if (STEP_DONE_RE.test(s)) { done++; state = 'done'; text = s.replace(STEP_DONE_RE, ''); }
    else if (STEP_WIP_RE.test(s)) {
      state = 'active';
      text = s.replace(STEP_WIP_RE, '');
      if (!current) current = clip(stripInlineMd(text), 120);
    } else if (STEP_TODO_RE.test(s)) { text = s.replace(STEP_TODO_RE, ''); }
    if (items.length < MAX_STEPS) items.push({ state, text: text.trim() || s });
  }
  if (total > MAX_STEPS) items.push({ state: 'more', text: `+${total - MAX_STEPS} more` });
  return { current, progress: total > 0 ? `${done}/${total} steps` : '', done, total, items };
}

/** Builds a canonical task/goal navigation target (never fabricating a chat thread from a bare task ID). */
export function makeWorkTarget(taskId: string, threadId = '', channel = '', focusId = ''): AgentNavTarget | null {
  const tid = stripNodeRef(taskId);
  const th = stripNodeRef(threadId);
  const foc = stripNodeRef(focusId);
  const ch = cleanStr(channel);
  if (!tid && !th && !foc) return null;
  return {
    ...(tid ? { taskId: tid } : {}),
    ...(th ? { threadId: th } : {}),
    ...(foc ? { focusId: foc } : {}),
    ...(ch && (th || foc) ? { channel: normChannelParam(ch) } : {}),
  };
}

function formatRollupCounts(counts: Record<string, number>): { readonly summary: string; readonly total: number } {
  const n = (k: string): number => nonNeg(counts[k] ?? 0);
  const done = n('done') + n('completed') + n('closed') + n('shipped');
  const wip = n('in_progress') + n('active');
  const rev = n('in_review');
  const app = n('approved');
  const blk = n('blocked') + n('needs_decision') + n('waiting_on_human');
  const todo = n('todo');
  const total = done + wip + rev + app + blk + todo;
  if (!total) return { summary: '', total: 0 };
  const bits = [`${done}/${total} done`];
  if (wip) bits.push(`${wip} in progress`);
  if (rev) bits.push(`${rev} in review`);
  if (app) bits.push(`${app} approved`);
  if (blk) bits.push(formatTasksBlocked(blk));
  if (todo) bits.push(`${todo} to do`);
  return { summary: bits.join(' · '), total };
}

/** Reads an embedded server-computed `body.rollup` summary when child nodes are not loaded. */
export function readEmbeddedRollup(body: Readonly<Record<string, unknown>>): SubtaskRollup | null {
  const r = isRec(body['rollup']) ? body['rollup'] : null;
  const lc = r && isRec(r['leaf_counts']) ? r['leaf_counts'] : (r && isRec(r['counts']) ? r['counts'] : null);
  if (!lc) return null;
  const counts: Record<string, number> = {};
  for (const [k, v] of Object.entries(lc)) {
    if (typeof v === 'number' && Number.isFinite(v) && v > 0) counts[k] = v;
  }
  const { summary, total } = formatRollupCounts(counts);
  return total > 0 ? { summary, total, items: [] } : null;
}

/** Indexes direct subtask/child rollups across loaded task/goal nodes and `subtask_of`/`step_of` edges. */
export function indexSubtaskRollups(
  nodes: readonly NodeRecord[],
  edges: readonly EdgeRecord[],
): ReadonlyMap<string, SubtaskRollup> {
  const byId = new Map<string, NodeRecord>();
  const children = new Map<string, Set<string>>();
  const link = (parent: string, child: string): void => {
    if (!parent || !child || parent === child || /^(?:new|none)$/i.test(parent)) return;
    let set = children.get(parent);
    if (!set) { set = new Set(); children.set(parent, set); }
    set.add(child);
  };
  for (const n of nodes) {
    if (n.deleted || byId.has(n.id) || n.tags.includes('message') || n.tags.includes('superseded')) continue;
    if (!n.tags.includes('task') && !n.tags.includes('goal')) continue;
    const st = rawWorkStatus(n);
    if (st === 'superseded' || st === 'archived' || cleanStr(n.body['superseded_by'])) continue;
    byId.set(n.id, n);
    link(stripNodeRef(n.body['parent_id']), n.id);
    link(stripNodeRef(n.body['goal_id']), n.id);
  }
  for (const e of edges) {
    if (e.kind === 'subtask_of' || e.kind === 'step_of') link(stripNodeRef(e.dst), stripNodeRef(e.src));
  }
  const out = new Map<string, SubtaskRollup>();
  for (const [pid, cids] of children) {
    const kids: NodeRecord[] = [];
    for (const cid of cids) { const kn = byId.get(cid); if (kn) kids.push(kn); }
    if (!kids.length) continue;
    const counts: Record<string, number> = {};
    for (const k of kids) { const st = rawWorkStatus(k); counts[st] = (counts[st] ?? 0) + 1; }
    const { summary, total } = formatRollupCounts(counts);
    if (!total) continue;
    kids.sort((a, b) =>
      ((SUB_RANK[rawWorkStatus(a)] ?? 9) - (SUB_RANK[rawWorkStatus(b)] ?? 9))
      || (b.updated_at - a.updated_at)
      || a.id.localeCompare(b.id));
    const items: WorkSubItem[] = kids.slice(0, MAX_SUBTASKS).map((k) => {
      const st = rawWorkStatus(k);
      const title = clip(stripInlineMd(cleanStr(k.body['title'] ?? k.body['summary']) || k.id), 100);
      const th = stripNodeRef(k.body['thread_id'] || k.body['threadId'] || k.body['origin_thread_id']);
      return {
        key: k.id,
        label: title === k.id ? k.id : `${k.id} · ${title}`,
        meta: WORK_STATUS_LABELS[st] ?? st,
        target: makeWorkTarget(k.id, th, readNodeChannel(k)),
      };
    });
    if (kids.length > MAX_SUBTASKS) items.push({ key: '__more', label: `+${kids.length - MAX_SUBTASKS} more subtasks` });
    out.set(pid, { summary, total, items });
  }
  return out;
}
