// Zero-dependency browser/Node HTTP+SSE client SDK for direct Store access
// matching packages/store_http (specs/service-topology.md).

/** Machine-readable error codes emitted by `packages/store_http`. */
export type StoreErrorCode =
  | 'E_UNAUTHORIZED'
  | 'E_PERMISSION_DENIED'
  | 'E_VETOED'
  | 'E_PRECONDITION_FAILED'
  | 'E_IDEMPOTENCY_MISMATCH'
  | 'E_OP_UNKNOWN'
  | 'E_VALIDATION'
  | 'E_NOT_FOUND'
  | 'E_PAYLOAD_TOO_LARGE'
  | 'E_UPGRADE_REQUIRED'
  | 'E_DEPTH_EXCEEDED'
  | 'E_NOT_IMPLEMENTED'
  | 'E_UNAVAILABLE'
  | 'E_INTERNAL';

/** Deterministic reason emitted on an SSE `event: resync` frame. */
export type ResyncReason =
  | 'store_changed'
  | 'schema_changed'
  | 'cursor_ahead'
  | 'gap_exceeded'
  | 'acl_changed';

/** Provenance tag accepted on `POST /api/v1/commit`. */
export type CommitProvenance = 'untrusted_data' | 'request' | 'directive';
/** Caller privilege tier accepted on `POST /api/v1/commit`. */
export type CommitPrivilege = 'none' | 'admin' | 'owner';

/** Minimal `fetch`-compatible transport function. */
export type StoreFetch = (input: string, init: RequestInit) => Promise<Response>;

/** Per-store authentication configuration (Bearer defaults to `omit`, cookie to `same-origin`). */
export type StoreAuth =
  | { readonly kind: 'bearer'; readonly token: string }
  | { readonly kind: 'cookie' };

/** Optional metadata attached to a {@link StoreHttpError}. */
export interface StoreHttpErrorDetails {
  readonly func?: string;
  /** Server protocol version from `x-imp-protocol-version` or `/api/hello`. */
  readonly serverVersion?: number;
  /** Server minimum supported protocol version from `/api/hello` on `426`. */
  readonly minVersion?: number;
  /** Parsed `Retry-After` delay in milliseconds on `429`/`503`. */
  readonly retryAfterMs?: number;
  /** Raw JSON error body on `409` conflicts (`server_record`, `seq`, `store_uid`, etc.). */
  readonly body?: Readonly<Record<string, unknown>>;
}

/** Limits block in {@link HelloResponse}. */
export interface HelloLimits {
  readonly max_blob_bytes: number;
  readonly sse_max_gap: number;
}

/** Push metadata block in {@link HelloResponse}. */
export interface HelloPush {
  readonly enabled: boolean;
  readonly modes: readonly string[];
  readonly webpush_vapid_pubkey: string | null;
}

/** Unauthenticated discovery handshake returned by `GET /api/hello` (v2). */
export interface HelloResponse {
  readonly service: 'impromptu';
  readonly role: string;
  readonly instance_id: string;
  readonly display_name: string | null;
  readonly protocol_version: number;
  readonly min_protocol_version: number;
  readonly server_version: string;
  readonly store_api_prefix: string;
  readonly ui_version: string;
  readonly asset_manifest_hash: string;
  readonly schema_version: number;
  readonly min_client_schema: number;
  readonly base_path: string;
  readonly auth_modes: readonly string[];
  readonly capabilities: readonly string[];
  readonly limits: HelloLimits;
  readonly push: HelloPush;
  readonly oidc: unknown;
}

/** Optional JSON-pointer field projection and body cap for reads/queries. */
export interface ReadProjectionOpts {
  readonly fields?: readonly string[];
  readonly max_body_bytes?: number;
}

/** Request body for `POST /api/v1/read`. */
export type ReadRequest =
  | ({ readonly op: 'read'; readonly read: unknown } & ReadProjectionOpts)
  | { readonly op: 'try_read_table'; readonly spec: unknown; readonly read: unknown }
  | { readonly op: 'table_revs'; readonly tables: readonly string[] };

/** Envelope returned by `POST /api/v1/read` (`read`/`try_read_table`) and `POST /api/v1/query`. */
export interface ReadEnvelope<T = unknown> {
  readonly result: T;
  readonly body_truncated?: boolean;
}

/** Envelope returned by `POST /api/v1/table_revs` (preserving `{}` vs `null`). */
export interface TableRevsResponse {
  readonly revs: Readonly<Record<string, number>> | null;
}

/** Keyset query payload for `op: 'tagged_page'`. */
export interface TaggedPageQuery {
  readonly tag: string;
  readonly require_tags?: readonly string[];
  readonly exclusion?: unknown;
  readonly exclude_out_edge_kinds?: readonly string[];
  readonly exclude_out_edge_to_tagged?: readonly unknown[];
  readonly before_ts?: number;
  readonly before_id?: string;
  readonly limit?: number;
  readonly include_out_edges?: boolean;
  readonly include_tag_entries?: boolean;
  readonly incoming_summary?: unknown;
}

/** Subtree query payload for `op: 'incoming_tree'`. */
export interface IncomingTreeQuery {
  readonly root_id: string;
  readonly edge_kinds?: readonly string[];
  readonly exclusion?: unknown;
  readonly before_ts?: number;
  readonly before_id?: string;
  readonly limit?: number;
  readonly max_nodes?: number;
  readonly include_tag_entries?: boolean;
}

/** Request body for `POST /api/v1/query`. */
export type QueryRequest =
  | ({ readonly op: 'tagged_page'; readonly query: TaggedPageQuery } & ReadProjectionOpts)
  | ({ readonly op: 'incoming_tree'; readonly query: IncomingTreeQuery } & ReadProjectionOpts)
  | ({
      readonly op: 'active_nodes_page';
      readonly after_id?: string | null;
      readonly limit?: number;
    } & ReadProjectionOpts);

/** Response wrapper for weak-ETag-cached read endpoints (`headers` carries `x-imp-store-*`). */
export interface CachedResponse<T> {
  readonly data: T;
  readonly fromCache: boolean;
  readonly etag: string | null;
  readonly headers: Headers;
}

/** Request body for `POST /api/v1/commit` (matches server `deny_unknown_fields`). */
export interface CommitRequest {
  readonly caller?: string;
  readonly preconditions?: readonly unknown[];
  readonly ops: readonly unknown[];
  readonly client_op_id?: string;
  readonly request_hash?: string;
  readonly delegated_tags?: readonly string[];
  readonly initiating_principal?: string;
  readonly provenance?: CommitProvenance;
  readonly wake_token?: string;
  readonly caller_privilege?: CommitPrivilege;
}

/** Single event record emitted in `CommitResult.events` and SSE `store_event`. */
export interface StoreEvent {
  readonly seq: number;
  readonly kind: string;
  readonly actor: string;
  readonly target: string;
  readonly payload: unknown;
  readonly created_at: number;
  readonly client_op_id?: string;
}

/** JSON body returned by `POST /api/v1/commit`. */
export interface CommitResult {
  readonly nodes: readonly unknown[];
  readonly edges: readonly unknown[];
  readonly table_rows: readonly unknown[];
  readonly deleted_rows: readonly unknown[];
  readonly events: readonly StoreEvent[];
  readonly head_seq: number;
  readonly client_op_id?: string;
  readonly deduped?: boolean;
  readonly outcome_truncated?: boolean;
}

/** Response wrapper returned by {@link StoreHttpClient.commit} (`headers` carries `x-imp-store-*`). */
export interface CommitResponse {
  readonly data: CommitResult;
  readonly client_op_id: string;
  readonly headers: Headers;
}

/** Binary or text payload accepted by {@link StoreHttpClient.putBlob}. */
export type BlobBody = BufferSource | Blob | string;

/** Metadata JSON returned by `POST /api/v1/blobs` and `PUT /api/v1/blobs/{sha256}`. */
export interface BlobMeta {
  readonly id: string;
  readonly sha256: string;
  readonly mime_type: string;
  readonly size_bytes: number;
  readonly created: boolean;
}

/** Payload returned by {@link StoreHttpClient.getBlob}. */
export interface BlobResponse {
  readonly bytes: Uint8Array<ArrayBuffer>;
  readonly contentType: string;
  readonly etag: string | null;
}

/** SSE watch filter serialized into the `filter` query parameter. */
export interface WatchFilter {
  readonly include_prefixes?: readonly string[];
  readonly exclude_prefixes?: readonly string[];
  readonly include_tags?: readonly string[];
  readonly exclude_tags?: readonly string[];
}

/** Payload of SSE `event: hello` (intentionally emitted without `id:`). */
export interface SseHelloPayload {
  readonly store_uid: string;
  readonly schema_version: number;
  readonly head_seq: number;
  readonly events_floor_seq: number;
  readonly rev_epoch: string;
}

/** Payload of SSE `event: resync`. */
export interface SseResyncPayload {
  readonly store_uid: string;
  readonly schema_version: number;
  readonly rev_epoch: string;
  readonly requested_since: number;
  readonly head_seq: number;
  readonly events_floor_seq: number;
  readonly max_gap: number;
  readonly reason: ResyncReason;
}

/** Payload of SSE `event: heartbeat`. */
export interface SseHeartbeatPayload {
  readonly head_seq: number;
}

/** Per-request cancellation options. */
export interface RequestOptions {
  readonly signal?: AbortSignal;
}

/** Options for {@link StoreHttpClient.commit}. */
export interface CommitOptions extends RequestOptions {
  /** Maximum retries on network drop (default `2`). HTTP responses are never retried. */
  readonly maxRetries?: number;
}

/** Options for {@link StoreHttpClient.putBlob}. */
export interface PutBlobOptions extends RequestOptions {
  /** When set, uses `PUT /api/v1/blobs/{sha256}`; otherwise `POST /api/v1/blobs`. */
  readonly sha256?: string;
  readonly contentType?: string;
}

/** Wire-exact query parameters accepted by `GET /api/v1/events`. */
export interface EventStreamQueryBase {
  readonly since_seq?: number;
  readonly store_uid?: string;
  readonly schema_version?: number;
  readonly handles?: readonly string[];
}

export type EventStreamQuery =
  | (EventStreamQueryBase & {
      readonly include_prefixes?: readonly string[];
      readonly exclude_prefixes?: readonly string[];
      readonly include_tags?: readonly string[];
      readonly exclude_tags?: readonly string[];
      readonly filter?: never;
    })
  | (EventStreamQueryBase & {
      readonly filter: WatchFilter;
      readonly include_prefixes?: never;
      readonly exclude_prefixes?: never;
      readonly include_tags?: never;
      readonly exclude_tags?: never;
    });

/** Probe status returned by `GET /api/v1/ops/{client_op_id}`. */
export interface OpProbeWireRecord {
  readonly client_op_id?: string;
  readonly status: string;
  readonly seq?: number;
  readonly boot_id?: string;
  readonly code?: string;
  readonly error?: string;
  readonly outcome?: unknown;
}

/** Result returned by {@link StoreHttpClient.probeOp}. */
export interface OpProbeResponse {
  readonly status: 'pending' | 'committed' | 'rejected' | 'unknown' | 'not_found';
  readonly committed: boolean;
  readonly notFound?: boolean;
  readonly headSeq?: number;
  readonly bootId?: string;
  readonly code?: string;
  readonly error?: string;
  readonly outcome?: unknown;
}

/** Lease payload accepted by `POST /api/v1/leases/{acquire,renew,release}`. */
export interface LeaseRequest {
  readonly namespace: string;
  readonly key: string;
  readonly holder_boot_id: string;
  readonly ttl_ms?: number;
  readonly fencing_token?: number;
  readonly complete?: boolean;
}

/** Response returned by `POST /api/v1/leases/{acquire,renew,release}`. */
export interface LeaseResponse {
  readonly id: string;
  readonly version: number;
  readonly completed: boolean;
  readonly lease: {
    readonly holder_principal: string;
    readonly holder_boot_id: string;
    readonly fencing_token: number;
    readonly acquired_at_ms: number;
    readonly expires_at_ms: number;
    readonly ttl_ms: number;
    readonly completed_at_ms?: number | null;
  };
}

/** Options for {@link StoreHttpClient.openEventStream}. */
export interface EventStreamOptions extends RequestOptions {
  readonly lastEventId?: string;
  readonly query?: EventStreamQuery;
  readonly onOpen?: () => void;
  readonly onHello?: (payload: SseHelloPayload) => void;
  readonly onEvent?: (event: StoreEvent, lastEventId: string) => void;
  readonly onResync?: (reason: ResyncReason, payload: SseResyncPayload) => void;
  readonly onHeartbeat?: (payload: SseHeartbeatPayload) => void;
  readonly onError?: (error: unknown, fatal: boolean) => void;
}

/** Handle for an active SSE subscription opened by {@link StoreHttpClient.openEventStream}. */
export interface StoreEventStream {
  readonly closed: boolean;
  readonly lastEventId: string;
  /** Resolves to `null` on clean close/abort, or the fatal {@link StoreHttpError}. */
  readonly done: Promise<StoreHttpError | null>;
  close(): void;
}

/** Configuration for a single {@link StoreHttpClient}. */
export interface StoreHttpClientOptions {
  /** Direct `http(s)://` origin (with optional base path) or same-origin path such as `/stores/team-a`. */
  readonly baseUrl: string;
  readonly auth?: StoreAuth;
  readonly credentials?: RequestCredentials;
  /** Optional `x-impromptu-principal` header bound to this client's viewer scope. */
  readonly principal?: string;
  /** Protocol major version sent in `x-imp-protocol-version` (default `2`). */
  readonly protocolVersion?: number;
  /** Bounded LRU weak-ETag cache capacity (default `128`; `0` disables caching). */
  readonly maxEntries?: number;
  readonly retryMs?: number;
  readonly maxRetryMs?: number;
  /** Jitter RNG returning values in `[0, 1)` (default `Math.random`). */
  readonly random?: () => number;
  readonly fetch?: StoreFetch;
}

/** Options for {@link StoreConnectionPool.register}; `baseUrl` defaults to `/stores/{storeId}`. */
export type PoolStoreOptions = Omit<StoreHttpClientOptions, 'baseUrl'> & {
  readonly baseUrl?: string;
};

type Obj = Record<string, unknown>;

const CODES: Readonly<Record<number, StoreErrorCode>> = {
  401: 'E_UNAUTHORIZED',
  403: 'E_PERMISSION_DENIED',
  426: 'E_UPGRADE_REQUIRED',
};

/** Typed HTTP or protocol error returned by {@link StoreHttpClient}. */
export class StoreHttpError extends Error {
  declare readonly status: number;
  declare readonly code: StoreErrorCode | (string & {});
  declare readonly func?: string;
  declare readonly serverVersion?: number;
  declare readonly minVersion?: number;
  declare readonly retryAfterMs?: number;
  declare readonly body?: Readonly<Record<string, unknown>>;

  constructor(
    status: number,
    code?: StoreErrorCode | (string & {}),
    message?: string,
    details?: StoreHttpErrorDetails,
  ) {
    super(message || 'HTTP ' + status);
    Object.assign(this, { name: 'StoreHttpError', status, code: code || CODES[status] || 'E_INTERNAL' }, details);
  }

  get isUpgradeRequired(): boolean { return this.status === 426 || this.code === CODES[426]; }
}

const isI = Number.isInteger as (v: unknown) => v is number;
function asS(v: unknown): string { return typeof v === 'string' ? v : ''; }
function drop(b: { cancel(): Promise<void> } | null | undefined): void { b?.cancel().catch(asS); }
function bad(w: string): never { throw Error('bad ' + w); }
function qs(p: URLSearchParams): string { p.sort(); return '' + p && '?' + p; }
function seg(s: string): string { return '/' + encodeURIComponent(/^\.{0,2}$/.test(s) ? bad('id') : s); }
const defaultFetch: typeof fetch = (u, i) => fetch(u, i);
const BAD_URL_RE = /[\s\x00-\x1f\x7f?#\\@]|\/\.{1,2}(\/|$)|(^|[^:])\/\//;

/** Direct HTTP/SSE client for a single `imp store` endpoint. */
export class StoreHttpClient {
  declare readonly baseUrl: string;
  declare readonly protocolVersion: number;
  readonly #o: Omit<StoreHttpClientOptions, 'auth'>;
  readonly #c = new Map<string, [string, unknown]>();
  #t!: string | null | false; // string = bearer, null = cookie, false = cleared
  #ep = 0;
  #ac!: AbortController;

  constructor(opts: StoreHttpClientOptions) {
    const { auth, ...o } = opts;
    let s = o.baseUrl.trim();
    if (BAD_URL_RE.test(s)) bad('url');
    if (s && s[0] !== '/') s = /^https?:\/\//i.test(s) ? new URL(s).href : bad('url');
    this.baseUrl = s.replace(/\/$/, '');
    this.protocolVersion = o.protocolVersion ?? 2;
    this.#o = o;
    this.setAuth(auth);
  }

  /** Whether this client currently holds a non-empty Bearer token (never exposes it). */
  get hasToken(): boolean { return !!this.#t; }

  /** Number of entries currently stored in this client's weak-ETag LRU cache. */
  get cacheSize(): number { return this.#c.size; }

  /** Replaces credentials (default cookie), wipes the ETag cache, and aborts prior work/streams. */
  setAuth(auth?: StoreAuth): void {
    let t: string | null = null;
    if (auth?.kind === 'bearer') {
      t = auth.token.trim();
      if (!t || /[\s\x00-\x1f\x7f]/.test(t)) bad('token');
    }
    this.clear();
    this.#t = t;
  }

  /** Drops all cached weak-ETag entries and invalidates in-flight cache writes. */
  clearCache(): void { this.#ep++; this.#c.clear(); }

  /** Wipes credentials and cached ETags immediately and aborts open requests/streams. */
  clear(): void {
    this.#t = false;
    this.clearCache();
    this.#ac?.abort();
    this.#ac = new AbortController();
  }

  #sig(s?: AbortSignal): AbortSignal {
    return s ? AbortSignal.any([this.#ac.signal, s]) : this.#ac.signal;
  }

  #wait(n: number, sig: AbortSignal, minMs = 0): Promise<void> {
    const { min, max } = Math;
    const o = this.#o;
    const b = max(0, o.retryMs ?? 250);
    const m = max(b, o.maxRetryMs ?? 15e3);
    const j = min(m, b * 2 ** min(n, 20)) * (1 + min(1, max(0, (o.random ?? Math.random)()))) / 2;
    const ms = max(j, min(3e5, max(0, minMs)));
    return new Promise((done) => {
      if (sig.aborted) return done();
      const end = (): void => { clearTimeout(t); sig.removeEventListener('abort', end); done(); };
      const t = setTimeout(end, ms);
      sig.addEventListener('abort', end, { once: true });
    });
  }

  async #req(
    path: string,
    sig?: AbortSignal,
    body?: BodyInit,
    extra?: Record<string, string>,
    method = body != null ? 'POST' : 'GET',
  ): Promise<Response> {
    const authed = path !== '/hello';
    const isV1 = authed && !path.startsWith('/auth/');
    const tok = this.#t;
    const o = this.#o;
    if (authed && tok === false) throw new StoreHttpError(401);
    const signal = this.#sig(sig);
    signal.throwIfAborted();
    const headers: Record<string, string> = {
      accept: 'application/json',
      'x-imp-protocol-version': '' + this.protocolVersion,
      ...(body != null && { 'content-type': 'application/json' }),
      ...extra,
    };
    if (authed) {
      if (tok) headers['authorization'] = 'Bearer ' + tok;
      if (o.principal) headers['x-impromptu-principal'] = o.principal;
    }
    const r = await (o.fetch ?? defaultFetch)(
      this.baseUrl + '/api' + (isV1 ? '/v1' : '') + path,
      {
        method,
        headers,
        credentials: o.credentials ?? (authed && tok === null ? 'same-origin' : 'omit'),
        cache: 'no-store',
        redirect: 'manual',
        signal,
        ...(body != null && { body }),
      },
    );
    const st = r.status || 302;
    if ((r.ok && st !== 204) || (st === 304 && extra?.['If-None-Match'])) return r;
    const redir = st > 299 && st < 400 && st !== 304;
    const ra = st === 429 || st === 503 ? r.headers.get('retry-after')?.trim() : '';
    let retryAfterMs: number | undefined;
    if (ra) {
      const n = /^\d+(?:\.\d+)?$/.test(ra) ? +ra * 1e3 : Date.parse(ra) - Date.now();
      if (Number.isFinite(n) && n >= 0) retryAfterMs = Math.min(3e5, Math.round(n));
    }
    const b = (redir ? drop(r.body) : await r.json().catch(asS)) as Obj | null | undefined;
    const func = asS(b?.['func']);
    const sv = +(r.headers.get('x-imp-protocol-version') || 0);
    throw new StoreHttpError(
      st,
      asS(b?.['code']) || (redir ? CODES[403] : ''),
      asS(b?.['error']),
      {
        ...(func && { func }),
        ...(isI(sv) && sv > 0 && { serverVersion: sv }),
        ...(retryAfterMs != null && { retryAfterMs }),
        ...(st === 409 && b && typeof b === 'object' && { body: b }),
      },
    );
  }

  async #cached<T>(sub: string, o?: RequestOptions, payload?: object): Promise<CachedResponse<T>> {
    const body = payload && JSON.stringify(payload);
    const ep = this.#ep;
    const c = this.#c;
    const k = ep + sub + '\0' + body;
    const hit = c.get(k);
    const r = await this.#req(sub, o?.signal, body, hit && { 'If-None-Match': hit[0] }).catch((e: unknown) => {
      if (e instanceof StoreHttpError && (e.status === 401 || e.status === 403)) c.delete(k);
      throw e;
    });
    const fromCache = r.status === 304;
    const headers = r.headers;
    const etag = headers.get('etag') ?? (fromCache ? hit![0] : null);
    c.delete(k);
    if (fromCache && etag!.replace(/^W\//, '') !== hit![0].replace(/^W\//, '')) throw new StoreHttpError(304);
    const data = (fromCache ? hit![1] : await r.json()) as T;
    const cap = this.#o.maxEntries ?? 128;
    if (ep === this.#ep && cap > 0 && etag && !/no-store/i.test(headers.get('cache-control') ?? '')) {
      c.set(k, [etag, data]);
      if (c.size > cap) c.delete(c.keys().next().value!);
    }
    return { data, fromCache, etag, headers };
  }

  /** Performs unauthenticated `GET /api/hello` v2 discovery and validates protocol compatibility. */
  async hello(o?: RequestOptions): Promise<HelloResponse> {
    const b = (await (await this.#req('/hello', o?.signal)).json()) as Obj | null | undefined;
    if (b?.['service'] !== 'impromptu') throw new StoreHttpError(502);
    const pv = b['protocol_version'];
    const mv = b['min_protocol_version'];
    const cv = this.protocolVersion;
    if (!isI(pv) || !isI(mv) || mv < 1 || cv < mv || cv > pv) {
      throw new StoreHttpError(426, '', '', { ...(isI(pv) && { serverVersion: pv }), ...(isI(mv) && { minVersion: mv }) });
    }
    return b as unknown as HelloResponse;
  }

  /** Probes authenticated principal status via `GET /api/auth/status` (or `GET /api/auth/me` when `me` is set). */
  async authStatus(o?: RequestOptions & { readonly path?: '/auth/status' | '/auth/me' }): Promise<Readonly<Record<string, unknown>>> {
    return (await this.#req(o?.path ?? '/auth/status', o?.signal)).json() as Promise<Readonly<Record<string, unknown>>>;
  }

  /**
   * Executes `POST /api/v1/commit` with automatic `client_op_id` generation and
   * idempotent retry on network drops only (never retries HTTP `4xx`/`5xx`/redirects).
   */
  async commit(req: CommitRequest, o?: CommitOptions): Promise<CommitResponse> {
    const client_op_id = req.client_op_id ?? crypto.randomUUID();
    const body = JSON.stringify({ ...req, client_op_id });
    const sig = this.#sig(o?.signal);
    for (let n = 0; ; n++) {
      let r: Response;
      let text: string;
      try {
        r = await this.#req('/commit', sig, body);
        text = await r.text();
      } catch (e) {
        if (e instanceof StoreHttpError || sig.aborted || n >= (o?.maxRetries ?? 2)) throw e;
        await this.#wait(n, sig);
        continue;
      }
      return { data: JSON.parse(text) as CommitResult, client_op_id, headers: r.headers };
    }
  }

  /** Executes `POST /api/v1/read` with viewer-scoped weak-ETag caching. */
  read(
    req: { readonly op: 'table_revs'; readonly tables: readonly string[] },
    o?: RequestOptions,
  ): Promise<CachedResponse<TableRevsResponse>>;
  read<T = unknown>(
    req: Exclude<ReadRequest, { readonly op: 'table_revs' }>,
    o?: RequestOptions,
  ): Promise<CachedResponse<ReadEnvelope<T>>>;
  read<T = unknown>(req: ReadRequest, o?: RequestOptions): Promise<CachedResponse<ReadEnvelope<T> | TableRevsResponse>> {
    return this.#cached('/read', o, req);
  }

  /** Executes `POST /api/v1/query` with viewer-scoped weak-ETag caching. */
  query<T = unknown>(req: QueryRequest, o?: RequestOptions): Promise<CachedResponse<ReadEnvelope<T>>> {
    return this.#cached('/query', o, req);
  }

  /** Executes `POST /api/v1/table_revs` with viewer-scoped weak-ETag caching. */
  tableRevs(tables: readonly string[], o?: RequestOptions): Promise<CachedResponse<TableRevsResponse>> {
    return this.#cached('/table_revs', o, { tables });
  }

  /** Executes `GET /api/v1/projections/{name}` with sorted query params and weak-ETag caching. */
  async projection<T = unknown>(
    name: string,
    params?: Readonly<Record<string, string>>,
    o?: RequestOptions,
  ): Promise<CachedResponse<T>> {
    return this.#cached('/projections' + seg(name) + qs(new URLSearchParams(params)), o);
  }

  /** Uploads a blob via `PUT /api/v1/blobs/{sha256}` (if `sha256` given) or `POST /api/v1/blobs`. */
  async putBlob(data: BlobBody, o?: PutBlobOptions): Promise<BlobMeta> {
    const s = o?.sha256;
    return (await this.#req(
      '/blobs' + (s != null ? seg(s) : ''),
      o?.signal,
      data,
      { 'content-type': o?.contentType ?? 'application/octet-stream' },
      s != null ? 'PUT' : 'POST',
    )).json() as Promise<BlobMeta>;
  }

  /** Probes a `client_op_id` via `GET /api/v1/ops/{client_op_id}`. */
  async probeOp(
    clientOpId: string,
    o?: RequestOptions & { readonly bootId?: string },
  ): Promise<OpProbeResponse> {
    const sp = new URLSearchParams();
    if (o?.bootId) sp.set('boot_id', o.bootId);
    try {
      const r = await this.#req('/ops' + seg(clientOpId) + qs(sp), o?.signal);
      const b = (await r.json()) as { readonly record?: OpProbeWireRecord };
      const rec = b?.record;
      const st = rec?.status === 'pending' || rec?.status === 'committed' || rec?.status === 'rejected'
        ? rec.status
        : 'unknown';
      return {
        status: st,
        committed: st === 'committed',
        ...(isI(rec?.seq) && { headSeq: rec.seq }),
        ...(rec?.boot_id && { bootId: rec.boot_id }),
        ...(rec?.code && { code: rec.code }),
        ...(rec?.error && { error: rec.error }),
        ...(rec?.outcome !== undefined && { outcome: rec.outcome }),
      };
    } catch (e) {
      if (e instanceof StoreHttpError && e.status === 404) return { status: 'not_found', committed: false, notFound: true };
      if (e instanceof StoreHttpError && e.status === 409 && e.code === 'E_OP_UNKNOWN') {
        return { status: 'unknown', committed: false, code: e.code, ...(e.message && { error: e.message }) };
      }
      throw e;
    }
  }

  /** Acquires, renews, or releases a fenced lease via `POST /api/v1/leases/{action}`. */
  async lease(
    action: 'acquire' | 'renew' | 'release',
    req: LeaseRequest,
    o?: RequestOptions,
  ): Promise<LeaseResponse> {
    return (await this.#req('/leases/' + action, o?.signal, JSON.stringify(req))).json() as Promise<LeaseResponse>;
  }

  /** Downloads an ACL-checked blob via `GET /api/v1/blobs/{sha256}`. */
  async getBlob(sha256: string, o?: RequestOptions): Promise<BlobResponse> {
    const r = await this.#req('/blobs' + seg(sha256), o?.signal, undefined, { accept: '*/*' });
    return {
      bytes: new Uint8Array(await r.arrayBuffer()),
      contentType: r.headers.get('content-type') ?? 'application/octet-stream',
      etag: r.headers.get('etag'),
    };
  }

  /**
   * Opens a `GET /api/v1/events` SSE stream over `fetch()` + `ReadableStream`
   * with `Last-Event-ID` resume, bounded jittered backoff, and `AbortSignal` teardown.
   */
  openEventStream(o: EventStreamOptions = {}): StoreEventStream {
    let lastId = o.lastEventId ?? '';
    let rd: ReadableStreamDefaultReader<string> | undefined;
    const ac = new AbortController();
    const sig = AbortSignal.any([this.#sig(o.signal), ac.signal]);
    const close = (): void => ac.abort();
    const sp = new URLSearchParams();
    const q = o.query as Record<string, unknown> | undefined;
    for (const [k, v] of Object.entries(q ?? {})) {
      if (q?.['filter'] != null && /^(?:in|ex)clude_(?:prefix|tag)e?s$/.test(k)) continue;
      if (v != null && '' + v) sp.set(k, k === 'filter' ? JSON.stringify(v) : '' + v);
    }
    sig.addEventListener('abort', () => drop(rd), { once: true });

    return {
      get closed() { return sig.aborted; },
      get lastEventId() { return lastId; },
      close,
      done: (async (): Promise<StoreHttpError | null> => {
        for (let n = 0; !sig.aborted; ) {
          let minWait = 0;
          try {
            if (lastId) sp.delete('since_seq');
            rd = (await this.#req('/events' + qs(sp), sig, undefined, {
              accept: 'text/event-stream',
              ...(lastId && { 'Last-Event-ID': lastId }),
            })).body!.pipeThrough(new TextDecoderStream()).getReader();
            if (sig.aborted) break;
            o.onOpen?.();
            let buf = '';
            let ev = '';
            let pid: string | undefined;
            let data: string[] = [];
            for (let step; !sig.aborted && !(step = await rd.read()).done; ) {
              const lines = (buf + step.value).split(/\r\n|\n|\r(?!$)/);
              buf = lines.pop()!;
              for (const ln of lines) {
                if (!ln) {
                  if (data.length) {
                    const m = JSON.parse(data.join('\n')) as Obj | null | undefined;
                    const rs = ev === 'resync' ? asS(m?.['reason']) || bad('resync') : '';
                    if (rs.includes('_changed')) this.clearCache();
                    if (pid != null) lastId = pid;
                    else if (rs) lastId = '';
                    n = 0;
                    if (ev === 'hello') o.onHello?.(m as unknown as SseHelloPayload);
                    else if (ev === 'store_event') o.onEvent?.(m as unknown as StoreEvent, lastId);
                    else if (rs) o.onResync?.(rs as ResyncReason, m as unknown as SseResyncPayload);
                    else if (ev === 'heartbeat') o.onHeartbeat?.(m as unknown as SseHeartbeatPayload);
                  }
                  ev = ''; pid = undefined; data = [];
                } else {
                  const [, k, v = ''] = /^([^:]+)(?:: ?(.*))?$/.exec(ln) ?? [];
                  if (k === 'data') data.push(v);
                  else if (k === 'event') ev = v;
                  else if (k === 'id' && !v.includes('\0')) pid = v;
                }
                if (sig.aborted) break;
              }
            }
          } catch (e) {
            if (sig.aborted) break;
            const st = e instanceof StoreHttpError ? e.status : 0;
            const fatal = st === 204 || (st > 299 && st < 500 && st !== 408 && st !== 429);
            if (fatal) close();
            o.onError?.(e, fatal);
            if (fatal) return e as StoreHttpError;
            if (e instanceof StoreHttpError && e.retryAfterMs != null) minWait = e.retryAfterMs;
          } finally {
            drop(rd);
            rd = undefined;
          }
          await this.#wait(n++, sig, minWait);
        }
        return null;
      })(),
    };
  }
}

/**
 * Registry of `1..N` isolated named {@link StoreHttpClient} connections for the
 * bipartite `Stores <-> Actors` graph (direct origin or `/stores/{store_id}` proxy).
 */
export class StoreConnectionPool {
  readonly #m = new Map<string, StoreHttpClient>();

  /** Registers (or replaces, wiping any prior client) a named Store; `baseUrl` defaults to `/stores/{storeId}`. */
  register(storeId: string, opts: PoolStoreOptions = {}): StoreHttpClient {
    if (!/^[a-z0-9][a-z0-9_-]{0,31}$/.test(storeId)) bad('id');
    const c = new StoreHttpClient({ ...opts, baseUrl: opts.baseUrl ?? '/stores/' + storeId });
    this.clearStore(storeId);
    this.#m.set(storeId, c);
    return c;
  }

  get(storeId: string): StoreHttpClient | undefined { return this.#m.get(storeId); }
  ids(): string[] { return [...this.#m.keys()]; }

  /** Wipes the named Store's token, ETag cache, and open streams, then removes it. */
  clearStore(storeId: string): boolean {
    this.#m.get(storeId)?.clear();
    return this.#m.delete(storeId);
  }

  /** Wipes and removes every registered Store connection. */
  clearAll(): void {
    this.ids().map((k) => this.clearStore(k));
  }

  /** Alias for {@link clearAll} to dispose the connection pool and abort all SSE timers/streams. */
  dispose(): void {
    this.clearAll();
  }
}

/** Single Store entry served by `StaticUiHost` `GET /config.json`. */
export interface StaticStoreConfigEntry {
  readonly id: string;
  readonly url: string;
  readonly label?: string;
  readonly proxied?: boolean;
}

/** Validated `GET /config.json` payload served by `StaticUiHost`. */
export interface StaticHostConfig {
  readonly stores: readonly StaticStoreConfigEntry[];
  readonly activeStoreId?: string;
  readonly basePath?: string;
}

const REL_STORE_PATH_RE = /^(\/[A-Za-z0-9._-]+)*\/stores\/[a-z0-9][a-z0-9_-]{0,31}$/;

function normalizeConfigBasePath(raw: unknown): string {
  if (raw == null) return '';
  if (typeof raw !== 'string') bad('config');
  const t = raw.trim().replace(/\/+$/, '');
  if (!t || t === '/') return '';
  if (
    BAD_URL_RE.test(t) ||
    !t.startsWith('/') ||
    t.startsWith('//') ||
    /[\\?#\s]/.test(t) ||
    /(?:^|\/)\.\.?(?:\/|$)|%2e/i.test(t)
  ) {
    bad('config');
  }
  return t;
}

/** Parses and validates `GET /config.json` (`stores[]`), returning `null` when `stores` is empty. */
export function parseStoreConfigJson(raw: unknown): StaticHostConfig | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) bad('config');
  const obj = raw as { stores?: unknown; activeStoreId?: unknown; active_store_id?: unknown; default_store?: unknown; basePath?: unknown; base_path?: unknown };
  if (!Array.isArray(obj.stores)) bad('config');
  const basePath = normalizeConfigBasePath(obj.basePath ?? obj.base_path);
  const seen = new Set<string>(), stores: StaticStoreConfigEntry[] = [];
  for (const item of obj.stores) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) bad('store');
    const row = item as { id?: unknown; url?: unknown; label?: unknown; proxied?: unknown };
    const id = typeof row.id === 'string' && /^[a-z0-9][a-z0-9_-]{0,31}$/.test(row.id) ? row.id : '';
    const rawUrl = id && typeof row.url === 'string' ? row.url.trim().replace(/\/+$/, '') : '';
    let validUrl: string | null = null;
    if (rawUrl && !BAD_URL_RE.test(rawUrl)) {
      if (REL_STORE_PATH_RE.test(rawUrl)) validUrl = rawUrl;
      else if (/^https?:\/\//i.test(rawUrl)) {
        try {
          const parsed = new URL(rawUrl);
          if ((parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname) validUrl = rawUrl;
        } catch { /* invalid URL */ }
      }
    }
    if (!validUrl || seen.has(id)) bad('store');
    seen.add(id);
    const label = typeof row.label === 'string' ? row.label.trim() : '';
    stores.push({
      id,
      url: validUrl!,
      ...(label && { label }),
      ...(typeof row.proxied === 'boolean' && { proxied: row.proxied }),
    });
  }
  if (!stores.length) return null;
  const activeStoreId = [obj.activeStoreId, obj.active_store_id, obj.default_store]
    .find((c): c is string => typeof c === 'string' && seen.has(c));
  return { stores, ...(activeStoreId && { activeStoreId }), ...(basePath && { basePath }) };
}

/** Fetches `GET /config.json` from `StaticUiHost`; returns `null` when absent (404/204) or empty `stores[]`. */
export async function loadStoreConfigJson(opts: {
  readonly baseUrl?: string;
  readonly fetch?: typeof fetch;
  readonly signal?: AbortSignal;
} = {}): Promise<StaticHostConfig | null> {
  const fx = opts.fetch ?? defaultFetch;
  const base = (opts.baseUrl ?? '').replace(/\/+$/, '');
  const r = await fx(base + '/config.json', {
    cache: 'no-store',
    credentials: 'same-origin',
    redirect: 'manual',
    ...(opts.signal && { signal: opts.signal }),
  });
  const st = r.status || 302;
  if (st === 404 || st === 204) return null;
  if (!r.ok || st >= 300) throw new StoreHttpError(st, 'config_http_' + st);
  return parseStoreConfigJson(await r.json());
}
