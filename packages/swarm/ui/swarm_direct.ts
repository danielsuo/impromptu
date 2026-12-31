// Option B Direct-Store (/api/v1/* + agent_command) lazy adapter for `packages/swarm/ui`.
// Isolated from `channel_crud.ts` (dialog/menu UI) and `swarm_aux.ts` (Brief/aux projections)
// so cold-boot feed reads stay small and never pull `@imp/components-extra` or `brief_sources.js`.
import type { ImpClient } from '@imp/core/host/client.js';
import type { CommitOp, JsonObject, Precondition } from '@imp/core/idb.js';
import { isProtoKey } from '@imp/core/layout.js';
import type { SyncTransport, TransportCommitResult } from '@imp/core/state.js';
import { type SwarmOfflineCacheLike, peekDocDisabledPlugins } from './channel_mute.js';
import { PLUGIN_CHANNEL_PREFIX, normalizeChannelParam } from './channels.js';

const canonJson = (v: unknown): string =>
  v === null || typeof v !== 'object' ? (JSON.stringify(v) ?? 'null')
    : Array.isArray(v) ? `[${v.map((x) => canonJson(x === undefined ? null : x)).join(',')}]`
    : `{${Object.keys(v).filter((k) => !isProtoKey(k) && (v as Record<string, unknown>)[k] !== undefined).sort().map((k) => `${JSON.stringify(k)}:${canonJson((v as Record<string, unknown>)[k])}`).join(',')}}`;

export async function sha256HexCanonicalJson(v: unknown): Promise<string> {
  const s = globalThis.crypto?.subtle;
  if (!s) throw new Error('subtle');
  return [...new Uint8Array(await s.digest('SHA-256', DS_ENC.encode(canonJson(v))))].map((b) => b.toString(16).padStart(2, '0')).join('');
}

export interface SwarmDirectStoreConfig {
  readonly mode?: 'direct' | 'legacy' | 'auto';
  readonly storeBaseUrl?: string;
  readonly storeId?: string;
  readonly principal?: string;
  readonly autoDetect?: boolean;
  /** Opt-in Brief source IDs merged with `DEFAULT_BRIEF_SOURCES` (`['chat_tasks']`). */
  readonly briefSources?: readonly string[];
}

export interface SwarmResolvedDirectStore {
  readonly storeId: string;
  readonly storeBaseUrl: string;
  readonly principal: string | null;
  readonly briefSources?: readonly string[];
}

export interface StoreRawEdge {
  readonly src: string;
  readonly dst: string;
  readonly kind: string;
  readonly created_at: number;
}

export interface StoreRawNode {
  readonly id: string;
  readonly owner: string;
  readonly tags: readonly string[];
  readonly body: Record<string, unknown>;
  readonly version: number;
  readonly updated_at: number;
  readonly outEdges: readonly StoreRawEdge[];
  readonly inEdges: readonly StoreRawEdge[];
}

const V1_PREFIX: string = ['', 'api', 'v1'].join('/');
const STORES_RE = /\/stores\/([^/?#]+)$/;
const staticProbes = new WeakMap<object, Promise<Readonly<Record<string, unknown>> | null>>();
const resolvedClients = new WeakMap<object, SwarmResolvedDirectStore | null>();
const resolvedPrincipals = new WeakMap<object, string>();
const opMetaCache = new Map<string, { readonly tsMs: number; readonly msgId: string }>();
export const DS_ENC = new TextEncoder();

export const dsIsRec = (v: unknown): v is Record<string, unknown> => v !== null && typeof v === 'object' && !Array.isArray(v);
export const dsStrOf = (v: unknown, fb = ''): string => (typeof v === 'string' ? v : fb);
export const dsNumOf = (v: unknown, fb = 0): number => (typeof v === 'number' && Number.isFinite(v) ? v : fb);
export const dsStrArr = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);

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

export async function opMetaFor(clientOpId: string) {
  let hit = opMetaCache.get(clientOpId);
  if (hit) return hit;
  const tsMs = Date.now();
  const safe = clientOpId.replace(/[^A-Za-z0-9._-]/g, '_');
  const suffix = safe.length > 0 && safe.length <= 96 ? safe : await sha256HexCanonicalJson(clientOpId);
  hit = { tsMs, msgId: `msg:${suffix}` };
  opMetaCache.set(clientOpId, hit);
  while (opMetaCache.size > 256) {
    const oldest = opMetaCache.keys().next().value;
    if (oldest === undefined) break;
    opMetaCache.delete(oldest);
  }
  return hit;
}

const RC_HIT_SRCS = new Set(['l1', 'l2', '304', 'offline']);

function v1HasAfterCursor(read: unknown): boolean {
  if (read === 'AfterCursor') return true;
  if (!dsIsRec(read)) return false;
  if ('AfterCursor' in read) return true;
  const snap = read['Snapshot'];
  return dsIsRec(snap) && Array.isArray(snap['reads']) && snap['reads'].some(v1HasAfterCursor);
}

/**
 * Cache-only direct-store fetch wrapper: rejects non-POST /api/v1/{read,query,table_revs} and
 * non-cacheable requests with 504 (0 outbound calls), then delegates directly to
 * `rcRequest` with `cache: 'only-if-cached'` so ReadCache enforces fences, ACL blocks,
 * and 0-network 504 misses.
 */
export async function v1CacheOnlyFetch(
  _cache: Pick<SwarmOfflineCacheLike, 'getPage'>,
  rcRequest: (url: string, init?: RequestInit) => Promise<Response>,
  url: string,
  init?: RequestInit,
): Promise<Response> {
  if (init?.signal?.aborted) throw new DOMException('Aborted', 'AbortError');
  const miss = (): Response => new Response(null, { status: 504, headers: { 'cache-control': 'no-store' } });
  if ((init?.method ?? 'GET').toUpperCase() !== 'POST' || typeof init?.body !== 'string' || init.cache === 'no-store') return miss();
  let p: string;
  try { p = new URL(url, 'http://localhost').pathname.replace(/\/+$/, ''); } catch { return miss(); }
  const sfx = `${V1_PREFIX}/`, idx = p.lastIndexOf(sfx);
  if (idx < 0) return miss();
  const ep = p.slice(idx + sfx.length);
  if (ep !== 'read' && ep !== 'query' && ep !== 'table_revs') return miss();
  let parsed: unknown;
  try { parsed = JSON.parse(init.body); } catch { return miss(); }
  if (!dsIsRec(parsed)) return miss();
  const op = dsStrOf(parsed['op']).trim();
  if ((ep === 'query' && (op === 'events_page' || op === 'incoming_trees'))
    || (ep === 'read' && v1HasAfterCursor(parsed['read'] ?? parsed))) return miss();
  return rcRequest(url, { ...init, cache: 'only-if-cached' });
}

async function probeConfigJson(
  client: Pick<ImpClient, 'fetch'>,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<Readonly<Record<string, unknown>> | null> {
  const existing = staticProbes.get(client);
  if (existing) return existing;
  let transient = false;
  const doFetch = fx ?? client.fetch.bind(client);
  const p = (async () => {
    try {
      const res = await doFetch('/config.json', { headers: { accept: 'application/json' }, cache: 'no-store' });
      if (res.status >= 500) {
        transient = true;
        return null;
      }
      if (!res.ok) return { stores: [] };
      const raw: unknown = await res.json().catch(() => null);
      return dsIsRec(raw) ? raw : { stores: [] };
    } catch {
      transient = true;
      return null;
    }
  })();
  staticProbes.set(client, p);
  const resolved = await p;
  if (transient) staticProbes.delete(client);
  return resolved;
}

export async function resolveSwarmDirectStore(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string; readonly directStore?: boolean | SwarmDirectStoreConfig; readonly mode?: unknown },
  opts?: SwarmDirectStoreConfig,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<SwarmResolvedDirectStore | null> {
  const raw = opts ?? client.directStore;
  if (raw === false) return null;
  const cfg: SwarmDirectStoreConfig = typeof raw === 'object' && raw ? raw : (raw === true ? { mode: 'direct' } : {});
  if (cfg.mode === 'legacy') return null;
  const clientBase = dsStrOf(client.baseUrl).trim().replace(/\/+$/, '');
  const urlMatch = STORES_RE.exec(clientBase);
  const explicitBase = dsStrOf(cfg.storeBaseUrl).trim().replace(/\/+$/, '');
  const principal = dsStrOf(cfg.principal).trim() || null;
  const reqId = dsStrOf(cfg.storeId).trim();
  const briefSources = Array.isArray(cfg.briefSources) ? cfg.briefSources : undefined;
  const cacheRes = (r: SwarmResolvedDirectStore): SwarmResolvedDirectStore => {
    const out = briefSources ? { ...r, briefSources } : r;
    resolvedClients.set(client, out);
    return out;
  };
  if (cfg.mode === 'direct' && (explicitBase || cfg.autoDetect !== true)) {
    return cacheRes({ storeId: reqId || 'default', storeBaseUrl: explicitBase, principal });
  }
  if (client.mode === 'direct' && !cfg.autoDetect) {
    return cacheRes({ storeId: reqId || 'default', storeBaseUrl: explicitBase, principal });
  }
  if (explicitBase) return cacheRes({ storeId: reqId || 'default', storeBaseUrl: explicitBase, principal });
  if (urlMatch) return cacheRes({ storeId: decodeURIComponent(urlMatch[1]!), storeBaseUrl: clientBase, principal });
  const wantProbe = cfg.autoDetect === true || hasStaticShellMeta();
  if (!wantProbe) return resolvedClients.get(client) ?? null;
  const probed = await probeConfigJson(client, fx);
  if (!probed) return null;
  const stores = Array.isArray(probed['stores']) ? probed['stores'].filter(dsIsRec) : [];
  if (stores.length === 0) {
    resolvedClients.set(client, null);
    return null;
  }
  const activeId = dsStrOf(probed['activeStoreId']).trim();
  const targetId = reqId && reqId !== 'default' ? reqId : (activeId || reqId);
  const picked = (targetId ? stores.find((s) => dsStrOf(s['id']).trim() === targetId) : null) ?? stores[0] ?? null;
  const pickedUrl = dsStrOf(picked?.['url']).trim().replace(/\/+$/, '');
  if (!picked || !pickedUrl || pickedUrl.startsWith('//')) {
    resolvedClients.set(client, null);
    return null;
  }
  const probedPrincipal = dsStrOf(probed['principal'] ?? probed['viewer']).trim() || null;
  return cacheRes({
    storeId: dsStrOf(picked['id']).trim() || 'default',
    storeBaseUrl: pickedUrl,
    principal: principal ?? probedPrincipal,
  });
}

function v1Url(client: { readonly baseUrl?: string }, ds: SwarmResolvedDirectStore, tail: string): string {
  const clean = tail.replace(/^\/+/, '');
  const clientBase = dsStrOf(client.baseUrl).trim().replace(/\/+$/, '');
  const prefix = ds.storeBaseUrl && !clientBase.endsWith(ds.storeBaseUrl) ? ds.storeBaseUrl : '';
  return `${prefix}${V1_PREFIX}/${clean}`;
}

export async function v1Post(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  endpoint: string,
  payload: Record<string, unknown>,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }> {
  const doFetch = fx ?? client.fetch.bind(client);
  const resp = await doFetch(v1Url(client, ds, endpoint), {
    method: 'POST',
    headers: { accept: 'application/json', 'content-type': 'application/json' },
    body: JSON.stringify(payload),
    ...(signal ? { signal } : {}),
  });
  const raw: unknown = await resp.json().catch(() => null);
  return { resp, data: dsIsRec(raw) ? raw : {} };
}

function parseRawNode(rawItem: unknown): StoreRawNode | null {
  const item = dsIsRec(rawItem) ? rawItem : null;
  if (!item) return null;
  const nr = dsIsRec(item['node']) ? item['node'] : item;
  if (nr['deleted'] === true) return null;
  const id = dsStrOf(nr['id']).trim();
  if (!id) return null;
  const parseEdges = (arr: unknown): StoreRawEdge[] => (Array.isArray(arr) ? arr : [])
    .filter(dsIsRec)
    .map((e) => ({
      src: dsStrOf(e['src']),
      dst: dsStrOf(e['dst']),
      kind: dsStrOf(e['kind']),
      created_at: dsNumOf(e['created_at'], 0),
    }))
    .filter((e) => e.src && e.dst && e.kind);
  const rawBody = dsIsRec(nr['body']) ? nr['body'] : {};
  const itemCreated = typeof item['created_at'] === 'number' && Number.isFinite(item['created_at'])
    ? item['created_at']
    : (typeof nr['created_at'] === 'number' && Number.isFinite(nr['created_at']) ? nr['created_at'] : undefined);
  const body = itemCreated !== undefined && rawBody['created_at'] === undefined
    ? { ...rawBody, created_at: itemCreated }
    : rawBody;
  return {
    id,
    owner: dsStrOf(nr['owner']).trim(),
    tags: dsStrArr(nr['tags']),
    body,
    version: dsNumOf(nr['version'], 1),
    updated_at: dsNumOf(nr['updated_at'], itemCreated ?? 0),
    outEdges: parseEdges(item['out_edges']),
    inEdges: [],
  };
}

/** Default inline node-body cap sent to `/api/v1/{read,query}` so >16 KiB nodes are not truncated. */
export const V1_MAX_BODY_BYTES = 1_048_576;
const V1_MAX_TABLE_LIMIT = 5_000;
const isNodeTrunc = (n: StoreRawNode | null): boolean => n?.body['body_truncated'] === true;

export async function v1ReadNode(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  id: string,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
  maxBodyBytes: number | null = V1_MAX_BODY_BYTES,
): Promise<{ readonly resp: Response; readonly node: StoreRawNode | null; readonly data: Record<string, unknown> }> {
  const { resp, data } = await v1Post(client, ds, 'read', {
    op: 'read',
    read: { Node: { id } },
    ...(maxBodyBytes !== null ? { max_body_bytes: maxBodyBytes } : {}),
  }, signal, fx);
  if (!resp.ok) return { resp, node: null, data };
  const result = dsIsRec(data['result']) ? data['result'] : {};
  const node = dsIsRec(result['Node']) ? parseRawNode(result['Node']) : null;
  if (maxBodyBytes === null && (data['body_truncated'] === true || isNodeTrunc(node))) {
    const full = await v1ReadNode(client, ds, id, signal, fx, V1_MAX_BODY_BYTES);
    if (full.resp.ok) return full;
  }
  return { resp, node, data };
}

export async function v1ReadEdges(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  src: string,
  kind?: string,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly resp: Response; readonly edges: readonly StoreRawEdge[]; readonly data: Record<string, unknown> }> {
  const { resp, data } = await v1Post(client, ds, 'read', {
    op: 'read',
    read: { Edges: { src, dst: null, ...(kind ? { kind } : {}) } },
  }, signal, fx);
  if (!resp.ok) return { resp, edges: [], data };
  const result = dsIsRec(data['result']) ? data['result'] : {};
  const raw = Array.isArray(result['Edges']) ? result['Edges'] : [];
  const edges: StoreRawEdge[] = [];
  for (const e of raw) {
    if (!dsIsRec(e)) continue;
    const s = dsStrOf(e['src']), d = dsStrOf(e['dst']), k = dsStrOf(e['kind']);
    if (s && d && k) edges.push({ src: s, dst: d, kind: k, created_at: dsNumOf(e['created_at'], 0) });
  }
  return { resp, edges, data };
}

export interface V1QueryNodesOptions {
  readonly maxPages?: number;
  readonly exclusion?: Record<string, unknown>;
  readonly excludeOutEdgeKinds?: readonly string[];
  readonly beforeTs?: number;
  readonly beforeId?: string;
  readonly incomingSummary?: Record<string, unknown>;
  readonly maxBodyBytes?: number | null;
}

export async function v1QueryNodes(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  tags: readonly string[],
  signal?: AbortSignal,
  limit = 200,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
  opts?: V1QueryNodesOptions,
): Promise<{
  readonly resp: Response;
  readonly resps: readonly Response[];
  readonly nodes: readonly StoreRawNode[];
  readonly edges: readonly StoreRawEdge[];
  readonly summaries: Readonly<Record<string, Record<string, unknown>>>;
  readonly exhausted: boolean;
  readonly nextBeforeTs?: number;
  readonly nextBeforeId?: string;
  readonly data: Record<string, unknown>;
}> {
  const clamped = Math.max(1, Math.min(200, Math.trunc(limit)));
  const maxPages = Math.max(1, Math.min(6, Math.trunc(opts?.maxPages ?? 6)));
  const out: StoreRawNode[] = [];
  const edges: StoreRawEdge[] = [];
  const resps: Response[] = [];
  const summaries: Record<string, Record<string, unknown>> = {};
  const primary = tags[0] ?? '';
  if (!primary) return { resp: jsonResp(200, {}), resps, nodes: out, edges, summaries, exhausted: true, data: {} };
  const reqTags = tags.slice(1);
  let beforeTs = opts?.beforeTs;
  let beforeId = opts?.beforeId;
  let lastResp!: Response;
  let lastData: Record<string, unknown> = {};
  let exhausted = true;
  let nextBeforeTs: number | undefined;
  let nextBeforeId: string | undefined;
  const maxBodyBytes = opts?.maxBodyBytes === undefined ? V1_MAX_BODY_BYTES : opts.maxBodyBytes;
  for (let p = 0; p < maxPages; p++) {
    const { resp, data } = await v1Post(client, ds, 'query', {
      op: 'tagged_page',
      query: {
        tag: primary,
        ...(reqTags.length > 0 ? { require_tags: reqTags } : {}),
        ...(opts?.exclusion ? { exclusion: opts.exclusion } : {}),
        ...(opts?.excludeOutEdgeKinds?.length ? { exclude_out_edge_kinds: opts.excludeOutEdgeKinds } : {}),
        ...(opts?.incomingSummary ? { incoming_summary: opts.incomingSummary } : {}),
        limit: clamped,
        include_out_edges: true,
        ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
        ...(beforeId ? { before_id: beforeId } : {}),
      },
      ...(maxBodyBytes !== null ? { max_body_bytes: maxBodyBytes } : {}),
    }, signal, fx);
    lastResp = resp;
    lastData = data;
    resps.push(resp);
    if (!resp.ok) return { resp, resps, nodes: out, edges, summaries, exhausted: true, data };
    const result = dsIsRec(data['result']) ? data['result'] : {};
    const items = Array.isArray(result['items']) ? result['items'] : [];
    for (const raw of items) {
      const n = parseRawNode(raw);
      if (n) {
        out.push(n);
        edges.push(...n.outEdges);
        if (dsIsRec(raw) && dsIsRec(raw['incoming_summary'])) summaries[n.id] = raw['incoming_summary'];
      }
    }
    const nextTs = typeof result['next_before_ts'] === 'number' && Number.isFinite(result['next_before_ts']) ? result['next_before_ts'] : undefined;
    const nextId = dsStrOf(result['next_before_id']).trim() || undefined;
    exhausted = result['exhausted'] !== false;
    nextBeforeTs = nextTs;
    nextBeforeId = nextId;
    if (result['exhausted'] === true || items.length < clamped || (nextTs === undefined && !nextId)) break;
    beforeTs = nextTs;
    beforeId = nextId;
  }
  return {
    resp: lastResp,
    resps,
    nodes: out,
    edges,
    summaries,
    exhausted,
    ...(nextBeforeTs !== undefined ? { nextBeforeTs } : {}),
    ...(nextBeforeId ? { nextBeforeId } : {}),
    data: lastData,
  };
}

export async function v1QueryIncomingTree(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  query: Record<string, unknown>,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
  maxBodyBytes: number | null = V1_MAX_BODY_BYTES,
): Promise<{
  readonly resp: Response;
  readonly nodes: readonly StoreRawNode[];
  readonly edges: readonly StoreRawEdge[];
  readonly hasMore: boolean;
  readonly nextBeforeTs?: number;
  readonly nextBeforeId?: string;
  readonly data: Record<string, unknown>;
}> {
  const { resp, data } = await v1Post(client, ds, 'query', {
    op: 'incoming_tree',
    query,
    ...(maxBodyBytes !== null ? { max_body_bytes: maxBodyBytes } : {}),
  }, signal, fx);
  if (!resp.ok) return { resp, nodes: [], edges: [], hasMore: false, data };
  const result = dsIsRec(data['result']) ? data['result'] : {};
  const items = Array.isArray(result['items']) ? result['items'] : [];
  const nodes: StoreRawNode[] = [];
  const edges: StoreRawEdge[] = [];
  for (const raw of items) {
    if (!dsIsRec(raw)) continue;
    const er = dsIsRec(raw['edge']) ? raw['edge'] : null;
    const edgeTs = er ? dsNumOf(er['created_at'], 0) : 0;
    if (er) {
      const s = dsStrOf(er['src']), d = dsStrOf(er['dst']), k = dsStrOf(er['kind']);
      if (s && d && k) edges.push({ src: s, dst: d, kind: k, created_at: edgeTs });
    }
    const n = parseRawNode(raw['node'] ? { node: raw['node'], ...(edgeTs ? { created_at: edgeTs } : {}) } : raw);
    if (n) nodes.push(n);
  }
  if (maxBodyBytes === null && (data['body_truncated'] === true || nodes.some(isNodeTrunc))) {
    const full = await v1QueryIncomingTree(client, ds, query, signal, fx, V1_MAX_BODY_BYTES);
    if (full.resp.ok) return full;
  }
  const nextBeforeTs = typeof result['next_before_ts'] === 'number' && Number.isFinite(result['next_before_ts']) ? result['next_before_ts'] : undefined;
  const nextBeforeId = dsStrOf(result['next_before_id']).trim() || undefined;
  return {
    resp,
    nodes,
    edges,
    hasMore: result['has_more'] === true,
    ...(nextBeforeTs !== undefined ? { nextBeforeTs } : {}),
    ...(nextBeforeId ? { nextBeforeId } : {}),
    data,
  };
}

function unwrapSqlVal(v: unknown): unknown {
  if (v === 'Null' || v === null || v === undefined) return null;
  if (!dsIsRec(v)) return v;
  if ('Text' in v) return v['Text'];
  if ('Int' in v) return v['Int'];
  if ('Real' in v) return v['Real'];
  if ('Bool' in v) return v['Bool'];
  if ('Json' in v) return v['Json'];
  if ('Blob' in v) return v['Blob'];
  return v;
}

export async function v1TableQuery(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  table: string,
  signal?: AbortSignal,
  limit = 200,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly resp: Response; readonly rows: readonly Record<string, unknown>[]; readonly rowVersions: readonly (number | undefined)[]; readonly data: Record<string, unknown> }> {
  const rev = await v1Post(client, ds, 'table_revs', { tables: [table] }, signal, fx);
  if (!rev.resp.ok) {
    if (rev.resp.status === 401 || rev.resp.status === 403 || rev.resp.status >= 500) {
      return { resp: rev.resp, rows: [], rowVersions: [], data: rev.data };
    }
  } else if (dsIsRec(rev.data['revs']) && !Object.hasOwn(rev.data['revs'], table)) {
    return { resp: rev.resp, rows: [], rowVersions: [], data: rev.data };
  }
  const clamped = Math.max(1, Math.min(V1_MAX_TABLE_LIMIT, Math.trunc(limit)));
  const { resp, data } = await v1Post(client, ds, 'read', {
    op: 'read',
    read: { TableQuery: { table, query: { limit: clamped } } },
  }, signal, fx);
  if (!resp.ok) return { resp, rows: [], rowVersions: [], data };
  const result = dsIsRec(data['result']) ? data['result'] : {};
  const rawRows = Array.isArray(result['TableRows']) ? result['TableRows'] : [];
  const rows: Record<string, unknown>[] = [];
  const rowVersions: (number | undefined)[] = [];
  for (const entry of rawRows) {
    if (!dsIsRec(entry)) continue;
    const cols = dsIsRec(entry['columns']) ? entry['columns'] : entry;
    const row: Record<string, unknown> = {};
    for (const [k, val] of Object.entries(cols)) row[k] = unwrapSqlVal(val);
    rows.push(row);
    rowVersions.push(typeof entry['version'] === 'number' && Number.isFinite(entry['version']) ? entry['version'] : undefined);
  }
  return { resp, rows, rowVersions, data };
}

export function jsonResp(status: number, body: unknown, extraHeaders?: Readonly<Record<string, string>>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...extraHeaders },
  });
}

function stripEtagQuotes(raw: string): string | null {
  const t = raw.trim();
  const q = t.startsWith('W/') || t.startsWith('w/') ? t.slice(2) : t;
  if (q.length < 2 || q[0] !== '"' || q[q.length - 1] !== '"') return null;
  const inner = q.slice(1, -1);
  return inner.length > 0 && !inner.includes('"') ? inner : null;
}

function ifNoneMatchMatches(inm: string | null | undefined, currentEtag: string | null): boolean {
  if (!inm || !currentEtag) return false;
  const target = stripEtagQuotes(currentEtag);
  if (!target) return false;
  let start = 0, inQ = false;
  for (let i = 0; i <= inm.length; i++) {
    const ch = inm[i];
    if (ch === '"') inQ = !inQ;
    else if ((ch === ',' || i === inm.length) && !inQ) {
      if (stripEtagQuotes(inm.slice(start, i)) === target) return true;
      start = i + 1;
    }
  }
  return false;
}

export interface SwarmCompositeEtagMeta {
  readonly etag: string | null;
  readonly headers: Readonly<Record<string, string>>;
}

export async function deriveSwarmCompositeMeta(
  route: string,
  params: Record<string, unknown>,
  storeId: string,
  groups: readonly (readonly Response[])[],
): Promise<SwarmCompositeEtagMeta> {
  if (groups.length === 0) return { etag: null, headers: {} };
  const groupedEtags: string[][] = [];
  let total = 0, noStore = false, missing = false, mismatch = false, allRc = true;
  let revEpoch: string | null = null, storeUid: string | null = null, schemaVersion: string | null = null;
  let maxSeq: number | null = null;
  for (const resps of groups) {
    if (resps.length === 0) { missing = true; groupedEtags.push([]); continue; }
    const pageEtags: string[] = [];
    for (const r of resps) {
      total += 1;
      const h = r.headers;
      const cc = h.get('cache-control') ?? '';
      if (cc.split(',').some((d) => d.trim().toLowerCase() === 'no-store')) noStore = true;
      const rawEt = h.get('etag');
      const inner = rawEt ? stripEtagQuotes(rawEt) : null;
      if (!r.ok || !inner) missing = true;
      else pageEtags.push(`W/"${inner}"`);
      if (!RC_HIT_SRCS.has(h.get('x-imp-read-cache') ?? '')) allRc = false;
      const ep = h.get('x-imp-rev-epoch')?.trim() ?? '';
      const uid = h.get('x-imp-store-uid')?.trim() ?? '';
      const sv = h.get('x-imp-store-schema-version')?.trim() ?? '';
      if (revEpoch === null) { revEpoch = ep; storeUid = uid; schemaVersion = sv; }
      else if (ep !== revEpoch || uid !== storeUid || sv !== schemaVersion) mismatch = true;
      const seqRaw = h.get('x-imp-store-seq')?.trim() ?? '';
      if (/^\d+$/.test(seqRaw)) {
        const seq = Number(seqRaw);
        if (Number.isSafeInteger(seq) && (maxSeq === null || seq > maxSeq)) maxSeq = seq;
      }
    }
    groupedEtags.push(pageEtags);
  }
  if (noStore) return { etag: null, headers: { 'cache-control': 'no-store' } };
  if (total === 0 || missing || mismatch) return { etag: null, headers: {} };
  const digest = await sha256HexCanonicalJson({ v: 1, route, params, storeId, revEpoch, storeUid, schemaVersion, etags: groupedEtags });
  const etag = `W/"sw:${digest.slice(0, 32)}"`;
  const headers: Record<string, string> = { etag, 'cache-control': 'private, no-cache' };
  if (revEpoch) headers['x-imp-rev-epoch'] = revEpoch;
  if (storeUid) headers['x-imp-store-uid'] = storeUid;
  if (schemaVersion) headers['x-imp-store-schema-version'] = schemaVersion;
  if (maxSeq !== null) headers['x-imp-store-seq'] = String(maxSeq);
  if (allRc) headers['x-imp-read-cache'] = 'hit';
  return { etag, headers };
}

export function respondWithCompositeEtag(
  inm: string | null | undefined,
  meta: SwarmCompositeEtagMeta,
  buildBody: () => unknown,
): Response {
  if (meta.etag && ifNoneMatchMatches(inm, meta.etag)) {
    return new Response(null, { status: 304, headers: meta.headers });
  }
  return jsonResp(200, buildBody(), meta.headers);
}

async function resolveSwarmPrincipal(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly principal?: string; readonly errResp?: Response; readonly errData?: Record<string, unknown> }> {
  if (ds.principal) return { principal: ds.principal.includes(':') ? ds.principal : `human:${ds.principal}` };
  const hit = resolvedPrincipals.get(client);
  if (hit) return { principal: hit };
  const clientBase = dsStrOf(client.baseUrl).trim().replace(/\/+$/, '');
  const prefix = ds.storeBaseUrl && !clientBase.endsWith(ds.storeBaseUrl) ? ds.storeBaseUrl : '';
  const doFetch = fx ?? client.fetch.bind(client);
  const res = await doFetch(`${prefix}/api/auth/status`, { headers: { accept: 'application/json' }, cache: 'no-store', ...(signal ? { signal } : {}) });
  const raw: unknown = await res.json().catch(() => null);
  const data = dsIsRec(raw) ? raw : {};
  if (res.status === 401 || res.status === 403) return { errResp: jsonResp(res.status, data), errData: data };
  const p = res.ok ? dsStrOf(data['principal']).trim() : '';
  if (p) {
    const norm = p.includes(':') ? p : `human:${p}`;
    resolvedPrincipals.set(client, norm);
    return { principal: norm };
  }
  const errBody = { ok: false, code: 'E_PRINCIPAL_UNKNOWN', error: 'Authenticated principal unavailable for one-way approval.' };
  return { errResp: jsonResp(403, errBody), errData: errBody };
}

export async function dispatchSwarmDirectCommand(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  op: string,
  door: 'two_way' | 'one_way',
  params: Record<string, unknown>,
  clientOpId: string,
  extraOps: readonly Record<string, unknown>[] = [],
  preconditions: readonly Record<string, unknown>[] = [],
  signal?: AbortSignal,
): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }> {
  let normPrincipal = '';
  if (door === 'one_way') {
    const pr = await resolveSwarmPrincipal(client, ds, signal);
    if (!pr.principal) return { resp: pr.errResp!, data: pr.errData! };
    normPrincipal = pr.principal;
  }
  let outResp!: { readonly resp: Response; readonly data: Record<string, unknown> };
  const transport: SyncTransport = {
    connect() {},
    read() { return Promise.reject(new Error('Unsupported read')); },
    async commit(req, sig): Promise<TransportCommitResult> {
      outResp = await v1Post(client, ds, 'commit', {
        preconditions: req.preconditions,
        ops: req.ops,
        client_op_id: req.clientOpId,
      }, sig);
      if (outResp.resp.ok) {
        return { ok: true, headSeq: dsNumOf(outResp.data['head_seq'], 0), ...(outResp.data['deduped'] === true ? { deduplicated: true } : {}) };
      }
      return { ok: false, kind: 'backend', message: dsStrOf(outResp.data['error'], `HTTP ${outResp.resp.status}`), sent: true };
    },
  };
  await (await import('@imp/core/commands.js')).dispatchCommand(transport, {
    storeId: ds.storeId || 'default',
    op,
    door,
    params: params as JsonObject,
    clientOpId,
    assignee: 'agent:swarm',
    preconditions: preconditions as readonly Precondition[],
    extraOps: extraOps as readonly CommitOp[],
    ...(door === 'one_way' ? { approval: { approvedBy: normPrincipal } } : {}),
  }, signal ?? new AbortController().signal);
  return outResp;
}

export async function probeSwarmDirectOp(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  clientOpId: string,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{
  readonly committed: boolean;
  readonly status: 'committed' | 'pending' | 'rejected' | 'unknown' | 'missing';
  readonly httpStatus?: number;
  readonly headSeq?: number;
  readonly code?: string;
  readonly error?: string;
}> {
  const doFetch = fx ?? client.fetch.bind(client);
  const resp = await doFetch(v1Url(client, ds, `ops/${encodeURIComponent(clientOpId)}`), {
    method: 'GET',
    headers: { accept: 'application/json' },
    ...(signal ? { signal } : {}),
  });
  const raw: unknown = await resp.json().catch(() => null);
  const body = dsIsRec(raw) ? raw : {};
  const rec = dsIsRec(body['record']) ? body['record'] : null;
  const st = dsStrOf(rec?.['status']).trim();
  const seq = typeof rec?.['seq'] === 'number' && Number.isSafeInteger(rec['seq']) ? rec['seq'] : undefined;
  const code = dsStrOf(rec?.['code'], dsStrOf(body['code'])).trim() || undefined;
  const error = dsStrOf(rec?.['error'], dsStrOf(body['error'])).trim() || undefined;
  if (resp.status === 404) return { committed: false, status: 'missing', httpStatus: 404, ...(code ? { code } : {}) };
  if (resp.status === 409 && (code === 'E_OP_UNKNOWN' || st === 'unknown')) {
    return { committed: false, status: 'unknown', httpStatus: 409, ...(code ? { code } : {}), ...(error ? { error } : {}) };
  }
  if (!resp.ok) {
    return {
      committed: false,
      status: 'unknown',
      httpStatus: resp.status,
      code: code ?? 'http_error',
      error: error ?? `HTTP ${resp.status}`,
    };
  }
  if (st === 'committed') {
    return { committed: true, status: 'committed', httpStatus: resp.status, ...(seq !== undefined ? { headSeq: seq } : {}) };
  }
  if (st === 'rejected') {
    return { committed: false, status: 'rejected', httpStatus: resp.status, ...(code ? { code } : {}), ...(error ? { error } : {}) };
  }
  return { committed: false, status: st === 'unknown' ? 'unknown' : 'pending', httpStatus: resp.status, ...(code ? { code } : {}) };
}

export const TERMINAL_TASK_TAGS: readonly string[] = Object.freeze(['status:done', 'status:archived', 'status:cancelled']);
export const TERMINAL_BINDING_PHASE_TAGS: readonly string[] = Object.freeze(['phase:landed', 'phase:cancelled']);
export const SWARM_REPLY_PATH = '/api/reply';
export const SWARM_NODES_PREFIX = '/api/nodes/';
export const SWARM_BRIEF_ACTIONS_PATH = '/api/brief/actions';

function nodeCreatedTs(n: StoreRawNode): number {
  return dsNumOf(n.body['created_at'], n.updated_at);
}

function nodeChannelOf(n: StoreRawNode): string {
  const b = dsStrOf(n.body['channel']).trim();
  if (b) return b;
  for (const t of n.tags) if (t.startsWith('channel:') && t.length > 8) return t.slice(8);
  return 'main';
}

function mapRawNodeToWire(n: StoreRawNode): Record<string, unknown> {
  return {
    id: n.id,
    owner: n.owner,
    tags: n.tags,
    body: n.body,
    version: n.version,
    updated_at: n.updated_at,
    created_at: nodeCreatedTs(n),
  };
}

function extractWaitingOnFromNode(n: StoreRawNode): Record<string, unknown>[] {
  if (Array.isArray(n.body['waiting_on'])) return n.body['waiting_on'].filter(dsIsRec);
  const out: Record<string, unknown>[] = [];
  for (const t of n.tags) {
    if (!t.startsWith('waiting:')) continue;
    const rawTarget = t.slice('waiting:'.length);
    const col = rawTarget.indexOf(':');
    const kind = col > 0 ? rawTarget.slice(0, col) : 'human';
    const id = col > 0 ? rawTarget.slice(col + 1) : rawTarget;
    out.push({ kind, id, wait_target: rawTarget });
  }
  return out;
}

function mapUserChannelRecord(n: StoreRawNode): Record<string, unknown> | null {
  if (!n.id.startsWith('channel:') || !n.tags.includes('user_channel')) return null;
  const id = n.id.slice('channel:'.length);
  return {
    id,
    label: dsStrOf(n.body['label'], dsStrOf(n.body['name'], id)),
    description: dsStrOf(n.body['description']),
    source: 'user',
    editable: true,
    version: n.version,
    created_at: nodeCreatedTs(n),
    updated_at: dsNumOf(n.body['updated_at'], n.updated_at),
    ...(typeof n.body['created_by'] === 'string' ? { created_by: n.body['created_by'] } : {}),
  };
}

function mapPluginChannelRecord(n: StoreRawNode, disabled?: ReadonlySet<string>): Record<string, unknown> | null {
  if (!n.id.startsWith('channel:') || !n.tags.includes('plugin_channel')) return null;
  const id = n.id.slice('channel:'.length);
  const plugin = (dsStrOf(n.body['plugin']) || (id.startsWith(PLUGIN_CHANNEL_PREFIX) ? id.slice(PLUGIN_CHANNEL_PREFIX.length) : '')).trim().toLowerCase();
  const enabled = n.body['enabled'] === true && !(plugin && disabled?.has(plugin));
  const showInChat = n.body['show_in_chat'] === undefined || n.body['show_in_chat'] === true;
  const visible = (n.body['visible'] === undefined || n.body['visible'] === true) && enabled && showInChat;
  return {
    id,
    label: dsStrOf(n.body['label'], id),
    description: dsStrOf(n.body['description']),
    source: 'plugin',
    ...(plugin ? { plugin } : {}),
    enabled,
    visible,
    editable: false,
    version: n.version,
  };
}

function dedupeRawEdges(allEdges: readonly StoreRawEdge[]): StoreRawEdge[] {
  const out: StoreRawEdge[] = [];
  const seen = new Set<string>();
  for (const e of allEdges) {
    const k = `${e.src}\0${e.dst}\0${e.kind}`;
    if (seen.has(k)) continue;
    seen.add(k);
    out.push(e);
  }
  return out;
}

function buildThreadFeedPayload(
  rootNode: StoreRawNode,
  replyNodes: readonly StoreRawNode[],
  allEdges: readonly StoreRawEdge[],
  hasMore: boolean,
  nextBeforeTs?: number,
  nextBeforeId?: string,
): Record<string, unknown> {
  const rid = rootNode.id;
  let headTs = nodeCreatedTs(rootNode);
  const replies = replyNodes.map((n) => {
    const ts = nodeCreatedTs(n);
    if (ts > headTs) headTs = ts;
    const w = mapRawNodeToWire(n);
    const b = n.body;
    const hasAnchor = ['thread_id', 'threadId', 'reply_to', 'replyTo', 'parent_id', 'parentId']
      .some((k) => dsStrOf(b[k]).trim().length > 0);
    if (!hasAnchor) w['body'] = { ...b, thread_id: rid };
    return w;
  });
  const nextCursor = hasMore && nextBeforeTs !== undefined && nextBeforeId
    ? { before_ts: nextBeforeTs, before_id: nextBeforeId }
    : null;
  return {
    ok: true,
    thread_root_id: rid,
    channel: nodeChannelOf(rootNode),
    root: mapRawNodeToWire(rootNode),
    replies,
    edges: dedupeRawEdges(allEdges),
    child_branches: [],
    thread_origins: [],
    has_more: Boolean(nextCursor),
    next_cursor: nextCursor,
    head_ts: headTs,
  };
}

function buildChannelFeedPayload(
  channel: string,
  limit: number,
  beforeTs: number | undefined,
  beforeId: string | undefined,
  msgNodes: readonly StoreRawNode[],
  allEdges: readonly StoreRawEdge[],
  incomingSummaries: Readonly<Record<string, Record<string, unknown>>>,
  exhausted: boolean,
  nextBeforeTs: number | undefined,
  nextBeforeId: string | undefined,
  markerRows: readonly Record<string, unknown>[],
  wakeNodes: readonly StoreRawNode[],
  principal: string,
  isHead: boolean,
): Record<string, unknown> {
  const readMarkers: Record<string, number> = {};
  for (const r of markerRows) {
    const p = dsStrOf(r['principal']).trim();
    const sk = dsStrOf(r['scope_key']).trim();
    const seq = r['last_read_seq'];
    if ((!p || p === principal) && sk && typeof seq === 'number' && Number.isSafeInteger(seq) && seq >= 0) {
      readMarkers[sk] = Math.max(readMarkers[sk] ?? 0, seq);
    }
  }
  const byId = new Map<string, StoreRawNode>();
  for (const n of msgNodes) byId.set(n.id, n);
  const uniqEdges = dedupeRawEdges(allEdges);
  const replyEdges = new Map<string, string>();
  for (const e of uniqEdges) if (e.kind === 'replies_to') replyEdges.set(e.src, e.dst.replace(/^node:/, ''));
  const rootOf = (n: StoreRawNode): string => {
    const bThread = dsStrOf(n.body['thread_id']).trim();
    if (bThread && bThread !== n.id) return bThread;
    let cur = n.id;
    const seen = new Set<string>([cur]);
    for (let i = 0; i < 8; i++) {
      const parent = replyEdges.get(cur) ?? dsStrOf(byId.get(cur)?.body['reply_to']).trim();
      if (!parent || seen.has(parent)) break;
      seen.add(parent);
      cur = parent;
    }
    return cur === n.id ? '' : cur;
  };
  const replySummaries: Record<string, Record<string, unknown>> = {};
  for (const [id, inc] of Object.entries(incomingSummaries)) {
    const cnt = dsNumOf(inc['count'], 0);
    if (cnt <= 0) continue;
    const lastTs = typeof inc['last_created_at'] === 'number' && Number.isFinite(inc['last_created_at']) ? inc['last_created_at'] : null;
    const lastId = dsStrOf(inc['last_id']).trim();
    const owners = dsStrArr(inc['owners']).slice(0, 3);
    replySummaries[id] = {
      count: Math.trunc(cnt),
      ...(lastTs !== null ? { last_reply_at: lastTs, latest_at: lastTs } : {}),
      ...(lastId ? { last_reply_id: lastId } : {}),
      authors: owners,
    };
  }
  let headTs = 0;
  const roots: StoreRawNode[] = [];
  for (const n of msgNodes) {
    const ts = nodeCreatedTs(n);
    if (ts > headTs) headTs = ts;
    const rid = rootOf(n);
    if (rid) {
      if (!incomingSummaries[rid]) {
        const s = (replySummaries[rid] ?? (replySummaries[rid] = { count: 0, latest_at: 0, replies: [] })) as {
          count: number; latest_at: number; last_reply_at?: number; replies: Array<{ id: string; seq: number; author: string }>;
        };
        s.count += 1;
        if (ts > s.latest_at) { s.latest_at = ts; s.last_reply_at = ts; }
        const rawSeq = n.body['seq'];
        if (typeof rawSeq === 'number' && Number.isSafeInteger(rawSeq) && rawSeq >= 0) {
          s.replies.push({ id: n.id, seq: rawSeq, author: dsStrOf(n.body['author'], n.owner) });
        }
      }
    } else if (nodeChannelOf(n) === channel) {
      roots.push(n);
    }
  }
  const beforePred = (n: StoreRawNode): boolean => {
    if (beforeTs === undefined) return true;
    const ts = nodeCreatedTs(n);
    return ts < beforeTs || (ts === beforeTs && (!beforeId || n.id < beforeId));
  };
  const filtered = roots.filter(beforePred).sort((a, b) => nodeCreatedTs(b) - nodeCreatedTs(a) || (b.id < a.id ? -1 : 1));
  const page = filtered.slice(0, limit);
  const last = page[page.length - 1];
  const more = filtered.length > limit || !exhausted;
  const srvCur = nextBeforeTs !== undefined && nextBeforeId ? { before_ts: nextBeforeTs, before_id: nextBeforeId } : null;
  const lastCur = last ? { before_ts: nodeCreatedTs(last), before_id: last.id } : null;
  const nextCursor = more ? (filtered.length <= limit ? (srvCur ?? lastCur) : (lastCur ?? srvCur)) : null;
  const postIds = new Set(page.map((p) => p.id));
  return {
    ok: true,
    channel,
    posts: page.map(mapRawNodeToWire),
    edges: uniqEdges.filter((e) => postIds.has(e.src) || postIds.has(e.dst.replace(/^node:/, ''))),
    reply_summaries: replySummaries,
    has_more: Boolean(nextCursor),
    next_cursor: nextCursor,
    head_ts: headTs,
    ...(isHead ? { read_markers: readMarkers, queued_wakes: wakeNodes.map(mapRawNodeToWire) } : {}),
  };
}

function readScopeScopeKeyForTarget(path: string, targetId: string): string {
  if (path.startsWith('/api/channels/')) return !targetId || targetId === 'main' ? 'main' : `channel:${targetId}`;
  return `thread:${targetId}`;
}

async function putMonotonicReadMarker(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  principal: string,
  scopeKey: string,
  incomingSeq: number,
  clientOpId: string,
  sig?: AbortSignal,
): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }> {
  const pk = `rm:${DS_ENC.encode(principal).byteLength}:${principal}:${scopeKey}`;
  const clamped = Math.max(0, Math.trunc(incomingSeq));
  const tbl = await v1TableQuery(client, ds, 'ui_read_markers', sig, 200);
  if (!tbl.resp.ok) return { resp: tbl.resp, data: tbl.data };
  let existingSeq = 0;
  let existingVer: number | undefined;
  for (let i = 0; i < tbl.rows.length; i++) {
    const r = tbl.rows[i]!;
    if (dsStrOf(r['id']) === pk || (dsStrOf(r['principal']) === principal && dsStrOf(r['scope_key']) === scopeKey)) {
      const s = r['last_read_seq'];
      if (typeof s === 'number' && Number.isSafeInteger(s) && s > existingSeq) existingSeq = s;
      existingVer = tbl.rowVersions[i];
      break;
    }
  }
  const nextSeq = Math.max(existingSeq, clamped);
  const preconditions = existingVer !== undefined
    ? [{ TableVersion: { table: 'ui_read_markers', pk: { Text: pk }, expected: existingVer } }]
    : [];
  return v1Post(client, ds, 'commit', {
    preconditions,
    ops: [{
      TablePut: {
        table: 'ui_read_markers',
        pk: { Text: pk },
        values: {
          id: { Text: pk },
          principal: { Text: principal },
          scope_key: { Text: scopeKey },
          last_read_seq: { Int: nextSeq },
        },
        silent: true,
      },
    }],
    client_op_id: clientOpId,
  }, sig);
}

export async function swarmDirectFetch(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string; readonly directStore?: boolean | SwarmDirectStoreConfig; readonly mode?: unknown },
  url: string,
  init?: RequestInit,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<Response | null> {
  const ds = await resolveSwarmDirectStore(client, undefined, fx);
  if (!ds) return null;
  const sig = init?.signal ?? new AbortController().signal;
  const method = (init?.method ?? 'GET').toUpperCase();
  const parsedUrl = new URL(url, 'http://localhost');
  const path = parsedUrl.pathname;
  const principal = ds.principal?.includes(':') ? ds.principal : `human:${ds.principal || 'owner'}`;

  let body: Record<string, unknown> = {};
  if (typeof init?.body === 'string' && init.body.trim()) {
    try {
      const p: unknown = JSON.parse(init.body);
      if (dsIsRec(p)) body = p;
    } catch { /* ignore */ }
  }

  if (method === 'GET' || method === 'HEAD') {
    const inm = init?.headers ? new Headers(init.headers).get('if-none-match') : null;
    if (path === '/api/channels') {
      const [uRes, pRes] = await Promise.all([
        v1QueryNodes(client, ds, ['user_channel'], sig, 200, fx),
        v1QueryNodes(client, ds, ['plugin_channel'], sig, 200, fx),
      ]);
      for (const r of [uRes, pRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      const disabled = peekDocDisabledPlugins();
      const channels: Record<string, unknown>[] = [{ id: 'main', label: 'main', description: '', source: 'builtin', editable: false }];
      for (const n of uRes.nodes) { const c = mapUserChannelRecord(n); if (c) channels.push(c); }
      for (const n of pRes.nodes) { const c = mapPluginChannelRecord(n, disabled); if (c && c['visible'] === true) channels.push(c); }
      return jsonResp(200, { ok: true, channels });
    }
    if (path.startsWith('/api/channels/')) {
      const cid = decodeURIComponent(path.slice('/api/channels/'.length).split('/')[0] ?? '');
      const rd = await v1ReadNode(client, ds, `channel:${cid}`, sig, fx);
      if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      const pc = rd.node ? mapPluginChannelRecord(rd.node, peekDocDisabledPlugins()) : null;
      const c = rd.node ? (mapUserChannelRecord(rd.node) ?? (pc?.['visible'] === true ? pc : null)) : null;
      if (!c) return jsonResp(404, { error: `Channel '${cid}' not found` });
      return jsonResp(200, { ok: true, channel: c });
    }
    if (path === '/api/feed') {
      const limit = Math.max(1, Math.min(200, Math.trunc(Number(parsedUrl.searchParams.get('limit') ?? '75') || 75)));
      const beforeTsRaw = parsedUrl.searchParams.get('before_ts');
      const beforeTsNum = beforeTsRaw !== null && beforeTsRaw.trim() !== '' ? Number(beforeTsRaw) : Number.NaN;
      const hasCursor = Number.isFinite(beforeTsNum);
      const beforeTs = hasCursor ? Math.trunc(beforeTsNum) : undefined;
      const beforeId = hasCursor ? (parsedUrl.searchParams.get('before_id')?.trim() || undefined) : undefined;
      const threadRootId = parsedUrl.searchParams.get('thread_root_id')?.trim() ?? '';
      if (threadRootId) {
        const startRes = await v1ReadNode(client, ds, threadRootId, sig, fx, null);
        if (!startRes.resp.ok) return jsonResp(startRes.resp.status, startRes.data);
        if (!startRes.node) return jsonResp(404, { ok: false, error: 'Thread root not found' });
        let rootNode = startRes.node;
        const walkResps: Response[][] = [[startRes.resp]];
        const seen = new Set<string>([rootNode.id]);
        for (let hop = 0; hop < 8 && !rootNode.tags.includes('branch'); hop++) {
          const edRes = await v1ReadEdges(client, ds, rootNode.id, 'replies_to', sig, fx);
          if (!edRes.resp.ok) return jsonResp(edRes.resp.status, edRes.data);
          walkResps.push([edRes.resp]);
          const parentId = edRes.edges[0]?.dst.replace(/^node:/, '').trim()
            || dsStrOf(rootNode.body['reply_to']).trim()
            || dsStrOf(rootNode.body['thread_id']).trim();
          if (!parentId || seen.has(parentId)) break;
          seen.add(parentId);
          const pRes = await v1ReadNode(client, ds, parentId, sig, fx, null);
          if (!pRes.resp.ok) return jsonResp(pRes.resp.status, pRes.data);
          walkResps.push([pRes.resp]);
          if (!pRes.node) break;
          rootNode = pRes.node;
        }
        const treeRes = await v1QueryIncomingTree(client, ds, {
          root_id: rootNode.id,
          edge_kinds: ['replies_to'],
          exclusion: { exclude_tags: ['superseded'] },
          limit,
          ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
          ...(beforeId ? { before_id: beforeId } : {}),
        }, sig, fx, null);
        if (!treeRes.resp.ok) return jsonResp(treeRes.resp.status, treeRes.data);
        const meta = await deriveSwarmCompositeMeta('feed:thread', {
          root: rootNode.id, req: threadRootId, limit,
          ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
          ...(beforeId ? { before_id: beforeId } : {}),
        }, ds.storeId, [...walkResps, [treeRes.resp]]);
        return respondWithCompositeEtag(inm, meta, () =>
          buildThreadFeedPayload(rootNode, treeRes.nodes, treeRes.edges, treeRes.hasMore, treeRes.nextBeforeTs, treeRes.nextBeforeId));
      }
      const channel = normalizeChannelParam(parsedUrl.searchParams.get('channel')) || 'main';
      const sourceView = parsedUrl.searchParams.get('source_view')?.trim() || '';
      const chGroups: Response[][] = [];
      let otherChannels: string[] = [];
      if (channel === 'main') {
        const [uCh, pCh] = await Promise.all([
          v1QueryNodes(client, ds, ['user_channel'], sig, 200, fx, { maxPages: 1 }),
          v1QueryNodes(client, ds, ['plugin_channel'], sig, 200, fx, { maxPages: 1 }),
        ]);
        for (const r of [uCh, pCh]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
        chGroups.push([...uCh.resps], [...pCh.resps]);
        const cids = new Set<string>();
        for (const n of uCh.nodes) { const c = mapUserChannelRecord(n); const id = dsStrOf(c?.['id']).trim(); if (id && id !== 'main') cids.add(`channel:${id}`); }
        for (const n of pCh.nodes) { const c = mapPluginChannelRecord(n); const id = dsStrOf(c?.['id']).trim(); if (id && id !== 'main') cids.add(`channel:${id}`); }
        otherChannels = [...cids].sort();
      }
      const excludeTags = ['superseded', 'ephemeral', 'deleted', ...otherChannels];
      const reqTags = channel === 'main'
        ? (sourceView ? [`view:${sourceView}`] : [])
        : [`channel:${channel}`, ...(sourceView ? [`view:${sourceView}`] : [])];
      const msgP = v1QueryNodes(client, ds, ['message', ...reqTags], sig, limit, fx, {
        maxPages: 1,
        exclusion: { exclude_tags: excludeTags },
        excludeOutEdgeKinds: ['replies_to', 'forked_from'],
        ...(beforeTs !== undefined ? { beforeTs } : {}),
        ...(beforeId ? { beforeId } : {}),
        incomingSummary: { edge_kinds: ['replies_to'], exclusion: { exclude_tags: ['superseded'] }, max_owners: 3, max_descendants: 200 },
      });
      const [mRes, rmRes, wRes] = !hasCursor
        ? await Promise.all([
          msgP,
          v1TableQuery(client, ds, 'ui_read_markers', sig, 200, fx),
          v1QueryNodes(client, ds, ['swarm_wake'], sig, 100, fx, { maxPages: 1 }),
        ])
        : [await msgP, null, null] as const;
      if (!mRes.resp.ok) return jsonResp(mRes.resp.status, mRes.data);
      if (wRes && !wRes.resp.ok) return jsonResp(wRes.resp.status, wRes.data);
      if (rmRes && (rmRes.resp.status === 401 || rmRes.resp.status === 403)) return jsonResp(rmRes.resp.status, rmRes.data);
      const groups: (readonly Response[])[] = [
        ...chGroups,
        mRes.resps,
        ...(rmRes ? [[rmRes.resp]] : []),
        ...(wRes ? [wRes.resps] : []),
      ];
      const meta = await deriveSwarmCompositeMeta('feed:channel', {
        channel, limit, principal: !hasCursor ? principal : '',
        ...(sourceView ? { source_view: sourceView } : {}),
        ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
        ...(beforeId ? { before_id: beforeId } : {}),
      }, ds.storeId, groups);
      return respondWithCompositeEtag(inm, meta, () => buildChannelFeedPayload(
        channel, limit, beforeTs, beforeId, mRes.nodes, mRes.edges, mRes.summaries, mRes.exhausted,
        mRes.nextBeforeTs, mRes.nextBeforeId, rmRes?.rows ?? [], wRes?.nodes ?? [], principal, !hasCursor,
      ));
    }
    if (path.startsWith(SWARM_NODES_PREFIX) && path.endsWith('/body')) {
      const id = decodeURIComponent(path.slice(SWARM_NODES_PREFIX.length, -'/body'.length));
      const rd = await v1ReadNode(client, ds, id, sig, fx);
      if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      if (!rd.node) return jsonResp(404, { error: `Node '${id}' not found` });
      return jsonResp(200, {
        ok: true,
        id: rd.node.id,
        body: rd.node.body,
        text: dsStrOf(rd.node.body['text'], dsStrOf(rd.node.body['body'])),
        version: rd.node.version,
        updated_at: rd.node.updated_at,
      });
    }
    if (path === '/api/waiting') {
      const [tRes, mRes] = await Promise.all([
        v1QueryNodes(client, ds, ['task'], sig, 200, fx, { maxPages: 2, exclusion: { exclude_tags: [...TERMINAL_TASK_TAGS] } }),
        v1QueryNodes(client, ds, ['message'], sig, 200, fx, { maxPages: 2, exclusion: { exclude_tags: ['superseded', 'deleted'] } }),
      ]);
      for (const r of [tRes, mRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      const items: Record<string, unknown>[] = [];
      for (const n of [...tRes.nodes, ...mRes.nodes]) {
        const waits = extractWaitingOnFromNode(n);
        if (!waits.length) continue;
        const isTask = n.tags.includes('task');
        const tid = dsStrOf(n.body['thread_id']).trim();
        const links = isTask
          ? [...new Set([tid, dsStrOf(n.body['origin_message_id']).trim(), dsStrOf(n.body['message_id']).trim()].filter(Boolean))]
          : [];
        items.push({
          ...mapRawNodeToWire(n),
          node_id: n.id,
          kind: isTask ? 'task' : 'message',
          channel: nodeChannelOf(n),
          ...(tid ? { thread_id: tid } : {}),
          ...(links.length ? { linked_message_ids: links } : {}),
          waiting_on: waits,
        });
      }
      return jsonResp(200, { ok: true, store_id: ds.storeId, items });
    }
    if (path === '/api/brief') {
      const rawSrc = parsedUrl.searchParams.get('sources');
      const [{ resolveBriefSources, wantsBriefBindings }, { buildBriefPayload, collectActiveSnoozes }] = await Promise.all([import('./brief_sources.js'), import('./swarm_aux.js')]);
      const sources = resolveBriefSources(rawSrc !== null ? (rawSrc.trim() ? rawSrc.split(',') : []) : null, ds.briefSources);
      const srcList = [...sources].sort();
      const wantBindings = wantsBriefBindings(sources);
      const [tRes, bRes, iRes, ovRes] = await Promise.all([
        v1QueryNodes(client, ds, ['task'], sig, 200, fx, { maxPages: 2, exclusion: { exclude_tags: [...TERMINAL_TASK_TAGS] } }),
        wantBindings
          ? v1QueryNodes(client, ds, ['triage:pending'], sig, 200, fx, { maxPages: 2, exclusion: { exclude_tags: [...TERMINAL_BINDING_PHASE_TAGS] } })
          : Promise.resolve(null),
        v1QueryNodes(client, ds, ['inbox', 'status:pending'], sig, 200, fx, { maxPages: 2 }),
        v1ReadNode(client, ds, `state:${principal}:swarm.brief.default`, sig, fx),
      ]);
      for (const r of [tRes, ...(bRes ? [bRes] : []), iRes, ovRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      const bNodes = bRes ? bRes.nodes : [];
      const now = Date.now();
      const snz = collectActiveSnoozes(ovRes.node, now, iRes.nodes, tRes.nodes, bNodes);
      const meta = await deriveSwarmCompositeMeta(
        'brief',
        { principal, snoozed: snz.ids, sources: srcList },
        ds.storeId,
        [tRes.resps, ...(bRes ? [bRes.resps] : []), iRes.resps, [ovRes.resp]],
      );
      const headSeq = Number(meta.headers['x-imp-store-seq'] ?? '0') || 0;
      const truncated = !tRes.exhausted || (bRes !== null && !bRes.exhausted) || !iRes.exhausted;
      return respondWithCompositeEtag(inm, meta, () => buildBriefPayload(
        tRes.nodes, bNodes, iRes.nodes, ovRes.node, now, snz.ids, snz.nextExpiryMs,
        extractWaitingOnFromNode, { storeId: ds.storeId, principal, headSeq, truncated, sources: srcList },
      ));
    }
    if (path === '/api/agents') {
      const [aRes, rRes] = await Promise.all([
        v1QueryNodes(client, ds, ['actor'], sig, 200, fx),
        v1QueryNodes(client, ds, ['agent_runtime'], sig, 200, fx),
      ]);
      for (const r of [aRes, rRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      return jsonResp(200, {
        ok: true,
        agents: aRes.nodes.map((await import('./swarm_aux.js')).mapActorToAgentRecord),
        agent_types: rRes.nodes.map((n) => ({ id: dsStrOf(n.body['runtime_id'], n.id), label: dsStrOf(n.body['display_name'], n.id), ui_order: dsNumOf(n.body['ui_order'], 0) })),
      });
    }
    if (path.startsWith('/api/agents/')) {
      const id = decodeURIComponent(path.slice('/api/agents/'.length).split('/')[0] ?? '');
      let rd = await v1ReadNode(client, ds, id.includes(':') ? id : `agent:${id}`, sig, fx);
      if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      if (!rd.node && !id.includes(':')) {
        rd = await v1ReadNode(client, ds, `actor:${id}`, sig, fx);
        if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
      }
      if (!rd.node) return jsonResp(404, { error: `Agent '${id}' not found` });
      return jsonResp(200, { ok: true, agent: (await import('./swarm_aux.js')).mapActorToAgentRecord(rd.node) });
    }
    if (path === '/api/roles/pools') {
      const [pRes, sRes] = await Promise.all([
        v1QueryNodes(client, ds, ['role_pool'], sig, 200, fx),
        v1ReadNode(client, ds, 'state:human:owner:swarm.pool.stopped', sig, fx),
      ]);
      for (const r of [pRes, sRes]) if (!r.resp.ok) return jsonResp(r.resp.status, r.data);
      const meta = await deriveSwarmCompositeMeta('roles/pools', {}, ds.storeId, [pRes.resps, [sRes.resp]]);
      return respondWithCompositeEtag(inm, meta, () => ({
        ok: true,
        pools: pRes.nodes.map((n) => ({
          role: dsStrOf(n.body['role'], n.id),
          lifecycle: dsStrOf(n.body['lifecycle'], 'scoped'),
          ...n.body,
        })),
        stopped: sRes.node?.body ?? {},
      }));
    }
    if (path === '/api/models/catalog') {
      const [mRes, rRes, sRes] = await Promise.all([
        v1TableQuery(client, ds, 'models', sig, 1000, fx),
        v1QueryNodes(client, ds, ['agent_runtime'], sig, 200, fx),
        v1QueryNodes(client, ds, ['plugin_setup'], sig, 200, fx),
      ]);
      if (!mRes.resp.ok && mRes.resp.status !== 400 && mRes.resp.status !== 404) {
        return jsonResp(mRes.resp.status, mRes.data);
      }
      if (!rRes.resp.ok) return jsonResp(rRes.resp.status, rRes.data);
      return jsonResp(200, { ok: true, ...(await import('./brief_sources.js')).buildModelCatalogPayload(mRes.rows, rRes.nodes, sRes.resp.ok ? sRes.nodes : []) });
    }
    if (path.startsWith('/api/ops/')) {
      const opId = decodeURIComponent(path.slice('/api/ops/'.length));
      const pRes = await probeSwarmDirectOp(client, ds, opId, sig, fx);
      return jsonResp(pRes.httpStatus ?? (pRes.status === 'unknown' ? 409 : pRes.status === 'missing' ? 404 : 200), pRes);
    }
    return jsonResp(404, { ok: false, code: 'E_DIRECT_STORE_UNSUPPORTED_ROUTE', error: `Unsupported Direct-Store GET ${path}` });
  }

  if (path === '/api/read' && method === 'POST') {
    const { resp, data } = await v1Post(client, ds, 'read', { op: 'read', read: body, max_body_bytes: V1_MAX_BODY_BYTES }, sig, fx);
    if (!resp.ok) return jsonResp(resp.status, data);
    return jsonResp(200, dsIsRec(data['result']) ? data['result'] : {});
  }

  const hdrOpId = init?.headers ? (new Headers(init.headers).get('idempotency-key') ?? '') : '';
  const randOpId = typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? `op_${crypto.randomUUID()}`
    : `op_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`;
  const clientOpId = dsStrOf(body['client_op_id'], hdrOpId).trim() || randOpId;
  const meta = await opMetaFor(clientOpId);

  if (path === '/api/channels' && method === 'POST') {
    const name = dsStrOf(body['name']).trim().toLowerCase().replace(/^#/, '');
    const description = dsStrOf(body['description']).trim();
    const nodeId = `channel:${name}`;
    const nodeBody = { name, label: name, description, source: 'user', created_by: principal, created_at: meta.tsMs, updated_at: meta.tsMs };
    const { resp, data } = await v1Post(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: nodeId, expected: 0 } }],
      ops: [{ PutNode: { id: nodeId, tags: ['channel', 'user_channel', nodeId], body: nodeBody } }],
      client_op_id: clientOpId,
    }, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, {
      ok: true,
      seq: headSeq,
      head_seq: headSeq,
      deduped: data['deduped'] === true,
      channel: { id: name, ...nodeBody, editable: true, version: 1 },
    });
  }

  if (path.startsWith('/api/channels/') && path.endsWith('/read') && method === 'POST') {
    const cid = decodeURIComponent(path.slice('/api/channels/'.length, -'/read'.length));
    const scopeKey = readScopeScopeKeyForTarget(path, cid);
    const seqVal = dsNumOf(body['seq'], dsNumOf(body['last_read_seq'], 0));
    const { resp, data } = await putMonotonicReadMarker(client, ds, principal, scopeKey, seqVal, clientOpId, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, seq: headSeq, head_seq: headSeq });
  }

  if (path.startsWith('/api/channels/') && (method === 'PATCH' || method === 'DELETE')) {
    const cid = decodeURIComponent(path.slice('/api/channels/'.length));
    if (method === 'DELETE') {
      const { resp, data } = await dispatchSwarmDirectCommand(client, ds, 'channel.delete', 'one_way', { id: cid }, clientOpId, [], [], sig);
      if (!resp.ok) return jsonResp(resp.status, data);
      const headSeq = dsNumOf(data['head_seq'], 0);
      return jsonResp(200, { ok: true, id: cid, deleted: true, moved_messages: 0, moved_tasks: 0, removed_subscriptions: 0, seq: headSeq, head_seq: headSeq });
    }
    const nextName = dsStrOf(body['name']).trim().toLowerCase().replace(/^#/, '');
    if (nextName && nextName !== cid) {
      const { resp, data } = await dispatchSwarmDirectCommand(client, ds, 'channel.rename', 'two_way', { id: cid, ...body }, clientOpId, [], [], sig);
      if (!resp.ok) return jsonResp(resp.status, data);
      const headSeq = dsNumOf(data['head_seq'], 0);
      return jsonResp(200, { ok: true, seq: headSeq, head_seq: headSeq, previous_id: cid, renamed: true, changed: true, channel: { id: nextName, label: nextName, description: dsStrOf(body['description']), source: 'user', editable: true } });
    }
    const rd = await v1ReadNode(client, ds, `channel:${cid}`, sig);
    if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
    if (!rd.node) return jsonResp(404, { error: `Channel '${cid}' not found` });
    const expVer = typeof body['expected_version'] === 'number' ? body['expected_version'] : rd.node.version;
    const nextBody = { ...rd.node.body, description: dsStrOf(body['description'], dsStrOf(rd.node.body['description'])), updated_at: meta.tsMs };
    const { resp, data } = await v1Post(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: rd.node.id, expected: expVer } }],
      ops: [{ PutNode: { id: rd.node.id, tags: rd.node.tags, body: nextBody } }],
      client_op_id: clientOpId,
    }, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, seq: headSeq, head_seq: headSeq, previous_id: cid, renamed: false, changed: true, channel: mapUserChannelRecord({ ...rd.node, body: nextBody, version: rd.node.version + 1 }) });
  }

  if ((path === SWARM_REPLY_PATH || (path.startsWith(SWARM_NODES_PREFIX) && path.endsWith('/reply'))) && method === 'POST') {
    const nodeTarget = path.startsWith(SWARM_NODES_PREFIX) ? decodeURIComponent(path.slice(SWARM_NODES_PREFIX.length, -'/reply'.length)) : '';
    const replyTo = dsStrOf(body['node_id'], nodeTarget).trim();
    let threadId = dsStrOf(body['thread_id']).trim();
    if (!threadId && replyTo) {
      const parentRd = await v1ReadNode(client, ds, replyTo, sig);
      threadId = dsStrOf(parentRd.node?.body['thread_id']).trim() || replyTo;
    }
    const channel = dsStrOf(body['channel'], 'main').trim() || 'main';
    const text = dsStrOf(body['body'], dsStrOf(body['text']));
    const sourceView = dsStrOf(body['source_view']).trim() === 'brief' ? 'brief' : '';
    const tags = ['message', ...(channel !== 'main' ? [`channel:${channel}`] : []), ...(sourceView ? ['view:brief'] : [])];
    const msgBody = {
      text,
      body: text,
      author: principal,
      channel,
      ...(threadId ? { thread_id: threadId } : {}),
      ...(replyTo ? { reply_to: replyTo } : {}),
      ...(sourceView ? { source_view: sourceView } : {}),
      ...(Array.isArray(body['attachments']) ? { attachments: body['attachments'] } : {}),
      ...(Array.isArray(body['mentions']) ? { mentions: body['mentions'] } : {}),
      created_at: meta.tsMs,
    };
    const ops: Record<string, unknown>[] = [{ PutNode: { id: meta.msgId, tags, body: msgBody } }];
    if (replyTo) ops.push({ PutEdge: { src: meta.msgId, dst: `node:${replyTo}`, kind: 'replies_to' } });
    const { resp, data } = await v1Post(client, ds, 'commit', {
      preconditions: [{ NodeVersion: { id: meta.msgId, expected: 0 } }],
      ops,
      client_op_id: clientOpId,
    }, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    if (sourceView && replyTo && data['deduped'] !== true) {
      await swarmDirectFetch(client, `${SWARM_NODES_PREFIX}${encodeURIComponent(replyTo)}/waiting`, {
        method: 'POST',
        body: JSON.stringify({ remove: [principal, 'role:human'], reason: 'replied' }),
        signal: sig,
      }, fx);
    }
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, id: meta.msgId, seq: headSeq, head_seq: headSeq, deduped: data['deduped'] === true });
  }

  if (path.startsWith(SWARM_NODES_PREFIX) && path.endsWith('/read') && method === 'POST') {
    const nid = decodeURIComponent(path.slice(SWARM_NODES_PREFIX.length, -'/read'.length));
    const scopeKey = readScopeScopeKeyForTarget(path, nid);
    const seqVal = dsNumOf(body['seq'], dsNumOf(body['last_read_seq'], 0));
    const { resp, data } = await putMonotonicReadMarker(client, ds, principal, scopeKey, seqVal, clientOpId, sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    return jsonResp(200, { ok: true, seq: headSeq, head_seq: headSeq });
  }

  const mkVerbIo = () => ({
    storeId: ds.storeId,
    principal,
    clientOpId,
    tsMs: meta.tsMs,
    signal: sig ?? new AbortController().signal,
    readNode: (id: string, rs: AbortSignal) => v1ReadNode(client, ds, id, rs, fx, null),
    commit: (b: Record<string, unknown>, cs: AbortSignal) => v1Post(client, ds, 'commit', b, cs, fx),
  });

  if (path.startsWith(SWARM_NODES_PREFIX) && path.endsWith('/waiting') && method === 'POST') {
    const nid = decodeURIComponent(path.slice(SWARM_NODES_PREFIX.length, -'/waiting'.length));
    const rd = await v1ReadNode(client, ds, nid, sig, fx);
    if (!rd.resp.ok) return jsonResp(rd.resp.status, rd.data);
    if (!rd.node) return jsonResp(404, { error: `Node '${nid}' not found` });
    const removeSet = new Set(dsStrArr(body['remove']).map((s) => s.trim().replace(/^waiting:/, '')).filter(Boolean));
    const removedWaitTags = rd.node.tags.filter((t) => t.startsWith('waiting:') && removeSet.has(t.slice('waiting:'.length)));
    const remainingWaitTags = rd.node.tags.filter((t) => t.startsWith('waiting:') && !removeSet.has(t.slice('waiting:'.length)));
    const remainingHasHuman = remainingWaitTags.some(
      (t) => t.startsWith('waiting:human:') || t === 'waiting:role:human' || t === 'waiting:role:owner' || t === 'waiting:role:admin',
    );
    const remainingEmpty = remainingWaitTags.length === 0;
    const removedAttnTags = removedWaitTags.length > 0 && !remainingHasHuman
      ? rd.node.tags.filter((t) => t.startsWith('attention:') && (remainingEmpty || t !== 'attention:stalled'))
      : [];
    const tagsToRemove = [...removedWaitTags, ...removedAttnTags];
    const prevWaits = extractWaitingOnFromNode(rd.node);
    const nextWaits = prevWaits.filter((w) => !removeSet.has(dsStrOf(w['wait_target'])));
    const hasBodyWaits = Array.isArray(rd.node.body['waiting_on']) && nextWaits.length !== prevWaits.length;
    if (tagsToRemove.length === 0 && !hasBodyWaits) {
      return jsonResp(200, { ok: true, version: rd.node.version, changed: false, waiting_on: nextWaits });
    }
    const ops: Record<string, unknown>[] = [];
    if (tagsToRemove.length > 0) {
      ops.push({ RemoveTags: { id: rd.node.id, tags: tagsToRemove, actor: principal } });
    }
    if (hasBodyWaits) {
      ops.push({ PatchNode: { id: rd.node.id, patch: { waiting_on: nextWaits, updated_at: meta.tsMs }, actor: principal } });
    }
    const reason = dsStrOf(body['reason']).trim() || 'cleared';
    const requester = rd.node.owner && rd.node.owner !== 'store' ? rd.node.owner : '';
    for (const tag of removedWaitTags) {
      const target = tag.slice('waiting:'.length);
      const col = target.indexOf(':');
      const targetKind = col > 0 ? target.slice(0, col) : 'unknown';
      if (targetKind === 'human' || targetKind === 'agent' || targetKind === 'role') {
        ops.push({ DeleteEdge: { actor: principal, src: rd.node.id, dst: target, kind: 'awaits' } });
      }
      ops.push({
        EmitEvent: {
          kind: 'wait.resolved',
          actor: principal,
          target: rd.node.id,
          payload: {
            node_id: rd.node.id,
            tag,
            wait_target: target,
            target_kind: targetKind,
            resolved_by: principal,
            reason,
            ...(requester ? { requester } : {}),
          },
        },
      });
    }
    const nextVersion = rd.node.version + (tagsToRemove.length > 0 ? 1 : 0) + (hasBodyWaits ? 1 : 0);
    return (await import('./brief_sources.js')).commitWaitClear(mkVerbIo(), rd.node, body, ops, removedWaitTags.length > 0, nextVersion, nextWaits);
  }

  if (path === SWARM_BRIEF_ACTIONS_PATH && method === 'POST') {
    const action = dsStrOf(body['action']).trim();
    const itemId = dsStrOf(body['item_id']).trim();
    if (action === 'dismiss' || action === 'undismiss' || action === 'snooze' || action === 'unsnooze') {
      return (await import('./brief_sources.js')).commitBriefCanonicalAction(mkVerbIo(), action, itemId, body);
    }
    const door = action === 'approve' || action === 'reject' ? 'one_way' : 'two_way';
    const { resp, data } = await dispatchSwarmDirectCommand(client, ds, `brief.${action || 'action'}`, door, body, clientOpId, [], [], sig);
    return resp.ok ? jsonResp(200, { ok: true, head_seq: dsNumOf(data['head_seq'], 0) }) : jsonResp(resp.status, data);
  }

  if (path.startsWith('/api/tasks/') && method === 'PATCH') {
    const tid = decodeURIComponent(path.slice('/api/tasks/'.length).split('/')[0] ?? '');
    return (await import('./brief_sources.js')).commitTaskPatchTransition(mkVerbIo(), tid, body);
  }

  if (method === 'POST') {
    const pathSegs = path.replace(/\/+$/, '').split('/').filter(Boolean);
    if (pathSegs.length === 4 && pathSegs[0] === 'api' && pathSegs[1] === 'inbox' && pathSegs[3] === 'respond') {
      return (await import('./brief_sources.js')).commitInboxDecisionRespond(mkVerbIo(), path, body);
    }
    if (pathSegs.length === 5 && pathSegs[0] === 'api' && pathSegs[1] === 'plugins' && pathSegs[3] === 'setup' && pathSegs[4] === 'models') {
      return (await import('./swarm_aux.js')).dispatchSetupModels(mkVerbIo(), decodeURIComponent(pathSegs[2]!), body);
    }
  }

  if (path.startsWith('/api/agents') || path.startsWith('/api/roles/pools')) {
    const isPool = path.startsWith('/api/roles/pools');
    const rest = (isPool ? path.slice('/api/roles/pools'.length) : path.slice('/api/agents'.length)).replace(/^\/+/, '');
    const parts = rest ? rest.split('/').map((s) => decodeURIComponent(s)) : [];
    const target = parts[0] ?? '';
    const sub = parts[1] ?? '';
    const op = isPool
      ? (method === 'DELETE' ? 'role_pool.delete' : `role_pool.${sub || 'update'}`)
      : (method === 'POST' && !target ? 'agent.create' : method === 'DELETE' ? 'agent.delete' : method === 'PATCH' ? 'agent.update' : `agent.${sub || 'action'}`);
    if (!isPool && (op === 'agent.create' || (op === 'agent.update' && !sub) || (op === 'agent.model' && method === 'POST'))) {
      return (await import('./swarm_aux.js')).commitAgentMutation(mkVerbIo(), op.slice(6) as 'create' | 'update' | 'model', target, body);
    }
    const delPlan = !isPool && op === 'agent.delete' && !sub
      ? await (await import('./swarm_aux.js')).planAgentDelete(mkVerbIo(), target)
      : null;
    if (delPlan && 'err' in delPlan) return delPlan.err;
    const door: 'two_way' | 'one_way' = method === 'DELETE' ? 'one_way' : 'two_way';
    const cmdParams = { ...(target ? { [isPool ? 'role' : 'id']: target } : {}), ...body };
    const { resp, data } = await dispatchSwarmDirectCommand(client, ds, op, door, cmdParams, clientOpId, delPlan?.ops ?? [], delPlan?.pre ?? [], sig);
    if (!resp.ok) return jsonResp(resp.status, data);
    const headSeq = dsNumOf(data['head_seq'], 0);
    if (method === 'DELETE') return jsonResp(200, { ok: true, deleted: true, head_seq: headSeq });
    if (isPool && sub === 'model') {
      const m = dsStrOf(body['model']);
      return jsonResp(200, {
        ok: true,
        head_seq: headSeq,
        role: target,
        model: m,
        updated_role_model: true,
        pool: { role: target, lifecycle: 'scoped', effective_model: m, config_writable: true, model_editable: true },
      });
    }
    if (sub === 'stop' || sub === 'resume') {
      return jsonResp(200, {
        ok: true,
        head_seq: headSeq,
        principal: target,
        action: sub,
        paused: sub === 'stop',
        stopped: sub === 'stop',
      });
    }
    return jsonResp(200, { ok: true, head_seq: headSeq, agent: { id: target || dsStrOf(body['id']), ...cmdParams } });
  }

  return jsonResp(404, { ok: false, code: 'E_DIRECT_STORE_UNSUPPORTED_ROUTE', error: `Unsupported Direct-Store ${method} ${path}` });
}
