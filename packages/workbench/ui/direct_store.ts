// Pure 6-primitive Option B Direct-Store adapter for packages/workbench/ui (lazy-loaded).
import type { CommandApprovalInput } from '@imp/core/commands';
import { type ImpClient, getDefaultImpClient } from '@imp/core/host/client';
import type { SyncTransport } from '@imp/core/state';
import { type WorkbenchNavLayout, normalizeWorkbenchNavLayout, sameWorkbenchNavLayout } from './pages';
import {
  type CachedPageRecord,
  type CachedPageTier,
  type CommitErrorKind,
  type CommitOp,
  type EntityKey,
  type Handle,
  type JsonObject,
  type JsonValue,
  type NodeRecord,
  type Precondition,
  type SqlScalar,
  type TableRowRecord,
  getWebStorage,
  parseDomainRevEtag,
  utf8ByteLength,
} from '@imp/core/idb';
import type {
  ApplyStoreEventsInput,
  ApplyStoreEventsOptions,
  ApplyStoreEventsResult,
  IncomingTreesQueryLike,
  IncomingTreesResultLike,
  OfflineCache,
  PutPageInput,
  ReadCacheStoreBasesInput,
  ReadCacheTransport,
  SeedIncomingTreesOptions,
  SeedIncomingTreesOutcome,
  SeedRootFenceLike,
  SeedRootItemLike,
  StoreEventLike,
} from './offline_cache';
import {
  type ConnectionState,
  type InboundSyncEvent,
  type OpProbeResult,
  type ReadResultFor,
  type ReadSyncHeaders,
  type ResyncReason,
  type StoreTransport,
  type SyncCursor,
  type SyncDeltaOp,
  type TransportCommitRequest,
  type TransportCommitResult,
  type TransportReadQuery,
  type TransportReadResult,
  isValidClientOpId,
} from '@imp/core/host/store';
import { mintClientOpId } from '@imp/core/dispatch';

export type DirectStoreAuth =
  | { readonly kind: 'bearer'; readonly token: string }
  | { readonly kind: 'cookie' };

export interface StaticStoreConfigEntry {
  readonly id: string;
  readonly url: string;
  readonly label?: string;
}

export interface StaticHostConfig {
  readonly stores: readonly StaticStoreConfigEntry[];
  readonly activeStoreId?: string;
  readonly feedbackChannel?: string;
}

export interface DirectStoreBinding {
  readonly config: StaticHostConfig;
  readonly basePath: string;
  readonly activeStoreId: string;
  /**
   * Optional default channel for `submitFeedbackDirect`. Resolution order:
   * explicit `req.channel`, `globalThis.__impBootPlugins.feedback_channel`
   * (or inline `#imp-mvp-plugins`), `binding.feedbackChannel`,
   * `config.feedbackChannel`, `policy:store.settings["ui.feedback.channel"]`,
   * then `'main'`. Note: `shell.ts` deletes `window.__impBootPlugins` after
   * reading the inline manifest at mount, so a stateless UI host follow-up
   * should expose `feedback_channel` in `/config.json` (forwarded via
   * `__impDirectStoreConfig`), `#imp-mvp-plugins`, or `policy:store.settings`
   * (or pass `feedbackChannel` through `shell.ts` when exposing it in the
   * plugin manifest endpoint).
   */
  readonly feedbackChannel?: string | undefined;
  readonly authForStore?: ((store: StaticStoreConfigEntry) => DirectStoreAuth | undefined) | undefined;
  readonly onAuthRequired?: ((storeId: string) => void) | undefined;
}

export type DirectStoreInput =
  | StaticHostConfig
  | {
      readonly config?: StaticHostConfig | null;
      readonly basePath?: string;
      readonly activeStoreId?: string;
      readonly feedbackChannel?: string;
      readonly probe?: boolean;
      readonly authForStore?: ((store: StaticStoreConfigEntry) => DirectStoreAuth | undefined) | undefined;
      readonly onAuthRequired?: ((storeId: string) => void) | undefined;
    };

const STORE_ID_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const BAD_URL_RE = /[\x00-\x1f\x7f]|^(?:javascript|data|vbscript):|\/\/[^/@]*@/i;
const FEEDBACK_CHANNEL_RE = /^[a-z0-9][a-z0-9_-]*(?:::[a-z0-9][a-z0-9_-]*)?$/;
const MAX_FEEDBACK_CHANNEL_LEN = 64;
const BLOB_SHA256_RE = /^[0-9a-f]{64}$/i;
const SAFE_IMAGE_FILENAME_RE = /^(?!\.)(?!.*\.\.)[A-Za-z0-9._-]{1,64}$/;
const SAFE_IMAGE_EXT_RE = /\.(?:png|jpe?g|webp|gif)$/i;
const TRANSPORT_NODE_MAX_BODY_BYTES = 1_048_576;
const TABLE_ABSENT_TTL_MS = 5_000;
const FEEDBACK_OP_MEMO_MAX = 64;
const feedbackOpCreatedMs = new Map<string, number>();

const normalizeFeedbackChannel = (raw: unknown): string | undefined => {
  if (typeof raw !== 'string') return undefined;
  if (/[\x00-\x1f\x7f]/.test(raw)) return undefined;
  const clean = raw.trim().toLowerCase();
  if (!clean || clean.length > MAX_FEEDBACK_CHANNEL_LEN || !FEEDBACK_CHANNEL_RE.test(clean)) return undefined;
  return clean;
};
export const STORE_V1 = '/api' + '/v1';
const GLOBAL_CFG_KEY = '__impDirectStoreConfig';
const CLIENT_MAP = new WeakMap<object, DirectStoreBinding>();
const PROBE_INFLIGHT = new WeakMap<object, Promise<DirectStoreBinding | null>>();
const PROBE_EMPTY = new WeakSet<object>();

const isObj = (v: unknown): v is Record<string, unknown> =>
  !!v && typeof v === 'object' && !Array.isArray(v);
const asStr = (v: unknown): string => (typeof v === 'string' ? v : '');
const asTrim = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const isSafeInt = (v: unknown): v is number =>
  typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;

export function parseStoreConfigJson(raw: unknown): StaticHostConfig | null {
  if (!isObj(raw) || !Array.isArray(raw['stores'])) return null;
  const seen = new Set<string>();
  const stores: StaticStoreConfigEntry[] = [];
  for (const item of raw['stores']) {
    if (!isObj(item)) return null;
    const rawId = asTrim(item['id']);
    const id = STORE_ID_RE.test(rawId) ? rawId : '';
    const rawUrl = id && typeof item['url'] === 'string' ? item['url'].trim().replace(/\/+$/, '') : '';
    let validUrl: string | null = null;
    if (rawUrl && !BAD_URL_RE.test(rawUrl)) {
      if (rawUrl.startsWith('/stores/')) {
        validUrl = rawUrl;
      } else if (/^https?:\/\//i.test(rawUrl)) {
        try {
          const parsed = new URL(rawUrl);
          if ((parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname) {
            validUrl = rawUrl;
          }
        } catch {
          validUrl = null;
        }
      }
    }
    if (!validUrl || seen.has(id)) return null;
    seen.add(id);
    const label = asTrim(item['label']);
    stores.push({ id, url: validUrl, ...(label ? { label } : {}) });
  }
  if (!stores.length) return null;
  const rawActive = asTrim(raw['activeStoreId']) || asTrim(raw['default_store']);
  const activeStoreId = rawActive && seen.has(rawActive) ? rawActive : undefined;
  const feedbackChannel = normalizeFeedbackChannel(raw['feedbackChannel'] ?? raw['feedback_channel']);
  return {
    stores,
    ...(activeStoreId ? { activeStoreId } : {}),
    ...(feedbackChannel ? { feedbackChannel } : {}),
  };
}

interface StoreConfigProbeResult {
  readonly config: StaticHostConfig | null;
  readonly definitive: boolean;
}

async function probeStoreConfigInternal(opts: {
  readonly baseUrl?: string;
  readonly fetch?: typeof fetch;
  readonly signal?: AbortSignal;
}): Promise<StoreConfigProbeResult> {
  const fx = opts.fetch ?? ((u: RequestInfo | URL, init?: RequestInit) => getDefaultImpClient().fetch(String(u), init));
  const base = opts.fetch ? (opts.baseUrl ?? '').replace(/\/+$/, '') : '';
  try {
    const r = await fx(`${base}/config.json`, {
      cache: 'no-store',
      credentials: 'same-origin',
      redirect: 'manual',
      ...(opts.signal ? { signal: opts.signal } : {}),
    });
    const st = r.status || 302;
    if (st === 404 || st === 204 || (st >= 400 && st < 500)) {
      return { config: null, definitive: true };
    }
    if (!r.ok || st >= 300) {
      return { config: null, definitive: st >= 300 && st < 500 };
    }
    const raw: unknown = await r.json().catch(() => null);
    return { config: parseStoreConfigJson(raw), definitive: true };
  } catch {
    return { config: null, definitive: false };
  }
}

export async function loadStoreConfigJson(opts: {
  readonly baseUrl?: string;
  readonly fetch?: typeof fetch;
  readonly signal?: AbortSignal;
} = {}): Promise<StaticHostConfig | null> {
  return (await probeStoreConfigInternal(opts)).config;
}

function raceSignal<T>(promise: Promise<T>, signal?: AbortSignal): Promise<T | null> {
  if (!signal) return promise;
  if (signal.aborted) return Promise.resolve(null);
  return new Promise<T | null>((resolve, reject) => {
    const onAbort = () => resolve(null);
    signal.addEventListener('abort', onAbort, { once: true });
    promise.then(
      (v) => { signal.removeEventListener('abort', onAbort); resolve(v); },
      (e) => { signal.removeEventListener('abort', onAbort); reject(e); },
    );
  });
}

export function bindDirectStoreConfig(
  key: object,
  config: StaticHostConfig,
  opts?: {
    readonly basePath?: string;
    readonly activeStoreId?: string;
    readonly feedbackChannel?: string;
    readonly authForStore?: ((store: StaticStoreConfigEntry) => DirectStoreAuth | undefined) | undefined;
    readonly onAuthRequired?: ((storeId: string) => void) | undefined;
  },
): DirectStoreBinding {
  const activeStoreId =
    (opts?.activeStoreId && config.stores.some((s) => s.id === opts.activeStoreId)
      ? opts.activeStoreId
      : config.activeStoreId) ?? config.stores[0]!.id;
  const feedbackChannel = normalizeFeedbackChannel(opts?.feedbackChannel) ?? normalizeFeedbackChannel(config.feedbackChannel);
  const binding: DirectStoreBinding = {
    config,
    basePath: (opts?.basePath ?? '').replace(/\/+$/, ''),
    activeStoreId,
    ...(feedbackChannel ? { feedbackChannel } : {}),
    ...(opts?.authForStore ? { authForStore: opts.authForStore } : {}),
    ...(opts?.onAuthRequired ? { onAuthRequired: opts.onAuthRequired } : {}),
  };
  CLIENT_MAP.set(key, binding);
  PROBE_EMPTY.delete(key);
  return binding;
}

export function getGlobalDirectStoreConfig(): StaticHostConfig | null {
  const g = globalThis as Record<string, unknown>;
  return parseStoreConfigJson(g[GLOBAL_CFG_KEY]);
}

export function getDirectStoreBinding(key: object | null | undefined): DirectStoreBinding | null {
  if (key) {
    const hit = CLIENT_MAP.get(key);
    if (hit) return hit;
  }
  const globalCfg = getGlobalDirectStoreConfig();
  if (globalCfg && key) {
    return bindDirectStoreConfig(key, globalCfg);
  }
  return globalCfg
    ? {
        config: globalCfg,
        basePath: '',
        activeStoreId: globalCfg.activeStoreId ?? globalCfg.stores[0]!.id,
        ...(globalCfg.feedbackChannel ? { feedbackChannel: globalCfg.feedbackChannel } : {}),
      }
    : null;
}

export async function resolveDirectStoreBinding(
  client: ImpClient,
  input?: DirectStoreInput | null,
  signal?: AbortSignal,
): Promise<DirectStoreBinding | null> {
  const cached = CLIENT_MAP.get(client);
  if (cached) return cached;
  if (input && typeof input === 'object' && 'stores' in input) {
    const parsed = parseStoreConfigJson(input);
    return parsed ? bindDirectStoreConfig(client, parsed, { basePath: client.baseUrl }) : null;
  }
  if (input && typeof input === 'object' && input.config !== undefined) {
    if (!input.config) return null;
    const parsed = parseStoreConfigJson(input.config);
    return parsed
      ? bindDirectStoreConfig(client, parsed, {
          basePath: input.basePath ?? client.baseUrl,
          ...(input.activeStoreId ? { activeStoreId: input.activeStoreId } : {}),
          ...(input.feedbackChannel ? { feedbackChannel: input.feedbackChannel } : {}),
          ...(input.authForStore ? { authForStore: input.authForStore } : {}),
          ...(input.onAuthRequired ? { onAuthRequired: input.onAuthRequired } : {}),
        })
      : null;
  }
  const globalCfg = getGlobalDirectStoreConfig();
  if (globalCfg) {
    return bindDirectStoreConfig(client, globalCfg, {
      basePath: (isObj(input) && typeof input['basePath'] === 'string' ? input['basePath'] : undefined) ?? client.baseUrl,
      ...(isObj(input) && typeof input['feedbackChannel'] === 'string' ? { feedbackChannel: input['feedbackChannel'] } : {}),
      ...(isObj(input) && typeof input['authForStore'] === 'function' ? { authForStore: input['authForStore'] as DirectStoreBinding['authForStore'] } : {}),
      ...(isObj(input) && typeof input['onAuthRequired'] === 'function' ? { onAuthRequired: input['onAuthRequired'] as DirectStoreBinding['onAuthRequired'] } : {}),
    });
  }
  if (!isObj(input) || input['probe'] !== true) return null;
  if (PROBE_EMPTY.has(client)) return null;
  const inflight = PROBE_INFLIGHT.get(client);
  if (inflight) return raceSignal(inflight, signal);
  const basePath = (typeof input['basePath'] === 'string' ? input['basePath'] : client.baseUrl).replace(/\/+$/, '');
  const job = probeStoreConfigInternal({
    fetch: (u, init) => client.fetch(String(u), init),
  })
    .then(({ config, definitive }) => {
      if (!config) {
        if (definitive) PROBE_EMPTY.add(client);
        return null;
      }
      return bindDirectStoreConfig(client, config, {
        basePath,
        ...(typeof input['activeStoreId'] === 'string' ? { activeStoreId: input['activeStoreId'] } : {}),
        ...(typeof input['feedbackChannel'] === 'string' ? { feedbackChannel: input['feedbackChannel'] } : {}),
        ...(typeof input['authForStore'] === 'function' ? { authForStore: input['authForStore'] as DirectStoreBinding['authForStore'] } : {}),
        ...(typeof input['onAuthRequired'] === 'function' ? { onAuthRequired: input['onAuthRequired'] as DirectStoreBinding['onAuthRequired'] } : {}),
      });
    })
    .finally(() => {
      PROBE_INFLIGHT.delete(client);
    });
  PROBE_INFLIGHT.set(client, job);
  return raceSignal(job, signal);
}

/**
 * Resolves the workbench Direct-Store binding, attaches `onAuthRequired`
 * (preserving any caller-supplied handler), and mirrors the binding onto the
 * `readCache`-wrapped client so `/api/auth/status` probes always target the
 * active `/stores/<id>` base even when `__impDirectStoreConfig` is absent.
 */
export async function resolveWorkbenchDirectStore(
  rawClient: ImpClient,
  wrappedClient: ImpClient,
  option: DirectStoreInput | boolean | null | undefined,
  isStaticShell: boolean,
  basePath: string,
  onAuthRequired: (storeId: string) => void,
  signal?: AbortSignal,
): Promise<DirectStoreBinding | null> {
  const input: DirectStoreInput = option && typeof option === 'object'
    ? option
    : { probe: isStaticShell || option === true, basePath, onAuthRequired };
  const resolved = await resolveDirectStoreBinding(rawClient, input, signal);
  if (!resolved) return null;
  const prev = resolved.onAuthRequired;
  const binding: DirectStoreBinding = prev === onAuthRequired
    ? resolved
    : {
        ...resolved,
        onAuthRequired: (sid: string): void => {
          prev?.(sid);
          onAuthRequired(sid);
        },
      };
  CLIENT_MAP.set(rawClient, binding);
  if (wrappedClient !== rawClient) CLIENT_MAP.set(wrappedClient, binding);
  return binding;
}

export function resolveStoreEntry(
  binding: DirectStoreBinding,
  storeId?: string,
): { readonly entry: StaticStoreConfigEntry; readonly storeBase: string; readonly renderBase: string } {
  const want = (storeId ?? '').trim();
  let entry: StaticStoreConfigEntry | undefined;
  if (want && want !== 'default') {
    entry = binding.config.stores.find((s) => s.id === want);
    if (!entry) {
      throw Object.assign(new Error(`Unknown store_id: ${want}`), { status: 404, code: 'E_UNKNOWN_STORE' });
    }
  } else {
    entry = binding.config.stores.find((s) => s.id === binding.activeStoreId) ?? binding.config.stores[0]!;
  }
  let storeBase = entry.url.replace(/\/+$/, '');
  if (storeBase.startsWith('/') && binding.basePath && storeBase.startsWith(`${binding.basePath}/`)) {
    storeBase = storeBase.slice(binding.basePath.length);
  }
  const renderBase =
    storeBase.startsWith('/') && binding.basePath && storeBase !== binding.basePath
      ? `${binding.basePath}${storeBase}`
      : storeBase;
  return { entry, storeBase, renderBase };
}

export async function storeFetch(
  client: Pick<ImpClient, 'fetch'>,
  binding: DirectStoreBinding,
  storeId: string | undefined,
  subPath: string,
  init: RequestInit = {},
): Promise<Response> {
  const { entry, storeBase } = resolveStoreEntry(binding, storeId);
  const url = `${storeBase}${subPath.startsWith('/') ? subPath : `/${subPath}`}`;
  const auth = binding.authForStore?.(entry);
  const headers = new Headers(init.headers);
  let credentials = init.credentials;
  if (auth?.kind === 'bearer' && auth.token) {
    if (!headers.has('authorization')) headers.set('authorization', `Bearer ${auth.token}`);
    credentials = 'omit';
  } else if (auth?.kind === 'cookie' && !credentials) {
    credentials = 'same-origin';
  }
  const resp = await client.fetch(url, {
    ...init,
    headers,
    ...(credentials ? { credentials } : {}),
  });
  if (resp.status === 401) {
    binding.onAuthRequired?.(entry.id);
  }
  return resp;
}

export function parseStoreSeqHeader(headers: Headers): number {
  const raw = headers.get('x-imp-store-seq')?.trim() ?? '';
  if (!/^\d+$/.test(raw)) return 0;
  const n = Number(raw);
  return Number.isSafeInteger(n) && n >= 0 ? n : 0;
}

export async function directStoreRead<T = unknown>(
  client: ImpClient,
  binding: DirectStoreBinding,
  read: unknown,
  opts?: {
    readonly storeId?: string;
    readonly fields?: readonly string[];
    readonly max_body_bytes?: number;
    readonly signal?: AbortSignal;
  },
): Promise<{ readonly result: T; readonly asOfSeq: number; readonly headers: Headers; readonly bodyTruncated?: boolean }> {
  const payload: Record<string, unknown> = { op: 'read', read };
  if (opts?.fields?.length) payload['fields'] = opts.fields;
  if (opts?.max_body_bytes !== undefined) payload['max_body_bytes'] = opts.max_body_bytes;
  const resp = await storeFetch(client, binding, opts?.storeId, `${STORE_V1}/read`, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify(payload),
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  const body: unknown = await resp.json().catch(() => null);
  if (!resp.ok) {
    const msg = isObj(body) && asTrim(body['error']) ? asTrim(body['error']) : `Store read failed (${resp.status})`;
    const code = isObj(body) && asTrim(body['code']) ? asTrim(body['code']) : undefined;
    throw Object.assign(new Error(msg), { status: resp.status, ...(code ? { code } : {}) });
  }
  const obj = isObj(body) ? body : {};
  return {
    result: obj['result'] as T,
    asOfSeq: parseStoreSeqHeader(resp.headers),
    headers: resp.headers,
    ...(obj['body_truncated'] === true ? { bodyTruncated: true } : {}),
  };
}

export async function directStoreTableRevs(
  client: ImpClient,
  binding: DirectStoreBinding,
  tables: readonly string[],
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<{ readonly revs: Readonly<Record<string, number>> | null; readonly asOfSeq: number; readonly headers: Headers }> {
  const resp = await storeFetch(client, binding, opts?.storeId, `${STORE_V1}/table_revs`, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify({ tables }),
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  const body: unknown = await resp.json().catch(() => null);
  if (!resp.ok) {
    const msg = isObj(body) && asTrim(body['error']) ? asTrim(body['error']) : `Store table_revs failed (${resp.status})`;
    const code = isObj(body) && asTrim(body['code']) ? asTrim(body['code']) : undefined;
    throw Object.assign(new Error(msg), { status: resp.status, ...(code ? { code } : {}) });
  }
  const rawRevs = isObj(body) ? body['revs'] : null;
  let revs: Record<string, number> | null = null;
  if (isObj(rawRevs)) {
    revs = {};
    for (const [k, v] of Object.entries(rawRevs)) {
      if (isSafeInt(v)) revs[k] = v;
    }
  }
  return { revs, asOfSeq: parseStoreSeqHeader(resp.headers), headers: resp.headers };
}

export async function directStoreQuery<T = unknown>(
  client: ImpClient,
  binding: DirectStoreBinding,
  req:
    | { readonly op: 'tagged_page'; readonly query: Record<string, unknown>; readonly fields?: readonly string[]; readonly max_body_bytes?: number }
    | { readonly op: 'incoming_tree'; readonly query: Record<string, unknown>; readonly fields?: readonly string[]; readonly max_body_bytes?: number }
    | { readonly op: 'active_nodes_page'; readonly after_id?: string | null; readonly limit?: number; readonly fields?: readonly string[]; readonly max_body_bytes?: number },
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<{ readonly result: T; readonly asOfSeq: number; readonly headers: Headers }> {
  const resp = await storeFetch(client, binding, opts?.storeId, `${STORE_V1}/query`, {
    method: 'POST',
    cache: 'no-store',
    headers: { 'content-type': 'application/json', accept: 'application/json' },
    body: JSON.stringify(req),
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  const body: unknown = await resp.json().catch(() => null);
  if (!resp.ok) {
    const msg = isObj(body) && asTrim(body['error']) ? asTrim(body['error']) : `Store query failed (${resp.status})`;
    const code = isObj(body) && asTrim(body['code']) ? asTrim(body['code']) : undefined;
    throw Object.assign(new Error(msg), { status: resp.status, ...(code ? { code } : {}) });
  }
  const obj = isObj(body) ? body : {};
  return {
    result: obj['result'] as T,
    asOfSeq: parseStoreSeqHeader(resp.headers),
    headers: resp.headers,
  };
}

export interface DirectCommitOutcome {
  readonly ok: boolean;
  readonly status: number;
  readonly headSeq?: number;
  readonly deduped?: boolean;
  readonly clientOpId: string;
  readonly nodes?: readonly unknown[];
  readonly edges?: readonly unknown[];
  readonly events?: readonly unknown[];
  readonly tableRows?: readonly unknown[];
  readonly deletedRows?: readonly unknown[];
  readonly kind?: CommitErrorKind | 'network' | 'auth_required' | 'unknown';
  readonly code?: string;
  readonly message?: string;
  readonly retryable?: boolean;
  readonly pending?: boolean;
  readonly retryAfterMs?: number;
  readonly serverRecord?: JsonValue;
  readonly serverVersion?: number;
  readonly seq?: number;
}

function parseRetryAfterMs(raw: string | null): number | undefined {
  if (!raw) return undefined;
  const s = raw.trim();
  if (/^\d+$/.test(s)) return Math.min(300_000, Math.max(250, Number(s) * 1000));
  const t = Date.parse(s);
  return Number.isFinite(t) ? Math.min(300_000, Math.max(250, t - Date.now())) : undefined;
}

/**
 * Commits pre-built `{ preconditions, ops }` to `POST /api/v1/commit`.
 * Serializes the payload ONCE before any network-drop retry so retries are
 * byte-identical (`compute_commit_request_hash` returns `deduped: true` instead of `409`).
 */
export async function directStoreCommit(
  client: ImpClient,
  binding: DirectStoreBinding,
  req: {
    readonly preconditions?: readonly unknown[];
    readonly ops: readonly unknown[];
    readonly clientOpId?: string;
    readonly storeId?: string;
    readonly storeUid?: string;
    readonly signal?: AbortSignal;
    readonly maxRetries?: number;
    readonly keepalive?: boolean;
  },
): Promise<DirectCommitOutcome> {
  const clientOpId = req.clientOpId ?? mintClientOpId();
  if (!isValidClientOpId(clientOpId)) {
    return { ok: false, status: 400, clientOpId, kind: 'validation', message: 'Invalid client_op_id', retryable: false };
  }
  // Build and serialize ONCE so retries cannot mutate ops/timestamps.
  const serializedBody = JSON.stringify({
    client_op_id: clientOpId,
    preconditions: req.preconditions ?? [],
    ops: req.ops,
  });
  const maxRetries = Math.max(0, Math.min(4, req.maxRetries ?? 1));

  let resp: Response;
  let dataObj: Record<string, unknown> = {};
  for (let attempt = 0; ; attempt++) {
    if (req.signal?.aborted) {
      return { ok: false, status: 0, clientOpId, kind: 'network', message: 'Aborted', retryable: false };
    }
    try {
      resp = await storeFetch(client, binding, req.storeId, `${STORE_V1}/commit`, {
        method: 'POST',
        cache: 'no-store',
        headers: {
          'content-type': 'application/json',
          accept: 'application/json',
          ...(req.storeUid ? { 'x-imp-store-uid': req.storeUid } : {}),
        },
        body: serializedBody,
        ...(req.keepalive && serializedBody.length < 16_384 ? { keepalive: true } : {}),
        ...(req.signal ? { signal: req.signal } : {}),
      });
      const parsed: unknown = await resp.json().catch(() => null);
      dataObj = isObj(parsed) ? parsed : {};
      break;
    } catch (err) {
      if (req.signal?.aborted || attempt >= maxRetries) {
        return {
          ok: false,
          status: 0,
          clientOpId,
          kind: 'network',
          message: err instanceof Error ? err.message : String(err),
          retryable: !req.signal?.aborted,
        };
      }
      await new Promise<void>((resolve) => {
        const tm = setTimeout(resolve, 100 * (attempt + 1));
        req.signal?.addEventListener('abort', () => { clearTimeout(tm); resolve(); }, { once: true });
      });
    }
  }

  const st = resp.status;
  const code = asTrim(dataObj['code']) || undefined;
  const message = asTrim(dataObj['error']) || `HTTP ${st}`;
  const retryAfterMs = parseRetryAfterMs(resp.headers.get('retry-after'));

  if (st === 202) {
    return { ok: false, status: 202, clientOpId, kind: 'unknown', pending: true, message: asTrim(dataObj['error']) || 'Pending', retryable: true, ...(retryAfterMs !== undefined ? { retryAfterMs } : {}) };
  }
  if (resp.ok) {
    const rawHeadSeq = dataObj['head_seq'];
    if (!isSafeInt(rawHeadSeq)) {
      return { ok: false, status: st, clientOpId, kind: 'backend', message: 'Missing CommitResult.head_seq', retryable: false };
    }
    return {
      ok: true,
      status: st,
      clientOpId,
      headSeq: rawHeadSeq,
      ...(dataObj['deduped'] === true ? { deduped: true } : {}),
      ...(Array.isArray(dataObj['nodes']) ? { nodes: dataObj['nodes'] } : {}),
      ...(Array.isArray(dataObj['edges']) ? { edges: dataObj['edges'] } : {}),
      ...(Array.isArray(dataObj['events']) ? { events: dataObj['events'] } : {}),
      ...(Array.isArray(dataObj['table_rows']) ? { tableRows: dataObj['table_rows'] } : {}),
      ...(Array.isArray(dataObj['deleted_rows']) ? { deletedRows: dataObj['deleted_rows'] } : {}),
    };
  }
  if (st === 401) {
    return { ok: false, status: 401, clientOpId, kind: 'auth_required', ...(code ? { code } : {}), message, retryable: false };
  }
  if (st === 403) {
    const vetoed = code === 'E_VETOED' || /veto/i.test(message);
    return { ok: false, status: 403, clientOpId, kind: vetoed ? 'vetoed' : 'permission', ...(code ? { code } : {}), message, retryable: false };
  }
  if (st === 409) {
    if (code === 'E_IDEMPOTENCY_MISMATCH') {
      return { ok: false, status: 409, clientOpId, kind: 'idempotency', code, message, retryable: false };
    }
    if (code === 'E_OP_UNKNOWN') {
      return { ok: false, status: 409, clientOpId, kind: 'unknown', code, message, retryable: false };
    }
    const sv = isSafeInt(dataObj['server_version']) ? dataObj['server_version'] : undefined;
    const seq = isSafeInt(dataObj['seq']) ? dataObj['seq'] : undefined;
    return {
      ok: false,
      status: 409,
      clientOpId,
      kind: 'precondition',
      code: code ?? 'E_PRECONDITION_FAILED',
      message,
      retryable: false,
      ...(dataObj['server_record'] !== undefined ? { serverRecord: dataObj['server_record'] as JsonValue } : {}),
      ...(sv !== undefined ? { serverVersion: sv } : {}),
      ...(seq !== undefined ? { seq } : {}),
    };
  }
  if (st >= 400 && st < 500 && st !== 408 && st !== 429) {
    return { ok: false, status: st, clientOpId, kind: 'validation', ...(code ? { code } : {}), message, retryable: false };
  }
  return {
    ok: false,
    status: st,
    clientOpId,
    kind: st === 508 ? 'depth' : 'backend',
    ...(code ? { code } : {}),
    message,
    retryable: st === 408 || st === 429 || st >= 500,
    ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
  };
}

export async function dispatchAgentCommand<T = Record<string, unknown>>(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts: {
    readonly op: string;
    readonly door: 'read' | 'two_way' | 'one_way';
    readonly params: Record<string, unknown>;
    readonly storeId?: string;
    readonly targetActor?: string;
    readonly clientOpId?: string;
    readonly ttlMs?: number;
    readonly waitTimeoutMs?: number;
    readonly approval?: CommandApprovalInput;
    readonly signal?: AbortSignal;
  },
): Promise<{ readonly result: T; readonly node: Record<string, unknown>; readonly headSeq: number }> {
  const sig = opts.signal ?? new AbortController().signal;
  const storeId = opts.storeId || 'default';
  const ttlMs = Math.max(5_000, opts.ttlMs ?? 30_000);
  const inlineCmdNodes = new Map<string, { readonly node: NodeRecord; readonly headSeq: number }>();
  let lastNode: Record<string, unknown> = {};
  let lastBodyTruncated = false;
  let commitErr: { readonly status: number; readonly code?: string; readonly kind: string; readonly message: string } | undefined;
  let commitHeadSeq = 0;

  const transport: SyncTransport = {
    connect() {},
    async read(_s, query, readSig) {
      if (query.kind !== 'node') throw new Error(`Unsupported command read kind: ${query.kind}`);
      const cached = inlineCmdNodes.get(query.id);
      if (cached) {
        inlineCmdNodes.delete(query.id);
        if (cached.node.body['body_truncated'] !== true) {
          lastNode = cached.node as unknown as Record<string, unknown>;
          lastBodyTruncated = false;
          return { kind: 'node', node: cached.node, asOfSeq: cached.headSeq } as never;
        }
      }
      const readRes = await directStoreRead<Record<string, unknown>>(
        client,
        binding,
        { Node: { id: query.id } },
        { max_body_bytes: TRANSPORT_NODE_MAX_BODY_BYTES, ...(opts.storeId ? { storeId: opts.storeId } : {}), signal: readSig },
      );
      const rawNode = isObj(readRes.result) && 'Node' in readRes.result ? readRes.result['Node'] : readRes.result;
      if (isObj(rawNode)) lastNode = rawNode;
      lastBodyTruncated = readRes.bodyTruncated === true
        || (isObj(rawNode) && isObj(rawNode['body']) && rawNode['body']['body_truncated'] === true);
      const rec = toNodeRecord(rawNode);
      return { kind: 'node', node: rec, asOfSeq: readRes.asOfSeq || commitHeadSeq } as never;
    },
    async commit(req, commitSig): Promise<TransportCommitResult> {
      const committed = await directStoreCommit(client, binding, {
        preconditions: req.preconditions,
        ops: req.ops,
        clientOpId: req.clientOpId,
        ...(opts.storeId ? { storeId: opts.storeId } : {}),
        signal: commitSig,
      });
      if (!committed.ok) {
        const errKind: CommitErrorKind =
          committed.kind === 'precondition'
          || committed.kind === 'validation'
          || committed.kind === 'permission'
          || committed.kind === 'vetoed'
          || committed.kind === 'idempotency'
          || committed.kind === 'depth'
          || committed.kind === 'backend'
            ? committed.kind
            : 'backend';
        commitErr = {
          status: committed.status,
          ...(committed.code ? { code: committed.code } : {}),
          kind: committed.kind ?? errKind,
          message: committed.message ?? 'Agent command commit failed',
        };
        return {
          ok: false,
          kind: errKind,
          ...(committed.code ? { code: committed.code } : {}),
          message: committed.message ?? 'Agent command commit failed',
          sent: true,
        };
      }
      commitHeadSeq = committed.headSeq ?? 0;
      for (const raw of committed.nodes ?? []) {
        const rec = toNodeRecord(raw);
        if (rec) inlineCmdNodes.set(rec.id, { node: rec, headSeq: commitHeadSeq });
      }
      return { ok: true, headSeq: commitHeadSeq, ...(committed.deduped ? { deduplicated: true } : {}) };
    },
  };

  const { awaitCommandResult, dispatchCommand } = await import('@imp/core/commands');
  const dispatched = await dispatchCommand(transport, {
    storeId,
    op: opts.op,
    door: opts.door,
    params: opts.params as JsonObject,
    ...(opts.clientOpId !== undefined ? { clientOpId: opts.clientOpId } : {}),
    ...(opts.targetActor ? { assignee: opts.targetActor } : {}),
    ...(opts.approval ? { approval: opts.approval } : {}),
    extraTags: [`op:${opts.op}`],
    ttlMs,
  }, sig);

  if (!dispatched.commit.ok) {
    const ce = commitErr as { readonly status: number; readonly code?: string; readonly kind: string; readonly message: string } | undefined;
    throw Object.assign(new Error(ce?.message ?? dispatched.commit.message), {
      status: ce?.status ?? 400,
      ...(ce?.code ? { code: ce.code } : dispatched.commit.code ? { code: dispatched.commit.code } : {}),
      kind: ce?.kind ?? dispatched.commit.kind,
    });
  }

  const waitTimeoutMs = Math.max(500, opts.waitTimeoutMs ?? 15_000);
  let outcome;
  try {
    outcome = await awaitCommandResult(transport, storeId, dispatched.commandId, sig, { timeoutMs: waitTimeoutMs });
  } catch (err) {
    if ((err as { code?: unknown } | null)?.code === 'E_COMMAND_TIMEOUT') {
      throw Object.assign(
        new Error(`Command ${opts.op} timed out waiting for the host agent.`),
        { status: 504, code: 'E_COMMAND_TIMEOUT', commandId: dispatched.commandId },
      );
    }
    throw err;
  }
  const lastBody = isObj(lastNode['body']) ? lastNode['body'] : null;
  const bodyTruncated = lastBodyTruncated || lastBody?.['body_truncated'] === true;
  if (outcome.status !== 'succeeded') {
    const errMsg = (typeof outcome.error?.['message'] === 'string' && outcome.error['message'])
      || (typeof outcome.error?.['error'] === 'string' && outcome.error['error'])
      || (bodyTruncated ? `Command ${opts.op} ${outcome.status} (response body was truncated)` : `Command ${opts.op} ${outcome.status}`);
    const errCode = (typeof outcome.error?.['code'] === 'string' && outcome.error['code']) || 'E_AGENT_COMMAND_FAILED';
    const errStatus = errCode === 'E_UPDATE_IN_PROGRESS' ? 409 : errCode === 'E_APPROVAL_REQUIRED' ? 403 : 500;
    throw Object.assign(new Error(errMsg), { status: errStatus, code: errCode });
  }
  if (bodyTruncated) {
    const bytes = isSafeInt(lastBody?.['body_bytes']) ? ` (${lastBody!['body_bytes']} bytes)` : '';
    throw Object.assign(new Error(`Command ${opts.op} result was truncated${bytes}.`), {
      status: 409,
      code: 'E_BODY_TRUNCATED',
    });
  }
  return {
    result: (outcome.result ?? (lastBody ?? {})) as T,
    node: lastNode,
    headSeq: outcome.headSeq ?? commitHeadSeq,
  };
}

// ── SqlVal & StoreRead decoding helpers ─────────────────────────────────────────

const encodeSqlVal = (v: SqlScalar): unknown =>
  v === null ? 'Null' : { [typeof v === 'string' ? 'Text' : typeof v === 'number' ? (Number.isSafeInteger(v) ? 'Int' : 'Real') : 'Bool']: v };

const decodeSqlVal = (v: unknown): SqlScalar => {
  if (v === 'Null' || v === null || v === undefined) return null;
  if (isObj(v)) {
    if ('Json' in v) return JSON.stringify(v['Json']);
    const inner = v['Text'] ?? v['Int'] ?? v['Real'] ?? v['Bool'];
    return inner === undefined ? null : (inner as SqlScalar);
  }
  return typeof v === 'string' || typeof v === 'number' || typeof v === 'boolean' ? v : null;
};

const toNodeRecord = (v: unknown): NodeRecord | null => {
  if (!isObj(v) || typeof v['id'] !== 'string' || !isObj(v['body']) || !isSafeInt(v['version'])) return null;
  return {
    id: v['id'],
    tags: Array.isArray(v['tags']) ? v['tags'].filter((t): t is string => typeof t === 'string') : [],
    owner: asStr(v['owner']),
    body: v['body'] as JsonObject,
    version: v['version'],
    updated_at: typeof v['updated_at'] === 'number' ? v['updated_at'] : 0,
  };
};

const toTableRowRecord = (table: string, raw: unknown, fallbackPk?: string | number): TableRowRecord | null => {
  if (!isObj(raw)) return null;
  const cols = isObj(raw['columns']) ? raw['columns'] : isObj(raw['fields']) ? raw['fields'] : null;
  if (!cols) return null;
  const fields: Record<string, SqlScalar> = {};
  for (const [k, v] of Object.entries(cols)) fields[k] = decodeSqlVal(v);
  const pkVal = fallbackPk ?? fields['id'] ?? Object.values(fields)[0] ?? '';
  const pk = typeof pkVal === 'string' || typeof pkVal === 'number' ? pkVal : String(pkVal ?? '');
  return {
    table,
    pk,
    fields,
    ...(isSafeInt(raw['version']) ? { version: raw['version'] } : {}),
  };
};

const encodeTransportRead = (q: TransportReadQuery): unknown => {
  if (q.kind === 'node') return { Node: { id: q.id } };
  if (q.kind === 'table_get') return { TableGet: { table: q.table, pk: encodeSqlVal(q.pk) } };
  if (q.kind === 'edges') {
    const t = q.nodeId.trim();
    const out = q.dir === 'out';
    const dst = out ? null : /^(human|agent|role|node):/.test(t) ? t : `node:${t}`;
    return { Edges: { src: out ? t : null, dst, ...(q.edgeKind ? { kind: q.edgeKind } : {}) } };
  }
  if (q.kind === 'tag_counts') return { TagCounts: { ...(q.prefix ? { prefix: q.prefix } : {}) } };
  if (q.kind === 'sync_meta') return 'SyncMeta';
  if (q.kind === 'snapshot') return { Snapshot: { reads: q.reads.map(encodeTransportRead) } };
  if (q.kind === 'nodes') {
    const lim = !q.cursor && isSafeInt(q.limit) ? Math.min(200, q.limit + 1) : 200;
    return {
      Nodes: {
        ...(q.owner ? { owner: q.owner } : {}),
        ...(q.tags?.length ? { tags: [...new Set(q.tags)] } : {}),
        ...(q.anyTags?.length ? { any_tags: [...new Set(q.anyTags)] } : {}),
        ...(q.excludeTags?.length ? { exclude_tags: [...new Set(q.excludeTags)] } : {}),
        limit: lim,
        ...(q.orderBy ? { order_by: `${q.orderBy.field}_${q.orderBy.dir}` } : {}),
      },
    };
  }
  const filters: unknown[] = [];
  for (const f of q.filters ?? []) {
    const opName = f.op.replace(/(^|_)(.)/g, (_, __, ch: string) => ch.toUpperCase());
    if (f.op === 'like') continue;
    filters.push({
      column: f.col,
      op: f.op === 'in' ? { In: f.vals.map(encodeSqlVal) } : 'val' in f ? { [opName]: encodeSqlVal(f.val) } : opName,
    });
  }
  return {
    TableQuery: {
      table: q.table,
      query: {
        filters,
        order_by: (q.orderBy ?? []).map((o) => ({ column: o.col, desc: o.dir === 'desc' })),
        limit: !q.cursor && isSafeInt(q.limit) ? Math.min(200, q.limit + 1) : 200,
      },
    },
  };
};

const isForbiddenPathSegment = (seg: string): boolean =>
  !seg || seg === '__proto__' || seg === 'constructor' || seg === 'prototype';

const omitDottedPath = (obj: JsonObject, segs: readonly string[], idx: number): JsonObject => {
  const seg = segs[idx]!;
  if (isForbiddenPathSegment(seg) || !Object.prototype.hasOwnProperty.call(obj, seg)) return obj;
  if (idx === segs.length - 1) {
    const next: Record<string, JsonValue> = {};
    for (const [k, v] of Object.entries(obj)) {
      if (k !== seg) next[k] = v as JsonValue;
    }
    return next;
  }
  const child = obj[seg];
  if (!isObj(child)) return obj;
  const pruned = omitDottedPath(child as JsonObject, segs, idx + 1);
  if (pruned === child) return obj;
  return { ...obj, [seg]: pruned };
};

const stripNodeOmitBody = (node: NodeRecord, omitPaths: readonly (readonly string[])[]): NodeRecord => {
  let body = node.body;
  for (const segs of omitPaths) {
    body = omitDottedPath(body, segs, 0);
  }
  return body === node.body ? node : { ...node, body };
};

const parseOmitBodyPaths = (omitBody?: readonly string[]): readonly (readonly string[])[] => {
  if (!omitBody?.length) return [];
  const out: string[][] = [];
  for (const raw of omitBody) {
    if (typeof raw !== 'string') continue;
    const trimmed = raw.trim();
    if (!trimmed) continue;
    const segs = trimmed.split('.');
    if (segs.some(isForbiddenPathSegment)) continue;
    out.push(segs);
  }
  return out;
};

const queryNeedsNodeBodyBudget = (q: TransportReadQuery): boolean =>
  q.kind === 'node'
  || q.kind === 'nodes'
  || (q.kind === 'snapshot' && q.reads.some(queryNeedsNodeBodyBudget));

const decodeTransportRead = (
  q: TransportReadQuery,
  raw: unknown,
  asOfSeq: number,
  hdrs: Headers,
): TransportReadResult => {
  const syncHeaders: ReadSyncHeaders = {
    storeUid: hdrs.get('x-imp-store-uid')?.trim() ?? '',
    schemaVersion: Number(hdrs.get('x-imp-store-schema-version') ?? 0) || 0,
    eventsFloorSeq: Number(hdrs.get('x-imp-store-floor-seq') ?? 0) || 0,
  };
  const d = isObj(raw) ? raw : {};
  const base = { asOfSeq, ...syncHeaders };
  if (q.kind === 'node') {
    const node = toNodeRecord(d['Node']);
    return { kind: 'node', ...base, node };
  }
  if (q.kind === 'nodes') {
    const omitPaths = parseOmitBodyPaths(q.omitBody);
    const rawList = (Array.isArray(d['Nodes']) ? d['Nodes'] : []).map(toNodeRecord).filter((n): n is NodeRecord => n !== null);
    const list = omitPaths.length ? rawList.map((n) => stripNodeOmitBody(n, omitPaths)) : rawList;
    const off = q.cursor && /^\d+$/.test(q.cursor) ? Number(q.cursor) : 0;
    const lim = q.limit;
    const sliced = list.slice(off);
    const hasMore = isSafeInt(lim) && sliced.length > lim;
    return {
      kind: 'nodes',
      ...base,
      items: hasMore ? sliced.slice(0, lim) : sliced,
      hasMore,
      nextCursor: hasMore ? String(off + lim!) : null,
      totalExact: hasMore ? null : list.length,
    };
  }
  if (q.kind === 'edges') {
    const edges = (Array.isArray(d['Edges']) ? d['Edges'] : [])
      .filter((e): e is Record<string, unknown> => isObj(e) && typeof e['src'] === 'string' && typeof e['dst'] === 'string')
      .map((e) => ({ src: e['src'] as string, dst: e['dst'] as Handle, kind: asStr(e['kind']), created_at: typeof e['created_at'] === 'number' ? e['created_at'] : 0 }));
    return { kind: 'edges', ...base, edges };
  }
  if (q.kind === 'table_get') {
    const row = toTableRowRecord(q.table, d['TableRow'], q.pk);
    return { kind: 'table', ...base, items: row ? [row] : [], hasMore: false, nextCursor: null, totalExact: row ? 1 : 0 };
  }
  if (q.kind === 'table') {
    const rows = (Array.isArray(d['TableRows']) ? d['TableRows'] : [])
      .map((r) => toTableRowRecord(q.table, r))
      .filter((r): r is TableRowRecord => r !== null);
    const off = q.cursor && /^\d+$/.test(q.cursor) ? Number(q.cursor) : 0;
    const lim = q.limit;
    const sliced = rows.slice(off);
    const hasMore = isSafeInt(lim) && sliced.length > lim;
    return {
      kind: 'table',
      ...base,
      items: hasMore ? sliced.slice(0, lim) : sliced,
      hasMore,
      nextCursor: hasMore ? String(off + lim!) : null,
      totalExact: hasMore ? null : rows.length,
    };
  }
  if (q.kind === 'tag_counts') {
    const counts: Record<string, number> = {};
    for (const c of Array.isArray(d['TagCounts']) ? d['TagCounts'] : []) {
      if (isObj(c) && typeof c['tag'] === 'string') counts[c['tag']] = isSafeInt(c['count']) ? c['count'] : 0;
    }
    return { kind: 'tag_counts', ...base, counts };
  }
  if (q.kind === 'sync_meta') {
    const m = isObj(d['SyncMeta']) ? d['SyncMeta'] : {};
    return {
      kind: 'sync_meta',
      asOfSeq: isSafeInt(m['head_seq']) ? m['head_seq'] : asOfSeq,
      storeUid: asStr(m['store_uid']) || syncHeaders.storeUid || '',
      schemaVersion: isSafeInt(m['schema_version']) ? m['schema_version'] : (syncHeaders.schemaVersion ?? 0),
      eventsFloorSeq: isSafeInt(m['events_floor_seq']) ? m['events_floor_seq'] : (syncHeaders.eventsFloorSeq ?? 0),
    };
  }
  const snap = isObj(d['Snapshot']) ? d['Snapshot'] : {};
  const results = Array.isArray(snap['results']) ? snap['results'] : [];
  const snapSeq = isSafeInt(snap['seq']) ? snap['seq'] : asOfSeq;
  return {
    kind: 'snapshot',
    asOfSeq: snapSeq,
    storeUid: asStr(snap['store_uid']) || syncHeaders.storeUid || '',
    schemaVersion: isSafeInt(snap['schema_version']) ? snap['schema_version'] : (syncHeaders.schemaVersion ?? 0),
    eventsFloorSeq: isSafeInt(snap['events_floor_seq']) ? snap['events_floor_seq'] : (syncHeaders.eventsFloorSeq ?? 0),
    results: q.reads.map((sub, i) => decodeTransportRead(sub, results[i], snapSeq, hdrs)),
  };
};

const wirePreToRust = (p: Precondition): unknown => {
  if ('NodeVersion' in p) return { NodeVersion: p.NodeVersion };
  if ('EdgeExists' in p) return { EdgeExists: p.EdgeExists };
  const tv = p.TableVersion;
  return { TableVersion: { table: tv.table, pk: encodeSqlVal(tv.pk), expected: tv.expected } };
};

const wireOpToRust = (op: CommitOp): unknown => {
  if ('TablePut' in op) {
    const vals: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(op.TablePut.values)) vals[k] = encodeSqlVal(v);
    return { TablePut: { ...op.TablePut, pk: encodeSqlVal(op.TablePut.pk), values: vals } };
  }
  if ('TablePatch' in op) {
    const fields: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(op.TablePatch.fields)) fields[k] = encodeSqlVal(v);
    return { TablePatch: { ...op.TablePatch, pk: encodeSqlVal(op.TablePatch.pk), fields } };
  }
  if ('TableDelete' in op) {
    return { TableDelete: { ...op.TableDelete, pk: encodeSqlVal(op.TableDelete.pk) } };
  }
  return op;
};

interface TablePresenceOutcome {
  readonly present: boolean;
  readonly asOfSeq: number;
  readonly headers: Headers;
}

interface InflightTableProbe {
  readonly ac: AbortController;
  waiters: number;
  readonly promise: Promise<TablePresenceOutcome>;
}

interface StoreTablePresenceBucket {
  readonly present: Set<string>;
  readonly absent: Map<string, { readonly expiresAt: number; readonly asOfSeq: number; readonly headers: Headers }>;
  readonly inflight: Map<string, InflightTableProbe>;
  unsupported: boolean;
  gen: number;
  storeUid: string;
  revEpoch: string;
  schemaVersion: number;
}

const eventTableHint = (target: string, payload: Record<string, unknown>): string => {
  const fromPayload = asTrim(payload['table']);
  if (fromPayload) return fromPayload;
  const clean = target.trim().replace(/^table:/, '');
  const sep = clean.indexOf(':');
  return (sep >= 0 ? clean.slice(0, sep) : clean).trim();
};

const awaitWithAbort = <T>(
  promise: Promise<T>,
  signal: AbortSignal,
  onCallerAbort: () => void,
): Promise<T> => {
  if (signal.aborted) {
    promise.catch(() => {});
    onCallerAbort();
    return Promise.reject(signal.reason ?? new DOMException('Aborted', 'AbortError'));
  }
  return new Promise<T>((resolve, reject) => {
    const onAbort = () => {
      onCallerAbort();
      reject(signal.reason ?? new DOMException('Aborted', 'AbortError'));
    };
    signal.addEventListener('abort', onAbort, { once: true });
    promise.then(
      (v) => { signal.removeEventListener('abort', onAbort); resolve(v); },
      (e) => { signal.removeEventListener('abort', onAbort); reject(e); },
    );
  });
};

const DEFAULT_QUOTA_TOP_STALE_AFTER_MS = 900_000;
const QUOTA_TOP_FUTURE_SKEW_MS = 60_000;
const QUOTA_TOP_REFRESH_FOLLOWUP_MS = 250;

export interface DirectQuotaTopHeadline {
  readonly pct: number | null;
  readonly window: string;
  readonly health: string;
  readonly ts_ms?: number;
  readonly stale_after_ms?: number;
  readonly source?: string;
}

export interface DirectQuotaTopUpdate {
  readonly storeId: string;
  readonly seq: number;
  readonly quotaTop: DirectQuotaTopHeadline | null;
  readonly updatedAtMs: number;
}

const VALID_QUOTA_TOP_HEALTH = new Set([
  'ok',
  'warn',
  'danger',
  'blocked',
  'exhausted',
  'stale',
  'unmetered',
]);

function quotaTopNodeTs(node: Record<string, unknown>, body: Record<string, unknown>): number {
  const bTs = body['updated_at_ms'];
  if (typeof bTs === 'number' && Number.isFinite(bTs) && bTs > 0) return Math.trunc(bTs);
  const nTs = node['updated_at'];
  return typeof nTs === 'number' && Number.isFinite(nTs) && nTs > 0 ? Math.trunc(nTs) : 0;
}

export function normalizeQuotaTopPayload(
  raw: unknown,
  nowMs: number = Date.now(),
  fallbackTsMs = 0,
): DirectQuotaTopHeadline | null {
  if (!isObj(raw)) return null;
  const healthRaw = asTrim(raw['health']).toLowerCase();
  if (!VALID_QUOTA_TOP_HEALTH.has(healthRaw)) return null;
  const win = asTrim(raw['window']);
  const src = asTrim(raw['source']);
  const tsRaw = raw['ts_ms'];
  const tsMs = typeof tsRaw === 'number' && Number.isFinite(tsRaw) && tsRaw > 0
    ? Math.trunc(tsRaw)
    : (fallbackTsMs > 0 ? Math.trunc(fallbackTsMs) : undefined);
  const staleRaw = raw['stale_after_ms'];
  const staleAfterMs = typeof staleRaw === 'number' && Number.isFinite(staleRaw) && staleRaw > 0
    ? Math.trunc(staleRaw)
    : DEFAULT_QUOTA_TOP_STALE_AFTER_MS;

  if (healthRaw === 'unmetered') {
    return {
      pct: null,
      window: '',
      health: 'unmetered',
      ...(tsMs !== undefined ? { ts_ms: tsMs } : {}),
      ...(src ? { source: src } : {}),
    };
  }

  const isExpired = tsMs !== undefined && (
    nowMs - tsMs > staleAfterMs || tsMs > nowMs + QUOTA_TOP_FUTURE_SKEW_MS
  );
  if (healthRaw === 'stale' || isExpired) {
    return {
      pct: null,
      window: win,
      health: 'stale',
      ...(tsMs !== undefined ? { ts_ms: tsMs } : {}),
      stale_after_ms: staleAfterMs,
      ...(src ? { source: src } : {}),
    };
  }

  const pctRaw = raw['pct'];
  const pct = typeof pctRaw === 'number' && Number.isFinite(pctRaw) && pctRaw >= 0
    ? Math.round(pctRaw * 10_000) / 10_000
    : (healthRaw === 'blocked' || healthRaw === 'exhausted' ? 100 : null);
  if (pct === null) return null;
  return {
    pct,
    window: win,
    health: healthRaw,
    ...(tsMs !== undefined ? { ts_ms: tsMs } : {}),
    stale_after_ms: staleAfterMs,
    ...(src ? { source: src } : {}),
  };
}

export function selectNewestQuotaTopFromNodes(
  nodes: readonly unknown[],
  nowMs: number = Date.now(),
): { readonly quotaTop: DirectQuotaTopHeadline | null; readonly updatedAtMs: number } {
  let bestTs = -1;
  let bestRaw: unknown = null;
  let bestFallbackTs = 0;
  let sawValid = false;
  for (const n of nodes) {
    if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
    const body = n['body'];
    const inner = 'quota_top' in body ? body['quota_top'] : (typeof body['health'] === 'string' ? body : undefined);
    if (inner === undefined) continue;
    const ts = quotaTopNodeTs(n, body);
    if (!sawValid || ts > bestTs) {
      sawValid = true;
      bestTs = ts;
      bestRaw = inner;
      bestFallbackTs = ts;
    }
  }
  if (!sawValid) return { quotaTop: null, updatedAtMs: 0 };
  return {
    quotaTop: normalizeQuotaTopPayload(bestRaw, nowMs, bestFallbackTs),
    updatedAtMs: bestTs > 0 ? bestTs : 0,
  };
}

export function mergeQuotaTopIntoChromeSummary(
  prev: Readonly<Record<string, unknown>> | null,
  update: DirectQuotaTopUpdate,
): Readonly<Record<string, unknown>> | null {
  const prevExtras = prev && isObj(prev['extras']) ? prev['extras'] : null;
  const nextExtras: Record<string, unknown> = prevExtras ? { ...prevExtras } : {};
  if (update.quotaTop) nextExtras['quota_top'] = Object.freeze({ ...update.quotaTop });
  else delete nextExtras['quota_top'];
  const hasExtras = Object.keys(nextExtras).length > 0;
  const sameStore = Boolean(prev && prev['storeId'] === update.storeId);
  if (!sameStore && !hasExtras) return null;
  const prevSeq = sameStore && typeof prev?.['seq'] === 'number' && Number.isFinite(prev['seq']) ? prev['seq'] : 0;
  const nextSeq = Math.max(prevSeq, update.seq);
  const prevQt = prevExtras?.['quota_top'] ?? null;
  const nextQt = update.quotaTop ?? null;
  if (sameStore && JSON.stringify(prevQt) === JSON.stringify(nextQt)) return prev;
  return Object.freeze({
    seq: nextSeq,
    storeId: update.storeId,
    waitingCount: sameStore && typeof prev?.['waitingCount'] === 'number' ? prev['waitingCount'] : 0,
    waitingForMeCount: sameStore && typeof prev?.['waitingForMeCount'] === 'number' ? prev['waitingForMeCount'] : 0,
    openApprovals: sameStore && typeof prev?.['openApprovals'] === 'number' ? prev['openApprovals'] : 0,
    activeTasks: sameStore && typeof prev?.['activeTasks'] === 'number' ? prev['activeTasks'] : 0,
    tasks: sameStore && isObj(prev?.['tasks']) ? prev['tasks'] : null,
    ...(hasExtras ? { extras: Object.freeze(nextExtras) } : {}),
  });
}

export function applyDirectQuotaTopToSignal(
  sig: { peek(): Readonly<Record<string, unknown>> | null; value: Readonly<Record<string, unknown>> | null },
  update: DirectQuotaTopUpdate,
  opts: {
    readonly activeStoreId: string;
    readonly binding?: DirectStoreBinding | null;
    readonly aborted?: boolean;
    readonly offline?: boolean;
    readonly authPaused?: boolean;
    readonly now?: () => number;
  },
): boolean {
  if (opts.aborted || opts.offline || opts.authPaused) return false;
  const activeSid = opts.activeStoreId.trim() || 'default';
  const matchesStore = (raw: string): boolean => {
    if (!raw || raw === activeSid) return true;
    if (opts.binding) {
      try {
        return resolveStoreEntry(opts.binding, raw).entry.id === resolveStoreEntry(opts.binding, activeSid).entry.id;
      } catch {
        return false;
      }
    }
    return false;
  };
  if (!matchesStore(update.storeId)) return false;
  const normalized = update.quotaTop ? normalizeQuotaTopPayload(update.quotaTop, (opts.now ?? Date.now)()) : null;
  const next = mergeQuotaTopIntoChromeSummary(sig.peek(), {
    ...update,
    storeId: activeSid,
    quotaTop: normalized,
  });
  if (next === sig.peek()) return false;
  sig.value = next;
  return true;
}

interface QuotaTopSeed {
  readonly nodes: readonly unknown[];
  readonly seq: number;
}

interface QuotaTopBindingHub {
  readonly seeds: Map<string, QuotaTopSeed>;
  readonly inflight: Map<string, Promise<void>>;
  readonly listeners: Set<(storeId: string, nodes: readonly unknown[], seq: number) => void>;
  gen: number;
}

const quotaTopHubs = new WeakMap<DirectStoreBinding, QuotaTopBindingHub>();

function getQuotaTopHub(binding: DirectStoreBinding): QuotaTopBindingHub {
  let hub = quotaTopHubs.get(binding);
  if (!hub) {
    hub = { seeds: new Map(), inflight: new Map(), listeners: new Set(), gen: 0 };
    quotaTopHubs.set(binding, hub);
  }
  return hub;
}

/** Shares a piggybacked `quota_top` Snapshot slot with sync transports on the same binding. */
function trackQuotaTopSnapshot(
  binding: DirectStoreBinding,
  storeId: string | undefined,
  readPromise: Promise<{ readonly result: Record<string, unknown>; readonly asOfSeq: number }>,
  slotIdx: number,
): void {
  const sid = resolveStoreEntry(binding, storeId).entry.id;
  const hub = getQuotaTopHub(binding);
  const gen = hub.gen;
  const track = readPromise.then(
    ({ result, asOfSeq }) => {
      if (hub.gen !== gen) return;
      const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
      const results = Array.isArray(snap['results']) ? snap['results'] : [];
      const slot = results[slotIdx];
      if (!isObj(slot) || !Array.isArray(slot['Nodes'])) return;
      const seq = isSafeInt(snap['seq']) ? snap['seq'] : asOfSeq;
      const prev = hub.seeds.get(sid);
      if (prev && prev.seq > seq) return;
      hub.seeds.set(sid, { nodes: slot['Nodes'], seq });
      for (const fn of hub.listeners) fn(sid, slot['Nodes'], seq);
    },
    () => undefined,
  );
  hub.inflight.set(sid, track);
  void track.then(() => {
    if (hub.inflight.get(sid) === track) hub.inflight.delete(sid);
  });
}

/** Direct-Store `StoreTransport` over Store HTTP v1 primitives. */
export function createDirectStoreSyncTransport(opts: {
  readonly client: ImpClient;
  readonly binding: DirectStoreBinding;
  readonly signal?: AbortSignal;
  readonly now?: () => number;
  readonly onAuthRequired?: () => void;
  readonly onConnectionState?: (state: ConnectionState) => void;
  readonly onStoreEvent?: (storeId: string, event: StoreEventLike) => void;
  readonly onQuotaTop?: (update: DirectQuotaTopUpdate) => void;
  readonly chromeSummary?: { peek(): Readonly<Record<string, unknown>> | null; value: Readonly<Record<string, unknown>> | null };
  readonly sync?: { peek(): { readonly storeId?: string; readonly phase?: string; readonly authRequired?: boolean } };
}): StoreTransport & { readonly seedQuotaTop?: (storeId: string, nodes: readonly unknown[], seq: number) => void } {
  const { client, binding } = opts;
  const now = opts.now ?? Date.now;
  const tabId = mintClientOpId();
  let paused = false;
  let authPaused = false;
  let closed = false;
  const streamAcs = new Set<AbortController>();
  let lastCursors: readonly SyncCursor[] = [];
  let lastHandler: ((ev: InboundSyncEvent) => void) | null = null;
  const tableBuckets = new Map<string, StoreTablePresenceBucket>();

  const canonicalStoreId = (storeId?: string): string => resolveStoreEntry(binding, storeId).entry.id;

  const getTableBucket = (storeId?: string): StoreTablePresenceBucket => {
    const sid = canonicalStoreId(storeId);
    let b = tableBuckets.get(sid);
    if (!b) {
      b = { present: new Set(), absent: new Map(), inflight: new Map(), unsupported: false, gen: 0, storeUid: '', revEpoch: '', schemaVersion: 0 };
      tableBuckets.set(sid, b);
    }
    return b;
  };

  const invalidateStoreTables = (storeId: string, resetPresent: boolean, onlyTable?: string): void => {
    const sid = canonicalStoreId(storeId);
    const b = tableBuckets.get(sid);
    if (!b) return;
    b.gen++;
    if (onlyTable) {
      b.absent.delete(onlyTable);
      b.inflight.delete(onlyTable);
      if (resetPresent) b.present.delete(onlyTable);
      return;
    }
    b.absent.clear();
    b.inflight.clear();
    if (resetPresent) {
      b.present.clear();
      b.unsupported = false;
    }
  };

  const probeTablePresence = async (
    storeId: string,
    rawTable: string,
    signal: AbortSignal,
  ): Promise<TablePresenceOutcome> => {
    const table = rawTable.trim();
    if (!table) return { present: true, asOfSeq: 0, headers: new Headers() };
    const sid = canonicalStoreId(storeId);
    const b = getTableBucket(sid);
    if (b.unsupported || b.present.has(table)) {
      return { present: true, asOfSeq: 0, headers: new Headers() };
    }
    if (signal.aborted) {
      throw signal.reason ?? new DOMException('Aborted', 'AbortError');
    }
    const cachedAbsent = b.absent.get(table);
    const ts = now();
    if (cachedAbsent) {
      if (ts < cachedAbsent.expiresAt) {
        return { present: false, asOfSeq: cachedAbsent.asOfSeq, headers: cachedAbsent.headers };
      }
      b.absent.delete(table);
    }
    let flight = b.inflight.get(table);
    if (flight) {
      flight.waiters++;
    } else {
      const ac = new AbortController();
      const gen0 = b.gen;
      const cur: InflightTableProbe = {
        ac,
        waiters: 1,
        promise: directStoreTableRevs(client, binding, [table], { storeId: sid, signal: ac.signal })
          .then(({ revs, asOfSeq, headers }) => {
            if (revs === null) {
              if (b.gen === gen0) b.unsupported = true;
              return { present: true, asOfSeq, headers };
            }
            const exists = Object.prototype.hasOwnProperty.call(revs, table);
            if (exists) {
              b.absent.delete(table);
              if (b.gen === gen0) b.present.add(table);
            } else if (b.gen === gen0 && !b.present.has(table)) {
              b.absent.set(table, { expiresAt: now() + TABLE_ABSENT_TTL_MS, asOfSeq, headers });
            }
            return { present: exists, asOfSeq, headers };
          })
          .finally(() => {
            if (b.inflight.get(table) === cur) b.inflight.delete(table);
          }),
      };
      flight = cur;
      b.inflight.set(table, cur);
    }
    const active = flight;
    let released = false;
    return awaitWithAbort(active.promise, signal, () => {
      if (released) return;
      released = true;
      active.waiters--;
      if (active.waiters <= 0) {
        if (b.inflight.get(table) === active) b.inflight.delete(table);
        active.ac.abort(signal.reason);
      }
    });
  };

  const stopStreams = (): void => {
    for (const ac of streamAcs) ac.abort();
    streamAcs.clear();
  };

  interface QuotaTopStoreState {
    nodes: Map<string, Record<string, unknown>>;
    latestSeq: number;
    latestHeadline: DirectQuotaTopHeadline | null;
    latestUpdatedAtMs: number;
    inflight: Promise<void> | null;
    trailing: boolean;
    followupTimer: ReturnType<typeof setTimeout> | null;
    staleTimer: ReturnType<typeof setTimeout> | null;
    gen: number;
  }
  const quotaTopByStore = new Map<string, QuotaTopStoreState>();
  const getQuotaTopState = (storeId: string): QuotaTopStoreState => {
    const sid = canonicalStoreId(storeId);
    let st = quotaTopByStore.get(sid);
    if (!st) {
      st = {
        nodes: new Map(),
        latestSeq: 0,
        latestHeadline: null,
        latestUpdatedAtMs: 0,
        inflight: null,
        trailing: false,
        followupTimer: null,
        staleTimer: null,
        gen: 0,
      };
      quotaTopByStore.set(sid, st);
    }
    return st;
  };
  const clearQuotaTopTimers = (st: QuotaTopStoreState): void => {
    if (st.followupTimer !== null) {
      clearTimeout(st.followupTimer);
      st.followupTimer = null;
    }
    if (st.staleTimer !== null) {
      clearTimeout(st.staleTimer);
      st.staleTimer = null;
    }
  };
  const clearAllQuotaTopState = (): void => {
    for (const st of quotaTopByStore.values()) {
      st.gen++;
      st.trailing = false;
      clearQuotaTopTimers(st);
    }
    quotaTopByStore.clear();
  };
  const dispatchQuotaTop = (u: DirectQuotaTopUpdate): void => {
    if (opts.onQuotaTop) {
      opts.onQuotaTop(u);
      return;
    }
    if (opts.chromeSummary) {
      const s = opts.sync?.peek();
      applyDirectQuotaTopToSignal(opts.chromeSummary, u, {
        activeStoreId: (s?.storeId ?? '').trim() || binding.activeStoreId,
        aborted: Boolean(opts.signal?.aborted),
        offline: s?.phase === 'offline',
        authPaused: s?.authRequired === true || s?.phase === 'paused_auth',
        binding,
        now,
      });
    }
  };
  const hasQuotaTopSink = Boolean(opts.onQuotaTop || opts.chromeSummary);
  const scheduleQuotaTopExpiry = (sid: string, st: QuotaTopStoreState): void => {
    if (st.staleTimer !== null) {
      clearTimeout(st.staleTimer);
      st.staleTimer = null;
    }
    const h = st.latestHeadline;
    if (!hasQuotaTopSink || closed || paused || authPaused || !h) return;
    if (h.health === 'stale' || h.health === 'unmetered' || h.ts_ms === undefined) return;
    const staleAfter = h.stale_after_ms ?? DEFAULT_QUOTA_TOP_STALE_AFTER_MS;
    const delayMs = Math.max(10, h.ts_ms + staleAfter - now() + 25);
    const gen0 = st.gen;
    st.staleTimer = setTimeout(() => {
      st.staleTimer = null;
      if (closed || paused || authPaused || opts.signal?.aborted || st.gen !== gen0) return;
      emitQuotaTopSnapshot(sid, st, st.latestSeq);
    }, Math.min(delayMs, 2_147_483_647));
  };
  const emitQuotaTopSnapshot = (sid: string, st: QuotaTopStoreState, seq: number): void => {
    if (!hasQuotaTopSink || closed || authPaused || opts.signal?.aborted) return;
    const next = selectNewestQuotaTopFromNodes([...st.nodes.values()], now());
    const nextSeq = Math.max(st.latestSeq, seq);
    st.latestSeq = nextSeq;
    st.latestHeadline = next.quotaTop;
    st.latestUpdatedAtMs = next.updatedAtMs;
    dispatchQuotaTop({
      storeId: sid,
      seq: nextSeq,
      quotaTop: next.quotaTop,
      updatedAtMs: next.updatedAtMs,
    });
    scheduleQuotaTopExpiry(sid, st);
  };
  const seedQuotaTop = (storeId: string, nodes: readonly unknown[], seq: number): void => {
    const sid = canonicalStoreId(storeId);
    const st = getQuotaTopState(sid);
    if (st.latestSeq > seq) return;
    st.nodes.clear();
    for (const item of nodes) {
      if (isObj(item) && typeof item['id'] === 'string' && item['deleted'] !== true) {
        st.nodes.set(item['id'], item);
      }
    }
    emitQuotaTopSnapshot(sid, st, seq);
  };
  const quotaTopHub = getQuotaTopHub(binding);
  const onQuotaTopHubSeed = (sid: string, nodes: readonly unknown[], seq: number): void => {
    if (!closed && !authPaused && !opts.signal?.aborted) seedQuotaTop(sid, nodes, seq);
  };
  if (hasQuotaTopSink) {
    quotaTopHub.listeners.add(onQuotaTopHubSeed);
    opts.signal?.addEventListener('abort', () => quotaTopHub.listeners.delete(onQuotaTopHubSeed), { once: true });
  }
  const refreshQuotaTop = (storeId: string, minSeq: number, scheduleFollowup: boolean): void => {
    if (!hasQuotaTopSink || closed || paused || authPaused || opts.signal?.aborted) return;
    const sid = canonicalStoreId(storeId);
    const st = getQuotaTopState(sid);
    if (minSeq > st.latestSeq) st.latestSeq = minSeq;
    if (st.inflight) {
      st.trailing = true;
      return;
    }
    const gen0 = st.gen;
    const prevUpdatedAt = st.latestUpdatedAtMs;
    const prevDigest = JSON.stringify(st.latestHeadline);
    let run!: Promise<void>;
    run = (async (): Promise<void> => {
      try {
        const { result, asOfSeq } = await directStoreRead<Record<string, unknown>>(
          client,
          binding,
          { Nodes: { tags: ['quota_top'], limit: 4 } },
          { storeId: sid, ...(opts.signal ? { signal: opts.signal } : {}) },
        );
        if (closed || authPaused || opts.signal?.aborted || st.gen !== gen0) return;
        const list = Array.isArray(result['Nodes']) ? result['Nodes'] : [];
        st.nodes.clear();
        for (const item of list) {
          if (isObj(item) && typeof item['id'] === 'string' && item['deleted'] !== true) {
            st.nodes.set(item['id'], item);
          }
        }
        emitQuotaTopSnapshot(sid, st, Math.max(st.latestSeq, asOfSeq));
        // Race guard: if `quota.updated` arrived before the `quota_top` PutNode committed,
        // schedule a single bounded follow-up read when neither `updated_at_ms` nor the
        // resolved headline changed.
        if (
          scheduleFollowup
          && st.latestUpdatedAtMs <= prevUpdatedAt
          && JSON.stringify(st.latestHeadline) === prevDigest
          && st.followupTimer === null
          && !closed
          && !paused
          && !authPaused
          && !opts.signal?.aborted
        ) {
          st.followupTimer = setTimeout(() => {
            st.followupTimer = null;
            if (!closed && !paused && !authPaused && !opts.signal?.aborted && st.gen === gen0) {
              refreshQuotaTop(sid, st.latestSeq, false);
            }
          }, QUOTA_TOP_REFRESH_FOLLOWUP_MS);
        }
      } catch (err) {
        if (isObj(err) && err['status'] === 401) tripAuth();
      } finally {
        if (st.inflight === run) st.inflight = null;
        if (st.trailing && !closed && !paused && !authPaused && !opts.signal?.aborted && st.gen === gen0) {
          st.trailing = false;
          refreshQuotaTop(sid, st.latestSeq, false);
        }
      }
    })();
    st.inflight = run;
  };

  let authProbeInflight = false;
  let authProbeGen = 0;
  const makeAuthErr = (): Error =>
    Object.assign(new Error('Authentication required'), {
      name: 'AuthRequiredError',
      status: 401,
      code: 'E_UNAUTHORIZED',
    });
  const latchAuthPaused = (notify: boolean): void => {
    if (closed) return;
    const first = !authPaused;
    authPaused = true;
    authProbeGen++;
    stopStreams();
    if (first) {
      opts.onConnectionState?.('auth_required');
      lastHandler?.({ kind: 'status', state: 'auth_required' });
    }
    if (notify) opts.onAuthRequired?.();
  };
  const tripAuth = (): void => latchAuthPaused(true);

  const connectSingleStore = (
    c: SyncCursor | undefined,
    sid: string,
    onEvent: (ev: InboundSyncEvent) => void,
    signal: AbortSignal,
  ): void => {
    const ac = new AbortController();
    streamAcs.add(ac);
    signal.addEventListener('abort', () => { ac.abort(); streamAcs.delete(ac); }, { once: true });
    const { storeBase } = resolveStoreEntry(binding, sid);
    const sp = new URLSearchParams();
    const hasSince = Boolean(c && c.sinceSeq > 0);
    let sawEvent = false;
    if (hasSince) sp.set('since_seq', String(c!.sinceSeq));
    if (c?.storeUid) sp.set('store_uid', c.storeUid);
    if (c?.schemaVersion) sp.set('schema_version', String(c.schemaVersion));
    const url = `${storeBase}${STORE_V1}/events${sp.size > 0 ? `?${sp}` : ''}`;
    const es = client.openSse(url, { signal: ac.signal });
    es.onopen = () => {
      if (closed || authPaused || ac.signal.aborted) return;
      clearAuthRebootstrapFlag();
      opts.onConnectionState?.('live');
      onEvent({ kind: 'status', state: 'live' });
    };
    es.onerror = () => {
      if (closed || paused || authPaused || ac.signal.aborted) return;
      opts.onConnectionState?.('reconnecting');
      onEvent({ kind: 'status', state: 'reconnecting' });
      if (authProbeInflight) return;
      authProbeInflight = true;
      const gen = authProbeGen;
      void (async () => {
        try {
          const r = await storeFetch(client, binding, sid, '/api/auth/status', {
            method: 'GET',
            cache: 'no-store',
            headers: { accept: 'application/json' },
            signal: ac.signal,
          });
          if (closed || ac.signal.aborted || gen !== authProbeGen) return;
          const unauth = await isUnauthenticatedStatusResponse(r);
          if (unauth && !closed && !ac.signal.aborted && gen === authProbeGen) tripAuth();
        } catch {
          // Transient network failure or abort during server restart: stay reconnecting.
        } finally {
          authProbeInflight = false;
        }
      })();
    };
    es.addEventListener('hello', (ev: Event) => {
      try {
        const p: unknown = JSON.parse((ev as MessageEvent<string>).data);
        if (isObj(p) && isSafeInt(p['head_seq'])) {
          const storeUid = asStr(p['store_uid']);
          const revEpoch = asTrim(p['rev_epoch']);
          const schemaVersion = isSafeInt(p['schema_version']) ? p['schema_version'] : 0;
          const tb = getTableBucket(sid);
          const resetPresent = Boolean(
            (tb.storeUid && storeUid && tb.storeUid !== storeUid)
            || (tb.revEpoch && revEpoch && tb.revEpoch !== revEpoch)
            || (tb.schemaVersion && schemaVersion && tb.schemaVersion !== schemaVersion),
          );
          if (storeUid) tb.storeUid = storeUid;
          if (revEpoch) tb.revEpoch = revEpoch;
          if (schemaVersion) tb.schemaVersion = schemaVersion;
          invalidateStoreTables(sid, resetPresent);
          if (hasQuotaTopSink) {
            const st = getQuotaTopState(sid);
            const headSeq = p['head_seq'];
            if (resetPresent) {
              st.gen++;
              st.nodes.clear();
              st.latestSeq = 0;
              st.latestHeadline = null;
              st.latestUpdatedAtMs = 0;
              quotaTopHub.gen++;
              quotaTopHub.seeds.delete(sid);
              quotaTopHub.inflight.delete(sid);
              refreshQuotaTop(sid, headSeq, false);
            } else if (st.latestSeq === 0) {
              const seed = quotaTopHub.seeds.get(sid);
              if (seed && seed.seq >= headSeq) {
                seedQuotaTop(sid, seed.nodes, seed.seq);
              } else {
                if (seed) seedQuotaTop(sid, seed.nodes, seed.seq);
                const pending = quotaTopHub.inflight.get(sid);
                if (pending) {
                  const gen0 = st.gen;
                  void pending.then(() => {
                    if (!closed && !paused && !authPaused && !opts.signal?.aborted && st.gen === gen0 && st.latestSeq < headSeq && !hasSince) {
                      refreshQuotaTop(sid, headSeq, false);
                    }
                  });
                } else if (!hasSince) {
                  // Warm resumes (`since_seq > 0`) replay post-cursor events (or emit `resync`)
                  // and receive their initial `quota_top` seed piggybacked on `fetchSettingsValuesDirect`.
                  refreshQuotaTop(sid, headSeq, false);
                }
              }
            } else if (hasSince && headSeq > st.latestSeq && c!.sinceSeq > st.latestSeq) {
              refreshQuotaTop(sid, headSeq, false);
            }
          }
          const floor = isSafeInt(p['events_floor_seq']) ? p['events_floor_seq'] : 0;
          // Without `since_seq` (or a prior `Last-Event-ID`), `/api/v1/events`
          // starts streaming at `head_seq` without replaying `1..head_seq`; lift
          // the effective floor so `createState` advances `lastSeq` from 0.
          onEvent({
            kind: 'hello',
            storeId: sid,
            headSeq: p['head_seq'],
            storeUid,
            schemaVersion,
            eventsFloorSeq: hasSince || sawEvent ? floor : Math.max(floor, p['head_seq']),
            ...(isSafeInt(p['max_gap']) && p['max_gap'] > 0 ? { maxGap: p['max_gap'] } : {}),
            ...(revEpoch ? { revEpoch } : {}),
          });
        }
      } catch { /* ignore */ }
    });
    es.addEventListener('resync', (ev: Event) => {
      try {
        const p: unknown = JSON.parse((ev as MessageEvent<string>).data);
        if (isObj(p)) {
          const storeUid = asStr(p['store_uid']);
          const revEpoch = asTrim(p['rev_epoch']);
          const schemaVersion = isSafeInt(p['schema_version']) ? p['schema_version'] : 0;
          const tb = getTableBucket(sid);
          const reason = (asTrim(p['reason']) || 'gap_exceeded') as ResyncReason;
          const resetPresent = reason === 'store_changed' || reason === 'schema_changed'
            || Boolean(
              (tb.storeUid && storeUid && tb.storeUid !== storeUid)
              || (tb.revEpoch && revEpoch && tb.revEpoch !== revEpoch)
              || (tb.schemaVersion && schemaVersion && tb.schemaVersion !== schemaVersion),
            );
          if (storeUid) tb.storeUid = storeUid;
          if (revEpoch) tb.revEpoch = revEpoch;
          if (schemaVersion) tb.schemaVersion = schemaVersion;
          invalidateStoreTables(sid, resetPresent);
          if (hasQuotaTopSink && (resetPresent || reason === 'gap_exceeded' || reason === 'cursor_ahead')) {
            const st = getQuotaTopState(sid);
            st.gen++;
            if (resetPresent) {
              st.nodes.clear();
              st.latestSeq = 0;
              st.latestHeadline = null;
              st.latestUpdatedAtMs = 0;
              quotaTopHub.gen++;
              quotaTopHub.seeds.delete(sid);
              quotaTopHub.inflight.delete(sid);
            }
            refreshQuotaTop(sid, isSafeInt(p['head_seq']) ? p['head_seq'] : 0, false);
          }
          onEvent({
            kind: 'resync',
            storeId: sid,
            reason,
            ...(isSafeInt(p['head_seq']) ? { headSeq: p['head_seq'] } : {}),
            storeUid,
            schemaVersion,
            eventsFloorSeq: isSafeInt(p['events_floor_seq']) ? p['events_floor_seq'] : 0,
            ...(revEpoch ? { revEpoch } : {}),
          });
        }
      } catch { /* ignore */ }
    });
    es.addEventListener('store_event', (ev: Event) => {
      try {
        const p: unknown = JSON.parse((ev as MessageEvent<string>).data);
        if (!isObj(p) || !isSafeInt(p['seq'])) return;
        sawEvent = true;
        const kind = asStr(p['kind']);
        const target = asStr(p['target']);
        const payload = isObj(p['payload']) ? p['payload'] : {};
        if (kind.startsWith('table.')) {
          const tbl = eventTableHint(target, payload);
          if (tbl) {
            const tb = getTableBucket(sid);
            tb.gen++;
            tb.absent.delete(tbl);
            tb.inflight.delete(tbl);
            if (kind === 'table.put' || kind === 'table.patch' || kind === 'table.ensure' || kind === 'table.registered') {
              tb.present.add(tbl);
            }
          } else {
            invalidateStoreTables(sid, false);
          }
        }
        const createdAt = typeof p['created_at'] === 'number' ? p['created_at'] : 0;
        const actor = asTrim(p['actor']);
        opts.onStoreEvent?.(sid, {
          seq: p['seq'],
          kind,
          ...(actor ? { actor } : {}),
          target,
          payload,
          created_at: createdAt,
        });
        const ops: SyncDeltaOp[] = [];
        if (kind === 'node.put') {
          const n = toNodeRecord(payload['node'] ?? payload);
          if (n) {
            ops.push({ kind: 'put_node', node: n });
            if (hasQuotaTopSink && (n.tags.includes('quota_top') || getQuotaTopState(sid).nodes.has(n.id))) {
              const st = getQuotaTopState(sid);
              if (n.tags.includes('quota_top') && n.deleted !== true) {
                st.nodes.set(n.id, n as unknown as Record<string, unknown>);
              } else {
                st.nodes.delete(n.id);
              }
              emitQuotaTopSnapshot(sid, st, p['seq']);
            }
          }
        } else if (kind === 'node.deleted') {
          const id = asStr(payload['id']) || target.replace(/^node:/, '');
          if (id) {
            ops.push({ kind: 'delete_node', id });
            if (hasQuotaTopSink) {
              const st = getQuotaTopState(sid);
              if (st.nodes.delete(id)) emitQuotaTopSnapshot(sid, st, p['seq']);
            }
          }
        } else if (kind.startsWith('node.tags_')) {
          const id = asStr(payload['id']) || target.replace(/^node:/, '');
          const ver = payload['version'];
          if (id && Array.isArray(payload['tags']) && isSafeInt(ver) && ver >= 0) {
            const nextTags = payload['tags'].filter((t): t is string => typeof t === 'string');
            ops.push({
              kind: 'set_tags',
              id,
              tags: nextTags,
              ...(Array.isArray(payload['delta']) ? { delta: payload['delta'].filter((t): t is string => typeof t === 'string') } : {}),
              version: ver,
              updated_at: createdAt,
            });
            if (hasQuotaTopSink && (nextTags.includes('quota_top') || getQuotaTopState(sid).nodes.has(id))) {
              refreshQuotaTop(sid, p['seq'], false);
            }
          }
        } else if (kind.startsWith('edge.') && isObj(payload)) {
          const src = asStr(payload['src']);
          const dst = asStr(payload['dst']) as Handle;
          const ek = asStr(payload['kind']);
          if (src && dst) {
            ops.push(kind === 'edge.put'
              ? { kind: 'put_edge', edge: { src, dst, kind: ek, created_at: createdAt } }
              : { kind: 'delete_edge', src, dst, edgeKind: ek });
          }
        } else {
          ops.push({ kind: 'emit_event', eventKind: kind, target, payload: payload as JsonObject });
          if (hasQuotaTopSink && kind === 'quota.updated') {
            refreshQuotaTop(sid, p['seq'], true);
          }
        }
        const echoed = asTrim(p['client_op_id']);
        onEvent({
          kind: 'delta',
          storeId: sid,
          txSeq: p['seq'],
          lastSeq: p['seq'],
          ops,
          ...(echoed ? { echoedOpIds: [echoed] } : {}),
        });
      } catch { /* ignore */ }
    });
  };

  const connectMany = (
    cursors: readonly SyncCursor[],
    onEvent: (ev: InboundSyncEvent) => void,
    signal: AbortSignal,
  ): void => {
    lastCursors = cursors;
    lastHandler = onEvent;
    if (closed || signal.aborted || paused || authPaused) return;
    stopStreams();
    if (cursors.length === 0) {
      connectSingleStore(undefined, binding.activeStoreId, onEvent, signal);
      return;
    }
    const seen = new Set<string>();
    for (const c of cursors) {
      const sid = c.storeId || binding.activeStoreId;
      if (seen.has(sid)) continue;
      seen.add(sid);
      connectSingleStore(c, sid, onEvent, signal);
    }
  };

  return {
    tabId,
    mode: 'direct',
    uiVersion: null,
    connect: (c, f, s) => connectMany([c], f, s),
    connectMany,
    subscribeTraces: () => () => {},
    seedQuotaTop,
    pause() { paused = true; stopStreams(); for (const st of quotaTopByStore.values()) clearQuotaTopTimers(st); },
    pauseAuth() {
      latchAuthPaused(false);
      quotaTopHub.gen++;
      quotaTopHub.seeds.clear();
      quotaTopHub.inflight.clear();
      clearAllQuotaTopState();
    },
    reopen() {
      paused = false;
      if (!authPaused && !closed && lastHandler) connectMany(lastCursors, lastHandler, opts.signal ?? new AbortController().signal);
    },
    resumeAuth() {
      authPaused = false;
      authProbeGen++;
      if (!paused && !closed && lastHandler) connectMany(lastCursors, lastHandler, opts.signal ?? new AbortController().signal);
    },
    close() { closed = true; authProbeGen++; stopStreams(); tableBuckets.clear(); quotaTopHub.listeners.delete(onQuotaTopHubSeed); clearAllQuotaTopState(); },
    async read<Q extends TransportReadQuery>(storeId: string, query: Q, signal: AbortSignal): Promise<ReadResultFor<Q>> {
      if (authPaused) throw makeAuthErr();
      try {
        if (query.kind === 'table' || query.kind === 'table_get') {
          const probed = await probeTablePresence(storeId, query.table, signal);
          if (!probed.present) {
            const empty = query.kind === 'table' ? { TableRows: [] } : { TableRow: null };
            return decodeTransportRead(query, empty, probed.asOfSeq, probed.headers) as ReadResultFor<Q>;
          }
        } else if (query.kind === 'snapshot') {
          const subTables = new Set<string>();
          const collectTables = (sub: TransportReadQuery): void => {
            if (sub.kind === 'table' || sub.kind === 'table_get') subTables.add(sub.table);
            else if (sub.kind === 'snapshot') sub.reads.forEach(collectTables);
          };
          query.reads.forEach(collectTables);
          if (subTables.size > 0) {
            const tblList = [...subTables];
            const probeResults = await Promise.all(tblList.map((tbl) => probeTablePresence(storeId, tbl, signal)));
            const absent = new Set<string>();
            let probeSeq = 0;
            let probeHdrs = new Headers();
            tblList.forEach((tbl, i) => {
              const p = probeResults[i]!;
              if (!p.present) absent.add(tbl);
              if (p.asOfSeq > probeSeq) probeSeq = p.asOfSeq;
              if (p.headers.get('x-imp-store-uid')) probeHdrs = p.headers;
            });
            if (absent.size > 0) {
              const pruneRead = (sub: TransportReadQuery): TransportReadQuery | null => {
                if ((sub.kind === 'table' || sub.kind === 'table_get') && absent.has(sub.table)) return null;
                if (sub.kind !== 'snapshot') return sub;
                const kept = sub.reads.map(pruneRead).filter((r): r is TransportReadQuery => r !== null);
                return kept.length ? { kind: 'snapshot', reads: kept } : null;
              };
              const synthRead = (sub: TransportReadQuery, raw: unknown, seq: number): unknown => {
                if (sub.kind === 'table') return absent.has(sub.table) ? { TableRows: [] } : raw;
                if (sub.kind === 'table_get') return absent.has(sub.table) ? { TableRow: null } : raw;
                if (sub.kind !== 'snapshot') return raw;
                const rawSnap = isObj(raw) && isObj(raw['Snapshot']) ? raw['Snapshot'] : {};
                const liveResults = Array.isArray(rawSnap['results']) ? rawSnap['results'] : [];
                const snapSeq = isSafeInt(rawSnap['seq']) ? rawSnap['seq'] : seq;
                let j = 0;
                const results = sub.reads.map((child) =>
                  pruneRead(child) === null ? synthRead(child, undefined, snapSeq) : synthRead(child, liveResults[j++], snapSeq),
                );
                return { Snapshot: { ...rawSnap, seq: snapSeq, results } };
              };
              const pruned = pruneRead(query);
              if (!pruned) {
                return decodeTransportRead(query, synthRead(query, undefined, probeSeq), probeSeq, probeHdrs) as ReadResultFor<Q>;
              }
              const { result, asOfSeq, headers } = await directStoreRead<Record<string, unknown>>(
                client,
                binding,
                encodeTransportRead(pruned),
                {
                  storeId,
                  signal,
                  ...(queryNeedsNodeBodyBudget(pruned) ? { max_body_bytes: TRANSPORT_NODE_MAX_BODY_BYTES } : {}),
                },
              );
              return decodeTransportRead(query, synthRead(query, result, asOfSeq), asOfSeq, headers) as ReadResultFor<Q>;
            }
          }
        }
        const encoded = encodeTransportRead(query);
        const { result, asOfSeq, headers } = await directStoreRead(client, binding, encoded, {
          storeId,
          signal,
          ...(queryNeedsNodeBodyBudget(query) ? { max_body_bytes: TRANSPORT_NODE_MAX_BODY_BYTES } : {}),
        });
        return decodeTransportRead(query, result, asOfSeq, headers) as ReadResultFor<Q>;
      } catch (err) {
        if (isObj(err) && err['status'] === 401) {
          tripAuth();
        } else if (
          (query.kind === 'table' || query.kind === 'table_get')
          && isObj(err)
          && err['status'] === 400
          && /not registered/i.test(asStr(err['message']))
        ) {
          invalidateStoreTables(storeId, true, query.table.trim());
        }
        throw err;
      }
    },
    async commit(req: TransportCommitRequest, signal: AbortSignal): Promise<TransportCommitResult> {
      if (authPaused) {
        return { ok: false, kind: 'auth_required', message: 'Authentication required', sent: false };
      }
      const res = await directStoreCommit(client, binding, {
        storeId: req.storeId,
        clientOpId: req.clientOpId,
        preconditions: req.preconditions.map(wirePreToRust),
        ops: req.ops.map(wireOpToRust),
        signal,
      });
      if (res.ok) {
        const newVersions: Record<EntityKey, number> = {};
        const nodeIds: string[] = [];
        for (const n of res.nodes ?? []) {
          const nr = toNodeRecord(n);
          if (nr) {
            nodeIds.push(nr.id);
            newVersions[`node:${nr.id}`] = nr.version;
          }
        }
        return {
          ok: true,
          headSeq: res.headSeq ?? 0,
          ...(nodeIds.length ? { nodeIds } : {}),
          ...(Object.keys(newVersions).length ? { newVersions } : {}),
          ...(res.deduped ? { deduplicated: true } : {}),
        };
      }
      if (res.kind === 'auth_required') tripAuth();
      return {
        ok: false,
        kind: res.kind ?? 'backend',
        message: res.message ?? 'Commit failed',
        sent: res.status !== 0 || res.kind === 'network',
        ...(res.code ? { code: res.code } : {}),
        ...(res.pending ? { pending: true } : {}),
        ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
        ...(res.serverRecord !== undefined ? { serverRecord: res.serverRecord } : {}),
        ...(res.serverVersion !== undefined ? { serverVersion: res.serverVersion } : {}),
        ...(res.seq !== undefined ? { seq: res.seq } : {}),
      };
    },
    async probeOp(storeId: string, clientOpId: string, signal: AbortSignal): Promise<OpProbeResult> {
      if (authPaused) throw makeAuthErr();
      if (!isValidClientOpId(clientOpId)) throw new Error('Invalid client_op_id');
      const resp = await storeFetch(client, binding, storeId, `${STORE_V1}/ops/${encodeURIComponent(clientOpId)}`, {
        method: 'GET',
        cache: 'no-store',
        headers: { accept: 'application/json' },
        signal,
      });
      if (resp.status === 401) { tripAuth(); throw makeAuthErr(); }
      if (resp.status === 404) return { status: 'not_found', committed: false };
      const body: unknown = await resp.json().catch(() => null);
      const rec = isObj(body) && isObj(body['record']) ? body['record'] : {};
      const st = asTrim(rec['status']);
      const outcome = rec['outcome'];
      const bootId = asTrim(rec['boot_id']);
      const code = asTrim(rec['code']);
      if (st === 'committed') {
        return {
          status: 'committed',
          committed: true,
          ...(isSafeInt(rec['seq']) ? { headSeq: rec['seq'] } : {}),
          ...(outcome !== undefined ? { outcome: outcome as JsonObject } : {}),
          ...(bootId ? { bootId } : {}),
          ...(code ? { code } : {}),
        };
      }
      if (st === 'rejected') {
        return {
          status: 'rejected',
          committed: false,
          ...(asTrim(rec['error']) ? { error: asTrim(rec['error']) } : {}),
          ...(outcome !== undefined ? { outcome: outcome as JsonObject } : {}),
          ...(bootId ? { bootId } : {}),
          ...(code ? { code } : {}),
        };
      }
      if (st === 'pending') return { status: 'pending', committed: false, ...(outcome !== undefined ? { outcome: outcome as JsonObject } : {}), ...(bootId ? { bootId } : {}) };
      return { status: 'unknown', committed: false, ...(outcome !== undefined ? { outcome: outcome as JsonObject } : {}), ...(bootId ? { bootId } : {}) };
    },
  };
}

// ── Workbench Domain Direct-Store Helpers ───────────────────────────────────────

export async function fetchBootstrapDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts?: { readonly includeMessages?: boolean; readonly storeId?: string; readonly signal?: AbortSignal; readonly now?: () => number },
): Promise<{
  readonly lastSeq?: number;
  readonly nodesAgents: readonly unknown[];
  readonly nodesMessages: readonly unknown[];
  readonly uiConstructions: readonly unknown[];
  readonly quotaTop?: DirectQuotaTopHeadline | null;
  readonly quotaTopUpdatedAtMs?: number;
  readonly quotaTopNodes?: readonly unknown[];
}> {
  const includeMessages = opts?.includeMessages !== false;
  const reads: unknown[] = [{ Nodes: { tags: ['actor', 'agent'], limit: 200 } }];
  if (includeMessages) reads.push({ Nodes: { tags: ['message'], limit: 200 } });
  const cIdx = reads.length;
  reads.push({ Nodes: { tags: ['ui_construction'], limit: 64 } });
  const qIdx = reads.length;
  reads.push({ Nodes: { tags: ['quota_top'], limit: 4 } });
  const readPromise = directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Snapshot: { reads } },
    { ...(opts?.storeId ? { storeId: opts.storeId } : {}), ...(opts?.signal ? { signal: opts.signal } : {}) },
  );
  trackQuotaTopSnapshot(binding, opts?.storeId, readPromise, qIdx);
  const { result, asOfSeq } = await readPromise;
  const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
  const results = Array.isArray(snap['results']) ? snap['results'] : [];
  const r0 = isObj(results[0]) && Array.isArray(results[0]['Nodes']) ? results[0]['Nodes'] : [];
  const r1 = includeMessages && isObj(results[1]) && Array.isArray(results[1]['Nodes']) ? results[1]['Nodes'] : [];
  const rc = isObj(results[cIdx]) && Array.isArray(results[cIdx]['Nodes']) ? results[cIdx]['Nodes'] : [];
  const rq = isObj(results[qIdx]) && Array.isArray(results[qIdx]['Nodes']) ? results[qIdx]['Nodes'] : [];
  const { quotaTop, updatedAtMs } = selectNewestQuotaTopFromNodes(rq, (opts?.now ?? Date.now)());
  const snapSeq = isSafeInt(snap['seq']) ? snap['seq'] : asOfSeq;
  return {
    ...(snapSeq > 0 ? { lastSeq: snapSeq } : {}),
    nodesAgents: r0,
    nodesMessages: r1,
    uiConstructions: rc,
    quotaTop,
    quotaTopUpdatedAtMs: updatedAtMs,
    quotaTopNodes: rq,
  };
}

export async function fetchOlderMessagesDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  req: {
    readonly channel?: string;
    readonly threadRootId?: string;
    readonly cursor: { readonly beforeTs: number; readonly beforeId: string } | null;
    readonly limit?: number;
    readonly storeId?: string;
    readonly signal?: AbortSignal;
  },
): Promise<{ readonly root?: unknown; readonly items: readonly unknown[]; readonly hasMore: boolean; readonly nextCursor: { readonly beforeTs: number; readonly beforeId: string } | null }> {
  const limit = Math.max(1, Math.min(100, Math.trunc(req.limit ?? 75)));
  const callOpts = { ...(req.storeId ? { storeId: req.storeId } : {}), ...(req.signal ? { signal: req.signal } : {}) };
  if (req.threadRootId) {
    const [rootRes, treeRes] = await Promise.all([
      directStoreRead<Record<string, unknown>>(client, binding, { Node: { id: req.threadRootId } }, callOpts),
      directStoreQuery<Record<string, unknown>>(
        client,
        binding,
        {
          op: 'incoming_tree',
          query: {
            root_id: req.threadRootId,
            edge_kinds: ['replies_to'],
            limit,
            ...(req.cursor ? { before_ts: req.cursor.beforeTs, before_id: req.cursor.beforeId } : {}),
          },
        },
        callOpts,
      ),
    ]);
    const rootNode = isObj(rootRes.result) ? rootRes.result['Node'] : undefined;
    const rawItems = Array.isArray(treeRes.result?.['items']) ? treeRes.result['items'] : [];
    const items = rawItems.map((it) => (isObj(it) && 'node' in it ? it['node'] : it));
    const bts = treeRes.result?.['next_before_ts'];
    const bid = typeof treeRes.result?.['next_before_id'] === 'string' ? treeRes.result['next_before_id'] : '';
    const nextCursor = typeof bts === 'number' && Number.isFinite(bts) && bid
      ? { beforeTs: Math.trunc(bts), beforeId: bid }
      : null;
    return {
      ...(rootNode ? { root: rootNode } : {}),
      items,
      hasMore: treeRes.result?.['has_more'] === true && nextCursor !== null,
      nextCursor,
    };
  }
  const ch = (req.channel?.trim() || 'main');
  const qRes = await directStoreQuery<Record<string, unknown>>(
    client,
    binding,
    {
      op: 'tagged_page',
      query: {
        tag: 'message',
        require_tags: [`channel:${ch}`],
        limit,
        ...(req.cursor ? { before_ts: req.cursor.beforeTs, before_id: req.cursor.beforeId } : {}),
      },
    },
    callOpts,
  );
  const rawItems = Array.isArray(qRes.result?.['items']) ? qRes.result['items'] : [];
  const items = rawItems.map((it) => (isObj(it) && 'node' in it ? it['node'] : it));
  const bts = qRes.result?.['next_before_ts'];
  const bid = typeof qRes.result?.['next_before_id'] === 'string' ? qRes.result['next_before_id'] : '';
  const nextCursor = typeof bts === 'number' && Number.isFinite(bts) && bid
    ? { beforeTs: Math.trunc(bts), beforeId: bid }
    : null;
  return {
    items,
    hasMore: qRes.result?.['exhausted'] === false && nextCursor !== null,
    nextCursor,
  };
}

const toNodeHandle = (id: string): string => (/^(human|agent|role|node):/.test(id) ? id : `node:${id}`);

export async function commitReplyDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  input: {
    readonly clientOpId: string;
    readonly target: { readonly kind: string; readonly threadId?: string | null; readonly taskId?: string };
    readonly body: string;
    readonly mentions: readonly string[];
    readonly attachments: readonly { readonly blobId: string; readonly name: string; readonly mime: string }[];
    readonly channel?: string;
    readonly sourceView?: string;
    readonly storeId?: string;
    readonly storeUid?: string;
  },
  signal?: AbortSignal,
): Promise<{ readonly ok: true; readonly messageId: string; readonly seq?: number; readonly deduped?: boolean } | { readonly ok: false; readonly retryable: boolean; readonly status: number; readonly message: string; readonly code?: string; readonly retryAfterMs?: number }> {
  const ch = (input.channel ?? 'main').trim() || 'main';
  const msgId = `msg:${input.clientOpId}`;
  const { renderBase } = resolveStoreEntry(binding, input.storeId);
  const attLines = input.attachments.map((a) => {
    const url = `${renderBase}${STORE_V1}/blobs/${encodeURIComponent(a.blobId)}`;
    const mime = a.mime.split(';')[0]?.trim().toLowerCase() ?? '';
    return /^image\/(png|jpeg|webp|gif)$/.test(mime) ? `[![${a.name}](${url})](${url})` : `[${a.name}](${url})`;
  });
  const textBody = [input.body, ...attLines].filter((s) => s.length > 0).join('\n\n');
  const tags = ['message', `channel:${ch}`];
  const nodeBody: Record<string, unknown> = {
    body: textBody,
    channel: ch,
    to: [...input.mentions],
    client_op_id: input.clientOpId,
    ...(input.sourceView ? { source_view: input.sourceView } : {}),
  };
  const ops: unknown[] = [{ PutNode: { id: msgId, tags, body: nodeBody } }];
  if (input.target.kind === 'thread' && input.target.threadId) {
    nodeBody['thread_id'] = input.target.threadId;
    ops.push({ PutEdge: { src: msgId, dst: toNodeHandle(input.target.threadId), kind: 'replies_to' } });
  } else if (input.target.kind === 'task' && input.target.taskId) {
    nodeBody['node_id'] = input.target.taskId;
    if (input.target.threadId) nodeBody['thread_id'] = input.target.threadId;
    ops.push({ PutEdge: { src: msgId, dst: toNodeHandle(input.target.threadId || input.target.taskId), kind: 'replies_to' } });
  }
  const res = await directStoreCommit(client, binding, {
    preconditions: [{ NodeVersion: { id: msgId, expected: 0 } }],
    ops,
    clientOpId: input.clientOpId,
    ...(input.storeId ? { storeId: input.storeId } : {}),
    ...(input.storeUid ? { storeUid: input.storeUid } : {}),
    ...(signal ? { signal } : {}),
  });
  if (res.ok) {
    return {
      ok: true,
      messageId: msgId,
      ...(res.headSeq !== undefined ? { seq: res.headSeq } : {}),
      ...(res.deduped ? { deduped: true } : {}),
    };
  }
  return {
    ok: false,
    retryable: Boolean(res.retryable),
    status: res.status,
    message: res.message ?? 'Reply failed',
    ...(res.code ? { code: res.code } : {}),
    ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
  };
}

export async function uploadBlobDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  data: BodyInit,
  opts?: { readonly contentType?: string; readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<{ readonly id: string; readonly sha256: string; readonly mime_type: string; readonly size_bytes: number }> {
  const resp = await storeFetch(client, binding, opts?.storeId, `${STORE_V1}/blobs`, {
    method: 'POST',
    headers: { 'content-type': opts?.contentType ?? 'application/octet-stream' },
    body: data,
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  const body: unknown = await resp.json().catch(() => null);
  const obj = isObj(body) ? body : {};
  const sha = asTrim(obj['sha256']) || asTrim(obj['id']);
  if (!resp.ok || !sha) {
    const retryAfterMs = parseRetryAfterMs(resp.headers.get('retry-after'));
    throw Object.assign(new Error(asTrim(obj['error']) || `Blob upload failed (${resp.status})`), {
      status: resp.status,
      ...(retryAfterMs !== undefined ? { retryAfterMs } : {}),
    });
  }
  return {
    id: asTrim(obj['id']) || sha,
    sha256: sha,
    mime_type: asTrim(obj['mime_type']) || opts?.contentType || 'application/octet-stream',
    size_bytes: isSafeInt(obj['size_bytes']) ? obj['size_bytes'] : 0,
  };
}

const canonicalFeedbackImageMime = (raw: string): 'image/png' | 'image/jpeg' | 'image/webp' | 'image/gif' => {
  const essence = raw.split(';')[0]?.trim().toLowerCase() ?? '';
  if (essence === 'image/jpeg' || essence === 'image/jpg') return 'image/jpeg';
  if (essence === 'image/webp') return 'image/webp';
  if (essence === 'image/gif') return 'image/gif';
  return 'image/png';
};

const sanitizeFeedbackFilename = (raw: string | undefined, idx: number, mime: string): string => {
  const trimmed = asTrim(raw);
  if (trimmed && SAFE_IMAGE_FILENAME_RE.test(trimmed) && SAFE_IMAGE_EXT_RE.test(trimmed)) {
    return trimmed;
  }
  const ext = mime === 'image/jpeg' ? 'jpg' : mime === 'image/webp' ? 'webp' : mime === 'image/gif' ? 'gif' : 'png';
  const base = trimmed.split(/[/\\]/).pop()?.split('.')[0] ?? '';
  const cleaned = base.slice(0, 32).replace(/[^A-Za-z0-9_-]/g, '_').replace(/^_+|_+$/g, '');
  const stem = cleaned || 'screenshot';
  return `${stem}-${String(idx + 1).padStart(2, '0')}.${ext}`;
};

const formatDirectFeedbackText = (title: string, body: string, context: Record<string, unknown>): string => {
  let out = `**Feedback: ${title}**`;
  const bt = body.trim();
  if (bt) out += `\n\n${bt}`;
  const parts: string[] = [];
  const str = (m: Record<string, unknown>, k: string): string => asStr(m[k]);
  const pane = isObj(context['pane']) ? context['pane'] : null;
  if (pane) {
    const pid = str(pane, 'pane_id') || str(pane, 'id');
    if (pid) parts.push(`pane=${pid}`);
    if (str(pane, 'widget')) parts.push(`widget=${str(pane, 'widget')}`);
    if (str(pane, 'title')) parts.push(`pane_title=${str(pane, 'title')}`);
    if (str(pane, 'plugin_id')) parts.push(`plugin=${str(pane, 'plugin_id')}`);
  }
  if (str(context, 'url')) parts.push(`url=${str(context, 'url')}`);
  if (str(context, 'store_id')) parts.push(`store=${str(context, 'store_id')}`);
  const win = str(context, 'window') || (pane ? str(pane, 'window') || str(pane, 'window_id') : '');
  if (win) parts.push(`window=${win}`);
  if (str(context, 'viewport')) {
    parts.push(`viewport=${str(context, 'viewport')}`);
  } else if (isObj(context['viewport'])) {
    const vp = context['viewport'];
    if (typeof vp['width'] === 'number' && Number.isFinite(vp['width']) && typeof vp['height'] === 'number' && Number.isFinite(vp['height'])) {
      parts.push(`viewport=${Math.trunc(vp['width'])}x${Math.trunc(vp['height'])}`);
    }
  }
  if (str(context, 'thread_id')) parts.push(`thread=${str(context, 'thread_id')}`);
  if (Array.isArray(context['errors']) && context['errors'].length > 0) {
    parts.push(`console_errors=${context['errors'].length}`);
  }
  if (parts.length > 0) out += `\n\n_Context:_ ${parts.join(' · ')}`;
  return out;
};

const readBootFeedbackChannel = (): string | undefined => {
  const g = globalThis as Record<string, unknown>;
  const boot = g['__impBootPlugins'];
  if (isObj(boot)) {
    const ch = normalizeFeedbackChannel(boot['feedback_channel'] ?? boot['feedbackChannel']);
    if (ch) return ch;
  }
  if (typeof document !== 'undefined') {
    const el = document.getElementById?.('imp-mvp-plugins');
    if (el && el.tagName === 'SCRIPT') {
      const raw = el.textContent?.trim() ?? '';
      if (raw) {
        try {
          const parsed: unknown = JSON.parse(raw);
          if (isObj(parsed)) {
            const ch = normalizeFeedbackChannel(parsed['feedback_channel'] ?? parsed['feedbackChannel']);
            if (ch) return ch;
          }
        } catch { /* ignore */ }
      }
    }
  }
  return undefined;
};

const extractPolicyFeedbackChannel = (body: Record<string, unknown>): string | undefined => {
  const direct = normalizeFeedbackChannel(body['ui.feedback.channel'] ?? body['feedback_channel']);
  if (direct) return direct;
  const ui = isObj(body['ui']) ? body['ui'] : null;
  const fb = ui && isObj(ui['feedback']) ? ui['feedback'] : null;
  return fb ? normalizeFeedbackChannel(fb['channel']) : undefined;
};

const resolveFeedbackChannelDirect = async (
  client: ImpClient,
  binding: DirectStoreBinding,
  explicitChannel: string | undefined,
  storeId: string | undefined,
  signal: AbortSignal | undefined,
): Promise<string> => {
  const immediate =
    normalizeFeedbackChannel(explicitChannel)
    ?? readBootFeedbackChannel()
    ?? normalizeFeedbackChannel(binding.feedbackChannel)
    ?? normalizeFeedbackChannel(binding.config.feedbackChannel);
  if (immediate) return immediate;
  try {
    const { result } = await directStoreRead<Record<string, unknown>>(
      client,
      binding,
      { Node: { id: 'policy:store.settings' } },
      { max_body_bytes: TRANSPORT_NODE_MAX_BODY_BYTES, ...(storeId ? { storeId } : {}), ...(signal ? { signal } : {}) },
    );
    const node = isObj(result) && isObj(result['Node']) ? result['Node'] : null;
    if (node && node['deleted'] !== true && isObj(node['body'])) {
      const fromPolicy = extractPolicyFeedbackChannel(node['body']);
      if (fromPolicy) return fromPolicy;
    }
  } catch (err) {
    if (signal?.aborted || (err instanceof Error && err.name === 'AbortError')) throw err;
  }
  return 'main';
};

const memoFeedbackTimestampMs = (memoKey: string): number => {
  const hit = feedbackOpCreatedMs.get(memoKey);
  if (hit !== undefined) return hit;
  const ts = Date.now();
  feedbackOpCreatedMs.set(memoKey, ts);
  while (feedbackOpCreatedMs.size > FEEDBACK_OP_MEMO_MAX) {
    const oldest = feedbackOpCreatedMs.keys().next().value as string | undefined;
    if (oldest === undefined) break;
    feedbackOpCreatedMs.delete(oldest);
  }
  return ts;
};

export interface DirectFeedbackAttachment {
  readonly blob_id: string;
  readonly sha256: string;
  readonly filename: string;
  readonly mime_type: string;
  readonly size_bytes: number;
  readonly url: string;
  readonly width?: number;
  readonly height?: number;
}

export async function submitFeedbackDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  req: {
    readonly title: string;
    readonly body: string;
    readonly images: readonly { readonly name?: string; readonly data_url?: string; readonly dataUrl?: string; readonly width?: number; readonly height?: number }[];
    readonly clientOpId: string;
    readonly context: unknown;
    readonly channel?: string;
  },
  storeId?: string,
  signal?: AbortSignal,
): Promise<{ readonly ok: true; readonly id: string; readonly seq?: number; readonly deduped?: boolean } | { readonly ok: false; readonly retryable: boolean; readonly status: number; readonly message: string; readonly code?: string; readonly retryAfterMs?: number }> {
  const { entry, renderBase } = resolveStoreEntry(binding, storeId);
  const uploaded: DirectFeedbackAttachment[] = [];
  const seenBlobs = new Set<string>();
  for (const img of req.images) {
    const rawUrl = img.data_url ?? img.dataUrl ?? '';
    const m = /^data:([^;]+);base64,([\s\S]+)$/.exec(rawUrl.trim());
    if (!m) continue;
    const declaredMime = m[1]!;
    const b64 = m[2]!.replace(/\s+/g, '');
    const binStr = typeof atob === 'function' ? atob(b64) : '';
    const bytes = new Uint8Array(binStr.length);
    for (let i = 0; i < binStr.length; i++) bytes[i] = binStr.charCodeAt(i);
    const meta = await uploadBlobDirect(client, binding, bytes, {
      contentType: declaredMime,
      ...(storeId ? { storeId } : {}),
      ...(signal ? { signal } : {}),
    });
    const rawBlobId = (meta.sha256 || meta.id).trim();
    if (!BLOB_SHA256_RE.test(rawBlobId)) {
      throw Object.assign(new Error(`Invalid blob_id returned by store: ${rawBlobId}`), {
        status: 502,
        code: 'E_INVALID_BLOB_ID',
      });
    }
    const blobId = rawBlobId.toLowerCase();
    if (seenBlobs.has(blobId)) continue;
    seenBlobs.add(blobId);
    const mimeType = canonicalFeedbackImageMime(meta.mime_type || declaredMime);
    const filename = sanitizeFeedbackFilename(img.name, uploaded.length, mimeType);
    const sizeBytes = meta.size_bytes > 0 ? meta.size_bytes : bytes.byteLength;
    const width = typeof img.width === 'number' && Number.isFinite(img.width) && img.width > 0 ? Math.trunc(img.width) : undefined;
    const height = typeof img.height === 'number' && Number.isFinite(img.height) && img.height > 0 ? Math.trunc(img.height) : undefined;
    uploaded.push({
      blob_id: blobId,
      sha256: blobId,
      filename,
      mime_type: mimeType,
      size_bytes: sizeBytes,
      url: `${renderBase}${STORE_V1}/blobs/${blobId}`,
      ...(width !== undefined ? { width } : {}),
      ...(height !== undefined ? { height } : {}),
    });
  }
  const channel = await resolveFeedbackChannelDirect(client, binding, req.channel, storeId, signal);
  const title = req.title.trim();
  const body = req.body.trim();
  const context: Record<string, unknown> = isObj(req.context) ? req.context : {};
  const text = formatDirectFeedbackText(title, body, context);
  const nowMs = memoFeedbackTimestampMs(`${entry.id}\0${req.clientOpId}`);
  const fbId = `fb:${req.clientOpId}`;
  const tags: string[] = [
    'message',
    'feedback',
    'status:open',
    ...(uploaded.length > 0 ? ['has-attachments'] : []),
    `channel:${channel}`,
  ];
  const ops: unknown[] = [
    {
      PutNode: {
        id: fbId,
        tags,
        body: {
          title,
          body,
          text,
          status: 'open',
          channel,
          created_at: nowMs,
          created_ms: nowMs,
          updated_ms: nowMs,
          client_op_id: req.clientOpId,
          context,
          attachments: uploaded,
        },
      },
    },
  ];
  for (const att of uploaded) {
    ops.push({ PutEdge: { src: fbId, dst: toNodeHandle(`blob:${att.sha256}`), kind: 'relates_to' } });
  }
  ops.push({
    EmitEvent: {
      kind: 'message',
      target: fbId,
      payload: {
        tags,
        message_id: fbId,
        body: text,
        channel,
      },
    },
  });
  const res = await directStoreCommit(client, binding, {
    preconditions: [{ NodeVersion: { id: fbId, expected: 0 } }],
    ops,
    clientOpId: req.clientOpId,
    ...(storeId ? { storeId } : {}),
    ...(signal ? { signal } : {}),
  });
  if (res.ok) {
    return {
      ok: true,
      id: fbId,
      ...(res.headSeq !== undefined ? { seq: res.headSeq } : {}),
      ...(res.deduped ? { deduped: true } : {}),
    };
  }
  return {
    ok: false,
    retryable: Boolean(res.retryable),
    status: res.status,
    message: res.message ?? 'Feedback failed',
    ...(res.code ? { code: res.code } : {}),
    ...(res.retryAfterMs !== undefined ? { retryAfterMs: res.retryAfterMs } : {}),
  };
}

export async function fetchPendingApprovalsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId: string,
  signal: AbortSignal,
): Promise<{ readonly ok: boolean; readonly status: number; readonly items: readonly Record<string, unknown>[] }> {
  try {
    const { result } = await directStoreRead<Record<string, unknown>>(
      client,
      binding,
      { Nodes: { tags: ['inbox', 'status:pending'], limit: 50 } },
      { storeId, signal },
    );
    const rawNodes = Array.isArray(result['Nodes']) ? result['Nodes'] : [];
    const items: Record<string, unknown>[] = [];
    for (const n of rawNodes) {
      if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
      const body = n['body'];
      const kind = asTrim(body['inbox_kind']) || asTrim(body['kind']);
      if (kind !== 'tool_access_request') continue;
      items.push({
        ...body,
        id: asTrim(n['id']),
        node_version: isSafeInt(n['version']) ? n['version'] : 0,
        status: 'pending',
        updated_ms: typeof n['updated_at'] === 'number' ? n['updated_at'] : 0,
      });
    }
    return { ok: true, status: 200, items };
  } catch (err) {
    const status = isObj(err) && typeof err['status'] === 'number' ? err['status'] : 0;
    return { ok: false, status, items: [] };
  }
}

export async function respondApprovalDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  input: {
    readonly id: string;
    readonly decision: string;
    readonly amendedTarget?: string;
    readonly ttlSecs?: number;
    readonly nodeVersion?: number;
    readonly storeId?: string;
    readonly clientOpId?: string;
    readonly signal?: AbortSignal;
  },
): Promise<DirectCommitOutcome> {
  const patch: Record<string, unknown> = {
    status: 'resolved',
    decision: input.decision,
    ...(input.decision === 'amend' && input.amendedTarget !== undefined ? { amended_target: input.amendedTarget } : {}),
    ...(typeof input.ttlSecs === 'number' && Number.isFinite(input.ttlSecs) && input.ttlSecs >= 0
      ? { ttl_secs: Math.floor(input.ttlSecs) }
      : {}),
  };
  const preconditions: unknown[] =
    typeof input.nodeVersion === 'number' && input.nodeVersion > 0
      ? [{ NodeVersion: { id: input.id, expected: input.nodeVersion } }]
      : [];
  return directStoreCommit(client, binding, {
    preconditions,
    ops: [
      { PatchNode: { id: input.id, patch } },
      { RemoveTags: { id: input.id, tags: ['status:pending'] } },
      { AddTags: { id: input.id, tags: ['status:resolved'] } },
    ],
    ...(input.clientOpId ? { clientOpId: input.clientOpId } : {}),
    ...(input.storeId ? { storeId: input.storeId } : {}),
    ...(input.signal ? { signal: input.signal } : {}),
  });
}

export async function fetchUiConstructionsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<readonly unknown[]> {
  const { result } = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Nodes: { tags: ['ui_construction'], limit: 64 } },
    opts,
  );
  return Array.isArray(result['Nodes']) ? result['Nodes'] : [];
}

const USER_PREFS_PRINCIPAL_RE = /^human:[a-z0-9][a-z0-9._-]{0,63}$/;
const USER_PREFS_NODE_ID_RE = /^state:(human:[a-z0-9][a-z0-9._-]{0,63}):ui\.prefs$/;
const USER_PREFS_TAGS = ['state', 'visibility:self'] as const;
const USER_PREFS_SCAN_LIMIT = 64;
const USER_PREFS_MAX_BODY_BYTES = 64 * 1024;
const NAV_RAIL_SETTING_PATH = 'ui.nav_rail';
const NAV_RAIL_SYNC_MAX_CAS_RETRIES = 2;

/** Normalized `nav_rail` preference stored inside `state:human:<id>:ui.prefs`. */
export interface UserNavRailPref {
  readonly collapsed?: boolean;
  readonly order?: readonly string[];
  readonly unpinned?: readonly string[];
}

interface ParsedNavRailPatch {
  hasLayout: boolean;
  layout: WorkbenchNavLayout | null;
  hasCollapsed: boolean;
  collapsed: boolean;
}

function isOwnedUserPrefsNode(raw: unknown): raw is Record<string, unknown> {
  if (!isObj(raw) || raw['deleted'] === true || !isObj(raw['body'])) return false;
  const id = typeof raw['id'] === 'string' ? raw['id'] : '';
  const m = USER_PREFS_NODE_ID_RE.exec(id);
  return Boolean(m && asTrim(raw['owner']) === m[1]);
}

function isTruncatedPrefsNode(raw: unknown): boolean {
  return isObj(raw) && (raw['body_truncated'] === true || (isObj(raw['body']) && raw['body']['body_truncated'] === true));
}

function normalizeUserNavRailPref(raw: unknown): UserNavRailPref | null {
  if (!isObj(raw)) return null;
  const clean = normalizeWorkbenchNavLayout({ pinned: raw['order'], unpinned: raw['unpinned'] });
  const collapsed = raw['collapsed'] === true;
  if (!clean && !collapsed) return null;
  const out: { collapsed?: boolean; order?: readonly string[]; unpinned?: readonly string[] } = {};
  if (collapsed) out.collapsed = true;
  if (clean && clean.pinned.length > 0) out.order = [...clean.pinned];
  if (clean && clean.unpinned.length > 0) out.unpinned = [...clean.unpinned];
  return out;
}

function validateUserNavRailPatch(
  entry: { readonly op: string; readonly value?: unknown },
): { readonly ok: true; readonly patch: ParsedNavRailPatch } | { readonly ok: false; readonly error: string } {
  if (entry.op === 'unset') {
    return { ok: true, patch: { hasLayout: true, layout: null, hasCollapsed: false, collapsed: false } };
  }
  if (entry.op !== 'set') return { ok: false, error: `unsupported op '${entry.op}' for ui.nav_rail` };
  if (entry.value === null || entry.value === undefined) {
    return { ok: true, patch: { hasLayout: true, layout: null, hasCollapsed: false, collapsed: false } };
  }
  if (!isObj(entry.value)) {
    return { ok: false, error: 'ui.nav_rail must be an object or null' };
  }
  for (const k of Object.keys(entry.value)) {
    if (k !== 'order' && k !== 'unpinned' && k !== 'collapsed') {
      return { ok: false, error: `ui.nav_rail contains unsupported key '${k}'` };
    }
  }
  const hasCollapsed = Object.hasOwn(entry.value, 'collapsed');
  let collapsed = false;
  if (hasCollapsed) {
    const rawCollapsed = entry.value['collapsed'];
    if (rawCollapsed !== null && rawCollapsed !== undefined && typeof rawCollapsed !== 'boolean') {
      return { ok: false, error: 'ui.nav_rail.collapsed must be a boolean or null' };
    }
    collapsed = rawCollapsed === true;
  }
  const hasLayout = Object.hasOwn(entry.value, 'order') || Object.hasOwn(entry.value, 'unpinned') || !hasCollapsed;
  if (!hasLayout) {
    return { ok: true, patch: { hasLayout: false, layout: null, hasCollapsed, collapsed } };
  }
  const rawOrder = entry.value['order'] === undefined || entry.value['order'] === null ? [] : entry.value['order'];
  const rawUnpinned = entry.value['unpinned'] === undefined || entry.value['unpinned'] === null ? [] : entry.value['unpinned'];
  if (!Array.isArray(rawOrder) || !Array.isArray(rawUnpinned)) {
    return { ok: false, error: 'ui.nav_rail.order and ui.nav_rail.unpinned must be arrays of page IDs' };
  }
  const clean = normalizeWorkbenchNavLayout({ pinned: rawOrder, unpinned: rawUnpinned });
  const cleanOrderLen = clean?.pinned.length ?? 0;
  const cleanUnpinnedLen = clean?.unpinned.length ?? 0;
  if (cleanOrderLen !== rawOrder.length || cleanUnpinnedLen !== rawUnpinned.length) {
    return { ok: false, error: 'ui.nav_rail contains invalid, reserved, duplicate, overlapping, or excess page IDs' };
  }
  return { ok: true, patch: { hasLayout: true, layout: clean, hasCollapsed, collapsed } };
}

function sameRawNavRail(a: Record<string, unknown> | null, b: Record<string, unknown>): boolean {
  const bKeys = Object.keys(b);
  if (!a) return bKeys.length === 0;
  const aKeys = Object.keys(a);
  if (aKeys.length !== bKeys.length) return false;
  for (const k of bKeys) {
    if (!Object.hasOwn(a, k)) return false;
    const av = a[k];
    const bv = b[k];
    if (Array.isArray(av) && Array.isArray(bv)) {
      if (av.length !== bv.length || av.some((x, i) => x !== bv[i])) return false;
    } else if (av !== bv) {
      return false;
    }
  }
  return true;
}

async function resolveDirectHumanAuth(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<{ readonly principal: string; readonly readOnly: boolean } | null> {
  try {
    const resp = await storeFetch(client, binding, storeId, '/api/auth/status', {
      method: 'GET',
      cache: 'no-store',
      headers: { accept: 'application/json' },
      ...(signal ? { signal } : {}),
    });
    if (!resp.ok) return null;
    const body: unknown = await resp.json().catch(() => null);
    if (!isObj(body) || body['authenticated'] !== true) return null;
    const principal = asTrim(body['principal']);
    if (!USER_PREFS_PRINCIPAL_RE.test(principal)) return null;
    return { principal, readOnly: body['read_only'] === true };
  } catch {
    return null;
  }
}

/** Resolves the authenticated `human:*` principal from `/api/auth/status`, or `null` when absent. */
export async function resolveDirectHumanPrincipal(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<string | null> {
  return (await resolveDirectHumanAuth(client, binding, storeId, signal))?.principal ?? null;
}

async function commitUserNavRailPatch(
  client: ImpClient,
  binding: DirectStoreBinding,
  principal: string,
  patch: ParsedNavRailPatch,
  opts?: {
    readonly storeId?: string;
    readonly signal?: AbortSignal;
    readonly clientOpId?: string;
    readonly keepalive?: boolean;
    readonly skipIfUnchanged?: boolean;
  },
): Promise<
  | { readonly ok: true; readonly navRail: UserNavRailPref | null; readonly wrote: boolean }
  | { readonly ok: false; readonly status: number; readonly code?: string; readonly error: string }
> {
  const nodeId = `state:${principal}:ui.prefs`;
  const readOpts = { ...(opts?.storeId ? { storeId: opts.storeId } : {}), ...(opts?.signal ? { signal: opts.signal } : {}) };
  const rd = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Node: { id: nodeId } },
    { ...readOpts, max_body_bytes: USER_PREFS_MAX_BODY_BYTES },
  );
  const existing = isObj(rd.result['Node']) && rd.result['Node']['deleted'] !== true ? rd.result['Node'] : null;
  if (existing && asTrim(existing['owner']) !== principal) {
    return { ok: false, status: 403, code: 'E_FORBIDDEN', error: 'User preferences node is not owned by caller' };
  }
  if (existing && (rd.bodyTruncated || isTruncatedPrefsNode(existing))) {
    return { ok: false, status: 409, code: 'E_BODY_TRUNCATED', error: 'User preferences node exceeded inline read limit' };
  }
  const curVer = existing && isSafeInt(existing['version']) ? existing['version'] : 0;
  const curBody = existing && isObj(existing['body']) ? existing['body'] : {};
  const curNav = isObj(curBody['nav_rail']) ? curBody['nav_rail'] : null;
  const mergedNav: Record<string, unknown> = {};
  if (patch.hasCollapsed) {
    if (patch.collapsed) mergedNav['collapsed'] = true;
  } else if (curNav && typeof curNav['collapsed'] === 'boolean') {
    mergedNav['collapsed'] = curNav['collapsed'];
  }
  if (patch.hasLayout) {
    if (patch.layout && patch.layout.pinned.length > 0) mergedNav['order'] = [...patch.layout.pinned];
    if (patch.layout && patch.layout.unpinned.length > 0) mergedNav['unpinned'] = [...patch.layout.unpinned];
  } else if (curNav) {
    const curLayout = normalizeWorkbenchNavLayout({ pinned: curNav['order'], unpinned: curNav['unpinned'] });
    if (curLayout && curLayout.pinned.length > 0) mergedNav['order'] = [...curLayout.pinned];
    if (curLayout && curLayout.unpinned.length > 0) mergedNav['unpinned'] = [...curLayout.unpinned];
  }
  const hasMerged = Object.keys(mergedNav).length > 0;
  const normMerged = hasMerged ? normalizeUserNavRailPref(mergedNav) : null;
  if (!existing && !hasMerged) {
    return { ok: true, navRail: null, wrote: false };
  }
  if (opts?.skipIfUnchanged && sameRawNavRail(curNav, mergedNav)) {
    return { ok: true, navRail: normMerged, wrote: false };
  }
  const nextBody: Record<string, unknown> = { ...curBody };
  if (hasMerged) nextBody['nav_rail'] = mergedNav;
  else delete nextBody['nav_rail'];
  const res = await directStoreCommit(client, binding, {
    preconditions: [{ NodeVersion: { id: nodeId, expected: curVer } }],
    ops: [
      {
        PutNode: {
          id: nodeId,
          tags: [...USER_PREFS_TAGS],
          owner: principal,
          body: nextBody,
        },
      },
    ],
    ...(opts?.clientOpId ? { clientOpId: opts.clientOpId } : {}),
    ...(opts?.keepalive ? { keepalive: true } : {}),
    ...readOpts,
  });
  if (!res.ok) {
    return {
      ok: false,
      status: res.status,
      ...(res.code ? { code: res.code } : {}),
      error: res.message ?? 'Navigation preferences update failed',
    };
  }
  return { ok: true, navRail: normMerged, wrote: true };
}

/** Host callbacks connecting the Workbench shell's local nav state to Direct-Store sync. */
export interface UserNavRailSyncHost {
  readonly client: ImpClient;
  readonly binding: DirectStoreBinding;
  readonly signal: AbortSignal;
  readonly isOffline: () => boolean;
  readonly hintKey: string;
  readonly storage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null;
  readonly getLayout: () => WorkbenchNavLayout | null;
  readonly applyLayout: (next: WorkbenchNavLayout | null, force?: boolean) => boolean;
  readonly getCollapsed: () => boolean;
  readonly setCollapsed: (collapsed: boolean) => void;
  readonly getSnap?: () => Record<string, unknown> | null;
  readonly setSnap?: (next: Record<string, unknown>) => void;
  readonly ready?: Promise<unknown>;
}

/** Either a local nav-layout/collapse mutation or a live server `ui.nav_rail` snapshot to reconcile. */
export type UserNavRailSyncMsg =
  | { readonly l?: WorkbenchNavLayout | null; readonly c?: boolean }
  | { readonly s: unknown; readonly f?: boolean };

interface NavRailSyncState {
  epoch: number;
  writeGen: number;
  lastReadGen: number;
  pending: ParsedNavRailPatch | null;
  inflight: boolean;
  inflightPromise: Promise<void> | null;
  inflightLayout: boolean;
  inflightCollapsed: boolean;
  flightAc: AbortController | null;
  auth: { readonly principal: string; readonly readOnly: boolean } | null;
  forbidden: boolean;
  onlineBound: AbortSignal | null;
  host: UserNavRailSyncHost | null;
}

const navRailSyncStates = new WeakMap<DirectStoreBinding, NavRailSyncState>();

function getNavRailSyncState(binding: DirectStoreBinding): NavRailSyncState {
  let st = navRailSyncStates.get(binding);
  if (!st) {
    st = {
      epoch: 0,
      writeGen: 0,
      lastReadGen: 0,
      pending: null,
      inflight: false,
      inflightPromise: null,
      inflightLayout: false,
      inflightCollapsed: false,
      flightAc: null,
      auth: null,
      forbidden: false,
      onlineBound: null,
      host: null,
    };
    navRailSyncStates.set(binding, st);
  }
  return st;
}

function readPrefKey(st: Pick<Storage, 'getItem'> | null, key: string): string | null {
  try { return st?.getItem(key) ?? null; } catch { return null; }
}

function writePrefKey(st: Pick<Storage, 'setItem' | 'removeItem'> | null, key: string, val: string | null): void {
  try {
    if (val === null) st?.removeItem(key);
    else st?.setItem(key, val);
  } catch { /* ignore blocked storage */ }
}

function parseNavLayoutJson(raw: string | null): WorkbenchNavLayout | null {
  if (!raw) return null;
  try { return normalizeWorkbenchNavLayout(JSON.parse(raw)); } catch { return null; }
}

function mergePendingNavPatch(cur: ParsedNavRailPatch | null, next: Partial<{ l: WorkbenchNavLayout | null; c: boolean }>): ParsedNavRailPatch {
  const out: ParsedNavRailPatch = cur
    ? { ...cur }
    : { hasLayout: false, layout: null, hasCollapsed: false, collapsed: false };
  if ('l' in next) {
    out.hasLayout = true;
    out.layout = normalizeWorkbenchNavLayout(next.l ?? null);
  }
  if (typeof next.c === 'boolean') {
    out.hasCollapsed = true;
    out.collapsed = next.c;
  }
  return out;
}

function applySavedNavToSnapshot(host: UserNavRailSyncHost, navRail: UserNavRailPref | null): void {
  const snap = host.getSnap?.();
  if (!snap || !host.setSnap) return;
  const prevVals = isObj(snap['values']) ? snap['values'] : {};
  const prevUi = isObj(prevVals['ui']) ? { ...prevVals['ui'] } : {};
  if (navRail) prevUi['nav_rail'] = navRail;
  else delete prevUi['nav_rail'];
  const nextVals: Record<string, unknown> = { ...prevVals };
  if (Object.keys(prevUi).length > 0) nextVals['ui'] = prevUi;
  else delete nextVals['ui'];
  const prevMeta = isObj(snap['meta']) ? snap['meta'] : {};
  const nextMeta = {
    ...prevMeta,
    [NAV_RAIL_SETTING_PATH]: navRail
      ? { source: 'user' as const, modified: true }
      : { source: 'default' as const, modified: false },
  };
  host.setSnap({ ...snap, values: nextVals, meta: nextMeta });
}

function drainUserNavRailSync(st: NavRailSyncState): Promise<void> {
  if (st.inflight) return st.inflightPromise ?? Promise.resolve();
  const host = st.host;
  if (!host || host.signal.aborted || st.forbidden || !st.pending || host.isOffline()) return Promise.resolve();
  const ep = st.epoch;
  st.inflight = true;
  const fac = new AbortController();
  st.flightAc = fac;
  const onAbort = (): void => fac.abort();
  host.signal.addEventListener('abort', onAbort, { once: true });
  const alive = (): boolean => !host.signal.aborted && !fac.signal.aborted && st.epoch === ep;
  const peekPending = (): ParsedNavRailPatch | null => st.pending;
  const takePending = (): ParsedNavRailPatch | null => { const p = st.pending; st.pending = null; return p; };
  const requeue = (base: ParsedNavRailPatch): void => {
    const newer = peekPending();
    st.pending = newer
      ? mergePendingNavPatch(base, {
          ...(newer.hasLayout ? { l: newer.layout } : {}),
          ...(newer.hasCollapsed ? { c: newer.collapsed } : {}),
        })
      : base;
  };
  const run = (async (): Promise<void> => {
  try {
    while (alive() && peekPending() && !st.forbidden) {
      if (host.isOffline()) break;
      let batch = takePending()!;
      st.inflightLayout = batch.hasLayout;
      st.inflightCollapsed = batch.hasCollapsed;
      if (!st.auth) {
        const auth = await resolveDirectHumanAuth(host.client, host.binding, undefined, fac.signal);
        if (!alive()) break;
        st.auth = auth;
        if (!st.auth) {
          // Re-queue on transient/offline failure; leave local layout intact.
          if (host.isOffline()) requeue(batch);
          break;
        }
      }
      if (st.auth.readOnly) {
        st.forbidden = true;
        st.pending = null;
        break;
      }
      let committed: { readonly navRail: UserNavRailPref | null } | null = null;
      let retryLater = false;
      for (let attempt = 0; attempt <= NAV_RAIL_SYNC_MAX_CAS_RETRIES; attempt++) {
        const newer = takePending();
        if (newer) {
          if (newer.hasLayout) { batch = { ...batch, hasLayout: true, layout: newer.layout }; st.inflightLayout = true; }
          if (newer.hasCollapsed) { batch = { ...batch, hasCollapsed: true, collapsed: newer.collapsed }; st.inflightCollapsed = true; }
        }
        let res: Awaited<ReturnType<typeof commitUserNavRailPatch>>;
        try {
          res = await commitUserNavRailPatch(host.client, host.binding, st.auth.principal, batch, {
            signal: fac.signal,
            keepalive: true,
            skipIfUnchanged: true,
          });
        } catch (err: unknown) {
          const rec = typeof err === 'object' && err !== null ? (err as { status?: unknown; code?: unknown }) : null;
          const status = typeof rec?.status === 'number' ? rec.status : 0;
          const code = typeof rec?.code === 'string' ? rec.code : undefined;
          res = { ok: false, status, ...(code ? { code } : {}), error: err instanceof Error ? err.message : String(err) };
        }
        if (!alive()) return;
        if (res.ok) {
          committed = { navRail: res.navRail };
          break;
        }
        if (res.status === 409 && res.code !== 'E_BODY_TRUNCATED' && attempt < NAV_RAIL_SYNC_MAX_CAS_RETRIES) {
          continue;
        }
        if (res.status === 401) {
          st.auth = null;
          st.pending = null;
          break;
        }
        if (res.status === 403) {
          st.auth = null;
          st.forbidden = true;
          st.pending = null;
          break;
        }
        if (res.status === 0 || res.status >= 500) retryLater = true;
        break;
      }
      if (!alive()) break;
      if (committed) {
        st.writeGen += 1;
        const nextPending = peekPending();
        if (batch.hasLayout && !nextPending?.hasLayout && sameWorkbenchNavLayout(host.getLayout(), batch.layout)) {
          host.applyLayout(batch.layout);
        }
        if (batch.hasCollapsed && !nextPending?.hasCollapsed && host.getCollapsed() === batch.collapsed) {
          writePrefKey(host.storage, `${host.hintKey}:rcfg`, batch.collapsed ? '1' : null);
        }
        if (!nextPending) applySavedNavToSnapshot(host, committed.navRail);
      } else if (retryLater) {
        requeue(batch);
        break;
      }
    }
  } finally {
    host.signal.removeEventListener('abort', onAbort);
    if (st.flightAc === fac) {
      st.flightAc = null;
      st.inflight = false;
      st.inflightPromise = null;
      st.inflightLayout = false;
      st.inflightCollapsed = false;
    }
  }
  })();
  if (st.inflight) st.inflightPromise = run;
  return run;
}

function enqueueUserNavRailPatch(
  host: UserNavRailSyncHost,
  patch: Partial<{ l: WorkbenchNavLayout | null; c: boolean }>,
): Promise<void> {
  const st = getNavRailSyncState(host.binding);
  st.host = host;
  if (st.forbidden) return Promise.resolve();
  st.writeGen += 1;
  st.pending = mergePendingNavPatch(st.pending, patch);
  if (st.onlineBound !== host.signal && typeof globalThis.addEventListener === 'function') {
    st.onlineBound = host.signal;
    globalThis.addEventListener('online', () => {
      if (st.host && !st.host.signal.aborted && st.pending) void drainUserNavRailSync(st);
    }, { signal: host.signal });
  }
  return drainUserNavRailSync(st);
}

/** Cancels queued and in-flight Direct-Store `ui.nav_rail` syncs for `binding` (e.g. on sign-out/401/purge). */
export function cancelUserNavRailSync(binding: DirectStoreBinding): void {
  const st = navRailSyncStates.get(binding);
  if (!st) return;
  st.epoch += 1;
  st.pending = null;
  st.auth = null;
  st.forbidden = false;
  st.host = null;
  st.flightAc?.abort();
  st.flightAc = null;
  st.inflight = false;
  st.inflightPromise = null;
  st.inflightLayout = false;
  st.inflightCollapsed = false;
}

/**
 * Coalesces interactive nav-layout / desktop rail-collapse mutations into `state:human:<id>:ui.prefs`
 * or reconciles a live `ui.nav_rail` settings snapshot (migrating unsynced legacy/offline local edits
 * when the server matches the last-synced baseline, without clobbering cross-device changes).
 */
export async function handleUserNavRailSync(host: UserNavRailSyncHost, msg: UserNavRailSyncMsg): Promise<void> {
  if (host.signal.aborted) return;
  if (!('s' in msg)) {
    await enqueueUserNavRailPatch(host, msg);
    return;
  }
  const st = getNavRailSyncState(host.binding);
  st.host = host;
  const ep = st.epoch;
  const readGen = st.lastReadGen;
  const force = msg.f === true;
  if (host.ready) {
    await host.ready;
    // Let the shell's own `state.ready.then(() => hydrate())` microtask settle first.
    await Promise.resolve();
  }
  if (host.signal.aborted || st.epoch !== ep) return;
  const raw = isObj(msg.s) ? msg.s : null;
  const serverLayout = raw ? normalizeWorkbenchNavLayout({ pinned: raw['order'], unpinned: raw['unpinned'] }) : null;
  const serverCollapsed = raw?.['collapsed'] === true;
  const stale = !force && readGen < st.writeGen;
  const push: Partial<{ l: WorkbenchNavLayout | null; c: boolean }> = {};

  if (!stale && (force || (!st.inflightLayout && !st.pending?.hasLayout))) {
    if (force && st.pending?.hasLayout) {
      st.pending.hasLayout = false;
      if (!st.pending.hasCollapsed) st.pending = null;
    }
    const prevLayout = parseNavLayoutJson(readPrefKey(host.storage, `${host.hintKey}:cfg`));
    const curLayout = host.getLayout();
    if (!force && sameWorkbenchNavLayout(serverLayout, prevLayout) && !sameWorkbenchNavLayout(curLayout, serverLayout)) {
      push.l = curLayout;
    } else if (
      force
      || curLayout === null
      || sameWorkbenchNavLayout(curLayout, prevLayout)
      || sameWorkbenchNavLayout(curLayout, serverLayout)
    ) {
      host.applyLayout(serverLayout, force);
    }
  }

  if (!stale && !st.inflightCollapsed && !st.pending?.hasCollapsed) {
    const rcfgKey = `${host.hintKey}:rcfg`;
    const prevCollapsed = readPrefKey(host.storage, rcfgKey) === '1';
    const curCollapsed = host.getCollapsed();
    if (serverCollapsed !== prevCollapsed) {
      writePrefKey(host.storage, rcfgKey, serverCollapsed ? '1' : null);
      if (curCollapsed === prevCollapsed) host.setCollapsed(serverCollapsed);
    } else if (!force && curCollapsed !== serverCollapsed) {
      push.c = curCollapsed;
    }
  }

  if ('l' in push || 'c' in push) {
    await enqueueUserNavRailPatch(host, push);
  } else if (st.pending && !host.isOffline()) {
    await drainUserNavRailSync(st);
  }
}

/** Compact shell-to-lazy-adapter entrypoint keeping `workbench` cold-entry closure minimal. */
export function syncShellNavRail<S>(
  client: ImpClient,
  binding: DirectStoreBinding,
  signal: AbortSignal,
  isOffline: () => boolean,
  storage: Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> | null,
  nav: {
    readonly hintKey: string;
    readonly layout: { peek(): WorkbenchNavLayout | null };
    applyConfigured(next: WorkbenchNavLayout | null, force?: boolean): boolean;
  },
  rail: {
    readonly desktopCollapsed: { peek(): boolean };
    setDesktopCollapsed(collapsed: boolean): void;
  },
  fullSnap: { peek(): S | null; value: S | null },
  cacheSnap: (snap: S) => void,
  runP0: <T>(fn: () => T) => T,
  ready: Promise<unknown>,
  msg: UserNavRailSyncMsg | null,
): Promise<void> | void {
  if (!msg) return cancelUserNavRailSync(binding);
  return handleUserNavRailSync({
    client,
    binding,
    signal,
    isOffline,
    hintKey: nav.hintKey,
    storage,
    getLayout: () => nav.layout.peek(),
    applyLayout: (n, f) => runP0(() => nav.applyConfigured(n, f)),
    getCollapsed: () => rail.desktopCollapsed.peek(),
    setCollapsed: (c) => runP0(() => rail.setDesktopCollapsed(c)),
    getSnap: () => fullSnap.peek() as unknown as Record<string, unknown> | null,
    setSnap: (s) => { const next = s as unknown as S; fullSnap.value = next; cacheSnap(next); },
    ready,
  }, msg);
}

export async function fetchSettingsValuesDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<{
  readonly view: 'values';
  readonly schemaHash: string;
  readonly file: { readonly path: string; readonly exists: boolean; readonly writable: boolean; readonly baseHash: string; readonly overrideCount: number };
  readonly values: Record<string, unknown>;
  readonly meta: Record<string, { readonly source: 'user' | 'default'; readonly modified: boolean }>;
}> {
  const navSt = getNavRailSyncState(binding);
  const navStartGen = navSt.writeGen;
  const readOpts = { ...(storeId ? { storeId } : {}), ...(signal ? { signal } : {}) };
  const readPromise = directStoreRead<Record<string, unknown>>(
    client,
    binding,
    {
      Snapshot: {
        reads: [
          { Node: { id: 'policy:store.settings' } },
          { Nodes: { tags: [...USER_PREFS_TAGS], limit: USER_PREFS_SCAN_LIMIT } },
          { Nodes: { tags: ['actor', 'agent'], limit: 20 } },
          { Nodes: { tags: ['quota_top'], limit: 4 } },
        ],
      },
    },
    readOpts,
  );
  trackQuotaTopSnapshot(binding, storeId, readPromise, 3);
  const { result } = await readPromise;
  const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
  const results = Array.isArray(snap['results']) ? snap['results'] : [];
  const policyNode = isObj(results[0]) && isObj(results[0]['Node']) ? results[0]['Node'] : null;
  const body = policyNode && isObj(policyNode['body']) ? policyNode['body'] : {};
  const ver = policyNode && isSafeInt(policyNode['version']) ? policyNode['version'] : 0;
  const baseHash = `v${ver}`;
  const values: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(body)) {
    if (k !== 'schema_hash') values[k] = v;
  }
  const selfNodes = isObj(results[1]) && Array.isArray(results[1]['Nodes']) ? results[1]['Nodes'] : [];
  const prefMatches = selfNodes.filter(isOwnedUserPrefsNode);
  let prefsNode: Record<string, unknown> | null = null;
  let prefsTruncated = false;
  if (prefMatches.length === 1) {
    prefsNode = prefMatches[0]!;
  } else if (prefMatches.length > 1 || selfNodes.length >= USER_PREFS_SCAN_LIMIT) {
    const principal = await resolveDirectHumanPrincipal(client, binding, storeId, signal);
    if (principal) {
      const targetId = `state:${principal}:ui.prefs`;
      prefsNode = prefMatches.find((n) => n['id'] === targetId) ?? null;
      if (!prefsNode && selfNodes.length >= USER_PREFS_SCAN_LIMIT) {
        const direct = await directStoreRead<Record<string, unknown>>(
          client,
          binding,
          { Node: { id: targetId } },
          { ...readOpts, max_body_bytes: USER_PREFS_MAX_BODY_BYTES },
        );
        if (isOwnedUserPrefsNode(direct.result['Node'])) {
          prefsNode = direct.result['Node'];
          prefsTruncated = Boolean(direct.bodyTruncated) || isTruncatedPrefsNode(prefsNode);
        }
      }
    }
  }
  if (prefsNode && !prefsTruncated && isTruncatedPrefsNode(prefsNode)) {
    const direct = await directStoreRead<Record<string, unknown>>(
      client,
      binding,
      { Node: { id: prefsNode['id'] } },
      { ...readOpts, max_body_bytes: USER_PREFS_MAX_BODY_BYTES },
    );
    if (isOwnedUserPrefsNode(direct.result['Node'])) {
      prefsNode = direct.result['Node'];
      prefsTruncated = Boolean(direct.bodyTruncated) || isTruncatedPrefsNode(prefsNode);
    } else {
      prefsNode = null;
      prefsTruncated = true;
    }
  }
  navSt.lastReadGen = navStartGen;
  const navRail = !prefsTruncated && prefsNode && isObj(prefsNode['body'])
    ? normalizeUserNavRailPref(prefsNode['body']['nav_rail'])
    : null;
  const overrideCount = Object.keys(values).length + (navRail ? 1 : 0);
  if (navRail) {
    values['ui'] = { ...(isObj(values['ui']) ? values['ui'] : {}), nav_rail: navRail };
  }
  return {
    view: 'values',
    schemaHash: asTrim(body['schema_hash']) || 'direct-store-v1',
    file: { path: 'policy:store.settings', exists: Boolean(policyNode), writable: true, baseHash, overrideCount },
    values,
    meta: prefsTruncated
      ? {}
      : {
          [NAV_RAIL_SETTING_PATH]: navRail
            ? { source: 'user', modified: true }
            : { source: 'default', modified: false },
        },
  };
}

export async function fetchSettingsSnapshotDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<Record<string, unknown>> {
  const vals = await fetchSettingsValuesDirect(client, binding, storeId, signal);
  return {
    file: vals.file,
    pendingRestartKeys: [],
    allowRestart: true,
    sections: [],
    unmodeledSections: [],
    values: vals.values,
    meta: vals.meta,
  };
}

export async function patchSettingsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  baseHash: string,
  ops: readonly { readonly op: string; readonly path: string; readonly value?: unknown }[],
  opts?: { readonly storeId?: string; readonly validateOnly?: boolean; readonly signal?: AbortSignal; readonly clientOpId?: string },
): Promise<{
  readonly ok: boolean;
  readonly changedPaths?: readonly string[];
  readonly wrote?: boolean;
  readonly status?: number;
  readonly code?: string;
  readonly error?: string;
  readonly currentBaseHash?: string;
}> {
  const storePatch: Record<string, unknown> = {};
  const hostOps: { readonly op: string; readonly path: string; readonly value?: unknown }[] = [];
  const changedPaths: string[] = [];
  let navRailPatch: ParsedNavRailPatch | null = null;
  for (const entry of ops) {
    changedPaths.push(entry.path);
    if (entry.path === NAV_RAIL_SETTING_PATH) {
      const checked = validateUserNavRailPatch(entry);
      if (!checked.ok) return { ok: false, status: 400, code: 'E_VALIDATION', error: checked.error };
      navRailPatch = mergePendingNavPatch(navRailPatch, {
        ...(checked.patch.hasLayout ? { l: checked.patch.layout } : {}),
        ...(checked.patch.hasCollapsed ? { c: checked.patch.collapsed } : {}),
      });
    } else if (entry.path.startsWith('models.') || entry.path.startsWith('store.') || entry.path.startsWith('channels.')) {
      storePatch[entry.path] = entry.op === 'unset' ? null : (entry.value ?? null);
    } else {
      hostOps.push(entry);
    }
  }
  if (navRailPatch && !opts?.validateOnly) {
    const principal = await resolveDirectHumanPrincipal(client, binding, opts?.storeId, opts?.signal);
    if (!principal) {
      return { ok: false, status: 403, code: 'E_FORBIDDEN', error: 'Authenticated human principal required to update navigation preferences' };
    }
    const res = await commitUserNavRailPatch(client, binding, principal, navRailPatch, {
      ...(opts?.clientOpId && Object.keys(storePatch).length === 0 ? { clientOpId: opts.clientOpId } : {}),
      ...(opts?.storeId ? { storeId: opts.storeId } : {}),
      ...(opts?.signal ? { signal: opts.signal } : {}),
    });
    if (!res.ok) return res;
    getNavRailSyncState(binding).writeGen += 1;
  }
  if (Object.keys(storePatch).length > 0 && !opts?.validateOnly) {
    const m = /^v(\d+)$/.exec(baseHash.trim());
    const expected = m ? Number(m[1]) : 0;
    const res = await directStoreCommit(client, binding, {
      preconditions: m ? [{ NodeVersion: { id: 'policy:store.settings', expected } }] : [],
      ops: [
        {
          PatchNode: {
            id: 'policy:store.settings',
            patch: storePatch,
          },
        },
      ],
      ...(opts?.clientOpId ? { clientOpId: opts.clientOpId } : {}),
      ...(opts?.storeId ? { storeId: opts.storeId } : {}),
      ...(opts?.signal ? { signal: opts.signal } : {}),
    });
    if (!res.ok) {
      return {
        ok: false,
        status: res.status,
        ...(res.code ? { code: res.code } : {}),
        error: res.message ?? 'Settings patch failed',
        ...(res.serverVersion !== undefined ? { currentBaseHash: `v${res.serverVersion}` } : {}),
      };
    }
  }
  if (hostOps.length > 0) {
    await dispatchAgentCommand(client, binding, {
      op: 'settings.patch',
      door: 'two_way',
      params: { baseHash, ops: hostOps, ...(opts?.validateOnly ? { validateOnly: true } : {}) },
      ...(opts?.storeId ? { storeId: opts.storeId } : {}),
      ...(opts?.signal ? { signal: opts.signal } : {}),
    });
  }
  return { ok: true, changedPaths, wrote: !opts?.validateOnly };
}

/** Rejects raw `config.toml` reads in Direct-Store mode (kept in lazy module for cold-entry budget). */
export function rejectRawSettingsDirect(): never {
  throw Object.assign(new Error('Raw config.toml is unavailable in Direct-Store mode.'), {
    status: 403,
    code: 'E_DIRECT_STORE_NO_RAW_SETTINGS',
  });
}

/** Runs `patchSettingsDirect` and formats the Workbench `SettingsPatchOutcome` envelope. */
export async function patchSettingsOutcomeDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  baseHash: string,
  ops: ReadonlyArray<{ readonly op: string; readonly path: string; readonly value?: unknown }>,
  opts?: { readonly storeId?: string; readonly validateOnly?: boolean; readonly signal?: AbortSignal; readonly clientOpId?: string },
): Promise<Record<string, unknown>> {
  const res = await patchSettingsDirect(client, binding, baseHash, ops, opts);
  return res.ok
    ? { ok: true, changedPaths: res.changedPaths ?? [], wrote: Boolean(res.wrote), snapshot: await fetchSettingsSnapshotDirect(client, binding, opts?.storeId, opts?.signal) }
    : { ok: false, status: res.status ?? 409, code: res.code ?? 'E_PATCH', error: res.error ?? 'Patch failed', diagnostics: [], ...(res.currentBaseHash ? { currentBaseHash: res.currentBaseHash } : {}) };
}

export async function callPluginWidgetActionDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  input: {
    readonly clientOpId?: string;
    readonly commandId?: string;
    readonly method?: string;
    readonly plugin?: string;
    readonly action?: string;
    readonly door?: string;
    readonly args?: Record<string, unknown>;
    readonly storeId?: string;
    readonly blockKind?: string;
    readonly scopeId?: string;
    readonly signal?: AbortSignal;
  },
): Promise<unknown> {
  const door: 'read' | 'two_way' | 'one_way' =
    input.door === 'read' ? 'read' : (input.door === 'one-way' || input.door === 'one_way') ? 'one_way' : 'two_way';
  const { result } = await dispatchAgentCommand(client, binding, {
    op: 'plugin.widget_action',
    door,
    params: {
      ...(input.plugin ? { plugin: input.plugin } : {}),
      ...(input.action ? { action: input.action } : {}),
      ...(input.commandId ? { commandId: input.commandId } : {}),
      ...(input.method ? { method: input.method } : {}),
      ...(input.blockKind ? { blockKind: input.blockKind } : {}),
      ...(input.scopeId ? { scopeId: input.scopeId } : {}),
      args: input.args ?? {},
    },
    ...(input.clientOpId ? { clientOpId: input.clientOpId } : {}),
    ...(input.storeId ? { storeId: input.storeId } : {}),
    ...(input.signal ? { signal: input.signal } : {}),
  });
  return result;
}

export async function checkBlobExistsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  blobId: string,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<boolean> {
  const clean = blobId.trim();
  if (!/^[a-f0-9]{64}$/i.test(clean)) return false;
  const resp = await storeFetch(client, binding, opts?.storeId, `${STORE_V1}/blobs/${encodeURIComponent(clean)}`, {
    method: 'HEAD',
    cache: 'no-store',
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  return resp.ok;
}

export async function fetchRecentAttachmentsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts?: { readonly limit?: number; readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<readonly { readonly blobId: string; readonly name: string; readonly mime: string; readonly sizeBytes: number; readonly updatedAtMs?: number; readonly url: string }[]> {
  const limit = Math.max(1, Math.min(100, Math.trunc(opts?.limit ?? 24)));
  const { result } = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Nodes: { tags: ['blob_ref'], limit } },
    { ...(opts?.storeId ? { storeId: opts.storeId } : {}), ...(opts?.signal ? { signal: opts.signal } : {}) },
  );
  const { renderBase } = resolveStoreEntry(binding, opts?.storeId);
  const rawNodes = Array.isArray(result['Nodes']) ? result['Nodes'] : [];
  const out: { readonly blobId: string; readonly name: string; readonly mime: string; readonly sizeBytes: number; readonly updatedAtMs?: number; readonly url: string }[] = [];
  for (const n of rawNodes) {
    if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
    const b = n['body'];
    const sha = asTrim(b['sha256']) || asTrim(b['blob_id']) || asTrim(n['id']).replace(/^blob:/, '');
    if (!/^[a-f0-9]{64}$/i.test(sha)) continue;
    const mime = asTrim(b['mime_type']) || asTrim(b['mime']) || 'application/octet-stream';
    const name = asTrim(b['name']) || sha.slice(0, 12);
    const sizeBytes = isSafeInt(b['size_bytes']) ? b['size_bytes'] : 0;
    out.push({
      blobId: sha,
      name,
      mime,
      sizeBytes,
      ...(typeof n['updated_at'] === 'number' ? { updatedAtMs: n['updated_at'] } : {}),
      url: `${renderBase}${STORE_V1}/blobs/${encodeURIComponent(sha)}`,
    });
  }
  return out;
}

export async function fetchAttachmentSourcesDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<readonly Record<string, unknown>[]> {
  const { result } = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Nodes: { tags: ['attachment_source'], limit: 50 } },
    opts,
  );
  const rawNodes = Array.isArray(result['Nodes']) ? result['Nodes'] : [];
  const out: Record<string, unknown>[] = [];
  for (const n of rawNodes) {
    if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
    const b = n['body'];
    const plugin = asTrim(b['plugin']);
    const id = asTrim(b['id']);
    if (!plugin || !id) continue;
    out.push({ ...b, plugin, id, label: asTrim(b['label']) || `${plugin}:${id}` });
  }
  return out;
}

export async function listAttachmentSourceItemsDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  source: { readonly plugin: string; readonly id: string },
  query: { readonly path: string; readonly query: string; readonly limit: number; readonly signal?: AbortSignal },
): Promise<unknown> {
  const { result } = await dispatchAgentCommand(client, binding, {
    op: 'attachments.source_items',
    door: 'read',
    params: { plugin: source.plugin, id: source.id, path: query.path, query: query.query, limit: query.limit },
    ...(query.signal ? { signal: query.signal } : {}),
  });
  return result;
}

export async function attachSourceItemDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  source: { readonly plugin: string; readonly id: string },
  itemId: string,
  signal?: AbortSignal,
): Promise<unknown> {
  const { result } = await dispatchAgentCommand(client, binding, {
    op: 'attachments.source_attach',
    door: 'two_way',
    params: { plugin: source.plugin, id: source.id, itemId },
    ...(signal ? { signal } : {}),
  });
  return result;
}

export async function uploadSourceAttachmentDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  source: { readonly plugin: string; readonly id: string },
  file: File,
  signal?: AbortSignal,
): Promise<unknown> {
  const meta = await uploadBlobDirect(client, binding, file, {
    contentType: file.type || 'application/octet-stream',
    ...(signal ? { signal } : {}),
  });
  const { result } = await dispatchAgentCommand(client, binding, {
    op: 'attachments.source_upload',
    door: 'two_way',
    params: {
      plugin: source.plugin,
      id: source.id,
      blobId: meta.sha256,
      name: file.name,
      mime: meta.mime_type,
      sizeBytes: meta.size_bytes,
    },
    ...(signal ? { signal } : {}),
  });
  return result;
}

export async function fetchStoreHelloDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<unknown> {
  const resp = await storeFetch(client, binding, storeId, '/api/hello', {
    method: 'GET',
    cache: 'no-store',
    headers: { accept: 'application/json' },
    ...(signal ? { signal } : {}),
  });
  if (!resp.ok) throw Object.assign(new Error(`Hello failed (${resp.status})`), { status: resp.status });
  return resp.json().catch(() => null);
}

export async function storeAuthRequestDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  subPath: string,
  init: RequestInit = {},
  storeId?: string,
): Promise<unknown> {
  const headers = new Headers(init.headers);
  if (!headers.has('accept')) headers.set('accept', 'application/json');
  if (init.body && !headers.has('content-type')) headers.set('content-type', 'application/json');
  const resp = await storeFetch(client, binding, storeId, subPath, {
    cache: 'no-store',
    ...init,
    headers,
  });
  const body: unknown = await resp.json().catch(() => null);
  if (!resp.ok) {
    const msg = isObj(body) && asTrim(body['error']) ? asTrim(body['error']) : `Auth request failed (${resp.status})`;
    const code = isObj(body) && asTrim(body['code']) ? asTrim(body['code']) : undefined;
    throw Object.assign(new Error(msg), { status: resp.status, ...(code ? { code } : {}) });
  }
  return body;
}

export async function fetchProviderSetupDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  storeId?: string,
  signal?: AbortSignal,
): Promise<{
  readonly kind: 'setup_report';
  readonly generatedAt: string;
  readonly plugins: readonly Record<string, unknown>[];
  readonly summary: { readonly total: number; readonly ready: number; readonly needsSetup: number; readonly disabled: number; readonly failing: number };
}> {
  const { result } = await directStoreRead<Record<string, unknown>>(
    client,
    binding,
    { Nodes: { tags: ['plugin_setup'], limit: 200 } },
    { max_body_bytes: TRANSPORT_NODE_MAX_BODY_BYTES, ...(storeId ? { storeId } : {}), ...(signal ? { signal } : {}) },
  );
  const rawNodes = Array.isArray(result['Nodes']) ? result['Nodes'] : [];
  const plugins: Record<string, unknown>[] = [];
  for (const n of rawNodes) {
    if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) continue;
    if (asTrim(n['owner']) !== 'agent:lead') continue;
    const id = asTrim(n['id']);
    if (!id.startsWith('plugin_setup:')) continue;
    const idName = id.slice('plugin_setup:'.length);
    const b = n['body'];
    if (b['body_truncated'] === true) {
      throw Object.assign(new Error(`Provider setup node '${id}' was truncated.`), {
        status: 409,
        code: 'E_BODY_TRUNCATED',
      });
    }
    const name = asTrim(b['plugin']) || idName;
    if (!name || name !== idName) continue;
    plugins.push({
      ...b,
      plugin: name,
      enabled: b['enabled'] === true,
    });
  }
  plugins.sort((a, b) => {
    const pa = String(a['plugin']);
    const pb = String(b['plugin']);
    return pa < pb ? -1 : pa > pb ? 1 : 0;
  });
  let ready = 0;
  let needsSetup = 0;
  let disabled = 0;
  let failing = 0;
  for (const p of plugins) {
    const state = asTrim(p['state']);
    if (p['enabled'] !== true) disabled++;
    else if (state === 'error') failing++;
    else if (state === 'ready') ready++;
    else needsSetup++;
  }
  return {
    kind: 'setup_report',
    generatedAt: new Date().toISOString(),
    plugins,
    summary: { total: plugins.length, ready, needsSetup, disabled, failing },
  };
}

export async function runComputerDirect(
  client: ImpClient,
  binding: DirectStoreBinding,
  kind: string,
  args: Record<string, unknown>,
  opts?: { readonly storeId?: string; readonly signal?: AbortSignal },
): Promise<unknown> {
  if (kind === 'refresh_frame' && !args['session_id'] && !args['capture']) {
    const { result } = await directStoreRead<Record<string, unknown>>(
      client,
      binding,
      {
        Snapshot: {
          reads: [
            { Nodes: { tags: ['computer_session'], limit: 20 } },
            { Nodes: { tags: ['inbox', 'status:pending'], limit: 20 } },
          ],
        },
      },
      opts,
    );
    const snap = isObj(result['Snapshot']) ? result['Snapshot'] : {};
    const results = Array.isArray(snap['results']) ? snap['results'] : [];
    const rawSessions = isObj(results[0]) && Array.isArray(results[0]['Nodes']) ? results[0]['Nodes'] : [];
    const rawApprovals = isObj(results[1]) && Array.isArray(results[1]['Nodes']) ? results[1]['Nodes'] : [];
    const { renderBase } = resolveStoreEntry(binding, opts?.storeId);
    const isSafeDirectFrameUrl = (raw: string): boolean => {
      const idx = raw.indexOf(`${STORE_V1}/blobs/`);
      if (idx < 0) return false;
      const prefix = raw.slice(0, idx);
      if (prefix !== '' && !/^(?:\/[A-Za-z0-9._-]+)*\/stores\/[^/?#]+$/.test(prefix)) return false;
      return /^[a-f0-9]{64}(?:[?#].*)?$/i.test(raw.slice(idx + STORE_V1.length + 7));
    };
    const sessions = rawSessions
      .filter((n): n is Record<string, unknown> => isObj(n) && n['deleted'] !== true && isObj(n['body']))
      .map((n) => {
        const b = n['body'] as Record<string, unknown>;
        const sid = asTrim(b['session_id']) || asTrim(n['id']).replace(/^cu:/, '');
        const tainted = b['tainted'] === true;
        const blobSha = asTrim(b['latest_frame_blob_id']);
        const rawFu = asTrim(b['frame_url']);
        const frameUrl = tainted
          ? undefined
          : /^[a-f0-9]{64}$/i.test(blobSha)
            ? `${renderBase}${STORE_V1}/blobs/${encodeURIComponent(blobSha)}`
            : (rawFu && isSafeDirectFrameUrl(rawFu) ? rawFu : undefined);
        return {
          ...b,
          session_id: sid,
          ...(frameUrl ? { frame_url: frameUrl } : { frame_url: '' }),
        };
      });
    const approvals = rawApprovals
      .filter((n): n is Record<string, unknown> => {
        if (!isObj(n) || n['deleted'] === true || !isObj(n['body'])) return false;
        const b = n['body'] as Record<string, unknown>;
        const kindTag = asTrim(b['inbox_kind']) || asTrim(b['kind']);
        return kindTag === 'computer_approval' || kindTag === 'computer_use' || 'approval_id' in b || 'session_id' in b;
      })
      .map((n) => {
        const b = n['body'] as Record<string, unknown>;
        return {
          ...b,
          approval_id: asTrim(b['approval_id']) || asTrim(n['id']),
          node_version: isSafeInt(n['version']) ? n['version'] : 0,
        };
      });
    return { sessions, approvals };
  }
  if (kind === 'approve' || kind === 'deny') {
    const id = asTrim(args['id']) || asTrim(args['approval_id']) || asTrim(args['request_id']);
    if (!id) throw Object.assign(new Error('Missing approval id'), { status: 400 });
    const ver = isSafeInt(args['node_version']) ? args['node_version'] : undefined;
    const out = await respondApprovalDirect(client, binding, {
      id,
      decision: kind === 'approve' ? 'allow_once' : 'deny',
      ...(ver !== undefined ? { nodeVersion: ver } : {}),
      ...(opts?.storeId ? { storeId: opts.storeId } : {}),
      ...(opts?.signal ? { signal: opts.signal } : {}),
    });
    if (!out.ok) {
      throw Object.assign(new Error(out.message ?? 'Approval failed'), { status: out.status, ...(out.code ? { code: out.code } : {}) });
    }
    return { ok: true, id, decision: kind, headSeq: out.headSeq };
  }
  const door: 'read' | 'two_way' | 'one_way' =
    kind === 'refresh_frame' || kind === 'a11y' ? 'read' : kind === 'stop_session' ? 'one_way' : 'two_way';
  const { result } = await dispatchAgentCommand(client, binding, {
    op: `computer.${kind}`,
    door,
    params: args,
    ...(opts?.storeId ? { storeId: opts.storeId } : {}),
    ...(opts?.signal ? { signal: opts.signal } : {}),
  });
  return result;
}

// ---------------------------------------------------------------------------
// RC S8b: Lazy Direct-Store POST /api/v1/* ReadCache Runtime
// ---------------------------------------------------------------------------

export interface V1ReadCacheBucketInfo {
  readonly id: string;
  readonly ep: number;
  readonly uid: string | null;
  readonly sv: number | null;
  readonly vs: string | null;
  readonly ut: boolean;
  readonly re: string;
  readonly sq: number;
}

export type V1ReadCacheHostTuple<B extends V1ReadCacheBucketInfo = V1ReadCacheBucketInfo> = readonly [
  org: string,
  bp: string,
  state: () => readonly [def: string, dead: boolean, gep: number, mainL1Size: number, max1: number, maxL1Bytes: number, maxE: number],
  /** Shared counters `[h1, c1, h2, n3, n2, jn, pw, ev, l1Bytes, v1L1Count]`. */
  counters: number[],
  onl: () => boolean,
  send: ReadCacheTransport,
  passU: (u: string) => string,
  l2Of: (sid: string) => OfflineCache | null,
  bktInfo: (sid?: string | null) => B,
  syncFence: (
    f: { readonly storeId?: string; readonly storeUid?: string | null; readonly schemaVersion?: number | null; readonly skipL2?: boolean },
    etTok?: boolean,
  ) => boolean,
  bindV: (b: B, vs: string) => void,
  p0d: (d: number) => void,
  enq: (k: string | null, f: () => void | Promise<void>) => () => void,
  purgeAuth: () => Promise<void>,
  mDeg: (r: string) => void,
  evictMainOne: () => boolean,
  initialBases: ReadCacheStoreBasesInput,
];

export interface V1ReadCacheRuntime {
  /** `setStoreBases` */
  b(bases: ReadCacheStoreBasesInput): void;
  /** `request` */
  r(input: string, init?: RequestInit): Promise<Response>;
  /** `applyStoreEvents` */
  e(input: ApplyStoreEventsInput, opts?: ApplyStoreEventsOptions): ApplyStoreEventsResult | null;
  /** `seedIncomingTrees` */
  t(
    result: IncomingTreesResultLike,
    query: IncomingTreesQueryLike,
    opts?: SeedIncomingTreesOptions,
  ): Promise<SeedIncomingTreesOutcome>;
  /** `evictOne` */
  v(): boolean;
  /** `stripNode` */
  n(nodeId: string): void;
  /** `onDisconnect` */
  d(storeId?: string): void;
  /** `onReset` */
  k(storeId: string): void;
  /** `onWipe` */
  w(): void;
}

type V1Endpoint = 'read' | 'query' | 'table_revs' | 'commit';

interface V1BaseEntry {
  readonly storeId: string;
  readonly origin: string;
  readonly path: string;
}

interface V1Deps {
  all?: boolean;
  allNodes?: boolean;
  allEdges?: boolean;
  allTables?: boolean;
  nodes?: string[];
  tags?: string[];
  tagPrefixes?: string[];
  edgeKinds?: string[];
  treeRoot?: string;
  edgeSrcs?: string[];
  edgeDsts?: string[];
  tables?: string[];
}

interface V1Entry {
  k: string;
  l2k: string;
  sk: string;
  sid: string;
  d: string;
  uid: string;
  sv: number;
  vs: string;
  et: string;
  dr: number;
  acl: number;
  aclBg: number;
  re: string;
  reGen: number;
  sq: number;
  cGen: number;
  deps: V1Deps;
  t: string;
  j?: JsonValue;
  n: number;
  f2?: boolean;
}

interface V1DirtyMark {
  readonly g: number;
  readonly sq: number;
}

interface V1Bucket {
  id: string;
  re: string;
  reGen: number;
  aclEpoch: number;
  aclBg: number;
  aclCleared: Set<string>;
  sq: number;
  coveredFrom: number;
  confirmed: boolean;
  mf: number;
  cGen: number;
  allCommit: V1DirtyMark | null;
  anyTableCommit: V1DirtyMark | null;
  tableCommit: Map<string, V1DirtyMark>;
  allSeq: number;
  allNodesSeq: number;
  allEdgesSeq: number;
  allTablesSeq: number;
  visSeq: number;
  nodeFloorSeq: number;
  tagFloorSeq: number;
  edgeFloorSeq: number;
  edgeKindFloorSeq: number;
  tableFloorSeq: number;
  nodeSeq: Map<string, number>;
  nodeTags: Map<string, string[]>;
  tagSeq: Map<string, number>;
  edgeSrcSeq: Map<string, number>;
  edgeDstSeq: Map<string, number>;
  edgeKindSeq: Map<string, number>;
  tableSeq: Map<string, number>;
}

const V1_PROTO_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const V1_L2_PFX = 'rc:v1:post:';
const V1_FORCE_HDR = 'x-imp-force-revalidate';
const V1_DEFAULT_PAGE_LIMIT = 100;
const V1_MAX_PAGE_LIMIT = 500;
const V1_DEFAULT_TREE_MAX_NODES = 2_000;
const V1_MAX_TREE_MAX_NODES = 10_000;

const v1BaseHdr = (s?: string, e?: string): Record<string, string> => ({
  'cache-control': 'private, no-cache',
  'content-type': 'application/json; charset=utf-8',
  ...(s ? { 'x-imp-read-cache': s } : {}),
  ...(e ? { etag: e } : {}),
});

const v1EtagHit = (inm: string | null | undefined, et: string): boolean => {
  const w = (s: string) => s.trim().replace(/^W\//i, '');
  const t = w(et);
  return !!inm && t[0] === '"' && (inm.trim() === '*' || (inm.match(/(?:[^",]|"(?:\\.|[^"\\])*")+/g) ?? []).some((s) => w(s) === t));
};

const v1IsNoStore = (r: Response): boolean =>
  /(?:^|,)\s*no-store\b/i.test(r.headers.get('cache-control') ?? '');

function v1UidTrunc(u: string): string {
  return u.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || '0';
}

function v1UidMatches(a: string, b: string, bIsTok = false): boolean {
  if (a === b) return true;
  if (a.length === 12 && b.length > 12 && v1UidTrunc(b) === a) return true;
  if (bIsTok && b.length === 12 && a.length > 12 && v1UidTrunc(a) === b) return true;
  return false;
}

function v1NormTag(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  const trimmed = raw.trim();
  if (!trimmed) return '';
  let out = '';
  let lastDash = false;
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i]!;
    if (/\s/.test(ch)) {
      if (out && !lastDash) {
        out += '-';
        lastDash = true;
      }
      continue;
    }
    const lc = ch.toLowerCase();
    lastDash = lc === '-';
    out += lc;
  }
  return out.replace(/^-+|-+$/g, '');
}

function v1NormTags(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const s = new Set<string>();
  for (const x of raw) {
    const n = v1NormTag(x);
    if (n) s.add(n);
  }
  return [...s].sort();
}

function v1NormEdgeKinds(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  const s = new Set<string>();
  for (const x of raw) {
    if (typeof x === 'string') {
      const t = x.trim();
      if (t) s.add(t);
    }
  }
  return [...s].sort();
}

function v1StripNodePfx(s: string): string {
  const t = s.trim();
  return t.startsWith('node:') ? t.slice(5).trim() : t;
}

function v1CanonicalJson(v: unknown): string {
  if (v === null || typeof v !== 'object') return JSON.stringify(v) ?? 'null';
  if (Array.isArray(v)) {
    return `[${v.map((x) => (x === undefined ? 'null' : v1CanonicalJson(x))).join(',')}]`;
  }
  const obj = v as Record<string, unknown>;
  const keys = Object.keys(obj)
    .filter((k) => !V1_PROTO_KEYS.has(k) && obj[k] !== undefined)
    .sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${v1CanonicalJson(obj[k])}`).join(',')}}`;
}

function v1ClampInt(v: unknown, defVal: number, minVal: number, maxVal: number): number {
  if (typeof v === 'number' && Number.isFinite(v)) {
    const n = Math.trunc(v);
    return Math.max(minVal, Math.min(maxVal, n));
  }
  return defVal;
}

function v1NormExclusion(raw: unknown): Record<string, unknown> | undefined {
  if (!isObj(raw)) return undefined;
  const ex = v1NormTags(raw['exclude_tags']);
  const cex = v1NormTags(raw['conditional_exclude_tags']);
  const un = v1NormTag(raw['unless_tag']);
  if (!ex.length && !cex.length && !un) return undefined;
  const out: Record<string, unknown> = {};
  if (ex.length) out['exclude_tags'] = ex;
  if (cex.length) out['conditional_exclude_tags'] = cex;
  if (un) out['unless_tag'] = un;
  return out;
}

/**
 * Normalizes a single `POST /api/v1/query` `{ op: 'incoming_tree', ... }` payload so
 * standalone calls and `seedIncomingTrees` produce byte-identical canonical cache keys
 * regardless of JSON key order or omitted default fields.
 */
export function normalizeIncomingTreeRequest(
  query: Record<string, unknown>,
  opts?: { readonly fields?: readonly string[] | undefined; readonly max_body_bytes?: number | null | undefined },
): Record<string, unknown> | null {
  const rootId = asTrim(query['root_id']);
  if (!rootId) return null;
  const edgeKinds = v1NormEdgeKinds(query['edge_kinds']);
  const exclusion = v1NormExclusion(query['exclusion']);
  const beforeTs = typeof query['before_ts'] === 'number' && Number.isSafeInteger(query['before_ts'])
    ? query['before_ts']
    : undefined;
  const rawBeforeId = asTrim(query['before_id']);
  const beforeId = beforeTs !== undefined && rawBeforeId ? rawBeforeId : undefined;
  const limit = v1ClampInt(query['limit'], V1_DEFAULT_PAGE_LIMIT, 1, V1_MAX_PAGE_LIMIT);
  const maxNodes = v1ClampInt(query['max_nodes'], V1_DEFAULT_TREE_MAX_NODES, 1, V1_MAX_TREE_MAX_NODES);
  const includeTagEntries = query['include_tag_entries'] === true;

  const q: Record<string, unknown> = {
    root_id: rootId,
    limit,
    max_nodes: maxNodes,
  };
  if (edgeKinds.length) q['edge_kinds'] = edgeKinds;
  if (exclusion) q['exclusion'] = exclusion;
  if (beforeTs !== undefined) q['before_ts'] = beforeTs;
  if (beforeId) q['before_id'] = beforeId;
  if (includeTagEntries) q['include_tag_entries'] = true;

  const req: Record<string, unknown> = { op: 'incoming_tree', query: q };
  const fields = Array.isArray(opts?.fields)
    ? opts.fields.filter((f): f is string => typeof f === 'string')
    : [];
  if (fields.length) req['fields'] = fields;
  if (typeof opts?.max_body_bytes === 'number' && Number.isSafeInteger(opts.max_body_bytes) && opts.max_body_bytes >= 0) {
    req['max_body_bytes'] = opts.max_body_bytes;
  }
  return req;
}

function v1HasAfterCursor(read: unknown): boolean {
  if (read === 'AfterCursor') return true;
  if (!isObj(read)) return false;
  if ('AfterCursor' in read) return true;
  const snap = read['Snapshot'];
  if (isObj(snap) && Array.isArray(snap['reads'])) {
    return snap['reads'].some((sub) => v1HasAfterCursor(sub));
  }
  return false;
}

function v1AddUniq(list: string[] | undefined, val: string): string[] {
  const arr = list ?? [];
  if (val && !arr.includes(val)) arr.push(val);
  return arr;
}

function v1AddMany(list: string[] | undefined, vals: readonly string[]): string[] {
  let arr = list ?? [];
  for (const v of vals) {
    if (v) arr = v1AddUniq(arr, v);
  }
  return arr;
}

function v1CollectReadDeps(read: unknown, deps: V1Deps): void {
  if (typeof read === 'string') {
    if (read === 'HeadSeq' || read === 'SyncMeta' || read === 'AfterCursor') deps.all = true;
    return;
  }
  if (!isObj(read)) {
    deps.all = true;
    return;
  }
  if (isObj(read['Node'])) {
    const id = asTrim(read['Node']['id']);
    if (id) deps.nodes = v1AddUniq(deps.nodes, id);
    else deps.allNodes = true;
    return;
  }
  if (isObj(read['Nodes'])) {
    const n = read['Nodes'];
    const req = v1NormTags(n['tags']);
    const any = v1NormTags(n['any_tags']);
    const ex = v1NormTags(n['exclude_tags']);
    if (!req.length && !any.length) {
      deps.allNodes = true;
    } else {
      deps.tags = v1AddMany(deps.tags, [...req, ...any, ...ex]);
    }
    return;
  }
  if (isObj(read['TagCounts'])) {
    const pfx = v1NormTag(read['TagCounts']['prefix']);
    if (pfx) deps.tagPrefixes = v1AddUniq(deps.tagPrefixes, pfx);
    else deps.allNodes = true;
    return;
  }
  if (isObj(read['NodeTagEntries'])) {
    const nte = read['NodeTagEntries'];
    const id = asTrim(nte['id']);
    const tag = v1NormTag(nte['tag']);
    if (id) deps.nodes = v1AddUniq(deps.nodes, id);
    else if (tag) deps.tags = v1AddUniq(deps.tags, tag);
    else deps.allNodes = true;
    return;
  }
  if (isObj(read['Edges'])) {
    const ed = read['Edges'];
    const src = v1StripNodePfx(asStr(ed['src']));
    const dst = v1StripNodePfx(asStr(ed['dst']));
    const kind = asTrim(ed['kind']);
    if (src) {
      deps.edgeSrcs = v1AddUniq(deps.edgeSrcs, src);
      deps.nodes = v1AddUniq(deps.nodes, src);
    }
    if (dst) {
      deps.edgeDsts = v1AddUniq(deps.edgeDsts, dst);
      deps.nodes = v1AddUniq(deps.nodes, dst);
    }
    if (kind) deps.edgeKinds = v1AddUniq(deps.edgeKinds, kind);
    if (!src && !dst) deps.allEdges = true;
    return;
  }
  if (isObj(read['TableGet'])) {
    const tbl = asTrim(read['TableGet']['table']);
    if (tbl) deps.tables = v1AddUniq(deps.tables, tbl);
    else deps.allTables = true;
    return;
  }
  if (isObj(read['TableQuery'])) {
    const tbl = asTrim(read['TableQuery']['table']);
    if (tbl) deps.tables = v1AddUniq(deps.tables, tbl);
    else deps.allTables = true;
    return;
  }
  if (isObj(read['Snapshot']) && Array.isArray(read['Snapshot']['reads'])) {
    for (const sub of read['Snapshot']['reads']) v1CollectReadDeps(sub, deps);
    return;
  }
  deps.all = true;
}

function v1ExtractRequestDeps(ep: V1Endpoint, body: Record<string, unknown>): V1Deps {
  const deps: V1Deps = {};
  if (ep === 'table_revs') {
    const tbls = Array.isArray(body['tables'])
      ? body['tables'].filter((x): x is string => typeof x === 'string' && !!x.trim()).map((x) => x.trim())
      : [];
    if (tbls.length) deps.tables = [...new Set(tbls)];
    else deps.allTables = true;
    return deps;
  }
  if (ep === 'read') {
    const op = asTrim(body['op']);
    if (op === 'table_revs') {
      return v1ExtractRequestDeps('table_revs', body);
    }
    if (op === 'try_read_table') {
      const spec = body['spec'];
      if (isObj(spec) && asTrim(spec['name'])) deps.tables = v1AddUniq(deps.tables, asTrim(spec['name']));
      v1CollectReadDeps(body['read'], deps);
      return deps;
    }
    v1CollectReadDeps(body['read'] ?? body, deps);
    return deps;
  }
  if (ep === 'query') {
    const op = asTrim(body['op']);
    const q = isObj(body['query']) ? body['query'] : {};
    if (op === 'tagged_page') {
      const primary = v1NormTag(q['tag']);
      if (!primary) {
        deps.allNodes = true;
      } else {
        deps.tags = v1AddUniq(deps.tags, primary);
        deps.tags = v1AddMany(deps.tags, v1NormTags(q['require_tags']));
      }
      const ex = isObj(q['exclusion']) ? q['exclusion'] : null;
      if (ex) {
        deps.tags = v1AddMany(deps.tags, v1NormTags(ex['exclude_tags']));
        deps.tags = v1AddMany(deps.tags, v1NormTags(ex['conditional_exclude_tags']));
        const un = v1NormTag(ex['unless_tag']);
        if (un) deps.tags = v1AddUniq(deps.tags, un);
      }
      if (q['include_out_edges'] === true) deps.allEdges = true;
      const exKinds = v1NormEdgeKinds(q['exclude_out_edge_kinds']);
      if (exKinds.length) {
        deps.edgeKinds = v1AddMany(deps.edgeKinds, exKinds);
        deps.allNodes = true;
      }
      if (Array.isArray(q['exclude_out_edge_to_tagged']) && q['exclude_out_edge_to_tagged'].length) {
        for (const f of q['exclude_out_edge_to_tagged']) {
          if (!isObj(f)) continue;
          deps.edgeKinds = v1AddMany(deps.edgeKinds, v1NormEdgeKinds(f['kinds']));
          deps.tags = v1AddMany(deps.tags, v1NormTags(f['target_any_tags']));
          deps.tags = v1AddMany(deps.tags, v1NormTags(f['target_exclude_tags']));
        }
        deps.allNodes = true;
      }
      if (isObj(q['incoming_summary'])) {
        const inc = q['incoming_summary'];
        const ik = v1NormEdgeKinds(inc['edge_kinds']);
        if (ik.length) deps.edgeKinds = v1AddMany(deps.edgeKinds, ik);
        else deps.allEdges = true;
        const iex = isObj(inc['exclusion']) ? inc['exclusion'] : null;
        if (iex) {
          deps.tags = v1AddMany(deps.tags, v1NormTags(iex['exclude_tags']));
          deps.tags = v1AddMany(deps.tags, v1NormTags(iex['conditional_exclude_tags']));
          const un = v1NormTag(iex['unless_tag']);
          if (un) deps.tags = v1AddUniq(deps.tags, un);
        }
      }
      return deps;
    }
    if (op === 'incoming_tree') {
      const rootId = v1StripNodePfx(asStr(q['root_id']));
      if (rootId) {
        deps.treeRoot = rootId;
        deps.nodes = v1AddUniq(deps.nodes, rootId);
      } else {
        deps.allNodes = true;
        deps.allEdges = true;
      }
      const ek = v1NormEdgeKinds(q['edge_kinds']);
      if (ek.length) deps.edgeKinds = ek;
      const ex = isObj(q['exclusion']) ? q['exclusion'] : null;
      if (ex) {
        deps.tags = v1AddMany(deps.tags, v1NormTags(ex['exclude_tags']));
        deps.tags = v1AddMany(deps.tags, v1NormTags(ex['conditional_exclude_tags']));
        const un = v1NormTag(ex['unless_tag']);
        if (un) deps.tags = v1AddUniq(deps.tags, un);
      }
      return deps;
    }
    if (op === 'active_nodes_page') {
      deps.allNodes = true;
      return deps;
    }
  }
  deps.all = true;
  return deps;
}

function v1ExtractResponseNodes(
  val: unknown,
  out: Set<string>,
  nodeTagsOut?: Map<string, string[]>,
  cap = 2_048,
): void {
  if (out.size >= cap || !isObj(val)) return;
  const recordNode = (n: Record<string, unknown>): void => {
    const id = asTrim(n['id']);
    if (!id) return;
    out.add(id);
    if (nodeTagsOut && Array.isArray(n['tags']) && n['tags'].every((x) => typeof x === 'string')) {
      nodeTagsOut.delete(id);
      nodeTagsOut.set(id, v1NormTags(n['tags']));
      while (nodeTagsOut.size > 4_096) {
        const old = nodeTagsOut.keys().next().value as string | undefined;
        if (!old) break;
        nodeTagsOut.delete(old);
      }
    }
  };
  const res = 'result' in val ? val['result'] : val;
  if (Array.isArray(res)) {
    for (const item of res) {
      if (out.size >= cap) break;
      if (isObj(item)) recordNode(item);
    }
    return;
  }
  if (!isObj(res)) return;
  if (isObj(res['Node'])) recordNode(res['Node']);
  if (Array.isArray(res['Nodes'])) {
    for (const n of res['Nodes']) {
      if (out.size >= cap) break;
      if (isObj(n)) recordNode(n);
    }
  }
  if (Array.isArray(res['items'])) {
    for (const it of res['items']) {
      if (out.size >= cap) break;
      if (!isObj(it)) continue;
      if (isObj(it['node'])) recordNode(it['node']);
      else recordNode(it);
      if (isObj(it['edge'])) {
        const s = v1StripNodePfx(asStr(it['edge']['src']));
        const d = v1StripNodePfx(asStr(it['edge']['dst']));
        if (s && out.size < cap) out.add(s);
        if (d && out.size < cap) out.add(d);
      }
    }
  }
  if (isObj(res['Snapshot']) && Array.isArray(res['Snapshot']['results'])) {
    for (const sub of res['Snapshot']['results']) v1ExtractResponseNodes(sub, out, nodeTagsOut, cap);
  }
}

function v1MergeResponseMembers(base: V1Deps, body: unknown, nodeTagsOut?: Map<string, string[]>): V1Deps {
  const members = new Set<string>(base.nodes ?? []);
  v1ExtractResponseNodes(body, members, nodeTagsOut, 2_048);
  if (!members.size) return base;
  return { ...base, nodes: [...members] };
}

function v1LruBump(map: Map<string, number>, key: string, seq: number, cap: number, onFloor: (f: number) => void): void {
  const prev = map.get(key) ?? 0;
  const next = Math.max(prev, seq);
  map.delete(key);
  map.set(key, next);
  while (map.size > cap) {
    const oldest = map.entries().next().value as [string, number] | undefined;
    if (!oldest) break;
    map.delete(oldest[0]);
    onFloor(oldest[1]);
  }
}

function v1ParseHeaderInt(h: Headers, name: string): number | null {
  const raw = h.get(name)?.trim() ?? '';
  if (!/^\d+$/.test(raw)) return null;
  const n = Number(raw);
  return Number.isSafeInteger(n) && n >= 0 ? n : null;
}

function v1ExtractTableOp(op: unknown): Record<string, unknown> | null {
  if (!isObj(op)) return null;
  for (const k of ['TablePut', 'TableUpdate', 'TablePatch', 'TableDelete']) {
    if (isObj(op[k])) return op[k] as Record<string, unknown>;
  }
  return op;
}

function v1IsReadMarkersOnlyCommit(rawBody: unknown): boolean {
  if (typeof rawBody !== 'string') return false;
  try {
    const parsed = JSON.parse(rawBody) as { ops?: unknown[] };
    const ops = Array.isArray(parsed?.ops) ? parsed.ops.map(v1ExtractTableOp) : [];
    return ops.length > 0 && ops.every((op) => op?.['table'] === 'ui_read_markers');
  } catch {
    return false;
  }
}

function v1StripNodeFromJson(payload: JsonValue, nodeId: string): { changed: boolean; next: JsonValue } {
  if (!isObj(payload) || !isObj(payload['result'])) return { changed: false, next: payload };
  const res = payload['result'] as Record<string, JsonValue>;
  let changed = false;
  const nextRes: Record<string, JsonValue> = { ...res };
  if (Array.isArray(res['items'])) {
    const filtered = res['items'].filter((it) => {
      if (!isObj(it)) return true;
      if (isObj(it['node']) && it['node']['id'] === nodeId) return false;
      return it['id'] !== nodeId;
    });
    if (filtered.length !== res['items'].length) {
      nextRes['items'] = filtered;
      changed = true;
    }
  }
  if (isObj(res['Node']) && res['Node']['id'] === nodeId) {
    nextRes['Node'] = null;
    changed = true;
  }
  if (Array.isArray(res['Nodes'])) {
    const filtered = res['Nodes'].filter((n) => !(isObj(n) && n['id'] === nodeId));
    if (filtered.length !== res['Nodes'].length) {
      nextRes['Nodes'] = filtered;
      changed = true;
    }
  }
  return changed ? { changed: true, next: { ...(payload as Record<string, JsonValue>), result: nextRes } } : { changed: false, next: payload };
}

function v1EncodeL2Payload(
  dom: string,
  vs: string,
  et: string,
  acl: number,
  sq: number,
  sv: number,
  uid: string,
  deps: V1Deps,
  bodyJson: JsonValue,
  re: string,
): JsonValue {
  return [dom, vs, et, acl, sq, sv, uid, deps as unknown as JsonValue, bodyJson, 'v1', re] as unknown as JsonValue;
}

function v1SeedQhash(kind: string, rootId: string, version: number, asOfSeq: number): string {
  const input = `${kind}\0${rootId}\0${version}\0${asOfSeq}`;
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b1;
  for (let i = 0; i < input.length; i++) {
    const c = input.charCodeAt(i);
    h1 = Math.imul(h1 ^ c, 0x01000193);
    h2 = Math.imul(h2 ^ ((c + i) & 0xffff), 0x85ebca6b);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 0x85ebca6b);
  h2 = Math.imul(h2 ^ (h2 >>> 13), 0xc2b2ae35);
  return `${(h1 >>> 0).toString(16).padStart(8, '0')}${(h2 >>> 0).toString(16).padStart(8, '0')}`;
}

function v1IsSeedEntry(e: Pick<V1Entry, 'd' | 'et'> | null | undefined): boolean {
  return !!e && (e.d === 'seed' || e.et.startsWith('W/"seed:'));
}

function v1HasProjection(
  fields?: readonly string[],
  maxBodyBytes?: number | null,
): boolean {
  if (Array.isArray(fields) && fields.some((f) => typeof f === 'string' && f.trim().length > 0)) return true;
  return typeof maxBodyBytes === 'number' && Number.isSafeInteger(maxBodyBytes) && maxBodyBytes >= 0;
}

function v1ReadCommitSeq(r: Response): Promise<number> {
  const hdrSeq = v1ParseHeaderInt(r.headers, 'x-imp-store-seq');
  if (hdrSeq !== null && hdrSeq > 0) return Promise.resolve(hdrSeq);
  if (r.status < 200 || r.status >= 300 || r.status === 204 || !/json/i.test(r.headers.get('content-type') ?? '')) {
    return Promise.resolve(0);
  }
  return r.clone().json().then((j: unknown) => {
    if (!isObj(j)) return 0;
    const s = j['seq'] ?? j['head_seq'] ?? j['as_of_seq'];
    return isSafeInt(s) && s > 0 ? s : 0;
  }).catch(() => 0);
}

export function _rcV1<B extends V1ReadCacheBucketInfo>(hostArgs: V1ReadCacheHostTuple<B>): V1ReadCacheRuntime {
  const [
    org,
    bp,
    getState,
    counts,
    onl,
    send,
    passU,
    l2Of,
    bktInfo,
    syncFence,
    bindV,
    p0d,
    enq,
    purgeAuth,
    mDeg,
    evictMainOne,
    initialBases,
  ] = hostArgs;
  const bindViewer = (sid: string, vs: string): void => bindV(bktInfo(sid), vs);
  const [, , , , max1, maxL1Bytes, maxE] = getState();
  const def = (): string => getState()[0];
  const dead = (): boolean => getState()[1];
  const gep = (): number => getState()[2];
  const l1Bytes = (): number => counts[8]!;
  const l1Count = (): number => getState()[3] + counts[9]!;
  const l1Adj = (db: number, dc: number): void => {
    counts[8] = counts[8]! + db;
    counts[9] = counts[9]! + dc;
  };
  const inc = (idx: number): void => {
    counts[idx] = counts[idx]! + 1;
  };
  const bases: V1BaseEntry[] = [];
  const v1l1 = new Map<string, V1Entry>();
  const vbks = new Map<string, V1Bucket>();
  const fly = new Map<
    string,
    {
      p: Promise<readonly [number, string, HeadersInit, string | ArrayBuffer | null, string, boolean]>;
      ac: AbortController;
      w: number;
    }
  >();

  const mkBucket = (sid: string): V1Bucket => ({
    id: sid,
    re: '',
    reGen: 0,
    aclEpoch: 0,
    aclBg: 0,
    aclCleared: new Set(),
    sq: 0,
    coveredFrom: Infinity,
    confirmed: false,
    mf: 0,
    cGen: 0,
    allCommit: null,
    anyTableCommit: null,
    tableCommit: new Map(),
    allSeq: 0,
    allNodesSeq: 0,
    allEdgesSeq: 0,
    allTablesSeq: 0,
    visSeq: 0,
    nodeFloorSeq: 0,
    tagFloorSeq: 0,
    edgeFloorSeq: 0,
    edgeKindFloorSeq: 0,
    tableFloorSeq: 0,
    nodeSeq: new Map(),
    nodeTags: new Map(),
    tagSeq: new Map(),
    edgeSrcSeq: new Map(),
    edgeDstSeq: new Map(),
    edgeKindSeq: new Map(),
    tableSeq: new Map(),
  });

  const vbkt = (sid?: string | null): V1Bucket => {
    const id = (sid ?? '').trim() || def();
    let b = vbks.get(id);
    if (!b) vbks.set(id, (b = mkBucket(id)));
    return b;
  };

  const sweepCommits = (vb: V1Bucket, clearInf = false): void => {
    if (vb.mf > 0) return;
    if (vb.allCommit && (vb.allCommit.sq <= vb.sq || (clearInf && vb.allCommit.sq === Infinity))) vb.allCommit = null;
    if (vb.anyTableCommit && (vb.anyTableCommit.sq <= vb.sq || (clearInf && vb.anyTableCommit.sq === Infinity))) vb.anyTableCommit = null;
    for (const [tb, mk] of [...vb.tableCommit]) {
      if (mk.sq <= vb.sq || (clearInf && mk.sq === Infinity)) vb.tableCommit.delete(tb);
    }
  };

  const delV1 = (k: string): void => {
    const e = v1l1.get(k);
    if (e) {
      v1l1.delete(k);
      l1Adj(-e.n, -1);
    }
  };

  const evictOne = (): boolean => {
    const k = v1l1.keys().next().value as string | undefined;
    if (!k) return false;
    delV1(k);
    inc(7);
    return true;
  };

  const putV1 = (e: V1Entry): boolean => {
    delV1(e.k);
    if (dead() || !maxE || e.n > max1 || e.n > maxL1Bytes) return false;
    while (l1Count() > 0 && (l1Bytes() + e.n > maxL1Bytes || l1Count() >= maxE)) {
      if (!evictOne() && !evictMainOne()) break;
    }
    if (l1Bytes() + e.n > maxL1Bytes || l1Count() >= maxE) return false;
    v1l1.set(e.k, e);
    l1Adj(e.n, 1);
    return true;
  };

  const touchV1 = (e: V1Entry): void => {
    if (v1l1.has(e.k)) {
      v1l1.delete(e.k);
      v1l1.set(e.k, e);
    }
  };

  const clearStoreV1 = (sid: string): void => {
    const pfx = `${sid}\0`;
    for (const k of [...v1l1.keys()]) {
      if (k.startsWith(pfx)) delV1(k);
    }
    vbks.delete(sid);
  };

  const okFence = (b: V1ReadCacheBucketInfo, e: { uid: string; sv: number; vs: string }): boolean =>
    (!b.uid || (!!e.uid && v1UidMatches(e.uid, b.uid, b.ut))) &&
    (!b.sv || !e.sv || e.sv === b.sv) &&
    (!b.vs || !e.vs || e.vs === b.vs);

  const isPreRst = (vb: V1Bucket, e: V1Entry): boolean =>
    e.reGen < vb.reGen || (!!vb.re && e.re !== vb.re);

  const isAclBlocked = (vb: V1Bucket, e: V1Entry): boolean =>
    e.aclBg < vb.aclBg;

  const isDepsStale = (vb: V1Bucket, e: V1Entry): boolean => {
    const sq = e.sq;
    const cg = e.cGen;
    const d = e.deps;
    if (vb.allSeq > sq || (vb.allCommit && vb.allCommit.g > cg)) return true;
    if (d.all) {
      if (vb.allNodesSeq > sq || vb.allEdgesSeq > sq || vb.allTablesSeq > sq) return true;
      if (vb.anyTableCommit && vb.anyTableCommit.g > cg) return true;
    }
    if (d.allNodes && vb.allNodesSeq > sq) return true;
    if (d.allEdges && vb.allEdgesSeq > sq) return true;
    if (d.allTables && (vb.allTablesSeq > sq || (vb.anyTableCommit && vb.anyTableCommit.g > cg))) return true;
    if (vb.visSeq > sq && (d.all || d.allNodes || d.allEdges || d.treeRoot || d.nodes?.length || d.tags?.length || d.tagPrefixes?.length)) {
      return true;
    }
    if (d.nodes?.length) {
      if (vb.nodeFloorSeq > sq) return true;
      for (const id of d.nodes) {
        if ((vb.nodeSeq.get(id) ?? 0) > sq) return true;
      }
    }
    if (d.tags?.length) {
      if (vb.tagFloorSeq > sq) return true;
      for (const t of d.tags) {
        if ((vb.tagSeq.get(t) ?? 0) > sq) return true;
      }
    }
    if (d.tagPrefixes?.length) {
      if (vb.tagFloorSeq > sq) return true;
      for (const [t, s] of vb.tagSeq) {
        if (s > sq && d.tagPrefixes.some((p) => t.startsWith(p))) return true;
      }
    }
    const edgeKindChanged = (): boolean => {
      if (!d.edgeKinds?.length) return vb.allEdgesSeq > sq;
      if (vb.edgeKindFloorSeq > sq) return true;
      return d.edgeKinds.some((k) => (vb.edgeKindSeq.get(k) ?? 0) > sq);
    };
    if (d.treeRoot) {
      if (edgeKindChanged()) {
        if (vb.edgeFloorSeq > sq) return true;
        if ((vb.edgeDstSeq.get(d.treeRoot) ?? 0) > sq) return true;
        if (d.nodes?.some((id) => (vb.edgeDstSeq.get(id) ?? 0) > sq || (vb.edgeSrcSeq.get(id) ?? 0) > sq)) {
          return true;
        }
      }
    } else if (d.edgeSrcs?.length || d.edgeDsts?.length) {
      if (edgeKindChanged()) {
        if (vb.edgeFloorSeq > sq) return true;
        if (d.edgeSrcs?.some((id) => (vb.edgeSrcSeq.get(id) ?? 0) > sq)) return true;
        if (d.edgeDsts?.some((id) => (vb.edgeDstSeq.get(id) ?? 0) > sq)) return true;
      }
    } else if (d.edgeKinds?.length && edgeKindChanged()) {
      return true;
    }
    if (d.tables?.length) {
      if (vb.tableFloorSeq > sq) return true;
      for (const tb of d.tables) {
        if ((vb.tableSeq.get(tb) ?? 0) > sq || (vb.tableCommit.get(tb)?.g ?? 0) > cg) return true;
      }
    }
    return false;
  };

  const isV1Fresh = (b: V1ReadCacheBucketInfo, vb: V1Bucket, e: V1Entry): boolean =>
    okFence(b, e) &&
    vb.confirmed &&
    vb.mf === 0 &&
    !isPreRst(vb, e) &&
    !isAclBlocked(vb, e) &&
    (vb.aclEpoch === 0 || e.acl >= vb.aclEpoch) &&
    e.sq >= vb.coveredFrom &&
    !isDepsStale(vb, e);

  const v1RespHeaders = (src: string | undefined, e: V1Entry, seqOverride?: number): Record<string, string> => ({
    ...v1BaseHdr(src, e.et),
    ...(e.re ? { 'x-imp-rev-epoch': e.re } : {}),
    ...(e.uid ? { 'x-imp-store-uid': e.uid } : {}),
    ...(e.sv > 0 ? { 'x-imp-store-schema-version': String(e.sv) } : {}),
    'x-imp-store-seq': String(seqOverride ?? e.sq),
  });

  const saveV1L2 = (b: V1ReadCacheBucketInfo, vb: V1Bucket, e: V1Entry): void => {
    const gp = gep();
    const bep = b.ep;
    const sid = e.sid;
    if (vb.aclBg > 0 && e.aclBg === vb.aclBg) vb.aclCleared.add(e.l2k);
    if (dead() || !l2Of(sid)) return;
    enq(`${e.k}:v1p`, async () => {
      const c = l2Of(sid);
      const curB = bktInfo(sid);
      if (!c || dead() || gep() !== gp || curB.ep !== bep || !okFence(curB, e) || isPreRst(vb, e)) return;
      try {
        const j = e.j !== undefined ? e.j : (e.j = JSON.parse(e.t) as JsonValue);
        const ok = await c.putPage({
          key: e.l2k,
          scopeKey: e.sk,
          kind: 'read_cache',
          payload: v1EncodeL2Payload(e.d, e.vs, e.et, e.acl, e.sq, e.sv, e.uid, e.deps, j, e.re),
          storeUid: curB.ut ? null : (e.uid || curB.uid),
          ...(e.sv > 0 ? { schemaVersion: e.sv } : {}),
          asOfSeq: e.sq,
          etag: e.et,
          domainRev: e.dr,
          ...(e.re ? { revEpoch: e.re } : {}),
        });
        if (ok) inc(6);
        else if (c.storageDegraded) mDeg('read_cache');
      } catch {
        mDeg('read_cache');
      }
    });
  };

  const parseV1L2 = (
    sid: string,
    l1k: string,
    l2k: string,
    sk: string,
    fallbackDeps: V1Deps,
    b: V1ReadCacheBucketInfo,
    vb: V1Bucket,
    rec: CachedPageRecord | null,
  ): V1Entry | null => {
    const a = rec?.payload;
    if (!rec || !Array.isArray(a) || a.length < 11 || a[9] !== 'v1') return null;
    const dom = asStr(a[0]);
    const vs = asStr(a[1]);
    const et = asStr(a[2]);
    const acl = isSafeInt(a[3]) ? a[3] : 0;
    const sq = isSafeInt(a[4]) ? a[4] : rec.asOfSeq;
    const sv = isSafeInt(a[5]) && a[5] > 0 ? a[5] : rec.schemaVersion;
    const pe = parseDomainRevEtag(et);
    const uid = asTrim(a[6]) || rec.storeUid || pe?.storeUid || '';
    const deps = isObj(a[7]) ? (a[7] as unknown as V1Deps) : fallbackDeps;
    const j = (a[8] ?? null) as JsonValue;
    const re = asTrim(a[10]) || rec.revEpoch || '';
    if (!dom || !et) return null;
    const t = JSON.stringify(j);
    const e: V1Entry = {
      k: l1k,
      l2k,
      sk,
      sid,
      d: dom,
      uid,
      sv,
      vs: vs || pe?.viewerScope || '',
      et,
      dr: pe?.domainRev ?? (rec.domainRev ?? 0),
      acl: acl || (pe?.viewerRev ?? 0),
      aclBg: vb.aclBg === 0 || vb.aclCleared.has(l2k) ? vb.aclBg : -1,
      re,
      reGen: vb.reGen,
      sq,
      cGen: 0,
      deps,
      t,
      j,
      n: utf8ByteLength(t),
      f2: true,
    };
    return okFence(b, e) ? e : null;
  };

  const matchV1Url = (
    input: string,
  ): { readonly storeId: string; readonly ep: V1Endpoint; readonly sendUrl: string; readonly isCrossOrigin: boolean } | null => {
    let u: URL;
    try {
      u = new URL(input, org);
    } catch {
      return null;
    }
    const pClean = u.pathname.replace(/\/+$/, '');
    const suffix = `${STORE_V1}/`;
    const idx = pClean.lastIndexOf(suffix);
    if (idx < 0) return null;
    const epRaw = pClean.slice(idx + suffix.length);
    if (epRaw !== 'read' && epRaw !== 'query' && epRaw !== 'table_revs' && epRaw !== 'commit') return null;
    const prefix = pClean.slice(0, idx);

    for (const base of bases) {
      if (u.origin === base.origin && prefix === base.path) {
        return { storeId: base.storeId, ep: epRaw, sendUrl: input, isCrossOrigin: u.origin !== org };
      }
    }

    if (u.origin !== org) return null;
    const abs = /^https?:\/\//i.test(input);
    let relPrefix = prefix;
    if (bp) {
      if (prefix === bp) {
        relPrefix = '';
      } else if (prefix.startsWith(`${bp}/`)) {
        relPrefix = prefix.slice(bp.length);
      } else if (abs || (prefix !== '' && !prefix.startsWith('/stores/'))) {
        return null;
      }
    }
    if (relPrefix === '') {
      const storeId = (u.searchParams.get('store_id') ?? '').trim() || def();
      return { storeId, ep: epRaw, sendUrl: passU(input), isCrossOrigin: false };
    }
    const sm = /^\/stores\/([^/]+)$/.exec(relPrefix);
    if (sm) {
      let sid = '';
      try {
        sid = decodeURIComponent(sm[1]!).trim();
      } catch {
        return null;
      }
      if (!sid) return null;
      const sendUrl =
        bp && !abs && u.pathname.startsWith('/stores/') && passU('/api/') !== '/api/'
          ? `${bp}${input}`
          : passU(input);
      return { storeId: sid, ep: epRaw, sendUrl, isCrossOrigin: false };
    }
    return null;
  };

  const setStoreBases = (input: ReadCacheStoreBasesInput): void => {
    bases.length = 0;
    if (!input) return;
    const add = (idRaw: string, urlRaw: string): void => {
      const storeId = idRaw.trim();
      const raw = urlRaw.trim();
      if (!storeId || !raw || BAD_URL_RE.test(raw)) return;
      try {
        const u = new URL(raw, org);
        if (u.protocol !== 'http:' && u.protocol !== 'https:') return;
        bases.push({ storeId, origin: u.origin, path: u.pathname.replace(/\/+$/, '') });
      } catch {
        // Ignore malformed base URL fail-closed.
      }
    };
    if (Array.isArray(input)) {
      for (const entry of input) {
        if (isObj(entry)) add(asStr(entry['id']), asStr(entry['url']));
      }
    } else if (isObj(input)) {
      for (const [k, v] of Object.entries(input)) {
        if (!V1_PROTO_KEYS.has(k) && typeof v === 'string') add(k, v);
      }
    }
    bases.sort((a, b) => b.path.length - a.path.length);
  };
  if (initialBases) setStoreBases(initialBases);

  const applyOneEvent = (vb: V1Bucket, rawEv: unknown): void => {
    if (!isObj(rawEv)) return;
    const kind = asTrim(rawEv['kind']).toLowerCase();
    if (!kind) return;
    const seq = isSafeInt(rawEv['seq']) && rawEv['seq'] > 0 ? rawEv['seq'] : vb.sq + 1;
    if (seq > vb.sq) vb.sq = seq;
    const payload = isObj(rawEv['payload']) ? rawEv['payload'] : {};
    const target = asTrim(rawEv['target']);

    if (kind === 'node.put' || kind === 'node.deleted' || kind === 'node.tags_added' || kind === 'node.tags_removed') {
      vb.allNodesSeq = Math.max(vb.allNodesSeq, seq);
      const nid = v1StripNodePfx(asTrim(payload['id']) || target);
      if (nid) {
        v1LruBump(vb.nodeSeq, nid, seq, 4_096, (f) => { vb.nodeFloorSeq = Math.max(vb.nodeFloorSeq, f); });
        const prevTags = vb.nodeTags.get(nid);
        if (prevTags) {
          for (const t of prevTags) {
            v1LruBump(vb.tagSeq, t, seq, 2_048, (f) => { vb.tagFloorSeq = Math.max(vb.tagFloorSeq, f); });
            if (t.startsWith('visibility:')) vb.visSeq = Math.max(vb.visSeq, seq);
          }
        }
      } else {
        vb.nodeFloorSeq = Math.max(vb.nodeFloorSeq, seq);
        vb.tagFloorSeq = Math.max(vb.tagFloorSeq, seq);
        vb.visSeq = Math.max(vb.visSeq, seq);
      }
      if (payload['body_omitted'] === true || (Array.isArray(payload['visibility']) && payload['visibility'].length > 0)) {
        vb.visSeq = Math.max(vb.visSeq, seq);
      }
      const tagFields: unknown[] =
        kind === 'node.tags_added' || kind === 'node.tags_removed'
          ? [payload['delta'], payload['added'], payload['removed'], payload['tags']]
          : [payload['tags']];
      let sawValidArray = false;
      for (const tf of tagFields) {
        if (Array.isArray(tf) && tf.every((x) => typeof x === 'string')) {
          sawValidArray = true;
          for (const t of v1NormTags(tf)) {
            v1LruBump(vb.tagSeq, t, seq, 2_048, (f) => { vb.tagFloorSeq = Math.max(vb.tagFloorSeq, f); });
            if (t.startsWith('visibility:')) vb.visSeq = Math.max(vb.visSeq, seq);
          }
        }
      }
      if (nid) {
        if (kind === 'node.deleted') {
          vb.nodeTags.delete(nid);
        } else if (Array.isArray(payload['tags']) && payload['tags'].every((x) => typeof x === 'string')) {
          vb.nodeTags.delete(nid);
          vb.nodeTags.set(nid, v1NormTags(payload['tags']));
          while (vb.nodeTags.size > 4_096) {
            const old = vb.nodeTags.keys().next().value as string | undefined;
            if (!old) break;
            vb.nodeTags.delete(old);
          }
        }
      }
      if (!sawValidArray) {
        vb.tagFloorSeq = Math.max(vb.tagFloorSeq, seq);
      }
      return;
    }

    if (kind === 'edge.put' || kind === 'edge.deleted') {
      vb.allEdgesSeq = Math.max(vb.allEdgesSeq, seq);
      const src = v1StripNodePfx(asStr(payload['src']));
      const dst = v1StripNodePfx(asTrim(payload['dst']) || target);
      if (src) v1LruBump(vb.edgeSrcSeq, src, seq, 4_096, (f) => { vb.edgeFloorSeq = Math.max(vb.edgeFloorSeq, f); });
      if (dst) v1LruBump(vb.edgeDstSeq, dst, seq, 4_096, (f) => { vb.edgeFloorSeq = Math.max(vb.edgeFloorSeq, f); });
      if (!src && !dst) vb.edgeFloorSeq = Math.max(vb.edgeFloorSeq, seq);
      const ek = payload['kind'];
      if (typeof ek === 'string' && ek.trim()) {
        v1LruBump(vb.edgeKindSeq, ek.trim(), seq, 512, (f) => { vb.edgeKindFloorSeq = Math.max(vb.edgeKindFloorSeq, f); });
      } else {
        vb.edgeKindFloorSeq = Math.max(vb.edgeKindFloorSeq, seq);
      }
      return;
    }

    if (kind === 'table.put' || kind === 'table.patch' || kind === 'table.deleted') {
      vb.allTablesSeq = Math.max(vb.allTablesSeq, seq);
      let tbl = asTrim(payload['table']);
      if (!tbl && target.includes(':')) tbl = target.slice(0, target.indexOf(':')).trim();
      if (tbl) {
        v1LruBump(vb.tableSeq, tbl, seq, 512, (f) => { vb.tableFloorSeq = Math.max(vb.tableFloorSeq, f); });
      } else {
        vb.tableFloorSeq = Math.max(vb.tableFloorSeq, seq);
      }
    }
  };

  const applyStoreEvents = (
    input: ApplyStoreEventsInput,
    opts?: ApplyStoreEventsOptions,
  ): ApplyStoreEventsResult | null => {
    if (dead() || !input) return null;
    const isArr = Array.isArray(input);
    const rec: Record<string, unknown> = isArr ? {} : isObj(input) ? (input as Record<string, unknown>) : {};
    const events: readonly unknown[] = isArr ? input : Array.isArray(rec['events']) ? rec['events'] : [];
    const sid = (opts?.storeId ?? asTrim(rec['store_id'])).trim() || def();
    const storeUid = (opts?.store_uid ?? asTrim(rec['store_uid'])).trim() || null;
    const rawSv = opts?.schema_version ?? rec['schema_version'];
    const schemaVersion = isSafeInt(rawSv) && rawSv > 0 ? rawSv : null;
    const revEpoch = (opts?.rev_epoch ?? asTrim(rec['rev_epoch'])).trim();
    const rawAcl = opts?.acl_epoch ?? rec['acl_epoch'];
    const aclEpoch = isSafeInt(rawAcl) ? rawAcl : null;
    const rawHead = opts?.head_seq ?? rec['head_seq'];
    const headSeq = isSafeInt(rawHead) ? rawHead : null;
    const rawSince = opts?.since_seq ?? rec['since_seq'];
    const sinceSeq = isSafeInt(rawSince) ? rawSince : null;
    const hasMore = (opts?.has_more ?? rec['has_more']) === true;
    const resyncRequired = (opts?.resync_required ?? rec['resync_required']) === true;
    const resyncReason = (opts?.resync_reason ?? asTrim(rec['resync_reason'])).trim();

    const fenceReset = (storeUid || schemaVersion)
      ? syncFence({
          storeId: sid,
          ...(storeUid ? { storeUid } : {}),
          ...(schemaVersion ? { schemaVersion } : {}),
        })
      : false;

    const vb = vbkt(sid);
    let revEpochRotated = false;
    if (revEpoch) {
      if (vb.re && vb.re !== revEpoch) {
        vb.re = revEpoch;
        vb.reGen++;
        revEpochRotated = true;
      } else if (!vb.re) {
        vb.re = revEpoch;
      }
    }
    if (resyncRequired && resyncReason === 'rev_epoch_changed' && !revEpochRotated) {
      vb.reGen++;
      revEpochRotated = true;
    }

    let aclChanged = false;
    if (aclEpoch !== null && aclEpoch > vb.aclEpoch) {
      if (vb.aclEpoch > 0) aclChanged = true;
      vb.aclEpoch = aclEpoch;
    }
    if (resyncReason === 'acl_changed') {
      vb.aclBg++;
      vb.aclCleared.clear();
      aclChanged = true;
    }

    const prevSq = vb.sq;
    if (resyncRequired) {
      vb.confirmed = false;
      if (headSeq !== null && headSeq > vb.sq) vb.sq = headSeq;
      if (resyncReason !== 'acl_changed' && resyncReason !== 'rev_epoch_changed') {
        vb.allSeq = Math.max(vb.allSeq, vb.sq + 1);
      }
    } else {
      for (const ev of events) applyOneEvent(vb, ev);
      if (headSeq !== null && headSeq > vb.sq) vb.sq = headSeq;
      if (sinceSeq !== null) {
        if (vb.coveredFrom === Infinity) vb.coveredFrom = sinceSeq;
        else if (sinceSeq > prevSq) vb.coveredFrom = sinceSeq;
        else vb.coveredFrom = Math.min(vb.coveredFrom, sinceSeq);
      } else if (vb.coveredFrom === Infinity) {
        const minEv = events.reduce<number>(
          (acc, ev) => (isObj(ev) && isSafeInt(ev['seq']) && ev['seq'] > 0 ? Math.min(acc, ev['seq'] - 1) : acc),
          Infinity,
        );
        vb.coveredFrom = minEv < Infinity ? minEv : vb.sq;
      }
      vb.confirmed = !hasMore;
      if (!hasMore) sweepCommits(vb, true);
    }

    return {
      storeId: sid,
      headSeq: vb.sq,
      confirmed: vb.confirmed,
      fenceReset,
      revEpochRotated,
      aclChanged,
      eventsApplied: resyncRequired ? 0 : events.length,
    };
  };

  const seedIncomingTrees = async (
    result: IncomingTreesResultLike,
    query: IncomingTreesQueryLike,
    opts?: SeedIncomingTreesOptions,
  ): Promise<SeedIncomingTreesOutcome> => {
    if (dead() || !isObj(result) || !isObj(query)) {
      return { seeded: 0, evicted: 0, rejected: true, reason: dead() ? 'disposed' : 'invalid_input' };
    }
    let sid = (opts?.storeId ?? '').trim();
    if (!sid && opts?.baseUrl) {
      const m = matchV1Url(`${opts.baseUrl.replace(/\/+$/, '')}${STORE_V1}/query`);
      if (m) sid = m.storeId;
    }
    sid = sid || def();

    const rUid = asTrim(result.store_uid);
    const rSv = isSafeInt(result.schema_version) && result.schema_version > 0 ? result.schema_version : 0;
    const rRe = asTrim(result.rev_epoch);
    const rAcl = isSafeInt(result.acl_epoch) ? result.acl_epoch : 0;
    const rSeq = isSafeInt(result.head_seq) ? result.head_seq : 0;
    if (!rUid || !rSv || !rRe) {
      return { seeded: 0, evicted: 0, rejected: true, reason: 'missing_fence' };
    }

    const b = bktInfo(sid);
    const vb = vbkt(sid);
    if (b.uid && !v1UidMatches(rUid, b.uid, b.ut)) {
      return { seeded: 0, evicted: 0, rejected: true, reason: 'store_uid' };
    }
    if (b.sv && rSv !== b.sv) {
      return { seeded: 0, evicted: 0, rejected: true, reason: 'schema_version' };
    }
    if (vb.re && rRe !== vb.re) {
      return { seeded: 0, evicted: 0, rejected: true, reason: 'rev_epoch' };
    }
    if (vb.aclEpoch > 0 && rAcl < vb.aclEpoch) {
      return { seeded: 0, evicted: 0, rejected: true, reason: 'acl_epoch' };
    }

    const trees = Array.isArray(result.trees) ? result.trees : [];
    const missing = Array.isArray(result.missing) ? result.missing : [];
    let batchVs = b.vs ?? '';
    const parsedTrees: Array<{
      readonly rootId: string;
      readonly reqObj: Record<string, unknown>;
      readonly canon: string;
      readonly etag: string;
      readonly domainRev: number;
      readonly viewerScope: string;
      readonly aclEpoch: number;
      readonly bodyObj: JsonObject;
      readonly deps: V1Deps;
    }> = [];

    for (const entry of trees) {
      if (!isObj(entry)) continue;
      const pe = parseDomainRevEtag(asStr(entry.etag));
      if (!pe || pe.domain !== 'query' || !v1UidMatches(pe.storeUid, rUid)) {
        return { seeded: 0, evicted: 0, rejected: true, reason: 'etag_fence' };
      }
      if (batchVs && pe.viewerScope !== batchVs) {
        return { seeded: 0, evicted: 0, rejected: true, reason: 'viewer_scope' };
      }
      batchVs = pe.viewerScope;
      const reqObj = normalizeIncomingTreeRequest(
        { ...(query as Record<string, unknown>), root_id: entry.root_id },
        { fields: opts?.fields, max_body_bytes: opts?.max_body_bytes },
      );
      if (!reqObj) continue;
      const bodyObj: JsonObject = entry.body_truncated === true
        ? { result: (entry.result ?? { items: [], has_more: false }) as JsonValue, body_truncated: true }
        : { result: (entry.result ?? { items: [], has_more: false }) as JsonValue };
      const deps = v1MergeResponseMembers(v1ExtractRequestDeps('query', reqObj), bodyObj, vb.nodeTags);
      parsedTrees.push({
        rootId: asTrim(entry.root_id),
        reqObj,
        canon: v1CanonicalJson(reqObj),
        etag: pe.raw,
        domainRev: pe.domainRev,
        viewerScope: pe.viewerScope,
        aclEpoch: pe.viewerRev || rAcl,
        bodyObj,
        deps,
      });
    }

    if (!b.uid || !b.sv) {
      syncFence({ storeId: sid, storeUid: rUid, schemaVersion: rSv });
    }
    if (batchVs && !b.vs) bindViewer(sid, batchVs);
    if (!vb.re) vb.re = rRe;
    if (rAcl > vb.aclEpoch) vb.aclEpoch = rAcl;
    if (rSeq > vb.sq) vb.sq = rSeq;

    const l2 = l2Of(sid);
    const qEdgeKinds = v1NormEdgeKinds(query.edge_kinds);
    const optEdgeKinds = v1NormEdgeKinds(opts?.rootEdgeKinds);
    const rootEdgeKinds = optEdgeKinds.length ? optEdgeKinds : qEdgeKinds;
    const evictEdgeKinds = v1NormEdgeKinds([...qEdgeKinds, ...optEdgeKinds]);
    let evicted = 0;
    for (const rawMiss of missing) {
      if (typeof rawMiss !== 'string' || !rawMiss.trim()) continue;
      const missId = rawMiss.trim();
      const reqObj = normalizeIncomingTreeRequest(
        { ...(query as Record<string, unknown>), root_id: missId },
        { fields: opts?.fields, max_body_bytes: opts?.max_body_bytes },
      );
      if (!reqObj) continue;
      const canon = v1CanonicalJson(reqObj);
      const l2k = `${V1_L2_PFX}query:${canon}`;
      delV1(`${sid}\0v1:query:${canon}`);
      vb.aclCleared.delete(l2k);
      if (l2) await l2.deletePage(l2k).catch(() => {});

      const nodeCanon = v1CanonicalJson({ op: 'read', read: { Node: { id: missId } } });
      const nodeL2k = `${V1_L2_PFX}read:${nodeCanon}`;
      delV1(`${sid}\0v1:read:${nodeCanon}`);
      vb.aclCleared.delete(nodeL2k);
      if (l2) await l2.deletePage(nodeL2k).catch(() => {});
      for (const ek of evictEdgeKinds) {
        const edCanon = v1CanonicalJson({ op: 'read', read: { Edges: { src: missId, dst: null, kind: ek } } });
        const edL2k = `${V1_L2_PFX}read:${edCanon}`;
        delV1(`${sid}\0v1:read:${edCanon}`);
        vb.aclCleared.delete(edL2k);
        if (l2) await l2.deletePage(edL2k).catch(() => {});
      }
      evicted++;
    }

    const tier: CachedPageTier = opts?.tier === 'archive' ? 'archive' : 'primary';
    const promoteL1 = opts?.promoteL1 !== undefined ? opts.promoteL1 : tier !== 'archive';
    const pageInputs: PutPageInput[] = [];
    const parsedTreeByRoot = new Map<string, (typeof parsedTrees)[number]>();
    let l1Seeded = 0;

    for (const item of parsedTrees) {
      if (item.rootId) parsedTreeByRoot.set(item.rootId, item);
      const l1k = `${sid}\0v1:query:${item.canon}`;
      const l2k = `${V1_L2_PFX}query:${item.canon}`;
      if (vb.aclBg > 0) vb.aclCleared.add(l2k);
      const payload = v1EncodeL2Payload(
        'query',
        item.viewerScope,
        item.etag,
        item.aclEpoch,
        rSeq,
        rSv,
        rUid,
        item.deps,
        item.bodyObj,
        rRe,
      );
      pageInputs.push({
        key: l2k,
        scopeKey: 'rc:v1:tree',
        kind: 'read_cache',
        tier,
        promoteL1,
        storeUid: rUid,
        schemaVersion: rSv,
        asOfSeq: rSeq,
        etag: item.etag,
        domainRev: item.domainRev,
        revEpoch: rRe,
        payload,
      });
      if (promoteL1 || v1l1.has(l1k)) {
        const t = JSON.stringify(item.bodyObj);
        if (
          putV1({
            k: l1k,
            l2k,
            sk: 'rc:v1:tree',
            sid,
            d: 'query',
            uid: rUid,
            sv: rSv,
            vs: item.viewerScope,
            et: item.etag,
            dr: item.domainRev,
            acl: item.aclEpoch,
            aclBg: vb.aclBg,
            re: rRe,
            reGen: vb.reGen,
            sq: rSeq,
            cGen: vb.cGen,
            deps: item.deps,
            t,
            j: item.bodyObj,
            n: utf8ByteLength(t),
          })
        ) {
          l1Seeded++;
        }
      }
    }

    const rootPageInputs: PutPageInput[] = [];
    let l1RootsSeeded = 0;
    const rawRoots = opts?.roots;
    const hasRootProjection = v1HasProjection(opts?.fields, opts?.max_body_bytes);
    if (rawRoots && !hasRootProjection && parsedTreeByRoot.size > 0) {
      const bNow = bktInfo(sid);
      const iter: Iterable<SeedRootItemLike> = rawRoots instanceof Map
        ? rawRoots.values()
        : Array.isArray(rawRoots)
          ? rawRoots
          : [];
      const seenRootIds = new Set<string>();
      const shouldKeepExisting = async (
        l1k: string,
        l2k: string,
        fallbackDeps: V1Deps,
        sourceSeq: number,
        effAcl: number,
      ): Promise<boolean> => {
        const check = (ex: V1Entry | null): boolean =>
          !!ex
          && okFence(bNow, ex)
          && !isPreRst(vb, ex)
          && !isAclBlocked(vb, ex)
          && ex.acl >= effAcl
          && (vb.aclEpoch === 0 || ex.acl >= vb.aclEpoch)
          && (v1IsSeedEntry(ex) ? ex.sq > sourceSeq : ex.sq >= sourceSeq);
        const curL1 = v1l1.get(l1k) ?? null;
        if (curL1) return check(curL1);
        if (!l2) return false;
        const rec = l2.peekPage<unknown>(l2k) ?? (await l2.getPage<unknown>(l2k).catch(() => null));
        if (!rec) return false;
        return check(parseV1L2(sid, l1k, l2k, 'rc:v1:read', fallbackDeps, bNow, vb, rec));
      };
      const stageRootRead = async (
        reqObj: Record<string, unknown>,
        bodyObj: JsonObject,
        etagKind: string,
        rootId: string,
        nodeVer: number,
        fence: SeedRootFenceLike,
      ): Promise<void> => {
        const canon = v1CanonicalJson(reqObj);
        const l1k = `${sid}\0v1:read:${canon}`;
        const l2k = `${V1_L2_PFX}read:${canon}`;
        const baseDeps = v1ExtractRequestDeps('read', reqObj);
        if (await shouldKeepExisting(l1k, l2k, baseDeps, fence.asOfSeq, fence.acl_epoch)) return;
        const deps = v1MergeResponseMembers(baseDeps, bodyObj, vb.nodeTags);
        const qhash = v1SeedQhash(etagKind, rootId, nodeVer, fence.asOfSeq);
        const seedEtag = `W/"seed:${v1UidTrunc(rUid)}:${fence.viewer_scope}:${fence.asOfSeq}:${fence.acl_epoch}:${qhash}"`;
        if (!parseDomainRevEtag(seedEtag)) return;
        if (vb.aclBg > 0) vb.aclCleared.add(l2k);
        const payload = v1EncodeL2Payload(
          'seed',
          fence.viewer_scope,
          seedEtag,
          fence.acl_epoch,
          fence.asOfSeq,
          rSv,
          rUid,
          deps,
          bodyObj,
          rRe,
        );
        rootPageInputs.push({
          key: l2k,
          scopeKey: 'rc:v1:read',
          kind: 'read_cache',
          tier,
          promoteL1,
          storeUid: rUid,
          schemaVersion: rSv,
          asOfSeq: fence.asOfSeq,
          etag: seedEtag,
          domainRev: fence.asOfSeq,
          revEpoch: rRe,
          payload,
        });
        if (promoteL1 || v1l1.has(l1k)) {
          const t = JSON.stringify(bodyObj);
          if (
            putV1({
              k: l1k,
              l2k,
              sk: 'rc:v1:read',
              sid,
              d: 'seed',
              uid: rUid,
              sv: rSv,
              vs: fence.viewer_scope,
              et: seedEtag,
              dr: fence.asOfSeq,
              acl: fence.acl_epoch,
              aclBg: vb.aclBg,
              re: rRe,
              reGen: vb.reGen,
              sq: fence.asOfSeq,
              cGen: vb.cGen,
              deps,
              t,
              j: bodyObj,
              n: utf8ByteLength(t),
            })
          ) {
            l1RootsSeeded++;
          }
        }
      };

      for (const rootItem of iter) {
        if (!isObj(rootItem) || !isObj(rootItem.node)) continue;
        if (
          rootItem.body_truncated === true
          || rootItem.node['deleted'] === true
          || rootItem.node['body_truncated'] === true
          || v1HasProjection(rootItem.fields, rootItem.max_body_bytes)
        ) {
          continue;
        }
        const nodeId = asTrim(rootItem.node['id']);
        if (!nodeId || seenRootIds.has(nodeId)) continue;
        if (rootItem.id !== undefined && asTrim(rootItem.id) !== nodeId) continue;
        const tree = parsedTreeByRoot.get(nodeId);
        if (!tree) continue;

        const f = rootItem.fence ?? opts?.rootFence;
        if (!isObj(f) || f.noStore === true) continue;
        const fUid = asTrim(f.store_uid);
        const fSv = isSafeInt(f.schema_version) && f.schema_version > 0 ? f.schema_version : 0;
        const fRe = asTrim(f.rev_epoch);
        const fVs = asTrim(f.viewer_scope);
        const fAcl = isSafeInt(f.acl_epoch) ? f.acl_epoch : -1;
        const fSeq = isSafeInt(f.asOfSeq) && f.asOfSeq > 0 ? f.asOfSeq : 0;
        if (
          !fUid
          || !v1UidMatches(fUid, rUid)
          || (bNow.uid && !v1UidMatches(fUid, bNow.uid, bNow.ut))
          || !fSv
          || fSv !== rSv
          || (bNow.sv && fSv !== bNow.sv)
          || !fRe
          || fRe !== rRe
          || (vb.re && fRe !== vb.re)
          || !fVs
          || /[:\s"]/.test(fVs)
          || fVs !== tree.viewerScope
          || (bNow.vs && fVs !== bNow.vs)
          || fAcl < 0
          || fAcl !== tree.aclEpoch
          || (vb.aclEpoch > 0 && fAcl < vb.aclEpoch)
          || !fSeq
        ) {
          continue;
        }
        seenRootIds.add(nodeId);
        const normFence: SeedRootFenceLike = {
          store_uid: rUid,
          schema_version: fSv,
          rev_epoch: fRe,
          viewer_scope: fVs,
          acl_epoch: fAcl,
          asOfSeq: fSeq,
        };
        const nodeVer = isSafeInt(rootItem.node['version']) ? rootItem.node['version'] : 0;

        await stageRootRead(
          { op: 'read', read: { Node: { id: nodeId } } },
          { result: { Node: rootItem.node as JsonValue } },
          'node',
          nodeId,
          nodeVer,
          normFence,
        );

        const emptyKinds = Array.isArray(rootItem.emptyEdgeKinds)
          ? new Set(v1NormEdgeKinds(rootItem.emptyEdgeKinds))
          : null;
        const hasOutEdges = Array.isArray(rootItem.out_edges);
        for (const ek of rootEdgeKinds) {
          let edgesForKind: JsonValue[] | null = null;
          if (hasOutEdges) {
            edgesForKind = [];
            for (const ed of rootItem.out_edges!) {
              if (!isObj(ed) || asTrim(ed['kind']) !== ek) continue;
              const src = asTrim(ed['src']);
              if (src && v1StripNodePfx(src) !== nodeId) continue;
              edgesForKind.push(ed as JsonValue);
            }
          } else if (emptyKinds?.has(ek)) {
            edgesForKind = [];
          }
          if (edgesForKind !== null) {
            await stageRootRead(
              { op: 'read', read: { Edges: { src: nodeId, dst: null, kind: ek } } },
              { result: { Edges: edgesForKind } },
              `edges:${ek}`,
              nodeId,
              nodeVer,
              normFence,
            );
          }
        }
      }
    }

    let seeded = l1Seeded;
    let rootsSeeded = l1RootsSeeded;
    if (l2 && pageInputs.length) {
      try {
        seeded = await l2.putPages(pageInputs, { tier, promoteL1 });
      } catch {
        mDeg('seed_trees');
      }
    }
    if (l2 && rootPageInputs.length) {
      try {
        rootsSeeded = await l2.putPages(rootPageInputs, { tier, promoteL1 });
      } catch {
        mDeg('seed_trees');
      }
    }
    return {
      seeded,
      evicted,
      rejected: false,
      ...(rawRoots !== undefined ? { rootsSeeded } : {}),
    };
  };

  const request = async (input: string, init?: RequestInit): Promise<Response> => {
    const sig = init?.signal;
    if (sig?.aborted) throw new DOMException('Aborted', 'AbortError');
    const onlyCached = init?.cache === 'only-if-cached';
    const cacheMiss504 = (): Response => new Response(null, { status: 504, headers: { 'cache-control': 'no-store' } });
    const matched = matchV1Url(input);
    if (!matched || dead()) {
      return onlyCached ? cacheMiss504() : send(/^https?:\/\//i.test(input) ? input : passU(input), init);
    }

    const { storeId: sid, ep, sendUrl } = matched;
    const hdrs = new Headers(init?.headers);
    const hasFc = hdrs.has(V1_FORCE_HDR);
    const fc = hdrs.get(V1_FORCE_HDR) === '1';
    if (hasFc) hdrs.delete(V1_FORCE_HDR);
    const cleanInit = hasFc ? { ...init, headers: hdrs } : init;

    // POST .../api/v1/commit: fenced mutation with ui_read_markers narrowing.
    if (ep === 'commit') {
      const vb = vbkt(sid);
      const isRm = v1IsReadMarkersOnlyCommit(init?.body);
      const g0 = ++vb.cGen;
      const sq0 = vb.sq;
      const prevAll = vb.allCommit;
      const prevAnyTbl = vb.anyTableCommit;
      const prevRm = vb.tableCommit.get('ui_read_markers');
      if (isRm) {
        vb.tableCommit.set('ui_read_markers', { g: g0, sq: prevRm?.sq ?? 0 });
        vb.anyTableCommit = { g: g0, sq: prevAnyTbl?.sq ?? 0 };
      } else {
        vb.allCommit = { g: g0, sq: prevAll?.sq ?? 0 };
        vb.mf++;
      }
      let st = 0;
      let wsq = 0;
      try {
        const r = await send(sendUrl, cleanInit);
        st = r.status;
        wsq = await v1ReadCommitSeq(r);
        return r;
      } finally {
        if (!isRm) vb.mf = Math.max(0, vb.mf - 1);
        if (st === 401) {
          void purgeAuth();
        } else if (!st || st < 400 || st === 409 || st >= 500) {
          const g1 = ++vb.cGen;
          const msq = st >= 200 && st < 300 && wsq > sq0 ? wsq : Infinity;
          if (isRm) {
            vb.tableCommit.set('ui_read_markers', { g: g1, sq: Math.max(vb.tableCommit.get('ui_read_markers')?.sq ?? 0, msq) });
            vb.anyTableCommit = { g: g1, sq: Math.max(vb.anyTableCommit?.sq ?? 0, msq) };
          } else {
            vb.allCommit = { g: g1, sq: Math.max(vb.allCommit?.sq ?? 0, msq) };
          }
          sweepCommits(vb);
        } else {
          if (isRm) {
            if (vb.tableCommit.get('ui_read_markers')?.g === g0) {
              if (prevRm) vb.tableCommit.set('ui_read_markers', prevRm);
              else vb.tableCommit.delete('ui_read_markers');
            }
            if (vb.anyTableCommit?.g === g0) vb.anyTableCommit = prevAnyTbl;
          } else if (vb.allCommit?.g === g0) {
            vb.allCommit = prevAll;
          }
          sweepCommits(vb);
        }
      }
    }

    let parsed: Record<string, unknown> | null = null;
    if (typeof init?.body === 'string') {
      try {
        const raw: unknown = JSON.parse(init.body);
        if (isObj(raw)) parsed = raw;
      } catch {
        parsed = null;
      }
    }
    const op = parsed ? asTrim(parsed['op']) : '';
    const nonCacheable =
      !parsed ||
      init?.cache === 'no-store' ||
      (ep === 'query' && (op === 'events_page' || op === 'incoming_trees')) ||
      (ep === 'read' && v1HasAfterCursor(parsed['read'] ?? parsed));

    if (nonCacheable) {
      if (onlyCached) return cacheMiss504();
      const r = await send(sendUrl, cleanInit);
      if (r.status === 401) await purgeAuth();
      return r;
    }

    let canonObj: Record<string, unknown> = parsed!;
    if (ep === 'query' && op === 'incoming_tree' && isObj(parsed!['query'])) {
      const norm = normalizeIncomingTreeRequest(parsed!['query'] as Record<string, unknown>, {
        fields: Array.isArray(parsed!['fields']) ? (parsed!['fields'] as string[]) : undefined,
        max_body_bytes:
          typeof parsed!['max_body_bytes'] === 'number' ? parsed!['max_body_bytes'] : undefined,
      });
      if (norm) canonObj = norm;
    }
    const canon = v1CanonicalJson(canonObj);
    const l1k = `${sid}\0v1:${ep}:${canon}`;
    const l2k = `${V1_L2_PFX}${ep}:${canon}`;
    const sk = ep === 'query' && op === 'incoming_tree' ? 'rc:v1:tree' : `rc:v1:${ep}`;
    const baseDeps = v1ExtractRequestDeps(ep, canonObj);
    const inm = hdrs.get('if-none-match');
    const b = bktInfo(sid);
    const vb = vbkt(sid);

    const serveCached = (e: V1Entry, src: 'l1' | 'l2' | 'offline'): Response => {
      const hit = v1EtagHit(inm, e.et);
      if (src === 'l1') {
        touchV1(e);
        inc(hit ? 1 : 0);
      } else if (src === 'l2') {
        e.f2 = false;
        putV1(e);
        inc(2);
      }
      return new Response(hit ? null : e.t, {
        status: hit ? 304 : 200,
        headers: v1RespHeaders(src, e),
      });
    };

    let h = v1l1.get(l1k) ?? null;
    if (h && !okFence(b, h)) {
      delV1(l1k);
      h = null;
    }
    if (h && !fc && isV1Fresh(b, vb, h)) {
      const src = h.f2 ? 'l2' : 'l1';
      if (h.f2) h.f2 = false;
      return serveCached(h, src);
    }
    if (h && !fc && (!onl() || onlyCached) && !isAclBlocked(vb, h)) {
      return serveCached(h, 'offline');
    }
    if (!h) {
      const c = l2Of(sid);
      if (c) {
        try {
          const rec = await c.getPage<unknown>(l2k);
          if (sig?.aborted) throw new DOMException('Aborted', 'AbortError');
          const curB = bktInfo(sid);
          const s = v1l1.get(l1k);
          if (s && !fc && isV1Fresh(curB, vb, s)) {
            const src = s.f2 ? 'l2' : 'l1';
            if (s.f2) s.f2 = false;
            return serveCached(s, src);
          }
          const e2 = parseV1L2(sid, l1k, l2k, sk, baseDeps, curB, vb, rec);
          if (e2) {
            h = e2;
            if (!fc && isV1Fresh(curB, vb, e2)) return serveCached(e2, 'l2');
            if (!fc && (!onl() || onlyCached) && !isAclBlocked(vb, e2)) return serveCached(e2, 'offline');
          }
        } catch (err) {
          if ((err as Error)?.name === 'AbortError') throw err;
          mDeg('l2');
        }
      }
    }
    if (onlyCached) return cacheMiss504();

    const curB0 = bktInfo(sid);
    const fk = `${gep()}\0${curB0.ep}\0${vb.reGen}\0${vb.cGen}\0${curB0.vs ?? ''}\0${l1k}`;
    let sl = fly.get(fk);
    if (sl) {
      inc(5);
      sl.w++;
    } else {
      const ac = new AbortController();
      const gp = gep();
      const bep = curB0.ep;
      const cg0 = vb.cGen;
      const rg0 = vb.reGen;
      const rstH = !!h && isPreRst(vb, h);
      const seedH = v1IsSeedEntry(h);
      const outHdrs = new Headers(hdrs);
      if (!outHdrs.has('accept')) outHdrs.set('accept', 'application/json');
      if (rstH || seedH) outHdrs.delete('if-none-match');
      else if (h?.et && okFence(curB0, h)) outHdrs.set('if-none-match', h.et);

      const cur = (sl = {
        ac,
        w: 1,
        p: (async (): Promise<readonly [number, string, HeadersInit, string | ArrayBuffer | null, string, boolean]> => {
          p0d(1);
          let r: Response;
          try {
            r = await send(sendUrl, { ...init, cache: 'no-cache', method: 'POST', headers: outHdrs, signal: ac.signal });
          } catch (err) {
            const cb = bktInfo(sid);
            if ((err as Error)?.name !== 'AbortError' && h && okFence(cb, h) && !onl() && !isAclBlocked(vb, h)) {
              return [200, 'OK', v1RespHeaders('offline', h), h.t, h.et, true];
            }
            throw err;
          } finally {
            p0d(-1);
          }

          const rh: [string, string][] = [...r.headers];
          if (r.status === 401) {
            await purgeAuth();
            return [401, r.statusText, rh, await r.text().catch(() => ''), '', false];
          }

          const et = r.headers.get('etag')?.trim() ?? '';
          const rRe = r.headers.get('x-imp-rev-epoch')?.trim() ?? '';
          const rUid = r.headers.get('x-imp-store-uid')?.trim() ?? '';
          const rSv = v1ParseHeaderInt(r.headers, 'x-imp-store-schema-version') ?? 0;
          const rSeq = v1ParseHeaderInt(r.headers, 'x-imp-store-seq');
          const noStore = v1IsNoStore(r);

          if ((rUid || rSv > 0) && !dead() && gep() === gp) {
            syncFence({
              storeId: sid,
              ...(rUid ? { storeUid: rUid } : {}),
              ...(rSv > 0 ? { schemaVersion: rSv } : {}),
            });
          }
          if (rRe && !dead() && gep() === gp && bktInfo(sid).ep === bep) {
            if (vb.re && vb.re !== rRe) {
              vb.re = rRe;
              vb.reGen++;
            } else if (!vb.re) {
              vb.re = rRe;
            }
          }

          const cbNow = bktInfo(sid);
          const can = (): boolean =>
            !dead() &&
            gep() === gp &&
            bktInfo(sid).ep === bep &&
            vb.reGen === rg0 &&
            vb.mf === 0 &&
            vb.cGen === cg0;

          if ((r.status === 403 && !dead() && gep() === gp && cbNow.ep === bep) || (r.status === 404 && can())) {
            delV1(l1k);
            vb.aclCleared.delete(l2k);
            void l2Of(sid)?.deletePage(l2k).catch(() => {});
            return [r.status, r.statusText, rh, await r.arrayBuffer(), et, false];
          }

          if (r.status === 304 && h && !rstH && !seedH && okFence(cbNow, h) && (!rRe || !h.re || rRe === h.re)) {
            inc(3);
            const pe = parseDomainRevEtag(et || h.et);
            const effUid = rUid || cbNow.uid || pe?.storeUid || h.uid;
            const effSv = rSv || cbNow.sv || h.sv;
            const effRe = rRe || vb.re || h.re;
            const effSeq = rSeq !== null ? Math.max(h.sq, rSeq) : Math.max(h.sq, vb.sq);
            const effAcl = pe?.viewerRev ?? h.acl;
            if (pe && can() && !noStore) {
              syncFence({ storeId: sid, storeUid: rUid || pe.storeUid, ...(effSv > 0 ? { schemaVersion: effSv } : {}) }, !rUid);
              bindViewer(sid, pe.viewerScope);
              if (effAcl > vb.aclEpoch) vb.aclEpoch = effAcl;
              if (effSeq > vb.sq) vb.sq = effSeq;
              const updated: V1Entry = {
                ...h,
                uid: effUid,
                sv: effSv,
                vs: pe.viewerScope,
                et: pe.raw,
                dr: pe.domainRev,
                acl: effAcl,
                aclBg: vb.aclBg,
                re: effRe,
                reGen: vb.reGen,
                sq: effSeq,
                cGen: vb.cGen,
                f2: false,
              };
              putV1(updated);
              saveV1L2(bktInfo(sid), vb, updated);
              return [200, 'OK', v1RespHeaders('304', updated, effSeq), updated.t, updated.et, true];
            }
            const hdrOut = v1RespHeaders('304', { ...h, uid: effUid, sv: effSv, re: effRe, et: et || h.et }, effSeq);
            return [200, 'OK', hdrOut, h.t, et || h.et, true];
          }

          if (r.status === 200 && /json/i.test(r.headers.get('content-type') ?? '')) {
            inc(4);
            const t = await r.text();
            const pe = !noStore && !dead() && gep() === gp && bktInfo(sid).ep === bep && vb.mf === 0 && vb.cGen === cg0 && (rRe ? rRe === vb.re : vb.reGen === rg0)
              ? parseDomainRevEtag(et)
              : null;
            if (pe) {
              const effUid = rUid || cbNow.uid || pe.storeUid;
              const effSv = rSv || cbNow.sv || 0;
              const effRe = rRe || vb.re || '';
              const effSeq = rSeq !== null ? rSeq : vb.sq;
              syncFence(
                { storeId: sid, storeUid: rUid || pe.storeUid, ...(effSv > 0 ? { schemaVersion: effSv } : {}) },
                !rUid,
              );
              bindViewer(sid, pe.viewerScope);
              if (pe.viewerRev > vb.aclEpoch) vb.aclEpoch = pe.viewerRev;
              if (effSeq > vb.sq) vb.sq = effSeq;
              let j: JsonValue | undefined;
              let deps = baseDeps;
              try {
                j = JSON.parse(t) as JsonValue;
                deps = v1MergeResponseMembers(baseDeps, j, vb.nodeTags);
              } catch {
                j = undefined;
              }
              const entry: V1Entry = {
                k: l1k,
                l2k,
                sk,
                sid,
                d: pe.domain,
                uid: bktInfo(sid).uid || effUid,
                sv: bktInfo(sid).sv ?? effSv,
                vs: pe.viewerScope,
                et: pe.raw,
                dr: pe.domainRev,
                acl: pe.viewerRev,
                aclBg: vb.aclBg,
                re: effRe,
                reGen: vb.reGen,
                sq: effSeq,
                cGen: vb.cGen,
                deps,
                t,
                ...(j !== undefined ? { j } : {}),
                n: utf8ByteLength(t),
              };
              if (putV1(entry)) saveV1L2(bktInfo(sid), vb, entry);
            }
            return [200, r.statusText, rh, t, et, false];
          }

          return [r.status, r.statusText, rh, r.status === 204 || r.status === 304 ? null : await r.arrayBuffer(), et, false];
        })().finally(() => {
          if (fly.get(fk) === cur) fly.delete(fk);
        }),
      });
      fly.set(fk, cur);
    }

    const ref = sl;
    const [s, st, rh, body, et, m3] = await (!sig
      ? ref.p
      : new Promise<Awaited<typeof ref.p>>((res, rej) => {
          const ab = () => {
            if (--ref.w <= 0) ref.ac.abort();
            rej(new DOMException('Aborted', 'AbortError'));
          };
          sig.addEventListener('abort', ab, { once: true });
          ref.p.then(res, rej).finally(() => sig.removeEventListener('abort', ab));
        }));
    if (s === 200 && v1EtagHit(inm, et)) {
      const eNow = v1l1.get(l1k);
      return new Response(null, {
        status: 304,
        headers: eNow ? v1RespHeaders(m3 ? '304' : undefined, eNow) : rh,
      });
    }
    return new Response(body instanceof ArrayBuffer ? body.slice(0) : body, { status: s, statusText: st, headers: rh });
  };

  return {
    b: setStoreBases,
    r: request,
    e: applyStoreEvents,
    t: seedIncomingTrees,
    v: evictOne,
    n(nodeId: string): void {
      if (dead() || !nodeId) return;
      for (const e of v1l1.values()) {
        const j = e.j !== undefined ? e.j : (e.j = JSON.parse(e.t) as JsonValue);
        const s = v1StripNodeFromJson(j, nodeId);
        if (s.changed) {
          const nt = JSON.stringify(s.next);
          const nn = utf8ByteLength(nt);
          l1Adj(nn - e.n, 0);
          e.j = s.next;
          e.t = nt;
          e.n = nn;
        }
      }
    },
    d(storeId?: string): void {
      const vb = vbks.get((storeId ?? '').trim() || def());
      if (vb) vb.confirmed = false;
    },
    k(storeId: string): void {
      clearStoreV1(storeId);
    },
    w(): void {
      for (const s of fly.values()) {
        try { s.ac.abort(); } catch {}
      }
      fly.clear();
      let bytes = 0;
      const count = v1l1.size;
      for (const e of v1l1.values()) bytes += e.n;
      v1l1.clear();
      vbks.clear();
      if (bytes || count) l1Adj(-bytes, -count);
    },
  };
}

const AUTH_REBOOTSTRAP_KEY = 'imp.ds.auth_rebootstrap.v1';
const AUTH_PROBE_TIMEOUT_MS = 3_000;

const readAuthRebootstrapFlag = (win?: Window | null): boolean => {
  try {
    return getWebStorage('session', win ?? (typeof window !== 'undefined' ? window : null))?.getItem(AUTH_REBOOTSTRAP_KEY) === '1';
  } catch {
    return false;
  }
};

const setAuthRebootstrapFlag = (win?: Window | null): boolean => {
  try {
    const ss = getWebStorage('session', win ?? (typeof window !== 'undefined' ? window : null));
    if (!ss) return false;
    ss.setItem(AUTH_REBOOTSTRAP_KEY, '1');
    return true;
  } catch {
    return false;
  }
};

function clearAuthRebootstrapFlag(win?: Window | null): void {
  try {
    getWebStorage('session', win ?? (typeof window !== 'undefined' ? window : null))?.removeItem(AUTH_REBOOTSTRAP_KEY);
  } catch { /* storage unavailable */ }
}

async function isUnauthenticatedStatusResponse(r: Response): Promise<boolean> {
  if (r.status === 401) return true;
  if (r.ok) {
    const d: unknown = await r.json().catch(() => null);
    return isObj(d) && d['auth_required'] === true && d['authenticated'] === false;
  }
  return false;
}

const AUTH_GATE_CSS = `@layer widgets{
.imp-wb-auth-gate{display:grid;place-items:center;min-block-size:100dvh;inline-size:100%;padding:var(--imp-space-5);background:var(--imp-surface-1);color:var(--imp-fg);font-family:var(--imp-font-sans);box-sizing:border-box}
.imp-wb-auth-card{display:flex;flex-direction:column;gap:var(--imp-space-3);inline-size:min(28rem,100%);padding:var(--imp-space-5);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-lg);background:var(--imp-surface-2);box-sizing:border-box;min-inline-size:0}
.imp-wb-auth-title{margin:0;font-size:var(--imp-fs-lg);font-weight:var(--imp-fw-semibold);line-height:1.3;color:var(--imp-fg)}
.imp-wb-auth-body,.imp-wb-auth-hint{margin:0;font-size:var(--imp-fs-sm);line-height:1.5;color:var(--imp-fg-muted);overflow-wrap:anywhere}
.imp-wb-auth-hint{font-size:var(--imp-fs-xs)}
.imp-wb-auth-code{padding:0 var(--imp-space-1);border:var(--imp-border-width) solid var(--imp-border-subtle);border-radius:var(--imp-radius-xs);background:var(--imp-surface-3);color:var(--imp-fg);font-family:var(--imp-font-mono);font-size:var(--imp-fs-xs)}
.imp-wb-auth-actions{display:flex;flex-wrap:wrap;align-items:center;gap:var(--imp-space-2);padding-block-start:var(--imp-space-1);min-inline-size:0}
.imp-wb-auth-btn{appearance:none;display:inline-flex;align-items:center;justify-content:center;flex:1 1 10rem;min-inline-size:0;min-block-size:var(--imp-control-md);padding:var(--imp-space-2) var(--imp-space-3);border:var(--imp-border-width) solid var(--imp-border-strong);border-radius:var(--imp-radius-md);background:var(--imp-surface-3);color:var(--imp-fg);font-family:inherit;font-size:var(--imp-fs-sm);font-weight:var(--imp-fw-medium);text-decoration:none;text-align:center;cursor:pointer;touch-action:manipulation;box-sizing:border-box}
.imp-wb-auth-btn-primary{border-color:var(--imp-accent);background:var(--imp-accent-soft);color:var(--imp-on-accent-soft);font-weight:var(--imp-fw-semibold)}
.imp-wb-auth-btn:hover:not(:disabled){border-color:var(--imp-accent)}
.imp-wb-auth-btn:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:2px}
.imp-wb-auth-btn:disabled{opacity:0.65;cursor:default}
.imp-wb-auth-status{margin:0;padding:var(--imp-space-2) var(--imp-space-3);border-radius:var(--imp-radius-sm);background:var(--imp-danger-soft);color:var(--imp-on-danger-soft);font-size:var(--imp-fs-xs);line-height:1.45;overflow-wrap:anywhere}
.imp-wb-auth-status[data-tone='ok']{background:var(--imp-ok-soft);color:var(--imp-on-ok-soft)}
.imp-wb-auth-status[hidden]{display:none}
@media (any-pointer:coarse){.imp-wb-auth-btn{min-block-size:var(--imp-touch-min)}}
}`;

const authGateStyled = new WeakSet<Document>();
function ensureAuthGateCss(doc: Document): void {
  if (authGateStyled.has(doc)) return;
  const Ctor = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!Ctor || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const sheet = new Ctor();
    sheet.replaceSync(AUTH_GATE_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, sheet];
    authGateStyled.add(doc);
  } catch { /* ignore in non-CSSOM harnesses */ }
}

async function fetchAuthEndpoint(
  client: Pick<ImpClient, 'fetch'>,
  binding: DirectStoreBinding | null,
  subPath: '/api/auth/status' | '/api/auth/logout',
  method: 'GET' | 'POST',
): Promise<Response> {
  const init: RequestInit = {
    method,
    cache: 'no-store',
    credentials: 'same-origin',
    headers: { accept: 'application/json' },
    signal: AbortSignal.timeout(AUTH_PROBE_TIMEOUT_MS),
  };
  if (binding) {
    const quiet: DirectStoreBinding = { ...binding, onAuthRequired: undefined };
    return storeFetch(client, quiet, undefined, subPath, init);
  }
  return client.fetch(subPath, init);
}

async function probeAuthenticated(
  client: Pick<ImpClient, 'fetch'>,
  binding: DirectStoreBinding | null,
): Promise<'ok' | 'unauth' | 'error'> {
  try {
    const r = await fetchAuthEndpoint(client, binding, '/api/auth/status', 'GET');
    if (r.ok) {
      const d: unknown = await r.json().catch(() => null);
      if (isObj(d) && d['authenticated'] === true) return 'ok';
      if (isObj(d) && d['auth_required'] === true && d['authenticated'] === false) return 'unauth';
    }
    return r.status === 401 ? 'unauth' : 'error';
  } catch {
    return 'error';
  }
}

async function tryClearStaleCookieAndProbe(
  client: Pick<ImpClient, 'fetch'>,
  binding: DirectStoreBinding | null,
): Promise<'ok' | 'unauth' | 'error'> {
  try {
    const logout = await fetchAuthEndpoint(client, binding, '/api/auth/logout', 'POST');
    if (!logout.ok) return 'unauth';
  } catch {
    return 'error';
  }
  return probeAuthenticated(client, binding);
}

export interface DirectStoreAuthExpiredOptions {
  readonly root: HTMLElement;
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly binding?: DirectStoreBinding | null;
  readonly basePath?: string;
  readonly teardown?: () => void;
  readonly navigate?: ((url: string) => void) | null;
  readonly win?: Window | null;
}

/**
 * Replaces the workbench shell with an actionable Sign-in / Pair prompt when a
 * Direct-Store / `StaticUiHost` session fails with `401 Unauthorized`, avoiding
 * both an infinite `Reconnecting…` skeleton loop and an infinite `/` reload loop.
 */
export function renderDirectStoreAuthRequired(opts: DirectStoreAuthExpiredOptions): HTMLElement {
  const { root, client } = opts;
  const doc = root.ownerDocument;
  const binding = opts.binding ?? null;
  const bp = (opts.basePath ?? '').replace(/\/+$/, '');
  const homeUrl = `${bp}/`;
  const pairUrl = `${bp}/pair`;
  ensureAuthGateCss(doc);

  const main = doc.createElement('main');
  main.className = 'imp-wb-auth-gate';
  main.dataset['impAuthRequired'] = '1';
  main.dataset['impSignedOut'] = '1';

  const card = doc.createElement('section');
  card.className = 'imp-wb-auth-card';
  card.setAttribute('aria-labelledby', 'imp-wb-auth-title');

  const title = doc.createElement('h1');
  title.id = 'imp-wb-auth-title';
  title.className = 'imp-wb-auth-title';
  title.textContent = 'Sign in required';

  const body = doc.createElement('p');
  body.className = 'imp-wb-auth-body';
  const storeId = binding?.activeStoreId?.trim() || '';
  if (storeId) {
    const storeCode = doc.createElement('code');
    storeCode.className = 'imp-wb-auth-code';
    storeCode.textContent = storeId;
    body.append(
      'Your session for store ',
      storeCode,
      ' is missing or expired. Reconnect retries are paused until you pair this browser or sign in again.',
    );
  } else {
    body.textContent =
      'Your store session is missing or expired. Reconnect retries are paused until you pair this browser or sign in again.';
  }

  const actions = doc.createElement('div');
  actions.className = 'imp-wb-auth-actions';

  const pairLink = doc.createElement('a');
  pairLink.className = 'imp-wb-auth-btn imp-wb-auth-btn-primary';
  pairLink.dataset['part'] = 'pair-link';
  pairLink.href = pairUrl;
  pairLink.textContent = 'Pair this browser';

  const retryBtn = doc.createElement('button');
  retryBtn.type = 'button';
  retryBtn.className = 'imp-wb-auth-btn';
  retryBtn.dataset['part'] = 'retry-btn';
  retryBtn.textContent = 'Retry connection';

  const hint = doc.createElement('p');
  hint.className = 'imp-wb-auth-hint';
  const cmdCode = doc.createElement('code');
  cmdCode.className = 'imp-wb-auth-code';
  cmdCode.textContent = 'imp pair';
  hint.append('Need a pairing code? Run ', cmdCode, ' in your terminal.');

  const status = doc.createElement('p');
  status.className = 'imp-wb-auth-status';
  status.dataset['part'] = 'auth-status';
  status.setAttribute('role', 'status');
  status.setAttribute('aria-live', 'polite');
  status.hidden = true;

  retryBtn.addEventListener('click', () => {
    if (retryBtn.disabled) return;
    retryBtn.disabled = true;
    retryBtn.textContent = 'Checking\u2026';
    status.hidden = true;
    status.textContent = '';
    void (async () => {
      let res = await probeAuthenticated(client, binding);
      if (res === 'unauth') {
        res = await tryClearStaleCookieAndProbe(client, binding);
      }
      if (!root.contains(main)) return;
      if (res === 'ok') {
        clearAuthRebootstrapFlag(opts.win);
        if (opts.navigate) {
          try { opts.navigate(homeUrl); return; } catch { /* fall through */ }
        }
      }
      retryBtn.disabled = false;
      retryBtn.textContent = 'Retry connection';
      status.hidden = false;
      status.dataset['tone'] = res === 'ok' ? 'ok' : 'danger';
      status.textContent = res === 'ok'
        ? 'Session restored. Reload the page to continue.'
        : res === 'unauth'
          ? 'Still unauthorized (401). Pair this browser or restart your local server.'
          : 'Server unreachable. Check that imp is running and try again.';
    })();
  });

  actions.append(pairLink, retryBtn);
  card.append(title, body, actions, hint, status);
  main.appendChild(card);
  root.replaceChildren(main);
  try { pairLink.focus({ preventScroll: true }); } catch { /* ignore */ }
  return main;
}

/**
 * Handles a confirmed `401` on Direct-Store / `StaticUiHost`: tears down the
 * active shell immediately (stopping SSE/fetch retries and skeleton shimmer),
 * renders the Sign-in / Pair prompt, and performs at most one session-guarded
 * stale-cookie logout + `/api/auth/status` re-bootstrap so a stale `HttpOnly`
 * cookie blocking loopback auto-auth recovers cleanly without ever looping.
 */
export async function handleDirectStoreAuthExpired(
  opts: DirectStoreAuthExpiredOptions,
): Promise<'recovered' | 'prompted'> {
  opts.teardown?.();
  const gate = renderDirectStoreAuthRequired(opts);
  const binding = opts.binding ?? null;
  if (opts.navigate && binding && !readAuthRebootstrapFlag(opts.win) && setAuthRebootstrapFlag(opts.win)) {
    const res = await tryClearStaleCookieAndProbe(opts.client, binding);
    if (res === 'ok' && opts.root.contains(gate)) {
      const homeUrl = `${(opts.basePath ?? '').replace(/\/+$/, '')}/`;
      try { opts.navigate(homeUrl); return 'recovered'; } catch { /* stay on prompt */ }
    }
  }
  return 'prompted';
}

