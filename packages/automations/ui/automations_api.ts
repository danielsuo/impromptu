// Pure Direct-Store `/stores/<id>/api/v1/{query,read,commit,events}` client for
// Automations (specs/automations.md §§3, 5). Zero BFF routes; zero polling;
// every Store query clamps `limit <= 200`.

import { mintClientOpId } from '@imp/core/dispatch';
import { type ImpClient, type SseOpenOptions, getDefaultImpClient } from '@imp/core/host/client';
import type { JsonObject } from '@imp/core/idb';
import type { AutomationsEventSource, AutomationsSubscribeStoreDelta } from './index.js';
import {
  AUTOMATION_NODE_KIND,
  AUTOMATION_RUN_EDGE_KIND,
  AUTOMATION_RUN_NODE_KIND,
  AUTOMATION_RUN_NOW_OP,
  type AutomationBody,
  type AutomationNodeStatus,
  type AutomationRecord,
  type AutomationRunRecord,
  DEFAULT_QUERY_LIMIT,
  DEFAULT_RUNS_LIMIT,
  DEFAULT_STORE_ID,
  DEFAULT_TENANT_ID,
  MAX_QUERY_LIMIT,
  MAX_SNAPSHOT_BATCH,
  type RawStoreEdge,
  type RawStoreNode,
  automationNodeId,
  isAutomationDeltaRelevant,
  isAutomationStoreEventRelevant,
  isRecord,
  latestRunsByAutomation,
  parseAutomationNode,
  parseAutomationRunNode,
  parseRawStoreNode,
  projectAutomationTags,
  serializeAutomationBody,
  sortAutomations,
  sortRunsNewestFirst,
  stripNodePrefix,
  withAutomationEnabled,
} from './automations_model.js';

export type AutomationsFetchFn = (url: string, init?: RequestInit) => Promise<Response>;

export interface AutomationsApiOptions {
  readonly client?: Pick<ImpClient, 'fetch'> & {
    readonly baseUrl?: string;
    readonly openSse?: (path: string, opts?: SseOpenOptions) => AutomationsEventSource;
  };
  readonly fetch?: AutomationsFetchFn;
  readonly openSse?: (path: string, opts?: SseOpenOptions) => AutomationsEventSource;
  readonly subscribeStoreDelta?: AutomationsSubscribeStoreDelta;
  readonly storeId?: string;
  readonly storeBaseUrl?: string;
  readonly tenantId?: string;
  readonly owner?: string;
  readonly limit?: number;
  readonly runsLimit?: number;
  readonly now?: () => number;
}

export interface AutomationsSnapshot {
  readonly automations: readonly AutomationRecord[];
  readonly latestRuns: ReadonlyMap<string, AutomationRunRecord>;
  readonly asOfSeq: number | null;
  readonly fetchedAtMs: number;
}

export interface AutomationCommitOutcome {
  readonly record: AutomationRecord | null;
  readonly version: number;
  readonly headSeq: number;
  readonly deduped: boolean;
}

export interface AutomationRunNowOutcome {
  readonly commandId: `cmd:${string}`;
  readonly clientOpId: string;
  readonly headSeq: number;
}

export class AutomationsApiError extends Error {
  readonly status: number;
  readonly offline: boolean;
  readonly conflict: boolean;

  constructor(message: string, status = 0, offline = false) {
    super(message);
    this.name = 'AutomationsApiError';
    this.status = status;
    this.offline = offline;
    this.conflict = status === 409;
  }
}

const MAX_PAGES = 4;
const STORE_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const BAD_URL_RE = /[\x00-\x1f\x7f]|^(?:javascript|data|vbscript):|\/\/[^/@]*@/i;

function clampLimit(raw: number | undefined, fallback: number): number {
  const n = typeof raw === 'number' && Number.isFinite(raw) ? Math.trunc(raw) : fallback;
  return Math.max(1, Math.min(MAX_QUERY_LIMIT, n));
}

export function resolveStoreId(opts: Pick<AutomationsApiOptions, 'storeId'>): string {
  const raw = opts.storeId?.trim() ?? '';
  return STORE_ID_RE.test(raw) ? raw : DEFAULT_STORE_ID;
}

/** Resolves the canonical Direct-Store base prefix (defaults to `/stores/default`). */
export function resolveStoreBase(
  opts: Pick<AutomationsApiOptions, 'storeBaseUrl' | 'storeId' | 'client'>,
): string {
  if (opts.storeBaseUrl !== undefined) {
    const explicit = opts.storeBaseUrl.trim().replace(/\/+$/, '');
    if (explicit && !BAD_URL_RE.test(explicit)) return explicit;
  }
  const storeId = resolveStoreId(opts);
  const cfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
  if (isRecord(cfg) && Array.isArray(cfg['stores'])) {
    const active =
      typeof cfg['activeStoreId'] === 'string'
        ? cfg['activeStoreId'].trim()
        : typeof cfg['default_store'] === 'string'
          ? cfg['default_store'].trim()
          : '';
    const asked = opts.storeId?.trim();
    // Hosts pass the placeholder `default` when no store was picked; it means the active store.
    const hasAsked = Boolean(asked) && cfg['stores'].some((e) => isRecord(e) && e['id'] === asked);
    const want = asked && (hasAsked || asked !== DEFAULT_STORE_ID) ? asked : active || storeId;
    for (const entry of cfg['stores']) {
      if (!isRecord(entry) || entry['id'] !== want) continue;
      const url = typeof entry['url'] === 'string' ? entry['url'].trim().replace(/\/+$/, '') : '';
      if (url && !BAD_URL_RE.test(url) && (url.startsWith('/stores/') || /^https?:\/\//i.test(url))) {
        const bp = (opts.client?.baseUrl ?? '').replace(/\/+$/, '');
        return url.startsWith('/') && bp && url.startsWith(`${bp}/`) ? url.slice(bp.length) : url;
      }
    }
  }
  return `/stores/${encodeURIComponent(storeId)}`;
}

function resolveFetch(opts: AutomationsApiOptions): AutomationsFetchFn {
  if (opts.fetch) return opts.fetch;
  const client = opts.client ?? getDefaultImpClient();
  return client.fetch.bind(client);
}

function readSeq(resp: Response, data: Record<string, unknown>): number | null {
  for (const name of ['x-imp-store-seq', 'x-imp-head-seq']) {
    const hdr = resp.headers?.get?.(name)?.trim();
    if (hdr && /^\d+$/.test(hdr)) return Number(hdr);
  }
  const direct = data['head_seq'] ?? (isRecord(data['result']) ? data['result']['head_seq'] : null);
  return typeof direct === 'number' && Number.isSafeInteger(direct) && direct >= 0 ? direct : null;
}

function extractErrorMessage(data: unknown, status: number, fallback: string): string {
  if (isRecord(data)) {
    const err = data['error'];
    if (typeof err === 'string' && err.trim()) return err.trim();
    if (isRecord(err) && typeof err['message'] === 'string' && err['message'].trim()) {
      return err['message'].trim();
    }
    if (typeof data['message'] === 'string' && data['message'].trim()) {
      return data['message'].trim();
    }
  }
  return status > 0 ? `${fallback} (HTTP ${status})` : fallback;
}

async function postJson(
  fx: AutomationsFetchFn,
  url: string,
  body: unknown,
  signal: AbortSignal,
): Promise<{ readonly resp: Response; readonly data: Record<string, unknown> }> {
  let resp: Response;
  try {
    resp = await fx(url, {
      method: 'POST',
      cache: 'no-store',
      headers: { accept: 'application/json', 'content-type': 'application/json' },
      body: JSON.stringify(body),
      signal,
    });
  } catch (err) {
    if (signal.aborted) throw err;
    const msg = err instanceof Error && err.message ? err.message : 'Network unavailable';
    throw new AutomationsApiError(msg, 0, true);
  }
  const raw: unknown = await resp.json().catch(() => null);
  const data = isRecord(raw) ? raw : {};
  if (!resp.ok) {
    const offline = resp.status === 503 || resp.status === 504;
    throw new AutomationsApiError(
      extractErrorMessage(data, resp.status, 'Store request failed'),
      resp.status,
      offline,
    );
  }
  return { resp, data };
}

async function queryTaggedNodes(
  fx: AutomationsFetchFn,
  base: string,
  tag: string,
  limit: number,
  maxPages: number,
  signal: AbortSignal,
  requireTags?: readonly string[],
): Promise<{ readonly nodes: readonly RawStoreNode[]; readonly seq: number | null }> {
  const clamped = clampLimit(limit, DEFAULT_QUERY_LIMIT);
  const out: RawStoreNode[] = [];
  let beforeTs: number | undefined;
  let beforeId: string | undefined;
  let seq: number | null = null;
  for (let page = 0; page < maxPages; page += 1) {
    const { resp, data } = await postJson(
      fx,
      `${base}/api/v1/query`,
      {
        op: 'tagged_page',
        query: {
          tag,
          ...(requireTags && requireTags.length > 0 ? { require_tags: requireTags } : {}),
          limit: clamped,
          include_out_edges: false,
          ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
          ...(beforeId ? { before_id: beforeId } : {}),
        },
      },
      signal,
    );
    const s = readSeq(resp, data);
    if (s !== null) seq = seq === null ? s : Math.max(seq, s);
    const result = isRecord(data['result']) ? data['result'] : {};
    const items = Array.isArray(result['items']) ? result['items'] : [];
    for (const item of items) {
      const node = parseRawStoreNode(item);
      if (node) out.push(node);
    }
    const nextTs =
      typeof result['next_before_ts'] === 'number' && Number.isFinite(result['next_before_ts'])
        ? result['next_before_ts']
        : undefined;
    const nextId =
      typeof result['next_before_id'] === 'string' && result['next_before_id'].trim()
        ? result['next_before_id'].trim()
        : undefined;
    if (
      result['exhausted'] === true ||
      items.length < clamped ||
      (nextTs === undefined && !nextId)
    ) {
      break;
    }
    beforeTs = nextTs;
    beforeId = nextId;
  }
  return { nodes: out, seq };
}

/** Loads all active `automation` nodes and a bounded recent `automation_run` summary page. */
export async function fetchAutomationsSnapshot(
  opts: AutomationsApiOptions,
  signal: AbortSignal,
): Promise<AutomationsSnapshot> {
  const fx = resolveFetch(opts);
  const base = resolveStoreBase(opts);
  const limit = clampLimit(opts.limit, DEFAULT_QUERY_LIMIT);
  const tenant = opts.tenantId?.trim();
  const [rulesRes, runsRes] = await Promise.all([
    queryTaggedNodes(
      fx,
      base,
      AUTOMATION_NODE_KIND,
      limit,
      MAX_PAGES,
      signal,
      tenant ? [`tenant:${tenant}`] : undefined,
    ),
    queryTaggedNodes(fx, base, AUTOMATION_RUN_NODE_KIND, MAX_QUERY_LIMIT, 1, signal),
  ]);

  const byNodeId = new Map<string, AutomationRecord>();
  for (const raw of rulesRes.nodes) {
    const parsed = parseAutomationNode(raw);
    if (parsed) byNodeId.set(parsed.nodeId, parsed);
  }
  const runs: AutomationRunRecord[] = [];
  for (const raw of runsRes.nodes) {
    const parsed = parseAutomationRunNode(raw);
    if (parsed) runs.push(parsed);
  }
  let asOfSeq: number | null = null;
  for (const s of [rulesRes.seq, runsRes.seq]) {
    if (s !== null) asOfSeq = asOfSeq === null ? s : Math.max(asOfSeq, s);
  }
  return {
    automations: sortAutomations([...byNodeId.values()]),
    latestRuns: latestRunsByAutomation(runs),
    asOfSeq,
    fetchedAtMs: (opts.now ?? Date.now)(),
  };
}

function parseEdge(raw: unknown): RawStoreEdge | null {
  if (!isRecord(raw)) return null;
  const src = typeof raw['src'] === 'string' ? raw['src'].trim() : '';
  const dst = typeof raw['dst'] === 'string' ? raw['dst'].trim() : '';
  const kind = typeof raw['kind'] === 'string' ? raw['kind'].trim() : '';
  if (!src || !dst) return null;
  const createdAt =
    typeof raw['created_at'] === 'number' && Number.isFinite(raw['created_at'])
      ? raw['created_at']
      : 0;
  return { src, dst, kind, created_at: createdAt };
}

/**
 * Loads an automation's `automation_run` nodes strictly by traversing outgoing
 * `Edge(automation -> run, kind: "automation.run")` and reading targets via bounded `Snapshot`.
 */
export async function fetchAutomationRuns(
  opts: AutomationsApiOptions,
  nodeId: string,
  signal: AbortSignal,
  limit?: number,
): Promise<{ readonly runs: readonly AutomationRunRecord[]; readonly asOfSeq: number | null }> {
  const fx = resolveFetch(opts);
  const base = resolveStoreBase(opts);
  const clamped = clampLimit(limit ?? opts.runsLimit, DEFAULT_RUNS_LIMIT);

  const edgeResp = await postJson(
    fx,
    `${base}/api/v1/read`,
    {
      op: 'read',
      read: { Edges: { src: nodeId, dst: null, kind: AUTOMATION_RUN_EDGE_KIND } },
    },
    signal,
  );
  let asOfSeq = readSeq(edgeResp.resp, edgeResp.data);
  const edgeResult = isRecord(edgeResp.data['result']) ? edgeResp.data['result'] : {};
  const rawEdges = Array.isArray(edgeResult['Edges']) ? edgeResult['Edges'] : [];
  const edges: RawStoreEdge[] = [];
  for (const item of rawEdges) {
    const e = parseEdge(item);
    if (e && e.src === nodeId && e.kind === AUTOMATION_RUN_EDGE_KIND) edges.push(e);
  }
  edges.sort((a, b) => b.created_at - a.created_at);

  const targetIds: string[] = [];
  const seen = new Set<string>();
  for (const e of edges) {
    const id = stripNodePrefix(e.dst);
    if (!id || seen.has(id)) continue;
    seen.add(id);
    targetIds.push(id);
    if (targetIds.length >= clamped) break;
  }
  if (targetIds.length === 0) return { runs: [], asOfSeq };

  const runs: AutomationRunRecord[] = [];
  for (let i = 0; i < targetIds.length; i += MAX_SNAPSHOT_BATCH) {
    const batch = targetIds.slice(i, i + MAX_SNAPSHOT_BATCH);
    const snapResp = await postJson(
      fx,
      `${base}/api/v1/read`,
      {
        op: 'read',
        read: { Snapshot: { reads: batch.map((id) => ({ Node: { id } })) } },
      },
      signal,
    );
    const s = readSeq(snapResp.resp, snapResp.data);
    if (s !== null) asOfSeq = asOfSeq === null ? s : Math.max(asOfSeq, s);
    const res = isRecord(snapResp.data['result']) ? snapResp.data['result'] : {};
    const snap = isRecord(res['Snapshot']) ? res['Snapshot'] : {};
    const entries = Array.isArray(snap['results']) ? snap['results'] : [];
    for (const entry of entries) {
      if (!isRecord(entry) || !isRecord(entry['Node'])) continue;
      const rawNode = parseRawStoreNode(entry['Node']);
      const parsed = rawNode ? parseAutomationRunNode(rawNode) : null;
      if (parsed) runs.push(parsed);
    }
  }
  return { runs: sortRunsNewestFirst(runs), asOfSeq };
}

export async function commitAutomation(
  opts: AutomationsApiOptions,
  req: {
    readonly nodeId: string;
    readonly tenantId: string;
    readonly owner: string;
    readonly body: AutomationBody;
    readonly status: AutomationNodeStatus;
    readonly expectedVersion: number;
    readonly clientOpId?: string;
  },
  signal: AbortSignal,
): Promise<AutomationCommitOutcome> {
  const fx = resolveFetch(opts);
  const base = resolveStoreBase(opts);
  const tags = projectAutomationTags(req.body, req.tenantId, req.status);
  const serializedBody = serializeAutomationBody(req.body);
  const clientOpId = req.clientOpId?.trim() || mintClientOpId();

  const { resp, data } = await postJson(
    fx,
    `${base}/api/v1/commit`,
    {
      client_op_id: clientOpId,
      preconditions: [{ NodeVersion: { id: req.nodeId, expected: req.expectedVersion } }],
      ops: [
        {
          // Omit `owner` so the Store resolves `caller` on create and preserves `cur.owner` on update.
          PutNode: {
            id: req.nodeId,
            tags,
            body: serializedBody,
          },
        },
      ],
    },
    signal,
  );

  const headSeq = readSeq(resp, data) ?? 0;
  const deduped = data['deduped'] === true;
  const returnedNodes = Array.isArray(data['nodes']) ? data['nodes'] : [];
  let matchedRaw: RawStoreNode | null = null;
  for (const item of returnedNodes) {
    const parsed = parseRawStoreNode(item);
    if (parsed && parsed.id === req.nodeId) {
      matchedRaw = parsed;
      break;
    }
  }
  const version = matchedRaw?.version ?? req.expectedVersion + 1;
  if (req.status === 'deleted') {
    return { record: null, version, headSeq, deduped };
  }
  const record =
    (matchedRaw ? parseAutomationNode(matchedRaw) : null) ?? {
      nodeId: req.nodeId,
      tenantId: req.tenantId,
      owner: matchedRaw?.owner ?? req.owner,
      version,
      tags,
      updatedAt: req.body.updated_at_ms,
      body: req.body,
    };
  return { record, version, headSeq, deduped };
}

export function createAutomation(
  opts: AutomationsApiOptions,
  body: AutomationBody,
  signal: AbortSignal,
  clientOpId?: string,
): Promise<AutomationCommitOutcome> {
  const tenantId = opts.tenantId?.trim() || DEFAULT_TENANT_ID;
  return commitAutomation(
    opts,
    {
      nodeId: automationNodeId(body.id, tenantId),
      tenantId,
      owner: opts.owner?.trim() ?? '',
      body,
      status: body.enabled ? 'enabled' : 'paused',
      expectedVersion: 0,
      ...(clientOpId ? { clientOpId } : {}),
    },
    signal,
  );
}

export function updateAutomation(
  opts: AutomationsApiOptions,
  existing: AutomationRecord,
  body: AutomationBody,
  signal: AbortSignal,
  clientOpId?: string,
): Promise<AutomationCommitOutcome> {
  return commitAutomation(
    opts,
    {
      nodeId: existing.nodeId,
      tenantId: existing.tenantId,
      owner: existing.owner || opts.owner?.trim() || '',
      body,
      status: body.enabled ? 'enabled' : 'paused',
      expectedVersion: existing.version,
      ...(clientOpId ? { clientOpId } : {}),
    },
    signal,
  );
}

export function setAutomationEnabled(
  opts: AutomationsApiOptions,
  existing: AutomationRecord,
  enabled: boolean,
  signal: AbortSignal,
  clientOpId?: string,
): Promise<AutomationCommitOutcome> {
  const nowMs = (opts.now ?? Date.now)();
  const nextBody = withAutomationEnabled(existing.body, enabled, nowMs);
  return updateAutomation(opts, existing, nextBody, signal, clientOpId);
}

/** Tombstones an automation via CAS (`status:deleted`, `enabled: false`), keeping run audit nodes. */
export function deleteAutomation(
  opts: AutomationsApiOptions,
  existing: AutomationRecord,
  signal: AbortSignal,
  clientOpId?: string,
): Promise<AutomationCommitOutcome> {
  const nowMs = (opts.now ?? Date.now)();
  return commitAutomation(
    opts,
    {
      nodeId: existing.nodeId,
      tenantId: existing.tenantId,
      owner: existing.owner || opts.owner?.trim() || '',
      body: withAutomationEnabled(existing.body, false, nowMs),
      status: 'deleted',
      expectedVersion: existing.version,
      ...(clientOpId ? { clientOpId } : {}),
    },
    signal,
  );
}

/**
 * Queues a single canonical `automation.run_now` `agent_command` via
 * `POST /stores/<id>/api/v1/commit` (lazy-imports `@imp/core/commands`).
 */
export async function triggerAutomationRunNow(
  opts: AutomationsApiOptions,
  req: {
    readonly id: string;
    readonly tenantId?: string;
    readonly event?: JsonObject;
    readonly skipWhen?: boolean;
    readonly clientOpId?: string;
  },
  signal: AbortSignal,
): Promise<AutomationRunNowOutcome> {
  const { dispatchCommand } = await import('@imp/core/commands');
  const fx = resolveFetch(opts);
  const base = resolveStoreBase(opts);
  const storeId = resolveStoreId(opts);
  let headSeq = 0;
  const params: JsonObject = {
    id: req.id,
    ...(req.tenantId && req.tenantId !== DEFAULT_TENANT_ID ? { tenant_id: req.tenantId } : {}),
    event: req.event ?? {},
    skip_when: req.skipWhen === true,
  };
  const dispatched = await dispatchCommand(
    {
      async commit(creq, sig) {
        const { resp, data } = await postJson(
          fx,
          `${base}/api/v1/commit`,
          {
            client_op_id: creq.clientOpId,
            preconditions: creq.preconditions,
            ops: creq.ops,
          },
          sig,
        );
        headSeq = readSeq(resp, data) ?? 0;
        return { ok: true, headSeq };
      },
    },
    {
      storeId,
      op: AUTOMATION_RUN_NOW_OP,
      assignee: 'agent:lead',
      door: 'two_way',
      params,
      ...(req.clientOpId ? { clientOpId: req.clientOpId } : {}),
    },
    signal,
  );
  return {
    commandId: dispatched.commandId,
    clientOpId: dispatched.clientOpId,
    headSeq,
  };
}

/**
 * Subscribes to live Store changes for `automation` and `automation_run` nodes.
 * Reuses the Workbench host's shared SSE delta stream when provided; otherwise
 * opens `GET /stores/<id>/api/v1/events` via `ImpClient.openSse`.
 */
export function subscribeAutomationEvents(
  opts: AutomationsApiOptions,
  handlers: {
    readonly sinceSeq?: number | null;
    readonly onChange: () => void;
    readonly onStatus?: (connected: boolean) => void;
  },
  signal: AbortSignal,
): () => void {
  if (signal.aborted) return () => {};

  if (opts.subscribeStoreDelta) {
    handlers.onStatus?.(true);
    return opts.subscribeStoreDelta((ev) => {
      if (!signal.aborted && isAutomationDeltaRelevant(ev)) handlers.onChange();
    }, signal);
  }

  const base = resolveStoreBase(opts);
  const since =
    typeof handlers.sinceSeq === 'number' &&
    Number.isSafeInteger(handlers.sinceSeq) &&
    handlers.sinceSeq >= 0
      ? `?since_seq=${handlers.sinceSeq}`
      : '';
  const url = `${base}/api/v1/events${since}`;
  const openFn =
    opts.openSse ??
    opts.client?.openSse?.bind(opts.client) ??
    (() => {
      const c = getDefaultImpClient();
      return c.openSse.bind(c);
    })();

  let es: AutomationsEventSource;
  try {
    es = openFn(url, { signal });
  } catch {
    handlers.onStatus?.(false);
    return () => {};
  }

  let closed = false;
  let lastHelloSeq = handlers.sinceSeq ?? null;
  const close = (): void => {
    if (closed) return;
    closed = true;
    signal.removeEventListener('abort', close);
    try {
      es.close();
    } catch {
      /* ignore close errors */
    }
  };

  es.onopen = () => {
    if (!closed) handlers.onStatus?.(true);
  };
  es.onerror = () => {
    if (!closed) handlers.onStatus?.(false);
  };
  es.addEventListener('hello', (ev: Event) => {
    if (closed) return;
    handlers.onStatus?.(true);
    try {
      const data: unknown = JSON.parse((ev as MessageEvent<string>).data);
      if (isRecord(data) && typeof data['head_seq'] === 'number' && Number.isSafeInteger(data['head_seq'])) {
        const nextSeq = data['head_seq'];
        if (lastHelloSeq !== null && nextSeq > lastHelloSeq) handlers.onChange();
        lastHelloSeq = nextSeq;
      }
    } catch {
      /* ignore malformed hello frame */
    }
  });
  es.addEventListener('resync', () => {
    if (!closed) handlers.onChange();
  });
  es.addEventListener('store_event', (ev: Event) => {
    if (closed) return;
    try {
      const data: unknown = JSON.parse((ev as MessageEvent<string>).data);
      if (isAutomationStoreEventRelevant(data)) handlers.onChange();
    } catch {
      /* ignore malformed store_event frame */
    }
  });

  signal.addEventListener('abort', close, { once: true });
  return close;
}
