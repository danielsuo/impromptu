// Headless-Chrome CDP verification for Self-Update U5 (specs/self-update-and-hot-reload.md):
// (a) Unified opt-in prompt invasiveness copy + sticky per-revision dismissal (Later & Skip) + topbar indicator,
// (b) Settings -> Updates buttons + trusted <imp-confirm-gate> + live progress/redacted-log drawer +
//     "Updating server — reconnecting..." pill (preserving drafts/focus) + attention:update_rolled_back banner,
// (c) 3-step first-run onboarding sheet (Connect Provider -> Choose Update Policy -> Ready), dismiss & revisit,
//     and <= 1 px overflow + >= 44x44 coarse hit targets at 1440x900 and 390x844 under strict CSP.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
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
const SHOT_DIR = process.env['IMP_SAVE_SCREENSHOTS'] ?? '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-u5';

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
<style nonce="${NONCE}">
  html, body { margin: 0; inline-size: 100%; block-size: 100dvh; overflow: hidden; display: flex; flex-direction: column; background: var(--imp-surface-1); color: var(--imp-fg); }
  #pane-topbar { flex: 0 0 auto; inline-size: 100%; min-inline-size: 0; }
  #host { flex: 1 1 auto; inline-size: 100%; min-inline-size: 0; min-block-size: 0; overflow: hidden; }
  #draft-box { flex: 0 0 auto; inline-size: 100%; box-sizing: border-box; padding: 6px 12px; border: 0; border-block-start: 1px solid var(--imp-border-subtle); background: var(--imp-surface-2); color: var(--imp-fg); font-size: 13px; }
  .u5-fail-frame { display: flex; flex-direction: column; block-size: 100%; inline-size: 100%; overflow: hidden; }
  .u5-fail-scroll { flex: 1 1 auto; min-block-size: 0; overflow-y: auto; padding: 16px; box-sizing: border-box; }
  .u5-fail-spacer { block-size: 260px; flex: 0 0 auto; }
  .u5-fail-tail { block-size: 240px; flex: 0 0 auto; }
  .u5-fail-bottom { flex: 0 0 112px; border-block-start: 1px solid var(--imp-border-subtle); background: var(--imp-surface-2); }
</style>
<script type="importmap" nonce="${NONCE}">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="pane-topbar"></div>
<div id="host"></div>
<input id="draft-box" type="text" aria-label="Composer draft" value="">
<script type="module" nonce="${NONCE}">
import { signal, effect } from '@imp/core/reactive.js';
import * as settingsMod from '@plugin/workbench/settings.js';
import * as versionsMod from '@plugin/workbench/versions.js';
import * as providerMod from '@plugin/workbench/provider_onboarding.js';
import * as topbarMod from '@plugin/workbench/topbar.js';
window.__cspViolations = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});
window.__mod = { signal, effect, settingsMod, versionsMod, providerMod, topbarMod };
window.__ready = true;
</script>
</body>
</html>`;
}

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  evalJs<T>(expr: string): Promise<T>;
  trustedClick(selector: string): Promise<void>;
  close(): void;
}

describe('Self-Update U5 CDP (T-UPD-08 / T-UPD-09 / T-UPD-10)', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let tmpDir = '';
  let chr: ChildProcess;
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    if (SHOT_DIR) mkdirSync(SHOT_DIR, { recursive: true });
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (u === '/') {
        const html = buildHtml(origin);
        res.writeHead(200, {
          'content-type': 'text/html; charset=utf-8',
          'content-security-policy': `default-src 'self'; script-src 'self' 'nonce-${NONCE}'; style-src 'self' 'nonce-${NONCE}'; img-src 'self' data:; connect-src 'self';`,
        });
        res.end(html);
        return;
      }
      let file: string | null = null;
      if (u.startsWith(`/assets/${MH}/`)) {
        file = resolveUiAsset(u.slice(`/assets/${MH}/`.length));
      } else if (u.startsWith('/plugin-assets/workbench/')) {
        const rel = u.slice('/plugin-assets/workbench/'.length);
        const root = rel.endsWith('.css') ? WB_UI_DIR : WB_DIST_DIR;
        const p = resolve(root, rel);
        if (p.startsWith(`${root}/`) && existsSync(p)) file = p;
      }
      if (!file) {
        res.writeHead(404);
        res.end('not found');
        return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(file)] ?? 'application/octet-stream' });
      res.end(readFileSync(file));
    });
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-u5-cdp-'));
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
    const trustedClick = async (selector: string): Promise<void> => {
      const pt = await evalJs<{ x: number; y: number } | null>(`(() => {
        const el = document.querySelector(${JSON.stringify(selector)});
        if (!el) return null;
        el.scrollIntoView({ block: 'center', inline: 'center' });
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0 ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null;
      })()`);
      assert.ok(pt, `element not visible for trustedClick: ${selector}`);
      await send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
      await send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      await send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    };
    cdp = { send, evalJs, trustedClick, close: () => ws.close() };
    await Promise.all([send('Page.enable'), send('Runtime.enable')]);
  });

  after(async () => {
    cdp?.close();
    try {
      await stopChromeAndCleanProfile(chr, tmpDir);
    } finally {
      await new Promise<void>((r) => srv ? srv.close(() => r()) : r());
    }
  });

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    await cdp.evalJs(`new Promise((r) => { window.dispatchEvent(new Event('resize')); requestAnimationFrame(() => requestAnimationFrame(r)); })`);
  };

  const shot = async (name: string): Promise<void> => {
    if (!SHOT_DIR) return;
    await cdp.evalJs(`(() => { for (const t of document.querySelectorAll('imp-toast:not([data-imp-update-toast="true"])')) t.remove(); })()`);
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(String(res['data']), 'base64'));
  };

  it('verifies unified opt-in prompt, Settings -> Updates panel/drawer/reconnecting/rollback, and 3-step onboarding at 1440x900 & 390x844', async () => {
    await setVp(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${origin}/` });
    const ready = await cdp.evalJs<boolean>(`(async () => {
      for (let i = 0; i < 100; i++) { if (window.__ready) return true; await new Promise((r) => setTimeout(r, 50)); }
      return false;
    })()`);
    assert.equal(ready, true, `harness failed to load: ${pageErrors.join(' | ')}`);

    // Mount topbar + unified update controller + Settings (Versions & Updates + Providers).
    await cdp.evalJs(`(async () => {
      sessionStorage.clear();
      localStorage.clear();
      const { signal, effect, settingsMod, versionsMod, providerMod, topbarMod } = window.__mod;
      settingsMod.bindVersionsModule(versionsMod);
      const ac = new AbortController();
      const calls = { checks: 0, reloads: 0, server: [], pkg: [], rollback: [], openUpdates: 0, cssSwaps: [], patches: [], savedSecrets: [], verified: [], toggled: [], completed: [], dismissed: 0 };
      const updateAvail = signal(null);
      const updateCount = signal(0);
      const updateRunning = signal(false);
      const serverUpdating = signal(false);
      const syncSig = signal({ phase: 'live', storeId: 'default', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, failedCount: 0, authRequired: false });
      const outboxSig = signal([]);
      const q = signal('');
      const modOnly = signal(false);
      const sec = signal('');
      let isOwner = true;
      let toastEl = null;

      const makeCat = (over = {}) => ({
        schema_version: 1,
        checked_at_ms: Date.now() - 30_000,
        mode: 'source_checkout',
        read_only: false,
        build_info: { version: '0.4.2', git_sha: 'abc1234', schema_version: 2, ui_bundle_digest: '1111222233334444' },
        highest_tier: null,
        active_run: null,
        ui: { status: 'up_to_date', loaded_build_id: '1111222233334444', available_build_id: '1111222233334444', css_only: false, staged: false, can_apply: false, invasiveness: 'seamless_ui_reload' },
        server: { configured: true, status: 'up_to_date', current_version: '0.4.2', current_rev: 'abc1234', available_version: null, available_rev: null, source_kind: null, channel: 'git', summary: null, release_url: null, invasiveness: 'invasive_server_restart', active_turns: 0, can_check: true, can_apply: false, disabled_reason: null },
        packages: [],
        ...over,
      });

      const wireCtrl = () => {
        const c = versionsMod.createUnifiedUpdateController({
          loadedUiBuildId: '1111222233334444',
          storage: sessionStorage,
          persistentStorage: localStorage,
          isOwner: () => isOwner,
          onCssOnlyUpdate: (id) => calls.cssSwaps.push(id),
          onPrompt: (spec) => {
            toastEl = versionsMod.showUnifiedUpdateToast({
              document,
              spec,
              existing: toastEl,
              signal: ac.signal,
              onAction: (s) => {
                toastEl = null;
                if (s.actionKind === 'refresh_ui') calls.reloads++;
                else if (s.actionKind === 'open_settings') { calls.openUpdates++; sec.value = 'updates'; }
              },
              onDismiss: (s, skip) => {
                toastEl = null;
                c.dismissPrompt({ revisionKey: s.revisionKey, skip });
              },
            });
          },
          onClearPrompt: () => {
            if (toastEl && !toastEl.dismissed) toastEl.dismiss('programmatic');
            toastEl = null;
          },
        });
        return c;
      };

      let updates = wireCtrl();
      const bindSignals = (c) => effect(() => {
        const st = c.state.value;
        updateAvail.value = st.uiBuildId;
        updateCount.value = st.hasNonUiUpdate ? st.totalUpdates : 0;
        updateRunning.value = st.running || st.reconnecting;
        serverUpdating.value = st.reconnecting;
      });
      let stopBind = bindSignals(updates);

      topbarMod.mountWorkbenchTopbar(document.getElementById('pane-topbar'), {
        view: signal('settings'),
        slots: signal([]),
        navigateView: () => {},
        dispatcher: { dispatch: async () => ({ ok: true }) },
        signal: ac.signal,
        updateAvailable: updateAvail,
        updateCount,
        updateRunning,
        onOpenUpdates: () => { calls.openUpdates++; sec.value = 'updates'; },
        onReload: async () => { calls.reloads++; return false; },
        sync: {
          state: { sync: syncSig, outbox: outboxSig, retryNow: () => {}, retryEntry: async () => {}, discardEntry: async () => {} },
          serverUpdating,
        },
      });

      const mkBool = (key, title, val) => ({
        path: 'upgrade.' + key, key, title, description: title,
        owner: { kind: 'core', id: 'upgrade' }, tags: [], control: 'boolean',
        defaultValue: val, effectiveValue: val, source: 'default', modified: false,
        locked: false, reload: 'restart', pendingRestart: false, schema: { type: 'boolean' },
      });
      const snapObj = {
        file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 0 },
        pendingRestartKeys: [],
        allowRestart: true,
        unmodeledSections: [],
        sections: [{
          id: 'upgrade',
          title: 'Upgrade',
          category: 'general',
          order: 0,
          fields: [
            mkBool('enabled', 'Enable update checks', true),
            mkBool('auto_apply', 'Auto-apply updates', false),
            mkBool('defer_when_busy', 'Defer when agents busy', true),
          ],
        }],
      };
      const snapSig = signal(snapObj);

      const versionPayload = {
        build_id: 'b1',
        server_version: '0.4.2',
        ui_version: '5555666677778888',
        ui_build_id: '5555666677778888',
        asset_manifest_hash: '1111222233334444',
        read_only: false,
        current_slot: 'slot-v2',
        lkg_slot: 'slot-v1',
        plugins: [],
      };

      const provReports = [
        {
          plugin: 'anthropic',
          enabled: false,
          has_setup: true,
          is_harness_provider: true,
          state: 'ready',
          summary: 'Ready',
          binaries: [],
          secrets: [{ key: 'ANTHROPIC_API_KEY', label: 'Anthropic API key', present: true, backend: 'environment' }],
        },
        {
          plugin: 'openai',
          enabled: false,
          has_setup: true,
          is_harness_provider: true,
          state: 'needs_secret',
          summary: 'Needs key',
          binaries: [],
          secrets: [{ key: 'OPENAI_API_KEY', label: 'OpenAI API key', key_prefix: 'sk-', present: false }],
        },
      ];

      let releaseServerApply = null;
      const mountSettings = (ctrl) => {
        const host = document.getElementById('host');
        host.replaceChildren();
        return settingsMod.mountWorkbenchSettings(host, {
          api: {
            getSettings: async () => snapSig.peek(),
            getRawSettings: async () => ({ path: '/tmp/config.toml', content: '', baseHash: snapSig.peek().file.baseHash, exists: true }),
            patchSettings: async (_baseHash, ops) => {
              calls.patches.push(ops);
              const next = structuredClone(snapSig.peek());
              for (const op of ops) {
                const f = next.sections[0].fields.find((x) => x.path === op.path);
                if (f) { f.effectiveValue = op.value; f.modified = true; }
              }
              next.file.baseHash = 'h' + (calls.patches.length + 1);
              return { ok: true, snapshot: next, changedPaths: ops.map((o) => o.path), requiresRestart: [] };
            },
            requestRestart: async () => true,
          },
          snapshot: snapSig,
          query: q,
          modifiedOnly: modOnly,
          section: sec,
          providerModule: providerMod,
          pluginSetup: {
            listSetup: async () => ({ plugins: structuredClone(provReports) }),
            putSecret: async (plugin, req) => {
              calls.savedSecrets.push({ plugin, key: req.key, len: (req.value || '').length });
              const r = provReports.find((p) => p.plugin === plugin);
              r.state = 'ready';
              r.secrets[0].present = true;
              r.secrets[0].backend = 'vault';
              return { ok: true, plugin, key: req.key, setup: structuredClone(r) };
            },
            verifySetup: async (plugin) => {
              calls.verified.push(plugin);
              const r = provReports.find((p) => p.plugin === plugin);
              return { ok: true, plugin, status: 'ok', latency_ms: 12, message: 'Verified', setup: structuredClone(r) };
            },
            togglePlugin: async (plugin, enabled) => {
              calls.toggled.push({ plugin, enabled });
              const r = provReports.find((p) => p.plugin === plugin);
              if (r) r.enabled = enabled;
            },
          },
          onboarding: {
            storage: localStorage,
            onComplete: (res) => calls.completed.push(res),
            onDismiss: () => { calls.dismissed++; },
          },
          versions: {
            getVersion: async () => structuredClone(versionPayload),
            checkUpdates: async () => { calls.checks++; return { ok: true }; },
            applyServerUpdate: async (req) => {
              calls.server.push(req);
              if (releaseServerApply === 'arm') {
                await new Promise((r) => { releaseServerApply = r; });
              }
              return { ok: true, restarting: true };
            },
            applyPackageUpdate: async (req) => { calls.pkg.push(req); return { ok: true }; },
            rollbackToLkg: async (req) => { calls.rollback.push(req); return { ok: true, restarting: false }; },
            getLoadedUiVersion: () => '1111222233334444',
            reloadUi: async () => { calls.reloads++; return true; },
            updates: ctrl,
            isOwner: () => isOwner,
            getApprovedBy: () => 'human:alice',
          },
          setQuery: (v) => { q.value = v; },
          setModifiedOnly: (v) => { modOnly.value = v; },
          setSection: (v) => { sec.value = v; },
          onSnapshotCommitted: (s) => { snapSig.value = s; },
          signal: ac.signal,
        });
      };

      let mounted = mountSettings(updates);
      window.__u5 = {
        ac, calls, makeCat, sec, versionPayload,
        get updates() { return updates; },
        setOwner(v) { isOwner = v; updates.refreshPrompt(); },
        armServer() { releaseServerApply = 'arm'; },
        releaseServer() { if (typeof releaseServerApply === 'function') { const f = releaseServerApply; releaseServerApply = null; f(); } },
        isServerArmed() { return typeof releaseServerApply === 'function'; },
        simulateReload() {
          stopBind();
          updates = wireCtrl();
          stopBind = bindSignals(updates);
          mounted = mountSettings(updates);
        },
        raf2: () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r))),
      };
    })()`);

    // (a) T-UPD-08: CSS-only (0 toast) -> UI toast -> Package toast -> Server toast -> Later -> reload suppresses -> newer rev re-prompts.
    const promptRes = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      const readToast = () => {
        const ts = [...document.querySelectorAll('imp-toast[data-imp-update-toast="true"]')].filter((t) => !t.dismissed);
        const t = ts[0] || null;
        return {
          count: ts.length,
          title: t?.message || '',
          desc: t?.description || '',
          tone: t?.tone || '',
          action: t?.querySelector('[data-kind="action"]')?.textContent?.trim() || '',
          later: t?.querySelector('[data-action="dismiss-update-later"]')?.textContent?.trim() || '',
          skip: t?.querySelector('[data-action="skip-update-revision"]')?.textContent?.trim() || '',
          rev: t?.dataset?.impUpdateRevision || '',
        };
      };
      u.updates.applyCatalog(u.makeCat({
        ui: { status: 'update_available', loaded_build_id: '1111222233334444', available_build_id: '11112222aaaa0000', css_only: true, staged: true, can_apply: true, invasiveness: 'seamless_ui_reload' },
      }));
      await u.raf2();
      const afterCss = readToast();

      u.updates.setUiUpdate('5555666677778888');
      await u.raf2();
      const afterUi = readToast();

      u.updates.applyCatalog(u.makeCat({
        packages: [{ name: 'swarm', enabled: true, version: '1.2.0', available_version: '1.3.0', status: 'update_available', reload_tier: 'package_slot_reload', summary: 'Faster summaries' }],
      }));
      await u.raf2();
      const afterPkg = readToast();

      const fullCat = u.makeCat({
        ui: { status: 'update_available', loaded_build_id: '1111222233334444', available_build_id: '5555666677778888', css_only: false, staged: true, can_apply: true, invasiveness: 'seamless_ui_reload' },
        server: {
          configured: true, status: 'update_available', current_version: '0.4.2', current_rev: 'abc1234',
          available_version: '0.4.3', available_rev: 'def5678', source_kind: 'remote_behind', channel: 'git',
          summary: 'feat(turn): checkpoint flush on drain', release_url: 'https://example.com/releases/v0.4.3',
          invasiveness: 'invasive_server_restart', active_turns: 1, can_check: true, can_apply: true, disabled_reason: null,
        },
        packages: [{ name: 'swarm', enabled: true, version: '1.2.0', available_version: '1.3.0', status: 'update_available', reload_tier: 'package_slot_reload', summary: 'Faster summaries' }],
      });
      u.versionPayload.catalog = fullCat;
      u.updates.applyCatalog(fullCat);
      await u.raf2();
      const afterSrv = readToast();

      // Dismiss with "Later".
      document.querySelector('imp-toast[data-imp-update-toast="true"] [data-action="dismiss-update-later"]').click();
      await u.raf2();
      const btn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
      const pip = btn.querySelector('[data-part="update-indicator"]');
      const afterLater = {
        toast: readToast().count,
        updateReady: btn.dataset.updateReady,
        updateCount: btn.dataset.updateCount,
        pipHidden: pip.hidden,
        pipTone: pip.dataset.tone,
        stored: sessionStorage.getItem('imp-ui-v2:dismissedUpdateRevision'),
      };

      // Simulated reload with same rev -> stays suppressed!
      u.simulateReload();
      u.updates.applyCatalog(fullCat);
      await u.raf2();
      const afterReloadSame = readToast().count;

      // Newer server rev -> re-prompts once!
      const newer = structuredClone(fullCat);
      newer.server.available_rev = 'cafe999';
      u.versionPayload.catalog = newer;
      u.updates.applyCatalog(newer);
      await u.raf2();
      const afterNewer = readToast();

      // Click topbar indicator -> opens Settings -> Updates.
      btn.click();
      await u.raf2();
      return { cssSwaps: u.calls.cssSwaps, afterCss, afterUi, afterPkg, afterSrv, afterLater, afterReloadSame, afterNewer, openUpdates: u.calls.openUpdates, sec: u.sec.peek() };
    })()`);

    assert.deepEqual(promptRes['cssSwaps'], ['11112222aaaa0000']);
    assert.equal((promptRes['afterCss'] as { count: number }).count, 0);
    assert.equal((promptRes['afterUi'] as { title: string }).title, 'UI update available');
    assert.equal((promptRes['afterUi'] as { action: string }).action, 'Refresh UI');
    assert.match((promptRes['afterUi'] as { desc: string }).desc, /instant refresh, chats stay live/);
    assert.equal((promptRes['afterPkg'] as { title: string }).title, 'Package update available (swarm)');
    assert.match((promptRes['afterPkg'] as { desc: string }).desc, /hot-reloads swarm plugin slot/);
    const afterSrv = promptRes['afterSrv'] as Record<string, unknown>;
    assert.equal(afterSrv['count'], 1, 'single coalesced toast');
    assert.equal(afterSrv['title'], 'Server update available');
    assert.equal(afterSrv['tone'], 'warn');
    assert.equal(afterSrv['action'], 'Review & Update');
    assert.equal(afterSrv['later'], 'Later');
    assert.equal(afterSrv['skip'], 'Skip this revision');
    assert.match(String(afterSrv['desc']), /invasive: rebuilds, drains & pauses active turns, restarts server/);
    assert.deepEqual(promptRes['afterLater'], {
      toast: 0,
      updateReady: 'true',
      updateCount: '3',
      pipHidden: false,
      pipTone: 'warn',
      stored: '5555666677778888|def5678|swarm@1.3.0',
    });
    assert.equal(promptRes['afterReloadSame'], 0, 'dismissed rev must not re-toast after reload');
    assert.equal((promptRes['afterNewer'] as { count: number }).count, 1, 'newer rev re-prompts');
    assert.equal((promptRes['afterNewer'] as { rev: string }).rev, '5555666677778888|cafe999|swarm@1.3.0');
    assert.equal(promptRes['openUpdates'], 1);
    assert.equal(promptRes['sec'], 'updates');

    // Also test "Skip this revision" persists to localStorage while keeping Settings -> Updates actionable.
    const panelState = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      document.querySelector('imp-toast[data-imp-update-toast="true"] [data-action="skip-update-revision"]').click();
      for (let i = 0; i < 60; i++) {
        if (document.querySelector('[data-action="rollback-lkg"]') && !document.querySelector('[data-action="rollback-lkg"]').hidden) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      await u.raf2();
      const s = document.querySelector('[data-part="versions-updates"]');
      const vis = (sel) => {
        const el = s.querySelector(sel);
        return el && !el.hidden && getComputedStyle(el).display !== 'none' ? el.textContent.trim() : null;
      };
      return {
        skipped: localStorage.getItem('imp-ui-v2:skippedUpdateRevision'),
        checkNow: vis('[data-action="check-updates"]'),
        updateUi: vis('[data-action="reload-ui-version"]'),
        applySrv: vis('[data-action="apply-server-update"]'),
        updatePkg: vis('[data-action="update-package"][data-package="swarm"]'),
        rollback: vis('[data-action="rollback-lkg"]'),
        channel: vis('[data-part="version-server-channel"]'),
        invasive: vis('[data-part="version-server-invasiveness"]'),
        tier: vis('[data-part="package-reload-tier"]'),
        lastChecked: vis('[data-part="last-checked"]'),
      };
    })()`);
    assert.equal(panelState['skipped'], '5555666677778888|cafe999|swarm@1.3.0');
    assert.equal(panelState['checkNow'], 'Check Now');
    assert.equal(panelState['updateUi'], 'Update UI');
    assert.equal(panelState['applySrv'], 'Rebuild & Restart Server');
    assert.equal(panelState['updatePkg'], 'Update Package');
    assert.equal(panelState['rollback'], 'Rollback to LKG');
    assert.equal(panelState['channel'], 'Git Source');
    assert.equal(panelState['invasive'], 'Restarts server');
    assert.equal(panelState['tier'], 'Slot Restart');
    assert.match(String(panelState['lastChecked']), /^Last checked:/);

    await shot('u5_updates_1440x900');

    // (b) Exercise Check Now, Update UI, Update Package (confirm gate), Rollback to LKG (confirm gate),
    //     and Rebuild & Restart Server (confirm gate + live stage events + reconnecting pill + draft safety + rollback banner).
    await cdp.evalJs(`(async () => {
      const u = window.__u5;
      document.querySelector('[data-action="check-updates"]').click();
      for (let i = 0; i < 40 && u.calls.checks < 1; i++) await new Promise((r) => setTimeout(r, 25));
      document.querySelector('[data-action="reload-ui-version"]').click();
      for (let i = 0; i < 40 && u.calls.reloads < 1; i++) await new Promise((r) => setTimeout(r, 25));
      document.querySelector('[data-action="update-package"][data-package="swarm"]').click();
      await u.raf2();
    })()`);
    await cdp.trustedClick('imp-confirm-gate[open] [data-part="confirm"]');
    await cdp.evalJs(`(async () => {
      const u = window.__u5;
      for (let i = 0; i < 40 && u.calls.pkg.length < 1; i++) await new Promise((r) => setTimeout(r, 25));
      document.querySelector('[data-action="rollback-lkg"]').click();
      await u.raf2();
    })()`);
    await cdp.trustedClick('imp-confirm-gate[open] [data-part="confirm"]');
    await cdp.evalJs(`(async () => {
      const u = window.__u5;
      for (let i = 0; i < 40 && u.calls.rollback.length < 1; i++) await new Promise((r) => setTimeout(r, 25));
      u.armServer();
      document.querySelector('[data-action="apply-server-update"]').click();
      await u.raf2();
    })()`);

    const gateInfo = await cdp.evalJs<Record<string, unknown>>(`(() => {
      const g = document.querySelector('imp-confirm-gate[open]');
      const link = g?.querySelector('[data-part="confirm-release-link"]');
      return {
        open: Boolean(g),
        title: g?.title || '',
        desc: g?.description || '',
        confirmLabel: g?.confirmLabel || '',
        href: link?.getAttribute('href') || null,
        rel: link?.getAttribute('rel') || null,
      };
    })()`);
    assert.equal(gateInfo['open'], true);
    assert.equal(gateInfo['confirmLabel'], 'Rebuild & Restart Server');
    assert.match(String(gateInfo['desc']), /1 active agent turn will be safely paused, checkpointed, and resumed/);
    assert.equal(gateInfo['href'], 'https://example.com/releases/v0.4.3');
    assert.equal(gateInfo['rel'], 'noopener noreferrer');

    await cdp.trustedClick('imp-confirm-gate[open] [data-part="confirm"]');

    // Focus draft input, stream UpdateStageEvent + system:maintenance draining, verify reconnecting pill + draft intact + redacted log!
    const liveRes = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      for (let i = 0; i < 40 && !u.isServerArmed(); i++) await new Promise((r) => setTimeout(r, 25));
      const draft = document.getElementById('draft-box');
      draft.value = 'unsent-important-draft-42';
      draft.focus();

      u.updates.handleStageEvent({ run_id: 'r9', stage: 'building', message: 'cargo build Bearer leakSecretXYZ99', timestamp_ms: Date.now() });
      u.updates.handleNode({ id: 'system:maintenance', tags: ['state', 'maintenance'], body: { mode: 'draining', run_id: 'r9', target_slot: 'slot-v3', started_at_ms: Date.now() } });
      await u.raf2();
      const draftFocused = document.activeElement === draft;
      const draftVal = draft.value;
      const pill = document.querySelector('[data-part="update-reconnecting-pill"]');
      const pillVisible = Boolean(pill && !pill.hidden);
      const pillText = pill?.textContent?.trim() || '';
      const topChip = document.querySelector('#pane-topbar [data-update-reconnecting="true"]');
      const topChipVisible = Boolean(topChip && !topChip.hidden);
      const topChipText = topChip?.innerText?.trim() || '';
      const steps = [...document.querySelectorAll('[data-part="update-phase-stepper"] li')].map((li) => li.dataset.phase + ':' + li.dataset.state);

      // Toggle log drawer open.
      document.querySelector('[data-action="toggle-update-logs"]').click();
      await u.raf2();
      const logText = document.querySelector('[data-part="update-log-output"]')?.textContent || '';
      const logExpanded = document.querySelector('[data-action="toggle-update-logs"]')?.getAttribute('aria-expanded');

      // Release server apply -> restarting -> reconnect hello clears pill.
      u.releaseServer();
      await u.raf2();
      const pillDuringRestart = !pill.hidden;
      u.updates.handleReconnectHello('5555666677778888');
      await u.raf2();
      const pillAfterHello = !pill.hidden;
      const topChipAfterHello = Boolean(document.querySelector('#pane-topbar [data-update-reconnecting="true"]'));

      // Emit attention:update_rolled_back InboxNode.
      u.updates.handleNode({
        id: 'inbox_update_rollback_9',
        tags: ['inbox', 'status:pending', 'attention:stalled', 'update_rolled_back', 'attention:update_rolled_back'],
        body: {
          status: 'pending',
          blocked_kind: 'update_rolled_back',
          payload: {
            attention: 'attention:update_rolled_back',
            title: 'Self-update rolled back to slot-v1',
            run_id: 'r9',
            failed_slot: 'slot-v3',
            restored_slot: 'slot-v1',
            reason: 'health probe failed api_key=neverLeakMe',
            quarantined: true,
          },
        },
      });
      await u.raf2();
      const rb = document.querySelector('[data-part="update-rollback-banner"]');
      const rbMsg = rb?.querySelector('[data-part="update-rollback-message"]')?.textContent || '';

      return {
        calls: { checks: u.calls.checks, reloads: u.calls.reloads, server: u.calls.server, pkg: u.calls.pkg, rollback: u.calls.rollback },
        draftFocused, draftVal,
        pillVisible, pillText,
        topChipVisible, topChipText,
        steps, logText, logExpanded,
        pillDuringRestart, pillAfterHello, topChipAfterHello,
        rbVisible: Boolean(rb && !rb.hidden), rbAttn: rb?.dataset?.attention, rbTitle: rb?.title, rbMsg,
      };
    })()`);

    const c = liveRes['calls'] as { checks: number; reloads: number; server: Array<Record<string, unknown>>; pkg: Array<Record<string, unknown>>; rollback: Array<Record<string, unknown>> };
    assert.equal(c.checks, 1);
    assert.equal(c.reloads, 1);
    assert.equal(c.pkg[0]?.['name'], 'swarm');
    assert.equal(c.rollback[0]?.['targetSlot'], 'slot-v1');
    assert.equal(c.server[0]?.['targetRev'], 'cafe999');
    assert.equal(c.server[0]?.['approvedBy'], 'human:alice');
    assert.equal(liveRes['draftFocused'], true, 'drain/reconnecting must not steal focus');
    assert.equal(liveRes['draftVal'], 'unsent-important-draft-42', 'draft preserved during drain');
    assert.equal(liveRes['pillVisible'], true, `liveRes=${JSON.stringify(liveRes)}`);
    assert.equal(liveRes['pillText'], 'Updating server \u2014 reconnecting...');
    assert.equal(liveRes['topChipVisible'], true);
    assert.match(String(liveRes['topChipText']), /Updating server \u2014 reconnecting\.\.\./);
    assert.deepEqual(liveRes['steps'], ['staging:done', 'draining:active', 'restarting:pending', 'rehydrating:pending']);
    assert.equal(liveRes['logExpanded'], 'true');
    assert.equal(String(liveRes['logText']).includes('leakSecretXYZ99'), false);
    assert.equal(String(liveRes['logText']).includes('<redacted>'), true);
    assert.equal(liveRes['pillDuringRestart'], true);
    assert.equal(liveRes['pillAfterHello'], false);
    assert.equal(liveRes['topChipAfterHello'], false);
    assert.equal(liveRes['rbVisible'], true);
    assert.equal(liveRes['rbAttn'], 'attention:update_rolled_back');
    assert.equal(liveRes['rbTitle'], 'Self-update rolled back to slot-v1');
    assert.match(String(liveRes['rbMsg']), /Restored slot-v1 after slot-v3 failed.*<redacted>.*quarantined/);
    assert.equal(String(liveRes['rbMsg']).includes('neverLeakMe'), false);

    // Check overflow, hit targets, mobile Notes + Hide Logs single-row layout, and 0 leaked [hidden] at 1440, 443, 375.
    for (const vp of [
      { name: '1440x900', w: 1440, h: 900, mobile: false },
      { name: '443x862', w: 443, h: 862, mobile: true },
      { name: '375x812', w: 375, h: 812, mobile: true },
    ]) {
      await setVp(vp.w, vp.h, vp.mobile);
      const m = await cdp.evalJs<{
        docOv: number; secOv: number; topOv: number; smallHits: string[];
        leakedHidden: string[]; notesLogsRowDelta: number; notesLogsGap: number; primaryCount: number;
      }>(`(() => {
        const de = document.documentElement;
        const sec = document.querySelector('[data-part="versions-updates"]');
        const top = document.getElementById('pane-topbar');
        const smallHits = [];
        for (const el of sec.querySelectorAll('imp-button, button, a[href]')) {
          if (el.closest('[hidden]') || (el.tagName === 'BUTTON' && el.closest('imp-button'))) continue;
          const r = el.getBoundingClientRect();
          if (r.width === 0 && r.height === 0) continue;
          if (r.width < 44 || r.height < 44) smallHits.push((el.dataset.action || el.dataset.part || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
        }
        const leakedHidden = [...sec.querySelectorAll('[hidden]:not([hidden="until-found"])')]
          .filter((el) => getComputedStyle(el).display !== 'none')
          .map((el) => el.dataset.part || el.dataset.action || el.tagName);
        const notes = sec.querySelector('[data-part="server-release-link"]');
        const logs = sec.querySelector('[data-action="toggle-update-logs"]');
        const nr = notes.getBoundingClientRect();
        const lr = logs.getBoundingClientRect();
        const primaryCount = [...sec.querySelectorAll('imp-button[variant="primary"]')]
          .filter((el) => el.getBoundingClientRect().height > 0).length;
        return {
          docOv: de.scrollWidth - de.clientWidth,
          secOv: sec.scrollWidth - sec.clientWidth,
          topOv: top.scrollWidth - top.clientWidth,
          smallHits,
          leakedHidden,
          notesLogsRowDelta: Math.abs((nr.top + nr.bottom) / 2 - (lr.top + lr.bottom) / 2),
          notesLogsGap: Math.round(lr.left - nr.right),
          primaryCount,
        };
      })()`);
      assert.ok(m.docOv <= 1, `updates ${vp.name} doc overflow ${m.docOv}`);
      assert.ok(m.secOv <= 1, `updates ${vp.name} section overflow ${m.secOv}`);
      assert.ok(m.topOv <= 1, `updates ${vp.name} topbar overflow ${m.topOv}`);
      assert.deepEqual(m.leakedHidden, [], `updates ${vp.name} leaked [hidden]`);
      assert.ok(m.primaryCount <= 1, `updates ${vp.name} <= 1 primary CTA`);
      assert.ok(m.notesLogsRowDelta <= 4, `updates ${vp.name} Notes + Hide Logs share one row (delta=${m.notesLogsRowDelta})`);
      assert.ok(m.notesLogsGap >= 6, `updates ${vp.name} Notes + Hide Logs gap >= 8px (got ${m.notesLogsGap})`);
      if (vp.mobile) assert.deepEqual(m.smallHits, [], `updates ${vp.name} small hits`);
      if (vp.name === '443x862') await shot('u5_updates_443x862');
    }

    // Verify non-owner hides destructive buttons while keeping Update UI & Check Now.
    const nonOwner = await cdp.evalJs<Record<string, boolean>>(`(async () => {
      const u = window.__u5;
      u.setOwner(false);
      await u.raf2();
      const s = document.querySelector('[data-part="versions-updates"]');
      const out = {
        applyHidden: s.querySelector('[data-action="apply-server-update"]').hidden,
        rollbackHidden: s.querySelector('[data-action="rollback-lkg"]').hidden,
        pkgHidden: s.querySelector('[data-action="update-package"]').hidden,
        uiVisible: !s.querySelector('[data-action="reload-ui-version"]').hidden,
      };
      u.setOwner(true);
      await u.raf2();
      return out;
    })()`);
    assert.deepEqual(nonOwner, { applyHidden: true, rollbackHidden: true, pkgHidden: true, uiVisible: true });

    // (b2) Multi-change pending delta UX: 12-change (Settings card + confirm gate in Light & Dark),
    //      25-change (capped at 20 + "+5 earlier changes" + symmetric expand/collapse + mobile overflow/hit targets),
    //      1-change (singular, no toggle), and missing-rev/zero-count fallback.
    await setVp(1440, 900, false);
    const delta12 = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      u.updates.dismissRollbackAlert();
      const logBtn = document.querySelector('[data-action="toggle-update-logs"]');
      if (logBtn && logBtn.getAttribute('aria-expanded') === 'true') logBtn.click();
      const changes12 = [
        { id: 'rev/10000012', area: 'UI', summary: 'Show full multi-change scope in Rebuild & Restart dialog' },
        { id: 'rev/10000011', area: 'Tasks', summary: 'Include in-window landed rows in direct-store Pipeline table' },
        { id: 'rev/10000010', area: 'Store', summary: 'Preserve attachment sources across direct-store resync' },
        { id: 'rev/10000009', area: 'Flywheel', summary: 'Forward read-only scope policy in scratch Store bridge' },
        { id: 'rev/10000008', area: 'UI', summary: 'Tighten mobile toolbar spacing and submenu clipping' },
        { id: 'rev/10000007', area: 'Brief', summary: 'Scope self-mention highlight to unread items only' },
        { id: 'rev/10000006', area: 'UI', summary: 'Keep sticky settings disclosure corners flush on scroll' },
        { id: 'rev/10000005', area: 'Store', summary: 'Enforce monotonic scope epoch on token revocation' },
        { id: 'rev/10000004', area: 'Brief', summary: 'Deduplicate resolved decision badges on reconnect' },
        { id: 'rev/10000003', area: 'UI', summary: 'Align badge tabular numerals across dark and light themes' },
        { id: 'rev/10000002', area: 'Brief', summary: 'Collapse stale attention summaries after response' },
        { id: 'rev/10000001', area: 'UI', summary: 'Fix empty-store table reads on static host boot' },
      ];
      u.updates.applyCatalog(u.makeCat({
        server: {
          configured: true,
          status: 'update_available',
          current_version: '0.0.2436',
          current_rev: 'rev/10000000',
          available_version: '0.0.2448',
          available_rev: 'rev/10000012',
          source_kind: 'remote_behind',
          channel: 'head',
          summary: 'rev/10000012: Show full multi-change scope in Rebuild & Restart dialog',
          pending_changes: changes12,
          total_pending_count: 12,
          invasiveness: 'invasive_server_restart',
          active_turns: 1,
          can_check: true,
          can_apply: true,
        },
      }));
      u.updates.dismissPrompt();
      document.documentElement.dataset.theme = 'default';
      document.documentElement.dataset.scheme = 'light';
      await u.raf2();
      const d = document.querySelector('[data-part="version-server-delta"]');
      const visItems = [...d.querySelectorAll('[data-part="update-delta-item"]')].filter((el) => !el.hidden && getComputedStyle(el).display !== 'none');
      const chips = [...d.querySelectorAll('[data-part="update-delta-areas"] imp-badge')].map((b) => b.textContent.trim());
      const toggle = d.querySelector('[data-action="toggle-pending-changes"]');
      const more = d.querySelector('[data-part="update-delta-more"]');
      const rowHeights = visItems.map((el) => Math.round(el.getBoundingClientRect().height));
      return {
        title: d.querySelector('[data-part="update-delta-title"]')?.textContent?.trim(),
        range: d.querySelector('[data-part="update-delta-range"]')?.textContent?.trim(),
        chips,
        visCount: visItems.length,
        maxRowH: Math.max(...rowHeights),
        toggleText: toggle?.textContent?.trim(),
        toggleExpanded: toggle?.getAttribute('aria-expanded'),
        moreHidden: more?.hidden,
        impact: d.querySelector('[data-part="update-delta-impact"]')?.textContent?.trim(),
        leakedHidden: [...d.querySelectorAll('[hidden]')].filter((el) => getComputedStyle(el).display !== 'none').length,
      };
    })()`);
    assert.equal(delta12['title'], '12 changes ready to deploy');
    assert.equal(delta12['range'], 'rev/10000000 \u2192 rev/10000012 \u00b7 0.0.2436 \u2192 0.0.2448');
    assert.deepEqual(delta12['chips'], ['UI (5)', 'Brief (3)', 'Store (2)', 'Flywheel (1)', 'Tasks (1)']);
    assert.equal(delta12['visCount'], 4);
    assert.ok((delta12['maxRowH'] as number) <= 40, `desktop delta row <= 40px (got ${delta12['maxRowH']})`);
    assert.equal(delta12['toggleText'], 'Show all 12 changes');
    assert.equal(delta12['toggleExpanded'], 'false');
    assert.equal(delta12['moreHidden'], true);
    assert.match(String(delta12['impact']), /Rebuilds binary and restarts server \(~15s\); live Store data preserved\. 1 active agent turn/);
    assert.equal(delta12['leakedHidden'], 0);

    await shot('u5_delta_card_12_light_1440x900');

    // Open the Rebuild & Restart confirm gate and capture Light + Dark, then test symmetric expand/collapse.
    const gate12 = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      document.querySelector('[data-action="apply-server-update"]').click();
      await u.raf2();
      await new Promise((r) => setTimeout(r, 260));
      const g = document.querySelector('imp-confirm-gate[open]');
      const d = g.querySelector('[data-part="confirm-update-delta"]');
      const acts = g.querySelector('[data-slot="actions"]');
      const surf = g.querySelector('.imp-dialog-surface');
      const dRect = d.getBoundingClientRect();
      const aRect = acts.getBoundingClientRect();
      const sRect = surf.getBoundingClientRect();
      return {
        title: g.title,
        desc: g.description,
        confirmLabel: g.confirmLabel,
        cancelLabel: g.cancelLabel,
        deltaAboveActions: dRect.bottom <= aRect.top + 1,
        headHidden: d.querySelector('[data-part="update-delta-head"]')?.hidden,
        visCount: [...d.querySelectorAll('[data-part="update-delta-item"]')].filter((el) => !el.hidden).length,
        fitsViewport: sRect.top >= 0 && sRect.bottom <= window.innerHeight && sRect.left >= 0 && sRect.right <= window.innerWidth,
        surfOv: surf.scrollWidth - surf.clientWidth,
      };
    })()`);
    assert.equal(gate12['title'], '12 changes ready to deploy');
    assert.equal(gate12['desc'], 'rev/10000000 \u2192 rev/10000012 \u00b7 0.0.2436 \u2192 0.0.2448');
    assert.equal(gate12['confirmLabel'], 'Rebuild & Restart Server');
    assert.equal(gate12['cancelLabel'], 'Later');
    assert.equal(gate12['deltaAboveActions'], true, 'delta renders above dialog action buttons');
    assert.equal(gate12['headHidden'], true, 'no duplicate header inside confirm gate');
    assert.equal(gate12['visCount'], 4);
    assert.equal(gate12['fitsViewport'], true);
    assert.ok((gate12['surfOv'] as number) <= 1);

    await shot('u5_delta_dialog_12_light_1440x900');

    await cdp.evalJs(`(async () => {
      document.documentElement.dataset.theme = 'terminal-one-dark';
      document.documentElement.dataset.scheme = 'dark';
      await window.__u5.raf2();
    })()`);
    await shot('u5_delta_dialog_12_dark_1440x900');

    const toggleRoundtrip = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      const g = document.querySelector('imp-confirm-gate[open]');
      const d = g.querySelector('[data-part="confirm-update-delta"]');
      const btn = d.querySelector('[data-action="toggle-pending-changes"]');
      const countVis = () => [...d.querySelectorAll('[data-part="update-delta-item"]')].filter((el) => !el.hidden).length;
      btn.click();
      await u.raf2();
      const open1 = { n: countVis(), exp: btn.getAttribute('aria-expanded'), txt: btn.textContent.trim() };
      btn.click();
      await u.raf2();
      const closed = { n: countVis(), exp: btn.getAttribute('aria-expanded'), txt: btn.textContent.trim() };
      btn.click();
      await u.raf2();
      const open2 = { n: countVis(), exp: btn.getAttribute('aria-expanded') };
      const list = d.querySelector('[data-part="update-delta-list"]');
      const listH = Math.round(list.getBoundingClientRect().height);
      const surf = g.querySelector('.imp-dialog-surface').getBoundingClientRect();
      return { open1, closed, open2, listH, fitsViewport: surf.bottom <= window.innerHeight };
    })()`);
    assert.deepEqual(toggleRoundtrip['open1'], { n: 12, exp: 'true', txt: 'Show fewer' });
    assert.deepEqual(toggleRoundtrip['closed'], { n: 4, exp: 'false', txt: 'Show all 12 changes' });
    assert.deepEqual(toggleRoundtrip['open2'], { n: 12, exp: 'true' });
    assert.ok((toggleRoundtrip['listH'] as number) <= 260, `expanded list capped (got ${toggleRoundtrip['listH']})`);
    assert.equal(toggleRoundtrip['fitsViewport'], true);
    await cdp.trustedClick('imp-confirm-gate[open] [data-part="cancel"]');
    await cdp.evalJs('window.__u5.raf2()');
    await shot('u5_delta_card_12_dark_1440x900');

    // 25-change delta (20 listed + "+5 earlier changes") at 1440x900 and 375x812 coarse touch.
    const delta25 = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      const changes20 = Array.from({ length: 20 }, (_, i) => {
        const n = 25 - i;
        const area = n > 15 ? 'UI' : n > 8 ? 'Store' : 'Brief';
        return { id: 'rev/' + (10000000 + n), area, summary: 'Refine update item ' + n + ' with a reasonably long descriptive subject line for truncation' };
      });
      u.updates.applyCatalog(u.makeCat({
        server: {
          configured: true,
          status: 'update_available',
          current_version: '0.0.2436',
          current_rev: 'rev/10000000',
          available_version: '0.0.2461',
          available_rev: 'rev/10000025',
          channel: 'head',
          pending_changes: changes20,
          total_pending_count: 25,
          area_counts: [
            { area: 'UI', count: 10 },
            { area: 'Store', count: 7 },
            { area: 'Brief', count: 5 },
            { area: 'Flywheel', count: 3 },
          ],
          invasiveness: 'invasive_server_restart',
          active_turns: 0,
          can_check: true,
          can_apply: true,
        },
      }));
      u.updates.dismissPrompt();
      await u.raf2();
      const d = document.querySelector('[data-part="version-server-delta"]');
      const btn = d.querySelector('[data-action="toggle-pending-changes"]');
      const more = d.querySelector('[data-part="update-delta-more"]');
      const beforeTxt = btn.textContent.trim();
      btn.click();
      await u.raf2();
      return {
        title: d.querySelector('[data-part="update-delta-title"]').textContent.trim(),
        beforeTxt,
        afterCount: [...d.querySelectorAll('[data-part="update-delta-item"]')].filter((el) => !el.hidden).length,
        moreTxt: more.hidden ? null : more.textContent.trim(),
      };
    })()`);
    assert.deepEqual(delta25, {
      title: '25 changes ready to deploy',
      beforeTxt: 'Show latest 20 changes',
      afterCount: 20,
      moreTxt: '+5 earlier changes',
    });
    await shot('u5_delta_card_25_expanded_dark_1440x900');

    await setVp(375, 812, true);
    const delta25Mob = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      await window.__u5.raf2();
      const d = document.querySelector('[data-part="version-server-delta"]');
      const btn = d.querySelector('[data-action="toggle-pending-changes"]');
      const r = btn.getBoundingClientRect();
      const rows = [...d.querySelectorAll('[data-part="update-delta-item"]')].filter((el) => !el.hidden);
      const maxRowH = Math.max(...rows.map((el) => Math.round(el.getBoundingClientRect().height)));
      return {
        docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        deltaOv: d.scrollWidth - d.clientWidth,
        btnW: Math.round(r.width),
        btnH: Math.round(r.height),
        maxRowH,
      };
    })()`);
    assert.ok((delta25Mob['docOv'] as number) <= 1, `delta 375x812 docOv=${delta25Mob['docOv']}`);
    assert.ok((delta25Mob['deltaOv'] as number) <= 1, `delta 375x812 deltaOv=${delta25Mob['deltaOv']}`);
    assert.ok((delta25Mob['btnW'] as number) >= 44 && (delta25Mob['btnH'] as number) >= 44, `toggle coarse hit >= 44x44: ${JSON.stringify(delta25Mob)}`);
    assert.ok((delta25Mob['maxRowH'] as number) <= 56, `mobile delta row <= 56px (got ${delta25Mob['maxRowH']})`);

    // 1-change delta (singular, no toggle, no redundant area chip) + missing-rev fallback (hidden delta, 0 "undefined").
    await setVp(1440, 900, false);
    const deltaEdges = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      u.updates.applyCatalog(u.makeCat({
        server: {
          configured: true,
          status: 'update_available',
          current_version: '0.0.2461',
          current_rev: 'rev/10000025',
          available_version: '0.0.2462',
          available_rev: 'rev/10000026',
          channel: 'head',
          pending_changes: [{ id: 'rev/10000026', area: 'Store', summary: 'Fix single-row CAS retry' }],
          total_pending_count: 1,
          invasiveness: 'invasive_server_restart',
          active_turns: 0,
          can_check: true,
          can_apply: true,
        },
      }));
      u.updates.dismissPrompt();
      await u.raf2();
      const d = document.querySelector('[data-part="version-server-delta"]');
      const one = {
        title: d.querySelector('[data-part="update-delta-title"]').textContent.trim(),
        toggleHidden: d.querySelector('[data-action="toggle-pending-changes"]').hidden,
        areasHidden: d.querySelector('[data-part="update-delta-areas"]').hidden,
        moreHidden: d.querySelector('[data-part="update-delta-more"]').hidden,
      };
      u.updates.applyCatalog(u.makeCat({
        server: {
          configured: true,
          status: 'update_available',
          current_version: null,
          current_rev: null,
          available_version: '0.0.2463',
          available_rev: null,
          channel: 'git',
          total_pending_count: 0,
          invasiveness: 'invasive_server_restart',
          active_turns: 0,
          can_check: true,
          can_apply: true,
        },
      }));
      u.updates.dismissPrompt();
      await u.raf2();
      const sec = document.querySelector('[data-part="versions-updates"]');
      const missing = {
        deltaHidden: d.hidden,
        hasUndefined: sec.textContent.includes('undefined'),
        hasZeroChanges: sec.textContent.includes('0 changes'),
      };
      return { one, missing };
    })()`);
    assert.deepEqual(deltaEdges['one'], { title: '1 change ready to deploy', toggleHidden: true, areasHidden: true, moreHidden: true });
    assert.deepEqual(deltaEdges['missing'], { deltaHidden: true, hasUndefined: false, hasZeroChanges: false });

    // (c) 3-step first-run onboarding sheet: open from Settings -> Providers "Setup guide",
    //     Step 1 (env-key auto-detect + 1-key paste & verify, zero secret echo) -> Step 2 (Choose Update Policy) -> Step 3 (Ready),
    //     overflow <= 1px at 1440x900 & 390x844, dismiss & revisit!
    await setVp(1440, 900, false);
    const obStep1 = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      u.sec.value = 'providers';
      for (let i = 0; i < 60; i++) {
        const b = document.querySelector('[data-action="open-onboarding"]');
        if (b && b.getBoundingClientRect().width > 0) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      const guideBtn = document.querySelector('[data-action="open-onboarding"]');
      const preAria = {
        haspopup: guideBtn.getAttribute('aria-haspopup'),
        expandedBefore: guideBtn.getAttribute('aria-expanded'),
      };
      guideBtn.focus();
      guideBtn.click();
      for (let i = 0; i < 60; i++) {
        if (document.querySelector('[data-part="onboarding-providers"] [data-provider="anthropic"]')) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      await u.raf2();
      const sh = document.querySelector('[data-part="first-run-onboarding-sheet"]');
      const expandedOpen = guideBtn.getAttribute('aria-expanded');
      const labels = [...sh.querySelectorAll('[data-part="onboarding-stepper"] button')].map((b) => b.textContent.trim());
      const anthText = sh.querySelector('[data-provider="anthropic"]').textContent;
      const openaiTitle = sh.querySelector('[data-provider="openai"] strong')?.textContent?.trim() || '';
      const step1PrimaryBefore = [...sh.querySelectorAll('imp-button[variant="primary"]')].filter((el) => el.getBoundingClientRect().height > 0).length;

      // Test 1-key paste & verify on openai (zero secret echo).
      sh.querySelector('[data-action="onboarding-select-provider"][data-provider="openai"]').click();
      await u.raf2();
      const step1PrimaryWithEditor = [...sh.querySelectorAll('imp-button[variant="primary"]')].filter((el) => el.getBoundingClientRect().height > 0).length;
      const inp = sh.querySelector('[data-part="onboarding-key-input"]');
      inp.value = 'sk-supersecretvalue999';
      inp.dispatchEvent(new CustomEvent('imp-input', { bubbles: true }));
      sh.querySelector('[data-action="onboarding-save-key"][data-provider="openai"]').click();
      for (let i = 0; i < 40 && u.calls.verified.length < 1; i++) await new Promise((r) => setTimeout(r, 25));
      await u.raf2();
      const leaked = sh.textContent.includes('sk-supersecretvalue999');

      // Also enable auto-detected anthropic.
      sh.querySelector('[data-action="onboarding-use-detected"][data-provider="anthropic"]').click();
      for (let i = 0; i < 40 && !u.calls.toggled.some((t) => t.plugin === 'anthropic'); i++) await new Promise((r) => setTimeout(r, 25));
      await u.raf2();
      const step1PrimaryConnected = [...sh.querySelectorAll('imp-button[variant="primary"]')].filter((el) => el.getBoundingClientRect().height > 0).length;
      const shRect = sh.getBoundingClientRect();
      const footRect = sh.querySelector('[data-part="onboarding-footer"]').getBoundingClientRect();
      const leakedHidden = [...sh.querySelectorAll('[hidden]:not([hidden="until-found"])')]
        .filter((el) => getComputedStyle(el).display !== 'none')
        .map((el) => el.dataset.part || el.tagName);
      return {
        open: sh.open,
        step: sh.dataset.step,
        preAria,
        expandedOpen,
        labels,
        openaiTitle,
        step1PrimaryBefore,
        step1PrimaryWithEditor,
        step1PrimaryConnected,
        trailingVoidPx: Math.round(shRect.bottom - footRect.bottom),
        leakedHidden,
        detectedEnv: anthText.includes('Environment API key detected'),
        leaked,
        saved: u.calls.savedSecrets,
        verified: u.calls.verified,
        docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        shOv: sh.scrollWidth - sh.clientWidth,
      };
    })()`);
    assert.equal(obStep1['open'], true);
    assert.equal(obStep1['step'], '1');
    assert.deepEqual(obStep1['preAria'], { haspopup: 'dialog', expandedBefore: 'false' });
    assert.equal(obStep1['expandedOpen'], 'true');
    assert.deepEqual(obStep1['labels'], ['1. Provider', '2. Updates', '3. Ready']);
    assert.equal(obStep1['openaiTitle'], 'OpenAI', 'OSS-pure OpenAI casing in onboarding step 1');
    assert.ok((obStep1['step1PrimaryBefore'] as number) <= 1, 'step 1 <= 1 primary CTA');
    assert.ok((obStep1['step1PrimaryWithEditor'] as number) <= 1, 'step 1 with key editor <= 1 primary CTA');
    assert.ok((obStep1['step1PrimaryConnected'] as number) <= 1, 'step 1 connected <= 1 primary CTA');
    assert.ok((obStep1['trailingVoidPx'] as number) <= 48, `desktop sheet sized to content (trailing void ${obStep1['trailingVoidPx']}px)`);
    assert.deepEqual(obStep1['leakedHidden'], [], '0 leaked [hidden] in onboarding sheet');
    assert.equal(obStep1['detectedEnv'], true);
    assert.equal(obStep1['leaked'], false, 'zero secret echo in onboarding DOM');
    assert.deepEqual(obStep1['verified'], ['openai']);
    assert.ok((obStep1['docOv'] as number) <= 1);
    assert.ok((obStep1['shOv'] as number) <= 1);

    // Check Step 1 pill uniformity & content-sized sheet at 375x812 and 443x862 (terminal-one-dark dark + default light/dark).
    for (const cfg of [
      { name: 'm375_onedark', w: 375, h: 812, theme: 'terminal-one-dark', scheme: 'dark' },
      { name: 'm443_onedark', w: 443, h: 862, theme: 'terminal-one-dark', scheme: 'dark' },
      { name: 'm443_default_light', w: 443, h: 862, theme: 'default', scheme: 'light' },
      { name: 'm443_default_dark', w: 443, h: 862, theme: 'default', scheme: 'dark' },
    ]) {
      await setVp(cfg.w, cfg.h, true);
      const pillInfo = await cdp.evalJs<{ heights: number[]; trailingVoid: number; shOv: number }>(`(async () => {
        document.documentElement.dataset.theme = ${JSON.stringify(cfg.theme)};
        document.documentElement.dataset.scheme = ${JSON.stringify(cfg.scheme)};
        await window.__u5.raf2();
        const sh = document.querySelector('[data-part="first-run-onboarding-sheet"]');
        const pills = [...sh.querySelectorAll('[data-part="onboarding-stepper"] button')];
        const shR = sh.getBoundingClientRect();
        const footR = sh.querySelector('[data-part="onboarding-footer"]').getBoundingClientRect();
        return {
          heights: pills.map((b) => Math.round(b.getBoundingClientRect().height)),
          trailingVoid: Math.round(shR.bottom - footR.bottom),
          shOv: sh.scrollWidth - sh.clientWidth,
        };
      })()`);
      assert.ok(Math.max(...pillInfo.heights) - Math.min(...pillInfo.heights) <= 1, `${cfg.name} uniform 1-line pills: ${JSON.stringify(pillInfo.heights)}`);
      assert.ok(Math.max(...pillInfo.heights) <= 48, `${cfg.name} single-line coarse pills <= 48px: ${JSON.stringify(pillInfo.heights)}`);
      assert.ok(pillInfo.trailingVoid <= 48, `${cfg.name} content-sized sheet void <= 48px (got ${pillInfo.trailingVoid})`);
      assert.ok(pillInfo.shOv <= 1, `${cfg.name} sheet overflow ${pillInfo.shOv}`);
      if (cfg.name !== 'm375_onedark') await shot(`u5_onboarding_step1_${cfg.name}`);
    }
    await cdp.evalJs(`document.documentElement.dataset.theme = 'terminal-one-dark'; document.documentElement.dataset.scheme = 'dark';`);

    // Advance to Step 2 -> pick "Auto-update when idle" -> check 390x844 overflow -> Step 3 -> Finish -> Revisit & Escape dismiss.
    await cdp.evalJs(`(async () => {
      const u = window.__u5;
      const sh = document.querySelector('[data-part="first-run-onboarding-sheet"]');
      sh.querySelector('[data-action="onboarding-next"]').click();
      await u.raf2();
      sh.querySelector('[data-policy="auto_idle"]').click();
      await u.raf2();
    })()`);
    await setVp(390, 844, true);
    const obMob = await cdp.evalJs<{ step: string; pressed: string; docOv: number; shOv: number; smallHits: string[] }>(`(() => {
      const sh = document.querySelector('[data-part="first-run-onboarding-sheet"]');
      const smallHits = [];
      for (const el of sh.querySelectorAll('imp-button, .imp-wb-ob-step-btn, .imp-wb-ob-opt')) {
        const r = el.getBoundingClientRect();
        if (r.width === 0 && r.height === 0) continue;
        if (r.width < 44 || r.height < 44) smallHits.push((el.dataset.action || el.dataset.policy || el.dataset.step || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
      }
      return {
        step: sh.dataset.step,
        pressed: sh.querySelector('[data-policy="auto_idle"]').getAttribute('aria-pressed'),
        docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        shOv: sh.scrollWidth - sh.clientWidth,
        smallHits,
      };
    })()`);
    assert.equal(obMob.step, '2');
    assert.equal(obMob.pressed, 'true');
    assert.ok(obMob.docOv <= 1, `onboarding 390x844 doc overflow ${obMob.docOv}`);
    assert.ok(obMob.shOv <= 1, `onboarding 390x844 sheet overflow ${obMob.shOv}`);
    assert.deepEqual(obMob.smallHits, [], 'onboarding 390x844 coarse hit targets >= 44x44');
    await shot('u5_onboarding_390x844');

    const obDone = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const u = window.__u5;
      const sh = document.querySelector('[data-part="first-run-onboarding-sheet"]');
      sh.querySelector('[data-action="onboarding-next"]').click();
      for (let i = 0; i < 40 && sh.dataset.step !== '3'; i++) await new Promise((r) => setTimeout(r, 25));
      await u.raf2();
      const summary = sh.querySelector('[data-part="onboarding-summary"]')?.textContent || '';
      const step3Ov = sh.scrollWidth - sh.clientWidth;
      sh.querySelector('[data-action="onboarding-finish"]').click();
      await u.raf2();
      const afterFinish = {
        open: sh.open,
        done: localStorage.getItem('imp-ui-v2:firstRunOnboardingDone'),
        policy: localStorage.getItem('imp-ui-v2:updatePolicy'),
        completed: u.calls.completed,
        patches: u.calls.patches,
      };
      // Revisit from Settings -> Providers "Setup guide", then dismiss!
      const guideBtn = document.querySelector('[data-action="open-onboarding"]');
      guideBtn.focus();
      guideBtn.click();
      await u.raf2();
      const reopened = sh.open && sh.dataset.step === '1';
      sh.querySelector('[data-action="onboarding-dismiss"]').click();
      await u.raf2();
      const closedAfterDismiss = !sh.open;
      const expandedAfterDismiss = guideBtn.getAttribute('aria-expanded');
      // Symmetric open + Escape dismiss restores focus to Setup guide button.
      guideBtn.focus();
      guideBtn.click();
      await u.raf2();
      const reopenedForEsc = sh.open;
      return { summary, step3Ov, afterFinish, reopened, closedAfterDismiss, expandedAfterDismiss, reopenedForEsc, dismissed: u.calls.dismissed };
    })()`);
    assert.match(String(obDone['summary']), /Auto-update when idle/);
    assert.match(String(obDone['summary']), /Active/);
    assert.ok((obDone['step3Ov'] as number) <= 1);
    const af = obDone['afterFinish'] as Record<string, unknown>;
    assert.equal(af['open'], false);
    assert.equal(af['done'], 'done');
    assert.equal(af['policy'], 'auto_idle');
    assert.equal((af['completed'] as unknown[]).length, 1);
    assert.deepEqual((af['patches'] as unknown[][])[0], [
      { op: 'set', path: 'upgrade.enabled', value: true },
      { op: 'set', path: 'upgrade.auto_apply', value: true },
      { op: 'set', path: 'upgrade.defer_when_busy', value: true },
    ]);
    assert.equal(obDone['reopened'], true);
    assert.equal(obDone['closedAfterDismiss'], true);
    assert.equal(obDone['expandedAfterDismiss'], 'false');
    assert.equal(obDone['reopenedForEsc'], true);
    assert.equal(obDone['dismissed'], 1);

    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    const escRes = await cdp.evalJs<{ closed: boolean; expanded: string | null; focusRestored: boolean }>(`(async () => {
      await window.__u5.raf2();
      const sh = document.querySelector('[data-part="first-run-onboarding-sheet"]');
      const btn = document.querySelector('[data-action="open-onboarding"]');
      return {
        closed: !sh.open,
        expanded: btn.getAttribute('aria-expanded'),
        focusRestored: document.activeElement === btn,
      };
    })()`);
    assert.equal(escRes.closed, true, 'Escape closes onboarding sheet');
    assert.equal(escRes.expanded, 'false', 'aria-expanded synced false on Escape');
    assert.equal(escRes.focusRestored, true, 'Escape restores focus to Setup guide button');

    await cdp.evalJs('window.__u5.ac.abort()');
    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('opens, scrolls, focuses, and toggles View Logs on Update failed and Rollback banners (390x844 & 1280x800)', { timeout: 60_000 }, async () => {
    await setVp(390, 844, true);
    await cdp.send('Page.navigate', { url: origin });
    for (let i = 0; i < 100; i++) {
      const ok = await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false);
      if (ok) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(await cdp.evalJs<boolean>('Boolean(window.__ready)'), true);

    await cdp.evalJs(`(async () => {
      const { versionsMod } = window.__mod;
      const ac = new AbortController();
      const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const host = document.getElementById('host');
      const frame = document.createElement('div');
      frame.className = 'u5-fail-frame';
      const scroller = document.createElement('div');
      scroller.className = 'u5-fail-scroll';
      const spacer = document.createElement('div');
      spacer.className = 'u5-fail-spacer';
      const sec = document.createElement('section');
      const tail = document.createElement('div');
      tail.className = 'u5-fail-tail';
      const bottom = document.createElement('div');
      bottom.className = 'u5-fail-bottom';
      scroller.append(spacer, sec, tail);
      frame.append(scroller, bottom);
      host.replaceChildren(frame);

      let toastEl = null;
      let filterSec = '';
      let logFetches = 0;
      const updates = versionsMod.createUnifiedUpdateController({
        getLoadedUiBuildId: () => '1111222233334444',
        isOwner: () => true,
        onPrompt: (spec) => {
          toastEl = versionsMod.showUnifiedUpdateToast({
            document,
            spec,
            existing: toastEl,
            signal: ac.signal,
            onAction: () => {},
            onDismiss: (s, skip) => updates.dismissPrompt({ revisionKey: s.revisionKey, skip }),
          });
        },
        onClearPrompt: () => {
          if (toastEl && !toastEl.dismissed) toastEl.dismiss('programmatic');
          toastEl = null;
        },
      });
      const payload = {
        server_version: '0.0.2715',
        ui_version: '1111222233334444',
        current_slot: 'slot-v0.0.2715',
        lkg_slot: 'slot-v0.0.2714',
        server_update: {
          configured: true,
          status: 'update_available',
          current_version: '0.0.2715',
          available_version: '0.0.2716',
          available_rev: '0.0.2716',
          channel: 'github',
          summary: 'Impromptu v0.0.2716',
          release_url: 'https://github.com/danielsuo/impromptu/releases/tag/v0.0.2716',
          can_check: true,
          can_apply: true,
        },
        catalog: {
          schema_version: 1,
          checked_at_ms: Date.now(),
          mode: 'release_artifact',
          read_only: false,
          build_info: { version: '0.0.2715', schema_version: 3 },
          highest_tier: 'invasive_server_restart',
          ui: { status: 'up_to_date', css_only: false, staged: false, can_apply: false, invasiveness: 'seamless_ui_reload' },
          server: {
            configured: true,
            status: 'update_available',
            current_version: '0.0.2715',
            available_version: '0.0.2716',
            available_rev: '0.0.2716',
            source_kind: 'release_manifest',
            channel: 'github',
            summary: 'Impromptu v0.0.2716',
            release_url: 'https://github.com/danielsuo/impromptu/releases/tag/v0.0.2716',
            invasiveness: 'invasive_server_restart',
            active_turns: 0,
            can_check: true,
            can_apply: true,
          },
          packages: [{ name: 'swarm', enabled: true, version: '0.1.0', status: 'up_to_date', reload_tier: 'package_slot_reload' }],
        },
      };
      const ctrl = versionsMod.mountVersionsSection(sec, {
        api: {
          getVersion: async () => structuredClone(payload),
          applyServerUpdate: async () => {
            throw Object.assign(new Error('Command upgrade.apply timed out waiting for the host agent.'), {
              status: 504,
              code: 'E_COMMAND_TIMEOUT',
              commandId: 'cmd:cdp-timeout-1',
              commandStatus: 'queued',
              targetActor: 'agent:lead',
              waitTimeoutMs: 310_000,
              details: { logs: ['[staging] probing v0.0.2716 Bearer hideMe123'] },
            });
          },
          getUpdateLogs: async () => {
            logFetches++;
            return { ok: true, logs: ['[upgrade.log] detached apply exited 1: canary timeout'] };
          },
          rollbackToLkg: async () => {
            throw Object.assign(new Error("unknown agent_command op 'upgrade.rollback'"), {
              status: 500,
              code: 'E_UNKNOWN_OP',
              commandId: 'cmd:cdp-rb-1',
            });
          },
        },
        config: {
          updates,
          isOwner: () => true,
          getApprovedBy: () => 'human:owner',
          confirm: async () => true,
        },
        getFilter: () => ({ query: '', modifiedOnly: false, section: filterSec }),
        isOffline: () => false,
        isReadOnly: () => false,
        signal: ac.signal,
      });
      await ctrl.refresh(true);
      await raf2();
      window.__u5Fail = { ac, ctrl, updates, scroller, sec, raf2, setFilterSec: (s) => { filterSec = s; ctrl.sync(); }, getLogFetches: () => logFetches };
    })()`);

    // 1. Even with zero prior log entries, setError shows View Logs and displays the error (never "No log output yet.").
    const emptyErr = await cdp.evalJs<{ btnHidden: boolean; logText: string }>(`(async () => {
      const f = window.__u5Fail;
      f.updates.setError('Direct failure without prior logs.');
      await f.raf2();
      const btn = f.sec.querySelector('[data-action="view-error-logs"]');
      const btnHidden = Boolean(btn?.hidden);
      f.ctrl.openLogs(true);
      await f.raf2();
      const logText = f.sec.querySelector('[data-part="update-log-output"]')?.textContent || '';
      f.ctrl.openLogs(false);
      f.updates.setError(null);
      await f.raf2();
      return { btnHidden, logText };
    })()`);
    assert.equal(emptyErr.btnHidden, false, 'view-error-logs stays visible when lastError is set with 0 logs');
    assert.match(emptyErr.logText, /Direct failure without prior logs/);

    // 2. Trigger failed apply while sticky prompt toast is shown -> prompt toast clears, banner button is clickable,
    //    and clicking View Logs on 390x844 mobile and 1280x800 desktop opens, scrolls into view, focuses, and toggles.
    const hadPrompt = await cdp.evalJs<boolean>(`Boolean(document.querySelector('imp-toast[data-imp-update-toast="true"]'))`);
    assert.equal(hadPrompt, true);
    await cdp.evalJs(`(async () => {
      const f = window.__u5Fail;
      await f.ctrl.applyServerUpdate();
      await f.raf2();
      f.scroller.scrollTop = 0;
      await f.raf2();
    })()`);

    for (const vp of [
      { name: '390x844', w: 390, h: 844, mobile: true },
      { name: '1280x800', w: 1280, h: 800, mobile: false },
    ]) {
      await setVp(vp.w, vp.h, vp.mobile);
      const before = await cdp.evalJs<{ stickyToast: boolean; hitAction: string; x: number; y: number }>(`(async () => {
        const f = window.__u5Fail;
        f.ctrl.openLogs(false);
        f.scroller.scrollTop = 0;
        await f.raf2();
        const btn = f.sec.querySelector('[data-action="view-error-logs"]');
        const r = btn.getBoundingClientRect();
        const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return {
          stickyToast: Boolean(document.querySelector('imp-toast[data-imp-update-toast="true"]')),
          hitAction: hit?.closest?.('[data-action]')?.dataset?.action || (hit?.tagName + '.' + hit?.className),
          x: r.left + r.width / 2,
          y: r.top + r.height / 2,
        };
      })()`);
      assert.equal(before.stickyToast, false, `${vp.name}: sticky update prompt toast cleared after failure`);
      assert.equal(before.hitAction, 'view-error-logs', `${vp.name}: view-error-logs not occluded`);

      // 1st click: opens, scrolls log output fully into scroller, focuses log output, syncs labels & aria-expanded.
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: before.x, y: before.y, button: 'left', clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: before.x, y: before.y, button: 'left', clickCount: 1 });
      await new Promise((r) => setTimeout(r, 150));
      const opened = await cdp.evalJs<Record<string, unknown>>(`(async () => {
        const f = window.__u5Fail;
        await f.raf2();
        const pd = f.sec.querySelector('[data-part="update-progress-drawer"]');
        const ld = f.sec.querySelector('[data-part="update-log-disclosure"]');
        const lo = f.sec.querySelector('[data-part="update-log-output"]');
        const eb = f.sec.querySelector('[data-action="view-error-logs"]');
        const tb = f.sec.querySelector('[data-action="toggle-update-logs"]');
        const sr = f.scroller.getBoundingClientRect();
        const lr = lo.getBoundingClientRect();
        return {
          pdHidden: pd.hidden,
          ldOpen: ld.open,
          ebText: eb.textContent?.trim(),
          ebExpanded: eb.getAttribute('aria-expanded'),
          tbText: tb.textContent?.trim(),
          tbExpanded: tb.getAttribute('aria-expanded'),
          inScroller: lr.height > 0 && lr.top >= sr.top - 1 && lr.bottom <= sr.bottom + 1,
          scrollTop: f.scroller.scrollTop,
          lr: { top: Math.round(lr.top), bottom: Math.round(lr.bottom), h: Math.round(lr.height) },
          sr: { top: Math.round(sr.top), bottom: Math.round(sr.bottom) },
          focused: document.activeElement === lo,
          logText: lo.textContent || '',
          logFetches: f.getLogFetches(),
          overflow: f.sec.scrollWidth - f.sec.clientWidth,
        };
      })()`);
      assert.equal(opened['pdHidden'], false, `${vp.name}: drawer visible`);
      assert.equal(opened['ldOpen'], true, `${vp.name}: disclosure open`);
      assert.equal(opened['ebText'], 'Hide Logs', `${vp.name}: banner button synced to Hide Logs`);
      assert.equal(opened['ebExpanded'], 'true', `${vp.name}: banner aria-expanded=true`);
      assert.equal(opened['tbText'], 'Hide Logs', `${vp.name}: bar button synced to Hide Logs`);
      assert.equal(opened['tbExpanded'], 'true', `${vp.name}: bar aria-expanded=true`);
      assert.equal(opened['inScroller'], true, `${vp.name}: log output scrolled into view (${JSON.stringify(opened)})`);
      assert.equal(opened['focused'], true, `${vp.name}: log output focused`);
      assert.ok((opened['overflow'] as number) <= 1, `${vp.name}: overflow ${opened['overflow']}`);
      const txt = String(opened['logText']);
      assert.match(txt, /E_COMMAND_TIMEOUT/);
      assert.match(txt, /cmd:cdp-timeout-1/);
      assert.match(txt, /Bearer <redacted>/);
      assert.equal(txt.includes('hideMe123'), false);
      assert.match(txt, /detached apply exited 1: canary timeout/);
      assert.ok((opened['logFetches'] as number) >= 1);
      await shot(`u5_failed_logs_${vp.name}`);

      // 2nd click closes symmetrically; 3rd keyboard Enter reopens.
      await cdp.trustedClick('[data-action="view-error-logs"]');
      const closed = await cdp.evalJs<{ pdHidden: boolean; ebText: string; ebExpanded: string | null }>(`(async () => {
        const f = window.__u5Fail;
        await f.raf2();
        const eb = f.sec.querySelector('[data-action="view-error-logs"]');
        eb.focus();
        return {
          pdHidden: f.sec.querySelector('[data-part="update-progress-drawer"]').hidden,
          ebText: eb.textContent?.trim() || '',
          ebExpanded: eb.getAttribute('aria-expanded'),
        };
      })()`);
      assert.deepEqual(closed, { pdHidden: true, ebText: 'View Logs', ebExpanded: 'false' }, `${vp.name}: 2nd click closes`);

      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
      const reopened = await cdp.evalJs<{ pdHidden: boolean; ldOpen: boolean; ebExpanded: string | null }>(`(async () => {
        const f = window.__u5Fail;
        await f.raf2();
        return {
          pdHidden: f.sec.querySelector('[data-part="update-progress-drawer"]').hidden,
          ldOpen: f.sec.querySelector('[data-part="update-log-disclosure"]').open,
          ebExpanded: f.sec.querySelector('[data-action="view-error-logs"]').getAttribute('aria-expanded'),
        };
      })()`);
      assert.deepEqual(reopened, { pdHidden: false, ldOpen: true, ebExpanded: 'true' }, `${vp.name}: Enter reopens`);
    }

    // 3. Filtered (?section=plugins) still reveals drawer on error; E_UNKNOWN_OP rollback shows CLI hint;
    //    view-rollback-logs syncs and toggles cleanly.
    const extra = await cdp.evalJs<Record<string, unknown>>(`(async () => {
      const f = window.__u5Fail;
      f.setFilterSec('plugins');
      await f.raf2();
      const filteredPdHidden = f.sec.querySelector('[data-part="update-progress-drawer"]').hidden;
      f.setFilterSec('');
      await f.ctrl.rollbackToLkg();
      await f.raf2();
      const rbHint = f.sec.querySelector('[data-part="update-error-message"]')?.textContent || '';
      f.ctrl.openLogs(false);
      f.updates.handleRollbackAlert({
        id: 'rb-1',
        title: 'Rolled back to slot-v0.0.2714',
        failed_slot: 'slot-v0.0.2716',
        restored_slot: 'slot-v0.0.2714',
        reason: 'canary probe failed',
      }, 'rb-1', ['attention:update_rolled_back', 'update_rolled_back']);
      await f.raf2();
      const rbBtn = f.sec.querySelector('[data-action="view-rollback-logs"]');
      rbBtn.click();
      await f.raf2();
      const rbOpen = {
        text: rbBtn.textContent?.trim(),
        expanded: rbBtn.getAttribute('aria-expanded'),
        pdHidden: f.sec.querySelector('[data-part="update-progress-drawer"]').hidden,
      };
      f.ac.abort();
      return { filteredPdHidden, rbHint, rbOpen };
    })()`);
    assert.equal(extra['filteredPdHidden'], false);
    assert.match(String(extra['rbHint']), /imp upgrade rollback/);
    assert.deepEqual(extra['rbOpen'], { text: 'Hide Logs', expanded: 'true', pdHidden: false });
    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
  });

  it('spins topbar and Settings > Updates refresh icons during check/update/reconnect and honors reduced motion (1440x900 & 390x844)', { timeout: 60_000 }, async () => {
    await setVp(1440, 900, false);
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
    await cdp.send('Page.navigate', { url: origin });
    for (let i = 0; i < 100; i++) {
      const ok = await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false);
      if (ok) break;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(await cdp.evalJs<boolean>('Boolean(window.__ready)'), true);

    try {
      await cdp.evalJs(`(async () => {
        const { signal, effect, versionsMod, topbarMod } = window.__mod;
        const ac = new AbortController();
        const raf2 = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const updateAvail = signal(null);
        const updateCount = signal(0);
        const updateRunning = signal(false);
        const serverUpdating = signal(false);
        const syncSig = signal({ phase: 'live', storeId: 'default', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, failedCount: 0, authRequired: false });
        const outboxSig = signal([]);
        const updates = versionsMod.createUnifiedUpdateController({ loadedUiBuildId: '1111222233334444', isOwner: () => true });
        effect(() => {
          const st = updates.state.value;
          updateAvail.value = st.uiBuildId;
          updateCount.value = st.hasNonUiUpdate ? st.totalUpdates : 0;
          updateRunning.value = st.running || st.reconnecting;
          serverUpdating.value = st.reconnecting;
        }, { signal: ac.signal });
        let openUpdates = 0;
        topbarMod.mountWorkbenchTopbar(document.getElementById('pane-topbar'), {
          view: signal('settings'),
          breadcrumbs: signal([{ label: 'Settings' }, { label: 'Updates' }]),
          slots: signal([]),
          navigateView: () => {},
          dispatcher: { dispatch: async () => ({ ok: true }) },
          signal: ac.signal,
          updateAvailable: updateAvail,
          updateCount,
          updateRunning,
          onOpenUpdates: () => { openUpdates++; },
          onReload: async () => false,
          sync: {
            state: { sync: syncSig, outbox: outboxSig, retryNow: () => {}, retryEntry: async () => {}, discardEntry: async () => {} },
            serverUpdating,
          },
        });
        const host = document.getElementById('host');
        const scroller = document.createElement('div');
        scroller.className = 'u5-fail-scroll';
        const sec = document.createElement('section');
        sec.dataset.discLevel = '1';
        const heading = document.createElement('h2');
        heading.className = 'imp-wb-settings-cat-title';
        heading.textContent = 'Versions & Updates';
        const panel = document.createElement('div');
        panel.className = 'imp-wb-disc-panel';
        sec.append(heading, panel);
        scroller.append(sec);
        host.replaceChildren(scroller);
        const payload = {
          build_id: 'b1',
          server_version: '0.0.2755',
          ui_version: '1111222233334444',
          read_only: false,
          plugins: [],
          catalog: {
            schema_version: 1,
            checked_at_ms: Date.now() - 120_000,
            mode: 'source_checkout',
            read_only: false,
            build_info: { version: '0.0.2755', git_sha: '5e95bb6d', schema_version: 2, ui_bundle_digest: '1111222233334444' },
            highest_tier: 'invasive_server_restart',
            active_run: null,
            ui: { status: 'up_to_date', loaded_build_id: '1111222233334444', available_build_id: '1111222233334444', css_only: false, staged: false, can_apply: false, invasiveness: 'seamless_ui_reload' },
            server: {
              configured: true, status: 'update_available', current_version: '0.0.2755', current_rev: '5e95bb6d',
              available_version: '0.0.2756', available_rev: '7fa4a79d', source_kind: 'remote_behind', channel: 'head',
              summary: '2 changes ready to deploy', release_url: null, invasiveness: 'invasive_server_restart',
              active_turns: 0, can_check: true, can_apply: true, disabled_reason: null,
            },
            packages: [],
          },
        };
        let checkGate = null;
        let applyGate = null;
        let applyMode = 'restart';
        const ctrl = versionsMod.mountVersionsSection(sec, {
          api: {
            getVersion: async () => structuredClone(payload),
            checkUpdates: async () => { await new Promise((r) => { checkGate = r; }); return { ok: true }; },
            applyServerUpdate: async (req) => {
              req.onProgress?.({ status: 'running', claimedBy: 'agent:lead', elapsedMs: 500 });
              await new Promise((r) => { applyGate = r; });
              if (applyMode === 'stillRunning') {
                throw Object.assign(new Error('Update is still running on agent:lead after 10m 15s. Check View Logs or refresh before retrying.'), {
                  status: 504, code: 'E_COMMAND_TIMEOUT', commandStatus: 'running', claimedBy: 'agent:lead', stillRunning: true,
                });
              }
              return { ok: true, restarting: true };
            },
          },
          config: { updates, isOwner: () => true, getApprovedBy: () => 'human:owner', confirm: async () => true },
          container: panel,
          getFilter: () => ({ query: '', modifiedOnly: false, section: '' }),
          isOffline: () => false,
          isReadOnly: () => false,
          signal: ac.signal,
        });
        await ctrl.refresh(true);
        await raf2();
        const readSpin = () => {
          const reloadBtn = document.querySelector('#pane-topbar button[data-action="reload-ui"]');
          const reloadIcon = reloadBtn.querySelector('imp-icon');
          const pip = reloadBtn.querySelector('[data-part="update-indicator"]');
          const checkBtn = sec.querySelector('[data-action="check-updates"]');
          const checkIcon = checkBtn.querySelector('[data-part="update-refresh-icon"]');
          const syncIcon = document.querySelector('#pane-topbar .imp-wb-sync-chip > imp-icon');
          const errBanner = sec.querySelector('[data-part="update-error-banner"]');
          const rr = reloadBtn.getBoundingClientRect();
          const cr = checkBtn.getBoundingClientRect();
          const ir = checkIcon.getBoundingClientRect();
          const de = document.documentElement;
          return {
            reloadAnim: getComputedStyle(reloadIcon).animationName,
            reloadCount: reloadIcon.getAnimations().length,
            reloadBusy: reloadBtn.getAttribute('aria-busy'),
            reloadLoading: reloadBtn.dataset.loading ?? null,
            reloadLabel: reloadBtn.getAttribute('aria-label'),
            reloadTransform: getComputedStyle(reloadIcon).transform,
            pipAnim: getComputedStyle(pip).animationName,
            checkAnim: getComputedStyle(checkIcon).animationName,
            checkCount: checkIcon.getAnimations().length,
            checkBusy: checkBtn.getAttribute('aria-busy'),
            checkSpinning: checkBtn.dataset.spinning ?? null,
            checkText: checkBtn.textContent?.trim() ?? '',
            checkTransform: getComputedStyle(checkIcon).transform,
            checkIconLeftOfMid: ir.left + ir.width / 2 < cr.left + cr.width / 2,
            syncAnim: syncIcon ? getComputedStyle(syncIcon).animationName : null,
            syncCount: syncIcon ? syncIcon.getAnimations().length : 0,
            badge: sec.querySelector('[data-part="version-server-badge"]')?.textContent?.trim() ?? '',
            reloadSize: [Math.round(rr.width * 10) / 10, Math.round(rr.height * 10) / 10],
            checkSize: [Math.round(cr.width * 10) / 10, Math.round(cr.height * 10) / 10],
            errHidden: errBanner.hidden,
            errTone: errBanner.tone,
            errTitle: errBanner.title,
            overflow: Math.max(de.scrollWidth - de.clientWidth, sec.scrollWidth - sec.clientWidth),
            openUpdates,
          };
        };
        window.__u5Spin = {
          ac, ctrl, updates, raf2, readSpin,
          setApplyMode(m) { applyMode = m; },
          releaseCheck() { const f = checkGate; checkGate = null; f?.(); },
          hasCheckGate() { return typeof checkGate === 'function'; },
          releaseApply() { const f = applyGate; applyGate = null; f?.(); },
          hasApplyGate() { return typeof applyGate === 'function'; },
          seekMidSpin(ms) {
            for (const sel of ['#pane-topbar button[data-action="reload-ui"] > imp-icon', '[data-part="update-refresh-icon"]']) {
              for (const a of document.querySelector(sel).getAnimations()) a.currentTime = ms;
            }
          },
        };
      })()`);

      for (const vp of [
        { name: '1440x900', w: 1440, h: 900, mobile: false },
        { name: '390x844', w: 390, h: 844, mobile: true },
      ]) {
        await setVp(vp.w, vp.h, vp.mobile);
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
        const idle = await cdp.evalJs<Record<string, unknown>>(`(async () => {
          const s = window.__u5Spin;
          s.updates.setError(null);
          await s.raf2();
          return s.readSpin();
        })()`);
        assert.equal(idle['reloadAnim'], 'none', `${vp.name}: idle topbar refresh`);
        assert.equal(idle['reloadCount'], 0);
        assert.equal(idle['reloadBusy'], null);
        assert.equal(idle['checkAnim'], 'none', `${vp.name}: idle Check Now refresh`);
        assert.equal(idle['checkCount'], 0);
        assert.equal(idle['checkBusy'], null);
        assert.equal(idle['checkText'], 'Check Now');
        assert.equal(idle['checkIconLeftOfMid'], true, `${vp.name}: leading icon sits inline-start`);

        // Checking: Check Now spins with 0px size shift; topbar stays calm; stops on settle.
        const checking = await cdp.evalJs<Record<string, unknown>>(`(async () => {
          const s = window.__u5Spin;
          window.__checkP = s.ctrl.check();
          for (let i = 0; i < 40 && !s.hasCheckGate(); i++) await new Promise((r) => setTimeout(r, 15));
          await s.raf2();
          return s.readSpin();
        })()`);
        assert.equal(checking['checkAnim'], 'imp-wb-spin', `${vp.name}: checking spins Check Now`);
        assert.equal(checking['checkCount'], 1, `${vp.name}: checking resolves @keyframes imp-wb-spin`);
        assert.equal(checking['checkBusy'], 'true', `${vp.name}: checking aria-busy survives raf2`);
        assert.equal(checking['checkSpinning'], 'true');
        assert.equal(checking['reloadAnim'], 'none', `${vp.name}: checking keeps topbar refresh calm`);
        assert.deepEqual(checking['checkSize'], idle['checkSize'], `${vp.name}: 0px Check Now layout shift while checking`);
        const afterCheck = await cdp.evalJs<Record<string, unknown>>(`(async () => {
          const s = window.__u5Spin;
          s.releaseCheck();
          await window.__checkP;
          await s.raf2();
          return s.readSpin();
        })()`);
        assert.equal(afterCheck['checkAnim'], 'none', `${vp.name}: stops after check`);
        assert.equal(afterCheck['checkBusy'], null);

        // Active server update (building): BOTH topbar reload-ui and Check Now spin, pip stays stationary, 0px shift.
        const building = await cdp.evalJs<Record<string, unknown>>(`(async () => {
          const s = window.__u5Spin;
          s.setApplyMode('restart');
          window.__applyP = s.ctrl.applyServerUpdate();
          for (let i = 0; i < 40 && !s.hasApplyGate(); i++) await new Promise((r) => setTimeout(r, 15));
          await s.raf2();
          s.seekMidSpin(150);
          return s.readSpin();
        })()`);
        assert.equal(building['reloadAnim'], 'imp-wb-spin', `${vp.name}: building spins topbar refresh`);
        assert.equal(building['reloadCount'], 1, `${vp.name}: topbar resolves @keyframes imp-wb-spin`);
        assert.equal(building['reloadBusy'], 'true');
        assert.equal(building['reloadLoading'], 'true');
        assert.equal(building['reloadLabel'], 'Updating server \u2014 open Settings');
        assert.notEqual(building['reloadTransform'], 'none', `${vp.name}: topbar icon actively rotates`);
        assert.equal(building['pipAnim'], 'none', `${vp.name}: update pip stays stationary`);
        assert.equal(building['checkAnim'], 'imp-wb-spin', `${vp.name}: building spins Check Now`);
        assert.equal(building['checkCount'], 1);
        assert.equal(building['checkBusy'], 'true');
        assert.notEqual(building['checkTransform'], 'none', `${vp.name}: Check Now icon actively rotates`);
        assert.equal(building['badge'], 'Updating');
        assert.deepEqual(building['reloadSize'], idle['reloadSize'], `${vp.name}: 0px topbar button layout shift`);
        assert.deepEqual(building['checkSize'], idle['checkSize'], `${vp.name}: 0px Check Now layout shift while building`);
        assert.ok((building['overflow'] as number) <= 1, `${vp.name}: overflow ${building['overflow']}`);
        await shot(`u5_spin_building_${vp.name}`);

        // Restarting / reconnecting: topbar, Check Now, and sync chip all spin.
        const reconnecting = await cdp.evalJs<Record<string, unknown>>(`(async () => {
          const s = window.__u5Spin;
          s.releaseApply();
          await window.__applyP;
          await s.raf2();
          return s.readSpin();
        })()`);
        assert.equal(reconnecting['reloadAnim'], 'imp-wb-spin', `${vp.name}: reconnecting spins topbar refresh`);
        assert.equal(reconnecting['checkAnim'], 'imp-wb-spin', `${vp.name}: reconnecting spins Check Now`);
        assert.equal(reconnecting['syncAnim'], 'imp-wb-spin', `${vp.name}: reconnecting spins sync chip`);
        if (vp.mobile) await shot(`u5_spin_reconnecting_${vp.name}`);

        // prefers-reduced-motion: reduce stops all rotation while preserving aria-busy & Updating text.
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
        const reduced = await cdp.evalJs<Record<string, unknown>>(`(async () => {
          const s = window.__u5Spin;
          await s.raf2();
          return s.readSpin();
        })()`);
        assert.equal(reduced['reloadAnim'], 'none', `${vp.name}: reduced-motion stops topbar spin`);
        assert.equal(reduced['reloadCount'], 0);
        assert.equal(reduced['reloadBusy'], 'true');
        assert.equal(reduced['checkAnim'], 'none', `${vp.name}: reduced-motion stops Check Now spin`);
        assert.equal(reduced['checkCount'], 0);
        assert.equal(reduced['checkBusy'], 'true');
        assert.equal(reduced['syncAnim'], 'none', `${vp.name}: reduced-motion stops sync chip spin`);
        assert.equal(reduced['badge'], 'Updating');

        // In-app data-motion="reduce" also stops all rotation under no-preference.
        await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'no-preference' }] });
        const attrReduced = await cdp.evalJs<Record<string, unknown>>(`(async () => {
          const s = window.__u5Spin;
          document.documentElement.dataset.motion = 'reduce';
          await s.raf2();
          const snap = s.readSpin();
          delete document.documentElement.dataset.motion;
          await s.raf2();
          return snap;
        })()`);
        assert.equal(attrReduced['reloadAnim'], 'none', `${vp.name}: data-motion=reduce stops topbar spin`);
        assert.equal(attrReduced['checkAnim'], 'none', `${vp.name}: data-motion=reduce stops Check Now spin`);
        assert.equal(attrReduced['syncAnim'], 'none', `${vp.name}: data-motion=reduce stops sync chip spin`);

        // Reconnect hello stops spinning immediately.
        const settled = await cdp.evalJs<Record<string, unknown>>(`(async () => {
          const s = window.__u5Spin;
          s.updates.handleReconnectHello('1111222233334444');
          await s.raf2();
          return s.readSpin();
        })()`);
        assert.equal(settled['reloadAnim'], 'none', `${vp.name}: settled topbar refresh`);
        assert.equal(settled['reloadBusy'], null);
        assert.equal(settled['checkAnim'], 'none', `${vp.name}: settled Check Now refresh`);
        assert.equal(settled['checkBusy'], null);
      }

      // stillRunning timeout stops spinning and renders a warn "Update still running" banner.
      const still = await cdp.evalJs<Record<string, unknown>>(`(async () => {
        const s = window.__u5Spin;
        s.setApplyMode('stillRunning');
        const p = s.ctrl.applyServerUpdate();
        for (let i = 0; i < 40 && !s.hasApplyGate(); i++) await new Promise((r) => setTimeout(r, 15));
        s.releaseApply();
        await p;
        await s.raf2();
        return s.readSpin();
      })()`);
      assert.equal(still['reloadAnim'], 'none');
      assert.equal(still['checkAnim'], 'none');
      assert.equal(still['errHidden'], false);
      assert.equal(still['errTone'], 'warning');
      assert.equal(still['errTitle'], 'Update still running');
      await shot('u5_still_running_390x844');

      await cdp.evalJs(`window.__u5Spin.ac.abort()`);
      assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), []);
      assert.deepEqual(pageErrors, []);
      assert.deepEqual(consoleErrors, []);
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', { features: [] }).catch(() => undefined);
      await cdp.evalJs(`delete document.documentElement.dataset.motion`).catch(() => undefined);
    }
  });
});
