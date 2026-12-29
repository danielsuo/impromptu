// Lazy-loaded Option B Pure-Store multi-space federation & Drive-style badge helpers for packages/swarm/ui.

import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import type { ImpClient } from '@imp/core/host/client.js';
import type { JsonObject, NodeRecord } from '@imp/core/state.js';
import type { AnyUiState } from './bus.js';
import { type ChatChannelItem, MAIN_CHANNEL, projectPluginChannels, projectUserChannels, channelRecordToNode } from './channels.js';
import { type GraphMessage, normalizePrincipal } from './graph.js';

export type SpaceHealthState = 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';

export interface SpaceDescriptor {
  readonly id: string;
  readonly displayName: string;
  readonly isShared: boolean;
  readonly isPrimary: boolean;
  readonly storeUid?: string;
  readonly url?: string;
  readonly health: SpaceHealthState;
  readonly error?: string;
}

export interface DegradedSpaceNotice {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly status: SpaceHealthState;
  readonly error?: string;
}

export interface ScopedNodeRecord extends NodeRecord {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly isShared: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
}

export interface MultiSpaceChannelItem extends ChatChannelItem {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly isShared: boolean;
  readonly rawChannelId: string;
  readonly cached?: boolean;
}

export interface MultiSpaceMessageMeta {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly isShared: boolean;
  readonly storeUid?: string;
  readonly cached?: boolean;
}

export interface MultiSpaceAgentSummaryPill {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly agentCount: number;
  readonly humanCount: number;
}

export interface MultiSpaceSwarmSnapshot {
  readonly spaces: readonly SpaceDescriptor[];
  readonly activeSpaceId: string;
  readonly nodes: readonly ScopedNodeRecord[];
  readonly channels: readonly MultiSpaceChannelItem[];
  readonly actors: readonly ScopedNodeRecord[];
  readonly degradedStores: readonly DegradedSpaceNotice[];
}

const SPACE_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const STORE_V1 = '/api' + '/v1';
const DEFAULT_PER_STORE_TIMEOUT_MS = 1_500;
const SCOPED_CHANNEL_SEP = '/';

const isObj = (v: unknown): v is Record<string, unknown> => Boolean(v && typeof v === 'object' && !Array.isArray(v));
const asTrim = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');
const asStrArr = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);

function titleizeSpaceId(id: string): string {
  return id
    .split(/[-_]+/)
    .filter(Boolean)
    .map((part) => part.charAt(0).toUpperCase() + part.slice(1))
    .join(' ') || id;
}

export function normalizeSpaceFilter(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  const s = raw.trim().toLowerCase();
  if (!s || s === 'all') return '';
  return SPACE_ID_RE.test(s) ? s : '';
}

export function formatScopedChannelKey(storeId: string, channelId: string): string {
  const sid = storeId.trim() || 'personal';
  const ch = channelId.trim() || MAIN_CHANNEL;
  return `${sid}${SCOPED_CHANNEL_SEP}${ch}`;
}

export function parseScopedChannelKey(
  raw: string,
  fallbackStoreId = '',
): { readonly storeId: string; readonly channelId: string } {
  const clean = raw.trim();
  if (!clean) return { storeId: fallbackStoreId, channelId: MAIN_CHANNEL };
  const idx = clean.indexOf(SCOPED_CHANNEL_SEP);
  if (idx <= 0) return { storeId: fallbackStoreId, channelId: clean };
  return {
    storeId: clean.slice(0, idx).trim() || fallbackStoreId,
    channelId: clean.slice(idx + 1).trim() || MAIN_CHANNEL,
  };
}

export function classifySpaceEntries(rawStores: readonly unknown[]): readonly SpaceDescriptor[] {
  const out: SpaceDescriptor[] = [];
  const seen = new Set<string>();
  const total = rawStores.length;
  for (let i = 0; i < total; i++) {
    const raw = rawStores[i];
    if (!isObj(raw)) continue;
    const rawId = asTrim(raw['id']) || asTrim(raw['store_id']) || asTrim(raw['storeId']);
    const id = rawId.toLowerCase();
    if (!id || !SPACE_ID_RE.test(id) || seen.has(id)) continue;
    seen.add(id);
    const isPrimary = raw['isPrimary'] === true || raw['is_primary'] === true || id === 'personal' || id === 'default';
    let isShared: boolean;
    if (typeof raw['isShared'] === 'boolean') isShared = raw['isShared'];
    else if (typeof raw['is_shared'] === 'boolean') isShared = raw['is_shared'];
    else if (isPrimary) isShared = false;
    else isShared = total > 1 || i > 0;
    const rawName = asTrim(raw['displayName']) || asTrim(raw['display_name']) || asTrim(raw['label']);
    const displayName = rawName || (isShared ? titleizeSpaceId(id) : 'Personal');
    const url = asTrim(raw['url']).replace(/\/+$/, '');
    const storeUid = asTrim(raw['storeUid']) || asTrim(raw['store_uid']);
    const rawHealth = asTrim(raw['health']) || asTrim(raw['status']);
    const health: SpaceHealthState = rawHealth === 'syncing'
      || rawHealth === 'offline'
      || rawHealth === 'auth_expired'
      || rawHealth === 'revoked'
      || rawHealth === 'schema_mismatch'
      ? rawHealth
      : 'live';
    const err = asTrim(raw['error']);
    out.push({
      id,
      displayName,
      isShared,
      isPrimary: isPrimary || (!isShared && out.every((s) => !s.isPrimary)),
      ...(storeUid ? { storeUid } : {}),
      ...(url ? { url } : {}),
      health,
      ...(err ? { error: err } : {}),
    });
  }
  return Object.freeze(out);
}

export function resolveVisibleSpaces(
  spaces: readonly SpaceDescriptor[],
  activeSpaceId: string,
): readonly SpaceDescriptor[] {
  const norm = normalizeSpaceFilter(activeSpaceId);
  if (!norm) return spaces;
  return spaces.filter((s) => s.id === norm);
}

export async function discoverMultiSpaces(opts: {
  readonly client?: Pick<ImpClient, 'fetch' | 'baseUrl'> & { readonly directStore?: unknown };
  readonly stateSpaces?: readonly unknown[] | null;
  readonly signal?: AbortSignal;
}): Promise<readonly SpaceDescriptor[]> {
  if (Array.isArray(opts.stateSpaces) && opts.stateSpaces.length > 0) {
    return classifySpaceEntries(opts.stateSpaces);
  }
  const g = globalThis as Record<string, unknown>;
  const globalCfg = g['__impDirectStoreConfig'];
  if (isObj(globalCfg) && Array.isArray(globalCfg['stores'])) {
    return classifySpaceEntries(globalCfg['stores']);
  }
  if (!opts.client) return [];
  const hasStatic = Boolean(opts.client.directStore)
    || (typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]')));
  if (!hasStatic) return [];
  try {
    const resp = await opts.client.fetch('/config.json', {
      cache: 'no-store',
      credentials: 'same-origin',
      ...(opts.signal ? { signal: opts.signal } : {}),
    });
    if (!resp.ok) return [];
    const raw: unknown = await resp.json().catch(() => null);
    if (isObj(raw) && Array.isArray(raw['stores'])) {
      return classifySpaceEntries(raw['stores']);
    }
  } catch {
    // ignore transient probe errors
  }
  return [];
}

/**
 * Renders the Drive-style space badge:
 * - `0` badges on Personal rows (`isShared === false`).
 * - ONE compact `20..24 px` `👥 <Space>` `<imp-badge>` on Shared rows (collapsed to `👥` when filtered to that space).
 */
export function renderSpaceBadge(
  doc: Document,
  opts: {
    readonly storeId: string;
    readonly storeLabel: string;
    readonly isShared: boolean;
    readonly activeSpaceId?: string;
    readonly cached?: boolean;
  },
): ImpBadge | null {
  if (!opts.isShared) return null;
  defineBadge();
  const badge = doc.createElement('imp-badge') as ImpBadge;
  badge.className = 'imp-space-badge';
  badge.size = 'sm';
  badge.tone = opts.cached ? 'warn' : 'neutral';
  badge.variant = 'soft';
  badge.dataset['spaceBadge'] = 'true';
  badge.dataset['storeId'] = opts.storeId;
  const narrowed = normalizeSpaceFilter(opts.activeSpaceId) === opts.storeId;
  const label = opts.storeLabel.trim() || titleizeSpaceId(opts.storeId);
  badge.textContent = narrowed ? '👥' : `👥 ${label}`;
  badge.setAttribute('aria-label', opts.cached ? `Shared space: ${label} (cached offline)` : `Shared space: ${label}`);
  badge.title = opts.cached ? `${label} (cached)` : label;
  badge.style.maxBlockSize = '22px';
  badge.style.lineHeight = '1';
  badge.style.whiteSpace = 'nowrap';
  return badge;
}

export function formatDegradedSpaceText(d: DegradedSpaceNotice): string {
  const lbl = d.storeLabel || titleizeSpaceId(d.storeId);
  if (d.status === 'auth_expired') return `${lbl}: session expired`;
  if (d.status === 'revoked') return `${lbl}: access revoked`;
  if (d.status === 'schema_mismatch') return `${lbl}: update required`;
  return `${lbl} offline: showing cached items`;
}

/** Renders a single compact 1-line degraded-space notice without blocking live spaces. */
export function renderDegradedSpacesBar(
  doc: Document,
  degradedStores: readonly DegradedSpaceNotice[],
): HTMLElement | null {
  if (!degradedStores.length) return null;
  const bar = doc.createElement('div');
  bar.className = 'imp-degraded-spaces';
  bar.dataset['part'] = 'degraded-spaces';
  bar.setAttribute('role', 'status');
  bar.setAttribute('aria-live', 'polite');
  bar.textContent = degradedStores.map(formatDegradedSpaceText).join(' · ');
  return bar;
}

function parseRawNode(rawItem: unknown, space: SpaceDescriptor, cached = false): ScopedNodeRecord | null {
  if (!isObj(rawItem)) return null;
  const nr = isObj(rawItem['node']) ? rawItem['node'] : rawItem;
  if (nr['deleted'] === true) return null;
  const id = asTrim(nr['id']);
  if (!id) return null;
  const body = isObj(nr['body']) ? (nr['body'] as JsonObject) : ({} as JsonObject);
  const version = typeof nr['version'] === 'number' && Number.isFinite(nr['version']) ? nr['version'] : 1;
  const updated_at = typeof nr['updated_at'] === 'number' && Number.isFinite(nr['updated_at']) ? nr['updated_at'] : 0;
  return {
    id,
    owner: asTrim(nr['owner']),
    tags: asStrArr(nr['tags']),
    body,
    version,
    updated_at,
    storeId: space.id,
    storeLabel: space.displayName,
    isShared: space.isShared,
    ...(space.storeUid ? { storeUid: space.storeUid } : {}),
    ...(cached ? { cached: true } : {}),
  };
}

function isSafeSpaceBaseUrl(raw: string): boolean {
  if (!raw) return false;
  if (raw.startsWith('/')) return !raw.startsWith('//') && !/[\r\n]/.test(raw);
  try {
    const u = new URL(raw);
    return (u.protocol === 'https:' || u.protocol === 'http:') && !u.username && !u.password;
  } catch {
    return false;
  }
}

export function resolveSpaceBaseUrl(space: SpaceDescriptor, clientBaseUrl: string): string {
  const fallback = `/stores/${encodeURIComponent(space.id)}`;
  const rawCandidate = (space.url || '').trim().replace(/\/+$/, '');
  const raw = rawCandidate && isSafeSpaceBaseUrl(rawCandidate) ? rawCandidate : fallback;
  const bp = clientBaseUrl.replace(/\/+$/, '');
  if (raw.startsWith('/') && bp && raw.startsWith(`${bp}/`)) return raw.slice(bp.length);
  return raw;
}

async function fetchSingleSpaceSwarm(opts: {
  readonly client: Pick<ImpClient, 'fetch' | 'baseUrl'>;
  readonly space: SpaceDescriptor;
  readonly perStoreTimeoutMs: number;
  readonly cachedNodes?: readonly NodeRecord[];
  readonly onRevokeStore?: (storeId: string) => void;
  readonly signal?: AbortSignal;
}): Promise<{
  readonly nodes: readonly ScopedNodeRecord[];
  readonly channels: readonly MultiSpaceChannelItem[];
  readonly actors: readonly ScopedNodeRecord[];
  readonly degraded: DegradedSpaceNotice | null;
}> {
  const { client, space } = opts;
  const fallbackCached = (status: SpaceHealthState, error?: string) => {
    const cached = (opts.cachedNodes ?? []).map((n) => parseRawNode(n, space, true)).filter((n): n is ScopedNodeRecord => n !== null);
    const chNodes = cached.filter((n) => n.tags.includes('channel'));
    const actorNodes = cached.filter((n) => n.tags.includes('actor'));
    const msgNodes = cached.filter((n) => n.tags.includes('message'));
    return {
      nodes: msgNodes,
      channels: projectSpaceChannels(space, chNodes),
      actors: actorNodes,
      degraded: { storeId: space.id, storeLabel: space.displayName, status, ...(error ? { error } : {}) },
    };
  };

  if (space.health === 'revoked') {
    opts.onRevokeStore?.(space.id);
    return {
      nodes: [],
      channels: [],
      actors: [],
      degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked', ...(space.error ? { error: space.error } : {}) },
    };
  }
  if (space.health === 'offline' || space.health === 'auth_expired' || space.health === 'schema_mismatch') {
    return fallbackCached(space.health, space.error);
  }

  const ac = new AbortController();
  const onParentAbort = () => ac.abort();
  opts.signal?.addEventListener('abort', onParentAbort, { once: true });
  const timer = setTimeout(() => ac.abort(), opts.perStoreTimeoutMs);

  try {
    const base = resolveSpaceBaseUrl(space, client.baseUrl ?? '');
    const resp = await client.fetch(`${base}${STORE_V1}/read`, {
      method: 'POST',
      cache: 'no-store',
      headers: { accept: 'application/json', 'content-type': 'application/json' },
      body: JSON.stringify({
        op: 'read',
        read: {
          Snapshot: {
            reads: [
              { Nodes: { tags: ['message'], limit: 100 } },
              { Nodes: { tags: ['channel'], limit: 100 } },
              { Nodes: { tags: ['actor'], limit: 100 } },
            ],
          },
        },
      }),
      signal: ac.signal,
    });
    if (resp.status === 401) return fallbackCached('auth_expired', 'HTTP 401');
    if (resp.status === 403) {
      opts.onRevokeStore?.(space.id);
      return {
        nodes: [],
        channels: [],
        actors: [],
        degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked', error: 'HTTP 403' },
      };
    }
    if (!resp.ok) return fallbackCached('offline', `HTTP ${resp.status}`);
    const data: unknown = await resp.json().catch(() => null);
    const snap = isObj(data) && isObj(data['result']) && isObj(data['result']['Snapshot'])
      ? data['result']['Snapshot']
      : null;
    const results = snap && Array.isArray(snap['results']) ? snap['results'] : [];
    const extract = (idx: number): ScopedNodeRecord[] => {
      const slot = results[idx];
      const arr = isObj(slot) && Array.isArray(slot['Nodes']) ? slot['Nodes'] : [];
      return arr.map((item) => parseRawNode(item, space, false)).filter((n): n is ScopedNodeRecord => n !== null);
    };
    const msgNodes = extract(0);
    const chNodes = extract(1);
    const actorNodes = extract(2);
    return {
      nodes: msgNodes,
      channels: projectSpaceChannels(space, chNodes),
      actors: actorNodes,
      degraded: null,
    };
  } catch (err) {
    if (opts.signal?.aborted) {
      return { nodes: [], channels: [], actors: [], degraded: null };
    }
    return fallbackCached('offline', err instanceof Error ? err.message : String(err));
  } finally {
    clearTimeout(timer);
    opts.signal?.removeEventListener('abort', onParentAbort);
  }
}

function projectSpaceChannels(space: SpaceDescriptor, chNodes: readonly ScopedNodeRecord[]): readonly MultiSpaceChannelItem[] {
  const userCh = projectUserChannels(chNodes);
  const pluginCh = projectPluginChannels(chNodes);
  const items: MultiSpaceChannelItem[] = [{
    id: formatScopedChannelKey(space.id, MAIN_CHANNEL),
    rawChannelId: MAIN_CHANNEL,
    label: MAIN_CHANNEL,
    description: 'Direct and team conversations.',
    source: 'builtin',
    order: 0,
    storeId: space.id,
    storeLabel: space.displayName,
    isShared: space.isShared,
  }];
  const seen = new Set<string>([MAIN_CHANNEL]);
  for (const uc of userCh) {
    if (seen.has(uc.id)) continue;
    seen.add(uc.id);
    items.push({
      id: formatScopedChannelKey(space.id, uc.id),
      rawChannelId: uc.id,
      label: uc.label,
      description: uc.description,
      source: 'user',
      order: 10,
      version: uc.version,
      updatedAt: uc.updatedAt,
      storeId: space.id,
      storeLabel: space.displayName,
      isShared: space.isShared,
    });
  }
  for (const pc of pluginCh) {
    if (!pc.visible || seen.has(pc.id)) continue;
    seen.add(pc.id);
    items.push({
      id: formatScopedChannelKey(space.id, pc.id),
      rawChannelId: pc.id,
      label: pc.label,
      description: pc.description,
      source: 'plugin',
      plugin: pc.plugin,
      order: pc.order,
      storeId: space.id,
      storeLabel: space.displayName,
      isShared: space.isShared,
    });
  }
  return items;
}

/**
 * Bounded parallel read fan-out across attached spaces (`1..N`).
 * One offline/auth_expired/revoked space never blocks live spaces.
 */
export async function fetchMultiSpaceSwarmData(opts: {
  readonly client: Pick<ImpClient, 'fetch' | 'baseUrl'>;
  readonly spaces: readonly SpaceDescriptor[];
  readonly activeSpaceId?: string;
  readonly perStoreTimeoutMs?: number;
  readonly cachedByStore?: ReadonlyMap<string, readonly NodeRecord[]>;
  readonly onRevokeStore?: (storeId: string) => void;
  readonly signal?: AbortSignal;
}): Promise<MultiSpaceSwarmSnapshot> {
  const activeSpaceId = normalizeSpaceFilter(opts.activeSpaceId);
  const visible = resolveVisibleSpaces(opts.spaces, activeSpaceId);
  const timeoutMs = opts.perStoreTimeoutMs ?? DEFAULT_PER_STORE_TIMEOUT_MS;
  const settled = await Promise.all(
    visible.map((space) => fetchSingleSpaceSwarm({
      client: opts.client,
      space,
      perStoreTimeoutMs: timeoutMs,
      ...(opts.cachedByStore?.get(space.id) ? { cachedNodes: opts.cachedByStore.get(space.id)! } : {}),
      ...(opts.onRevokeStore ? { onRevokeStore: opts.onRevokeStore } : {}),
      ...(opts.signal ? { signal: opts.signal } : {}),
    })),
  );
  const nodes: ScopedNodeRecord[] = [];
  const channels: MultiSpaceChannelItem[] = [];
  const actors: ScopedNodeRecord[] = [];
  const degradedStores: DegradedSpaceNotice[] = [];
  for (const res of settled) {
    nodes.push(...res.nodes);
    channels.push(...res.channels);
    actors.push(...res.actors);
    if (res.degraded) degradedStores.push(res.degraded);
  }
  nodes.sort((a, b) => {
    const ta = typeof a.body['created_at'] === 'number' ? a.body['created_at'] : a.updated_at;
    const tb = typeof b.body['created_at'] === 'number' ? b.body['created_at'] : b.updated_at;
    if (ta !== tb) return ta - tb;
    if (a.storeId !== b.storeId) return a.storeId < b.storeId ? -1 : 1;
    return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
  });
  return {
    spaces: opts.spaces,
    activeSpaceId,
    nodes,
    channels,
    actors,
    degradedStores,
  };
}

/** Ensures inline replies/sends always target exact `itemStoreId` rather than the active space filter. */
export function buildMultiSpaceReplyTarget(opts: {
  readonly itemStoreId?: string;
  readonly activeSpaceId?: string;
  readonly spaces: readonly SpaceDescriptor[];
  readonly channel?: string;
}): { readonly storeId: string; readonly storeUid?: string; readonly channel: string } {
  const parsed = parseScopedChannelKey(opts.channel || MAIN_CHANNEL);
  const primary = opts.spaces.find((s) => !s.isShared) ?? opts.spaces[0];
  const targetStoreId = (opts.itemStoreId || parsed.storeId || normalizeSpaceFilter(opts.activeSpaceId) || primary?.id || 'personal').trim();
  const matched = opts.spaces.find((s) => s.id === targetStoreId);
  return {
    storeId: targetStoreId,
    ...(matched?.storeUid ? { storeUid: matched.storeUid } : {}),
    channel: parsed.channelId || MAIN_CHANNEL,
  };
}

/**
 * Projects `Agents` surface across spaces per `specs/multi-user.md` §6.3 & §6.5:
 * - In `All spaces` (`!activeSpaceId`): defaults to Personal actors + viewer's own `@<me>--*` shared-space agents,
 *   plus summary pills for each shared space to jump into `?store=<alias>` full roster.
 * - In `?store=<alias>`: shows that space's full roster (Humans + Team agents + `@user--name` agents).
 */
export function projectMultiSpaceAgents(opts: {
  readonly actors: readonly ScopedNodeRecord[];
  readonly spaces: readonly SpaceDescriptor[];
  readonly activeSpaceId?: string;
  readonly viewerId: string;
}): {
  readonly visibleActors: readonly ScopedNodeRecord[];
  readonly summaryPills: readonly MultiSpaceAgentSummaryPill[];
} {
  const active = normalizeSpaceFilter(opts.activeSpaceId);
  const viewerClean = normalizePrincipal(opts.viewerId || 'human:owner', opts.viewerId).id.toLowerCase();
  const ownedPrefix = viewerClean && viewerClean !== 'owner' ? `${viewerClean}--` : '';
  const pillsByStore = new Map<string, { storeLabel: string; agentCount: number; humanCount: number }>();

  for (const space of opts.spaces) {
    if (space.isShared) {
      pillsByStore.set(space.id, { storeLabel: space.displayName, agentCount: 0, humanCount: 0 });
    }
  }

  const visible: ScopedNodeRecord[] = [];
  for (const actor of opts.actors) {
    const isHuman = actor.id.startsWith('human:') || actor.tags.includes('human');
    if (actor.isShared) {
      const bucket = pillsByStore.get(actor.storeId) ?? { storeLabel: actor.storeLabel, agentCount: 0, humanCount: 0 };
      if (isHuman) bucket.humanCount += 1;
      else bucket.agentCount += 1;
      pillsByStore.set(actor.storeId, bucket);
    }
    if (active) {
      if (actor.storeId === active) visible.push(actor);
      continue;
    }
    if (!actor.isShared) {
      visible.push(actor);
      continue;
    }
    // In All spaces, include only viewer's own attached `@<me>--*` agents from shared spaces.
    if (!isHuman && ownedPrefix) {
      const bareId = actor.id.replace(/^(?:actor:|agent:)/i, '').toLowerCase();
      const bodyId = asTrim(actor.body['id']).toLowerCase();
      const ownerMatch = asTrim(actor.body['owned_by']).toLowerCase() === `human:${viewerClean}`
        || bareId.startsWith(ownedPrefix)
        || bodyId.startsWith(ownedPrefix);
      if (ownerMatch) visible.push(actor);
    }
  }

  const summaryPills: MultiSpaceAgentSummaryPill[] = [];
  if (!active) {
    for (const [storeId, info] of pillsByStore) {
      if (info.agentCount > 0 || info.humanCount > 0) {
        summaryPills.push({
          storeId,
          storeLabel: info.storeLabel,
          agentCount: info.agentCount,
          humanCount: info.humanCount,
        });
      }
    }
  }
  return { visibleActors: visible, summaryPills };
}

export function buildMultiSpaceChannelList(
  channels: readonly MultiSpaceChannelItem[],
  activeSpaceId?: string,
): readonly MultiSpaceChannelItem[] {
  const norm = normalizeSpaceFilter(activeSpaceId);
  const filtered = norm ? channels.filter((c) => c.storeId === norm) : channels;
  return [...filtered].sort((a, b) => {
    if (a.isShared !== b.isShared) return a.isShared ? 1 : -1;
    if (a.order !== b.order) return a.order - b.order;
    if (a.rawChannelId !== b.rawChannelId) return a.rawChannelId < b.rawChannelId ? -1 : 1;
    return a.storeId < b.storeId ? -1 : a.storeId > b.storeId ? 1 : 0;
  });
}

export function createSpaceBadgeNode(
  doc: Document,
  msg: Pick<GraphMessage, 'id'> & Partial<MultiSpaceMessageMeta>,
  activeSpaceId?: string,
): ImpBadge | null {
  if (!msg.isShared || !msg.storeId) return null;
  return renderSpaceBadge(doc, {
    storeId: msg.storeId,
    storeLabel: msg.storeLabel || titleizeSpaceId(msg.storeId),
    isShared: true,
    ...(activeSpaceId !== undefined ? { activeSpaceId } : {}),
    ...(msg.cached ? { cached: true } : {}),
  });
}

export function attachSpaceBadgeToRow(
  doc: Document,
  rowEl: HTMLElement,
  opts: {
    readonly storeId?: string;
    readonly storeLabel?: string;
    readonly isShared?: boolean;
    readonly activeSpaceId?: string;
    readonly cached?: boolean;
    readonly slotSelector?: string;
  },
): void {
  const existing = rowEl.querySelector<HTMLElement>(':scope [data-space-badge="true"]');
  if (!opts.isShared || !opts.storeId) {
    if (existing) existing.remove();
    delete rowEl.dataset['storeId'];
    delete rowEl.dataset['isShared'];
    return;
  }
  rowEl.dataset['storeId'] = opts.storeId;
  rowEl.dataset['isShared'] = 'true';
  const badge = renderSpaceBadge(doc, {
    storeId: opts.storeId,
    storeLabel: opts.storeLabel || titleizeSpaceId(opts.storeId),
    isShared: true,
    ...(opts.activeSpaceId !== undefined ? { activeSpaceId: opts.activeSpaceId } : {}),
    ...(opts.cached ? { cached: true } : {}),
  });
  if (!badge) return;
  if (existing) {
    if (existing.textContent !== badge.textContent || existing.getAttribute('tone') !== badge.getAttribute('tone')) {
      existing.replaceWith(badge);
    }
    return;
  }
  const slot = opts.slotSelector ? rowEl.querySelector<HTMLElement>(opts.slotSelector) : null;
  (slot ?? rowEl).appendChild(badge);
}

export function syncChannelRowSpaceBadge(
  doc: Document,
  row: HTMLElement,
  item: ChatChannelItem & Partial<MultiSpaceMessageMeta>,
  activeSpaceId?: string,
): void {
  const trailing = row.querySelector<HTMLElement>('[data-slot="trailing"]');
  if (!item.isShared || !item.storeId) {
    row.querySelector('[data-space-badge="true"]')?.remove();
    delete row.dataset['storeId'];
    return;
  }
  row.dataset['storeId'] = item.storeId;
  const badge = renderSpaceBadge(doc, {
    storeId: item.storeId,
    storeLabel: item.storeLabel || titleizeSpaceId(item.storeId),
    isShared: true,
    ...(activeSpaceId !== undefined ? { activeSpaceId } : {}),
    ...(item.cached ? { cached: true } : {}),
  });
  if (!badge) return;
  const prev = row.querySelector<HTMLElement>('[data-space-badge="true"]');
  if (prev) {
    if (prev.textContent !== badge.textContent) prev.replaceWith(badge);
  } else if (trailing) {
    trailing.hidden = false;
    trailing.insertBefore(badge, trailing.firstChild);
  } else {
    row.appendChild(badge);
  }
}

export function isChannelNodeRecord(n: NodeRecord): boolean {
  return n.tags.includes('channel') || Boolean(channelRecordToNode);
}

export interface FeedMultiSpaceController {
  readonly activeSpaceId: string;
  readonly channels: readonly MultiSpaceChannelItem[];
  readonly nodes: readonly ScopedNodeRecord[];
  readonly spaces: readonly SpaceDescriptor[];
  readonly metaByMsgId: ReadonlyMap<string, MultiSpaceMessageMeta>;
  applyRowBadge(doc: Document, el: HTMLElement, messageId: string): void;
  tagMessages(msgs: readonly GraphMessage[]): void;
  resolveSend<S extends AnyUiState>(opts: {
    readonly state: S;
    readonly replyTo: string | null;
    readonly parentId?: string;
    readonly targetChannel: string;
    readonly visibleChannels: readonly ChatChannelItem[];
  }): { readonly effectiveChannel: string; readonly targetStoreState: S };
}

export function formatScopedMsgMetaKey(storeId: string, id: string): string {
  return `${storeId}\0${id}`;
}

export function bindFeedMultiSpace(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly feed: HTMLElement;
  readonly client: Pick<ImpClient, 'fetch' | 'baseUrl'> & { readonly directStore?: unknown };
  readonly state: AnyUiState;
  readonly paramsSig: { readonly value: Readonly<Record<string, unknown>>; readonly peek: () => Readonly<Record<string, unknown>> };
  readonly signal: AbortSignal;
  readonly ctlSig: { value: FeedMultiSpaceController | null };
}): void {
  if (opts.signal.aborted) return;
  const prevMeta = new Map<string, MultiSpaceMessageMeta>();
  const cachedByStore = new Map<string, readonly NodeRecord[]>();
  const stSp = (opts.state as { readonly spaces?: { readonly value: readonly unknown[] } }).spaces?.value;
  const raw = (opts.state as { readonly activeSpaceId?: { readonly value: string } }).activeSpaceId?.value ?? opts.paramsSig.value['store'];
  const activeSpaceId = normalizeSpaceFilter(raw);
  void refreshFeedMultiSpace({
    doc: opts.doc, wrap: opts.wrap, feed: opts.feed, client: opts.client,
    stateSpaces: stSp ?? null, activeSpaceId, signal: opts.signal, prevMeta, cachedByStore,
  }).then((ctl) => { if (!opts.signal.aborted) opts.ctlSig.value = ctl; }, () => undefined);
}

export async function refreshFeedMultiSpace(opts: {
  readonly doc: Document;
  readonly wrap: HTMLElement;
  readonly feed: HTMLElement;
  readonly client: Pick<ImpClient, 'fetch' | 'baseUrl'> & { readonly directStore?: unknown };
  readonly stateSpaces?: readonly unknown[] | null;
  readonly activeSpaceId: string;
  readonly signal: AbortSignal;
  readonly prevMeta?: Map<string, MultiSpaceMessageMeta>;
  readonly cachedByStore?: Map<string, readonly NodeRecord[]>;
}): Promise<FeedMultiSpaceController | null> {
  if (opts.signal.aborted) return null;
  const spaces = await discoverMultiSpaces({
    client: opts.client,
    stateSpaces: opts.stateSpaces ?? null,
    signal: opts.signal,
  });
  if (opts.signal.aborted) return null;
  if (spaces.length < 2) {
    opts.wrap.querySelector('[data-part="degraded-spaces"]')?.remove();
    return null;
  }
  const cachedByStore = opts.cachedByStore ?? new Map<string, readonly NodeRecord[]>();
  const snap = await fetchMultiSpaceSwarmData({
    client: opts.client,
    spaces,
    activeSpaceId: opts.activeSpaceId,
    cachedByStore,
    onRevokeStore: (sid) => { cachedByStore.delete(sid); },
    signal: opts.signal,
  });
  if (opts.signal.aborted) return null;
  const liveByStore = new Map<string, NodeRecord[]>();
  for (const n of snap.nodes) {
    if (n.cached) continue;
    let bucket = liveByStore.get(n.storeId);
    if (!bucket) { bucket = []; liveByStore.set(n.storeId, bucket); }
    bucket.push(n);
  }
  for (const [sid, list] of liveByStore) cachedByStore.set(sid, list);
  const metaByMsgId = opts.prevMeta ?? new Map<string, MultiSpaceMessageMeta>();
  metaByMsgId.clear();
  const uniqueById = new Map<string, MultiSpaceMessageMeta | null>();
  for (const n of snap.nodes) {
    const meta: MultiSpaceMessageMeta = {
      storeId: n.storeId,
      storeLabel: n.storeLabel,
      isShared: n.isShared,
      ...(n.storeUid ? { storeUid: n.storeUid } : {}),
      ...(n.cached ? { cached: true } : {}),
    };
    metaByMsgId.set(formatScopedMsgMetaKey(n.storeId, n.id), meta);
    if (!uniqueById.has(n.id)) uniqueById.set(n.id, meta);
    else if (uniqueById.get(n.id)?.storeId !== n.storeId) uniqueById.set(n.id, null);
  }
  const lookupMeta = (messageId: string, storeId?: string): MultiSpaceMessageMeta | undefined => {
    const sid = storeId?.trim();
    if (sid) {
      const exact = metaByMsgId.get(formatScopedMsgMetaKey(sid, messageId));
      if (exact) return exact;
    }
    return uniqueById.get(messageId) ?? undefined;
  };
  opts.wrap.querySelector('[data-part="degraded-spaces"]')?.remove();
  const nextBar = renderDegradedSpacesBar(opts.doc, snap.degradedStores);
  if (nextBar) opts.wrap.insertBefore(nextBar, opts.feed);
  return {
    activeSpaceId: opts.activeSpaceId,
    channels: snap.channels,
    nodes: snap.nodes,
    spaces: snap.spaces,
    metaByMsgId,
    applyRowBadge(doc, el, messageId) {
      const m = lookupMeta(messageId, el.dataset['storeId']);
      attachSpaceBadgeToRow(doc, el, { ...(m ?? {}), activeSpaceId: opts.activeSpaceId, slotSelector: 'imp-message' });
    },
    tagMessages(msgs) {
      for (const msg of msgs) {
        const curSid = (msg as GraphMessage & { storeId?: string }).storeId;
        const mm = lookupMeta(msg.id, curSid);
        if (mm) (msg as GraphMessage & { storeId?: string }).storeId = mm.storeId;
      }
    },
    resolveSend(sOpts) {
      // Fail safe on bare-ID collisions across spaces (`uniqueById` is `null`): fall back to channel/Primary instead of cross-routing.
      const itemStoreId = (sOpts.replyTo ? uniqueById.get(sOpts.replyTo)?.storeId : undefined)
        ?? (sOpts.parentId ? uniqueById.get(sOpts.parentId)?.storeId : undefined)
        ?? sOpts.visibleChannels.find((c) => c.id === sOpts.targetChannel)?.storeId;
      const rt = buildMultiSpaceReplyTarget({
        ...(itemStoreId ? { itemStoreId } : {}),
        activeSpaceId: opts.activeSpaceId,
        spaces: snap.spaces,
        channel: sOpts.targetChannel,
      });
      const targetStoreState = (rt.storeId
        ? {
            ...sOpts.state,
            mutate: (tx: never) => (sOpts.state.mutate as (t: unknown) => unknown)({ ...(tx as object), storeId: rt.storeId }),
            ...(sOpts.state.enqueue ? { enqueue: (tx: never) => (sOpts.state.enqueue as (t: unknown) => unknown)({ ...(tx as object), storeId: rt.storeId }) } : {}),
          }
        : sOpts.state) as typeof sOpts.state;
      return { effectiveChannel: rt.channel, targetStoreState };
    },
  };
}

