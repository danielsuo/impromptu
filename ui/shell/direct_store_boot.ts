// Direct-to-Store Web PWA lightweight boot context & `/config.json` validator
// (specs/service-topology.md). Keeps the barebones fallback shell, `StoreConnectionPool`,
// and `DirectStoreTransport` lazily loaded in `direct_store_fallback.ts` so Workbench cold
// boot only seeds `StaticShellContext` and `__impDirectStoreConfig`.

import { getWebStorage } from '../core/idb.js';
import { type ImpClient, type ImpClientOptions, createImpClient } from '../core/host/client.js';
import type { StaticHostConfig, StaticStoreConfigEntry } from './store_http_client.js';
import type {
  AutoStoreBootResult,
  BootAutoStoreOptions,
  DirectStoreBootHandle,
} from './direct_store_fallback.js';

export type * from './direct_store_fallback.js';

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

const BAD_URL_RE = /[\s\x00-\x1f\x7f?#\\@]|\/\.{1,2}(\/|$)|(^|[^:])\/\//;
const REL_STORE_PATH_RE = /^(\/[A-Za-z0-9._-]+)*\/stores\/[a-z0-9][a-z0-9_-]{0,31}$/;
const BAD_BASE_PATH_RE = /^\/\/|[\u0000-\u001f\u007f\\?#\s]|(?:^|\/)\.\.?(?:\/|$)|%2e/i;

function badConfig(what: string): never {
  throw new Error(`bad ${what}`);
}

function normalizeConfigBasePath(raw: unknown): string {
  if (raw == null) return '';
  if (typeof raw !== 'string') badConfig('config');
  const t = raw.trim().replace(/\/+$/, '');
  if (!t || t === '/') return '';
  if (BAD_URL_RE.test(t) || !t.startsWith('/') || BAD_BASE_PATH_RE.test(t)) badConfig('config');
  return t;
}

/** Parses and validates `GET /config.json` (`stores[]`), returning `null` when `stores` is empty. */
export function parseStoreConfigJson(raw: unknown): StaticHostConfig | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) badConfig('config');
  const obj = raw as {
    stores?: unknown;
    activeStoreId?: unknown;
    active_store_id?: unknown;
    default_store?: unknown;
    basePath?: unknown;
    base_path?: unknown;
  };
  if (!Array.isArray(obj.stores)) badConfig('config');
  const basePath = normalizeConfigBasePath(obj.basePath ?? obj.base_path);
  const seen = new Set<string>();
  const stores: StaticStoreConfigEntry[] = [];
  for (const item of obj.stores) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) badConfig('store');
    const row = item as { id?: unknown; url?: unknown; label?: unknown; proxied?: unknown };
    const id = typeof row.id === 'string' && /^[a-z0-9][a-z0-9_-]{0,31}$/.test(row.id) ? row.id : '';
    const rawUrl = id && typeof row.url === 'string' ? row.url.trim().replace(/\/+$/, '') : '';
    let validUrl: string | null = null;
    if (rawUrl && !BAD_URL_RE.test(rawUrl)) {
      if (REL_STORE_PATH_RE.test(rawUrl)) validUrl = rawUrl;
      else if (/^https?:\/\//i.test(rawUrl)) {
        try {
          const parsed = new URL(rawUrl);
          if ((parsed.protocol === 'http:' || parsed.protocol === 'https:') && parsed.hostname) validUrl = rawUrl;
        } catch { /* invalid URL */ }
      }
    }
    if (!validUrl || seen.has(id)) badConfig('store');
    seen.add(id);
    const label = typeof row.label === 'string' ? row.label.trim() : '';
    stores.push({
      id,
      url: validUrl,
      ...(label && { label }),
      ...(typeof row.proxied === 'boolean' && { proxied: row.proxied }),
    });
  }
  if (!stores.length) return null;
  const activeStoreId = [obj.activeStoreId, obj.active_store_id, obj.default_store]
    .find((c): c is string => typeof c === 'string' && seen.has(c));
  return { stores, ...(activeStoreId && { activeStoreId }), ...(basePath && { basePath }) };
}

function validateSafeBasePath(cleanPath: string): string {
  if (!cleanPath || cleanPath === '/') return '';
  if (!cleanPath.startsWith('/') || BAD_BASE_PATH_RE.test(cleanPath)) {
    throw new Error(`Invalid basePath: ${cleanPath}`);
  }
  return cleanPath;
}

export function normalizeBasePathPrefix(raw?: string): string {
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
}

export function resolveConfigStoreUrls(
  cfg: StaticHostConfig | null,
  baseUrl?: string,
  doc?: Document,
): StaticHostConfig | null {
  if (!cfg) return cfg;
  const cfgBp = normalizeBasePathPrefix(cfg.basePath ?? baseUrl ?? readMetaBasePath(doc));
  const hasHttpBase = Boolean(baseUrl && /^https?:\/\//i.test(baseUrl));
  const origin = hasHttpBase ? new URL(baseUrl!).origin : '';
  const httpPath = hasHttpBase ? validateSafeBasePath(new URL(baseUrl!).pathname.replace(/\/+$/, '')) : '';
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
}

export function readPersistedStoreId(bp: string): string | null {
  try {
    const key = `imp.shell.v1:${bp || '/'}:activeStoreId`;
    const val = getWebStorage('local')?.getItem(key) ?? null;
    return val && /^[a-z0-9][a-z0-9_-]{0,31}$/.test(val) ? val : null;
  } catch {
    return null;
  }
}

export interface DirectStoreContextHandle {
  readonly basePath: string;
  readonly config: StaticHostConfig;
  readonly activeStoreId: string | null;
  close(): void;
}

/**
 * Seeds `StaticShellContext` for Workbench direct-store boot without downloading the
 * store-only fallback shell, `StoreConnectionPool`, or `DirectStoreTransport`.
 */
export function initDirectStoreContext(opts: {
  readonly config: StaticHostConfig;
  readonly baseUrl?: string;
  readonly doc?: Document;
  readonly activeStoreId?: string;
}): DirectStoreContextHandle {
  const resolved = resolveConfigStoreUrls(opts.config, opts.baseUrl, opts.doc)!;
  const basePath = normalizeBasePathPrefix(resolved.basePath ?? opts.baseUrl ?? readMetaBasePath(opts.doc));
  const persisted = !opts.activeStoreId ? readPersistedStoreId(basePath) : null;
  const has = (id: string | null | undefined): id is string =>
    Boolean(id && resolved.stores.some((s) => s.id === id));
  const activeStoreId =
    (has(opts.activeStoreId) ? opts.activeStoreId : null) ??
    (has(persisted) ? persisted : null) ??
    (has(resolved.activeStoreId) ? resolved.activeStoreId : null) ??
    resolved.stores[0]?.id ??
    null;
  const activeStore = activeStoreId ? resolved.stores.find((s) => s.id === activeStoreId) : undefined;
  const installed = setStaticShellContext({
    mode: 'direct',
    basePath,
    storeApiPrefix: '/api/v1',
    activeStoreId,
    storeBaseUrl: activeStore?.url ?? '',
    stores: resolved.stores,
    pairUrl: `${basePath}/pair`,
  });
  return {
    basePath,
    config: resolved,
    activeStoreId,
    close: () => {
      if (getStaticShellContext() === installed) setStaticShellContext(null);
    },
  };
}

let fallbackMod: typeof import('./direct_store_fallback.js') | null = null;
const loadFallback = async (): Promise<typeof import('./direct_store_fallback.js')> =>
  fallbackMod ?? (fallbackMod = await import('./direct_store_fallback.js'));

/** Fetches `GET /config.json` via the lazily loaded `store_http_client.js`. */
export async function loadStoreConfigJson(opts: {
  readonly baseUrl?: string;
  readonly fetch?: typeof fetch;
  readonly signal?: AbortSignal;
} = {}): Promise<StaticHostConfig | null> {
  return (await import('./store_http_client.js')).loadStoreConfigJson(opts);
}

/** Lazily loads and invokes the full store-only `bootAutoStoreShell` runtime. */
export async function bootAutoStoreShell(opts: BootAutoStoreOptions = {}): Promise<AutoStoreBootResult> {
  return (await loadFallback()).bootAutoStoreShell(opts);
}

/** Mounts the store-only fallback shell for a handle returned by `bootAutoStoreShell`. */
export function mountDirectStoreShell(
  root: HTMLElement,
  handle: DirectStoreBootHandle,
  opts: { readonly doc?: Document; readonly autoConnect?: boolean } = {},
): () => void {
  if (!fallbackMod) {
    throw new Error('mountDirectStoreShell requires a handle from bootAutoStoreShell');
  }
  return fallbackMod.mountDirectStoreShell(root, handle, opts);
}
