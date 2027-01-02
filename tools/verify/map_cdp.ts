// Optional live headless Chrome CDP runner for map.ts.
//
// Loaded dynamically only when `--live` or `--screenshots` is requested so
// static extraction and coverage evaluation never require Chrome or `imp`.
// Reuses existing repository helpers:
//   - clients/web/tests/craft_tier_a.ts (findChromeBin, resolveTmpParent,
//     stopChromeAndCleanProfile, connectCdp)
//   - tools/verify/_visual_checks.py emit-plugins
//   - tools/verify/visual_matrix_seed.mjs (createSeededApi,
//     buildDeterministicClockScript, buildSeedDrafts, waitForVisualSettle)
//
// Supports three host modes:
//   - `seeded` (default): deterministic loopback server serving all compiled
//     HEAD Workbench & plugin UI bundles with populated seed data (matches
//     clients/web/tests/surface_crawler_cdp.test.ts; zero Rust compile).
//   - `imp`: boots a real `imp serve ui` binary in an isolated temp directory
//     (matches clients/web/tests/pillar3_fsl_cdp.test.ts).
//   - `url`: connects to an already-running server URL.
//
// Runtime: Node.js >= 22.18 (native erasable TypeScript).

import {type ChildProcess, execFileSync, spawn} from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import {rm} from 'node:fs/promises';
import {
  createServer as createHttpServer,
  type IncomingMessage,
  type Server,
  type ServerResponse,
} from 'node:http';
import {type AddressInfo, createServer as createNetServer} from 'node:net';
import {delimiter, extname, join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

import {
  type ActionEntry,
  cmpStr,
  type LiveCrawlReport,
  type LiveDomElement,
  type LiveViewSummary,
  type MapReport,
  type ModalEntry,
  slugify,
  type ViewEntry,
} from './map_extract.ts';

/** Server hosting mode used for --live and --screenshots CDP runs. */
export type LiveMode = 'seeded' | 'imp' | 'url';

/** Browser viewport dimensions and mobile emulation flag. */
export interface ViewportSpec {
  readonly name: string;
  readonly width: number;
  readonly height: number;
  readonly mobile: boolean;
}

/** Metadata for one captured view or modal screenshot. */
export interface ScreenshotEntry {
  readonly id: string;
  readonly kind: 'view' | 'modal';
  readonly name: string;
  readonly label: string;
  readonly package: string;
  readonly viewport: string;
  readonly width: number;
  readonly height: number;
  readonly scheme: 'dark' | 'light';
  readonly file: string;
  readonly bytes: number;
  readonly source: string;
  readonly error?: string;
}

/** Summary manifest and gallery path produced by --screenshots. */
export interface ScreenshotReport {
  readonly schema_version: number;
  readonly mode: LiveMode;
  readonly scheme: 'dark' | 'light';
  readonly viewports: readonly string[];
  readonly out_dir: string;
  readonly gallery: string;
  readonly shots: readonly ScreenshotEntry[];
}

/** Options controlling live CDP DOM crawling and screenshot capture. */
export interface CdpRunOptions {
  readonly repoRoot: string;
  readonly map: MapReport;
  readonly mode?: LiveMode;
  readonly impBin?: string;
  readonly baseUrl?: string;
  readonly filter?: string;
  readonly viewports?: readonly ViewportSpec[];
  readonly scheme?: 'dark' | 'light';
  readonly doLive: boolean;
  readonly screenshotOutDir?: string;
  readonly timeoutMs?: number;
}

/** Updated map and optional screenshot report from a CDP run. */
export interface CdpRunResult {
  readonly map: MapReport;
  readonly screenshots?: ScreenshotReport;
}

/** Minimal CDP client returned by craft_tier_a.ts. */
export interface CdpClient {
  send<T = Record<string, unknown>>(
    method: string,
    params?: Record<string, unknown>,
  ): Promise<T>;
  eval<T>(expression: string): Promise<T>;
  setMedia(
    features: ReadonlyArray<{readonly name: string; readonly value: string}>,
  ): Promise<void>;
  close(): void;
}

/** Chrome lifecycle helpers reused from craft_tier_a.ts. */
export interface CraftTierAModule {
  findChromeBin(): string | null;
  resolveTmpParent(): string;
  stopChromeAndCleanProfile(
    chrome: ChildProcess | null | undefined,
    profileDir: string | null | undefined,
  ): Promise<void>;
  connectCdp(wsUrl: string): Promise<CdpClient>;
}

interface DiscoveredPlugin {
  readonly name: string;
  readonly pkgDir: string;
  readonly manifestEntry: Record<string, unknown>;
  readonly pages: ReadonlyArray<{readonly id: string; readonly mode: string}>;
}

interface SeedDraft {
  readonly key: string;
  readonly text: string;
  readonly updatedMs: number;
  readonly origin: string;
}

interface SeededApiModule {
  readonly VISUAL_MATRIX_EPOCH_MS: number;
  readonly VISUAL_MATRIX_TIMEZONE: string;
  readonly VISUAL_MATRIX_LOCALE: string;
  buildDeterministicClockScript(): string;
  waitForVisualSettle: (root: unknown, opts?: Record<string, unknown>) => Promise<void>;
  buildSeedDrafts(now?: number): readonly SeedDraft[];
  createSeededApi(options: Record<string, unknown>): {
    readonly sseHello: Record<string, unknown>;
    isSsePath(path: string): boolean;
    handle(
      path: string,
      method: string,
      body: unknown,
      params: URLSearchParams,
    ): {
      status: number;
      contentType?: string;
      headers?: Record<string, string>;
      payload: unknown;
    } | null;
  };
}

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
};

/** Default desktop (1280x800) and mobile (390x844) capture viewports. */
export const DEFAULT_SCREENSHOT_VIEWPORTS: readonly ViewportSpec[] = [
  {name: '1280x800', width: 1280, height: 800, mobile: false},
  {name: '390x844', width: 390, height: 844, mobile: true},
];

/** Parses a comma-separated `WxH` viewport list (e.g. `1280x800,390x844`). */
export function parseViewports(raw: string | undefined): readonly ViewportSpec[] {
  const spec = raw?.trim();
  if (!spec) return DEFAULT_SCREENSHOT_VIEWPORTS;
  const tokens = spec.split(',').map((s) => s.trim()).filter(Boolean);
  if (tokens.length === 0) {
    throw new Error(`--viewports must not be empty: ${JSON.stringify(raw)}`);
  }
  return tokens.map((tok) => {
    const m = /^(\d{2,5})[xX](\d{2,5})$/.exec(tok);
    if (!m) throw new Error(`Invalid viewport '${tok}' (expected WxH, e.g. 1280x800)`);
    const width = Number(m[1]!);
    const height = Number(m[2]!);
    if (width < 100 || height < 100) {
      throw new Error(`Invalid viewport dimensions '${tok}' (expected >= 100px)`);
    }
    return {name: `${width}x${height}`, width, height, mobile: width <= 600 || height <= 500};
  });
}

/** Allocates a free loopback port. */
export function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.listen(0, '127.0.0.1', () => {
      const addr = s.address() as AddressInfo | null;
      if (!addr) {
        s.close();
        rej(new Error('Failed to allocate loopback port'));
        return;
      }
      s.close((err) => (err ? rej(err) : res(addr.port)));
    });
    s.on('error', rej);
  });
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res) => {
    const chunks: Uint8Array[] = [];
    req.on('data', (c: Uint8Array) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', () => res(''));
  });
}

export function resolveImpBin(repoRoot: string, explicit?: string): string {
  if (explicit?.trim()) {
    const p = resolve(explicit.trim());
    if (!existsSync(p)) throw new Error(`--imp-bin not found: ${explicit}`);
    return p;
  }
  const home = process.env['HOME'] ?? '';
  const cands = [
    process.env['IMP_BIN']?.trim(),
    join(repoRoot, 'target', 'debug', 'imp'),
    join(repoRoot, 'target', 'release', 'imp'),
    home ? join(home, '.cargo', 'bin', 'imp') : '',
  ];
  for (const c of cands) {
    if (c && existsSync(c)) return c;
  }
  for (const dir of (process.env['PATH'] ?? '').split(delimiter)) {
    if (!dir) continue;
    const p = join(dir, 'imp');
    if (existsSync(p)) return p;
  }
  throw new Error('Unable to locate `imp` binary (pass --imp-bin or set IMP_BIN)');
}

/** Optional seams used by the interactive explorer on the seeded host. */
export interface SeededHostHooks {
  /** Returns replacement JS for a compiled `dist/*.js` file (source-mapped). */
  readonly sourceJs?: (distFile: string, urlPath: string) => string | null;
  /** Observes every API response the seeded host sends. */
  readonly onApi?: (method: string, path: string, status: number, mapped: boolean) => void;
}

/** Running UI host plus the deterministic page hooks it needs. */
export interface StartedHost {
  readonly mode: LiveMode;
  readonly origin: string;
  readonly clockScript?: string;
  readonly timezone?: string;
  readonly locale?: string;
  readonly seedDrafts?: readonly SeedDraft[];
  readonly settleFnSrc?: string;
  close(): Promise<void>;
}

/** Starts the deterministic loopback host serving HEAD UI bundles. */
export async function startSeededHost(
  repoRoot: string,
  scheme: 'dark' | 'light',
  hooks: SeededHostHooks = {},
): Promise<StartedHost> {
  const uiDir = resolve(repoRoot, 'clients', 'web');
  const manifestPath = join(uiDir, 'dist', 'asset_manifest.json');
  if (!existsSync(manifestPath)) {
    throw new Error(
      `Missing ${manifestPath}; run ./clients/web/scripts/build_frontend.sh or pass --url / --imp-bin`,
    );
  }
  const assetManifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as {
    asset_manifest_hash?: string;
  };
  const sha =
    assetManifest.asset_manifest_hash && /^[0-9a-f]{16}$/.test(assetManifest.asset_manifest_hash)
      ? assetManifest.asset_manifest_hash
      : '0123456789abcdef';

  const pyBin = process.env['PYTHON3_BIN']?.trim() || 'python3';
  const visualChecksPy = join(repoRoot, 'tools', 'verify', '_visual_checks.py');
  const plugins = JSON.parse(
    execFileSync(pyBin, [visualChecksPy, 'emit-plugins', '--root', repoRoot, '--sha', sha], {
      encoding: 'utf8',
    }),
  ) as DiscoveredPlugin[];

  const seedPath = join(repoRoot, 'tools', 'verify', 'visual_matrix_seed.mjs');
  const seedMod = (await import(pathToFileURL(seedPath).href)) as SeededApiModule;
  const pluginByName = new Map(plugins.map((p) => [p.name, p]));
  const mvpManifest = {
    ok: true,
    ui_version: 'map-v1',
    asset_manifest_hash: sha,
    user_name: 'tester',
    viewer_principal: 'human:tester',
    auth_required: false,
    feedback_destination: true,
    disabled: [],
    enabled: plugins.map((p) => p.manifestEntry),
  };

  const compCss = readdirSync(join(uiDir, 'components'))
    .filter((f) => f.endsWith('.css'))
    .sort(cmpStr);
  const wbCss = ['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'];
  const importMap = {
    imports: {
      '@imp/theme': `/assets/${sha}/ui/theme/index.js`,
      '@imp/theme/': `/assets/${sha}/ui/theme/`,
      '@imp/core/': `/assets/${sha}/ui/core/`,
      '@imp/components/': `/assets/${sha}/ui/components/`,
    },
  };
  const html = `<!doctype html>
<html lang="en" data-theme="default" data-scheme="${scheme}" style="color-scheme: ${scheme};">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="imp-ui-build-id" content="map-v1">
  <meta name="imp-asset-manifest" content="${sha}">
  <meta name="imp-instance-id" content="map-inst">
  <meta name="imp-user-name" content="tester">
  <meta name="imp-viewer-principal" content="human:tester">
  <meta name="imp-feedback-enabled" content="1">
  <title>Impromptu Map</title>
  <link rel="stylesheet" href="/assets/${sha}/ui/theme.css">
  <link rel="stylesheet" href="/assets/${sha}/ui/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="/assets/${sha}/ui/theme/themes/terminal-one-dark.css">
  <link rel="stylesheet" href="/assets/${sha}/ui/boot.css">
  ${compCss.map((c) => `<link rel="stylesheet" href="/assets/${sha}/ui/components/${c}">`).join('\n  ')}
  ${wbCss.map((c) => `<link rel="stylesheet" href="/plugin-assets/workbench/${sha}/ui/${c}.css">`).join('\n  ')}
  <script type="importmap">${JSON.stringify(importMap).replace(/</g, '\\u003c')}</script>
  <script type="application/json" id="imp-mvp-plugins">${JSON.stringify(mvpManifest).replace(/</g, '\\u003c')}</script>
</head>
<body>
  <div id="imp-root"></div>
  <script type="module" src="/plugin-assets/workbench/${sha}/ui/dist/boot.js"></script>
</body>
</html>`;

  const port = await allocPort();
  const origin = `http://127.0.0.1:${port}`;
  const seededApi = seedMod.createSeededApi({
    sha,
    mvpManifest,
    now: seedMod.VISUAL_MATRIX_EPOCH_MS,
    uiVersion: 'map-v1',
    instanceId: 'map-inst',
    frameAssetBase: `${origin}/assets/${sha}/ui`,
    frameComputerUiBase: `${origin}/plugin-assets/computer/${sha}/ui`,
    frameUrlPrefix: '',
    getScheme: () => scheme,
  });

  const sseClients = new Set<ServerResponse>();
  const cors = {'access-control-allow-origin': '*'};
  const uiAssetRe = new RegExp(`^/assets/${sha}/ui/(theme|core|components|shell)/(.+)$`);
  const srv: Server = createHttpServer((req, res) => {
    void (async () => {
      const u = new URL(req.url ?? '/', origin);
      const p = u.pathname;
      const method = (req.method ?? 'GET').toUpperCase();
      if (p === '/' || p === '/index.html') {
        res.writeHead(200, {'content-type': MIME['.html']!, 'cache-control': 'no-store'});
        res.end(html);
        return;
      }
      if (p === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      if (p === '/sw.js') {
        res.writeHead(200, {'content-type': MIME['.js']!, 'cache-control': 'no-store'});
        res.end('// no-op service worker for deterministic map crawl\n');
        return;
      }
      if (p === '/config.json') {
        res.writeHead(200, {'content-type': MIME['.json']!, 'cache-control': 'no-store'});
        res.end(JSON.stringify({stores: []}));
        return;
      }
      const apiPath = p.replace(/^\/stores\/[a-z0-9][a-z0-9_-]{0,31}(?=\/api\/v1\/)/, '');
      if (seededApi.isSsePath(p)) {
        res.writeHead(200, {
          'content-type': 'text/event-stream',
          'cache-control': 'no-store',
          connection: 'keep-alive',
          ...cors,
        });
        if (p === '/api/events' || apiPath === '/api/v1/events') {
          res.write(`event: hello\ndata: ${JSON.stringify(seededApi.sseHello)}\n\n`);
        } else {
          res.write(': ok\n\n');
        }
        sseClients.add(res);
        req.on('close', () => sseClients.delete(res));
        return;
      }
      if (apiPath.startsWith('/api/') || p.startsWith(`/plugin-assets/computer/${sha}/live/`)) {
        const rawBody = method === 'GET' || method === 'HEAD' ? '' : await readBody(req);
        let parsed: unknown = {};
        if (rawBody) {
          try {
            parsed = JSON.parse(rawBody);
          } catch {
            parsed = {};
          }
        }
        const hit = seededApi.handle(p, method, parsed, u.searchParams);
        hooks.onApi?.(method, apiPath, hit?.status ?? 404, hit !== null);
        if (hit) {
          res.writeHead(hit.status, {
            'content-type': hit.contentType ?? MIME['.json']!,
            'cache-control': 'no-store',
            ...cors,
            ...(hit.headers ?? {}),
          });
          res.end(typeof hit.payload === 'string' ? hit.payload : JSON.stringify(hit.payload));
          return;
        }
        res.writeHead(404, {'content-type': MIME['.json']!, ...cors});
        res.end(JSON.stringify({error: `unmapped API ${method} ${p}`}));
        return;
      }
      if (
        p === `/assets/${sha}/ui/theme.css` ||
        p === `/assets/${sha}/ui/boot.css` ||
        p === `/assets/${sha}/ui/boot.js`
      ) {
        const fp = join(uiDir, 'dist', p.slice(`/assets/${sha}/ui/`.length));
        if (existsSync(fp)) {
          res.writeHead(200, {
            'content-type': MIME[extname(fp)] ?? 'application/octet-stream',
            ...cors,
          });
          res.end(readFileSync(fp));
          return;
        }
      }
      const uiM = uiAssetRe.exec(p);
      if (uiM && !uiM[2]!.includes('..')) {
        const dir = uiM[1]!;
        let sub = uiM[2]!;
        if (sub.endsWith('.css')) {
          const fp = resolve(uiDir, dir, sub);
          if (fp.startsWith(`${uiDir}/`) && existsSync(fp) && statSync(fp).isFile()) {
            res.writeHead(200, {'content-type': MIME['.css']!, ...cors});
            res.end(readFileSync(fp));
            return;
          }
        } else {
          if (!sub.endsWith('.js')) sub += '.js';
          const slash = sub.lastIndexOf('/');
          const cands = [
            resolve(uiDir, dir, 'dist', sub),
            ...(slash >= 0
              ? [resolve(uiDir, dir, sub.slice(0, slash), 'dist', sub.slice(slash + 1))]
              : []),
          ];
          const fp = cands.find(
            (c) => c.startsWith(`${uiDir}/`) && existsSync(c) && statSync(c).isFile(),
          );
          if (fp) {
            res.writeHead(200, {'content-type': MIME['.js']!, ...cors});
            res.end(hooks.sourceJs?.(fp, p) ?? readFileSync(fp));
            return;
          }
        }
      }
      const plugM = /^\/plugin-assets\/([a-z0-9_-]+)\/[0-9a-f]{16}\/(ui\/.+)$/.exec(p);
      if (plugM && !plugM[2]!.includes('..')) {
        const plug = pluginByName.get(plugM[1]!);
        if (plug) {
          let rel = plugM[2]!;
          let fp = resolve(plug.pkgDir, rel);
          if (!existsSync(fp) && !extname(rel)) {
            rel += '.js';
            fp = resolve(plug.pkgDir, rel);
          }
          if (fp.startsWith(`${plug.pkgDir}/`) && existsSync(fp) && statSync(fp).isFile()) {
            res.writeHead(200, {
              'content-type': MIME[extname(fp)] ?? 'application/octet-stream',
              ...cors,
            });
            res.end((fp.endsWith('.js') ? hooks.sourceJs?.(fp, p) : null) ?? readFileSync(fp));
            return;
          }
        }
      }
      res.writeHead(404, {'content-type': 'text/plain; charset=utf-8'});
      res.end(`not found: ${p}`);
    })().catch((err: unknown) => {
      if (!res.headersSent) res.writeHead(500, {'content-type': 'text/plain; charset=utf-8'});
      if (!res.writableEnded) res.end(String(err));
    });
  });

  await new Promise<void>((res) => srv.listen(port, '127.0.0.1', res));
  return {
    mode: 'seeded',
    origin,
    clockScript: seedMod.buildDeterministicClockScript(),
    timezone: seedMod.VISUAL_MATRIX_TIMEZONE,
    locale: seedMod.VISUAL_MATRIX_LOCALE,
    seedDrafts: seedMod.buildSeedDrafts(seedMod.VISUAL_MATRIX_EPOCH_MS),
    settleFnSrc: seedMod.waitForVisualSettle.toString(),
    close: async () => {
      for (const c of sseClients) {
        try {
          c.end();
        } catch {
          // Ignore closed SSE socket.
        }
      }
      sseClients.clear();
      srv.closeAllConnections?.();
      await new Promise<void>((res) => srv.close(() => res()));
    },
  };
}

async function startImpHost(
  repoRoot: string,
  impBin: string,
  tmpParent: string,
  stopProc: CraftTierAModule['stopChromeAndCleanProfile'],
): Promise<StartedHost> {
  const port = await allocPort();
  const origin = `http://127.0.0.1:${port}`;
  const tmp = mkdtempSync(join(tmpParent, 'imp-map-srv-'));
  for (const d of ['data', 'home', 'xdg', 'state']) {
    mkdirSync(join(tmp, d), {recursive: true});
  }
  const cfg = join(tmp, 'xdg', 'config.toml');
  writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\n', {mode: 0o600});
  const env: NodeJS.ProcessEnv = {...process.env};
  for (const k of Object.keys(env)) {
    if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
  }
  Object.assign(env, {
    HOME: join(tmp, 'home'),
    XDG_CONFIG_HOME: join(tmp, 'xdg'),
    XDG_STATE_HOME: join(tmp, 'state'),
    XDG_DATA_HOME: join(tmp, 'data'),
    IMP_REPO_ROOT: repoRoot,
    IMP_UI_ASSETS_ROOT: repoRoot,
    IMP_STORE_NO_DAEMON: '1',
  });
  const proc = spawn(
    impBin,
    [
      'serve',
      'ui',
      '--config',
      cfg,
      '--state',
      join(tmp, 'data', 'store.db'),
      '--bind',
      '127.0.0.1',
      '--port',
      String(port),
      '--no-auth',
      '--no-hot-reload',
    ],
    {cwd: repoRoot, env, stdio: ['ignore', 'ignore', 'pipe']},
  );
  let spawnErr: Error | null = null;
  proc.on('error', (err: Error) => {
    spawnErr = err;
  });
  let stderrTail = '';
  proc.stderr?.on('data', (chunk: Uint8Array) => {
    stderrTail = (stderrTail + Buffer.from(chunk).toString('utf8')).slice(-512);
  });
  let ready = false;
  for (let i = 0; i < 150 && !ready; i += 1) {
    if (spawnErr !== null || proc.exitCode !== null) break;
    try {
      ready = (await fetch(`${origin}/readyz`)).ok;
    } catch {
      // Wait for server readiness.
    }
    if (!ready) await new Promise((r) => setTimeout(r, 100));
  }
  if (!ready) {
    const exitCode = proc.exitCode;
    try {
      if (proc.pid !== undefined) await stopProc(proc, null);
    } finally {
      await rm(tmp, {recursive: true, force: true});
    }
    if (spawnErr !== null) {
      throw new Error(`Failed to spawn '${impBin} serve ui': ${(spawnErr as Error).message}`);
    }
    const detail = stderrTail.trim() ? `: ${stderrTail.trim()}` : '';
    if (exitCode !== null) {
      throw new Error(`'${impBin} serve ui' exited early with code ${exitCode}${detail}`);
    }
    throw new Error(`Timed out waiting for '${impBin} serve ui' at ${origin}/readyz${detail}`);
  }
  return {
    mode: 'imp',
    origin,
    close: async () => {
      await stopProc(proc, tmp);
    },
  };
}

/** Matches one live DOM element against static actions or modals. */
export function matchLiveElementToStatic(
  el: Omit<LiveDomElement, 'matched_static_id'>,
  viewPkg: string,
  actions: readonly ActionEntry[],
  modals: readonly ModalEntry[],
): string | null {
  const pool: ReadonlyArray<ActionEntry | ModalEntry> = el.is_modal ? modals : actions;
  const preferred = pool.filter(
    (s) => s.package === viewPkg || s.package === 'workbench' || s.package === 'clients/web',
  );
  const candidates = preferred.length > 0 ? preferred : pool;

  const byAttr = (
    fn: (s: ActionEntry | ModalEntry) => boolean,
  ): string | null => {
    const hit = candidates.find(fn);
    return hit ? hit.id : null;
  };

  if (el.imp_id) {
    const h = byAttr((s) => s.selectors?.imp_id === el.imp_id);
    if (h) return h;
  }
  if (el.testid) {
    const h = byAttr((s) => s.selectors?.testid === el.testid);
    if (h) return h;
  }
  if (el.action) {
    const h = byAttr(
      (s) =>
        s.selectors?.action === el.action ||
        (s.kind === 'action' && s.action_name === el.action),
    );
    if (h) return h;
  }
  if (el.part) {
    const h = byAttr((s) => s.selectors?.part === el.part);
    if (h) return h;
  }
  if (el.id) {
    const h = byAttr((s) => s.selectors?.id === el.id);
    if (h) return h;
  }
  if (el.aria_label) {
    const h = byAttr(
      (s) => s.selectors?.aria_label === el.aria_label || s.label === el.aria_label,
    );
    if (h) return h;
  }
  if (el.label) {
    const norm = el.label.trim().toLowerCase();
    const h = byAttr(
      (s) =>
        (s.tag === el.tag || !s.tag) && s.label.trim().toLowerCase() === norm,
    );
    if (h) return h;
  }
  for (const cls of el.classes) {
    if (cls.length < 6 || !cls.includes('-')) continue;
    const h = byAttr((s) => s.tag === el.tag && Boolean(s.selectors?.classes?.includes(cls)));
    if (h) return h;
  }
  return null;
}

/** Escapes text for safe insertion into generated HTML. */
export function escapeHtml(raw: string): string {
  return raw
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

/** Renders a self-contained, browsable `index.html` screenshot gallery. */
export function renderScreenshotGalleryHtml(report: ScreenshotReport): string {
  const cards = report.shots
    .map((s) => {
      const meta = `${s.kind} · ${s.package} · ${s.viewport} · ${s.scheme}`;
      const body = s.error
        ? `<div class="err">Capture failed: ${escapeHtml(s.error)}</div>`
        : `<a href="${escapeHtml(s.file)}" target="_blank" rel="noopener"><img loading="lazy" src="${escapeHtml(s.file)}" alt="${escapeHtml(`${s.label} (${s.viewport})`)}"></a>`;
      return `<article class="card" data-vp="${escapeHtml(s.viewport)}" data-kind="${escapeHtml(s.kind)}" data-q="${escapeHtml(`${s.name} ${s.label} ${s.package} ${s.kind} ${s.source}`.toLowerCase())}">
  <header>
    <strong>${escapeHtml(s.label)}</strong>
    <span class="meta">${escapeHtml(meta)}</span>
    <code>${escapeHtml(s.source)}</code>
  </header>
  ${body}
</article>`;
    })
    .join('\n');

  const vpOptions = report.viewports
    .map((vp) => `<option value="${escapeHtml(vp)}">${escapeHtml(vp)}</option>`)
    .join('');

  return `<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Map Visual Gallery</title>
  <style>
    :root {
      color-scheme: light dark;
      --bg: #f6f7f9;
      --surface: #ffffff;
      --fg: #14171f;
      --muted: #5a6270;
      --bd: #d8dce3;
      --bad: #b42318;
    }
    @media (prefers-color-scheme: dark) {
      :root {
        --bg: #0f1115;
        --surface: #171a21;
        --fg: #e8ecf2;
        --muted: #9aa3b2;
        --bd: #2a303c;
        --bad: #f97066;
      }
    }
    * { box-sizing: border-box; }
    body { margin: 0; font: 14px/1.45 system-ui, -apple-system, sans-serif; background: var(--bg); color: var(--fg); }
    .bar {
      position: sticky; top: 0; z-index: 10; display: flex; flex-wrap: wrap; gap: 10px; align-items: center;
      padding: 10px 16px; background: var(--surface); border-bottom: 1px solid var(--bd);
    }
    .bar h1 { margin: 0; font-size: 15px; font-weight: 600; margin-right: auto; }
    .bar input, .bar select {
      padding: 6px 10px; border: 1px solid var(--bd); border-radius: 6px;
      background: var(--bg); color: var(--fg); font: inherit;
    }
    .grid { display: grid; grid-template-columns: repeat(auto-fill, minmax(360px, 1fr)); gap: 14px; padding: 16px; }
    .card { background: var(--surface); border: 1px solid var(--bd); border-radius: 8px; overflow: hidden; display: flex; flex-direction: column; }
    .card[hidden] { display: none; }
    .card header { padding: 10px 12px; border-bottom: 1px solid var(--bd); display: flex; flex-direction: column; gap: 2px; }
    .meta { font-size: 12px; color: var(--muted); }
    code { font-size: 11px; color: var(--muted); word-break: break-all; }
    .card img { display: block; width: 100%; height: auto; background: #000; }
    .err { padding: 16px; color: var(--bad); font-size: 13px; }
  </style>
</head>
<body>
  <div class="bar">
    <h1>Map Gallery (${report.shots.length} captures · mode: ${escapeHtml(report.mode)})</h1>
    <input id="q" type="search" placeholder="Filter view, package, file..." aria-label="Filter captures">
    <select id="vp" aria-label="Viewport"><option value="">All viewports</option>${vpOptions}</select>
    <select id="kind" aria-label="Kind"><option value="">All kinds</option><option value="view">Views</option><option value="modal">Modals</option></select>
  </div>
  <main class="grid" id="grid">
${cards}
  </main>
  <script>
    const q = document.getElementById('q');
    const vp = document.getElementById('vp');
    const kind = document.getElementById('kind');
    const cards = Array.from(document.querySelectorAll('.card'));
    function apply() {
      const needle = q.value.trim().toLowerCase();
      const v = vp.value;
      const k = kind.value;
      for (const c of cards) {
        const ok = (!needle || c.dataset.q.includes(needle)) && (!v || c.dataset.vp === v) && (!k || c.dataset.kind === k);
        c.hidden = !ok;
      }
    }
    q.addEventListener('input', apply);
    vp.addEventListener('change', apply);
    kind.addEventListener('change', apply);
  </script>
</body>
</html>
`;
}

function matchesFilter(filter: string | undefined, fields: readonly string[]): boolean {
  const raw = filter?.trim();
  if (!raw) return true;
  const terms = raw
    .split(',')
    .map((t) => t.trim().toLowerCase())
    .filter(Boolean);
  if (terms.length === 0) return true;
  const hay = fields.join(' ').toLowerCase();
  return terms.some((t) => hay.includes(t));
}

interface MatrixViewMeta {
  readonly params?: Record<string, string>;
  readonly expectText?: string;
}

function loadMatrixMeta(repoRoot: string): Map<string, MatrixViewMeta> {
  const out = new Map<string, MatrixViewMeta>();
  const p = join(repoRoot, 'tools', 'verify', 'visual_matrix.json');
  if (!existsSync(p)) return out;
  try {
    const doc = JSON.parse(readFileSync(p, 'utf8')) as {
      views?: Array<{
        page?: string;
        detail?: boolean;
        params?: Record<string, string>;
        expect_text?: string;
      }>;
    };
    for (const v of doc.views ?? []) {
      if (v.page && !v.detail) {
        out.set(v.page, {
          ...(v.params && Object.keys(v.params).length > 0 ? {params: v.params} : {}),
          ...(v.expect_text ? {expectText: v.expect_text} : {}),
        });
      }
    }
  } catch {
    // Optional metadata only.
  }
  return out;
}

/** In-page script body walking visible/focusable elements including Shadow DOM. */
export const DOM_CRAWL_SCRIPT = `
  const INTERACTIVE = new Set([
    'imp-button','button','imp-input','input','imp-textarea','textarea',
    'imp-select','select','imp-switch','imp-checkbox','imp-disclosure',
    'details','summary','imp-tabs','imp-chip','imp-filter-box','imp-composer',
    'imp-omnibox','imp-voice-recorder','a'
  ]);
  const MODALS = new Set([
    'imp-modal','imp-dialog','dialog','imp-confirm-gate',
    'imp-drawer','imp-sheet','imp-popover','imp-menu'
  ]);
  const ROLES = new Set([
    'button','switch','checkbox','menuitem','menuitemcheckbox',
    'menuitemradio','link','tab','combobox','slider','radio'
  ]);
  const MODAL_ROLES = new Set(['dialog','alertdialog','menu']);
  const results = [];
  const seen = new Set();

  function isVisible(el) {
    if (el.hidden) return false;
    const st = getComputedStyle(el);
    if (st.display === 'none' || st.visibility === 'hidden') return false;
    if (st.display === 'contents') {
      return el.firstElementChild ? isVisible(el.firstElementChild) : false;
    }
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0;
  }

  function isFocusable(el) {
    if (el.hasAttribute('disabled') || el.getAttribute('aria-disabled') === 'true') return false;
    const ti = el.getAttribute('tabindex');
    if (ti !== null) return Number(ti) >= 0;
    return typeof el.tabIndex === 'number' && el.tabIndex >= 0;
  }

  function walk(root, inShadow) {
    if (!root) return;
    const nodes = root.querySelectorAll ? root.querySelectorAll('*') : [];
    for (const el of nodes) {
      if (seen.has(el)) continue;
      seen.add(el);
      const tag = el.tagName.toLowerCase();
      const role = (el.getAttribute('role') || '').toLowerCase();
      const isModal = MODALS.has(tag) || MODAL_ROLES.has(role);
      const isHiddenInput = tag === 'input' && (el.getAttribute('type') || '').toLowerCase() === 'hidden';
      const isAnchor = tag === 'a';
      const href = el.getAttribute('href') || '';
      const isCtrl = !isHiddenInput && (
        (INTERACTIVE.has(tag) && (!isAnchor || Boolean(href) || ROLES.has(role))) ||
        ROLES.has(role) ||
        el.getAttribute('tabindex') === '0'
      );
      if (isModal || isCtrl) {
        const visible = isVisible(el);
        const focusable = isFocusable(el);
        if (visible || (isModal && el.hasAttribute('open'))) {
          const aria = (el.getAttribute('aria-label') || '').trim();
          const text = (el.textContent || '').replace(/\\s+/g, ' ').trim().slice(0, 80);
          const label = aria || el.getAttribute('label') || el.getAttribute('title') || el.getAttribute('placeholder') || text;
          const classes = Array.from(el.classList || []).sort();
          results.push({
            tag,
            role,
            label: String(label || '').trim().slice(0, 80),
            id: el.id || '',
            testid: el.getAttribute('data-testid') || '',
            imp_id: el.getAttribute('data-imp-id') || '',
            action: el.getAttribute('data-action') || '',
            part: el.getAttribute('data-part') || '',
            aria_label: aria,
            href,
            classes,
            in_shadow_dom: inShadow,
            is_modal: isModal,
            visible,
            focusable,
          });
        }
      }
      if (el.shadowRoot) walk(el.shadowRoot, true);
      if (tag === 'iframe') {
        try {
          if (el.contentDocument) walk(el.contentDocument, inShadow);
        } catch {
          // Cross-origin or sandboxed iframe.
        }
      }
    }
  }
  walk(scopeRoot, false);
  return results;
`;

/** Runs `--live` Shadow-DOM augmentation and/or `--screenshots` capture. */
export async function runCdpSurface(opts: CdpRunOptions): Promise<CdpRunResult> {
  const repoRoot = resolve(opts.repoRoot);
  const craftPath = join(repoRoot, 'clients', 'web', 'tests', 'craft_tier_a.ts');
  const craft = (await import(pathToFileURL(craftPath).href)) as CraftTierAModule;
  const chromeBin = craft.findChromeBin();
  if (!chromeBin) {
    throw new Error('Headless Chrome/Chromium binary not found (set IMP_CHROME_BIN or CHROME_BIN)');
  }

  const scheme: 'dark' | 'light' = opts.scheme ?? 'dark';
  const viewports = opts.viewports ?? DEFAULT_SCREENSHOT_VIEWPORTS;
  const timeoutMs = opts.timeoutMs ?? 15_000;
  const tmpParent = craft.resolveTmpParent();
  const mode: LiveMode = opts.baseUrl
    ? 'url'
    : opts.impBin || opts.mode === 'imp'
      ? 'imp'
      : opts.mode ?? 'seeded';

  if (mode === 'url') {
    const parsed = new URL(opts.baseUrl ?? '');
    if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
      throw new Error(`--url must use http: or https:, got '${parsed.protocol}'`);
    }
  }

  const host: StartedHost =
    mode === 'url'
      ? {mode: 'url', origin: opts.baseUrl!.replace(/\/+$/, ''), close: async () => {}}
      : mode === 'imp'
        ? await startImpHost(
            repoRoot,
            resolveImpBin(repoRoot, opts.impBin),
            tmpParent,
            craft.stopChromeAndCleanProfile,
          )
        : await startSeededHost(repoRoot, scheme);

  let chrome: ChildProcess | null = null;
  let profileDir = '';
  let cdp: CdpClient | null = null;

  try {
    const cPort = await allocPort();
    profileDir = mkdtempSync(join(tmpParent, 'imp-map-cdp-'));
    chrome = spawn(
      chromeBin,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        `--remote-debugging-port=${cPort}`,
        `--user-data-dir=${profileDir}`,
        'about:blank',
      ],
      {stdio: 'ignore'},
    );

    let wsUrl = '';
    const deadline = performance.now() + 15_000;
    while (performance.now() < deadline && !wsUrl) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{
          type: string;
          webSocketDebuggerUrl?: string;
        }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch {
        // Wait for DevTools listener.
      }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    if (!wsUrl) throw new Error('Timed out waiting for Chrome DevTools WebSocket');

    cdp = await craft.connectCdp(wsUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    if (host.timezone) {
      await cdp.send('Emulation.setTimezoneOverride', {timezoneId: host.timezone}).catch(() => {});
    }
    if (host.locale) {
      await cdp.send('Emulation.setLocaleOverride', {locale: host.locale}).catch(() => {});
    }
    if (host.clockScript) {
      await cdp.send('Page.addScriptToEvaluateOnNewDocument', {source: host.clockScript});
    }
    await cdp.setMedia([{name: 'prefers-color-scheme', value: scheme}]);

    const initialVp = viewports[0] ?? DEFAULT_SCREENSHOT_VIEWPORTS[0]!;
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: initialVp.width,
      height: initialVp.height,
      deviceScaleFactor: 1,
      mobile: initialVp.mobile,
    });

    const waitFor = async (expr: string, label: string, ms = timeoutMs): Promise<void> => {
      const ok = await cdp!.eval<boolean>(`(async () => {
        const end = performance.now() + ${ms};
        while (performance.now() < end) {
          if (${expr}) return true;
          await new Promise((r) => setTimeout(r, 40));
        }
        return false;
      })()`);
      if (!ok) throw new Error(`Timed out waiting for ${label}`);
    };

    await cdp.send('Page.navigate', {url: `${host.origin}/`});
    await waitFor(
      'Boolean(window.__impWorkbench && window.__impWorkbench.pages?.peek?.().length > 0)',
      'Workbench boot',
      timeoutMs,
    );

    if (host.seedDrafts && host.seedDrafts.length > 0) {
      await cdp.eval(`(() => {
        const wb = window.__impWorkbench;
        for (const d of ${JSON.stringify(host.seedDrafts)}) {
          wb.drafts?.set?.(d.key, {
            text: d.text, attachments: [], selectionStart: 0, selectionEnd: 0,
            updatedMs: d.updatedMs, origin: d.origin,
          });
        }
      })()`);
    }

    const pageViews: ViewEntry[] = opts.map.views
      .filter((v) => v.subtype === 'page')
      .filter((v) => matchesFilter(opts.filter, [v.id, v.name, v.label, v.package, v.file]))
      .sort((a, b) => cmpStr(a.name, b.name));

    const matrixMeta = loadMatrixMeta(repoRoot);

    const navigateToView = async (v: ViewEntry): Promise<void> => {
      const meta = matrixMeta.get(v.name);
      const params = meta?.params ?? null;
      await cdp!.eval(`(() => {
        const wb = window.__impWorkbench;
        wb.closeDetail?.();
        const p = ${JSON.stringify(params)};
        if (p) wb.navigateView(${JSON.stringify(v.name)}, p);
        else wb.navigateView(${JSON.stringify(v.name)});
      })()`);
      await waitFor(
        `(() => {
          const wb = window.__impWorkbench;
          if (!wb || wb.view.peek() !== ${JSON.stringify(v.name)}) return false;
          const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(v.name)}) + ']');
          if (!root || root.hidden) return false;
          if (${JSON.stringify(v.mode ?? 'module')} === 'frame') {
            return Boolean(root.querySelector('imp-frame, iframe, imp-state-card'));
          }
          const slot = root.querySelector('[data-widget-slot]');
          return slot ? slot.childElementCount > 0 : root.childElementCount > 0;
        })()`,
        `view '${v.name}' mount`,
        timeoutMs,
      );
      if (mode === 'seeded' && meta?.expectText && (v.mode ?? 'module') !== 'frame') {
        await waitFor(
          `(() => {
            const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(v.name)}) + ']');
            const txt = (root?.textContent || '').toLowerCase();
            return txt.includes(${JSON.stringify(meta.expectText.toLowerCase())});
          })()`,
          `view '${v.name}' seeded content`,
          Math.min(timeoutMs, 4_000),
        ).catch(() => {});
      }
      if (host.settleFnSrc) {
        await cdp!.eval(`(async () => {
          const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(v.name)}) + ']') || document.body;
          await (${host.settleFnSrc})(root, { timeoutMs: 1500 });
        })()`);
      } else {
        await new Promise((r) => setTimeout(r, 300));
      }
    };

    let updatedMap = opts.map;

    if (opts.doLive) {
      const liveVp = DEFAULT_SCREENSHOT_VIEWPORTS[0]!;
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: liveVp.width,
        height: liveVp.height,
        deviceScaleFactor: 1,
        mobile: liveVp.mobile,
      });
      const verifiedViewsById = new Map<string, Set<string>>();
      const runtimeOnly: LiveDomElement[] = [];
      const summaries: LiveViewSummary[] = [];
      let totalLive = 0;
      let totalMatched = 0;

      for (const v of pageViews) {
        try {
          await navigateToView(v);
          const raw = await cdp.eval<Array<Omit<LiveDomElement, 'view' | 'matched_static_id'>>>(
            `(() => {
              const scopeRoot = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(v.name)}) + ']') || document.body;
              ${DOM_CRAWL_SCRIPT}
            })()`,
          );
          let matched = 0;
          let shadow = 0;
          let modalsObs = 0;
          let rtCount = 0;
          const seenRt = new Set<string>();
          for (const item of raw) {
            if (item.in_shadow_dom) shadow += 1;
            if (item.is_modal) modalsObs += 1;
            const withView = {...item, view: v.name};
            const staticId = matchLiveElementToStatic(
              withView,
              v.package,
              opts.map.actions,
              opts.map.modals,
            );
            if (staticId) {
              matched += 1;
              const set = verifiedViewsById.get(staticId) ?? new Set<string>();
              set.add(v.name);
              verifiedViewsById.set(staticId, set);
            } else {
              const dedupKey = `${v.name}|${item.tag}|${item.role}|${item.id}|${item.part}|${item.action}|${item.label}`;
              if (!seenRt.has(dedupKey)) {
                seenRt.add(dedupKey);
                rtCount += 1;
                runtimeOnly.push({...withView, matched_static_id: null});
              }
            }
          }
          totalLive += raw.length;
          totalMatched += matched;
          const vSet = verifiedViewsById.get(v.id) ?? new Set<string>();
          vSet.add(v.name);
          verifiedViewsById.set(v.id, vSet);
          summaries.push({
            view: v.name,
            mounted: true,
            total_elements: raw.length,
            shadow_dom_elements: shadow,
            matched_elements: matched,
            runtime_only_elements: rtCount,
            modals_observed: modalsObs,
          });
        } catch (err: unknown) {
          summaries.push({
            view: v.name,
            mounted: false,
            total_elements: 0,
            shadow_dom_elements: 0,
            matched_elements: 0,
            runtime_only_elements: 0,
            modals_observed: 0,
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }

      runtimeOnly.sort(
        (a, b) =>
          cmpStr(a.view, b.view) ||
          cmpStr(a.tag, b.tag) ||
          cmpStr(a.part, b.part) ||
          cmpStr(a.action, b.action) ||
          cmpStr(a.label, b.label),
      );

      const annotate = <T extends {readonly id: string}>(items: readonly T[]): T[] =>
        items.map((it) => {
          const vs = verifiedViewsById.get(it.id);
          if (!vs) return it;
          return {...it, live_verified: true, live_views: [...vs].sort(cmpStr)};
        });

      const liveReport: LiveCrawlReport = {
        mode,
        viewport: liveVp.name,
        views_crawled: summaries,
        total_live_elements: totalLive,
        matched_live_elements: totalMatched,
        verified_static_ids: verifiedViewsById.size,
        runtime_only_count: runtimeOnly.length,
        runtime_only: runtimeOnly,
      };

      updatedMap = {
        ...opts.map,
        views: annotate(opts.map.views),
        modals: annotate(opts.map.modals),
        actions: annotate(opts.map.actions),
        live: liveReport,
      };
    }

    let screenshots: ScreenshotReport | undefined;
    if (opts.screenshotOutDir) {
      const outDir = resolve(opts.screenshotOutDir);
      mkdirSync(outDir, {recursive: true});
      const shots: ScreenshotEntry[] = [];

      const capturePng = async (fileName: string): Promise<number> => {
        const res = await cdp!.send<{data: string}>('Page.captureScreenshot', {
          format: 'png',
          fromSurface: true,
        });
        const buf = Buffer.from(res.data, 'base64');
        writeFileSync(
          join(outDir, fileName),
          new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength),
        );
        return buf.byteLength;
      };

      for (const vp of viewports) {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: vp.width,
          height: vp.height,
          deviceScaleFactor: 1,
          mobile: vp.mobile,
        });
        for (const v of pageViews) {
          const fileName = `view-${slugify(v.name).replace(/\//g, '-')}__${vp.name}.png`;
          try {
            await navigateToView(v);
            const bytes = await capturePng(fileName);
            shots.push({
              id: v.id,
              kind: 'view',
              name: v.name,
              label: v.label,
              package: v.package,
              viewport: vp.name,
              width: vp.width,
              height: vp.height,
              scheme,
              file: fileName,
              bytes,
              source: `${v.file}:${v.line}`,
            });
          } catch (err: unknown) {
            shots.push({
              id: v.id,
              kind: 'view',
              name: v.name,
              label: v.label,
              package: v.package,
              viewport: vp.name,
              width: vp.width,
              height: vp.height,
              scheme,
              file: fileName,
              bytes: 0,
              source: `${v.file}:${v.line}`,
              error: err instanceof Error ? err.message : String(err),
            });
          }
        }

        // Capture feedback modal if extracted and matched by filter.
        const feedbackModal = opts.map.modals.find(
          (m) =>
            m.file.includes('feedback') &&
            (m.subtype === 'dialog' || m.subtype === 'modal') &&
            matchesFilter(opts.filter, [m.id, 'feedback', m.label, m.package, m.file]),
        );
        if (feedbackModal) {
          const fileName = `modal-feedback__${vp.name}.png`;
          try {
            const opened = await cdp.eval<boolean>(`(async () => {
              const wb = window.__impWorkbench;
              if (wb?.commands?.run) {
                try { await wb.commands.run('workbench.feedback.open'); } catch {}
              } else if (wb?.openFeedback) {
                wb.openFeedback();
              } else {
                const btn = document.querySelector('[data-action="feedback"], [data-part="feedback-btn"], [aria-label*="feedback" i]');
                if (btn instanceof HTMLElement) btn.click();
              }
              await new Promise((r) => setTimeout(r, 250));
              return Boolean(document.querySelector('imp-dialog[open], dialog[open], [role="dialog"]'));
            })()`);
            if (opened) {
              const bytes = await capturePng(fileName);
              shots.push({
                id: feedbackModal.id,
                kind: 'modal',
                name: 'feedback',
                label: feedbackModal.label,
                package: feedbackModal.package,
                viewport: vp.name,
                width: vp.width,
                height: vp.height,
                scheme,
                file: fileName,
                bytes,
                source: `${feedbackModal.file}:${feedbackModal.line}`,
              });
              await cdp.eval(`(() => {
                document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
                for (const d of document.querySelectorAll('imp-dialog[open]')) d.removeAttribute('open');
              })()`);
            }
          } catch {
            // Skip modal capture if trigger is unavailable in this host mode.
          }
        }
      }

      shots.sort(
        (a, b) =>
          cmpStr(a.kind, b.kind) || cmpStr(a.name, b.name) || cmpStr(a.viewport, b.viewport),
      );
      const galleryPath = join(outDir, 'index.html');
      screenshots = {
        schema_version: 1,
        mode,
        scheme,
        viewports: viewports.map((v) => v.name),
        out_dir: outDir,
        gallery: galleryPath,
        shots,
      };
      writeFileSync(
        join(outDir, 'manifest.json'),
        JSON.stringify(
          {
            schema_version: 1,
            mode,
            scheme,
            viewports: screenshots.viewports,
            shots,
          },
          null,
          2,
        ) + '\n',
      );
      writeFileSync(galleryPath, renderScreenshotGalleryHtml(screenshots));
    }

    return {map: updatedMap, ...(screenshots ? {screenshots} : {})};
  } finally {
    try {
      cdp?.close();
    } catch {
      // Ignore close error.
    }
    try {
      await craft.stopChromeAndCleanProfile(chrome, profileDir || null);
    } finally {
      await host.close();
    }
  }
}
