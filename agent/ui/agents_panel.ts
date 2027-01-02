// `<imp-agents-view>` — plugin-owned Agent Runtimes, dual-track CLI-login + API-key Setup &
// Write-Only Secret Vault, Unified `effective_bucket_key` Quota Pills (with `reset_at_ms`
// countdown & auto-resume badge), Inline Permissions / `AskUserQuestion` / MCP Elicitation
// cards, Live Session Tape + Mid-Turn Steer, and File-Level Checkpoints & Revert surface
// (zero `innerHTML`, zero plaintext secret reads).

import { dispatchCommand, sha256HexCanonicalJson } from '@imp/core/commands.js';
import { copyText } from '@imp/core/format';
import type { EventSourceLike, ImpClient } from '@imp/core/host/client';
import { type JsonObject, type JsonValue, type PurgeTarget, onCrossTabPurge } from '@imp/core/idb';
import type { SyncTransport, TransportCommitResult } from '@imp/core/state';
export { sha256HexCanonicalJson };
import { effect, untrack } from '@imp/core/reactive';
import type { WidgetContext } from '@imp/core/widgets';
import { confirmGate, defineConfirmGate } from '@imp/components/confirm_gate';
import { ImpElement, defineComponent } from '@imp/components/element';
import { type StickySectionsHandle, attachStickySections } from '@imp/components/section';
import { type ImpSelect, type SelectOption, defineSelect } from '@imp/components/select';
import { defineSkeleton } from '@imp/components/skeleton';
import { type WorkingToastScope, createWorkingToasts } from '@imp/components/toast';
import {
  AGENTS_OFFLINE_CODE,
  type AgentEventEnvelope,
  type AgentProfileItem,
  type AgentSessionRecord,
  type AgentsDirectCommandOptions,
  type AgentsDirectCommandResult,
  type AgentsDirectOpStatus,
  type AgentsDirectStoreConfig,
  type AgentsResolvedDirectStore,
  type AgentsTransport,
  type AgentsTransportOptions,
  type ApiAccessStatus,
  type AuthSetupStatus,
  type BinarySetupStatus,
  type BucketUsageSummary,
  type CliAccessStatus,
  type CredentialMode,
  type DiffFileSummary,
  type DualTrackView,
  type EffectiveAccess,
  type FileCheckpointEntry,
  type FileCheckpointManifest,
  type FileRevertOutcome,
  type InteractionDecision,
  type InteractionRequest,
  type PendingInteractionInfo,
  type PluginSecretStatus,
  type PluginSetupReport,
  type PluginSetupState,
  type PluginsSetupListResponse,
  type QuotaAutoResumeRecord,
  type QuotaOverviewResponse,
  type QuotaPillViewModel,
  type QuotaSnapshotView,
  type QuotaWakeStatus,
  type RuntimeCapabilities,
  type RuntimeCatalogItem,
  type SessionCheckpoint,
  type SessionCreateRequest,
  type SetupAuthSession,
  type SetupVerifyResponse,
  type SetupVerifyTarget,
  type StatusTone,
  type TurnFailure,
  AgentsApiError,
  buildElicitationDecision,
  buildPermissionDecision,
  buildQuestionDecision,
  buildSecretWriteRequest,
  classifyAgentsError,
  createHttpAgentsTransport,
  dualTrackBadgeMeta,
  extractElicitationFields,
  formatBytes,
  formatCompactTokens,
  formatResetCountdown,
  isAgentsSyncAuthRequired,
  isAgentsSyncOffline,
  isPlainRecord,
  mergeQuotaPills,
  mergeTapeEnvelopes,
  resolveDualTrack,
  safeHttpsUrl,
  sessionStatusMeta,
  setupStateMeta,
  summarizeTape,
} from './agents_model';

export const IMP_AGENTS_VIEW_TAG = 'imp-agents-view' as const;
export const AGENTS_SNAP_KEY_PREFIX = 'snap:agents_runtimes' as const;

export interface AgentsCachePartition {
  readonly instanceId: string;
  readonly principalHash: string;
  readonly storeId: string;
  readonly dbName?: string;
}

export interface AgentsPeekPageOptions {
  readonly allowStale?: boolean;
  readonly instanceId?: string;
  readonly principalHash?: string;
  readonly storeId?: string;
}

export interface AgentsOfflineCacheLike {
  readonly partition?: AgentsCachePartition;
  peekPage?<T = JsonValue>(
    key: string,
    opts?: AgentsPeekPageOptions,
  ): { readonly payload: T; readonly stale?: boolean } | null;
  getPage<T = JsonValue>(key: string): Promise<{ readonly payload: T; readonly stale?: boolean } | null>;
  putPage(input: {
    readonly key: string;
    readonly scopeKey: string;
    readonly kind: 'feed' | 'thread' | 'tasks' | 'snap';
    readonly payload: JsonValue;
    readonly asOfSeq?: number;
    readonly pinned?: 0 | 1;
    readonly stale?: boolean;
  }): Promise<boolean>;
  deletePage?(key: string): Promise<void>;
  clearMemory?(): void;
  handleAuthRequired?(): Promise<void>;
  isUrlFresh?(url: string): boolean;
}

export interface AgentsCachedSnapshot {
  readonly v: 1;
  readonly saved_at_ms: number;
  readonly runtimes: readonly RuntimeCatalogItem[];
  readonly plugins: readonly PluginSetupReport[];
  readonly sessions: readonly AgentSessionRecord[];
  readonly quota: QuotaOverviewResponse | null;
}

interface AgentsCacheScope {
  readonly storeId: string;
  readonly expectedInstanceId: string;
  readonly expectedPrincipalHash: string;
  readonly partition: AgentsCachePartition | null;
  readonly instanceId: string;
  readonly principalHash: string;
  readonly dbName: string;
}

interface AgentsCacheConfig {
  readonly explicitCache?: AgentsOfflineCacheLike | null;
  readonly getStoreId?: () => string;
  readonly getExpectedInstanceId?: () => string;
  readonly getExpectedPrincipalHash?: () => string;
  readonly isAuthBlocked?: () => boolean;
  readonly isDirectStore?: () => boolean;
}

const OFFLINE_CACHE_KEY = Symbol.for('imp.offlineCache.v1');
const MONOLITH_REFRESH_URLS = [
  '/api/agents/runtimes',
  '/api/plugins/setup',
  '/api/agents/sessions',
  '/api/agents/quota',
] as const;

export function agentsSnapKey(storeId: string): string {
  const s = storeId.trim() || 'default';
  return s === 'default' ? AGENTS_SNAP_KEY_PREFIX : `${AGENTS_SNAP_KEY_PREFIX}:${s}`;
}

function resolveAgentsOfflineCache(explicit?: AgentsOfflineCacheLike | null): AgentsOfflineCacheLike | null {
  if (explicit === null) return null;
  const raw = explicit !== undefined ? explicit : (globalThis as Record<symbol, unknown>)[OFFLINE_CACHE_KEY];
  return isPlainRecord(raw) && typeof raw['getPage'] === 'function' && typeof raw['putPage'] === 'function'
    ? (raw as unknown as AgentsOfflineCacheLike)
    : null;
}

function readCachePartition(cache: AgentsOfflineCacheLike | null): AgentsCachePartition | null {
  const p = cache?.partition;
  if (!isPlainRecord(p)) return null;
  const instanceId = typeof p['instanceId'] === 'string' ? p['instanceId'].trim() : '';
  const principalHash = typeof p['principalHash'] === 'string' ? p['principalHash'].trim() : '';
  const storeId = typeof p['storeId'] === 'string' ? p['storeId'].trim() : '';
  if (!instanceId || !principalHash || !storeId) return null;
  const dbName = typeof p['dbName'] === 'string' ? p['dbName'].trim() : '';
  return { instanceId, principalHash, storeId, ...(dbName ? { dbName } : {}) };
}

function cacheMatchesScope(cache: AgentsOfflineCacheLike | null, sc: AgentsCacheScope): cache is AgentsOfflineCacheLike {
  if (!cache) return false;
  if (cache.partition === undefined) return !sc.expectedInstanceId && !sc.expectedPrincipalHash;
  const p = readCachePartition(cache);
  if (!p) return false;
  if (sc.expectedInstanceId && p.instanceId !== sc.expectedInstanceId) return false;
  if (sc.expectedPrincipalHash && p.principalHash !== sc.expectedPrincipalHash) return false;
  return p.storeId === sc.storeId;
}

function matchesAgentsPurge(target: PurgeTarget, sc: AgentsCacheScope): boolean {
  if (target === null) return true;
  if (typeof target === 'string') {
    if (sc.dbName) return target === sc.dbName;
    if (!sc.instanceId || !sc.principalHash) return true;
    const e = encodeURIComponent;
    return target === `imp-ui-v2:${e(sc.instanceId)}:${e(sc.principalHash)}:${e(sc.storeId)}`;
  }
  return isPlainRecord(target) && (!sc.instanceId || target['instanceId'] === sc.instanceId);
}

function isForbiddenError(err: unknown): boolean {
  return isPlainRecord(err) && err['status'] === 403;
}

function parseAgentsSnapshot(raw: unknown): AgentsCachedSnapshot | null {
  if (!isPlainRecord(raw) || raw['v'] !== 1) return null;
  const saved = raw['saved_at_ms'];
  if (typeof saved !== 'number' || !Number.isFinite(saved) || saved < 0) return null;
  const rts = raw['runtimes'], pls = raw['plugins'], sss = raw['sessions'], q = raw['quota'];
  if (!Array.isArray(rts) || !Array.isArray(pls) || !Array.isArray(sss)) return null;
  for (const r of rts) {
    if (!isPlainRecord(r) || typeof r['runtime_id'] !== 'string' || typeof r['plugin_id'] !== 'string'
      || typeof r['display_name'] !== 'string' || !Array.isArray(r['models']) || !Array.isArray(r['presets'])) return null;
  }
  for (const p of pls) {
    if (!isPlainRecord(p) || typeof p['plugin'] !== 'string' || typeof p['state'] !== 'string') return null;
  }
  for (const s of sss) {
    if (!isPlainRecord(s) || typeof s['session_id'] !== 'string' || typeof s['runtime_id'] !== 'string'
      || typeof s['status'] !== 'string') return null;
  }
  if (q !== null) {
    if (!isPlainRecord(q) || !Array.isArray(q['buckets'])) return null;
    if (q['quota_snapshots'] !== undefined && !Array.isArray(q['quota_snapshots'])) return null;
    if (q['quota_wakes'] !== undefined && !Array.isArray(q['quota_wakes'])) return null;
  }
  return {
    v: 1,
    saved_at_ms: saved,
    runtimes: rts as readonly RuntimeCatalogItem[],
    plugins: pls as readonly PluginSetupReport[],
    sessions: sss as readonly AgentSessionRecord[],
    quota: q as QuotaOverviewResponse | null,
  };
}

function isAllMonolithFresh(cache: AgentsOfflineCacheLike, storeId: string): boolean {
  const fn = cache.isUrlFresh;
  if (typeof fn !== 'function') return false;
  const suffix = storeId && storeId !== 'default' ? `?store_id=${encodeURIComponent(storeId)}` : '';
  try {
    return MONOLITH_REFRESH_URLS.every((u) => fn(`${u}${suffix}`) === true);
  } catch {
    return false;
  }
}

type NoticeState = { readonly tone: StatusTone; readonly text: string; readonly code?: string } | null;
type Opt = { readonly t: number; g: number; readonly v: unknown };
type PendingPrompt = { readonly b: string; readonly p: string; readonly raw: string };
type Attrs = Readonly<Record<string, string>>;
type Kid = Node | string | null | undefined | false;
type BtnOpts = {
  readonly key?: string;
  readonly sub?: string;
  readonly busy?: string;
  readonly disabled?: boolean;
  readonly attrs?: Attrs;
};
type ActionOpts = {
  readonly sub?: string;
  readonly okTitle?: string;
  readonly ov?: readonly [string, unknown];
  readonly keep404?: boolean;
  readonly drop?: boolean;
  readonly apply?: () => void;
  readonly rollback?: () => void;
  readonly undo?: () => void;
};
type OpenSettingsFn = (section: string, href: string) => void;

const DRAFT_ATTR = 'data-secret-draft-key';
const DRAFT_SEL = `[${DRAFT_ATTR}]`;
const CLI_LOGIN = 'cli_login';
const API_KEY = 'api_key';
const DEV_LOGIN = 'device_login';
const MODES = [
  ['open', 'New', 'Start', 'Starting', 'Started'],
  ['resume', 'Resume', 'Resume', 'Resuming', 'Resumed'],
  ['fork', 'Fork', 'Fork', 'Forking', 'Forked'],
] as const;
const CRED_MODES: ReadonlyArray<readonly [CredentialMode, string]> = [
  ['auto', 'Auto'],
  [CLI_LOGIN, 'CLI login'],
  [API_KEY, 'API key'],
];

const wakeText = (a: number | string, m: number | string, cd: string | null): string =>
  `Auto-resume ${a}/${m}${cd !== null ? ` · ${cd}` : ''}`;
const plural = (n: number, w: string): string => `${n} ${w}${n === 1 ? '' : 's'}`;
const sessTitle = (s: AgentSessionRecord): string => s.title || s.agent_id || s.session_id;
const sessRunning = (s: AgentSessionRecord): boolean => s.status === 'running' || s.status === 'waiting_interaction';
function sessRtReady(s: AgentSessionRecord): boolean {
  return s.status !== 'closed' && s.status !== 'failed' && s.status !== 'disconnected';
}
interface UnlistedSessionRuntime {
  readonly id: string;
  readonly ready: boolean;
  readonly agents: readonly string[];
}
function collectUnlistedSessionRuntimes(
  catalog: readonly RuntimeCatalogItem[],
  sessions: readonly AgentSessionRecord[],
): UnlistedSessionRuntime[] {
  const known = new Set<string>();
  for (const rt of catalog) {
    if (rt.runtime_id) known.add(rt.runtime_id.trim());
    if (rt.plugin_id) known.add(rt.plugin_id.trim());
  }
  const byId = new Map<string, { ready: boolean; agents: Set<string> }>();
  for (const s of sessions) {
    if (s.status === 'closed') continue;
    const aid = (s.agent_id ?? '').trim();
    const rid = (s.runtime_id ?? '').trim() || aid;
    if (!rid || known.has(rid)) continue;
    let ent = byId.get(rid);
    if (!ent) { ent = { ready: false, agents: new Set() }; byId.set(rid, ent); }
    if (sessRtReady(s)) ent.ready = true;
    if (aid && aid !== rid && ent.agents.size < 3) ent.agents.add(aid);
  }
  return [...byId.entries()].map(([id, v]) => ({ id, ready: v.ready, agents: [...v.agents] }));
}
const isLive = (s?: SetupAuthSession): s is SetupAuthSession & { readonly state: 'running' | 'awaiting_user' } =>
  s?.state === 'running' || s?.state === 'awaiting_user';
const sessSig = (s: SetupAuthSession): string =>
  JSON.stringify([s.state, s.effective_action, s.challenge, s.message, s.guidance]);
const setAttrs = (el: Element, attrs?: Attrs): void => {
  if (attrs) for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
};
const ensureRec = <V>(m: Map<string, Record<string, V>>, k: string): Record<string, V> => {
  let v = m.get(k);
  if (!v) m.set(k, (v = {}));
  return v;
};
const toOpts = (xs: readonly string[]): SelectOption[] => xs.map((v) => ({ value: v, label: v }));

function createAgentsCtrl(host: HTMLElement, getSig: () => AbortSignal | null | undefined) {
  let transport: AgentsTransport = createHttpAgentsTransport();
  let clock: () => number = () => Date.now();
  let autoLoad = true;
  let offlineFn: (() => boolean) | null = null;
  let onOpenSettings: OpenSettingsFn | null = null;
  let runtimes: readonly RuntimeCatalogItem[] = [];
  let sessions: readonly AgentSessionRecord[] = [];
  let interactions: readonly PendingInteractionInfo[] = [];
  let fileCheckpoints: readonly FileCheckpointManifest[] = [];
  let sessionWakes: readonly QuotaAutoResumeRecord[] = [];
  let tape: readonly AgentEventEnvelope[] = [];
  let quota: QuotaOverviewResponse | null = null;
  let selRtId = '', selModel = '', selPreset = '', wsDraft = '', targetDraft = '', selSessId = '', promptDraft = '';
  let sessMode: 'open' | 'resume' | 'fork' = 'open';
  let setupExp = false, setupTouched = false;
  let confirmRevId = '', confirmRecKey = '', expCpId = '', sseSessId = '';
  let lastRevert: FileRevertOutcome | null = null, notice: NoticeState = null;
  let toasts: WorkingToastScope | null = null;
  let seq = 0, mutGen = 0, prunedGen = 0, epoch = 0, purgeEpoch = 0, refreshSeq = 0, loadCount = 0;
  let loadTried = false, lastRefSig = '';
  let netSettled = false, hasHydrated = false, cacheStale = false;
  let cacheCfg: AgentsCacheConfig = {};
  let sse: EventSourceLike | null = null, sseAbort: AbortController | null = null;
  let tickTimer: ReturnType<typeof setInterval> | null = null;
  let scrollEl: HTMLDivElement | null = null;
  let sticky: StickySectionsHandle | null = null;
  const setupByPlugin = new Map<string, PluginSetupReport>();
  const busy = new Map<string, { readonly t: number; readonly sub: string }>();
  const opt = new Map<string, Opt>();
  const qSel = new Map<string, Record<string, string[]>>();
  const qFree = new Map<string, Record<string, string>>();
  const elicitVals = new Map<string, Record<string, string | boolean>>();
  const denyReasons = new Map<string, string>();
  const authSess = new Map<string, SetupAuthSession>();
  const authPolls = new Map<string, ReturnType<typeof setTimeout>>();
  const verifyRecs = new Map<string, SetupVerifyResponse>();
  const secretDrafts = new Map<string, string>();
  const uid = `ag-${Math.random().toString(36).slice(2, 8)}`;

  const doc = (): Document => host.ownerDocument;
  const sig = (): AbortSignal | undefined => getSig() ?? undefined;
  const aborted = (): boolean => !!getSig()?.aborted;
  const offline = (): boolean => !!offlineFn?.() || doc()?.defaultView?.navigator?.onLine === false;
  const isAuthBlocked = (): boolean => !!cacheCfg.isAuthBlocked?.();
  const getCache = (): AgentsOfflineCacheLike | null => resolveAgentsOfflineCache(cacheCfg.explicitCache);
  const curScope = (): AgentsCacheScope => {
    const cache = getCache();
    const part = readCachePartition(cache);
    const expectedInstanceId = (cacheCfg.getExpectedInstanceId?.() ?? '').trim();
    const expectedPrincipalHash = (cacheCfg.getExpectedPrincipalHash?.() ?? '').trim();
    const storeId = (cacheCfg.getStoreId?.() ?? '').trim() || part?.storeId || 'default';
    return {
      storeId,
      expectedInstanceId,
      expectedPrincipalHash,
      partition: part,
      instanceId: expectedInstanceId || part?.instanceId || '',
      principalHash: expectedPrincipalHash || part?.principalHash || '',
      dbName: part?.dbName ?? '',
    };
  };
  const activeRt = (): RuntimeCatalogItem | undefined => runtimes.find((r) => r.runtime_id === selRtId);
  const restoreDraft = (raw: string): void => { promptDraft = promptDraft ? `${raw}\n${promptDraft}` : raw; };
  const prune = (gen: number, onlyEn = false): void => {
    for (const [k, e] of opt) if (e.g > 0 && e.g <= gen && (!onlyEn || k.startsWith('e:'))) opt.delete(k);
  };
  const stopPoll = (pid?: string): void => {
    if (pid) { const t = authPolls.get(pid); if (t !== undefined) { clearTimeout(t); authPolls.delete(pid); } return; }
    for (const t of authPolls.values()) clearTimeout(t);
    authPolls.clear();
  };
  const cancelRemote = (pid: string, sid?: string): void => {
    if (!offline() && transport.cancelAuth) void transport.cancelAuth(pid, sid).catch(() => {});
  };
  const wipeAuth = (pid: string, remote = false): void => {
    const cur = authSess.get(pid);
    stopPoll(pid); authSess.delete(pid);
    if (remote && isLive(cur)) cancelRemote(pid, cur.session_id);
  };
  const wipeDrafts = (pid?: string): void => {
    const pfx = pid ? `${pid}\0` : '';
    if (!pid) secretDrafts.clear();
    else for (const k of [...secretDrafts.keys()]) if (k.startsWith(pfx)) secretDrafts.delete(k);
    for (const n of host.querySelectorAll(DRAFT_SEL)) {
      if (!pid || (n.getAttribute(DRAFT_ATTR) ?? '').startsWith(pfx)) (n as HTMLInputElement).value = '';
    }
  };
  const clearPending = (): void => {
    epoch++;
    for (const [k, e] of opt) if (!e.g && k.startsWith('p:')) restoreDraft((e.v as PendingPrompt).raw);
    for (const m of [busy, opt, authSess, verifyRecs]) m.clear();
    stopPoll(); wipeDrafts(); toasts?.clear();
  };
  const closeSse = (): void => { sseAbort?.abort(); sseAbort = null; sse?.close(); sse = null; sseSessId = ''; };
  const clearDataState = (): void => {
    setupByPlugin.clear();
    runtimes = [];
    sessions = [];
    interactions = [];
    fileCheckpoints = [];
    sessionWakes = [];
    tape = [];
    quota = null;
    selRtId = '';
    selModel = '';
    selPreset = '';
    wsDraft = '';
    targetDraft = '';
    selSessId = '';
    promptDraft = '';
    confirmRevId = '';
    confirmRecKey = '';
    expCpId = '';
    lastRevert = null;
    setupExp = false;
    setupTouched = false;
    netSettled = false;
    hasHydrated = false;
    loadTried = false;
    cacheStale = false;
    closeSse();
  };
  const keyEvict = new Map<string, number>();
  const evictCache = (mode: 'auth' | 'forbidden' | 'purge', sc = curScope()): void => {
    const cache = getCache();
    const key = agentsSnapKey(sc.storeId);
    if (mode === 'forbidden') keyEvict.set(key, (keyEvict.get(key) ?? 0) + 1);
    else purgeEpoch++;
    if (!cache) return;
    if (mode === 'auth') {
      cache.clearMemory?.();
      if (cacheMatchesScope(cache, sc)) void cache.deletePage?.(key)?.catch(() => {});
      void cache.handleAuthRequired?.()?.catch(() => {});
    } else if (mode === 'forbidden') {
      if (cacheMatchesScope(cache, sc)) void cache.deletePage?.(key)?.catch(() => {});
    } else {
      cache.clearMemory?.();
      if (cacheMatchesScope(cache, sc)) void cache.deletePage?.(key)?.catch(() => {});
    }
  };
  const wipeAll = (mode: 'auth' | 'forbidden' | 'purge' | 'scope', sc = curScope()): void => {
    if (mode !== 'scope') evictCache(mode, sc);
    clearPending();
    clearDataState();
    if (host.isConnected) render();
  };
  const applyCachedSnapshot = (snap: AgentsCachedSnapshot, stale: boolean): void => {
    setupByPlugin.clear();
    for (const r of snap.plugins) setupByPlugin.set(r.plugin, r);
    runtimes = snap.runtimes;
    sessions = snap.sessions;
    quota = snap.quota;
    hasHydrated = true;
    cacheStale = stale;
    syncDefaultRt();
    if (!selSessId || !sessions.some((x) => x.session_id === selSessId)) selSessId = sessions[0]?.session_id ?? '';
  };
  const hydrateFromL1 = (): boolean => {
    if (isAuthBlocked()) return false;
    const cache = getCache(), sc = curScope();
    if (!cacheMatchesScope(cache, sc) || typeof cache.peekPage !== 'function') return false;
    let hit: { readonly payload: unknown; readonly stale?: boolean } | null = null;
    try {
      const p = sc.partition;
      hit = cache.peekPage(agentsSnapKey(sc.storeId), {
        allowStale: true,
        ...(p
          ? { instanceId: p.instanceId, principalHash: p.principalHash, storeId: sc.storeId }
          : { storeId: sc.storeId }),
      });
    } catch {
      return false;
    }
    if (!hit) return false;
    const parsed = parseAgentsSnapshot(hit.payload);
    if (!parsed) return false;
    applyCachedSnapshot(parsed, Boolean(hit.stale));
    return true;
  };
  const persistSnapshot = (ep: number, pEp: number, kEp: number, sc: AgentsCacheScope, key: string): void => {
    const cache = getCache();
    if (aborted() || isAuthBlocked() || ep !== epoch || pEp !== purgeEpoch || (keyEvict.get(key) ?? 0) !== kEp || !cacheMatchesScope(cache, sc)) return;
    const payload: AgentsCachedSnapshot = {
      v: 1,
      saved_at_ms: clock(),
      runtimes,
      plugins: [...setupByPlugin.values()],
      sessions,
      quota,
    };
    void cache.putPage({
      key,
      scopeKey: 'snap',
      kind: 'snap',
      payload: payload as unknown as JsonValue,
      stale: false,
    }).then(() => {
      if (pEp !== purgeEpoch || isAuthBlocked()) {
        cache.clearMemory?.();
        void cache.deletePage?.(key)?.catch(() => {});
      } else if ((keyEvict.get(key) ?? 0) !== kEp) {
        void cache.deletePage?.(key)?.catch(() => {});
      }
    }, () => {});
  };
  const stop = (): void => {
    clearPending(); closeSse();
    sticky?.destroy(); sticky = null; scrollEl = null;
    if (tickTimer !== null) { clearInterval(tickTimer); tickTimer = null; }
  };
  const rtOn = (rt: RuntimeCatalogItem): boolean => {
    const o = opt.get(`e:${rt.plugin_id}`);
    return o ? !!o.v : rt.enabled;
  };
  const effSetup = (rt: RuntimeCatalogItem): PluginSetupReport | undefined => {
    const rep = setupByPlugin.get(rt.plugin_id) ?? rt.setup;
    const mOv = opt.get(`m:${rt.plugin_id}`)?.v as CredentialMode | undefined;
    if (!rep || !mOv || mOv === rep.credential_mode) return rep;
    const { effective_access: _e, precedence_note: _n, ...rest } = rep;
    const next: PluginSetupReport = { ...rest, credential_mode: mOv };
    return { ...next, effective_access: resolveDualTrack(next).effective_access };
  };
  const rtReady = (rt: RuntimeCatalogItem): boolean => rtOn(rt) && (effSetup(rt)?.state ?? 'ready') === 'ready';
  const notify = (tone: 'ok' | 'warn' | 'danger' | 'info', title: string, desc?: string, show = !!desc): void => {
    if (show) notice = { tone, text: title, ...(desc ? { code: desc } : {}) };
    toasts?.emit({ title, ...(desc ? { description: desc } : {}), tone, durationMs: 3500 });
    if (show) render();
  };
  const failLocal = (err: unknown): void => { notice = { tone: 'danger', text: classifyAgentsError(err).message }; render(); };
  const setLoadErr = (err: unknown): void => {
    const i = classifyAgentsError(err);
    if (i.kind === 'auth') {
      evictCache('auth');
      clearPending();
      clearDataState();
    } else if (isForbiddenError(err)) {
      evictCache('forbidden');
      clearPending();
      clearDataState();
    }
    if (i.kind !== 'abort') notice = { tone: 'danger', text: i.message, ...(i.code ? { code: i.code } : {}) };
  };

  const el = <K extends keyof HTMLElementTagNameMap>(tag: K, cls?: string, text?: string, attrs?: Attrs, ...kids: Kid[]): HTMLElementTagNameMap[K] => {
    const n = doc().createElement(tag);
    if (cls) n.className = cls;
    if (text !== undefined) n.textContent = text;
    setAttrs(n, attrs);
    for (const k of kids) if (k) n.append(k);
    return n;
  };
  const box = <K extends keyof HTMLElementTagNameMap>(tag: K, cls: string, attrs: Attrs | undefined, ...kids: Kid[]): HTMLElementTagNameMap[K] =>
    el(tag, cls, undefined, attrs, ...kids);
  const div = (cls: string, ...kids: Kid[]): HTMLDivElement => box('div', cls, undefined, ...kids);
  const inline = (...kids: Kid[]): HTMLDivElement => div('ag-row-inline', ...kids);
  const acts = (...kids: Kid[]): HTMLDivElement => div('ag-setup-row-actions', ...kids);
  const code = (t: string, cls = 'ag-code', a?: Attrs): HTMLElement => el('code', cls, t, a);
  const muted = (t: string, tag: 'span' | 'p' = 'span'): HTMLElement => el(tag, 'ag-muted', t);
  /** Plugin help text marks commands with backticks; show those as code. */
  const noteP = (t: string, a?: Attrs, cls = 'ag-row-note'): HTMLParagraphElement =>
    el('p', cls, undefined, a, ...t.split(/`([^`]+)`/).map((s, i) => (i % 2 ? code(s) : s)));
  const pill = (lbl: string, tone: StatusTone, extra = ''): HTMLSpanElement =>
    el('span', extra ? `ag-pill ${extra}` : 'ag-pill', lbl, { 'data-tone': tone });
  const extLink = (lbl: string, href?: string, tid?: string): HTMLAnchorElement | null => {
    const safe = safeHttpsUrl(href);
    return safe ? el('a', 'ag-link', lbl, { href: safe, target: '_blank', rel: 'noopener noreferrer', ...(tid ? { 'data-testid': tid } : {}) }) : null;
  };
  const wakeSpan = (cls: string, w: QuotaAutoResumeRecord, cd: string | null, tid?: string): HTMLSpanElement =>
    el('span', cls, wakeText(w.attempt, w.max_retries, cd), {
      'data-wake-at-ms': String(w.wake_at_ms),
      'data-wake-attempt': String(w.attempt),
      'data-wake-max': String(w.max_retries),
      ...(tid ? { 'data-testid': tid } : {}),
    });
  const mkInp = (attrs: Attrs, val: string, onInput: (v: string) => void, cls = 'ag-input'): HTMLInputElement => {
    const i = el('input', cls, undefined, attrs);
    i.value = val;
    i.addEventListener('input', () => onInput(i.value));
    return i;
  };
  const selField = (id: string, lbl: string, opts: readonly SelectOption[], val: string, tid: string, onChange: (v: string) => void): HTMLDivElement => {
    defineSelect();
    const s = doc().createElement('imp-select') as ImpSelect;
    s.className = 'ag-select-host';
    setAttrs(s, { 'aria-labelledby': id, 'data-testid': tid });
    s.options = opts; s.value = val;
    s.addEventListener('change', () => onChange(s.value));
    return div('ag-field', el('span', 'ag-label', lbl, { id }), s);
  };
  const txtField = (id: string, lbl: string, placeholder: string, val: string, tid: string, onInput: (v: string) => void, type = 'text'): HTMLDivElement =>
    div('ag-field', el('label', 'ag-label', lbl, { for: id }), mkInp({ id, type, placeholder, 'data-testid': tid }, val, onInput));
  const btn = (cls: string, lbl: string, onClick: () => void, tid?: string, o?: BtnOpts): HTMLButtonElement => {
    const cur = o?.key ? busy.get(o.key) : undefined;
    const act = !!(cur && (!o?.sub || cur.sub === o.sub));
    const b = el('button', cls, act && o?.busy ? o.busy : lbl, {
      type: 'button',
      ...(tid ? { 'data-testid': tid } : {}),
      ...(act ? { 'aria-busy': 'true' } : {}),
      ...o?.attrs,
    });
    b.disabled = !!(cur || o?.disabled);
    b.addEventListener('click', onClick);
    return b;
  };
  const ab = (v: string, lbl: string, fn: () => void, tid?: string, o?: BtnOpts, sz = 'sm'): HTMLButtonElement =>
    btn(`ag-btn ag-btn-${v}${sz ? ` ag-btn-${sz}` : ''}`, lbl, fn, tid, o);
  const setupLink = (lbl: string, tid: string, section = 'providers'): HTMLAnchorElement => {
    const href = `?view=settings&section=${encodeURIComponent(section)}`;
    const a = el('a', 'ag-btn ag-btn-secondary ag-btn-sm', lbl, { href, 'data-testid': tid });
    a.addEventListener('click', (ev) => {
      if (!onOpenSettings || ev.button !== 0 || ev.metaKey || ev.ctrlKey || ev.shiftKey || ev.altKey) return;
      ev.preventDefault(); onOpenSettings(section, href);
    });
    return a;
  };
  const sRow = (a: Attrs, top: Kid[], rest: Kid[], right?: Kid, cls = 'ag-setup-row'): HTMLDivElement =>
    box('div', cls, a, div('ag-setup-row-main', inline(...top), ...rest), right);
  const sGrp = (title: string, k: Kid[], tid?: string): HTMLDivElement =>
    box(
      'div', 'ag-setup-group',
      { 'data-imp-sticky-section': '1', ...(tid ? { 'data-testid': tid } : {}) },
      el('h3', 'ag-group-title imp-section-sticky-head', title, { 'data-imp-sticky-head': '1', 'data-imp-sticky-collapsed': 'false' }),
      ...k,
    );
  const cpBtn = (val: string, lbl: string, txt: string, v: string, tid?: string): HTMLButtonElement =>
    ab(v, txt, () => { void copyText(val).then((ok) => { if (ok) notify('info', `Copied ${lbl}`); }); }, tid, undefined, 'xs');
  const cmdCopy = (cmd: string, lbl: string): HTMLDivElement =>
    div('ag-cmd-row', code(cmd, 'ag-cmd-preview'), cpBtn(cmd, lbl, 'Copy', 'ghost'));
  const ask = (
    title: string,
    description: string,
    confirmLabel: string,
    tone: 'warn' | 'danger',
    reversibility: 'two-way' | 'one-way' = 'one-way',
  ): Promise<boolean> => {
    if (offline()) { notify('warn', 'Unavailable offline', AGENTS_OFFLINE_CODE); return Promise.resolve(false); }
    defineConfirmGate();
    const s = sig();
    return confirmGate({ title, description, confirmLabel, cancelLabel: 'Cancel', tone, reversibility, requireTrusted: true, ...(s ? { signal: s } : {}), host: doc().body ?? host });
  };

  const schedulePoll = (pid: string, sid: string): void => {
    stopPoll(pid);
    if (!aborted() && transport.getAuthStatus) authPolls.set(pid, setTimeout(() => { authPolls.delete(pid); void pollAuth(pid, sid); }, 1200));
  };
  const pollAuth = async (pid: string, sid: string): Promise<void> => {
    const cur = authSess.get(pid);
    if (aborted() || !transport.getAuthStatus || cur?.session_id !== sid || !isLive(cur)) return;
    if (offline()) { schedulePoll(pid, sid); return; }
    try {
      const res = await transport.getAuthStatus(pid), s = res.session;
      if (aborted() || authSess.get(pid)?.session_id !== sid) return;
      if (isLive(s)) {
        const ch = sessSig(cur) !== sessSig(s);
        authSess.set(pid, s);
        if (ch) render();
        schedulePoll(pid, sid);
        return;
      }
      wipeAuth(pid);
      if (res.setup) setupByPlugin.set(pid, res.setup);
      const st = s?.state, ok = st === 'completed' || (!s && res.ok && !!(res.setup && resolveDualTrack(res.setup).cli_access.authenticated));
      notify(ok ? 'ok' : st === 'cancelled' ? 'info' : 'danger', s?.message || res.message || (ok ? `Signed in to ${pid} CLI.` : 'CLI sign-in ended.'), undefined, true);
      await refreshAll();
    } catch (err) {
      if (aborted()) return;
      if (classifyAgentsError(err).kind === 'auth') { wipeAll('auth'); return; }
      if (authSess.get(pid)?.session_id === sid) schedulePoll(pid, sid);
    }
  };
  const cancelAuth = (pid: string, name: string): void => {
    const cur = authSess.get(pid);
    if (!cur) return;
    wipeAuth(pid);
    if (!transport.cancelAuth || offline()) { render(); return; }
    void runAction(`auth:${pid}`, `Cancelling ${name} sign-in…`, () =>
      transport.cancelAuth!(pid, cur.session_id).then((r) => {
        if (r.setup) setupByPlugin.set(pid, r.setup);
        return `Cancelled ${name} CLI sign-in.`;
      }), { sub: 'cancel' });
  };

  const syncDefaultRt = (): void => {
    if (!runtimes.length) return;
    const act = activeRt() ?? runtimes.find(rtReady) ?? runtimes.find(rtOn) ?? runtimes[0];
    if (!act) return;
    selRtId = act.runtime_id;
    if (!selModel || (act.models.length && !act.models.includes(selModel))) selModel = act.models[0] ?? '';
    selPreset = act.presets.length ? (act.presets.includes(selPreset) ? selPreset : act.presets[0] ?? '') : '';
    if (!setupTouched) {
      const on = rtOn(act);
      setupExp = setupStateMeta(effSetup(act)?.state, on).needsAttention || !on;
    }
  };
  const attachSse = (sid: string, afterSeq: number): void => {
    if (!transport.openEvents || !getSig() || (sse && sseSessId === sid)) return;
    closeSse();
    const ac = (sseAbort = new AbortController());
    sseSessId = sid;
    const es = (sse = transport.openEvents(sid, afterSeq, ac.signal));
    es.addEventListener('agent.event', (ev: MessageEvent) => {
      if (ac.signal.aborted || selSessId !== sid) return;
      try {
        const parsed = JSON.parse(String(ev.data)) as unknown;
        if (!isPlainRecord(parsed) || typeof parsed['seq'] !== 'number') return;
        const env = parsed as unknown as AgentEventEnvelope;
        tape = mergeTapeEnvelopes(tape, [env]);
        const k = isPlainRecord(env.event) ? String(env.event['kind'] ?? '') : '';
        if (k === 'interaction_requested' || k === 'turn_completed' || k === 'diff_updated') void refreshAll();
        else render();
      } catch { /* ignore malformed SSE frame */ }
    });
  };
  const hydrateSess = async (sid: string, s?: AbortSignal, ep = epoch): Promise<void> => {
    const [det, tp] = await Promise.all([transport.fetchSession(sid, s), transport.fetchTape(sid, 0, s)]);
    if (s?.aborted || ep !== epoch || selSessId !== sid) return;
    sessions = sessions.map((x) => (x.session_id === sid ? det.session : x));
    fileCheckpoints = det.file_checkpoints ?? [];
    sessionWakes = det.quota_wakes ?? [];
    interactions = [...interactions.filter((i) => i.session_id !== sid), ...(det.pending_interactions ?? [])];
    tape = mergeTapeEnvelopes(sseSessId === sid ? tape : [], tp);
    attachSse(sid, tape[tape.length - 1]?.seq ?? 0);
  };
  const refreshAll = async (force = true, skipL2 = false): Promise<void> => {
    if (aborted() || isAuthBlocked()) return;
    const s = sig(), ep = epoch, pEp = purgeEpoch, gen = mutGen, rSeq = ++refreshSeq;
    const sc = curScope(), snapKey = agentsSnapKey(sc.storeId), kEp = keyEvict.get(snapKey) ?? 0;
    const stale = (): boolean => !!s?.aborted || ep !== epoch || pEp !== purgeEpoch || (keyEvict.get(snapKey) ?? 0) !== kEp || rSeq !== refreshSeq;
    const cache = getCache();
    const usableCache = cacheMatchesScope(cache, sc) ? cache : null;
    const l2Promise: Promise<boolean> = !skipL2 && !hasHydrated && usableCache
      ? usableCache.getPage(snapKey).then((hit) => {
          if (!!s?.aborted || ep !== epoch || pEp !== purgeEpoch || (keyEvict.get(snapKey) ?? 0) !== kEp || netSettled || isAuthBlocked() || !hit) return false;
          const parsed = parseAgentsSnapshot(hit.payload);
          if (!parsed) return false;
          applyCachedSnapshot(parsed, Boolean(hit.stale));
          if (!s?.aborted) render();
          return true;
        }, () => false)
      : Promise.resolve(false);
    if (offline()) {
      await l2Promise;
      loadTried = true;
      if (!stale()) render();
      return;
    }
    if (!force && !cacheCfg.isDirectStore?.() && usableCache && isAllMonolithFresh(usableCache, sc.storeId)) {
      if (!hasHydrated) await l2Promise;
      if (!stale() && hasHydrated && !cacheStale) {
        render();
        return;
      }
    }
    loadCount++;
    try {
      let setupOk = true;
      const [rtR, suR, seR, qR] = await Promise.all([
        transport.fetchRuntimes(s),
        transport.fetchPluginsSetup(s).catch((err: unknown) => {
          const info = classifyAgentsError(err);
          if (info.kind === 'auth' || isForbiddenError(err)) throw err;
          setupOk = false;
          return { ok: true, plugins: [] as readonly PluginSetupReport[] };
        }),
        transport.fetchSessions(s),
        transport.fetchQuota(undefined, s),
      ]);
      if (stale()) return;
      if (setupOk) {
        setupByPlugin.clear();
        for (const r of suR.plugins ?? []) setupByPlugin.set(r.plugin, r);
      }
      runtimes = rtR.runtimes ?? [];
      sessions = seR.sessions ?? [];
      interactions = seR.pending_interactions ?? [];
      quota = qR;
      netSettled = true;
      hasHydrated = true;
      cacheStale = false;
      prunedGen = Math.max(prunedGen, gen);
      prune(gen, true);
      syncDefaultRt();
      if (!selSessId || !sessions.some((x) => x.session_id === selSessId)) selSessId = sessions[0]?.session_id ?? '';
      if (selSessId) await hydrateSess(selSessId, s, ep);
      else { fileCheckpoints = []; sessionWakes = []; tape = []; closeSse(); }
      if (!stale()) {
        prune(gen);
        persistSnapshot(ep, pEp, kEp, sc, snapKey);
      }
    } catch (err) {
      if (!stale()) setLoadErr(err);
    } finally {
      loadCount = Math.max(0, loadCount - 1);
      if (!s?.aborted) loadTried = true;
      if (!s?.aborted && (rSeq === refreshSeq || !loadCount)) render();
    }
  };
  const selectSession = async (sid: string): Promise<void> => {
    selSessId = sid; confirmRevId = ''; lastRevert = null;
    const s = sig();
    try { await hydrateSess(sid, s, epoch); } catch (err) { if (!s?.aborted) setLoadErr(err); }
    if (!s?.aborted) render();
  };
  const selectRuntime = (rid: string): void => {
    const prev = activeRt()?.plugin_id;
    if (prev && selRtId !== rid) { wipeAuth(prev, true); wipeDrafts(prev); }
    selRtId = rid; confirmRecKey = ''; setupTouched = false;
    syncDefaultRt(); render();
  };
  const updateCountdowns = (): void => {
    if (doc()?.visibilityState === 'hidden' || (typeof host.closest === 'function' && host.closest('[hidden],[data-pane-inactive="true"]'))) return;
    const now = clock(), cdOf = (n: Element, a: string) => formatResetCountdown(Number(n.getAttribute(a)), now);
    for (const n of host.querySelectorAll('[data-reset-at-ms]')) {
      const cd = cdOf(n, 'data-reset-at-ms');
      if (cd !== null) n.textContent = `Resets ${cd}`;
    }
    for (const n of host.querySelectorAll('[data-wake-at-ms]')) {
      n.textContent = wakeText(n.getAttribute('data-wake-attempt') ?? '1', n.getAttribute('data-wake-max') ?? '3', cdOf(n, 'data-wake-at-ms'));
    }
  };
  const cancelWake = (sid: string, done: string): void => {
    void runAction(`wake:${sid}`, 'Cancelling auto-resume…', () => transport.cancelQuotaWake(sid).then(() => done), { ov: [`w:${sid}`, true], keep404: true });
  };
  const toggleRt = (pid: string, name: string, next: boolean, fromUndo = false): void => {
    const stem = next ? 'Enabl' : 'Disabl';
    void runAction(`toggle:${pid}`, `${stem}ing ${name}…`, () => transport.togglePlugin(pid, next).then(() => `${stem}ed ${name}.`), {
      ov: [`e:${pid}`, next],
      ...(!fromUndo ? { undo: () => toggleRt(pid, name, !next, true) } : {}),
    });
  };
  const runAction = async (key: string, working: string, fn: () => Promise<string | void>, o: ActionOpts = {}): Promise<void> => {
    const s = getSig(), ts = toasts;
    if (s?.aborted || busy.has(key)) return;
    if (offline()) { notify('warn', 'Unavailable offline', AGENTS_OFFLINE_CODE); return; }
    const t = ++seq, ep = epoch, ok = o.ov?.[0], prev = ok ? opt.get(ok) : undefined;
    const dead = (): boolean => !!s?.aborted || ep !== epoch;
    const unbusy = (): boolean => (busy.get(key)?.t === t ? busy.delete(key) : false);
    const commit = (): void => { const c = ok ? opt.get(ok) : undefined; if (c?.t === t) c.g = ++mutGen; };
    const revert = (): void => {
      if (ok && opt.get(ok)?.t === t) {
        if (prev && prev.g > prunedGen) opt.set(ok, prev); else opt.delete(ok);
      }
      o.rollback?.();
    };
    busy.set(key, { t, sub: o.sub ?? '' });
    if (ok && o.ov) opt.set(ok, { t, g: 0, v: o.ov[1] });
    o.apply?.(); notice = null;
    const wt = ts?.open(working) ?? null;
    render();
    let raw: string | void;
    try { raw = await fn(); } catch (err) {
      if (dead()) { ts?.dismiss(wt); return; }
      unbusy();
      const { kind, code: cd, message } = classifyAgentsError(err);
      if (kind === 'auth') { evictCache('auth'); clearPending(); notice = { tone: 'danger', text: message, code: cd || 'auth_required' }; }
      else if (kind === 'abort') { revert(); ts?.dismiss(wt); }
      else {
        const k404 = kind === 'not_found' && !!o.keep404, off = kind === 'offline';
        if (k404) commit(); else revert();
        const tone = kind === 'conflict' || off || k404 ? 'warn' : 'danger';
        const desc = off ? AGENTS_OFFLINE_CODE : kind === 'taint' ? 'E_TAINT_BLOCKED' : undefined;
        notice = { tone, text: message, ...(cd ? { code: cd } : {}) };
        ts?.settle(wt, { title: message, ...(desc ? { description: desc } : {}), tone, durationMs: off ? 3500 : 5000 });
      }
      render();
      if (kind === 'conflict' || kind === 'not_found') await refreshAll();
      return;
    }
    if (dead()) { ts?.dismiss(wt); return; }
    if (ok) unbusy();
    commit();
    const msg = typeof raw === 'string' && raw.trim() ? raw : '';
    if (msg) notice = { tone: 'ok', text: msg };
    ts?.settle(wt, { title: msg || o.okTitle || 'Done.', tone: 'ok', durationMs: o.undo ? 5000 : 3000, ...(o.undo ? { undo: o.undo } : {}) });
    if (ok) render();
    await refreshAll();
    if (dead()) return;
    const dropped = !!(o.drop && !loadCount && ok && opt.get(ok)?.t === t && opt.delete(ok));
    if (unbusy() || dropped) render();
  };

  const renderQuotaPill = (it: QuotaPillViewModel): HTMLElement => {
    const metric = it.remainingPct !== null
      ? (it.exhausted && !it.remainingPct ? 'Exhausted' : `${it.remainingPct}% left`)
      : it.exhausted ? 'Rate limited' : it.totalTokens > 0 ? `${formatCompactTokens(it.totalTokens)} tok` : '';
    const cost = it.isSubscription ? 'Included' : it.billedUsd > 0 ? `$${it.billedUsd.toFixed(2)}` : '';
    const w = it.activeWake;
    return box(
      'div', 'ag-quota-pill', { 'data-tone': it.tone, 'data-bucket-key': it.bucketKey, 'data-testid': 'quota-pill' },
      el('span', 'ag-dot', '', { 'data-tone': it.tone, 'aria-hidden': 'true' }),
      code(it.shortLabel, 'ag-quota-key', { title: it.bucketKey }),
      metric && el('span', 'ag-quota-metric', metric),
      cost && el('span', 'ag-quota-cost', cost),
      it.resetAtMs !== null && it.resetCountdown !== null && el('span', 'ag-quota-reset', `Resets ${it.resetCountdown}`, { 'data-reset-at-ms': String(it.resetAtMs), 'data-testid': 'quota-reset-countdown' }),
      w && wakeSpan('ag-quota-wake', w, it.wakeCountdown, 'quota-autoresume-badge'),
      w && ab('ghost', 'Cancel', () => cancelWake(w.session_id, `Cancelled quota auto-resume for ${w.session_id}.`), 'quota-autoresume-cancel', { key: `wake:${w.session_id}`, busy: 'Cancelling…', attrs: { 'aria-label': `Cancel auto-resume for ${it.bucketKey}` } }, 'xs'),
    );
  };

  const renderSetupDrawer = (rt: RuntimeCatalogItem, rep: PluginSetupReport, dual: DualTrackView, off: boolean, close: () => void): HTMLElement => {
    const pid = rt.plugin_id, name = rt.display_name, { cli_access: cli, api_access: api, effective_access: eff } = dual;
    const hasBoth = cli.declared && api.declared, rawS = authSess.get(pid), live = isLive(rawS) ? rawS : null;
    const vRec = verifyRecs.get(pid), curMode: CredentialMode = dual.credential_mode === 'subscription' ? CLI_LOGIN : dual.credential_mode;
    const bins = rep.binaries ?? [], secs = rep.secrets ?? [], canAuth = !!transport.startAuth, canVer = !!transport.verifySetup, ak = `auth:${pid}`;
    const arm = (ck: string, bk: string, w: string, fn: () => Promise<string>): void => {
      if (confirmRecKey !== ck) { confirmRecKey = ck; render(); return; }
      void runAction(bk, w, fn, { apply: () => { confirmRecKey = ''; } });
    };
    const runAuth = async (action: 'login' | 'device_login' | 'logout'): Promise<void> => {
      const isDev = action === DEV_LOGIN, isOut = action === 'logout', ep = epoch;
      const lbl = isDev ? 'Start device code' : isOut ? 'Sign out' : 'Sign in';
      if (offline()) { notify('warn', 'Unavailable offline', AGENTS_OFFLINE_CODE); return; }
      if (isOut) {
        const desc = `Runs declared CLI sign-out for ${name}. Stored API keys stay intact, and you can sign back in anytime.`;
        if (!(await ask(`${lbl} for ${name}?`, desc, lbl, 'warn', 'two-way')) || aborted() || ep !== epoch) return;
        wipeAuth(pid);
      }
      await runAction(ak, `${lbl} (${name})…`, async () => {
        const res = await transport.startAuth!(pid, { action, confirmed: true }), s = res.session;
        if (aborted() || ep !== epoch) return;
        if (isLive(s)) {
          if (!setupExp || activeRt()?.plugin_id !== pid) { cancelRemote(pid, s.session_id); return; }
          authSess.set(pid, s); schedulePoll(pid, s.session_id);
          return isDev ? 'Device code ready.' : 'CLI sign-in started.';
        }
        wipeAuth(pid);
        if (res.setup) setupByPlugin.set(pid, res.setup);
        verifyRecs.delete(pid);
        if (!res.ok || (s && s.state !== 'completed')) throw new Error(s?.message || res.message || `CLI ${action} failed.`);
        return s?.message || res.message || `Signed ${isOut ? 'out of' : 'in to'} ${name} CLI.`;
      }, { sub: action });
    };
    const vBtn = (t: SetupVerifyTarget, lbl: string, tid: string, v = 'ghost') => ab(v, lbl, () => {
      const w = t === 'auth' ? 'CLI sign-in' : t === 'secret' ? 'API key' : 'CLI & API key';
      void runAction(`ver:${pid}`, `Verifying ${name} ${w}…`, async () => {
        const res = await transport.verifySetup!(pid, { target: t });
        verifyRecs.set(pid, { ...res, target: res.target ?? t });
        if (res.setup) setupByPlugin.set(pid, res.setup);
        if (!res.ok) throw new Error(res.message || `${name} ${w} verification failed.`);
        return res.message || `Verified ${name} ${w}.`;
      }, { sub: t });
    }, tid, { key: `ver:${pid}`, sub: t, busy: 'Verifying…', disabled: off });

    const presets = bins.length >= 2 && !cli.has_login && !cli.has_device_login ? (() => {
      const cmds = new Map<string, string>();
      for (const m of `${cli.help ?? ''} ${rep.auth?.help ?? ''}`.matchAll(/`([^`]+)`/g)) {
        const raw = m[1]?.trim() ?? '', prog = raw.split(/\s+/)[0] ?? '';
        if (prog && !cmds.has(prog) && !raw.includes('=')) cmds.set(prog, raw);
      }
      return bins.map((b) => sRow(
        { 'data-testid': 'setup-preset-row', 'data-preset-binary': b.binary },
        [el('span', 'ag-row-title', b.name), code(b.binary), pill(b.state === 'ready' ? 'CLI installed' : 'Not installed', b.state === 'ready' ? 'ok' : 'neutral')],
        [cmds.get(b.binary) && cmdCopy(cmds.get(b.binary)!, `${b.name} login command`)],
      ));
    })() : [];

    const recDev = !!(cli.device_auth_recommended && cli.has_device_login);
    const devB = canAuth && cli.has_device_login && ab(recDev && !cli.authenticated ? 'primary' : 'secondary', 'Device code', () => { void runAuth(DEV_LOGIN); }, 'cli-device-login', { key: ak, sub: DEV_LOGIN, busy: 'Starting…', disabled: off });
    const pTgt: SetupVerifyTarget = hasBoth ? 'both' : cli.declared ? 'auth' : 'secret';

    const drawer = box(
      'div', 'ag-setup-drawer', { 'data-testid': 'runtime-setup-panel' },
      off && noteP(`Offline — actions disabled (${AGENTS_OFFLINE_CODE}).`, { 'data-testid': 'setup-offline-note', 'data-code': AGENTS_OFFLINE_CODE }),
      rep.next_action && noteP(rep.next_action, undefined, 'ag-setup-next'),
      bins.length > 0 && sGrp(
        rep.require_any_binary ? 'CLI Binaries (any one satisfies runtime)' : 'CLI Binaries',
        bins.map((bin) => {
          const bm = setupStateMeta(bin.state, true), b = bin.binary, bk = `bin:${pid}:${b}`;
          const rec = bin.install_recipes?.find((r) => r.prerequisite_present) ?? bin.install_recipes?.[0];
          const inst = !!(rec && bin.state !== 'ready'), rk = inst ? `install:${pid}:${b}:${rec!.id}` : `uninstall:${pid}:${b}`, armed = confirmRecKey === rk;
          return sRow(
            { 'data-binary': b, 'data-testid': 'setup-binary-row' },
            [el('span', 'ag-row-title', bin.name), code(b), pill(bm.label, bm.tone), bin.detected_version ? muted(`v${bin.detected_version}`) : bin.min_version && muted(`requires >= ${bin.min_version}`)],
            [bin.diagnostic && noteP(bin.diagnostic), inst && code(rec!.command, 'ag-cmd-preview')],
            acts(
              inst
                ? ab(armed ? 'primary' : 'secondary', armed ? 'Confirm install' : rec!.label || `Install ${b}`, () => arm(rk, bk, `Installing ${b}…`, () => transport.installBinary(pid, { binary: b, recipe_id: rec!.id, confirmed: true }).then(() => `Installed ${b} for ${name}.`)), `install-binary-${b}`, { key: bk, busy: 'Installing…', disabled: !rec!.prerequisite_present })
                : bin.installed_by_imp && !!bin.uninstall_recipes?.length && ab('ghost', armed ? 'Confirm uninstall' : 'Uninstall', () => arm(rk, bk, `Uninstalling ${b}…`, () => transport.uninstallBinary(pid, { binary: b, confirmed: true }).then(() => `Uninstalled ${b}.`)), `uninstall-binary-${b}`, { key: bk, busy: 'Uninstalling…' }),
              extLink('Docs', bin.docs_url),
            ),
          );
        }),
      ),
      hasBoth && sGrp('Active Access', [sRow(
        { 'data-testid': 'setup-mode-row' },
        [el('span', 'ag-row-title', 'Credential mode'), pill(`Active: ${eff === CLI_LOGIN ? 'CLI login' : eff === API_KEY ? 'API key' : 'None'}`, eff === 'unconfigured' ? 'warn' : 'ok')],
        [noteP(dual.precedence_note || (curMode === CLI_LOGIN ? 'CLI login scrubs API keys and bills your subscription.' : curMode === API_KEY ? 'API key uses metered billing only.' : 'Auto prefers stored API key, then active CLI login, then ambient env.'))],
        box('div', 'ag-segmented', { role: 'group', 'aria-label': `${name} credential mode` }, ...CRED_MODES.map(([m, lbl]) =>
          btn('ag-seg-btn', lbl, () => {
            if (transport.setCredentialMode && curMode !== m) void runAction(`mode:${pid}`, `Switching ${name} to ${lbl}…`, () => transport.setCredentialMode!(pid, m).then(() => `${name} mode set to ${lbl}.`), { ov: [`m:${pid}`, m] });
          }, `credential-mode-${m}`, { key: `mode:${pid}`, disabled: off || !transport.setCredentialMode, attrs: { 'aria-pressed': String(curMode === m) } }))),
      )]),
      cli.declared && sGrp('CLI Sign-In (Subscription)', [
        sRow(
          { 'data-testid': 'setup-auth-row' },
          [el('span', 'ag-row-title', cli.label || `${name} CLI sign-in`), pill(live ? 'Awaiting sign-in' : cli.authenticated ? 'CLI signed in' : 'Not signed in', live ? 'info' : cli.authenticated ? 'ok' : 'warn'), eff === CLI_LOGIN && pill('Active', 'ok')],
          [
            live && box(
              'div', 'ag-auth-challenge', { 'data-testid': 'setup-auth-challenge', role: 'status' },
              el('span', 'ag-row-title', `Complete ${live.effective_action === DEV_LOGIN ? 'device-code' : 'CLI'} sign-in`),
              live.message && noteP(live.message),
              acts(
                extLink('Open sign-in page', live.challenge?.verification_url, 'auth-challenge-link'),
                live.challenge?.user_code && code(live.challenge.user_code, 'ag-code ag-auth-code', { 'data-testid': 'auth-user-code' }),
                live.challenge?.user_code && cpBtn(live.challenge.user_code, 'device code', 'Copy code', 'secondary', 'auth-copy-code'),
                ab('ghost', 'Cancel', () => cancelAuth(pid, name), 'auth-cancel-btn', { key: ak, sub: 'cancel', busy: 'Cancelling…' }, 'xs'),
              ),
            ),
            cli.requires_terminal && !live && noteP('Requires an interactive terminal — run the command below in your terminal, then click Verify CLI.'),
            recDev && !live && noteP('Remote/headless host — Device code recommended.'),
            !!cli.login_cmd?.length && cmdCopy(cli.login_cmd.join(' '), 'CLI sign-in command'),
            !!cli.device_login_cmd?.length && cmdCopy(cli.device_login_cmd.join(' '), 'device-code command'),
            cli.help && noteP(cli.help),
            extLink('CLI sign-in docs', cli.docs_url),
          ],
          !live && acts(
            recDev && devB,
            canAuth && cli.has_login && !cli.requires_terminal && ab(!cli.authenticated && !recDev ? 'primary' : 'secondary', cli.authenticated ? 'Re-authenticate' : 'Sign in', () => { void runAuth('login'); }, 'cli-sign-in', { key: ak, sub: 'login', busy: 'Signing in…', disabled: off }),
            !recDev && devB,
            canAuth && cli.authenticated && cli.has_logout && ab('ghost', 'Sign out', () => { void runAuth('logout'); }, 'cli-sign-out', { key: ak, sub: 'logout', busy: 'Signing out…', disabled: off }),
            canVer && vBtn('auth', 'Verify CLI', 'verify-cli-btn'),
          ),
        ),
        ...presets,
      ], 'cli-auth-section'),
      secs.length > 0 && sGrp('API Key (Metered · write-only keychain / AEAD)', [
        api.has_env_key && !api.has_stored_key && noteP(eff === CLI_LOGIN ? 'Ambient env API key detected (overridden by active CLI login).' : 'Using ambient env API key.'),
        ...secs.map((sec) => {
          const k = sec.key, sk = `sec:${pid}:${k}`, dk = `${pid}\0${k}`, isEnv = sec.backend === 'environment', from = sec.shareable_from ? ` from ${sec.shareable_from}` : '';
          const inp = mkInp({
            id: `${uid}-sec-${pid}-${k}`, type: 'password', autocomplete: 'off', spellcheck: 'false',
            placeholder: sec.present ? 'Rotate key (write-only)' : sec.placeholder || 'Paste API key (write-only)',
            'aria-label': `${k} secret value (write-only)`, [DRAFT_ATTR]: dk, 'data-testid': `secret-input-${k}`,
          }, secretDrafts.get(dk) ?? '', (v) => { if (v) secretDrafts.set(dk, v); else secretDrafts.delete(dk); }, 'ag-input ag-secret-input');
          return sRow(
            { 'data-secret-key': k, 'data-testid': `secret-row-${k}` },
            [
              code(sec.env_var || k),
              pill(sec.present ? (isEnv ? 'Env key' : 'API key saved') : sec.grant_required ? 'Shareable' : sec.optional ? 'Optional' : 'Missing', sec.present ? 'ok' : sec.optional ? 'neutral' : 'warn'),
              eff === API_KEY && sec.present && pill('Active', 'ok'),
              sec.present && sec.fingerprint && code(`fp:${sec.fingerprint}`, 'ag-fp'),
              sec.present && sec.backend && muted(sec.backend),
            ],
            [sec.description && noteP(sec.description)],
            div(
              'ag-secret-controls', inp,
              ab('secondary', sec.present ? 'Rotate' : 'Save key', () => {
                const raw = inp.value; inp.value = ''; secretDrafts.delete(dk);
                let p: ReturnType<typeof buildSecretWriteRequest>;
                try { p = buildSecretWriteRequest(k, raw); } catch (e) { failLocal(e); return; }
                void runAction(sk, `Saving ${k}…`, () => transport.putSecret(pid, p).then(() => `Saved ${k} in Secret Vault.`), { sub: 'save' });
              }, `secret-save-${k}`, { key: sk, sub: 'save', busy: 'Saving…', disabled: off }),
              sec.grant_required && !sec.present && ab('secondary', `Share${from}`, () => {
                void ask(`Share ${k}${from}?`, `Grant ${name} access to global ${k}${from}.`, 'Share key', 'warn', 'two-way').then((ok) => {
                  if (ok && !aborted()) void runAction(sk, `Sharing ${k}…`, () => transport.putSecret(pid, buildSecretWriteRequest(k, '', { grantExisting: true })).then(() => `Granted shared ${k} to ${name}.`), { sub: 'grant' });
                });
              }, `secret-grant-${k}`, { key: sk, sub: 'grant', busy: 'Sharing…', disabled: off }),
              sec.present && !isEnv && ab('ghost', 'Clear', () => {
                void ask(`Delete ${k} for ${name}?`, `Removes ${k} from Secret Vault. Active CLI sign-in stays intact.`, 'Delete key', 'danger').then((ok) => {
                  if (!ok || aborted()) return;
                  inp.value = ''; secretDrafts.delete(dk);
                  void runAction(sk, `Removing ${k}…`, () => transport.deleteSecret(pid, k).then(() => `Removed ${k} from Secret Vault.`), { sub: 'del' });
                });
              }, `secret-delete-${k}`, { key: sk, sub: 'del', busy: 'Clearing…', disabled: off, attrs: { 'aria-label': `Delete ${k} from Secret Vault` } }),
            ),
            'ag-setup-row ag-secret-row',
          );
        }),
        canVer && hasBoth && acts(vBtn('secret', 'Verify API key', 'verify-api-btn')),
      ], 'secret-vault-section'),
      canVer && sGrp('Verify Access', [
        acts(vBtn(pTgt, hasBoth ? 'Verify both' : cli.declared ? 'Verify CLI' : 'Verify API key', 'verify-both-btn', 'secondary')),
        vRec && box(
          'div', 'ag-notice', { 'data-tone': vRec.ok ? 'ok' : 'warn', 'data-testid': 'setup-verify-receipt', role: 'status' },
          el('span', 'ag-notice-text', vRec.message),
          !!vRec.checks?.length && inline(...vRec.checks.map((ck) => pill(`${ck.track === 'cli' ? 'CLI' : ck.secret_key || 'API'}: ${ck.ok ? 'OK' : 'Failed'}`, ck.ok ? 'ok' : 'danger'))),
        ),
      ]),
    );
    drawer.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape' && !ev.isComposing) { ev.preventDefault(); ev.stopPropagation(); if (live) cancelAuth(pid, name); else close(); }
    });
    return drawer;
  };

  const renderPicker = (unlistedRts: readonly UnlistedSessionRuntime[]): HTMLElement => {
    const act = activeRt() ?? null;
    const card = box(
      'section', 'ag-card', { 'aria-label': 'Runtime and model launcher', 'data-testid': 'agents-runtime-card', 'data-imp-sticky-section': '1' },
      box(
        'div', 'ag-card-head imp-section-sticky-head', { 'data-imp-sticky-head': '1', 'data-imp-sticky-collapsed': 'false' },
        el('h2', 'ag-card-title', 'Launch Session'),
        box('div', 'ag-segmented', { role: 'group', 'aria-label': 'Session launch mode' },
          ...MODES.map(([m, lbl]) => btn('ag-seg-btn', lbl, () => { sessMode = m; render(); }, undefined, {
            disabled: m !== 'open' && act?.capabilities[m] === false,
            attrs: { 'aria-pressed': String(sessMode === m), 'data-mode': m },
          }))),
      ),
    );
    if (!runtimes.length) {
      if (unlistedRts.length) {
        const readyCnt = unlistedRts.filter((r) => r.ready).length;
        const labels = unlistedRts.map((r) => {
          const base = r.agents.length ? `${r.id} (${r.agents.join(', ')})` : r.id;
          return readyCnt > 0 && !r.ready ? `${base} \u2014 unavailable` : base;
        }).join(', ');
        const noun = unlistedRts.length === 1 ? 'runtime' : 'runtimes';
        const copy = readyCnt === unlistedRts.length
          ? `Active ${noun} running: ${labels}. Configure or add providers in Settings \u2192 Providers.`
          : readyCnt > 0
            ? `Session ${noun}: ${labels}. Configure or add providers in Settings \u2192 Providers.`
            : `Session ${noun} disconnected or failed: ${labels}. Configure providers in Settings \u2192 Providers.`;
        card.append(
          el('p', 'ag-empty-copy', copy, { 'data-testid': 'agents-active-runtime-note' }),
          setupLink('Manage providers', 'open-provider-setup'),
        );
        return card;
      }
      card.append(el('p', 'ag-empty-copy', 'No agent runtime plugins enabled yet. Configure providers in Settings \u2192 Providers.'), setupLink('Set up providers', 'open-provider-setup'));
      return card;
    }
    const rep = act ? effSetup(act) : undefined, on = act ? rtOn(act) : false;
    const dual = rep ? resolveDualTrack(rep) : null;
    const meta = rep && dual ? dualTrackBadgeMeta(dual, rep.state, on) : setupStateMeta(undefined, on);
    const [, , verb, ing, past] = MODES.find(([m]) => m === sessMode)!;
    card.append(div(
      'ag-picker-grid',
      selField(`${uid}-runtime-lbl`, 'Runtime', runtimes.map((rt) => {
        const ro = rtOn(rt), m = setupStateMeta(effSetup(rt)?.state, ro);
        return { value: rt.runtime_id, label: `${rt.display_name}${!ro ? ' (disabled)' : m.needsAttention ? ` (${m.label})` : ''}` };
      }), selRtId, 'runtime-select', selectRuntime),
      act && act.presets.length > 0 && selField(`${uid}-preset-lbl`, 'Preset', toOpts(act.presets), selPreset, 'preset-select', (v) => { selPreset = v; }),
      act && act.models.length > 0
        ? selField(`${uid}-model`, 'Model', toOpts(act.models), selModel, 'model-select', (v) => { selModel = v; })
        : txtField(`${uid}-model`, 'Model', 'Runtime default model', selModel, 'model-input', (v) => { selModel = v; }),
      sessMode === 'open'
        ? txtField(`${uid}-workspace`, 'Workspace (optional)', 'Default workspace', wsDraft, 'workspace-input', (v) => { wsDraft = v; })
        : txtField(`${uid}-target-session`, sessMode === 'resume' ? 'Session to resume' : 'Parent session', selSessId || 'session-id', targetDraft || selSessId, 'target-session-input', (v) => { targetDraft = v; }),
      div('ag-field ag-field-cta', ab('primary', `${verb} session`, () => {
        if (!act) return;
        const model = selModel.trim(), ws = wsDraft.trim(), target = (targetDraft || selSessId).trim(), pr = selPreset.trim();
        const extra = { ...(ws ? (sessMode === 'open' ? { cwd: ws } : { cwd_override: ws }) : {}), ...(pr ? { runtime_config_override: { preset: pr } } : {}) };
        let req: SessionCreateRequest;
        if (sessMode === 'open') {
          const agentId = (typeof act.default_preset?.agent_id === 'string' && act.default_preset.agent_id.trim()) || act.runtime_id;
          req = { mode: 'open', agent_id: agentId, ...(model ? { model_override: model } : {}), ...extra };
        } else {
          if (!target) { failLocal(new Error(`Select or enter a ${sessMode === 'fork' ? 'parent ' : ''}session ID to ${sessMode}`)); return; }
          req = sessMode === 'resume' ? { mode: 'resume', session_id: target, ...extra } : { mode: 'fork', parent_session_id: target, ...extra };
        }
        void runAction('launch', `${ing} session…`, () => transport.createSession(req).then((c) => { selSessId = c.session_id; return `${past} session ${c.session_id}.`; }));
      }, 'launch-session-btn', { key: 'launch', busy: `${ing}…`, disabled: !(act && on && act.registered && !meta.needsAttention) }, '')),
    ));
    if (act) {
      const c = act.capabilities, pid = act.plugin_id, name = act.display_name, off = offline();
      const tags = ([
        ['Resume', c.resume], ['Fork', c.fork], ['Steer', c.steer], ['Revert', c.revert],
        ['Approvals', c.interactive_permissions], ['Questions', c.interactive_questions],
        ['Elicitation', c.interactive_elicitation], ['MCP', c.mcp_attach], ['Usage', c.live_usage], ['Quota', c.live_quota],
      ] as const).filter(([, v]) => v).map(([l]) => el('span', 'ag-cap-tag', l));
      const setExp = (next: boolean): void => {
        setupTouched = true; setupExp = next;
        if (!next) { wipeAuth(pid, true); wipeDrafts(pid); }
        render();
        (host.querySelector('[data-testid="runtime-setup-toggle"]') as HTMLElement | null)?.focus?.();
      };
      card.append(
        div('ag-caps', ...(tags.length ? tags : [act.description && muted(act.description)])),
        box(
          'div', 'ag-setup', { 'data-tone': meta.tone, 'data-setup-state': meta.state, 'data-testid': 'runtime-setup-banner' },
          div(
            'ag-setup-bar',
            div(
              'ag-setup-info',
              pill(meta.label, meta.tone, 'ag-setup-pill'),
              dual && on && dual.effective_access !== 'unconfigured' && pill(`Active: ${dual.effective_access === CLI_LOGIN ? 'CLI login' : 'API key'}`, 'info'),
              !on && pill('Opt-in · Disabled', 'neutral'),
              el('span', 'ag-setup-summary', rep?.summary || `${name} is ${on ? 'ready.' : 'disabled by default until you enable it.'}`),
            ),
            div(
              'ag-setup-actions',
              ab(on ? 'ghost' : 'secondary', on ? 'Disable' : 'Enable runtime', () => toggleRt(pid, name, !on), 'runtime-enable-toggle', { key: `toggle:${pid}`, busy: on ? 'Enabling…' : 'Disabling…' }),
              !!(rep && (rep.binaries?.length || rep.auth || rep.cli_access?.declared || rep.secrets?.length || rep.next_action)) && ab('ghost', setupExp ? 'Hide setup' : 'Setup & Keys', () => setExp(!setupExp), 'runtime-setup-toggle', { attrs: { 'aria-expanded': String(setupExp) } }),
              setupLink('Guided setup', 'runtime-guided-setup', pid),
            ),
          ),
          setupExp && rep && dual && renderSetupDrawer(act, rep, dual, off, () => setExp(false)),
        ),
      );
    }
    return card;
  };

  const renderInteraction = (intr: PendingInteractionInfo): HTMLElement => {
    const iid = intr.interaction_id, iKey = `intr:${iid}`, p = intr.request.payload;
    const card = box(
      'article', 'ag-interaction-card',
      { 'data-kind': p.kind, 'data-interaction-id': iid, 'data-testid': `interaction-card-${iid}`, ...(busy.has(iKey) ? { 'aria-busy': 'true' } : {}) },
      inline(pill(p.kind === 'permission' ? 'Permission' : p.kind === 'question' ? 'Question' : 'MCP Elicitation', 'warn'), el('h3', 'ag-interaction-title', intr.request.title)),
    );
    const submit = (sub: string, w: string, build: () => InteractionDecision, lbl: string): void => {
      let dec: InteractionDecision;
      try { dec = build(); } catch (err) { failLocal(err); return; }
      void runAction(iKey, w, () => transport.replyInteraction(iid, dec).then(() => {
        for (const m of [qSel, qFree, elicitVals, denyReasons]) m.delete(iid);
        return lbl;
      }), { sub });
    };
    if (p.kind === 'permission') {
      const tool = p.tool_name, ow = p.door === 'one_way' || p.door === 'one-way';
      card.append(inline(code(tool), p.door && pill(ow ? 'One-way door' : p.door, ow ? 'danger' : 'info'), p.scope && muted(p.scope)));
      if (p.reason) card.append(noteP(p.reason));
      if (p.input_preview && Object.keys(p.input_preview).length) card.append(el('pre', 'ag-preview', JSON.stringify(p.input_preview, null, 2)));
      card.append(
        mkInp({ type: 'text', placeholder: 'Optional note or denial reason', 'aria-label': 'Permission note or denial reason', 'data-testid': `perm-reason-${iid}` }, denyReasons.get(iid) ?? '', (v) => { denyReasons.set(iid, v); }),
        div('ag-action-bar', ...([
          ['allow', 'primary', 'Allow once', 'Allowing', 'allow_once', `Allowed ${tool} once.`],
          ['always', 'secondary', 'Always allow', 'Approving', 'always_allow', `Approved ${tool} for matching scope.`],
          ['deny', 'danger', 'Deny', 'Denying', 'deny', `Denied ${tool}.`],
        ] as const).map(([sub, cls, lbl, ing, verdict, done]) =>
          ab(cls, lbl, () => submit(sub, `${ing} ${tool}…`, () => buildPermissionDecision(iid, verdict, denyReasons.get(iid)), done), `perm-${sub}-${iid}`, { key: iKey, sub, busy: `${ing}…` }))),
      );
      return card;
    }
    if (p.kind === 'question') {
      const sm = ensureRec(qSel, iid), fm = ensureRec(qFree, iid);
      for (const q of p.questions) {
        const cur = sm[q.id] ?? [];
        card.append(div(
          'ag-question', el('p', 'ag-question-prompt', q.prompt),
          !!q.options?.length && div('ag-option-chips', ...q.options.map((o) => btn('ag-chip', o.label, () => {
            const prev = sm[q.id] ?? [];
            sm[q.id] = q.multi_select ? (prev.includes(o.id) ? prev.filter((x) => x !== o.id) : [...prev, o.id]) : [o.id];
            render();
          }, `question-opt-${iid}-${q.id}-${o.id}`, { attrs: { 'aria-pressed': String(cur.includes(o.id)), ...(o.description ? { title: o.description } : {}) } }))),
          (q.allow_free_text || !q.options?.length) && mkInp({ type: 'text', placeholder: 'Type your answer…', 'aria-label': q.prompt, 'data-testid': `question-input-${iid}-${q.id}` }, fm[q.id] ?? '', (v) => { fm[q.id] = v; }),
        ));
      }
      card.append(div(
        'ag-action-bar',
        ab('primary', 'Submit answer', () => submit('submit', 'Submitting answer…', () => buildQuestionDecision(iid, p.questions, sm, fm), 'Submitted answer.'), `question-submit-${iid}`, { key: iKey, sub: 'submit', busy: 'Submitting…' }),
        ab('ghost', 'Cancel', () => submit('cancel', 'Cancelling question…', () => ({ interaction_id: iid, verdict: 'cancel' }), 'Cancelled question.'), `question-cancel-${iid}`, { key: iKey, sub: 'cancel', busy: 'Cancelling…' }),
      ));
      return card;
    }
    const srv = p.server_name, authLink = p.mode === 'url' ? extLink('Open authorization page', p.url) : null;
    card.append(inline(code(`mcp:${srv}`), p.mode === 'url' && pill('URL flow', 'info')), noteP(p.message));
    if (authLink) card.append(authLink);
    const fields = extractElicitationFields(p.requested_schema), vm = ensureRec(elicitVals, iid);
    if (fields.length) {
      card.append(div('ag-elicit-grid', ...fields.map((f) => {
        const fId = `${uid}-el-${iid}-${f.key}`, tid = `elicit-field-${iid}-${f.key}`, lbl = f.required ? `${f.label} *` : f.label, raw = vm[f.key];
        if (f.kind === 'boolean') {
          const chk = el('input', undefined, undefined, { id: fId, type: 'checkbox', 'data-testid': tid });
          chk.checked = !!raw;
          chk.addEventListener('change', () => { vm[f.key] = chk.checked; });
          return div('ag-field', box('label', 'ag-check-row', { for: fId }, chk, el('span', undefined, f.label)));
        }
        if (f.kind === 'enum') {
          const cur = typeof raw === 'string' ? raw : f.enumValues[0] ?? '';
          if (f.required && raw === undefined && cur) vm[f.key] = cur;
          return selField(fId, lbl, [...(!f.required ? [{ value: '', label: '—' }] : []), ...toOpts(f.enumValues)], cur, tid, (v) => { vm[f.key] = v; });
        }
        return txtField(fId, lbl, f.description || f.label, typeof raw === 'string' ? raw : '', tid, (v) => { vm[f.key] = v; }, f.kind === 'number' || f.kind === 'integer' ? 'number' : 'text');
      })));
    }
    card.append(div('ag-action-bar', ...([
      ['accept', 'primary', 'Accept', 'Accepting', `Accepted elicitation from ${srv}.`],
      ['decline', 'secondary', 'Decline', 'Declining', `Declined elicitation from ${srv}.`],
      ['cancel', 'ghost', 'Cancel', 'Cancelling', 'Cancelled elicitation.'],
    ] as const).map(([sub, cls, lbl, ing, done]) =>
      ab(cls, lbl, () => submit(sub, `${ing} elicitation…`, () => buildElicitationDecision(iid, sub, fields, vm), done), `elicit-${sub}-${iid}`, { key: iKey, sub, busy: `${ing}…` }))));
    return card;
  };

  const renderDetail = (now: number): HTMLElement => {
    const pane = box('section', 'ag-card ag-detail', { 'aria-label': 'Active session detail', 'data-testid': 'agents-session-detail' });
    const sess = sessions.find((s) => s.session_id === selSessId);
    if (!sess) {
      pane.append(el('p', 'ag-empty-copy', 'Select a session to inspect output, handle approvals, and revert checkpoints.'));
      return pane;
    }
    const sid = sess.session_id, st = sessionStatusMeta(sess.status), running = sessRunning(sess), open = sess.status !== 'closed';
    const aw = opt.has(`w:${sid}`) ? null : sessionWakes.find((w) => w.status === 'active') ?? null;
    const err = sess.last_error, errCd = err ? formatResetCountdown(err.reset_at_ms, now) : null;
    const intrs = interactions.filter((i) => i.session_id === sid);
    pane.append(div(
      'ag-detail-head',
      div('ag-detail-titles', inline(el('h2', 'ag-card-title', sessTitle(sess)), pill(st.label, st.tone)), el('p', 'ag-detail-meta', [sid, sess.runtime_id, sess.model, sess.cwd].filter(Boolean).join(' · '))),
      div(
        'ag-detail-actions',
        running && ab('secondary', 'Interrupt', () => { void runAction(`sess:${sid}`, `Interrupting ${sid}…`, () => transport.cancelTurn(sid).then(() => `Interrupted turn on ${sid}.`), { sub: 'cancel' }); }, 'session-cancel-btn', { key: `sess:${sid}`, sub: 'cancel', busy: 'Interrupting…' }),
        open && ab('ghost', 'Fork', () => { void runAction(`fork:${sid}`, `Forking ${sid}…`, () => transport.createSession({ mode: 'fork', parent_session_id: sid }).then((f) => { selSessId = f.session_id; return `Forked ${f.session_id} from ${sid}.`; })); }, 'session-fork-btn', { key: `fork:${sid}`, busy: 'Forking…' }),
        open && ab('ghost', 'Close', () => { void runAction(`sess:${sid}`, `Closing ${sid}…`, () => transport.closeSession(sid).then(() => `Closed session ${sid}.`), { sub: 'close' }); }, 'session-close-btn', { key: `sess:${sid}`, sub: 'close', busy: 'Closing…' }),
      ),
    ));
    if (aw) {
      pane.append(box(
        'div', 'ag-wake-banner', { 'data-testid': 'session-wake-banner' },
        wakeSpan('ag-wake-title', aw, formatResetCountdown(aw.wake_at_ms, now)),
        code(aw.effective_bucket_key),
        ab('ghost', 'Cancel auto-resume', () => cancelWake(sid, 'Cancelled scheduled quota auto-resume.'), 'session-wake-cancel-btn', { key: `wake:${sid}`, busy: 'Cancelling…' }, 'xs'),
      ));
    } else if (err) {
      pane.append(box('div', 'ag-notice', { 'data-tone': 'danger' }, el('span', 'ag-notice-text', `${err.code}: ${err.message}${errCd !== null ? ` (resets ${errCd})` : ''}`)));
    }
    if (intrs.length) pane.append(box('div', 'ag-interactions', { 'data-testid': 'session-interactions' }, ...intrs.map(renderInteraction)));

    const items = summarizeTape(tape), pend = opt.get(`p:${selSessId}`), pv = pend?.v as PendingPrompt | undefined;
    const tRow = (kind: string, badge: string, tone: StatusTone, body: string, isP = false) =>
      box('div', 'ag-tape-item', { 'data-kind': kind, ...(isP ? { 'data-pending': 'true', 'data-testid': 'session-tape-pending' } : {}) }, pill(badge, tone), el('p', 'ag-tape-body', body));
    pane.append(box(
      'div', 'ag-tape', { 'aria-label': 'Session transcript', 'data-testid': 'session-tape' },
      ...(!items.length && !pv ? [muted('No events on this session tape yet.', 'p')] : [...items.map((it) => tRow(it.kind, it.badge, it.tone, it.body)), pv && tRow('pending_prompt', pend?.g ? pv.b : `${pv.b} · sending`, 'info', pv.p, true)]),
    ));

    if (open) {
      const pKey = `p:${sid}`;
      const ta = el('textarea', 'ag-textarea', undefined, {
        id: `${uid}-prompt`, rows: '2',
        placeholder: running ? 'Steer the active turn with a follow-up…' : 'Send a prompt to this agent session…',
        'aria-label': running ? 'Steer active turn' : 'Prompt input', 'data-testid': 'session-prompt-input',
      });
      ta.value = promptDraft;
      const send = ab('primary', running ? 'Steer' : 'Send', () => {
        const raw = promptDraft, prompt = raw.trim();
        if (!prompt) return;
        void runAction(pKey, running ? 'Sending steer…' : 'Sending prompt…', () =>
          running ? transport.steerTurn(sid, prompt, sess.active_turn_id).then(() => 'Sent mid-turn steer.') : transport.startTurn(sid, prompt).then(() => undefined), {
          okTitle: 'Prompt sent.', ov: [pKey, { b: running ? 'Steer' : 'User', p: prompt, raw }], drop: true,
          apply: () => { promptDraft = ''; }, rollback: () => restoreDraft(raw),
        });
      }, 'session-prompt-submit', { key: pKey, busy: running ? 'Steering…' : 'Sending…', disabled: !promptDraft.trim() }, '');
      ta.addEventListener('input', () => { promptDraft = ta.value; send.disabled = busy.has(pKey) || !promptDraft.trim(); });
      pane.append(div('ag-composer', ta, send));
    }

    const revKey = `revert:${sid}`, byId = new Map(fileCheckpoints.map((f) => [f.checkpoint_id, f])), sCps = new Map((sess.checkpoints ?? []).map((c) => [c.checkpoint_id, c]));
    const ids = [...new Set([...byId.keys(), ...sCps.keys()])], rv = lastRevert?.session_id === sid ? lastRevert : null;
    const canSess = sess.status === 'ready' || sess.status === 'interrupted' || sess.status === 'failed';
    pane.append(box(
      'div', 'ag-checkpoints', { 'aria-label': 'File checkpoints', 'data-testid': 'session-checkpoints', 'data-imp-sticky-section': '1' },
      box('div', 'ag-row-inline ag-checkpoints-head imp-section-sticky-head', { 'data-imp-sticky-head': '1', 'data-imp-sticky-collapsed': 'false' }, el('h3', 'ag-group-title', 'File Checkpoints'), el('span', 'ag-count', String(ids.length))),
      rv && el('p', 'ag-revert-receipt', `Reverted to ${rv.checkpoint_id}: ${rv.restored_files.length} restored, ${rv.deleted_files.length} removed, ${rv.unchanged_files.length} unchanged.`, { 'data-testid': 'checkpoint-revert-receipt' }),
      !ids.length ? muted('File checkpoints are captured per turn for clean reverts.', 'p') : div('ag-checkpoint-list', ...ids.map((id) => {
        const fc = byId.get(id), lbl = fc?.label ?? sCps.get(id)?.label, sup = fc?.superseded_by;
        const can = canSess && !sup, exp = expCpId === id, armed = confirmRevId === id, hasF = !!fc?.files.length;
        return box(
          'div', 'ag-checkpoint-row', { 'data-checkpoint-id': id, 'data-testid': `checkpoint-row-${id}` },
          div(
            'ag-checkpoint-main',
            inline(code(id), lbl && el('span', 'ag-row-title', lbl), fc && muted(`turn #${fc.turn_seq} · ${plural(fc.files.length, 'file')}`), sess.reverted_to_checkpoint === id && pill('Reverted here', 'info'), !!sup && pill('Superseded', 'neutral')),
            hasF && exp && box('ul', 'ag-checkpoint-files', { 'data-testid': `checkpoint-files-${id}` }, ...fc!.files.map((f) => box('li', 'ag-checkpoint-file', undefined, code(f.path), muted(f.existed ? `snapshot · ${formatBytes(f.size_bytes)}` : 'created in turn (will delete)')))),
          ),
          acts(
            hasF && ab('ghost', exp ? 'Hide files' : 'Files', () => { expCpId = exp ? '' : id; render(); }, `checkpoint-expand-${id}`, { attrs: { 'aria-expanded': String(exp) } }, 'xs'),
            armed
              ? ab('danger', 'Confirm revert', () => { void runAction(revKey, `Reverting to ${id}…`, async () => { lastRevert = (await transport.revertSession(sid, id)).file_revert ?? null; return `Reverted session to ${id}.`; }, { sub: id, apply: () => { confirmRevId = ''; } }); }, `checkpoint-confirm-${id}`, { key: revKey, sub: id, busy: 'Reverting…', disabled: !can }, 'xs')
              : ab('secondary', 'Revert', () => { confirmRevId = id; render(); }, `checkpoint-revert-${id}`, { key: revKey, sub: id, busy: 'Reverting…', disabled: !can, ...(sup ? { attrs: { title: `Superseded by ${sup}` } } : {}) }, 'xs'),
            armed && ab('ghost', 'Keep', () => { confirmRevId = ''; render(); }, undefined, undefined, 'xs'),
          ),
        );
      })),
    ));
    return pane;
  };

  const renderLoading = (): HTMLElement => {
    defineSkeleton();
    return box('div', 'ag-loading', { 'aria-busy': 'true', 'data-testid': 'agents-loading' }, ...[0, 1, 2].map(() => {
      const sk = doc().createElement('imp-skeleton');
      sk.setAttribute('variant', 'rect');
      sk.setAttribute('aria-hidden', 'true');
      return sk;
    }));
  };
  const renderUnavailable = (): HTMLElement =>
    box(
      'section', 'ag-card', { 'aria-label': 'Runtimes unavailable', 'data-testid': 'agents-unavailable' },
      el('p', 'ag-empty-copy', offline() ? 'You are offline and no saved runtimes are available.' : 'Runtimes and sessions have not loaded.'),
      acts(ab('secondary', 'Retry', () => { void refreshAll(); render(); }, 'agents-retry')),
    );

  const render = (): void => {
    const d = doc();
    if (!d) return;
    const act = d.activeElement as HTMLInputElement | null;
    const fKey = act?.getAttribute?.(DRAFT_ATTR) ?? null;
    const fStart = fKey ? act?.selectionStart ?? null : null, fEnd = fKey ? act?.selectionEnd ?? null : null;
    for (const n of host.querySelectorAll(DRAFT_SEL)) {
      const k = n.getAttribute(DRAFT_ATTR), v = (n as HTMLInputElement).value;
      if (k) { if (v) secretDrafts.set(k, v); else secretDrafts.delete(k); }
    }
    const now = clock(), n = notice, pend = interactions.length, loading = loadCount > 0;
    const activeCnt = sessions.filter((s) => s.status !== 'closed').length;
    const unlistedRts = collectUnlistedSessionRuntimes(runtimes, sessions);
    const readyRtCnt = runtimes.filter(rtReady).length + unlistedRts.filter((r) => r.ready).length;
    const totalRtCnt = runtimes.length + unlistedRts.length;
    const parts = [`${readyRtCnt}/${totalRtCnt} ${totalRtCnt === 1 ? 'runtime' : 'runtimes'} ready`, `${activeCnt} active ${activeCnt === 1 ? 'session' : 'sessions'}`];
    if (pend) parts.push(`${pend} awaiting approval`);
    const qOv = quota && opt.size ? { ...quota, quota_wakes: (quota.quota_wakes ?? []).filter((w) => !opt.has(`w:${w.session_id}`)) } : quota;
    const pills = mergeQuotaPills(qOv, now);
    const wakes = new Set((quota?.quota_wakes ?? []).filter((w) => w.status === 'active' && !opt.has(`w:${w.session_id}`)).map((w) => w.session_id));
    const counts = new Map<string, number>();
    for (const it of interactions) counts.set(it.session_id, (counts.get(it.session_id) ?? 0) + 1);

    // Until the first load settles, counts and empty copy would report data nobody has read yet.
    const ready = hasHydrated, pending = loading || !loadTried;
    // In the Workbench, the top bar owns Refresh; the in-page button is for standalone mounts.
    const inShell = !!host.closest?.('[data-widget="workbench.shell"]');
    const refSig = inShell ? String(loading) : '';
    if (refSig !== lastRefSig && (lastRefSig = refSig)) {
      const label = loading ? 'Refreshing runtimes…' : 'Refresh runtimes';
      host.dispatchEvent(new CustomEvent('imp-workbench-view-actions', {
        bubbles: true,
        detail: {
          view: 'runtimes', signal: getSig() ?? undefined, tabs: null,
          actions: [{ id: 'refresh', role: 'refresh', icon: 'refresh-cw', action: 'refresh-runtimes', ariaLabel: label, title: label, loading, onActivate: () => { void refreshAll(); render(); } }],
        },
      }));
    }
    const wrap = div(
      'ag-wrap',
      box(
        'header', 'ag-header', undefined,
        div('ag-header-titles', el('h1', 'ag-title ag-sr-only', 'Agent Runtimes'), el('p', 'ag-subtitle', ready ? parts.join(' · ') : pending ? 'Loading runtimes…' : 'Runtimes unavailable')),
        div('ag-header-actions', pend > 0 && pill(`${pend} needs input`, 'warn'), !inShell && ab('ghost', loading ? 'Refreshing…' : 'Refresh', () => { void refreshAll(); render(); }, 'agents-refresh', { disabled: loading, ...(loading ? { attrs: { 'aria-busy': 'true' } } : {}) }, '')),
      ),
      n && box(
        'div', 'ag-notice', { 'data-tone': n.tone, 'data-testid': 'agents-notice', role: n.tone === 'danger' ? 'alert' : 'status', ...(n.code ? { 'data-code': n.code } : {}) },
        el('span', 'ag-notice-text', n.text),
        ab('ghost', 'Dismiss', () => { notice = null; render(); }, undefined, { attrs: { 'aria-label': 'Dismiss notice' } }, 'xs'),
      ),
      ready && box(
        'section', 'ag-quota-strip', { 'aria-label': 'Unified quota buckets', 'data-testid': 'agents-quota-strip' },
        ...(pills.length ? pills.map(renderQuotaPill) : [div('ag-quota-empty', el('span', 'ag-quota-label', 'Quota'), muted('No active quota buckets yet — usage appears after the first session runs.'))]),
      ),
      !ready && (pending ? renderLoading() : renderUnavailable()),
      ready && renderPicker(unlistedRts),
      ready && div(
        'ag-workspace',
        box(
          'aside', 'ag-card ag-sessions-rail', { 'aria-label': 'Agent sessions', 'data-testid': 'agents-session-list', 'data-imp-sticky-section': '1' },
          box('div', 'ag-card-head imp-section-sticky-head', { 'data-imp-sticky-head': '1', 'data-imp-sticky-collapsed': 'false' }, el('h2', 'ag-card-title', 'Sessions'), el('span', 'ag-count', String(sessions.length))),
          !sessions.length ? el('p', 'ag-empty-copy', 'No sessions yet. Pick a ready runtime above to open one.') : div('ag-session-items', ...sessions.map((s) => {
            const sid = s.session_id, sel = String(sid === selSessId), st = sessionStatusMeta(s.status), cnt = counts.get(sid) ?? 0;
            const b = btn('ag-session-item', '', () => { void selectSession(sid); }, `session-item-${sid}`, { attrs: { 'aria-current': sel, 'data-selected': sel, 'data-session-id': sid } });
            b.append(
              div('ag-session-top', el('span', 'ag-session-title', sessTitle(s)), pill(st.label, st.tone)),
              div('ag-session-meta', el('span', undefined, s.runtime_id), s.model && el('span', undefined, `· ${s.model}`), cnt > 0 && pill(plural(cnt, 'action'), 'warn'), wakes.has(sid) && pill('Auto-resume', 'info')),
            );
            return b;
          })),
        ),
        renderDetail(now),
      ),
    );
    if (!scrollEl || scrollEl.parentElement !== host) {
      sticky?.destroy();
      scrollEl = div('ag-scroll');
      host.replaceChildren(scrollEl);
      const s = sig();
      sticky = typeof scrollEl.style?.getPropertyValue === 'function'
        ? attachStickySections(scrollEl, s ? { signal: s, maxMobileLevels: 1 } : { maxMobileLevels: 1 })
        : null;
    }
    scrollEl.replaceChildren(wrap);
    sticky?.measure();
    if (fKey) {
      for (const n of host.querySelectorAll(DRAFT_SEL)) {
        if (n.getAttribute(DRAFT_ATTR) === fKey) {
          const inp = n as HTMLInputElement;
          inp.focus?.();
          if (fStart !== null && fEnd !== null) inp.setSelectionRange?.(fStart, fEnd);
          break;
        }
      }
    }
  };

  return {
    gt: () => transport,
    st: (v: AgentsTransport) => { transport = v; },
    sc: (v: () => number) => { clock = v; },
    sa: (v: boolean) => { autoLoad = !!v; },
    so: (v: (() => boolean) | null) => { offlineFn = v; },
    ss: (v: OpenSettingsFn | null) => { onOpenSettings = v; },
    cc: (cfg: AgentsCacheConfig) => { cacheCfg = cfg; },
    aw: () => { wipeAll('auth'); },
    sw: () => {
      wipeAll('scope');
      const l1Hit = hydrateFromL1();
      if (host.isConnected) render();
      if (autoLoad && host.isConnected) void refreshAll(false, l1Hit);
    },
    ns: () => netSettled,
    rp: () => {
      const had = !!(busy.size || opt.size || authSess.size || secretDrafts.size || verifyRecs.size);
      clearPending();
      if (had && host.isConnected) render();
    },
    up: (signal: AbortSignal) => {
      toasts?.clear();
      toasts = createWorkingToasts(doc(), signal);
      onCrossTabPurge((target) => {
        if (aborted()) return;
        const sc = curScope();
        if (matchesAgentsPurge(target, sc)) wipeAll('purge', sc);
      }, signal);
      const l1Hit = hydrateFromL1();
      render();
      tickTimer = setInterval(updateCountdowns, 1_000);
      signal.addEventListener('abort', stop, { once: true });
      if (autoLoad) void refreshAll(false, l1Hit);
    },
    dn: stop,
    rf: (force = true) => refreshAll(force),
    ls: selectSession,
    lr: selectRuntime,
    rd: render,
  };
}

export class ImpAgentsView extends ImpElement {
  #c = createAgentsCtrl(this, () => this.connectSignal);
  set transport(v: AgentsTransport) { this.#c.st(v); }
  get transport(): AgentsTransport { return this.#c.gt(); }
  set clock(v: () => number) { this.#c.sc(v); }
  set autoLoad(v: boolean) { this.#c.sa(v); }
  set isOffline(v: (() => boolean) | null) { this.#c.so(v); }
  set onOpenSettings(v: OpenSettingsFn | null) { this.#c.ss(v); }
  configureCache(cfg: AgentsCacheConfig): void { this.#c.cc(cfg); }
  handleAuthWipe(): void { this.#c.aw(); }
  handleScopeSwitch(): void { this.#c.sw(); }
  hasNetSettled(): boolean { return this.#c.ns(); }
  resetPending(): void { this.#c.rp(); }
  protected override setup(s: AbortSignal): void { this.#c.up(s); }
  protected override teardown(): void { this.#c.dn(); }
  refreshAll(): Promise<void> { return this.#c.rf(true); }
  selectSession(id: string): Promise<void> { return this.#c.ls(id); }
  selectRuntime(id: string): void { this.#c.lr(id); }
  render(): void { this.#c.rd(); }
}

export function defineAgentsView(): typeof ImpAgentsView {
  return defineComponent(IMP_AGENTS_VIEW_TAG, ImpAgentsView);
}

export interface MountAgentsViewOptions {
  readonly transport?: AgentsTransport;
  readonly client?: ImpClient;
  readonly isOffline?: () => boolean;
  readonly offlineCache?: AgentsOfflineCacheLike | null;
  readonly directStore?: boolean | AgentsDirectStoreConfig;
  readonly storeId?: string;
  readonly getStoreId?: () => string;
  readonly getViewerUserName?: () => string;
}

interface StoreRawNode {
  readonly id: string;
  readonly owner: string;
  readonly tags: readonly string[];
  readonly body: Record<string, unknown>;
  readonly version: number;
  readonly updated_at: number;
}

const directStaticConfigPromises = new WeakMap<object, Promise<Readonly<Record<string, unknown>> | null>>();
const directResolvedClients = new WeakMap<object, AgentsResolvedDirectStore | null>();
const directResolvedPrincipals = new WeakMap<object, string>();
const AGENTS_V1_PREFIX: string = ['', 'api', 'v1'].join('/');
const STORES_PATH_RE = /\/stores\/([^/?#]+)$/;
const dsStr = (v: unknown, fb = ''): string => (typeof v === 'string' ? v : fb);
const dsStrArr = (v: unknown): string[] => (Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : []);
const dsFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);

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

export function hasSettledAgentsDirectProbe(client: ImpClient): boolean {
  return directResolvedClients.has(client);
}

function normDirectOpt(
  opts?: AgentsTransportOptions,
  client?: ImpClient,
): AgentsDirectStoreConfig | null {
  const raw = opts?.directStore ?? (client as unknown as Record<string, unknown> | undefined)?.['directStore'];
  if (raw === false) return { mode: 'legacy' };
  const base: AgentsDirectStoreConfig = typeof raw === 'object' && raw ? raw : (raw === true ? { mode: 'direct' } : {});
  const storeId = base.storeId ?? opts?.storeId ?? opts?.getStoreId?.();
  const storeBaseUrl = base.storeBaseUrl ?? opts?.storeBaseUrl;
  const principal = base.principal ?? opts?.principal ?? opts?.getViewerUserName?.();
  const autoDetect = base.autoDetect ?? opts?.autoDetect;
  const clientMode = (client as { readonly mode?: unknown } | undefined)?.mode;
  const mode = base.mode ?? (clientMode === 'direct' ? 'direct' : undefined);
  if (!mode && !storeBaseUrl && !autoDetect && !storeId && !principal) return null;
  return {
    ...(mode ? { mode } : {}),
    ...(storeId ? { storeId } : {}),
    ...(storeBaseUrl ? { storeBaseUrl } : {}),
    ...(principal ? { principal } : {}),
    ...(autoDetect !== undefined ? { autoDetect } : {}),
  };
}

async function probeAgentsConfigJson(client: ImpClient): Promise<Readonly<Record<string, unknown>> | null> {
  const existing = directStaticConfigPromises.get(client);
  if (existing) return existing;
  let transient = false;
  const p = (async () => {
    try {
      const res = await client.fetch('/config.json', { headers: { accept: 'application/json' }, cache: 'no-store' });
      if (res.status >= 500) { transient = true; return null; }
      if (!res.ok) return { stores: [] };
      const raw: unknown = await res.json().catch(() => null);
      return isPlainRecord(raw) ? raw : { stores: [] };
    } catch {
      transient = true;
      return null;
    }
  })();
  directStaticConfigPromises.set(client, p);
  const resolved = await p;
  if (transient) directStaticConfigPromises.delete(client);
  return resolved;
}

export async function resolveAgentsDirectStore(
  client: ImpClient,
  opts?: AgentsTransportOptions,
): Promise<AgentsResolvedDirectStore | null> {
  const cfg = normDirectOpt(opts, client);
  if (cfg?.mode === 'legacy') return null;
  const clientBase = dsStr(client.baseUrl).trim().replace(/\/+$/, '');
  const urlMatch = STORES_PATH_RE.exec(clientBase);
  const explicitBase = dsStr(cfg?.storeBaseUrl).trim().replace(/\/+$/, '');
  const rawPrincipal = dsStr(cfg?.principal ?? opts?.getViewerUserName?.()).trim() || null;
  const reqStoreId = dsStr(cfg?.storeId ?? opts?.getStoreId?.()).trim();
  const cacheRes = (res: AgentsResolvedDirectStore): AgentsResolvedDirectStore => {
    directResolvedClients.set(client, res);
    return res;
  };
  if (cfg?.mode === 'direct' && (explicitBase || cfg.autoDetect !== true)) {
    return cacheRes({ storeId: reqStoreId || 'default', storeBaseUrl: explicitBase, principal: rawPrincipal });
  }
  if (explicitBase) return cacheRes({ storeId: reqStoreId || 'default', storeBaseUrl: explicitBase, principal: rawPrincipal });
  if (urlMatch) return cacheRes({ storeId: decodeURIComponent(urlMatch[1]!), storeBaseUrl: clientBase, principal: rawPrincipal });
  const wantProbe = cfg?.autoDetect === true || hasStaticShellMeta();
  if (!wantProbe) return directResolvedClients.get(client) ?? null;
  const probed = await probeAgentsConfigJson(client);
  if (!probed) return null;
  const stores = Array.isArray(probed['stores']) ? probed['stores'].filter(isPlainRecord) : [];
  if (stores.length === 0) {
    directResolvedClients.set(client, null);
    return null;
  }
  const activeId = dsStr(probed['activeStoreId']).trim();
  const targetId = reqStoreId && reqStoreId !== 'default' ? reqStoreId : (activeId || reqStoreId);
  const picked = (targetId ? stores.find((s) => dsStr(s['id']).trim() === targetId) : null) ?? stores[0] ?? null;
  const pickedUrl = dsStr(picked?.['url']).trim().replace(/\/+$/, '');
  if (!picked || !pickedUrl || pickedUrl.startsWith('//')) {
    directResolvedClients.set(client, null);
    return null;
  }
  const probedPrincipal = dsStr(probed['principal'] ?? probed['viewer']).trim() || null;
  return cacheRes({
    storeId: dsStr(picked['id']).trim() || 'default',
    storeBaseUrl: pickedUrl,
    principal: rawPrincipal ?? probedPrincipal,
  });
}

export function resolveAgentsDirectStoreSync(
  client: ImpClient,
  opts?: AgentsTransportOptions,
): AgentsResolvedDirectStore | null {
  const hit = directResolvedClients.get(client);
  if (hit) return hit;
  const cfg = normDirectOpt(opts, client);
  const clientBase = dsStr(client.baseUrl).trim().replace(/\/+$/, '');
  const urlMatch = STORES_PATH_RE.exec(clientBase);
  if (cfg?.mode !== 'legacy' && (cfg?.mode === 'direct' || cfg?.storeBaseUrl || urlMatch)) {
    return {
      storeId: dsStr(cfg?.storeId ?? (urlMatch ? decodeURIComponent(urlMatch[1]!) : '')).trim() || 'default',
      storeBaseUrl: dsStr(cfg?.storeBaseUrl || (urlMatch ? clientBase : '')).trim().replace(/\/+$/, ''),
      principal: dsStr(cfg?.principal).trim() || null,
    };
  }
  return null;
}

export function agentsV1Url(client: ImpClient, cfg: AgentsResolvedDirectStore, tail: string): string {
  const clean = tail.replace(/^\/+/, '');
  const clientBase = dsStr(client.baseUrl).trim().replace(/\/+$/, '');
  const prefix = cfg.storeBaseUrl && !clientBase.endsWith(cfg.storeBaseUrl) ? cfg.storeBaseUrl : '';
  return `${prefix}${AGENTS_V1_PREFIX}/${clean}`;
}

async function dsRequestJson<T>(client: ImpClient, path: string, init: RequestInit): Promise<T> {
  const res = await client.fetch(path, init);
  const text = await res.text();
  let parsed: unknown = null;
  if (text.trim()) {
    try { parsed = JSON.parse(text) as unknown; } catch { /* non-JSON body */ }
  }
  if (!res.ok) {
    const o = isPlainRecord(parsed) ? parsed : null;
    const msg = dsStr(o?.['error']);
    throw new AgentsApiError(res.status, dsStr(o?.['code']) || 'http_error', msg.trim() ? msg : `HTTP ${res.status}`);
  }
  return (parsed ?? {}) as T;
}

async function v1PostJson(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  endpoint: string,
  body: Record<string, unknown>,
  signal?: AbortSignal,
): Promise<Record<string, unknown>> {
  const res = await dsRequestJson<unknown>(client, agentsV1Url(client, cfg, endpoint), {
    method: 'POST',
    headers: { accept: 'application/json', 'content-type': 'application/json' },
    body: JSON.stringify(body),
    ...(signal ? { signal } : {}),
  });
  return isPlainRecord(res) ? res : {};
}

async function v1ReadNode(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  id: string,
  signal?: AbortSignal,
): Promise<StoreRawNode | null> {
  const res = await v1PostJson(client, cfg, 'read', { op: 'read', read: { Node: { id } } }, signal);
  const result = isPlainRecord(res['result']) ? res['result'] : {};
  const node = isPlainRecord(result['Node']) ? result['Node'] : null;
  if (!node || node['deleted'] === true) return null;
  const nid = dsStr(node['id']).trim();
  if (!nid) return null;
  return {
    id: nid,
    owner: dsStr(node['owner']).trim(),
    tags: dsStrArr(node['tags']),
    body: isPlainRecord(node['body']) ? node['body'] : {},
    version: dsFin(node['version']) ? node['version'] : 1,
    updated_at: dsFin(node['updated_at']) ? node['updated_at'] : 0,
  };
}

async function v1QueryTaggedNodes(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  tags: readonly string[],
  signal?: AbortSignal,
  limit = 200,
): Promise<readonly StoreRawNode[]> {
  const clamped = Math.max(1, Math.min(200, Math.trunc(limit)));
  const out: StoreRawNode[] = [];
  const primary = tags[0] ?? '';
  if (!primary) return out;
  const reqTags = tags.slice(1);
  let beforeTs: number | undefined;
  let beforeId: string | undefined;
  for (let page = 0; page < 10; page++) {
    const res = await v1PostJson(client, cfg, 'query', {
      op: 'tagged_page',
      query: {
        tag: primary,
        ...(reqTags.length > 0 ? { require_tags: reqTags } : {}),
        limit: clamped,
        include_out_edges: true,
        ...(beforeTs !== undefined ? { before_ts: beforeTs } : {}),
        ...(beforeId ? { before_id: beforeId } : {}),
      },
    }, signal);
    const result = isPlainRecord(res['result']) ? res['result'] : {};
    const items = Array.isArray(result['items']) ? result['items'] : [];
    for (const item of items) {
      const rawNode = isPlainRecord(item) && isPlainRecord(item['node']) ? item['node'] : item;
      if (!isPlainRecord(rawNode) || rawNode['deleted'] === true) continue;
      const id = dsStr(rawNode['id']).trim();
      if (!id) continue;
      out.push({
        id,
        owner: dsStr(rawNode['owner']).trim(),
        tags: dsStrArr(rawNode['tags']),
        body: isPlainRecord(rawNode['body']) ? rawNode['body'] : {},
        version: dsFin(rawNode['version']) ? rawNode['version'] : 1,
        updated_at: dsFin(rawNode['updated_at']) ? rawNode['updated_at'] : 0,
      });
    }
    const nextTs = dsFin(result['next_before_ts']) ? result['next_before_ts'] : undefined;
    const nextId = dsStr(result['next_before_id']).trim() || undefined;
    if (result['exhausted'] === true || items.length < clamped || (nextTs === undefined && !nextId)) break;
    beforeTs = nextTs;
    beforeId = nextId;
  }
  return out;
}

function unwrapSqlVal(v: unknown): unknown {
  if (v === 'Null' || v === null || v === undefined) return null;
  if (!isPlainRecord(v)) return v;
  if ('Text' in v) return v['Text'];
  if ('Int' in v) return v['Int'];
  if ('Real' in v) return v['Real'];
  if ('Bool' in v) return v['Bool'];
  if ('Json' in v) return v['Json'];
  if ('Blob' in v) return v['Blob'];
  return v;
}

async function v1ProbeTableRevs(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  tables: readonly string[],
  signal?: AbortSignal,
): Promise<Record<string, unknown> | null> {
  try {
    const res = await v1PostJson(client, cfg, 'table_revs', { tables }, signal);
    return isPlainRecord(res['revs']) ? res['revs'] : null;
  } catch (err) {
    if (err instanceof AgentsApiError && (err.status === 404 || err.status === 405)) {
      return null;
    }
    throw err;
  }
}

async function v1ReadTableRows(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  table: string,
  signal?: AbortSignal,
  limit = 200,
  knownRevs?: Record<string, unknown> | null,
): Promise<readonly Record<string, unknown>[]> {
  const clamped = Math.max(1, Math.min(200, Math.trunc(limit)));
  const revs = knownRevs !== undefined ? knownRevs : await v1ProbeTableRevs(client, cfg, [table], signal);
  if (revs !== null && (!Object.hasOwn(revs, table) || revs[table] === null || revs[table] === undefined)) {
    return [];
  }
  try {
    const res = await v1PostJson(client, cfg, 'read', {
      op: 'read',
      read: { TableQuery: { table, query: { limit: clamped } } },
    }, signal);
    const result = isPlainRecord(res['result']) ? res['result'] : {};
    const rawRows = Array.isArray(result['TableRows']) ? result['TableRows'] : [];
    const out: Record<string, unknown>[] = [];
    for (const r of rawRows) {
      if (!isPlainRecord(r)) continue;
      const cols = isPlainRecord(r['columns']) ? r['columns'] : r;
      const row: Record<string, unknown> = {};
      for (const [k, val] of Object.entries(cols)) row[k] = unwrapSqlVal(val);
      out.push(row);
    }
    return out;
  } catch (err) {
    if (err instanceof AgentsApiError && (err.status === 404 || (err.status === 400 && /unknown table|not registered/i.test(err.message)))) {
      return [];
    }
    throw err;
  }
}

export async function probeAgentsDirectOp(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  clientOpId: string,
  signal?: AbortSignal,
): Promise<AgentsDirectOpStatus> {
  const res = await client.fetch(agentsV1Url(client, cfg, `ops/${encodeURIComponent(clientOpId)}`), {
    method: 'GET',
    headers: { accept: 'application/json' },
    ...(signal ? { signal } : {}),
  });
  const parsed: unknown = await res.json().catch(() => null);
  const raw = isPlainRecord(parsed) ? parsed : {};
  if (res.status === 404) return { status: 'not_found', committed: false };
  if (res.status === 409 && raw['code'] === 'E_OP_UNKNOWN') {
    return {
      status: 'unknown',
      committed: false,
      code: 'E_OP_UNKNOWN',
      ...(typeof raw['error'] === 'string' ? { error: raw['error'] } : {}),
    };
  }
  if (!res.ok) {
    throw new AgentsApiError(res.status, dsStr(raw['code'], 'http_error'), dsStr(raw['error'], `HTTP ${res.status}`));
  }
  const rec = isPlainRecord(raw['record']) ? raw['record'] : raw;
  const st = rec['status'];
  const status: AgentsDirectOpStatus['status'] =
    st === 'pending' || st === 'committed' || st === 'rejected' || st === 'unknown' ? st : 'unknown';
  return {
    status,
    committed: status === 'committed',
    ...(dsFin(rec['seq']) ? { headSeq: rec['seq'] } : {}),
    ...(typeof rec['code'] === 'string' ? { code: rec['code'] } : {}),
    ...(typeof rec['error'] === 'string' ? { error: rec['error'] } : {}),
    ...(rec['outcome'] !== undefined ? { outcome: rec['outcome'] } : {}),
  };
}

function mkClientOpId(prefix: string): string {
  const rand = typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID()
    : `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
  return `${prefix}-${rand}`;
}

async function resolveAgentsPrincipal(client: ImpClient, cfg: AgentsResolvedDirectStore): Promise<string> {
  if (cfg.principal) return cfg.principal.includes(':') ? cfg.principal : `human:${cfg.principal}`;
  const hit = directResolvedPrincipals.get(client);
  if (hit) return hit;
  const clientBase = dsStr(client.baseUrl).trim().replace(/\/+$/, '');
  const prefix = cfg.storeBaseUrl && !clientBase.endsWith(cfg.storeBaseUrl) ? cfg.storeBaseUrl : '';
  const res = await client.fetch(`${prefix}/api/auth/status`, { headers: { accept: 'application/json' }, cache: 'no-store' });
  if (res.status === 401 || res.status === 403) {
    throw new AgentsApiError(res.status, 'E_AUTH', `HTTP ${res.status}`);
  }
  if (res.ok) {
    const raw: unknown = await res.json().catch(() => null);
    const p = isPlainRecord(raw) ? dsStr(raw['principal']).trim() : '';
    if (p) {
      const norm = p.includes(':') ? p : `human:${p}`;
      directResolvedPrincipals.set(client, norm);
      return norm;
    }
  }
  throw new AgentsApiError(403, 'E_PRINCIPAL_UNKNOWN', 'Authenticated principal unavailable for one-way approval.');
}

export async function dispatchAgentsDirectCommand(
  client: ImpClient,
  cfg: AgentsResolvedDirectStore,
  op: string,
  door: 'read' | 'two_way' | 'one_way',
  params: Record<string, unknown>,
  opts: AgentsDirectCommandOptions = {},
): Promise<AgentsDirectCommandResult> {
  const clientOpId = (opts.clientOpId ?? '').trim() || mkClientOpId('agcmd');
  const rawPrincipal = opts.approvedBy?.trim() || (door === 'one_way' ? await resolveAgentsPrincipal(client, cfg) : (cfg.principal ?? ''));
  const normPrincipal = rawPrincipal ? (rawPrincipal.includes(':') ? rawPrincipal : `human:${rawPrincipal}`) : '';
  const assignee = (opts.assignedTo ?? 'agent:lead').trim();
  let headSeq = 0;
  let deduped = false;
  const transport: SyncTransport = {
    connect() {},
    read() { return Promise.reject(new Error('Unsupported read')); },
    async commit(req): Promise<TransportCommitResult> {
      const commitRes = await v1PostJson(client, cfg, 'commit', {
        preconditions: req.preconditions,
        ops: req.ops,
        client_op_id: req.clientOpId,
      });
      headSeq = dsFin(commitRes['head_seq']) ? commitRes['head_seq'] : 0;
      deduped = commitRes['deduped'] === true;
      return { ok: true, headSeq, ...(deduped ? { deduplicated: true } : {}) };
    },
  };
  const out = await dispatchCommand(transport, {
    storeId: cfg.storeId || 'default',
    op,
    door,
    params: params as JsonObject,
    clientOpId,
    assignee,
    preconditions: [],
    ...(opts.timeoutMs !== undefined ? { timeoutMs: opts.timeoutMs } : {}),
    ...(opts.expiresInMs !== undefined ? { ttlMs: Math.max(1_000, opts.expiresInMs) } : {}),
    ...(door === 'one_way'
      ? {
          approval: {
            approvedBy: normPrincipal,
            ...(opts.approvalRef?.trim() ? { approvalRef: opts.approvalRef.trim() } : {}),
          },
        }
      : {}),
  }, new AbortController().signal);
  return {
    commandId: out.commandId,
    clientOpId: out.clientOpId,
    headSeq,
    deduped,
    ...(out.approvalRef ? { approvalRef: out.approvalRef } : {}),
  };
}

function scrubSecretFields(raw: unknown): PluginSecretStatus[] {
  if (!Array.isArray(raw)) return [];
  const out: PluginSecretStatus[] = [];
  for (const s of raw) {
    if (!isPlainRecord(s)) continue;
    const key = dsStr(s['key']).trim();
    if (!key) continue;
    out.push({
      key,
      env_var: dsStr(s['env_var'], key),
      optional: Boolean(s['optional']),
      present: Boolean(s['present']),
      ...(typeof s['backend'] === 'string' ? { backend: s['backend'] } : {}),
      ...(typeof s['fingerprint'] === 'string' ? { fingerprint: s['fingerprint'] } : {}),
      ...(typeof s['grant_required'] === 'boolean' ? { grant_required: s['grant_required'] } : {}),
      ...(typeof s['shareable_from'] === 'string' ? { shareable_from: s['shareable_from'] } : {}),
      ...(typeof s['description'] === 'string' ? { description: s['description'] } : {}),
      ...(typeof s['help_url'] === 'string' ? { help_url: s['help_url'] } : {}),
      ...(typeof s['placeholder'] === 'string' ? { placeholder: s['placeholder'] } : {}),
    });
  }
  return out;
}

function mapSetupReportFromNode(node: StoreRawNode): PluginSetupReport {
  const b = node.body;
  const plugin = dsStr(b['plugin'], node.id.replace(/^plugin_setup:/, '')).trim();
  const state = (dsStr(b['state'], 'ready') as PluginSetupState);
  return {
    plugin,
    enabled: b['enabled'] !== false,
    has_setup: b['has_setup'] !== false,
    state,
    badge: dsStr(b['badge'], state),
    summary: dsStr(b['summary']),
    ...(typeof b['next_action'] === 'string' ? { next_action: b['next_action'] } : {}),
    ...(typeof b['require_any_binary'] === 'boolean' ? { require_any_binary: b['require_any_binary'] } : {}),
    ...(Array.isArray(b['binaries']) ? { binaries: b['binaries'] as readonly BinarySetupStatus[] } : {}),
    ...(isPlainRecord(b['auth']) ? { auth: b['auth'] as unknown as AuthSetupStatus } : {}),
    ...(Array.isArray(b['secrets']) ? { secrets: scrubSecretFields(b['secrets']) } : {}),
    ...(isPlainRecord(b['cli_access']) ? { cli_access: b['cli_access'] as unknown as CliAccessStatus } : {}),
    ...(isPlainRecord(b['api_access']) ? { api_access: b['api_access'] as unknown as ApiAccessStatus } : {}),
    ...(typeof b['both_configured'] === 'boolean' ? { both_configured: b['both_configured'] } : {}),
    ...(typeof b['credential_mode'] === 'string' ? { credential_mode: b['credential_mode'] as CredentialMode } : {}),
    ...(typeof b['effective_access'] === 'string' ? { effective_access: b['effective_access'] as EffectiveAccess } : {}),
    ...(typeof b['precedence_note'] === 'string' ? { precedence_note: b['precedence_note'] } : {}),
    checked_at_ms: dsFin(b['checked_at_ms']) ? b['checked_at_ms'] : (node.updated_at || 0),
  };
}

function mapSessionFromNode(node: StoreRawNode): AgentSessionRecord {
  const b = node.body;
  const statusTag = node.tags.find((t) => t.startsWith('status:'))?.slice(7);
  const sid = dsStr(b['session_id'], node.id.replace(/^agent_session:/, '')).trim();
  const status = (dsStr(b['status'], statusTag || 'ready') as AgentSessionRecord['status']);
  return {
    session_id: sid,
    agent_id: dsStr(b['agent_id'], dsStr(b['runtime_id'])),
    runtime_id: dsStr(b['runtime_id'], dsStr(b['agent_id'])),
    ...(typeof b['runtime_session_id'] === 'string' ? { runtime_session_id: b['runtime_session_id'] } : {}),
    status,
    ...(typeof b['title'] === 'string' ? { title: b['title'] } : {}),
    ...(typeof b['model'] === 'string' ? { model: b['model'] } : {}),
    ...(typeof b['cwd'] === 'string' ? { cwd: b['cwd'] } : {}),
    ...(typeof b['parent_session_id'] === 'string' ? { parent_session_id: b['parent_session_id'] } : {}),
    ...(typeof b['active_turn_id'] === 'string' ? { active_turn_id: b['active_turn_id'] } : {}),
    ...(dsFin(b['turn_count']) ? { turn_count: b['turn_count'] } : {}),
    ...(typeof b['reverted_to_checkpoint'] === 'string' ? { reverted_to_checkpoint: b['reverted_to_checkpoint'] } : {}),
    ...(Array.isArray(b['checkpoints']) ? { checkpoints: b['checkpoints'] as readonly SessionCheckpoint[] } : {}),
    ...(isPlainRecord(b['last_error']) ? { last_error: b['last_error'] as unknown as TurnFailure } : {}),
    ...(dsFin(b['created_at_ms']) ? { created_at_ms: b['created_at_ms'] } : {}),
    ...(dsFin(b['updated_at_ms']) ? { updated_at_ms: b['updated_at_ms'] } : node.updated_at ? { updated_at_ms: node.updated_at } : {}),
  };
}

function mapCheckpointFromNode(node: StoreRawNode): FileCheckpointManifest {
  const b = node.body;
  return {
    checkpoint_id: dsStr(b['checkpoint_id'], node.id.replace(/^agent_checkpoint:/, '')),
    session_id: dsStr(b['session_id']),
    turn_seq: dsFin(b['turn_seq']) ? b['turn_seq'] : 0,
    turn_id: dsStr(b['turn_id']),
    workspace_ref: dsStr(b['workspace_ref']),
    ...(typeof b['runtime_ref'] === 'string' ? { runtime_ref: b['runtime_ref'] } : {}),
    ...(typeof b['label'] === 'string' ? { label: b['label'] } : {}),
    files: Array.isArray(b['files']) ? b['files'] as readonly FileCheckpointEntry[] : [],
    changes: Array.isArray(b['changes']) ? b['changes'] as readonly DiffFileSummary[] : [],
    truncated: Boolean(b['truncated']),
    ...(typeof b['superseded_by'] === 'string' ? { superseded_by: b['superseded_by'] } : {}),
    ...(dsFin(b['created_at_ms']) ? { created_at_ms: b['created_at_ms'] } : {}),
  };
}

function mapInteractionFromNode(node: StoreRawNode): PendingInteractionInfo | null {
  if (node.tags.includes('status:resolved') || node.tags.includes('status:cancelled')) return null;
  const b = node.body;
  if (b['resolved'] === true || typeof b['verdict'] === 'string') return null;
  const iid = dsStr(b['interaction_id'], node.id.replace(/^inbox:/, '')).trim();
  const req = isPlainRecord(b['request']) ? b['request'] as unknown as InteractionRequest : null;
  if (!iid || !req) return null;
  return {
    interaction_id: iid,
    inbox_node_id: node.id,
    inbox_kind: dsStr(b['inbox_kind'], node.tags.find((t) => t.startsWith('inbox_kind:'))?.slice(11) || 'interaction'),
    session_id: dsStr(b['session_id']),
    agent_id: dsStr(b['agent_id']),
    runtime_id: dsStr(b['runtime_id']),
    ...(typeof b['turn_id'] === 'string' ? { turn_id: b['turn_id'] } : {}),
    request: req,
    timeout_ms: dsFin(b['timeout_ms']) ? b['timeout_ms'] : 60_000,
    created_at_ms: dsFin(b['created_at_ms']) ? b['created_at_ms'] : (node.updated_at || 0),
  };
}

function mapWakeFromNode(node: StoreRawNode): QuotaAutoResumeRecord | null {
  const b = node.body;
  const kind = dsStr(b['kind'] ?? b['trigger_kind']).trim();
  if (kind && kind !== 'quota_wake' && kind !== 'quota_auto_resume') return null;
  const sid = dsStr(b['session_id']).trim();
  const bk = dsStr(b['effective_bucket_key']).trim();
  if (!sid || !bk) return null;
  const stTag = node.tags.find((t) => t.startsWith('status:'))?.slice(7);
  return {
    trigger_id: dsStr(b['trigger_id'], node.id),
    session_id: sid,
    ...(typeof b['agent_id'] === 'string' ? { agent_id: b['agent_id'] } : {}),
    ...(typeof b['runtime_id'] === 'string' ? { runtime_id: b['runtime_id'] } : {}),
    effective_bucket_key: bk,
    ...(typeof b['constraint_id'] === 'string' ? { constraint_id: b['constraint_id'] } : {}),
    reset_at_ms: dsFin(b['reset_at_ms']) ? b['reset_at_ms'] : 0,
    jitter_ms: dsFin(b['jitter_ms']) ? b['jitter_ms'] : 0,
    wake_at_ms: dsFin(b['wake_at_ms']) ? b['wake_at_ms'] : 0,
    attempt: dsFin(b['attempt']) ? b['attempt'] : 1,
    attempts_used: dsFin(b['attempts_used']) ? b['attempts_used'] : 0,
    max_retries: dsFin(b['max_retries']) ? b['max_retries'] : 3,
    status: dsStr(b['status'], stTag || 'active') as QuotaWakeStatus,
    ...(typeof b['stop_reason'] === 'string' ? { stop_reason: b['stop_reason'] } : {}),
  };
}

export function createDirectAgentsTransport(
  client: ImpClient,
  ds: AgentsResolvedDirectStore,
): AgentsTransport {
  const posSeq = (n: number): number => Math.max(0, Math.trunc(n));
  return {
    async fetchRuntimes(s) {
      const [pluginRows, runtimeNodes, actorNodes, setupNodes] = await Promise.all([
        v1ReadTableRows(client, ds, 'plugins', s, 200),
        v1QueryTaggedNodes(client, ds, ['agent_runtime'], s, 200),
        v1QueryTaggedNodes(client, ds, ['actor', 'agent'], s, 200),
        v1QueryTaggedNodes(client, ds, ['plugin_setup'], s, 200),
      ]);
      const setupByPlugin = new Map<string, PluginSetupReport>();
      const setupModelsByPlugin = new Map<string, string[]>();
      const disabledModelsByPlugin = new Map<string, Set<string>>();
      for (const sn of setupNodes) {
        const rep = mapSetupReportFromNode(sn);
        setupByPlugin.set(rep.plugin, rep);
        if (sn.owner.trim() !== 'agent:lead' || sn.id !== `plugin_setup:${rep.plugin}`) continue;
        const b = sn.body;
        if (b['body_truncated'] === true || b['enabled'] !== true || !Array.isArray(b['models'])) continue;
        const dis = new Set<string>();
        const readyIds: string[] = [];
        const expose = b['state'] === 'ready' && b['models_exposed'] !== false;
        for (const raw of b['models']) {
          if (!isPlainRecord(raw)) continue;
          const id = dsStr(raw['id']).trim();
          if (!id) continue;
          if (raw['enabled'] === false) dis.add(id);
          else if (expose) readyIds.push(id);
        }
        if (dis.size) disabledModelsByPlugin.set(rep.plugin, dis);
        if (readyIds.length) setupModelsByPlugin.set(rep.plugin, readyIds);
      }
      const mergeRtModels = (pid: string, base: readonly string[]): string[] => {
        const dis = disabledModelsByPlugin.get(pid);
        const extra = setupModelsByPlugin.get(pid) ?? [];
        const out: string[] = [];
        const seen = new Set<string>();
        for (const raw of [...base, ...extra]) {
          const id = raw.trim();
          if (!id || seen.has(id) || dis?.has(id)) continue;
          seen.add(id);
          out.push(id);
        }
        return out;
      };
      const runtimesById = new Map<string, RuntimeCatalogItem>();
      for (const rn of runtimeNodes) {
        const b = rn.body;
        const rid = dsStr(b['runtime_id'], rn.id.replace(/^agent_runtime:/, '')).trim();
        if (!rid) continue;
        const pid = dsStr(b['plugin_id'], rid).trim();
        runtimesById.set(rid, {
          runtime_id: rid,
          plugin_id: pid,
          display_name: dsStr(b['display_name'], rid),
          description: dsStr(b['description']),
          provider_family: dsStr(b['provider_family'], pid),
          ...(typeof b['runtime_version'] === 'string' ? { runtime_version: b['runtime_version'] } : {}),
          contract_version: dsFin(b['contract_version']) ? b['contract_version'] : 1,
          contract_group: dsStr(b['contract_group'], 'agent_runtimes'),
          contract_group_title: dsStr(b['contract_group_title'], 'Agent Runtimes'),
          enabled: b['enabled'] !== false,
          registered: b['registered'] !== false,
          running: Boolean(b['running']),
          models: mergeRtModels(pid, dsStrArr(b['models'])),
          presets: dsStrArr(b['presets']),
          capabilities: isPlainRecord(b['capabilities']) ? b['capabilities'] as RuntimeCapabilities : {},
          ...(isPlainRecord(b['default_preset']) ? { default_preset: b['default_preset'] } : {}),
          ...(isPlainRecord(b['config_schema']) ? { config_schema: b['config_schema'] } : {}),
          ...(setupByPlugin.has(pid) ? { setup: setupByPlugin.get(pid)! } : {}),
        });
      }
      for (const pr of pluginRows) {
        if (pr['removed'] === true) continue;
        const pid = dsStr(pr['name']).trim();
        if (!pid) continue;
        const caps = Array.isArray(pr['capabilities']) ? pr['capabilities'] : [];
        const hasRt = caps.some((c) => typeof c === 'string' && c.includes('agent_runtime'));
        const existing = runtimesById.get(pid);
        if (existing) {
          runtimesById.set(pid, { ...existing, enabled: pr['enabled'] !== false });
        } else if (hasRt) {
          runtimesById.set(pid, {
            runtime_id: pid,
            plugin_id: pid,
            display_name: pid,
            description: dsStr(pr['description']),
            provider_family: pid,
            ...(typeof pr['plugin_version'] === 'string' ? { runtime_version: pr['plugin_version'] } : {}),
            contract_version: 1,
            contract_group: 'agent_runtimes',
            contract_group_title: 'Agent Runtimes',
            enabled: pr['enabled'] !== false,
            registered: true,
            running: pr['enabled'] !== false,
            models: mergeRtModels(pid, []),
            presets: [],
            capabilities: {},
            ...(setupByPlugin.has(pid) ? { setup: setupByPlugin.get(pid)! } : {}),
          });
        }
      }
      const profiles: AgentProfileItem[] = actorNodes
        .filter((an) => typeof an.body['runtime'] === 'string' || typeof an.body['agent_type'] === 'string')
        .map((an) => ({
          id: dsStr(an.body['id'], an.id.replace(/^agent:/, '')),
          runtime: dsStr(an.body['runtime'], dsStr(an.body['agent_type'])),
          enabled: an.body['enabled'] !== false,
          ...(typeof an.body['display_name'] === 'string' ? { display_name: an.body['display_name'] } : {}),
          ...(typeof an.body['model'] === 'string' ? { model: an.body['model'] } : {}),
          ...(typeof an.body['workspace_root'] === 'string' ? { workspace_root: an.body['workspace_root'] } : {}),
        }));
      return {
        ok: true,
        agents_plugin_running: true,
        contract_group: 'agent_runtimes',
        contract_group_title: 'Agent Runtimes',
        runtimes: [...runtimesById.values()],
        profiles,
        warnings: [],
      };
    },
    async fetchPluginsSetup(s): Promise<PluginsSetupListResponse> {
      const [pluginRows, setupNodes] = await Promise.all([
        v1ReadTableRows(client, ds, 'plugins', s, 200),
        v1QueryTaggedNodes(client, ds, ['plugin_setup'], s, 200),
      ]);
      const enabledByName = new Map<string, boolean>();
      for (const r of pluginRows) {
        const name = dsStr(r['name']).trim();
        if (name && r['removed'] !== true) enabledByName.set(name, r['enabled'] !== false);
      }
      const plugins: PluginSetupReport[] = setupNodes.map((n) => {
        const rep = mapSetupReportFromNode(n);
        const en = enabledByName.get(rep.plugin);
        return en === undefined ? rep : { ...rep, enabled: en };
      });
      return { ok: true, plugins };
    },
    async togglePlugin(p, enabled) {
      await v1PostJson(client, ds, 'commit', {
        preconditions: [],
        ops: [{ TablePatch: { table: 'plugins', pk: { Text: p }, fields: { enabled: { Bool: enabled } } } }],
        client_op_id: mkClientOpId('ag-toggle'),
      });
      await dispatchAgentsDirectCommand(client, ds, 'plugin.toggle', 'two_way', { plugin: p, enabled });
    },
    async installBinary(p, req) {
      if (!req.confirmed) throw new AgentsApiError(400, 'E_CONFIRM_REQUIRED', 'Binary installation requires confirmation.');
      const res = await dispatchAgentsDirectCommand(client, ds, 'plugin.setup.install', 'one_way', { plugin: p, ...req });
      return { ok: true, executed: true, command: res.commandId };
    },
    async uninstallBinary(p, req) {
      if (!req.confirmed) throw new AgentsApiError(400, 'E_CONFIRM_REQUIRED', 'Binary uninstall requires confirmation.');
      const res = await dispatchAgentsDirectCommand(client, ds, 'plugin.setup.uninstall', 'one_way', { plugin: p, ...req });
      return { ok: true, executed: true, command: res.commandId };
    },
    async putSecret(p, req) {
      if (typeof req.value === 'string' && req.value.length > 0) {
        throw new AgentsApiError(
          403,
          'E_DIRECT_STORE_SECRET_FORBIDDEN',
          'Plaintext secrets cannot be written to the Store; configure secrets on the local host.',
        );
      }
      if (!req.grant_existing) {
        throw new AgentsApiError(400, 'E_INVALID_SECRET_OP', 'Secret value required on local host.');
      }
      await dispatchAgentsDirectCommand(client, ds, 'plugin.secret.grant', 'two_way', {
        plugin: p,
        key: req.key,
        global: Boolean(req.global),
        grant_existing: true,
      });
      return { ok: true, plugin: p, key: req.key, present: true };
    },
    async deleteSecret(p, key, global = false) {
      await dispatchAgentsDirectCommand(client, ds, 'plugin.secret.delete', 'one_way', {
        plugin: p,
        key,
        global: Boolean(global),
      });
      return { ok: true, plugin: p, key, present: false };
    },
    async startAuth(p, req) {
      const cmd = await dispatchAgentsDirectCommand(client, ds, 'plugin.setup.auth', 'two_way', { plugin: p, ...req });
      const node = await v1ReadNode(client, ds, `plugin_auth_session:${p}`);
      const session = node && isPlainRecord(node.body['session'])
        ? node.body['session'] as unknown as SetupAuthSession
        : { session_id: cmd.commandId, plugin: p, action: req.action, effective_action: req.action, state: 'running' as const };
      return { ok: true, plugin: p, session };
    },
    async getAuthStatus(p, refresh = false) {
      if (refresh) {
        await dispatchAgentsDirectCommand(client, ds, 'plugin.setup.auth.status', 'read', { plugin: p });
      }
      const [authNode, setupNode] = await Promise.all([
        v1ReadNode(client, ds, `plugin_auth_session:${p}`),
        v1ReadNode(client, ds, `plugin_setup:${p}`),
      ]);
      const session = authNode && isPlainRecord(authNode.body['session'])
        ? authNode.body['session'] as unknown as SetupAuthSession
        : undefined;
      return {
        ok: true,
        plugin: p,
        ...(session ? { session } : {}),
        ...(setupNode ? { setup: mapSetupReportFromNode(setupNode) } : {}),
      };
    },
    async cancelAuth(p, sid) {
      await dispatchAgentsDirectCommand(client, ds, 'plugin.setup.auth.cancel', 'two_way', {
        plugin: p,
        confirmed: true,
        ...(sid ? { session_id: sid } : {}),
      });
      return { ok: true, plugin: p };
    },
    async verifySetup(p, o) {
      await dispatchAgentsDirectCommand(client, ds, 'plugin.setup.verify', 'two_way', {
        plugin: p,
        ...(o?.target ? { target: o.target } : {}),
        ...(o?.secretKey ? { secret_key: o.secretKey } : {}),
      });
      const setupNode = await v1ReadNode(client, ds, `plugin_setup:${p}`);
      const setup = setupNode ? mapSetupReportFromNode(setupNode) : undefined;
      return {
        ok: setup ? setup.state === 'ready' : true,
        plugin: p,
        status: setup?.state ?? 'queued',
        ...(o?.target ? { target: o.target } : {}),
        ...(o?.secretKey ? { secret_key: o.secretKey } : {}),
        latency_ms: 0,
        message: setup?.summary || 'Verification command queued.',
        ...(setup ? { setup } : {}),
      };
    },
    async setCredentialMode(p, mode) {
      await dispatchAgentsDirectCommand(client, ds, 'plugin.credential_mode.set', 'two_way', { plugin: p, mode });
    },
    async fetchSessions(s) {
      const [sessNodes, inboxNodes, wakeNodes] = await Promise.all([
        v1QueryTaggedNodes(client, ds, ['agent_session'], s, 200),
        v1QueryTaggedNodes(client, ds, ['inbox'], s, 200),
        v1QueryTaggedNodes(client, ds, ['cron_trigger'], s, 200),
      ]);
      const sessions = sessNodes.map(mapSessionFromNode).sort((a, b) => (b.updated_at_ms ?? 0) - (a.updated_at_ms ?? 0));
      const pending_interactions: PendingInteractionInfo[] = [];
      for (const n of inboxNodes) {
        const m = mapInteractionFromNode(n);
        if (m) pending_interactions.push(m);
      }
      const quota_wakes: QuotaAutoResumeRecord[] = [];
      for (const n of wakeNodes) {
        const w = mapWakeFromNode(n);
        if (w) quota_wakes.push(w);
      }
      return { ok: true, sessions, pending_interactions, quota_wakes };
    },
    async fetchSession(id, s) {
      const [directNode, prefixedNode, cpNodes, inboxNodes, wakeNodes] = await Promise.all([
        v1ReadNode(client, ds, id, s),
        id.startsWith('agent_session:') ? Promise.resolve(null) : v1ReadNode(client, ds, `agent_session:${id}`, s),
        v1QueryTaggedNodes(client, ds, ['agent_checkpoint'], s, 200),
        v1QueryTaggedNodes(client, ds, ['inbox'], s, 200),
        v1QueryTaggedNodes(client, ds, ['cron_trigger'], s, 200),
      ]);
      const node = directNode ?? prefixedNode;
      if (!node) throw new AgentsApiError(404, 'not_found', `Session '${id}' not found`);
      const session = mapSessionFromNode(node);
      const sid = session.session_id;
      const file_checkpoints = cpNodes.map(mapCheckpointFromNode).filter((c) => c.session_id === sid);
      const pending_interactions: PendingInteractionInfo[] = [];
      for (const n of inboxNodes) {
        const m = mapInteractionFromNode(n);
        if (m && m.session_id === sid) pending_interactions.push(m);
      }
      const quota_wakes: QuotaAutoResumeRecord[] = [];
      for (const n of wakeNodes) {
        const w = mapWakeFromNode(n);
        if (w && w.session_id === sid) quota_wakes.push(w);
      }
      return { ok: true, session, file_checkpoints, pending_interactions, quota_wakes };
    },
    async fetchTape(id, after = 0, s) {
      const nodes = await v1QueryTaggedNodes(client, ds, ['agent_tape'], s, 200);
      const floor = posSeq(after);
      const envs: AgentEventEnvelope[] = [];
      for (const n of nodes) {
        const b = n.body;
        const nSid = dsStr(b['session_id']).trim();
        if (nSid && nSid !== id && !n.tags.includes(`agent_session:${id}`)) continue;
        const rawList = Array.isArray(b['events']) ? b['events'] : [b];
        for (const item of rawList) {
          if (!isPlainRecord(item)) continue;
          const evSeq = dsFin(item['seq']) ? item['seq'] : 0;
          if (evSeq <= floor) continue;
          envs.push({
            seq: evSeq,
            session_id: dsStr(item['session_id'], id),
            runtime_id: dsStr(item['runtime_id'], dsStr(b['runtime_id'])),
            origin: dsStr(item['origin'], dsStr(b['origin'], 'agent')),
            ...(typeof item['turn_id'] === 'string' ? { turn_id: item['turn_id'] } : {}),
            ts_ms: dsFin(item['ts_ms']) ? item['ts_ms'] : (n.updated_at || 0),
            event: isPlainRecord(item['event']) ? item['event'] : item,
          });
        }
      }
      envs.sort((a, b) => a.seq - b.seq);
      return envs.slice(-300);
    },
    async createSession(req) {
      const op = req.mode === 'resume' ? 'session.resume' : req.mode === 'fork' ? 'session.fork' : 'session.create';
      const cmd = await dispatchAgentsDirectCommand(client, ds, op, 'two_way', req as unknown as Record<string, unknown>);
      const sid = req.session_id || cmd.commandId;
      const existing = req.session_id ? await v1ReadNode(client, ds, req.session_id) : null;
      if (existing) return mapSessionFromNode(existing);
      return {
        session_id: sid,
        agent_id: req.agent_id || '',
        runtime_id: req.agent_id || '',
        status: 'creating',
        ...(req.cwd || req.cwd_override ? { cwd: req.cwd || req.cwd_override } : {}),
        ...(req.parent_session_id ? { parent_session_id: req.parent_session_id } : {}),
        ...(req.model_override ? { model: req.model_override } : {}),
      };
    },
    async startTurn(id, prompt, model) {
      const cmd = await dispatchAgentsDirectCommand(client, ds, 'session.turn_start', 'two_way', {
        session_id: id,
        prompt,
        ...(model ? { model_override: model } : {}),
      });
      return { turn_id: cmd.commandId };
    },
    async steerTurn(id, prompt, turnId) {
      await dispatchAgentsDirectCommand(client, ds, 'session.turn_steer', 'two_way', {
        session_id: id,
        prompt,
        ...(turnId ? { turn_id: turnId } : {}),
      });
    },
    async cancelTurn(id, reason) {
      await dispatchAgentsDirectCommand(client, ds, 'session.turn_cancel', 'two_way', {
        session_id: id,
        ...(reason ? { reason } : {}),
      });
      const node = await v1ReadNode(client, ds, id);
      return node ? mapSessionFromNode(node) : { session_id: id, agent_id: '', runtime_id: '', status: 'interrupted' };
    },
    async revertSession(id, checkpoint_id) {
      await dispatchAgentsDirectCommand(client, ds, 'session.revert', 'one_way', { session_id: id, checkpoint_id });
      const node = await v1ReadNode(client, ds, id);
      return {
        ok: true,
        session: node ? mapSessionFromNode(node) : { session_id: id, agent_id: '', runtime_id: '', status: 'ready', reverted_to_checkpoint: checkpoint_id },
        checkpoint: { checkpoint_id },
      };
    },
    async closeSession(id) {
      await dispatchAgentsDirectCommand(client, ds, 'session.close', 'one_way', { session_id: id });
      return { session_id: id, agent_id: '', runtime_id: '', status: 'closed' };
    },
    async cancelQuotaWake(id) {
      await dispatchAgentsDirectCommand(client, ds, 'quota_wake.cancel', 'two_way', { session_id: id });
      return 1;
    },
    async replyInteraction(id, d) {
      const directId = id.startsWith('inbox:') ? id : `inbox:${id}`;
      const existing = (await v1ReadNode(client, ds, directId)) ?? (await v1ReadNode(client, ds, id));
      if (existing) {
        const nextTags = existing.tags.filter((t) => !t.startsWith('status:'));
        nextTags.push('status:resolved');
        await v1PostJson(client, ds, 'commit', {
          preconditions: [{ NodeVersion: { id: existing.id, expected: existing.version } }],
          ops: [{
            PutNode: {
              id: existing.id,
              tags: nextTags,
              body: {
                ...existing.body,
                verdict: d.verdict,
                ...(d.answers ? { answers: d.answers } : {}),
                ...(d.content ? { content: d.content } : {}),
                ...(d.reason ? { reason: d.reason } : {}),
                resolved: true,
              },
            },
          }],
          client_op_id: mkClientOpId('ag-reply'),
        });
      }
      await dispatchAgentsDirectCommand(client, ds, 'interaction.reply', 'two_way', {
        interaction_id: id,
        decision: d,
      });
    },
    async fetchQuota(sid, s): Promise<QuotaOverviewResponse> {
      const revs = await v1ProbeTableRevs(client, ds, ['quota_profiles', 'quota_snapshots', 'usage_events'], s);
      const [profiles, snapshots, events, wakeNodes] = await Promise.all([
        v1ReadTableRows(client, ds, 'quota_profiles', s, 200, revs),
        v1ReadTableRows(client, ds, 'quota_snapshots', s, 200, revs),
        v1ReadTableRows(client, ds, 'usage_events', s, 200, revs),
        v1QueryTaggedNodes(client, ds, ['cron_trigger'], s, 200),
      ]);
      const quota_snapshots: QuotaSnapshotView[] = snapshots.map((r) => ({
        id: dsStr(r['id']),
        bucket_key: dsStr(r['bucket_key']),
        constraint_id: dsStr(r['constraint_id']),
        ts_ms: dsFin(r['ts_ms']) ? r['ts_ms'] : 0,
        ...(dsFin(r['remaining_fraction']) ? { remaining_fraction: r['remaining_fraction'] } : {}),
        ...(dsFin(r['remaining_units']) ? { remaining_units: r['remaining_units'] } : {}),
        ...(dsFin(r['limit_units']) ? { limit_units: r['limit_units'] } : {}),
        ...(dsFin(r['reset_at_ms']) ? { reset_at_ms: r['reset_at_ms'] } : {}),
        ...(dsFin(r['errors_429']) ? { errors_429: r['errors_429'] } : {}),
      }));
      const snapByBucket = new Map<string, QuotaSnapshotView>();
      for (const sn of quota_snapshots) {
        const prev = snapByBucket.get(sn.bucket_key);
        if (!prev || sn.ts_ms >= prev.ts_ms) snapByBucket.set(sn.bucket_key, sn);
      }
      const bucketMap = new Map<string, {
        isSub: boolean;
        count: number;
        billed: number;
        shadow: number;
        totalTokens: number;
        input: number;
        output: number;
        cacheRead: number;
      }>();
      let billed_usd = 0, shadow_usd = 0, total_events = 0;
      for (const ev of events) {
        if (sid && dsStr(ev['session_id']).trim() && dsStr(ev['session_id']).trim() !== sid) continue;
        total_events += 1;
        const bk = dsStr(ev['effective_bucket_key'], dsStr(ev['bucket_key'], 'default')).trim() || 'default';
        const b = dsFin(ev['billed_usd']) ? ev['billed_usd'] : 0;
        const sh = dsFin(ev['shadow_usd']) ? ev['shadow_usd'] : 0;
        billed_usd += b;
        shadow_usd += sh;
        const cur = bucketMap.get(bk) ?? {
          isSub: bk.includes(':sub:'),
          count: 0,
          billed: 0,
          shadow: 0,
          totalTokens: 0,
          input: 0,
          output: 0,
          cacheRead: 0,
        };
        cur.count += 1;
        cur.billed += b;
        cur.shadow += sh;
        cur.input += dsFin(ev['uncached_input_tokens']) ? ev['uncached_input_tokens'] : 0;
        cur.output += dsFin(ev['output_tokens']) ? ev['output_tokens'] : 0;
        cur.cacheRead += dsFin(ev['cache_read_tokens']) ? ev['cache_read_tokens'] : 0;
        cur.totalTokens += dsFin(ev['total_tokens']) ? ev['total_tokens'] : 0;
        bucketMap.set(bk, cur);
      }
      for (const bk of snapByBucket.keys()) {
        if (!bucketMap.has(bk)) {
          bucketMap.set(bk, { isSub: bk.includes(':sub:'), count: 0, billed: 0, shadow: 0, totalTokens: 0, input: 0, output: 0, cacheRead: 0 });
        }
      }
      const buckets: BucketUsageSummary[] = [...bucketMap.entries()].map(([bk, agg]) => {
        const latest = snapByBucket.get(bk);
        return {
          effective_bucket_key: bk,
          is_subscription: agg.isSub,
          event_count: agg.count,
          totals: {
            uncached_input_tokens: agg.input,
            cache_read_tokens: agg.cacheRead,
            output_tokens: agg.output,
            total_tokens: agg.totalTokens || (agg.input + agg.cacheRead + agg.output),
          },
          billed_usd: agg.billed,
          shadow_usd: agg.shadow,
          ...(latest ? { latest_quota: latest } : {}),
        };
      });
      const quota_wakes: QuotaAutoResumeRecord[] = [];
      for (const n of wakeNodes) {
        const w = mapWakeFromNode(n);
        if (w && (!sid || w.session_id === sid)) quota_wakes.push(w);
      }
      return {
        ok: true,
        now_ms: Date.now(),
        total_events,
        billed_usd,
        shadow_usd,
        buckets,
        quota_profiles: profiles,
        quota_snapshots,
        quota_wakes,
      };
    },
    openEvents(_id, after, signal) {
      return client.openSse(agentsV1Url(client, ds, `events?since_seq=${posSeq(after)}`), { signal });
    },
  };
}

export function mountAgentsView(root: HTMLElement, ctx: WidgetContext, opts: MountAgentsViewOptions = {}): void {
  defineAgentsView();
  const doc = root.ownerDocument, sync = ctx.state?.sync, sig = ctx.signal;
  const view = doc.createElement(IMP_AGENTS_VIEW_TAG) as ImpAgentsView;
  view.transport = opts.transport ?? createHttpAgentsTransport(opts.client, opts);
  view.isOffline = () => !!opts.isOffline?.() || isAgentsSyncOffline(sync?.peek());
  let switchedStore = false;
  const hostStoreId = (): string => (opts.getStoreId?.() ?? opts.storeId ?? '').trim();
  const curStoreId = (): string => {
    const s = (sync?.peek()?.storeId ?? '').trim();
    if (s && (s !== 'default' || !hostStoreId() || switchedStore)) return s;
    return hostStoreId() || 'default';
  };
  const isAuthReq = (): boolean => isAgentsSyncAuthRequired(sync?.peek());
  view.configureCache({
    ...(opts.offlineCache !== undefined ? { explicitCache: opts.offlineCache } : {}),
    getStoreId: curStoreId,
    getExpectedInstanceId: () => (opts.client?.instanceId ?? '').trim(),
    getExpectedPrincipalHash: () => {
      const sp = (sync?.peek() as Record<string, unknown> | undefined)?.['principalHash'];
      if (typeof sp === 'string' && sp.trim()) return sp.trim();
      const cp = (opts.client as Record<string, unknown> | undefined)?.['principalHash'];
      return typeof cp === 'string' ? cp.trim() : '';
    },
    isAuthBlocked: isAuthReq,
    isDirectStore: () => {
      const cfg = normDirectOpt(opts, opts.client);
      if (cfg?.mode === 'legacy') return false;
      if (cfg?.mode === 'direct' || cfg?.storeBaseUrl || cfg?.autoDetect) return true;
      if (opts.client && resolveAgentsDirectStoreSync(opts.client, opts)) return true;
      return hasStaticShellMeta();
    },
  });
  let prevSyncStore = (sync?.peek()?.storeId ?? '').trim();
  let prevStore = curStoreId(), prevOff = isAgentsSyncOffline(sync?.peek()), prevAuth = isAuthReq();
  const stopSync = sync ? effect(() => {
    const next = sync.value;
    if (sig.aborted) return;
    const off = isAgentsSyncOffline(next), offCh = off !== prevOff;
    const auth = isAgentsSyncAuthRequired(next);
    const nextSyncStore = (next?.storeId ?? '').trim();
    if (nextSyncStore !== prevSyncStore) {
      prevSyncStore = nextSyncStore;
      switchedStore = true;
    }
    const nextStore = curStoreId();
    const storeCh = nextStore !== prevStore;
    const authEntered = auth && !prevAuth;
    const authExited = !auth && prevAuth;
    prevStore = nextStore; prevOff = off; prevAuth = auth;
    if (authEntered || storeCh || authExited || offCh) {
      untrack(() => {
        if (authEntered) view.handleAuthWipe();
        else if (storeCh) view.handleScopeSwitch();
        else if (authExited) void view.refreshAll();
        else if (offCh) {
          if (!off && !auth && !view.hasNetSettled() && view.isConnected) void view.refreshAll();
          else if (view.isConnected) view.render();
        }
      });
    }
  }) : null;
  view.onOpenSettings = (section, href) => {
    void ctx.dispatch('workbench.view.settings', { section, q: '' }).then((r) => {
      if (!r.ok && !sig.aborted) doc.defaultView?.location.assign(href);
    });
  };
  const apply = (p: Readonly<Record<string, unknown>>): void => {
    if (sig.aborted) return;
    const rt = typeof p['runtime'] === 'string' ? p['runtime'].trim() : '';
    const sid = typeof p['session'] === 'string' ? p['session'].trim() : '';
    if (rt) view.selectRuntime(rt);
    if (sid) void view.selectSession(sid);
  };
  root.replaceChildren(view);
  apply(ctx.params.peek());
  const unsub = ctx.params.subscribe(apply);
  sig.addEventListener('abort', () => {
    unsub(); stopSync?.();
    if (view.parentNode === root) view.remove();
    view.resetPending();
  }, { once: true });
}
