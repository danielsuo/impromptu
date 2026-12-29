// Lazy-loaded Option B Pure-Store multi-space federation & Drive-style badge helpers for packages/tasks/ui.

import { type ImpBadge, defineBadge } from '@imp/components/badge.js';
import type { ImpClient } from '@imp/core/host/client.js';
import type {
  TaskInboxItem,
  TaskPendingApproval,
  TaskProposal,
  TaskRow,
  TaskSpaceItemMeta,
  TaskTriageItem,
  TasksDegradedStore,
  TasksListResponse,
} from './tasks_model.js';

export type TaskSpaceHealthState = 'live' | 'syncing' | 'offline' | 'auth_expired' | 'revoked' | 'schema_mismatch';

export interface TaskSpaceDescriptor {
  readonly id: string;
  readonly displayName: string;
  readonly isShared: boolean;
  readonly isPrimary: boolean;
  readonly storeUid?: string;
  readonly url?: string;
  readonly health: TaskSpaceHealthState;
  readonly error?: string;
}

const SPACE_ID_RE = /^[a-z0-9][a-z0-9._-]{0,63}$/;
const DEFAULT_PER_STORE_TIMEOUT_MS = 1_500;
const isObj = (v: unknown): v is Record<string, unknown> => Boolean(v && typeof v === 'object' && !Array.isArray(v));
const asTrim = (v: unknown): string => (typeof v === 'string' ? v.trim() : '');

function titleizeSpaceId(id: string): string {
  return id
    .split(/[-_]+/)
    .filter(Boolean)
    .map((p) => p.charAt(0).toUpperCase() + p.slice(1))
    .join(' ') || id;
}

export function normalizeTaskSpaceFilter(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  const s = raw.trim().toLowerCase();
  if (!s || s === 'all') return '';
  return SPACE_ID_RE.test(s) ? s : '';
}

export function scopedTaskKey(storeId: string | undefined, taskId: string): string {
  const sid = asTrim(storeId);
  return sid ? `${sid}\0${taskId}` : taskId;
}

export function resolveTaskItemStoreId(
  item: TaskSpaceItemMeta | null | undefined,
  fallbackStoreId?: string,
): string {
  return asTrim(item?.storeId) || asTrim(fallbackStoreId);
}

export function classifyTaskSpaces(rawStores: readonly unknown[]): readonly TaskSpaceDescriptor[] {
  const out: TaskSpaceDescriptor[] = [];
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
    const health: TaskSpaceHealthState = rh === 'syncing'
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

export async function discoverTaskSpaces(opts: {
  readonly client?: Pick<ImpClient, 'fetch'> & { readonly directStore?: unknown };
  readonly stateSpaces?: readonly unknown[] | null;
  readonly signal?: AbortSignal;
}): Promise<readonly TaskSpaceDescriptor[]> {
  if (Array.isArray(opts.stateSpaces) && opts.stateSpaces.length > 0) {
    return classifyTaskSpaces(opts.stateSpaces);
  }
  const g = globalThis as Record<string, unknown>;
  const globalCfg = g['__impDirectStoreConfig'];
  if (isObj(globalCfg) && Array.isArray(globalCfg['stores'])) {
    return classifyTaskSpaces(globalCfg['stores']);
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
    if (isObj(raw) && Array.isArray(raw['stores'])) return classifyTaskSpaces(raw['stores']);
  } catch {
    // ignore transient probe errors
  }
  return [];
}

function tagItem<T extends object>(
  item: T,
  space: TaskSpaceDescriptor,
  cached: boolean,
): T & TaskSpaceItemMeta {
  return {
    ...item,
    storeId: space.id,
    storeLabel: space.displayName,
    isShared: space.isShared,
    ...(space.storeUid ? { storeUid: space.storeUid } : {}),
    ...(cached ? { cached: true } : {}),
  };
}

function tagListResponse(
  resp: TasksListResponse,
  space: TaskSpaceDescriptor,
  cached: boolean,
): {
  readonly tasks: readonly TaskRow[];
  readonly proposals: readonly TaskProposal[];
  readonly triage: readonly TaskTriageItem[];
  readonly inbox: readonly TaskInboxItem[];
  readonly approvals: readonly TaskPendingApproval[];
} {
  return {
    tasks: resp.tasks.map((t) => tagItem(t, space, cached)),
    proposals: resp.proposals.map((p) => tagItem(p, space, cached)),
    triage: resp.triage_items.map((tr) => tagItem(tr, space, cached)),
    inbox: resp.inbox_items.map((ib) => tagItem(ib, space, cached)),
    approvals: resp.pending_approvals.map((ap) => tagItem(ap, space, cached)),
  };
}

interface FanOutSpaceResult<T> {
  readonly space: TaskSpaceDescriptor;
  readonly data: T | null;
  readonly cached: boolean;
  readonly degraded: TasksDegradedStore | null;
}

async function fanOutTaskSpaces<T>(opts: {
  readonly spaces: readonly TaskSpaceDescriptor[];
  readonly activeSpaceId?: string;
  readonly perStoreTimeoutMs?: number;
  readonly cachedByStore?: ReadonlyMap<string, T>;
  readonly onRevokeStore?: (storeId: string) => void;
  readonly fetchSpace: (space: TaskSpaceDescriptor, signal: AbortSignal) => Promise<T | null>;
  readonly signal?: AbortSignal;
}): Promise<{
  readonly active: string;
  readonly visible: readonly TaskSpaceDescriptor[];
  readonly results: readonly FanOutSpaceResult<T>[];
}> {
  const active = normalizeTaskSpaceFilter(opts.activeSpaceId);
  const visible = active ? opts.spaces.filter((s) => s.id === active) : opts.spaces;
  const timeoutMs = opts.perStoreTimeoutMs ?? DEFAULT_PER_STORE_TIMEOUT_MS;

  const results = await Promise.all(
    visible.map(async (space): Promise<FanOutSpaceResult<T>> => {
      const fromCache = (status: TaskSpaceHealthState, error?: string): FanOutSpaceResult<T> => {
        const c = opts.cachedByStore?.get(space.id) ?? null;
        return {
          space,
          data: c,
          cached: Boolean(c),
          degraded: { storeId: space.id, storeLabel: space.displayName, status, ...(error ? { error } : {}) },
        };
      };
      if (space.health === 'revoked') {
        opts.onRevokeStore?.(space.id);
        return {
          space,
          data: null,
          cached: false,
          degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked', ...(space.error ? { error: space.error } : {}) },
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
        const raw = await opts.fetchSpace(space, ac.signal);
        if (!raw) return fromCache('offline', 'empty response');
        return { space, data: raw, cached: false, degraded: null };
      } catch (err) {
        if (opts.signal?.aborted) return { space, data: null, cached: false, degraded: null };
        const statusCode = isObj(err) && typeof err['status'] === 'number' ? err['status'] : 0;
        if (statusCode === 401) return fromCache('auth_expired', 'HTTP 401');
        if (statusCode === 403) {
          opts.onRevokeStore?.(space.id);
          return {
            space,
            data: null,
            cached: false,
            degraded: { storeId: space.id, storeLabel: space.displayName, status: 'revoked', error: 'HTTP 403' },
          };
        }
        return fromCache('offline', err instanceof Error ? err.message : String(err));
      } finally {
        clearTimeout(timer);
        opts.signal?.removeEventListener('abort', onParent);
      }
    }),
  );

  return { active, visible, results };
}

export interface MultiSpacePipelineResult<T> {
  readonly primarySpaceId: string;
  readonly entries: ReadonlyArray<{
    readonly space: TaskSpaceDescriptor;
    readonly data: T;
    readonly cached: boolean;
  }>;
  readonly degraded_stores: readonly TasksDegradedStore[];
}

export async function fetchMultiSpacePipeline<T>(opts: {
  readonly spaces: readonly TaskSpaceDescriptor[];
  readonly activeSpaceId?: string;
  readonly perStoreTimeoutMs?: number;
  readonly cachedByStore?: ReadonlyMap<string, T>;
  readonly onRevokeStore?: (storeId: string) => void;
  readonly fetchSpace: (space: TaskSpaceDescriptor, signal: AbortSignal) => Promise<T | null>;
  readonly signal?: AbortSignal;
}): Promise<MultiSpacePipelineResult<T>> {
  const { active, visible, results } = await fanOutTaskSpaces(opts);
  const primary = (active ? visible[0] : visible.find((s) => s.isPrimary) ?? visible[0]) ?? null;
  const entries: Array<{ readonly space: TaskSpaceDescriptor; readonly data: T; readonly cached: boolean }> = [];
  const degraded_stores: TasksDegradedStore[] = [];
  for (const r of results) {
    if (r.degraded) degraded_stores.push(r.degraded);
    if (r.data !== null) entries.push({ space: r.space, data: r.data, cached: r.cached });
  }
  return {
    primarySpaceId: primary?.id ?? (entries[0]?.space.id ?? ''),
    entries,
    degraded_stores,
  };
}

export async function fetchMultiSpaceTasks(opts: {
  readonly spaces: readonly TaskSpaceDescriptor[];
  readonly activeSpaceId?: string;
  readonly perStoreTimeoutMs?: number;
  readonly cachedByStore?: ReadonlyMap<string, TasksListResponse>;
  readonly onRevokeStore?: (storeId: string) => void;
  readonly fetchSpace: (space: TaskSpaceDescriptor, signal: AbortSignal) => Promise<TasksListResponse | null>;
  readonly signal?: AbortSignal;
}): Promise<TasksListResponse> {
  const { active, results } = await fanOutTaskSpaces(opts);

  const tasks: TaskRow[] = [];
  const proposals: TaskProposal[] = [];
  const triage_items: TaskTriageItem[] = [];
  const inbox_items: TaskInboxItem[] = [];
  const pending_approvals: TaskPendingApproval[] = [];
  const degraded_stores: TasksDegradedStore[] = [];
  let total = 0;
  let maxEpoch = 0;
  let nudgeEnabled = false;
  let defaultDeferMs: number | null = null;
  let completedWorkstreamCount = 0;
  let hasCompletedWorkstreamCount = false;

  for (const r of results) {
    if (r.degraded) degraded_stores.push(r.degraded);
    if (r.data) {
      const tagged = tagListResponse(r.data, r.space, r.cached);
      tasks.push(...tagged.tasks);
      proposals.push(...tagged.proposals);
      triage_items.push(...tagged.triage);
      inbox_items.push(...tagged.inbox);
      pending_approvals.push(...tagged.approvals);
      if (!r.cached) {
        total += r.data.total;
        maxEpoch = Math.max(maxEpoch, r.data.dag_epoch);
        if (r.data.nudge_enabled) nudgeEnabled = true;
        if (defaultDeferMs === null && r.data.default_defer_ms !== null) defaultDeferMs = r.data.default_defer_ms;
        // Sum live (`!r.cached`) counts consistently with `total`; omit when no live space defines it.
        const cwc = r.data.completed_workstream_count;
        if (typeof cwc === 'number' && Number.isFinite(cwc)) {
          completedWorkstreamCount += Math.max(0, Math.floor(cwc));
          hasCompletedWorkstreamCount = true;
        }
      }
    }
  }

  tasks.sort((a, b) => (a.priority !== b.priority ? a.priority - b.priority : b.updated_at - a.updated_at));
  return {
    ok: true,
    store_id: active || 'all',
    tasks,
    total: Math.max(total, tasks.length),
    next_cursor_ts: null,
    next_cursor_id: null,
    proposals,
    triage_items,
    inbox_items,
    pending_approvals,
    pending_tool_access_count: pending_approvals.length,
    merge_train: null,
    default_defer_ms: defaultDeferMs,
    nudge_enabled: nudgeEnabled,
    ...(hasCompletedWorkstreamCount ? { completed_workstream_count: completedWorkstreamCount } : {}),
    dag_epoch: maxEpoch,
    ...(degraded_stores.length > 0 ? { degraded_stores } : {}),
  };
}

/** Renders `0` badges for Personal tasks and ONE `20..24 px` `👥 <Space>` `<imp-badge>` for Shared tasks. */
export function renderTaskSpaceBadge(
  doc: Document,
  item: TaskSpaceItemMeta,
  activeSpaceId?: string,
): ImpBadge | null {
  if (!item.isShared || !item.storeId) return null;
  defineBadge();
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.className = 'imp-space-badge';
  b.size = 'sm';
  b.tone = item.cached ? 'warn' : 'neutral';
  b.variant = 'soft';
  b.dataset['spaceBadge'] = 'true';
  b.dataset['storeId'] = item.storeId;
  const label = item.storeLabel?.trim() || titleizeSpaceId(item.storeId);
  const narrowed = normalizeTaskSpaceFilter(activeSpaceId) === item.storeId;
  b.textContent = narrowed ? '👥' : `👥 ${label}`;
  b.setAttribute('aria-label', item.cached ? `Shared space: ${label} (cached offline)` : `Shared space: ${label}`);
  b.title = item.cached ? `${label} (cached)` : label;
  b.style.maxBlockSize = '22px';
  b.style.lineHeight = '1';
  b.style.whiteSpace = 'nowrap';
  return b;
}

export function attachTaskSpaceBadge(
  doc: Document,
  badgesContainer: HTMLElement,
  item: TaskSpaceItemMeta,
  activeSpaceId?: string,
): void {
  const prev = badgesContainer.querySelector<HTMLElement>(':scope > [data-space-badge="true"]');
  if (!item.isShared || !item.storeId) {
    prev?.remove();
    return;
  }
  const badge = renderTaskSpaceBadge(doc, item, activeSpaceId);
  if (!badge) return;
  if (prev) {
    if (prev.textContent !== badge.textContent || prev.getAttribute('tone') !== badge.getAttribute('tone')) {
      prev.replaceWith(badge);
    }
    return;
  }
  badgesContainer.insertBefore(badge, badgesContainer.firstChild);
}

export function formatTasksDegradedLine(d: TasksDegradedStore): string {
  const lbl = d.storeLabel || titleizeSpaceId(d.storeId);
  if (d.status === 'auth_expired') return `${lbl}: session expired`;
  if (d.status === 'revoked') return `${lbl}: access revoked`;
  if (d.status === 'schema_mismatch') return `${lbl}: update required`;
  return `${lbl} offline: showing cached items`;
}

export function renderTasksDegradedBar(
  doc: Document,
  degradedStores: readonly TasksDegradedStore[],
): HTMLElement | null {
  if (!degradedStores.length) return null;
  const bar = doc.createElement('div');
  bar.className = 'imp-tasks-banner is-info imp-degraded-spaces';
  bar.dataset['part'] = 'degraded-spaces';
  bar.setAttribute('role', 'status');
  bar.textContent = degradedStores.map(formatTasksDegradedLine).join(' · ');
  return bar;
}
