// Headless-Chrome CDP verification for hierarchical sticky sections in Workbench Settings (task-511).
// Covers 1/2/3-level cat -> sec -> grp pinning & push-off below .imp-wb-settings-head, mobile 2-level
// folding, collapse-while-stuck anchoring, content-visibility:auto & deferred lazy categories,
// Keyboard Shortcuts 4-level folding + recorder focus, Devices/Providers/Versions <imp-section sticky>,
// iOS --imp-reserve-top, omnibox/search jump, open <imp-select> overlay layering, forced-colors,
// LTR/RTL, light/dark, 125% text scale, and layout density budgets.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  auditLayoutDensity,
  type DensityCdpEval,
} from '../../../../clients/web/tests/density_audit.ts';
import type {
  SettingControlKind,
  SettingFieldView,
  SettingsCategoryId,
  SettingsSectionView,
  SettingsSnapshot,
} from '../settings.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'clients', 'web');
const WB_UI_DIR = join(REPO_ROOT, 'packages', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const SHOTS_DIR = process.env['IMP_SHOTS_DIR']?.trim() || '';
const CHROME = findChromeBin();
const SKIP_CDP = !CHROME && !REQUIRE_CDP ? 'Chrome binary unavailable (set IMP_REQUIRE_CDP=1 to fail closed)' : false;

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

function mkField(path: string, control: SettingControlKind, over: Partial<SettingFieldView> = {}): SettingFieldView {
  const key = over.key ?? path.split('.').slice(path.startsWith('plugins.') ? 2 : 1).join('.');
  const def = over.defaultValue ?? (control === 'boolean' ? false : control === 'enum' ? 'auto' : 'val');
  return {
    path,
    key,
    title: over.title ?? `Setting ${key}`,
    description: over.description ?? `Controls ${path} behavior across the active workbench session.`,
    owner: over.owner ?? { kind: 'plugin', id: path.split('.')[0] ?? 'core' },
    control,
    schema: control === 'enum' ? { type: 'string', enum: ['auto', 'fast', 'strict', 'safe', 'verbose', 'quiet'] } : { type: control },
    defaultValue: def,
    effectiveValue: over.effectiveValue ?? def,
    source: over.source ?? 'default',
    locked: over.locked ?? false,
    modified: over.modified ?? false,
    reload: over.reload ?? 'hot',
    pendingRestart: false,
    door: 'two-way',
    ...(over.advanced !== undefined ? { advanced: over.advanced } : {}),
  };
}

function makeStickySnapshot(): SettingsSnapshot {
  const sections: SettingsSectionView[] = [
    {
      id: 'ui',
      category: 'appearance',
      title: 'Appearance',
      description: 'Theme, density, and motion preferences.',
      order: 0,
      fields: [
        mkField('ui.theme', 'enum', { key: 'theme', title: 'Theme' }),
        ...Array.from({ length: 14 }, (_, i) => mkField(`ui.opt_${i}`, i % 3 === 0 ? 'enum' : 'string', { key: `opt_${i}` })),
      ],
    },
    {
      id: 'ui.shortcuts',
      category: 'appearance',
      title: 'Keyboard Shortcuts',
      description: 'Customize key bindings per plugin.',
      order: 1,
      fields: [
        mkField('ui.shortcuts.preset', 'enum', { key: 'preset', title: 'Preset' }),
      ],
    },
    {
      id: 'general.core',
      category: 'general',
      title: 'Core Runtime',
      description: 'Runtime execution limits and diagnostics.',
      order: 10,
      fields: Array.from({ length: 16 }, (_, i) => mkField(`general.f_${i}`, 'string', { key: `f_${i}` })),
    },
    {
      id: 'models.routing',
      category: 'models',
      title: 'Model Routing',
      description: 'Model pool selection and retry budgets.',
      order: 20,
      fields: Array.from({ length: 16 }, (_, i) => mkField(`models.r_${i}`, 'string', { key: `r_${i}` })),
    },
    {
      id: 'plugins.alpha',
      category: 'plugins',
      title: 'Alpha Plugin',
      description: 'Multi-level plugin section with direct fields, TLS key group, and Advanced group.',
      order: 30,
      plugin: 'alpha',
      fields: [
        ...Array.from({ length: 10 }, (_, i) => mkField(`plugins.alpha.direct_${i}`, i === 2 ? 'enum' : 'string', { key: `direct_${i}` })),
        ...Array.from({ length: 14 }, (_, i) => mkField(`plugins.alpha.tls.opt_${i}`, 'string', { key: `tls.opt_${i}`, title: `TLS Option ${i}` })),
        ...Array.from({ length: 14 }, (_, i) => mkField(`plugins.alpha.adv_${i}`, 'string', { key: `adv_${i}`, title: `Advanced Option ${i}`, advanced: true })),
      ],
    },
    {
      id: 'plugins.beta',
      category: 'plugins',
      title: 'Beta Plugin',
      description: 'Sibling L2 section for push-off testing.',
      order: 31,
      plugin: 'beta',
      fields: Array.from({ length: 16 }, (_, i) => mkField(`plugins.beta.b_${i}`, 'string', { key: `b_${i}` })),
    },
  ];
  for (let s = 1; s <= 24; s++) {
    const cat: SettingsCategoryId = s <= 8 ? 'swarm' : 'plugins';
    sections.push({
      id: `${cat}.extra_${s}`,
      category: cat,
      title: `Deferred Section ${s}`,
      description: `Lazy deferred section ${s} for content-visibility and scroll-sweep coverage.`,
      order: 40 + s,
      ...(cat === 'plugins' ? { plugin: `extra_${s}` } : {}),
      fields: Array.from({ length: 12 }, (_, i) => mkField(`${cat}.extra_${s}.f_${i}`, 'string', { key: `f_${i}` })),
    });
  }
  return {
    file: { path: '/tmp/imp-sticky/config.toml', writable: true, baseHash: 'h-sticky', overrideCount: 0 },
    allowRestart: false,
    pendingRestartKeys: [],
    sections,
  };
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
<link rel="stylesheet" href="${base}/theme.css">
<link rel="stylesheet" href="${base}/theme/themes/terminal-one-dark.css">
<link rel="stylesheet" href="${base}/theme/themes/warm-paper.css">
<link rel="stylesheet" href="${base}/boot.css">
${compCss}
${wbCss}
<style>html, body, #main-slot, #host { margin: 0; inline-size: 100%; block-size: 100dvh; overflow: hidden; box-sizing: border-box; }</style>
<script type="importmap">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="main-slot"><div id="host"></div></div>
<script type="module">
import { signal } from '@imp/core/reactive.js';
import { findPageSearch } from '@imp/components/omnibox_helpers.js';
import { mountWorkbenchSettings } from '@plugin/workbench/settings.js';
import * as versionsMod from '@plugin/workbench/versions.js';
import * as providerMod from '@plugin/workbench/provider_onboarding.js';
window.__mod = { signal, findPageSearch, mountWorkbenchSettings, versionsMod, providerMod };
window.__ready = true;
</script>
</body>
</html>`;
}

interface Cdp extends DensityCdpEval {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  close(): void;
}

describe('Workbench Settings hierarchical sticky sections CDP (task-511)', { skip: SKIP_CDP }, () => {
  let srv: Server | undefined;
  let origin = '';
  let chr: ChildProcess | undefined;
  let tmpDir = '';
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const snapJson = JSON.stringify(makeStickySnapshot());
  const cleanupSync = (): void => {
    if (chr && chr.exitCode === null && chr.signalCode === null) {
      try { chr.kill('SIGKILL'); } catch { /* ignore */ }
    }
    if (tmpDir) {
      const dir = tmpDir;
      tmpDir = '';
      try { rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }); } catch { /* ignore */ }
    }
  };
  const onTerm = (): void => { cleanupSync(); process.kill(process.pid, 'SIGTERM'); };
  const onInt = (): void => { cleanupSync(); process.kill(process.pid, 'SIGINT'); };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    if (SHOTS_DIR) mkdirSync(SHOTS_DIR, { recursive: true });
    srv = createServer((req, res) => {
      const u = (req.url ?? '/').split('?')[0] ?? '/';
      if (u === '/') {
        res.writeHead(200, { 'content-type': 'text/html; charset=utf-8' });
        res.end(buildHtml(origin));
        return;
      }
      if (u === '/snap.json') {
        res.writeHead(200, { 'content-type': 'application/json' });
        res.end(snapJson);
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
    await new Promise<void>((r) => srv!.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-set-sticky-cdp-'));
    process.once('exit', cleanupSync);
    process.once('SIGTERM', onTerm);
    process.once('SIGINT', onInt);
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
    const proc = chr;
    const wsUrl = await new Promise<string>((res, rej) => {
      let buf = '';
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 15_000);
      proc.once('error', (err) => { clearTimeout(t); rej(err); });
      proc.once('exit', (code, sig) => { clearTimeout(t); rej(new Error(`Chrome exited early (${code ?? sig}): ${buf}`)); });
      proc.stderr?.on('data', (c) => {
        buf += String(c);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
        if (m) { clearTimeout(t); res(m[1]!); }
      });
    });
    const httpBase = wsUrl.replace(/^ws:/, 'http:').replace(/\/devtools\/.*$/, '');
    const targets = (await (await fetch(`${httpBase}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    const pageTarget = targets.find((t) => t.type === 'page');
    assert.ok(pageTarget, 'Chrome must expose a page target');
    const ws = new WebSocket(pageTarget.webSocketDebuggerUrl);
    await new Promise<void>((res, rej) => {
      ws.addEventListener('open', () => res(), { once: true });
      ws.addEventListener('error', (e) => rej(e), { once: true });
    });
    let seq = 0;
    const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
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
        if (p) {
          pending.delete(msg.id);
          if (msg.error) p.rej(new Error(msg.error.message ?? 'CDP error'));
          else p.res(msg.result ?? {});
        }
      } else if (msg.method === 'Runtime.exceptionThrown') {
        pageErrors.push(JSON.stringify(msg.params));
      }
    });
    const send = (method: string, params: Record<string, unknown> = {}): Promise<Record<string, unknown>> =>
      new Promise((res, rej) => {
        const id = ++seq;
        pending.set(id, { res, rej });
        ws.send(JSON.stringify({ id, method, params }));
      });
    cdp = {
      send,
      async eval<T>(expr: string): Promise<T> {
        const out = await send('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true });
        const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
        if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'Runtime.evaluate failed');
        return (out['result'] as { value?: T } | undefined)?.value as T;
      },
      close() { ws.close(); },
    };
    await send('Page.enable');
    await send('Runtime.enable');
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
  });

  after(async () => {
    process.off('exit', cleanupSync);
    process.off('SIGTERM', onTerm);
    process.off('SIGINT', onInt);
    try { cdp?.close(); } catch { /* ignore */ }
    if (chr && chr.exitCode === null && chr.signalCode === null) {
      const proc = chr;
      const exited = new Promise<void>((r) => proc.once('exit', () => r()));
      try { proc.kill('SIGKILL'); } catch { /* ignore */ }
      let timer: ReturnType<typeof setTimeout> | undefined;
      await Promise.race([
        exited,
        new Promise<void>((r) => { timer = setTimeout(r, 2_000); }),
      ]);
      if (timer !== undefined) clearTimeout(timer);
    }
    if (srv) {
      const server = srv;
      server.closeAllConnections?.();
      await new Promise<void>((r) => server.close(() => r()));
    }
    if (tmpDir) {
      const dir = tmpDir;
      tmpDir = '';
      try { rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 }); } catch { /* ignore */ }
    }
  });

  const snapShot = async (name: string): Promise<void> => {
    if (!SHOTS_DIR) return;
    const res = await cdp.send('Page.captureScreenshot', { format: 'png' });
    if (typeof res['data'] === 'string') {
      writeFileSync(join(SHOTS_DIR, `settings_sticky_${name}.png`), Buffer.from(res['data'], 'base64'));
    }
  };

  async function mountFresh(w: number, h: number, mobile: boolean): Promise<void> {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    await cdp.send('Page.navigate', { url: `${origin}/` });
    for (let i = 0; i < 80; i++) {
      if (await cdp.eval<boolean>('Boolean(window.__ready)')) break;
      await new Promise((r) => setTimeout(r, 25));
    }
    await cdp.eval(`(async () => {
      const data = await (await fetch('/snap.json')).json();
      const { signal, mountWorkbenchSettings, providerMod } = window.__mod;
      const host = document.getElementById('host');
      const ac = new AbortController();
      const snap = signal(data), q = signal(''), mod = signal(false), sec = signal('');
      const shortcuts = signal([
        ...Array.from({ length: 10 }, (_, i) => ({
          plugin: 'workbench', command: 'workbench.cmd_' + i, chord: 'Alt+' + i,
          title: 'Workbench Command ' + i, description: 'Workbench shortcut ' + i, door: 'read',
        })),
        ...Array.from({ length: 10 }, (_, i) => ({
          plugin: 'tasks', command: 'tasks.cmd_' + i, chord: 'Shift+Alt+' + i,
          title: 'Tasks Command ' + i, description: 'Tasks shortcut ' + i, door: 'read',
        })),
      ]);
      const providers = Array.from({ length: 6 }, (_, i) => ({
        plugin: 'prov_' + i,
        enabled: i === 0,
        default_enabled: false,
        is_harness_provider: true,
        has_setup: true,
        state: 'needs_secret',
        badge: 'Needs API key',
        summary: 'Provider ' + i + ' guided onboarding summary.',
        secrets: Array.from({ length: 5 }, (_, j) => ({
          key: 'PROV_' + i + '_KEY_' + j,
          label: 'API Key ' + j,
          present: false,
          ...(j === 4 ? { optional: true } : {}),
          find_instructions: 'Generate a scoped key in the provider console and paste it below.',
        })),
        onboarding: {
          docs_url: 'https://docs.example.com/prov_' + i,
          steps: [{ id: 's1', kind: 'secret', title: 'Add API key', body: 'Paste key.', status: 'action_required' }],
        },
      }));
      const versionPlugins = Array.from({ length: 18 }, (_, i) => ({
        name: 'plug_' + i, label: 'Plugin ' + i, enabled: true, source: 'builtin',
        version: '1.0.' + i, status: 'up_to_date', registered: true,
      }));
      const devices = Array.from({ length: 16 }, (_, i) => ({
        device_id: 'dev_' + i, label: 'Device ' + i, platform: 'ios', app_version: '1.0.0',
        principal: 'human:owner', scopes: ['owner'],
        created_at_ms: 1700000000000, last_seen_ms: 1700000010000,
        refresh_expires_at_ms: 1702592000000, revoked_at_ms: null, revoke_reason: null, current: i === 0,
      }));
      const mounted = mountWorkbenchSettings(host, {
        api: {
          getSettings: async () => snap.peek(),
          getRawSettings: async () => ({ file: snap.peek().file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek() }),
          requestRestart: async () => false,
          getHello: async () => ({ capabilities: ['auth.device_tokens'] }),
          listDevices: async () => devices,
        },
        snapshot: snap, query: q, modifiedOnly: mod, section: sec,
        pluginShortcuts: shortcuts,
        versions: {
          getVersion: async () => ({
            server_version: '0.0.1', ui_version: '1111222233334444', read_only: false, plugins: versionPlugins,
          }),
        },
        pluginSetup: {
          listSetup: async () => ({ plugins: providers.map((p) => ({ ...p })) }),
          putSecret: async () => ({ ok: true, plugin: 'prov_0', key: 'PROV_0_KEY_0' }),
          verifySetup: async () => ({ ok: true, plugin: 'prov_0', status: 'verified' }),
          togglePlugin: async (plugin, enabled) => {
            const found = providers.find((p) => p.plugin === plugin);
            if (found) found.enabled = enabled;
          },
        },
        providerModule: providerMod,
        offlineStorage: {
          loadSnapshot: async () => ({
            stats: {
              records: { count: 2, bytes: 128 }, pages: { count: 1, bytes: 64 },
              cachedBlobs: { count: 0, bytes: 0 }, stagedBlobs: { count: 0, bytes: 0 },
              outbox: { count: 0, bytes: 0 }, drafts: { count: 0, bytes: 0 },
            },
            usageBytes: 2048, quotaBytes: 65536, persisted: true,
            visibleOutboxCount: 0, lastSyncedAt: Date.now(), storageDegraded: false,
          }),
          clearOfflineCache: async () => {},
          discardQueueAndDrafts: async () => {},
        },
        setQuery: (v) => { q.value = v; },
        setModifiedOnly: (v) => { mod.value = v; },
        setSection: (v) => { sec.value = v; },
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      window.__st = { ac, snap, q, mod, sec, mounted };
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
    })()`);
  }

  it('1. 1440x900 desktop: 3-level cat->sec->grp pinning, push-off, collapse anchor, overlay layering, omnibox jump, Shortcuts, Providers & Versions', async () => {
    await mountFresh(1440, 900, false);

    // 1a. Verify 3-level stack (cat:plugins -> sec:plugins.alpha -> grp:plugins.alpha:key:tls) below .imp-wb-settings-head.
    const stack3 = await cdp.eval<{
      headBot: number; headZ: number;
      l1Top: number; l1Bot: number; l1Z: number; l1Stuck: string; l1Bg: string; l1CaptureBg: string;
      l2Top: number; l2Bot: number; l2Z: number; l2Stuck: string;
      l3Top: number; l3Bot: number; l3Z: number; l3Stuck: string;
      collapsedPos: string;
      hitL1: boolean; hitL2: boolean; hitL3: boolean;
      borderBw: number; borderBc: string; focusOffset: string;
      pushedAdvTop: number; tlsBotAfterPush: number;
    }>(`(async () => {
      const page = document.querySelector('.imp-wb-settings');
      const head = document.querySelector('.imp-wb-settings-head');
      for (const k of ['cat:plugins', 'sec:plugins.alpha', 'grp:plugins.alpha:key:tls', 'grp:plugins.alpha:advanced']) {
        document.querySelector('[data-disc-key="' + k + '"]').click();
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const catHead = document.querySelector('[data-category="plugins"] > .imp-wb-disc-head');
      const secHead = document.querySelector('[data-section-id="plugins.alpha"] > .imp-wb-disc-head');
      const tlsGrp = document.querySelector('[data-group-id="key:tls"]');
      const tlsHead = tlsGrp.querySelector(':scope > .imp-wb-disc-head');
      const advGrp = document.querySelector('[data-group-id="advanced"]');
      const advHead = advGrp.querySelector(':scope > .imp-wb-disc-head');
      const collapsedHead = document.querySelector('[data-category="general"] > .imp-wb-disc-head');

      // Scroll deep into TLS group so L1 + L2 + L3 are all stuck below head.
      const midRow = tlsGrp.querySelector('[data-setting-path="plugins.alpha.tls.opt_7"]');
      page.scrollTop = Math.round(page.scrollTop + midRow.getBoundingClientRect().top - page.getBoundingClientRect().top - 220);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));

      const hr = head.getBoundingClientRect();
      const r1 = catHead.getBoundingClientRect();
      const r2 = secHead.getBoundingClientRect();
      const r3 = tlsHead.getBoundingClientRect();
      const csH = getComputedStyle(head);
      const cs1 = getComputedStyle(catHead);
      const cs2 = getComputedStyle(secHead);
      const cs3 = getComputedStyle(tlsHead);
      const hitAt = (el, r) => {
        const hit = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return Boolean(hit && el.contains(hit));
      };
      const l1Stuck = catHead.dataset.impStickyStuck || '';
      const l2Stuck = secHead.dataset.impStickyStuck || '';
      const l3Stuck = tlsHead.dataset.impStickyStuck || '';
      const hitL1 = hitAt(catHead, r1);
      const hitL2 = hitAt(secHead, r2);
      const hitL3 = hitAt(tlsHead, r3);
      const borderBw = parseFloat(cs1.borderBottomWidth || '0');
      const borderBc = cs1.borderBottomColor;
      document.documentElement.dataset.impCapture = '1';
      const l1CaptureBg = getComputedStyle(catHead).backgroundColor;
      delete document.documentElement.dataset.impCapture;

      // Push-off: scroll into sibling Advanced group -> TLS pushes off cleanly, Advanced pins at L3 slot.
      const advRow = advGrp.querySelector('[data-setting-path="plugins.alpha.adv_5"]');
      page.scrollTop = Math.round(page.scrollTop + advRow.getBoundingClientRect().top - page.getBoundingClientRect().top - 220);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      return {
        headBot: hr.bottom, headZ: Number(csH.zIndex) || 0,
        l1Top: r1.top, l1Bot: r1.bottom, l1Z: Number(cs1.zIndex) || 0, l1Stuck, l1Bg: cs1.backgroundColor, l1CaptureBg,
        l2Top: r2.top, l2Bot: r2.bottom, l2Z: Number(cs2.zIndex) || 0, l2Stuck,
        l3Top: r3.top, l3Bot: r3.bottom, l3Z: Number(cs3.zIndex) || 0, l3Stuck,
        collapsedPos: getComputedStyle(collapsedHead).position,
        hitL1, hitL2, hitL3,
        borderBw, borderBc, focusOffset: '',
        pushedAdvTop: advHead.getBoundingClientRect().top,
        tlsBotAfterPush: tlsHead.getBoundingClientRect().bottom,
      };
    })()`);
    assert.equal(stack3.headZ, 5, `head z=${stack3.headZ}`);
    assert.ok(stack3.headZ > stack3.l1Z && stack3.l1Z > stack3.l2Z && stack3.l2Z > stack3.l3Z && stack3.headZ < 10, `z-ladder: ${JSON.stringify(stack3)}`);
    assert.equal(stack3.l1Stuck, 'true', `l1: ${JSON.stringify(stack3)}`);
    assert.equal(stack3.l2Stuck, 'true', `l2: ${JSON.stringify(stack3)}`);
    assert.equal(stack3.l3Stuck, 'true', `l3: ${JSON.stringify(stack3)}`);
    assert.ok(Math.abs(stack3.l1Top - stack3.headBot) <= 1.5, `L1 top=${stack3.l1Top} vs headBot=${stack3.headBot}`);
    assert.ok(Math.abs(stack3.l2Top - stack3.l1Bot) <= 1.5, `L2 top=${stack3.l2Top} vs L1Bot=${stack3.l1Bot}`);
    assert.ok(Math.abs(stack3.l3Top - stack3.l2Bot) <= 1.5, `L3 top=${stack3.l3Top} vs L2Bot=${stack3.l2Bot}`);
    assert.equal(stack3.collapsedPos, 'static', 'collapsed category must stay unstuck');
    assert.notEqual(stack3.l1Bg, 'rgba(0, 0, 0, 0)');
    assert.notEqual(stack3.l1CaptureBg, 'rgba(0, 0, 0, 0)');
    assert.equal(stack3.hitL1, true, 'L1 wins elementFromPoint (0 bleed-through)');
    assert.equal(stack3.hitL2, true, 'L2 wins elementFromPoint (0 bleed-through)');
    assert.equal(stack3.hitL3, true, 'L3 wins elementFromPoint (0 bleed-through)');
    assert.ok(stack3.borderBw > 0 && stack3.borderBc !== 'rgba(0, 0, 0, 0)');
    assert.ok(Math.abs(stack3.pushedAdvTop - stack3.l2Bot) <= 1.5, `Advanced L3 top=${stack3.pushedAdvTop} vs L2Bot=${stack3.l2Bot}`);
    assert.ok(stack3.tlsBotAfterPush <= stack3.l2Bot + 2, `TLS pushed off: ${stack3.tlsBotAfterPush}`);
    await snapShot('desktop_3level_1440');

    // Keyboard Tab activates inset :focus-visible (-2px) on stuck disclosure header without clipping,
    // and Shift+Tab onto an obscured row above the viewport scrolls it cleanly below the stuck stack.
    await cdp.eval(`document.querySelector('[data-disc-key="sec:plugins.alpha"]').focus({ preventScroll: true })`);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, modifiers: 8 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, modifiers: 8 });
    const stuckFocus = await cdp.eval<{ key: string | null; fv: boolean; offset: string }>(`(() => {
      const a = document.activeElement;
      return { key: a?.getAttribute('data-disc-key') ?? null, fv: Boolean(a?.matches(':focus-visible')), offset: a ? getComputedStyle(a).outlineOffset : '' };
    })()`);
    assert.deepEqual(stuckFocus, { key: 'cat:plugins', fv: true, offset: '-2px' });

    await cdp.eval(`(async () => {
      const row = document.querySelector('[data-setting-path="plugins.alpha.tls.opt_4"]');
      const inp = row.querySelector('input, button');
      const page = document.querySelector('.imp-wb-settings');
      const l3 = document.querySelector('[data-group-id="key:tls"] > .imp-wb-disc-head');
      page.scrollTop = Math.round(page.scrollTop + row.getBoundingClientRect().top - l3.getBoundingClientRect().bottom + 40);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const nextRow = document.querySelector('[data-setting-path="plugins.alpha.tls.opt_5"]');
      const firstInNext = nextRow.querySelector('.imp-wb-setting-key') || nextRow.querySelector('button, input');
      firstInNext.focus({ preventScroll: true });
      void inp;
    })()`);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, modifiers: 8 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, modifiers: 8 });
    const tabClear = await cdp.eval<{ activeTop: number; stuckBot: number; ok: boolean }>(`(async () => {
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const a = document.activeElement;
      const page = document.querySelector('.imp-wb-settings');
      let stuckBot = document.querySelector('.imp-wb-settings-head').getBoundingClientRect().bottom;
      for (const h of page.querySelectorAll('[data-imp-sticky-head][data-imp-sticky-stuck="true"]')) {
        stuckBot = Math.max(stuckBot, h.getBoundingClientRect().bottom);
      }
      const ar = a.getBoundingClientRect();
      return { activeTop: ar.top, stuckBot, ok: ar.top >= stuckBot - 1.5 };
    })()`);
    assert.equal(tabClear.ok, true, `Shift+Tab focus must clear stuck stack: ${JSON.stringify(tabClear)}`);

    // 1b. forced-colors: active keeps opaque Canvas bg and visible stuck divider.
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }, { name: 'prefers-reduced-motion', value: 'reduce' }] });
    try {
      const fc = await cdp.eval<{ bw: number; bc: string; bg: string }>(`(() => {
        const h = document.querySelector('[data-category="plugins"] > .imp-wb-disc-head');
        const cs = getComputedStyle(h);
        return { bw: parseFloat(cs.borderBottomWidth || '0'), bc: cs.borderBottomColor, bg: cs.backgroundColor };
      })()`);
      assert.ok(fc.bw > 0 && fc.bc !== 'rgba(0, 0, 0, 0)' && fc.bg !== 'rgba(0, 0, 0, 0)');
    } finally {
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    }

    // 1c. Collapse-while-stuck anchors header cleanly below its parent stack.
    const anchor = await cdp.eval<{ scrollBefore: number; scrollAfter: number; secTop: number; l1Bot: number; collapsed: string }>(`(async () => {
      const page = document.querySelector('.imp-wb-settings');
      const catHead = document.querySelector('[data-category="plugins"] > .imp-wb-disc-head');
      const secBtn = document.querySelector('[data-disc-key="sec:plugins.alpha"]');
      const secHead = secBtn.parentElement;
      const scrollBefore = page.scrollTop;
      secBtn.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return {
        scrollBefore,
        scrollAfter: page.scrollTop,
        secTop: secHead.getBoundingClientRect().top,
        l1Bot: catHead.getBoundingClientRect().bottom,
        collapsed: secHead.dataset.impStickyCollapsed || '',
      };
    })()`);
    assert.ok(anchor.scrollAfter < anchor.scrollBefore, `collapse-while-stuck scrolled up: ${anchor.scrollBefore} -> ${anchor.scrollAfter}`);
    assert.ok(Math.abs(anchor.secTop - anchor.l1Bot) <= 2.5, `anchored secTop=${anchor.secTop} vs l1Bot=${anchor.l1Bot}`);
    assert.equal(anchor.collapsed, 'true');

    // 1d. Open <imp-select> popup layers strictly above stuck headers (elementFromPoint).
    const selectLayer = await cdp.eval<{ overlaps: boolean; hitPopup: boolean }>(`(async () => {
      const page = document.querySelector('.imp-wb-settings');
      document.querySelector('[data-disc-key="sec:plugins.alpha"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const sel = document.querySelector('[data-setting-input="plugins.alpha.direct_2"]');
      const catHead = document.querySelector('[data-category="plugins"] > .imp-wb-disc-head');
      const secHead = document.querySelector('[data-section-id="plugins.alpha"] > .imp-wb-disc-head');
      // Scroll so select sits just below stuck L2 header and open its popup.
      page.scrollTop = Math.round(page.scrollTop + sel.getBoundingClientRect().top - secHead.getBoundingClientRect().bottom - 8);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      sel.querySelector('.imp-select-trigger').click();
      await new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(r)), 150));
      const pop = sel.querySelector('.imp-select-popup');
      const pr = pop.getBoundingClientRect();
      const hitEl = document.elementFromPoint(pr.left + pr.width / 2, pr.top + Math.min(20, pr.height / 2));
      const hitPopup = Boolean(hitEl && pop.contains(hitEl));
      const overlaps = pr.height > 10 && pr.width > 10 && catHead.dataset.impStickyStuck === 'true';
      sel.open = false;
      return { overlaps, hitPopup };
    })()`);
    assert.equal(selectLayer.overlaps, true, `select overlay probe: ${JSON.stringify(selectLayer)}`);
    assert.equal(selectLayer.hitPopup, true, 'open <imp-select> popup must win elementFromPoint');

    // 1e. Omnibox / focusField jump into collapsed 3-level setting expands ancestors and clears ALL stuck headers.
    const jump = await cdp.eval<{ rowTop: number; stuckBottom: number; inView: boolean; focused: boolean }>(`(async () => {
      const page = document.querySelector('.imp-wb-settings');
      document.querySelector('[data-disc-key="cat:plugins"]').click();
      page.scrollTop = 0;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const row = window.__st.mounted.focusField('plugins.alpha.adv_10');
      const computeJump = () => {
        const head = document.querySelector('.imp-wb-settings-head').getBoundingClientRect();
        let stuckBottom = head.bottom;
        for (const h of page.querySelectorAll('[data-imp-sticky-head][data-imp-sticky-stuck="true"]')) {
          stuckBottom = Math.max(stuckBottom, h.getBoundingClientRect().bottom);
        }
        const rr = row.getBoundingClientRect();
        const pr = page.getBoundingClientRect();
        return {
          rowTop: rr.top,
          stuckBottom,
          inView: rr.top >= stuckBottom - 1.5 && rr.bottom <= pr.bottom + 1.5,
          focused: row.contains(document.activeElement),
        };
      };
      for (let i = 0; i < 80; i++) {
        if (computeJump().inView) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => setTimeout(r, 200));
      return computeJump();
    })()`);
    assert.equal(jump.focused, true, 'jumped setting focused');
    assert.equal(jump.inView, true, `jumped rowTop=${jump.rowTop} must clear stuckBottom=${jump.stuckBottom}`);

    // 1f. Deferred lazy category scroll sweep (broad filter -> scroll to plugins.extra_18 -> sticky pins -> scroll back up).
    const deferred = await cdp.eval<{ mounted: boolean; l2Stuck: string; l2Top: number; l1Bot: number; backTopOk: boolean }>(`(async () => {
      const page = document.querySelector('.imp-wb-settings');
      window.__st.q.value = 'f_';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const s18 = document.querySelector('[data-section-id="plugins.extra_18"]');
      s18.scrollIntoView({ block: 'start', behavior: 'instant' });
      for (let i = 0; i < 60; i++) {
        if (s18.dataset.lazy === 'mounted') break;
        await new Promise((r) => requestAnimationFrame(r));
      }
      await new Promise((r) => setTimeout(r, 80));
      const row = s18.querySelector('[data-setting-path="plugins.extra_18.f_9"]');
      page.scrollTop = Math.round(page.scrollTop + row.getBoundingClientRect().top - page.getBoundingClientRect().top - 220);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const catHead = document.querySelector('[data-category="plugins"] > .imp-wb-disc-head');
      const secHead = s18.querySelector(':scope > .imp-wb-disc-head');
      const out = {
        mounted: s18.dataset.lazy === 'mounted',
        l2Stuck: secHead.dataset.impStickyStuck || '',
        l2Top: secHead.getBoundingClientRect().top,
        l1Bot: catHead.getBoundingClientRect().bottom,
      };
      page.scrollTop = 0;
      window.__st.q.value = '';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      return { ...out, backTopOk: page.scrollTop === 0 };
    })()`);
    assert.equal(deferred.mounted, true);
    assert.equal(deferred.l2Stuck, 'true', `deferred sec sticky: ${JSON.stringify(deferred)}`);
    assert.ok(Math.abs(deferred.l2Top - deferred.l1Bot) <= 2, `deferred L2=${deferred.l2Top} vs L1Bot=${deferred.l1Bot}`);
    assert.equal(deferred.backTopOk, true);

    // 1g. Devices, Versions <imp-section sticky>, Providers sticky sec-head + expanded card head, and Keyboard Shortcuts 4-level folding.
    const special = await cdp.eval<{
      devStuck: string; devTop: number; devL1Bot: number;
      verStuck: string; verTop: number; verL1Bot: number; verBg: string;
      provSecStuck: string; provCardStuck: string; provCardTop: number; provSecBot: number; provCardBg: string;
      provAddKeyReplaced: boolean; provAddKeyStuck: string; provAddKeyTop: number; provAddKeySecBot: number;
      provOffScrollBefore: number; provOffScrollAfter: number; provOffCardTop: number; provOffSecBot: number;
      provToggleOnStuck: string; provToggleOnTop: number; provToggleOnSecBot: number;
      scGrpStuck: string; scTrail: string; scRecClear: boolean;
    }>(`(async () => {
      const page = document.querySelector('.imp-wb-settings');
      // Devices sticky L2 sec-head below L1 Remote Access header
      document.querySelector('[data-disc-key="cat:paired-devices"]').click();
      for (let i = 0; i < 60; i++) {
        if (document.querySelector('[data-device-id="dev_14"]')) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      const devL1 = document.querySelector('[data-part="paired-devices"] > .imp-wb-disc-head');
      const devSecHead = document.querySelector('[data-part="paired-devices"] .imp-wb-settings-sec-head');
      const lastDev = document.querySelector('[data-device-id="dev_14"]');
      page.scrollTop = Math.round(page.scrollTop + lastDev.getBoundingClientRect().top - page.getBoundingClientRect().top - 240);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const devRes = {
        devStuck: devSecHead.dataset.impStickyStuck || '',
        devTop: devSecHead.getBoundingClientRect().top,
        devL1Bot: devL1.getBoundingClientRect().bottom,
      };
      document.querySelector('[data-disc-key="cat:paired-devices"]').click();

      // Versions <imp-section sticky>
      document.querySelector('[data-disc-key="cat:versions"]').click();
      for (let i = 0; i < 60; i++) {
        if (document.querySelector('.imp-wb-ver-disc [data-part="trigger"]')) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      const verDisc = document.querySelector('.imp-wb-ver-disc');
      verDisc.querySelector('[data-part="trigger"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const verL1 = document.querySelector('[data-part="versions-updates"] > .imp-wb-disc-head');
      const verHdr = verDisc.querySelector(':scope > [data-part="header"]');
      const lastVerRow = verDisc.querySelector('[data-plugin="plug_14"]');
      page.scrollTop = Math.round(page.scrollTop + lastVerRow.getBoundingClientRect().top - page.getBoundingClientRect().top - 240);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const verRes = {
        verStuck: verHdr.dataset.impStickyStuck || '',
        verTop: verHdr.getBoundingClientRect().top,
        verL1Bot: verL1.getBoundingClientRect().bottom,
        verBg: getComputedStyle(verHdr).backgroundColor,
      };
      document.querySelector('[data-disc-key="cat:versions"]').click();

      // Providers sticky sec-head + expanded card head
      document.querySelector('[data-disc-key="cat:providers"]').click();
      for (let i = 0; i < 60; i++) {
        if (document.querySelector('article[data-provider="prov_0"]')) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      document.querySelector('article[data-provider="prov_0"] [data-action="toggle-provider-guide"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const provSecHead = document.querySelector('[data-part="provider-onboarding"] .imp-wb-settings-sec-head');
      const provCard = document.querySelector('article[data-provider="prov_0"]');
      const provCardHead = provCard.querySelector(':scope > .imp-wb-prov-head');
      const lastSecBox = provCard.querySelector('[data-secret-key="PROV_0_KEY_3"]');
      page.scrollTop = Math.round(page.scrollTop + lastSecBox.getBoundingClientRect().top - page.getBoundingClientRect().top - 240);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const provRes = {
        provSecStuck: provSecHead.dataset.impStickyStuck || '',
        provCardStuck: provCardHead.dataset.impStickyStuck || '',
        provCardTop: provCardHead.getBoundingClientRect().top,
        provSecBot: provSecHead.getBoundingClientRect().bottom,
        provCardBg: getComputedStyle(provCardHead).backgroundColor,
      };
      // Rebuilding an expanded card via Add API key (replaceCard) must keep sticky measurement.
      provCard.querySelector('[data-action="add-key"][data-secret-key="PROV_0_KEY_4"]').click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const rebuiltCard = document.querySelector('article[data-provider="prov_0"]');
      const rebuiltHead = rebuiltCard.querySelector(':scope > .imp-wb-prov-head');
      const optSecBox = rebuiltCard.querySelector('[data-secret-key="PROV_0_KEY_4"]');
      page.scrollTop = Math.round(page.scrollTop + optSecBox.getBoundingClientRect().top - page.getBoundingClientRect().top - 260);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const provAddKeyRes = {
        provAddKeyReplaced: rebuiltCard !== provCard,
        provAddKeyStuck: rebuiltHead.dataset.impStickyStuck || '',
        provAddKeyTop: rebuiltHead.getBoundingClientRect().top,
        provAddKeySecBot: provSecHead.getBoundingClientRect().bottom,
      };
      // Disabling an expanded provider while scrolled deep inside must anchor scroll to its card header.
      const provOffScrollBefore = page.scrollTop;
      rebuiltCard.querySelector('imp-switch[data-action="toggle-provider"]').click();
      for (let i = 0; i < 60; i++) {
        if (!document.querySelector('article[data-provider="prov_0"] [data-part="provider-guide"]')) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const collapsedProv0 = document.querySelector('article[data-provider="prov_0"]');
      const provOffRes = {
        provOffScrollBefore,
        provOffScrollAfter: page.scrollTop,
        provOffCardTop: collapsedProv0.getBoundingClientRect().top,
        provOffSecBot: provSecHead.getBoundingClientRect().bottom,
      };
      // Toggling a disabled provider ON expands via replaceCard and must pin flush below provSecHead.
      document.querySelector('article[data-provider="prov_1"] imp-switch[data-action="toggle-provider"]').click();
      for (let i = 0; i < 60; i++) {
        if (document.querySelector('article[data-provider="prov_1"] [data-part="provider-guide"]')) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const prov1Card = document.querySelector('article[data-provider="prov_1"]');
      const prov1Head = prov1Card.querySelector(':scope > .imp-wb-prov-head');
      const prov1Box = prov1Card.querySelector('[data-secret-key="PROV_1_KEY_3"]');
      page.scrollTop = Math.round(page.scrollTop + prov1Box.getBoundingClientRect().top - page.getBoundingClientRect().top - 240);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const provToggleOnRes = {
        provToggleOnStuck: prov1Head.dataset.impStickyStuck || '',
        provToggleOnTop: prov1Head.getBoundingClientRect().top,
        provToggleOnSecBot: provSecHead.getBoundingClientRect().bottom,
      };
      document.querySelector('[data-disc-key="cat:providers"]').click();

      // Keyboard Shortcuts 4-level folding + shortcut recorder clearance
      for (const k of ['cat:appearance', 'sec:ui', 'sec:ui.shortcuts']) {
        document.querySelector('[data-disc-key="' + k + '"][aria-expanded="false"]')?.click();
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const tasksGrp = document.querySelector('[data-shortcut-group="tasks"]');
      const tasksGh = tasksGrp.querySelector(':scope > .imp-wb-sc-gh');
      const cmdBtn = tasksGrp.querySelector('[data-shortcut-record="tasks.cmd_6"]');
      page.scrollTop = Math.round(page.scrollTop + cmdBtn.getBoundingClientRect().top - page.getBoundingClientRect().top - 220);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const scGrpStuck = tasksGh.dataset.impStickyStuck || '';
      const scTrail = tasksGh.dataset.impStickyTrail || '';
      cmdBtn.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const recBox = document.querySelector('[data-part="shortcut-recorder"]');
      const scRecClear = Boolean(recBox && recBox.getBoundingClientRect().top >= tasksGh.getBoundingClientRect().bottom - 1.5);
      return { ...devRes, ...verRes, ...provRes, ...provAddKeyRes, ...provOffRes, ...provToggleOnRes, scGrpStuck, scTrail, scRecClear };
    })()`);
    assert.equal(special.devStuck, 'true', `Devices sticky: ${JSON.stringify(special)}`);
    assert.ok(Math.abs(special.devTop - special.devL1Bot) <= 2, `Devices top=${special.devTop} vs L1Bot=${special.devL1Bot}`);
    assert.equal(special.verStuck, 'true', `Versions sticky: ${JSON.stringify(special)}`);
    assert.ok(Math.abs(special.verTop - special.verL1Bot) <= 2);
    assert.notEqual(special.verBg, 'rgba(0, 0, 0, 0)');
    assert.equal(special.provSecStuck, 'true', `Providers sec sticky: ${JSON.stringify(special)}`);
    assert.equal(special.provCardStuck, 'true', `Providers card sticky: ${JSON.stringify(special)}`);
    assert.ok(Math.abs(special.provCardTop - special.provSecBot) <= 2);
    assert.notEqual(special.provCardBg, 'rgba(0, 0, 0, 0)');
    assert.equal(special.provAddKeyReplaced, true, 'Add API key must replace provider card');
    assert.equal(special.provAddKeyStuck, 'true', `Providers card sticky after Add API key: ${JSON.stringify(special)}`);
    assert.ok(Math.abs(special.provAddKeyTop - special.provAddKeySecBot) <= 2, `Add API key top=${special.provAddKeyTop} vs secBot=${special.provAddKeySecBot}`);
    assert.ok(special.provOffScrollAfter < special.provOffScrollBefore, `toggle OFF anchored scroll: ${special.provOffScrollBefore} -> ${special.provOffScrollAfter}`);
    assert.ok(Math.abs(special.provOffCardTop - special.provOffSecBot) <= 2.5, `toggle OFF cardTop=${special.provOffCardTop} vs secBot=${special.provOffSecBot}`);
    assert.equal(special.provToggleOnStuck, 'true', `Providers card sticky after toggle ON: ${JSON.stringify(special)}`);
    assert.ok(Math.abs(special.provToggleOnTop - special.provToggleOnSecBot) <= 2, `toggle ON top=${special.provToggleOnTop} vs secBot=${special.provToggleOnSecBot}`);
    assert.equal(special.scGrpStuck, 'true', `Shortcuts group sticky: ${JSON.stringify(special)}`);
    assert.match(special.scTrail, /Keyboard Shortcuts/, `4-level folding trail: ${special.scTrail}`);
    assert.equal(special.scRecClear, true, 'shortcut recorder stays clear below stuck group header');

    const dDesktop = await auditLayoutDensity(cdp, {
      name: 'settings-sticky-desktop-1440',
      mobile: false,
      scopeSelector: '#host',
      scrollerSelector: '.imp-wb-settings',
      chromeSelectors: ['.imp-wb-settings-head'],
      minContentRatio: 0.75,
      checkHitTargets: false,
      hitOverlapSelectors: ['.imp-section-sticky-head'],
      clsMode: 'none',
    });
    assert.equal(dDesktop.ok, true, JSON.stringify(dDesktop.violations));
    assert.deepEqual(pageErrors, []);
  });

  it('2. mobile 443x862 & 375x812: 2-level folding trail, iOS --imp-reserve-top (head visible & hidden), RTL, light/dark, 125% text scale & density', async () => {
    for (const [w, h, scheme, dir, scale] of [
      [443, 862, 'dark', 'ltr', '1'],
      [375, 812, 'light', 'rtl', '1.25'],
    ] as const) {
      await mountFresh(w, h, true);
      await cdp.eval(`(async () => {
        const de = document.documentElement;
        de.dir = ${JSON.stringify(dir)};
        de.dataset.theme = ${JSON.stringify(scheme === 'light' ? 'warm-paper' : 'terminal-one-dark')};
        de.dataset.scheme = ${JSON.stringify(scheme)};
        de.style.colorScheme = ${JSON.stringify(scheme)};
        de.style.setProperty('--imp-text-scale', ${JSON.stringify(scale)});
        for (const k of ['cat:plugins', 'sec:plugins.alpha', 'grp:plugins.alpha:key:tls']) {
          document.querySelector('[data-disc-key="' + k + '"]').click();
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
        const page = document.querySelector('.imp-wb-settings');
        const row = document.querySelector('[data-setting-path="plugins.alpha.tls.opt_4"]')
          || document.querySelector('[data-group-id="key:tls"] .imp-wb-settings-chunk');
        page.scrollTop = Math.round(page.scrollTop + row.getBoundingClientRect().top - page.getBoundingClientRect().top - 220);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      })()`);

      const mob = await cdp.eval<{
        headBot: number; l1Top: number; l1Bot: number; l1H: number;
        l2Folded: string; l2Pos: string;
        l3Stuck: string; l3Top: number; l3H: number; l3W: number; l3Trail: string;
        trailW: number; trailNaturalW: number; longTrailW: number;
        overflow: number;
      }>(`(() => {
        const page = document.querySelector('.imp-wb-settings');
        const head = document.querySelector('.imp-wb-settings-head');
        const l1 = document.querySelector('[data-category="plugins"] > .imp-wb-disc-head');
        const l2 = document.querySelector('[data-section-id="plugins.alpha"] > .imp-wb-disc-head');
        const l3 = document.querySelector('[data-group-id="key:tls"] > .imp-wb-disc-head');
        const r1 = l1.getBoundingClientRect();
        const r3 = l3.getBoundingClientRect();
        const bf = getComputedStyle(l3, '::before');
        const trailW = parseFloat(bf.width || '0');
        const origTrail = l3.dataset.impStickyTrail || '';
        const probe = document.createElement('span');
        probe.textContent = origTrail + ' \\u203a ';
        Object.assign(probe.style, {
          position: 'fixed',
          visibility: 'hidden',
          pointerEvents: 'none',
          whiteSpace: 'nowrap',
          boxSizing: bf.boxSizing,
          fontFamily: bf.fontFamily,
          fontSize: bf.fontSize,
          fontWeight: bf.fontWeight,
          letterSpacing: bf.letterSpacing,
          textTransform: bf.textTransform,
          paddingInlineStart: bf.paddingInlineStart,
          paddingInlineEnd: bf.paddingInlineEnd,
        });
        l3.appendChild(probe);
        const trailNaturalW = probe.getBoundingClientRect().width;
        probe.remove();
        l3.dataset.impStickyTrail = 'Very Long Ancestor Section Title That Exceeds Forty Percent Width';
        const longTrailW = parseFloat(getComputedStyle(l3, '::before').width || '0');
        l3.dataset.impStickyTrail = origTrail;
        return {
          headBot: head.getBoundingClientRect().bottom,
          l1Top: r1.top, l1Bot: r1.bottom, l1H: r1.height,
          l2Folded: l2.dataset.impStickyFolded || '', l2Pos: getComputedStyle(l2).position,
          l3Stuck: l3.dataset.impStickyStuck || '', l3Top: r3.top, l3H: r3.height, l3W: r3.width, l3Trail: origTrail,
          trailW, trailNaturalW, longTrailW,
          overflow: page.scrollWidth - page.clientWidth,
        };
      })()`);
      assert.ok(Math.abs(mob.l1Top - mob.headBot) <= 2, `${w}x${h} L1=${mob.l1Top} vs headBot=${mob.headBot}`);
      assert.equal(mob.l2Folded, 'true', `${w}x${h} mobile folds L2 into L3 trail`);
      assert.equal(mob.l2Pos, 'static', `${w}x${h} folded L2 is static`);
      assert.equal(mob.l3Stuck, 'true', `${w}x${h} L3 pins directly below L1`);
      assert.ok(Math.abs(mob.l3Top - mob.l1Bot) <= 2, `${w}x${h} L3=${mob.l3Top} vs L1Bot=${mob.l1Bot}`);
      assert.match(mob.l3Trail, /Alpha Plugin/, `${w}x${h} trail=${mob.l3Trail}`);
      assert.ok(
        mob.trailNaturalW <= mob.l3W * 0.4 && mob.trailW >= mob.trailNaturalW - 0.5,
        `${w}x${h} ${dir} short trail must render untruncated: trailW=${mob.trailW} natural=${mob.trailNaturalW} cap=${mob.l3W * 0.4}`,
      );
      assert.ok(
        mob.longTrailW <= mob.l3W * 0.4 + 1 && mob.longTrailW >= mob.l3W * 0.4 - 2,
        `${w}x${h} ${dir} long trail must cap at 40%: longTrailW=${mob.longTrailW} cap=${mob.l3W * 0.4}`,
      );
      assert.ok(mob.l1H >= 44 - 0.5 && mob.l3H >= 44 - 0.5, `${w}x${h} coarse sticky hit targets >= 44px`);
      assert.ok(mob.overflow <= 0, `${w}x${h} ${dir} overflow=${mob.overflow}`);

      const dMob = await auditLayoutDensity(cdp, {
        name: `settings-sticky-${w}-${scheme}-${dir}`,
        mobile: true,
        scopeSelector: '#host',
        scrollerSelector: '.imp-wb-settings',
        chromeSelectors: ['.imp-wb-settings-head'],
        minContentRatio: 0.65,
        checkHitTargets: false,
        hitOverlapSelectors: ['.imp-section-sticky-head'],
        clsMode: 'none',
      });
      assert.equal(dMob.ok, true, JSON.stringify(dMob.violations));
      await snapShot(`mobile_${w}_${scheme}_${dir}`);
    }

    // iOS --imp-reserve-top check (head visible AND head hidden) at 443x862.
    await mountFresh(443, 862, true);
    const ios = await cdp.eval<{
      scTop: number; headTop: number; headBot: number; l1Top: number; headBeforeH: number; headBeforeBg: string;
      hiddenL1Top: number; hiddenBeforeH: number; hiddenBeforeBg: string;
    }>(`(async () => {
      const de = document.documentElement;
      const slot = document.getElementById('main-slot');
      slot.dataset.slot = 'main';
      de.dataset.impHost = 'ios';
      de.style.setProperty('--imp-reserve-top', '24px');
      for (const k of ['cat:plugins', 'sec:plugins.alpha']) {
        document.querySelector('[data-disc-key="' + k + '"]').click();
      }
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const page = document.querySelector('.imp-wb-settings');
      const head = document.querySelector('.imp-wb-settings-head');
      const l1 = document.querySelector('[data-category="plugins"] > .imp-wb-disc-head');
      const row = document.querySelector('[data-setting-path="plugins.alpha.direct_4"]')
        || document.querySelector('[data-section-id="plugins.alpha"] .imp-wb-settings-chunk');
      page.scrollTop = Math.round(page.scrollTop + row.getBoundingClientRect().top - page.getBoundingClientRect().top - 220);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const sr = page.getBoundingClientRect();
      const hr = head.getBoundingClientRect();
      const r1 = l1.getBoundingClientRect();
      const hbf = getComputedStyle(head, '::before');
      const headBeforeH = parseFloat(hbf.height || '0');
      const headBeforeBg = hbf.backgroundColor;

      // Hide .imp-wb-settings-head -> --imp-sticky-base falls back to reserve-top (24px) with opaque L1 mask.
      head.hidden = true;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
      const r1Hid = l1.getBoundingClientRect();
      const l1bf = getComputedStyle(l1, '::before');
      const hiddenBeforeH = parseFloat(l1bf.height || '0');
      const hiddenBeforeBg = l1bf.backgroundColor;
      head.hidden = false;
      delete de.dataset.impHost;
      de.style.removeProperty('--imp-reserve-top');
      delete slot.dataset.slot;
      return {
        scTop: sr.top, headTop: hr.top, headBot: hr.bottom, l1Top: r1.top,
        headBeforeH, headBeforeBg,
        hiddenL1Top: r1Hid.top, hiddenBeforeH, hiddenBeforeBg,
      };
    })()`);
    // Even if a legacy TestFlight host stamps data-imp-host='ios', Settings uses canonical PWA grid-row 2 (0px offset, no mask).
    assert.ok(Math.abs(ios.headTop - ios.scTop) <= 2, `iOS headTop=${ios.headTop} vs ${ios.scTop}`);
    assert.ok(Math.abs(ios.l1Top - ios.headBot) <= 2, `iOS l1Top=${ios.l1Top} vs headBot=${ios.headBot}`);
    assert.ok(!Number.isFinite(ios.headBeforeH) || ios.headBeforeH === 0, `ios=${JSON.stringify(ios)}`);
    assert.ok(Math.abs(ios.hiddenL1Top - ios.scTop) <= 2, `iOS hidden head l1Top=${ios.hiddenL1Top} vs ${ios.scTop} (${JSON.stringify(ios)})`);
    assert.ok(!Number.isFinite(ios.hiddenBeforeH) || ios.hiddenBeforeH === 0, `ios hidden=${JSON.stringify(ios)}`);
    assert.deepEqual(pageErrors, []);
  });

  it('3. task-854 (F9 EC1): re-measures sticky L1/L2 offsets across lazy Providers/Versions/Spaces mounts and fine<->coarse pointer flips with 0px overlap', async () => {
    await mountFresh(1440, 900, false);

    // Mount with Spaces as well, expand lazy Providers, Versions & Spaces on d1440 fine first.
    await cdp.eval(`(async () => {
      if (window.__st?.ac) window.__st.ac.abort();
      const data = await (await fetch('/snap.json')).json();
      const { signal, mountWorkbenchSettings, providerMod } = window.__mod;
      const host = document.getElementById('host');
      host.replaceChildren();
      const ac = new AbortController();
      const snap = signal(data), q = signal(''), mod = signal(false), sec = signal('');
      const providers = Array.from({ length: 8 }, (_, i) => ({
        plugin: 'prov_' + i,
        enabled: i < 2,
        default_enabled: false,
        is_harness_provider: true,
        has_setup: true,
        state: 'needs_secret',
        badge: 'Needs API key',
        summary: 'Provider ' + i + ' onboarding summary.',
        secrets: Array.from({ length: 4 }, (_, j) => ({
          key: 'PROV_' + i + '_KEY_' + j, label: 'API Key ' + j, present: false,
          find_instructions: 'Paste scoped key.',
        })),
        onboarding: { docs_url: 'https://docs.example.com/prov_' + i, steps: [] },
      }));
      const versionPlugins = Array.from({ length: 16 }, (_, i) => ({
        name: 'plug_' + i, label: 'Plugin ' + i, enabled: true, source: 'builtin',
        version: '1.0.' + i, status: 'up_to_date', registered: true,
      }));
      const spacesList = signal([
        {
          id: 'sp_shared_1', alias: 'team', name: 'Core Team', role: 'owner',
          isShared: true, isPersonal: false, active: true,
          members: Array.from({ length: 10 }, (_, i) => ({ principal: 'human:user_' + i, role: i === 0 ? 'owner' : 'member' })),
          channels: ['general', 'design', 'eng'],
          agents: [],
        },
      ]);
      const linksList = signal([]);
      mountWorkbenchSettings(host, {
        api: {
          getSettings: async () => snap.peek(),
          getRawSettings: async () => ({ file: snap.peek().file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek() }),
          requestRestart: async () => false,
        },
        snapshot: snap, query: q, modifiedOnly: mod, section: sec,
        versions: {
          getVersion: async () => ({
            server_version: '0.0.1', ui_version: '1111222233334444', read_only: false, plugins: versionPlugins,
          }),
        },
        pluginSetup: {
          listSetup: async () => ({ plugins: providers }),
          putSecret: async () => ({ ok: true, plugin: 'prov_0', key: 'PROV_0_KEY_0' }),
          verifySetup: async () => ({ ok: true, plugin: 'prov_0', status: 'verified' }),
          togglePlugin: async () => {},
        },
        providerModule: providerMod,
        spaces: {
          spaces: spacesList,
          linkedWorkbenches: linksList,
          api: {
            listSpaces: async () => ({ spaces: spacesList.peek(), linkedWorkbenches: [] }),
            createSpace: async () => ({ space: spacesList.peek()[0], invite: null }),
            previewInvite: async () => ({ spaceName: 'Core Team', role: 'member', hostUrl: 'https://example.test' }),
            joinSpace: async () => ({ space: spacesList.peek()[0] }),
            listMembers: async () => spacesList.peek()[0].members,
            createInvite: async () => ({ inviteCode: 'inv_demo', inviteUrl: 'https://example.test/#invite=demo' }),
            changeMemberRole: async () => {},
            removeMember: async () => {},
            listChannelAcls: async () => [],
            updateChannelAcl: async () => {},
            listMyAgents: async () => [],
            setAgentAttachment: async () => ({ agentName: 'a1', mode: 'off', quotaScope: 'personal' }),
            addLinkedWorkbench: async () => ({ id: 'lw1', label: 'Demo', url: 'https://example.test' }),
            removeLinkedWorkbench: async () => {},
          },
        },
        setQuery: (v) => { q.value = v; },
        setModifiedOnly: (v) => { mod.value = v; },
        setSection: (v) => { sec.value = v; },
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      window.__st = { ac, snap, q, mod, sec };
      // Expand Providers, Versions, and Spaces on d1440 fine.
      for (const k of ['cat:versions', 'cat:providers', 'cat:spaces']) {
        document.querySelector('[data-disc-key="' + k + '"]')?.click();
      }
      for (let i = 0; i < 80; i++) {
        const ok = document.querySelector('article[data-provider="prov_5"]')
          && document.querySelector('.imp-wb-ver-disc [data-part="trigger"]')
          && document.querySelector('[data-part="spaces"] .imp-wb-spaces-list, [data-part="spaces"] [data-part="spaces-root"]');
        if (ok) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      document.querySelector('.imp-wb-ver-disc [data-part="trigger"]')?.click();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));
    })()`);

    const switchVp = async (w: number, h: number, coarse: boolean): Promise<void> => {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: w, height: h, deviceScaleFactor: 1, mobile: coarse });
      await cdp.send('Emulation.setTouchEmulationEnabled', coarse ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      await cdp.send('Emulation.setEmulatedMedia', {
        media: 'screen',
        features: coarse
          ? [{ name: 'pointer', value: 'coarse' }, { name: 'any-pointer', value: 'coarse' }, { name: 'hover', value: 'none' }]
          : [{ name: 'pointer', value: 'fine' }, { name: 'any-pointer', value: 'fine' }, { name: 'hover', value: 'hover' }],
      });
      await cdp.eval(`new Promise((r) => setTimeout(() => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))), 60))`);
    };

    const checkNoOverlap = async (label: string, expectL1HMin: number): Promise<void> => {
      const res = await cdp.eval<{
        provL1H: number; provL1Bot: number; provL2Top: number; provL2Stuck: string;
        verL1H: number; verL1Bot: number; verL2Top: number; verL2Stuck: string;
        spL1Top: number; spHeadBot: number; spL1Stuck: string;
      }>(`(async () => {
        const page = document.querySelector('.imp-wb-settings');
        const head = document.querySelector('.imp-wb-settings-head');
        const waitFrames = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(r))));

        // Scroll mid-section inside Providers so L2 is definitely pinned past its natural top.
        const provL1 = document.querySelector('[data-part="provider-onboarding"] > .imp-wb-disc-head');
        const provL2 = document.querySelector('[data-part="provider-onboarding"] .imp-wb-settings-sec-head');
        const provMid = document.querySelector('article[data-provider="prov_5"]');
        const headH = head.getBoundingClientRect().height;
        const l1H = provL1.getBoundingClientRect().height;
        const l2H = provL2.getBoundingClientRect().height;
        page.scrollTop = Math.round(page.scrollTop + provMid.getBoundingClientRect().top - page.getBoundingClientRect().top - (headH + l1H + l2H + 24));
        await waitFrames();
        const pr1 = provL1.getBoundingClientRect();
        const pr2 = provL2.getBoundingClientRect();
        const provL2Stuck = provL2.dataset.impStickyStuck || '';

        // Scroll mid-section inside Versions.
        const verL1 = document.querySelector('[data-part="versions-updates"] > .imp-wb-disc-head');
        const verL2 = document.querySelector('.imp-wb-ver-disc > [data-part="header"]');
        const verMid = document.querySelector('[data-plugin="plug_10"]');
        page.scrollTop = Math.round(page.scrollTop + verMid.getBoundingClientRect().top - page.getBoundingClientRect().top - (headH + l1H + l2H + 24));
        await waitFrames();
        const vr1 = verL1.getBoundingClientRect();
        const vr2 = verL2.getBoundingClientRect();
        const verL2Stuck = verL2.dataset.impStickyStuck || '';

        // Scroll into Spaces so L1 pins flush below head.
        const spL1 = document.querySelector('[data-part="spaces"] > .imp-wb-disc-head');
        const spSec = document.querySelector('[data-part="spaces"]');
        page.scrollTop = Math.round(page.scrollTop + spSec.getBoundingClientRect().top - page.getBoundingClientRect().top - headH + 80);
        await waitFrames();
        const sr1 = spL1.getBoundingClientRect();
        const hr = head.getBoundingClientRect();
        const spL1Stuck = spL1.dataset.impStickyStuck || '';

        // Leave scrolled mid-section in Providers for screenshot capture.
        page.scrollTop = Math.round(page.scrollTop + provMid.getBoundingClientRect().top - page.getBoundingClientRect().top - (headH + l1H + l2H + 24));
        await waitFrames();

        return {
          provL1H: Math.round(pr1.height * 10) / 10,
          provL1Bot: Math.round(pr1.bottom * 10) / 10,
          provL2Top: Math.round(pr2.top * 10) / 10,
          provL2Stuck,
          verL1H: Math.round(vr1.height * 10) / 10,
          verL1Bot: Math.round(vr1.bottom * 10) / 10,
          verL2Top: Math.round(vr2.top * 10) / 10,
          verL2Stuck,
          spL1Top: Math.round(sr1.top * 10) / 10,
          spHeadBot: Math.round(hr.bottom * 10) / 10,
          spL1Stuck,
        };
      })()`);
      assert.ok(res.provL1H >= expectL1HMin, `${label}: Providers L1 height ${res.provL1H} >= ${expectL1HMin}`);
      assert.equal(res.provL2Stuck, 'true', `${label}: Providers L2 stuck mid-section`);
      assert.ok(res.provL2Top >= res.provL1Bot - 0.5, `${label}: 0px Providers L1/L2 overlap (L2.top=${res.provL2Top} vs L1.bottom=${res.provL1Bot})`);
      assert.ok(Math.abs(res.provL2Top - res.provL1Bot) <= 2, `${label}: Providers L2 flush below L1 (${res.provL2Top} vs ${res.provL1Bot})`);
      assert.equal(res.verL2Stuck, 'true', `${label}: Versions L2 stuck mid-section (${JSON.stringify(res)})`);
      assert.ok(res.verL2Top >= res.verL1Bot - 0.5, `${label}: 0px Versions L1/L2 overlap (L2.top=${res.verL2Top} vs L1.bottom=${res.verL1Bot})`);
      assert.ok(Math.abs(res.verL2Top - res.verL1Bot) <= 2, `${label}: Versions L2 flush below L1 (${res.verL2Top} vs ${res.verL1Bot})`);
      assert.ok(res.spL1Top >= res.spHeadBot - 1, `${label}: Spaces L1 below head (${res.spL1Top} vs ${res.spHeadBot})`);
    };

    // d1440 fine -> m443 coarse -> t1024f fine -> t1024c coarse -> t1024f fine (EC1).
    await switchVp(443, 862, true);
    await checkNoOverlap('d1440->m443c', 43.5);
    await snapShot('s2b_f9_m443_providers');

    await switchVp(1024, 768, false);
    await checkNoOverlap('m443c->t1024f', 30);

    await switchVp(1024, 768, true);
    await checkNoOverlap('t1024f->t1024c', 43.5);

    await switchVp(1024, 768, false);
    await checkNoOverlap('t1024c->t1024f', 30);

    await switchVp(1440, 900, false);
    await cdp.eval(`if (window.__st?.ac) window.__st.ac.abort()`);
    assert.deepEqual(pageErrors, []);
  });
});
