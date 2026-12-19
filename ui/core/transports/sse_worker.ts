// SharedWorker multi-tab `/api/events` SSE mux with tabId routing and monotonic cursors (ui/SPEC.md §4.4, §5.2).

export type ResyncReason = 'gap_exceeded' | 'cursor_ahead' | 'store_changed' | 'schema_changed';
export type ConnectionState = 'live' | 'reconnecting' | 'offline' | 'auth_required';
export interface WireStoreCursor { readonly storeId: string; readonly storeUid?: string | null; readonly sinceSeq: number; readonly schemaVersion?: number; }
export interface WireStoreMeta { readonly storeId: string; readonly storeUid: string; readonly schemaVersion: number; readonly headSeq: number; readonly eventsFloorSeq: number; }
export interface WireHello extends WireStoreMeta { readonly maxGap?: number; readonly bootId?: string; readonly uiVersion?: string; readonly stores?: readonly WireStoreMeta[]; }
export interface WireResync { readonly storeId: string; readonly reason: ResyncReason; readonly storeUid?: string; readonly schemaVersion?: number; readonly headSeq?: number; readonly eventsFloorSeq?: number; readonly requestedSince?: number; readonly maxGap?: number; }
export interface WireStoreEvent { readonly storeId: string; readonly seq: number; readonly kind: string; readonly actor: string; readonly target: string; readonly payload: unknown; readonly createdAt: number; readonly clientOpId?: string; }
export type SseClientMsg =
  | { readonly type: 'subscribe'; readonly tabId: string; readonly visible?: boolean; readonly cursors: readonly WireStoreCursor[] }
  | { readonly type: 'visibility'; readonly tabId: string; readonly visible: boolean }
  | { readonly type: 'unsubscribe'; readonly tabId: string; readonly storeIds?: readonly string[] }
  | { readonly type: 'pong' | 'close'; readonly tabId: string }
  | { readonly type: 'retry' | 'pause_auth' | 'resume_auth' };
export type SseWorkerMsg =
  | { readonly type: 'hello'; readonly tabId: string; readonly hello: WireHello }
  | { readonly type: 'event'; readonly tabId: string; readonly event: WireStoreEvent }
  | { readonly type: 'resync'; readonly tabId: string; readonly resync: WireResync }
  | { readonly type: 'ui_version'; readonly tabId: string; readonly uiVersion: string }
  | { readonly type: 'ui_drive_req'; readonly tabId: string; readonly payload: unknown }
  | { readonly type: 'status'; readonly tabId: string; readonly state: ConnectionState; readonly silent?: boolean }
  | { readonly type: 'ping' | 'locked'; readonly tabId: string };
export interface MuxPort { onmessage: ((ev: MessageEvent) => void) | null; postMessage(msg: SseWorkerMsg): void; start?(): void; close?(): void; }
export interface EventSourceLike { onopen: ((ev: Event) => void) | null; onerror: ((ev: Event) => void) | null; addEventListener(type: string, fn: (ev: MessageEvent) => void): void; close(): void; }
export interface SseMuxHubOptions {
  readonly eventsUrl?: string; readonly authProbeUrl?: string;
  readonly createEventSource?: (url: string) => EventSourceLike; readonly probeAuth?: (url: string) => Promise<boolean>;
  readonly silentWindowMs?: number; readonly baseDelayMs?: number; readonly maxDelayMs?: number;
  readonly heartbeatMs?: number; readonly random?: () => number;
}
export interface SseMuxHub { readonly clientCount: number; readonly upstreamCount: number; attachPort(port: MuxPort): void; dispose(): void; }

const REASONS = new Set<string>(['gap_exceeded', 'cursor_ahead', 'store_changed', 'schema_changed']);
const isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);
const isS = (v: unknown): v is string => typeof v === 'string';
const isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const str = (v: unknown): string => isS(v) ? v : '';
const okTok = (s: unknown): s is string => isS(s) && s.length > 0 && !/[.,@\s]/.test(s);
const jparse = (raw: unknown): Record<string, unknown> | null => { try { const v: unknown = isS(raw) ? JSON.parse(raw) : null; return isO(v) ? v : null; } catch { return null; } };
const setIf = (o: Record<string, unknown>, k: string, v: unknown, ok: (x: unknown) => boolean = (x) => x !== undefined): void => { if (ok(v)) o[k] = v; };

export const formatCursorVector = (cs: readonly WireStoreCursor[]): string =>
  cs.filter((c) => okTok(c.storeId) && okTok(c.storeUid) && isQ(c.sinceSeq)).sort((a, b) => a.storeId < b.storeId ? -1 : +(a.storeId > b.storeId))
    .map((c) => `${c.storeId}.${c.storeUid}.${c.sinceSeq}${isQ(c.schemaVersion) ? `@${c.schemaVersion}` : ''}`).join(',');

export function buildEventsUrl(baseUrl: string, cs: readonly WireStoreCursor[]): string {
  const s = cs.filter((c) => c.storeId.trim()).sort((a, b) => a.storeId < b.storeId ? -1 : +(a.storeId > b.storeId));
  if (!s.length) return baseUrl;
  const p = new URLSearchParams({ stores: s.map((c) => c.storeId).join(',') }), v = formatCursorVector(s);
  if (v) p.set('cursors', v);
  else { p.set('since', `${Math.min(...s.map((c) => isQ(c.sinceSeq) ? c.sinceSeq : 0))}`); if (s.length === 1 && isQ(s[0]!.schemaVersion)) p.set('schema_version', `${s[0]!.schemaVersion}`); }
  return `${baseUrl}${baseUrl.includes('?') ? '&' : '?'}${p}`;
}

export async function probeAuthStatus(url: string, fx: typeof fetch | undefined = globalThis.fetch, ms = 2_500): Promise<boolean> {
  if (typeof fx !== 'function') return false;
  const ac = new AbortController(), t = setTimeout(() => ac.abort(), ms);
  try {
    const r = await fx(url, { credentials: 'same-origin', cache: 'no-store', signal: ac.signal });
    if (r.status === 401 || r.status === 403) return true;
    if (!r.ok) return false;
    const d: unknown = await r.json().catch(() => null);
    return isO(d) && d['auth_required'] === true && d['authenticated'] === false;
  } catch { return false; } finally { clearTimeout(t); }
}

interface Shared { storeId: string; storeUid: string | null; sinceSeq: number; schemaVersion?: number; meta?: WireStoreMeta; }
interface Slot { tabId: string; pinged: boolean; subs: Map<string, number>; unlock?: () => void; }

export function createSseMuxHub(o: SseMuxHubOptions = {}): SseMuxHub {
  const evUrl = o.eventsUrl ?? '/api/events', authUrl = o.authProbeUrl ?? '/api/auth/status';
  const mkEs = o.createEventSource ?? ((u: string) => new EventSource(u, { withCredentials: true }));
  const probe = o.probeAuth ?? ((u) => probeAuthStatus(u)), rand = o.random ?? Math.random;
  const silMs = o.silentWindowMs ?? 2_000, baseMs = o.baseDelayMs ?? 250, maxMs = o.maxDelayMs ?? 15_000, hbMs = o.heartbeatMs ?? 10_000;
  const ports = new Map<MuxPort, Slot>(), shared = new Map<string, Shared>();
  let es: EventSourceLike | null = null, esKey = '', rt: ReturnType<typeof setTimeout> | null = null, st: ReturnType<typeof setTimeout> | null = null;
  let hb: ReturnType<typeof setInterval> | null = null, tries = 0, lkSeq = 0, live = false, loud = false, auth = false, uiVer = '', bootId = '', dead = false;

  const clr = (): void => { if (rt) clearTimeout(rt); if (st) clearTimeout(st); rt = st = null; };
  const shut = (): void => { live = false; esKey = ''; if (es) { es.onopen = es.onerror = null; try { es.close(); } catch {} es = null; } };
  const send = (p: MuxPort, m: SseWorkerMsg): void => { try { p.postMessage(m); } catch { drop(p); } };
  const bstat = (state: ConnectionState, silent?: boolean): void => {
    for (const [p, s] of [...ports]) if (s.tabId && s.subs.size) send(p, silent === undefined ? { type: 'status', tabId: s.tabId, state } : { type: 'status', tabId: s.tabId, state, silent });
  };
  const gc = (): boolean => {
    const used = new Set<string>(); for (const s of ports.values()) for (const k of s.subs.keys()) used.add(k);
    let chg = false; for (const k of [...shared.keys()]) if (!used.has(k)) { shared.delete(k); chg = true; }
    if (!shared.size) { clr(); shut(); } return chg;
  };
  const closeP = (p: MuxPort, s?: Slot): void => { s?.unlock?.(); p.onmessage = null; try { p.close?.(); } catch {} };
  const drop = (p: MuxPort): void => {
    const s = ports.get(p); if (!ports.delete(p)) return; closeP(p, s);
    if (!ports.size && hb) { clearInterval(hb); hb = null; } gc();
  };
  const sidOf = (d: Record<string, unknown>): string => str(d['store_id']) || shared.keys().next().value || 'default';
  const metaOf = (d: Record<string, unknown>): WireStoreMeta | null => isQ(d['head_seq'])
    ? { storeId: sidOf(d), storeUid: str(d['store_uid']), schemaVersion: isQ(d['schema_version']) ? d['schema_version'] : 0, headSeq: d['head_seq'], eventsFloorSeq: isQ(d['events_floor_seq']) ? d['events_floor_seq'] : 0 } : null;

  const open = (force = false): void => {
    if (dead || auth || !shared.size) return;
    const key = [...shared.keys()].sort().join(',');
    if (!force && es && esKey === key) return;
    if (rt) { clearTimeout(rt); rt = null; } shut(); esKey = key;
    const vals = [...shared.values()], mix = vals.some((c) => okTok(c.storeUid)) && vals.some((c) => !okTok(c.storeUid));
    const src = mkEs(buildEventsUrl(evUrl, vals)); es = src;
    const up = (): void => { if (es === src) { tries = 0; loud = false; if (st) { clearTimeout(st); st = null; } if (!live) { live = true; bstat('live'); } } };
    const on = (t: string, fn: (d: Record<string, unknown>) => void): void => src.addEventListener(t, (ev) => { const d = es === src ? jparse(ev.data) : null; if (d) fn(d); });
    src.onopen = up;
    on('hello', (d) => {
      const m0 = metaOf(d); if (!m0) return;
      up();
      const ms = Array.isArray(d['stores']) ? d['stores'].flatMap((x) => isO(x) && metaOf(x) || []) : [], list = ms.length ? ms : [m0];
      const h: Record<string, unknown> = { ...m0 }, gaps: WireResync[] = [];
      setIf(h, 'maxGap', d['max_gap'], isQ);
      if (isS(d['boot_id'])) h['bootId'] = bootId = d['boot_id'];
      const uv = str(d['ui_version']); if (uv) h['uiVersion'] = uiVer = uv;
      if (ms.length) h['stores'] = ms;
      for (const m of list) {
        const x = shared.get(m.storeId); if (!x) continue;
        const bare = !okTok(x.storeUid), prev = x.sinceSeq;
        x.meta = m; x.storeUid ||= m.storeUid; x.schemaVersion ??= m.schemaVersion;
        if (mix && bare && prev !== m.headSeq) { x.sinceSeq = m.headSeq; gaps.push({ ...m, reason: prev > m.headSeq ? 'cursor_ahead' : 'gap_exceeded', requestedSince: prev }); }
      }
      for (const [p, s] of [...ports]) if (s.tabId && s.subs.size) {
        const hit = list.find((m) => s.subs.has(m.storeId)) ?? m0;
        send(p, { type: 'hello', tabId: s.tabId, hello: { ...(h as unknown as WireHello), ...hit } });
        if (uv) send(p, { type: 'ui_version', tabId: s.tabId, uiVersion: uv });
        for (const r of gaps) if (s.subs.has(r.storeId)) { s.subs.set(r.storeId, r.headSeq!); send(p, { type: 'resync', tabId: s.tabId, resync: r }); }
      }
    });
    on('store_event', (d) => {
      if (!isQ(d['seq']) || !isS(d['kind'])) return;
      const storeId = sidOf(d), seq = d['seq'], x = shared.get(storeId);
      if (x && seq > x.sinceSeq) { x.sinceSeq = seq; if (x.meta && seq > x.meta.headSeq) x.meta = { ...x.meta, headSeq: seq }; }
      const e: Record<string, unknown> = { storeId, seq, kind: d['kind'], actor: str(d['actor']), target: str(d['target']), payload: d['payload'] ?? null, createdAt: typeof d['created_at'] === 'number' ? d['created_at'] : 0 };
      if (str(d['client_op_id'])) e['clientOpId'] = d['client_op_id'];
      for (const [p, s] of [...ports]) { const c = s.subs.get(storeId); if (c !== undefined && seq > c) { s.subs.set(storeId, seq); send(p, { type: 'event', tabId: s.tabId, event: e as unknown as WireStoreEvent }); } }
    });
    const resync = (fb: ResyncReason) => (d: Record<string, unknown>): void => {
      const storeId = sidOf(d), reason = (isS(d['reason']) && REASONS.has(d['reason']) ? d['reason'] : fb) as ResyncReason;
      const head = isQ(d['head_seq']) ? d['head_seq'] : isQ(d['seq']) ? d['seq'] : undefined;
      const r: Record<string, unknown> = { storeId, reason };
      setIf(r, 'storeUid', d['store_uid'], isS); setIf(r, 'schemaVersion', d['schema_version'], isQ);
      setIf(r, 'headSeq', head); setIf(r, 'eventsFloorSeq', d['events_floor_seq'], isQ);
      setIf(r, 'requestedSince', d['requested_since'], isQ); setIf(r, 'maxGap', d['max_gap'], isQ);
      const x = shared.get(storeId);
      if (x) {
        if (isS(r['storeUid'])) x.storeUid = r['storeUid'];
        if (isQ(r['schemaVersion'])) x.schemaVersion = r['schemaVersion'];
        if (head !== undefined) { x.sinceSeq = head; if (x.storeUid) x.meta = { storeId, storeUid: x.storeUid, schemaVersion: x.schemaVersion ?? 0, headSeq: head, eventsFloorSeq: (r['eventsFloorSeq'] as number) || 0 }; }
      }
      for (const [p, s] of [...ports]) if (s.subs.has(storeId)) { if (head !== undefined) s.subs.set(storeId, head); send(p, { type: 'resync', tabId: s.tabId, resync: r as unknown as WireResync }); }
    };
    on('resync', resync('gap_exceeded'));
    on('store_changed', resync('store_changed'));
    on('frontend_reload', (d) => {
      const v = str(d['ui_version']);
      if (v && v !== uiVer) { uiVer = v; for (const [p, s] of [...ports]) if (s.tabId) send(p, { type: 'ui_version', tabId: s.tabId, uiVersion: v }); }
    });
    on('ui_drive_req', (d) => {
      const t = str(d['tab_id']) || str(d['tabId']);
      if (t) for (const [p, s] of [...ports]) if (s.tabId === t) send(p, { type: 'ui_drive_req', tabId: t, payload: d });
    });
    src.onerror = () => {
      if (es !== src || dead) return; shut(); const g = ++tries;
      void probe(authUrl).then((denied) => {
        if (dead || auth || es || tries !== g || !shared.size) return;
        if (denied) { auth = true; loud = false; clr(); bstat('auth_required'); return; }
        if (globalThis.navigator?.onLine === false) { loud = false; clr(); bstat('offline'); return; }
        if (!loud && silMs > 0) { if (!st) { bstat('reconnecting', true); st = setTimeout(() => { st = null; loud = true; if (!live && !auth && shared.size) bstat('reconnecting', false); }, silMs); } }
        else if (g === 1 || silMs <= 0) bstat('reconnecting', false);
        rt = setTimeout(() => { rt = null; open(true); }, Math.max(10, Math.round(Math.min(maxMs, baseMs * 2 ** Math.min(g - 1, 10)) * (0.75 + rand() * 0.5))));
      });
    };
  };

  return {
    get clientCount() { return ports.size; }, get upstreamCount() { return es ? 1 : 0; },
    attachPort(port) {
      if (dead || ports.has(port)) return;
      const slot: Slot = { tabId: '', pinged: false, subs: new Map() };
      ports.set(port, slot);
      if (!hb && hbMs > 0) {
        hb = setInterval(() => { for (const [p, s] of [...ports]) if (s.tabId) s.pinged ? drop(p) : (s.pinged = true, send(p, { type: 'ping', tabId: s.tabId })); }, hbMs);
        (hb as { unref?(): void }).unref?.();
      }
      port.onmessage = (ev) => {
        const m = ev.data; if (dead || !isO(m) || !isS(m['type'])) return;
        slot.pinged = false; const tp = m['type'];
        if (tp === 'subscribe' && str(m['tabId']) && Array.isArray(m['cursors'])) {
          const first = !slot.tabId; slot.tabId = m['tabId'] as string;
          if (first && hbMs > 0) { const k = `${slot.tabId}:${++lkSeq}`; void globalThis.navigator?.locks?.request(k, () => new Promise<void>((r) => { dead || !ports.has(port) ? r() : (slot.unlock = r, send(port, { type: 'locked', tabId: k })); })).catch(() => {}); }
          let add = false;
          for (const raw of m['cursors']) {
            if (!isO(raw) || !str(raw['storeId']).trim() || !isQ(raw['sinceSeq'])) continue;
            const id = raw['storeId'] as string, su = str(raw['storeUid']) || null, sq = raw['sinceSeq'], sv = isQ(raw['schemaVersion']) ? raw['schemaVersion'] : undefined;
            const x = shared.get(id);
            if (!x) { shared.set(id, { storeId: id, storeUid: su, sinceSeq: sq, ...(sv !== undefined ? { schemaVersion: sv } : {}) }); slot.subs.set(id, sq); if (auth) send(port, { type: 'status', tabId: slot.tabId, state: 'auth_required' }); else add = true; continue; }
            slot.subs.set(id, x.sinceSeq);
            if (auth) { send(port, { type: 'status', tabId: slot.tabId, state: 'auth_required' }); continue; }
            if (live) send(port, { type: 'status', tabId: slot.tabId, state: 'live' });
            if (x.meta) { const h: Record<string, unknown> = { ...x.meta }; if (bootId) h['bootId'] = bootId; if (uiVer) h['uiVersion'] = uiVer; send(port, { type: 'hello', tabId: slot.tabId, hello: h as unknown as WireHello }); }
            else if (uiVer) send(port, { type: 'ui_version', tabId: slot.tabId, uiVersion: uiVer });
            const reason: ResyncReason | null = su && x.storeUid && su !== x.storeUid ? 'store_changed' : sv !== undefined && x.schemaVersion !== undefined && sv !== x.schemaVersion ? 'schema_changed' : sq > x.sinceSeq ? 'cursor_ahead' : sq < x.sinceSeq || (x.meta !== undefined && sq < x.meta.eventsFloorSeq) ? 'gap_exceeded' : null;
            if (reason) { const r: Record<string, unknown> = { storeId: id, reason, headSeq: x.sinceSeq, requestedSince: sq }; setIf(r, 'storeUid', x.storeUid, isS); setIf(r, 'schemaVersion', x.schemaVersion); setIf(r, 'eventsFloorSeq', x.meta?.eventsFloorSeq); send(port, { type: 'resync', tabId: slot.tabId, resync: r as unknown as WireResync }); }
          }
          if (add || !es) open(add);
        } else if (tp === 'unsubscribe') { if (Array.isArray(m['storeIds'])) for (const k of m['storeIds']) slot.subs.delete(String(k)); else slot.subs.clear(); if (gc() && shared.size) open(true); }
        else if (tp === 'retry') { if (!auth && shared.size && !live) { tries = 0; open(true); } }
        else if (tp === 'pause_auth') { if (!auth) { auth = true; loud = false; clr(); shut(); bstat('auth_required'); } }
        else if (tp === 'resume_auth') { auth = false; loud = false; tries = 0; open(true); }
        else if (tp === 'close') drop(port);
      };
      port.start?.();
    },
    dispose() { if (dead) return; dead = true; clr(); shut(); if (hb) { clearInterval(hb); hb = null; } for (const [p, s] of [...ports]) closeP(p, s); ports.clear(); shared.clear(); },
  };
}

const g = globalThis as { onconnect?: ((ev: MessageEvent) => void) | null; window?: unknown; document?: unknown };
if ('onconnect' in g && !g.window && !g.document) { const hub = createSseMuxHub(); g.onconnect = (e) => { if (e.ports[0]) hub.attachPort(e.ports[0] as unknown as MuxPort); }; }
