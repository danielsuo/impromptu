// Canonical `{ v: 1, type }` FrameBridgeMsg envelope, port guard & SyncTransport (clients/web/SPEC.md, specs/blocks.md).

import type { JsonObject, JsonValue } from '../idb.js';
import type { InboundSyncEvent, OpProbeResult, ReadResultFor, SyncTransport, TransportCommitResult, TransportReadQuery } from './types.js';

export type EscapeFocusDir = 'prev' | 'next' | 'region';
/** Allowlisted trusted keyboard chords forwarded out of a sandboxed frame. */
export type FrameChord =
  | 'F6' | 'Shift+F6' | 'Escape' | 'Mod+Period' | 'Mod+Shift+p' | 'Mod+Shift+f' | 'Mod+p'
  | 'Mod+1' | 'Mod+2' | 'Mod+3' | 'Mod+4' | 'Mod+5' | 'Mod+6' | 'Mod+7' | 'Mod+8' | 'Mod+9'
  | (string & {});
export type FrameStateMethod = 'read' | 'commit' | 'local' | 'probeOp' | 'sub' | 'unsub' | 'patch';
export type FrameAvailabilityStatus = 'ready' | 'starting' | 'degraded' | 'unavailable' | 'disabled';
export type WidgetCapability =
  | 'widget.send' | 'widget.download' | `widget.state.read:${string}` | `widget.state.write:${string}` | `widget.presence:${string}`;
export type FramePresenceState = 'active' | 'idle' | 'typing' | 'away';
export interface FramePresenceCursor { readonly x: number; readonly y: number; readonly selection?: JsonValue; }
export interface FramePresencePayload { readonly scopeId: string; readonly widgetId?: string; readonly state: FramePresenceState; readonly cursor?: FramePresenceCursor; readonly deviceId: string; readonly seqEpoch: number; readonly ttlMs?: number; }
export interface FrameSendRequest { readonly scopeId: string; readonly text: string; readonly audience?: 'people' | 'agent'; readonly replyTo?: string; }
export interface FrameDownloadRequest { readonly filename: string; readonly mime: string; readonly bytesBase64?: string; readonly text?: string; }
export interface VerifiedFrameDownload { readonly filename: string; readonly mime: string; readonly bytes: Uint8Array; }
export interface FrameAvailability { readonly status: FrameAvailabilityStatus; readonly reason: string; readonly retry_at_ms?: number; readonly reload_pending: boolean; readonly host_message: string; readonly plugin_detail?: string; }
export interface FrameSelectionRef { readonly ref: string; readonly kind: string; readonly mime?: string; readonly label?: string; readonly range?: JsonValue; }
export interface FrameRpcError { readonly code: string; readonly message: string; }
/** Server-derived trust ring for a mounted `<imp-frame>` (never self-asserted by the guest). */
export type FrameTrustRing = 'ring0' | 'ring1a' | 'ring1b' | 'ring2' | 'ring3a' | 'ring3b';
/** Canonical command/move door slug matching `AgentCommandBody.door`. */
export type FrameCommandDoor = 'read' | 'two_way' | 'one_way';
/** Host-supplied namespace, ring & emit policy enforced on `frame.state('commit')` (specs/packages.md FB-7). */
export interface FrameCommitPolicy {
  readonly ring: FrameTrustRing; readonly namespace: string; readonly packageName?: string; readonly emitAllow?: readonly string[];
  readonly protocolRefs?: readonly string[]; readonly declaredDoors?: Readonly<Record<string, FrameCommandDoor>>; readonly gatedMoves?: readonly string[]; readonly maxOps?: number;
}
/** Private MessageChannel messages after the single nonced frame.hello handshake (zero frame.confirm). */
export type FrameBridgeMsg<TTheme = JsonObject, TTool = JsonObject> =
  | { readonly v: 1; readonly type: 'host.theme'; readonly theme: TTheme }
  | { readonly v: 1; readonly type: 'host.sync'; readonly event: InboundSyncEvent; readonly subId?: string }
  | { readonly v: 1; readonly type: 'host.params'; readonly params: JsonObject }
  | { readonly v: 1; readonly type: 'host.availability'; readonly availability: FrameAvailability }
  | { readonly v: 1; readonly type: 'host.chords'; readonly chords: readonly string[] }
  | { readonly v: 1; readonly type: 'host.tool_call'; readonly callId: string; readonly name: string; readonly args: Record<string, unknown> }
  | { readonly v: 1; readonly type: 'host.rpc_result'; readonly reqId: string; readonly ok: boolean; readonly data?: unknown; readonly error?: FrameRpcError }
  | { readonly v: 1; readonly type: 'frame.ready' } | { readonly v: 1; readonly type: 'frame.resize'; readonly height: number }
  | { readonly v: 1; readonly type: 'frame.tools'; readonly tools: readonly TTool[]; readonly state?: JsonObject; readonly reqId?: string }
  | { readonly v: 1; readonly type: 'frame.tool_result'; readonly callId: string; readonly ok: boolean; readonly value?: unknown; readonly error?: string }
  | { readonly v: 1; readonly type: 'frame.dispatch'; readonly reqId: string; readonly command: string; readonly args?: Record<string, unknown> }
  | { readonly v: 1; readonly type: 'frame.state'; readonly reqId: string; readonly method: FrameStateMethod; readonly payload: unknown }
  | { readonly v: 1; readonly type: 'frame.cancel'; readonly reqId: string }
  | { readonly v: 1; readonly type: 'frame.open'; readonly reqId: string; readonly intent: JsonObject }
  | { readonly v: 1; readonly type: 'frame.selection'; readonly selection: readonly FrameSelectionRef[]; readonly reqId?: string }
  | { readonly v: 1; readonly type: 'frame.send'; readonly reqId: string; readonly scopeId: string; readonly text: string; readonly audience?: 'people' | 'agent'; readonly replyTo?: string }
  | { readonly v: 1; readonly type: 'frame.download'; readonly reqId: string; readonly filename: string; readonly mime: string; readonly bytesBase64?: string; readonly text?: string }
  | { readonly v: 1; readonly type: 'frame.presence'; readonly reqId?: string; readonly scopeId: string; readonly widgetId?: string; readonly state: FramePresenceState; readonly cursor?: FramePresenceCursor; readonly deviceId: string; readonly seqEpoch: number; readonly ttlMs?: number }
  | { readonly v: 1; readonly type: 'frame.escape_focus'; readonly dir: EscapeFocusDir; readonly chord?: FrameChord; readonly nonce?: string }
  | { readonly v: 1; readonly type: 'frame.error'; readonly detail: string };
export interface FrameBridgeLike { send(msg: Record<string, unknown>): boolean; onMessage(fn: (msg: unknown) => void): () => void; }
export interface FramePortOptions {
  readonly maxBytes?: number; readonly ratePerSec?: number; readonly burst?: number;
  readonly allowJsonRpc?: boolean; readonly allowResizeNan?: boolean;
  readonly disconnectOnViolation?: boolean; readonly signal?: AbortSignal; readonly onViolation?: (reason: string) => void;
}
export interface FrameEndpoint { readonly closed: boolean; send(msg: Record<string, unknown>): string | null; close(): void; }
export interface FrameTransportOptions extends FramePortOptions { readonly maxPending?: number; readonly timeoutMs?: number; readonly commitTimeoutMs?: number; readonly maxHeight?: number; }
export interface FrameTransport extends SyncTransport {
  readonly closed: boolean; dispatch(command: string, args?: Record<string, unknown>, signal?: AbortSignal): Promise<JsonValue>;
  open(intent: JsonObject, signal?: AbortSignal): Promise<JsonValue>; setSelection(selection: readonly FrameSelectionRef[], signal?: AbortSignal): Promise<boolean>;
  patchState(scopeId: string, widgetId: string, expectedVersion: number, patch: JsonObject, signal?: AbortSignal): Promise<TransportCommitResult>;
  send(req: FrameSendRequest, signal?: AbortSignal): Promise<unknown>; download(req: FrameDownloadRequest, signal?: AbortSignal): Promise<boolean>;
  sendPresence(req: FramePresencePayload): boolean; resize(height: number): boolean; escapeFocus(dir: EscapeFocusDir): boolean;
  onTheme(fn: (theme: JsonObject) => void, signal?: AbortSignal): () => void; onParams(fn: (params: JsonObject) => void, signal?: AbortSignal): () => void;
  onAvailability(fn: (availability: FrameAvailability) => void, signal?: AbortSignal): () => void; close(): void;
}

export const FRAME_VERSION = 1, DEFAULT_FRAME_MAX_BYTES = 65_536, DEFAULT_FRAME_RATE = 60, DEFAULT_FRAME_BURST = 120;
let mkS = (s: string): ReadonlySet<string> => new Set(s.split(' ')),
  LOCAL = new WeakSet<Error>(), isA = Array.isArray, gSeq = 0, U: undefined,
  isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !isA(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isBadKey = (k: string): boolean => k === '__proto__' || k === 'prototype' || Object.hasOwn(Object.prototype, k),
  abErr = (): Error => new DOMException('Aborted', 'AbortError'),
  locErr = (m: string): Error => { let e = new Error(m); LOCAL.add(e); return e; },
  emsg = (e: unknown): string => e instanceof Error && e.message ? e.message.slice(0, 256) : 'Frame error',
  fan = <T>(s: Set<(v: T) => void>, v: T): void => { for (let fn of [...s]) try { fn(v); } catch { /* isolate */ } },
  okId = (s: unknown, sc = false): s is string => isS(s) && (sc ? /^[\w.:-]{1,128}$/ : /^[\w.-]{1,128}$/).test(s) && !s.split(/[:.]/).some(isBadKey),
  PERM = mkS('E_CAP_DENIED E_SCOPE_DENIED E_CONFIRM_REQUIRED E_TAINT_BLOCKED E_GESTURE_REQUIRED'),
  UNSENT = mkS('E_CAP_DENIED E_SCOPE_DENIED E_CONFIRM_REQUIRED E_TAINT_BLOCKED E_GESTURE_REQUIRED E_CANCELLED E_INVALID_ARGS E_OVERSIZE E_BUSY E_NOT_FOUND');
export const ESCAPE_FOCUS_DIRS = mkS('prev next region'), FRAME_CHORDS = mkS('F6 Shift+F6 Escape Mod+Period Mod+Shift+p Mod+Shift+f Mod+p Mod+1 Mod+2 Mod+3 Mod+4 Mod+5 Mod+6 Mod+7 Mod+8 Mod+9'),
  FRAME_READ_KINDS = mkS('nodes table node table_get edges tag_counts sync_meta snapshot');
export const isValidWidgetCapability = (c: unknown): c is WidgetCapability => isS(c) && /^widget\.(?:send|download|(?:state\.(?:read|write)|presence):(?:\*|[\w.-]{1,128}))$/.test(c) && !/__proto__|prototype/.test(c);
export function parseWidgetStateNodeId(id: unknown): { readonly scopeId: string; readonly widgetId: string } | null {
  let r = isS(id) && id.startsWith('widget_state:') ? id.slice(13) : '', i = r.lastIndexOf(':'), s = r.slice(0, i), w = r.slice(i + 1);
  return i > 0 && i < r.length - 1 && okId(s, true) && okId(w) ? { scopeId: s, widgetId: w } : null;
}

// Exact bounded UTF-8 byte count without allocating a host-side copy on huge strings.
const addUtf8 = (s: string, pad: number, n: number, cap: number): number => {
  let b = n + pad;
  if (s.length > cap - b) return cap + 1;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c < 0x80) b += 1;
    else if (c < 0x800) b += 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length && (s.charCodeAt(i + 1) & 0xfc00) === 0xdc00) { b += 4; i++; }
    else b += 3;
    if (b > cap) return cap + 1;
  }
  return b;
};

export function verifyFrameMessage(root: unknown, cap = DEFAULT_FRAME_MAX_BYTES, allowResizeNan = false): string | null {
  const okNan = allowResizeNan && isO(root) && root.v === FRAME_VERSION && root.type === 'frame.resize', st = new Set<object>();
  let n = 0;
  const go = (v: unknown, d: number, key: string): string | null => {
    if (d > 24) return 'max_depth';
    if (typeof v === 'number') return !Number.isFinite(v) && !(okNan && d === 1 && key === 'height') ? 'non_finite' : (n += 8) > cap ? 'max_bytes' : null;
    if (v == null || typeof v === 'boolean') return (n += 8) > cap ? 'max_bytes' : null;
    if (isS(v)) return (n = addUtf8(v, 2, n, cap)) > cap ? 'max_bytes' : null;
    if (typeof v !== 'object') return 'non_cloneable';
    if (typeof SharedArrayBuffer === 'function' && (v instanceof SharedArrayBuffer || (ArrayBuffer.isView(v) && v.buffer instanceof SharedArrayBuffer))) return 'shared_buffer';
    if (v instanceof ArrayBuffer || ArrayBuffer.isView(v)) return (n += ArrayBuffer.isView(v) ? v.buffer.byteLength : v.byteLength) > cap ? 'max_bytes' : null;
    if (st.has(v)) return 'cycle';
    if (!isA(v)) { const p: unknown = Object.getPrototypeOf(v); if (p !== Object.prototype && p !== null) return 'non_plain'; }
    if ((n += 2) > cap) return 'max_bytes'; st.add(v);
    if (isA(v)) { for (const x of v) { const e = go(x, d + 1, ''); if (e) return e; } }
    else for (const k of Object.keys(v)) { if (isBadKey(k)) return 'forbidden_key'; if ((n = addUtf8(k, 3, n, cap)) > cap) return 'max_bytes'; const e = go((v as Record<string, unknown>)[k], d + 1, k); if (e) return e; }
    st.delete(v); return null;
  };
  return go(root, 0, '');
}

export function bindFramePort(raw: MessagePort | FrameBridgeLike, o: FramePortOptions, onMsg: (m: Record<string, unknown>, bad: (reason: string) => void) => void, onShut?: () => void): FrameEndpoint {
  const ok = !!raw && typeof raw === 'object' && (raw as unknown) !== globalThis, p = raw as MessagePort, br = raw as FrameBridgeLike;
  const isP = ok && typeof p.postMessage === 'function' && typeof p.close === 'function' && typeof p.start === 'function';
  if (!isP && !(ok && typeof br.send === 'function' && typeof br.onMessage === 'function')) throw new TypeError('MessagePort or impFrame bridge required');
  const cap = o.maxBytes ?? DEFAULT_FRAME_MAX_BYTES, rate = (o.ratePerSec ?? DEFAULT_FRAME_RATE) / 1_000, burst = o.burst ?? DEFAULT_FRAME_BURST;
  let tok = burst, ts = performance.now(), closed = false, off: (() => void) | null = null;
  const close = (): void => {
    if (closed) return; closed = true; o.signal?.removeEventListener('abort', close);
    if (isP) { p.onmessage = p.onmessageerror = null; try { p.close(); } catch { /* ignore */ } } else { try { off?.(); } catch { /* ignore */ } off = null; }
    onShut?.();
  };
  const bad = (w: string): void => { try { o.onViolation?.(w); } catch { /* isolate */ } if (o.disconnectOnViolation !== false) close(); };
  const msgCap = (m: unknown): number => o.maxBytes ?? ((isO(m) && (m.type === 'frame.download' ? 14 << 20 : m.type === 'frame.state' && m.method === 'patch' ? 300 << 10 : 0)) || cap);
  const send = (m: Record<string, unknown>): string | null => {
    if (closed) return 'closed';
    const f = m.jsonrpc === '2.0' ? m : { v: FRAME_VERSION, ...m }, e = verifyFrameMessage(f, msgCap(f), o.allowResizeNan);
    if (e) return e;
    try { if (isP) p.postMessage(f); else if (!br.send(f)) return 'post_failed'; return null; } catch { return 'post_failed'; }
  };
  const onData = (d: unknown): void => {
    if (closed) return;
    const now = performance.now(); tok = Math.min(burst, tok + Math.max(0, now - ts) * rate); ts = now;
    if (tok < 1) return bad('rate_limit'); tok -= 1;
    const e = verifyFrameMessage(d, msgCap(d), o.allowResizeNan); if (e) return bad(e);
    if (!isO(d)) return bad('bad_envelope');
    if (d.jsonrpc === '2.0') return o.allowJsonRpc ? onMsg(d, bad) : bad('protocol_mismatch');
    if (d.v !== FRAME_VERSION || !isS(d.type)) return bad('bad_envelope');
    if (d.type === 'frame.confirm') return bad('forbidden_confirm');
    onMsg(d, bad);
  };
  if (o.signal?.aborted) close();
  else { o.signal?.addEventListener('abort', close, { once: true }); if (isP) { p.onmessageerror = () => bad('message_error'); p.onmessage = (ev) => onData(ev.data); p.start(); } else off = br.onMessage(onData); }
  return { get closed() { return closed; }, close, send };
}

export const createFrameChannel = (): MessageChannel => new MessageChannel();

export function createFrameTransport(port: MessagePort | FrameBridgeLike, o: FrameTransportOptions = {}): FrameTransport {
  const { signal: sg, ...po } = o, maxP = o.maxPending ?? 64, tms = o.timeoutMs ?? 10_000, ctms = o.commitTimeoutMs ?? o.timeoutMs ?? 120_000, maxH = o.maxHeight ?? 4_096;
  const pend = new Map<string, [ok: (v: unknown) => void, no: (e: Error) => void, clr: () => void]>();
  const subs = new Map<string, [fn: (e: InboundSyncEvent) => void, clr: () => void]>();
  const themes = new Set<(t: JsonObject) => void>(), params = new Set<(p: JsonObject) => void>(), avails = new Set<(a: FrameAvailability) => void>();
  let rTs = -1e9;
  const unsub = (id: string): void => { const s = subs.get(id); if (s) { subs.delete(id); s[1](); ep.send({ type: 'frame.state', reqId: `t${++gSeq}`, method: 'unsub', payload: { subId: id } }); } };
  const close = (): void => { if (!ep.closed) for (const id of [...subs.keys()]) unsub(id); ep.close(); };
  const ep = bindFramePort(port, sg?.aborted ? o : po, (m, bad) => {
    const t = m.type, id = m.reqId;
    if (t === 'host.rpc_result' && isS(id)) {
      const q = pend.get(id);
      if (q) {
        pend.delete(id); q[2]();
        if (m.ok) q[0](m.data);
        else { const er = isO(m.error) ? m.error : null; q[1](Object.assign(new Error(isS(er?.message) ? er.message : 'RPC error'), isS(er?.code) ? { code: er.code } : {})); }
      } else if (!m.ok) { const s = subs.get(id); if (s) { subs.delete(id); s[1](); } }
    } else if (t === 'host.sync' && isO(m.event) && isS(m.event.kind) && (m.subId === undefined || isS(m.subId))) {
      const ev = m.event as unknown as InboundSyncEvent;
      if (m.subId !== undefined) try { subs.get(m.subId)?.[0](ev); } catch { /* isolate */ }
      else for (const [fn] of [...subs.values()]) try { fn(ev); } catch { /* isolate */ }
    } else if (t === 'host.theme' && isO(m.theme)) fan(themes, m.theme as JsonObject);
    else if (t === 'host.params' && isO(m.params)) fan(params, m.params as JsonObject);
    else if (t === 'host.availability' && isO(m.availability) && isS(m.availability.status)) fan(avails, m.availability as unknown as FrameAvailability);
    else if (t !== 'host.tool_call' || !isS(m.callId) || !isS(m.name)) bad('unknown_type');
  }, () => { sg?.removeEventListener('abort', close); for (const q of pend.values()) { q[2](); q[1](new Error('closed')); } for (const s of subs.values()) s[1](); pend.clear(); subs.clear(); themes.clear(); params.clear(); avails.clear(); });
  if (sg && !sg.aborted) sg.addEventListener('abort', close, { once: true });
  const addSub = <T>(set: Set<(v: T) => void>, fn: (v: T) => void, sig?: AbortSignal): (() => void) => {
    if (ep.closed || sig?.aborted) return () => {};
    set.add(fn); const off = (): void => { set.delete(fn); sig?.removeEventListener('abort', off); };
    sig?.addEventListener('abort', off, { once: true }); return off;
  };
  const rpc = <T>(msg: Record<string, unknown>, sig?: AbortSignal, ms = tms): Promise<T> => new Promise<T>((ok, no) => {
    if (sig?.aborted) { const e = abErr(); LOCAL.add(e); return no(e); }
    if (pend.size >= maxP) return no(locErr('rejected: max_pending'));
    const reqId = `t${++gSeq}`, drop = (e: Error): void => { if (pend.delete(reqId)) { clr(); ep.send({ type: 'frame.cancel', reqId }); no(e); } };
    const ab = (): void => drop(abErr()), tm = setTimeout(() => drop(new Error('timeout')), ms);
    const clr = (): void => { clearTimeout(tm); sig?.removeEventListener('abort', ab); };
    pend.set(reqId, [ok as (v: unknown) => void, no, clr]); sig?.addEventListener('abort', ab, { once: true });
    const err = ep.send({ ...msg, reqId }); if (err && pend.delete(reqId)) { clr(); no(locErr(`rejected: ${err}`)); }
  });
  const st = <T>(method: FrameStateMethod, payload: unknown, sig?: AbortSignal, ms?: number): Promise<T> => rpc<T>({ type: 'frame.state', method, payload }, sig, ms),
    rf = <T>(type: string, m: object, sig?: AbortSignal): Promise<T> => rpc<T>({ type, ...m }, sig);
  return {
    get closed() { return ep.closed; }, close,
    connect(cursor, onEvent, sig) {
      if (ep.closed || sig.aborted) return;
      const id = `t${++gSeq}`, ab = (): void => unsub(id);
      subs.set(id, [onEvent, () => sig.removeEventListener('abort', ab)]); sig.addEventListener('abort', ab, { once: true });
      if (ep.send({ type: 'frame.state', reqId: id, method: 'sub', payload: { ...cursor, subId: id } }) && subs.delete(id)) sig.removeEventListener('abort', ab);
    },
    read: <Q extends TransportReadQuery>(storeId: string, query: Q, sig: AbortSignal) => st<ReadResultFor<Q>>('read', { storeId, query }, sig),
    commit: (req, sig) => st<TransportCommitResult>('commit', req, sig, ctms).catch((e): TransportCommitResult => {
      let c = (e as { code?: string })?.code;
      return { ok: false, kind: c && PERM.has(c) ? 'permission' : c === 'E_CANCELLED' ? 'vetoed' : c === 'E_INVALID_ARGS' || c === 'E_OVERSIZE' ? 'validation' : 'network', ...(c && { code: c }), message: emsg(e), sent: !(c && UNSENT.has(c)) && !(e instanceof Error && LOCAL.has(e)) };
    }),
    probeOp: (storeId, clientOpId, sig) => st<OpProbeResult>('probeOp', { storeId, clientOpId }, sig),
    dispatch: (command, args, sig) => command.trim() ? rf<JsonValue>('frame.dispatch', { command, ...(args !== U && { args }) }, sig) : Promise.reject(new Error('command required')),
    open: (intent, sig) => rf<JsonValue>('frame.open', { intent }, sig),
    setSelection: (selection, sig) => rf<boolean>('frame.selection', { selection }, sig),
    patchState: (scopeId, widgetId, expectedVersion, patch, sig) => st<TransportCommitResult>('patch', { scopeId, widgetId, expectedVersion, patch }, sig),
    send: (req, sig) => rf<unknown>('frame.send', req, sig),
    download: (req, sig) => rf<boolean>('frame.download', req, sig),
    sendPresence: (req) => !ep.send({ type: 'frame.presence', ...req }),
    resize(height) { const h = Number.isFinite(height) ? Math.round(Math.min(Math.max(48, maxH), Math.max(48, height))) : 0, now = performance.now(); if (!h || now - rTs < 100 || ep.send({ type: 'frame.resize', height: h })) return false; rTs = now; return true; },
    escapeFocus: (dir) => ESCAPE_FOCUS_DIRS.has(dir) && !ep.send({ type: 'frame.escape_focus', dir }),
    onTheme: (fn, sig) => addSub(themes, fn, sig), onParams: (fn, sig) => addSub(params, fn, sig), onAvailability: (fn, sig) => addSub(avails, fn, sig),
  };
}
