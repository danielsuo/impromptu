import type { CommandContext, CommandSpec } from '@imp/core/dispatch';
import type { Capability, DoorClass } from '@imp/core/doors';
import { MISSING_VALUE } from '@imp/core/format';
import { signal, computed, effect, untrack } from '@imp/core/reactive';
import type { ReadonlySignal } from '@imp/core/reactive';
import { requestPageSearch } from '@imp/components/omnibox_search';
import type { ImpClient } from '@imp/core/host/client';
import { createPlatformAdapter } from '@imp/core/host/platform';
import type { PlatformAdapter } from '@imp/core/host/platform';
import { getTopFocusLayer, hasOpenOverlay, isEditableElement, isRovingTypeaheadActive, registerEscapePreemptor } from '@imp/core/focus';
import type { KeyEngine } from '@imp/core/key';
import { IDB_PREFIX, onCrossTabPurge } from '@imp/core/idb';
import type { CachedPageRecord, IdbStorage, JsonObject, JsonValue, OutboxEntry, PurgeTarget } from '@imp/core/idb';
import type { PluginSyncStatus } from '@imp/core/mount';
import { createPrefetchScheduler } from '@imp/core/prefetch';
import type { PrefetchClient, PrefetchIntentSource, PrefetchScheduler } from '@imp/core/prefetch';
import { StateError } from '@imp/core/state';
import type { CancelQueuedOptions, CancelQueuedResult, ConflictChoice, MutateInput, NodeQuerySpec, OutboxActionExecutor, TransportCommitResult } from '@imp/core/state';
import type { ChromeSummarySnapshot, ScopedDeltaFilter, WidgetContext, WidgetManifest, WidgetRegistry } from '@imp/core/widgets';
import { CONFIRM_GUARD_MS, confirmGate } from '@imp/components/confirm_gate';
import type { ConfirmGateOptions } from '@imp/components/confirm_gate';
import { createWorkingToasts } from '@imp/components/toast';
import type { ImpToast } from '@imp/components/toast';
import { FLYWHEEL_MOBILE_BREAKPOINT_PX, FLYWHEEL_MOBILE_SNOOZE_MS, FLYWHEEL_PIPELINE_MOVED_MSG, FLYWHEEL_UNPARK_ALL_CONFIRM_THRESHOLD, IMP_FLYWHEEL_VIEW_TAG, ImpFlywheelView, computeFlywheelBadgeIndicator, computeProseMissingDeps, defineFlywheelGlance, defineFlywheelView, isFlywheelExternalExecutor, isFlywheelExternalExecutorInData, isTasksViewAvailable, normalizeFlywheelFacet, parseFlywheelDrawerTarget, projectFlywheelGlanceSummary, resolveFlywheelVerdict, sameFlywheelDrawerTarget, serializeFlywheelDrawerTarget } from './flywheel_render.js';
import type { FlywheelQueueableTriageAction,  FlywheelAttentionItem, FlywheelAttentionKind, FlywheelBadgeIndicator, FlywheelConnectionState, FlywheelControlRequest, FlywheelDagPreview, FlywheelDashboardData, FlywheelDashboardSummary, FlywheelDrawerTarget, FlywheelHealthData, FlywheelHealthFindingAction, FlywheelQueuedTriageEntry, FlywheelResolvedTriageItem, FlywheelSectionId, FlywheelTaskDetail, FlywheelTaskEdgeEntry, FlywheelTriageCounts, FlywheelTriageDetail, FlywheelTriageMutation, FlywheelViewStatePatch, FlywheelWindowId } from './flywheel_render.js';
export * from './flywheel_render.js';

// plugins/flywheel/ui/index.ts — Async controller, offline IDB/outbox, fetch/SSE/rAF coordinator,
// control/triage mutation dispatcher, lazy drawer hydration, keyboard ergonomics, and Workbench registration.
// Zero cross-plugin imports: depends only on `@imp/core/*` and `@imp/components/*`.


export const FLYWHEEL_TRIAGE_OUTBOX_KIND = 'flywheel.triage' as const;
export const FLYWHEEL_OFFLINE_SCOPE_KEY = 'snap' as const;
export const FLYWHEEL_DASHBOARD_SNAP_KEY = 'snap:flywheel_dashboard' as const;
export const FLYWHEEL_HEALTH_SNAP_KEY = 'snap:flywheel_health' as const;
export const FLYWHEEL_HEALTH_FULL_SNAP_KEY = 'snap:flywheel_health_full' as const;
export const FLYWHEEL_RESOLVED_SNAP_KEY = 'snap:flywheel_triage_resolved' as const;
export const FLYWHEEL_TRIAGE_SNAP_KEY = 'snap:flywheel_triage' as const;
export const FLYWHEEL_SNAP_KEYS: readonly [string, string, string, string, string] = Object.freeze([
  FLYWHEEL_DASHBOARD_SNAP_KEY,
  FLYWHEEL_HEALTH_SNAP_KEY,
  FLYWHEEL_HEALTH_FULL_SNAP_KEY,
  FLYWHEEL_RESOLVED_SNAP_KEY,
  FLYWHEEL_TRIAGE_SNAP_KEY,
]);
const FLYWHEEL_SNAP_SCHEMA_VERSION = 1;
const FLYWHEEL_MAX_SNAP_BYTES = 1024 * 1024;
export const FLYWHEEL_STALE_AFTER_MS = 5 * 60 * 1_000;
const FLYWHEEL_OFFLINE_ERROR_CODE = 'E_OFFLINE_ONE_WAY' as const;
const FLYWHEEL_NEEDS_CONNECTION_LABEL = 'Needs connection' as const;


export const FLYWHEEL_OFFLINE_QUEUEABLE_TRIAGE_ACTIONS: readonly FlywheelQueueableTriageAction[] =
  Object.freeze(['defer', 'reject', 'reopen']);

export const FLYWHEEL_ONLINE_ONLY_CONTROL_ACTIONS: readonly FlywheelControlRequest['action'][] =
  Object.freeze([
    'unpark_task',
    'repark_task',
    'unpark_all',
    'pause_dispatch',
    'resume_dispatch',
    'reset_breaker',
    'pause_train',
    'resume_train',
    'kick_train',
    'sync_dag_edges',
    'archive_retired_suite',
  ]);


export type FlywheelActionGateSpec =
  | { readonly kind: 'control'; readonly action: FlywheelControlRequest['action'] }
  | {
      readonly kind: 'triage';
      readonly action: FlywheelTriageMutation['action'];
      readonly external?: boolean;
    }
  | { readonly kind: 'health_run' }
  | { readonly kind: 'health_finding_unbound' }
  | { readonly kind: 'sync_dag_edges' }
  | { readonly kind: 'undo_online' };

export interface FlywheelOfflineCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName: string;
}

export interface FlywheelPeekPageOptions {
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
  readonly allowStale?: boolean;
  readonly maxAgeMs?: number;
}

export interface FlywheelOfflineCachePutInput {
  readonly key: string;
  readonly scopeKey: string;
  readonly kind: 'snap';
  readonly payload: JsonValue;
  readonly asOfSeq?: number;
  readonly pinned?: 0 | 1;
  readonly stale?: boolean;
}

export interface FlywheelCachedPage<T = JsonValue> {
  readonly payload: T;
  readonly stale?: boolean;
  readonly fetchedAt?: number;
}

/** Minimal structural contract for the host-published partitioned `imp-ui-v2` page cache. */
export interface FlywheelOfflineCacheLike {
  readonly partition?: FlywheelOfflineCachePartition;
  peekPage?<T = JsonValue>(
    key: string,
    opts?: FlywheelPeekPageOptions,
  ): FlywheelCachedPage<T> | null;
  getPage<T = JsonValue>(key: string): Promise<FlywheelCachedPage<T> | null>;
  putPage(input: FlywheelOfflineCachePutInput): Promise<boolean>;
  deletePage?(key: string): Promise<void>;
  handleAuthRequired?(): Promise<void>;
}

/** Minimal structural contract for the unified `@imp/core/state` causal outbox. */
export interface FlywheelOutboxState {
  readonly sync: ReadonlySignal<
    Pick<PluginSyncStatus, 'phase'> & {
      readonly storeId?: string;
      readonly storeEpoch?: number;
      readonly authRequired?: boolean;
      readonly lastSyncedAt?: number | null;
    }
  >;
  readonly outbox: ReadonlySignal<readonly OutboxEntry[]>;
  enqueue(tx: MutateInput): Promise<OutboxEntry>;
  cancelQueued?(clientOpId: string, opts?: CancelQueuedOptions): Promise<CancelQueuedResult>;
  resolveConflict?(clientOpId: string, choice: ConflictChoice): Promise<void>;
  dismissOp?(clientOpId: string): void;
  retryNow?(): void;
  registerActionExecutor?(kind: string, fn: OutboxActionExecutor, signal?: AbortSignal): () => void;
  purgeAll?(): Promise<void>;
}


export interface FlywheelOutboxConflictInfo {
  readonly bindingId: string;
  readonly action: FlywheelQueueableTriageAction;
  readonly expectedRevision: string;
  readonly currentRevision: string | null;
  readonly message: string;
  readonly body: Record<string, unknown>;
}

const TRIAGE_BASE_PATH: string = ['', 'api', 'flywheel', 'triage'].join('/');
const PAGES_STORE = 'pages';
const CONFLICT_REV_TAG_RE = /\s*\[current_revision=([A-Za-z0-9._:/+-]{1,128})\]\s*$/;
const SAFE_REV_RE = /^[A-Za-z0-9._:/+-]{1,128}$/;
const TEXT_ENCODER = new TextEncoder();

function isRecord(raw: unknown): raw is Record<string, unknown> {
  return raw !== null && typeof raw === 'object' && !Array.isArray(raw);
}

/** Resolves explicit connection state (`live` | `reconnecting` | `offline`) from sync + network. */
function resolveFlywheelConnectionState(
  status: { readonly phase?: string } | undefined,
  networkOnline = true,
): FlywheelConnectionState {
  if (!networkOnline) return 'offline';
  if (!status) return 'live';
  const rec = status as Record<string, unknown>;
  if (rec['online'] === false || rec['offline'] === true || rec['authRequired'] === true) {
    return 'offline';
  }
  const st =
    typeof status.phase === 'string'
      ? status.phase
      : typeof rec['state'] === 'string'
        ? rec['state']
        : '';
  if (st === 'offline' || st === 'disconnected' || st === 'paused_auth' || st === 'auth_required') {
    return 'offline';
  }
  if (st === 'reconnecting') return 'reconnecting';
  // Keep `hydrating` mapped to `live` to avoid a boot `Reconnecting` flash (`!networkOnline` is caught above).
  return 'live';
}

/** True iff `action` is a pure-Store `two-way` triage action eligible for offline queueing. */
function isFlywheelOfflineQueueableTriage(
  action: string,
): action is FlywheelQueueableTriageAction {
  return action === 'defer' || action === 'reject' || action === 'reopen';
}

/** True iff the action is `one-way` or `online_only` and must fail closed offline. */
export function isFlywheelOnlineOnlyAction(spec: FlywheelActionGateSpec): boolean {
  if (spec.kind === 'triage') {
    if (!isFlywheelOfflineQueueableTriage(spec.action)) return true;
    return spec.action === 'reject' && spec.external === true;
  }
  return true;
}

/** Throws `StateError('E_OFFLINE_ONE_WAY')` when an `online_only`/`one-way` action runs offline. */
function assertFlywheelActionAllowed(
  spec: FlywheelActionGateSpec,
  offline: boolean,
): void {
  if (offline && isFlywheelOnlineOnlyAction(spec)) {
    throw new StateError(FLYWHEEL_OFFLINE_ERROR_CODE);
  }
}

/** True iff `err` carries the canonical `E_OFFLINE_ONE_WAY` error code. */
export function isFlywheelOfflineError(err: unknown): boolean {
  return isRecord(err) && err['code'] === FLYWHEEL_OFFLINE_ERROR_CODE;
}

/** Human-readable offline rejection notice preserving the `E_OFFLINE_ONE_WAY` code. */
function formatFlywheelOfflineError(detail?: string): string {
  return detail
    ? `${detail} — ${FLYWHEEL_NEEDS_CONNECTION_LABEL} (${FLYWHEEL_OFFLINE_ERROR_CODE})`
    : `${FLYWHEEL_NEEDS_CONNECTION_LABEL} (${FLYWHEEL_OFFLINE_ERROR_CODE})`;
}

/** Canonical causal-outbox coalesce key (`specs/flywheel.md`). */
function flywheelTriageCoalesceKey(bindingId: string): string {
  return `${FLYWHEEL_TRIAGE_OUTBOX_KIND}:${bindingId.trim()}`;
}

/** Parses `imp-ui-v2:<instanceId>:<principalHash>:<storeId>` into a typed partition, or `null`. */
export function parseFlywheelIdbPartition(dbName: string): FlywheelOfflineCachePartition | null {
  const prefix = `${IDB_PREFIX}:`;
  if (!dbName.startsWith(prefix)) return null;
  const parts = dbName.slice(prefix.length).split(':');
  if (parts.length !== 3 || !parts[0] || !parts[1] || !parts[2]) return null;
  try {
    return Object.freeze({
      instanceId: decodeURIComponent(parts[0]),
      principalHash: decodeURIComponent(parts[1]),
      storeId: decodeURIComponent(parts[2]),
      dbName,
    });
  } catch {
    return null;
  }
}

/** True iff a cross-tab `imp-ui-v2` purge target covers `partition` (or all partitions). */
export function purgeTargetMatchesFlywheel(
  target: PurgeTarget,
  partition?: Pick<FlywheelOfflineCachePartition, 'instanceId' | 'dbName'> | null,
): boolean {
  if (target === null) return true;
  if (typeof target === 'string') {
    return !partition?.dbName || target === partition.dbName;
  }
  if (isRecord(target) && typeof target['instanceId'] === 'string') {
    return !partition?.instanceId || target['instanceId'] === partition.instanceId;
  }
  return false;
}

function idbReq<T>(req: IDBRequest<T>): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error ?? new Error('IDB request failed'));
  });
}

function idbTxDone(tx: IDBTransaction): Promise<void> {
  return new Promise<void>((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onabort = () => reject(tx.error ?? new Error('IDB transaction aborted'));
    tx.onerror = () => reject(tx.error ?? new Error('IDB transaction failed'));
  });
}

/**
 * Adapts a partitioned `@imp/core/idb` `IdbStorage` (`imp-ui-v2` `pages` store) to
 * `FlywheelOfflineCacheLike` for standalone mounts without a host-supplied `offlineCache`.
 * Because records live inside the partitioned `imp-ui-v2` database, `storage.purge()`,
 * `purgeInstance()`, and `purgeAll()` wipe them atomically on sign-out.
 */
export function createFlywheelIdbSnapshotCache(
  storage: IdbStorage,
  opts?: {
    readonly partition?: FlywheelOfflineCachePartition;
    readonly schemaVersion?: number;
    readonly storeUid?: string | null;
    readonly now?: () => number;
    readonly signal?: AbortSignal;
  },
): FlywheelOfflineCacheLike & { dispose(): void } {
  const partition = opts?.partition ?? parseFlywheelIdbPartition(storage.dbName) ?? undefined;
  const schemaVersion = opts?.schemaVersion ?? FLYWHEEL_SNAP_SCHEMA_VERSION;
  const storeUid = opts?.storeUid ?? null;
  const now = opts?.now ?? Date.now;
  const mem = new Map<string, CachedPageRecord>();
  const keyEpochs = new Map<string, number>();
  let epoch = 0;
  let purged = false;
  const keyEpochOf = (key: string): number => keyEpochs.get(key) ?? 0;
  const isFresh = (key: string, myEpoch: number, myKeyEpoch: number): boolean =>
    !purged && myEpoch === epoch && myKeyEpoch === keyEpochOf(key);

  const stopPurge = onCrossTabPurge((target) => {
    if (purgeTargetMatchesFlywheel(target, partition)) {
      epoch += 1;
      purged = true;
      mem.clear();
      keyEpochs.clear();
    }
  }, opts?.signal);

  return {
    ...(partition ? { partition } : {}),
    peekPage<T = JsonValue>(
      key: string,
      peekOpts?: FlywheelPeekPageOptions,
    ): FlywheelCachedPage<T> | null {
      if (purged) return null;
      if (peekOpts) {
        if (peekOpts.instanceId !== undefined && peekOpts.instanceId !== partition?.instanceId) {
          return null;
        }
        if (
          peekOpts.principalHash !== undefined &&
          peekOpts.principalHash !== partition?.principalHash
        ) {
          return null;
        }
        if (peekOpts.storeId !== undefined && peekOpts.storeId !== partition?.storeId) {
          return null;
        }
      }
      const rec = mem.get(key);
      if (!rec) return null;
      if (peekOpts?.allowStale === false && rec.stale) return null;
      if (
        typeof peekOpts?.maxAgeMs === 'number' &&
        Number.isFinite(peekOpts.maxAgeMs) &&
        now() - rec.fetchedAt > peekOpts.maxAgeMs
      ) {
        return null;
      }
      return {
        payload: rec.payload as T,
        fetchedAt: rec.fetchedAt,
        ...(rec.stale !== undefined ? { stale: rec.stale } : {}),
      };
    },
    async getPage<T = JsonValue>(key: string): Promise<FlywheelCachedPage<T> | null> {
      if (purged || opts?.signal?.aborted) return null;
      const myEpoch = epoch;
      const myKeyEpoch = keyEpochOf(key);
      const hit = mem.get(key);
      if (hit) {
        return {
          payload: hit.payload as T,
          fetchedAt: hit.fetchedAt,
          ...(hit.stale !== undefined ? { stale: hit.stale } : {}),
        };
      }
      try {
        const db = await storage.open();
        if (!db || !isFresh(key, myEpoch, myKeyEpoch) || !db.objectStoreNames.contains(PAGES_STORE)) {
          return null;
        }
        const tx = db.transaction([PAGES_STORE], 'readonly');
        const raw = await idbReq<unknown>(tx.objectStore(PAGES_STORE).get(key));
        if (!isFresh(key, myEpoch, myKeyEpoch) || !isRecord(raw)) return null;
        if (raw['kind'] !== 'snap' || !('payload' in raw)) return null;
        if (raw['schemaVersion'] !== schemaVersion) return null;
        if ((raw['storeUid'] ?? null) !== storeUid) return null;
        const rec = raw as unknown as CachedPageRecord;
        mem.set(key, rec);
        return {
          payload: rec.payload as T,
          fetchedAt: typeof rec.fetchedAt === 'number' ? rec.fetchedAt : 0,
          ...(typeof rec.stale === 'boolean' ? { stale: rec.stale } : {}),
        };
      } catch {
        return null;
      }
    },
    async putPage(input: FlywheelOfflineCachePutInput): Promise<boolean> {
      if (purged || opts?.signal?.aborted) return false;
      const myEpoch = epoch;
      const myKeyEpoch = keyEpochOf(input.key);
      let bytes = 0;
      try {
        bytes = TEXT_ENCODER.encode(JSON.stringify(input.payload)).byteLength;
      } catch {
        return false;
      }
      if (bytes > FLYWHEEL_MAX_SNAP_BYTES) return false;
      const ts = now();
      const rec: CachedPageRecord = {
        key: input.key,
        scopeKey: input.scopeKey,
        kind: input.kind,
        storeUid,
        schemaVersion,
        asOfSeq: typeof input.asOfSeq === 'number' ? input.asOfSeq : 0,
        fetchedAt: ts,
        touchedAt: ts,
        bytes,
        ...(input.pinned !== undefined ? { pinned: input.pinned } : {}),
        ...(input.stale !== undefined ? { stale: input.stale } : {}),
        payload: input.payload,
      };
      try {
        await storage.runWrite(async (db) => {
          if (
            !isFresh(input.key, myEpoch, myKeyEpoch) ||
            !db.objectStoreNames.contains(PAGES_STORE)
          ) {
            return;
          }
          const tx = db.transaction([PAGES_STORE], 'readwrite');
          tx.objectStore(PAGES_STORE).put(rec);
          await idbTxDone(tx);
        });
        if (!isFresh(input.key, myEpoch, myKeyEpoch)) return false;
        mem.set(input.key, rec);
        return true;
      } catch {
        return false;
      }
    },
    async deletePage(key: string): Promise<void> {
      keyEpochs.set(key, keyEpochOf(key) + 1);
      mem.delete(key);
      if (purged) return;
      try {
        await storage.runWrite(async (db) => {
          if (!db.objectStoreNames.contains(PAGES_STORE)) return;
          const tx = db.transaction([PAGES_STORE], 'readwrite');
          tx.objectStore(PAGES_STORE).delete(key);
          await idbTxDone(tx);
        });
      } catch {
        // Ignore IDB delete failures on closed/purged storage.
      }
    },
    async handleAuthRequired(): Promise<void> {
      epoch += 1;
      mem.clear();
      if (purged) return;
      try {
        await storage.runWrite(async (db) => {
          if (!db.objectStoreNames.contains(PAGES_STORE)) return;
          const tx = db.transaction([PAGES_STORE], 'readwrite');
          const store = tx.objectStore(PAGES_STORE);
          for (const key of FLYWHEEL_SNAP_KEYS) store.delete(key);
          await idbTxDone(tx);
        });
      } catch {
        // Ignore IDB delete failures on closed/purged storage.
      }
    },
    dispose(): void {
      mem.clear();
      stopPurge();
    },
  };
}

/** Deletes all bounded `snap:flywheel_*` snapshot entries from `cache`. */
async function purgeFlywheelSnapshots(
  cache: FlywheelOfflineCacheLike | null | undefined,
): Promise<void> {
  if (!cache || typeof cache.deletePage !== 'function') return;
  await Promise.all(
    FLYWHEEL_SNAP_KEYS.map((key) => cache.deletePage!(key).catch(() => undefined)),
  );
}

/**
 * Purges Flywheel offline snapshots and queued `flywheel.triage` outbox entries on explicit
 * sign-out or principal change (recoverable `401` / `auth_required` preserves the outbox per
 * `specs/offline.md`). Pass `storage` (or `wipeState: true`) to wipe the entire partitioned
 * `imp-ui-v2` database atomically; note `wipeState: true` calls `state.purgeAll()` (which also
 * clears `sessionStorage`), whereas host-managed sign-out uses `purgeInstance`.
 */
async function purgeFlywheelOfflineState(opts: {
  readonly cache?: FlywheelOfflineCacheLike | null;
  readonly state?: FlywheelOutboxState | null;
  readonly storage?: Pick<IdbStorage, 'purge'> | null;
  readonly wipeState?: boolean;
  readonly onClearMemory?: () => void;
}): Promise<void> {
  opts.onClearMemory?.();
  await purgeFlywheelSnapshots(opts.cache);
  if (opts.state) {
    if (opts.wipeState && typeof opts.state.purgeAll === 'function') {
      await opts.state.purgeAll();
    } else {
      const entries = opts.state.outbox.peek();
      for (const entry of entries) {
        if (entry.action?.kind !== FLYWHEEL_TRIAGE_OUTBOX_KIND) continue;
        if (entry.status === 'queued' && typeof opts.state.cancelQueued === 'function') {
          await opts.state.cancelQueued(entry.clientOpId, { cascade: true, force: true }).catch(
            () => undefined,
          );
        } else if (
          entry.status === 'conflict' &&
          typeof opts.state.resolveConflict === 'function'
        ) {
          await opts.state.resolveConflict(entry.clientOpId, 'take-server').catch(() => undefined);
        } else if (typeof opts.state.dismissOp === 'function') {
          opts.state.dismissOp(entry.clientOpId);
        }
      }
    }
  }
  if (opts.storage) {
    await opts.storage.purge();
  }
}

/** Narrows an arbitrary widget/host `state` object to `FlywheelOutboxState` when supported. */
function asFlywheelOutboxState(raw: unknown): FlywheelOutboxState | null {
  if (!isRecord(raw)) return null;
  if (typeof raw['enqueue'] !== 'function') return null;
  const sync = raw['sync'];
  const outbox = raw['outbox'];
  if (!isRecord(sync) || typeof sync['peek'] !== 'function') return null;
  if (!isRecord(outbox) || typeof outbox['peek'] !== 'function') return null;
  return raw as unknown as FlywheelOutboxState;
}

/**
 * Enqueues a local `two-way` triage action (`defer`/`reject`/`reopen`) into the causal outbox.
 * Rejects external `reject` (`one-way`) with `E_OFFLINE_ONE_WAY`. Omits `clientOpId` unless
 * explicitly provided so `@imp/core/state` mints a fresh UUIDv7 per new intent while
 * `coalesceKey` collapses unsent repeats onto one slot and preserves its ID across retries.
 */
export async function enqueueFlywheelTriage(opts: {
  readonly state: FlywheelOutboxState;
  readonly req: FlywheelTriageMutation & {
    readonly action: FlywheelQueueableTriageAction;
    readonly expectedRevision: string;
  };
  readonly external?: boolean;
  readonly clientOpId?: string;
  readonly dependsOn?: readonly string[];
  readonly label?: string;
}): Promise<OutboxEntry> {
  const { req } = opts;
  const external = opts.external === true || isFlywheelExternalExecutor(req.executor);
  if (
    !isFlywheelOfflineQueueableTriage(req.action) ||
    (req.action === 'reject' && external)
  ) {
    throw new StateError(FLYWHEEL_OFFLINE_ERROR_CODE);
  }
  const bindingId = req.bindingId.trim();
  const expectedRevision = req.expectedRevision.trim();
  if (!bindingId || !expectedRevision) {
    throw new StateError('E_INVALID_OP');
  }
  const reason = typeof req.reason === 'string' && req.reason.trim() ? req.reason.trim() : undefined;
  const untilMs =
    typeof req.untilMs === 'number' && Number.isFinite(req.untilMs)
      ? Math.trunc(req.untilMs)
      : undefined;
  const payload: JsonObject = {
    binding_id: bindingId,
    action: req.action,
    expected_revision: expectedRevision,
    ...(reason !== undefined ? { reason } : {}),
    ...(untilMs !== undefined ? { until_ms: untilMs } : {}),
  };
  const verb = req.action === 'defer' ? 'Snooze' : req.action === 'reject' ? 'Dismiss' : 'Reopen';
  const coalesceKey = flywheelTriageCoalesceKey(bindingId);
  const deps = new Set<string>(opts.dependsOn ?? []);
  for (const e of opts.state.outbox.peek()) {
    if (e.status === 'acked' || e.clientOpId === opts.clientOpId || e.coalesceKey !== coalesceKey) continue;
    if (!(e.status === 'queued' && e.attempts === 0 && !e.needsProbe)) deps.add(e.clientOpId);
  }
  return opts.state.enqueue({
    ...(opts.clientOpId !== undefined ? { clientOpId: opts.clientOpId } : {}),
    door: 'two-way',
    ...(deps.size > 0 ? { dependsOn: [...deps] } : {}),
    ops: [],
    action: { kind: FLYWHEEL_TRIAGE_OUTBOX_KIND, payload },
    mergePolicy: 'cas',
    coalesceKey,
    label: opts.label ?? `${verb} ${bindingId}`,
  });
}

export interface UndoFlywheelTriageOptions {
  readonly inverse?: FlywheelTriageMutation & {
    readonly action: FlywheelQueueableTriageAction;
    readonly expectedRevision: string;
  };
  readonly external?: boolean;
}

/** Cancels a still-queued `flywheel.triage` entry (`Undo`), or enqueues `opts.inverse` if already sent. */
export async function undoQueuedFlywheelTriage(
  state: FlywheelOutboxState | null | undefined,
  clientOpId: string,
  opts?: UndoFlywheelTriageOptions,
): Promise<boolean> {
  if (!state || !clientOpId) return false;
  if (typeof state.cancelQueued === 'function') {
    const res = await state.cancelQueued(clientOpId);
    if (res.ok) return true;
    if (res.reason === 'has_dependents') return false;
  }
  const inverse = opts?.inverse;
  if (!inverse) return false;
  const cur = state.outbox.peek().find((e) => e.clientOpId === clientOpId);
  if (cur && (cur.status === 'conflict' || cur.status === 'failed')) return false;
  await enqueueFlywheelTriage({
    state,
    req: inverse,
    ...(opts.external !== undefined ? { external: opts.external } : {}),
    ...(cur && cur.status !== 'acked' ? { dependsOn: [clientOpId] } : {}),
  });
  return true;
}

function encodeConflictReason(message: string, currentRevision: string | null): string {
  const clean = message.replace(CONFLICT_REV_TAG_RE, '').trim() || 'Revision changed on server';
  if (currentRevision && SAFE_REV_RE.test(currentRevision)) {
    return `${clean} [current_revision=${currentRevision}]`;
  }
  return clean;
}

function decodeConflictReason(raw: string | undefined): {
  readonly reason: string;
  readonly currentRevision: string | null;
} {
  if (!raw) return { reason: 'Revision changed on server', currentRevision: null };
  const m = CONFLICT_REV_TAG_RE.exec(raw);
  const currentRevision = m?.[1] ?? null;
  const reason = raw.replace(CONFLICT_REV_TAG_RE, '').trim() || 'Revision changed on server';
  return { reason, currentRevision };
}

function parseTriagePayload(raw: unknown): {
  readonly bindingId: string;
  readonly action: FlywheelQueueableTriageAction;
  readonly expectedRevision: string;
  readonly reason?: string;
  readonly untilMs?: number;
} | null {
  if (!isRecord(raw)) return null;
  const bindingId = typeof raw['binding_id'] === 'string' ? raw['binding_id'].trim() : '';
  const action = typeof raw['action'] === 'string' ? raw['action'].trim() : '';
  const expectedRevision =
    typeof raw['expected_revision'] === 'string' ? raw['expected_revision'].trim() : '';
  if (!bindingId || !expectedRevision || !isFlywheelOfflineQueueableTriage(action)) return null;
  const reason =
    typeof raw['reason'] === 'string' && raw['reason'].trim() ? raw['reason'].trim() : undefined;
  const untilMs =
    typeof raw['until_ms'] === 'number' && Number.isFinite(raw['until_ms'])
      ? Math.trunc(raw['until_ms'])
      : undefined;
  return {
    bindingId,
    action,
    expectedRevision,
    ...(reason !== undefined ? { reason } : {}),
    ...(untilMs !== undefined ? { untilMs } : {}),
  };
}

/** Projects all non-acked `flywheel.triage` entries from the unified causal outbox. */
export function projectFlywheelQueuedTriage(
  outbox: readonly OutboxEntry[],
  conflictRevisions?: ReadonlyMap<string, string>,
): readonly FlywheelQueuedTriageEntry[] {
  const out: FlywheelQueuedTriageEntry[] = [];
  for (const entry of outbox) {
    if (entry.action?.kind !== FLYWHEEL_TRIAGE_OUTBOX_KIND || entry.status === 'acked') continue;
    const parsed = parseTriagePayload(entry.action.payload);
    if (!parsed) continue;
    const decoded =
      entry.status === 'conflict' ? decodeConflictReason(entry.conflict?.reason) : null;
    const currentRevision =
      entry.status === 'conflict'
        ? (conflictRevisions?.get(entry.clientOpId) ?? decoded?.currentRevision ?? null)
        : undefined;
    out.push({
      clientOpId: entry.clientOpId,
      bindingId: parsed.bindingId,
      action: parsed.action,
      expectedRevision: parsed.expectedRevision,
      status: entry.status,
      ...(entry.attempts ? { attempts: entry.attempts } : {}),
      ...(entry.needsProbe ? { needsProbe: true } : {}),
      ...(parsed.reason !== undefined ? { reason: parsed.reason } : {}),
      ...(parsed.untilMs !== undefined ? { untilMs: parsed.untilMs } : {}),
      createdAt: entry.createdAt,
      ...(decoded ? { conflictReason: decoded.reason } : {}),
      ...(currentRevision !== undefined ? { currentRevision } : {}),
      ...(entry.error?.message ? { errorMessage: entry.error.message } : {}),
    });
  }
  return out;
}

async function readResponseJson(resp: Response): Promise<Record<string, unknown>> {
  try {
    const parsed: unknown = await resp.json();
    return isRecord(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

/** Registers the `flywheel.triage` executor on the unified `@imp/core/state` causal outbox. */
export function registerFlywheelOutboxExecutor(opts: {
  readonly state?: Pick<FlywheelOutboxState, 'sync' | 'registerActionExecutor'> | null;
  readonly client: Pick<ImpClient, 'fetch'>;
  readonly registerActionExecutor?: (
    kind: string,
    fn: OutboxActionExecutor,
    signal?: AbortSignal,
  ) => () => void;
  readonly isOffline?: () => boolean;
  readonly onCommitted?: (entry: OutboxEntry, body: Record<string, unknown>) => void;
  readonly onConflict?: (entry: OutboxEntry, info: FlywheelOutboxConflictInfo) => void;
  readonly signal?: AbortSignal;
}): () => void {
  const reg = opts.registerActionExecutor ?? opts.state?.registerActionExecutor?.bind(opts.state);
  if (!reg) return () => {};

  const executor: OutboxActionExecutor = async (entry, ctx): Promise<TransportCommitResult> => {
    if (opts.isOffline?.()) {
      return {
        ok: false,
        kind: 'network',
        message: 'Offline — deferred until reconnect',
        sent: false,
      };
    }
    const parsed = parseTriagePayload(entry.action?.payload);
    if (!parsed) {
      return {
        ok: false,
        kind: 'validation',
        message: 'Invalid flywheel.triage outbox payload',
        sent: false,
      };
    }
    const baseUrl = `${TRIAGE_BASE_PATH}/${encodeURIComponent(parsed.bindingId)}`;
    const url =
      ctx.storeId && ctx.storeId !== 'default'
        ? `${baseUrl}?store_id=${encodeURIComponent(ctx.storeId)}`
        : baseUrl;
    const reqBody: Record<string, unknown> = {
      action: parsed.action,
      expected_revision: parsed.expectedRevision,
      client_op_id: entry.clientOpId,
      ...(parsed.reason !== undefined ? { reason: parsed.reason } : {}),
      ...(parsed.untilMs !== undefined ? { until_ms: parsed.untilMs } : {}),
    };

    let resp: Response;
    try {
      resp = await opts.client.fetch(url, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(reqBody),
        signal: ctx.signal,
      });
    } catch (err: unknown) {
      return {
        ok: false,
        kind: 'network',
        message: err instanceof Error ? err.message : String(err),
        sent: true,
      };
    }

    const body = await readResponseJson(resp);
    if (ctx.signal.aborted) {
      return { ok: false, kind: 'network', message: 'Request timed out', sent: true };
    }
    if (resp.status === 202) {
      return {
        ok: false,
        kind: 'network',
        message:
          typeof body['error'] === 'string' && body['error'].trim()
            ? body['error'].trim()
            : 'Triage operation is still pending on server',
        sent: true,
      };
    }
    if (resp.ok) {
      opts.onCommitted?.(entry, body);
      const receipt = isRecord(body['receipt']) ? body['receipt'] : null;
      const rawSeq = receipt?.['store_seq'] ?? body['seq'] ?? body['head_seq'];
      const headSeq =
        typeof rawSeq === 'number' && Number.isSafeInteger(rawSeq) ? rawSeq : 0;
      const rawDeduped = body['deduped'] ?? body['deduplicated'];
      const deduped = typeof rawDeduped === 'boolean' ? rawDeduped : undefined;
      return {
        ok: true,
        headSeq,
        clientOpId: entry.clientOpId,
        ...(deduped !== undefined ? { deduped } : {}),
      };
    }

    const message =
      typeof body['error'] === 'string' && body['error'].trim()
        ? body['error'].trim()
        : `Triage HTTP ${resp.status}`;
    const code = typeof body['code'] === 'string' ? body['code'] : undefined;

    if (resp.status === 401) {
      return { ok: false, kind: 'auth_required', ...(code ? { code } : {}), message, sent: true };
    }
    if (code === 'E_OP_UNKNOWN') {
      return { ok: false, kind: 'unknown', code: 'E_OP_UNKNOWN', message, sent: true };
    }
    if (resp.status === 409) {
      if (code === 'E_IDEMPOTENCY_MISMATCH') {
        return { ok: false, kind: 'idempotency', code, message, sent: true };
      }
      const rawRev = body['current_revision'] ?? body['revision_fingerprint'];
      const currentRevision =
        typeof rawRev === 'string' && rawRev.trim() ? rawRev.trim() : null;
      const rawVer = body['server_version'] ?? body['current_version'];
      const serverVersion =
        typeof rawVer === 'number' && Number.isSafeInteger(rawVer) && rawVer >= 0 ? rawVer : 0;
      opts.onConflict?.(entry, {
        bindingId: parsed.bindingId,
        action: parsed.action,
        expectedRevision: parsed.expectedRevision,
        currentRevision,
        message,
        body,
      });
      return {
        ok: false,
        kind: 'precondition',
        code: 'E_CAS_CONFLICT',
        message: encodeConflictReason(message, currentRevision),
        sent: true,
        serverVersion,
      };
    }
    if (resp.status === 403) {
      return { ok: false, kind: 'permission', ...(code ? { code } : {}), message, sent: true };
    }
    if (resp.status === 400 || resp.status === 404 || resp.status === 422) {
      return { ok: false, kind: 'validation', ...(code ? { code } : {}), message, sent: true };
    }
    if (resp.status === 429 || resp.status === 502 || resp.status === 503 || resp.status === 504) {
      return { ok: false, kind: 'network', ...(code ? { code } : {}), message, sent: true };
    }
    return { ok: false, kind: 'backend', ...(code ? { code } : {}), message, sent: true };
  };

  return reg(FLYWHEEL_TRIAGE_OUTBOX_KIND, executor, opts.signal);
}

export const FLYWHEEL_NAV_SLOT_ID = 'flywheel' as const;
export const FLYWHEEL_NAV_ORDER = 35;
export const FLYWHEEL_DASHBOARD_WIDGET = 'flywheel.dashboard' as const;
export const FLYWHEEL_TRIAGE_SYNC_EVENT = 'imp-triage-sync' as const;
const FLYWHEEL_DASHBOARD_PATH: string = ['', 'api', 'flywheel', 'dashboard'].join('/');
const FLYWHEEL_HEALTH_PATH: string = ['', 'api', 'flywheel', 'health'].join('/');
const FLYWHEEL_HEALTH_RUN_PATH: string = ['', 'api', 'flywheel', 'health', 'run'].join('/');
export const FLYWHEEL_HEALTH_FINDINGS_PATH: string = ['', 'api', 'flywheel', 'health', 'findings'].join('/');
export const FLYWHEEL_CONTROL_PATH: string = ['', 'api', 'flywheel', 'control'].join('/');
const FLYWHEEL_TRIAGE_PATH: string = ['', 'api', 'flywheel', 'triage'].join('/');
/** Base REST path for fetching task details and dependency edges for the Task drawer. */
const FLYWHEEL_TASKS_PATH: string = ['', 'api', 'tasks'].join('/');
/** Minimum viewport width in CSS px at which the detail drawer docks inline alongside the canvas. */
const FLYWHEEL_DOCKED_DRAWER_MIN_PX = 1_120;

export const FLYWHEEL_SSE_DEBOUNCE_MS = 400;
export const FLYWHEEL_SSE_MIN_INTERVAL_MS = 1_500;
const FLYWHEEL_HEALTH_SSE_MIN_INTERVAL_MS = 10_000;
const FLYWHEEL_WARMING_RETRY_MS = 500;
export const FLYWHEEL_LOADING_DELAY_MS = 120;

/**
 * Store node tags whose mutations can change Flywheel verdict, `needs_you` badge, triage, health,
 * or train state. Routine `agent:*` / `human:*` heartbeats and chat/note commits never carry these
 * tags, keeping Flywheel refreshes at 0 during heartbeat traffic.
 */
const FLYWHEEL_BADGE_WATCH_TAGS: readonly string[] = Object.freeze([
  'task',
  'flywheel',
  'flywheel_binding',
  'flywheel_health_snapshot',
  'flywheel_executor_snapshot',
]);

/** Store state node IDs tracking dispatch pause/breaker and merge/promote train transitions. */
const FLYWHEEL_BADGE_DISPATCH_STATE_IDS: readonly string[] = Object.freeze([
  'state:agent:lead:swarm.task_dispatch.state',
  'state:agent:lead:swarm.task_dispatch.pause',
  'state:human:owner:swarm.task_dispatch.state',
  'state:human:owner:swarm.task_dispatch.pause',
  'state:swarm.task_dispatch.state',
  'state:swarm.task_dispatch.pause',
  'state:human:owner:flywheel.merge_train.state',
  'state:human:owner:flywheel.promote_train.state',
  'state:agent:lead:flywheel.merge_train.state',
  'state:agent:lead:flywheel.promote_train.state',
  'state:flywheel.merge_train.state',
  'state:flywheel.promote_train.state',
]);

/** Typed `subscribeScopedDelta` filter for Flywheel/task/triage/health/train/dispatch updates. */
const FLYWHEEL_SCOPED_DELTA_FILTER: ScopedDeltaFilter = Object.freeze({
  prefixes: Object.freeze([
    ...FLYWHEEL_BADGE_DISPATCH_STATE_IDS,
    'task:', 'task-', 'flywheel:', 'flywheel_', 'triage:', 'proposal:', 'friction:',
    'state:flywheel.ui_lane.state',
    'state:agent:lead:flywheel.ui_lane.state',
    'state:human:owner:flywheel.ui_lane.state',
  ]),
  excludePrefixes: Object.freeze([
    'agent:', 'human:', 'presence:', 'wm:', 'read_marker:', 'trace:',
    'telemetry:', 'session:', 'heartbeat:', 'quota:', 'usage:', 'blob:', 'lock-',
  ]),
  tags: Object.freeze([
    ...FLYWHEEL_BADGE_WATCH_TAGS,
    'flywheel:', 'flywheel_triage', 'flywheel_state', 'flywheel_task_root',
    'merge_train', 'promote_train', 'triage', 'triage:', 'proposal', 'task_proposal', 'friction',
  ]),
  tables: Object.freeze(['flywheel_triage', 'flywheel_state', 'flywheel_bindings']),
  eventKinds: Object.freeze([
    'flywheel.', 'task.', 'tasks.', 'triage.', 'proposal.',
    'review.shift_left', 'review.defect_recorded', 'review.fast_track_invalidated',
    'trace.flywheel_health', 'trace.flywheel_control', 'trace.flywheel_promote_train',
    'trace.flywheel_landing_blocked', 'trace.flywheel_shift_left_proposed',
    'trace.flywheel_ui_lane', 'trace.flywheel_cleanup', 'trace.flywheel_triage',
  ]),
});

/** Minimal reactive Store surface used to watch Flywheel-relevant state without polling heartbeats. */
export interface FlywheelWatchableState {
  readonly sync?: ReadonlySignal<{
    readonly phase?: string;
    readonly storeId?: string;
    readonly storeEpoch?: number;
    readonly authRequired?: boolean;
    readonly lastSyncedAt?: number | null;
  }>;
  readonly query?: (
    spec: NodeQuerySpec,
    opts: { readonly signal: AbortSignal },
  ) => ReadonlySignal<{ readonly items: readonly unknown[] }>;
  readonly node?: (id: string) => ReadonlySignal<unknown>;
}

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const FLYWHEEL_SNAP_SCOPE_KEY = FLYWHEEL_OFFLINE_SCOPE_KEY;
const FLYWHEEL_SNAP_VERSION = 1;
const MAX_PERSISTED_BUNDLE_ENTRIES = 4;
const FLYWHEEL_WARMING_MAX_RETRY_MS = 2_000;
const FLYWHEEL_WARMING_MAX_ATTEMPTS = 10;
const MAX_CLIENT_CACHE_ENTRIES = 16;
const SIGN_IN_REQUIRED_MSG = 'Sign in required.';

export interface FlywheelUndoHint {
  readonly action: string;
  readonly label: string;
  readonly endpoint: string;
  readonly payload: Readonly<Record<string, unknown>>;
}

export interface FlywheelProofReceipt {
  readonly op_id: string;
  readonly store_seq: number;
  readonly door: string;
  readonly actor: string;
  readonly touched_ids?: readonly string[];
  readonly undo?: FlywheelUndoHint | null;
}

export type FlywheelAuxTone = 'neutral' | 'accent' | 'ok' | 'warn' | 'danger';

export interface FlywheelAuxViewSnapshot {
  readonly state: 'ready';
  readonly title: string;
  readonly badge?: string;
  readonly badgeTone?: FlywheelAuxTone;
  readonly kpi: string;
  readonly kpiTone?: 'ok' | 'warn' | 'danger';
  readonly rows: readonly {
    readonly key: string;
    readonly label: string;
    readonly value?: string;
    readonly badge?: string;
    readonly tone?: FlywheelAuxTone;
  }[];
  readonly meta?: string;
  readonly actionLabel: string;
}

/**
 * Projects live Flywheel dashboard data through `projectFlywheelGlanceSummary` (matching
 * `ui/glance.view.json`). Returns `null` when no snapshot is loaded so the host renders the
 * verified declarative `ui/glance.view.json` `spec_ref` directly.
 */
export function buildFlywheelAuxSnapshot(
  data: FlywheelDashboardData | null,
  opts?: { readonly connection?: FlywheelConnectionState },
): FlywheelAuxViewSnapshot | null {
  if (!data) return null;
  const c = opts?.connection ?? 'live', off = c === 'offline';
  const g = projectFlywheelGlanceSummary(data, { sizeSlot: 'md', locked: false, connection: c });
  const at = (id: string) => g.atoms.find((a) => a.id === id);
  const vt = g.verdictTone, hs = at('health_suites'), ht: FlywheelAuxTone = hs?.tone ?? 'neutral';
  const na = at('needs_you_count'), af = at('auto_fixing_count'), hl = g.health_suites || MISSING_VALUE;
  const cnt = (key: string, label: string, n: number, v: string | undefined, tone: FlywheelAuxTone) =>
    n > 0 ? { key, label, badge: v ?? String(n), tone } : { key, label, value: v ?? '0' };
  return {
    state: 'ready',
    title: 'Flywheel',
    badge: off ? 'Offline' : g.verdict === 'needs_you' ? 'Needs you' : g.verdict === 'swarm_working' ? 'Working' : 'Healthy',
    badgeTone: off ? 'neutral' : vt,
    kpi: g.verdictHeadline || MISSING_VALUE,
    ...(vt === 'ok' || vt === 'warn' || vt === 'danger' ? { kpiTone: vt } : {}),
    rows: [
      cnt('needs_you_count', 'Needs triage', g.needs_you_count, na?.value, na?.tone ?? 'warn'),
      cnt('auto_fixing_count', 'Auto-fixing', g.auto_fixing_count, af?.value, 'accent'),
      { key: 'health_suites', label: 'Suites', ...(ht === 'warn' || ht === 'danger' ? { badge: hl } : { value: hl }), tone: ht },
      { key: 'sources_count', label: 'Sources', value: at('sources_count')?.value ?? String(g.sources_count) },
      { key: 'live_promoted_rev', label: 'Promoted', value: at('live_promoted_rev')?.value || MISSING_VALUE },
    ],
    ...(off ? { meta: 'Cached' } : {}),
    actionLabel: 'Open Flywheel',
  };
}

export interface FlywheelPageRuntimeHook {
  readonly id: 'flywheel';
  readonly indicator?: ReadonlySignal<FlywheelBadgeIndicator | null>;
  readonly auxData?: ReadonlySignal<FlywheelAuxViewSnapshot | null>;
  readonly renderAuxView?: (container: HTMLElement, ctx: { readonly signal: AbortSignal }) => void;
  readonly parseSlashArgs?: (raw: string) => Readonly<Record<string, string>> | null;
}

export interface FlywheelWorkbenchHost {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly state?: FlywheelWatchableState;
  readonly chromeSummary?: ReadonlySignal<ChromeSummarySnapshot | null>;
  readonly view?: ReadonlySignal<string>;
  readonly offlineCache?: FlywheelOfflineCacheLike | null;
  readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string;
  readonly registerPlugin: (contribution: {
    readonly plugin: 'flywheel';
    readonly pageHooks: readonly [FlywheelPageRuntimeHook];
  }) => () => void;
}

/** Parses `/flywheel <arg>` into `{ window }` for `6h|24h|4d|7d`, else `{ scope }` (`specs/workbench.md` §7.3). */
function parseFlywheelSlashArgs(raw: string): Readonly<Record<string, string>> | null {
  const arg = raw.trim();
  if (!arg) return {};
  const lower = arg.toLowerCase();
  if (lower === '6h' || lower === '24h' || lower === '4d' || lower === '7d') {
    return { window: lower };
  }
  if (
    lower === 'sources' ||
    lower === 'health' ||
    lower === 'attention' ||
    lower === 'auto-fixing' ||
    lower === 'pipeline' ||
    lower === 'lanes' ||
    lower === 'items' ||
    lower === 'trends'
  ) {
    return { section: lower };
  }
  if (lower === 'triage') return { section: 'attention' };
  return { scope: arg };
}

export interface FlywheelTriageDispatchResult {
  readonly queued: boolean;
  readonly clientOpId?: string;
}

/** Programmatic action handle for a mounted Flywheel view (rejects with `E_OFFLINE_ONE_WAY`). */
export interface FlywheelActionController {
  control(req: FlywheelControlRequest): Promise<void>;
  triage(req: FlywheelTriageMutation): Promise<FlywheelTriageDispatchResult>;
  triageFinding(req: FlywheelHealthFindingAction): Promise<FlywheelTriageDispatchResult>;
  runHealth(opts?: { suiteId?: string; onlyDue?: boolean; force?: boolean }): Promise<void>;
  previewDagSync(taskIds: readonly string[]): Promise<void>;
  undoQueuedTriage(clientOpId: string): Promise<boolean>;
  resolveTriageConflict(
    entry: FlywheelQueuedTriageEntry,
    choice: 'take-server' | 'apply-latest',
  ): Promise<void>;
  purgeOffline(opts?: { readonly wipeState?: boolean }): Promise<void>;
  resume(): Promise<void>;
  getConnectionState(): FlywheelConnectionState;
}

export interface FlywheelWidgetHost {
  readonly client?: Pick<ImpClient, 'fetch'>;
  readonly signal?: AbortSignal;
  readonly navigate?: (params: Record<string, string>, opts?: { readonly replace?: boolean }) => void;
  readonly state?: unknown;
  readonly offlineCache?: FlywheelOfflineCacheLike | null;
  readonly prefetch?: PrefetchScheduler;
  readonly storage?: IdbStorage | null;
  readonly registerCommand?: (spec: CommandSpec, signal?: AbortSignal) => (() => void) | void;
  readonly keyEngine?: Pick<KeyEngine, 'chordsFor' | 'formatChord'>;
  readonly registerActionExecutor?: (
    kind: string,
    fn: OutboxActionExecutor,
    signal?: AbortSignal,
  ) => () => void;
  readonly platform?: PlatformAdapter;
  readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string | null | undefined;
  readonly loadingDelayMs?: number;
  readonly onController?: (controller: FlywheelActionController) => void;
}

const viewControllers = new WeakMap<object, FlywheelActionController>();

/** Returns the active `FlywheelActionController` for a mounted `<imp-flywheel-view>`, or `null`. */
export function getFlywheelController(view: object): FlywheelActionController | null {
  return viewControllers.get(view) ?? null;
}

let clientOpSeq = 0;

/** Generates a collision-free `client_op_id` for M2.1 idempotent mutations (`specs/flywheel.md` §3.2). */
export function createFlywheelClientOpId(prefix = 'fw'): string {
  const rand =
    typeof globalThis.crypto?.randomUUID === 'function'
      ? globalThis.crypto.randomUUID()
      : `${Date.now().toString(36)}-${(++clientOpSeq).toString(36)}`;
  return `${prefix}-${rand}`;
}

export function normalizeFlywheelWindow(raw: unknown): FlywheelWindowId {
  if (typeof raw !== 'string') return '24h';
  const v = raw.trim().toLowerCase();
  if (v === '6h' || v === '24h' || v === '4d' || v === '7d') return v;
  return '24h';
}

export function normalizeFlywheelSection(raw: unknown, legacyTab?: unknown): FlywheelSectionId {
  if (typeof raw === 'string') {
    const v = raw.trim().toLowerCase();
    if (v === 'attention' || v === 'sources' || v === 'auto-fixing' || v === 'health') return v;
    if (v === 'triage') return 'attention';
  }
  if (typeof legacyTab === 'string') {
    const t = legacyTab.trim().toLowerCase();
    if (t === 'triage') return 'attention';
    if (t === 'sources' || t === 'health' || t === 'auto-fixing') return t;
  }
  return '';
}

const LEGACY_PIPELINE_SECTIONS = new Set(['pipeline', 'lanes', 'items', 'trends']);
const LEGACY_PIPELINE_LANES = new Set(['breaker', 'workers', 'submit', 'promote', 'train']);
const LEGACY_PIPELINE_KPIS = new Set(['queued', 'in_flight', 'approved', 'promoting', 'landed', 'cycle']);
const LEGACY_PIPELINE_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$/;

function parseStageScope(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const v = raw.trim().toLowerCase();
  if (v === 'queued' || v === 'in_flight' || v === 'approved' || v === 'promoting' || v === 'landed') {
    return v;
  }
  if (v === 'submitted') return 'promoting';
  if (v === 'working' || v === 'in_review') return 'in_flight';
  return null;
}

function parseLegacyPipelineFocus(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const clean = raw.trim();
  if (!clean || clean.length > 208 || clean.includes('..')) return null;
  const sep = clean.indexOf(':');
  if (sep <= 0) return null;
  const prefix = clean.slice(0, sep).toLowerCase();
  const id = clean.slice(sep + 1).trim();
  if (!id || !LEGACY_PIPELINE_ID_RE.test(id)) return null;
  const idLc = id.toLowerCase();
  if (prefix === 'lane') return LEGACY_PIPELINE_LANES.has(idLc) ? `lane:${idLc}` : null;
  if (prefix === 'batch') return `batch:${id}`;
  if (prefix === 'kpi') return LEGACY_PIPELINE_KPIS.has(idLc) ? `kpi:${idLc}` : null;
  return null;
}

/**
 * Maps legacy pipeline-only `/?view=flywheel` deep links (`section=pipeline|lanes|items|trends`,
 * `tab=pipeline|...`, `drawer|focus=lane:*|batch:*|kpi:<stage|cycle>`, or stage `scope=`) to
 * canonical `/?view=tasks&tab=pipeline` route params, failing closed on invalid/traversal IDs.
 */
export function resolveFlywheelPipelineRedirect(
  params: Readonly<Record<string, unknown>>,
  legacyDrawer?: string,
): Record<string, string> | null {
  const view = trimStr(params['view']);
  if (view && view !== 'flywheel') return null;
  const rawSec = trimStr(params['section']).toLowerCase();
  const rawTab = trimStr(params['tab']).toLowerCase();
  const isPipeSec = LEGACY_PIPELINE_SECTIONS.has(rawSec);
  const isPipeTab = LEGACY_PIPELINE_SECTIONS.has(rawTab);
  const rawFocus = trimStr(params['focus']);
  const rawDrawer = trimStr(params['drawer']) || trimStr(legacyDrawer);
  const pipeFocus = parseLegacyPipelineFocus(rawFocus) ?? parseLegacyPipelineFocus(rawDrawer);
  const stage = parseStageScope(params['scope']);
  if (!isPipeSec && !isPipeTab && !pipeFocus && !stage) return null;
  const out: Record<string, string> = { view: 'tasks', tab: 'pipeline' };
  const rawWin = trimStr(params['window']).toLowerCase();
  if (rawWin === '6h' || rawWin === '24h' || rawWin === '4d' || rawWin === '7d') {
    out['window'] = rawWin;
  }
  const sec = isPipeSec ? rawSec : isPipeTab ? rawTab : '';
  if (sec === 'items' || sec === 'trends') out['section'] = sec;
  if (stage) out['stage'] = stage;
  if (pipeFocus) {
    out['focus'] = pipeFocus;
  } else if (rawFocus) {
    const parsed = parseFlywheelDrawerTarget(rawFocus);
    if (parsed?.kind === 'task') out['task'] = parsed.id;
  }
  return out;
}

export function buildFlywheelDashboardUrl(
  windowId: FlywheelWindowId,
  executor: string,
  source: string,
  tzOffsetMin?: number,
): string {
  const qs = new URLSearchParams();
  qs.set('window', windowId);
  const ex = normalizeFlywheelFacet(executor);
  const src = normalizeFlywheelFacet(source);
  if (ex !== 'all') qs.set('executor', ex);
  if (src !== 'all') qs.set('source', src);
  if (
    typeof tzOffsetMin === 'number' &&
    Number.isFinite(tzOffsetMin) &&
    tzOffsetMin >= -840 &&
    tzOffsetMin <= 840
  ) {
    qs.set('tz_offset_min', String(Math.trunc(tzOffsetMin)));
  }
  return `${FLYWHEEL_DASHBOARD_PATH}?${qs.toString()}`;
}

function buildFlywheelHealthUrl(detailFull = false): string {
  return detailFull ? `${FLYWHEEL_HEALTH_PATH}?detail=full` : FLYWHEEL_HEALTH_PATH;
}

function buildFlywheelHealthSnapKey(detailFull = false): string {
  return detailFull ? FLYWHEEL_HEALTH_FULL_SNAP_KEY : FLYWHEEL_HEALTH_SNAP_KEY;
}

export function buildFlywheelTriageUrl(bindingId: string): string {
  return `${FLYWHEEL_TRIAGE_PATH}/${encodeURIComponent(bindingId)}`;
}

/** Builds the encoded `/api/tasks/{id}` endpoint URL for lazy Task drawer hydration. */
function buildFlywheelTaskDetailUrl(taskId: string): string {
  return `${FLYWHEEL_TASKS_PATH}/${encodeURIComponent(taskId)}`;
}

const FW_PREFETCH_SYMBOL = Symbol.for('imp.prefetch.v1');
const FW_PF_SKIP_SEL = [
  '[data-suite-action="run"]',
  '[data-inactive-action]',
  '[data-triage-action="accept"]',
  '[data-triage-action="defer"]',
  '[data-triage-action="reject"]',
  '[data-triage-action="reopen"]',
  '[data-finding-action="accept"]',
  '[data-finding-action="defer"]',
  '[data-finding-action="reject"]',
  '[data-finding-action="reopen"]',
  '[data-finding-action^="unbound-"]',
  '[data-finding-action="sync-dag"]',
  '[data-finding-action="open-diff"]',
  '[data-health-action="run-due"]',
  '[data-health-action="run-all"]',
  '[data-health-action="dismiss-error"]',
].join(',');
const FW_PF_SEL = [
  '[data-suite-tab]',
  '[data-health-filter]',
  '[data-health-action="load-full"]',
  '[data-triage-action="open-suite"]',
  '[data-finding-action="inspect-triage"]',
  '[data-finding-action="view-task"]',
  '[data-finding-action="inspect-task-ref"]',
  '[data-fw-nav]',
].join(',');

/** Resolved speculative prefetch target inside `<imp-flywheel-view>`. */
export interface FlywheelPrefetchTarget {
  readonly kind: 'health' | 'triage' | 'task';
  readonly url: string;
  readonly domain: 'flywheel' | 'tasks';
}

/** Resolves a hovered/focused Flywheel element to its speculative GET target, ignoring mutating buttons. */
export function resolveFlywheelPrefetchTarget(
  target: EventTarget | null,
  root?: Pick<Node, 'contains'> | null,
): FlywheelPrefetchTarget | null {
  const node = target as { closest?: (s: string) => HTMLElement | null } | null;
  if (!node || typeof node.closest !== 'function') return null;
  if (node.closest(FW_PF_SKIP_SEL)) return null;
  const el = node.closest(FW_PF_SEL);
  if (!el || (root && !root.contains(el))) return null;
  const ds = el.dataset;
  const fa = ds['findingAction'];
  if (fa === 'inspect-triage') return { kind: 'triage', url: `${FLYWHEEL_TRIAGE_PATH}?status=all`, domain: 'flywheel' };
  if (fa === 'view-task' || fa === 'inspect-task-ref') {
    const tid = ds['taskId']?.trim();
    return tid ? { kind: 'task', url: buildFlywheelTaskDetailUrl(tid), domain: 'tasks' } : null;
  }
  if (ds['suiteTab'] !== undefined || ds['healthFilter'] !== undefined || ds['healthAction'] === 'load-full' || ds['triageAction'] === 'open-suite') {
    return { kind: 'health', url: buildFlywheelHealthUrl(true), domain: 'flywheel' };
  }
  const dt = parseFlywheelDrawerTarget(ds['fwNav']);
  if (!dt) return null;
  if (dt.kind === 'suite') return { kind: 'health', url: buildFlywheelHealthUrl(true), domain: 'flywheel' };
  if (dt.kind === 'triage') return { kind: 'triage', url: `${FLYWHEEL_TRIAGE_PATH}?status=all`, domain: 'flywheel' };
  if (dt.kind === 'task') return { kind: 'task', url: buildFlywheelTaskDetailUrl(dt.id), domain: 'tasks' };
  return null;
}

function isExternalTriageRecord(rec: Record<string, unknown>): boolean {
  return (
    rec['external_executor'] === true ||
    isFlywheelExternalExecutor(
      typeof rec['executor_name'] === 'string' ? rec['executor_name'] : null,
    ) ||
    isFlywheelExternalExecutor(typeof rec['executor_id'] === 'string' ? rec['executor_id'] : null)
  );
}

const ONE_WAY_GATE = { cancelLabel: 'Cancel', reversibility: 'one-way', requireTrusted: true, guardMs: CONFIRM_GUARD_MS } as const;
const sampleList = (xs: readonly string[]): string => `${xs.slice(0, 4).join(', ')}${xs.length > 4 ? ` (+${xs.length - 4} more)` : ''}`;
const pluralIdx = (n: number): string => (n === 1 ? '' : 's');
const asStr = (v: unknown): string | null => (typeof v === 'string' ? v : null);
const asNum = (v: unknown): number | null => (typeof v === 'number' ? v : null);
const asRec = (v: unknown): Record<string, unknown> | null => (v && typeof v === 'object' ? (v as Record<string, unknown>) : null);
const asArr = <T>(v: unknown): T[] => (Array.isArray(v) ? (v as T[]) : []);
const asStrArr = (v: unknown): string[] => asArr<unknown>(v).filter((x): x is string => typeof x === 'string');
const errText = (e: unknown): string => (e instanceof Error ? e.message : String(e));
const triageRows = (b: Record<string, unknown>): unknown[] => (Array.isArray(b['items']) ? b['items'] : asArr(b['bindings']));

/** Returns modal `<imp-confirm-gate>` config for `one-way` control mutations (`specs/flywheel.md` §3.1). */
export function describeFlywheelControlConfirm(
  req: FlywheelControlRequest,
  dash?: FlywheelDashboardData | null,
  dagPreview?: FlywheelDagPreview | null,
): Omit<ConfirmGateOptions, 'host' | 'signal'> | null {
  if (req.action === 'reset_breaker') {
    const cb = dash?.lane_health?.circuit_breaker ?? null;
    const d: string[] = [];
    if (cb?.label) d.push(cb.label);
    const parked = cb?.parked_count ?? cb?.parked_items?.length ?? 0;
    if (parked > 0) d.push(`${parked} parked task${pluralIdx(parked)}`);
    if (typeof cb?.stopped_count === 'number' && cb.stopped_count > 0) d.push(`${cb.stopped_count} stopped`);
    const ids = (cb?.parked_items ?? []).slice(0, 4).map((p) => p.task_id).join(', ');
    if (ids) d.push(`affecting ${ids}`);
    return {
      ...ONE_WAY_GATE, tone: 'danger', title: 'Reset circuit breaker?', confirmLabel: 'Reset breaker',
      description: `${d.length ? `Current state (${d.join(' · ')}). ` : ''}Clears the open circuit breaker and consecutive failure counter so dispatch immediately resumes launching workers.`,
    };
  }
  if (req.action === 'unpark_all' && (req.task_ids?.length ?? 0) > FLYWHEEL_UNPARK_ALL_CONFIRM_THRESHOLD) {
    const ids = req.task_ids ?? [];
    return {
      ...ONE_WAY_GATE, tone: 'warn', title: `Unpark all ${ids.length} tasks?`, confirmLabel: `Unpark ${ids.length} tasks`,
      description: `Re-queues ${ids.length} parked tasks for dispatch in one batch: ${sampleList(ids)}. You can re-park via Undo while items remain queued.`,
    };
  }
  if (req.action === 'kick_train' && typeof req.override_culprit_rev === 'number') {
    const rev = req.override_culprit_rev, reason = (req.reason ?? '').trim();
    return {
      ...ONE_WAY_GATE, tone: 'danger', title: `Override promote block at @${rev}?`, confirmLabel: `Override @${rev}`,
      description: `Forces a promote attempt past quarantined culprit @${rev}${reason ? ` (reason: “${reason}”)` : ''}. Canary verification still runs before cutover.`,
    };
  }
  if (req.action === 'sync_dag_edges' && req.dry_run === false) {
    const targets = req.task_ids ?? [], ready = dagPreview && !dagPreview.loading ? dagPreview : null;
    const edges = ready?.proposedEdges ?? [], autoIds = ready?.autoUnblockTaskIds ?? [];
    const edgeSummary = edges.length ? ` Adds ${edges.length} typed depends_on edge${pluralIdx(edges.length)}: ${sampleList(edges.map((e) => `${e.src} → ${e.dst}`))}.` : '';
    const unblockSummary = autoIds.length ? ` Immediately auto-unblocks: ${sampleList(autoIds)}.` : '';
    const cycleNote = ready ? (ready.cycleEdges.length ? ` Skips ${ready.cycleEdges.length} cycle edge${pluralIdx(ready.cycleEdges.length)}.` : ' Cycle check: clean.') : '';
    return {
      ...ONE_WAY_GATE, tone: 'warn', confirmLabel: 'Apply DAG edges',
      title: targets.length === 1 ? `Apply typed DAG edges for ${targets[0]}?` : `Apply typed DAG edges (${targets.length} tasks)?`,
      description: `Writes typed depends_on edges for ${targets.join(', ') || 'selected task'}, clears redundant prose task-ID parked reasons, and rechecks coordination axioms.${edgeSummary}${cycleNote}${unblockSummary}`,
    };
  }
  return null;
}

/** Returns modal `<imp-confirm-gate>` config for irreversible external triage accept/dismiss. */
export function describeFlywheelTriageConfirm(
  req: FlywheelTriageMutation,
  detail?: FlywheelTriageDetail | null,
  data?: FlywheelDashboardData | null,
): Omit<ConfirmGateOptions, 'host' | 'signal'> | null {
  if (req.action !== 'accept' && req.action !== 'reject') return null;
  const same = detail?.bindingId === req.bindingId ? detail : null;
  const exec = (req.executor ?? same?.executorName ?? '').trim();
  if (!same?.externalExecutor && !isFlywheelExternalExecutorInData(exec, data)) return null;
  const subj = detail?.title ?? req.bindingId;
  if (req.action === 'reject') {
    const reason = req.reason ? ` (${req.reason.replace(/_/g, ' ')})` : '';
    return {
      ...ONE_WAY_GATE, tone: 'warn', confirmLabel: 'Dismiss finding',
      title: exec ? `Dismiss external finding on ${exec}?` : 'Dismiss external finding?',
      description: `Dismisses ${subj}${reason} linked to ${exec || 'external source'}. External PR/issue side effects cannot be automatically undone.`,
    };
  }
  return {
    ...ONE_WAY_GATE, tone: 'warn', confirmLabel: 'Accept & dispatch',
    title: exec ? `Accept & dispatch to ${exec}?` : 'Accept & dispatch externally?',
    description: `Dispatches ${subj} to external executor ${exec || 'adapter'}. External side effects cannot be automatically undone.`,
  };
}

function sanitizeSafeHttpsUrl(raw: unknown): string | null {
  if (typeof raw !== 'string') return null;
  const s = raw.trim();
  if (!s.startsWith('https://') || /[\s\u0000-\u001f]/.test(s)) return null;
  try {
    const u = new URL(s);
    return u.protocol === 'https:' && !u.username && !u.password ? u.toString() : null;
  } catch {
    return null;
  }
}

function isTerminalTaskStatus(status: string): boolean {
  const s = status.trim().toLowerCase();
  return s === 'done' || s === 'cancelled' || s === 'canceled' || s === 'archived';
}

function parseTaskEdges(raw: unknown): readonly FlywheelTaskEdgeEntry[] {
  if (!Array.isArray(raw)) return [];
  const out: FlywheelTaskEdgeEntry[] = [];
  for (const item of raw) {
    if (typeof item === 'string' && item.trim()) {
      const id = item.trim();
      out.push({ id, title: id, status: 'unknown', terminal: false });
      continue;
    }
    if (!item || typeof item !== 'object') continue;
    const rec = item as Record<string, unknown>;
    const id = typeof rec['id'] === 'string' ? rec['id'].trim() : '';
    if (!id) continue;
    const status = typeof rec['status'] === 'string' ? rec['status'] : 'unknown';
    out.push({
      id,
      title: typeof rec['title'] === 'string' && rec['title'].trim() ? rec['title'] : id,
      status,
      terminal: rec['state'] === 'done' || isTerminalTaskStatus(status),
    });
  }
  return out;
}

/** Projects a `GET /api/tasks/{id}` JSON response into a safe {@link FlywheelTaskDetail}. */
export function projectFlywheelTaskDetail(taskId: string, body: Record<string, unknown>): FlywheelTaskDetail {
  const t = asRec(body['task']) ?? {}, bl = asRec(t['blocker']), rd = asRec(body['readiness']);
  const dependsOn = parseTaskEdges(body['prerequisites'] ?? body['depends_on']), unblocks = parseTaskEdges(body['unblocks']);
  const title = asStr(t['title']), description = asStr(t['description']), parkedReason = asStr(t['parked_reason']);
  const blockerSummary = asStr(bl?.['summary']);
  const reviews = asArr<unknown>(body['review_history']);
  let latestVerdict: string | null = null;
  for (let i = reviews.length - 1; i >= 0 && latestVerdict === null; i--) latestVerdict = asStr(asRec(reviews[i])?.['verdict']);
  const timeline: Array<{ readonly ts_ms: number; readonly label: string }> = [];
  for (const ev of asArr<unknown>(body['timeline']).slice(-12)) {
    const r = asRec(ev);
    const label = asStr(r?.['summary']) ?? asStr(r?.['label']) ?? asStr(r?.['kind']) ?? '';
    if (r && label) timeline.push({ ts_ms: asNum(r['ts_ms']) ?? asNum(r['at_ms']) ?? asNum(r['timestamp_ms']) ?? 0, label });
  }
  const rc = t['change_ref'] ?? t['submitted_change'] ?? t['pending_change'];
  return {
    taskId, loading: false, error: null, title, description, parkedReason, blockerSummary,
    status: asStr(t['status']), priority: asNum(t['priority']), owner: asStr(t['owner']) ?? asStr(t['assignee']),
    blockerCategory: asStr(bl?.['category']), waitingOnViewer: t['waiting_on_viewer'] === true,
    ready: typeof rd?.['ready'] === 'boolean' ? rd['ready'] : null,
    unblocksCount: asNum(rd?.['unblocks_count']) ?? unblocks.length,
    dependsOn, unblocks, reviewCount: reviews.length, latestVerdict, threadId: asStr(body['thread_id']), timeline,
    proseMissingDeps: computeProseMissingDeps(taskId, [title, description, parkedReason, blockerSummary ?? asStr(bl?.['reason'])], dependsOn.map((e) => e.id)),
    changeRef: typeof rc === 'string' && rc ? rc : typeof rc === 'number' ? `@${rc}` : null,
  };
}

/** Projects a binding entry from `GET /api/flywheel/triage` into a safe {@link FlywheelTriageDetail}. */
export function projectFlywheelTriageDetail(bindingId: string, rec: Record<string, unknown>): FlywheelTriageDetail {
  const rs = rec['triage_status'], execId = trimStr(rec['execution_id']);
  const triageStatus = rs === 'pending' || rs === 'accepted' || rs === 'deferred' || rs === 'rejected' || rs === 'auto_resolved' ? rs : null;
  return {
    bindingId, loading: false, error: null, triageStatus,
    title: asStr(rec['title']), body: asStr(rec['body']) ?? asStr(rec['body_preview']),
    sourceName: asStr(rec['source_label']) ?? asStr(rec['source_name']),
    itemKind: asStr(rec['kind_label']) ?? asStr(rec['item_kind']),
    author: asStr(rec['author']), url: sanitizeSafeHttpsUrl(rec['url']),
    labels: asStrArr(rec['labels']), fileScopes: asStrArr(rec['file_scopes']),
    priority: asNum(rec['priority']), revisionFingerprint: trimStr(rec['revision_fingerprint']) || null,
    decisionReason: asStr(rec['reason']), deferredUntilMs: asNum(rec['defer_until_ms']) ?? asNum(rec['deferred_until_ms']),
    executorName: trimStr(rec['executor_name']) || null, externalExecutor: isExternalTriageRecord(rec),
    taskId: asStr(rec['task_id']) ?? (execId.startsWith('task-') ? execId : null),
    suiteId: asStr(asRec(rec['context'])?.['suite_id']) ?? asStr(rec['suite_id']),
    updatedAtMs: asNum(rec['updated_at_ms']),
  };
}

function localTzOffsetMin(): number {
  return -new Date().getTimezoneOffset();
}

export function isAllowedUndoEndpoint(endpoint: string): boolean {
  if (endpoint === FLYWHEEL_CONTROL_PATH || endpoint === FLYWHEEL_HEALTH_FINDINGS_PATH) {
    return true;
  }
  if (!endpoint.startsWith(`${FLYWHEEL_TRIAGE_PATH}/`)) return false;
  const rest = endpoint.slice(FLYWHEEL_TRIAGE_PATH.length + 1);
  if (rest.length === 0 || /[/?#]/.test(rest) || rest === '.' || rest === '..') return false;
  try {
    const dec = decodeURIComponent(rest);
    return dec.length > 0 && dec !== '.' && dec !== '..' && !/[/?#]/.test(dec);
  } catch {
    return false;
  }
}

export interface CoalescedSchedulerOptions {
  readonly debounceMs: number;
  readonly minIntervalMs: number;
  readonly now?: () => number;
  readonly setTimer?: (fn: () => void, ms: number) => unknown;
  readonly clearTimer?: (handle: unknown) => void;
}

export interface CoalescedScheduler {
  trigger(): void;
  markRan(atMs?: number): void;
  cancel(): void;
}

export function createCoalescedScheduler(
  run: () => void,
  opts: CoalescedSchedulerOptions,
): CoalescedScheduler {
  const now = opts.now ?? (() => Date.now());
  const setT = opts.setTimer ?? ((fn, ms) => globalThis.setTimeout(fn, ms));
  const clearT =
    opts.clearTimer ?? ((h) => globalThis.clearTimeout(h as ReturnType<typeof setTimeout>));
  let timer: unknown = null;
  let dueAt = 0;
  let lastRunAt = -Infinity;

  const arm = (delayMs: number): void => {
    const wait = Math.max(0, delayMs);
    const target = now() + wait;
    if (timer !== null && Math.abs(target - dueAt) < 8) return;
    if (timer !== null) clearT(timer);
    dueAt = target;
    timer = setT(() => {
      timer = null;
      dueAt = 0;
      lastRunAt = now();
      run();
    }, wait);
  };

  return {
    trigger(): void {
      const since = now() - lastRunAt;
      const throttle = since >= opts.minIntervalMs ? 0 : opts.minIntervalMs - since;
      arm(Math.max(opts.debounceMs, throttle));
    },
    markRan(atMs?: number): void {
      lastRunAt = atMs ?? now();
    },
    cancel(): void {
      if (timer !== null) {
        clearT(timer);
        timer = null;
        dueAt = 0;
      }
    },
  };
}

interface EtagEntry<T> {
  readonly etag: string | null;
  readonly fetchedAtMs: number;
  readonly data: T;
  persistedInOc?: boolean;
}

interface FlywheelCacheScope {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly viewer: string;
  readonly key: string;
}

interface ClientCache {
  scopeKey: string;
  readonly dashboard: Map<string, EtagEntry<FlywheelDashboardData>>;
  health: EtagEntry<FlywheelHealthData> | null;
  healthFull: EtagEntry<FlywheelHealthData> | null;
  triage: EtagEntry<readonly Record<string, unknown>[]> | null;
  readonly resolved: Map<string, EtagEntry<readonly FlywheelResolvedTriageItem[]>>;
}

interface ParsedGetResult {
  readonly status: number;
  readonly ok: boolean;
  readonly etag: string | null;
  readonly sentEtag: string | null;
  readonly body: unknown;
  readonly fallback: EtagEntry<unknown> | null;
}

interface InFlightGet {
  readonly scopeKey: string;
  readonly ac: AbortController;
  readonly promise: Promise<ParsedGetResult>;
  onPromote?: (() => void) | undefined;
  waiters: number;
}

let clientCaches = new WeakMap<object, ClientCache>();
const clientInFlight = new WeakMap<object, Map<string, InFlightGet>>();


function isSafeMapKey(k: string): boolean {
  return k.length > 0 && k !== '__proto__' && k !== 'constructor' && k !== 'prototype';
}

function trimStr(v: unknown): string {
  return typeof v === 'string' ? v.trim() : '';
}

function getFlywheelOfflineCache(
  explicit: FlywheelOfflineCacheLike | null | undefined,
): FlywheelOfflineCacheLike | null {
  if (explicit === null) return null;
  const raw = explicit !== undefined
    ? explicit
    : (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  if (!isRecord(raw)) return null;
  if (typeof raw['getPage'] !== 'function' || typeof raw['putPage'] !== 'function') return null;
  return raw as unknown as FlywheelOfflineCacheLike;
}

function resolveFlywheelScope(
  client: Pick<ImpClient, 'fetch'> | undefined,
  oc: FlywheelOfflineCacheLike | null,
  syncStatus: unknown,
  hostStoreId?: () => string,
  viewer = '',
): FlywheelCacheScope {
  const part = oc?.partition;
  const clientInst = client ? trimStr((client as Record<string, unknown>)['instanceId']) : '';
  const instanceId = trimStr(part?.instanceId) || clientInst || 'default';
  const principalHash = trimStr(part?.principalHash);
  const syncStoreId = isRecord(syncStatus) ? trimStr(syncStatus['storeId']) : '';
  const storeId = syncStoreId || trimStr(hostStoreId?.()) || trimStr(part?.storeId) || 'default';
  const cleanViewer = viewer.trim();
  const principalKey = principalHash || cleanViewer;
  return {
    instanceId,
    principalHash,
    storeId,
    viewer: cleanViewer,
    key: `${instanceId}\0${principalKey}\0${storeId}`,
  };
}

function ocMatchesScope(oc: FlywheelOfflineCacheLike, scope: FlywheelCacheScope): boolean {
  const part = oc.partition;
  if (!part) return true;
  return (
    part.instanceId.trim() === scope.instanceId &&
    part.principalHash.trim() === scope.principalHash &&
    part.storeId.trim() === scope.storeId
  );
}

function buildPeekOpts(
  oc: FlywheelOfflineCacheLike,
  scope: FlywheelCacheScope,
): FlywheelPeekPageOptions {
  if (oc.partition) {
    return {
      instanceId: scope.instanceId,
      principalHash: scope.principalHash,
      storeId: scope.storeId,
      allowStale: true,
    };
  }
  return { storeId: scope.storeId, allowStale: true };
}

function envelopeMatchesScope(raw: Record<string, unknown>, scope: FlywheelCacheScope): boolean {
  if (raw['v'] !== FLYWHEEL_SNAP_VERSION) return false;
  if (raw['storeId'] !== undefined && trimStr(raw['storeId']) !== scope.storeId) return false;
  if (raw['instanceId'] !== undefined && trimStr(raw['instanceId']) !== scope.instanceId) return false;
  if (
    raw['principalHash'] !== undefined &&
    trimStr(raw['principalHash']) !== scope.principalHash
  ) {
    return false;
  }
  const envViewer = trimStr(raw['viewer']);
  if (scope.principalHash) {
    if (envViewer && scope.viewer && envViewer !== scope.viewer) return false;
  } else if (envViewer !== scope.viewer) {
    return false;
  }
  return true;
}

function isDashboardPayload(v: unknown): v is FlywheelDashboardData {
  return (
    isRecord(v) &&
    typeof v['window'] === 'string' &&
    isRecord(v['summary']) &&
    Array.isArray(v['items']) &&
    Array.isArray(v['executors']) &&
    Array.isArray(v['sources'])
  );
}

function isHealthPayload(v: unknown): v is FlywheelHealthData {
  return isRecord(v) && Array.isArray(v['suites']);
}

function isResolvedPayload(v: unknown): v is readonly FlywheelResolvedTriageItem[] {
  return Array.isArray(v) && v.every((it) => isRecord(it) && typeof it['binding_id'] === 'string');
}

function isTriageListPayload(v: unknown): v is readonly Record<string, unknown>[] {
  return Array.isArray(v) && v.every((it) => isRecord(it));
}

const finNum = (v: unknown, fb: number): number => (typeof v === 'number' && Number.isFinite(v) ? v : fb);
const pagePayload = (page: FlywheelCachedPage<unknown> | null, scope: FlywheelCacheScope): Record<string, unknown> | null =>
  page && isRecord(page.payload) && envelopeMatchesScope(page.payload, scope) ? page.payload : null;
const putSnap = (oc: FlywheelOfflineCacheLike, key: string, payload: JsonValue, asOfSeq: number): Promise<boolean> =>
  oc.putPage({ key, scopeKey: FLYWHEEL_SNAP_SCOPE_KEY, kind: 'snap', payload, ...(asOfSeq > 0 ? { asOfSeq } : {}) }).catch(() => false);

function decodeEntry<T>(raw: unknown, fb: number, guard: (v: unknown) => v is T): EtagEntry<T> | null {
  if (!isRecord(raw) || !guard(raw['data'])) return null;
  return { etag: asStr(raw['etag']) || null, fetchedAtMs: finNum(raw['fetchedAtMs'], fb), data: raw['data'], persistedInOc: true };
}

function decodeBundleMap<T>(page: FlywheelCachedPage<unknown> | null, scope: FlywheelCacheScope, guard: (v: unknown) => v is T): Map<string, EtagEntry<T>> | null {
  const entries = pagePayload(page, scope)?.['entries'];
  if (!isRecord(entries)) return null;
  const fb = finNum(page!.fetchedAt, Date.now()), out = new Map<string, EtagEntry<T>>();
  for (const k of Object.keys(entries)) {
    const dec = isSafeMapKey(k) ? decodeEntry(entries[k], fb, guard) : null;
    if (dec) out.set(k, dec);
  }
  return out;
}

function decodeSinglePage<T>(page: FlywheelCachedPage<unknown> | null, scope: FlywheelCacheScope, guard: (v: unknown) => v is T): EtagEntry<T> | null {
  const p = pagePayload(page, scope);
  return p ? decodeEntry(p, finNum(page!.fetchedAt, Date.now()), guard) : null;
}

function peekPageSafe(
  oc: FlywheelOfflineCacheLike | null,
  key: string,
  scope: FlywheelCacheScope,
): { readonly supported: boolean; readonly page: FlywheelCachedPage<unknown> | null } {
  if (!oc || typeof oc.peekPage !== 'function') return { supported: false, page: null };
  if (!ocMatchesScope(oc, scope)) return { supported: true, page: null };
  try {
    return { supported: true, page: oc.peekPage<unknown>(key, buildPeekOpts(oc, scope)) };
  } catch {
    return { supported: true, page: null };
  }
}

function scopeEnvelopeFields(scope: FlywheelCacheScope): Record<string, unknown> {
  return {
    v: FLYWHEEL_SNAP_VERSION,
    instanceId: scope.instanceId,
    principalHash: scope.principalHash,
    storeId: scope.storeId,
    ...(scope.viewer ? { viewer: scope.viewer } : {}),
  };
}

function serializeBundle<T>(
  scope: FlywheelCacheScope,
  entries: Iterable<readonly [string, EtagEntry<T>]>,
): JsonValue {
  const obj: Record<string, unknown> = Object.create(null) as Record<string, unknown>;
  for (const [k, e] of entries) {
    if (!isSafeMapKey(k)) continue;
    obj[k] = { etag: e.etag, fetchedAtMs: e.fetchedAtMs, data: e.data };
  }
  return { ...scopeEnvelopeFields(scope), entries: obj } as unknown as JsonValue;
}

function persistBundleEntry<T>(
  oc: FlywheelOfflineCacheLike | null,
  snapKey: string,
  entryKey: string,
  entry: EtagEntry<T>,
  local: Map<string, EtagEntry<T>>,
  scope: FlywheelCacheScope,
  guard: (v: unknown) => v is T,
  asOfSeq: number,
  isStillValid: () => boolean,
): void {
  if (!oc || !ocMatchesScope(oc, scope) || !isSafeMapKey(entryKey) || !isStillValid()) return;
  const peeked = peekPageSafe(oc, snapKey, scope);
  const merged = decodeBundleMap(peeked.page, scope, guard) ?? new Map<string, EtagEntry<T>>();
  for (const [k, v] of local) {
    if (
      !v.persistedInOc &&
      k !== entryKey &&
      guard(v.data) &&
      (!isRecord(v.data) || v.data['warming'] !== true)
    ) {
      putBounded(merged, k, v, MAX_PERSISTED_BUNDLE_ENTRIES);
    }
  }
  putBounded(merged, entryKey, entry, MAX_PERSISTED_BUNDLE_ENTRIES);
  const write = (payload: JsonValue): Promise<boolean> => putSnap(oc, snapKey, payload, asOfSeq);
  void write(serializeBundle(scope, merged)).then(async (ok) => {
    if (!ok && merged.size > 1 && isStillValid() && ocMatchesScope(oc, scope)) {
      ok = await write(serializeBundle(scope, [[entryKey, entry]]));
    }
    if (ok && isStillValid()) entry.persistedInOc = true;
  });
}

function persistSingleEntry<T>(
  oc: FlywheelOfflineCacheLike | null,
  snapKey: string,
  entry: EtagEntry<T>,
  scope: FlywheelCacheScope,
  asOfSeq: number,
  isStillValid: () => boolean,
): void {
  if (!oc || !ocMatchesScope(oc, scope) || !isStillValid()) return;
  const payload = {
    ...scopeEnvelopeFields(scope),
    etag: entry.etag,
    fetchedAtMs: entry.fetchedAtMs,
    data: entry.data,
  } as unknown as JsonValue;
  void putSnap(oc, snapKey, payload, asOfSeq).then((ok) => {
    if (ok && isStillValid()) entry.persistedInOc = true;
  });
}

function readCached<T>(
  oc: FlywheelOfflineCacheLike | null,
  snapKey: string,
  localHit: EtagEntry<T> | null,
  setLocal: (next: EtagEntry<T> | null) => void,
  scope: FlywheelCacheScope,
  decode: (page: FlywheelCachedPage<unknown> | null) => EtagEntry<T> | null,
): EtagEntry<T> | null {
  const peeked = peekPageSafe(oc, snapKey, scope);
  if (peeked.supported && peeked.page === null && localHit?.persistedInOc) {
    // Host L1 dropped or wiped this page (sign-out, 401, store reset, or eviction); never resurrect.
    setLocal(null);
    return null;
  }
  const ocHit = decode(peeked.page);
  if (localHit && (!ocHit || localHit.fetchedAtMs >= ocHit.fetchedAtMs)) return localHit;
  if (ocHit) setLocal(ocHit);
  return ocHit;
}

const readBundleCached = <T>(
  oc: FlywheelOfflineCacheLike | null, snapKey: string, entryKey: string,
  local: Map<string, EtagEntry<T>>, scope: FlywheelCacheScope, guard: (v: unknown) => v is T,
): EtagEntry<T> | null =>
  readCached(oc, snapKey, local.get(entryKey) ?? null, (n) => { if (n) putBounded(local, entryKey, n); else local.delete(entryKey); },
    scope, (p) => decodeBundleMap(p, scope, guard)?.get(entryKey) ?? null);

const readSingleCached = <T>(
  oc: FlywheelOfflineCacheLike | null, snapKey: string, localHit: EtagEntry<T> | null,
  setLocal: (next: EtagEntry<T> | null) => void, scope: FlywheelCacheScope, guard: (v: unknown) => v is T,
): EtagEntry<T> | null =>
  readCached(oc, snapKey, localHit, setLocal, scope, (p) => decodeSinglePage(p, scope, guard));

function clearClientSnapshots(cache: ClientCache): void {
  cache.dashboard.clear();
  cache.health = null;
  cache.healthFull = null;
  cache.triage = null;
  cache.resolved.clear();
}

/** Clears in-memory Flywheel ETag/snapshot mirrors for one client (or all clients if omitted). */
export function clearFlywheelClientCache(client?: Pick<ImpClient, 'fetch'>): void {
  if (client) {
    wipeClientCache(client, true);
  } else {
    clientCaches = new WeakMap<object, ClientCache>();
  }
  clearSharedBadge();
}

function wipeClientCache(
  client: Pick<ImpClient, 'fetch'> | undefined,
  abortInFlight = false,
  keepScopeKey?: string,
): void {
  if (!client) return;
  const c = clientCaches.get(client);
  if (c && (keepScopeKey === undefined || c.scopeKey !== keepScopeKey)) {
    clearClientSnapshots(c);
    clientCaches.delete(client);
  }
  if (abortInFlight) {
    const map = clientInFlight.get(client);
    if (map) {
      const toAbort: InFlightGet[] = [];
      for (const [k, entry] of [...map.entries()]) {
        if (keepScopeKey !== undefined && entry.scopeKey === keepScopeKey) continue;
        map.delete(k);
        toAbort.push(entry);
      }
      if (map.size === 0) clientInFlight.delete(client);
      for (const entry of toAbort) entry.ac.abort();
    }
  }
}

function getClientCache(client: Pick<ImpClient, 'fetch'>, scopeKey: string): ClientCache {
  let c = clientCaches.get(client);
  if (!c) {
    c = {
      scopeKey,
      dashboard: new Map(),
      health: null,
      healthFull: null,
      triage: null,
      resolved: new Map(),
    };
    clientCaches.set(client, c);
  } else if (c.scopeKey !== scopeKey) {
    clearClientSnapshots(c);
    c.scopeKey = scopeKey;
  }
  return c;
}

function putBounded<T>(
  map: Map<string, T>,
  key: string,
  val: T,
  limit = MAX_CLIENT_CACHE_ENTRIES,
): void {
  if (map.has(key)) map.delete(key);
  map.set(key, val);
  while (map.size > limit) {
    const oldest = map.keys().next().value;
    if (oldest === undefined) break;
    map.delete(oldest);
  }
}

function readEtag(resp: Response): string | null {
  try {
    return resp.headers?.get?.('etag') ?? null;
  } catch {
    return null;
  }
}

function makeAbortError(): Error {
  if (typeof DOMException === 'function') return new DOMException('Aborted', 'AbortError');
  const err = new Error('Aborted');
  err.name = 'AbortError';
  return err;
}

function singleFlightGet(
  client: Pick<ImpClient, 'fetch'>,
  scopeKey: string,
  url: string,
  sig: AbortSignal,
  opts: {
    readonly etag?: string | null;
    readonly fallback?: EtagEntry<unknown> | null;
    readonly bypassInFlight?: boolean;
    readonly safeJson?: boolean;
    readonly fetch?: (path: string, init?: RequestInit) => Promise<Response>;
    readonly onPromote?: () => void;
  } = {},
): Promise<ParsedGetResult> {
  if (sig.aborted) return Promise.reject(makeAbortError());
  let map = clientInFlight.get(client);
  if (!map) {
    map = new Map();
    clientInFlight.set(client, map);
  }
  const flightKey = `${scopeKey}\0${url}`;
  let entry = opts.bypassInFlight ? undefined : map.get(flightKey);
  if (opts.bypassInFlight) map.delete(flightKey);

  if (!entry) {
    const ac = new AbortController();
    const sentEtag = opts.etag && opts.fallback ? opts.etag : null;
    const fallback = sentEtag ? (opts.fallback ?? null) : null;
    const doFetch = opts.fetch;
    const promise = (async (): Promise<ParsedGetResult> => {
      const init: RequestInit = {
        signal: ac.signal,
        cache: doFetch ? 'no-cache' : 'no-store',
        ...(sentEtag ? { headers: { 'If-None-Match': sentEtag } } : {}),
      };
      const resp = await (doFetch ? doFetch(url, init) : client.fetch(url, init));
      const etag = readEtag(resp);
      if (resp.status === 304) {
        return { status: 304, ok: false, etag: etag ?? sentEtag, sentEtag, body: null, fallback };
      }
      if (!resp.ok || opts.safeJson) {
        const body = await readJsonSafe(resp);
        return { status: resp.status, ok: resp.ok, etag, sentEtag, body, fallback: null };
      }
      const body = (await resp.json()) as unknown;
      return { status: resp.status, ok: true, etag, sentEtag, body, fallback: null };
    })();
    const created: InFlightGet = { scopeKey, ac, promise, onPromote: doFetch ? opts.onPromote : undefined, waiters: 0 };
    map.set(flightKey, created);
    const drop = (): void => {
      if (map.get(flightKey) === created) map.delete(flightKey);
      if (map.size === 0 && clientInFlight.get(client) === map) clientInFlight.delete(client);
    };
    promise.then(drop, drop);
    entry = created;
  }

  const active = entry;
  active.waiters += 1;
  if (!opts.fetch && active.onPromote) { const fn = active.onPromote; active.onPromote = undefined; fn(); }
  return new Promise<ParsedGetResult>((resolve, reject) => {
    let settled = false;
    const release = (): void => {
      if (settled) return;
      settled = true;
      sig.removeEventListener('abort', onAbort);
      active.waiters = Math.max(0, active.waiters - 1);
    };
    const onAbort = (): void => {
      release();
      if (active.waiters === 0) {
        if (map.get(flightKey) === active) map.delete(flightKey);
        if (map.size === 0 && clientInFlight.get(client) === map) clientInFlight.delete(client);
        active.ac.abort();
      }
      reject(makeAbortError());
    };
    sig.addEventListener('abort', onAbort, { once: true });
    active.promise.then(
      (res) => {
        if (settled) return;
        release();
        resolve(res);
      },
      (err: unknown) => {
        if (settled) return;
        release();
        reject(err);
      },
    );
  });
}

async function readJsonSafe(resp: Response): Promise<Record<string, unknown>> {
  try {
    const parsed = (await resp.json()) as unknown;
    return parsed && typeof parsed === 'object' ? (parsed as Record<string, unknown>) : {};
  } catch {
    return {};
  }
}

function isAbortError(err: unknown): boolean {
  return (
    (err instanceof DOMException && err.name === 'AbortError') ||
    (err instanceof Error && err.name === 'AbortError')
  );
}

export const FLYWHEEL_DASHBOARD_MANIFEST: WidgetManifest = Object.freeze({
  schemaVersion: 1,
  kind: FLYWHEEL_DASHBOARD_WIDGET,
  title: 'Flywheel',
  description: 'Project health suites, stack-layered intake sources and executors, triaging, and auto-fixing.',
  icon: 'pinwheel',
  mode: 'module',
  slot: 'view',
  capabilities: Object.freeze({
    capabilities: Object.freeze([
      'ui.read',
      'ui.navigate',
      'state.read',
      'state.read:tasks',
      'state.read:flywheel',
      'state.write:tasks',
      'state.write:flywheel',
      'plugin.action:flywheel',
    ] as const),
    reads: Object.freeze(['tasks', 'flywheel'] as const),
    writes: Object.freeze(['tasks', 'flywheel'] as const),
  }),
});

let sharedUnfilteredViewCount = 0;
const sharedBadgeIndicator = signal<FlywheelBadgeIndicator | null>(null);
const sharedBadgeDataSig = signal<FlywheelDashboardData | null>(null);
let sharedBadgeBase: FlywheelDashboardData | null = null;
let sharedChromeNeedsYou: number | null = null;
let sharedChromeSeq = 0;
let sharedExtTriageGen = 0;
const sharedExtHidden = new Map<string, OptimisticTriageEntry>();
const sharedExtResolvedAtSeq = new Map<string, number>();

function sameBadge(a: FlywheelBadgeIndicator | null, b: FlywheelBadgeIndicator | null): boolean {
  if (a === b) return true;
  if (!a || !b) return false;
  return (
    a.tone === b.tone &&
    a.count === b.count &&
    a.cap === b.cap &&
    a.tooltip === b.tooltip &&
    a.ariaLabel === b.ariaLabel
  );
}

/** Builds a strict `needs_you` nav badge directly from `chrome_summary.extras.flywheel_needs_you`. */
function computeFlywheelChromeSummaryBadge(
  needsYouCount: number,
): FlywheelBadgeIndicator | null {
  if (!Number.isSafeInteger(needsYouCount) || needsYouCount <= 0) return null;
  const noun = needsYouCount === 1 ? 'item needs you' : 'items need you';
  return {
    tone: 'warn',
    count: needsYouCount,
    cap: 99,
    tooltip: `Flywheel: ${needsYouCount} ${noun}`,
    ariaLabel: `Flywheel — ${needsYouCount} ${noun}`,
  };
}

function readChromeSummaryNeedsYou(
  summary: ChromeSummarySnapshot | null | undefined,
): number | null {
  const raw = summary?.extras?.['flywheel_needs_you'];
  return typeof raw === 'number' && Number.isSafeInteger(raw) && raw >= 0 ? raw : null;
}

function updateSharedBadgeFromChromeCount(rawCount: number): void {
  const effective = Math.max(0, rawCount - sharedExtHidden.size);
  if (sharedBadgeBase) {
    const rich = computeFlywheelBadgeIndicator(
      sharedExtHidden.size ? projectOptimisticTriage(sharedBadgeBase, sharedExtHidden) : sharedBadgeBase,
    );
    if ((rich?.count ?? 0) === effective) {
      if (!sameBadge(sharedBadgeIndicator.peek(), rich)) sharedBadgeIndicator.value = rich;
      return;
    }
    if (sharedUnfilteredViewCount > 0) return;
    sharedBadgeBase = null;
    if (sharedBadgeDataSig.peek() !== null) sharedBadgeDataSig.value = null;
  }
  const next = computeFlywheelChromeSummaryBadge(effective);
  if (!sameBadge(sharedBadgeIndicator.peek(), next)) {
    sharedBadgeIndicator.value = next;
  }
}

function updateSharedBadgeFromData(data: FlywheelDashboardData, startedExtGen?: number): void {
  if (startedExtGen !== undefined) {
    pruneSettled(sharedExtHidden, startedExtGen);
    for (const id of sharedExtResolvedAtSeq.keys()) {
      if (!sharedExtHidden.has(id)) sharedExtResolvedAtSeq.delete(id);
    }
  }
  sharedBadgeBase = data;
  const projected = sharedExtHidden.size ? projectOptimisticTriage(data, sharedExtHidden) : data;
  sharedBadgeDataSig.value = projected;
  const next = computeFlywheelBadgeIndicator(projected);
  if (!sameBadge(sharedBadgeIndicator.peek(), next)) {
    sharedBadgeIndicator.value = next;
  }
}

function parseTriageSync(ev: Event, storeId: string): { kind: string; id: string; action: OptimisticTriageAction } | null {
  const d = (ev as CustomEvent<Record<string, unknown>>).detail;
  if (!isRecord(d) || d['source'] === 'flywheel' || typeof d['id'] !== 'string' || !d['id']) return null;
  const st = typeof d['storeId'] === 'string' && d['storeId'].trim() ? d['storeId'].trim() : 'default';
  if (st !== (storeId || 'default')) return null;
  const a = d['action'];
  const action: OptimisticTriageAction = a === 'defer' || a === 'reject' ? a : 'accept';
  return typeof d['kind'] === 'string' ? { kind: d['kind'], id: d['id'], action } : null;
}

type OptimisticTriageAction = 'accept' | 'defer' | 'reject';

interface OptimisticTriageEntry {
  readonly action: OptimisticTriageAction;
  readonly pending: boolean;
  readonly gen: number;
  readonly token: number;
}

const OPTIMISTIC_TRIAGE_CAP = 128;

function setBoundedEntry<T extends { readonly pending: boolean }>(
  map: Map<string, T>,
  key: string,
  entry: T,
): void {
  map.delete(key);
  map.set(key, entry);
  if (map.size <= OPTIMISTIC_TRIAGE_CAP) return;
  for (const [k, v] of map.entries()) {
    if (!v.pending) {
      map.delete(k);
      return;
    }
  }
  const oldest = map.keys().next().value;
  if (oldest !== undefined) map.delete(oldest);
}
const setBoundedTriageHide = setBoundedEntry<OptimisticTriageEntry>;

function pruneSettled<T extends { readonly pending: boolean; readonly gen: number }>(
  map: Map<string, T>,
  startedGen: number,
): void {
  for (const [k, v] of [...map.entries()]) {
    if (!v.pending && v.gen <= startedGen) map.delete(k);
  }
}

interface OptimisticControlEntry {
  readonly req: FlywheelControlRequest;
  readonly pending: boolean;
  readonly gen: number;
  readonly token: number;
}

interface OptimisticFindingEntry {
  readonly action: FlywheelTriageMutation['action'];
  readonly untilMs?: number;
  readonly reason?: string;
  readonly pending: boolean;
  readonly gen: number;
  readonly token: number;
}

interface OptimisticHealthRunEntry {
  readonly pending: boolean;
  readonly gen: number;
  readonly token: number;
  readonly healthGen?: number;
  readonly clearedRunAtMs?: number;
  readonly expiresAtMs?: number;
  readonly dashSeen?: boolean;
  readonly healthSeen?: boolean;
}

// Covers the server dashboard SWR full-resync window (60s) without ever holding a cleared entry indefinitely.
const OPTIMISTIC_HEALTH_CLEAR_TTL_MS = 90_000;

function isHealthAlertStatus(status: unknown, displayStatus?: unknown, gate?: unknown): boolean {
  const st = trimStr(status).toLowerCase();
  if (st === 'error' || st === 'run_error' || st === 'timeout') return true;
  const ds = trimStr(displayStatus).toLowerCase();
  if (ds === 'run_error' || ds === 'blocking_fail') return true;
  return trimStr(gate).toLowerCase() === 'blocking' && (st === 'fail' || st === 'failed');
}

function isStaleSuiteAlert(data: FlywheelDashboardData, sid: string, clearedRunAtMs: number): boolean {
  const alert = data.attention_items?.find((it) => it.primary_action === 'run_health_suite' && it.suite_id === sid);
  if (!alert || !Number.isFinite(data.now_ms) || !Number.isFinite(alert.age_ms)) return false;
  return data.now_ms - alert.age_ms < clearedRunAtMs;
}

function clearsKickTrain(it: FlywheelAttentionItem, submit: boolean, promoteOverride: boolean): boolean {
  return (it.subject === 'lane:submit' && it.severity === 'action_needed' && submit)
    || (it.subject === 'lane:promote' && promoteOverride);
}

const decCount = (raw: number | undefined, d: number): number =>
  Math.max(0, (typeof raw === 'number' && Number.isFinite(raw) ? Math.floor(raw) : 0) - d);

const TRIAGE_STATUS = { accept: 'accepted', defer: 'deferred', reject: 'rejected', reopen: 'pending' } as const;

function adjustTriageCounts(tc: Partial<FlywheelTriageCounts>, rm: number, c: Record<OptimisticTriageAction, number>): Partial<FlywheelTriageCounts> {
  const o = { ...tc };
  if (typeof o.pending === 'number') o.pending = decCount(o.pending, rm);
  if (typeof o.fixing === 'number') o.fixing = Math.max(0, o.fixing) + c.accept;
  if (typeof o.snoozed === 'number') o.snoozed = Math.max(0, o.snoozed) + c.defer;
  if (typeof o.dismissed === 'number') o.dismissed = Math.max(0, o.dismissed) + c.reject;
  return o;
}

function projectOptimisticTriage(
  data: FlywheelDashboardData,
  hidden: ReadonlyMap<string, OptimisticTriageEntry>,
  controls?: ReadonlyMap<string, OptimisticControlEntry>,
  healthRuns?: ReadonlyMap<string, OptimisticHealthRunEntry>,
): FlywheelDashboardData {
  const hc = Boolean(controls?.size), hh = Boolean(healthRuns?.size);
  if (!hidden.size && !hc && !hh) return data;
  const unp = new Set<string>(), lp: { submit?: boolean; promote?: boolean } = {};
  let all = false, rst = false, ks = false, kp = false, dp: boolean | undefined;
  if (controls) for (const { req: r } of controls.values()) {
    const a = r.action;
    if (a === 'unpark_task' && r.task_id) unp.add(r.task_id);
    else if (a === 'unpark_all') { if (r.task_ids?.length) r.task_ids.forEach((id) => unp.add(id)); else all = true; }
    else if (a === 'pause_dispatch' || a === 'resume_dispatch') dp = a === 'pause_dispatch';
    else if (a === 'reset_breaker') { rst = true; dp = false; }
    else if ((a === 'pause_train' || a === 'resume_train') && (r.lane === 'submit' || r.lane === 'promote')) lp[r.lane] = a === 'pause_train';
    else if (a === 'kick_train') {
      if (r.lane === 'submit' || r.lane === 'both') ks = true;
      if ((r.lane === 'promote' || r.lane === 'both') && typeof r.override_culprit_rev === 'number') kp = true;
    }
  }
  const kept: FlywheelAttentionItem[] = [], byKind = new Map<FlywheelAttentionKind, number>();
  const tc: Record<OptimisticTriageAction, number> = { accept: 0, defer: 0, reject: 0 };
  let rm = 0, rt = 0, rb = 0, ra = 0;
  for (const it of data.attention_items ?? []) {
    const pa = it.primary_action;
    const e = pa === 'accept_triage' && it.binding_id ? hidden.get(it.binding_id) : undefined;
    const dc = !e && hc && (
      (pa === 'unpark_task' && (all || (!!it.task_id && unp.has(it.task_id)))) ||
      (pa === 'resume_dispatch' && dp === false) ||
      (pa === 'reset_breaker' && rst) ||
      (pa === 'kick_train' && clearsKickTrain(it, ks, kp))
    );
    const dh = !e && !dc && hh && pa === 'run_health_suite' && !!it.suite_id && healthRuns?.has(it.suite_id) === true;
    if (!e && !dc && !dh) { kept.push(it); continue; }
    rm++;
    if (it.severity === 'blocking') rb++; else ra++;
    if (e) { rt++; tc[e.action]++; }
    byKind.set(it.kind, (byKind.get(it.kind) ?? 0) + 1);
  }
  let lh = data.lane_health;
  if (lh && hc) {
    const sl = lh.submit_lane && lp.submit !== undefined ? { ...lh.submit_lane, paused: lp.submit } : lh.submit_lane;
    const pl = lh.promote_lane && lp.promote !== undefined ? { ...lh.promote_lane, paused: lp.promote } : lh.promote_lane;
    let cb = lh.circuit_breaker;
    if (cb && (dp !== undefined || rst || all || unp.size)) {
      const pi = cb.parked_items && (all || unp.size) ? cb.parked_items.filter((p) => !all && !unp.has(p.task_id)) : cb.parked_items;
      const pc = all ? 0 : pi && cb.parked_items ? decCount(cb.parked_count, cb.parked_items.length - pi.length) : unp.size ? decCount(cb.parked_count, unp.size) : cb.parked_count;
      const trip = !rst && cb.circuit_open === true && cb.state !== 'paused';
      const state = rst ? 'closed' : dp === true ? (trip ? 'paused_breaker_open' : 'paused') : dp === false ? (trip ? 'open' : 'closed') : cb.state;
      const closed = rst || (dp === false && !trip);
      cb = {
        ...cb, state, parked_count: pc, ...(pi !== undefined ? { parked_items: pi } : {}),
        ...(dp === false ? { external_pause_active: false } : {}),
        ...(closed ? { circuit_open: false, label: 'Closed (OK)' } : dp === true ? { label: 'Dispatch paused' } : {}),
      };
    }
    if (sl !== lh.submit_lane || pl !== lh.promote_lane || cb !== lh.circuit_breaker) {
      lh = { ...lh, ...(sl ? { submit_lane: sl } : {}), ...(pl ? { promote_lane: pl } : {}), ...(cb ? { circuit_breaker: cb } : {}) };
    }
  }
  const lhPatch = lh !== data.lane_health && lh ? { lane_health: lh } : {};
  if (!rm) return lh === data.lane_health ? data : { ...data, ...lhPatch };
  const s = data.summary;
  const dec = <K extends string>(k: K, v: number | undefined, d: number) => (v !== undefined ? { [k]: decCount(v, d) } : {});
  const summary: FlywheelDashboardSummary = {
    ...s, ...dec('needs_you_count', s.needs_you_count, rm), ...dec('blocking_count', s.blocking_count, rb),
    ...dec('action_needed_count', s.action_needed_count, ra), ...(rt ? dec('pending_triage_count', s.pending_triage_count, rt) : {}),
    ...(rt && s.triage_counts ? { triage_counts: adjustTriageCounts(s.triage_counts, rt, tc) } : {}),
  };
  const base: FlywheelDashboardData = {
    ...data, attention_items: kept, ...lhPatch, ...dec('attention_items_total', data.attention_items_total, rm),
    ...(rt && data.triage_counts ? { triage_counts: adjustTriageCounts(data.triage_counts, rt, tc) } : {}), summary,
  };
  const v = data.verdict;
  if (!v) return base;
  const counts = { needs_you_count: decCount(v.needs_you_count, rm), blocking_count: decCount(v.blocking_count, rb), action_needed_count: decCount(v.action_needed_count, ra) };
  const dv = resolveFlywheelVerdict({ ...base, verdict: null, summary: { ...summary, ...counts, auto_fixing_count: v.auto_fixing_count } });
  const bk = v.by_kind ? { ...v.by_kind } : undefined;
  if (bk) for (const [k, d] of byKind) if (typeof bk[k] === 'number') bk[k] = decCount(bk[k], d);
  return { ...base, verdict: { ...v, state: dv.state, severity: dv.severity, headline: dv.headline, ...counts, ...(bk ? { by_kind: bk } : {}) } };
}

function projectOptimisticHealth(
  data: FlywheelHealthData,
  findings: ReadonlyMap<string, OptimisticFindingEntry>,
  controls: ReadonlyMap<string, OptimisticControlEntry>,
): FlywheelHealthData {
  const arch = new Set<string>();
  for (const { req } of controls.values()) if (req.action === 'archive_retired_suite' && req.suite_id && !req.restore) arch.add(req.suite_id);
  if (!findings.size && !arch.size) return data;
  let ch = false;
  const suites = data.suites.filter((s) => !arch.has(s.suite_id) || ((ch = true), false)).map((s) => {
    if (!findings.size || !s.open_violations.length) return s;
    let sc = false;
    const vs = s.open_violations.map((v) => {
      const ov = findings.get(`${s.suite_id}\0${v.fingerprint}`);
      if (!ov) return v;
      sc = true;
      return {
        ...v,
        resolution: {
          binding_id: v.resolution?.binding_id ?? v.binding_id ?? '', triage_status: TRIAGE_STATUS[ov.action],
          ...(ov.untilMs !== undefined ? { deferred_until_ms: ov.untilMs } : {}),
          ...(ov.reason !== undefined ? { reason: ov.reason } : {}),
        },
      };
    });
    return sc ? ((ch = true), { ...s, open_violations: vs }) : s;
  });
  return ch ? { ...data, suites } : data;
}

function shortFlywheelToastLabel(raw: string | null | undefined, max = 64): string {
  const clean = (raw ?? '').replace(/\s+/g, ' ').trim();
  return clean.length > max ? `${clean.slice(0, max - 1)}\u2026` : clean;
}

type LoadReason = 'init' | 'user' | 'sse' | 'warming' | 'resume';

const FLYWHEEL_RESUME_DEBOUNCE_MS = 25;
const FLYWHEEL_RESUME_MIN_INTERVAL_MS = 250;

interface OutboxListener {
  onCommitted(entry: OutboxEntry, body: Record<string, unknown>): void;
  onConflict(entry: OutboxEntry, info: FlywheelOutboxConflictInfo): void;
}

function readSyncPhase(status: unknown): string {
  if (!isRecord(status)) return '';
  if (typeof status['phase'] === 'string') return status['phase'];
  return typeof status['state'] === 'string' ? status['state'] : '';
}

function isSyncAuthRequired(status: unknown): boolean {
  if (!isRecord(status)) return false;
  const phase = readSyncPhase(status);
  return status['authRequired'] === true || phase === 'paused_auth' || phase === 'auth_required';
}

function readErrorMessage(body: unknown, fallback: string): string {
  return isRecord(body) && typeof body['error'] === 'string' ? body['error'] : fallback;
}

function clearSharedBadge(): void {
  sharedBadgeBase = null;
  sharedChromeNeedsYou = null;
  sharedChromeSeq = 0;
  if (sharedBadgeDataSig.peek() !== null) sharedBadgeDataSig.value = null;
  sharedExtHidden.clear();
  sharedExtResolvedAtSeq.clear();
  sharedExtTriageGen += 1;
  if (sharedBadgeIndicator.peek() !== null) sharedBadgeIndicator.value = null;
}

function clearViewSnapshot(view: ImpFlywheelView): void {
  const maybe = view as Partial<Pick<ImpFlywheelView, 'clearSnapshot'>>;
  if (typeof maybe.clearSnapshot === 'function') maybe.clearSnapshot();
}

export function registerWidgets(registry: WidgetRegistry, host?: FlywheelWidgetHost): void {
  defineFlywheelView();
  defineFlywheelGlance();
  if (host?.signal && host.client) {
    const boundClient = host.client;
    const onHostAbort = (): void => {
      wipeClientCache(boundClient, true);
      clearSharedBadge();
    };
    if (host.signal.aborted) onHostAbort();
    else host.signal.addEventListener('abort', onHostAbort, { once: true });
  }

  const sharedConflictRevisions = new Map<string, string>();
  const outboxListeners = new Set<OutboxListener>();
  const offlineProbes = new Set<() => boolean>();
  const isAnyViewOffline = (): boolean => {
    for (const probe of offlineProbes) {
      if (probe()) return true;
    }
    return false;
  };
  const hostOutboxState = asFlywheelOutboxState(host?.state);
  const canRegisterAtHost = Boolean(
    host?.client && (host.registerActionExecutor || hostOutboxState?.registerActionExecutor),
  );
  const dispatchCommitted = (entry: OutboxEntry, body: Record<string, unknown>): void => {
    sharedConflictRevisions.delete(entry.clientOpId);
    for (const l of [...outboxListeners]) l.onCommitted(entry, body);
  };
  const dispatchConflict = (entry: OutboxEntry, info: FlywheelOutboxConflictInfo): void => {
    if (info.currentRevision) {
      sharedConflictRevisions.set(entry.clientOpId, info.currentRevision);
    }
    for (const l of [...outboxListeners]) l.onConflict(entry, info);
  };
  if (canRegisterAtHost && host?.client) {
    registerFlywheelOutboxExecutor({
      state: hostOutboxState,
      client: host.client,
      ...(host.registerActionExecutor
        ? { registerActionExecutor: host.registerActionExecutor }
        : {}),
      isOffline: isAnyViewOffline,
      onCommitted: dispatchCommitted,
      onConflict: dispatchConflict,
      ...(host.signal ? { signal: host.signal } : {}),
    });
  }

  registry.register(FLYWHEEL_DASHBOARD_MANIFEST, {
    trust: 'first-party',
    replace: true,
    ...(host?.signal ? { signal: host.signal } : {}),
    factory(root: HTMLElement, ctx: WidgetContext): void {
      defineFlywheelView();
      defineFlywheelGlance();
      const doc = root.ownerDocument;
      const win = doc.defaultView;
      const client = host?.client;
      const loadingDelayMs =
        typeof host?.loadingDelayMs === 'number' &&
        Number.isFinite(host.loadingDelayMs) &&
        host.loadingDelayMs >= 0
          ? Math.round(host.loadingDelayMs)
          : FLYWHEEL_LOADING_DELAY_MS;
      const view = doc.createElement(IMP_FLYWHEEL_VIEW_TAG) as ImpFlywheelView;

      const parseExecutor = (p: Record<string, unknown>): string =>
        normalizeFlywheelFacet(p['executor']);
      const parseSource = (p: Record<string, unknown>): string => {
        const rawSrc = typeof p['source'] === 'string' ? p['source'].trim() : '';
        if (rawSrc) return normalizeFlywheelFacet(rawSrc);
        if (parseStageScope(p['scope']) !== null) return 'all';
        return normalizeFlywheelFacet(p['scope']);
      };
      const ownedIdbCache =
        host?.offlineCache === undefined && host?.storage
          ? createFlywheelIdbSnapshotCache(host.storage, { signal: ctx.signal })
          : null;
      const getOc = (): FlywheelOfflineCacheLike | null =>
        host?.offlineCache === null
          ? null
          : (getFlywheelOfflineCache(host?.offlineCache) ?? ownedIdbCache);
      const outboxState: FlywheelOutboxState | null =
        hostOutboxState ?? asFlywheelOutboxState(ctx.state);
      const canQueueOfflineTriage = outboxState !== null;
      const networkOnlineSig = signal<boolean>(
        typeof win?.navigator?.onLine === 'boolean' ? win.navigator.onLine : true,
      );
      const connSig = computed<FlywheelConnectionState>(() =>
        resolveFlywheelConnectionState(ctx.state.sync?.value, networkOnlineSig.value),
      );
      const isOfflineNow = (): boolean => connSig.peek() === 'offline';
      const isMutationsOffline = (): boolean => connSig.peek() !== 'live';
      const readLastSyncedAt = (): number | null => {
        const s = ctx.state.sync?.peek();
        const raw = s?.phase === 'offline' ? s.lastSyncedAt : null;
        return typeof raw === 'number' && Number.isFinite(raw) ? raw : null;
      };
      const conflictRevisionTick = signal(0);
      const currentSeq = (): number => ctx.chromeSummary?.peek()?.seq ?? 0;

      const initParams = ctx.params.peek();
      let lastParamSelfId = trimStr(initParams['selfId']);
      const currentViewer = (): string =>
        lastParamSelfId || trimStr(host?.getViewerUserName?.());
      let windowId: FlywheelWindowId = normalizeFlywheelWindow(initParams['window']);
      let executor = parseExecutor(initParams);
      let source = parseSource(initParams);
      let section: FlywheelSectionId = normalizeFlywheelSection(initParams['section'], initParams['tab']);
      const readLegacyDrawerParam = (p: Readonly<Record<string, unknown>>): string => {
        const fromParam = trimStr(p['drawer']);
        if (fromParam) return fromParam;
        if (typeof p['view'] === 'string' && p['view'] !== 'flywheel') return '';
        const search = win?.location?.search;
        return typeof search === 'string' && search ? (new URLSearchParams(search).get('drawer') ?? '').trim() : '';
      };
      const clearLegacyDrawerUrl = (): void => {
        const loc = win?.location;
        if (!loc || typeof loc.search !== 'string' || !loc.search || typeof win?.history?.replaceState !== 'function') return;
        const qs = new URLSearchParams(loc.search);
        if (!qs.has('drawer')) return;
        qs.delete('drawer');
        const q = qs.toString();
        win.history.replaceState(win.history.state ?? null, '', `${loc.pathname}${q ? `?${q}` : ''}${loc.hash ?? ''}`);
      };
      const rawInitFocus = trimStr(initParams['focus']);
      const rawInitDrawer = readLegacyDrawerParam(initParams);
      const initRedirect = resolveFlywheelPipelineRedirect(initParams, rawInitDrawer);
      let activeDrawer: FlywheelDrawerTarget | null =
        initRedirect && isTasksViewAvailable(doc) && host?.navigate
          ? null
          : parseFlywheelDrawerTarget(rawInitFocus || rawInitDrawer);
      let focusParam = activeDrawer ? '' : rawInitFocus;
      let lastRedirectSig = '';
      let activeTriageDetail: FlywheelTriageDetail | null = null;
      const computeDrawerDocked = (): boolean =>
        typeof win?.innerWidth === 'number' && win.innerWidth > 0
          ? win.innerWidth >= FLYWHEEL_DOCKED_DRAWER_MIN_PX
          : true;
      const computeMobileLayout = (): boolean =>
        typeof win?.innerWidth === 'number' && win.innerWidth > 0
          ? win.innerWidth < FLYWHEEL_MOBILE_BREAKPOINT_PX
          : false;
      let drawerDocked = computeDrawerDocked();
      let mobileLayout = computeMobileLayout();
      let viewActive = typeof initParams['view'] !== 'string' || initParams['view'] === 'flywheel';
      let needsReloadOnActivate = false;

      let activeViewer = currentViewer();
      const initSync = ctx.state.sync?.peek();
      let activeScope = resolveFlywheelScope(
        client,
        getOc(),
        initSync,
        host?.getStoreId,
        activeViewer,
      );
      let scopeEpoch = 0;
      let lastAuthRequired = isSyncAuthRequired(initSync);
      let lastConn: FlywheelConnectionState = connSig.peek();
      let lastOffline = lastConn !== 'live';
      let seenStoreEpoch = initSync?.storeEpoch ?? 0;
      let lastOfflineSyncedAt: number | null = readLastSyncedAt();

      let hasData = false;
      let hasHealth = false;
      let dashInFlight = false;
      let healthInFlight = false;
      let healthLoaded = false;
      let healthWantFull = activeDrawer?.kind === 'suite';
      let lastHealthFetchMs = -Infinity;
      let deferredWhileHidden = false;
      let sseScheduled = false;
      let resolvedOpen = false;
      let confirmOpen = false;
      let dashAc: AbortController | null = null;
      let healthAc: AbortController | null = null;
      let resolvedAc: AbortController | null = null;
      let taskDetailAc: AbortController | null = null;
      let triageDetailAc: AbortController | null = null;
      let dagPreviewAc: AbortController | null = null;
      let dashReqSeq = 0;
      let healthReqSeq = 0;
      let resolvedReqSeq = 0;
      let taskDetailReqSeq = 0;
      let triageDetailReqSeq = 0;
      let dagPreviewReqSeq = 0;
      let warmingTimer: ReturnType<typeof setTimeout> | null = null;
      let warmingAttempts = 0;
      let dashLoadingTimer: ReturnType<typeof setTimeout> | null = null;
      let healthLoadingTimer: ReturnType<typeof setTimeout> | null = null;
      const mutationsInFlight = new Map<string, number>();
      const activeHealthRuns = new Map<string, number>();
      let mutationTokenSeq = 0;
      let triageMutationGen = 0;
      let healthMutationGen = 0;
      const hiddenTriage = new Map<string, OptimisticTriageEntry>();
      const pendingControls = new Map<string, OptimisticControlEntry>();
      const pendingFindings = new Map<string, OptimisticFindingEntry>();
      const pendingHealthRuns = new Map<string, OptimisticHealthRunEntry>();
      const fwToasts = createWorkingToasts(doc, ctx.signal);
      const latestKey = (map: ReadonlyMap<string, number>): string | null => {
        let last: string | null = null;
        for (const k of map.keys()) last = k;
        return last;
      };
      const latestBusyKey = (): string | null => latestKey(mutationsInFlight);
      const dismissAllWorkingToasts = fwToasts.clear;

      const isHidden = (): boolean =>
        doc.visibilityState === 'hidden'
        || (typeof root.closest === 'function' && Boolean(root.closest('[hidden],[data-pane-inactive="true"]')));
      const getCache = (): ClientCache | null =>
        client ? getClientCache(client, activeScope.key) : null;
      if (lastAuthRequired) {
        wipeClientCache(client, true);
        clearSharedBadge();
      }

      let countedUnfiltered = false;
      const syncUnfilteredCount = (): void => {
        const want = !ctx.signal.aborted && executor === 'all' && source === 'all';
        if (want !== countedUnfiltered) {
          countedUnfiltered = want;
          sharedUnfilteredViewCount += want ? 1 : -1;
        }
      };
      syncUnfilteredCount();

      const scrollToFocusIfReady = (): void => {
        if (!focusParam) return;
        const target = view.resolveFocusElement(focusParam);
        if (target) {
          target.scrollIntoView?.({ block: 'nearest' });
          focusParam = '';
        }
      };

      let pendingPatch: FlywheelViewStatePatch | null = null;
      let baseDashboardData: FlywheelDashboardData | null = null;
      let lastDashboardData: FlywheelDashboardData | null = null;
      let baseHealthData: FlywheelHealthData | null = null;
      let lastDagPreview: FlywheelDagPreview | null = null;
      const pruneControls = (gen: number, arch: boolean): void => {
        for (const [k, v] of [...pendingControls]) {
          if (!v.pending && (v.req.action === 'archive_retired_suite') === arch && v.gen <= gen) pendingControls.delete(k);
        }
      };
      const reconcileHealthRunsOnDash = (raw: FlywheelDashboardData, startedGen: number): void => {
        if (!pendingHealthRuns.size) return;
        const now = Date.now();
        for (const [sid, e] of [...pendingHealthRuns]) {
          if (e.pending || e.gen > startedGen) continue;
          const hasAlert = raw.attention_items?.some((it) => it.primary_action === 'run_health_suite' && it.suite_id === sid) === true;
          if (e.healthGen === undefined || !hasAlert || (e.expiresAtMs !== undefined && now >= e.expiresAtMs)) {
            pendingHealthRuns.delete(sid);
          } else if (e.healthSeen) {
            if (e.clearedRunAtMs === undefined || !isStaleSuiteAlert(raw, sid, e.clearedRunAtMs)) pendingHealthRuns.delete(sid);
          } else if (!e.dashSeen) {
            pendingHealthRuns.set(sid, { ...e, dashSeen: true });
          }
        }
      };
      const reconcileHealthRunsOnHealth = (raw: FlywheelHealthData | null, startedGen: number): void => {
        if (!pendingHealthRuns.size) return;
        const now = Date.now();
        let changed = false;
        for (const [sid, e] of [...pendingHealthRuns]) {
          if (e.pending || e.healthGen === undefined || e.healthGen > startedGen) continue;
          if (e.expiresAtMs !== undefined && now >= e.expiresAtMs) {
            pendingHealthRuns.delete(sid);
            changed = true;
            continue;
          }
          const suite = raw?.suites?.find((s) => s.suite_id === sid);
          const alerting = Boolean(
            suite && suite.enabled !== false && suite.configured !== false
            && isHealthAlertStatus(suite.last_status, suite.display_status, suite.gate),
          );
          if (alerting) {
            pendingHealthRuns.delete(sid);
            changed = true;
            continue;
          }
          const runAt = suite && typeof suite.last_run_at_ms === 'number'
            && Number.isFinite(suite.last_run_at_ms) && suite.last_run_at_ms > 0
            ? suite.last_run_at_ms
            : undefined;
          if (runAt === undefined) {
            if (e.dashSeen) { pendingHealthRuns.delete(sid); changed = true; }
            else pendingHealthRuns.set(sid, { pending: false, gen: e.gen, token: e.token });
          } else if (e.dashSeen && baseDashboardData && !isStaleSuiteAlert(baseDashboardData, sid, runAt)) {
            pendingHealthRuns.delete(sid);
            changed = true;
          } else {
            pendingHealthRuns.set(sid, { ...e, healthSeen: true, clearedRunAtMs: runAt });
          }
        }
        if (changed) reprojectDashboard();
      };
      const applyDashboardBase = (
        raw: FlywheelDashboardData,
        opts: { readonly isUnfiltered: boolean; readonly fromNetwork?: boolean; readonly startedGen?: number; readonly startedExtGen?: number },
      ): FlywheelDashboardData => {
        if (opts.fromNetwork && opts.startedGen !== undefined) {
          pruneSettled(hiddenTriage, opts.startedGen);
          pruneControls(opts.startedGen, false);
          reconcileHealthRunsOnDash(raw, opts.startedGen);
        }
        baseDashboardData = raw;
        const projected = projectOptimisticTriage(raw, hiddenTriage, pendingControls, pendingHealthRuns);
        if (opts.isUnfiltered) updateSharedBadgeFromData(projected, opts.fromNetwork ? opts.startedExtGen : undefined);
        return projected;
      };
      const applyHealthBase = (
        raw: FlywheelHealthData,
        opts: { readonly fromNetwork?: boolean; readonly startedGen?: number } = {},
      ): FlywheelHealthData => {
        if (opts.fromNetwork && opts.startedGen !== undefined) {
          pruneSettled(pendingFindings, opts.startedGen);
          pruneControls(opts.startedGen, true);
          reconcileHealthRunsOnHealth(raw, opts.startedGen);
        }
        baseHealthData = raw;
        return projectOptimisticHealth(raw, pendingFindings, pendingControls);
      };
      let rafId: number | null = null;
      const cancelRaf = (): void => {
        if (rafId !== null) {
          win?.cancelAnimationFrame?.(rafId);
          rafId = null;
        }
      };
      const flushState = (): void => {
        cancelRaf();
        const patch = pendingPatch;
        pendingPatch = null;
        if (patch && !ctx.signal.aborted) {
          if (patch.data !== undefined) hasData = patch.data !== null;
          if (patch.health !== undefined) hasHealth = patch.health !== null;
          view.setState(patch);
          if (patch.data || patch.health) scrollToFocusIfReady();
        }
      };
      const scheduleState = (patch: FlywheelViewStatePatch): void => {
        if (ctx.signal.aborted) return;
        if (patch.data !== undefined) lastDashboardData = patch.data;
        if (patch.dagPreview !== undefined) lastDagPreview = patch.dagPreview;
        pendingPatch = pendingPatch ? { ...pendingPatch, ...patch } : { ...patch };
        if (typeof win?.requestAnimationFrame !== 'function') {
          flushState();
          return;
        }
        if (rafId === null) {
          rafId = win.requestAnimationFrame(() => {
            rafId = null;
            flushState();
          });
        }
      };

      const clearT = (t: ReturnType<typeof setTimeout> | null): null => {
        if (t !== null) globalThis.clearTimeout(t);
        return null;
      };
      const cancelDashLoadingTimer = (): void => { dashLoadingTimer = clearT(dashLoadingTimer); };
      const armDashLoadingTimer = (myEpoch: number, reval = false): void => {
        if ((!reval && hasData) || ctx.signal.aborted || dashLoadingTimer !== null) return;
        dashLoadingTimer = globalThis.setTimeout(() => {
          dashLoadingTimer = null;
          if (liveEpoch(myEpoch) && dashInFlight && (reval || !hasData)) {
            scheduleState(reval ? { revalidatingVisible: true } : { loadingVisible: true });
          }
        }, reval ? 300 : loadingDelayMs);
      };
      const cancelHealthLoadingTimer = (): void => { healthLoadingTimer = clearT(healthLoadingTimer); };
      const armHealthLoadingTimer = (myEpoch: number): void => {
        if (hasHealth || ctx.signal.aborted || healthLoadingTimer !== null) return;
        healthLoadingTimer = globalThis.setTimeout(() => {
          healthLoadingTimer = null;
          if (liveEpoch(myEpoch) && !hasHealth && healthInFlight) scheduleState({ healthLoadingVisible: true });
        }, loadingDelayMs);
      };
      const cancelWarming = (): void => { warmingTimer = clearT(warmingTimer); };
      const scheduleWarming = (): void => {
        cancelWarming();
        if (ctx.signal.aborted || warmingAttempts >= FLYWHEEL_WARMING_MAX_ATTEMPTS) return;
        const delay = Math.min(FLYWHEEL_WARMING_MAX_RETRY_MS, FLYWHEEL_WARMING_RETRY_MS * Math.pow(1.5, warmingAttempts++));
        warmingTimer = globalThis.setTimeout(() => {
          warmingTimer = null;
          if (isHidden()) deferredWhileHidden = true;
          else void load({ reason: 'warming', includeHealth: false });
        }, Math.round(delay));
      };

      const activeCache = (): ClientCache | null => (lastAuthRequired ? null : getCache());
      const readCachedDash = (url: string): EtagEntry<FlywheelDashboardData> | null => {
        const c = activeCache();
        return c && readBundleCached(getOc(), FLYWHEEL_DASHBOARD_SNAP_KEY, url, c.dashboard, activeScope, isDashboardPayload);
      };
      const readCachedHealth = (wantFull: boolean): EtagEntry<FlywheelHealthData> | null => {
        const c = activeCache();
        return c && readSingleCached(getOc(), buildFlywheelHealthSnapKey(wantFull), wantFull ? c.healthFull : c.health,
          (n) => { if (wantFull) c.healthFull = n; else c.health = n; }, activeScope, isHealthPayload);
      };
      const readCachedResolved = (src: string): EtagEntry<readonly FlywheelResolvedTriageItem[]> | null => {
        const c = activeCache();
        return c && readBundleCached(getOc(), FLYWHEEL_RESOLVED_SNAP_KEY, src, c.resolved, activeScope, isResolvedPayload);
      };
      const readCachedTriageList = (): EtagEntry<readonly Record<string, unknown>[]> | null => {
        const c = activeCache();
        return c && readSingleCached(getOc(), FLYWHEEL_TRIAGE_SNAP_KEY, c.triage, (n) => { c.triage = n; }, activeScope, isTriageListPayload);
      };
      const ocForScope = (sc: FlywheelCacheScope): FlywheelOfflineCacheLike | null => {
        const oc = getOc();
        return oc && ocMatchesScope(oc, sc) ? oc : null;
      };
      const loadCachedTriageList = async (): Promise<readonly Record<string, unknown>[] | null> => {
        const syncHit = readCachedTriageList();
        if (syncHit) return syncHit.data;
        const c = activeCache(), sc = activeScope, ep = scopeEpoch, oc = ocForScope(sc);
        if (!c || !oc) return null;
        const hit = decodeSinglePage(await oc.getPage<unknown>(FLYWHEEL_TRIAGE_SNAP_KEY).catch(() => null), sc, isTriageListPayload);
        if (!hit || !liveEpoch(ep) || lastAuthRequired) return null;
        c.triage = hit;
        return hit.data;
      };

      const persistTriageList = (
        items: readonly Record<string, unknown>[],
        replace: boolean,
        etag: string | null,
        myScope: FlywheelCacheScope,
        isScopeValid: () => boolean,
      ): void => {
        const cache = getCache();
        if (!cache || !isScopeValid()) return;
        let merged: readonly Record<string, unknown>[] = items;
        if (!replace) {
          const prev = readCachedTriageList()?.data ?? [];
          const byId = new Map<string, Record<string, unknown>>();
          for (const r of prev) {
            if (typeof r['binding_id'] === 'string') byId.set(r['binding_id'], r);
          }
          for (const r of items) {
            if (typeof r['binding_id'] === 'string') byId.set(r['binding_id'], r);
          }
          merged = [...byId.values()];
        }
        const entry: EtagEntry<readonly Record<string, unknown>[]> = {
          etag,
          fetchedAtMs: Date.now(),
          data: merged,
        };
        cache.triage = entry;
        persistSingleEntry(
          getOc(),
          FLYWHEEL_TRIAGE_SNAP_KEY,
          entry,
          myScope,
          currentSeq(),
          isScopeValid,
        );
      };

      const pfGlobal = (globalThis as Record<symbol, unknown>)[FW_PREFETCH_SYMBOL];
      const pfShared = host?.prefetch ?? (
        pfGlobal && typeof pfGlobal === 'object' && typeof (pfGlobal as PrefetchScheduler).intent === 'function'
          ? (pfGlobal as PrefetchScheduler) : null
      );
      const pfScopeOf = () => ({
        instanceId: activeScope.instanceId,
        principal: activeScope.principalHash || activeScope.viewer,
        storeId: activeScope.storeId,
      });
      const pf = client ? (pfShared ?? createPrefetchScheduler({
        client: client as PrefetchClient,
        scope: pfScopeOf(),
        authState: lastAuthRequired ? 'expired' : 'authenticated',
      })) : null;
      const pfOwned = new Set<string>();
      const pfBySrc = new Map<'pointer' | 'focus', string>();
      let pfPromoted = '';
      const pfCancel = (): void => {
        if (pf) for (const k of [...pfOwned]) pf.cancel(k);
        pfOwned.clear(); pfBySrc.clear(); pfPromoted = '';
      };
      const pfCancelSrc = (src: 'pointer' | 'focus'): void => {
        const k = pfBySrc.get(src);
        if (!k) return;
        pfBySrc.delete(src);
        if (k !== pfPromoted && ![...pfBySrc.values()].includes(k) && pfOwned.delete(k)) pf?.cancel(k);
      };
      const pfConsume = (k: string): void => {
        if (!pf || !k) return;
        void pf.consume(k);
        pfOwned.delete(k);
        if (pfPromoted === k) pfPromoted = '';
        for (const [s, v] of pfBySrc) if (v === k) pfBySrc.delete(s);
      };

      const resetForScopeOrAuth = (opts: {
        readonly error: string | null;
        readonly loading: boolean;
        readonly notifyOcAuth?: boolean;
        readonly purgeOutbox?: boolean;
      }): void => {
        scopeEpoch += 1;
        pfCancel();
        if (pf && !pfShared) {
          if (lastAuthRequired || opts.notifyOcAuth) pf.setAuthState('expired');
          else if (!pf.setScope(pfScopeOf())) { pf.setAuthState('unverified'); pf.setAuthState('authenticated'); }
        }
        dashReqSeq += 1;
        healthReqSeq += 1;
        resolvedReqSeq += 1;
        dashInFlight = false;
        healthInFlight = false;
        hasData = false;
        hasHealth = false;
        healthLoaded = false;
        healthWantFull = false;
        lastHealthFetchMs = -Infinity;
        resolvedOpen = false;
        warmingAttempts = 0;
        cancelWarming();
        cancelDashLoadingTimer();
        cancelHealthLoadingTimer();
        cancelRaf();
        pendingPatch = null;
        baseDashboardData = null;
        lastDashboardData = null;
        baseHealthData = null;
        lastDagPreview = null;
        mutationsInFlight.clear();
        activeHealthRuns.clear();
        hiddenTriage.clear();
        pendingControls.clear();
        pendingFindings.clear();
        pendingHealthRuns.clear();
        triageMutationGen += 1;
        healthMutationGen += 1;
        dismissAllWorkingToasts();
        if (opts.purgeOutbox || !opts.notifyOcAuth) sharedConflictRevisions.clear();
        dashAc?.abort();
        healthAc?.abort();
        resolvedAc?.abort();
        dashAc = null;
        healthAc = null;
        resolvedAc = null;
        cancelDrawerDetailLoads();
        wipeClientCache(client, true);
        clearSharedBadge();
        if (opts.notifyOcAuth) {
          const oc = getOc();
          if (typeof oc?.handleAuthRequired === 'function') {
            void oc.handleAuthRequired().catch(() => undefined);
          }
          // Recoverable 401/auth_required wipes cached snapshots only; preserve queued outbox ops
          // for same-principal re-auth (specs/offline.md).
          void purgeFlywheelSnapshots(oc).catch(() => undefined);
        }
        if (opts.purgeOutbox && outboxState) {
          void purgeFlywheelOfflineState({ state: outboxState }).catch(() => undefined);
        }
        clearViewSnapshot(view);
        if (!ctx.signal.aborted) {
          view.setState({
            data: null,
            health: null,
            healthUnavailable: false,
            healthError: null,
            healthRunningSuite: null,
            healthLoadingVisible: false,
            healthDetailLoading: false,
            resolvedTriage: null,
            resolvedTriageLoading: false,
            taskDetail: null,
            triageDetail: null,
            dagPreview: null,
            triageConflict: null,
            queuedTriage: [],
            actionError: null,
            actionErrorCode: null,
            fromCache: false,
            fetchedAtMs: null,
            lastSyncedAtMs: null,
            loading: opts.loading,
            loadingVisible: false,
            revalidating: false,
            error: opts.error,
            offline: lastOffline,
            connectionState: lastConn,
          });
        }
      };

      const reset401 = (body?: unknown): string => {
        const msg = readErrorMessage(body, SIGN_IN_REQUIRED_MSG);
        resetForScopeOrAuth({ error: msg, loading: false, notifyOcAuth: true });
        return msg;
      };
      const postJson = (url: string, payload: Record<string, unknown>, sig = ctx.signal): Promise<Response> =>
        client!.fetch(url, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(payload), signal: sig });
      const liveEpoch = (ep: number): boolean => !ctx.signal.aborted && scopeEpoch === ep;
      const scopeOk = (ep: number, sc: FlywheelCacheScope): boolean => liveEpoch(ep) && !lastAuthRequired && activeScope.key === sc.key;
      const failToast = (wt: ImpToast | null, status: number, msg: string, failMsg: string, conflictNoun = 'State'): boolean => {
        const c = status === 409;
        scheduleState({ actionError: msg, actionErrorCode: null });
        settleToast(wt, { message: c ? `${conflictNoun} changed \u2014 refreshing` : failMsg, description: msg, tone: c ? 'warn' : 'danger', durationMs: 5000 });
        return c;
      };
      const postMut = async (url: string, payload: Record<string, unknown>, ep: number, wt: ImpToast | null): Promise<{ resp: Response; body: Record<string, unknown> } | null> => {
        const resp = await postJson(url, payload);
        const body = await readJsonSafe(resp);
        if (!liveEpoch(ep)) { dismissWorkingToast(wt); return null; }
        if (resp.status === 401) { dismissWorkingToast(wt); reset401(body); return null; }
        return { resp, body };
      };
      const catchMut = (err: unknown, ep: number, wt: ImpToast | null, failMsg: string, drop?: () => void): boolean => {
        if (!liveEpoch(ep) || isAbortError(err)) { if (liveEpoch(ep)) drop?.(); dismissWorkingToast(wt); return false; }
        drop?.();
        settleToast(wt, { message: failMsg, description: errText(err), tone: 'danger', durationMs: 5000 });
        return true;
      };

      const hasPrincipalChanged = (
        nextViewer: string,
        nextScope: FlywheelCacheScope,
      ): boolean =>
        (activeViewer.length > 0 && nextViewer !== activeViewer) ||
        (activeScope.principalHash.length > 0 &&
          nextScope.principalHash !== activeScope.principalHash);

      const syncScopeIfChanged = (
        syncStatus: unknown,
        nextViewer = activeViewer,
      ): boolean => {
        const nextScope = resolveFlywheelScope(
          client,
          getOc(),
          syncStatus,
          host?.getStoreId,
          nextViewer,
        );
        const principalChanged = hasPrincipalChanged(nextViewer, nextScope);
        const viewerSwitched =
          nextViewer !== activeViewer &&
          (activeViewer.length > 0 || !nextScope.principalHash);
        const scopeChanged = nextScope.key !== activeScope.key || viewerSwitched;
        activeViewer = nextViewer;
        activeScope = nextScope;
        if (!scopeChanged) return false;
        resetForScopeOrAuth({
          error: lastAuthRequired ? SIGN_IN_REQUIRED_MSG : null,
          loading: !lastAuthRequired,
          ...(principalChanged ? { purgeOutbox: true } : {}),
        });
        return true;
      };

      const pushParams = (patch: Record<string, string>, replace = false): void => {
        clearLegacyDrawerUrl();
        if (!host?.navigate) return;
        const next: Record<string, string> = { view: 'flywheel', window: windowId };
        if (executor !== 'all') next['executor'] = executor;
        if (source !== 'all') next['source'] = source;
        if (section) next['section'] = section;
        const drawerFocus = serializeFlywheelDrawerTarget(activeDrawer);
        if (drawerFocus) next['focus'] = drawerFocus;
        for (const [k, v] of Object.entries(patch)) {
          next[k] = v;
        }
        if (next['executor'] === 'all') next['executor'] = '';
        if (next['source'] === 'all') next['source'] = '';
        host.navigate(next, replace ? { replace: true } : undefined);
      };

      const handlePipelineRedirect = (
        p: Readonly<Record<string, unknown>>,
        legacyDrawer: string,
        syncNotice = false,
      ): boolean => {
        const target = resolveFlywheelPipelineRedirect(p, legacyDrawer);
        if (!target) {
          lastRedirectSig = '';
          return false;
        }
        const sig = Object.entries(target).map(([k, v]) => `${k}=${v}`).join('&');
        if (sig === lastRedirectSig) return false;
        lastRedirectSig = sig;
        if (isTasksViewAvailable(doc) && host?.navigate) {
          clearLegacyDrawerUrl();
          host.navigate(target, { replace: true });
          return true;
        }
        clearLegacyDrawerUrl();
        const clearPatch: Record<string, string> = {};
        if (LEGACY_PIPELINE_SECTIONS.has(trimStr(p['section']).toLowerCase())) clearPatch['section'] = '';
        if (LEGACY_PIPELINE_SECTIONS.has(trimStr(p['tab']).toLowerCase())) clearPatch['tab'] = '';
        if (trimStr(p['drawer'])) clearPatch['drawer'] = '';
        if (parseLegacyPipelineFocus(p['focus'])) clearPatch['focus'] = '';
        if (parseStageScope(p['scope'])) clearPatch['scope'] = '';
        if (Object.keys(clearPatch).length > 0) pushParams(clearPatch, true);
        const patch: FlywheelViewStatePatch = {
          actionError: FLYWHEEL_PIPELINE_MOVED_MSG,
          actionErrorCode: null,
        };
        if (syncNotice) view.setState(patch);
        else scheduleState(patch);
        return false;
      };

      const loadHealth = async (
        reason: LoadReason,
        wantFull = healthWantFull,
        opts: { readonly forceFresh?: boolean; readonly alreadySeeded?: boolean } = {},
      ): Promise<void> => {
        if (ctx.signal.aborted || !client || lastAuthRequired) return;
        const cache = getCache();
        if (!cache) return;
        if (wantFull) { healthWantFull = true; pfConsume(buildFlywheelHealthUrl(true)); }
        if (
          reason === 'sse' &&
          (healthInFlight || Date.now() - lastHealthFetchMs < FLYWHEEL_HEALTH_SSE_MIN_INTERVAL_MS)
        ) {
          return;
        }
        const prevAc = healthAc;
        const ac = new AbortController();
        healthAc = ac;
        const seq = ++healthReqSeq;
        const myEpoch = scopeEpoch;
        const myScope = activeScope;
        const startedHealthGen = healthMutationGen;
        const oc = getOc();
        const snapKey = buildFlywheelHealthSnapKey(wantFull);
        const url = buildFlywheelHealthUrl(wantFull);
        const isCurrent = (): boolean =>
          !ctx.signal.aborted && !lastAuthRequired && seq === healthReqSeq && myEpoch === scopeEpoch;
        const isScopeValid = (): boolean => scopeOk(myEpoch, myScope);

        healthInFlight = true;
        const setHC = (e: EtagEntry<FlywheelHealthData> | null): void => { if (wantFull) cache.healthFull = e; else cache.health = e; };
        const setH = (health: FlywheelHealthData | null, clearDet = true, clearErr = true, unavail = false): void =>
          scheduleState({ health, healthUnavailable: unavail, ...(clearErr ? { healthError: null } : {}), healthLoadingVisible: false, ...(clearDet ? { healthDetailLoading: false } : {}) });
        const ocOk = oc && ocMatchesScope(oc, myScope) ? oc : null;
        const cached = opts.forceFresh ? null : readCachedHealth(wantFull);
        if (cached) {
          cancelHealthLoadingTimer();
          if (!opts.alreadySeeded && (reason === 'init' || wantFull || !hasHealth)) {
            setH(applyHealthBase(cached.data), wantFull);
            if (reason === 'init' || wantFull) flushState();
          }
        } else {
          if (wantFull) scheduleState({ healthDetailLoading: true });
          if (!hasHealth) armHealthLoadingTimer(myEpoch);
        }

        if (isOfflineNow()) {
          prevAc?.abort();
          try {
            if (!cached && !opts.forceFresh && ocOk) {
              const hit = decodeSinglePage(await ocOk.getPage<unknown>(snapKey).catch(() => null), myScope, isHealthPayload);
              if (!isCurrent()) return;
              if (hit) { setHC(hit); setH(applyHealthBase(hit.data)); flushState(); return; }
            }
            if (!isCurrent()) return;
            scheduleState({ healthLoadingVisible: false, healthDetailLoading: false });
            flushState();
          } finally {
            if (seq === healthReqSeq && myEpoch === scopeEpoch) { cancelHealthLoadingTimer(); healthInFlight = false; }
          }
          return;
        }

        let networkSettled = false;
        if (!cached && !opts.forceFresh && !hasHealth && ocOk) {
          void ocOk.getPage<unknown>(snapKey).then((page) => {
            if (networkSettled || !isCurrent() || hasHealth) return;
            const hit = decodeSinglePage(page, myScope, isHealthPayload);
            if (!hit) return;
            cancelHealthLoadingTimer();
            setHC(hit);
            setH(applyHealthBase(hit.data), wantFull, healthInFlight);
          }).catch(() => undefined);
        }

        // Join single-flight before aborting prevAc so identical concurrent GETs share one request.
        const reqPromise = singleFlightGet(client, myScope.key, url, ac.signal, {
          etag: opts.forceFresh ? null : (cached?.etag ?? null),
          fallback: cached,
          ...(opts.forceFresh ? { bypassInFlight: true } : {}),
        });
        prevAc?.abort();

        let healthReconciled = false;
        try {
          const resp = await reqPromise, st = resp.status;
          if (resp.ok || st === 304 || st === 401 || st === 404 || st === 501) networkSettled = true;
          if (!isCurrent()) return;
          cancelHealthLoadingTimer();
          lastHealthFetchMs = Date.now();
          if (st === 401) { reset401(resp.body); return; }
          if (st === 304) {
            const hit = (resp.fallback as EtagEntry<FlywheelHealthData> | null) ?? cached;
            if (hit) {
              setHC({ etag: resp.etag ?? hit.etag, fetchedAtMs: lastHealthFetchMs, data: hit.data, ...(hit.persistedInOc ? { persistedInOc: true } : {}) });
              healthLoaded = true;
              healthReconciled = true;
              setH(applyHealthBase(hit.data, { fromNetwork: true, startedGen: startedHealthGen }));
              return;
            }
          }
          if (st === 404 || st === 501) {
            healthLoaded = true; setHC(null); baseHealthData = null;
            void ocOk?.deletePage?.(snapKey).catch(() => undefined);
            setH(null, true, true, true);
            return;
          }
          if (!resp.ok) {
            scheduleState({ healthError: readErrorMessage(resp.body, `Health HTTP ${st}`), healthLoadingVisible: false, healthDetailLoading: false });
            return;
          }
          const hData = resp.body as FlywheelHealthData;
          const entry: EtagEntry<FlywheelHealthData> = { etag: resp.etag, fetchedAtMs: lastHealthFetchMs, data: hData };
          healthReconciled = true;
          const projectedHealth = applyHealthBase(hData, { fromNetwork: true, startedGen: startedHealthGen });
          if (startedHealthGen >= healthMutationGen) {
            setHC(entry);
            if (isHealthPayload(hData) && !pendingFindings.size) persistSingleEntry(oc, snapKey, entry, myScope, currentSeq(), isScopeValid);
          }
          healthLoaded = true;
          scheduleState({
            health: projectedHealth,
            healthUnavailable: false,
            healthError: null,
            healthLoadingVisible: false,
            healthDetailLoading: false,
          });
        } catch (err: unknown) {
          if (!isCurrent() || isAbortError(err)) {
            networkSettled = true;
            return;
          }
          cancelHealthLoadingTimer();
          scheduleState({
            healthError: errText(err),
            healthLoadingVisible: false,
            healthDetailLoading: false,
          });
        } finally {
          if (!healthReconciled && isCurrent()) reconcileHealthRunsOnHealth(null, startedHealthGen);
          if (seq === healthReqSeq && myEpoch === scopeEpoch) healthInFlight = false;
        }
      };

      const loadDashboard = async (
        reason: LoadReason,
        opts: { readonly forceFresh?: boolean; readonly alreadySeeded?: boolean } = {},
      ): Promise<void> => {
        if (ctx.signal.aborted || lastAuthRequired) return;
        const cache = getCache();
        if (!client || !cache) {
          cancelDashLoadingTimer();
          scheduleState({
            loading: false,
            loadingVisible: false,
            error: 'Flywheel client unavailable.',
          });
          return;
        }
        if (reason === 'sse' && dashInFlight) return;
        const prevAc = dashAc;
        const ac = new AbortController();
        dashAc = ac;
        const seq = ++dashReqSeq;
        const myEpoch = scopeEpoch;
        const myScope = activeScope;
        const startedTriageGen = triageMutationGen, startedExtGen = sharedExtTriageGen;
        const oc = getOc();
        const isCurrent = (): boolean =>
          !ctx.signal.aborted && !lastAuthRequired && seq === dashReqSeq && myEpoch === scopeEpoch;
        const isScopeValid = (): boolean => scopeOk(myEpoch, myScope);

        dashInFlight = true;
        const isUnfiltered = executor === 'all' && source === 'all';

        const url = buildFlywheelDashboardUrl(windowId, executor, source, localTzOffsetMin());
        const cached = opts.forceFresh ? null : readCachedDash(url);
        if (!cached && pendingPatch && ('data' in pendingPatch || 'fetchedAtMs' in pendingPatch)) {
          const { data: _dropped, fetchedAtMs: _droppedTs, ...rest } = pendingPatch;
          pendingPatch = rest;
        }
        const offlineNow = isOfflineNow();
        const done = { loading: false, loadingVisible: false, revalidating: false, revalidatingVisible: false } as const;
        const ocOk = !cached && !opts.forceFresh && oc && ocMatchesScope(oc, myScope) ? oc : null;
        const readIdb = (): Promise<EtagEntry<FlywheelDashboardData> | null> =>
          ocOk!.getPage<unknown>(FLYWHEEL_DASHBOARD_SNAP_KEY).then((p) => decodeBundleMap(p, myScope, isDashboardPayload)?.get(url) ?? null, () => null);
        const endDash = (): void => { if (seq === dashReqSeq && myEpoch === scopeEpoch) dashInFlight = false; };
        const setNet = (data: FlywheelDashboardData, fetchedAtMs: number): void =>
          scheduleState({ data, fromCache: false, ...done, error: null, offline: isMutationsOffline(), connectionState: connSig.peek(), fetchedAtMs, lastSyncedAtMs: fetchedAtMs });
        const netOpts = { isUnfiltered, fromNetwork: true, startedGen: startedTriageGen, startedExtGen } as const;
        if (cached) {
          cancelDashLoadingTimer();
          if (!offlineNow) armDashLoadingTimer(myEpoch, true);
          if (!opts.alreadySeeded) {
            const sameLive = hasData && !offlineNow && cached.data === baseDashboardData;
            scheduleState({
              windowId, executor, source, data: applyDashboardBase(cached.data, { isUnfiltered }),
              fetchedAtMs: cached.fetchedAtMs, ...(sameLive ? {} : { fromCache: true }),
              ...done, revalidating: !offlineNow,
              ...(reason === 'user' ? { error: null } : {}),
            });
            if (reason === 'init' || offlineNow) flushState();
          }
        } else {
          if (hasData || offlineNow) cancelDashLoadingTimer();
          if (!offlineNow) armDashLoadingTimer(myEpoch, hasData);
          if (!opts.alreadySeeded) {
            scheduleState({
              windowId, executor, source, loading: !hasData,
              ...(hasData ? { loadingVisible: false, revalidatingVisible: false } : {}),
              revalidating: hasData && !offlineNow, ...(reason === 'user' ? { error: null } : {}),
            });
          }
        }

        if (offlineNow) {
          prevAc?.abort();
          try {
            const hit = ocOk ? await readIdb() : null;
            if (!isCurrent()) return;
            if (hit) putBounded(cache.dashboard, url, hit);
            scheduleState({
              ...done, offline: true, connectionState: 'offline',
              ...(hit ? { data: applyDashboardBase(hit.data, { isUnfiltered }), fetchedAtMs: hit.fetchedAtMs, fromCache: true, error: null }
                : cached ? { fromCache: true, error: null } : {}),
            });
            flushState();
          } finally {
            if (seq === dashReqSeq && myEpoch === scopeEpoch) cancelDashLoadingTimer();
            endDash();
          }
          return;
        }

        let networkSettled = false;
        if (ocOk && !hasData) {
          void readIdb().then((hit) => {
            if (!hit || networkSettled || !isCurrent() || hasData) return;
            cancelDashLoadingTimer();
            if (dashInFlight) armDashLoadingTimer(myEpoch, true);
            putBounded(cache.dashboard, url, hit);
            scheduleState({ data: applyDashboardBase(hit.data, { isUnfiltered }), fetchedAtMs: hit.fetchedAtMs, fromCache: true, ...done, revalidating: dashInFlight });
          });
        }

        // Join single-flight before aborting prevAc so identical concurrent GETs share one request.
        const reqPromise = singleFlightGet(client, myScope.key, url, ac.signal, {
          etag: opts.forceFresh ? null : (cached?.etag ?? null),
          fallback: cached,
          ...(opts.forceFresh ? { bypassInFlight: true } : {}),
        });
        prevAc?.abort();

        try {
          const resp = await reqPromise, st = resp.status;
          if (resp.ok || st === 304 || st === 401) networkSettled = true;
          if (!isCurrent()) return;
          cancelDashLoadingTimer();
          const fetchedAtMs = Date.now();
          sseScheduler.markRan(fetchedAtMs);
          if (st === 401) { reset401(resp.body); return; }
          if (st === 304) {
            const hit = (resp.fallback as EtagEntry<FlywheelDashboardData> | null) ?? cached;
            if (hit) {
              putBounded(cache.dashboard, url, { etag: resp.etag ?? hit.etag, fetchedAtMs, data: hit.data, ...(hit.persistedInOc ? { persistedInOc: true } : {}) });
              setNet(applyDashboardBase(hit.data, netOpts), fetchedAtMs);
              return;
            }
          }
          if (!resp.ok) {
            scheduleState({ ...done, error: readErrorMessage(resp.body, `Flywheel HTTP ${st}`) });
            return;
          }
          const data = resp.body as FlywheelDashboardData;
          const entry: EtagEntry<FlywheelDashboardData> = { etag: resp.etag, fetchedAtMs, data };
          putBounded(cache.dashboard, url, entry);
          if (!data.warming && isDashboardPayload(data) && triageMutationGen === startedTriageGen) {
            persistBundleEntry(oc, FLYWHEEL_DASHBOARD_SNAP_KEY, url, entry, cache.dashboard, myScope, isDashboardPayload, currentSeq(), isScopeValid);
          }
          const projected = applyDashboardBase(data, netOpts);
          if (data.warming) scheduleWarming(); else { warmingAttempts = 0; cancelWarming(); }
          setNet(projected, fetchedAtMs);
        } catch (err: unknown) {
          if (!isCurrent() || isAbortError(err)) { networkSettled = true; return; }
          cancelDashLoadingTimer();
          scheduleState({ ...done, error: errText(err) });
        } finally {
          endDash();
        }
      };

      const load = async (opts: {
        reason: LoadReason;
        includeHealth: boolean;
        forceFresh?: boolean;
        alreadySeeded?: boolean;
      }): Promise<void> => {
        const scopeChanged = opts.alreadySeeded
          ? false
          : syncScopeIfChanged(ctx.state.sync?.peek(), currentViewer());
        if (lastAuthRequired) return;
        const reason: LoadReason = scopeChanged ? 'init' : opts.reason;
        const includeHealth = scopeChanged || opts.includeHealth;
        const subOpts = {
          ...(opts.forceFresh ? { forceFresh: true } : {}),
          ...(opts.alreadySeeded && !scopeChanged ? { alreadySeeded: true } : {}),
        };
        const jobs: Promise<void>[] = [loadDashboard(reason, subOpts)];
        if (includeHealth) jobs.push(loadHealth(reason, healthWantFull, subOpts));
        await Promise.all(jobs);
      };

      const emptyTaskDetail = (taskId: string, loading: boolean, error: string | null = null): FlywheelTaskDetail =>
        ({ ...projectFlywheelTaskDetail(taskId, {}), loading, error });

      const emptyTriageDetail = (bindingId: string, loading: boolean, error: string | null = null): FlywheelTriageDetail =>
        ({ ...projectFlywheelTriageDetail(bindingId, {}), loading, error });

      const loadTaskDetail = async (taskId: string, forceFresh = false): Promise<void> => {
        if (ctx.signal.aborted || !client || !taskId || lastAuthRequired) return;
        pfConsume(buildFlywheelTaskDetailUrl(taskId));
        const prevAc = taskDetailAc, ac = (taskDetailAc = new AbortController()), seq = ++taskDetailReqSeq, ep = scopeEpoch;
        const cur = (): boolean => liveEpoch(ep) && !lastAuthRequired && seq === taskDetailReqSeq && activeDrawer?.kind === 'task' && activeDrawer.id === taskId;
        const setD = (d: FlywheelTaskDetail): void => scheduleState({ taskDetail: d });
        if (isOfflineNow()) { prevAc?.abort(); setD(emptyTaskDetail(taskId, false, 'Offline — task detail needs connection.')); return; }
        setD(emptyTaskDetail(taskId, true));
        const reqP = singleFlightGet(client, activeScope.key, buildFlywheelTaskDetailUrl(taskId), ac.signal, { safeJson: true, ...(forceFresh ? { bypassInFlight: true } : {}) });
        prevAc?.abort();
        try {
          const resp = await reqP;
          if (!cur()) return;
          if (resp.status === 401) { reset401(resp.body); return; }
          const body = isRecord(resp.body) ? resp.body : {};
          setD(resp.ok ? projectFlywheelTaskDetail(taskId, body)
            : emptyTaskDetail(taskId, false, readErrorMessage(body, resp.status === 404 ? `Task ${taskId} was not found.` : `Task HTTP ${resp.status}`)));
        } catch (err: unknown) {
          if (cur() && !isAbortError(err)) setD(emptyTaskDetail(taskId, false, errText(err)));
        }
      };

      const loadTriageDetail = async (bindingId: string, forceFresh = false): Promise<void> => {
        if (ctx.signal.aborted || !client || !bindingId || lastAuthRequired) return;
        pfConsume(`${FLYWHEEL_TRIAGE_PATH}?status=all`);
        const prevAc = triageDetailAc, ac = (triageDetailAc = new AbortController()), seq = ++triageDetailReqSeq, ep = scopeEpoch, sc = activeScope;
        const cur = (): boolean => liveEpoch(ep) && !lastAuthRequired && seq === triageDetailReqSeq && activeDrawer?.kind === 'triage' && activeDrawer.id === bindingId;
        const find = (items: readonly Record<string, unknown>[] | null): Record<string, unknown> | null =>
          items?.find((r) => r['binding_id'] === bindingId) ?? null;
        const setD = (next: FlywheelTriageDetail): void => { activeTriageDetail = next; scheduleState({ triageDetail: next }); };
        if (isOfflineNow()) {
          prevAc?.abort();
          const hit = find(await loadCachedTriageList());
          if (!cur()) return;
          setD(hit ? projectFlywheelTriageDetail(bindingId, hit) : emptyTriageDetail(bindingId, false, 'Offline — triage detail not cached.'));
          flushState();
          return;
        }
        const syncHit = forceFresh ? null : find(readCachedTriageList()?.data ?? null);
        setD(syncHit ? projectFlywheelTriageDetail(bindingId, syncHit) : emptyTriageDetail(bindingId, true));
        const reqP = singleFlightGet(client, sc.key, `${FLYWHEEL_TRIAGE_PATH}?status=all`, ac.signal, { safeJson: true, ...(forceFresh ? { bypassInFlight: true } : {}) });
        prevAc?.abort();
        try {
          const resp = await reqP;
          if (!cur()) return;
          if (resp.status === 401) { reset401(resp.body); return; }
          const body = isRecord(resp.body) ? resp.body : {};
          if (!resp.ok) { setD(emptyTriageDetail(bindingId, false, readErrorMessage(body, `Triage detail HTTP ${resp.status}`))); return; }
          const records = triageRows(body).filter(isRecord);
          persistTriageList(records, true, resp.etag, sc, () => scopeOk(ep, sc));
          const found = find(records);
          setD(found ? projectFlywheelTriageDetail(bindingId, found) : emptyTriageDetail(bindingId, false, `Triage item ${bindingId} not found.`));
        } catch (err: unknown) {
          if (cur() && !isAbortError(err)) setD(emptyTriageDetail(bindingId, false, errText(err)));
        }
      };

      function cancelDrawerDetailLoads(keepKind?: FlywheelDrawerTarget['kind']): void {
        if (keepKind !== 'task') { taskDetailAc?.abort(); taskDetailAc = null; taskDetailReqSeq += 1; }
        if (keepKind !== 'triage') { triageDetailAc?.abort(); triageDetailAc = null; triageDetailReqSeq += 1; activeTriageDetail = null; }
        dagPreviewAc?.abort(); dagPreviewAc = null; dagPreviewReqSeq += 1;
      }

      const hydrateDrawerTarget = (target: FlywheelDrawerTarget | null, opts?: { readonly skipSuiteIfFull?: boolean }): void => {
        cancelDrawerDetailLoads(target?.kind);
        const clear = { taskDetail: null, triageDetail: null, dagPreview: null };
        if (!target || !client || ctx.signal.aborted || lastAuthRequired) { scheduleState(clear); return; }
        if (target.kind === 'task') { scheduleState({ triageDetail: null, dagPreview: null }); void loadTaskDetail(target.id); }
        else if (target.kind === 'triage') { scheduleState({ taskDetail: null, dagPreview: null }); void loadTriageDetail(target.id); }
        else {
          scheduleState(clear);
          if (target.kind === 'suite' && !(opts?.skipSuiteIfFull && readCachedHealth(true) && healthWantFull)) void loadHealth('user', true);
        }
      };

      const askConfirmGate = async (
        gate: Omit<ConfirmGateOptions, 'host' | 'signal'>,
      ): Promise<boolean> => {
        if (ctx.signal.aborted || confirmOpen) return false;
        const hostEl = doc.body ?? null;
        if (!hostEl) return false;
        confirmOpen = true;
        try {
          return await confirmGate({
            ...gate,
            host: hostEl,
            signal: ctx.signal,
          });
        } finally {
          confirmOpen = false;
        }
      };

      const invalidateAndReload = async (): Promise<void> => {
        if (isOfflineNow()) return;
        const cache = getCache();
        if (cache) clearClientSnapshots(cache);
        const oc = getOc();
        if (oc && ocMatchesScope(oc, activeScope)) void purgeFlywheelSnapshots(oc);
        await load({ reason: 'user', includeHealth: true, forceFresh: true });
        if (resolvedOpen) void loadResolvedTriage(true);
        if (activeDrawer?.kind === 'task') void loadTaskDetail(activeDrawer.id, true);
        else if (activeDrawer?.kind === 'triage') void loadTriageDetail(activeDrawer.id, true);
      };

      const enforceOnlineGate = (
        spec: Parameters<typeof assertFlywheelActionAllowed>[0],
        detail: string,
      ): void => {
        try {
          assertFlywheelActionAllowed(spec, isMutationsOffline());
        } catch (err: unknown) {
          if (isFlywheelOfflineError(err)) {
            scheduleState({
              actionError: formatFlywheelOfflineError(detail),
              actionErrorCode: FLYWHEEL_OFFLINE_ERROR_CODE,
            });
            flushState();
          }
          throw err;
        }
      };

      const swallowUiRejection = (p: Promise<unknown>): void => {
        p.catch((err: unknown) => {
          if (ctx.signal.aborted || isAbortError(err) || isFlywheelOfflineError(err)) return;
          if (err instanceof StateError && err.code === 'E_INVALID_OP') return;
          scheduleState({
            actionError: errText(err),
            actionErrorCode: err instanceof StateError ? err.code : null,
          });
        });
      };

      const undoQueued = async (
        clientOpId: string,
        opts?: UndoFlywheelTriageOptions,
      ): Promise<boolean> => {
        if (ctx.signal.aborted || !clientOpId) return false;
        const ok = await undoQueuedFlywheelTriage(outboxState, clientOpId, opts);
        if (ok) {
          sharedConflictRevisions.delete(clientOpId);
          conflictRevisionTick.value = conflictRevisionTick.peek() + 1;
        }
        return ok;
      };

      const {
        emit: emitToast,
        open: openWorkingToast,
        settle: settleToast,
        dismiss: dismissWorkingToast,
      } = fwToasts;

      const triageUndoOpts = new Map<string, UndoFlywheelTriageOptions>();
      const pendingTriageToasts = new Map<string, {
        toast: ImpToast | null;
        readonly label: string;
        readonly epoch: number;
        readonly undoOpts?: UndoFlywheelTriageOptions;
        parked?: boolean;
        sent?: boolean;
      }>();
      const dropTriageToast = (opId: string): ImpToast | null => {
        const cur = pendingTriageToasts.get(opId);
        if (!cur) return null;
        pendingTriageToasts.delete(opId);
        return cur.toast;
      };
      ctx.signal.addEventListener('abort', () => {
        for (const cur of pendingTriageToasts.values()) dismissWorkingToast(cur.toast);
        pendingTriageToasts.clear();
        triageUndoOpts.clear();
      }, { once: true });

      const showQueuedUndoToast = (
        entry: OutboxEntry,
        label: string,
        opts?: { readonly live?: boolean; readonly undoOpts?: UndoFlywheelTriageOptions; readonly existing?: ImpToast | null },
      ): ImpToast | null => {
        if (ctx.signal.aborted || !win || !doc.body) {
          dismissWorkingToast(opts?.existing ?? null);
          return null;
        }
        const live = opts?.live === true;
        const off = isMutationsOffline();
        const suffix = live ? 'Pending' : off ? 'Queued offline' : 'Queued';
        const cfg = {
          message: `${label} · ${suffix}`,
          tone: live ? ('info' as const) : ('warn' as const),
          ...(live ? { durationMs: 0 } : {}),
          undoLabel: 'Undo',
          undo: async () => {
            await undoQueued(entry.clientOpId, opts?.undoOpts);
          },
        };
        if (opts?.existing) {
          settleToast(opts.existing, cfg);
          return opts.existing;
        }
        return emitToast(cfg);
      };

      const showReceiptToast = (
        label: string,
        receipt: FlywheelProofReceipt | null,
        workingToast: ImpToast | null = null,
        description?: string,
      ): void => {
        if (ctx.signal.aborted || !win || !doc.body) {
          dismissWorkingToast(workingToast);
          return;
        }
        const undo = receipt?.undo;
        const canUndo =
          Boolean(client) &&
          undo != null &&
          typeof undo.endpoint === 'string' &&
          isAllowedUndoEndpoint(undo.endpoint) &&
          undo.payload != null &&
          typeof undo.payload === 'object';
        settleToast(workingToast, {
          message: label,
          ...(description ? { description } : {}),
          tone: 'ok',
          ...(canUndo && undo
            ? {
                undoLabel: undo.label || 'Undo',
                undo: async () => {
                  if (!client || ctx.signal.aborted) return;
                  if (isMutationsOffline()) {
                    const triagePrefix = `${FLYWHEEL_TRIAGE_PATH}/`;
                    const uAct = undo.payload['action'];
                    if (
                      canQueueOfflineTriage &&
                      undo.endpoint.startsWith(triagePrefix) &&
                      typeof uAct === 'string' &&
                      isFlywheelOfflineQueueableTriage(uAct)
                    ) {
                      const rawId = undo.endpoint.slice(triagePrefix.length).split('?')[0] ?? '';
                      const bId = decodeURIComponent(rawId);
                      const uRev =
                        typeof undo.payload['expected_revision'] === 'string'
                          ? undo.payload['expected_revision']
                          : undefined;
                      await dispatchTriage({
                        bindingId: bId,
                        action: uAct,
                        ...(uRev ? { expectedRevision: uRev } : {}),
                        ...(typeof undo.payload['reason'] === 'string'
                          ? { reason: undo.payload['reason'] }
                          : {}),
                        ...(typeof undo.payload['until_ms'] === 'number'
                          ? { untilMs: undo.payload['until_ms'] }
                          : {}),
                      });
                      return;
                    }
                    enforceOnlineGate({ kind: 'undo_online' }, undo.label || 'Undo');
                  }
                  const ep = scopeEpoch, uwt = openWorkingToast('Undoing\u2026', description);
                  try {
                    const r = await postMut(undo.endpoint, { ...undo.payload, client_op_id: createFlywheelClientOpId('undo') }, ep, uwt);
                    if (!r) return;
                    if (!r.resp.ok) failToast(uwt, r.resp.status, readErrorMessage(r.body, `Undo HTTP ${r.resp.status}`), 'Could not undo');
                    else settleToast(uwt, { message: 'Undone', ...(description ? { description } : {}), tone: 'ok', durationMs: 3000 });
                  } catch (err: unknown) {
                    if (catchMut(err, ep, uwt, 'Could not undo')) scheduleState({ actionError: errText(err), actionErrorCode: null });
                    return;
                  }
                  await invalidateAndReload();
                },
              }
            : {}),
        });
      };

      const runMutation = async (
        busyKey: string,
        fn: (token: number, myEpoch: number) => Promise<void>,
      ): Promise<void> => {
        if (ctx.signal.aborted || !client || mutationsInFlight.has(busyKey)) return;
        const token = ++mutationTokenSeq;
        const myEpoch = scopeEpoch;
        mutationsInFlight.set(busyKey, token);
        scheduleState({ busyKey, actionError: null, actionErrorCode: null });
        try {
          await fn(token, myEpoch);
        } catch (err: unknown) {
          if (ctx.signal.aborted || scopeEpoch !== myEpoch || isAbortError(err)) return;
          if (isFlywheelOfflineError(err)) throw err;
          scheduleState({
            actionError: errText(err),
            actionErrorCode: err instanceof StateError ? err.code : null,
          });
        } finally {
          if (mutationsInFlight.get(busyKey) === token) {
            mutationsInFlight.delete(busyKey);
            if (!ctx.signal.aborted && scopeEpoch === myEpoch) {
              scheduleState({ busyKey: latestBusyKey() });
            }
          }
        }
      };

      function reprojectDashboard(): void {
        if (!baseDashboardData) return;
        const projected = projectOptimisticTriage(baseDashboardData, hiddenTriage, pendingControls, pendingHealthRuns);
        if (executor === 'all' && source === 'all') updateSharedBadgeFromData(projected);
        scheduleState({ data: projected });
        flushState();
      }

      const reprojectHealth = (): void => {
        if (!baseHealthData) return;
        scheduleState({ health: projectOptimisticHealth(baseHealthData, pendingFindings, pendingControls) });
        flushState();
      };

      const isVisibleInView = (el: HTMLElement): boolean =>
        !el.closest('[hidden]') && (typeof el.checkVisibility !== 'function' || el.checkVisibility());

      const captureAttentionFocus = (subject: string | undefined): string | null => {
        if (!subject || typeof HTMLElement !== 'function' || typeof view.querySelectorAll !== 'function') return null;
        const active = doc.activeElement;
        if (!(active instanceof HTMLElement)) return null;
        const rows = [...view.querySelectorAll<HTMLElement>('.fw-attention-row')];
        const idx = rows.findIndex((r) => r.dataset['subject'] === subject && r.contains(active));
        if (idx < 0) return null;
        return (rows[idx + 1] ?? rows[idx - 1])?.dataset['subject'] ?? '';
      };

      const restoreAttentionFocus = (fallbackSubject: string | null): void => {
        if (fallbackSubject === null || typeof view.querySelectorAll !== 'function') return;
        const rows = [...view.querySelectorAll<HTMLElement>('.fw-attention-row')].filter(isVisibleInView);
        const row = (fallbackSubject ? rows.find((r) => r.dataset['subject'] === fallbackSubject) : undefined) ?? rows[0];
        const target = row
          ? ([...row.querySelectorAll<HTMLElement>('button:not(:disabled)')].find(isVisibleInView) ?? row)
          : ([...view.querySelectorAll<HTMLElement>('[data-band="calm-status"], section.fw-card button:not(:disabled)')].find(isVisibleInView)
            ?? [...view.querySelectorAll<HTMLElement>('.fw-verdict-headline')].find(isVisibleInView));
        if (!target) return;
        if (target.tabIndex < 0 && target.tagName !== 'BUTTON' && target.tagName !== 'A' && target.tagName !== 'INPUT') {
          target.tabIndex = -1;
        }
        target.focus({ preventScroll: true });
      };

      const runReceiptPost = async (
        ep: number, wt: ImpToast | null, url: string, payload: Record<string, unknown>,
        o: { http: string; fail: string; noun?: string; ok: string; drop: () => void; commit: () => void },
      ): Promise<void> => {
        let reload = false;
        try {
          const r = await postMut(url, payload, ep, wt);
          if (!r) return;
          if (!r.resp.ok) {
            o.drop();
            reload = failToast(wt, r.resp.status, readErrorMessage(r.body, `${o.http} HTTP ${r.resp.status}`), o.fail, o.noun);
          } else {
            o.commit();
            showReceiptToast(o.ok, (r.body['receipt'] as FlywheelProofReceipt | undefined) ?? null, wt);
            reload = true;
          }
        } catch (err: unknown) {
          if (catchMut(err, ep, wt, o.fail, o.drop)) throw err;
          return;
        }
        if (reload && liveEpoch(ep)) await invalidateAndReload();
      };

      const dispatchControl = async (req: FlywheelControlRequest): Promise<void> => {
        enforceOnlineGate({ kind: 'control', action: req.action }, req.action);
        if (!client || ctx.signal.aborted) return;
        const key = req.task_id ? `control:${req.action}:${req.task_id}`
          : req.suite_id ? `archive:${req.suite_id}`
            : req.lane ? `control:${req.action}:${req.lane}` : `control:${req.action}`;
        const runConfirmed = async (cr: FlywheelControlRequest): Promise<void> => {
          enforceOnlineGate({ kind: 'control', action: cr.action }, cr.action);
          await runMutation(key, async (token, ep) => {
            const a = cr.action, isArch = a === 'archive_retired_suite', isDry = a === 'sync_dag_edges' && cr.dry_run === true;
            const ovKey = a === 'pause_dispatch' || a === 'resume_dispatch' ? 'control:dispatch'
              : (a === 'pause_train' || a === 'resume_train') && cr.lane ? `control:train:${cr.lane}` : key;
            const bump = (): number => (isArch ? ++healthMutationGen : ++triageMutationGen);
            const reproj = (): void => { if (isArch) reprojectHealth(); else reprojectDashboard(); flushState(); };
            if (!isDry) {
              const m = (baseDashboardData ?? lastDashboardData)?.attention_items?.find((it) =>
                it.primary_action === a && (
                  a === 'unpark_task' ? it.task_id === cr.task_id
                    : a === 'kick_train' ? clearsKickTrain(
                      it,
                      cr.lane === 'submit' || cr.lane === 'both',
                      (cr.lane === 'promote' || cr.lane === 'both') && typeof cr.override_culprit_rev === 'number',
                    )
                    : a === 'resume_dispatch' || a === 'reset_breaker'
                ));
              const fb = captureAttentionFocus(m?.subject);
              setBoundedEntry(pendingControls, ovKey, { req: cr, pending: true, gen: bump(), token });
              reproj();
              restoreAttentionFocus(fb);
            } else flushState();
            const wt = isDry ? null : openWorkingToast(describeControl(cr, true));
            await runReceiptPost(ep, wt, FLYWHEEL_CONTROL_PATH, { ...cr, client_op_id: createFlywheelClientOpId('ctrl') }, {
              http: 'Control', fail: 'Control action failed', ok: describeControl(cr, false),
              drop: () => { if (pendingControls.get(ovKey)?.token === token) { pendingControls.delete(ovKey); reproj(); } },
              commit: () => {
                if (pendingControls.get(ovKey)?.token === token) setBoundedEntry(pendingControls, ovKey, { req: cr, pending: false, gen: bump(), token });
                if (a === 'sync_dag_edges' && cr.dry_run === false) { scheduleState({ dagPreview: null }); view.closeFilters(); }
              },
            });
          });
        };
        const gate = describeFlywheelControlConfirm(req, lastDashboardData, lastDagPreview);
        if (gate) {
          const ep = scopeEpoch;
          if ((await askConfirmGate(gate)) && liveEpoch(ep)) await runConfirmed({ ...req, confirmed: true });
          return;
        }
        await runConfirmed(req);
      };

      const executeControl = (req: FlywheelControlRequest): void => {
        swallowUiRejection(dispatchControl(req));
      };

      const resolveCachedBindingRevisionSync = (bindingId: string): string | null => {
        if (
          activeTriageDetail?.bindingId === bindingId &&
          typeof activeTriageDetail.revisionFingerprint === 'string' &&
          activeTriageDetail.revisionFingerprint.trim()
        ) {
          return activeTriageDetail.revisionFingerprint.trim();
        }
        for (const item of (baseDashboardData ?? lastDashboardData)?.attention_items ?? []) {
          if (
            item.binding_id === bindingId &&
            typeof item.expected_revision === 'string' &&
            item.expected_revision.trim()
          ) {
            return item.expected_revision.trim();
          }
        }
        for (const r of readCachedTriageList()?.data ?? []) {
          if (r['binding_id'] !== bindingId) continue;
          const rev =
            typeof r['revision_fingerprint'] === 'string' ? r['revision_fingerprint'].trim() : '';
          if (rev) return rev;
        }
        for (const r of readCachedResolved(source)?.data ?? []) {
          if (r.binding_id !== bindingId) continue;
          const rev =
            typeof r.revision_fingerprint === 'string' ? r.revision_fingerprint.trim() : '';
          if (rev) return rev;
        }
        return null;
      };

      const resolveCachedBindingRevision = async (bindingId: string): Promise<string | null> => {
        const syncRev = resolveCachedBindingRevisionSync(bindingId);
        if (syncRev) return syncRev;
        const cachedItems = await loadCachedTriageList();
        for (const r of cachedItems ?? []) {
          if (r['binding_id'] !== bindingId) continue;
          const rev =
            typeof r['revision_fingerprint'] === 'string' ? r['revision_fingerprint'].trim() : '';
          if (rev) return rev;
        }
        let resolvedItems = readCachedResolved(source)?.data ?? null;
        if (!resolvedItems) {
          const oc = getOc();
          const myScope = activeScope;
          if (oc && ocMatchesScope(oc, myScope)) {
            const page = await oc.getPage<unknown>(FLYWHEEL_RESOLVED_SNAP_KEY).catch(() => null);
            const bundle = decodeBundleMap(page, myScope, isResolvedPayload);
            resolvedItems = bundle?.get(source)?.data ?? bundle?.get('all')?.data ?? null;
          }
        }
        for (const r of resolvedItems ?? []) {
          if (r.binding_id !== bindingId) continue;
          const rev =
            typeof r.revision_fingerprint === 'string' ? r.revision_fingerprint.trim() : '';
          if (rev) return rev;
        }
        return null;
      };

      const resolveBindingRevision = async (
        bindingId: string,
        action: FlywheelTriageMutation['action'],
      ): Promise<{ ok: true; revision: string } | { ok: false; error: string; reload: boolean }> => {
        const myEpoch = scopeEpoch;
        const myScope = activeScope;
        const isScopeValid = (): boolean => scopeOk(myEpoch, myScope);
        const status = action === 'reopen' ? 'all' : 'pending';
        const resp = await singleFlightGet(
          client!,
          myScope.key,
          `${FLYWHEEL_TRIAGE_PATH}?status=${status}`,
          ctx.signal,
          { safeJson: true },
        );
        if (resp.status === 401) return { ok: false, error: reset401(resp.body), reload: false };
        const body = isRecord(resp.body) ? resp.body : {};
        if (!resp.ok) {
          const msg = readErrorMessage(body, `Triage lookup HTTP ${resp.status}`);
          return { ok: false, error: msg, reload: false };
        }
        const list = triageRows(body);
        const records: Record<string, unknown>[] = [];
        let matchedRev = '';
        for (const raw of list) {
          if (!isRecord(raw)) continue;
          records.push(raw);
          if (matchedRev || raw['binding_id'] !== bindingId) continue;
          const rev =
            typeof raw['revision_fingerprint'] === 'string'
              ? raw['revision_fingerprint'].trim()
              : '';
          if (rev.length > 0) matchedRev = rev;
        }
        if (records.length > 0) {
          persistTriageList(records, status === 'all', resp.etag, myScope, isScopeValid);
        }
        if (matchedRev) return { ok: true, revision: matchedRev };
        return {
          ok: false,
          error: 'Triage item was already resolved or updated; refreshed.',
          reload: true,
        };
      };

      const isExternalTriageSync = (req: FlywheelTriageMutation): boolean => {
        const dash = baseDashboardData ?? lastDashboardData;
        if (isFlywheelExternalExecutorInData(req.executor, dash)) return true;
        const bid = req.bindingId.trim();
        if (!bid) return false;
        if (
          activeTriageDetail?.bindingId === bid &&
          (activeTriageDetail.externalExecutor ||
            isFlywheelExternalExecutorInData(activeTriageDetail.executorName, dash))
        ) {
          return true;
        }
        for (const item of dash?.attention_items ?? []) {
          if (item.binding_id === bid && isFlywheelExternalExecutorInData(item.executor_id, dash)) {
            return true;
          }
        }
        for (const rec of readCachedTriageList()?.data ?? []) {
          if (rec['binding_id'] === bid && isExternalTriageRecord(rec)) {
            return true;
          }
        }
        return false;
      };

      const isExternalTriageAsync = async (req: FlywheelTriageMutation): Promise<boolean> => {
        if (isExternalTriageSync(req)) return true;
        const bid = req.bindingId.trim();
        if (!bid) return false;
        const cachedItems = await loadCachedTriageList();
        for (const rec of cachedItems ?? []) {
          if (rec['binding_id'] === bid && isExternalTriageRecord(rec)) {
            return true;
          }
        }
        return false;
      };

      const hasOutboxExecutor = canRegisterAtHost || Boolean(client && outboxState?.registerActionExecutor);

      const enqueueOfflineTriage = async (
        req: FlywheelTriageMutation,
        knownExternal = false,
        live = false,
      ): Promise<FlywheelTriageDispatchResult> => {
        const failOfflineOneWay = (): never => {
          scheduleState({
            actionError: formatFlywheelOfflineError(req.action),
            actionErrorCode: FLYWHEEL_OFFLINE_ERROR_CODE,
          });
          flushState();
          throw new StateError(FLYWHEEL_OFFLINE_ERROR_CODE);
        };
        if (!isFlywheelOfflineQueueableTriage(req.action) || !outboxState) {
          return failOfflineOneWay();
        }
        const needsAsyncExt = req.action === 'reject' && !knownExternal && !readCachedTriageList() && Boolean(getOc());
        const external = req.action === 'reject'
          ? knownExternal || isExternalTriageSync(req) || (needsAsyncExt && (await isExternalTriageAsync(req)))
          : false;
        if (ctx.signal.aborted) return { queued: false };
        if (req.action === 'reject' && external) {
          return failOfflineOneWay();
        }
        let expectedRev =
          (typeof req.expectedRevision === 'string' ? req.expectedRevision.trim() : '')
          || resolveCachedBindingRevisionSync(req.bindingId)
          || '';
        if (!expectedRev) {
          expectedRev = (await resolveCachedBindingRevision(req.bindingId)) ?? '';
        }
        if (ctx.signal.aborted) return { queued: false };
        if (!expectedRev) {
          scheduleState({
            actionError: `Cannot queue ${req.action} offline: missing cached revision for ${req.bindingId}.`,
            actionErrorCode: 'E_INVALID_OP',
          });
          flushState();
          throw new StateError('E_INVALID_OP');
        }
        const myEpoch = scopeEpoch;
        const enqP = enqueueFlywheelTriage({
          state: outboxState,
          req: { ...req, action: req.action, expectedRevision: expectedRev },
          external,
        });
        // Flush synchronously so the optimistic Pending/Queued chip appears on frame 0 (0 ms).
        if (!lastAuthRequired) {
          scheduleState({
            queuedTriage: projectFlywheelQueuedTriage(outboxState.outbox.peek(), sharedConflictRevisions),
            actionError: null,
            actionErrorCode: null,
            triageConflict: null,
          });
          flushState();
        }
        const entry = await enqP;
        if (ctx.signal.aborted) return { queued: true, clientOpId: entry.clientOpId };
        const undoOpts: UndoFlywheelTriageOptions | undefined =
          req.action === 'defer' || req.action === 'reject'
            ? { inverse: { bindingId: req.bindingId.trim(), action: 'reopen', expectedRevision: expectedRev } }
            : undefined;
        if (undoOpts) triageUndoOpts.set(entry.clientOpId, undoOpts);
        else triageUndoOpts.delete(entry.clientOpId);
        const label = describeTriageSuccess(req.action, req.untilMs, lastDashboardData?.now_ms);
        const stillLive = live && !isMutationsOffline() && entry.status !== 'acked';
        const prevWt = dropTriageToast(entry.clientOpId);
        const cur = outboxState.outbox.peek().find((e) => e.clientOpId === entry.clientOpId);
        if (!cur || cur.status === 'acked') {
          dismissWorkingToast(prevWt);
        } else {
          const wt = showQueuedUndoToast(entry, label, {
            live: stillLive,
            ...(undoOpts ? { undoOpts } : {}),
            existing: prevWt,
          });
          if (stillLive) {
            pendingTriageToasts.set(entry.clientOpId, {
              toast: wt, label, epoch: myEpoch, ...(undoOpts ? { undoOpts } : {}),
            });
          }
        }
        return { queued: true, clientOpId: entry.clientOpId };
      };

      const dispatchTriage = async (
        req: FlywheelTriageMutation,
      ): Promise<FlywheelTriageDispatchResult> => {
        const gate = describeFlywheelTriageConfirm(
          req,
          activeTriageDetail,
          baseDashboardData ?? lastDashboardData,
        );
        const external = Boolean(gate) || isExternalTriageSync(req);
        enforceOnlineGate({ kind: 'triage', action: req.action, external }, req.action);
        if (ctx.signal.aborted) return { queued: false };
        if (isMutationsOffline()) return enqueueOfflineTriage(req, external);
        if (!client) return { queued: false };
        const key = `triage:${req.bindingId}`;
        const runConfirmed = async (): Promise<FlywheelTriageDispatchResult> => {
          const extNow = external || isExternalTriageSync(req);
          enforceOnlineGate({ kind: 'triage', action: req.action, external: extNow }, req.action);
          if (isMutationsOffline()) return enqueueOfflineTriage(req, extNow);
          if (outboxState && hasOutboxExecutor && isFlywheelOfflineQueueableTriage(req.action) && !(req.action === 'reject' && extNow)) {
            const syncRev = (typeof req.expectedRevision === 'string' ? req.expectedRevision.trim() : '')
              || resolveCachedBindingRevisionSync(req.bindingId)
              || '';
            const needsAsyncExt = req.action === 'reject' && !readCachedTriageList() && Boolean(getOc());
            const extChecked = needsAsyncExt ? await isExternalTriageAsync(req) : false;
            if (ctx.signal.aborted) return { queued: false };
            if (!extChecked) {
              let rev = syncRev || (await resolveCachedBindingRevision(req.bindingId)) || '';
              if (!rev && !ctx.signal.aborted) {
                const lookup = await resolveBindingRevision(req.bindingId, req.action);
                if (lookup.ok) rev = lookup.revision;
              }
              if (ctx.signal.aborted) return { queued: false };
              if (rev) return enqueueOfflineTriage({ ...req, expectedRevision: rev }, false, true);
            }
          }
          let sentOpId: string | undefined;
          await runMutation(key, async (token, myEpoch) => {
            const isOwn = (): boolean => liveEpoch(myEpoch);
            const dismissAction: OptimisticTriageAction | null = req.action === 'reopen' ? null : req.action;
            const matchedItem = baseDashboardData?.attention_items?.find(
              (it) => it.binding_id === req.bindingId && it.primary_action === 'accept_triage',
            );
            const shortTitle = shortFlywheelToastLabel(
              matchedItem?.title
                ?? (activeTriageDetail?.bindingId === req.bindingId ? activeTriageDetail.title : ''),
            );
            const putHide = (pending: boolean): void => {
              if (dismissAction) setBoundedTriageHide(hiddenTriage, req.bindingId, { action: dismissAction, pending, gen: ++triageMutationGen, token });
            };
            const dropOwnHide = (): void => {
              if (hiddenTriage.get(req.bindingId)?.token === token) { hiddenTriage.delete(req.bindingId); reprojectDashboard(); }
            };
            const settleOwnHide = (): void => {
              if (hiddenTriage.get(req.bindingId)?.token === token) putHide(false);
            };
            if (dismissAction) {
              const fb = captureAttentionFocus(matchedItem?.subject);
              putHide(true); reprojectDashboard(); restoreAttentionFocus(fb);
            } else flushState();
            const workingToast = openWorkingToast(
              describeTriage(req.action, true, req.untilMs, lastDashboardData?.now_ms),
              shortTitle || undefined,
            );
            let shouldReload = false;
            try {
              let expectedRev =
                typeof req.expectedRevision === 'string' ? req.expectedRevision.trim() : '';
              if (!expectedRev) {
                const lookup = await resolveBindingRevision(req.bindingId, req.action);
                if (!isOwn()) {
                  dismissWorkingToast(workingToast);
                  return;
                }
                if (!lookup.ok) {
                  if (lookup.reload) {
                    settleOwnHide();
                    settleToast(workingToast, { message: lookup.error, tone: 'neutral', durationMs: 3500 });
                    shouldReload = true;
                  } else {
                    dropOwnHide();
                    settleToast(workingToast, { message: 'Triage action failed', description: lookup.error, tone: 'danger', durationMs: 5000 });
                  }
                  scheduleState({ actionError: lookup.error, actionErrorCode: null });
                } else {
                  expectedRev = lookup.revision;
                }
              }
              if (expectedRev) {
                const clientOpId = createFlywheelClientOpId('tri');
                sentOpId = clientOpId;
                const payload: Record<string, unknown> = {
                  action: req.action,
                  expected_revision: expectedRev,
                  client_op_id: clientOpId,
                };
                if (req.executor) payload['executor'] = req.executor;
                if (typeof req.priority === 'number') payload['priority'] = req.priority;
                if (req.reason) payload['reason'] = req.reason;
                if (typeof req.untilMs === 'number') payload['until_ms'] = req.untilMs;

                const r = await postMut(buildFlywheelTriageUrl(req.bindingId), payload, myEpoch, workingToast);
                if (!r) return;
                const { resp, body } = r;
                if (resp.status === 409 && typeof body['current_revision'] === 'string') {
                  dropOwnHide();
                  scheduleState({ triageConflict: { bindingId: req.bindingId, currentRevision: body['current_revision'], title: req.bindingId, retry: req } });
                  settleToast(workingToast, { message: 'Finding changed \u2014 review update', ...(shortTitle ? { description: shortTitle } : {}), tone: 'warn', durationMs: 5000 });
                  shouldReload = true;
                } else if (!resp.ok) {
                  const msg = readErrorMessage(body, `Triage HTTP ${resp.status}`);
                  if (resp.status === 404) {
                    settleOwnHide();
                    settleToast(workingToast, { message: 'Already resolved', description: msg, tone: 'neutral', durationMs: 3500 });
                    scheduleState({ actionError: msg, actionErrorCode: null });
                    shouldReload = true;
                  } else {
                    dropOwnHide();
                    shouldReload = failToast(workingToast, resp.status, msg, 'Triage action failed', 'Finding');
                  }
                } else {
                  if (dismissAction) settleOwnHide();
                  else hiddenTriage.delete(req.bindingId);
                  scheduleState({ triageConflict: null });
                  showReceiptToast(
                    describeTriageSuccess(req.action, req.untilMs, lastDashboardData?.now_ms),
                    (body['receipt'] as FlywheelProofReceipt | undefined) ?? null,
                    workingToast,
                    shortTitle || undefined,
                  );
                  shouldReload = true;
                }
              }
            } catch (err: unknown) {
              if (catchMut(err, myEpoch, workingToast, 'Triage action failed', dropOwnHide)) throw err;
              return;
            }
            if (shouldReload && isOwn()) await invalidateAndReload();
          });
          return sentOpId ? { queued: false, clientOpId: sentOpId } : { queued: false };
        };
        if (gate) {
          const gateEpoch = scopeEpoch;
          const ok = await askConfirmGate(gate);
          if (ok && !ctx.signal.aborted && scopeEpoch === gateEpoch) return runConfirmed();
          return { queued: false };
        }
        return runConfirmed();
      };

      const executeTriage = (req: FlywheelTriageMutation): void => {
        swallowUiRejection(dispatchTriage(req));
      };

      const resolveTriageConflict = async (
        entry: FlywheelQueuedTriageEntry,
        choice: 'take-server' | 'apply-latest',
      ): Promise<void> => {
        if (ctx.signal.aborted || !outboxState) return;
        if (choice === 'take-server') {
          sharedConflictRevisions.delete(entry.clientOpId);
          if (typeof outboxState.resolveConflict === 'function') {
            await outboxState.resolveConflict(entry.clientOpId, 'take-server');
          } else {
            outboxState.dismissOp?.(entry.clientOpId);
          }
          conflictRevisionTick.value = conflictRevisionTick.peek() + 1;
          scheduleState({ triageConflict: null });
          if (!isOfflineNow()) await invalidateAndReload();
          return;
        }
        const nextRev = entry.currentRevision?.trim() ?? '';
        if (!nextRev) return;
        sharedConflictRevisions.delete(entry.clientOpId);
        if (typeof outboxState.resolveConflict === 'function') {
          await outboxState.resolveConflict(entry.clientOpId, {
            merged: [],
            payload: {
              binding_id: entry.bindingId,
              action: entry.action,
              expected_revision: nextRev,
              ...(entry.reason !== undefined ? { reason: entry.reason } : {}),
              ...(entry.untilMs !== undefined ? { until_ms: entry.untilMs } : {}),
            },
          });
          conflictRevisionTick.value = conflictRevisionTick.peek() + 1;
          scheduleState({ triageConflict: null });
          if (!isOfflineNow()) outboxState.retryNow?.();
        } else {
          outboxState.dismissOp?.(entry.clientOpId);
          conflictRevisionTick.value = conflictRevisionTick.peek() + 1;
          await dispatchTriage({
            bindingId: entry.bindingId,
            action: entry.action,
            expectedRevision: nextRev,
            ...(entry.reason !== undefined ? { reason: entry.reason } : {}),
            ...(entry.untilMs !== undefined ? { untilMs: entry.untilMs } : {}),
          });
        }
      };

      const dispatchFindingAction = async (
        req: FlywheelHealthFindingAction,
      ): Promise<FlywheelTriageDispatchResult> => {
        if (req.kind === 'bound' && req.bindingId) {
          return dispatchTriage({
            bindingId: req.bindingId,
            action: req.action,
            ...(req.expectedRevision !== undefined ? { expectedRevision: req.expectedRevision } : {}),
            ...(req.reason !== undefined ? { reason: req.reason } : {}),
            ...(req.untilMs !== undefined ? { untilMs: req.untilMs } : {}),
          });
        }
        enforceOnlineGate({ kind: 'health_finding_unbound' }, `health finding ${req.action}`);
        if (!client || ctx.signal.aborted || !req.fingerprints || req.fingerprints.length === 0) {
          return { queued: false };
        }
        const fps = [...req.fingerprints];
        const key = `finding:${req.suiteId}:${fps[0]}`;
        let sentOpId: string | undefined;
        await runMutation(key, async (token, ep) => {
          const fKeys = fps.map((fp) => `${req.suiteId}\0${fp}`);
          const writeOv = (pending: boolean, gen = ++healthMutationGen): void => {
            for (const fk of fKeys) {
              if (pending || pendingFindings.get(fk)?.token === token) {
                setBoundedEntry(pendingFindings, fk, {
                  action: req.action, pending, gen, token,
                  ...(req.untilMs !== undefined ? { untilMs: req.untilMs } : {}),
                  ...(req.reason !== undefined ? { reason: req.reason } : {}),
                });
              }
            }
          };
          writeOv(true); reprojectHealth(); flushState();
          const wt = openWorkingToast(describeTriagePending(req.action, req.untilMs, lastDashboardData?.now_ms));
          const clientOpId = (sentOpId = createFlywheelClientOpId('fnd'));
          const payload: Record<string, unknown> = {
            suite_id: req.suiteId, fingerprints: req.fingerprints, action: req.action, client_op_id: clientOpId,
            ...(req.gateId ? { gate_id: req.gateId } : {}),
            ...(typeof req.expectedVersion === 'number' ? { expected_version: req.expectedVersion } : {}),
            ...(req.reason ? { reason: req.reason } : {}),
            ...(typeof req.untilMs === 'number' ? { until_ms: req.untilMs } : {}),
          };
          await runReceiptPost(ep, wt, FLYWHEEL_HEALTH_FINDINGS_PATH, payload, {
            http: 'Health finding', fail: 'Finding action failed', noun: 'Finding',
            ok: describeTriageSuccess(req.action, req.untilMs, lastDashboardData?.now_ms),
            drop: () => {
              let any = false;
              for (const fk of fKeys) if (pendingFindings.get(fk)?.token === token) any = pendingFindings.delete(fk) || any;
              if (any) reprojectHealth();
            },
            commit: () => writeOv(false),
          });
        });
        return sentOpId ? { queued: false, clientOpId: sentOpId } : { queued: false };
      };

      const executeFindingAction = (req: FlywheelHealthFindingAction): void => {
        swallowUiRejection(dispatchFindingAction(req));
      };

      const loadResolvedTriage = async (forceFresh = false): Promise<void> => {
        if (!client || ctx.signal.aborted) return;
        if (syncScopeIfChanged(ctx.state.sync?.peek(), currentViewer())) {
          if (!lastAuthRequired && viewActive) void load({ reason: 'init', includeHealth: true });
          return;
        }
        const cache = activeCache();
        if (!cache) return;
        resolvedOpen = true;
        const prevAc = resolvedAc, ac = (resolvedAc = new AbortController()), seq = ++resolvedReqSeq;
        const ep = scopeEpoch, sc = activeScope, srcKey = source, oc = ocForScope(sc);
        const cur = (): boolean => liveEpoch(ep) && !lastAuthRequired && seq === resolvedReqSeq;
        const setR = (resolvedTriage?: readonly FlywheelResolvedTriageItem[]): void =>
          scheduleState({ ...(resolvedTriage ? { resolvedTriage } : {}), resolvedTriageLoading: false });
        const cached = forceFresh ? null : readCachedResolved(srcKey);
        if (cached) { setR(cached.data); flushState(); } else scheduleState({ resolvedTriageLoading: true });
        const readIdb = (): Promise<EtagEntry<readonly FlywheelResolvedTriageItem[]> | null> =>
          oc!.getPage<unknown>(FLYWHEEL_RESOLVED_SNAP_KEY).then((p) => decodeBundleMap(p, sc, isResolvedPayload)?.get(srcKey) ?? null, () => null);
        if (isOfflineNow()) {
          prevAc?.abort();
          const hit = !cached && !forceFresh && oc ? await readIdb() : null;
          if (!cur()) return;
          if (hit) putBounded(cache.resolved, srcKey, hit);
          setR(hit?.data);
          flushState();
          return;
        }
        let settled = false;
        if (!cached && !forceFresh && oc) {
          void readIdb().then((hit) => {
            if (hit && !settled && cur()) { putBounded(cache.resolved, srcKey, hit); setR(hit.data); }
          });
        }
        const suf = srcKey !== 'all' ? `&source=${encodeURIComponent(srcKey)}` : '';
        const go = { safeJson: true, ...(forceFresh ? { bypassInFlight: true } : {}) };
        const reqP = Promise.all(['deferred', 'rejected'].map((st) =>
          singleFlightGet(client, sc.key, `${FLYWHEEL_TRIAGE_PATH}?status=${st}${suf}`, ac.signal, go)));
        prevAc?.abort();
        try {
          const [defR, rejR] = (await reqP) as [ParsedGetResult, ParsedGetResult];
          if (defR.ok || rejR.ok || defR.status === 401 || rejR.status === 401) settled = true;
          if (!cur()) return;
          if (defR.status === 401 || rejR.status === 401) { reset401(); return; }
          const items: FlywheelResolvedTriageItem[] = [];
          for (const [resp, fb] of [[defR, 'deferred'], [rejR, 'rejected']] as const) {
            if (!resp.ok) continue;
            for (const raw of triageRows(isRecord(resp.body) ? resp.body : {})) {
              if (!isRecord(raw) || typeof raw['binding_id'] !== 'string') continue;
              items.push({
                binding_id: raw['binding_id'],
                title: asStr(raw['title']) ?? raw['binding_id'],
                triage_status: raw['triage_status'] === 'rejected' ? 'rejected' : fb,
                revision_fingerprint: asStr(raw['revision_fingerprint']),
              });
            }
          }
          if (defR.ok && rejR.ok) {
            const entry: EtagEntry<readonly FlywheelResolvedTriageItem[]> = { etag: null, fetchedAtMs: Date.now(), data: items };
            putBounded(cache.resolved, srcKey, entry);
            persistBundleEntry(getOc(), FLYWHEEL_RESOLVED_SNAP_KEY, srcKey, entry, cache.resolved, sc, isResolvedPayload, currentSeq(), () => scopeOk(ep, sc));
          }
          setR(defR.ok || rejR.ok ? items : undefined);
        } catch (err: unknown) {
          if (!cur() || isAbortError(err)) { settled = true; return; }
          setR();
        }
      };

      const dispatchPreviewDagSync = async (taskIds: readonly string[]): Promise<void> => {
        enforceOnlineGate({ kind: 'sync_dag_edges' }, 'sync_dag_edges');
        if (!client || ctx.signal.aborted || taskIds.length === 0) return;
        dagPreviewAc?.abort();
        const ac = new AbortController();
        dagPreviewAc = ac;
        const seq = ++dagPreviewReqSeq;
        const setDag = (loading: boolean, error: string | null, det?: Record<string, unknown>): void =>
          scheduleState({
            dagPreview: {
              taskIds, loading, error, cycleOk: error === null && det?.['cycle_ok'] !== false,
              proposedEdges: asArr(det?.['proposed_edges']), existingEdges: asArr(det?.['existing_edges']),
              cycleEdges: asArr(det?.['cycle_edges']), unresolvedRefs: asArr(det?.['unresolved_refs']),
              autoUnblockTaskIds: asArr(det?.['auto_unblock_task_ids']),
            },
          });
        setDag(true, null);
        try {
          const resp = await postJson(FLYWHEEL_CONTROL_PATH, {
            action: 'sync_dag_edges', task_ids: taskIds, dry_run: true, client_op_id: createFlywheelClientOpId('dag'),
          }, ac.signal);
          const body = await readJsonSafe(resp);
          if (ctx.signal.aborted || seq !== dagPreviewReqSeq) return;
          if (!resp.ok) setDag(false, readErrorMessage(body, `DAG preview HTTP ${resp.status}`));
          else setDag(false, null, asRec(body['detail']) ?? {});
        } catch (err: unknown) {
          if (!ctx.signal.aborted && seq === dagPreviewReqSeq && !isAbortError(err)) setDag(false, errText(err));
        }
      };

      const previewDagSync = (taskIds: readonly string[]): void => {
        swallowUiRejection(dispatchPreviewDagSync(taskIds));
      };

      const dispatchRunHealth = async (
        opts: { suiteId?: string; onlyDue?: boolean; force?: boolean } = {},
      ): Promise<void> => {
        enforceOnlineGate({ kind: 'health_run' }, 'health/run');
        if (!client || ctx.signal.aborted) return;
        const sid = trimStr(opts.suiteId);
        const marker = sid || (opts.onlyDue ? '__due__' : '__all__');
        if (activeHealthRuns.has(marker)) return;
        const label = sid || (opts.onlyDue ? 'due health checks' : 'health checks');
        const myEpoch = scopeEpoch;
        const token = ++mutationTokenSeq;
        activeHealthRuns.set(marker, token);
        const attItems = (baseDashboardData ?? lastDashboardData)?.attention_items ?? [];
        const targetSuites = opts.onlyDue && !opts.force
          ? []
          : sid
            ? [sid]
            : [...new Set(attItems
              .filter((it) => it.primary_action === 'run_health_suite' && Boolean(it.suite_id))
              .map((it) => it.suite_id as string))];
        const ownedSuites = targetSuites.filter((id) => !pendingHealthRuns.get(id)?.pending);
        const matched = sid
          ? attItems.find((it) => it.primary_action === 'run_health_suite' && it.suite_id === sid)
          : undefined;
        const fb = ownedSuites.length ? captureAttentionFocus(matched?.subject) : null;
        if (ownedSuites.length) {
          const gen = ++triageMutationGen;
          for (const id of ownedSuites) setBoundedEntry(pendingHealthRuns, id, { pending: true, gen, token });
        }
        const releaseRun = (): void => {
          if (activeHealthRuns.get(marker) === token) activeHealthRuns.delete(marker);
        };
        const dropOwn = (): boolean => {
          let any = false;
          for (const id of ownedSuites) {
            if (pendingHealthRuns.get(id)?.token === token) any = pendingHealthRuns.delete(id) || any;
          }
          return any;
        };
        const restore = (healthError: string | null): void => {
          const dropped = dropOwn();
          scheduleState({ healthRunningSuite: latestKey(activeHealthRuns), healthError });
          if (dropped) reprojectDashboard();
          flushState();
        };
        scheduleState({ healthRunningSuite: marker, healthError: null });
        if (ownedSuites.length) {
          reprojectDashboard();
          flushState();
          restoreAttentionFocus(fb);
        } else {
          flushState();
        }
        const wt = openWorkingToast(`Running ${label}\u2026`);
        let shouldReload = false;
        try {
          const r = await postMut(FLYWHEEL_HEALTH_RUN_PATH, {
            ...(sid ? { suite_id: sid } : {}),
            ...(opts.onlyDue ? { only_due: true } : {}),
            ...(opts.force ? { force: true } : {}),
          }, myEpoch, wt);
          releaseRun();
          if (!r) return;
          if (!r.resp.ok) {
            const msg = readErrorMessage(r.body, `Health run HTTP ${r.resp.status}`);
            const conflict = r.resp.status === 409;
            restore(msg);
            settleToast(wt, {
              message: conflict ? 'Health suite changed \u2014 refreshing' : 'Health run failed',
              description: msg,
              tone: conflict ? 'warn' : 'danger',
              durationMs: 5000,
            });
            shouldReload = conflict;
          } else {
            const hasResults = Array.isArray(r.body['results']);
            const seenResults = new Set<string>();
            const alerting = new Map<string, string>();
            if (hasResults) {
              for (const raw of r.body['results'] as unknown[]) {
                const rec = asRec(raw);
                const id = trimStr(rec?.['suite_id']);
                if (!rec || !id) continue;
                seenResults.add(id);
                const gate = baseHealthData?.suites?.find((s) => s.suite_id === id)?.gate;
                if (isHealthAlertStatus(rec['status'], rec['display_status'], gate)) {
                  const detail = trimStr(rec['error'])
                    || (trimStr(rec['display_status']).toLowerCase() === 'blocking_fail'
                      ? 'Blocking health gate failed'
                      : `Status: ${trimStr(rec['status']) || 'error'}`);
                  alerting.set(id, detail);
                }
              }
            }
            let dropped = false;
            for (const id of alerting.keys()) {
              const cur = pendingHealthRuns.get(id);
              if (cur && !cur.pending) dropped = pendingHealthRuns.delete(id) || dropped;
            }
            if (ownedSuites.length) {
              const gen = ++triageMutationGen;
              const healthGen = ++healthMutationGen;
              const expiresAtMs = Date.now() + OPTIMISTIC_HEALTH_CLEAR_TTL_MS;
              for (const id of ownedSuites) {
                if (pendingHealthRuns.get(id)?.token !== token) continue;
                if (alerting.has(id)) {
                  pendingHealthRuns.delete(id);
                  dropped = true;
                } else if (hasResults && seenResults.has(id)) {
                  setBoundedEntry(pendingHealthRuns, id, { pending: false, gen, healthGen, expiresAtMs, token });
                } else {
                  setBoundedEntry(pendingHealthRuns, id, { pending: false, gen, token });
                }
              }
            }
            scheduleState({ healthRunningSuite: latestKey(activeHealthRuns) });
            if (dropped) { reprojectDashboard(); flushState(); }
            if (alerting.size > 0) {
              const [firstId, firstDetail] = alerting.entries().next().value as [string, string];
              settleToast(wt, {
                message: alerting.size === 1
                  ? `${firstId} needs attention`
                  : `${alerting.size} health suites need attention`,
                description: shortFlywheelToastLabel(
                  alerting.size === 1 ? firstDetail : `${firstId}: ${firstDetail}`,
                  120,
                ),
                tone: 'danger',
                durationMs: 5000,
              });
            } else {
              settleToast(wt, { message: `Finished ${label}`, tone: 'ok', durationMs: 3000 });
            }
            shouldReload = true;
          }
        } catch (err: unknown) {
          releaseRun();
          catchMut(err, myEpoch, wt, 'Health run failed', () => restore(isAbortError(err) ? null : errText(err)));
          return;
        } finally {
          releaseRun();
        }
        if (shouldReload && liveEpoch(myEpoch)) await invalidateAndReload();
      };

      const sseScheduler = createCoalescedScheduler(
        () => {
          sseScheduled = false;
          if (ctx.signal.aborted) return;
          if (isHidden()) {
            deferredWhileHidden = true;
            return;
          }
          if (isOfflineNow() || lastAuthRequired) return;
          void load({ reason: 'sse', includeHealth: true });
        },
        { debounceMs: FLYWHEEL_SSE_DEBOUNCE_MS, minIntervalMs: FLYWHEEL_SSE_MIN_INTERVAL_MS },
      );

      const runResume = async (): Promise<void> => {
        if (ctx.signal.aborted || isHidden() || isOfflineNow() || lastAuthRequired) return;
        deferredWhileHidden = false;
        sseScheduled = false;
        sseScheduler.cancel();
        outboxState?.retryNow?.();
        await load({ reason: 'resume', includeHealth: true });
      };

      const resumeScheduler = createCoalescedScheduler(
        () => {
          void runResume();
        },
        {
          debounceMs: FLYWHEEL_RESUME_DEBOUNCE_MS,
          minIntervalMs: FLYWHEEL_RESUME_MIN_INTERVAL_MS,
        },
      );

      const purgeOffline = async (opts?: { readonly wipeState?: boolean }): Promise<void> => {
        sseScheduled = false;
        sseScheduler.cancel();
        resumeScheduler.cancel();
        await purgeFlywheelOfflineState({
          cache: getOc(),
          state: outboxState,
          ...(opts?.wipeState && host?.storage ? { storage: host.storage } : {}),
          ...(opts?.wipeState !== undefined ? { wipeState: opts.wipeState } : {}),
          onClearMemory: () => resetForScopeOrAuth({ error: null, loading: false }),
        });
      };

      const openFlywheelSearch = (): void => {
        if (!requestPageSearch({ scopeRoot: view })) {
          view.focusInlineSearch();
        }
      };

      view.setCallbacks({
        onSelectWindow(next) {
          if (next === windowId) return;
          windowId = next;
          pushParams({ window: next });
          void load({ reason: 'user', includeHealth: false });
        },
        onSelectExecutor(next) {
          const norm = normalizeFlywheelFacet(next);
          if (norm === executor) return;
          executor = norm;
          syncUnfilteredCount();
          pushParams({ executor: norm === 'all' ? '' : norm }, norm === 'all');
          void load({ reason: 'user', includeHealth: false });
        },
        onSelectSource(next) {
          const norm = normalizeFlywheelFacet(next);
          if (norm === source) return;
          source = norm;
          syncUnfilteredCount();
          pushParams({ source: norm === 'all' ? '' : norm, scope: '' }, norm === 'all');
          void load({ reason: 'user', includeHealth: false });
        },
        onResetFilters() {
          if (executor === 'all' && source === 'all') return;
          executor = 'all';
          source = 'all';
          syncUnfilteredCount();
          pushParams({ executor: '', source: '', scope: '' }, true);
          void load({ reason: 'user', includeHealth: false });
        },
        onRefresh() {
          if (!host?.platform && typeof win?.navigator?.onLine === 'boolean') {
            networkOnlineSig.value = win.navigator.onLine;
          }
          if (!isOfflineNow()) outboxState?.retryNow?.();
          void load({ reason: 'user', includeHealth: true });
          if (activeDrawer?.kind === 'task') void loadTaskDetail(activeDrawer.id);
          else if (activeDrawer?.kind === 'triage') void loadTriageDetail(activeDrawer.id);
        },
        onControl: executeControl,
        onTriage: executeTriage,
        onTriageFinding: executeFindingAction,
        onUndoQueuedTriage(clientOpId) {
          swallowUiRejection(undoQueued(clientOpId, triageUndoOpts.get(clientOpId)));
        },
        onDismissQueuedTriage(clientOpId) {
          if (ctx.signal.aborted || !outboxState) return;
          sharedConflictRevisions.delete(clientOpId);
          outboxState.dismissOp?.(clientOpId);
          conflictRevisionTick.value = conflictRevisionTick.peek() + 1;
        },
        onResolveTriageConflict(entry, choice) {
          swallowUiRejection(resolveTriageConflict(entry, choice));
        },
        onOpenResolvedTriage() {
          void loadResolvedTriage();
        },
        onPreviewDagSync: previewDagSync,
        onSectionChange(next) {
          section = next;
          pushParams({ section: next });
        },
        onDrawerChange(next) {
          if (sameFlywheelDrawerTarget(activeDrawer, next)) return;
          activeDrawer = next;
          if (next) focusParam = '';
          const hadDrawerParam = Boolean(trimStr(ctx.params.peek()['drawer']));
          pushParams({
            focus: serializeFlywheelDrawerTarget(next),
            ...(hadDrawerParam ? { drawer: '' } : {}),
          });
          hydrateDrawerTarget(next, { skipSuiteIfFull: true });
        },
        onRequestSearch: openFlywheelSearch,
        onRunHealth(opts) {
          swallowUiRejection(dispatchRunHealth(opts));
        },
        onLoadFullHealth() {
          if (syncScopeIfChanged(ctx.state.sync?.peek(), currentViewer())) {
            if (!lastAuthRequired && viewActive) void load({ reason: 'init', includeHealth: true });
            return;
          }
          void loadHealth('user', true);
        },
        onNavigate(url) {
          const qs = new URLSearchParams(url.split('?')[1] ?? '');
          const next: Record<string, string> = {};
          qs.forEach((v, k) => {
            next[k] = v;
          });
          if (next['view'] === 'tasks' && next['tab'] === 'pipeline' && (!isTasksViewAvailable(doc) || !host?.navigate)) {
            scheduleState({ actionError: FLYWHEEL_PIPELINE_MOVED_MSG, actionErrorCode: null });
            return;
          }
          if (host?.navigate) host.navigate(next);
          else if (win) win.location.assign(url);
        },
      });

      if (pf && client) {
        const pfAllowed = (): boolean =>
          !ctx.signal.aborted && viewActive && !lastAuthRequired && !isOfflineNow() && !doc.hidden && doc.visibilityState !== 'hidden';
        const pfArm = (target: EventTarget | null, source: PrefetchIntentSource, src?: 'pointer' | 'focus'): void => {
          const t = pfAllowed() ? resolveFlywheelPrefetchTarget(target, view) : null;
          if (!t || (t.kind === 'health' && healthWantFull && readCachedHealth(true))
            || (t.kind === 'task' && activeDrawer?.kind === 'task' && t.url === buildFlywheelTaskDetailUrl(activeDrawer.id))
            || (t.kind === 'triage' && activeDrawer?.kind === 'triage')) {
            if (src) pfCancelSrc(src);
            return;
          }
          if (src) {
            const prev = pfBySrc.get(src);
            if (prev && prev !== t.url) pfCancelSrc(src);
            else if (prev === t.url && pfOwned.has(t.url)) return;
          } else {
            pfPromoted = t.url;
          }
          const ep = scopeEpoch, sc = activeScope, hGen = healthMutationGen;
          const ok = pf.intent(t.url, async (pCtx) => {
            try {
              if (!pfAllowed() || !scopeOk(ep, sc)) return;
              const cur = t.kind === 'health' ? readCachedHealth(true) : null;
              const resp = await singleFlightGet(client, sc.key, t.url, pCtx.signal, {
                ...(t.kind === 'health' ? { etag: cur?.etag ?? null, fallback: cur } : { safeJson: true }),
                fetch: async (p, i) => {
                  const r = await pCtx.fetch(p, i);
                  // @imp/core/prefetch aborts pCtx.signal before returning a 401 Response.
                  if (r.status === 401 && scopeOk(ep, sc)) reset401({});
                  return r;
                },
                onPromote: () => pfConsume(t.url),
              });
              if (pCtx.signal.aborted || !scopeOk(ep, sc)) return;
              if (resp.status === 401) { reset401(resp.body); return; }
              if (t.kind === 'health' && resp.ok && hGen >= healthMutationGen && isHealthPayload(resp.body)) {
                const c = getCache();
                if (c) c.healthFull = { etag: resp.etag, fetchedAtMs: Date.now(), data: resp.body };
              } else if (t.kind === 'triage' && resp.ok && isRecord(resp.body)) {
                persistTriageList(triageRows(resp.body).filter(isRecord), true, resp.etag, sc, () => scopeOk(ep, sc));
              }
            } finally {
              pfOwned.delete(t.url);
              if (pfPromoted === t.url) pfPromoted = '';
            }
          }, { source, domain: t.domain });
          if (ok) { pfOwned.add(t.url); if (src) pfBySrc.set(src, t.url); }
          else if (!src && pfPromoted === t.url) pfPromoted = '';
        };
        const pfLeave = (ev: Event, src: 'pointer' | 'focus'): void => {
          const cur = resolveFlywheelPrefetchTarget(ev.target, view);
          if (!cur) return;
          const rel = (ev as { readonly relatedTarget?: EventTarget | null }).relatedTarget ?? null;
          if (resolveFlywheelPrefetchTarget(rel, view)?.url !== cur.url) pfCancelSrc(src);
        };
        if (typeof view.addEventListener === 'function') {
          const lo = { passive: true, signal: ctx.signal };
          view.addEventListener('pointerover', (ev) => { if ((ev as Partial<PointerEvent>).pointerType !== 'touch') pfArm(ev.target, 'hover', 'pointer'); }, lo);
          view.addEventListener('pointerout', (ev) => pfLeave(ev, 'pointer'), lo);
          view.addEventListener('pointerleave', () => pfCancelSrc('pointer'), lo);
          view.addEventListener('pointerdown', (ev) => {
            const btn = (ev as Partial<PointerEvent>).button;
            if (btn === undefined || btn === 0) pfArm(ev.target, 'pointerdown');
          }, lo);
          view.addEventListener('focusin', (ev) => pfArm(ev.target, 'keyboard', 'focus'), lo);
          view.addEventListener('focusout', (ev) => pfLeave(ev, 'focus'), lo);
          view.addEventListener('click', (ev) => {
            const el = (ev.target as { closest?: (s: string) => HTMLElement | null } | null)?.closest?.('[data-suite-tab],[data-health-filter]');
            if (el && view.contains(el)) pfConsume(buildFlywheelHealthUrl(true));
          }, lo);
        }
        doc.addEventListener?.('visibilitychange', () => { if (doc.hidden || doc.visibilityState === 'hidden') pfCancel(); }, { signal: ctx.signal });
      }

      // Seed callbacks and synchronous L1 peekPage state before connecting so frame 0 paints
      // cached content (or a quiet cold slot) with zero skeleton/loading/empty-card flash.
      const initUrl = buildFlywheelDashboardUrl(windowId, executor, source, localTzOffsetMin());
      const initDash = !lastAuthRequired && client ? readCachedDash(initUrl) : null;
      const initHealth =
        !lastAuthRequired && client
          ? (healthWantFull ? (readCachedHealth(true) ?? readCachedHealth(false)) : readCachedHealth(false))
          : null;
      if (initDash) {
        hasData = true;
        baseDashboardData = initDash.data;
        lastDashboardData = initDash.data;
        if (executor === 'all' && source === 'all') updateSharedBadgeFromData(initDash.data);
      }
      if (initHealth) {
        hasHealth = true;
        baseHealthData = initHealth.data;
      }
      const initSyncedAt = readLastSyncedAt();
      view.setState({
        windowId,
        executor,
        source,
        section,
        drawerDocked,
        mobileLayout,
        canQueueOfflineTriage,
        offline: lastOffline,
        connectionState: lastConn,
        ...(initSyncedAt !== null ? { lastSyncedAtMs: initSyncedAt } : {}),
        ...(activeDrawer ? { drawerTarget: activeDrawer } : {}),
        ...(focusParam ? { focusTarget: focusParam } : {}),
        ...(lastAuthRequired
          ? {
              data: null,
              health: null,
              loading: false,
              loadingVisible: false,
              revalidating: false,
              error: SIGN_IN_REQUIRED_MSG,
            }
          : !client
            ? {
                loading: false,
                loadingVisible: false,
                revalidating: false,
                error: 'Flywheel client unavailable.',
              }
            : initDash
              ? {
                  data: initDash.data,
                  fetchedAtMs: initDash.fetchedAtMs,
                  fromCache: true,
                  loading: false,
                  loadingVisible: false,
                  revalidating: !isOfflineNow(),
                  revalidatingVisible: false,
                }
              : {
                  loading: true,
                  loadingVisible: false,
                  revalidating: false,
                }),
        ...(initHealth
          ? {
              health: initHealth.data,
              healthUnavailable: false,
              healthError: null,
              healthLoadingVisible: false,
            }
          : { healthLoadingVisible: false }),
      });
      root.replaceChildren(view);
      if (initDash || initHealth) scrollToFocusIfReady();

      const unsubParams = ctx.params.subscribe((p) => {
        lastParamSelfId = trimStr(p['selfId']);
        const scopeChanged = syncScopeIfChanged(ctx.state.sync?.peek(), currentViewer());
        if (typeof p['view'] === 'string' && p['view'] !== 'flywheel') {
          viewActive = false;
          pfCancel();
          lastRedirectSig = '';
          if (scopeChanged) needsReloadOnActivate = true;
          view.closeFilters();
          return;
        }
        const wasInactive = !viewActive;
        viewActive = true;
        const rawFoc = trimStr(p['focus']);
        const rawDrw = readLegacyDrawerParam(p);
        if (handlePipelineRedirect(p, rawDrw)) {
          if (scopeChanged || (wasInactive && needsReloadOnActivate)) needsReloadOnActivate = true;
          return;
        }
        const nw = normalizeFlywheelWindow(p['window']);
        const ne = parseExecutor(p);
        const ns = parseSource(p);
        const nsec = normalizeFlywheelSection(p['section'], p['tab']);
        const ndrawer = parseFlywheelDrawerTarget(rawFoc || rawDrw);
        const nfoc = ndrawer ? '' : rawFoc;
        const drawerChanged = !sameFlywheelDrawerTarget(activeDrawer, ndrawer);
        if (drawerChanged) {
          activeDrawer = ndrawer;
          hydrateDrawerTarget(ndrawer, { skipSuiteIfFull: true });
        }
        if (nsec !== section || nfoc || drawerChanged) {
          section = nsec;
          if (nfoc) focusParam = nfoc;
          scheduleState({
            section,
            ...(drawerChanged ? { drawerTarget: ndrawer } : {}),
            ...(nfoc ? { focusTarget: nfoc } : {}),
          });
        }
        const mustReinit = scopeChanged || (wasInactive && needsReloadOnActivate);
        if (mustReinit) {
          needsReloadOnActivate = false;
          windowId = nw;
          executor = ne;
          source = ns;
          syncUnfilteredCount();
          if (!lastAuthRequired) {
            if (activeDrawer?.kind === 'suite') healthWantFull = true;
            void load({ reason: 'init', includeHealth: true });
            if (!drawerChanged && activeDrawer && activeDrawer.kind !== 'suite') {
              hydrateDrawerTarget(activeDrawer);
            }
          }
          return;
        }
        if (nw !== windowId || ne !== executor || ns !== source) {
          windowId = nw;
          executor = ne;
          source = ns;
          syncUnfilteredCount();
          void load({ reason: 'user', includeHealth: !healthLoaded && !healthInFlight });
        }
      });

      const isViewActive = (): boolean => {
        if (ctx.signal.aborted || !view.isConnected) return false;
        const curView = ctx.params.peek()['view'];
        if (typeof curView === 'string' && curView !== 'flywheel') return false;
        for (let el: HTMLElement | null = view; el; el = el.parentElement) {
          if (el.hidden || el.hasAttribute('hidden')) return false;
        }
        return true;
      };

      const isOmniboxSearchOpen = (): boolean =>
        Boolean(
          doc.querySelector?.('imp-omnibox[data-page-search], imp-omnibox[open]') ||
            doc.activeElement?.closest?.('imp-omnibox'),
        );

      // Protect `<input>`/`<textarea>` editing and armed double-tap / nested popovers before a
      // modal `<imp-drawer>` consumes `Escape` (always yielding to `<imp-confirm-gate>` dialogs).
      registerEscapePreemptor(() => {
        if (!isViewActive() || confirmOpen) return false;
        const top = getTopFocusLayer(doc);
        if (top === 'confirm' || top === 'modal') return false;
        const openSel = view.querySelector?.('imp-select[open]') as { hide?: () => void } | null;
        if (openSel && typeof openSel.hide === 'function') {
          openSel.hide();
          return true;
        }
        const active = doc.activeElement;
        if (
          view.drawerOpen &&
          active instanceof HTMLElement &&
          view.contains(active) &&
          isEditableElement(active)
        ) {
          active.blur();
          return true;
        }
        if (view.disarmPendingConfirm()) return true;
        return false;
      }, ctx.signal);

      // Step `Escape` for the docked drawer (which stays in the base focus layer) before the shell's
      // page-level `unwindParams` `goBack()` handler pops `navStack`, while always yielding to any
      // open overlay (`<imp-confirm-gate>`, modal, popover, menu, select, or `<imp-omnibox>`).
      const ignoreKey = (ev: KeyboardEvent): boolean =>
        ev.defaultPrevented || ev.isComposing || ev.keyCode === 229 || ev.metaKey || ev.ctrlKey || ev.altKey || ev.shiftKey || !isViewActive() || confirmOpen;
      const onEscapeCapture = (ev: KeyboardEvent): void => {
        if (ev.key !== 'Escape' || ignoreKey(ev) || hasOpenOverlay(doc) || isOmniboxSearchOpen()) return;
        const top = getTopFocusLayer(doc);
        if (top !== 'base' && top !== 'pane') return;
        if (view.querySelector?.('imp-select[open]')) return;
        const active = doc.activeElement;
        if (
          view.drawerOpen &&
          active instanceof HTMLElement &&
          view.contains(active) &&
          isEditableElement(active)
        ) {
          active.blur();
          ev.preventDefault();
          return;
        }
        if (!isEditableElement(active) && view.stepEscape({ overlayOnly: true })) {
          ev.preventDefault();
        }
      };
      doc.addEventListener?.('keydown', onEscapeCapture, true);

      const onKeyDown = (ev: KeyboardEvent): void => {
        if (ignoreKey(ev)) return;
        const top = getTopFocusLayer(doc);
        if (top === 'confirm' || top === 'modal') return;
        const active = doc.activeElement;
        if (isEditableElement(active) || isOmniboxSearchOpen()) return;

        if (ev.key === 'Escape') {
          if (view.querySelector?.('imp-select[open]')) return;
          if (top === 'base' || top === 'pane' || top === 'popover' || top === 'drawer') {
            if (view.stepEscape()) {
              ev.preventDefault();
              ev.stopPropagation();
            }
          }
          return;
        }

        // Tier-2 row activation is suspended while any popover or modal drawer is open.
        if (top !== 'base' && top !== 'pane') return;

        if (ev.key === 'Enter') {
          const onNavRow =
            active === null ||
            active === doc.body ||
            active === doc.documentElement ||
            active === view ||
            (active instanceof HTMLElement &&
              Boolean(active.dataset['fwNav']) &&
              active.tagName !== 'BUTTON' &&
              active.tagName !== 'A');
          if (onNavRow && view.activateRowCursor()) ev.preventDefault();
        }
      };
      doc.addEventListener?.('keydown', onKeyDown);

      // Remappable chords live in plugins/flywheel/plugin.toml [[ui.shortcuts]] over the shared Workbench KeyEngine.
      const registerFwCmd =
        typeof host?.registerCommand === 'function'
          ? (spec: CommandSpec): void => { host.registerCommand!(spec, ctx.signal); }
          : typeof ctx.registerCommand === 'function'
            ? (spec: CommandSpec): void => { ctx.registerCommand(spec); }
            : null;
      if (registerFwCmd) {
        const fwCmds: ReadonlyArray<readonly [string, string, string, DoorClass, Capability, () => boolean]> = [
          ['flywheel.cursor.next', 'Flywheel: Next row', 'Move cursor to the next visible Flywheel row.', 'read', 'ui.navigate', () => view.moveRowCursor(1)],
          ['flywheel.cursor.prev', 'Flywheel: Previous row', 'Move cursor to the previous visible Flywheel row.', 'read', 'ui.navigate', () => view.moveRowCursor(-1)],
          ['flywheel.run_or_refresh', 'Flywheel: Run or refresh', 'Re-run the focused health suite or refresh Flywheel.', 'two-way', 'plugin.action:flywheel', () => view.runFocusedOrRefresh()],
          ['flywheel.search', 'Flywheel: Search', 'Open page-scoped Flywheel search.', 'read', 'ui.navigate', () => { openFlywheelSearch(); return true; }],
        ];
        for (const [id, title, description, door, cap, fn] of fwCmds) {
          registerFwCmd({
            id,
            title,
            description,
            category: 'Flywheel',
            door,
            capabilities: [cap],
            run: (_args: Record<string, unknown>, cmdCtx?: CommandContext) => {
              if (ctx.signal.aborted || !isViewActive() || confirmOpen) return { value: false };
              if (cmdCtx?.source === 'keyboard') {
                const top = getTopFocusLayer(doc);
                if (top !== 'base' && top !== 'pane') return { value: false };
                const t = cmdCtx.target ?? doc.activeElement;
                if (
                  isEditableElement(t) ||
                  isEditableElement(doc.activeElement) ||
                  isRovingTypeaheadActive(t) ||
                  isOmniboxSearchOpen() ||
                  hasOpenOverlay(doc) ||
                  t?.closest?.('imp-omnibox, imp-composer, imp-filter-box, imp-select, [data-focus-capture]:not([data-focus-capture="false"])') ||
                  doc.querySelector?.('imp-dialog[open], imp-confirm-gate[open], imp-popover[open]:not([data-hud]), imp-menu[open], imp-select[open], imp-sheet[open], imp-drawer[open]:not([pin="docked"]), dialog[open]')
                ) {
                  return { value: false };
                }
              }
              return { value: fn() };
            },
          });
        }
      }
      const syncShortcutHints = (): void => {
        const btn = view.querySelector?.<HTMLButtonElement>('button[data-action="refresh"]');
        if (!btn) return;
        const ke = host?.keyEngine;
        const chord = ke?.chordsFor('flywheel.run_or_refresh')[0] ?? '';
        const next = chord && ke ? `Refresh Flywheel (${ke.formatChord(chord)})` : 'Refresh Flywheel';
        if (btn.title !== next) btn.title = next;
      };
      syncShortcutHints();
      doc.addEventListener?.('imp-workbench-keymap', syncShortcutHints);

      const onResize = (): void => {
        if (ctx.signal.aborted) return;
        const nextDocked = computeDrawerDocked();
        const nextMobile = computeMobileLayout();
        if (nextDocked !== drawerDocked || nextMobile !== mobileLayout) {
          drawerDocked = nextDocked;
          mobileLayout = nextMobile;
          view.setState({ drawerDocked: nextDocked, mobileLayout: nextMobile });
        }
      };
      win?.addEventListener?.('resize', onResize, { passive: true });

      const reinitActiveView = (): void => {
        if (activeDrawer?.kind === 'suite') healthWantFull = true;
        void load({ reason: 'init', includeHealth: true });
        if (activeDrawer && activeDrawer.kind !== 'suite') {
          hydrateDrawerTarget(activeDrawer);
        }
      };
      const onOutboxEvent = (): void => {
        if (ctx.signal.aborted) return;
        conflictRevisionTick.value = conflictRevisionTick.peek() + 1;
        if (!isOfflineNow()) void invalidateAndReload();
      };
      const outboxListener: OutboxListener = {
        onCommitted(entry, body) {
          if (ctx.signal.aborted) return;
          const pt = pendingTriageToasts.get(entry.clientOpId);
          if (pt) {
            pendingTriageToasts.delete(entry.clientOpId);
            if (liveEpoch(pt.epoch)) {
              showReceiptToast(pt.label, (body['receipt'] as FlywheelProofReceipt | undefined) ?? null, pt.toast);
            } else {
              dismissWorkingToast(pt.toast);
            }
          }
          const bid = typeof entry.action?.payload['binding_id'] === 'string' ? entry.action.payload['binding_id'] : '';
          const act = entry.action?.payload['action'];
          if (bid && (act === 'defer' || act === 'reject')) {
            setBoundedTriageHide(hiddenTriage, bid, { action: act, pending: false, gen: ++triageMutationGen, token: ++mutationTokenSeq });
            reprojectDashboard();
          } else if (bid && act === 'reopen') {
            hiddenTriage.delete(bid);
          }
          triageUndoOpts.delete(entry.clientOpId);
          onOutboxEvent();
        },
        onConflict(entry) {
          if (ctx.signal.aborted) return;
          const pt = pendingTriageToasts.get(entry.clientOpId);
          if (pt) {
            pendingTriageToasts.delete(entry.clientOpId);
            if (liveEpoch(pt.epoch)) {
              settleToast(pt.toast, { message: 'Finding changed \u2014 review update', tone: 'warn', durationMs: 5000 });
            } else {
              dismissWorkingToast(pt.toast);
            }
          }
          triageUndoOpts.delete(entry.clientOpId);
          onOutboxEvent();
        },
      };
      outboxListeners.add(outboxListener);
      offlineProbes.add(isOfflineNow);
      const stopLocalExecutor =
        !canRegisterAtHost && client && outboxState?.registerActionExecutor
          ? registerFlywheelOutboxExecutor({
              state: outboxState,
              client,
              isOffline: isOfflineNow,
              onCommitted: dispatchCommitted,
              onConflict: dispatchConflict,
              signal: ctx.signal,
            })
          : null;

      const stopOutbox = outboxState
        ? effect(() => {
            void conflictRevisionTick.value;
            const entries = outboxState.outbox.value;
            const off = entries.length > 0 ? connSig.value !== 'live' : false;
            if (pendingTriageToasts.size > 0) {
              for (const [opId, pt] of [...pendingTriageToasts]) {
                if (!liveEpoch(pt.epoch)) {
                  pendingTriageToasts.delete(opId);
                  dismissWorkingToast(pt.toast);
                  continue;
                }
                const hit = entries.find((e) => e.clientOpId === opId);
                if (hit && (hit.status === 'inflight' || hit.attempts > 0 || hit.needsProbe)) pt.sent = true;
                if (!hit || hit.status === 'acked') {
                  pendingTriageToasts.delete(opId);
                  if (hit?.status === 'acked' || (pt.sent && !isOfflineNow())) {
                    untrack(() => {
                      settleToast(pt.toast, { message: pt.label, tone: 'ok', durationMs: 3000 });
                      if (!isOfflineNow()) void invalidateAndReload();
                    });
                  } else dismissWorkingToast(pt.toast);
                  triageUndoOpts.delete(opId);
                } else if (hit.status === 'failed' || hit.status === 'unknown') {
                  pendingTriageToasts.delete(opId);
                  settleToast(pt.toast, {
                    message: hit.status === 'unknown' ? 'Needs review' : 'Triage action failed',
                    ...(hit.error?.message ? { description: hit.error.message } : {}),
                    tone: hit.status === 'unknown' ? 'warn' : 'danger',
                    durationMs: 5000,
                  });
                  triageUndoOpts.delete(opId);
                } else if (!pt.parked && hit.status === 'queued' && (off || hit.attempts > 0 || hit.needsProbe)) {
                  pt.parked = true;
                  pt.toast = showQueuedUndoToast(hit, pt.label, {
                    live: false,
                    ...(pt.undoOpts ? { undoOpts: pt.undoOpts } : {}),
                    existing: pt.toast,
                  });
                }
              }
            }
            if (lastAuthRequired) return;
            const projected = projectFlywheelQueuedTriage(entries, sharedConflictRevisions);
            scheduleState({ queuedTriage: projected });
          })
        : null;

      const stopOffline = effect(() => {
        const st = ctx.state.sync?.value;
        const conn = connSig.value;
        const authReq = isSyncAuthRequired(st);
        const off = conn !== 'live';
        const storeEpoch = st?.storeEpoch ?? 0;
        if (authReq !== lastAuthRequired) {
          lastAuthRequired = authReq;
          if (authReq) pfCancel();
          if (pf && !pfShared) pf.setAuthState(authReq ? 'expired' : 'authenticated');
          lastConn = conn;
          lastOffline = off;
          seenStoreEpoch = storeEpoch;
          lastOfflineSyncedAt = null;
          if (authReq) {
            const nextViewer = currentViewer();
            const nextScope = resolveFlywheelScope(
              client,
              getOc(),
              st,
              host?.getStoreId,
              nextViewer,
            );
            const principalChanged = hasPrincipalChanged(nextViewer, nextScope);
            activeViewer = nextViewer;
            activeScope = nextScope;
            sseScheduled = false;
            sseScheduler.cancel();
            resumeScheduler.cancel();
            resetForScopeOrAuth({
              error: SIGN_IN_REQUIRED_MSG,
              loading: false,
              notifyOcAuth: true,
              ...(principalChanged ? { purgeOutbox: true } : {}),
            });
            return;
          }
          const nextViewer = currentViewer();
          const nextScope = resolveFlywheelScope(
            client,
            getOc(),
            st,
            host?.getStoreId,
            nextViewer,
          );
          const principalChanged = hasPrincipalChanged(nextViewer, nextScope);
          syncScopeIfChanged(st, nextViewer);
          scheduleState({
            offline: off,
            connectionState: conn,
            error: null,
            ...(!principalChanged && outboxState
              ? {
                  queuedTriage: projectFlywheelQueuedTriage(
                    outboxState.outbox.peek(),
                    sharedConflictRevisions,
                  ),
                }
              : {}),
          });
          if (!principalChanged && conn === 'live') outboxState?.retryNow?.();
          if (viewActive) reinitActiveView();
          else needsReloadOnActivate = true;
          return;
        }
        const scopeChanged = syncScopeIfChanged(st, currentViewer());
        if (scopeChanged || storeEpoch !== seenStoreEpoch) {
          lastConn = conn;
          lastOffline = off;
          seenStoreEpoch = storeEpoch;
          lastOfflineSyncedAt = null;
          if (!scopeChanged) {
            resetForScopeOrAuth({
              error: lastAuthRequired ? SIGN_IN_REQUIRED_MSG : null,
              loading: !lastAuthRequired,
            });
          }
          if (!lastAuthRequired) {
            if (viewActive) reinitActiveView();
            else needsReloadOnActivate = true;
          }
          return;
        }
        if (conn !== lastConn || off !== lastOffline) {
          const prev = lastConn;
          lastConn = conn;
          lastOffline = off;
          const syncedAt = readLastSyncedAt();
          lastOfflineSyncedAt = syncedAt;
          scheduleState({
            offline: off,
            connectionState: conn,
            ...(syncedAt !== null ? { lastSyncedAtMs: syncedAt } : {}),
          });
          if (
            conn === 'live' &&
            (prev === 'offline' || prev === 'reconnecting') &&
            !isHidden() &&
            !lastAuthRequired
          ) {
            outboxState?.retryNow?.();
            resumeScheduler.trigger();
          }
        } else if (st?.phase === 'offline') {
          const syncedAt = readLastSyncedAt();
          if (syncedAt !== null && syncedAt !== lastOfflineSyncedAt) {
            lastOfflineSyncedAt = syncedAt;
            scheduleState({ lastSyncedAtMs: syncedAt });
          }
        }
      });
      const triggerSseRefresh = (): void => {
        if (lastAuthRequired) return;
        if (isHidden()) {
          deferredWhileHidden = true;
          return;
        }
        if (isOfflineNow()) return;
        sseScheduled = true;
        sseScheduler.trigger();
      };
      const stopScopedDelta =
        ctx.subscribeScopedDelta?.(
          FLYWHEEL_SCOPED_DELTA_FILTER,
          () => {
            if (!ctx.signal.aborted) triggerSseRefresh();
          },
          ctx.signal,
        ) ?? null;

      const unsubPurge = onCrossTabPurge((target) => {
        if (ctx.signal.aborted) return;
        const oc = getOc();
        if (
          !purgeTargetMatchesFlywheel(target, {
            instanceId: activeScope.instanceId,
            dbName: oc?.partition?.dbName ?? '',
          })
        ) {
          return;
        }
        resumeScheduler.cancel();
        resetForScopeOrAuth({ error: SIGN_IN_REQUIRED_MSG, loading: false });
        void purgeFlywheelSnapshots(oc);
      }, ctx.signal);

      const platform =
        host?.platform ?? createPlatformAdapter({ window: win ?? null, document: doc });
      const pauseSchedulers = (): void => {
        if (sseScheduled) { sseScheduled = false; sseScheduler.cancel(); deferredWhileHidden = true; }
        resumeScheduler.cancel();
      };
      const unsubPause = platform.lifecycle.onPause(() => { if (!ctx.signal.aborted) pauseSchedulers(); });
      const unsubResume = platform.lifecycle.onResume((info) => {
        if (ctx.signal.aborted || isHidden() || isOfflineNow() || lastAuthRequired) return;
        if (
          platform.kind !== 'web' ||
          Boolean(host?.platform) ||
          deferredWhileHidden ||
          info.hiddenMs > 0
        ) {
          resumeScheduler.trigger();
        }
      });
      const unsubNetwork = platform.lifecycle.onNetworkChange((online) => {
        if (ctx.signal.aborted) return;
        networkOnlineSig.value = online;
      });

      const onVisibilityChange = (): void => {
        if (ctx.signal.aborted) return;
        if (isHidden()) { pauseSchedulers(); return; }
        if (deferredWhileHidden && !lastAuthRequired && !isOfflineNow()) {
          deferredWhileHidden = false;
          resumeScheduler.trigger();
        }
      };
      const onTriageSync = (ev: Event): void => {
        if (ctx.signal.aborted || lastAuthRequired) return;
        const s = parseTriageSync(ev, activeScope.storeId);
        if (!s) return;
        if (s.kind === 'pending' || s.kind === 'resolved') {
          setBoundedTriageHide(hiddenTriage, s.id, { action: s.action, pending: s.kind === 'pending', gen: ++triageMutationGen, token: ++mutationTokenSeq });
          reprojectDashboard();
        } else if ((s.kind === 'rollback' || s.kind === 'reopened') && hiddenTriage.delete(s.id)) {
          reprojectDashboard();
        }
        if ((s.kind === 'resolved' || s.kind === 'reopened') && !isOfflineNow()) {
          if (isHidden()) deferredWhileHidden = true;
          else void invalidateAndReload();
        }
      };
      doc.addEventListener?.('visibilitychange', onVisibilityChange);
      root.addEventListener?.('imp-wb-view-lifecycle', onVisibilityChange);
      doc.addEventListener?.(FLYWHEEL_TRIAGE_SYNC_EVENT, onTriageSync);

      const controller: FlywheelActionController = Object.freeze({
        control: dispatchControl,
        triage: dispatchTriage,
        triageFinding: dispatchFindingAction,
        runHealth: dispatchRunHealth,
        previewDagSync: dispatchPreviewDagSync,
        undoQueuedTriage: undoQueued,
        resolveTriageConflict,
        purgeOffline,
        resume: runResume,
        getConnectionState: () => connSig.peek(),
      });
      viewControllers.set(view, controller);
      host?.onController?.(controller);

      ctx.signal.addEventListener(
        'abort',
        () => {
          scopeEpoch += 1;
          pfCancel();
          if (!pfShared) pf?.dispose();
          dashInFlight = false;
          healthInFlight = false;
          hasData = false;
          hasHealth = false;
          syncUnfilteredCount();
          outboxListeners.delete(outboxListener);
          offlineProbes.delete(isOfflineNow);
          viewControllers.delete(view);
          stopLocalExecutor?.();
          stopOutbox?.();
          ownedIdbCache?.dispose();
          unsubPause();
          unsubResume();
          unsubNetwork();
          unsubParams();
          stopOffline();
          stopScopedDelta?.();
          unsubPurge();
          doc.removeEventListener?.('keydown', onEscapeCapture, true);
          doc.removeEventListener?.('keydown', onKeyDown);
          doc.removeEventListener?.('imp-workbench-keymap', syncShortcutHints);
          doc.removeEventListener?.('visibilitychange', onVisibilityChange);
          root.removeEventListener?.('imp-wb-view-lifecycle', onVisibilityChange);
          doc.removeEventListener?.(FLYWHEEL_TRIAGE_SYNC_EVENT, onTriageSync);
          win?.removeEventListener?.('resize', onResize);
          sseScheduler.cancel();
          resumeScheduler.cancel();
          cancelWarming();
          cancelDashLoadingTimer();
          cancelHealthLoadingTimer();
          cancelRaf();
          pendingPatch = null;
          baseDashboardData = null;
          lastDashboardData = null;
          baseHealthData = null;
          lastDagPreview = null;
          mutationsInFlight.clear();
          activeHealthRuns.clear();
          hiddenTriage.clear();
          pendingControls.clear();
          pendingFindings.clear();
          pendingHealthRuns.clear();
          dismissAllWorkingToasts();
          dashAc?.abort();
          healthAc?.abort();
          resolvedAc?.abort();
          cancelDrawerDetailLoads();
          wipeClientCache(client, false);
          clearViewSnapshot(view);
          view.remove();
        },
        { once: true },
      );

      const initForwarded = viewActive && handlePipelineRedirect(initParams, rawInitDrawer, true);
      if (!lastAuthRequired && client && !ctx.signal.aborted) {
        if (initForwarded && !viewActive) {
          needsReloadOnActivate = true;
        } else {
          if (activeDrawer?.kind === 'suite') healthWantFull = true;
          void load({ reason: 'init', includeHealth: true, alreadySeeded: true });
          if (activeDrawer && activeDrawer.kind !== 'suite') {
            hydrateDrawerTarget(activeDrawer);
          }
        }
      }
    },
  });
}

function describeControl(req: FlywheelControlRequest, p: boolean): string {
  const e = p ? '\u2026' : '', t = req.task_id ?? 'task', l = `${req.lane ?? 'train'} lane`;
  switch (req.action) {
    case 'unpark_task': return `${p ? 'Unparking' : 'Unparked'} ${t}${e}`;
    case 'repark_task': return `${p ? 'Re-parking' : 'Re-parked'} ${t}${e}`;
    case 'unpark_all': return `${p ? 'Unparking' : 'Unparked'} ${req.task_ids?.length ?? 0} tasks${e}`;
    case 'pause_dispatch': return p ? `Pausing dispatch${e}` : 'Dispatch paused';
    case 'resume_dispatch': return p ? `Resuming dispatch${e}` : 'Dispatch resumed';
    case 'reset_breaker': return p ? `Resetting circuit breaker${e}` : 'Circuit breaker reset';
    case 'pause_train': return `${p ? 'Pausing' : 'Paused'} ${l}${e}`;
    case 'resume_train': return `${p ? 'Resuming' : 'Resumed'} ${l}${e}`;
    case 'kick_train': return typeof req.override_culprit_rev === 'number'
      ? `${p ? 'Overriding' : 'Overrode'} promote block @${req.override_culprit_rev}${e}`
      : `${p ? 'Kicking' : 'Kicked'} ${l}${e}`;
    case 'sync_dag_edges': return p ? `Syncing dependency edges${e}` : 'Dependency edges synced';
    case 'archive_retired_suite': return `${p ? 'Archiving' : 'Archived'} ${req.suite_id ?? 'suite'} snapshot${e}`;
  }
}

function describeTriage(action: FlywheelTriageMutation['action'], p: boolean, untilMs?: number, nowMs?: number): string {
  if (action === 'defer') {
    const d = typeof untilMs === 'number' && Number.isFinite(untilMs) ? untilMs - (typeof nowMs === 'number' ? nowMs : Date.now()) : 0;
    return `${p ? 'Snoozing' : 'Snoozed'} for ${d > 0 && d <= 1.5 * FLYWHEEL_MOBILE_SNOOZE_MS ? '24 hours' : '7 days'}${p ? '\u2026' : ''}`;
  }
  if (action === 'accept') return p ? 'Creating task from finding\u2026' : 'Task created from finding';
  if (action === 'reject') return p ? 'Dismissing finding\u2026' : 'Finding dismissed';
  return p ? 'Reopening finding\u2026' : 'Finding reopened';
}
const describeTriagePending = (a: FlywheelTriageMutation['action'], u?: number, n?: number): string => describeTriage(a, true, u, n);
const describeTriageSuccess = (a: FlywheelTriageMutation['action'], u?: number, n?: number): string => describeTriage(a, false, u, n);

const FLYWHEEL_WATCH_TAG_SET = new Set<string>(['task', ...FLYWHEEL_BADGE_WATCH_TAGS]);

/** Returns true iff a Store node can affect Flywheel verdict, badge, pipeline, triage, or health. */
export function isFlywheelRelevantNode(node: {
  readonly id: string;
  readonly tags: readonly string[];
}): boolean {
  for (const t of node.tags) {
    if (FLYWHEEL_WATCH_TAG_SET.has(t)) return true;
  }
  const { id } = node;
  return (
    id.startsWith('task-') ||
    id.startsWith('flywheel_binding:') ||
    id.startsWith('flywheel_health_snapshot:') ||
    (id.startsWith('state:flywheel:executor:') && id.endsWith(':snapshot')) ||
    (id.includes(':flywheel.executor.') && id.endsWith('.snapshot')) ||
    isStateKeySuffix(id, 'flywheel.promote_train.state') ||
    isStateKeySuffix(id, 'flywheel.merge_train.state') ||
    isStateKeySuffix(id, 'swarm.task_dispatch.state') ||
    isStateKeySuffix(id, 'swarm.task_dispatch.pause')
  );
}

function isStateKeySuffix(id: string, key: string): boolean {
  if (id === `state:${key}`) return true;
  return id.length > key.length + 1 && id.endsWith(key) && id[id.length - key.length - 1] === ':';
}

function readWarmFlywheelDash(
  cl: Pick<ImpClient, 'fetch'>,
  oc: FlywheelOfflineCacheLike | null,
  sc: FlywheelCacheScope,
) {
  const url = buildFlywheelDashboardUrl('24h', 'all', 'all', localTzOffsetMin());
  const cache = getClientCache(cl, sc.key);
  const cached = readBundleCached(oc, FLYWHEEL_DASHBOARD_SNAP_KEY, url, cache.dashboard, sc, isDashboardPayload);
  return { url, cache, cached };
}

/** Lazy on-demand Flywheel dashboard fetch invoked strictly when an aux view opens (never on init). */
async function loadFlywheelAuxSnapshot(
  cl: Pick<ImpClient, 'fetch'>,
  oc: FlywheelOfflineCacheLike | null,
  sc: FlywheelCacheScope,
  sig: AbortSignal,
  gen: number,
  isValid: () => boolean,
): Promise<void> {
  const { url, cache, cached } = readWarmFlywheelDash(cl, oc, sc);
  try {
    const r = await singleFlightGet(cl, sc.key, url, sig, { etag: cached?.etag ?? null, fallback: cached });
    if (sig.aborted || !isValid()) return;
    if (r.status === 304) {
      const hit = (r.fallback as EtagEntry<FlywheelDashboardData> | null) ?? cached;
      if (hit) updateSharedBadgeFromData(hit.data, gen);
    } else if (r.ok && isDashboardPayload(r.body)) {
      const data = r.body as FlywheelDashboardData;
      putBounded(cache.dashboard, url, { etag: r.etag, fetchedAtMs: Date.now(), data });
      updateSharedBadgeFromData(data, gen);
    }
  } catch {
    // Declarative `ui/glance.view.json` stays rendered on abort/error.
  }
}

/**
 * Standard Workbench bottom-nav slot registration (`order: 35`, strict `needs_you` badge).
 * Driven purely by warm cache + host `chrome_summary.extras.flywheel_needs_you` and mounted
 * `flywheel.dashboard` projections: 0 network fetches and 0 Store scans while Flywheel is unmounted.
 */
export function registerWorkbenchPlugin(wb: FlywheelWorkbenchHost): () => void {
  const ac = new AbortController();
  const doc = typeof document !== 'undefined' ? document : null;
  const getOc = (): FlywheelOfflineCacheLike | null => getFlywheelOfflineCache(wb.offlineCache);
  const readScope = (st: unknown): FlywheelCacheScope =>
    resolveFlywheelScope(
      wb.client,
      getOc(),
      st,
      wb.getStoreId,
      trimStr(wb.getViewerUserName?.()),
    );
  const seedFromWarmCache = (scope: FlywheelCacheScope): void => {
    const c = wb.client ? readWarmFlywheelDash(wb.client, getOc(), scope).cached : null;
    if (c) updateSharedBadgeFromData(c.data);
  };
  const applyChromeSummary = (summary: ChromeSummarySnapshot | null | undefined): void => {
    if (ac.signal.aborted || badgeAuthRequired || !summary) return;
    const seq = typeof summary.seq === 'number' && Number.isFinite(summary.seq) ? summary.seq : 0;
    if (seq > sharedChromeSeq) {
      sharedChromeSeq = seq;
      for (const [id, atSeq] of [...sharedExtResolvedAtSeq.entries()]) {
        if (seq > atSeq) {
          sharedExtResolvedAtSeq.delete(id);
          sharedExtHidden.delete(id);
        }
      }
    }
    const count = readChromeSummaryNeedsYou(summary);
    if (count === null) return;
    sharedChromeNeedsYou = count;
    updateSharedBadgeFromChromeCount(count);
  };

  const initSync = wb.state?.sync?.peek();
  let badgeScope = readScope(initSync);
  let badgeStoreEpoch = initSync?.storeEpoch ?? 0;
  let badgeAuthRequired = isSyncAuthRequired(initSync);
  if (badgeAuthRequired) {
    wipeClientCache(wb.client, true);
    clearSharedBadge();
  } else {
    seedFromWarmCache(badgeScope);
    applyChromeSummary(wb.chromeSummary?.peek());
  }

  const stopBadgeScope = wb.state?.sync
    ? effect(() => {
        const st = wb.state!.sync!.value;
        const authReq = isSyncAuthRequired(st);
        const nextScope = readScope(st);
        const nextEpoch = st.storeEpoch ?? 0;
        if (
          authReq === badgeAuthRequired &&
          nextScope.key === badgeScope.key &&
          nextEpoch === badgeStoreEpoch
        ) {
          return;
        }
        const prev = badgeScope;
        const scopeRotated =
          nextEpoch !== badgeStoreEpoch ||
          nextScope.storeId !== prev.storeId ||
          nextScope.instanceId !== prev.instanceId ||
          (prev.principalHash.length > 0 && nextScope.principalHash !== prev.principalHash) ||
          (prev.viewer.length > 0 && nextScope.viewer !== prev.viewer);
        badgeAuthRequired = authReq;
        badgeScope = nextScope;
        badgeStoreEpoch = nextEpoch;
        if (authReq) {
          wipeClientCache(wb.client, true);
          clearSharedBadge();
          return;
        }
        if (scopeRotated) {
          wipeClientCache(wb.client, true, nextScope.key);
          clearSharedBadge();
        }
        seedFromWarmCache(nextScope);
        applyChromeSummary(wb.chromeSummary?.peek());
      })
    : null;

  const stopChromeSummary = wb.chromeSummary
    ? effect(() => {
        applyChromeSummary(wb.chromeSummary!.value);
      })
    : null;

  const unsubPurge = onCrossTabPurge((target) => {
    if (ac.signal.aborted) return;
    if (
      !purgeTargetMatchesFlywheel(target, {
        instanceId: badgeScope.instanceId,
        dbName: getOc()?.partition?.dbName ?? '',
      })
    ) {
      return;
    }
    wipeClientCache(wb.client, true);
    clearSharedBadge();
    void purgeFlywheelSnapshots(getOc());
  }, ac.signal);

  const onBadgeTriageSync = (ev: Event): void => {
    if (ac.signal.aborted || badgeAuthRequired) return;
    const s = parseTriageSync(ev, badgeScope.storeId);
    if (!s) return;
    if (s.kind === 'pending' || s.kind === 'resolved') {
      setBoundedTriageHide(sharedExtHidden, s.id, {
        action: s.action,
        pending: s.kind === 'pending',
        gen: ++sharedExtTriageGen,
        token: 0,
      });
      if (s.kind === 'resolved') sharedExtResolvedAtSeq.set(s.id, sharedChromeSeq);
      else sharedExtResolvedAtSeq.delete(s.id);
    } else if (s.kind === 'rollback' || s.kind === 'reopened') {
      sharedExtHidden.delete(s.id);
      sharedExtResolvedAtSeq.delete(s.id);
    } else return;
    if (sharedBadgeBase) updateSharedBadgeFromData(sharedBadgeBase);
    else if (sharedChromeNeedsYou !== null) updateSharedBadgeFromChromeCount(sharedChromeNeedsYou);
  };
  doc?.addEventListener?.(FLYWHEEL_TRIAGE_SYNC_EVENT, onBadgeTriageSync);

  let auxAc: AbortController | null = null;
  const fetchAux = (sig: AbortSignal): void => {
    const cl = wb.client, on = doc?.defaultView?.navigator?.onLine;
    if (
      ac.signal.aborted || sig.aborted || !cl || badgeAuthRequired || auxAc ||
      sharedBadgeDataSig.peek() || sharedUnfilteredViewCount > 0 || doc?.visibilityState === 'hidden' ||
      resolveFlywheelConnectionState(wb.state?.sync?.peek(), typeof on === 'boolean' ? on : true) === 'offline'
    ) return;
    const ra = (auxAc = new AbortController()), ab = (): void => ra.abort();
    ac.signal.addEventListener('abort', ab, { once: true });
    sig.addEventListener('abort', ab, { once: true });
    const sc = badgeScope, ep = badgeStoreEpoch;
    void loadFlywheelAuxSnapshot(
      cl, getOc(), sc, ra.signal, sharedExtTriageGen,
      () => !ac.signal.aborted && !badgeAuthRequired && sc.key === badgeScope.key && ep === badgeStoreEpoch,
    ).finally(() => {
      ac.signal.removeEventListener('abort', ab);
      sig.removeEventListener('abort', ab);
      if (auxAc === ra) auxAc = null;
    });
  };

  const auxData = computed<FlywheelAuxViewSnapshot | null>(() =>
    buildFlywheelAuxSnapshot(sharedBadgeDataSig.value, {
      connection: wb.state?.sync?.value.phase === 'offline' ? 'offline' : 'live',
    }),
  );

  const unregister = wb.registerPlugin({
    plugin: 'flywheel',
    pageHooks: [
      {
        id: FLYWHEEL_NAV_SLOT_ID,
        indicator: sharedBadgeIndicator,
        auxData,
        renderAuxView: (_el, ctx) => fetchAux(ctx.signal),
        parseSlashArgs: parseFlywheelSlashArgs,
      },
    ],
  });

  return () => {
    ac.abort();
    auxAc?.abort();
    auxAc = null;
    stopBadgeScope?.();
    stopChromeSummary?.();
    unsubPurge();
    doc?.removeEventListener?.(FLYWHEEL_TRIAGE_SYNC_EVENT, onBadgeTriageSync);
    wipeClientCache(wb.client, true);
    clearSharedBadge();
    unregister();
  };
}
