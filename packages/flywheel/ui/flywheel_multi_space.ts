// Lazy-loaded Option B Pure-Store multi-space federation & Drive-style badge helpers for packages/flywheel/ui.

import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import type { ImpClient } from '@imp/core/host/client.js';
import type {
  FlywheelAttentionItem,
  FlywheelAutoFixingItem,
  FlywheelDashboardData,
  FlywheelDashboardSummary,
  FlywheelExecutorInfo,
  FlywheelSourceInfo,
} from './flywheel_render.js';

export type FlywheelSpaceHealthState = 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';

export interface FlywheelSpaceDescriptor {
  readonly id: string;
  readonly displayName: string;
  readonly isShared: boolean;
  readonly isPrimary: boolean;
  readonly storeUid?: string;
  readonly url?: string;
  readonly health: FlywheelSpaceHealthState;
  readonly error?: string;
}

export interface FlywheelDegradedStore {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly status: FlywheelSpaceHealthState;
  readonly error?: string;
}

export interface FlywheelSpaceItemMeta {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly isShared: boolean;
  readonly cached?: boolean;
}

const SPACE_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const DEFAULT_PER_STORE_TIMEOUT_MS = 1_500;
const isObj = (v: unknown): v is Record<string, unknown> => Boolean(v && typeof v === 'object' && !Array.isArray(v));
const asTrim = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');

export interface FlywheelSpacePillSummary {
  readonly storeId: string;
  readonly storeLabel: string;
  readonly isShared: boolean;
  readonly needsYouCount: number;
  readonly activeWip: number;
  readonly health: FlywheelSpaceHealthState;
}

const itemSpaceMeta = new WeakMap<object, FlywheelSpaceItemMeta>();
const dashSpaceMeta = new WeakMap<object, {
  readonly itemBySubject: ReadonlyMap<string, FlywheelSpaceItemMeta>;
  readonly degradedStores: readonly FlywheelDegradedStore[];
  readonly spacePills: readonly FlywheelSpacePillSummary[];
}>();

export function getFlywheelItemSpace(item: object | null | undefined): FlywheelSpaceItemMeta | undefined {
  return item ? itemSpaceMeta.get(item) : undefined;
}

function titleizeSpaceId(id: string): string {
  return id
    .split(/[-_]+/)
    .filter(Boolean)
    .map((p) => p.charAt(0).toUpperCase() + p.slice(1))
    .join(' ') || id;
}

export function normalizeFlywheelSpaceFilter(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  const s = raw.trim().toLowerCase();
  if (!s || s === 'all') return '';
  return SPACE_ID_RE.test(s) ? s : '';
}

export function classifyFlywheelSpaces(rawStores: readonly unknown[]): readonly FlywheelSpaceDescriptor[] {
  const out: FlywheelSpaceDescriptor[] = [];
  const seen = new Set<string>();
  const total = rawStores.length;
  for (let i = 0; i < total; i++) {
    const raw = rawStores[i];
    if (!isObj(raw)) continue;
    const id = (asTrim(raw['id']) || asTrim(raw['store_id']) || asTrim(raw['storeId'])).toLowerCase();
    if (!id || !SPACE_ID_RE.test(id) || seen.has(id)) continue;
    seen.add(id);
    const isPrimary = raw['isPrimary'] === true || raw['is_primary'] === true || id === 'personal' || id === 'default';
    const isShared = typeof raw['isShared'] === 'boolean'
      ? raw['isShared']
      : typeof raw['is_shared'] === 'boolean'
        ? raw['is_shared']
        : (isPrimary ? false : total > 1 || i > 0);
    const rawName = asTrim(raw['displayName']) || asTrim(raw['display_name']) || asTrim(raw['label']);
    const displayName = rawName || (isShared ? titleizeSpaceId(id) : 'Personal');
    const url = asTrim(raw['url']).replace(/\/+$/, '');
    const storeUid = asTrim(raw['storeUid']) || asTrim(raw['store_uid']);
    const rh = asTrim(raw['health']) || asTrim(raw['status']);
    const health: FlywheelSpaceHealthState = rh === 'syncing'
      || rh === 'offline'
      || rh === 'auth_expired'
      || rh === 'revoked'
      || rh === 'schema_mismatch'
      ? rh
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

export async function discoverFlywheelSpaces(opts: {
  readonly client?: Pick<ImpClient, 'fetch'> & { readonly directStore?: unknown };
  readonly stateSpaces?: readonly unknown[] | null;
  readonly signal?: AbortSignal;
}): Promise<readonly FlywheelSpaceDescriptor[]> {
  if (Array.isArray(opts.stateSpaces) && opts.stateSpaces.length > 0) {
    return classifyFlywheelSpaces(opts.stateSpaces);
  }
  const g = globalThis as Record<string, unknown>;
  const globalCfg = g['__impDirectStoreConfig'];
  if (isObj(globalCfg) && Array.isArray(globalCfg['stores'])) {
    return classifyFlywheelSpaces(globalCfg['stores']);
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
    if (isObj(raw) && Array.isArray(raw['stores'])) return classifyFlywheelSpaces(raw['stores']);
  } catch {
    // ignore transient probe errors
  }
  return [];
}

function tagFwItem<T extends object>(
  item: T,
  meta: FlywheelSpaceItemMeta,
  bySubject: Map<string, FlywheelSpaceItemMeta>,
  subject?: string,
): T {
  const cloned = { ...item };
  itemSpaceMeta.set(cloned, meta);
  if (subject) bySubject.set(subject, meta);
  return cloned;
}

export function mergeFlywheelDashboards(
  perSpace: readonly {
    readonly space: FlywheelSpaceDescriptor;
    readonly data: FlywheelDashboardData | null;
    readonly cached: boolean;
    readonly degraded: FlywheelDegradedStore | null;
  }[],
): {
  readonly data: FlywheelDashboardData;
  readonly degradedStores: readonly FlywheelDegradedStore[];
  readonly spacePills: readonly FlywheelSpacePillSummary[];
} {
  const firstLive = perSpace.find((p) => p.data !== null)?.data ?? null;
  const baseSummary: FlywheelDashboardSummary = firstLive?.summary ?? {
    active_wip: 0,
    queued: 0,
    oldest_ready_age_ms: null,
    pending_triage_count: 0,
    blocking_count: 0,
    action_needed_count: 0,
    auto_fixing_count: 0,
    approved: 0,
    submitted: 0,
    landed_in_window: 0,
    changes_per_hr: 0,
    rolling_changes_per_hr: 0,
    bottleneck_stage: null,
    bottleneck_reason: null,
    median_cycle_ms: null,
    p90_cycle_ms: null,
    live_promoted_rev: null,
    last_promoted_binary_rev: null,
  };

  const bySubject = new Map<string, FlywheelSpaceItemMeta>();
  const attentionItems: FlywheelAttentionItem[] = [];
  const autoFixing: FlywheelAutoFixingItem[] = [];
  const executors: FlywheelExecutorInfo[] = [];
  const execSeen = new Set<string>();
  const sources: FlywheelSourceInfo[] = [];
  const degradedStores: FlywheelDegradedStore[] = [];
  const spacePills: FlywheelSpacePillSummary[] = [];

  let activeWip = 0;
  let queued = 0;
  let pendingTriage = 0;
  let blockingCount = 0;
  let actionNeededCount = 0;
  let autoFixingCount = 0;
  let oldestReady: number | null = null;

  for (const entry of perSpace) {
    if (entry.degraded) degradedStores.push(entry.degraded);
    const d = entry.data;
    if (!d) {
      spacePills.push({
        storeId: entry.space.id,
        storeLabel: entry.space.displayName,
        isShared: entry.space.isShared,
        needsYouCount: 0,
        activeWip: 0,
        health: entry.degraded?.status ?? entry.space.health,
      });
      continue;
    }
    const s = d.summary;
    const nyCount = s.needs_you_count ?? ((s.blocking_count ?? 0) + (s.action_needed_count ?? 0) || (d.attention_items?.length ?? 0));
    spacePills.push({
      storeId: entry.space.id,
      storeLabel: entry.space.displayName,
      isShared: entry.space.isShared,
      needsYouCount: nyCount,
      activeWip: s.active_wip ?? 0,
      health: entry.degraded?.status ?? entry.space.health,
    });
    const meta: FlywheelSpaceItemMeta = {
      storeId: entry.space.id,
      storeLabel: entry.space.displayName,
      isShared: entry.space.isShared,
      ...(entry.cached ? { cached: true } : {}),
    };
    activeWip += s.active_wip ?? 0;
    queued += s.queued ?? 0;
    pendingTriage += s.pending_triage_count ?? 0;
    blockingCount += s.blocking_count ?? 0;
    actionNeededCount += s.action_needed_count ?? 0;
    autoFixingCount += s.auto_fixing_count ?? 0;
    if (typeof s.oldest_ready_age_ms === 'number' && (oldestReady === null || s.oldest_ready_age_ms > oldestReady)) {
      oldestReady = s.oldest_ready_age_ms;
    }
    for (const att of d.attention_items ?? []) {
      attentionItems.push(tagFwItem(att, meta, bySubject, att.subject));
    }
    for (const af of d.auto_fixing ?? []) {
      autoFixing.push(tagFwItem(af, meta, bySubject, af.subject));
    }
    for (const ex of d.executors ?? []) {
      const k = `${entry.space.id}:${ex.id}`;
      if (execSeen.has(k)) continue;
      execSeen.add(k);
      executors.push(tagFwItem(ex, meta, bySubject));
    }
    for (const src of d.sources ?? []) {
      sources.push(tagFwItem(src, meta, bySubject, src.id));
    }
  }

  attentionItems.sort((a, b) => (a.severity === b.severity ? a.priority - b.priority : a.severity === 'blocking' ? -1 : 1));
  const merged: FlywheelDashboardData = {
    ...(firstLive ?? {
      now_ms: Date.now(),
      window: '24h' as const,
      executor: 'all',
      source: 'all',
      summary: baseSummary,
      executors: [],
      sources: [],
      stages: [],
      pressure_series: { bucket_ms: 3600_000, buckets: [] },
      throughput_series: { bucket_ms: 3600_000, buckets: [] },
      items_total: 0,
      items_truncated: false,
      items: [],
    }),
    summary: {
      ...baseSummary,
      active_wip: activeWip,
      queued,
      oldest_ready_age_ms: oldestReady,
      pending_triage_count: pendingTriage,
      blocking_count: blockingCount,
      action_needed_count: actionNeededCount,
      auto_fixing_count: autoFixingCount,
    },
    attention_items_total: attentionItems.length,
    attention_items: attentionItems,
    auto_fixing_total: autoFixing.length,
    auto_fixing: autoFixing,
    executors,
    sources,
  };
  dashSpaceMeta.set(merged, { itemBySubject: bySubject, degradedStores, spacePills });
  return { data: merged, degradedStores, spacePills };
}

export async function fetchMultiSpaceDashboard(opts: {
  readonly spaces: readonly FlywheelSpaceDescriptor[];
  readonly activeSpaceId?: string;
  readonly defaultToPersonal?: boolean;
  readonly perStoreTimeoutMs?: number;
  readonly cachedByStore?: ReadonlyMap<string, FlywheelDashboardData>;
  readonly onRevokeStore?: (storeId: string) => void;
  readonly fetchSpace: (space: FlywheelSpaceDescriptor, signal: AbortSignal) => Promise<FlywheelDashboardData>;
  readonly signal?: AbortSignal;
}): Promise<{
  readonly data: FlywheelDashboardData;
  readonly degradedStores: readonly FlywheelDegradedStore[];
  readonly spacePills: readonly FlywheelSpacePillSummary[];
}> {
  const active = normalizeFlywheelSpaceFilter(opts.activeSpaceId);
  const visible = active ? opts.spaces.filter((s) => s.id === active) : opts.spaces;
  const timeoutMs = opts.perStoreTimeoutMs ?? DEFAULT_PER_STORE_TIMEOUT_MS;

  const perSpace = await Promise.all(
    visible.map(async (space) => {
      const fromCache = (status: FlywheelSpaceHealthState, error?: string) => ({
        space,
        data: opts.cachedByStore?.get(space.id) ?? null,
        cached: true,
        degraded: { storeId: space.id, storeLabel: space.displayName, status, ...(error ? { error } : {}) },
      });
      if (space.health === 'revoked') {
        opts.onRevokeStore?.(space.id);
        return {
          space,
          data: null,
          cached: false,
          degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked' as const, ...(space.error ? { error: space.error } : {}) },
        };
      }
      if (space.health === 'offline' || space.health === 'auth_expired' || space.health === 'schema_mismatch') {
        return fromCache(space.health, space.error);
      }
      const ac = new AbortController();
      const onParent = () => ac.abort();
      opts.signal?.addEventListener('abort', onParent, { once: true });
      const timer = setTimeout(() => ac.abort(), timeoutMs);
      try {
        const data = await opts.fetchSpace(space, ac.signal);
        return { space, data, cached: false, degraded: null };
      } catch (err) {
        if (opts.signal?.aborted) return { space, data: null, cached: false, degraded: null };
        const st = isObj(err) && typeof err['status'] === 'number' ? err['status'] : 0;
        if (st === 401) return fromCache('auth_expired', 'HTTP 401');
        if (st === 403) {
          opts.onRevokeStore?.(space.id);
          return {
            space,
            data: null,
            cached: false,
            degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked' as const, error: 'HTTP 403' },
          };
        }
        return fromCache('offline', err instanceof Error ? err.message : String(err));
      } finally {
        clearTimeout(timer);
        opts.signal?.removeEventListener('abort', onParent);
      }
    }),
  );

  // When unfiltered and defaultToPersonal is enabled, Flywheel defaults its primary dashboard body
  // to Personal while computing compact shared-space summary-pill jumps across all attached spaces.
  const fullMerged = mergeFlywheelDashboards(perSpace);
  if (!active && opts.defaultToPersonal) {
    const primaryEntry = perSpace.find((p) => p.space.isPrimary && p.data !== null)
      ?? perSpace.find((p) => !p.space.isShared && p.data !== null)
      ?? perSpace.find((p) => p.data !== null);
    if (primaryEntry) {
      const personalOnly = mergeFlywheelDashboards([primaryEntry]);
      dashSpaceMeta.set(personalOnly.data, {
        itemBySubject: dashSpaceMeta.get(personalOnly.data)?.itemBySubject ?? new Map(),
        degradedStores: fullMerged.degradedStores,
        spacePills: fullMerged.spacePills,
      });
      return {
        data: personalOnly.data,
        degradedStores: fullMerged.degradedStores,
        spacePills: fullMerged.spacePills,
      };
    }
  }
  return fullMerged;
}

export function attachFlywheelSpaceBadge(
  doc: Document,
  rowEl: HTMLElement,
  meta: FlywheelSpaceItemMeta | undefined,
  activeSpaceId?: string,
): void {
  const prev = rowEl.querySelector<HTMLElement>('[data-space-badge="true"]');
  if (!meta?.isShared) {
    prev?.remove();
    delete rowEl.dataset['storeId'];
    return;
  }
  rowEl.dataset['storeId'] = meta.storeId;
  defineBadge();
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.className = 'imp-space-badge';
  b.size = 'sm';
  b.tone = meta.cached ? 'warn' : 'neutral';
  b.variant = 'soft';
  b.dataset['spaceBadge'] = 'true';
  b.dataset['storeId'] = meta.storeId;
  const label = meta.storeLabel || titleizeSpaceId(meta.storeId);
  const narrowed = normalizeFlywheelSpaceFilter(activeSpaceId) === meta.storeId;
  b.textContent = narrowed ? '👥' : `👥 ${label}`;
  b.setAttribute('aria-label', meta.cached ? `Shared space: ${label} (cached offline)` : `Shared space: ${label}`);
  b.title = meta.cached ? `${label} (cached)` : label;
  b.style.maxBlockSize = '22px';
  b.style.lineHeight = '1';
  b.style.whiteSpace = 'nowrap';
  if (prev) {
    if (prev.textContent !== b.textContent || prev.getAttribute('tone') !== b.getAttribute('tone')) prev.replaceWith(b);
    return;
  }
  const slot = rowEl.querySelector('.fw-row-head, .fw-row-top, .fw-card-head, .fw-src-head') ?? rowEl;
  slot.appendChild(b);
}

export function formatFlywheelDegradedLine(d: FlywheelDegradedStore): string {
  const lbl = d.storeLabel || titleizeSpaceId(d.storeId);
  if (d.status === 'auth_expired') return `${lbl}: session expired`;
  if (d.status === 'revoked') return `${lbl}: access revoked`;
  if (d.status === 'schema_mismatch') return `${lbl}: update required`;
  return `${lbl} offline: showing cached items`;
}

export function renderFlywheelDegradedBar(
  doc: Document,
  degradedStores: readonly FlywheelDegradedStore[],
): HTMLElement | null {
  if (!degradedStores.length) return null;
  const bar = doc.createElement('div');
  bar.className = 'fw-degraded-spaces imp-degraded-spaces';
  bar.dataset['part'] = 'degraded-spaces';
  bar.setAttribute('role', 'status');
  bar.textContent = degradedStores.map(formatFlywheelDegradedLine).join(' · ');
  return bar;
}

export function renderFlywheelSpacePills(
  doc: Document,
  pills: readonly FlywheelSpacePillSummary[],
  activeSpaceId?: string,
  onJump?: (storeId: string) => void,
): HTMLElement | null {
  const shared = pills.filter((p) => p.isShared);
  if (!shared.length) return null;
  const active = normalizeFlywheelSpaceFilter(activeSpaceId);
  const bar = doc.createElement('div');
  bar.className = 'fw-space-pills imp-space-pills';
  bar.dataset['part'] = 'space-pills';
  for (const sp of shared) {
    const a = doc.createElement('a');
    a.className = 'fw-space-pill';
    a.href = `/?view=flywheel&store=${encodeURIComponent(sp.storeId)}`;
    a.dataset['storeId'] = sp.storeId;
    a.dataset['active'] = active === sp.storeId ? 'true' : 'false';
    const counts = sp.needsYouCount > 0 ? `${sp.needsYouCount} needs you` : `${sp.activeWip} active`;
    a.textContent = `👥 ${sp.storeLabel} · ${counts}`;
    if (onJump) {
      a.addEventListener('click', (ev) => {
        if (ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey || ev.button !== 0) return;
        ev.preventDefault();
        onJump(sp.storeId);
      });
    }
    bar.appendChild(a);
  }
  return bar;
}

export function decorateFlywheelMultiSpaceDom(
  viewEl: HTMLElement,
  data: FlywheelDashboardData | null | undefined,
  activeSpaceId?: string,
  onJump?: (storeId: string) => void,
): void {
  const doc = viewEl.ownerDocument;
  const meta = data ? dashSpaceMeta.get(data) : undefined;
  const existingPills = viewEl.querySelector<HTMLElement>('[data-part="space-pills"]');
  const pillsBar = meta ? renderFlywheelSpacePills(doc, meta.spacePills, activeSpaceId, onJump) : null;
  if (pillsBar) {
    if (existingPills) existingPills.replaceWith(pillsBar);
    else viewEl.prepend(pillsBar);
  } else {
    existingPills?.remove();
  }
  const existingBar = viewEl.querySelector<HTMLElement>('[data-part="degraded-spaces"]');
  const bar = meta ? renderFlywheelDegradedBar(doc, meta.degradedStores) : null;
  if (bar) {
    if (existingBar) existingBar.replaceWith(bar);
    else viewEl.prepend(bar);
  } else {
    existingBar?.remove();
  }
  if (!meta) return;
  for (const row of viewEl.querySelectorAll<HTMLElement>('[data-subject]')) {
    const subj = row.dataset['subject'];
    if (!subj) continue;
    attachFlywheelSpaceBadge(doc, row, meta.itemBySubject.get(subj), activeSpaceId);
  }
}

const fwMultiCache = new Map<string, FlywheelDashboardData>();

export async function loadDash<R>(
  client: Pick<ImpClient, 'fetch'> & { readonly directStore?: unknown },
  ctx: { readonly state: unknown; readonly params: { readonly peek: () => Readonly<Record<string, unknown>> } },
  url: string,
  signal: AbortSignal,
  singleFlightGet: (
    client: Pick<ImpClient, 'fetch'>,
    scopeKey: string,
    url: string,
    sig: AbortSignal,
    getOpts?: { readonly bypassInFlight?: boolean },
  ) => Promise<{ readonly ok: boolean; readonly status: number; readonly body: unknown }>,
  getDash: () => Promise<R>,
  viewEl?: HTMLElement,
): Promise<R> {
  const d = await loadMultiSpaceFromCtx(client, ctx, 'fw-ms', url, signal, singleFlightGet, true, viewEl);
  return d ? ({ ok: true, status: 200, etag: null, sentEtag: null, body: d, fallback: null } as unknown as R) : getDash();
}

export async function loadMultiSpaceFromCtx(
  client: Pick<ImpClient, 'fetch'> & { readonly directStore?: unknown },
  ctx: { readonly state: unknown; readonly params: { readonly peek: () => Readonly<Record<string, unknown>> } },
  scopeKey: string,
  url: string,
  signal: AbortSignal,
  singleFlightGet: (
    client: Pick<ImpClient, 'fetch'>,
    scopeKey: string,
    url: string,
    sig: AbortSignal,
    getOpts?: { readonly bypassInFlight?: boolean },
  ) => Promise<{ readonly ok: boolean; readonly status: number; readonly body: unknown }>,
  forceFresh?: boolean,
  viewEl?: HTMLElement,
): Promise<FlywheelDashboardData | null> {
  const stSpaces = (ctx.state as { readonly spaces?: { readonly peek?: () => readonly unknown[] } }).spaces?.peek?.();
  const rawStore = ctx.params.peek()['store'];
  const activeSpaceId = typeof rawStore === 'string' ? rawStore.trim() : '';
  try {
    const res = await maybeFetchMultiSpaceFlywheel({
      client,
      stateSpaces: stSpaces ?? null,
      ...(activeSpaceId ? { activeSpaceId } : {}),
      scopeKey,
      url,
      signal,
      cachedByStore: fwMultiCache,
      singleFlightGet,
      ...(forceFresh ? { forceFresh: true } : {}),
    });
    if (!res.handled || !res.data) return null;
    if (viewEl) {
      setTimeout(() => decorateFlywheelMultiSpaceDom(viewEl, res.data, activeSpaceId), 32);
    }
    return res.data;
  } catch (e) {
    if (e && typeof e === 'object' && 'name' in e && (e as { name: string }).name === 'AbortError') return null;
    return null;
  }
}

export async function maybeFetchMultiSpaceFlywheel(opts: {
  readonly client: Pick<ImpClient, 'fetch'> & { readonly directStore?: unknown };
  readonly stateSpaces?: readonly unknown[] | null;
  readonly activeSpaceId?: string;
  readonly scopeKey: string;
  readonly url: string;
  readonly signal: AbortSignal;
  readonly cachedByStore: Map<string, FlywheelDashboardData>;
  readonly singleFlightGet: (
    client: Pick<ImpClient, 'fetch'>,
    scopeKey: string,
    url: string,
    sig: AbortSignal,
    getOpts?: { readonly bypassInFlight?: boolean },
  ) => Promise<{ readonly ok: boolean; readonly status: number; readonly body: unknown }>;
  readonly forceFresh?: boolean;
}): Promise<{ readonly handled: boolean; readonly data?: FlywheelDashboardData }> {
  const spaces = await discoverFlywheelSpaces({
    client: opts.client,
    stateSpaces: opts.stateSpaces ?? null,
    signal: opts.signal,
  });
  if (spaces.length < 2) return { handled: false };
  const sep = opts.url.includes('?') ? '&' : '?';
  const res = await fetchMultiSpaceDashboard({
    spaces,
    defaultToPersonal: true,
    ...(opts.activeSpaceId ? { activeSpaceId: opts.activeSpaceId } : {}),
    cachedByStore: opts.cachedByStore,
    onRevokeStore: (sid) => { opts.cachedByStore.delete(sid); },
    signal: opts.signal,
    fetchSpace: async (sp, spSig) => {
      const spUrl = `${opts.url}${sep}store_id=${encodeURIComponent(sp.id)}`;
      const resp = await opts.singleFlightGet(opts.client, `${opts.scopeKey}:${sp.id}`, spUrl, spSig, {
        ...(opts.forceFresh ? { bypassInFlight: true } : {}),
      });
      if (!resp.ok) throw Object.assign(new Error(`Flywheel HTTP ${resp.status}`), { status: resp.status });
      const d = resp.body as FlywheelDashboardData;
      opts.cachedByStore.set(sp.id, d);
      return d;
    },
  });
  return { handled: true, data: res.data };
}
