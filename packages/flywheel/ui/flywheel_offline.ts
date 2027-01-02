import { type CommandCommitTransport, type ProtocolVerbTransport, awaitCommandResult, dispatchCommand, dispatchProtocolVerb, sha256HexCanonicalJson } from '@imp/core/commands.js';
import type { ImpClient } from '@imp/core/host/client';
import type { CommitOp, JsonObject, OutboxEntry, Precondition } from '@imp/core/idb';
import type { TransportCommitResult } from '@imp/core/state';
import type { FwWriteIo, FwWriteResult } from './flywheel_writes.js';
import {
  resolveFlywheelVerdict,
  summarizeHealthOverview,
  type FlywheelAttentionItem,
  type FlywheelAttentionKind,
  type FlywheelDashboardData,
  type FlywheelHealthData,
  type FlywheelHealthSuite,
} from './flywheel_render.js';

export * from './index.js';
export { sha256HexCanonicalJson };

export interface FlywheelDirectStoreConfig {
  readonly mode?: 'direct' | 'legacy';
  readonly storeId?: string;
  readonly storeBaseUrl?: string;
  readonly principal?: string;
  readonly autoDetect?: boolean;
}

export interface FlywheelResolvedDirectStore {
  readonly storeId: string;
  readonly storeBaseUrl: string;
  readonly principal: string | null;
}

export interface FlywheelDirectGetResult {
  readonly status: number;
  readonly ok: boolean;
  readonly etag: string | null;
  readonly sentEtag: string | null;
  readonly body: unknown;
  readonly fallback: unknown;
  readonly headers?: Readonly<Record<string, string>>;
}

export interface FlywheelDirectOpStatus {
  readonly status: 'pending' | 'committed' | 'rejected' | 'unknown' | 'not_found';
  readonly committed: boolean;
  readonly headSeq?: number;
  readonly bootId?: string;
  readonly code?: string;
  readonly error?: string;
}

interface StoreRawNode {
  readonly id: string;
  readonly owner: string;
  readonly tags: readonly string[];
  readonly body: Record<string, unknown>;
  readonly version: number;
  readonly updated_at: number;
  readonly outEdges: readonly { readonly src: string; readonly dst: string; readonly kind: string }[];
  readonly inEdges: readonly { readonly src: string; readonly dst: string; readonly kind: string }[];
}

interface CachedOpMeta {
  readonly tsMs: number;
}

const fwConfigPromises = new WeakMap<object, Promise<Readonly<Record<string, unknown>> | null>>();
const fwResolvedClients = new WeakMap<object, FlywheelResolvedDirectStore | null>();
const fwResolvedPrincipals = new WeakMap<object, string>();
const fwOpMeta = new Map<string, CachedOpMeta>();
const FW_V1_PREFIX: string = ['', 'api', 'v1'].join('/');
const STORES_RE = /\/stores\/([^/?#]+)$/;

const isRec = (v: unknown): v is Record<string, unknown> => typeof v === 'object' && v !== null && !Array.isArray(v);
const strOf = (v: unknown, fb = ''): string => (typeof v === 'string' ? v : fb);
const numOf = (v: unknown, fb = 0): number => (typeof v === 'number' && Number.isFinite(v) ? v : fb);
const strArr = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);

async function opMetaFor(opId: string): Promise<CachedOpMeta> {
  const hit = fwOpMeta.get(opId);
  if (hit) return hit;
  const meta: CachedOpMeta = { tsMs: Date.now() };
  fwOpMeta.set(opId, meta);
  while (fwOpMeta.size > 256) {
    const oldest = fwOpMeta.keys().next().value;
    if (oldest === undefined) break;
    fwOpMeta.delete(oldest);
  }
  return meta;
}

function mkOpId(prefix: string): string {
  const rand = typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID()
    : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  return `${prefix}-${rand}`;
}

function hasStaticShellMeta(): boolean {
  try {
    if (typeof document === 'undefined') return false;
    if (!document.querySelector?.('meta[name="imp-static-shell"][content="1"]')) return false;
    const inst = document.querySelector?.('meta[name="imp-instance-id"]')?.getAttribute('content')?.trim() ?? '';
    return inst.length === 0;
  } catch {
    return false;
  }
}

async function probeFwConfigJson(
  client: Pick<ImpClient, 'fetch'>,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<Readonly<Record<string, unknown>> | null> {
  const existing = fwConfigPromises.get(client);
  if (existing) return existing;
  let transient = false;
  const doFetch = fx ?? client.fetch.bind(client);
  const p = (async () => {
    try {
      const res = await doFetch('/config.json', { headers: { accept: 'application/json' }, cache: 'no-store' });
      if (res.status >= 500) { transient = true; return null; }
      if (!res.ok) return { stores: [] };
      const raw: unknown = await res.json().catch(() => null);
      return isRec(raw) ? raw : { stores: [] };
    } catch {
      transient = true;
      return null;
    }
  })();
  fwConfigPromises.set(client, p);
  const resolved = await p;
  if (transient) fwConfigPromises.delete(client);
  return resolved;
}

export async function resolveFlywheelDirectStore(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string; readonly directStore?: boolean | FlywheelDirectStoreConfig; readonly mode?: unknown },
  opts?: FlywheelDirectStoreConfig,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<FlywheelResolvedDirectStore | null> {
  const raw = opts ?? client.directStore;
  if (raw === false) return null;
  const cfg: FlywheelDirectStoreConfig = typeof raw === 'object' && raw ? raw : (raw === true ? { mode: 'direct' } : {});
  if (cfg.mode === 'legacy') return null;
  const clientBase = strOf(client.baseUrl).trim().replace(/\/+$/, '');
  const urlMatch = STORES_RE.exec(clientBase);
  const explicitBase = strOf(cfg.storeBaseUrl).trim().replace(/\/+$/, '');
  const principal = strOf(cfg.principal).trim() || null;
  const reqId = strOf(cfg.storeId).trim();
  const cacheRes = (r: FlywheelResolvedDirectStore): FlywheelResolvedDirectStore => {
    fwResolvedClients.set(client, r);
    return r;
  };
  if (cfg.mode === 'direct' && (explicitBase || cfg.autoDetect !== true)) {
    return cacheRes({ storeId: reqId || 'default', storeBaseUrl: explicitBase, principal });
  }
  if (client.mode === 'direct' && !cfg.autoDetect) {
    return cacheRes({ storeId: reqId || 'default', storeBaseUrl: explicitBase, principal });
  }
  if (explicitBase) {
    return cacheRes({ storeId: reqId || 'default', storeBaseUrl: explicitBase, principal });
  }
  if (urlMatch) {
    return cacheRes({ storeId: decodeURIComponent(urlMatch[1]!), storeBaseUrl: clientBase, principal });
  }
  const wantProbe = cfg.autoDetect === true || hasStaticShellMeta();
  if (!wantProbe) return fwResolvedClients.get(client) ?? null;
  const probed = await probeFwConfigJson(client, fx);
  if (!probed) return null;
  const stores = Array.isArray(probed['stores']) ? probed['stores'].filter(isRec) : [];
  if (stores.length === 0) {
    fwResolvedClients.set(client, null);
    return null;
  }
  const activeId = strOf(probed['activeStoreId']).trim();
  const targetId = reqId && reqId !== 'default' ? reqId : (activeId || reqId);
  const picked = (targetId ? stores.find((s) => strOf(s['id']).trim() === targetId) : null) ?? stores[0] ?? null;
  const pickedUrl = strOf(picked?.['url']).trim().replace(/\/+$/, '');
  if (!picked || !pickedUrl || pickedUrl.startsWith('//')) {
    fwResolvedClients.set(client, null);
    return null;
  }
  const probedPrincipal = strOf(probed['principal'] ?? probed['viewer']).trim() || null;
  return cacheRes({
    storeId: strOf(picked['id']).trim() || 'default',
    storeBaseUrl: pickedUrl,
    principal: principal ?? probedPrincipal,
  });
}

function fwV1Url(
  client: { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  tail: string,
): string {
  const clean = tail.replace(/^\/+/, '');
  const clientBase = strOf(client.baseUrl).trim().replace(/\/+$/, '');
  const prefix = ds.storeBaseUrl && !clientBase.endsWith(ds.storeBaseUrl) ? ds.storeBaseUrl : '';
  return `${prefix}${FW_V1_PREFIX}/${clean}`;
}

async function v1Call(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  endpoint: string,
  payload: Record<string, unknown>,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }> {
  const doFetch = fx ?? client.fetch.bind(client);
  const resp = await doFetch(fwV1Url(client, ds, endpoint), {
    method: 'POST',
    headers: { accept: 'application/json', 'content-type': 'application/json' },
    body: JSON.stringify(payload),
    ...(signal ? { signal } : {}),
  });
  const raw: unknown = await resp.json().catch(() => null);
  return { resp, data: isRec(raw) ? raw : {} };
}

function parseRawNode(rawItem: unknown): StoreRawNode | null {
  const item = isRec(rawItem) ? rawItem : null;
  if (!item) return null;
  const nr = isRec(item['node']) ? item['node'] : item;
  if (nr['deleted'] === true) return null;
  const id = strOf(nr['id']).trim();
  if (!id) return null;
  const parseEdges = (arr: unknown) => (Array.isArray(arr) ? arr : [])
    .filter(isRec)
    .map((e) => ({ src: strOf(e['src']), dst: strOf(e['dst']), kind: strOf(e['kind']) }))
    .filter((e) => e.src && e.dst && e.kind);
  return {
    id,
    owner: strOf(nr['owner']).trim(),
    tags: strArr(nr['tags']),
    body: isRec(nr['body']) ? nr['body'] : {},
    version: numOf(nr['version'], 1),
    updated_at: numOf(nr['updated_at'], 0),
    outEdges: parseEdges(item['out_edges']),
    inEdges: [],
  };
}

async function v1ReadNode(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  id: string,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly resp: Response; readonly resps: readonly Response[]; readonly node: StoreRawNode | null; readonly data: Record<string, unknown> }> {
  const { resp, data } = await v1Call(client, ds, 'read', { op: 'read', read: { Node: { id } } }, signal, fx);
  if (!resp.ok) return { resp, resps: [resp], node: null, data };
  const result = isRec(data['result']) ? data['result'] : {};
  const node = isRec(result['Node']) ? parseRawNode(result['Node']) : null;
  return { resp, resps: [resp], node, data };
}

async function v1QueryNodes(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  tags: readonly string[],
  signal?: AbortSignal,
  limit = 200,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly resp: Response; readonly resps: readonly Response[]; readonly nodes: readonly StoreRawNode[]; readonly data: Record<string, unknown> }> {
  const clamped = Math.max(1, Math.min(200, Math.trunc(limit)));
  const out: StoreRawNode[] = [];
  const resps: Response[] = [];
  const primary = tags[0] ?? '';
  if (!primary) return { resp: jsonResp(200, {}), resps, nodes: out, data: {} };
  const reqTags = tags.slice(1);
  let beforeTs: number | undefined;
  let beforeId: string | undefined;
  let lastResp!: Response;
  let lastData: Record<string, unknown> = {};
  for (let p = 0; p < 8; p++) {
    const { resp, data } = await v1Call(client, ds, 'query', {
      op: 'tagged_page',
      query: {
        tag: primary,
        ...(reqTags.length > 0 ? { require_tags: reqTags } : {}),
        limit: clamped,
        include_out_edges: true,
        ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
        ...(beforeId ? { before_id: beforeId } : {}),
      },
    }, signal, fx);
    lastResp = resp;
    lastData = data;
    resps.push(resp);
    if (!resp.ok) return { resp, resps, nodes: out, data };
    const result = isRec(data['result']) ? data['result'] : {};
    const items = Array.isArray(result['items']) ? result['items'] : [];
    for (const it of items) {
      const n = parseRawNode(it);
      if (n) out.push(n);
    }
    const nextTs = typeof result['next_before_ts'] === 'number' && Number.isFinite(result['next_before_ts']) ? result['next_before_ts'] : undefined;
    const nextId = strOf(result['next_before_id']).trim() || undefined;
    if (result['exhausted'] === true || items.length < clamped || (nextTs === undefined && !nextId)) break;
    beforeTs = nextTs;
    beforeId = nextId;
  }
  return { resp: lastResp, resps, nodes: out, data: lastData };
}

export async function probeFlywheelDirectOp(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  clientOpId: string,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<FlywheelDirectOpStatus & { readonly httpStatus?: number }> {
  const doFetch = fx ?? client.fetch.bind(client);
  const resp = await doFetch(fwV1Url(client, ds, `ops/${encodeURIComponent(clientOpId)}`), {
    method: 'GET',
    headers: { accept: 'application/json' },
    ...(signal ? { signal } : {}),
  });
  const parsed: unknown = await resp.json().catch(() => null);
  const raw = isRec(parsed) ? parsed : {};
  if (resp.status === 404) return { status: 'not_found', committed: false, httpStatus: 404 };
  if (resp.status === 409 && raw['code'] === 'E_OP_UNKNOWN') {
    return {
      status: 'unknown',
      committed: false,
      code: 'E_OP_UNKNOWN',
      httpStatus: 409,
      ...(typeof raw['error'] === 'string' ? { error: raw['error'] } : {}),
    };
  }
  if (!resp.ok) {
    return {
      status: 'unknown',
      committed: false,
      httpStatus: resp.status,
      code: strOf(raw['code'], 'http_error'),
      error: strOf(raw['error'], `HTTP ${resp.status}`),
    };
  }
  const rec = isRec(raw['record']) ? raw['record'] : raw;
  const st = rec['status'];
  const status: FlywheelDirectOpStatus['status'] =
    st === 'pending' || st === 'committed' || st === 'rejected' || st === 'unknown' ? st : 'unknown';
  return {
    status,
    committed: status === 'committed',
    httpStatus: resp.status,
    ...(typeof rec['seq'] === 'number' ? { headSeq: rec['seq'] } : {}),
    ...(typeof rec['code'] === 'string' ? { code: rec['code'] } : {}),
    ...(typeof rec['error'] === 'string' ? { error: rec['error'] } : {}),
  };
}

function bindingStatusFromNode(n: StoreRawNode): 'pending' | 'accepted' | 'deferred' | 'rejected' | 'resolved' {
  const ep = strOf(n.body['execution_phase']).trim().toLowerCase();
  if (n.tags.includes('phase:landed') || n.tags.includes('phase:cancelled') || ep === 'landed' || ep === 'cancelled' || ep === 'canceled') {
    return 'resolved';
  }
  for (const t of n.tags) {
    if (t.startsWith('triage:')) {
      const s = t.slice(7).toLowerCase();
      if (s === 'pending' || s === 'accepted' || s === 'deferred' || s === 'rejected' || s === 'resolved') return s;
    }
  }
  const rawTs = n.body['triage_state'];
  const ts = (isRec(rawTs) ? strOf(rawTs['state']) : strOf(rawTs)).trim().toLowerCase();
  if (ts === 'pending' || ts === 'accepted' || ts === 'deferred' || ts === 'rejected' || ts === 'resolved') return ts;
  const bs = strOf(n.body['status']).toLowerCase();
  if (bs === 'pending' || bs === 'accepted' || bs === 'deferred' || bs === 'rejected' || bs === 'resolved') return bs;
  return 'pending';
}

interface ProjectedBindingRow {
  readonly binding_id: string;
  readonly source_id: string;
  readonly source_name?: string;
  readonly source_kind?: string;
  readonly source_label: string;
  readonly source_ref: string;
  readonly item_kind: string;
  readonly title: string;
  readonly summary: string;
  readonly severity: string;
  readonly priority: number;
  readonly executor: string;
  readonly verdict: string;
  readonly triage_status?: string;
  readonly expected_revision: string;
  readonly revision_fingerprint?: string;
  readonly author?: string;
  readonly trusted_author?: boolean;
  readonly labels?: readonly string[];
  readonly file_scopes?: readonly string[];
  readonly task_id?: string;
  readonly task_status?: string;
  readonly reason?: string;
  readonly deferred_until_ms?: number;
  readonly context?: Record<string, unknown>;
  readonly metadata?: Record<string, unknown>;
  readonly updated_at_ms: number;
}

function bindingRevFromNode(n: StoreRawNode): string {
  return strOf(n.body['revision'], strOf(n.body['source_revision'], strOf(n.body['revision_fingerprint'], String(n.version))));
}

function isFeatureMapRow(f: ProjectedBindingRow): boolean {
  const sid = f.source_id.trim().toLowerCase();
  return f.source_kind === 'feature_map' || f.item_kind.toLowerCase() === 'feature_map_gap' || sid === 'feature_map' || sid.startsWith('feature_map:');
}

function matchesSourceFilter(f: ProjectedBindingRow, rawFilter: string): boolean {
  const want = rawFilter.trim().toLowerCase();
  if (!want || want === 'all') return true;
  const sid = f.source_id.trim().toLowerCase();
  if (want === 'feature_map') return isFeatureMapRow(f);
  if (want === 'health') return sid === 'health' || sid.startsWith('health:');
  if (want === 'self') return sid === 'self' || sid === 'health' || sid === 'shift_left' || sid.startsWith('health:');
  return sid === want;
}

function mapBindingToTriageRow(n: StoreRawNode): ProjectedBindingRow {
  const b = n.body;
  const st = bindingStatusFromNode(n);
  const verdict = strOf(b['verdict'], st === 'pending' ? 'pending' : st);
  const meta = isRec(b['metadata']) ? b['metadata'] : null;
  const rawIk = b['item_kind'];
  const itemKind = isRec(rawIk) ? strOf(rawIk['custom'], 'finding') : strOf(rawIk, 'finding');
  const sourceId = strOf(b['source_id'], strOf(b['source_name'], strOf(b['source'], 'flywheel')));
  const metaKind = meta ? strOf(meta['source_kind']).trim().toLowerCase() : '';
  const isFm = metaKind === 'feature_map' || itemKind.toLowerCase() === 'feature_map_gap' || sourceId.toLowerCase() === 'feature_map';
  const sourceKind = isFm ? 'feature_map' : (metaKind || undefined);
  const defaultLabel = isFm ? 'Feature Map' : strOf(b['source_name'], strOf(b['source'], 'Flywheel'));
  const rev = bindingRevFromNode(n);
  const strList = (v: unknown): string[] | undefined =>
    Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : undefined;
  const labels = strList(b['labels']);
  const fileScopes = strList(b['file_scopes']);
  const isAutoRes = st === 'resolved' && (meta?.['feature_map_resolved'] === true || meta?.['health_resolved'] === true);
  return {
    binding_id: strOf(b['binding_id'], n.id),
    source_id: sourceId,
    ...(typeof b['source_name'] === 'string' ? { source_name: b['source_name'] } : {}),
    ...(sourceKind ? { source_kind: sourceKind } : {}),
    source_label: strOf(b['source_label'], defaultLabel),
    source_ref: strOf(b['source_ref'], meta ? strOf(meta['manifest_ref']) : ''),
    item_kind: itemKind,
    title: strOf(b['title'], n.id),
    summary: strOf(b['summary'], strOf(b['body'])),
    severity: strOf(b['severity'], 'medium'),
    priority: numOf(b['priority'], 2),
    executor: strOf(b['executor'], strOf(b['executor_name'], 'impromptu')),
    verdict,
    triage_status: isAutoRes ? 'auto_resolved' : st,
    expected_revision: rev,
    ...(typeof b['revision_fingerprint'] === 'string' ? { revision_fingerprint: b['revision_fingerprint'] } : {}),
    ...(typeof b['author'] === 'string' ? { author: b['author'] } : {}),
    ...(typeof b['trusted_author'] === 'boolean' ? { trusted_author: b['trusted_author'] } : {}),
    ...(labels ? { labels } : {}),
    ...(fileScopes ? { file_scopes: fileScopes } : {}),
    ...(typeof b['task_id'] === 'string' ? { task_id: b['task_id'] } : {}),
    ...(typeof b['task_status'] === 'string' ? { task_status: b['task_status'] } : {}),
    ...(typeof b['decision_reason'] === 'string' ? { reason: b['decision_reason'] } : {}),
    ...(typeof b['snoozed_until_ms'] === 'number' ? { deferred_until_ms: b['snoozed_until_ms'], snoozed_until_ms: b['snoozed_until_ms'] } : {}),
    ...(typeof b['deferred_until_ms'] === 'number' ? { deferred_until_ms: b['deferred_until_ms'] } : {}),
    ...(typeof b['until_ms'] === 'number' ? { deferred_until_ms: b['until_ms'] } : {}),
    ...(isRec(b['context']) ? { context: b['context'] } : {}),
    ...(meta ? { metadata: meta } : {}),
    updated_at_ms: numOf(b['updated_at_ms'], n.updated_at),
  };
}

function mapTaskNodeToRawRecord(n: StoreRawNode): Record<string, unknown> {
  const b = n.body;
  const statusTag = n.tags.find((t) => t.startsWith('status:'))?.slice(7) ?? '';
  const status = strOf(b['status'], statusTag || 'todo');
  const prioTag = n.tags.find((t) => t.startsWith('priority:'))?.slice(9);
  const parsedPrio = prioTag !== undefined ? Number(prioTag) : Number.NaN;
  const priority = typeof b['priority'] === 'number' ? b['priority'] : (Number.isFinite(parsedPrio) ? parsedPrio : 2);
  const waitingOn = Array.isArray(b['waiting_on']) ? b['waiting_on'] : [];
  const waitingTargets = waitingOn
    .filter(isRec)
    .map((w) => strOf(w['target']))
    .filter(Boolean);
  for (const t of n.tags) {
    if (t.startsWith('waiting:') && !waitingTargets.includes(t.slice(8))) waitingTargets.push(t.slice(8));
  }
  return {
    id: n.id,
    version: n.version,
    title: strOf(b['title'], n.id),
    status,
    priority,
    ...(typeof b['owner'] === 'string' ? { owner: b['owner'] } : typeof b['assignee'] === 'string' ? { owner: b['assignee'] } : {}),
    ...(typeof b['channel'] === 'string' ? { channel: b['channel'] } : {}),
    ...(typeof b['description'] === 'string' ? { description: b['description'] } : {}),
    ...(typeof b['submitted_cl'] === 'string' ? { submitted_cl: b['submitted_cl'] } : {}),
    ...(typeof b['parked_reason'] === 'string' ? { parked_reason: b['parked_reason'] } : {}),
    ...(typeof b['snoozed_until_ms'] === 'number' ? { snoozed_until_ms: b['snoozed_until_ms'] } : {}),
    ...(waitingTargets.length ? { waiting_on: waitingTargets, waiting_on_viewer: waitingTargets.some((w) => w.startsWith('human:')) } : {}),
    tags: n.tags.filter((t) => !t.startsWith('status:') && !t.startsWith('priority:')),
    updated_at_ms: numOf(b['updated_at_ms'], n.updated_at),
  };
}

function projectDashboardFromNodes(
  bindings: readonly StoreRawNode[],
  tasks: readonly StoreRawNode[],
  healthSnaps: readonly StoreRawNode[],
  trainNode: StoreRawNode | null,
  pauseNode: StoreRawNode | null,
  windowId: string,
  executorFilter: string,
  sourceFilter: string,
): FlywheelDashboardData {
  const now = Date.now();
  const attention_items: FlywheelAttentionItem[] = [];
  const srcMap = new Map<string, {
    id: string; label: string; kind?: string; executor: string;
    pending_count: number; active_count: number; landed_count: number;
  }>();
  let pending = 0, accepted = 0, deferred = 0, rejected = 0;
  for (const bn of bindings) {
    const f = mapBindingToTriageRow(bn);
    const st = bindingStatusFromNode(bn);
    const sk = f.source_id.trim().toLowerCase();
    if (sk) {
      let entry = srcMap.get(sk);
      if (!entry) {
        entry = {
          id: f.source_id,
          label: f.source_label,
          ...(f.source_kind ? { kind: f.source_kind } : {}),
          executor: f.executor,
          pending_count: 0,
          active_count: 0,
          landed_count: 0,
        };
        srcMap.set(sk, entry);
      }
      if (st === 'pending') entry.pending_count += 1;
      else if (st === 'accepted') entry.active_count += 1;
      else if (st === 'resolved') entry.landed_count += 1;
    }
    if (!matchesSourceFilter(f, sourceFilter)) continue;
    if (st === 'pending') {
      pending += 1;
      attention_items.push({
        subject: f.binding_id,
        kind: 'triage' as FlywheelAttentionKind,
        severity: f.priority <= 1 ? 'blocking' : 'action_needed',
        priority: f.priority,
        title: f.title,
        detail: f.summary,
        blocks_count: 0,
        age_ms: Math.max(0, now - f.updated_at_ms),
        primary_action: 'triage',
        binding_id: f.binding_id,
        source_id: f.source_id,
        source_label: f.source_label,
        executor_id: f.executor,
        expected_revision: f.expected_revision,
        ...(f.task_id ? { task_id: f.task_id } : {}),
      });
    } else if (st === 'accepted') accepted += 1;
    else if (st === 'deferred') deferred += 1;
    else if (st === 'rejected') rejected += 1;
  }
  let activeTasks = 0, blockedTasks = 0, parkedTasks = 0;
  for (const tn of tasks) {
    const d = mapTaskNodeToRawRecord(tn);
    const status = strOf(d['status'], 'todo');
    if (status === 'done' || status === 'archived') continue;
    activeTasks += 1;
    if (status === 'blocked') blockedTasks += 1;
    if (typeof d['parked_reason'] === 'string' && d['parked_reason']) parkedTasks += 1;
    const waitList = Array.isArray(d['waiting_on']) ? d['waiting_on'].filter((x): x is string => typeof x === 'string') : [];
    const hasHumanWait = waitList.some((w) => w.startsWith('human:'));
    if (hasHumanWait) {
      const prio = numOf(d['priority'], 2);
      const upd = numOf(d['updated_at_ms'], now);
      attention_items.push({
        subject: tn.id,
        kind: 'waiting' as FlywheelAttentionKind,
        severity: prio <= 1 ? 'blocking' : 'action_needed',
        priority: prio,
        title: strOf(d['title'], tn.id),
        detail: strOf(d['description']),
        blocks_count: 0,
        age_ms: Math.max(0, now - upd),
        primary_action: 'unblock',
        task_id: tn.id,
        task_version: tn.version,
        raw_status: status,
      });
    }
  }
  let healthSuitesFailing = 0;
  for (const hs of healthSnaps) {
    const st = strOf(hs.body['last_status']).toLowerCase();
    if (st === 'fail' || st === 'error') healthSuitesFailing += 1;
  }
  const healthOv = summarizeHealthOverview(healthSnaps.map((s) => mapHealthSuiteNode(s, false)));
  const trainRev = numOf(trainNode?.body['last_promoted_rev'], 0);
  const dispatchPaused = pauseNode?.body['paused'] === true || pauseNode?.tags.includes('status:paused') === true;
  const dash = {
    window: windowId,
    executor: executorFilter,
    source: sourceFilter,
    now_ms: now,
    items: [],
    stages: [],
    pressure_series: { bucket_ms: 3_600_000, buckets: [] },
    throughput_series: { bucket_ms: 3_600_000, buckets: [] },
    summary: {
      needs_you_count: attention_items.length,
      pending_triage_count: pending,
      active_tasks_count: activeTasks,
      blocked_tasks_count: blockedTasks,
      parked_tasks_count: parkedTasks,
      health_failing_count: healthSuitesFailing,
    },
    triage_counts: {
      pending,
      accepted,
      deferred,
      rejected,
      snoozed: deferred,
      dismissed: rejected,
    },
    attention_items,
    control_state: {
      dispatch_paused: dispatchPaused,
      train_paused: trainNode?.body['paused'] === true,
      live_revision: trainRev || undefined,
    },
    sources: [...srcMap.values()],
    executors: [],
  } as unknown as FlywheelDashboardData;
  return {
    ...dash,
    verdict: {
      ...resolveFlywheelVerdict(dash),
      active_suites_count: healthOv.active.length,
      clean_suites_count: healthOv.passingCount,
    },
  };
}

function mapHealthSuiteNode(n: StoreRawNode, isArchived: boolean): FlywheelHealthSuite {
  const b = n.body;
  return {
    suite_id: strOf(b['suite_id'], n.id.replace(/^flywheel_health_snapshot(?:_archived)?:/, '')),
    label: strOf(b['label'], strOf(b['suite_id'], n.id)),
    kind: (strOf(b['kind'], 'static') as FlywheelHealthSuite['kind']),
    gate: (strOf(b['gate'], 'triage') as FlywheelHealthSuite['gate']),
    last_status: (strOf(b['last_status'], 'pass') as FlywheelHealthSuite['last_status']),
    display_status: (strOf(b['display_status'], strOf(b['last_status'], 'pass')) as FlywheelHealthSuite['display_status']),
    ratchet_ok: b['ratchet_ok'] !== false,
    last_run_at_ms: numOf(b['last_run_at_ms'], n.updated_at || null as unknown as number),
    ...(typeof b['last_promoted_rev'] === 'number' ? { last_promoted_rev: b['last_promoted_rev'] } : {}),
    metrics: Array.isArray(b['metrics']) ? b['metrics'] as FlywheelHealthSuite['metrics'] : [],
    open_violations: Array.isArray(b['open_violations']) ? b['open_violations'] as FlywheelHealthSuite['open_violations'] : [],
    history: Array.isArray(b['history']) ? b['history'] as FlywheelHealthSuite['history'] : [],
    ...(isArchived ? { retired: true } : {}),
  } as FlywheelHealthSuite;
}

function projectHealthFromNodes(
  snaps: readonly StoreRawNode[],
  archived: readonly StoreRawNode[],
  bindings: readonly StoreRawNode[],
  trainNode: StoreRawNode | null,
): FlywheelHealthData {
  const openTriage = bindings.filter((b) => bindingStatusFromNode(b) === 'pending').length;
  const liveRev = numOf(trainNode?.body['last_promoted_rev'], 0) || null;
  return {
    now_ms: Date.now(),
    suites: [
      ...snaps.map((s) => mapHealthSuiteNode(s, false)),
      ...archived.map((s) => mapHealthSuiteNode(s, true)),
    ],
    open_triage_count: openTriage,
    live_revision: liveRev,
  } as unknown as FlywheelHealthData;
}

function jsonResp(status: number, body: unknown, extraHeaders?: Readonly<Record<string, string>>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...extraHeaders },
  });
}

function stripEtagQuotes(raw: string): string | null {
  const t = raw.trim();
  const q = t.startsWith('W/') ? t.slice(2) : t;
  if (q.length < 2 || q[0] !== '"' || q[q.length - 1] !== '"') return null;
  const inner = q.slice(1, -1);
  return inner.length > 0 && !inner.includes('"') ? inner : null;
}

function splitEtagList(raw: string): string[] {
  const out: string[] = [];
  let start = 0;
  let inQuotes = false;
  for (let i = 0; i < raw.length; i++) {
    const ch = raw[i];
    if (ch === '"') inQuotes = !inQuotes;
    else if (ch === ',' && !inQuotes) {
      out.push(raw.slice(start, i));
      start = i + 1;
    }
  }
  out.push(raw.slice(start));
  return out;
}

function ifNoneMatchMatches(inm: string | null | undefined, currentEtag: string | null): boolean {
  if (!inm || !currentEtag) return false;
  const target = stripEtagQuotes(currentEtag);
  if (!target) return false;
  for (const cand of splitEtagList(inm)) {
    if (stripEtagQuotes(cand) === target) return true;
  }
  return false;
}

function canonicalQueryParams(sp: URLSearchParams, defaults: Record<string, string> = {}): Record<string, string | string[]> {
  const out: Record<string, string | string[]> = { ...defaults };
  for (const k of [...new Set(sp.keys())].sort()) {
    const vals = sp.getAll(k);
    out[k] = vals.length === 1 ? vals[0]! : vals;
  }
  return out;
}

interface CompositeEtagMeta {
  readonly etag: string | null;
  readonly headers: Readonly<Record<string, string>>;
}

async function deriveCompositeMeta(
  route: string,
  params: Record<string, unknown>,
  storeId: string,
  groups: readonly (readonly Response[])[],
): Promise<CompositeEtagMeta> {
  if (groups.length === 0) return { etag: null, headers: {} };
  const groupedEtags: string[][] = [];
  let totalResps = 0;
  let noStore = false;
  let missingEtag = false;
  let mismatch = false;
  let revEpoch: string | null = null;
  let storeUid: string | null = null;
  let schemaVersion: string | null = null;
  let maxSeq: number | null = null;

  for (const resps of groups) {
    if (resps.length === 0) {
      missingEtag = true;
      groupedEtags.push([]);
      continue;
    }
    const pageEtags: string[] = [];
    for (const r of resps) {
      totalResps += 1;
      const h = r.headers;
      const cc = h.get('cache-control') ?? '';
      if (cc.split(',').some((d) => d.trim().toLowerCase() === 'no-store')) noStore = true;
      const rawEt = h.get('etag');
      const inner = rawEt ? stripEtagQuotes(rawEt) : null;
      if (!inner) missingEtag = true;
      else pageEtags.push(`W/"${inner}"`);

      const ep = h.get('x-imp-rev-epoch')?.trim() ?? '';
      const uid = h.get('x-imp-store-uid')?.trim() ?? '';
      const sv = h.get('x-imp-store-schema-version')?.trim() ?? '';
      if (revEpoch === null) {
        revEpoch = ep;
        storeUid = uid;
        schemaVersion = sv;
      } else if (ep !== revEpoch || uid !== storeUid || sv !== schemaVersion) {
        mismatch = true;
      }

      const seqRaw = h.get('x-imp-store-seq')?.trim() ?? '';
      if (/^\d+$/.test(seqRaw)) {
        const seq = Number(seqRaw);
        if (Number.isSafeInteger(seq) && (maxSeq === null || seq > maxSeq)) maxSeq = seq;
      }
    }
    groupedEtags.push(pageEtags);
  }

  if (noStore) return { etag: null, headers: { 'cache-control': 'no-store' } };
  if (totalResps === 0 || missingEtag || mismatch) return { etag: null, headers: {} };

  const digest = await sha256HexCanonicalJson({
    v: 1,
    route,
    params,
    storeId,
    revEpoch,
    storeUid,
    schemaVersion,
    etags: groupedEtags,
  });
  const etag = `W/"fw:${digest.slice(0, 32)}"`;
  const headers: Record<string, string> = {
    etag,
    'cache-control': 'private, no-cache',
  };
  if (revEpoch) headers['x-imp-rev-epoch'] = revEpoch;
  if (storeUid) headers['x-imp-store-uid'] = storeUid;
  if (schemaVersion) headers['x-imp-store-schema-version'] = schemaVersion;
  if (maxSeq !== null) headers['x-imp-store-seq'] = String(maxSeq);
  return { etag, headers };
}

async function resolveFwPrincipal(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly principal?: string; readonly errResp?: Response; readonly errData?: Record<string, unknown> }> {
  if (ds.principal) return { principal: ds.principal.includes(':') ? ds.principal : `human:${ds.principal}` };
  const hit = fwResolvedPrincipals.get(client);
  if (hit) return { principal: hit };
  const clientBase = strOf(client.baseUrl).trim().replace(/\/+$/, '');
  const prefix = ds.storeBaseUrl && !clientBase.endsWith(ds.storeBaseUrl) ? ds.storeBaseUrl : '';
  const doFetch = fx ?? client.fetch.bind(client);
  const res = await doFetch(`${prefix}/api/auth/status`, { headers: { accept: 'application/json' }, cache: 'no-store', ...(signal ? { signal } : {}) });
  const raw: unknown = await res.json().catch(() => null);
  const data = isRec(raw) ? raw : {};
  if (res.status === 401 || res.status === 403) return { errResp: jsonResp(res.status, data), errData: data };
  const p = res.ok ? strOf(data['principal']).trim() : '';
  if (p) {
    const norm = p.includes(':') ? p : `human:${p}`;
    fwResolvedPrincipals.set(client, norm);
    return { principal: norm };
  }
  const errBody = { ok: false, code: 'E_PRINCIPAL_UNKNOWN', error: 'Authenticated principal unavailable for one-way approval.' };
  return { errResp: jsonResp(403, errBody), errData: errBody };
}

function mkFwVerbTransport(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
) {
  let out: { readonly resp: Response; readonly data: Record<string, unknown> } | null = null;
  const transport: ProtocolVerbTransport = {
    async commit(req, sig) {
      out = await v1Call(client, ds, 'commit', { preconditions: req.preconditions, ops: req.ops, client_op_id: req.clientOpId }, sig);
      if (out.resp.ok) return { ok: true, headSeq: numOf(out.data['head_seq'], 0), ...(out.data['deduped'] === true ? { deduplicated: true } : {}) };
      const st = out.resp.status;
      return {
        ok: false,
        kind: st === 409 ? 'precondition' : st === 403 ? 'permission' : st === 400 ? 'validation' : 'backend',
        code: strOf(out.data['code'], `HTTP_${st}`),
        message: strOf(out.data['error'], `HTTP ${st}`),
        sent: true,
      };
    },
    async read(_s, q, sig) {
      const r = q.kind === 'node' ? await v1ReadNode(client, ds, q.id, sig) : null;
      return { kind: 'node', node: r?.node ?? null, asOfSeq: 0 } as never;
    },
  };
  return { transport, getOut: () => out };
}

interface FwCallOutcome {
  readonly resp: Response;
  readonly data: Record<string, unknown>;
}

const FW_LEAD_TIMEOUT_MS = 15_000;

/**
 * Waits for the lead to finish a committed command: `null` once it succeeded (or, with `startedIsOk`, is
 * running), else the failure to show. A command nobody claimed is withdrawn so it can't run later.
 */
async function fwLeadFailure(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  commandId: `cmd:${string}`,
  clientOpId: string,
  sig: AbortSignal,
  startedIsOk = false,
): Promise<FwCallOutcome | null> {
  const fail = (status: number, code: string, error: string): FwCallOutcome => {
    const data = { ok: false, code, error };
    return { resp: jsonResp(status, data), data };
  };
  try {
    const out = await awaitCommandResult(mkFwVerbTransport(client, ds).transport as Parameters<typeof awaitCommandResult>[0], ds.storeId || 'default', commandId, sig, { timeoutMs: FW_LEAD_TIMEOUT_MS });
    if (out.status === 'succeeded') return null;
    const err = isRec(out.error) ? out.error : {};
    const details = isRec(err['details']) ? err['details'] : {};
    const st = numOf(details['status'], 0);
    return fail(st >= 400 && st < 600 ? st : 400, strOf(err['code'], 'E_LEAD_FAILED'), `The lead couldn't do this: ${strOf(err['message'], out.status)}`);
  } catch (err: unknown) {
    if (sig.aborted || (err as { code?: unknown } | null)?.code !== 'E_COMMAND_TIMEOUT') throw err;
    const cmd = (await v1ReadNode(client, ds, commandId, sig)).node;
    if (cmd?.tags.includes('status:queued') && (await v1Call(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: cmd.id, expected: cmd.version } }],
      ops: [{ DeleteNode: { id: cmd.id } }],
      client_op_id: `${clientOpId}-withdraw`,
    }, sig)).resp.ok) return fail(504, 'E_COMMAND_TIMEOUT', 'No lead agent picked this up, so nothing changed. Check that the lead is running.');
    return startedIsOk ? null : fail(504, 'E_COMMAND_TIMEOUT', 'The lead did not finish in time. Refresh to see the current state.');
  }
}

async function dispatchFwCommand(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  op: string,
  door: 'two_way' | 'one_way',
  params: Record<string, unknown>,
  clientOpId: string,
  extraOps: readonly Record<string, unknown>[] = [],
  preconditions: readonly Record<string, unknown>[] = [],
  signal?: AbortSignal,
  /** The co-committed `extraOps` already did what was asked, so the lead's outcome can't change the answer. */
  coCommitted = false,
): Promise<FwCallOutcome> {
  let normPrincipal = '';
  if (door === 'one_way') {
    const pr = await resolveFwPrincipal(client, ds, signal);
    if (!pr.principal) return { resp: pr.errResp!, data: pr.errData! };
    normPrincipal = pr.principal;
  }
  let outResp!: { readonly resp: Response; readonly data: Record<string, unknown> };
  const transport: CommandCommitTransport = {
    async commit(req, sig) {
      outResp = await v1Call(client, ds, 'commit', {
        preconditions: req.preconditions,
        ops: req.ops,
        client_op_id: req.clientOpId,
      }, sig);
      return outResp.resp.ok
        ? { ok: true, headSeq: numOf(outResp.data['head_seq'], 0) }
        : { ok: false, kind: 'backend', message: strOf(outResp.data['error'], `HTTP ${outResp.resp.status}`), sent: true };
    },
  };
  const abort = signal ?? new AbortController().signal;
  const sent = await dispatchCommand(transport, {
    storeId: ds.storeId || 'default',
    op,
    door,
    params: params as JsonObject,
    clientOpId,
    // `task.decide` has no command handler: its write is the co-committed `extraOps`, so leave it unclaimed.
    assignee: op === 'task.decide' ? 'agent:flywheel' : 'agent:lead',
    preconditions: preconditions as readonly Precondition[],
    extraOps: extraOps as readonly CommitOp[],
    ...(door === 'one_way' ? { approval: { approvedBy: normPrincipal } } : {}),
  }, abort);
  if (!outResp.resp.ok || coCommitted) return outResp;
  return (await fwLeadFailure(client, ds, sent.commandId, clientOpId, abort, op === 'flywheel.health.run')) ?? outResp;
}

export async function flywheelDirectGet(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string; readonly directStore?: boolean | FlywheelDirectStoreConfig; readonly mode?: unknown },
  url: string,
  sig: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
  ifNoneMatch?: string | null,
): Promise<FlywheelDirectGetResult | null> {
  const ds = await resolveFlywheelDirectStore(client, undefined, fx);
  if (!ds) return null;
  const parsedUrl = new URL(url, 'http://localhost');
  const path = parsedUrl.pathname;
  const sentEtag = ifNoneMatch?.trim() || null;

  if (path === '/api/flywheel/dashboard') {
    const [bRes, tRes, hRes, trainRes, pauseRes] = await Promise.all([
      v1QueryNodes(client, ds, ['flywheel_binding'], sig, 200, fx),
      v1QueryNodes(client, ds, ['task'], sig, 200, fx),
      v1QueryNodes(client, ds, ['flywheel_health_snapshot'], sig, 200, fx),
      v1ReadNode(client, ds, 'state:store:flywheel.promote_train.state', sig, fx),
      v1ReadNode(client, ds, 'policy:swarm.task_dispatch.pause', sig, fx),
    ]);
    const subs = [bRes, tRes, hRes, trainRes, pauseRes];
    for (const r of subs) {
      if (!r.resp.ok) return { status: r.resp.status, ok: false, etag: null, sentEtag, body: r.data, fallback: null };
    }
    const windowId = parsedUrl.searchParams.get('window') ?? '24h';
    const executorFilter = parsedUrl.searchParams.get('executor') ?? 'all';
    const sourceFilter = parsedUrl.searchParams.get('source') ?? 'all';
    const params = canonicalQueryParams(parsedUrl.searchParams, { window: windowId, executor: executorFilter, source: sourceFilter });
    const meta = await deriveCompositeMeta(path, params, ds.storeId, subs.map((r) => r.resps));
    if (ifNoneMatchMatches(sentEtag, meta.etag)) {
      return { status: 304, ok: false, etag: meta.etag, sentEtag, body: null, fallback: null, headers: meta.headers };
    }
    return {
      status: 200,
      ok: true,
      etag: meta.etag,
      sentEtag,
      body: projectDashboardFromNodes(bRes.nodes, tRes.nodes, hRes.nodes, trainRes.node, pauseRes.node, windowId, executorFilter, sourceFilter),
      fallback: null,
      headers: meta.headers,
    };
  }
  if (path === '/api/flywheel/health') {
    const [sRes, aRes, bRes, trainRes] = await Promise.all([
      v1QueryNodes(client, ds, ['flywheel_health_snapshot'], sig, 200, fx),
      v1QueryNodes(client, ds, ['flywheel_health_snapshot_archived'], sig, 200, fx),
      v1QueryNodes(client, ds, ['flywheel_binding'], sig, 200, fx),
      v1ReadNode(client, ds, 'state:store:flywheel.promote_train.state', sig, fx),
    ]);
    const subs = [sRes, aRes, bRes, trainRes];
    for (const r of subs) {
      if (!r.resp.ok) return { status: r.resp.status, ok: false, etag: null, sentEtag, body: r.data, fallback: null };
    }
    const meta = await deriveCompositeMeta(path, canonicalQueryParams(parsedUrl.searchParams), ds.storeId, subs.map((r) => r.resps));
    if (ifNoneMatchMatches(sentEtag, meta.etag)) {
      return { status: 304, ok: false, etag: meta.etag, sentEtag, body: null, fallback: null, headers: meta.headers };
    }
    return {
      status: 200,
      ok: true,
      etag: meta.etag,
      sentEtag,
      body: projectHealthFromNodes(sRes.nodes, aRes.nodes, bRes.nodes, trainRes.node),
      fallback: null,
      headers: meta.headers,
    };
  }
  if (path === '/api/flywheel/triage') {
    const wantStatus = (parsedUrl.searchParams.get('status') ?? 'all').toLowerCase();
    const wantSource = (parsedUrl.searchParams.get('source') ?? 'all').trim().toLowerCase();
    const bRes = await v1QueryNodes(client, ds, ['flywheel_binding'], sig, 200, fx);
    if (!bRes.resp.ok) return { status: bRes.resp.status, ok: false, etag: null, sentEtag, body: bRes.data, fallback: null };
    const meta = await deriveCompositeMeta(path, canonicalQueryParams(parsedUrl.searchParams, { status: wantStatus, ...(wantSource !== 'all' ? { source: wantSource } : {}) }), ds.storeId, [bRes.resps]);
    if (ifNoneMatchMatches(sentEtag, meta.etag)) {
      return { status: 304, ok: false, etag: meta.etag, sentEtag, body: null, fallback: null, headers: meta.headers };
    }
    const now = Date.now();
    const matched = wantStatus === 'all' ? bRes.nodes : bRes.nodes.filter((n) => {
      const st = bindingStatusFromNode(n);
      if (wantStatus === 'pending' && numOf(n.body['snoozed_until_ms'], 0) > now) return false;
      return wantStatus === 'resolved' ? (st === 'accepted' || st === 'rejected' || st === 'resolved') : st === wantStatus;
    });
    const items = matched.map(mapBindingToTriageRow).filter((f) => matchesSourceFilter(f, wantSource));
    return { status: 200, ok: true, etag: meta.etag, sentEtag, body: { ok: true, items, total: items.length }, fallback: null, headers: meta.headers };
  }
  if (path.startsWith('/api/tasks/')) {
    const taskId = decodeURIComponent(path.slice('/api/tasks/'.length).split('/')[0] ?? '');
    const tRes = await v1ReadNode(client, ds, taskId, sig, fx);
    if (!tRes.resp.ok) return { status: tRes.resp.status, ok: false, etag: null, sentEtag, body: tRes.data, fallback: null };
    if (!tRes.node) return { status: 404, ok: false, etag: null, sentEtag, body: { error: `Task '${taskId}' not found` }, fallback: null };
    const meta = await deriveCompositeMeta(path, canonicalQueryParams(parsedUrl.searchParams), ds.storeId, [tRes.resps]);
    if (ifNoneMatchMatches(sentEtag, meta.etag)) {
      return { status: 304, ok: false, etag: meta.etag, sentEtag, body: null, fallback: null, headers: meta.headers };
    }
    return { status: 200, ok: true, etag: meta.etag, sentEtag, body: { ok: true, task: mapTaskNodeToRawRecord(tRes.node) }, fallback: null, headers: meta.headers };
  }
  if (path.startsWith('/api/ops/')) {
    const opId = decodeURIComponent(path.slice('/api/ops/'.length));
    const probed = await probeFlywheelDirectOp(client, ds, opId, sig, fx);
    const httpStatus = probed.httpStatus ?? (probed.status === 'unknown' ? 409 : probed.status === 'not_found' ? 404 : 200);
    return { status: httpStatus, ok: probed.committed, etag: null, sentEtag: null, body: probed, fallback: null };
  }
  return { status: 404, ok: false, etag: null, sentEtag: null, body: { ok: false, code: 'E_DIRECT_STORE_UNSUPPORTED_ROUTE', error: `Unsupported Direct-Store GET ${path}` }, fallback: null };
}

/** Runs one of the Store-only changes in `flywheel_writes.ts` as the signed-in human. */
async function runFwWrite(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  clientOpId: string,
  sig: AbortSignal | undefined,
  write: (mod: typeof import('./flywheel_writes.js'), io: FwWriteIo) => Promise<FwWriteResult | null>,
): Promise<FwCallOutcome | null> {
  const mod = await import('./flywheel_writes.js');
  const pr = await resolveFwPrincipal(client, ds, sig);
  if (!pr.principal) return { resp: pr.errResp!, data: pr.errData! };
  const checked = <T extends { readonly resp: Response; readonly data: Record<string, unknown> }>(r: T): T => {
    if (!r.resp.ok) throw new mod.FwWriteError(r.resp.status, strOf(r.data['code'], 'E_READ'), strOf(r.data['error'], `HTTP ${r.resp.status}`));
    return r;
  };
  try {
    const out = await write(mod, {
      principal: pr.principal,
      nowMs: (await opMetaFor(clientOpId)).tsMs,
      clientOpId,
      readNode: async (id) => checked(await v1ReadNode(client, ds, id, sig)).node,
      queryNodes: async (tags) => checked(await v1QueryNodes(client, ds, tags, sig)).nodes,
      commit: async (preconditions, ops, suffix = '') => {
        const { resp, data } = await v1Call(client, ds, 'commit', { preconditions, ops, client_op_id: `${clientOpId}${suffix}` }, sig);
        return { status: resp.status, data };
      },
    });
    return out && { resp: jsonResp(out.status, out.data), data: out.data };
  } catch (err: unknown) {
    if (!(err instanceof mod.FwWriteError)) throw err;
    return { resp: jsonResp(err.status, err.data), data: err.data };
  }
}

const fwReceipt = ({ resp, data }: FwCallOutcome): Response => {
  const headSeq = numOf(data['head_seq'], 0);
  return resp.ok
    ? jsonResp(200, { ok: true, head_seq: headSeq, receipt: { store_seq: headSeq }, deduped: data['deduped'] === true })
    : jsonResp(resp.status, data);
};

/** An external executor spends outside Impromptu, so those go through the lead's one-way approval. */
const isExternalBinding = (b: Record<string, unknown>): boolean => {
  const exec = (strOf(b['executor']) || strOf(b['executor_name'])).trim().toLowerCase();
  return Boolean(b['external']) || (exec !== '' && exec !== 'impromptu');
};

async function commitTriageNode(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: FlywheelResolvedDirectStore,
  bindingId: string,
  action: string,
  payload: Record<string, unknown>,
  clientOpId: string,
  sig?: AbortSignal,
): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }> {
  const rd = await v1ReadNode(client, ds, bindingId, sig);
  if (!rd.resp.ok) return { resp: rd.resp, data: rd.data };
  if (!rd.node) return { resp: jsonResp(404, { error: `Binding '${bindingId}' not found` }), data: { error: `Binding '${bindingId}' not found` } };
  const isExternal = isExternalBinding(rd.node.body);
  const needsCmd = (action === 'accept' || action === 'reject') && isExternal;
  const node = rd.node;
  if (!needsCmd && !payload['executor'] && isRec(node.body['triage_state'])) {
    return (await runFwWrite(client, ds, clientOpId, sig, (mod, io) => mod.writeTriage(io, node, action, payload)))!;
  }
  const expRev = strOf(payload['expected_revision']).trim();
  const curRev = bindingRevFromNode(rd.node).trim();
  if (expRev && curRev && expRev !== curRev) {
    const errBody = { ok: false, code: 'E_CONFLICT', error: `Revision mismatch [current_revision=${curRev}]` };
    return { resp: jsonResp(409, errBody), data: errBody };
  }
  const meta = await opMetaFor(clientOpId);
  const tagStatus = action === 'defer' ? 'triage:deferred' : action === 'reject' ? 'triage:rejected' : action === 'reopen' ? 'triage:pending' : 'triage:accepted';
  const nextTags = rd.node.tags.filter((t) => !t.startsWith('triage:'));
  nextTags.push(tagStatus);
  const deferUntil = typeof payload['snoozed_until_ms'] === 'number'
    ? payload['snoozed_until_ms']
    : (typeof payload['until_ms'] === 'number' ? payload['until_ms'] : undefined);
  const nextBody: Record<string, unknown> = {
    ...rd.node.body,
    status: tagStatus.slice(7),
    verdict: tagStatus.slice(7),
    updated_at_ms: meta.tsMs,
    ...(typeof payload['reason'] === 'string' ? { decision_reason: payload['reason'] } : {}),
    ...(deferUntil !== undefined ? { deferred_until_ms: deferUntil, snoozed_until_ms: deferUntil } : {}),
    ...(action === 'reopen' ? { snoozed_until_ms: null, deferred_until_ms: null } : {}),
  };
  const putOp = { PutNode: { id: rd.node.id, tags: nextTags, body: nextBody } };
  const door: 'two_way' | 'one_way' = needsCmd ? 'one_way' : 'two_way';
  let normPrincipal = '';
  if (door === 'one_way') {
    const pr = await resolveFwPrincipal(client, ds, sig);
    if (!pr.principal) return { resp: pr.errResp!, data: pr.errData! };
    normPrincipal = pr.principal;
  }
  const { transport, getOut } = mkFwVerbTransport(client, ds);
  const vr = await dispatchProtocolVerb(transport, {
    storeId: ds.storeId || 'default',
    verb: 'flywheel.triage',
    target_ref: rd.node.id,
    expected_rev: rd.node.version,
    door,
    assignee: 'agent:lead',
    clientOpId,
    nowMs: meta.tsMs,
    // The co-committed `putOp` bumps the binding before the handler runs its own version check.
    params: { binding_id: bindingId, action, ...payload, expected_version: rd.node.version + (needsCmd ? 1 : 0) } as JsonObject,
    ...(needsCmd ? { extraOps: [putOp] as unknown as readonly CommitOp[] } : { ops: [putOp] as unknown as readonly CommitOp[] }),
    ...(door === 'one_way' ? { confirmed: true, approval: { approvedBy: normPrincipal } } : {}),
  }, sig ?? new AbortController().signal);
  const out = getOut();
  if (vr.ok && needsCmd && vr.commandId) {
    const failed = await fwLeadFailure(client, ds, vr.commandId, clientOpId, sig ?? new AbortController().signal);
    if (failed) {
      // Put the finding back as it was, unless something else changed it since.
      await v1Call(client, ds, 'commit', {
        preconditions: [{ NodeVersion: { id: rd.node.id, expected: rd.node.version + 1 } }],
        ops: [{ PutNode: { id: rd.node.id, tags: rd.node.tags, body: rd.node.body } }],
        client_op_id: `${clientOpId}-revert`,
      }, sig);
      return failed;
    }
  }
  if (out) return out;
  if (!vr.ok) {
    const errBody = { ok: false, code: vr.code, error: vr.message };
    return { resp: jsonResp(vr.status, errBody), data: errBody };
  }
  return { resp: jsonResp(200, { ok: true, head_seq: 0 }), data: { ok: true, head_seq: 0 } };
}

export async function flywheelDirectMutate(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string; readonly directStore?: boolean | FlywheelDirectStoreConfig; readonly mode?: unknown },
  url: string,
  method: 'POST' | 'PATCH',
  payload: Record<string, unknown>,
  sig: AbortSignal,
): Promise<Response | null> {
  const ds = await resolveFlywheelDirectStore(client);
  if (!ds) return null;
  const parsedUrl = new URL(url, 'http://localhost');
  const path = parsedUrl.pathname;
  const clientOpId = strOf(payload['client_op_id'], strOf(payload['clientOpId'])).trim() || mkOpId('fw');

  if (path === '/api/flywheel/control') {
    const action = strOf(payload['action']).trim();
    const written = await runFwWrite(client, ds, clientOpId, sig, (mod, io) => mod.writeControl(io, payload));
    if (written) return fwReceipt(written);
    const door = action === 'kick_train' || action === 'archive_retired_suite' ? 'one_way' : 'two_way';
    const extraOps: Record<string, unknown>[] = [];
    // The dispatcher reads this node directly, so committing it is the pause itself.
    const isPause = action === 'pause_dispatch' || action === 'resume_dispatch';
    if (isPause) {
      const pauseMeta = await opMetaFor(clientOpId);
      extraOps.push({
        PutNode: {
          id: 'policy:swarm.task_dispatch.pause',
          tags: ['policy', action === 'pause_dispatch' ? 'status:paused' : 'status:active'],
          body: { paused: action === 'pause_dispatch', updated_at_ms: pauseMeta.tsMs },
        },
      });
    }
    const targetRef = strOf(payload['target_ref']).trim();
    const expRevRaw = payload['expected_rev'] ?? payload['expected_version'];
    if (targetRef && typeof expRevRaw === 'number' && Number.isSafeInteger(expRevRaw) && expRevRaw > 0) {
      let normPrincipal = '';
      if (door === 'one_way') {
        const pr = await resolveFwPrincipal(client, ds, sig);
        if (!pr.principal) return jsonResp(pr.errResp!.status, pr.errData!);
        normPrincipal = pr.principal;
      }
      const { transport, getOut } = mkFwVerbTransport(client, ds);
      const vr = await dispatchProtocolVerb(transport, {
        storeId: ds.storeId || 'default',
        verb: 'flywheel.control',
        target_ref: targetRef,
        expected_rev: expRevRaw,
        door,
        assignee: 'agent:lead',
        clientOpId,
        params: payload as JsonObject,
        extraOps: extraOps as unknown as readonly CommitOp[],
        ...(door === 'one_way' ? { confirmed: true, approval: { approvedBy: normPrincipal } } : {}),
      }, sig);
      const out = getOut();
      if (!vr.ok) return out && !out.resp.ok ? jsonResp(out.resp.status, out.data) : jsonResp(vr.status, { ok: false, code: vr.code, error: vr.message });
      if (vr.commandId && !isPause) {
        const failed = await fwLeadFailure(client, ds, vr.commandId, clientOpId, sig);
        if (failed) return failed.resp;
      }
      const hs = out ? numOf(out.data['head_seq'], 0) : (vr.commit.ok ? vr.commit.headSeq : 0);
      return jsonResp(200, { ok: true, head_seq: hs, receipt: { store_seq: hs }, deduped: out?.data['deduped'] === true });
    }
    const { resp, data } = await dispatchFwCommand(client, ds, 'flywheel.control', door, payload, clientOpId, extraOps, [], sig, isPause);
    const headSeq = numOf(data['head_seq'], 0);
    return resp.ok ? jsonResp(200, { ok: true, head_seq: headSeq, receipt: { store_seq: headSeq }, deduped: data['deduped'] === true }) : jsonResp(resp.status, data);
  }

  if (path === '/api/flywheel/health/run') {
    const { resp, data } = await dispatchFwCommand(client, ds, 'flywheel.health.run', 'two_way', payload, clientOpId, [], [], sig);
    const headSeq = numOf(data['head_seq'], 0);
    return resp.ok ? jsonResp(200, { ok: true, head_seq: headSeq, receipt: { store_seq: headSeq } }) : jsonResp(resp.status, data);
  }

  if (path === '/api/flywheel/health/findings') {
    const written = await runFwWrite(client, ds, clientOpId, sig, async (mod, io) => {
      const out = await mod.writeHealthFindings(io, payload, isExternalBinding);
      return out === 'external' ? null : out;
    });
    return fwReceipt(written ?? await dispatchFwCommand(client, ds, 'flywheel.health.finding_triage', 'two_way', payload, clientOpId, [], [], sig));
  }

  if (path.startsWith('/api/flywheel/triage/')) {
    const parts = path.slice('/api/flywheel/triage/'.length).split('/').map((s) => decodeURIComponent(s));
    const bindingId = parts[0] ?? '';
    const action = parts[1] || strOf(payload['action'], 'defer');
    const { resp, data } = await commitTriageNode(client, ds, bindingId, action, payload, clientOpId, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = numOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, head_seq: headSeq, receipt: { store_seq: headSeq }, deduped: data['deduped'] === true });
  }

  if (path.startsWith('/api/tasks/')) {
    const parts = path.slice('/api/tasks/'.length).split('/').map((s) => decodeURIComponent(s));
    const taskId = parts[0] ?? '';
    const subAction = parts[1] ?? '';
    const rd = await v1ReadNode(client, ds, taskId, sig);
    if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
    if (!rd.node) return jsonResp(404, { error: `Task '${taskId}' not found` });
    const expVer = typeof payload['expected_version'] === 'number' ? payload['expected_version'] : undefined;
    if (expVer !== undefined && rd.node.version !== expVer) {
      return jsonResp(409, { ok: false, code: 'E_CAS_CONFLICT', error: `Task version mismatch (${rd.node.version} != ${expVer})` });
    }
    const meta = await opMetaFor(clientOpId);
    let nextTags = [...rd.node.tags];
    const nextBody: Record<string, unknown> = { ...rd.node.body, updated_at_ms: meta.tsMs };
    if (subAction === 'snooze' || typeof payload['snoozed_until_ms'] === 'number' || payload['snoozed_until_ms'] === null) {
      const snzVal = payload['snoozed_until_ms'] === null ? null : numOf(payload['snoozed_until_ms'] ?? payload['until_ms'], meta.tsMs + 86_400_000);
      const { transport, getOut } = mkFwVerbTransport(client, ds);
      const vr = await dispatchProtocolVerb(transport, {
        storeId: ds.storeId || 'default',
        verb: 'task.snooze',
        target_ref: rd.node.id,
        expected_rev: rd.node.version,
        door: 'two_way',
        clientOpId,
        nowMs: meta.tsMs,
        params: { snoozed_until_ms: snzVal },
      }, sig);
      const out = getOut();
      if (!vr.ok) return out && !out.resp.ok ? jsonResp(out.resp.status, out.data) : jsonResp(vr.status, { ok: false, code: vr.code, error: vr.message });
      nextBody['snoozed_until_ms'] = snzVal;
      const headSeq = out ? numOf(out.data['head_seq'], 0) : (vr.commit.ok ? vr.commit.headSeq : 0);
      return jsonResp(200, { ok: true, head_seq: headSeq, task: mapTaskNodeToRawRecord({ ...rd.node, tags: nextTags, body: nextBody, version: rd.node.version + 1 }) });
    } else if (subAction === 'unblock') {
      nextTags = nextTags.filter((t) => !t.startsWith('waiting:'));
      nextBody['waiting_on'] = [];
    }
    const putOp = { PutNode: { id: rd.node.id, tags: nextTags, body: nextBody } };
    const pre = [{ NodeVersion: { id: rd.node.id, expected: rd.node.version } }];
    const { resp, data } = subAction === 'decide'
      ? await dispatchFwCommand(client, ds, 'task.decide', 'one_way', { task_id: taskId, ...payload }, clientOpId, [putOp], pre, sig, true)
      : await v1Call(client, ds, 'commit', { preconditions: pre, ops: [putOp], client_op_id: clientOpId }, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = numOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, head_seq: headSeq, task: mapTaskNodeToRawRecord({ ...rd.node, tags: nextTags, body: nextBody, version: rd.node.version + 1 }) });
  }
  return jsonResp(404, { ok: false, code: 'E_DIRECT_STORE_UNSUPPORTED_ROUTE', error: `Unsupported Direct-Store mutation ${method} ${path}` });
}

export async function flywheelDirectOutboxTriage(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string; readonly directStore?: boolean | FlywheelDirectStoreConfig; readonly mode?: unknown },
  parsed: { readonly bindingId: string; readonly action: string; readonly expectedRevision: string; readonly reason?: string; readonly untilMs?: number },
  clientOpId: string,
  _storeId: string,
  signal: AbortSignal,
  onCommitted?: (entry: OutboxEntry, body: Record<string, unknown>) => void,
  entry?: OutboxEntry,
): Promise<TransportCommitResult | null> {
  const ds = await resolveFlywheelDirectStore(client);
  if (!ds) return null;
  const payload: Record<string, unknown> = {
    action: parsed.action,
    expected_revision: parsed.expectedRevision,
    client_op_id: clientOpId,
    ...(parsed.reason !== undefined ? { reason: parsed.reason } : {}),
    ...(parsed.untilMs !== undefined ? { until_ms: parsed.untilMs } : {}),
  };
  let resp: Response;
  let body: Record<string, unknown>;
  try {
    const out = await commitTriageNode(client, ds, parsed.bindingId, parsed.action, payload, clientOpId, signal);
    resp = out.resp;
    body = out.data;
  } catch (err: unknown) {
    return { ok: false, kind: 'network', message: err instanceof Error ? err.message : String(err), sent: true };
  }
  if (signal.aborted) return { ok: false, kind: 'network', message: 'Request timed out', sent: true };
  if (resp.ok) {
    const headSeq = numOf(body['head_seq'], 0);
    const receiptBody = { ok: true, head_seq: headSeq, receipt: { store_seq: headSeq }, deduped: body['deduped'] === true };
    if (entry && onCommitted) onCommitted(entry, receiptBody);
    return { ok: true, headSeq, clientOpId, ...(typeof body['deduped'] === 'boolean' ? { deduped: body['deduped'] } : {}) };
  }
  const message = strOf(body['error'], `Triage HTTP ${resp.status}`);
  const code = typeof body['code'] === 'string' ? body['code'] : undefined;
  if (resp.status === 401) return { ok: false, kind: 'auth_required', ...(code ? { code } : {}), message, sent: true };
  if (resp.status === 409) return { ok: false, kind: 'precondition', code: code || 'E_CAS_CONFLICT', message, sent: true, serverVersion: 0 };
  // The lead refused or never answered: replaying the same op can't change that, so don't queue a retry.
  if (resp.status === 400 || code === 'E_COMMAND_TIMEOUT') return { ok: false, kind: 'validation', ...(code ? { code } : {}), message, sent: true };
  return { ok: false, kind: resp.status === 403 ? 'permission' : 'network', ...(code ? { code } : {}), message, sent: true };
}

export async function flywheelDirectFetch(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string; readonly directStore?: boolean | FlywheelDirectStoreConfig; readonly mode?: unknown },
  url: string,
  init?: RequestInit,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<Response | null> {
  const method = (init?.method ?? 'GET').toUpperCase();
  const sig = init?.signal ?? new AbortController().signal;
  if (method === 'GET' || method === 'HEAD') {
    const inm = init?.headers ? new Headers(init.headers).get('if-none-match') : null;
    const res = await flywheelDirectGet(client, url, sig, fx, inm);
    if (!res) return null;
    if (res.status === 304) return new Response(null, { status: 304, headers: res.headers ?? {} });
    return jsonResp(res.status, res.body ?? {}, res.headers);
  }
  if (method === 'POST' || method === 'PATCH') {
    let payload: Record<string, unknown> = {};
    if (typeof init?.body === 'string' && init.body.trim()) {
      try {
        const p: unknown = JSON.parse(init.body);
        if (isRec(p)) payload = p;
      } catch { /* ignore */ }
    }
    return flywheelDirectMutate(client, url, method, payload, sig);
  }
  const ds = await resolveFlywheelDirectStore(client, undefined, fx);
  return ds ? jsonResp(404, { ok: false, code: 'E_DIRECT_STORE_UNSUPPORTED_ROUTE', error: `Unsupported Direct-Store method ${method}` }) : null;
}
