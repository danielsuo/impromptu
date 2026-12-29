// Opt-in Brief source registry, user-from-chat task filter, canonical dismissal check,
// and Direct-Store protocol-verb handlers for Brief/waiting/task mutations
// (specs/canonical-view-state.md). Excluded from swarm index.js static closure.

import { type ProtocolVerbTransport, dispatchProtocolVerb } from '@imp/core/commands.js';
import type { CommitOp, JsonObject, NodeRecord, Precondition } from '@imp/core/idb.js';
import type { BriefDecideItem, BriefPlugins } from './brief.js';
import type { StoreRawNode } from './swarm_aux.js';

const isRec = (v: unknown): v is Record<string, unknown> => Boolean(v) && typeof v === 'object' && !Array.isArray(v);
const strOf = (v: unknown, fb = ''): string => (typeof v === 'string' ? v : fb);
const numOf = (v: unknown, fb = 0): number => (typeof v === 'number' && Number.isFinite(v) ? v : fb);
const strArr = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
const jsonResp = (status: number, body: unknown): Response =>
  new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

/** Default Brief surfaces strictly user-from-chat tasks; extra sources opt in explicitly. */
export const DEFAULT_BRIEF_SOURCES: readonly string[] = Object.freeze(['chat_tasks']);

export type BriefSourceContributor = (ctx: {
  readonly tasks: readonly StoreRawNode[];
  readonly bindings: readonly StoreRawNode[];
  readonly inbox: readonly StoreRawNode[];
  readonly now: number;
  readonly principal: string;
  readonly storeId: string;
}) => readonly BriefDecideItem[];

const registeredBriefSources = new Map<string, { readonly enabled: boolean; readonly contribute?: BriefSourceContributor }>();
const AUTO_TASK_SOURCES = new Set(
  'flywheel cos health triage cron schedule scheduled loop trigger synthetic automated auto system external external_store ci bot merge_train promote_train watchdog eval'.split(' '),
);
const AUTO_TASK_TAGS = new Set(
  'flywheel cos synthetic automated health_finding origin:external_store origin:flywheel origin:cos origin:automated origin:synthetic source:flywheel source:cos source:health source:automated source:synthetic'.split(' '),
);
const NON_BINDING_SOURCES = new Set(['chat_tasks', 'inbox', 'cos', 'tasks', 'all_tasks']);

/** Registers an opt-in Brief source (e.g. `'flywheel'`, `'cos'`, or a custom plugin contributor). */
export function registerBriefSource(
  id: string,
  opts?: { readonly enabled?: boolean; readonly contribute?: BriefSourceContributor },
): () => void {
  const key = id.trim().toLowerCase();
  if (!key) return () => {};
  const entry = { enabled: opts?.enabled !== false, ...(opts?.contribute ? { contribute: opts.contribute } : {}) };
  registeredBriefSources.set(key, entry);
  return () => { if (registeredBriefSources.get(key) === entry) registeredBriefSources.delete(key); };
}

export function readBootPluginsRaw(): unknown {
  let raw: unknown = (globalThis as Record<string, unknown>)['__impBootPlugins'];
  if (raw === undefined && typeof document !== 'undefined') {
    try {
      const el = document.getElementById?.('imp-mvp-plugins');
      const txt = el?.tagName === 'SCRIPT' ? el.textContent?.trim() : '';
      if (txt) raw = JSON.parse(txt);
    } catch { /* ignore */ }
  }
  return raw;
}

const BRIEF_PLUGIN_KEYS = ['swarm', 'tasks', 'flywheel', 'models', 'diff', 'views'] as const;

export function readBriefPlugins(): BriefPlugins {
  const raw = readBootPluginsRaw();
  if (isRec(raw)) {
    const en = Array.isArray(raw['enabled'])
      ? new Set(raw['enabled'].map((e) => (typeof e === 'string' ? e : isRec(e) ? strOf(e['name'], strOf(e['id'])) : '').trim()).filter(Boolean))
      : null;
    const dis = new Set(strArr(raw['disabled']).map((s) => s.trim()).filter(Boolean));
    if (en || dis.size) {
      const has = (k: string): boolean => !dis.has(k) && (en ? en.has(k) : true);
      return { swarm: has('swarm'), tasks: has('tasks'), flywheel: has('flywheel'), models: has('models'), diff: has('diff'), views: has('views') };
    }
    if (BRIEF_PLUGIN_KEYS.some((k) => typeof raw[k] === 'boolean')) {
      const b = (k: string): boolean => raw[k] === true;
      return { swarm: b('swarm'), tasks: b('tasks'), flywheel: b('flywheel'), models: b('models'), diff: b('diff'), views: b('views') };
    }
  }
  return { swarm: true, tasks: true, flywheel: true, models: true, diff: true, views: true };
}

export function buildModelCatalog(
  rows: readonly Record<string, unknown>[],
  runtimes: readonly StoreRawNode[],
): Record<string, unknown>[] {
  const byId = new Map<string, Record<string, unknown>>();
  for (const r of rows) {
    const id = strOf(r['id']).trim();
    if (!id) continue;
    const meta = isRec(r['meta']) ? r['meta'] : null;
    const label = strOf(r['display_name']).trim() || strOf(r['label']).trim() || id;
    const provider = strOf(r['provider']).trim();
    const tier = strOf(r['tier']).trim();
    const status = strOf(r['status']).trim();
    const src = strOf(r['source_plugin']).trim() || strOf(meta?.['source_plugin']).trim() || 'models';
    const av = r['available'];
    byId.set(id, {
      id, label, source_plugin: src,
      ...(provider ? { provider } : {}),
      ...(tier ? { tier } : {}),
      ...(status ? { status } : {}),
      available: av !== false && av !== 0,
      sources: [src],
    });
  }
  for (const n of runtimes) {
    const src = strOf(n.body['plugin_id'], 'agents').trim() || 'agents';
    for (const raw of strArr(n.body['models'])) {
      const id = raw.trim();
      if (!id) continue;
      const prev = byId.get(id);
      if (prev) {
        const srcs = Array.isArray(prev['sources']) ? prev['sources'] as string[] : [strOf(prev['source_plugin'], src)];
        if (!srcs.includes(src)) prev['sources'] = [...srcs, src];
      } else {
        byId.set(id, { id, label: id, source_plugin: src, available: true, sources: [src] });
      }
    }
  }
  return [...byId.values()];
}

export function resolveBriefSources(
  explicit?: readonly string[] | null,
  cfgSources?: readonly string[] | null,
): ReadonlySet<string> {
  const out = new Set<string>();
  const addAll = (xs: readonly string[] | null | undefined): void => {
    for (const s of xs ?? []) { const k = s.trim().toLowerCase(); if (k) out.add(k); }
  };
  if (explicit && explicit.length > 0) {
    addAll(explicit);
    return out;
  }
  addAll(DEFAULT_BRIEF_SOURCES);
  addAll(cfgSources);
  const raw = readBootPluginsRaw();
  if (isRec(raw)) addAll(strArr(raw['brief_sources']));
  for (const [id, ent] of registeredBriefSources) if (ent.enabled) out.add(id);
  return out;
}

export function wantsBriefBindings(sources: ReadonlySet<string>): boolean {
  for (const s of sources) if (!NON_BINDING_SOURCES.has(s)) return true;
  return false;
}

function chOf(n: StoreRawNode): string {
  const b = strOf(n.body['channel']).trim();
  if (b) return b;
  const t = n.tags.find((x) => x.startsWith('channel:') && x.length > 8);
  return t ? t.slice(8) : '';
}

export function isFlywheelTask(n: StoreRawNode): boolean {
  const b = n.body, m = isRec(b['metadata']) ? b['metadata'] : null;
  const s = strOf(b['source'], strOf(b['source_plugin'], strOf(m?.['source']))).trim().toLowerCase();
  return s.startsWith('flywheel') || Boolean(strOf(b['binding_id'], strOf(b['flywheel_binding_id'], strOf(m?.['binding_id']))).trim())
    || n.tags.some((t) => { const l = t.toLowerCase(); return l === 'flywheel' || l.startsWith('flywheel:') || l.startsWith('binding:') || l === 'source:flywheel' || l === 'origin:flywheel'; });
}

export function isCosTask(n: StoreRawNode): boolean {
  const b = n.body, m = isRec(b['metadata']) ? b['metadata'] : null;
  const s = strOf(b['source'], strOf(b['source_plugin'], strOf(m?.['source']))).trim().toLowerCase();
  return s === 'cos' || s.startsWith('cos.') || Boolean(strOf(b['loop_run_id'], strOf(b['loop_def_id'], strOf(b['draft_id']))).trim())
    || n.tags.some((t) => { const l = t.toLowerCase(); return l === 'cos' || l.startsWith('cos.') || l.startsWith('cos:') || l.startsWith('loop:') || l === 'source:cos' || l === 'origin:cos'; });
}

/** True strictly for tasks originated by a human user from Chat (excluding automated/plugin/synthetic tasks). */
export function isUserChatTask(n: StoreRawNode): boolean {
  const b = n.body, m = isRec(b['metadata']) ? b['metadata'] : null;
  if (b['synthetic'] === true || b['automated'] === true || b['external'] === true) return false;
  if (isFlywheelTask(n) || isCosTask(n)) return false;
  if (strOf(b['trigger_id'], strOf(b['source_item_id'], strOf(m?.['source_item_id']))).trim()) return false;
  for (const raw of [b['source'], b['source_plugin'], b['origin'], b['origin_kind'], m?.['source'], m?.['origin']]) {
    const s = strOf(raw).trim().toLowerCase();
    if (s && (AUTO_TASK_SOURCES.has(s) || s.startsWith('flywheel') || s.startsWith('cos.'))) return false;
  }
  const tagsLc = n.tags.map((t) => t.toLowerCase());
  if (tagsLc.some((t) => AUTO_TASK_TAGS.has(t) || t.startsWith('channel:imp::'))) return false;
  const ch = chOf(n).toLowerCase();
  if (ch.startsWith('imp::') || ch === 'flywheel' || ch === 'cos') return false;
  const creator = strOf(b['created_by'], strOf(b['requested_by'], strOf(b['requester'], strOf(b['author'], n.owner)))).trim().toLowerCase();
  if (creator === 'agent:flywheel' || creator === 'agent:cos' || creator === 'system' || creator.startsWith('system:')) return false;
  const originAuthor = strOf(b['origin_author'], strOf(m?.['origin_author'])).trim().toLowerCase();
  if (originAuthor && !originAuthor.startsWith('human:')) return false;
  const originMsg = strOf(b['origin_message_id']).trim();
  const originThread = strOf(b['origin_thread_id']).trim();
  const threadId = strOf(b['thread_id']).trim();
  const src = strOf(b['source'], strOf(m?.['source'], strOf(b['origin']))).trim().toLowerCase();
  const srcView = strOf(b['source_view'], strOf(m?.['source_view'])).trim().toLowerCase();
  if (srcView && srcView !== 'chat' && !originMsg && !originThread && !threadId) return false;
  const isExplicitChat = src === 'chat' || src === 'user_chat' || srcView === 'chat' || tagsLc.includes('origin:chat') || tagsLc.includes('source:chat') || tagsLc.includes('origin:user_chat');
  if (originMsg || src === 'user_chat' || tagsLc.includes('origin:user_chat')) return true;
  return creator.startsWith('human:') && Boolean(originThread || threadId || isExplicitChat || ch);
}

export function allowBriefInbox(
  sources: ReadonlySet<string>,
  chatTaskIds: ReadonlySet<string>,
  n: StoreRawNode,
  kind: string,
  src: string,
  taskId: string,
  bindingId: string,
  targetRef: string,
): boolean {
  const b = n.body, srcLc = src.toLowerCase();
  const isFw = srcLc === 'flywheel' || Boolean(bindingId) || n.id.startsWith('inbox_decision_fw_') || targetRef.startsWith('lane:');
  const isCos = srcLc === 'cos' || Boolean(strOf(b['draft_id']) || strOf(b['loop_run_id'])) || targetRef.startsWith('cos:');
  const gatesChat = kind === 'decision' && !isFw && !isCos && Boolean(taskId && chatTaskIds.has(taskId));
  return (sources.has('chat_tasks') && gatesChat)
    || (isFw && sources.has('flywheel'))
    || (isCos && sources.has('cos'))
    || (!isFw && !isCos && sources.has('inbox'))
    || (!isFw && !isCos && srcLc !== 'chat_tasks' && sources.has(srcLc));
}

export function allowBriefTask(sources: ReadonlySet<string>, chatTaskIds: ReadonlySet<string>, tn: StoreRawNode): boolean {
  return sources.has('all_tasks')
    || sources.has('tasks')
    || (sources.has('chat_tasks') && chatTaskIds.has(tn.id))
    || (sources.has('flywheel') && isFlywheelTask(tn))
    || (sources.has('cos') && isCosTask(tn));
}

export function allowBriefBinding(sources: ReadonlySet<string>, src: string): boolean {
  const lc = src.toLowerCase();
  return sources.has('flywheel') || sources.has('triage') || (lc !== 'chat_tasks' && sources.has(lc));
}

export function appendBriefContributors(
  decide: BriefDecideItem[],
  sources: ReadonlySet<string>,
  isSnoozed: (itemId: string, rawId: string) => boolean,
  ctx: Parameters<BriefSourceContributor>[0],
): void {
  if (registeredBriefSources.size === 0) return;
  const seen = new Set(decide.map((d) => d.id));
  for (const [id, ent] of registeredBriefSources) {
    if (!ent.contribute || !sources.has(id)) continue;
    for (const it of ent.contribute(ctx)) {
      if (!seen.has(it.id) && !isSnoozed(it.id, it.links.node_id ?? it.id)) {
        seen.add(it.id);
        decide.push(it);
      }
    }
  }
}

/** Revision-fenced canonical dismissal check matching `packages/swarm/src/waiting.rs::is_notice_dismissed`. */
export function isNoticeDismissed(body: Record<string, unknown>, version: number): boolean {
  const at = body['dismissed_at_ms'], rev = body['dismissed_rev'];
  if (typeof at !== 'number' || !Number.isSafeInteger(at) || at <= 0) return false;
  if (typeof rev !== 'number' || !Number.isSafeInteger(rev) || rev < 1) return false;
  if (version > rev) return false;
  const se = body['stage_entered_ms'];
  return typeof se !== 'number' || !Number.isFinite(se) || se <= at;
}

/** Extracts the canonical Store node ID from a Brief `item_id` (`<kind>:<entity>:<id>`) or raw ID. */
export function canonicalIdFromBriefItemId(itemId: string): string {
  const t = itemId.trim().replace(/^node:/, '');
  const m = /^(?:decision|approval|review|blocked|triage):(?:inbox|task|binding|message|draft|commitment):(.+)$/.exec(t);
  return (m ? m[1]! : t).trim();
}

export interface SwarmVerbIo {
  readonly storeId: string;
  readonly principal: string;
  readonly clientOpId: string;
  readonly tsMs: number;
  readonly signal: AbortSignal;
  readNode(id: string, sig: AbortSignal): Promise<{ readonly resp: Response; readonly data: Record<string, unknown>; readonly node: StoreRawNode | null }>;
  commit(body: Record<string, unknown>, sig: AbortSignal): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }>;
}

function mkTx(io: SwarmVerbIo) {
  let last: { readonly resp: Response; readonly data: Record<string, unknown> } | null = null;
  const tx: ProtocolVerbTransport = {
    async commit(cr, cs) {
      last = await io.commit({ preconditions: cr.preconditions, ops: cr.ops, client_op_id: cr.clientOpId }, cs);
      if (last.resp.ok) return { ok: true, headSeq: numOf(last.data['head_seq'], 0), ...(last.data['deduped'] === true ? { deduplicated: true } : {}) };
      const st = last.resp.status;
      return {
        ok: false,
        kind: st === 409 ? 'precondition' : st === 403 ? 'permission' : st === 400 ? 'validation' : 'backend',
        code: strOf(last.data['code'], `HTTP_${st}`),
        message: strOf(last.data['error'], `HTTP ${st}`),
        sent: true,
      };
    },
    async read(_s, q, rs) {
      const r = q.kind === 'node' ? await io.readNode(q.id, rs) : null;
      return { kind: 'node', node: (r?.node ?? null) as unknown as NodeRecord | null, asOfSeq: 0 } as never;
    },
  };
  const fail = (vr: { readonly status: number; readonly code: string; readonly message: string }): Response =>
    last && !last.resp.ok ? jsonResp(last.resp.status, last.data) : jsonResp(vr.status, { ok: false, code: vr.code, error: vr.message });
  return { tx, fail };
}

/** Commits `wait.clear` with the fail-closed linked-decision guard (specs/canonical-view-state.md). */
export async function commitWaitClear(
  io: SwarmVerbIo,
  node: StoreRawNode,
  body: Record<string, unknown>,
  ops: Record<string, unknown>[],
  hasRemovedWait: boolean,
  nextVersion: number,
  nextWaits: readonly Record<string, unknown>[],
): Promise<Response> {
  const extraPre: Record<string, unknown>[] = [];
  const linkedDecId = strOf(node.body['decision_id']).trim().replace(/^node:/, '');
  if (linkedDecId && hasRemovedWait) {
    const decRd = await io.readNode(linkedDecId, io.signal);
    if (!decRd.resp.ok) return jsonResp(decRd.resp.status, decRd.data);
    const dn = decRd.node;
    if (dn) {
      const db = dn.body, dm = isRec(db['metadata']) ? db['metadata'] : null;
      const dSt = strOf(db['status'], 'pending').trim().toLowerCase();
      const dDs = strOf(db['decision_status']).trim().toLowerCase();
      const dMsg = strOf(dm?.['message_id']).trim().replace(/^node:/, '');
      const hasTermTag = dn.tags.some((t) => t === 'status:responded' || t === 'status:resolved' || t === 'status:cancelled' || t === 'status:archived');
      const isOpen = !hasTermTag && dSt === 'pending' && db['resolved'] !== true && (dDs === '' || dDs === 'open' || dDs === 'clarifying');
      if (isOpen && (!dMsg || dMsg === node.id)) {
        if (body['cancel_linked_decision'] !== true) {
          return jsonResp(409, {
            ok: false,
            code: 'E_LINKED_DECISION_OPEN',
            error: `Cannot clear wait while linked decision '${linkedDecId}' is open`,
            decision_id: linkedDecId,
          });
        }
        if (!io.principal.startsWith('human:')) {
          return jsonResp(403, { ok: false, code: 'E_FORBIDDEN', error: 'Only a human principal may cancel a linked decision' });
        }
        const cancelReason = strOf(body['reason']).trim();
        if (!cancelReason) {
          return jsonResp(400, { ok: false, code: 'E_VALIDATION', error: 'reason is required when cancel_linked_decision is true' });
        }
        const dcMod = await import('@imp/components/decision_card.js');
        const built = dcMod.buildCanonicalDecisionRespondCommit(
          dn, { action: 'cancel', reason: cancelReason, expected_version: dn.version }, io.principal, io.tsMs,
        );
        if (!built.ok) return jsonResp(built.status, { ok: false, code: built.code, error: built.error });
        if (built.changed) {
          extraPre.push(...(built.preconditions as unknown as Record<string, unknown>[]));
          ops.push(...(built.ops as unknown as Record<string, unknown>[]));
        }
      }
    }
  }
  const { tx, fail } = mkTx(io);
  const vr = await dispatchProtocolVerb(tx, {
    storeId: io.storeId || 'default',
    verb: 'wait.clear',
    target_ref: node.id,
    expected_rev: node.version,
    door: 'two_way',
    actor: io.principal,
    clientOpId: io.clientOpId,
    preconditions: extraPre as unknown as readonly Precondition[],
    ops: ops as unknown as readonly CommitOp[],
  }, io.signal);
  if (!vr.ok) return fail(vr);
  return jsonResp(200, { ok: true, version: nextVersion, changed: true, waiting_on: nextWaits });
}

/** Routes Brief snooze/unsnooze/dismiss/undismiss to canonical entity protocol verbs (zero overlay-silo writes). */
export async function commitBriefCanonicalAction(
  io: SwarmVerbIo,
  action: 'dismiss' | 'undismiss' | 'snooze' | 'unsnooze',
  itemId: string,
  body: Record<string, unknown>,
): Promise<Response> {
  const targetRef = canonicalIdFromBriefItemId(strOf(body['target_ref'], itemId));
  if (!targetRef) return jsonResp(400, { ok: false, code: 'E_INVALID_TARGET', error: 'Missing canonical target_ref/item_id' });
  const rd = await io.readNode(targetRef, io.signal);
  if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
  const n = rd.node;
  if (!n) return jsonResp(404, { ok: false, code: 'E_NOT_FOUND', error: `Node '${targetRef}' not found` });
  const expRev = typeof body['expected_rev'] === 'number'
    ? body['expected_rev']
    : (typeof body['expected_version'] === 'number' ? body['expected_version'] : n.version);
  const untilMs = numOf(body['until_ms'], io.tsMs + 86_400_000);
  const reason = strOf(body['reason']).trim() || 'dismissed from brief';
  const isInbox = n.tags.includes('inbox') || n.tags.includes('decision:v1') || /^(?:decision|approval):inbox:/.test(itemId);
  const isBinding = n.tags.includes('flywheel_binding') || n.tags.some((t) => t.startsWith('triage:')) || itemId.startsWith('triage:binding:');
  const isDraft = n.tags.includes('cos.draft') || targetRef.startsWith('cos:draft:');
  const isCommit = n.tags.includes('cos.commitment') || targetRef.startsWith('cos:commitment:');
  const { tx, fail } = mkTx(io);
  const base = { storeId: io.storeId || 'default', target_ref: n.id, expected_rev: expRev, actor: io.principal, clientOpId: io.clientOpId, nowMs: io.tsMs };
  let vr;
  if (isInbox) {
    if (action === 'undismiss') return jsonResp(400, { ok: false, code: 'E_UNSUPPORTED_ACTION', error: 'Cancelled decisions cannot be undismissed' });
    if (action === 'dismiss') {
      await import('@imp/components/decision_card.js');
      vr = await dispatchProtocolVerb(tx, { ...base, verb: 'decision.cancel', door: 'two_way', node: n, params: { reason } }, io.signal);
    } else {
      vr = await dispatchProtocolVerb(tx, { ...base, verb: 'decision.snooze', door: 'two_way', params: { snoozed_until_ms: action === 'snooze' ? untilMs : null } }, io.signal);
    }
  } else if (isBinding) {
    const fwAct = action === 'snooze' ? 'defer' : action === 'dismiss' ? 'reject' : 'reopen';
    const isExt = Boolean(n.body['external']) || (strOf(n.body['executor']) !== '' && strOf(n.body['executor']) !== 'impromptu');
    const door = fwAct === 'reject' && isExt ? 'one_way' : 'two_way';
    const params: JsonObject = {
      binding_id: n.id,
      action: fwAct,
      expected_version: expRev,
      ...(fwAct === 'defer' ? { until_ms: untilMs, snoozed_until_ms: untilMs } : {}),
      ...(fwAct === 'reject' ? { reason } : {}),
    };
    vr = await dispatchProtocolVerb(tx, {
      ...base, verb: 'flywheel.triage', door, assignee: 'agent:flywheel', params,
      ...(door === 'one_way' && body['confirmed'] === true ? { confirmed: true, approval: { approvedBy: io.principal, approvedAtMs: io.tsMs } } : {}),
    }, io.signal);
  } else if (isDraft) {
    if (action === 'dismiss') {
      vr = await dispatchProtocolVerb(tx, {
        ...base, verb: 'cos.control', door: 'two_way', assignee: 'agent:cos',
        params: { action: 'reject_draft', draft_id: n.id, caller_principal: io.principal, provenance: 'directive', expected_version: expRev, reason },
      }, io.signal);
    } else if (action === 'snooze' || action === 'unsnooze') {
      vr = await dispatchProtocolVerb(tx, {
        ...base, verb: 'decision.snooze', door: 'two_way',
        params: { snoozed_until_ms: action === 'snooze' ? untilMs : null },
      }, io.signal);
    } else {
      return jsonResp(400, { ok: false, code: 'E_UNSUPPORTED_ACTION', error: 'Rejected drafts cannot be undismissed' });
    }
  } else if (isCommit) {
    vr = await dispatchProtocolVerb(tx, {
      ...base, verb: 'cos.commitment.update', door: 'two_way', assignee: 'agent:cos',
      params: {
        commitment_id: n.id,
        caller_principal: io.principal,
        provenance: 'directive',
        expected_version: expRev,
        ...(action === 'snooze' || action === 'unsnooze'
          ? { snoozed_until_ms: action === 'snooze' ? untilMs : null }
          : { resolved_at_ms: action === 'dismiss' ? io.tsMs : null }),
      },
    }, io.signal);
  } else {
    const params: JsonObject = action === 'snooze'
      ? { snoozed_until_ms: untilMs }
      : action === 'unsnooze'
        ? { snoozed_until_ms: null }
        : action === 'dismiss'
          ? { dismissed_at_ms: io.tsMs, dismissed_rev: expRev + 1 }
          : { dismissed_at_ms: null, dismissed_rev: null };
    vr = await dispatchProtocolVerb(tx, { ...base, verb: 'task.snooze', door: 'two_way', params }, io.signal);
  }
  if (!vr.ok) return fail(vr);
  return jsonResp(200, { ok: true, head_seq: vr.commit.ok ? vr.commit.headSeq : 0, ...(vr.commandId ? { command_id: vr.commandId } : {}) });
}

/** Routes `PATCH /api/tasks/:id` through `task.transition`, keeping `body.status` and `status:*` tags in sync. */
export async function commitTaskPatchTransition(
  io: SwarmVerbIo,
  tid: string,
  body: Record<string, unknown>,
): Promise<Response> {
  const rd = await io.readNode(tid, io.signal);
  if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
  if (!rd.node) return jsonResp(404, { error: `Task '${tid}' not found` });
  const expRev = typeof body['expected_rev'] === 'number'
    ? body['expected_rev']
    : (typeof body['expected_version'] === 'number' ? body['expected_version'] : rd.node.version);
  const cleanBody = { ...body };
  delete cleanBody['expected_rev'];
  delete cleanBody['expected_version'];
  delete cleanBody['client_op_id'];
  const nextStatus = typeof cleanBody['status'] === 'string' ? cleanBody['status'].trim().toLowerCase() : '';
  const nextTags = nextStatus
    ? [...rd.node.tags.filter((t) => !t.startsWith('status:')), `status:${nextStatus}`]
    : rd.node.tags;
  const nextBody = { ...rd.node.body, ...cleanBody, ...(nextStatus ? { status: nextStatus } : {}), updated_at_ms: io.tsMs };
  const { tx, fail } = mkTx(io);
  const vr = await dispatchProtocolVerb(tx, {
    storeId: io.storeId || 'default',
    verb: 'task.transition',
    target_ref: rd.node.id,
    expected_rev: expRev,
    door: 'two_way',
    actor: io.principal,
    clientOpId: io.clientOpId,
    ops: [{ PutNode: { id: rd.node.id, ...(rd.node.owner ? { owner: rd.node.owner } : {}), tags: nextTags, body: nextBody } }] as unknown as readonly CommitOp[],
  }, io.signal);
  if (!vr.ok) return fail(vr);
  return jsonResp(200, { ok: true, head_seq: vr.commit.ok ? vr.commit.headSeq : 0 });
}
