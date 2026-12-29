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
}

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

const getNativeShellWarmHost = (explicit?: unknown): Record<string, unknown> | null => {
  const raw = explicit !== undefined
    ? explicit
    : (() => {
        try {
          return typeof window !== 'undefined' && window.top === window
            ? (window as unknown as Record<string, unknown>)['ImpHost']
            : null;
        } catch {
          return null;
        }
      })();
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

const askSw = async (msg: Record<string, unknown>, timeoutMs = 150): Promise<Record<string, unknown> | null> => {
  const sw = navigator.serviceWorker?.controller;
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

export const tryBootStaticDirectStore = async (opts: StaticDirectBootOptions): Promise<boolean> => {
  if (opts.online === false) return false;
  const ac = typeof AbortController === 'function' ? new AbortController() : null;
  const t = ac ? setTimeout(() => ac.abort(), 3_000) : undefined;
  let bootRes: { close(): void } | null = null;
  try {
    let preloadedRaw: unknown = undefined;
    if (!opts.loadDirectBoot) {
      const fx = opts.fetch ?? globalThis.fetch;
      if (typeof fx !== 'function') return false;
      const bp = opts.baseUrl.replace(/\/+$/, '');
      const r = await fx(`${bp}/config.json`, {
        credentials: 'same-origin',
        headers: { accept: 'application/json' },
        ...(ac ? { signal: ac.signal } : {}),
      }).catch(() => null);
      if (!r || !r.ok || r.status === 204) return false;
      preloadedRaw = await r.json().catch(() => null);
      if (!isRec(preloadedRaw) || !Array.isArray(preloadedRaw['stores']) || !preloadedRaw['stores'].length) {
        return false;
      }
    }
    const mod = await (opts.loadDirectBoot ? opts.loadDirectBoot() : import('./direct_store_boot.js'));
    const cfg = preloadedRaw !== undefined
      ? mod.parseStoreConfigJson(preloadedRaw)
      : await mod.loadStoreConfigJson({
          baseUrl: opts.baseUrl,
          ...(opts.fetch ? { fetch: opts.fetch } : {}),
          ...(ac ? { signal: ac.signal } : {}),
        }).catch(() => null);
    if (t !== undefined) clearTimeout(t);
    if (!cfg || !cfg.stores.length) return false;
    const res = await mod.bootAutoStoreShell({
      baseUrl: opts.baseUrl,
      ...(opts.doc ? { doc: opts.doc } : {}),
      config: cfg,
      ...(opts.fetch ? { fetch: opts.fetch } : {}),
      ...(opts.signal ? { signal: opts.signal } : {}),
    });
    bootRes = res;
    if (res.mode !== 'direct') {
      res.close();
      return false;
    }
    let unmount: (() => void) | null = null;
    if (opts.root) {
      unmount = mod.mountDirectStoreShell(opts.root, res, {
        ...(opts.doc ? { doc: opts.doc } : {}),
        autoConnect: true,
      });
      void res.refreshActiveWorkspace().catch(() => undefined);
    }
    opts.onBooted?.(() => {
      unmount?.();
      res.close();
    });
    return true;
  } catch {
    bootRes?.close();
    return false;
  } finally {
    if (t !== undefined) clearTimeout(t);
  }
};

const boot = async (): Promise<void> => {
  const d = document;
  const meta = (name: string): string =>
    d.querySelector(`meta[name="${name}"]`)?.getAttribute('content')?.trim() ?? '';
  const iid = meta('imp-instance-id') || 'default';
  const base = meta('imp-base-path').replace(/\/+$/, '');
  const ver = meta('imp-ui-build-id');
  const mhash = meta('imp-asset-manifest');
  const origin = location.origin;
  const pfx = `${base}/plugin-assets/`;

  const readSess = (): BootSession | null => {
    try {
      const raw = localStorage.getItem(`imp.wb.v2:${iid}:session`);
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

  const loadCss = (mf: PluginManifest | null): Promise<unknown> => {
    const ps: Promise<void>[] = [];
    for (const { name, href, bundle } of orderShellPluginStyles(mf, origin, base)) {
      const existing = d.querySelector<HTMLLinkElement>(`link[rel="stylesheet"][href="${CSS.escape(href)}"]`);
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

  const failCard = (msg: string, reason: string): void => {
    reportNativeShellFailed(reason, ver);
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
    b.addEventListener('click', () => location.reload());
    box.append(p, b);
    root.appendChild(box);
  };

  let probedDirect = false;
  const tryBootDirectStore = async (): Promise<boolean> => {
    if (probedDirect) return false;
    probedDirect = true;
    return tryBootStaticDirectStore({
      root: d.getElementById('imp-root'),
      baseUrl: base,
      doc: d,
      online: navigator.onLine !== false,
    });
  };

  const isStaticUi =
    (meta('imp-static-shell') === '1' && !meta('imp-instance-id'))
    || d.getElementById('imp-root')?.dataset['impStaticUi'] === '1';
  const sess = readSess();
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
  let mf = cached.manifest;
  let bootUrl = cached.bootUrl;
  let mismatch = cached.mismatch;
  if (isStaticUi || (!bootUrl && !sess)) {
    if (await tryBootDirectStore()) return;
  }
  const hasNativeWarm = getNativeShellWarmHost() !== null;
  let sawMvp404 = false;
  if (shouldFetchShellManifest({
    bootUrl,
    hasManifest: mf !== null,
    hasNativeWarm,
    online: navigator.onLine !== false,
  })) {
    const ac = (hasNativeWarm || Boolean(bootUrl)) && typeof AbortController === 'function' ? new AbortController() : null;
    const t = ac ? setTimeout(() => ac.abort(), 3_000) : undefined;
    try {
      const r = await fetch(`${base}/api/mvp/plugins`, {
        credentials: 'same-origin',
        headers: { accept: 'application/json' },
        ...(ac ? { signal: ac.signal } : {}),
      });
      if (r.status === 404) sawMvp404 = true;
      if (r.status === 401 || r.status === 403) {
        if (hasNativeWarm) {
          failCard('Signed out. Connect to sign in again.', 'no_session');
          return;
        }
        await askSw({ type: 'AUTH_EXPIRED' }, 120);
        location.replace(`${base}/`);
        return;
      }
      if (r.ok) {
        const j: unknown = await r.json();
        if (isRec(j)) {
          if (manifestMatchesShell(j, ver, mhash)) {
            mf = j;
            bootUrl = pickBoot(j, origin, pfx) || bootUrl;
          } else {
            mismatch = true;
            const nextVer = typeof j['ui_version'] === 'string' ? j['ui_version'] : '';
            const guardKey = `imp.wb.v2:${iid}:shellReload`;
            let alreadyReloaded = false;
            try {
              alreadyReloaded = sessionStorage.getItem(guardKey) === (nextVer || '1');
              if (!alreadyReloaded) sessionStorage.setItem(guardKey, nextVer || '1');
            } catch { /* ignore storage errors */ }
            if (!alreadyReloaded) {
              const act = nextVer ? await askSw({ type: 'ACTIVATE_VERSION', uiVersion: nextVer }, 250) : null;
              if (!act || act['ok'] !== true) await askSw({ type: 'CLEAR_CACHES' }, 200);
              location.replace(`${base}/`);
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
  if (!bootUrl) {
    if (sawMvp404 && (await tryBootDirectStore())) return;
    const reason = !sess ? 'no_session' : mismatch ? 'version_mismatch' : 'not_ready';
    failCard(
      !sess
        ? 'Signed out. Connect to sign in again.'
        : mismatch
          ? 'Cached app version does not match. Reconnect to reload.'
          : 'Offline — cached app shell is not ready yet.',
      reason,
    );
    return;
  }
  if (mf) {
    (window as unknown as Record<string, unknown>)['__impBootPlugins'] = mf;
  }
  await loadCss(mf);
  try {
    await import(bootUrl);
  } catch {
    failCard('Unable to load Impromptu offline. Reconnect and retry.', 'import_failed');
  }
};

if (typeof document !== 'undefined') {
  void boot();
}
