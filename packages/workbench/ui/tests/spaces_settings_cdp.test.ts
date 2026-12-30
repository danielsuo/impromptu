// Headless-Chrome CDP verification for Settings -> Spaces layout, forms, tabs, invite banner,
// keyboard/focus symmetry, responsive grid (375/443/768/1024/1440 + 600px container), and LTR/RTL.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const WB_UI_DIR = join(REPO_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_SHOTS_DIR'] ?? process.env['IMP_SAVE_SCREENSHOTS'] ?? '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-spaces';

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
<link rel="stylesheet" href="${base}/theme/themes/warm-paper.css">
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
import * as themeMod from '@imp/theme';
import * as settingsMod from '@plugin/workbench/settings.js';
import * as spacesMod from '@plugin/workbench/spaces_settings.js';
window.__cspViolations = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});
window.__mod = { signal, themeMod, settingsMod, spacesMod };
window.__ready = true;
</script>
</body>
</html>`;
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  evalJs<T>(expr: string): Promise<T>;
  close(): void;
}

interface LayoutMetrics {
  overflow: number;
  secOverflow: number;
  hiddenLeaks: string[];
  clippedPlaceholders: string[];
  missingLabels: string[];
  tightGaps: string[];
  primaryCount: number;
  rowHeights: Record<string, number[]>;
  badgeHeights: number[];
  minFontPx: number;
  smallHits: string[];
  hitOverlaps: string[];
  linkedStacked: boolean;
  linkedHorizontal: boolean;
}

describe('Settings -> Spaces visual, a11y & interaction CDP', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (u === '/') {
        res.writeHead(200, {
          'content-type': 'text/html; charset=utf-8',
          'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' data:;`,
        });
        res.end(buildHtml(origin));
        return;
      }
      if (u === '/favicon.ico') {
        res.writeHead(204);
        res.end();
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
    });
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-spaces-cdp-'));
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
      } else if (m.method === 'Runtime.consoleAPICalled' && m.params?.['type'] === 'error') {
        consoleErrors.push(JSON.stringify(m.params['args']));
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
    if (chr && chr.exitCode === null) {
      chr.kill('SIGTERM');
      await Promise.race([new Promise((r) => chr.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
      if (chr.exitCode === null) chr.kill('SIGKILL');
    }
    if (srv) await new Promise<void>((r) => srv.close(() => r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true });
  });

  async function setViewport(
    width: number,
    height: number,
    mobile: boolean,
    dpr = 1,
    theme = 'terminal-one-dark',
    colorScheme: 'dark' | 'light' = 'dark',
    dir: 'ltr' | 'rtl' = 'ltr',
    hostWidthPx?: number,
  ): Promise<void> {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: dpr, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
    await cdp.evalJs(`(async () => {
      const { themeMod } = window.__mod;
      themeMod.setTheme({ theme: ${JSON.stringify(theme)} }, { persist: false });
      themeMod.setUserPrefs({ colorScheme: ${JSON.stringify(colorScheme)} });
      document.documentElement.dir = ${JSON.stringify(dir)};
      const host = document.getElementById('host');
      if (host) {
        if (${hostWidthPx ?? 0} > 0) {
          host.style.inlineSize = ${JSON.stringify(hostWidthPx ? `${hostWidthPx}px` : '')};
        } else {
          host.style.removeProperty('inline-size');
        }
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  }

  async function saveShot(name: string): Promise<void> {
    if (!SHOT_DIR) return;
    await cdp.evalJs(`(async () => {
      document.querySelectorAll('imp-toast').forEach((t) => t.remove());
      const d = document.documentElement.dir || 'ltr';
      for (const el of document.querySelectorAll('imp-tabs')) {
        el.setAttribute('dir', d);
        el.removeAttribute('dir');
      }
      const anims = [...document.querySelectorAll('imp-tabs [data-part="indicator"]')]
        .flatMap((el) => (typeof el.getAnimations === 'function' ? el.getAnimations() : []));
      await Promise.all(anims.map((a) => a.finished.catch(() => undefined)));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(String(shot['data']), 'base64'));
  }

  async function measureSpaces(): Promise<LayoutMetrics> {
    return cdp.evalJs<LayoutMetrics>(`(() => {
      const de = document.documentElement;
      const page = document.querySelector('.imp-wb-settings');
      const sec = document.querySelector('[data-part="spaces-root"]');
      if (!sec || !page) throw new Error('spaces-root missing');

      const isVis = (el) => {
        if (!(el instanceof Element)) return false;
        for (let c = el; c && c !== de; c = c.parentElement) {
          const cs = getComputedStyle(c);
          if (cs.display === 'none' || cs.visibility === 'hidden') return false;
        }
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      };

      const hiddenLeaks = [];
      for (const el of sec.querySelectorAll('[hidden]:not([hidden="until-found"])')) {
        const cs = getComputedStyle(el);
        if (cs.display === 'none') continue;
        let ancHidden = false;
        for (let c = el.parentElement; c && c !== de; c = c.parentElement) {
          if (getComputedStyle(c).display === 'none') { ancHidden = true; break; }
        }
        if (!ancHidden) hiddenLeaks.push((el.dataset.part || el.tagName) + ':' + cs.display);
      }

      const canvas = document.createElement('canvas');
      const ctx = canvas.getContext('2d');
      const clippedPlaceholders = [];
      const missingLabels = [];
      for (const inp of sec.querySelectorAll('imp-input')) {
        if (!isVis(inp)) continue;
        const inner = inp.querySelector('input');
        const ph = inner?.getAttribute('placeholder') || inp.getAttribute('placeholder') || '';
        if (inner && ph && ctx) {
          const cs = getComputedStyle(inner);
          ctx.font = cs.font || (cs.fontWeight + ' ' + cs.fontSize + ' ' + cs.fontFamily);
          const textW = ctx.measureText(ph).width;
          const availW = inner.clientWidth;
          if (textW > availW + 1) {
            clippedPlaceholders.push((inp.dataset.field || inp.dataset.part || 'input') + ':' + Math.round(textW) + '>' + Math.round(availW) + '("' + ph + '")');
          }
        }
        const fld = inp.closest('imp-field');
        const lbl = fld?.querySelector('[data-part="label"]');
        const hasVisLbl = Boolean(lbl && isVis(lbl) && lbl.textContent.trim().length > 0);
        if (!hasVisLbl) missingLabels.push(inp.dataset.field || inp.dataset.part || 'imp-input');
      }
      for (const sel of sec.querySelectorAll('form imp-select')) {
        if (!isVis(sel)) continue;
        const fld = sel.closest('imp-field');
        const lbl = fld?.querySelector('[data-part="label"]');
        if (!(lbl && isVis(lbl) && lbl.textContent.trim().length > 0)) {
          missingLabels.push(sel.dataset.field || sel.dataset.part || 'imp-select');
        }
      }

      const bordered = [...sec.querySelectorAll('imp-input, imp-select, imp-button')].filter((el) => {
        if (!isVis(el)) return false;
        if (el.tagName === 'IMP-BUTTON' && (el.getAttribute('variant') === 'ghost')) return false;
        return true;
      });
      const tightGaps = [];
      for (let i = 0; i < bordered.length; i++) {
        const a = bordered[i].getBoundingClientRect();
        for (let j = i + 1; j < bordered.length; j++) {
          const b = bordered[j].getBoundingClientRect();
          const hOverlap = Math.min(a.right, b.right) - Math.max(a.left, b.left);
          const vOverlap = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
          if (hOverlap > 2) {
            const dy = Math.max(b.top - a.bottom, a.top - b.bottom);
            if (dy >= -1 && dy < 7.5) {
              tightGaps.push('v:' + (bordered[i].dataset.part || bordered[i].dataset.action) + '<->' + (bordered[j].dataset.part || bordered[j].dataset.action) + '=' + dy.toFixed(1));
            }
          }
          if (vOverlap > 2) {
            const dx = Math.max(b.left - a.right, a.left - b.right);
            if (dx >= -1 && dx < 7.5) {
              tightGaps.push('h:' + (bordered[i].dataset.part || bordered[i].dataset.action) + '<->' + (bordered[j].dataset.part || bordered[j].dataset.action) + '=' + dx.toFixed(1));
            }
          }
        }
      }

      const primaryCount = [...sec.querySelectorAll('imp-button[variant="primary"]')].filter(isVis).length;

      const rowParts = ['member-row', 'channel-acl-row', 'space-agent-row', 'linked-workbench-row'];
      const rowHeights = {};
      for (const p of rowParts) {
        rowHeights[p] = [...sec.querySelectorAll('[data-part="' + p + '"]')]
          .filter(isVis)
          .map((r) => Math.round(r.getBoundingClientRect().height));
      }

      const badgeHeights = [...sec.querySelectorAll('imp-badge')]
        .filter(isVis)
        .map((b) => Math.round(b.getBoundingClientRect().height));

      let minFontPx = 999;
      for (const el of sec.querySelectorAll('*')) {
        if (!isVis(el)) continue;
        const hasText = [...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim().length > 0);
        if (!hasText) continue;
        minFontPx = Math.min(minFontPx, parseFloat(getComputedStyle(el).fontSize));
      }

      const interactive = [...sec.querySelectorAll('imp-button, [role="tab"], a[href], imp-switch, imp-input, imp-select > .imp-select-trigger, summary')].filter(isVis);
      const smallHits = [];
      const hitOverlaps = [];
      for (let i = 0; i < interactive.length; i++) {
        const el = interactive[i];
        const r = el.getBoundingClientRect();
        if (r.width < 43.5 || r.height < 43.5) {
          smallHits.push((el.dataset.action || el.dataset.part || el.dataset.tabId || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
        }
        for (let j = i + 1; j < interactive.length; j++) {
          const el2 = interactive[j];
          if (el.contains(el2) || el2.contains(el)) continue;
          const r2 = el2.getBoundingClientRect();
          const ox = Math.min(r.right, r2.right) - Math.max(r.left, r2.left);
          const oy = Math.min(r.bottom, r2.bottom) - Math.max(r.top, r2.top);
          if (ox > 1 && oy > 1) {
            hitOverlaps.push((el.dataset.action || el.tagName) + 'x' + (el2.dataset.action || el2.tagName));
          }
        }
      }

      const lLabel = sec.querySelector('imp-input[data-field="linked-label"]');
      const lUrl = sec.querySelector('imp-input[data-field="linked-url"]');
      const lBtn = sec.querySelector('[data-action="add-linked-workbench"]');
      const lr1 = lLabel?.getBoundingClientRect();
      const lr2 = lUrl?.getBoundingClientRect();
      const lr3 = lBtn?.getBoundingClientRect();
      const linkedStacked = Boolean(lr1 && lr2 && lr3 && lr2.top >= lr1.bottom - 1 && lr3.top >= lr2.bottom - 1);
      const linkedHorizontal = Boolean(
        lr1 && lr2 && lr3
        && Math.abs(lr1.bottom - lr2.bottom) <= 2
        && Math.abs(lr2.bottom - lr3.bottom) <= 2
        && Math.min(lr1.right, lr2.right) <= Math.max(lr1.left, lr2.left) + 1,
      );

      return {
        overflow: Math.max(0, de.scrollWidth - de.clientWidth, page.scrollWidth - page.clientWidth),
        secOverflow: Math.max(0, sec.scrollWidth - sec.clientWidth),
        hiddenLeaks,
        clippedPlaceholders,
        missingLabels,
        tightGaps,
        primaryCount,
        rowHeights,
        badgeHeights,
        minFontPx,
        smallHits,
        hitOverlaps,
        linkedStacked,
        linkedHorizontal,
      };
    })()`);
  }

  it('verifies EC1-EC5 across 375/443/768/1024/1440 + 600px container, themes, and LTR/RTL', async () => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2.44, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true });
    await cdp.send('Page.navigate', { url: `${origin}/` });
    const deadline = Date.now() + 10_000;
    let ready = false;
    while (Date.now() < deadline) {
      ready = await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false);
      if (ready) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(ready, true, `harness failed to load: ${pageErrors.join(' | ')}`);

    // Mount Settings with section=spaces and 0 shared spaces (EC1 idle state).
    await cdp.evalJs(`(async () => {
      const { signal, settingsMod } = window.__mod;
      const snap = signal({
        file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: [],
        allowRestart: false,
        unmodeledSections: [],
        sections: [{
          id: 'general',
          category: 'general',
          title: 'General',
          order: 0,
          fields: [],
        }],
      });
      const spacesSig = signal([
        { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', waitingForMe: 0, openApprovals: 0 },
      ]);
      const linkedSig = signal([]);
      const membersBySpace = {
        'team-core': [
          { principal: 'human:alice', displayName: 'Alice Chen', role: 'owner', status: 'active', attachedAgents: ['agent:alice--lead'] },
          { principal: 'human:bob', displayName: 'Bob Patel', role: 'member', status: 'active' },
        ],
        'design-ops': [
          { principal: 'human:alice', displayName: 'Alice Chen', role: 'owner', status: 'active' },
        ],
      };
      const aclsBySpace = {
        'team-core': [
          { channel: 'general', readRoles: ['owner', 'admin', 'member'], writeRoles: ['owner', 'admin', 'member'] },
          { channel: 'releases', readRoles: ['owner', 'admin'], writeRoles: ['owner', 'admin'], allowPrincipals: ['human:alice'] },
        ],
        'design-ops': [
          { channel: 'reviews', readRoles: ['owner', 'admin', 'member', 'guest'], writeRoles: ['owner', 'admin', 'member', 'guest'] },
        ],
      };
      const agentsBySpace = {
        'team-core': [
          { agentName: 'lead', sharedHandle: '@alice--lead', mode: 'rw', quotaScope: 'team_or_deny' },
          { agentName: 'cos', sharedHandle: '@alice--cos', mode: 'ro', quotaScope: 'personal_capped' },
        ],
        'design-ops': [
          { agentName: 'lead', sharedHandle: '@alice--lead', mode: 'off', quotaScope: 'team_or_deny' },
        ],
      };
      const state = { removed: [], failNextCreate: false, copied: [] };
      try {
        Object.defineProperty(navigator, 'clipboard', {
          configurable: true,
          value: { writeText: async (txt) => { state.copied.push(txt); } },
        });
      } catch {}
      const api = {
        createSpace: async (input) => {
          if (state.failNextCreate) {
            state.failNextCreate = false;
            throw new Error('Offline: cannot reach gateway to create space.');
          }
          const sp = {
            id: input.slug,
            displayName: input.displayName,
            isShared: true,
            isPrimary: false,
            storeUid: 'uid-' + input.slug,
            health: 'live',
            waitingForMe: 0,
            openApprovals: 0,
          };
          if (!membersBySpace[sp.id]) {
            membersBySpace[sp.id] = [{ principal: 'human:alice', displayName: 'Alice Chen', role: 'owner', status: 'active' }];
          }
          if (!aclsBySpace[sp.id]) aclsBySpace[sp.id] = [];
          if (!agentsBySpace[sp.id]) agentsBySpace[sp.id] = [];
          return {
            space: sp,
            inviteUrl: 'https://spaces.example.org/?store=' + sp.id + '#invite=tok_single_use_' + sp.id + '_0123456789abcdef',
            inviteCode: 'tok_single_use_' + sp.id,
          };
        },
        previewInvite: async (input) => ({
          serverOrigin: input.serverOrigin || 'https://spaces.example.org',
          storeId: input.spaceHint || 'design-ops',
          displayName: 'Design Ops',
          inviter: 'human:carol',
          role: 'member',
          storeUid: 'uid-design-ops-9f4a8b1c2d3e',
        }),
        joinSpace: async () => ({
          space: {
            id: 'design-ops',
            displayName: 'Design Ops',
            isShared: true,
            isPrimary: false,
            storeUid: 'uid-design-ops-9f4a8b1c2d3e',
            health: 'live',
            waitingForMe: 0,
            openApprovals: 0,
          },
        }),
        listMembers: async (sid) => [...(membersBySpace[sid] || [])],
        createInvite: async (sid, role) => ({
          inviteUrl: 'https://spaces.example.org/?store=' + sid + '#invite=mem_inv_' + sid + '_' + role + '_9876543210fedcba',
          inviteCode: 'mem_inv_' + sid + '_' + role,
        }),
        changeMemberRole: async (sid, principal, role) => {
          membersBySpace[sid] = (membersBySpace[sid] || []).map((m) => (m.principal === principal ? { ...m, role } : m));
        },
        removeMember: async (sid, principal) => {
          state.removed.push(sid + ':' + principal);
          membersBySpace[sid] = (membersBySpace[sid] || []).filter((m) => m.principal !== principal);
        },
        listChannelAcls: async (sid) => [...(aclsBySpace[sid] || [])],
        updateChannelAcl: async (sid, acl) => {
          aclsBySpace[sid] = [...(aclsBySpace[sid] || []).filter((a) => a.channel !== acl.channel), acl];
        },
        listMyAgents: async (sid) => [...(agentsBySpace[sid] || [])],
        setAgentAttachment: async (sid, input) => {
          const next = { agentName: input.agentName, sharedHandle: '@alice--' + input.agentName, mode: input.mode, quotaScope: input.quotaScope };
          agentsBySpace[sid] = [...(agentsBySpace[sid] || []).filter((a) => a.agentName !== input.agentName), next];
          return next;
        },
        addLinkedWorkbench: async (input) => ({ id: 'lw-' + (linkedSig.peek().length + 1), label: input.label, url: input.url }),
        removeLinkedWorkbench: async () => {},
      };
      const ac = new AbortController();
      const q = signal(''), modOnly = signal(false), sec = signal('spaces');
      settingsMod.mountWorkbenchSettings(document.getElementById('host'), {
        api: {
          getSettings: async () => snap.peek(),
          getRawSettings: async () => ({ path: '/tmp/config.toml', content: '', baseHash: 'h1', exists: true }),
          patchSettings: async () => ({ ok: true, snapshot: snap.peek(), changedPaths: [], requiresRestart: [] }),
          requestRestart: async () => false,
        },
        snapshot: snap,
        query: q,
        modifiedOnly: modOnly,
        section: sec,
        spaces: {
          spaces: spacesSig,
          linkedWorkbenches: linkedSig,
          viewerHandle: 'alice',
          api,
          onSpacesChange: (n) => { spacesSig.value = n; },
          onLinkedWorkbenchesChange: (n) => { linkedSig.value = n; },
        },
        setQuery: (v) => { q.value = v; },
        setModifiedOnly: (v) => { modOnly.value = v; },
        setSection: (v) => { sec.value = v; },
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      window.__spCtx = { ac, state, spacesSig, linkedSig };
      const deadline = Date.now() + 5000;
      while (Date.now() < deadline) {
        if (document.querySelector('[data-part="spaces-root"]')) break;
        await new Promise((r) => setTimeout(r, 20));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    // --- EC1: Idle 0-spaces state at 443x862 (owner feedback viewport & theme) ---
    await setViewport(443, 862, true, 2.44, 'terminal-one-dark', 'dark', 'ltr');
    const ec1 = await cdp.evalJs<{
      createDisp: string;
      joinDisp: string;
      inviteDisp: string;
      activeDisp: string;
      quietDisp: string;
      quietText: string;
      linkedBorderTop: number;
      createExp: string | null;
      joinExp: string | null;
    }>(`(() => {
      const sec = document.querySelector('[data-part="spaces-root"]');
      const disp = (p) => getComputedStyle(sec.querySelector('[data-part="' + p + '"]')).display;
      const linked = sec.querySelector('[data-part="linked-workbenches-panel"]');
      return {
        createDisp: disp('space-create-form'),
        joinDisp: disp('space-join-form'),
        inviteDisp: disp('created-invite-row'),
        activeDisp: disp('spaces-active-wrap'),
        quietDisp: disp('spaces-quiet-row'),
        quietText: sec.querySelector('[data-part="spaces-quiet-row"]').textContent.trim(),
        linkedBorderTop: parseFloat(getComputedStyle(linked).borderBlockStartWidth || '0'),
        createExp: sec.querySelector('[data-action="open-create-space"]').getAttribute('aria-expanded'),
        joinExp: sec.querySelector('[data-action="open-join-space"]').getAttribute('aria-expanded'),
      };
    })()`);
    assert.equal(ec1.createDisp, 'none', 'EC1: createForm hidden at 0 spaces');
    assert.equal(ec1.joinDisp, 'none', 'EC1: joinForm hidden at 0 spaces');
    assert.equal(ec1.inviteDisp, 'none', 'EC1: createdInviteRow hidden at 0 spaces');
    assert.equal(ec1.activeDisp, 'none', 'EC1: activeSpacesWrap hidden at 0 spaces');
    assert.notEqual(ec1.quietDisp, 'none', 'EC1: calm empty state visible at 0 spaces');
    assert.equal(ec1.quietText.includes('Create or join a shared space'), false, 'EC1: redundant copy removed');
    assert.ok(ec1.linkedBorderTop >= 1, 'EC1: Linked workbenches separated by hairline');
    assert.equal(ec1.createExp, 'false', 'EC1: createBtn aria-expanded=false');
    assert.equal(ec1.joinExp, 'false', 'EC1: joinBtn aria-expanded=false');

    const idleM = await measureSpaces();
    assert.deepEqual(idleM.hiddenLeaks, [], 'idle: 0 hidden leaks');
    assert.deepEqual(idleM.clippedPlaceholders, [], 'idle: 0 clipped placeholders');
    assert.deepEqual(idleM.missingLabels, [], 'idle: all visible inputs labeled');
    assert.deepEqual(idleM.tightGaps, [], 'idle: >= 8px gaps');
    assert.equal(idleM.overflow, 0, 'idle: 0 page overflow');
    assert.equal(idleM.secOverflow, 0, 'idle: 0 section overflow');
    assert.ok(idleM.primaryCount <= 1, `idle: <=1 primary CTA, got ${idleM.primaryCount}`);
    assert.deepEqual(idleM.smallHits, [], 'idle 443: >= 44px coarse hits');
    assert.deepEqual(idleM.hitOverlaps, [], 'idle 443: 0 hit overlaps');
    assert.equal(idleM.linkedStacked, true, 'idle 443: Linked workbenches stacked on mobile');
    await saveShot('spaces_idle_443_tod_dark');

    // --- EC3: Symmetric open/close, sibling 1-tap switch, Cancel/Escape focus restore, IME safety ---
    const ec3 = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const sec = document.querySelector('[data-part="spaces-root"]');
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const cBtn = sec.querySelector('[data-action="open-create-space"]');
      const jBtn = sec.querySelector('[data-action="open-join-space"]');
      const cForm = sec.querySelector('[data-part="space-create-form"]');
      const jForm = sec.querySelector('[data-part="space-join-form"]');
      const cCancel = sec.querySelector('[data-action="cancel-create-space"]');

      cBtn.click(); await raf2();
      const s1 = { cExp: cBtn.getAttribute('aria-expanded'), cVis: getComputedStyle(cForm).display !== 'none', jVis: getComputedStyle(jForm).display !== 'none', primaries: [...sec.querySelectorAll('imp-button[variant="primary"]')].filter((b) => getComputedStyle(b).display !== 'none' && b.getBoundingClientRect().height > 0).length };
      cBtn.click(); await raf2();
      const s2 = { cExp: cBtn.getAttribute('aria-expanded'), cHidden: getComputedStyle(cForm).display === 'none' };
      cBtn.click(); await raf2();
      const s3 = { cExp: cBtn.getAttribute('aria-expanded'), cVis: getComputedStyle(cForm).display !== 'none' };

      // 1-tap sibling switch to Join
      jBtn.click(); await raf2();
      const sSwitch = { cExp: cBtn.getAttribute('aria-expanded'), jExp: jBtn.getAttribute('aria-expanded'), cHidden: getComputedStyle(cForm).display === 'none', jVis: getComputedStyle(jForm).display !== 'none' };

      // IME composing Escape must NOT close joinForm
      const jInp = sec.querySelector('[data-part="join-invite-input"] input');
      jInp.focus();
      jInp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', isComposing: true, bubbles: true, cancelable: true }));
      await raf2();
      const imeKeptOpen = getComputedStyle(jForm).display !== 'none';

      // Real Escape closes joinForm and restores focus to joinBtn
      jInp.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
      await raf2();
      const escClosed = getComputedStyle(jForm).display === 'none' && jBtn.getAttribute('aria-expanded') === 'false';
      const escFocusRestored = document.activeElement === jBtn || jBtn.contains(document.activeElement);

      // Re-open Create, then Cancel restores focus to createBtn
      cBtn.click(); await raf2();
      cCancel.click(); await raf2();
      const cancelClosed = getComputedStyle(cForm).display === 'none' && cBtn.getAttribute('aria-expanded') === 'false';
      const cancelFocusRestored = document.activeElement === cBtn || cBtn.contains(document.activeElement);

      return { s1, s2, s3, sSwitch, imeKeptOpen, escClosed, escFocusRestored, cancelClosed, cancelFocusRestored };
    })()`);
    assert.deepEqual(ec3['s1'], { cExp: 'true', cVis: true, jVis: false, primaries: 1 }, 'EC3: 1st click opens Create with <=1 primary CTA');
    assert.deepEqual(ec3['s2'], { cExp: 'false', cHidden: true }, 'EC3: 2nd click closes Create');
    assert.deepEqual(ec3['s3'], { cExp: 'true', cVis: true }, 'EC3: 3rd click reopens Create');
    assert.deepEqual(ec3['sSwitch'], { cExp: 'false', jExp: 'true', cHidden: true, jVis: true }, 'EC3: sibling 1-tap switches to Join');
    assert.equal(ec3['imeKeptOpen'], true, 'EC3: IME Escape does not close form');
    assert.equal(ec3['escClosed'], true, 'EC3: Escape closes Join form');
    assert.equal(ec3['escFocusRestored'], true, 'EC3: Escape restores focus to trigger');
    assert.equal(ec3['cancelClosed'], true, 'EC3: Cancel closes Create form');
    assert.equal(ec3['cancelFocusRestored'], true, 'EC3: Cancel restores focus to trigger');

    // --- EC1 Local <-> Remote target width parity + EC5 error/offline notice ---
    const remoteWidths = await cdp.evalJs<{
      remoteHiddenLocal: boolean;
      remoteVisRemote: boolean;
      nameW: number;
      selW: number;
      remoteW: number;
      remoteHiddenBack: boolean;
    }>(`(async () => {
      const sec = document.querySelector('[data-part="spaces-root"]');
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      sec.querySelector('[data-action="open-create-space"]').click();
      await raf2();
      const nameInp = sec.querySelector('imp-input[data-field="create-name"]');
      const targetSel = sec.querySelector('imp-select[data-field="create-target"]');
      const remoteInp = sec.querySelector('imp-input[data-field="create-remote-url"]');
      const remoteHiddenLocal = getComputedStyle(remoteInp).display === 'none' || getComputedStyle(remoteInp.closest('imp-field')).display === 'none';
      targetSel.value = 'remote';
      targetSel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'remote' }, bubbles: true }));
      await raf2();
      const remoteVisRemote = getComputedStyle(remoteInp).display !== 'none' && getComputedStyle(remoteInp.closest('imp-field')).display !== 'none';
      const nameW = Math.round(nameInp.getBoundingClientRect().width);
      const selW = Math.round(targetSel.getBoundingClientRect().width);
      const remoteW = Math.round(remoteInp.getBoundingClientRect().width);
      return { remoteHiddenLocal, remoteVisRemote, nameW, selW, remoteW, remoteHiddenBack: false };
    })()`);
    assert.equal(remoteWidths.remoteHiddenLocal, true, 'EC1: remote URL hidden when local');
    assert.equal(remoteWidths.remoteVisRemote, true, 'EC1: remote URL visible when remote');
    assert.ok(Math.abs(remoteWidths.nameW - remoteWidths.selW) <= 2, `EC1: input (${remoteWidths.nameW}) matches select (${remoteWidths.selW})`);
    assert.ok(Math.abs(remoteWidths.remoteW - remoteWidths.nameW) <= 2, `EC1: remote URL (${remoteWidths.remoteW}) matches name (${remoteWidths.nameW})`);

    const createRemoteM = await measureSpaces();
    assert.deepEqual(createRemoteM.hiddenLeaks, [], 'create remote: 0 hidden leaks');
    assert.deepEqual(createRemoteM.clippedPlaceholders, [], 'create remote: 0 clipped placeholders');
    assert.deepEqual(createRemoteM.missingLabels, [], 'create remote: all inputs labeled');
    assert.deepEqual(createRemoteM.tightGaps, [], 'create remote: >= 8px gaps');
    assert.ok(createRemoteM.primaryCount <= 1, `create remote: <=1 primary CTA, got ${createRemoteM.primaryCount}`);
    assert.equal(createRemoteM.overflow, 0, 'create remote: 0 overflow');
    await saveShot('spaces_create_remote_443_tod_dark');

    // Toggle back to local, trigger offline error notice (EC5), then create Team Core (EC2 invite from Create).
    const createFlow = await cdp.evalJs<{
      noticeVis: boolean;
      noticeTone: string;
      inviteVisAfterCreate: boolean;
      createFormHiddenAfterCreate: boolean;
      inviteText: string;
      copiedAfterClick: string[];
    }>(`(async () => {
      const sec = document.querySelector('[data-part="spaces-root"]');
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const targetSel = sec.querySelector('imp-select[data-field="create-target"]');
      targetSel.value = 'local';
      targetSel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'local' }, bubbles: true }));
      const nameInp = sec.querySelector('imp-input[data-field="create-name"]');
      const slugInp = sec.querySelector('imp-input[data-field="create-slug"]');
      nameInp.value = 'Core Runtime';
      slugInp.value = 'team-core';

      // Trigger offline failure first (EC5)
      window.__spCtx.state.failNextCreate = true;
      sec.querySelector('[data-part="space-create-form"]').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 30));
      await raf2();
      const notice = sec.querySelector('[data-part="spaces-notice"]');
      const noticeVis = getComputedStyle(notice).display !== 'none';
      const noticeTone = notice.getAttribute('tone') || '';

      // Retry succeeds and shows createdInviteRow outside hidden createForm (EC2)
      sec.querySelector('[data-part="space-create-form"]').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 40));
      await raf2();
      const invRow = sec.querySelector('[data-part="created-invite-row"]');
      const cForm = sec.querySelector('[data-part="space-create-form"]');
      const invCode = sec.querySelector('[data-part="created-invite-url"]');
      sec.querySelector('[data-action="copy-created-invite"]').click();
      await raf2();
      return {
        noticeVis,
        noticeTone,
        inviteVisAfterCreate: getComputedStyle(invRow).display !== 'none' && invRow.getBoundingClientRect().height > 0,
        createFormHiddenAfterCreate: getComputedStyle(cForm).display === 'none',
        inviteText: invCode.textContent.trim(),
        copiedAfterClick: [...window.__spCtx.state.copied],
      };
    })()`);
    assert.equal(createFlow.noticeVis, true, 'EC5: offline/error notice visible');
    assert.equal(createFlow.noticeTone, 'danger', 'EC5: error notice has danger tone');
    assert.equal(createFlow.createFormHiddenAfterCreate, true, 'EC2: createForm hidden after create');
    assert.equal(createFlow.inviteVisAfterCreate, true, 'EC2: createdInviteRow visible outside hidden createForm');
    assert.match(createFlow.inviteText, /#invite=tok_single_use_team-core/);
    assert.ok(createFlow.copiedAfterClick.some((x) => x.includes('tok_single_use_team-core')), 'EC2: copy button copies invite URL');

    // Join second space (Design Ops) via Preview + Join at 375x812 (EC3/EC4).
    await setViewport(375, 812, true, 1, 'terminal-one-dark', 'dark', 'ltr');
    const joinBefore = await cdp.evalJs<{
      joinDisabledBefore: boolean;
      joinVariantBefore: string;
      previewVariantBefore: string;
      previewVisAfter: boolean;
      joinDisabledAfter: boolean;
      joinVariantAfter: string;
    }>(`(async () => {
      const sec = document.querySelector('[data-part="spaces-root"]');
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      sec.querySelector('[data-action="open-join-space"]').click();
      await raf2();
      const jSub = sec.querySelector('[data-action="submit-join-space"]');
      const jPrev = sec.querySelector('[data-action="preview-invite"]');
      const joinDisabledBefore = Boolean(jSub.disabled);
      const joinVariantBefore = jSub.getAttribute('variant') || '';
      const previewVariantBefore = jPrev.getAttribute('variant') || '';
      const jInp = sec.querySelector('imp-input[data-field="join-invite-input"]');
      jInp.value = 'https://spaces.example.org/?store=design-ops#invite=inv_design_ops_12345';
      jPrev.click();
      await new Promise((r) => setTimeout(r, 30));
      await raf2();
      const prevCard = sec.querySelector('[data-part="join-preview"]');
      return {
        joinDisabledBefore,
        joinVariantBefore,
        previewVariantBefore,
        previewVisAfter: getComputedStyle(prevCard).display !== 'none',
        joinDisabledAfter: Boolean(jSub.disabled),
        joinVariantAfter: jSub.getAttribute('variant') || '',
      };
    })()`);
    assert.equal(joinBefore.joinDisabledBefore, true, 'Join disabled before preview');
    assert.notEqual(joinBefore.joinVariantBefore, 'primary', 'Disabled Join space is not muddy primary');
    assert.equal(joinBefore.previewVariantBefore, 'primary', 'Preview invite is primary before preview');
    assert.equal(joinBefore.previewVisAfter, true, 'Preview card visible');
    assert.equal(joinBefore.joinDisabledAfter, false, 'Join enabled after preview');
    assert.equal(joinBefore.joinVariantAfter, 'primary', 'Join promoted to primary after preview');

    const join375M = await measureSpaces();
    assert.deepEqual(join375M.hiddenLeaks, [], 'join 375: 0 hidden leaks');
    assert.deepEqual(join375M.clippedPlaceholders, [], 'join 375: 0 clipped placeholders');
    assert.deepEqual(join375M.tightGaps, [], 'join 375: >= 8px gaps');
    assert.equal(join375M.overflow, 0, 'join 375: 0 overflow');
    assert.ok(join375M.primaryCount <= 1, `join 375: <=1 primary CTA, got ${join375M.primaryCount}`);
    await saveShot('spaces_join_preview_375_tod_dark');

    // Submit Join -> now we have 2 shared spaces (Core Runtime + Design Ops). Also add a Linked Workbench.
    // Test EC2: generate invite from Members while createForm is hidden, dismiss, regenerate, then switch spaces to clear stale invite!
    const ec2Members = await cdp.evalJs<{
      spaceCount: number;
      invVisFromMembers: boolean;
      createFormHidden: boolean;
      invOverflow: number;
      dismissHidden: boolean;
      clearedOnSpaceSwitch: boolean;
      rogueTablists: number;
      subTabCount: number;
    }>(`(async () => {
      const sec = document.querySelector('[data-part="spaces-root"]');
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      sec.querySelector('[data-part="space-join-form"]').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 40));
      await raf2();

      // Add a linked workbench
      sec.querySelector('imp-input[data-field="linked-label"]').value = 'Research Hub';
      sec.querySelector('imp-input[data-field="linked-url"]').value = 'https://research.example.org';
      sec.querySelector('[data-part="linked-workbench-form"]').dispatchEvent(new Event('submit', { bubbles: true, cancelable: true }));
      await new Promise((r) => setTimeout(r, 30));
      await raf2();

      // Dismiss any existing invite first
      const dismissBtn = sec.querySelector('[data-action="dismiss-created-invite"]');
      if (dismissBtn && getComputedStyle(sec.querySelector('[data-part="created-invite-row"]')).display !== 'none') {
        dismissBtn.click();
        await raf2();
      }
      const dismissHidden = getComputedStyle(sec.querySelector('[data-part="created-invite-row"]')).display === 'none';

      // Select Core Runtime via spaceTabs, then click Invite member from Members tab
      const spTabs = sec.querySelector('[data-part="space-tabs"]');
      const coreTab = spTabs.querySelector('[data-tab-id="team-core"]');
      if (coreTab) coreTab.click();
      await new Promise((r) => setTimeout(r, 40));
      await raf2();

      sec.querySelector('[data-action="invite-member"]').click();
      await new Promise((r) => setTimeout(r, 30));
      await raf2();
      const invRow = sec.querySelector('[data-part="created-invite-row"]');
      const cForm = sec.querySelector('[data-part="space-create-form"]');
      const invVisFromMembers = getComputedStyle(invRow).display !== 'none' && invRow.getBoundingClientRect().height > 0;
      const createFormHidden = getComputedStyle(cForm).display === 'none';
      const invOverflow = Math.max(0, invRow.scrollWidth - invRow.clientWidth);

      // Switch to Design Ops -> stale invite must clear/hide
      const designTab = spTabs.querySelector('[data-tab-id="design-ops"]');
      if (designTab) designTab.click();
      await new Promise((r) => setTimeout(r, 40));
      await raf2();
      const clearedOnSpaceSwitch = getComputedStyle(invRow).display === 'none';

      // Switch back to Core Runtime and re-create invite for populated Members screenshot
      if (coreTab) coreTab.click();
      await new Promise((r) => setTimeout(r, 40));
      sec.querySelector('[data-action="invite-member"]').click();
      await new Promise((r) => setTimeout(r, 30));
      await raf2();

      const rogueTablists = [...sec.querySelectorAll('[role="tablist"]')].filter((el) => !el.closest('imp-tabs')).length;
      const subTabs = sec.querySelector('imp-tabs[data-part="space-subtabs"]');
      return {
        spaceCount: spTabs.querySelectorAll('[role="tab"]').length,
        invVisFromMembers,
        createFormHidden,
        invOverflow,
        dismissHidden,
        clearedOnSpaceSwitch,
        rogueTablists,
        subTabCount: subTabs ? subTabs.querySelectorAll('[role="tab"]').length : 0,
      };
    })()`);
    assert.equal(ec2Members.spaceCount, 2, 'EC3: >=2 spaces rendered in <imp-tabs>');
    assert.equal(ec2Members.dismissHidden, true, 'EC2: dismiss hides createdInviteRow');
    assert.equal(ec2Members.createFormHidden, true, 'EC2: createForm remains hidden');
    assert.equal(ec2Members.invVisFromMembers, true, 'EC2: invite from Members is visible while createForm hidden');
    assert.equal(ec2Members.invOverflow, 0, 'EC2: createdInviteRow has 0 overflow');
    assert.equal(ec2Members.clearedOnSpaceSwitch, true, 'EC2: switching spaces clears stale invite');
    assert.equal(ec2Members.rogueTablists, 0, 'EC3: 0 rogue role=tablist outside <imp-tabs>');
    assert.equal(ec2Members.subTabCount, 3, 'EC3: <imp-tabs> has Members | Channels | My agents');

    // --- EC3: <imp-tabs> keyboard ArrowRight/ArrowLeft in LTR & RTL ---
    const tabNav = await cdp.evalJs<{ ltrNext: string; ltrPrev: string; rtlNext: string }>(`(async () => {
      const sec = document.querySelector('[data-part="spaces-root"]');
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const subTabs = sec.querySelector('imp-tabs[data-part="space-subtabs"]');
      const memTab = subTabs.querySelector('[data-tab-id="members"]');
      memTab.focus();
      await raf2();
      memTab.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
      await raf2();
      const ltrNext = subTabs.value;
      const active1 = document.activeElement;
      active1.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true, cancelable: true }));
      await raf2();
      const ltrPrev = subTabs.value;

      // Flip RTL: ArrowLeft advances forward from Members -> Channels
      document.documentElement.dir = 'rtl';
      await raf2();
      const memTabRtl = subTabs.querySelector('[data-tab-id="members"]');
      memTabRtl.focus();
      memTabRtl.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowLeft', bubbles: true, cancelable: true }));
      await raf2();
      const rtlNext = subTabs.value;
      document.documentElement.dir = 'ltr';
      subTabs.value = 'members';
      subTabs.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'members' }, bubbles: true }));
      await raf2();
      return { ltrNext, ltrPrev, rtlNext };
    })()`);
    assert.equal(tabNav.ltrNext, 'channels', 'EC3: LTR ArrowRight moves Members -> Channels');
    assert.equal(tabNav.ltrPrev, 'members', 'EC3: LTR ArrowLeft moves Channels -> Members');
    assert.equal(tabNav.rtlNext, 'channels', 'EC3: RTL ArrowLeft moves Members -> Channels');

    // --- EC4: Full 5-viewport + 600px container responsive sweep across tabs, themes & LTR/RTL ---
    const matrix: Array<{
      name: string;
      width: number;
      height: number;
      mobile: boolean;
      dpr: number;
      theme: string;
      scheme: 'dark' | 'light';
      dir: 'ltr' | 'rtl';
      tab: 'members' | 'channels' | 'agents';
      hostW?: number;
      expectStacked: boolean;
      shot?: string;
    }> = [
      { name: 'm375_members', width: 375, height: 812, mobile: true, dpr: 1, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', tab: 'members', expectStacked: true },
      { name: 'm375_agents', width: 375, height: 812, mobile: true, dpr: 1, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', tab: 'agents', expectStacked: true },
      { name: 'm443_members_tod', width: 443, height: 862, mobile: true, dpr: 2.44, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', tab: 'members', expectStacked: true, shot: 'spaces_populated_members_invite_443_tod_dark' },
      { name: 'm443_rtl_light', width: 443, height: 862, mobile: true, dpr: 1, theme: 'default', scheme: 'light', dir: 'rtl', tab: 'members', expectStacked: true, shot: 'spaces_rtl_443_default_light' },
      { name: 't768_agents_light', width: 768, height: 1024, mobile: true, dpr: 1, theme: 'default', scheme: 'light', dir: 'ltr', tab: 'agents', expectStacked: false, shot: 'spaces_populated_agents_768_default_light' },
      { name: 't1024_channels_dark', width: 1024, height: 768, mobile: false, dpr: 1, theme: 'default', scheme: 'dark', dir: 'ltr', tab: 'channels', expectStacked: false, shot: 'spaces_populated_channels_1024_default_dark' },
      { name: 'd1440_members_tod', width: 1440, height: 900, mobile: false, dpr: 1, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', tab: 'members', expectStacked: false, shot: 'spaces_populated_1440_tod_dark' },
      { name: 'd1440_agents_light', width: 1440, height: 900, mobile: false, dpr: 1, theme: 'default', scheme: 'light', dir: 'ltr', tab: 'agents', expectStacked: false, shot: 'spaces_populated_1440_default_light' },
      { name: 'split600_members', width: 1440, height: 900, mobile: false, dpr: 1, theme: 'terminal-one-dark', scheme: 'dark', dir: 'ltr', tab: 'members', hostW: 600, expectStacked: true },
    ];

    for (const m of matrix) {
      await setViewport(m.width, m.height, m.mobile, m.dpr, m.theme, m.scheme, m.dir, m.hostW);
      await cdp.evalJs(`(async () => {
        const subTabs = document.querySelector('imp-tabs[data-part="space-subtabs"]');
        const btn = subTabs?.querySelector('[data-tab-id=' + ${JSON.stringify(m.tab)} + ']');
        if (btn) btn.click();
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const res = await measureSpaces();
      assert.equal(res.overflow, 0, `${m.name}: page overflow ${res.overflow}`);
      assert.equal(res.secOverflow, 0, `${m.name}: section overflow ${res.secOverflow}`);
      assert.deepEqual(res.hiddenLeaks, [], `${m.name}: 0 hidden leaks`);
      assert.deepEqual(res.clippedPlaceholders, [], `${m.name}: 0 clipped placeholders`);
      assert.deepEqual(res.missingLabels, [], `${m.name}: all visible form controls labeled`);
      assert.deepEqual(res.tightGaps, [], `${m.name}: >= 8px gaps`);
      assert.ok(res.primaryCount <= 1, `${m.name}: <= 1 primary CTA, got ${res.primaryCount}`);
      assert.ok(res.minFontPx >= 11, `${m.name}: min font ${res.minFontPx} >= 11px`);
      for (const bh of res.badgeHeights) {
        assert.ok(bh <= 24, `${m.name}: badge height ${bh} <= 24`);
      }
      const maxRow = m.mobile ? 56 : 40;
      for (const [part, hs] of Object.entries(res.rowHeights)) {
        for (const h of hs) {
          assert.ok(h <= maxRow, `${m.name}: ${part} height ${h} <= ${maxRow}`);
        }
      }
      if (m.mobile) {
        assert.deepEqual(res.smallHits, [], `${m.name}: >= 44px coarse hits`);
      }
      assert.deepEqual(res.hitOverlaps, [], `${m.name}: 0 hit overlaps`);
      if (m.expectStacked) {
        assert.equal(res.linkedStacked, true, `${m.name}: Linked workbenches stacked`);
      } else {
        assert.equal(res.linkedHorizontal, true, `${m.name}: Linked workbenches horizontal`);
      }
      if (m.shot) await saveShot(m.shot);
    }

    // --- EC5: one-way <imp-confirm-gate> on member Remove ---
    await setViewport(1440, 900, false, 1, 'terminal-one-dark', 'dark', 'ltr');
    const gateCheck = await cdp.evalJs<{ opened: boolean; rev: string; removed: string[] }>(`(async () => {
      const sec = document.querySelector('[data-part="spaces-root"]');
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const subTabs = sec.querySelector('imp-tabs[data-part="space-subtabs"]');
      subTabs.querySelector('[data-tab-id="members"]').click();
      await raf2();
      const bobRow = sec.querySelector('[data-part="member-row"][data-principal="human:bob"]');
      bobRow.querySelector('[data-action="remove-member"]').click();
      await raf2();
      const gate = document.querySelector('imp-confirm-gate');
      const opened = Boolean(gate && gate.open);
      const rev = gate?.reversibility || '';
      if (gate?.onConfirm) await gate.onConfirm();
      if (gate) gate.open = false;
      await new Promise((r) => setTimeout(r, 30));
      return { opened, rev, removed: [...window.__spCtx.state.removed] };
    })()`);
    assert.equal(gateCheck.opened, true, 'EC5: <imp-confirm-gate> opens on Remove member');
    assert.equal(gateCheck.rev, 'one-way', 'EC5: Remove member gate is one-way');
    assert.deepEqual(gateCheck.removed, ['team-core:human:bob'], 'EC5: confirming gate removes member');

    await cdp.evalJs('window.__spCtx.ac.abort()');
    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), [], '0 CSP violations');
    assert.deepEqual(pageErrors, [], '0 page errors');
    assert.deepEqual(consoleErrors, [], '0 console errors');
  });
});
