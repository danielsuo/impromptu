// Lazy adaptive background-update controller: routes native ImpHost vs PWA/browser Web Push,
// SW delta pre-warm, Badging API, progressive Background Sync, and <=100ms sign-out wipe.

import { type ImpClient, createImpClient } from '@imp/core/host/client';
import {
  type BackgroundOutboxHint,
  type BackgroundOutboxReceipt,
  type BackgroundRuntimeSurface,
  type PlatformAdapter,
  type PushMode,
  type PushStatus,
  type StagedDeltaRecord,
  detectBackgroundCapabilities,
  getPlatformAdapter,
  isValidSpaceId,
  normalizeStagedDelta,
} from '@imp/core/host/platform';
import {
  SW_DELTA_PERIODIC_TAG,
  SW_OUTBOX_SYNC_TAG,
  type SwHandle,
  type SwPushContext,
} from '@imp/core/host/sw';
import {
  type CachedBlobRecord,
  type CommitErrorKind,
  type OutboxEntry,
  type SaveOutboxOptions,
  getWebStorage,
  parseDomainRevEtag,
} from '@imp/core/idb';
import type { OpProbeResult, TransportCommitResult } from '@imp/core/state';
import type {
  EventsPageResultLike,
  IncomingTreesQueryLike,
  IncomingTreesResultLike,
  ReadCache,
  StoreEventLike,
} from './offline_cache';

export type BackgroundSurface = BackgroundRuntimeSurface;
export type BackgroundTier = 'native' | 'webpush' | 'unsupported';

export interface ServerPushDiscovery {
  readonly enabled: boolean;
  readonly modes: readonly PushMode[];
  readonly webpushVapidPubkey: string | null;
  readonly capabilities: readonly string[];
}

export interface BackgroundCapabilitySnapshot {
  readonly surface: BackgroundSurface;
  readonly runtimeLabel: 'Native app' | 'Installed PWA' | 'Browser' | 'Sandboxed';
  readonly tier: BackgroundTier;
  readonly status: PushStatus;
  readonly enabled: boolean;
  readonly mode: PushMode;
  readonly supportedModes: readonly PushMode[];
  readonly serverEnabled: boolean;
  readonly serverSupportsWebPush: boolean;
  readonly serverSupportsRelay: boolean;
  readonly needsHomeScreenInstall: boolean;
  readonly canToggle: boolean;
  readonly canBadge: boolean;
  readonly canBackgroundSync: boolean;
  readonly canPeriodicSync: boolean;
  readonly reason: string | null;
  readonly subscriptionId: string | null;
}

export interface StagedDeltaFence {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly currentHeadSeq: number;
  readonly storeUid?: string;
  readonly schemaVersion?: number;
  readonly revEpoch?: string;
  readonly aclEpoch?: number;
  readonly viewerScope?: string;
}

export interface StagedSyncPayload {
  readonly v: 1;
  readonly eventsPage?: EventsPageResultLike;
  readonly incomingTrees?: IncomingTreesResultLike;
  readonly treeQuery?: IncomingTreesQueryLike;
}

export interface StagedSyncIngestOptions {
  readonly storeId: string;
  readonly storeBase?: string;
  readonly storeUid?: string;
  readonly schemaVersion?: number;
  readonly revEpoch?: string;
  readonly aclEpoch?: number;
  readonly viewerScope?: string;
  readonly currentHeadSeq?: number;
}

export interface StagedSyncIngestResult {
  readonly ingested: boolean;
  readonly deferredResync: boolean;
  readonly eventsApplied: number;
  readonly treesSeeded: number;
  readonly treesEvicted: number;
  readonly reason?: string;
}

export interface StagedDeltaEvalResult {
  readonly accepted: boolean;
  readonly skipRefetch: boolean;
  readonly headSeq: number;
  readonly appBadge: number;
  readonly delta?: StagedDeltaRecord;
  readonly reason?: 'partition_mismatch' | 'stale_seq';
}

export interface PushDeltaFetchResult {
  readonly fetched: boolean;
  readonly skipped: boolean;
  readonly delta: StagedDeltaRecord | null;
}

export interface PushControllerOptions {
  readonly platform?: PlatformAdapter;
  readonly client?: ImpClient;
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly basePath?: string;
  readonly swHandle?: SwHandle | null;
  readonly getSwHandle?: () => SwHandle | null;
  readonly getRegistration?: () => Promise<ServiceWorkerRegistration | null>;
  readonly getHello?: () => Promise<unknown>;
  readonly fetch?: typeof fetch;
  readonly storage?: Storage | null;
  readonly window?: Window | null;
  readonly navigator?: Navigator | null;
  readonly initialStagedDelta?: StagedDeltaRecord | null;
  readonly initialCoveredSeq?: number;
  readonly onStagedDelta?: (delta: StagedDeltaRecord, skipRefetch: boolean) => void;
  readonly getSwSyncContext?: () => Partial<SwPushContext> | null;
}

export interface PushController {
  refresh(): Promise<BackgroundCapabilitySnapshot>;
  getSnapshot(): BackgroundCapabilitySnapshot;
  getStagedDelta(): StagedDeltaRecord | null;
  enable(mode?: PushMode): Promise<boolean>;
  disable(): Promise<void>;
  setMode(mode: PushMode): Promise<boolean>;
  setBadge(count: number): Promise<boolean>;
  clearBadge(): Promise<boolean>;
  syncSwContext(lastSeq?: number): Promise<void>;
  requestBackgroundOutboxSync(ops?: readonly BackgroundOutboxHint[]): Promise<boolean>;
  drainStagedDeltas(currentHeadSeq: number): Promise<readonly StagedDeltaEvalResult[]>;
  fetchDeltaIfNeeded(targetHeadSeq: number, currentHeadSeq?: number): Promise<PushDeltaFetchResult>;
  purgeSpace(storeId: string): Promise<void>;
  purgeOnSignOut(): Promise<void>;
  dispose(): void;
}

type Rec = Record<string, unknown>;
const isO = (v: unknown): v is Rec => !!v && typeof v === 'object' && !Array.isArray(v);
const isS = (v: unknown): v is string => typeof v === 'string';
const isQ = (v: unknown): v is number => typeof v === 'number' && Number.isSafeInteger(v) && v >= 0;
const SUB_ID_RE = /^[A-Za-z0-9._-]{1,64}$/;
const PERIODIC_MIN_INTERVAL_MS = 15 * 60 * 1000;
const OP_ID_RE = /^[\w.:-]{1,128}$/;
const MIME_RE = /^[A-Za-z0-9.+-]+\/[A-Za-z0-9.+-]+$/;
const BLOB_ACTION_KIND = 'blob.upload';
const FRESH_OUTBOX_MS = 518_400_000;
const FORBIDDEN_BRIDGE_KEYS = new Set([
  '__proto__', 'constructor', 'prototype',
  'access_token', 'refresh_token', 'accessToken', 'refreshToken',
  'relay_token', 'revoke_secret', 'sender_tag', 'live_activity_token',
  'push_token', 'private_key', 'hpke_private_key', 'proxy_headers',
  'auth_token', 'imp_ui_session', 'imp_ui_device',
  '__Host-imp_ui_session', '__Host-imp_ui_device',
]);
const UTF8_ENC = typeof TextEncoder === 'function' ? new TextEncoder() : null;
const utf8Len = (s: string): number => UTF8_ENC ? UTF8_ENC.encode(s).byteLength : s.length * 3;
const isValidOpId = (v: unknown): v is string => isS(v) && v !== '.' && v !== '..' && OP_ID_RE.test(v);

/** Exact inbound `ImpHost` `BridgeEnvelope` byte cap (64 KiB) and default paginated drain bounds. */
export const MAX_NATIVE_BRIDGE_ENVELOPE_BYTES = 65_536;
export const MAX_NATIVE_RECEIPT_DRAIN_PAGES = 32;
export const MAX_NATIVE_DELTA_DRAIN_PAGES = 8;
export const MAX_STAGED_SYNC_BYTES = 262_144;
export const STAGED_TREE_QUERY_DEFAULTS: IncomingTreesQueryLike = Object.freeze({
  edge_kinds: Object.freeze(['replies_to']),
  exclusion: Object.freeze({ exclude_tags: Object.freeze(['superseded']) }),
  limit: 75,
});
const ENVELOPE_WRAPPER_RESERVE_BYTES = 256;

const toSqlVal = (v: unknown): unknown => (
  v === null
    ? 'Null'
    : { [isS(v) ? 'Text' : typeof v === 'number' ? (Number.isSafeInteger(v) ? 'Int' : 'Real') : 'Bool']: v }
);
const mapSqlRecord = (o: Rec): Rec => Object.fromEntries(Object.entries(o).map(([k, v]) => [k, toSqlVal(v)]));
const encodeWireOp = (o: unknown): unknown => {
  const [k, e] = isO(o) ? (Object.entries(o)[0] ?? []) : [];
  if (!k?.startsWith('Table') || !isO(e)) return o;
  return {
    [k]: {
      ...e,
      ...('pk' in e ? { pk: toSqlVal(e['pk']) } : {}),
      ...(isO(e['values']) ? { values: mapSqlRecord(e['values']) } : {}),
      ...(isO(e['fields']) ? { fields: mapSqlRecord(e['fields']) } : {}),
    },
  };
};

const isBridgeSafeJson = (val: unknown, depth: number, seen = new Set<unknown>()): boolean => {
  if (depth > 16) return false;
  if (val === null || typeof val === 'boolean' || typeof val === 'string') return true;
  if (typeof val === 'number') return Number.isFinite(val);
  if (typeof val !== 'object' || seen.has(val)) return false;
  seen.add(val);
  let ok = true;
  if (Array.isArray(val)) {
    for (let i = 0; i < val.length && ok; i++) ok = isBridgeSafeJson(val[i], depth + 1, seen);
  } else {
    const proto = Object.getPrototypeOf(val);
    if (proto !== Object.prototype && proto !== null) {
      ok = false;
    } else {
      for (const k of Object.getOwnPropertyNames(val)) {
        if (FORBIDDEN_BRIDGE_KEYS.has(k)) { ok = false; break; }
        const child = (val as Rec)[k];
        if (child !== undefined && !isBridgeSafeJson(child, depth + 1, seen)) { ok = false; break; }
      }
    }
  }
  seen.delete(val);
  return ok;
};

function uint8ArrayToBase64(bytes: Uint8Array): string {
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]!);
  return btoa(bin);
}

function sanitizeMimeType(raw: unknown): string {
  if (!isS(raw)) return 'application/octet-stream';
  const base = raw.split(';', 1)[0]?.trim() ?? '';
  return base.length >= 3 && base.length <= 128 && MIME_RE.test(base) ? base : 'application/octet-stream';
}

function sanitizeFilename(raw: unknown): string | undefined {
  if (!isS(raw)) return undefined;
  const leaf = raw.split(/[\\/]/).pop()?.trim() ?? '';
  return leaf.length > 0 && leaf.length <= 255 ? leaf : undefined;
}

export interface ShapeNativeOutboxOptions {
  readonly storeId: string;
  readonly getBlob?: (id: string) => Promise<CachedBlobRecord | null>;
  readonly maxEnvelopeBytes?: number;
}

/**
 * Shapes Zone B outbox entries into `window.ImpHost.background.handoffOutbox` items, attaching
 * wire-encoded commit/blob payloads for eligible `two-way` entries fitting within the `64 KiB`
 * `BridgeEnvelope` limit and downgrading `one-way`, dependency-blocked, tainted, or oversized
 * entries to probe-only metadata hints.
 */
export async function shapeNativeOutboxHandoff(
  entries: readonly OutboxEntry[],
  opts: ShapeNativeOutboxOptions,
): Promise<readonly BackgroundOutboxHint[]> {
  const cap = Math.max(512, (opts.maxEnvelopeBytes ?? MAX_NATIVE_BRIDGE_ENVELOPE_BYTES) - ENVELOPE_WRAPPER_RESERVE_BYTES);
  const maxBlobBytes = Math.max(0, Math.floor((cap - 512) / 4) * 3);
  const byId = new Map(entries.map((e) => [e.clientOpId, e]));
  const depsReady = (e: OutboxEntry): boolean => (e.dependsOn ?? []).every((d) => {
    const dep = byId.get(d);
    return !dep || dep.status === 'acked';
  });
  const out: BackgroundOutboxHint[] = [];

  for (const e of entries) {
    if (out.length >= 100) break;
    if (e.storeId !== opts.storeId || (e.status !== 'queued' && e.status !== 'inflight')) continue;
    if (!isValidOpId(e.clientOpId)) continue;
    const actionKind = e.action?.kind;
    const kind = actionKind && actionKind.length <= 64 ? actionKind : 'commit';
    const needsProbe = e.needsProbe === true || e.status === 'inflight' || e.attempts > 0;
    const base: BackgroundOutboxHint = Object.freeze({
      clientOpId: e.clientOpId,
      storeId: e.storeId,
      door: e.door,
      kind,
      createdAt: e.createdAt,
      ...(needsProbe ? { needsProbe: true } : {}),
    });

    if (e.door === 'one-way' || !depsReady(e)) {
      out.push(base);
      continue;
    }

    if (!actionKind && !e.blobRefs?.length && e.ops.length > 0) {
      const preconditions = e.preconditions.map(encodeWireOp);
      const ops = e.ops.map(encodeWireOp);
      if (isBridgeSafeJson(preconditions, 4) && isBridgeSafeJson(ops, 4)) {
        const cand: BackgroundOutboxHint = Object.freeze({
          ...base,
          ...(preconditions.length ? { preconditions } : {}),
          ops,
        });
        if (utf8Len(JSON.stringify(cand)) <= cap) {
          out.push(cand);
          continue;
        }
      }
      out.push(base);
      continue;
    }

    if (actionKind === BLOB_ACTION_KIND) {
      const rawId = e.action?.payload['blobId'];
      const blobId = isValidOpId(rawId) ? rawId : (isValidOpId(e.blobRefs?.[0]) ? e.blobRefs![0]! : '');
      const rec = blobId && opts.getBlob ? await opts.getBlob(blobId).catch(() => null) : null;
      if (rec && rec.data && rec.size > 0 && rec.size <= maxBlobBytes) {
        try {
          const bytes = new Uint8Array(await rec.data.arrayBuffer());
          if (bytes.byteLength > 0 && bytes.byteLength <= maxBlobBytes) {
            const blobBase64 = uint8ArrayToBase64(bytes);
            const mimeType = sanitizeMimeType(e.action?.payload['mime'] ?? rec.mime ?? rec.data.type);
            const filename = sanitizeFilename(e.action?.payload['filename'] ?? rec.filename);
            const cand: BackgroundOutboxHint = Object.freeze({
              ...base,
              blobBase64,
              mimeType,
              ...(filename ? { filename } : {}),
              blobId,
            });
            if (utf8Len(JSON.stringify(cand)) <= cap) {
              out.push(cand);
              continue;
            }
          }
        } catch {
          // Fall back to probe-only hint if staged blob cannot be read.
        }
      }
      out.push(base);
      continue;
    }

    if (needsProbe) out.push(base);
  }
  return out;
}

/** Loops paginated `platform.background.drainOutboxReceipts` until empty (bounded by `maxPages`). */
export async function drainAllOutboxReceipts(
  platform: PlatformAdapter,
  opts?: { readonly maxPages?: number; readonly isStopped?: () => boolean },
): Promise<readonly BackgroundOutboxReceipt[]> {
  const drainFn = platform.kind !== 'web' ? platform.background?.drainOutboxReceipts : undefined;
  if (typeof drainFn !== 'function') return [];
  const maxPages = Math.max(1, Math.trunc(opts?.maxPages ?? MAX_NATIVE_RECEIPT_DRAIN_PAGES));
  const out: BackgroundOutboxReceipt[] = [];
  const seen = new Set<string>();
  for (let i = 0; i < maxPages; i++) {
    if (opts?.isStopped?.()) break;
    const page = await drainFn.call(platform.background).catch(() => [] as readonly BackgroundOutboxReceipt[]);
    if (!page.length) break;
    for (const r of page) {
      const key = `${r.storeId}\0${r.clientOpId}\0${r.status}\0${r.settledAtMs}`;
      if (!seen.has(key)) {
        seen.add(key);
        out.push(r);
      }
    }
  }
  return out;
}

function receiptErrorKind(r: BackgroundOutboxReceipt): CommitErrorKind {
  if (r.status === 'conflict') return 'precondition';
  if (r.httpStatus === 403) return 'permission';
  if (r.httpStatus !== undefined && r.httpStatus >= 400 && r.httpStatus < 500) return 'validation';
  return 'backend';
}

function receiptErrorMessage(r: BackgroundOutboxReceipt): string {
  if (r.status === 'conflict') return 'Background sync conflict (HTTP 409)';
  return r.httpStatus !== undefined ? `Background sync failed (HTTP ${r.httpStatus})` : 'Background sync failed';
}

/** Pure idempotent reconciliation of native background receipts against Zone B outbox entries. */
export function reconcileOutboxReceipts(
  entries: readonly OutboxEntry[],
  receipts: readonly BackgroundOutboxReceipt[],
  opts: { readonly storeId: string; readonly lastSeq: number; readonly now?: () => number },
): {
  readonly entries: readonly OutboxEntry[];
  readonly changed: readonly OutboxEntry[];
  readonly promoteBlobs: readonly string[];
} {
  if (!entries.length || !receipts.length) return { entries, changed: [], promoteBlobs: [] };
  const now = opts.now ?? Date.now;
  const byOp = new Map<string, BackgroundOutboxReceipt>();
  for (const r of receipts) {
    if (r.storeId !== opts.storeId) continue;
    const prev = byOp.get(r.clientOpId);
    if (!prev || prev.status !== 'acked' || r.status === 'acked') byOp.set(r.clientOpId, r);
  }
  if (!byOp.size) return { entries, changed: [], promoteBlobs: [] };

  const next: OutboxEntry[] = [];
  const changed: OutboxEntry[] = [];
  const promoteBlobs: string[] = [];

  for (const entry of entries) {
    const r = entry.storeId === opts.storeId ? byOp.get(entry.clientOpId) : undefined;
    if (!r || entry.status === 'acked') {
      next.push(entry);
      continue;
    }
    let updated: OutboxEntry | null = null;
    if (r.status === 'acked') {
      const { conflict: _c, error: _e, ...rest } = entry;
      updated = {
        ...rest,
        status: 'acked',
        ackSeq: r.seq ?? entry.ackSeq ?? opts.lastSeq,
        needsProbe: false,
      };
      if (entry.action?.kind === BLOB_ACTION_KIND && entry.blobRefs?.length) {
        for (const b of entry.blobRefs) if (!promoteBlobs.includes(b)) promoteBlobs.push(b);
      }
    } else if (r.status === 'conflict') {
      if (entry.status === 'queued' || entry.status === 'inflight' || entry.status === 'unknown') {
        const msg = receiptErrorMessage(r);
        updated = {
          ...entry,
          status: 'conflict',
          needsProbe: false,
          conflict: entry.conflict ?? { serverVersion: 0, serverFields: {}, reason: msg },
          error: { kind: 'precondition', message: msg },
        };
      }
    } else if (r.status === 'failed') {
      if (entry.status === 'queued' || entry.status === 'inflight' || entry.status === 'unknown') {
        updated = {
          ...entry,
          status: 'failed',
          needsProbe: false,
          error: { kind: receiptErrorKind(r), message: receiptErrorMessage(r) },
        };
      }
    } else if (r.status === 'unknown') {
      if (entry.status === 'queued' || entry.status === 'inflight') {
        updated = { ...entry, status: 'unknown', needsProbe: true };
      }
    } else if (r.status === 'not_found') {
      if (entry.door === 'one-way') {
        if (entry.status === 'inflight') updated = { ...entry, status: 'unknown', needsProbe: true };
      } else {
        const fresh = now() - (entry.lastAttemptAt ?? entry.createdAt) < FRESH_OUTBOX_MS;
        if (fresh) {
          if (entry.status === 'inflight' || entry.status === 'unknown' || (entry.status === 'queued' && entry.needsProbe)) {
            updated = { ...entry, status: 'queued', needsProbe: false };
          }
        } else if (entry.status === 'inflight' || entry.status === 'queued') {
          updated = { ...entry, status: 'unknown', needsProbe: true };
        }
      }
    }

    if (updated) {
      next.push(updated);
      changed.push(updated);
    } else {
      next.push(entry);
    }
  }
  return { entries: next, changed, promoteBlobs };
}

export interface NativeOutboxBridgeOptions {
  readonly platform: PlatformAdapter;
  readonly storeId: string;
  readonly ready?: Promise<void>;
  readonly getOutbox: () => readonly OutboxEntry[];
  readonly getLastSeq: () => number;
  readonly getBlob?: (id: string) => Promise<CachedBlobRecord | null>;
  readonly loadOutbox?: () => Promise<readonly OutboxEntry[]>;
  readonly saveOutbox?: (entries: readonly OutboxEntry[], opts?: SaveOutboxOptions) => Promise<void>;
  readonly notifyStateOutbox?: (changed: readonly OutboxEntry[]) => void;
  readonly isStopped?: () => boolean;
  readonly maxPages?: number;
  readonly maxEnvelopeBytes?: number;
  readonly now?: () => number;
}

export interface NativeOutboxBridge {
  handoff(entries?: readonly OutboxEntry[], force?: boolean): Promise<boolean>;
  drainAndReconcile(): Promise<readonly BackgroundOutboxReceipt[]>;
  interceptCommit(
    clientOpId: string,
    storeId: string,
    probeOp?: (storeId: string, clientOpId: string, signal: AbortSignal) => Promise<OpProbeResult>,
    signal?: AbortSignal,
    isBlobUpload?: boolean,
  ): Promise<TransportCommitResult | null>;
  dispose(): void;
}

/**
 * Coordinates Zone B native `ImpHost` outbox payload handoffs, paginated/live receipt draining,
 * idempotent outbox reconciliation, and zero-duplicate-commit pre-send gating.
 */
export function createNativeOutboxBridge(opts: NativeOutboxBridgeOptions): NativeOutboxBridge {
  const { platform, storeId } = opts;
  const isStopped = (): boolean => disposed || opts.isStopped?.() === true;
  let disposed = false;
  const settled = new Map<string, BackgroundOutboxReceipt>();
  const appliedKeys = new Set<string>();
  const handedOffSigs = new Map<string, string>();
  const handedOffCommits = new Set<string>();
  const handedOffBlobs = new Set<string>();
  let inflightFetch: Promise<readonly BackgroundOutboxReceipt[]> | null = null;
  let persistChain: Promise<void> = Promise.resolve();

  const recordReceipts = (list: readonly BackgroundOutboxReceipt[]): readonly BackgroundOutboxReceipt[] => {
    if (isStopped() || !list.length) return [];
    const fresh: BackgroundOutboxReceipt[] = [];
    for (const r of list) {
      if (r.storeId !== storeId) continue;
      const key = `${r.clientOpId}\0${r.status}\0${r.settledAtMs}`;
      if (appliedKeys.has(key)) continue;
      appliedKeys.add(key);
      if (appliedKeys.size > 400) appliedKeys.delete(appliedKeys.values().next().value!);
      const prev = settled.get(r.clientOpId);
      if (!prev || prev.status !== 'acked' || r.status === 'acked') {
        settled.set(r.clientOpId, r);
        if (settled.size > 400) settled.delete(settled.keys().next().value!);
      }
      handedOffCommits.delete(r.clientOpId);
      handedOffBlobs.delete(r.clientOpId);
      fresh.push(r);
    }
    return fresh;
  };

  const applyReceipts = (list: readonly BackgroundOutboxReceipt[]): Promise<void> => {
    const fresh = recordReceipts(list);
    if (!fresh.length) return persistChain;
    const run = async (): Promise<void> => {
      if (opts.ready) await opts.ready.catch(() => undefined);
      if (isStopped()) return;
      const mem = opts.getOutbox();
      const base = opts.loadOutbox ? await opts.loadOutbox().catch(() => mem) : mem;
      if (isStopped()) return;
      const merged = base.length ? base : mem;
      const res = reconcileOutboxReceipts(merged, fresh, {
        storeId,
        lastSeq: opts.getLastSeq(),
        ...(opts.now ? { now: opts.now } : {}),
      });
      if (!res.changed.length || isStopped()) return;
      if (opts.saveOutbox) {
        await opts.saveOutbox(res.entries, {
          touch: res.changed.map((c) => c.clientOpId),
          ...(res.promoteBlobs.length ? { promoteBlobs: res.promoteBlobs } : {}),
        }).catch(() => undefined);
      }
      if (!isStopped()) opts.notifyStateOutbox?.(res.changed);
    };
    persistChain = persistChain.then(run, run);
    return persistChain;
  };

  const unsubReceipts = platform.kind !== 'web' && typeof platform.background?.onOutboxReceipts === 'function'
    ? platform.background.onOutboxReceipts((list) => {
        if (!isStopped() && list.length) void applyReceipts(list);
      })
    : () => {};

  const drainAndReconcile = async (): Promise<readonly BackgroundOutboxReceipt[]> => {
    if (isStopped() || platform.kind === 'web') return [];
    const fetchP = (inflightFetch ??= drainAllOutboxReceipts(platform, {
      ...(opts.maxPages !== undefined ? { maxPages: opts.maxPages } : {}),
      isStopped,
    }).finally(() => { if (inflightFetch === fetchP) inflightFetch = null; }));
    const list = await fetchP;
    if (list.length && !isStopped()) await applyReceipts(list);
    return list;
  };

  const handoff = async (entries?: readonly OutboxEntry[], force = false): Promise<boolean> => {
    if (isStopped() || platform.kind === 'web') return false;
    const src = entries ?? opts.getOutbox();
    const candidates = src.filter((e) => {
      if (e.storeId !== storeId || (e.status !== 'queued' && e.status !== 'inflight')) return false;
      const sr = settled.get(e.clientOpId);
      if (sr && (sr.status === 'acked' || sr.status === 'conflict' || sr.status === 'failed')) return false;
      const sig = `${e.status}:${e.attempts}:${e.needsProbe ? 1 : 0}:${e.ops.length}:${e.action?.kind ?? ''}`;
      return force || handedOffSigs.get(e.clientOpId) !== sig;
    });
    if (!candidates.length) return false;
    const shaped = await shapeNativeOutboxHandoff(src, {
      storeId,
      ...(opts.getBlob ? { getBlob: opts.getBlob } : {}),
      ...(opts.maxEnvelopeBytes !== undefined ? { maxEnvelopeBytes: opts.maxEnvelopeBytes } : {}),
    });
    if (isStopped()) return false;
    const wantIds = new Set(candidates.map((c) => c.clientOpId));
    const batch = shaped.filter((it) => wantIds.has(it.clientOpId));
    if (!batch.length) return false;
    const ok = await platform.background.handoffOutbox(batch).catch(() => false);
    if (ok && !isStopped()) {
      for (const it of batch) {
        const e = src.find((x) => x.clientOpId === it.clientOpId);
        if (e) handedOffSigs.set(e.clientOpId, `${e.status}:${e.attempts}:${e.needsProbe ? 1 : 0}:${e.ops.length}:${e.action?.kind ?? ''}`);
        if (it.door === 'two-way' && Array.isArray(it.ops)) handedOffCommits.add(it.clientOpId);
        if (it.door === 'two-way' && isS(it.blobBase64)) handedOffBlobs.add(it.clientOpId);
      }
      while (handedOffSigs.size > 400) handedOffSigs.delete(handedOffSigs.keys().next().value!);
      while (handedOffCommits.size > 400) handedOffCommits.delete(handedOffCommits.values().next().value!);
      while (handedOffBlobs.size > 400) handedOffBlobs.delete(handedOffBlobs.values().next().value!);
    }
    return ok;
  };

  const receiptToCommitResult = (r: BackgroundOutboxReceipt): TransportCommitResult | null => {
    if (r.status === 'acked') {
      return { ok: true, headSeq: r.seq ?? opts.getLastSeq(), clientOpId: r.clientOpId, deduplicated: true };
    }
    if (r.status === 'conflict') {
      return { ok: false, kind: 'precondition', message: receiptErrorMessage(r), sent: true };
    }
    if (r.status === 'failed') {
      const kind: CommitErrorKind = r.httpStatus === 403 ? 'permission' : 'validation';
      return { ok: false, kind, message: receiptErrorMessage(r), sent: true };
    }
    if (r.status === 'unknown') {
      return { ok: false, kind: 'unknown', code: 'E_OP_UNKNOWN', message: 'Background sync outcome unknown', sent: true };
    }
    return null;
  };

  const interceptCommit: NativeOutboxBridge['interceptCommit'] = async (
    clientOpId,
    opStoreId,
    probeOp,
    signal,
    isBlobUpload = false,
  ) => {
    if (isStopped() || opStoreId !== storeId) return null;
    if (inflightFetch) await inflightFetch.catch(() => []);
    if (isStopped()) return null;
    let hit = settled.get(clientOpId);
    if (!hit && (handedOffCommits.has(clientOpId) || (isBlobUpload && handedOffBlobs.has(clientOpId)))) {
      await drainAndReconcile();
      if (isStopped()) return null;
      hit = settled.get(clientOpId);
    }
    if (hit) {
      if (hit.status === 'not_found') {
        handedOffCommits.delete(clientOpId);
        handedOffBlobs.delete(clientOpId);
        settled.delete(clientOpId);
        return null;
      }
      if (hit.status === 'unknown') {
        settled.delete(clientOpId);
      }
      return receiptToCommitResult(hit);
    }
    if (!isBlobUpload && handedOffCommits.has(clientOpId) && probeOp && signal && !signal.aborted) {
      const pr = await probeOp(opStoreId, clientOpId, signal).catch(() => null);
      if (!pr || isStopped()) return null;
      if (pr.committed || pr.status === 'committed') {
        handedOffCommits.delete(clientOpId);
        return { ok: true, headSeq: pr.headSeq ?? pr.seq ?? opts.getLastSeq(), clientOpId, deduplicated: true };
      }
      if (pr.status === 'pending') {
        return { ok: false, kind: 'network', message: 'Background commit still pending', sent: true };
      }
      if (pr.status === 'rejected') {
        handedOffCommits.delete(clientOpId);
        const isCas = pr.code === 'E_CAS_CONFLICT' || (pr.error ?? '').includes('E_CAS_CONFLICT');
        return { ok: false, kind: isCas ? 'precondition' : 'validation', ...(pr.code ? { code: pr.code } : {}), message: pr.error ?? 'rejected', sent: true };
      }
      if (pr.status === 'unknown') {
        handedOffCommits.delete(clientOpId);
        return { ok: false, kind: 'unknown', code: 'E_OP_UNKNOWN', message: pr.error ?? 'unknown', sent: true };
      }
      if (pr.status === 'not_found') {
        handedOffCommits.delete(clientOpId);
      }
    }
    return null;
  };

  return {
    handoff,
    drainAndReconcile,
    interceptCommit,
    dispose() {
      disposed = true;
      unsubReceipts();
      settled.clear();
      appliedKeys.clear();
      handedOffSigs.clear();
      handedOffCommits.clear();
      handedOffBlobs.clear();
    },
  };
}

export function uint8ArrayToBase64Url(bytes: Uint8Array): string {
  let bin = '';
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]!);
  return btoa(bin).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

export function base64UrlToUint8Array(raw: string): Uint8Array | null {
  const s = raw.trim();
  if (!s || !/^[A-Za-z0-9_-]+$/.test(s)) return null;
  const pad = s.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat((4 - (s.length % 4)) % 4);
  try {
    const bin = atob(pad);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  } catch { return null; }
}

const SURFACE_LABEL: Record<BackgroundSurface, BackgroundCapabilitySnapshot['runtimeLabel']> = {
  native: 'Native app',
  pwa: 'Installed PWA',
  browser: 'Browser',
  frame: 'Sandboxed',
};

export function parseServerPushDiscovery(raw: unknown): ServerPushDiscovery {
  if (!isO(raw)) return { enabled: false, modes: [], webpushVapidPubkey: null, capabilities: [] };
  const caps = Array.isArray(raw['capabilities']) ? raw['capabilities'].filter(isS) : [];
  const p = isO(raw['push']) ? raw['push'] : null;
  const enabled = p ? p['enabled'] === true : caps.some((c) => c.startsWith('push.'));
  const modes: PushMode[] = [];
  if (p && Array.isArray(p['modes'])) {
    for (const m of p['modes']) if ((m === 'e2ee' || m === 'wake') && !modes.includes(m)) modes.push(m);
  }
  const vapid = p && isS(p['webpush_vapid_pubkey']) && p['webpush_vapid_pubkey'].trim()
    ? p['webpush_vapid_pubkey'].trim()
    : null;
  return { enabled, modes, webpushVapidPubkey: vapid, capabilities: caps };
}

const uidTrunc12 = (u: string): string => u.replace(/[^A-Za-z0-9_-]/g, '').slice(0, 12) || '0';
const uidMatches = (a: string, b: string): boolean => (
  a === b
  || (a.length === 12 && b.length > 12 && uidTrunc12(b) === a)
  || (b.length === 12 && a.length > 12 && uidTrunc12(a) === b)
);

const isSafeSyncJson = (val: unknown, depth: number, seen = new Set<unknown>()): boolean => {
  if (depth > 24) return false;
  if (val === null || typeof val === 'boolean' || typeof val === 'string') return true;
  if (typeof val === 'number') return Number.isFinite(val);
  if (typeof val !== 'object' || seen.has(val)) return false;
  seen.add(val);
  let ok = true;
  if (Array.isArray(val)) {
    for (let i = 0; i < val.length && ok; i++) ok = isSafeSyncJson(val[i], depth + 1, seen);
  } else {
    const proto = Object.getPrototypeOf(val);
    if (proto !== Object.prototype && proto !== null) {
      ok = false;
    } else {
      for (const k of Object.getOwnPropertyNames(val)) {
        if (FORBIDDEN_BRIDGE_KEYS.has(k)) { ok = false; break; }
        const child = (val as Rec)[k];
        if (child !== undefined && !isSafeSyncJson(child, depth + 1, seen)) { ok = false; break; }
      }
    }
  }
  seen.delete(val);
  return ok;
};

/** Returns a copy of `delta` with `stagedSyncJson` removed so no 256 KiB copy lingers in IDB `local`. */
export function stripStagedSyncJson(delta: StagedDeltaRecord): StagedDeltaRecord {
  if (delta.stagedSyncJson === undefined) return delta;
  const { stagedSyncJson: _s, ...rest } = delta;
  return Object.freeze(rest);
}

/** Validates UTF-8 byte cap, prototype/secret keys, and Option B wire shape of `stagedSyncJson`. */
export function parseStagedSyncJson(raw: unknown): StagedSyncPayload | null {
  if (!isS(raw) || raw.length > MAX_STAGED_SYNC_BYTES || !raw.trim() || utf8Len(raw) > MAX_STAGED_SYNC_BYTES) {
    return null;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  if (!isO(parsed) || parsed['v'] !== 1 || !isSafeSyncJson(parsed, 0)) return null;
  const rawEp = parsed['eventsPage'];
  const rawIt = parsed['incomingTrees'];
  const rawTq = parsed['treeQuery'];
  if (rawEp !== undefined && !isO(rawEp)) return null;
  if (rawIt !== undefined && !isO(rawIt)) return null;
  if (rawTq !== undefined && !isO(rawTq)) return null;
  if (!rawEp && !rawIt) return null;

  let eventsPage: EventsPageResultLike | undefined;
  if (rawEp) {
    const uid = isS(rawEp['store_uid']) ? rawEp['store_uid'].trim() : '';
    const sv = rawEp['schema_version'];
    const re = isS(rawEp['rev_epoch']) ? rawEp['rev_epoch'].trim() : '';
    const acl = rawEp['acl_epoch'];
    const hs = rawEp['head_seq'];
    const evs = rawEp['events'];
    if (!uid || !isQ(sv) || sv < 1 || !re || !isQ(acl) || !isQ(hs) || !Array.isArray(evs) || !evs.every(isO)) {
      return null;
    }
    eventsPage = rawEp as unknown as EventsPageResultLike;
  }

  let incomingTrees: IncomingTreesResultLike | undefined;
  if (rawIt) {
    const uid = isS(rawIt['store_uid']) ? rawIt['store_uid'].trim() : '';
    const sv = rawIt['schema_version'];
    const re = isS(rawIt['rev_epoch']) ? rawIt['rev_epoch'].trim() : '';
    const acl = rawIt['acl_epoch'];
    const hs = rawIt['head_seq'];
    const trees = rawIt['trees'];
    if (!uid || !isQ(sv) || sv < 1 || !re || !isQ(acl) || !isQ(hs) || !Array.isArray(trees)) {
      return null;
    }
    let batchVs = '';
    for (const t of trees) {
      if (!isO(t) || !isS(t['root_id']) || !t['root_id'].trim() || !isS(t['etag'])) return null;
      const pe = parseDomainRevEtag(t['etag']);
      if (!pe || pe.domain !== 'query' || !uidMatches(pe.storeUid, uid)) return null;
      if (batchVs && pe.viewerScope !== batchVs) return null;
      batchVs = pe.viewerScope;
    }
    if (eventsPage) {
      if (
        !uidMatches(uid, eventsPage.store_uid!.trim())
        || sv !== eventsPage.schema_version
        || re !== eventsPage.rev_epoch!.trim()
        || acl < eventsPage.acl_epoch!
        || hs < eventsPage.head_seq!
      ) {
        return null;
      }
    }
    incomingTrees = rawIt as unknown as IncomingTreesResultLike;
  }

  return {
    v: 1,
    ...(eventsPage ? { eventsPage } : {}),
    ...(incomingTrees ? { incomingTrees } : {}),
    ...(rawTq ? { treeQuery: rawTq as unknown as IncomingTreesQueryLike } : {}),
  };
}

/**
 * Paginates `platform.background.drainStagedDeltas()` up to `maxPages` (default 8) when drained
 * records carry `stagedSyncJson`, stopping immediately on empty pages or non-sync pages.
 */
export async function drainNativeStagedDeltaPages(
  platform: PlatformAdapter,
  firstPage?: readonly StagedDeltaRecord[],
  maxPages = MAX_NATIVE_DELTA_DRAIN_PAGES,
): Promise<readonly StagedDeltaRecord[]> {
  const cap = Math.max(1, Math.min(MAX_NATIVE_DELTA_DRAIN_PAGES, Math.trunc(maxPages)));
  const out: StagedDeltaRecord[] = [];
  let page = firstPage ?? (await platform.background.drainStagedDeltas().catch(() => []));
  let calls = 1;
  while (page.length > 0) {
    out.push(...page);
    if (calls >= cap || !page.some((d) => Boolean(d.stagedSyncJson))) break;
    calls += 1;
    page = await platform.background.drainStagedDeltas().catch(() => []);
  }
  return out;
}

/**
 * Validates and ingests a staged Option B sync payload (`stagedSyncJson` or `events[]`) into
 * `ReadCache` (`applyStoreEvents` + `seedIncomingTrees`) with strict fence, `viewer_scope`, and
 * live/cached `head_seq`/`acl_epoch` monotonicity checks; defers `resync_required` to foreground.
 */
export async function ingestStagedSyncIntoReadCache(
  delta: StagedDeltaRecord,
  readCache: ReadCache | null | undefined,
  opts: StagedSyncIngestOptions,
): Promise<StagedSyncIngestResult> {
  const empty = (reason: string, deferredResync = false): StagedSyncIngestResult => ({
    ingested: false, deferredResync, eventsApplied: 0, treesSeeded: 0, treesEvicted: 0, reason,
  });
  if (!readCache) return empty('no_read_cache');
  const sid = opts.storeId.trim() || 'default';
  if (delta.storeId !== sid) return empty('store_id');
  if (delta.resyncRequired) return empty('resync_required', true);
  const fUid = (opts.storeUid ?? '').trim();
  const fSv = isQ(opts.schemaVersion) && opts.schemaVersion > 0 ? opts.schemaVersion : 0;
  const fRe = (opts.revEpoch ?? '').trim();
  const fAcl = isQ(opts.aclEpoch) ? opts.aclEpoch : 0;
  const fVs = (opts.viewerScope ?? '').trim();
  const fSeq = isQ(opts.currentHeadSeq) ? opts.currentHeadSeq : 0;

  if (fUid && delta.storeUid && !uidMatches(delta.storeUid, fUid)) return empty('store_uid');
  if (fSv > 0 && delta.schemaVersion && delta.schemaVersion !== fSv) return empty('schema_version');
  if (fRe && delta.revEpoch && delta.revEpoch !== fRe) return empty('rev_epoch');
  if (fAcl > 0 && delta.aclEpoch !== undefined && delta.aclEpoch < fAcl) return empty('acl_epoch');
  if (fVs && delta.viewerScope && delta.viewerScope !== fVs) return empty('viewer_scope');

  if (delta.stagedSyncJson !== undefined) {
    const sync = parseStagedSyncJson(delta.stagedSyncJson);
    if (!sync) return empty('invalid_sync_json');
    const ep = sync.eventsPage;
    const it = sync.incomingTrees;
    if (ep?.resync_required === true) return empty('resync_required', true);

    const pUid = (it?.store_uid ?? ep?.store_uid ?? '').trim();
    const pSv = it?.schema_version ?? ep?.schema_version ?? 0;
    const pRe = (it?.rev_epoch ?? ep?.rev_epoch ?? '').trim();
    const pAcl = it?.acl_epoch ?? ep?.acl_epoch ?? 0;
    const pSeq = Math.max(ep?.head_seq ?? 0, it?.head_seq ?? 0);

    if (fUid && !uidMatches(pUid, fUid)) return empty('store_uid');
    if (fSv > 0 && pSv !== fSv) return empty('schema_version');
    if (fRe && pRe !== fRe) return empty('rev_epoch');
    if (fAcl > 0 && pAcl < fAcl) return empty('acl_epoch');
    if (fSeq > 0 && (pSeq < fSeq || (!it && pSeq <= fSeq))) return empty('stale_seq');

    const wantVs = fVs || (delta.viewerScope ?? '').trim();
    if (it && wantVs) {
      for (const t of it.trees) {
        const pe = parseDomainRevEtag(t.etag);
        if (!pe || pe.viewerScope !== wantVs) return empty('viewer_scope');
      }
    }

    const v1Query = `${'/api' + '/v1'}/query`;
    const baseClean = (opts.storeBase ?? '').trim().replace(/\/+$/, '');
    const queryUrl = baseClean
      ? `${baseClean}${v1Query}`
      : sid !== 'default'
        ? `/stores/${encodeURIComponent(sid)}${v1Query}`
        : v1Query;
    const treeQuery: IncomingTreesQueryLike = sync.treeQuery ?? STAGED_TREE_QUERY_DEFAULTS;

    let treesToSeed = it ? [...it.trees] : [];
    let maxCachedSeq = 0;
    let hadNewerCached = false;
    if (it && treesToSeed.length > 0) {
      const kept: typeof treesToSeed = [];
      for (const entry of treesToSeed) {
        const entryEtag = parseDomainRevEtag(entry.etag);
        if (!entryEtag) return empty('etag_fence');
        const probe = await readCache.request(queryUrl, {
          method: 'POST',
          cache: 'only-if-cached',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            op: 'incoming_tree',
            query: { ...(treeQuery as Record<string, unknown>), root_id: entry.root_id },
          }),
        }).catch(() => null);
        if (probe && probe.status === 200) {
          const exEtag = parseDomainRevEtag(probe.headers.get('etag'));
          const exRe = probe.headers.get('x-imp-rev-epoch')?.trim() ?? '';
          const exSeqRaw = Number(probe.headers.get('x-imp-store-seq') ?? '-1');
          if (exEtag && exEtag.viewerScope && exEtag.viewerScope !== entryEtag.viewerScope) {
            return empty('viewer_scope');
          }
          if (!exRe || exRe === it.rev_epoch) {
            if (Number.isSafeInteger(exSeqRaw) && exSeqRaw > maxCachedSeq) maxCachedSeq = exSeqRaw;
            const newerSeq = Number.isSafeInteger(exSeqRaw) && exSeqRaw >= it.head_seq;
            const newerRev = exEtag !== null && (
              exEtag.domainRev > entryEtag.domainRev || exEtag.viewerRev > entryEtag.viewerRev
            );
            if (newerSeq || newerRev) {
              hadNewerCached = true;
              continue;
            }
          }
        }
        kept.push(entry);
      }
      treesToSeed = kept;
    }

    if (hadNewerCached && treesToSeed.length === 0 && (!ep || (ep.head_seq ?? 0) <= maxCachedSeq)) {
      return empty('stale_cached_entry');
    }

    let eventsApplied = 0;
    if (ep && (fSeq === 0 || (ep.head_seq ?? 0) > fSeq || treesToSeed.length > 0)) {
      const res = await readCache.applyStoreEvents(ep, { storeId: sid });
      eventsApplied = res?.eventsApplied ?? 0;
    }
    let treesSeeded = 0;
    let treesEvicted = 0;
    if (it && (treesToSeed.length > 0 || (it.missing?.length ?? 0) > 0)) {
      const outcome = await readCache.seedIncomingTrees(
        { ...it, trees: treesToSeed },
        treeQuery,
        { storeId: sid, ...(baseClean ? { baseUrl: baseClean } : {}), tier: 'primary', promoteL1: true },
      );
      if (outcome.rejected) return empty(outcome.reason ?? 'seed_rejected');
      treesSeeded = outcome.seeded;
      treesEvicted = outcome.evicted;
    }
    return {
      ingested: eventsApplied > 0 || treesSeeded > 0 || treesEvicted > 0 || Boolean(ep && !ep.has_more && !ep.truncated),
      deferredResync: false,
      eventsApplied,
      treesSeeded,
      treesEvicted,
    };
  }

  // Fallback Option B /api/push/delta generic events[] (keep has_more: true so ReadCache does not skip reconnect catch-up).
  if (delta.events && delta.events.length > 0) {
    if (fSeq > 0 && delta.headSeq <= fSeq) return empty('stale_seq');
    const res = await readCache.applyStoreEvents(delta.events as unknown as readonly StoreEventLike[], {
      storeId: sid,
      ...(delta.storeUid ? { store_uid: delta.storeUid } : {}),
      ...(delta.schemaVersion ? { schema_version: delta.schemaVersion } : {}),
      ...(delta.revEpoch ? { rev_epoch: delta.revEpoch } : {}),
      ...(delta.aclEpoch !== undefined ? { acl_epoch: delta.aclEpoch } : {}),
      since_seq: delta.sinceSeq,
      head_seq: delta.headSeq,
      has_more: true,
    });
    return {
      ingested: (res?.eventsApplied ?? 0) > 0,
      deferredResync: false,
      eventsApplied: res?.eventsApplied ?? 0,
      treesSeeded: 0,
      treesEvicted: 0,
    };
  }

  return empty('no_sync_payload');
}

/** Validates strict partition isolation, completeness, and head_seq monotonicity for staged deltas. */
export function evaluateStagedDelta(raw: unknown, fence: StagedDeltaFence): StagedDeltaEvalResult {
  const delta = normalizeStagedDelta(raw);
  const fPh = fence.principalHash.trim();
  const fUid = (fence.storeUid ?? '').trim();
  const fSv = isQ(fence.schemaVersion) && fence.schemaVersion > 0 ? fence.schemaVersion : 0;
  const fRe = (fence.revEpoch ?? '').trim();
  const fAcl = isQ(fence.aclEpoch) ? fence.aclEpoch : 0;
  const fVs = (fence.viewerScope ?? '').trim();
  if (
    !delta
    || !fPh
    || !delta.principalHash
    || delta.instanceId !== fence.instanceId
    || delta.storeId !== fence.storeId
    || delta.principalHash !== fPh
    || (fUid && delta.storeUid && !uidMatches(delta.storeUid, fUid))
    || (fSv > 0 && delta.schemaVersion && delta.schemaVersion !== fSv)
    || (fRe && delta.revEpoch && delta.revEpoch !== fRe)
    || (fVs && delta.viewerScope && delta.viewerScope !== fVs)
  ) {
    return { accepted: false, skipRefetch: false, headSeq: fence.currentHeadSeq, appBadge: 0, reason: 'partition_mismatch' };
  }
  if (!delta.resyncRequired && (delta.headSeq <= fence.currentHeadSeq || (fAcl > 0 && delta.aclEpoch !== undefined && delta.aclEpoch < fAcl))) {
    return { accepted: false, skipRefetch: false, headSeq: fence.currentHeadSeq, appBadge: 0, reason: 'stale_seq' };
  }
  const complete = !delta.resyncRequired && delta.hasMore !== true && delta.truncated !== true;
  const skipRefetch = complete && delta.sinceSeq <= fence.currentHeadSeq && delta.headSeq > fence.currentHeadSeq;
  const appBadge = delta.badges.unread + (delta.badges.needsYou ?? Math.max(delta.badges.waiting, delta.badges.decide));
  return { accepted: true, skipRefetch, headSeq: delta.headSeq, appBadge, delta };
}

function getOrCreateSubId(storage: Storage | null, key: string): string {
  try {
    const existing = storage?.getItem(key)?.trim() ?? '';
    if (SUB_ID_RE.test(existing)) return existing;
  } catch {}
  const rnd = globalThis.crypto?.randomUUID?.()?.replace(/-/g, '').slice(0, 24)
    ?? (Date.now().toString(36) + Math.random().toString(36).slice(2, 12));
  const id = `wp_${rnd}`.slice(0, 64);
  try { storage?.setItem(key, id); } catch {}
  return id;
}

function readStoredMode(storage: Storage | null, key: string): PushMode {
  try {
    const v = storage?.getItem(key);
    return v === 'wake' ? 'wake' : 'e2ee';
  } catch { return 'e2ee'; }
}

/** Closes same-instance SW notifications, optionally restricted to `data.route.store === storeId`. */
async function closeInstanceNotifications(
  reg: ServiceWorkerRegistration | null | undefined,
  instanceId: string,
  storeId?: string,
): Promise<void> {
  if (!reg) return;
  const ns = await reg.getNotifications?.().catch(() => []);
  for (const n of ns ?? []) {
    const d = isO(n.data) ? n.data : null;
    if (d && isS(d['instanceId']) && d['instanceId'] !== instanceId) continue;
    if (storeId !== undefined && (!d || !isO(d['route']) || d['route']['store'] !== storeId)) continue;
    try { n.close(); } catch {}
  }
}

/**
 * Builds and attaches the shell's `NativeOutboxBridge` from a compact positional tuple so the
 * eager shell entry chunk avoids carrying the outbox-bridge wiring and tab-message adapter.
 */
export function attachShellNativeOutbox([
  platform, storeId, ready, getOutbox, getLastSeq, getBlob, storage, dispatchTab, isStopped,
]: readonly [
  PlatformAdapter,
  string,
  Promise<void>,
  () => readonly OutboxEntry[],
  () => number,
  (id: string) => Promise<CachedBlobRecord | null>,
  { loadOutbox?(): Promise<readonly OutboxEntry[]>; saveOutbox(es: readonly OutboxEntry[], so?: SaveOutboxOptions): Promise<void> } | null,
  (msg: unknown) => void,
  () => boolean,
]): NativeOutboxBridge {
  return createNativeOutboxBridge({
    platform,
    storeId,
    ready,
    getOutbox,
    getLastSeq,
    getBlob,
    ...(storage?.loadOutbox ? { loadOutbox: () => storage.loadOutbox!() } : {}),
    ...(storage ? { saveOutbox: (es, so) => storage.saveOutbox(es, so) } : {}),
    notifyStateOutbox: (changed) => {
      if (isStopped()) return;
      const liveIds = new Set(getOutbox().map((x) => x.clientOpId));
      for (const c of changed) {
        if (liveIds.has(c.clientOpId)) {
          dispatchTab({ tab: 'imp-native-outbox', id: c.clientOpId, entry: c, final: c, ...(c.status === 'queued' ? { na: 0 } : {}) });
        }
      }
    },
    isStopped,
  });
}

/**
 * Builds the shell's `PushController` from a compact positional tuple so the eager shell entry
 * chunk stays within its byte budget.
 */
export function attachShellPushController([
  platform, client, instanceId, principalHash, storeId, basePath,
  getSwHandle, getSwSyncContext, win, storage, initialStagedDelta, initialCoveredSeq, onStagedDelta,
]: readonly [
  PlatformAdapter,
  ImpClient,
  string,
  string,
  string,
  string,
  () => SwHandle | null,
  () => Partial<SwPushContext> | null,
  Window | null,
  Storage | null,
  StagedDeltaRecord | null,
  number,
  (delta: StagedDeltaRecord, skipRefetch: boolean) => void,
]): PushController {
  return createPushController({
    platform,
    client,
    instanceId,
    principalHash,
    storeId,
    basePath,
    getSwHandle,
    getSwSyncContext,
    window: win,
    navigator: win?.navigator ?? null,
    storage,
    initialStagedDelta,
    initialCoveredSeq,
    onStagedDelta,
  });
}

export function createPushController(opts: PushControllerOptions): PushController {
  const platform = opts.platform ?? getPlatformAdapter();
  const win = opts.window !== undefined ? opts.window : (typeof window !== 'undefined' ? window : null);
  const nav = opts.navigator !== undefined ? opts.navigator : (win?.navigator ?? (typeof navigator !== 'undefined' ? navigator : null));
  const rawBase = (opts.basePath ?? '').trim().replace(/\/+$/, '');
  const basePath = !rawBase || rawBase.startsWith('/') ? rawBase : `/${rawBase}`;
  const httpClient = opts.client ?? (opts.fetch ? null : createImpClient({ baseUrl: basePath }));
  const fx = (path: string, init?: RequestInit): Promise<Response> => (
    httpClient ? httpClient.fetch(path, init) : opts.fetch!(`${basePath}${path}`, init)
  );
  const storage = opts.storage !== undefined ? opts.storage : getWebStorage('local', win);
  const subKey = `imp.wb.v2:${opts.instanceId}:push_sub_id`;
  const modeKey = `imp.wb.v2:${opts.instanceId}:push_mode`;
  let subId: string | null = (() => { try { const v = storage?.getItem(subKey)?.trim() ?? ''; return SUB_ID_RE.test(v) ? v : null; } catch { return null; } })();
  let activeMode: PushMode = readStoredMode(storage, modeKey);
  let discovery: ServerPushDiscovery = { enabled: false, modes: [], webpushVapidPubkey: null, capabilities: [] };
  const initEv = opts.initialStagedDelta
    ? evaluateStagedDelta(opts.initialStagedDelta, { instanceId: opts.instanceId, principalHash: opts.principalHash, storeId: opts.storeId, currentHeadSeq: 0 })
    : null;
  let stagedDelta: StagedDeltaRecord | null = initEv?.accepted && initEv.delta ? initEv.delta : null;
  let coveredHeadSeq = isQ(opts.initialCoveredSeq) ? opts.initialCoveredSeq : (initEv?.skipRefetch ? initEv.headSeq : 0);
  let lastKnownSeq = coveredHeadSeq;
  let disposed = false;
  const acceptDelta = (raw: unknown, curSeq: number): StagedDeltaEvalResult => {
    const res = evaluateStagedDelta(raw, {
      instanceId: opts.instanceId,
      principalHash: opts.principalHash,
      storeId: opts.storeId,
      currentHeadSeq: curSeq,
    });
    if (res.accepted && res.delta) {
      if (res.delta.resyncRequired || !stagedDelta || res.delta.headSeq >= stagedDelta.headSeq) {
        stagedDelta = res.delta;
      }
      if (res.delta.resyncRequired) {
        coveredHeadSeq = 0;
      } else if (res.skipRefetch) {
        coveredHeadSeq = Math.max(coveredHeadSeq, res.headSeq);
        lastKnownSeq = Math.max(lastKnownSeq, res.headSeq);
      }
      opts.onStagedDelta?.(res.delta, res.skipRefetch);
    }
    return res;
  };

  const getSw = (): SwHandle | null => opts.getSwHandle?.() ?? opts.swHandle ?? null;
  const isFrame = (): boolean => detectBackgroundCapabilities(platform, { window: win, navigator: nav }).surface === 'frame';
  const resolveReg = async (): Promise<ServiceWorkerRegistration | null> => {
    if (platform.kind !== 'web' || isFrame()) return null;
    if (opts.getRegistration) {
      try { return await opts.getRegistration(); } catch { return null; }
    }
    const swReg = getSw()?.getRegistration?.() ?? null;
    if (swReg) return swReg;
    try {
      const swc = nav?.serviceWorker;
      if (!swc?.getRegistration) return null;
      return (await swc.getRegistration(`${basePath}/`)) ?? null;
    } catch { return null; }
  };

  const fetchDiscovery = async (): Promise<ServerPushDiscovery> => {
    if (opts.getHello) {
      try { return parseServerPushDiscovery(await opts.getHello()); } catch { return discovery; }
    }
    try {
      const r = await fx('/api/hello', { credentials: 'same-origin', cache: 'no-store' });
      if (!r.ok) return discovery;
      return parseServerPushDiscovery(await r.json());
    } catch { return discovery; }
  };

  let snap: BackgroundCapabilitySnapshot = {
    surface: platform.kind === 'web' ? 'browser' : 'native',
    runtimeLabel: platform.kind === 'web' ? 'Browser' : 'Native app',
    tier: 'unsupported',
    status: 'unsupported',
    enabled: false,
    mode: activeMode,
    supportedModes: [],
    serverEnabled: false,
    serverSupportsWebPush: false,
    serverSupportsRelay: false,
    needsHomeScreenInstall: false,
    canToggle: false,
    canBadge: false,
    canBackgroundSync: false,
    canPeriodicSync: false,
    reason: null,
    subscriptionId: subId,
  };

  const unsubStaged = platform.kind !== 'web' && opts.onStagedDelta
    ? platform.background.onStagedDelta((raw) => {
        if (!disposed) acceptDelta(raw, lastKnownSeq);
      })
    : () => {};

  const computeSnapshot = async (): Promise<BackgroundCapabilitySnapshot> => {
    const reg = await resolveReg();
    const caps = detectBackgroundCapabilities(platform, { window: win, navigator: nav, serviceWorkerRegistration: reg });
    discovery = await fetchDiscovery();
    const serverSupportsWebPush = discovery.enabled && Boolean(discovery.webpushVapidPubkey)
      && (discovery.capabilities.length === 0 || discovery.capabilities.includes('push.webpush_v1'));
    const serverSupportsRelay = discovery.enabled && discovery.modes.length > 0;
    const baseDet = {
      surface: caps.surface,
      runtimeLabel: SURFACE_LABEL[caps.surface],
      needsHomeScreenInstall: caps.requiresInstall,
    };

    if (caps.surface === 'frame') {
      snap = {
        ...baseDet, tier: 'unsupported', status: 'unsupported', enabled: false, mode: activeMode,
        supportedModes: [], serverEnabled: discovery.enabled, serverSupportsWebPush, serverSupportsRelay,
        canToggle: false, canBadge: false, canBackgroundSync: false, canPeriodicSync: false,
        reason: 'Unavailable inside sandboxed frames.', subscriptionId: null,
      };
      return snap;
    }

    if (caps.surface === 'native') {
      const status = await platform.push.getStatus().catch(() => 'unsupported' as PushStatus);
      const nativeModes: PushMode[] = discovery.modes.filter((m) => (
        m === 'e2ee' ? platform.capabilities.has('push.relay_e2ee_v1') || platform.capabilities.has('push.v1')
          : platform.capabilities.has('push.relay_wake_v1') || platform.capabilities.has('push.v1')
      ));
      const modes: readonly PushMode[] = nativeModes;
      if (modes.length && !modes.includes(activeMode)) activeMode = modes[0]!;
      const canNativePush = status !== 'unsupported' && serverSupportsRelay && modes.length > 0;
      snap = {
        ...baseDet,
        tier: 'native',
        status,
        enabled: status === 'granted' && serverSupportsRelay && modes.length > 0,
        mode: activeMode,
        supportedModes: modes,
        serverEnabled: discovery.enabled,
        serverSupportsWebPush,
        serverSupportsRelay,
        canToggle: canNativePush && status !== 'denied',
        canBadge: caps.badging,
        canBackgroundSync: caps.backgroundSync,
        canPeriodicSync: caps.periodicSync,
        reason: !discovery.enabled
          ? 'Push notifications are disabled on this server ([ui.push].enabled = false).'
          : !serverSupportsRelay
            ? 'Configure [ui.push].allowed_relays on the server to enable native relay push.'
            : !modes.length
              ? 'Native push bridge does not support the server relay modes.'
              : status === 'denied'
                ? 'Notifications are blocked in device Settings.'
                : status === 'unsupported'
                  ? 'Native push bridge is unavailable on this build.'
                  : null,
        subscriptionId: null,
      };
      return snap;
    }

    const notifApi = (win as unknown as { Notification?: { permission?: string; requestPermission?(): Promise<string> } } | null)?.Notification;
    const pm = reg?.pushManager ?? null;

    if (caps.requiresInstall || !caps.pushSupported || !notifApi || !pm) {
      snap = {
        ...baseDet,
        tier: 'unsupported',
        status: 'unsupported',
        enabled: false,
        mode: activeMode,
        supportedModes: [],
        serverEnabled: discovery.enabled,
        serverSupportsWebPush,
        serverSupportsRelay,
        canToggle: false,
        canBadge: caps.badging,
        canBackgroundSync: caps.backgroundSync,
        canPeriodicSync: caps.periodicSync,
        reason: caps.requiresInstall
          ? 'Add Impromptu to your Home Screen in Safari to enable PWA notifications & background updates.'
          : 'Web Push is not supported in this browser context.',
        subscriptionId: subId,
      };
      return snap;
    }

    const perm = notifApi.permission;
    const existing = await pm.getSubscription?.().catch(() => null);
    const status: PushStatus = perm === 'denied' ? 'denied' : existing && perm === 'granted' ? 'granted' : 'prompt';
    const enabled = status === 'granted' && Boolean(existing) && serverSupportsWebPush;
    snap = {
      ...baseDet,
      tier: 'webpush',
      status,
      enabled,
      mode: activeMode,
      supportedModes: [],
      serverEnabled: discovery.enabled,
      serverSupportsWebPush,
      serverSupportsRelay,
      canToggle: serverSupportsWebPush && status !== 'denied',
      canBadge: caps.badging,
      canBackgroundSync: caps.backgroundSync,
      canPeriodicSync: caps.periodicSync,
      reason: !discovery.enabled
        ? 'Push notifications are disabled on this server ([ui.push].enabled = false).'
        : !serverSupportsWebPush
          ? 'Set [ui.push].vapid_subject on the server to enable direct Web Push.'
          : status === 'denied'
            ? 'Notifications are blocked in browser site settings.'
            : null,
      subscriptionId: subId,
    };
    return snap;
  };

  const syncSwContext = async (seq?: number): Promise<void> => {
    if (platform.kind !== 'web' || isFrame()) return;
    if (isQ(seq)) lastKnownSeq = Math.max(lastKnownSeq, seq);
    const extra = opts.getSwSyncContext?.() ?? null;
    await getSw()?.setPushContext?.({
      ...(extra ?? {}),
      principalHash: opts.principalHash,
      storeId: opts.storeId,
      ...(subId ? { subscriptionId: subId } : {}),
      lastSeq: lastKnownSeq,
      ...(discovery.webpushVapidPubkey ? { vapidPublicKey: discovery.webpushVapidPubkey } : {}),
    }).catch(() => false);
  };

  const enable = async (mode?: PushMode): Promise<boolean> => {
    const notifApi = (win as unknown as { Notification?: { permission?: string; requestPermission?(): Promise<string> } } | null)?.Notification;
    // Request permission synchronously inside the user gesture before awaiting SW/network
    // discovery so Safari/iOS PWA does not expire transient user activation.
    let earlyPerm: Promise<string | undefined> | null = null;
    if (
      platform.kind === 'web'
      && !isFrame()
      && snap.tier === 'webpush'
      && snap.serverSupportsWebPush
      && discovery.webpushVapidPubkey
      && notifApi
      && notifApi.permission !== 'granted'
      && typeof notifApi.requestPermission === 'function'
    ) {
      try {
        earlyPerm = Promise.resolve(notifApi.requestPermission()).catch(() => 'denied');
      } catch {
        earlyPerm = Promise.resolve('denied');
      }
    }
    const cur = await computeSnapshot();
    if (cur.surface === 'frame') return false;
    if (cur.tier === 'native') {
      const m = mode ?? activeMode;
      if (!cur.supportedModes.includes(m)) return false;
      const ok = await platform.push.enable(m).catch(() => false);
      if (ok) {
        activeMode = m;
        try { storage?.setItem(modeKey, m); } catch {}
      }
      await computeSnapshot();
      return ok;
    }
    if (cur.tier !== 'webpush' || !cur.serverSupportsWebPush || !discovery.webpushVapidPubkey) return false;
    if (!notifApi) return false;
    let perm = notifApi.permission;
    if (perm !== 'granted') {
      perm = earlyPerm ? await earlyPerm : await notifApi.requestPermission?.().catch(() => 'denied');
    }
    if (perm !== 'granted') {
      await computeSnapshot();
      return false;
    }
    const reg = await resolveReg();
    const pm = reg?.pushManager;
    const keyBytes = base64UrlToUint8Array(discovery.webpushVapidPubkey);
    if (!pm || !keyBytes || keyBytes.byteLength !== 65) return false;
    let sub = await pm.getSubscription?.().catch(() => null);
    if (!sub) {
      sub = await pm.subscribe({ userVisibleOnly: true, applicationServerKey: keyBytes as unknown as BufferSource });
    }
    const js = sub.toJSON?.() as { endpoint?: string; keys?: { p256dh?: string; auth?: string } } | undefined;
    const endpoint = js?.endpoint ?? sub.endpoint ?? '';
    const p256dh = js?.keys?.p256dh ?? '';
    const auth = js?.keys?.auth ?? '';
    if (!endpoint || !p256dh || !auth) return false;
    const id = subId ?? getOrCreateSubId(storage, subKey);
    const resp = await fx(`/api/push/subscriptions/${encodeURIComponent(id)}`, {
      method: 'PUT',
      credentials: 'same-origin',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ transport: 'webpush', endpoint, p256dh, auth }),
    });
    if (!resp.ok) {
      await sub.unsubscribe?.().catch(() => false);
      await computeSnapshot();
      return false;
    }
    subId = id;
    await syncSwContext();
    const pSync = (reg as unknown as { periodicSync?: { register?(tag: string, o?: { minInterval?: number }): Promise<void> } } | null)?.periodicSync;
    if (pSync?.register) {
      await pSync.register(SW_DELTA_PERIODIC_TAG, { minInterval: PERIODIC_MIN_INTERVAL_MS }).catch(() => undefined);
    }
    await computeSnapshot();
    return true;
  };

  const disable = async (): Promise<void> => {
    if (platform.kind !== 'web') {
      await platform.push.disable().catch(() => undefined);
      await platform.background.clearBadge().catch(() => false);
      await computeSnapshot();
      return;
    }
    if (isFrame()) return;
    const reg = await resolveReg();
    const sub = await reg?.pushManager?.getSubscription?.().catch(() => null);
    if (sub) await sub.unsubscribe?.().catch(() => false);
    const pSync = (reg as unknown as { periodicSync?: { unregister?(tag: string): Promise<void> } } | null)?.periodicSync;
    if (pSync?.unregister) await pSync.unregister(SW_DELTA_PERIODIC_TAG).catch(() => undefined);
    if (subId) {
      await fx(`/api/push/subscriptions/${encodeURIComponent(subId)}`, {
        method: 'DELETE',
        credentials: 'same-origin',
      }).catch(() => undefined);
    }
    subId = null;
    try { storage?.removeItem(subKey); } catch {}
    await getSw()?.setPushContext?.({ subscriptionId: '' }).catch(() => false);
    await clearBadge();
    await computeSnapshot();
  };

  const setBadge = async (count: number): Promise<boolean> => {
    const n = Number.isFinite(count) ? Math.max(0, Math.min(999_999, Math.trunc(count))) : 0;
    if (platform.kind !== 'web') return n > 0 ? platform.background.setBadge(n) : platform.background.clearBadge();
    if (isFrame()) return false;
    const nv = nav as unknown as { setAppBadge?(c?: number): Promise<void>; clearAppBadge?(): Promise<void> } | null;
    try {
      if (n > 0 && nv?.setAppBadge) { await nv.setAppBadge(n); return true; }
      if (n === 0 && nv?.clearAppBadge) { await nv.clearAppBadge(); return true; }
    } catch {}
    return false;
  };

  const clearBadge = async (): Promise<boolean> => {
    if (platform.kind !== 'web') return platform.background.clearBadge();
    if (isFrame()) return false;
    const nv = nav as unknown as { clearAppBadge?(): Promise<void> } | null;
    try {
      if (nv?.clearAppBadge) { await nv.clearAppBadge(); return true; }
    } catch {}
    return false;
  };

  const requestBackgroundOutboxSync = async (ops?: readonly BackgroundOutboxHint[]): Promise<boolean> => {
    if (platform.kind !== 'web') {
      return ops?.length ? platform.background.handoffOutbox(ops) : false;
    }
    if (isFrame()) return false;
    const reg = await resolveReg();
    const syncMgr = (reg as unknown as { sync?: { register?(tag: string): Promise<void> } } | null)?.sync;
    if (!syncMgr?.register) return false;
    await syncSwContext();
    try {
      await syncMgr.register(SW_OUTBOX_SYNC_TAG);
      return true;
    } catch { return false; }
  };

  const drainStagedDeltas = async (currentHeadSeq: number): Promise<readonly StagedDeltaEvalResult[]> => {
    const baseSeq = Math.max(lastKnownSeq, isQ(currentHeadSeq) ? currentHeadSeq : 0);
    lastKnownSeq = baseSeq;
    const out: StagedDeltaEvalResult[] = [];
    if (platform.kind !== 'web') {
      const staged = await drainNativeStagedDeltaPages(platform);
      let seq = baseSeq;
      for (const raw of staged) {
        const res = acceptDelta(raw, seq);
        out.push(res);
        if (res.accepted && res.skipRefetch) seq = Math.max(seq, res.headSeq);
      }
      return out;
    }
    if (isFrame()) return out;
    const raw = await getSw()?.drainStagedDeltas?.(opts.principalHash, opts.storeId).catch(() => null);
    if (raw) out.push(acceptDelta(raw, baseSeq));
    return out;
  };

  const fetchDeltaIfNeeded = async (targetHeadSeq: number, currentHeadSeq?: number): Promise<PushDeltaFetchResult> => {
    if (disposed || isFrame()) return { fetched: false, skipped: true, delta: stagedDelta };
    const cur = Math.max(lastKnownSeq, isQ(currentHeadSeq) ? currentHeadSeq : 0);
    const sdCov = stagedDelta && !stagedDelta.resyncRequired && !stagedDelta.hasMore && !stagedDelta.truncated && stagedDelta.sinceSeq <= cur
      ? stagedDelta.headSeq
      : 0;
    const cov = Math.max(coveredHeadSeq, cur, sdCov);
    const incomplete = Boolean(stagedDelta && (stagedDelta.resyncRequired || ((stagedDelta.hasMore || stagedDelta.truncated) && stagedDelta.headSeq > cov)));
    if (isQ(targetHeadSeq) && targetHeadSeq <= cov && !incomplete) {
      return { fetched: false, skipped: true, delta: stagedDelta };
    }
    const qs = new URLSearchParams({ since: String(cur), limit: '50' });
    if (opts.storeId !== 'default') qs.set('store_id', opts.storeId);
    if (subId) qs.set('subscription_id', subId);
    try {
      const r = await fx(`/api/push/delta?${qs.toString()}`, { credentials: 'same-origin', cache: 'no-store' });
      if (!r.ok || disposed) return { fetched: true, skipped: false, delta: null };
      const raw: unknown = await r.json().catch(() => null);
      if (!isO(raw) || disposed) return { fetched: true, skipped: false, delta: null };
      const stamped = 'principal_hash' in raw || 'principalHash' in raw ? raw : { ...raw, principal_hash: opts.principalHash };
      const ev = acceptDelta(stamped, cur);
      return { fetched: true, skipped: false, delta: ev.accepted && ev.delta ? ev.delta : null };
    } catch {
      return { fetched: true, skipped: false, delta: null };
    }
  };

  const capPurge = async (work: Promise<unknown>): Promise<void> => {
    let t: ReturnType<typeof setTimeout> | undefined;
    await Promise.race([work, new Promise<void>((r) => { t = setTimeout(r, 85); })]).finally(() => clearTimeout(t));
  };

  const purgeSpace = async (storeId: string): Promise<void> => {
    if (!isValidSpaceId(storeId)) return;
    if (stagedDelta && stagedDelta.storeId.toLowerCase() === storeId) {
      stagedDelta = null;
      coveredHeadSeq = 0;
      lastKnownSeq = 0;
    }
    if (platform.kind !== 'web') {
      await capPurge(platform.background.clearStagedDeltas(storeId).catch(() => undefined));
      return;
    }
    if (isFrame()) return;
    await capPurge(resolveReg().then((reg) => closeInstanceNotifications(reg, opts.instanceId, storeId)).catch(() => undefined));
  };

  const purgeOnSignOut = async (): Promise<void> => {
    const id = subId;
    subId = null;
    stagedDelta = null;
    coveredHeadSeq = 0;
    lastKnownSeq = 0;
    try { storage?.removeItem(subKey); } catch {}
    if (platform.kind !== 'web') {
      await capPurge(Promise.all([
        platform.background.clearBadge().catch(() => false),
        platform.background.clearStagedDeltas().catch(() => undefined),
      ]));
      return;
    }
    if (isFrame()) return;
    await capPurge(Promise.all([
      clearBadge().catch(() => false),
      resolveReg().then(async (reg) => {
        if (!reg) return;
        const sub = await reg.pushManager?.getSubscription?.().catch(() => null);
        if (sub) await sub.unsubscribe?.().catch(() => false);
        const pSync = (reg as unknown as { periodicSync?: { unregister?(tag: string): Promise<void> } }).periodicSync;
        if (pSync?.unregister) await pSync.unregister(SW_DELTA_PERIODIC_TAG).catch(() => undefined);
        await closeInstanceNotifications(reg, opts.instanceId);
      }).catch(() => undefined),
      id ? fx(`/api/push/subscriptions/${encodeURIComponent(id)}`, {
        method: 'DELETE',
        credentials: 'same-origin',
      }).catch(() => undefined) : Promise.resolve(),
    ]));
  };

  return {
    refresh: computeSnapshot,
    getSnapshot: () => snap,
    getStagedDelta: () => stagedDelta,
    enable,
    disable,
    setMode: async (m) => {
      if (snap.tier === 'native' && !snap.supportedModes.includes(m)) return false;
      if (snap.tier === 'native' && snap.enabled) return enable(m);
      activeMode = m;
      try { storage?.setItem(modeKey, m); } catch {}
      await computeSnapshot();
      return true;
    },
    setBadge,
    clearBadge,
    syncSwContext,
    requestBackgroundOutboxSync,
    drainStagedDeltas,
    fetchDeltaIfNeeded,
    purgeSpace,
    purgeOnSignOut,
    dispose() {
      disposed = true;
      unsubStaged();
    },
  };
}
