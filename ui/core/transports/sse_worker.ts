// SharedWorker multi-tab `/api/events` SSE mux with tabId routing and monotonic cursors (ui/SPEC.md §4.4, §5.2).

export type ResyncReason = 'gap_exceeded' | 'cursor_ahead' | 'store_changed' | 'schema_changed';
export type ConnectionState = 'live' | 'reconnecting' | 'offline' | 'auth_required';
export interface WireStoreCursor { readonly storeId: string; readonly storeUid?: string | null; readonly sinceSeq: number; readonly schemaVersion?: number; }
export interface WireStoreMeta { readonly storeId: string; readonly storeUid: string; readonly schemaVersion: number; readonly headSeq: number; readonly eventsFloorSeq: number; }
export interface WireHello extends WireStoreMeta { readonly maxGap?: number; readonly bootId?: string; readonly uiVersion?: string; readonly stores?: readonly WireStoreMeta[]; }
export interface WireResync { readonly storeId: string; readonly reason: ResyncReason; readonly storeUid?: string; readonly schemaVersion?: number; readonly headSeq?: number; readonly eventsFloorSeq?: number; readonly requestedSince?: number; readonly maxGap?: number; }
export interface WireStoreEvent { readonly storeId: string; readonly seq: number; readonly kind: string; readonly actor: string; readonly target: string; readonly payload: unknown; readonly createdAt: number; readonly clientOpId?: string; }
export type SseClientMsg =
  | { readonly type: 'init'; readonly baseUrl?: string; readonly instanceId?: string } | { readonly type: 'subscribe'; readonly tabId: string; readonly visible?: boolean; readonly cursors: readonly WireStoreCursor[] }
  | { readonly type: 'visibility'; readonly tabId: string; readonly visible: boolean }
  | { readonly type: 'unsubscribe'; readonly tabId: string; readonly storeIds?: readonly string[] }
  | { readonly type: 'pong' | 'close'; readonly tabId: string }
  | { readonly type: 'retry'; readonly force?: boolean } | { readonly type: 'pause_auth' | 'resume_auth' };
export type SseWorkerMsg =
  | { readonly type: 'hello'; readonly tabId: string; readonly hello: WireHello }
  | { readonly type: 'event'; readonly tabId: string; readonly event: WireStoreEvent }
  | { readonly type: 'resync'; readonly tabId: string; readonly resync: WireResync }
  | { readonly type: 'ui_version'; readonly tabId: string; readonly uiVersion: string }
  | { readonly type: 'ui_drive_req' | 'trace'; readonly tabId: string; readonly payload: unknown }
  | { readonly type: 'status'; readonly tabId: string; readonly state: ConnectionState; readonly silent?: boolean }
  | { readonly type: 'ping' | 'locked'; readonly tabId: string };
export interface MuxPort { onmessage: ((ev: MessageEvent) => void) | null; postMessage(msg: SseWorkerMsg): void; start?(): void; close?(): void; }
export interface EventSourceLike { onopen: ((ev: Event) => void) | null; onerror: ((ev: Event) => void) | null; addEventListener(type: string, fn: (ev: MessageEvent) => void): void; close(): void; }
export interface SseMuxHubOptions {
  readonly baseUrl?: string; readonly eventsUrl?: string; readonly authProbeUrl?: string; readonly createEventSource?: (url: string, opts?: { readonly lastEventId?: string }) => EventSourceLike;
  readonly probeAuth?: (url: string) => Promise<boolean>; readonly silentWindowMs?: number; readonly baseDelayMs?: number; readonly maxDelayMs?: number; readonly heartbeatMs?: number; readonly random?: () => number;
}
export interface SseMuxHub { readonly clientCount: number; readonly upstreamCount: number; attachPort(port: MuxPort): void; dispose(): void; }

const REASONS = new Set<string>(['gap_exceeded', 'cursor_ahead', 'store_changed', 'schema_changed']),
  G = globalThis, isA = Array.isArray,
  isO = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !isA(v),
  isS = (v: unknown): v is string => typeof v === 'string',
  isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0,
  str = (v: unknown): string => isS(v) ? v : '',
  qv = (v: unknown): number => isQ(v) ? v : 0,
  cmpC = (a: WireStoreCursor, b: WireStoreCursor): number => a.storeId < b.storeId ? -1 : +(a.storeId > b.storeId),
  okSid = (s: unknown): s is string => isS(s) && !!s && !/[,@\s]/.test(s),
  okTok = (s: unknown): s is string => isS(s) && !!s && !/[.,@\s]/.test(s),
  normB = (b: string): string => { const t = b.trim().replace(/\/+$/, ''); return !t || /^[a-z][a-z0-9+.-]*:\/\//i.test(t) ? t : '/' + t.replace(/^\/+/, ''); },
  jparse = (raw: unknown): Record<string, unknown> | null => { try { const v: unknown = isS(raw) ? JSON.parse(raw) : null; return isO(v) ? v : null; } catch { return null; } },
  setIf = (o: Record<string, unknown>, k: string, v: unknown, ok: (x: unknown) => boolean = (x) => x !== undefined): void => { if (ok(v)) o[k] = v; };

export const formatCursorVector = (cs: readonly WireStoreCursor[]): string =>
  cs.filter((c) => okSid(c.storeId) && okTok(c.storeUid) && isQ(c.sinceSeq)).sort(cmpC)
    .map((c) => `${c.storeId}.${c.storeUid}.${c.sinceSeq}${isQ(c.schemaVersion) ? `@${c.schemaVersion}` : ''}`).join(',');

export function parseCursorVector(raw: string): WireStoreCursor[] {
  const out: WireStoreCursor[] = [];
  for (const e of raw.split(',').map((s) => s.trim()).filter(Boolean)) {
    const d2 = e.lastIndexOf('.'), d1 = e.lastIndexOf('.', d2 - 1); if (d1 <= 0 || d2 <= d1 + 1) return [];
    const sid = e.slice(0, d1), uid = e.slice(d1 + 1, d2), sp = e.slice(d2 + 1), at = sp.indexOf('@'), sr = at < 0 ? sp : sp.slice(0, at), vr = at < 0 ? '' : sp.slice(at + 1), sq = /^\d+$/.test(sr) ? +sr : -1, sv = at < 0 ? undefined : /^\d+$/.test(vr) ? +vr : -1;
    if (!okSid(sid) || !okTok(uid) || !isQ(sq) || (sv !== undefined && !isQ(sv))) return [];
    out.push({ storeId: sid, storeUid: uid, sinceSeq: sq, ...(sv !== undefined && { schemaVersion: sv }) });
  }
  return out;
}
export const parseLastEventId = (raw: string): { readonly sinceSeq?: number; readonly cursors: readonly WireStoreCursor[] } => {
  const t = raw.trim(); return !t ? { cursors: [] } : t.includes('.') ? { cursors: parseCursorVector(t) } : /^\d+$/.test(t) && isQ(+t) ? { sinceSeq: +t, cursors: [] } : { cursors: [] };
};

export function buildEventsUrl(baseUrl: string, cs: readonly WireStoreCursor[]): string {
  const s = cs.filter((c) => c.storeId.trim()).sort(cmpC);
  if (!s.length) return baseUrl;
  const p = new URLSearchParams({ stores: s.map((c) => c.storeId).join(',') }), v = formatCursorVector(s);
  if (v) p.set('cursors', v);
  else { p.set('since', `${Math.min(...s.map((c) => qv(c.sinceSeq)))}`); if (s.length === 1 && isQ(s[0]!.schemaVersion)) p.set('schema_version', `${s[0]!.schemaVersion}`); }
  return `${baseUrl}${baseUrl.includes('?') ? '&' : '?'}${p}`;
}

export async function probeAuthStatus(url: string, fx: typeof fetch | undefined = G.fetch, ms = 2500, credentials: RequestCredentials | null = 'same-origin'): Promise<boolean> {
  if (typeof fx !== 'function') return false;
  try {
    const r = await fx(url, { ...(credentials && { credentials }), cache: 'no-store', signal: AbortSignal.timeout(ms) });
    if (!r.ok) return r.status === 401 || r.status === 403;
    const d: unknown = await r.json().catch(() => null);
    return isO(d) && d.auth_required === true && d.authenticated === false;
  } catch { return false; }
}

interface Shared { storeId: string; storeUid: string | null; sinceSeq: number; schemaVersion?: number; meta?: WireStoreMeta; }
interface Slot { tabId: string; pinged: boolean; subs: Map<string, number>; unlock?: () => void; }

export function createSseMuxHub(o: SseMuxHubOptions = {}): SseMuxHub {
  let b0 = normB(o.baseUrl ?? ''), evUrl = o.eventsUrl ?? `${b0}/api/events`, authUrl = o.authProbeUrl ?? `${b0}/api/auth/status`, inited = !!(o.baseUrl || o.eventsUrl || o.authProbeUrl),
    mkEs = o.createEventSource ?? ((u: string) => new EventSource(u, { withCredentials: true })),
    probe = o.probeAuth ?? ((u) => probeAuthStatus(u)), rand = o.random ?? Math.random,
    silMs = o.silentWindowMs ?? 2e3, baseMs = o.baseDelayMs ?? 250, maxMs = o.maxDelayMs ?? 15e3, hbMs = o.heartbeatMs ?? 1e4,
    ports = new Map<MuxPort, Slot>(), shared = new Map<string, Shared>(),
    es: EventSourceLike | null = null, esKey = '', rt: ReturnType<typeof setTimeout> | null = null, st: ReturnType<typeof setTimeout> | null = null,
    hb: ReturnType<typeof setInterval> | null = null, tries = 0, lkSeq = 0, live = false, loud = false, auth = false, uiVer = '', bootId = '', dead = false,
    clr = (): void => { if (rt) clearTimeout(rt); if (st) clearTimeout(st); rt = st = null; },
    shut = (): void => { live = false; esKey = ''; if (es) { es.onopen = es.onerror = null; try { es.close(); } catch {} es = null; } },
    send = (p: MuxPort, m: SseWorkerMsg): void => { try { p.postMessage(m); } catch { drop(p); } },
    bstat = (state: ConnectionState, silent?: boolean): void => {
      for (let [p, s] of [...ports]) if (s.tabId && s.subs.size) send(p, { type: 'status', tabId: s.tabId, state, ...(silent !== undefined && { silent }) });
    },
    gc = (): boolean => {
      let used = new Set<string>(), chg = false;
      for (let s of ports.values()) for (let k of s.subs.keys()) used.add(k);
      for (let k of [...shared.keys()]) if (!used.has(k)) { shared.delete(k); chg = true; }
      if (!shared.size) { clr(); shut(); } return chg;
    },
    closeP = (p: MuxPort, s?: Slot): void => { s?.unlock?.(); p.onmessage = null; try { p.close?.(); } catch {} },
    drop = (p: MuxPort): void => {
      let s = ports.get(p); if (!ports.delete(p)) return; closeP(p, s);
      if (!ports.size && hb) { clearInterval(hb); hb = null; } gc();
    },
    sidOf = (d: Record<string, unknown>): string => str(d.store_id) || shared.keys().next().value || 'default',
    metaOf = (d: Record<string, unknown>): WireStoreMeta | null => isQ(d.head_seq)
      ? { storeId: sidOf(d), storeUid: str(d.store_uid), schemaVersion: qv(d.schema_version), headSeq: d.head_seq, eventsFloorSeq: qv(d.events_floor_seq) } : null,
    open = (force = false): void => {
      if (dead || auth || !shared.size) return;
      let key = [...shared.keys()].sort().join(',');
      if (!force && es && esKey === key) return;
      if (rt) { clearTimeout(rt); rt = null; } shut(); esKey = key;
      let vals = [...shared.values()], mix = vals.some((c) => okTok(c.storeUid)) && vals.some((c) => !okTok(c.storeUid)),
        lid = formatCursorVector(vals) || (vals.length === 1 && vals[0]!.sinceSeq > 0 ? `${vals[0]!.sinceSeq}` : ''),
        src = es = mkEs(buildEventsUrl(evUrl, vals), lid ? { lastEventId: lid } : undefined),
        up = (): void => { if (es === src) { tries = 0; loud = false; if (st) { clearTimeout(st); st = null; } if (!live) { live = true; bstat('live'); } } },
        on = (t: string, fn: (d: Record<string, unknown>, id: string) => void): void => src.addEventListener(t, (ev) => { let d = es === src ? jparse(ev.data) : null; if (d) fn(d, str(ev.lastEventId)); }),
        applyId = (raw: string, skipSid?: string): void => {
          if (!raw) return; let p = parseLastEventId(raw);
          for (let c of p.cursors) { if (c.storeId === skipSid) continue; let x = shared.get(c.storeId); if (x && (!x.storeUid || x.storeUid === c.storeUid)) { x.storeUid ||= c.storeUid ?? null; if (x.schemaVersion === undefined && c.schemaVersion !== undefined) x.schemaVersion = c.schemaVersion; if (c.sinceSeq > x.sinceSeq) x.sinceSeq = c.sinceSeq; } }
          if (!skipSid && p.sinceSeq !== undefined && shared.size === 1) { let x = shared.values().next().value!; if (p.sinceSeq > x.sinceSeq) x.sinceSeq = p.sinceSeq; }
        },
        resync = (fb: ResyncReason) => (d: Record<string, unknown>): void => {
          let storeId = sidOf(d), reason = (isS(d.reason) && REASONS.has(d.reason) ? d.reason : fb) as ResyncReason,
            head = isQ(d.head_seq) ? d.head_seq : isQ(d.seq) ? d.seq : undefined,
            r: Record<string, unknown> = { storeId, reason }, x = shared.get(storeId);
          setIf(r, 'storeUid', d.store_uid, isS); setIf(r, 'schemaVersion', d.schema_version, isQ);
          setIf(r, 'headSeq', head); setIf(r, 'eventsFloorSeq', d.events_floor_seq, isQ);
          setIf(r, 'requestedSince', d.requested_since, isQ); setIf(r, 'maxGap', d.max_gap, isQ);
          if (x) {
            setIf(x as unknown as Record<string, unknown>, 'storeUid', r.storeUid, isS);
            setIf(x as unknown as Record<string, unknown>, 'schemaVersion', r.schemaVersion, isQ);
            if (head !== undefined) { x.sinceSeq = head; if (x.storeUid) x.meta = { storeId, storeUid: x.storeUid, schemaVersion: x.schemaVersion ?? 0, headSeq: head, eventsFloorSeq: (r.eventsFloorSeq as number) || 0 }; }
          }
          for (let [p, s] of [...ports]) if (s.subs.has(storeId)) { if (head !== undefined) s.subs.set(storeId, head); send(p, { type: 'resync', tabId: s.tabId, resync: r as unknown as WireResync }); }
        };
      src.onopen = up;
      on('hello', (d) => {
        let m0 = metaOf(d); if (!m0) return;
        up();
        let ms = isA(d.stores) ? d.stores.flatMap((x) => isO(x) && metaOf(x) || []) : [], list = ms.length ? ms : [m0],
          h: Record<string, unknown> = { ...m0 }, gaps: WireResync[] = [], uv = str(d.ui_version);
        setIf(h, 'maxGap', d.max_gap, isQ);
        if (isS(d.boot_id)) h.bootId = bootId = d.boot_id;
        if (uv) h.uiVersion = uiVer = uv;
        if (ms.length) h.stores = ms;
        for (let m of list) {
          let x = shared.get(m.storeId); if (!x) continue;
          let bare = !okTok(x.storeUid), prev = x.sinceSeq;
          x.meta = m; x.storeUid ||= m.storeUid; x.schemaVersion ??= m.schemaVersion;
          if (mix && bare && prev !== m.headSeq) { x.sinceSeq = m.headSeq; gaps.push({ ...m, reason: prev > m.headSeq ? 'cursor_ahead' : 'gap_exceeded', requestedSince: prev }); }
        }
        for (let [p, s] of [...ports]) if (s.tabId && s.subs.size) {
          let hit = list.find((m) => s.subs.has(m.storeId)) ?? m0;
          send(p, { type: 'hello', tabId: s.tabId, hello: { ...(h as unknown as WireHello), ...hit } });
          if (uv) send(p, { type: 'ui_version', tabId: s.tabId, uiVersion: uv });
          for (let r of gaps) if (s.subs.has(r.storeId)) { s.subs.set(r.storeId, r.headSeq!); send(p, { type: 'resync', tabId: s.tabId, resync: r }); }
        }
      });
      on('store_event', (d, id) => {
        if (!isQ(d.seq) || !isS(d.kind)) return;
        let storeId = sidOf(d), seq = d.seq, x = shared.get(storeId);
        if (x && seq > x.sinceSeq) { x.sinceSeq = seq; if (x.meta && seq > x.meta.headSeq) x.meta = { ...x.meta, headSeq: seq }; }
        applyId(id);
        let e: Record<string, unknown> = { storeId, seq, kind: d.kind, actor: str(d.actor), target: str(d.target), payload: d.payload ?? null, createdAt: typeof d.created_at === 'number' ? d.created_at : 0 };
        setIf(e, 'clientOpId', str(d.client_op_id) || undefined);
        for (let [p, s] of [...ports]) { let c = s.subs.get(storeId); if (c !== undefined && seq > c) { s.subs.set(storeId, seq); send(p, { type: 'event', tabId: s.tabId, event: e as unknown as WireStoreEvent }); } }
      });
      on('resync', (d, id) => { resync('gap_exceeded')(d); applyId(id, sidOf(d)); });
      on('store_changed', (d) => resync('store_changed')(d));
      on('frontend_reload', (d) => {
        let v = str(d.ui_version);
        if (v && v !== uiVer) { uiVer = v; for (let [p, s] of [...ports]) if (s.tabId) send(p, { type: 'ui_version', tabId: s.tabId, uiVersion: v }); }
      });
      on('ui_drive_req', (d) => {
        let t = str(d.tab_id) || str(d.tabId);
        if (t) for (let [p, s] of [...ports]) if (s.tabId === t) send(p, { type: 'ui_drive_req', tabId: t, payload: d });
      });
      on('trace_delta', (d) => { for (let [p, s] of [...ports]) if (s.tabId && s.subs.size) send(p, { type: 'trace', tabId: s.tabId, payload: d }); });
      on('trace_reset', () => { for (let [p, s] of [...ports]) if (s.tabId && s.subs.size) send(p, { type: 'trace', tabId: s.tabId, payload: null }); });
      src.onerror = () => {
        if (es !== src || dead) return; shut(); let g = ++tries;
        void probe(authUrl).then((denied) => {
          if (dead || auth || es || tries !== g || !shared.size) return;
          if (denied) { auth = true; loud = false; clr(); bstat('auth_required'); return; }
          if (G.navigator?.onLine === false) { loud = false; clr(); bstat('offline'); return; }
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
      let slot: Slot = { tabId: '', pinged: false, subs: new Map() };
      ports.set(port, slot);
      if (!hb && hbMs > 0) {
        hb = setInterval(() => { for (let [p, s] of [...ports]) if (s.tabId) s.pinged ? drop(p) : (s.pinged = true, send(p, { type: 'ping', tabId: s.tabId })); }, hbMs);
        (hb as { unref?(): void }).unref?.();
      }
      port.onmessage = (ev) => {
        let m = ev.data; if (dead || !isO(m) || !isS(m.type)) return;
        slot.pinged = false; let tp = m.type;
        if (tp === 'init') { if (!inited && !es && isS(m.baseUrl)) { let b = normB(m.baseUrl); evUrl = `${b}/api/events`; authUrl = `${b}/api/auth/status`; inited = true; } }
        else if (tp === 'subscribe' && str(m.tabId) && isA(m.cursors)) {
          let first = !slot.tabId, add = false; slot.tabId = m.tabId as string;
          if (first && hbMs > 0) { let k = `${slot.tabId}:${++lkSeq}`; void G.navigator?.locks?.request(k, () => new Promise<void>((r) => { dead || !ports.has(port) ? r() : (slot.unlock = r, send(port, { type: 'locked', tabId: k })); })).catch(() => {}); }
          for (let raw of m.cursors) {
            if (!isO(raw) || !str(raw.storeId).trim() || !isQ(raw.sinceSeq)) continue;
            let id = raw.storeId as string, su = str(raw.storeUid) || null, sq = raw.sinceSeq, sv = isQ(raw.schemaVersion) ? raw.schemaVersion : undefined, x = shared.get(id);
            if (!x) { shared.set(id, { storeId: id, storeUid: su, sinceSeq: sq, ...(sv !== undefined && { schemaVersion: sv }) }); slot.subs.set(id, sq); auth ? send(port, { type: 'status', tabId: slot.tabId, state: 'auth_required' }) : (add = true); continue; }
            let hi = Math.max(x.sinceSeq, x.meta?.headSeq ?? 0), base = sq > hi ? hi : x.sinceSeq,
              reason: ResyncReason | null = su && x.storeUid && su !== x.storeUid ? 'store_changed' : sv !== undefined && x.schemaVersion !== undefined && sv !== x.schemaVersion ? 'schema_changed' : sq > hi ? 'cursor_ahead' : sq < x.sinceSeq || (x.meta && sq < x.meta.eventsFloorSeq) ? 'gap_exceeded' : null;
            slot.subs.set(id, !reason && sq > x.sinceSeq ? sq : base);
            if (auth) { send(port, { type: 'status', tabId: slot.tabId, state: 'auth_required' }); continue; }
            if (live) send(port, { type: 'status', tabId: slot.tabId, state: 'live' });
            if (x.meta) { let h: Record<string, unknown> = { ...x.meta }; setIf(h, 'bootId', bootId || undefined); setIf(h, 'uiVersion', uiVer || undefined); send(port, { type: 'hello', tabId: slot.tabId, hello: h as unknown as WireHello }); }
            else if (uiVer) send(port, { type: 'ui_version', tabId: slot.tabId, uiVersion: uiVer });
            if (reason) { let r: Record<string, unknown> = { storeId: id, reason, headSeq: base, requestedSince: sq }; setIf(r, 'storeUid', x.storeUid, isS); setIf(r, 'schemaVersion', x.schemaVersion); setIf(r, 'eventsFloorSeq', x.meta?.eventsFloorSeq); send(port, { type: 'resync', tabId: slot.tabId, resync: r as unknown as WireResync }); }
          }
          if (add || !es) open(add);
        } else if (tp === 'unsubscribe') { if (isA(m.storeIds)) for (let k of m.storeIds) slot.subs.delete(String(k)); else slot.subs.clear(); if (gc() && shared.size) open(true); }
        else if (tp === 'retry') { if (!auth && shared.size && (!live || m.force)) { tries = 0; open(true); } }
        else if (tp === 'pause_auth') { if (!auth) { auth = true; loud = false; clr(); shut(); bstat('auth_required'); } }
        else if (tp === 'resume_auth') { auth = false; loud = false; tries = 0; open(true); }
        else if (tp === 'close') drop(port);
      };
      port.start?.();
    },
    dispose() { if (dead) return; dead = true; clr(); shut(); if (hb) { clearInterval(hb); hb = null; } for (let [p, s] of [...ports]) closeP(p, s); ports.clear(); shared.clear(); },
  };
}

const g = G as { onconnect?: ((ev: MessageEvent) => void) | null; window?: unknown; document?: unknown };
if ('onconnect' in g && !g.window && !g.document) { const hub = createSseMuxHub(); g.onconnect = (e) => { if (e.ports[0]) hub.attachPort(e.ports[0] as unknown as MuxPort); }; }
