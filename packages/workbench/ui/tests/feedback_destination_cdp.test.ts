// Headless-Chrome CDP verification for the Feedback modal dual-destination picker
// (`GitHub Issue` default vs `Impromptu (self-solve)`) across 1440x900 and 390x844
// in dark and light themes, including clipboard copy/fallback, popup-blocked link,
// fail-closed annotated screenshot export, draft recovery, and config overrides.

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
const SHOT_DIR = process.env['IMP_SAVE_SCREENSHOTS']?.trim() ?? '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-fb-dest';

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
  const wbCss = ['shell.css', 'topbar.css', 'bottombar.css', 'omnibox.css', 'feedback.css']
    .map((c) => `<link rel="stylesheet" href="${origin}/plugin-assets/workbench/${c}">`)
    .join('\n');
  return `<!doctype html>
<html lang="en" data-theme="terminal-one-dark" data-scheme="dark" data-contrast="normal" dir="ltr">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="imp-ui-build-id" content="0.4.2-cdp1234">
<meta name="imp-asset-manifest" content="${MH}">
<link rel="stylesheet" href="${base}/theme.css">
<link rel="stylesheet" href="${base}/theme/themes/terminal-one-dark.css">
<link rel="stylesheet" href="${base}/theme/themes/warm-paper.css">
<link rel="stylesheet" href="${base}/boot.css">
${compCss}
${wbCss}
<style nonce="${NONCE}">
  html, body { margin: 0; inline-size: 100%; block-size: 100dvh; background: var(--imp-surface-1); color: var(--imp-fg); font-family: var(--imp-font-sans, system-ui, sans-serif); }
  #host { padding: 24px; display: flex; flex-direction: column; gap: 12px; }
  .sample-card { padding: 16px; border: 1px solid var(--imp-border); border-radius: var(--imp-radius-md); background: var(--imp-surface-2); max-inline-size: 32rem; }
</style>
<script type="importmap" nonce="${NONCE}">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="host">
  <div class="sample-card">
    <strong>Impromptu Workspace</strong>
    <p>Settings preview behind the Feedback modal.</p>
  </div>
</div>
<script type="module" nonce="${NONCE}">
import * as reactive from '@imp/core/reactive.js';
import * as idbMod from '@imp/core/idb.js';
import * as stateMod from '@imp/core/state.js';
import * as memMod from '@imp/core/transports/memory.js';
import * as wb from '@plugin/workbench/index.js';
import * as wbFeedback from '@plugin/workbench/feedback.js';

window.__cspViolations = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});

window.__annotatorCssUrl = ${JSON.stringify(`${base}/components/canvas_annotator.css`)};
window.__mod = { reactive, idbMod, stateMod, memMod, wb, wbFeedback };

window.__makeHarness = (cfg = {}) => {
  const ac = new AbortController();
  const instanceId = 'fb-dest-' + Math.random().toString(36).slice(2);
  const storeId = 'default';
  const principalHash = wb.computePrincipalHash('alice', true);
  const idb = idbMod.createIdbStorage({ instanceId, principalHash, storeId, indexedDB, signal: ac.signal });
  let state;
  const cache = wb.createOfflineCache({ idb, isOnline: () => state.sync.peek().phase === 'live' });
  const storage = wb.createWorkbenchIdbStateStorage({
    idb, indexedDB, caches, offlineCache: cache, storeId,
    allowLegacyMigration: false, getActiveViewId: () => 'settings',
  });
  const transport = memMod.createMemoryTransport({ storeId });
  state = stateMod.createState({
    storeId,
    instanceId,
    principalHash,
    transport,
    storage,
    locks: idbMod.createLeaderLock({ locks: navigator.locks, storage: localStorage }),
  });
  const localSubmits = [];
  const fb = wbFeedback.createWorkbenchFeedback({
    doc: document,
    annotatorCssUrl: window.__annotatorCssUrl,
    getUiVersion: () => '0.4.2-cdp1234',
    enabled: reactive.signal(true),
    defaultIncludeScreenshot: reactive.signal(cfg.includeScreenshot !== false),
    ...(cfg.defaultDestination ? { defaultDestination: cfg.defaultDestination } : {}),
    ...(cfg.githubRepo ? { githubRepo: cfg.githubRepo } : {}),
    getSnapshotMeta: () => ({
      url: cfg.url || 'https://app.example.test:7701/?view=settings&tab=cloud&token=secret_tok_99&session=sess_99#priv',
      view: 'settings',
      threadId: 'msg-private-0001',
      focusedPane: 'settings',
      viewportMode: window.innerWidth < 768 ? 'mobile' : 'desktop',
      syncPhase: state.sync.peek().phase,
      lastSeq: state.sync.peek().lastSeq,
      pendingCount: state.sync.peek().pendingCount,
    }),
    getRecentErrors: () => ['secret err ' + ['', 'home', 'alice', 'private.ts'].join('/')],
    submit: async (req) => {
      localSubmits.push(req);
      if (cfg.failNextLocal) {
        cfg.failNextLocal = false;
        return { ok: false, retryable: false, status: 400, message: 'Simulated store rejection' };
      }
      return { ok: true, id: 'fb-local-' + localSubmits.length, seq: localSubmits.length };
    },
    state,
    offlineCache: cache,
    openSettings: () => {},
    signal: ac.signal,
  });
  return {
    fb,
    state,
    localSubmits,
    dispose: () => {
      ac.abort();
      state.dispose?.();
      document.querySelectorAll('imp-dialog[data-widget="workbench.feedback"], imp-toast').forEach((el) => el.remove());
    },
  };
};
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

describe('Feedback modal dual-destination CDP', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const httpErrors: string[] = [];

  const saveShot = async (name: string): Promise<void> => {
    if (!SHOT_DIR) return;
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOT_DIR, name), Buffer.from(String(res['data'] ?? ''), 'base64'));
  };

  const setViewport = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width,
      height,
      deviceScaleFactor: mobile ? 2 : 1,
      mobile,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    await cdp.evalJs('new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))');
  };

  const setTheme = async (scheme: 'dark' | 'light'): Promise<void> => {
    await cdp.evalJs(`(() => {
      const root = document.documentElement;
      root.dataset.theme = 'terminal-one-dark';
      root.dataset.scheme = ${JSON.stringify(scheme)};
      root.style.colorScheme = ${JSON.stringify(scheme)};
      return new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (u === '/') {
        res.writeHead(200, {
          'content-type': 'text/html; charset=utf-8',
          'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' data: blob:;`,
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
      httpErrors.push(`404 ${u}`);
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-fb-dest-cdp-'));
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
      if (typeof m.id === 'number') {
        const p = pending.get(m.id);
        pending.delete(m.id);
        if (p) {
          if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
          else p.res(m.result ?? {});
        }
      } else if (m.method === 'Runtime.exceptionThrown') {
        pageErrors.push(JSON.stringify(m.params?.['exceptionDetails'] ?? m.params));
      } else if (m.method === 'Runtime.consoleAPICalled' && m.params?.['type'] === 'error') {
        consoleErrors.push(JSON.stringify(m.params?.['args'] ?? m.params));
      } else if (m.method === 'Network.responseReceived') {
        const resp = m.params?.['response'] as { status?: number; url?: string } | undefined;
        if (resp && typeof resp.status === 'number' && resp.status >= 400) {
          httpErrors.push(`${resp.status} ${resp.url ?? ''}`);
        }
      }
    });
    const send = (method: string, params: Record<string, unknown> = {}) =>
      new Promise<Record<string, unknown>>((res, rej) => {
        const id = ++seq;
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    cdp = {
      send,
      evalJs: async <T>(expression: string): Promise<T> => {
        const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
        if (r['exceptionDetails']) {
          throw new Error(`evalJs failed: ${JSON.stringify(r['exceptionDetails'])}`);
        }
        return (r['result'] as { value: T } | undefined)?.value as T;
      },
      close: () => ws.close(),
    };
    await cdp.send('Runtime.enable');
    await cdp.send('Network.enable');
    await cdp.send('Page.enable');
    await cdp.send('Page.navigate', { url: origin });
    for (let i = 0; i < 100; i++) {
      if (await cdp.evalJs<boolean>('Boolean(window.__ready)')) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(await cdp.evalJs<boolean>('Boolean(window.__ready)'), true, 'harness booted');
  });

  after(async () => {
    cdp?.close();
    if (chr && chr.exitCode === null && chr.signalCode === null) {
      const exited = new Promise<void>((r) => chr!.once('exit', () => r()));
      chr.kill('SIGKILL');
      await Promise.race([exited, new Promise<void>((r) => setTimeout(r, 5_000).unref())]);
    }
    await new Promise<void>((r) => (srv ? srv.close(() => r()) : r()));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  });

  it('renders GitHub Issue (default) + Impromptu (self-solve) cleanly across 1440x900 & 390x844 x dark/light with 0 overflow', async () => {
    const viewports = [
      { width: 1440, height: 900, mobile: false, tag: '1440x900' },
      { width: 390, height: 844, mobile: true, tag: '390x844' },
    ] as const;

    for (const vp of viewports) {
      await setViewport(vp.width, vp.height, vp.mobile);
      for (const scheme of ['dark', 'light'] as const) {
        await setTheme(scheme);
        const metrics = await cdp.evalJs<{
          dest: string;
          ghChecked: string | null;
          impChecked: string | null;
          ghText: string;
          impText: string;
          hint: string;
          ghTab: number;
          impTab: number;
          docOverflow: number;
          surfaceOverflow: number;
          formOverflow: number;
          groupOverflow: number;
          surfaceFitsVp: boolean;
          ghHeight: number;
          impHeight: number;
          ghLines: number;
          impLines: number;
          hasShot: boolean;
          fileInput: { hidden: boolean; display: string; opacity: string; tabIndex: number; ariaHidden: string | null; w: number; h: number } | null;
        }>(`(async () => {
          window.__h?.dispose();
          delete window.__impDirectStoreConfig;
          window.__h = window.__makeHarness();
          await window.__h.fb.openDialog();
          const dlg = document.querySelector('#workbench-feedback-dialog');
          for (let i = 0; i < 60; i++) {
            const card = dlg.querySelector('[data-part="screenshot-card"]');
            if (card?.dataset.hasShot === 'true' || !card?.dataset.capturing) break;
            await new Promise((r) => setTimeout(r, 25));
          }
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const sum = dlg.querySelector('imp-input[aria-label="Summary"] input');
          sum.value = 'Settings card clips on narrow viewport';
          sum.dispatchEvent(new Event('input', { bubbles: true }));
          const det = dlg.querySelector('imp-textarea[aria-label="Details"] textarea');
          det.value = 'Expected clean alignment without clipping.';
          det.dispatchEvent(new Event('input', { bubbles: true }));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const gh = dlg.querySelector('[data-destination="github"]');
          const imp = dlg.querySelector('[data-destination="impromptu"]');
          const surface = dlg.querySelector('.imp-dialog-surface');
          await Promise.allSettled(surface.getAnimations({ subtree: true }).map((a) => a.finished));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const form = dlg.querySelector('.imp-wb-fb-form');
          const group = dlg.querySelector('.imp-wb-fb-dest-group');
          const sr = surface.getBoundingClientRect();
          const lineCount = (el) => {
            const r = document.createRange();
            r.selectNodeContents(el);
            return r.getClientRects().length;
          };
          return {
            dest: dlg.dataset.destination,
            ghChecked: gh.getAttribute('aria-checked'),
            impChecked: imp.getAttribute('aria-checked'),
            ghText: gh.textContent.trim(),
            impText: imp.textContent.trim(),
            hint: dlg.querySelector('[data-part="destination-hint"]').textContent.trim(),
            ghTab: gh.tabIndex,
            impTab: imp.tabIndex,
            docOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            surfaceOverflow: surface.scrollWidth - surface.clientWidth,
            formOverflow: form.scrollWidth - form.clientWidth,
            groupOverflow: group.scrollWidth - group.clientWidth,
            surfaceFitsVp: sr.left >= 0 && sr.right <= window.innerWidth + 0.5 && sr.top >= 0 && sr.bottom <= window.innerHeight + 0.5,
            ghHeight: gh.getBoundingClientRect().height,
            impHeight: imp.getBoundingClientRect().height,
            ghLines: lineCount(gh),
            impLines: lineCount(imp),
            hasShot: dlg.querySelector('[data-part="screenshot-card"]')?.dataset.hasShot === 'true',
            fileInput: (() => {
              const fi = dlg.querySelector('input[type="file"][data-part="file-input"]');
              if (!fi) return null;
              const cs = getComputedStyle(fi);
              const r = fi.getBoundingClientRect();
              return { hidden: fi.hidden, display: cs.display, opacity: cs.opacity, tabIndex: fi.tabIndex, ariaHidden: fi.getAttribute('aria-hidden'), w: r.width, h: r.height };
            })(),
          };
        })()`);

        const label = `${vp.tag}-${scheme}`;
        assert.equal(metrics.dest, 'github', label);
        assert.equal(metrics.ghChecked, 'true', label);
        assert.equal(metrics.impChecked, 'false', label);
        assert.equal(metrics.ghText, 'GitHub Issue', label);
        assert.equal(metrics.impText, 'Impromptu (self-solve)', label);
        assert.ok(metrics.hint.startsWith('danielsuo/impromptu'), `${label}: hint=${metrics.hint}`);
        assert.equal(metrics.ghTab, 0, label);
        assert.equal(metrics.impTab, -1, label);
        assert.ok(metrics.docOverflow <= 0, `${label}: docOverflow=${metrics.docOverflow}`);
        assert.ok(metrics.surfaceOverflow <= 0, `${label}: surfaceOverflow=${metrics.surfaceOverflow}`);
        assert.ok(metrics.formOverflow <= 0, `${label}: formOverflow=${metrics.formOverflow}`);
        assert.ok(metrics.groupOverflow <= 0, `${label}: groupOverflow=${metrics.groupOverflow}`);
        assert.equal(metrics.surfaceFitsVp, true, `${label}: surface must fit viewport`);
        assert.equal(metrics.ghLines, 1, `${label}: GitHub Issue label stays single-line`);
        assert.equal(metrics.impLines, 1, `${label}: Impromptu (self-solve) label stays single-line`);
        assert.ok(metrics.fileInput, `${label}: feedback file input present`);
        assert.equal(metrics.fileInput.hidden, false, `${label}: file input not hidden (iOS WKWebView picker)`);
        assert.notEqual(metrics.fileInput.display, 'none', `${label}: file input not display:none`);
        assert.equal(metrics.fileInput.opacity, '0', `${label}: file input visually hidden`);
        assert.equal(metrics.fileInput.tabIndex, -1, `${label}: file input skipped from tab order`);
        assert.equal(metrics.fileInput.ariaHidden, 'true', `${label}: file input aria-hidden`);
        assert.ok(metrics.fileInput.w <= 1 && metrics.fileInput.h <= 1, `${label}: file input <= 1x1px (got ${metrics.fileInput.w}x${metrics.fileInput.h})`);
        if (vp.mobile) {
          assert.ok(
            metrics.ghHeight >= 44 && metrics.impHeight >= 44,
            `${label}: touch target >= 44px (got gh=${metrics.ghHeight}, imp=${metrics.impHeight})`,
          );
        }
        await saveShot(`feedback-default-${label}.png`);

        // Also capture the toggled Impromptu (self-solve) state via keyboard ArrowRight.
        const toggled = await cdp.evalJs<{ dest: string; impChecked: string | null; hint: string; focused: boolean }>(`(async () => {
          const dlg = document.querySelector('#workbench-feedback-dialog');
          const gh = dlg.querySelector('[data-destination="github"]');
          const imp = dlg.querySelector('[data-destination="impromptu"]');
          gh.focus();
          gh.dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true, cancelable: true }));
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return {
            dest: dlg.dataset.destination,
            impChecked: imp.getAttribute('aria-checked'),
            hint: dlg.querySelector('[data-part="destination-hint"]').textContent.trim(),
            focused: document.activeElement === imp,
          };
        })()`);
        assert.equal(toggled.dest, 'impromptu', label);
        assert.equal(toggled.impChecked, 'true', label);
        assert.equal(toggled.hint, 'This instance', label);
        assert.equal(toggled.focused, true, label);
        if (scheme === 'dark' && vp.tag === '1440x900') {
          await saveShot('feedback-impromptu-1440x900-dark.png');
        }
      }
    }
  });

  it('submits to GitHub Issues with same-gesture clipboard copy, fallback link, blur safety, dedup, and blob revocation', async () => {
    await setViewport(1440, 900, false);
    await setTheme('dark');
    const res = await cdp.evalJs<{
      order: string[];
      opens: Array<[string, string, string]>;
      localCount: number;
      copiedMime: string;
      copiedSize: number;
      readyVisible: boolean;
      readyAfterBlurChange: boolean;
      shotState: string;
      shotText: string;
      linkHref: string;
      linkTarget: string;
      linkRel: string;
      copyVisible: boolean;
      dlVisible: boolean;
      dlHref: string;
      dlName: string;
      formOverflow: number;
    }>(`(async () => {
      window.__h?.dispose();
      window.__h = window.__makeHarness();
      const order = [];
      const opens = [];
      const revoked = [];
      window.__revoked = revoked;
      const origOpen = window.open;
      const origRevoke = URL.revokeObjectURL.bind(URL);
      URL.revokeObjectURL = (u) => { revoked.push(u); return origRevoke(u); };
      window.open = (url, target, features) => {
        order.push('open');
        opens.push([String(url), String(target), String(features)]);
        return null; // matches HTML spec for noopener
      };
      let copiedBlob = null;
      const origClip = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: {
          write: async (items) => {
            order.push('clipboard');
            copiedBlob = await items[0].getType('image/png');
          },
        },
      });
      window.__restoreMocks = () => {
        window.open = origOpen;
        URL.revokeObjectURL = origRevoke;
        if (origClip) Object.defineProperty(navigator, 'clipboard', origClip);
        else delete navigator.clipboard;
      };

      await window.__h.fb.openDialog();
      const dlg = document.querySelector('#workbench-feedback-dialog');
      for (let i = 0; i < 60; i++) {
        if (dlg.querySelector('[data-part="screenshot-card"]')?.dataset.hasShot === 'true') break;
        await new Promise((r) => setTimeout(r, 25));
      }
      const sum = dlg.querySelector('imp-input[aria-label="Summary"] input');
      sum.focus();
      sum.value = 'Feedback button should open GitHub';
      sum.dispatchEvent(new Event('input', { bubbles: true }));
      const det = dlg.querySelector('imp-textarea[aria-label="Details"] textarea');
      det.value = 'Log at ' + ['', 'home', 'alice', 'imp.log'].join('/') + '\\nCookie: sid=c1; tok=c2\\nKey: ghp_1234567890abcdef';
      det.dispatchEvent(new Event('input', { bubbles: true }));

      // Submit via Ctrl+Enter + immediate duplicate Ctrl+Enter (must open only once).
      sum.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
      sum.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));

      const shotEl = dlg.querySelector('[data-part="github-screenshot-status"]');
      for (let i = 0; i < 60; i++) {
        if (shotEl.dataset.state && shotEl.dataset.state !== 'pending') break;
        await new Promise((r) => setTimeout(r, 20));
      }
      const ready = dlg.querySelector('[data-part="github-ready"]');
      const readyVisible = !ready.hidden;
      // Blurring Summary fires a change event with unchanged value — card must stay visible!
      sum.dispatchEvent(new Event('change', { bubbles: true }));
      const readyAfterBlurChange = !ready.hidden;
      const link = dlg.querySelector('[data-action="open-github-issue"]');
      const copyBtn = dlg.querySelector('[data-action="copy-screenshot"]');
      const dl = dlg.querySelector('[data-action="download-screenshot"]');
      const form = dlg.querySelector('.imp-wb-fb-form');
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return {
        order,
        opens,
        localCount: window.__h.localSubmits.length,
        copiedMime: copiedBlob?.type ?? '',
        copiedSize: copiedBlob?.size ?? 0,
        readyVisible,
        readyAfterBlurChange,
        shotState: shotEl.dataset.state ?? '',
        shotText: shotEl.textContent.trim(),
        linkHref: link.getAttribute('href') ?? '',
        linkTarget: link.getAttribute('target') ?? '',
        linkRel: link.getAttribute('rel') ?? '',
        copyVisible: !copyBtn.hidden,
        dlVisible: !dl.hidden,
        dlHref: dl.getAttribute('href') ?? '',
        dlName: dl.getAttribute('download') ?? '',
        formOverflow: form.scrollWidth - form.clientWidth,
      };
    })()`);

    assert.deepEqual(res.order, ['clipboard', 'open'], 'clipboard.write must precede window.open');
    assert.equal(res.opens.length, 1, 'duplicate Ctrl+Enter must not open two identical tabs');
    assert.equal(res.opens[0]?.[1], '_blank');
    assert.equal(res.opens[0]?.[2], 'noopener,noreferrer');
    assert.equal(res.localCount, 0, 'GitHub destination must not post to local Store');
    assert.equal(res.copiedMime, 'image/png');
    assert.ok(res.copiedSize > 0);
    assert.equal(res.readyVisible, true);
    assert.equal(res.readyAfterBlurChange, true);
    assert.equal(res.shotState, 'copied');
    assert.equal(res.shotText, 'Screenshot copied \u2014 press Cmd/Ctrl+V in the GitHub issue body');
    assert.equal(res.linkHref, res.opens[0]?.[0]);
    assert.equal(res.linkTarget, '_blank');
    assert.equal(res.linkRel, 'noopener noreferrer');
    assert.equal(res.copyVisible, true);
    assert.equal(res.dlVisible, true);
    assert.ok(res.dlHref.startsWith('blob:'));
    assert.equal(res.dlName, 'impromptu-feedback.png');
    assert.ok(res.formOverflow <= 0);

    const parsed = new URL(res.linkHref);
    assert.equal(parsed.origin + parsed.pathname, 'https://github.com/danielsuo/impromptu/issues/new');
    assert.equal(parsed.searchParams.get('labels'), 'feedback');
    const body = parsed.searchParams.get('body') ?? '';
    for (const secret of ['alice', 'c1', 'c2', 'ghp_1234567890abcdef', 'secret_tok_99', 'sess_99', 'msg-private-0001']) {
      assert.equal(body.includes(secret), false, `leaked ${secret}`);
    }
    assert.ok(body.includes('`0.4.2-cdp1234`'));
    assert.ok(body.includes('`/?view=settings&tab=cloud`'));

    await saveShot('feedback-github-ready-1440x900-dark.png');
    await setViewport(390, 844, true);
    const mobileReadyOverflow = await cdp.evalJs<number>(`(() => {
      const form = document.querySelector('#workbench-feedback-dialog .imp-wb-fb-form');
      return form.scrollWidth - form.clientWidth;
    })()`);
    assert.ok(mobileReadyOverflow <= 0, `mobile ready overflow=${mobileReadyOverflow}`);
    await saveShot('feedback-github-ready-390x844-dark.png');

    // Clicking Done closes dialog, revokes blob URL, and does not emit a stale "Draft saved" toast.
    const afterDone = await cdp.evalJs<{ closed: boolean; revoked: boolean; draftToast: boolean }>(`(async () => {
      const dlg = document.querySelector('#workbench-feedback-dialog');
      const dlHref = dlg.querySelector('[data-action="download-screenshot"]').getAttribute('href');
      dlg.querySelector('[data-action="done-github-issue"]').click();
      for (let i = 0; i < 60; i++) {
        if (!document.querySelector('imp-dialog[data-widget="workbench.feedback"]')) break;
        await new Promise((r) => setTimeout(r, 20));
      }
      const draftToast = [...document.querySelectorAll('imp-toast')].some((t) => /draft saved/i.test(t.textContent || t.message || ''));
      const revoked = window.__revoked.includes(dlHref);
      window.__restoreMocks();
      return { closed: !document.querySelector('imp-dialog[data-widget="workbench.feedback"]'), revoked, draftToast };
    })()`);
    assert.deepEqual(afterDone, { closed: true, revoked: true, draftToast: false });
  });

  it('handles clipboard denial fallback + 1-click Copy image, fail-closed redact export, local Store submit, recovery draft, and config overrides', async () => {
    await setViewport(1440, 900, false);
    await setTheme('light');

    const res = await cdp.evalJs<{
      fallbackState: string;
      fallbackCopyVisible: boolean;
      fallbackDlVisible: boolean;
      retryState: string;
      retryText: string;
      clearedOnEdit: boolean;
      keptOnExpand: boolean;
      clearedOnRedact: boolean;
      preRedactRevoked: boolean;
      resubmitOpened: boolean;
      resubmitState: string;
      resubmitNewDlUrl: boolean;
      resubmitPngChanged: boolean;
      resubmitCopiedMatchesDl: boolean;
      resubmitExportCalls: number;
      clearedOnContextToggle: boolean;
      postRedactRevoked: boolean;
      clearedOnRemoveShot: boolean;
      withheldState: string;
      withheldTone: string;
      withheldCopyHidden: boolean;
      withheldDlHidden: boolean;
      withheldCopied: boolean;
      localTitle: string;
      localImageCount: number;
      reopenedDest: string;
      cfgDest: string;
      cfgRepoUrl: string;
    }>(`(async () => {
      const origOpen = window.open;
      const origClip = Object.getOwnPropertyDescriptor(navigator, 'clipboard');
      const origCreate = URL.createObjectURL;
      const origRevoke = URL.revokeObjectURL;
      const opens = [];
      const createdBlobs = new Map();
      const revoked = [];
      let allowCopy = false;
      let lastResolvedBlob = null;
      window.open = (u) => { opens.push(String(u)); return null; };
      URL.createObjectURL = (b) => { const u = origCreate.call(URL, b); createdBlobs.set(u, b); return u; };
      URL.revokeObjectURL = (u) => { revoked.push(String(u)); return origRevoke.call(URL, u); };
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: {
          write: async (items) => {
            if (!allowCopy) throw new DOMException('Denied', 'NotAllowedError');
            lastResolvedBlob = await items[0].getType('image/png');
          },
        },
      });
      try {
        // 1. Clipboard denied -> fallback shown -> 1-click Copy image succeeds -> edit clears banner.
        window.__h?.dispose();
        window.__h = window.__makeHarness();
        await window.__h.fb.openDialog();
        let dlg = document.querySelector('#workbench-feedback-dialog');
        for (let i = 0; i < 60; i++) {
          if (dlg.querySelector('[data-part="screenshot-card"]')?.dataset.hasShot === 'true') break;
          await new Promise((r) => setTimeout(r, 25));
        }
        const sum = dlg.querySelector('imp-input[aria-label="Summary"] input');
        sum.value = 'Clipboard fallback test';
        sum.dispatchEvent(new Event('input', { bubbles: true }));
        dlg.querySelector('[data-action="submit"]').click();
        const shotEl = dlg.querySelector('[data-part="github-screenshot-status"]');
        for (let i = 0; i < 60; i++) {
          if (shotEl.dataset.state && shotEl.dataset.state !== 'pending') break;
          await new Promise((r) => setTimeout(r, 20));
        }
        const copyBtn = dlg.querySelector('[data-action="copy-screenshot"]');
        const dl = dlg.querySelector('[data-action="download-screenshot"]');
        const fallbackState = shotEl.dataset.state;
        const fallbackCopyVisible = !copyBtn.hidden;
        const fallbackDlVisible = !dl.hidden;

        allowCopy = true;
        copyBtn.click();
        for (let i = 0; i < 40 && shotEl.dataset.state !== 'copied'; i++) {
          await new Promise((r) => setTimeout(r, 20));
        }
        const retryState = shotEl.dataset.state;
        const retryText = shotEl.textContent.trim();

        sum.value = 'Clipboard fallback edited';
        sum.dispatchEvent(new Event('input', { bubbles: true }));
        const clearedOnEdit = dlg.querySelector('[data-part="github-ready"]').hidden;

        // 2a. Post-submit redaction (without editing Summary/Details) clears ready card, revokes stale
        //     unredacted blob URL, and allows re-submitting with the flattened/redacted PNG.
        const readyEl = dlg.querySelector('[data-part="github-ready"]');
        const blobHex = async (b) => {
          const buf = await crypto.subtle.digest('SHA-256', await b.arrayBuffer());
          return [...new Uint8Array(buf)].map((x) => x.toString(16).padStart(2, '0')).join('');
        };
        lastResolvedBlob = null;
        dlg.querySelector('[data-action="submit"]').click();
        for (let i = 0; i < 60; i++) {
          if (shotEl.dataset.state && shotEl.dataset.state !== 'pending') break;
          await new Promise((r) => setTimeout(r, 20));
        }
        const preRedactDlUrl = dl.getAttribute('href') || '';
        const preRedactHash = await blobHex(createdBlobs.get(preRedactDlUrl));
        const opensBeforeRedact = opens.length;

        dlg.querySelector('[data-action="toggle-screenshot"]').click();
        let annot = null;
        for (let i = 0; i < 80; i++) {
          annot = dlg.querySelector('imp-canvas-annotator');
          if (annot && typeof annot.addShape === 'function') break;
          await new Promise((r) => setTimeout(r, 25));
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const keptOnExpand = !readyEl.hidden;

        const origExportBlob = annot.exportBlob.bind(annot);
        let resubmitExportCalls = 0;
        annot.exportBlob = async (...args) => {
          resubmitExportCalls += 1;
          return origExportBlob(...args);
        };
        annot.addShape({ kind: 'redact', x: 10, y: 10, w: 240, h: 120, color: '#000000' });
        const clearedOnRedact = readyEl.hidden && copyBtn.hidden && dl.hidden && !dl.hasAttribute('href');
        const preRedactRevoked = preRedactDlUrl.startsWith('blob:') && revoked.includes(preRedactDlUrl);

        lastResolvedBlob = null;
        dlg.querySelector('[data-action="submit"]').click();
        for (let i = 0; i < 80; i++) {
          if (shotEl.dataset.state && shotEl.dataset.state !== 'pending') break;
          await new Promise((r) => setTimeout(r, 25));
        }
        const resubmitOpened = opens.length === opensBeforeRedact + 1;
        const resubmitState = shotEl.dataset.state;
        const postRedactDlUrl = dl.getAttribute('href') || '';
        const resubmitNewDlUrl = postRedactDlUrl.startsWith('blob:') && postRedactDlUrl !== preRedactDlUrl;
        const postRedactBlob = createdBlobs.get(postRedactDlUrl);
        const postRedactHash = postRedactBlob ? await blobHex(postRedactBlob) : '';
        const copiedHash = lastResolvedBlob ? await blobHex(lastResolvedBlob) : '';
        const resubmitPngChanged = Boolean(postRedactHash) && postRedactHash !== preRedactHash;
        const resubmitCopiedMatchesDl = Boolean(copiedHash) && copiedHash === postRedactHash;

        // Toggling Include UI context also clears the ready card and revokes its blob URL.
        const ctxInput = dlg.querySelector('[data-action="toggle-context"] input');
        ctxInput.click();
        const clearedOnContextToggle = readyEl.hidden;
        const postRedactRevoked = revoked.includes(postRedactDlUrl);
        ctxInput.click();

        // 2b. Annotated screenshot whose exportBlob rejects -> fail closed (never copy/download raw PNG).
        annot.exportBlob = async () => { throw new Error('simulated flatten failure'); };
        lastResolvedBlob = null;
        dlg.querySelector('[data-action="submit"]').click();
        for (let i = 0; i < 60; i++) {
          if (shotEl.dataset.state && shotEl.dataset.state !== 'pending') break;
          await new Promise((r) => setTimeout(r, 20));
        }
        const withheldState = shotEl.dataset.state;
        const withheldTone = readyEl.dataset.tone ?? '';
        const withheldCopyHidden = copyBtn.hidden;
        const withheldDlHidden = dl.hidden;
        const withheldCopied = lastResolvedBlob !== null;

        // Removing the screenshot also clears the ready card.
        dlg.querySelector('[data-action="remove-screenshot"]').click();
        const clearedOnRemoveShot = readyEl.hidden;

        // 3. Switching to Impromptu (self-solve) posts to local Store with screenshot; failed send reopens on impromptu.
        window.__h.dispose();
        const cfg = { failNextLocal: true };
        window.__h = window.__makeHarness(cfg);
        await window.__h.fb.openDialog();
        dlg = document.querySelector('#workbench-feedback-dialog');
        for (let i = 0; i < 60; i++) {
          if (dlg.querySelector('[data-part="screenshot-card"]')?.dataset.hasShot === 'true') break;
          await new Promise((r) => setTimeout(r, 25));
        }
        dlg.querySelector('[data-destination="impromptu"]').click();
        const sum2 = dlg.querySelector('imp-input[aria-label="Summary"] input');
        sum2.value = 'Self-solve local fix';
        sum2.dispatchEvent(new Event('input', { bubbles: true }));
        const opensBefore = opens.length;
        dlg.querySelector('[data-action="submit"]').click();
        for (let i = 0; i < 80 && window.__h.localSubmits.length === 0; i++) {
          await new Promise((r) => setTimeout(r, 25));
        }
        if (opens.length !== opensBefore) throw new Error('impromptu submit must not call window.open');
        const localTitle = window.__h.localSubmits[0]?.title ?? '';
        const localImageCount = window.__h.localSubmits[0]?.images?.length ?? 0;

        // Wait for failure toast with Reopen and click it.
        let reopenBtn = null;
        for (let i = 0; i < 80; i++) {
          reopenBtn = [...document.querySelectorAll('imp-toast button, imp-toast imp-button')].find((b) => /reopen/i.test(b.textContent || ''));
          if (reopenBtn) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        reopenBtn?.click();
        let reopened = null;
        for (let i = 0; i < 60; i++) {
          reopened = document.querySelector('#workbench-feedback-dialog');
          if (reopened?.open) break;
          await new Promise((r) => setTimeout(r, 25));
        }
        const reopenedDest = reopened?.dataset.destination ?? '';

        // 4. __impDirectStoreConfig overrides default_destination + github_repo.
        window.__h.dispose();
        window.__impDirectStoreConfig = {
          stores: [{ id: 'default', url: '/stores/default' }],
          feedbackDefaultDestination: 'impromptu',
          feedbackGitHubRepo: 'acme-org/impromptu-fork',
        };
        window.__h = window.__makeHarness({ includeScreenshot: false });
        await window.__h.fb.openDialog();
        dlg = document.querySelector('#workbench-feedback-dialog');
        const cfgDest = dlg.dataset.destination;
        dlg.querySelector('[data-destination="github"]').click();
        const sum3 = dlg.querySelector('imp-input[aria-label="Summary"] input');
        sum3.value = 'Custom fork issue';
        sum3.dispatchEvent(new Event('input', { bubbles: true }));
        dlg.querySelector('[data-action="submit"]').click();
        const cfgRepoUrl = opens.at(-1) ?? '';

        return {
          fallbackState, fallbackCopyVisible, fallbackDlVisible,
          retryState, retryText, clearedOnEdit,
          keptOnExpand, clearedOnRedact, preRedactRevoked,
          resubmitOpened, resubmitState, resubmitNewDlUrl,
          resubmitPngChanged, resubmitCopiedMatchesDl, resubmitExportCalls,
          clearedOnContextToggle, postRedactRevoked, clearedOnRemoveShot,
          withheldState, withheldTone, withheldCopyHidden, withheldDlHidden, withheldCopied,
          localTitle, localImageCount, reopenedDest,
          cfgDest, cfgRepoUrl,
        };
      } finally {
        window.__h?.dispose();
        delete window.__impDirectStoreConfig;
        window.open = origOpen;
        URL.createObjectURL = origCreate;
        URL.revokeObjectURL = origRevoke;
        if (origClip) Object.defineProperty(navigator, 'clipboard', origClip);
        else delete navigator.clipboard;
      }
    })()`);

    assert.equal(res.fallbackState, 'fallback');
    assert.equal(res.fallbackCopyVisible, true);
    assert.equal(res.fallbackDlVisible, true);
    assert.equal(res.retryState, 'copied');
    assert.equal(res.retryText, 'Screenshot copied \u2014 press Cmd/Ctrl+V in the GitHub issue body');
    assert.equal(res.clearedOnEdit, true);
    assert.equal(res.keptOnExpand, true);
    assert.equal(res.clearedOnRedact, true);
    assert.equal(res.preRedactRevoked, true);
    assert.equal(res.resubmitOpened, true);
    assert.equal(res.resubmitState, 'copied');
    assert.equal(res.resubmitNewDlUrl, true);
    assert.equal(res.resubmitPngChanged, true);
    assert.equal(res.resubmitCopiedMatchesDl, true);
    assert.ok(res.resubmitExportCalls >= 1, 're-submit must flatten annotated screenshot');
    assert.equal(res.clearedOnContextToggle, true);
    assert.equal(res.postRedactRevoked, true);
    assert.equal(res.clearedOnRemoveShot, true);
    assert.equal(res.withheldState, 'withheld');
    assert.equal(res.withheldTone, 'warn');
    assert.equal(res.withheldCopyHidden, true);
    assert.equal(res.withheldDlHidden, true);
    assert.equal(res.withheldCopied, false);
    assert.equal(res.localTitle, 'Self-solve local fix');
    assert.equal(res.localImageCount, 1);
    assert.equal(res.reopenedDest, 'impromptu');
    assert.equal(res.cfgDest, 'impromptu');
    assert.ok(res.cfgRepoUrl.startsWith('https://github.com/acme-org/impromptu-fork/issues/new?'));

    const cspViolations = await cdp.evalJs<string[]>('window.__cspViolations');
    assert.deepEqual(cspViolations, [], 'zero CSP violations');
    assert.deepEqual(pageErrors, [], 'zero page errors');
    assert.deepEqual(consoleErrors, [], 'zero console errors');
    assert.deepEqual(httpErrors, [], 'zero HTTP 4xx/5xx errors');
  });
});
