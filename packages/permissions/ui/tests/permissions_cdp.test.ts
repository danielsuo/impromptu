// packages/permissions/ui/tests/permissions_cdp.test.ts — Headless Chrome CDP
// suite for the `permissions@1` `[slots.ui]` package: verifies on-demand
// Workbench provider registration, inline Decision Card (What, Where, When)
// scope picker density/touch targets (390x844 & 1280x800), Allow -> Allow & save
// morph, lazy Settings -> Permissions rule-manager panel + CAS-guarded revoke,
// clean disposal, and zero horizontal overflow or runtime/HTTP errors.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { type Server, createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import {
  type CdpClient,
  connectCdp,
  findChromeBin,
  resolveTmpParent,
  stopChromeAndCleanProfile,
} from '../../../../clients/web/tests/craft_tier_a.ts';

const HERE = dirname(fileURLToPath(import.meta.url));
const PERM_UI_DIR = resolve(HERE, '..');
const PERM_DIST_DIR = join(PERM_UI_DIR, 'dist');
const REPO_ROOT = resolve(PERM_UI_DIR, '../../..');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const CHROME = findChromeBin();
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE_CDP ? 'headless Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;

const MANIFEST = JSON.parse(readFileSync(join(UI_DIR, 'dist', 'asset_manifest.json'), 'utf8')) as {
  readonly asset_manifest_hash: string;
  readonly assets: Record<string, unknown>;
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
  const uiBase = `${origin}/assets/${MH}/ui`;
  const imports: Record<string, string> = {
    '@imp/theme': `${uiBase}/theme/index.js`,
    '@imp/theme/': `${uiBase}/theme/`,
    '@imp/core/': `${uiBase}/core/`,
    '@imp/components/': `${uiBase}/components/`,
    '@plugin/permissions/': `${origin}/plugin-assets/permissions/`,
  };
  for (const key of Object.keys(MANIFEST.assets)) {
    if ((key.startsWith('ui/core/') || key.startsWith('ui/components/')) && key.endsWith('.js')) {
      const rel = key.slice(3);
      const url = `${uiBase}/${rel}`;
      imports[`@imp/${rel}`] = url;
      imports[`@imp/${rel.slice(0, -3)}`] = url;
    }
  }
  const compCss = ['button.css', 'decision_card.css', 'icon.css', 'select.css']
    .map((c) => `  <link rel="stylesheet" href="${uiBase}/components/${c}">`)
    .join('\n');
  const importMap = JSON.stringify({ imports }).replace(/</g, '\\u003c');
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-contrast="normal" data-motion="reduce" dir="ltr">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Permissions UI CDP</title>
  <link rel="icon" href="data:,">
  <link rel="stylesheet" href="${uiBase}/theme.css">
  <link rel="stylesheet" href="${uiBase}/boot.css">
${compCss}
  <link rel="stylesheet" href="${origin}/plugin-assets/permissions/permissions.css">
  <script type="importmap">${importMap}</script>
  <style>
    html, body { margin: 0; padding: 0; background: var(--imp-surface-1); color: var(--imp-fg); font-family: var(--imp-font-sans); }
    #stage { display: flex; flex-direction: column; gap: var(--imp-space-3); padding: var(--imp-space-3); max-inline-size: 48rem; box-sizing: border-box; }
    #card-actions { display: flex; flex-wrap: wrap; align-items: center; gap: var(--imp-space-1); min-inline-size: 0; }
  </style>
</head>
<body>
  <main id="stage">
    <div id="card-host"></div>
    <div id="settings-host"></div>
  </main>
  <script>
    window.__permErrors = [];
    window.addEventListener('error', (e) => window.__permErrors.push(String(e.message || e.error || 'error')));
    window.addEventListener('unhandledrejection', (e) => window.__permErrors.push(String(e.reason || 'rejection')));
  </script>
</body>
</html>`;
}

describe('packages/permissions/ui headless Chrome CDP', { skip: SKIP }, () => {
  let srv: Server | undefined;
  let origin = '';
  let chr: ChildProcess | undefined;
  let tmpDir = '';
  let cdp: CdpClient | undefined;
  const httpErrors: string[] = [];

  const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp!.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp!.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
    await cdp!.eval(`(async () => {
      window.dispatchEvent(new Event('resize'));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (u === '/') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(buildHtml(origin));
        return;
      }
      let fp: string | null = null;
      if (u.startsWith(`/assets/${MH}/`)) {
        fp = resolveUiAsset(u.slice(`/assets/${MH}/`.length));
      } else if (u.startsWith('/plugin-assets/permissions/')) {
        const rel = u.slice('/plugin-assets/permissions/'.length);
        const base = rel.endsWith('.css') ? PERM_UI_DIR : PERM_DIST_DIR;
        const cand = resolve(base, rel);
        if (cand.startsWith(`${base}/`) && existsSync(cand)) fp = cand;
      }
      if (!fp) {
        httpErrors.push(`404 ${u}`);
        res.writeHead(404);
        res.end('not found');
        return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(fp)] ?? 'application/octet-stream' });
      res.end(readFileSync(fp));
    });
    await new Promise<void>((r) => srv!.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-permissions-cdp-'));
    chr = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--no-first-run', `--user-data-dir=${tmpDir}`, '--remote-debugging-port=0', 'about:blank'],
      { stdio: ['ignore', 'ignore', 'pipe'] },
    );
    const proc = chr;
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 15_000);
      proc.once('error', (err) => { clearTimeout(t); rej(err); });
      proc.once('exit', (code, sig) => { clearTimeout(t); rej(new Error(`Chrome exited early (${code ?? sig}): ${buf}`)); });
      proc.stderr?.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = /DevTools listening on (ws:\/\/[^\s]+)/.exec(buf);
        if (m?.[1]) { clearTimeout(t); res(m[1]); }
      });
    });
    const list = (await (await fetch(`http://127.0.0.1:${new URL(wsUrl).port}/json/list`)).json()) as Array<{
      type?: string;
      webSocketDebuggerUrl?: string;
    }>;
    const pageWs = list.find((x) => x.type === 'page')?.webSocketDebuggerUrl;
    assert.ok(pageWs, 'Chrome page WS URL missing');
    cdp = await connectCdp(pageWs);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable')]);
    await cdp.send('Page.navigate', { url: `${origin}/` });
    await cdp.eval(`(async () => {
      const end = Date.now() + 8000;
      while (Date.now() < end && !document.getElementById('stage')) await new Promise((r) => setTimeout(r, 20));
    })()`);
  });

  after(async () => {
    try { cdp?.close(); } catch { /* ignore */ }
    await stopChromeAndCleanProfile(chr, tmpDir);
    if (srv) await new Promise<void>((r) => srv!.close(() => r()));
  });

  it('mounts compact scope picker and Settings Permissions panel cleanly at 390x844 and 1280x800', async () => {
    await setVp(390, 844, true);
    const setup = await cdp!.eval<{
      readonly registered: boolean;
      readonly chromeLen: number;
      readonly initialAllow: string;
      readonly hasAllowSession: boolean;
      readonly expandedAllow: string;
      readonly submitted: ReadonlyArray<unknown>;
      readonly ruleOk: boolean;
      readonly ruleWhat: string | null;
      readonly blockKinds: readonly string[];
      readonly readsBeforeOpen: number;
      readonly readsAfterOpen: number;
      readonly rowCount: number;
      readonly summaryText: string;
      readonly mobOptH: number;
      readonly mobOptW: number;
      readonly mobOptPaintedH: number;
      readonly mobScopeH: number;
      readonly mobOverflowX: number;
    }>(`(async () => {
      await import('@imp/components/button.js');
      await import('@imp/components/icon.js');
      await import('@imp/components/select.js');
      const dc = await import('@imp/components/decision_card.js');
      const perm = await import('@plugin/permissions/index.js');

      let chromeLen = -1;
      const disposePlugin = perm.registerWorkbenchPlugin({
        document,
        registerPlugin: (c) => { chromeLen = (c.chrome ?? []).length; return () => {}; },
      });
      const provider = dc.getPermissionsUiProvider(document);
      if (!provider) throw new Error('provider missing after registerWorkbenchPlugin');

      const ac = new AbortController();
      const card = document.createElement('imp-decision-card');
      card.kind = 'approval';
      const actionsEl = document.createElement('div');
      actionsEl.id = 'card-actions';
      card.appendChild(actionsEl);
      document.getElementById('card-host').appendChild(card);

      const prompt = {
        tool: 'bash',
        command: 'cargo test',
        rawCommand: 'cargo test',
        workspace: '/tmp/work/impromptu',
        channel: 'main',
        threadId: 'th-1',
        sessionId: 's-1',
        kind: 'approval',
        actions: [
          { key: 'a', label: 'Allow', pendingLabel: 'Allowing…', variant: 'primary', actionAttr: 'allow-once', optionId: 'allow_once' },
          { key: 's', label: 'Allow for session', pendingLabel: 'Allowing…', variant: 'secondary', actionAttr: 'allow-session', optionId: 'allow_session' },
          { key: 'd', label: 'Deny', pendingLabel: 'Denying…', variant: 'ghost', actionAttr: 'deny', optionId: 'deny' },
        ],
      };
      const submitted = [];
      let host;
      const sync = () => provider.syncCardActions(document, ac.signal, host, null, false, (_p, a, _b, scope) => {
        submitted.push([a.actionAttr, scope ? { ...scope } : null]);
      });
      const picker = provider.createScopePicker(document, ac.signal, sync);
      card.appendChild(picker.panel);
      host = { root: card, actionsEl, picker, buttons: new Map(), actionsSig: '', prompt };
      sync();

      const allowBtn = actionsEl.querySelector('[data-action="allow-once"]');
      const initialAllow = (allowBtn?.textContent ?? '').trim();
      const hasAllowSession = actionsEl.querySelector('[data-action="allow-session"]') !== null;

      actionsEl.querySelector('[data-action="toggle-scope"]').click();
      picker.panel.querySelector('[data-scope-axis="what"][data-value="prefix"]').click();
      picker.panel.querySelector('[data-scope-axis="when"][data-value="session"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const expandedAllow = (allowBtn?.textContent ?? '').trim();
      allowBtn.click();

      const NOW = 1_798_800_000_000;
      const built = provider.buildRule(prompt, picker.selection(), NOW, 'op-cdp-1', 'human:alice');

      let version = 3;
      let reads = 0;
      let rules = built.ok && built.rule ? [{ ...built.rule, id: 'rule-cdp-1' }] : [];
      const commits = [];
      const api = provider.createRulesApi({
        readNode: async (id) => {
          reads += 1;
          return { result: { Node: { id, version, body: { schema_version: 1, default_policy: 'always_ask', rules } } } };
        },
        commit: async (payload) => {
          commits.push(payload);
          const nextBody = payload.ops[0]?.PutNode?.body ?? payload.ops[0]?.UpsertNode?.body;
          if (nextBody && Array.isArray(nextBody.rules)) rules = nextBody.rules;
          else rules = [];
          version += 1;
          return { ok: true, status: 200, data: { version } };
        },
      });
      const settingsHost = document.getElementById('settings-host');
      const panel = provider.mountSettingsPanel(settingsHost, {
        api,
        now: () => NOW,
        getConfiguredPolicy: () => 'always_ask',
        onCues: () => {},
        onLayout: () => {},
        signal: ac.signal,
      });
      panel.sync(false);
      const readsBeforeOpen = reads;
      panel.sync(true);
      const end = Date.now() + 3000;
      while (Date.now() < end && !settingsHost.querySelector('[data-part="permission-rule-row"]')) {
        await new Promise((r) => setTimeout(r, 15));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

      const opt = picker.panel.querySelector('.stp-sc-opt');
      const optRect = opt.getBoundingClientRect();
      const optCs = getComputedStyle(opt);
      const mobOptPaintedH = Math.round(optRect.height - parseFloat(optCs.borderTopWidth) - parseFloat(optCs.borderBottomWidth));
      window.__permState = { ac, disposePlugin, panel, commits, dc };

      return {
        registered: true,
        chromeLen,
        initialAllow,
        hasAllowSession,
        expandedAllow,
        submitted,
        ruleOk: built.ok && built.rule !== null,
        ruleWhat: built.ok && built.rule ? (built.rule.what[0]?.kind ?? null) : null,
        blockKinds: [perm.PERMISSIONS_SCOPE_BLOCK_KIND, perm.PERMISSIONS_SETTINGS_BLOCK_KIND],
        readsBeforeOpen,
        readsAfterOpen: reads,
        rowCount: settingsHost.querySelectorAll('[data-part="permission-rule-row"]').length,
        summaryText: (settingsHost.querySelector('[data-part="permission-rule-summary"]')?.textContent ?? '').trim(),
        mobOptH: Math.round(optRect.height),
        mobOptW: Math.round(optRect.width),
        mobOptPaintedH,
        mobScopeH: Math.round(picker.panel.getBoundingClientRect().height),
        mobOverflowX: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
      };
    })()`);

    assert.equal(setup.registered, true);
    assert.equal(setup.chromeLen, 0, 'permissions contributes zero primary-nav chrome slots');
    assert.equal(setup.initialAllow, 'Allow');
    assert.equal(setup.hasAllowSession, false);
    assert.equal(setup.expandedAllow, 'Allow & save');
    assert.equal(setup.submitted.length, 1);
    assert.equal(setup.ruleOk, true);
    assert.equal(setup.ruleWhat, 'shell_prefix');
    assert.deepEqual(setup.blockKinds, ['permissions.scope', 'permissions.settings']);
    assert.equal(setup.readsBeforeOpen, 0, 'Settings Permissions stays lazy until opened');
    assert.equal(setup.readsAfterOpen, 1);
    assert.equal(setup.rowCount, 1);
    assert.match(setup.summaryText, /cargo/);
    assert.ok(setup.mobOptH >= 44 && setup.mobOptW >= 44, `expected >=44x44 mobile hit target, got ${setup.mobOptW}x${setup.mobOptH}`);
    assert.ok(setup.mobOptPaintedH <= 32, `expected compact painted mobile chip height, got ${setup.mobOptPaintedH}px`);
    assert.ok(setup.mobScopeH <= 180, `expected compact mobile scope drawer, got ${setup.mobScopeH}px`);
    assert.equal(setup.mobOverflowX, 0, 'zero mobile horizontal overflow');

    await setVp(1280, 800, false);
    const desktop = await cdp!.eval<{
      readonly dskScopeH: number;
      readonly dskOverflowX: number;
      readonly commitCount: number;
      readonly hasPrecondition: boolean;
      readonly rowsAfterRevoke: number;
      readonly emptyVisible: boolean;
      readonly providerAfterDispose: boolean;
      readonly errors: readonly string[];
    }>(`(async () => {
      const scope = document.querySelector('.stp-sc');
      const dskScopeH = Math.round(scope.getBoundingClientRect().height);
      const dskOverflowX = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);

      const settingsHost = document.getElementById('settings-host');
      settingsHost.querySelector('[data-action="revoke-permission-rule"]').click();
      const end = Date.now() + 3000;
      while (Date.now() < end && settingsHost.querySelector('[data-part="permission-rule-row"]')) {
        await new Promise((r) => setTimeout(r, 15));
      }
      const { ac, disposePlugin, panel, commits, dc } = window.__permState;
      const rowsAfterRevoke = settingsHost.querySelectorAll('[data-part="permission-rule-row"]').length;
      const emptyVisible = !settingsHost.querySelector('[data-part="permissions-empty"]').hidden;
      panel.dispose();
      ac.abort();
      disposePlugin();
      return {
        dskScopeH,
        dskOverflowX,
        commitCount: commits.length,
        hasPrecondition: Array.isArray(commits[0]?.preconditions) && commits[0].preconditions.length === 1,
        rowsAfterRevoke,
        emptyVisible,
        providerAfterDispose: dc.getPermissionsUiProvider(document) !== null,
        errors: window.__permErrors,
      };
    })()`);

    assert.ok(desktop.dskScopeH <= 90, `expected compact desktop scope drawer, got ${desktop.dskScopeH}px`);
    assert.equal(desktop.dskOverflowX, 0, 'zero desktop horizontal overflow');
    assert.equal(desktop.commitCount, 1);
    assert.equal(desktop.hasPrecondition, true);
    assert.equal(desktop.rowsAfterRevoke, 0);
    assert.equal(desktop.emptyVisible, true);
    assert.equal(desktop.providerAfterDispose, false);
    assert.deepEqual(desktop.errors, []);
    assert.deepEqual(httpErrors, []);
  });
});
