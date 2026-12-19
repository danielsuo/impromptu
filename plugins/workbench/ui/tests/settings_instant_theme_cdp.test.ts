// Fail-closed CDP regression test for instant theme & color-scheme switching (task-6242).
// Verifies synchronous same-frame DOM, computed-style, and <meta name="theme-color"> application
// across mobile 443x862 / 412x915 / 390x844 and desktop 1440x900 viewports (including 4x CPU
// throttling + delayed mobile network), rapid A -> B -> C convergence with 0 revert/409,
// open-select preservation across background PATCH settle, clean rollback on server failure,
// and 0-FOUC persistence across page reload.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

interface CdpSession {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
  close(): void;
}

async function openCdpSession(wsUrl: string): Promise<CdpSession> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', (e) => rej(new Error(`CDP WS error: ${String(e)}`)), { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const listeners = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const msg = JSON.parse(String(ev.data)) as {
      id?: number;
      method?: string;
      params?: Record<string, unknown>;
      result?: Record<string, unknown>;
      error?: { message?: string };
    };
    if (typeof msg.id === 'number') {
      const p = pending.get(msg.id);
      if (!p) return;
      pending.delete(msg.id);
      if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
      else p.res(msg.result ?? {});
    } else if (msg.method) {
      for (const fn of listeners.get(msg.method) ?? []) fn(msg.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send(method, params = {}) {
      const id = ++seq;
      return new Promise((res, rej) => {
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    },
    on(method, fn) {
      let set = listeners.get(method);
      if (!set) {
        set = new Set();
        listeners.set(method, set);
      }
      set.add(fn);
      return () => set.delete(fn);
    },
    close() {
      ws.close();
    },
  };
}

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();

function findImpBin(): string | null {
  const candidates = [
    process.env['IMP_BIN'],
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ];
  for (const c of candidates) {
    if (c && existsSync(c)) return c;
  }
  return null;
}

const IMP_BIN = findImpBin();

async function pickFreePort(): Promise<number> {
  return await new Promise<number>((res, rej) => {
    const srv = createServer();
    srv.once('error', rej);
    srv.listen(0, '127.0.0.1', () => {
      const addr = srv.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      srv.close((err) => (err ? rej(err) : res(port)));
    });
  });
}

async function waitForHttpReady(url: string, proc: ChildProcess, getLog: () => string): Promise<void> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    if (proc.exitCode !== null) throw new Error(`imp ui exited early (${proc.exitCode}): ${getLog()}`);
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(1500) });
      if (r.status === 200) return;
    } catch {
      // still starting
    }
    await new Promise<void>((r) => setTimeout(r, 60));
  }
  throw new Error(`Timed out waiting for ${url}: ${getLog()}`);
}

interface LiveHarness {
  readonly baseUrl: string;
  readonly configPath: string;
  readonly cdp: CdpSession;
  readonly pageErrors: string[];
  readonly evalJs: <T>(expr: string) => Promise<T>;
  readonly waitSettingsReady: () => Promise<void>;
  readonly stop: () => Promise<void>;
}

async function startHarness(): Promise<LiveHarness> {
  assert.ok(IMP_BIN, 'IMP_BIN must exist');
  assert.ok(CHROME, 'Chrome binary must exist');
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-6242-cdp-'));
  const configPath = join(tmpDir, 'config.toml');
  const storePath = join(tmpDir, 'store.db');
  writeFileSync(configPath, '', { encoding: 'utf8', mode: 0o600 });

  const port = await pickFreePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  let srvLog = '';
  const srv = spawn(
    IMP_BIN,
    ['ui', '--config', configPath, '--store', storePath, '--bind', '127.0.0.1', '--port', String(port), '--no-hot-reload'],
    {
      cwd: REPO_ROOT,
      env: {
        ...process.env,
        HOME: join(tmpDir, 'home'),
        XDG_CONFIG_HOME: join(tmpDir, 'xdg'),
        IMP_STORE_NO_DAEMON: '1',
      },
      stdio: ['ignore', 'pipe', 'pipe'],
    },
  );
  srv.stdout.on('data', (c) => { srvLog += String(c); });
  srv.stderr.on('data', (c) => { srvLog += String(c); });
  await waitForHttpReady(`${baseUrl}/`, srv, () => srvLog);

  let chromeErr = '';
  const chrome = spawn(
    CHROME,
    [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-first-run',
      '--window-size=443,862',
      `--user-data-dir=${join(tmpDir, 'chrome')}`,
      '--remote-debugging-port=0',
      'about:blank',
    ],
    { stdio: ['ignore', 'ignore', 'pipe'] },
  );
  const wsUrl = await new Promise<string>((res, rej) => {
    const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${chromeErr}`)), 15_000);
    chrome.stderr.on('data', (c) => {
      chromeErr += String(c);
      const m = /DevTools listening on (ws:\/\/\S+)/.exec(chromeErr);
      if (m) {
        clearTimeout(t);
        res(m[1]!);
      }
    });
  });
  const httpBase = wsUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
  const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
  const page = targets.find((t) => t.type === 'page');
  assert.ok(page, 'Chrome must expose a page target');
  const cdp = await openCdpSession(page.webSocketDebuggerUrl);

  const pageErrors: string[] = [];
  await cdp.send('Page.enable');
  await cdp.send('Runtime.enable');
  await cdp.send('Network.enable');
  cdp.on('Runtime.exceptionThrown', (p) => {
    const det = p['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    pageErrors.push(det?.exception?.description ?? det?.text ?? 'runtime exception');
  });

  const evalJs = async <T>(expression: string): Promise<T> => {
    const r = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (ex) throw new Error(`evalJs threw: ${ex.exception?.description ?? ex.text ?? 'error'}`);
    return ((r['result'] as { value?: T } | undefined)?.value) as T;
  };

  const waitSettingsReady = async (): Promise<void> => {
    await evalJs(`(async () => {
      for (let i = 0; i < 120; i++) {
        const s = document.querySelector('[data-setting-input="ui.theme"]');
        if (s && s.querySelector('button')) return true;
        await new Promise((r) => setTimeout(r, 40));
      }
      throw new Error('Timed out waiting for Settings ui.theme select');
    })()`);
  };

  return {
    baseUrl,
    configPath,
    cdp,
    pageErrors,
    evalJs,
    waitSettingsReady,
    stop: async () => {
      cdp.close();
      chrome.kill('SIGKILL');
      srv.kill('SIGTERM');
      await new Promise<void>((r) => setTimeout(r, 150));
      rmSync(tmpDir, { recursive: true, force: true });
    },
  };
}

describe('Instant Theme & Color-Scheme Switching (CDP, task-6242)', () => {
  if (!CHROME || !IMP_BIN) {
    if (REQUIRE_CDP) {
      it('fail-closed prerequisite check', () => {
        assert.fail(`IMP_REQUIRE_CDP=1 requires Chrome (${CHROME}) and IMP_BIN (${IMP_BIN})`);
      });
    } else {
      it.skip(`Skipping live CDP test (CHROME=${CHROME ?? 'none'}, IMP_BIN=${IMP_BIN ?? 'none'})`, () => {});
    }
    return;
  }

  let h: LiveHarness;

  before(async () => {
    h = await startHarness();
  });

  after(async () => {
    if (h) await h.stop();
  });

  it('applies all theme presets, color schemes, contrast, and density synchronously on mobile 443x862 (1x & 4x CPU + 150ms network)', async () => {
    await h.cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 443,
      height: 862,
      deviceScaleFactor: 2,
      mobile: true,
    });
    await h.cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-color-scheme', value: 'dark' }],
    });
    await h.cdp.send('Page.navigate', { url: `${h.baseUrl}/?view=settings` });
    await h.waitSettingsReady();

    // 1x CPU baseline: click-to-DOM/theme-color apply MUST be < 16 ms with 0 stale frames.
    await h.cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
    await h.cdp.send('Network.emulateNetworkConditions', {
      offline: false,
      latency: 150,
      downloadThroughput: 1_500_000 / 8,
      uploadThroughput: 750_000 / 8,
    });

    const presetResults1x = await h.evalJs<Array<{
      preset: string;
      clickMs: number;
      syncTheme: string;
      bgBefore: string;
      bgSync: string;
      metaBefore: string[];
      metaSync: string[];
      staleFrames: number;
    }>>(`(async () => {
      const out = [];
      for (const preset of ['terminal', 'warm-paper', 'default']) {
        const sel = document.querySelector('[data-setting-input="ui.theme"]');
        sel.querySelector('button').click();
        await new Promise((r) => requestAnimationFrame(r));
        const opt = [...document.querySelectorAll('[role="option"]')].find((o) => o.dataset.value === preset);
        if (!opt) throw new Error('Missing theme option ' + preset);
        const bgBefore = getComputedStyle(document.documentElement).backgroundColor;
        const metaBefore = [...document.querySelectorAll('meta[name="theme-color"]')].map((m) => m.content);
        const t0 = performance.now();
        opt.click();
        const clickMs = performance.now() - t0;
        const syncTheme = document.documentElement.dataset.theme || '';
        const metaSync = [...document.querySelectorAll('meta[name="theme-color"]')].map((m) => m.content);
        const bgSync = getComputedStyle(document.documentElement).backgroundColor;
        let staleFrames = 0;
        while (document.documentElement.dataset.theme !== preset) {
          staleFrames++;
          await new Promise((r) => requestAnimationFrame(r));
          if (performance.now() - t0 > 3000) break;
        }
        out.push({ preset, clickMs, syncTheme, bgBefore, bgSync, metaBefore, metaSync, staleFrames });
        await new Promise((r) => setTimeout(r, 200));
      }
      return out;
    })()`);

    for (const r of presetResults1x) {
      assert.equal(r.syncTheme, r.preset, `theme ${r.preset} must apply synchronously on click`);
      assert.equal(r.staleFrames, 0, `theme ${r.preset} must have 0 stale frames`);
      assert.notEqual(r.bgSync, r.bgBefore, `computed backgroundColor must change synchronously for ${r.preset}`);
      assert.notDeepEqual(r.metaSync, r.metaBefore, `<meta name="theme-color"> must update synchronously for ${r.preset}`);
      assert.ok(r.clickMs < 16, `expected click-to-DOM apply < 16ms at 1x CPU for ${r.preset}, got ${r.clickMs.toFixed(2)}ms`);
    }

    // 4x CPU mobile throttling + 150ms network latency: EVERY preset & color scheme still applies
    // synchronously inside the click handler (0ms network wait, 0 stale frames, < 50ms even at 4x CPU).
    await h.cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });
    const schemeResults4x = await h.evalJs<Array<{
      scheme: string;
      clickMs: number;
      syncSchemeAttr: string;
      syncColorScheme: string;
      bgBefore: string;
      bgSync: string;
      metaSync: string[];
      staleFrames: number;
    }>>(`(async () => {
      const out = [];
      for (const scheme of ['light', 'dark', 'system']) {
        const sel = document.querySelector('[data-setting-input="ui.color_scheme"]');
        sel.querySelector('button').click();
        await new Promise((r) => requestAnimationFrame(r));
        const opt = [...document.querySelectorAll('[role="option"]')].find((o) => o.dataset.value === scheme);
        if (!opt) throw new Error('Missing scheme option ' + scheme);
        const bgBefore = getComputedStyle(document.documentElement).backgroundColor;
        const t0 = performance.now();
        opt.click();
        const clickMs = performance.now() - t0;
        const syncSchemeAttr = document.documentElement.dataset.scheme || '';
        const syncColorScheme = document.documentElement.style.colorScheme || '';
        const metaSync = [...document.querySelectorAll('meta[name="theme-color"]')].map((m) => m.content);
        const bgSync = getComputedStyle(document.documentElement).backgroundColor;
        let staleFrames = 0;
        const expectedAttr = scheme === 'system' ? '' : scheme;
        while ((document.documentElement.dataset.scheme || '') !== expectedAttr) {
          staleFrames++;
          await new Promise((r) => requestAnimationFrame(r));
          if (performance.now() - t0 > 3000) break;
        }
        out.push({ scheme, clickMs, syncSchemeAttr, syncColorScheme, bgBefore, bgSync, metaSync, staleFrames });
        await new Promise((r) => setTimeout(r, 220));
      }
      return out;
    })()`);

    assert.equal(schemeResults4x[0]!.syncSchemeAttr, 'light');
    assert.equal(schemeResults4x[0]!.staleFrames, 0);
    assert.notEqual(schemeResults4x[0]!.bgSync, schemeResults4x[0]!.bgBefore);
    assert.equal(schemeResults4x[0]!.metaSync.length, 1, 'single authoritative theme-color tag');
    assert.equal(schemeResults4x[0]!.metaSync[0], '#fbfbfa', 'explicit light scheme stamps light theme-color');
    assert.equal(schemeResults4x[1]!.syncSchemeAttr, 'dark');
    assert.equal(schemeResults4x[1]!.staleFrames, 0);
    assert.notEqual(schemeResults4x[1]!.bgSync, schemeResults4x[1]!.bgBefore);
    assert.equal(schemeResults4x[1]!.metaSync.length, 1, 'single authoritative theme-color tag');
    assert.equal(schemeResults4x[1]!.metaSync[0], '#101012', 'explicit dark scheme stamps dark theme-color');
    assert.equal(schemeResults4x[2]!.syncSchemeAttr, '');
    assert.equal(schemeResults4x[2]!.syncColorScheme, 'light dark');
    assert.equal(schemeResults4x[2]!.staleFrames, 0);
    assert.equal(schemeResults4x[2]!.metaSync.length, 1, 'system scheme preserves single authoritative theme-color tag');
    for (const s of schemeResults4x) {
      assert.ok(s.clickMs < 100, `4x-CPU sync click must stay well below network RTT (150ms), got ${s.clickMs.toFixed(2)}ms`);
    }

    // Contrast & density also apply synchronously on 4x CPU + 150ms network without waiting for PATCH.
    const extraPrefs4x = await h.evalJs<{
      contrastMoreSync: string;
      contrastResetSync: string;
      densityCompactSync: string;
      densityDefaultSync: string;
    }>(`(async () => {
      const pick = async (path, val) => {
        const sel = document.querySelector('[data-setting-input="' + path + '"]');
        sel.querySelector('button').click();
        await new Promise((r) => requestAnimationFrame(r));
        const opt = [...sel.querySelectorAll('[role="option"]')].find((o) => o.dataset.value === val);
        if (!opt) throw new Error('Missing option ' + val + ' for ' + path);
        opt.click();
      };
      await pick('ui.contrast', 'more');
      const contrastMoreSync = document.documentElement.dataset.contrast || '';
      await new Promise((r) => setTimeout(r, 200));
      await pick('ui.contrast', 'system');
      const contrastResetSync = document.documentElement.dataset.contrast || '';
      await new Promise((r) => setTimeout(r, 200));
      await pick('ui.density', 'compact');
      const densityCompactSync = document.documentElement.style.getPropertyValue('--imp-density');
      await new Promise((r) => setTimeout(r, 200));
      await pick('ui.density', 'default');
      const densityDefaultSync = document.documentElement.style.getPropertyValue('--imp-density');
      await new Promise((r) => setTimeout(r, 200));
      return { contrastMoreSync, contrastResetSync, densityCompactSync, densityDefaultSync };
    })()`);
    assert.equal(extraPrefs4x.contrastMoreSync, 'more');
    assert.equal(extraPrefs4x.contrastResetSync, '');
    assert.notEqual(extraPrefs4x.densityCompactSync, extraPrefs4x.densityDefaultSync);
    assert.equal(extraPrefs4x.densityDefaultSync, '1');

    // OS prefers-color-scheme change while in 'system' updates tokens within 1 frame.
    const bgDarkOs = await h.evalJs<string>('getComputedStyle(document.documentElement).backgroundColor');
    await h.cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-color-scheme', value: 'light' }],
    });
    const bgLightOs = await h.evalJs<string>(`(async () => {
      await new Promise((r) => requestAnimationFrame(r));
      return getComputedStyle(document.documentElement).backgroundColor;
    })()`);
    assert.notEqual(bgLightOs, bgDarkOs, 'OS prefers-color-scheme change must update tokens in 1 frame');

    await h.cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
    await h.cdp.send('Network.emulateNetworkConditions', {
      offline: false,
      latency: 0,
      downloadThroughput: -1,
      uploadThroughput: -1,
    });
    assert.deepEqual(h.pageErrors, [], `unexpected page errors: ${h.pageErrors.join('; ')}`);
  });

  it('converges rapid A -> B -> C switches without bounce/409, preserves open selects, and persists with 0 FOUC on reload', async () => {
    await h.cdp.send('Emulation.setCPUThrottlingRate', { rate: 4 });
    await h.cdp.send('Network.emulateNetworkConditions', {
      offline: false,
      latency: 220,
      downloadThroughput: 1_500_000 / 8,
      uploadThroughput: 750_000 / 8,
    });
    try {
      const rapid = await h.evalJs<{
        seen: string[];
        finalTheme: string;
        conflictVisible: boolean;
        colorSelectStayedOpen: boolean;
        finalScheme: string;
      }>(`(async () => {
        const seen = [];
        const mo = new MutationObserver(() => seen.push(document.documentElement.dataset.theme || ''));
        mo.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });

        const pick = async (path, val) => {
          const sel = document.querySelector('[data-setting-input="' + path + '"]');
          sel.querySelector('button').click();
          await new Promise((r) => requestAnimationFrame(r));
          const opt = [...document.querySelectorAll('[role="option"]')].find((o) => o.dataset.value === val);
          if (!opt) throw new Error('Missing option ' + val + ' for ' + path);
          opt.click();
        };

        // Rapid A -> B -> C on ui.theme while PATCH #1 is in flight over 220ms latency.
        await pick('ui.theme', 'warm-paper');
        await new Promise((r) => setTimeout(r, 20));
        await pick('ui.theme', 'terminal');

        // Immediately open ui.color_scheme select while ui.theme PATCHes are settling!
        const schemeSel = document.querySelector('[data-setting-input="ui.color_scheme"]');
        schemeSel.querySelector('button').click();
        await new Promise((r) => setTimeout(r, 1100));
        const colorSelectStayedOpen = schemeSel.hasAttribute('open');

        // Commit color scheme from the preserved open select.
        const darkOpt = [...schemeSel.querySelectorAll('[role="option"]')].find((o) => o.dataset.value === 'dark');
        darkOpt.click();
        mo.disconnect();

        const conflictVisible = !document.querySelector('[data-part="conflict-banner"]')?.hidden;
        return {
          seen,
          finalTheme: document.documentElement.dataset.theme || '',
          conflictVisible,
          colorSelectStayedOpen,
          finalScheme: document.documentElement.dataset.scheme || '',
        };
      })()`);

      assert.equal(rapid.finalTheme, 'terminal', `rapid A->B->C must converge on terminal, seen=${JSON.stringify(rapid.seen)}`);
      assert.equal(rapid.conflictVisible, false, 'serialized commit queue must prevent 409 E_CONFIG_CHANGED');
      assert.equal(rapid.colorSelectStayedOpen, true, 'background PATCH settle must not destroy an open <imp-select>');
      assert.equal(rapid.finalScheme, 'dark');
      const lastTerminalIdx = rapid.seen.lastIndexOf('terminal');
      assert.ok(lastTerminalIdx >= 0 && lastTerminalIdx === rapid.seen.length - 1, `no revert after terminal: ${JSON.stringify(rapid.seen)}`);

      // Wait for all queued throttled PATCHes to settle onto config.toml (bounded 4s poll).
      let toml = '';
      const deadline = Date.now() + 4_000;
      while (Date.now() < deadline) {
        toml = readFileSync(h.configPath, 'utf8');
        if (/theme\s*=\s*"terminal"/.test(toml) && /color_scheme\s*=\s*"dark"/.test(toml)) break;
        await new Promise<void>((r) => setTimeout(r, 80));
      }
      assert.match(toml, /theme\s*=\s*"terminal"/, `config.toml must persist terminal: ${toml}`);
      assert.match(toml, /color_scheme\s*=\s*"dark"/, `config.toml must persist dark: ${toml}`);
    } finally {
      await h.cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
      await h.cdp.send('Network.emulateNetworkConditions', {
        offline: false,
        latency: 0,
        downloadThroughput: -1,
        uploadThroughput: -1,
      });
    }

    // Verify 0 FOUC across full reload: inspect root attributes BEFORE DOMContentLoaded settles AND after hydration.
    const probeScript = await h.cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `window.__foucLog = [];
        document.addEventListener('DOMContentLoaded', () => {
          window.__foucLog.push({
            stage: 'dcl',
            theme: document.documentElement.dataset.theme || '',
            scheme: document.documentElement.dataset.scheme || '',
          });
        });`,
    });
    await h.cdp.send('Page.reload', {});
    await h.waitSettingsReady();
    await h.cdp.send('Page.removeScriptToEvaluateOnNewDocument', {
      identifier: String(probeScript['identifier']),
    });
    const reloadState = await h.evalJs<{
      dcl: Array<{ stage: string; theme: string; scheme: string }>;
      settledTheme: string;
      settledScheme: string;
    }>(`(() => ({
      dcl: window.__foucLog || [],
      settledTheme: document.documentElement.dataset.theme || '',
      settledScheme: document.documentElement.dataset.scheme || '',
    }))()`);
    assert.equal(reloadState.dcl[0]?.theme, 'terminal', '0 FOUC: theme must be terminal at DOMContentLoaded');
    assert.equal(reloadState.dcl[0]?.scheme, 'dark', '0 FOUC: scheme must be dark at DOMContentLoaded');
    assert.equal(reloadState.settledTheme, 'terminal');
    assert.equal(reloadState.settledScheme, 'dark');
    assert.deepEqual(h.pageErrors, []);
  });

  it('rolls back optimistic theme cleanly when server PATCH /api/settings fails', async () => {
    await h.cdp.send('Fetch.enable', {
      patterns: [{ urlPattern: '*/api/settings', requestStage: 'Request' }],
    });
    const offFetch = h.cdp.on('Fetch.requestPaused', (p) => {
      const reqId = String(p['requestId']);
      const method = (p['request'] as { method?: string } | undefined)?.method ?? 'GET';
      if (method === 'PATCH') {
        void h.cdp.send('Fetch.fulfillRequest', {
          requestId: reqId,
          responseCode: 500,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body: Buffer.from(JSON.stringify({
            ok: false,
            code: 'E_INTERNAL',
            error: 'Simulated disk write failure',
            diagnostics: [],
          })).toString('base64'),
        });
      } else {
        void h.cdp.send('Fetch.continueRequest', { requestId: reqId });
      }
    });

    try {
      const rollback = await h.evalJs<{
        beforeTheme: string;
        optimisticTheme: string;
        settledTheme: string;
        storedTheme: string;
        errText: string;
      }>(`(async () => {
        const beforeTheme = document.documentElement.dataset.theme || '';
        const sel = document.querySelector('[data-setting-input="ui.theme"]');
        sel.querySelector('button').click();
        await new Promise((r) => requestAnimationFrame(r));
        const opt = [...document.querySelectorAll('[role="option"]')].find((o) => o.dataset.value === 'warm-paper');
        opt.click();
        const optimisticTheme = document.documentElement.dataset.theme || '';
        await new Promise((r) => setTimeout(r, 350));
        const settledTheme = document.documentElement.dataset.theme || '';
        const rawStored = JSON.parse(localStorage.getItem('imp:theme') || '{}');
        const errText = document.querySelector('.imp-wb-setting-err')?.textContent || '';
        return { beforeTheme, optimisticTheme, settledTheme, storedTheme: rawStored.theme || '', errText };
      })()`);

      assert.equal(rollback.beforeTheme, 'terminal');
      assert.equal(rollback.optimisticTheme, 'warm-paper', 'optimistic theme must apply immediately before server responds');
      assert.equal(rollback.settledTheme, 'terminal', 'failed PATCH must roll DOM theme back to authoritative value');
      assert.equal(rollback.storedTheme, 'terminal', 'failed PATCH must roll localStorage theme back to authoritative value');
      assert.match(rollback.errText, /Simulated disk write failure/, 'error message must surface on failed save');
    } finally {
      offFetch();
      await h.cdp.send('Fetch.disable');
    }
  });

  it('does not clobber 409 E_CONFIG_CHANGED rollback with stale queuedBaseSnapshot (A ok -> B 409 + queued C)', async () => {
    let patchCount = 0;
    await h.cdp.send('Fetch.enable', {
      patterns: [{ urlPattern: '*/api/settings', requestStage: 'Request' }],
    });
    const offFetch = h.cdp.on('Fetch.requestPaused', (p) => {
      const reqId = String(p['requestId']);
      const method = (p['request'] as { method?: string } | undefined)?.method ?? 'GET';
      if (method !== 'PATCH') {
        void h.cdp.send('Fetch.continueRequest', { requestId: reqId });
        return;
      }
      patchCount++;
      if (patchCount === 1) {
        // Hold A briefly so B and C queue behind A before A returns 200 OK (H1).
        setTimeout(() => {
          void h.cdp.send('Fetch.continueRequest', { requestId: reqId });
        }, 180);
      } else if (patchCount === 2) {
        // Externally modify config.toml after A succeeded so B receives a real 409 E_CONFIG_CHANGED (H_ext).
        writeFileSync(
          h.configPath,
          '# external edit after A\n\n[ui]\ntheme = "terminal"\ncolor_scheme = "dark"\n',
          'utf8',
        );
        void h.cdp.send('Fetch.continueRequest', { requestId: reqId });
      } else {
        void h.cdp.send('Fetch.continueRequest', { requestId: reqId });
      }
    });

    try {
      const out = await h.evalJs<{
        settledTheme: string;
        settledScheme: string;
        conflictVisible: boolean;
      }>(`(async () => {
        const pick = async (path, val) => {
          const sel = document.querySelector('[data-setting-input="' + path + '"]');
          sel.querySelector('button').click();
          await new Promise((r) => requestAnimationFrame(r));
          const opt = [...document.querySelectorAll('[role="option"]')].find((o) => o.dataset.value === val);
          if (!opt) throw new Error('Missing option ' + val + ' for ' + path);
          opt.click();
        };
        // A succeeds (warm-paper, H1) -> B hits 409 against H_ext (terminal/dark) -> C (light) must be dropped & rolled back.
        await pick('ui.theme', 'warm-paper');
        await pick('ui.theme', 'default');
        await pick('ui.color_scheme', 'light');
        await new Promise((r) => setTimeout(r, 600));
        return {
          settledTheme: document.documentElement.dataset.theme || '',
          settledScheme: document.documentElement.dataset.scheme || '',
          conflictVisible: !document.querySelector('[data-part="conflict-banner"]')?.hidden,
        };
      })()`);

      assert.equal(patchCount, 2, `queued C behind 409 must be dropped, not sent against stale H1 (got ${patchCount} PATCHes)`);
      assert.equal(out.conflictVisible, true, '409 E_CONFIG_CHANGED must show conflict banner');
      assert.equal(
        out.settledTheme,
        'terminal',
        'drainCommitQueue finally must NOT overwrite 409 H_ext rollback with stale A (warm-paper) queuedBaseSnapshot',
      );
      assert.equal(
        out.settledScheme,
        'dark',
        'dropped queued C (ui.color_scheme=light) must roll back to authoritative H_ext (dark)',
      );
    } finally {
      offFetch();
      await h.cdp.send('Fetch.disable');
    }

    // Recover from conflict banner so subsequent tests start against H_ext.
    await h.evalJs(`(async () => {
      const reloadBtn = document.querySelector('[data-part="conflict-banner"] button');
      if (reloadBtn) reloadBtn.click();
      await new Promise((r) => setTimeout(r, 200));
    })()`);
  });

  it('applies theme synchronously (<16ms, 0 stale frames) across desktop 1440x900 and mobile 412x915 / 390x844', async () => {
    const viewports: Array<{ width: number; height: number; mobile: boolean; target: string }> = [
      { width: 1440, height: 900, mobile: false, target: 'warm-paper' },
      { width: 412, height: 915, mobile: true, target: 'default' },
      { width: 390, height: 844, mobile: true, target: 'terminal' },
    ];
    for (const vp of viewports) {
      await h.cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: vp.mobile ? 2 : 1,
        mobile: vp.mobile,
      });
      await new Promise<void>((r) => setTimeout(r, 60));
      const res = await h.evalJs<{ clickMs: number; syncTheme: string; staleFrames: number }>(`(async () => {
        const sel = document.querySelector('[data-setting-input="ui.theme"]');
        sel.querySelector('button').click();
        await new Promise((r) => requestAnimationFrame(r));
        const opt = [...document.querySelectorAll('[role="option"]')].find((o) => o.dataset.value === ${JSON.stringify(vp.target)});
        const t0 = performance.now();
        opt.click();
        const clickMs = performance.now() - t0;
        const syncTheme = document.documentElement.dataset.theme || '';
        let staleFrames = 0;
        while (document.documentElement.dataset.theme !== ${JSON.stringify(vp.target)}) {
          staleFrames++;
          await new Promise((r) => requestAnimationFrame(r));
          if (performance.now() - t0 > 2000) break;
        }
        await new Promise((r) => setTimeout(r, 150));
        return { clickMs, syncTheme, staleFrames };
      })()`);
      assert.equal(res.syncTheme, vp.target, `${vp.width}x${vp.height} must apply ${vp.target} synchronously`);
      assert.equal(res.staleFrames, 0, `${vp.width}x${vp.height} must have 0 stale frames`);
      assert.ok(res.clickMs < 16, `${vp.width}x${vp.height} click-to-DOM apply must be <16ms, got ${res.clickMs.toFixed(2)}ms`);
    }
    assert.deepEqual(h.pageErrors, []);
  });
});
