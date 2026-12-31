// Real headless Chrome CDP E2E + full craft matrix for packages/models/ui:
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
  'toast', 'omnibox', 'section',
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
  <link rel="stylesheet" href="/packages/models/ui/quota.css">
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
    import * as modelsUi from '/packages/models/ui/index.js';
    import { createWidgetRegistry } from '@imp/core/widgets.js';
    import { createDispatcher } from '@imp/core/dispatch.js';
    import { signal } from '@imp/core/reactive.js';
    import { setTheme, setUserPrefs } from '@imp/theme';
    const toProfile = (row) => {
      if (!row || typeof row !== 'object' || Array.isArray(row.constraints)) return row;
      const meta = row.meta && typeof row.meta === 'object' ? { ...row.meta } : {};
      const poolKind = row.pool_kind ?? meta.poolKind ?? meta.pool_kind ?? 'model';
      const noLimit = row.no_limit === true || meta.no_limit === true;
      const cap = typeof row.capacity === 'number' && Number.isFinite(row.capacity) ? row.capacity : null;
      const remFrac = typeof row.remaining_fraction === 'number' && Number.isFinite(row.remaining_fraction) ? row.remaining_fraction : null;
      const usedEst = typeof row.used_units_est === 'number' && Number.isFinite(row.used_units_est) ? row.used_units_est : null;
      const remUnits = cap !== null && usedEst !== null ? Math.max(0, cap - usedEst) : cap !== null && remFrac !== null ? cap * remFrac : null;
      const effRem = remFrac !== null ? remFrac : cap !== null && cap > 0 && remUnits !== null ? Math.max(0, Math.min(1, remUnits / cap)) : null;
      const unit = typeof row.capacity_unit === 'string' && row.capacity_unit ? row.capacity_unit : 'requests';
      const winMap = { '1m': 60e3, '5m': 300e3, '15m': 900e3, '1h': 3600e3, '4h': 14400e3, '5h': 18000e3, '6h': 21600e3, '12h': 43200e3, '20h': 72000e3, '24h': 86400e3, '7d': 604800e3, '30d': 2592e6 };
      const winMs = winMap[String(row.window ?? '')] ?? 86400e3;
      const resetMs = typeof row.reset_time_ms === 'number' && row.reset_time_ms > 0 ? Math.trunc(row.reset_time_ms) : null;
      const burn = typeof row.burn_pct_per_hr === 'number' && row.burn_pct_per_hr > 0 ? row.burn_pct_per_hr : null;
      const gr = meta.guardrail && typeof meta.guardrail === 'object' ? meta.guardrail : null;
      const constraints = [];
      if (noLimit) {
        constraints.push({ kind: 'unmetered', id: 'unmetered' });
      } else if (gr) {
        const dims = gr.dims && typeof gr.dims === 'object' ? gr.dims : {};
        const axes = [];
        for (const [k, d] of Object.entries(dims)) {
          if (!d || typeof d !== 'object') continue;
          const mine = typeof d.mine === 'number' ? d.mine : null;
          const pool = typeof d.pool === 'number' ? d.pool : null;
          const share = mine !== null && pool !== null && pool > 0 ? mine / pool : null;
          const ls = d.shareFraction ?? d.share_fraction;
          const mf = d.minFloor ?? d.min_floor;
          const cv = (n) => ({ origin: 'reported', value: n });
          axes.push({
            axis: k,
            ...(typeof ls === 'number' ? { limit_share: ls } : {}),
            ...(typeof mf === 'number' && mf > 0 ? { min_floor: mf } : {}),
            ...(mine !== null ? { account_mine: cv(mine) } : {}),
            ...(pool !== null ? { pool_total: cv(pool) } : {}),
            ...(share !== null ? { share: cv(share) } : {}),
          });
        }
        const gTs = gr.sampleTsMs ?? gr.sample_ts_ms ?? gr.updatedMs ?? gr.updated_ms;
        const ch = gr.clampHours ?? gr.clamp_hours;
        constraints.push({
          kind: 'shared_pool_guardrail',
          id: 'guardrail',
          pool_id: gr.slotId ?? gr.slot_id ?? row.bucket_id ?? row.bucket_key ?? 'slot',
          window_ms: 300e3,
          require_overload: (gr.requireOverload ?? gr.require_overload) !== false,
          endpoint_overloaded: (gr.endpointOverloaded ?? gr.endpoint_overloaded) === true,
          volume_floor_met: (gr.volumeFloorMet ?? gr.volume_floor_met) !== false,
          would_trigger: (gr.wouldTrigger ?? gr.would_trigger) === true,
          ...(typeof ch === 'number' ? { clamp_hours: ch } : {}),
          ...(typeof gTs === 'number' ? { sample_ts_ms: gTs } : {}),
          axes,
        });
        const sl = gr.sourceLinks ?? gr.source_links;
        if (sl && !meta.source_links && !meta.sourceLinks) meta.source_links = sl;
        if (gr.windows && !meta.windows) meta.windows = gr.windows;
        if (gr.series24h && !meta.series24h) meta.series24h = gr.series24h;
        if (gr.health && !meta.guardrailHealth) meta.guardrailHealth = gr.health;
        delete meta.guardrail;
      } else if (typeof meta.rpmLimit === 'number' || typeof meta.tpmLimit === 'number') {
        const axes = [];
        if (typeof meta.rpmLimit === 'number') axes.push({ unit: 'rpm', limit: meta.rpmLimit, ...(effRem !== null ? { remaining: meta.rpmLimit * effRem } : {}) });
        if (typeof meta.tpmLimit === 'number') axes.push({ unit: 'tpm', limit: meta.tpmLimit, ...(effRem !== null ? { remaining: meta.tpmLimit * effRem } : {}) });
        constraints.push({ kind: 'rate_limit', id: 'rate', window_ms: 60e3, source: 'provider_api', axes });
      } else if (effRem !== null || remUnits !== null || cap !== null || resetMs !== null || burn !== null) {
        constraints.push({
          kind: 'rolling_budget', id: 'primary', window_ms: winMs, unit,
          ...(effRem !== null ? { remaining_fraction: effRem } : {}),
          ...(cap !== null ? { limit_units: cap } : {}),
          ...(remUnits !== null ? { remaining_units: remUnits } : {}),
          ...(usedEst !== null ? { used_units: usedEst } : {}),
          ...(resetMs !== null ? { reset_at_ms: resetMs } : {}),
          ...(burn !== null ? { burn_pct_per_hr: burn } : {}),
        });
      }
      const hs = {};
      if (typeof meta.errors429Tracked === 'boolean') hs.errors_429_tracked = meta.errors429Tracked;
      if (typeof meta.userQuota429Count1h === 'number') hs.user_quota_429_count_1h = meta.userQuota429Count1h;
      if (typeof meta.userQuota429Pct1h === 'number') hs.user_quota_429_pct_1h = meta.userQuota429Pct1h;
      if (typeof meta.capacity429Pct1h === 'number') hs.capacity_429_pct_1h = meta.capacity429Pct1h;
      if (typeof meta.utilizationPct15m === 'number') hs.utilization_pct_15m = meta.utilizationPct15m;
      const co = row.circuit_open_until_ms ?? meta.circuitOpenUntilMs ?? meta.circuit_open_until_ms;
      const sa = row.stale_after_ms ?? meta.staleAfterMs ?? meta.stale_after_ms;
      delete meta.regime;
      const out = {
        ...row,
        pool_kind: poolKind,
        constraints,
        ...(typeof co === 'number' ? { circuit_open_until_ms: co } : {}),
        ...(typeof sa === 'number' ? { stale_after_ms: sa } : {}),
        ...(Object.keys(hs).length > 0 ? { health_signals: hs } : {}),
        meta,
      };
      for (const k of ['remaining_fraction', 'remaining_units_est', 'used_units_est', 'capacity', 'capacity_unit', 'reset_time_ms', 'burn_pct_per_hr', 'no_limit', 'window']) delete out[k];
      return out;
    };
    const pSig = (init) => {
      const norm = (v) => v && Array.isArray(v.items) ? { ...v, items: v.items.map(toProfile) } : v;
      const inner = signal(norm(init));
      return {
        get value() { return inner.value; },
        set value(v) { inner.value = norm(v); },
        peek() { return inner.peek(); },
        subscribe(fn) { return inner.subscribe(fn); },
      };
    };
    const normInput = (inp) => inp && Array.isArray(inp.profiles) ? { ...inp, profiles: inp.profiles.map(toProfile) } : inp;
    for (const tag of ['imp-models-quota-pill', 'imp-models-quota-view']) {
      const ctor = customElements.get(tag);
      if (ctor?.prototype?.setData) {
        const orig = ctor.prototype.setData;
        ctor.prototype.setData = function (inp, now) { return orig.call(this, normInput(inp), now); };
      }
    }
    const testModelsUi = {
      ...modelsUi,
      evaluateQuotaRisk: (inp, opts) => modelsUi.evaluateQuotaRisk(normInput(inp), opts),
    };
    globalThis.__test = { modelsUi: testModelsUi, rawModelsUi: modelsUi, createWidgetRegistry, createDispatcher, signal, pSig, toProfile, setTheme, setUserPrefs };
  </script>
</body>
</html>`;

function resolveServedFile(urlPath: string): string | null {
  const clean = normalize((urlPath.split('?')[0] ?? '/')).replace(/^\/+/, '');
  if (clean.includes('..')) return null;
  const distCandidate = clean
    .replace(/^ui\/(core|components|theme)\/([^/]+\.js)$/, 'ui/$1/dist/$2')
    .replace(/^ui\/core\/(host|webmcp)\/([^/]+\.js)$/, 'ui/core/$1/dist/$2')
    .replace(/^packages\/models\/ui\/([^/]+\.js)$/, 'packages/models/ui/dist/$1');
  for (const rel of [distCandidate, clean]) {
    const abs = join(ROOT, rel.startsWith('ui/') ? `clients/web/${rel.slice(3)}` : rel);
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

describe('packages/models/ui headless Chrome CDP suite', { skip: !chromeBin }, () => {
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

  it('models.quota_pill: 32x32 dial with centered rounded %, all 6 CVD states, live aria/tooltip, hover popover, ArrowDown/Esc & click->?view=quota', async () => {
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
      pill.setData({ profiles: [{ bucket_key: 'a:ok', display_name: 'Alpha OK', provider: 'a', remaining_fraction: 0.84, updated_ms: NOW - MIN }] }, NOW);
      snap('ok');
      pill.setData({ profiles: [{ bucket_key: 'a:stale', display_name: 'Alpha Stale', provider: 'a', remaining_fraction: 0.84, updated_ms: NOW - 25 * MIN }] }, NOW);
      snap('stale');
      pill.setData({ profiles: [{ bucket_key: 'a:warn', display_name: 'Alpha Low', provider: 'a', remaining_fraction: 0.19, reset_time_ms: NOW + 2 * HR, updated_ms: NOW - MIN }] }, NOW);
      snap('warn');
      pill.setData({ profiles: [{ bucket_key: 'a:crit', display_name: 'Alpha Critical', provider: 'a', remaining_fraction: 0.05, reset_time_ms: NOW + 2 * HR, updated_ms: NOW - MIN }] }, NOW);
      snap('danger');
      pill.setData({
        profiles: [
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

    assert.equal(res.triggerW, 34);
    assert.equal(res.triggerH, 34);
    assert.equal(res.iconW, 32);
    assert.equal(res.iconH, 32);
    const expectedText = new Map([
      ['empty', '—'],
      ['ok', '16%'],
      ['stale', '—'],
      ['warn', '81%'],
      ['danger', '95%'],
      ['blocked', '100%'],
    ]);
    for (const s of res.states) {
      assert.equal(s.text, expectedText.get(s.name), `unexpected centered dial text in state ${s.name}`);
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

  it('models.quota operational states: loading skeleton, offline error+Retry, empty->?view=settings&section=models, per-tab empty & unmetered states, and non-blocking error', async () => {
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
        hasScopeTabs: boolean;
        scopeAfterLegacy: string;
        slotsEmptyTitle: string;
        hasLegacyPlot: boolean;
        hasLegacyKpi: boolean;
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
        profiles: [
          { bucket_key: 'u:one', display_name: 'Unlimited One', provider: 'alpha', no_limit: true, updated_ms: NOW - MIN },
          { bucket_key: 'u:two', display_name: 'Unlimited Two', provider: 'alpha', no_limit: true, updated_ms: NOW - MIN },
        ],
      }, { nowMs: NOW });
      const scopeTabs = view.querySelector('[data-part="scope-tabs"]');
      const slotsEmptyTitle = view.querySelector('[data-part="tab-empty"]')?.title ?? '';
      view.scope = 'models';
      const unmetered = {
        state: view.dataset.state,
        hasScopeTabs: Boolean(scopeTabs),
        scopeAfterLegacy: view.scope,
        slotsEmptyTitle,
        hasLegacyPlot: Boolean(view.querySelector('[data-part="plot-section"]')),
        hasLegacyKpi: Boolean(view.querySelector('imp-kpi')),
      };

      view.error = 'Refresh timed out';
      const nonBlocking = {
        contentVisible: !view.querySelector('[data-part="content"]').hidden,
        inlineErrVisible: !view.querySelector('[data-part="inline-error"]').hidden,
      };
      return { loadingState, skeletons, errorState, retries, emptyState, emptyTitle, settingsNav, unmetered, nonBlocking };
    `);

    assert.equal(res.loadingState, 'loading');
    assert.ok(res.skeletons >= 3, `expected loading skeletons >= 3, got ${res.skeletons}`);
    assert.equal(res.errorState, 'error');
    assert.equal(res.retries, 1);
    assert.equal(res.emptyState, 'empty');
    assert.equal(res.emptyTitle, 'No model providers configured');
    assert.equal(res.settingsNav, '?view=settings&section=models');
    assert.deepEqual(res.unmetered, {
      state: 'unmetered',
      hasScopeTabs: false,
      scopeAfterLegacy: 'shared-slot',
      slotsEmptyTitle: 'No shared slots',
      hasLegacyPlot: false,
      hasLegacyKpi: false,
    });
    assert.deepEqual(res.nonBlocking, { contentVisible: true, inlineErrVisible: true });
  });

  it('registerModelsWidgets via clients/web/core/widgets: reactive Store, Slots + Models tabs, deep-link param.q, drawer, ?view=agents cross-link, Esc focus restore, omnibox, Undo & tainted clamp', async () => {
    const res = await cdp.eval<{
      pillSeverity: string;
      legacyAllScope: string;
      slotCardCount: number;
      summaryText: string;
      providerGroups: string[];
      deepLinkFilteredModels: string[];
      deepLinkHighlighted: boolean;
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
        quota_profiles: globalThis.__test.pSig({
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
        quota_snapshots: signal({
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
      const mountedView = await registry.mount({ kind: 'models.quota', paneId: 'pane-quota', root: main, signal: viewAc.signal, params: { tab: 'all' } });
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
      const legacyAllScope = view.scope;
      const slotCardCount = view.querySelectorAll('[data-part="slot-card"][data-compact]').length;

      // Deep-link param.q filters shared slots (matching member model, excluding non-slot models)
      mountedView.setParams({ q: 'gamma:slot-m1', model: 'gamma:slot-m1' });
      await new Promise((r) => requestAnimationFrame(r));
      const deepLinkFilteredModels = [...view.querySelectorAll('[data-part="slot-card"][data-bucket-key]')].map((el) => el.dataset.bucketKey);
      const deepLinkHighlighted = view.highlightedKey === 'model:slot:shared-1:gamma:slot-m1';

      // Legacy tab=models normalizes cleanly to unfiltered shared-slot view with zero endpoint rows
      mountedView.setParams({ tab: 'models' });
      await new Promise((r) => requestAnimationFrame(r));
      const summaryText = view.scope;
      const providerGroups = [...view.querySelectorAll('[data-part="ep-row"]')].map((el) => el.textContent.trim());

      // Refresh action on Quota view
      view.querySelector('[data-part="refresh"]').click();
      await new Promise((r) => setTimeout(r, 20));

      // Omnibox healthy-first ordering
      const prov = omnibox.providers.find((p) => p.id === 'models.omnibox.models');
      const omniModels = prov.query({ trigger: '/', query: 'model', target: null, signal: viewAc.signal }).map((i) => i.label);

      // Focus slot title button and click to open <imp-drawer side="end">
      const slotInspect = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-1"] [data-part="slot-title-btn"]');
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
        legacyAllScope,
        slotCardCount,
        summaryText,
        providerGroups,
        deepLinkFilteredModels,
        deepLinkHighlighted,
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
        restoredLabel: host?.getAttribute?.('aria-label') ?? host?.textContent?.trim() ?? null,
      };
    `);

    assert.equal(res.pillSeverity, 'warn');
    assert.equal(res.legacyAllScope, 'shared-slot');
    assert.equal(res.slotCardCount, 1);
    assert.equal(res.summaryText, 'shared-slot');
    assert.deepEqual(res.providerGroups, []);
    assert.deepEqual(res.deepLinkFilteredModels, ['slot:shared-1']);
    assert.equal(res.deepLinkHighlighted, true);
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
    assert.equal(escCheck.restoredLabel, 'Shared Compute Slot 1');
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
            const epId = document.querySelector('imp-models-quota-view [data-part="slot-title-btn"]');
            const epMeta = document.querySelector('imp-models-quota-view [data-part="slot-compact-lbl"]');
            const cell = document.querySelector('imp-models-quota-view [data-part="slot-compact-num"]:not([data-muted])');
            const pill = document.querySelector('imp-models-quota-pill [data-part="trigger"]');
            const tabular =
              getComputedStyle(epMeta).fontVariantNumeric.includes('tabular-nums') &&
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
              kpiVal: cr(epId),
              kpiLbl: cr(epMeta),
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
      const t = document.querySelector('imp-models-quota-view [data-part="slot-history-dims"] [role="tab"]').getBoundingClientRect();
      const i = document.querySelector('imp-models-quota-view [data-part="slot-title-btn"]').getBoundingClientRect();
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
        profiles: [{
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
      view.scope = 'models';
      view.inspectPool('slot:' + payload);
      await new Promise((r) => setTimeout(r, 30));

      const anchors = [...document.querySelectorAll('a')].map((a) => ({ href: a.getAttribute('href'), text: a.textContent.trim() }));
      const injectedImgs = document.querySelectorAll('imp-models-quota-pill img, imp-models-quota-view img').length;
      const injectedScripts = document.querySelectorAll('imp-models-quota-pill script, imp-models-quota-view script').length;
      const impGlobals = Object.keys(window).filter((k) => k.startsWith('__IMP'));

      pill.closePopover();
      view.drawerElement.close();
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
      const bucketsSig = globalThis.__test.pSig({ completeness: 'loading', items: [] });
      const modelsSig = signal({
        completeness: 'complete',
        items: [
          { id: 'gemini:gemini-2.5-pro', display_name: 'Gemini 2.5 Pro', provider: 'gemini', bucket_id: 'pro', available: true, status: 'live', meta: { in_config: true } },
          { id: 'gemini:gemini-2.5-flash', display_name: 'Gemini 2.5 Flash', provider: 'gemini', bucket_id: 'flash', available: true, status: 'live', meta: { in_config: true } },
          { id: 'router:slot-m1', display_name: 'Slot Model 1', provider: 'router', bucket_id: 's1', available: true, status: 'live', meta: { in_config: true, slot_id: 's1' } },
          { id: 'router:slot-m2', display_name: 'Slot Model 2', provider: 'router', bucket_id: 's1', available: true, status: 'live', meta: { in_config: true, slot_id: 's1' } },
        ],
      });
      const tables = {
        quota_profiles: bucketsSig,
        models: modelsSig,
        quota_snapshots: signal({ completeness: 'complete', items: [] }),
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
      await selectInOmnibox('/quota', 'Open shared-slot quota view');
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
        params: { focus: 'slot:s1' },
      });
      await new Promise((r) => setTimeout(r, 25));
      bucketsSig.value = { completeness: 'complete', items: liveBuckets };
      await new Promise((r) => setTimeout(r, 30));
      const view = main.querySelector('imp-models-quota-view');
      const pendingDeepLinkOpened = view.drawerElement.open && view.drawerElement.bucketKey === 'slot:s1';

      // P1-7: All 3 drivable() specs expose real WebMCP commands.
      const drivableCounts = {
        pill: pill.drivable().commands?.length ?? 0,
        view: view.drivable().commands?.length ?? 0,
        drawer: view.drawerElement.drivable().commands?.length ?? 0,
      };

      // P3-2: Legacy scope='models' stays shared-slot-only and excludes non-slot pools/endpoint rows.
      view.scope = 'models';
      await new Promise((r) => setTimeout(r, 20));
      const constrainedShowsModelCount =
        view.scope === 'shared-slot' &&
        Boolean(view.querySelector('[data-part="slot-card"][data-bucket-key="slot:s1"]')) &&
        view.querySelectorAll('[data-part="slot-card"]').length === 1 &&
        !view.querySelector('[data-part="ep-row"]');

      // 3. P1-3: Transient error on set_default surfaces danger toast and NEVER latches view.readOnly;
      // models.set_default is exclusively owned by packages/models (no legacy workbench.model.set fallback).
      failNext = true;
      view.inspectPool('slot:s1');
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
          id: 'models.set_default',
          title: 'Set model',
          description: 'Models plugin default model command',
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
      view.inspectPool('slot:s1');
      await new Promise((r) => setTimeout(r, 25));
      view.drawerElement.querySelector('[data-part="set-default"]').click();
      await new Promise((r) => setTimeout(r, 35));
      view.drawerElement.close();
      await new Promise((r) => setTimeout(r, 25));

      // 4. P2-2: Click slot title button, force live snapshot re-render while open, close drawer -> focus restores to slot-title-btn.
      const slotInspect = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:s1"] [data-part="slot-title-btn"]');
      slotInspect.focus();
      slotInspect.click();
      await new Promise((r) => setTimeout(r, 25));
      bucketsSig.value = { completeness: 'complete', items: liveBuckets.map((b) => ({ ...b })) };
      await new Promise((r) => setTimeout(r, 25));
      view.drawerElement.close();
      await new Promise((r) => setTimeout(r, 30));
      const restoredAfterLiveRerender =
        document.activeElement?.getAttribute?.('data-part') === 'slot-title-btn' &&
        document.activeElement?.closest?.('[data-part="slot-card"][data-bucket-key="slot:s1"]') !== null;

      // 5. P1-4: Switching window 1h -> 5m, clearFilters() & pill click clears absent quota URL keys!
      const clickWinTab = (label) => {
        const btn = [...view.querySelectorAll('[data-part="slot-window-tabs"] [role="tab"]')].find((b) => b.textContent?.trim() === label);
        if (!btn) throw new Error('missing window tab: ' + label);
        btn.click();
      };
      localMap.set('url:widget:models.quota:scope', signal('models'));
      const filterInput = view.querySelector('[data-part="filter-input"] input, imp-input input');
      filterInput.value = 'slot';
      filterInput.dispatchEvent(new Event('input', { bubbles: true }));
      clickWinTab('1h');
      await new Promise((r) => setTimeout(r, 20));
      const urlAfterSlots = readUrlState('models.quota');
      clickWinTab('5m');
      await new Promise((r) => setTimeout(r, 20));
      const urlAfterPerUser = readUrlState('models.quota');
      const urlAfterAll = urlAfterPerUser;
      view.clearFilters();
      await new Promise((r) => setTimeout(r, 20));
      const urlAfterClear = readUrlState('models.quota');
      pill.triggerElement.click();
      const urlAfterPillClick = readUrlState('models.quota_pill');

      // 6. P1-6: Tainted mount WITHOUT onSetDefaultModel clamps view.readOnly, drawer, omnibox, AND dynamic setTainted(true)!
      view.inspectPool('slot:s1');
      await new Promise((r) => setTimeout(r, 15));
      const untaintedHasRowSetDefault = Boolean(view.drawerElement.querySelector('[data-part="set-default"]'));
      mountedView.setTainted(true);
      await new Promise((r) => setTimeout(r, 25));
      const dynamicTaintClamped = untaintedHasRowSetDefault && view.readOnly === true && !view.drawerElement.querySelector('[data-part="set-default"]');
      mountedView.setTainted(false);
      view.drawerElement.close();
      await new Promise((r) => setTimeout(r, 25));

      const taintHost = document.createElement('div');
      document.body.append(taintHost);
      const taintAc = new AbortController();
      await registry.mount({
        kind: 'models.quota', paneId: 'p-taint', root: taintHost, signal: taintAc.signal,
        tainted: true, params: { tab: 'models', focus: 'slot:s1' },
      });
      await new Promise((r) => setTimeout(r, 25));
      const taintView = taintHost.querySelector('imp-models-quota-view');
      const taintedReadOnly = taintView.readOnly;
      const taintedDrawerSetDefault = Boolean(taintView.drawerElement.querySelector('[data-part="set-default"]'));
      const taintedExpandedRowSetDefault = Boolean(taintView.querySelector('[data-part="row-set-default"]'));
      const activeProv = omnibox.providers.find((p) => p.id === 'models.omnibox.models');
      const taintOmniItems = await activeProv.query({ trigger: '/', query: 'flash', fullValue: '/flash', cursor: 6, signal: taintAc.signal });
      const taintOmniModelItems = taintOmniItems.filter((i) => i.id.startsWith('models.use:'));
      const taintedOmniModelDisabled = taintOmniModelItems.length > 0 && taintOmniModelItems.every((i) => i.disabled === true);
      taintAc.abort();
      taintHost.remove();

      // 7. P3-2: buckets = [] with models.length > 0 shows "No shared slots" on Slots tab while keeping Models populated.
      bucketsSig.value = { completeness: 'complete', items: [] };
      view.scope = 'shared-slot';
      await new Promise((r) => setTimeout(r, 25));
      const noTelemetryEmptyTitle = view.querySelector('[data-part="tab-empty"]')?.title ?? '';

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
    assert.deepEqual(res.workbenchFallbackModels, ['router:slot-m1']);
    assert.equal(res.readOnlyAfterTransientErr, false);
    assert.equal(res.errorToastShown, true);
    // P1-4: URL params never leave stale scope/tab/window/q/focus keys behind.
    assert.equal(res.urlAfterPerUser['tab'], 'slots');
    assert.equal(res.urlAfterPerUser['scope'], undefined);
    assert.equal(res.urlAfterPerUser['window'], undefined);
    assert.equal(res.urlAfterPerUser['q'], 'slot');
    assert.equal(res.urlAfterSlots['tab'], 'slots');
    assert.equal(res.urlAfterSlots['window'], '1h');
    assert.equal(res.urlAfterSlots['scope'], undefined);
    assert.equal(res.urlAfterAll['tab'], 'slots');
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
    assert.match(res.noTelemetryEmptyTitle, /No shared slots/);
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
      const pctEl = trigger.querySelector('[data-part="dial-pct"]');
      const tip = pill.querySelector('imp-tooltip');

      const readDial = (name) => ({
        name,
        tone: pill.dataset.tone ?? '',
        fillPct: pill.dataset.gauge ?? null,
        arcHidden: arc.hasAttribute('hidden'),
        emptyHidden: !pctEl.hasAttribute('data-empty'),
        arcFill: Number((arc.getAttribute('stroke-dasharray') ?? '0 100').split(' ')[0]),
        pctText: pctEl.textContent.trim(),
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
        profiles: [{
          bucket_key: 'slot:stale', display_name: 'Stale Slot', provider: 'router', updated_ms: NOW - 8 * MIN,
          meta: { poolKind: 'slot', metrics5m: [{ id: 'qps', label: 'QPS', usage: 2, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.2, pool: 10, tsMs: NOW - 8 * MIN }] },
        }],
      }, { nowMs: NOW });
      dialStates.push(readDial('stale'));

      // 3. Fractional 2.5% of 25% level = 10% (ok/green, NOT 2.5%)
      pill.snapshot = modelsUi.evaluateQuotaRisk({
        profiles: [{
          bucket_key: 'slot:frac', display_name: 'Slot Frac', provider: 'router', updated_ms: NOW - MIN,
          meta: { poolKind: 'slot', metrics5m: [{ id: 'qps', label: 'QPS', usage: 0.25, level: 2.5, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.025, pool: 10, tsMs: NOW - MIN }] },
        }],
      }, { nowMs: NOW });
      dialStates.push(readDial('ok10'));

      // 4. Multi-metric bucket: QPS 10%, Input tok/s 82% (20.5% / 25%), Output tok/s 40% (8% / 20%) -> max 82% (warn/amber)
      const multiInput = {
        profiles: [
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
        profiles: [{
          bucket_key: 'slot:burst', display_name: 'Burst Slot', provider: 'router', updated_ms: NOW - 15_000,
          meta: { poolKind: 'slot', metrics5m: [{ id: 'output_tps', label: 'Output tok/s', usage: 240, level: 200, unit: 'tok/s', shareLimit: 0.2, shareUsage: 0.24, pool: 1000, tsMs: NOW - 15_000 }] },
        }],
      }, { nowMs: NOW });
      pill.snapshot = burstSnap;
      dialStates.push(readDial('burst120'));

      // 6. Zero level: 0% allowed -> Blocked (danger/red, no NaN/Infinity)
      pill.snapshot = modelsUi.evaluateQuotaRisk({
        profiles: [{
          bucket_key: 'slot:zero', display_name: 'Zero Slot', provider: 'router', updated_ms: NOW - MIN,
          meta: { poolKind: 'slot', metrics5m: [{ id: 'qps', label: 'QPS', usage: 0, level: 0, unit: 'req/s', shareLimit: 0, shareUsage: 0, pool: 10, tsMs: NOW - MIN }] },
        }],
      }, { nowMs: NOW });
      dialStates.push(readDial('blocked0'));

      // Quota Slots tab inspection on multi-metric + stale + unmetered set
      view.setData(multiInput, { nowMs: NOW, window: '5m' });
      await new Promise((r) => requestAnimationFrame(r));
      const multiCard = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:multi"]');
      const kpiMax5m = multiCard?.querySelector('[data-part="slot-compact-badges"] imp-badge')?.textContent?.trim() ?? '';
      const kpiDelta = multiCard?.textContent?.trim() ?? '';
      const window5mSelected = view.querySelector('[data-part="slot-window-tabs"]')?.value === '5m';
      const rowTexts = [...view.querySelectorAll('[data-part="slot-card"]')].map((e) => e.textContent.trim());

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

    const expectedDialText = new Map([
      ['empty', '—'],
      ['stale', '—'],
      ['ok10', '10%'],
      ['warn82', '82%'],
      ['burst120', '120%'],
      ['blocked0', '100%'],
    ]);
    for (const s of res.dialStates) assert.equal(s.btnText, expectedDialText.get(s.name), `unexpected centered dial % on ${s.name}`);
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
    assert.equal(warn82.pctText, '82%');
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

    // Quota Slots tab 5m window, compact slot card peak badge & expanded drawer
    assert.match(res.kpiMax5m, /82%/);
    assert.match(res.kpiDelta, /Multi Slot/);
    assert.equal(res.window5mSelected, true);
    assert.ok(res.rowTexts.some((t) => t.includes('82%') && t.includes('40%') && t.includes('10%')));
    assert.ok(res.rowTexts.some((t) => /Stale/i.test(t)));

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
            ? modelsUi.evaluateQuotaRisk({ profiles: [{ bucket_key: 's:n', display_name: 'Unreported', provider: 'ext', updated_ms: NOW - MIN }] }, { nowMs: NOW })
            : modelsUi.evaluateQuotaRisk({ profiles: [{ bucket_key: 's:x', display_name: 'Shared Slot', provider: 'router', updated_ms: NOW - 30_000, meta: { poolKind: 'slot', metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: su * 100_000, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: su, pool: 100_000, tsMs: NOW - 30_000 }] } }] }, { nowMs: NOW });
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
          profiles: [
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
          quota_profiles: globalThis.__test.pSig({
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
          quota_snapshots: signal({ completeness: 'complete', items: [] }),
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
        const normalizedScope = view.scope;
        const normalizedNav = navLog.find((n) => n.replace === true)?.url ?? '';
        const cards = [...view.querySelectorAll('[data-part="slot-card"][data-compact]')];
        const metricRowsFirst = [...cards[0].querySelectorAll('[data-part="slot-metric-row"]')].map((r) => r.getAttribute('data-metric-key'));
        const transitions = [...view.querySelectorAll('[data-part="transition-item"]')];
        const unavailCard = cards.find((c) => c.getAttribute('data-bucket-key') === 'slot:shared-3');
        const unavailShares = [...unavailCard.querySelectorAll('[data-part="slot-compact-pct"]')].map((el) => el.textContent.trim());
        const unavailBadges = [...unavailCard.querySelectorAll('imp-badge')].map((el) => el.textContent.trim());
        const hasLegacyPolicyTable = Boolean(view.querySelector('[data-part="policy-table"]'));

        // Switch window to 24h via compact slot window tabs.
        view.querySelector('[data-part="slot-window-tabs"]').dispatchEvent(
          new CustomEvent('imp-change', { detail: { value: '24h' }, bubbles: true }),
        );
        await new Promise((r) => setTimeout(r, 30));
        const windowAfterSwitch = view.window;

        // Verify zero overlapping Canvas x-axis tick labels inside the narrow drawer <imp-plot>.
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

        // Verify transition buttons retain native button role inside role="listitem" wrapper.
        const transitionAriaOk = transitions.every(
          (btn) => btn.tagName === 'BUTTON' && !btn.hasAttribute('role') && btn.parentElement?.getAttribute('role') === 'listitem',
        );

        // Open slot detail drawer -> verifies metrics, policy bounds, non-overlapping drawer plot ticks, agents link, set-default & sanitized source link.
        const firstCardNow = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-2"]');
        firstCardNow.querySelector('[data-part="slot-title-btn"]').click();
        await new Promise((r) => setTimeout(r, 60));
        const drawerEl = view.querySelector('imp-models-quota-drawer');
        const drawerText = drawerEl.textContent;
        const drawerOpen = Boolean(view.querySelector('imp-drawer')?.open);
        const drawerPlotTicks = await measureXAxisTickOverlap(drawerEl.querySelector('imp-plot'));
        drawerEl.querySelector('[data-part="agents-link"]')?.click();
        await new Promise((r) => setTimeout(r, 20));
        drawerEl.querySelector('[data-part="set-default"]')?.click();
        await new Promise((r) => setTimeout(r, 30));

        // Open unavailable-user-source slot drawer -> verifies 5m drawer never fabricates '0%'.
        view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-3"] [data-part="slot-title-btn"]').click();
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
          normalizedScope,
          normalizedNav,
          cardCount: cards.length,
          firstSlot: cards[0].getAttribute('data-bucket-key'),
          metricRowsFirst,
          hasLegacyPolicyTable,
          windowAfterSwitch,
          transitionCount: transitions.length,
          unavailShares,
          unavailBadges,
          selectedModels,
          agentNav: navLog.find((n) => n.view === 'agents') ?? null,
          drawerOpen,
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
      assert.equal(res['normalizedScope'], 'shared-slot');
      assert.equal(res['normalizedNav'], '?view=quota&tab=slots');
      assert.equal(res['cardCount'], 3);
      assert.equal(res['firstSlot'], 'slot:shared-2'); // highest utilization/warn sorts first
      assert.deepEqual(res['metricRowsFirst'], ['qps', 'input_tps', 'uncached_input_tps', 'output_tps', 'total_tps']);
      assert.equal(res['hasLegacyPolicyTable'], false);
      assert.equal(res['windowAfterSwitch'], '24h');
      assert.ok((res['transitionCount'] as number) >= 1);
      assert.deepEqual(res['unavailShares'], ['\u2014', '\u2014', '\u2014', '\u2014', '\u2014']);
      assert.ok((res['unavailBadges'] as string[]).some((b) => /Stale|Unavailable/i.test(b)));
      assert.ok((res['selectedModels'] as string[]).length >= 1);
      assert.ok(res['agentNav'] !== null);
      assert.equal(res['drawerOpen'], true);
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

      // Slot-only config (0 per-user pools, legacy scope='all'): stays shared-slot (no scope-tabs) AND shows slot panel.
      const slotOnly = (await cdp.eval(`
        const v = globalThis.__task6185View;
        v.scope = 'all';
        globalThis.__task6185Tables.quota_profiles.value = { completeness: 'complete', items: [] };
        await new Promise((r) => setTimeout(r, 40));
        return {
          tabVal: v.scope,
          hasScopeTabs: Boolean(v.querySelector('[data-part="scope-tabs"]')),
          slotPanelVisible: !v.querySelector('[data-part="slot-panel-wrap"]').hidden,
        };
      `)) as Record<string, unknown>;
      assert.equal(slotOnly['tabVal'], 'shared-slot');
      assert.equal(slotOnly['hasScopeTabs'], false);
      assert.equal(slotOnly['slotPanelVisible'], true);

      // Pure per-user OSS config: remove shared-slot models -> concise "No shared slots" empty state with Refresh CTA, zero non-slot rows.
      const ossClean = (await cdp.eval(`
        globalThis.__task6185Tables.quota_profiles.value = {
          completeness: 'complete',
          items: [{ bucket_key: 'alpha:std', display_name: 'Alpha Standard', provider: 'alpha', remaining_fraction: 0.72, updated_ms: Date.now() - 30_000 }],
        };
        globalThis.__task6185Tables.models.value = {
          completeness: 'complete',
          items: [{ id: 'alpha:std', display_name: 'Alpha Standard', provider: 'alpha', bucket_id: 'alpha:std' }],
        };
        await new Promise((r) => setTimeout(r, 40));
        const v = globalThis.__task6185View;
        const slotPanelHidden = v.querySelector('[data-part="slot-panel-wrap"]').hidden;
        const slotsEmptyTitle = v.querySelector('[data-part="tab-empty"]')?.title ?? '';
        const ctaLabel = v.querySelector('[data-part="tab-empty-label"]')?.textContent?.trim() ?? '';
        let refreshed = false;
        v.addEventListener('imp-quota-refresh', () => { refreshed = true; }, { once: true });
        v.querySelector('[data-part="tab-empty"] imp-button')?.click();
        await new Promise((r) => setTimeout(r, 30));
        const out = {
          hasScopeTabs: Boolean(v.querySelector('[data-part="scope-tabs"]')),
          slotPanelHidden,
          slotsEmptyTitle,
          ctaLabel,
          refreshed,
          afterCtaScope: v.scope,
          modelsVisible: Boolean(v.querySelector('[data-part="models-panel-wrap"], [data-part="ep-row"]')),
        };
        globalThis.__task6185Cleanup();
        return out;
      `)) as Record<string, unknown>;
      assert.equal(ossClean['hasScopeTabs'], false);
      assert.equal(ossClean['slotPanelHidden'], true);
      assert.equal(ossClean['slotsEmptyTitle'], 'No shared slots');
      assert.equal(ossClean['ctaLabel'], 'Refresh');
      assert.equal(ossClean['refreshed'], true);
      assert.equal(ossClean['afterCtaScope'], 'shared-slot');
      assert.equal(ossClean['modelsVisible'], false);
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
        const pctEl = btn.querySelector('[data-part="dial-pct"]');
        const tip = pill.querySelector('imp-tooltip');
        const rect = btn.getBoundingClientRect();
        return {
          tone: pill.dataset.tone ?? '',
          marker: pill.dataset.marker ?? 'none',
          markerHidden: Boolean(pill.querySelector('[data-part="marker"]')?.hidden),
          arcFill: arc.hasAttribute('hidden') ? 0 : Math.round(Number((arc.getAttribute('stroke-dasharray') ?? '0 100').split(' ')[0])),
          pctText: pctEl ? pctEl.textContent.trim() : '',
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
          profiles: [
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
            profiles: [bucket],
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
        quota_profiles: globalThis.__test.pSig({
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
    assert.equal(res.ossDefault.pctText, '85%');
    assert.equal(res.ossDefault.width, 34);
    assert.equal(res.ossDefault.height, 34);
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

    // (4) Clicking the dial opens directly on Shared slots (task-6313) WITHOUT auto-opening the slide-over drawer (task-6268)
    assert.equal(res.drilldown.focusedBucketKey, null);
    assert.equal(res.drilldown.selectedTab, 'shared-slot');
    assert.equal(res.drilldown.selectedWindow, '5m');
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
          quota_profiles: globalThis.__test.pSig({ completeness: 'complete', items: [...slots, perUser] }),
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

      // (1) Verify quota.set_scope (including legacy 'models') closes the slide-over and clears &focus=!
      const tabResults = await cdp.eval<Array<{ tab: string; drawerOpen: boolean; lastUrl: string }>>(`
        const { host, navLog } = globalThis.__ctx6268;
        const view = host.querySelector('imp-models-quota-view');
        const drawer = view.querySelector('imp-models-quota-drawer');
        const setScope = view.drivable().commands.find((c) => c.id === 'quota.set_scope');
        const out = [];
        for (const tabVal of ['models', 'shared-slot']) {
          setScope.run({ scope: tabVal });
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
        const rows = view.querySelectorAll('[data-part="slot-card"], [data-part="slot-history"]');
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
        const btn = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:slot-1"] [data-part="slot-title-btn"]') || view.querySelector('[data-part="slot-title-btn"]');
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
        for (let i = 0; i < 40; i++) {
          const impD = view.querySelector('imp-models-quota-drawer imp-drawer');
          if (!impD || impD.hidden) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        await new Promise((r) => setTimeout(r, 80));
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

  it('task-6313 E2E: centered-% dial (no needle/hub, all 6 states) & compact 4-slot shared panel above fold on 390x844 mobile + 1440x900 desktop', async () => {
    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    try {
      await cdp.eval<void>(`
        const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
        const NOW = Date.now();
        const MIN = 60_000;
        const sharedSlots = [
          {
            bucket_key: 'slot:shared-slot-1',
            bucket_id: 'shared-slot-1',
            display_name: 'shared-slot-1 (pool-alpha-1)',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 30_000,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0, level: 7.86, unit: 'req/s', shareLimit: 0.25, shareUsage: 0, pool: 31.42, tsMs: NOW - MIN },
                { id: 'input_tps', label: 'Input tok/s', usage: 0, level: 1_926_159, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0, pool: 7_704_637, tsMs: NOW - MIN },
                { id: 'uncached_input_tps', label: 'Uncached tok/s', usage: null, level: 172_734, unit: 'tok/s', shareLimit: 0.25, shareUsage: null, pool: 690_936, tsMs: NOW - MIN },
                { id: 'output_tps', label: 'Output tok/s', usage: 0, level: 20_328, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0, pool: 81_313, tsMs: NOW - MIN },
              ],
              guardrail: { slotId: 'shared-slot-1', endpointOverloaded: false, updatedMs: NOW - 30_000, dims: {} },
            },
          },
          {
            bucket_key: 'slot:shared-slot-2',
            bucket_id: 'shared-slot-2',
            display_name: 'shared-slot-2 (pool-alpha-2)',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 30_000,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0, level: 1.0, unit: 'req/s', shareLimit: 0.25, shareUsage: 0, pool: 1.5, minFloor: 1.0, tsMs: NOW - MIN },
                { id: 'input_tps', label: 'Input tok/s', usage: 0, level: 25_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0, pool: 0, minFloor: 25_000, tsMs: NOW - MIN },
                { id: 'output_tps', label: 'Output tok/s', usage: 0, level: 500, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0, pool: 0, minFloor: 500, tsMs: NOW - MIN },
              ],
              guardrail: { slotId: 'shared-slot-2', endpointOverloaded: true, updatedMs: NOW - 30_000, dims: {} },
            },
          },
          {
            bucket_key: 'slot:shared-slot-3',
            bucket_id: 'shared-slot-3',
            display_name: 'shared-slot-3 (pool-alpha-3)',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 30_000,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0.51, level: 4.42, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.029, pool: 17.67, tsMs: NOW - MIN },
                { id: 'input_tps', label: 'Input tok/s', usage: 205_038, level: 1_282_173, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.04, pool: 5_128_693, tsMs: NOW - MIN },
                { id: 'uncached_input_tps', label: 'Uncached tok/s', usage: 5_426, level: 52_307, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.026, pool: 209_229, tsMs: NOW - MIN },
                { id: 'output_tps', label: 'Output tok/s', usage: 803, level: 8_890, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.023, pool: 35_559, tsMs: NOW - MIN },
              ],
              guardrail: { slotId: 'shared-slot-3', endpointOverloaded: false, updatedMs: NOW - 30_000, dims: {} },
            },
          },
          {
            bucket_key: 'slot:shared-slot-4',
            bucket_id: 'shared-slot-4',
            display_name: 'shared-slot-4 (pool-alpha-4)',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - 30_000,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0, level: 4.85, unit: 'req/s', shareLimit: 0.25, shareUsage: 0, pool: 19.4, tsMs: NOW - MIN },
                { id: 'input_tps', label: 'Input tok/s', usage: 0, level: 1_512_895, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0, pool: 6_051_580, tsMs: NOW - MIN },
                { id: 'uncached_input_tps', label: 'Uncached tok/s', usage: null, level: 82_358, unit: 'tok/s', shareLimit: 0.25, shareUsage: null, pool: 329_433, tsMs: NOW - MIN },
                { id: 'output_tps', label: 'Output tok/s', usage: 0, level: 21_133, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0, pool: 84_531, tsMs: NOW - MIN },
              ],
              guardrail: { slotId: 'shared-slot-4', endpointOverloaded: false, updatedMs: NOW - 30_000, dims: {} },
            },
          },
        ];

        const host = document.createElement('div');
        host.id = 'task6313-host';
        host.style.cssText = 'position:fixed;inset:0;display:flex;flex-direction:column;background:var(--imp-bg);color:var(--imp-fg);z-index:9999;';
        const strip = document.createElement('div');
        strip.style.cssText = 'display:flex;align-items:center;justify-content:space-around;gap:8px;padding:10px 12px;border-bottom:1px solid var(--imp-border-subtle);background:var(--imp-surface);flex:0 0 auto;';
        const dialSamples = [
          ['Empty', {}],
          ['0%', { profiles: [{ bucket_key: 's:0', display_name: '0%', provider: 'r', updated_ms: NOW - MIN, meta: { poolKind: 'slot', metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: 0, level: 1000, unit: 'tok/s', pool: 4000, shareLimit: 0.25, shareUsage: 0, tsMs: NOW - MIN }] } }] }],
          ['7%', { profiles: [{ bucket_key: 's:7', display_name: '7%', provider: 'r', updated_ms: NOW - MIN, meta: { poolKind: 'slot', metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: 70, level: 1000, unit: 'tok/s', pool: 4000, shareLimit: 0.25, shareUsage: 0.0175, tsMs: NOW - MIN }] } }] }],
          ['16%', { profiles: sharedSlots }],
          ['64%', { profiles: [{ bucket_key: 's:64', display_name: '64%', provider: 'r', updated_ms: NOW - MIN, meta: { poolKind: 'slot', metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: 640, level: 1000, unit: 'tok/s', pool: 4000, shareLimit: 0.25, shareUsage: 0.16, tsMs: NOW - MIN }] } }] }],
          ['99%', { profiles: [{ bucket_key: 's:99', display_name: '99%', provider: 'r', updated_ms: NOW - MIN, meta: { poolKind: 'slot', metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: 990, level: 1000, unit: 'tok/s', pool: 4000, shareLimit: 0.25, shareUsage: 0.2475, tsMs: NOW - MIN }] } }] }],
          ['120%', { profiles: [{ bucket_key: 's:120', display_name: '120%', provider: 'r', updated_ms: NOW - MIN, meta: { poolKind: 'slot', metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: 1200, level: 1000, unit: 'tok/s', pool: 4000, shareLimit: 0.25, shareUsage: 0.30, tsMs: NOW - MIN }] } }] }],
          ['Blk', { profiles: [{ bucket_key: 's:blk', display_name: 'Blk', provider: 'r', updated_ms: NOW - MIN, meta: { poolKind: 'slot', circuitOpenUntilMs: NOW + 8 * MIN, metrics5m: [{ id: 'input_tps', label: 'Input tok/s', usage: 500, level: 1000, unit: 'tok/s', pool: 4000, shareLimit: 0.25, shareUsage: 0.125, tsMs: NOW - MIN }] } }] }],
        ];
        for (const [label, data] of dialSamples) {
          const cell = document.createElement('div');
          cell.style.cssText = 'display:flex;flex-direction:column;align-items:center;gap:2px;font-size:10px;color:var(--imp-fg-muted);';
          const pill = document.createElement('imp-models-quota-pill');
          const cap = document.createElement('span');
          cap.textContent = label;
          cell.append(pill, cap);
          strip.append(cell);
          pill.setData(data, NOW);
        }

        const viewWrap = document.createElement('div');
        viewWrap.style.cssText = 'flex:1 1 auto;min-height:0;overflow:auto;';
        const ac = new AbortController();
        const mkLiveWin = (uReq, pReq, uIn, pIn, uOut, pOut, uCached, pCached, hrs = 24) => ({
          user_observed_hours: hrs,
          pool_observed_hours: hrs,
          total_hours: hrs,
          user: {
            requests: uReq, errors_429: 0,
            tokens_in: uIn, tokens_cached: uCached, tokens_out: uOut,
            tokens_thought: 0, total_tokens: uIn + uOut,
          },
          fair_share: {
            requests: pReq * 0.25, tokens_in: pIn * 0.25, tokens_out: pOut * 0.25, total_tokens: (pIn + pOut) * 0.25,
          },
          pool: {
            requests: pReq, tokens_in: pIn, tokens_out: pOut, total_tokens: pIn + pOut,
            cache_hit_pct: pIn > 0 ? Math.round((pCached / pIn) * 10000) / 100 : 0,
          },
        });
        const mkSharedModel = (slotId, label, uQps, pQps, uIn, pIn, uOut, pOut, uUnc, pUnc, overloaded) => {
          const hrs = 24;
          const sec = hrs * 3600;
          const uCached = uUnc === null ? 0 : Math.max(0, uIn - uUnc);
          const pCached = pUnc === null ? 0 : Math.max(0, pIn - pUnc);
          const w = mkLiveWin(Math.round(uQps * sec), Math.round(pQps * sec), Math.round(uIn * sec), Math.round(pIn * sec), Math.round(uOut * sec), Math.round(pOut * sec), Math.round(uCached * sec), Math.round(pCached * sec), hrs);
          return {
            id: slotId,
            display_name: label,
            provider: 'router',
            meta: {
              poolKind: 'slot',
              slot_id: slotId,
              slot_telemetry: {
                slot_id: slotId,
                label,
                fair_share_fraction: 0.25,
                status: 'available',
                updated_ms: NOW - 30_000,
                windows: { w1h: w, w6h: w, w24h: w, w7d: w },
              },
              guardrail_bounds: {
                status: 'available',
                window_seconds: 300,
                updated_ms: NOW - 30_000,
                endpoint_overloaded: overloaded,
                bounds: {
                  window_seconds: 300,
                  max_qps: 1.0,
                  max_qps_share: 0.25,
                  max_input_tps: 25_000,
                  max_input_tps_share: 0.25,
                  max_output_tps: 500,
                  max_output_tps_share: 0.25,
                },
              },
            },
          };
        };
        const sharedModels = [
          mkSharedModel('shared-slot-1', 'shared-slot-1 (pool-alpha-1)', 0, 31.42, 0, 7_704_637, 0, 81_313, null, 690_936, false),
          mkSharedModel('shared-slot-2', 'shared-slot-2 (pool-alpha-2)', 0, 1.5, 0, 0, 0, 0, 0, 0, true),
          mkSharedModel('shared-slot-3', 'shared-slot-3 (pool-alpha-3)', 0.59, 17.6, 216_243, 5_296_021, 604, 38_223, 5_426, 209_229, false),
          mkSharedModel('shared-slot-4', 'shared-slot-4 (pool-alpha-4)', 0, 19.4, 0, 6_051_580, 0, 84_531, null, 329_433, false),
        ];

        // Include a per-user bucket alongside the 4 shared slots to verify multi-scope default lands on Slots!
        const perUserBucket = {
          bucket_key: 'alpha:std',
          display_name: 'Alpha Standard',
          provider: 'alpha',
          remaining_fraction: 0.78,
          updated_ms: NOW - MIN,
        };
        const hiddenBuckets = [
          {
            bucket_key: 'alpha:hidden-user',
            display_name: 'Alpha Hidden',
            provider: 'alpha',
            remaining_fraction: 0.5,
            updated_ms: NOW - MIN,
            meta: { hidden: true },
          },
          {
            bucket_key: 'slot:hidden-slot-5',
            bucket_id: 'hidden-slot-5',
            display_name: 'hidden-slot-5',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: NOW - MIN,
            meta: { poolKind: 'slot', regime: 'shared_guardrail', hidden: true },
          },
        ];
        const tables = {
          quota_profiles: globalThis.__test.pSig({ completeness: 'complete', items: [perUserBucket, ...sharedSlots, ...hiddenBuckets] }),
          models: signal({ completeness: 'complete', items: sharedModels }),
          quota_snapshots: signal({ completeness: 'complete', items: [] }),
          usage: signal({ completeness: 'complete', items: [] }),
          agents: signal({ completeness: 'complete', items: [] }),
          slot_rollups: signal({ completeness: 'complete', items: [] }),
        };
        const configRow = signal({ default: '' });
        const locals = new Map();
        const state = {
          sync: signal({ storeId: 'main', phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
          queryTable: (spec) => tables[spec.table] ?? signal({ completeness: 'complete', items: [] }),
          row: (table, pk) => (table === 'config' && pk === 'models' ? configRow : signal(undefined)),
          mutate: async () => ({}),
          local: (_scope, key, fb) => {
            if (!locals.has(key)) locals.set(key, signal(fb));
            return locals.get(key);
          },
        };
        for (const t of document.querySelectorAll('imp-toast, .imp-toast, [role="status"]')) t.remove();
        const theme = signal({ id: 'default', scheme: 'light', contrast: 'normal', motion: 'full', density: 'comfortable', direction: 'ltr' });
        const navLog = [];
        const registry = createWidgetRegistry({ state, theme, dispatcher: createDispatcher(), allowFirstParty: true });
        modelsUi.registerModelsWidgets(registry, { now: () => NOW, tickMs: 0, onNavigate: (ev) => navLog.push(ev) });
        host.append(strip, viewWrap);
        document.body.append(host);
        // Simulate clicking the Quota dial -> bare ?view=quota (no explicit tab= param).
        let dialClickUrl = '';
        const livePill = strip.querySelectorAll('imp-models-quota-pill')[3];
        livePill.addEventListener('imp-quota-navigate', (e) => { dialClickUrl = e.detail.url; });
        livePill.triggerElement.click();
        const dialParams = Object.fromEntries(new URLSearchParams(dialClickUrl.startsWith('?') ? dialClickUrl.slice(1) : dialClickUrl).entries());
        await registry.mount({
          kind: 'models.quota',
          paneId: 'pane-task-6313',
          root: viewWrap,
          params: dialParams,
          signal: ac.signal,
        });
        await new Promise((r) => requestAnimationFrame(r));
        const view = viewWrap.querySelector('imp-models-quota-view');
        const initialDefaultScope = view.scope;
        const initialTabValue = view.querySelector('[data-part="scope-tabs"]') ? 'present' : 'none';
        // Legacy ?tab=all / ?tab=guardrails / ?scope=per-user / ?tab=models all normalize to shared-slot.
        const checkExplicit = async (params) => {
          const tmp = document.createElement('div');
          const tmpAc = new AbortController();
          document.body.append(tmp);
          await registry.mount({ kind: 'models.quota', paneId: 'pane-6313-' + JSON.stringify(params), root: tmp, params, signal: tmpAc.signal });
          await new Promise((r) => requestAnimationFrame(r));
          const sc = tmp.querySelector('imp-models-quota-view')?.scope ?? '';
          tmpAc.abort();
          tmp.remove();
          return sc;
        };
        const explicitAll = await checkExplicit({ view: 'quota', tab: 'all' });
        const explicitGuardrails = await checkExplicit({ view: 'quota', tab: 'guardrails' });
        const explicitPerUser = await checkExplicit({ view: 'quota', scope: 'per-user' });
        navLog.length = 0;
        const explicitModels = await checkExplicit({ view: 'quota', tab: 'models' });
        const switchToAllUrl = navLog.at(-1)?.url ?? '';
        globalThis.__ctx6313 = { host, strip, view, ac, navLog, dialClickUrl, initialDefaultScope, initialTabValue, explicitAll, explicitGuardrails, explicitPerUser, explicitModels, switchToAllUrl };
        await new Promise((r) => setTimeout(r, 80));
      `);

      const saveShot = async (name: string) => {
        if (!shotDir) return;
        const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
        writeFileSync(join(shotDir, name), Buffer.from(s.data, 'base64'));
      };

      const applyTheme = async (theme: string, scheme: 'light' | 'dark') => {
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
        await cdp.eval(`
          const { setTheme, setUserPrefs } = globalThis.__test;
          setTheme('${theme}');
          setUserPrefs({ scheme: '${scheme}', contrast: 'normal' });
          document.documentElement.setAttribute('data-theme', '${theme}');
          document.documentElement.setAttribute('data-scheme', '${scheme}');
          document.documentElement.style.colorScheme = '${scheme}';
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        await new Promise((r) => setTimeout(r, 60));
      };

      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 2, mobile: true });
      await applyTheme('default', 'light');
      const mob = await cdp.eval<{
        dialTexts: string[];
        dialFits: Array<{ text: string; pctW: number; innerW: number; fits: boolean }>;
        hasNeedleOrHub: boolean;
        compactCards: number;
        cardsBottom: number;
        colHeaders: string[];
        slot3RowTexts: string[];
        horizOverflow: number;
        drawerOpened: boolean;
      }>(`
        const { strip, view } = globalThis.__ctx6313;
        const cards = [...view.querySelectorAll('[data-part="slot-card"][data-compact]')];
        const s3 = cards.find((c) => c.dataset.bucketKey === 'slot:shared-slot-3');
        const dialFits = [...strip.querySelectorAll('imp-models-quota-pill')].map((p) => {
          const pct = p.querySelector('[data-part="dial-pct"]');
          const svg = p.querySelector('[data-part="dial"]');
          const pr = pct.getBoundingClientRect();
          const sr = svg.getBoundingClientRect();
          // 32px viewBox, r=14, stroke=2.1 -> inner clear diameter ~ 25.9px (with >= 0.5px margin)
          const innerW = sr.width * (25.8 / 32);
          return { text: pct.textContent.trim(), pctW: Math.round(pr.width * 10) / 10, innerW: Math.round(innerW * 10) / 10, fits: pr.width <= innerW };
        });
        return {
          dialTexts: dialFits.map((d) => d.text),
          dialFits,
          hasNeedleOrHub: Boolean(strip.querySelector('[data-part="dial-needle"], [data-part="dial-hub"], [data-part="dial-empty"]')),
          compactCards: cards.length,
          cardsBottom: cards.length ? Math.max(...cards.map((c) => Math.round(c.getBoundingClientRect().bottom))) : 0,
          colHeaders: [...view.querySelectorAll('[data-part="slot-compact-th"]')].slice(0, 5).map((el) => el.textContent.trim()),
          slot3RowTexts: s3 ? [...s3.querySelectorAll('[data-part="slot-metric-row"]')].map((r) => [...r.children].slice(0, 5).map((c) => c.textContent.trim()).join('|')) : [],
          horizOverflow: view.scrollWidth - view.clientWidth,
          drawerOpened: false,
        };
      `);
      await saveShot('task6313_mobile_390_light.png');

      // 443x862 (owner phone viewport): default light + Terminal dark
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await applyTheme('default', 'light');
      const mob443Overflow = await cdp.eval<number>(`return globalThis.__ctx6313.view.scrollWidth - globalThis.__ctx6313.view.clientWidth;`);
      assert.ok(mob443Overflow <= 1, `443x862 light horizOverflow=${mob443Overflow}`);
      // task-20 + task-6418: window tabs sit above compact slot cards; no Guardrails button, Rules tab, or hidden-pools disclosure.
      const slotsLayout443 = await cdp.eval<{
        winTabsCount: number;
        winSelectHidden: boolean;
        winAriaLabel: string | null;
        winLabels: string[];
        winAboveGrid: boolean;
        winClipped: boolean;
        hasGuardrailsBtn: boolean;
        hasCompactFoot: boolean;
        hasHiddenFooter: boolean;
        hasHiddenSlotCard: boolean;
        slotsCardsAfterRoundTrip: number;
        url1h: string;
        selected1h: boolean;
        url6h: string;
        selected6h: boolean;
        url24h: string;
        selected24h: boolean;
        url5m: string;
        selected5m: boolean;
        hasRulesTab: boolean;
        hasGuardrailPolicy: boolean;
      }>(`
        const { view, navLog } = globalThis.__ctx6313;
        const winTabsAll = [...view.querySelectorAll('[data-part="slot-window-tabs"]')];
        const winTabs = winTabsAll[0];
        const grid = view.querySelector('[data-part="slot-grid"][data-compact]');
        const vr = view.getBoundingClientRect();
        const wr = winTabs.getBoundingClientRect();
        const gr = grid.getBoundingClientRect();
        const winLabels = [...winTabs.querySelectorAll('[role="tab"]')].map((t) => t.textContent.trim());
        const base = {
          winTabsCount: winTabsAll.length,
          winSelectHidden: !view.querySelector('[data-part="window-select"]'),
          winAriaLabel: winTabs.getAttribute('aria-label'),
          winLabels,
          winAboveGrid: wr.bottom <= gr.top + 1,
          winClipped: wr.left < vr.left - 1 || wr.right > vr.right + 1,
          hasGuardrailsBtn: Boolean(view.querySelector('[data-part="open-guardrails-btn"]')),
          hasCompactFoot: Boolean(view.querySelector('[data-part="slot-compact-foot"]')),
          hasHiddenFooter: Boolean(view.querySelector('[data-part="hidden-footer"]')),
        };
        const clickWin = async (label) => {
          const btn = [...view.querySelectorAll('[data-part="slot-window-tabs"] [role="tab"]')].find((t) => t.textContent.trim() === label);
          btn.click();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const after = [...view.querySelectorAll('[data-part="slot-window-tabs"] [role="tab"]')].find((t) => t.textContent.trim() === label);
          return { url: navLog.at(-1)?.url ?? '', selected: after?.getAttribute('aria-selected') === 'true' };
        };
        const r1h = await clickWin('1h');
        const r6h = await clickWin('6h');
        const r24h = await clickWin('24h');
        const r5m = await clickWin('5m');
        // Scope switcher (Models/Rules) is removed; hidden slot pools stay excluded after legacy route normalization.
        const hasRulesTab = Boolean(view.querySelector('[data-part="scope-tabs"]'));
        view.applyRoute({ scope: 'models' });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        return {
          ...base,
          hasHiddenSlotCard: Boolean(view.querySelector('[data-bucket-key="slot:hidden-slot-5"]')),
          slotsCardsAfterRoundTrip: view.querySelectorAll('[data-part="slot-card"][data-compact]').length,
          url1h: r1h.url,
          selected1h: r1h.selected,
          url6h: r6h.url,
          selected6h: r6h.selected,
          url24h: r24h.url,
          selected24h: r24h.selected,
          url5m: r5m.url,
          selected5m: r5m.selected,
          hasRulesTab,
          hasGuardrailPolicy: Boolean(view.querySelector('[data-part="guardrail-policy"]')),
        };
      `);
      assert.equal(slotsLayout443.winTabsCount, 1);
      assert.equal(slotsLayout443.winSelectHidden, true);
      assert.equal(slotsLayout443.winAriaLabel, 'Slot telemetry window');
      assert.deepEqual(slotsLayout443.winLabels, ['5m', '1h', '6h', '24h', '7d']);
      assert.equal(slotsLayout443.winAboveGrid, true, 'slot-window-tabs must render above slot-grid');
      assert.equal(slotsLayout443.winClipped, false, 'slot-window-tabs must not clip at 443x862');
      assert.equal(slotsLayout443.hasGuardrailsBtn, false, 'Guardrails button must be removed from Slots');
      assert.equal(slotsLayout443.hasCompactFoot, false, 'slot-compact-foot must be removed from Slots');
      assert.equal(slotsLayout443.hasHiddenFooter, false, 'hidden-footer must be removed');
      assert.equal(slotsLayout443.hasHiddenSlotCard, false, 'hidden slot pools must stay excluded on Slots');
      assert.equal(slotsLayout443.slotsCardsAfterRoundTrip, 4);
      assert.equal(slotsLayout443.url1h, '?view=quota&tab=slots&window=1h');
      assert.equal(slotsLayout443.selected1h, true);
      assert.equal(slotsLayout443.url6h, '?view=quota&tab=slots&window=6h');
      assert.equal(slotsLayout443.selected6h, true);
      assert.equal(slotsLayout443.url24h, '?view=quota&tab=slots&window=24h');
      assert.equal(slotsLayout443.selected24h, true);
      assert.equal(slotsLayout443.url5m, '?view=quota&tab=slots');
      assert.equal(slotsLayout443.selected5m, true);
      assert.equal(slotsLayout443.hasRulesTab, false, 'Rules tab must be removed');
      assert.equal(slotsLayout443.hasGuardrailPolicy, false);
      await saveShot('task6313_443x862_default_light.png');

      await applyTheme('terminal', 'dark');
      const mob443Dark = await cdp.eval<{ overflow: number; bg: string; dialFits: Array<{ text: string; pctW: number; innerW: number; fits: boolean }> }>(`
        const { strip, view } = globalThis.__ctx6313;
        const dialFits = [...strip.querySelectorAll('imp-models-quota-pill')].map((p) => {
          const pr = p.querySelector('[data-part="dial-pct"]').getBoundingClientRect();
          const sr = p.querySelector('[data-part="dial"]').getBoundingClientRect();
          const innerW = sr.width * (25.8 / 32);
          return { text: p.querySelector('[data-part="dial-pct"]').textContent.trim(), pctW: Math.round(pr.width * 10) / 10, innerW: Math.round(innerW * 10) / 10, fits: pr.width <= innerW };
        });
        return { overflow: view.scrollWidth - view.clientWidth, bg: getComputedStyle(globalThis.__ctx6313.host).backgroundColor, dialFits };
      `);
      assert.ok(mob443Dark.overflow <= 1, `443x862 terminal dark horizOverflow=${mob443Dark.overflow}`);
      for (const df of mob443Dark.dialFits) assert.ok(df.fits, `terminal dark dial text clipped: ${JSON.stringify(df)}`);
      await saveShot('task6313_443x862_terminal_dark.png');

      // 851x488 (landscape/fold viewport) overflow check
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 851, height: 488, deviceScaleFactor: 2, mobile: true });
      await new Promise((r) => setTimeout(r, 60));
      const foldOverflow = await cdp.eval<number>(`return globalThis.__ctx6313.view.scrollWidth - globalThis.__ctx6313.view.clientWidth;`);
      assert.ok(foldOverflow <= 1, `851x488 horizOverflow=${foldOverflow}`);

      // Verify tapping a compact slot header opens the full detail drawer.
      const drawerOpened = await cdp.eval<boolean>(`
        const { view } = globalThis.__ctx6313;
        view.querySelector('[data-part="slot-title-btn"]')?.click();
        await new Promise((r) => setTimeout(r, 80));
        const d = view.querySelector('imp-models-quota-drawer');
        const open = Boolean(d && d.open);
        d?.close();
        await new Promise((r) => setTimeout(r, 40));
        return open;
      `);
      mob.drawerOpened = drawerOpened;

      const routeCheck = await cdp.eval<{
        dialClickUrl: string;
        initialDefaultScope: string;
        initialTabValue: string;
        explicitAll: string;
        explicitGuardrails: string;
        explicitPerUser: string;
        explicitModels: string;
        switchToAllUrl: string;
      }>(`
        const { dialClickUrl, initialDefaultScope, initialTabValue, explicitAll, explicitGuardrails, explicitPerUser, explicitModels, switchToAllUrl } = globalThis.__ctx6313;
        return { dialClickUrl, initialDefaultScope, initialTabValue, explicitAll, explicitGuardrails, explicitPerUser, explicitModels, switchToAllUrl };
      `);
      assert.equal(routeCheck.dialClickUrl, '?view=quota');
      assert.equal(routeCheck.initialDefaultScope, 'shared-slot', 'bare ?view=quota must default to shared-slot when slots exist');
      assert.equal(routeCheck.initialTabValue, 'none');
      assert.equal(routeCheck.explicitAll, 'shared-slot');
      assert.equal(routeCheck.explicitGuardrails, 'shared-slot');
      assert.equal(routeCheck.explicitPerUser, 'shared-slot');
      assert.equal(routeCheck.explicitModels, 'shared-slot');
      assert.equal(routeCheck.switchToAllUrl, '?view=quota&tab=slots');

      assert.deepEqual(mob.dialTexts, ['—', '0%', '7%', '16%', '64%', '99%', '120%', '100%']);
      for (const df of mob.dialFits) assert.ok(df.fits, `default light dial text clipped: ${JSON.stringify(df)}`);
      assert.equal(mob.hasNeedleOrHub, false, 'dial-needle/hub/empty must be removed');
      assert.equal(mob.compactCards, 4);
      assert.deepEqual(mob.colHeaders, ['Metric', 'Total', 'Thr', 'Mine', 'My %']);
      assert.ok(mob.slot3RowTexts.some((t) => t.startsWith('Input|') && !t.endsWith('|—')), `expected live non-dash Input row on shared-slot-3, got ${JSON.stringify(mob.slot3RowTexts)}`);
      assert.ok(mob.horizOverflow <= 1, `mobile horizOverflow=${mob.horizOverflow}`);
      assert.ok(mob.drawerOpened, 'clicking compact slot header must open detail drawer');

      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 2, mobile: false });
      await applyTheme('terminal', 'dark');
      const desk = await cdp.eval<{ cardsBottom: number; horizOverflow: number; winAboveGrid: boolean }>(`
        const { view } = globalThis.__ctx6313;
        const cards = [...view.querySelectorAll('[data-part="slot-card"][data-compact]')];
        const wr = view.querySelector('[data-part="slot-window-tabs"]').getBoundingClientRect();
        const gr = view.querySelector('[data-part="slot-grid"][data-compact]').getBoundingClientRect();
        return {
          cardsBottom: cards.length ? Math.max(...cards.map((c) => Math.round(c.getBoundingClientRect().bottom))) : 0,
          horizOverflow: view.scrollWidth - view.clientWidth,
          winAboveGrid: wr.bottom <= gr.top + 1,
        };
      `);
      await saveShot('task6313_1440x900_terminal_dark.png');
      assert.ok(desk.cardsBottom <= 900, `all 4 slots must fit above fold on 1440x900 desktop (bottom=${desk.cardsBottom})`);
      assert.ok(desk.horizOverflow <= 1, `desktop horizOverflow=${desk.horizOverflow}`);
      assert.equal(desk.winAboveGrid, true, 'slot-window-tabs must render above slot-grid on desktop');

      await applyTheme('default', 'light');
      await saveShot('task6313_1440x900_default_light.png');

      await cdp.eval(`
        document.documentElement.style.colorScheme = '';
        globalThis.__ctx6313?.ac.abort();
        globalThis.__ctx6313?.host.remove();
        delete globalThis.__ctx6313;
      `);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-16: async hydration defaults bare ?view=quota to Slots without empty/All flicker, keeps plain shared_pool on All, and honors explicit models.quota.open + live updates', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    const res = await cdp.eval<{
      whileBucketsLoadingState: string;
      observedStates: string[];
      observedReadyScopes: string[];
      hydratedScope: string;
      hydratedCompact: boolean;
      titleBtnDisplay: string;
      titleBtnTextOverflow: string;
      titleBtnTextAlign: string;
      titleBtnTextLeftClipped: boolean;
      afterAllUpdateScope: string;
      afterAllInputValue: string;
      afterBackToBareScope: string;
      hydratedWindow: string;
      after6hUpdateWindow: string;
      after6hUpdateTab: string;
      afterInvalidWindow: string;
      after24hWindow: string;
      afterBackToBareWindow: string;
      openAllUrl: string;
      openBareUrl: string;
      explicitModelsScope: string;
      queryDeepLinkScope: string;
      plainSharedScope: string;
      plainSharedSwitchAllUrl: string;
    }>(`
      const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
      const NOW = Date.now();
      const MIN = 60_000;
      const perUser = {
        bucket_key: 'alpha:std',
        bucket_id: 'std',
        display_name: 'Alpha Standard',
        provider: 'alpha',
        remaining_fraction: 0.78,
        updated_ms: NOW - MIN,
      };
      const slotBucket = (usage) => ({
        bucket_key: 'slot:shared-1',
        bucket_id: 'shared-1',
        display_name: 'shared-1 (pool-1)',
        provider: 'router',
        sharing_scope: 'shared_pool',
        updated_ms: NOW - 20_000,
        meta: {
          poolKind: 'slot',
          regime: 'shared_guardrail',
          metrics5m: [{ id: 'qps', label: 'QPS', usage, level: 4, unit: 'req/s', shareLimit: 0.25, shareUsage: usage / 16, pool: 16, tsMs: NOW - 30_000 }],
          guardrail: { slotId: 'shared-1', endpointOverloaded: false, updatedMs: NOW - 20_000, dims: {} },
        },
      });
      const bucketsSig = globalThis.__test.pSig({ completeness: 'loading', items: [] });
      const modelsSig = signal({
        completeness: 'complete',
        items: [{ id: 'alpha:pro', display_name: 'Alpha Pro', provider: 'alpha', bucket_id: 'std', available: true, status: 'live' }],
      });
      const tables = {
        quota_profiles: bucketsSig,
        models: modelsSig,
        quota_snapshots: signal({ completeness: 'complete', items: [] }),
        usage: signal({ completeness: 'complete', items: [] }),
        agents: signal({ completeness: 'complete', items: [] }),
      };
      const locals = new Map();
      const state = {
        sync: signal({ storeId: 'main', phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
        queryTable: (spec) => tables[spec.table] ?? signal({ completeness: 'complete', items: [] }),
        row: () => signal(undefined),
        mutate: async () => ({}),
        local: (_s, k, fb) => {
          if (!locals.has(k)) locals.set(k, signal(fb));
          return locals.get(k);
        },
      };
      const theme = signal({ id: 'terminal', scheme: 'light', contrast: 'normal', motion: 'full', density: 1, direction: 'ltr' });
      const dispatcher = createDispatcher();
      const navLog = [];
      const registry = createWidgetRegistry({ state, theme, dispatcher, allowFirstParty: true });
      modelsUi.registerModelsWidgets(registry, { now: () => NOW, tickMs: 0, onNavigate: (ev) => navLog.push(ev) });

      const host = document.createElement('div');
      document.body.append(host);
      const ac = new AbortController();
      const mw = await registry.mount({ kind: 'models.quota', paneId: 'pane-task-16', root: host, params: { view: 'quota', channel: 'imp::flywheel', thread: '' }, signal: ac.signal });
      await new Promise((r) => requestAnimationFrame(r));
      const view = host.querySelector('imp-models-quota-view');
      const content = view.querySelector('[data-part="content"]');
      const whileBucketsLoadingState = view.dataset.state || '';
      const observedStates = [];
      const observedReadyScopes = [];
      const record = () => {
        const st = view.dataset.state || '';
        observedStates.push(st);
        if (!content.hidden) observedReadyScopes.push(view.scope);
      };
      const mo = new MutationObserver(record);
      mo.observe(view, { attributes: true, attributeFilter: ['data-state', 'scope', 'data-compact-slots'] });
      mo.observe(content, { attributes: true, attributeFilter: ['hidden'] });

      bucketsSig.value = { completeness: 'complete', items: [perUser, slotBucket(0.4)] };
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      mo.disconnect();
      const hydratedScope = view.scope;
      const hydratedCompact = view.hasAttribute('data-compact-slots');
      // Narrow 375px header: slot-title-btn must override base.css inline-flex centering so long
      // titles truncate with a trailing ellipsis instead of clipping the leading characters.
      host.style.width = '375px';
      const titleBtn = view.querySelector('[data-part="slot-compact-head"] [data-part="slot-title-btn"]');
      const origTitle = titleBtn.textContent;
      titleBtn.textContent = 'shared-slot-3-very-long-endpoint-name (pool-alpha-3)';
      await new Promise((r) => requestAnimationFrame(r));
      const titleCs = getComputedStyle(titleBtn);
      const titleRange = document.createRange();
      titleRange.selectNodeContents(titleBtn);
      const titleBtnDisplay = titleCs.display;
      const titleBtnTextOverflow = titleCs.textOverflow;
      const titleBtnTextAlign = titleCs.textAlign;
      const titleBtnTextLeftClipped = titleRange.getBoundingClientRect().left < titleBtn.getBoundingClientRect().left - 0.5;
      titleBtn.textContent = origTitle;
      host.style.width = '';

      const hydratedWindow = view.window;

      // Explicit switch to 6h survives live quota_profiles updates; invalid ?window= resets to 5m.
      mw.setParams({ view: 'quota', window: '6h' });
      await new Promise((r) => requestAnimationFrame(r));
      bucketsSig.value = { completeness: 'complete', items: [perUser, slotBucket(1.1)] };
      await new Promise((r) => requestAnimationFrame(r));
      const after6hUpdateWindow = view.window + ':' + view.snapshot.windowId;
      const after6hUpdateTab = view.querySelector('[data-part="slot-window-tabs"]')?.value ?? '';
      mw.setParams({ view: 'quota', window: 'bogus' });
      await new Promise((r) => requestAnimationFrame(r));
      const afterInvalidWindow = view.window + ':' + (view.querySelector('[data-part="slot-window-tabs"]')?.value ?? '');

      // Explicit switch to Models + filter input + 24h window survives subsequent live quota_profiles updates.
      mw.setParams({ view: 'quota', tab: 'models', window: '24h' });
      await new Promise((r) => requestAnimationFrame(r));
      const inp = view.querySelector('[data-part="filter-input"] input, imp-input input');
      inp.value = 'Alpha';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      bucketsSig.value = { completeness: 'complete', items: [perUser, slotBucket(1.2)] };
      await new Promise((r) => requestAnimationFrame(r));
      const afterAllUpdateScope = view.scope;
      const afterAllInputValue = inp.value;
      const after24hWindow = view.window + ':' + view.snapshot.windowId;

      // Returning to bare ?view=quota (e.g. dial tap or browser Back) returns to shared-slot and default 5m.
      mw.setParams({ view: 'quota', channel: 'imp::flywheel', thread: '' });
      await new Promise((r) => requestAnimationFrame(r));
      const afterBackToBareScope = view.scope;
      const afterBackToBareWindow = view.window + ':' + (view.querySelector('[data-part="slot-window-tabs"]')?.value ?? '');

      // Legacy models.quota.open({ scope: 'models' }) normalizes to tab=slots while {} stays bare ?view=quota.
      const caller = { source: 'omnibox', target: view };
      const openAllRes = await dispatcher.dispatch('models.quota.open', { scope: 'models' }, caller);
      if (!openAllRes.ok) throw new Error('models.quota.open(models) failed: ' + JSON.stringify(openAllRes));
      const openAllUrl = navLog.at(-1)?.url ?? '';
      const openBareRes = await dispatcher.dispatch('models.quota.open', {}, caller);
      if (!openBareRes.ok) throw new Error('models.quota.open({}) failed: ' + JSON.stringify(openBareRes));
      const openBareUrl = navLog.at(-1)?.url ?? '';

      mw.setParams({ view: 'quota', tab: 'models' });
      await new Promise((r) => requestAnimationFrame(r));
      const explicitModelsScope = view.scope;

      mw.setParams({ view: 'quota', q: 'alpha:pro' });
      await new Promise((r) => requestAnimationFrame(r));
      const queryDeepLinkScope = view.scope;

      // Plain model-kind shared_pool (no slot/guardrail) is excluded from Quota and shows "No shared slots".
      bucketsSig.value = {
        completeness: 'complete',
        items: [
          perUser,
          { bucket_key: 'beta:shared', bucket_id: 'shared', display_name: 'Beta Shared Pool', provider: 'beta', sharing_scope: 'shared_pool', remaining_fraction: 0.62, updated_ms: NOW - MIN, meta: { regime: 'shared_pool' } },
        ],
      };
      mw.setParams({ view: 'quota' });
      await new Promise((r) => requestAnimationFrame(r));
      const plainSharedScope = view.scope;
      const plainSharedSwitchAllUrl =
        view.querySelectorAll('[data-part="slot-card"]').length + ':' + (view.querySelector('[data-part="tab-empty"]')?.title ?? '');

      ac.abort();
      host.remove();
      return {
        whileBucketsLoadingState,
        observedStates,
        observedReadyScopes,
        hydratedScope,
        hydratedCompact,
        titleBtnDisplay,
        titleBtnTextOverflow,
        titleBtnTextAlign,
        titleBtnTextLeftClipped,
        afterAllUpdateScope,
        afterAllInputValue,
        afterBackToBareScope,
        hydratedWindow,
        after6hUpdateWindow,
        after6hUpdateTab,
        afterInvalidWindow,
        after24hWindow,
        afterBackToBareWindow,
        openAllUrl,
        openBareUrl,
        explicitModelsScope,
        queryDeepLinkScope,
        plainSharedScope,
        plainSharedSwitchAllUrl,
      };
    `);
    assert.equal(res.whileBucketsLoadingState, 'loading');
    assert.equal(res.observedStates.includes('empty'), false, `unexpected empty flash: ${JSON.stringify(res.observedStates)}`);
    assert.equal(res.observedReadyScopes.includes('models'), false, `unexpected Models flash before Slots: ${JSON.stringify(res.observedReadyScopes)}`);
    assert.equal(res.hydratedScope, 'shared-slot');
    assert.equal(res.hydratedCompact, true);
    assert.equal(res.titleBtnDisplay, 'block');
    assert.equal(res.titleBtnTextOverflow, 'ellipsis');
    assert.equal(res.titleBtnTextAlign, 'start');
    assert.equal(res.titleBtnTextLeftClipped, false, 'narrow 375px compact slot title must not clip leading text');
    assert.equal(res.afterAllUpdateScope, 'shared-slot');
    assert.equal(res.afterAllInputValue, 'Alpha');
    assert.equal(res.afterBackToBareScope, 'shared-slot');
    assert.equal(res.hydratedWindow, '5m');
    assert.equal(res.after6hUpdateWindow, '6h:6h');
    assert.equal(res.after6hUpdateTab, '6h');
    assert.equal(res.afterInvalidWindow, '5m:5m');
    assert.equal(res.after24hWindow, '24h:24h');
    assert.equal(res.afterBackToBareWindow, '5m:5m');
    assert.equal(res.openAllUrl, '?view=quota&tab=slots');
    assert.equal(res.openBareUrl, '?view=quota');
    assert.equal(res.explicitModelsScope, 'shared-slot');
    assert.equal(res.queryDeepLinkScope, 'shared-slot');
    assert.equal(res.plainSharedScope, 'shared-slot');
    assert.equal(res.plainSharedSwitchAllUrl, '0:No shared slots');
    assert.deepEqual(cdp.consoleErrors, []);
    assert.deepEqual(cdp.pageErrors, []);
  });

  it('task-17: Refresh button shows visible spinner overlay on mobile tab=slots, supports tap/click/Enter/Space across tabs/drawer/pill, preserves DOM/focus, and handles error/retry/empty states', async () => {
    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const saveShot = async (name: string) => {
      if (!shotDir) return;
      const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
      writeFileSync(join(shotDir, name), Buffer.from(s.data, 'base64'));
    };
    const applyTheme = async (theme: string, scheme: 'light' | 'dark') => {
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: scheme }] });
      await cdp.eval(`
        const { setTheme, setUserPrefs } = globalThis.__test;
        setTheme('${theme}');
        setUserPrefs({ scheme: '${scheme}', contrast: 'normal' });
        document.documentElement.setAttribute('data-theme', '${theme}');
        document.documentElement.setAttribute('data-scheme', '${scheme}');
        document.documentElement.style.colorScheme = '${scheme}';
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      await new Promise((r) => setTimeout(r, 40));
    };

    try {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await applyTheme('terminal', 'light');

      await cdp.eval(`
        const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
        const NOW = 1_800_000_000_000;
        const MIN = 60_000;
        const mkBuckets = (inUsage, updatedMs, remFrac = 0.78) => [
          {
            bucket_key: 'alpha:std',
            display_name: 'Alpha Standard',
            provider: 'alpha',
            remaining_fraction: remFrac,
            updated_ms: updatedMs,
          },
          {
            bucket_key: 'slot:shared-slot-1',
            display_name: 'shared-slot-1 (pool-1)',
            provider: 'relay',
            sharing_scope: 'shared',
            updated_ms: updatedMs,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0.28, level: 4.1, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.017, pool: 16.4, tsMs: updatedMs },
                { id: 'input_tps', label: 'Input tok/s', usage: inUsage, level: 1_000_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: inUsage / 4_000_000, pool: 4_000_000, tsMs: updatedMs },
                { id: 'output_tps', label: 'Output tok/s', usage: 250, level: 10_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.006, pool: 40_000, tsMs: updatedMs },
              ],
              guardrail: { slotId: 'shared-slot-1', endpointOverloaded: false, updatedMs, dims: {} },
            },
          },
          {
            bucket_key: 'slot:shared-slot-2',
            display_name: 'shared-slot-2 (pool-2)',
            provider: 'relay',
            sharing_scope: 'shared',
            updated_ms: updatedMs,
            meta: {
              poolKind: 'slot',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 0.02, level: 5.0, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.001, pool: 20.0, tsMs: updatedMs },
                { id: 'input_tps', label: 'Input tok/s', usage: 5_000, level: 1_000_000, unit: 'tok/s', shareLimit: 0.25, shareUsage: 0.00125, pool: 4_000_000, tsMs: updatedMs },
              ],
              guardrail: { slotId: 'shared-slot-2', endpointOverloaded: true, updatedMs, dims: {} },
            },
          },
        ];

        let clock = NOW;
        const tables = {
          quota_profiles: globalThis.__test.pSig({ completeness: 'complete', items: mkBuckets(89_000, NOW - 12 * MIN) }),
          models: signal({ completeness: 'complete', items: [] }),
          quota_snapshots: signal({ completeness: 'complete', items: [] }),
          usage: signal({ completeness: 'complete', items: [] }),
          agents: signal({ completeness: 'complete', items: [] }),
        };
        const locals = new Map();
        const state = {
          sync: signal({ storeId: 'main', phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
          queryTable: (spec) => tables[spec.table] ?? signal({ completeness: 'complete', items: [] }),
          row: () => signal(undefined),
          mutate: async () => ({}),
          local: (_s, k, fb) => { if (!locals.has(k)) locals.set(k, signal(fb)); return locals.get(k); },
        };
        const ac = new AbortController();
        const pending = [];
        let refreshCalls = 0;
        const dispatcher = createDispatcher();
        dispatcher.registerCommand(
          null,
          {
            id: 'models.refresh',
            title: 'Refresh model quota',
            description: 'Test refresh command',
            door: 'two-way',
            capabilities: ['plugin.action:models'],
            argsSchema: { type: 'object', additionalProperties: false },
            run: () => {
              refreshCalls += 1;
              return new Promise((resolve, reject) => pending.push({ resolve, reject }));
            },
          },
          ac.signal,
        );
        const theme = signal({ id: 'terminal', scheme: 'light', contrast: 'normal', motion: 'full', density: 'comfortable', direction: 'ltr' });
        const registry = createWidgetRegistry({ state, theme, dispatcher, allowFirstParty: true });
        modelsUi.registerModelsWidgets(registry, { now: () => clock, tickMs: 0, notify: false });

        const host = document.createElement('div');
        host.style.cssText = 'position:fixed;inset:0;display:flex;flex-direction:column;background:var(--imp-bg);color:var(--imp-fg);z-index:9999;';
        const pillWrap = document.createElement('div');
        pillWrap.style.cssText = 'display:flex;align-items:center;justify-content:space-between;padding:6px 12px;border-bottom:1px solid var(--imp-border-subtle);';
        const title = document.createElement('span');
        title.textContent = 'Quota';
        const pillSlot = document.createElement('div');
        pillWrap.append(title, pillSlot);
        const viewWrap = document.createElement('div');
        viewWrap.style.cssText = 'flex:1 1 auto;min-height:0;overflow:hidden;';
        host.append(pillWrap, viewWrap);
        document.body.append(host);

        await registry.mount({ kind: 'models.quota_pill', paneId: 't17-pill', root: pillSlot, params: {}, signal: ac.signal });
        await registry.mount({ kind: 'models.quota', paneId: 't17-view', root: viewWrap, params: { view: 'quota', tab: 'slots', window: '5m' }, signal: ac.signal });
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        const view = viewWrap.querySelector('imp-models-quota-view');
        const pill = pillSlot.querySelector('imp-models-quota-pill');
        globalThis.__t17 = {
          host, view, pill, ac, registry, state, tables, mkBuckets, pending,
          getCalls: () => refreshCalls,
          setClock: (v) => { clock = v; },
          NOW, MIN,
          inspectBtn: (btn) => {
            const r = btn.getBoundingClientRect();
            const ov = btn.querySelector(':scope > [data-part="overlay"]');
            const sp = ov?.querySelector('[data-part="spinner"]');
            const lbl = btn.querySelector(':scope > [data-part="refresh-label"]');
            const ico = btn.querySelector(':scope > imp-icon');
            const ovCs = ov ? getComputedStyle(ov) : null;
            const spCs = sp ? getComputedStyle(sp) : null;
            const spR = sp ? sp.getBoundingClientRect() : null;
            const icoSvg = ico?.querySelector('svg');
            const icoR = icoSvg ? icoSvg.getBoundingClientRect() : null;
            return {
              x: r.left + r.width / 2, y: r.top + r.height / 2,
              w: r.width, h: r.height,
              loading: btn.loading,
              loadingShown: btn.hasAttribute('data-loading-shown'),
              ariaBusy: btn.getAttribute('aria-busy'),
              ariaDisabled: btn.getAttribute('aria-disabled'),
              ariaLabel: btn.getAttribute('aria-label'),
              title: btn.title,
              hasOverlay: Boolean(ov),
              ovDisplay: ovCs?.display ?? '',
              ovOpacity: ovCs ? Number(ovCs.opacity) : -1,
              spW: spR?.width ?? 0,
              spH: spR?.height ?? 0,
              spOpacity: spCs ? Number(spCs.opacity) : -1,
              spStroke: spCs?.stroke ?? '',
              lblDisplay: lbl ? getComputedStyle(lbl).display : '',
              icoVis: ico ? getComputedStyle(ico).visibility : '',
              icoW: icoR?.width ?? 0,
              focused: document.activeElement === btn,
            };
          },
        };
      `);

      // 1. Idle state on 443x862 terminal light tab=slots: visible icon, hidden label, >=44px target, 0 overflow.
      const idle = await cdp.eval<{ compact: boolean; overflow: number; btn: Record<string, unknown>; slotText: string }>(`
        const { view, inspectBtn } = globalThis.__t17;
        const btn = view.querySelector('[data-part="refresh"]');
        return {
          compact: view.hasAttribute('data-compact-slots'),
          overflow: view.scrollWidth - view.clientWidth,
          btn: inspectBtn(btn),
          slotText: view.querySelector('[data-bucket-key="slot:shared-slot-1"]').textContent,
        };
      `);
      assert.equal(idle.compact, true);
      assert.ok(idle.overflow <= 1, `443x862 idle overflow=${idle.overflow}`);
      assert.ok(Number(idle.btn['w']) >= 44 && Number(idle.btn['h']) >= 44, `touch target < 44px: ${JSON.stringify(idle.btn)}`);
      assert.equal(idle.btn['lblDisplay'], 'none');
      assert.equal(idle.btn['icoVis'], 'visible');
      assert.ok(Number(idle.btn['icoW']) >= 12, `idle refresh icon missing: ${JSON.stringify(idle.btn)}`);
      assert.equal(idle.btn['ariaLabel'], 'Refresh quota');
      assert.equal(idle.btn['ariaBusy'], null);
      assert.equal(idle.btn['hasOverlay'], true);
      assert.match(idle.slotText, /12m/);
      await saveShot('task17_443x862_terminal_light_idle.png');

      // 2. Real touch tap + duplicate click/Enter/Space -> single-flight, visible spinner overlay (NOT blank box!), preserveDom & focus.
      await cdp.eval(`
        window.scrollTo(0, 0);
        const t = globalThis.__t17;
        t.cardBefore = t.view.querySelector('[data-bucket-key="slot:shared-slot-1"]');
        t.btnBefore = t.view.querySelector('[data-part="refresh"]');
        t.snapBefore = t.view.snapshot;
      `);
      const tapX = Number(idle.btn['x']);
      const tapY = Number(idle.btn['y']);
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [{ x: tapX, y: tapY }] });
      await cdp.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await new Promise((r) => setTimeout(r, 80));
      const tapCalls = await cdp.eval<number>(`return globalThis.__t17.getCalls();`);
      assert.equal(tapCalls, 1, 'touch tap must activate mobile Refresh button');
      await cdp.eval(`
        const t = globalThis.__t17;
        t.btnBefore.focus();
        t.btnBefore.click();
        t.btnBefore.click();
      `);
      await cdp.pressKey('Enter', 'Enter', 13);
      await cdp.pressKey(' ', 'Space', 32);
      // Wait past LOADING_DELAY_MS (120ms) + imp-button-reveal (80ms).
      await new Promise((r) => setTimeout(r, 280));
      const busy = await cdp.eval<{ calls: number; sameSnapOnSeq: boolean; sameCard: boolean; sameCardOnNoopSnap: boolean; sameBtn: boolean; overflow: number; btn: Record<string, unknown> }>(`
        const t = globalThis.__t17;
        // Simulate models.refresh + quota.refresh.started SSE deltas advancing lastSeq without changing rows.
        t.state.sync.value = { ...t.state.sync.value, lastSeq: 3 };
        await new Promise((r) => requestAnimationFrame(r));
        const sameSnapOnSeq = t.view.snapshot === t.snapBefore;
        const sameCard = t.view.querySelector('[data-bucket-key="slot:shared-slot-1"]') === t.cardBefore;
        // Simulate an unrelated table hydration completing with no change to rendered slot-card output.
        t.tables.agents.value = { completeness: 'complete', items: [] };
        await new Promise((r) => requestAnimationFrame(r));
        const sameCardOnNoopSnap = t.view.querySelector('[data-bucket-key="slot:shared-slot-1"]') === t.cardBefore;
        const btn = t.view.querySelector('[data-part="refresh"]');
        return {
          calls: t.getCalls(),
          sameSnapOnSeq,
          sameCard,
          sameCardOnNoopSnap,
          sameBtn: btn === t.btnBefore,
          overflow: t.view.scrollWidth - t.view.clientWidth,
          btn: t.inspectBtn(btn),
        };
      `);
      assert.equal(busy.calls, 1, 'duplicate tap/click/Enter/Space while busy must be ignored');
      assert.equal(busy.sameSnapOnSeq, true, 'lastSeq-only sync updates must not recompute QuotaSnapshot');
      assert.equal(busy.sameCard, true, 'toggling refreshing + lastSeq SSE deltas must preserve slot card DOM node');
      assert.equal(busy.sameCardOnNoopSnap, true, 'unrelated snapshot recompute with identical slot output must preserve slot card DOM node');
      assert.equal(busy.sameBtn, true);
      assert.ok(busy.overflow <= 1);
      assert.equal(busy.btn['loading'], true);
      assert.equal(busy.btn['loadingShown'], true);
      assert.equal(busy.btn['ariaBusy'], 'true');
      assert.equal(busy.btn['ariaDisabled'], 'true');
      assert.equal(busy.btn['ariaLabel'], 'Refreshing quota…');
      assert.equal(busy.btn['lblDisplay'], 'none');
      assert.equal(busy.btn['ovDisplay'], 'grid', `spinner overlay must NOT be hidden by CSS: ${JSON.stringify(busy.btn)}`);
      assert.ok(Number(busy.btn['ovOpacity']) >= 0.99, `overlay opacity=${busy.btn['ovOpacity']}`);
      assert.ok(Number(busy.btn['spW']) >= 10 && Number(busy.btn['spH']) >= 10, `spinner rect: ${JSON.stringify(busy.btn)}`);
      assert.ok(Number(busy.btn['spOpacity']) >= 0.95, `spinner opacity=${busy.btn['spOpacity']}`);
      assert.notEqual(busy.btn['spStroke'], 'none');
      assert.notEqual(busy.btn['spStroke'], 'rgba(0, 0, 0, 0)');
      assert.equal(busy.btn['focused'], true, 'focus must stay on Refresh while busy');
      await saveShot('task17_443x862_terminal_light_busy.png');

      // Check 375x812 terminal dark while still busy.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 812, deviceScaleFactor: 2, mobile: true });
      await applyTheme('terminal', 'dark');
      const busy375 = await cdp.eval<{ overflow: number; btn: Record<string, unknown> }>(`
        const t = globalThis.__t17;
        return { overflow: t.view.scrollWidth - t.view.clientWidth, btn: t.inspectBtn(t.view.querySelector('[data-part="refresh"]')) };
      `);
      assert.ok(busy375.overflow <= 1, `375x812 dark busy overflow=${busy375.overflow}`);
      assert.ok(Number(busy375.btn['w']) >= 44 && Number(busy375.btn['h']) >= 44);
      assert.equal(busy375.btn['ovDisplay'], 'grid');
      assert.ok(Number(busy375.btn['spOpacity']) >= 0.95);
      await saveShot('task17_375x812_terminal_dark_busy.png');

      // 3. Resolve refresh with fresh slot telemetry -> updates in place, clears busy, keeps focus on Refresh.
      const done = await cdp.eval<{ btn: Record<string, unknown>; sameBtn: boolean; slotText: string; errHidden: boolean }>(`
        const t = globalThis.__t17;
        t.tables.quota_profiles.value = { completeness: 'complete', items: t.mkBuckets(420_000, t.NOW - 5_000, 0.55) };
        t.pending.shift().resolve({ ok: true, status: 'updated', updated: true });
        await new Promise((r) => setTimeout(r, 60));
        const btn = t.view.querySelector('[data-part="refresh"]');
        return {
          btn: t.inspectBtn(btn),
          sameBtn: btn === t.btnBefore,
          slotText: t.view.querySelector('[data-bucket-key="slot:shared-slot-1"]').textContent,
          errHidden: t.view.querySelector('[data-part="inline-error"]').hidden,
        };
      `);
      assert.equal(done.sameBtn, true);
      assert.equal(done.btn['loading'], false);
      assert.equal(done.btn['loadingShown'], false);
      assert.equal(done.btn['ariaBusy'], null);
      assert.equal(done.btn['ariaDisabled'], null);
      assert.equal(done.btn['ariaLabel'], 'Refresh quota');
      assert.equal(done.btn['icoVis'], 'visible');
      assert.equal(done.btn['focused'], true, 'focus must stay on Refresh after completion');
      assert.equal(done.errHidden, true);
      assert.match(done.slotText, /42%/);
      assert.match(done.slotText, /Just now/i);

      // 4. Keyboard Enter triggers Refresh -> failure/timeout surfaces non-blocking inline error, rows intact.
      await cdp.pressKey('Enter', 'Enter', 13);
      await new Promise((r) => setTimeout(r, 40));
      const afterFail = await cdp.eval<{ calls: number; errHidden: boolean; errText: string; contentHidden: boolean; overflow: number; retryW: number; retryH: number; slotText: string; btn: Record<string, unknown> }>(`
        const t = globalThis.__t17;
        const calls = t.getCalls();
        t.pending.shift().reject(new Error('Quota refresh timed out; keeping last recorded telemetry.'));
        await new Promise((r) => setTimeout(r, 60));
        const err = t.view.querySelector('[data-part="inline-error"]');
        const retry = t.view.querySelector('[data-part="inline-retry"]');
        const rr = retry.getBoundingClientRect();
        return {
          calls,
          errHidden: err.hidden,
          errText: err.textContent.trim(),
          contentHidden: t.view.querySelector('[data-part="content"]').hidden,
          overflow: t.view.scrollWidth - t.view.clientWidth,
          retryW: rr.width,
          retryH: rr.height,
          slotText: t.view.querySelector('[data-bucket-key="slot:shared-slot-1"]').textContent,
          btn: t.inspectBtn(t.view.querySelector('[data-part="refresh"]')),
        };
      `);
      assert.equal(afterFail.calls, 2, 'Enter key must activate Refresh');
      assert.equal(afterFail.errHidden, false);
      assert.match(afterFail.errText, /timed out/i);
      assert.equal(afterFail.contentHidden, false);
      assert.ok(afterFail.overflow <= 1, `375x812 inline-error overflow=${afterFail.overflow}`);
      assert.ok(afterFail.retryW >= 44 && afterFail.retryH >= 44);
      assert.match(afterFail.slotText, /42%/);
      assert.equal(afterFail.btn['loading'], false);
      assert.equal(afterFail.btn['ariaBusy'], null);
      await saveShot('task17_375x812_terminal_dark_error.png');

      // 5. Activate inline Retry with Space -> shows spinner overlay, recovers, restores focus to Refresh.
      await cdp.eval(`globalThis.__t17.view.querySelector('[data-part="inline-retry"]').focus();`);
      await cdp.pressKey(' ', 'Space', 32);
      await new Promise((r) => setTimeout(r, 320));
      const retryBusy = await cdp.eval<{ calls: number; retry: Record<string, unknown> }>(`
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const t = globalThis.__t17;
        return { calls: t.getCalls(), retry: t.inspectBtn(t.view.querySelector('[data-part="inline-retry"]')) };
      `);
      assert.equal(retryBusy.calls, 3, 'Space key must activate inline Retry');
      assert.equal(retryBusy.retry['loading'], true);
      assert.equal(retryBusy.retry['ovDisplay'], 'grid');
      assert.ok(Number(retryBusy.retry['spOpacity']) >= 0.95);
      const recovered = await cdp.eval<{ errHidden: boolean; refreshFocused: boolean }>(`
        const t = globalThis.__t17;
        t.pending.shift().resolve({ ok: true, status: 'updated', updated: true });
        await new Promise((r) => setTimeout(r, 60));
        return {
          errHidden: t.view.querySelector('[data-part="inline-error"]').hidden,
          refreshFocused: document.activeElement === t.view.querySelector('[data-part="refresh"]'),
        };
      `);
      assert.equal(recovered.errHidden, true);
      assert.equal(recovered.refreshFocused, true, 'hiding inline-error must return focus to Refresh');

      // 6. Focus inside slot panel is preserved across live snapshot refresh.
      const slotFocusKept = await cdp.eval<boolean>(`
        const t = globalThis.__t17;
        t.view.querySelector('[data-bucket-key="slot:shared-slot-2"] [data-part="slot-title-btn"]').focus();
        t.setClock(t.NOW + 10_000);
        t.tables.quota_profiles.value = { completeness: 'complete', items: t.mkBuckets(300_000, t.NOW + 9_000, 0.6) };
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const ae = document.activeElement;
        return ae?.getAttribute('data-part') === 'slot-title-btn' && ae.closest('[data-bucket-key]')?.dataset.bucketKey === 'slot:shared-slot-2';
      `);
      assert.equal(slotFocusKept, true, 'focused slot-title-btn must be restored on snapshot update');

      // 7. Desktop 1440x900 terminal light: sibling tabs (all, per-user, guardrails), drawer refresh, and pill refresh.
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await applyTheme('terminal', 'light');
      for (const [idx, scope] of (['all', 'per-user', 'guardrails'] as const).entries()) {
        await cdp.eval(`
          const t = globalThis.__t17;
          t.view.scope = '${scope}';
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          t.view.querySelector('[data-part="refresh"]').focus();
        `);
        if (idx % 2 === 0) await cdp.pressKey('Enter', 'Enter', 13);
        else await cdp.pressKey(' ', 'Space', 32);
        await new Promise((r) => setTimeout(r, 240));
        const tabBusy = await cdp.eval<{ calls: number; overflow: number; btn: Record<string, unknown> }>(`
          const t = globalThis.__t17;
          return {
            calls: t.getCalls(),
            overflow: t.view.scrollWidth - t.view.clientWidth,
            btn: t.inspectBtn(t.view.querySelector('[data-part="refresh"]')),
          };
        `);
        assert.equal(tabBusy.calls, 4 + idx, `scope=${scope} keyboard refresh failed`);
        assert.ok(tabBusy.overflow <= 1, `1440x900 scope=${scope} overflow=${tabBusy.overflow}`);
        assert.equal(tabBusy.btn['ovDisplay'], 'grid');
        assert.ok(Number(tabBusy.btn['spOpacity']) >= 0.95);
        if (scope === 'all') await saveShot('task17_1440x900_terminal_light_all_busy.png');
        await cdp.eval(`globalThis.__t17.pending.shift().resolve({ ok: true, status: 'updated', updated: true }); await new Promise((r) => setTimeout(r, 40));`);
      }

      // Drawer refresh via Enter (and verify overlay + label).
      await cdp.eval(`
        const t = globalThis.__t17;
        t.view.scope = 'shared-slot';
        t.view.inspectPool('slot:shared-slot-1');
        await new Promise((r) => setTimeout(r, 60));
        t.view.querySelector('[data-part="drawer-refresh"]').focus();
      `);
      await cdp.pressKey('Enter', 'Enter', 13);
      await new Promise((r) => setTimeout(r, 240));
      const drawerBusy = await cdp.eval<{ calls: number; btn: Record<string, unknown> }>(`
        const t = globalThis.__t17;
        return { calls: t.getCalls(), btn: t.inspectBtn(t.view.querySelector('[data-part="drawer-refresh"]')) };
      `);
      assert.equal(drawerBusy.calls, 7, 'drawer Refresh Enter must trigger refresh');
      assert.equal(drawerBusy.btn['loading'], true);
      assert.equal(drawerBusy.btn['ovDisplay'], 'grid');
      assert.ok(Number(drawerBusy.btn['spOpacity']) >= 0.95);
      await cdp.eval(`
        const t = globalThis.__t17;
        t.pending.shift().resolve({ ok: true, status: 'updated', updated: true });
        t.view.drawerElement.close();
        await new Promise((r) => setTimeout(r, 40));
      `);

      // Pill popover refresh via Enter.
      await cdp.eval(`
        const t = globalThis.__t17;
        t.pill.openPopover();
        await new Promise((r) => setTimeout(r, 60));
        t.pill.querySelector('[data-part="refresh"]').focus();
      `);
      await cdp.pressKey('Enter', 'Enter', 13);
      await new Promise((r) => setTimeout(r, 40));
      const pillCalls = await cdp.eval<number>(`
        const t = globalThis.__t17;
        const c = t.getCalls();
        t.pending.shift().resolve({ ok: true, status: 'updated', updated: true });
        t.pill.closePopover();
        await new Promise((r) => setTimeout(r, 40));
        return c;
      `);
      assert.equal(pillCalls, 8, 'pill Refresh Enter must trigger refresh');

      // 8. Empty/error state-primary button retains <span data-part="overlay"> across error <-> empty transitions.
      await cdp.eval(`
        const t = globalThis.__t17;
        t.tables.quota_profiles.value = { completeness: 'complete', items: [] };
        t.view.error = 'Offline';
        await new Promise((r) => requestAnimationFrame(r));
        t.view.error = '';
        await new Promise((r) => requestAnimationFrame(r));
        t.view.querySelector('[data-part="state-primary"]').focus();
      `);
      await cdp.pressKey(' ', 'Space', 32);
      await new Promise((r) => setTimeout(r, 240));
      const emptyBusy = await cdp.eval<{ calls: number; btn: Record<string, unknown> }>(`
        const t = globalThis.__t17;
        return { calls: t.getCalls(), btn: t.inspectBtn(t.view.querySelector('[data-part="state-primary"]')) };
      `);
      assert.equal(emptyBusy.calls, 9, 'empty-state Refresh Space must trigger refresh');
      assert.equal(emptyBusy.btn['hasOverlay'], true, 'state-primary must keep <span data-part="overlay">');
      assert.equal(emptyBusy.btn['ovDisplay'], 'grid');
      assert.ok(Number(emptyBusy.btn['spOpacity']) >= 0.95);
      const emptyRecovered = await cdp.eval<boolean>(`
        const t = globalThis.__t17;
        t.tables.quota_profiles.value = { completeness: 'complete', items: t.mkBuckets(100_000, t.NOW + 10_000, 0.7) };
        t.pending.shift().resolve({ ok: true, status: 'updated', updated: true });
        await new Promise((r) => setTimeout(r, 60));
        return document.activeElement === t.view.querySelector('[data-part="refresh"]');
      `);
      assert.equal(emptyRecovered, true, 'recovering from empty state must return focus to Refresh');

      // 9. In-shell mount (data-widget="workbench.shell"): emits imp-workbench-view-actions with
      // loading transitions (without native disabled or slot-card DOM churn) and restores focus
      // from inline-error Retry to the mounted topbar refresh trigger (not the hidden in-view button).
      const inShellRes = await cdp.eval<{
        inViewHidden: boolean;
        initLoading: boolean;
        initDisabled: unknown;
        initTabValue: string;
        busyLoading: boolean;
        busyDisabled: unknown;
        busyLabel: string;
        busyTabValue: string;
        sameCard: boolean;
        callsAfterActivate: number;
        doneLoading: boolean;
        restoredToTopbar: boolean;
      }>(`
        const t = globalThis.__t17;
        const shellHost = document.createElement('div');
        shellHost.dataset.widget = 'workbench.shell';
        const topBtn = document.createElement('button');
        topBtn.type = 'button';
        const slot = document.createElement('div');
        shellHost.append(topBtn, slot);
        const events = [];
        shellHost.addEventListener('imp-workbench-view-actions', (ev) => {
          events.push(ev.detail);
          ev.detail.actions?.[0]?.onTriggerChange?.(topBtn);
        });
        document.body.append(shellHost);
        const sac = new AbortController();
        try {
          await t.registry.mount({ kind: 'models.quota', paneId: 't17-shell-view', root: slot, params: { view: 'quota', tab: 'slots', window: '5m' }, signal: sac.signal });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const sv = slot.querySelector('imp-models-quota-view');
          const initEv = events.at(-1);
          const card0 = sv.querySelector('[data-bucket-key="slot:shared-slot-1"]');
          const inViewHidden = getComputedStyle(sv.querySelector('[data-part="refresh"]')).display === 'none';
          initEv.actions[0].onActivate(topBtn);
          initEv.actions[0].onActivate(topBtn);
          await new Promise((r) => setTimeout(r, 40));
          const busyEv = events.at(-1);
          const sameCard = sv.querySelector('[data-bucket-key="slot:shared-slot-1"]') === card0;
          const callsAfterActivate = t.getCalls();
          t.pending.shift().reject(new Error('Upstream boom'));
          await new Promise((r) => setTimeout(r, 40));
          const retry = sv.querySelector('[data-part="inline-retry"]');
          retry.focus();
          retry.click();
          await new Promise((r) => setTimeout(r, 40));
          t.pending.shift().resolve({ ok: true, status: 'updated', updated: true });
          await new Promise((r) => setTimeout(r, 40));
          const doneEv = events.at(-1);
          return {
            inViewHidden,
            initLoading: Boolean(initEv?.actions?.[0]?.loading),
            initDisabled: initEv?.actions?.[0]?.disabled ?? null,
            initTabValue: initEv?.tabs?.value ?? '',
            busyLoading: Boolean(busyEv?.actions?.[0]?.loading),
            busyDisabled: busyEv?.actions?.[0]?.disabled ?? null,
            busyLabel: busyEv?.actions?.[0]?.ariaLabel ?? '',
            busyTabValue: busyEv?.tabs?.value ?? '',
            sameCard,
            callsAfterActivate,
            doneLoading: Boolean(doneEv?.actions?.[0]?.loading),
            restoredToTopbar: document.activeElement === topBtn,
          };
        } finally {
          sac.abort();
          shellHost.remove();
        }
      `);
      assert.equal(inShellRes.inViewHidden, true);
      assert.equal(inShellRes.initLoading, false);
      assert.equal(inShellRes.initDisabled, null);
      assert.equal(inShellRes.initTabValue, '');
      assert.equal(inShellRes.busyLoading, true, 'in-shell refreshing must emit loading:true without full re-render');
      assert.equal(inShellRes.busyDisabled, null, 'in-shell refreshing must not pass disabled:true');
      assert.equal(inShellRes.busyLabel, 'Refreshing quota…');
      assert.equal(inShellRes.busyTabValue, '', 'in-shell refresh sync must keep topbar scope tabs omitted');
      assert.equal(inShellRes.sameCard, true, 'in-shell refreshing must preserve slot card DOM node');
      assert.equal(inShellRes.callsAfterActivate, 10, 'duplicate topbar onActivate must be single-flight');
      assert.equal(inShellRes.doneLoading, false);
      assert.equal(inShellRes.restoredToTopbar, true, 'in-shell inline-error recovery must return focus to topbar Refresh');

      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.eval(`
        document.documentElement.style.colorScheme = '';
        globalThis.__t17?.ac.abort();
        globalThis.__t17?.host.remove();
        delete globalThis.__t17;
      `).catch(() => {});
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false }).catch(() => {});
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-6418: shared-slot-only in-shell view, legacy URL normalization, Refresh & 390/443/1280 zero overflow', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    try {
      const res = await cdp.eval<{
        topbarTabIds: string[];
        legacyRedirects: Array<{ input: string; scope: string; url: string; replace: boolean }>;
        hasModelsUi: boolean;
        refreshCount: number;
        sameRowOnRefresh: boolean;
        slotsAfterClear: number;
        slotsAfterClearUrl: string;
      }>(`
        const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
        const NOW = Date.now();
        const MIN = 60_000;
        const HR = 3_600_000;
        const tables = {
          quota_profiles: globalThis.__test.pSig({
            completeness: 'complete',
            items: [
              {
                bucket_key: 'slot:s1', bucket_id: 's1', display_name: 'shared-slot-1', provider: 'router',
                sharing_scope: 'shared_pool', updated_ms: NOW - 20_000,
                meta: {
                  poolKind: 'slot', regime: 'shared_guardrail',
                  metrics5m: [{ id: 'qps', label: 'QPS', usage: 1.2, level: 4, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.075, pool: 16, tsMs: NOW - 20_000 }],
                  guardrail: { slotId: 's1', endpointOverloaded: false, updatedMs: NOW - 20_000, dims: {} },
                },
              },
              { bucket_key: 'alpha:pro', bucket_id: 'pro', display_name: 'Alpha Pro Pool', provider: 'alpha', remaining_fraction: 0.68, reset_time_ms: NOW + 3 * HR, updated_ms: NOW - MIN },
              { bucket_key: 'local:free', bucket_id: 'free', display_name: 'Local Free', provider: 'local', no_limit: true, updated_ms: NOW - MIN },
            ],
          }),
          models: signal({
            completeness: 'complete',
            items: [
              { id: 'alpha:pro-2', display_name: 'Alpha Pro 2', provider: 'alpha', tier: 'frontier', context_tokens: 1_000_000, available: true, status: 'live', meta: { bucket_key: 'alpha:pro', surface: 'api', in_config: true, aliases: ['pro'], dropped_from: ['alpha:pro-1'], serving_path: 'router/alpha-pro-2', aggregate_rpm: 38, aggregate_throttle_pct: 2.1, endpoints: [{ surface: 'api', backing_model: 'alpha-pro-2-001', transport: 'grpc' }] } },
              { id: 'alpha:pro-1', display_name: 'Alpha Pro 1', provider: 'alpha', tier: 'frontier', available: false, status: 'deprecated', meta: { in_config: true, rewrites: ['alpha:pro-2'] } },
              { id: 'router:slot-fast', display_name: 'Slot Fast', provider: 'router', tier: 'fast', context_tokens: 200_000, available: true, status: 'live', meta: { slot_id: 's1', bucket_key: 'slot:s1', surface: 'shared', in_config: true } },
              { id: 'local:coder', display_name: 'Local Coder', provider: 'local', tier: 'local', context_tokens: 128_000, available: true, status: 'live', meta: { bucket_key: 'local:free', surface: 'local' } },
              { id: 'local:embed', display_name: 'Local Embed', provider: 'local', available: false, status: 'non_agent', meta: {} },
            ],
          }),
          quota_snapshots: signal({ completeness: 'complete', items: [] }),
          usage: signal({ completeness: 'complete', items: [] }),
          agents: signal({ completeness: 'complete', items: [] }),
        };
        const locals = new Map();
        const state = {
          sync: signal({ storeId: 'main', phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
          queryTable: (spec) => tables[spec.table] ?? signal({ completeness: 'complete', items: [] }),
          row: (t, pk) => (t === 'config' && pk === 'models' ? signal({ default: 'alpha:pro-2' }) : signal(undefined)),
          mutate: async () => ({}),
          local: (_s, k, fb) => { if (!locals.has(k)) locals.set(k, signal(fb)); return locals.get(k); },
        };
        const theme = signal({ id: 'default', scheme: 'light', contrast: 'normal', motion: 'full', density: 1, direction: 'ltr' });
        const dispatcher = createDispatcher();
        const navLog = [];
        let refreshCount = 0;
        const registry = createWidgetRegistry({ state, theme, dispatcher, allowFirstParty: true });
        modelsUi.registerModelsWidgets(registry, {
          now: () => NOW,
          tickMs: 0,
          onNavigate: (ev) => navLog.push(ev),
          onRefresh: async () => { refreshCount += 1; await new Promise((r) => setTimeout(r, 20)); },
        });

        const shell = document.createElement('div');
        shell.setAttribute('data-widget', 'workbench.shell');
        shell.style.width = '100%';
        const slot = document.createElement('div');
        slot.style.width = '100%';
        shell.append(slot);
        let lastActions = null;
        shell.addEventListener('imp-workbench-view-actions', (e) => { lastActions = e.detail; });
        const main = document.getElementById('main');
        main.replaceChildren(shell);
        const ac = new AbortController();
        const mw = await registry.mount({ kind: 'models.quota', paneId: 'pane-6418', root: slot, params: { view: 'quota' }, signal: ac.signal });
        await new Promise((r) => requestAnimationFrame(r));
        const view = shell.querySelector('imp-models-quota-view');
        const topbarTabIds = (lastActions?.tabs?.items ?? []).map((t) => t.id);

        const legacyRedirects = [];
        for (const tab of ['models', 'model', 'endpoints', 'endpoint', 'all', 'user', 'per-user', 'rules', 'guardrails', 'buckets', 'bucket']) {
          navLog.length = 0;
          mw.setParams({ view: 'quota', tab });
          await new Promise((r) => setTimeout(r, 10));
          const hit = navLog.at(-1);
          legacyRedirects.push({ input: tab, scope: view.scope, url: hit?.url ?? '', replace: Boolean(hit?.replace) });
        }

        const hasModelsUi = Boolean(view.querySelector('[data-part="scope-tabs"], [data-part="models-panel-wrap"], [data-part="ep-row"]'));

        // Trigger topbar Refresh and verify slot-card DOM stability.
        const firstCard = view.querySelector('[data-part="slot-card"][data-compact]');
        const refreshAction = lastActions?.actions?.find((a) => a.id === 'refresh');
        refreshAction?.onActivate?.();
        await new Promise((r) => setTimeout(r, 5));
        const sameRowOnRefresh = Boolean(firstCard) && view.querySelector('[data-part="slot-card"][data-compact]') === firstCard;
        await new Promise((r) => setTimeout(r, 35));

        // Incoming legacy ?tab=models&q=alpha:pro-2 clears cleanly back to all shared slots.
        mw.setParams({ view: 'quota', tab: 'models', q: 'alpha:pro-2' });
        await new Promise((r) => setTimeout(r, 10));
        view.clearFilters();
        await new Promise((r) => requestAnimationFrame(r));
        const slotsAfterClear = view.querySelectorAll('[data-part="slot-card"][data-compact]').length;
        const slotsAfterClearUrl = navLog.at(-1)?.url ?? '';

        globalThis.__ctx6418 = { ac, shell, view };
        return { topbarTabIds, legacyRedirects, hasModelsUi, refreshCount, sameRowOnRefresh, slotsAfterClear, slotsAfterClearUrl };
      `);

      assert.deepEqual(res.topbarTabIds, []);
      for (const r of res.legacyRedirects) {
        assert.equal(r.scope, 'shared-slot', `legacy tab=${r.input} scope`);
        assert.equal(r.url, '?view=quota&tab=slots', `legacy tab=${r.input} url`);
        assert.equal(r.replace, true, `legacy tab=${r.input} must replaceState`);
      }
      assert.equal(res.hasModelsUi, false);
      assert.equal(res.refreshCount, 1);
      assert.equal(res.sameRowOnRefresh, true);
      assert.equal(res.slotsAfterClear, 1);
      assert.equal(res.slotsAfterClearUrl, '?view=quota&tab=slots');

      for (const [w, h] of [[1280, 800], [443, 862], [390, 844]] as const) {
        await cdp.setViewport(w, h, w < 768);
        const ov = await cdp.eval<{ doc: number; view: number }>(`
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const v = globalThis.__ctx6418.view;
          return { doc: document.documentElement.scrollWidth - window.innerWidth, view: v.scrollWidth - v.clientWidth };
        `);
        assert.ok(ov.doc <= 1 && ov.view <= 1, `Models tab overflow at ${w}x${h}: ${JSON.stringify(ov)}`);
      }

      await cdp.eval(`
        globalThis.__ctx6418?.ac.abort();
        globalThis.__ctx6418?.shell.remove();
        delete globalThis.__ctx6418;
      `);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-6760: skips slot DOM rebuilds on age ticks/identical snapshots, avoids JSON.stringify, and defers while hidden/detached', async () => {
    const res = await cdp.eval<{
      initAge: string;
      tickCreates: number;
      tickStringifies: number;
      samePanelOnTick: boolean;
      sameTabsOnTick: boolean;
      sameCardOnTick: boolean;
      tickedAge: string;
      tickedAgeTitle: string;
      metricStringifies: number;
      rebuiltOnMetric: boolean;
      hasOvlAfterMetric: boolean;
      hiddenCreates: number;
      hiddenStringifies: number;
      samePanelWhileHidden: boolean;
      titleWhileHidden: string;
      titleAfterReveal: string;
      detachedCreates: number;
      titleAfterReconnect: string;
      staleTitleUpdated: boolean;
    }>(`
      const { modelsUi } = globalThis.__test;
      const BASE = 1_798_000_000_000;
      const UPDATED = BASE - 120_000;
      const mkSnap = (nowMs, opts = {}) => modelsUi.evaluateQuotaRisk({
        profiles: [
          {
            bucket_key: 'slot:s1',
            bucket_id: 's1',
            display_name: opts.name ?? 'slot-alpha',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: opts.updatedMs ?? UPDATED,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              metrics5m: opts.noMetrics ? [] : [
                {
                  id: 'qps', label: 'QPS',
                  usage: opts.usage ?? 0, level: 8, unit: 'req/s',
                  shareLimit: 0.25, shareUsage: (opts.usage ?? 0) / 32, pool: 32,
                  tsMs: UPDATED,
                },
              ],
              guardrail: { slotId: 's1', endpointOverloaded: Boolean(opts.ovl), updatedMs: opts.updatedMs ?? UPDATED, dims: {} },
            },
          },
          {
            bucket_key: 'slot:s2',
            bucket_id: 's2',
            display_name: 'slot-beta',
            provider: 'router',
            sharing_scope: 'shared_pool',
            updated_ms: UPDATED,
            meta: {
              poolKind: 'slot',
              regime: 'shared_guardrail',
              metrics5m: [
                { id: 'qps', label: 'QPS', usage: 1, level: 10, unit: 'req/s', shareLimit: 0.25, shareUsage: 0.025, pool: 40, tsMs: UPDATED },
              ],
              guardrail: { slotId: 's2', endpointOverloaded: false, updatedMs: UPDATED, dims: {} },
            },
          },
        ],
      }, { nowMs, window: '5m' });

      const pane = document.createElement('div');
      const view = document.createElement('imp-models-quota-view');
      pane.append(view);
      document.body.append(pane);
      view.scope = 'shared-slot';
      view.snapshot = mkSnap(BASE);
      await new Promise((r) => requestAnimationFrame(r));

      const panel0 = view.querySelector('[data-part="slot-guardrails-panel"]');
      const tabs0 = view.querySelector('[data-part="slot-window-tabs"]');
      const card0 = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:s1"]');
      const age0 = card0.querySelector('[data-part="slot-compact-age"]');
      const initAge = age0?.textContent ?? '';

      const origCreate = document.createElement;
      const origStr = JSON.stringify;
      let creates = 0;
      let stringifies = 0;
      let spy = false;
      document.createElement = function (...a) { if (spy) creates++; return origCreate.apply(this, a); };
      JSON.stringify = function (...a) { if (spy) stringifies++; return origStr.apply(this, a); };
      try {
        // 1. Identical fresh snapshot + 5 one-second age ticks: 0 createElement, 0 JSON.stringify, age patched in place.
        const tickSnaps = [0, 1000, 2000, 3000, 4000, 5000].map((dt) => mkSnap(BASE + dt));
        creates = 0; stringifies = 0; spy = true;
        for (const s of tickSnaps) view.snapshot = s;
        spy = false;
        const tickCreates = creates;
        const tickStringifies = stringifies;
        const samePanelOnTick = view.querySelector('[data-part="slot-guardrails-panel"]') === panel0;
        const sameTabsOnTick = view.querySelector('[data-part="slot-window-tabs"]') === tabs0;
        const sameCardOnTick = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:s1"]') === card0;
        const tickedAge = age0?.textContent ?? '';
        const tickedAgeTitle = age0?.title ?? '';

        // 2. Real metric/overload change rebuilds panel with 0 JSON.stringify.
        const metricSnap = mkSnap(BASE + 6000, { usage: 4, ovl: true });
        creates = 0; stringifies = 0; spy = true;
        view.snapshot = metricSnap;
        spy = false;
        const metricStringifies = stringifies;
        const panel1 = view.querySelector('[data-part="slot-guardrails-panel"]');
        const rebuiltOnMetric = panel1 !== panel0;
        const hasOvlAfterMetric = Boolean(
          [...view.querySelectorAll('[data-bucket-key="slot:s1"] imp-badge')].some((b) => b.textContent?.trim() === 'Ovl'),
        );

        // 3. Hidden ancestor pane defers DOM rebuilds completely and flushes on reveal.
        pane.hidden = true;
        const hiddenSnaps = [1, 2, 3, 4, 5].map((i) => mkSnap(BASE + 6000 + i * 1000, { usage: i, name: 'slot-hidden-' + i }));
        creates = 0; stringifies = 0; spy = true;
        for (const s of hiddenSnaps) view.snapshot = s;
        spy = false;
        const hiddenCreates = creates;
        const hiddenStringifies = stringifies;
        const samePanelWhileHidden = view.querySelector('[data-part="slot-guardrails-panel"]') === panel1;
        const titleWhileHidden = view.querySelector('[data-bucket-key="slot:s1"] [data-part="slot-title-btn"]')?.textContent ?? '';

        pane.hidden = false;
        await new Promise((r) => requestAnimationFrame(r));
        const titleAfterReveal = view.querySelector('[data-bucket-key="slot:s1"] [data-part="slot-title-btn"]')?.textContent ?? '';

        // 4. Stale slot without peak metric still updates its Stale badge title when freshnessText changes.
        const stale1 = mkSnap(BASE, { updatedMs: BASE - 3_600_000, noMetrics: true });
        const stale2 = mkSnap(BASE + 120_000, { updatedMs: BASE - 3_600_000, noMetrics: true });
        view.snapshot = stale1;
        const sb1 = [...view.querySelectorAll('[data-bucket-key="slot:s1"] imp-badge')].find((b) => b.textContent?.trim() === 'Stale')?.title ?? '';
        view.snapshot = stale2;
        const sb2 = [...view.querySelectorAll('[data-bucket-key="slot:s1"] imp-badge')].find((b) => b.textContent?.trim() === 'Stale')?.title ?? '';
        const staleTitleUpdated = sb1.length > 0 && sb2.length > 0 && sb1 !== sb2;

        // 5. Detached snapshot does 0 createElement and flushes on reconnect.
        view.remove();
        const detSnap = mkSnap(BASE + 20_000, { name: 'slot-reconnected' });
        creates = 0; spy = true;
        view.snapshot = detSnap;
        spy = false;
        const detachedCreates = creates;
        pane.append(view);
        await new Promise((r) => requestAnimationFrame(r));
        const titleAfterReconnect = view.querySelector('[data-bucket-key="slot:s1"] [data-part="slot-title-btn"]')?.textContent ?? '';

        pane.remove();
        return {
          initAge, tickCreates, tickStringifies, samePanelOnTick, sameTabsOnTick, sameCardOnTick,
          tickedAge, tickedAgeTitle, metricStringifies, rebuiltOnMetric, hasOvlAfterMetric,
          hiddenCreates, hiddenStringifies, samePanelWhileHidden, titleWhileHidden, titleAfterReveal,
          detachedCreates, titleAfterReconnect, staleTitleUpdated,
        };
      } finally {
        document.createElement = origCreate;
        JSON.stringify = origStr;
        pane.remove();
      }
    `);
    assert.equal(res.initAge, '2m ago');
    assert.equal(res.tickCreates, 0, 'age-only ticks must allocate zero DOM elements');
    assert.equal(res.tickStringifies, 0, 'age-only ticks must invoke zero JSON.stringify');
    assert.equal(res.samePanelOnTick, true, 'slot panel identity preserved across age ticks');
    assert.equal(res.sameTabsOnTick, true, 'slot-window-tabs identity preserved across age ticks');
    assert.equal(res.sameCardOnTick, true, 'slot card identity preserved across age ticks');
    assert.equal(res.tickedAge, '2m 5s ago');
    assert.equal(res.tickedAgeTitle, 'Updated 2m 5s ago');
    assert.equal(res.metricStringifies, 0, 'slot rebuild must not invoke slotNodeSig JSON.stringify');
    assert.equal(res.rebuiltOnMetric, true, 'real metric/overload change must rebuild panel');
    assert.equal(res.hasOvlAfterMetric, true, 'overload badge rendered after rebuild');
    assert.equal(res.hiddenCreates, 0, 'hidden quota view must defer DOM creation');
    assert.equal(res.hiddenStringifies, 0, 'hidden quota view must not stringify');
    assert.equal(res.samePanelWhileHidden, true);
    assert.equal(res.titleWhileHidden, 'slot-alpha');
    assert.equal(res.titleAfterReveal, 'slot-hidden-5', 'deferred snapshot must flush on reveal');
    assert.equal(res.staleTitleUpdated, true, 'stale-only badge title must refresh when freshnessText changes');
    assert.equal(res.detachedCreates, 0, 'detached quota view must not create DOM');
    assert.equal(res.titleAfterReconnect, 'slot-reconnected', 'detached snapshot must flush on reconnect');
    assert.deepEqual(cdp.consoleErrors, []);
    assert.deepEqual(cdp.pageErrors, []);
  });

  it('task-343 (S5c): HTTP zero usage_events, single-flight pill+page, frame-0 peekPage SWR, 4-way 120ms quiet loading, gated Clear filters, scoped DOM wipe & CLS <= 0.01', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    try {
      // 1. 4-way empty/loading state (incl. reduced-motion 0-120ms quiet gate), gated Clear filters, & pre-seeded q.
      await cdp.setViewport(1440, 900, false);
      const states = await cdp.eval<{
        t0State: string;
        t0LoadingHidden: boolean;
        t0LoadingShown: boolean;
        t0StateCardHidden: boolean;
        t0ContentHidden: boolean;
        t0HasClear: boolean;
        t60LoadingHidden: boolean;
        t180LoadingHidden: boolean;
        t180LoadingShown: boolean;
        t180SkelOpacity: string;
        emptyState: string;
        emptyHasClear: boolean;
        emptyTabHidden: boolean;
        allExclLabel: string;
        allExclHasClear: boolean;
        filteredVisible: boolean;
        filteredLabel: string;
        afterClearRows: number;
        afterClearHidden: boolean;
        afterClearHasClear: boolean;
        seededSearchVal: string;
        seededRows: number;
      }>(`
        const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
        const raf = () => new Promise((r) => requestAnimationFrame(r));
        const prevMotion = document.documentElement.getAttribute('data-motion');
        document.documentElement.setAttribute('data-motion', 'reduced');
        const host = document.createElement('div');
        document.body.append(host);
        try {
          const v = document.createElement('imp-models-quota-view');
          v.loading = true;
          host.append(v);
          const loadingEl = v.querySelector('[data-part="loading"]');
          const stateCard = v.querySelector(':scope > imp-state-card');
          const content = v.querySelector('[data-part="content"]');
          const tabEmpty = v.querySelector('[data-part="tab-empty"]');
          const t0State = v.dataset.state || '';
          const t0LoadingHidden = loadingEl.hidden;
          const t0LoadingShown = v.hasAttribute('data-loading-shown');
          const t0StateCardHidden = stateCard.hidden;
          const t0ContentHidden = content.hidden;
          const t0HasClear = /Clear filter/i.test(v.textContent || '');
          await sleep(60);
          const t60LoadingHidden = loadingEl.hidden;
          await sleep(120);
          await raf();
          const t180LoadingHidden = loadingEl.hidden;
          const t180LoadingShown = v.hasAttribute('data-loading-shown');
          const t180SkelOpacity = getComputedStyle(loadingEl.querySelector('imp-skeleton')).opacity;

          const NOW = 1_800_000_000_000;
          v.setData({ profiles: [], models: [] }, { nowMs: NOW });
          const emptyState = v.dataset.state || '';
          const emptyHasClear = /Clear filter/i.test(v.textContent || '');
          const emptyTabHidden = tabEmpty.hidden;

          v.scope = 'models';
          v.setData({
            profiles: [],
            models: [{ id: 'alpha:old', display_name: 'Alpha Old', provider: 'alpha', available: false, status: 'deprecated' }],
          }, { nowMs: NOW });
          const allExclLabel = v.querySelector('[data-part="tab-empty-label"]').textContent || '';
          const allExclHasClear = /Clear filter/i.test(v.textContent || '');

          const twoSlots = [
            { bucket_key: 'slot:alpha-one', bucket_id: 'alpha-one', display_name: 'Alpha One', provider: 'alpha', sharing_scope: 'shared_pool', updated_ms: NOW - 1000, meta: { poolKind: 'slot' } },
            { bucket_key: 'slot:alpha-two', bucket_id: 'alpha-two', display_name: 'Alpha Two', provider: 'alpha', sharing_scope: 'shared_pool', updated_ms: NOW - 1000, meta: { poolKind: 'slot' } },
          ];
          v.setData({ profiles: twoSlots, models: [] }, { nowMs: NOW });
          v.query = 'no-such-slot';
          const filteredVisible = !tabEmpty.hidden && !v.querySelector('[data-part="tab-empty-action"]').hidden;
          const filteredLabel = v.querySelector('[data-part="tab-empty-label"]').textContent || '';
          v.querySelector('[data-part="tab-empty-action"]').click();
          await raf();
          const afterClearRows = v.querySelectorAll('[data-part="slot-card"]').length;
          const afterClearHidden = tabEmpty.hidden;
          const afterClearHasClear = /Clear filter/i.test(v.textContent || '');

          const v2 = document.createElement('imp-models-quota-view');
          v2.query = 'Alpha Two';
          v2.setData({ profiles: twoSlots, models: [] }, { nowMs: NOW });
          host.replaceChildren(v2);
          const seededSearchVal = v2.querySelector('[data-part="search"]').value;
          const seededRows = v2.querySelectorAll('[data-part="slot-card"]').length;

          return {
            t0State, t0LoadingHidden, t0LoadingShown, t0StateCardHidden, t0ContentHidden, t0HasClear,
            t60LoadingHidden, t180LoadingHidden, t180LoadingShown, t180SkelOpacity,
            emptyState, emptyHasClear, emptyTabHidden,
            allExclLabel, allExclHasClear,
            filteredVisible, filteredLabel, afterClearRows, afterClearHidden, afterClearHasClear,
            seededSearchVal, seededRows,
          };
        } finally {
          host.remove();
          if (prevMotion === null) document.documentElement.removeAttribute('data-motion');
          else document.documentElement.setAttribute('data-motion', prevMotion);
        }
      `);
      assert.equal(states.t0State, 'loading');
      assert.equal(states.t0LoadingHidden, true, 'cold loading must stay quiet at 0ms');
      assert.equal(states.t0LoadingShown, false);
      assert.equal(states.t0StateCardHidden, true, 'cold loading must never flash empty card');
      assert.equal(states.t0ContentHidden, true);
      assert.equal(states.t0HasClear, false);
      assert.equal(states.t60LoadingHidden, true, 'cold loading must stay quiet at 60ms (<120ms)');
      assert.equal(states.t180LoadingHidden, false, 'cold loading must reveal skeleton past 120ms');
      assert.equal(states.t180LoadingShown, true);
      assert.equal(states.t180SkelOpacity, '1');
      assert.equal(states.emptyState, 'empty');
      assert.equal(states.emptyHasClear, false);
      assert.equal(states.emptyTabHidden, true);
      assert.equal(states.allExclLabel, 'Refresh');
      assert.equal(states.allExclHasClear, false);
      assert.equal(states.filteredVisible, true);
      assert.equal(states.filteredLabel, 'Clear filters');
      assert.equal(states.afterClearRows, 2);
      assert.equal(states.afterClearHidden, true);
      assert.equal(states.afterClearHasClear, false);
      assert.equal(states.seededSearchVal, 'Alpha Two');
      assert.equal(states.seededRows, 1);

      // 2. Per-viewport HTTP-mode zero usage_events, single-flight, peekPage SWR, CLS <= 0.01, 0px overflow & auth DOM wipe.
      const receipts: Record<string, Record<string, unknown>> = {};
      for (const [w, h] of [[1440, 900], [443, 862], [375, 812]] as const) {
        await cdp.setViewport(w, h, w < 768);
        const r = await cdp.eval<{
          usageReads: number;
          bootSummary: number;
          bootCatalog: number;
          reconnSummary: number;
          reconnCatalog: number;
          inspectSeries: number;
          maxInFlight: { summary: number; catalog: number; series: number };
          coldCls: number;
          standCls: number;
          warmCls: number;
          warmFrame0State: string;
          warmFrame0Cards: number;
          warmFlashes: number;
          warmSummary: number;
          warmCatalog: number;
          warmMountMs: number;
          switchMountMs: number;
          switchGets: number;
          ovSlots: number;
          ovModels: number;
          wipedLeak: boolean;
          wipedState: string;
        }>(`
          const { rawModelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
          const { createImpClient } = await import('@imp/core/host/client.js');
          const NOW = 1_800_000_000_000;
          const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
          const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const mkSlot = (i, mine) => ({
            bucket_key: 'slot:s' + i, bucket_id: 's' + i, display_name: 'SecretSlot ' + i,
            provider: 'router', surface: 'slot', pool_kind: 'slot', sharing_scope: 'shared_pool',
            updated_ms: NOW - 15_000, assigned_agents: 3, active_agents: 2, working_agents: 1,
            errors_429_tracked: true, health_signals: { errors_429_tracked: true, user_quota_429_count_1h: 0 },
            constraints: [{
              kind: 'shared_pool_guardrail', id: 'guardrail', pool_id: 's' + i, window_ms: 300_000,
              require_overload: true, endpoint_overloaded: false, volume_floor_met: true, would_trigger: false,
              sample_ts_ms: NOW - 15_000,
              axes: [
                { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: mine }, pool_total: { origin: 'reported', value: 20 }, share: { origin: 'reported', value: mine / 20 } },
                { axis: 'input_tps', limit_share: 0.25, min_floor: 5000, account_mine: { origin: 'reported', value: mine * 10000 }, pool_total: { origin: 'reported', value: 200000 }, share: { origin: 'reported', value: mine / 20 } },
                { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: mine * 800 }, pool_total: { origin: 'reported', value: 20000 }, share: { origin: 'reported', value: mine * 800 / 20000 } },
              ],
            }],
            meta: { slotId: 's' + i },
          });
          const profiles = [mkSlot(1, 1.2), mkSlot(2, 2.4), mkSlot(3, 0.6), mkSlot(4, 3.1)];
          const profilesV2 = [mkSlot(1, 1.8), mkSlot(2, 2.9), mkSlot(3, 0.9), mkSlot(4, 3.4)];
          const models = Array.from({ length: 290 }, (_, i) => ({
            id: 'privprov' + (i % 4) + ':model-' + i, provider: 'privprov' + (i % 4), display_name: 'Model ' + i,
            bucket_keys: ['slot:s' + ((i % 4) + 1)], available: true, status: 'live', in_config: i < 12, is_default: i === 0,
          }));
          const overlay = document.createElement('div');
          overlay.style.cssText = 'position:fixed;inset:0;z-index:999;display:flex;flex-direction:column;background:var(--imp-bg);';
          const top = document.createElement('div');
          top.style.cssText = 'display:flex;align-items:center;justify-content:flex-end;block-size:40px;flex:0 0 40px;padding-inline:8px;';
          const pane = document.createElement('div');
          pane.style.cssText = 'flex:1 1 auto;min-block-size:0;min-inline-size:0;overflow:hidden;';
          overlay.append(top, pane);
          document.body.append(overlay);
          const mkEnv = (warm, delayMs, inShell) => {
            if (inShell) overlay.dataset.widget = 'workbench.shell'; else delete overlay.dataset.widget;
            top.replaceChildren(); pane.replaceChildren();
            const tableReads = [];
            const gets = [];
            const inf = { summary: 0, catalog: 0, series: 0 };
            const maxInFlight = { summary: 0, catalog: 0, series: 0 };
            let curProfiles = profiles;
            const sync = signal({ storeId: 'default', phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, authRequired: false });
            const locals = new Map();
            const state = {
              sync,
              queryTable: (spec) => { tableReads.push(spec.table); return signal({ completeness: 'complete', items: [] }); },
              query: () => signal({ completeness: 'complete', items: [] }),
              row: () => signal(undefined),
              mutate: async () => ({}),
              local: (_s, k, fb) => { if (!locals.has(k)) locals.set(k, signal(fb)); return locals.get(k); },
            };
            const client = createImpClient({
              instanceId: 'inst_cdp',
              fetch: async (url, init) => {
                const kind = url.includes('/api/quota/summary') ? 'summary' : url.includes('/api/models/catalog') ? 'catalog' : 'series';
                gets.push(url);
                inf[kind]++; maxInFlight[kind] = Math.max(maxInFlight[kind], inf[kind]);
                try {
                  await new Promise((res, rej) => {
                    const tm = setTimeout(res, delayMs);
                    init?.signal?.addEventListener('abort', () => { clearTimeout(tm); rej(Object.assign(new Error('Aborted'), { name: 'AbortError' })); }, { once: true });
                  });
                  const body = kind === 'summary' ? { ok: true, default_model: 'privprov0:model-0', quota_profiles: curProfiles }
                    : kind === 'catalog' ? { models, default_model: 'privprov0:model-0' }
                    : { quota_snapshots: [], quota_profiles: [] };
                  return new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } });
                } finally {
                  inf[kind]--;
                }
              },
            });
            const l1 = new Map();
            if (warm) {
              l1.set('snap:quota_summary', { payload: { store_id: 'default', window: '5m', quota_profiles: profiles, models, default_model: 'privprov0:model-0' } });
            }
            const cache = {
              partition: { instanceId: 'inst_cdp', principalHash: 'c'.repeat(32), storeId: 'default', dbName: 'imp-ui-v2:inst_cdp:' + 'c'.repeat(32) + ':default' },
              peekPage: (k) => l1.get(k) ?? null,
              getPage: async (k) => { await sleep(15); return l1.get(k) ?? null; },
              putPage: async (inp) => { l1.set(inp['key'], { payload: inp['payload'] }); return true; },
              handleAuthRequired: async () => { l1.clear(); },
            };
            const qVer = signal(0), cVer = signal(0), ac = new AbortController();
            const theme = signal({ id: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false });
            const reg = createWidgetRegistry({ state, theme, dispatcher: createDispatcher(), allowFirstParty: true });
            return { tableReads, gets, maxInFlight, sync, client, cache, qVer, cVer, ac, reg, setProfiles: (p) => { curProfiles = p; } };
          };
          const watchCls = () => {
            let total = 0;
            const po = new PerformanceObserver((l) => {
              for (const e of l.getEntries()) {
                if (e.hadRecentInput) continue;
                const inOv = !e.sources?.length || e.sources.some((s) => !s.node || overlay.contains(s.node));
                if (inOv) total += e.value;
              }
            });
            po.observe({ type: 'layout-shift', buffered: false });
            return () => { po.disconnect(); return +total.toFixed(5); };
          };
          const cnt = (arr, s) => arr.filter((u) => u.includes(s)).length;

          // Cold in-shell boot + burst + reconnect + inspect + overflow + auth DOM wipe.
          const e1 = mkEnv(false, 160, true);
          const stopCold = watchCls();
          rawModelsUi.registerModelsWidgets(e1.reg, {
            now: () => NOW, tickMs: 0, signal: e1.ac.signal, client: e1.client, offlineCache: e1.cache,
            quotaVersion: e1.qVer, catalogVersion: e1.cVer, getStoreId: () => 'default',
            reactiveMinIntervalMs: 150,
          });
          const mp1 = await e1.reg.mount({ kind: 'models.quota_pill', paneId: 's5c-p1', root: top, signal: e1.ac.signal });
          const mv1 = await e1.reg.mount({ kind: 'models.quota', paneId: 's5c-v1', root: pane, params: { view: 'quota' }, signal: e1.ac.signal });
          for (let i = 0; i < 5; i++) {
            await sleep(20);
            e1.qVer.value++;
            if (i % 2 === 0) e1.cVer.value++;
          }
          await sleep(520);
          await raf2();
          const bootGets = [...e1.gets];
          e1.gets.length = 0;
          e1.sync.value = { ...e1.sync.peek(), phase: 'reconnecting' };
          await sleep(10);
          e1.sync.value = { ...e1.sync.peek(), phase: 'live' };
          e1.qVer.value++;
          e1.cVer.value++;
          await sleep(420);
          const reconnGets = [...e1.gets];
          const coldCls = stopCold();
          const v1 = pane.querySelector('imp-models-quota-view');
          const ovSlots = Math.max(overlay.scrollWidth - overlay.clientWidth, v1.scrollWidth - v1.clientWidth);
          e1.gets.length = 0;
          mv1.setParams({ view: 'quota', focus: 'slot:s1' });
          await sleep(220);
          const inspectSeries = cnt(e1.gets, 'usage/series');
          mv1.setParams({ view: 'quota', tab: 'models' });
          await raf2();
          const ovModels = Math.max(overlay.scrollWidth - overlay.clientWidth, v1.scrollWidth - v1.clientWidth);
          // Auth wipe clears slot cards, model rows, hidden provider options, and closed drawer DOM (even while hidden).
          pane.hidden = true;
          e1.sync.value = { ...e1.sync.peek(), authRequired: true };
          const hiddenWipedText = (v1.textContent || '') + (v1.drawerElement?.textContent || '');
          pane.hidden = false;
          await raf2();
          const wipedState = v1.dataset.state || '';
          const wipedText = hiddenWipedText + (v1.textContent || '') + (v1.drawerElement?.textContent || '');
          const wipedLeak = /SecretSlot|privprov/.test(wipedText);
          mv1.unmount(); mp1.unmount(); e1.ac.abort();

          // Standalone cold CLS.
          const e2 = mkEnv(false, 160, false);
          const stopStand = watchCls();
          rawModelsUi.registerModelsWidgets(e2.reg, {
            now: () => NOW, tickMs: 0, signal: e2.ac.signal, client: e2.client, offlineCache: e2.cache, getStoreId: () => 'default',
          });
          const mv2 = await e2.reg.mount({ kind: 'models.quota', paneId: 's5c-v2', root: pane, params: { view: 'quota' }, signal: e2.ac.signal });
          await sleep(280);
          await raf2();
          const standCls = stopStand();
          mv2.unmount(); e2.ac.abort();

          // Warm peekPage open + SWR update + pill-settled revisit switch.
          const e3 = mkEnv(true, 60, true);
          e3.setProfiles(profilesV2);
          const stopWarm = watchCls();
          const viewStates = [];
          const mo = new MutationObserver((recs) => {
            for (const rec of recs) {
              if (rec.type === 'attributes' && rec.target.tagName === 'IMP-MODELS-QUOTA-VIEW') {
                viewStates.push(rec.target.getAttribute('data-state'));
              }
              if (rec.type === 'childList') {
                for (const n of rec.addedNodes) {
                  if (n.tagName === 'IMP-MODELS-QUOTA-VIEW') viewStates.push(n.dataset.state || '');
                }
              }
            }
          });
          mo.observe(pane, { childList: true, subtree: true, attributes: true, attributeFilter: ['data-state'] });
          rawModelsUi.registerModelsWidgets(e3.reg, {
            now: () => NOW, tickMs: 0, signal: e3.ac.signal, client: e3.client, offlineCache: e3.cache, getStoreId: () => 'default',
          });
          const mp3 = await e3.reg.mount({ kind: 'models.quota_pill', paneId: 's5c-p3', root: top, signal: e3.ac.signal });
          const t0 = performance.now();
          const mv3 = await e3.reg.mount({ kind: 'models.quota', paneId: 's5c-v3', root: pane, params: { view: 'quota' }, signal: e3.ac.signal });
          const warmMountMs = +(performance.now() - t0).toFixed(2);
          const v3 = pane.querySelector('imp-models-quota-view');
          const warmFrame0State = v3.dataset.state || '';
          const warmFrame0Cards = v3.querySelectorAll('[data-part="slot-card"]').length;
          await sleep(160);
          await raf2();
          const warmGets = [...e3.gets];
          const warmCls = stopWarm();
          mv3.unmount();
          e3.gets.length = 0;
          const ts0 = performance.now();
          const mv4 = await e3.reg.mount({ kind: 'models.quota', paneId: 's5c-v4', root: pane, params: { view: 'quota' }, signal: e3.ac.signal });
          const switchMountMs = +(performance.now() - ts0).toFixed(2);
          await raf2();
          mo.disconnect();
          const switchGets = e3.gets.length;
          const warmFlashes = viewStates.filter((s) => s === 'loading' || s === 'empty').length;
          const usageReads = [...e1.tableReads, ...e2.tableReads, ...e3.tableReads].filter((t) => t === 'usage_events').length;
          globalThis.__s5cCleanup = () => { mv4.unmount(); mp3.unmount(); e3.ac.abort(); overlay.remove(); delete globalThis.__s5cCleanup; };
          return {
            usageReads,
            bootSummary: cnt(bootGets, 'quota/summary'),
            bootCatalog: cnt(bootGets, 'models/catalog'),
            reconnSummary: cnt(reconnGets, 'quota/summary'),
            reconnCatalog: cnt(reconnGets, 'models/catalog'),
            inspectSeries,
            maxInFlight: e1.maxInFlight,
            coldCls, standCls, warmCls,
            warmFrame0State, warmFrame0Cards, warmFlashes,
            warmSummary: cnt(warmGets, 'quota/summary'),
            warmCatalog: cnt(warmGets, 'models/catalog'),
            warmMountMs, switchMountMs, switchGets,
            ovSlots, ovModels, wipedLeak, wipedState,
          };
        `);
        if (shotDir) {
          const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
          writeFileSync(join(shotDir, `s5c_quota_${w}x${h}.png`), Buffer.from(s.data, 'base64'));
        }
        await cdp.eval('globalThis.__s5cCleanup?.();');
        receipts[`${w}x${h}`] = r;
        assert.equal(r.usageReads, 0, `${w}x${h} usage_events reads`);
        assert.equal(r.bootSummary, 2, `${w}x${h} bootSummary (1 initial + 1 debounced burst trailing)`);
        assert.equal(r.bootCatalog, 2, `${w}x${h} bootCatalog (1 initial + 1 debounced burst trailing)`);
        assert.equal(r.reconnSummary, 1, `${w}x${h} reconnSummary`);
        assert.equal(r.reconnCatalog, 1, `${w}x${h} reconnCatalog`);
        assert.equal(r.inspectSeries, 1, `${w}x${h} inspectSeries`);
        assert.deepEqual(r.maxInFlight, { summary: 1, catalog: 1, series: 1 }, `${w}x${h} maxInFlight`);
        assert.ok(r.coldCls <= 0.01, `${w}x${h} coldCls=${r.coldCls}`);
        assert.ok(r.standCls <= 0.01, `${w}x${h} standCls=${r.standCls}`);
        assert.ok(r.warmCls <= 0.01, `${w}x${h} warmCls=${r.warmCls}`);
        assert.equal(r.warmFrame0State, 'ready', `${w}x${h} warmFrame0State`);
        assert.equal(r.warmFrame0Cards, 4, `${w}x${h} warmFrame0Cards`);
        assert.equal(r.warmFlashes, 0, `${w}x${h} warmFlashes`);
        assert.equal(r.warmSummary, 1, `${w}x${h} warmSummary`);
        assert.equal(r.warmCatalog, 1, `${w}x${h} warmCatalog`);
        assert.equal(r.switchGets, 0, `${w}x${h} switchGets`);
        assert.equal(r.ovSlots, 0, `${w}x${h} ovSlots`);
        assert.equal(r.ovModels, 0, `${w}x${h} ovModels`);
        assert.equal(r.wipedLeak, false, `${w}x${h} auth wipe leaked prior DOM text`);
        assert.ok(r.wipedState === 'offline' || r.wipedState === 'error', `${w}x${h} wipedState=${r.wipedState}`);
      }
      console.log(`S5C_CDP_RECEIPTS ${JSON.stringify(receipts)}`);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.eval('globalThis.__s5cCleanup?.();').catch(() => {});
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-365: 0ms default-model switch & in-place createWorkingToasts morph (ok+Undo, 500, 409 re-sync, E_TAINT_BLOCKED, offline, 401 & unmount)', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    await cdp.setViewport(1440, 900, false);
    try {
      const r = await cdp.eval<Record<string, unknown>>(`
        const { modelsUi, createWidgetRegistry, createDispatcher, signal } = globalThis.__test;
        const sleep = (ms) => new Promise((res) => setTimeout(res, ms));
        const mkDef = () => {
          let resolve, reject;
          const promise = new Promise((res, rej) => { resolve = res; reject = rej; });
          return { promise, resolve, reject };
        };
        const liveToasts = () => [...document.querySelectorAll('imp-toast')].filter((t) => !t.dismissed);
        const clearAllToasts = () => { for (const t of document.querySelectorAll('imp-toast')) { t.dismiss?.(); t.remove(); } };

        const topbar = document.getElementById('topbar');
        const main = document.getElementById('main');
        topbar.replaceChildren();
        main.replaceChildren();
        clearAllToasts();

        const NOW = 1_800_000_000_000;
        const themeSig = signal({ id: 'default', scheme: 'light', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: true, forcedColors: false });
        const syncSig = signal({ storeId: 'default', phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, authRequired: false });
        const localMap = new Map();
        const mkPool = (id, name) => ({
          bucket_key: 'slot:' + id, bucket_id: id, display_name: name, provider: 'alpha',
          pool_kind: 'slot', sharing_scope: 'shared_pool', updated_ms: NOW - 1000,
          constraints: [{ id: 'rpm', kind: 'rate_ceiling', window_ms: 60000, remaining_fraction: 0.8, as_of_ms: NOW - 1000 }],
        });
        let serverDefault = 'alpha:m1';
        let gets = 0;
        let hydrates = 0;
        const client = {
          baseUrl: '',
          instanceId: 'inst_t365_cdp',
          json: async (url) => {
            gets += 1;
            if (url.startsWith('/api/quota/summary')) {
              return { ok: true, default_model: serverDefault, quota_profiles: [mkPool('m1', 'M1'), mkPool('m2', 'M2'), mkPool('m3', 'M3')] };
            }
            if (url.startsWith('/api/models/catalog')) {
              return {
                default_model: serverDefault,
                models: [
                  { id: 'alpha:m1', display_name: 'Alpha One', provider: 'alpha', bucket_id: 'm1', available: true, status: 'live', is_default: serverDefault === 'alpha:m1' },
                  { id: 'alpha:m2', display_name: 'Alpha Two', provider: 'alpha', bucket_id: 'm2', available: true, status: 'live', is_default: serverDefault === 'alpha:m2' },
                  { id: 'alpha:m3', display_name: 'Alpha Three', provider: 'alpha', bucket_id: 'm3', available: true, status: 'live', is_default: serverDefault === 'alpha:m3' },
                ],
              };
            }
            return { quota_snapshots: [], quota_profiles: [] };
          },
        };
        const state = {
          sync: syncSig,
          queryTable: () => signal({ completeness: 'complete', items: [] }),
          query: () => signal({ completeness: 'complete', items: [] }),
          row: () => signal(undefined),
          local: (ns, k, init) => { const key = ns + ':' + k; if (!localMap.has(key)) localMap.set(key, signal(init)); return localMap.get(key); },
          mutate: async () => { throw new Error('unexpected mutate'); },
        };
        const persists = [];
        const ac = new AbortController();
        const viewAc = new AbortController();
        const dispatcher = createDispatcher();
        const reg = createWidgetRegistry({ state, theme: themeSig, dispatcher });
        modelsUi.registerModelsWidgets(reg, { now: () => NOW, tickMs: 0, signal: ac.signal, client, offlineCache: null, getStoreId: () => 'default' });
        const disposeWb = modelsUi.registerWorkbenchPlugin({
          client,
          document,
          dispatcher,
          state: { sync: syncSig },
          offlineCache: null,
          getStoreId: () => 'default',
          navigateView: () => {},
          hydrateSettings: async () => { hydrates += 1; },
          persistSetting: (_path, value, pOpts) => {
            const d = mkDef();
            persists.push({ value, reset: Boolean(pOpts?.reset), d });
            return d.promise;
          },
          registerPlugin: (c) => {
            for (const cmd of c.commands) dispatcher.registerCommand(null, cmd, ac.signal);
            return () => {};
          },
        });
        const mv = await reg.mount({ kind: 'models.quota', paneId: 't365-v', root: main, params: { view: 'quota', tab: 'slots' }, signal: viewAc.signal });
        await sleep(40);
        const view = main.querySelector('imp-models-quota-view');
        const btnText = () => view.drawerElement.querySelector('[data-part="set-default"]')?.textContent?.trim() ?? '';
        const btnDisabled = () => Boolean(view.drawerElement.querySelector('[data-part="set-default"]')?.disabled);

        // 1. Drawer click -> 0ms Active + working toast (info, duration 0) -> ok + Undo (same element) -> Undo works.
        view.inspectPool('slot:m2');
        await sleep(20);
        const beforeText = btnText();
        view.drawerElement.querySelector('[data-part="set-default"]').click();
        const wt1 = liveToasts()[0];
        const t0Ok = { text: btnText(), disabled: btnDisabled(), count: liveToasts().length, tone: wt1?.tone, dur: wt1?.duration, def: view.snapshot.defaultModel };
        serverDefault = 'alpha:m2';
        persists[0].d.resolve({ ok: true, prevModified: true, prevValue: 'alpha:m1' });
        await sleep(30);
        const settledOk = { same: liveToasts()[0] === wt1, count: liveToasts().length, tone: wt1.tone, msg: wt1.message, undo: wt1.undo, dur: wt1.duration, text: btnText() };
        wt1.querySelector('button[data-kind="undo"]').click();
        const undoT0Def = view.snapshot.defaultModel;
        const wtUndo = liveToasts()[0];
        serverDefault = 'alpha:m1';
        persists[1].d.resolve({ ok: true, prevModified: true, prevValue: 'alpha:m2' });
        await sleep(30);
        const undoSettled = { tone: wtUndo?.tone, def: view.snapshot.defaultModel, text: btnText(), undo: wtUndo?.undo };
        clearAllToasts();

        // 2. 500 failure -> rollback + danger morph on same element, readOnly stays false.
        view.drawerElement.querySelector('[data-part="set-default"]').click();
        const wt500 = liveToasts()[0];
        persists[2].d.resolve({ ok: false, status: 500, error: 'settings 500 failure' });
        await sleep(30);
        const after500 = { same: liveToasts()[0] === wt500, tone: wt500.tone, msg: wt500.message, text: btnText(), def: view.snapshot.defaultModel, ro: view.readOnly };
        clearAllToasts();

        // 3. 409 conflict -> rollback + warn morph + hydrateSettings + re-sync to server alpha:m3.
        const getsBefore409 = gets;
        view.drawerElement.querySelector('[data-part="set-default"]').click();
        const wt409 = liveToasts()[0];
        serverDefault = 'alpha:m3';
        persists[3].d.resolve({ ok: false, status: 409, code: 'E_CONFIG_CHANGED', error: 'config.toml changed on disk' });
        await sleep(40);
        const after409 = { same: liveToasts()[0] === wt409, tone: wt409.tone, msg: wt409.message, def: view.snapshot.defaultModel, hydrates, extraGets: gets - getsBefore409, text: btnText() };
        clearAllToasts();

        // 4. Direct models.set_default ({ notify: true }) -> 0ms overlay + working toast -> ok + Undo.
        const cmdP = dispatcher.dispatch('models.set_default', { model: 'alpha:m1', notify: true }, { manifest: modelsUi.MODELS_QUOTA_CAPABILITIES });
        const wtCmd = liveToasts()[0];
        const cmdT0 = { def: view.snapshot.defaultModel, tone: wtCmd?.tone, dur: wtCmd?.duration };
        serverDefault = 'alpha:m1';
        persists[4].d.resolve({ ok: true, prevModified: true, prevValue: 'alpha:m3' });
        await cmdP;
        await sleep(30);
        const cmdOk = { same: liveToasts()[0] === wtCmd, tone: wtCmd.tone, msg: wtCmd.message, undo: wtCmd.undo, def: view.snapshot.defaultModel };
        clearAllToasts();

        // 5. Offline gate -> E_OFFLINE_ONE_WAY warn toast, no overlay, no persist call.
        syncSig.value = { ...syncSig.peek(), phase: 'offline' };
        const pCountBeforeOff = persists.length;
        const offRes = await dispatcher.dispatch('models.set_default', { model: 'alpha:m2', notify: true }, { manifest: modelsUi.MODELS_QUOTA_CAPABILITIES });
        const offToast = liveToasts()[0];
        const afterOff = { code: offRes.ok ? 'ok' : offRes.code, tone: offToast?.tone, desc: offToast?.description, def: view.snapshot.defaultModel, leaked: persists.length - pCountBeforeOff };
        syncSig.value = { ...syncSig.peek(), phase: 'live' };
        clearAllToasts();

        // 6. E_TAINT_BLOCKED -> rollback + danger morph + readOnly clamp.
        view.dispatchEvent(new CustomEvent('imp-model-set-default', { detail: { modelId: 'alpha:m2', previousModelId: 'alpha:m1' } }));
        const wtTaint = liveToasts()[0];
        const taintT0Def = view.snapshot.defaultModel;
        persists[5].d.resolve({ ok: false, status: 403, code: 'E_TAINT_BLOCKED', error: 'tainted caller blocked' });
        await sleep(30);
        const afterTaint = { t0: taintT0Def, same: liveToasts()[0] === wtTaint, tone: wtTaint.tone, desc: wtTaint.description, def: view.snapshot.defaultModel, ro: view.readOnly };
        clearAllToasts();

        // 7. 401 dismisses persistent working toast & clears overlay.
        const p401 = dispatcher.dispatch('models.set_default', { model: 'alpha:m2', notify: true }, { manifest: modelsUi.MODELS_QUOTA_CAPABILITIES });
        const wt401 = liveToasts()[0];
        const was401Persistent = wt401?.duration === 0;
        persists[6].d.resolve({ ok: false, status: 401, code: 'auth_required', error: 'expired' });
        await p401;
        await sleep(20);
        const after401 = { was401Persistent, dismissed: wt401?.dismissed, live: liveToasts().length, def: view.snapshot.defaultModel };

        // 8. Unmount/abort dismisses persistent working toast.
        mv.unmount();
        viewAc.abort();
        disposeWb();
        ac.abort();
        const uAc = new AbortController();
        const uDef = mkDef();
        const uReg = createWidgetRegistry({
          state: { ...state, sync: signal({ storeId: 'default', phase: 'live', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, authRequired: false }) },
          theme: themeSig,
        });
        modelsUi.registerModelsWidgets(uReg, { now: () => NOW, tickMs: 0, signal: uAc.signal, onSetDefaultModel: () => uDef.promise });
        const umv = await uReg.mount({ kind: 'models.quota', paneId: 't365-u', root: main, signal: uAc.signal });
        const uView = main.querySelector('imp-models-quota-view');
        uView.dispatchEvent(new CustomEvent('imp-model-set-default', { detail: { modelId: 'alpha:m2', previousModelId: 'alpha:m1' } }));
        const unmountToast = liveToasts()[0];
        const uPersistent = unmountToast?.duration === 0;
        umv.unmount();
        uAc.abort();
        const uDismissed = unmountToast?.dismissed;
        uDef.reject(new Error('late 500'));
        await sleep(20);
        const afterUnmount = { uPersistent, uDismissed, live: liveToasts().length };
        clearAllToasts();
        return { beforeText, t0Ok, settledOk, undoT0Def, undoSettled, after500, after409, cmdT0, cmdOk, afterOff, afterTaint, after401, afterUnmount };
      `);
      assert.equal(r['beforeText'], 'Use default');
      assert.deepEqual(r['t0Ok'], { text: 'Active', disabled: true, count: 1, tone: 'info', dur: 0, def: 'alpha:m2' });
      assert.deepEqual(r['settledOk'], { same: true, count: 1, tone: 'ok', msg: 'Default model set to alpha:m2', undo: true, dur: 5000, text: 'Active' });
      assert.equal(r['undoT0Def'], 'alpha:m1');
      assert.deepEqual(r['undoSettled'], { tone: 'ok', def: 'alpha:m1', text: 'Use default', undo: false });
      assert.deepEqual(r['after500'], { same: true, tone: 'danger', msg: 'settings 500 failure', text: 'Use default', def: 'alpha:m1', ro: false });
      assert.deepEqual(r['after409'], { same: true, tone: 'warn', msg: 'config.toml changed on disk', def: 'alpha:m3', hydrates: 1, extraGets: 2, text: 'Use default' });
      assert.deepEqual(r['cmdT0'], { def: 'alpha:m1', tone: 'info', dur: 0 });
      assert.deepEqual(r['cmdOk'], { same: true, tone: 'ok', msg: 'Default model: alpha:m1', undo: true, def: 'alpha:m1' });
      assert.deepEqual(r['afterOff'], { code: 'E_OFFLINE_ONE_WAY', tone: 'warn', desc: 'E_OFFLINE_ONE_WAY', def: 'alpha:m1', leaked: 0 });
      assert.deepEqual(r['afterTaint'], { t0: 'alpha:m2', same: true, tone: 'danger', desc: 'E_TAINT_BLOCKED', def: 'alpha:m1', ro: true });
      assert.deepEqual(r['after401'], { was401Persistent: true, dismissed: true, live: 0, def: null });
      assert.deepEqual(r['afterUnmount'], { uPersistent: true, uDismissed: true, live: 0 });
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-fw-92d5572678062c64: centers visible quota dial readout (<=1px) standalone & in-shell across viewports, LTR/RTL, density/text-scale with 0px shift & CLS=0', async () => {
    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    try {
      await cdp.eval<void>(`
        const { modelsUi, setTheme, setUserPrefs } = globalThis.__test;
        modelsUi.defineModelsQuotaPill();
        const hrefs = [
          '/ui/theme/themes/terminal-one-dark.css',
          '/packages/workbench/ui/shell.css',
          '/packages/workbench/ui/topbar.css',
          '/packages/workbench/ui/bottombar.css',
        ];
        const links = await Promise.all(hrefs.map((href) => new Promise((res, rej) => {
          const l = document.createElement('link');
          l.rel = 'stylesheet';
          l.href = href;
          l.dataset.dialCenterTest = '1';
          l.addEventListener('load', () => res(l), { once: true });
          l.addEventListener('error', () => rej(new Error('failed to load ' + href)), { once: true });
          document.head.append(l);
        })));

        const root = document.createElement('div');
        root.id = 'dial-center-harness';
        root.style.cssText = 'position:fixed;inset:0;z-index:9999;background:var(--imp-bg);color:var(--imp-fg);display:flex;flex-direction:column;gap:12px;padding:8px;box-sizing:border-box;';
        document.body.append(root);

        const mkBtn = (id, label) => {
          const b = document.createElement('button');
          b.type = 'button';
          b.className = 'imp-wb-icon-btn';
          b.dataset.slotId = id;
          b.setAttribute('aria-label', label);
          const wrap = document.createElement('span');
          wrap.className = 'imp-wb-icon-wrap';
          const ic = document.createElement('imp-icon');
          ic.name = 'eye';
          ic.size = 'md';
          wrap.append(ic);
          const lbl = document.createElement('span');
          lbl.className = 'imp-wb-nav-label';
          lbl.dataset.part = 'nav-label';
          lbl.textContent = label;
          b.append(wrap, lbl);
          return b;
        };

        const mkSlotPill = (nav) => {
          const host = document.createElement('div');
          host.className = 'imp-wb-slot-host';
          host.dataset.slotHost = 'quota';
          host.dataset.plugin = 'models';
          host.dataset.navPage = 'true';
          host.dataset.navWidget = 'models.quota_pill';
          host.dataset.active = 'true';
          const pill = document.createElement('imp-models-quota-pill');
          pill.dataset.widget = 'models.quota_pill';
          nav.append(host);
          host.append(pill);
          const btn = pill.triggerElement;
          btn.dataset.slotId = 'quota';
          btn.dataset.plugin = 'models';
          btn.dataset.navWidget = 'models.quota_pill';
          btn.dataset.active = 'true';
          btn.setAttribute('aria-current', 'page');
          const lbl = document.createElement('span');
          lbl.className = 'imp-wb-nav-label';
          lbl.dataset.part = 'nav-label';
          lbl.setAttribute('aria-hidden', 'true');
          lbl.textContent = 'Quota';
          btn.append(lbl);
          return { host, pill, btn };
        };

        // Standalone pill
        const standaloneWrap = document.createElement('div');
        standaloneWrap.style.cssText = 'display:flex;align-items:center;gap:8px;';
        const standalonePill = document.createElement('imp-models-quota-pill');
        root.append(standaloneWrap);
        standaloneWrap.append(standalonePill);

        // Horizontal mobile #pane-bottombar (8 items matching mobile nav density)
        const paneBottom = document.createElement('div');
        paneBottom.id = 'pane-bottombar';
        paneBottom.dataset.slot = 'bottombar';
        const wbBottom = document.createElement('div');
        wbBottom.className = 'imp-wb-bottombar';
        wbBottom.dataset.navMode = 'bottom';
        const hNav = document.createElement('nav');
        hNav.className = 'imp-wb-nav';
        hNav.dataset.orientation = 'horizontal';
        hNav.dataset.widget = 'workbench.nav';
        wbBottom.append(hNav);
        paneBottom.append(wbBottom);
        root.append(paneBottom);
        const hPrev = mkBtn('views', 'Views');
        hNav.append(mkBtn('chat', 'Chat'), mkBtn('tasks', 'Tasks'), mkBtn('flywheel', 'Flywheel'), mkBtn('agents', 'Agents'), hPrev);
        const hSlot = mkSlotPill(hNav);
        const hNext = mkBtn('settings', 'Settings');
        hNav.append(hNext, mkBtn('customize', 'Customize'));

        // Vertical #pane-rail (toggled between collapsed and expanded)
        const paneRail = document.createElement('aside');
        paneRail.id = 'pane-rail';
        paneRail.dataset.slot = 'rail';
        paneRail.dataset.expanded = 'false';
        paneRail.style.cssText = 'align-self:flex-start;block-size:240px;';
        const vNav = document.createElement('nav');
        vNav.className = 'imp-wb-nav';
        vNav.dataset.orientation = 'vertical';
        vNav.dataset.expanded = 'false';
        vNav.dataset.widget = 'workbench.nav';
        paneRail.append(vNav);
        root.append(paneRail);
        const vPrev = mkBtn('views', 'Views');
        vNav.append(vPrev);
        const vSlot = mkSlotPill(vNav);
        const vNext = mkBtn('settings', 'Settings');
        vNav.append(vNext);

        const NOW = 1_800_000_000_000;
        const MIN = 60_000;
        const setReadout = (pill, pct) => {
          if (pct === null) {
            pill.setData({}, NOW);
            return;
          }
          const usage = pct * 10;
          pill.setData({
            profiles: [{
              bucket_key: 'slot:center',
              display_name: 'Center Slot',
              provider: 'router',
              updated_ms: NOW - MIN,
              meta: {
                poolKind: 'slot',
                metrics5m: [{
                  id: 'input_tps',
                  label: 'Input tok/s',
                  usage,
                  level: 1000,
                  unit: 'tok/s',
                  pool: 4000,
                  shareLimit: 0.25,
                  shareUsage: (pct / 100) * 0.25,
                  tsMs: NOW - MIN,
                }],
              },
            }],
          }, NOW);
        };

        const r2 = (n) => Math.round(n * 100) / 100;
        const textRect = (el) => {
          const rng = document.createRange();
          rng.selectNodeContents(el);
          return rng.getBoundingClientRect();
        };
        const measure = (pill) => {
          const stage = pill.querySelector('[data-part="dial-stage"]');
          const svg = pill.querySelector('[data-part="dial"]');
          const pct = pill.querySelector('[data-part="dial-pct"]');
          const num = pill.querySelector('[data-part="dial-pct-num"]');
          const sym = pill.querySelector('[data-part="dial-pct-sym"]');
          const st = stage.getBoundingClientRect();
          const sv = svg.getBoundingClientRect();
          const pr = pct.getBoundingClientRect();
          const nr = num.getBoundingClientRect();
          const symHidden = sym.hidden || getComputedStyle(sym).display === 'none';
          const sr = symHidden ? null : sym.getBoundingClientRect();
          const tnr = textRect(num);
          const tsr = symHidden ? null : textRect(sym);
          const uL = sr ? Math.min(nr.left, sr.left) : nr.left;
          const uR = sr ? Math.max(nr.right, sr.right) : nr.right;
          const uT = sr ? Math.min(nr.top, sr.top) : nr.top;
          const uB = sr ? Math.max(nr.bottom, sr.bottom) : nr.bottom;
          const tL = tsr ? Math.min(tnr.left, tsr.left) : tnr.left;
          const tR = tsr ? Math.max(tnr.right, tsr.right) : tnr.right;
          const tT = tsr ? Math.min(tnr.top, tsr.top) : tnr.top;
          const tB = tsr ? Math.max(tnr.bottom, tsr.bottom) : tnr.bottom;
          const scx = st.left + st.width / 2;
          const scy = st.top + st.height / 2;
          // 32px viewBox, r=14, stroke-width=2.1 -> inner clear diameter 25.9px (25.8px guard).
          const innerW = sv.width * (25.8 / 32);
          const pcs = getComputedStyle(pct);
          return {
            text: pct.textContent.trim(),
            symHidden,
            stageW: r2(st.width),
            stageH: r2(st.height),
            innerW: r2(innerW),
            pctW: r2(pr.width),
            spanW: r2(uR - uL),
            spanDx: r2((uL + uR) / 2 - scx),
            spanDy: r2((uT + uB) / 2 - scy),
            txtW: r2(tR - tL),
            txtDx: r2((tL + tR) / 2 - scx),
            txtDy: r2((tT + tB) / 2 - scy),
            svgDx: r2((sv.left + sv.width / 2) - scx),
            svgDy: r2((sv.top + sv.height / 2) - scy),
            symAfterNum: tsr ? tsr.left >= tnr.right - 0.05 : true,
            tabular: pcs.fontVariantNumeric.includes('tabular-nums'),
            fontSizePx: r2(parseFloat(pcs.fontSize) || 0),
          };
        };

        setTheme('terminal-one-dark');
        setUserPrefs({ scheme: 'dark', contrast: 'normal' });
        document.documentElement.dataset.theme = 'terminal-one-dark';
        document.documentElement.dataset.scheme = 'dark';
        document.documentElement.style.colorScheme = 'dark';

        globalThis.__dialCenter = {
          links, root, standalonePill, paneBottom, hSlot, hPrev, hNext,
          paneRail, vNav, vSlot, vPrev, vNext, setReadout, measure,
        };
      `);

      const cases: ReadonlyArray<readonly [number | null, string]> = [
        [null, '—'],
        [0, '0%'],
        [0.2, '<1%'],
        [5, '5%'],
        [9, '9%'],
        [10, '10%'],
        [99, '99%'],
        [100, '100%'],
      ];
      const viewports = [
        { width: 375, height: 812, mobile: true, modes: ['standalone', 'bottombar'] },
        { width: 443, height: 862, mobile: true, modes: ['standalone', 'bottombar'] },
        { width: 1024, height: 768, mobile: false, modes: ['standalone', 'rail-collapsed', 'rail-expanded'] },
        { width: 1440, height: 900, mobile: false, modes: ['standalone', 'rail-collapsed', 'rail-expanded'] },
      ] as const;

      interface DialRow {
        tag: string;
        expected: string;
        text: string;
        symHidden: boolean;
        stageW: number;
        stageH: number;
        innerW: number;
        pctW: number;
        spanW: number;
        spanDx: number;
        spanDy: number;
        txtW: number;
        txtDx: number;
        txtDy: number;
        svgDx: number;
        svgDy: number;
        symAfterNum: boolean;
        tabular: boolean;
        fontSizePx: number;
      }
      interface ShiftRow {
        tag: string;
        maxShiftPx: number;
        cls: number;
        sources: string[];
      }

      const failures: string[] = [];
      const checkRow = (r: DialRow, expectFont11 = false): void => {
        if (r.text !== r.expected) failures.push(`${r.tag}: text=${r.text} expected=${r.expected}`);
        if (r.symHidden !== (r.expected === '—')) failures.push(`${r.tag}: symHidden=${r.symHidden}`);
        if (Math.abs(r.spanDx) > 1 || Math.abs(r.spanDy) > 1) failures.push(`${r.tag}: span=(${r.spanDx},${r.spanDy})`);
        if (Math.abs(r.txtDx) > 1 || Math.abs(r.txtDy) > 1) failures.push(`${r.tag}: txt=(${r.txtDx},${r.txtDy})`);
        if (Math.abs(r.svgDx) > 0.5 || Math.abs(r.svgDy) > 0.5) failures.push(`${r.tag}: svg=(${r.svgDx},${r.svgDy})`);
        if (r.spanW > r.innerW || r.txtW > r.innerW || r.pctW > r.innerW) {
          failures.push(`${r.tag}: overflow spanW=${r.spanW} txtW=${r.txtW} pctW=${r.pctW} > innerW=${r.innerW}`);
        }
        if (!r.symAfterNum) failures.push(`${r.tag}: bidi scrambled (sym not after num)`);
        if (!r.tabular) failures.push(`${r.tag}: missing tabular-nums`);
        if (expectFont11 && Math.abs(r.fontSizePx - 11) > 0.05) failures.push(`${r.tag}: fontSizePx=${r.fontSizePx}`);
      };

      for (const vp of viewports) {
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: vp.width, height: vp.height, deviceScaleFactor: 2, mobile: vp.mobile,
        });
        await cdp.send('Emulation.setTouchEmulationEnabled', {
          enabled: vp.mobile, ...(vp.mobile ? { maxTouchPoints: 5 } : {}),
        });
        const res = await cdp.eval<{ rows: DialRow[]; shifts: ShiftRow[] }>(`
          const ctx = globalThis.__dialCenter;
          const cases = ${JSON.stringify(cases)};
          const modes = ${JSON.stringify(vp.modes)};
          const vpLabel = '${vp.width}x${vp.height}';
          const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const rectOf = (el) => {
            const r = el.getBoundingClientRect();
            return [r.left, r.top, r.width, r.height];
          };
          const rows = [];
          const shifts = [];
          ctx.paneBottom.hidden = !modes.includes('bottombar');
          ctx.paneRail.hidden = !modes.some((m) => m.startsWith('rail-'));
          for (const dir of ['ltr', 'rtl']) {
            if (dir === 'rtl') document.documentElement.setAttribute('dir', 'rtl');
            else document.documentElement.removeAttribute('dir');
            for (const mode of modes) {
              const expanded = mode === 'rail-expanded';
              ctx.paneRail.dataset.expanded = expanded ? 'true' : 'false';
              ctx.vNav.dataset.expanded = expanded ? 'true' : 'false';
              const target = mode === 'standalone'
                ? { pill: ctx.standalonePill, refs: [ctx.standalonePill.triggerElement, ctx.standalonePill.querySelector('[data-part="dial-stage"]')] }
                : mode === 'bottombar'
                  ? { pill: ctx.hSlot.pill, refs: [ctx.hSlot.host, ctx.hSlot.btn, ctx.hSlot.pill.querySelector('[data-part="dial-stage"]'), ctx.hPrev, ctx.hNext] }
                  : { pill: ctx.vSlot.pill, refs: [ctx.vSlot.host, ctx.vSlot.btn, ctx.vSlot.pill.querySelector('[data-part="dial-stage"]'), ctx.vPrev, ctx.vNext] };
              ctx.setReadout(target.pill, 0);
              await raf2();
              await new Promise((r) => setTimeout(r, 20));
              const baseRects = target.refs.map(rectOf);
              let maxShiftPx = 0;
              let cls = 0;
              const sources = [];
              const po = new PerformanceObserver((list) => {
                for (const e of list.getEntries()) {
                  if (!e.hadRecentInput) {
                    cls += e.value;
                    for (const s of e.sources || []) {
                      sources.push(s.node?.getAttribute?.('data-part') || s.node?.nodeName || 'unknown');
                    }
                  }
                }
              });
              po.observe({ type: 'layout-shift', buffered: false });
              for (const [pct, expected] of cases) {
                ctx.setReadout(target.pill, pct);
                await raf2();
                rows.push({ tag: vpLabel + ' ' + dir + ' ' + mode + ' ' + expected, expected, ...ctx.measure(target.pill) });
                target.refs.forEach((el, i) => {
                  const cur = rectOf(el);
                  for (let k = 0; k < 4; k++) maxShiftPx = Math.max(maxShiftPx, Math.abs(cur[k] - baseRects[i][k]));
                });
              }
              for (const pct of [0, 10, 100, 0]) {
                ctx.setReadout(target.pill, pct);
                await raf2();
                target.refs.forEach((el, i) => {
                  const cur = rectOf(el);
                  for (let k = 0; k < 4; k++) maxShiftPx = Math.max(maxShiftPx, Math.abs(cur[k] - baseRects[i][k]));
                });
              }
              await new Promise((r) => setTimeout(r, 20));
              for (const e of po.takeRecords()) {
                if (!e.hadRecentInput) cls += e.value;
              }
              po.disconnect();
              shifts.push({ tag: vpLabel + ' ' + dir + ' ' + mode, maxShiftPx: Math.round(maxShiftPx * 1000) / 1000, cls, sources });
            }
          }
          document.documentElement.removeAttribute('dir');
          return { rows, shifts };
        `);
        for (const r of res.rows) checkRow(r, true);
        for (const s of res.shifts) {
          if (s.maxShiftPx !== 0) failures.push(`${s.tag}: maxShiftPx=${s.maxShiftPx}`);
          if (s.cls !== 0) failures.push(`${s.tag}: cls=${s.cls} sources=${s.sources.join(',')}`);
        }
      }

      // Density & text-scale presets + default light theme at 443x862 (LTR & RTL).
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
      const scaleRows = await cdp.eval<DialRow[]>(`
        const ctx = globalThis.__dialCenter;
        const { setTheme, setUserPrefs } = globalThis.__test;
        const cases = ${JSON.stringify(cases)};
        const presets = [
          { d: 0.8, ts: 1, theme: 'terminal-one-dark', scheme: 'dark' },
          { d: 0.85, ts: 0.85, theme: 'terminal-one-dark', scheme: 'dark' },
          { d: 0.85, ts: 1, theme: 'terminal-one-dark', scheme: 'dark' },
          { d: 1, ts: 1.5, theme: 'terminal-one-dark', scheme: 'dark' },
          { d: 1, ts: 2, theme: 'terminal-one-dark', scheme: 'dark' },
          { d: 1.15, ts: 1, theme: 'default', scheme: 'light' },
          { d: 1.15, ts: 1.5, theme: 'default', scheme: 'light' },
          { d: 1.25, ts: 2, theme: 'terminal-one-dark', scheme: 'dark' },
        ];
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        ctx.paneBottom.hidden = false;
        ctx.paneRail.hidden = true;
        const out = [];
        for (const p of presets) {
          setTheme(p.theme);
          setUserPrefs({ scheme: p.scheme, contrast: 'normal' });
          document.documentElement.dataset.theme = p.theme;
          document.documentElement.dataset.scheme = p.scheme;
          document.documentElement.style.colorScheme = p.scheme;
          document.documentElement.style.setProperty('--imp-density', String(p.d));
          document.documentElement.style.setProperty('--imp-text-scale', String(p.ts));
          for (const dir of ['ltr', 'rtl']) {
            if (dir === 'rtl') document.documentElement.setAttribute('dir', 'rtl');
            else document.documentElement.removeAttribute('dir');
            for (const [pct, expected] of cases) {
              ctx.setReadout(ctx.hSlot.pill, pct);
              await raf2();
              out.push({ tag: 'd=' + p.d + ' ts=' + p.ts + ' ' + p.theme + ' ' + dir + ' ' + expected, expected, ...ctx.measure(ctx.hSlot.pill) });
            }
          }
        }
        return out;
      `);
      for (const r of scaleRows) checkRow(r, false);

      if (shotDir) {
        await cdp.eval(`
          const ctx = globalThis.__dialCenter;
          document.documentElement.removeAttribute('dir');
          document.documentElement.style.removeProperty('--imp-density');
          document.documentElement.style.removeProperty('--imp-text-scale');
          document.documentElement.dataset.theme = 'terminal-one-dark';
          document.documentElement.dataset.scheme = 'dark';
          document.documentElement.style.colorScheme = 'dark';
          ctx.setReadout(ctx.standalonePill, 0);
          ctx.setReadout(ctx.hSlot.pill, 0);
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
        writeFileSync(join(shotDir, 'dial_center_443x862.png'), Buffer.from(s.data, 'base64'));
      }

      assert.deepEqual(failures, [], `dial centering failures (${failures.length}):\n${failures.slice(0, 30).join('\n')}`);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.eval(`
        const ctx = globalThis.__dialCenter;
        const { setTheme, setUserPrefs } = globalThis.__test;
        if (ctx) {
          ctx.root.remove();
          for (const l of ctx.links) l.remove();
          delete globalThis.__dialCenter;
        }
        document.documentElement.removeAttribute('dir');
        document.documentElement.style.removeProperty('--imp-density');
        document.documentElement.style.removeProperty('--imp-text-scale');
        document.documentElement.style.colorScheme = '';
        setTheme('default');
        setUserPrefs({ scheme: 'light', contrast: 'normal' });
        document.documentElement.dataset.theme = 'default';
        document.documentElement.dataset.scheme = 'light';
      `).catch(() => {});
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-fw-15c64f614c06084a: shared-slot-only Quota, legacy tab=models normalization & interactive historical <imp-plot> across viewports/RTL/themes', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    try {
      await cdp.setViewport(1440, 900, false);
      const core = await cdp.eval<Record<string, unknown>>(`
        const { rawModelsUi, createWidgetRegistry, signal } = globalThis.__test;
        const NOW = 1_800_000_000_000;
        const MIN = 60_000;
        const HR = 3_600_000;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const mkSlot = (i, includeUnc = true) => ({
          bucket_key: 'slot:shared-slot-' + i,
          bucket_id: 'shared-slot-' + i,
          display_name: 'shared-slot-' + i,
          provider: 'router',
          surface: 'slot',
          pool_kind: 'slot',
          sharing_scope: 'shared_pool',
          updated_ms: NOW - 30_000,
          constraints: [{
            kind: 'shared_pool_guardrail', id: 'shared_guardrail', pool_id: 'shared-slot-' + i,
            window_ms: 300_000, sample_ts_ms: NOW - 30_000, require_overload: true,
            endpoint_overloaded: false, volume_floor_met: true, would_trigger: false,
            axes: [
              { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 0.3 * i }, pool_total: { origin: 'reported', value: 20 } },
              { axis: 'input_tps', limit_share: 0.25, min_floor: 25000, account_mine: { origin: 'reported', value: 12000 * i }, pool_total: { origin: 'reported', value: 400000 } },
              { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: 150 * i }, pool_total: { origin: 'reported', value: 12000 } },
            ],
          }],
          meta: {
            slot_id: 'shared-slot-' + i,
            guardrail_bounds: {
              status: 'ok', updated_ms: NOW - 30_000,
              bounds: { window_seconds: 300, max_qps: 1, max_qps_share: 0.25, max_input_tps: 25000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25 },
              series_24h: Array.from({ length: 72 }, (_, k) => ({
                ts_ms: NOW - (71 - k) * 5 * MIN,
                mine_qps: +(0.15 * i + 0.1 * Math.sin(k / 4 + i)).toFixed(3),
                endpoint_qps: 18 + (k % 5),
                mine_input_tps: Math.round((8000 + 3500 * Math.sin(k / 5 + i)) * i),
                endpoint_input_tps: 400000 + (k % 6) * 20000,
                ...(includeUnc ? { mine_uncached_input_tps: 900 * i + k * 20, endpoint_uncached_input_tps: 100000 } : {}),
                mine_output_tps: 100 * i + (k % 7) * 15,
                endpoint_output_tps: 12000,
              })),
            },
            slot_telemetry: {
              slot_id: 'shared-slot-' + i, status: 'ok',
              series_7d: Array.from({ length: 48 }, (_, k) => ({
                ts_ms: NOW - (47 - k) * HR,
                ...(k === 12 ? {} : {
                  user_requests: 400 * i,
                  user_tokens_in: 36000000 * i,
                  ...(includeUnc ? { user_tokens_uncached_in: 3600000 * i } : {}),
                  user_tokens_out: 360000 * i,
                }),
                pool_requests: 36000,
                pool_tokens_in: 1440000000,
                pool_orig_prefill_tokens: 1000000000,
                pool_cache_hit_tokens: 640000000,
                pool_tokens_out: 36000000,
              })),
            },
          },
        });
        const nonSlotProfiles = [
          {
            bucket_key: 'prov:prod:non-slot-shared', bucket_id: 'non-slot-shared', display_name: 'NonSlotSharedPool',
            provider: 'prov', surface: 'prod', pool_kind: 'model', sharing_scope: 'shared_pool', updated_ms: NOW - 30_000,
            constraints: [{ kind: 'rolling_budget', id: 'daily', window_ms: 86400000, unit: 'tokens', remaining_fraction: 0.6 }],
          },
          {
            bucket_key: 'prov:prod:non-slot-iso', bucket_id: 'non-slot-iso', display_name: 'NonSlotIsoPool',
            provider: 'prov', surface: 'prod', pool_kind: 'model', sharing_scope: 'isolated', updated_ms: NOW - 30_000,
            constraints: [{ kind: 'rate_limit', id: 'rpm', axes: [] }],
          },
        ];
        const mkInput = (includeUnc = true) => ({
          profiles: [mkSlot(1, includeUnc), mkSlot(2, includeUnc), mkSlot(3, includeUnc), mkSlot(4, includeUnc), ...nonSlotProfiles],
          models: [
            { id: 'router:slot-2-high', display_name: 'Slot 2 High', provider: 'router', available: true, status: 'live', meta: { slot_id: 'shared-slot-2', in_config: true } },
            { id: 'prov:other-model', display_name: 'NonSlotOtherModel', provider: 'prov', available: true, status: 'live', meta: { bucket_key: 'prov:prod:non-slot-shared' } },
          ],
          snapshots: [
            { bucket_key: 'slot:shared-slot-1', constraint_id: 'shared_guardrail', ts_ms: NOW - 20 * MIN, remaining_fraction: 0.85 },
            { bucket_key: 'slot:shared-slot-1', constraint_id: 'shared_guardrail', ts_ms: NOW - 10 * MIN, remaining_fraction: 0.82 },
          ],
        });

        const shell = document.createElement('div');
        shell.dataset.widget = 'workbench.shell';
        shell.style.cssText = 'position:fixed;inset:0;z-index:999;background:var(--imp-bg);display:flex;flex-direction:column;';
        const pane = document.createElement('div');
        pane.style.cssText = 'flex:1 1 auto;min-block-size:0;min-inline-size:0;overflow:hidden;';
        shell.append(pane);
        document.body.append(shell);
        const viewActions = [];
        const navs = [];
        const retries = [];
        shell.addEventListener('imp-workbench-view-actions', (e) => viewActions.push(e.detail));
        const view = document.createElement('imp-models-quota-view');
        view.addEventListener('imp-quota-navigate', (e) => navs.push(e.detail));
        view.addEventListener('imp-quota-history-request', (e) => retries.push(e.detail));
        pane.append(view);
        view.setData(mkInput(true), { nowMs: NOW, window: '5m' });
        await raf2();

        const cardKeys = [...view.querySelectorAll('[data-part="slot-card"]')].map((c) => c.dataset.bucketKey);
        const hasScopeTabs = Boolean(view.querySelector('[data-part="scope-tabs"]'));
        const hasModelsPanel = Boolean(view.querySelector('[data-part="models-panel-wrap"], [data-part="ep-row"]'));
        const leaksNonSlot = /NonSlotSharedPool|NonSlotIsoPool|NonSlotOtherModel/.test(view.textContent || '');
        const topbarTabs = viewActions.at(-1)?.tabs ?? null;
        const plot0 = view.querySelector('[data-part="slot-history-plot"]');
        const hist0 = view.querySelector('[data-part="slot-history"]');
        const dimLabels = [...view.querySelectorAll('[data-part="slot-history-dims"] [role="tab"]')].map((t) => t.textContent.trim());
        const plot0Title = plot0?.title ?? '';
        const plot0Gap = plot0?.marks?.[0]?.gapMs ?? null;
        const legendCount = plot0 ? plot0.querySelectorAll('.lg button[data-series]').length : 0;

        // Age tick preserves <imp-plot> identity with 0 createElement calls.
        const tickSnap = rawModelsUi.evaluateQuotaRisk(mkInput(true), { nowMs: NOW + 2000, window: '5m' });
        const origCreate = document.createElement;
        let tickCreates = 0;
        document.createElement = function (...a) { tickCreates++; return origCreate.apply(this, a); };
        try { view.snapshot = tickSnap; } finally { document.createElement = origCreate; }
        const samePlotOnTick = view.querySelector('[data-part="slot-history-plot"]') === plot0;

        // Switch metric, mode, slot, and window -> updates plot & emits URL params.
        const qpsTab = [...view.querySelectorAll('[data-part="slot-history-dims"] [role="tab"]')].find((t) => t.textContent.trim() === 'QPS');
        qpsTab?.click();
        await raf2();
        const qpsUrl = navs.at(-1)?.url ?? '';
        const modeSel = view.querySelector('[data-part="slot-history-mode"]');
        const modeVals = (modeSel?.options ?? []).map((o) => o.value);
        if (modeSel) { modeSel.value = 'mine'; modeSel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'mine' }, bubbles: true })); }
        const slotSel = view.querySelector('[data-part="slot-history-slot"]');
        if (slotSel) { slotSel.value = 'slot:shared-slot-2'; slotSel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'slot:shared-slot-2' }, bubbles: true })); }
        await raf2();
        const singleMineUrl = navs.at(-1)?.url ?? '';
        const singleMineMarks = plot0?.marks?.length ?? 0;

        // Switch to 7d & All slots & guardrail -> gapMs=5_400_000, missing hour omitted (4 * 47 = 188).
        view.applyRoute({ scope: 'shared-slot', window: '7d', metric: 'input_tps', series: 'guardrail', slot: '' });
        await raf2();
        const p7dGap = plot0?.marks?.[0]?.gapMs ?? null;
        const p7dPts = plot0?.marks?.[0]?.data?.t?.length ?? 0;
        const samePlotAfterSwitch = view.querySelector('[data-part="slot-history-plot"]') === plot0;

        // Pointer & keyboard scrubbing + legend toggle + accessible table toggle.
        const stg = plot0?.querySelector('.st');
        const tp = plot0?.querySelector('.tp');
        let kbTipShown = false, escTipHidden = false, ptrTipShown = false, legToggled = false, tblToggled = false;
        if (stg && tp) {
          const r = stg.getBoundingClientRect();
          stg.dispatchEvent(new PointerEvent('pointermove', { clientX: r.left + r.width * 0.6, clientY: r.top + r.height * 0.5, bubbles: true, pointerType: 'touch' }));
          ptrTipShown = !tp.hidden && (tp.textContent || '').trim().length > 0;
          stg.focus();
          stg.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
          kbTipShown = !tp.hidden;
          stg.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
          escTipHidden = tp.hidden;
        }
        const legBtns = () => [...(plot0?.querySelectorAll('.lg button[data-series]') ?? [])];
        if (legBtns().length >= 2) {
          const before = legBtns()[1].getAttribute('aria-pressed');
          legBtns()[0].click();
          const mid = legBtns()[1].getAttribute('aria-pressed');
          legBtns()[0].click();
          legToggled = before === 'true' && mid === 'false' && legBtns()[1].getAttribute('aria-pressed') === 'true';
        }
        const tblBtn = plot0?.querySelector('button[data-action="table"]');
        if (tblBtn) {
          tblBtn.click();
          const open = tblBtn.getAttribute('aria-expanded') === 'true';
          tblBtn.click();
          tblToggled = open && tblBtn.getAttribute('aria-expanded') === 'false';
        }

        // Legacy tab=models + filter query + Escape clear + non-matching Clear filters.
        view.applyRoute(rawModelsUi.parseQuotaRoute('?view=quota&tab=models&q=slot-2'));
        await raf2();
        const filteredCards = view.querySelectorAll('[data-part="slot-card"]').length;
        const searchEl = view.querySelector('[data-part="search"]');
        searchEl?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await raf2();
        const afterEscCards = view.querySelectorAll('[data-part="slot-card"]').length;
        view.query = 'no-such-slot';
        await raf2();
        const noMatchTitle = view.querySelector('[data-part="tab-empty"]')?.title ?? '';
        view.querySelector('[data-part="tab-empty-action"]')?.click();
        await raf2();

        // Slot drawer open & close unwind; non-slot inspect rejected.
        const nonSlotInspect = view.inspectPool('prov:prod:non-slot-shared');
        const slotInspect = view.inspectPool('slot:shared-slot-1');
        await raf2();
        const drawerOpened = Boolean(view.drawerElement?.open);
        view.drawerElement?.close();
        await raf2();

        // 0-point empty, loading, error+retry, offline, and 1-point states.
        const bareSlot = { ...mkSlot(1, false), meta: { slot_id: 'shared-slot-1' } };
        view.setData({ profiles: [bareSlot], models: [] }, { nowMs: NOW, window: '5m' });
        await raf2();
        const stEl = () => view.querySelector('[data-part="slot-history-state"]');
        const emptyState = { s: stEl()?.dataset.state, t: stEl()?.textContent?.trim() ?? '' };
        view.historyLoading = true;
        await raf2();
        const loadingState = stEl()?.dataset.state ?? '';
        view.historyLoading = false;
        view.historyError = 'History 503';
        await raf2();
        const errorState = stEl()?.dataset.state ?? '';
        retries.length = 0;
        view.querySelector('[data-part="slot-history-retry"]')?.click();
        const retryFired = retries.some((r) => r?.force === true);
        view.historyError = '';
        view.offline = true;
        await raf2();
        const offlineState = stEl()?.dataset.state ?? '';
        view.offline = false;
        await raf2();
        const beforeRemBody = view.querySelector('[data-part="slot-history-body"]').getBoundingClientRect();
        const beforeRemMode = view.querySelector('[data-part="slot-history-mode"]').getBoundingClientRect();
        view.setData({
          profiles: [bareSlot],
          snapshots: [{ bucket_key: 'slot:shared-slot-1', constraint_id: 'shared_guardrail', ts_ms: NOW - 10 * MIN, remaining_fraction: 0.9 }],
        }, { nowMs: NOW, window: '5m' });
        await raf2();
        const afterRemBody = view.querySelector('[data-part="slot-history-body"]').getBoundingClientRect();
        const afterRemMode = view.querySelector('[data-part="slot-history-mode"]').getBoundingClientRect();
        const remFallbackShift = {
          bodyDy: Math.abs(afterRemBody.top - beforeRemBody.top),
          modeDx: Math.abs(afterRemMode.right - beforeRemMode.right),
          modeDy: Math.abs(afterRemMode.top - beforeRemMode.top),
          dimsHidden: Boolean(view.querySelector('[data-part="slot-history-dims"]')?.hidden),
        };
        const singlePt = view.querySelector('[data-part="slot-history"]')?.hasAttribute('data-single-point') ?? false;

        // 0-slot workspace shows calm "No shared slots" state card.
        view.setData({ profiles: nonSlotProfiles, models: mkInput().models }, { nowMs: NOW, window: '5m' });
        await raf2();
        const zeroSlotTitle = view.querySelector('[data-part="tab-empty"]')?.title ?? '';
        const zeroSlotLeaks = /NonSlotSharedPool|NonSlotOtherModel/.test(view.textContent || '');

        // Restore full 4-slot 6h dataset for responsive/RTL/theme checks.
        view.setData(mkInput(true), { nowMs: NOW, window: '6h' });
        view.applyRoute({ scope: 'shared-slot', window: '6h', metric: 'input_tps', series: 'guardrail', slot: '' });
        await raf2();
        globalThis.__slotHistCtx = { shell, view };
        return {
          cardKeys, hasScopeTabs, hasModelsPanel, leaksNonSlot, topbarTabs,
          hasHist: Boolean(hist0), dimLabels, plot0Title, plot0Gap, legendCount,
          tickCreates, samePlotOnTick, qpsUrl, modeVals, singleMineUrl, singleMineMarks,
          p7dGap, p7dPts, samePlotAfterSwitch,
          ptrTipShown, kbTipShown, escTipHidden, legToggled, tblToggled,
          filteredCards, afterEscCards, noMatchTitle,
          nonSlotInspect, slotInspect, drawerOpened,
          emptyState, loadingState, errorState, retryFired, offlineState, singlePt, remFallbackShift,
          zeroSlotTitle, zeroSlotLeaks,
        };
      `);

      assert.deepEqual(core['cardKeys'], ['slot:shared-slot-1', 'slot:shared-slot-2', 'slot:shared-slot-3', 'slot:shared-slot-4']);
      assert.equal(core['hasScopeTabs'], false);
      assert.equal(core['hasModelsPanel'], false);
      assert.equal(core['leaksNonSlot'], false);
      assert.equal(core['topbarTabs'], null);
      assert.equal(core['hasHist'], true);
      assert.deepEqual(core['dimLabels'], ['QPS', 'Input', 'Uncached', 'Output', 'Total']);
      assert.match(String(core['plot0Title']), /1h · 5m bins/);
      assert.equal(core['plot0Gap'], 450_000);
      assert.equal(core['legendCount'], 4);
      assert.equal(core['tickCreates'], 0);
      assert.equal(core['samePlotOnTick'], true);
      assert.match(String(core['qpsUrl']), /metric=qps/);
      assert.deepEqual(core['modeVals'], ['guardrail', 'mine', 'pool', 'remaining']);
      assert.match(String(core['singleMineUrl']), /series=mine.*slot=slot%3Ashared-slot-2/);
      assert.equal(core['singleMineMarks'], 2);
      assert.equal(core['p7dGap'], 5_400_000);
      assert.equal(core['p7dPts'], 188);
      assert.equal(core['samePlotAfterSwitch'], true);
      assert.equal(core['ptrTipShown'], true);
      assert.equal(core['kbTipShown'], true);
      assert.equal(core['escTipHidden'], true);
      assert.equal(core['legToggled'], true);
      assert.equal(core['tblToggled'], true);
      assert.equal(core['filteredCards'], 1);
      assert.equal(core['afterEscCards'], 4);
      assert.equal(core['noMatchTitle'], 'No matching slots');
      assert.equal(core['nonSlotInspect'], false);
      assert.equal(core['slotInspect'], true);
      assert.equal(core['drawerOpened'], true);
      assert.equal((core['emptyState'] as { s: string; t: string }).s, 'empty');
      assert.match((core['emptyState'] as { s: string; t: string }).t, /—/);
      assert.equal(core['loadingState'], 'loading');
      assert.equal(core['errorState'], 'error');
      assert.equal(core['retryFired'], true);
      assert.equal(core['offlineState'], 'offline');
      assert.equal(core['singlePt'], true);
      const rfs = core['remFallbackShift'] as { bodyDy: number; modeDx: number; modeDy: number; dimsHidden: boolean };
      assert.equal(rfs.dimsHidden, true, 'Remaining % fallback hides metric dim tabs');
      assert.ok(rfs.bodyDy <= 1 && rfs.modeDx <= 1 && rfs.modeDy <= 1, `Remaining % fallback shifted header/body: ${JSON.stringify(rfs)}`);
      assert.equal(core['zeroSlotTitle'], 'No shared slots');
      assert.equal(core['zeroSlotLeaks'], false);

      for (const vp of [
        { w: 375, h: 812, mobile: true, theme: 'default', scheme: 'light', dir: 'ltr' },
        { w: 443, h: 862, mobile: true, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr' },
        { w: 443, h: 862, mobile: true, theme: 'default', scheme: 'light', dir: 'rtl' },
        { w: 1024, h: 768, mobile: false, theme: 'default', scheme: 'light', dir: 'ltr' },
        { w: 1440, h: 900, mobile: false, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr' },
      ] as const) {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: 2, mobile: vp.mobile });
        await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: vp.mobile });
        const geo = await cdp.eval<{ ov: number; plotW: number; plotH: number; smallHits: string[] }>(`
          const { setTheme } = globalThis.__test;
          const { view } = globalThis.__slotHistCtx;
          document.documentElement.setAttribute('dir', '${vp.dir}');
          setTheme({ theme: '${vp.theme}', scheme: '${vp.scheme}', contrast: 'normal' }, { persist: false });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const hist = view.querySelector('[data-part="slot-history"]');
          const plot = view.querySelector('[data-part="slot-history-plot"]');
          const pr = plot.getBoundingClientRect();
          const smallHits = [];
          if (${vp.mobile}) {
            for (const el of hist.querySelectorAll('[role="tab"], imp-select, button')) {
              if (el.hidden || el.closest('[hidden]')) continue;
              const r = el.getBoundingClientRect();
              if (r.width === 0 && r.height === 0) continue;
              if (r.width < 43.5 || r.height < 43.5) {
                smallHits.push((el.getAttribute('aria-label') || el.textContent || el.tagName).trim() + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
              }
            }
          }
          return {
            ov: Math.max(view.scrollWidth - view.clientWidth, document.documentElement.scrollWidth - window.innerWidth),
            plotW: Math.round(pr.width),
            plotH: Math.round(pr.height),
            smallHits,
          };
        `);
        const tag = `${vp.w}x${vp.h}_${vp.scheme}_${vp.dir}`;
        assert.ok(geo.ov <= 0, `${tag} overflow=${geo.ov}`);
        assert.ok(geo.plotW > 200 && geo.plotH >= 160, `${tag} plot=${geo.plotW}x${geo.plotH}`);
        assert.deepEqual(geo.smallHits, [], `${tag} small coarse hit targets`);
        if (shotDir && (tag === '443x862_dark_ltr' || tag === '1440x900_dark_ltr' || tag === '375x812_light_ltr')) {
          if (vp.mobile) {
            await cdp.eval(`globalThis.__slotHistCtx.view.querySelector('[data-part="slot-history"]').scrollIntoView({ block: 'end' }); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
          }
          const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
          writeFileSync(join(shotDir, `slot_hist_${tag}.png`), Buffer.from(s.data, 'base64'));
        }
      }
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.eval(`
        const { setTheme } = globalThis.__test;
        globalThis.__slotHistCtx?.shell?.remove();
        delete globalThis.__slotHistCtx;
        document.documentElement.removeAttribute('dir');
        setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' }, { persist: false });
      `).catch(() => {});
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-512: pins Quota main sections & nested detail drawer Shared-slot guardrail -> Metrics vs ceiling across 1440/443/375, LTR/RTL & light/dark', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    try {
      for (const vp of [
        { w: 1440, h: 900, mobile: false, dir: 'ltr', scheme: 'dark' },
        { w: 443, h: 862, mobile: true, dir: 'ltr', scheme: 'light' },
        { w: 375, h: 812, mobile: true, dir: 'rtl', scheme: 'dark' },
      ] as const) {
        await cdp.setViewport(vp.w, vp.h, vp.mobile);
        const res = await cdp.eval<{
          gStuck: string; gBg: string; gBorder: string;
          mStuck: string; mLevel: string;
          docOv: number; drOv: number;
        }>(`
          const { rawModelsUi, setTheme } = globalThis.__test;
          const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          document.documentElement.dir = ${JSON.stringify(vp.dir)};
          setTheme({ theme: 'default', scheme: ${JSON.stringify(vp.scheme)}, contrast: 'normal' }, { persist: false });
          const NOW = 1_800_000_000_000;
          const snap = rawModelsUi.evaluateQuotaRisk({
            profiles: [{
              bucket_key: 'slot:st-1', bucket_id: 'st-1', display_name: 'Sticky Slot 1',
              provider: 'router', surface: 'slot', pool_kind: 'slot', sharing_scope: 'shared_pool',
              updated_ms: NOW - 15_000,
              constraints: [{
                kind: 'shared_pool_guardrail', id: 'shared_guardrail', pool_id: 'st-1',
                window_ms: 300_000, sample_ts_ms: NOW - 15_000, require_overload: true,
                endpoint_overloaded: false, volume_floor_met: true, would_trigger: false,
                axes: [
                  { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 0.5 }, pool_total: { origin: 'reported', value: 20 } },
                  { axis: 'input_tps', limit_share: 0.25, min_floor: 25000, account_mine: { origin: 'reported', value: 15000 }, pool_total: { origin: 'reported', value: 400000 } },
                  { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: 200 }, pool_total: { origin: 'reported', value: 12000 } },
                ],
              }],
              meta: { slot_id: 'st-1', guardrail_bounds: { status: 'ok', updated_ms: NOW - 15_000, bounds: { window_seconds: 300, max_qps: 1, max_qps_share: 0.25, max_input_tps: 25000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25 } } },
            }],
            models: Array.from({ length: 12 }, (_, i) => ({ id: 'model-st-' + i, display_name: 'Sticky Model ' + i, provider: 'router', bucket_key: 'slot:st-1' })),
            nowMs: NOW,
          });
          const stage = document.createElement('div');
          stage.style.cssText = 'position:fixed;inset:0;display:flex;overflow:hidden;';
          const drw = document.createElement('imp-models-quota-drawer');
          stage.append(drw);
          document.body.append(stage);
          drw.inspect(snap, 'slot:st-1');
          await raf2();
          const sc = drw.querySelector('imp-drawer');
          const gSec = sc.querySelector('[data-guardrail-slot="st-1"]');
          const gHead = gSec.querySelector(':scope > [data-imp-sticky-head]');
          const mWrap = gSec.querySelector('[data-part="metrics-subsec"]');
          const mHead = mWrap.querySelector(':scope > [data-imp-sticky-head]');
          sc.scrollTop = Math.max(0, mWrap.offsetTop + 40);
          await raf2();
          const gCs = getComputedStyle(gHead);
          const out = {
            gStuck: gHead.dataset.impStickyStuck || '',
            gBg: gCs.backgroundColor,
            gBorder: gCs.borderBottomWidth,
            mStuck: mHead.dataset.impStickyStuck || '',
            mLevel: mHead.dataset.impStickyLevel || '',
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            drOv: sc.scrollWidth - sc.clientWidth,
          };
          stage.remove();
          return out;
        `);
        assert.equal(res.gStuck, 'true', `${vp.w}x${vp.h}: Shared-slot guardrail pins`);
        assert.notEqual(res.gBg, 'rgba(0, 0, 0, 0)', `${vp.w}x${vp.h}: opaque sticky bg`);
        assert.notEqual(res.gBorder, '0px', `${vp.w}x${vp.h}: stuck divider present`);
        assert.equal(res.mStuck, 'true', `${vp.w}x${vp.h}: nested Metrics vs ceiling pins`);
        assert.equal(res.mLevel, '2', `${vp.w}x${vp.h}: nested Metrics vs ceiling is L2`);
        assert.equal(res.docOv, 0, `${vp.w}x${vp.h}: 0px doc overflow`);
        assert.equal(res.drOv, 0, `${vp.w}x${vp.h}: 0px drawer overflow`);
      }
      // Mobile-docked (mobileDocked && !paneDocked) inside shell + iOS reserve-top: re-measures on inspect,
      // pool switch / in-place rerender, and close, and preserves folded ::before breadcrumb trail + reserve mask.
      await cdp.setViewport(443, 862, true);
      const md = await cdp.eval<{
        mobileDocked: string; paneDocked: string;
        gStuck: string; gTopDelta: number; gBg: string; viewBg: string; gMaskH: string;
        mStuck: string; mLevel: string; mTrail: string; mBeforeContent: string; mBeforePos: string; mAfterH: string;
        g2Stuck: string; g2RerenderStuck: string;
        closedDetailOpen: boolean; closedStackH: number;
        paneDockedBg: string; surface1: string; ov: number; hasTab: boolean;
      }>(`
        const { rawModelsUi, setTheme } = globalThis.__test;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r = document.documentElement;
        r.dir = 'ltr';
        r.dataset.impHost = 'ios';
        r.style.setProperty('--imp-reserve-top', '24px');
        setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' }, { persist: false });
        const NOW = 1_800_000_000_000;
        const mkProf = (id, name) => ({
          bucket_key: 'slot:' + id, bucket_id: id, display_name: name,
          provider: 'router', surface: 'slot', pool_kind: 'slot', sharing_scope: 'shared_pool',
          updated_ms: NOW - 15_000,
          constraints: [{
            kind: 'shared_pool_guardrail', id: 'shared_guardrail', pool_id: id,
            window_ms: 300_000, sample_ts_ms: NOW - 15_000, require_overload: true,
            endpoint_overloaded: false, volume_floor_met: true, would_trigger: false,
            axes: [
              { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 0.5 }, pool_total: { origin: 'reported', value: 20 } },
              { axis: 'input_tps', limit_share: 0.25, min_floor: 25000, account_mine: { origin: 'reported', value: 15000 }, pool_total: { origin: 'reported', value: 400000 } },
              { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: 200 }, pool_total: { origin: 'reported', value: 12000 } },
            ],
          }],
          meta: { slot_id: id, guardrail_bounds: { status: 'ok', updated_ms: NOW - 15_000, bounds: { window_seconds: 300, max_qps: 1, max_qps_share: 0.25, max_input_tps: 25000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25 } } },
        });
        const snap = rawModelsUi.evaluateQuotaRisk({
          profiles: [mkProf('st-1', 'Sticky Slot 1'), mkProf('st-2', 'Sticky Slot 2')],
          models: [
            ...Array.from({ length: 12 }, (_, i) => ({ id: 'm1-' + i, display_name: 'Model 1-' + i, provider: 'router', bucket_key: 'slot:st-1' })),
            ...Array.from({ length: 12 }, (_, i) => ({ id: 'm2-' + i, display_name: 'Model 2-' + i, provider: 'router', bucket_key: 'slot:st-2' })),
          ],
          nowMs: NOW,
        });
        const shell = document.createElement('div');
        shell.id = '__q-md-shell';
        shell.dataset.widget = 'workbench.shell';
        shell.style.cssText = 'position:fixed;inset:0;display:flex;overflow:hidden;';
        const main = document.createElement('div');
        main.dataset.slot = 'main';
        main.style.cssText = 'flex:1;min-inline-size:0;block-size:100%;display:flex;overflow:hidden;';
        const view = document.createElement('imp-models-quota-view');
        main.append(view);
        shell.append(main);
        document.body.append(shell);
        view.snapshot = snap;
        await raf2();

        const relTop = (el) => el.getBoundingClientRect().top - view.getBoundingClientRect().top + view.scrollTop;
        view.inspectPool('slot:st-1');
        const drw = view.drawerElement;
        const inner = drw.querySelector('imp-drawer');
        for (let i = 0; i < 40 && inner.dataset.state !== 'open'; i++) await new Promise((res) => setTimeout(res, 20));
        await raf2();

        const gSec = drw.querySelector('[data-guardrail-slot="st-1"]');
        const gHead = gSec.querySelector(':scope > [data-imp-sticky-head]');
        const mWrap = gSec.querySelector('[data-part="metrics-subsec"]');
        const mHead = mWrap.querySelector(':scope > [data-imp-sticky-head]');
        const pre = document.createElement('div'); pre.style.blockSize = '240px'; mWrap.before(pre);
        const pad = document.createElement('div'); pad.style.blockSize = '900px'; mWrap.append(pad);
        await raf2();

        view.scrollTop = Math.max(40, relTop(gSec) + 20);
        await raf2();
        const gStuck = gHead.dataset.impStickyStuck || '';
        const gTopDelta = Math.round(gHead.getBoundingClientRect().top - view.getBoundingClientRect().top);
        const gBg = getComputedStyle(gHead).backgroundColor;
        const viewBg = getComputedStyle(view).backgroundColor;
        const gMaskH = getComputedStyle(gHead, '::before').height;

        view.scrollTop = Math.max(40, relTop(mWrap) + 20);
        await raf2();
        const mStuck = mHead.dataset.impStickyStuck || '';
        const mLevel = mHead.dataset.impStickyLevel || '';
        const mTrail = mHead.dataset.impStickyTrail || '';
        const mBf = getComputedStyle(mHead, '::before');
        const mBeforeContent = mBf.content;
        const mBeforePos = mBf.position;
        const mAfterH = getComputedStyle(mHead, '::after').height;
        const ov = view.scrollWidth - view.clientWidth;

        // Switch pools while drawer stays open (drawer.show() is a no-op).
        view.inspectPool('slot:st-2');
        await raf2();
        const g2Sec = drw.querySelector('[data-guardrail-slot="st-2"]');
        const g2Head = g2Sec.querySelector(':scope > [data-imp-sticky-head]');
        const g2M = g2Sec.querySelector('[data-part="metrics-subsec"]');
        const p2 = document.createElement('div'); p2.style.blockSize = '240px'; g2M.before(p2);
        const p2b = document.createElement('div'); p2b.style.blockSize = '900px'; g2Sec.append(p2b);
        view.scrollTop = Math.max(40, relTop(g2Sec) + 20);
        await raf2();
        const g2Stuck = g2Head.dataset.impStickyStuck || '';

        // In-place drawer rerender (readOnly toggle) replaces drawer DOM without toggling open.
        drw.readOnly = true;
        await raf2();
        const g2rSec = drw.querySelector('[data-guardrail-slot="st-2"]');
        const g2rHead = g2rSec.querySelector(':scope > [data-imp-sticky-head]');
        const g2rM = g2rSec.querySelector('[data-part="metrics-subsec"]');
        const p3 = document.createElement('div'); p3.style.blockSize = '240px'; g2rM.before(p3);
        const p3b = document.createElement('div'); p3b.style.blockSize = '900px'; g2rSec.append(p3b);
        view.scrollTop = Math.max(40, relTop(g2rSec) + 20);
        await raf2();
        const g2RerenderStuck = g2rHead.dataset.impStickyStuck || '';

        // Close drawer -> detailOpen clears and main view re-measures.
        drw.close();
        await raf2();
        const closedDetailOpen = view.dataset.detailOpen === 'true';
        const closedStackH = Number.parseFloat(view.style.getPropertyValue('--_sticky-stack-h')) || 0;

        // Mobile pane-docked keeps --imp-surface-1 instead of --imp-surface-2.
        const pdShell = document.createElement('div');
        pdShell.dataset.widget = 'workbench.shell';
        pdShell.style.cssText = 'position:fixed;inset:0;display:flex;overflow:hidden;';
        const pdSlot = document.createElement('div');
        pdSlot.dataset.widgetSlot = 'models.quota_detail';
        pdSlot.style.cssText = 'flex:1;display:flex;background-color:var(--imp-surface-1);';
        const pdDrw = document.createElement('imp-models-quota-drawer');
        pdSlot.append(pdDrw); pdShell.append(pdSlot); document.body.append(pdShell);
        pdDrw.inspect(snap, 'slot:st-1');
        await raf2();
        const paneDockedBg = getComputedStyle(pdDrw.querySelector('.imp-section-sticky-head')).backgroundColor;
        const surface1 = getComputedStyle(pdSlot).backgroundColor;
        pdShell.remove();

        const tab = [...view.querySelectorAll('[data-part="slot-history-head"] [role="tab"][tabindex="0"], [data-part="slot-history-head"] button:not([disabled]):not([tabindex="-1"])')]
          .find((el) => el.getBoundingClientRect().width > 0 && el.getBoundingClientRect().height > 0) ?? null;
        if (tab) {
          tab.dataset.qFvTarget = '1';
          const s = document.createElement('button');
          s.id = '__q-fv-s';
          s.style.cssText = 'position:fixed;inset-inline-start:0;inset-block-start:0;inline-size:1px;block-size:1px;opacity:0;';
          const host = tab.parentElement?.tagName.includes('-') && tab.parentElement.firstElementChild === tab ? tab.parentElement : tab;
          host.before(s);
          s.focus({ preventScroll: true });
        }
        return {
          mobileDocked: drw.dataset.mobileDocked || '', paneDocked: drw.dataset.paneDocked || '',
          gStuck, gTopDelta, gBg, viewBg, gMaskH,
          mStuck, mLevel, mTrail, mBeforeContent, mBeforePos, mAfterH,
          g2Stuck, g2RerenderStuck, closedDetailOpen, closedStackH,
          paneDockedBg, surface1, ov, hasTab: Boolean(tab),
        };
      `);
      assert.equal(md.mobileDocked, 'true');
      assert.equal(md.paneDocked, 'false');
      assert.equal(md.gStuck, 'true', `mobile-docked gHead pins on inspectPool (${JSON.stringify(md)})`);
      assert.ok(Math.abs(md.gTopDelta - 24) <= 2, `mobile-docked iOS gHead pins at reserve-top 24px (got ${md.gTopDelta})`);
      assert.equal(md.gBg, md.viewBg, 'mobile-docked non-pane sticky bg matches --imp-surface-2');
      assert.equal(md.gMaskH, '24px', 'mobile-docked iOS L1 ::before reserve mask is 24px');
      assert.equal(md.mStuck, 'true', `mobile-docked nested Metrics vs ceiling pins (${JSON.stringify(md)})`);
      assert.equal(md.mLevel, '1', 'mobile-docked nested Metrics vs ceiling folds to L1');
      assert.equal(md.mTrail, 'Shared-slot guardrail');
      assert.ok(md.mBeforeContent.includes('\u203a'), `iOS folded ::before breadcrumb preserved (got ${md.mBeforeContent})`);
      assert.equal(md.mBeforePos, 'static', 'iOS mask must not override folded ::before position');
      assert.equal(md.mAfterH, '24px', 'iOS folded L1 keeps 24px reserve mask via ::after');
      assert.equal(md.g2Stuck, 'true', `mobile-docked re-measures on pool switch while open (${JSON.stringify(md)})`);
      assert.equal(md.g2RerenderStuck, 'true', `mobile-docked re-measures on in-place drawer rerender (${JSON.stringify(md)})`);
      assert.equal(md.closedDetailOpen, false, 'detailOpen cleared on close');
      assert.ok(md.closedStackH > 0, `main view sticky stack re-measured after close (got ${md.closedStackH})`);
      assert.equal(md.paneDockedBg, md.surface1, 'mobile pane-docked sticky bg keeps --imp-surface-1');
      assert.equal(md.ov, 0, 'mobile-docked iOS 0px overflow');
      assert.equal(md.hasTab, true, 'quota slot-history-head exposes a focusable tab/button');
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
      const fv = await cdp.eval<{ matches: boolean; oo: number; active: string; target: string }>(`
        document.getElementById('__q-fv-s')?.remove();
        const el = document.querySelector('[data-q-fv-target="1"]');
        if (el) delete el.dataset.qFvTarget;
        const ae = document.activeElement;
        return {
          matches: Boolean(el?.matches(':focus-visible')),
          oo: el ? Number.parseFloat(getComputedStyle(el).outlineOffset) : 99,
          active: ae ? ae.tagName + ':' + (ae.textContent || '').trim().slice(0, 20) : 'none',
          target: el ? el.tagName + ':' + el.getAttribute('tabindex') + ':' + (el.textContent || '').trim().slice(0, 20) : 'none',
        };
      `);
      assert.equal(fv.matches, true, `quota slot-history-head tab matches :focus-visible (${JSON.stringify(fv)})`);
      assert.ok(fv.oo <= 0, `quota slot-history-head tab outline-offset <= 0 (got ${fv.oo})`);
      await cdp.eval(`document.getElementById('__q-md-shell')?.remove();`);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.eval(`
        document.getElementById('__q-md-shell')?.remove();
        document.documentElement.removeAttribute('dir');
        delete document.documentElement.dataset.impHost;
        document.documentElement.style.removeProperty('--imp-reserve-top');
        globalThis.__test.setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' }, { persist: false });
      `).catch(() => {});
      await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('task-7191: renders decode-slot capacity, backing model/hardware, Slots plot overlay + tooltip, and drawer with zero overflow', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const saveShot = async (name: string) => {
      if (!shotDir) return;
      const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
      writeFileSync(join(shotDir, name), Buffer.from(s.data, 'base64'));
    };
    try {
      await cdp.setViewport(1440, 900, false);
      const res = await cdp.eval<Record<string, unknown>>(`
        const NOW = 1_800_000_000_000;
        const MIN = 60_000;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const note = 'Ours est. = fleet used × (our out+thought tok / pool generated tok).';
        const specs = [
          { i: 1, total: 512, used: 180, ours: 1.5, model: 'Atlas-S · 3-loop', hw: '1,024 XPU · 5:1:8 P:LR:D · zone-a', agents: 2 },
          { i: 2, total: 0, used: 0, ours: 0, model: 'unknown', hw: '0 XPU · 0:0:0 P:LR:D · scaled down', agents: 0 },
          { i: 3, total: 384, used: 326, ours: 8.4, model: 'Atlas-M · 2-loop', hw: '1,536 XPU · 6:2:10 P:LR:D · zone-b', agents: 4 },
          { i: 4, total: 608, used: 365, ours: 12.2, model: 'Atlas-L · 4-loop', hw: '2,432 XPU · 8:2:19 P:LR:D · zone-c', agents: 9 },
        ];
        const profiles = specs.map((s) => ({
          bucket_key: 'slot:shared-slot-' + s.i,
          bucket_id: 'shared-slot-' + s.i,
          display_name: 'shared-slot-' + s.i,
          provider: 'router',
          surface: 'slot',
          pool_kind: 'slot',
          sharing_scope: 'shared_pool',
          updated_ms: NOW - 30_000,
          active_agents: s.agents,
          constraints: [{
            kind: 'shared_pool_guardrail', id: 'shared_guardrail', pool_id: 'shared-slot-' + s.i,
            window_ms: 300_000, sample_ts_ms: NOW - 30_000, require_overload: true,
            endpoint_overloaded: false, volume_floor_met: true, would_trigger: false,
            axes: [
              { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 0.2 * s.i }, pool_total: { origin: 'reported', value: 20 } },
              { axis: 'input_tps', limit_share: 0.25, min_floor: 25000, account_mine: { origin: 'reported', value: 8000 * s.i }, pool_total: { origin: 'reported', value: 400000 } },
              { axis: 'output_tps', limit_share: 0.25, min_floor: 500, account_mine: { origin: 'reported', value: 200 * s.i }, pool_total: { origin: 'reported', value: 12000 } },
            ],
          }],
          meta: {
            slot_id: 'shared-slot-' + s.i,
            guardrail_bounds: {
              status: 'ok', updated_ms: NOW - 30_000, endpoint: '/pool/slot-' + s.i,
              bounds: { window_seconds: 300, max_qps: 1, max_qps_share: 0.25, max_input_tps: 25000, max_input_tps_share: 0.25, max_output_tps: 500, max_output_tps_share: 0.25 },
              latest: {
                ts_ms: NOW - 5 * MIN, mine_qps: 0.2 * s.i, endpoint_qps: 20,
                mine_input_tps: 8000 * s.i, endpoint_input_tps: 400000,
                mine_output_tps: 200 * s.i, endpoint_output_tps: 12000,
                capacity_slots_total: s.total, capacity_slots_used: s.used, capacity_slots_ours: s.ours,
              },
              series_24h: Array.from({ length: 12 }, (_, k) => ({
                ts_ms: NOW - (12 - k) * 5 * MIN,
                mine_qps: 0.2 * s.i, endpoint_qps: 20,
                mine_input_tps: 8000 * s.i, endpoint_input_tps: 400000,
                mine_output_tps: 200 * s.i, endpoint_output_tps: 12000,
                capacity_slots_total: s.total,
                capacity_slots_used: s.total === 0 ? 0 : Math.max(0, s.used - (11 - k) * 5),
                capacity_slots_ours: s.total === 0 ? 0 : +(Math.max(0, s.ours - (11 - k) * 0.2)).toFixed(1),
              })),
            },
            slot_telemetry: {
              slot_id: 'shared-slot-' + s.i,
              status: 'ok',
              backing_model: s.model,
              backing_model_detail: 'rev-' + s.i,
              backing_hardware: s.hw,
              backing_hardware_detail: 'detail-' + s.i,
              capacity_slots_note: note,
            },
          },
        }));

        const shell = document.createElement('div');
        shell.id = '__q-cap-shell';
        shell.dataset.widget = 'workbench.shell';
        shell.style.cssText = 'position:fixed;inset:0;z-index:999;background:var(--imp-bg);display:flex;flex-direction:column;';
        const pane = document.createElement('div');
        pane.style.cssText = 'flex:1 1 auto;min-block-size:0;min-inline-size:0;overflow:hidden;';
        shell.append(pane);
        document.body.append(shell);
        const view = document.createElement('imp-models-quota-view');
        const navs = [];
        view.addEventListener('imp-quota-navigate', (e) => navs.push(e.detail));
        pane.append(view);
        view.setData({ profiles }, { nowMs: NOW, window: '5m' });
        await raf2();

        const c2 = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-slot-2"]');
        const c3 = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-slot-3"]');
        const c4 = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-slot-4"]');
        const cards = {
          c2Val: c2?.querySelector('[data-part="slot-capacity-val"]')?.textContent,
          c2Pct: c2?.querySelector('[data-part="slot-capacity-pct"]')?.textContent,
          c3Tone: c3?.querySelector('[data-part="slot-capacity-row"]')?.dataset.tone,
          c4Model: c4?.querySelector('[data-part="slot-backing-model"]')?.textContent,
          c4Hw: c4?.querySelector('[data-part="slot-backing-hw"]')?.textContent,
          c4Val: c4?.querySelector('[data-part="slot-capacity-val"]')?.textContent,
          c4Pct: c4?.querySelector('[data-part="slot-capacity-pct"]')?.textContent,
          c4Tip: c4?.querySelector('[data-part="slot-capacity-row"]')?.title ?? '',
        };

        const slotsTab = [...view.querySelectorAll('[data-part="slot-history-dims"] [role="tab"]')].find((t) => t.textContent.trim() === 'Slots');
        slotsTab?.click();
        await raf2();
        const plot = view.querySelector('[data-part="slot-history-plot"]');
        const pctTitle = plot?.title ?? '';
        const slotsUrl = navs.at(-1)?.url ?? '';
        const modeSel = view.querySelector('[data-part="slot-history-mode"]');
        const modeLabels = (modeSel?.options ?? []).map((o) => o.label);

        if (modeSel) { modeSel.value = 'pool'; modeSel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'pool' }, bubbles: true })); }
        const slotSel = view.querySelector('[data-part="slot-history-slot"]');
        if (slotSel) { slotSel.value = 'slot:shared-slot-4'; slotSel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'slot:shared-slot-4' }, bubbles: true })); }
        await raf2();
        const rawTitle = plot?.title ?? '';
        const rawLegend = [...(plot?.querySelectorAll('.lg button[data-series]') ?? [])].map((b) => b.dataset.series);
        const noteText = view.querySelector('[data-part="slot-history-note"]')?.textContent ?? '';
        const canvas = plot?.querySelector('canvas');
        const cr = canvas?.getBoundingClientRect();
        return {
          cards, hasSlotsTab: Boolean(slotsTab), pctTitle, slotsUrl, modeLabels,
          rawTitle, rawLegend, noteText,
          hoverPt: cr ? { x: Math.round(cr.left + cr.width * 0.5), y: Math.round(cr.top + cr.height * 0.5) } : null,
        };
      `);
      assert.equal(res['hasSlotsTab'], true);
      const cards = res['cards'] as Record<string, string>;
      assert.equal(cards['c2Val'], '0 / 0 / 0');
      assert.equal(cards['c2Pct'], '0 slots');
      assert.equal(cards['c3Tone'], 'warn');
      assert.equal(cards['c4Model'], 'Atlas-L · 4-loop');
      assert.equal(cards['c4Hw'], '2,432 XPU · 8:2:19 P:LR:D · zone-c');
      assert.equal(cards['c4Val'], '12 / 365 / 608');
      assert.equal(cards['c4Pct'], '2.0% ours · 60.0% used');
      assert.match(cards['c4Tip']!, /9 active agents assigned/);
      assert.match(String(res['pctTitle']), /Decode slots % of total/);
      assert.match(String(res['slotsUrl']), /metric=capacity_slots/);
      assert.deepEqual(res['modeLabels'], ['% of total', 'Ours', 'Ours / used / total']);
      assert.match(String(res['rawTitle']), /shared-slot-4 · Decode slots/);
      assert.deepEqual(res['rawLegend'], ['Total slots', 'Fleet used', 'Ours (est.)']);
      assert.match(String(res['noteText']), /12 \/ 365 \/ 608/);

      const hp = res['hoverPt'] as { x: number; y: number } | null;
      assert.ok(hp, 'plot canvas rendered');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: hp.x, y: hp.y });
      const tipText = await cdp.eval<string>(`
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const tp = document.querySelector('#__q-cap-shell [data-part="slot-history-plot"] .tp');
        return tp && !tp.hidden ? (tp.textContent || '') : '';
      `);
      assert.match(tipText, /Total slots.*608/);
      assert.match(tipText, /Fleet used/);
      assert.match(tipText, /Ours \(est\.\)/);
      await saveShot('task-7191-1440.png');

      for (const [w, h, mobile] of [[1440, 900, false], [443, 862, true], [390, 844, true], [320, 700, true]] as const) {
        await cdp.setViewport(w, h, mobile);
        const ov = await cdp.eval<{ viewOv: number; maxCardOv: number }>(`
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const view = document.querySelector('#__q-cap-shell imp-models-quota-view');
          const viewOv = view ? view.scrollWidth - view.clientWidth : 0;
          const maxCardOv = Math.max(0, ...[...document.querySelectorAll('#__q-cap-shell [data-part="slot-card"]')].map((c) => c.scrollWidth - c.clientWidth));
          return { viewOv, maxCardOv };
        `);
        if (w === 390) await saveShot('task-7191-390.png');
        assert.ok(ov.viewOv <= 1, `view overflow at ${w}x${h}: ${ov.viewOv}px`);
        assert.ok(ov.maxCardOv <= 1, `slot-card overflow at ${w}x${h}: ${ov.maxCardOv}px`);
      }

      await cdp.setViewport(1440, 900, false);
      const drawer = await cdp.eval<{ text: string; tabs: string[] }>(`
        const view = document.querySelector('#__q-cap-shell imp-models-quota-view');
        view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-slot-4"] [data-part="slot-title-btn"]')?.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const dr = view.drawerElement;
        const text = dr?.textContent || '';
        const tabs = [...(dr?.querySelectorAll('[aria-label="Guardrail dimension"] [role="tab"]') ?? [])].map((t) => t.textContent.trim());
        dr?.close?.();
        return { text, tabs };
      `);
      assert.match(drawer.text, /Underlying model.*Atlas-L · 4-loop · rev-4/);
      assert.match(drawer.text, /Hardware.*2,432 XPU · 8:2:19 P:LR:D · zone-c · detail-4/);
      assert.match(drawer.text, /Decode slots.*12 \/ 365 \/ 608/);
      assert.ok(drawer.tabs.includes('Slots'), `drawer tabs include Slots: ${JSON.stringify(drawer.tabs)}`);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.eval(`document.getElementById('__q-cap-shell')?.remove();`).catch(() => {});
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('renders generic per-slot attached & active (10m) agent chips in light & dark mode with live updates and zero overflow', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const saveShot = async (name: string) => {
      if (!shotDir) return;
      const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
      writeFileSync(join(shotDir, name), Buffer.from(s.data, 'base64'));
    };
    const prevScheme = await cdp.eval<string>(`return document.documentElement.getAttribute('data-scheme') || 'light';`);
    try {
      await cdp.setViewport(1440, 900, false);
      const initial = await cdp.eval<Record<string, unknown>>(`
        const NOW = 1_800_000_000_000;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const mkProfile = (i, att) => ({
          bucket_key: 'slot:shared-slot-' + i,
          bucket_id: 'shared-slot-' + i,
          display_name: 'shared-slot-' + i,
          provider: 'router',
          surface: 'slot',
          pool_kind: 'slot',
          sharing_scope: 'shared_pool',
          updated_ms: NOW - 20_000,
          constraints: [{
            kind: 'shared_pool_guardrail', id: 'shared_guardrail', pool_id: 'shared-slot-' + i,
            window_ms: 300_000, sample_ts_ms: NOW - 20_000, require_overload: true,
            endpoint_overloaded: false, volume_floor_met: true, would_trigger: false,
            axes: [
              { axis: 'qps', limit_share: 0.25, min_floor: 1, account_mine: { origin: 'reported', value: 0.4 }, pool_total: { origin: 'reported', value: 20 } },
            ],
          }],
          meta: {
            slot_id: 'shared-slot-' + i,
            capacity_slots_total: 512,
            capacity_slots_used: 256,
            capacity_slots_ours: 8,
            ...(att !== undefined ? { agent_attachments: att } : {}),
          },
        });
        globalThis.__qAttMk = mkProfile;
        const profiles = [
          mkProfile(1, {
            attached_total: 9,
            active_10m_total: 6,
            by_source: [
              { source: 'scheduler', attached: 0, active_10m: 0 },
              { source: 'fleet', attached: 7, active_10m: 4 },
              { source: 'ide', attached: 1, active_10m: 0 },
              { source: 'cli', attached: 1, active_10m: 2 },
            ],
            updated_at_ms: NOW - 10_000,
          }),
          mkProfile(2, {
            attached_total: 0,
            active_10m_total: 1,
            by_source: [{ source: 'batch', attached: 0, active_10m: 1 }],
            updated_at_ms: NOW - 10_000,
          }),
          mkProfile(3, undefined),
        ];
        const shell = document.createElement('div');
        shell.id = '__q-att-shell';
        shell.dataset.widget = 'workbench.shell';
        shell.style.cssText = 'position:fixed;inset:0;z-index:999;background:var(--imp-bg);display:flex;flex-direction:column;';
        const pane = document.createElement('div');
        pane.style.cssText = 'flex:1 1 auto;min-block-size:0;min-inline-size:0;overflow:hidden;';
        shell.append(pane);
        document.body.append(shell);
        const view = document.createElement('imp-models-quota-view');
        pane.append(view);
        view.setData({ profiles }, { nowMs: NOW, window: '5m' });
        await raf2();

        const c1 = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-slot-1"]');
        const c2 = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-slot-2"]');
        const c3 = view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-slot-3"]');
        const chips = [...(c1?.querySelectorAll('[data-part="slot-agent-chip"]') ?? [])].map((el) => ({
          tag: el.tagName.toLowerCase(),
          source: el.getAttribute('data-source'),
          text: (el.textContent || '').trim(),
          tone: el.getAttribute('tone'),
          variant: el.getAttribute('variant') || '',
          dot: el.hasAttribute('dot'),
          aria: el.getAttribute('aria-label'),
          height: Math.round(el.getBoundingClientRect().height),
        }));
        return {
          c1Val: c1?.querySelector('[data-part="slot-agents-val"]')?.textContent,
          c1Tip: c1?.querySelector('[data-part="slot-agents-row"]')?.title ?? '',
          c2Val: c2?.querySelector('[data-part="slot-agents-val"]')?.textContent,
          c2ChipTone: c2?.querySelector('[data-part="slot-agent-chip"]')?.getAttribute('tone'),
          c3HasRow: Boolean(c3?.querySelector('[data-part="slot-agents-row"]')),
          chips,
        };
      `);
      assert.equal(initial['c1Val'], '9 attached · 6 active (10m)');
      assert.match(String(initial['c1Tip']), /Attached \(live, 5m expiry\): 9 · Active \(10m traffic\): 6/);
      assert.equal(initial['c2Val'], '0 attached · 1 active (10m)');
      assert.equal(initial['c2ChipTone'], 'accent');
      assert.equal(initial['c3HasRow'], false);
      const chips = initial['chips'] as Array<Record<string, unknown>>;
      assert.equal(chips.length, 4);
      assert.deepEqual(
        chips.map((c) => [c['tag'], c['source'], c['text'], c['tone'], c['variant'], c['dot']]),
        [
          ['imp-badge', 'scheduler', 'scheduler 0', 'neutral', 'outline', false],
          ['imp-badge', 'fleet', 'fleet 7', 'accent', '', true],
          ['imp-badge', 'ide', 'ide 1', 'neutral', '', false],
          ['imp-badge', 'cli', 'cli 1', 'accent', '', true],
        ],
      );
      for (const c of chips) {
        assert.ok(Number(c['height']) > 0 && Number(c['height']) <= 24, `chip height <= 24px: ${JSON.stringify(c)}`);
      }

      // Verify both light and dark schemes compute distinct token-driven colors and <= 1px overflow.
      const schemeColors: Record<string, string> = {};
      for (const scheme of ['light', 'dark'] as const) {
        await cdp.eval(`
          globalThis.__test?.setUserPrefs?.({ scheme: '${scheme}', contrast: 'normal' });
          document.documentElement.setAttribute('data-scheme', '${scheme}');
          document.documentElement.style.colorScheme = '${scheme}';
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        for (const [w, h, mobile] of [[1440, 900, false], [443, 862, true], [390, 844, true], [320, 700, true]] as const) {
          await cdp.setViewport(w, h, mobile);
          const check = await cdp.eval<{ viewOv: number; maxCardOv: number; valColor: string; chipCount: number }>(`
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            const view = document.querySelector('#__q-att-shell imp-models-quota-view');
            const val = view?.querySelector('[data-part="slot-agents-val"]');
            const viewOv = view ? view.scrollWidth - view.clientWidth : 0;
            const maxCardOv = Math.max(0, ...[...document.querySelectorAll('#__q-att-shell [data-part="slot-card"]')].map((c) => c.scrollWidth - c.clientWidth));
            return {
              viewOv,
              maxCardOv,
              valColor: val ? getComputedStyle(val).color : '',
              chipCount: view?.querySelectorAll('[data-part="slot-agent-chip"]').length ?? 0,
            };
          `);
          assert.equal(check.chipCount, 5);
          assert.ok(check.viewOv <= 1, `${scheme} view overflow at ${w}x${h}: ${check.viewOv}px`);
          assert.ok(check.maxCardOv <= 1, `${scheme} slot-card overflow at ${w}x${h}: ${check.maxCardOv}px`);
          if (w === 1440) {
            schemeColors[scheme] = check.valColor;
            await saveShot(`slot-agents-1440-${scheme}.png`);
          }
          if (w === 390 && scheme === 'light') await saveShot('slot-agents-390-light.png');
        }
      }
      assert.notEqual(schemeColors['light'], schemeColors['dark'], 'light and dark schemes must adapt foreground color');

      // Live update changes counts in place (signature-driven) and drawer displays per-source breakdown.
      await cdp.setViewport(1440, 900, false);
      const updated = await cdp.eval<{ val: string; drawerText: string }>(`
        const NOW = 1_800_000_000_000;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const view = document.querySelector('#__q-att-shell imp-models-quota-view');
        view.setData({
          profiles: [globalThis.__qAttMk(1, {
            attached_total: 4,
            active_10m_total: 2,
            by_source: [
              { source: 'fleet', attached: 3, active_10m: 2 },
              { source: 'cli', attached: 1, active_10m: 0 },
            ],
            updated_at_ms: NOW - 5_000,
          })],
        }, { nowMs: NOW, window: '5m' });
        await raf2();
        const val = view.querySelector('[data-part="slot-agents-val"]')?.textContent ?? '';
        view.querySelector('[data-part="slot-card"][data-bucket-key="slot:shared-slot-1"] [data-part="slot-title-btn"]')?.click();
        await raf2();
        const dr = view.drawerElement;
        const drawerText = dr?.textContent || '';
        dr?.close?.();
        return { val, drawerText };
      `);
      assert.equal(updated.val, '4 attached · 2 active (10m)');
      assert.match(updated.drawerText, /Attached agents.*4 attached · 2 active \(10m\) — fleet 3 \(2 active\) · cli 1 \(0 active\)/);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.eval(`
        delete globalThis.__qAttMk;
        document.getElementById('__q-att-shell')?.remove();
        globalThis.__test?.setUserPrefs?.({ scheme: '${prevScheme}', contrast: 'normal' });
        document.documentElement.setAttribute('data-scheme', '${prevScheme}');
        document.documentElement.style.colorScheme = '${prevScheme}';
      `).catch(() => {});
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });

  it('renders one-tab-per-provider quota pages (EC1-EC5) in light & dark, LTR & RTL at 1440x900, 443x862, and 375x812 with zero overflow', async () => {
    cdp.consoleErrors.length = 0;
    cdp.pageErrors.length = 0;
    const shotDir = process.env['QUOTA_SCREENSHOT_DIR'];
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const saveShot = async (name: string) => {
      if (!shotDir) return;
      const s = (await cdp.send('Page.captureScreenshot', { format: 'png' })) as { data: string };
      writeFileSync(join(shotDir, name), Buffer.from(s.data, 'base64'));
    };
    const prevScheme = await cdp.eval<string>(
      `return document.documentElement.getAttribute('data-scheme') || 'light';`,
    );
    try {
      await cdp.setViewport(1440, 900, false);
      const initial = await cdp.eval<{
        tabIds: string[];
        tabLabels: string[];
        activeTab: string;
        perTab: Record<string, { cardIds: string[]; values: string[]; meterCount: number; tabularOk: boolean; slotHidden: boolean; emptyHidden: boolean; unsafeLinks: number }>;
        navUrls: string[];
        refreshFired: boolean;
      }>(`
        const NOW = 1_800_000_000_000;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const mkProv = (id, name, report) => ({
          bucket_key: id + ':provider:quota',
          provider: id,
          surface: 'provider',
          bucket_id: 'quota',
          display_name: name,
          pool_kind: 'account',
          stale_after_ms: 600_000,
          updated_ms: NOW,
          meta: { provider_quota: { schema_version: 1, provider_id: id, display_name: name, ...report } },
        });
        const profiles = [
          mkProv('claude', 'Claude', {
            sort_order: 10, plan_label: 'Max', auth_label: 'OAuth',
            source_label: 'Claude OAuth usage API', status: 'ok',
            as_of_ms: NOW - 15_000, checked_at_ms: NOW - 15_000,
            buckets: [
              { id: 'five_hour', label: 'Current session', window_label: '5h', kind: 'percent_used', quoted_value: '42% used', used_fraction: 0.42, reset_at_ms: NOW + 7_800_000 },
              { id: 'seven_day', label: 'Weekly (all models)', window_label: '7d', kind: 'percent_used', quoted_value: '78% used', used_fraction: 0.78, reset_at_ms: NOW + 345_600_000 },
              { id: 'seven_day_sonnet', label: 'Weekly (Sonnet)', window_label: '7d', kind: 'percent_used', quoted_value: '19% used', used_fraction: 0.19, reset_at_ms: NOW + 345_600_000 },
              { id: 'extra_usage', label: 'Extra usage', window_label: 'Monthly', kind: 'credits', quoted_value: '$12.50 / $50.00', quoted_detail: '25% used', used_fraction: 0.25 },
            ],
          }),
          mkProv('codex', 'Codex', {
            sort_order: 20, plan_label: 'Pro', auth_label: 'ChatGPT OAuth',
            source_label: 'Codex usage API', status: 'ok',
            as_of_ms: NOW - 20_000, checked_at_ms: NOW - 20_000,
            buckets: [
              { id: 'primary', label: '5h limit', window_label: '5h', kind: 'percent_remaining', quoted_value: '80% left', quoted_detail: '20% used', used_fraction: 0.20, reset_at_ms: NOW + 10_800_000 },
              { id: 'secondary', label: 'Weekly limit', window_label: '7d', kind: 'percent_remaining', quoted_value: '35% left', quoted_detail: '65% used', used_fraction: 0.65, reset_at_ms: NOW + 432_000_000 },
              { id: 'credits', label: 'Credits', kind: 'credits', quoted_value: '142.5 credits' },
            ],
          }),
          mkProv('gemini', 'Gemini', {
            sort_order: 30, auth_label: 'CLI OAuth',
            source_label: 'Gemini quota', status: 'ok',
            as_of_ms: NOW - 25_000, checked_at_ms: NOW - 25_000,
            buckets: [
              { id: 'pro', label: 'gemini-2.5-pro', window_label: '24h', kind: 'percent_remaining', quoted_value: '64% remaining', quoted_detail: '640 requests', used_fraction: 0.36, reset_at_ms: NOW + 21_600_000 },
              { id: 'flash', label: 'gemini-2.5-flash', window_label: '24h', kind: 'percent_remaining', quoted_value: '95% remaining', used_fraction: 0.05, reset_at_ms: NOW + 21_600_000 },
            ],
          }),
          mkProv('agy', 'AGY', {
            sort_order: 40, auth_label: 'CLI login',
            source_label: 'AGY ACP /usage', status: 'ok',
            as_of_ms: NOW - 30_000, checked_at_ms: NOW - 30_000,
            buckets: [
              { id: 'core_5h', group: 'Core Models', label: '5-hour pool', kind: 'percent_remaining', quoted_value: '84% remaining', used_fraction: 0.16, reset_at_ms: NOW + 14_400_000 },
              { id: 'core_legacy', group: 'Core Models', label: 'Legacy model', kind: 'info', quoted_value: 'Disabled', disabled: true },
            ],
          }),
          mkProv('opencode', 'OpenCode', {
            sort_order: 50, auth_label: 'CLI login',
            source_label: 'OpenCode ACP', status: 'unsupported',
            status_message: 'OpenCode does not expose an ACP quota/status endpoint; check your upstream model provider quota.',
            checked_at_ms: NOW - 30_000, buckets: [],
          }),
          mkProv('custom-gateway', 'Custom Gateway', {
            sort_order: 60, plan_label: 'Team', auth_label: 'API key',
            source_label: 'Gateway headers', source_url: 'javascript:alert(1)',
            status: 'rate_limited',
            status_message: 'Rate limited (HTTP 429). Showing last known quota.',
            as_of_ms: NOW - 420_000, checked_at_ms: NOW - 10_000,
            buckets: [
              { id: 'rpm', label: 'Requests', window_label: '1m', kind: 'rate_limit', quoted_value: '80 / 1,000 RPM left', quoted_detail: '92% used', used_fraction: 0.92, meter_fraction: 0.08, reset_at_ms: NOW + 45_000 },
              { id: 'local', label: 'Observed today', kind: 'info', quoted_value: '18,400 tokens', is_local_usage: true },
            ],
          }),
        ];
        globalThis.__qProvProfiles = profiles;
        const shell = document.createElement('div');
        shell.id = '__q-prov-shell';
        shell.style.cssText = 'position:fixed;inset:0;z-index:999;background:var(--imp-bg);display:flex;flex-direction:column;';
        const pane = document.createElement('div');
        pane.style.cssText = 'flex:1 1 auto;min-block-size:0;min-inline-size:0;overflow:auto;';
        shell.append(pane);
        document.body.append(shell);
        const view = document.createElement('imp-models-quota-view');
        let refreshFired = false;
        const navUrls = [];
        view.addEventListener('imp-quota-refresh', () => { refreshFired = true; });
        view.addEventListener('imp-quota-navigate', (e) => { navUrls.push(e.detail.url); });
        pane.append(view);
        view.setData({ profiles }, { nowMs: NOW, window: '5m' });
        for (let i = 0; i < 60 && !view.querySelector('[data-part="provider-card"]'); i++) await raf2();
        view.querySelector('[data-part="refresh"]')?.click();
        await raf2();
        const tabsBar = view.querySelector('[data-part="provider-tabs"]');
        const tabIds = (tabsBar?.tabs ?? []).map((t) => t.id);
        const tabLabels = (tabsBar?.tabs ?? []).map((t) => t.label);
        const perTab = {};
        const captureCurrent = () => {
          const valEls = [...view.querySelectorAll('[data-part="provider-bucket-value"]')];
          return {
            cardIds: [...view.querySelectorAll('[data-part="provider-card"]')].map((c) => c.dataset.providerId),
            values: valEls.map((e) => e.textContent),
            meterCount: view.querySelectorAll('[data-part="provider-meter"]').length,
            tabularOk: valEls.length === 0 || valEls.every((e) => getComputedStyle(e).fontVariantNumeric.includes('tabular-nums')),
            slotHidden: Boolean(view.querySelector('[data-part="slot-panel-wrap"]')?.hidden),
            emptyHidden: Boolean(view.querySelector('[data-part="tab-empty"]')?.hidden),
            unsafeLinks: [...view.querySelectorAll('a[href]')].filter((a) => a.getAttribute('href')?.startsWith('javascript:')).length,
          };
        };
        for (const tid of tabIds) {
          const btn = [...view.querySelectorAll('[data-part="provider-tabs"] [role="tab"]')].find((b) => (b.dataset.tabId || b.getAttribute('data-tab') || '') === tid)
            ?? [...view.querySelectorAll('[data-part="provider-tabs"] [role="tab"]')][tabIds.indexOf(tid)];
          btn?.click();
          await raf2();
          perTab[tid] = captureCurrent();
        }
        view.querySelectorAll('[data-part="provider-tabs"] [role="tab"]')[0]?.click();
        await raf2();
        return {
          tabIds,
          tabLabels,
          activeTab: view.dataset.activeTab || '',
          perTab,
          navUrls,
          refreshFired,
        };
      `);
      assert.deepEqual(initial.tabIds, ['claude', 'codex', 'gemini', 'agy', 'opencode', 'custom-gateway']);
      assert.deepEqual(initial.tabLabels, ['Claude', 'Codex', 'Gemini', 'AGY', 'OpenCode', 'Custom Gateway']);
      assert.equal(initial.activeTab, 'claude');
      for (const tid of initial.tabIds) {
        assert.deepEqual(initial.perTab[tid]?.cardIds, [tid], `tab ${tid} renders only its own provider card`);
        assert.equal(initial.perTab[tid]?.tabularOk, true, `tab ${tid} values use tabular-nums`);
        assert.equal(initial.perTab[tid]?.slotHidden, true, `tab ${tid} hides shared-slot panel`);
        assert.equal(initial.perTab[tid]?.emptyHidden, true, `tab ${tid} hides empty state`);
        assert.equal(initial.perTab[tid]?.unsafeLinks, 0, `tab ${tid} strips javascript: links`);
      }
      assert.ok(initial.perTab['claude']?.values.includes('42% used'));
      assert.ok(initial.perTab['codex']?.values.includes('80% left'));
      assert.ok(initial.perTab['codex']?.values.includes('142.5 credits'));
      assert.ok(initial.perTab['gemini']?.values.includes('64% remaining'));
      assert.ok(initial.perTab['agy']?.values.includes('84% remaining'));
      assert.ok(initial.perTab['agy']?.values.includes('Disabled'));
      assert.ok(initial.perTab['custom-gateway']?.values.includes('80 / 1,000 RPM left'));
      const totalMeters = initial.tabIds.reduce((sum, id) => sum + (initial.perTab[id]?.meterCount ?? 0), 0);
      assert.equal(totalMeters, 10, 'only buckets with a bounded fraction render <imp-meter>');
      assert.ok(initial.navUrls.includes('?view=quota&tab=codex'), `tab switch emits ?view=quota&tab=<id>: ${initial.navUrls.join(', ')}`);
      assert.equal(initial.refreshFired, true);

      const schemeBg: Record<string, string> = {};
      for (const scheme of ['light', 'dark'] as const) {
        await cdp.eval(`
          globalThis.__test?.setUserPrefs?.({ scheme: '${scheme}', contrast: 'normal' });
          document.documentElement.setAttribute('data-scheme', '${scheme}');
          document.documentElement.style.colorScheme = '${scheme}';
        `);
        for (const dir of ['ltr', 'rtl'] as const) {
          await cdp.eval(`document.documentElement.setAttribute('dir', '${dir}');`);
          for (const [w, h, mobile] of [[1440, 900, false], [443, 862, true], [375, 812, true]] as const) {
            await cdp.setViewport(w, h, mobile);
            const check = await cdp.eval<{ viewOv: number; docOv: number; maxCardOv: number; cardBg: string; cols: number; tabBarW: number }>(`
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
              const view = document.querySelector('#__q-prov-shell imp-models-quota-view');
              const card = view?.querySelector('[data-part="provider-card"]');
              const grid = view?.querySelector('[data-part="provider-grid"]');
              const tb = view?.querySelector('[data-part="provider-tabs"]');
              const viewOv = view ? view.scrollWidth - view.clientWidth : 0;
              const docOv = document.documentElement.scrollWidth - document.documentElement.clientWidth;
              const maxCardOv = Math.max(0, ...[...document.querySelectorAll('#__q-prov-shell [data-part="provider-card"]')].map((c) => c.scrollWidth - c.clientWidth));
              const cols = grid ? getComputedStyle(grid).gridTemplateColumns.trim().split(/\\s+/).length : 0;
              return { viewOv, docOv, maxCardOv, cardBg: card ? getComputedStyle(card).backgroundColor : '', cols, tabBarW: Math.round(tb?.getBoundingClientRect().width ?? 0) };
            `);
            assert.ok(check.viewOv <= 0, `${scheme}/${dir} view overflow at ${w}x${h}: ${check.viewOv}px`);
            assert.ok(check.docOv <= 0, `${scheme}/${dir} doc overflow at ${w}x${h}: ${check.docOv}px`);
            assert.ok(check.maxCardOv <= 0, `${scheme}/${dir} card overflow at ${w}x${h}: ${check.maxCardOv}px`);
            assert.equal(check.cols, 1, `${scheme}/${dir} single-provider tab uses full-width 1-col layout at ${w}x${h}`);
            assert.ok(check.tabBarW > 0 && check.tabBarW <= w, `${scheme}/${dir} tabBarW at ${w}x${h}: ${check.tabBarW}px`);
            if (w === 1440 && dir === 'ltr') schemeBg[scheme] = check.cardBg;
            if (dir === 'ltr' || scheme === 'dark') {
              await saveShot(`provider-quota-${w}x${h}-${scheme}-${dir}.png`);
            }
          }
        }
      }
      await cdp.eval(`document.documentElement.setAttribute('dir', 'ltr');`);
      assert.notEqual(schemeBg['light'], schemeBg['dark'], 'light and dark card surfaces must differ');

      // Coexistence with shared-slot provider tab (`meta.quota_tab`) + custom provider WidgetRegistry tab:
      // switching to the shared-slot tab shows ONLY its slot cards; switching to custom widget mounts it.
      await cdp.setViewport(1440, 900, false);
      const coexist = await cdp.eval<{
        tabIds: string[];
        tabLabels: string[];
        claudeSlotVisible: boolean;
        poolSlotVisible: boolean;
        poolProvCount: number;
        customText: string;
        customTabUnmountedOnLeave: boolean;
        inShellTopbarTabs: string[];
      }>(`
        const NOW = 1_800_000_000_000;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const { createWidgetRegistry, signal } = globalThis.__test;
        const view = document.querySelector('#__q-prov-shell imp-models-quota-view');
        const emptyQ = signal({ items: [], completeness: 'complete' });
        const fakeState = {
          sync: signal({ phase: 'live', storeId: 'default' }),
          query: () => emptyQ,
          queryTable: () => emptyQ,
          mutate: async () => ({ ok: true }),
          local: (_s, _k, fb) => signal(fb),
        };
        const fakeTheme = signal({ id: 'default', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false });
        const reg = createWidgetRegistry({ state: fakeState, theme: fakeTheme, allowFirstParty: true });
        let aborted = false;
        reg.register({
          schemaVersion: 1,
          kind: 'acme.quota_tab',
          title: 'Acme Custom',
          mode: 'module',
          slot: 'models.quota.tab:acme',
          order: 70,
          capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
        }, {
          trust: 'first-party',
          factory: (root, ctx) => {
            const el = root.ownerDocument.createElement('div');
            el.dataset.part = 'acme-custom-page';
            el.textContent = 'Acme provider custom tab · tab=' + String(ctx.params.value.tab || '');
            root.replaceChildren(el);
            ctx.signal.addEventListener('abort', () => { aborted = true; }, { once: true });
          },
        });
        view.setTabRegistry(reg);
        view.setData({
          profiles: [
            ...globalThis.__qProvProfiles,
            {
              bucket_key: 'slot:shared-slot-1',
              bucket_id: 'shared-slot-1',
              provider: 'pool',
              display_name: 'Shared Slot 1',
              pool_kind: 'slot',
              sharing_scope: 'shared_pool',
              updated_ms: NOW,
              meta: {
                slot_id: 'shared-slot-1',
                quota_tab: { id: 'shared-pool', label: 'Shared Pool', sort_order: 150 },
                capacity_slots_total: 128,
                capacity_slots_used: 32,
                capacity_slots_ours: 4,
              },
            },
          ],
        }, { nowMs: NOW, window: '5m' });
        await raf2();
        const tabsBar = view.querySelector('[data-part="provider-tabs"]');
        const tabIds = (tabsBar?.tabs ?? []).map((t) => t.id);
        const tabLabels = (tabsBar?.tabs ?? []).map((t) => t.label);
        const claudeSlotVisible = !view.querySelector('[data-part="slot-panel-wrap"]')?.hidden;

        view.activeTab = 'shared-pool';
        await raf2();
        const poolSlotVisible = !view.querySelector('[data-part="slot-panel-wrap"]')?.hidden;
        const poolProvCount = view.querySelectorAll('[data-part="provider-card"]').length;

        view.activeTab = 'acme';
        for (let i = 0; i < 20 && !view.querySelector('[data-part="acme-custom-page"]'); i++) await raf2();
        const customText = view.querySelector('[data-part="acme-custom-page"]')?.textContent || '';

        view.activeTab = 'claude';
        await raf2();
        const customTabUnmountedOnLeave = aborted && !view.querySelector('[data-part="acme-custom-page"]');

        const shellHost = document.createElement('div');
        shellHost.dataset.widget = 'workbench.shell';
        const seen = [];
        shellHost.addEventListener('imp-workbench-view-actions', (e) => seen.push(e.detail));
        const sv = document.createElement('imp-models-quota-view');
        sv.setTabRegistry(reg);
        shellHost.append(sv);
        document.body.append(shellHost);
        sv.setData({ profiles: globalThis.__qProvProfiles }, { nowMs: NOW, window: '5m' });
        for (let i = 0; i < 30 && !(seen.at(-1)?.tabs?.items?.length); i++) await raf2();
        const inShellTopbarTabs = (seen.at(-1)?.tabs?.items ?? []).map((t) => t.id);
        shellHost.remove();
        return { tabIds, tabLabels, claudeSlotVisible, poolSlotVisible, poolProvCount, customText, customTabUnmountedOnLeave, inShellTopbarTabs };
      `);
      assert.deepEqual(coexist.tabIds, ['claude', 'codex', 'gemini', 'agy', 'opencode', 'custom-gateway', 'acme', 'shared-pool']);
      assert.ok(coexist.tabLabels.includes('Shared Pool'));
      assert.ok(coexist.tabLabels.includes('Acme Custom'));
      assert.equal(coexist.claudeSlotVisible, false, 'Claude tab must not stack shared slots below it');
      assert.equal(coexist.poolSlotVisible, true, 'Shared Pool tab shows shared-slot panel');
      assert.equal(coexist.poolProvCount, 0, 'Shared Pool tab must not show other providers');
      assert.equal(coexist.customText, 'Acme provider custom tab · tab=acme');
      assert.equal(coexist.customTabUnmountedOnLeave, true);
      assert.deepEqual(coexist.inShellTopbarTabs, ['claude', 'codex', 'gemini', 'agy', 'opencode', 'custom-gateway', 'acme']);

      // EC1-EC5 lifecycle: 0/1-tab zero chrome, deep-link hold & replace-normalize, tab-switch cleanup
      // (metric/series/slot/focus/model/drawer), focusModel/inspectPool owning-tab switch, two slot tabs,
      // lazy ensurePlugin + fallback, rapid-switch abort safety, setParams + tainted, async mount error card,
      // per-tab q filter + Escape + preserveDom + keyboard roving.
      const ec = await cdp.eval<{
        heldNavsWhileLoading: number;
        heldActiveAfterLoad: string;
        unknownReplace: { url: string; replace: boolean }[];
        protoReplace: { url: string; replace: boolean }[];
        legacySlotTab: string;
        defaultSlotTab: string;
        sseKeptTab: string;
        focusModelTab: string;
        focusPoolTab: string;
        twoSlotCardsA: string[];
        twoSlotCardsB: string[];
        leaveSlotUrl: string;
        leaveSlotCleared: boolean;
        slotActiveOnProv: boolean;
        slotActiveOnSlot: boolean;
        ensuredBeforeActivate: string[];
        ensuredAfterActivate: string[];
        lazyFallbackCard: string;
        mountCount: number;
        paramUpdates: string[];
        taintedAttr: string;
        rapidSwitchWinner: string;
        errCard: { hidden: boolean; kind: string; title: string };
        disabledDropped: boolean;
        qFilteredCount: number;
        qEmptyTitle: string;
        qTabsVisible: number;
        afterEscQuery: string;
        sameTabBtnOnTick: boolean;
        singleTabHidden: boolean;
        singleTopbarNull: boolean;
      }>(`
        const NOW = 1_800_000_000_000;
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const { createWidgetRegistry, signal } = globalThis.__test;
        const emptyQ = signal({ items: [], completeness: 'complete' });
        const fakeState = {
          sync: signal({ phase: 'live', storeId: 'default' }),
          query: () => emptyQ,
          queryTable: () => emptyQ,
          mutate: async () => ({ ok: true }),
          local: (_s, _k, fb) => signal(fb),
        };
        const fakeTheme = signal({ id: 'default', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false });
        const reg = createWidgetRegistry({ state: fakeState, theme: fakeTheme, allowFirstParty: true });
        let mountCount = 0;
        const paramUpdates = [];
        reg.register({
          schemaVersion: 1, kind: 'live.quota_tab', title: 'Live', mode: 'module',
          slot: 'models.quota.tab:live', order: 60, capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
        }, {
          trust: 'first-party',
          factory: (root, ctx) => {
            mountCount += 1;
            const el = root.ownerDocument.createElement('div');
            el.dataset.part = 'live-page';
            const sync = (p) => {
              const s = p.view + ':' + p.tab + ':' + p.window + ':' + p.q;
              paramUpdates.push(s);
              el.textContent = s;
            };
            sync(ctx.params.value);
            ctx.params.subscribe(sync);
            root.replaceChildren(el);
          },
        });
        let releaseSlow = null;
        reg.register({
          schemaVersion: 1, kind: 'slow.quota_tab', title: 'Slow', mode: 'module',
          slot: 'models.quota.tab:slow', order: 65, capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
        }, {
          trust: 'first-party',
          factory: async (root) => {
            await new Promise((r) => { releaseSlow = r; });
            const el = root.ownerDocument.createElement('div');
            el.dataset.part = 'slow-page';
            el.textContent = 'stale-slow';
            root.replaceChildren(el);
          },
        });
        reg.register({
          schemaVersion: 1, kind: 'broken.quota_tab', title: 'Broken', mode: 'module',
          slot: 'models.quota.tab:broken', order: 70, capabilities: { capabilities: ['ui.read'], reads: [], writes: [] },
        }, {
          trust: 'first-party',
          factory: async () => { await Promise.resolve(); throw new Error('boom'); },
        });
        const disabled = signal([]);
        const ensured = [];
        const host = {
          disabledPlugins: disabled,
          ensurePlugin: async (name) => { ensured.push(name); await Promise.resolve(); return false; },
        };

        const profiles = [
          {
            bucket_key: 'codex:provider:quota', provider: 'codex', surface: 'provider', bucket_id: 'quota',
            display_name: 'Codex', pool_kind: 'account', updated_ms: NOW,
            meta: {
              provider_quota: {
                schema_version: 1, provider_id: 'codex', display_name: 'Codex', sort_order: 10,
                status: 'ok', checked_at_ms: NOW,
                buckets: [
                  { id: 'c1', label: 'Primary 5h', kind: 'percent_remaining', quoted_value: '80% left', used_fraction: 0.2 },
                  { id: 'c2', label: 'Credits', kind: 'credits', quoted_value: '142.5 credits' },
                ],
              },
            },
          },
          {
            bucket_key: 'lazy:provider:quota', provider: 'lazy', surface: 'provider', bucket_id: 'quota',
            display_name: 'Lazy', pool_kind: 'account', updated_ms: NOW,
            meta: {
              quota_tab: { id: 'lazy-tab', label: 'Lazy Tab', sort_order: 20, widget: 'missing.quota_tab' },
              provider_quota: {
                schema_version: 1, provider_id: 'lazy', display_name: 'Lazy', sort_order: 20,
                status: 'ok', checked_at_ms: NOW,
                buckets: [{ id: 'l1', label: 'Fallback row', kind: 'info', quoted_value: 'OK' }],
              },
            },
          },
          {
            bucket_key: 'slot:a', bucket_id: 'a', provider: 'codex', surface: 'shared', display_name: 'Slot A',
            pool_kind: 'slot', sharing_scope: 'shared_pool', updated_ms: NOW,
            meta: { poolKind: 'slot', slot_id: 'a', quota_tab: { id: 'pool-a', label: 'Pool A', sort_order: 90 } },
          },
          {
            bucket_key: 'slot:b', bucket_id: 'b', provider: 'codex', surface: 'shared', display_name: 'Slot B',
            pool_kind: 'slot', sharing_scope: 'shared_pool', updated_ms: NOW,
            meta: { poolKind: 'slot', slot_id: 'b', quota_tab: { id: 'pool-b', label: 'Pool B', sort_order: 95 }, member_models: ['model-b'] },
          },
        ];
        const models = [{ id: 'model-b', provider: 'codex', display_name: 'Model B', bucket_id: 'b', available: true, meta: { bucket_key: 'slot:b', slot_id: 'b' } }];

        const wrap = document.createElement('div');
        document.body.append(wrap);
        const v = document.createElement('imp-models-quota-view');
        const navs = [];
        v.addEventListener('imp-quota-navigate', (e) => navs.push({ url: e.detail.url, replace: Boolean(e.detail.replace) }));
        v.setTabRegistry(reg, host);
        v.loading = true;
        v.activeTab = 'codex';
        wrap.append(v);
        await raf2();
        const heldNavsWhileLoading = navs.length;
        v.setData({ profiles, models }, { nowMs: NOW, window: '5m' });
        for (let i = 0; i < 40 && v.dataset.activeTab !== 'codex'; i++) await raf2();
        const heldActiveAfterLoad = v.dataset.activeTab || '';
        const slotActiveOnProv = v.isSlotTabActive;
        const ensuredBeforeActivate = [...ensured];

        // SSE update keeps explicit tab=codex.
        v.setData({ profiles, models }, { nowMs: NOW + 30_000, window: '5m' });
        await raf2();
        const sseKeptTab = v.dataset.activeTab || '';

        // Omitted tab defaults to primary shared-slot tab (pool-a) even though sort_order=90 > 10.
        v.applyRoute({ tab: '' });
        await raf2();
        const defaultSlotTab = v.dataset.activeTab || '';
        const slotActiveOnSlot = v.isSlotTabActive;
        const twoSlotCardsA = [...v.querySelectorAll('[data-part="slot-card"]')].map((e) => e.dataset.bucketKey);

        // Unknown & proto tabs replace-normalize once (no loop).
        navs.length = 0;
        v.applyRoute({ tab: 'no-such-provider' });
        await raf2(); await raf2();
        const unknownReplace = [...navs];
        navs.length = 0;
        v.applyRoute({ tab: '__proto__' });
        await raf2(); await raf2();
        const protoReplace = [...navs];

        // Legacy tab=models maps to primary slot tab pool-a.
        v.applyRoute({ tab: 'codex' });
        await raf2();
        v.applyRoute({ tab: 'models' });
        await raf2();
        const legacySlotTab = v.dataset.activeTab || '';

        // focusModel switches to pool-b; inspectPool switches to pool-a (also proves 2 slot tabs re-render).
        v.applyRoute({ tab: 'codex' });
        await raf2();
        v.focusModel('model-b');
        await raf2();
        const focusModelTab = v.dataset.activeTab || '';
        const twoSlotCardsB = [...v.querySelectorAll('[data-part="slot-card"]')].map((e) => e.dataset.bucketKey);
        v.inspectPool('slot:a');
        await raf2();
        const focusPoolTab = v.dataset.activeTab || '';

        // Leaving a slot tab closes drawer and clears focus/pool/model/metric/series/slot.
        v.plotMetric = 'qps';
        v.plotSeries = 'mine';
        v.plotSlot = 'slot:a';
        navs.length = 0;
        const clickTab = (id) => {
          const idx = (v.querySelector('[data-part="provider-tabs"]')?.tabs ?? []).findIndex((t) => t.id === id);
          v.querySelectorAll('[data-part="provider-tabs"] [role="tab"]')[idx]?.click();
        };
        clickTab('codex');
        await raf2();
        const leaveSlotUrl = navs.at(-1)?.url || '';
        const leaveSlotCleared = !v.drawerElement?.open && v.plotMetric === 'input_tps' && v.plotSeries === 'guardrail' && v.plotSlot === '';

        // Per-tab q filtering + Escape unwind + preserveDom on age tick.
        const codexBtnBefore = v.querySelectorAll('[data-part="provider-tabs"] [role="tab"]')[0];
        v.setData({ profiles, models }, { nowMs: NOW + 60_000, window: '5m' });
        await raf2();
        const sameTabBtnOnTick = v.querySelectorAll('[data-part="provider-tabs"] [role="tab"]')[0] === codexBtnBefore;
        v.query = 'credits';
        await raf2();
        const qFilteredCount = v.querySelectorAll('[data-part="provider-bucket-value"]').length;
        v.query = 'zzz-nope';
        await raf2();
        const qEmptyTitle = v.querySelector('[data-part="tab-empty"]')?.title || '';
        const qTabsVisible = v.querySelectorAll('[data-part="provider-tabs"] [role="tab"]').length;
        v.querySelector('[data-part="search"]')?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await raf2();
        const afterEscQuery = v.query;

        // Lazy ensurePlugin runs only on activation; missing widget falls back to data-driven card.
        clickTab('lazy-tab');
        for (let i = 0; i < 20 && !v.querySelector('[data-part="provider-card"][data-provider-id="lazy"]'); i++) await raf2();
        const ensuredAfterActivate = [...ensured];
        const lazyFallbackCard = v.querySelector('[data-part="provider-card"]')?.dataset.providerId || '';

        // setParams + tainted preserve single mount; rapid switch prevents stale async mount clobbering.
        clickTab('live');
        for (let i = 0; i < 20 && !v.querySelector('[data-part="live-page"]'); i++) await raf2();
        v.query = 'abc';
        v.window = '1h';
        v.readOnly = true;
        await raf2();
        const taintedAttr = v.querySelector('[data-part="widget-panel-host"]')?.getAttribute('data-tainted') || '';
        const firstMountCount = mountCount;
        clickTab('slow');
        await raf2();
        clickTab('live');
        for (let i = 0; i < 20 && !v.querySelector('[data-part="live-page"]'); i++) await raf2();
        releaseSlow?.();
        await raf2();
        const rapidSwitchWinner = v.querySelector('[data-part="slow-page"]') ? 'slow' : (v.querySelector('[data-part="live-page"]') ? 'live' : 'none');

        // Async mount failure renders calm <imp-state-card kind="error">.
        clickTab('broken');
        for (let i = 0; i < 20 && v.querySelector('[data-part="tab-empty"]')?.hidden; i++) await raf2();
        const te = v.querySelector('[data-part="tab-empty"]');
        const errCard = { hidden: Boolean(te?.hidden), kind: te?.kind || '', title: te?.title || '' };

        // Reactive disabledPlugins drops active broken tab.
        disabled.value = ['broken', 'live', 'slow'];
        await raf2();
        const disabledDropped = !(v.querySelector('[data-part="provider-tabs"]')?.tabs ?? []).some((t) => t.id === 'broken');

        // 1-tab workspace hides standalone tab strip and emits tabs: null in-shell.
        v.setData({ profiles: [profiles[0]] }, { nowMs: NOW, window: '5m' });
        await raf2();
        const singleTabHidden = Boolean(v.querySelector('[data-part="provider-tabs"]')?.hidden);
        const sh = document.createElement('div');
        sh.dataset.widget = 'workbench.shell';
        const shSeen = [];
        sh.addEventListener('imp-workbench-view-actions', (e) => shSeen.push(e.detail));
        const sv = document.createElement('imp-models-quota-view');
        sh.append(sv);
        document.body.append(sh);
        sv.setData({ profiles: [profiles[0]] }, { nowMs: NOW, window: '5m' });
        for (let i = 0; i < 20 && !sv.querySelector('[data-part="provider-card"]'); i++) await raf2();
        const singleTopbarNull = shSeen.length > 0 && shSeen.at(-1)?.tabs === null;
        sh.remove();
        wrap.remove();

        return {
          heldNavsWhileLoading, heldActiveAfterLoad, unknownReplace, protoReplace, legacySlotTab,
          defaultSlotTab, sseKeptTab, focusModelTab, focusPoolTab, twoSlotCardsA, twoSlotCardsB,
          leaveSlotUrl, leaveSlotCleared, slotActiveOnProv, slotActiveOnSlot,
          ensuredBeforeActivate, ensuredAfterActivate, lazyFallbackCard,
          mountCount: firstMountCount, paramUpdates, taintedAttr, rapidSwitchWinner,
          errCard, disabledDropped, qFilteredCount, qEmptyTitle, qTabsVisible, afterEscQuery,
          sameTabBtnOnTick, singleTabHidden, singleTopbarNull,
        };
      `);
      assert.equal(ec.heldNavsWhileLoading, 0, 'must hold deep-linked tab while loading');
      assert.equal(ec.heldActiveAfterLoad, 'codex');
      assert.equal(ec.slotActiveOnProv, false);
      assert.equal(ec.slotActiveOnSlot, true);
      assert.equal(ec.sseKeptTab, 'codex');
      assert.equal(ec.defaultSlotTab, 'pool-a');
      assert.deepEqual(ec.unknownReplace, [{ url: '?view=quota&tab=pool-a', replace: true }]);
      assert.deepEqual(ec.protoReplace, [{ url: '?view=quota&tab=pool-a', replace: true }]);
      assert.equal(ec.legacySlotTab, 'pool-a');
      assert.equal(ec.focusModelTab, 'pool-b');
      assert.equal(ec.focusPoolTab, 'pool-a');
      assert.deepEqual(ec.twoSlotCardsA, ['slot:a']);
      assert.deepEqual(ec.twoSlotCardsB, ['slot:b']);
      assert.equal(ec.leaveSlotUrl, '?view=quota&tab=codex');
      assert.equal(ec.leaveSlotCleared, true);
      assert.deepEqual(ec.ensuredBeforeActivate, []);
      assert.deepEqual(ec.ensuredAfterActivate, ['missing']);
      assert.equal(ec.lazyFallbackCard, 'lazy');
      assert.equal(ec.mountCount, 1, 'q/window/readOnly updates must reuse mounted widget via setParams');
      assert.ok(ec.paramUpdates.includes('quota:live:5m:') && ec.paramUpdates.includes('quota:live:1h:abc'), JSON.stringify(ec.paramUpdates));
      assert.equal(ec.taintedAttr, 'true');
      assert.equal(ec.rapidSwitchWinner, 'live');
      assert.deepEqual(ec.errCard, { hidden: false, kind: 'error', title: 'Broken unavailable' });
      assert.equal(ec.disabledDropped, true);
      assert.equal(ec.qFilteredCount, 1);
      assert.equal(ec.qEmptyTitle, 'No matching quota');
      assert.equal(ec.qTabsVisible, 7);
      assert.equal(ec.afterEscQuery, '');
      assert.equal(ec.sameTabBtnOnTick, true);
      assert.equal(ec.singleTabHidden, true);
      assert.equal(ec.singleTopbarNull, true);
      assert.deepEqual(cdp.consoleErrors, []);
      assert.deepEqual(cdp.pageErrors, []);
    } finally {
      await cdp.eval(`
        delete globalThis.__qProvProfiles;
        document.getElementById('__q-prov-shell')?.remove();
        document.documentElement.setAttribute('dir', 'ltr');
        globalThis.__test?.setUserPrefs?.({ scheme: '${prevScheme}', contrast: 'normal' });
        document.documentElement.setAttribute('data-scheme', '${prevScheme}');
        document.documentElement.style.colorScheme = '${prevScheme}';
      `).catch(() => {});
      await cdp.send('Emulation.clearDeviceMetricsOverride');
    }
  });
});
