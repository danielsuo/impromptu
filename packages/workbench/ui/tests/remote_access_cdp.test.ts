// Headless-Chrome CDP verification for Settings Remote Access & unified Connect Phone QR pairing
// (task-433, Tailscale M2) across 1440x900, 443x862, and 375x812 in LTR & RTL with strict CSP.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from '../../../../clients/web/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const WB_UI_DIR = join(REPO_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const S2B_SHOTS_DIR = process.env['IMP_S2B_SHOTS_DIR']?.trim() || '';
const S2C_SHOTS_DIR = process.env['IMP_S2C_SHOTS_DIR']?.trim() || '';
const PAIR_QR_SHOTS_DIR = process.env['IMP_PAIR_QR_SHOTS_DIR']?.trim() || '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-remote-access';

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  asset_manifest_hash: string;
  assets: Record<string, { mime: string }>;
};
const MH = MANIFEST.asset_manifest_hash;
const MIME: Record<string, string> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json; charset=utf-8',
};

function resolveUiAsset(logical: string): string | null {
  if (logical === 'ui/theme.css') return join(UI_DIR, 'dist', 'theme.css');
  if (logical === 'ui/boot.css') return join(UI_DIR, 'dist', 'boot.css');
  if (logical === 'ui/boot.js') return join(UI_DIR, 'dist', 'boot.js');
  if (!logical.startsWith('ui/')) return null;
  const rel = logical.slice(3);
  if (rel.endsWith('.css')) {
    const p = resolve(UI_DIR, rel);
    return p.startsWith(`${UI_DIR}/`) && existsSync(p) ? p : null;
  }
  if (rel.endsWith('.js')) {
    const parts = rel.split('/');
    if (parts.length < 2) return null;
    const p = resolve(UI_DIR, [parts[0]!, 'dist', ...parts.slice(1)].join('/'));
    if (p.startsWith(`${UI_DIR}/`) && existsSync(p)) return p;
    const slash = rel.lastIndexOf('/');
    const alt = resolve(UI_DIR, `${rel.slice(0, slash)}/dist/${rel.slice(slash + 1)}`);
    return alt.startsWith(`${UI_DIR}/`) && existsSync(alt) ? alt : null;
  }
  return null;
}

function buildHtml(origin: string): string {
  const base = `${origin}/assets/${MH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${base}/theme/index.js`,
    '@imp/theme/': `${base}/theme/`,
    '@imp/core/': `${base}/core/`,
    '@imp/components/': `${base}/components/`,
    '@plugin/workbench/': `${origin}/plugin-assets/workbench/`,
  };
  for (const k of Object.keys(MANIFEST.assets)) {
    if (k.startsWith('ui/core/') && k.endsWith('.js')) {
      const r = k.slice('ui/core/'.length);
      imports[`@imp/core/${r}`] = `${base}/core/${r}`;
      imports[`@imp/core/${r.slice(0, -3)}`] = `${base}/core/${r}`;
    } else if (k.startsWith('ui/components/') && k.endsWith('.js')) {
      const r = k.slice('ui/components/'.length);
      imports[`@imp/components/${r}`] = `${base}/components/${r}`;
      imports[`@imp/components/${r.slice(0, -3)}`] = `${base}/components/${r}`;
    }
  }
  const compCss = Object.keys(MANIFEST.assets)
    .filter((k) => k.startsWith('ui/components/') && k.endsWith('.css'))
    .sort()
    .map((k) => `<link rel="stylesheet" href="${base}/${k.slice(3)}">`)
    .join('\n');
  const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css', 'settings.css']
    .map((c) => `<link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark" data-contrast="normal" dir="ltr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="imp-ui-build-id" content="1111222233334444">
<meta name="imp-asset-manifest" content="1111222233334444">
<link rel="stylesheet" href="${base}/theme.css">
<link rel="stylesheet" href="${base}/theme/themes/terminal-one-dark.css">
<link rel="stylesheet" href="${base}/boot.css">
${compCss}
${wbCss}
<style nonce="${NONCE}">html, body, #host { margin: 0; inline-size: 100%; block-size: 100dvh; overflow: hidden; }</style>
<script type="importmap" nonce="${NONCE}">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="host"></div>
<script type="module" nonce="${NONCE}">
import { signal } from '@imp/core/reactive.js';
import { createImpClient } from '@imp/core/host/client.js';
import * as settingsMod from '@plugin/workbench/settings.js';
window.__cspViolations = [];
window.__copiedTexts = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});
try {
  Object.defineProperty(navigator, 'clipboard', {
    configurable: true,
    value: {
      writeText: async (text) => { window.__copiedTexts.push(String(text)); },
    },
  });
} catch {}
window.__mod = { signal, createImpClient, settingsMod };
window.__ready = true;
</script>
</body>
</html>`;
}

function buildPairLandingHtml(origin: string): string {
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="referrer" content="no-referrer"><title>Pair Device</title></head>
<body>
<form id="pair-form">
  <code id="pair-origin">${origin}</code>
  <input id="device-label" value="iPhone Safari" />
  <button type="submit" id="connect-btn">Connect This Browser</button>
  <div id="err"></div>
</form>
<script nonce="${NONCE}">
(function(){
  var rawHash = location.hash || '';
  try { history.replaceState(null, '', '/pair'); } catch (e) {}
  var code = rawHash.indexOf('#code=') === 0 ? rawHash.slice(6) : '';
  document.getElementById('pair-form').addEventListener('submit', async function(e) {
    e.preventDefault();
    var r = await fetch('/api/auth/pair/web', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code: code, device_label: document.getElementById('device-label').value, platform: 'ios_pwa' }),
    });
    if (r.ok) {
      document.body.dataset.paired = 'true';
    } else {
      document.getElementById('err').textContent = 'failed';
    }
  });
})();
</script></body></html>`;
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  evalJs<T>(expr: string): Promise<T>;
  close(): void;
}

const readBody = (req: IncomingMessage): Promise<string> =>
  new Promise((res, rej) => {
    let buf = '';
    req.on('data', (c) => { buf += String(c); });
    req.on('end', () => res(buf));
    req.on('error', rej);
  });

const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));

const VIEWPORTS = [
  { name: 'd1440', width: 1440, height: 900, mobile: false },
  { name: 'm443', width: 443, height: 862, mobile: true },
  { name: 'm375', width: 375, height: 812, mobile: true },
] as const;

describe('Settings Remote Access & unified Connect Phone QR pairing (CDP)', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const consoleLogs: string[] = [];

  type RaState =
    | 'off'
    | 'not_installed'
    | 'daemon_stopped'
    | 'needs_login'
    | 'needs_machine_auth'
    | 'cert_pending'
    | 'active'
    | 'funnel_warning';

  let raState: RaState = 'active';
  let raHttpStatus = 200;
  let revokeFailNext = false;
  let activeOfferSecret = 'K7M4P9Q2abcdefghijkl12';
  let activeOfferShort = 'K7M4-P9Q2';
  let activeOfferScope: 'owner' | 'read_only' = 'owner';
  let activeOfferLabel = 'Phone';
  let activeOfferBaseUrl: string | null = null;
  let activeOfferTtlSecs = 300;
  let rotateOffers = false;
  let offerSeq = 0;
  let helloOverride: Record<string, unknown> | null = null;
  let listDevicesHits = 0;
  const httpErrors: string[] = [];

  interface DevRec {
    device_id: string;
    label: string;
    platform: string | null;
    app_version: string | null;
    tailscale_login?: string | null;
    principal: string;
    scopes: ('owner' | 'read_only')[];
    created_at_ms: number;
    last_seen_ms: number;
    refresh_expires_at_ms: number;
    revoked_at_ms: number | null;
    revoke_reason: string | null;
    current: boolean;
  }

  let devices: DevRec[] = [];

  const resetFixture = (): void => {
    const now = Date.now();
    raState = 'active';
    raHttpStatus = 200;
    revokeFailNext = false;
    activeOfferSecret = 'K7M4P9Q2abcdefghijkl12';
    activeOfferShort = 'K7M4-P9Q2';
    activeOfferBaseUrl = null;
    activeOfferTtlSecs = 300;
    rotateOffers = false;
    offerSeq = 0;
    helloOverride = null;
    listDevicesHits = 0;
    httpErrors.length = 0;
    devices = [
      {
        device_id: 'dev_desktop',
        label: 'MacBook Pro',
        platform: 'macos_web',
        app_version: null,
        tailscale_login: 'alice@example.com',
        principal: 'human:owner',
        scopes: ['owner'],
        created_at_ms: now - 3_600_000,
        last_seen_ms: now - 90_000,
        refresh_expires_at_ms: now + 86_400_000,
        revoked_at_ms: null,
        revoke_reason: null,
        current: true,
      },
      {
        device_id: 'dev_tablet',
        label: 'iPad Companion',
        platform: 'ios',
        app_version: '1.2.0',
        tailscale_login: null,
        principal: 'human:owner',
        scopes: ['read_only'],
        created_at_ms: now - 1_800_000,
        last_seen_ms: 0,
        refresh_expires_at_ms: now + 86_400_000,
        revoked_at_ms: null,
        revoke_reason: null,
        current: false,
      },
    ];
  };

  const json = (res: ServerResponse, status: number, body: unknown): void => {
    res.writeHead(status, { 'content-type': MIME['.json']!, 'cache-control': 'private, no-store' });
    res.end(JSON.stringify(body));
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    resetFixture();
    srv = createServer((req, res) => {
      res.on('finish', () => {
        if (res.statusCode >= 400) {
          httpErrors.push(`${res.statusCode} ${req.method ?? 'GET'} ${req.url ?? '/'}`);
        }
      });
      void (async () => {
        const u = (req.url ?? '/').split('?')[0] ?? '/';
        const m = req.method ?? 'GET';
        if (u === '/') {
          res.writeHead(200, {
            'content-type': 'text/html; charset=utf-8',
            'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' data:;`,
          });
          res.end(buildHtml(origin));
          return;
        }
        if (u === '/pair') {
          res.writeHead(200, {
            'content-type': 'text/html; charset=utf-8',
            'cache-control': 'no-store',
            'referrer-policy': 'no-referrer',
            'content-security-policy': `default-src 'none'; script-src 'nonce-${NONCE}'; connect-src 'self';`,
          });
          res.end(buildPairLandingHtml(origin));
          return;
        }
        if (u === '/favicon.ico') {
          res.writeHead(204);
          res.end();
          return;
        }
        if (u === '/api/hello') {
          json(res, 200, helloOverride ?? { ok: true, instance_id: 'inst_cdp', auth_modes: ['device_pair'], capabilities: ['auth.device_tokens'] });
          return;
        }
        if (u === '/api/auth/remote-access') {
          if (raHttpStatus !== 200) {
            json(res, raHttpStatus, { ok: false, error: `status ${raHttpStatus}` });
            return;
          }
          const serving = raState === 'active' || raState === 'cert_pending' || raState === 'funnel_warning';
          json(res, 200, {
            ok: true,
            state: raState,
            https_url: serving ? 'https://studio.tail1234.ts.net' : null,
            public_url: serving ? 'https://studio.tail1234.ts.net' : null,
            dns_name: 'studio.tail1234.ts.net',
            tailnet_name: 'tail1234.ts.net',
            device_auth: true,
            trusted_proxies_configured: true,
            allow_funnel: false,
            funnel_allow_paths: [],
            funnel_active: raState === 'funnel_warning',
            hints: raState === 'funnel_warning'
              ? ['Tailscale Funnel is enabled; disable public exposure with `tailscale funnel --https=443 off`.']
              : raState === 'cert_pending'
                ? ['Enable MagicDNS and HTTPS Certificates at https://login.tailscale.com/admin/dns.']
                : ['Run `imp up --tailscale` on this host.'],
          });
          return;
        }
        if (u === '/api/auth/devices' && m === 'GET') {
          listDevicesHits++;
          json(res, 200, { ok: true, devices });
          return;
        }
        if (u === '/api/auth/pair/start' && m === 'POST') {
          const parsed = JSON.parse(await readBody(req)) as { scope?: 'owner' | 'read_only'; label?: string };
          activeOfferScope = parsed.scope === 'read_only' ? 'read_only' : 'owner';
          activeOfferLabel = parsed.label?.trim() || 'Phone';
          const seq = ++offerSeq;
          if (rotateOffers) {
            const pool = ['K7M4-P9Q2', 'N3W8-R5T6', 'C2D4-F6G8', 'H9J2-M4N6', 'P3Q5-S7T9', 'V2W4-X6Y8', 'B4C6-D8F2', 'G3H5-J7K9'];
            activeOfferShort = pool[(seq - 1) % pool.length]!;
            activeOfferSecret = `${activeOfferShort.replace('-', '')}cdpsecret${String(seq).padStart(5, '0')}`;
          }
          const offerBase = activeOfferBaseUrl ?? origin;
          const offerIsLanHttp =
            offerBase.startsWith('http://') && !offerBase.startsWith('http://127.0.0.1') && !offerBase.startsWith('http://localhost');
          const ttl = activeOfferTtlSecs;
          const now = Date.now();
          json(res, 200, {
            pairing_id: `pair_cdp_${seq}`,
            code: activeOfferShort,
            qr_code: activeOfferSecret,
            qr_uri: `impromptu://pair?v=1&url=${encodeURIComponent(offerBase)}&code=${activeOfferSecret}&iid=inst_cdp`,
            web_pair_url: offerIsLanHttp ? null : `${offerBase}/pair#code=${activeOfferSecret}`,
            instance_id: 'inst_cdp',
            principal: 'human:owner',
            scopes: [activeOfferScope],
            label: activeOfferLabel,
            expires_in: ttl,
            expires_at_ms: now + ttl * 1000,
          });
          return;
        }
        if (u === '/api/auth/pair/web' && m === 'POST') {
          const parsed = JSON.parse(await readBody(req)) as { code?: string; device_label?: string; platform?: string };
          if (parsed.code !== activeOfferSecret && parsed.code !== activeOfferShort) {
            json(res, 401, { ok: false, error: 'invalid code' });
            return;
          }
          const now = Date.now();
          devices.push({
            device_id: `dev_web_${now}`,
            label: parsed.device_label || activeOfferLabel,
            platform: parsed.platform || 'ios_pwa',
            app_version: null,
            tailscale_login: 'phone@example.com',
            principal: 'human:owner',
            scopes: [activeOfferScope],
            created_at_ms: now + 100,
            last_seen_ms: now + 100,
            refresh_expires_at_ms: now + 86_400_000,
            revoked_at_ms: null,
            revoke_reason: null,
            current: false,
          });
          json(res, 200, { ok: true });
          return;
        }
        if (u.startsWith('/api/auth/devices/') && m === 'DELETE') {
          const devId = decodeURIComponent(u.slice('/api/auth/devices/'.length));
          if (revokeFailNext) {
            revokeFailNext = false;
            json(res, 500, { ok: false, error: 'simulated revoke failure' });
            return;
          }
          const now = Date.now();
          devices = devices.map((d) =>
            d.device_id === devId ? { ...d, revoked_at_ms: now, revoke_reason: 'revoked' } : d,
          );
          json(res, 200, { ok: true, device_id: devId, revoked: true, already_revoked: false });
          return;
        }
        let fp: string | null = null;
        if (u.startsWith(`/assets/${MH}/`)) {
          fp = resolveUiAsset(u.slice(`/assets/${MH}/`.length));
        } else if (u.startsWith('/plugin-assets/workbench/')) {
          const rel = u.slice('/plugin-assets/workbench/'.length);
          const dir = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
          const cand = resolve(dir, rel);
          if (cand.startsWith(`${dir}/`) && existsSync(cand)) fp = cand;
        }
        if (fp && existsSync(fp)) {
          res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
          res.end(readFileSync(fp));
          return;
        }
        res.writeHead(404);
        res.end('not found');
      })();
    });
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-ra-cdp-'));
    chr = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        '--no-first-run',
        `--user-data-dir=${tmpDir}`,
        '--remote-debugging-port=0',
        'about:blank',
      ],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 20_000);
      chr.stderr?.on('data', (c) => {
        buf += String(c);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (m) { clearTimeout(t); res(m[1]!); }
      });
    });
    const httpBase = wsUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'Chrome must expose a page target');
    const ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise<void>((r, rej) => {
      ws.addEventListener('open', () => r(), { once: true });
      ws.addEventListener('error', rej, { once: true });
    });
    let seq = 0;
    const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
    ws.addEventListener('message', (ev) => {
      const m = JSON.parse(String(ev.data)) as {
        id?: number;
        method?: string;
        params?: Record<string, unknown>;
        result?: Record<string, unknown>;
        error?: { message?: string };
      };
      if (m.id !== undefined) {
        const p = pending.get(m.id);
        if (!p) return;
        pending.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        pageErrors.push(JSON.stringify(m.params?.['exceptionDetails'] ?? m.params));
      } else if (m.method === 'Runtime.consoleAPICalled') {
        const txt = JSON.stringify(m.params?.['args']);
        consoleLogs.push(txt);
        if (m.params?.['type'] === 'error') consoleErrors.push(txt);
      }
    });
    const send = (method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = ++seq;
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    const evalJs = async <T>(expr: string): Promise<T> => {
      const r = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
      if (r['exceptionDetails']) throw new Error(JSON.stringify(r['exceptionDetails']));
      return (r['result'] as { value: T }).value;
    };
    cdp = { send, evalJs, close: () => ws.close() };
    await Promise.all([send('Page.enable'), send('Runtime.enable')]);
  });

  after(async () => {
    cdp?.close();
    try {
      await stopChromeAndCleanProfile(chr, tmpDir);
    } finally {
      if (srv) await new Promise<void>((r) => srv.close(() => r()));
    }
  });

  async function waitFor(expr: string, label: string, timeoutMs = 6000): Promise<void> {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (await cdp.evalJs<boolean>(`Boolean(${expr})`)) return;
      await sleep(30);
    }
    throw new Error(`Timed out waiting for: ${label}`);
  }

  async function trustedClick(selector: string): Promise<void> {
    const deadline = Date.now() + 4000;
    let box: { x: number; y: number } | null = null;
    while (Date.now() < deadline) {
      box = await cdp.evalJs<{ x: number; y: number } | null>(`(() => {
        const el = document.querySelector(${JSON.stringify(selector)});
        if (!el || el.closest('[inert]')) return null;
        // <imp-dialog> keeps its native modal <dialog open> in the top layer
        // until the presence exit animation completes (onExited).
        const openDlgs = document.querySelectorAll('dialog[open]');
        for (const d of openDlgs) {
          if (!d.contains(el)) return null;
        }
        el.scrollIntoView({ block: 'center', behavior: 'instant' });
        const r = el.getBoundingClientRect();
        if (r.width <= 0 || r.height <= 0) return null;
        const x = r.left + r.width / 2;
        const y = r.top + r.height / 2;
        const hit = document.elementFromPoint(x, y);
        if (!hit || !el.contains(hit)) return null;
        return { x, y };
      })()`);
      if (box) break;
      await sleep(25);
    }
    assert.ok(box, `trustedClick target missing or occluded: ${selector}`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: box.x, y: box.y, button: 'none' });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: box.x, y: box.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: box.x, y: box.y, button: 'left', clickCount: 1 });
  }

  async function loadAndMount(
    vp: { width: number; height: number; mobile: boolean },
    dir: 'ltr' | 'rtl',
    hash = '',
    isolate = false,
  ): Promise<void> {
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: vp.width,
      height: vp.height,
      deviceScaleFactor: 1,
      mobile: vp.mobile,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', {
      enabled: vp.mobile,
      maxTouchPoints: vp.mobile ? 5 : 1,
    });
    await cdp.send('Page.navigate', { url: `${origin}/${hash}` });
    await waitFor('window.__ready === true', 'page ready');
    await cdp.evalJs(`(async () => {
      document.documentElement.dir = ${JSON.stringify(dir)};
      const { signal, createImpClient, settingsMod } = window.__mod;
      const client = createImpClient({ baseUrl: '' });
      const snap = signal({
        file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: [],
        allowRestart: false,
        unmodeledSections: [],
        sections: [{
          id: 'ui', category: 'general', title: 'UI', order: 1,
          fields: [{
            path: 'ui.device_auth', key: 'device_auth', title: 'Device Auth', description: 'Per-device auth',
            owner: { kind: 'core', id: 'ui' }, control: 'boolean', schema: { type: 'boolean' },
            defaultValue: false, effectiveValue: true, source: 'user', locked: false, modified: true,
            reload: 'restart', pendingRestart: false, door: 'one-way',
          }],
        }],
      });
      const q = signal('');
      const mod = signal(false);
      const sec = signal('');
      const syncPhase = signal('live');
      const ac = new AbortController();
      const cacheSaved = [];
      const devApi = settingsMod.createHttpDeviceAuthApi(client);
      const mounted = settingsMod.mountWorkbenchSettings(document.getElementById('host'), {
        api: {
          ...devApi,
          getSettings: async () => snap.peek(),
          getRawSettings: async () => ({ file: snap.peek().file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek() }),
          requestRestart: async () => false,
        },
        snapshot: snap,
        ${isolate ? 'cloud: false, pluginSetup: false, versions: false,' : ''}
        query: q,
        modifiedOnly: mod,
        section: sec,
        syncPhase,
        devicesCache: {
          peek: () => null,
          save: (v) => { cacheSaved.push(v); },
          clear: () => { cacheSaved.length = 0; },
        },
        setQuery: (v) => { q.value = v; },
        setModifiedOnly: (v) => { mod.value = v; },
        setSection: (v) => { sec.value = v; },
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      window.__ra = { snap, q, mod, sec, syncPhase, ac, mounted, cacheSaved, settingsMod };
    })()`);
    await waitFor('document.querySelector(\'[data-part="paired-devices"]\') && !document.querySelector(\'[data-part="paired-devices"]\').hidden', 'paired-devices visible');
  }

  it('1. verifies all 8 Remote Access badges, Funnel warning, copy URL/CLI, density, coarse hits, and 0px overflow across 1440/443/375 in LTR & RTL', async () => {
    resetFixture();
    const stateExpectations: ReadonlyArray<readonly [RaState, string]> = [
      ['off', 'Off'],
      ['not_installed', 'Off'],
      ['daemon_stopped', 'Off'],
      ['needs_login', 'Needs sign-in'],
      ['needs_machine_auth', 'Needs sign-in'],
      ['cert_pending', 'Certificate pending'],
      ['active', 'Active'],
      ['funnel_warning', 'Funnel warning'],
    ];

    for (const dir of ['ltr', 'rtl'] as const) {
      for (const vp of VIEWPORTS) {
        raState = 'active';
        await loadAndMount(vp, dir, '#paired-devices');
        await waitFor('document.querySelectorAll("[data-device-id]").length === 2', `${vp.name}/${dir} devices rendered`);

        // Verify #paired-devices auto-expanded & copy URL + copy CLI work.
        const copyRes = await cdp.evalJs<{ copied: string[]; url: string; cli: string; hasToggle: boolean }>(`(async () => {
          window.__copiedTexts.length = 0;
          document.querySelector('[data-action="copy-remote-url"]')?.click();
          document.querySelector('[data-action="copy-remote-cli"]')?.click();
          await new Promise((r) => setTimeout(r, 40));
          return {
            copied: [...window.__copiedTexts],
            url: document.querySelector('[data-part="remote-access-url"]')?.textContent ?? '',
            cli: document.querySelector('[data-part="remote-access-cli"]')?.textContent ?? '',
            hasToggle: Boolean(document.querySelector('[data-part="remote-access"] imp-switch')),
          };
        })()`);
        assert.equal(copyRes.url, 'https://studio.tail1234.ts.net');
        assert.equal(copyRes.cli, 'imp down --tailscale-off');
        assert.equal(copyRes.hasToggle, false, 'must never expose a host-mutating Tailscale switch');
        assert.deepEqual(copyRes.copied, ['https://studio.tail1234.ts.net', 'imp down --tailscale-off']);

        // Measure device row density, coarse hit targets, and 0px horizontal overflow.
        const geom = await cdp.evalJs<{
          overflow: number;
          rowHeights: number[];
          coarseOk: boolean;
          lastSeenTexts: string[];
          tsLogins: string[];
        }>(`(() => {
          const pg = document.querySelector('.imp-wb-settings');
          const overflow = Math.max(0, pg.scrollWidth - pg.clientWidth, document.documentElement.scrollWidth - window.innerWidth);
          const rows = [...document.querySelectorAll('.imp-wb-device-row')];
          const rowHeights = rows.map((r) => Math.round(r.getBoundingClientRect().height));
          const btns = [...document.querySelectorAll('[data-part="paired-devices"] imp-button:not([hidden])')];
          const hitBoxOf = (el) => {
            const r = el.getBoundingClientRect();
            const cs = getComputedStyle(el);
            let left = r.left, top = r.top, right = r.right, bottom = r.bottom;
            const ps = getComputedStyle(el, '::after');
            if (ps && ps.content !== 'none' && ps.content !== 'normal' && ps.display !== 'none' && ps.visibility !== 'hidden' && ps.pointerEvents !== 'none' && ps.position === 'absolute') {
              const pw = parseFloat(ps.width);
              const ph = parseFloat(ps.height);
              if (Number.isFinite(pw) && Number.isFinite(ph) && pw > 0 && ph > 0) {
                const baseL = r.left + (parseFloat(cs.borderLeftWidth) || 0);
                const baseT = r.top + (parseFloat(cs.borderTopWidth) || 0);
                const baseR = r.right - (parseFloat(cs.borderRightWidth) || 0);
                const baseB = r.bottom - (parseFloat(cs.borderBottomWidth) || 0);
                const pl = parseFloat(ps.left), pr = parseFloat(ps.right);
                const pt = parseFloat(ps.top), pb = parseFloat(ps.bottom);
                const l0 = Number.isFinite(pl) ? baseL + pl : (Number.isFinite(pr) ? baseR - pr - pw : baseL);
                const t0 = Number.isFinite(pt) ? baseT + pt : (Number.isFinite(pb) ? baseB - pb - ph : baseT);
                left = Math.min(left, l0);
                top = Math.min(top, t0);
                right = Math.max(right, l0 + pw);
                bottom = Math.max(bottom, t0 + ph);
              }
            }
            return { left, top, right, bottom, width: right - left, height: bottom - top };
          };
          const coarseOk = btns.every((b) => {
            const hb = hitBoxOf(b);
            return hb.width >= 43.5 && hb.height >= 43.5;
          });
          return {
            overflow,
            rowHeights,
            coarseOk,
            lastSeenTexts: rows.map((r) => r.querySelector('[data-part="device-last-seen"] time')?.textContent ?? ''),
            tsLogins: rows.map((r) => r.querySelector('[data-part="device-tailscale-login"]')?.hidden ? '' : (r.querySelector('[data-part="device-tailscale-login"]')?.textContent ?? '')),
          };
        })()`);
        assert.equal(geom.overflow, 0, `${vp.name}/${dir}: 0px horizontal overflow`);
        const maxRowPx = vp.mobile ? 48 : 40;
        for (const h of geom.rowHeights) {
          assert.ok(h > 0 && h <= maxRowPx, `${vp.name}/${dir}: device row height ${h}px <= ${maxRowPx}px`);
        }
        if (vp.mobile) {
          assert.equal(geom.coarseOk, true, `${vp.name}/${dir}: coarse hit targets >= 44x44px`);
        }
        assert.equal(geom.lastSeenTexts[1], '—', 'missing last_seen_ms renders em-dash');
        assert.equal(geom.tsLogins[0], 'alice@example.com');
        assert.equal(geom.tsLogins[1], '');

        // Sweep all 8 states on desktop LTR & mobile RTL to verify badges, Funnel callout, and 0px overflow.
        if ((dir === 'ltr' && vp.name === 'd1440') || (dir === 'rtl' && vp.name === 'm375')) {
          for (const [st, expectedBadge] of stateExpectations) {
            raState = st;
            await cdp.evalJs('window.__ra.mounted.refreshDevices()');
            await waitFor(`document.querySelector('[data-part="remote-access"]')?.dataset.state === ${JSON.stringify(st)}`, `state ${st}`);
            const stInfo = await cdp.evalJs<{ badge: string; calloutHidden: boolean; calloutTone: string; overflow: number }>(`(() => {
              const pg = document.querySelector('.imp-wb-settings');
              const c = document.querySelector('[data-part="remote-access-callout"]');
              return {
                badge: document.querySelector('[data-part="remote-access-badge"]')?.textContent ?? '',
                calloutHidden: Boolean(c?.hidden),
                calloutTone: c?.tone ?? '',
                overflow: Math.max(0, pg.scrollWidth - pg.clientWidth),
              };
            })()`);
            assert.equal(stInfo.badge, expectedBadge, `${st} badge label`);
            assert.equal(stInfo.overflow, 0, `${st} overflow`);
            if (st === 'funnel_warning') {
              assert.equal(stInfo.calloutHidden, false);
              assert.equal(stInfo.calloutTone, 'danger');
            }
          }
        }

        // Settings search queries & section=paired-devices deep-link resolve directly.
        if (dir === 'ltr' && vp.name === 'd1440') {
          for (const q of ['tailscale', 'remote access', 'pair', 'qr', 'devices']) {
            const visible = await cdp.evalJs<boolean>(`(() => {
              window.__ra.q.value = ${JSON.stringify(q)};
              return !document.querySelector('[data-part="paired-devices"]').hidden;
            })()`);
            assert.equal(visible, true, `search query "${q}" shows section`);
          }
          const secOk = await cdp.evalJs<boolean>(`(() => {
            window.__ra.q.value = '';
            window.__ra.sec.value = 'paired-devices';
            return !document.querySelector('[data-part="paired-devices"]').hidden && document.querySelector('[data-part="sections"]').hidden;
          })()`);
          assert.equal(secOk, true, 'section=paired-devices resolves directly');
        }
      }
    }
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('2. verifies cert_pending QR gate, unified /pair#code= QR -> /pair web sign-in -> Device paired, symmetric modal lifecycle, revoke rollback/confirm, offline & read_only', async () => {
    resetFixture();
    raState = 'cert_pending';
    await loadAndMount(VIEWPORTS[0], 'ltr', '#paired-devices');
    await waitFor('document.querySelector(\'[data-part="remote-access"]\')?.dataset.state === "cert_pending"', 'cert_pending rendered');

    // Open Connect Phone dialog while cert_pending -> QR generation withheld.
    await trustedClick('[data-action="pair-device"]');
    await waitFor('Boolean(document.querySelector("#workbench-settings-pair-dialog[open]"))', 'dialog opened');
    const gated = await cdp.evalJs<{ gateVisible: boolean; genDisabled: boolean }>(`({
      gateVisible: !document.querySelector('[data-part="pair-cert-gate"]').hidden,
      genDisabled: Boolean(document.querySelector('[data-action="pair-generate"]').disabled),
    })`);
    assert.deepEqual(gated, { gateVisible: true, genDisabled: true });

    // Symmetric close via Escape restores focus & leaves 0 stuck visible inert/scroll-lock.
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(
      '!document.querySelector("#workbench-settings-pair-dialog[open]") && !document.querySelector("#workbench-settings-pair-dialog dialog[open]") && !document.querySelector(\'[data-state="exiting"]\')',
      'dialog closed via Escape and exit transition settled',
    );
    const afterEsc = await cdp.evalJs<{ focusedAction: string | null; inertCount: number; hostInert: boolean; scrollLocked: boolean }>(`({
      focusedAction: document.activeElement?.dataset?.action ?? null,
      inertCount: document.querySelectorAll('[inert]:not([hidden])').length,
      hostInert: Boolean(document.getElementById('host')?.hasAttribute('inert')),
      scrollLocked: document.documentElement.hasAttribute('data-imp-scroll-lock') || document.body.style.overflow === 'hidden',
    })`);
    assert.equal(afterEsc.focusedAction, 'pair-device');
    assert.equal(afterEsc.inertCount, 0);
    assert.equal(afterEsc.hostInert, false);
    assert.equal(afterEsc.scrollLocked, false);

    // Reopen, test × close button and Cancel button, then reopen with active cert -> generate unified /pair#code= QR.
    await trustedClick('[data-action="pair-device"]');
    await waitFor('Boolean(document.querySelector("#workbench-settings-pair-dialog[open]"))', 'dialog reopened');
    await trustedClick('#workbench-settings-pair-dialog .imp-dialog-close');
    await waitFor('!document.querySelector("#workbench-settings-pair-dialog[open]")', 'dialog closed via ×');
    assert.equal(await cdp.evalJs<string | null>('document.activeElement?.dataset?.action ?? null'), 'pair-device');

    await trustedClick('[data-action="pair-device"]');
    await waitFor('Boolean(document.querySelector("#workbench-settings-pair-dialog[open]"))', 'dialog reopened for Cancel');
    await trustedClick('[data-action="pair-cancel"]');
    await waitFor('!document.querySelector("#workbench-settings-pair-dialog[open]")', 'dialog closed via Cancel');
    assert.equal(await cdp.evalJs<string | null>('document.activeElement?.dataset?.action ?? null'), 'pair-device');

    raState = 'active';
    await cdp.evalJs('window.__ra.mounted.refreshDevices()');
    await waitFor('document.querySelector(\'[data-part="remote-access"]\')?.dataset.state === "active"', 'active rendered');

    await trustedClick('[data-action="pair-device"]');
    await waitFor('Boolean(document.querySelector("#workbench-settings-pair-dialog[open]"))', 'dialog open for active');
    await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "active"', '1-click pairing offer active');

    const offerInfo = await cdp.evalJs<{
      mode: string;
      code: string;
      uri: string;
      hasQr: boolean;
      metaLeftGapPx: number;
      cacheLeak: boolean;
      lsLeak: boolean;
      urlLeak: boolean;
    }>(`(() => {
      const uri = document.querySelector('[data-part="pair-uri"]')?.textContent ?? '';
      const metaLeft = document.querySelector('.imp-wb-pair-meta-left');
      const metaLeftGapPx = metaLeft ? (parseFloat(getComputedStyle(metaLeft).columnGap || getComputedStyle(metaLeft).gap) || 0) : 0;
      const cacheStr = JSON.stringify(window.__ra.cacheSaved);
      let lsStr = '';
      try { for (let i = 0; i < localStorage.length; i++) lsStr += localStorage.getItem(localStorage.key(i)) || ''; } catch {}
      return {
        mode: document.querySelector('[data-part="pair-body"]')?.dataset.pairQrMode ?? '',
        code: document.querySelector('[data-part="pair-code"]')?.textContent ?? '',
        uri,
        hasQr: Boolean(document.querySelector('[data-part="pair-qr"] svg path')?.getAttribute('d')),
        metaLeftGapPx,
        cacheLeak: cacheStr.includes('#code=') || cacheStr.includes('K7M4'),
        lsLeak: lsStr.includes('#code=') || lsStr.includes('K7M4'),
        urlLeak: location.href.includes('#code=') || location.href.includes('K7M4'),
      };
    })()`);
    assert.equal(offerInfo.mode, 'web');
    assert.equal(offerInfo.code, 'K7M4-P9Q2');
    assert.equal(offerInfo.uri, `${origin}/pair#code=${activeOfferSecret}`);
    assert.equal(offerInfo.hasQr, true);
    assert.ok(offerInfo.metaLeftGapPx >= 4, `.imp-wb-pair-meta-left gap >= 4px (got ${offerInfo.metaLeftGapPx})`);
    assert.equal(offerInfo.cacheLeak, false);
    assert.equal(offerInfo.lsLeak, false);
    assert.equal(offerInfo.urlLeak, false);
    if (S2B_SHOTS_DIR) {
      mkdirSync(S2B_SHOTS_DIR, { recursive: true });
      await cdp.evalJs(`for (const t of document.querySelectorAll('imp-toast')) t.remove();`);
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
      if (typeof shot['data'] === 'string') {
        writeFileSync(join(S2B_SHOTS_DIR, 's2b_pair_qr_d1440.png'), Buffer.from(shot['data'], 'base64'));
      }
    }

    // Toggle optional native impromptu:// switch, then toggle back to unified web link.
    await trustedClick('[data-part="pair-native-switch"] [data-part="control"]');
    const nativeUri = await cdp.evalJs<string>('document.querySelector(\'[data-part="pair-uri"]\')?.textContent ?? ""');
    assert.match(nativeUri, /^impromptu:\/\/pair\?v=1/);
    await trustedClick('[data-part="pair-native-switch"] [data-part="control"]');
    const webUri = await cdp.evalJs<string>('document.querySelector(\'[data-part="pair-uri"]\')?.textContent ?? ""');
    assert.equal(webUri, `${origin}/pair#code=${activeOfferSecret}`);

    // Simulate phone scanning the unified /pair#code=... QR via /pair landing page -> POST /api/auth/pair/web.
    const pairResp = await fetch(webUri);
    assert.equal(pairResp.status, 200);
    const webRedeem = await fetch(`${origin}/api/auth/pair/web`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code: activeOfferSecret, device_label: 'iPhone Home Screen', platform: 'ios_pwa' }),
    });
    assert.equal(webRedeem.status, 200);

    // Check status -> Settings auto-transitions to 'Device paired' and wipes secrets.
    await trustedClick('[data-action="pair-check"]');
    await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "consumed"', 'consumed state');
    const consumed = await cdp.evalJs<{ title: string; code: string; uri: string; qrKids: number; rows: number }>(`({
      title: document.querySelector('[data-part="pair-status"]')?.title ?? '',
      code: document.querySelector('[data-part="pair-code"]')?.textContent ?? '',
      uri: document.querySelector('[data-part="pair-uri"]')?.textContent ?? '',
      qrKids: document.querySelector('[data-part="pair-qr"]')?.children.length ?? 0,
      rows: document.querySelectorAll('[data-device-id]').length,
    })`);
    assert.equal(consumed.title, 'Device paired');
    assert.equal(consumed.code, '');
    assert.equal(consumed.uri, '');
    assert.equal(consumed.qrKids, 0);
    assert.equal(consumed.rows, 3);

    await trustedClick('[data-action="pair-close"]');
    await waitFor('!document.querySelector("#workbench-settings-pair-dialog[open]") && !document.querySelector("dialog[open]")', 'closed after consumed');

    // Revoke rollback on 500 error, then successful revoke through <imp-confirm-gate> with 0ms working toast morph.
    revokeFailNext = true;
    await trustedClick('[data-device-id="dev_tablet"] [data-action="revoke-device"]');
    await waitFor('Boolean(document.querySelector("imp-confirm-gate[open] [data-part=\\"confirm\\"]"))', 'confirm gate open (fail test)');
    await waitFor('document.querySelector("imp-confirm-gate[open] [data-part=\\"confirm\\"]")?.disabled === false', 'confirm guard elapsed');
    await trustedClick('imp-confirm-gate[open] [data-part="confirm"]');
    await waitFor('!document.querySelector("imp-confirm-gate[open]") && !document.querySelector("dialog[open]") && !document.querySelector(\'[data-device-id="dev_tablet"] [data-action="revoke-device"]\')?.closest("[inert]")', 'gate closed and revoke button interactive');
    await waitFor('document.querySelector(\'[data-device-id="dev_tablet"]\')?.dataset.revoked === "false" && document.querySelector(\'[data-part="devices-notice"]\')?.hidden === false && document.querySelector(\'[data-device-id="dev_tablet"] [data-action="revoke-device"]\')?.disabled === false', 'rollback after 500');

    await trustedClick('[data-device-id="dev_tablet"] [data-action="revoke-device"]');
    await waitFor('Boolean(document.querySelector("imp-confirm-gate[open] [data-part=\\"confirm\\"]"))', 'confirm gate open 2');
    await waitFor('document.querySelector("imp-confirm-gate[open] [data-part=\\"confirm\\"]")?.disabled === false', 'confirm guard elapsed 2');
    await trustedClick('imp-confirm-gate[open] [data-part="confirm"]');
    await waitFor('document.querySelector(\'[data-device-id="dev_tablet"]\')?.dataset.revoked === "true"', 'device revoked');

    // Offline disables one-way controls with E_OFFLINE_ONE_WAY without flashing away loaded rows.
    await cdp.evalJs('window.__ra.syncPhase.value = "offline"');
    await waitFor('document.querySelector(\'[data-action="pair-device"]\')?.disabled === true', 'offline disabled');
    const offInfo = await cdp.evalJs<{ rows: number; offlineCode: string | null }>(`({
      rows: document.querySelectorAll('[data-device-id]').length,
      offlineCode: document.querySelector('[data-device-id="dev_desktop"] [data-action="revoke-device"]')?.dataset.offlineCode ?? null,
    })`);
    assert.equal(offInfo.rows, 3);
    assert.equal(offInfo.offlineCode, 'E_OFFLINE_ONE_WAY');

    // read_only caller + 403 remote-access: omits remote-access card, hides Connect Phone, self-only revoke, zero crashes.
    raHttpStatus = 403;
    devices = [
      { ...devices[0]!, scopes: ['read_only'], current: true },
      { ...devices[1]!, revoked_at_ms: null, revoke_reason: null, scopes: ['owner'], current: false },
    ];
    await cdp.evalJs('window.__ra.syncPhase.value = "live"');
    await waitFor('document.querySelector(\'[data-action="pair-device"]\')?.hidden === true', 'read_only hides Connect Phone');
    const roInfo = await cdp.evalJs<{ raHidden: boolean; selfRevokeVisible: boolean; peerRevokeHidden: boolean }>(`({
      raHidden: document.querySelector('[data-part="remote-access"]').hidden,
      selfRevokeVisible: !document.querySelector('[data-device-id="dev_desktop"] [data-action="revoke-device"]').hidden,
      peerRevokeHidden: document.querySelector('[data-device-id="dev_tablet"] [data-action="revoke-device"]').hidden,
    })`);
    assert.deepEqual(roInfo, { raHidden: true, selfRevokeVisible: true, peerRevokeHidden: true });

    // Zero secret leakage in console output.
    const allLogs = consoleLogs.join('\n');
    assert.equal(allLogs.includes(activeOfferSecret), false, 'pairing secret must never appear in console logs');
    assert.equal(allLogs.includes('#code='), false, 'pairing fragment must never appear in console logs');

    // EC3 (F14/F17/F18): Revoked device name legibility + symmetric detail disclosure at 768x1024 and 443x862.
    resetFixture();
    const nowRev = Date.now();
    devices.push({
      device_id: 'dev_revoked_long',
      label: 'Old Pixel Browser',
      platform: 'android_web',
      app_version: '0.4.2',
      tailscale_login: 'alex@example.test',
      principal: 'human:owner',
      scopes: ['owner'],
      created_at_ms: nowRev - 86_400_000 * 20,
      last_seen_ms: nowRev - 86_400_000 * 15,
      refresh_expires_at_ms: nowRev - 86_400_000,
      revoked_at_ms: nowRev - 86_400_000 * 2,
      revoke_reason: 'Replaced phone after hardware upgrade',
      current: false,
    });
    for (const vp of [
      { name: 't768', width: 768, height: 1024, mobile: true },
      { name: 'm443', width: 443, height: 862, mobile: true },
    ] as const) {
      await loadAndMount(vp, 'ltr', '#paired-devices');
      await waitFor('document.querySelectorAll("[data-device-id]").length === 3', `${vp.name} 3 devices`);
      const before = await cdp.evalJs<{
        revLabelW: number; revLabelTrunc: boolean; revRowH: number; overflow: number; detHidden: boolean; detExp: string | null;
      }>(`(() => {
        const pg = document.querySelector('.imp-wb-settings');
        const row = document.querySelector('[data-device-id="dev_revoked_long"]');
        const lbl = row.querySelector('.imp-wb-device-label');
        const det = row.querySelector('.imp-wb-device-detail');
        const btn = row.querySelector('[data-action="toggle-device-detail"]');
        window.__revRowRef = row;
        return {
          revLabelW: Math.round(lbl.getBoundingClientRect().width),
          revLabelTrunc: lbl.scrollWidth > lbl.clientWidth + 1,
          revRowH: Math.round(row.getBoundingClientRect().height),
          overflow: Math.max(0, pg.scrollWidth - pg.clientWidth),
          detHidden: det.hidden,
          detExp: btn.getAttribute('aria-expanded'),
        };
      })()`);
      assert.equal(before.overflow, 0, `${vp.name} revoked 0px overflow`);
      assert.ok(before.revLabelW >= 95, `${vp.name} revoked device name stays legible (w=${before.revLabelW})`);
      assert.equal(before.revLabelTrunc, false, `${vp.name} revoked device name not truncated`);
      assert.ok(before.revRowH <= 48, `${vp.name} collapsed coarse revoked row <= 48px (got ${before.revRowH})`);
      assert.equal(before.detHidden, true);
      assert.equal(before.detExp, 'false');

      // Symmetric open + preserveDom across silent refresh + close.
      await trustedClick('[data-device-id="dev_revoked_long"] [data-action="toggle-device-detail"]');
      await waitFor('document.querySelector(\'[data-device-id="dev_revoked_long"] [data-action="toggle-device-detail"]\')?.getAttribute("aria-expanded") === "true"', `${vp.name} detail open`);
      await cdp.evalJs('window.__ra.mounted.refreshDevices({ silent: true })');
      await sleep(60);
      const opened = await cdp.evalJs<{ sameNode: boolean; detHidden: boolean; detText: string; overflow: number }>(`(() => {
        const pg = document.querySelector('.imp-wb-settings');
        const row = document.querySelector('[data-device-id="dev_revoked_long"]');
        const det = row.querySelector('.imp-wb-device-detail');
        return {
          sameNode: row === window.__revRowRef,
          detHidden: det.hidden,
          detText: det.textContent || '',
          overflow: Math.max(0, pg.scrollWidth - pg.clientWidth),
        };
      })()`);
      assert.equal(opened.sameNode, true, `${vp.name} preserveDom across silent refresh`);
      assert.equal(opened.detHidden, false, `${vp.name} detail remains open across silent refresh`);
      assert.match(opened.detText, /dev_revoked_long/);
      assert.match(opened.detText, /Replaced phone after hardware upgrade/);
      assert.equal(opened.overflow, 0);
      if (S2B_SHOTS_DIR) {
        mkdirSync(S2B_SHOTS_DIR, { recursive: true });
        await cdp.evalJs(`for (const t of document.querySelectorAll('imp-toast')) t.remove();`);
        const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
        if (typeof shot['data'] === 'string') {
          writeFileSync(join(S2B_SHOTS_DIR, `s2b_devices_${vp.name}.png`), Buffer.from(shot['data'], 'base64'));
        }
      }
      await trustedClick('[data-device-id="dev_revoked_long"] [data-action="toggle-device-detail"]');
      await waitFor('document.querySelector(\'[data-device-id="dev_revoked_long"] [data-action="toggle-device-detail"]\')?.getAttribute("aria-expanded") === "false"', `${vp.name} detail closed`);
    }
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });

    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('3. task-900 (SV S2c): verifies Connect Phone pair-label == pair-scope width, styled .imp-wb-pair-uri, and coarse Revoke >= 8px visual gap with 44px ::after hit-slop & 0 overlap', async () => {
    resetFixture();
    if (S2C_SHOTS_DIR) mkdirSync(S2C_SHOTS_DIR, { recursive: true });

    // EC1: Coarse Revoke buttons across 375/443/768/1024c LTR & RTL.
    const coarseVps = [
      { name: 'm375', width: 375, height: 812, mobile: true },
      { name: 'm443', width: 443, height: 862, mobile: true },
      { name: 't768', width: 768, height: 1024, mobile: true },
      { name: 't1024c', width: 1024, height: 768, mobile: true },
    ] as const;

    for (const vp of coarseVps) {
      for (const dir of (vp.name === 'm443' || vp.name === 'm375' ? (['ltr', 'rtl'] as const) : (['ltr'] as const))) {
        raState = 'active';
        await cdp.send('Page.navigate', { url: 'about:blank' });
        await loadAndMount(vp, dir, '#paired-devices');
        await waitFor('document.querySelectorAll("[data-device-id]").length === 2', `${vp.name}/${dir} 2 devices`);

        const rev = await cdp.evalJs<{
          rowHeights: number[];
          visualGapPx: number;
          btnHeights: number[];
          hitWidths: number[];
          hitHeights: number[];
          crossRowOverlapPx: number;
          detailOverlapPx: number;
          edgeHitsOk: boolean;
          overflow: number;
        }>(`(() => {
          const pg = document.querySelector('.imp-wb-settings');
          const rows = [...document.querySelectorAll('.imp-wb-device-row')];
          const hitBoxOf = (el) => {
            const r = el.getBoundingClientRect();
            const cs = getComputedStyle(el);
            let left = r.left, top = r.top, right = r.right, bottom = r.bottom;
            const ps = getComputedStyle(el, '::after');
            if (ps && ps.content !== 'none' && ps.content !== 'normal' && ps.display !== 'none' && ps.visibility !== 'hidden' && ps.pointerEvents !== 'none' && ps.position === 'absolute') {
              const pw = parseFloat(ps.width);
              const ph = parseFloat(ps.height);
              if (Number.isFinite(pw) && Number.isFinite(ph) && pw > 0 && ph > 0) {
                const baseL = r.left + (parseFloat(cs.borderLeftWidth) || 0);
                const baseT = r.top + (parseFloat(cs.borderTopWidth) || 0);
                const baseR = r.right - (parseFloat(cs.borderRightWidth) || 0);
                const baseB = r.bottom - (parseFloat(cs.borderBottomWidth) || 0);
                const pl = parseFloat(ps.left), pr = parseFloat(ps.right);
                const pt = parseFloat(ps.top), pb = parseFloat(ps.bottom);
                const l0 = Number.isFinite(pl) ? baseL + pl : (Number.isFinite(pr) ? baseR - pr - pw : baseL);
                const t0 = Number.isFinite(pt) ? baseT + pt : (Number.isFinite(pb) ? baseB - pb - ph : baseT);
                left = Math.min(left, l0);
                top = Math.min(top, t0);
                right = Math.max(right, l0 + pw);
                bottom = Math.max(bottom, t0 + ph);
              }
            }
            return { left, top, right, bottom, width: right - left, height: bottom - top };
          };
          const revokeBtns = rows.map((r) => r.querySelector('[data-action="revoke-device"]'));
          const detailBtns = rows.map((r) => r.querySelector('[data-action="toggle-device-detail"]'));
          const r0 = revokeBtns[0].getBoundingClientRect();
          const r1 = revokeBtns[1].getBoundingClientRect();
          const hb0 = hitBoxOf(revokeBtns[0]);
          const hb1 = hitBoxOf(revokeBtns[1]);
          const dh0 = hitBoxOf(detailBtns[0]);
          const dh1 = hitBoxOf(detailBtns[1]);
          const hOverlap = (a, b) => Math.max(0, Math.min(a.right, b.right) - Math.max(a.left, b.left));
          const vOverlap = (a, b) => Math.max(0, Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top));
          const crossRowOverlapPx = Math.round(vOverlap(hb0, hb1) * 10) / 10;
          const detailOverlapPx = Math.round(Math.max(
            vOverlap(dh0, hb0) > 0 ? hOverlap(dh0, hb0) : 0,
            vOverlap(dh1, hb1) > 0 ? hOverlap(dh1, hb1) : 0,
          ) * 10) / 10;
          const hitCheck = (btn, hb) => {
            btn.scrollIntoView({ block: 'center', behavior: 'instant' });
            const hb2 = hitBoxOf(btn);
            const cx = hb2.left + hb2.width / 2;
            const topEl = document.elementFromPoint(cx, hb2.top + 2);
            const botEl = document.elementFromPoint(cx, hb2.bottom - 2);
            const ok = (el) => el === btn || (el && btn.contains(el));
            return Boolean(ok(topEl) && ok(botEl));
          };
          const edgeHitsOk = hitCheck(revokeBtns[0], hb0) && hitCheck(revokeBtns[1], hb1);
          return {
            rowHeights: rows.map((r) => Math.round(r.getBoundingClientRect().height * 10) / 10),
            visualGapPx: Math.round((r1.top - r0.bottom) * 10) / 10,
            btnHeights: [Math.round(r0.height * 10) / 10, Math.round(r1.height * 10) / 10],
            hitWidths: [Math.round(hb0.width * 10) / 10, Math.round(hb1.width * 10) / 10],
            hitHeights: [Math.round(hb0.height * 10) / 10, Math.round(hb1.height * 10) / 10],
            crossRowOverlapPx,
            detailOverlapPx,
            edgeHitsOk,
            overflow: Math.max(0, pg.scrollWidth - pg.clientWidth),
          };
        })()`);

        assert.equal(rev.overflow, 0, `${vp.name}/${dir}: 0px overflow`);
        for (const h of rev.rowHeights) {
          assert.ok(h > 0 && h <= 48, `${vp.name}/${dir}: coarse device row <= 48px (got ${h}px)`);
        }
        assert.ok(rev.visualGapPx >= 8, `${vp.name}/${dir}: adjacent coarse Revoke visual border-to-border gap >= 8px (got ${rev.visualGapPx}px, btnHeights=${JSON.stringify(rev.btnHeights)})`);
        for (let i = 0; i < 2; i++) {
          assert.ok(rev.hitWidths[i]! >= 44 && rev.hitHeights[i]! >= 44, `${vp.name}/${dir}: Revoke[${i}] hit box >= 44x44px (got ${rev.hitWidths[i]}x${rev.hitHeights[i]})`);
        }
        assert.ok(rev.crossRowOverlapPx <= 0.5, `${vp.name}/${dir}: 0 cross-row Revoke hit overlap (got ${rev.crossRowOverlapPx}px)`);
        assert.ok(rev.detailOverlapPx <= 0.5, `${vp.name}/${dir}: 0 detailBtn/Revoke hit overlap (got ${rev.detailOverlapPx}px)`);
        assert.equal(rev.edgeHitsOk, true, `${vp.name}/${dir}: elementFromPoint hits Revoke button near top & bottom of 44px ::after band`);

        if (S2C_SHOTS_DIR && dir === 'ltr' && (vp.name === 'm443' || vp.name === 't768')) {
          await cdp.evalJs(`for (const t of document.querySelectorAll('imp-toast')) t.remove();`);
          const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
          if (typeof shot['data'] === 'string') {
            writeFileSync(join(S2C_SHOTS_DIR, `s2c_devices_revoke_${vp.name}.png`), Buffer.from(shot['data'], 'base64'));
          }
        }
      }
    }

    // EC3: Connect Phone pair-label == pair-scope width at 375/443/1440 LTR & RTL + styled .imp-wb-pair-uri in QR offer.
    for (const vp of [
      { name: 'm375', width: 375, height: 812, mobile: true },
      { name: 'm443', width: 443, height: 862, mobile: true },
      { name: 'd1440', width: 1440, height: 900, mobile: false },
    ] as const) {
      for (const dir of ['ltr', 'rtl'] as const) {
        raState = 'active';
        await cdp.send('Page.navigate', { url: 'about:blank' });
        await loadAndMount(vp, dir, '#paired-devices');
        await waitFor('document.querySelectorAll("[data-device-id]").length === 2', `${vp.name}/${dir} devices for pair dialog`);
        await trustedClick('[data-action="pair-device"]');
        await waitFor('Boolean(document.querySelector("#workbench-settings-pair-dialog[open]"))', `${vp.name}/${dir} pair dialog open`);
        await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "active"', `${vp.name}/${dir} 1-click offer active`);
        await trustedClick('[data-action="pair-options"]');
        await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "form"', `${vp.name}/${dir} pair options form open`);

        const formGeom = await cdp.evalJs<{ scopeW: number; labelW: number; diffPx: number; overflow: number }>(`(() => {
          const dlg = document.querySelector('#workbench-settings-pair-dialog');
          const scope = dlg.querySelector('[data-part="pair-scope"]');
          const label = dlg.querySelector('[data-part="pair-label"]');
          const sw = scope.getBoundingClientRect().width;
          const lw = label.getBoundingClientRect().width;
          return {
            scopeW: Math.round(sw * 10) / 10,
            labelW: Math.round(lw * 10) / 10,
            diffPx: Math.round(Math.abs(sw - lw) * 10) / 10,
            overflow: Math.max(0, dlg.scrollWidth - dlg.clientWidth, document.documentElement.scrollWidth - window.innerWidth),
          };
        })()`);
        assert.ok(formGeom.scopeW > 0 && formGeom.labelW > 0, `${vp.name}/${dir}: pair controls visible`);
        assert.ok(formGeom.diffPx <= 1, `${vp.name}/${dir}: pair-label (${formGeom.labelW}px) matches pair-scope (${formGeom.scopeW}px) within 1px`);
        assert.equal(formGeom.overflow, 0, `${vp.name}/${dir}: pair dialog 0px overflow`);

        if (S2C_SHOTS_DIR && dir === 'ltr' && (vp.name === 'm443' || vp.name === 'd1440')) {
          await sleep(220);
          const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
          if (typeof shot['data'] === 'string') {
            writeFileSync(join(S2C_SHOTS_DIR, `s2c_pair_form_${vp.name}.png`), Buffer.from(shot['data'], 'base64'));
          }
        }

        if (dir === 'ltr' && vp.name === 'm443') {
          await trustedClick('[data-action="pair-generate"]');
          await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "active"', 'pair offer active');
          const uriStyle = await cdp.evalJs<{ display: string; borderW: number; maxH: string; overflowY: string; padTop: number }>(`(() => {
            const el = document.querySelector('.imp-wb-pair-uri');
            const cs = getComputedStyle(el);
            return {
              display: cs.display,
              borderW: parseFloat(cs.borderTopWidth) || 0,
              maxH: cs.maxHeight,
              overflowY: cs.overflowY,
              padTop: parseFloat(cs.paddingTop) || 0,
            };
          })()`);
          assert.equal(uriStyle.display, 'block', '.imp-wb-pair-uri renders display: block from lazy sheet');
          assert.ok(uriStyle.borderW >= 1, '.imp-wb-pair-uri renders border from lazy sheet');
          assert.equal(uriStyle.maxH, '96px', '.imp-wb-pair-uri renders max-block-size: 96px from lazy sheet');
          assert.equal(uriStyle.overflowY, 'auto', '.imp-wb-pair-uri renders overflow-y: auto from lazy sheet');
          assert.ok(uriStyle.padTop >= 4, '.imp-wb-pair-uri renders padding from lazy sheet');
        }
      }
    }

    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('4. task-7500: verifies QR dark-on-light quiet-zone contrast in Light & Dark, Store server URL, Copy link, and external-auth URL-only fallback', async () => {
    resetFixture();
    if (PAIR_QR_SHOTS_DIR) mkdirSync(PAIR_QR_SHOTS_DIR, { recursive: true });
    const measureQr = async () =>
      cdp.evalJs<{
        bgLum: number;
        rectLum: number;
        fgLum: number;
        contrast: number;
        quietOk: boolean;
        dim: number;
        serverUrl: string;
        serverHidden: boolean;
        hint: string;
        overflow: number;
        csp: number;
      }>(`(() => {
        const toLum = (cssColor) => {
          const c = document.createElement('canvas');
          c.width = 1; c.height = 1;
          const ctx = c.getContext('2d');
          ctx.fillStyle = cssColor;
          ctx.fillRect(0, 0, 1, 1);
          const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
          const lin = (v) => { const s = v / 255; return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
          return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
        };
        const wrap = document.querySelector('[data-part="pair-qr"]');
        const svg = wrap.querySelector('svg');
        const rect = svg.querySelector('rect');
        const path = svg.querySelector('path');
        const bgLum = toLum(getComputedStyle(wrap).backgroundColor);
        const rectLum = toLum(getComputedStyle(rect).fill);
        const fgLum = toLum(getComputedStyle(path).fill);
        const hi = Math.max(rectLum, fgLum);
        const lo = Math.min(rectLum, fgLum);
        const vb = (svg.getAttribute('viewBox') || '').split(/\\s+/).map(Number);
        const dim = vb[2] || 0;
        const d = path.getAttribute('d') || '';
        let quietOk = dim >= 29 && vb[3] === dim && d.length > 0;
        for (const m of d.matchAll(/M(\\d+) (\\d+)h(\\d+)v1h-(\\d+)z/g)) {
          const x = Number(m[1]), y = Number(m[2]), w = Number(m[3]);
          if (x < 4 || y < 4 || x + w > dim - 4 || y >= dim - 4) quietOk = false;
        }
        const dlg = document.querySelector('#workbench-settings-pair-dialog');
        const srvRow = document.querySelector('[data-part="pair-server-row"]');
        return {
          bgLum,
          rectLum,
          fgLum,
          contrast: (hi + 0.05) / (lo + 0.05),
          quietOk,
          dim,
          serverUrl: document.querySelector('[data-part="pair-server-url"]')?.textContent ?? '',
          serverHidden: Boolean(srvRow?.hidden),
          hint: document.querySelector('[data-part="pair-offer-hint"]')?.textContent ?? '',
          overflow: Math.max(0, dlg.scrollWidth - dlg.clientWidth, document.documentElement.scrollWidth - window.innerWidth),
          csp: window.__cspViolations.length,
        };
      })()`);

    const saveShot = async (name: string): Promise<void> => {
      if (!PAIR_QR_SHOTS_DIR) return;
      await cdp.evalJs(`for (const t of document.querySelectorAll('imp-toast')) t.remove();`);
      await sleep(300);
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
      if (typeof shot['data'] === 'string') {
        writeFileSync(join(PAIR_QR_SHOTS_DIR, name), Buffer.from(shot['data'], 'base64'));
      }
    };

    // (a) Active Tailscale HTTPS pairing QR at 1440x900 & 390x844 in Dark (terminal-one-dark) and Light.
    activeOfferBaseUrl = 'https://studio.tail1234.ts.net';
    for (const vp of [
      { name: 'd1440', width: 1440, height: 900, mobile: false },
      { name: 'm390', width: 390, height: 844, mobile: true },
    ] as const) {
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await loadAndMount(vp, 'ltr', '#connect-mobile');
      await waitFor('document.querySelectorAll("[data-device-id]").length === 2', `${vp.name} devices loaded`);
      await trustedClick('[data-action="pair-device"]');
      await waitFor('Boolean(document.querySelector("#workbench-settings-pair-dialog[open]"))', `${vp.name} dialog open`);
      await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "active"', `${vp.name} 1-click offer active`);

      for (const scheme of ['dark', 'light'] as const) {
        await cdp.evalJs(`document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};`);
        await sleep(80);
        const m = await measureQr();
        assert.ok(m.bgLum > 0.85 && m.rectLum > 0.85, `${vp.name}/${scheme}: QR quiet zone must stay bright (bg=${m.bgLum}, rect=${m.rectLum})`);
        assert.ok(m.fgLum < 0.08, `${vp.name}/${scheme}: QR modules must stay dark (fg=${m.fgLum})`);
        assert.ok(m.contrast >= 12, `${vp.name}/${scheme}: QR contrast >= 12:1 (got ${m.contrast.toFixed(2)})`);
        assert.equal(m.quietOk, true, `${vp.name}/${scheme}: 4-module quiet zone intact`);
        assert.equal(m.serverHidden, false);
        assert.equal(m.serverUrl, 'https://studio.tail1234.ts.net');
        assert.equal(m.serverUrl.includes(activeOfferSecret), false);
        assert.equal(m.hint.includes('Loopback URL'), false);
        assert.equal(m.overflow, 0, `${vp.name}/${scheme}: 0px horizontal overflow`);
        assert.equal(m.csp, 0, `${vp.name}/${scheme}: 0 CSP violations`);
        await saveShot(`pair_qr_${vp.name}_${scheme}.png`);
      }

      if (vp.name === 'd1440') {
        await trustedClick('[data-action="copy-pair-uri"]');
        await waitFor('window.__copiedTexts.length > 0', 'copy-pair-uri copied');
        const copied = await cdp.evalJs<string>('window.__copiedTexts[window.__copiedTexts.length - 1]');
        assert.equal(copied, `https://studio.tail1234.ts.net/pair#code=${activeOfferSecret}`);
      }
    }

    // (b) External-auth URL-only fallback (no auth.device_tokens, auth_modes: ['tailscale']) -> 0 listDevices calls.
    resetFixture();
    helloOverride = { ok: true, instance_id: 'inst_cdp', auth_modes: ['tailscale'], capabilities: ['store.http_v1'] };
    await cdp.send('Page.navigate', { url: 'about:blank' });
    await loadAndMount({ width: 1440, height: 900, mobile: false }, 'ltr', '#qr');
    await cdp.evalJs(`(() => {
      const cur = window.__ra.snap.peek();
      window.__ra.snap.value = {
        ...cur,
        sections: [{
          ...cur.sections[0],
          fields: [
            { ...cur.sections[0].fields[0], effectiveValue: false, source: 'default', modified: false },
            {
              path: 'store.http.public_url', key: 'public_url', title: 'Store Public URL', description: 'Public URL',
              owner: { kind: 'core', id: 'store' }, control: 'text', schema: { type: 'string' },
              defaultValue: '', effectiveValue: 'https://studio.tail1234.ts.net', source: 'user', locked: false, modified: true,
              reload: 'restart', pendingRestart: false, door: 'two-way',
            },
          ],
        }],
      };
    })()`);
    await waitFor('document.querySelector(\'[data-action="show-server-qr"]\') && !document.querySelector(\'[data-action="show-server-qr"]\').hidden', 'show-server-qr visible');
    assert.equal(listDevicesHits, 0, 'external-auth fallback must not call /api/auth/devices');
    await trustedClick('[data-action="show-server-qr"]');
    await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "url-only"', 'url-only dialog open');
    for (const scheme of ['dark', 'light'] as const) {
      await cdp.evalJs(`document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};`);
      await sleep(80);
      const m = await measureQr();
      assert.ok(m.bgLum > 0.85 && m.rectLum > 0.85 && m.fgLum < 0.08 && m.contrast >= 12, `url-only/${scheme}: contrast=${m.contrast}`);
      assert.equal(m.quietOk, true);
      assert.equal(m.serverHidden, true);
      assert.equal(m.overflow, 0);
      assert.equal(m.csp, 0);
      await saveShot(`pair_url_only_d1440_${scheme}.png`);
    }
    await trustedClick('[data-action="copy-pair-uri"]');
    await waitFor('window.__copiedTexts.length > 0', 'url-only copy URL');
    const copiedUrl = await cdp.evalJs<string>('window.__copiedTexts[window.__copiedTexts.length - 1]');
    assert.equal(copiedUrl, 'https://studio.tail1234.ts.net');

    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('5. task-7607: 1-click Pairing Mode, full URL+code QR, Regenerate, Read-only toggle, loopback callout, expiry & auto-poll redemption (1440x900 & 390x844 light/dark)', async () => {
    resetFixture();
    pageErrors.length = 0;
    consoleErrors.length = 0;
    rotateOffers = true;
    activeOfferBaseUrl = 'https://studio.tail1234.ts.net';
    if (PAIR_QR_SHOTS_DIR) mkdirSync(PAIR_QR_SHOTS_DIR, { recursive: true });

    const saveShot = async (name: string): Promise<void> => {
      if (!PAIR_QR_SHOTS_DIR) return;
      await cdp.evalJs(`for (const t of document.querySelectorAll('imp-toast')) t.remove();`);
      await sleep(250);
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
      if (typeof shot['data'] === 'string') {
        writeFileSync(join(PAIR_QR_SHOTS_DIR, name), Buffer.from(shot['data'], 'base64'));
      }
    };

    const readOffer = async () =>
      cdp.evalJs<{
        title: string;
        code: string;
        uri: string;
        serverUrl: string;
        scope: string;
        reachBadge: string;
        reachBadgeHidden: boolean;
        countdown: string;
        qrD: string;
        matchesFullUri: boolean;
        matchesUrlOnly: boolean;
        bgLum: number;
        rectLum: number;
        fgLum: number;
        contrast: number;
        quietOk: boolean;
        loopbackHidden: boolean;
        loopbackText: string;
        overflow: number;
        csp: number;
        inlineStyles: number;
      }>(`(() => {
        const toLum = (cssColor) => {
          const c = document.createElement('canvas');
          c.width = 1; c.height = 1;
          const ctx = c.getContext('2d');
          ctx.fillStyle = cssColor;
          ctx.fillRect(0, 0, 1, 1);
          const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
          const lin = (v) => { const s = v / 255; return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
          return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
        };
        const dlg = document.querySelector('#workbench-settings-pair-dialog');
        const wrap = dlg.querySelector('[data-part="pair-qr"]');
        const svg = wrap.querySelector('svg');
        const rect = svg.querySelector('rect');
        const path = svg.querySelector('path');
        const qrD = path.getAttribute('d') || '';
        const uri = dlg.querySelector('[data-part="pair-uri"]')?.textContent ?? '';
        const srv = dlg.querySelector('[data-part="pair-server-url"]')?.textContent ?? '';
        const sm = window.__ra.settingsMod;
        const fullM = sm.encodeQrMatrix(uri);
        const srvM = srv ? sm.encodeQrMatrix(srv) : null;
        const bgLum = toLum(getComputedStyle(wrap).backgroundColor);
        const rectLum = toLum(getComputedStyle(rect).fill);
        const fgLum = toLum(getComputedStyle(path).fill);
        const vb = (svg.getAttribute('viewBox') || '').split(/\\s+/).map(Number);
        const dim = vb[2] || 0;
        let quietOk = dim >= 29 && vb[3] === dim && qrD.length > 100;
        for (const m of qrD.matchAll(/M(\\d+) (\\d+)h(\\d+)v1h-(\\d+)z/g)) {
          const x = Number(m[1]), y = Number(m[2]), w = Number(m[3]);
          if (x < 4 || y < 4 || x + w > dim - 4 || y >= dim - 4) quietOk = false;
        }
        const lb = dlg.querySelector('[data-part="pair-loopback-callout"]');
        const rb = dlg.querySelector('[data-part="pair-reachability-badge"]');
        return {
          title: dlg.title || '',
          code: dlg.querySelector('[data-part="pair-code"]')?.textContent ?? '',
          uri,
          serverUrl: srv,
          scope: dlg.querySelector('[data-part="pair-offer-scope"]')?.textContent ?? '',
          reachBadge: rb?.textContent ?? '',
          reachBadgeHidden: Boolean(rb?.hidden),
          countdown: dlg.querySelector('[data-part="pair-countdown"]')?.textContent ?? '',
          qrD,
          matchesFullUri: Boolean(fullM && sm.qrMatrixToSvgPath(fullM, 4) === qrD),
          matchesUrlOnly: Boolean(srvM && sm.qrMatrixToSvgPath(srvM, 4) === qrD),
          bgLum,
          rectLum,
          fgLum,
          contrast: (Math.max(rectLum, fgLum) + 0.05) / (Math.min(rectLum, fgLum) + 0.05),
          quietOk,
          loopbackHidden: Boolean(lb?.hidden),
          loopbackText: lb?.textContent ?? '',
          overflow: Math.max(0, dlg.scrollWidth - dlg.clientWidth, document.documentElement.scrollWidth - window.innerWidth),
          csp: window.__cspViolations.length,
          inlineStyles: dlg.querySelectorAll('[data-part="pair-offer"] [style]').length,
        };
      })()`);

    for (const vp of [
      { name: 'd1440', width: 1440, height: 900, mobile: false },
      { name: 'm390', width: 390, height: 844, mobile: true },
    ] as const) {
      activeOfferBaseUrl = 'https://studio.tail1234.ts.net';
      activeOfferTtlSecs = 300;
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await loadAndMount(vp, 'ltr', '#pairing-mode', true);
      await waitFor('document.querySelectorAll("[data-device-id]").length === 2', `${vp.name} devices loaded`);

      // Verify discoverable section heading, CTA, and "pairing" search match before entering Pairing Mode.
      const header = await cdp.evalJs<{ l1: string; cta: string; searchVisible: boolean; overflow: number }>(`(() => {
        const l1 = document.querySelector('[data-disc-key="cat:paired-devices"]')?.textContent ?? '';
        const cta = document.querySelector('[data-action="pair-device"]')?.textContent?.trim() ?? '';
        window.__ra.q.value = 'pairing';
        const searchVisible = !document.querySelector('[data-part="paired-devices"]').hidden;
        window.__ra.q.value = '';
        const overflow = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
        return { l1, cta, searchVisible, overflow };
      })()`);
      assert.match(header.l1, /Device Pairing & Remote Access/);
      assert.equal(header.cta, 'Pair a device');
      assert.equal(header.searchVisible, true);
      assert.equal(header.overflow, 0, `${vp.name} section 0px overflow`);

      // 1-click Pair a device -> immediately mints and renders full <server_url>/pair#code=<CODE> SVG QR.
      await trustedClick('[data-action="pair-device"]');
      await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "active"', `${vp.name} active`);
      for (const scheme of ['dark', 'light'] as const) {
        await cdp.evalJs(`document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};`);
        await sleep(80);
        const o = await readOffer();
        assert.equal(o.title, 'Pairing Mode');
        assert.equal(o.code, activeOfferShort);
        assert.equal(o.uri, `https://studio.tail1234.ts.net/pair#code=${activeOfferSecret}`);
        assert.equal(o.matchesFullUri, true, `${vp.name}/${scheme}: SVG QR encodes full server URL + pairing code`);
        assert.equal(o.matchesUrlOnly, false, `${vp.name}/${scheme}: SVG QR is never URL-only`);
        assert.equal(o.scope, 'owner');
        assert.match(o.countdown, /^Expires in \d+:\d{2}$/);
        assert.ok(o.bgLum > 0.85 && o.rectLum > 0.85 && o.fgLum < 0.08 && o.contrast >= 12, `${vp.name}/${scheme}: contrast=${o.contrast}`);
        assert.equal(o.quietOk, true);
        assert.equal(o.loopbackHidden, true);
        assert.equal(o.reachBadgeHidden, false);
        assert.equal(o.reachBadge, 'Tailscale HTTPS');
        assert.equal(o.overflow, 0, `${vp.name}/${scheme}: 0px horizontal overflow`);
        assert.equal(o.csp, 0, `${vp.name}/${scheme}: 0 CSP violations`);
        assert.equal(o.inlineStyles, 0, `${vp.name}/${scheme}: 0 inline style attributes`);
        await saveShot(`pairing_mode_${vp.name}_${scheme}.png`);
      }

      if (vp.name === 'd1440') {
        const first = await readOffer();
        // 1-click Copy code.
        await trustedClick('[data-action="copy-pair-code"]');
        await waitFor('window.__copiedTexts.length > 0', 'copy-pair-code copied');
        assert.equal(await cdp.evalJs<string>('window.__copiedTexts[window.__copiedTexts.length - 1]'), first.code);

        // Regenerate mints a fresh code and updates the SVG QR + full URL+code payload.
        await trustedClick('[data-action="pair-regenerate"]');
        await waitFor(
          `document.querySelector('[data-part="pair-body"]')?.dataset.pairState === "active" && document.querySelector('[data-part="pair-code"]')?.textContent !== ${JSON.stringify(first.code)}`,
          'regenerated offer active',
        );
        const second = await readOffer();
        assert.notEqual(second.code, first.code);
        assert.notEqual(second.qrD, first.qrD);
        assert.equal(second.uri, `https://studio.tail1234.ts.net/pair#code=${activeOfferSecret}`);
        assert.equal(second.matchesFullUri, true);

        // Read-only toggle re-mints with read_only scope.
        await trustedClick('[data-part="pair-readonly-switch"] [data-part="control"]');
        await waitFor(
          `document.querySelector('[data-part="pair-body"]')?.dataset.pairState === "active" && document.querySelector('[data-part="pair-offer-scope"]')?.textContent === "read_only"`,
          'read_only offer active',
        );
        const third = await readOffer();
        assert.notEqual(third.code, second.code);
        assert.notEqual(third.qrD, second.qrD);
        assert.equal(third.matchesFullUri, true);

        // Same-network LAN offer (web_pair_url: null, matching store_http) defaults to
        // native impromptu:// QR, shows "Same-network LAN" badge, hides loopback warning,
        // and toggles cleanly to http://<lan-ip>:7700/pair#code=... for mobile browsers.
        activeOfferBaseUrl = 'http://192.168.1.42:7700';
        await trustedClick('[data-action="pair-regenerate"]');
        await waitFor(
          `document.querySelector('[data-part="pair-body"]')?.dataset.pairState === "active" && document.querySelector('[data-part="pair-code"]')?.textContent !== ${JSON.stringify(third.code)}`,
          'lan offer active',
        );
        for (const scheme of ['dark', 'light'] as const) {
          await cdp.evalJs(`document.documentElement.dataset.scheme = ${JSON.stringify(scheme)};`);
          await sleep(80);
          const lan = await readOffer();
          assert.equal(
            lan.uri,
            `impromptu://pair?v=1&url=${encodeURIComponent('http://192.168.1.42:7700')}&code=${activeOfferSecret}&iid=inst_cdp`,
          );
          assert.equal(lan.serverUrl, 'http://192.168.1.42:7700');
          assert.equal(lan.matchesFullUri, true);
          assert.equal(lan.loopbackHidden, true);
          assert.equal(lan.reachBadgeHidden, false);
          assert.equal(lan.reachBadge, 'Same-network LAN');
          assert.equal(lan.overflow, 0);
          assert.equal(lan.csp, 0);
          assert.equal(lan.inlineStyles, 0);
          await saveShot(`pairing_mode_lan_d1440_${scheme}.png`);
        }
        await cdp.evalJs(`document.documentElement.dataset.scheme = 'dark';`);
        await trustedClick('[data-part="pair-native-switch"] [data-part="control"]');
        const lanWeb = await readOffer();
        assert.equal(lanWeb.uri, `http://192.168.1.42:7700/pair#code=${activeOfferSecret}`);
        assert.equal(lanWeb.serverUrl, 'http://192.168.1.42:7700');
        assert.equal(lanWeb.matchesFullUri, true);
        assert.equal(lanWeb.reachBadge, 'Same-network LAN');
        assert.equal(lanWeb.loopbackHidden, true);
        await saveShot('pairing_mode_lan_browser_d1440_dark.png');

        // Loopback-only server still shows QR + concise Tailscale/LAN callout.
        activeOfferBaseUrl = null;
        await cdp.evalJs(`document.documentElement.dataset.scheme = 'dark';`);
        await trustedClick('[data-action="pair-regenerate"]');
        await waitFor(
          `document.querySelector('[data-part="pair-body"]')?.dataset.pairState === "active" && document.querySelector('[data-part="pair-code"]')?.textContent !== ${JSON.stringify(lanWeb.code)}`,
          'loopback offer active',
        );
        const lb = await readOffer();
        assert.equal(lb.uri, `${origin}/pair#code=${activeOfferSecret}`);
        assert.equal(lb.matchesFullUri, true);
        assert.equal(lb.loopbackHidden, false);
        assert.equal(lb.reachBadgeHidden, true);
        assert.match(lb.loopbackText, /imp up --tailscale/);
        assert.match(lb.loopbackText, /LAN access/);
        assert.equal(lb.overflow, 0);
        await saveShot('pairing_mode_loopback_d1440_dark.png');

        // Expired -> "Expired — Generate new QR" -> 1-click pair-new mints fresh active QR.
        activeOfferTtlSecs = 1;
        await trustedClick('[data-action="pair-regenerate"]');
        await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "expired"', 'offer expired');
        const exp = await cdp.evalJs<{ title: string; qrKids: number; code: string; btn: string }>(`({
          title: document.querySelector('[data-part="pair-status"]')?.title ?? '',
          qrKids: document.querySelector('[data-part="pair-qr"]')?.children.length ?? 0,
          code: document.querySelector('[data-part="pair-code"]')?.textContent ?? '',
          btn: document.querySelector('[data-action="pair-new"]')?.textContent?.trim() ?? '',
        })`);
        assert.equal(exp.title, 'Expired \u2014 Generate new QR');
        assert.equal(exp.qrKids, 0);
        assert.equal(exp.code, '');
        assert.equal(exp.btn, 'Generate new QR');

        activeOfferTtlSecs = 300;
        await trustedClick('[data-action="pair-new"]');
        await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "active"', 're-minted after expiry');
      } else {
        // Redeem on mobile viewport and verify automatic 3s poll updates Paired Devices list + shows confirmation.
        const redeem = await fetch(`${origin}/api/auth/pair/web`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ code: activeOfferSecret, device_label: 'Alice iPhone', platform: 'ios' }),
        });
        assert.equal(redeem.status, 200);
        await waitFor('document.querySelector(\'[data-part="pair-body"]\')?.dataset.pairState === "consumed"', 'auto-poll consumed', 8000);
        const done = await cdp.evalJs<{ title: string; qrKids: number; labels: string[] }>(`({
          title: document.querySelector('[data-part="pair-status"]')?.title ?? '',
          qrKids: document.querySelector('[data-part="pair-qr"]')?.children.length ?? 0,
          labels: [...document.querySelectorAll('[data-part="device-label"]')].map((el) => el.textContent ?? ''),
        })`);
        assert.equal(done.title, 'Device paired');
        assert.equal(done.qrKids, 0);
        assert.equal(done.labels.length, 3);
        assert.ok(done.labels.includes('Alice iPhone'));
        await trustedClick('[data-action="pair-close"]');
        await waitFor('!document.querySelector("#workbench-settings-pair-dialog[open]")', 'dialog closed after redeem');
      }
    }

    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    assert.deepEqual(httpErrors, [], '0 HTTP >= 400 errors');
    assert.deepEqual(pageErrors, [], '0 page errors');
    assert.deepEqual(consoleErrors, [], '0 console errors');
  });
});
