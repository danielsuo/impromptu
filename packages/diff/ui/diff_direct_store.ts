// Pure 6-primitive Option B Direct-Store adapter for packages/diff/ui (lazy-loaded).
import { awaitCommandResult, dispatchCommand } from '@imp/core/commands.js';
import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import type { ImpClient } from '@imp/core/host/client';
import type { JsonObject, NodeRecord, OutboxActionContext, OutboxEntry, SyncTransport, TransportCommitResult } from '@imp/core/state';
import type { ChangeListItem, DiffDegradedStore, DiffListResp, DiffProviderCaps, ProviderDescribe, ReviewProviderCaps } from './diff_types.js';

export interface DiffDirectStoreEntry {
  readonly id: string;
  readonly url: string;
}

export interface DiffDirectStoreConfig {
  readonly stores: readonly DiffDirectStoreEntry[];
  readonly activeStoreId?: string;
}

export type DiffClientLike = Pick<ImpClient, 'fetch' | 'baseUrl'>;

const STORE_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const BAD_URL_RE = /[\x00-\x1f\x7f]|^(?:javascript|data|vbscript):|\/\/[^/@]*@/i;
const STORE_V1 = '/api' + '/v1';
const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);
const asStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const isSafeInt = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;

const CLIENT_CACHE = new WeakMap<object, DiffDirectStoreConfig | null>();
const CLIENT_INFLIGHT = new WeakMap<object, Promise<DiffDirectStoreConfig | null>>();

function raceSignal<T>(p: Promise<T>, signal?: AbortSignal): Promise<T | null> {
  if (!signal) return p;
  if (signal.aborted) return Promise.resolve(null);
  return new Promise<T | null>((resolve, reject) => {
    const onAbort = () => resolve(null);
    signal.addEventListener('abort', onAbort, { once: true });
    p.then(
      (v) => { signal.removeEventListener('abort', onAbort); resolve(v); },
      (e) => { signal.removeEventListener('abort', onAbort); reject(e); },
    );
  });
}

export function parseDiffStoreConfig(raw: unknown): DiffDirectStoreConfig | null {
  if (!isObj(raw) || !Array.isArray(raw['stores'])) return null;
  const seen = new Set<string>();
  const stores: DiffDirectStoreEntry[] = [];
  for (const it of raw['stores']) {
    if (!isObj(it)) return null;
    const id = STORE_ID_RE.test(asStr(it['id'])) ? asStr(it['id']) : '';
    const u = id ? asStr(it['url']).replace(/\/+$/, '') : '';
    if (!u || BAD_URL_RE.test(u) || (!u.startsWith('/stores/') && !/^https?:\/\//i.test(u)) || seen.has(id)) return null;
    seen.add(id);
    stores.push({ id, url: u });
  }
  if (!stores.length) return null;
  const act = asStr(raw['activeStoreId']) || asStr(raw['default_store']);
  return { stores, ...(act && seen.has(act) ? { activeStoreId: act } : {}) };
}

export function isDiffDirectStoreCandidate(): boolean {
  if (parseDiffStoreConfig((globalThis as Record<string, unknown>)['__impDirectStoreConfig'])) return true;
  return typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
}

export async function resolveDiffDirectStore(
  client: DiffClientLike,
  signal?: AbortSignal,
): Promise<DiffDirectStoreConfig | null> {
  const fromGlobal = parseDiffStoreConfig((globalThis as Record<string, unknown>)['__impDirectStoreConfig']);
  if (fromGlobal) return fromGlobal;
  if (CLIENT_CACHE.has(client)) return CLIENT_CACHE.get(client) ?? null;
  if (typeof document === 'undefined' || !document.querySelector?.('meta[name="imp-static-shell"][content="1"]')) {
    return null;
  }
  const inflight = CLIENT_INFLIGHT.get(client);
  if (inflight) return raceSignal(inflight, signal);
  const job = client
    .fetch('/config.json', { cache: 'no-store', credentials: 'same-origin' })
    .then(async (r) => {
      if (r.status === 404 || r.status === 204 || (r.status >= 400 && r.status < 500)) {
        CLIENT_CACHE.set(client, null);
        return null;
      }
      if (!r.ok) return null;
      const j: unknown = await r.json().catch(() => null);
      const parsed = parseDiffStoreConfig(j);
      CLIENT_CACHE.set(client, parsed);
      return parsed;
    })
    .catch(() => null)
    .finally(() => {
      CLIENT_INFLIGHT.delete(client);
    });
  CLIENT_INFLIGHT.set(client, job);
  return raceSignal(job, signal);
}

export function resolveDiffStoreBase(cfg: DiffDirectStoreConfig, client: DiffClientLike, storeId?: string): string {
  const want = (storeId ?? '').trim();
  let entry: DiffDirectStoreEntry | undefined;
  if (want && want !== 'default') {
    entry = cfg.stores.find((s) => s.id === want);
    if (!entry) {
      throw Object.assign(new Error(`Unknown store_id: ${want}`), { status: 404, code: 'E_UNKNOWN_STORE' });
    }
  } else {
    entry = cfg.stores.find((s) => s.id === cfg.activeStoreId) ?? cfg.stores[0]!;
  }
  let u = entry.url.replace(/\/+$/, '');
  const bp = (client.baseUrl ?? '').replace(/\/+$/, '');
  if (u.startsWith('/') && bp && u.startsWith(`${bp}/`)) {
    u = u.slice(bp.length);
  }
  return u;
}

async function storeRead(
  client: DiffClientLike,
  storeBase: string,
  read: unknown,
  signal?: AbortSignal,
): Promise<{ readonly result: Record<string, unknown>; readonly headSeq: number }> {
  const resp = await client.fetch(`${storeBase}${STORE_V1}/read`, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify({ op: 'read', read }),
    ...(signal ? { signal } : {}),
  });
  const raw: unknown = await resp.json().catch(() => null);
  const obj = isObj(raw) ? raw : {};
  if (!resp.ok) {
    throw Object.assign(new Error(asStr(obj['error']) || `Store read failed (${resp.status})`), {
      status: resp.status,
      ...(asStr(obj['code']) ? { code: asStr(obj['code']) } : {}),
    });
  }
  const seqHdr = resp.headers.get('x-imp-store-seq')?.trim() ?? '';
  const headSeq = /^\d+$/.test(seqHdr) ? Number(seqHdr) : 0;
  return { result: isObj(obj['result']) ? obj['result'] : {}, headSeq };
}

async function storeCommit(
  client: DiffClientLike,
  storeBase: string,
  req: { readonly clientOpId: string; readonly preconditions: readonly unknown[]; readonly ops: readonly unknown[]; readonly signal?: AbortSignal },
): Promise<{ readonly ok: true; readonly headSeq: number; readonly nodes: readonly unknown[]; readonly deduped: boolean } | { readonly ok: false; readonly result: TransportCommitResult; readonly status: number }> {
  // Serialize ONCE so retries remain byte-identical (compute_commit_request_hash).
  const serialized = JSON.stringify({
    client_op_id: req.clientOpId,
    preconditions: req.preconditions,
    ops: req.ops,
  });
  let resp: Response;
  try {
    resp = await client.fetch(`${storeBase}${STORE_V1}/commit`, {
      method: 'POST',
      cache: 'no-store',
      headers: { 'content-type': 'application/json', accept: 'application/json' },
      body: serialized,
      ...(req.signal ? { signal: req.signal } : {}),
    });
  } catch (e) {
    return {
      ok: false,
      status: 0,
      result: { ok: false, kind: 'network', message: e instanceof Error ? e.message : String(e), sent: true },
    };
  }
  const raw: unknown = await resp.json().catch(() => null);
  const obj = isObj(raw) ? raw : {};
  if (resp.status === 202) {
    return { ok: false, status: 202, result: { ok: false, kind: 'network', message: asStr(obj['error']) || 'Pending', sent: true } };
  }
  if (resp.ok) {
    const hs = obj['head_seq'];
    if (!isSafeInt(hs)) {
      return { ok: false, status: resp.status, result: { ok: false, kind: 'backend', message: 'Missing CommitResult.head_seq', sent: true } };
    }
    return {
      ok: true,
      headSeq: hs,
      nodes: Array.isArray(obj['nodes']) ? obj['nodes'] : [],
      deduped: obj['deduped'] === true,
    };
  }
  const code = asStr(obj['code']) || undefined;
  const message = asStr(obj['error']) || `Store commit HTTP ${resp.status}`;
  if (resp.status === 401) return { ok: false, status: 401, result: { ok: false, kind: 'auth_required', ...(code ? { code } : {}), message, sent: true } };
  if (code === 'E_OP_UNKNOWN') return { ok: false, status: resp.status, result: { ok: false, kind: 'unknown', code, message, sent: true } };
  if (code === 'E_IDEMPOTENCY_MISMATCH') return { ok: false, status: 409, result: { ok: false, kind: 'idempotency', code, message, sent: true } };
  if (resp.status === 409 || code === 'E_CAS_CONFLICT') {
    const sv = isSafeInt(obj['server_version']) ? obj['server_version'] : undefined;
    return {
      ok: false,
      status: 409,
      result: { ok: false, kind: 'precondition', code: code || 'E_CAS_CONFLICT', message, sent: true, ...(sv !== undefined ? { serverVersion: sv } : {}) },
    };
  }
  if (resp.status === 403) {
    return { ok: false, status: 403, result: { ok: false, kind: code === 'E_VETOED' ? 'vetoed' : 'permission', ...(code ? { code } : {}), message, sent: true } };
  }
  if (resp.status === 400 || resp.status === 404 || resp.status === 422) {
    return { ok: false, status: resp.status, result: { ok: false, kind: 'validation', ...(code ? { code } : {}), message, sent: true } };
  }
  return { ok: false, status: resp.status, result: { ok: false, kind: resp.status === 429 || resp.status >= 500 ? 'network' : 'backend', ...(code ? { code } : {}), message, sent: true } };
}

function toNodeRec(n: unknown): NodeRecord | null {
  if (!isObj(n) || typeof n['id'] !== 'string' || !isObj(n['body'])) return null;
  return {
    id: n['id'],
    tags: Array.isArray(n['tags']) ? n['tags'].filter((t): t is string => typeof t === 'string') : [],
    owner: typeof n['owner'] === 'string' ? n['owner'] : '',
    body: n['body'] as JsonObject,
    version: isSafeInt(n['version']) ? n['version'] : 1,
    updated_at: typeof n['updated_at'] === 'number' ? n['updated_at'] : 0,
  };
}

function createDiffCommandTransport(client: DiffClientLike, storeBase: string): SyncTransport {
  const inlineCmdNodes = new Map<string, { readonly node: NodeRecord; readonly headSeq: number }>();
  return {
    connect() { /* poll fallback in awaitCommandResult */ },
    async read(_storeId, query, signal) {
      if (query.kind === 'node') {
        const cached = inlineCmdNodes.get(query.id);
        if (cached) {
          inlineCmdNodes.delete(query.id);
          return { kind: 'node', node: cached.node, asOfSeq: cached.headSeq } as never;
        }
        const rd = await storeRead(client, storeBase, { Node: { id: query.id } }, signal);
        return { kind: 'node', node: toNodeRec(rd.result['Node']), asOfSeq: rd.headSeq } as never;
      }
      throw new Error(`Unsupported diff transport read kind: ${query.kind}`);
    },
    async commit(req, signal) {
      const res = await storeCommit(client, storeBase, {
        clientOpId: req.clientOpId,
        preconditions: req.preconditions,
        ops: req.ops,
        signal,
      });
      if (!res.ok) {
        return Object.assign(res.result, { _httpStatus: res.status }) as TransportCommitResult;
      }
      for (const raw of res.nodes) {
        const rec = toNodeRec(raw);
        if (rec) inlineCmdNodes.set(rec.id, { node: rec, headSeq: res.headSeq });
      }
      return { ok: true, headSeq: res.headSeq, ...(res.deduped ? { deduplicated: true } : {}) };
    },
  };
}

export function base64Bytes(b64: string): Uint8Array {
  return Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
}

/** Runs one `diff.*` command and returns its result, joining results sent in several parts. */
async function runDiffAgentCommand(
  client: DiffClientLike,
  storeBase: string,
  opts: {
    readonly op: string;
    readonly door: 'read' | 'two_way' | 'one_way';
    readonly params: Record<string, unknown>;
    readonly clientOpId?: string;
    readonly expiresAtMs?: number;
    readonly signal?: AbortSignal;
  },
): Promise<{ readonly data: unknown; readonly headSeq: number; readonly deduped: boolean }> {
  const sig = opts.signal ?? new AbortController().signal;
  const transport = createDiffCommandTransport(client, storeBase);
  const dispatched = await dispatchCommand(transport, {
    storeId: 'default',
    op: opts.op,
    door: opts.door,
    params: opts.params as JsonObject,
    assignee: 'agent:lead',
    ...(opts.clientOpId !== undefined ? { clientOpId: opts.clientOpId } : {}),
    ...(opts.expiresAtMs !== undefined ? { expiresAtMs: opts.expiresAtMs } : { ttlMs: 30_000 }),
    extraTags: [`op:${opts.op}`],
  }, sig);
  if (!dispatched.commit.ok) {
    const httpStatus = (dispatched.commit as { readonly _httpStatus?: number })._httpStatus
      ?? (dispatched.commit.kind === 'auth_required' ? 401 : dispatched.commit.kind === 'permission' || dispatched.commit.kind === 'vetoed' ? 403 : dispatched.commit.kind === 'precondition' || dispatched.commit.kind === 'idempotency' || dispatched.commit.kind === 'unknown' ? 409 : dispatched.commit.kind === 'validation' ? 400 : 500);
    throw Object.assign(new Error(dispatched.commit.message), {
      status: httpStatus,
      commitResult: dispatched.commit,
      ...(dispatched.commit.code ? { code: dispatched.commit.code } : {}),
    });
  }
  const outcome = await awaitCommandResult(transport, 'default', dispatched.commandId, sig, { timeoutMs: 15_000 });
  if (outcome.status !== 'succeeded') {
    const errCode = (typeof outcome.error?.['code'] === 'string' && outcome.error['code']) || 'E_AGENT_COMMAND_FAILED';
    const errMsg = (typeof outcome.error?.['message'] === 'string' && outcome.error['message'])
      || (typeof outcome.error?.['error'] === 'string' && outcome.error['error'])
      || `Command ${opts.op} ${outcome.status}`;
    throw Object.assign(new Error(errMsg), {
      status: errCode === 'E_CAS_CONFLICT' ? 409 : 500,
      code: errCode,
    });
  }
  let data: unknown = outcome.result ?? {};
  const parts = isObj(data) ? data['result_parts'] : 0;
  if (isObj(data) && isSafeInt(parts) && parts > 0) {
    const bytes: Uint8Array[] = [];
    for (let index = 0; index < parts; index++) {
      const r = await runDiffAgentCommand(client, storeBase, { op: 'diff.result_part', door: 'read', params: { result_id: asStr(data['result_id']), index }, signal: sig });
      bytes.push(base64Bytes(isObj(r.data) ? asStr(r.data['data']) : ''));
    }
    data = JSON.parse(await new Blob(bytes as BlobPart[]).text());
  }
  return {
    data,
    headSeq: outcome.headSeq ?? dispatched.commit.headSeq,
    deduped: Boolean(dispatched.commit.deduplicated),
  };
}

const toNodeHandle = (id: string): string => (/^(human|agent|role|node):/.test(id) ? id : `node:${id}`);

export async function fetchDiffTasksDirect(
  client: DiffClientLike,
  cfg: DiffDirectStoreConfig,
  ids: readonly string[],
  storeId: string | undefined,
  signal: AbortSignal,
): Promise<ReadonlyMap<string, { readonly status: string; readonly title?: string; readonly assignee?: string }>> {
  const uniq = [...new Set(ids)].slice(0, 32);
  const out = new Map<string, { readonly status: string; readonly title?: string; readonly assignee?: string }>();
  if (!uniq.length) return out;
  const storeBase = resolveDiffStoreBase(cfg, client, storeId);
  const reads: unknown[] = [];
  for (const id of uniq) {
    reads.push({ Node: { id } }, { Edges: { dst: toNodeHandle(id) } });
  }
  const { result } = await storeRead(client, storeBase, { Snapshot: { reads } }, signal);
  const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
  const results = Array.isArray(snap['results']) ? snap['results'] : [];
  for (let i = 0; i < uniq.length; i++) {
    const id = uniq[i]!;
    const nr = isObj(results[i * 2]) ? results[i * 2]['Node'] : null;
    if (!isObj(nr) || nr['deleted'] === true || !isObj(nr['body'])) continue;
    const b = nr['body'];
    const er: readonly unknown[] = isObj(results[i * 2 + 1]) && Array.isArray(results[i * 2 + 1]['Edges']) ? (results[i * 2 + 1]['Edges'] as unknown[]) : [];
    const working = er.find((e: unknown): e is Record<string, unknown> => isObj(e) && e['kind'] === 'working_on');
    const assigned = er.find((e: unknown): e is Record<string, unknown> => isObj(e) && e['kind'] === 'assigned_to');
    const rawAssignee = asStr(working?.['src']) || asStr(assigned?.['src']) || asStr(b['assignee']) || asStr(b['worker']) || asStr(b['owner']);
    const assignee = rawAssignee && !rawAssignee.startsWith('human:') && !rawAssignee.startsWith('role:') ? rawAssignee : undefined;
    const title = asStr(b['title']);
    out.set(id, { status: asStr(b['status']) || 'todo', ...(title ? { title } : {}), ...(assignee ? { assignee } : {}) });
  }
  return out;
}

export async function getDiffViaDirectStore(
  client: DiffClientLike,
  cfg: DiffDirectStoreConfig,
  rawUrl: string,
  signal: AbortSignal,
): Promise<unknown> {
  const u = new URL(rawUrl, 'http://local');
  const sp = u.searchParams;
  const storeId = sp.get('store_id') ?? undefined;
  const storeBase = resolveDiffStoreBase(cfg, client, storeId);
  const params: Record<string, unknown> = {};
  for (const [k, v] of sp.entries()) {
    if (k === 'store_id') continue;
    if (k === 'limit' || k === 'start' || k === 'end') params[k] = Number(v);
    else if (v === 'true') params[k] = true;
    else params[k] = v;
  }
  const p = u.pathname;
  let op = 'diff.snapshot';
  if (p.endsWith('/api/diff/changes')) op = 'diff.changes';
  else if (p.endsWith('/api/diff/tour')) op = 'diff.tour';
  else if (p.endsWith('/api/diff/file')) op = 'diff.file';
  else if (p.endsWith('/api/diff/review')) op = 'diff.review';
  const { data } = await runDiffAgentCommand(client, storeBase, { op, door: 'read', params, signal });
  return data;
}

export async function postDiffViaDirectStore(
  client: DiffClientLike,
  cfg: DiffDirectStoreConfig,
  path: string,
  body: unknown,
  storeId: string | undefined,
  signal: AbortSignal,
  opId?: string,
): Promise<unknown> {
  const storeBase = resolveDiffStoreBase(cfg, client, storeId);
  let op = 'diff.reviews';
  if (path.startsWith('/api/diff/snapshot')) op = 'diff.snapshot_capture';
  else if (path.startsWith('/api/diff/sync')) op = 'diff.sync';
  else if (path.startsWith('/api/diff/progress')) op = 'diff.progress';
  else if (path.includes('/reply')) op = 'diff.comment.reply';
  else if (path.includes('/resolve')) op = 'diff.comment.resolve';
  const { data } = await runDiffAgentCommand(client, storeBase, {
    op,
    door: 'two_way',
    params: isObj(body) ? body : {},
    ...(opId ? { clientOpId: opId } : {}),
    signal,
  });
  return data;
}

export async function fetchDiffBlobDirect(
  client: DiffClientLike,
  cfg: DiffDirectStoreConfig,
  ref: string,
  storeId: string | undefined,
  signal: AbortSignal,
): Promise<string> {
  const storeBase = resolveDiffStoreBase(cfg, client, storeId);
  const clean = ref.replace(/^blob:/, '').trim();
  const resp = await client.fetch(`${storeBase}${STORE_V1}/blobs/${encodeURIComponent(clean)}`, {
    method: 'GET',
    cache: 'no-store',
    ...(signal ? { signal } : {}),
  });
  if (!resp.ok) throw Object.assign(new Error(`Blob fetch failed (${resp.status})`), { status: resp.status });
  const blob = await resp.blob();
  return URL.createObjectURL(blob);
}

export async function executeDiffOutboxDirect(
  entry: OutboxEntry,
  ctx: OutboxActionContext,
  client: DiffClientLike,
  cfg: DiffDirectStoreConfig,
  path: string,
  body: Record<string, unknown>,
  captureSnapshotRef?: string,
): Promise<TransportCommitResult> {
  const storeBase = resolveDiffStoreBase(cfg, client, ctx.storeId);
  if (captureSnapshotRef && !ctx.signal.aborted) {
    await runDiffAgentCommand(client, storeBase, {
      op: 'diff.snapshot_capture',
      door: 'two_way',
      params: { change_ref: captureSnapshotRef, label: 'pre-review' },
      signal: ctx.signal,
    }).catch(() => null);
  }
  let op = 'diff.reviews';
  if (path === '/api/diff/progress') op = 'diff.progress';
  else if (path.endsWith('/reply')) op = 'diff.comment.reply';
  else if (path.endsWith('/resolve')) op = 'diff.comment.resolve';
  try {
    const out = await runDiffAgentCommand(client, storeBase, {
      op,
      door: 'two_way',
      params: body,
      clientOpId: entry.clientOpId,
      expiresAtMs: entry.createdAt + 30_000,
      signal: ctx.signal,
    });
    return {
      ok: true,
      headSeq: out.headSeq,
      clientOpId: entry.clientOpId,
      ...(out.deduped ? { deduped: true } : {}),
    };
  } catch (e) {
    if (isObj(e) && isObj(e['commitResult'])) return e['commitResult'] as unknown as TransportCommitResult;
    const st = isObj(e) && typeof e['status'] === 'number' ? e['status'] : 500;
    const code = isObj(e) && typeof e['code'] === 'string' ? e['code'] : undefined;
    const msg = e instanceof Error ? e.message : String(e);
    if (st === 401) return { ok: false, kind: 'auth_required', ...(code ? { code } : {}), message: msg, sent: true };
    if (st === 403) return { ok: false, kind: 'permission', ...(code ? { code } : {}), message: msg, sent: true };
    if (st === 409) return { ok: false, kind: 'precondition', ...(code ? { code } : {}), message: msg, sent: true };
    return { ok: false, kind: 'backend', ...(code ? { code } : {}), message: msg, sent: true };
  }
}

export type DiffSpaceHealthState = 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';

export interface DiffSpaceDescriptor {
  readonly id: string;
  readonly displayName: string;
  readonly isShared: boolean;
  readonly isPrimary: boolean;
  readonly storeUid?: string;
  readonly url?: string;
  readonly health: DiffSpaceHealthState;
  readonly error?: string;
}

const SPACE_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const DEFAULT_PER_STORE_TIMEOUT_MS = 1_500;
const titleizeDiffSpace = (id: string): string =>
  id.split(/[-_]+/).filter(Boolean).map((p) => p.charAt(0).toUpperCase() + p.slice(1)).join(' ') || id;

export function normalizeDiffSpaceFilter(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  const s = raw.trim().toLowerCase();
  if (!s || s === 'all') return '';
  return SPACE_ID_RE.test(s) ? s : '';
}

export function classifyDiffSpaces(rawStores: readonly unknown[]): readonly DiffSpaceDescriptor[] {
  const out: DiffSpaceDescriptor[] = [];
  const seen = new Set<string>();
  const total = rawStores.length;
  for (let i = 0; i < total; i++) {
    const raw = rawStores[i];
    if (!isObj(raw)) continue;
    const id = (asStr(raw['id']) || asStr(raw['store_id']) || asStr(raw['storeId'])).toLowerCase();
    if (!id || !SPACE_ID_RE.test(id) || seen.has(id)) continue;
    seen.add(id);
    const isPrimary = raw['isPrimary'] === true || raw['is_primary'] === true || id === 'personal' || id === 'default';
    const isShared = typeof raw['isShared'] === 'boolean' ? raw['isShared']
      : typeof raw['is_shared'] === 'boolean' ? raw['is_shared']
      : (isPrimary ? false : total > 1 || i > 0);
    const displayName = asStr(raw['displayName']) || asStr(raw['display_name']) || asStr(raw['label']) || (isShared ? titleizeDiffSpace(id) : 'Personal');
    const url = asStr(raw['url']).replace(/\/+$/, '');
    const storeUid = asStr(raw['storeUid']) || asStr(raw['store_uid']);
    const rh = asStr(raw['health']) || asStr(raw['status']);
    const health: DiffSpaceHealthState = rh === 'syncing' || rh === 'offline' || rh === 'auth_expired' || rh === 'revoked' || rh === 'schema_mismatch' ? rh : 'live';
    const err = asStr(raw['error']);
    out.push({ id, displayName, isShared, isPrimary: isPrimary || (!isShared && out.every((s) => !s.isPrimary)), ...(storeUid ? { storeUid } : {}), ...(url ? { url } : {}), health, ...(err ? { error: err } : {}) });
  }
  return Object.freeze(out);
}

export async function discoverDiffSpaces(opts: {
  readonly client?: Pick<ImpClient, 'fetch'> & { readonly directStore?: unknown };
  readonly stateSpaces?: readonly unknown[] | null;
  readonly signal?: AbortSignal;
}): Promise<readonly DiffSpaceDescriptor[]> {
  if (Array.isArray(opts.stateSpaces) && opts.stateSpaces.length > 0) return classifyDiffSpaces(opts.stateSpaces);
  const globalCfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
  if (isObj(globalCfg) && Array.isArray(globalCfg['stores'])) return classifyDiffSpaces(globalCfg['stores']);
  if (!opts.client) return [];
  const hasStatic = Boolean(opts.client.directStore)
    || (typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]')));
  if (!hasStatic) return [];
  try {
    const resp = await opts.client.fetch('/config.json', { cache: 'no-store', credentials: 'same-origin', ...(opts.signal ? { signal: opts.signal } : {}) });
    if (!resp.ok) return [];
    const raw: unknown = await resp.json().catch(() => null);
    if (isObj(raw) && Array.isArray(raw['stores'])) return classifyDiffSpaces(raw['stores']);
  } catch { /* ignore */ }
  return [];
}

function tagChangeItem(it: ChangeListItem, space: DiffSpaceDescriptor, cached: boolean): ChangeListItem {
  return { ...it, storeId: space.id, storeLabel: space.displayName, isShared: space.isShared, ...(space.storeUid ? { storeUid: space.storeUid } : {}), ...(cached ? { cached: true } : {}) };
}

export async function fetchMultiSpaceChanges(opts: {
  readonly spaces: readonly DiffSpaceDescriptor[];
  readonly activeSpaceId?: string;
  readonly perStoreTimeoutMs?: number;
  readonly cachedByStore?: ReadonlyMap<string, DiffListResp>;
  readonly onRevokeStore?: (storeId: string) => void;
  readonly fetchSpace: (space: DiffSpaceDescriptor, signal: AbortSignal) => Promise<DiffListResp>;
  readonly signal?: AbortSignal;
}): Promise<DiffListResp> {
  const active = normalizeDiffSpaceFilter(opts.activeSpaceId);
  const visible = active ? opts.spaces.filter((s) => s.id === active) : opts.spaces;
  const timeoutMs = opts.perStoreTimeoutMs ?? DEFAULT_PER_STORE_TIMEOUT_MS;

  const settled = await Promise.all(
    visible.map(async (space): Promise<{ readonly resp: DiffListResp | null; readonly items: readonly ChangeListItem[]; readonly degraded: DiffDegradedStore | null }> => {
      const fromCache = (status: DiffSpaceHealthState, error?: string) => {
        const hit = opts.cachedByStore?.get(space.id) ?? null;
        return { resp: hit, items: (hit?.page.items ?? []).map((it) => tagChangeItem(it, space, true)), degraded: { storeId: space.id, storeLabel: space.displayName, status, ...(error ? { error } : {}) } };
      };
      if (space.health === 'revoked') {
        opts.onRevokeStore?.(space.id);
        return { resp: null, items: [], degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked', ...(space.error ? { error: space.error } : {}) } };
      }
      if (space.health === 'offline' || space.health === 'auth_expired' || space.health === 'schema_mismatch') return fromCache(space.health, space.error);
      const ac = new AbortController();
      const onParent = () => ac.abort();
      opts.signal?.addEventListener('abort', onParent, { once: true });
      const timer = setTimeout(() => ac.abort(), timeoutMs);
      try {
        const resp = await opts.fetchSpace(space, ac.signal);
        return { resp, items: resp.page.items.map((it) => tagChangeItem(it, space, false)), degraded: null };
      } catch (err) {
        if (opts.signal?.aborted) return { resp: null, items: [], degraded: null };
        const st = isObj(err) && typeof err['status'] === 'number' ? err['status'] : 0;
        if (st === 401) return fromCache('auth_expired', 'HTTP 401');
        if (st === 403) {
          opts.onRevokeStore?.(space.id);
          return { resp: null, items: [], degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked', error: 'HTTP 403' } };
        }
        return fromCache('offline', err instanceof Error ? err.message : String(err));
      } finally {
        clearTimeout(timer);
        opts.signal?.removeEventListener('abort', onParent);
      }
    }),
  );

  const items: ChangeListItem[] = [];
  const providers = new Map<string, ProviderDescribe<DiffProviderCaps>>();
  const reviewProviders = new Map<string, ProviderDescribe<ReviewProviderCaps>>();
  const degradedStores: DiffDegradedStore[] = [];
  let schemaVersion = 1;
  for (const r of settled) {
    if (r.resp) {
      schemaVersion = r.resp.schema_version || schemaVersion;
      for (const p of r.resp.providers ?? []) providers.set(p.id, p);
      for (const rp of r.resp.review_providers ?? []) reviewProviders.set(rp.id, rp);
    }
    items.push(...r.items);
    if (r.degraded) degradedStores.push(r.degraded);
  }
  items.sort((a, b) => (b.updated_at_ms ?? 0) - (a.updated_at_ms ?? 0));
  return {
    schema_version: schemaVersion,
    page: { items, has_more: false },
    providers: [...providers.values()],
    review_providers: [...reviewProviders.values()],
    ...(degradedStores.length ? { degraded_stores: degradedStores } : {}),
  };
}

export function attachDiffSpaceBadge(
  doc: Document,
  topEl: HTMLElement,
  item: Pick<ChangeListItem, 'storeId' | 'storeLabel' | 'isShared' | 'cached'>,
  activeSpaceId?: string,
): void {
  const prev = topEl.querySelector<HTMLElement>('[data-space-badge="true"]');
  if (!item.isShared) { prev?.remove(); return; }
  const sid = item.storeId?.trim() || 'shared';
  defineBadge();
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.className = 'imp-space-badge';
  b.size = 'sm';
  b.tone = item.cached ? 'warn' : 'neutral';
  b.variant = 'soft';
  b.dataset['spaceBadge'] = 'true';
  b.dataset['storeId'] = sid;
  const label = item.storeLabel?.trim() || titleizeDiffSpace(sid);
  b.textContent = normalizeDiffSpaceFilter(activeSpaceId) === sid ? '👥' : `👥 ${label}`;
  b.setAttribute('aria-label', item.cached ? `Shared space: ${label} (cached offline)` : `Shared space: ${label}`);
  b.title = item.cached ? `${label} (cached)` : label;
  if (prev) {
    if (prev.textContent !== b.textContent || prev.getAttribute('tone') !== b.getAttribute('tone')) prev.replaceWith(b);
    return;
  }
  topEl.appendChild(b);
}

export function renderDiffDegradedBar(
  doc: Document,
  degradedStores: readonly DiffDegradedStore[] | undefined,
): HTMLElement | null {
  if (!degradedStores?.length) return null;
  const bar = doc.createElement('div');
  bar.className = 'df-degraded-spaces imp-degraded-spaces';
  bar.dataset['part'] = 'degraded-spaces';
  bar.setAttribute('role', 'status');
  bar.textContent = degradedStores.map((d) => {
    const lbl = d.storeLabel || titleizeDiffSpace(d.storeId);
    if (d.status === 'auth_expired') return `${lbl}: session expired`;
    if (d.status === 'revoked') return `${lbl}: access revoked`;
    if (d.status === 'schema_mismatch') return `${lbl}: update required`;
    return `${lbl} offline: showing cached items`;
  }).join(' · ');
  return bar;
}
