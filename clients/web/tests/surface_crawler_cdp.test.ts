/**
 * Exhaustive manifest-driven headless Chrome CDP UI surface crawler (Layer 2).
 *
 * Discovers every registered Workbench `[[ui.pages]]` entry directly from OSS
 * `plugin.toml` / `ui/plugin.toml` manifests (zero hardcoded page list), boots
 * the real compiled Workbench shell (`packages/workbench/ui/dist/boot.js`) and
 * every plugin's real `ui/dist/` bundle + stylesheets against a deterministic
 * seeded loopback HTTP server (zero Rust compile required), and walks every
 * registered view and visible `[role="tab"]` subtab across:
 *   - `1440×900` (desktop) & `390×844` (mobile)
 *   - `dark` & `light` color schemes
 *
 * Asserts on every `(view, subtab, viewport, scheme)` cell:
 *   1. `0` console errors
 *   2. `0` uncaught page errors / unhandled rejections
 *   3. `0` HTTP `4xx` / `5xx` responses
 *   4. `0` horizontal overflow (document & active view)
 *   5. `0` floating-omnibox occlusion (`elementsFromPoint` at bottom scrolled item)
 *   6. `0` mid-word tab clipping (unclipped labels, no non-scrollable edge clip,
 *      edge-fade cue when a scrollable tablist straddles a tab, active tab visible)
 *   7. `0` `undefined` / `NaN` / `127.0.0.1` leaks in visible rendered text
 *
 * Skips cleanly ONLY when no Chrome binary exists AND `IMP_REQUIRE_CDP !== '1'`.
 */

import assert from 'node:assert/strict';
import {type ChildProcess, execFileSync, spawn} from 'node:child_process';
import {createHash} from 'node:crypto';
import {existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, writeFileSync} from 'node:fs';
import {createServer as createHttpServer, type IncomingMessage, type Server, type ServerResponse} from 'node:http';
import {type AddressInfo, createServer as createNetServer} from 'node:net';
import {dirname, extname, join, resolve} from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';
import vm from 'node:vm';

import {findChromeBin, resolveTmpParent, stopChromeAndCleanProfile} from './craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = process.env['IMP_UI_ASSETS_ROOT']?.trim()
  ? resolve(process.env['IMP_UI_ASSETS_ROOT'].trim())
  : resolve(TEST_DIR, '..', '..', '..');
const UI_DIR = resolve(REPO_ROOT, 'clients', 'web');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_BIN = findChromeBin();
const SKIP_CDP =
  !CHROME_BIN && !REQUIRE_CDP
    ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

const ASSET_MANIFEST = JSON.parse(
  readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8'),
) as { asset_manifest_hash: string; assets: Record<string, { mime: string }> };
const SHA = /^[0-9a-f]{16}$/.test(ASSET_MANIFEST.asset_manifest_hash)
  ? ASSET_MANIFEST.asset_manifest_hash
  : '0123456789abcdef';
const VISUAL_MATRIX_PATH = join(REPO_ROOT, 'tools', 'verify', 'visual_matrix.json');
const VISUAL_MATRIX_SEED_PATH = join(REPO_ROOT, 'tools', 'verify', 'visual_matrix_seed.mjs');
const VISUAL_CHECKS_PY = join(REPO_ROOT, 'tools', 'verify', '_visual_checks.py');

interface ViewportSpec {
  readonly name: string;
  readonly width: number;
  readonly height: number;
  readonly mobile: boolean;
}

function parseViewports(raw: string | undefined): readonly ViewportSpec[] {
  const spec = raw?.trim();
  if (!spec) {
    return [
      { name: '1440x900', width: 1440, height: 900, mobile: false },
      { name: '390x844', width: 390, height: 844, mobile: true },
    ];
  }
  const tokens = spec.split(',').map((s) => s.trim()).filter(Boolean);
  if (tokens.length === 0) {
    throw new Error(`IMP_CRAWLER_VIEWPORTS must not be empty: ${JSON.stringify(raw)}`);
  }
  return tokens.map((tok) => {
    const m = /^(\d{2,5})[xX](\d{2,5})$/.exec(tok);
    if (!m) {
      throw new Error(`invalid IMP_CRAWLER_VIEWPORTS entry ${JSON.stringify(tok)} (expected WxH)`);
    }
    const width = Number(m[1]!);
    const height = Number(m[2]!);
    if (width < 100 || height < 100) {
      throw new Error(`invalid IMP_CRAWLER_VIEWPORTS dimensions ${tok} (expected >= 100px)`);
    }
    return { name: `${width}x${height}`, width, height, mobile: width <= 600 || height <= 500 };
  });
}

function slugPart(raw: string): string {
  return raw.toLowerCase().replace(/[^a-z0-9._-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 64) || 'item';
}

const VIEWPORTS = parseViewports(process.env['IMP_CRAWLER_VIEWPORTS']);
const VISUAL_OUT_DIR =
  process.env['IMP_VISUAL_OUT_DIR']?.trim() || process.env['IMP_SHOTS_DIR']?.trim() || '';

const SCHEMES = ['dark', 'light'] as const;

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
};

interface DiscoveredPage {
  readonly id: string;
  readonly plugin: string;
  readonly title: string;
  readonly mode: 'module' | 'frame';
  readonly layout: string;
  readonly nav: string;
  readonly widget?: string;
  readonly frameUrl?: string;
  readonly [k: string]: unknown;
}

interface DiscoveredPlugin {
  readonly name: string;
  readonly pkgDir: string;
  readonly manifestEntry: Record<string, unknown>;
  readonly pages: readonly DiscoveredPage[];
}

interface MatrixViewSpec {
  readonly id: string;
  readonly page: string;
  readonly plugin: string;
  readonly mode: 'module' | 'frame';
  readonly title: string;
  readonly detail?: boolean;
  readonly composer: boolean;
  readonly web: boolean;
  readonly ios: boolean;
  readonly params?: Record<string, string>;
  readonly expect_text?: string;
}

interface VisualMatrixManifest {
  readonly schema_version: number;
  readonly seed_epoch_ms: number;
  readonly timezone: string;
  readonly locale: string;
  readonly views: readonly MatrixViewSpec[];
}

interface SeededApiResponse {
  readonly status: number;
  readonly contentType?: string;
  readonly headers?: Record<string, string>;
  readonly payload: unknown;
}

interface SeedDraft {
  readonly key: string;
  readonly text: string;
  readonly updatedMs: number;
  readonly origin: { view: string; params: Record<string, string> };
}

interface SeededApiModule {
  readonly VISUAL_MATRIX_EPOCH_MS: number;
  readonly VISUAL_MATRIX_TIMEZONE: string;
  readonly VISUAL_MATRIX_LOCALE: string;
  buildDeterministicClockScript(epochMs?: number, timeZone?: string, locale?: string): string;
  waitForVisualSettle: (root: unknown, opts?: Record<string, unknown>) => Promise<void>;
  extractRenderedTimestamps: (root: unknown, opts?: Record<string, unknown>) => string[];
  createSeededApi(opts: Record<string, unknown>): {
    readonly now: number;
    handle(pathname: string, method: string, body: unknown, searchParams: URLSearchParams): SeededApiResponse | null;
    isSsePath(pathname: string): boolean;
    sseHello: Record<string, unknown>;
  };
  buildSeedDrafts(now?: number): readonly SeedDraft[];
}

function loadVisualMatrix(): VisualMatrixManifest {
  return JSON.parse(readFileSync(VISUAL_MATRIX_PATH, 'utf8')) as VisualMatrixManifest;
}

function discoverPluginsFromManifests(repoRoot: string, sha: string): DiscoveredPlugin[] {
  const pyBin = process.env['PYTHON3_BIN']?.trim() || 'python3';
  const raw = execFileSync(
    pyBin,
    [VISUAL_CHECKS_PY, 'emit-plugins', '--root', repoRoot, '--sha', sha],
    { encoding: 'utf8' },
  );
  return JSON.parse(raw) as DiscoveredPlugin[];
}

function allocPort(): Promise<number> {
  return new Promise((res, rej) => {
    const s = createNetServer();
    s.listen(0, '127.0.0.1', () => {
      const a = s.address() as AddressInfo | null;
      if (!a) { s.close(); rej(new Error('failed to allocate port')); return; }
      s.close((err) => (err ? rej(err) : res(a.port)));
    });
    s.on('error', rej);
  });
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<Cdp> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void; timer: ReturnType<typeof setTimeout> }>();
  const subs = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  const failAll = (msg: string): void => {
    for (const slot of pending.values()) { clearTimeout(slot.timer); slot.rej(new Error(msg)); }
    pending.clear();
  };
  ws.addEventListener('close', () => failAll('CDP WebSocket closed'));
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const slot = pending.get(m.id);
      if (!slot) return;
      pending.delete(m.id);
      clearTimeout(slot.timer);
      if (m.error) slot.rej(new Error(m.error.message ?? 'CDP error'));
      else slot.res(m.result ?? {});
    } else if (m.method) {
      for (const fn of [...(subs.get(m.method) ?? [])]) fn(m.params ?? {});
    }
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      const timer = setTimeout(() => { if (pending.delete(id)) rej(new Error(`CDP timeout on ${method}`)); }, 30_000);
      pending.set(id, { res, rej, timer });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => {
      let set = subs.get(method);
      if (!set) { set = new Set(); subs.set(method, set); }
      set.add(fn);
      return () => { set?.delete(fn); };
    },
    close: () => { failAll('CDP closed'); ws.close(); },
  };
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((res) => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => res(Buffer.concat(chunks).toString('utf8')));
    req.on('error', () => res(''));
  });
}

interface CellAudit {
  readonly docOverflowPx: number;
  readonly viewOverflowPx: number;
  readonly viewRightBleedPx: number;
  readonly occlusions: readonly string[];
  readonly scrollersChecked: number;
  readonly clippedTabs: readonly string[];
  readonly textLeaks: readonly string[];
}

interface CellReport {
  readonly view_id: string;
  readonly view: string;
  readonly plugin: string;
  readonly route: string;
  readonly settle_ms: number;
  readonly subtab: string;
  readonly viewport: string;
  readonly theme: string;
  readonly passed: boolean;
  readonly geometry: CellAudit | null;
  readonly console_errors: readonly string[];
  readonly page_errors: readonly string[];
  readonly http_errors: readonly string[];
  readonly failures: readonly string[];
  readonly screenshot: string | null;
}

describe('visual matrix deterministic clock & settle contract', () => {
  it('pins seed epoch, Date/Intl defaults, and keeps settle bounded without Chrome', async () => {
    const matrix = loadVisualMatrix();
    const seedMod = (await import(pathToFileURL(VISUAL_MATRIX_SEED_PATH).href)) as SeededApiModule;
    assert.equal(seedMod.VISUAL_MATRIX_EPOCH_MS, matrix.seed_epoch_ms);
    assert.equal(seedMod.VISUAL_MATRIX_TIMEZONE, matrix.timezone);
    assert.equal(seedMod.VISUAL_MATRIX_LOCALE, matrix.locale);
    const defaultApi = seedMod.createSeededApi({ sha: SHA, mvpManifest: { enabled: [] } });
    assert.equal(defaultApi.now, seedMod.VISUAL_MATRIX_EPOCH_MS);
    assert.deepEqual(seedMod.buildSeedDrafts(), seedMod.buildSeedDrafts(seedMod.VISUAL_MATRIX_EPOCH_MS));

    // Exercise the extracted BEGIN/END clock shim in a fresh VM realm (twice for idempotency).
    const rawSeed = readFileSync(VISUAL_MATRIX_SEED_PATH, 'utf8');
    const startTag = '// BEGIN_VISUAL_MATRIX_CLOCK_SHIM';
    const endTag = '// END_VISUAL_MATRIX_CLOCK_SHIM';
    const sIdx = rawSeed.indexOf(startTag);
    const eIdx = rawSeed.indexOf(endTag);
    assert.ok(sIdx >= 0 && eIdx > sIdx, 'missing clock shim markers in visual_matrix_seed.mjs');
    const extracted = rawSeed.slice(sIdx + startTag.length, eIdx).trim();
    const script = seedMod.buildDeterministicClockScript();
    assert.ok(script.startsWith(`(${extracted})(`), 'extracted iOS shim must match Web CDP shim');

    const ctx = vm.createContext({ performance });
    vm.runInContext(script, ctx);
    vm.runInContext(script, ctx);
    const probe = vm.runInContext(`({
      now: Date.now(),
      ctor0: new Date().getTime(),
      callStr: Date(),
      ctorMs: new Date(1700000000000).getTime(),
      ctorIso: new Date('2026-01-15T04:05:06.000Z').toISOString(),
      ctorParts: new Date(2026, 0, 2, 3, 4, 5, 6).toISOString(),
      ctorUndefNaN: Number.isNaN(new Date(undefined).getTime()),
      parsed: Date.parse('2026-12-31T18:00:00.000Z'),
      utc: Date.UTC(2026, 11, 31, 18, 0, 0),
      isInst: new Date() instanceof Date && new Date(0) instanceof Date,
      tag: Object.prototype.toString.call(new Date()),
      tzOff: new Date().getTimezoneOffset(),
      tzOffInvalidNaN: Number.isNaN(new Date(NaN).getTimezoneOffset()),
      dtf: Intl.DateTimeFormat().resolvedOptions(),
      dtfExplicit: new Intl.DateTimeFormat('en-CA', { timeZone: 'America/New_York' }).resolvedOptions(),
      dtfInst: new Intl.DateTimeFormat() instanceof Intl.DateTimeFormat,
      nfLocale: new Intl.NumberFormat().resolvedOptions().locale,
      rtfLocale: new Intl.RelativeTimeFormat().resolvedOptions().locale,
      utcHour: new Date().getHours(),
      utcYear: new Date().getFullYear(),
      utcMonth: new Date().getMonth(),
      utcDate: new Date().getDate(),
    })`, ctx) as Record<string, unknown>;
    assert.equal(probe['now'], matrix.seed_epoch_ms);
    assert.equal(probe['ctor0'], matrix.seed_epoch_ms);
    assert.equal(probe['callStr'], 'Thu Dec 31 2026 18:00:00 GMT+0000 (Coordinated Universal Time)');
    assert.equal(probe['ctorMs'], 1700000000000);
    assert.equal(probe['ctorIso'], '2026-01-15T04:05:06.000Z');
    assert.equal(probe['ctorParts'], '2026-01-02T03:04:05.006Z');
    assert.equal(probe['ctorUndefNaN'], true);
    assert.equal(probe['parsed'], matrix.seed_epoch_ms);
    assert.equal(probe['utc'], matrix.seed_epoch_ms);
    assert.equal(probe['isInst'], true);
    assert.equal(probe['tag'], '[object Date]');
    assert.equal(probe['tzOff'], 0);
    assert.equal(probe['tzOffInvalidNaN'], true);
    assert.equal((probe['dtf'] as Record<string, unknown>)['timeZone'], 'UTC');
    assert.equal((probe['dtf'] as Record<string, unknown>)['locale'], 'en-US');
    assert.equal((probe['dtfExplicit'] as Record<string, unknown>)['timeZone'], 'America/New_York');
    assert.equal((probe['dtfExplicit'] as Record<string, unknown>)['locale'], 'en-CA');
    assert.equal(probe['dtfInst'], true);
    assert.equal(probe['nfLocale'], 'en-US');
    assert.equal(probe['rtfLocale'], 'en-US');
    assert.equal(probe['utcHour'], 18);
    assert.equal(probe['utcYear'], 2026);
    assert.equal(probe['utcMonth'], 11);
    assert.equal(probe['utcDate'], 31);

    // Ensure waitForVisualSettle never hangs on stalled fonts, stalled rAF, or stalled animations.
    const never = new Promise<void>(() => {});
    const settleCtx = vm.createContext({
      performance,
      setTimeout,
      clearTimeout,
      requestAnimationFrame: () => 0,
      document: {
        fonts: { ready: never },
        documentElement: { scrollWidth: 400, scrollHeight: 800 },
        body: null,
      },
      fakeRoot: {
        getBoundingClientRect: () => ({ width: 400, height: 800 }),
        scrollWidth: 400,
        scrollHeight: 800,
        childElementCount: 1,
        textContent: 'ready',
        querySelectorAll: () => [],
        getAnimations: () => [{ effect: { getComputedTiming: () => ({ endTime: 300 }) }, finished: never }],
      },
    });
    const t0 = performance.now();
    await (vm.runInContext(
      `(${seedMod.waitForVisualSettle.toString()})(fakeRoot, { timeoutMs: 40, fontsTimeoutMs: 25, animTimeoutMs: 30, rafTimeoutMs: 10 })`,
      settleCtx,
    ) as Promise<void>);
    assert.ok(performance.now() - t0 < 1000, 'waitForVisualSettle must stay bounded on stalled signals');
  });
});

describe('exhaustive CDP UI surface crawler (Layer 2)', { skip: SKIP_CDP }, () => {
  let plugins: DiscoveredPlugin[] = [];
  let pages: DiscoveredPage[] = [];
  let matrixViews: MatrixViewSpec[] = [];
  let seedEpochMs = 0;
  let seedTimezone = 'UTC';
  let seedLocale = 'en-US';
  let seedDrafts: readonly SeedDraft[] = [];
  let activeScheme: 'dark' | 'light' = 'dark';
  let httpSrv: Server | null = null;
  let chr: ChildProcess | null = null;
  let cdp: Cdp | null = null;
  let userDir = '';
  let origin = '';
  const sseClients = new Set<ServerResponse>();
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const httpErrors: string[] = [];
  const unmappedApis = new Set<string>();

  const ev = async <T>(body: string): Promise<T> => {
    assert.ok(cdp, 'CDP client not connected');
    const out = await cdp.send('Runtime.evaluate', {
      expression: `(async () => { ${body} })()`,
      awaitPromise: true,
      returnByValue: true,
    });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'CDP eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, ms = 10_000): Promise<void> => {
    const ok = await ev<boolean>(`
      const end = performance.now() + ${ms};
      while (performance.now() < end) {
        if (${expr}) return true;
        await new Promise((r) => setTimeout(r, 30));
      }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };

  const applySeedDrafts = async (): Promise<void> => {
    await ev(`
      const wb = window.__impWorkbench;
      for (const d of ${JSON.stringify(seedDrafts)}) {
        wb.drafts?.set?.(d.key, {
          text: d.text,
          attachments: [],
          selectionStart: 0,
          selectionEnd: 0,
          updatedMs: d.updatedMs,
          origin: d.origin,
        });
      }
    `);
  };

  before(async () => {
    assert.ok(CHROME_BIN, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    plugins = discoverPluginsFromManifests(REPO_ROOT, SHA);
    pages = plugins.flatMap((p) => p.pages).sort((a, b) => a.id.localeCompare(b.id));
    assert.ok(pages.length >= 14, `expected >= 14 registered plugin pages, discovered ${pages.length}`);
    const matrix = loadVisualMatrix();
    assert.equal(matrix.schema_version, 1, 'visual_matrix.json schema_version must be 1');
    matrixViews = matrix.views.filter((v) => v.web);
    const seedMod = (await import(pathToFileURL(VISUAL_MATRIX_SEED_PATH).href)) as SeededApiModule;
    assert.equal(matrix.seed_epoch_ms, seedMod.VISUAL_MATRIX_EPOCH_MS, 'visual_matrix.json seed_epoch_ms must match VISUAL_MATRIX_EPOCH_MS');
    assert.equal(matrix.timezone, seedMod.VISUAL_MATRIX_TIMEZONE, 'visual_matrix.json timezone must match VISUAL_MATRIX_TIMEZONE');
    assert.equal(matrix.locale, seedMod.VISUAL_MATRIX_LOCALE, 'visual_matrix.json locale must match VISUAL_MATRIX_LOCALE');
    seedEpochMs = seedMod.VISUAL_MATRIX_EPOCH_MS;
    seedTimezone = seedMod.VISUAL_MATRIX_TIMEZONE;
    seedLocale = seedMod.VISUAL_MATRIX_LOCALE;
    seedDrafts = seedMod.buildSeedDrafts(seedEpochMs);

    const pluginByName = new Map(plugins.map((p) => [p.name, p]));
    const mvpManifest = {
      ok: true,
      ui_version: 'crawler-v1',
      asset_manifest_hash: SHA,
      user_name: 'tester',
      viewer_principal: 'human:tester',
      auth_required: false,
      feedback_destination: true,
      disabled: [],
      enabled: plugins.map((p) => p.manifestEntry),
    };

    const compCss = readdirSync(join(UI_DIR, 'components'))
      .filter((f) => f.endsWith('.css'))
      .sort();
    const wbCss = ['shell', 'topbar', 'bottombar', 'omnibox', 'settings', 'feedback'];
    const importMap = {
      imports: {
        '@imp/theme': `/assets/${SHA}/ui/theme/index.js`,
        '@imp/theme/': `/assets/${SHA}/ui/theme/`,
        '@imp/core/': `/assets/${SHA}/ui/core/`,
        '@imp/components/': `/assets/${SHA}/ui/components/`,
      },
    };
    const renderHtml = (): string => `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" style="color-scheme: dark;">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="imp-ui-build-id" content="crawler-v1">
  <meta name="imp-asset-manifest" content="${SHA}">
  <meta name="imp-instance-id" content="crawler-inst">
  <meta name="imp-user-name" content="tester">
  <meta name="imp-viewer-principal" content="human:tester">
  <meta name="imp-feedback-enabled" content="1">
  <title>Impromptu Surface Crawler</title>
  <link rel="stylesheet" href="/assets/${SHA}/ui/theme.css">
  <link rel="stylesheet" href="/assets/${SHA}/ui/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="/assets/${SHA}/ui/theme/themes/terminal-one-dark.css">
  <link rel="stylesheet" href="/assets/${SHA}/ui/boot.css">
  ${compCss.map((c) => `<link rel="stylesheet" href="/assets/${SHA}/ui/components/${c}">`).join('\n  ')}
  ${wbCss.map((c) => `<link rel="stylesheet" href="/plugin-assets/workbench/${SHA}/ui/${c}.css">`).join('\n  ')}
  <script type="importmap">${JSON.stringify(importMap).replace(/</g, '\\u003c')}</script>
  <script type="application/json" id="imp-mvp-plugins">${JSON.stringify(mvpManifest).replace(/</g, '\\u003c')}</script>
</head>
<body>
  <div id="imp-root"></div>
  <script type="module" src="/plugin-assets/workbench/${SHA}/ui/dist/boot.js"></script>
</body>
</html>`;

    const port = await allocPort();
    origin = `http://127.0.0.1:${port}`;
    const seededApi = seedMod.createSeededApi({
      sha: SHA,
      mvpManifest,
      now: seedEpochMs,
      uiVersion: 'crawler-v1',
      instanceId: 'crawler-inst',
      frameAssetBase: `${origin}/assets/${SHA}/ui`,
      frameComputerUiBase: `${origin}/plugin-assets/computer/${SHA}/ui`,
      frameUrlPrefix: '',
      getScheme: () => activeScheme,
    });
    const cors = { 'access-control-allow-origin': '*' };
    httpSrv = createHttpServer((req, res) => {
      void (async () => {
        const u = new URL(req.url ?? '/', origin);
        const p = u.pathname;
        const method = (req.method ?? 'GET').toUpperCase();
        // Capture worker/SharedWorker 4xx/5xx responses invisible to page-target CDP Network events.
        res.on('finish', () => {
          if (res.statusCode >= 400) {
            const entry = `${res.statusCode} ${method} ${p}`;
            if (!httpErrors.includes(entry)) httpErrors.push(entry);
          }
        });
        if (p === '/' || p === '/index.html') {
          res.writeHead(200, { 'content-type': MIME['.html']!, 'cache-control': 'no-store' });
          res.end(renderHtml());
          return;
        }
        if (p === '/favicon.ico') { res.writeHead(204); res.end(); return; }
        if (p === '/sw.js') {
          res.writeHead(200, { 'content-type': MIME['.js']!, 'cache-control': 'no-store' });
          res.end('// no-op service worker for deterministic surface crawler\n');
          return;
        }
        if (p === '/config.json') {
          res.writeHead(200, { 'content-type': MIME['.json']!, 'cache-control': 'no-store' });
          res.end(JSON.stringify({ stores: [] }));
          return;
        }
        const apiPath = p.replace(/^\/stores\/[a-z0-9][a-z0-9_-]{0,31}(?=\/api\/v1\/)/, '');
        if (seededApi.isSsePath(p)) {
          res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store', connection: 'keep-alive', ...cors });
          if (p === '/api/events' || apiPath === '/api/v1/events') {
            res.write(`event: hello\ndata: ${JSON.stringify(seededApi.sseHello)}\n\n`);
          } else {
            res.write(': ok\n\n');
          }
          sseClients.add(res);
          req.on('close', () => sseClients.delete(res));
          return;
        }
        if (apiPath.startsWith('/api/') || p.startsWith(`/plugin-assets/computer/${SHA}/live/`)) {
          const rawBody = method === 'GET' || method === 'HEAD' ? '' : await readBody(req);
          let parsed: unknown = {};
          if (rawBody) {
            try { parsed = JSON.parse(rawBody); } catch { parsed = {}; }
          }
          const hit = seededApi.handle(p, method, parsed, u.searchParams);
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
          unmappedApis.add(`${method} ${p}`);
          res.writeHead(404, { 'content-type': MIME['.json']!, ...cors });
          res.end(JSON.stringify({ error: `unmapped API ${method} ${p}` }));
          return;
        }
        if (p === `/assets/${SHA}/ui/theme.css` || p === `/assets/${SHA}/ui/boot.css` || p === `/assets/${SHA}/ui/boot.js`) {
          const fp = join(UI_DIR, 'dist', p.slice(`/assets/${SHA}/ui/`.length));
          if (existsSync(fp)) {
            res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream', ...cors });
            res.end(readFileSync(fp));
            return;
          }
        }
        const uiM = new RegExp(`^/assets/${SHA}/ui/(theme|core|components|shell)/(.+)$`).exec(p);
        if (uiM && !uiM[2]!.includes('..')) {
          const dir = uiM[1]!;
          let sub = uiM[2]!;
          if (sub.endsWith('.css')) {
            const fp = resolve(UI_DIR, dir, sub);
            if (fp.startsWith(`${UI_DIR}/`) && existsSync(fp)) {
              res.writeHead(200, { 'content-type': MIME['.css']!, ...cors });
              res.end(readFileSync(fp));
              return;
            }
          } else {
            if (!sub.endsWith('.js')) sub += '.js';
            const slash = sub.lastIndexOf('/');
            const cands = [
              resolve(UI_DIR, dir, 'dist', sub),
              ...(slash >= 0 ? [resolve(UI_DIR, dir, sub.slice(0, slash), 'dist', sub.slice(slash + 1))] : []),
            ];
            const fp = cands.find((c) => c.startsWith(`${UI_DIR}/`) && existsSync(c));
            if (fp) {
              res.writeHead(200, { 'content-type': MIME['.js']!, ...cors });
              res.end(readFileSync(fp));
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
            if (fp.startsWith(`${plug.pkgDir}/`) && existsSync(fp)) {
              res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream', ...cors });
              res.end(readFileSync(fp));
              return;
            }
          }
        }
        res.writeHead(404, { 'content-type': 'text/plain; charset=utf-8' });
        res.end(`not found: ${p}`);
      })().catch((err: unknown) => {
        if (!res.headersSent) {
          res.writeHead(500, { 'content-type': 'text/plain; charset=utf-8' });
        }
        if (!res.writableEnded) res.end(String(err));
      });
    });
    await new Promise<void>((res) => httpSrv!.listen(port, '127.0.0.1', res));

    const cPort = await allocPort();
    userDir = mkdtempSync(join(resolveTmpParent(), 'imp-surface-crawler-'));
    chr = spawn(
      CHROME_BIN,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        `--remote-debugging-port=${cPort}`,
        `--user-data-dir=${userDir}`,
        'about:blank',
      ],
      { stdio: 'ignore' },
    );
    let wsUrl = '';
    const deadline = performance.now() + 15_000;
    while (performance.now() < deadline && !wsUrl) {
      try {
        const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl?: string }>;
        wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
      } catch {
        // Wait for Chrome CDP listener.
      }
      if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(wsUrl, 'timed out waiting for Chrome DevTools WebSocket');
    cdp = await openCdp(wsUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
    await cdp.send('Network.enable');
    cdp.on('Runtime.consoleAPICalled', (params) => {
      if (params['type'] === 'error') {
        const args = (params['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
        consoleErrors.push(args.map((a) => String(a.description ?? a.value ?? '')).join(' '));
      }
    });
    cdp.on('Runtime.exceptionThrown', (params) => {
      const det = params['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
      pageErrors.push(det?.exception?.description ?? det?.text ?? JSON.stringify(params));
    });
    cdp.on('Network.responseReceived', (params) => {
      const resp = params['response'] as { url?: string; status?: number } | undefined;
      if (resp && typeof resp.status === 'number' && resp.status >= 400) {
        httpErrors.push(`${resp.status} ${resp.url ?? ''}`);
      }
    });

    await cdp.send('Emulation.setTimezoneOverride', { timezoneId: seedTimezone });
    await cdp.send('Emulation.setLocaleOverride', { locale: seedLocale });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: seedMod.buildDeterministicClockScript(seedEpochMs, seedTimezone, seedLocale),
    });
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        if (typeof globalThis.fetch === 'function' && globalThis.__impMatrixInFlight === undefined) {
          const origFetch = globalThis.fetch.bind(globalThis);
          globalThis.__impMatrixInFlight = 0;
          const dec = () => { globalThis.__impMatrixInFlight = Math.max(0, globalThis.__impMatrixInFlight - 1); };
          globalThis.fetch = (...args) => {
            globalThis.__impMatrixInFlight += 1;
            try {
              return Promise.resolve(origFetch(...args)).finally(dec);
            } catch (err) {
              dec();
              throw err;
            }
          };
        }
        globalThis.__impMatrixSettle = ${seedMod.waitForVisualSettle.toString()};
        globalThis.__impMatrixTimestamps = ${seedMod.extractRenderedTimestamps.toString()};
      })();`,
    });
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await cdp.send('Page.navigate', { url: `${origin}/` });
    await waitFor('Boolean(window.__impWorkbench && window.__impWorkbench.pages?.peek?.().length > 0)', 'Workbench boot', 15_000);
    // Seed unsent drafts so the drafts view renders populated content.
    await applySeedDrafts();
  });

  after(async () => {
    cdp?.close();
    try {
      await stopChromeAndCleanProfile(chr, userDir);
    } finally {
      for (const s of sseClients) { try { s.end(); } catch { /* ignore */ } }
      sseClients.clear();
      if (httpSrv) {
        const srv = httpSrv;
        srv.closeAllConnections?.();
        await new Promise<void>((res) => srv.close(() => res()));
      }
    }
  });

  it(`walks every registered view & subtab across ${VIEWPORTS.map((v) => v.name).join(' & ')} x dark & light with zero defects`, async () => {
    const runtimeIds = await ev<string[]>('return window.__impWorkbench.pages.peek().map((p) => p.id).sort();');
    const manifestIds = pages.map((p) => p.id).sort();
    assert.deepEqual(runtimeIds, manifestIds, 'runtime wb.pages must match every discovered plugin.toml [[ui.pages]] entry');
    const matrixPageIds = [...new Set(matrixViews.map((v) => v.page))].sort();
    assert.deepEqual(matrixPageIds, manifestIds, 'tools/verify/visual_matrix.json (web=true) must match every discovered [[ui.pages]] entry');
    const pageById = new Map(pages.map((p) => [p.id, p]));

    if (VISUAL_OUT_DIR) mkdirSync(VISUAL_OUT_DIR, { recursive: true });
    const shotMeta = new Map<string, { bytes: number; sha256: string; b64: string }>();
    const capturePng = async (filename: string): Promise<string | null> => {
      if (!VISUAL_OUT_DIR || !cdp) return null;
      try {
        const res = await cdp.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
        const data = typeof res['data'] === 'string' ? res['data'] : '';
        if (!data) return null;
        const buf = Buffer.from(data, 'base64');
        writeFileSync(join(VISUAL_OUT_DIR, filename), buf);
        shotMeta.set(filename, { bytes: buf.length, sha256: createHash('sha256').update(buf).digest('hex'), b64: data });
        return filename;
      } catch {
        return null;
      }
    };

    const failures: string[] = [];
    const cellReports: CellReport[] = [];
    const matrixCells: Array<Record<string, unknown>> = [];
    const provenanceByKey = new Map<string, { view_id: string; plugin: string; route: string; timestamps: string[] }>();
    let cellsChecked = 0;
    let totalScrollersChecked = 0;
    const walkedViews = new Set<string>();

    // Verify CDP timezone/locale overrides + fixed Date shim + monotonic performance.now() in-page.
    const clockProbe = await ev<{
      nowBefore: number; nowAfter: number; ctor0: number; naiveIso: string;
      tzOff: number; tz: string; locale: string; perfDelta: number; isInst: boolean;
    }>(`
      const p0 = performance.now();
      const nowBefore = Date.now();
      await new Promise((r) => setTimeout(r, 15));
      const perfDelta = performance.now() - p0;
      const ro = Intl.DateTimeFormat().resolvedOptions();
      return {
        nowBefore,
        nowAfter: Date.now(),
        ctor0: new Date().getTime(),
        naiveIso: new Date('2026-06-01T12:00:00').toISOString(),
        tzOff: new Date().getTimezoneOffset(),
        tz: ro.timeZone,
        locale: ro.locale,
        perfDelta,
        isInst: new Date() instanceof Date,
      };
    `);
    assert.equal(clockProbe.nowBefore, seedEpochMs);
    assert.equal(clockProbe.nowAfter, seedEpochMs);
    assert.equal(clockProbe.ctor0, seedEpochMs);
    assert.equal(clockProbe.naiveIso, '2026-06-01T12:00:00.000Z', 'CDP Emulation.setTimezoneOverride must pin UTC');
    assert.equal(clockProbe.tzOff, 0);
    assert.equal(clockProbe.tz, seedTimezone);
    assert.equal(clockProbe.locale, seedLocale);
    assert.equal(clockProbe.isInst, true);
    assert.ok(clockProbe.perfDelta > 0, `performance.now() must remain monotonic (delta=${clockProbe.perfDelta})`);

    for (const vp of VIEWPORTS) {
      await cdp!.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: 1,
        mobile: vp.mobile,
      });
      for (const scheme of SCHEMES) {
        activeScheme = scheme;
        await cdp!.send('Emulation.setEmulatedMedia', {
          features: [{ name: 'prefers-color-scheme', value: scheme }],
        });
        await ev(`
          const themeMod = await import('@imp/theme');
          themeMod.setTheme({ theme: 'default', scheme: ${JSON.stringify(scheme)}, contrast: 'normal' }, { persist: false });
          document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
          document.documentElement.style.colorScheme = ${JSON.stringify(scheme)};
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);

        for (const mv of matrixViews) {
          const pg = pageById.get(mv.page)!;
          const viewId = mv.id;
          const navParams = mv.params && Object.keys(mv.params).length > 0 ? mv.params : null;
          const viewConsoleStart = consoleErrors.length;
          const viewPageStart = pageErrors.length;
          const viewHttpStart = httpErrors.length;
          const settleStart = performance.now();
          await ev(`
            const wb = window.__impWorkbench;
            wb.closeDetail?.();
            const params = ${JSON.stringify(navParams)};
            if (params) wb.navigateView(${JSON.stringify(pg.id)}, params);
            else wb.navigateView(${JSON.stringify(pg.id)});
          `);
          try {
            await waitFor(
              `(() => {
                const wb = window.__impWorkbench;
                if (!wb || wb.view.peek() !== ${JSON.stringify(pg.id)}) return false;
                const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
                if (!root || root.hidden) return false;
                if (${JSON.stringify(pg.mode)} === 'frame') {
                  return Boolean(root.querySelector('imp-frame, iframe, imp-state-card'));
                }
                const slot = root.querySelector('[data-widget-slot]');
                return Boolean(slot && slot.childElementCount > 0);
              })()`,
              `mount view ${viewId} (${vp.name}/${scheme})`,
              8_000,
            );
          } catch (err) {
            const failSettleMs = Math.round(performance.now() - settleStart);
            const failRoute = await ev<string>('return location.pathname + location.search + location.hash;');
            const msg = `[${vp.name}/${scheme}/${viewId}] mount failed: ${err instanceof Error ? err.message : String(err)}`;
            failures.push(msg);
            const shot = await capturePng(`FAIL__${vp.name}__${scheme}__${slugPart(viewId)}__mount.png`);
            cellReports.push({
              view_id: viewId,
              view: viewId,
              plugin: pg.plugin,
              route: failRoute,
              settle_ms: failSettleMs,
              subtab: 'mount',
              viewport: vp.name,
              theme: scheme,
              passed: false,
              geometry: null,
              console_errors: consoleErrors.slice(viewConsoleStart),
              page_errors: pageErrors.slice(viewPageStart),
              http_errors: httpErrors.slice(viewHttpStart),
              failures: [msg],
              screenshot: shot,
            });
            if (shot) {
              const m = shotMeta.get(shot);
              matrixCells.push({
                view_id: viewId, view: viewId, page: pg.id, plugin: pg.plugin,
                route: failRoute, settle_ms: failSettleMs, timestamps: [], title: mv.title,
                viewport: vp.name, width: vp.width, height: vp.height, theme: scheme,
                passed: false, file: shot, bytes: m?.bytes ?? 0, sha256: m?.sha256 ?? '',
              });
            }
            continue;
          }
          // Wait for seeded content (or sandboxed frame ready handshake) plus bounded DOM/font/layout/animation settle.
          let seedMatched = true;
          if (pg.mode === 'module' && mv.expect_text) {
            seedMatched = await ev<boolean>(`
              const needle = ${JSON.stringify(mv.expect_text.toLowerCase())};
              const end = performance.now() + 4000;
              while (performance.now() < end) {
                const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
                const txt = ((root && (root.innerText || root.textContent)) || '').toLowerCase();
                const bodyTxt = ${mv.detail ? '(document.body.innerText || "").toLowerCase()' : '""'};
                if (txt.includes(needle) || bodyTxt.includes(needle)) return true;
                await new Promise((r) => setTimeout(r, 40));
              }
              return false;
            `);
          } else if (pg.mode === 'frame') {
            await ev(`
              const end = performance.now() + 2000;
              while (performance.now() < end) {
                const fr = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + '] imp-frame');
                if (fr && (fr.getAttribute('data-state') === 'ready' || fr.hasAttribute('data-ready'))) break;
                await new Promise((r) => setTimeout(r, 30));
              }
            `);
          }
          const settledMeta = await ev<{ route: string; timestamps: string[] }>(`
            const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
            await window.__impMatrixSettle(root, { includeBody: ${Boolean(mv.detail)}, animTimeoutMs: 500 });
            return {
              route: location.pathname + location.search + location.hash,
              timestamps: window.__impMatrixTimestamps(root, { includeBody: ${Boolean(mv.detail)} }),
            };
          `);
          const viewSettleMs = Math.round(performance.now() - settleStart);
          const viewRoute = settledMeta.route;
          const viewTimestamps = settledMeta.timestamps;
          provenanceByKey.set(`${vp.name}/${scheme}/${viewId}`, {
            view_id: viewId,
            plugin: pg.plugin,
            route: viewRoute,
            timestamps: viewTimestamps,
          });
          walkedViews.add(pg.id);

          // Discover visible, enabled [role="tab"] subtabs inside the active view (skip on detail views).
          const subtabs = mv.detail ? [] : await ev<Array<{ index: number; label: string; selected: boolean }>>(`
            const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
            if (!root) return [];
            const tabs = [...root.querySelectorAll('[role="tab"]')];
            const out = [];
            tabs.forEach((t, i) => {
              if (t.hasAttribute('disabled') || t.getAttribute('aria-disabled') === 'true') return;
              const r = t.getBoundingClientRect();
              const cs = getComputedStyle(t);
              if (r.width <= 0 || r.height <= 0 || cs.display === 'none' || cs.visibility === 'hidden') return;
              const label = (t.textContent || t.getAttribute('aria-label') || 'tab-' + i).trim().replace(/\\s+/g, ' ');
              out.push({ index: i, label, selected: t.getAttribute('aria-selected') === 'true' });
            });
            return out;
          `);

          const steps: Array<{ index: number | null; label: string }> = [
            { index: null, label: 'default' },
            ...subtabs.slice(0, 12),
          ];

          for (const step of steps) {
            const cellConsoleStart = step.index === null ? viewConsoleStart : consoleErrors.length;
            const cellPageStart = step.index === null ? viewPageStart : pageErrors.length;
            const cellHttpStart = step.index === null ? viewHttpStart : httpErrors.length;
            let stepSettleMs = viewSettleMs;
            let stepRoute = viewRoute;
            if (step.index !== null) {
              const tabStart = performance.now();
              const tabRes = await ev<{ clicked: boolean; route: string }>(`
                const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
                const t = root?.querySelectorAll('[role="tab"]')[${step.index}];
                if (!t || t.getAttribute('aria-selected') === 'true') return { clicked: false, route: '' };
                t.scrollIntoView({ block: 'nearest', inline: 'nearest' });
                t.click();
                const selEnd = performance.now() + 500;
                while (performance.now() < selEnd && t.isConnected && t.getAttribute('aria-selected') !== 'true') {
                  await new Promise((r) => setTimeout(r, 20));
                }
                await window.__impMatrixSettle(root, { animTimeoutMs: 500 });
                return { clicked: true, route: location.pathname + location.search + location.hash };
              `);
              if (!tabRes.clicked) continue;
              stepSettleMs = Math.round(performance.now() - tabStart);
              stepRoute = tabRes.route;
            }

            cellsChecked += 1;
            const audit = await ev<CellAudit>(`
              const vw = window.innerWidth;
              const vh = window.innerHeight;
              const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
              const isVis = (el) => {
                if (!el || el.hidden) return false;
                const cs = getComputedStyle(el);
                if (cs.display === 'none' || cs.visibility === 'hidden' || Number(cs.opacity) === 0) return false;
                const r = el.getBoundingClientRect();
                return r.width > 0 && r.height > 0;
              };

              const docOverflowPx = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);
              const vr = root.getBoundingClientRect();
              const viewRightBleedPx = Math.max(0, Math.round(vr.right - vw));
              const viewOverflowPx = Math.max(0, root.scrollWidth - root.clientWidth);

              // 1. Floating-omnibox occlusion check via elementsFromPoint at bottom scrolled item.
              const occlusions = [];
              let scrollersChecked = 0;
              const omniRoot = document.querySelector('.imp-wb-omnibox');
              const omniBar =
                document.querySelector('.imp-wb-omnibox imp-omnibox [data-part="bar"]')
                ?? document.querySelector('.imp-wb-omnibox imp-omnibox')
                ?? omniRoot;
              if (omniBar && omniRoot && isVis(omniBar) && !document.querySelector('[data-omnibox-docked]')) {
                const or = omniBar.getBoundingClientRect();
                const scrollers = [root, ...root.querySelectorAll('*')].filter((el) => {
                  if (!isVis(el)) return false;
                  const cs = getComputedStyle(el);
                  return (cs.overflowY === 'auto' || cs.overflowY === 'scroll') && el.scrollHeight > el.clientHeight + 2;
                });
                scrollersChecked = scrollers.length;
                for (const sc of scrollers) {
                  const prevTop = sc.scrollTop;
                  sc.scrollTop = sc.scrollHeight;
                  await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
                  let bottomEl = null;
                  let bottomY = -Infinity;
                  let bottomOverlapEl = null;
                  let bottomOverlapY = -Infinity;
                  const scRect = sc.getBoundingClientRect();
                  for (const el of sc.querySelectorAll('*')) {
                    if (!isVis(el) || el.tagName === 'SVG' || el.closest('svg')) continue;
                    const cs = getComputedStyle(el);
                    if (cs.position === 'sticky' || cs.position === 'fixed') continue;
                    const hasDirectText = [...el.childNodes].some((n) => n.nodeType === 3 && (n.nodeValue || '').trim().length > 0);
                    const isCtrl = el.matches('button, a, input, textarea, imp-button, imp-badge, imp-chip, imp-meter');
                    if (!hasDirectText && !isCtrl) continue;
                    const r = el.getBoundingClientRect();
                    if (r.bottom > scRect.bottom + 2 || r.top < scRect.top - 2) continue;
                    if (r.bottom > bottomY) { bottomY = r.bottom; bottomEl = el; }
                    if (Math.min(r.right, or.right) > Math.max(r.left, or.left) + 2 && r.bottom > bottomOverlapY) {
                      bottomOverlapY = r.bottom;
                      bottomOverlapEl = el;
                    }
                  }
                  bottomEl = bottomOverlapEl ?? bottomEl;
                  if (bottomEl) {
                    const br = bottomEl.getBoundingClientRect();
                    const ovL = Math.max(br.left, or.left);
                    const ovR = Math.min(br.right, or.right);
                    const sampleX = ovR > ovL + 2 ? (ovL + ovR) / 2 : (br.left + br.right) / 2;
                    const sampleY = Math.min(vh - 2, Math.max(2, br.bottom - Math.min(4, br.height / 2)));
                    if (sampleX >= 0 && sampleX < vw && sampleY >= 0 && sampleY < vh) {
                      const stack = document.elementsFromPoint(sampleX, sampleY);
                      const omniIdx = stack.findIndex((n) => omniRoot.contains(n) && getComputedStyle(n).pointerEvents !== 'none');
                      const itemIdx = stack.findIndex((n) => n === bottomEl || bottomEl.contains(n));
                      if (omniIdx >= 0 && (itemIdx < 0 || omniIdx < itemIdx)) {
                        const snippet = (bottomEl.textContent || bottomEl.tagName).trim().slice(0, 40);
                        occlusions.push(bottomEl.tagName.toLowerCase() + ' "' + snippet + '" at (' + Math.round(sampleX) + ',' + Math.round(sampleY) + ') occluded by omnibox (bottom=' + Math.round(br.bottom) + ', omniTop=' + Math.round(or.top) + ')');
                      }
                    }
                  }
                  sc.scrollTop = prevTop;
                }
              }

              // 2. Mid-word tab clipping check.
              const clippedTabs = [];
              const hasFadeCue = (el) => {
                let cur = el;
                for (let d = 0; d < 2 && cur; d++, cur = cur.parentElement) {
                  const cs = getComputedStyle(cur);
                  const mask = cs.maskImage || cs.webkitMaskImage || 'none';
                  if (mask && mask !== 'none') return true;
                  for (const pseudo of ['::before', '::after']) {
                    const pcs = getComputedStyle(cur, pseudo);
                    if (pcs.content !== 'none' && pcs.backgroundImage.includes('gradient')) return true;
                  }
                }
                return false;
              };
              for (const tab of root.querySelectorAll('[role="tab"]')) {
                if (!isVis(tab)) continue;
                const label = (tab.textContent || '').trim().replace(/\\s+/g, ' ');
                const tcs = getComputedStyle(tab);
                if (tcs.overflowX !== 'visible' && tcs.textOverflow !== 'ellipsis' && tab.scrollWidth > tab.clientWidth + 2) {
                  clippedTabs.push('tab "' + label + '" self-clipped (' + tab.scrollWidth + '>' + tab.clientWidth + ')');
                }
                const list = tab.closest('[role="tablist"]');
                if (!list || !isVis(list)) continue;
                const lcs = getComputedStyle(list);
                const lr = list.getBoundingClientRect();
                const tr = tab.getBoundingClientRect();
                const straddlesRight = tr.left < lr.right - 2 && tr.right > lr.right + 2;
                const straddlesLeft = tr.right > lr.left + 2 && tr.left < lr.left - 2;
                if (lcs.overflowX === 'hidden' || lcs.overflowX === 'clip') {
                  if (tr.right > lr.right + 2 || tr.left < lr.left - 2) {
                    clippedTabs.push('tab "' + label + '" clipped by non-scrollable tablist');
                  }
                } else if (lcs.overflowX === 'auto' || lcs.overflowX === 'scroll') {
                  if (tab.getAttribute('aria-selected') === 'true' && (tr.right > lr.right + 2 || tr.left < lr.left - 2)) {
                    clippedTabs.push('active tab "' + label + '" clipped or scrolled outside tablist edge');
                  } else if ((straddlesRight || straddlesLeft) && !hasFadeCue(list)) {
                    clippedTabs.push('tab "' + label + '" straddles scrollable tablist edge without fade cue');
                  }
                }
              }

              // 3. Visible text leaks (undefined / NaN / 127.0.0.1).
              const textLeaks = [];
              const leakRe = /\\b(?:undefined|NaN|127\\.0\\.0\\.1)\\b/;
              const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
              let node;
              while ((node = walker.nextNode())) {
                const txt = (node.nodeValue || '').trim();
                if (!txt || !leakRe.test(txt)) continue;
                const p = node.parentElement;
                if (!p || /^(?:SCRIPT|STYLE|NOSCRIPT|TEMPLATE)$/.test(p.tagName)) continue;
                if (p.closest('[hidden], [aria-hidden="true"]')) continue;
                if (!isVis(p)) continue;
                textLeaks.push(p.tagName.toLowerCase() + ': "' + txt.slice(0, 80) + '"');
              }

              return { docOverflowPx, viewOverflowPx, viewRightBleedPx, occlusions, scrollersChecked, clippedTabs, textLeaks };
            `);

            totalScrollersChecked += audit.scrollersChecked;
            const tag = `[${vp.name}/${scheme}/${viewId}#${step.label}]`;
            const cellFailures: string[] = [];
            if (step.index === null && !seedMatched && mv.expect_text) {
              cellFailures.push(`${tag} missing seeded content: ${JSON.stringify(mv.expect_text)}`);
            }
            if (audit.docOverflowPx > 1) cellFailures.push(`${tag} doc horizontal overflow: ${audit.docOverflowPx}px`);
            if (audit.viewRightBleedPx > 1) cellFailures.push(`${tag} view right bleed: ${audit.viewRightBleedPx}px`);
            if (audit.viewOverflowPx > 1) cellFailures.push(`${tag} view horizontal overflow: ${audit.viewOverflowPx}px`);
            for (const o of audit.occlusions) cellFailures.push(`${tag} occlusion: ${o}`);
            for (const c of audit.clippedTabs) cellFailures.push(`${tag} tab-clip: ${c}`);
            for (const l of audit.textLeaks) cellFailures.push(`${tag} text-leak: ${l}`);
            failures.push(...cellFailures);

            const cellConsole = consoleErrors.slice(cellConsoleStart);
            const cellPage = pageErrors.slice(cellPageStart);
            const cellHttp = httpErrors.slice(cellHttpStart);
            const cellPassed =
              cellFailures.length === 0 &&
              cellConsole.length === 0 &&
              cellPage.length === 0 &&
              cellHttp.length === 0;
            let shot: string | null = null;
            if (!cellPassed) {
              shot = await capturePng(
                `FAIL__${vp.name}__${scheme}__${slugPart(viewId)}__${slugPart(step.label)}.png`,
              );
            } else if (step.index === null) {
              shot = await capturePng(`${vp.name}__${scheme}__${slugPart(viewId)}.png`);
            }
            if (step.index === null && shot) {
              const m = shotMeta.get(shot);
              matrixCells.push({
                view_id: viewId,
                view: viewId,
                page: pg.id,
                plugin: pg.plugin,
                route: viewRoute,
                settle_ms: viewSettleMs,
                timestamps: viewTimestamps,
                title: mv.title,
                viewport: vp.name,
                width: vp.width,
                height: vp.height,
                theme: scheme,
                passed: cellPassed,
                file: shot,
                bytes: m?.bytes ?? 0,
                sha256: m?.sha256 ?? '',
              });
            }
            cellReports.push({
              view_id: viewId,
              view: viewId,
              plugin: pg.plugin,
              route: stepRoute,
              settle_ms: stepSettleMs,
              subtab: step.label,
              viewport: vp.name,
              theme: scheme,
              passed: cellPassed,
              geometry: audit,
              console_errors: cellConsole,
              page_errors: cellPage,
              http_errors: cellHttp,
              failures: cellFailures,
              screenshot: shot,
            });
          }
          // Restore initially selected subtab(s) so subsequent (viewport, scheme) passes capture the default state.
          const restoreIdx = subtabs.filter((s) => s.selected).map((s) => s.index);
          if (restoreIdx.length > 0) {
            await ev(`
              const root = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
              const tabs = root?.querySelectorAll('[role="tab"]') ?? [];
              for (const idx of ${JSON.stringify(restoreIdx)}) {
                const t = tabs[idx];
                if (t && t.getAttribute('aria-selected') !== 'true') t.click();
              }
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            `);
          }
        }
      }
    }

    if (VISUAL_OUT_DIR) {
      // Stitch crisp labeled contact sheets (one per viewport x scheme) via HTML5 Canvas.
      const contactSheets: Array<Record<string, unknown>> = [];
      for (const vp of VIEWPORTS) {
        for (const scheme of SCHEMES) {
          const group = matrixCells.filter((c) => c['viewport'] === vp.name && c['theme'] === scheme);
          if (group.length === 0) continue;
          const tiles = group.map((c) => ({
            label: `${String(c['view'])} (${String(c['page'])})`,
            passed: Boolean(c['passed']),
            b64: shotMeta.get(String(c['file']))?.b64 ?? '',
          })).filter((t) => t.b64.length > 0);
          if (tiles.length === 0) continue;
          const isPortrait = vp.height > vp.width;
          const cols = isPortrait ? 5 : 3;
          const tileW = isPortrait ? 260 : 500;
          const tileH = Math.round((tileW * vp.height) / vp.width);
          const sheetB64 = await ev<string>(`
            const tiles = ${JSON.stringify(tiles)};
            const cols = ${cols}, tw = ${tileW}, th = ${tileH};
            const pad = 12, labelH = 26, headerH = 38;
            const rows = Math.ceil(tiles.length / cols);
            const cw = cols * tw + (cols + 1) * pad;
            const ch = headerH + rows * (th + labelH) + (rows + 1) * pad;
            const canvas = document.createElement('canvas');
            canvas.width = cw;
            canvas.height = ch;
            const ctx = canvas.getContext('2d');
            ctx.imageSmoothingEnabled = true;
            ctx.imageSmoothingQuality = 'high';
            ctx.fillStyle = '#101216';
            ctx.fillRect(0, 0, cw, ch);
            ctx.fillStyle = '#e6eaf0';
            ctx.font = '600 16px ui-monospace, SFMono-Regular, Menlo, monospace';
            ctx.fillText(${JSON.stringify(`Impromptu Web Visual Matrix — ${vp.name} · ${scheme} (${tiles.length} views)`)}, pad, 26);
            for (let i = 0; i < tiles.length; i += 1) {
              const t = tiles[i];
              const r = Math.floor(i / cols), c = i % cols;
              const x = pad + c * (tw + pad);
              const y = headerH + pad + r * (th + labelH + pad);
              ctx.fillStyle = t.passed ? '#1c2129' : '#3a1a1d';
              ctx.fillRect(x, y, tw, labelH);
              ctx.fillStyle = t.passed ? '#8bd5a2' : '#f28b82';
              ctx.font = '600 11px ui-monospace, SFMono-Regular, Menlo, monospace';
              ctx.fillText(t.passed ? 'OK' : 'FAIL', x + 8, y + 17);
              ctx.fillStyle = '#e6eaf0';
              ctx.font = '500 12px ui-monospace, SFMono-Regular, Menlo, monospace';
              ctx.fillText(t.label, x + (t.passed ? 32 : 44), y + 17, tw - 52);
              const img = new Image();
              await new Promise((res, rej) => { img.onload = res; img.onerror = rej; img.src = 'data:image/png;base64,' + t.b64; });
              ctx.drawImage(img, x, y + labelH, tw, th);
              ctx.strokeStyle = t.passed ? '#2e3440' : '#e06c75';
              ctx.lineWidth = 1;
              ctx.strokeRect(x + 0.5, y + 0.5, tw - 1, th + labelH - 1);
            }
            return canvas.toDataURL('image/png').replace(/^data:image\\/png;base64,/, '');
          `);
          const sheetName = `contact-sheet-${vp.name}-${scheme}.png`;
          const buf = Buffer.from(sheetB64, 'base64');
          writeFileSync(join(VISUAL_OUT_DIR, sheetName), buf);
          contactSheets.push({
            mode: `${vp.name}-${scheme}`,
            viewport: vp.name,
            theme: scheme,
            file: sheetName,
            tiles: tiles.length,
            bytes: buf.length,
            sha256: createHash('sha256').update(buf).digest('hex'),
          });
        }
      }
      writeFileSync(
        join(VISUAL_OUT_DIR, 'web-visual-matrix.json'),
        JSON.stringify(
          {
            schema_version: 1,
            platform: 'web-pwa',
            asset_manifest_hash: SHA,
            seed_epoch_ms: seedEpochMs,
            timezone: seedTimezone,
            locale: seedLocale,
            pages_total: pages.length,
            views_total: matrixViews.length,
            pages: manifestIds,
            viewports: VIEWPORTS.map((v) => v.name),
            schemes: SCHEMES,
            contact_sheets: contactSheets,
            cells: matrixCells,
          },
          null,
          2,
        ) + '\n',
      );
      writeFileSync(
        join(VISUAL_OUT_DIR, 'surface-crawler-report.json'),
        JSON.stringify(
          {
            schema_version: 1,
            seed_epoch_ms: seedEpochMs,
            timezone: seedTimezone,
            locale: seedLocale,
            viewports: VIEWPORTS,
            schemes: SCHEMES,
            views_total: pages.length,
            views_walked: walkedViews.size,
            cells_checked: cellsChecked,
            scrollers_checked: totalScrollersChecked,
            unmapped_apis: [...unmappedApis].sort(),
            console_errors: consoleErrors,
            page_errors: pageErrors,
            http_errors: httpErrors,
            failures,
            cells: cellReports,
          },
          null,
          2,
        ) + '\n',
      );
    }

    const summary = [
      `walked ${walkedViews.size}/${pages.length} views (${cellsChecked} view/subtab/viewport/scheme cells, ${totalScrollersChecked} scrollable panes probed)`,
      ...(unmappedApis.size ? [`unmapped APIs: ${[...unmappedApis].sort().join(', ')}`] : []),
      ...(httpErrors.length ? [`HTTP 4xx/5xx (${httpErrors.length}):\n  ${httpErrors.slice(0, 40).join('\n  ')}`] : []),
      ...(consoleErrors.length ? [`console errors (${consoleErrors.length}):\n  ${consoleErrors.slice(0, 40).join('\n  ')}`] : []),
      ...(pageErrors.length ? [`page errors (${pageErrors.length}):\n  ${pageErrors.slice(0, 40).join('\n  ')}`] : []),
      ...(failures.length ? [`layout/surface failures (${failures.length}):\n  ${failures.slice(0, 60).join('\n  ')}`] : []),
    ].join('\n');

    assert.equal(walkedViews.size, pages.length, summary);
    assert.equal(httpErrors.length, 0, summary);
    assert.equal(consoleErrors.length, 0, summary);
    assert.equal(pageErrors.length, 0, summary);
    assert.equal(failures.length, 0, summary);
    assert.ok(cellsChecked >= pages.length * VIEWPORTS.length * SCHEMES.length, summary);
    assert.ok(totalScrollersChecked > 0, `expected >= 1 scrollable pane probed; ${summary}`);

    // Determinism smoke assertion: zero clock drift across the full crawl and
    // identical rendered timestamps/provenance across dark/light passes and a
    // fresh second Web boot.
    const totalTimestamps = [...provenanceByKey.values()].reduce((acc, p) => acc + p.timestamps.length, 0);
    assert.ok(totalTimestamps > 0, 'expected >= 1 rendered timestamp captured across visual matrix');
    assert.equal(await ev<number>('return Date.now();'), seedEpochMs, 'Date.now() drifted during crawl');
    for (const vp of VIEWPORTS) {
      for (const mv of matrixViews) {
        const darkProv = provenanceByKey.get(`${vp.name}/dark/${mv.id}`);
        const lightProv = provenanceByKey.get(`${vp.name}/light/${mv.id}`);
        assert.ok(darkProv && lightProv, `missing provenance for ${vp.name}/${mv.id}`);
        // Subtab restoration during the dark pass may materialize a default
        // query param (e.g. ?tab=catalog on views); exact route equality is
        // asserted across fresh consecutive boots below and by
        // compare_matrix_determinism across full runs.
        assert.equal(lightProv.view_id, darkProv.view_id);
        assert.equal(lightProv.plugin, darkProv.plugin);
        assert.equal(
          new URL(lightProv.route, origin).searchParams.get('view'),
          new URL(darkProv.route, origin).searchParams.get('view'),
          `route view drift between dark and light passes for ${vp.name}/${mv.id}`,
        );
        assert.deepEqual(
          lightProv.timestamps,
          darkProv.timestamps,
          `timestamp drift between dark and light passes for ${vp.name}/${mv.id}`,
        );
      }
    }
    const firstVp = VIEWPORTS[0]!;
    const replayViews = matrixViews.filter(
      (mv) => mv.mode === 'module' && (provenanceByKey.get(`${firstVp.name}/dark/${mv.id}`)?.timestamps.length ?? 0) > 0,
    );
    assert.ok(replayViews.length > 0, 'expected >= 1 timestamp-bearing module view to replay');
    await cdp!.send('Emulation.setDeviceMetricsOverride', {
      width: firstVp.width,
      height: firstVp.height,
      deviceScaleFactor: 1,
      mobile: firstVp.mobile,
    });
    activeScheme = 'dark';
    await cdp!.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-color-scheme', value: 'dark' }],
    });
    await cdp!.send('Page.navigate', { url: `${origin}/` });
    await waitFor('Boolean(window.__impWorkbench && window.__impWorkbench.pages?.peek?.().length > 0)', 'Workbench replay boot', 15_000);
    await applySeedDrafts();
    for (const mv of replayViews) {
      const pg = pageById.get(mv.page)!;
      const navParams = mv.params && Object.keys(mv.params).length > 0 ? mv.params : null;
      const replay = await ev<{ seed_epoch_ms: number; timezone: string; locale: string; route: string; timestamps: string[] }>(`
        const wb = window.__impWorkbench;
        wb.closeDetail?.();
        const params = ${JSON.stringify(navParams)};
        if (params) wb.navigateView(${JSON.stringify(pg.id)}, params);
        else wb.navigateView(${JSON.stringify(pg.id)});
        const needle = ${JSON.stringify((mv.expect_text ?? '').toLowerCase())};
        const end = performance.now() + 8000;
        let root = null;
        while (performance.now() < end) {
          const cand = document.querySelector('[data-wb-view=' + JSON.stringify(${JSON.stringify(pg.id)}) + ']');
          const slot = cand && cand.querySelector('[data-widget-slot]');
          if (wb.view.peek() === ${JSON.stringify(pg.id)} && cand && !cand.hidden && slot && slot.childElementCount > 0) {
            const txt = ((cand.innerText || cand.textContent) || '').toLowerCase();
            const bodyTxt = ${mv.detail ? '(document.body.innerText || "").toLowerCase()' : '""'};
            if (!needle || txt.includes(needle) || bodyTxt.includes(needle)) { root = cand; break; }
          }
          await new Promise((r) => setTimeout(r, 30));
        }
        await window.__impMatrixSettle(root, { includeBody: ${Boolean(mv.detail)}, animTimeoutMs: 500 });
        const ro = Intl.DateTimeFormat().resolvedOptions();
        return {
          seed_epoch_ms: Date.now(),
          timezone: ro.timeZone,
          locale: ro.locale,
          route: location.pathname + location.search + location.hash,
          timestamps: window.__impMatrixTimestamps(root, { includeBody: ${Boolean(mv.detail)} }),
        };
      `);
      assert.equal(replay.seed_epoch_ms, seedEpochMs);
      assert.equal(replay.timezone, seedTimezone);
      assert.equal(replay.locale, seedLocale);
      assert.deepEqual(
        { view_id: mv.id, plugin: pg.plugin, route: replay.route, timestamps: replay.timestamps },
        provenanceByKey.get(`${firstVp.name}/dark/${mv.id}`),
        `timestamp/provenance drift on consecutive Web boot for ${firstVp.name}/dark/${mv.id}`,
      );
    }

    console.log(`[surface-crawler] ${summary} (seed_epoch_ms=${seedEpochMs} tz=${seedTimezone} locale=${seedLocale} timestamps=${totalTimestamps} replayed=${replayViews.length})`);
  });
});
