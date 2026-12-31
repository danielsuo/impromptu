// Standalone static-shell loader for cacheable GET /shell.html (specs/offline.md).
// Reads the non-secret boot pointer and version-coherent cached snap:mvp_plugins:<uiVersion>
// (falling back to snap:mvp_plugins only on exact version + manifest-hash match, or
// GET /api/mvp/plugins when online) and refuses mixed-version plugin imports offline.

export interface BootSession {
  readonly principalHash?: unknown;
  readonly storeId?: unknown;
  readonly uiVersion?: unknown;
  readonly bootUrl?: unknown;
}

interface PluginEntry {
  readonly name?: unknown;
  readonly bootUrl?: unknown;
  readonly styleBundleUrl?: unknown;
  readonly styleUrls?: unknown;
}

export interface PluginManifest {
  readonly ui_version?: unknown;
  readonly asset_manifest_hash?: unknown;
  readonly enabled?: unknown;
  readonly feedback_channel?: unknown;
  readonly feedbackChannel?: unknown;
  readonly feedback_default_destination?: unknown;
  readonly feedbackDefaultDestination?: unknown;
  readonly feedback_github_repo?: unknown;
  readonly feedbackGitHubRepo?: unknown;
}

interface FeedbackBootSeed {
  readonly feedbackChannel?: string;
  readonly feedbackDefaultDestination?: 'github' | 'impromptu';
  readonly feedbackGitHubRepo?: string;
}

const FEEDBACK_CHANNEL_RE = /^[a-z0-9][a-z0-9_-]*(?:::[a-z0-9][a-z0-9_-]*)?$/;
const FEEDBACK_GH_OWNER_RE = /^[A-Za-z0-9](?:[A-Za-z0-9-]{0,37}[A-Za-z0-9])?$/;
const FEEDBACK_GH_REPO_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,99}$/;
const MAX_FEEDBACK_CHANNEL_LEN = 64;

const normalizeFeedbackChannel = (raw: unknown): string | undefined => {
  if (typeof raw !== 'string' || /[\x00-\x1f\x7f]/.test(raw)) return undefined;
  const clean = raw.trim().toLowerCase();
  if (!clean || clean.length > MAX_FEEDBACK_CHANNEL_LEN || !FEEDBACK_CHANNEL_RE.test(clean)) return undefined;
  return clean;
};

const normalizeFeedbackDest = (raw: unknown): 'github' | 'impromptu' | undefined => {
  if (typeof raw !== 'string' || /[\x00-\x1f\x7f]/.test(raw)) return undefined;
  const clean = raw.trim().toLowerCase();
  return clean === 'github' || clean === 'impromptu' ? clean : undefined;
};

const normalizeFeedbackRepo = (raw: unknown): string | undefined => {
  if (typeof raw !== 'string' || /[\x00-\x1f\x7f]/.test(raw)) return undefined;
  const clean = raw.trim();
  const slash = clean.indexOf('/');
  if (slash <= 0 || clean.indexOf('/', slash + 1) !== -1) return undefined;
  const owner = clean.slice(0, slash);
  const repo = clean.slice(slash + 1);
  if (!FEEDBACK_GH_OWNER_RE.test(owner) || owner.includes('--')) return undefined;
  if (!FEEDBACK_GH_REPO_RE.test(repo) || repo.includes('..') || repo.toLowerCase().endsWith('.git')) return undefined;
  return `${owner}/${repo}`;
};

const readFeedbackSeed = (src: Record<string, unknown>): FeedbackBootSeed => {
  const feedbackChannel = normalizeFeedbackChannel(src['feedbackChannel'] ?? src['feedback_channel']);
  const feedbackDefaultDestination = normalizeFeedbackDest(
    src['feedbackDefaultDestination'] ?? src['feedback_default_destination'],
  );
  const feedbackGitHubRepo = normalizeFeedbackRepo(src['feedbackGitHubRepo'] ?? src['feedback_github_repo']);
  return {
    ...(feedbackChannel ? { feedbackChannel } : {}),
    ...(feedbackDefaultDestination ? { feedbackDefaultDestination } : {}),
    ...(feedbackGitHubRepo ? { feedbackGitHubRepo } : {}),
  };
};

const isRec = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const isPluginAssetUrl = (u: unknown, origin: string, pfx: string): u is string => {
  if (typeof u !== 'string' || !u) return false;
  try {
    const x = new URL(u, origin);
    return x.origin === origin && x.pathname.startsWith(pfx);
  } catch {
    return false;
  }
};

const enabledList = (mf: PluginManifest | null): readonly PluginEntry[] =>
  mf && Array.isArray(mf.enabled) ? mf.enabled.filter(isRec) : [];

const pickBoot = (mf: PluginManifest | null, origin: string, pfx: string): string => {
  const list = enabledList(mf);
  const hit = list.find((e) => e.name === 'workbench' && isPluginAssetUrl(e.bootUrl, origin, pfx))
    ?? list.find((e) => isPluginAssetUrl(e.bootUrl, origin, pfx));
  return hit && isPluginAssetUrl(hit.bootUrl, origin, pfx) ? hit.bootUrl : '';
};

export const manifestMatchesShell = (
  mf: PluginManifest | null,
  shellUiVersion: string,
  shellManifestHash: string,
): mf is PluginManifest => {
  if (!mf) return false;
  if (shellUiVersion && mf.ui_version !== shellUiVersion) return false;
  if (shellManifestHash && mf.asset_manifest_hash !== shellManifestHash) return false;
  return true;
};

export const resolveCachedShellBoot = (opts: {
  readonly versionedManifest: PluginManifest | null;
  readonly fallbackManifest: PluginManifest | null;
  readonly session: BootSession | null;
  readonly shellUiVersion: string;
  readonly shellManifestHash: string;
  readonly origin: string;
  readonly basePath: string;
}): { readonly manifest: PluginManifest | null; readonly bootUrl: string; readonly mismatch: boolean } => {
  const pfx = `${opts.basePath.replace(/\/+$/, '')}/plugin-assets/`;
  const coherent = manifestMatchesShell(opts.versionedManifest, opts.shellUiVersion, opts.shellManifestHash)
    ? opts.versionedManifest
    : manifestMatchesShell(opts.fallbackManifest, opts.shellUiVersion, opts.shellManifestHash)
      ? opts.fallbackManifest
      : null;
  let bootUrl = pickBoot(coherent, opts.origin, pfx);
  const s = opts.session;
  if (
    !bootUrl
    && s
    && isPluginAssetUrl(s.bootUrl, opts.origin, pfx)
    && (!opts.shellUiVersion || s.uiVersion === opts.shellUiVersion)
  ) {
    bootUrl = s.bootUrl;
  }
  const hadCandidate = Boolean(opts.versionedManifest || opts.fallbackManifest || (s && s.bootUrl));
  return { manifest: coherent, bootUrl, mismatch: !bootUrl && hadCandidate };
};

export interface ShellPluginStyle {
  readonly name: string;
  readonly href: string;
  readonly bundle: boolean;
}

/** Orders enabled plugin stylesheets with `workbench` first to match canonical SSR `/`. */
export const orderShellPluginStyles = (
  mf: PluginManifest | null,
  origin: string,
  basePath: string,
): readonly ShellPluginStyle[] => {
  const pfx = `${basePath.replace(/\/+$/, '')}/plugin-assets/`;
  const list = enabledList(mf);
  const ordered = [
    ...list.filter((e) => e.name === 'workbench'),
    ...list.filter((e) => e.name !== 'workbench'),
  ];
  const out: ShellPluginStyle[] = [];
  for (const e of ordered) {
    const name = typeof e.name === 'string' ? e.name : '';
    const bundleUrl = isPluginAssetUrl(e.styleBundleUrl, origin, pfx) ? e.styleBundleUrl : '';
    const urls = bundleUrl
      ? [bundleUrl]
      : (Array.isArray(e.styleUrls)
          ? e.styleUrls.filter((u): u is string => isPluginAssetUrl(u, origin, pfx))
          : []);
    for (const href of urls) {
      out.push({ name, href, bundle: Boolean(bundleUrl && href === bundleUrl) });
    }
  }
  return out;
};

/** Fetches `/api/mvp/plugins` whenever either `bootUrl` or the manifest (for plugin CSS) is absent. */
export const shouldFetchShellManifest = (opts: {
  readonly bootUrl: string;
  readonly hasManifest: boolean;
  readonly hasNativeWarm: boolean;
  readonly online: boolean;
}): boolean => (!opts.bootUrl || !opts.hasManifest) && !(opts.hasNativeWarm && !opts.online);

const VER_TOKEN_RE = /^[A-Za-z0-9._-]{1,64}$/;

const readWindowNativeHost = (w?: unknown): unknown => {
  try {
    const target = w !== undefined ? w : (typeof window !== 'undefined' && window.top === window ? window : null);
    return isRec(target) ? (target['ImpHost'] ?? null) : null;
  } catch {
    return null;
  }
};

const getNativeShellWarmHost = (explicit?: unknown): Record<string, unknown> | null => {
  const raw = explicit !== undefined ? explicit : readWindowNativeHost();
  if (!isRec(raw) || raw['bridgeVersion'] !== 1) return null;
  const caps = raw['capabilities'];
  if (!isRec(caps) || typeof caps['has'] !== 'function' || !(caps['has'] as (k: string) => unknown).call(caps, 'offline.shell_warm_v1')) {
    return null;
  }
  const off = raw['offline'];
  return isRec(off) && typeof off['reportShellState'] === 'function' ? off : null;
};

export const reportNativeShellFailed = (
  reason: string,
  uiVersion?: string,
  host?: unknown,
): boolean => {
  const off = getNativeShellWarmHost(host);
  if (!off) return false;
  const mapped = reason === 'no_session' || reason === 'version_mismatch'
    ? reason
    : reason === 'not_ready' || reason === 'import_failed' || reason === 'missing_asset'
      ? 'missing_asset'
      : 'boot_error';
  const payload: Record<string, string> = { status: 'failed', reason: mapped };
  if (uiVersion && VER_TOKEN_RE.test(uiVersion)) payload['uiVersion'] = uiVersion;
  try {
    void Promise.resolve((off['reportShellState'] as (s: Record<string, string>) => unknown).call(off, payload)).catch(() => {});
    return true;
  } catch {
    return false;
  }
};

const askSw = async (
  msg: Record<string, unknown>,
  timeoutMs = 150,
  nav: { readonly serviceWorker?: { readonly controller?: { postMessage(m: unknown, transfer?: Transferable[]): void } | null } } = navigator,
): Promise<Record<string, unknown> | null> => {
  const sw = nav.serviceWorker?.controller;
  if (!sw) return null;
  return new Promise((ok) => {
    const mc = new MessageChannel();
    const t = setTimeout(() => { mc.port1.close(); ok(null); }, timeoutMs);
    mc.port1.onmessage = (e) => {
      clearTimeout(t);
      mc.port1.close();
      ok(isRec(e.data) ? e.data : null);
    };
    try {
      sw.postMessage(msg, [mc.port2]);
    } catch {
      clearTimeout(t);
      mc.port1.close();
      ok(null);
    }
  });
};

export interface StaticDirectBootOptions {
  readonly root: HTMLElement | null;
  readonly baseUrl: string;
  readonly doc?: Document;
  readonly fetch?: typeof fetch;
  readonly online?: boolean;
  readonly signal?: AbortSignal;
  readonly onBooted?: (dispose: () => void) => void;
  readonly loadDirectBoot?: () => Promise<typeof import('./direct_store_boot.js')>;
}

interface HeadlessDirectBoot {
  readonly mod: typeof import('./direct_store_boot.js');
  readonly ctx: import('./direct_store_boot.js').DirectStoreContextHandle;
  readonly seededCfg: Record<string, unknown>;
  readonly bootFallback: () => Promise<Extract<import('./direct_store_boot.js').AutoStoreBootResult, { readonly mode: 'direct' }> | null>;
  readonly dispose: () => void;
}

const seedGlobalDirectStoreConfig = (
  basePath: string,
  ctx: HeadlessDirectBoot['ctx'],
  feedback?: FeedbackBootSeed,
): Record<string, unknown> => {
  const bp = (ctx.basePath || basePath).replace(/\/+$/, '');
  const bpStores = bp.startsWith('/') ? `${bp}/stores/` : '';
  const stores = ctx.config.stores.map((s) => {
    let url = s.url.trim().replace(/\/+$/, '');
    if (bpStores && url.startsWith(bpStores)) {
      url = url.slice(bp.length);
    }
    return { id: s.id, url, ...(s.label ? { label: s.label } : {}) };
  });
  const activeStoreId = ctx.activeStoreId ?? ctx.config.activeStoreId;
  const seeded: Record<string, unknown> = {
    stores,
    ...(activeStoreId ? { activeStoreId } : {}),
    ...feedback,
  };
  (globalThis as Record<string, unknown>)['__impDirectStoreConfig'] = seeded;
  return seeded;
};

const initDirectStoreHeadless = async (
  opts: Omit<StaticDirectBootOptions, 'root' | 'onBooted'>,
): Promise<HeadlessDirectBoot | null> => {
  if (opts.online === false || opts.signal?.aborted) return null;
  const ac = typeof AbortController === 'function' ? new AbortController() : null;
  const onOuterAbort = ac ? () => ac.abort() : null;
  if (onOuterAbort) opts.signal?.addEventListener('abort', onOuterAbort, { once: true });
  const t = ac ? setTimeout(() => ac.abort(), 3_000) : undefined;
  let bootRes: { close(): void } | null = null;
  try {
    let preloadedRaw: unknown = undefined;
    if (!opts.loadDirectBoot) {
      const fx = opts.fetch ?? globalThis.fetch;
      if (typeof fx !== 'function') return null;
      const bp = opts.baseUrl.replace(/\/+$/, '');
      const r = await fx(`${bp}/config.json`, {
        cache: 'no-store',
        credentials: 'same-origin',
        redirect: 'manual',
        headers: { accept: 'application/json' },
        ...(ac ? { signal: ac.signal } : {}),
      }).catch(() => null);
      if (!r || !r.ok || r.status === 204 || r.status >= 300 || opts.signal?.aborted) return null;
      preloadedRaw = await r.json().catch(() => null);
      if (
        opts.signal?.aborted
        || !isRec(preloadedRaw)
        || !Array.isArray(preloadedRaw['stores'])
        || !preloadedRaw['stores'].length
      ) {
        return null;
      }
    }
    const mod = await (opts.loadDirectBoot ? opts.loadDirectBoot() : import('./direct_store_boot.js'));
    if (opts.signal?.aborted) return null;
    const cfg = preloadedRaw !== undefined
      ? mod.parseStoreConfigJson(preloadedRaw)
      : await mod.loadStoreConfigJson({
          baseUrl: opts.baseUrl,
          ...(opts.fetch ? { fetch: opts.fetch } : {}),
          ...(ac ? { signal: ac.signal } : {}),
        }).catch(() => null);
    if (t !== undefined) clearTimeout(t);
    if (opts.signal?.aborted || !cfg || !cfg.stores.length) return null;
    const ctx = mod.initDirectStoreContext({
      baseUrl: opts.baseUrl,
      ...(opts.doc ? { doc: opts.doc } : {}),
      config: cfg,
    });
    bootRes = ctx;
    if (opts.signal?.aborted) {
      ctx.close();
      return null;
    }
    const cfgFeedback = isRec(preloadedRaw) ? readFeedbackSeed(preloadedRaw) : undefined;
    const seededCfg = seedGlobalDirectStoreConfig(opts.baseUrl, ctx, cfgFeedback);
    let fallbackRes: Extract<import('./direct_store_boot.js').AutoStoreBootResult, { readonly mode: 'direct' }> | null = null;
    let disposed = false;
    return {
      mod,
      ctx,
      seededCfg,
      bootFallback: async () => {
        if (disposed || opts.signal?.aborted) return null;
        if (fallbackRes) return fallbackRes;
        const res = await mod.bootAutoStoreShell({
          baseUrl: opts.baseUrl,
          ...(opts.doc ? { doc: opts.doc } : {}),
          config: cfg,
          ...(opts.fetch ? { fetch: opts.fetch } : {}),
          ...(opts.signal ? { signal: opts.signal } : {}),
        });
        if (res.mode !== 'direct' || disposed || opts.signal?.aborted) {
          res.close();
          return null;
        }
        fallbackRes = res;
        return res;
      },
      dispose: () => {
        disposed = true;
        const g = globalThis as Record<string, unknown>;
        if (g['__impDirectStoreConfig'] === seededCfg) {
          delete g['__impDirectStoreConfig'];
        }
        fallbackRes?.close();
        fallbackRes = null;
        ctx.close();
      },
    };
  } catch {
    bootRes?.close();
    return null;
  } finally {
    if (t !== undefined) clearTimeout(t);
    if (onOuterAbort) opts.signal?.removeEventListener('abort', onOuterAbort);
  }
};

export const tryBootStaticDirectStore = async (opts: StaticDirectBootOptions): Promise<boolean> => {
  const booted = await initDirectStoreHeadless(opts);
  if (!booted) return false;
  let unmount: (() => void) | null = null;
  try {
    if (opts.root) {
      const res = await booted.bootFallback();
      if (!res) {
        booted.dispose();
        return false;
      }
      unmount = booted.mod.mountDirectStoreShell(opts.root, res, {
        ...(opts.doc ? { doc: opts.doc } : {}),
        autoConnect: true,
      });
      void res.refreshActiveWorkspace().catch(() => undefined);
    }
    opts.onBooted?.(() => {
      unmount?.();
      booted.dispose();
    });
    return true;
  } catch {
    unmount?.();
    booted.dispose();
    return false;
  }
};

export interface BootStaticShellOptions {
  readonly doc?: Document;
  readonly win?: Record<string, unknown>;
  readonly loc?: { readonly origin: string; replace(url: string): void; reload(): void };
  readonly nav?: { readonly onLine?: boolean; readonly serviceWorker?: { readonly controller?: { postMessage(m: unknown, transfer?: Transferable[]): void } | null } };
  readonly localStorage?: Storage;
  readonly sessionStorage?: Storage;
  readonly fetch?: typeof fetch;
  readonly loadDirectBoot?: () => Promise<typeof import('./direct_store_boot.js')>;
  readonly importModule?: (url: string) => Promise<unknown>;
  readonly onDirectBooted?: (dispose: () => void) => void;
}

export const bootStaticShell = async (opts: BootStaticShellOptions = {}): Promise<void> => {
  const d = opts.doc ?? document;
  const w: Record<string, unknown> = opts.win ?? (window as unknown as Record<string, unknown>);
  const loc = opts.loc ?? location;
  const nav = opts.nav ?? navigator;
  const fx: typeof fetch = opts.fetch ?? ((u, init) => fetch(u, init));
  const importMod = opts.importModule ?? ((u: string) => import(u));
  const meta = (name: string): string =>
    d.querySelector(`meta[name="${name}"]`)?.getAttribute('content')?.trim() ?? '';
  const iid = meta('imp-instance-id') || 'default';
  const base = meta('imp-base-path').replace(/\/+$/, '');
  const ver = meta('imp-ui-build-id');
  const mhash = meta('imp-asset-manifest');
  const origin = loc.origin;
  const pfx = `${base}/plugin-assets/`;
  const online = nav.onLine !== false;

  const readInlineManifest = (): PluginManifest | null => {
    try {
      const el = d.getElementById('imp-mvp-plugins');
      if (!el || el.tagName !== 'SCRIPT') return null;
      const typ = (el.getAttribute('type') ?? '').trim().toLowerCase();
      if (typ !== 'application/json') return null;
      const raw = el.textContent?.trim() ?? '';
      if (!raw) return null;
      const parsed: unknown = JSON.parse(raw);
      return isRec(parsed) && Array.isArray(parsed['enabled']) ? parsed : null;
    } catch {
      return null;
    }
  };

  const readSess = (): BootSession | null => {
    try {
      const raw = (opts.localStorage ?? localStorage).getItem(`imp.wb.v2:${iid}:session`);
      const parsed: unknown = raw ? JSON.parse(raw) : null;
      return isRec(parsed) ? parsed : null;
    } catch {
      return null;
    }
  };

  const readSnaps = (s: BootSession | null): Promise<readonly [PluginManifest | null, PluginManifest | null]> =>
    new Promise((ok) => {
      if (!s || typeof s.principalHash !== 'string' || !s.principalHash || typeof indexedDB === 'undefined') {
        ok([null, null]);
        return;
      }
      const sid = typeof s.storeId === 'string' && s.storeId ? s.storeId : 'default';
      const name = `imp-ui-v2:${encodeURIComponent(iid)}:${encodeURIComponent(s.principalHash)}:${encodeURIComponent(sid)}`;
      let req: IDBOpenDBRequest;
      try {
        req = indexedDB.open(name, 1);
      } catch {
        ok([null, null]);
        return;
      }
      req.onupgradeneeded = () => {
        try { req.transaction?.abort(); } catch { /* leave absent DB uncreated */ }
      };
      req.onerror = req.onblocked = () => ok([null, null]);
      req.onsuccess = () => {
        const db = req.result;
        if (!db.objectStoreNames.contains('pages')) {
          db.close();
          ok([null, null]);
          return;
        }
        try {
          const st = db.transaction('pages', 'readonly').objectStore('pages');
          const unwrap = (v: unknown): PluginManifest | null =>
            isRec(v) && isRec(v['payload']) ? v['payload'] : null;
          const getOne = (key: string): Promise<PluginManifest | null> =>
            new Promise((res) => {
              const g = st.get(key);
              g.onsuccess = () => res(unwrap(g.result));
              g.onerror = () => res(null);
            });
          void Promise.all([
            ver ? getOne(`snap:mvp_plugins:${ver}`) : Promise.resolve(null),
            getOne('snap:mvp_plugins'),
          ]).then((pair) => {
            db.close();
            ok(pair);
          });
        } catch {
          db.close();
          ok([null, null]);
        }
      };
    });

  const hasUsableSheet = (link: HTMLLinkElement, allowEmpty: boolean): boolean => {
    if (!link.sheet) return false;
    try {
      const n = link.sheet.cssRules.length;
      return allowEmpty || n > 0;
    } catch {
      return false;
    }
  };

  const escapeAttr = (v: string): string =>
    typeof CSS !== 'undefined' && typeof CSS.escape === 'function'
      ? CSS.escape(v)
      : v.replace(/["\\]/g, '\\$&');

  const loadCss = (mf: PluginManifest | null): Promise<unknown> => {
    const ps: Promise<void>[] = [];
    for (const { name, href, bundle } of orderShellPluginStyles(mf, origin, base)) {
      const existing = d.querySelector<HTMLLinkElement>(`link[rel="stylesheet"][href="${escapeAttr(href)}"]`);
      if (existing) {
        const state = existing.dataset['impCssState'];
        if (state !== 'error' && hasUsableSheet(existing, !bundle && state === 'loaded')) continue;
        if (state === 'error' || existing.sheet || (d.readyState === 'complete' && state !== 'loading')) {
          existing.remove();
        } else {
          continue;
        }
      }
      const link = d.createElement('link');
      link.rel = 'stylesheet';
      link.href = href;
      if (name) link.dataset['impPluginCss'] = name;
      if (bundle) link.dataset['impPluginBundle'] = '1';
      link.dataset['impCssState'] = 'loading';
      ps.push(new Promise<void>((ok) => {
        let done = false;
        const finish = (): void => {
          if (done) return;
          done = true;
          clearTimeout(t);
          ok();
        };
        const t = setTimeout(() => {
          if (hasUsableSheet(link, false)) link.dataset['impCssState'] = 'loaded';
          finish();
        }, 3_000);
        link.onload = () => {
          link.dataset['impCssState'] = hasUsableSheet(link, !bundle) ? 'loaded' : 'error';
          finish();
        };
        link.onerror = () => {
          link.dataset['impCssState'] = 'error';
          finish();
        };
      }));
      d.head.appendChild(link);
    }
    return Promise.all(ps);
  };

  const nativeHost = opts.win !== undefined ? readWindowNativeHost(w) : undefined;
  const failCard = (msg: string, reason: string): void => {
    reportNativeShellFailed(reason, ver, nativeHost);
    const root = d.getElementById('imp-root');
    if (!root) return;
    root.replaceChildren();
    const box = d.createElement('main');
    const p = d.createElement('p');
    const b = d.createElement('button');
    box.dataset['impOfflineShell'] = '1';
    box.dataset['impOfflineReason'] = reason;
    p.textContent = msg;
    b.type = 'button';
    b.textContent = 'Retry';
    b.addEventListener('click', () => loc.reload());
    box.append(p, b);
    root.appendChild(box);
  };

  const directInitAc = typeof AbortController === 'function' ? new AbortController() : null;
  let directBootPromise: Promise<HeadlessDirectBoot | null> | null = null;
  let directBooted: HeadlessDirectBoot | null = null;
  const cancelDirectStoreInit = (): Promise<void> => {
    directInitAc?.abort();
    if (directBooted) {
      const b = directBooted;
      directBooted = null;
      b.dispose();
    }
    return directBootPromise ? directBootPromise.then(() => undefined, () => undefined) : Promise.resolve();
  };
  const ensureDirectStoreInit = (): Promise<HeadlessDirectBoot | null> => {
    if (!directBootPromise) {
      directBootPromise = initDirectStoreHeadless({
        baseUrl: base,
        doc: d,
        fetch: fx,
        online,
        ...(directInitAc ? { signal: directInitAc.signal } : {}),
        ...(opts.loadDirectBoot ? { loadDirectBoot: opts.loadDirectBoot } : {}),
      }).then((b) => {
        if (directInitAc?.signal.aborted) {
          b?.dispose();
          return null;
        }
        directBooted = b;
        if (b) opts.onDirectBooted?.(b.dispose);
        return b;
      });
    }
    return directBootPromise;
  };
  const mountFallbackDirectShell = async (): Promise<boolean> => {
    const b = await ensureDirectStoreInit();
    if (!b) return false;
    const root = d.getElementById('imp-root');
    if (!root) return false;
    let unmount: (() => void) | null = null;
    try {
      const res = await b.bootFallback();
      if (!res) return false;
      unmount = b.mod.mountDirectStoreShell(root, res, {
        doc: d,
        autoConnect: true,
      });
      void res.refreshActiveWorkspace().catch(() => undefined);
      opts.onDirectBooted?.(() => {
        unmount?.();
        b.dispose();
      });
      return true;
    } catch {
      unmount?.();
      return false;
    }
  };

  const isStaticUi =
    (meta('imp-static-shell') === '1' && !meta('imp-instance-id'))
    || d.getElementById('imp-root')?.dataset['impStaticUi'] === '1';
  if (isStaticUi) {
    void ensureDirectStoreInit();
  }
  const sess = readSess();
  const rawInline = readInlineManifest();
  const inlineMf = manifestMatchesShell(rawInline, ver, mhash) ? rawInline : null;
  let mf: PluginManifest | null;
  let bootUrl: string;
  let mismatch: boolean;
  if (inlineMf) {
    mf = inlineMf;
    bootUrl = pickBoot(inlineMf, origin, pfx);
    mismatch = false;
  } else {
    const [verMf, fallbackMf] = await readSnaps(sess);
    const cached = resolveCachedShellBoot({
      versionedManifest: verMf,
      fallbackManifest: fallbackMf,
      session: sess,
      shellUiVersion: ver,
      shellManifestHash: mhash,
      origin,
      basePath: base,
    });
    mf = cached.manifest;
    bootUrl = cached.bootUrl;
    mismatch = cached.mismatch || rawInline !== null;
  }
  const hasNativeWarm = getNativeShellWarmHost(nativeHost) !== null;
  if (!isStaticUi && !bootUrl && !sess) {
    void ensureDirectStoreInit();
  }
  let sawMvp404 = false;
  let sawMvp200 = inlineMf !== null;
  if (!inlineMf && shouldFetchShellManifest({
    bootUrl,
    hasManifest: mf !== null,
    hasNativeWarm,
    online,
  })) {
    const ac = (hasNativeWarm || Boolean(bootUrl) || isStaticUi) && typeof AbortController === 'function' ? new AbortController() : null;
    const t = ac ? setTimeout(() => ac.abort(), 3_000) : undefined;
    try {
      const r = await fx(`${base}/api/mvp/plugins`, {
        credentials: 'same-origin',
        headers: { accept: 'application/json' },
        ...(ac ? { signal: ac.signal } : {}),
      });
      if (r.status === 404) sawMvp404 = true;
      if (r.status === 401 || r.status === 403) {
        const settled = cancelDirectStoreInit();
        if (t !== undefined) clearTimeout(t);
        if (hasNativeWarm || isStaticUi) {
          failCard(
            r.status === 403 && isStaticUi
              ? 'Unable to load plugin manifest (HTTP 403).'
              : 'Signed out. Connect to sign in again.',
            r.status === 403 && isStaticUi ? 'manifest_forbidden' : 'no_session',
          );
          await settled;
          return;
        }
        await askSw({ type: 'AUTH_EXPIRED' }, 120, nav);
        loc.replace(`${base}/`);
        await settled;
        return;
      }
      if (r.ok) {
        const j: unknown = await r.json();
        if (isRec(j)) {
          if (manifestMatchesShell(j, ver, mhash)) {
            sawMvp200 = true;
            mf = j;
            bootUrl = pickBoot(j, origin, pfx) || bootUrl;
          } else {
            mismatch = true;
            const nextVer = typeof j['ui_version'] === 'string' ? j['ui_version'] : '';
            const guardKey = `imp.wb.v2:${iid}:shellReload`;
            let alreadyReloaded = false;
            try {
              const ss = opts.sessionStorage ?? sessionStorage;
              alreadyReloaded = ss.getItem(guardKey) === (nextVer || '1');
              if (!alreadyReloaded) ss.setItem(guardKey, nextVer || '1');
            } catch { /* ignore storage errors */ }
            if (!alreadyReloaded) {
              const settled = cancelDirectStoreInit();
              if (t !== undefined) clearTimeout(t);
              const act = nextVer ? await askSw({ type: 'ACTIVATE_VERSION', uiVersion: nextVer }, 250, nav) : null;
              if (!act || act['ok'] !== true) await askSw({ type: 'CLEAR_CACHES' }, 200, nav);
              loc.replace(`${base}/`);
              await settled;
              return;
            }
          }
        }
      }
    } catch {
      // Offline: refuse mismatched bundles and render a calm offline card.
    } finally {
      if (t !== undefined) clearTimeout(t);
    }
  }
  const directBootResolved = await (directBootPromise ?? Promise.resolve<HeadlessDirectBoot | null>(null));
  if (!bootUrl) {
    if ((sawMvp404 || (sawMvp200 && directBootResolved !== null)) && (await mountFallbackDirectShell())) {
      return;
    }
    void cancelDirectStoreInit();
    const reason = mismatch ? 'version_mismatch' : !sess ? 'no_session' : 'not_ready';
    failCard(
      mismatch
        ? 'Cached app version does not match. Reconnect to reload.'
        : !sess
          ? 'Signed out. Connect to sign in again.'
          : 'Offline — cached app shell is not ready yet.',
      reason,
    );
    return;
  }
  if (mf) {
    w['__impBootPlugins'] = mf;
    const seededCfg = directBootResolved?.seededCfg;
    if (seededCfg) {
      const mfFeedback = readFeedbackSeed(mf as Record<string, unknown>);
      for (const [k, v] of Object.entries(mfFeedback)) {
        if (v && !seededCfg[k]) seededCfg[k] = v;
      }
    }
  }
  await loadCss(mf);
  try {
    await importMod(bootUrl);
  } catch (err) {
    void cancelDirectStoreInit();
    console.error('[imp/shell_boot] failed to import Workbench boot module:', bootUrl, err);
    failCard('Unable to load Impromptu offline. Reconnect and retry.', 'import_failed');
  }
};

if (typeof document !== 'undefined') {
  void bootStaticShell();
}
