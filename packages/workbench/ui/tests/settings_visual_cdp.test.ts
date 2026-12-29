// Permanent 5-viewport headless-Chrome CDP visual & layout gate for Workbench Settings
// (375x812, 443x862, 768x1024, 1024x768 coarse/fine, 1440x900 + 767/768 seam + 600px split-pane)
// across terminal-one-dark dark, default light/dark, dir="rtl", data-contrast="more", and forced-colors.
// Covers all 7 custom L1 sections (incl. Cloud & Migration & Path C callback), all 9 schema controls,
// banners, Raw TOML/QR dialogs, 5 states, and adjacent approval/nav-customize surfaces (F1..F27).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { inflateSync } from 'node:zlib';

import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';
import {
  auditFocusVisible,
  auditForcedColorsPaddingBox,
  auditLayoutDensity,
  DENSITY_BUDGETS,
  type DensityCdpEval,
} from '../../../../ui/tests/density_audit.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'ui');
const WB_UI_DIR = join(REPO_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOT_DIR = process.env['IMP_SHOTS_DIR']?.trim() || process.env['IMP_SAVE_SCREENSHOTS']?.trim() || '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;
const NONCE = 'imp-cdp-nonce-settings-visual';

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
html, body { margin: 0; inline-size: 100%; block-size: 100dvh; overflow: hidden; }
#shell-frame { display: flex; flex-direction: column; inline-size: 100%; block-size: 100dvh; overflow: hidden; }
#mock-topbar { flex: 0 0 53px; block-size: 53px; background: var(--imp-surface-1); border-block-end: 1px solid var(--imp-border-subtle); display: flex; align-items: center; padding-inline: var(--imp-space-3); box-sizing: border-box; font-size: var(--imp-fs-sm); font-weight: var(--imp-fw-semibold); color: var(--imp-fg); }
#mock-topbar[hidden], #mock-bottombar[hidden] { display: none; }
#host { flex: 1 1 0; min-block-size: 0; inline-size: 100%; overflow: hidden; }
#mock-bottombar { flex: 0 0 66px; block-size: 66px; background: var(--imp-surface-1); border-block-start: 1px solid var(--imp-border-subtle); box-sizing: border-box; }
</style>
<script type="importmap" nonce="${NONCE}">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="shell-frame">
  <header id="mock-topbar">Settings</header>
  <div id="host"></div>
  <footer id="mock-bottombar"></footer>
</div>
<script type="module" nonce="${NONCE}">
import { signal } from '@imp/core/reactive.js';
import { createImpClient } from '@imp/core/host/client.js';
import * as themeMod from '@imp/theme';
import * as settingsMod from '@plugin/workbench/settings.js';
import * as spacesMod from '@plugin/workbench/spaces_settings.js';
import * as versionsMod from '@plugin/workbench/versions.js';
import * as providersMod from '@plugin/workbench/provider_onboarding.js';
import * as cloudMod from '@plugin/workbench/cloud_launcher.js';
import * as approvalsMod from '@plugin/workbench/approvals.js';
import * as bottombarMod from '@plugin/workbench/bottombar.js';
import * as pagesMod from '@plugin/workbench/pages.js';
window.__cspViolations = [];
document.addEventListener('securitypolicyviolation', (e) => {
  window.__cspViolations.push(e.violatedDirective + ':' + e.blockedURI);
});
window.__mod = {
  signal,
  createImpClient,
  themeMod,
  settingsMod,
  spacesMod,
  versionsMod,
  providersMod,
  cloudMod,
  approvalsMod,
  bottombarMod,
  pagesMod,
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

interface VisualSweepMetrics {
  readonly coarseMatch: boolean;
  readonly overflowDoc: number;
  readonly overflowPage: number;
  readonly sectionOverflows: readonly string[];
  readonly hiddenLeaks: readonly string[];
  readonly clippedPlaceholders: readonly string[];
  readonly formTightGaps: readonly string[];
  readonly formPanelsChecked: readonly string[];
  readonly logoTightGaps: readonly string[];
  readonly logoControlsChecked: number;
  readonly primaryCountsByPanel: Readonly<Record<string, number>>;
  readonly disabledSwitchHitsExempted: number;
  readonly enabledSwitchCount: number;
  readonly enabledSwitchMinHit: { readonly w: number; readonly h: number } | null;
  readonly chipRemoveCount: number;
  readonly legacyChipRemoveCount: number;
  readonly maxBadgeHeight: number;
  readonly minFontPx: number;
  readonly repeatingRowMax: Readonly<Record<string, number>>;
  readonly settingRowMax: number;
  readonly headerPathText: string;
  readonly headerPathLtr: boolean;
  readonly headerPathBidi: string;
  readonly overrideCaptionHidden: boolean;
  readonly modifiedBtnText: string;
  readonly l1DiscModSum: number;
  readonly oneDarkPaletteTag: string;
  readonly contentRatio: number;
  readonly hydratedCustomSections: readonly string[];
  readonly hydratedControls: readonly string[];
  readonly deferredChunksRemaining: number;
  readonly zeroFieldSections: number;
  readonly configNoticesVisible: boolean;
  readonly noticeWarnings: ReadonlyArray<{ readonly code: string; readonly msg: string }>;
  readonly spacesInviteBorders: readonly number[];
  readonly recordMapAddLinesChecked: number;
  readonly recordMapMismatchedWidths: number;
  readonly recordMapRowsChecked: number;
  readonly recordMapAlignmentDeltas: readonly string[];
  readonly disabledRecordMapSpanOk: boolean;
}

interface ContrastSample {
  readonly label: string;
  readonly opacity: string;
  readonly ratio: number;
}

describe('Settings 5-Viewport Visual CDP Gate (F1..F27 + Cloud C6 + Path C)', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  let densityCdp: DensityCdpEval;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const httpErrors: string[] = [];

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
      httpErrors.push(`404 ${u}`);
      res.writeHead(404);
      res.end('not found');
    });
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-settings-visual-cdp-'));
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
    densityCdp = { eval: evalJs, send };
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

  async function setVp(opts: {
    readonly width: number;
    readonly height: number;
    readonly coarse: boolean;
    readonly dpr?: number;
    readonly theme?: 'terminal-one-dark' | 'default';
    readonly colorScheme?: 'dark' | 'light';
    readonly dir?: 'ltr' | 'rtl';
    readonly contrast?: 'normal' | 'more';
    readonly hostWidthPx?: number;
    readonly showShellChrome?: boolean;
  }): Promise<void> {
    const dpr = opts.dpr ?? (opts.coarse ? 2 : 1);
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: opts.width,
      height: opts.height,
      deviceScaleFactor: dpr,
      mobile: opts.coarse,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: opts.coarse });
    const theme = opts.theme ?? 'terminal-one-dark';
    const scheme = opts.colorScheme ?? 'dark';
    const dir = opts.dir ?? 'ltr';
    const contrast = opts.contrast ?? 'normal';
    const hostW = opts.hostWidthPx ?? 0;
    const chrome = opts.showShellChrome ?? true;
    await cdp.evalJs(`(async () => {
      const { themeMod } = window.__mod;
      themeMod.setTheme({ theme: ${JSON.stringify(theme)} }, { persist: false });
      themeMod.setUserPrefs({ theme: ${JSON.stringify(theme)}, colorScheme: ${JSON.stringify(scheme)} });
      document.documentElement.dataset.contrast = ${JSON.stringify(contrast)};
      document.documentElement.dir = ${JSON.stringify(dir)};
      const tb = document.getElementById('mock-topbar');
      const bb = document.getElementById('mock-bottombar');
      if (tb) tb.hidden = ${!chrome};
      if (bb) bb.hidden = ${!chrome || !opts.coarse};
      const host = document.getElementById('host');
      if (host) {
        if (${hostW} > 0) host.style.inlineSize = ${JSON.stringify(hostW > 0 ? `${hostW}px` : '')};
        else host.style.removeProperty('inline-size');
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  }

  async function saveShot(name: string): Promise<void> {
    if (!SHOT_DIR) return;
    await cdp.evalJs(`(async () => {
      document.querySelectorAll('imp-toast').forEach((t) => t.remove());
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(SHOT_DIR, `${name}.png`), Buffer.from(String(shot['data']), 'base64'));
  }

  async function waitDialogSettled(selector: string): Promise<{ opacity: string; bg: string }> {
    return cdp.evalJs<{ opacity: string; bg: string }>(`(async () => {
      const deadline = Date.now() + 2000;
      let surf = null;
      while (Date.now() < deadline) {
        const dlg = document.querySelector(${JSON.stringify(selector)});
        surf = dlg?.querySelector('.imp-dialog-surface') ?? dlg?.querySelector('[data-part="surface"]') ?? null;
        if (dlg && surf && dlg.dataset.state !== 'entering' && dlg.dataset.state !== 'exiting') {
          const anims = typeof surf.getAnimations === 'function' ? surf.getAnimations() : [];
          await Promise.all(anims.map((a) => a.finished.catch(() => undefined)));
          const cs = getComputedStyle(surf);
          if (parseFloat(cs.opacity) >= 0.99) {
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return { opacity: getComputedStyle(surf).opacity, bg: getComputedStyle(surf).backgroundColor };
          }
        }
        await new Promise((r) => setTimeout(r, 25));
      }
      const cs = surf ? getComputedStyle(surf) : null;
      return { opacity: cs ? cs.opacity : '0', bg: cs ? cs.backgroundColor : 'rgba(0, 0, 0, 0)' };
    })()`);
  }

  async function navigateFresh(): Promise<void> {
    await cdp.send('Page.navigate', { url: `${origin}/` });
    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      const ok = await cdp.evalJs<boolean>('Boolean(window.__ready)').catch(() => false);
      if (ok) return;
      await new Promise((r) => setTimeout(r, 25));
    }
    throw new Error(`Harness failed to become ready: ${pageErrors.join(' | ')}`);
  }

  async function mountFullSettings(opts: {
    readonly populatedSpaces?: boolean;
    readonly withCallbackChallenge?: boolean;
    readonly offline?: boolean;
    readonly emptyWorkbench?: boolean;
  } = {}): Promise<void> {
    const popSpaces = opts.populatedSpaces ?? true;
    const withCb = opts.withCallbackChallenge ?? true;
    const startOffline = opts.offline ?? false;
    const emptyWb = opts.emptyWorkbench ?? false;
    await cdp.evalJs(`(async () => {
      if (window.__svAc) window.__svAc.abort();
      const { signal, createImpClient, settingsMod, versionsMod, providersMod } = window.__mod;
      settingsMod.bindVersionsModule(versionsMod);
      const ac = new AbortController();
      window.__svAc = ac;
      const host = document.getElementById('host');
      host.replaceChildren();

      const mkField = (path, control, over = {}) => {
        const key = over.key ?? path.split('.').pop();
        const def = over.defaultValue !== undefined ? over.defaultValue
          : control === 'boolean' ? false
          : control === 'integer' || control === 'number' ? 10
          : control === 'enum' ? 'auto'
          : control === 'string_list' ? ['alpha']
          : control === 'record_map' ? { region: 'us-west' }
          : control === 'secret' ? null
          : 'sample';
        const schema = over.schema ?? (
          control === 'enum' ? { type: 'string', enum: ['auto', 'fast', 'strict'] }
          : control === 'string_list' ? { type: 'array', items: { type: 'string' } }
          : control === 'record_map' ? { type: 'object', additionalProperties: { type: 'string' } }
          : { type: control === 'secret' || control === 'chord' ? 'string' : control }
        );
        return {
          path,
          key,
          title: over.title ?? ('Setting ' + key),
          description: over.description ?? ('Controls ' + path + ' for this workbench.'),
          owner: over.owner ?? { kind: 'plugin', id: path.split('.')[0] },
          control,
          schema,
          defaultValue: def,
          ...(control === 'secret'
            ? { secretState: over.secretState ?? { configured: false, source: 'none' } }
            : { effectiveValue: over.effectiveValue !== undefined ? over.effectiveValue : def }),
          source: over.source ?? 'default',
          locked: over.locked ?? false,
          modified: over.modified ?? false,
          reload: over.reload ?? 'hot',
          pendingRestart: over.pendingRestart ?? false,
          door: 'two-way',
          ...(over.lockReason ? { lockReason: over.lockReason } : {}),
        };
      };

      const longChipPath = '/opt/impromptu/projects/workspace/packages/runtime/nested-directory/build/artifacts/release-output.toml';
      const longStringVal = '/opt/impromptu/share/workspaces/primary/toolchains/bin/runtime-host-executable';
      const snapVal = {
        file: {
          path: '/opt/impromptu/projects/nested/.config/impromptu/live_config.toml',
          exists: true,
          writable: true,
          baseHash: 'h-sv4',
          // Deliberately higher than actual modified fields (4) to verify F21 reconciliation & hidden F7 override-caption.
          overrideCount: 25,
        },
        pendingRestartKeys: ['ui.bind', 'ui.port'],
        allowRestart: true,
        unmodeledSections: ['spawn_limits', 'stack'],
        warnings: [
          {
            code: 'W_LEGACY_KEY',
            severity: 'warning',
            path: 'ui.legacy_mode',
            message: 'Legacy key ui.legacy_mode is ignored; use ui.theme instead.',
          },
          {
            code: 'W_LEGACY_KEY',
            severity: 'warning',
            path: 'ui.shortcuts.open_palette',
            message: 'W_LEGACY_KEY: legacy \\'ui.shortcuts.open_palette\\' maps to ui.shortcuts.plugins.workbench."workbench.omnibox.focus"',
          },
        ],
        sections: [
          {
            id: 'ui',
            category: 'appearance',
            title: 'Appearance',
            description: 'Theme, logo, and workbench display settings.',
            order: 0,
            fields: [
              mkField('ui.theme', 'enum', {
                title: 'Theme',
                owner: { kind: 'core', id: 'ui' },
                schema: { type: 'string', enum: ['terminal-one-dark', 'default', 'warm-paper'] },
                defaultValue: 'default',
                effectiveValue: 'terminal-one-dark',
                source: 'user',
                modified: true,
              }),
              mkField('ui.logo_fg', 'string', { title: 'Logo text', owner: { kind: 'core', id: 'ui' }, defaultValue: '#fafaf9' }),
              mkField('ui.logo_bg', 'string', { title: 'Logo background', owner: { kind: 'core', id: 'ui' }, defaultValue: '#18181b' }),
              mkField('ui.logo_accent', 'string', { title: 'Logo cursor', owner: { kind: 'core', id: 'ui' }, defaultValue: '#fafaf9' }),
              mkField('ui.compact', 'boolean', {
                title: 'Compact mode',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: false,
                effectiveValue: true,
                source: 'user',
                modified: true,
              }),
              mkField('ui.locked_flag', 'boolean', {
                title: 'CLI locked flag',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: false,
                effectiveValue: false,
                locked: true,
                lockReason: 'Pinned via CLI flag.',
              }),
              mkField('ui.bind', 'string', {
                title: 'Bind address',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: '127.0.0.1',
                effectiveValue: '0.0.0.0',
                source: 'user',
                modified: true,
                reload: 'restart',
                pendingRestart: true,
              }),
              mkField('ui.port', 'integer', {
                title: 'Port',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: 7700,
                effectiveValue: 7701,
                source: 'user',
                modified: true,
                reload: 'restart',
                pendingRestart: true,
              }),
              mkField('ui.scale', 'number', {
                title: 'Motion scale',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: 1.0,
              }),
              mkField('ui.allowed_paths', 'string_list', {
                title: 'Allowed workspace paths',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: [longChipPath, '/opt/impromptu/notes', 'docs/'],
              }),
              mkField('ui.env_vars', 'record_map', {
                title: 'Session environment map',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: { EDITOR: 'hx', LANG: 'en_US.UTF-8' },
              }),
              mkField('ui.locked_env_vars', 'record_map', {
                title: 'Pinned environment map',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: { IMP_ENV: 'prod', IMP_REGION: 'us-west-2' },
                locked: true,
                lockReason: 'Pinned via CLI flag.',
              }),
              mkField('ui.webhook_token', 'secret', {
                title: 'Webhook token',
                owner: { kind: 'core', id: 'ui' },
              }),
            ],
          },
          {
            id: 'ui.shortcuts',
            category: 'appearance',
            title: 'Keyboard Shortcuts',
            description: 'Customize key bindings.',
            order: 1,
            fields: [
              mkField('ui.shortcuts.preset', 'enum', { title: 'Preset', owner: { kind: 'core', id: 'ui' } }),
              mkField('ui.shortcuts.open_palette', 'chord', {
                title: 'Open palette',
                owner: { kind: 'core', id: 'ui' },
                defaultValue: 'Mod+K',
                effectiveValue: 'Mod+P',
                userValue: 'Mod+P',
                source: 'user',
                modified: true,
              }),
            ],
          },
          {
            id: 'general.core',
            category: 'general',
            title: 'General',
            description: 'Core workspace defaults.',
            order: 0,
            fields: [
              mkField('general.runtime_path', 'string', {
                title: 'Runtime binary path',
                owner: { kind: 'core', id: 'general' },
                defaultValue: longStringVal,
              }),
              mkField('general.auto_save', 'boolean', {
                title: 'Auto-save drafts',
                owner: { kind: 'core', id: 'general' },
                defaultValue: true,
              }),
            ],
          },
          {
            id: 'gemini',
            category: 'models',
            title: 'Gemini',
            description: 'Model provider defaults.',
            order: 0,
            fields: [
              mkField('gemini.max_tokens', 'integer', { title: 'Max output tokens', defaultValue: 8192 }),
            ],
          },
          {
            id: 'models.entries',
            category: 'models',
            title: 'Model Entries',
            description: 'TOML-edited dynamic model table.',
            order: 1,
            fields: [],
          },
          {
            id: 'swarm.core',
            category: 'swarm',
            title: 'Swarm',
            description: 'Multi-agent routing.',
            order: 0,
            fields: [
              mkField('swarm.parallel', 'boolean', { title: 'Parallel dispatch', defaultValue: true }),
            ],
          },
          {
            id: 'plugins.alpha',
            category: 'plugins',
            title: 'Alpha Helper',
            description: 'Zero-field plugin with enable toggle.',
            order: 0,
            enabledField: mkField('plugins.alpha.enabled', 'boolean', { title: 'Enabled', defaultValue: true }),
            fields: [],
          },
          {
            id: 'plugins.beta',
            category: 'plugins',
            title: 'Beta Runner',
            description: 'Plugin with configurable fields.',
            order: 1,
            enabledField: mkField('plugins.beta.enabled', 'boolean', { title: 'Enabled', defaultValue: true }),
            fields: [
              mkField('plugins.beta.timeout_secs', 'integer', { title: 'Timeout (s)', defaultValue: 30 }),
            ],
          },
        ],
      };

      const snap = signal(snapVal);
      const q = signal('');
      const modOnly = signal(false);
      const sec = signal('');
      const offlineSig = signal(${startOffline});
      const emptyWbSig = signal(${emptyWb});
      const pluginShortcutsSig = signal([
        {
          plugin: 'tasks',
          command: 'tasks.new',
          chord: 'Mod+Shift+n',
          title: 'New task',
          description: 'Create a new task.',
          firstParty: true,
        },
        {
          plugin: 'workbench',
          command: 'workbench.settings.open',
          chord: 'Mod+,',
          title: 'Open Settings',
          description: 'Open rolled-up Settings.',
          firstParty: true,
        },
      ]);

      const now = Date.now();
      const devicesList = [
        {
          device_id: 'dev_cur',
          label: 'Studio Workstation',
          platform: 'web',
          app_version: '0.0.2140',
          tailscale_login: 'alex@example.com',
          principal: 'human:owner',
          scopes: ['owner'],
          created_at_ms: now - 86_400_000,
          last_seen_ms: now - 60_000,
          refresh_expires_at_ms: now + 86_400_000 * 30,
          revoked_at_ms: null,
          revoke_reason: null,
          current: true,
        },
        {
          device_id: 'dev_phone',
          label: 'Alex Companion Phone',
          platform: 'ios',
          app_version: '1.2.4',
          tailscale_login: null,
          principal: 'human:owner',
          scopes: ['read_only'],
          created_at_ms: now - 43_200_000,
          last_seen_ms: now - 300_000,
          refresh_expires_at_ms: now + 86_400_000 * 14,
          revoked_at_ms: null,
          revoke_reason: null,
          current: false,
        },
        {
          device_id: 'dev_revoked',
          label: 'Previous Field Browser Tablet Device',
          platform: 'web',
          app_version: '0.0.2110',
          tailscale_login: null,
          principal: 'human:owner',
          scopes: ['owner'],
          created_at_ms: now - 86_400_000 * 10,
          last_seen_ms: now - 86_400_000 * 4,
          refresh_expires_at_ms: now + 86_400_000,
          revoked_at_ms: now - 86_400_000 * 2,
          revoke_reason: 'Replaced mobile device after hardware upgrade',
          current: false,
        },
      ];

      const jsonResp = (obj, status = 200) =>
        new Response(JSON.stringify(obj), { status, headers: { 'content-type': 'application/json' } });

      const client = createImpClient({
        fetch: async (input, init) => {
          const url = new URL(String(input), location.origin).pathname;
          const method = init?.method ?? 'GET';
          if (url === '/api/hello') {
            return jsonResp({
              ok: true,
              instance_id: 'inst_sv4',
              auth_modes: ['device_pair'],
              capabilities: ['auth.device_tokens', 'self_update'],
            });
          }
          if (url === '/api/version' && method === 'GET') {
            return jsonResp({
              build_id: '0.0.2140-1111222233334444',
              server_version: '0.0.2140',
              server_update: {
                configured: true,
                available: true,
                status: 'update_available',
                current_version: '0.0.2140',
                available_version: '0.0.2141',
                channel: 'stable',
                can_check: true,
                can_apply: true,
                release_notes_url: 'https://releases.example.com/v0.0.2141',
                last_rollback: {
                  from_version: '0.0.2139',
                  to_version: '0.0.2140',
                  reason: 'Health probe recovered cleanly',
                  at_ms: now - 7_200_000,
                },
              },
              ui_version: '1111222233334444',
              ui_build_id: '1111222233334444',
              asset_manifest_hash: '1111222233334444',
              read_only: false,
              plugins: [
                { name: 'alpha', label: 'Alpha Helper', enabled: true, source: 'config', version: '1.0.0', available_version: '1.1.0', update_available: true, status: 'update_available', registered: true },
                { name: 'beta', label: 'Beta Runner', enabled: true, source: 'builtin', version: '0.4.0', available_version: null, update_available: false, status: 'up_to_date', registered: true },
              ],
            });
          }
          if (url === '/api/auth/remote-access') {
            return jsonResp({
              ok: true,
              state: 'active',
              https_url: 'https://studio.tail1234.ts.net',
              public_url: 'https://studio.tail1234.ts.net',
              dns_name: 'studio.tail1234.ts.net',
              tailnet_name: 'tail1234.ts.net',
              device_auth: true,
              trusted_proxies_configured: true,
              allow_funnel: false,
              funnel_allow_paths: [],
              funnel_active: false,
              hints: ['Run imp setup tailscale on this host.'],
            });
          }
          if (url === '/api/auth/devices') {
            return jsonResp({ ok: true, devices: devicesList });
          }
          if (url === '/api/auth/pair/start' && method === 'POST') {
            const pairNow = Date.now();
            const pairBase = 'https://studio.tail1234.ts.net';
            const pairCode = 'K7M4-P9Q2';
            return jsonResp({
              ok: true,
              pairing_id: 'pair_sv4',
              code: pairCode,
              qr_code: pairCode,
              qr_uri: 'impromptu://pair?v=1&url=' + encodeURIComponent(pairBase) + '&code=' + pairCode + '&iid=inst_sv4',
              web_pair_url: pairBase + '/pair#code=' + pairCode,
              instance_id: 'inst_sv4',
              principal: 'human:owner',
              scopes: ['owner'],
              label: 'Phone',
              expires_in: 300,
              expires_at_ms: pairNow + 300_000,
            });
          }
          return jsonResp({ ok: true });
        },
      });

      const deviceApi = settingsMod.createHttpDeviceAuthApi(client);
      settingsMod.bindDeviceAuthClient(deviceApi.getHello, client);

      const providerReports = [
        {
          plugin: 'codex',
          enabled: true,
          default_enabled: false,
          is_harness_provider: true,
          has_setup: true,
          state: 'needs_auth',
          badge: 'Needs sign-in',
          summary: 'CLI login or API key available.',
          credential_mode: 'auto',
          effective_access: 'unconfigured',
          cli_access: {
            declared: true,
            authenticated: false,
            has_login: true,
            has_device_login: true,
            has_logout: true,
            device_auth_recommended: false,
            login_cmd: ['codex', 'auth', 'login'],
            docs_url: 'https://docs.example.com/codex',
          },
          api_access: {
            declared: true,
            configured: false,
            configured_keys: [],
            backends: [],
            has_stored_key: false,
            has_env_key: false,
            ungranted_shareable_keys: [],
            shareable_from: {},
          },
          secrets: [
            {
              key: 'OPENAI_API_KEY',
              label: 'OpenAI API key',
              optional: false,
              present: false,
              satisfied_by_auth: true,
              can_override: true,
              help_url: 'https://keys.example.com/openai',
              key_prefix: 'sk-',
              format_hint: 'Starts with sk- with no spaces.',
            },
          ],
          onboarding: {
            docs_url: 'https://docs.example.com/codex',
            freshness: { status: 'fresh', last_verified: '2026-12-27', age_days: 1, max_age_days: 90 },
            steps: [
              { kind: 'auth', title: 'Sign in with CLI', body: 'Authenticate via official CLI.' },
              { kind: 'secret', title: 'Or save an API key', body: 'Store a metered API key in your local vault.' },
            ],
          },
        },
        {
          plugin: 'claude',
          enabled: true,
          default_enabled: false,
          is_harness_provider: true,
          has_setup: true,
          state: 'ready',
          badge: 'Ready',
          summary: 'Signed in via CLI.',
          credential_mode: 'auto',
          effective_access: 'cli_login',
          cli_access: {
            declared: true,
            authenticated: true,
            has_login: true,
            has_device_login: false,
            has_logout: true,
            docs_url: 'https://docs.example.com/claude',
          },
          api_access: {
            declared: true,
            configured: false,
            configured_keys: [],
            backends: [],
            has_stored_key: false,
            has_env_key: false,
            ungranted_shareable_keys: [],
            shareable_from: {},
          },
          secrets: [],
          onboarding: {
            docs_url: 'https://docs.example.com/claude',
            freshness: { status: 'fresh', last_verified: '2026-12-27', age_days: 1, max_age_days: 90 },
            steps: [],
          },
        },
        {
          plugin: 'openai',
          enabled: false,
          default_enabled: false,
          is_harness_provider: true,
          has_setup: true,
          state: 'needs_secret',
          badge: 'Needs API key',
          summary: 'API key required when enabled.',
          secrets: [],
          onboarding: { steps: [] },
        },
      ];

      const mkAuthSess = (plugin) => ({
        session_id: 'auth_sv4',
        plugin,
        effective_action: 'login',
        state: 'awaiting_callback',
        started_at_ms: now - 1000,
        updated_at_ms: now,
        expires_at_ms: now + 300_000,
        message: 'Complete sign-in in your browser, then paste the redirected loopback URL.',
        challenge: {
          verification_url: 'https://auth.example.com/authorize?client_id=demo',
          callback_mode: 'loopback_url',
          expected_callback_origin: 'http://localhost:54545',
          expected_callback_path: '/callback',
          remaining_attempts: 3,
        },
      });
      const providerApi = {
        listSetup: async () => ({
          plugins: providerReports,
          secret_store: { default_backend: 'vault' },
        }),
        togglePlugin: async (plugin, enabled) => {
          const r = providerReports.find((x) => x.plugin === plugin);
          if (r) r.enabled = enabled;
        },
        putSecret: async (plugin) => ({ ok: true, plugin }),
        deleteSecret: async (plugin) => ({ ok: true, plugin }),
        verifySetup: async () => ({ ok: true, status: 'ok', message: 'Connected', latency_ms: 42 }),
        setCredentialMode: async () => {},
        startAuth: async (plugin) => ({
          ok: true,
          plugin,
          session: mkAuthSess(plugin),
        }),
        getAuthStatus: async (plugin) => ({
          ok: true,
          plugin,
          session: mkAuthSess(plugin),
        }),
        cancelAuth: async (plugin) => ({ ok: true, plugin }),
        submitAuthCallback: async (plugin) => ({ ok: true, plugin, message: 'Signed in' }),
      };

      const spacesSig = signal(
        ${popSpaces}
          ? [
              { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', waitingForMe: 0, openApprovals: 0 },
              { id: 'team-core', storeUid: 'uid_team_core', displayName: 'Core Runtime', isShared: true, isPrimary: false, health: 'live', waitingForMe: 2, openApprovals: 0 },
              { id: 'design-ops', storeUid: 'uid_design_ops', displayName: 'Design Ops', isShared: true, isPrimary: false, health: 'live', waitingForMe: 0, openApprovals: 0 },
            ]
          : [
              { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', waitingForMe: 0, openApprovals: 0 },
            ],
      );
      const linkedSig = signal(
        ${popSpaces}
          ? [
              { id: 'lnk_1', label: 'Research Hub', url: 'https://research.example.com/workbench' },
            ]
          : [],
      );
      const spacesApi = {
        listSpaces: async () => ({ spaces: spacesSig.peek(), linkedWorkbenches: linkedSig.peek() }),
        createSpace: async (input) => ({
          space: { id: input.slug || 'new-space', storeUid: 'uid_new', displayName: input.displayName, isShared: true, isPrimary: false, health: 'live', waitingForMe: 0, openApprovals: 0 },
          inviteUrl: 'https://studio.tail1234.ts.net/#invite=inv_tok_demo_0123456789abcdef',
          inviteCode: 'inv_tok_demo',
        }),
        previewInvite: async () => ({
          serverOrigin: 'https://studio.tail1234.ts.net',
          storeId: 'eng-sync',
          displayName: 'Eng Sync',
          inviter: 'human:carol',
          role: 'member',
          storeUid: 'uid_eng_sync_9f4a8b1c2d3e',
        }),
        joinSpace: async () => ({
          space: { id: 'eng-sync', storeUid: 'uid_eng_sync', displayName: 'Eng Sync', isShared: true, isPrimary: false, health: 'live', waitingForMe: 0, openApprovals: 0 },
        }),
        listMembers: async () => [
          { principal: 'human:alice', displayName: 'Alice Chen', role: 'owner', status: 'active', attachedAgents: ['agent:alice--lead'] },
          { principal: 'human:bob', displayName: 'Bob Patel', role: 'member', status: 'active' },
        ],
        createInvite: async () => ({
          inviteUrl: 'https://studio.tail1234.ts.net/#invite=inv_member_single_use_987654',
          inviteCode: 'inv_member_single_use_987654',
        }),
        changeMemberRole: async () => {},
        removeMember: async () => {},
        listChannelAcls: async () => [
          { channel: 'general', readRoles: ['owner', 'admin', 'member'], writeRoles: ['owner', 'admin', 'member'] },
          { channel: 'releases', readRoles: ['owner', 'admin'], writeRoles: ['owner', 'admin'] },
        ],
        updateChannelAcl: async () => {},
        listMyAgents: async () => [
          { agentName: 'lead', sharedHandle: '@alice--lead', mode: 'rw', quotaScope: 'team_or_deny' },
          { agentName: 'review', sharedHandle: '@alice--review', mode: 'ro', quotaScope: 'personal_capped' },
        ],
        setAgentAttachment: async (_sid, input) => ({
          agentName: input.agentName,
          sharedHandle: '@alice--' + input.agentName,
          mode: input.mode,
          quotaScope: input.quotaScope,
        }),
        addLinkedWorkbench: async (input) => {
          const item = { id: 'lnk_2', label: input.label, url: input.url };
          linkedSig.value = [...linkedSig.peek(), item];
          return item;
        },
        removeLinkedWorkbench: async (id) => {
          linkedSig.value = linkedSig.peek().filter((l) => l.id !== id);
        },
      };

      const DIGEST = 'sha256:6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b';
      const MIB = 1024 * 1024;
      const cloudApi = {
        getHealth: async () => ({
          schema_version: 1,
          full_metrics: true,
          sampled_at_utc: '2026-12-28T06:00:00Z',
          backend: 'postgres',
          cloud_provider: 'gcp',
          connect_mode: 'tailscale',
          ingress_mode: 'tailscale',
          postgres_mode: 'local',
          postgres_pool: { schema: 'public', scope: 'default', max_connections: 12, statement_cache_capacity: 64, listen: true },
          free_tier_expires_months: 12,
          free_tier_expiry: { expires_months: 12, days_remaining: 18, notice_active: true, dismissible: true, dismissed: false },
          mem_total_bytes: 137_438_953_472,
          mem_used_bytes: 68_719_476_736,
          swap_total_bytes: 0,
          swap_used_bytes: 0,
          zram_active: false,
          disk_total_bytes: 2_000_000_000_000,
          disk_used_bytes: 1_500_000_000_000,
          egress_month: '2026-12',
          egress_used_bytes: 920 * MIB,
          egress_cap_bytes: 1024 * MIB,
          egress_warning_bytes: 750 * MIB,
          egress_conserve_bytes: 900 * MIB,
          egress_state: 'conserve',
          egress_conserve_enabled: true,
          egress_conserve_active: true,
          reboot_required: false,
          last_backup_utc: '2026-12-28T05:00:00Z',
        }),
        getMirrorStatus: async () => ({
          schema_version: 1,
          mirror_id: 'mir_sv4',
          phase: 'tailing',
          source: { kind: 'sqlite', uri: 'sqlite:///var/lib/impromptu/store.db', head_seq: 48210 },
          target: { kind: 'https', uri: 'https://imp.example.ts.net', head_seq: 48209 },
          snapshot_progress_pct: 100,
          lag_events: 1,
          lag_ms: 400,
          bytes_synced: 68_719_476_736,
          include_blobs: true,
          redact_secrets: false,
          cutover_eligible: false,
          counts: { active_nodes: 1280, deleted_nodes: 14, edges: 3420, table_rows: 8900, blobs: 64 },
          parity: {
            algorithm: 'sha256',
            verified_at_seq: 48210,
            source_digest: DIGEST,
            target_digest: DIGEST,
            match: true,
            mismatch_sections: [],
            sections: { nodes: DIGEST, edges: DIGEST, table_rows: DIGEST, blobs: DIGEST },
          },
          cutover_receipt: null,
        }),
        setEgressConserve: async () => ({ ok: true }),
        dismissFreeTierNotice: async () => ({ ok: true }),
        probeTarget: async () => ({ ok: true, reachable: true, target_url: 'https://imp.example.ts.net' }),
        startMirror: async () => ({ ok: true, mirror_id: 'mir_sv4' }),
        stopMirror: async () => ({ ok: true }),
        triggerCutover: async () => ({ ok: true }),
        rollbackCutover: async () => ({ ok: true }),
      };

      const settingsApi = {
        ...deviceApi,
        getSettings: async () => snap.peek(),
        getRawSettings: async () => ({
          file: snap.peek().file,
          toml: '[ui]\\ntheme = "terminal-one-dark"\\nbind = "0.0.0.0"\\nport = 7701\\n\\n[spawn_limits]\\nmax_workers = 4\\n',
        }),
        patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek() }),
        requestRestart: async () => true,
      };

      const mounted = settingsMod.mountWorkbenchSettings(host, {
        api: settingsApi,
        snapshot: snap,
        query: q,
        modifiedOnly: modOnly,
        section: sec,
        offline: offlineSig,
        emptyWorkbench: emptyWbSig,
        pluginShortcuts: pluginShortcutsSig,
        providerModule: providersMod,
        pluginSetup: providerApi,
        onboarding: {
          onTryDemo: () => {},
          onOpenCloudLauncher: () => {},
        },
        notifications: {
          loadSnapshot: async () => ({
            runtime: 'browser',
            status: 'granted',
            serverEnabled: true,
            enabled: true,
            mode: 'e2ee',
            needsHomeScreenInstall: false,
            supported: true,
          }),
          enable: async () => true,
          disable: async () => {},
          setMode: async () => true,
        },
        offlineStorage: {
          loadSnapshot: async () => ({
            stats: {
              records: { count: 42, bytes: 128_000 },
              pages: { count: 14, bytes: 2_306_867 },
              cachedBlobs: { count: 0, bytes: 0 },
              stagedBlobs: { count: 0, bytes: 0 },
              outbox: { count: 0, bytes: 0 },
              drafts: { count: 0, bytes: 0 },
            },
            usageBytes: 2_434_867,
            quotaBytes: 10_737_418_240,
            persisted: true,
            visibleOutboxCount: 0,
            lastSyncedAt: now - 15_000,
            storageDegraded: false,
          }),
          requestPersist: async () => true,
          clearOfflineCache: async () => {},
          clearAppShell: async () => {},
          discardQueueAndDrafts: async () => {},
        },
        spaces: {
          spaces: spacesSig,
          linkedWorkbenches: linkedSig,
          viewerHandle: 'alice',
          api: spacesApi,
          onSpacesChange: (n) => { spacesSig.value = n; },
          onLinkedWorkbenchesChange: (n) => { linkedSig.value = n; },
        },
        cloud: {
          api: cloudApi,
          getApprovedBy: () => 'alice',
          onOpenLauncher: () => {},
        },
        setQuery: (v) => { q.value = v; },
        setModifiedOnly: (v) => { modOnly.value = v; },
        setSection: (v) => { sec.value = v; },
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });

      window.__svCtx = { mounted, snap, q, modOnly, sec, offlineSig, emptyWbSig, spacesSig, linkedSig, providerApi };

      await mounted.refreshDevices({ reprobe: true });
      await mounted.refreshVersions(true);
      await mounted.refreshNotifications();
      await mounted.refreshOfflineStorage();
      // Expand every L1/L2/L3 disclosure and wait for all 7 custom lazy sections + schema chunks to hydrate.
      const customDiscs = [
        'cat:paired-devices',
        'cat:versions',
        'cat:providers',
        'cat:appearance',
        'cat:general',
        'cat:models',
        'cat:swarm',
        'cat:plugins',
        'cat:notifications',
        'cat:offline-storage',
        'cat:spaces',
        'cat:cloud',
        'cat:config-notices',
      ];
      for (const k of customDiscs) {
        const b = document.querySelector('[data-disc-key="' + k + '"]');
        if (b && b.getAttribute('aria-expanded') === 'false') b.click();
      }
      const deadline = Date.now() + 6000;
      while (Date.now() < deadline) {
        const ok =
          Boolean(document.querySelector('[data-part="devices-list"] .imp-wb-device-row'))
          && Boolean(document.querySelector('.imp-wb-ver-row'))
          && Boolean(document.querySelector('article[data-provider="codex"]'))
          && Boolean(document.querySelector('[data-part="notif-control-row"]'))
          && Boolean(document.querySelector('[data-part="offline-storage-breakdown"]'))
          && Boolean(document.querySelector('[data-part="spaces-root"]'))
          && Boolean(document.querySelector('[data-part="cloud-meter-ram"]'))
          && Boolean(document.querySelector('[data-part="config-notices-unmodeled"]'));
        if (ok) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      for (const cat of ['appearance', 'general', 'models', 'swarm', 'plugins']) {
        mounted.materializeCategory(cat);
      }
      for (const secKey of ['sec:ui', 'sec:ui.shortcuts', 'sec:general.core', 'sec:gemini', 'sec:swarm.core', 'sec:plugins.alpha', 'sec:plugins.beta']) {
        const b = document.querySelector('[data-disc-key="' + secKey + '"]');
        if (b && b.getAttribute('aria-expanded') === 'false') b.click();
      }
      // Expand codex provider guide & start Path C loopback callback challenge when requested.
      const guideBtn = document.querySelector('article[data-provider="codex"] [data-action="toggle-provider-guide"]');
      if (guideBtn && guideBtn.getAttribute('aria-expanded') === 'false') guideBtn.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      if (${withCb}) {
        const signInBtn = document.querySelector('article[data-provider="codex"] [data-action="cli-sign-in"]');
        if (signInBtn) signInBtn.click();
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
    if (withCb) {
      // Confirm the one-way CLI sign-in gate with a real trusted CDP pointer click.
      const pt = await cdp.evalJs<{ x: number; y: number } | null>(`(async () => {
        const deadline = Date.now() + 2000;
        while (Date.now() < deadline) {
          const btn = document.querySelector('imp-confirm-gate[open] [data-part="confirm"]');
          if (btn && !btn.disabled) {
            const r = btn.getBoundingClientRect();
            if (r.width > 0 && r.height > 0) return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
          }
          await new Promise((r) => setTimeout(r, 25));
        }
        return null;
      })()`);
      assert.ok(pt, 'CLI sign-in confirm gate opened');
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
      const cbReady = await cdp.evalJs<boolean>(`(async () => {
        const deadline = Date.now() + 3000;
        while (Date.now() < deadline) {
          if (document.querySelector('article[data-provider="codex"] [data-part="auth-callback-input"]')) {
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return true;
          }
          await new Promise((r) => setTimeout(r, 20));
        }
        return false;
      })()`);
      assert.equal(cbReady, true, 'Path C loopback callback input rendered after confirm');
    }
  }

  async function measureSweep(): Promise<VisualSweepMetrics> {
    return cdp.evalJs<VisualSweepMetrics>(`(() => {
      const de = document.documentElement;
      const page = document.querySelector('.imp-wb-settings');
      if (!page) throw new Error('missing .imp-wb-settings');
      const coarseMatch = Boolean(window.matchMedia && window.matchMedia('(any-pointer: coarse)').matches);

      const isVis = (el) => {
        if (!(el instanceof Element)) return false;
        if (el.closest('[inert]')) return false;
        const closed = el.closest('details:not([open])');
        if (closed) {
          const sum = el.closest('summary');
          if (!sum || sum.parentElement !== closed) return false;
        }
        for (let c = el; c && c !== de; c = c.parentElement) {
          const cs = getComputedStyle(c);
          if (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse') return false;
          if (cs.contentVisibility === 'hidden') return false;
        }
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      };

      // 1. Leaked [hidden] elements
      const hiddenLeaks = [];
      for (const el of page.querySelectorAll('[hidden]:not([hidden="until-found"])')) {
        const cs = getComputedStyle(el);
        if (cs.display === 'none') continue;
        let ancHidden = false;
        for (let c = el.parentElement; c && c !== de; c = c.parentElement) {
          if (getComputedStyle(c).display === 'none') { ancHidden = true; break; }
        }
        if (!ancHidden) hiddenLeaks.push((el.dataset.part || el.tagName) + ':' + cs.display);
      }

      // 2. Section overflows
      const sectionOverflows = [];
      for (const s of page.querySelectorAll(':scope > .imp-wb-settings-body > section')) {
        if (!isVis(s)) continue;
        const ov = Math.round(s.scrollWidth - s.clientWidth);
        if (ov > 1) sectionOverflows.push((s.dataset.sectionId || s.dataset.part || s.className) + ':' + ov + 'px');
      }

      // 3. Clipped placeholders (canvas-measured)
      const cv = document.createElement('canvas').getContext('2d');
      const clippedPlaceholders = [];
      const checkPlaceholders = (rootEl) => {
        if (!rootEl) return;
        for (const hostInp of rootEl.querySelectorAll('imp-input')) {
          if (!isVis(hostInp)) continue;
          const inner = hostInp.querySelector('input');
          const ph = inner?.getAttribute('placeholder') || hostInp.getAttribute('placeholder') || '';
          if (!inner || !ph || !cv) continue;
          const ir = inner.getBoundingClientRect();
          if (ir.width <= 0) continue;
          const cs = getComputedStyle(inner);
          cv.font = cs.font || (cs.fontWeight + ' ' + cs.fontSize + ' ' + cs.fontFamily);
          const tw = cv.measureText(ph).width;
          const avail = ir.width - (parseFloat(cs.paddingLeft) || 0) - (parseFloat(cs.paddingRight) || 0);
          if (tw > avail + 1.5) {
            clippedPlaceholders.push((hostInp.dataset.part || hostInp.dataset.field || 'input') + ':' + Math.round(tw) + '>' + Math.round(avail) + '("' + ph + '")');
          }
        }
      };
      checkPlaceholders(page);

      // 4. Stacked form gaps (>= 8px in multi-field form panels; >= 4px in .imp-wb-logo-ctl)
      const checkGaps = (rootEl, minPx, out) => {
        if (!rootEl || !isVis(rootEl)) return 0;
        const ctrls = [...rootEl.querySelectorAll('imp-input, imp-select, imp-button, input[type="color"]')].filter((el) => {
          if (!isVis(el)) return false;
          if (el.tagName === 'IMP-BUTTON' && el.getAttribute('variant') === 'ghost') return false;
          return true;
        });
        for (let i = 0; i < ctrls.length; i++) {
          const a = ctrls[i].getBoundingClientRect();
          for (let j = i + 1; j < ctrls.length; j++) {
            if (ctrls[i].contains(ctrls[j]) || ctrls[j].contains(ctrls[i])) continue;
            const b = ctrls[j].getBoundingClientRect();
            const hOv = Math.min(a.right, b.right) - Math.max(a.left, b.left);
            const vOv = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
            if (hOv > 2) {
              const dy = Math.max(b.top - a.bottom, a.top - b.bottom);
              if (dy >= -1 && dy < minPx - 0.5) {
                out.push('v:' + (ctrls[i].dataset.part || ctrls[i].dataset.action || ctrls[i].tagName) + '<->' + (ctrls[j].dataset.part || ctrls[j].dataset.action || ctrls[j].tagName) + '=' + dy.toFixed(1));
              }
            }
            if (vOv > 2) {
              const dx = Math.max(b.left - a.right, a.left - b.right);
              if (dx >= -1 && dx < minPx - 0.5) {
                out.push('h:' + (ctrls[i].dataset.part || ctrls[i].dataset.action || ctrls[i].tagName) + '<->' + (ctrls[j].dataset.part || ctrls[j].dataset.action || ctrls[j].tagName) + '=' + dx.toFixed(1));
              }
            }
          }
        }
        return ctrls.length;
      };
      const formTightGaps = [];
      const formPanelsChecked = [];
      for (const panelSel of [
        '[data-part="linked-workbench-form"]',
        'article[data-provider="codex"] [data-part="provider-guide"]',
        '[data-part="cloud-target-card"]',
        '[data-part="cloud-mirror-card"]',
      ]) {
        if (checkGaps(page.querySelector(panelSel), 8, formTightGaps) >= 2) {
          formPanelsChecked.push(panelSel);
        }
      }
      const logoTightGaps = [];
      const logoControlsChecked = checkGaps(page.querySelector('.imp-wb-logo-ctl'), 4, logoTightGaps);

      // 5. Primary CTA counts per panel (<= 1; -1 marks a missing panel selector)
      const countPrim = (el) => el ? [...el.querySelectorAll('imp-button[variant="primary"]')].filter(isVis).length : -1;
      const spacesRoot = page.querySelector('[data-part="spaces-root"]');
      const primaryCountsByPanel = {
        spaces: countPrim(spacesRoot),
        spacesCreateOpen: -1,
        spacesJoinOpen: -1,
        codexCard: countPrim(page.querySelector('article[data-provider="codex"]')),
        claudeCard: countPrim(page.querySelector('article[data-provider="claude"]')),
        cloud: countPrim(page.querySelector('[data-part="cloud-settings"]')),
      };

      // Open Spaces Create & Join forms in turn to check gaps, placeholders, and <= 1 primary CTA, then close.
      const createBtn = spacesRoot?.querySelector('[data-action="open-create-space"]');
      const joinBtn = spacesRoot?.querySelector('[data-action="open-join-space"]');
      if (createBtn && joinBtn) {
        createBtn.click();
        const createForm = spacesRoot.querySelector('[data-part="space-create-form"]');
        const targetSel = createForm?.querySelector('[data-field="create-target"]');
        if (targetSel) {
          targetSel.value = 'remote';
          targetSel.dispatchEvent(new CustomEvent('imp-change', { bubbles: true }));
        }
        if (createBtn.getAttribute('aria-expanded') === 'true' && checkGaps(createForm, 8, formTightGaps) >= 2) {
          formPanelsChecked.push('[data-part="space-create-form"]');
        }
        checkPlaceholders(createForm);
        primaryCountsByPanel.spacesCreateOpen = countPrim(spacesRoot);
        if (targetSel) {
          targetSel.value = 'local';
          targetSel.dispatchEvent(new CustomEvent('imp-change', { bubbles: true }));
        }

        joinBtn.click();
        const joinForm = spacesRoot.querySelector('[data-part="space-join-form"]');
        if (joinBtn.getAttribute('aria-expanded') === 'true' && checkGaps(joinForm, 8, formTightGaps) >= 2) {
          formPanelsChecked.push('[data-part="space-join-form"]');
        }
        checkPlaceholders(joinForm);
        primaryCountsByPanel.spacesJoinOpen = countPrim(spacesRoot);

        joinBtn.click();
        if (isVis(createForm) || isVis(joinForm) || joinBtn.getAttribute('aria-expanded') !== 'false') {
          throw new Error('Spaces Create/Join form failed to close cleanly after gap check');
        }
      }

      // 6. F10 <imp-switch> enabled/disabled telemetry & F3/F17 chip-remove presence
      // (general coarse hit-target sizing & cross-parent overlaps are enforced by auditLayoutDensity).
      let disabledSwitchHitsExempted = 0;
      let enabledSwitchCount = 0;
      let enabledSwitchMinHit = null;
      if (coarseMatch) {
        for (const el of page.querySelectorAll('imp-switch')) {
          if (!isVis(el)) continue;
          if (el.hasAttribute('disabled')) {
            disabledSwitchHitsExempted += 1;
            continue;
          }
          enabledSwitchCount += 1;
          const r = el.getBoundingClientRect();
          const ctrl = el.querySelector('[data-part="control"]');
          const cr = ctrl ? ctrl.getBoundingClientRect() : r;
          const pcs = ctrl ? getComputedStyle(ctrl, '::after') : null;
          const hasAfter = Boolean(pcs && pcs.content && pcs.content !== 'none' && pcs.content !== 'normal');
          const w = Math.round(Math.max(r.width, cr.width, hasAfter ? (parseFloat(pcs.width) || 0) : 0));
          const h = Math.round(Math.max(r.height, cr.height, hasAfter ? (parseFloat(pcs.height) || 0) : 0));
          enabledSwitchMinHit = enabledSwitchMinHit
            ? { w: Math.min(enabledSwitchMinHit.w, w), h: Math.min(enabledSwitchMinHit.h, h) }
            : { w, h };
        }
      }
      const chipRemoveCount = [...page.querySelectorAll('.imp-wb-setting-chip-rm')].filter(isVis).length;
      const legacyChipRemoveCount = page.querySelectorAll('.imp-wb-chip-remove').length;

      // 7. Badges & font floor
      let maxBadgeHeight = 0;
      for (const b of page.querySelectorAll('imp-badge')) {
        if (!isVis(b)) continue;
        maxBadgeHeight = Math.max(maxBadgeHeight, Math.round(b.getBoundingClientRect().height * 10) / 10);
      }
      let minFontPx = 999;
      for (const el of page.querySelectorAll('*')) {
        if (!isVis(el)) continue;
        const hasText = [...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim().length > 0);
        if (!hasText) continue;
        const fs = parseFloat(getComputedStyle(el).fontSize) || 0;
        if (fs > 0) minFontPx = Math.min(minFontPx, fs);
      }

      // 8. Repeating row heights & .imp-wb-setting-row max height
      const rowSelectors = {
        discHead: '.imp-wb-disc-head',
        deviceRow: '.imp-wb-device-row',
        notifRow: '.imp-wb-notif-row',
        verRow: '.imp-wb-ver-row',
        spacesMemberRow: '[data-part="member-row"]',
        shortcutLine: '.imp-wb-sc-line',
      };
      const repeatingRowMax = {};
      for (const [k, sel] of Object.entries(rowSelectors)) {
        const hs = [...page.querySelectorAll(sel)].filter(isVis).map((e) => Math.round(e.getBoundingClientRect().height * 10) / 10);
        repeatingRowMax[k] = hs.length ? Math.max(...hs) : 0;
      }
      const settingRowHs = [...page.querySelectorAll('#host .imp-wb-setting-row')].filter(isVis).map((e) => Math.round(e.getBoundingClientRect().height));
      const settingRowMax = settingRowHs.length ? Math.max(...settingRowHs) : 0;

      // 9. Header path, override-caption, Modified (N), One Dark label, contentRatio
      const pathEl = page.querySelector('[data-part="file-caption"]');
      const pathCs = pathEl ? getComputedStyle(pathEl) : null;
      const ovCap = page.querySelector('[data-part="override-caption"]');
      const modBtn = page.querySelector('[data-action="toggle-modified"]');
      let l1DiscModSum = 0;
      for (const b of page.querySelectorAll(':scope > .imp-wb-settings-body > [data-part="sections"] > section > .imp-wb-disc-head [data-part="disc-mod"]')) {
        if (!isVis(b)) continue;
        const mm = /^(\\d+)\\s+mod$/.exec((b.textContent || '').trim());
        if (mm) l1DiscModSum += Number(mm[1]);
      }
      const noticeWarnings = [...page.querySelectorAll('[data-part="config-notices-warnings"] .imp-wb-notices-item')].map((li) => ({
        code: (li.querySelector('imp-badge')?.textContent || '').trim(),
        msg: (li.querySelector('span')?.textContent || '').trim(),
      }));
      const palTag = page.querySelector('.imp-wb-theme-palette-label');
      const tb = document.getElementById('mock-topbar');
      const bb = document.getElementById('mock-bottombar');
      const head = page.querySelector('.imp-wb-settings-head');
      const topH = tb && !tb.hidden ? tb.getBoundingClientRect().height : 0;
      const botH = bb && !bb.hidden ? bb.getBoundingClientRect().height : 0;
      const headH = head ? head.getBoundingClientRect().height : 0;
      const contentRatio = Math.round(((window.innerHeight - topH - botH - headH) / window.innerHeight) * 1000) / 1000;

      // 10. Hydration proof
      const customSelectors = [
        ['devices', '[data-part="devices-list"] .imp-wb-device-row'],
        ['versions', '.imp-wb-ver-row'],
        ['providers', 'article[data-provider="codex"]'],
        ['notifications', '[data-part="notif-control-row"]'],
        ['offline', '[data-part="offline-storage-breakdown"]'],
        ['spaces', '[data-part="spaces-root"]'],
        ['cloud', '[data-part="cloud-meter-ram"]'],
      ];
      const hydratedCustomSections = customSelectors.filter(([, s]) => Boolean(page.querySelector(s))).map(([k]) => k);
      const hydratedControls = [];
      if (page.querySelector('[data-setting-path="ui.compact"] imp-switch')) hydratedControls.push('boolean');
      if (page.querySelector('[data-setting-path="ui.port"] imp-input')) hydratedControls.push('integer');
      if (page.querySelector('[data-setting-path="ui.scale"] imp-input')) hydratedControls.push('number');
      if (page.querySelector('[data-setting-path="general.runtime_path"] imp-input')) hydratedControls.push('string');
      if (page.querySelector('[data-setting-path="ui.theme"] imp-select')) hydratedControls.push('enum');
      if (page.querySelector('[data-setting-path="ui.allowed_paths"] .imp-wb-setting-chip-list')) hydratedControls.push('string_list');
      if (page.querySelector('[data-setting-path="ui.env_vars"] .imp-wb-setting-map')) hydratedControls.push('record_map');
      if (page.querySelector('[data-setting-path="ui.webhook_token"]')) hydratedControls.push('secret');
      if (page.querySelector('.imp-wb-sc-line')) hydratedControls.push('chord');

      // 11. Spaces invite border uniformity & record_map Key/Value width alignment
      const invEl = page.querySelector('[data-part="created-invite-row"]');
      const invCs = invEl && isVis(invEl) ? getComputedStyle(invEl) : null;
      const spacesInviteBorders = invCs
        ? [invCs.borderTopWidth, invCs.borderRightWidth, invCs.borderBottomWidth, invCs.borderLeftWidth].map((v) => parseFloat(v) || 0)
        : [];
      let recordMapAddLinesChecked = 0;
      let recordMapMismatchedWidths = 0;
      let recordMapRowsChecked = 0;
      const recordMapAlignmentDeltas = [];
      const isRtl = de.getAttribute('dir') === 'rtl' || getComputedStyle(page).direction === 'rtl';
      const inlineStart = (rect) => (isRtl ? rect.right : rect.left);
      const inlineEnd = (rect) => (isRtl ? rect.left : rect.right);
      for (const mapEl of page.querySelectorAll('.imp-wb-setting-map')) {
        if (!isVis(mapEl)) continue;
        const addLine = mapEl.querySelector(':scope > .imp-wb-setting-ctl-line');
        if (!addLine || !isVis(addLine)) continue;
        const inps = [...addLine.querySelectorAll('imp-input')].filter(isVis);
        const addBtn = addLine.querySelector('imp-button');
        if (inps.length === 2) {
          recordMapAddLinesChecked += 1;
          const r0 = inps[0].getBoundingClientRect();
          const r1 = inps[1].getBoundingClientRect();
          if (Math.abs(r0.width - r1.width) > 1) recordMapMismatchedWidths += 1;
          const addEnd = addBtn && isVis(addBtn) ? inlineEnd(addBtn.getBoundingClientRect()) : inlineEnd(mapEl.getBoundingClientRect());
          for (const row of mapEl.querySelectorAll(':scope > .imp-wb-setting-map-row')) {
            if (!isVis(row)) continue;
            const kEl = row.querySelector('.imp-wb-setting-map-key');
            const vEl = row.querySelector('.imp-wb-setting-map-val');
            const rmEl = row.querySelector('imp-button');
            if (!kEl || !vEl) continue;
            recordMapRowsChecked += 1;
            const kr = kEl.getBoundingClientRect();
            const vr = vEl.getBoundingClientRect();
            const dk = Math.abs(inlineStart(kr) - inlineStart(r0));
            const dv = Math.abs(inlineStart(vr) - inlineStart(r1));
            if (dk > 1) recordMapAlignmentDeltas.push('key:' + dk.toFixed(2));
            if (dv > 1) recordMapAlignmentDeltas.push('val:' + dv.toFixed(2));
            if (rmEl && isVis(rmEl)) {
              const rmr = rmEl.getBoundingClientRect();
              const drm = Math.abs(inlineEnd(rmr) - addEnd);
              if (drm > 1.5) recordMapAlignmentDeltas.push('rm:' + drm.toFixed(2));
            }
          }
        }
      }
      let disabledRecordMapSpanOk = false;
      const lockedMap = page.querySelector('[data-setting-path="ui.locked_env_vars"] .imp-wb-setting-map');
      if (lockedMap && isVis(lockedMap)) {
        const mr = lockedMap.getBoundingClientRect();
        const lRow = lockedMap.querySelector(':scope > .imp-wb-setting-map-row');
        const lVal = lRow?.querySelector('.imp-wb-setting-map-val');
        if (lRow && lVal && isVis(lVal)) {
          const vr = lVal.getBoundingClientRect();
          disabledRecordMapSpanOk = Math.abs(inlineEnd(vr) - inlineEnd(mr)) <= 1.5 && vr.width > mr.width * 0.4;
        }
      }

      return {
        coarseMatch,
        overflowDoc: Math.max(0, Math.round(de.scrollWidth - de.clientWidth)),
        overflowPage: Math.max(0, Math.round(page.scrollWidth - page.clientWidth)),
        sectionOverflows,
        hiddenLeaks,
        clippedPlaceholders,
        formTightGaps,
        formPanelsChecked,
        logoTightGaps,
        logoControlsChecked,
        primaryCountsByPanel,
        disabledSwitchHitsExempted,
        enabledSwitchCount,
        enabledSwitchMinHit,
        chipRemoveCount,
        legacyChipRemoveCount,
        maxBadgeHeight,
        minFontPx,
        repeatingRowMax,
        settingRowMax,
        headerPathText: pathEl?.textContent?.trim() ?? '',
        headerPathLtr: pathCs?.direction === 'ltr',
        headerPathBidi: pathCs?.unicodeBidi ?? '',
        overrideCaptionHidden: !ovCap || getComputedStyle(ovCap).display === 'none',
        modifiedBtnText: modBtn?.textContent?.trim() ?? '',
        l1DiscModSum,
        oneDarkPaletteTag: palTag?.textContent?.trim() ?? '',
        contentRatio,
        hydratedCustomSections,
        hydratedControls,
        deferredChunksRemaining: page.querySelectorAll('[data-lazy="deferred"]').length,
        zeroFieldSections: page.querySelectorAll('[data-section-id="plugins.alpha"]').length,
        configNoticesVisible: isVis(page.querySelector('[data-part="config-notices-unmodeled"]')),
        noticeWarnings,
        spacesInviteBorders,
        recordMapAddLinesChecked,
        recordMapMismatchedWidths,
        recordMapRowsChecked,
        recordMapAlignmentDeltas,
        disabledRecordMapSpanOk,
      };
    })()`);
  }

  // Dedicated WCAG 2.1 contrast check for :disabled controls (density_audit.ts skips :disabled).
  async function measureContrastOf(selectors: ReadonlyArray<readonly [string, string]>): Promise<ContrastSample[]> {
    return cdp.evalJs<ContrastSample[]>(`(() => {
      const pairs = ${JSON.stringify(selectors)};
      const cv = document.createElement('canvas');
      cv.width = 1; cv.height = 1;
      const ctx = cv.getContext('2d', { willReadFrequently: true });
      const parseRgba = (raw) => {
        if (!raw || raw === 'transparent' || !ctx) return [0, 0, 0, 0];
        ctx.clearRect(0, 0, 1, 1);
        ctx.fillStyle = 'rgba(0,0,0,0)';
        ctx.fillStyle = raw;
        ctx.fillRect(0, 0, 1, 1);
        const d = ctx.getImageData(0, 0, 1, 1).data;
        return [d[0], d[1], d[2], d[3] / 255];
      };
      const composite = (fg, bg) => {
        const a = fg[3] + bg[3] * (1 - fg[3]);
        if (a <= 0) return [0, 0, 0, 0];
        return [
          (fg[0] * fg[3] + bg[0] * bg[3] * (1 - fg[3])) / a,
          (fg[1] * fg[3] + bg[1] * bg[3] * (1 - fg[3])) / a,
          (fg[2] * fg[3] + bg[2] * bg[3] * (1 - fg[3])) / a,
          a,
        ];
      };
      const parseOpacity = (raw) => {
        const v = parseFloat(raw);
        return Number.isFinite(v) ? v : 1;
      };
      const relLum = (rgba) => {
        const lin = (c) => { const s = c / 255; return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
        return 0.2126 * lin(rgba[0]) + 0.7152 * lin(rgba[1]) + 0.0722 * lin(rgba[2]);
      };
      const root = document.documentElement;
      const rcs = getComputedStyle(root);
      const isDark = root.dataset.scheme === 'dark' || rcs.colorScheme.includes('dark');
      const effectiveBg = (el) => {
        const chain = [];
        for (let c = el; c; c = c.parentElement) chain.push(c);
        let acc = isDark ? [24, 24, 28, 1] : [255, 255, 255, 1];
        for (let i = chain.length - 1; i >= 0; i--) {
          const cs = getComputedStyle(chain[i]);
          const bg = parseRgba(cs.backgroundColor);
          const layerOp = parseOpacity(cs.opacity);
          if (bg[3] > 0 && layerOp > 0) acc = composite([bg[0], bg[1], bg[2], bg[3] * layerOp], acc);
        }
        return acc;
      };
      const out = [];
      for (const [label, sel] of pairs) {
        const el = document.querySelector(sel);
        if (!el) throw new Error('contrast target missing: ' + label + ' (' + sel + ')');
        const target = el.tagName === 'IMP-BUTTON' ? (el.querySelector('button') ?? el) : el;
        const cs = getComputedStyle(target);
        const hostCs = getComputedStyle(el);
        const op = target === el ? parseOpacity(cs.opacity) : parseOpacity(cs.opacity) * parseOpacity(hostCs.opacity);
        const bg = effectiveBg(target);
        const fgRaw = parseRgba(cs.color);
        const fg = composite([fgRaw[0], fgRaw[1], fgRaw[2], fgRaw[3] * op], bg);
        const l1 = relLum(fg), l2 = relLum(bg);
        const ratio = Math.round(((Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05)) * 100) / 100;
        out.push({ label, opacity: String(op), ratio });
      }
      return out;
    })()`);
  }

  it('1. sweeps 5 viewports (375/443/768/1024c/1024f/1440), 767/768 seam, 600px split-pane, 3 themes, RTL, contrast & forced-colors', async () => {
    await navigateFresh();
    // First capture idle Spaces at 443x862 (origin feedback comparison: 00_origin_feedback_443x862.png).
    await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: 'terminal-one-dark', colorScheme: 'dark' });
    await mountFullSettings({ populatedSpaces: false, withCallbackChallenge: false });
    const idleSpacesCheck = await cdp.evalJs<{ leaked: number; createDisp: string; activeDisp: string }>(`(() => {
      const sp = document.querySelector('[data-part="spaces-root"]');
      let leaked = 0;
      for (const el of sp.querySelectorAll('[hidden]:not([hidden="until-found"])')) {
        if (getComputedStyle(el).display !== 'none') leaked++;
      }
      return {
        leaked,
        createDisp: getComputedStyle(sp.querySelector('[data-part="space-create-form"]')).display,
        activeDisp: getComputedStyle(sp.querySelector('[data-part="spaces-active-wrap"]')).display,
      };
    })()`);
    assert.equal(idleSpacesCheck.leaked, 0, 'F1: 0 leaked [hidden] elements in idle Spaces');
    assert.equal(idleSpacesCheck.createDisp, 'none', 'F1: createForm hidden when idle');
    assert.equal(idleSpacesCheck.activeDisp, 'none', 'F1: activeSpacesWrap hidden when idle');
    await cdp.evalJs(`document.querySelector('[data-section-id="spaces"]')?.scrollIntoView({ block: 'start' })`);
    await saveShot('after_02_spaces_idle_m443_onedark');

    // Now mount fully populated Settings with all 7 custom L1s, 9 controls, Path C callback, and Spaces populated.
    await mountFullSettings({ populatedSpaces: true, withCallbackChallenge: true, emptyWorkbench: true });
    // Trigger Members -> Invite member so createdInviteRow (F2 + S1 uniform border polish) is visible.
    await cdp.evalJs(`(async () => {
      const invBtn = document.querySelector('[data-part="spaces-root"] [data-action="invite-member"]');
      if (invBtn) invBtn.click();
      const deadline = Date.now() + 2000;
      while (Date.now() < deadline) {
        const r = document.querySelector('[data-part="created-invite-row"]');
        if (r && !r.hidden && getComputedStyle(r).display !== 'none') break;
        await new Promise((res) => setTimeout(res, 20));
      }
      await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
    })()`);

    // Capture m443 landing shot & expanded Config Notices + Offline & Storage shot.
    await cdp.evalJs(`document.querySelector('.imp-wb-settings').scrollTop = 0`);
    await saveShot('after_01_landing_m443_onedark');

    // Sweep all viewports.
    const viewports = [
      { id: 'm375', width: 375, height: 812, coarse: true, dpr: 2, rowMax: DENSITY_BUDGETS.mobileRowMaxPx, setMax: 270, ratioMin: 0.65 },
      { id: 'm443', width: 443, height: 862, coarse: true, dpr: 2.44, rowMax: DENSITY_BUDGETS.mobileRowMaxPx, setMax: 235, ratioMin: 0.65 },
      { id: 't768', width: 768, height: 1024, coarse: true, dpr: 2, rowMax: 48, setMax: 235, ratioMin: 0.75 },
      { id: 't1024c', width: 1024, height: 768, coarse: true, dpr: 2, rowMax: 48, setMax: 235, ratioMin: 0.75 },
      { id: 't1024f', width: 1024, height: 768, coarse: false, dpr: 1, rowMax: DENSITY_BUDGETS.desktopRowMaxPx, setMax: 105, ratioMin: 0.75 },
      { id: 'd1440', width: 1440, height: 900, coarse: false, dpr: 1, rowMax: DENSITY_BUDGETS.desktopRowMaxPx, setMax: 105, ratioMin: 0.75 },
    ] as const;

    const sweepIssues: string[] = [];
    const chk = (cond: boolean, msg: string): void => { if (!cond) sweepIssues.push(msg); };
    for (const vp of viewports) {
      await setVp({ width: vp.width, height: vp.height, coarse: vp.coarse, dpr: vp.dpr, theme: 'terminal-one-dark', colorScheme: 'dark' });
      const m = await measureSweep();

      // EC1 & EC2 assertions (non-vacuous hydration + pointer modality).
      chk(m.coarseMatch === vp.coarse, `${vp.id}: (any-pointer: coarse) must equal ${vp.coarse}`);
      chk(m.hydratedCustomSections.length === 7, `${vp.id}: all 7 custom L1 sections must hydrate (got ${m.hydratedCustomSections.join(',')})`);
      chk(m.hydratedControls.length === 9, `${vp.id}: all 9 control types must hydrate (got ${m.hydratedControls.join(',')})`);
      chk(m.deferredChunksRemaining === 0, `${vp.id}: 0 deferred schema chunks left unmaterialized`);
      chk(m.zeroFieldSections === 1, `${vp.id}: zero-field enabledField section rendered`);
      chk(m.configNoticesVisible === true, `${vp.id}: tail Config Notices unmodeled/warnings visible`);

      // Core layout & defect invariants.
      chk(m.hiddenLeaks.length === 0, `${vp.id}: F1 0 leaked [hidden] elements: ${m.hiddenLeaks.join(',')}`);
      chk(m.overflowDoc === 0, `${vp.id}: F3 0px document horizontal overflow (got ${m.overflowDoc})`);
      chk(m.overflowPage === 0, `${vp.id}: F3 0px settings page horizontal overflow (got ${m.overflowPage})`);
      chk(m.sectionOverflows.length === 0, `${vp.id}: 0px section overflows: ${m.sectionOverflows.join(',')}`);
      chk(m.clippedPlaceholders.length === 0, `${vp.id}: F4/Path C 0 clipped placeholders: ${m.clippedPlaceholders.join(',')}`);
      chk(m.formPanelsChecked.length === 6, `${vp.id}: F4 expected 6 visible form panels checked (got ${m.formPanelsChecked.length}: ${m.formPanelsChecked.join(',')})`);
      chk(m.formTightGaps.length === 0, `${vp.id}: F4 >= 8px stacked form gaps: ${m.formTightGaps.join(',')}`);
      chk(m.logoControlsChecked >= 2, `${vp.id}: expected >= 2 .imp-wb-logo-ctl controls checked (got ${m.logoControlsChecked})`);
      chk(m.logoTightGaps.length === 0, `${vp.id}: >= 4px gaps inside .imp-wb-logo-ctl: ${m.logoTightGaps.join(',')}`);
      for (const [panel, count] of Object.entries(m.primaryCountsByPanel)) {
        chk(count >= 0 && count <= 1, `${vp.id}: 0..1 primary CTA in ${panel}, got ${count}`);
      }
      chk(m.chipRemoveCount === 3, `${vp.id}: F3/F17 expected 3 visible .imp-wb-setting-chip-rm buttons (got ${m.chipRemoveCount})`);
      chk(m.legacyChipRemoveCount === 0, `${vp.id}: F17 0 legacy .imp-wb-chip-remove nodes in Settings (got ${m.legacyChipRemoveCount})`);
      chk(m.maxBadgeHeight <= DENSITY_BUDGETS.maxBadgeHeightPx, `${vp.id}: F3 badge height <= 24px (got ${m.maxBadgeHeight})`);
      chk(m.minFontPx >= DENSITY_BUDGETS.fontFloorPx, `${vp.id}: >= 11px font floor (got ${m.minFontPx})`);
      chk(m.contentRatio >= vp.ratioMin, `${vp.id}: F7 contentRatio ${m.contentRatio} >= ${vp.ratioMin}`);
      chk(m.headerPathText.endsWith('live_config.toml'), `${vp.id}: F7 filename preserved (${m.headerPathText})`);
      chk(m.headerPathLtr === true, `${vp.id}: F23 path direction ltr`);
      chk(m.headerPathBidi === 'isolate', `${vp.id}: F23 path unicode-bidi isolate`);
      chk(m.overrideCaptionHidden === true, `${vp.id}: F7 duplicate override-caption hidden`);
      chk(m.modifiedBtnText === 'Modified (4)', `${vp.id}: F21 Modified (N) reconciled to actual modified rows (got ${m.modifiedBtnText})`);
      chk(m.l1DiscModSum === 4, `${vp.id}: S2d sum of L1 disc-mod badges equals Modified (4) (got ${m.l1DiscModSum})`);
      chk(m.noticeWarnings.length === 2, `${vp.id}: S2d expected 2 Config Notices warnings (got ${m.noticeWarnings.length})`);
      if (m.noticeWarnings.length >= 2) {
        chk(m.noticeWarnings[0]!.code === 'W_LEGACY_KEY' && m.noticeWarnings[0]!.msg === 'Legacy key ui.legacy_mode is ignored; use ui.theme instead.', `${vp.id}: S2d unprefixed warning intact`);
        chk(
          m.noticeWarnings[1]!.code === 'W_LEGACY_KEY'
            && !m.noticeWarnings[1]!.msg.startsWith('W_LEGACY_KEY:')
            && m.noticeWarnings[1]!.msg.includes('workbench.omnibox.focus'),
          `${vp.id}: S2d duplicate W_LEGACY_KEY prefix stripped (got ${m.noticeWarnings[1]!.msg})`,
        );
      }
      chk(m.oneDarkPaletteTag === 'One Dark', `${vp.id}: palette label reads 'One Dark' (got ${m.oneDarkPaletteTag})`);
      chk(m.recordMapAddLinesChecked >= 1, `${vp.id}: F8 expected >= 1 record_map add-line checked (got ${m.recordMapAddLinesChecked})`);
      chk(m.recordMapMismatchedWidths === 0, `${vp.id}: F8 record_map Key/Value aligned (${m.recordMapMismatchedWidths})`);
      chk(m.recordMapRowsChecked >= 2, `${vp.id}: S2d expected >= 2 populated record_map rows checked (got ${m.recordMapRowsChecked})`);
      chk(m.recordMapAlignmentDeltas.length === 0, `${vp.id}: S2d record_map subgrid aligned <= 1px: ${m.recordMapAlignmentDeltas.join(',')}`);
      chk(m.disabledRecordMapSpanOk === true, `${vp.id}: S2d disabled record_map spans cleanly without empty trailing column`);

      // S1 routed polish: uniform border on .imp-wb-spaces-invite (no 3px one-sided bar).
      chk(m.spacesInviteBorders.length === 4, `${vp.id}: created-invite-row visible (F2)`);
      chk(
        m.spacesInviteBorders.every((w) => w >= 0.5 && w <= 2),
        `${vp.id}: S1 polish .imp-wb-spaces-invite has uniform <= 2px border (${m.spacesInviteBorders.join('/')})`,
      );

      // Repeating row height calibration (F13/F14):
      // - Fine-pointer (t1024f/d1440): <= 40px.
      // - Coarse touch-tablet (t768/t1024c): single-line rows <= 48px; Spaces member rows measure
      //   53px (44px control + 2x4px padding-block + 1px border) <= 56px because
      //   spaces_settings_cdp.test.ts enforces >= 8px between bordered controls across adjacent rows.
      // - Mobile (m375/m443): <= 56px.
      for (const [k, maxH] of Object.entries(m.repeatingRowMax)) {
        chk(maxH > 0, `${vp.id}: F14 expected >= 1 visible ${k} row`);
        const cap = k === 'spacesMemberRow' && vp.coarse ? DENSITY_BUDGETS.mobileRowMaxPx : vp.rowMax;
        chk(maxH <= cap + 0.5, `${vp.id}: F14 ${k} max ${maxH}px <= ${cap}px`);
      }
      if (vp.id === 'm375' || vp.id === 'm443' || vp.id === 'd1440') {
        chk(m.settingRowMax <= vp.setMax, `${vp.id}: F13 .imp-wb-setting-row max ${m.settingRowMax}px <= ${vp.setMax}px`);
      }

      // F10 <imp-switch> coarse hit-target & disabled-switch exemption assertions.
      if (vp.coarse) {
        chk(m.disabledSwitchHitsExempted >= 1, `${vp.id}: F10 disabled switch exemption observed`);
        chk(m.enabledSwitchCount >= 1, `${vp.id}: F10 enabled <imp-switch> observed`);
        chk(
          Boolean(m.enabledSwitchMinHit && m.enabledSwitchMinHit.w >= 44 && m.enabledSwitchMinHit.h >= 44),
          `${vp.id}: F10 enabled <imp-switch> coarse hit >= 44x44px (got ${JSON.stringify(m.enabledSwitchMinHit)})`,
        );
      }

      // Shared density_audit.ts pass (reset scrollTop so mid-scroll stuck L1/L3 headers are not counted as resting chrome).
      await cdp.evalJs(`(async () => {
        document.querySelector('#host .imp-wb-settings').scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const da = await auditLayoutDensity(densityCdp, {
        name: `settings-visual@${vp.id}`,
        mobile: vp.coarse && vp.width < 768,
        scopeSelector: '#host .imp-wb-settings',
        scrollerSelector: '#host .imp-wb-settings',
        chromeSelectors: ['#mock-topbar', '#mock-bottombar', '#host .imp-wb-settings-head'],
        minContentRatio: vp.ratioMin,
        checkHitTargets: vp.coarse,
        hitOverlapSelectors: [
          '.imp-wb-setting-chip-list',
          '.imp-wb-setting-map',
          '.imp-wb-devices-list',
          '.imp-wb-spaces-list',
        ],
        checkContrast: true,
        clsMode: 'none',
      });
      if (vp.coarse) {
        chk(da.snapshot.hitTargetsChecked > 0, `${vp.id}: density_audit checked > 0 coarse hit targets`);
      }
      chk(da.snapshot.contrastChecked > 0, `${vp.id}: density_audit checked > 0 contrast nodes`);
      chk(da.ok === true, `${vp.id} density_audit: ${JSON.stringify(da.violations)}`);

      // Capture key after-PNGs at selected viewports.
      if (vp.id === 'm375') {
        await cdp.evalJs(`document.querySelector('[data-part="config-notices"]')?.scrollIntoView({ block: 'start' })`);
        await saveShot('after_19_config_notices_m375_onedark');
        await cdp.evalJs(`document.querySelector('[data-setting-path="ui.env_vars"]')?.scrollIntoView({ block: 'center' })`);
        await saveShot('after_20_record_map_m375_onedark');
      } else if (vp.id === 'm443') {
        await cdp.evalJs(`document.querySelector('[data-setting-path="ui.env_vars"]')?.scrollIntoView({ block: 'center' })`);
        await saveShot('after_21_record_map_m443_onedark');
      } else if (vp.id === 't768') {
        await cdp.evalJs(`document.querySelector('[data-section-id="paired-devices"]')?.scrollIntoView({ block: 'start' })`);
        await saveShot('after_10_devices_t768_onedark');
      } else if (vp.id === 't1024c') {
        await cdp.evalJs(`document.querySelector('[data-section-id="ui"]')?.scrollIntoView({ block: 'start' })`);
        await saveShot('after_12_controls_t1024c_onedark');
        await cdp.evalJs(`document.querySelector('[data-setting-path="ui.env_vars"]')?.scrollIntoView({ block: 'center' })`);
        await saveShot('after_12b_controls_chips_map_t1024c_onedark');
        await cdp.evalJs(`document.querySelector('[data-setting-path="general.runtime_path"]')?.scrollIntoView({ block: 'center' })`);
        await saveShot('after_12c_long_string_t1024c_onedark');
      } else if (vp.id === 'd1440') {
        await cdp.evalJs(`document.querySelector('[data-section-id="cloud"]')?.scrollIntoView({ block: 'start' })`);
        await saveShot('after_09_cloud_d1440_onedark');
        await cdp.evalJs(`document.querySelector('[data-setting-path="ui.env_vars"]')?.scrollIntoView({ block: 'center' })`);
        await saveShot('after_22_record_map_d1440_onedark');
      }
    }
    assert.deepEqual(sweepIssues, [], `5-viewport sweep issues:\n  ${sweepIssues.join('\n  ')}`);

    // EC3: 767px vs 768px seam consistency across settings.css, spaces_settings.ts, versions.ts, provider_onboarding.ts, cloud_launcher.ts.
    const readSeam = () => cdp.evalJs<{
      verDir: string;
      spacesRowDir: string;
      spacesLinkedCols: number;
      provInpBasis: string;
      cloudTargetRatio: number;
      ov: number;
    }>(`(() => {
      const verBody = document.querySelector('.imp-wb-ver-row > [data-part="body"]');
      const spMain = document.querySelector('[data-part="member-row"] .imp-wb-spaces-row-main');
      const spLinked = document.querySelector('[data-part="linked-workbench-form"]');
      const provInp = document.querySelector('article[data-provider="codex"] .imp-wb-prov-row > imp-input');
      const cInp = document.querySelector('[data-part="cloud-settings"] [data-part="cloud-settings-target-input"]');
      const cRow = cInp?.parentElement;
      const cloudTargetRatio = cInp && cRow ? cInp.getBoundingClientRect().width / Math.max(1, cRow.getBoundingClientRect().width) : 0;
      const pg = document.querySelector('.imp-wb-settings');
      return {
        verDir: verBody ? getComputedStyle(verBody).flexDirection : '',
        spacesRowDir: spMain ? getComputedStyle(spMain).flexDirection : '',
        spacesLinkedCols: spLinked ? getComputedStyle(spLinked).gridTemplateColumns.trim().split(/\\s+/).filter(Boolean).length : 0,
        provInpBasis: provInp ? getComputedStyle(provInp).flexBasis : '',
        cloudTargetRatio,
        ov: Math.max(0, pg.scrollWidth - pg.clientWidth),
      };
    })()`);
    await setVp({ width: 767, height: 1024, coarse: true, dpr: 2 });
    const seam767 = await readSeam();
    await setVp({ width: 768, height: 1024, coarse: true, dpr: 2 });
    const seam768 = await readSeam();
    assert.equal(seam767.ov, 0, '767px seam: 0px overflow');
    assert.equal(seam768.ov, 0, '768px seam: 0px overflow');
    assert.equal(seam767.verDir, 'column', '767px seam: Versions row stacks cleanly');
    assert.equal(seam768.verDir, 'row', '768px seam: Versions row switches to horizontal at 768px (no 0.98px gap)');
    assert.equal(seam767.spacesRowDir, 'column', '767px seam: Spaces row-main stacks cleanly');
    assert.equal(seam768.spacesRowDir, 'row', '768px seam: Spaces row-main switches to horizontal at 768px');
    assert.equal(seam767.spacesLinkedCols, 1, '767px seam: Spaces linked-workbench form stacks to 1 column');
    assert.equal(seam768.spacesLinkedCols, 3, '768px seam: Spaces linked-workbench form switches to 3 columns at 768px');
    assert.equal(seam767.provInpBasis, '100%', '767px seam: Providers input full-width');
    assert.notEqual(seam768.provInpBasis, '100%', '768px seam: Providers input inline at 768px');
    assert.ok(seam767.cloudTargetRatio >= 0.95, `767px seam: Cloud input full-width (got ${seam767.cloudTargetRatio})`);
    assert.ok(seam768.cloudTargetRatio < 0.9, `768px seam: Cloud input inline at 768px (got ${seam768.cloudTargetRatio})`);

    // EC3: 600px split-pane container at 1440x900 fine.
    await setVp({ width: 1440, height: 900, coarse: false, dpr: 1, hostWidthPx: 600 });
    const m600 = await measureSweep();
    const split600Cols = await cdp.evalJs<{ portCols: number; strCols: number; boolCols: number }>(`(() => {
      const cols = (sel) => {
        const el = document.querySelector(sel);
        return el ? getComputedStyle(el).gridTemplateColumns.trim().split(/\\s+/).filter(Boolean).length : 0;
      };
      return {
        portCols: cols('[data-setting-path="ui.port"]'),
        strCols: cols('[data-setting-path="general.runtime_path"]'),
        boolCols: cols('[data-setting-path="ui.compact"]'),
      };
    })()`);
    assert.equal(m600.overflowDoc, 0, 'split600: 0px doc overflow');
    assert.equal(m600.overflowPage, 0, 'split600: 0px page overflow');
    assert.deepEqual(m600.sectionOverflows, [], 'split600: 0px section overflows');
    assert.deepEqual(m600.clippedPlaceholders, [], 'split600: 0 clipped placeholders');
    assert.equal(m600.formPanelsChecked.length, 6, 'split600: all 6 form panels checked');
    assert.deepEqual(m600.formTightGaps, [], 'split600: >= 8px stacked form gaps');
    assert.ok(m600.recordMapAddLinesChecked >= 1, 'split600: >= 1 record_map add-line checked');
    assert.equal(m600.recordMapMismatchedWidths, 0, 'split600: record_map aligned');
    assert.equal(split600Cols.portCols, 1, 'split600: F8 @container stacks non-boolean setting row to 1 column');
    assert.equal(split600Cols.strCols, 1, 'split600: F8/F24 @container stacks long string setting row to 1 column');
    assert.equal(split600Cols.boolCols, 2, 'split600: F8 boolean setting row stays 2-column (1fr auto)');
    await cdp.evalJs(`document.querySelector('[data-section-id="ui"]')?.scrollIntoView({ block: 'start' })`);
    await saveShot('after_16_split600_d1440');

    // 443x862 focused captures + routed polish verifications (Spaces My agents, stuck L3 provider head, Config Notices, Cloud, Versions, Raw TOML, QR dialog).
    await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: 'terminal-one-dark', colorScheme: 'dark' });

    // S1 polish: Spaces row-link focus-visible ring unclipped (outline-offset: -2px) + My agents 443px PNG.
    const spacesFocus = await auditFocusVisible(densityCdp, ['.imp-wb-spaces-row-link']);
    assert.equal(spacesFocus.length, 1, 'S1: .imp-wb-spaces-row-link found');
    assert.equal(spacesFocus[0]!.ok, true, `S1: unclipped focus ring on .imp-wb-spaces-row-link (${JSON.stringify(spacesFocus[0])})`);
    const linkOutlineOffset = await cdp.evalJs<string>(`(() => {
      const a = document.querySelector('.imp-wb-spaces-row-link');
      a.focus();
      return getComputedStyle(a).outlineOffset;
    })()`);
    assert.equal(linkOutlineOffset, '-2px', 'S1 polish: .imp-wb-spaces-row-link:focus-visible outline-offset is -2px');
    await cdp.evalJs(`document.querySelector('[data-part="spaces-root"]')?.scrollIntoView({ block: 'start' })`);
    await saveShot('after_04_spaces_invite_m443_onedark');

    await cdp.evalJs(`(async () => {
      const tab = document.querySelector('[data-part="spaces-root"] [data-tab-id="agents"]');
      const tabs = tab?.closest('imp-tabs');
      if (tab) tab.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const anims = tabs && typeof tabs.getAnimations === 'function' ? tabs.getAnimations({ subtree: true }) : [];
      await Promise.all(anims.map((a) => a.finished.catch(() => undefined)));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      document.querySelector('[data-part="spaces-root"]')?.scrollIntoView({ block: 'start' });
    })()`);
    const agentsTabCheck = await cdp.evalJs<{ rows: number; ov: number; clipped: number }>(`(() => {
      const sp = document.querySelector('[data-part="spaces-root"]');
      const rows = [...sp.querySelectorAll('[data-part="space-agent-row"]')];
      let clipped = 0;
      for (const r of rows) {
        if (r.scrollWidth > r.clientWidth + 1) clipped++;
      }
      return { rows: rows.length, ov: Math.max(0, sp.scrollWidth - sp.clientWidth), clipped };
    })()`);
    assert.equal(agentsTabCheck.rows, 2, 'Spaces My agents renders 2 agent rows');
    assert.equal(agentsTabCheck.ov, 0, 'Spaces My agents 0px overflow at 443px');
    assert.equal(agentsTabCheck.clipped, 0, 'Spaces My agents 0 clipped rows at 443px');
    await saveShot('after_03_spaces_agents_m443_onedark');
    await setVp({ width: 375, height: 812, coarse: true, dpr: 2, theme: 'terminal-one-dark', colorScheme: 'dark' });
    await cdp.evalJs(`document.querySelector('[data-part="spaces-root"]')?.scrollIntoView({ block: 'start' })`);
    await saveShot('after_03b_spaces_agents_m375_onedark');
    await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: 'terminal-one-dark', colorScheme: 'dark' });

    // Providers routed polish: stuck L3 .imp-wb-prov-head suppresses redundant ::before sticky-trail + 0px L1/L2 & L1/L3 overlap (F9) + Path C callback UI.
    const stuckProv = await cdp.evalJs<{
      l1BotMid: number;
      l2TopMid: number;
      l2StuckMid: string;
      l1BotDeep: number;
      l3TopDeep: number;
      l3Stuck: string;
      l3TrailAttr: string;
      l3TrailBefore: string;
      l3Height: number;
      cbPlaceholder: string;
      cbHelpText: string;
    }>(`(async () => {
      const pg = document.querySelector('.imp-wb-settings');
      const l1 = document.querySelector('[data-part="provider-onboarding"] > .imp-wb-disc-head');
      const l2 = document.querySelector('[data-part="provider-onboarding"] .imp-wb-settings-sec-head');
      const l3 = document.querySelector('article[data-provider="codex"] > .imp-wb-prov-head');
      const claudeCard = document.querySelector('article[data-provider="claude"]');
      const cbBox = document.querySelector('article[data-provider="codex"] [data-part="auth-callback-box"]');
      const cbInp = document.querySelector('article[data-provider="codex"] [data-part="auth-callback-input"]');
      const cbHelp = document.querySelector('article[data-provider="codex"] [data-part="auth-callback-help"]');
      // Step 1: scroll past codex into claude so L1 + L2 are pinned cleanly (F9 check).
      const headH = document.querySelector('.imp-wb-settings-head').getBoundingClientRect().height;
      const l1H = l1.getBoundingClientRect().height;
      const l2H = l2.getBoundingClientRect().height;
      pg.scrollTop = Math.round(pg.scrollTop + claudeCard.getBoundingClientRect().top - pg.getBoundingClientRect().top - (headH + l1H + l2H + 24));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const l1BotMid = Math.round(l1.getBoundingClientRect().bottom * 10) / 10;
      const l2TopMid = Math.round(l2.getBoundingClientRect().top * 10) / 10;
      const l2StuckMid = l2.dataset.impStickyStuck || '';
      // Step 2: scroll deep into codex card so L1 + L3 are pinned (mobile 2-level folding + sticky-trail suppression).
      pg.scrollTop = Math.round(pg.scrollTop + cbBox.getBoundingClientRect().top - pg.getBoundingClientRect().top - 220);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      return {
        l1BotMid,
        l2TopMid,
        l2StuckMid,
        l1BotDeep: Math.round(l1.getBoundingClientRect().bottom * 10) / 10,
        l3TopDeep: Math.round(l3.getBoundingClientRect().top * 10) / 10,
        l3Stuck: l3.dataset.impStickyStuck || '',
        l3TrailAttr: l3.dataset.impStickyTrail || '',
        l3TrailBefore: getComputedStyle(l3, '::before').content,
        l3Height: Math.round(l3.getBoundingClientRect().height),
        cbPlaceholder: cbInp?.placeholder || cbInp?.querySelector('input')?.placeholder || '',
        cbHelpText: cbHelp?.textContent || '',
      };
    })()`);
    assert.ok(stuckProv.l2TopMid >= stuckProv.l1BotMid - 0.5, `F9: 0px L1/L2 sticky overlap (l1Bot=${stuckProv.l1BotMid}, l2Top=${stuckProv.l2TopMid}, stuck=${stuckProv.l2StuckMid})`);
    assert.equal(stuckProv.l3Stuck, 'true', 'Providers L3 card header pins on scroll');
    assert.ok(stuckProv.l3TopDeep >= stuckProv.l1BotDeep - 0.5, `F9: 0px L1/L3 sticky overlap (l1Bot=${stuckProv.l1BotDeep}, l3Top=${stuckProv.l3TopDeep})`);
    assert.ok(stuckProv.l3TrailAttr.length > 0, 'Providers L3 card header carries data-imp-sticky-trail when folded');
    assert.equal(stuckProv.l3TrailBefore, 'none', 'Providers routed polish: stuck L3 .imp-wb-prov-head suppresses redundant ::before sticky-trail');
    assert.equal(stuckProv.cbPlaceholder, 'Paste redirect URL\u2026', 'Providers routed polish: short unclipped loopback placeholder');
    assert.ok(stuckProv.cbHelpText.includes('http://localhost:54545/callback'), 'Providers routed polish: expected origin/path moved into help copy');
    await saveShot('after_05_providers_stuck_m443_onedark');

    // Exercise hasCliPrimary: opening the API-key editor during an active Path C callback keeps save-secret non-primary.
    const cbPrimaryCheck = await cdp.evalJs<{
      cbVisible: boolean;
      saveVariant: string;
      primaryActions: string[];
    }>(`(async () => {
      const addBtn = document.querySelector('article[data-provider="codex"] [data-action="add-key"]');
      if (!addBtn) throw new Error('missing codex add-key button');
      addBtn.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const card = document.querySelector('article[data-provider="codex"]');
      const isShown = (el) => {
        if (!el || el.hidden || getComputedStyle(el).display === 'none') return false;
        const r = el.getBoundingClientRect();
        return r.width > 0 && r.height > 0;
      };
      const cbBox = card.querySelector('[data-part="auth-callback-box"]');
      const saveBtn = card.querySelector('[data-action="save-secret"]');
      const primaryActions = [...card.querySelectorAll('imp-button[variant="primary"]')]
        .filter(isShown)
        .map((b) => b.dataset.action || b.textContent.trim());
      const saveVariant = isShown(saveBtn) ? (saveBtn.variant || saveBtn.getAttribute('variant') || '') : '';
      const cbVisible = isShown(cbBox);
      card.querySelector('[data-action="cancel-secret"]')?.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return { cbVisible, saveVariant, primaryActions };
    })()`);
    assert.equal(cbPrimaryCheck.cbVisible, true, 'Path C callback remains visible while API-key editor is open');
    assert.equal(cbPrimaryCheck.saveVariant, 'secondary', 'Path C hasCliPrimary demotes save-secret to secondary');
    assert.deepEqual(cbPrimaryCheck.primaryActions, ['submit-auth-callback'], 'Path C keeps submit-auth-callback as the sole primary CTA');

    // Capture Versions, Cloud, and Config Notices + Offline & Storage at 443px.
    await cdp.evalJs(`document.querySelector('[data-section-id="versions"]')?.scrollIntoView({ block: 'start' })`);
    await saveShot('after_11_versions_m443_onedark');
    await cdp.evalJs(`document.querySelector('[data-section-id="cloud"]')?.scrollIntoView({ block: 'start' })`);
    await saveShot('after_08_cloud_m443_onedark');
    await cdp.evalJs(`document.querySelector('[data-part="config-notices"]')?.scrollIntoView({ block: 'start' })`);
    await saveShot('after_06_config_notices_m443_onedark');

    // Providers multi-step onboarding sheet routed polish: welcome-cloud-choice CTA is outline (<= 1 primary CTA per step).
    const obRes = await cdp.evalJs<{ cloudVariant: string; primaryCount: number; ov: number }>(`(async () => {
      document.querySelector('[data-action="open-onboarding"]')?.click();
      const deadline = Date.now() + 2000;
      let sheet = null;
      while (Date.now() < deadline) {
        sheet = document.querySelector('.imp-wb-ob-sheet');
        if (sheet && sheet.open && sheet.dataset.state !== 'entering') break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const cBtn = sheet.querySelector('[data-part="welcome-cloud-choice"] [data-action="open-cloud-launcher"]');
      const visPrim = [...sheet.querySelectorAll('imp-button[variant="primary"]')].filter((b) => {
        const r = b.getBoundingClientRect();
        return getComputedStyle(b).display !== 'none' && r.width > 0 && r.height > 0;
      }).length;
      const ov = Math.max(0, sheet.scrollWidth - sheet.clientWidth);
      sheet.close();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return { cloudVariant: cBtn?.variant || cBtn?.getAttribute('variant') || '', primaryCount: visPrim, ov };
    })()`);
    assert.equal(obRes.cloudVariant, 'outline', 'Providers routed polish: welcome-cloud-choice button is outline, not primary');
    assert.ok(obRes.primaryCount <= 1, `Providers onboarding step has <= 1 primary CTA (got ${obRes.primaryCount})`);
    assert.equal(obRes.ov, 0, 'Providers onboarding sheet 0px overflow');

    // Raw TOML dialog (F22): wait for full transition settle (opacity === '1') before capture.
    await cdp.evalJs(`document.querySelector('[data-action="view-toml"]')?.click()`);
    const tomlSettled = await waitDialogSettled('#workbench-settings-toml-dialog');
    assert.equal(tomlSettled.opacity, '1', 'Raw TOML dialog settled at opacity 1');
    assert.notEqual(tomlSettled.bg, 'rgba(0, 0, 0, 0)', 'Raw TOML dialog has opaque surface background');
    const tomlMeta = await cdp.evalJs<{ pathText: string; actionsFlex: string }>(`(() => {
      const dlg = document.querySelector('#workbench-settings-toml-dialog');
      const p = dlg.querySelector('.imp-wb-settings-path');
      const a = dlg.querySelector('.imp-wb-toml-actions');
      return { pathText: p?.textContent?.trim() || '', actionsFlex: a ? getComputedStyle(a).flex : '' };
    })()`);
    assert.ok(tomlMeta.pathText.endsWith('live_config.toml'), `F22: Raw TOML path preserves filename (${tomlMeta.pathText})`);
    assert.match(tomlMeta.actionsFlex, /^0 0 auto/, `F22: Raw TOML actions flex: 0 0 auto (${tomlMeta.actionsFlex})`);
    await saveShot('after_07_raw_toml_m443_onedark');
    await cdp.evalJs(`document.querySelector('#workbench-settings-toml-dialog')?.close()`);

    // Connect Phone QR pairing dialog (F18): wait for enter transition settle, generate QR offer, and inspect meta gap.
    await cdp.evalJs(`document.querySelector('[data-action="pair-device"]')?.click()`);
    const pairSettled = await waitDialogSettled('#workbench-settings-pair-dialog');
    assert.equal(pairSettled.opacity, '1', 'Pair QR dialog settled at opacity 1');
    assert.notEqual(pairSettled.bg, 'rgba(0, 0, 0, 0)', 'Pair QR dialog has opaque surface background');
    const pairOffer = await cdp.evalJs<{ offerVis: boolean; hasQrSvg: boolean; metaGapPx: number; labelText: string }>(`(async () => {
      const dlg = document.querySelector('#workbench-settings-pair-dialog');
      const genBtn = dlg?.querySelector('[data-action="pair-generate"]');
      if (!genBtn) throw new Error('missing pair-generate button');
      genBtn.click();
      const deadline = Date.now() + 2000;
      let offer = null;
      while (Date.now() < deadline) {
        offer = dlg.querySelector('[data-part="pair-offer"]');
        if (offer && !offer.hidden && getComputedStyle(offer).display !== 'none') break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const metaLeft = dlg.querySelector('.imp-wb-pair-meta-left');
      const lbl = dlg.querySelector('[data-part="pair-offer-label"]');
      const qr = dlg.querySelector('[data-part="pair-qr"]');
      return {
        offerVis: Boolean(offer && !offer.hidden && getComputedStyle(offer).display !== 'none'),
        hasQrSvg: Boolean(qr && !qr.hidden && qr.querySelector('svg')),
        metaGapPx: metaLeft ? (parseFloat(getComputedStyle(metaLeft).columnGap) || 0) : 0,
        labelText: lbl && !lbl.hidden ? (lbl.textContent?.trim() || '') : '',
      };
    })()`);
    assert.equal(pairOffer.offerVis, true, 'F18: Pair QR offer rendered after Generate code');
    assert.equal(pairOffer.hasQrSvg, true, 'F18: Pair QR SVG rendered');
    assert.ok(pairOffer.metaGapPx >= 4, `F18: .imp-wb-pair-meta-left gap >= 4px (got ${pairOffer.metaGapPx})`);
    assert.equal(pairOffer.labelText, 'Phone', 'F18: Pair QR offer label rendered beside scope badge');
    await saveShot('after_19_pair_qr_m443_onedark');
    await cdp.evalJs(`(async () => {
      const dlg = document.querySelector('#workbench-settings-pair-dialog');
      const done = dlg?.querySelector('[data-action="pair-done"]');
      if (done) done.click(); else dlg?.close();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    // F6 disabled button contrast across terminal-one-dark dark, default light, default dark, and data-contrast="more".
    // Insert disabled primary/danger <imp-button>s temporarily + disable both pressed and unpressed .imp-wb-prov-seg-btn.
    await cdp.evalJs(`(() => {
      const pg = document.querySelector('.imp-wb-settings-body');
      const probe = document.createElement('div');
      probe.id = 'sv4-contrast-probe';
      const bp = document.createElement('imp-button');
      bp.variant = 'primary'; bp.size = 'sm'; bp.disabled = true; bp.textContent = 'Join space';
      bp.id = 'sv4-dis-primary';
      const bd = document.createElement('imp-button');
      bd.variant = 'danger'; bd.size = 'sm'; bd.disabled = true; bd.textContent = 'Remove';
      bd.id = 'sv4-dis-danger';
      probe.append(bp, bd);
      pg.prepend(probe);
      const segPressed = document.querySelector('.imp-wb-prov-seg-btn[aria-pressed="true"]');
      if (segPressed) { segPressed.disabled = true; segPressed.id = 'sv4-dis-seg-pressed'; }
      const segUnpressed = document.querySelector('.imp-wb-prov-seg-btn[aria-pressed="false"]');
      if (segUnpressed) { segUnpressed.disabled = true; segUnpressed.id = 'sv4-dis-seg-unpressed'; }
    })()`);

    const themeMatrix = [
      { id: 'tod_dark', theme: 'terminal-one-dark', scheme: 'dark', contrast: 'normal' },
      { id: 'def_light', theme: 'default', scheme: 'light', contrast: 'normal' },
      { id: 'def_dark', theme: 'default', scheme: 'dark', contrast: 'normal' },
      { id: 'tod_more', theme: 'terminal-one-dark', scheme: 'dark', contrast: 'more' },
    ] as const;

    for (const tm of themeMatrix) {
      await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: tm.theme, colorScheme: tm.scheme, contrast: tm.contrast });
      const samples = await measureContrastOf([
        ['disabled-primary', '#sv4-dis-primary'],
        ['disabled-danger', '#sv4-dis-danger'],
        ['disabled-prov-seg-pressed', '#sv4-dis-seg-pressed'],
        ['disabled-prov-seg-unpressed', '#sv4-dis-seg-unpressed'],
      ]);
      for (const s of samples) {
        assert.equal(s.opacity, '1', `${tm.id} ${s.label}: opacity must be 1 (got ${s.opacity})`);
        assert.ok(s.ratio >= DENSITY_BUDGETS.contrastNormalMin, `${tm.id} ${s.label}: contrast ${s.ratio}:1 >= 4.5:1`);
      }
      await cdp.evalJs(`(async () => {
        document.querySelector('#host .imp-wb-settings').scrollTop = 0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      })()`);
      const tda = await auditLayoutDensity(densityCdp, {
        name: `settings-visual-theme@${tm.id}`,
        mobile: true,
        scopeSelector: '#host .imp-wb-settings',
        scrollerSelector: '#host .imp-wb-settings',
        chromeSelectors: ['#mock-topbar', '#mock-bottombar', '#host .imp-wb-settings-head'],
        minContentRatio: 0.65,
        checkHitTargets: false,
        checkContrast: true,
        clsMode: 'none',
      });
      assert.ok(tda.snapshot.contrastChecked > 0, `${tm.id}: density_audit checked > 0 contrast nodes`);
      assert.equal(tda.ok, true, `${tm.id} density_audit: ${JSON.stringify(tda.violations)}`);
      if (tm.id === 'def_light') {
        await cdp.evalJs(`document.getElementById('sv4-contrast-probe')?.remove(); document.querySelector('.imp-wb-settings').scrollTop = 0;`);
        await saveShot('after_13_default_light_m443');
        await setVp({ width: 1440, height: 900, coarse: false, dpr: 1, theme: 'default', colorScheme: 'light' });
        await saveShot('after_14_default_light_d1440');
        // Re-add contrast probe for remaining themeMatrix iterations.
        await cdp.evalJs(`(() => {
          const pg = document.querySelector('.imp-wb-settings-body');
          const probe = document.createElement('div');
          probe.id = 'sv4-contrast-probe';
          const bp = document.createElement('imp-button');
          bp.variant = 'primary'; bp.size = 'sm'; bp.disabled = true; bp.textContent = 'Join space'; bp.id = 'sv4-dis-primary';
          const bd = document.createElement('imp-button');
          bd.variant = 'danger'; bd.size = 'sm'; bd.disabled = true; bd.textContent = 'Remove'; bd.id = 'sv4-dis-danger';
          probe.append(bp, bd);
          pg.prepend(probe);
        })()`);
      }
    }
    await cdp.evalJs(`document.getElementById('sv4-contrast-probe')?.remove()`);

    // RTL check (F23 + S2b logo-hex RTL isolation + S2d 375px Config Notices & record_map subgrid RTL).
    await setVp({ width: 375, height: 812, coarse: true, dpr: 2, theme: 'terminal-one-dark', colorScheme: 'dark', dir: 'rtl' });
    const rtl375 = await measureSweep();
    assert.equal(rtl375.overflowDoc, 0, 'RTL 375px: 0px doc overflow');
    assert.equal(rtl375.overflowPage, 0, 'RTL 375px: 0px page overflow');
    assert.deepEqual(rtl375.sectionOverflows, [], `RTL 375px: 0px section overflows (${rtl375.sectionOverflows.join(',')})`);
    assert.equal(rtl375.recordMapMismatchedWidths, 0, 'RTL 375px: record_map Key/Value widths match <= 1px');
    assert.deepEqual(rtl375.recordMapAlignmentDeltas, [], `RTL 375px: record_map subgrid aligned <= 1px (${rtl375.recordMapAlignmentDeltas.join(',')})`);
    assert.equal(rtl375.disabledRecordMapSpanOk, true, 'RTL 375px: disabled record_map spans cleanly');

    await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: 'terminal-one-dark', colorScheme: 'dark', dir: 'rtl' });
    const rtlCheck = await cdp.evalJs<{ ov: number; pathDir: string; pathBidi: string; hexDir: string; hexBidi: string }>(`(() => {
      const pg = document.querySelector('.imp-wb-settings');
      const p = pg.querySelector('[data-part="file-caption"]');
      const hx = pg.querySelector('.imp-wb-logo-hex input');
      const pcs = getComputedStyle(p);
      const hcs = getComputedStyle(hx);
      return {
        ov: Math.max(0, pg.scrollWidth - pg.clientWidth),
        pathDir: pcs.direction,
        pathBidi: pcs.unicodeBidi,
        hexDir: hcs.direction,
        hexBidi: hcs.unicodeBidi,
      };
    })()`);
    assert.equal(rtlCheck.ov, 0, 'RTL: 0px overflow');
    assert.equal(rtlCheck.pathDir, 'ltr', 'F23 RTL: config path direction ltr');
    assert.equal(rtlCheck.pathBidi, 'isolate', 'F23 RTL: config path unicode-bidi isolate');
    assert.equal(rtlCheck.hexDir, 'ltr', 'S2b RTL: .imp-wb-logo-hex input direction ltr');
    assert.equal(rtlCheck.hexBidi, 'isolate', 'S2b RTL: .imp-wb-logo-hex input unicode-bidi isolate');
    const rtl443 = await measureSweep();
    assert.deepEqual(rtl443.recordMapAlignmentDeltas, [], `RTL 443px: record_map subgrid aligned <= 1px (${rtl443.recordMapAlignmentDeltas.join(',')})`);
    assert.equal(rtl443.disabledRecordMapSpanOk, true, 'RTL 443px: disabled record_map spans cleanly');
    await cdp.evalJs(`document.querySelector('[data-setting-group="ui.logo"]')?.scrollIntoView({ block: 'center' })`);
    await saveShot('after_15_rtl_m443');

    // S2d EC3: 443x862 dpr:2.44 #mock-topbar (53px) -> .imp-wb-settings-head subpixel seam pixel scan (dark & light).
    const decodePng = (base64: string): { width: number; height: number; bpp: number; data: Buffer } => {
      const buf = Buffer.from(base64, 'base64');
      let off = 8;
      let width = 0;
      let height = 0;
      let colorType = 0;
      const idats: Buffer[] = [];
      while (off + 8 <= buf.length) {
        const len = buf.readUInt32BE(off);
        const type = buf.subarray(off + 4, off + 8).toString('ascii');
        const chunk = buf.subarray(off + 8, off + 8 + len);
        off += 12 + len;
        if (type === 'IHDR') {
          width = chunk.readUInt32BE(0);
          height = chunk.readUInt32BE(4);
          colorType = chunk[9]!;
        } else if (type === 'IDAT') {
          idats.push(chunk);
        } else if (type === 'IEND') {
          break;
        }
      }
      const bpp = colorType === 6 ? 4 : 3;
      const stride = width * bpp;
      const raw = inflateSync(Buffer.concat(idats));
      const data = Buffer.allocUnsafe(height * stride);
      for (let y = 0; y < height; y++) {
        const filter = raw[y * (stride + 1)]!;
        const src = y * (stride + 1) + 1;
        const dst = y * stride;
        for (let x = 0; x < stride; x++) {
          const v = raw[src + x]!;
          const a = x >= bpp ? data[dst + x - bpp]! : 0;
          const b = y > 0 ? data[dst - stride + x]! : 0;
          const c = x >= bpp && y > 0 ? data[dst - stride + x - bpp]! : 0;
          let pred = 0;
          if (filter === 1) pred = a;
          else if (filter === 2) pred = b;
          else if (filter === 3) pred = (a + b) >> 1;
          else if (filter === 4) {
            const p = a + b - c;
            const pa = Math.abs(p - a);
            const pb = Math.abs(p - b);
            const pc = Math.abs(p - c);
            pred = pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
          }
          data[dst + x] = (v + pred) & 0xff;
        }
      }
      return { width, height, bpp, data };
    };

    for (const seamCase of [
      { id: 'dark', theme: 'terminal-one-dark', scheme: 'dark' },
      { id: 'light', theme: 'default', scheme: 'light' },
    ] as const) {
      await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: seamCase.theme, colorScheme: seamCase.scheme, dir: 'ltr' });
      const seamProbe = await cdp.evalJs<{
        tbBottom: number;
        headTop: number;
        headShadow: string;
        tbBgRgb: [number, number, number];
        headBgRgb: [number, number, number];
        tbBorderRgb: [number, number, number];
        probeRgb: [number, number, number];
      }>(`(async () => {
        const pg = document.querySelector('.imp-wb-settings');
        const body = document.querySelector('.imp-wb-settings-body');
        const tb = document.getElementById('mock-topbar');
        const head = document.querySelector('.imp-wb-settings-head');
        document.getElementById('s2d-seam-bright')?.remove();
        const bright = document.createElement('div');
        bright.id = 's2d-seam-bright';
        // High-contrast contrasting strip scrolled right underneath #mock-topbar -> .imp-wb-settings-head seam.
        bright.style.cssText = 'box-sizing:border-box;block-size:260px;background:var(--imp-danger);color:var(--imp-on-danger);font-weight:700;padding:8px;';
        bright.textContent = 'SEAM BLEED PROBE '.repeat(24);
        body.prepend(bright);
        pg.scrollTop = 60;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
        const toRgb = (css, baseRgb) => {
          const cv = document.createElement('canvas');
          cv.width = 1; cv.height = 1;
          const ctx = cv.getContext('2d', { willReadFrequently: true });
          if (baseRgb) {
            ctx.fillStyle = 'rgb(' + baseRgb[0] + ',' + baseRgb[1] + ',' + baseRgb[2] + ')';
            ctx.fillRect(0, 0, 1, 1);
          }
          ctx.fillStyle = css;
          ctx.fillRect(0, 0, 1, 1);
          const d = ctx.getImageData(0, 0, 1, 1).data;
          return [d[0], d[1], d[2]];
        };
        const tbCs = getComputedStyle(tb);
        const headCs = getComputedStyle(head);
        const brCs = getComputedStyle(bright);
        const tbBgRgb = toRgb(tbCs.backgroundColor, null);
        return {
          tbBottom: tb.getBoundingClientRect().bottom,
          headTop: head.getBoundingClientRect().top,
          headShadow: headCs.boxShadow,
          tbBgRgb,
          headBgRgb: toRgb(headCs.backgroundColor, null),
          tbBorderRgb: toRgb(tbCs.borderBottomColor, tbBgRgb),
          probeRgb: toRgb(brCs.backgroundColor, null),
        };
      })()`);
      assert.notEqual(seamProbe.headShadow, 'none', `S2d ${seamCase.id}: .imp-wb-settings-head must have upward seam-seal box-shadow`);
      assert.match(seamProbe.headShadow, /0px\s+-2px\s+0px/, `S2d ${seamCase.id}: expected 0px -2px 0px box-shadow (got ${seamProbe.headShadow})`);
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png' }) as { data: string };
      if (seamCase.id === 'dark' && SHOT_DIR) {
        writeFileSync(join(SHOT_DIR, 'after_23_topbar_seam_m443_onedark.png'), Buffer.from(shot.data, 'base64'));
      }
      const png = decodePng(shot.data);
      const scale = png.width / 443;
      const y0 = Math.max(0, Math.floor((seamProbe.tbBottom - 2.5) * scale));
      const y1 = Math.min(png.height - 1, Math.ceil((seamProbe.headTop + 2.5) * scale));
      const x0 = Math.floor(24 * scale);
      const x1 = Math.floor(400 * scale);
      const allowed = [seamProbe.tbBgRgb, seamProbe.headBgRgb, seamProbe.tbBorderRgb];
      const dist = (r: number, g: number, b: number, ref: readonly [number, number, number]): number =>
        Math.abs(r - ref[0]) + Math.abs(g - ref[1]) + Math.abs(b - ref[2]);
      let bleedPixels = 0;
      let sawBorderRow = false;
      const borderVsTb = dist(seamProbe.tbBorderRgb[0], seamProbe.tbBorderRgb[1], seamProbe.tbBorderRgb[2], seamProbe.tbBgRgb);
      const borderVsHead = dist(seamProbe.tbBorderRgb[0], seamProbe.tbBorderRgb[1], seamProbe.tbBorderRgb[2], seamProbe.headBgRgb);
      const minBorderDelta = Math.min(borderVsTb, borderVsHead);
      for (let y = y0; y <= y1; y++) {
        let borderHits = 0;
        for (let x = x0; x < x1; x++) {
          const i = (y * png.width + x) * png.bpp;
          const r = png.data[i]!;
          const g = png.data[i + 1]!;
          const b = png.data[i + 2]!;
          const minAllowedDist = Math.min(...allowed.map((ref) => dist(r, g, b, ref)));
          const probeDist = dist(r, g, b, seamProbe.probeRgb);
          // Any pixel pulling toward the scrolled danger strip (> 18 away from all chrome colors) is a seam bleed.
          if (minAllowedDist > 18 && probeDist < minAllowedDist * 3) bleedPixels += 1;
          // Detect #mock-topbar's bottom border row (distinct from both surfaces, close to composited tbBorderRgb).
          const dBorder = dist(r, g, b, seamProbe.tbBorderRgb);
          const dTb = dist(r, g, b, seamProbe.tbBgRgb);
          const dHead = dist(r, g, b, seamProbe.headBgRgb);
          if (minBorderDelta >= 8 && dBorder < dTb && dBorder < dHead && dBorder <= 24) borderHits += 1;
        }
        if (borderHits >= (x1 - x0) * 0.5) sawBorderRow = true;
      }
      await cdp.evalJs(`document.getElementById('s2d-seam-bright')?.remove(); document.querySelector('.imp-wb-settings').scrollTop = 0;`);
      assert.equal(bleedPixels, 0, `S2d ${seamCase.id}: detected ${bleedPixels} scrolled bleed pixels across 443x862 dpr:2.44 #mock-topbar -> .imp-wb-settings-head seam (y=${y0}..${y1})`);
      assert.equal(sawBorderRow, true, `S2d ${seamCase.id}: #mock-topbar bottom border must remain visible above .imp-wb-settings-head shadow`);
    }

    // forced-colors: active check (F27(c) + S1 invite banner border + S2d head box-shadow: none).
    await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: 'terminal-one-dark', colorScheme: 'dark', dir: 'ltr' });
    await cdp.send('Emulation.setEmulatedMedia', { media: 'screen', features: [{ name: 'forced-colors', value: 'active' }] });
    const fcRes = await cdp.evalJs<{ headBg: string; headShadow: string; ov: number; inviteBorderColors: string[]; highlightColor: string }>(`(async () => {
      await new Promise((r) => requestAnimationFrame(r));
      const pg = document.querySelector('.imp-wb-settings');
      const head = document.querySelector('.imp-wb-settings-head');
      const inv = document.querySelector('.imp-wb-spaces-invite');
      const ics = inv && !inv.hidden && getComputedStyle(inv).display !== 'none' ? getComputedStyle(inv) : null;
      const ref = document.createElement('span');
      ref.style.borderTop = '1px solid Highlight';
      pg.append(ref);
      const highlightColor = getComputedStyle(ref).borderTopColor;
      ref.remove();
      const hcs = getComputedStyle(head);
      return {
        headBg: hcs.backgroundColor,
        headShadow: hcs.boxShadow,
        ov: Math.max(0, pg.scrollWidth - pg.clientWidth),
        inviteBorderColors: ics ? [ics.borderTopColor, ics.borderRightColor, ics.borderBottomColor, ics.borderLeftColor] : [],
        highlightColor,
      };
    })()`);
    const fcControls = await auditForcedColorsPaddingBox(densityCdp, '#host .imp-wb-settings');
    await cdp.send('Emulation.setEmulatedMedia', { media: 'screen', features: [] });
    assert.notEqual(fcRes.headBg, 'rgba(0, 0, 0, 0)', 'forced-colors: sticky header stays opaque');
    assert.equal(fcRes.headShadow, 'none', 'forced-colors: S2d .imp-wb-settings-head clears box-shadow');
    assert.equal(fcRes.ov, 0, 'forced-colors: 0px overflow');
    assert.equal(fcRes.inviteBorderColors.length, 4, 'forced-colors: .imp-wb-spaces-invite visible');
    assert.ok(
      fcRes.inviteBorderColors.every((c) => c === fcRes.inviteBorderColors[0] && c === fcRes.highlightColor),
      `forced-colors: .imp-wb-spaces-invite has 4 uniform Highlight borders (got ${fcRes.inviteBorderColors.join(' / ')}, expected ${fcRes.highlightColor})`,
    );
    for (const s of fcControls) {
      assert.equal(s.ok, true, `forced-colors control check: ${s.selector} ${s.reason}`);
    }

    // 5 states check: empty filter, offline, loading, error.
    const statesRes = await cdp.evalJs<{ emptyVis: boolean; offlineDisabled: boolean; loadingVis: boolean; errorBeforeReject: boolean; errorVis: boolean }>(`(async () => {
      const { q, offlineSig } = window.__svCtx;
      q.value = 'zzzz_no_matching_setting_9999';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const emptyEl = document.querySelector('[data-empty="true"] imp-state-card[kind="empty"]');
      const emptyVis = Boolean(emptyEl && getComputedStyle(emptyEl).display !== 'none');
      q.value = '';
      offlineSig.value = true;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const restartBtn = document.querySelector('[data-action="restart-server"]');
      const offlineDisabled = Boolean(restartBtn && restartBtn.disabled);
      offlineSig.value = false;

      // Mount a brief loading & error instance to confirm loading and error states render cleanly.
      const { signal, settingsMod } = window.__mod;
      const errHost = document.createElement('div');
      document.getElementById('host').append(errHost);
      const ac2 = new AbortController();
      let rejectLoad = null;
      const s2 = signal(null), q2 = signal(''), m2 = signal(false), sec2 = signal('');
      settingsMod.mountWorkbenchSettings(errHost, {
        api: {
          getSettings: () => new Promise((_, rej) => { rejectLoad = rej; }),
          getRawSettings: async () => ({ file: { path: '/opt/impromptu/config.toml', exists: false, writable: false, baseHash: '', overrideCount: 0 }, toml: '' }),
          patchSettings: async () => ({ ok: false, error: 'offline' }),
          requestRestart: async () => false,
        },
        snapshot: s2, query: q2, modifiedOnly: m2, section: sec2,
        setQuery: (v) => { q2.value = v; }, setModifiedOnly: (v) => { m2.value = v; },
        onSnapshotCommitted: () => {}, signal: ac2.signal,
      });
      const loadDeadline = Date.now() + 1000;
      let loadingVis = false;
      while (Date.now() < loadDeadline) {
        const loadEl = errHost.querySelector('.imp-wb-settings-loading');
        if (loadEl && !loadEl.hidden && getComputedStyle(loadEl).display !== 'none') {
          loadingVis = true;
          break;
        }
        await new Promise((r) => setTimeout(r, 25));
      }
      const isErrCardVis = () => {
        const el = errHost.querySelector('imp-state-card[kind="error"]');
        if (!el || el.hidden) return false;
        for (let c = el; c && c !== document.documentElement; c = c.parentElement) {
          if (getComputedStyle(c).display === 'none') return false;
        }
        return true;
      };
      const errorBeforeReject = isErrCardVis();
      rejectLoad(new Error('Simulated network error'));
      const errDeadline = Date.now() + 1000;
      let errVis = false;
      while (Date.now() < errDeadline) {
        if (isErrCardVis()) { errVis = true; break; }
        await new Promise((r) => setTimeout(r, 25));
      }
      ac2.abort();
      errHost.remove();
      return { emptyVis, offlineDisabled, loadingVis, errorBeforeReject, errorVis: errVis };
    })()`);
    assert.equal(statesRes.emptyVis, true, '5 states: empty filter state visible');
    assert.equal(statesRes.offlineDisabled, true, '5 states: offline disables Restart');
    assert.equal(statesRes.loadingVis, true, '5 states: loading state visible');
    assert.equal(statesRes.errorBeforeReject, false, '5 states: error card absent before rejectLoad');
    assert.equal(statesRes.errorVis, true, '5 states: error state visible');

    assert.deepEqual(await cdp.evalJs<string[]>('window.__cspViolations'), [], '0 CSP violations');
  });

  it('2. permanently locks F25 (approval card coarse hits) & F26 (.imp-wb-nav-btn:disabled contrast + boot.css font)', async () => {
    await navigateFresh();

    // --- F25: Approval card coarse hit targets at 375x812 & 443x862 ---
    await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: 'terminal-one-dark', colorScheme: 'dark', showShellChrome: false });
    await cdp.evalJs(`(async () => {
      const { approvalsMod } = window.__mod;
      const ac = new AbortController();
      window.__f25Ac = ac;
      const longDomain = 'alpha-release-artifacts.staging-cluster-01.us-west.internal-mirror.example.com';
      const ctrl = approvalsMod.createWorkbenchApprovals({
        doc: document,
        signal: ac.signal,
        fetchPending: async () => ({
          ok: true,
          status: 200,
          items: [{
            id: 'apr_f25',
            nodeVersion: 1,
            status: 'pending',
            agent: 'agent:worker-net',
            tool: 'run_shell_command',
            scope: 'net:' + longDomain,
            action: 'net',
            target: longDomain,
            domain: longDomain,
            command: 'curl -fsSL https://' + longDomain + '/v1/checksums.txt',
            reason: 'Verify release checksums from the upstream artifact mirror before staging.',
            ttlSecs: 1800,
            choices: ['allow_once', 'allow_session', 'amend', 'deny'],
            decision: null,
            grantKind: null,
            oneShot: null,
            grantId: null,
            expiresAt: null,
            taskId: 'task-42',
            taskTitle: 'Verify release checksums',
            requiredApprovals: null,
            approvalCount: null,
            approvalRule: null,
            eligibleCount: null,
            rejectCount: null,
            updatedMs: Date.now() - 2000,
          }],
        }),
        respond: async () => ({ ok: true, item: null }),
      });
      document.getElementById('host').replaceChildren(ctrl.element);
      await ctrl.refresh({ forceProbe: true });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    for (const [id, w, h, dpr] of [['m375', 375, 812, 2], ['m443', 443, 862, 2.44]] as const) {
      await setVp({ width: w, height: h, coarse: true, dpr, theme: 'terminal-one-dark', colorScheme: 'dark', showShellChrome: false });
      const f25 = await cdp.evalJs<{
        domainW: number; domainH: number;
        amendW: number; amendH: number;
        domainClipped: boolean; amendClipped: boolean;
        overlaps: string[]; ov: number;
      }>(`(() => {
        const card = document.getElementById('imp-wb-approval');
        const dom = card.querySelector('.imp-wb-approval-domain');
        const am = card.querySelector('.imp-wb-approval-amend-summary');
        const dr = dom.getBoundingClientRect();
        const ar = am.getBoundingClientRect();
        const cr = card.getBoundingClientRect();
        const domainClipped = dr.left < cr.left - 1 || dr.right > cr.right + 1 || dr.top < cr.top - 1 || dr.bottom > cr.bottom + 1;
        const amendClipped = ar.left < cr.left - 1 || ar.right > cr.right + 1 || ar.top < cr.top - 1 || ar.bottom > cr.bottom + 1;
        const targets = [...card.querySelectorAll('button, summary, imp-button')].filter((e) => {
          const r = e.getBoundingClientRect();
          return getComputedStyle(e).display !== 'none' && r.width > 0 && r.height > 0;
        });
        const overlaps = [];
        for (let i = 0; i < targets.length; i++) {
          const a = targets[i].getBoundingClientRect();
          for (let j = i + 1; j < targets.length; j++) {
            if (targets[i].contains(targets[j]) || targets[j].contains(targets[i])) continue;
            const b = targets[j].getBoundingClientRect();
            const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
            const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
            if (ox > 1.5 && oy > 1.5) overlaps.push(targets[i].className + 'x' + targets[j].className);
          }
        }
        return {
          domainW: Math.round(dr.width), domainH: Math.round(dr.height),
          amendW: Math.round(ar.width), amendH: Math.round(ar.height),
          domainClipped, amendClipped, overlaps,
          ov: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
        };
      })()`);
      assert.ok(f25.domainW >= 44 && f25.domainH >= 44, `F25 ${id}: .imp-wb-approval-domain >= 44x44px (got ${f25.domainW}x${f25.domainH})`);
      assert.ok(f25.amendW >= 44 && f25.amendH >= 44, `F25 ${id}: .imp-wb-approval-amend-summary >= 44x44px (got ${f25.amendW}x${f25.amendH})`);
      assert.equal(f25.domainClipped, false, `F25 ${id}: .imp-wb-approval-domain unclipped`);
      assert.equal(f25.amendClipped, false, `F25 ${id}: .imp-wb-approval-amend-summary unclipped`);
      assert.deepEqual(f25.overlaps, [], `F25 ${id}: 0 coarse hit overlaps`);
      assert.equal(f25.ov, 0, `F25 ${id}: 0px overflow`);
      if (id === 'm443') await saveShot('after_17_approvals_f25_m443');
    }
    await cdp.evalJs(`if (window.__f25Ac) window.__f25Ac.abort(); document.getElementById('host').replaceChildren();`);

    // --- F26: #imp-wb-nav-customize .imp-wb-nav-btn:disabled contrast + boot.css font ---
    await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme: 'terminal-one-dark', colorScheme: 'dark', showShellChrome: false });
    await cdp.evalJs(`(async () => {
      const { signal, bottombarMod, pagesMod } = window.__mod;
      const ac = new AbortController();
      window.__f26Ac = ac;
      const mkP = (id, nav, navOrder) => pagesMod.normalizeWorkbenchPageInput({
        id,
        plugin: 'p_' + id,
        title: id[0].toUpperCase() + id.slice(1),
        icon: 'file',
        nav,
        navOrder,
        mode: 'module',
        layout: 'pane',
        widget: 'p_' + id + '.' + id,
      });
      const pages = signal([
        mkP('chat', 'primary', 10),
        mkP('tasks', 'primary', 20),
        mkP('diff', 'none', 30),
        pagesMod.SETTINGS_PAGE_DESCRIPTOR,
      ]);
      const layout = signal(null);
      const bbHost = document.createElement('div');
      document.getElementById('host').append(bbHost);
      const bb = bottombarMod.mountWorkbenchBottombar(bbHost, {
        view: signal('settings'),
        pages,
        pendingRestartCount: signal(0),
        keyboardOpen: signal(false),
        navigateView: () => {},
        dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) },
        signal: ac.signal,
        navLayout: {
          layout,
          onSetPinned: () => true,
          onStep: () => true,
          onReorder: () => true,
          onReset: () => true,
        },
      });
      await bb.openCustomize(bb.customizeButton);
      const deadline = Date.now() + 2000;
      while (Date.now() < deadline) {
        const ov = document.querySelector('[data-part="nav-customize-overlay"]');
        if (ov && ov.dataset.state !== 'entering') break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);

    for (const [id, theme, scheme] of [
      ['tod_dark', 'terminal-one-dark', 'dark'],
      ['def_light', 'default', 'light'],
      ['def_dark', 'default', 'dark'],
    ] as const) {
      await setVp({ width: 443, height: 862, coarse: true, dpr: 2.44, theme, colorScheme: scheme, showShellChrome: false });
      const samples = await measureContrastOf([
        ['nav-btn-disabled', '[data-part="nav-customize-overlay"] .imp-wb-nav-btn[data-action="nav-reset"]:disabled'],
      ]);
      assert.equal(samples[0]!.opacity, '1', `F26 ${id}: .imp-wb-nav-btn:disabled opacity === 1`);
      assert.ok(
        samples[0]!.ratio >= DENSITY_BUDGETS.contrastNormalMin,
        `F26 ${id}: .imp-wb-nav-btn:disabled contrast ${samples[0]!.ratio}:1 >= 4.5:1`,
      );
      if (id === 'tod_dark') {
        const headingFont = await cdp.evalJs<string>(`(() => {
          const ov = document.querySelector('[data-part="nav-customize-overlay"]');
          const h = ov.querySelector('h2, [data-part="title"], .imp-wb-nav-section-label');
          return h ? getComputedStyle(h).fontFamily : '';
        })()`);
        assert.ok(headingFont.length > 0, 'F26: nav-customize heading present with computed fontFamily');
        assert.equal(/times/i.test(headingFont), false, `F26: boot.css loaded sans/mono heading font (got ${headingFont})`);
        await saveShot('after_18_nav_customize_f26_m443');
      }
    }
    await cdp.evalJs(`if (window.__f26Ac) window.__f26Ac.abort()`);

    assert.deepEqual(pageErrors, [], `0 page errors: ${pageErrors.join(' | ')}`);
    assert.deepEqual(consoleErrors, [], `0 console errors: ${consoleErrors.join(' | ')}`);
    assert.deepEqual(httpErrors, [], `0 HTTP errors: ${httpErrors.join(' | ')}`);
  });
});
