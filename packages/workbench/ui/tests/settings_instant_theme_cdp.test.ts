// Fail-closed CDP regression test for instant theme & color-scheme switching (task-6242).
// Verifies synchronous same-frame DOM, computed-style, and <meta name="theme-color"> application
// across mobile 443x862 / 412x915 / 390x844 and desktop 1440x900 viewports (including 4x CPU
// throttling + delayed mobile network), rapid A -> B -> C convergence with 0 revert/409,
// open-select preservation across background PATCH settle, clean rollback on server failure,
// and 0-FOUC persistence across page reload.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { accessSync, chmodSync, constants as fsConstants, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { rm } from 'node:fs/promises';
import { createServer as createHttpServer, type Server as HttpServer } from 'node:http';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsSampleSettingsSections } from '../../../../clients/web/tests/direct_store_seed.ts';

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

const UI_SETTING_DEFAULTS: Readonly<Record<string, string>> = {
  'ui.theme': 'terminal-one-dark',
  'ui.color_scheme': 'dark',
  'ui.contrast': 'system',
  'ui.density': 'default',
  'ui.logo_fg': '#fafaf9',
  'ui.logo_bg': '#18181b',
  'ui.logo_accent': '#fafaf9',
};

function parseUiToml(raw: string): Record<string, string> {
  const out: Record<string, string> = {};
  let inUi = false;
  for (const line of raw.split(/\r?\n/)) {
    const t = line.trim();
    if (!t || t.startsWith('#')) continue;
    const sec = /^\[([^\]]+)\]$/.exec(t);
    if (sec) { inUi = sec[1]!.trim() === 'ui'; continue; }
    if (!inUi) continue;
    const kv = /^([a-z0-9_]+)\s*=\s*"([^"]*)"$/.exec(t);
    if (kv) out[`ui.${kv[1]!}`] = kv[2]!;
  }
  return out;
}

function formatUiToml(vals: Readonly<Record<string, string>>): string {
  const entries = Object.entries(vals).filter(([k]) => k.startsWith('ui.')).sort(([a], [b]) => a.localeCompare(b));
  if (entries.length === 0) return '';
  return `[ui]\n${entries.map(([k, v]) => `${k.slice(3)} = ${JSON.stringify(v)}`).join('\n')}\n`;
}

function buildSettingsSnapshotFromFile(configPath: string): {
  readonly baseHash: string;
  readonly vals: Record<string, string>;
  readonly writable: boolean;
  readonly snapshot: Record<string, unknown>;
} {
  const raw = existsSync(configPath) ? readFileSync(configPath, 'utf8') : '';
  const baseHash = createHash('sha256').update(raw).digest('hex').slice(0, 16);
  let writable = true;
  try { accessSync(configPath, fsConstants.W_OK); } catch { writable = false; }
  const vals = parseUiToml(raw);
  const sections = dsSampleSettingsSections(vals);
  return {
    baseHash,
    vals,
    writable,
    snapshot: {
      file: { path: configPath, exists: true, writable, baseHash, overrideCount: Object.keys(vals).length },
      pendingRestartKeys: [],
      allowRestart: false,
      sections,
      unmodeledSections: [],
    },
  };
}

/**
 * Proxies a real `imp serve ui` `StaticUiHost` (real assets, plugins, SW, PWA
 * manifest, and dynamic `/favicon.svg?v=...`) while supplying the stateful
 * `config.toml`-backed `GET/PATCH /api/settings` contract (with CAS `baseHash`,
 * sparse default pruning, `E_CONFIG_CHANGED` 409, and `W_OK` read-only checks)
 * plus SSR `data-theme`/`data-scheme` stamping on `/` so this suite continues
 * exercising `workbench.settings` optimistic switching, rollback, and 0-FOUC
 * reload after W5.3 removed `/api/settings` from `StaticUiHost`.
 */
async function startSettingsProxy(upstreamBase: string, configPath: string): Promise<{ server: HttpServer; url: string }> {
  const server = createHttpServer((req, res) => {
    void (async () => {
      const method = (req.method ?? 'GET').toUpperCase();
      const u = new URL(req.url ?? '/', upstreamBase);
      const sendJson = (status: number, body: unknown): void => {
        res.writeHead(status, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify(body));
      };
      if (u.pathname === '/config.json') {
        sendJson(404, { ok: false, error: 'direct-store disabled for /api/settings contract harness' });
        return;
      }
      if (u.pathname === '/api/settings') {
        const cur = buildSettingsSnapshotFromFile(configPath);
        if (method === 'GET' || method === 'HEAD') {
          sendJson(200, cur.snapshot);
          return;
        }
        if (method === 'PATCH') {
          const chunks: Buffer[] = [];
          for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
          const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}') as {
            baseHash?: string;
            ops?: Array<{ op?: string; path?: string; value?: unknown }>;
            changes?: Record<string, unknown>;
            validateOnly?: boolean;
          };
          if (!cur.writable) {
            sendJson(403, { ok: false, code: 'E_READ_ONLY', error: 'config.toml is read-only', diagnostics: [] });
            return;
          }
          if (typeof body.baseHash === 'string' && body.baseHash !== cur.baseHash) {
            sendJson(409, {
              ok: false,
              code: 'E_CONFIG_CHANGED',
              error: 'config.toml changed on disk',
              currentBaseHash: cur.baseHash,
              snapshot: cur.snapshot,
              diagnostics: [],
            });
            return;
          }
          const next = { ...cur.vals };
          const changedPaths: string[] = [];
          const apply = (path: string, val: unknown, unset: boolean): void => {
            if (!path.startsWith('ui.')) return;
            changedPaths.push(path);
            if (unset || val === null || val === undefined || String(val) === UI_SETTING_DEFAULTS[path]) {
              delete next[path];
            } else {
              next[path] = String(val);
            }
          };
          for (const op of body.ops ?? []) {
            if (typeof op.path === 'string') apply(op.path, op.value, op.op === 'unset');
          }
          for (const [k, v] of Object.entries(body.changes ?? {})) apply(k, v, v === null);
          if (!body.validateOnly) writeFileSync(configPath, formatUiToml(next), { encoding: 'utf8', mode: 0o600 });
          const after = buildSettingsSnapshotFromFile(configPath);
          sendJson(200, { ok: true, changedPaths, wrote: !body.validateOnly, snapshot: after.snapshot });
          return;
        }
      }
      if (u.pathname === '/api/events') {
        res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-store' });
        res.write(': ok\n\n');
        return;
      }
      if (u.pathname === '/api/boot' || u.pathname === '/api/state' || u.pathname === '/api/stores') {
        sendJson(200, { ok: true, nodes: [], edges: [], stores: [], head_seq: 0 });
        return;
      }
      const isShellDoc = u.pathname === '/' || u.pathname === '/shell.html';
      const fwdHeaders: Record<string, string> = {};
      for (const [k, v] of Object.entries(req.headers)) {
        if (k === 'host' || k === 'connection' || k === 'accept-encoding') continue;
        if (isShellDoc && (k === 'if-none-match' || k === 'if-modified-since')) continue;
        if (typeof v === 'string') fwdHeaders[k] = v;
      }
      const up = await fetch(`${upstreamBase}${u.pathname}${u.search}`, { method, headers: fwdHeaders });
      let buf = Buffer.from(await up.arrayBuffer());
      const outHeaders: Record<string, string> = {};
      up.headers.forEach((v, k) => {
        if (k === 'content-encoding' || k === 'transfer-encoding' || k === 'content-length' || k === 'connection') return;
        outHeaders[k] = v;
      });
      if (isShellDoc && up.status === 200 && (outHeaders['content-type'] ?? '').includes('text/html')) {
        const vals = parseUiToml(existsSync(configPath) ? readFileSync(configPath, 'utf8') : '');
        let html = buf.toString('utf8')
          .replace(/<meta\s+name="imp-static-shell"[^>]*>\s*/i, '');
        if (vals['ui.theme']) html = html.replace(/data-theme="[^"]*"/, `data-theme="${vals['ui.theme']}"`);
        if (vals['ui.color_scheme'] && vals['ui.color_scheme'] !== 'system') {
          html = html.replace(/data-scheme="[^"]*"/, `data-scheme="${vals['ui.color_scheme']}"`);
        }
        buf = Buffer.from(html, 'utf8');
        delete outHeaders['etag'];
        outHeaders['cache-control'] = 'no-store';
      }
      outHeaders['content-length'] = String(buf.byteLength);
      res.writeHead(up.status, outHeaders);
      res.end(buf);
    })().catch((err: unknown) => {
      if (!res.headersSent) res.writeHead(502, { 'content-type': 'text/plain' });
      res.end(String(err));
    });
  });
  await new Promise<void>((res, rej) => {
    server.once('error', rej);
    server.listen(0, '127.0.0.1', () => res());
  });
  const addr = server.address();
  assert.ok(addr && typeof addr === 'object');
  return { server, url: `http://127.0.0.1:${addr.port}` };
}

async function startHarness(): Promise<LiveHarness> {
  assert.ok(IMP_BIN, 'IMP_BIN must exist');
  assert.ok(CHROME, 'Chrome binary must exist');
  const tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-6242-cdp-'));
  const configPath = join(tmpDir, 'config.toml');
  const dataDir = join(tmpDir, 'data');
  mkdirSync(dataDir, { recursive: true });
  const storePath = join(dataDir, 'store.db');
  writeFileSync(configPath, '', { encoding: 'utf8', mode: 0o600 });

  const port = await pickFreePort();
  const upstreamUrl = `http://127.0.0.1:${port}`;
  let srvLog = '';
  const srv = spawn(
    IMP_BIN,
    ['serve', 'ui', '--config', configPath, '--state', storePath, '--bind', '127.0.0.1', '--port', String(port), '--no-hot-reload'],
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
  await waitForHttpReady(`${upstreamUrl}/`, srv, () => srvLog);
  const proxy = await startSettingsProxy(upstreamUrl, configPath);
  const baseUrl = proxy.url;

  const chromeProfile = join(tmpDir, 'chrome');
  mkdirSync(chromeProfile, { recursive: true });
  let chromeErr = '';
  const chrome = spawn(
    CHROME,
    [
      '--headless=new',
      '--no-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-first-run',
      '--no-default-browser-check',
      '--no-proxy-server',
      '--disable-background-networking',
      '--disable-extensions',
      '--disable-sync',
      '--disable-dbus',
      '--password-store=basic',
      '--window-size=443,862',
      `--user-data-dir=${chromeProfile}`,
      '--remote-debugging-port=0',
      'about:blank',
    ],
    {
      stdio: ['ignore', 'ignore', 'pipe'],
      env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: 'disabled:', XDG_RUNTIME_DIR: chromeProfile },
    },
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
        for (const k of ['cat:appearance', 'sec:ui']) {
          document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
        }
        const s = document.querySelector('[data-setting-input="ui.theme"]');
        if (s && s.querySelector('button')) return true;
        await new Promise((r) => setTimeout(r, 40));
      }
      throw new Error('Timed out waiting for Settings ui.theme select: ' + JSON.stringify({
        hasWb: Boolean(window.__impWorkbench),
        view: window.__impWorkbench?.params?.peek?.()?.view,
        secs: (window.__impWorkbench?.settingsSnapshot?.peek?.()?.sections ?? []).map((x) => x.id),
        discs: [...document.querySelectorAll('[data-disc-key]')].map((e) => [e.getAttribute('data-disc-key'), e.getAttribute('aria-expanded')]),
        ds: Boolean(window.__impDirectStoreConfig),
      }));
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
      proxy.server.closeAllConnections?.();
      proxy.server.close();
      await stopChromeAndCleanProfile(chrome, chromeProfile);
      await stopChromeAndCleanProfile(srv, null);
      await rm(tmpDir, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 });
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

  const waitSettingsCacheHash = async (rawToml = readFileSync(h.configPath, 'utf8')): Promise<void> => {
    const expectedHash = createHash('sha256').update(rawToml).digest('hex').slice(0, 16);
    const cacheSettled = await h.evalJs<{ ok: boolean; hash: string | null }>(`(async () => {
      const dl = Date.now() + 6000;
      let hash = null;
      while (Date.now() < dl) {
        const hit = await window.__impWorkbench?.offlineCache?.getPage?.('snap:settings');
        hash = hit?.payload?.file?.baseHash ?? null;
        if (hash === ${JSON.stringify(expectedHash)}) return { ok: true, hash };
        await new Promise((r) => setTimeout(r, 50));
      }
      return { ok: false, hash };
    })()`);
    assert.equal(cacheSettled.ok, true, `expected cached snap:settings baseHash=${expectedHash}, got ${cacheSettled.hash}`);
  };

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
      for (const preset of ['terminal', 'warm-paper', 'terminal-one-dark', 'default']) {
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
      // Because `dark` is the schema default for `ui.color_scheme`, sparse PATCH prunes the
      // prior `color_scheme = "system"` override rather than writing `color_scheme = "dark"`.
      let toml = '';
      const deadline = Date.now() + 4_000;
      while (Date.now() < deadline) {
        toml = readFileSync(h.configPath, 'utf8');
        if (/theme\s*=\s*"terminal"/.test(toml) && !/color_scheme\s*=/.test(toml)) break;
        await new Promise<void>((r) => setTimeout(r, 80));
      }
      assert.match(toml, /theme\s*=\s*"terminal"/, `config.toml must persist terminal: ${toml}`);
      assert.doesNotMatch(toml, /color_scheme\s*=/, `config.toml must sparsely prune default dark color_scheme: ${toml}`);
      // Also wait for the throttled PATCH response to reach the browser and persist the
      // updated snapshot into IndexedDB (`snap:settings`) so Page.reload() does not abort
      // the in-flight ack and re-hydrate the prior cached `color_scheme = "system"` override.
      await waitSettingsCacheHash(toml);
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
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const sel = document.querySelector('[data-setting-input="ui.theme"]');
        sel.querySelector('button').click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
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

  it('updates monospace i logo colors live, persists across reload, resets, handles low-contrast/invalid/read-only, and keeps 0 PWA installability errors (task-6391)', async () => {
    await h.cdp.send('Emulation.setDeviceMetricsOverride', {
      width: 1440,
      height: 900,
      deviceScaleFactor: 1,
      mobile: false,
    });
    await h.cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-color-scheme', value: 'dark' }, { name: 'prefers-contrast', value: 'no-preference' }],
    });
    await h.cdp.send('Page.navigate', { url: `${h.baseUrl}/?view=settings` });
    await h.waitSettingsReady();
    await h.evalJs(`(async () => {
      const s = await (await fetch('/api/settings')).json();
      await fetch('/api/settings', {
        method: 'PATCH',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          base_revision: s.revision,
          changes: { 'ui.theme': null, 'ui.color_scheme': null, 'ui.contrast': null },
        }),
      });
      try {
        for (const k of ['imp:theme', 'imp-theme', 'imp-color-scheme', 'imp-contrast']) localStorage.removeItem(k);
      } catch {}
      await window.__impWorkbench?.offlineCache?.deletePage?.('snap:settings');
      document.cookie = 'imp_theme=; Max-Age=0; Path=/';
    })()`);
    await h.cdp.send('Network.clearBrowserCookies', {});
    await h.cdp.send('Page.navigate', { url: `${h.baseUrl}/?view=settings` });
    await h.waitSettingsReady();
    await waitSettingsCacheHash();

    // 1. Default paired row + SSR favicon links + WCAG AAA contrast + 0 PWA installability errors.
    const initial = await h.evalJs<{
      groupCount: number;
      fg: string | null;
      bg: string | null;
      ringStroke: string | null;
      contrastText: string;
      lowContrast: string | null;
      hasReset: boolean;
      iconHref: string | null;
      iconSizes: string | null;
      png192Href: string | null;
      png512Href: string | null;
      appleHref: string | null;
      appleSizes: string | null;
      dotX: string | null;
      dotY: string | null;
      dotRx: string | null;
      bodyD: string | null;
      hasTopbarBrand: boolean;
      descText: string;
    }>(`(() => {
      const groups = document.querySelectorAll('[data-setting-group="ui.logo"]');
      const svg = document.querySelector('[data-part="logo-preview"] svg');
      const ring = svg?.querySelector('[data-logo-part="ring"]');
      const dot = svg?.querySelector('rect[data-logo-part="dot"]');
      const body = svg?.querySelector('path[data-logo-part="fg"]');
      const contrast = document.querySelector('[data-part="logo-contrast"]');
      const svgIcon = document.querySelector('link[rel="icon"][type="image/svg+xml"]');
      const appleIcon = document.querySelector('link[rel="apple-touch-icon"]');
      return {
        groupCount: groups.length,
        fg: svg?.getAttribute('data-logo-fg') ?? null,
        bg: svg?.getAttribute('data-logo-bg') ?? null,
        ringStroke: ring?.getAttribute('stroke') ?? null,
        contrastText: contrast?.textContent?.trim() ?? '',
        lowContrast: contrast?.getAttribute('data-low-contrast') ?? null,
        hasReset: !!document.querySelector('[data-setting-reset="ui.logo"]'),
        iconHref: svgIcon?.getAttribute('href') ?? null,
        iconSizes: svgIcon?.getAttribute('sizes') ?? null,
        png192Href: document.querySelector('link[rel="icon"][sizes="192x192"]')?.getAttribute('href') ?? null,
        png512Href: document.querySelector('link[rel="icon"][sizes="512x512"]')?.getAttribute('href') ?? null,
        appleHref: appleIcon?.getAttribute('href') ?? null,
        appleSizes: appleIcon?.getAttribute('sizes') ?? null,
        dotX: dot?.getAttribute('x') ?? null,
        dotY: dot?.getAttribute('y') ?? null,
        dotRx: dot?.getAttribute('rx') ?? null,
        bodyD: body?.getAttribute('d') ?? null,
        hasTopbarBrand: Boolean(document.querySelector('#pane-topbar [data-imp-logo-mark], #pane-topbar [data-part="brand-mark"]')),
        descText: groups[0]?.querySelector('.imp-wb-setting-desc')?.textContent?.trim() ?? '',
      };
    })()`);
    assert.equal(initial.groupCount, 1, 'ui.logo_{fg,bg,accent} should render as one grouped row');
    assert.equal(initial.fg, '#fafaf9');
    assert.equal(initial.bg, '#18181b');
    assert.equal(initial.ringStroke, 'white');
    assert.equal(initial.contrastText, 'Contrast 17.0:1');
    assert.equal(initial.lowContrast, 'false');
    assert.equal(initial.hasReset, false);
    assert.equal(initial.iconHref, '/favicon.svg?v=f1f3f8-21252b-f1f3f8-r3');
    assert.equal(initial.iconSizes, 'any');
    assert.equal(initial.png192Href, '/icon-192.png?v=fafaf9-18181b-fafaf9-r3');
    assert.equal(initial.png512Href, '/icon-512.png?v=fafaf9-18181b-fafaf9-r3');
    assert.equal(initial.appleHref, '/apple-touch-icon.png?v=fafaf9-18181b-fafaf9-r3');
    assert.equal(initial.appleSizes, '180x180');
    assert.equal(initial.dotX, '28');
    assert.equal(initial.dotY, '12');
    assert.equal(initial.dotRx, '1.25');
    assert.equal(initial.bodyD, 'M24 24H36V52H28V30H24Z');
    assert.equal(initial.hasTopbarBrand, false, 'topbar must not render a brand logo mark');
    assert.equal(initial.descText, 'Prompt-Cursor lowercase i icon — live tab icon follows the active theme unless overridden.');
    const pwaDefault = await h.cdp.send('Page.getInstallabilityErrors');
    assert.deepEqual(pwaDefault['installabilityErrors'] ?? [], [], 'default M2 B5 logo must have 0 PWA installability errors');

    // 1b. Live theme-reactive tab SVG favicon + theme-color across built-in
    // (default M2 Pure Mono Dark, default M1 Light, warm-paper, terminal, high contrast) and custom
    // themes — without reloading, with no topbar brand mark, and keeping static PWA links locked to M2 Pure Mono Dark.
    const liveMatrix = await h.evalJs<Array<{
      label: string;
      iconHref: string | null;
      png512Href: string | null;
      themeColor: string | null;
      hasTopbarBrand: boolean;
      svgStatus: number;
      svgText: string;
    }>>(`(async () => {
      const mod = await import('@imp/theme');
      const snap = async (label) => {
        const iconHref = document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') ?? null;
        const png512Href = document.querySelector('link[rel="icon"][sizes="512x512"]')?.getAttribute('href') ?? null;
        const themeColor = document.querySelector('meta[name="theme-color"]')?.getAttribute('content') ?? null;
        const resp = iconHref ? await fetch(iconHref) : null;
        const svgText = resp ? await resp.text() : '';
        return {
          label,
          iconHref,
          png512Href,
          themeColor,
          hasTopbarBrand: Boolean(document.querySelector('#pane-topbar [data-imp-logo-mark], #pane-topbar [data-part="brand-mark"]')),
          svgStatus: resp ? resp.status : 0,
          svgText,
        };
      };
      const out = [];
      mod.setTheme({ theme: 'default', scheme: 'dark', contrast: 'normal' }, { persist: false });
      out.push(await snap('default-dark-m2'));
      mod.setTheme({ theme: 'default', scheme: 'light', contrast: 'normal' }, { persist: false });
      out.push(await snap('default-light-m1'));
      mod.setTheme({ theme: 'warm-paper', scheme: 'light', contrast: 'normal' }, { persist: false });
      out.push(await snap('warm-paper-light'));
      mod.setTheme({ theme: 'terminal', scheme: 'dark', contrast: 'normal' }, { persist: false });
      out.push(await snap('terminal-dark'));
      mod.setTheme({ theme: 'terminal', scheme: 'dark', contrast: 'more' }, { persist: false });
      out.push(await snap('high-contrast-dark'));
      mod.setTheme({ theme: 'default', scheme: 'dark', contrast: 'normal' }, { persist: false });
      mod.applyTheme({
        schemaVersion: 1,
        id: 'midnight-ink',
        title: 'Midnight Ink',
        mode: 'dark',
        dark: {
          '--imp-bg': '#121026',
          '--imp-surface-1': '#191633',
          '--imp-fg': '#f5f3ff',
          '--imp-accent': '#f472b6',
        },
      });
      out.push(await snap('custom-midnight-ink'));
      mod.setTheme({ theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' });
      return out;
    })()`);
    const expectedLive: Record<string, { fg: string; bg: string; tc: string }> = {
      'default-dark-m2': { fg: '#fafaf9', bg: '#18181b', tc: '#101012' },
      'default-light-m1': { fg: '#18181b', bg: '#fafaf9', tc: '#fbfbfa' },
      'warm-paper-light': { fg: '#1f1610', bg: '#efe9e0', tc: '#f7f3ed' },
      'terminal-dark': { fg: '#e5edea', bg: '#050907', tc: '#0c1110' },
      'high-contrast-dark': { fg: '#ffffff', bg: '#000000', tc: '#050607' },
      'custom-midnight-ink': { fg: '#f5f3ff', bg: '#121026', tc: '#191633' },
    };
    for (const row of liveMatrix) {
      const exp = expectedLive[row.label]!;
      const expKey = `${exp.fg.slice(1)}-${exp.bg.slice(1)}-${exp.fg.slice(1)}-r3`;
      assert.equal(row.hasTopbarBrand, false, `${row.label} topbar omits brand mark`);
      assert.equal(row.iconHref, `/favicon.svg?v=${expKey}`, `${row.label} tab SVG favicon`);
      assert.equal(row.png512Href, '/icon-512.png?v=fafaf9-18181b-fafaf9-r3', `${row.label} static PWA M2`);
      assert.equal(row.themeColor, exp.tc, `${row.label} meta theme-color`);
      assert.equal(row.svgStatus, 200, `${row.label} GET ${String(row.iconHref)}`);
      assert.equal(
        row.svgText.includes(`fill="${exp.bg}"`)
          && row.svgText.includes(`rx="1.25" fill="${exp.fg}"`)
          && row.svgText.includes(`d="M24 24H36V52H28V30H24Z" fill="${exp.fg}"`),
        true,
        `${row.label} served B5 SVG carries exact fills`,
      );
    }

    // 1c. Verify all 7 dynamic PWA routes return HTTP 200 + 0 Chrome PWA installability errors.
    for (const route of [
      '/favicon.svg',
      '/icon.svg',
      '/favicon.ico',
      '/apple-touch-icon.png',
      '/icon-192.png',
      '/icon-512.png',
      '/icon-512-maskable.png',
      '/manifest.webmanifest',
    ]) {
      const res = await fetch(`${h.baseUrl}${route}`);
      assert.equal(res.status, 200, `GET ${route} must be HTTP 200`);
    }

    // 2. Color picker `input` previews synchronously without committing; `change` commits & updates favicon.
    const previewOnly = await h.evalJs<{ previewBg: string | null; iconHref: string | null }>(`(() => {
      const picker = document.querySelector('[data-setting-color="ui.logo_bg"]');
      picker.value = '#1e3a5f';
      picker.dispatchEvent(new Event('input', { bubbles: true }));
      return {
        previewBg: document.querySelector('[data-part="logo-preview"] svg')?.getAttribute('data-logo-bg') ?? null,
        iconHref: document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') ?? null,
      };
    })()`);
    assert.equal(previewOnly.previewBg, '#1e3a5f');
    assert.equal(previewOnly.iconHref, '/favicon.svg?v=f1f3f8-21252b-f1f3f8-r3', 'input event must not race favicon before PATCH');

    await h.evalJs(`(async () => {
      const picker = document.querySelector('[data-setting-color="ui.logo_bg"]');
      picker.dispatchEvent(new Event('change', { bubbles: true }));
      for (let i = 0; i < 80; i++) {
        if (document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') === '/favicon.svg?v=f1f3f8-1e3a5f-f1f3f8-r3') return;
        await new Promise((r) => setTimeout(r, 25));
      }
      throw new Error('Timed out waiting for live favicon update after logo_bg change');
    })()`);

    // 3. Shorthand #RGB in hex input normalizes to #rrggbb (cursor tracks fg when logo_accent unset)
    // and updates live favicon + static PWA links + manifest; logo_accent tints cursor.
    await h.evalJs(`(async () => {
      const host = document.querySelector('[data-setting-input="ui.logo_fg"]');
      const inp = host.querySelector('input');
      inp.focus();
      inp.value = ' #FeD ';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      inp.dispatchEvent(new Event('change', { bubbles: true }));
      for (let i = 0; i < 80; i++) {
        if (document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') === '/favicon.svg?v=ffeedd-1e3a5f-ffeedd-r3') return;
        await new Promise((r) => setTimeout(r, 25));
      }
      throw new Error('Timed out waiting for live favicon update after logo_fg shorthand change');
    })()`);

    // StaticUiHost renders live logo colors dynamically via `/favicon.svg?v=<key>` while serving
    // a stateless `/manifest.webmanifest` (and the client updates DOM `<link rel="icon">` hrefs).
    const svgBody = await (await fetch(`${h.baseUrl}/favicon.svg?v=ffeedd-1e3a5f-ffeedd-r3`)).text();
    assert.ok(svgBody.includes('#ffeedd') && svgBody.includes('#1e3a5f'), 'served /favicon.svg?v= must carry new colors');
    const manifest = (await (await fetch(`${h.baseUrl}/manifest.webmanifest`)).json()) as {
      icons: Array<{ src: string }>;
    };
    assert.ok(manifest.icons.length >= 4);
    const domIconHrefs = await h.evalJs<string[]>(`
      [...document.querySelectorAll('link[rel="icon"], link[rel="apple-touch-icon"]')].map((l) => l.getAttribute('href') ?? '')
    `);
    assert.ok(domIconHrefs.length >= 4);
    for (const href of domIconHrefs) {
      assert.ok(href.endsWith('?v=ffeedd-1e3a5f-ffeedd-r3'), `DOM icon ${href} must carry ?v=ffeedd-1e3a5f-ffeedd-r3`);
    }
    const tomlAfterSet = readFileSync(h.configPath, 'utf8');
    assert.match(tomlAfterSet, /logo_fg\s*=\s*"#ffeedd"/);
    assert.match(tomlAfterSet, /logo_bg\s*=\s*"#1e3a5f"/);

    // 3b. Optional `ui.logo_accent` independently tints the B5 cursor block across preview + SVG + PWA.
    await h.evalJs(`(async () => {
      const picker = document.querySelector('[data-setting-color="ui.logo_accent"]');
      picker.value = '#17a3a2';
      picker.dispatchEvent(new Event('input', { bubbles: true }));
      picker.dispatchEvent(new Event('change', { bubbles: true }));
      for (let i = 0; i < 80; i++) {
        if (
          document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') === '/favicon.svg?v=ffeedd-1e3a5f-17a3a2-r3'
          && document.querySelector('link[rel="icon"][sizes="512x512"]')?.getAttribute('href') === '/icon-512.png?v=ffeedd-1e3a5f-17a3a2-r3'
          && document.querySelector('[data-part="logo-preview"] svg')?.getAttribute('data-logo-accent') === '#17a3a2'
        ) return;
        await new Promise((r) => setTimeout(r, 25));
      }
      throw new Error('Timed out waiting for live logo_accent update');
    })()`);

    // 4. Invalid/XSS hex shows inline alert and does not alter favicon or config.toml.
    const invalidRes = await h.evalJs<{ alertText: string; iconHref: string | null }>(`(async () => {
      const host = document.querySelector('[data-setting-input="ui.logo_fg"]');
      const inp = host.querySelector('input');
      inp.value = '"><script>alert(1)</script>';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      inp.dispatchEvent(new Event('change', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 40));
      return {
        alertText: document.querySelector('[data-setting-error="ui.logo_fg"]')?.textContent ?? '',
        iconHref: document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') ?? null,
      };
    })()`);
    assert.match(invalidRes.alertText, /hex color/i);
    assert.equal(invalidRes.iconHref, '/favicon.svg?v=ffeedd-1e3a5f-17a3a2-r3');

    // 5. Low-contrast (< 3:1) warns without blocking intentional save.
    const lowRes = await h.evalJs<{ lowContrast: string | null; text: string }>(`(async () => {
      const host = document.querySelector('[data-setting-input="ui.logo_fg"]');
      const inp = host.querySelector('input');
      inp.value = '#264060';
      inp.dispatchEvent(new Event('input', { bubbles: true }));
      inp.dispatchEvent(new Event('change', { bubbles: true }));
      for (let i = 0; i < 80; i++) {
        if (document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') === '/favicon.svg?v=264060-1e3a5f-17a3a2-r3') break;
        await new Promise((r) => setTimeout(r, 25));
      }
      const c = document.querySelector('[data-part="logo-contrast"]');
      return {
        lowContrast: c?.getAttribute('data-low-contrast') ?? null,
        text: c?.textContent?.trim() ?? '',
      };
    })()`);
    assert.equal(lowRes.lowContrast, 'true');
    assert.match(lowRes.text, /Low contrast/);

    const reloadAndWait = async (): Promise<void> => {
      const loaded = new Promise<void>((res) => {
        const off = h.cdp.on('Page.loadEventFired', () => { off(); res(); });
      });
      await h.cdp.send('Page.reload', { ignoreCache: true });
      await loaded;
      await h.waitSettingsReady();
    };

    // 6. Reload preserves customized colors in SSR <link rel="icon"> and Settings UI + 0 PWA errors.
    await waitSettingsCacheHash();
    await reloadAndWait();
    const afterReload = await h.evalJs<{ iconHref: string | null; png192Href: string | null; png512Href: string | null; appleHref: string | null; fg: string | null; bg: string | null; accent: string | null; hasTopbarBrand: boolean }>(`(() => ({
      iconHref: document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') ?? null,
      png192Href: document.querySelector('link[rel="icon"][sizes="192x192"]')?.getAttribute('href') ?? null,
      png512Href: document.querySelector('link[rel="icon"][sizes="512x512"]')?.getAttribute('href') ?? null,
      appleHref: document.querySelector('link[rel="apple-touch-icon"]')?.getAttribute('href') ?? null,
      fg: document.querySelector('[data-part="logo-preview"] svg')?.getAttribute('data-logo-fg') ?? null,
      bg: document.querySelector('[data-part="logo-preview"] svg')?.getAttribute('data-logo-bg') ?? null,
      accent: document.querySelector('[data-part="logo-preview"] svg')?.getAttribute('data-logo-accent') ?? null,
      hasTopbarBrand: Boolean(document.querySelector('#pane-topbar [data-imp-logo-mark], #pane-topbar [data-part="brand-mark"]')),
    }))()`);
    assert.equal(afterReload.iconHref, '/favicon.svg?v=264060-1e3a5f-17a3a2-r3');
    assert.equal(afterReload.png192Href, '/icon-192.png?v=264060-1e3a5f-17a3a2-r3');
    assert.equal(afterReload.png512Href, '/icon-512.png?v=264060-1e3a5f-17a3a2-r3');
    assert.equal(afterReload.appleHref, '/apple-touch-icon.png?v=264060-1e3a5f-17a3a2-r3');
    assert.equal(afterReload.fg, '#264060');
    assert.equal(afterReload.bg, '#1e3a5f');
    assert.equal(afterReload.accent, '#17a3a2');
    assert.equal(afterReload.hasTopbarBrand, false);

    const pwaCustom = await h.cdp.send('Page.getInstallabilityErrors');
    assert.deepEqual(pwaCustom['installabilityErrors'] ?? [], [], 'custom logo must have 0 PWA installability errors');

    // 7. 1-click Reset clears all 3 overrides, restores M2 static PWA links + active-theme live favicon, and persists.
    await h.evalJs(`(async () => {
      const btn = document.querySelector('[data-setting-reset="ui.logo"]');
      (btn.querySelector('button') ?? btn).click();
      for (let i = 0; i < 80; i++) {
        if (
          document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') === '/favicon.svg?v=f1f3f8-21252b-f1f3f8-r3'
          && document.querySelector('link[rel="icon"][sizes="512x512"]')?.getAttribute('href') === '/icon-512.png?v=fafaf9-18181b-fafaf9-r3'
          && !document.querySelector('[data-setting-reset="ui.logo"]')
        ) return;
        await new Promise((r) => setTimeout(r, 25));
      }
      throw new Error('Timed out waiting for logo Reset to default');
    })()`);
    const tomlAfterReset = readFileSync(h.configPath, 'utf8');
    assert.equal(/logo_fg|logo_bg|logo_accent/.test(tomlAfterReset), false, 'Reset must unset logo_fg, logo_bg, and logo_accent');

    // 8. Read-only config.toml disables all 3 pickers & hex inputs with tooltip (and hides Reset).
    chmodSync(h.configPath, 0o400);
    try {
      await reloadAndWait();
      await h.evalJs(`(async () => {
        for (let i = 0; i < 60; i++) {
          if (document.querySelector('[data-setting-color="ui.logo_fg"]')?.disabled) return;
          await new Promise((r) => setTimeout(r, 25));
        }
      })()`);
      const ro = await h.evalJs<{
        fgPickerDisabled: boolean;
        bgPickerDisabled: boolean;
        accPickerDisabled: boolean;
        fgHexDisabled: boolean;
        bgHexDisabled: boolean;
        accHexDisabled: boolean;
        fgTitle: string;
        bgTitle: string;
        iconHref: string | null;
        png512Href: string | null;
      }>(`(() => ({
        fgPickerDisabled: !!document.querySelector('[data-setting-color="ui.logo_fg"]')?.disabled,
        bgPickerDisabled: !!document.querySelector('[data-setting-color="ui.logo_bg"]')?.disabled,
        accPickerDisabled: !!document.querySelector('[data-setting-color="ui.logo_accent"]')?.disabled,
        fgHexDisabled: !!document.querySelector('[data-setting-input="ui.logo_fg"] input')?.disabled,
        bgHexDisabled: !!document.querySelector('[data-setting-input="ui.logo_bg"] input')?.disabled,
        accHexDisabled: !!document.querySelector('[data-setting-input="ui.logo_accent"] input')?.disabled,
        fgTitle: document.querySelector('[data-setting-path="ui.logo_fg"]')?.getAttribute('title') ?? '',
        bgTitle: document.querySelector('[data-setting-path="ui.logo_bg"]')?.getAttribute('title') ?? '',
        iconHref: document.querySelector('link[rel="icon"][type="image/svg+xml"]')?.getAttribute('href') ?? null,
        png512Href: document.querySelector('link[rel="icon"][sizes="512x512"]')?.getAttribute('href') ?? null,
      }))()`);
      assert.equal(ro.iconHref, '/favicon.svg?v=f1f3f8-21252b-f1f3f8-r3', 'Reset must persist across reload');
      assert.equal(ro.png512Href, '/icon-512.png?v=fafaf9-18181b-fafaf9-r3', 'M2 static PWA icon persists across reload');
      assert.equal(ro.fgPickerDisabled, true);
      assert.equal(ro.bgPickerDisabled, true);
      assert.equal(ro.accPickerDisabled, true);
      assert.equal(ro.fgHexDisabled, true);
      assert.equal(ro.bgHexDisabled, true);
      assert.equal(ro.accHexDisabled, true);
      assert.match(ro.fgTitle, /read-only/i);
      assert.match(ro.bgTitle, /read-only/i);
    } finally {
      chmodSync(h.configPath, 0o600);
    }

    assert.deepEqual(h.pageErrors, []);
  });
});
