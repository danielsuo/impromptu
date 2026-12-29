// Lazy auxiliary-view projections and reactive bindings for swarm's `chat` and `agents` pages.
// Excluded from `index.js` static closure so cold root boot pays 0 requests for aux rendering.
import { dispatchCommand, sha256HexCanonicalJson } from '@imp/core/commands.js';
import { MISSING_VALUE } from '@imp/core/format.js';
import type { ImpClient } from '@imp/core/host/client.js';
import type { CommitOp, JsonObject, Precondition } from '@imp/core/idb.js';
import type { QueryResult } from '@imp/core/mount.js';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive.js';
import type { NodeRecord, SyncTransport, TransportCommitResult } from '@imp/core/state.js';
export { sha256HexCanonicalJson };
import { STATE_BADGE_TONE, getAgentsPetMoodSignal } from './agents_pet.js';
import { type AnyUiState, acquireSwarmBus } from './bus.js';
import {
  type SwarmOfflineCacheLike,
  acquireChannelMuteStore,
  cacheMatchesStore,
  fetchSwarmSnap,
  getSharedOfflineCache,
  invalidateSwarmGet,
  isSwarmAuthBlocked,
  peekSwarmSnap,
  watchSwarmCacheScope,
  wipeSwarmAuth,
} from './channel_mute.js';
import {
  type ChatChannelItem,
  MAIN_CHANNEL,
  buildVisibleChannels,
  mergeChannelNodes,
  projectPluginChannels,
  projectUserChannels,
} from './channels.js';
import type { AgentsMoodResult } from './graph.js';
import { getBusChannelMentions, getBusChannelUnread } from './history.js';

export type SwarmAuxTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface SwarmAuxViewRow {
  readonly key: string;
  readonly label: string;
  readonly subtitle?: string;
  readonly value?: string;
  readonly badge?: string;
  readonly tone?: SwarmAuxTone;
  readonly params?: Readonly<Record<string, string>>;
}

export interface SwarmAuxViewSnapshot {
  readonly state: 'ready' | 'loading' | 'empty' | 'offline' | 'error';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: SwarmAuxTone;
  readonly kpi?: string;
  readonly kpiTone?: 'ok' | 'warn' | 'danger';
  readonly sub?: string;
  readonly rows?: readonly SwarmAuxViewRow[];
  readonly totalRows?: number;
  readonly emptyText?: string;
  readonly meta?: string;
  readonly actionLabel: string;
}

export interface SwarmAuxRenderContext {
  readonly signal: AbortSignal;
  readonly update: (snapshot: SwarmAuxViewSnapshot | null) => void;
}

export interface SwarmChatAuxSource {
  readonly chQuery: ReadonlySignal<QueryResult<NodeRecord>>;
  readonly state: AnyUiState;
  readonly read: () => readonly ChatChannelItem[];
}

export interface ChatAuxInput {
  readonly channels: readonly ChatChannelItem[];
  readonly activeChannel: string;
  readonly unreadTotal: number;
  readonly mentionsTotal: number;
  readonly unreadKnown: boolean;
  readonly offline: boolean;
  readonly getUnread: (channelId: string) => number;
  readonly getMentions: (channelId: string) => number;
  readonly isMuted: (channelId: string) => boolean;
}

/** Projects unread/mention counts and up to 5 active channels into a dense Chat auxiliary snapshot. */
export function buildChatAuxSnapshot(i: ChatAuxInput): SwarmAuxViewSnapshot {
  const kn = i.unreadKnown, off = i.offline, cs = i.channels, n = cs.length;
  const nn = (v: number) => Math.max(0, Math.trunc(v));
  const pl = (k: number, w: string) => `${k} ${w}${k === 1 ? '' : 's'}`;
  const rows: SwarmAuxViewRow[] = cs
    .map((c, x) => ({ c, x, u: kn ? nn(i.getUnread(c.id)) : 0, m: kn ? nn(i.getMentions(c.id)) : 0, mu: i.isMuted(c.id), ac: c.id === i.activeChannel }))
    .sort((a, b) => +(b.m > 0 && !b.mu) - +(a.m > 0 && !a.mu) || +(b.u > 0 && !b.mu) - +(a.u > 0 && !a.mu) || +b.ac - +a.ac || b.u - a.u || a.x - b.x)
    .slice(0, 5)
    .map(({ c, u, m, mu, ac }) => {
      const s = ac ? 'Active' : mu ? 'Muted' : c.source === 'plugin' ? 'Plugin' : '';
      const b = { key: c.id, label: c.label || c.id, ...(s ? { subtitle: s } : {}), params: { channel: c.id } };
      return !kn ? { ...b, value: MISSING_VALUE }
        : m > 0 ? { ...b, badge: `@${m}`, tone: mu ? 'neutral' : 'warn' }
        : u > 0 ? { ...b, badge: String(u), tone: mu ? 'neutral' : 'accent' }
        : { ...b, value: '0' };
    });
  const ut = kn ? nn(i.unreadTotal) : 0, mt = kn ? nn(i.mentionsTotal) : 0, cl = pl(n, 'channel');
  const sub = mt > 0 ? `${pl(mt, 'mention')} · ${cl}` : n > 0 ? cl : '';
  return {
    state: rows.length ? 'ready' : off ? 'offline' : 'empty',
    title: 'Chat',
    ...(mt > 0 ? { badge: `@${mt}`, badgeTone: 'warn' as const } : ut > 0 ? { badge: `${ut} unread`, badgeTone: 'accent' as const } : off ? { badge: 'Offline', badgeTone: 'neutral' as const } : {}),
    kpi: !kn ? MISSING_VALUE : ut > 0 ? `${ut} unread` : 'All caught up',
    ...(sub ? { sub } : {}),
    rows,
    totalRows: n,
    emptyText: off ? 'Chat unavailable offline.' : 'No active channels.',
    actionLabel: 'Open Chat',
  };
}

/** Projects `AgentsMoodResult` into a `<= 5`-row auxiliary view aligned with `swarm.agents_pet`. */
export function buildAgentsAuxSnapshot(
  m: AgentsMoodResult | null,
  opts?: { readonly offline?: boolean },
): SwarmAuxViewSnapshot {
  const off = !!opts?.offline, base = { title: 'Agents', actionLabel: 'Open Agents' };
  if (!m) return { ...base, state: off ? 'offline' : 'loading', emptyText: off ? 'Agents unavailable offline.' : 'Loading agents…' };
  const c = m.counts;
  const rows: SwarmAuxViewRow[] = m.priorityAgents.slice(0, 5).map((a) => {
    const rt = STATE_BADGE_TONE[a.state], d = a.attentionReason || a.activeForm || a.activitySummary || a.role || a.stateLabel;
    return {
      key: a.id,
      label: a.id,
      ...(d ? { subtitle: d } : {}),
      badge: a.stateLabel,
      tone: rt === 'info' || (off && rt === 'ok') ? 'neutral' : rt,
      params: { agent: a.id, human: '', focus: '' },
    };
  });
  return {
    ...base,
    state: rows.length ? 'ready' : 'empty',
    ...(c.attention > 0
      ? { badge: `${c.attention} attn`, badgeTone: (c.error > 0 || c.throttled > 0 ? 'danger' : 'warn') as 'danger' | 'warn' }
      : off ? { badge: 'Offline', badgeTone: 'neutral' as const }
      : c.working > 0 ? { badge: `${c.working} working`, badgeTone: 'ok' as const } : {}),
    kpi: m.headline,
    rows,
    totalRows: c.online,
    emptyText: 'No active agents.',
  };
}

type SyncSig = ReadonlySignal<{ readonly phase?: string }> | undefined;

/** Lazily binds the `chat` page's auxiliary view (`unreadRev > 0` signals a known unread count). */
export function bindChatAux(
  doc: Document | null,
  unread: ReadonlySignal<{ readonly count: number; readonly mentions?: number }>,
  unreadRev: ReadonlySignal<number>,
  srcSig: ReadonlySignal<SwarmChatAuxSource | null> | null,
  sync: SyncSig,
  ctx: SwarmAuxRenderContext,
): void {
  if (ctx.signal.aborted) return;
  const bus = doc ? acquireSwarmBus(doc, ctx.signal) : null;
  const mutes = bus ? acquireChannelMuteStore(bus) : null;
  effect(() => {
    const rev = unreadRev.value;
    const u = unread.value;
    const src = srcSig ? srcSig.value : null;
    const overlay = bus ? bus.channelOverlay.value : undefined;
    const chItems = src && overlay ? mergeChannelNodes(src.chQuery.value.items, overlay) : (src ? src.chQuery.value.items : []);
    const channels = buildVisibleChannels(projectPluginChannels(chItems), projectUserChannels(chItems));
    const muted = mutes ? mutes.muted.value : null;
    const offline = (sync?.value.phase ?? src?.state.sync?.value.phase) === 'offline';
    const snap = buildChatAuxSnapshot({
      channels,
      activeChannel: bus ? bus.activeChannel.value : MAIN_CHANNEL,
      unreadTotal: u.count,
      mentionsTotal: u.mentions ?? 0,
      unreadKnown: rev > 0,
      offline,
      getUnread: (id) => (bus ? getBusChannelUnread(bus, id, true) : 0),
      getMentions: (id) => (bus ? getBusChannelMentions(bus, id) : 0),
      isMuted: (id) => Boolean(muted?.has(id)),
    });
    untrack(() => ctx.update(snap));
  }, { signal: ctx.signal });
}

/** Lazily binds the `agents` page's auxiliary view to the live `swarm.agents_pet` mood signal. */
export function bindAgentsAux(
  doc: Document | null,
  sync: SyncSig,
  ctx: SwarmAuxRenderContext,
): void {
  if (ctx.signal.aborted) return;
  const moodSig = doc ? getAgentsPetMoodSignal(doc) : null;
  effect(() => {
    const snap = buildAgentsAuxSnapshot(moodSig ? moodSig.value : null, {
      offline: sync?.value.phase === 'offline',
    });
    untrack(() => ctx.update(snap));
  }, { signal: ctx.signal });
}

export interface BriefAuxInput {
  readonly decide_count: number;
  readonly decide: readonly {
    readonly id: string;
    readonly kind: string;
    readonly title: string;
    readonly summary: string;
  }[];
}

const BRIEF_AUX_KIND: Readonly<Record<string, readonly [string, SwarmAuxTone]>> = {
  approval: ['Approve', 'warn'],
  decision: ['Decision', 'accent'],
  blocked: ['Blocked', 'danger'],
  review: ['Review', 'neutral'],
  triage: ['Triage', 'neutral'],
};

/** Projects a Brief snapshot into a `<= 5`-row auxiliary view ordered Waiting on me, then Needs attention. */
export function buildBriefAuxSnapshot(
  b: BriefAuxInput | null,
  opts?: { readonly offline?: boolean; readonly error?: boolean },
): SwarmAuxViewSnapshot {
  const off = !!opts?.offline, base = { title: 'Brief', actionLabel: 'Open Brief' };
  if (!b) {
    return opts?.error
      ? { ...base, state: 'error', emptyText: 'Could not load Brief.' }
      : { ...base, state: off ? 'offline' : 'loading', emptyText: off ? 'Brief unavailable offline.' : 'Loading Brief\u2026' };
  }
  const n = Math.max(0, Math.trunc(b.decide_count));
  const w: BriefAuxInput['decide'][number][] = [], a: BriefAuxInput['decide'][number][] = [];
  for (const d of b.decide) (d.kind === 'approval' || d.kind === 'decision' || d.kind === 'review' ? w : a).push(d);
  const rows: SwarmAuxViewRow[] = [...w, ...a].slice(0, 5).map((d) => {
    const [badge, tone] = BRIEF_AUX_KIND[d.kind] ?? ['Item', 'neutral'];
    return { key: d.id, label: d.title, ...(d.summary ? { subtitle: d.summary } : {}), badge, tone, params: { item: d.id } };
  });
  const kpi = [w.length ? `${w.length} waiting` : '', a.length ? `${a.length} attention` : ''].filter(Boolean).join(' \u00b7 ');
  return {
    ...base,
    state: rows.length ? 'ready' : 'empty',
    ...(n > 0 ? { badge: String(n), badgeTone: 'warn' as const } : off ? { badge: 'Offline', badgeTone: 'neutral' as const } : {}),
    kpi: kpi || (n > 0 ? `${n} open` : 'Nothing needs you'),
    rows,
    totalRows: n,
    emptyText: 'Nothing needs you.',
  };
}

/** Lazily binds the `brief` page's auxiliary view without pulling `brief.js` into Chat/Agents hover. */
export function bindBriefAux(
  doc: Document | null,
  client: Pick<ImpClient, 'fetch'> | null,
  sync: ReadonlySignal<{ readonly phase?: string; readonly storeId?: string; readonly storeEpoch?: number; readonly authRequired?: boolean }> | undefined,
  ctx: SwarmAuxRenderContext,
): void {
  if (ctx.signal.aborted) return;
  const local = signal<BriefAuxInput | null>(null);
  const failed = signal(false);
  const getSid = (): string => sync?.peek().storeId?.trim() || 'default';
  const getCache = () => getSharedOfflineCache();
  void import('./brief.js').then((m) => {
    if (ctx.signal.aborted) return;
    const live = m.getBriefController(doc);
    if (live) {
      effect(() => {
        const snap = buildBriefAuxSnapshot(live.projected.value, {
          offline: sync?.value.phase === 'offline',
          error: Boolean(live.error.value && !live.loading.value),
        });
        untrack(() => ctx.update(snap));
      }, { signal: ctx.signal });
      if (!live.projected.peek() && !live.loading.peek()) void live.refresh();
      return;
    }
    let auxEp = 0;
    const load = (): void => {
      if (ctx.signal.aborted || isSwarmAuthBlocked(sync?.peek())) return;
      const sid = getSid(), cache = getCache(), myEp = auxEp;
      const peeked = peekSwarmSnap(cache, m.BRIEF_SNAP_NAME, sid, m.parseBriefResponse);
      if (peeked) { local.value = peeked; failed.value = false; }
      if (sync?.peek().phase === 'offline') return;
      void fetchSwarmSnap({
        client,
        url: m.withStoreId(m.BRIEF_API_PATH, sid),
        snapName: m.BRIEF_SNAP_NAME,
        storeId: sid,
        cache,
        signal: ctx.signal,
        fallbackOnError: !local.peek(),
        getSeq: (d) => d?.head_seq,
        map: m.parseBriefResponse,
      }).then((r) => {
        if (ctx.signal.aborted || myEp !== auxEp) return;
        if (!r.ok && r.status === 401) { auxEp++; wipeSwarmAuth(cache, sid); local.value = null; failed.value = true; return; }
        if (!r.ok && r.status === 403) {
          auxEp++;
          const del = cacheMatchesStore(cache, sid)
            ? (cache as (typeof cache & { readonly deletePage?: (k: string) => Promise<void> }) | null)?.deletePage
            : undefined;
          if (typeof del === 'function') void del.call(cache, `snap:${m.BRIEF_SNAP_NAME}`).catch(() => undefined);
          if (client) invalidateSwarmGet(client, m.BRIEF_API_PATH);
          local.value = null;
          failed.value = true;
          return;
        }
        if (r.ok && r.data) { local.value = r.data; failed.value = false; }
        else if (!local.peek()) failed.value = true;
      }).catch(() => { if (!ctx.signal.aborted && myEp === auxEp && !local.peek()) failed.value = true; });
    };
    watchSwarmCacheScope({
      sync, getStoreId: getSid, getCache, signal: ctx.signal,
      onWipe: (why) => {
        auxEp++; local.value = null;
        failed.value = why === 'auth' || why === 'purge';
        if (why === 'scope' || why === 'reset') load();
      },
      onLive: load,
    });
    effect(() => {
      const snap = buildBriefAuxSnapshot(local.value, { offline: sync?.value.phase === 'offline', error: failed.value });
      untrack(() => ctx.update(snap));
    }, { signal: ctx.signal });
    load();
  }, () => {
    if (!ctx.signal.aborted) ctx.update(buildBriefAuxSnapshot(null, { offline: sync?.peek().phase === 'offline', error: true }));
  });
}

// --- Option B Direct-Store (/api/v1/* + agent_command) lazy adapter ---
export interface SwarmDirectStoreConfig {
  readonly mode?: 'direct' | 'legacy' | 'auto';
  readonly storeBaseUrl?: string;
  readonly storeId?: string;
  readonly principal?: string;
  readonly autoDetect?: boolean;
}

export interface SwarmResolvedDirectStore {
  readonly storeId: string;
  readonly storeBaseUrl: string;
  readonly principal: string | null;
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
 * Cache-only direct-store fetch wrapper: rejects non-POST /api/v1/{read,query} and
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
  if (ep !== 'read' && ep !== 'query') return miss();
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
  const cacheRes = (r: SwarmResolvedDirectStore): SwarmResolvedDirectStore => {
    resolvedClients.set(client, r);
    return r;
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

export async function v1ReadNode(
  client: Pick<ImpClient, 'fetch'> & { readonly baseUrl?: string },
  ds: SwarmResolvedDirectStore,
  id: string,
  signal?: AbortSignal,
  fx?: (u: string, i?: RequestInit) => Promise<Response>,
): Promise<{ readonly resp: Response; readonly node: StoreRawNode | null; readonly data: Record<string, unknown> }> {
  const { resp, data } = await v1Post(client, ds, 'read', { op: 'read', read: { Node: { id } } }, signal, fx);
  if (!resp.ok) return { resp, node: null, data };
  const result = dsIsRec(data['result']) ? data['result'] : {};
  const node = dsIsRec(result['Node']) ? parseRawNode(result['Node']) : null;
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
): Promise<{
  readonly resp: Response;
  readonly nodes: readonly StoreRawNode[];
  readonly edges: readonly StoreRawEdge[];
  readonly hasMore: boolean;
  readonly nextBeforeTs?: number;
  readonly nextBeforeId?: string;
  readonly data: Record<string, unknown>;
}> {
  const { resp, data } = await v1Post(client, ds, 'query', { op: 'incoming_tree', query }, signal, fx);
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
  const clamped = Math.max(1, Math.min(200, Math.trunc(limit)));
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
  await dispatchCommand(transport, {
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

