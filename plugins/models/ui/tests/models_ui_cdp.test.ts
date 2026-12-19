// Real headless Chrome CDP E2E + full craft matrix for plugins/models/ui:
// models.quota_pill, models.quota, models.omnibox.models registered via ui/core/widgets,
// 3 themes (default/warm-paper/terminal) x light/dark x data-contrast=more x dir=rtl x forced-colors
// x prefers-reduced-motion x >=44x44px coarse targets x <=1px overflow (2560..320px) x 20x 0-leak teardown x XSS/URL defense.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const ROOT = resolve(TEST_DIR, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';

function findChrome(): string | null {
  for (const p of [
    process.env['IMP_CHROME_BIN'],
    process.env['CHROME_BIN'],
    '/usr/bin/google-chrome',
    '/usr/bin/google-chrome-stable',
    '/usr/bin/chromium',
    '/usr/bin/chromium-browser',
  ]) {
    if (p && existsSync(p)) return p;
  }
  return null;
}

function makeTempProfileDir(): string {
  const base = process.env['SWARM_TMP_ROOT'] || process.env['TEST_TMPDIR'] || tmpdir();
  mkdirSync(base, { recursive: true });
  return mkdtempSync(join(base, 'imp-models-ui-cdp-'));
}

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
};

const COMPONENT_CSS = [
  'icon', 'badge', 'button', 'input', 'select', 'tabs', 'kpi', 'meter',
  'plot', 'table', 'list', 'row', 'popover', 'tooltip', 'drawer', 'skeleton', 'state_card',
  'toast', 'omnibox',
];

const HARNESS_HTML = `<!doctype html>
<html lang="en" data-theme="default" data-scheme="light" data-density="comfortable" data-contrast="normal">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Models Quota UI CDP Harness</title>
  <link rel="stylesheet" href="/ui/theme/layers.css">
  <link rel="stylesheet" href="/ui/theme/reset.css">
  <link rel="stylesheet" href="/ui/theme/scales.css">
  <link rel="stylesheet" href="/ui/theme/tokens.css">
  <link rel="stylesheet" href="/ui/theme/base.css">
  <link rel="stylesheet" href="/ui/theme/themes/default.css">
  <link rel="stylesheet" href="/ui/theme/themes/warm-paper.css">
  <link rel="stylesheet" href="/ui/theme/themes/terminal.css">
  ${COMPONENT_CSS.map((c) => `<link rel="stylesheet" href="/ui/components/${c}.css">`).join('\n  ')}
  <link rel="stylesheet" href="/plugins/models/ui/quota.css">
  <style>
    html[data-scheme='light'] { color-scheme: light; }
    html[data-scheme='dark'] { color-scheme: dark; }
    body {
      margin: 0;
      background: var(--imp-bg);
      color: var(--imp-fg);
      font-family: var(--imp-font-sans);
      overflow-x: clip;
    }
    #topbar {
      display: flex;
      align-items: center;
      justify-content: flex-end;
      min-block-size: calc(var(--imp-control-md) + var(--imp-space-0h));
      padding-inline: var(--imp-space-2);
      background: var(--imp-surface-1);
      border-block-end: var(--imp-border-width) solid var(--imp-border-subtle);
    }
    #main { min-inline-size: 0; }
    #bottombar {
      padding: var(--imp-space-2);
      background: var(--imp-surface-1);
      border-block-start: var(--imp-border-width) solid var(--imp-border-subtle);
    }
  </style>
  <script type="importmap">
  {
    "imports": {
      "@imp/core/": "/ui/core/",
      "@imp/theme": "/ui/theme/index.js",
      "@imp/theme/": "/ui/theme/",
      "@imp/components/": "/ui/components/"
    }
  }
  </script>
</head>
<body>
  <div id="topbar"></div>
  <main id="main"></main>
  <div id="bottombar"></div>
  <script type="module">
    import '@imp/components/omnibox.js';
    import * as modelsUi from '/plugins/models/ui/index.js';
    import { createWidgetRegistry } from '@imp/core/widgets.js';
    import { createDispatcher } from '@imp/core/dispatch.js';
    import { signal } from '@imp/core/reactive.js';
    import { setTheme, setUserPrefs } from '@imp/theme';
    globalThis.__test = { modelsUi, createWidgetRegistry, createDispatcher, signal, setTheme, setUserPrefs };
  </script>
</body>
</html>`;

function resolveServedFile(urlPath: string): string | null {
  const clean = normalize((urlPath.split('?')[0] ?? '/')).replace(/^\/+/, '');
  if (clean.includes('..')) return null;
  const distCandidate = clean
    .replace(/^ui\/(core|components|theme)\/([^/]+\.js)$/, 'ui/$1/dist/$2')
    .replace(/^ui\/core\/(webmcp)\/([^/]+\.js)$/, 'ui/core/$1/dist/$2')
    .replace(/^plugins\/models\/ui\/([^/]+\.js)$/, 'plugins/models/ui/dist/$1');
  for (const rel of [distCandidate, clean]) {
    const abs = join(ROOT, rel);
    if (abs.startsWith(ROOT) && existsSync(abs)) return abs;
  }
  return null;
}

class CdpClient {
  readonly ws: WebSocket;
  seq = 0;
  readonly pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  readonly consoleErrors: string[] = [];
  readonly pageErrors: string[] = [];

  constructor(wsUrl: string) {
    this.ws = new WebSocket(wsUrl);
  }

  async connect(): Promise<void> {
    await new Promise<void>((res, rej) => {
      this.ws.addEventListener('open', () => res(), { once: true });
      this.ws.addEventListener('error', () => rej(new Error('CDP websocket error')), { once: true });
    });
    this.ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number;
        result?: Record<string, unknown>;
        error?: { message?: string };
        method?: string;
        params?: Record<string, unknown>;
      };
      if (msg.id !== undefined && this.pending.has(msg.id)) {
        const entry = this.pending.get(msg.id)!;
        this.pending.delete(msg.id);
        if (msg.error) entry.rej(new Error(msg.error.message ?? 'CDP error'));
        else entry.res(msg.result ?? {});
      } else if (msg.method === 'Runtime.exceptionThrown') {
        const det = msg.params?.['exceptionDetails'] as { text?: string } | undefined;
        this.pageErrors.push(det?.text ?? 'exception');
      } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
        const args = (msg.params?.['args'] as Array<{ value?: unknown; description?: string }> | undefined) ?? [];
        this.consoleErrors.push(args.map((a) => String(a.value ?? a.description ?? '')).join(' '));
      }
    });
    await this.send('Page.enable');
    await this.send('Runtime.enable');
    await this.setViewport(1280, 800, false);
  }

  send(method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    const id = ++this.seq;
    return new Promise((res, rej) => {
      this.pending.set(id, { res, rej });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval<T = unknown>(expression: string): Promise<T> {
    const out = (await this.send('Runtime.evaluate', {
      expression: `(async () => { ${expression} })()`,
      awaitPromise: true,
      returnByValue: true,
    })) as {
      result?: { value?: T };
      exceptionDetails?: { text?: string; exception?: { description?: string } };
    };
    if (out.exceptionDetails) {
      throw new Error(`CDP eval error: ${out.exceptionDetails.exception?.description ?? out.exceptionDetails.text}`);
    }
    return out.result?.value as T;
  }

  async pressKey(key: string, code: string, vk: number): Promise<void> {
    await this.send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk });
    await this.send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk });
  }

  async setViewport(width: number, height: number, mobile = false): Promise<void> {
    await this.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await this.eval('await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));');
  }

  close(): void {
    try {
      this.ws.close();
    } catch {
      // ignore
    }
  }
}

function waitForWsUrl(proc: ChildProcess): Promise<string> {
  return new Promise((res, rej) => {
    let buf = '';
    const timer = setTimeout(() => rej(new Error(`Timed out waiting for Chrome WS: ${buf}`)), 15_000);
    proc.stderr?.on('data', (chunk: Buffer) => {
      buf += String(chunk);
      const m = buf.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m?.[1]) {
        clearTimeout(timer);
        res(m[1]);
      }
    });
    proc.once('exit', (code) => {
      clearTimeout(timer);
      rej(new Error(`Chrome exited early (${code}): ${buf}`));
    });
  });
}

const chromeBin = findChrome();
if (!chromeBin && REQUIRE_CDP) {
  throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary was found');
}

describe('plugins/models/ui headless Chrome CDP suite', { skip: !chromeBin }, () => {
  let server: Server | undefined;
  let profileDir: string | undefined;
  let chromeProc: ChildProcess | undefined;
  let cdp!: CdpClient;
  const missingUrls: string[] = [];

  before(async () => {
    server = createServer((req, res) => {
      const url = req.url ?? '/';
      if (url === '/' || url.startsWith('/?')) {
        res.writeHead(200, { 'content-type': MIME['.html'] });
        res.end(HARNESS_HTML);
        return;
      }
      if (url === '/favicon.ico') {
        res.writeHead(204);
        res.end();
        return;
      }
      const file = resolveServedFile(url);
      if (!file) {
        missingUrls.push(url);
        res.writeHead(404);
        res.end('not found');
        return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
      res.end(readFileSync(file));
    });
    await new Promise<void>((r) => server!.listen(0, '127.0.0.1', () => r()));
    const port = (server.address() as AddressInfo).port;

    profileDir = makeTempProfileDir();
    chromeProc = spawn(
      chromeBin!,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        '--remote-debugging-port=0',
        `--user-data-dir=${profileDir}`,
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const browserWs = await waitForWsUrl(chromeProc);
    const httpBase = browserWs.replace(/^ws:/, 'http:').replace(/\/devtools\/browser\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{
      type?: string;
      webSocketDebuggerUrl?: string;
    }>;
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page?.webSocketDebuggerUrl, 'expected page target');

    cdp = new CdpClient(page.webSocketDebuggerUrl);
    await cdp.connect();
    await cdp.send('Page.navigate', { url: `http://127.0.0.1:${port}/` });
    const ready = await cdp.eval<boolean>(`
      const deadline = Date.now() + 6000;
      while (!globalThis.__test && Date.now() < deadline) await new Promise((r) => setTimeout(r, 25));
      return Boolean(globalThis.__test);
    `);
    assert.ok(
      ready,
      `harness load failed: 404=${JSON.stringify(missingUrls)} console=${JSON.stringify(cdp.consoleErrors)} page=${JSON.stringify(cdp.pageErrors)}`,
    );
  });

  after(async () => {
    try {
      await cdp?.send('Browser.close');
    } catch {
      // Browser may already be closing.
    }
    cdp?.close();
    if (chromeProc && chromeProc.exitCode === null) {
      await Promise.race([
        new Promise<void>((r) => chromeProc!.once('exit', () => r())),
        new Promise<void>((r) => setTimeout(r, 800)),
      ]);
      if (chromeProc.exitCode === null) {
        chromeProc.kill('SIGKILL');
        await new Promise<void>((r) => chromeProc!.once('exit', () => r()));
      }
    }
    if (server) await new Promise<void>((r) => server!.close(() => r()));
    if (profileDir) {
      for (let i = 0; i < 8 && existsSync(profileDir); i++) {
        try {
          rmSync(profileDir, { recursive: true, force: true });
        } catch {
          await new Promise<void>((r) => setTimeout(r, 60));
        }
      }
      assert.equal(existsSync(profileDir), false, 'expected temp Chrome profile directory cleaned up');
    }
  });

  it('models.quota_pill: 20x20 icon-only glyph (0 text), all 6 CVD states, live aria/tooltip, hover popover, ArrowDown/Esc & click->?view=quota', async () => {
    const res = await cdp.eval<{
      triggerW: number;
      triggerH: number;
      iconW: number;
      iconH: number;
      states: Array<{ name: string; severity: string; marker: string; markerHidden: boolean; text: string; aria: string; tooltip: string }>;
      hoverOpened: boolean;
      hoverStoleFocus: boolean;
      rows: string[];
      meterCount: number;
      arrowOpened: boolean;
      arrowFocusedRow: boolean;
      escClosed: boolean;
      escRestoredFocus: boolean;
      refreshes: number;
      navs: Array<{ url: string; view: string; pool?: string }>;
    }>(`
      const topbar = document.getElementById('topbar');
      topbar.replaceChildren();
      const pill = document.createElement('imp-models-quota-pill');
      topbar.append(pill);

      const NOW = 1_800_000_000_000;
      const MIN = 60_000;
      const HR = 3_600_000;
      const trigger = pill.triggerElement;
      const tr = trigger.getBoundingClientRect();
      const ic = trigger.querySelector('[data-part="dial"]').getBoundingClientRect();
      const tooltipEl = pill.querySelector('imp-tooltip');

      const states = [];
      const snap = (name) => states.push({
        name,
        severity: pill.dataset.severity,
        marker: pill.dataset.marker,
        markerHidden: pill.querySelector('[data-part="marker"]').hidden,
        text: trigger.textContent.trim(),
        aria: trigger.getAttribute('aria-label'),
        tooltip: tooltipEl.textContent.trim(),
      });

      pill.setData({}, NOW);
      snap('empty');
      pill.setData({ buckets: [{ bucket_key: 'a:ok', display_name: 'Alpha OK', provider: 'a', remaining_fraction: 0.84, updated_ms: NOW - MIN }] }, NOW);
      snap('ok');
      pill.setData({ buckets: [{ bucket_key: 'a:stale', display_name: 'Alpha Stale', provider: 'a', remaining_fraction: 0.84, updated_ms: NOW - 25 * MIN }] }, NOW);
      snap('stale');
      pill.setData({ buckets: [{ bucket_key: 'a:warn', display_name: 'Alpha Low', provider: 'a', remaining_fraction: 0.19, reset_time_ms: NOW + 2 * HR, updated_ms: NOW - MIN }] }, NOW);
      snap('warn');
      pill.setData({ buckets: [{ bucket_key: 'a:crit', display_name: 'Alpha Critical', provider: 'a', remaining_fraction: 0.05, reset_time_ms: NOW + 2 * HR, updated_ms: NOW - MIN }] }, NOW);
      snap('danger');
      pill.setData({
        buckets: [
          { bucket_key: 'p:ok', display_name: 'Pool Healthy', provider: 'a', remaining_fraction: 0.9, updated_ms: NOW - MIN },
          { bucket_key: 'p:stale', display_name: 'Pool Stale', provider: 'a', remaining_fraction: 0.6, updated_ms: NOW - 22 * MIN },
          { bucket_key: 'p:warn', display_name: 'Pool Low', provider: 'a', remaining_fraction: 0.2, updated_ms: NOW - MIN },
          { bucket_key: 'p:crit', display_name: 'Pool Crit', provider: 'a', remaining_fraction: 0.04, updated_ms: NOW - MIN },
          { bucket_key: 'slot:blk', display_name: 'Slot Blocked', provider: 'a', remaining_fraction: 0.5, updated_ms: NOW - MIN, meta: { poolKind: 'slot', circuitOpenUntilMs: NOW + 8 * MIN } },
        ],
      }, NOW);
      snap('blocked');

      let refreshes = 0;
      const navs = [];
      pill.addEventListener('imp-quota-refresh', () => { refreshes++; });
      pill.addEventListener('imp-quota-navigate', (e) => navs.push(e.detail));

      // Hover opens popover without stealing focus from document.body
      document.body.tabIndex = -1;
      document.body.focus();
      trigger.dispatchEvent(new PointerEvent('pointerenter', { bubbles: false, pointerType: 'mouse' }));
      await new Promise((r) => requestAnimationFrame(r));
      const hoverOpened = pill.popoverOpen;
      const hoverStoleFocus = document.activeElement !== document.body;
      const rows = [...pill.querySelectorAll('[data-part="pool-row"]')].map((r) => r.dataset.bucketKey);
      const meterCount = pill.querySelectorAll('[data-part="pool-meter"]').length;

      pill.querySelector('[data-part="refresh"]').click();
      // Click first pool row -> deep-links ?view=quota&tab=slots&focus=slot%3Ablk
      pill.querySelector('[data-part="pool-row"]').click();

      // Keyboard ArrowDown opens popover and focuses first row; Escape closes & restores focus to trigger
      trigger.focus();
      trigger.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }));
      await new Promise((r) => requestAnimationFrame(r));
      const arrowOpened = pill.popoverOpen;
      const arrowFocusedRow = document.activeElement === pill.querySelector('[data-part="pool-row"]');
      document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await new Promise((r) => requestAnimationFrame(r));
      const escClosed = !pill.popoverOpen;
      const escRestoredFocus = document.activeElement === trigger;

      // Direct click on trigger navigates immediately to ?view=quota
      trigger.click();

      return {
        triggerW: Math.round(tr.width),
        triggerH: Math.round(tr.height),
        iconW: Math.round(ic.width),
        iconH: Math.round(ic.height),
        states,
        hoverOpened,
        hoverStoleFocus,
        rows,
        meterCount,
        arrowOpened,
        arrowFocusedRow,
        escClosed,
        escRestoredFocus,
        refreshes,
        navs,
      };
    `);

    assert.equal(res.triggerW, 36);
    assert.equal(res.triggerH, 36);
    assert.equal(res.iconW, 20);
    assert.equal(res.iconH, 20);
    for (const s of res.states) {
      assert.equal(s.text, '', `expected 0 visible label text in state ${s.name}`);
      assert.ok(s.aria.startsWith('Quota:'), `missing aria-label in state ${s.name}`);
      assert.ok(s.tooltip.length > 0, `missing tooltip in state ${s.name}`);
    }
    assert.deepEqual(
      res.states.map((s) => [s.name, s.severity, s.marker, s.markerHidden]),
      [
        ['empty', 'ok', 'none', true],
        ['ok', 'ok', 'none', true],
        ['stale', 'stale', 'ring', false],
        ['warn', 'warn', 'triangle', false],
        ['danger', 'danger', 'dot', false],
        ['blocked', 'danger', 'blocked', false],
      ],
    );
    assert.equal(res.hoverOpened, true);
    assert.equal(res.hoverStoleFocus, false);
    assert.deepEqual(res.rows, ['slot:blk', 'p:crit', 'p:warn', 'p:ok', 'p:stale']);
    assert.equal(res.meterCount, 5);
    assert.equal(res.arrowOpened, true);
    assert.equal(res.arrowFocusedRow, true);
    assert.equal(res.escClosed, true);
    assert.equal(res.escRestoredFocus, true);
    assert.equal(res.refreshes, 1);
    assert.deepEqual(
      res.navs.map((n) => n.url),
      ['?view=quota&tab=slots&focus=slot%3Ablk', '?view=quota'],
    );
  });

  it('models.quota operational states: loading skeleton, offline error+Retry, empty->?view=settings&section=models, unmetered 0px plot collapse & non-blocking error', async () => {
    const res = await cdp.eval<{
      loadingState: string;
      skeletons: number;
      errorState: string;
      retries: number;
      emptyState: string;
      emptyTitle: string;
      settingsNav: string;
      unmetered: {
        state: string;
        scopeTabsHidden: boolean;
        plotHidden: boolean;
        plotHeight: number;
        hiddenFooterHidden: boolean;
        constrained: string;
        lowest: string;
        err429: string;
        freshness: string;
      };
      nonBlocking: { contentVisible: boolean; inlineErrVisible: boolean };
    }>(`
      const main = document.getElementById('main');
      main.replaceChildren();
      const view = document.createElement('imp-models-quota-view');
      view.loading = true;
      main.append(view);

      const NOW = 1_800_000_000_000;
      const MIN = 60_000;
      let retries = 0;
      let settingsNav = '';
      view.addEventListener('imp-quota-refresh', () => { retries++; });
      view.addEventListener('imp-quota-navigate', (e) => { settingsNav = e.detail.url; });

      const loadingState = view.dataset.state;
      const skeletons = view.querySelectorAll('[data-part="loading"] imp-skeleton').length;

      view.loading = false;
      view.error = 'Store connection is offline';
      const errorState = view.dataset.state;
      view.querySelector('imp-state-card imp-button').click();

      view.error = '';
      const emptyState = view.dataset.state;
      const emptyTitle = view.querySelector('imp-state-card').title;
      view.querySelector('[data-part="open-settings"]').click();

      view.setData({
        buckets: [
          { bucket_key: 'u:one', display_name: 'Unlimited One', provider: 'alpha', no_limit: true, updated_ms: NOW - MIN },
          { bucket_key: 'u:two', display_name: 'Unlimited Two', provider: 'alpha', no_limit: true, updated_ms: NOW - MIN },
        ],
      }, { nowMs: NOW });
      const plotSec = view.querySelector('[data-part="plot-section"]');
      const unmetered = {
        state: view.dataset.state,
        scopeTabsHidden: view.querySelector('[data-part="scope-tabs"]').hidden,
        plotHidden: plotSec.hidden,
        plotHeight: Math.round(plotSec.getBoundingClientRect().height),
        hiddenFooterHidden: view.querySelector('[data-part="hidden-footer"]').hidden,
        constrained: view.querySelector('[data-kpi="constrained"] [data-part="value"]').textContent,
        lowest: view.querySelector('[data-kpi="max5m"] [data-part="value"]').textContent,
        err429: view.querySelector('[data-kpi="errors429"] [data-part="value"]').textContent,
        freshness: view.querySelector('[data-kpi="freshness"] [data-part="value"]').textContent,
      };

      view.error = 'Refresh timed out';
      const nonBlocking = {
        contentVisible: !view.querySelector('[data-part="content"]').hidden,
        inlineErrVisible: !view.querySelector('[data-part="inline-error"]').hidden,
      };
      return { loadingState, skeletons, errorState, retries, emptyState, emptyTitle, settingsNav, unmetered, nonBlocking };
    `);

    assert.equal(res.loadingState, 'loading');
    assert.equal(res.skeletons, 5);
    assert.equal(res.errorState, 'error');
    assert.equal(res.retries, 1);
    assert.equal(res.emptyState, 'empty');
    assert.equal(res.emptyTitle, 'No model providers configured');
    assert.equal(res.settingsNav, '?view=settings&section=models');
    assert.deepEqual(res.unmetered, {
      state: 'unmetered',
      scopeTabsHidden: true,
      plotHidden: true,
      plotHeight: 0,
      hiddenFooterHidden: true,
      constrained: '0',
      lowest: 'Unmetered',
      err429: '—',
      freshness: '2 / 2',
    });
    assert.deepEqual(res.nonBlocking, { contentVisible: true, inlineErrVisible: true });
  });

  it('registerModelsWidgets via ui/core/widgets: reactive Store, deep-link param.q, plot, drawer, ?view=agents cross-link, Esc focus restore, omnibox, Undo & tainted clamp', async () => {
    const res = await cdp.eval<{
      pillSeverity: string;
      kpis: Record<string, string | number | null>;
      plotHeight: number;
      untracked429Title: string | null;
      cap429Text: string | null;
      verifiedZero429: string | null;
      deepLinkFilteredPools: string[];
      deepLinkHighlighted: boolean;
      hiddenRevealed: boolean;
      drawerOpen: boolean;
      dimCount: number;
      windowRows: number;
      drawerPlot: boolean;
      safeLink: { text: string; href: string | null; rel: string; target: string } | null;
      agentsCrossLink: string;
      defaultHistory: string[];
      omniModels: string[];
      refreshCount: number;
      taintedHasSetDefault: boolean;
    }>(`
      const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
      const topbar = document.getElementById('topbar');
      const main = document.getElementById('main');
      const bottombar = document.getElementById('bottombar');
      topbar.replaceChildren();
      main.replaceChildren();
      bottombar.replaceChildren();

      const omnibox = document.createElement('imp-omnibox');
      bottombar.append(omnibox);

      const NOW = 1_800_000_000_000;
      const MIN = 60_000;
      const HR = 3_600_000;
      let refreshCount = 0;
      const defaultHistory = [];
      const navHistory = [];

      const configRow = signal({ default: 'alpha:std-1', fallbacks: ['alpha:pro-1'] });
      const tables = {
        quota_buckets: signal({
          completeness: 'complete',
          items: [
            {
              bucket_key: 'alpha:standard',
              display_name: 'Alpha Standard',
              provider: 'alpha',
              sharing_scope: 'isolated',
              remaining_fraction: 0.82,
              capacity: 2000,
              capacity_unit: 'req',
              window: '5h',
              reset_time_ms: NOW + 4 * HR,
              updated_ms: NOW - 2 * MIN,
              meta: { errors429Tracked: false },
            },
            {
              bucket_key: 'alpha:pro',
              display_name: 'Alpha Pro',
              provider: 'alpha',
              sharing_scope: 'shared_user',
              remaining_fraction: 0.16,
              capacity: 500,
              capacity_unit: 'req',
              window: '5h',
              reset_time_ms: NOW + 2 * HR,
              updated_ms: NOW - 3 * MIN,
              meta: { errors429Tracked: true, userQuota429Count1h: 2, userQuota429Pct1h: 2.5, capacity429Pct1h: 6.2 },
            },
            {
              bucket_key: 'beta:expired',
              display_name: 'Beta Window',
              provider: 'beta',
              remaining_fraction: 0.0,
              reset_time_ms: NOW - MIN,
              updated_ms: NOW - 20 * MIN,
            },
            {
              bucket_key: 'slot:shared-1',
              display_name: 'Shared Compute Slot 1',
              provider: 'gamma',
              sharing_scope: 'shared_pool',
              updated_ms: NOW - 4 * MIN,
              meta: {
                regime: 'shared_guardrail',
                poolKind: 'slot',
                staleAfterMs: 2_700_000,
                errors429Tracked: true,
                userQuota429Count1h: 0,
                userQuota429Pct1h: 0,
                guardrail: {
                  slotId: 'shared-1',
                  updatedMs: NOW - 4 * MIN,
                  requireOverload: true,
                  endpointOverloaded: false,
                  volumeFloorMet: true,
                  wouldTrigger: false,
                  clampHours: 1,
                  dims: {
                    qps: { mine: 0.6, pool: 20, minFloor: 0.5, shareFraction: 0.1, effectiveCeiling: 2.0, proximity: 0.3 },
                    input_tps: { mine: 8600, pool: 100000, minFloor: 2000, shareFraction: 0.1, effectiveCeiling: 10000, proximity: 0.86 },
                    output_tps: { mine: 1200, pool: 30000, minFloor: 500, shareFraction: 0.1, effectiveCeiling: 3000, proximity: 0.4 },
                  },
                  health: { cacheHitPct: 74.5, ttftP50Ms: 420, decodeUtilPct: 61.2 },
                  windows: {
                    w1h: { observedHours: 1, totalHours: 1, mineRequests: 140, poolRequests: 2400, mineTokensIn: 480000, poolTokensIn: 9200000, mineTokensOut: 62000, poolTokensOut: 1400000, tokenSharePct: 5.1 },
                    w24h: { observedHours: 24, totalHours: 24, mineRequests: 1900, poolRequests: 48000, mineTokensIn: 6100000, poolTokensIn: 180000000, mineTokensOut: 840000, poolTokensOut: 27000000, tokenSharePct: 3.4 },
                  },
                  series24h: [
                    { tsMs: NOW - 3 * HR, mineQps: 0.3, poolQps: 18, mineInTps: 4200, poolInTps: 95000, mineOutTps: 700, poolOutTps: 28000 },
                    { tsMs: NOW - 2 * HR, mineQps: 0.5, poolQps: 19, mineInTps: 6800, poolInTps: 98000, mineOutTps: 950, poolOutTps: 29000 },
                    { tsMs: NOW - HR, mineQps: 0.6, poolQps: 20, mineInTps: 8600, poolInTps: 100000, mineOutTps: 1200, poolOutTps: 30000 },
                  ],
                  sourceLinks: [{ label: 'Slot telemetry', url: 'https://telemetry.example.org/slots/shared-1' }],
                },
              },
            },
            {
              bucket_key: 'alpha:hidden-exp',
              display_name: 'Hidden Pool',
              provider: 'alpha',
              remaining_fraction: 0.5,
              updated_ms: NOW - MIN,
              meta: { hidden: true },
            },
          ],
        }),
        models: signal({
          completeness: 'complete',
          items: [
            { id: 'alpha:std-1', display_name: 'Alpha Standard 1', provider: 'alpha', bucket_id: 'alpha:standard', max_tokens: 200000, meta: { cost_shorthand: '$1/$5' } },
            { id: 'gemini:gemini-2.5-pro', display_name: 'Gemini 2.5 Pro', provider: 'alpha', bucket_id: 'alpha:standard', max_tokens: 1000000 },
            { id: 'alpha:pro-1', display_name: 'Alpha Pro 1', provider: 'alpha', bucket_id: 'alpha:pro', max_tokens: 1000000, meta: { in_config: true } },
            { id: 'gamma:slot-m1', display_name: 'Gamma Slot Model', provider: 'gamma', bucket_id: 'slot:shared-1', max_tokens: 500000, meta: { slot_id: 'shared-1', in_config: true } },
          ],
        }),
        quota_samples: signal({
          completeness: 'complete',
          items: [
            { bucket_key: 'alpha:pro', ts_ms: NOW - 3 * HR, remaining_fraction: 0.42 },
            { bucket_key: 'alpha:pro', ts_ms: NOW - 2 * HR, remaining_fraction: 0.30 },
            { bucket_key: 'alpha:pro', ts_ms: NOW - HR, remaining_fraction: 0.22 },
            { bucket_key: 'alpha:pro', ts_ms: NOW - 3 * MIN, remaining_fraction: 0.16 },
          ],
        }),
        usage: signal({ completeness: 'complete', items: [] }),
        agents: signal({
          completeness: 'complete',
          items: [{ id: 'worker-1', status: 'working', model: 'gamma:slot-m1' }],
        }),
      };

      const urlMap = new Map();
      const state = {
        sync: signal({ storeId: 'main', phase: 'live', lastSeq: 12, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
        queryTable: (spec) => tables[spec.table] ?? signal({ completeness: 'complete', items: [] }),
        row: (table, pk) => (table === 'config' && pk === 'models' ? configRow : signal(undefined)),
        mutate: async () => ({}),
        local: (_scope, key, fb) => {
          if (!urlMap.has(key)) urlMap.set(key, signal(fb));
          return urlMap.get(key);
        },
      };
      const themeSig = signal({
        id: 'default', scheme: 'light', contrast: 'normal',
        density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false,
      });
      const cmdAc = new AbortController();
      const dispatcher = createDispatcher();
      dispatcher.registerCommand(
        null,
        {
          id: 'models.refresh',
          title: 'Refresh quota',
          description: 'Refresh quota telemetry',
          door: 'two-way',
          capabilities: ['plugin.action:models'],
          argsSchema: { type: 'object', additionalProperties: false },
          run: () => {
            refreshCount += 1;
          },
        },
        cmdAc.signal,
      );
      dispatcher.registerCommand(
        null,
        {
          id: 'models.set_default',
          title: 'Set default model',
          description: 'Switch default model',
          door: 'two-way',
          capabilities: ['plugin.action:models'],
          argsSchema: {
            type: 'object',
            additionalProperties: false,
            required: ['model'],
            properties: { model: { type: 'string' } },
          },
          run: (args) => {
            const id = String(args?.model ?? '');
            defaultHistory.push(id);
            configRow.value = { ...configRow.value, default: id };
          },
        },
        cmdAc.signal,
      );
      const registry = createWidgetRegistry({ state, theme: themeSig, dispatcher, allowFirstParty: true });

      modelsUi.registerModelsWidgets(registry, {
        now: () => NOW,
        tickMs: 0,
        omnibox,
        onNavigate: (d) => navHistory.push(d.url),
      });

      const pillAc = new AbortController();
      const viewAc = new AbortController();
      const mountedPill = await registry.mount({ kind: 'models.quota_pill', paneId: 'pane-topbar', root: topbar, signal: pillAc.signal });
      const mountedView = await registry.mount({ kind: 'models.quota', paneId: 'pane-quota', root: main, signal: viewAc.signal });
      await new Promise((r) => requestAnimationFrame(r));

      // Verify tainted: true mount clamps set-default action out of drawer
      const taintHost = document.createElement('div');
      document.body.append(taintHost);
      const taintAc = new AbortController();
      await registry.mount({ kind: 'models.quota', paneId: 'pane-taint', root: taintHost, signal: taintAc.signal, tainted: true, params: { focus: 'slot:shared-1' } });
      await new Promise((r) => requestAnimationFrame(r));
      const taintedHasSetDefault = Boolean(taintHost.querySelector('[data-part="set-default"]'));
      taintAc.abort();
      taintHost.remove();

      const pill = topbar.querySelector('imp-models-quota-pill');
      const view = main.querySelector('imp-models-quota-view');
      const kpis = {
        count: view.querySelectorAll('imp-kpi').length,
        constrained: view.querySelector('[data-kpi="constrained"] [data-part="value"]').textContent,
        lowest: view.querySelector('[data-kpi="max5m"] [data-part="value"]').textContent,
        err429: view.querySelector('[data-kpi="errors429"] [data-part="value"]').textContent,
        err429Comp: view.querySelector('[data-kpi="errors429"]').getAttribute('completeness'),
        freshness: view.querySelector('[data-kpi="freshness"] [data-part="value"]').textContent,
        freshComp: view.querySelector('[data-kpi="freshness"]').getAttribute('completeness'),
      };
      const plotHeight = Math.round(view.querySelector('[data-part="plot-section"]').getBoundingClientRect().height);
      const untracked429Title = view.querySelector('[data-untracked-429]')?.getAttribute('title') ?? null;
      const cap429Text = view.querySelector('[data-part="cell-cap429"]')?.textContent ?? null;
      const verifiedZero429 = [...view.querySelectorAll('[data-part="cell-num"]')].map((e) => e.textContent).find((t) => t === '0 (0.0%)') ?? null;

      // Deep-link param.q = 'gemini-2.5-pro' filters straight to alpha:standard and highlights the model
      mountedView.setParams({ q: 'gemini-2.5-pro' });
      await new Promise((r) => requestAnimationFrame(r));
      const deepLinkFilteredPools = [...view.querySelectorAll('[data-part="cell-pool"][data-bucket-key]')].map((el) => el.dataset.bucketKey);
      const deepLinkHighlighted = Boolean(view.querySelector('[data-model-id="gemini:gemini-2.5-pro"][data-highlighted]'));
      mountedView.setParams({});
      await new Promise((r) => requestAnimationFrame(r));

      // Hidden pools disclosure
      const hiddenBtn = view.querySelector('[data-part="toggle-hidden"]');
      hiddenBtn.click();
      await new Promise((r) => requestAnimationFrame(r));
      const hiddenRevealed = Boolean(view.querySelector('[data-bucket-key="alpha:hidden-exp"]'));
      hiddenBtn.click();
      await new Promise((r) => requestAnimationFrame(r));

      // Refresh action
      view.querySelector('[data-part="refresh"]').click();
      await new Promise((r) => setTimeout(r, 20));

      // Omnibox healthy-first ordering
      const prov = omnibox.providers.find((p) => p.id === 'models.omnibox.models');
      const omniModels = prov.query({ trigger: '/', query: 'model', target: null, signal: viewAc.signal }).map((i) => i.label);

      // Focus slot inspect button and click to open <imp-drawer side="end">
      const slotInspect = [...view.querySelectorAll('[data-part="inspect-btn"]')].find((b) =>
        b.getAttribute('aria-label') === 'Inspect Shared Compute Slot 1',
      );
      slotInspect.focus();
      slotInspect.click();
      await new Promise((r) => requestAnimationFrame(r));

      const drawer = view.drawerElement;
      const drawerOpen = drawer.open;
      const dimCount = drawer.querySelectorAll('[data-part="dim-card"]').length;
      const windowRows = drawer.querySelectorAll('[data-part="window-table"] tbody tr').length;
      const drawerPlot = Boolean(drawer.querySelector('[data-part="drawer-plot"]'));
      const sl = drawer.querySelector('[data-part="source-link"]');
      const safeLink = sl ? { text: sl.textContent.trim(), href: sl.getAttribute('href'), rel: sl.rel, target: sl.target } : null;

      // ?view=agents&q=model:<id> cross-link
      drawer.querySelector('[data-part="agents-link"]').click();
      const agentsCrossLink = navHistory.at(-1) ?? '';

      // Two-way set-default + reversible Undo toast
      drawer.querySelector('[data-part="set-default"]').click();
      await new Promise((r) => setTimeout(r, 25));
      const undoBtn = [...document.querySelectorAll('imp-toast button[data-kind="undo"]')].find((b) => !b.hidden);
      if (undoBtn) undoBtn.click();
      await new Promise((r) => setTimeout(r, 25));

      globalThis.__liveHarness = { registry, omnibox, mountedPill, mountedView, pillAc, viewAc };
      return {
        pillSeverity: pill.dataset.severity,
        kpis,
        plotHeight,
        untracked429Title,
        cap429Text,
        verifiedZero429,
        deepLinkFilteredPools,
        deepLinkHighlighted,
        hiddenRevealed,
        drawerOpen,
        dimCount,
        windowRows,
        drawerPlot,
        safeLink,
        agentsCrossLink,
        defaultHistory,
        omniModels,
        refreshCount,
        taintedHasSetDefault,
      };
    `);

    // Hardware Escape closes drawer AND restores focus to the exact triggering inspect button
    await cdp.pressKey('Escape', 'Escape', 27);
    const escCheck = await cdp.eval<{ closed: boolean; restoredLabel: string | null }>(`
      await new Promise((r) => setTimeout(r, 40));
      const view = document.querySelector('imp-models-quota-view');
      const active = document.activeElement;
      const host = active?.closest?.('imp-button') ?? active;
      return {
        closed: !view.drawerElement.open,
        restoredLabel: host?.getAttribute?.('aria-label') ?? null,
      };
    `);

    assert.equal(res.pillSeverity, 'warn');
    assert.deepEqual(res.kpis, {
      count: 4,
      constrained: '2',
      lowest: '86%',
      err429: '2',
      err429Comp: 'partial',
      freshness: '3 / 4',
      freshComp: 'stale',
    });
    assert.ok(res.plotHeight >= 160, `expected rendered plot height >= 160, got ${res.plotHeight}`);
    assert.equal(res.untracked429Title, '429 rate limits not tracked for this source');
    assert.equal(res.cap429Text, 'Cap 6.2%');
    assert.equal(res.verifiedZero429, '0 (0.0%)');
    assert.deepEqual(res.deepLinkFilteredPools, ['alpha:standard']);
    assert.equal(res.deepLinkHighlighted, true);
    assert.equal(res.hiddenRevealed, true);
    assert.equal(res.drawerOpen, true);
    assert.equal(res.dimCount, 3);
    assert.equal(res.windowRows, 2);
    assert.equal(res.drawerPlot, true);
    assert.deepEqual(res.safeLink, {
      text: 'Slot telemetry',
      href: 'https://telemetry.example.org/slots/shared-1',
      rel: 'noopener noreferrer',
      target: '_blank',
    });
    assert.equal(res.agentsCrossLink, '?view=agents&q=model%3Agamma%3Aslot-m1');
    assert.deepEqual(res.defaultHistory, ['gamma:slot-m1', 'alpha:std-1']);
    assert.deepEqual(res.omniModels.slice(0, 2), ['/model alpha:std-1', '/model gemini:gemini-2.5-pro']);
    assert.equal(res.refreshCount, 1);
    assert.equal(res.taintedHasSetDefault, false);
    assert.equal(escCheck.closed, true);
    assert.equal(escCheck.restoredLabel, 'Inspect Shared Compute Slot 1');
  });

  it('craft matrix: 3 themes x light/dark x contrast=more, RTL, forced-colors, reduced-motion, >=44px coarse targets & <=1px overflow (2560..320px)', async () => {
    // 1. Responsive <= 1px overflow across 2560..320px
    for (const [w, h] of [[2560, 1440], [1440, 900], [1280, 800], [1024, 768], [768, 1024], [390, 844], [360, 800], [320, 640]] as const) {
      await cdp.setViewport(w, h, w < 768);
      const box = await cdp.eval<{ innerW: number; scrollW: number; viewW: number }>(`
        return {
          innerW: window.innerWidth,
          scrollW: document.documentElement.scrollWidth,
          viewW: Math.round(document.querySelector('imp-models-quota-view').getBoundingClientRect().width),
        };
      `);
      assert.ok(box.scrollW <= box.innerW + 1, `overflow at ${w}x${h}: scrollW=${box.scrollW} > innerW=${box.innerW}`);
      assert.ok(box.viewW > 0 && box.viewW <= w + 1, `bad view width ${box.viewW} at ${w}x${h}`);
    }
    await cdp.setViewport(1280, 800, false);

    // 2. All 3 themes x light/dark x contrast normal/more (12 combos) — WCAG AA >= 4.5:1 + tabular-nums + a11y
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    for (const theme of ['default', 'warm-paper', 'terminal'] as const) {
      for (const scheme of ['light', 'dark'] as const) {
        for (const contrast of ['normal', 'more'] as const) {
          const audit = await cdp.eval<{
            heading: number;
            kpiVal: number;
            kpiLbl: number;
            cell: number;
            pill: number;
            tabular: boolean;
            posTabindex: number;
            unnamed: string[];
          }>(`
            const { setTheme, setUserPrefs } = globalThis.__test;
            setTheme('${theme}');
            setUserPrefs({ scheme: '${scheme}', contrast: '${contrast}' });
            document.documentElement.setAttribute('data-theme', '${theme}');
            document.documentElement.setAttribute('data-scheme', '${scheme}');
            document.documentElement.setAttribute('data-contrast', '${contrast}');
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

            const cv = document.createElement('canvas');
            cv.width = cv.height = 1;
            const cx = cv.getContext('2d');
            const toSrgb = (col) => {
              cx.clearRect(0, 0, 1, 1);
              cx.fillStyle = col;
              cx.fillRect(0, 0, 1, 1);
              const [r, g, b, a] = cx.getImageData(0, 0, 1, 1).data;
              return [r / 255, g / 255, b / 255, a / 255];
            };
            const lum = ([r, g, b]) => {
              const lin = (x) => (x <= 0.04045 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4);
              return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
            };
            const effBg = (el) => {
              for (let cur = el; cur; cur = cur.parentElement) {
                const rgba = toSrgb(getComputedStyle(cur).backgroundColor);
                if (rgba[3] >= 0.95) return rgba;
              }
              return toSrgb(getComputedStyle(document.body).backgroundColor);
            };
            const cr = (el) => {
              const l1 = lum(toSrgb(getComputedStyle(el).color));
              const l2 = lum(effBg(el));
              return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
            };

            const heading = document.querySelector('imp-models-quota-view [data-part="heading"]');
            const kpiVal = document.querySelector('[data-kpi="constrained"] [data-part="value"]');
            const kpiLbl = document.querySelector('[data-kpi="constrained"] [data-part="label"]');
            const cell = document.querySelector('imp-models-quota-view [data-part="cell-num"]');
            const pill = document.querySelector('imp-models-quota-pill [data-part="trigger"]');
            const tabular =
              getComputedStyle(kpiVal).fontVariantNumeric.includes('tabular-nums') &&
              getComputedStyle(cell).fontVariantNumeric.includes('tabular-nums');
            const posTabindex = document.querySelectorAll('[tabindex]:not([tabindex="0"]):not([tabindex="-1"])').length;
            const unnamed = [];
            for (const btn of document.querySelectorAll('imp-models-quota-pill button, imp-models-quota-view button')) {
              if (btn.offsetParent === null) continue;
              const name = (btn.getAttribute('aria-label') || btn.textContent || '').trim();
              if (!name && !btn.getAttribute('aria-labelledby')) unnamed.push(btn.outerHTML.slice(0, 80));
            }
            return {
              heading: cr(heading),
              kpiVal: cr(kpiVal),
              kpiLbl: cr(kpiLbl),
              cell: cr(cell),
              pill: cr(pill),
              tabular,
              posTabindex,
              unnamed,
            };
          `);
          const tag = `${theme}/${scheme}/${contrast}`;
          const minRatio = contrast === 'more' ? 5.5 : 4.5;
          assert.ok(audit.heading >= minRatio, `${tag} heading contrast ${audit.heading.toFixed(2)} < ${minRatio}`);
          assert.ok(audit.kpiVal >= minRatio, `${tag} kpi value contrast ${audit.kpiVal.toFixed(2)} < ${minRatio}`);
          assert.ok(audit.kpiLbl >= 4.5, `${tag} kpi label contrast ${audit.kpiLbl.toFixed(2)} < 4.5`);
          assert.ok(audit.cell >= minRatio, `${tag} cell contrast ${audit.cell.toFixed(2)} < ${minRatio}`);
          assert.ok(audit.pill >= 4.5, `${tag} pill contrast ${audit.pill.toFixed(2)} < 4.5`);
          assert.equal(audit.tabular, true, `${tag} tabular-nums`);
          assert.equal(audit.posTabindex, 0);
          assert.deepEqual(audit.unnamed, []);
        }
      }
    }

    // 3. Reduced-motion 0s transition check
    const rmDur = await cdp.eval<string>(`
      return getComputedStyle(document.querySelector('imp-models-quota-pill [data-part="trigger"]')).transitionDuration;
    `);
    assert.equal(rmDur, '0s');

    // 4. RTL logical mirroring + <= 1px overflow
    const rtl = await cdp.eval<{ overflow: number; headingOnRight: boolean; pillOnLeft: boolean }>(`
      document.documentElement.setAttribute('dir', 'rtl');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const h = document.querySelector('imp-models-quota-view [data-part="heading"]').getBoundingClientRect();
      const ref = document.querySelector('imp-models-quota-view [data-part="refresh"]').getBoundingClientRect();
      const p = document.querySelector('imp-models-quota-pill [data-part="trigger"]').getBoundingClientRect();
      const res = {
        overflow: document.documentElement.scrollWidth - window.innerWidth,
        headingOnRight: h.left > ref.left,
        pillOnLeft: p.left < window.innerWidth / 2,
      };
      document.documentElement.removeAttribute('dir');
      return res;
    `);
    assert.ok(rtl.overflow <= 1, `RTL overflow ${rtl.overflow}`);
    assert.equal(rtl.headingOnRight, true);
    assert.equal(rtl.pillOnLeft, true);

    // 5. Forced-colors active media check
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    const fc = await cdp.eval<{ matched: boolean; markerVisible: boolean; borderStyle: string }>(`
      await new Promise((r) => requestAnimationFrame(r));
      const tr = document.querySelector('imp-models-quota-pill [data-part="trigger"]');
      const mk = document.querySelector('imp-models-quota-pill [data-part="marker"]');
      return {
        matched: matchMedia('(forced-colors: active)').matches,
        markerVisible: !mk.hidden && mk.getBoundingClientRect().width > 0,
        borderStyle: getComputedStyle(tr).borderTopStyle,
      };
    `);
    assert.equal(fc.matched, true);
    assert.equal(fc.markerVisible, true);
    assert.equal(fc.borderStyle, 'solid');
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });

    // 6. Coarse-pointer (mobile touch) >= 44x44px targets
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    await cdp.setViewport(390, 844, true);
    const touch = await cdp.eval<{ pillW: number; pillH: number; toggleH: number; inspectW: number; inspectH: number }>(`
      const r = document.querySelector('imp-models-quota-pill [data-part="trigger"]').getBoundingClientRect();
      const t = document.querySelector('imp-models-quota-view [data-part="pool-toggle"]').getBoundingClientRect();
      const i = document.querySelector('imp-models-quota-view [data-part="inspect-btn"]').getBoundingClientRect();
      return {
        pillW: Math.round(r.width),
        pillH: Math.round(r.height),
        toggleH: Math.round(t.height),
        inspectW: Math.round(i.width),
        inspectH: Math.round(i.height),
      };
    `);
    assert.ok(touch.pillW >= 44 && touch.pillH >= 44, `coarse pill ${JSON.stringify(touch)} < 44`);
    assert.ok(touch.toggleH >= 44, `coarse toggle ${JSON.stringify(touch)} < 44`);
    assert.ok(touch.inspectW >= 44 && touch.inspectH >= 44, `coarse inspect ${JSON.stringify(touch)} < 44`);
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.setViewport(1280, 800, false);
  });

  it('20x mount/unmount 0-leak teardown + hostile XSS & non-http(s) sourceLinks defense with zero console errors', async () => {
    const res = await cdp.eval<{
      topbarChildren: number;
      mainChildren: number;
      omniboxProviders: number;
      xss: unknown;
      anchors: Array<{ href: string | null; text: string }>;
      injectedImgs: number;
      injectedScripts: number;
      impGlobals: string[];
    }>(`
      const h = globalThis.__liveHarness;
      h.pillAc.abort();
      h.viewAc.abort();

      const topbar = document.getElementById('topbar');
      const main = document.getElementById('main');

      // 20x mount/unmount cycles through WidgetRegistry with zero leaked children or omnibox providers
      for (let i = 0; i < 20; i++) {
        const ac1 = new AbortController();
        const ac2 = new AbortController();
        await h.registry.mount({ kind: 'models.quota_pill', paneId: 'loop-pill', root: topbar, signal: ac1.signal });
        await h.registry.mount({ kind: 'models.quota', paneId: 'loop-view', root: main, signal: ac2.signal, params: { focus: 'slot:shared-1' } });
        ac1.abort();
        ac2.abort();
      }
      const topbarChildren = topbar.childElementCount;
      const mainChildren = main.childElementCount;
      const omniboxProviders = h.omnibox.providers.length;

      // Hostile XSS + unsafe URL schemes across pill, view, inline models & drawer
      const pill = document.createElement('imp-models-quota-pill');
      const view = document.createElement('imp-models-quota-view');
      topbar.append(pill);
      main.append(view);

      const NOW = 1_800_000_000_000;
      const payload = '<img src=x onerror="window.__xss=1"><script>window.__xss=2<\\/script>';
      const hostile = {
        buckets: [{
          bucket_key: 'slot:' + payload,
          display_name: payload,
          provider: payload,
          updated_ms: NOW - 1000,
          meta: {
            guardrail: {
              slotId: 's1',
              updatedMs: NOW - 1000,
              requireOverload: false,
              endpointOverloaded: false,
              volumeFloorMet: true,
              wouldTrigger: true,
              dims: {
                qps: { mine: 1, pool: 2, minFloor: 0.5, shareFraction: 0.1, effectiveCeiling: 0.5, proximity: 2 },
                input_tps: { mine: 1, pool: 2, minFloor: 1, shareFraction: 0.1, effectiveCeiling: 1, proximity: 1 },
                output_tps: { mine: 1, pool: 2, minFloor: 1, shareFraction: 0.1, effectiveCeiling: 1, proximity: 1 },
              },
              sourceLinks: [
                { label: 'Evil JS', url: 'javascript:window.__xss=3' },
                { label: 'Evil Data', url: 'data:text/html,<script>window.__xss=4<\\/script>' },
                { label: 'Evil File', url: 'file:///etc/passwd' },
                { label: 'Evil Creds', url: 'https://user:secret@safe.example.org/leak' },
                { label: payload, url: 'https://safe.example.org/audit' },
              ],
            },
          },
        }],
        models: [{ id: 'm:' + payload, display_name: payload, provider: 'x', bucket_id: 'slot:' + payload }],
      };

      pill.setData(hostile, NOW);
      pill.openPopover();
      view.setData(hostile, { nowMs: NOW });
      view.togglePool('slot:' + payload, true);
      view.inspectPool('slot:' + payload);
      await new Promise((r) => setTimeout(r, 30));

      const anchors = [...document.querySelectorAll('a')].map((a) => ({ href: a.getAttribute('href'), text: a.textContent.trim() }));
      const injectedImgs = document.querySelectorAll('imp-models-quota-pill img, imp-models-quota-view img').length;
      const injectedScripts = document.querySelectorAll('imp-models-quota-pill script, imp-models-quota-view script').length;
      const impGlobals = Object.keys(window).filter((k) => k.startsWith('__IMP'));

      return { topbarChildren, mainChildren, omniboxProviders, xss: window.__xss ?? null, anchors, injectedImgs, injectedScripts, impGlobals };
    `);

    assert.equal(res.topbarChildren, 0);
    assert.equal(res.mainChildren, 0);
    assert.equal(res.omniboxProviders, 0);
    assert.equal(res.xss, null);
    assert.equal(res.injectedImgs, 0);
    assert.equal(res.injectedScripts, 0);
    assert.deepEqual(res.anchors, [
      {
        href: 'https://safe.example.org/audit',
        text: '<img src=x onerror="window.__xss=1"><script>window.__xss=2</script>',
      },
    ]);
    assert.deepEqual(res.impGlobals, []);
    assert.deepEqual(cdp.consoleErrors, []);
    assert.deepEqual(cdp.pageErrors, []);
  });

  it('R2 E2E: pill-only omnibox selection, workbench.model.set fallback, non-latching errors, URL param clearing, tainted clamp, <imp-list>/<imp-row>+drivable & pending deep-link', async () => {
    const res = await cdp.eval<{
      pillOnlySelectModel: string[];
      pillOnlyOpenQuotaUrl: string;
      workbenchFallbackModels: string[];
      readOnlyAfterTransientErr: boolean;
      errorToastShown: boolean;
      urlAfterPerUser: Record<string, string>;
      urlAfterSlots: Record<string, string>;
      urlAfterAll: Record<string, string>;
      urlAfterClear: Record<string, string>;
      urlAfterPillClick: Record<string, string>;
      taintedReadOnly: boolean;
      taintedDrawerSetDefault: boolean;
      taintedExpandedRowSetDefault: boolean;
      taintedOmniModelDisabled: boolean;
      dynamicTaintClamped: boolean;
      pillHasImpList: boolean;
      pillHasImpRow: boolean;
      pillHasStaleRefresh: boolean;
      drivableCounts: { pill: number; view: number; drawer: number };
      pendingDeepLinkOpened: boolean;
      constrainedShowsModelCount: boolean;
      noTelemetryEmptyTitle: string;
      restoredAfterLiveRerender: boolean;
    }>(`
      const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
      const topbar = document.getElementById('topbar');
      const main = document.getElementById('main');
      const bottombar = document.getElementById('bottombar');
      topbar.replaceChildren();
      main.replaceChildren();
      bottombar.replaceChildren();

      const NOW = 1_800_000_000_000;
      const MIN = 60_000;
      const HR = 3_600_000;

      const configRow = signal({ default: 'gemini:gemini-2.5-pro', fallbacks: ['gemini:gemini-2.5-flash'] });
      const bucketsSig = signal({ completeness: 'loading', items: [] });
      const modelsSig = signal({
        completeness: 'complete',
        items: [
          { id: 'gemini:gemini-2.5-pro', display_name: 'Gemini 2.5 Pro', provider: 'gemini', bucket_id: 'pro', available: true, status: 'live', meta: { in_config: true } },
          { id: 'gemini:gemini-2.5-flash', display_name: 'Gemini 2.5 Flash', provider: 'gemini', bucket_id: 'flash', available: true, status: 'live', meta: { in_config: true } },
        ],
      });
      const tables = {
        quota_buckets: bucketsSig,
        models: modelsSig,
        quota_samples: signal({ completeness: 'complete', items: [] }),
        usage: signal({ completeness: 'complete', items: [] }),
        agents: signal({ completeness: 'complete', items: [{ id: 'w1', model: 'gemini:gemini-2.5-pro', status: 'working' }] }),
      };
      const localMap = new Map();
      const state = {
        queryTable: (q) => tables[q.table] ?? signal({ completeness: 'complete', items: [] }),
        row: (t) => (t === 'config' ? configRow : signal(undefined)),
        local: (ns, key, init) => {
          const k = ns + ':' + key;
          if (!localMap.has(k)) localMap.set(k, signal(init));
          return localMap.get(k);
        },
        mutate: async () => { throw new Error('unexpected state.mutate'); },
      };
      const readUrlState = (widgetKind) => {
        const out = {};
        const prefixes = ['url:widget:' + widgetKind + ':', 'widget:' + widgetKind + ':url:'];
        for (const [k, sig] of localMap.entries()) {
          if (sig.value === '') continue;
          const p = prefixes.find((x) => k.startsWith(x));
          if (p) out[k.slice(p.length)] = String(sig.value);
        }
        return out;
      };

      const themeSig = signal({
        id: 'default', scheme: 'light', contrast: 'normal',
        density: 1, textScale: 1, motionScale: 1, reducedMotion: true, forcedColors: false,
      });

      const pillOnlySelectModel = [];
      const workbenchFallbackModels = [];
      const navUrls = [];
      let failNext = false;

      const cmdAc = new AbortController();
      const dispatcher = createDispatcher();
      dispatcher.registerCommand(
        null,
        {
          id: 'models.set_default',
          title: 'Set default model',
          description: 'Switch active default model',
          door: 'two-way',
          capabilities: ['plugin.action:models'],
          argsSchema: { type: 'object', additionalProperties: false, required: ['model'], properties: { model: { type: 'string' } } },
          run: (args) => {
            if (failNext) {
              failNext = false;
              throw new Error('transient backend 503');
            }
            pillOnlySelectModel.push(args.model);
            configRow.value = { ...configRow.value, default: args.model };
          },
        },
        cmdAc.signal,
      );

      const omnibox = document.createElement('imp-omnibox');
      omnibox.dispatcher = dispatcher;
      bottombar.append(omnibox);

      const registry = createWidgetRegistry({ state, theme: themeSig, dispatcher, allowFirstParty: true });
      modelsUi.registerModelsWidgets(registry, {
        now: () => NOW,
        tickMs: 0,
        omnibox,
      });

      // Populate live buckets (including bucket_id-only join + shared slot + stale).
      const liveBuckets = [
        { bucket_key: 'gemini:api:pro', bucket_id: 'pro', display_name: 'Gemini Pro', provider: 'gemini', remaining_fraction: 0.82, reset_time_ms: NOW + 4 * HR, updated_ms: NOW - MIN },
        { bucket_key: 'gemini:api:flash', bucket_id: 'flash', display_name: 'Gemini Flash', provider: 'gemini', remaining_fraction: 0.14, reset_time_ms: NOW + 2 * HR, updated_ms: NOW - 20 * MIN },
        {
          bucket_key: 'slot:s1', bucket_id: 's1', display_name: 'Shared Slot 1', provider: 'router', sharing_scope: 'shared_pool', updated_ms: NOW - 2 * MIN,
          meta: {
            regime: 'shared_guardrail', poolKind: 'slot',
            guardrail: {
              slotId: 's1', updatedMs: NOW - 2 * MIN,
              dims: {
                qps: { mine: 0.5, pool: 10, minFloor: 1, shareFraction: 0.1 },
                input_tps: { mine: 500, pool: 10000, minFloor: 1000, shareFraction: 0.1 },
                output_tps: { mine: 100, pool: 5000, minFloor: 500, shareFraction: 0.1 },
              },
            },
          },
        },
      ];
      bucketsSig.value = { completeness: 'complete', items: liveBuckets };

      // 1. P1-2: Mount ONLY models.quota_pill (simulating Chat/Agents view) and select /flash + /quota through real <imp-omnibox>!
      const pillAc = new AbortController();
      await registry.mount({ kind: 'models.quota_pill', paneId: 'p-pill', root: topbar, signal: pillAc.signal });
      await new Promise((r) => setTimeout(r, 25));

      const selectInOmnibox = async (text, matchSubstr) => {
        const input = omnibox.querySelector('[data-part="input"], input, textarea');
        input.focus();
        input.value = text;
        input.dispatchEvent(new Event('input', { bubbles: true }));
        await new Promise((r) => setTimeout(r, 40));
        const opt = [...omnibox.querySelectorAll('[role="option"]')].find((el) => el.textContent.includes(matchSubstr));
        if (!opt) throw new Error('missing omnibox option: ' + matchSubstr + ' in ' + [...omnibox.querySelectorAll('[role="option"]')].map((e) => e.textContent).join(' | '));
        opt.click();
        await new Promise((r) => setTimeout(r, 35));
      };
      await selectInOmnibox('/flash', 'Gemini 2.5 Flash');
      // Seed stale tab + focus in pill's URL state, then select /quota via omnibox -> clears both!
      localMap.set('url:widget:models.quota_pill:tab', signal('slots'));
      localMap.set('url:widget:models.quota_pill:focus', signal('slot:s1'));
      await selectInOmnibox('/quota', 'Open model & slot quota view');
      const afterQuotaOmni = readUrlState('models.quota_pill');
      const pillOnlyOpenQuotaUrl =
        afterQuotaOmni.view === 'quota' && afterQuotaOmni.tab === undefined && afterQuotaOmni.focus === undefined
          ? '?view=quota'
          : JSON.stringify({ afterQuotaOmni, keys: [...localMap.entries()].map(([k, s]) => [k, s.value]) });

      // 1b. P1-7: Pill popover uses <imp-list> + <imp-row> + conditional stale "Refresh now" button.
      const pill = topbar.querySelector('imp-models-quota-pill');
      pill.openPopover();
      await new Promise((r) => setTimeout(r, 25));
      const pillHasImpList = Boolean(pill.querySelector('imp-list'));
      const pillHasImpRow = Boolean(pill.querySelector('imp-row'));
      const staleRefreshBtn = pill.querySelector('[data-part="refresh-now"]');
      const pillHasStaleRefresh = Boolean(staleRefreshBtn && !staleRefreshBtn.hidden && staleRefreshBtn.textContent.includes('Refresh now'));
      pill.closePopover();

      // 2. P2-1: Mount models.quota with focus deep-link while Store is empty/hydrating, then hydrate -> drawer auto-opens!
      bucketsSig.value = { completeness: 'loading', items: [] };
      const viewAc = new AbortController();
      const mountedView = await registry.mount({
        kind: 'models.quota', paneId: 'p-view', root: main, signal: viewAc.signal,
        params: { focus: 'gemini:api:flash' },
      });
      await new Promise((r) => setTimeout(r, 25));
      bucketsSig.value = { completeness: 'complete', items: liveBuckets };
      await new Promise((r) => setTimeout(r, 30));
      const view = main.querySelector('imp-models-quota-view');
      const pendingDeepLinkOpened = view.drawerElement.open && view.drawerElement.bucketKey === 'gemini:api:flash';

      // P1-7: All 3 drivable() specs expose real WebMCP commands.
      const drivableCounts = {
        pill: pill.drivable().commands?.length ?? 0,
        view: view.drivable().commands?.length ?? 0,
        drawer: view.drawerElement.drivable().commands?.length ?? 0,
      };

      // P3-2: Constrained pool row (Gemini Flash) still displays its member-model count.
      const flashCell = view.querySelector('[data-part="cell-pool"][data-bucket-key="gemini:api:flash"]');
      const constrainedShowsModelCount = flashCell?.querySelector('[data-part="model-count"]')?.textContent?.trim() === '1';

      // 3. P1-3: Transient error on set_default surfaces danger toast and NEVER latches view.readOnly;
      // and when models.set_default is unregistered (E_NOT_FOUND), falls back to workbench.model.set { model }.
      failNext = true;
      view.inspectPool('gemini:api:pro');
      await new Promise((r) => setTimeout(r, 25));
      view.drawerElement.querySelector('[data-part="set-default"]').click();
      await new Promise((r) => setTimeout(r, 40));
      const readOnlyAfterTransientErr = view.readOnly;
      const errorToastShown = [...document.querySelectorAll('imp-toast')].some((t) => t.textContent.includes('transient backend 503'));

      cmdAc.abort(); // removes models.set_default -> E_NOT_FOUND
      const wbAc = new AbortController();
      dispatcher.registerCommand(
        null,
        {
          id: 'workbench.model.set',
          title: 'Set model',
          description: 'Workbench default model command',
          door: 'two-way',
          capabilities: ['plugin.action:models'],
          argsSchema: { type: 'object', additionalProperties: false, required: ['model'], properties: { model: { type: 'string' } } },
          run: (args) => {
            workbenchFallbackModels.push(args.model);
            configRow.value = { ...configRow.value, default: args.model };
          },
        },
        wbAc.signal,
      );
      view.inspectPool('gemini:api:pro');
      await new Promise((r) => setTimeout(r, 25));
      view.drawerElement.querySelector('[data-part="set-default"]').click();
      await new Promise((r) => setTimeout(r, 35));
      view.drawerElement.close();
      await new Promise((r) => setTimeout(r, 25));

      // 4. P2-2: Click inspect button, force live snapshot re-render while open, close drawer -> focus restores to [data-bucket-key][data-part="inspect-btn"].
      const flashInspect = view.querySelector('[data-bucket-key="gemini:api:flash"][data-part="inspect-btn"]');
      flashInspect.focus();
      flashInspect.click();
      await new Promise((r) => setTimeout(r, 25));
      bucketsSig.value = { completeness: 'complete', items: liveBuckets.map((b) => ({ ...b })) };
      await new Promise((r) => setTimeout(r, 25));
      view.drawerElement.close();
      await new Promise((r) => setTimeout(r, 30));
      const restoredAfterLiveRerender =
        document.activeElement?.getAttribute?.('data-bucket-key') === 'gemini:api:flash' ||
        document.activeElement?.closest?.('[data-bucket-key="gemini:api:flash"][data-part="inspect-btn"]') !== null;

      // 5. P1-4: Switching Per-user -> Shared slots -> All & clearFilters() & pill click clears absent quota URL keys!
      const clickScopeTab = (id) => {
        const btn = view.querySelector('[data-part="scope-tabs"] [role="tab"][data-tab-id="' + id + '"]')
          ?? [...view.querySelectorAll('imp-tabs [role="tab"]')].find((b) => b.dataset.tabId === id || b.dataset.value === id);
        if (!btn) throw new Error('missing scope tab: ' + id);
        btn.click();
      };
      const filterInput = view.querySelector('[data-part="filter-input"] input, imp-input input');
      filterInput.value = 'gemini';
      filterInput.dispatchEvent(new Event('input', { bubbles: true }));
      clickScopeTab('per-user');
      await new Promise((r) => setTimeout(r, 20));
      const urlAfterPerUser = readUrlState('models.quota');
      clickScopeTab('shared-slot');
      await new Promise((r) => setTimeout(r, 20));
      const urlAfterSlots = readUrlState('models.quota');
      clickScopeTab('all');
      await new Promise((r) => setTimeout(r, 20));
      const urlAfterAll = readUrlState('models.quota');
      view.clearFilters();
      await new Promise((r) => setTimeout(r, 20));
      const urlAfterClear = readUrlState('models.quota');
      pill.triggerElement.click();
      const urlAfterPillClick = readUrlState('models.quota_pill');

      // 6. P1-6: Tainted mount WITHOUT onSetDefaultModel clamps view.readOnly, drawer, expanded row, omnibox, AND dynamic setTainted(true)!
      view.togglePool('gemini:api:flash', true);
      await new Promise((r) => setTimeout(r, 15));
      const untaintedHasRowSetDefault = Boolean(view.querySelector('[data-part="row-set-default"]'));
      mountedView.setTainted(true);
      await new Promise((r) => setTimeout(r, 25));
      const dynamicTaintClamped = untaintedHasRowSetDefault && view.readOnly === true && !view.querySelector('[data-part="row-set-default"]');
      mountedView.setTainted(false);
      await new Promise((r) => setTimeout(r, 25));

      const taintHost = document.createElement('div');
      document.body.append(taintHost);
      const taintAc = new AbortController();
      await registry.mount({
        kind: 'models.quota', paneId: 'p-taint', root: taintHost, signal: taintAc.signal,
        tainted: true, params: { focus: 'gemini:api:flash' },
      });
      await new Promise((r) => setTimeout(r, 25));
      const taintView = taintHost.querySelector('imp-models-quota-view');
      taintView.togglePool('gemini:api:flash', true);
      await new Promise((r) => setTimeout(r, 20));
      const taintedReadOnly = taintView.readOnly;
      const taintedDrawerSetDefault = Boolean(taintView.drawerElement.querySelector('[data-part="set-default"]'));
      const taintedExpandedRowSetDefault = Boolean(taintView.querySelector('[data-part="row-set-default"]'));
      const activeProv = omnibox.providers.find((p) => p.id === 'models.omnibox.models');
      const taintOmniItems = await activeProv.query({ trigger: '/', query: 'flash', fullValue: '/flash', cursor: 6, signal: taintAc.signal });
      const taintOmniModelItems = taintOmniItems.filter((i) => i.id.startsWith('models.use:'));
      const taintedOmniModelDisabled = taintOmniModelItems.length > 0 && taintOmniModelItems.every((i) => i.disabled === true);
      taintAc.abort();
      taintHost.remove();

      // 7. P3-2: buckets = [] with models.length > 0 shows "No quota telemetry reported yet".
      bucketsSig.value = { completeness: 'complete', items: [] };
      await new Promise((r) => setTimeout(r, 25));
      const noTelemetryEmptyTitle = view.textContent ?? '';

      wbAc.abort();
      viewAc.abort();
      pillAc.abort();
      return {
        pillOnlySelectModel,
        pillOnlyOpenQuotaUrl,
        workbenchFallbackModels,
        readOnlyAfterTransientErr,
        errorToastShown,
        urlAfterPerUser,
        urlAfterSlots,
        urlAfterAll,
        urlAfterClear,
        urlAfterPillClick,
        taintedReadOnly,
        taintedDrawerSetDefault,
        taintedExpandedRowSetDefault,
        taintedOmniModelDisabled,
        dynamicTaintClamped,
        pillHasImpList,
        pillHasImpRow,
        pillHasStaleRefresh,
        drivableCounts,
        pendingDeepLinkOpened,
        constrainedShowsModelCount,
        noTelemetryEmptyTitle,
        restoredAfterLiveRerender,
      };
    `);

    assert.deepEqual(res.pillOnlySelectModel, ['gemini:gemini-2.5-flash']);
    assert.equal(res.pillOnlyOpenQuotaUrl, '?view=quota');
    assert.deepEqual(res.workbenchFallbackModels, ['gemini:gemini-2.5-pro']);
    assert.equal(res.readOnlyAfterTransientErr, false);
    assert.equal(res.errorToastShown, true);
    // P1-4: URL params never leave stale scope/tab/q/focus keys behind.
    assert.equal(res.urlAfterPerUser['scope'], 'per-user');
    assert.equal(res.urlAfterPerUser['tab'], undefined);
    assert.equal(res.urlAfterPerUser['q'], 'gemini');
    assert.equal(res.urlAfterSlots['tab'], 'slots');
    assert.equal(res.urlAfterSlots['scope'], undefined);
    assert.equal(res.urlAfterAll['tab'], undefined);
    assert.equal(res.urlAfterAll['scope'], undefined);
    assert.equal(res.urlAfterClear['q'], undefined);
    assert.deepEqual(res.urlAfterPillClick, {
      view: 'quota',
    });
    // P1-6: Complete tainted clamping across drawer, expanded row, omnibox, and dynamic setTainted(true).
    assert.equal(res.taintedReadOnly, true);
    assert.equal(res.taintedDrawerSetDefault, false);
    assert.equal(res.taintedExpandedRowSetDefault, false);
    assert.equal(res.taintedOmniModelDisabled, true);
    assert.equal(res.dynamicTaintClamped, true);
    // P1-7: <imp-list>/<imp-row> + stale "Refresh now" + non-empty drivable() commands.
    assert.equal(res.pillHasImpList, true);
    assert.equal(res.pillHasImpRow, true);
    assert.equal(res.pillHasStaleRefresh, true);
    assert.ok(res.drivableCounts.pill >= 2);
    assert.ok(res.drivableCounts.view >= 4);
    assert.ok(res.drivableCounts.drawer >= 1);
    // P2-1, P2-2, P3-2: pending deep-link hydration, live re-render focus restore, model count & no-telemetry empty state.
    assert.equal(res.pendingDeepLinkOpened, true);
    assert.equal(res.restoredAfterLiveRerender, true);
    assert.equal(res.constrainedShowsModelCount, true);
    assert.match(res.noTelemetryEmptyTitle, /No quota telemetry reported yet/);
    assert.deepEqual(cdp.consoleErrors, []);
    assert.deepEqual(cdp.pageErrors, []);
  });

  it('task-6176 E2E: live 5m % of level topbar dial (fractional/burst/zero/stale/multi-metric), hover popover, quota rows & drawer', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;

    const res = await cdp.eval<{
      dialStates: Array<{
        name: string;
        tone: string;
        fillPct: string | null;
        arcHidden: boolean;
        emptyHidden: boolean;
        arcFill: number;
        needleX2: number;
        color: string;
        aria: string;
        tooltip: string;
        btnText: string;
      }>;
      popoverHeadline: string;
      popoverSub: string;
      popoverRows: string[];
      navUrl: string | null;
      kpiMax5m: string;
      kpiDelta: string;
      window5mSelected: boolean;
      rowTexts: string[];
      drawerCards: Array<{ dim: string; state: string; tone: string; peak: boolean; prox: string; detail: string; meterVal: number | null }>;
      burstMeterVal: number;
      burstProx: string;
      hasNaNOrInf: boolean;
    }>(`
      const { modelsUi, setTheme, setUserPrefs } = globalThis.__test;
      setTheme('default');
      setUserPrefs({ scheme: 'dark', contrast: 'normal' });
      const topbar = document.getElementById('topbar');
      const main = document.getElementById('main');
      topbar.replaceChildren();
      main.replaceChildren();

      const pill = document.createElement('imp-models-quota-pill');
      const view = document.createElement('imp-models-quota-view');
      topbar.append(pill);
      main.append(view);

      let navUrl = null;
      pill.addEventListener('imp-quota-navigate', (e) => { navUrl = e.detail.url; });

      const NOW = 1_800_000_000_000;
      const MIN = 60_000;
      const trigger = pill.triggerElement;
      const arc = trigger.querySelector('[data-part="dial-arc"]');
      const empty = trigger.querySelector('[data-part="dial-empty"]');
      const tip = pill.querySelector('imp-tooltip');

      const readDial = (name) => ({
        name,
        tone: pill.dataset.tone ?? '',
        fillPct: pill.dataset.gauge ?? null,
        arcHidden: arc.hasAttribute('hidden'),
        emptyHidden: empty.hasAttribute('hidden'),
        arcFill: Number((arc.getAttribute('stroke-dasharray') ?? '0 100').split(' ')[0]),
        needleX2: Number(trigger.querySelector('[data-part="dial-needle"]').getAttribute('x2') ?? '0'),
        color: getComputedStyle(trigger).color,
        aria: trigger.getAttribute('aria-label') ?? '',
        tooltip: tip.text ?? '',
        btnText: trigger.textContent.trim(),
      });

      const dialStates = [];
      // 1. Empty / no data -> neutral empty gauge
      pill.snapshot = modelsUi.evaluateQuotaRisk({}, { nowMs: NOW });
      dialStates.push(readDial('empty'));

      // 2. Stale (>5m) sample -> neutral empty gauge, explicit stale state (never active 0%)
      pill.snapshot = modelsUi.evaluateQuotaRisk({
        buckets: [{
          bucket_key: 'slot:stale', display_name: 'Stale Slot', provider: 'router', updated_ms: NOW - 8 * MIN,
          meta: { poolKind: 'slot', metrics5m: [{ id: 'qps', label: 'QPS', usage: 2, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.2, pool: 10, tsMs: NOW - 8 * MIN }] },
        }],
      }, { nowMs: NOW });
      dialStates.push(readDial('stale'));

      // 3. Fractional 2.5% of 25% level = 10% (ok/green, NOT 2.5%)
      pill.snapshot = modelsUi.evaluateQuotaRisk({
        buckets: [{
          bucket_key: 'slot:frac', display_name: 'Slot Frac', provider: 'router', updated_ms: NOW - MIN,
          meta: { poolKind: 'slot', metrics5m: [{ id: 'qps', label: 'QPS', usage: 0.25, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.025, pool: 10, tsMs: NOW - MIN }] },
        }],
      }, { nowMs: NOW });
      dialStates.push(readDial('ok10'));

      // 4. Multi-metric bucket: QPS 10%, Input tok/s 82% (20.5% / 25%), Output tok/s 40% (8% / 20%) -> max 82% (warn/amber)
      const multiInput = {
        buckets: [
          {
            bucket_key: 'slot:multi', bucket_id: 'multi', display_name: 'Multi Slot', provider: 'router',
            sharing_scope: 'shared_pool', updated_ms: NOW - MIN,
            meta: {
              poolKind: 'slot',
              guardrail: {
                slotId: 'multi',
                sampleTsMs: NOW - MIN,
                dims: {
                  qps: { mine: 0.25, pool: 10, minFloor: 0.1, shareFraction: 0.25, effectiveCeiling: 2.5, proximity: 0.1 },
                  input_tps: { mine: 20500, pool: 100000, minFloor: 1000, shareFraction: 0.25, effectiveCeiling: 25000, proximity: 0.82 },
                  output_tps: { mine: 800, pool: 10000, minFloor: 100, shareFraction: 0.2, effectiveCeiling: 2000, proximity: 0.4 },
                },
              },
            },
          },
          {
            bucket_key: 'slot:stale', bucket_id: 'stale', display_name: 'Stale Slot', provider: 'router',
            sharing_scope: 'shared_pool', updated_ms: NOW - 8 * MIN,
            meta: { poolKind: 'slot', metrics5m: [{ id: 'qps', label: 'QPS', usage: 1, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.1, pool: 10, tsMs: NOW - 8 * MIN }] },
          },
          {
            bucket_key: 'alpha:free', bucket_id: 'free', display_name: 'Free Unlimited', provider: 'alpha',
            no_limit: true, updated_ms: NOW - MIN,
          },
        ],
      };
      const multiSnap = modelsUi.evaluateQuotaRisk(multiInput, { nowMs: NOW });
      pill.snapshot = multiSnap;
      dialStates.push(readDial('warn82'));

      // Hover popover check on 82% multi-metric state
      pill.openPopover({ focusFirst: false });
      const popoverHeadline = pill.querySelector('[data-part="popover-headline-value"]')?.textContent?.trim() ?? '';
      const popoverSub = pill.querySelector('[data-part="popover-headline-sub"]')?.textContent?.trim() ?? '';
      const popoverRows = [...pill.querySelectorAll('[data-part="popover-list"] imp-row')].map((r) => r.textContent.replace(/\\s+/g, ' ').trim());
      pill.closePopover();
      trigger.click();

      // 5. Over-level burst: 24% on 20% level = 120% (clamped dashoffset=0, unclamped 120% text, danger/red)
      const burstSnap = modelsUi.evaluateQuotaRisk({
        buckets: [{
          bucket_key: 'slot:burst', display_name: 'Burst Slot', provider: 'router', updated_ms: NOW - 15_000,
          meta: { poolKind: 'slot', metrics5m: [{ id: 'output_tps', label: 'Output tok/s', usage: 240, level: 200, unit: 'tok/s', shareLimit: 0.2, shareUsage: 0.24, pool: 1000, tsMs: NOW - 15_000 }] },
        }],
      }, { nowMs: NOW });
      pill.snapshot = burstSnap;
      dialStates.push(readDial('burst120'));

      // 6. Zero level: 0% allowed -> Blocked (danger/red, no NaN/Infinity)
      pill.snapshot = modelsUi.evaluateQuotaRisk({
        buckets: [{
          bucket_key: 'slot:zero', display_name: 'Zero Slot', provider: 'router', updated_ms: NOW - MIN,
          meta: { poolKind: 'slot', metrics5m: [{ id: 'qps', label: 'QPS', usage: 0, level: 0, unit: 'req/s', shareLimit: 0, shareUsage: 0, pool: 10, tsMs: NOW - MIN }] },
        }],
      }, { nowMs: NOW });
      dialStates.push(readDial('blocked0'));

      // Quota page inspection on multi-metric + stale + unmetered set
      view.setData(multiInput, { nowMs: NOW, window: '5m' });
      await new Promise((r) => requestAnimationFrame(r));
      const kpiMax5m = view.querySelector('[data-kpi="max5m"] [data-part="value"]')?.textContent?.trim() ?? '';
      const kpiDelta = view.querySelector('[data-kpi="max5m"]')?.getAttribute('delta-label') ?? '';
      const window5mSelected = view.querySelector('[data-part="window-select"]')?.value === '5m';
      const rowTexts = [...view.querySelectorAll('[data-part="cell-num"], [data-part="cell-text"]')].map((e) => e.textContent.trim());

      // Open Multi Slot drawer and inspect all 3 independent normalized metrics
      view.inspectPool('slot:multi');
      await new Promise((r) => requestAnimationFrame(r));
      const drawerCards = [...view.drawerElement.querySelectorAll('[data-part="dim-card"]')].map((c) => ({
        dim: c.dataset.dim ?? '',
        state: c.dataset.state ?? '',
        tone: c.dataset.tone ?? '',
        peak: c.hasAttribute('data-peak'),
        prox: c.querySelector('[data-part="dim-prox"]')?.textContent?.trim() ?? '',
        detail: c.querySelector('[data-part="dim-detail"]')?.textContent?.trim() ?? '',
        meterVal: c.querySelector('imp-meter')?.value ?? null,
      }));
      view.drawerElement.close();

      // Open Burst Slot drawer to confirm meter clamps to 100 while text shows unclamped 120%
      view.snapshot = burstSnap;
      view.inspectPool('slot:burst');
      await new Promise((r) => requestAnimationFrame(r));
      const burstCard = view.drawerElement.querySelector('[data-part="dim-card"]');
      const burstMeterVal = burstCard?.querySelector('imp-meter')?.value ?? -1;
      const burstProx = burstCard?.querySelector('[data-part="dim-prox"]')?.textContent?.trim() ?? '';
      const hasNaNOrInf = /\\bNaN\\b|Infinity/.test(document.body.textContent ?? '');
      view.drawerElement.close();

      return {
        dialStates, popoverHeadline, popoverSub, popoverRows, navUrl,
        kpiMax5m, kpiDelta, window5mSelected, rowTexts, drawerCards,
        burstMeterVal, burstProx, hasNaNOrInf,
      };
    `);

    const byName = new Map(res.dialStates.map((s) => [s.name, s]));
    const empty = byName.get('empty')!;
    const stale = byName.get('stale')!;
    const ok10 = byName.get('ok10')!;
    const warn82 = byName.get('warn82')!;
    const burst120 = byName.get('burst120')!;
    const blocked0 = byName.get('blocked0')!;

    for (const s of res.dialStates) assert.equal(s.btnText, '', `icon-only pill leaked text on ${s.name}`);
    assert.equal(empty.tone, 'neutral');
    assert.equal(empty.arcHidden, true);
    assert.equal(empty.emptyHidden, false);
    assert.equal(stale.tone, 'neutral');
    assert.equal(stale.arcHidden, true);
    assert.match(stale.tooltip, /stale|no fresh 5m/i);

    assert.equal(ok10.tone, 'ok');
    assert.equal(ok10.fillPct, '0.1');
    assert.equal(ok10.arcHidden, false);
    assert.equal(ok10.arcFill, 10);
    assert.match(ok10.aria, /10% of 25% level \(2\.5% \/ 25%\)/);

    assert.equal(warn82.tone, 'warn');
    assert.equal(warn82.fillPct, '0.82');
    assert.equal(warn82.arcFill, 82);
    assert.notEqual(warn82.needleX2, ok10.needleX2);
    assert.match(warn82.tooltip, /Multi Slot · Input tok\/s/);

    assert.equal(burst120.tone, 'danger');
    assert.equal(burst120.fillPct, '1');
    assert.equal(burst120.arcFill, 100);
    assert.match(burst120.aria, /120% of 20% level \(24% \/ 20%\)/);

    assert.equal(blocked0.tone, 'danger');
    assert.equal(blocked0.arcFill, 100);
    assert.match(blocked0.aria, /Blocked · 0% level/);

    // Semantic colors are pairwise distinct across neutral, ok, warn, danger!
    assert.equal(new Set([empty.color, ok10.color, warn82.color, burst120.color]).size, 4);

    // Popover & click-through to quota page
    assert.match(res.popoverHeadline, /82% of 25% level \(20\.5% \/ 25%\)/);
    assert.match(res.popoverSub, /Multi Slot · Input tok\/s/);
    assert.ok(res.popoverRows.some((r) => r.includes('Multi Slot') && r.includes('82%')));
    assert.equal(res.navUrl, '?view=quota');

    // Quota page KPI, 5m window, inline bucket rows & expanded drawer
    assert.equal(res.kpiMax5m, '82%');
    assert.match(res.kpiDelta, /Multi Slot · Input tok\/s/);
    assert.equal(res.window5mSelected, true);
    assert.ok(res.rowTexts.some((t) => t.includes('82% of 25% level (20.5% / 25%) · Input tok/s')));
    assert.ok(res.rowTexts.some((t) => t.includes('Input tok/s 82% · Output tok/s 40% · QPS 10%')));
    assert.ok(res.rowTexts.some((t) => /Stale/.test(t)));
    assert.ok(res.rowTexts.includes('Unmetered'));

    assert.deepEqual(
      res.drawerCards.map((c) => [c.dim, c.state, c.tone, c.peak, c.prox, c.meterVal]),
      [
        ['qps', 'ok', 'ok', false, '10% of 25% level', 10],
        ['input_tps', 'warn', 'warn', true, '82% of 25% level', 82],
        ['output_tps', 'ok', 'ok', false, '40% of 20% level', 40],
      ],
    );
    assert.equal(res.burstMeterVal, 100);
    assert.equal(res.burstProx, '120% of 20% level');
    assert.equal(res.hasNaNOrInf, false);
    assert.deepEqual(cdp.consoleErrors, []);
    assert.deepEqual(cdp.pageErrors, []);

    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) {
      mkdirSync(shotDir, { recursive: true });
      await cdp.setViewport(1280, 820, false);
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }, { name: 'forced-colors', value: 'none' }] });
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1280, height: 820, deviceScaleFactor: 2, mobile: false });
      await cdp.eval(`
        document.querySelectorAll('imp-toast-region, imp-toast').forEach((el) => el.remove());
        const { modelsUi, setTheme, setUserPrefs } = globalThis.__test;
        setTheme('default');
        setUserPrefs({ scheme: 'light', contrast: 'normal' });
        document.documentElement.dataset.scheme = 'light';
        const NOW = 1_800_000_000_000;
        const MIN = 60_000;
        const HR = 3_600_000;
        const topbar = document.getElementById('topbar');
        const main = document.getElementById('main');
        topbar.style.cssText = 'display:flex;align-items:center;justify-content:space-between;padding:0 16px;height:48px;border-bottom:1px solid var(--imp-border-subtle);background:var(--imp-surface-0);';
        main.style.cssText = 'padding:20px 28px;background:var(--imp-bg);min-height:calc(100vh - 48px);';
        topbar.replaceChildren();
        main.replaceChildren();

        const strip = document.createElement('div');
        strip.style.cssText = 'display:inline-flex;align-items:center;gap:16px;font-size:12px;color:var(--imp-fg-muted);font-variant-numeric:tabular-nums;';
        for (const [lbl, su] of [['0% idle', 0], ['10% (2.5/25%)', 0.025], ['80% (20/25%)', 0.20], ['95% (23.8/25%)', 0.2375], ['\\u2014 null', null]]) {
          const item = document.createElement('span');
          item.style.cssText = 'display:inline-flex;align-items:center;gap:4px;';
          const p = document.createElement('imp-models-quota-pill');
          p.snapshot = su === null
            ? modelsUi.evaluateQuotaRisk({ buckets: [{ bucket_key: 's:n', display_name: 'Unreported', provider: 'ext', updated_ms: NOW - MIN }] }, { nowMs: NOW })
            : modelsUi.evaluateQuotaRisk({ buckets: [{ bucket_key: 's:x', display_name: 'Shared Slot', provider: 'router', updated_ms: NOW - 30_000, meta: { poolKind: 'slot', metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: su * 100_000, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: su, pool: 100_000, tsMs: NOW - 30_000 }] } }] }, { nowMs: NOW });
          const sp = document.createElement('span');
          sp.textContent = lbl;
          item.append(p, sp);
          strip.append(item);
        }

        const series = Array.from({ length: 6 }, (_, i) => ({
          tsMs: NOW - (5 - i) * MIN,
          mineQps: 0.06 + i * 0.008, poolQps: 10,
          mineInTps: 1600 + i * 180, poolInTps: 100_000,
          mineOutTps: 110 + i * 8, poolOutTps: 10_000,
        }));
        const data = {
          buckets: [
            {
              bucket_key: 'slot:a', bucket_id: 'slot-a', display_name: 'Shared Slot 3', provider: 'router',
              sharing_scope: 'shared_pool', updated_ms: NOW - 45_000,
              meta: {
                poolKind: 'slot',
                guardrail: {
                  slotId: 'slot-a', sampleTsMs: NOW - 45_000, volumeFloorMet: true, requireOverload: true,
                  dims: {
                    qps: { mine: 0.1, pool: 10, minFloor: 0.1, shareFraction: 0.25, effectiveCeiling: 2.5, proximity: 0.04 },
                    input_tps: { mine: 2500, pool: 100_000, minFloor: 500, shareFraction: 0.25, effectiveCeiling: 25_000, proximity: 0.10 },
                    output_tps: { mine: 150, pool: 10_000, minFloor: 100, shareFraction: 0.25, effectiveCeiling: 2500, proximity: 0.06 },
                  },
                  health: { cacheHitPct: 81.4, ttftP50Ms: 380, decodeUtilPct: 54.2 },
                  series24h: series,
                  windows: {
                    w5m: { tsMs: NOW - 45_000, mineRequests: 30, poolRequests: 3000, mineTokensIn: 750_000, poolTokensIn: 30_000_000, mineTokensOut: 45_000, poolTokensOut: 3_000_000, tokenSharePct: 2.4 },
                    w1h: { tsMs: NOW - 45_000, observedHours: 1, totalHours: 1, mineRequests: 280, poolRequests: 34_000, mineTokensIn: 7_200_000, poolTokensIn: 340_000_000, mineTokensOut: 480_000, poolTokensOut: 32_000_000, tokenSharePct: 2.1 },
                  },
                },
                metrics5m: [
                  { id: 'qps', label: 'QPS', usage: 0.1, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.01, pool: 10, tsMs: NOW - 45_000 },
                  { id: 'input_tps', label: 'Input tok/s', usage: 2500, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.025, pool: 100_000, tsMs: NOW - 45_000 },
                  { id: 'uncached_input_tps', label: 'Uncached input tok/s', usage: 1488, level: 20_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.0186, pool: 80_000, tsMs: NOW - 45_000 },
                  { id: 'output_tps', label: 'Output tok/s', usage: 150, level: 2500, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.015, pool: 10_000, tsMs: NOW - 45_000 },
                ],
              },
            },
            {
              bucket_key: 'slot:b', bucket_id: 'slot-b', display_name: 'Shared Slot 1', provider: 'router',
              sharing_scope: 'shared_pool', updated_ms: NOW - 90_000,
              meta: {
                poolKind: 'slot',
                metrics5m: [
                  { id: 'qps', label: 'QPS', usage: 0.08, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.008, pool: 10, tsMs: NOW - 90_000 },
                  { id: 'input_tps', label: 'Input tok/s', usage: 1750, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.0175, pool: 100_000, tsMs: NOW - 90_000 },
                  { id: 'output_tps', label: 'Output tok/s', usage: 100, level: 2500, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.01, pool: 10_000, tsMs: NOW - 90_000 },
                ],
              },
            },
            {
              bucket_key: 'slot:c', bucket_id: 'slot-c', display_name: 'Shared Slot 4', provider: 'router',
              sharing_scope: 'shared_pool', updated_ms: NOW - 11 * MIN,
              meta: { poolKind: 'slot', metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: 23_750, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.2375, pool: 100_000, tsMs: NOW - 11 * MIN }] },
            },
            {
              bucket_key: 'alpha:pro', bucket_id: 'pro-20h', display_name: 'Pro 20h Pool', provider: 'alpha',
              capacity: 1500, capacity_unit: 'req', remaining_fraction: 0.84, remaining_units_est: 1260,
              window: '20h', reset_time_ms: NOW + 11 * HR, updated_ms: NOW - MIN,
              meta: { errors429Tracked: true, metrics5m: [{ id: 'requests', label: 'Requests', usage: 45, level: 1500, unit: 'req', tsMs: NOW - MIN }] },
            },
            { bucket_key: 'alpha:free', bucket_id: 'free', display_name: 'Flash Unlimited', provider: 'alpha', no_limit: true, updated_ms: NOW - MIN },
            { bucket_key: 'ext:cli', bucket_id: 'ext', display_name: 'External CLI', provider: 'ext', updated_ms: NOW - 2 * MIN },
          ],
          models: [
            { id: 'router:slot-3-high', display_name: 'Slot 3 High', provider: 'router', available: true, status: 'live', meta: { bucket_key: 'slot:a', in_config: true } },
            { id: 'router:slot-1-high', display_name: 'Slot 1 High', provider: 'router', available: true, status: 'live', meta: { bucket_key: 'slot:b', in_config: true } },
            { id: 'alpha:pro-1', display_name: 'Alpha Pro', provider: 'alpha', available: true, status: 'live', meta: { bucket_key: 'alpha:pro', in_config: true } },
          ],
          usage: [{ bucket_key: 'alpha:pro', ts_ms: NOW - MIN, requests: 45, errors_429: 0 }],
          routing: { defaultModel: 'router:slot-3-high' },
        };

        const pill = document.createElement('imp-models-quota-pill');
        pill.snapshot = modelsUi.evaluateQuotaRisk(data, { nowMs: NOW, window: '5m' });
        topbar.append(strip, pill);
        const view = document.createElement('imp-models-quota-view');
        main.append(view);
        view.setData(data, { nowMs: NOW, window: '5m' });
        pill.openPopover({ focusFirst: false });
        globalThis.__shotEls = { pill, view, strip };
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const saveShot = async (name: string) => {
        const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
        writeFileSync(join(shotDir, name), Buffer.from(s.data, 'base64'));
      };
      await saveShot('01_quota_5m_10pct_light.png');
      await cdp.eval(`
        globalThis.__test.setUserPrefs({ scheme: 'dark', contrast: 'normal' });
        document.documentElement.dataset.scheme = 'dark';
        document.documentElement.style.colorScheme = 'dark';
        await new Promise((r) => setTimeout(r, 80));
      `);
      await saveShot('02_quota_5m_10pct_dark.png');
      await cdp.eval(`
        globalThis.__test.setUserPrefs({ scheme: 'light', contrast: 'normal' });
        document.documentElement.dataset.scheme = 'light';
        document.documentElement.style.colorScheme = 'light';
        globalThis.__shotEls.pill.closePopover();
        globalThis.__shotEls.view.inspectPool('slot:a');
        await new Promise((r) => setTimeout(r, 120));
      `);
      await saveShot('03_quota_5m_drawer_light.png');
    }
  });

  it('task-6185 E2E: Shared slots & Guardrails parity (live telemetry.db schema, 5 metrics x windows, policy table, transitions, Set as Default, agents cross-link, multi-slot plot, drawer, OSS clean mode & 360..1440 overflow)', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;

    try {
      const res = (await cdp.eval(`
        const { signal, createDispatcher, createWidgetRegistry, modelsUi } = globalThis.__test;
        const host = document.getElementById('main');
        document.getElementById('topbar').replaceChildren();
        host.replaceChildren();
        host.style.cssText = 'display:block;padding:16px;min-block-size:100dvh;box-sizing:border-box;';

        const NOW = Date.now();
        const MIN = 60_000;
        const HR = 3_600_000;

        const mkSlotModel = (id, name, slotId, label, cfg) => {
          const upd = cfg.updatedMs ?? NOW - 2 * MIN;
          const share = cfg.share ?? 0.25;
          const pts = [-30, -20, -10, -2].map((off, idx) => {
            const k = 0.6 + idx * 0.14;
            return {
              ts_ms: NOW + off * MIN,
              endpoint_qps: cfg.poolQps,
              overload_error_rate: cfg.errRate ?? 0,
              endpoint_overloaded: Boolean(cfg.overloaded),
              endpoint_input_tps: cfg.poolIn,
              ...(cfg.poolUnc != null ? { endpoint_uncached_input_tps: cfg.poolUnc } : {}),
              endpoint_output_tps: cfg.poolOut,
              mine_requests: Math.round(cfg.mineQps * k * 300),
              mine_qps: cfg.mineQps * k,
              mine_input_tps: cfg.mineIn * k,
              ...(cfg.mineUnc != null ? { mine_uncached_input_tps: cfg.mineUnc * k } : {}),
              mine_output_tps: cfg.mineOut * k,
              volume_floor_met: cfg.mineQps * k * 300 >= 20,
              would_trigger: Boolean(cfg.wouldTrigger && idx === 3),
            };
          });
          const latest = pts[pts.length - 1];
          return {
            id,
            display_name: name,
            provider: 'router',
            ...(cfg.cooldownMs ? { cooldown_until: NOW + cfg.cooldownMs } : {}),
            meta: {
              in_config: true,
              slot_family: slotId,
              slot_label: label,
              slot_telemetry: {
                slot_id: slotId,
                label,
                status: 'ok',
                updated_ms: upd,
                serving_path: '/pool/' + slotId,
                backing_recipe: 'recipe-' + slotId,
                quota_policy: 'shared_fair_share',
                fair_share_fraction: share,
                windows: {
                  w1h: {
                    duration_seconds: 3600,
                    observed_hours: 1,
                    total_hours: 1,
                    user: {
                      requests: Math.round(cfg.mineQps * 3600),
                      errors_429: cfg.err429 ?? 0,
                      tokens_in: Math.round(cfg.mineIn * 3600),
                      ...(cfg.mineUnc != null ? { tokens_uncached_in: Math.round(cfg.mineUnc * 3600) } : {}),
                      tokens_out: Math.round(cfg.mineOut * 3600),
                      tokens_thought: 0,
                    },
                    pool: {
                      requests: Math.round(cfg.poolQps * 3600),
                      errors_429: 4,
                      tokens_in: Math.round(cfg.poolIn * 3600),
                      ...(cfg.poolUnc != null ? { tokens_uncached_in: Math.round(cfg.poolUnc * 3600) } : {}),
                      tokens_out: Math.round(cfg.poolOut * 3600),
                      tokens_thought: 0,
                      cache_hit_pct: 84.2,
                      ttft_p50_ms: 310,
                      decode_slot_util_pct: 62.4,
                    },
                  },
                  w24h: {
                    duration_seconds: 86_400,
                    observed_hours: 24,
                    total_hours: 24,
                    user: {
                      requests: Math.round(cfg.mineQps * 43_200),
                      errors_429: cfg.err429 ?? 0,
                      tokens_in: Math.round(cfg.mineIn * 43_200),
                      ...(cfg.mineUnc != null ? { tokens_uncached_in: Math.round(cfg.mineUnc * 43_200) } : {}),
                      tokens_out: Math.round(cfg.mineOut * 43_200),
                      tokens_thought: 0,
                    },
                    pool: {
                      requests: Math.round(cfg.poolQps * 86_400),
                      errors_429: 20,
                      tokens_in: Math.round(cfg.poolIn * 86_400),
                      ...(cfg.poolUnc != null ? { tokens_uncached_in: Math.round(cfg.poolUnc * 86_400) } : {}),
                      tokens_out: Math.round(cfg.poolOut * 86_400),
                      tokens_thought: 0,
                      cache_hit_pct: 80.5,
                    },
                  },
                },
                series_7d: [-4, -3, -2, -1].map((h) => ({
                  ts_ms: NOW + h * HR,
                  user_requests: Math.round(cfg.mineQps * 2400),
                  pool_requests: Math.round(cfg.poolQps * 3600),
                  user_tokens_in: Math.round(cfg.mineIn * 2400),
                  pool_tokens_in: Math.round(cfg.poolIn * 3600),
                  ...(cfg.mineUnc != null ? { user_tokens_uncached_in: Math.round(cfg.mineUnc * 2400) } : {}),
                  ...(cfg.poolUnc != null ? { pool_tokens_uncached_in: Math.round(cfg.poolUnc * 3600) } : {}),
                  user_tokens_out: Math.round(cfg.mineOut * 2400),
                  pool_tokens_out: Math.round(cfg.poolOut * 3600),
                  user_errors_429: h === -1 ? (cfg.err429 ?? 0) : 0,
                })),
              },
              guardrail_bounds: {
                status: cfg.status ?? 'available',
                window_seconds: 300,
                updated_ms: upd,
                user_source: cfg.userSource ?? 'remote',
                user_source_label: cfg.userSource === 'unavailable' ? 'Unavailable' : 'Workspace Telemetry',
                endpoint_source: 'remote',
                endpoint_source_label: 'Pool Telemetry',
                agent_scope_note: 'Your workspace agents vs shared pool total',
                bounds: {
                  window_seconds: 300,
                  min_endpoint_qps: 0.5,
                  overload_error_rate_threshold: 0.05,
                  require_endpoint_overload: true,
                  min_user_requests_in_window: 20,
                  max_qps: 1.0,
                  max_qps_share: share,
                  max_input_tps: 25_000,
                  max_input_tps_share: share,
                  max_output_tps: 500,
                  max_output_tps_share: share,
                  clamp_hours: 2.0,
                },
                latest,
                peak_24h: {
                  max_endpoint_qps: cfg.poolQps * 1.15,
                  max_overload_error_rate: cfg.errRate ?? 0,
                  overloaded_buckets: cfg.ovlWins ?? 0,
                  max_mine_requests: 320,
                  max_mine_qps: cfg.mineQps * 1.3,
                  max_mine_input_tps: cfg.mineIn * 1.3,
                  max_mine_output_tps: cfg.mineOut * 1.3,
                  max_qps_share: (cfg.mineQps * 1.3) / Math.max(1, cfg.poolQps),
                  max_input_tps_share: (cfg.mineIn * 1.3) / Math.max(1, cfg.poolIn),
                  max_output_tps_share: (cfg.mineOut * 1.3) / Math.max(1, cfg.poolOut),
                  triggered_buckets: cfg.tripWins ?? 0,
                  bucket_count: 288,
                },
                frequency_24h: {
                  window_count: 288,
                  overloaded_windows: cfg.ovlWins ?? 0,
                  volume_floor_windows: 92,
                  above_floor_windows: 92,
                  above_share_windows: cfg.tripWins ?? 0,
                  above_both_windows: cfg.tripWins ?? 0,
                  tripped_windows: cfg.tripWins ?? 0,
                },
                series_24h: pts,
                source_links: [{ label: 'Pool Explorer (24h)', url: 'https://telemetry.example.org/pool/' + slotId, primary: true }],
              },
            },
          };
        };

        const configRow = signal({ default: 'slot-1-high', fallback: ['alpha:std'] });
        const navLog = [];
        const selectedModels = [];

        const tables = {
          quota_buckets: signal({
            completeness: 'complete',
            items: [
              {
                bucket_key: 'alpha:std',
                display_name: 'Alpha Standard',
                provider: 'alpha',
                remaining_fraction: 0.78,
                reset_time_ms: NOW + 4 * HR,
                updated_ms: NOW - MIN,
              },
            ],
          }),
          models: signal({
            completeness: 'complete',
            items: [
              { id: 'alpha:std', display_name: 'Alpha Standard', provider: 'alpha', bucket_id: 'alpha:std' },
              mkSlotModel('slot-1-high', 'Slot 1 High', 'shared-1', 'Slot 1 · Fast', {
                mineQps: 0.8, poolQps: 40, mineIn: 180_000, poolIn: 9_000_000, mineUnc: 16_000, poolUnc: 700_000, mineOut: 1_200, poolOut: 55_000,
              }),
              mkSlotModel('slot-1-low', 'Slot 1 Low', 'shared-1', 'Slot 1 · Fast', {
                mineQps: 0.8, poolQps: 40, mineIn: 180_000, poolIn: 9_000_000, mineUnc: 16_000, poolUnc: 700_000, mineOut: 1_200, poolOut: 55_000,
              }),
              mkSlotModel('slot-2-pro', 'Slot 2 Pro', 'shared-2', 'Slot 2 · Reasoning', {
                mineQps: 5.5, poolQps: 25, mineIn: 1_550_000, poolIn: 7_000_000, mineUnc: 65_000, poolUnc: 320_000, mineOut: 9_200, poolOut: 44_000,
                overloaded: true, errRate: 0.08, ovlWins: 9, err429: 2, cooldownMs: 8 * MIN,
              }),
              mkSlotModel('slot-3-unavail', 'Slot 3 Standby', 'shared-3', 'Slot 3 · Standby', {
                share: 0.15, userSource: 'unavailable', status: 'unavailable',
                updatedMs: NOW - 25 * MIN,
                mineQps: 0, poolQps: 12, mineIn: 0, poolIn: 1_200_000, mineUnc: null, poolUnc: null, mineOut: 0, poolOut: 18_000,
              }),
            ],
          }),
          quota_samples: signal({ completeness: 'complete', items: [] }),
          usage: signal({ completeness: 'complete', items: [] }),
          agents: signal({
            completeness: 'complete',
            items: [
              { id: 'worker-1', status: 'working', model: 'slot-1-high' },
              { id: 'worker-2', status: 'busy', model: 'slot-2-pro' },
            ],
          }),
        };

        const locals = new Map();
        const state = {
          sync: signal({ storeId: 'main', phase: 'live', lastSeq: 20, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
          queryTable: (spec) => tables[spec.table] ?? signal({ completeness: 'complete', items: [] }),
          row: (table, pk) => (table === 'config' && pk === 'models' ? configRow : signal(undefined)),
          mutate: async () => ({}),
          local: (_scope, key, fb) => {
            if (!locals.has(key)) locals.set(key, signal(fb));
            return locals.get(key);
          },
        };
        const theme = signal({ id: 'default', scheme: 'light', contrast: 'normal', motion: 'full', density: 'comfortable', direction: 'ltr' });

        const mountAc = new AbortController();
        const dispatcher = createDispatcher();
        dispatcher.registerCommand(
          null,
          {
            id: 'models.set_default',
            title: 'Set default model',
            description: 'Switch default model',
            door: 'two-way',
            capabilities: ['plugin.action:models'],
            argsSchema: {
              type: 'object',
              additionalProperties: false,
              required: ['model'],
              properties: { model: { type: 'string' } },
            },
            run: (args) => {
              const id = String(args?.model ?? '');
              selectedModels.push(id);
              configRow.value = { ...configRow.value, default: id };
            },
          },
          mountAc.signal,
        );
        const registry = createWidgetRegistry({ state, theme, dispatcher, allowFirstParty: true });
        modelsUi.registerModelsWidgets(registry, {
          now: () => NOW,
          tickMs: 0,
          onNavigate: (ev) => navLog.push(ev),
        });

        const t0 = performance.now();
        await registry.mount({
          kind: 'models.quota',
          paneId: 'pane-guardrails-6185',
          root: host,
          params: { view: 'quota', tab: 'guardrails' },
          signal: mountAc.signal,
        });
        await new Promise((r) => requestAnimationFrame(r));
        const renderMs = performance.now() - t0;

        const view = host.querySelector('imp-models-quota-view');
        const cards = [...view.querySelectorAll('[data-part="slot-card"]')];
        const metricRowsFirst = [...cards[0].querySelectorAll('[data-part="slot-metric-row"]')].map((r) => r.getAttribute('data-metric-key'));
        const policyRows = [...view.querySelectorAll('[data-part="policy-table"] tbody tr')];
        const transitions = [...view.querySelectorAll('[data-part="transition-item"]')];
        const unavailCard = cards.find((c) => c.getAttribute('data-bucket-key') === 'slot:shared-3');
        const unavailShares = [...unavailCard.querySelectorAll('[data-part="slot-metric-share"]')].map((el) => el.textContent.trim());
        const unavailBadges = [...unavailCard.querySelectorAll('imp-badge')].map((el) => el.textContent.trim());
        const plotVisible = !view.querySelector('[data-part="plot-section"]').hidden;
        const dimTabsVisible = !view.querySelector('[data-part="plot-dim-tabs"]').hidden;

        // Switch plot dimension to uncached_input_tps and window to 24h.
        view.querySelector('[data-part="plot-dim-tabs"]').dispatchEvent(
          new CustomEvent('imp-change', { detail: { value: 'uncached_input_tps' }, bubbles: true }),
        );
        view.querySelector('[data-part="slot-window-tabs"]').dispatchEvent(
          new CustomEvent('imp-change', { detail: { value: '24h' }, bubbles: true }),
        );
        await new Promise((r) => setTimeout(r, 30));
        const plot24hVisible = !view.querySelector('[data-part="plot-section"]').hidden;

        // Click explicit "Set as Default" action in policy table -> switches default model cleanly.
        const setDefaultBtn = view.querySelector('[data-part="policy-default-btn"]');
        setDefaultBtn.click();
        await new Promise((r) => setTimeout(r, 30));

        // Click active agent badge -> cross-links to ?view=agents.
        const agentBtn = view.querySelector('[data-part="slot-agents-link"]');
        agentBtn.click();
        await new Promise((r) => setTimeout(r, 20));

        // Verify zero overlapping Canvas x-axis tick labels inside <imp-plot> (both main plot and narrow drawer plot).
        const measureXAxisTickOverlap = async (plotEl) => {
          if (!plotEl) return { count: 0, overlaps: 0, labels: [] };
          const cv = plotEl.querySelector('canvas');
          if (!cv) return { count: 0, overlaps: 0, labels: [] };
          const calls = [];
          const origFillText = CanvasRenderingContext2D.prototype.fillText;
          CanvasRenderingContext2D.prototype.fillText = function (text, x, y, maxW) {
            if (this.canvas === cv) {
              const w = this.measureText(String(text)).width;
              const align = this.textAlign;
              const left = align === 'right' ? x - w : align === 'left' ? x : x - w / 2;
              calls.push({ text: String(text), x, y, left, right: left + w });
            }
            return maxW !== undefined ? origFillText.call(this, text, x, y, maxW) : origFillText.call(this, text, x, y);
          };
          try {
            plotEl.x = { ...(plotEl.x ?? { type: 'time', grid: false }) };
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          } finally {
            CanvasRenderingContext2D.prototype.fillText = origFillText;
          }
          if (calls.length === 0) return { count: 0, overlaps: 0, labels: [] };
          // X-axis ticks share the same baseline y near the bottom of the canvas (excluding centered axis title if any).
          const byY = new Map();
          for (const c of calls) {
            const ky = Math.round(c.y);
            const arr = byY.get(ky) ?? [];
            arr.push(c);
            byY.set(ky, arr);
          }
          const rows = [...byY.entries()].sort((a, b) => b[0] - a[0]);
          const xTicks = (rows[0]?.[1] ?? []).sort((a, b) => a.left - b.left);
          let overlaps = 0;
          for (let i = 1; i < xTicks.length; i++) {
            if (xTicks[i].left < xTicks[i - 1].right + 2) overlaps += 1;
          }
          return { count: xTicks.length, overlaps, labels: xTicks.map((c) => c.text) };
        };
        const mainPlotTicks = await measureXAxisTickOverlap(view.querySelector('[data-part="plot-section"] imp-plot'));

        // Verify transition buttons retain native button role inside role="listitem" wrapper.
        const transitionAriaOk = transitions.every(
          (btn) => btn.tagName === 'BUTTON' && !btn.hasAttribute('role') && btn.parentElement?.getAttribute('role') === 'listitem',
        );

        // Open slot detail drawer -> verifies metrics, policy bounds, non-overlapping drawer plot ticks & sanitized source link.
        cards[0].querySelector('[data-part="inspect-btn"]').click();
        await new Promise((r) => setTimeout(r, 60));
        const drawerEl = view.querySelector('imp-models-quota-drawer');
        const drawerText = drawerEl.textContent;
        const drawerOpen = Boolean(view.querySelector('imp-drawer')?.open);
        const drawerPlotTicks = await measureXAxisTickOverlap(drawerEl.querySelector('imp-plot'));

        // Open unavailable-user-source slot drawer -> verifies 5m drawer never fabricates '0%'.
        unavailCard.querySelector('[data-part="inspect-btn"]').click();
        await new Promise((r) => setTimeout(r, 60));
        const unavailDrawerProx = [...drawerEl.querySelectorAll('[data-part="dim-prox"]')].map((n) => n.textContent.trim());

        // Close drawer and check horizontal overflow at 1440 / 768 / 360.
        view.querySelector('imp-drawer').open = false;
        await new Promise((r) => setTimeout(r, 30));

        // Execute models.guardrails.open command and confirm registered cleanly.
        const hasGuardrailsCmd = dispatcher.listCommands(host).some((c) => c.id === 'models.guardrails.open');
        globalThis.__task6185Cleanup = () => mountAc.abort();
        globalThis.__task6185Tables = tables;
        globalThis.__task6185View = view;

        return {
          renderMs,
          cardCount: cards.length,
          firstSlot: cards[0].getAttribute('data-bucket-key'),
          metricRowsFirst,
          policyRowCount: policyRows.length,
          policyText: view.querySelector('[data-part="policy-table"]').textContent,
          transitionCount: transitions.length,
          unavailShares,
          unavailBadges,
          plotVisible,
          dimTabsVisible,
          plot24hVisible,
          selectedModels,
          agentNav: navLog.find((n) => n.view === 'agents') ?? null,
          drawerOpen,
          mainPlotTicks,
          drawerPlotTicks,
          transitionAriaOk,
          unavailDrawerProx,
          hasUncachedInDrawer: drawerText.includes('Uncached'),
          has25InDrawer: drawerText.includes('25%'),
          hasClampInDrawer: drawerText.includes('2h'),
          hasSourceLinkInDrawer: drawerText.includes('Pool Explorer (24h)'),
          hasGuardrailsCmd,
        };
      `)) as Record<string, unknown>;

      assert.ok((res['renderMs'] as number) < 200, `expected <200ms render, got ${res['renderMs']}ms`);
      assert.equal(res['cardCount'], 3);
      assert.equal(res['firstSlot'], 'slot:shared-2'); // highest utilization/warn sorts first
      assert.deepEqual(res['metricRowsFirst'], ['qps', 'input_tps', 'uncached_input_tps', 'output_tps', 'total_tps']);
      assert.equal(res['policyRowCount'], 3);
      assert.match(String(res['policyText']), /25%/);
      assert.match(String(res['policyText']), /15%/);
      assert.match(String(res['policyText']), /25k/);
      assert.ok((res['transitionCount'] as number) >= 2);
      assert.deepEqual(res['unavailShares'], ['\u2014', '\u2014', '\u2014', '\u2014', '\u2014']);
      assert.ok((res['unavailBadges'] as string[]).some((b) => /Stale|Unavailable/i.test(b)));
      assert.equal(res['plotVisible'], true);
      assert.equal(res['dimTabsVisible'], true);
      assert.equal(res['plot24hVisible'], true);
      assert.deepEqual(res['selectedModels'], ['slot-3-unavail']);
      assert.ok(res['agentNav'] !== null);
      assert.equal(res['drawerOpen'], true);
      assert.equal((res['mainPlotTicks'] as { overlaps: number }).overlaps, 0, `overlapping main x-axis ticks: ${JSON.stringify(res['mainPlotTicks'])}`);
      assert.ok((res['mainPlotTicks'] as { count: number }).count >= 2);
      assert.equal((res['drawerPlotTicks'] as { overlaps: number }).overlaps, 0, `overlapping drawer x-axis ticks: ${JSON.stringify(res['drawerPlotTicks'])}`);
      assert.ok((res['drawerPlotTicks'] as { count: number }).count >= 1);
      assert.equal(res['transitionAriaOk'], true);
      assert.ok((res['unavailDrawerProx'] as string[]).length >= 3);
      assert.ok((res['unavailDrawerProx'] as string[]).every((t) => t === '\u2014'), `unavailable drawer leaked non-dash: ${JSON.stringify(res['unavailDrawerProx'])}`);
      assert.equal(res['hasUncachedInDrawer'], true);
      assert.equal(res['has25InDrawer'], true);
      assert.equal(res['hasClampInDrawer'], true);
      assert.equal(res['hasSourceLinkInDrawer'], true);
      assert.equal(res['hasGuardrailsCmd'], true);

      // Verify zero horizontal overflow across 1440 / 768 / 360 in both light and dark schemes.
      for (const width of [1440, 768, 360]) {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width,
          height: 900,
          deviceScaleFactor: 2,
          mobile: width <= 480,
        });
        for (const scheme of ['light', 'dark']) {
          const overflow = (await cdp.eval(`
            document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};
            document.documentElement.style.colorScheme = ${JSON.stringify(scheme)};
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return document.documentElement.scrollWidth - document.documentElement.clientWidth;
          `)) as number;
          assert.ok(overflow <= 1, `Guardrails overflow ${overflow}px at ${width}px (${scheme})`);
        }
      }

      // Slot-only config (0 per-user pools, default scope='all'): selects Shared slots tab AND shows slot panel.
      const slotOnly = (await cdp.eval(`
        const v = globalThis.__task6185View;
        v.scope = 'all';
        globalThis.__task6185Tables.quota_buckets.value = { completeness: 'complete', items: [] };
        await new Promise((r) => setTimeout(r, 40));
        return {
          tabVal: v.querySelector('[data-part="scope-tabs"]').value,
          slotPanelVisible: !v.querySelector('[data-part="slot-panel-wrap"]').hidden,
        };
      `)) as Record<string, unknown>;
      assert.equal(slotOnly['tabVal'], 'shared-slot');
      assert.equal(slotOnly['slotPanelVisible'], true);

      // Pure per-user OSS config: remove shared-slot models -> scope tabs hidden, table visible, slot panel hidden.
      const ossClean = (await cdp.eval(`
        globalThis.__task6185Tables.quota_buckets.value = {
          completeness: 'complete',
          items: [{ bucket_key: 'alpha:std', display_name: 'Alpha Standard', provider: 'alpha', remaining_fraction: 0.72, updated_ms: Date.now() - 30_000 }],
        };
        globalThis.__task6185Tables.models.value = {
          completeness: 'complete',
          items: [{ id: 'alpha:std', display_name: 'Alpha Standard', provider: 'alpha', bucket_id: 'alpha:std' }],
        };
        await new Promise((r) => setTimeout(r, 40));
        const v = globalThis.__task6185View;
        const out = {
          scopeTabsHidden: v.querySelector('[data-part="scope-tabs"]').hidden,
          slotPanelHidden: v.querySelector('[data-part="slot-panel-wrap"]').hidden,
          tableVisible: !v.querySelector('[data-part="table-wrap"]').hidden,
        };
        globalThis.__task6185Cleanup();
        return out;
      `)) as Record<string, boolean>;
      assert.equal(ossClean['scopeTabsHidden'], true);
      assert.equal(ossClean['slotPanelHidden'], true);
      assert.equal(ossClean['tableVisible'], true);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-6204 E2E: generic cap-proximity default (OSS), plugin-wirable dial override (0%/62%/78%/125%/stale), live config precedence & governing-target click-through', async () => {
    const res = await cdp.eval<{
      ossDefault: {
        dialMode: string;
        dialSource: string | null;
        tone: string;
        marker: string;
        markerHidden: boolean;
        arcFill: number;
        textLen: number;
        width: number;
        height: number;
        aria: string;
        tooltip: string;
        popoverHeadline: string;
        popoverSub: string;
        clickUrl: string;
      };
      pluginStates: Array<{
        name: string;
        tone: string;
        marker: string;
        markerHidden: boolean;
        arcFill: number;
        needleRot: string;
        aria: string;
        tooltip: string;
      }>;
      precedence: {
        autoPluginMode: string;
        autoPluginSource: string | null;
        autoPluginHeadline: string;
        autoPluginClickUrl: string;
        autoDefaultMode: string;
        autoDefaultHeadline: string;
        autoDefaultClickUrl: string;
        forcedPluginMode: string;
        forcedPluginSource: string | null;
        forcedPluginHeadline: string;
        forcedDefaultMode: string;
        forcedDefaultHeadline: string;
        unknownFallbackMode: string;
        unknownFallbackHeadline: string;
      };
      drilldown: {
        focusedBucketKey: string | null;
        selectedTab: string | null;
        selectedWindow: string | null;
      };
    }>(`
      const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
      const { evaluateQuotaRisk } = modelsUi;

      const now = Date.now();
      const readPill = (pill) => {
        const btn = pill.triggerElement;
        const arc = btn.querySelector('[data-part="dial-arc"]');
        const needle = btn.querySelector('[data-part="dial-needle"]');
        const tip = pill.querySelector('imp-tooltip');
        const rect = btn.getBoundingClientRect();
        return {
          tone: pill.dataset.tone ?? '',
          marker: pill.dataset.marker ?? 'none',
          markerHidden: Boolean(pill.querySelector('[data-part="marker"]')?.hidden),
          arcFill: arc.hasAttribute('hidden') ? 0 : Math.round(Number((arc.getAttribute('stroke-dasharray') ?? '0 100').split(' ')[0])),
          needleRot: needle.getAttribute('x2') ?? '',
          textLen: (btn.textContent || '').trim().length,
          width: Math.round(rect.width),
          height: Math.round(rect.height),
          aria: btn.getAttribute('aria-label') || '',
          tooltip: tip?.text ?? '',
        };
      };

      // (1) Default OSS model plugins with zero custom dial wiring: max(used / cap) across active pools.
      const ossSnap = evaluateQuotaRisk(
        {
          models: [
            { id: 'gpt-5', provider: 'openai', bucket_id: 'tier4', available: true },
            { id: 'claude-opus-4-6', provider: 'anthropic', bucket_id: 'daily', available: true },
            { id: 'gemini-2.5-pro', provider: 'gemini', bucket_id: 'free', available: true, no_limit: true },
          ],
          buckets: [
            {
              bucket_key: 'openai:tier4', bucket_id: 'tier4', display_name: 'OpenAI Tier 4',
              provider: 'openai', capacity: 10000, capacity_unit: 'requests',
              remaining_units_est: 6800, remaining_fraction: 0.68,
              window: '1d', reset_time_ms: now + 3_600_000, updated_ms: now - 15_000,
            },
            {
              bucket_key: 'anthropic:daily', bucket_id: 'daily', display_name: 'Anthropic Daily',
              provider: 'anthropic', capacity: 2000, capacity_unit: 'requests',
              used_units_est: 1700,
              window: '1d', reset_time_ms: now + 5_400_000, updated_ms: now - 15_000,
            },
            {
              bucket_key: 'gemini:free', bucket_id: 'free', display_name: 'Gemini Unmetered',
              provider: 'gemini', no_limit: true, updated_ms: now - 15_000,
            },
          ],
          routing: { defaultModel: 'openai:gpt-5', fallbacks: ['anthropic:claude-opus-4-6', 'gemini:gemini-2.5-pro'] },
        },
        { nowMs: now },
      );
      let ossClickUrl = '';
      const ossPill = document.createElement('imp-models-quota-pill');
      ossPill.addEventListener('imp-quota-navigate', (e) => { ossClickUrl = e.detail.url; });
      document.body.append(ossPill);
      ossPill.snapshot = ossSnap;
      ossPill.openPopover({ focusFirst: false });
      const ossGeom = readPill(ossPill);
      const ossHeadline = (ossPill.querySelector('[data-part="popover-headline-value"]')?.textContent || '').trim();
      const ossSub = (ossPill.querySelector('[data-part="popover-headline-sub"]')?.textContent || '').trim();
      ossPill.triggerElement.click();
      ossPill.remove();

      // (2) Custom model-plugin dial wiring across 0%, mid (62%), warn (78%), >= 100% (125%), and stale/unavailable.
      const mkPluginDialBucket = (used, cap, updatedMs, override = {}) => ({
        bucket_key: 'slot:ep-3',
        bucket_id: 'ep-3',
        display_name: 'Endpoint Slot 3',
        provider: 'gateway',
        scope: 'shared_slot',
        slot_id: 'ep-3',
        updated_ms: updatedMs,
        meta: {
          guardrail: {
            slot_id: 'ep-3',
            slot_name: 'Endpoint Slot 3',
            level_pct: 50,
            endpoint_share_pct: used === null ? null : Math.round((used / cap) * 100),
            user_known: false,
            would_trigger: false,
          },
          dial: {
            source: 'slot-max',
            value: used,
            cap,
            unit: 'tok/s',
            label: 'Input tok/s',
            window: '5m',
            tsMs: updatedMs,
            staleAfterMs: 600_000,
            targetPool: 'slot:ep-3',
            targetRoute: '?view=quota&tab=slots&window=5m&focus=slot%3Aep-3',
            warnPct: 75,
            dangerPct: 90,
            ...override,
          },
        },
      });
      const stateCases = [
        ['zero', mkPluginDialBucket(0, 80_000, now - 10_000)],
        ['mid62', mkPluginDialBucket(49_600, 80_000, now - 10_000)],
        ['warn78', mkPluginDialBucket(62_400, 80_000, now - 10_000)],
        ['over125', mkPluginDialBucket(100_000, 80_000, now - 10_000)],
        ['stale', mkPluginDialBucket(49_600, 80_000, now - 25 * 60_000)],
        ['unavail', mkPluginDialBucket(null, null, now - 10_000, { ratio: null, tsMs: null })],
      ];
      const pPill = document.createElement('imp-models-quota-pill');
      document.body.append(pPill);
      const pluginStates = stateCases.map(([name, bucket]) => {
        pPill.snapshot = evaluateQuotaRisk(
          {
            models: [{ id: 'ep-3-high', provider: 'gateway', bucket_id: 'general', available: true, meta: { slot_id: 'ep-3' } }],
            buckets: [bucket],
            routing: { defaultModel: 'ep-3-high' },
          },
          { nowMs: now },
        );
        return { name, ...readPill(pPill) };
      });
      pPill.remove();

      // (3) Live registerModelsWidgets mount reading config.models ({ default, fallbacks, quota_dial }) + (4) click-through drilldown.
      const configRow = signal({ default: 'ep-3-high', fallbacks: ['claude-opus-4-6'] });
      const tables = {
        models: signal({
          completeness: 'complete',
          items: [
            { id: 'ep-3-high', provider: 'gateway', bucket_id: 'general', available: true, meta: { slot_id: 'ep-3', in_config: true } },
            { id: 'claude-opus-4-6', provider: 'anthropic', bucket_id: 'daily', available: true, meta: { in_config: true } },
          ],
        }),
        quota_buckets: signal({
          completeness: 'complete',
          items: [
            mkPluginDialBucket(49_600, 80_000, now - 10_000),
            {
              bucket_key: 'anthropic:daily', bucket_id: 'daily', display_name: 'Anthropic Daily',
              provider: 'anthropic', capacity: 2000, capacity_unit: 'requests',
              used_units_est: 1760, remaining_fraction: 0.12,
              window: '1d', reset_time_ms: now + 3_600_000, updated_ms: now - 10_000,
            },
          ],
        }),
        usage_rollup: signal({ completeness: 'complete', items: [] }),
        agents: signal({ completeness: 'complete', items: [] }),
      };
      const localMap = new Map();
      const state = {
        queryTable: (q) => tables[q.table] ?? signal({ completeness: 'complete', items: [] }),
        row: (t, k) => (t === 'config' && k === 'models' ? configRow : signal(undefined)),
        local: (ns, key, init) => {
          const k = ns + ':' + key;
          if (!localMap.has(k)) localMap.set(k, signal(init));
          return localMap.get(k);
        },
        mutate: async () => { throw new Error('unexpected state.mutate'); },
      };
      const themeSig = signal({
        id: 'default', scheme: 'light', contrast: 'normal',
        density: 1, textScale: 1, motionScale: 1, reducedMotion: true, forcedColors: false,
      });
      const dispatcher = createDispatcher();
      const navUrls = [];
      const registry = createWidgetRegistry({ state, theme: themeSig, dispatcher, allowFirstParty: true });
      modelsUi.registerModelsWidgets(registry, {
        now: () => now,
        tickMs: 0,
        onNavigate: (d) => { navUrls.push(String(d.url)); },
      });
      const setConfig = async (next) => {
        configRow.value = next;
        await new Promise((r) => setTimeout(r, 25));
      };
      const host = document.createElement('div');
      document.body.append(host);
      const ac = new AbortController();
      await registry.mount({ kind: 'models.quota_pill', paneId: 'pill-6204', root: host, signal: ac.signal, tainted: false, params: {} });
      await new Promise((r) => setTimeout(r, 25));
      const livePill = host.querySelector('imp-models-quota-pill');

      const autoPlugin = livePill.snapshot.pill;
      livePill.triggerElement.click();
      const autoPluginClickUrl = navUrls.at(-1) || '';

      await setConfig({ default: 'claude-opus-4-6', fallbacks: ['ep-3-high'] });
      const autoDefault = livePill.snapshot.pill;
      livePill.triggerElement.click();
      const autoDefaultClickUrl = navUrls.at(-1) || '';

      await setConfig({ default: 'claude-opus-4-6', fallbacks: ['ep-3-high'], quota_dial: 'slot-max' });
      const forcedPlugin = livePill.snapshot.pill;

      await setConfig({ default: 'ep-3-high', fallbacks: ['claude-opus-4-6'], quota_dial: 'default' });
      const forcedDefault = livePill.snapshot.pill;

      await setConfig({ default: 'ep-3-high', fallbacks: ['claude-opus-4-6'], quota_dial: 'missing-plugin' });
      const unknownFallback = livePill.snapshot.pill;

      // (4) Mount models.quota with the exact query params from autoPluginClickUrl and verify focused slot + 5m window!
      const parsed = Object.fromEntries(new URLSearchParams(autoPluginClickUrl.slice(1)).entries());
      const viewHost = document.createElement('div');
      document.body.append(viewHost);
      await registry.mount({ kind: 'models.quota', paneId: 'view-6204', root: viewHost, signal: ac.signal, tainted: false, params: parsed });
      await new Promise((r) => setTimeout(r, 30));
      const liveView = viewHost.querySelector('imp-models-quota-view');
      const vState = liveView.drivable().state();
      const drawer = liveView.querySelector('imp-models-quota-drawer');
      const drilldown = {
        focusedBucketKey: vState.drawerOpen && drawer?.open ? (drawer.bucketKey || null) : null,
        selectedTab: vState.scope || null,
        selectedWindow: vState.window || null,
      };

      ac.abort();
      host.remove();
      viewHost.remove();

      return {
        ossDefault: {
          dialMode: ossSnap.pill.dialMode,
          dialSource: ossSnap.pill.dialSource,
          ...ossGeom,
          popoverHeadline: ossHeadline,
          popoverSub: ossSub,
          clickUrl: ossClickUrl,
        },
        pluginStates,
        precedence: {
          autoPluginMode: autoPlugin.dialMode,
          autoPluginSource: autoPlugin.dialSource,
          autoPluginHeadline: autoPlugin.headlineText,
          autoPluginClickUrl,
          autoDefaultMode: autoDefault.dialMode,
          autoDefaultHeadline: autoDefault.headlineText,
          autoDefaultClickUrl,
          forcedPluginMode: forcedPlugin.dialMode,
          forcedPluginSource: forcedPlugin.dialSource,
          forcedPluginHeadline: forcedPlugin.headlineText,
          forcedDefaultMode: forcedDefault.dialMode,
          forcedDefaultHeadline: forcedDefault.headlineText,
          unknownFallbackMode: unknownFallback.dialMode,
          unknownFallbackHeadline: unknownFallback.headlineText,
        },
        drilldown,
      };
    `);

    // (1) OSS default cap proximity
    assert.equal(res.ossDefault.dialMode, 'default');
    assert.equal(res.ossDefault.dialSource, null);
    assert.equal(res.ossDefault.tone, 'warn');
    assert.equal(res.ossDefault.marker, 'triangle');
    assert.equal(res.ossDefault.markerHidden, false);
    assert.equal(res.ossDefault.arcFill, 85);
    assert.equal(res.ossDefault.textLen, 0);
    assert.equal(res.ossDefault.width, 36);
    assert.equal(res.ossDefault.height, 36);
    assert.match(res.ossDefault.aria, /^Quota: 85% of cap \(1\.7k \/ 2k req\), Anthropic Daily, resets 1h 30m, warning$/);
    assert.match(res.ossDefault.tooltip, /^Quota · 85% of cap \(1\.7k \/ 2k req\) · Anthropic Daily · resets 1h 30m$/);
    assert.match(res.ossDefault.popoverHeadline, /^85% of cap \(1\.7k \/ 2k req\)$/);
    assert.match(res.ossDefault.popoverSub, /Anthropic Daily/);
    assert.equal(res.ossDefault.clickUrl, '?view=quota');

    // (2) Custom plugin dial geometry & semantics across 0%, 62%, 78%, 125%, stale & unavailable
    const byName = Object.fromEntries(res.pluginStates.map((s) => [s.name, s]));
    assert.equal(byName['zero'].tone, 'ok');
    assert.equal(byName['zero'].markerHidden, true);
    assert.equal(byName['zero'].arcFill, 0);
    assert.match(byName['zero'].tooltip, /^Quota · 0% of cap \(0 \/ 80k tok\/s\) · Endpoint Slot 3 · Input tok\/s \(5m\)$/);

    assert.equal(byName['mid62'].tone, 'ok');
    assert.equal(byName['mid62'].markerHidden, true);
    assert.equal(byName['mid62'].arcFill, 62);
    assert.match(byName['mid62'].tooltip, /^Quota · 62% of cap \(49\.6k \/ 80k tok\/s\) · Endpoint Slot 3 · Input tok\/s \(5m\)$/);

    assert.equal(byName['warn78'].tone, 'warn');
    assert.equal(byName['warn78'].marker, 'triangle');
    assert.equal(byName['warn78'].arcFill, 78);

    assert.equal(byName['over125'].tone, 'danger');
    assert.equal(byName['over125'].marker, 'dot');
    assert.equal(byName['over125'].arcFill, 100);
    assert.match(byName['over125'].tooltip, /^Quota · 125% of cap \(100k \/ 80k tok\/s\)/);

    assert.equal(byName['stale'].tone, 'neutral');
    assert.equal(byName['stale'].marker, 'ring');
    assert.equal(byName['stale'].arcFill, 0);
    assert.doesNotMatch(byName['stale'].tooltip, /0% of cap/);

    assert.equal(byName['unavail'].tone, 'neutral');
    assert.equal(byName['unavail'].arcFill, 0);
    assert.doesNotMatch(byName['unavail'].tooltip, /0% of cap/);

    // (3) Live config precedence & user override
    assert.equal(res.precedence.autoPluginMode, 'plugin');
    assert.equal(res.precedence.autoPluginSource, 'slot-max');
    assert.match(res.precedence.autoPluginHeadline, /^62% of cap/);
    assert.equal(
      res.precedence.autoPluginClickUrl,
      '?view=quota',
    );
    assert.equal(res.precedence.autoDefaultMode, 'default');
    assert.match(res.precedence.autoDefaultHeadline, /^88% of cap/);
    assert.equal(res.precedence.autoDefaultClickUrl, '?view=quota');
    assert.equal(res.precedence.forcedPluginMode, 'plugin');
    assert.equal(res.precedence.forcedPluginSource, 'slot-max');
    assert.match(res.precedence.forcedPluginHeadline, /^62% of cap/);
    assert.equal(res.precedence.forcedDefaultMode, 'default');
    assert.match(res.precedence.forcedDefaultHeadline, /^88% of cap/);
    assert.equal(res.precedence.unknownFallbackMode, 'plugin');
    assert.equal(res.precedence.unknownFallbackHeadline, '—');

    // (4) Clicking the dial opens the full Quota overview WITHOUT auto-opening the slide-over drawer (task-6268)
    assert.equal(res.drilldown.focusedBucketKey, null);
    assert.equal(res.drilldown.selectedTab, 'all');
    assert.equal(res.drilldown.selectedWindow, '24h');
    assert.deepEqual(cdp.consoleErrors, []);
    assert.deepEqual(cdp.pageErrors, []);
  });

  it('task-6268 E2E: 443x862 mobile (touch+wheel) & 1440x900 desktop — single-action dial/tabs, full page+drawer scroll, and consistent telemetry summary', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;

    // Set 443x862 mobile viewport (matching live owner feedback screenshot) + enable touch gestures.
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 443,
      height: 862,
      deviceScaleFactor: 1,
      mobile: true,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });

    try {
      await cdp.eval<void>(`
        const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
        const NOW = Date.now();
        const MIN = 60_000;
        const slots = Array.from({ length: 14 }, (_, idx) => {
          const id = 'slot-' + (idx + 1);
          return {
            bucket_key: 'slot:' + id,
            bucket_id: id,
            display_name: 'Shared Slot ' + (idx + 1),
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 30_000,
            stale_after_ms: 15 * MIN,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0.4, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.04, pool: 10, minFloor: 0.5, tsMs: NOW - 60_000 },
                { id: 'input_tps', label: 'Input tok/s', usage: 10_000, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.1, pool: 100_000, minFloor: 5_000, tsMs: NOW - 60_000 },
                { id: 'output_tps', label: 'Output tok/s', usage: 400, level: 2_500, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.04, pool: 10_000, minFloor: 200, tsMs: NOW - 60_000 },
              ],
              guardrail: {
                slotId: id,
                status: 'healthy',
                updatedMs: NOW - 30_000,
                sampleTsMs: NOW - 60_000,
                requireOverload: true,
                endpointOverloaded: false,
                volumeFloorMet: true,
                wouldTrigger: false,
                clampHours: 2,
                userSource: 'remote',
                endpointSource: 'remote',
                dims: {
                  qps: { mine: 0.4, pool: 10, minFloor: 0.5, shareFraction: 0.25, effectiveCeiling: 2.5, proximity: 0.16, floorProtected: true, tripped: false },
                  input_tps: { mine: 10_000, pool: 100_000, minFloor: 5_000, shareFraction: 0.25, effectiveCeiling: 25_000, proximity: 0.4, floorProtected: false, tripped: false },
                  output_tps: { mine: 400, pool: 10_000, minFloor: 200, shareFraction: 0.25, effectiveCeiling: 2_500, proximity: 0.16, floorProtected: false, tripped: false },
                },
                series24h: [
                  { tsMs: NOW - 60_000, mineQps: 0.4, poolQps: 10, mineInTps: 10_000, poolInTps: 100_000, mineOutTps: 400, poolOutTps: 10_000 },
                ],
              },
            },
          };
        });
        const perUser = {
          bucket_key: 'openai:daily',
          bucket_id: 'daily',
          display_name: 'OpenAI Daily',
          provider: 'openai',
          capacity: 1000,
          capacity_unit: 'requests',
          used_units_est: 200,
          remaining_fraction: 0.8,
          window: '24h',
          updated_ms: NOW - 30_000,
        };
        const tables = {
          models: signal({
            completeness: 'complete',
            items: Array.from({ length: 10 }, (_, i) => ({
              id: 'slot-1-model-' + (i + 1),
              provider: 'router',
              bucket_id: 'slot-1',
              available: true,
              is_default: i === 0,
              meta: { slot_id: 'slot-1', in_config: true },
            })),
          }),
          quota_buckets: signal({ completeness: 'complete', items: [...slots, perUser] }),
          usage_rollup: signal({ completeness: 'complete', items: [] }),
          agents: signal({ completeness: 'complete', items: [] }),
        };
        const localMap = new Map();
        const state = {
          queryTable: (q) => tables[q.table] ?? signal({ completeness: 'complete', items: [] }),
          row: () => signal(undefined),
          local: (ns, key, init) => {
            const k = ns + ':' + key;
            if (!localMap.has(k)) localMap.set(k, signal(init));
            return localMap.get(k);
          },
          mutate: async () => ({ ok: true }),
        };
        const themeSig = signal({
          id: 'default', scheme: 'dark', contrast: 'normal',
          density: 1, textScale: 1, motionScale: 1, reducedMotion: true, forcedColors: false,
        });
        const navLog = [];
        const dispatcher = createDispatcher();
        const registry = createWidgetRegistry({ state, theme: themeSig, dispatcher, allowFirstParty: true });
        modelsUi.registerModelsWidgets(registry, {
          now: () => NOW,
          tickMs: 0,
          onNavigate: (d) => { navLog.push(d); },
        });

        const host = document.createElement('div');
        host.id = 'host-6268';
        host.style.cssText = 'position:fixed;inset:0;height:862px;width:443px;overflow:hidden;display:flex;flex-direction:column;';
        document.body.append(host);
        const ac = new AbortController();
        // Start from a deep-linked &focus= URL to verify single-action tab switching clears &focus= and closes drawer!
        await registry.mount({
          kind: 'models.quota',
          paneId: 'view-6268',
          root: host,
          signal: ac.signal,
          tainted: false,
          params: { tab: 'slots', focus: 'slot:slot-1' },
        });
        await new Promise((r) => setTimeout(r, 40));
        globalThis.__ctx6268 = { host, ac, navLog, registry };
      `);

      // (1) Verify all 4 Quota tabs switch cleanly with ZERO slide-over open and ZERO focus= param!
      const tabResults = await cdp.eval<Array<{ tab: string; drawerOpen: boolean; lastUrl: string }>>(`
        const { host, navLog } = globalThis.__ctx6268;
        const view = host.querySelector('imp-models-quota-view');
        const drawer = view.querySelector('imp-models-quota-drawer');
        const out = [];
        for (const tabVal of ['per-user', 'shared-slot', 'guardrails', 'all']) {
          const btn = view.querySelector('imp-tabs [role="tab"][data-value="' + tabVal + '"], imp-tabs button[data-value="' + tabVal + '"]');
          if (btn) btn.click();
          else view.querySelector('imp-tabs')?.dispatchEvent(new CustomEvent('imp-change', { detail: { value: tabVal }, bubbles: true }));
          await new Promise((r) => setTimeout(r, 25));
          out.push({
            tab: tabVal,
            drawerOpen: Boolean(drawer?.open),
            lastUrl: navLog.at(-1)?.url ?? '',
          });
        }
        return out;
      `);
      for (const t of tabResults) {
        assert.equal(t.drawerOpen, false, `tab ${t.tab} must not open slide-over`);
        assert.doesNotMatch(t.lastUrl, /[?&]focus=/, `tab ${t.tab} must clear &focus=`);
      }

      // (2) Real CDP mouseWheel + touch synthesizeScrollGesture on the 443x862 Quota page!
      await cdp.send('Input.dispatchMouseEvent', {
        type: 'mouseWheel',
        x: 220,
        y: 400,
        deltaX: 0,
        deltaY: 420,
      });
      await new Promise((r) => setTimeout(r, 80));
      const mobileWheelTop = await cdp.eval<number>(`
        return globalThis.__ctx6268.host.querySelector('imp-models-quota-view').scrollTop;
      `);
      assert.ok(mobileWheelTop > 0, `expected 443x862 wheel scrollTop > 0, got ${mobileWheelTop}`);

      // Reset to top and verify real touch drag scroll (touchStart/touchMove/touchEnd) advances + reaches bottom row unclipped!
      await cdp.eval<void>(`globalThis.__ctx6268.host.querySelector('imp-models-quota-view').scrollTop = 0;`);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 220, y: 500, id: 1 }] });
      for (let y = 460; y >= 180; y -= 40) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 220, y, id: 1 }] });
        await new Promise((r) => setTimeout(r, 16));
      }
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await new Promise((r) => setTimeout(r, 120));
      const mobileTouchState = await cdp.eval<{ top: number; maxScroll: number; lastRowBottom: number; viewBottom: number }>(`
        const view = globalThis.__ctx6268.host.querySelector('imp-models-quota-view');
        const top = view.scrollTop;
        const maxScroll = Math.max(0, view.scrollHeight - view.clientHeight);
        view.scrollTop = maxScroll;
        const rows = view.querySelectorAll('[data-part="inspect-btn"]');
        const lastRect = rows.length ? rows[rows.length - 1].getBoundingClientRect() : { bottom: 0 };
        const viewRect = view.getBoundingClientRect();
        return { top, maxScroll, lastRowBottom: lastRect.bottom, viewBottom: viewRect.bottom };
      `);
      assert.ok(mobileTouchState.top > 0, `expected 443x862 touch scrollTop > 0, got ${JSON.stringify(mobileTouchState)}`);
      assert.ok(
        mobileTouchState.lastRowBottom <= mobileTouchState.viewBottom + 2,
        `expected last row unclipped at bottom (${mobileTouchState.lastRowBottom} <= ${mobileTouchState.viewBottom})`,
      );

      // (3) Explicitly click slot-1 inspect row -> opens slide-over drawer -> wheel + touch scroll drawer -> close -> page still scrolls!
      const drawerOpened = await cdp.eval<boolean>(`
        const view = globalThis.__ctx6268.host.querySelector('imp-models-quota-view');
        view.scrollTop = 0;
        const btn = view.querySelector('[data-part="inspect-btn"][data-bucket-key="slot:slot-1"]') || view.querySelector('[data-part="inspect-btn"]');
        btn?.click();
        // Wait for spring enter animation to settle (tx ~= 0) so pointer coordinates land inside the drawer panel.
        for (let i = 0; i < 40; i++) {
          const impD = view.querySelector('imp-models-quota-drawer imp-drawer');
          const r = impD?.getBoundingClientRect();
          if (impD && r && r.right <= 445 && r.left < 150) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        return Boolean(view.querySelector('imp-models-quota-drawer')?.open);
      `);
      assert.equal(drawerOpened, true);

      await cdp.send('Input.dispatchMouseEvent', {
        type: 'mouseWheel',
        x: 280,
        y: 420,
        deltaX: 0,
        deltaY: 360,
      });
      await new Promise((r) => setTimeout(r, 80));
      const drawerScrollState = await cdp.eval<{
        scrollTop: number;
        sh: number;
        ch: number;
        hit: string;
        rect: { x: number; y: number; w: number; h: number };
        state: string;
        tx: string;
        horizOverflow: boolean;
      }>(`
        const impDrawer = globalThis.__ctx6268.host.querySelector('imp-models-quota-drawer imp-drawer');
        const dcs = impDrawer ? getComputedStyle(impDrawer) : null;
        const pInert = impDrawer?.parentElement?.inert;
        const stack = document.elementsFromPoint(280, 420).slice(0, 4).map((e) => e.tagName + '.' + (e.className || '') + '(z=' + getComputedStyle(e).zIndex + ')');
        const r = impDrawer ? impDrawer.getBoundingClientRect() : { x: 0, y: 0, width: 0, height: 0 };
        return {
          scrollTop: impDrawer?.scrollTop ?? 0,
          sh: impDrawer?.scrollHeight ?? 0,
          ch: impDrawer?.clientHeight ?? 0,
          hit: stack.join(' > ') + ' | d(pe=' + dcs?.pointerEvents + ',vis=' + dcs?.visibility + ',z=' + dcs?.zIndex + ',inert=' + impDrawer?.inert + ',pInert=' + pInert + ',open=' + impDrawer?.open + ',hid=' + impDrawer?.hidden + ')',
          rect: { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.width), h: Math.round(r.height) },
          state: impDrawer?.dataset?.state || '',
          tx: impDrawer ? getComputedStyle(impDrawer).transform : '',
          horizOverflow: impDrawer ? impDrawer.scrollWidth > impDrawer.clientWidth + 2 : false,
        };
      `);
      assert.ok(drawerScrollState.scrollTop > 0, `expected drawer wheel scrollTop > 0, got ${JSON.stringify(drawerScrollState)}`);
      assert.equal(drawerScrollState.horizOverflow, false);

      // Verify real touch drag scroll inside the slide-over drawer as well!
      await cdp.eval<void>(`
        const impDrawer = globalThis.__ctx6268.host.querySelector('imp-models-quota-drawer imp-drawer');
        if (impDrawer) impDrawer.scrollTop = 0;
      `);
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: 280, y: 500, id: 2 }] });
      for (let y = 460; y >= 200; y -= 40) {
        await cdp.send('Input.dispatchTouchEvent', { type: 'touchMove', touchPoints: [{ x: 280, y, id: 2 }] });
        await new Promise((r) => setTimeout(r, 16));
      }
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await new Promise((r) => setTimeout(r, 120));
      const drawerTouchTop = await cdp.eval<number>(`
        return globalThis.__ctx6268.host.querySelector('imp-models-quota-drawer imp-drawer')?.scrollTop ?? 0;
      `);
      assert.ok(drawerTouchTop > 0, `expected drawer touch scrollTop > 0, got ${drawerTouchTop}`);

      // Close drawer & verify Quota page still scrolls freely!
      const postCloseScroll = await cdp.eval<number>(`
        const view = globalThis.__ctx6268.host.querySelector('imp-models-quota-view');
        view.querySelector('imp-models-quota-drawer')?.close();
        await new Promise((r) => setTimeout(r, 40));
        view.scrollTop = 0;
        return view.scrollTop;
      `);
      assert.equal(postCloseScroll, 0);
      await cdp.send('Input.dispatchMouseEvent', {
        type: 'mouseWheel',
        x: 220,
        y: 400,
        deltaX: 0,
        deltaY: 300,
      });
      await new Promise((r) => setTimeout(r, 80));
      const afterCloseWheelTop = await cdp.eval<number>(`
        return globalThis.__ctx6268.host.querySelector('imp-models-quota-view').scrollTop;
      `);
      assert.ok(afterCloseWheelTop > 0, `expected page scroll after closing drawer > 0, got ${afterCloseWheelTop}`);

      // (4) Desktop 1440x900 viewport check
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 1440,
        height: 900,
        deviceScaleFactor: 1,
        mobile: false,
      });
      const desktopRes = await cdp.eval<{ scrollable: boolean; scrolled: number; horizOverflow: boolean }>(`
        const host = globalThis.__ctx6268.host;
        host.style.width = '1440px';
        host.style.height = '900px';
        await new Promise((r) => setTimeout(r, 30));
        const view = host.querySelector('imp-models-quota-view');
        const scrollable = view.scrollHeight > view.clientHeight;
        view.scrollTop = 180;
        const scrolled = view.scrollTop;
        const horizOverflow = view.scrollWidth > view.clientWidth + 2;
        globalThis.__ctx6268.ac.abort();
        host.remove();
        delete globalThis.__ctx6268;
        return { scrollable, scrolled, horizOverflow };
      `);
      assert.equal(desktopRes.scrollable, true);
      assert.ok(desktopRes.scrolled > 0);
      assert.equal(desktopRes.horizOverflow, false);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });
});
