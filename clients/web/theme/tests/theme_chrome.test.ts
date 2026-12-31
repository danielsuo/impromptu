/**
 * Live headless Chrome CDP integration test for ui/theme/:
 *  - Strict CSP (style-src 'self', nonced zero-FOUC bootstrap, adoptedStyleSheets custom theme)
 *  - 1-paint theme switching (<= 8 ms) across default, warm-paper, terminal & runtime ThemeManifest
 *  - Computed OKLCH styles, @layer precedence, [data-imp-floating] & .imp-prose @scope donut, concentric radii,
 *    tabular-nums, integer-px line-heights, local color-scheme island & Canvas 2D resolveTheme parity
 *  - Orthogonal [data-contrast="more"] & @media (prefers-contrast: more) across all 3 themes
 *  - @media (prefers-reduced-motion: reduce), motionScale=0 & 0.25x slow-mo (motionScale=4)
 *  - @media (forced-colors: active) & @media (any-pointer: coarse) 44px hit-target floor
 *  - Zero label clipping at density=0.85 x text-scale=1.3 AND density=0.80 x text-scale=2.0 + RTL
 *  - Unclipped 2px :focus-visible ring with 2px offset inside overflow:auto containers
 */

import assert from 'node:assert/strict';
import {type ChildProcess, execFileSync, spawn} from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import {after, before, describe, it} from 'node:test';
import {fileURLToPath} from 'node:url';

import {THEME_BOOTSTRAP_SCRIPT} from '../theme.ts';
import {stopChromeAndCleanProfile} from '../../tests/craft_tier_a.ts';

const TEST_DIR = path.dirname(fileURLToPath(import.meta.url));
const THEME_DIR = path.resolve(TEST_DIR, '..');
const REPO_ROOT = path.resolve(THEME_DIR, '..', '..', '..');

function resolveTmpRoot(): string {
  const dir =
    process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || os.tmpdir();
  fs.mkdirSync(dir, {recursive: true});
  return dir;
}

function findChrome(): string | null {
  const candidates = [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    'google-chrome',
    'google-chrome-stable',
    'chromium',
    'chromium-browser',
  ].filter((x): x is string => Boolean(x));
  for (const bin of candidates) {
    try {
      execFileSync(bin, ['--version'], {stdio: 'ignore'});
      return bin;
    } catch {
      // Try next binary name.
    }
  }
  return null;
}

function compileThemeEsm(outDir: string): void {
  const tscBin = process.env['TSC_BIN'];
  const args = [
    '-p',
    path.join(THEME_DIR, 'tsconfig.json'),
    '--noEmit',
    'false',
    '--outDir',
    outDir,
    '--pretty',
    'false',
  ];
  if (tscBin) {
    execFileSync(process.execPath, [tscBin, ...args], {
      cwd: REPO_ROOT,
      stdio: 'pipe',
    });
  } else {
    execFileSync('tsc', args, {cwd: REPO_ROOT, stdio: 'pipe'});
  }
}

class CdpSession {
  private readonly ws: WebSocket;
  private nextId = 1;
  private readonly pending = new Map<
    number,
    {resolve: (v: Record<string, unknown>) => void; reject: (e: Error) => void}
  >();
  private readonly eventWaiters = new Map<string, Array<() => void>>();

  private constructor(ws: WebSocket) {
    this.ws = ws;
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        result?: Record<string, unknown>;
        error?: {message: string};
      };
      if (msg.id !== undefined) {
        const entry = this.pending.get(msg.id);
        if (!entry) return;
        this.pending.delete(msg.id);
        if (msg.error) entry.reject(new Error(msg.error.message));
        else entry.resolve(msg.result ?? {});
      } else if (msg.method) {
        const waiters = this.eventWaiters.get(msg.method);
        if (waiters && waiters.length > 0) {
          this.eventWaiters.delete(msg.method);
          for (const fn of waiters) fn();
        }
      }
    });
  }

  waitForEvent(method: string): Promise<void> {
    return new Promise((resolve) => {
      const list = this.eventWaiters.get(method) ?? [];
      list.push(resolve);
      this.eventWaiters.set(method, list);
    });
  }

  static async connect(wsUrl: string): Promise<CdpSession> {
    const ws = new WebSocket(wsUrl);
    await new Promise<void>((resolve, reject) => {
      ws.addEventListener('open', () => resolve(), {once: true});
      ws.addEventListener(
        'error',
        () => reject(new Error(`CDP connect failed: ${wsUrl}`)),
        {
          once: true,
        },
      );
    });
    return new CdpSession(ws);
  }

  send(
    method: string,
    params: Record<string, unknown> = {},
  ): Promise<Record<string, unknown>> {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, {resolve, reject});
      this.ws.send(JSON.stringify({id, method, params}));
    });
  }

  async evalJson<T>(expression: string): Promise<T> {
    const res = await this.send('Runtime.evaluate', {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    const exc = res['exceptionDetails'] as
      | {text?: string; exception?: {description?: string}}
      | undefined;
    if (exc) {
      throw new Error(
        exc.exception?.description ?? exc.text ?? 'Runtime.evaluate exception',
      );
    }
    const remote = res['result'] as {value?: T};
    return remote.value as T;
  }

  close(): void {
    this.ws.close();
  }
}

const NONCE = 'impThemeTestNonce128bitA';

function buildFixtureHtml(): string {
  return `<!doctype html>
<html lang="en" data-theme="default">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
  <meta name="color-scheme" content="light dark">
  <meta name="theme-color" content="#fbfbfa">
  <title>@imp/theme Chrome Harness</title>
  <script nonce="${NONCE}">
    window.__cspViolations = [];
    document.addEventListener('securitypolicyviolation', (e) => {
      window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
    });
  </script>
  <script nonce="${NONCE}">${THEME_BOOTSTRAP_SCRIPT}</script>
  <script nonce="${NONCE}">
    (() => {
      const r = document.documentElement;
      window.__bootAttrs = {
        theme: r.getAttribute('data-theme'),
        scheme: r.getAttribute('data-scheme'),
        contrast: r.getAttribute('data-contrast'),
        colorScheme: r.style.colorScheme,
        density: r.style.getPropertyValue('--imp-density'),
        textScale: r.style.getPropertyValue('--imp-text-scale'),
        themeColors: [...document.querySelectorAll('meta[name="theme-color"]')].map((m) => ({
          media: m.getAttribute('media'),
          content: m.getAttribute('content'),
        })),
        hasBody: Boolean(document.body),
      };
    })();
  </script>
  <link rel="stylesheet" href="/theme/index.css">
  <link rel="stylesheet" href="/fixture.css">
</head>
<body>
  <main id="app">
    <h1 id="heading">Operational Workbench</h1>
    <div id="prose-scope" class="imp-prose">
      <p id="prose">Body copy with <a id="link" href="#app">accent link</a>, <code id="code">txSeq=42</code>, and <kbd id="kbd">Mod+K</kbd>.</p>
      <div id="embed" data-imp-embed><p id="embed-p">Embedded component text</p></div>
    </div>
    <p id="num" class="imp-tabular">12,345.67</p>
    <div id="scroll-box" class="scroll-box">
      <button id="btn-sm" class="ctrl ctrl-sm" type="button">Filter Agjpqy</button>
      <button id="btn-md" class="ctrl ctrl-md" type="button">Apply Changes Agjpqy</button>
      <button id="btn-lg" class="ctrl ctrl-lg" type="button">Deploy Snapshot Agjpqy</button>
      <input id="inp-md" class="ctrl ctrl-md" type="text" value="Search query Agjpqy" aria-label="Search">
      <select id="sel-md" class="ctrl ctrl-md" aria-label="Theme">
        <option selected>Default (Agjpqy)</option>
      </select>
    </div>
    <div id="card" class="outer-card">
      <div id="card-inner" class="inner-card" data-concentric>Concentric child</div>
    </div>
    <button id="hidden-btn" type="button" hidden>Hidden Button</button>
    <input id="hidden-inp" type="text" hidden aria-label="Hidden Input">
    <select id="hidden-sel" hidden aria-label="Hidden Select"><option>Hidden</option></select>
    <dialog id="dlg">Modal dialog</dialog>
    <div id="pop" popover="auto">Non-modal popover</div>
    <div id="host-inherited" class="host-inherited">
      <div id="floating" data-imp-floating>
        <span id="floating-text">Reset text</span>
        <span id="floating-comp" class="comp-badge">Badge</span>
      </div>
    </div>
    <div id="dark-island" class="dark-island">Dark tooltip island</div>
    <canvas id="cv" width="4" height="4"></canvas>
  </main>
  <script type="module" nonce="${NONCE}">
    import * as theme from '/dist/index.js';
    window.__theme = theme;
    window.__ready = true;
  </script>
</body>
</html>`;
}

const FIXTURE_CSS = `
@layer components {
  .scroll-box {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--imp-space-2);
    padding: var(--imp-space-2);
    overflow: auto;
    background: var(--imp-surface-1);
    border: var(--imp-border-width) solid var(--imp-border);
    border-radius: var(--imp-radius-md);
  }
  .ctrl-sm {
    min-block-size: var(--imp-control-sm);
    padding-block: var(--imp-space-1);
    padding-inline: var(--imp-space-2);
    font-size: var(--imp-fs-sm);
    line-height: var(--imp-lh-control);
  }
  .ctrl-md { min-block-size: var(--imp-control-md); }
  .ctrl-lg {
    min-block-size: var(--imp-control-lg);
    padding-block: var(--imp-space-2);
    padding-inline: var(--imp-space-4);
  }
  .outer-card {
    padding-block: 4px;
    padding-inline: 4px;
    border-radius: var(--imp-radius-lg);
    background: var(--imp-surface-2);
    box-shadow: var(--imp-shadow-2);
  }
  .inner-card {
    --imp-radius-outer: var(--imp-radius-lg);
    --imp-radius-pad: 4px;
    border-radius: var(--imp-radius-concentric);
    padding-block: var(--imp-space-2);
    padding-inline: var(--imp-space-2);
    background: var(--imp-surface-1);
  }
  .host-inherited {
    font-size: 28px;
    font-style: italic;
    letter-spacing: 4px;
    text-transform: uppercase;
  }
  .comp-badge {
    font-weight: 600;
    letter-spacing: 0.5px;
    color: var(--imp-accent-text);
  }
  .dark-island {
    color-scheme: dark;
    background: var(--imp-surface-overlay);
    color: var(--imp-fg);
  }
}
@layer widgets {
  .w-flex { display: flex; }
  .w-grid { display: grid; }
  .w-block { display: block; }
  .w-inline-flex { display: inline-flex; }
  .w-scope .w-hi.w-spec { display: flex; }
}
`;

const CHROME_BIN = findChrome();
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
if (!CHROME_BIN && REQUIRE_CDP) {
  throw new Error(
    'IMP_REQUIRE_CDP=1 requires a headless Chrome/Chromium binary (set IMP_CHROME_BIN or CHROME_BIN)',
  );
}

describe(
  '@imp/theme — (f) live headless Chrome integration',
  {skip: !CHROME_BIN},
  () => {
    let tmpDir = '';
    let server: http.Server | null = null;
    let baseUrl = '';
    let chrome: ChildProcess | null = null;
    let cdp: CdpSession | null = null;

    async function cleanup(): Promise<void> {
      cdp?.close();
      cdp = null;
      const proc = chrome;
      chrome = null;
      const dir = tmpDir;
      tmpDir = '';
      server?.close();
      server = null;
      await stopChromeAndCleanProfile(proc, dir);
    }

    async function reloadAndWait(): Promise<void> {
      const loaded = cdp!.waitForEvent('Page.loadEventFired');
      await cdp!.send('Page.reload');
      await loaded;
      for (let i = 0; i < 100; i++) {
        if (await cdp!.evalJson<boolean>('Boolean(window.__ready)')) return;
        await new Promise((r) => setTimeout(r, 20));
      }
      assert.fail('fixture module failed to set window.__ready after reload');
    }

    before(async () => {
      try {
        tmpDir = fs.mkdtempSync(
          path.join(resolveTmpRoot(), 'imp-theme-chrome-'),
        );
        const distDir = path.join(tmpDir, 'dist');
        const profileDir = path.join(tmpDir, 'profile');
        fs.mkdirSync(distDir, {recursive: true});
        fs.mkdirSync(profileDir, {recursive: true});
        compileThemeEsm(distDir);

        const html = buildFixtureHtml();
        const csp = `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self'; object-src 'none'; base-uri 'none'`;

        server = http.createServer((req, res) => {
          const urlPath = (req.url ?? '/').split('?')[0] ?? '/';
          if (urlPath === '/') {
            res.writeHead(200, {
              'content-type': 'text/html; charset=utf-8',
              'content-security-policy': csp,
            });
            res.end(html);
            return;
          }
          if (urlPath === '/fixture.css') {
            res.writeHead(200, {'content-type': 'text/css; charset=utf-8'});
            res.end(FIXTURE_CSS);
            return;
          }
          if (urlPath.startsWith('/theme/')) {
            const rel = path.posix.normalize(urlPath.slice('/theme/'.length));
            const full = path.join(THEME_DIR, rel);
            if (
              full.startsWith(THEME_DIR) &&
              fs.existsSync(full) &&
              full.endsWith('.css')
            ) {
              res.writeHead(200, {'content-type': 'text/css; charset=utf-8'});
              res.end(fs.readFileSync(full));
              return;
            }
          }
          if (urlPath.startsWith('/components/')) {
            const compDir = path.join(REPO_ROOT, 'clients', 'web', 'components');
            const rel = path.posix.normalize(
              urlPath.slice('/components/'.length),
            );
            const full = path.join(compDir, rel);
            if (
              full.startsWith(compDir) &&
              fs.existsSync(full) &&
              full.endsWith('.css')
            ) {
              res.writeHead(200, {'content-type': 'text/css; charset=utf-8'});
              res.end(fs.readFileSync(full));
              return;
            }
          }
          if (urlPath.startsWith('/dist/')) {
            const rel = path.posix.normalize(urlPath.slice('/dist/'.length));
            const full = path.join(distDir, rel);
            if (
              full.startsWith(distDir) &&
              fs.existsSync(full) &&
              full.endsWith('.js')
            ) {
              res.writeHead(200, {
                'content-type': 'text/javascript; charset=utf-8',
              });
              res.end(fs.readFileSync(full));
              return;
            }
          }
          res.writeHead(404);
          res.end('not found');
        });

        await new Promise<void>((resolve) =>
          server!.listen(0, '127.0.0.1', resolve),
        );
        const addr = server.address();
        assert.ok(addr && typeof addr === 'object');
        baseUrl = `http://127.0.0.1:${addr.port}`;

        chrome = spawn(
          CHROME_BIN!,
          [
            '--headless=new',
            '--no-sandbox',
            '--disable-gpu',
            '--disable-dev-shm-usage',
            '--no-first-run',
            '--no-default-browser-check',
            '--remote-debugging-port=0',
            `--user-data-dir=${profileDir}`,
            'about:blank',
          ],
          {stdio: ['ignore', 'ignore', 'pipe']},
        );

        const browserWs = await new Promise<string>((resolve, reject) => {
          let buf = '';
          const timer = setTimeout(
            () => reject(new Error(`Chrome startup timed out: ${buf}`)),
            15_000,
          );
          chrome!.stderr!.on('data', (chunk: Buffer) => {
            buf += chunk.toString('utf8');
            const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
            if (m) {
              clearTimeout(timer);
              resolve(m[1]!);
            }
          });
          chrome!.once('exit', (code) => {
            clearTimeout(timer);
            reject(new Error(`Chrome exited early (${code}): ${buf}`));
          });
        });

        const wsUrl = new URL(browserWs);
        const debugOrigin = `http://${wsUrl.host}`;
        const targets = (await (
          await fetch(`${debugOrigin}/json/list`)
        ).json()) as Array<{
          type: string;
          webSocketDebuggerUrl: string;
        }>;
        const page = targets.find((t) => t.type === 'page');
        assert.ok(page, 'missing Chrome page target');

        cdp = await CdpSession.connect(page.webSocketDebuggerUrl);
        await cdp.send('Page.enable');
        await cdp.send('Runtime.enable');
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: 1280,
          height: 800,
          deviceScaleFactor: 2,
          mobile: false,
        });
        await cdp.send('Page.navigate', {url: baseUrl});

        for (let i = 0; i < 100; i++) {
          const ok = await cdp.evalJson<boolean>('Boolean(window.__ready)');
          if (ok) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        assert.equal(
          await cdp.evalJson<boolean>('Boolean(window.__ready)'),
          true,
        );
      } catch (err) {
        await cleanup();
        throw err;
      }
    });

    after(async () => {
      await cleanup();
    });

    it('switches themes in <= 8 ms (1 paint), fires onThemeChange, matches Canvas 2D & enforces strict CSP', async () => {
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'prefers-color-scheme', value: 'light'},
          {name: 'prefers-contrast', value: 'no-preference'},
          {name: 'prefers-reduced-motion', value: 'no-preference'},
          {name: 'forced-colors', value: 'none'},
        ],
      });

      // Trigger keyboard modality via real Tab key so Chrome matches :focus-visible on controls.
      await cdp!.send('Input.dispatchKeyEvent', {
        type: 'keyDown',
        key: 'Tab',
        code: 'Tab',
        windowsVirtualKeyCode: 9,
      });
      await cdp!.send('Input.dispatchKeyEvent', {
        type: 'keyUp',
        key: 'Tab',
        code: 'Tab',
        windowsVirtualKeyCode: 9,
      });

      const res = await cdp!.evalJson<{
        maxSwitchMs: number;
        events: string[];
        firedAfterAbort: boolean;
        switchingDuring: boolean;
        switchingAfterRaf: boolean;
        cspViolations: string[];
        maxRgbDelta: number;
        concentricPx: string;
        terminalConcentricPx: string;
        terminalRadiusPx: string;
        floatingFontSize: string;
        floatingStyle: string;
        badgeWeight: string;
        tabularVariant: string;
        islandScheme: string;
        proseMargin: number;
        embedMargin: number;
        lineHeights: number[];
        focusOutlineWidth: string;
        focusOutlineOffset: string;
      }>(`(async () => {
      const T = window.__theme;
      const events = [];
      const ac = new AbortController();
      T.onThemeChange((snap) => events.push(snap.id + ':' + snap.scheme + ':' + snap.revision), { signal: ac.signal });

      // Warm + measure 1-paint theme switches across built-ins and a custom adoptedStyleSheets theme.
      const custom = {
        schemaVersion: 1,
        id: 'harbor-blue',
        title: 'Harbor Blue',
        mode: 'both',
        light: { '--imp-accent': 'oklch(0.465 0.172 268)', '--imp-accent-text': 'oklch(0.440 0.165 268)' },
        dark: { '--imp-accent': 'oklch(0.785 0.108 268)', '--imp-accent-text': 'oklch(0.800 0.100 268)' },
        shared: { '--imp-radius-md': '8px' },
      };
      T.registerTheme(custom);
      T.applyTheme('warm-paper');
      getComputedStyle(document.body).backgroundColor;
      T.applyTheme('default');
      getComputedStyle(document.body).backgroundColor;
      events.length = 0;

      const timings = [];
      for (const id of ['warm-paper', 'terminal', 'terminal-one-dark', 'harbor-blue', 'default']) {
        const t0 = performance.now();
        T.applyTheme(id);
        getComputedStyle(document.body).backgroundColor;
        timings.push(performance.now() - t0);
      }

      T.applyTheme('terminal');
      const switchingDuring = document.documentElement.hasAttribute('data-theme-switching');
      const terminalRadiusPx = getComputedStyle(document.getElementById('btn-md')).borderTopLeftRadius;
      const terminalConcentricPx = getComputedStyle(document.getElementById('card-inner')).borderTopLeftRadius;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const switchingAfterRaf = document.documentElement.hasAttribute('data-theme-switching');

      // Compare resolveTheme() sRGB values against Chrome's own OKLCH -> sRGB CSS + Canvas 2D conversion.
      const cv = document.getElementById('cv');
      const ctx = cv.getContext('2d', { willReadFrequently: true });
      const colorProbe = document.createElement('span');
      document.body.appendChild(colorProbe);
      let maxRgbDelta = 0;
      for (const id of ['default', 'warm-paper', 'terminal', 'terminal-one-dark', 'harbor-blue']) {
        for (const colorScheme of ['light', 'dark']) {
          T.applyTheme(id);
          const snap = T.setUserPrefs({ colorScheme, contrast: 'normal' });
          for (const key of ['--imp-bg', '--imp-surface-2', '--imp-surface-overlay', '--imp-fg', '--imp-border-strong', '--imp-accent', '--imp-ok', '--imp-warn', '--imp-danger', '--imp-chart-1', '--imp-chart-3', '--imp-chart-7']) {
            colorProbe.style.color = 'var(' + key + ')';
            const cssVal = getComputedStyle(colorProbe).color;
            ctx.clearRect(0, 0, 2, 2);
            ctx.fillStyle = cssVal;
            ctx.fillRect(0, 0, 1, 1);
            const a = ctx.getImageData(0, 0, 1, 1).data;
            ctx.fillStyle = snap.colors[key];
            ctx.fillRect(1, 0, 1, 1);
            const b = ctx.getImageData(1, 0, 1, 1).data;
            maxRgbDelta = Math.max(maxRgbDelta, Math.abs(a[0] - b[0]), Math.abs(a[1] - b[1]), Math.abs(a[2] - b[2]));
          }
        }
      }
      colorProbe.remove();

      T.applyTheme('default');
      T.setUserPrefs({ colorScheme: 'light', contrast: 'normal', density: 1, textScale: 1 });
      const concentricPx = getComputedStyle(document.getElementById('card-inner')).borderTopLeftRadius;
      const fl = getComputedStyle(document.getElementById('floating-text'));
      const badgeWeight = getComputedStyle(document.getElementById('floating-comp')).fontWeight;
      const tabularVariant = getComputedStyle(document.getElementById('num')).fontVariantNumeric;
      const islandScheme = T.resolveTheme(document.getElementById('dark-island')).scheme;
      const proseMargin = parseFloat(getComputedStyle(document.getElementById('prose')).marginBlockEnd);
      const embedMargin = parseFloat(getComputedStyle(document.getElementById('embed-p')).marginBlockEnd);

      const lineHeights = ['--imp-lh-control', '--imp-lh-row'].map((tok) => {
        const probe = document.createElement('div');
        probe.style.lineHeight = 'var(' + tok + ')';
        document.body.appendChild(probe);
        const px = parseFloat(getComputedStyle(probe).lineHeight);
        probe.remove();
        return px;
      });

      const btn = document.getElementById('btn-md');
      btn.focus();
      const btnCs = getComputedStyle(btn);
      const focusOutlineWidth = btnCs.outlineWidth;
      const focusOutlineOffset = btnCs.outlineOffset;

      ac.abort();
      const countBeforePostAbort = events.length;
      T.applyTheme('warm-paper');
      T.applyTheme('default');
      const firedAfterAbort = events.length !== countBeforePostAbort;

      return {
        maxSwitchMs: Math.max(...timings),
        events,
        firedAfterAbort,
        switchingDuring,
        switchingAfterRaf,
        cspViolations: window.__cspViolations,
        maxRgbDelta,
        concentricPx,
        terminalConcentricPx,
        terminalRadiusPx,
        floatingFontSize: fl.fontSize,
        floatingStyle: fl.fontStyle,
        badgeWeight,
        tabularVariant,
        islandScheme,
        proseMargin,
        embedMargin,
        lineHeights,
        focusOutlineWidth,
        focusOutlineOffset,
      };
    })()`);

      assert.deepEqual(
        res.cspViolations,
        [],
        'zero CSP violations under strict nonce CSP',
      );
      assert.ok(
        res.maxSwitchMs <= 8,
        `theme switch took ${res.maxSwitchMs.toFixed(2)}ms (> 8ms)`,
      );
      assert.ok(res.events.length >= 5, 'onThemeChange fired on every switch');
      assert.equal(
        res.firedAfterAbort,
        false,
        'AbortSignal deterministically unsubscribed onThemeChange',
      );
      assert.equal(res.switchingDuring, true);
      assert.equal(res.switchingAfterRaf, false);
      assert.ok(
        res.maxRgbDelta <= 1,
        `resolveTheme vs Chrome Canvas 2D delta ${res.maxRgbDelta} > 1`,
      );
      assert.equal(
        res.concentricPx,
        '8px',
        'max(0px, 12px - 4px) = 8px concentric radius',
      );
      assert.equal(
        res.terminalConcentricPx,
        '0px',
        'max(0px, 4px - 4px) = 0px concentric radius in terminal',
      );
      assert.equal(
        res.terminalRadiusPx,
        '2px',
        'terminal sharp 2px control radius',
      );
      assert.equal(
        res.floatingFontSize,
        '14px',
        '[data-imp-floating] resets inherited 28px font-size',
      );
      assert.equal(
        res.floatingStyle,
        'normal',
        '[data-imp-floating] resets inherited italic',
      );
      assert.equal(
        res.badgeWeight,
        '600',
        '@layer components wins over @layer reset',
      );
      assert.ok(res.tabularVariant.includes('tabular-nums'));
      assert.equal(res.islandScheme, 'dark');
      assert.equal(
        res.proseMargin,
        12,
        '.imp-prose applies block-end rhythm inside scope',
      );
      assert.equal(
        res.embedMargin,
        0,
        '@scope (.imp-prose) to ([data-imp-embed]) stops prose bleed',
      );
      assert.deepEqual(
        res.lineHeights,
        [18, 20],
        'even-integer-px control & virtual-row line-heights',
      );
      assert.equal(res.focusOutlineWidth, '2px');
      assert.equal(res.focusOutlineOffset, '2px');
    });

    it('applies contrast="more", prefers-contrast, prefers-reduced-motion, 0.25x slow-mo & forced-colors orthogonally', async () => {
      const hcMatrix = await cdp!.evalJson<
        Array<{
          id: string;
          scheme: string;
          fgL: number;
          borderW: string;
          radiusMd: string;
          accentH: number;
          strongDarker: boolean;
        }>
      >(`(() => {
      const T = window.__theme;
      const out = [];
      for (const id of ['default', 'warm-paper', 'terminal']) {
        for (const colorScheme of ['light', 'dark']) {
          T.applyTheme(id);
          const snap = T.setUserPrefs({ colorScheme, contrast: 'more' });
          const cs = getComputedStyle(document.documentElement);
          const bL = snap.oklch['--imp-border'].l;
          const bsL = snap.oklch['--imp-border-strong'].l;
          out.push({
            id,
            scheme: colorScheme,
            fgL: snap.oklch['--imp-fg'].l,
            borderW: cs.getPropertyValue('--imp-border-width').trim(),
            radiusMd: cs.getPropertyValue('--imp-radius-md').trim(),
            accentH: snap.oklch['--imp-accent'].h,
            strongDarker: colorScheme === 'light' ? bsL < bL : bsL > bL,
          });
        }
      }
      T.setUserPrefs({ contrast: 'system', colorScheme: 'system', motionScale: 'system' });
      return out;
    })()`);

      assert.equal(hcMatrix.length, 6);
      for (const row of hcMatrix) {
        assert.equal(
          row.fgL,
          row.scheme === 'light' ? 0 : 1,
          `${row.id}/${row.scheme} pure HC fg`,
        );
        assert.equal(row.borderW, '1.5px');
        assert.equal(
          row.radiusMd,
          row.id === 'terminal' ? '2px' : '8px',
          'HC keeps theme radius identity',
        );
        assert.equal(
          row.strongDarker,
          true,
          `${row.id}/${row.scheme} border-strong out-contrasts border`,
        );
      }
      // High-contrast modifier preserves each theme's distinct accent identity!
      assert.notEqual(hcMatrix[0]!.accentH, hcMatrix[2]!.accentH);
      assert.notEqual(hcMatrix[2]!.accentH, hcMatrix[4]!.accentH);

      // OS @media (prefers-reduced-motion: reduce) + (prefers-contrast: more) + (prefers-color-scheme: dark).
      await cdp!.evalJson<void>(
        'window.__mediaHits = 0; window.__theme.onThemeChange(() => { window.__mediaHits++; })',
      );
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'prefers-color-scheme', value: 'dark'},
          {name: 'prefers-contrast', value: 'more'},
          {name: 'prefers-reduced-motion', value: 'reduce'},
        ],
      });

      const mediaSnap = await cdp!.evalJson<{
        hits: number;
        switchingCleared: boolean;
        scheme: string;
        contrast: string;
        reducedMotion: boolean;
        enterDuration: string;
        prmFadeMs: number;
        transitionSec: number;
        slowMoEnterMs: number;
      }>(`(async () => {
      // Wait for matchMedia delivery and theme.ts's double-rAF [data-theme-switching] guard to clear.
      for (let i = 0; i < 60; i++) {
        await new Promise((r) => requestAnimationFrame(r));
        if (window.__mediaHits >= 1 && !document.documentElement.hasAttribute('data-theme-switching')) break;
      }
      const switchingCleared = !document.documentElement.hasAttribute('data-theme-switching');
      const T = window.__theme;
      const snap = T.getResolvedTheme();
      const btn = document.getElementById('btn-md');
      const probe = document.createElement('div');
      probe.style.transitionDuration = 'var(--imp-duration-normal)';
      document.body.appendChild(probe);
      const enterDuration = getComputedStyle(probe).transitionDuration;
      const fadeProbe = document.createElement('div');
      fadeProbe.style.transitionDuration = 'var(--imp-duration-fade)';
      document.body.appendChild(fadeProbe);
      const prmFadeMs = Math.round(parseFloat(getComputedStyle(fadeProbe).transitionDuration) * 1000);
      const transitionSec = parseFloat(getComputedStyle(btn).transitionDuration);

      // 0.25x slow-mo override (motionScale = 4 => 150ms * 4 = 600ms).
      T.setUserPrefs({ motionScale: 4 });
      const slowMoEnterMs = Math.round(parseFloat(getComputedStyle(probe).transitionDuration) * 1000);
      probe.remove();
      fadeProbe.remove();
      T.setUserPrefs({ motionScale: 'system' });
      return {
        hits: window.__mediaHits,
        switchingCleared,
        scheme: snap.scheme,
        contrast: snap.contrast,
        reducedMotion: snap.reducedMotion,
        enterDuration,
        prmFadeMs,
        transitionSec,
        slowMoEnterMs,
      };
    })()`);

      assert.ok(
        mediaSnap.hits >= 1,
        'OS matchMedia change notified onThemeChange',
      );
      assert.equal(
        mediaSnap.switchingCleared,
        true,
        '[data-theme-switching] cleared after OS matchMedia change',
      );
      assert.equal(mediaSnap.scheme, 'dark');
      assert.equal(mediaSnap.contrast, 'more');
      assert.equal(mediaSnap.reducedMotion, true);
      assert.ok(
        mediaSnap.transitionSec <= 0.001,
        `PRM transition ${mediaSnap.transitionSec}s`,
      );
      assert.ok(
        mediaSnap.prmFadeMs <= 80 && mediaSnap.prmFadeMs > 0,
        `PRM fade ${mediaSnap.prmFadeMs}ms <= 80ms`,
      );
      assert.equal(mediaSnap.slowMoEnterMs, 600);

      // Forced-colors emulation.
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'forced-colors', value: 'active'},
          {name: 'prefers-reduced-motion', value: 'no-preference'},
          {name: 'prefers-contrast', value: 'no-preference'},
          {name: 'prefers-color-scheme', value: 'light'},
        ],
      });
      assert.equal(
        await cdp!.evalJson<boolean>(
          'window.__theme.getResolvedTheme().forcedColors',
        ),
        true,
      );
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [{name: 'forced-colors', value: 'none'}],
      });
    });

    it('prevents label clipping at density=0.85 x text-scale=1.3 & 0.80 x 2.0, enforces 44px coarse target, supports RTL & boots without FOUC', async () => {
      for (const [density, textScale] of [
        [0.85, 1.3],
        [0.8, 2.0],
      ] as const) {
        const metrics = await cdp!.evalJson<
          Array<{
            id: string;
            clientH: number;
            scrollH: number;
            boxH: number;
            textH: number;
            clipped: boolean;
          }>
        >(`(() => {
        const T = window.__theme;
        T.applyTheme('default');
        T.setUserPrefs({ density: ${density}, textScale: ${textScale}, colorScheme: 'light', contrast: 'normal', motionScale: 'system' });
        const ids = ['btn-sm', 'btn-md', 'btn-lg', 'inp-md', 'sel-md'];
        return ids.map((id) => {
          const el = document.getElementById(id);
          const rect = el.getBoundingClientRect();
          let textH = parseFloat(getComputedStyle(el).lineHeight);
          if (el.firstChild && el.firstChild.nodeType === Node.TEXT_NODE) {
            const range = document.createRange();
            range.selectNodeContents(el);
            textH = range.getBoundingClientRect().height;
          }
          const borderY = parseFloat(getComputedStyle(el).borderTopWidth) + parseFloat(getComputedStyle(el).borderBottomWidth);
          const innerH = rect.height - borderY;
          return {
            id,
            clientH: el.clientHeight,
            scrollH: el.scrollHeight,
            boxH: rect.height,
            textH,
            clipped: el.scrollHeight > el.clientHeight + 1 || textH > innerH + 0.5,
          };
        });
      })()`);

        for (const m of metrics) {
          assert.equal(
            m.clipped,
            false,
            `clipped label in #${m.id} at density=${density} x textScale=${textScale}: ${JSON.stringify(m)}`,
          );
        }
      }

      // Touch / coarse pointer 44px minimum target size (WCAG 2.5.5 / Apple HIG).
      await cdp!.send('Emulation.setDeviceMetricsOverride', {
        width: 390,
        height: 844,
        deviceScaleFactor: 2,
        mobile: true,
      });
      await cdp!.send('Emulation.setTouchEmulationEnabled', {enabled: true});
      const coarseBtnH = await cdp!.evalJson<number>(`(() => {
      window.__theme.setUserPrefs({ density: 0.8, textScale: 0.85 });
      return document.getElementById('btn-md').getBoundingClientRect().height;
    })()`);
      assert.ok(
        coarseBtnH >= 44,
        `coarse pointer control height ${coarseBtnH}px < 44px`,
      );

      // RTL logical properties + zero-FOUC reload from persisted localStorage['imp:theme'].
      const rtlOk = await cdp!.evalJson<boolean>(`(() => {
      document.documentElement.setAttribute('dir', 'rtl');
      const box = document.getElementById('scroll-box').getBoundingClientRect();
      const first = document.getElementById('btn-sm').getBoundingClientRect();
      const second = document.getElementById('btn-md').getBoundingClientRect();
      window.__theme.applyTheme('warm-paper');
      window.__theme.setUserPrefs({ colorScheme: 'dark', contrast: 'more', density: 1.15, textScale: 1.25 });
      return first.right > second.right && first.right <= box.right + 1;
    })()`);
      assert.equal(rtlOk, true, 'RTL flex + logical insets mirror cleanly');

      await reloadAndWait();
      const postReload = await cdp!.evalJson<{
        boot: {
          theme: string;
          scheme: string;
          contrast: string;
          colorScheme: string;
          density: string;
          textScale: string;
          themeColors: {media: string | null; content: string | null}[];
          hasBody: boolean;
        };
        scheme: string;
        density: number;
        textScale: number;
        csp: string[];
      }>(`(() => {
      const s = window.__theme.getResolvedTheme();
      return {
        boot: window.__bootAttrs,
        scheme: s.scheme,
        density: s.density,
        textScale: s.textScale,
        csp: window.__cspViolations,
      };
    })()`);
      assert.deepEqual(postReload, {
        boot: {
          theme: 'warm-paper',
          scheme: 'dark',
          contrast: 'more',
          colorScheme: 'dark',
          density: '1.15',
          textScale: '1.25',
          themeColors: [
            {media: null, content: '#050607'},
          ],
          hasBody: false,
        },
        scheme: 'dark',
        density: 1.15,
        textScale: 1.25,
        csp: [],
      });

      // Late custom-theme registration activates stored plugin id even after an early setUserPrefs().
      await cdp!.evalJson<void>(
        `localStorage.setItem('imp:theme', JSON.stringify({ theme: 'late-plugin', scheme: 'light', contrast: 'normal', density: 1, textScale: 1 }))`,
      );
      await reloadAndWait();
      const lateTheme = await cdp!.evalJson<{
        before: string;
        storedBeforeReg: string;
        after: string;
      }>(`(() => {
      const T = window.__theme;
      const before = T.getResolvedTheme().id;
      T.setUserPrefs({ density: 1.05 });
      const storedBeforeReg = JSON.parse(localStorage.getItem('imp:theme')).theme;
      T.registerTheme({
        schemaVersion: 1,
        id: 'late-plugin',
        title: 'Late Plugin',
        mode: 'both',
        light: { '--imp-accent': 'oklch(0.465 0.172 268)', '--imp-accent-text': 'oklch(0.440 0.165 268)' },
      });
      return { before, storedBeforeReg, after: T.getResolvedTheme().id };
    })()`);
      assert.deepEqual(lateTheme, {
        before: 'default',
        storedBeforeReg: 'late-plugin',
        after: 'late-plugin',
      });
    });

    it('suppresses transitionrun without forced reflow, protects [hidden] & [popover]::backdrop, and handles scheme-scoped custom non-color tokens', async () => {
      await cdp!.send('Emulation.setDeviceMetricsOverride', {
        width: 1280,
        height: 800,
        deviceScaleFactor: 2,
        mobile: false,
      });
      // 1. Double-rAF transition suppression with zero intervening synchronous getComputedStyle.
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'prefers-color-scheme', value: 'light'},
          {name: 'prefers-contrast', value: 'no-preference'},
          {name: 'prefers-reduced-motion', value: 'no-preference'},
          {name: 'forced-colors', value: 'none'},
        ],
      });
      const noTransition = await cdp!.evalJson<{
        runs: number;
        switchingCleared: boolean;
        hiddenDisplays: string[];
        dialogScrimAlpha: number;
        popoverBackdrop: string;
      }>(`(async () => {
      const T = window.__theme;
      T.setTheme({ theme: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, reducedMotion: false });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const btn = document.getElementById('btn-md');
      let runs = 0;
      const onRun = () => { runs++; };
      btn.addEventListener('transitionrun', onRun);
      // Switch theme + scheme WITHOUT calling getComputedStyle before rAF.
      T.setTheme({ theme: 'terminal', scheme: 'dark' });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      btn.removeEventListener('transitionrun', onRun);
      const switchingCleared = !document.documentElement.hasAttribute('data-theme-switching');

      // 2. [hidden] controls must render display: none across @layer reset/base.
      const hiddenDisplays = ['hidden-btn', 'hidden-inp', 'hidden-sel'].map(
        (id) => getComputedStyle(document.getElementById(id)).display,
      );

      // 3. Modal <dialog>::backdrop has scrim; non-modal [popover]::backdrop stays transparent.
      const dlg = document.getElementById('dlg');
      dlg.showModal();
      const dlgBg = getComputedStyle(dlg, '::backdrop').backgroundColor;
      dlg.close();
      const pop = document.getElementById('pop');
      pop.showPopover();
      const popoverBackdrop = getComputedStyle(pop, '::backdrop').backgroundColor;
      pop.hidePopover();
      const cv = document.getElementById('cv');
      const ctx = cv.getContext('2d', { willReadFrequently: true });
      ctx.clearRect(0, 0, 1, 1);
      ctx.fillStyle = dlgBg;
      ctx.fillRect(0, 0, 1, 1);
      const dialogScrimAlpha = ctx.getImageData(0, 0, 1, 1).data[3];

      return { runs, switchingCleared, hiddenDisplays, dialogScrimAlpha, popoverBackdrop };
    })()`);
      assert.equal(
        noTransition.runs,
        0,
        'zero transitionrun events across unforced theme switch',
      );
      assert.equal(noTransition.switchingCleared, true);
      assert.deepEqual(noTransition.hiddenDisplays, ['none', 'none', 'none']);
      assert.ok(
        noTransition.dialogScrimAlpha >= 90,
        `modal <dialog> scrim alpha ${noTransition.dialogScrimAlpha}`,
      );
      assert.equal(noTransition.popoverBackdrop, 'rgba(0, 0, 0, 0)');

      // 4. Custom mode:'both' scheme-specific non-color overrides (system dark, light-only fallback
      //    without revert-layer IACVT, HC border-width 1.5px sovereignty, per-scheme fonts, and '0' radius).
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'prefers-color-scheme', value: 'dark'},
          {name: 'prefers-contrast', value: 'no-preference'},
        ],
      });
      const customNonColor = await cdp!.evalJson<{
        sysDarkRadiusLg: string;
        sysDarkRadiusMd: string;
        sysDarkFontMono: string;
        lightRadiusMd: string;
        lightRadiusLg: string;
        lightFontMono: string;
        hcBorderWidth: string;
        zeroRadii: string[];
      }>(`(async () => {
      const T = window.__theme;
      const diags = T.registerTheme({
        schemaVersion: 1,
        id: 'split-geom',
        title: 'Split Geom',
        mode: 'both',
        light: {
          '--imp-radius-md': '14px',
          '--imp-border-width': '2px',
          '--imp-font-mono': 'Menlo, monospace',
        },
        dark: {
          '--imp-radius-lg': '20px',
          '--imp-border-width': '1px',
          '--imp-font-mono': 'Consolas, monospace',
        },
      });
      if (diags.length > 0) throw new Error(JSON.stringify(diags));
      T.setTheme({ theme: 'split-geom', scheme: 'system', contrast: 'normal' });
      await new Promise((r) => requestAnimationFrame(r));
      const btn = document.getElementById('btn-md');
      const card = document.getElementById('card');
      const sysDarkRadiusLg = getComputedStyle(card).borderTopLeftRadius;
      const sysDarkRadiusMd = getComputedStyle(btn).borderTopLeftRadius;
      const sysDarkFontMono = T.getResolvedTheme().fontMono;

      T.setTheme({ scheme: 'light' });
      const lightRadiusMd = getComputedStyle(btn).borderTopLeftRadius;
      const lightRadiusLg = getComputedStyle(card).borderTopLeftRadius;
      const lightFontMono = T.getResolvedTheme().fontMono;

      T.setTheme({ scheme: 'dark', contrast: 'more' });
      const hcBorderWidth = getComputedStyle(btn).getPropertyValue('--imp-border-width').trim();

      // Unitless '0' radius normalized to '0px' keeps derived xs/xl/concentric valid lengths.
      T.applyTheme({
        schemaVersion: 1,
        id: 'square-edge',
        title: 'Square Edge',
        mode: 'both',
        shared: { '--imp-radius-sm': '0', '--imp-radius-md': '0', '--imp-radius-lg': '0' },
      });
      T.setTheme({ contrast: 'normal' });
      // Non-vacuous +5px calc probe: IACVT would revert border-radius to '0px' instead of '5px'.
      const zeroRadii = ['--imp-radius-xs', '--imp-radius-xl', '--imp-radius-concentric'].map((tok) => {
        const p = document.createElement('div');
        p.setAttribute('data-concentric', '');
        p.style.setProperty('--imp-radius-outer', 'var(--imp-radius-lg)');
        p.style.setProperty('--imp-radius-pad', '4px');
        p.style.borderRadius = 'calc(var(' + tok + ') + 5px)';
        document.body.appendChild(p);
        const v = getComputedStyle(p).borderTopLeftRadius;
        p.remove();
        return v;
      });

      return {
        sysDarkRadiusLg,
        sysDarkRadiusMd,
        sysDarkFontMono,
        lightRadiusMd,
        lightRadiusLg,
        lightFontMono,
        hcBorderWidth,
        zeroRadii,
      };
    })()`);
      assert.equal(
        customNonColor.sysDarkRadiusLg,
        '20px',
        'system dark applies dark-only radius-lg',
      );
      assert.equal(
        customNonColor.sysDarkRadiusMd,
        '8px',
        'light-only radius-md restores :root 8px in dark',
      );
      assert.equal(customNonColor.sysDarkFontMono, 'Consolas, monospace');
      assert.equal(
        customNonColor.lightRadiusMd,
        '14px',
        'explicit light applies light-only radius-md',
      );
      assert.equal(
        customNonColor.lightRadiusLg,
        '12px',
        'dark-only radius-lg restores :root 12px in light',
      );
      assert.equal(customNonColor.lightFontMono, 'Menlo, monospace');
      assert.equal(
        customNonColor.hcBorderWidth,
        '1.5px',
        'HC 1.5px border beats custom dark border-width: 1px',
      );
      assert.deepEqual(customNonColor.zeroRadii, ['5px', '5px', '5px']);

      // Also verify OS prefers-contrast: more beats custom dark border-width: 1px.
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'prefers-color-scheme', value: 'dark'},
          {name: 'prefers-contrast', value: 'more'},
        ],
      });
      const mediaHcBorder = await cdp!.evalJson<string>(`(() => {
      window.__theme.setTheme({ theme: 'split-geom', scheme: 'system', contrast: 'system' });
      return getComputedStyle(document.getElementById('btn-md')).getPropertyValue('--imp-border-width').trim();
    })()`);
      assert.equal(
        mediaHcBorder,
        '1.5px',
        'prefers-contrast: more 1.5px beats custom border-width: 1px',
      );
    });

    it('syncs <meta name="theme-color"> in 1 frame (pre-paint, themes, schemes, contrast & OS flip) and preserves full-bleed viewport-fit=cover', async () => {
      // 1. Pre-paint zero-FOUC theme-color: store dark terminal, reload, verify before body parses.
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'prefers-color-scheme', value: 'light'},
          {name: 'prefers-contrast', value: 'no-preference'},
        ],
      });
      await cdp!.evalJson<boolean>(`(() => {
        localStorage.setItem(window.__theme.THEME_STORAGE_KEY, JSON.stringify({
          theme: 'terminal', scheme: 'dark', contrast: 'normal',
        }));
        return true;
      })()`);
      await reloadAndWait();

      const prePaint = await cdp!.evalJson<{
        hasBody: boolean;
        viewport: string;
        themeColors: {media: string | null; content: string | null}[];
        expected: string;
        bodyH: number;
        innerH: number;
        bodyMargin: string;
      }>(`(() => {
        const expected = window.__theme.getResolvedTheme().colors['--imp-surface-1'];
        return {
          hasBody: window.__bootAttrs.hasBody,
          viewport: document.querySelector('meta[name="viewport"]')?.getAttribute('content') ?? '',
          themeColors: window.__bootAttrs.themeColors,
          expected,
          bodyH: Math.round(document.body.getBoundingClientRect().height),
          innerH: window.innerHeight,
          bodyMargin: getComputedStyle(document.body).margin,
        };
      })()`);
      assert.equal(prePaint.hasBody, false, 'bootstrap synced theme-color before body parse');
      assert.match(prePaint.viewport, /viewport-fit=cover/);
      assert.doesNotMatch(prePaint.viewport, /interactive-widget=resizes-content/);
      assert.equal(prePaint.themeColors.length, 1);
      assert.equal(prePaint.themeColors[0]!.media, null);
      assert.equal(prePaint.themeColors[0]!.content, prePaint.expected);
      assert.equal(prePaint.bodyMargin, '0px');
      assert.ok(prePaint.bodyH >= prePaint.innerH, 'body fills full 100dvb edge-to-edge');

      // 2. Runtime 1-frame sync across default, warm-paper, terminal, custom theme, contrast=more & system.
      const runtime = await cdp!.evalJson<{
        checks: {label: string; active: string; expected: string; ok: boolean}[];
        systemSingle: {count: number; content: string; expLight: string; colorSchemeMeta: string};
        createdFallback: string;
        createdExpected: string;
      }>(`(() => {
        const T = window.__theme;
        const activeThemeColor = () => {
          const ms = document.querySelectorAll('meta[name="theme-color"]');
          return ms.length === 1 && !ms[0].getAttribute('media') ? (ms[0].getAttribute('content') ?? '') : '';
        };
        const checks = [];
        for (const id of ['default', 'warm-paper', 'terminal', 'terminal-one-dark']) {
          for (const scheme of ['light', 'dark']) {
            for (const contrast of ['normal', 'more']) {
              const snap = T.setTheme({ theme: id, scheme, contrast });
              const active = activeThemeColor();
              const expected = snap.colors['--imp-surface-1'];
              checks.push({ label: id + '/' + scheme + '/' + contrast, active, expected, ok: active === expected });
            }
          }
        }
        // Custom theme manifest syncs its exact custom --imp-surface-1 in the same frame.
        const customSnap = T.applyTheme({
          schemaVersion: 1,
          id: 'chrome-tint',
          title: 'Chrome Tint',
          mode: 'both',
          light: { '--imp-bg': 'oklch(0.935 0.008 160)', '--imp-surface-1': 'oklch(0.968 0.006 160)' },
          dark: { '--imp-bg': 'oklch(0.142 0.008 160)', '--imp-surface-1': 'oklch(0.182 0.009 160)' },
        });
        T.setUserPrefs({ colorScheme: 'dark', contrast: 'normal' });
        const cDark = T.getResolvedTheme().colors['--imp-surface-1'];
        checks.push({ label: 'custom/dark', active: activeThemeColor(), expected: cDark, ok: activeThemeColor() === cDark && customSnap.id === 'chrome-tint' });

        // System scheme keeps a single authoritative theme-color tag synced to active OS scheme + light dark meta.
        const expLight = T.setTheme({ theme: 'warm-paper', scheme: 'light', contrast: 'normal' }).colors['--imp-surface-1'];
        T.setTheme({ theme: 'warm-paper', scheme: 'system', contrast: 'normal' });
        const ms = document.querySelectorAll('meta[name="theme-color"]');
        const content = ms[0]?.getAttribute('content') ?? '';
        const colorSchemeMeta = document.querySelector('meta[name="color-scheme"]')?.getAttribute('content') ?? '';

        // Auto-creates <meta name="theme-color"> if a document omitted it.
        const saved = [...document.querySelectorAll('meta[name="theme-color"]')];
        saved.forEach((m) => m.remove());
        const fbSnap = T.setTheme({ theme: 'default', scheme: 'dark', contrast: 'normal' });
        const created = document.querySelector('meta[name="theme-color"]');
        const createdFallback = created?.getAttribute('content') ?? '';
        created?.remove();
        saved.forEach((m) => document.head.appendChild(m));
        T.setTheme({ theme: 'default', scheme: 'system', contrast: 'system' });
        return {
          checks,
          systemSingle: { count: ms.length, content, expLight, colorSchemeMeta },
          createdFallback,
          createdExpected: fbSnap.colors['--imp-surface-1'],
        };
      })()`);
      assert.deepEqual(
        runtime.checks.filter((c) => !c.ok),
        [],
        'all 13 theme/scheme/contrast switches synced theme-color synchronously',
      );
      assert.equal(runtime.systemSingle.count, 1);
      assert.equal(runtime.systemSingle.content, runtime.systemSingle.expLight);
      assert.equal(runtime.systemSingle.colorSchemeMeta, 'light dark');
      assert.equal(runtime.createdFallback, runtime.createdExpected);

      // 3. OS prefers-color-scheme flip under scheme='system' matches active dark surface-1 immediately.
      await cdp!.send('Emulation.setEmulatedMedia', {
        features: [
          {name: 'prefers-color-scheme', value: 'dark'},
          {name: 'prefers-contrast', value: 'no-preference'},
        ],
      });
      const osFlip = await cdp!.evalJson<{active: string; expected: string; surface1Css: string}>(`(async () => {
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        let active = '';
        for (const m of document.querySelectorAll('meta[name="theme-color"]')) {
          const media = m.getAttribute('media');
          if (!media || matchMedia(media).matches) { active = m.getAttribute('content') ?? ''; break; }
        }
        const probe = document.createElement('div');
        probe.style.backgroundColor = 'var(--imp-surface-1)';
        document.body.appendChild(probe);
        const cv = document.createElement('canvas');
        cv.width = cv.height = 1;
        const ctx = cv.getContext('2d');
        ctx.fillStyle = getComputedStyle(probe).backgroundColor;
        ctx.fillRect(0, 0, 1, 1);
        const px = [...ctx.getImageData(0, 0, 1, 1).data.slice(0, 3)];
        probe.remove();
        const surface1Css = '#' + px.map((n) => n.toString(16).padStart(2, '0')).join('');
        localStorage.removeItem(window.__theme.THEME_STORAGE_KEY);
        return { active, expected: window.__theme.getResolvedTheme().colors['--imp-surface-1'], surface1Css };
      })()`);
      assert.equal(osFlip.active, osFlip.expected);
      assert.equal(osFlip.active, osFlip.surface1Css);
    });

    it('enforces unlayered [hidden] across @layer components, @layer widgets & adoptedStyleSheets while preserving hidden="until-found"', async () => {
      const res = await cdp!.evalJson<{
        hiddenDisplays: Record<string, string>;
        hiddenHeights: Record<string, number>;
        unhiddenDisplays: Record<string, string>;
        untilFoundDisplay: string;
        untilFoundContentVisibility: string;
        cspViolations: string[];
      }>(`(async () => {
        const compLinks = ['/components/input.css', '/components/button.css', '/components/tabs.css', '/components/switch.css'].map((href) => {
          const link = document.createElement('link');
          link.rel = 'stylesheet';
          link.href = href;
          return link;
        });
        await Promise.all(compLinks.map((link) => new Promise((resolve, reject) => {
          link.addEventListener('load', () => resolve(), { once: true });
          link.addEventListener('error', () => reject(new Error('failed to load ' + link.href)), { once: true });
          document.head.appendChild(link);
        })));
        const host = document.createElement('div');
        host.className = 'w-scope';
        const mk = (tag, cls, attrs = {}) => {
          const el = document.createElement(tag);
          if (cls) el.className = cls;
          for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
          el.textContent = 'probe';
          host.appendChild(el);
          return el;
        };
        const sheet = new CSSStyleSheet();
        sheet.replaceSync('@layer widgets { .w-scope .adopted-w.adopted-hi { display: grid; } }');
        const prevSheets = [...document.adoptedStyleSheets];
        document.adoptedStyleSheets = [...prevSheets, sheet];
        document.body.appendChild(host);
        try {
          const els = {
            impInput: mk('imp-input', '', { hidden: '' }),
            impButton: mk('imp-button', '', { hidden: '' }),
            impTabs: mk('imp-tabs', '', { hidden: '' }),
            impSwitch: mk('imp-switch', '', { hidden: '' }),
            widgetFlex: mk('div', 'w-flex', { hidden: '' }),
            widgetGrid: mk('div', 'w-grid', { hidden: '' }),
            widgetBlock: mk('div', 'w-block', { hidden: '' }),
            widgetInlineFlex: mk('div', 'w-inline-flex', { hidden: '' }),
            widgetHiSpec: mk('div', 'w-hi w-spec', { hidden: '' }),
            adoptedWidget: mk('div', 'adopted-w adopted-hi', { hidden: '' }),
          };
          const untilFound = mk('div', 'w-block', { hidden: 'until-found' });
          const hiddenDisplays = {};
          const hiddenHeights = {};
          for (const [k, el] of Object.entries(els)) {
            hiddenDisplays[k] = getComputedStyle(el).display;
            hiddenHeights[k] = el.getBoundingClientRect().height;
          }
          const untilFoundCs = getComputedStyle(untilFound);
          const untilFoundDisplay = untilFoundCs.display;
          const untilFoundContentVisibility = untilFoundCs.contentVisibility;
          const unhiddenDisplays = {};
          for (const [k, el] of Object.entries(els)) {
            el.hidden = false;
            unhiddenDisplays[k] = getComputedStyle(el).display;
          }
          return {
            hiddenDisplays,
            hiddenHeights,
            unhiddenDisplays,
            untilFoundDisplay,
            untilFoundContentVisibility,
            cspViolations: [...window.__cspViolations],
          };
        } finally {
          host.remove();
          document.adoptedStyleSheets = prevSheets;
          for (const link of compLinks) link.remove();
        }
      })()`);

      assert.deepEqual(res.cspViolations, []);
      for (const [k, display] of Object.entries(res.hiddenDisplays)) {
        assert.equal(display, 'none', `${k}[hidden] must compute display: none`);
        assert.equal(res.hiddenHeights[k], 0, `${k}[hidden] must occupy 0px height`);
      }
      assert.equal(res.unhiddenDisplays['impInput'], 'inline-flex');
      assert.equal(res.unhiddenDisplays['impButton'], 'inline-flex');
      assert.equal(res.unhiddenDisplays['impTabs'], 'flex');
      assert.equal(res.unhiddenDisplays['impSwitch'], 'inline-flex');
      assert.equal(res.unhiddenDisplays['widgetFlex'], 'flex');
      assert.equal(res.unhiddenDisplays['widgetGrid'], 'grid');
      assert.equal(res.unhiddenDisplays['widgetBlock'], 'block');
      assert.equal(res.unhiddenDisplays['widgetInlineFlex'], 'inline-flex');
      assert.equal(res.unhiddenDisplays['widgetHiSpec'], 'flex');
      assert.equal(res.unhiddenDisplays['adoptedWidget'], 'grid');
      assert.notEqual(
        res.untilFoundDisplay,
        'none',
        'hidden="until-found" must not be forced to display: none',
      );
      assert.equal(
        res.untilFoundContentVisibility,
        'hidden',
        'hidden="until-found" must keep UA content-visibility: hidden',
      );
    });
  },
);
