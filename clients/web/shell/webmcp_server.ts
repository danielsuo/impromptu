// Authenticated per-tab server-drive bridge with reply_nonce & stopAgentDriving (clients/web/SPEC.md).

import { type DispatchErrorCode, type DispatchResult, type Dispatcher, type JsonSchema, defaultDispatcher, mintClientOpId } from '../core/dispatch.js';
import { type CapabilityManifest, FIRST_PARTY_MANIFEST, can } from '../core/doors.js';
import { dict, intersectManifests, isPlainObject, isProtoKey, isValidManifest, sanitizeRecord, unref, utf8 } from '../core/mount.js';
import type { AgentCaller, ToolAnnotations, UiActArgs, WebMcpRegistry } from '../core/webmcp/registry.js';

export type RejectCode = 'E_BAD_REQUEST' | 'E_BAD_NONCE' | 'E_TAB_MISMATCH' | 'E_REPLAYED_REQ';
export type ServerDriveErrorCode = DispatchErrorCode | RejectCode | 'E_TOO_MANY_INFLIGHT' | 'E_REPLY_TOO_LARGE' | 'E_TIMEOUT';
export interface TabPresence { readonly tab_id: string; readonly visible: boolean; readonly view: string; readonly title: string; readonly last_active_ms: number; }
export interface SerializedTool { readonly name: string; readonly description: string; readonly inputSchema: JsonSchema; readonly annotations: ToolAnnotations; }
export interface ServerDriveRequest {
  readonly req_id: string; readonly tab_id: string; readonly reply_nonce: string;
  readonly kind: 'state' | 'tools' | 'call'; readonly tool?: string;
  readonly args?: Readonly<Record<string, unknown>>; readonly pane_id?: string;
  readonly ref?: string; readonly key?: string; readonly item_key?: string;
  readonly expect_epoch?: number; readonly batch_id?: string; readonly depth?: number;
  readonly max_bytes?: number; readonly cursor?: string; readonly timeout_ms?: number;
  readonly actor_label?: string; readonly manifest?: CapabilityManifest; readonly tainted?: boolean;
}
export interface ServerDriveReply {
  readonly req_id: string; readonly tab_id: string; readonly reply_nonce: string;
  readonly ok: boolean; readonly surface_tainted: boolean; readonly result?: unknown;
  readonly client_op_id?: string; readonly outcome?: 'applied' | 'pending' | 'unknown';
  readonly code?: ServerDriveErrorCode; readonly message?: string; readonly snapshot?: unknown;
}
export interface ServerRelayTransport {
  announce(presence: TabPresence, signal: AbortSignal): void | Promise<void>;
  subscribe(onRequest: (raw: unknown) => void, signal: AbortSignal): void;
  reply(payload: ServerDriveReply, signal: AbortSignal): void | Promise<void>;
}
export interface ServerBridgeOptions {
  readonly registry: WebMcpRegistry; readonly transport: ServerRelayTransport; readonly signal: AbortSignal;
  readonly dispatcher?: Dispatcher; readonly tabId?: string; readonly manifest?: CapabilityManifest;
  readonly getView?: () => string; readonly getTitle?: () => string; readonly now?: () => number;
  readonly verifyNonce?: (reqId: string, replyNonce: string) => boolean; readonly document?: Document;
}
export type HandleRequestOutcome = { readonly accepted: true; readonly reply: ServerDriveReply } | { readonly accepted: false; readonly code: RejectCode };
export interface ServerBridge {
  readonly tabId: string; handleRequest(raw: unknown): Promise<HandleRequestOutcome>;
  announcePresence(): Promise<void>; stopAgentDriving(pause?: boolean): number;
  setPaused(paused: boolean): void; isPaused(): boolean; inflightCount(): number; rejectedCount(): number;
}

export const [MAX_INFLIGHT_REQS, MAX_REPLY_BYTES, DEFAULT_DRIVE_TIMEOUT_MS, ONE_WAY_DRIVE_TIMEOUT_MS] = [8, 262_144, 10_000, 125_000];
const [ID_RE, NONCE_RE] = [/^[A-Za-z0-9._:-]{1,128}$/, /^[A-Za-z0-9._~+/=-]{16,256}$/];
const str = (v: unknown): string | undefined => (typeof v === 'string' ? v : undefined);
const num = (v: unknown): number | undefined => (typeof v === 'number' && Number.isFinite(v) ? v : undefined);

export const mintTabId = (): string => `tab_${Array.from(globalThis.crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join('')}`;
export function constantTimeEqual(a: string, b: string): boolean {
  const [x, y] = [utf8.encode(a), utf8.encode(b)];
  let d = x.length ^ y.length;
  for (let i = 0, n = Math.max(x.length, y.length); i < n; i++) d |= (x[i] ?? 0) ^ (y[i] ?? 0);
  return d === 0;
}

export function attachServerWebMcp(o: ServerBridgeOptions): ServerBridge {
  const [disp, ceil, now, doc, reg] = [o.dispatcher ?? defaultDispatcher, o.manifest ?? FIRST_PARTY_MANIFEST, o.now ?? Date.now, o.document ?? globalThis.document, o.registry];
  const [tabId, fly, ring, seen] = [o.tabId && ID_RE.test(o.tabId) ? o.tabId : mintTabId(), new Set<AbortController>(), [] as string[], dict<1>()];
  let [ts, rej, off] = [now(), 0, false];

  const announcePresence = async (): Promise<void> => {
    if (o.signal.aborted) return;
    const visible = !doc || doc.visibilityState === 'visible'; if (visible) ts = now();
    await o.transport.announce({ tab_id: tabId, visible, view: o.getView?.() ?? '', title: o.getTitle?.() ?? doc?.title ?? '', last_active_ms: ts }, o.signal);
  };
  const send = async (p: ServerDriveReply): Promise<HandleRequestOutcome> => {
    let ok = false; try { ok = utf8.encode(JSON.stringify(p)).byteLength <= MAX_REPLY_BYTES; } catch { ok = false; }
    const reply: ServerDriveReply = ok ? p : { req_id: p.req_id, tab_id: tabId, reply_nonce: p.reply_nonce, ok: false, surface_tainted: p.surface_tainted, code: 'E_REPLY_TOO_LARGE', message: 'E_REPLY_TOO_LARGE' };
    await o.transport.reply(reply, o.signal); return { accepted: true, reply };
  };
  const handleRequest = async (raw: unknown): Promise<HandleRequestOutcome> => {
    const no = (code: RejectCode): HandleRequestOutcome => (rej++, { accepted: false, code });
    if (!isPlainObject(raw) || Object.getOwnPropertyNames(raw).some(isProtoKey)) return no('E_BAD_REQUEST');
    const q = raw as Partial<ServerDriveRequest>;
    if (typeof q.req_id !== 'string' || !ID_RE.test(q.req_id) || typeof q.tab_id !== 'string' || (q.kind !== 'state' && q.kind !== 'tools' && q.kind !== 'call')) return no('E_BAD_REQUEST');
    if (!constantTimeEqual(q.tab_id, tabId)) return no('E_TAB_MISMATCH');
    if (typeof q.reply_nonce !== 'string' || !NONCE_RE.test(q.reply_nonce) || (o.verifyNonce && !o.verifyNonce(q.req_id, q.reply_nonce))) return no('E_BAD_NONCE');
    if (q.manifest !== undefined && !isValidManifest(q.manifest)) return no('E_BAD_REQUEST');
    const [rk, nk] = [`r:${q.req_id}`, `n:${q.reply_nonce}`];
    if (seen[rk] || seen[nk]) return no('E_REPLAYED_REQ');
    seen[rk] = seen[nk] = 1; ring.push(rk, nk); while (ring.length > 512) delete seen[ring.shift()!];

    const [hd, rt] = [{ req_id: q.req_id, tab_id: tabId, reply_nonce: q.reply_nonce }, Boolean(q.tainted || q.manifest?.tainted)];
    const err = (code: ServerDriveErrorCode) => send({ ...hd, ok: false, surface_tainted: Boolean(rt || reg.isSurfaceTainted()), code, message: code, client_op_id: mintClientOpId() });
    if (o.signal.aborted || off) return err('E_ABORTED');
    if (fly.size >= MAX_INFLIGHT_REQS) return err('E_TOO_MANY_INFLIGHT');
    const [paneId, ref, key, itemKey, batchId, cursor] = [str(q.pane_id), str(q.ref), str(q.key), str(q.item_key), str(q.batch_id), str(q.cursor)];
    const [depth, maxBytes, expectEpoch, timeoutMs] = [num(q.depth), num(q.max_bytes), num(q.expect_epoch), num(q.timeout_ms)];

    if (q.kind === 'state') {
      const s = reg.inspect({ ...(paneId ? { paneId } : {}), ...(ref ? { ref } : {}), ...(key ? { key } : {}), ...(depth !== undefined ? { depth } : {}), ...(maxBytes !== undefined ? { maxBytes } : {}), ...(cursor ? { cursor } : {}) });
      return send({ ...hd, ok: true, surface_tainted: Boolean(rt || s.surfaceTainted), result: s });
    }
    const mf = intersectManifests(rt ? { ...ceil, tainted: true } : ceil, q.manifest);
    if (q.kind === 'tools') {
      const st = Boolean(rt || reg.isSurfaceTainted());
      return send({ ...hd, ok: true, surface_tainted: st, result: reg.tools.value.filter((t) => (!st || t.annotations.door === 'read') && (!paneId || !t.annotations.paneId || t.annotations.paneId === paneId) && t.annotations.capabilities.every((k) => can(k, mf))).map(({ name, description, inputSchema, annotations }) => ({ name, description, inputSchema, annotations })) });
    }
    const badOpt = (q.expect_epoch !== undefined && (expectEpoch === undefined || !Number.isInteger(expectEpoch) || expectEpoch < 0)) ||
      (q.ref !== undefined && !ref) || (q.key !== undefined && !key) || (q.pane_id !== undefined && !paneId) || (q.item_key !== undefined && itemKey === undefined) || (q.batch_id !== undefined && batchId === undefined);
    const a = !badOpt && typeof q.tool === 'string' && q.tool && !isProtoKey(q.tool) ? sanitizeRecord(q.args) : null;
    if (!a) return err('E_INVALID_ARGS');
    const wrapAct = /^ui(?:\.|__)(?:act|call)$/.test(q.tool!) && typeof a['command'] === 'string';
    const doorReq = wrapAct
      ? { command: a['command'] as string, ...(str(a['ref']) ? { ref: str(a['ref'])! } : {}), ...(str(a['key']) ? { key: str(a['key'])! } : {}), ...(str(a['paneId']) ? { paneId: str(a['paneId'])! } : {}) }
      : { command: q.tool!, ...(ref ? { ref } : {}), ...(key ? { key } : {}), ...(paneId ? { paneId } : {}) };
    const tn = doorReq.command.replace(/\./g, '__');
    const isOneWay = reg.resolveDoor(doorReq) === 'one-way' || disp.getDoor(doorReq.command) === 'one-way' || reg.tools.value.some((t) => (t.name === doorReq.command || t.name === tn) && t.annotations.door === 'one-way');
    const cap = isOneWay ? ONE_WAY_DRIVE_TIMEOUT_MS : DEFAULT_DRIVE_TIMEOUT_MS;
    const ac = new AbortController(); fly.add(ac);
    const up = (): void => ac.abort(); o.signal.addEventListener('abort', up, { once: true });
    let to = false;
    const tm = setTimeout(() => { to = true; ac.abort(); }, timeoutMs && timeoutMs > 0 ? Math.min(cap, timeoutMs) : cap); unref(tm);
    const c: AgentCaller = { source: 'server', manifest: mf, signal: ac.signal, actorLabel: (str(q.actor_label)?.trim() || 'imp ui').slice(0, 96), ...(batchId ? { batchId } : {}) };
    let onAb: (() => void) | undefined;
    try {
      const run = (ref !== undefined || key !== undefined || paneId !== undefined || itemKey !== undefined || expectEpoch !== undefined
        ? reg.act({ command: q.tool!, args: a, ...(ref !== undefined ? { ref } : {}), ...(key !== undefined ? { key } : {}), ...(paneId !== undefined ? { paneId } : {}), ...(itemKey !== undefined ? { itemKey } : {}), ...(expectEpoch !== undefined ? { expectEpoch } : {}), ...(batchId ? { batchId } : {}) } as UiActArgs, c)
        : reg.call(q.tool!, a, c)).catch((e): DispatchResult => ({ ok: false, code: 'E_HANDLER_FAILED', message: e instanceof Error ? e.message : String(e), clientOpId: mintClientOpId() }));
      const ab = new Promise<DispatchResult>((rs) => { onAb = () => rs({ ok: false, code: 'E_ABORTED', message: 'E_ABORTED', clientOpId: mintClientOpId() }); ac.signal.addEventListener('abort', onAb, { once: true }); });
      const [r, st] = [await Promise.race([run, ab]), Boolean(rt || reg.isSurfaceTainted())];
      return send(r.ok ? { ...hd, ok: true, surface_tainted: st, result: r.value, client_op_id: r.clientOpId, outcome: r.outcome }
        : { ...hd, ok: false, surface_tainted: st, code: to && r.code === 'E_ABORTED' ? 'E_TIMEOUT' : r.code, message: r.message, client_op_id: r.clientOpId, ...(r.snapshot !== undefined ? { snapshot: r.snapshot } : {}) });
    } finally { clearTimeout(tm); if (onAb) ac.signal.removeEventListener('abort', onAb); fly.delete(ac); o.signal.removeEventListener('abort', up); }
  };
  const stop = (p = false): number => { if (p) off = true; const n = fly.size; [...fly].forEach((a) => a.abort()); return Math.max(n, disp.stopAgentDriving()); };
  if (!o.signal.aborted) {
    o.transport.subscribe((r) => { void handleRequest(r).catch(() => {}); }, o.signal);
    doc?.addEventListener?.('visibilitychange', () => { void announcePresence().catch(() => {}); }, { signal: o.signal });
    o.signal.addEventListener('abort', () => { stop(); }, { once: true });
    void announcePresence().catch(() => {});
  }
  return { tabId, handleRequest, announcePresence, stopAgentDriving: stop, setPaused(v) { off = v; if (v) stop(true); }, isPaused: () => off, inflightCount: () => fly.size, rejectedCount: () => rej };
}
