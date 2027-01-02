// Pure 6-primitive Option B Direct-Store adapter for packages/models/ui (lazy-loaded).
import { type CommandCommitTransport, dispatchCommand } from '@imp/core/commands.js';
import type { JsonObject } from '@imp/core/state';

export interface ModelsDirectStoreEntry {
  readonly id: string;
  readonly url: string;
}

export interface ModelsDirectStoreConfig {
  readonly stores: readonly ModelsDirectStoreEntry[];
  readonly activeStoreId?: string;
}

export interface ModelsClientLike {
  readonly baseUrl?: string;
  json<T>(input: string, init?: RequestInit): Promise<T>;
}

const STORE_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const BAD_URL_RE = /[\x00-\x1f\x7f]|^(?:javascript|data|vbscript):|\/\/[^/@]*@/i;
const STORE_V1 = '/api' + '/v1';
const MODEL_CATALOG_LIMIT = 2000;
const isObj = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !Array.isArray(v);
const asStr = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const isSafeInt = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;

const CLIENT_CACHE = new WeakMap<object, ModelsDirectStoreConfig | null>();
const CLIENT_INFLIGHT = new WeakMap<object, Promise<ModelsDirectStoreConfig | null>>();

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

export function parseModelsStoreConfig(raw: unknown): ModelsDirectStoreConfig | null {
  if (!isObj(raw) || !Array.isArray(raw['stores'])) return null;
  const seen = new Set<string>();
  const stores: ModelsDirectStoreEntry[] = [];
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

export async function resolveModelsDirectStore(
  client: ModelsClientLike,
  signal?: AbortSignal,
): Promise<ModelsDirectStoreConfig | null> {
  const fromGlobal = parseModelsStoreConfig((globalThis as Record<string, unknown>)['__impDirectStoreConfig']);
  if (fromGlobal) return fromGlobal;
  if (CLIENT_CACHE.has(client)) return CLIENT_CACHE.get(client) ?? null;
  if (typeof document === 'undefined' || !document.querySelector?.('meta[name="imp-static-shell"][content="1"]')) {
    return null;
  }
  const inflight = CLIENT_INFLIGHT.get(client);
  if (inflight) return raceSignal(inflight, signal);
  const job = (async (): Promise<ModelsDirectStoreConfig | null> => {
    try {
      const j = await client.json<unknown>('/config.json', { cache: 'no-store', credentials: 'same-origin' });
      const parsed = parseModelsStoreConfig(j);
      CLIENT_CACHE.set(client, parsed);
      return parsed;
    } catch (e) {
      const st = isObj(e) && typeof e['status'] === 'number' ? e['status'] : 0;
      if (st >= 400 && st < 500) CLIENT_CACHE.set(client, null);
      return null;
    } finally {
      CLIENT_INFLIGHT.delete(client);
    }
  })();
  CLIENT_INFLIGHT.set(client, job);
  return raceSignal(job, signal);
}

function resolveStoreBase(cfg: ModelsDirectStoreConfig, client: ModelsClientLike, storeId?: string): string {
  const want = (storeId ?? '').trim();
  let entry: ModelsDirectStoreEntry | undefined;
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

const decodeSqlVal = (v: unknown): unknown => {
  if (v === 'Null' || v === null || v === undefined) return null;
  if (isObj(v)) {
    if ('Json' in v) return v['Json'];
    const inner = v['Text'] ?? v['Int'] ?? v['Real'] ?? v['Bool'];
    return inner === undefined ? null : inner;
  }
  return v;
};

const decodeRow = (raw: unknown): Record<string, unknown> | null => {
  if (!isObj(raw)) return null;
  const cols = isObj(raw['columns']) ? raw['columns'] : isObj(raw['fields']) ? raw['fields'] : raw;
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(cols)) {
    if (k === 'version') continue;
    out[k] = decodeSqlVal(v);
  }
  return out;
};

function tableReadTarget(read: unknown): { readonly table: string; readonly empty: Record<string, unknown> } | null {
  if (!isObj(read)) return null;
  if (isObj(read['TableQuery'])) {
    const table = asStr(read['TableQuery']['table']);
    return table ? { table, empty: { TableRows: [] } } : null;
  }
  if (isObj(read['TableGet'])) {
    const table = asStr(read['TableGet']['table']);
    return table ? { table, empty: { TableRow: null } } : null;
  }
  return null;
}

function hasTableRev(revs: Record<string, unknown>, table: string): boolean {
  return Object.hasOwn(revs, table) && revs[table] !== null && revs[table] !== undefined;
}

async function probeTableRevs(
  client: ModelsClientLike,
  storeBase: string,
  tables: readonly string[],
  signal?: AbortSignal,
): Promise<Record<string, unknown> | null> {
  const raw = await client.json<unknown>(`${storeBase}${STORE_V1}/table_revs`, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify({ tables }),
    ...(signal ? { signal } : {}),
  });
  if (!isObj(raw) || raw['revs'] === null) return null;
  return isObj(raw['revs']) ? raw['revs'] : null;
}

async function postStoreRead(
  client: ModelsClientLike,
  storeBase: string,
  read: unknown,
  signal?: AbortSignal,
): Promise<{ readonly result: Record<string, unknown>; readonly headSeq: number }> {
  const raw = await client.json<unknown>(`${storeBase}${STORE_V1}/read`, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify({ op: 'read', read }),
    ...(signal ? { signal } : {}),
  });
  const obj = isObj(raw) ? raw : {};
  const result = isObj(obj['result']) ? obj['result'] : {};
  const snap = isObj(result['Snapshot']) ? result['Snapshot'] : null;
  const headSeq = snap && isSafeInt(snap['seq']) ? snap['seq'] : 0;
  return { result, headSeq };
}

async function storeRead(
  client: ModelsClientLike,
  storeBase: string,
  read: unknown,
  signal?: AbortSignal,
): Promise<{ readonly result: Record<string, unknown>; readonly headSeq: number }> {
  const snapReads = isObj(read) && isObj(read['Snapshot']) && Array.isArray(read['Snapshot']['reads'])
    ? read['Snapshot']['reads']
    : null;
  if (snapReads) {
    const tables: string[] = [];
    const seen = new Set<string>();
    for (const sub of snapReads) {
      const target = tableReadTarget(sub);
      if (target && !seen.has(target.table)) {
        seen.add(target.table);
        tables.push(target.table);
      }
    }
    if (tables.length === 0) return postStoreRead(client, storeBase, read, signal);
    const revs = await probeTableRevs(client, storeBase, tables, signal);
    if (revs === null) return postStoreRead(client, storeBase, read, signal);
    const keptReads: unknown[] = [];
    const slots: Array<{ readonly keptIdx: number } | { readonly empty: Record<string, unknown> }> = [];
    for (const sub of snapReads) {
      const target = tableReadTarget(sub);
      if (target && !hasTableRev(revs, target.table)) {
        slots.push({ empty: target.empty });
      } else {
        slots.push({ keptIdx: keptReads.length });
        keptReads.push(sub);
      }
    }
    if (keptReads.length === 0) {
      return {
        headSeq: 0,
        result: {
          Snapshot: {
            seq: 0,
            results: slots.map((s) => ('empty' in s ? s.empty : {})),
          },
        },
      };
    }
    if (keptReads.length === snapReads.length) {
      return postStoreRead(client, storeBase, read, signal);
    }
    const out = await postStoreRead(client, storeBase, { Snapshot: { reads: keptReads } }, signal);
    const outSnap = isObj(out.result['Snapshot']) ? out.result['Snapshot'] : {};
    const outRes = Array.isArray(outSnap['results']) ? outSnap['results'] : [];
    const aligned = slots.map((s) => ('empty' in s ? s.empty : outRes[s.keptIdx]));
    return {
      headSeq: out.headSeq,
      result: { Snapshot: { ...outSnap, results: aligned } },
    };
  }
  const single = tableReadTarget(read);
  if (single) {
    const revs = await probeTableRevs(client, storeBase, [single.table], signal);
    if (revs !== null && !hasTableRev(revs, single.table)) {
      return { result: single.empty, headSeq: 0 };
    }
  }
  return postStoreRead(client, storeBase, read, signal);
}

const WINDOW_MS: Record<string, number> = {
  '5m': 300_000,
  '15m': 900_000,
  '1h': 3_600_000,
  '6h': 21_600_000,
  '24h': 86_400_000,
  '7d': 604_800_000,
  '30d': 2_592_000_000,
};

const profileUpdatedMs = (r: Record<string, unknown>): number => {
  const v = r['updated_ms'];
  return typeof v === 'number' && Number.isFinite(v) ? v : -1;
};

const summaryNodeTs = (n: Record<string, unknown>, body: Record<string, unknown>): number => {
  const bTs = body['updated_at_ms'];
  if (typeof bTs === 'number' && Number.isFinite(bTs)) return bTs;
  const nTs = n['updated_at'];
  return typeof nTs === 'number' && Number.isFinite(nTs) ? nTs : 0;
};

function pickNewestQuotaDial(nodes: readonly unknown[]): string {
  let bestTs = -1;
  let bestDial = '';
  for (const n of nodes) {
    if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
    const dial = asStr(n['body']['quota_dial']);
    if (!dial) continue;
    const ts = summaryNodeTs(n, n['body']);
    if (!bestDial || ts > bestTs) {
      bestTs = ts;
      bestDial = dial;
    }
  }
  return bestDial;
}

// Merges primary `quota_profiles` rows with `quota_summary` state-node profiles (which surface
// sibling `telemetry.db` rows over Direct-Store), keeping the newest `updated_ms` per `bucket_key`.
function mergeQuotaProfilesByKey(
  primary: readonly Record<string, unknown>[],
  summary: readonly Record<string, unknown>[],
): Record<string, unknown>[] {
  if (summary.length === 0) return [...primary];
  const byKey = new Map<string, Record<string, unknown>>();
  const keyless: Record<string, unknown>[] = [];
  const ingest = (r: Record<string, unknown>): void => {
    const key = asStr(r['bucket_key']);
    if (!key) {
      keyless.push(r);
      return;
    }
    const prev = byKey.get(key);
    if (!prev || profileUpdatedMs(r) > profileUpdatedMs(prev)) {
      byKey.set(key, r);
    }
  };
  for (const r of primary) ingest(r);
  for (const r of summary) ingest(r);
  return [...byKey.values(), ...keyless];
}

export async function getModelsViaDirectStore(
  client: ModelsClientLike,
  cfg: ModelsDirectStoreConfig,
  rawUrl: string,
  signal?: AbortSignal,
): Promise<Record<string, unknown>> {
  const u = new URL(rawUrl, 'http://local');
  const sp = u.searchParams;
  const storeBase = resolveStoreBase(cfg, client, sp.get('store_id') ?? undefined);
  const p = u.pathname;

  if (p.endsWith('/api/quota/summary')) {
    const win = sp.get('window') || '5m';
    let snapOut: { readonly result: Record<string, unknown>; readonly headSeq: number };
    try {
      snapOut = await storeRead(
        client,
        storeBase,
        {
          Snapshot: {
            reads: [
              { TableQuery: { table: 'quota_profiles', query: { filters: [], order_by: [], limit: 200 } } },
              { Node: { id: 'policy:store.settings' } },
              { Nodes: { tags: ['quota_profile'], limit: 100 } },
              { Nodes: { tags: ['quota_summary'], limit: 10 } },
              { Nodes: { tags: ['quota_top'], limit: 4 } },
            ],
          },
        },
        signal,
      );
    } catch (e) {
      const st = isObj(e) && typeof e['status'] === 'number' ? e['status'] : 0;
      if (st !== 400 && st !== 404) throw e;
      snapOut = await storeRead(
        client,
        storeBase,
        {
          Snapshot: {
            reads: [
              { Node: { id: 'policy:store.settings' } },
              { Nodes: { tags: ['quota_profile'], limit: 100 } },
              { Nodes: { tags: ['quota_summary'], limit: 10 } },
              { Nodes: { tags: ['quota_top'], limit: 4 } },
            ],
          },
        },
        signal,
      );
      const fbSnap = isObj(snapOut.result['Snapshot']) ? snapOut.result['Snapshot'] : {};
      const fbRes = Array.isArray(fbSnap['results']) ? fbSnap['results'] : [];
      snapOut = {
        headSeq: snapOut.headSeq,
        result: { Snapshot: { ...fbSnap, results: [{ TableRows: [] }, ...fbRes] } },
      };
    }
    const { result, headSeq } = snapOut;
    const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
    const results = Array.isArray(snap['results']) ? snap['results'] : [];
    const rows = isObj(results[0]) && Array.isArray(results[0]['TableRows']) ? results[0]['TableRows'] : [];
    const policy = isObj(results[1]) && isObj(results[1]['Node']) ? results[1]['Node'] : null;
    const nodeProfiles = isObj(results[2]) && Array.isArray(results[2]['Nodes']) ? results[2]['Nodes'] : [];
    const summaryNodes = isObj(results[3]) && Array.isArray(results[3]['Nodes']) ? results[3]['Nodes'] : [];
    const topNodes = isObj(results[4]) && Array.isArray(results[4]['Nodes']) ? results[4]['Nodes'] : [];
    const baseProfiles = rows.length > 0
      ? rows.map(decodeRow).filter((r): r is Record<string, unknown> => r !== null)
      : nodeProfiles.filter((n): n is Record<string, unknown> => isObj(n) && n['deleted'] !== true && isObj(n['body'])).map((n) => n['body'] as Record<string, unknown>);
    const summaryProfiles: Record<string, unknown>[] = [];
    for (const n of summaryNodes) {
      if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
      const list = n['body']['profiles'];
      if (!Array.isArray(list)) continue;
      for (const item of list) {
        if (isObj(item)) summaryProfiles.push(item);
      }
    }
    const profiles = mergeQuotaProfilesByKey(baseProfiles, summaryProfiles);
    const pBody = policy && isObj(policy['body']) ? policy['body'] : {};
    const defaultModel = asStr(pBody['models.default']) || (isObj(pBody['models']) ? asStr(pBody['models']['default']) : '');
    const policyDial = asStr(pBody['models.quota_dial']) || (isObj(pBody['models']) ? asStr(pBody['models']['quota_dial']) : '');
    const quotaDial = policyDial || pickNewestQuotaDial([...topNodes, ...summaryNodes]);
    return {
      window: win,
      quota_profiles: profiles,
      ...(defaultModel ? { default_model: defaultModel } : {}),
      ...(quotaDial ? { quota_dial: quotaDial } : {}),
      as_of_seq: isSafeInt(snap['seq']) ? snap['seq'] : headSeq,
    };
  }

  if (p.endsWith('/api/models/catalog')) {
    let snapOut: { readonly result: Record<string, unknown>; readonly headSeq: number };
    try {
      snapOut = await storeRead(
        client,
        storeBase,
        {
          Snapshot: {
            reads: [
              { TableQuery: { table: 'models', query: { filters: [], order_by: [], limit: MODEL_CATALOG_LIMIT } } },
              { Node: { id: 'policy:store.settings' } },
              { Nodes: { tags: ['model_catalog'], limit: MODEL_CATALOG_LIMIT } },
            ],
          },
        },
        signal,
      );
    } catch (e) {
      const st = isObj(e) && typeof e['status'] === 'number' ? e['status'] : 0;
      if (st !== 400 && st !== 404) throw e;
      snapOut = await storeRead(
        client,
        storeBase,
        {
          Snapshot: {
            reads: [
              { Node: { id: 'policy:store.settings' } },
              { Nodes: { tags: ['model_catalog'], limit: MODEL_CATALOG_LIMIT } },
            ],
          },
        },
        signal,
      );
      const fbSnap = isObj(snapOut.result['Snapshot']) ? snapOut.result['Snapshot'] : {};
      const fbRes = Array.isArray(fbSnap['results']) ? fbSnap['results'] : [];
      snapOut = {
        headSeq: snapOut.headSeq,
        result: { Snapshot: { ...fbSnap, results: [{ TableRows: [] }, ...fbRes] } },
      };
    }
    const { result, headSeq } = snapOut;
    const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
    const results = Array.isArray(snap['results']) ? snap['results'] : [];
    const rows = isObj(results[0]) && Array.isArray(results[0]['TableRows']) ? results[0]['TableRows'] : [];
    const policy = isObj(results[1]) && isObj(results[1]['Node']) ? results[1]['Node'] : null;
    const nodeModels = isObj(results[2]) && Array.isArray(results[2]['Nodes']) ? results[2]['Nodes'] : [];
    const models = rows.length > 0
      ? rows.map(decodeRow).filter((r): r is Record<string, unknown> => r !== null)
      : nodeModels.filter((n): n is Record<string, unknown> => isObj(n) && n['deleted'] !== true && isObj(n['body'])).map((n) => n['body'] as Record<string, unknown>);
    const pBody = policy && isObj(policy['body']) ? policy['body'] : {};
    const defaultModel = asStr(pBody['models.default']) || (isObj(pBody['models']) ? asStr(pBody['models']['default']) : '');
    return {
      models,
      ...(defaultModel ? { default_model: defaultModel } : {}),
      as_of_seq: isSafeInt(snap['seq']) ? snap['seq'] : headSeq,
    };
  }

  // /api/usage/series
  const win = sp.get('window') || '5m';
  const bucket = sp.get('bucket') || '';
  const sinceMs = Date.now() - (WINDOW_MS[win] ?? 300_000);
  const snapFilters: unknown[] = [{ column: 'ts_ms', op: { Gte: { Int: sinceMs } } }];
  if (bucket) snapFilters.push({ column: 'bucket_key', op: { Eq: { Text: bucket } } });
  const rollupTable = win === '7d' || win === '30d' ? 'usage_rollup_1h' : 'usage_rollup_1m';
  let result: Record<string, unknown> = {};
  let headSeq = 0;
  try {
    const out = await storeRead(
      client,
      storeBase,
      {
        Snapshot: {
          reads: [
            { TableQuery: { table: 'quota_snapshots', query: { filters: snapFilters, order_by: [{ column: 'ts_ms', desc: true }], limit: 200 } } },
            { TableQuery: { table: 'quota_profiles', query: { filters: bucket ? [{ column: 'bucket_key', op: { Eq: { Text: bucket } } }] : [], order_by: [], limit: 200 } } },
            { TableQuery: { table: rollupTable, query: { filters: [], order_by: [], limit: 200 } } },
          ],
        },
      },
      signal,
    );
    result = out.result;
    headSeq = out.headSeq;
  } catch (e) {
    const st = isObj(e) && typeof e['status'] === 'number' ? e['status'] : 0;
    if (st !== 400 && st !== 404) throw e;
  }
  const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
  const results = Array.isArray(snap['results']) ? snap['results'] : [];
  const snapRows = (isObj(results[0]) && Array.isArray(results[0]['TableRows']) ? results[0]['TableRows'] : [])
    .map(decodeRow).filter((r): r is Record<string, unknown> => r !== null);
  const profRows = (isObj(results[1]) && Array.isArray(results[1]['TableRows']) ? results[1]['TableRows'] : [])
    .map(decodeRow).filter((r): r is Record<string, unknown> => r !== null);
  const rollupRows = (isObj(results[2]) && Array.isArray(results[2]['TableRows']) ? results[2]['TableRows'] : [])
    .map(decodeRow).filter((r): r is Record<string, unknown> => r !== null);

  const quotaSnapshots = snapRows.map((r) => (isObj(r['payload']) ? { ...r, ...r['payload'] } : r));
  return {
    window: win,
    quota_snapshots: quotaSnapshots,
    quota_profiles: profRows,
    samples: quotaSnapshots,
    bucket_rows: [],
    rollups: rollupRows,
    as_of_seq: isSafeInt(snap['seq']) ? snap['seq'] : headSeq,
  };
}

export async function refreshModelsViaDirectStore(
  client: ModelsClientLike,
  cfg: ModelsDirectStoreConfig,
  opts?: { readonly storeId?: string; readonly force?: boolean; readonly clientOpId?: string; readonly signal?: AbortSignal },
): Promise<Record<string, unknown>> {
  const storeBase = resolveStoreBase(cfg, client, opts?.storeId);
  const sig = opts?.signal ?? new AbortController().signal;
  let inlineNodes: unknown[] = [];
  const transport: CommandCommitTransport = {
    async commit(req, signal) {
      const serialized = JSON.stringify({
        client_op_id: req.clientOpId,
        preconditions: req.preconditions,
        ops: req.ops,
      });
      const raw = await client.json<unknown>(`${storeBase}${STORE_V1}/commit`, {
        method: 'POST',
        cache: 'no-store',
        headers: { 'content-type': 'application/json', accept: 'application/json' },
        body: serialized,
        signal,
      });
      const obj = isObj(raw) ? raw : {};
      const headSeq = isSafeInt(obj['head_seq']) ? obj['head_seq'] : 0;
      inlineNodes = Array.isArray(obj['nodes']) ? obj['nodes'] : [];
      return { ok: true, headSeq, ...(obj['deduped'] === true ? { deduplicated: true } : {}) };
    },
  };
  const out = await dispatchCommand(transport, {
    storeId: opts?.storeId || 'default',
    op: 'models.refresh',
    assignee: 'agent:lead',
    door: 'two_way',
    params: { force: Boolean(opts?.force) } as JsonObject,
    ...(opts?.clientOpId !== undefined ? { clientOpId: opts.clientOpId } : {}),
    extraTags: ['op:models.refresh'],
    ttlMs: 30_000,
  }, sig);
  const headSeq = out.commit.ok ? out.commit.headSeq : 0;
  for (const n of inlineNodes) {
    if (isObj(n) && n['id'] === out.commandId) {
      const tags = Array.isArray(n['tags']) ? n['tags'] : [];
      const b = isObj(n['body']) ? n['body'] : {};
      if (tags.includes('status:succeeded') || asStr(b['status']) === 'succeeded') {
        return { ok: true, seq: headSeq, event: { seq: headSeq }, ...(isObj(b['result']) ? b['result'] : {}) };
      }
    }
  }
  return { ok: true, seq: headSeq, event: { seq: headSeq }, queued: true };
}

let defaultModelOpSeq = 0;

/**
 * Persists or clears `models.default` on `policy:store.settings` with optimistic
 * `NodeVersion` concurrency when `StaticUiHost` runs without a published settings schema.
 */
export async function setDefaultModelViaDirectStore(
  client: ModelsClientLike,
  cfg: ModelsDirectStoreConfig,
  opts: {
    readonly storeId?: string;
    readonly model: string;
    readonly reset: boolean;
    readonly signal?: AbortSignal;
  },
): Promise<{
  readonly ok: boolean;
  readonly error?: string;
  readonly prevModified?: boolean;
  readonly prevValue?: string;
}> {
  const storeBase = resolveStoreBase(cfg, client, opts.storeId);
  const { result } = await postStoreRead(client, storeBase, { Node: { id: 'policy:store.settings' } }, opts.signal);
  const node = isObj(result['Node']) && result['Node']['deleted'] !== true ? result['Node'] : null;
  const expected = node && isSafeInt(node['version']) ? node['version'] : 0;
  const body = node && isObj(node['body']) ? node['body'] : {};
  const prevValue = asStr(body['models.default']) || (isObj(body['models']) ? asStr(body['models']['default']) : '');
  const prevModified = prevValue.length > 0;
  const clientOpId = `models-default-${Date.now()}-${++defaultModelOpSeq}`;
  const raw = await client.json<unknown>(`${storeBase}${STORE_V1}/commit`, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify({
      client_op_id: clientOpId,
      preconditions: [{ NodeVersion: { id: 'policy:store.settings', expected } }],
      ops: [{
        PatchNode: {
          id: 'policy:store.settings',
          patch: { 'models.default': opts.reset ? null : opts.model },
        },
      }],
    }),
    ...(opts.signal ? { signal: opts.signal } : {}),
  });
  const obj = isObj(raw) ? raw : {};
  if (obj['ok'] === false) {
    return { ok: false, error: asStr(obj['error']) || 'Could not update models.default.', prevModified, prevValue };
  }
  return { ok: true, prevModified, prevValue };
}
