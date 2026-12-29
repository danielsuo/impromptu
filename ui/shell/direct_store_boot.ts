// Direct-to-Store Web PWA boot & pure 6-primitive client-side Swarm views (specs/service-topology.md).
// Option B: imp store --http is 100% pure/domain-free; all channels/feed/thread/tasks/agents views are
// computed client-side over /api/v1/query, /api/v1/read, /api/v1/table_revs, /api/v1/commit, /api/v1/events.
// Strictly scoped to ui/shell/ so @imp/core bundle budgets remain untouched.

import { type CommitOp, type EdgeRecord, type NodeRecord, getWebStorage, putRepliesToEdge } from '../core/idb.js';
import { type ImpClient, type ImpClientOptions, createImpClient } from '../core/host/client.js';
import {
  type ConnectionState,
  type InboundSyncEvent,
  type StoreTransport,
  type StoreTransportOptions,
  type TransportCommitResult,
  isValidClientOpId,
} from '../core/host/store.js';

export interface StaticShellStoreDescriptor {
  readonly id: string;
  readonly url: string;
  readonly label?: string;
  readonly proxied?: boolean;
}

export interface StaticShellContext {
  readonly mode: 'direct';
  readonly basePath: string;
  readonly storeApiPrefix: string;
  readonly activeStoreId: string | null;
  readonly storeBaseUrl: string;
  readonly stores: readonly StaticShellStoreDescriptor[];
  readonly pairUrl: string;
  readonly transport?: unknown;
  readonly client?: ImpClient;
  readonly wrapClient?: (baseClient: ImpClient, opts?: ImpClientOptions) => ImpClient;
}

const STATIC_SHELL_KEY = '__IMP_STATIC_SHELL__';
let wrappingDirectClient = false;

function isDirectStoreApiPath(path: string): boolean {
  return /^\/?api\/(v1|auth|push)(?:\/|$|[?#])/.test(path.trim());
}

function tryHttpOrigin(urlStr: string): string {
  if (!/^https?:\/\//i.test(urlStr)) return '';
  try {
    return new URL(urlStr).origin;
  } catch {
    return '';
  }
}

export function wrapDirectStoreClient(baseClient: ImpClient, opts: ImpClientOptions = {}): ImpClient {
  if (wrappingDirectClient || opts.directStore === false) return baseClient;
  const hint = typeof opts.directStore === 'object' ? opts.directStore : null;
  const explicitStoreBase = hint?.storeBaseUrl?.trim() ? hint.storeBaseUrl.trim().replace(/\/+$/, '') : '';
  // Never dynamically re-target a Bearer client or an explicit http(s) origin across stores (INV-TOPO-04).
  if (opts.auth?.kind === 'bearer' && !explicitStoreBase) return baseClient;
  const explicitOrigin = opts.baseUrl ? tryHttpOrigin(opts.baseUrl) : '';
  let cachedStoreBase = '';
  let cachedStoreClient: ImpClient | null = null;
  const getStoreClient = (): ImpClient | null => {
    const targetBase = explicitStoreBase || getStaticShellContext()?.storeBaseUrl || baseClient.baseUrl;
    if (!explicitStoreBase && explicitOrigin) {
      const targetOrigin = tryHttpOrigin(targetBase);
      if (targetOrigin && targetOrigin !== explicitOrigin) return null;
    }
    if (cachedStoreClient && cachedStoreBase === targetBase) return cachedStoreClient;
    wrappingDirectClient = true;
    try {
      cachedStoreBase = targetBase;
      cachedStoreClient = createImpClient({ ...opts, baseUrl: targetBase, directStore: true });
      return cachedStoreClient;
    } finally {
      wrappingDirectClient = false;
    }
  };
  return Object.freeze({
    baseUrl: baseClient.baseUrl,
    instanceId: baseClient.instanceId,
    ...(baseClient.authKind !== undefined && { authKind: baseClient.authKind }),
    get readMode() { return baseClient.readMode ?? 'off'; },
    directStore: true,
    resolveUrl(path: string) {
      const sc = isDirectStoreApiPath(path) ? getStoreClient() : null;
      return sc ? sc.resolveUrl(path) : baseClient.resolveUrl(path);
    },
    isPluginAssetUrl(url: string) {
      return baseClient.isPluginAssetUrl(url);
    },
    fetch: (path: string, init?: RequestInit) => {
      const sc = isDirectStoreApiPath(path) ? getStoreClient() : null;
      return sc ? sc.fetch(path, init) : baseClient.fetch(path, init);
    },
    json<T>(path: string, init?: RequestInit): Promise<T> {
      const sc = isDirectStoreApiPath(path) ? getStoreClient() : null;
      return sc ? sc.json<T>(path, init) : baseClient.json<T>(path, init);
    },
    openSse(path: string, sseOpts?: Parameters<ImpClient['openSse']>[1]) {
      const sc = isDirectStoreApiPath(path) ? getStoreClient() : null;
      return sc ? sc.openSse(path, sseOpts) : baseClient.openSse(path, sseOpts);
    },
    fetchBlobObjectUrl(blobId: string, signal?: AbortSignal) {
      return (getStoreClient() ?? baseClient).fetchBlobObjectUrl(blobId, signal);
    },
    ...(baseClient.onActivity && { onActivity: baseClient.onActivity }),
  });
}

export function readMetaBasePath(doc: Document | null | undefined = (globalThis as { document?: Document }).document): string {
  try {
    const raw = doc?.querySelector?.('meta[name="imp-base-path"]')?.getAttribute('content')?.trim() ?? '';
    return raw ? raw.replace(/\/+$/, '') : '';
  } catch {
    return '';
  }
}

export function isStaticShellDocument(doc: Document | null | undefined = (globalThis as { document?: Document }).document): boolean {
  try {
    return doc?.querySelector?.('meta[name="imp-static-shell"]')?.getAttribute('content')?.trim() === '1';
  } catch {
    return false;
  }
}

export function getStaticShellContext(): StaticShellContext | null {
  const raw = (globalThis as Record<string, unknown>)[STATIC_SHELL_KEY];
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const rec = raw as Record<string, unknown>;
  return rec['mode'] === 'direct' && typeof rec['storeApiPrefix'] === 'string'
    ? (raw as unknown as StaticShellContext)
    : null;
}

export function setStaticShellContext(ctx: StaticShellContext | null): StaticShellContext | null {
  const rec = globalThis as Record<string, unknown>;
  if (ctx) {
    const prev = getStaticShellContext();
    const sameBase = prev && prev.basePath === ctx.basePath;
    const client = ctx.client ?? (sameBase ? prev.client : undefined) ?? wrapDirectStoreClient(createImpClient({ baseUrl: ctx.basePath, directStore: false }));
    const enriched: StaticShellContext = {
      ...ctx,
      wrapClient: ctx.wrapClient ?? wrapDirectStoreClient,
      client,
    };
    rec[STATIC_SHELL_KEY] = enriched;
    return enriched;
  }
  delete rec[STATIC_SHELL_KEY];
  return null;
}
import {
  type DirectStoreAuth,
  type DirectStoreTransport,
  type StaticHostConfig,
  type StaticStoreConfigEntry,
  createAutoStoreTransport,
} from './direct_store_transport.js';
import {
  type PoolStoreOptions,
  StoreConnectionPool,
  StoreHttpError,
  loadStoreConfigJson,
  parseStoreConfigJson,
} from './store_http_client.js';

export { loadStoreConfigJson, parseStoreConfigJson };

export type ProjectionName = 'channels' | 'feed' | 'thread' | 'tasks' | 'agents';

export interface ProjectionReadResult<T> {
  readonly storeId: string;
  readonly projection: ProjectionName;
  readonly data: T;
  readonly fromCache: boolean;
  readonly etag: string | null;
}

export interface ChannelProjectionItem {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  readonly source?: string;
  readonly editable?: boolean;
  readonly visible?: boolean;
  readonly order?: number;
  readonly plugin?: string;
  readonly version?: number;
  readonly created_at?: number;
  readonly updated_at?: number;
  readonly message_count?: number;
  readonly task_count?: number;
  readonly subscription_count?: number;
  readonly created_by?: string;
  readonly renamed_from?: string;
  readonly renamed_at?: number;
}

export interface ChannelsProjectionPayload {
  readonly ok: boolean;
  readonly default: string | null;
  readonly channels: readonly string[];
  readonly items: readonly ChannelProjectionItem[];
  readonly has_more: boolean;
  readonly next_cursor: string | null;
  readonly read_markers: Readonly<Record<string, number>>;
  readonly table_revs: Readonly<Record<string, number>>;
}

export interface FeedCursor {
  readonly before_ts: number;
  readonly before_id: string;
}

export interface SwarmPostItem {
  readonly id: string;
  readonly tags?: readonly string[];
  readonly owner?: string;
  readonly body: Readonly<Record<string, unknown>>;
  readonly version?: number;
  readonly created_at?: number;
  readonly updated_at?: number;
  readonly channel?: string;
  readonly out_edges?: readonly EdgeRecord[];
  readonly activity?: Readonly<Record<string, unknown>> | null;
}

export interface FeedProjectionPayload {
  readonly ok: boolean;
  readonly channel: string;
  readonly channels: readonly string[];
  readonly posts: readonly SwarmPostItem[];
  readonly has_more: boolean;
  readonly next_cursor: FeedCursor | null;
  readonly head_ts: number;
  readonly tags?: unknown;
  readonly node_tags?: readonly unknown[];
  readonly edges?: readonly unknown[];
  readonly reply_summaries?: Readonly<Record<string, unknown>>;
  readonly reactions?: Readonly<Record<string, unknown>>;
  readonly derived_goals?: Readonly<Record<string, unknown>>;
  readonly read_markers?: Readonly<Record<string, number>>;
  readonly table_revs: Readonly<Record<string, number>>;
  readonly queued_wakes?: readonly unknown[];
}

export interface ThreadProjectionPayload {
  readonly ok: boolean;
  readonly channel: string;
  readonly thread_root_id: string;
  readonly thread_activity?: Readonly<Record<string, unknown>> | null;
  readonly root: SwarmPostItem;
  readonly replies: readonly SwarmPostItem[];
  readonly has_more: boolean;
  readonly next_cursor: FeedCursor | null;
  readonly node_tags?: readonly unknown[];
  readonly edges?: readonly unknown[];
  readonly reactions?: Readonly<Record<string, unknown>>;
  readonly derived_goals?: Readonly<Record<string, unknown>>;
  readonly thread_origins?: readonly unknown[];
  readonly child_branches?: readonly unknown[];
  readonly table_revs: Readonly<Record<string, number>>;
  readonly queued_wakes?: readonly unknown[];
}

export interface TaskProjectionItem {
  readonly id: string;
  readonly title: string;
  readonly summary: string | null;
  readonly description: string | null;
  readonly status: string;
  readonly priority: number | null;
  readonly owner: string | null;
  readonly channel: string | null;
  readonly thread_id: string | null;
  readonly goal_id: string | null;
  readonly model: string | null;
  readonly active_form: string | null;
  readonly steps: readonly unknown[];
  readonly acceptance: readonly unknown[];
  readonly reviewers: readonly unknown[];
  readonly required_approvals: number | null;
  readonly tags: readonly string[];
  readonly waiting_on?: unknown;
  readonly created_at: number;
  readonly updated_at: number;
  readonly version: number;
  readonly parent_id?: string | null;
  readonly depends_on?: readonly string[];
  readonly blocks?: readonly string[];
  readonly assigned_to?: readonly string[];
  readonly review_by?: readonly string[];
  readonly approves?: readonly string[];
  readonly requests_changes?: readonly string[];
  readonly working_on?: readonly string[];
  readonly derived_from?: readonly string[];
}

export interface TasksProjectionPayload {
  readonly ok: boolean;
  readonly items: readonly TaskProjectionItem[];
  readonly tasks: readonly TaskProjectionItem[];
  readonly counts: {
    readonly total: number;
    readonly by_status: Readonly<Record<string, number>>;
  };
  readonly has_more: boolean;
  readonly next_cursor: FeedCursor | null;
  readonly table_revs: Readonly<Record<string, number>>;
}

export interface AgentProjectionItem {
  readonly id: string;
  readonly name?: string;
  readonly display_name?: string;
  readonly role?: string;
  readonly live_status?: string;
  readonly active_turn?: boolean;
  readonly working_on?: string | null;
  readonly tags?: readonly string[];
  readonly [key: string]: unknown;
}

export interface AgentsProjectionPayload {
  readonly ok: boolean;
  readonly agents: readonly AgentProjectionItem[];
  readonly items: readonly AgentProjectionItem[];
  readonly roles: readonly string[];
  readonly agent_types: readonly unknown[];
  readonly has_more: boolean;
  readonly next_cursor: string | null;
  readonly table_revs: Readonly<Record<string, number>>;
}

export interface ChannelsProjectionParams {
  readonly limit?: number | undefined;
  readonly cursor?: string | undefined;
  readonly afterId?: string | undefined;
  readonly includeCounts?: boolean | undefined;
}

export interface FeedProjectionParams {
  readonly channel?: string | undefined;
  readonly sourceView?: string | undefined;
  readonly limit?: number | undefined;
  readonly beforeTs?: number | undefined;
  readonly beforeId?: string | undefined;
  readonly cursor?: string | undefined;
}

export interface ThreadProjectionParams {
  readonly sourceView?: string | undefined;
  readonly limit?: number | undefined;
  readonly beforeTs?: number | undefined;
  readonly beforeId?: string | undefined;
  readonly cursor?: string | undefined;
}

export interface TasksProjectionParams {
  readonly status?: string | undefined;
  readonly owner?: string | undefined;
  readonly channel?: string | undefined;
  readonly priority?: number | undefined;
  readonly tag?: string | undefined;
  readonly includeDone?: boolean | undefined;
  readonly includeArchived?: boolean | undefined;
  readonly limit?: number | undefined;
  readonly beforeTs?: number | undefined;
  readonly beforeId?: string | undefined;
  readonly cursor?: string | undefined;
}

export interface AgentsProjectionParams {
  readonly role?: string | undefined;
  readonly status?: string | undefined;
  readonly includeRetired?: boolean | undefined;
  readonly includeHumans?: boolean | undefined;
  readonly limit?: number | undefined;
  readonly cursor?: string | undefined;
  readonly afterId?: string | undefined;
}

export interface DirectReplyInput {
  readonly channel?: string | undefined;
  readonly threadRootId?: string | undefined;
  readonly body: string;
  readonly clientOpId?: string | undefined;
}

export interface StoreSnapshotState {
  readonly storeId: string;
  readonly connectionState: ConnectionState;
  readonly authRequired: boolean;
  readonly authError: string | null;
  readonly hasToken: boolean;
  readonly headSeq: number;
  readonly storeUid: string | null;
  readonly schemaVersion: number | null;
  readonly lastEventId: string;
  readonly channels: ChannelsProjectionPayload | null;
  readonly feed: FeedProjectionPayload | null;
  readonly thread: ThreadProjectionPayload | null;
  readonly tasks: TasksProjectionPayload | null;
  readonly agents: AgentsProjectionPayload | null;
}

export interface DirectBootStateSnapshot {
  readonly mode: 'direct';
  readonly basePath: string;
  readonly pairUrl: string;
  readonly activeStoreId: string | null;
  readonly stores: readonly StaticStoreConfigEntry[];
  readonly activeChannel: string;
  readonly activeThreadRootId: string | null;
  readonly activeStore: StoreSnapshotState | null;
}

export interface BootAutoStoreOptions {
  readonly baseUrl?: string | undefined;
  readonly doc?: Document | undefined;
  readonly fetch?: typeof fetch | undefined;
  readonly config?: StaticHostConfig | null | undefined;
  readonly loadConfig?: (() => Promise<StaticHostConfig | null>) | undefined;
  readonly pool?: StoreConnectionPool | undefined;
  readonly signal?: AbortSignal | undefined;
  readonly activeStoreId?: string | undefined;
  readonly principal?: string | undefined;
  readonly authForStore?: ((store: StaticStoreConfigEntry) => DirectStoreAuth | undefined) | undefined;
  readonly onAuthRequired?: ((storeId: string) => void) | undefined;
  readonly onStoreSwitch?: ((storeId: string, prevStoreId: string | null) => void) | undefined;
  readonly onConnectionState?: ((state: ConnectionState, storeId: string) => void) | undefined;
  readonly legacy?: StoreTransportOptions | undefined;
}

export interface DirectAuthProbeResult {
  readonly authenticated: boolean;
  readonly principal?: string | undefined;
  readonly error?: string | undefined;
}

export interface DirectStoreBootHandle {
  readonly mode: 'direct';
  readonly basePath: string;
  readonly pairUrl: string;
  readonly config: StaticHostConfig;
  readonly pool: StoreConnectionPool;
  readonly transport: DirectStoreTransport;
  getState(): DirectBootStateSnapshot;
  getStoreState(storeId?: string): StoreSnapshotState | null;
  subscribe(listener: (state: DirectBootStateSnapshot) => void): () => void;
  setActiveChannel(channel: string): void;
  setActiveThread(threadRootId: string | null): void;
  switchStore(storeId: string, auth?: DirectStoreAuth): Promise<void>;
  setStoreAuth(storeId: string, auth: DirectStoreAuth): void;
  clearStoreAuth(storeId: string): void;
  probeAuth(storeId?: string, signal?: AbortSignal): Promise<DirectAuthProbeResult>;
  fetchChannels(params?: ChannelsProjectionParams, signal?: AbortSignal): Promise<ProjectionReadResult<ChannelsProjectionPayload>>;
  fetchFeed(params?: FeedProjectionParams, signal?: AbortSignal): Promise<ProjectionReadResult<FeedProjectionPayload>>;
  fetchThread(threadRootId: string, params?: ThreadProjectionParams, signal?: AbortSignal): Promise<ProjectionReadResult<ThreadProjectionPayload>>;
  fetchTasks(params?: TasksProjectionParams, signal?: AbortSignal): Promise<ProjectionReadResult<TasksProjectionPayload>>;
  fetchAgents(params?: AgentsProjectionParams, signal?: AbortSignal): Promise<ProjectionReadResult<AgentsProjectionPayload>>;
  refreshActiveWorkspace(signal?: AbortSignal): Promise<void>;
  commitReply(input: DirectReplyInput, signal?: AbortSignal): Promise<TransportCommitResult>;
  connectStream(
    handlers?: {
      readonly onEvent?: (ev: InboundSyncEvent) => void;
      readonly storeId?: string | undefined;
    },
    signal?: AbortSignal,
  ): () => void;
  close(): void;
}

export type AutoStoreBootResult =
  | DirectStoreBootHandle
  | {
      readonly mode: 'legacy';
      readonly config: null;
      readonly transport: StoreTransport;
      close(): void;
    };

interface MutableStoreState {
  storeId: string;
  connectionState: ConnectionState;
  authRequired: boolean;
  authError: string | null;
  authNotified: boolean;
  authEpoch: number;
  inFlightAc: Set<AbortController>;
  headSeq: number;
  storeUid: string | null;
  schemaVersion: number | null;
  channels: ChannelsProjectionPayload | null;
  feed: FeedProjectionPayload | null;
  thread: ThreadProjectionPayload | null;
  tasks: TasksProjectionPayload | null;
  agents: AgentsProjectionPayload | null;
}

const isObj = (v: unknown): v is Record<string, unknown> =>
  Boolean(v) && typeof v === 'object' && !Array.isArray(v);

const isAuthFailureStatus = (status: number, msg = '', code = ''): boolean =>
  status === 401 || (
    status === 403 &&
    code !== 'E_VETOED' &&
    !/permission denied|veto/i.test(msg) &&
    (code !== 'E_PERMISSION_DENIED' || /auth|token|unauth|pair|session|credential/i.test(msg))
  );

function isValidTaggedPageEnvelope(raw: unknown): raw is {
  readonly result: {
    readonly items: readonly unknown[];
    readonly exhausted: boolean;
    readonly next_before_ts?: number;
    readonly next_before_id?: string;
  };
} {
  if (!isObj(raw) || !isObj(raw['result'])) return false;
  const r = raw['result'];
  return Array.isArray(r['items']) && typeof r['exhausted'] === 'boolean';
}

function isValidIncomingTreeEnvelope(raw: unknown): raw is {
  readonly result: {
    readonly items: readonly unknown[];
    readonly has_more: boolean;
    readonly next_before_ts?: number;
    readonly next_before_id?: string;
  };
} {
  if (!isObj(raw) || !isObj(raw['result'])) return false;
  const r = raw['result'];
  return Array.isArray(r['items']) && typeof r['has_more'] === 'boolean';
}

const asStringArray = (v: unknown): string[] =>
  Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];

const stripTargetPrefix = (id: string): string =>
  id.replace(/^(node|actor|agent|human|role):/, '');

const tagValue = (tags: readonly string[], prefix: string): string | undefined => {
  for (const t of tags) {
    if (t.startsWith(prefix)) return t.slice(prefix.length);
  }
  return undefined;
};

interface WireTaggedItem {
  readonly created_at: number;
  readonly node: {
    readonly id: string;
    readonly tags: readonly string[];
    readonly owner: string;
    readonly body: Record<string, unknown>;
    readonly version: number;
    readonly created_at?: number;
    readonly updated_at: number;
    readonly deleted?: boolean;
  };
  readonly out_edges: readonly EdgeRecord[];
  readonly incoming_summary?: unknown;
}

function parseWireTaggedItems(rawItems: readonly unknown[]): WireTaggedItem[] {
  const out: WireTaggedItem[] = [];
  for (const entry of rawItems) {
    if (!isObj(entry) || !isObj(entry['node'])) continue;
    const n = entry['node'];
    if (typeof n['id'] !== 'string' || n['deleted'] === true) continue;
    const tags = asStringArray(n['tags']);
    if (tags.includes('superseded')) continue;
    const body = isObj(n['body']) ? n['body'] : {};
    const outEdges: EdgeRecord[] = [];
    if (Array.isArray(entry['out_edges'])) {
      for (const e of entry['out_edges']) {
        if (isObj(e) && typeof e['src'] === 'string' && typeof e['dst'] === 'string') {
          outEdges.push({
            src: e['src'],
            dst: e['dst'] as EdgeRecord['dst'],
            kind: typeof e['kind'] === 'string' ? e['kind'] : '',
            created_at: typeof e['created_at'] === 'number' ? e['created_at'] : 0,
          });
        }
      }
    }
    const createdAt = typeof entry['created_at'] === 'number'
      ? entry['created_at']
      : typeof n['created_at'] === 'number'
        ? n['created_at']
        : typeof n['updated_at'] === 'number'
          ? n['updated_at']
          : 0;
    out.push({
      created_at: createdAt,
      node: {
        id: n['id'],
        tags,
        owner: typeof n['owner'] === 'string' ? n['owner'] : '',
        body,
        version: typeof n['version'] === 'number' ? n['version'] : 0,
        ...(typeof n['created_at'] === 'number' ? { created_at: n['created_at'] } : {}),
        updated_at: typeof n['updated_at'] === 'number' ? n['updated_at'] : createdAt,
      },
      out_edges: outEdges,
      ...(entry['incoming_summary'] !== undefined ? { incoming_summary: entry['incoming_summary'] } : {}),
    });
  }
  return out;
}

function toSwarmPost(item: WireTaggedItem): SwarmPostItem {
  const n = item.node;
  const ch = tagValue(n.tags, 'channel:') ?? (typeof n.body['channel'] === 'string' ? n.body['channel'] : undefined);
  return {
    id: n.id,
    tags: n.tags,
    owner: n.owner,
    body: n.body,
    version: n.version,
    created_at: n.created_at ?? item.created_at,
    updated_at: n.updated_at,
    ...(ch ? { channel: ch } : {}),
    ...(item.out_edges.length ? { out_edges: item.out_edges } : {}),
  };
}

function nodeRecordToSwarmPost(node: NodeRecord): SwarmPostItem {
  const ch = tagValue(node.tags, 'channel:') ?? (typeof node.body['channel'] === 'string' ? node.body['channel'] : undefined);
  const bodyCreated = typeof node.body['created_at'] === 'number' ? node.body['created_at'] : node.updated_at;
  return {
    id: node.id,
    tags: node.tags,
    owner: node.owner,
    body: node.body,
    version: node.version,
    created_at: bodyCreated,
    updated_at: node.updated_at,
    ...(ch ? { channel: ch } : {}),
  };
}

function buildChannelsView(
  userNodes: readonly WireTaggedItem[],
  pluginNodes: readonly WireTaggedItem[],
  tableRevs: Readonly<Record<string, number>>,
  params: ChannelsProjectionParams,
): ChannelsProjectionPayload {
  const items: ChannelProjectionItem[] = [
    {
      id: 'main',
      label: 'main',
      description: 'Direct and team conversations.',
      source: 'builtin',
      editable: false,
      visible: true,
      order: 0,
    },
  ];
  for (const u of userNodes) {
    const b = u.node.body;
    const rawId = typeof b['id'] === 'string' && b['id'].trim() ? b['id'].trim() : u.node.id.replace(/^channel:/, '');
    if (!rawId || rawId === 'main') continue;
    items.push({
      id: rawId,
      label: typeof b['label'] === 'string' && b['label'].trim() ? b['label'].trim() : rawId,
      description: typeof b['description'] === 'string' ? b['description'] : '',
      source: 'user',
      editable: true,
      visible: b['visible'] !== false,
      order: 50,
      version: u.node.version,
      created_at: u.created_at,
      updated_at: u.node.updated_at,
      ...(typeof b['created_by'] === 'string' ? { created_by: b['created_by'] } : {}),
      ...(typeof b['renamed_from'] === 'string' ? { renamed_from: b['renamed_from'] } : {}),
      ...(typeof b['renamed_at'] === 'number' ? { renamed_at: b['renamed_at'] } : {}),
    });
  }
  for (const p of pluginNodes) {
    const b = p.node.body;
    if (b['visible'] === false || b['enabled'] === false) continue;
    const rawId = typeof b['id'] === 'string' && b['id'].trim() ? b['id'].trim() : p.node.id.replace(/^channel:/, '');
    if (!rawId || rawId === 'main') continue;
    const ord = typeof b['order'] === 'number' && Number.isFinite(b['order']) ? b['order'] : 20;
    items.push({
      id: rawId,
      label: typeof b['label'] === 'string' && b['label'].trim() ? b['label'].trim() : rawId,
      description: typeof b['description'] === 'string' ? b['description'] : '',
      ...(typeof b['plugin'] === 'string' ? { plugin: b['plugin'] } : {}),
      source: 'plugin',
      editable: false,
      visible: true,
      order: ord,
    });
  }
  items.sort((a, b) => (a.order ?? 0) - (b.order ?? 0) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));

  let start = 0;
  const cursorStr = params.cursor ?? params.afterId;
  if (cursorStr) {
    const idx = items.findIndex((c) => c.id === cursorStr);
    if (idx >= 0) start = idx + 1;
  }
  const lim = params.limit && params.limit > 0 ? Math.trunc(params.limit) : items.length;
  const page = items.slice(start, start + lim);
  const hasMore = start + page.length < items.length;
  return {
    ok: true,
    default: items[0]?.id ?? 'main',
    channels: page.map((c) => c.id),
    items: page,
    has_more: hasMore,
    next_cursor: hasMore && page.length > 0 ? page[page.length - 1]!.id : null,
    read_markers: {},
    table_revs: tableRevs,
  };
}

function buildFeedView(
  channel: string,
  channels: readonly string[],
  msgRes: { readonly items: readonly unknown[]; readonly exhausted: boolean },
  postRes: { readonly items: readonly unknown[]; readonly exhausted: boolean },
  tableRevs: Readonly<Record<string, number>>,
  limit: number,
): FeedProjectionPayload {
  const seen = new Set<string>();
  const merged: WireTaggedItem[] = [];
  for (const item of [...parseWireTaggedItems(msgRes.items), ...parseWireTaggedItems(postRes.items)]) {
    if (seen.has(item.node.id)) continue;
    seen.add(item.node.id);
    merged.push(item);
  }
  merged.sort((a, b) => b.created_at - a.created_at || (b.node.id < a.node.id ? -1 : b.node.id > a.node.id ? 1 : 0));

  const picked = merged.slice(0, limit);
  const hasMore = merged.length > limit || !msgRes.exhausted || !postRes.exhausted;
  const posts = picked.map(toSwarmPost);
  const replySummaries: Record<string, unknown> = {};
  for (const item of picked) {
    if (item.incoming_summary !== undefined) replySummaries[item.node.id] = item.incoming_summary;
  }
  const last = picked[picked.length - 1];
  const headTs = picked.reduce((acc, it) => Math.max(acc, it.created_at), 0);
  return {
    ok: true,
    channel,
    channels,
    head_ts: headTs,
    posts,
    has_more: hasMore,
    next_cursor: hasMore && last ? { before_ts: last.created_at, before_id: last.node.id } : null,
    reply_summaries: replySummaries,
    table_revs: tableRevs,
  };
}

function buildTasksView(
  rawItems: readonly unknown[],
  exhausted: boolean,
  tableRevs: Readonly<Record<string, number>>,
  params: TasksProjectionParams,
): TasksProjectionPayload {
  const parsed = parseWireTaggedItems(rawItems);
  const wantedStatuses = params.status
    ? new Set(params.status.split(',').map((s) => s.trim().toLowerCase()).filter(Boolean))
    : null;
  const includeDone = params.includeDone ?? (!wantedStatuses || wantedStatuses.has('done'));
  const includeArchived = params.includeArchived ?? Boolean(wantedStatuses?.has('archived') || wantedStatuses?.has('cancelled'));
  const wantOwner = params.owner?.trim() ? stripTargetPrefix(params.owner.trim()).toLowerCase() : null;
  const wantChannel = params.channel?.trim() || null;
  const wantTag = params.tag?.trim() || null;

  const byStatus: Record<string, number> = {};
  const tasks: TaskProjectionItem[] = [];

  for (const item of parsed) {
    const n = item.node;
    const b = n.body;
    const status = tagValue(n.tags, 'status:') ?? (typeof b['status'] === 'string' ? b['status'] : 'todo');
    const prioTag = tagValue(n.tags, 'priority:')?.replace(/^[pP]/, '');
    const prioNum = prioTag !== undefined && /^\d+$/.test(prioTag)
      ? Number(prioTag)
      : typeof b['priority'] === 'number'
        ? b['priority']
        : 2;
    const priority = Math.max(0, Math.min(4, Math.trunc(prioNum)));
    const rawOwner = typeof b['owner'] === 'string' && b['owner'].trim() ? stripTargetPrefix(b['owner'].trim()) : null;
    const ch = tagValue(n.tags, 'channel:') ?? (typeof b['channel'] === 'string' && b['channel'].trim() ? b['channel'].trim() : 'main');

    if (wantedStatuses && wantedStatuses.size > 0) {
      if (!wantedStatuses.has(status.toLowerCase())) continue;
    } else {
      if (!includeDone && status === 'done') continue;
      if (!includeArchived && (status === 'archived' || status === 'cancelled')) continue;
    }
    if (wantOwner && (!rawOwner || rawOwner.toLowerCase() !== wantOwner)) continue;
    if (wantChannel && ch !== wantChannel) continue;
    if (params.priority !== undefined && priority !== params.priority) continue;
    if (wantTag && !n.tags.includes(wantTag)) continue;

    byStatus[status] = (byStatus[status] ?? 0) + 1;

    const assignedTo: string[] = [];
    const reviewBy: string[] = [];
    const dependsOn: string[] = [];
    const blocks: string[] = [];
    const derivedFrom: string[] = [];
    let parentId: string | null = null;
    for (const e of item.out_edges) {
      const target = stripTargetPrefix(e.dst);
      if (e.kind === 'assigned_to') assignedTo.push(target);
      else if (e.kind === 'review_by') reviewBy.push(target);
      else if (e.kind === 'depends_on') dependsOn.push(target);
      else if (e.kind === 'blocks') blocks.push(target);
      else if (e.kind === 'derived_from') derivedFrom.push(target);
      else if (e.kind === 'subtask_of' && !parentId) parentId = target;
    }

    const reviewers = Array.isArray(b['reviewers']) ? b['reviewers'] : reviewBy;
    const reqApp = typeof b['required_approvals'] === 'number' ? b['required_approvals'] : null;
    const modelTag = tagValue(n.tags, 'wl:model:');

    tasks.push({
      id: n.id,
      title: typeof b['title'] === 'string' ? b['title'] : n.id,
      summary: typeof b['summary'] === 'string' ? b['summary'] : null,
      description: typeof b['description'] === 'string' ? b['description'] : null,
      status,
      priority,
      owner: rawOwner,
      channel: ch,
      thread_id: typeof b['thread_id'] === 'string' ? b['thread_id'] : null,
      goal_id: typeof b['goal_id'] === 'string' ? b['goal_id'] : null,
      model: modelTag ?? (typeof b['model'] === 'string' ? b['model'] : null),
      active_form: typeof b['active_form'] === 'string' ? b['active_form'] : null,
      steps: Array.isArray(b['steps']) ? b['steps'] : [],
      acceptance: Array.isArray(b['acceptance']) ? b['acceptance'] : [],
      reviewers,
      required_approvals: reqApp,
      tags: n.tags,
      ...(b['waiting_on'] !== undefined ? { waiting_on: b['waiting_on'] } : {}),
      created_at: n.created_at ?? item.created_at,
      updated_at: n.updated_at,
      version: n.version,
      ...(parentId !== null ? { parent_id: parentId } : {}),
      ...(dependsOn.length ? { depends_on: dependsOn } : {}),
      ...(blocks.length ? { blocks } : {}),
      ...(assignedTo.length ? { assigned_to: assignedTo } : {}),
      ...(reviewBy.length ? { review_by: reviewBy } : {}),
      ...(derivedFrom.length ? { derived_from: derivedFrom } : {}),
    });
  }

  const lim = params.limit && params.limit > 0 ? Math.trunc(params.limit) : tasks.length;
  const page = tasks.slice(0, lim);
  const hasMore = tasks.length > lim || !exhausted;
  const last = page[page.length - 1];
  return {
    ok: true,
    items: page,
    tasks: page,
    counts: { total: tasks.length, by_status: byStatus },
    has_more: hasMore,
    next_cursor: hasMore && last ? { before_ts: last.created_at, before_id: last.id } : null,
    table_revs: tableRevs,
  };
}

function buildAgentsView(
  rawItems: readonly unknown[],
  exhausted: boolean,
  tableRevs: Readonly<Record<string, number>>,
  params: AgentsProjectionParams,
): AgentsProjectionPayload {
  const parsed = parseWireTaggedItems(rawItems);
  const rolesSet = new Set<string>();
  const agents: AgentProjectionItem[] = [];

  for (const item of parsed) {
    const n = item.node;
    const b = n.body;
    const retired = n.tags.includes('retired');
    if (!params.includeRetired && retired) continue;
    const kind = n.tags.includes('human') ? 'human' : 'agent';
    if (!params.includeHumans && kind === 'human') continue;
    const id = stripTargetPrefix(n.id);
    const role = tagValue(n.tags, 'role:') ?? (typeof b['role'] === 'string' ? b['role'] : undefined);
    if (role) rolesSet.add(role);
    if (params.role && role !== params.role) continue;
    const liveStatus =
      tagValue(n.tags, 'status:') ??
      (typeof b['live_status'] === 'string'
        ? b['live_status']
        : n.tags.includes('offline')
          ? 'offline'
          : 'idle');
    if (params.status && liveStatus.toLowerCase() !== params.status.toLowerCase()) continue;
    const workingEdge = item.out_edges.find((e) => e.kind === 'working_on');
    const workingOn = workingEdge ? stripTargetPrefix(workingEdge.dst) : null;
    const model = tagValue(n.tags, 'model:') ?? (typeof b['model'] === 'string' ? b['model'] : undefined);
    const host = tagValue(n.tags, 'host:') ?? (typeof b['host'] === 'string' ? b['host'] : undefined);
    agents.push({
      id,
      name: id,
      display_name: typeof b['display_name'] === 'string' && b['display_name'] ? b['display_name'] : id,
      kind,
      ...(role ? { role } : {}),
      tags: n.tags,
      live_status: liveStatus,
      retired,
      working_on: workingOn,
      ...(model ? { model } : {}),
      ...(host ? { host } : {}),
      updated_at: n.updated_at,
    });
  }

  agents.sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  let start = 0;
  const cursorStr = params.cursor ?? params.afterId;
  if (cursorStr) {
    const clean = stripTargetPrefix(cursorStr);
    const idx = agents.findIndex((a) => a.id === clean);
    if (idx >= 0) start = idx + 1;
  }
  const lim = params.limit && params.limit > 0 ? Math.trunc(params.limit) : agents.length;
  const page = agents.slice(start, start + lim);
  const hasMore = start + page.length < agents.length || !exhausted;
  return {
    ok: true,
    agents: page,
    items: page,
    roles: [...rolesSet].sort(),
    agent_types: [],
    has_more: hasMore,
    next_cursor: hasMore && page.length > 0 ? page[page.length - 1]!.id : null,
    table_revs: tableRevs,
  };
}

let opCounter = 0;
function makeClientOpId(): string {
  opCounter += 1;
  const gCrypto = (globalThis as { crypto?: { randomUUID?: () => string } }).crypto;
  if (typeof gCrypto?.randomUUID === 'function') {
    const id = `op-${gCrypto.randomUUID()}`;
    if (isValidClientOpId(id)) return id;
  }
  return `op-${Date.now().toString(36)}-${opCounter.toString(36)}`;
}

function defaultStoreState(storeId: string): MutableStoreState {
  return {
    storeId,
    connectionState: 'offline',
    authRequired: false,
    authError: null,
    authNotified: false,
    authEpoch: 0,
    inFlightAc: new Set(),
    headSeq: 0,
    storeUid: null,
    schemaVersion: null,
    channels: null,
    feed: null,
    thread: null,
    tasks: null,
    agents: null,
  };
}

function wipeStoreProjections(st: MutableStoreState): void {
  st.authEpoch += 1;
  for (const ac of st.inFlightAc) ac.abort();
  st.inFlightAc.clear();
  st.channels = null;
  st.feed = null;
  st.thread = null;
  st.tasks = null;
  st.agents = null;
}

/**
 * Probes `/config.json` via `createAutoStoreTransport` + `StoreConnectionPool`.
 * Returns a typed Direct-Store handle when `stores[]` is present, or a legacy
 * `StoreTransport` fallback when `/config.json` is `404`/`204`/empty/non-JSON.
 */
export async function bootAutoStoreShell(opts: BootAutoStoreOptions = {}): Promise<AutoStoreBootResult> {
  const pool = opts.pool ?? new StoreConnectionPool();
  const perStore = new Map<string, MutableStoreState>();
  const listeners = new Set<(snap: DirectBootStateSnapshot) => void>();
  let activeChannel = 'main';
  let activeThreadRootId: string | null = null;
  let storeEpoch = 0;
  let channelEpoch = 0;
  let threadEpoch = 0;
  let streamAc: AbortController | null = null;
  let closed = false;

  const ensureStore = (storeId: string): MutableStoreState => {
    let st = perStore.get(storeId);
    if (!st) {
      st = defaultStoreState(storeId);
      perStore.set(storeId, st);
    }
    return st;
  };

  let transportRef: DirectStoreTransport | null = null;
  const toSnapshotState = (storeId: string): StoreSnapshotState => {
    const st = ensureStore(storeId);
    const client = transportRef?.pool.get(storeId);
    return Object.freeze({
      storeId: st.storeId,
      connectionState: st.connectionState,
      authRequired: st.authRequired,
      authError: st.authError,
      hasToken: Boolean(client?.hasToken),
      headSeq: st.headSeq,
      storeUid: st.storeUid,
      schemaVersion: st.schemaVersion,
      lastEventId: transportRef?.lastEventIdFor(storeId) ?? '',
      channels: st.channels,
      feed: st.feed,
      thread: st.thread,
      tasks: st.tasks,
      agents: st.agents,
    });
  };

  const BAD_BASE_PATH_RE = /^\/\/|[\u0000-\u001f\u007f\\?#\s]|(?:^|\/)\.\.?(?:\/|$)|%2e/i;

  const validateSafeBasePath = (cleanPath: string): string => {
    if (!cleanPath || cleanPath === '/') return '';
    if (!cleanPath.startsWith('/') || BAD_BASE_PATH_RE.test(cleanPath)) {
      throw new Error(`Invalid basePath: ${cleanPath}`);
    }
    return cleanPath;
  };

  const normalizeBasePathPrefix = (raw?: string): string => {
    if (!raw) return '';
    const trimmed = raw.trim();
    if (!trimmed || trimmed === '/') return '';
    if (/^https?:\/\//i.test(trimmed)) {
      const parsed = new URL(trimmed);
      return validateSafeBasePath(parsed.pathname.replace(/\/+$/, ''));
    }
    const clean = trimmed.replace(/\/+$/, '');
    if (!clean || clean === '/') return '';
    if (/^[a-z][a-z0-9+.-]*:/i.test(clean)) {
      throw new Error(`Invalid basePath scheme: ${clean}`);
    }
    return validateSafeBasePath(clean.startsWith('/') ? clean : `/${clean}`);
  };

  const resolveConfigStoreUrls = (cfg: StaticHostConfig | null): StaticHostConfig | null => {
    if (!cfg) return cfg;
    const cfgBp = normalizeBasePathPrefix(cfg.basePath ?? opts.baseUrl ?? readMetaBasePath(opts.doc));
    const hasHttpBase = Boolean(opts.baseUrl && /^https?:\/\//i.test(opts.baseUrl));
    const origin = hasHttpBase ? new URL(opts.baseUrl!).origin : '';
    const httpPath = hasHttpBase ? validateSafeBasePath(new URL(opts.baseUrl!).pathname.replace(/\/+$/, '')) : '';
    const effectiveBp = cfgBp || httpPath;
    return {
      ...cfg,
      ...(effectiveBp ? { basePath: effectiveBp } : {}),
      stores: cfg.stores.map((s) => {
        if (!s.url.startsWith('/')) return s;
        if (s.url.startsWith('/stores/')) {
          const rel = effectiveBp ? `${effectiveBp}${s.url}` : s.url;
          return { ...s, url: origin ? `${origin}${rel}` : rel };
        }
        if (effectiveBp && !s.url.startsWith(`${effectiveBp}/stores/`)) {
          throw new Error(`Store URL '${s.url}' does not match basePath '${effectiveBp}'`);
        }
        return { ...s, url: origin ? `${origin}${s.url}` : s.url };
      }),
    };
  };

  const readPersistedStoreId = (bp: string): string | null => {
    try {
      const key = `imp.shell.v1:${bp || '/'}:activeStoreId`;
      const val = getWebStorage('local')?.getItem(key) ?? null;
      return val && /^[a-z0-9][a-z0-9_-]{0,31}$/.test(val) ? val : null;
    } catch {
      return null;
    }
  };

  const writePersistedStoreId = (bp: string, storeId: string): void => {
    try {
      const st = getWebStorage('local');
      if (!st) return;
      const key = `imp.shell.v1:${bp || '/'}:activeStoreId`;
      st.setItem(key, storeId);
    } catch {
      // ignore storage errors
    }
  };

  const getStateSnapshot = (config: StaticHostConfig): DirectBootStateSnapshot => {
    const sid = transportRef?.activeStoreId ?? null;
    const bp = normalizeBasePathPrefix(config.basePath ?? opts.baseUrl ?? readMetaBasePath(opts.doc));
    return Object.freeze({
      mode: 'direct' as const,
      basePath: bp,
      pairUrl: `${bp}/pair`,
      activeStoreId: sid,
      stores: config.stores,
      activeChannel,
      activeThreadRootId,
      activeStore: sid ? toSnapshotState(sid) : null,
    });
  };

  const notify = (config: StaticHostConfig): void => {
    if (closed) return;
    const snap = getStateSnapshot(config);
    for (const fn of listeners) fn(snap);
  };

  const stopStream = (): void => {
    if (streamAc) {
      streamAc.abort();
      streamAc = null;
    }
  };

  const markAuthRequiredLocal = (storeId: string, message: string | null, config?: StaticHostConfig): void => {
    const st = ensureStore(storeId);
    wipeStoreProjections(st);
    st.authRequired = true;
    st.authError = message || 'Authentication required';
    st.connectionState = 'auth_required';
    if (transportRef?.activeStoreId === storeId) stopStream();
    if (config) notify(config);
  };

  let activeCfg: StaticHostConfig | null = null;
  const resolvedInputConfig = opts.config !== undefined ? resolveConfigStoreUrls(opts.config) : undefined;

  const customFetch = opts.fetch;
  // Inject opts.fetch into pool.register without calling opts.authForStore a second time.
  const transportPool: StoreConnectionPool = customFetch
    ? new Proxy(pool, {
        get(target, prop) {
          if (prop === 'register') {
            return (id: string, regOpts: PoolStoreOptions = {}) =>
              target.register(id, { fetch: customFetch, ...regOpts });
          }
          const val = Reflect.get(target, prop, target);
          return typeof val === 'function' ? val.bind(target) : val;
        },
      })
    : pool;

  const baseLoadConfig = opts.loadConfig ?? (async () => {
    const cfgBaseUrl = opts.baseUrl ?? (readMetaBasePath(opts.doc) || undefined);
    try {
      const cfg = await loadStoreConfigJson({
        ...(cfgBaseUrl !== undefined ? { baseUrl: cfgBaseUrl } : {}),
        ...(opts.fetch !== undefined ? { fetch: opts.fetch } : {}),
        ...(opts.signal !== undefined ? { signal: opts.signal } : {}),
      });
      return resolveConfigStoreUrls(cfg);
    } catch (err: unknown) {
      if (opts.signal?.aborted || err instanceof StoreHttpError) throw err;
      return null;
    }
  });

  const auto = await createAutoStoreTransport({
    pool: transportPool,
    ...(resolvedInputConfig !== undefined ? { config: resolvedInputConfig } : { loadConfig: baseLoadConfig }),
    ...(opts.signal !== undefined ? { signal: opts.signal } : {}),
    ...(opts.principal !== undefined ? { principal: opts.principal } : {}),
    ...(opts.authForStore !== undefined ? { authForStore: opts.authForStore } : {}),
    ...(opts.legacy !== undefined ? { legacy: opts.legacy } : {}),
    onAuthRequired: (storeId) => {
      const st = ensureStore(storeId);
      const firstNotify = !st.authNotified;
      st.authNotified = true;
      markAuthRequiredLocal(storeId, 'Authentication required', activeCfg ?? undefined);
      if (firstNotify) opts.onAuthRequired?.(storeId);
    },
    onStoreSwitch: (storeId, prevStoreId) => {
      opts.onStoreSwitch?.(storeId, prevStoreId);
    },
    onConnectionState: (state, storeId) => {
      const st = ensureStore(storeId);
      st.connectionState = state;
      if (state === 'auth_required') {
        wipeStoreProjections(st);
        st.authRequired = true;
        st.authError = st.authError ?? 'Authentication required';
        if (transportRef?.activeStoreId === storeId) stopStream();
      } else if (state === 'live') {
        st.authRequired = false;
        st.authError = null;
        st.authNotified = false;
      }
      opts.onConnectionState?.(state, storeId);
      if (activeCfg) notify(activeCfg);
    },
  });

  if (auto.mode === 'legacy') {
    return {
      mode: 'legacy',
      config: null,
      transport: auto.transport,
      close: () => auto.transport.close(),
    };
  }

  const autoConfig = auto.config;
  activeCfg = autoConfig;
  const transport = auto.transport;
  transportRef = transport;
  const effectiveBasePath = normalizeBasePathPrefix(autoConfig.basePath ?? opts.baseUrl ?? readMetaBasePath(opts.doc));
  const pairUrl = `${effectiveBasePath}/pair`;
  for (const s of autoConfig.stores) ensureStore(s.id);
  const persistedStoreId = !opts.activeStoreId ? readPersistedStoreId(effectiveBasePath) : null;
  const initialStoreId =
    (opts.activeStoreId && autoConfig.stores.some((s) => s.id === opts.activeStoreId) ? opts.activeStoreId : null) ??
    (persistedStoreId && autoConfig.stores.some((s) => s.id === persistedStoreId) ? persistedStoreId : null);
  if (initialStoreId && initialStoreId !== transport.activeStoreId) {
    transport.switchStore(initialStoreId);
  }

  const syncGlobalShellCtx = (): void => {
    const sid = transport.activeStoreId;
    const activeStore = sid ? autoConfig.stores.find((s) => s.id === sid) : undefined;
    setStaticShellContext({
      mode: 'direct',
      basePath: effectiveBasePath,
      storeApiPrefix: '/api/v1',
      activeStoreId: sid,
      storeBaseUrl: activeStore?.url ?? '',
      stores: autoConfig.stores,
      pairUrl,
      transport,
    });
  };
  syncGlobalShellCtx();

  const activeSid = (): string => {
    const sid = transport.activeStoreId;
    if (!sid) throw new Error('No active store selected');
    return sid;
  };

  const safeTableRevs = async (
    sid: string,
    tables: readonly string[],
    signal: AbortSignal,
  ): Promise<{ readonly revs: Readonly<Record<string, number>>; readonly fromCache: boolean }> => {
    try {
      const r = (await transport.tableRevs(sid, tables, signal)) as {
        readonly data: { readonly revs: Readonly<Record<string, number>> | null };
        readonly fromCache?: boolean;
      };
      return {
        revs: isObj(r.data?.revs) ? (r.data.revs as Readonly<Record<string, number>>) : {},
        fromCache: r.fromCache === true,
      };
    } catch (err: unknown) {
      if (signal.aborted || (err instanceof StoreHttpError && isAuthFailureStatus(err.status, err.message, err.code))) {
        throw err;
      }
      return { revs: {}, fromCache: false };
    }
  };

  const runView = async <T>(
    name: ProjectionName,
    signal: AbortSignal | undefined,
    compute: (sid: string, sig: AbortSignal) => Promise<{ readonly data: T; readonly fromCache: boolean; readonly etag: string | null }>,
    apply: (st: MutableStoreState, data: T) => void,
  ): Promise<ProjectionReadResult<T>> => {
    const sid = activeSid();
    const st = ensureStore(sid);
    const capStoreEpoch = storeEpoch;
    const capAuthEpoch = st.authEpoch;
    const capChannelEpoch = channelEpoch;
    const capThreadEpoch = threadEpoch;
    const ac = new AbortController();
    st.inFlightAc.add(ac);
    const sig = signal ? AbortSignal.any([signal, ac.signal]) : ac.signal;
    try {
      const res = await compute(sid, sig);
      if (
        closed ||
        transport.activeStoreId !== sid ||
        storeEpoch !== capStoreEpoch ||
        st.authEpoch !== capAuthEpoch
      ) {
        return {
          storeId: sid,
          projection: name,
          data: res.data,
          fromCache: res.fromCache,
          etag: res.etag,
        };
      }
      const sameNav =
        (name !== 'feed' || channelEpoch === capChannelEpoch) &&
        (name !== 'thread' || threadEpoch === capThreadEpoch);
      if (sameNav) {
        st.authRequired = false;
        st.authError = null;
        st.authNotified = false;
        apply(st, res.data);
        notify(autoConfig);
      }
      return {
        storeId: sid,
        projection: name,
        data: res.data,
        fromCache: res.fromCache,
        etag: res.etag,
      };
    } catch (err: unknown) {
      if (
        !closed &&
        transport.activeStoreId === sid &&
        storeEpoch === capStoreEpoch &&
        st.authEpoch === capAuthEpoch &&
        err instanceof StoreHttpError &&
        isAuthFailureStatus(err.status, err.message, err.code)
      ) {
        markAuthRequiredLocal(sid, err.message || `HTTP ${err.status}`, autoConfig);
      }
      throw err;
    } finally {
      st.inFlightAc.delete(ac);
    }
  };

  const queryTagged = async (
    sid: string,
    query: Record<string, unknown>,
    sig: AbortSignal,
  ) => {
    const res = (await transport.query(sid, { op: 'tagged_page', query }, sig)) as {
      readonly data: unknown;
      readonly fromCache?: boolean;
      readonly etag?: string | null;
      readonly headers: Headers;
    };
    if (!isValidTaggedPageEnvelope(res.data)) {
      throw new Error('Invalid tagged_page query response');
    }
    return {
      result: res.data.result,
      fromCache: res.fromCache === true,
      etag: res.etag ?? res.headers.get('etag'),
    };
  };

  const handle: DirectStoreBootHandle = {
    mode: 'direct',
    basePath: effectiveBasePath,
    pairUrl,
    config: autoConfig,
    pool,
    transport,
    getState: () => getStateSnapshot(autoConfig),
    getStoreState: (storeId?: string) => {
      const sid = storeId ?? transport.activeStoreId;
      return sid ? toSnapshotState(sid) : null;
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    setActiveChannel(channel) {
      const next = channel.trim() || 'main';
      if (activeChannel !== next) {
        channelEpoch += 1;
        threadEpoch += 1;
        activeChannel = next;
        activeThreadRootId = null;
        const sid = transport.activeStoreId;
        if (sid) ensureStore(sid).thread = null;
        notify(autoConfig);
      }
    },
    setActiveThread(threadRootId) {
      const next = threadRootId?.trim() || null;
      if (activeThreadRootId !== next) {
        threadEpoch += 1;
        activeThreadRootId = next;
        if (!next) {
          const sid = transport.activeStoreId;
          if (sid) ensureStore(sid).thread = null;
        }
        notify(autoConfig);
      }
    },
    async switchStore(storeId, auth) {
      const prev = transport.activeStoreId;
      // Validate storeId via transport.switchStore BEFORE wiping previous state.
      transport.switchStore(storeId, auth);
      writePersistedStoreId(effectiveBasePath, storeId);
      syncGlobalShellCtx();
      if (prev && prev !== storeId) {
        storeEpoch += 1;
        channelEpoch += 1;
        threadEpoch += 1;
        stopStream();
        const prevState = perStore.get(prev);
        if (prevState) wipeStoreProjections(prevState);
        activeChannel = 'main';
        activeThreadRootId = null;
      }
      const nextState = ensureStore(storeId);
      if (auth) {
        wipeStoreProjections(nextState);
        nextState.authRequired = false;
        nextState.authError = null;
        nextState.authNotified = false;
      }
      notify(autoConfig);
    },
    setStoreAuth(storeId, auth) {
      const client = transport.client(storeId);
      client.setAuth(auth);
      const st = ensureStore(storeId);
      wipeStoreProjections(st);
      st.authRequired = false;
      st.authError = null;
      st.authNotified = false;
      if (st.connectionState === 'auth_required') st.connectionState = 'offline';
      notify(autoConfig);
    },
    clearStoreAuth(storeId) {
      transport.client(storeId).clear();
      markAuthRequiredLocal(storeId, 'Signed out', autoConfig);
    },
    async probeAuth(storeId, signal) {
      const sid = storeId ?? activeSid();
      const sig = signal ?? new AbortController().signal;
      const client = transport.client(sid);
      try {
        let info: Readonly<Record<string, unknown>> | null = null;
        if (client.authStatus) {
          try {
            info = await client.authStatus({ signal: sig, path: '/auth/status' });
          } catch (e: unknown) {
            if (e instanceof StoreHttpError && e.status === 404) {
              try {
                info = await client.authStatus({ signal: sig, path: '/auth/me' });
              } catch (e2: unknown) {
                if (e2 instanceof StoreHttpError && e2.status === 404) {
                  await transport.tableRevs(sid, [], sig);
                  return { authenticated: true };
                }
                throw e2;
              }
            } else {
              throw e;
            }
          }
        } else {
          await transport.tableRevs(sid, [], sig);
          return { authenticated: true };
        }
        if (info && info['authenticated'] === false) {
          markAuthRequiredLocal(sid, 'Authentication required', autoConfig);
          return { authenticated: false, error: 'Authentication required' };
        }
        const principal = typeof info?.['principal'] === 'string' ? info['principal'] : undefined;
        return { authenticated: true, ...(principal ? { principal } : {}) };
      } catch (err: unknown) {
        if (err instanceof StoreHttpError && isAuthFailureStatus(err.status, err.message, err.code)) {
          const msg = err.message || `HTTP ${err.status}`;
          markAuthRequiredLocal(sid, msg, autoConfig);
          return { authenticated: false, error: msg };
        }
        throw err;
      }
    },
    fetchChannels(params = {}, signal) {
      return runView<ChannelsProjectionPayload>(
        'channels',
        signal,
        async (sid, sig) => {
          const [userRes, pluginRes, revsRes] = await Promise.all([
            queryTagged(sid, { tag: 'user_channel', limit: 500 }, sig),
            queryTagged(sid, { tag: 'plugin_channel', limit: 64 }, sig),
            safeTableRevs(sid, ['channel_acls', 'ui_read_markers', 'store_members'], sig),
          ]);
          const data = buildChannelsView(
            parseWireTaggedItems(userRes.result.items),
            parseWireTaggedItems(pluginRes.result.items),
            revsRes.revs,
            params,
          );
          return {
            data,
            fromCache: userRes.fromCache && pluginRes.fromCache && revsRes.fromCache,
            etag: userRes.etag ?? pluginRes.etag,
          };
        },
        (st, data) => {
          st.channels = data;
          if (data.default && activeChannel === 'main' && !data.channels.includes('main')) {
            channelEpoch += 1;
            activeChannel = data.default;
          }
        },
      );
    },
    fetchFeed(params = {}, signal) {
      const channel = params.channel?.trim() || activeChannel;
      const limit = params.limit && params.limit > 0 ? Math.trunc(params.limit) : 50;
      const beforeTs = params.beforeTs;
      const beforeId = params.beforeId;
      return runView<FeedProjectionPayload>(
        'feed',
        signal,
        async (sid, sig) => {
          const st = ensureStore(sid);
          const knownChannels = st.channels?.channels ?? [];
          const channelExcludes = channel === 'main'
            ? knownChannels.filter((c) => c !== 'main').map((c) => `channel:${c}`)
            : [];
          const excludeTags = ['superseded', 'ephemeral', 'deleted', ...channelExcludes];
          const requireTags = channel === 'main'
            ? (params.sourceView ? [`view:${params.sourceView}`] : [])
            : [`channel:${channel}`, ...(params.sourceView ? [`view:${params.sourceView}`] : [])];

          const [msgRes, postRes, revsRes] = await Promise.all([
            queryTagged(sid, {
              tag: 'message',
              ...(requireTags.length ? { require_tags: requireTags } : {}),
              exclusion: { exclude_tags: excludeTags },
              exclude_out_edge_kinds: ['replies_to', 'forked_from'],
              ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
              ...(beforeId ? { before_id: beforeId } : {}),
              limit,
              include_out_edges: true,
              incoming_summary: {
                edge_kinds: ['replies_to'],
                exclusion: { exclude_tags: ['superseded'] },
                max_owners: 3,
                max_descendants: 200,
              },
            }, sig),
            queryTagged(sid, {
              tag: 'post',
              ...(requireTags.length ? { require_tags: requireTags } : {}),
              exclusion: { exclude_tags: [...excludeTags, 'message'] },
              exclude_out_edge_kinds: ['replies_to', 'forked_from'],
              ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
              ...(beforeId ? { before_id: beforeId } : {}),
              limit,
              include_out_edges: true,
              incoming_summary: {
                edge_kinds: ['replies_to'],
                exclusion: { exclude_tags: ['superseded'] },
                max_owners: 3,
                max_descendants: 200,
              },
            }, sig),
            safeTableRevs(sid, ['message_reactions', 'ui_read_markers', 'channel_acls', 'store_members'], sig),
          ]);
          const data = buildFeedView(
            channel,
            knownChannels.length ? knownChannels : ['main'],
            msgRes.result,
            postRes.result,
            revsRes.revs,
            limit,
          );
          return {
            data,
            fromCache: msgRes.fromCache && postRes.fromCache && revsRes.fromCache,
            etag: msgRes.etag ?? postRes.etag,
          };
        },
        (st, data) => {
          st.feed = data;
        },
      );
    },
    fetchThread(threadRootId, params = {}, signal) {
      const startId = threadRootId.trim();
      const limit = params.limit && params.limit > 0 ? Math.trunc(params.limit) : 100;
      return runView<ThreadProjectionPayload>(
        'thread',
        signal,
        async (sid, sig) => {
          let nodeRes = await transport.read(sid, { kind: 'node', id: startId }, sig);
          if (!nodeRes.node) {
            throw new Error(`Thread root "${startId}" not found`);
          }
          let rootNode = nodeRes.node;
          const seenWalk = new Set<string>([rootNode.id]);
          for (let hop = 0; hop < 4; hop += 1) {
            const edgesRes = await transport.read(sid, { kind: 'edges', nodeId: rootNode.id, dir: 'out', edgeKind: 'replies_to' }, sig);
            const parentEdge = edgesRes.edges[0];
            if (!parentEdge) break;
            const parentId = stripTargetPrefix(parentEdge.dst);
            if (!parentId || seenWalk.has(parentId)) break;
            seenWalk.add(parentId);
            const pNodeRes = await transport.read(sid, { kind: 'node', id: parentId }, sig);
            if (!pNodeRes.node) break;
            rootNode = pNodeRes.node;
          }

          const [treeRaw, revsRes] = await Promise.all([
            transport.query(sid, {
              op: 'incoming_tree',
              query: {
                root_id: rootNode.id,
                edge_kinds: ['replies_to'],
                exclusion: { exclude_tags: ['superseded'] },
                ...(params.beforeTs !== undefined ? { before_ts: params.beforeTs } : {}),
                ...(params.beforeId ? { before_id: params.beforeId } : {}),
                limit,
              },
            }, sig) as Promise<{
              readonly data: unknown;
              readonly fromCache?: boolean;
              readonly etag?: string | null;
              readonly headers: Headers;
            }>,
            safeTableRevs(sid, ['message_reactions', 'channel_acls', 'store_members'], sig),
          ]);
          if (!isValidIncomingTreeEnvelope(treeRaw.data)) {
            throw new Error('Invalid incoming_tree query response');
          }
          const replies: SwarmPostItem[] = [];
          for (const entry of treeRaw.data.result.items) {
            if (!isObj(entry) || !isObj(entry['node'])) continue;
            const n = entry['node'];
            if (typeof n['id'] !== 'string' || n['deleted'] === true) continue;
            const tags = asStringArray(n['tags']);
            if (tags.includes('superseded')) continue;
            const body = isObj(n['body']) ? n['body'] : {};
            const ch = tagValue(tags, 'channel:') ?? (typeof body['channel'] === 'string' ? body['channel'] : undefined);
            const updatedAt = typeof n['updated_at'] === 'number' ? n['updated_at'] : 0;
            const createdAt = typeof n['created_at'] === 'number' ? n['created_at'] : updatedAt;
            replies.push({
              id: n['id'],
              tags,
              owner: typeof n['owner'] === 'string' ? n['owner'] : '',
              body,
              version: typeof n['version'] === 'number' ? n['version'] : 0,
              created_at: createdAt,
              updated_at: updatedAt,
              ...(ch ? { channel: ch } : {}),
            });
          }
          const rootPost = nodeRecordToSwarmPost(rootNode);
          const nextCursor =
            treeRaw.data.result.has_more &&
            typeof treeRaw.data.result.next_before_ts === 'number' &&
            typeof treeRaw.data.result.next_before_id === 'string'
              ? { before_ts: treeRaw.data.result.next_before_ts, before_id: treeRaw.data.result.next_before_id }
              : null;
          const data: ThreadProjectionPayload = {
            ok: true,
            thread_root_id: rootPost.id,
            channel: rootPost.channel ?? 'main',
            root: rootPost,
            replies,
            has_more: treeRaw.data.result.has_more,
            next_cursor: nextCursor,
            table_revs: revsRes.revs,
          };
          return {
            data,
            fromCache: treeRaw.fromCache === true && revsRes.fromCache,
            etag: treeRaw.etag ?? treeRaw.headers.get('etag'),
          };
        },
        (st, data) => {
          st.thread = data;
        },
      );
    },
    fetchTasks(params = {}, signal) {
      return runView<TasksProjectionPayload>(
        'tasks',
        signal,
        async (sid, sig) => {
          const hasClientFilters = Boolean(
            params.status ||
              params.owner ||
              params.channel ||
              params.priority !== undefined ||
              params.tag ||
              params.includeDone !== true ||
              params.includeArchived !== true,
          );
          const queryLimit = hasClientFilters
            ? 500
            : params.limit && params.limit > 0
              ? Math.min(500, Math.trunc(params.limit))
              : 200;
          const [res, revsRes] = await Promise.all([
            queryTagged(sid, {
              tag: 'task',
              include_out_edges: true,
              ...(params.beforeTs !== undefined ? { before_ts: params.beforeTs } : {}),
              ...(params.beforeId ? { before_id: params.beforeId } : {}),
              limit: queryLimit,
            }, sig),
            safeTableRevs(sid, ['channel_acls', 'store_members'], sig),
          ]);
          const data = buildTasksView(res.result.items, res.result.exhausted, revsRes.revs, params);
          return {
            data,
            fromCache: res.fromCache && revsRes.fromCache,
            etag: res.etag,
          };
        },
        (st, data) => {
          st.tasks = data;
        },
      );
    },
    fetchAgents(params = {}, signal) {
      return runView<AgentsProjectionPayload>(
        'agents',
        signal,
        async (sid, sig) => {
          const hasClientFilters = Boolean(
            params.role || params.status || !params.includeRetired || params.cursor || params.afterId,
          );
          const queryLimit = hasClientFilters
            ? 500
            : params.limit && params.limit > 0
              ? Math.min(500, Math.trunc(params.limit))
              : 200;
          const [res, revsRes] = await Promise.all([
            queryTagged(sid, {
              tag: 'actor',
              ...(!params.includeHumans ? { require_tags: ['agent'] } : {}),
              include_out_edges: true,
              limit: queryLimit,
            }, sig),
            safeTableRevs(sid, ['channel_acls', 'store_members'], sig),
          ]);
          const data = buildAgentsView(res.result.items, res.result.exhausted, revsRes.revs, params);
          return {
            data,
            fromCache: res.fromCache && revsRes.fromCache,
            etag: res.etag,
          };
        },
        (st, data) => {
          st.agents = data;
        },
      );
    },
    async refreshActiveWorkspace(signal) {
      await handle.fetchChannels(undefined, signal);
      const tasks: Promise<unknown>[] = [
        handle.fetchFeed({ channel: activeChannel }, signal),
        handle.fetchTasks(undefined, signal),
        handle.fetchAgents(undefined, signal),
      ];
      if (activeThreadRootId) {
        tasks.push(handle.fetchThread(activeThreadRootId, undefined, signal));
      }
      await Promise.all(tasks);
    },
    async commitReply(input, signal) {
      const sid = activeSid();
      const body = input.body.trim();
      if (!body) {
        return { ok: false, kind: 'validation', message: 'Empty reply body', sent: false };
      }
      const clientOpId = input.clientOpId && isValidClientOpId(input.clientOpId)
        ? input.clientOpId
        : makeClientOpId();
      const channel = input.channel?.trim() || activeChannel;
      const threadRootId = input.threadRootId?.trim() || activeThreadRootId || undefined;
      const msgId = `msg-${clientOpId}`;
      const tags = ['message', ...(channel !== 'main' ? [`channel:${channel}`] : [])];
      const ops: CommitOp[] = [
        {
          PutNode: {
            id: msgId,
            tags,
            body: {
              body,
              channel,
              created_at: Date.now(),
              ...(threadRootId ? { thread_id: threadRootId } : {}),
            },
          },
        },
        ...(threadRootId ? [putRepliesToEdge(msgId, threadRootId)] : []),
      ];
      const res = await transport.commit(
        { storeId: sid, clientOpId, preconditions: [], ops },
        signal ?? new AbortController().signal,
      );
      if (!res.ok && res.kind === 'auth_required') {
        markAuthRequiredLocal(sid, res.message, autoConfig);
      } else if (res.ok) {
        const st = ensureStore(sid);
        if (res.headSeq > st.headSeq) st.headSeq = res.headSeq;
        notify(autoConfig);
      }
      return res;
    },
    connectStream(handlers = {}, signal) {
      stopStream();
      const sid = handlers.storeId ?? activeSid();
      const st = ensureStore(sid);
      const ac = new AbortController();
      streamAc = ac;
      const sig = signal ? AbortSignal.any([signal, ac.signal]) : ac.signal;
      transport.connect(
        {
          storeId: sid,
          sinceSeq: st.headSeq,
          ...(st.storeUid ? { storeUid: st.storeUid } : {}),
          ...(st.schemaVersion !== null ? { schemaVersion: st.schemaVersion } : {}),
        },
        (ev) => {
          if (sig.aborted) return;
          if (ev.kind === 'hello') {
            st.headSeq = ev.headSeq;
            st.storeUid = ev.storeUid || st.storeUid;
            st.schemaVersion = ev.schemaVersion ?? st.schemaVersion;
            st.connectionState = 'live';
            st.authRequired = false;
            st.authError = null;
          } else if (ev.kind === 'delta') {
            if (ev.lastSeq > st.headSeq) st.headSeq = ev.lastSeq;
          } else if (ev.kind === 'resync') {
            if (typeof ev.headSeq === 'number') st.headSeq = ev.headSeq;
            if (ev.storeUid) st.storeUid = ev.storeUid;
            if (typeof ev.schemaVersion === 'number') st.schemaVersion = ev.schemaVersion;
          } else if (ev.kind === 'status') {
            st.connectionState = ev.state;
            if (ev.state === 'auth_required') {
              wipeStoreProjections(st);
              st.authRequired = true;
              st.authError = st.authError ?? 'Authentication required';
              ac.abort();
            }
          }
          handlers.onEvent?.(ev);
          notify(autoConfig);
        },
        sig,
      );
      return () => {
        if (streamAc === ac) streamAc = null;
        ac.abort();
      };
    },
    close() {
      if (closed) return;
      closed = true;
      stopStream();
      for (const st of perStore.values()) {
        for (const ac of st.inFlightAc) ac.abort();
        st.inFlightAc.clear();
      }
      listeners.clear();
      if (getStaticShellContext()?.transport === transport) {
        setStaticShellContext(null);
      }
      transport.close();
    },
  };

  return handle;
}

function readPostText(post: SwarmPostItem): string {
  const b = isObj(post.body) ? post.body : {};
  const isFeedback = post.tags?.includes('feedback') === true;
  const raw = isFeedback
    ? (b['text'] ?? b['body'] ?? b['summary'] ?? b['title'])
    : (b['body'] ?? b['text'] ?? b['summary'] ?? b['title']);
  return typeof raw === 'string' && raw.trim() ? raw : post.id;
}

function readPostAuthor(post: SwarmPostItem): string {
  const b = isObj(post.body) ? post.body : {};
  const raw = b['author'] ?? b['sender'] ?? post.owner;
  return typeof raw === 'string' && raw.trim() ? raw : 'unknown';
}

/**
 * Mounts a minimal, strictly CSP-safe, theme-token-styled Direct-Store Swarm UI
 * into `root` using only `/api/v1/query`, `/api/v1/read`, `/api/v1/table_revs`,
 * `/api/v1/commit`, and `/api/v1/events`.
 */
export function mountDirectStoreShell(
  root: HTMLElement,
  handle: DirectStoreBootHandle,
  opts: { readonly doc?: Document; readonly autoConnect?: boolean } = {},
): () => void {
  const doc = opts.doc ?? root.ownerDocument;
  let activeTab: 'feed' | 'tasks' | 'agents' = 'feed';
  let statusNote = '';
  let authInputError = '';
  let disposed = false;
  let lastSidebarKey = '';
  let lastContentKey = '';
  let refreshTimer: ReturnType<typeof setTimeout> | null = null;
  let refreshInFlight = false;
  let refreshQueued = false;

  const scheduleRefresh = (): void => {
    if (disposed || refreshTimer !== null) return;
    refreshTimer = setTimeout(() => {
      refreshTimer = null;
      if (disposed) return;
      if (refreshInFlight) {
        refreshQueued = true;
        return;
      }
      refreshInFlight = true;
      void handle.refreshActiveWorkspace().catch(() => undefined).finally(() => {
        refreshInFlight = false;
        if (refreshQueued && !disposed) {
          refreshQueued = false;
          scheduleRefresh();
        }
      });
    }, 50);
  };

  const startActiveStream = (): void => {
    handle.connectStream({
      onEvent: (ev) => {
        if (ev.kind === 'delta' || ev.kind === 'resync') scheduleRefresh();
      },
    });
  };

  const header = doc.createElement('header');
  header.style.cssText = 'display:flex;align-items:center;gap:8px;padding:10px 14px;border-bottom:1px solid var(--imp-border, currentColor);background:var(--imp-surface-elevated);color:var(--imp-text);flex-wrap:wrap;';

  const titleEl = doc.createElement('strong');
  titleEl.textContent = 'Impromptu';
  titleEl.style.marginRight = '8px';

  const storeSelect = doc.createElement('select');
  storeSelect.dataset['impStoreSelect'] = '1';
  storeSelect.setAttribute('aria-label', 'Active Store');
  for (const s of handle.config.stores) {
    const optEl = doc.createElement('option');
    optEl.value = s.id;
    optEl.textContent = s.label ? `${s.label} (${s.id})` : s.id;
    storeSelect.appendChild(optEl);
  }

  const connBadge = doc.createElement('span');
  connBadge.dataset['impConnState'] = 'offline';
  connBadge.style.cssText = 'font-size:12px;padding:2px 8px;border-radius:999px;border:1px solid var(--imp-border, currentColor);';

  const tabsWrap = doc.createElement('nav');
  tabsWrap.style.cssText = 'display:flex;gap:6px;margin-left:auto;';
  const tabBtns = new Map<'feed' | 'tasks' | 'agents', HTMLButtonElement>();
  for (const tab of ['feed', 'tasks', 'agents'] as const) {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.dataset['impTab'] = tab;
    btn.textContent = tab[0]!.toUpperCase() + tab.slice(1);
    btn.addEventListener('click', () => {
      activeTab = tab;
      render(handle.getState());
    });
    tabBtns.set(tab, btn);
    tabsWrap.appendChild(btn);
  }

  const refreshBtn = doc.createElement('button');
  refreshBtn.type = 'button';
  refreshBtn.textContent = 'Refresh';
  refreshBtn.addEventListener('click', () => {
    void handle.refreshActiveWorkspace().catch((e: unknown) => {
      statusNote = e instanceof Error ? e.message : String(e);
      render(handle.getState());
    });
  });

  header.append(titleEl, storeSelect, connBadge, tabsWrap, refreshBtn);

  const authBox = doc.createElement('section');
  authBox.dataset['impAuthRequired'] = '1';
  authBox.hidden = true;
  authBox.style.cssText = 'padding:12px 14px;border-bottom:1px solid var(--imp-border, currentColor);background:var(--imp-surface-warn);color:var(--imp-text);';
  const authMsg = doc.createElement('p');
  authMsg.style.margin = '0 0 8px 0';
  const pairLink = doc.createElement('a');
  pairLink.dataset['impPairLink'] = '1';
  pairLink.setAttribute('href', handle.pairUrl);
  pairLink.textContent = 'Pair / Sign in';
  pairLink.style.cssText = 'display:inline-block;margin:0 8px 8px 0;';
  const authForm = doc.createElement('form');
  authForm.style.cssText = 'display:flex;gap:8px;align-items:center;flex-wrap:wrap;';
  const tokenInput = doc.createElement('input');
  tokenInput.type = 'password';
  tokenInput.autocomplete = 'off';
  tokenInput.placeholder = 'Bearer token (optional for cookie auth)';
  tokenInput.setAttribute('aria-label', 'Store bearer token');
  const authBtn = doc.createElement('button');
  authBtn.type = 'submit';
  authBtn.textContent = 'Authenticate';
  authForm.append(tokenInput, authBtn);
  authBox.append(authMsg, pairLink, authForm);

  const bodyGrid = doc.createElement('main');
  bodyGrid.dataset['impDirectShell'] = '1';
  bodyGrid.style.cssText = 'display:grid;grid-template-columns:repeat(auto-fit, minmax(180px, 1fr));gap:12px;padding:12px 14px;min-height:0;';

  const sidebar = doc.createElement('aside');
  sidebar.dataset['impChannelsList'] = '1';
  const content = doc.createElement('section');
  content.dataset['impMainContent'] = '1';
  const statusEl = doc.createElement('p');
  statusEl.dataset['impStatusNote'] = '1';
  statusEl.style.cssText = 'font-size:12px;opacity:0.8;margin:4px 0;';

  const composerForm = doc.createElement('form');
  composerForm.dataset['impDirectComposer'] = '1';
  composerForm.style.cssText = 'display:flex;gap:8px;margin-top:10px;';
  const composerInput = doc.createElement('input');
  composerInput.type = 'text';
  composerInput.placeholder = 'Send message via /api/v1/commit...';
  composerInput.setAttribute('aria-label', 'Message reply');
  composerInput.style.flex = '1';
  const composerBtn = doc.createElement('button');
  composerBtn.type = 'submit';
  composerBtn.textContent = 'Send';
  composerForm.append(composerInput, composerBtn);

  const contentInner = doc.createElement('div');
  content.append(statusEl, contentInner, composerForm);
  bodyGrid.append(sidebar, content);

  root.replaceChildren(header, authBox, bodyGrid);

  storeSelect.addEventListener('change', () => {
    const nextId = storeSelect.value;
    if (!nextId) return;
    authInputError = '';
    statusNote = '';
    lastSidebarKey = '';
    lastContentKey = '';
    if (refreshTimer !== null) {
      clearTimeout(refreshTimer);
      refreshTimer = null;
    }
    void handle.switchStore(nextId).then(async () => {
      startActiveStream();
      await handle.refreshActiveWorkspace().catch(() => undefined);
    }).catch((e: unknown) => {
      statusNote = e instanceof Error ? e.message : String(e);
      render(handle.getState());
    });
  });

  authForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    const sid = handle.getState().activeStoreId;
    if (!sid) return;
    const rawTok = tokenInput.value.trim();
    tokenInput.value = '';
    try {
      handle.setStoreAuth(sid, rawTok ? { kind: 'bearer', token: rawTok } : { kind: 'cookie' });
    } catch (e: unknown) {
      authInputError = e instanceof Error ? e.message : String(e);
      statusNote = authInputError;
      render(handle.getState());
      return;
    }
    authInputError = '';
    statusNote = '';
    lastSidebarKey = '';
    lastContentKey = '';
    startActiveStream();
    void handle.refreshActiveWorkspace().catch((e: unknown) => {
      statusNote = e instanceof Error ? e.message : String(e);
      render(handle.getState());
    });
  });

  composerForm.addEventListener('submit', (ev) => {
    ev.preventDefault();
    const text = composerInput.value.trim();
    if (!text) return;
    const openThread = handle.getState().activeThreadRootId;
    void handle.commitReply({ body: text }).then(async (res) => {
      if (res.ok) {
        composerInput.value = '';
        statusNote = `Committed seq ${res.headSeq}`;
        if (openThread) {
          await handle.fetchThread(openThread).catch(() => undefined);
        }
        await handle.fetchFeed().catch(() => undefined);
      } else {
        statusNote = res.message;
      }
      render(handle.getState());
    });
  });

  const render = (snap: DirectBootStateSnapshot): void => {
    if (disposed) return;
    if (snap.activeStoreId && storeSelect.value !== snap.activeStoreId) {
      storeSelect.value = snap.activeStoreId;
    }
    const st = snap.activeStore;
    const cState = st?.connectionState ?? 'offline';
    connBadge.textContent = cState;
    connBadge.dataset['impConnState'] = cState;

    for (const [tab, btn] of tabBtns) {
      btn.setAttribute('aria-pressed', tab === activeTab ? 'true' : 'false');
    }

    const isAuthBlocked = Boolean(st?.authRequired);
    if (isAuthBlocked) {
      authBox.hidden = false;
      const errDetail = authInputError || st!.authError || '401/403';
      authMsg.textContent = `Store "${st!.storeId}" requires authentication (${errDetail}).`;
      bodyGrid.hidden = true;
      bodyGrid.style.display = 'none';
      composerForm.hidden = true;
      composerForm.style.display = 'none';
      sidebar.replaceChildren();
      contentInner.replaceChildren();
      lastSidebarKey = '';
      lastContentKey = '';
      return;
    }
    authInputError = '';
    authBox.hidden = true;
    bodyGrid.hidden = false;
    bodyGrid.style.display = 'grid';
    statusEl.textContent = statusNote;

    const chList = st?.channels?.channels ?? [];
    const sidebarKey = `${snap.activeStoreId ?? ''}\0${snap.activeChannel}\0${chList.join('\x1f')}`;
    if (sidebarKey !== lastSidebarKey) {
      lastSidebarKey = sidebarKey;
      sidebar.replaceChildren();
      const chTitle = doc.createElement('div');
      chTitle.textContent = 'Channels';
      chTitle.style.cssText = 'font-weight:600;margin-bottom:6px;';
      sidebar.appendChild(chTitle);
      for (const ch of chList) {
        const chBtn = doc.createElement('button');
        chBtn.type = 'button';
        chBtn.dataset['impChannel'] = ch;
        chBtn.textContent = `# ${ch}`;
        chBtn.style.cssText = 'display:block;width:100%;text-align:left;margin-bottom:4px;';
        if (ch === snap.activeChannel) chBtn.setAttribute('aria-current', 'true');
        chBtn.addEventListener('click', () => {
          handle.setActiveChannel(ch);
          void handle.fetchFeed({ channel: ch }).catch(() => undefined);
        });
        sidebar.appendChild(chBtn);
      }
    }

    let contentKey = `${snap.activeStoreId ?? ''}\0${activeTab}\0${snap.activeChannel}\0${snap.activeThreadRootId ?? ''}`;
    if (activeTab === 'feed') {
      contentKey += snap.activeThreadRootId && st?.thread
        ? `\0th:${st.thread.thread_root_id}:${st.thread.root.version ?? 0}:${st.thread.replies.map((r) => `${r.id}:${r.version ?? 0}`).join(',')}`
        : `\0fd:${st?.feed?.head_ts ?? 0}:${(st?.feed?.posts ?? []).map((p) => `${p.id}:${p.version ?? 0}`).join(',')}`;
      composerForm.hidden = false;
      composerForm.style.display = 'flex';
    } else if (activeTab === 'tasks') {
      contentKey += `\0tk:${(st?.tasks?.tasks ?? []).map((t) => `${t.id}:${t.version}:${t.status}`).join(',')}`;
      composerForm.hidden = true;
      composerForm.style.display = 'none';
    } else {
      contentKey += `\0ag:${(st?.agents?.agents ?? []).map((a) => `${a.id}:${String(a.live_status ?? '')}`).join(',')}`;
      composerForm.hidden = true;
      composerForm.style.display = 'none';
    }

    if (contentKey === lastContentKey) return;
    lastContentKey = contentKey;
    contentInner.replaceChildren();
    if (activeTab === 'feed') {
      if (snap.activeThreadRootId && st?.thread) {
        const backBtn = doc.createElement('button');
        backBtn.type = 'button';
        backBtn.textContent = '← Back to feed';
        backBtn.addEventListener('click', () => handle.setActiveThread(null));
        contentInner.appendChild(backBtn);
        const thList = [st.thread.root, ...st.thread.replies];
        for (const msg of thList) {
          const row = doc.createElement('article');
          row.dataset['impMsgId'] = msg.id;
          row.textContent = `[${readPostAuthor(msg)}] ${readPostText(msg)}`;
          contentInner.appendChild(row);
        }
      } else {
        const posts = st?.feed?.posts ?? [];
        for (const post of posts) {
          const row = doc.createElement('article');
          row.dataset['impMsgId'] = post.id;
          row.style.cssText = 'padding:6px 0;border-bottom:1px solid var(--imp-border, currentColor);';
          const textNode = doc.createElement('span');
          textNode.textContent = `[${readPostAuthor(post)}] ${readPostText(post)} `;
          const openBtn = doc.createElement('button');
          openBtn.type = 'button';
          openBtn.textContent = 'Thread';
          openBtn.addEventListener('click', () => {
            handle.setActiveThread(post.id);
            void handle.fetchThread(post.id).catch(() => undefined);
          });
          row.append(textNode, openBtn);
          contentInner.appendChild(row);
        }
      }
    } else if (activeTab === 'tasks') {
      const tasks = st?.tasks?.tasks ?? [];
      for (const task of tasks) {
        const row = doc.createElement('div');
        row.dataset['impTaskId'] = task.id;
        row.textContent = `[${task.status}] ${task.id}: ${task.title}`;
        contentInner.appendChild(row);
      }
    } else {
      const agents = st?.agents?.agents ?? [];
      for (const ag of agents) {
        const row = doc.createElement('div');
        row.dataset['impAgentId'] = ag.id;
        const label = typeof ag.display_name === 'string' && ag.display_name ? ag.display_name : ag.id;
        const status = typeof ag.live_status === 'string' ? ag.live_status : 'unknown';
        row.textContent = `${label} (${status})`;
        contentInner.appendChild(row);
      }
    }
  };

  const unsub = handle.subscribe(render);
  if (opts.autoConnect) startActiveStream();
  render(handle.getState());
  return () => {
    disposed = true;
    if (refreshTimer !== null) {
      clearTimeout(refreshTimer);
      refreshTimer = null;
    }
    unsub();
  };
}
