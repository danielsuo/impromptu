// Frame-safe canonical @imp/core/commands Direct-Store command & protocol-move SDK (specs/packages.md, FB-6).

import type { CommitOp, Handle, JsonObject, JsonValue, NodeRecord, Precondition } from './idb.js';
import { isPlainObject, isProtoKey } from './layout.js';
import { stateOps } from './state_ops.js';
import type { InboundSyncEvent as StateInboundSyncEvent, SyncCursor as StateSyncCursor } from './state.js';
import type {
  InboundSyncEvent as WireInboundSyncEvent,
  ReadResultFor,
  SyncCursor as WireSyncCursor,
  TransportCommitRequest,
  TransportCommitResult,
  TransportReadResult,
} from './transports/types.js';

export interface CommandCommitTransport {
  commit(req: TransportCommitRequest, signal: AbortSignal): Promise<TransportCommitResult>;
}

export interface CommandAwaitTransport {
  read(storeId: string, query: { readonly kind: 'node'; readonly id: string }, signal: AbortSignal): Promise<ReadResultFor<{ readonly kind: 'node'; readonly id: string }> | TransportReadResult>;
  connect?: (
    cursor: StateSyncCursor & WireSyncCursor,
    onEvent: (ev: StateInboundSyncEvent | WireInboundSyncEvent) => void,
    signal: AbortSignal,
  ) => void;
}

export type CommandDoor = 'read' | 'two_way' | 'one_way';
export type CommandExecutionStatus = 'succeeded' | 'failed' | 'expired' | 'cancelled';

export const DEFAULT_COMMAND_TIMEOUT_MS = 60_000;

export interface OneWayApprovalPayload {
  readonly approval_ref: string;
  readonly approved_by: string;
  readonly approved_at_ms: number;
}

export interface CommandApprovalInput {
  readonly approvedBy: string;
  readonly approvalRef?: string | undefined;
  readonly approvedAtMs?: number | undefined;
  readonly createApprovalNode?: boolean | undefined;
}

export interface DispatchCommandRequest<P extends JsonObject = JsonObject> {
  readonly storeId: string;
  /** Namespaced command op, e.g. "race.select_winner" or "tasks.nudge". */
  readonly op: string;
  /** Explicit DoorClass matching AgentCommandBody.door. */
  readonly door: CommandDoor;
  /** Structured arguments matching AgentCommandBody.params. */
  readonly params: P;
  /** Idempotency key; generates a fresh UUIDv4 if omitted. */
  readonly clientOpId?: string | undefined;
  /** Optional assignee handle ("agent:<id>", "role:<r>", or "human:<id>") for `assigned_to` edge. */
  readonly assignee?: string | undefined;
  /** Optional TTL / timeout matching DEFAULT_COMMAND_TIMEOUT_MS (60_000) / MAX (600_000). */
  readonly timeoutMs?: number | undefined;
  readonly ttlMs?: number | undefined;
  readonly expiresAtMs?: number | undefined;
  /** Optional extra `agent_command` tags (always preserves `agent_command` and `status:queued`). */
  readonly extraTags?: readonly string[] | undefined;
  /** Optional CAS preconditions; defaults to `[{ NodeVersion: { id: commandId, expected: 0 } }]`. */
  readonly preconditions?: readonly Precondition[] | undefined;
  /** Optional co-committed Store ops in the same atomic transaction. */
  readonly extraOps?: readonly CommitOp[] | undefined;
  /** Optional inline human:* approval for `one_way` commands when confirmed. */
  readonly approval?: CommandApprovalInput | undefined;
  readonly confirmed?: boolean | undefined;
  readonly approvedBy?: string | undefined;
}

export interface DispatchedCommand {
  /** Always `cmd:<clientOpId>` (never `cmd-` or `cmd_`). */
  readonly commandId: `cmd:${string}`;
  readonly clientOpId: string;
  readonly commit: TransportCommitResult;
  readonly approvalRef?: string | undefined;
}

export interface CommandResultOutcome {
  readonly status: CommandExecutionStatus;
  readonly result?: JsonValue | undefined;
  readonly error?: JsonObject | undefined;
  readonly headSeq?: number | undefined;
}

export interface AwaitCommandOptions {
  readonly timeoutMs?: number | undefined;
  readonly sinceSeq?: number | undefined;
}

export interface CommitProtocolMoveRequest<M extends string = string, P extends JsonObject = JsonObject> {
  readonly storeId: string;
  readonly scopeId: string;
  readonly protocolRef: string;
  readonly moveKind: M;
  readonly role: string;
  readonly payload: P;
  readonly expectedScopeStateVersion: number;
  readonly clientOpId?: string | undefined;
}

const A = Array.isArray, O = Object, M = Math, isO = isPlainObject, U = undefined,
  abErr = (): Error => new DOMException('Aborted', 'AbortError'),
  rid = (): string => globalThis.crypto?.randomUUID?.() ?? stateOps.mintUuidV7(),
  isValidClientOpId = (v: string): boolean => stateOps.okId(v),
  DR = new Set(['read', 'two_way', 'one_way']), TM = new Set(['succeeded', 'failed', 'expired', 'cancelled']),
  MT = new Map<string, readonly [number, number, string]>(),
  asS = (v: unknown) => typeof v === 'string' ? v.trim() : '',
  tI = (v: unknown) => typeof v === 'number' && Number.isFinite(v) ? M.trunc(v) : U,
  sl = (s: string) => s.replace(/:/g, '-'),
  pT = (v: unknown): CommandExecutionStatus | null => { const s = asS(v); return TM.has(s) ? s as CommandExecutionStatus : null; },
  putN = (id: string, tags: readonly string[], body: JsonObject): CommitOp => ({ PutNode: { id, tags, body } }),
  nv = (id: string, expected: number): Precondition => ({ NodeVersion: { id, expected } }),
  isPI = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v > 0,
  sxOf = async (c: string): Promise<string> => { const c0 = sl(c); return c0.length <= 96 ? c0 : sha256HexCanonicalJson(c).catch(() => c0.slice(0, 96)); },
  cj = (v: unknown): string => v === null || typeof v !== 'object' ? JSON.stringify(v) ?? 'null'
    : A(v) ? `[${v.map((x) => cj(x === U ? null : x)).join(',')}]`
    : `{${O.keys(v).filter((k) => !isProtoKey(k) && (v as Record<string, unknown>)[k] !== U).sort().map((k) => `${JSON.stringify(k)}:${cj((v as Record<string, unknown>)[k])}`).join(',')}}`;

export async function sha256HexCanonicalJson(v: unknown): Promise<string> {
  const s = globalThis.crypto?.subtle;
  if (!s) throw new Error('subtle');
  return [...new Uint8Array(await s.digest('SHA-256', new TextEncoder().encode(cj(v))))].map((b) => b.toString(16).padStart(2, '0')).join('');
}

const stOf = (n: unknown): CommandExecutionStatus | null => {
  if (!isO(n)) return null;
  for (const t of A(n['tags']) ? n['tags'] : []) { const s = typeof t === 'string' && t.startsWith('status:') ? pT(t.slice(7)) : null; if (s) return s; }
  return isO(n['body']) ? pT(n['body']['status']) : null;
};

function toOut(s: CommandExecutionStatus | null, b: unknown, q?: number): CommandResultOutcome | null {
  if (!s) return null;
  const o = isO(b) ? b : null, r = o?.['error'], c = asS(o?.['code']),
    e = isO(r) ? r as JsonObject : typeof r === 'string' && r ? { message: r, ...(c && { code: c }) } : c ? { code: c } : U;
  return { status: s, ...(o && o['result'] !== U && { result: o['result'] as JsonValue }), ...(e && { error: e }), ...(q !== U && { headSeq: q }) };
}

export async function dispatchCommand<P extends JsonObject = JsonObject>(t: CommandCommitTransport, q: DispatchCommandRequest<P>, g: AbortSignal): Promise<DispatchedCommand> {
  if (g.aborted) throw abErr();
  const s = asS(q.storeId), op = asS(q.op), c = q.clientOpId !== U ? asS(q.clientOpId) : rid();
  if (!s || !op || !DR.has(q.door) || !isO(q.params) || !isValidClientOpId(c)) throw new Error('bad');
  const to = tI(q.timeoutMs), toC = to !== U ? M.min(6e5, M.max(1, to)) : U, ttl = M.max(1, tI(q.ttlMs) ?? toC ?? 3e5),
    mk = `${c}\0${ttl}\0${q.expiresAtMs ?? ''}`;
  let mv = MT.get(mk);
  if (!mv) {
    const n = Date.now();
    if (MT.size > 256) MT.clear();
    MT.set(mk, mv = [n, tI(q.expiresAtMs) ?? n + ttl, await sxOf(c)]);
  }
  const [ts, exp, sx] = mv, id: `cmd:${string}` = `cmd:${sx}`, asg = q.assignee !== U ? asS(q.assignee) : '', ops: CommitOp[] = [...(q.extraOps ?? [])], ap0 = q.approval;
  if (asg && !/^(?:agent|role|human):.+/.test(asg)) throw new Error(asg);
  let ap: OneWayApprovalPayload | undefined, ar: string | undefined;
  if (q.door === 'one_way' && (ap0 || q.confirmed === !0)) {
    const rw = asS(ap0?.approvedBy ?? q.approvedBy), u = rw.replace(/^human:/, '').trim();
    if (!rw || /^(?:agent|role|node|store):/i.test(rw) || !u) throw new Error('human:' + rw);
    const by = `human:${u}`, at = tI(ap0?.approvedAtMs) ?? ts, ex = ap0?.approvalRef?.trim();
    ar = ex || `approval:${sx}`;
    if (!ex && ap0?.createApprovalNode !== !1) ops.push(putN(ar, ['approval', 'status:approved'], { command_id: id, op, params_sha256: await sha256HexCanonicalJson(q.params), approved_by: by, approved_at_ms: at, expires_at_ms: exp }));
    ap = { approval_ref: ar, approved_by: by, approved_at_ms: at };
  }
  ops.push(putN(id, [...new Set(['agent_command', 'status:queued', ...(q.extraTags ?? []).map(asS).filter(Boolean)])], { op, door: q.door, params: q.params, client_op_id: c, expires_at_ms: exp, ...(toC !== U && { timeout_ms: toC }), ...(ap && { approval: ap as unknown as JsonObject }) }));
  if (asg) ops.push({ PutEdge: { src: id, dst: asg as Handle, kind: 'assigned_to' } });
  return { commandId: id, clientOpId: c, commit: await t.commit({ storeId: s, clientOpId: c, preconditions: q.preconditions ?? [nv(id, 0)], ops }, g), ...(ar && { approvalRef: ar }) };
}

export async function awaitCommandResult(t: CommandAwaitTransport, sId: string, id: `cmd:${string}`, g: AbortSignal, o?: AwaitCommandOptions): Promise<CommandResultOutcome> {
  if (g.aborted) throw abErr();
  const s = asS(sId) || 'default';
  if (!id.startsWith('cmd:') || id.length < 5) throw new Error(id);
  const c = id.slice(4), rk = `cmd_result:${c}`, dl = Date.now() + M.max(10, tI(o?.timeoutMs) ?? 15e3),
    rd = () => t.read(s, { kind: 'node', id }, g).then((r) => r.kind === 'node' ? toOut(stOf(r.node), (r as { node: NodeRecord }).node?.body, r.asOfSeq) : null),
    im = await rd();
  if (im) return im;
  return new Promise((ok, no) => {
    let w = 25, pt: ReturnType<typeof setTimeout> | undefined;
    const ac = new AbortController(), sg = ac.signal,
      end = (fn: (v: never) => void, v: unknown) => !sg.aborted && (clearTimeout(pt), clearTimeout(dt), ac.abort(), fn(v as never)),
      ab = () => end(no, abErr()),
      dt = setTimeout(() => end(no, O.assign(new Error('No agent answered in time'), { status: 504, code: 'E_COMMAND_TIMEOUT' })), M.max(1, dl - Date.now())),
      step = (im0?: 1): void => {
        if (sg.aborted || g.aborted) return;
        clearTimeout(pt);
        if (im0) return void rd().then((r) => r ? end(ok, r) : step(), () => g.aborted ? ab() : step());
        const lf = dl - Date.now();
        if (lf > 0) pt = setTimeout(() => (w = M.min(250, w * 2), step(1)), M.min(w, lf));
      };
    g.addEventListener('abort', ab, { once: !0, signal: sg });
    try {
      t.connect?.({ storeId: s, storeUid: '', sinceSeq: o?.sinceSeq ?? 0, shouldHydrate: (h) => h.id === id }, (ev): void => {
        if (sg.aborted || !('storeId' in ev) || ev.storeId !== s) return;
        if (ev.kind === 'resync') return step(1);
        if (ev.kind === 'delta') for (const op of ev.ops) {
          if (op.kind === 'put_node' && op.node.id === id) { const r = toOut(stOf(op.node), op.node.body, ev.lastSeq); if (r) return void end(ok, r); }
          else if (op.kind === 'set_tags' && op.id === id) return step(1);
          else if (op.kind === 'emit_event') {
            const p = op.payload;
            if (op.target === rk || op.target === id || op.eventKind === rk || p?.['command_id'] === id || p?.['client_op_id'] === c) {
              const r = isO(p) ? toOut(pT(p['status']), p, typeof p['seq'] === 'number' ? p['seq'] : ev.lastSeq) : null;
              return void (r ? end(ok, r) : step(1));
            }
          }
        }
      }, sg);
    } catch {}
    step();
  });
}

export const MAX_SNOOZE_HORIZON_MS = 365 * 864e5;
export type ProtocolVerb =
  | 'decision.resolve' | 'decision.clarify' | 'decision.snooze' | 'decision.cancel'
  | 'wait.clear' | 'task.transition' | 'task.review' | 'task.snooze'
  | 'flywheel.triage' | 'flywheel.control' | 'cos.control' | 'cos.commitment.update';
export const PROTOCOL_VERBS = O.freeze(
  'decision.resolve decision.clarify decision.snooze decision.cancel wait.clear task.transition task.review task.snooze flywheel.triage flywheel.control cos.control cos.commitment.update'.split(' ') as ProtocolVerb[],
);
export const isProtocolVerb = (v: unknown): v is ProtocolVerb => PROTOCOL_VERBS.includes(v as ProtocolVerb);
const bare = (v: unknown) => asS(v).replace(/^node:/, '').trim();
export const isCanonicalTargetRef = (v: unknown): boolean => {
  const b = bare(v);
  return !!b && !/^view_overlay:|^state:.*:swarm\.brief\./.test(b);
};

export interface ProtocolVerbTransport extends CommandCommitTransport {
  read?: CommandAwaitTransport['read'];
}
export type ProtocolVerbBuilt =
  | { readonly ok: true; readonly changed?: boolean; readonly ops: readonly CommitOp[]; readonly preconditions?: readonly Precondition[] }
  | { readonly ok: false; readonly status: number; readonly code: string; readonly error: string };
export type ProtocolVerbBuilder = (req: DispatchProtocolVerbRequest, signal: AbortSignal) => ProtocolVerbBuilt | Promise<ProtocolVerbBuilt>;
export interface DispatchProtocolVerbRequest<P extends JsonObject = JsonObject> {
  readonly storeId: string;
  readonly target_ref: string;
  readonly verb: ProtocolVerb | string;
  readonly params?: P | undefined;
  readonly expected_rev: number;
  readonly door: CommandDoor;
  readonly tainted?: boolean | undefined;
  readonly confirmed?: boolean | undefined;
  readonly approval?: CommandApprovalInput | undefined;
  readonly approvedBy?: string | undefined;
  readonly actor?: string | undefined;
  readonly clientOpId?: string | undefined;
  readonly assignee?: string | undefined;
  readonly extraTags?: readonly string[] | undefined;
  readonly extraOps?: readonly CommitOp[] | undefined;
  readonly preconditions?: readonly Precondition[] | undefined;
  readonly ops?: readonly CommitOp[] | undefined;
  readonly node?: unknown;
  readonly nowMs?: number | undefined;
  readonly timeoutMs?: number | undefined;
  readonly buildCommit?: ProtocolVerbBuilder | undefined;
  readonly readNode?: ((id: string) => Promise<NodeRecord | null | undefined>) | undefined;
  readonly refresh?: ((targetRef: string, signal: AbortSignal) => Promise<NodeRecord | null | undefined>) | undefined;
}
export type ProtocolVerbResult =
  | { readonly ok: true; readonly clientOpId: string; readonly commit: TransportCommitResult; readonly commandId?: `cmd:${string}`; readonly approvalRef?: string }
  | { readonly ok: false; readonly status: number; readonly code: string; readonly message: string; readonly clientOpId: string; readonly commit: TransportCommitResult; readonly refreshedNode?: NodeRecord | null };

const VB = new Map<string, ProtocolVerbBuilder>(),
  CV = new Set<string>(PROTOCOL_VERBS.slice(8)),
  CR = /precondition|cas_conflict|409/i,
  EA = 'E_INVALID_ARGS';

export function registerProtocolVerbBuilder(verb: ProtocolVerb, fn: ProtocolVerbBuilder): () => void {
  VB.set(verb, fn);
  return () => { if (VB.get(verb) === fn) VB.delete(verb); };
}

export async function dispatchProtocolVerb<P extends JsonObject = JsonObject>(t: ProtocolVerbTransport, q: DispatchProtocolVerbRequest<P>, g: AbortSignal): Promise<ProtocolVerbResult> {
  if (g.aborted) throw abErr();
  const s = asS(q.storeId), v = asS(q.verb), tr = bare(q.target_ref), ev = q.expected_rev,
    pm = q.params ?? ({} as P), c = q.clientOpId !== U ? asS(q.clientOpId) : rid(), d = q.door, ow = d === 'one_way',
    no = (status: number, code: string, message = code, commit?: TransportCommitResult, refreshedNode?: NodeRecord | null): ProtocolVerbResult => ({
      ok: !1, status, code, message, clientOpId: c,
      commit: commit ?? { ok: !1, kind: status === 409 ? 'precondition' : status === 403 ? 'permission' : 'validation', code, message, sent: !1 },
      ...(refreshedNode !== U && { refreshedNode }),
    }),
    ref = async (id = tr): Promise<NodeRecord | null | undefined> => {
      try {
        if (q.refresh) return (await q.refresh(id, g)) ?? null;
        if (t.read) { const r = await t.read(s, { kind: 'node', id }, g); return r.kind === 'node' ? (r as { node?: NodeRecord | null }).node ?? null : null; }
      } catch (e) { if (g.aborted) throw e; }
      return U;
    },
    cf = async (m = tr, cm?: TransportCommitResult) => no(409, 'E_CAS_CONFLICT', m, cm, await ref());
  if (q.tainted) return no(403, 'E_TAINT_BLOCKED');
  if (!s || !isO(pm) || !isValidClientOpId(c) || !isProtocolVerb(v)) return no(400, EA);
  if (!isCanonicalTargetRef(tr)) return no(400, 'E_INVALID_TARGET', tr);
  if (!isPI(ev)) return no(400, 'E_INVALID_REV');
  if ((d !== 'two_way' && !ow) || (v === 'cos.control' && /^(?:approve_draft|cancel_run)$/.test(asS(pm['action'])) && !ow)) return no(400, 'E_DOOR_MISMATCH');
  if (ow && q.confirmed !== !0 && !q.approval) return no(403, 'E_CONFIRM_REQUIRED');
  let cm: TransportCommitResult, cid: `cmd:${string}` | undefined, ar: string | undefined;
  try {
    const bd = q.buildCommit ?? VB.get(v), ts = v === 'task.snooze';
    let ops = q.ops, pre = q.preconditions ?? [];
    if (!ops && bd) {
      const b = await bd({ ...q, target_ref: tr, params: pm, clientOpId: c, node: q.node ?? (t.read ? await ref() : U), readNode: ref }, g);
      if (!b.ok) return no(b.status, b.code, b.error, U, b.status === 409 ? await ref() : U);
      if (b.changed === !1) return { ok: !0, clientOpId: c, commit: { ok: !0, headSeq: 0 } };
      ops = b.ops; pre = [...pre, ...(b.preconditions ?? [])];
    }
    if (!ops && (ts || v === 'decision.snooze')) {
      const mx = (tI(q.nowMs) ?? Date.now()) + MAX_SNOOZE_HORIZON_MS, pt: Record<string, JsonValue> = {},
        da = pm['dismissed_at_ms'], dr = pm['dismissed_rev'];
      for (const k of ts ? ['snoozed_until_ms', 'deferred_until_ms'] : ['snoozed_until_ms']) {
        const x = pm[k];
        if (x === U) continue;
        if (x !== null && (!isPI(x) || x > mx)) return no(400, EA);
        pt[k] = x;
      }
      if (da !== U || dr !== U) {
        if (!ts || !((da === null && dr === null) || (isPI(da) && isPI(dr) && dr <= ev + 1))) return no(400, EA);
        pt['dismissed_at_ms'] = da; pt['dismissed_rev'] = dr;
      }
      if (!O.keys(pt).length) return no(400, EA);
      ops = [{ PatchNode: { id: tr, patch: pt } }];
    }
    if (!ops && !CV.has(v)) return no(400, 'E_NO_HANDLER', v);
    const pp: Precondition[] = [nv(tr, ev)];
    for (const p of ops ? pre : [...pre, nv(`cmd:${await sxOf(c)}`, 0)]) {
      const x = isO(p) ? (p as { NodeVersion?: { id: string; expected: number } }).NodeVersion : U;
      if (isO(x) && x.id === tr) { if (x.expected !== ev) return cf(); continue; }
      pp.push(p);
    }
    if (ops) cm = await t.commit({ storeId: s, clientOpId: c, preconditions: pp, ops }, g);
    else {
      const dc = await dispatchCommand(t, { ...q, storeId: s, op: v, params: pm, clientOpId: c, preconditions: pp }, g);
      cm = dc.commit; cid = dc.commandId; ar = dc.approvalRef;
    }
  } catch (e) {
    if (g.aborted) throw e;
    const st = e as { status?: number; code?: string; message?: string } | null;
    if (st?.status === 409 || CR.test(String(st?.code ?? ''))) return cf(st?.message || tr);
    throw e;
  }
  if (!cm.ok) return cm.kind === 'precondition' || CR.test(cm.code ?? '') ? cf(cm.message, cm)
    : no(cm.kind === 'permission' ? 403 : cm.kind === 'validation' ? 400 : 500, cm.code || cm.kind, cm.message, cm);
  return { ok: !0, clientOpId: c, commit: cm, ...(cid && { commandId: cid }), ...(ar && { approvalRef: ar }) };
}

export async function commitProtocolMove<M0 extends string = string, P extends JsonObject = JsonObject>(t: CommandCommitTransport, { storeId: s0, scopeId: r0, protocolRef: p0, moveKind: m0, role: r1, payload, expectedScopeStateVersion: ev, clientOpId }: CommitProtocolMoveRequest<M0, P>, g: AbortSignal): Promise<TransportCommitResult> {
  if (g.aborted) return { ok: !1, kind: 'network', message: 'Aborted', sent: !1 };
  const a = [s0, r0, p0, m0, r1].map(asS) as [string, string, string, string, string], [s, raw, pf, mk, rl] = a, c = clientOpId !== U ? asS(clientOpId) : rid();
  if (a.some((x) => !x) || !isO(payload) || !Number.isSafeInteger(ev) || ev < 0 || !isValidClientOpId(c))
    return { ok: !1, kind: 'validation', code: EA, message: 'bad', sent: !1 };
  const u = raw.replace(/^(?:ac_scope|ac_sstate):/, ''), m = `ac_move:${sl(c).slice(0, 96)}`, sc = raw.startsWith('ac_scope:') ? raw : `ac_scope:${u}`;
  return t.commit({
    storeId: s, clientOpId: c, preconditions: [nv(raw.startsWith('ac_sstate:') ? raw : `ac_sstate:${u}`, ev), nv(m, 0)],
    ops: [putN(m, ['ac.move', sc.slice(0, 73), `move:${mk.toLowerCase().slice(0, 64)}`, `role:${rl.toLowerCase().slice(0, 64)}`], { scope_id: raw, protocol_ref: pf, move_kind: mk, role: rl, payload, client_op_id: c }), { PutEdge: { src: m, dst: `node:${sc}`, kind: 'child_of' } }],
  }, g);
}
