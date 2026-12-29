// Headless-Chrome viewport, safe-area, theme, @imp/components, and flow checks for
// staged mobile/www/ across phone (375x812, 393x852, 430x932, 443x862), iPad (768x1024),
// and desktop/split (1440x900) viewports.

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
const BUNDLE_DIR = resolve(process.env['IMP_MOBILE_BUNDLE_DIR'] || resolve(HERE, '../bundle'));
const DEMO_BIN = process.env['IMP_MOBILE_DEMO_BIN']?.trim() || '';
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

interface ViewportSpec {
  readonly width: number;
  readonly height: number;
  readonly mobile: boolean;
  readonly insetTop: number;
  readonly insetBottom: number;
  readonly fullFlows?: boolean;
  readonly shoot?: boolean;
}

const VIEWPORTS: readonly ViewportSpec[] = [
  { width: 375, height: 812, mobile: true, insetTop: 47, insetBottom: 34 },
  { width: 390, height: 844, mobile: true, insetTop: 59, insetBottom: 34, shoot: true },
  { width: 393, height: 852, mobile: true, insetTop: 59, insetBottom: 34, fullFlows: true, shoot: true },
  { width: 430, height: 932, mobile: true, insetTop: 59, insetBottom: 34 },
  { width: 443, height: 862, mobile: true, insetTop: 59, insetBottom: 34, shoot: true },
  { width: 768, height: 1024, mobile: true, insetTop: 24, insetBottom: 20, shoot: true },
  { width: 1440, height: 900, mobile: false, insetTop: 0, insetBottom: 0, shoot: true },
];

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
  readonly theme: string;
  readonly overflowPx: number;
  readonly rawSelects: number;
  readonly tokenBg: string;
  readonly touchMin: string;
  readonly hasBrandMark: boolean;
  readonly hasShell: boolean;
  readonly hasPane: boolean;
  readonly topSlotTop: number;
  readonly topSlotBottom: number;
  readonly topSlotBg: string;
  readonly topbarTop: number;
  readonly mainTop: number;
  readonly mainOverflowY: string;
  readonly hasBottombar: boolean;
  readonly botSlotBottom: number;
  readonly botInnerBottom: number;
  readonly bodyPadBottom: number;
  readonly innerHeight: number;
  readonly smallTargets: readonly string[];
  readonly targetCount: number;
  readonly localKeys: readonly string[];
  readonly sessionKeys: readonly string[];
}

const AUDIT_EXPR = `(() => {
  const de = document.documentElement;
  const cs = getComputedStyle(de);
  const root = document.getElementById('imp-root');
  let overflowPx = Math.max(0, de.scrollWidth - de.clientWidth, document.body.scrollWidth - de.clientWidth);
  for (const box of document.querySelectorAll('.imp-za-shell, .imp-za-topbar, .imp-za-scroll, .imp-za-bottombar, .imp-za-dock')) {
    const r = box.getBoundingClientRect();
    if (r.width === 0) continue;
    overflowPx = Math.max(overflowPx, box.scrollWidth - box.clientWidth);
  }
  const sel = [
    'imp-button',
    'imp-input',
    'imp-textarea',
    'imp-select .imp-select-trigger',
    'imp-switch',
    'imp-chip',
    'imp-row[interactive]',
    '.imp-za-icon-btn',
    '.imp-za-breadcrumb-link',
    'imp-callout .imp-callout-dismiss',
    'imp-drawer .imp-drawer-close',
    'imp-menu .imp-menu-item',
  ].join(', ');
  const smallTargets = [];
  let targetCount = 0;
  for (const el of document.querySelectorAll(sel)) {
    const st = getComputedStyle(el);
    if (st.display === 'none' || st.visibility === 'hidden' || el.hasAttribute('hidden')) continue;
    if (el.closest('imp-popover:not([open]), imp-menu:not([open]), imp-dialog:not([open]), imp-drawer:not([open])')) continue;
    const r = el.getBoundingClientRect();
    if (r.width === 0 && r.height === 0) continue;
    targetCount += 1;
    if (r.width + 0.5 < 44 || r.height + 0.5 < 44) {
      smallTargets.push(el.tagName.toLowerCase() + '[' + (el.getAttribute('data-testid') || el.getAttribute('aria-label') || (el.textContent || '').trim().slice(0, 20)) + ']=' + Math.round(r.width) + 'x' + Math.round(r.height));
    }
  }
  const topSlot = document.querySelector('.imp-za-shell > [data-slot="topbar"]');
  const topbar = document.querySelector('.imp-za-topbar');
  const main = document.querySelector('.imp-za-shell > [data-slot="main"]');
  const botSlot = document.querySelector('.imp-za-shell > [data-slot="bottombar"]');
  const hasBottombar = Boolean(botSlot && !botSlot.hasAttribute('hidden'));
  const botInner = hasBottombar ? botSlot.firstElementChild : null;
  const bodyEl = document.querySelector('.imp-za-body');
  const tsr = topSlot?.getBoundingClientRect();
  const tbr = topbar?.getBoundingClientRect();
  const mr = main?.getBoundingClientRect();
  const bsr = botSlot?.getBoundingClientRect();
  const bir = botInner?.getBoundingClientRect();
  return {
    view: root?.dataset.zoneAView || '',
    theme: de.getAttribute('data-theme') || '',
    overflowPx,
    rawSelects: document.querySelectorAll('select').length,
    tokenBg: cs.getPropertyValue('--imp-bg').trim(),
    touchMin: cs.getPropertyValue('--imp-touch-min').trim(),
    hasBrandMark: Boolean(document.querySelector('svg[data-imp-logo-mark="brand"] path[d="M24 24H36V52H28V30H24Z"]')),
    hasShell: Boolean(document.querySelector('imp-shell.imp-za-shell')),
    hasPane: Boolean(document.querySelector('imp-shell imp-pane')),
    topSlotTop: tsr ? tsr.top : -1,
    topSlotBottom: tsr ? tsr.bottom : -1,
    topSlotBg: topSlot ? getComputedStyle(topSlot).backgroundColor : '',
    topbarTop: tbr ? tbr.top : -1,
    mainTop: mr ? mr.top : -1,
    mainOverflowY: main ? getComputedStyle(main).overflowY : '',
    hasBottombar,
    botSlotBottom: bsr ? bsr.bottom : -1,
    botInnerBottom: bir ? bir.bottom : -1,
    bodyPadBottom: bodyEl ? parseFloat(getComputedStyle(bodyEl).paddingBottom) || 0 : -1,
    innerHeight: window.innerHeight,
    smallTargets,
    targetCount,
    localKeys: Object.keys(localStorage),
    sessionKeys: Object.keys(sessionStorage),
  };
})()`;

function buildSampleRegistry(now: number) {
  return {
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
}

describe('Zone A staged viewport, safe-area, theme & flow checks', () => {
  let server: Server | null = null;
  let baseUrl = '';
  let chrome: ChildProcess | null = null;
  let cdp: CdpClient | null = null;
  let userDataDir = '';
  const httpErrors: string[] = [];
  const httpRequests: string[] = [];

  before(async () => {
    if (!CHROME) {
      if (REQUIRE_CDP) throw new Error('IMP_REQUIRE_CDP=1 but no Chrome/Chromium binary found.');
      return;
    }
    assert.ok(existsSync(join(WWW_DIR, 'index.html')), `Missing staged ${WWW_DIR}/index.html`);
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });

    server = createServer((req, res) => {
      const reqPath = (req.url || '/').split('?', 1)[0]!;
      httpRequests.push(reqPath);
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
    await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        window.__zaErrs = [];
        window.__zaStorageWrites = [];
        const origErr = console.error.bind(console);
        console.error = (...args) => { window.__zaErrs.push('console:' + args.map(String).join(' ')); origErr(...args); };
        window.addEventListener('error', (e) => window.__zaErrs.push('err:' + (e.message || e.type)));
        window.addEventListener('unhandledrejection', (e) => window.__zaErrs.push('rej:' + String(e.reason)));
        window.addEventListener('securitypolicyviolation', (e) => window.__zaErrs.push('csp:' + e.violatedDirective + ':' + e.blockedURI));
        for (const fn of ['setItem', 'removeItem', 'clear']) {
          const orig = Storage.prototype[fn];
          Storage.prototype[fn] = function(...args) {
            window.__zaStorageWrites.push(fn + ':' + String(args[0] ?? ''));
            return orig.apply(this, args);
          };
        }
      })();`,
    });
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

  async function waitFor(expr: string, label: string): Promise<void> {
    const deadline = Date.now() + 8_000;
    while (Date.now() < deadline) {
      if (await cdp!.eval<boolean>(expr)) return;
      await new Promise((r) => setTimeout(r, 35));
    }
    throw new Error(`Timed out waiting for ${label}`);
  }

  async function waitForView(expected: string): Promise<void> {
    await waitFor(`document.getElementById('imp-root')?.dataset.zoneAView === ${JSON.stringify(expected)}`, `view "${expected}"`);
    await cdp!.eval(`Promise.race([
      Promise.allSettled(document.getAnimations({ subtree: true }).map((a) => a.finished)),
      new Promise((r) => setTimeout(r, 400)),
    ]).then(() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))))`);
  }

  async function applyInsets(top: number, bottom: number, kb = 0): Promise<void> {
    await cdp!.eval(`(() => {
      const r = document.documentElement;
      r.style.setProperty('--imp-inset-top', '${top}px');
      r.style.setProperty('--imp-inset-right', '0px');
      r.style.setProperty('--imp-inset-bottom', '${bottom}px');
      r.style.setProperty('--imp-inset-left', '0px');
      r.style.setProperty('--imp-inset-kb', '${kb}px');
      window.dispatchEvent(new Event('resize'));
    })()`);
    await cdp!.eval(`new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))`);
  }

  async function shoot(name: string, vp: ViewportSpec): Promise<void> {
    if (!SHOT_DIR || !vp.shoot) return;
    const shot = await cdp!.send<{ data: string }>('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false });
    writeFileSync(join(SHOT_DIR, `${name}-${vp.width}x${vp.height}.png`), Buffer.from(shot.data, 'base64'));
  }

  async function checkView(
    label: string,
    expectedView: string,
    vp: ViewportSpec,
    opts: { readonly expectedTheme?: string; readonly capture?: boolean } = {},
  ): Promise<AuditResult> {
    await waitForView(expectedView);
    const res = await cdp!.eval<AuditResult>(AUDIT_EXPR);
    const tag = `${label} @ ${vp.width}x${vp.height}`;
    assert.equal(res.theme, opts.expectedTheme ?? 'terminal-one-dark', `${tag}: unexpected data-theme`);
    assert.equal(res.overflowPx, 0, `${tag}: overflow ${res.overflowPx}px`);
    assert.equal(res.rawSelects, 0, `${tag}: raw <select> found`);
    assert.ok(res.tokenBg.length > 0, `${tag}: --imp-bg unresolved`);
    assert.equal(res.touchMin, '44px', `${tag}: --imp-touch-min=${res.touchMin}`);
    assert.equal(
      res.hasBrandMark,
      expectedView === 'settings',
      `${tag}: Concept B5 brand mark must render in settings (not topbar, matching Workbench)`,
    );
    assert.equal(res.hasShell, true, `${tag}: missing <imp-shell>`);
    assert.equal(res.hasPane, true, `${tag}: missing <imp-pane>`);
    assert.ok(Math.abs(res.topSlotTop) <= 1, `${tag}: topbar slot top=${res.topSlotTop}`);
    assert.ok(res.topSlotBg && res.topSlotBg !== 'transparent' && res.topSlotBg !== 'rgba(0, 0, 0, 0)', `${tag}: topbar not opaque (${res.topSlotBg})`);
    assert.ok(Math.abs(res.topbarTop - vp.insetTop) <= 1, `${tag}: topbarTop=${res.topbarTop} expected ${vp.insetTop}`);
    assert.ok(res.mainTop + 1 >= res.topSlotBottom, `${tag}: mainTop=${res.mainTop} overlaps topSlotBottom=${res.topSlotBottom}`);
    assert.equal(res.mainOverflowY, 'clip', `${tag}: main must clip scrolled content`);
    if (res.hasBottombar) {
      assert.ok(Math.abs(res.botSlotBottom - res.innerHeight) <= 1, `${tag}: botSlotBottom=${res.botSlotBottom} vs ${res.innerHeight}`);
      assert.ok(
        Math.abs((res.innerHeight - res.botInnerBottom) - vp.insetBottom) <= 1,
        `${tag}: bottom clearance=${res.innerHeight - res.botInnerBottom} expected ${vp.insetBottom}`,
      );
    } else if (res.bodyPadBottom >= 0) {
      assert.ok(res.bodyPadBottom + 0.5 >= vp.insetBottom + 24, `${tag}: bodyPadBottom=${res.bodyPadBottom} < ${vp.insetBottom + 24}`);
    }
    assert.ok(res.targetCount > 0, `${tag}: zero interactive targets`);
    assert.deepEqual(res.smallTargets, [], `${tag}: targets < 44px`);
    if (opts.capture !== false) await shoot(label, vp);
    return res;
  }

  async function typeIntoImpInput(testId: string, value: string): Promise<void> {
    await cdp!.eval(`(() => {
      const host = document.querySelector('[data-testid="${testId}"]');
      const ctrl = host.querySelector('input, [data-part="control"]');
      ctrl.focus();
      ctrl.value = ${JSON.stringify(value)};
      ctrl.dispatchEvent(new Event('input', { bubbles: true }));
    })()`);
  }

  async function pickSelectOption(testId: string, value: string): Promise<void> {
    await cdp!.eval(`document.querySelector('[data-testid="${testId}"] .imp-select-trigger').click()`);
    await waitFor(`Boolean(document.querySelector('[data-testid="${testId}"] [role="option"][data-value="${value}"]'))`, `option ${value}`);
    await cdp!.eval(`document.querySelector('[data-testid="${testId}"] [role="option"][data-value="${value}"]').click()`);
  }

  it('renders Workbench-aligned Zone A views with safe-area clearance, 0px overflow, >= 44px targets, and zero demo storage/network I/O', async (t) => {
    if (!CHROME || !cdp) {
      t.skip('Chrome/Chromium unavailable');
      return;
    }

    for (const vp of VIEWPORTS) {
      httpErrors.length = 0;
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: 2,
        mobile: vp.mobile,
      });
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await cdp.eval(`localStorage.clear(); sessionStorage.clear();`);
      await cdp.send('Page.reload', { ignoreCache: true });
      await waitFor(`document.getElementById('imp-root')?.dataset.zoneAReady === '1'`, 'zoneAReady');
      await applyInsets(vp.insetTop, vp.insetBottom);

      // 1. Onboarding: default theme, above-the-fold Try Demo, zero boot storage writes.
      const obRes = await checkView('onboarding', 'onboarding', vp);
      assert.deepEqual(await cdp.eval<string[]>(`window.__zaStorageWrites`), [], 'boot must not write DOM storage');
      const tryDemoAboveFold = await cdp.eval<boolean>(`(() => {
        const r = document.querySelector('[data-testid="try-demo-btn"]').getBoundingClientRect();
        return r.top >= 0 && r.bottom <= window.innerHeight - ${vp.insetBottom} + 1;
      })()`);
      assert.equal(tryDemoAboveFold, true, `Try Demo must be above the fold @ ${vp.width}x${vp.height}`);

      // Verify mid-scroll keeps topbar pinned & opaque over the Dynamic Island/status bar.
      if (vp.insetTop > 0) {
        const scrollCheck = await cdp.eval<{ winY: number; topbarTop: number; hitInTopbar: boolean; scrolled: number }>(`(() => {
          const sc = document.querySelector('.imp-za-scroll');
          sc.scrollTop = 200;
          const hit = document.elementFromPoint(Math.floor(window.innerWidth / 2), Math.floor(${vp.insetTop} / 2));
          const res = {
            winY: window.scrollY,
            topbarTop: document.querySelector('.imp-za-topbar').getBoundingClientRect().top,
            hitInTopbar: Boolean(hit && hit.closest('[data-slot="topbar"]')),
            scrolled: sc.scrollTop,
          };
          sc.scrollTop = 0;
          return res;
        })()`);
        assert.equal(scrollCheck.winY, 0, 'outer window must never scroll');
        assert.ok(Math.abs(scrollCheck.topbarTop - vp.insetTop) <= 1, 'topbar must stay pinned mid-scroll');
        assert.equal(scrollCheck.hitInTopbar, true, 'status-bar/Dynamic Island zone must stay covered by topbar');
      }

      // 2. Try Demo handoff: launches native embedded Impromptu UI + demo.sqlite with
      // zero bespoke Zone A demo screens, zero DOM storage writes, and zero network requests.
      const reqCountBeforeDemo = httpRequests.length;
      assert.equal(await cdp.eval<boolean>(`Boolean(document.querySelector('[data-testid="demo-messages"]'))`), false);
      await cdp.eval(`document.querySelector('[data-testid="try-demo-btn"]').click()`);
      await waitFor(`document.getElementById('imp-root')?.dataset.demoActive === '1'`, 'native demo handoff active');
      await checkView('onboarding-demo-handoff', 'onboarding', vp, { capture: false });
      await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'demo_exited' } }))`);
      await waitFor(`!document.getElementById('imp-root')?.dataset.demoActive`, 'native demo exited');
      assert.deepEqual(await cdp.eval<string[]>(`window.__zaStorageWrites`), [], `Try Demo must make zero DOM storage writes @ ${vp.width}x${vp.height}`);
      assert.deepEqual(httpRequests.slice(reqCountBeforeDemo), [], `Try Demo must make zero network requests @ ${vp.width}x${vp.height}`);

      // 3. Pairing flows (probe, paste link, 8-char code + device label, QR origin gate).
      if (vp.fullFlows) {
        await cdp.eval(`document.querySelector('[data-testid="toggle-qr-paste"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-testid="qr-uri-input"]'))`, 'qr paste input');
        await typeIntoImpInput('server-url-input', baseUrl);
        await cdp.eval(`document.querySelector('[data-testid="probe-server-btn"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-testid="probe-verified"]'))`, 'probe verified');
        await typeIntoImpInput('pair-code-input', 'k7m4p9q2');
        const formatted = await cdp.eval<string>(`document.querySelector('[data-testid="pair-code-input"]').value`);
        assert.equal(formatted, 'K7M4-P9Q2');
        await typeIntoImpInput('device-label-input', 'Test iPhone');
        await checkView('onboarding-probed', 'onboarding', vp);
        await cdp.eval(`document.querySelector('[data-testid="prepare-pair-btn"]').click()`);
        await checkView('confirm-origin', 'confirm_origin', vp);
        const hasLabel = await cdp.eval<boolean>(`document.querySelector('[data-testid="origin-confirm-card"]').textContent.includes('Test iPhone')`);
        assert.equal(hasLabel, true);
        await cdp.eval(`document.querySelector('[data-testid="cancel-pair-btn"]').click()`);
        await waitForView('onboarding');
      } else {
        const pairUri = `impromptu://pair?v=1&url=${encodeURIComponent(baseUrl)}&code=K7M4-P9Q2`;
        await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'pair_uri', uri: ${JSON.stringify(pairUri)} } }))`);
        await checkView('confirm-origin', 'confirm_origin', vp);
        await cdp.eval(`document.querySelector('[data-testid="cancel-pair-btn"]').click()`);
        await waitForView('onboarding');
      }

      // 4. Settings view + canonical default dark, system light/dark, & theme preset parity.
      await cdp.eval(`document.querySelector('[data-testid="open-settings"]').click()`);
      const settingsDark = await checkView('settings', 'settings', vp);
      if (vp.fullFlows) {
        // Default scheme is canonical `dark` (matches live server DEFAULT_UI_COLOR_SCHEME),
        // so daytime OS light mode does not flip Zone A until user chooses `system` or `light`.
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
        const settingsDefaultUnderLightOs = await checkView('settings-default-dark', 'settings', vp, { capture: false });
        assert.equal(
          settingsDefaultUnderLightOs.topSlotBg,
          settingsDark.topSlotBg,
          'default dark scheme must stay tethered to canonical dark surface-1 under light OS',
        );
        // Switching to `system` follows OS light/dark dynamically.
        await pickSelectOption('settings-theme-select', 'system');
        const settingsLight = await checkView('settings-light', 'settings', vp);
        assert.notEqual(settingsLight.topSlotBg, settingsDark.topSlotBg, 'system light/dark must change resolved surface-1');
        assert.equal(settingsDark.topSlotBg, obRes.topSlotBg);
        // Explicit theme preset & scheme switching + WCAG AA contrast (>= 4.5:1) in both dark & light.
        for (const scheme of ['dark', 'light'] as const) {
          await pickSelectOption('settings-theme-select', scheme);
          await waitFor(`document.documentElement.getAttribute('data-scheme') === '${scheme}'`, `explicit ${scheme}`);
          const ratio = await cdp.eval<number>(`(() => {
            const ctx = document.createElement('canvas').getContext('2d');
            const toLin = (css) => {
              ctx.clearRect(0, 0, 1, 1);
              ctx.fillStyle = css;
              ctx.fillRect(0, 0, 1, 1);
              return [...ctx.getImageData(0, 0, 1, 1).data].slice(0, 3).map((n) => {
                const c = n / 255;
                return c <= 0.04045 ? c / 12.92 : Math.pow((c + 0.055) / 1.055, 2.4);
              });
            };
            const lum = ([r, g, b]) => 0.2126 * r + 0.7152 * g + 0.0722 * b;
            const fg = lum(toLin(getComputedStyle(document.body).color));
            const bg = lum(toLin(getComputedStyle(document.querySelector('[data-slot="topbar"]')).backgroundColor));
            const [hi, lo] = fg > bg ? [fg, bg] : [bg, fg];
            return (hi + 0.05) / (lo + 0.05);
          })()`);
          assert.ok(ratio >= 4.5, `WCAG AA contrast failed in ${scheme}: ${ratio.toFixed(2)}:1`);
        }
        await pickSelectOption('settings-theme-preset-select', 'warm-paper');
        await checkView('settings-warm-paper', 'settings', vp, { expectedTheme: 'warm-paper', capture: false });
        await pickSelectOption('settings-theme-preset-select', 'terminal-one-dark');
        await pickSelectOption('settings-theme-select', 'light');
        await waitFor(`document.documentElement.getAttribute('data-scheme') === 'light'`, 'explicit light scheme');
        await cdp.eval(`document.querySelector('[data-testid="header-back"]').click()`);
        await checkView('onboarding-light', 'onboarding', vp);
        await cdp.eval(`document.querySelector('[data-testid="open-settings"]').click()`);
        await waitForView('settings');
        // Verify Settings exposes UI Bundle hot-reload + Reset Demo Store controls with 0px overflow.
        const settingsControls = await cdp.eval<{ check: boolean; pin: boolean; resetUi: boolean; resetDemo: boolean }>(`(() => ({
          check: Boolean(document.querySelector('[data-testid="settings-ui-bundle-check"]')),
          pin: Boolean(document.querySelector('[data-testid="settings-ui-bundle-pin"]')),
          resetUi: Boolean(document.querySelector('[data-testid="settings-ui-bundle-reset"]')),
          resetDemo: Boolean(document.querySelector('[data-testid="settings-reset-demo"]')),
        }))()`);
        assert.deepEqual(settingsControls, { check: true, pin: true, resetUi: true, resetDemo: true });
        await checkView('settings-light', 'settings', vp);
        await pickSelectOption('settings-theme-select', 'dark');
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
      }
      await cdp.eval(`document.querySelector('[data-testid="header-back"]').click()`);
      await waitForView('onboarding');

      // 5. Multi-server switcher + overflow <imp-menu> + offline fallback <imp-state-card>.
      const reg = buildSampleRegistry(Date.now());
      await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'registry_updated', registry: ${JSON.stringify(reg)}, credentialPairingIds: ['11111111-1111-4111-8111-111111111111'] } }))`);
      await cdp.eval(`document.querySelector('[data-testid="header-back"]')?.click()`);
      await checkView('switcher', 'switcher', vp);
      if (vp.fullFlows) {
        const pid = '11111111-1111-4111-8111-111111111111';
        await cdp.eval(`document.querySelector('[data-testid="server-menu-${pid}"]').click()`);
        await waitFor(`Boolean(document.querySelector('imp-menu[data-testid="server-menu-list-${pid}"][open]'))`, 'server menu');
        await checkView('switcher-menu', 'switcher', vp, { capture: false });
        await cdp.eval(`(() => {
          const items = [...document.querySelectorAll('imp-menu[open] [role="menuitem"]')];
          items.find((i) => i.textContent.includes('Rename'))?.click();
        })()`);
        await waitFor(`Boolean(document.querySelector('imp-dialog[open] [data-testid="rename-alias-input"]'))`, 'rename dialog');
        await cdp.eval(`document.querySelector('imp-dialog[open] imp-button[variant="ghost"]').click()`);
        await cdp.eval(`document.querySelector('[data-testid="server-menu-${pid}"]').click()`);
        await waitFor(`Boolean(document.querySelector('imp-menu[data-testid="server-menu-list-${pid}"][open]'))`, 'server menu 2');
        await cdp.eval(`(() => {
          const items = [...document.querySelectorAll('imp-menu[open] [role="menuitem"]')];
          items.find((i) => i.textContent.includes('Disconnect'))?.click();
        })()`);
        await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open]'))`, 'disconnect confirm gate');
        await cdp.eval(`document.querySelector('imp-confirm-gate[open]').remove()`);
      }

      await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'instance_fallback', pairingId: '11111111-1111-4111-8111-111111111111', reason: 'Cached offline shell was evicted. Reconnect to sync.', registry: ${JSON.stringify(reg)} } }))`);
      await checkView('offline', 'status', vp);
      assert.equal(await cdp.eval<boolean>(`Boolean(document.querySelector('imp-state-card[data-testid="status-card"]'))`), true);

      const errs = await cdp.eval<string[]>(`window.__zaErrs || []`);
      assert.deepEqual(errs, [], `runtime/CSP errors @ ${vp.width}x${vp.height}`);
      assert.deepEqual(httpErrors, [], `HTTP errors @ ${vp.width}x${vp.height}`);
    }
  });

  it('handles dual-format /pair#code= paste, symmetric toggle, and Tailscale-unreachable retry card @ 375x812 & 443x862 (LTR & RTL)', async (t) => {
    if (!CHROME || !cdp) {
      t.skip('Chrome/Chromium unavailable');
      return;
    }

    const secret = 'Cd3_Ef4-Gh5Ij6Kl7Mn8Op';
    const injected = await cdp.send<{ identifier: string }>('Page.addScriptToEvaluateOnNewDocument', {
      source: `(() => {
        const hs = ${JSON.stringify(SAMPLE_HANDSHAKE)};
        const emptyReg = {
          v: 1,
          active_pairing_id: null,
          instances: [],
          prefs: { theme: 'dark', biometric_lock: false, auto_open_last_instance: false },
        };
        window.__tsBridge = {
          reachable: false,
          scans: 0,
          probes: [],
          exchanges: [],
          saves: [],
          reg: emptyReg,
          creds: [],
        };
        window.webkit = {
          messageHandlers: {
            impZoneA: {
              async postMessage(env) {
                const st = window.__tsBridge;
                switch (env.op) {
                  case 'registry.load':
                    return { registry: st.reg, credentialPairingIds: st.creds };
                  case 'registry.save':
                    st.reg = env.args.registry;
                    st.saves.push(JSON.stringify(env.args.registry));
                    return { ok: true };
                  case 'pair.scanQr':
                    st.scans += 1;
                    return { uri: null };
                  case 'server.probe':
                    st.probes.push(env.args.baseUrl);
                    if (!st.reachable) {
                      return { status: 'unreachable', baseUrl: env.args.baseUrl, error: 'DNS lookup failed (tailnet offline).' };
                    }
                    return {
                      status: 'ok',
                      baseUrl: env.args.baseUrl,
                      handshake: { ...hs, base_path: env.args.baseUrl.endsWith('/imp') ? '/imp' : '' },
                    };
                  case 'pair.exchange':
                    st.exchanges.push({ baseUrl: env.args.baseUrl, code: env.args.code });
                    st.creds = [env.args.pairingId];
                    return {
                      pairingId: env.args.pairingId,
                      deviceId: 'dev_cdp_ts',
                      instanceId: env.args.expectedInstanceId,
                      principal: 'human:owner',
                      scopes: ['owner'],
                    };
                  case 'instance.open':
                    return { state: 'opened_online' };
                  default:
                    return { ok: true };
                }
              },
            },
          },
        };
      })();`,
    });

    try {
      const phoneVps: readonly ViewportSpec[] = [
        { width: 375, height: 812, mobile: true, insetTop: 47, insetBottom: 34, shoot: true },
        { width: 443, height: 862, mobile: true, insetTop: 59, insetBottom: 34, shoot: true },
      ];
      for (const vp of phoneVps) {
        httpErrors.length = 0;
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
        await cdp.send('Emulation.setDeviceMetricsOverride', {
          width: vp.width,
          height: vp.height,
          deviceScaleFactor: 2,
          mobile: true,
        });
        await cdp.send('Page.navigate', { url: `${baseUrl}/` });
        await cdp.eval(`localStorage.clear(); sessionStorage.clear();`);
        await cdp.send('Page.reload', { ignoreCache: true });
        await waitFor(`document.getElementById('imp-root')?.dataset.zoneAReady === '1'`, 'zoneAReady (ts)');
        await applyInsets(vp.insetTop, vp.insetBottom);

        // Symmetric Paste link toggle: 1st click opens, 2nd closes + restores focus, 3rd reopens, Escape closes.
        assert.equal(await cdp.eval<string>(`document.querySelector('[data-testid="toggle-qr-paste"]').getAttribute('aria-expanded')`), 'false');
        await cdp.eval(`document.querySelector('[data-testid="toggle-qr-paste"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-testid="qr-uri-input"]'))`, 'qr paste open 1');
        assert.equal(await cdp.eval<string>(`document.querySelector('[data-testid="toggle-qr-paste"]').getAttribute('aria-expanded')`), 'true');
        await cdp.eval(`document.querySelector('[data-testid="toggle-qr-paste"] imp-icon').click()`);
        await waitFor(`!document.querySelector('[data-testid="qr-uri-input"]')`, 'qr paste closed 2');
        assert.equal(await cdp.eval<boolean>(`document.activeElement?.closest('[data-testid="toggle-qr-paste"]') !== null`), true);
        await cdp.eval(`document.querySelector('[data-testid="toggle-qr-paste"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-testid="qr-uri-input"]'))`, 'qr paste open 3');
        await cdp.eval(`document.querySelector('[data-testid="qr-uri-input"] input, [data-testid="qr-uri-input"] [data-part="control"]').dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))`);
        await waitFor(`!document.querySelector('[data-testid="qr-uri-input"]')`, 'qr paste closed Escape');
        assert.equal(await cdp.eval<boolean>(`document.activeElement?.closest('[data-testid="toggle-qr-paste"]') !== null`), true);

        // Long IPv6 Tailscale ULA via manual paste: unreachable card fits 0px overflow in LTR & RTL, >= 44px targets.
        await cdp.eval(`document.querySelector('[data-testid="toggle-qr-paste"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-testid="qr-uri-input"]'))`, 'qr paste open ipv6');
        await typeIntoImpInput('qr-uri-input', `https://[fd7a:115c:a1e0:ab12:4843:cd96:6258:b240]:8443/pair#code=${secret}`);
        await cdp.eval(`document.querySelector('[data-testid="qr-uri-submit"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-testid="tailscale-retry-card"]'))`, 'tailscale retry card ipv6');
        await checkView('tailscale-retry-ipv6', 'onboarding', vp, { capture: false });
        await cdp.eval(`document.documentElement.setAttribute('dir', 'rtl')`);
        await checkView('tailscale-retry-ipv6-rtl', 'onboarding', vp, { capture: false });
        await cdp.eval(`document.documentElement.removeAttribute('dir')`);

        // Cancel dismisses immediately and wipes held code without storage writes or exchange.
        await cdp.eval(`document.querySelector('[data-testid="tailscale-cancel-btn"]').click()`);
        await waitFor(`!document.querySelector('[data-testid="tailscale-retry-card"]')`, 'retry card cancelled');

        // Host edit while retry card is shown clears the card immediately without losing input focus.
        await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'pair_uri', uri: ${JSON.stringify(`https://box.tail1234.ts.net/imp/pair#code=${secret}`)} } }))`);
        await waitFor(`Boolean(document.querySelector('[data-testid="tailscale-retry-card"]'))`, 'tailscale retry card dns');
        await checkView('tailscale-retry', 'onboarding', vp);
        const cardAudit = await cdp.eval<{
          text: string;
          hasSecretInDom: boolean;
          retryW: number;
          retryH: number;
          cancelW: number;
          cancelH: number;
          scans: number;
          exchanges: number;
          saves: number;
          storageWrites: string[];
        }>(`(() => {
          const card = document.querySelector('[data-testid="tailscale-retry-card"]');
          const rr = document.querySelector('[data-testid="tailscale-retry-btn"]').getBoundingClientRect();
          const cr = document.querySelector('[data-testid="tailscale-cancel-btn"]').getBoundingClientRect();
          const vals = [...document.querySelectorAll('input, textarea')].map((n) => n.value).join(' ');
          return {
            text: card?.textContent || '',
            hasSecretInDom: document.body.innerHTML.includes(${JSON.stringify(secret)}) || vals.includes(${JSON.stringify(secret)}),
            retryW: rr.width,
            retryH: rr.height,
            cancelW: cr.width,
            cancelH: cr.height,
            scans: window.__tsBridge.scans,
            exchanges: window.__tsBridge.exchanges.length,
            saves: window.__tsBridge.saves.length,
            storageWrites: window.__zaStorageWrites,
          };
        })()`);
        assert.match(cardAudit.text, /installed/i);
        assert.match(cardAudit.text, /same tailnet/i);
        assert.match(cardAudit.text, /connected/i);
        assert.equal(cardAudit.hasSecretInDom, false);
        assert.ok(cardAudit.retryW + 0.5 >= 44 && cardAudit.retryH + 0.5 >= 44);
        assert.ok(cardAudit.cancelW + 0.5 >= 44 && cardAudit.cancelH + 0.5 >= 44);
        assert.equal(cardAudit.scans, 0);
        assert.equal(cardAudit.exchanges, 0);
        assert.equal(cardAudit.saves, 0);
        assert.deepEqual(cardAudit.storageWrites, []);

        await typeIntoImpInput('server-url-input', 'https://other.tail1234.ts.net');
        assert.equal(await cdp.eval<boolean>(`Boolean(document.querySelector('[data-testid="tailscale-retry-card"]'))`), false);
        assert.equal(await cdp.eval<boolean>(`document.activeElement?.closest('[data-testid="server-url-input"]') !== null`), true);

        // Paste unified /pair#code= again -> unreachable -> Retry -> confirm_origin -> single exchange.
        await typeIntoImpInput('server-url-input', `https://box.tail1234.ts.net/imp/pair#code=${secret}`);
        await cdp.eval(`document.querySelector('[data-testid="probe-server-btn"]').click()`);
        await waitFor(`Boolean(document.querySelector('[data-testid="tailscale-retry-card"]'))`, 'tailscale retry card 2');
        await cdp.eval(`window.__tsBridge.reachable = true; document.querySelector('[data-testid="tailscale-retry-btn"]').click();`);
        await checkView('tailscale-confirm-origin', 'confirm_origin', vp, { capture: false });
        assert.equal(await cdp.eval<number>(`window.__tsBridge.exchanges.length`), 0);
        await cdp.eval(`document.querySelector('[data-testid="confirm-pair-btn"]').click()`);
        await waitForView('switcher');
        const finalState = await cdp.eval<{
          scans: number;
          exchanges: Array<{ baseUrl: string; code: string }>;
          saves: string[];
          errs: string[];
        }>(`({
          scans: window.__tsBridge.scans,
          exchanges: window.__tsBridge.exchanges,
          saves: window.__tsBridge.saves,
          errs: window.__zaErrs || [],
        })`);
        assert.equal(finalState.scans, 0);
        assert.deepEqual(finalState.exchanges, [{ baseUrl: 'https://box.tail1234.ts.net/imp', code: secret }]);
        assert.equal(finalState.saves.some((s) => s.includes(secret) || s.includes('#code=')), false);
        assert.deepEqual(finalState.errs, []);
        assert.deepEqual(httpErrors, []);
      }
    } finally {
      await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: injected.identifier });
    }
  });

  it('keeps Welcome/Zone A overlays unclipped & unoccluded, breadcrumbs symmetrically spaced, and layout aligned @ 390x844 & 1440x900 (Dark & Light)', async (t) => {
    if (!CHROME || !cdp) {
      t.skip('Chrome/Chromium unavailable');
      return;
    }

    const assertOverlayUnclipped = async (selector: string, label: string): Promise<void> => {
      await waitFor(
        `(() => { const el = document.querySelector(${JSON.stringify(selector)}); if (!el) return false; const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && parseFloat(getComputedStyle(el).opacity) >= 0.99; })()`,
        `${label} visible`,
      );
      const res = await cdp!.eval<{
        rect: [number, number, number, number];
        vw: number;
        vh: number;
        itemCount: number;
        occluded: string[];
      }>(`(() => {
        const vw = window.innerWidth, vh = window.innerHeight;
        const el = document.querySelector(${JSON.stringify(selector)});
        const r = el.getBoundingClientRect();
        const items = [...el.querySelectorAll('[role="option"], [role="menuitem"], button, imp-button')].filter((it) => {
          const ir = it.getBoundingClientRect();
          return ir.width > 0 && ir.height > 0;
        });
        const occluded = [];
        for (const it of items) {
          const ir = it.getBoundingClientRect();
          const cx = ir.left + ir.width / 2, cy = ir.top + ir.height / 2;
          const hit = (cx >= 0 && cx < vw && cy >= 0 && cy < vh) ? document.elementFromPoint(cx, cy) : null;
          if (!hit || !(it.contains(hit) || hit.contains(it))) {
            occluded.push((it.textContent || '').trim() + ' -> ' + (hit ? hit.tagName + '.' + hit.className : 'null'));
          }
        }
        return { rect: [r.left, r.top, r.right, r.bottom], vw, vh, itemCount: items.length, occluded };
      })()`);
      assert.ok(res.rect[0] >= -0.5 && res.rect[1] >= -0.5 && res.rect[2] <= res.vw + 0.5 && res.rect[3] <= res.vh + 0.5,
        `${label} clipped outside ${res.vw}x${res.vh}: ${JSON.stringify(res.rect)}`);
      assert.ok(res.itemCount > 0, `${label} must expose interactive items`);
      assert.deepEqual(res.occluded, [], `${label} has occluded items`);
    };

    const assertBreadcrumbSpacing = async (label: string): Promise<void> => {
      const gaps = await cdp!.eval<{ before: number; after: number; text: string }[]>(`(() => {
        const out = [];
        const seps = [...document.querySelectorAll('.imp-za-breadcrumb-sep')];
        for (const sep of seps) {
          const prev = sep.previousElementSibling?.querySelector('.imp-za-breadcrumb-label, .imp-za-breadcrumb-text');
          const next = sep.nextElementSibling?.querySelector('.imp-za-breadcrumb-label, .imp-za-breadcrumb-current, .imp-za-breadcrumb-text');
          if (!prev || !next) continue;
          const tr = (el) => { const rg = document.createRange(); rg.selectNodeContents(el); return rg.getBoundingClientRect(); };
          const pr = tr(prev), sr = tr(sep), nr = tr(next);
          out.push({ before: sr.left - pr.right, after: nr.left - sr.right, text: prev.textContent + ' | ' + sep.textContent + ' | ' + next.textContent });
        }
        return out;
      })()`);
      assert.ok(gaps.length > 0, `${label} must have a breadcrumb separator`);
      for (const g of gaps) {
        assert.ok(g.before >= 6 && g.after >= 6, `${label} (${g.text}) gap too tight: before=${g.before.toFixed(1)} after=${g.after.toFixed(1)}`);
        assert.ok(Math.abs(g.before - g.after) <= 1.5, `${label} (${g.text}) asymmetric gap: before=${g.before.toFixed(1)} after=${g.after.toFixed(1)}`);
      }
    };

    const matrix: readonly ViewportSpec[] = [
      { width: 390, height: 844, mobile: true, insetTop: 59, insetBottom: 34, shoot: true },
      { width: 1440, height: 900, mobile: false, insetTop: 0, insetBottom: 0, shoot: true },
    ];
    for (const vp of matrix) {
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: vp.width,
        height: vp.height,
        deviceScaleFactor: 2,
        mobile: vp.mobile,
      });
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await cdp.eval(`localStorage.clear(); sessionStorage.clear();`);
      await cdp.send('Page.reload', { ignoreCache: true });
      await waitFor(`document.getElementById('imp-root')?.dataset.zoneAReady === '1'`, 'zoneAReady');
      await applyInsets(vp.insetTop, vp.insetBottom);

      // 1. Onboarding geometry: 1-row URL actions, unclipped primary CTA above dock, symmetric dividers, aligned dock/body & 2-col inputs.
      const obGeo = await cdp.eval<{
        urlBtnTops: number[];
        ctaBottom: number;
        dockTop: number;
        ctaHitOk: boolean;
        catGap: string;
        rowGap: number;
        codeTop: number;
        labelTop: number;
        bodyLeft: number;
        dockLeft: number;
        hintTruncated: boolean;
        inlineCodeLines: number;
        overflowPx: number;
      }>(`(() => {
        const urlBtnTops = ['probe-server-btn', 'scan-qr-btn', 'toggle-qr-paste'].map(
          (id) => Math.round(document.querySelector('[data-testid="' + id + '"]').getBoundingClientRect().top),
        );
        const cta = document.querySelector('[data-testid="prepare-pair-btn"]');
        const cr = cta.getBoundingClientRect();
        const dockSlot = document.querySelector('[data-slot="bottombar"]').getBoundingClientRect();
        const hit = document.elementFromPoint(cr.left + cr.width / 2, cr.top + cr.height / 2);
        const cat = document.querySelector('.imp-za-cat');
        const rows = [...cat.querySelectorAll('.imp-za-form-row')];
        const rowGap = rows[1].getBoundingClientRect().top - rows[0].getBoundingClientRect().bottom;
        const codeTop = document.querySelector('[data-testid="pair-code-input"]').getBoundingClientRect().top;
        const labelTop = document.querySelector('[data-testid="device-label-input"]').getBoundingClientRect().top;
        const bodyLeft = document.querySelector('.imp-za-body').getBoundingClientRect().left;
        const dockLeft = document.querySelector('.imp-za-dock').getBoundingClientRect().left;
        const hint = document.querySelector('.imp-za-dock-hint');
        const ic = document.querySelector('.imp-za-inline-code');
        return {
          urlBtnTops,
          ctaBottom: cr.bottom,
          dockTop: dockSlot.top,
          ctaHitOk: Boolean(hit && (cta.contains(hit) || hit.contains(cta))),
          catGap: getComputedStyle(cat).rowGap,
          rowGap,
          codeTop,
          labelTop,
          bodyLeft,
          dockLeft,
          hintTruncated: hint.scrollWidth > hint.clientWidth + 1,
          inlineCodeLines: ic.getClientRects().length,
          overflowPx: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
        };
      })()`);
      assert.equal(obGeo.overflowPx, 0, `onboarding overflow @ ${vp.width}`);
      assert.ok(Math.max(...obGeo.urlBtnTops) - Math.min(...obGeo.urlBtnTops) <= 1,
        `URL actions must stay on 1 row @ ${vp.width}: ${JSON.stringify(obGeo.urlBtnTops)}`);
      assert.ok(obGeo.ctaBottom <= obGeo.dockTop,
        `primary CTA clipped by dock @ ${vp.width}: bottom=${obGeo.ctaBottom} dockTop=${obGeo.dockTop}`);
      assert.equal(obGeo.ctaHitOk, true, `primary CTA occluded @ ${vp.width}`);
      assert.equal(obGeo.catGap, '0px', `cat rowGap must be 0px for symmetric hairline padding @ ${vp.width}`);
      assert.ok(Math.abs(obGeo.rowGap) <= 1, `form rows must meet at hairline @ ${vp.width}: ${obGeo.rowGap}`);
      assert.equal(obGeo.hintTruncated, false, `dock hint must not truncate @ ${vp.width}`);
      assert.equal(obGeo.inlineCodeLines, 1, `inline code pill must not wrap mid-arrow @ ${vp.width}`);
      if (vp.width >= 600) {
        assert.ok(Math.abs(obGeo.codeTop - obGeo.labelTop) <= 1,
          `2-col inputs misaligned @ ${vp.width}: code=${obGeo.codeTop} label=${obGeo.labelTop}`);
        assert.ok(Math.abs(obGeo.bodyLeft - obGeo.dockLeft) <= 1,
          `body/dock misaligned @ ${vp.width}: body=${obGeo.bodyLeft} dock=${obGeo.dockLeft}`);
      }

      // 2. Paste link disclosure + soft-keyboard reveal on mobile (no clipping behind keyboard).
      await cdp.eval(`document.querySelector('[data-testid="toggle-qr-paste"]').click()`);
      await waitFor(`Boolean(document.querySelector('#imp-za-qr-paste'))`, 'qr paste open');
      if (vp.mobile) {
        await applyInsets(vp.insetTop, vp.insetBottom, 336);
        await cdp.eval(`new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 80))`);
        const kbVis = await cdp.eval<{ panelTop: number; panelBot: number; scTop: number; scBot: number; submitHit: boolean }>(`(() => {
          const p = document.querySelector('#imp-za-qr-paste').getBoundingClientRect();
          const sc = document.querySelector('.imp-za-scroll').getBoundingClientRect();
          const btn = document.querySelector('[data-testid="qr-uri-submit"]');
          const br = btn.getBoundingClientRect();
          const hit = document.elementFromPoint(br.left + br.width / 2, br.top + br.height / 2);
          return { panelTop: p.top, panelBot: p.bottom, scTop: sc.top, scBot: sc.bottom, submitHit: Boolean(hit && (btn.contains(hit) || hit.contains(btn))) };
        })()`);
        assert.ok(kbVis.panelTop >= kbVis.scTop - 1 && kbVis.panelBot <= kbVis.scBot + 1,
          `Paste link panel clipped with keyboard open @ ${vp.width}: ${JSON.stringify(kbVis)}`);
        assert.equal(kbVis.submitHit, true, `Paste link submit button occluded with keyboard open @ ${vp.width}`);
        await applyInsets(vp.insetTop, vp.insetBottom, 0);
      }
      await shoot('onboarding-paste', vp);
      await cdp.eval(`document.querySelector('[data-testid="toggle-qr-paste"]').click()`);

      // 3. Report dialog unclipped & unoccluded.
      await cdp.eval(`document.querySelector('[data-testid="report-issue-btn"]').click()`);
      await assertOverlayUnclipped('imp-dialog[open] dialog[open]', `report-dialog@${vp.width}`);
      await cdp.eval(`document.querySelector('imp-dialog[open] imp-button[variant="ghost"]').click()`);

      // 4. Settings (Dark & Light): breadcrumb spacing, Theme & Color scheme <imp-select> unclipped + chevron rotated, badge unstretched, 1-row bundle actions.
      await cdp.eval(`document.querySelector('[data-testid="open-settings"]').click()`);
      await waitForView('settings');
      await assertBreadcrumbSpacing(`Connect>Settings@${vp.width}`);

      for (const scheme of ['dark', 'light'] as const) {
        if (scheme === 'light') {
          await pickSelectOption('settings-theme-select', 'light');
          await waitFor(`document.documentElement.getAttribute('data-scheme') === 'light'`, 'light scheme');
        }
        for (const selId of ['settings-theme-preset-select', 'settings-theme-select']) {
          await cdp.eval(`document.querySelector('[data-testid="${selId}"] .imp-select-trigger').click()`);
          await assertOverlayUnclipped(`[data-testid="${selId}"] .imp-select-popup:popover-open`, `${selId}@${vp.width}-${scheme}`);
          const chevRotated = await cdp.eval<string>(`getComputedStyle(document.querySelector('[data-testid="${selId}"] .imp-select-chevron')).transform`);
          assert.notEqual(chevRotated, 'none', `${selId} chevron must rotate when open @ ${vp.width}-${scheme}`);
          if (selId === 'settings-theme-preset-select') await shoot(`settings-theme-open-${scheme}`, vp);
          await cdp.eval(`document.querySelector('[data-testid="${selId}"] .imp-select-trigger').click()`);
          await waitFor(`!document.querySelector('[data-testid="${selId}"]').hasAttribute('open')`, `${selId} closed`);
        }
      }

      const bundleGeo = await cdp.eval<{ badgeW: number; ctlW: number; checkTop: number; resetTop: number; rowGap: number }>(`(() => {
        const badge = document.querySelector('[data-testid="settings-ui-bundle-source"]');
        const ctl = badge.closest('.imp-za-setting-ctl');
        const rows = [...document.querySelectorAll('.imp-za-cat .imp-za-setting-row')];
        return {
          badgeW: badge.getBoundingClientRect().width,
          ctlW: ctl.getBoundingClientRect().width,
          checkTop: Math.round(document.querySelector('[data-testid="settings-ui-bundle-check"]').getBoundingClientRect().top),
          resetTop: Math.round(document.querySelector('[data-testid="settings-ui-bundle-reset"]').getBoundingClientRect().top),
          rowGap: rows[1].getBoundingClientRect().top - rows[0].getBoundingClientRect().bottom,
        };
      })()`);
      assert.ok(bundleGeo.badgeW < bundleGeo.ctlW * 0.6,
        `Active UI bundle badge stretched @ ${vp.width}: ${bundleGeo.badgeW} / ${bundleGeo.ctlW}`);
      assert.ok(Math.abs(bundleGeo.checkTop - bundleGeo.resetTop) <= 1,
        `bundle actions should stay on 1 row @ ${vp.width}: ${bundleGeo.checkTop} vs ${bundleGeo.resetTop}`);
      assert.ok(Math.abs(bundleGeo.rowGap) <= 1, `setting rows must meet at hairline @ ${vp.width}: ${bundleGeo.rowGap}`);

      // Capture light onboarding + switch back to dark for switcher checks.
      await cdp.eval(`document.querySelector('[data-testid="header-back"]').click()`);
      await waitForView('onboarding');
      await shoot('onboarding-light-clean', vp);
      await cdp.eval(`document.querySelector('[data-testid="open-settings"]').click()`);
      await waitForView('settings');
      await pickSelectOption('settings-theme-select', 'dark');
      await cdp.eval(`document.querySelector('[data-testid="header-back"]').click()`);
      await waitForView('onboarding');

      // 5. Switcher: overflow <imp-menu> unclipped + symmetric 2nd-tap close, push <imp-select> unclipped, Servers > Add server breadcrumb.
      const reg = buildSampleRegistry(Date.now());
      const pid = '11111111-1111-4111-8111-111111111111';
      await cdp.eval(`window.dispatchEvent(new CustomEvent('imp:zone-a', { detail: { type: 'registry_updated', registry: ${JSON.stringify(reg)}, credentialPairingIds: ['${pid}'] } }))`);
      await cdp.eval(`document.querySelector('[data-testid="header-back"]')?.click()`);
      await waitForView('switcher');
      await cdp.eval(`document.querySelector('[data-testid="add-server-btn"]').click()`);
      await waitForView('onboarding');
      await assertBreadcrumbSpacing(`Servers>AddServer@${vp.width}`);
      await cdp.eval(`document.querySelector('[data-testid="header-back"]').click()`);
      await waitForView('switcher');

      await cdp.eval(`document.querySelector('[data-testid="server-menu-${pid}"]').click()`);
      await assertOverlayUnclipped(`imp-menu[data-testid="server-menu-list-${pid}"][open]`, `server-menu@${vp.width}`);
      const markDisplay = await cdp.eval<string>(`getComputedStyle(document.querySelector('imp-menu[data-testid="server-menu-list-${pid}"] .imp-menu-mark')).display`);
      assert.equal(markDisplay, 'none', `action-only menu must collapse empty checkmark gutter @ ${vp.width}`);
      await shoot('switcher-menu-open', vp);
      // Symmetric 2nd-tap close.
      await cdp.eval(`document.querySelector('[data-testid="server-menu-${pid}"]').click()`);
      await waitFor(`!document.querySelector('imp-menu[data-testid="server-menu-list-${pid}"][open]')`, `server-menu 2nd-tap close @ ${vp.width}`);
      assert.equal(
        await cdp.eval<string | null>(`document.querySelector('[data-testid="server-menu-${pid}"]').getAttribute('aria-expanded')`),
        'false',
      );

      await cdp.eval(`document.querySelector('[data-testid="push-mode-${pid}"] .imp-select-trigger').click()`);
      await assertOverlayUnclipped(`[data-testid="push-mode-${pid}"] .imp-select-popup:popover-open`, `push-select@${vp.width}`);
      await cdp.eval(`document.querySelector('[data-testid="push-mode-${pid}"] .imp-select-trigger').click()`);

      const errs = await cdp.eval<string[]>(`window.__zaErrs || []`);
      assert.deepEqual(errs, [], `runtime/CSP errors @ ${vp.width}x${vp.height}`);
    }
  });

  it('boots the exact full Impromptu Web UI against seeded demo.sqlite @ 375x812 Dark + Light with 0 console/CSP errors, 0px overflow, live mutations, and clean reset', async (t) => {
    if (!CHROME || !cdp) {
      t.skip('Chrome/Chromium unavailable');
      return;
    }
    const bundledStore = join(BUNDLE_DIR, 'demo.sqlite');
    const uiBundleDir = join(BUNDLE_DIR, 'ui-bundle');
    const manifestPath = join(uiBundleDir, 'ui-bundle-manifest.json');
    if (!DEMO_BIN || !existsSync(DEMO_BIN) || !existsSync(bundledStore) || !existsSync(manifestPath)) {
      t.skip('Set IMP_MOBILE_DEMO_BIN and stage mobile/bundle/ via sync_bundle.sh to run live demo UI CDP check');
      return;
    }

    const workDir = mkdtempSync(join(resolveTmpParent(), 'imp-real-demo-'));
    const sessionOut = join(workDir, 'session.json');
    let demoProc: ChildProcess | undefined;
    try {
      demoProc = spawn(
        DEMO_BIN,
        [
          'serve',
          '--bundled-db',
          bundledStore,
          '--app-support-dir',
          workDir,
          '--ui-assets-root',
          uiBundleDir,
          '--app-version',
          '0.0.1',
          '--port',
          '0',
          '--session-out',
          sessionOut,
        ],
        { stdio: ['ignore', 'pipe', 'pipe'] },
      );

      const started = await new Promise<{
        base_url: string;
        port: number;
        cookie_name: string;
        auth_token: string;
        ui_version: string;
        store_action: string;
      }>((ok, fail) => {
        let err = '';
        demoProc!.stderr!.on('data', (chunk: Buffer) => {
          err += chunk.toString('utf8');
        });
        const poll = setInterval(() => {
          if (existsSync(sessionOut)) {
            try {
              const raw = readFileSync(sessionOut, 'utf8').trim();
              if (raw.endsWith('}')) {
                clearInterval(poll);
                clearTimeout(timer);
                ok(JSON.parse(raw));
              }
            } catch {
              // wait for atomic write completion
            }
          }
        }, 40);
        const timer = setTimeout(() => {
          clearInterval(poll);
          fail(new Error(`imp-mobile-demo startup timeout: ${err}`));
        }, 15_000);
        demoProc!.once('exit', (code) => {
          clearInterval(poll);
          clearTimeout(timer);
          fail(new Error(`imp-mobile-demo exited early (${code}): ${err}`));
        });
      });

      assert.equal(started.store_action, 'copied_initial');
      assert.match(started.base_url, /^http:\/\/127\.0\.0\.1:\d+$/);

      // Authenticate via exact HttpOnly loopback session cookie matching EmbeddedDemoServer.swift.
      const cookieHeader = `${started.cookie_name}=${started.auth_token}`;
      const authHeaders = {
        Cookie: cookieHeader,
        Origin: started.base_url,
        'Content-Type': 'application/json',
      };
      const manifestJson = JSON.parse(readFileSync(manifestPath, 'utf8')) as {
        ui_version: string;
        files: Record<string, unknown>;
      };
      assert.equal(manifestJson.ui_version, started.ui_version);
      assert.ok(Object.keys(manifestJson.files).length >= 10);

      // Unauthenticated requests fail closed; authenticated requests read the compact Sudoku demo store.
      assert.equal((await fetch(`${started.base_url}/api/tasks`)).status, 401);
      const openTasksRes = await fetch(`${started.base_url}/api/tasks`, { headers: authHeaders });
      assert.equal(openTasksRes.status, 200);
      const openTasks = ((await openTasksRes.json()) as { tasks?: Array<{ title?: string }> }).tasks ?? [];
      const doneTasksRes = await fetch(`${started.base_url}/api/tasks?status=done`, { headers: authHeaders });
      assert.equal(doneTasksRes.status, 200);
      const doneTasks = ((await doneTasksRes.json()) as { tasks?: Array<{ title?: string }> }).tasks ?? [];
      assert.equal(openTasks.length, 3);
      assert.equal(doneTasks.length, 2);
      assert.ok([...openTasks, ...doneTasks].some((tk) => /puzzle generator|sudoku|4x4|solver/i.test(tk.title ?? '')));

      await cdp.send('Network.enable');
      await cdp.send('Network.setCookie', {
        name: started.cookie_name,
        value: started.auth_token,
        url: started.base_url,
        httpOnly: true,
        sameSite: 'Strict',
      });
      await cdp.send('Emulation.setDeviceMetricsOverride', {
        width: 375,
        height: 812,
        deviceScaleFactor: 2,
        mobile: true,
      });

      const inspectScheme = async (scheme: 'dark' | 'light', shotName: string) => {
        await cdp!.send('Emulation.setEmulatedMedia', {
          features: [{ name: 'prefers-color-scheme', value: scheme }],
        });
        await cdp!.send('Page.navigate', { url: `${started.base_url}/?channel=sudoku` });
        await waitFor(
          `(() => {
            const text = document.body?.innerText || '';
            return document.readyState === 'complete' && /9x9 Sudoku|unique-solution/i.test(text);
          })()`,
          `real Impromptu UI #sudoku feed hydrated (${scheme})`,
        );
        // Set explicit scheme attribute so both Dark and Light render deterministically.
        await cdp!.eval(`(() => {
          document.documentElement.setAttribute('data-scheme', ${JSON.stringify(scheme)});
          document.documentElement.style.colorScheme = ${JSON.stringify(scheme)};
        })()`);
        await new Promise((r) => setTimeout(r, 450));

        const audit = await cdp!.eval<{
          title: string;
          scheme: string;
          theme: string;
          docScrollW: number;
          innerW: number;
          bg: string;
          fg: string;
          hasSudokuThread: boolean;
          visibleFileInputs: number;
          pluginStylesheets: number;
          textSample: string;
          errs: string[];
        }>(`(() => {
          const de = document.documentElement;
          const body = document.body;
          const cs = getComputedStyle(body);
          const text = body?.innerText || '';
          const visibleFileInputs = [...document.querySelectorAll('input[type="file"]')].filter((el) => {
            const s = getComputedStyle(el);
            const r = el.getBoundingClientRect();
            return s.display !== 'none' && s.visibility !== 'hidden' && r.width > 2 && r.height > 2;
          }).length;
          const pluginStylesheets = [...document.querySelectorAll('link[rel="stylesheet"]')]
            .filter((l) => (l.getAttribute('href') || '').includes('/plugin-assets/')).length;
          return {
            title: document.title,
            scheme: de.getAttribute('data-scheme') || '',
            theme: de.getAttribute('data-theme') || '',
            docScrollW: Math.max(de.scrollWidth, body ? body.scrollWidth : 0),
            innerW: window.innerWidth,
            bg: cs.backgroundColor,
            fg: cs.color,
            hasSudokuThread: /9x9 Sudoku|unique-solution/i.test(text),
            visibleFileInputs,
            pluginStylesheets,
            textSample: text.slice(0, 240),
            errs: (window.__zaErrs || []).slice(),
          };
        })()`);

        assert.equal(audit.scheme, scheme);
        assert.equal(audit.hasSudokuThread, true, `expected seeded #sudoku thread in ${scheme}, got: ${audit.textSample}`);
        assert.ok(audit.pluginStylesheets >= 2, `expected workbench+plugin CSS bundles loaded, got ${audit.pluginStylesheets}`);
        assert.equal(audit.visibleFileInputs, 0, `workbench CSS must hide raw file inputs in ${scheme}`);
        assert.ok(
          audit.docScrollW <= audit.innerW,
          `horizontal overflow in real UI (${scheme}) @ 375x812: scrollWidth=${audit.docScrollW} > innerWidth=${audit.innerW}`,
        );
        assert.deepEqual(audit.errs, [], `zero console/runtime/CSP errors in real UI (${scheme}) @ 375x812`);

        if (SHOT_DIR) {
          mkdirSync(SHOT_DIR, { recursive: true });
          const shot = await cdp!.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(SHOT_DIR, shotName), Buffer.from(shot.data, 'base64'));
        }
        return audit;
      };

      const darkAudit = await inspectScheme('dark', 'real_demo_375x812_dark.png');
      const lightAudit = await inspectScheme('light', 'real_demo_375x812_light.png');
      assert.notEqual(darkAudit.bg, lightAudit.bg, 'Dark and Light schemes must render distinct surface colors');

      // Also verify Tasks and Flywheel views hydrate cleanly from demo.sqlite @ 375x812 with 0 errors & 0px overflow.
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
      await cdp.send('Page.navigate', { url: `${started.base_url}/?view=tasks` });
      await waitFor(
        `(() => /puzzle generator|hint/i.test(document.body?.innerText || ''))()`,
        'real Impromptu Tasks view hydrated',
      );
      await new Promise((r) => setTimeout(r, 350));
      const tasksViewAudit = await cdp.eval<{ scrollW: number; innerW: number; errs: string[] }>(`(() => ({
        scrollW: Math.max(document.documentElement.scrollWidth, document.body?.scrollWidth || 0),
        innerW: window.innerWidth,
        errs: (window.__zaErrs || []).slice(),
      }))()`);
      assert.ok(tasksViewAudit.scrollW <= tasksViewAudit.innerW, `Tasks overflow: ${tasksViewAudit.scrollW} > ${tasksViewAudit.innerW}`);
      assert.deepEqual(tasksViewAudit.errs, [], 'zero errors on real Tasks view');
      if (SHOT_DIR) {
        const shot = await cdp.send<{ data: string }>('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(SHOT_DIR, 'real_demo_tasks_375x812_dark.png'), Buffer.from(shot.data, 'base64'));
      }

      // Verify Quota shared-slot cards + history plot selects, and Diff tour detail @ 375x812 (0 truncation, 0px overflow).
      await cdp.send('Page.navigate', { url: `${started.base_url}/?view=quota` });
      await waitFor(
        `(() => /Claude Messages/i.test(document.body?.innerText || '') && Boolean(document.querySelector('[data-part="slot-history-mode"] .imp-select-value')))()`,
        'Quota shared-slot cards & history selects hydrated',
      );
      const quotaAudit = await cdp.eval<{
        truncated: string[];
        hasMetrics: boolean;
        scrollW: number;
        innerW: number;
        errs: string[];
      }>(`(() => {
        const truncated = [];
        for (const el of document.querySelectorAll('imp-select')) {
          if (!(el instanceof HTMLElement) || el.offsetParent === null) continue;
          const v = el.querySelector('.imp-select-value');
          if (!v || v.scrollWidth > v.clientWidth + 1) {
            truncated.push((el.getAttribute('data-part') || 'select') + ':' + (v?.textContent || '').trim());
          }
        }
        return {
          truncated,
          hasMetrics: /0\\.14/.test(document.body?.innerText || '') && /Gemini Pro/i.test(document.body?.innerText || ''),
          scrollW: Math.max(document.documentElement.scrollWidth, document.body?.scrollWidth || 0),
          innerW: window.innerWidth,
          errs: (window.__zaErrs || []).slice(),
        };
      })()`);
      assert.deepEqual(quotaAudit.truncated, [], 'Quota selects must not truncate @ 375x812');
      assert.equal(quotaAudit.hasMetrics, true, 'Quota slot cards must render populated 5m guardrail metrics');
      assert.ok(quotaAudit.scrollW <= quotaAudit.innerW, `Quota overflow: ${quotaAudit.scrollW} > ${quotaAudit.innerW}`);
      assert.deepEqual(quotaAudit.errs, [], 'zero errors on Quota view');

      await cdp.send('Page.navigate', { url: `${started.base_url}/?view=diff` });
      await waitFor(
        `(() => /next_hint/i.test(document.body?.innerText || ''))()`,
        'Diff review inbox hydrated',
      );
      await cdp.eval(`(() => {
        for (const el of document.querySelectorAll('.df-picker-row, [role="option"], [role="row"], [tabindex="0"]')) {
          if (/next_hint/i.test(el.textContent || '')) { el.click(); return true; }
        }
        return false;
      })()`);
      await waitFor(
        `(() => /Core implementation/i.test(document.body?.innerText || ''))()`,
        'Diff tour detail hydrated',
      );
      const diffAudit = await cdp.eval<{ overflow: number; errs: string[] }>(`(() => {
        let overflow = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
        const dv = document.querySelector('.diff-view');
        if (dv) overflow = Math.max(overflow, dv.scrollWidth - dv.clientWidth);
        return { overflow, errs: (window.__zaErrs || []).slice() };
      })()`);
      assert.ok(diffAudit.overflow <= 1, `Diff tour detail horizontal overflow @ 375x812: ${diffAudit.overflow}px`);
      assert.deepEqual(diffAudit.errs, [], 'zero errors on Diff tour detail');

      // Non-iOS mobile web must keep opaque docked chrome (no data-imp-host, no backdrop-filter).
      const nonIosChrome = await cdp.eval<{ host: string | null; tbBf: string; bbBf: string }>(`(() => ({
        host: document.documentElement.getAttribute('data-imp-host'),
        tbBf: getComputedStyle(document.getElementById('pane-topbar')).backdropFilter,
        bbBf: getComputedStyle(document.getElementById('pane-bottombar')).backdropFilter,
      }))()`);
      assert.equal(nonIosChrome.host, null);
      assert.equal(nonIosChrome.tbBf, 'none');
      assert.equal(nonIosChrome.bbBf, 'none');

      // Verify native iOS full-bleed edge-to-edge chrome @ 393x852 (59/34pt safe area) using the
      // real ImpHostScripts.makeBootstrapScript from BridgeEnvelope.swift.
      const bridgeSwift = readFileSync(resolve(HERE, '../ios/Sources/ImpromptuIOSCore/BridgeEnvelope.swift'), 'utf8');
      const bootStartMarker = '        return """\n';
      const bootEndMarker = '\n        """\n    }\n\n    private static func jsonLiteral';
      const bootStart = bridgeSwift.indexOf(bootStartMarker);
      const bootEnd = bridgeSwift.indexOf(bootEndMarker, bootStart);
      assert.ok(bootStart >= 0 && bootEnd > bootStart, 'expected ImpHost bootstrap literal in BridgeEnvelope.swift');
      const iosCh = '__imp_cdp_ev';
      const iosTok = 'imp_cdp_tok';
      const iosCaps = ['share.out_v1', 'haptics.v1', 'insets.v1', 'status_bar.v1', 'switcher.v1'];
      const iosBootstrap = bridgeSwift
        .slice(bootStart + bootStartMarker.length, bootEnd)
        .split('\n')
        .map((line) => (line.startsWith('        ') ? line.slice(8) : line))
        .join('\n')
        .replace('\\(originJSON)', JSON.stringify(new URL(started.base_url).origin))
        .replace('\\(basePathJSON)', JSON.stringify(''))
        .replace('\\(channelJSON)', JSON.stringify(iosCh))
        .replace('\\(tokenJSON)', JSON.stringify(iosTok))
        .replace('\\(guardFlag)', 'false')
        .replace('\\(bootGenJSON)', 'null')
        .replace('\\(capsJSON)', JSON.stringify(iosCaps))
        .replace('\\(insetsJSON)', JSON.stringify({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0 }))
        .replace(/\\\\/g, '\\');
      const injected = await cdp.send<{ identifier: string }>('Page.addScriptToEvaluateOnNewDocument', {
        source: `
          window.__impHostCalls = [];
          window.webkit = window.webkit || {};
          window.webkit.messageHandlers = window.webkit.messageHandlers || {};
          window.webkit.messageHandlers.impHost = {
            postMessage: (msg) => { window.__impHostCalls.push(msg); return Promise.resolve({ ok: true }); },
          };
          ${iosBootstrap}
        `,
      });
      try {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: 393, height: 852, deviceScaleFactor: 2, mobile: true });
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
        await cdp.send('Page.navigate', { url: `${started.base_url}/?channel=sudoku` });
        await waitFor(
          `(() => document.readyState === 'complete' && /9x9 Sudoku|unique-solution/i.test(document.body?.innerText || ''))()`,
          'iOS full-bleed #sudoku feed hydrated @ 393x852',
        );
        await new Promise((r) => setTimeout(r, 350));

        const iosAudit = await cdp.eval<{
          host: string | null;
          mainT: number;
          mainB: number;
          tbT: number;
          tbB: number;
          tbH: number;
          tbPadT: string;
          tbBf: string;
          bbB: number;
          bbH: number;
          bbBf: string;
          firstItemT: number | null;
          badBtns: Array<{ label: string; t: number; w: number; h: number }>;
          btnCount: number;
          overflow: number;
          errs: string[];
        }>(`(() => {
          const tb = document.getElementById('pane-topbar');
          const bb = document.getElementById('pane-bottombar');
          const main = document.querySelector('#shell > [data-slot="main"]');
          const first = document.querySelector('.swarm-feed .imp-feed-item');
          const tbr = tb.getBoundingClientRect();
          const bbr = bb.getBoundingClientRect();
          const mr = main.getBoundingClientRect();
          const btns = [...tb.querySelectorAll('button, a, [role="button"]')]
            .filter((el) => {
              const s = getComputedStyle(el);
              const r = el.getBoundingClientRect();
              return s.display !== 'none' && s.visibility !== 'hidden' && r.width > 0 && r.height > 0;
            })
            .map((el) => {
              const r = el.getBoundingClientRect();
              return {
                label: (el.getAttribute('aria-label') || el.textContent || '').trim().slice(0, 32),
                t: Math.round(r.top),
                w: Math.round(r.width),
                h: Math.round(r.height),
              };
            });
          return {
            host: document.documentElement.getAttribute('data-imp-host'),
            mainT: Math.round(mr.top),
            mainB: Math.round(mr.bottom),
            tbT: Math.round(tbr.top),
            tbB: Math.round(tbr.bottom),
            tbH: Math.round(tbr.height),
            tbPadT: getComputedStyle(tb).paddingBlockStart,
            tbBf: getComputedStyle(tb).backdropFilter,
            bbB: Math.round(bbr.bottom),
            bbH: Math.round(bbr.height),
            bbBf: getComputedStyle(bb).backdropFilter,
            firstItemT: first ? Math.round(first.getBoundingClientRect().top) : null,
            badBtns: btns.filter((b) => b.t < 59 || b.w < 44 || b.h < 44),
            btnCount: btns.length,
            overflow: Math.max(0, document.documentElement.scrollWidth - window.innerWidth),
            errs: (window.__zaErrs || []).slice(),
          };
        })()`);
        assert.equal(iosAudit.host, 'ios');
        assert.equal(iosAudit.mainT, 0, 'main slot must start at y=0 behind translucent topbar');
        assert.equal(iosAudit.mainB, 852, 'main slot must reach y=852 behind translucent bottombar');
        assert.equal(iosAudit.tbT, 0);
        assert.equal(iosAudit.tbPadT, '59px');
        assert.equal(iosAudit.bbB, 852);
        assert.ok(iosAudit.tbH + iosAudit.bbH <= 225, `expected reclaimed chrome <= 225pt (was 251pt), got ${iosAudit.tbH}+${iosAudit.bbH}`);
        assert.match(iosAudit.tbBf, /blur\(/);
        assert.match(iosAudit.bbBf, /blur\(/);
        assert.ok(iosAudit.firstItemT !== null && iosAudit.firstItemT >= iosAudit.tbB, 'first feed item must clear topbar');
        assert.ok(iosAudit.btnCount >= 4, 'expected visible topbar controls');
        assert.deepEqual(iosAudit.badBtns, [], 'all visible topbar controls must sit >= 59pt with >= 44x44pt targets');
        assert.equal(iosAudit.overflow, 0, '0px horizontal overflow @ 393x852 iOS');
        assert.deepEqual(iosAudit.errs, [], 'zero errors @ 393x852 iOS');

        // Live theme switch syncs statusBar.setStyle (dark boot -> light-content, light toggle -> dark-content).
        await cdp.eval(`(async () => { const m = await import('@imp/theme'); m.setUserPrefs({ colorScheme: 'light' }); })()`);
        await new Promise((r) => setTimeout(r, 200));
        const sbCalls = await cdp.eval<Array<{ style: string; backgroundColor?: string }>>(
          `(window.__impHostCalls || []).filter((c) => c.op === 'statusBar.setStyle').map((c) => c.args)`,
        );
        assert.deepEqual(sbCalls, [
          { style: 'light-content', backgroundColor: '#282c34' },
          { style: 'dark-content', backgroundColor: '#f3f4f6' },
        ]);
        await cdp.eval(`(async () => { const m = await import('@imp/theme'); m.setUserPrefs({ colorScheme: 'dark' }); })()`);
        await new Promise((r) => setTimeout(r, 150));

        // Reduced transparency and high contrast fall back to opaque chrome.
        const readBf = () => cdp!.eval<[string, string]>(`(() => [
          getComputedStyle(document.getElementById('pane-topbar')).backdropFilter,
          getComputedStyle(document.getElementById('pane-bottombar')).backdropFilter,
        ])()`);
        await cdp.send('Emulation.setEmulatedMedia', {
          features: [{ name: 'prefers-color-scheme', value: 'dark' }, { name: 'prefers-reduced-transparency', value: 'reduce' }],
        });
        assert.deepEqual(await readBf(), ['none', 'none']);
        await cdp.send('Emulation.setEmulatedMedia', {
          features: [{ name: 'prefers-color-scheme', value: 'dark' }, { name: 'prefers-contrast', value: 'more' }],
        });
        assert.deepEqual(await readBf(), ['none', 'none']);
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'dark' }] });
        await new Promise((r) => setTimeout(r, 100));
        const attrContrastBf = await cdp.eval<[string, string]>(`(() => {
          document.documentElement.setAttribute('data-contrast', 'more');
          const out = [
            getComputedStyle(document.getElementById('pane-topbar')).backdropFilter,
            getComputedStyle(document.getElementById('pane-bottombar')).backdropFilter,
          ];
          document.documentElement.removeAttribute('data-contrast');
          return out;
        })()`);
        assert.deepEqual(attrContrastBf, ['none', 'none']);

        // Soft keyboard open (336pt): collapse bottom icon dock and zero safe-bottom chin flush at y=516.
        const emitIosInsets = (payload: { top: number; right: number; bottom: number; left: number; keyboard: number }) =>
          cdp!.eval(
            `window.dispatchEvent(new CustomEvent(${JSON.stringify(iosCh)}, { detail: { token: ${JSON.stringify(iosTok)}, kind: 'insets', payload: ${JSON.stringify(payload)} } }))`,
          );
        await emitIosInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 336 });
        await new Promise((r) => setTimeout(r, 250));
        const kbAudit = await cdp.eval<{ bbB: number; bbPadB: string; navDisplay: string; mainB: number }>(`(() => {
          const bb = document.getElementById('pane-bottombar');
          const nav = bb.querySelector('.imp-wb-nav[data-orientation="horizontal"]');
          const main = document.querySelector('#shell > [data-slot="main"]');
          return {
            bbB: Math.round(bb.getBoundingClientRect().bottom),
            bbPadB: getComputedStyle(bb).paddingBlockEnd,
            navDisplay: nav ? getComputedStyle(nav).display : 'none',
            mainB: Math.round(main.getBoundingClientRect().bottom),
          };
        })()`);
        assert.equal(kbAudit.bbB, 516);
        assert.equal(kbAudit.mainB, 516);
        assert.equal(kbAudit.bbPadB, '0px');
        assert.equal(kbAudit.navDisplay, 'none');

        await emitIosInsets({ top: 59, right: 0, bottom: 34, left: 0, keyboard: 0 });

        // Rotation to landscape (852x393, 0/59/21/59) and iPhone SE (375x667, 20/0/0/0) updates insets cleanly.
        await cdp.send('Emulation.setDeviceMetricsOverride', { width: 852, height: 393, deviceScaleFactor: 2, mobile: true });
        await emitIosInsets({ top: 0, right: 59, bottom: 21, left: 59, keyboard: 0 });
        await new Promise((r) => setTimeout(r, 200));
        const landAudit = await cdp.eval<{ tbPadT: string; tbPadR: string; bbPadB: string; overflow: number }>(`(() => ({
          tbPadT: getComputedStyle(document.getElementById('pane-topbar')).paddingBlockStart,
          tbPadR: getComputedStyle(document.getElementById('pane-topbar')).paddingInlineEnd,
          bbPadB: getComputedStyle(document.getElementById('pane-bottombar')).paddingBlockEnd,
          overflow: Math.max(0, document.documentElement.scrollWidth - window.innerWidth),
        }))()`);
        assert.deepEqual(landAudit, { tbPadT: '0px', tbPadR: '59px', bbPadB: '21px', overflow: 0 });

        await cdp.send('Emulation.setDeviceMetricsOverride', { width: 375, height: 667, deviceScaleFactor: 2, mobile: true });
        await emitIosInsets({ top: 20, right: 0, bottom: 0, left: 0, keyboard: 0 });
        await new Promise((r) => setTimeout(r, 200));
        const seAudit = await cdp.eval<{ tbPadT: string; bbPadB: string; mainH: number; overflow: number }>(`(() => ({
          tbPadT: getComputedStyle(document.getElementById('pane-topbar')).paddingBlockStart,
          bbPadB: getComputedStyle(document.getElementById('pane-bottombar')).paddingBlockEnd,
          mainH: Math.round(document.querySelector('#shell > [data-slot="main"]').getBoundingClientRect().height),
          overflow: Math.max(0, document.documentElement.scrollWidth - window.innerWidth),
        }))()`);
        assert.deepEqual(seAudit, { tbPadT: '20px', bbPadB: '0px', mainH: 667, overflow: 0 });
      } finally {
        await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: injected.identifier });
      }

      // Verify live offline mutation against the writable Application Support copy of demo.sqlite.
      const createRes = await fetch(`${started.base_url}/api/tasks`, {
        method: 'POST',
        headers: authHeaders,
        body: JSON.stringify({
          title: 'User-created offline Sudoku check on iPhone',
          status: 'todo',
          priority: 2,
        }),
      });
      assert.equal(createRes.status, 201);
      const afterCreate = (await (await fetch(`${started.base_url}/api/tasks`, { headers: authHeaders })).json()) as {
        tasks?: unknown[];
      };
      assert.equal(afterCreate.tasks?.length, 4);

      await cdp.send('Network.deleteCookies', { name: started.cookie_name, url: started.base_url });
    } finally {
      if (demoProc && demoProc.exitCode === null) {
        const exited = new Promise<void>((ok) => demoProc!.once('exit', () => ok()));
        demoProc.kill('SIGTERM');
        await exited;
      }
      rmSync(workDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
    }
  });
});
