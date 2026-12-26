// iOS in-WKWebView atomic ui_version offline shell warmer & native Zone B bridge wiring
// (specs/mobile-native.md; specs/offline.md).

import {
  type DeepLinkRoute,
  type PlatformAdapter,
  type SafeInsets,
  type ShellStateReason,
  type WarmPolicy,
  validateExternalUrl,
} from '@imp/core/host/platform';
import type {
  HostConstraintHint,
  IntentOptions,
  PrefetchLoader,
  PrefetchScheduler,
} from '@imp/core/prefetch';
import { type ReadonlySignal, signal } from '@imp/core/reactive';
import {
  BLOB_ID_RE,
  type BlobThumbWidth,
  MAX_MOBILE_CACHED_BLOBS_BYTES,
  OFFLINE_CACHE_SYMBOL,
  type OfflineCache,
  type OfflineCacheOptions,
  SAFE_INLINE_IMAGE_MIMES,
  notifyOfflineCacheMemoryWarning,
} from './offline_cache';

export const SHELL_WARM_CAPABILITY = 'offline.shell_warm_v1';
export const AUTH_SESSION_CAPABILITY = 'auth.session_v1';
export const SWITCHER_CAPABILITY = 'switcher.v1';
/** Native host capability enabling live Low Data and Low Power Mode constraint hints. */
export const CONSTRAINTS_CAPABILITY = 'constraints.v1';
const INSETS_CAPABILITY = 'insets.v1';

/** Shared cross-module symbol hosting the Workbench `PrefetchScheduler` instance. */
export const PREFETCH_SCHEDULER_SYMBOL = Symbol.for('imp.prefetch.v1');
/** Shared cross-module symbol caching the latest frozen native `{ lowData, lowPower }` hint. */
export const PREFETCH_HINT_SYMBOL = Symbol.for('imp.prefetch.hint.v1');

/** Euclidean `touchmove` distance (px) above which a touch-promoted prefetch cancels immediately. */
export const TOUCH_PREFETCH_SLOP_PX = 8;
/** Mobile / `WKWebView` JS heap ceiling (35 MiB; specs/instant-local-ui.md INV-PERF-MEM-01). */
export const MAX_MOBILE_JS_HEAP_BYTES = 35 * 1024 * 1024;
/** Mobile / `WKWebView` thumbnail-only blob cache ceiling (32 MiB; specs/instant-local-ui.md INV-PERF-MEM-01). */
export const MAX_MOBILE_THUMB_BLOB_CACHE_BYTES = MAX_MOBILE_CACHED_BLOBS_BYTES;
/** Per-entry ceiling for cached mobile thumbnail blobs (1 MiB; rejects multi-MB payloads). */
export const MAX_MOBILE_THUMB_BLOB_ENTRY_BYTES = 1 * 1024 * 1024;
const MAX_MOBILE_THUMB_BLOB_ENTRIES = 1_024;

const MAX_WARM_ASSETS = 512;
export const MAX_WARM_ASSET_BYTES = 2 * 1024 * 1024;
const MAX_WARM_DECODED_BYTES = 32 * 1024 * 1024;
const MAX_WARM_TRANSFER_BYTES = 16 * 1024 * 1024;
const MAX_WARM_EXPENSIVE_TRANSFER_BYTES = 8 * 1024 * 1024;
const WARM_CONCURRENCY = 4;
const WARM_EXPENSIVE_CONCURRENCY = 2;
const WARM_IDLE_DELAY_MS = 1_500;
const WARM_RECHECK_INTERVAL_MS = 24 * 60 * 60 * 1_000;
const WARM_DEBOUNCE_MS = 10_000;
const WARM_COOLDOWN_MS = 30_000;
const WARM_BACKOFF_BASE_MS = 30_000;
const WARM_BACKOFF_MAX_MS = 15 * 60 * 1_000;
const MAX_QUEUED_OUTBOX_COUNT = 10_000;
const QUEUED_COUNT_DEBOUNCE_MS = 250;
export const SSE_PAUSE_GRACE_MS = 1_500;
const SESSION_REFRESH_LEEWAY_MS = 60_000;

const OPTIONAL_SHELL_RESERVE_BYTES = 64 * 1024;
const MAX_BUFFERED_DEEP_LINKS = 8;

const VERSION_TOKEN_RE = /^[A-Za-z0-9._-]{1,64}$/;
const ROUTE_TOKEN_RE = /^[A-Za-z0-9._:-]{1,128}$/;
const ENCODED_TRAVERSAL_RE = /\\|%2[ef]|%5c/i;
const UI_IMM_RE = /^\/assets\/[0-9a-f]{16}\/ui\/(.+)$/;
const PLUGIN_IMM_RE = /^\/plugin-assets\/([A-Za-z0-9._-]+)\/[0-9a-f]{16}\/(.+)$/;
const ICON_PATH_RE = /^\/(?:favicon\.svg|icon\.svg|favicon\.ico|icon-192\.png|icon-512\.png|icon-512-maskable\.png|apple-touch-icon\.png)$/;
const CODE_EXT_RE = /\.(?:js|mjs|css|json)$/i;
const LAZY_UI_RE = /^components\/(?:canvas_annotator|diff_view)\.(?:css|js)$/;
const PAGE_ID_RE = /^[a-z][a-z0-9_-]{0,31}$/;
const MOBILE_THUMB_KEY_RE = /^thumb:(320|640):([0-9a-f]{64})$/;
const SOFTWARE_RENDERER_RE =
  /\b(?:swiftshader|llvmpipe|softpipe|microsoft basic render|mesa offscreen|apple software|software renderer|software webgl|software rasterizer)\b/i;
const UTF8_DEC = new TextDecoder('utf-8');

export type WarmAssetTier = 1 | 2 | 3;
export type WarmAssetSource = 'ui' | 'workbench' | 'plugin';

export interface ClassifiedWarmAsset {
  readonly url: string;
  readonly relPath: string;
  readonly tier: WarmAssetTier;
  readonly required: boolean;
}

export interface WarmPluginEntry {
  readonly name: string;
  readonly assetUrls?: readonly string[];
}

export interface WarmManifest {
  readonly ok?: boolean;
  readonly uiVersion?: string;
  readonly assetManifestHash?: string;
  readonly shellUrl?: string;
  readonly uiAssets?: readonly string[];
  readonly enabled: readonly WarmPluginEntry[];
}

export type WarmPhase = 'idle' | 'warming' | 'ready' | 'deferred' | 'skipped' | 'failed' | 'disabled';

export interface ShellWarmState {
  readonly phase: WarmPhase;
  readonly warmedUiVersion: string | null;
  readonly reason?: string;
  readonly assetCount?: number;
  readonly decodedBytes?: number;
  readonly skippedOptional?: number;
  readonly nextRetryAtMs?: number;
}

export type WarmOutcome =
  | { readonly status: 'warmed'; readonly uiVersion: string; readonly assetCount: number; readonly decodedBytes: number; readonly skippedOptional: number }
  | { readonly status: 'skipped'; readonly reason: string }
  | { readonly status: 'deferred'; readonly reason: string }
  | { readonly status: 'aborted'; readonly reason: string }
  | { readonly status: 'failed'; readonly reason: string; readonly backoffMs: number };

export interface PersistWarmManifestContext {
  readonly priorWarmedVersion: string | null;
  readonly liveVersion: string;
  readonly schemaVersion: number;
}

export type TimerHandle = ReturnType<typeof setTimeout>;

export interface IosShellWarmerOptions<M extends WarmManifest = WarmManifest> {
  readonly platform: PlatformAdapter;
  readonly origin: string;
  readonly basePath?: string;
  readonly instanceId: string;
  readonly liveUiVersion: string;
  readonly hotReload?: boolean;
  readonly getSchemaVersion: () => number;
  readonly isOnline?: () => boolean;
  readonly fetch: (url: string, init: RequestInit) => Promise<Response>;
  readonly fetchManifest: (signal: AbortSignal) => Promise<M | null>;
  readonly persistManifest: (manifest: M, ctx: PersistWarmManifestContext) => Promise<boolean>;
  readonly pruneManifests?: (keepVersions: readonly string[]) => Promise<unknown>;
  readonly onUpdateReady?: (uiVersion: string) => void;
  readonly getTransferSize?: (url: string, decodedBytes: number, startedAt: number) => number;
  readonly getHeapUsedBytes?: () => number | null;
  readonly maxHeapBytes?: number;
  readonly now?: () => number;
  readonly setTimer?: (fn: () => void, ms: number) => TimerHandle;
  readonly clearTimer?: (handle: TimerHandle) => void;
  readonly signal?: AbortSignal;
}

export interface WarmScheduleOptions<M extends WarmManifest = WarmManifest> {
  readonly reason?: 'idle' | 'version_change' | 'resume' | 'manual';
  readonly manifest?: M | null;
  readonly forceFetch?: boolean;
  readonly hintUiVersion?: string;
}

export interface IosShellWarmer<M extends WarmManifest = WarmManifest> {
  readonly enabled: boolean;
  readonly state: ReadonlySignal<ShellWarmState>;
  schedule(opts?: WarmScheduleOptions<M>): void;
  runNow(opts?: { readonly manifest?: M | null; readonly forceFetch?: boolean; readonly manual?: boolean; readonly hintUiVersion?: string }): Promise<WarmOutcome>;
  cancel(): void;
  pause(): void;
  resume(): void;
  reportReady(uiVersion: string): Promise<void>;
  reportFailed(reason: ShellStateReason, uiVersion?: string): Promise<void>;
  reportNeedsRewarm(reason?: ShellStateReason): Promise<void>;
  reportSchemaVersion(schemaVersion: number): Promise<boolean>;
  reportQueuedCount(count: number, immediate?: boolean): void;
  resetAfterClear(): void;
  dispose(): void;
}

const normBase = (raw?: string): string => {
  const s = (raw ?? '').trim().replace(/\/+$/, '');
  return !s ? '' : s.startsWith('/') ? s : `/${s}`;
};

const stripBase = (pathname: string, base: string): string | null => {
  if (!base) return pathname.startsWith('/') ? pathname : null;
  if (pathname === base) return '/';
  return pathname.startsWith(`${base}/`) ? pathname.slice(base.length) : null;
};

const isCleanRel = (tail: string): boolean =>
  tail.length > 0 && !tail.includes('//') && tail.split('/').every((s) => s.length > 0 && s !== '.' && s !== '..');

const cancelBody = (res: Response): void => {
  try { void res.body?.cancel().catch(() => {}); } catch { /* ignore */ }
};

const splitTokens = (raw: string | null): string[] =>
  raw ? raw.split(',').map((t) => t.split('=', 1)[0]!.trim().toLowerCase()).filter(Boolean) : [];

const mimeOf = (raw: string | null): string => (raw ?? '').split(';', 1)[0]!.trim().toLowerCase();

const decodeHtmlAttr = (raw: string): string =>
  raw
    .replace(/&quot;/gi, '"')
    .replace(/&#(?:39|x27);/gi, "'")
    .replace(/&lt;/gi, '<')
    .replace(/&gt;/gi, '>')
    .replace(/&amp;/gi, '&');

/** Classifies a single precache URL against the strict iOS same-origin allowlist, or returns `null` to skip. */
export function classifyWarmAssetUrl(
  raw: string,
  origin: string,
  basePath: string,
  source: WarmAssetSource,
): ClassifiedWarmAsset | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!trimmed || !origin) return null;
  const rawPathPart = trimmed.split(/[?#]/, 1)[0]!;
  if (ENCODED_TRAVERSAL_RE.test(rawPathPart)) return null;
  let u: URL;
  try {
    u = new URL(trimmed, origin);
  } catch {
    return null;
  }
  if (u.origin !== origin || u.username || u.password || u.hash) return null;
  if (ENCODED_TRAVERSAL_RE.test(u.pathname)) return null;
  const rel = stripBase(u.pathname, normBase(basePath));
  if (!rel || rel === '/manifest.webmanifest' || rel === '/manifest.json' || rel === '/shell.html') return null;

  const uiMatch = UI_IMM_RE.exec(rel);
  if (uiMatch) {
    const tail = uiMatch[1]!;
    if (u.search || !isCleanRel(tail) || tail.startsWith('gallery/')) return null;
    const tier: WarmAssetTier = LAZY_UI_RE.test(tail) ? 3 : 1;
    return { url: u.href, relPath: rel, tier, required: tier < 3 };
  }

  const pluginMatch = PLUGIN_IMM_RE.exec(rel);
  if (pluginMatch) {
    const pluginName = pluginMatch[1]!;
    const tail = pluginMatch[2]!;
    if (u.search || pluginName === '.' || pluginName === '..' || !isCleanRel(tail)) return null;
    const isCode = CODE_EXT_RE.test(tail);
    const tier: WarmAssetTier = !isCode ? 3 : source === 'workbench' ? 1 : 2;
    return { url: u.href, relPath: rel, tier, required: tier < 3 };
  }

  if (ICON_PATH_RE.test(rel)) {
    const entries = [...u.searchParams.entries()];
    if (entries.length !== 1 || entries[0]![0] !== 'v' || !VERSION_TOKEN_RE.test(entries[0]![1])) return null;
    return { url: u.href, relPath: rel, tier: 3, required: false };
  }

  return null;
}

/** Resolves the exact version-keyed `<origin><basePath>/shell.html?v=<uiVersion>` URL. */
export function resolveWarmShellUrl(
  rawShellUrl: string | undefined,
  origin: string,
  basePath: string,
  uiVersion: string,
): string | null {
  if (!origin || !VERSION_TOKEN_RE.test(uiVersion)) return null;
  const base = normBase(basePath);
  const candidate = rawShellUrl?.trim() || `${base}/shell.html`;
  if (ENCODED_TRAVERSAL_RE.test(candidate.split(/[?#]/, 1)[0]!)) return null;
  let u: URL;
  try {
    u = new URL(candidate, origin);
  } catch {
    return null;
  }
  if (u.origin !== origin || u.username || u.password || u.hash) return null;
  if (stripBase(u.pathname, base) !== '/shell.html') return null;
  return `${origin}${base}/shell.html?v=${uiVersion}`;
}

/** Collects deduplicated, allowlisted assets sorted by priority tier (1 -> 2 -> 3). */
export function collectWarmAssets(
  manifest: WarmManifest,
  origin: string,
  basePath: string,
): ClassifiedWarmAsset[] {
  const byUrl = new Map<string, ClassifiedWarmAsset>();
  const add = (raw: string, source: WarmAssetSource): void => {
    const item = classifyWarmAssetUrl(raw, origin, basePath, source);
    if (!item) return;
    const prev = byUrl.get(item.url);
    if (!prev || item.tier < prev.tier) byUrl.set(item.url, item);
  };
  for (const u of manifest.uiAssets ?? []) add(u, 'ui');
  for (const entry of manifest.enabled) {
    const source: WarmAssetSource = entry.name === 'workbench' ? 'workbench' : 'plugin';
    for (const u of entry.assetUrls ?? []) add(u, source);
  }
  return [...byUrl.values()].sort((a, b) => a.tier - b.tier || a.url.localeCompare(b.url));
}

/** Validates HTTP status, response type, cacheability headers, MIME, and declared Content-Length. */
function validateWarmResponse(res: Response, expectHtml: boolean): string | null {
  if (res.redirected || res.type === 'opaqueredirect') return 'redirect';
  if (res.status !== 200) return `http_${res.status}`;
  if (res.type !== 'basic' && res.type !== 'default') return 'bad_response_type';
  if (res.headers.has('set-cookie')) return 'set_cookie';
  if (splitTokens(res.headers.get('cache-control')).includes('no-store')) return 'no_store';
  if (splitTokens(res.headers.get('pragma')).includes('no-cache')) return 'pragma_no_cache';
  const vary = splitTokens(res.headers.get('vary'));
  if (vary.includes('*') || vary.includes('cookie')) return 'bad_vary';
  const mime = mimeOf(res.headers.get('content-type'));
  if (expectHtml) {
    if (mime !== 'text/html') return 'bad_content_type';
  } else if (mime === 'text/html' || mime === 'application/xhtml+xml') {
    return 'sso_html';
  }
  const clRaw = res.headers.get('content-length')?.trim();
  if (clRaw && /^\d+$/.test(clRaw) && Number(clRaw) > MAX_WARM_ASSET_BYTES) return 'asset_too_large';
  return null;
}

/** Extracts `<meta name content>` pairs from `<head>` without invoking HTML DOM sinks. */
function parseShellHeadMeta(html: string): ReadonlyMap<string, string> | null {
  const headMatch = /<head(?:\s[^>]*)?>([\s\S]*?)<\/head\s*>/i.exec(html);
  if (!headMatch) return null;
  const cleaned = headMatch[1]!
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/<(script|style|noscript|template|title)(?:\s[^>]*)?>[\s\S]*?<\/\1\s*>/gi, '');
  const out = new Map<string, string>();
  const tagRe = /<meta\b((?:"[^"]*"|'[^']*'|[^'">])*)>/gi;
  const attrRe = /([A-Za-z_:][A-Za-z0-9_.:-]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))/g;
  for (let m = tagRe.exec(cleaned); m !== null; m = tagRe.exec(cleaned)) {
    let name: string | null = null;
    let content: string | null = null;
    attrRe.lastIndex = 0;
    for (let a = attrRe.exec(m[1]!); a !== null; a = attrRe.exec(m[1]!)) {
      const k = a[1]!.toLowerCase();
      const v = decodeHtmlAttr(a[2] ?? a[3] ?? a[4] ?? '');
      if (k === 'name') name = v.trim().toLowerCase();
      else if (k === 'content') content = v.trim();
    }
    if (!name || content === null) continue;
    if (name.startsWith('imp-') && out.has(name) && out.get(name) !== content) return null;
    out.set(name, content);
  }
  return out;
}

/** Verifies `/shell.html?v=<ver>` `<meta>` identity tags against the expected instance & manifest. */
function verifyShellHtml(
  html: string,
  expected: { readonly instanceId: string; readonly uiVersion: string; readonly assetManifestHash: string },
): string | null {
  const meta = parseShellHeadMeta(html);
  if (!meta) return 'sso_html';
  const inst = meta.get('imp-instance-id');
  const ver = meta.get('imp-ui-build-id');
  const hash = meta.get('imp-asset-manifest');
  if (inst === undefined && ver === undefined && hash === undefined) return 'sso_html';
  if (!expected.instanceId || inst !== expected.instanceId) return 'meta_mismatch';
  if (!expected.uiVersion || ver !== expected.uiVersion) return 'meta_mismatch';
  if (!expected.assetManifestHash || hash !== expected.assetManifestHash) return 'meta_mismatch';
  return null;
}

function defaultTransferSize(url: string, decodedBytes: number, startedAt: number): number {
  const perf = globalThis.performance;
  if (!perf || typeof perf.getEntriesByName !== 'function') return decodedBytes;
  try {
    const entries = perf.getEntriesByName(url, 'resource') as PerformanceResourceTiming[];
    for (let i = entries.length - 1; i >= 0; i--) {
      const e = entries[i]!;
      if (startedAt > 0 && typeof e.startTime === 'number' && e.startTime + 1 < startedAt) continue;
      if (typeof e.transferSize !== 'number' || !Number.isFinite(e.transferSize) || e.transferSize < 0) continue;
      if (e.transferSize === 0 && decodedBytes > 0 && !(e.decodedBodySize > 0 || e.encodedBodySize > 0)) {
        return decodedBytes;
      }
      return Math.trunc(e.transferSize);
    }
  } catch {
    /* ignore unavailable Resource Timing */
  }
  return decodedBytes;
}

const perfNow = (): number =>
  typeof globalThis.performance?.now === 'function' ? globalThis.performance.now() : 0;

const compactVersions = (versions: readonly (string | null | undefined)[]): string[] => {
  const out: string[] = [];
  for (const v of versions) {
    if (v && !out.includes(v)) out.push(v);
  }
  return out.slice(-2);
};

export function createIosShellWarmer<M extends WarmManifest = WarmManifest>(
  opts: IosShellWarmerOptions<M>,
): IosShellWarmer<M> {
  const { platform, origin, instanceId, liveUiVersion } = opts;
  const basePath = normBase(opts.basePath);
  const hotReload = opts.hotReload === true;
  const enabled = platform.capabilities.has(SHELL_WARM_CAPABILITY);
  const isNative = platform.kind !== 'web';
  const isOnline = opts.isOnline ?? (() => globalThis.navigator?.onLine !== false);
  const now = opts.now ?? Date.now;
  const setTimer = opts.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer = opts.clearTimer ?? ((h) => clearTimeout(h));
  const getTransferSize = opts.getTransferSize ?? defaultTransferSize;

  const state = signal<ShellWarmState>(Object.freeze({
    phase: !enabled || hotReload ? 'disabled' : 'idle',
    warmedUiVersion: null,
    ...(hotReload && enabled ? { reason: 'hot_reload' } : {}),
  }));

  let disposed = false;
  let paused = false;
  let activeAc: AbortController | null = null;
  let activeRun: Promise<WarmOutcome> | null = null;
  let activeRunId = 0;
  let warmTimer: TimerHandle | null = null;
  let pendingForceFetch = false;
  let lastCompletedAtMs: number | null = null;
  let failureCount = 0;
  let nextRetryAtMs = 0;
  let lastHintVersion: string | null = null;
  let knownWarmedVersion: string | null = null;
  let knownWarmedSchema: number | null = null;
  let policyLoaded = false;
  let invalidatedKey: string | null = null;
  let shellReady = false;
  let readyReported = false;
  let failedReported = false;
  let needsRewarmLocal = false;
  let needsRewarmReported = false;

  let queuedTimer: TimerHandle | null = null;
  let pendingQueued: number | null = null;
  let lastReportedQueued: number | null = null;

  const setState = (next: ShellWarmState): void => {
    if (!disposed) state.value = Object.freeze(next);
  };

  const clearWarmTimer = (): void => {
    if (warmTimer !== null) {
      clearTimer(warmTimer);
      warmTimer = null;
    }
    pendingForceFetch = false;
  };

  const clearQueuedTimer = (): void => {
    if (queuedTimer !== null) {
      clearTimer(queuedTimer);
      queuedTimer = null;
    }
  };

  const abortActive = (): void => {
    activeRunId += 1;
    const ac = activeAc;
    activeAc = null;
    ac?.abort();
  };

  const maybeInvalidateSchema = async (
    schemaVersion: number,
    warmedVer: string | null,
    warmedSchema: number | null,
  ): Promise<boolean> => {
    if (!enabled || disposed || warmedSchema === null || !Number.isSafeInteger(schemaVersion) || schemaVersion <= warmedSchema) {
      return false;
    }
    const key = `${warmedVer ?? ''}:${warmedSchema}:${schemaVersion}`;
    if (invalidatedKey === key) return true;
    invalidatedKey = key;
    knownWarmedVersion = null;
    knownWarmedSchema = null;
    try {
      await platform.offline.reportShellState({ status: 'invalidate', reason: 'schema_changed' });
    } catch {
      invalidatedKey = null;
      knownWarmedVersion = warmedVer;
      knownWarmedSchema = warmedSchema;
      return false;
    }
    return true;
  };

  const recordFailure = (reason: string, runId: number): WarmOutcome => {
    failureCount += 1;
    const backoffMs = Math.min(WARM_BACKOFF_MAX_MS, WARM_BACKOFF_BASE_MS * 2 ** Math.min(failureCount - 1, 10));
    nextRetryAtMs = now() + backoffMs;
    setState({
      phase: 'failed',
      warmedUiVersion: knownWarmedVersion,
      reason,
      nextRetryAtMs,
    });
    if (!disposed && !paused && runId === activeRunId && isOnline()) {
      clearWarmTimer();
      warmTimer = setTimer(() => {
        warmTimer = null;
        void runNow({ forceFetch: true });
      }, backoffMs);
    }
    return { status: 'failed', reason, backoffMs };
  };

  const runNow: IosShellWarmer<M>['runNow'] = async (runOpts = {}) => {
    if (!enabled) return { status: 'skipped', reason: 'unsupported' };
    if (hotReload) return { status: 'skipped', reason: 'hot_reload' };
    if (disposed) return { status: 'aborted', reason: 'disposed' };
    if (paused) return { status: 'aborted', reason: 'paused' };
    if (!isOnline()) return { status: 'skipped', reason: 'offline' };

    const manual = runOpts.manual === true;
    if (activeRun) {
      if (!manual && !runOpts.forceFetch) return activeRun;
      abortActive();
    }
    clearWarmTimer();

    const runId = ++activeRunId;
    const ac = new AbortController();
    activeAc = ac;
    const isStale = (): boolean => disposed || paused || ac.signal.aborted || runId !== activeRunId;

    const task = (async (): Promise<WarmOutcome> => {
      let policy: WarmPolicy;
      try {
        policy = await platform.offline.getWarmPolicy();
      } catch {
        if (isStale()) return { status: 'aborted', reason: disposed ? 'disposed' : 'paused' };
        return recordFailure('policy_error', runId);
      }
      if (isStale()) return { status: 'aborted', reason: 'cancelled' };

      policyLoaded = true;
      knownWarmedVersion = policy.warmedUiVersion;
      knownWarmedSchema = policy.warmedSchemaVersion;

      const schemaVersion = Math.max(1, Math.trunc(opts.getSchemaVersion() || 1));
      const invalidated = await maybeInvalidateSchema(schemaVersion, policy.warmedUiVersion, policy.warmedSchemaVersion);
      if (isStale()) return { status: 'aborted', reason: 'cancelled' };
      const priorWarmedVersion = invalidated ? null : policy.warmedUiVersion;

      if (policy.lowStorage) {
        setState({ phase: 'skipped', warmedUiVersion: priorWarmedVersion, reason: 'low_storage' });
        return { status: 'skipped', reason: 'low_storage' };
      }

      const isFresh = (ver: string | undefined): boolean =>
        !manual
        && !invalidated
        && !policy.needsRewarm
        && !needsRewarmLocal
        && Boolean(ver)
        && priorWarmedVersion === ver
        && policy.warmedAtMs !== null
        && now() - policy.warmedAtMs < WARM_RECHECK_INTERVAL_MS;

      const seed = runOpts.manifest ?? null;
      const hintVer = runOpts.hintUiVersion ?? seed?.uiVersion;
      if (!runOpts.forceFetch && isFresh(hintVer)) {
        setState({ phase: 'ready', warmedUiVersion: priorWarmedVersion, reason: 'fresh' });
        return { status: 'skipped', reason: 'fresh' };
      }

      if (policy.isConstrained && !manual) {
        setState({ phase: 'deferred', warmedUiVersion: priorWarmedVersion, reason: 'constrained' });
        return { status: 'deferred', reason: 'constrained' };
      }

      if (!manual) {
        const heapUsed = (opts.getHeapUsedBytes ?? readJsHeapUsedBytes)();
        const heapLimit = clampBudget(opts.maxHeapBytes, MAX_MOBILE_JS_HEAP_BYTES);
        if (heapUsed !== null && heapUsed > heapLimit) {
          notifyOfflineCacheMemoryWarning();
          setState({ phase: 'deferred', warmedUiVersion: priorWarmedVersion, reason: 'heap_pressure' });
          return { status: 'deferred', reason: 'heap_pressure' };
        }
      }

      let manifest: M | null = !runOpts.forceFetch && seed && seed.ok !== false && seed.uiAssets?.length ? seed : null;
      if (!manifest) {
        try {
          manifest = await opts.fetchManifest(ac.signal);
        } catch {
          if (isStale()) return { status: 'aborted', reason: 'cancelled' };
          return recordFailure('manifest_fetch_failed', runId);
        }
        if (isStale()) return { status: 'aborted', reason: 'cancelled' };
      }

      if (!manifest || manifest.ok === false || !manifest.uiAssets?.length) {
        return recordFailure('invalid_manifest', runId);
      }
      const uiVersion = manifest.uiVersion?.trim() ?? '';
      const assetManifestHash = manifest.assetManifestHash?.trim() ?? '';
      if (!VERSION_TOKEN_RE.test(uiVersion) || !VERSION_TOKEN_RE.test(assetManifestHash)) {
        return recordFailure('invalid_manifest', runId);
      }
      lastHintVersion = uiVersion;
      if (isFresh(uiVersion)) {
        setState({ phase: 'ready', warmedUiVersion: priorWarmedVersion, reason: 'fresh' });
        return { status: 'skipped', reason: 'fresh' };
      }

      const shellUrl = resolveWarmShellUrl(manifest.shellUrl, origin, basePath, uiVersion);
      if (!shellUrl) return recordFailure('invalid_shell_url', runId);

      const assets = collectWarmAssets(manifest, origin, basePath);
      const required = assets.filter((a) => a.required);
      const optional = assets.filter((a) => !a.required);
      if (required.length === 0) return recordFailure('empty_manifest', runId);
      if (required.length > MAX_WARM_ASSETS) return recordFailure('too_many_assets', runId);

      const concurrency = policy.isExpensive ? WARM_EXPENSIVE_CONCURRENCY : WARM_CONCURRENCY;
      const transferLimit = policy.isExpensive && !manual ? MAX_WARM_EXPENSIVE_TRANSFER_BYTES : MAX_WARM_TRANSFER_BYTES;

      setState({ phase: 'warming', warmedUiVersion: priorWarmedVersion });

      let assetCount = 0;
      let decodedBytes = 0;
      let transferredBytes = 0;
      let skippedOptional = 0;
      let firstFailure: string | null = null;

      const failRequired = (reason: string): void => {
        if (!firstFailure) {
          firstFailure = reason;
          ac.abort();
        }
      };

      const runPool = async (items: readonly ClassifiedWarmAsset[], isReq: boolean): Promise<void> => {
        if (!items.length) return;
        let idx = 0;
        let optInFlight = 0;
        let optBudgetFull = false;
        const worker = async (): Promise<void> => {
          while (!firstFailure && !isStale() && idx < items.length) {
            const item = items[idx++]!;
            if (!isReq) {
              if (
                optBudgetFull
                || assetCount + optInFlight >= MAX_WARM_ASSETS
                || decodedBytes + OPTIONAL_SHELL_RESERVE_BYTES >= MAX_WARM_DECODED_BYTES
                || transferredBytes + OPTIONAL_SHELL_RESERVE_BYTES >= transferLimit
              ) {
                optBudgetFull = true;
                skippedOptional += 1;
                continue;
              }
              optInFlight += 1;
            }
            try {
            const startedAt = perfNow();
            let res: Response;
            try {
              res = await opts.fetch(item.url, {
                mode: 'cors',
                credentials: 'same-origin',
                cache: 'default',
                redirect: 'error',
                signal: ac.signal,
              });
            } catch {
              if (isStale()) return;
              if (isReq) { failRequired('asset_fetch_failed'); return; }
              skippedOptional += 1;
              continue;
            }
            if (isStale()) { cancelBody(res); return; }
            const hdrErr = validateWarmResponse(res, false);
            if (hdrErr) {
              cancelBody(res);
              if (isReq) { failRequired(hdrErr); return; }
              skippedOptional += 1;
              continue;
            }
            if (!isReq) {
              const clRaw = res.headers.get('content-length')?.trim();
              const cl = clRaw && /^\d+$/.test(clRaw) ? Number(clRaw) : 0;
              if (
                assetCount >= MAX_WARM_ASSETS
                || decodedBytes + cl + OPTIONAL_SHELL_RESERVE_BYTES > MAX_WARM_DECODED_BYTES
                || transferredBytes + cl + OPTIONAL_SHELL_RESERVE_BYTES > transferLimit
              ) {
                cancelBody(res);
                optBudgetFull = true;
                skippedOptional += 1;
                continue;
              }
            }
            let buf: ArrayBuffer;
            try {
              buf = await res.arrayBuffer();
            } catch {
              if (isStale()) return;
              if (isReq) { failRequired('asset_read_failed'); return; }
              skippedOptional += 1;
              continue;
            }
            if (isStale()) return;
            const size = buf.byteLength;
            if (size > MAX_WARM_ASSET_BYTES) {
              if (isReq) { failRequired('asset_too_large'); return; }
              skippedOptional += 1;
              continue;
            }
            const xfer = Math.max(0, Math.trunc(getTransferSize(item.url, size, startedAt)));
            if (isReq) {
              if (decodedBytes + size > MAX_WARM_DECODED_BYTES) { failRequired('decoded_budget_exceeded'); return; }
              if (transferredBytes + xfer > transferLimit) { failRequired('transfer_budget_exceeded'); return; }
              assetCount += 1;
              decodedBytes += size;
              transferredBytes += xfer;
            } else {
              if (
                assetCount >= MAX_WARM_ASSETS
                || decodedBytes + size + OPTIONAL_SHELL_RESERVE_BYTES > MAX_WARM_DECODED_BYTES
                || transferredBytes + xfer + OPTIONAL_SHELL_RESERVE_BYTES > transferLimit
              ) {
                optBudgetFull = true;
                skippedOptional += 1;
                continue;
              }
              assetCount += 1;
              decodedBytes += size;
              transferredBytes += xfer;
            }
            } finally {
              if (!isReq) optInFlight -= 1;
            }
          }
        };
        const count = Math.min(concurrency, items.length);
        await Promise.all(Array.from({ length: count }, () => worker()));
      };

      await runPool(required, true);
      if (firstFailure) {
        if (disposed || paused || runId !== activeRunId) return { status: 'aborted', reason: 'cancelled' };
        return recordFailure(firstFailure, runId);
      }
      if (isStale()) return { status: 'aborted', reason: 'cancelled' };

      await runPool(optional, false);
      if (isStale()) return { status: 'aborted', reason: 'cancelled' };

      // Step 3: fetch version-keyed shell HTML last (never overwriting /shell.html?v=<v1>, zero custom headers).
      const shellStartedAt = perfNow();
      let shellRes: Response;
      try {
        shellRes = await opts.fetch(shellUrl, {
          mode: 'same-origin',
          credentials: 'same-origin',
          cache: 'reload',
          redirect: 'error',
          signal: ac.signal,
        });
      } catch {
        if (isStale()) return { status: 'aborted', reason: 'cancelled' };
        return recordFailure('shell_fetch_failed', runId);
      }
      if (isStale()) { cancelBody(shellRes); return { status: 'aborted', reason: 'cancelled' }; }
      const shellHdrErr = validateWarmResponse(shellRes, true);
      if (shellHdrErr) {
        cancelBody(shellRes);
        return recordFailure(shellHdrErr, runId);
      }
      let shellBuf: ArrayBuffer;
      try {
        shellBuf = await shellRes.arrayBuffer();
      } catch {
        if (isStale()) return { status: 'aborted', reason: 'cancelled' };
        return recordFailure('shell_read_failed', runId);
      }
      if (isStale()) return { status: 'aborted', reason: 'cancelled' };
      const shellSize = shellBuf.byteLength;
      if (shellSize > MAX_WARM_ASSET_BYTES) return recordFailure('asset_too_large', runId);
      const shellXfer = Math.max(0, Math.trunc(getTransferSize(shellUrl, shellSize, shellStartedAt)));
      if (decodedBytes + shellSize > MAX_WARM_DECODED_BYTES) return recordFailure('decoded_budget_exceeded', runId);
      if (transferredBytes + shellXfer > transferLimit) return recordFailure('transfer_budget_exceeded', runId);
      decodedBytes += shellSize;
      transferredBytes += shellXfer;

      const metaErr = verifyShellHtml(UTF8_DEC.decode(shellBuf), { instanceId, uiVersion, assetManifestHash });
      if (metaErr) return recordFailure(metaErr, runId);

      // Step 4: pin snap:mvp_plugins:<uiVersion> + session while keeping prior warmed v1 pinned.
      const activeSchema = Math.max(1, Math.trunc(opts.getSchemaVersion() || 1));
      let persisted = false;
      try {
        persisted = await opts.persistManifest(manifest, {
          priorWarmedVersion,
          liveVersion: liveUiVersion,
          schemaVersion: activeSchema,
        });
      } catch {
        persisted = false;
      }
      if (isStale()) {
        if (persisted && !disposed && opts.pruneManifests) {
          await Promise.resolve(opts.pruneManifests(compactVersions([liveUiVersion, priorWarmedVersion]))).catch(() => {});
        }
        return { status: 'aborted', reason: 'cancelled' };
      }
      if (!persisted) return recordFailure('persist_failed', runId);

      // Step 5: atomically advance native Tier 2 offline_shell LAST, then prune old manifests (<= 2).
      try {
        await platform.offline.reportWarm({
          uiVersion,
          assetManifestHash,
          schemaVersion: activeSchema,
          assetCount,
          decodedBytes,
        });
      } catch {
        if (!disposed && opts.pruneManifests) {
          await Promise.resolve(opts.pruneManifests(compactVersions([liveUiVersion, priorWarmedVersion]))).catch(() => {});
        }
        if (isStale()) return { status: 'aborted', reason: 'cancelled' };
        return recordFailure('report_warm_failed', runId);
      }

      if (!disposed && opts.pruneManifests) {
        await Promise.resolve(opts.pruneManifests(compactVersions([liveUiVersion, uiVersion]))).catch(() => {});
      }

      lastCompletedAtMs = now();
      failureCount = 0;
      nextRetryAtMs = 0;
      knownWarmedVersion = uiVersion;
      knownWarmedSchema = activeSchema;
      invalidatedKey = null;
      needsRewarmLocal = false;
      needsRewarmReported = false;
      setState({
        phase: 'ready',
        warmedUiVersion: uiVersion,
        assetCount,
        decodedBytes,
        ...(skippedOptional > 0 ? { skippedOptional } : {}),
      });
      if (uiVersion !== liveUiVersion && !disposed) {
        try { opts.onUpdateReady?.(uiVersion); } catch { /* ignore */ }
      }
      return { status: 'warmed', uiVersion, assetCount, decodedBytes, skippedOptional };
    })().finally(() => {
      if (activeAc === ac) activeAc = null;
      if (activeRun === task) activeRun = null;
    });

    activeRun = task;
    return task;
  };

  const schedule: IosShellWarmer<M>['schedule'] = (sOpts = {}) => {
    if (!enabled || hotReload || disposed || paused) return;
    const reason = sOpts.reason ?? 'idle';
    const manual = reason === 'manual';
    const t = now();
    let delay = manual ? 0 : reason === 'version_change' ? WARM_DEBOUNCE_MS : WARM_IDLE_DELAY_MS;
    if (reason === 'version_change') {
      abortActive();
      const hint = sOpts.hintUiVersion ?? sOpts.manifest?.uiVersion ?? null;
      if (hint && hint !== lastHintVersion) {
        failureCount = 0;
        nextRetryAtMs = 0;
      }
      if (hint) lastHintVersion = hint;
    } else if (manual) {
      abortActive();
      failureCount = 0;
      nextRetryAtMs = 0;
    }
    if (!manual) {
      if (lastCompletedAtMs !== null) {
        delay = Math.max(delay, lastCompletedAtMs + WARM_COOLDOWN_MS - t);
      }
      if (nextRetryAtMs > t) {
        delay = Math.max(delay, nextRetryAtMs - t);
      }
    }
    // Preserve a queued resume/version_change forceFetch if a delayed boot-idle schedule lands after it.
    const forceFetch = sOpts.forceFetch === true || (reason === 'idle' && warmTimer !== null && pendingForceFetch);
    clearWarmTimer();
    pendingForceFetch = forceFetch;
    warmTimer = setTimer(() => {
      warmTimer = null;
      pendingForceFetch = false;
      void runNow({
        ...(sOpts.manifest !== undefined ? { manifest: sOpts.manifest } : {}),
        ...(forceFetch ? { forceFetch: true } : sOpts.forceFetch !== undefined ? { forceFetch: sOpts.forceFetch } : {}),
        ...(sOpts.hintUiVersion !== undefined ? { hintUiVersion: sOpts.hintUiVersion } : {}),
        manual,
      });
    }, Math.max(0, delay));
  };

  const cancel = (): void => {
    clearWarmTimer();
    abortActive();
    if (state.peek().phase === 'warming') {
      setState({ phase: 'idle', warmedUiVersion: knownWarmedVersion });
    }
  };

  const pause = (): void => {
    paused = true;
    cancel();
  };

  const resume = (): void => {
    if (!disposed) paused = false;
  };

  const reportReady = async (uiVersion: string): Promise<void> => {
    shellReady = true;
    if (!enabled || disposed || readyReported || failedReported) return;
    if (!VERSION_TOKEN_RE.test(uiVersion)) return;
    readyReported = true;
    try {
      await platform.offline.reportShellState({ status: 'ready', uiVersion });
    } catch {
      readyReported = false;
    }
  };

  const reportFailed = async (reason: ShellStateReason, uiVersion?: string): Promise<void> => {
    if (!enabled || disposed || shellReady || failedReported) return;
    failedReported = true;
    const validVer = uiVersion && VERSION_TOKEN_RE.test(uiVersion) ? uiVersion : undefined;
    try {
      await platform.offline.reportShellState({
        status: 'failed',
        reason,
        ...(validVer ? { uiVersion: validVer } : {}),
      });
    } catch {
      failedReported = false;
    }
  };

  const reportNeedsRewarm = async (reason: ShellStateReason = 'missing_asset'): Promise<void> => {
    if (!enabled || disposed || !shellReady || needsRewarmReported) return;
    needsRewarmLocal = true;
    needsRewarmReported = true;
    try {
      await platform.offline.reportShellState({ status: 'needs_rewarm', reason });
    } catch {
      needsRewarmReported = false;
    }
  };

  const reportSchemaVersion = async (schemaVersion: number): Promise<boolean> => {
    if (!enabled || disposed || !isOnline() || !Number.isSafeInteger(schemaVersion) || schemaVersion < 1) {
      return false;
    }
    if (!policyLoaded) {
      try {
        const policy = await platform.offline.getWarmPolicy();
        if (disposed) return false;
        policyLoaded = true;
        knownWarmedVersion = policy.warmedUiVersion;
        knownWarmedSchema = policy.warmedSchemaVersion;
      } catch {
        return false;
      }
    }
    return maybeInvalidateSchema(schemaVersion, knownWarmedVersion, knownWarmedSchema);
  };

  const flushQueued = (): void => {
    clearQueuedTimer();
    if (!isNative || disposed || pendingQueued === null) return;
    const next = pendingQueued;
    pendingQueued = null;
    if (next === lastReportedQueued) return;
    lastReportedQueued = next;
    try { platform.offline.reportQueuedCount(next); } catch { /* ignore */ }
  };

  const reportQueuedCount = (count: number, immediate = false): void => {
    if (!isNative || disposed || typeof count !== 'number' || !Number.isFinite(count)) return;
    const clamped = Math.min(MAX_QUEUED_OUTBOX_COUNT, Math.max(0, Math.trunc(count)));
    pendingQueued = clamped;
    if (immediate) {
      flushQueued();
      return;
    }
    if (clamped === lastReportedQueued) {
      clearQueuedTimer();
      pendingQueued = null;
      return;
    }
    if (queuedTimer === null) {
      queuedTimer = setTimer(flushQueued, QUEUED_COUNT_DEBOUNCE_MS);
    }
  };

  const resetAfterClear = (): void => {
    cancel();
    knownWarmedVersion = null;
    knownWarmedSchema = null;
    lastCompletedAtMs = null;
    failureCount = 0;
    nextRetryAtMs = 0;
    needsRewarmLocal = false;
    needsRewarmReported = false;
    setState({ phase: !enabled || hotReload ? 'disabled' : 'idle', warmedUiVersion: null });
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    clearWarmTimer();
    clearQueuedTimer();
    abortActive();
    opts.signal?.removeEventListener('abort', dispose);
  };

  if (opts.signal?.aborted) dispose();
  else opts.signal?.addEventListener('abort', dispose, { once: true });

  return Object.freeze({
    enabled,
    state,
    schedule,
    runNow,
    cancel,
    pause,
    resume,
    reportReady,
    reportFailed,
    reportNeedsRewarm,
    reportSchemaVersion,
    reportQueuedCount,
    resetAfterClear,
    dispose,
  });
}

/** Deduplicates concurrent `platform.auth.refreshSession()` calls while preserving rejections. */
export function createSingleFlightRefresh(fn: () => Promise<boolean>): () => Promise<boolean> {
  let inflight: Promise<boolean> | null = null;
  return () => {
    if (inflight) return inflight;
    const p = Promise.resolve()
      .then(() => fn())
      .finally(() => {
        if (inflight === p) inflight = null;
      });
    inflight = p;
    return p;
  };
}

/** Applies `SafeInsets` to `--imp-inset-{top,right,bottom,left,kb}` only when a value changed. */
function applySafeInsets(
  style: { getPropertyValue(k: string): string; setProperty(k: string, v: string): void } | null | undefined,
  insets: SafeInsets,
): boolean {
  if (!style) return false;
  const pairs: ReadonlyArray<readonly [string, number]> = [
    ['--imp-inset-top', insets.top],
    ['--imp-inset-right', insets.right],
    ['--imp-inset-bottom', insets.bottom],
    ['--imp-inset-left', insets.left],
    ['--imp-inset-kb', insets.keyboard],
  ];
  let changed = false;
  for (const [prop, raw] of pairs) {
    const px = `${Number.isFinite(raw) && raw > 0 ? raw : 0}px`;
    if (style.getPropertyValue(prop).trim() !== px) {
      style.setProperty(prop, px);
      changed = true;
    }
  }
  return changed;
}

export interface DeepLinkPatch {
  readonly view: string;
  readonly tab?: string;
  readonly channel?: string;
  readonly thread?: string;
}

/** Validates a native deep-link route into a domain-free Workbench param patch (alias/fallback resolved by page registry). */
function resolveDeepLinkPatch(route: DeepLinkRoute): DeepLinkPatch | null {
  if (!route || typeof route.view !== 'string') return null;
  const view = route.view.trim().toLowerCase();
  if (!PAGE_ID_RE.test(view)) return null;
  let channel: string | undefined;
  if (route.channel !== undefined) {
    if (typeof route.channel !== 'string') return null;
    const ch = route.channel.trim();
    if (ch) {
      if (!ROUTE_TOKEN_RE.test(ch)) return null;
      channel = ch.toLowerCase() === 'main' ? '' : ch;
    }
  }
  let thread: string | undefined;
  if (route.thread !== undefined) {
    if (typeof route.thread !== 'string') return null;
    const th = route.thread.trim();
    if (th) {
      if (!ROUTE_TOKEN_RE.test(th)) return null;
      thread = th;
    }
  }
  return Object.freeze({
    view,
    ...(channel !== undefined ? { channel } : {}),
    ...(thread !== undefined ? { thread } : {}),
  });
}

export type ExternalLinkDecision =
  | { readonly action: 'allow' }
  | { readonly action: 'open'; readonly url: string }
  | { readonly action: 'block' };

/** Decides whether an anchor click inside native Zone B stays in-place, opens externally, or is blocked. */
export function classifyNativeLinkClick(
  href: string,
  target: string,
  hasDownload: boolean,
  origin: string,
  basePath: string,
): ExternalLinkDecision {
  const raw = href.trim();
  if (!raw || raw.startsWith('#') || hasDownload || !origin) return { action: 'allow' };
  const base = normBase(basePath);
  let u: URL;
  try {
    u = new URL(raw, `${origin}${base}/`);
  } catch {
    return { action: 'block' };
  }
  if (u.protocol !== 'http:' && u.protocol !== 'https:') return { action: 'block' };
  const inScope = u.origin === origin && stripBase(u.pathname, base) !== null;
  if (inScope && target.trim().toLowerCase() !== '_blank') return { action: 'allow' };
  const safe = validateExternalUrl(/^[a-z][a-z0-9+.-]*:/i.test(raw) ? raw : u.href);
  return safe ? { action: 'open', url: safe } : { action: 'block' };
}

function clampBudget(raw: number | undefined, ceiling: number): number {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return ceiling;
  return Math.min(ceiling, Math.max(0, Math.trunc(raw)));
}

function normalizeMimeType(raw: string | undefined): string {
  if (typeof raw !== 'string') return '';
  const semi = raw.indexOf(';');
  return (semi >= 0 ? raw.slice(0, semi) : raw).trim().toLowerCase();
}

/** Minimal `:root` element surface for toggling adaptive blur and constraint attributes. */
export interface RootAttributeTarget {
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
}

function setRootAttr(root: RootAttributeTarget, name: string, value: string | null): void {
  if (value !== null) {
    if (root.getAttribute(name) !== value) root.setAttribute(name, value);
  } else if (root.getAttribute(name) !== null) {
    root.removeAttribute(name);
  }
}

function defaultRootElement(): RootAttributeTarget | null {
  return typeof globalThis.document !== 'undefined' ? (globalThis.document?.documentElement ?? null) : null;
}

function defaultGlobalScope(): Record<symbol, unknown> {
  return globalThis as unknown as Record<symbol, unknown>;
}

/** Frozen boolean snapshot of native Low Data Mode and Low Power Mode state. */
export interface ResolvedHostConstraints {
  readonly lowData: boolean;
  readonly lowPower: boolean;
}

const NO_HOST_CONSTRAINTS: ResolvedHostConstraints = Object.freeze({ lowData: false, lowPower: false });

/** Observable source of native host constraint snapshots (e.g. `platform.constraints`). */
export interface NativeHostConstraintsSource {
  get(): HostConstraintHint | null | undefined;
  onChange(fn: (hint: HostConstraintHint) => void): () => void;
}

/** Minimal prefetch scheduler surface accepting host constraint hints and optional cancel. */
export type PrefetchConstraintTarget =
  Pick<PrefetchScheduler, 'setHostConstraintHint'> & Partial<Pick<PrefetchScheduler, 'cancel'>>;

/** Minimal prefetch scheduler surface used for touch intent promotion and cancellation. */
export type PrefetchTouchTarget = Pick<PrefetchScheduler, 'intent' | 'cancel'>;

/** Strictly normalizes a native host constraint payload (rejects truthy non-booleans). */
export function normalizeHostConstraints(raw: unknown): ResolvedHostConstraints {
  if (!raw || typeof raw !== 'object') return NO_HOST_CONSTRAINTS;
  const rec = raw as { readonly lowData?: unknown; readonly lowPower?: unknown };
  const lowData = rec.lowData === true;
  const lowPower = rec.lowPower === true;
  if (!lowData && !lowPower) return NO_HOST_CONSTRAINTS;
  return Object.freeze({ lowData, lowPower });
}

function asPrefetchConstraintTarget(cand: unknown): PrefetchConstraintTarget | null {
  if (cand && typeof cand === 'object' && typeof (cand as { setHostConstraintHint?: unknown }).setHostConstraintHint === 'function') {
    return cand as PrefetchConstraintTarget;
  }
  return null;
}

function asPrefetchTouchTarget(cand: unknown): PrefetchTouchTarget | null {
  if (
    cand
    && typeof cand === 'object'
    && typeof (cand as { intent?: unknown }).intent === 'function'
    && typeof (cand as { cancel?: unknown }).cancel === 'function'
  ) {
    return cand as PrefetchTouchTarget;
  }
  return null;
}

/** Reads the latest frozen native `{ lowData, lowPower }` hint cached on `Symbol.for('imp.prefetch.hint.v1')`. */
export function getHostConstraintHint(scope: Record<symbol, unknown> = defaultGlobalScope()): ResolvedHostConstraints {
  return normalizeHostConstraints(scope[PREFETCH_HINT_SYMBOL]);
}

/** Flags controlling `:root` adaptive backdrop-filter reduction attributes. */
export interface AdaptiveBlurState {
  readonly lowPower?: boolean;
  readonly lowData?: boolean;
  readonly softwareCompositor?: boolean;
  readonly reducedTransparency?: boolean;
}

/** Applies adaptive-blur and host-constraint `data-*` attributes to `:root` (omitted keys stay untouched). */
export function applyAdaptiveBlurAttrs(
  root: RootAttributeTarget | null | undefined,
  state: AdaptiveBlurState,
): void {
  if (!root) return;
  if (state.lowPower !== undefined) setRootAttr(root, 'data-low-power', state.lowPower ? 'true' : null);
  if (state.lowData !== undefined) setRootAttr(root, 'data-low-data', state.lowData ? 'true' : null);
  if (state.softwareCompositor !== undefined) {
    setRootAttr(root, 'data-compositor', state.softwareCompositor ? 'software' : null);
  }
  if (state.reducedTransparency !== undefined) {
    setRootAttr(root, 'data-reduced-transparency', state.reducedTransparency ? 'true' : null);
  }
}

/** Returns `true` when a GPU renderer string identifies a known software rasterizer. */
export function isSoftwareCompositorRenderer(renderer: string | null | undefined): boolean {
  return typeof renderer === 'string' && renderer.length > 0 && SOFTWARE_RENDERER_RE.test(renderer);
}

/** Minimal `MediaQueryList` surface for observing `(update: slow)` without a full DOM. */
export interface MediaQueryListLike {
  readonly matches: boolean;
  addEventListener?(type: 'change', listener: () => void): void;
  removeEventListener?(type: 'change', listener: () => void): void;
}

/**
 * Detects software-composited / slow-update rendering without eagerly creating a WebGL context
 * (avoids burning mobile GPU/Jetsam memory during `WKWebView` boot).
 */
export function detectSoftwareCompositor(opts: {
  readonly softwareCompositor?: boolean;
  readonly renderer?: string | null;
  readonly probeRenderer?: () => string | null | undefined;
  readonly matchMedia?: ((query: string) => MediaQueryListLike) | null;
} = {}): boolean {
  if (typeof opts.softwareCompositor === 'boolean') return opts.softwareCompositor;
  const mm = opts.matchMedia === undefined
    ? (typeof globalThis.matchMedia === 'function' ? globalThis.matchMedia.bind(globalThis) : null)
    : opts.matchMedia;
  if (mm) {
    try {
      if (mm('(update: slow)').matches === true) return true;
    } catch { /* ignore unsupported media query */ }
  }
  const renderer = opts.renderer !== undefined ? opts.renderer : opts.probeRenderer?.();
  return isSoftwareCompositorRenderer(renderer);
}

/**
 * Caches a frozen `{ lowData, lowPower }` hint on `Symbol.for('imp.prefetch.hint.v1')`,
 * updates `:root` attributes, and pushes it to `opts.prefetch` and `Symbol.for('imp.prefetch.v1')`.
 */
export function publishHostConstraintHint(
  hint: HostConstraintHint | null | undefined,
  opts: {
    readonly rootElement?: RootAttributeTarget | null;
    readonly prefetch?: PrefetchConstraintTarget | null;
    readonly globalScope?: Record<symbol, unknown> | null;
  } = {},
): ResolvedHostConstraints {
  const frozen = normalizeHostConstraints(hint);
  const root = opts.rootElement === undefined ? defaultRootElement() : opts.rootElement;
  applyAdaptiveBlurAttrs(root, { lowData: frozen.lowData, lowPower: frozen.lowPower });
  const scope = opts.globalScope === undefined ? defaultGlobalScope() : opts.globalScope;
  if (scope) {
    try { scope[PREFETCH_HINT_SYMBOL] = frozen; } catch { /* read-only scope */ }
  }
  const explicit = opts.prefetch ?? null;
  const shared = scope ? asPrefetchConstraintTarget(scope[PREFETCH_SCHEDULER_SYMBOL]) : null;
  if (explicit) {
    try { explicit.setHostConstraintHint(frozen); } catch { /* ignore */ }
  }
  if (shared && shared !== explicit) {
    try { shared.setHostConstraintHint(frozen); } catch { /* ignore */ }
  }
  return frozen;
}

function installPrefetchRegistrationHook(
  scope: Record<symbol, unknown>,
  onRegister: (target: PrefetchConstraintTarget) => void,
): { ensure(): void; dispose(): void } {
  let installedGet: (() => unknown) | null = null;
  let restoreDesc: PropertyDescriptor | undefined;
  let hadOwn = false;
  let current: unknown;
  let active = true;

  const ensure = (): void => {
    if (!active) return;
    const desc = Object.getOwnPropertyDescriptor(scope, PREFETCH_SCHEDULER_SYMBOL);
    if (desc && installedGet && desc.get === installedGet) return;
    if (desc && !desc.configurable) return;
    hadOwn = Boolean(desc);
    restoreDesc = desc;
    const prevGet = desc?.get;
    const prevSet = desc?.set;
    current = desc ? (prevGet ? prevGet.call(scope) : desc.value) : undefined;
    const get = (): unknown => (prevGet ? prevGet.call(scope) : current);
    const set = (next: unknown): void => {
      if (prevSet) prevSet.call(scope, next);
      else current = next;
      const target = asPrefetchConstraintTarget(next);
      if (active && target) onRegister(target);
    };
    try {
      Object.defineProperty(scope, PREFETCH_SCHEDULER_SYMBOL, {
        get,
        set,
        configurable: true,
        enumerable: desc?.enumerable ?? true,
      });
      installedGet = get;
    } catch {
      installedGet = null;
    }
  };

  const dispose = (): void => {
    if (!active) return;
    active = false;
    if (!installedGet) return;
    const desc = Object.getOwnPropertyDescriptor(scope, PREFETCH_SCHEDULER_SYMBOL);
    if (!desc || desc.get !== installedGet) {
      installedGet = null;
      return;
    }
    try {
      if (restoreDesc && (restoreDesc.get || restoreDesc.set)) {
        Object.defineProperty(scope, PREFETCH_SCHEDULER_SYMBOL, restoreDesc);
      } else if (current !== undefined || hadOwn) {
        Object.defineProperty(scope, PREFETCH_SCHEDULER_SYMBOL, {
          value: current,
          writable: restoreDesc?.writable ?? true,
          enumerable: restoreDesc?.enumerable ?? true,
          configurable: true,
        });
      } else {
        delete scope[PREFETCH_SCHEDULER_SYMBOL];
      }
    } catch { /* ignore */ }
    installedGet = null;
  };

  ensure();
  return { ensure, dispose };
}

/** Configuration options for `attachHostConstraintBridge`. */
export interface HostConstraintBridgeOptions {
  readonly source?: NativeHostConstraintsSource | null;
  readonly initial?: HostConstraintHint;
  readonly rootElement?: RootAttributeTarget | null;
  readonly prefetch?: PrefetchConstraintTarget | null;
  readonly globalScope?: Record<symbol, unknown> | null;
  readonly onChange?: (hint: ResolvedHostConstraints) => void;
  readonly signal?: AbortSignal;
}

/** Handle returned by `attachHostConstraintBridge` to read, re-sync, or dispose. */
export interface HostConstraintBridge {
  get(): ResolvedHostConstraints;
  sync(): ResolvedHostConstraints;
  dispose(): void;
}

/**
 * Bridges live native `platform.constraints` (`lowData`, `lowPower`) into `:root` attributes,
 * `Symbol.for('imp.prefetch.hint.v1')`, and any current or subsequently registered
 * `@imp/core/prefetch` scheduler on `Symbol.for('imp.prefetch.v1')`.
 */
export function attachHostConstraintBridge(opts: HostConstraintBridgeOptions = {}): HostConstraintBridge {
  const scope = opts.globalScope === undefined ? defaultGlobalScope() : opts.globalScope;
  const root = opts.rootElement === undefined ? defaultRootElement() : opts.rootElement;
  const source = opts.source ?? null;
  const readSource = (): ResolvedHostConstraints => {
    if (source) {
      try { return normalizeHostConstraints(source.get()); } catch { return NO_HOST_CONSTRAINTS; }
    }
    if (opts.initial !== undefined) return normalizeHostConstraints(opts.initial);
    return scope ? getHostConstraintHint(scope) : NO_HOST_CONSTRAINTS;
  };
  let current = readSource();
  if (opts.signal?.aborted) {
    return Object.freeze({ get: () => current, sync: () => current, dispose: () => {} });
  }
  let disposed = false;
  let lastKey = '';
  const hook = scope
    ? installPrefetchRegistrationHook(scope, (target) => {
        if (disposed) return;
        try { target.setHostConstraintHint(current); } catch { /* ignore */ }
      })
    : null;

  const apply = (raw: HostConstraintHint | null | undefined, notify: boolean): ResolvedHostConstraints => {
    if (disposed) return current;
    hook?.ensure();
    current = publishHostConstraintHint(raw, {
      rootElement: root,
      prefetch: opts.prefetch ?? null,
      globalScope: scope,
    });
    const key = `${current.lowData ? 1 : 0},${current.lowPower ? 1 : 0}`;
    const changed = lastKey !== '' ? key !== lastKey : (current.lowData || current.lowPower);
    lastKey = key;
    if (notify && changed) opts.onChange?.(current);
    return current;
  };

  apply(current, true);
  const unsub = source ? source.onChange((next) => { apply(next, true); }) : null;
  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    try { unsub?.(); } catch { /* ignore */ }
    hook?.dispose();
    opts.signal?.removeEventListener('abort', dispose);
  };
  opts.signal?.addEventListener('abort', dispose, { once: true });
  return Object.freeze({
    get: () => current,
    sync: () => apply(source ? readSource() : current, true),
    dispose,
  });
}

/** Minimal touch point coordinates used for Euclidean scroll-slop checks. */
export interface TouchPointLike {
  readonly identifier: number;
  readonly clientX: number;
  readonly clientY: number;
}

/** Minimal touch event shape accepted by `attachTouchPrefetchIntent`. */
export interface TouchEventLike {
  readonly target?: EventTarget | null;
  readonly touches?: ArrayLike<TouchPointLike>;
  readonly changedTouches?: ArrayLike<TouchPointLike>;
}

/** Touch lifecycle event names observed passively by `attachTouchPrefetchIntent`. */
export type TouchEventName = 'touchstart' | 'touchmove' | 'touchend' | 'touchcancel';

/** Minimal event target supporting passive touch listener registration. */
export interface TouchEventTargetLike {
  addEventListener(
    type: TouchEventName,
    listener: (event: TouchEventLike) => void,
    options?: { readonly passive?: boolean },
  ): void;
  removeEventListener(
    type: TouchEventName,
    listener: (event: TouchEventLike) => void,
    options?: { readonly passive?: boolean },
  ): void;
}

/** Prefetch key, loader, and optional intent options resolved for a `touchstart`. */
export interface TouchPrefetchCandidate {
  readonly key: string;
  readonly loader: PrefetchLoader;
  readonly opts?: Omit<IntentOptions, 'source'> | undefined;
}

/** Reason a touch-promoted speculative prefetch was canceled. */
export type TouchPrefetchCancelReason = 'slop' | 'touchcancel' | 'multitouch' | 'superseded' | 'dispose';

/** Configuration options for `attachTouchPrefetchIntent`. */
export interface TouchPrefetchIntentOptions {
  readonly target: TouchEventTargetLike;
  readonly scheduler?: PrefetchTouchTarget | null;
  readonly getScheduler?: () => PrefetchTouchTarget | null | undefined;
  readonly resolve?: (event: TouchEventLike) => TouchPrefetchCandidate | null | undefined;
  /** Euclidean scroll-slop threshold in CSS px (strictly `>`; defaults to `TOUCH_PREFETCH_SLOP_PX = 8`). */
  readonly slopPx?: number;
  /**
   * When `true` and `resolve` did not promote a specific key, cancels all unconsumed speculative
   * prefetches once when a touch crosses `slopPx`, hits `touchcancel`, or becomes multi-touch.
   */
  readonly cancelAllOnSlop?: boolean;
  readonly onCancel?: (info: {
    readonly key: string | null;
    readonly reason: TouchPrefetchCancelReason;
    readonly distancePx: number;
  }) => void;
  readonly setTimer?: (fn: () => void, ms: number) => TimerHandle;
  readonly clearTimer?: (handle: TimerHandle) => void;
  readonly signal?: AbortSignal;
}

/** Handle returned by `attachTouchPrefetchIntent` to inspect or dispose listeners. */
export interface TouchPrefetchIntentHandle {
  readonly activeKey: string | null;
  dispose(): void;
}

function findTouchById(list: ArrayLike<TouchPointLike> | undefined, id: number): TouchPointLike | null {
  if (!list) return null;
  for (let i = 0; i < list.length; i += 1) {
    const pt = list[i];
    if (pt && pt.identifier === id) return pt;
  }
  return null;
}

function defaultTouchTarget(): TouchEventTargetLike | null {
  if (typeof globalThis.document === 'undefined' || !globalThis.document) return null;
  const doc = globalThis.document as unknown as Partial<TouchEventTargetLike>;
  return typeof doc.addEventListener === 'function' && typeof doc.removeEventListener === 'function'
    ? (doc as TouchEventTargetLike)
    : null;
}

/**
 * Promotes speculative prefetch intent on passive single-touch `touchstart` (`source: 'pointerdown'`)
 * and synchronously cancels on `touchmove` exceeding `slopPx` (default 8 px Euclidean), `touchcancel`,
 * or multi-touch, keeping `<= slopPx` taps alive across `touchend` for the upcoming `click`/`consume`.
 */
export function attachTouchPrefetchIntent(opts: TouchPrefetchIntentOptions): TouchPrefetchIntentHandle {
  if (opts.signal?.aborted) {
    return Object.freeze({ activeKey: null, dispose: () => {} });
  }
  const slopPx = typeof opts.slopPx === 'number' && Number.isFinite(opts.slopPx) && opts.slopPx >= 0
    ? opts.slopPx
    : TOUCH_PREFETCH_SLOP_PX;
  const cancelAllOnSlop = opts.cancelAllOnSlop === true;
  const setTimer = opts.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer = opts.clearTimer ?? ((h) => clearTimeout(h));
  const listenerOpts = { passive: true } as const;

  interface ActiveTouch {
    readonly id: number;
    readonly x0: number;
    readonly y0: number;
    readonly key: string | null;
    readonly scheduler: PrefetchTouchTarget | null;
    readonly pending: TouchPrefetchCandidate | null;
    timer: TimerHandle | null;
    promoted: boolean;
  }

  let disposed = false;
  let active: ActiveTouch | null = null;

  const getSched = (): PrefetchTouchTarget | null => opts.scheduler ?? opts.getScheduler?.() ?? null;

  const promote = (sched: PrefetchTouchTarget, cand: TouchPrefetchCandidate): boolean => {
    const rest = { ...cand.opts };
    delete rest.dwellMs;
    return sched.intent(cand.key, cand.loader, { ...rest, source: 'pointerdown' });
  };

  const cancelActive = (reason: TouchPrefetchCancelReason, distancePx: number): void => {
    const cur = active;
    if (!cur) return;
    active = null;
    if (cur.timer !== null) {
      clearTimer(cur.timer);
      cur.timer = null;
      if (!cur.promoted) {
        opts.onCancel?.({ key: cur.key, reason, distancePx });
        return;
      }
    }
    const sched = cur.scheduler ?? getSched();
    if (cur.key !== null && cur.promoted) {
      sched?.cancel(cur.key);
      opts.onCancel?.({ key: cur.key, reason, distancePx });
      return;
    }
    if (cancelAllOnSlop && reason !== 'superseded' && reason !== 'dispose') {
      const didCancel = sched?.cancel() === true;
      if (didCancel) opts.onCancel?.({ key: null, reason, distancePx });
    }
  };

  const onTouchStart = (ev: TouchEventLike): void => {
    if (disposed) return;
    const touchCount = ev.touches ? ev.touches.length : (ev.changedTouches?.length ?? 0);
    if (touchCount > 1) {
      cancelActive('multitouch', 0);
      return;
    }
    const pt = ev.changedTouches?.[0] ?? ev.touches?.[0];
    if (!pt || !Number.isFinite(pt.clientX) || !Number.isFinite(pt.clientY)) {
      cancelActive('superseded', 0);
      return;
    }
    const sched = getSched();
    const cand = opts.resolve ? (opts.resolve(ev) ?? null) : null;
    let carriedPromoted = false;
    if (active) {
      if (!cand || active.key !== cand.key) {
        cancelActive('superseded', 0);
      } else {
        carriedPromoted = active.promoted;
        if (active.timer !== null) clearTimer(active.timer);
        active = null;
      }
    }
    if (cand && sched) {
      const dwell = cand.opts?.dwellMs;
      if (typeof dwell === 'number' && Number.isFinite(dwell) && dwell > 0) {
        const entry: ActiveTouch = {
          id: pt.identifier,
          x0: pt.clientX,
          y0: pt.clientY,
          key: cand.key,
          scheduler: sched,
          pending: cand,
          timer: null,
          promoted: carriedPromoted,
        };
        active = entry;
        let fired = false;
        const handle = setTimer(() => {
          fired = true;
          entry.timer = null;
          if (disposed || active !== entry) return;
          entry.promoted = promote(sched, cand) || entry.promoted;
          if (!entry.promoted && !cancelAllOnSlop) active = null;
        }, dwell);
        if (!fired) entry.timer = handle;
        return;
      }
      if (promote(sched, cand)) {
        active = {
          id: pt.identifier,
          x0: pt.clientX,
          y0: pt.clientY,
          key: cand.key,
          scheduler: sched,
          pending: null,
          timer: null,
          promoted: true,
        };
        return;
      }
    }
    if (cancelAllOnSlop) {
      active = {
        id: pt.identifier,
        x0: pt.clientX,
        y0: pt.clientY,
        key: null,
        scheduler: sched,
        pending: null,
        timer: null,
        promoted: false,
      };
    }
  };

  const onTouchMove = (ev: TouchEventLike): void => {
    if (disposed || !active) return;
    if (ev.touches && ev.touches.length > 1) {
      cancelActive('multitouch', 0);
      return;
    }
    const pt = findTouchById(ev.changedTouches, active.id) ?? findTouchById(ev.touches, active.id);
    if (!pt || !Number.isFinite(pt.clientX) || !Number.isFinite(pt.clientY)) return;
    const dist = Math.hypot(pt.clientX - active.x0, pt.clientY - active.y0);
    if (dist > slopPx) cancelActive('slop', dist);
  };

  const onTouchCancel = (ev: TouchEventLike): void => {
    if (disposed || !active) return;
    if (ev.changedTouches && ev.changedTouches.length > 0 && !findTouchById(ev.changedTouches, active.id)) {
      return;
    }
    cancelActive('touchcancel', 0);
  };

  const onTouchEnd = (ev: TouchEventLike): void => {
    if (disposed || !active) return;
    if (ev.changedTouches && ev.changedTouches.length > 0) {
      const pt = findTouchById(ev.changedTouches, active.id);
      if (!pt) return;
      if (Number.isFinite(pt.clientX) && Number.isFinite(pt.clientY)) {
        const dist = Math.hypot(pt.clientX - active.x0, pt.clientY - active.y0);
        if (dist > slopPx) {
          cancelActive('slop', dist);
          return;
        }
      }
    }
    const cur = active;
    active = null;
    if (cur.timer !== null) {
      clearTimer(cur.timer);
      cur.timer = null;
      if (cur.pending && cur.scheduler) promote(cur.scheduler, cur.pending);
    }
  };

  opts.target.addEventListener('touchstart', onTouchStart, listenerOpts);
  opts.target.addEventListener('touchmove', onTouchMove, listenerOpts);
  opts.target.addEventListener('touchcancel', onTouchCancel, listenerOpts);
  opts.target.addEventListener('touchend', onTouchEnd, listenerOpts);

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    cancelActive('dispose', 0);
    opts.target.removeEventListener('touchstart', onTouchStart, listenerOpts);
    opts.target.removeEventListener('touchmove', onTouchMove, listenerOpts);
    opts.target.removeEventListener('touchcancel', onTouchCancel, listenerOpts);
    opts.target.removeEventListener('touchend', onTouchEnd, listenerOpts);
    opts.signal?.removeEventListener('abort', dispose);
  };

  opts.signal?.addEventListener('abort', dispose, { once: true });
  return Object.freeze({
    get activeKey(): string | null {
      return active?.key ?? null;
    },
    dispose,
  });
}

/** Reads `performance.memory.usedJSHeapSize` when exposed (returns `null` on engines without it, e.g. WKWebView). */
export function readJsHeapUsedBytes(
  perf: { readonly memory?: { readonly usedJSHeapSize?: unknown } } | null | undefined =
    typeof globalThis.performance !== 'undefined'
      ? (globalThis.performance as unknown as { readonly memory?: { readonly usedJSHeapSize?: unknown } })
      : null,
): number | null {
  const used = perf?.memory?.usedJSHeapSize;
  return typeof used === 'number' && Number.isFinite(used) && used >= 0 ? used : null;
}

/** Returns `true` iff `id` is a canonical `thumb:320:<sha256>` or `thumb:640:<sha256>` storage key. */
export function isMobileThumbBlobKey(id: string): boolean {
  return typeof id === 'string' && MOBILE_THUMB_KEY_RE.test(id);
}

/** Classification of a candidate blob URL as thumbnail, original, or non-blob. */
export type MobileBlobUrlClassification =
  | { readonly kind: 'thumbnail'; readonly blobId: string; readonly width: BlobThumbWidth; readonly key: string }
  | { readonly kind: 'original'; readonly blobId: string }
  | { readonly kind: 'other' };

/** Classifies a blob URL so passive mobile browsing caches only `w=320|640` thumbnails, never originals. */
export function classifyMobileBlobUrl(
  rawUrl: string,
  origin = 'http://localhost',
  basePath = '',
): MobileBlobUrlClassification {
  if (typeof rawUrl !== 'string' || !rawUrl || ENCODED_TRAVERSAL_RE.test(rawUrl)) return { kind: 'other' };
  let u: URL;
  try {
    u = new URL(rawUrl, origin);
  } catch {
    return { kind: 'other' };
  }
  if (u.origin !== origin) return { kind: 'other' };
  const rel = stripBase(u.pathname, normBase(basePath));
  if (!rel || !rel.startsWith('/api/blobs/')) return { kind: 'other' };
  const blobId = rel.slice('/api/blobs/'.length);
  if (!BLOB_ID_RE.test(blobId)) return { kind: 'other' };
  const w = u.searchParams.get('w');
  if (w === '320' || w === '640') {
    const width: BlobThumbWidth = w === '320' ? 320 : 640;
    return { kind: 'thumbnail', blobId, width, key: `thumb:${width}:${blobId}` };
  }
  return { kind: 'original', blobId };
}

/**
 * Clamps `OfflineCacheOptions` to the mobile / `WKWebView` `<= 32 MiB` thumbnail-only blob ceiling
 * while preserving `maxBlobEntryBytes` so user-initiated `stageBlob` uploads stay unaffected.
 */
export function resolveMobileOfflineCacheOptions<T extends OfflineCacheOptions>(
  opts: T,
): T & {
  readonly isMobile: true;
  readonly thumbOnlyBlobs: true;
  readonly maxBlobsBytes: number;
  readonly maxThumbBlobsBytes: number;
} {
  const maxBlobsBytes = clampBudget(opts.maxBlobsBytes, MAX_MOBILE_THUMB_BLOB_CACHE_BYTES);
  const maxThumbBlobsBytes = clampBudget(opts.maxThumbBlobsBytes, maxBlobsBytes);
  return {
    ...opts,
    isMobile: true,
    thumbOnlyBlobs: true,
    maxBlobsBytes,
    maxThumbBlobsBytes,
  };
}

/** Metadata and payload stored for a cached mobile thumbnail blob. */
export interface MobileThumbBlobEntry {
  readonly key: string;
  readonly mime: string;
  readonly size: number;
  readonly data: Blob | Uint8Array | ArrayBuffer | null;
  readonly objectUrl: string | null;
  readonly touchedAt: number;
}

/** Outcome of attempting to insert a blob into `MobileThumbBlobCache`. */
export type MobileThumbBlobPutResult =
  | { readonly ok: true; readonly evicted: number }
  | { readonly ok: false; readonly reason: 'not_thumbnail' | 'unsafe_mime' | 'oversize' | 'heap_pressure' };

/** Byte, entry, eviction, and rejection counters for `MobileThumbBlobCache`. */
export interface MobileThumbBlobCacheStats {
  readonly entries: number;
  readonly bytes: number;
  readonly maxBytes: number;
  readonly maxEntryBytes: number;
  readonly maxHeapBytes: number;
  readonly evicted: number;
  readonly evictedBytes: number;
  readonly rejectedOriginals: number;
  readonly rejectedOversize: number;
  readonly rejectedMime: number;
  readonly rejectedHeap: number;
}

/** Bounded LRU cache storing only safe-raster mobile thumbnail blobs (`<= 32 MiB`). */
export interface MobileThumbBlobCache {
  put(input: {
    readonly key: string;
    readonly mime: string;
    readonly size?: number;
    readonly data?: Blob | Uint8Array | ArrayBuffer | null;
    readonly objectUrl?: string | null;
  }): MobileThumbBlobPutResult;
  get(key: string): MobileThumbBlobEntry | null;
  has(key: string): boolean;
  delete(key: string): boolean;
  trimToBytes(targetBytes: number): number;
  clear(): number;
  stats(): MobileThumbBlobCacheStats;
}

/**
 * Strict byte-accounted LRU thumbnail-only warm cache for mobile / `WKWebView`
 * (`<= 32 MiB` total, `<= 1 MiB` per entry, safe inline raster MIMEs only, `<= 35 MiB` JS heap gate).
 */
export function createMobileThumbBlobCache(opts: {
  readonly maxBytes?: number;
  readonly maxEntryBytes?: number;
  readonly maxEntries?: number;
  readonly maxHeapBytes?: number;
  readonly getHeapUsedBytes?: () => number | null;
  readonly revokeObjectUrl?: (url: string) => void;
  readonly onEvict?: (entry: MobileThumbBlobEntry) => void;
  readonly now?: () => number;
} = {}): MobileThumbBlobCache {
  const maxBytes = clampBudget(opts.maxBytes, MAX_MOBILE_THUMB_BLOB_CACHE_BYTES);
  const maxEntryBytes = clampBudget(opts.maxEntryBytes, MAX_MOBILE_THUMB_BLOB_ENTRY_BYTES);
  const maxEntries = clampBudget(opts.maxEntries, MAX_MOBILE_THUMB_BLOB_ENTRIES);
  const maxHeapBytes = clampBudget(opts.maxHeapBytes, MAX_MOBILE_JS_HEAP_BYTES);
  const getHeap = opts.getHeapUsedBytes ?? readJsHeapUsedBytes;
  const revoke = opts.revokeObjectUrl ?? ((u: string) => {
    if (typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') URL.revokeObjectURL(u);
  });
  const now = opts.now ?? Date.now;

  const map = new Map<string, MobileThumbBlobEntry>();
  let bytes = 0;
  let evicted = 0;
  let evictedBytes = 0;
  let rejectedOriginals = 0;
  let rejectedOversize = 0;
  let rejectedMime = 0;
  let rejectedHeap = 0;

  const dropEntry = (entry: MobileThumbBlobEntry, countEvict: boolean, keepUrl?: string | null): void => {
    if (!map.delete(entry.key)) return;
    bytes = Math.max(0, bytes - entry.size);
    if (entry.objectUrl && entry.objectUrl !== keepUrl) {
      try { revoke(entry.objectUrl); } catch { /* ignore */ }
    }
    if (countEvict) {
      evicted += 1;
      evictedBytes += entry.size;
      try { opts.onEvict?.(entry); } catch { /* ignore */ }
    }
  };

  const evictOldest = (): boolean => {
    const first = map.values().next();
    if (first.done) return false;
    dropEntry(first.value, true);
    return true;
  };

  const trimToBytes = (targetBytes: number): number => {
    const target = Number.isFinite(targetBytes) ? Math.max(0, Math.trunc(targetBytes)) : 0;
    let count = 0;
    while (bytes > target && evictOldest()) count += 1;
    return count;
  };

  const put: MobileThumbBlobCache['put'] = (input) => {
    if (!isMobileThumbBlobKey(input.key)) {
      rejectedOriginals += 1;
      return { ok: false, reason: 'not_thumbnail' };
    }
    const mime = normalizeMimeType(input.mime);
    if (!SAFE_INLINE_IMAGE_MIMES.has(mime)) {
      rejectedMime += 1;
      return { ok: false, reason: 'unsafe_mime' };
    }
    const data = input.data ?? null;
    const actualSize = data === null
      ? null
      : (typeof Blob !== 'undefined' && data instanceof Blob ? data.size : (data as Uint8Array | ArrayBuffer).byteLength);
    const declaredSize = input.size;
    if (declaredSize !== undefined && (typeof declaredSize !== 'number' || !Number.isFinite(declaredSize) || declaredSize < 0)) {
      rejectedOversize += 1;
      return { ok: false, reason: 'oversize' };
    }
    const rawSize = actualSize !== null && declaredSize !== undefined
      ? Math.max(actualSize, declaredSize)
      : (actualSize ?? declaredSize);
    if (rawSize === undefined || !Number.isFinite(rawSize) || rawSize < 0) {
      rejectedOversize += 1;
      return { ok: false, reason: 'oversize' };
    }
    const size = Math.trunc(rawSize);
    if (maxEntries === 0 || size > maxEntryBytes || size > maxBytes) {
      rejectedOversize += 1;
      return { ok: false, reason: 'oversize' };
    }

    let evictedNow = 0;
    const prev = map.get(input.key);
    const heapDelta = Math.max(0, size - (prev?.size ?? 0));
    let heap = getHeap();
    if (heap !== null && (heap > maxHeapBytes || heap + heapDelta > maxHeapBytes)) {
      // GC is asynchronous, so bound synchronous eviction to the current byte deficit.
      const deficit = Math.max(0, heap + heapDelta - maxHeapBytes);
      let evictedBytes = 0;
      while (
        map.size > 0
        && evictedBytes < deficit
        && heap !== null
        && (heap > maxHeapBytes || heap + heapDelta > maxHeapBytes)
      ) {
        const beforeBytes = bytes;
        if (!evictOldest()) break;
        evictedBytes += Math.max(0, beforeBytes - bytes);
        evictedNow += 1;
        heap = getHeap();
      }
      const afterDelta = map.has(input.key) ? heapDelta : size;
      if (heap !== null && (heap > maxHeapBytes || heap + afterDelta > maxHeapBytes)) {
        rejectedHeap += 1;
        return { ok: false, reason: 'heap_pressure' };
      }
    }

    const stillPrev = map.get(input.key);
    const objectUrl = input.objectUrl ?? null;
    if (stillPrev) dropEntry(stillPrev, false, objectUrl);
    while (map.size > 0 && (bytes + size > maxBytes || map.size >= maxEntries)) {
      if (!evictOldest()) break;
      evictedNow += 1;
    }
    const entry: MobileThumbBlobEntry = Object.freeze({
      key: input.key,
      mime,
      size,
      data,
      objectUrl,
      touchedAt: now(),
    });
    map.set(input.key, entry);
    bytes += size;
    return { ok: true, evicted: evictedNow };
  };

  const get = (key: string): MobileThumbBlobEntry | null => {
    const cur = map.get(key);
    if (!cur) return null;
    map.delete(key);
    const touched: MobileThumbBlobEntry = Object.freeze({ ...cur, touchedAt: now() });
    map.set(key, touched);
    return touched;
  };

  return Object.freeze<MobileThumbBlobCache>({
    put,
    get,
    has: (key: string) => map.has(key),
    delete: (key: string) => {
      const cur = map.get(key);
      if (!cur) return false;
      dropEntry(cur, false);
      return true;
    },
    trimToBytes,
    clear: () => {
      let count = 0;
      while (evictOldest()) count += 1;
      return count;
    },
    stats: () => Object.freeze({
      entries: map.size,
      bytes,
      maxBytes,
      maxEntryBytes,
      maxHeapBytes,
      evicted,
      evictedBytes,
      rejectedOriginals,
      rejectedOversize,
      rejectedMime,
      rejectedHeap,
    }),
  });
}

/** Handle returned by `enforceMobileOfflineCacheBlobPolicy` to inspect or restore `putBlob`. */
export interface MobileOfflineCacheBlobGuard {
  rejectedOriginals(): number;
  dispose(): void;
}

/**
 * Guards a live `OfflineCache.putBlob` against passively caching unpinned/unstaged full-res
 * original blobs, oversize (`> 1 MiB`) payloads, or non-raster MIMEs on mobile / `WKWebView`.
 * Pinned and user-staged blobs pass straight through untouched.
 */
export function enforceMobileOfflineCacheBlobPolicy(
  cache: Pick<OfflineCache, 'putBlob'> | null | undefined,
): MobileOfflineCacheBlobGuard {
  if (!cache || typeof cache !== 'object' || typeof cache.putBlob !== 'function') {
    return Object.freeze({ rejectedOriginals: () => 0, dispose: () => {} });
  }
  const desc = Object.getOwnPropertyDescriptor(cache, 'putBlob');
  if (desc ? (!desc.writable && !desc.set) : !Object.isExtensible(cache)) {
    return Object.freeze({ rejectedOriginals: () => 0, dispose: () => {} });
  }
  const orig = cache.putBlob;
  let rejected = 0;
  const wrapped: OfflineCache['putBlob'] = (id, data, meta) => {
    const isProtected = meta?.pinned === 1 || meta?.state === 'staged';
    if (!isProtected) {
      const mime = normalizeMimeType(meta?.mime || data.type);
      if (
        !isMobileThumbBlobKey(id)
        || data.size > MAX_MOBILE_THUMB_BLOB_ENTRY_BYTES
        || !SAFE_INLINE_IMAGE_MIMES.has(mime)
      ) {
        rejected += 1;
        return Promise.resolve(false);
      }
    }
    return orig.call(cache, id, data, meta);
  };
  const mutable = cache as { putBlob: OfflineCache['putBlob'] };
  mutable.putBlob = wrapped;
  let disposed = false;
  return Object.freeze({
    rejectedOriginals: () => rejected,
    dispose: () => {
      if (disposed) return;
      disposed = true;
      if (mutable.putBlob === wrapped) mutable.putBlob = orig;
    },
  });
}

/** Outcome of an on-demand `enforceMobileHeapBudget` check. */
export interface MobileHeapBudgetResult {
  readonly overBudget: boolean;
  readonly usedBytes: number | null;
  readonly maxBytes: number;
  readonly trimmedBlobs: number;
}

/**
 * Checks the `<= 35 MiB` mobile JS heap ceiling on demand (no polling timer); when exceeded,
 * cancels active shell warming & speculative prefetch, trims the thumbnail cache, and revokes
 * off-screen `blob:` URLs via `onMemoryWarning` / `notifyOfflineCacheMemoryWarning`.
 */
export function enforceMobileHeapBudget(opts: {
  readonly getHeapUsedBytes?: () => number | null;
  readonly maxHeapBytes?: number;
  readonly warmer?: Pick<IosShellWarmer, 'cancel'> | null;
  readonly prefetch?: Partial<Pick<PrefetchScheduler, 'cancel'>> | null;
  readonly thumbCache?: Pick<MobileThumbBlobCache, 'stats' | 'trimToBytes'> | null;
  readonly onMemoryWarning?: () => void;
} = {}): MobileHeapBudgetResult {
  const maxBytes = clampBudget(opts.maxHeapBytes, MAX_MOBILE_JS_HEAP_BYTES);
  const usedBytes = (opts.getHeapUsedBytes ?? readJsHeapUsedBytes)();
  if (usedBytes === null || usedBytes <= maxBytes) {
    return Object.freeze({ overBudget: false, usedBytes, maxBytes, trimmedBlobs: 0 });
  }
  opts.warmer?.cancel();
  try { opts.prefetch?.cancel?.(); } catch { /* ignore */ }
  const trimmedBlobs = opts.thumbCache
    ? opts.thumbCache.trimToBytes(Math.max(0, opts.thumbCache.stats().bytes - (usedBytes - maxBytes)))
    : 0;
  if (opts.onMemoryWarning) opts.onMemoryWarning();
  else notifyOfflineCacheMemoryWarning();
  return Object.freeze({ overBudget: true, usedBytes, maxBytes, trimmedBlobs });
}

export interface NativePlatformBridgeOptions {
  readonly platform: PlatformAdapter;
  readonly warmer: Pick<IosShellWarmer, 'pause' | 'resume' | 'cancel' | 'reportQueuedCount'>;
  readonly rootStyle?: { getPropertyValue(k: string): string; setProperty(k: string, v: string): void } | null;
  readonly rootElement?: RootAttributeTarget | null;
  readonly onInsetsApplied?: (insets: SafeInsets) => void;
  readonly getQueuedCount: () => number;
  readonly isOnline: () => boolean;
  readonly refreshSession?: () => Promise<boolean>;
  readonly onFlushState?: () => void;
  readonly onPauseSse?: () => void;
  readonly onNetworkState: (online: boolean) => void;
  readonly onReopenSse: (sessionRefreshed: boolean) => void;
  readonly onDrainOutbox: () => void;
  readonly onResumeWarm: () => void;
  readonly onDeepLink: (patch: DeepLinkPatch) => void;
  /** Invoked on `platform.lifecycle.onMemoryWarning`; defaults to `notifyOfflineCacheMemoryWarning()`. */
  readonly onMemoryWarning?: () => void;
  readonly constraintsSource?: NativeHostConstraintsSource | null;
  readonly initialConstraints?: HostConstraintHint;
  readonly onConstraintsChange?: (hint: ResolvedHostConstraints) => void;
  readonly prefetch?: (PrefetchConstraintTarget & Partial<Pick<PrefetchScheduler, 'intent'>>) | null;
  readonly globalScope?: Record<symbol, unknown> | null;
  readonly hostWindow?: unknown;
  readonly softwareCompositor?: boolean;
  readonly matchMedia?: ((query: string) => MediaQueryListLike) | null;
  readonly touchTarget?: TouchEventTargetLike | null;
  readonly resolveTouchIntent?: (event: TouchEventLike) => TouchPrefetchCandidate | null | undefined;
  readonly cancelPrefetchOnScrollSlop?: boolean;
  readonly offlineCache?: Pick<OfflineCache, 'putBlob'> | null;
  readonly thumbCache?: MobileThumbBlobCache | null;
  readonly getHeapUsedBytes?: () => number | null;
  readonly maxHeapBytes?: number;
  readonly now?: () => number;
  readonly setTimer?: (fn: () => void, ms: number) => TimerHandle;
  readonly clearTimer?: (handle: TimerHandle) => void;
  readonly signal?: AbortSignal;
}

export interface NativePlatformBridge {
  markReady(): void;
  getHostConstraints(): ResolvedHostConstraints;
  syncHostConstraints(): ResolvedHostConstraints;
  enforceHeapBudget(): MobileHeapBudgetResult;
  dispose(): void;
}

/** Wires native Zone B insets, constraints, touch-slop, heap/blob budgets, lifecycle, and buffered deep links. */
export function attachNativePlatformBridge(opts: NativePlatformBridgeOptions): NativePlatformBridge {
  const { platform, warmer } = opts;
  const maxHeapBytes = clampBudget(opts.maxHeapBytes, MAX_MOBILE_JS_HEAP_BYTES);
  if (platform.kind === 'web' || opts.signal?.aborted) {
    const noopHeap = Object.freeze({ overBudget: false, usedBytes: null, maxBytes: maxHeapBytes, trimmedBlobs: 0 });
    return Object.freeze({
      markReady: () => {},
      getHostConstraints: () => NO_HOST_CONSTRAINTS,
      syncHostConstraints: () => NO_HOST_CONSTRAINTS,
      enforceHeapBudget: () => noopHeap,
      dispose: () => {},
    });
  }
  const now = opts.now ?? Date.now;
  const setTimer = opts.setTimer ?? ((fn, ms) => setTimeout(fn, ms));
  const clearTimer = opts.clearTimer ?? ((h) => clearTimeout(h));
  const hasAuth = platform.capabilities.has(AUTH_SESSION_CAPABILITY) && typeof opts.refreshSession === 'function';

  let disposed = false;
  let paused = false;
  let ready = false;
  let resumeGen = 0;
  let pauseSseTimer: TimerHandle | null = null;
  const bufferedLinks: DeepLinkPatch[] = [];
  const unsubs: Array<() => void> = [];

  const clearPauseTimer = (): void => {
    if (pauseSseTimer !== null) {
      clearTimer(pauseSseTimer);
      pauseSseTimer = null;
    }
  };

  if (platform.capabilities.has(INSETS_CAPABILITY) && opts.rootStyle) {
    // Track last seen values separately because native's bootstrap script updates
    // `--imp-inset-*` on :root before emitting `insets.onChange`.
    let lastKey = '';
    const syncInsets = (ins: SafeInsets): void => {
      if (disposed) return;
      const styleChanged = applySafeInsets(opts.rootStyle, ins);
      const key = `${ins.top},${ins.right},${ins.bottom},${ins.left},${ins.keyboard}`;
      const valueChanged = lastKey !== '' ? key !== lastKey : key !== '0,0,0,0,0';
      lastKey = key;
      if (styleChanged || valueChanged) opts.onInsetsApplied?.(ins);
    };
    syncInsets(platform.insets.get());
    unsubs.push(platform.insets.onChange(syncInsets));
  }

  const scope = opts.globalScope === undefined ? defaultGlobalScope() : opts.globalScope;
  const rootElement = opts.rootElement === undefined ? defaultRootElement() : opts.rootElement;
  const constraintsSource = opts.constraintsSource === undefined
    ? (platform.capabilities.has(CONSTRAINTS_CAPABILITY) ? (platform.constraints ?? null) : null)
    : opts.constraintsSource;
  const shouldBridgeConstraints = constraintsSource !== null
    || opts.prefetch !== undefined
    || opts.initialConstraints !== undefined
    || opts.globalScope !== undefined;
  const constraintBridge = shouldBridgeConstraints
    ? attachHostConstraintBridge({
        source: constraintsSource,
        ...(opts.initialConstraints !== undefined ? { initial: opts.initialConstraints } : {}),
        rootElement,
        prefetch: opts.prefetch ?? null,
        globalScope: scope,
        ...(opts.onConstraintsChange !== undefined ? { onChange: opts.onConstraintsChange } : {}),
      })
    : null;
  if (constraintBridge) {
    unsubs.push(() => constraintBridge.dispose());
    const win = (opts.hostWindow === undefined
      ? (typeof globalThis.window !== 'undefined' ? globalThis.window : null)
      : opts.hostWindow) as {
      addEventListener?: (type: string, fn: () => void, o?: { passive?: boolean }) => void;
      removeEventListener?: (type: string, fn: () => void) => void;
    } | null;
    if (win && typeof win.addEventListener === 'function' && typeof win.removeEventListener === 'function') {
      const onPageShow = (): void => {
        if (!disposed) constraintBridge.sync();
      };
      win.addEventListener('pageshow', onPageShow, { passive: true });
      unsubs.push(() => win.removeEventListener?.('pageshow', onPageShow));
    }
  }

  if (rootElement) {
    if (typeof opts.softwareCompositor === 'boolean') {
      applyAdaptiveBlurAttrs(rootElement, { softwareCompositor: opts.softwareCompositor });
    } else {
      const mm = opts.matchMedia === undefined
        ? (typeof globalThis.matchMedia === 'function' ? globalThis.matchMedia.bind(globalThis) : null)
        : opts.matchMedia;
      if (mm) {
        try {
          const slowMq = mm('(update: slow)');
          const syncSlow = (): void => {
            if (!disposed) applyAdaptiveBlurAttrs(rootElement, { softwareCompositor: slowMq.matches === true });
          };
          if (slowMq.matches === true) syncSlow();
          if (typeof slowMq.addEventListener === 'function' && typeof slowMq.removeEventListener === 'function') {
            slowMq.addEventListener('change', syncSlow);
            unsubs.push(() => slowMq.removeEventListener?.('change', syncSlow));
          }
        } catch { /* ignore unsupported media query */ }
      }
    }
  }

  const cancelAllPrefetch = (): void => {
    const explicit = opts.prefetch ?? null;
    const shared = scope ? asPrefetchConstraintTarget(scope[PREFETCH_SCHEDULER_SYMBOL]) : null;
    try { explicit?.cancel?.(); } catch { /* ignore */ }
    if (shared && shared !== explicit) {
      try { shared.cancel?.(); } catch { /* ignore */ }
    }
  };

  const resolveTouchScheduler = (): PrefetchTouchTarget | null =>
    asPrefetchTouchTarget(opts.prefetch) ?? (scope ? asPrefetchTouchTarget(scope[PREFETCH_SCHEDULER_SYMBOL]) : null);

  const touchTarget = opts.touchTarget === undefined ? defaultTouchTarget() : opts.touchTarget;
  if (touchTarget) {
    const touchHandle = attachTouchPrefetchIntent({
      target: touchTarget,
      getScheduler: resolveTouchScheduler,
      ...(opts.resolveTouchIntent !== undefined ? { resolve: opts.resolveTouchIntent } : {}),
      cancelAllOnSlop: opts.cancelPrefetchOnScrollSlop ?? true,
      setTimer,
      clearTimer,
    });
    unsubs.push(() => touchHandle.dispose());
  }

  const liveOfflineCache = opts.offlineCache === undefined
    ? (scope ? (scope[OFFLINE_CACHE_SYMBOL] as Pick<OfflineCache, 'putBlob'> | undefined) : undefined)
    : opts.offlineCache;
  if (liveOfflineCache) {
    const blobGuard = enforceMobileOfflineCacheBlobPolicy(liveOfflineCache);
    unsubs.push(() => blobGuard.dispose());
  }

  const checkHeapBudget = (): MobileHeapBudgetResult => {
    if (disposed) {
      return Object.freeze({ overBudget: false, usedBytes: null, maxBytes: maxHeapBytes, trimmedBlobs: 0 });
    }
    const res = enforceMobileHeapBudget({
      ...(opts.getHeapUsedBytes !== undefined ? { getHeapUsedBytes: opts.getHeapUsedBytes } : {}),
      maxHeapBytes,
      warmer,
      prefetch: { cancel: () => { cancelAllPrefetch(); return true; } },
      thumbCache: opts.thumbCache ?? null,
      ...(opts.onMemoryWarning !== undefined ? { onMemoryWarning: opts.onMemoryWarning } : {}),
    });
    return res;
  };
  checkHeapBudget();

  const runReconnect = (forceOnline: boolean): void => {
    if (disposed || paused) return;
    if (!forceOnline && !opts.isOnline()) return;
    const gen = ++resumeGen;
    void (async () => {
      let refreshed = false;
      if (hasAuth) {
        try {
          const sess = await platform.auth.getSessionState();
          if (disposed || paused || gen !== resumeGen) return;
          const expiring = !sess.authenticated
            || (sess.expiresAtMs !== null && sess.expiresAtMs - now() <= SESSION_REFRESH_LEEWAY_MS);
          if (expiring) {
            const ok = await opts.refreshSession!();
            if (disposed || paused || gen !== resumeGen) return;
            if (!ok) return;
            refreshed = true;
          }
        } catch {
          // Transport/offline error: preserve cached views, offline_shell, and queued outbox intact.
          return;
        }
      }
      if (disposed || paused || gen !== resumeGen) return;
      opts.onNetworkState(true);
      opts.onReopenSse(refreshed);
      opts.onDrainOutbox();
      opts.onResumeWarm();
    })();
  };

  unsubs.push(platform.lifecycle.onPause(() => {
    if (disposed) return;
    paused = true;
    resumeGen += 1;
    warmer.pause();
    warmer.reportQueuedCount(opts.getQueuedCount(), true);
    opts.onFlushState?.();
    clearPauseTimer();
    if (opts.onPauseSse) {
      pauseSseTimer = setTimer(() => {
        pauseSseTimer = null;
        if (!disposed && paused) opts.onPauseSse?.();
      }, SSE_PAUSE_GRACE_MS);
    }
  }));

  unsubs.push(platform.lifecycle.onResume(() => {
    if (disposed) return;
    paused = false;
    clearPauseTimer();
    constraintBridge?.sync();
    warmer.resume();
    checkHeapBudget();
    runReconnect(false);
  }));

  unsubs.push(platform.lifecycle.onNetworkChange((online) => {
    if (disposed) return;
    constraintBridge?.sync();
    if (!online) {
      resumeGen += 1;
      warmer.cancel();
      cancelAllPrefetch();
      opts.onNetworkState(false);
      return;
    }
    runReconnect(true);
  }));

  unsubs.push(platform.lifecycle.onDeepLink((route) => {
    if (disposed) return;
    const patch = resolveDeepLinkPatch(route);
    if (!patch) return;
    if (!ready) {
      if (bufferedLinks.length >= MAX_BUFFERED_DEEP_LINKS) bufferedLinks.shift();
      bufferedLinks.push(patch);
      return;
    }
    opts.onDeepLink(patch);
  }));

  unsubs.push(platform.lifecycle.onMemoryWarning(() => {
    if (disposed) return;
    warmer.cancel();
    cancelAllPrefetch();
    opts.thumbCache?.clear();
    if (opts.onMemoryWarning) {
      opts.onMemoryWarning();
    } else {
      notifyOfflineCacheMemoryWarning();
    }
  }));

  const markReady = (): void => {
    if (disposed || ready) return;
    ready = true;
    const batch = bufferedLinks.splice(0, bufferedLinks.length);
    for (const patch of batch) {
      if (disposed) break;
      opts.onDeepLink(patch);
    }
  };

  const dispose = (): void => {
    if (disposed) return;
    disposed = true;
    resumeGen += 1;
    clearPauseTimer();
    bufferedLinks.length = 0;
    for (const u of unsubs) {
      try { u(); } catch { /* ignore */ }
    }
    unsubs.length = 0;
    opts.signal?.removeEventListener('abort', dispose);
  };

  opts.signal?.addEventListener('abort', dispose, { once: true });
  return Object.freeze({
    markReady,
    getHostConstraints: () => constraintBridge?.get() ?? NO_HOST_CONSTRAINTS,
    syncHostConstraints: () => constraintBridge?.sync() ?? NO_HOST_CONSTRAINTS,
    enforceHeapBudget: checkHeapBudget,
    dispose,
  });
}
