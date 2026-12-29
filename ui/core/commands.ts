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
    const n = Date.now(), c0 = sl(c);
    if (MT.size > 256) MT.clear();
    MT.set(mk, mv = [n, tI(q.expiresAtMs) ?? n + ttl, c0.length <= 96 ? c0 : await sha256HexCanonicalJson(c).catch(() => c0.slice(0, 96))]);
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
  return { commandId: id, clientOpId: c, commit: await t.commit({ storeId: s, clientOpId: c, preconditions: q.preconditions ?? [{ NodeVersion: { id, expected: 0 } }], ops }, g), ...(ar && { approvalRef: ar }) };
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
      dt = setTimeout(() => end(no, O.assign(new Error(id), { status: 504, code: 'E_COMMAND_TIMEOUT' })), M.max(1, dl - Date.now())),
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

export async function commitProtocolMove<M0 extends string = string, P extends JsonObject = JsonObject>(t: CommandCommitTransport, { storeId: s0, scopeId: r0, protocolRef: p0, moveKind: m0, role: r1, payload, expectedScopeStateVersion: ev, clientOpId }: CommitProtocolMoveRequest<M0, P>, g: AbortSignal): Promise<TransportCommitResult> {
  if (g.aborted) return { ok: !1, kind: 'network', message: 'Aborted', sent: !1 };
  const a = [s0, r0, p0, m0, r1].map(asS) as [string, string, string, string, string], [s, raw, pf, mk, rl] = a, c = clientOpId !== U ? asS(clientOpId) : rid();
  if (a.some((x) => !x) || !isO(payload) || !Number.isSafeInteger(ev) || ev < 0 || !isValidClientOpId(c))
    return { ok: !1, kind: 'validation', code: 'E_INVALID_ARGS', message: 'bad', sent: !1 };
  const u = raw.replace(/^(?:ac_scope|ac_sstate):/, ''), m = `ac_move:${sl(c).slice(0, 96)}`, sc = raw.startsWith('ac_scope:') ? raw : `ac_scope:${u}`;
  return t.commit({
    storeId: s, clientOpId: c, preconditions: [{ NodeVersion: { id: raw.startsWith('ac_sstate:') ? raw : `ac_sstate:${u}`, expected: ev } }, { NodeVersion: { id: m, expected: 0 } }],
    ops: [putN(m, ['ac.move', sc.slice(0, 73), `move:${mk.toLowerCase().slice(0, 64)}`, `role:${rl.toLowerCase().slice(0, 64)}`], { scope_id: raw, protocol_ref: pf, move_kind: mk, role: rl, payload, client_op_id: c }), { PutEdge: { src: m, dst: `node:${sc}`, kind: 'child_of' } }],
  }, g);
}
