// plugins/flywheel/ui/flywheel_offline.ts — Partitioned `imp-ui-v2` IDB read-through snapshot
// cache, causal `OutboxAction` queueing/replay for `two-way` triage (`defer`/`reject`/`reopen`),
// fail-closed `E_OFFLINE_ONE_WAY` gating for `one-way`/`online_only` actions, and sign-out purge
// (`specs/flywheel.md`, Edge Case #7, M3.2).
// Zero cross-plugin imports: depends only on `@imp/core/*` and sibling Flywheel types.

import type { ImpClient } from '@imp/core/host/client';
import {
  type CachedPageRecord,
  IDB_PREFIX,
  type IdbStorage,
  type JsonObject,
  type JsonValue,
  type OutboxEntry,
  type PendingStatus,
  type PurgeTarget,
  onCrossTabPurge,
} from '@imp/core/idb';
import type { PluginSyncStatus } from '@imp/core/mount';
import type { ReadonlySignal } from '@imp/core/reactive';
import {
  type CancelQueuedOptions,
  type CancelQueuedResult,
  type ConflictChoice,
  type MutateInput,
  type OutboxActionExecutor,
  StateError,
  type TransportCommitResult,
} from '@imp/core/state';
import {
  isFlywheelExternalExecutor,
  type FlywheelControlRequest,
  type FlywheelTriageMutation,
} from './flywheel_render.js';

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
export const FLYWHEEL_SNAP_SCHEMA_VERSION = 1;
export const FLYWHEEL_MAX_SNAP_BYTES = 1024 * 1024;
export const FLYWHEEL_STALE_AFTER_MS = 5 * 60 * 1_000;
export const FLYWHEEL_OFFLINE_ERROR_CODE = 'E_OFFLINE_ONE_WAY' as const;
export const FLYWHEEL_NEEDS_CONNECTION_LABEL = 'Needs connection' as const;

export type FlywheelQueueableTriageAction = 'defer' | 'reject' | 'reopen';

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

export type FlywheelConnectionState = 'live' | 'reconnecting' | 'offline';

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

export interface FlywheelQueuedTriageEntry {
  readonly clientOpId: string;
  readonly bindingId: string;
  readonly action: FlywheelQueueableTriageAction;
  readonly expectedRevision: string;
  readonly status: PendingStatus;
  readonly reason?: string;
  readonly untilMs?: number;
  readonly createdAt: number;
  readonly conflictReason?: string;
  readonly currentRevision?: string | null;
  readonly errorMessage?: string;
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
export function resolveFlywheelConnectionState(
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
export function isFlywheelOfflineQueueableTriage(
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
export function assertFlywheelActionAllowed(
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
export function formatFlywheelOfflineError(detail?: string): string {
  return detail
    ? `${detail} — ${FLYWHEEL_NEEDS_CONNECTION_LABEL} (${FLYWHEEL_OFFLINE_ERROR_CODE})`
    : `${FLYWHEEL_NEEDS_CONNECTION_LABEL} (${FLYWHEEL_OFFLINE_ERROR_CODE})`;
}

/** Canonical causal-outbox coalesce key (`specs/flywheel.md`). */
export function flywheelTriageCoalesceKey(bindingId: string): string {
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
export async function purgeFlywheelSnapshots(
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
export async function purgeFlywheelOfflineState(opts: {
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
export function asFlywheelOutboxState(raw: unknown): FlywheelOutboxState | null {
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
  return opts.state.enqueue({
    ...(opts.clientOpId !== undefined ? { clientOpId: opts.clientOpId } : {}),
    door: 'two-way',
    ops: [],
    action: { kind: FLYWHEEL_TRIAGE_OUTBOX_KIND, payload },
    mergePolicy: 'cas',
    coalesceKey: flywheelTriageCoalesceKey(bindingId),
    label: opts.label ?? `${verb} ${bindingId}`,
  });
}

/** Cancels a still-queued offline `flywheel.triage` outbox entry (`Undo`). */
export async function undoQueuedFlywheelTriage(
  state: FlywheelOutboxState | null | undefined,
  clientOpId: string,
): Promise<boolean> {
  if (!state || typeof state.cancelQueued !== 'function' || !clientOpId) return false;
  const res = await state.cancelQueued(clientOpId);
  return res.ok;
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
