// Lazy scoped frame.state('commit') validator, host confirm-intent builder & approval attacher (specs/packages.md FB-7).
import { sha256HexCanonicalJson } from '../core/commands';
import { type Capability, type CapabilityManifest, type ConfirmIntent, type DoorClass, canRead, canWrite } from '../core/doors';
import { type JsonObject } from '../core/drivable';
import type { CommitOp, Precondition } from '../core/idb';
import { isPlainObject as isO, isProtoKey as isPK } from '../core/mount';
import type { FrameCommandDoor, FrameCommitPolicy, FrameTrustRing } from '../core/transports/frame';
import type { SyncTransport } from '../core/transports/types';
import { cleanFrameText, varScope } from './frame_helpers';

export const DEFAULT_FRAME_COMMIT_OPS = 32, MAX_FRAME_COMMIT_OPS = 64, MAX_FRAME_INBOX_EMITS = 32;
export type FrameCommitErrorCode = 'E_CAP_DENIED' | 'E_CONFIRM_REQUIRED' | 'E_INVALID_ARGS' | 'E_OVERSIZE' | 'E_BUSY';
export interface FrameGatedAction {
  readonly kind: 'command' | 'move'; readonly opIndex: number; readonly nodeId: string; readonly op: string;
  readonly requestedDoor: FrameCommandDoor; readonly forcedOneWay: boolean; readonly params: JsonObject;
  readonly targetId?: string; readonly scopeNodeId?: string; readonly protocolRef?: string; readonly expiresAtMs?: number;
}
export interface FrameConfirmTarget { readonly id: string; readonly title?: string; readonly summary?: string; }
export type FrameCommitValidation =
  | { readonly ok: false; readonly code: FrameCommitErrorCode; readonly message: string }
  | { readonly ok: true; readonly ops: CommitOp[]; readonly preconditions: Precondition[]; readonly actions: readonly FrameGatedAction[]; readonly moves: readonly FrameGatedAction[] };

export interface FrameCommitHostContext {
  readonly payload: Record<string, unknown>;
  readonly storeId: string;
  readonly clientOpId: string;
  readonly frameId: string;
  readonly paneId: string | null;
  readonly signal: AbortSignal;
  readonly transport: SyncTransport | undefined;
  readonly getCapabilities: () => CapabilityManifest;
  readonly getPolicy: () => FrameCommitPolicy | undefined;
  readonly getApprovedBy: () => unknown;
  readonly getStoreUid: (storeId: string) => string | undefined;
  readonly resolveDoor?: (op: string, kind: 'command' | 'move', signal: AbortSignal) => FrameCommandDoor | undefined | Promise<FrameCommandDoor | undefined>;
  readonly resolveDispatcherDoor: (op: string) => DoorClass | undefined;
  readonly isConfirmBusy: () => boolean;
  readonly withConfirm: <T>(run: () => Promise<T>) => Promise<T>;
  readonly askConfirm: (intent: ConfirmIntent, signal: AbortSignal) => Promise<boolean>;
  readonly takeTwoWayToken: () => boolean;
  readonly recordOp: () => void;
}

export type FrameCommitRunResult =
  | { readonly aborted: true }
  | { readonly aborted?: false; readonly ok: false; readonly code: FrameCommitErrorCode | 'E_NOT_FOUND'; readonly message: string }
  | { readonly aborted?: false; readonly ok: true; readonly data: unknown };

let frz = Object.freeze, isA = Array.isArray, mkS = (s: string) => new Set(s.split(' ')), U: undefined,
  NO = mkS('PutNode PatchNode DeleteNode AddTags RemoveTags'),
  CORE_TBL = mkS('nodes node_tags node_tag_index store_meta op_dedupe _orm_tables edges events skills role_skills agent_skills windows panes models quota_buckets quota_samples blobs oop_widgets oop_layouts plugins skill_paths store_members policy ac.reclassify ac_reclassify ac.protocol ac_protocol'),
  RES_NS = mkS('local core imp impromptu state protocol protocols tool tools ui skill pkg packages policy ac system host default solo core-tools empty providers inbox channel cmd lease node edge blob human role status approval'),
  R1A_NS = mkS('store agent skills wc work_calculus'),
  RINGS = mkS('ring0 ring1a ring1b ring2 ring3a ring3b'),
  PROT_PFX = ['policy', 'ac.reclassify', 'ac.protocol', 'store_members'],
  APPR_PFX = ['approval', 'inbox'],
  APPR_TAGS = mkS('approval status:approved ac.approval mpa.vote approval_vote'),
  FORGED_APPR = ['approval', 'approval_ref', 'approved_by', 'approved_at_ms', 'confirmed'],
  FORGED_EXEC = ['claimed_by', 'fencing_token', 'started_at_ms', 'finished_at_ms', 'result', 'error', 'status'],
  GATED_OPS = mkS('endorse declassify approve approval_vote mpa_vote mpa.vote judge'),
  TGT_KEYS = ['target_id', 'targetId', 'target', 'node_id', 'nodeId', 'scope_id', 'scopeId', 'winner_id', 'candidate_id', 'id'],
  CDR: Readonly<Record<FrameCommandDoor, number>> = { read: 0, two_way: 1, one_way: 2 },
  CTRL = /[\x00-\x1f\x7f]/,
  hasOwn = Object.hasOwn,
  isS = (v: unknown): v is string => typeof v === 'string',
  isSeq = (v: unknown): v is number => Number.isSafeInteger(v) && (v as number) >= 0,
  okSc = (s: unknown): s is string => isS(s) && !!s && !isPK(s),
  okId = (s: unknown, sc = false): s is string => isS(s) && (sc ? /^[\w.:-]{1,128}$/ : /^[\w.-]{1,128}$/).test(s) && !s.split(/[:.]/).some(isPK),
  isCD = (v: unknown): v is FrameCommandDoor => isS(v) && hasOwn(CDR, v),
  isWild = (s: string): boolean => s === '*' || s.endsWith(':*'),
  okCapSc = (s: string): boolean => {
    if (s === '*') return true;
    let b = s.endsWith(':*') ? s.slice(0, -2) : s;
    return /^[\w.:-]{1,96}$/.test(b) && b.split(/[:.]/).every((x) => !!x && !isPK(x));
  },
  isResTbl = (t: string): boolean => { let l = t.trim().toLowerCase(); return CORE_TBL.has(l) || l.startsWith('sqlite_'); },
  hasPfx = (s: string, ps: readonly string[]): boolean => ps.some((p) => s === p || s.startsWith(p + ':')),
  protId = (id: string): FrameCommitErrorCode | '' => { let l = id.toLowerCase(); return hasPfx(l, APPR_PFX) ? 'E_CONFIRM_REQUIRED' : hasPfx(l, PROT_PFX) ? 'E_CAP_DENIED' : ''; },
  protTag = (t: string): FrameCommitErrorCode | '' => {
    let l = t.toLowerCase();
    return APPR_TAGS.has(l) || l.startsWith('approval:') || l.startsWith('ac.approval:') ? 'E_CONFIRM_REQUIRED' : hasPfx(l, PROT_PFX) ? 'E_CAP_DENIED' : '';
  },
  cleanStr = (v: unknown): v is string => isS(v) && !!v && v === v.trim() && !CTRL.test(v),
  okNs = (ns: string, r: FrameTrustRing): boolean => {
    if (!/^[a-z][a-z0-9_]{0,31}$/.test(ns) || isPK(ns) || isResTbl(ns)) return false;
    let chk = (set: Set<string>): boolean => { for (let x of set) if (ns === x || ns.startsWith(x + '_') || x.startsWith(ns + '_')) return false; return true; };
    return chk(RES_NS) && (r === 'ring1a' || chk(R1A_NS));
  },
  okUiWr = (ns: string, s: string, fp: boolean): boolean =>
    okCapSc(s) && (fp || !isWild(s)) && (s === ns || s.startsWith(ns + ':') || s === 'ac.move:' + ns
      || (s.startsWith(`agent_command:${ns}.`) && s.length > ns.length + 15 && !s.includes('*'))
      || (fp && s === `agent_command:${ns}:*`)),
  hasNsCap = (caps: readonly string[], b: string, sc: string, ns: string, fp: boolean): boolean =>
    caps.some((c) => c === b || (!!ns && c === `${b}:${ns}`) || c === `${b}:${sc}`
      || (fp && c.startsWith(`${b}:`) && c.endsWith(':*') && sc.startsWith(c.slice(b.length + 1, -1)))),
  matchSc = (list: readonly string[], tgt: string, ns: string, fp: boolean, sub = false): boolean =>
    list.some((w) => w === tgt || (sub && !isWild(w) && w.includes(':') && tgt.startsWith(w + ':'))
      || (fp && w.endsWith(':*') && tgt.startsWith(w.slice(0, -1))) || (fp && sub && !!ns && w === ns && tgt.startsWith(ns + ':'))),
  ownTag = (t: string, ns: string): boolean => t === ns || t.startsWith(ns + ':') || t.startsWith(ns + '.'),
  okInboxNs = (s: string): boolean => /^[A-Za-z0-9][\w.-]{0,63}$/.test(s) && !s.endsWith('.') && !s.includes('..') && s !== 'inbox' && s !== 'channel',
  okInbox = (s: string, ns: string): boolean => {
    let p = `inbox:${ns}:`;
    return s.startsWith(p) && /^[A-Za-z0-9][\w.-]{0,127}$/.test(s.slice(p.length));
  },
  okEmitPat = (raw: string, ns: string): boolean => {
    let p = raw.trim();
    if (!p || p !== raw || p === '*' || p.startsWith('node:') || CTRL.test(p)) return false;
    if (!(p === ns || p.startsWith(ns + '.') || p.startsWith(`inbox:${ns}:`))) return false;
    if (p.endsWith('.*')) return okInboxNs(p.slice(0, -2));
    if (p.startsWith('inbox:')) return p === `inbox:${ns}:*` || okInbox(p, ns);
    return !p.includes('*');
  },
  matchEmit = (v: string, p: string, ns: string): boolean =>
    p.endsWith('.*') ? v.startsWith(p.slice(0, -1)) && v.length >= p.length : p === `inbox:${ns}:*` ? okInbox(v, ns) : v === p,
  isGatedName = (name: string): boolean => {
    let l = name.toLowerCase(), tail = l.slice(l.lastIndexOf('.') + 1);
    return GATED_OPS.has(l) || GATED_OPS.has(tail);
  },
  hasAnyKey = (o: Record<string, unknown>, ks: readonly string[]): boolean => ks.some((k) => hasOwn(o, k) && o[k] !== U),
  bad = (code: FrameCommitErrorCode, message: string): { readonly ok: false; readonly code: FrameCommitErrorCode; readonly message: string } => ({ ok: false, code, message });

export const isFrameFirstPartyRing = (r?: FrameTrustRing): boolean => r === 'ring1a' || r === 'ring1b';
export const isFrameReadOnlyRing = (r?: FrameTrustRing): boolean => r === 'ring0' || r === 'ring3b';
export const toFrameCommandDoor = (d?: DoorClass): FrameCommandDoor | undefined => d === 'read' ? 'read' : d === 'two-way' ? 'two_way' : d === 'one-way' ? 'one_way' : U;
export const resolveEffectiveCommandDoor = (a: Pick<FrameGatedAction, 'requestedDoor' | 'forcedOneWay'>, declared?: FrameCommandDoor): FrameCommandDoor =>
  a.forcedOneWay || !isCD(declared) ? 'one_way' : CDR[declared] >= CDR[a.requestedDoor] ? declared : a.requestedDoor;
export const normalizeHumanApprover = (raw: unknown): `human:${string}` | null => {
  let t = isS(raw) ? raw.trim() : '';
  return /^human:[\w.-]{1,128}$/.test(t) && !t.slice(6).split('.').some(isPK) ? t as `human:${string}` : null;
};
export const canonicalJsonString = (v: unknown): string =>
  v === null || typeof v !== 'object' ? JSON.stringify(v) ?? 'null'
    : isA(v) ? `[${v.map((x) => canonicalJsonString(x === U ? null : x)).join(',')}]`
    : `{${Object.keys(v).filter((k) => !isPK(k) && (v as Record<string, unknown>)[k] !== U).sort().map((k) => `${JSON.stringify(k)}:${canonicalJsonString((v as Record<string, unknown>)[k])}`).join(',')}}`;

export function extractFrameTargetId(params: JsonObject): string | undefined {
  for (let k of TGT_KEYS) {
    let v = params[k];
    if (!isS(v)) continue;
    let id = v.trim().replace(/^node:/, '');
    if (okId(id, true) && !id.startsWith('node:') && !protId(id)) return id;
  }
  return U;
}

export function validateFrameCommit(
  p: Record<string, unknown>, cp: CapabilityManifest, clientOpId: string, pol?: FrameCommitPolicy,
): FrameCommitValidation {
  if (pol && (!isO(pol) || !isS(pol.ring) || !RINGS.has(pol.ring) || isFrameReadOnlyRing(pol.ring))) return bad('E_CAP_DENIED', 'Frame ring is read-only');
  if (hasAnyKey(p, ['approval', 'approvalRef', 'approval_ref', 'approvedBy', 'approved_by', 'confirmed'])) return bad('E_CONFIRM_REQUIRED', 'Self-forged approval rejected');
  let rawOps = p.ops ?? [], rawPre = p.preconditions ?? [], sc = p.scope;
  if (!isA(rawOps) || !isA(rawPre) || (sc !== U && !okSc(sc))) return bad('E_INVALID_ARGS', 'Invalid commit payload');
  let maxOps = pol ? Math.min(MAX_FRAME_COMMIT_OPS, Math.max(1, isSeq(pol.maxOps) && pol.maxOps > 0 ? pol.maxOps : DEFAULT_FRAME_COMMIT_OPS)) : MAX_FRAME_COMMIT_OPS;
  if (rawOps.length > maxOps || rawPre.length > MAX_FRAME_COMMIT_OPS) return bad('E_OVERSIZE', 'Commit batch exceeds limit');
  let fp = isFrameFirstPartyRing(pol?.ring), ns = pol?.namespace ?? '', caps = cp.capabilities as readonly string[],
    rawWr = cp.writes ?? [], rawRd = cp.reads ?? [], wr: string[] = [], rd: string[] = [];
  if (pol) {
    if (cp.tainted || !isS(ns) || !okNs(ns, pol.ring)) return bad('E_CAP_DENIED', 'Invalid or tainted frame policy');
    if (!rawOps.length) return bad('E_INVALID_ARGS', 'Empty commit batch');
    for (let w of rawWr) {
      if (!fp && isWild(w)) return bad('E_CAP_DENIED', `Wildcard write scope denied: ${w}`);
      if (w.startsWith('local:')) continue;
      if (!okUiWr(ns, w, fp)) return bad('E_CAP_DENIED', `Write scope escapes namespace: ${w}`);
      wr.push(w);
    }
    for (let r of rawRd) if (okCapSc(r) && (fp || !isWild(r))) rd.push(r);
  } else {
    if (cp.tainted) return bad('E_CAP_DENIED', 'Tainted frame cannot commit');
    for (let w of rawWr) if (isWild(w) && !w.startsWith('local:')) return bad('E_CAP_DENIED', `Wildcard write scope denied: ${w}`);
    wr = rawWr.filter((w) => !isWild(w));
  }
  let parsed: [string, Record<string, unknown>][] = [];
  for (let o of rawOps) {
    if (!varScope(o, false)) return bad('E_INVALID_ARGS', 'Invalid commit op');
    let k = Object.keys(o as Record<string, unknown>)[0]!, v = (o as Record<string, Record<string, unknown>>)[k]!;
    if (hasAnyKey(v, ['owner', 'actor'])) return bad('E_CAP_DENIED', 'Frame cannot set op owner or actor');
    parsed.push([k, v]);
  }
  let outOps: CommitOp[] = new Array(parsed.length), actions: FrameGatedAction[] = [], moves: FrameGatedAction[] = [],
    cmdIds = new Set<string>(), mvScopes = new Map<string, string>(), legSs: string[] = sc !== U ? [sc] : [],
    emitList: readonly string[] | null = null, inboxN = 0,
    canWr = (tgt: string, sub = false): boolean => pol ? hasNsCap(caps, 'state.write', tgt, ns, fp) && matchSc(wr, tgt, ns, fp, sub) : canWrite(tgt, cp) && wr.includes(tgt);
  // Pass 1: validate nodes so paired command/move edges and preconditions work regardless of op order.
  for (let i = 0; i < parsed.length; i++) {
    let [k, v] = parsed[i]!;
    if (!NO.has(k)) continue;
    let id = v.id, tags = v.tags;
    if (id !== U && (!cleanStr(id) || id.startsWith('node:'))) return bad('E_INVALID_ARGS', 'Invalid node id');
    if (id === U && (pol || k !== 'PutNode')) return bad('E_CAP_DENIED', 'Explicit node id required');
    if (isS(id)) { let pe = protId(id); if (pe) return bad(pe, `Protected node denied: ${id}`); }
    let tArr: string[] = [];
    if (k === 'PutNode' || k === 'AddTags' || k === 'RemoveTags') {
      if (tags !== U && (!isA(tags) || !tags.every(cleanStr))) return bad('E_INVALID_ARGS', 'Invalid node tags');
      tArr = (tags as string[] | undefined) ?? [];
      for (let t of tArr) { let pe = protTag(t); if (pe) return bad(pe, `Protected tag denied: ${t}`); }
    }
    let tLow = tArr.map((t) => t.toLowerCase()),
      isCmd = (isS(id) && id.startsWith('cmd:')) || tLow.includes('agent_command'),
      isMv = (isS(id) && id.startsWith('ac_move:')) || tLow.includes('ac.move');
    if (k !== 'PutNode') {
      if (isCmd || isMv) return bad('E_CAP_DENIED', 'Cannot mutate command or move node');
      if (k === 'PatchNode' && !isO(v.patch)) return bad('E_INVALID_ARGS', 'Invalid patch');
    } else if (isCmd) {
      if (isMv || !isS(id) || !/^cmd:[\w.-]{1,96}$/.test(id) || id.slice(4).split('.').some(isPK) || cmdIds.has(id)) return bad('E_INVALID_ARGS', 'Invalid command node id');
      if (!tArr.includes('agent_command') || !tArr.includes('status:queued')) return bad('E_INVALID_ARGS', 'Command requires agent_command and status:queued tags');
      for (let t of tArr) {
        if (t === 'agent_command' || t === 'status:queued') continue;
        if (t.toLowerCase().startsWith('status:') || (pol && !ownTag(t, ns))) return bad('E_CAP_DENIED', `Command tag denied: ${t}`);
      }
      let b = v.body;
      if (!isO(b)) return bad('E_INVALID_ARGS', 'Invalid command body');
      if (hasAnyKey(b, FORGED_APPR)) return bad('E_CONFIRM_REQUIRED', 'Self-forged command approval rejected');
      if (hasAnyKey(b, FORGED_EXEC)) return bad('E_CAP_DENIED', 'Command execution state denied');
      let op = b.op, dr = b.door, pr = b.params, exp = b.expires_at_ms, to = b.timeout_ms, co = b.client_op_id;
      if (!cleanStr(op) || !okCapSc(op) || op.includes('*') || !isCD(dr) || !isO(pr)) return bad('E_INVALID_ARGS', 'Invalid command fields');
      if ((exp !== U && !Number.isSafeInteger(exp)) || (to !== U && (!Number.isSafeInteger(to) || (to as number) < 1 || (to as number) > 6e5)) || (co !== U && !okId(co, true))) return bad('E_INVALID_ARGS', 'Invalid command timing or id');
      if (pol && (!op.startsWith(ns + '.') || op.length <= ns.length + 1)) return bad('E_CAP_DENIED', `Command outside namespace: ${op}`);
      let reqSc = `agent_command:${op}`,
        okW = pol ? hasNsCap(caps, 'state.write', reqSc, ns, fp) && (wr.includes(reqSc) || (fp && wr.includes(`agent_command:${ns}:*`))) : canWr(reqSc);
      if (!okW) return bad('E_CAP_DENIED', `Command scope denied: ${reqSc}`);
      cmdIds.add(id);
      let tid = extractFrameTargetId(pr as JsonObject),
        sb: JsonObject = { op, door: dr, params: pr as JsonObject, client_op_id: (co as string | undefined) ?? clientOpId, ...(exp !== U && { expires_at_ms: exp as number }), ...(to !== U && { timeout_ms: to as number }) };
      outOps[i] = { PutNode: { id, tags: [...new Set(tArr)], body: sb } };
      actions.push({ kind: 'command', opIndex: i, nodeId: id, op, requestedDoor: dr, forcedOneWay: isGatedName(op), params: pr as JsonObject, ...(tid && { targetId: tid }), ...(exp !== U && { expiresAtMs: exp as number }) });
      continue;
    } else if (isMv) {
      if (!pol || !pol.protocolRefs?.length) return bad('E_CAP_DENIED', 'Protocol move requires declared protocolRefs');
      if (!isS(id) || !/^ac_move:[\w.-]{1,96}$/.test(id) || id.slice(8).split('.').some(isPK) || mvScopes.has(id) || !tArr.includes('ac.move')) return bad('E_INVALID_ARGS', 'Invalid move node');
      let b = v.body;
      if (!isO(b)) return bad('E_INVALID_ARGS', 'Invalid move body');
      if (hasAnyKey(b, FORGED_APPR)) return bad('E_CONFIRM_REQUIRED', 'Self-forged move approval rejected');
      let sid = b.scope_id, pf = b.protocol_ref, mk = b.move_kind, rl = b.role, pl = b.payload, dr = b.door ?? 'two_way', co = b.client_op_id;
      if (!cleanStr(sid) || !cleanStr(pf) || !cleanStr(mk) || !cleanStr(rl) || !isO(pl) || !isCD(dr) || (co !== U && !okId(co, true))) return bad('E_INVALID_ARGS', 'Invalid move fields');
      let u = sid.replace(/^(?:ac_scope|ac_sstate):/, ''), base = pf.split('@')[0]!;
      if (!okId(u, true)) return bad('E_INVALID_ARGS', 'Invalid move scope_id');
      if (!(base === ns || base.startsWith(ns + '.')) || !pol.protocolRefs.includes(pf)) return bad('E_CAP_DENIED', `Protocol ref denied: ${pf}`);
      if (!canWr(`ac.move:${ns}`)) return bad('E_CAP_DENIED', `Move scope denied: ac.move:${ns}`);
      let sn = `ac_scope:${u}`, scTag = sn.slice(0, 73), mkTag = `move:${mk.toLowerCase().slice(0, 64)}`, rlTag = `role:${rl.toLowerCase().slice(0, 64)}`;
      for (let t of tArr) if (t !== 'ac.move' && t !== scTag && t !== mkTag && t !== rlTag && !ownTag(t, ns)) return bad('E_CAP_DENIED', `Move tag denied: ${t}`);
      let forced = isGatedName(mk) || rl.toLowerCase() === 'judge' || !!pol.gatedMoves?.includes(mk),
        act: FrameGatedAction = { kind: 'move', opIndex: i, nodeId: id, op: mk, requestedDoor: dr, forcedOneWay: forced, params: pl as JsonObject, targetId: sn, scopeNodeId: sn, protocolRef: pf };
      mvScopes.set(id, sn);
      outOps[i] = { PutNode: { id, tags: [...new Set(tArr)], body: { scope_id: sid, protocol_ref: pf, move_kind: mk, role: rl, payload: pl as JsonObject, client_op_id: (co as string | undefined) ?? clientOpId } } };
      actions.push(act); moves.push(act);
      continue;
    } else if (!isO(v.body)) return bad('E_INVALID_ARGS', 'Invalid node body');
    if (pol) {
      let nid = id as string;
      if (!nid.startsWith(ns + ':') || nid.length <= ns.length + 1 || !canWr(nid, true)) return bad('E_CAP_DENIED', `Node scope denied: ${nid}`);
      for (let t of tArr) if (!ownTag(t, ns)) return bad('E_CAP_DENIED', `Tag outside namespace: ${t}`);
    } else legSs.push('nodes');
    outOps[i] = rawOps[i] as CommitOp;
  }
  // Pass 2: edges, events, and tables.
  for (let i = 0; i < parsed.length; i++) {
    let [k, v] = parsed[i]!;
    if (NO.has(k)) continue;
    if (k === 'PutEdge' || k === 'DeleteEdge') {
      let src = v.src, dst = v.dst, ek = v.kind;
      if (!cleanStr(src) || src.startsWith('node:') || !cleanStr(dst) || !/^(?:agent|role|human|node):.+/.test(dst) || (ek !== U && !cleanStr(ek))) return bad('E_INVALID_ARGS', 'Invalid edge');
      if (isS(ek)) { let el = ek.toLowerCase(); if (el === 'approves' || el === 'endorse' || el === 'declassify') return bad('E_CONFIRM_REQUIRED', `Edge kind denied: ${ek}`); }
      let sp = protId(src), dn = dst.startsWith('node:') ? dst.slice(5) : '', dp = dn ? protId(dn) : '';
      if (dn.startsWith('node:')) return bad('E_INVALID_ARGS', 'Invalid edge dst');
      if (sp || dp) return bad((sp || dp) as FrameCommitErrorCode, 'Protected edge endpoint denied');
      if (k === 'PutEdge' && cmdIds.has(src) && ek === 'assigned_to' && /^(?:agent|role|human):.+/.test(dst)) { outOps[i] = rawOps[i] as CommitOp; continue; }
      if (k === 'PutEdge' && mvScopes.has(src) && ek === 'child_of' && dst === `node:${mvScopes.get(src)}`) { outOps[i] = rawOps[i] as CommitOp; continue; }
      if (pol) {
        if (!isS(ek) || !src.startsWith(ns + ':') || src.length <= ns.length + 1 || (dn && (!dn.startsWith(ns + ':') || dn.length <= ns.length + 1))) return bad('E_CAP_DENIED', 'Edge outside namespace');
        if (!canWr(`${ns}:edge:${ek}`) && !canWr(`${ns}:${ek}`)) return bad('E_CAP_DENIED', `Edge scope denied: ${ek}`);
      } else legSs.push('edges');
    } else if (k === 'EmitEvent') {
      let ek = v.kind, tg = v.target;
      if (!cleanStr(ek) || !cleanStr(tg) || ek.includes('*') || tg.includes('*') || ek.startsWith('node:') || tg.startsWith('node:')) return bad('E_CAP_DENIED', 'Invalid emit kind or target');
      if (pol) {
        if (!emitList) {
          let al = pol.emitAllow;
          if (!isA(al) || !al.length || !al.every((x) => isS(x) && okEmitPat(x, ns))) return bad('E_CAP_DENIED', 'Emit scope denied');
          emitList = al;
        }
        let okK = ek === ns || (ek.startsWith(ns + '.') && ek.length > ns.length + 1),
          isIb = tg.startsWith('inbox:'),
          okT = tg === ns || (tg.startsWith(ns + '.') && tg.length > ns.length + 1) || okInbox(tg, ns);
        if (!okK || !okT || !hasNsCap(caps, 'state.write', ek, ns, fp) || !emitList.some((x) => matchEmit(ek, x, ns)) || !emitList.some((x) => matchEmit(tg, x, ns))) return bad('E_CAP_DENIED', `Emit outside emit_allow: ${ek}`);
        if (isIb && ++inboxN > MAX_FRAME_INBOX_EMITS) return bad('E_CAP_DENIED', 'Inbox emit fan-out exceeds 32');
      } else {
        if (protId(ek) || protId(tg) || ek.startsWith('policy.') || tg.startsWith('policy.') || ek.startsWith('cmd_result:') || tg.startsWith('cmd_result:')) return bad('E_CAP_DENIED', 'Protected emit denied');
        legSs.push(ek);
      }
    } else {
      let tb = v.table;
      if (!cleanStr(tb)) return bad('E_INVALID_ARGS', 'Invalid table');
      if (isResTbl(tb)) return bad('E_CAP_DENIED', `Reserved table denied: ${tb}`);
      if (pol) {
        if (!tb.startsWith(ns + '_') || tb.length <= ns.length + 1 || (!canWr(`${ns}:${tb}`) && !canWr(`${ns}:table:${tb}`))) return bad('E_CAP_DENIED', `Table scope denied: ${tb}`);
      } else legSs.push(tb);
    }
    outOps[i] = rawOps[i] as CommitOp;
  }
  // Pass 3: preconditions.
  for (let o of rawPre) {
    let x = varScope(o, true);
    if (!x) return bad('E_INVALID_ARGS', 'Invalid precondition');
    let k = Object.keys(o as Record<string, unknown>)[0]!, v = (o as Record<string, Record<string, unknown>>)[k]!;
    if (k === 'NodeVersion') {
      let id = v.id, ex = v.expected;
      if (!cleanStr(id) || id.startsWith('node:') || !isSeq(ex)) return bad('E_INVALID_ARGS', 'Invalid NodeVersion');
      if (protId(id)) return bad('E_CAP_DENIED', `Protected precondition denied: ${id}`);
      if (ex === 0 && (cmdIds.has(id) || mvScopes.has(id))) continue;
      if (pol) {
        let rs = id.startsWith('ac_sstate:') ? 'ac.scope_state' : id.startsWith('ac_scope:') ? 'ac.scope' : id.startsWith('ac_move:') ? 'ac.move' : id.startsWith(ns + ':') ? id : '';
        if (!rs || !hasNsCap(caps, 'state.read', rs, rs === id ? ns : '', fp) || !matchSc(rd, rs, ns, fp, rs === id)) return bad('E_CAP_DENIED', `Precondition read denied: ${id}`);
        continue;
      }
    } else if (k === 'TableVersion') {
      if (isResTbl(x)) return bad('E_CAP_DENIED', `Reserved precondition table: ${x}`);
      if (pol) {
        let own = x.startsWith(ns + '_') && x.length > ns.length + 1,
          ok = (hasNsCap(caps, 'state.read', x, own ? ns : '', fp) && matchSc(rd, x, ns, fp))
            || (own && [`${ns}:${x}`, `${ns}:table:${x}`].some((s) => hasNsCap(caps, 'state.read', s, ns, fp) && matchSc(rd, s, ns, fp)));
        if (!ok) return bad('E_CAP_DENIED', `Precondition read denied: ${x}`);
        continue;
      }
    } else if (k === 'EdgeExists') {
      let src = v.src, dst = v.dst;
      if (!cleanStr(src) || src.startsWith('node:') || !cleanStr(dst)) return bad('E_INVALID_ARGS', 'Invalid EdgeExists');
      let dn = dst.startsWith('node:') ? dst.slice(5) : '';
      if (dn.startsWith('node:')) return bad('E_INVALID_ARGS', 'Invalid EdgeExists dst');
      if (protId(src) || (dn && protId(dn))) return bad('E_CAP_DENIED', 'Protected precondition edge');
      if (pol) {
        if (!src.startsWith(ns + ':') || !['edges', `${ns}:edges`].some((s) => hasNsCap(caps, 'state.read', s, ns, fp) && matchSc(rd, s, ns, fp))) return bad('E_CAP_DENIED', 'Precondition edge denied');
        continue;
      }
    }
    if (!canRead(x, cp)) return bad('E_CAP_DENIED', `Precondition read denied: ${x}`);
  }
  if (!pol && ((!legSs.length && !cmdIds.size) || legSs.some((x) => !canWr(x)))) return bad('E_CAP_DENIED', 'Write scope denied');
  return { ok: true, ops: outOps, preconditions: rawPre as Precondition[], actions, moves };
}

export async function buildFrameConfirmIntent(o: {
  readonly action: FrameGatedAction; readonly storeId: string; readonly storeUid?: string;
  readonly policy?: FrameCommitPolicy; readonly frameId: string; readonly paneId: string | null;
  readonly target?: FrameConfirmTarget;
}): Promise<{ readonly intent: ConfirmIntent; readonly paramsSha256: string; readonly canonicalParams: string }> {
  let { action: a, storeId, storeUid, policy: pol, frameId, paneId, target } = o,
    ns = pol?.namespace ?? 'unscoped', ring = pol?.ring ?? 'ring2', pkg = cleanFrameText(pol?.packageName || ns, 64) || ns,
    canonicalParams = canonicalJsonString(a.params), paramsSha256 = await sha256HexCanonicalJson(a.params),
    preview = canonicalParams.length > 240 ? canonicalParams.slice(0, 239) + '…' : canonicalParams,
    st = storeUid ? `${storeId} (${storeUid})` : storeId,
    tTitle = target?.title ? cleanFrameText(target.title, 120) : '',
    tSum = target?.summary ? cleanFrameText(target.summary, 200) : '',
    tLbl = target ? (tTitle ? `${target.id} — ${tTitle}` : target.id) : `${ns} (${storeId})`,
    cap: Capability = pol ? `state.write:${ns}` : 'state.write',
    intent: ConfirmIntent = frz({
      commandId: a.op,
      title: `Confirm one-way ${a.kind}: ${a.op}`,
      summary: `Package ${pkg} (${ring}) requests a one_way ${a.kind} in ${st}.${tSum ? ` Target: ${tSum}` : ''}`,
      target: tLbl,
      actionLabel: 'Confirm',
      tone: 'danger',
      capabilities: frz([cap]),
      details: frz([
        frz({ key: 'Package', value: pkg }),
        frz({ key: 'Namespace', value: ns }),
        frz({ key: 'Trust ring', value: ring }),
        frz({ key: 'Door', value: 'one_way' }),
        frz({ key: 'Store', value: st }),
        frz({ key: 'params_sha256', value: paramsSha256 }),
        frz({ key: 'Params (canonical)', value: preview }),
      ]),
      caller: frz({ source: 'frame', actorLabel: `${pkg} · ${ring}`, paneId: paneId ?? frameId, tainted: false }),
    });
  return { intent, paramsSha256, canonicalParams };
}

export function attachHostFrameApproval(
  ops: readonly CommitOp[], preconditions: readonly Precondition[], action: FrameGatedAction,
  approvedBy: `human:${string}`, paramsSha256: string, nowMs = Date.now(),
): { readonly ops: CommitOp[]; readonly preconditions: Precondition[]; readonly approvalRef: string } {
  if (action.kind !== 'command' || !action.nodeId.startsWith('cmd:')) throw new Error('command action required');
  let sx = action.nodeId.slice(4), approvalRef = `approval:${sx}`, at = Math.trunc(nowMs),
    exp = action.expiresAtMs ?? at + 3e5, cur = ops[action.opIndex] as { PutNode: { id: string; tags: readonly string[]; body: JsonObject } },
    apNode: CommitOp = { PutNode: { id: approvalRef, tags: ['approval', 'status:approved'], body: { command_id: action.nodeId, op: action.op, params_sha256: paramsSha256, approved_by: approvedBy, approved_at_ms: at, expires_at_ms: exp } } },
    cmdNode: CommitOp = { PutNode: { id: cur.PutNode.id, tags: cur.PutNode.tags, body: { ...cur.PutNode.body, door: 'one_way', expires_at_ms: exp, approval: { approval_ref: approvalRef, approved_by: approvedBy, approved_at_ms: at } } } },
    next = [...ops];
  next.splice(action.opIndex, 1, apNode, cmdNode);
  return { ops: next, preconditions: [...preconditions, { NodeVersion: { id: approvalRef, expected: 0 } }], approvalRef };
}

export async function runFrameCommit(ctx: FrameCommitHostContext): Promise<FrameCommitRunResult> {
  let { payload: p, storeId: sid, clientOpId: cid, signal: sig, transport: tr } = ctx;
  if (sig.aborted) return { aborted: true };
  let pol = ctx.getPolicy(), vr = validateFrameCommit(p, ctx.getCapabilities(), cid, pol);
  if (!vr.ok) return vr;
  if (!tr) return { ok: false, code: 'E_NOT_FOUND', message: 'E_NOT_FOUND' };
  let { ops, preconditions: pre, actions, moves } = vr, dd = pol?.declaredDoors, oneWay: FrameGatedAction | undefined;
  for (let a of actions) {
    let dec: FrameCommandDoor | undefined;
    if (ctx.resolveDoor) {
      try { dec = await ctx.resolveDoor(a.op, a.kind, sig); } catch { dec = U; }
      if (sig.aborted) return { aborted: true };
    }
    if (dec === U && dd && hasOwn(dd, a.op)) dec = dd[a.op];
    if (dec === U && a.kind === 'command') dec = toFrameCommandDoor(ctx.resolveDispatcherDoor(a.op));
    let eff = resolveEffectiveCommandDoor(a, dec);
    if (a.kind === 'command' && eff !== a.requestedDoor) {
      let pn = ops[a.opIndex] as { PutNode: { id: string; tags: readonly string[]; body: JsonObject } };
      ops[a.opIndex] = { PutNode: { ...pn.PutNode, body: { ...pn.PutNode.body, door: eff } } };
    }
    if (eff === 'one_way') {
      if (oneWay) return bad('E_CONFIRM_REQUIRED', 'At most one one_way action per commit');
      oneWay = a;
    }
  }
  let rdN = async (nid: string): Promise<Record<string, unknown> | undefined> => {
      let r = await tr.read(sid, { kind: 'node', id: nid }, sig), n = isO(r) ? r.node : U;
      return isO(n) && !n.deleted && isO(n.body) ? n : U;
    },
    cached = new Map<string, Record<string, unknown>>(),
    chkMoves = async (): Promise<FrameCommitRunResult | null> => {
      for (let mv of moves) {
        let n = await rdN(mv.scopeNodeId!).catch(() => U);
        if (sig.aborted) return { aborted: true };
        if (!n || (n.body as Record<string, unknown>).protocol_ref !== mv.protocolRef) return bad('E_CAP_DENIED', 'Scope protocol_ref mismatch');
        cached.set(mv.scopeNodeId!, n);
      }
      return null;
    },
    getBy = (): `human:${string}` | null => normalizeHumanApprover(ctx.getApprovedBy());
  if (oneWay) {
    let ow = oneWay;
    if (ow.kind === 'command' && !getBy()) return bad('E_CONFIRM_REQUIRED', 'Host human:* approver required');
    if (ctx.isConfirmBusy()) return bad('E_BUSY', 'Confirmation already active');
    let err = await ctx.withConfirm(async (): Promise<FrameCommitRunResult | null> => {
      let me = await chkMoves();
      if (me) return me;
      let tgt: FrameConfirmTarget | undefined;
      if (ow.targetId) {
        let n = cached.get(ow.targetId) ?? await rdN(ow.targetId).catch(() => U), b = n?.body as Record<string, unknown> | undefined,
          ti = isS(b?.title) ? b.title : isS(b?.name) ? b.name : U, su = isS(b?.summary) ? b.summary : isS(b?.description) ? b.description : U;
        tgt = { id: ow.targetId, ...(ti && { title: ti }), ...(su && { summary: su }) };
      }
      if (sig.aborted) return { aborted: true };
      let uid = ctx.getStoreUid(sid),
        { intent, paramsSha256 } = await buildFrameConfirmIntent({ action: ow, storeId: sid, ...(uid && { storeUid: uid }), ...(pol && { policy: pol }), frameId: ctx.frameId, paneId: ctx.paneId, ...(tgt && { target: tgt }) }),
        ok = false;
      try { ok = await ctx.askConfirm(intent, sig); } catch { ok = false; }
      if (sig.aborted) return { aborted: true };
      if (!ok) return bad('E_CONFIRM_REQUIRED', 'Host confirmation required');
      let rv = validateFrameCommit(p, ctx.getCapabilities(), cid, ctx.getPolicy());
      if (!rv.ok) return rv;
      if (ow.kind === 'command') {
        let by2 = getBy();
        if (!by2) return bad('E_CONFIRM_REQUIRED', 'Host human:* approver required');
        let at = attachHostFrameApproval(ops, pre, ow, by2, paramsSha256);
        ops = at.ops; pre = at.preconditions;
      }
      return null;
    });
    if (err) return err;
    if (sig.aborted) return { aborted: true };
  } else {
    if (pol && !isFrameFirstPartyRing(pol.ring) && !ctx.takeTwoWayToken()) return bad('E_BUSY', 'Commit rate limit exceeded');
    let me = await chkMoves();
    if (me) return me;
    if (ctx.getCapabilities().tainted || isFrameReadOnlyRing(ctx.getPolicy()?.ring)) return bad('E_CAP_DENIED', 'Frame ring or taint is read-only');
  }
  ctx.recordOp();
  return { ok: true, data: await tr.commit({ storeId: sid, clientOpId: cid, ops, preconditions: pre }, sig) };
}
