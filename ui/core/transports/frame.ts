// Private MessageChannel MessagePort SyncTransport for sandboxed `<imp-frame>` leaves (ui/SPEC.md §7.2.6).

import type { JsonObject, JsonValue } from '../idb.js';
import type { InboundSyncEvent, OpProbeResult, ReadResultFor, SyncCursor, SyncTransport, TransportCommitRequest, TransportCommitResult, TransportReadQuery } from './store.js';

export type EscapeFocusDir = 'prev' | 'next' | 'region';
export interface FrameTransportOptions {
  readonly maxBytes?: number; readonly maxPending?: number; readonly timeoutMs?: number;
  readonly ratePerSec?: number; readonly burst?: number; readonly maxHeight?: number;
  readonly disconnectOnViolation?: boolean; readonly signal?: AbortSignal; readonly onViolation?: (reason: string) => void;
}
export interface FrameTransport extends SyncTransport {
  readonly closed: boolean;
  dispatch(action: string, payload?: JsonValue, signal?: AbortSignal): Promise<JsonValue>;
  resize(height: number): boolean;
  escapeFocus(dir: EscapeFocusDir): boolean;
  onTheme(fn: (theme: JsonObject) => void, signal?: AbortSignal): () => void;
  close(): void;
}
export interface FrameHostOptions extends FrameTransportOptions {
  readonly transport?: SyncTransport;
  readonly canRead?: (storeId: string, query: TransportReadQuery) => boolean;
  readonly canWrite?: (req: TransportCommitRequest) => boolean;
  readonly canProbe?: (storeId: string, clientOpId: string) => boolean;
  readonly canSubscribe?: (cursor: SyncCursor) => boolean;
  readonly filterEvent?: (ev: InboundSyncEvent, cursor: SyncCursor) => InboundSyncEvent | null;
  readonly onDispatch?: (action: string, payload: JsonValue, signal: AbortSignal) => Promise<JsonValue> | JsonValue;
  readonly onResize?: (height: number) => void;
  readonly onEscapeFocus?: (dir: EscapeFocusDir) => void;
}
export interface FrameHost { readonly closed: boolean; sendTheme(theme: JsonObject): boolean; close(): void; }

export const FRAME_PROTOCOL = 'imp-frame-v1', DEFAULT_FRAME_MAX_BYTES = 65_536, DEFAULT_FRAME_RATE = 60, DEFAULT_FRAME_BURST = 120;
const BAD = new Set(['__proto__', 'constructor', 'prototype']), ESC = new Set<string>(['prev', 'next', 'region']);
const RK = new Set<string>(['nodes', 'table', 'node', 'table_get', 'edges', 'tag_counts', 'sync_meta', 'snapshot']), LOCAL = new WeakSet<Error>();
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);
const isS = (v: unknown): v is string => typeof v === 'string';
const isId = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v > 0;
const clampH = (h: number, mx: number): number | null => Number.isFinite(h) ? Math.round(Math.min(Math.max(48, mx), Math.max(48, h))) : null;
const abErr = (): Error => new DOMException('Aborted', 'AbortError');
const locErr = (m: string): Error => { const e = new Error(m); LOCAL.add(e); return e; };
const emsg = (e: unknown): string => e instanceof Error && e.message ? e.message.slice(0, 256) : 'Frame error';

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

function verify(root: unknown, cap: number): string | null {
  let n = 0; const st = new Set<object>();
  const go = (v: unknown, d: number): string | null => {
    if (d > 24) return 'max_depth';
    if (typeof v === 'number') return !Number.isFinite(v) ? 'non_finite' : (n += 8) > cap ? 'max_bytes' : null;
    if (v == null || typeof v === 'boolean') return (n += 8) > cap ? 'max_bytes' : null;
    if (isS(v)) return (n = addUtf8(v, 2, n, cap)) > cap ? 'max_bytes' : null;
    if (typeof v !== 'object') return 'non_cloneable';
    if (typeof SharedArrayBuffer === 'function' && (v instanceof SharedArrayBuffer || (ArrayBuffer.isView(v) && v.buffer instanceof SharedArrayBuffer))) return 'shared_buffer';
    if (v instanceof ArrayBuffer || v instanceof Uint8Array) return (n += v.byteLength) > cap ? 'max_bytes' : null;
    if (st.has(v)) return 'cycle';
    if (!Array.isArray(v)) { const p: unknown = Object.getPrototypeOf(v); if (p !== Object.prototype && p !== null) return 'non_plain'; }
    if ((n += 2) > cap) return 'max_bytes'; st.add(v);
    if (Array.isArray(v)) { for (const x of v) { const e = go(x, d + 1); if (e) return e; } }
    else for (const k of Object.keys(v)) { if (BAD.has(k)) return 'forbidden_key'; if ((n = addUtf8(k, 3, n, cap)) > cap) return 'max_bytes'; const e = go((v as Record<string, unknown>)[k], d + 1); if (e) return e; }
    st.delete(v); return null;
  };
  return go(root, 0);
}

function bindPort(raw: unknown, o: FrameTransportOptions, onMsg: (m: Record<string, unknown>, bad: (w: string) => void) => void, onShut: () => void) {
  const p = raw as MessagePort;
  if (!p || typeof p !== 'object' || (p as unknown) === globalThis || typeof p.postMessage !== 'function' || typeof p.close !== 'function' || typeof p.start !== 'function') throw new TypeError('MessagePort required');
  const cap = o.maxBytes ?? DEFAULT_FRAME_MAX_BYTES, rate = (o.ratePerSec ?? DEFAULT_FRAME_RATE) / 1_000, burst = o.burst ?? DEFAULT_FRAME_BURST;
  let tok = burst, ts = performance.now(), closed = false;
  const close = (): void => { if (closed) return; closed = true; o.signal?.removeEventListener('abort', close); p.onmessage = p.onmessageerror = null; try { p.close(); } catch { /* ignore */ } onShut(); };
  const bad = (w: string): void => { try { o.onViolation?.(w); } catch { /* isolate */ } if (o.disconnectOnViolation !== false) close(); };
  const send = (m: Record<string, unknown>): string | null => { if (closed) return 'closed'; const f = { p: FRAME_PROTOCOL, ...m }, e = verify(f, cap); if (e) return e; try { p.postMessage(f); return null; } catch { return 'post_failed'; } };
  p.onmessageerror = () => bad('message_error');
  p.onmessage = (ev) => {
    if (closed) return;
    const now = performance.now(); tok = Math.min(burst, tok + Math.max(0, now - ts) * rate); ts = now;
    if (tok < 1) { bad('rate_limit'); return; } tok -= 1;
    const e = verify(ev.data, cap); if (e) { bad(e); return; }
    if (!isO(ev.data) || ev.data['p'] !== FRAME_PROTOCOL || !isS(ev.data['t'])) { bad('bad_envelope'); return; }
    onMsg(ev.data, bad);
  };
  if (o.signal?.aborted) close(); else { o.signal?.addEventListener('abort', close, { once: true }); p.start(); }
  return { get closed() { return closed; }, close, send };
}

export const createFrameChannel = (): MessageChannel => new MessageChannel();

export function createFrameTransport(port: MessagePort, o: FrameTransportOptions = {}): FrameTransport {
  const maxP = o.maxPending ?? 64, tms = o.timeoutMs ?? 10_000, maxH = o.maxHeight ?? 4_096;
  const pend = new Map<number, [ok: (v: unknown) => void, no: (e: Error) => void, clr: () => void]>();
  const subs = new Map<number, [fn: (e: InboundSyncEvent) => void, clr: () => void]>(), themes = new Set<(t: JsonObject) => void>();
  let seq = 1, rTs = -1e9;
  const ep = bindPort(port, o, (m, bad) => {
    const t = m['t'], id = m['id'];
    if (t === 'res' && isId(id)) { const q = pend.get(id); if (q) { pend.delete(id); q[2](); m['ok'] ? q[0](m['v']) : q[1](new Error(isS(m['e']) ? m['e'] : 'RPC error')); } }
    else if (t === 'ev' && isId(id) && isO(m['v']) && isS(m['v']['kind'])) try { subs.get(id)?.[0](m['v'] as unknown as InboundSyncEvent); } catch { /* isolate */ }
    else if (t === 'host.theme' && isO(m['v'])) for (const fn of [...themes]) try { fn(m['v'] as JsonObject); } catch { /* isolate */ }
    else bad('unknown_type');
  }, () => { for (const q of pend.values()) { q[2](); q[1](new Error('closed')); } for (const s of subs.values()) s[1](); pend.clear(); subs.clear(); themes.clear(); });

  const rpc = <T>(op: string, a: unknown, sig?: AbortSignal): Promise<T> => new Promise<T>((ok, no) => {
    if (sig?.aborted) { const e = abErr(); LOCAL.add(e); no(e); return; }
    if (pend.size >= maxP) { no(locErr('rejected: max_pending')); return; }
    const id = seq++, err = ep.send({ t: 'req', id, op, a }); if (err) { no(locErr(`rejected: ${err}`)); return; }
    const drop = (e: Error): void => { if (pend.delete(id)) { clr(); ep.send({ t: 'cancel', id }); no(e); } };
    const ab = (): void => drop(abErr()), tm = setTimeout(() => drop(new Error('timeout')), tms);
    const clr = (): void => { clearTimeout(tm); sig?.removeEventListener('abort', ab); };
    sig?.addEventListener('abort', ab, { once: true }); pend.set(id, [ok as (v: unknown) => void, no, clr]);
  });

  return {
    get closed() { return ep.closed; }, close: ep.close,
    connect(cursor, onEvent, sig) {
      if (ep.closed || sig.aborted) return;
      const id = seq++, ab = (): void => { if (subs.delete(id)) ep.send({ t: 'unsub', id }); };
      if (!ep.send({ t: 'sub', id, a: cursor })) { subs.set(id, [onEvent, () => sig.removeEventListener('abort', ab)]); sig.addEventListener('abort', ab, { once: true }); }
    },
    read: <Q extends TransportReadQuery>(storeId: string, query: Q, sig: AbortSignal) => rpc<ReadResultFor<Q>>('read', { storeId, query }, sig),
    commit: (req, sig) => rpc<TransportCommitResult>('commit', req, sig).catch((e): TransportCommitResult =>
      ({ ok: false, kind: 'network', message: emsg(e), sent: !(e instanceof Error && LOCAL.has(e)) })),
    probeOp: (storeId, clientOpId, sig) => rpc<OpProbeResult>('probe', { storeId, clientOpId }, sig),
    dispatch: (action, payload = null, sig) => action.trim() ? rpc<JsonValue>('dispatch', { action, payload }, sig) : Promise.reject(new Error('action required')),
    resize(height) { const h = clampH(height, maxH), now = performance.now(); if (!h || now - rTs < 100 || ep.send({ t: 'frame.resize', h })) return false; rTs = now; return true; },
    escapeFocus: (dir) => ESC.has(dir) && !ep.send({ t: 'frame.escape_focus', dir }),
    onTheme(fn, sig) { if (ep.closed || sig?.aborted) return () => {}; themes.add(fn); const off = (): void => { themes.delete(fn); sig?.removeEventListener('abort', off); }; sig?.addEventListener('abort', off, { once: true }); return off; },
  };
}

export function attachFrameHost(port: MessagePort, o: FrameHostOptions): FrameHost {
  const maxP = o.maxPending ?? 64, maxH = o.maxHeight ?? 4_096, inf = new Map<number, AbortController>(), subs = new Map<number, AbortController>();
  let rTs = -1e9;
  // Fail-closed capability gating per ui/SPEC.md §7.2.6 (omitted canRead/canWrite/canProbe/canSubscribe deny all).
  const okRead = (sid: string, q: unknown, top = true): q is TransportReadQuery =>
    !!o.canRead && isO(q) && isS(q['kind']) && RK.has(q['kind']) && (top || q['kind'] !== 'snapshot')
    && (q['kind'] !== 'snapshot' || (Array.isArray(q['reads']) && q['reads'].every((x) => okRead(sid, x, false))))
    && o.canRead(sid, q as unknown as TransportReadQuery) === true;
  const ep = bindPort(port, o, (m, bad) => {
    const t = m['t'], id = m['id'], a = m['a'], tr = o.transport;
    if (t === 'req' && isId(id) && isS(m['op'])) {
      if (inf.has(id)) { bad('duplicate_id'); return; }
      if (inf.size >= maxP) { ep.send({ t: 'res', id, ok: false, e: 'busy' }); return; }
      const ac = new AbortController(); inf.set(id, ac);
      void (async (): Promise<unknown> => {
        if (m['op'] === 'read' && tr && isO(a) && isS(a['storeId']) && isO(a['query']) && isS(a['query']['kind']) && RK.has(a['query']['kind'])) {
          if (!okRead(a['storeId'], a['query'])) throw new Error('Permission denied');
          return tr.read(a['storeId'], a['query'], ac.signal);
        }
        if (m['op'] === 'commit' && tr && isO(a) && isS(a['storeId']) && isS(a['clientOpId']) && Array.isArray(a['ops']) && Array.isArray(a['preconditions'])) {
          const req = a as unknown as TransportCommitRequest;
          return o.canWrite?.(req) === true ? tr.commit(req, ac.signal) : { ok: false, kind: 'permission', message: 'Permission denied', sent: false };
        }
        if (m['op'] === 'probe' && tr?.probeOp && isO(a) && isS(a['storeId']) && isS(a['clientOpId'])) {
          if (o.canProbe?.(a['storeId'], a['clientOpId']) !== true) throw new Error('Permission denied');
          return tr.probeOp(a['storeId'], a['clientOpId'], ac.signal);
        }
        if (m['op'] === 'dispatch' && o.onDispatch && isO(a) && isS(a['action']) && a['action'].trim()) return o.onDispatch(a['action'], (a['payload'] ?? null) as JsonValue, ac.signal);
        throw new Error('Invalid request');
      })().then((v) => { if (inf.delete(id) && !ac.signal.aborted && ep.send({ t: 'res', id, ok: true, v })) ep.send({ t: 'res', id, ok: false, e: 'oversize' }); },
        (e) => { if (inf.delete(id) && !ac.signal.aborted) ep.send({ t: 'res', id, ok: false, e: emsg(e) }); });
    } else if (t === 'cancel' && isId(id)) { inf.get(id)?.abort(); inf.delete(id); }
    else if (t === 'sub' && isId(id) && isO(a) && tr && !subs.has(id) && subs.size < maxP && isS(a['storeId']) && typeof a['sinceSeq'] === 'number' && Number.isSafeInteger(a['sinceSeq']) && a['sinceSeq'] >= 0 && (a['storeUid'] == null || isS(a['storeUid'])) && (a['storeEpoch'] == null || isS(a['storeEpoch']))) {
      const cur = a as unknown as SyncCursor;
      let ok = false; try { ok = o.canSubscribe?.(cur) === true; } catch { ok = false; }
      if (!ok) return;
      const ac = new AbortController(); subs.set(id, ac);
      try {
        tr.connect(cur, (raw) => {
          if (!subs.has(id)) return;
          let v: InboundSyncEvent | null; try { v = o.filterEvent ? o.filterEvent(raw, cur) : raw; } catch { return; }
          if (!v) return;
          const err = ep.send({ t: 'ev', id, v });
          if (err && err !== 'closed') {
            try { o.onViolation?.(`outbound_${err}`); } catch { /* isolate */ }
            if (v.kind === 'delta') ep.send({ t: 'ev', id, v: { kind: 'resync', storeId: v.storeId, reason: 'gap_exceeded', headSeq: v.lastSeq } });
            else if (v.kind === 'status') ep.send({ t: 'ev', id, v: { kind: 'status', state: v.state } });
          }
        }, ac.signal);
      } catch { subs.delete(id); ac.abort(); }
    } else if (t === 'unsub' && isId(id)) { subs.get(id)?.abort(); subs.delete(id); }
    else if (t === 'frame.resize' && typeof m['h'] === 'number') { const h = clampH(m['h'], maxH), now = performance.now(); if (h && now - rTs >= 100) { rTs = now; try { o.onResize?.(h); } catch { /* isolate */ } } }
    else if (t === 'frame.escape_focus' && isS(m['dir']) && ESC.has(m['dir'])) try { o.onEscapeFocus?.(m['dir'] as EscapeFocusDir); } catch { /* isolate */ }
    else bad('unknown_type');
  }, () => { for (const c of inf.values()) c.abort(); for (const c of subs.values()) c.abort(); inf.clear(); subs.clear(); });
  return { get closed() { return ep.closed; }, close: ep.close, sendTheme: (v) => !ep.send({ t: 'host.theme', v }) };
}
