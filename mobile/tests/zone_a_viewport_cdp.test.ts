// Concise headless-Chrome viewport check for staged mobile/www/ (390x844 & 443x862):
// verifies 0 console/page/HTTP errors, 0px horizontal overflow, >= 44px visible
// interactive touch targets, resolved --imp-* tokens, zero raw <select>, and
// zero DOM-storage writes during Try Demo across onboarding, confirm, switcher,
// offline fallback, settings, and demo views.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { type CdpClient, connectCdp, findChromeBin, resolveTmpParent } from '../../ui/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const WWW_DIR = resolve(process.env['IMP_MOBILE_WWW_DIR'] || resolve(HERE, '../www'));
const SHOT_DIR = process.env['IMP_MOBILE_SHOT_DIR']?.trim() || '';
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();

const MIME: Readonly<Record<string, string>> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const VIEWPORTS = [
  { width: 390, height: 844 },
  { width: 443, height: 862 },
] as const;

const SAMPLE_HANDSHAKE = {
  service: 'impromptu',
  instance_id: 'inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2',
  display_name: 'Home Lab',
  protocol_version: 1,
  min_protocol_version: 1,
  ui_version: '7c3a91e4f0b28d11',
  asset_manifest_hash: '4e8b12c9a03f7715',
  schema_version: 1,
  min_client_schema: 1,
  base_path: '',
  auth_modes: ['device_pair', 'bearer_token', 'cookie'],
  capabilities: ['sse.cursor_vector', 'auth.device_tokens', 'push.relay_e2ee_v1'],
  limits: { max_blob_bytes: 2_097_152, sse_max_gap: 2_000 },
  push: { enabled: true, modes: ['e2ee'], webpush_vapid_pubkey: null },
  oidc: null,
};

interface AuditResult {
  readonly view: string;
  readonly overflowPx: number;
  readonly rawSelects: number;
  readonly tokenBg: string;
  readonly touchMin: string;
  readonly smallTargets: readonly string[];
  readonly targetCount: number;
  readonly localKeys: readonly string[];
  readonly sessionKeys: readonly string[];
}

const AUDIT_EXPR = `(() => {
  const de = document.documentElement;
  const cs = getComputedStyle(de);
  const root = document.getElementById('imp-root');
  const overflowPx = Math.max(0, de.scrollWidth - de.clientWidth, document.body.scrollWidth - de.clientWidth);
  const sel = 'imp-button, imp-input, imp-textarea, imp-select .imp-select-trigger, imp-switch, imp-tabs [role="tab"], .imp-za-server-open, imp-callout .imp-callout-dismiss';
  const smallTargets = [];
  let targetCount = 0;
  for (const el of document.querySelectorAll(sel)) {
    const st = getComputedStyle(el);
    if (st.display === 'none' || st.visibility === 'hidden' || el.hasAttribute('hidden')) continue;
    const r = el.getBoundingClientRect();
    if (r.width === 0 && r.height === 0) continue;
    targetCount += 1;
    if (r.width + 0.5 < 44 || r.height + 0.5 < 44) {
      smallTargets.push(el.tagName.toLowerCase() + '[' + (el.getAttribute('data-testid') || el.getAttribute('aria-label') || (el.textContent || '').trim().slice(0, 20)) + ']=' + Math.round(r.width) + 'x' + Math.round(r.height));
    }
  }
  return {
    view: root?.dataset.zoneAView || '',
    overflowPx,
    rawSelects: document.querySelectorAll('select').length,
    tokenBg: cs.getPropertyValue('--imp-bg').trim(),
    touchMin: cs.getPropertyValue('--imp-touch-min').trim(),
    smallTargets,
    targetCount,
    localKeys: Object.keys(localStorage),
    sessionKeys: Object.keys(sessionStorage),
  };
})()`;

describe('Zone A staged mobile viewport checks (390x844, 443x862)', () => {
  let server: Server | null = null;
  let baseUrl = '';
  let chrome: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  let userDataDir = '';
  const httpErrors: string[] = [];

  before(async () => {
    if (!CHROME) {
      if (REQUIRE_CDP) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary found.');
      return;
    }
    assert.ok(existsSync(join(WWW_DIR, 'index.html')), `Missing staged ${WWW_DIR}/index.html`);
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });

    server = createServer((req, res) => {
      const reqPath = (req.url || '/').split('?', 1)[0]!;
      if (reqPath === '/.well-known/impromptu') {
        res.writeHead(200, { 'content-type': 'application/json', 'cache-control': 'no-store' });
        res.end(JSON.stringify(SAMPLE_HANDSHAKE));
        return;
      }
      const rel = reqPath === '/' ? 'index.html' : reqPath.replace(/^\/+/, '');
      const full = resolve(WWW_DIR, rel);
      if (!full.startsWith(WWW_DIR + '/') || !existsSync(full)) {
        httpErrors.push(`404 ${reqPath}`);
        res.writeHead(404);
        res.end('not found');
        return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(full)] || 'application/octet-stream' });
      res.end(readFileSync(full));
    });
    await new Promise<void>((ok) => server!.listen(0, '127.0.0.1', ok));
    baseUrl = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

    userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-za-cdp-'));
    chrome = spawn(
      CHROME,
      [
        '--headless=new',
        '--no-sandbox',
        '--no-zygote',
        '--disable-setuid-sandbox',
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
        '--remote-debugging-port=0',
        `--user-data-dir=${userDataDir}`,
        'about:blank',
      ],
      {
        stdio: ['ignore', 'ignore', 'pipe'],
        env: { ...process.env, DBUS_SESSION_BUS_ADDRESS: 'disabled:', XDG_RUNTIME_DIR: userDataDir },
      },
    );
    const wsUrl = await new Promise<string>((ok, fail) => {
      let buf = '';
      const timer = setTimeout(() => fail(new Error(`Chrome startup timeout: ${buf}`)), 15_000);
      chrome!.stderr!.on('data', (chunk: Buffer) => {
        buf += chunk.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m) {
          clearTimeout(timer);
          ok(m[1]!);
        }
      });
      chrome!.once('exit', (code) => {
        clearTimeout(timer);
        fail(new Error(`Chrome exited early (${code}): ${buf}`));
      });
    });
    const port = new URL(wsUrl).port;
    const targets = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as Array<{
      type: string;
      webSocketDebuggerUrl: string;
    }>;
    const page = targets.find((t) => t.type === 'page');
    assert.ok(page, 'missing Chrome page target');
    cdp = await connectCdp(page.webSocketDebuggerUrl);
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
  });

  after(async () => {
    cdp?.close();
    if (chrome && chrome.exitCode === null) {
      const exited = new Promise<void>((ok) => chrome!.once('exit', () => ok()));
      chrome.kill('SIGKILL');
      await exited;
    }
    if (server) await new Promise<void>((ok) => server!.close(() => ok()));
    if (userDataDir) rmSync(userDataDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  async function waitForView(expected: string): Promise<void> {
    const deadline = Date.now() + 8_000;
    while (Date.now() < deadline) {
      const cur = await cdp!.eval<string>(`document.getElementById('imp-root')?.dataset.zoneAView || ''`);
      if (cur === expected) return;
      await new Promise((r) => setTimeout(r, 40));
    }
    throw new Error(`Timed out waiting for Zone A view "${expected}"`);
  }

  async function checkView(label: string, expectedView: string, vp: { width: number; height: number }): Promise<AuditResult> {
    await waitForView(expectedView);
    const res = await cdp!.eval<AuditResult>(AUDIT_EXPR);
    assert.equal(res.overflowPx, 0, `${label} @ ${vp.width}x${vp.height}: overflow ${res.overflowPx}px`);
    assert.equal(res.rawSelects, 0, `${label}: raw <select> found`);
    assert.ok(res.tokenBg.length > 0, `${label}: --imp-bg unresolved`);
    assert.equal(res.touchMin, '44px', `${label}: --imp-touch-min=${res.touchMin}`);
    assert.ok(res.targetCount > 0, `${label}: zero interactive targets`);
    assert.deepEqual(res.smallTargets, [], `${label} @ ${vp.width}x${vp.height}: targets < 44px`);
    if (SHOT_DIR) {
      const shot = await cdp!.send<{ data: string }>('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
      writeFileSync(join(SHOT_DIR, `${label}-${vp.width}x${vp.height}.png`), Buffer.from(shot.data, 'base64'));
    }
    return res;
  }

  it('renders every Zone A view with 0px overflow, >= 44px targets, and zero demo storage writes', async (t) => {
    if (!CHROME || !cdp) {
      t.skip('Chrome/Chromium unavailable');
      return;
    }
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        window.__zaErrs = [];
        const origErr = console.error.bind(console);
        console.error = (...args) => { window.__zaErrs.push('console:' + args.map(String).join(' ')); origErr(...args); };
        window.addEventListener('error', (e) => window.__zaErrs.push('err:' + (e.message || e.type)));
        window.addEventListener('unhandledrejection', (e) => window.__zaErrs.push('rej:' + String(e.reason)));
        window.addEventListener('securitypolicyviolation', (e) => window.__zaErrs.push('csp:' + e.violatedDirective + ':' + e.blockedURI));
      })();`,
    });
    for (const vp of VIEWPORTS) {
      httpErrors.length = 0;
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: 2,
        mobile: true,
      });
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await cdp.eval(`localStorage.clear(); sessionStorage.clear();`);
      await cdp.send('Page.reload', { ignoreCache: true });
      await checkView('onboarding', 'onboarding', vp);

      // Enter Try Demo, verify zero localStorage/sessionStorage writes.
      await cdp.eval(`document.querySelector('[data-testid="try-demo-btn"]').click()`);
      const demoRes = await checkView('demo', 'demo', vp);
      assert.deepEqual(demoRes.localKeys, [], 'Try Demo must not write localStorage');
      assert.deepEqual(demoRes.sessionKeys, [], 'Try Demo must not write sessionStorage');

      await cdp.eval(`document.querySelector('[data-testid="exit-demo-btn"]').click()`);
      await waitForView('onboarding');

      // Settings view.
      await cdp.eval(`document.querySelector('[data-testid="open-settings"]').click()`);
      await checkView('settings', 'settings', vp);
      await cdp.eval(`document.querySelector('[data-testid="header-back"]').click()`);
      await waitForView('onboarding');

      // QR pairing URI -> mandatory exact-origin confirmation (with cleartext LAN badge).
      const pairUri = `impromptu://pair?v=1&url=${encodeURIComponent(baseUrl)}&code=K7M4-P9Q2`;
      await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'pair_uri', uri: ${JSON.stringify(pairUri)} } }))`);
      await checkView('confirm-origin', 'confirm_origin', vp);
      await cdp.eval(`document.querySelector('[data-testid="cancel-pair-btn"]').click()`);
      await waitForView('onboarding');

      // Multi-server switcher + missing-Tier-1 Re-pair required + offline fallback card.
      const now = Date.now();
      const reg = {
        v: 1,
        active_pairing_id: '11111111-1111-4111-8111-111111111111',
        instances: [
          {
            pairing_id: '11111111-1111-4111-8111-111111111111',
            instance_id: SAMPLE_HANDSHAKE.instance_id,
            base_url: 'https://home.example.ts.net',
            display_name: 'Home Lab',
            alias: null,
            last_connected_at: now - 120_000,
            last_active_at: now - 30_000,
            handshake: { protocol_version: 1, min_protocol_version: 1, ui_version: '7c3a91e4f0b28d11', auth_modes: ['device_pair'], capabilities: ['push.relay_e2ee_v1'] },
            push: { enabled: true, mode: 'e2ee', relay_url: null, route_id: null, expires_at: null },
            offline_shell: null,
            queued_outbox_count: 3,
            unread_count: 4,
          },
          {
            pairing_id: '22222222-2222-4222-9222-222222222222',
            instance_id: 'inst_0123456789abcdef0123456789abcdef',
            base_url: 'http://192.168.1.42:7700',
            display_name: 'Garage Node',
            alias: 'Workshop',
            last_connected_at: now - 3_600_000,
            last_active_at: now - 3_600_000,
            handshake: { protocol_version: 1, min_protocol_version: 1, ui_version: '1a2b3c4d', auth_modes: ['device_pair'], capabilities: [] },
            push: { enabled: false, mode: null, relay_url: null, route_id: null, expires_at: null },
            offline_shell: null,
            queued_outbox_count: 0,
            unread_count: 0,
          },
        ],
        prefs: { theme: 'system', biometric_lock: false, auto_open_last_instance: false },
      };
      await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'registry_updated', registry: ${JSON.stringify(reg)}, credentialPairingIds: ['11111111-1111-4111-8111-111111111111'] } }))`);
      await cdp.eval(`document.querySelector('[data-testid="header-back"]')?.click()`);
      await checkView('switcher', 'switcher', vp);

      await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'instance_fallback', pairingId: '11111111-1111-4111-8111-111111111111', reason: 'Cached offline shell was evicted. Reconnect to sync.', registry: ${JSON.stringify(reg)} } }))`);
      await checkView('offline', 'status', vp);

      const errs = await cdp.eval<string[]>(`window.__zaErrs || []`);
      assert.deepEqual(errs, [], `runtime/CSP errors @ ${vp.width}x${vp.height}`);
      assert.deepEqual(httpErrors, [], `HTTP errors @ ${vp.width}x${vp.height}`);
    }
  });
});
