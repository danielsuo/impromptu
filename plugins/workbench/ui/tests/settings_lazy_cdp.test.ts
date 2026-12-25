// Headless-Chrome CDP verification for lazy Workbench Settings mounting & containment (task-329, S6a).
// Runs directly against workspace `dist/` assets with a deterministic 99-section / 620-field snapshot.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { createServer, type Server } from 'node:http';
import type { AddressInfo } from 'node:net';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';
import type {
  SettingControlKind,
  SettingFieldView,
  SettingsCategoryId,
  SettingsSectionView,
  SettingsSnapshot,
} from '../settings.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const UI_DIR = join(REPO_ROOT, 'ui');
const WB_UI_DIR = join(REPO_ROOT, 'plugins', 'workbench', 'ui');
const WB_DIST_DIR = join(WB_UI_DIR, 'dist');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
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

function makeField(
  path: string,
  control: SettingControlKind,
  over: Partial<SettingFieldView> = {},
): SettingFieldView {
  const key = path.split('.').pop() ?? path;
  const defaultValue =
    over.defaultValue !== undefined
      ? over.defaultValue
      : control === 'boolean'
        ? false
        : control === 'integer' || control === 'number'
          ? 10
          : control === 'enum'
            ? 'auto'
            : control === 'string_list'
              ? ['alpha']
              : control === 'record_map'
                ? { sample: '1' }
                : control === 'secret'
                  ? null
                  : 'default-val';
  const schema: Record<string, unknown> =
    over.schema
      ? { ...over.schema }
      : control === 'enum'
        ? { type: 'string', enum: ['auto', 'fast', 'strict'] }
        : control === 'string_list'
          ? { type: 'array', items: { type: 'string' } }
          : control === 'record_map'
            ? { type: 'object', additionalProperties: { type: 'string' } }
            : { type: control === 'secret' || control === 'chord' ? 'string' : control };
  const base: SettingFieldView = {
    path,
    key,
    title: over.title ?? `Setting ${key}`,
    description: over.description ?? `Controls ${path} behavior across the active workbench session.`,
    owner: over.owner ?? { kind: 'plugin', id: path.split('.')[0] ?? 'core' },
    control,
    schema,
    defaultValue,
    ...(control === 'secret'
      ? { secretState: over.secretState ?? { configured: true, source: 'user', sourceLabel: 'config.toml' } }
      : { effectiveValue: over.effectiveValue !== undefined ? over.effectiveValue : defaultValue }),
    source: over.source ?? 'default',
    locked: over.locked ?? false,
    modified: over.modified ?? false,
    reload: over.reload ?? 'hot',
    pendingRestart: over.pendingRestart ?? false,
    door: over.door ?? 'two-way',
    ...(over.advanced !== undefined ? { advanced: over.advanced } : {}),
    ...(over.lockReason !== undefined ? { lockReason: over.lockReason } : {}),
    ...(over.userValue !== undefined ? { userValue: over.userValue } : {}),
  };
  return base;
}

function make99Snapshot(): SettingsSnapshot {
  const uiFields: SettingFieldView[] = [
    makeField('ui.theme', 'enum', {
      title: 'Theme',
      owner: { kind: 'core', id: 'ui' },
      schema: { type: 'string', enum: ['terminal-one-dark', 'default', 'warm-paper', 'terminal'] },
      defaultValue: 'terminal-one-dark',
    }),
    makeField('ui.color_scheme', 'enum', {
      title: 'Color scheme',
      owner: { kind: 'core', id: 'ui' },
      schema: { type: 'string', enum: ['system', 'light', 'dark'] },
      defaultValue: 'dark',
    }),
    makeField('ui.density', 'enum', {
      title: 'Density',
      owner: { kind: 'core', id: 'ui' },
      schema: { type: 'string', enum: ['compact', 'default', 'comfortable'] },
      defaultValue: 'default',
    }),
    makeField('ui.contrast', 'enum', {
      title: 'Contrast',
      owner: { kind: 'core', id: 'ui' },
      schema: { type: 'string', enum: ['system', 'normal', 'more'] },
      defaultValue: 'system',
    }),
    makeField('ui.logo_fg', 'string', { title: 'Logo text', owner: { kind: 'core', id: 'ui' }, defaultValue: '#fafaf9' }),
    makeField('ui.logo_bg', 'string', { title: 'Logo background', owner: { kind: 'core', id: 'ui' }, defaultValue: '#18181b' }),
    makeField('ui.logo_accent', 'string', { title: 'Logo cursor', owner: { kind: 'core', id: 'ui' }, defaultValue: '#fafaf9' }),
  ];
  const uiKinds: readonly SettingControlKind[] = ['boolean', 'string', 'integer', 'boolean', 'string_list', 'number'];
  for (let i = 0; i < 20; i++) {
    uiFields.push(makeField(`ui.extra_${i}`, uiKinds[i % uiKinds.length]!, {
      owner: { kind: 'core', id: 'ui' },
      reload: i % 3 === 0 ? 'restart' : 'hot',
    }));
  }

  const sections: SettingsSectionView[] = [{
    id: 'ui',
    category: 'appearance',
    title: 'UI & Appearance',
    description: 'Theme, density, logo mark, and server-side interface preferences.',
    order: 0,
    fields: uiFields,
  }];

  const kinds: readonly SettingControlKind[] = ['string', 'boolean', 'integer', 'enum', 'string_list', 'record_map'];
  const catFor = (i: number): SettingsCategoryId =>
    i <= 4 ? 'appearance' : i <= 12 ? 'general' : i <= 19 ? 'models' : i <= 25 ? 'swarm' : 'plugins';

  for (let i = 2; i <= 99; i++) {
    const category = catFor(i);
    const id = i === 13 ? 'models' : category === 'plugins' ? `plugins.sec_${i}` : `${category}.sec_${i}`;
    const count = i === 99 ? 11 : 6;
    const fields: SettingFieldView[] = [];
    for (let j = 0; j < count; j++) {
      const path = `${id}.f_${j}`;
      if (i === 80 && j === 0) {
        fields.push(makeField(path, 'string', {
          title: 'Deep Modified Label',
          effectiveValue: 'custom-val',
          userValue: 'custom-val',
          source: 'user',
          modified: true,
        }));
      } else if (i === 82 && j === 0) {
        fields.push(makeField(path, 'string', {
          title: 'Deep Locked Flag',
          source: 'cli',
          locked: true,
          lockReason: 'Set by --flag',
        }));
      } else if (i === 84 && j === 0) {
        fields.push(makeField(path, 'boolean', {
          title: 'Deep Restart Gate',
          effectiveValue: true,
          userValue: true,
          source: 'user',
          modified: true,
          reload: 'restart',
          pendingRestart: true,
        }));
      } else if (i === 86 && j === 0) {
        fields.push(makeField(path, 'integer', { title: 'Deep Advanced Tuning', advanced: true }));
      } else if (i === 90 && j === 0) {
        fields.push(makeField(path, 'secret', { title: 'Deep Secret Token' }));
      } else if (i === 99 && j === count - 1) {
        fields.push(makeField(path, 'string', { title: 'Omega Tail Setting', effectiveValue: 'omega-needle' }));
      } else {
        fields.push(makeField(path, kinds[j % kinds.length]!, { reload: j % 4 === 0 ? 'restart' : 'hot' }));
      }
    }
    sections.push({
      id,
      category,
      title: `Section ${i}`,
      description: `Configuration options for ${id}.`,
      order: i,
      ...(category === 'plugins' ? { plugin: `sec_${i}` } : {}),
      fields,
    });
  }

  return {
    file: { path: '/etc/impromptu/config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 2 },
    pendingRestartKeys: ['plugins.sec_84.f_0'],
    allowRestart: true,
    sections,
    unmodeledSections: [],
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
<style>html, body, #host { margin: 0; inline-size: 100%; block-size: 100dvh; overflow: hidden; }</style>
<script type="importmap">${JSON.stringify({ imports }).replace(/</g, '\\u003c')}</script>
</head>
<body>
<div id="host"></div>
<script type="module">
import { signal } from '@imp/core/reactive.js';
import { findPageSearch } from '@imp/components/omnibox_helpers.js';
import { buildSettingsSearchItems, countModifiedFields, mountWorkbenchSettings } from '@plugin/workbench/settings.js';
window.__mod = { signal, findPageSearch, buildSettingsSearchItems, countModifiedFields, mountWorkbenchSettings };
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

describe('Workbench Settings lazy mounting & containment CDP (task-329)', { skip: SKIP_CDP }, () => {
  let srv: Server;
  let origin = '';
  let chr: ChildProcess;
  let tmpDir = '';
  let cdp: Cdp;
  const pageErrors: string[] = [];
  const snapJson = JSON.stringify(make99Snapshot());

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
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
    await new Promise<void>((r) => srv.listen(0, '127.0.0.1', r));
    origin = `http://127.0.0.1:${(srv.address() as AddressInfo).port}`;

    tmpDir = mkdtempSync(join(resolveTmpParent(), 'imp-s6a-cdp-'));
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
      const t = setTimeout(() => rej(new Error(`Chrome startup timed out: ${buf}`)), 15_000);
      chr.stderr?.on('data', (c) => {
        buf += String(c);
        const m = /DevTools listening on (ws:\/\/\S+)/.exec(buf);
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
        if (!p) return;
        pending.delete(m.id);
        if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
        else p.res(m.result ?? {});
      } else if (m.method === 'Runtime.exceptionThrown') {
        const det = m.params?.['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
        pageErrors.push(det?.exception?.description ?? det?.text ?? 'runtime exception');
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
      async evalJs<T>(expression: string): Promise<T> {
        const r = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
        const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
        if (ex) throw new Error(ex.exception?.description ?? ex.text ?? 'eval error');
        return (r['result'] as { value?: T } | undefined)?.value as T;
      },
      close: () => ws.close(),
    };
    await cdp.send('Page.enable');
    await cdp.send('Runtime.enable');
  });

  after(async () => {
    cdp?.close();
    chr?.kill('SIGKILL');
    srv?.close();
    await new Promise<void>((r) => setTimeout(r, 80));
    if (tmpDir) rmSync(tmpDir, { recursive: true, force: true, maxRetries: 5, retryDelay: 50 });
  });

  async function loadFresh(width: number, height: number, mobile: boolean): Promise<void> {
    await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width,
      height,
      deviceScaleFactor: mobile ? 2 : 1,
      mobile,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    await cdp.send('Page.navigate', { url: 'about:blank' });
    await cdp.send('Page.navigate', { url: `${origin}/` });
    for (let i = 0; i < 120; i++) {
      if (await cdp.evalJs<boolean>('Boolean(window.__ready)')) break;
      await new Promise<void>((r) => setTimeout(r, 30));
    }
    await cdp.evalJs(`(async () => {
      window.__snap = await (await fetch('/snap.json')).json();
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    })()`);
  }

  it('1. starts 99-section / 620-field Settings collapsed with 0 field rows, 0px overflow, CLS <= 0.01, and 0 revisit LoAFs across 375x812, 443x862 (4x CPU), 1024x768, and 1440x900', async () => {
    const viewports = [
      { label: '1440x900-1x', w: 1440, h: 900, mobile: false, cpu: 1 },
      { label: '1024x768-1x', w: 1024, h: 768, mobile: false, cpu: 1 },
      { label: '443x862-4x', w: 443, h: 862, mobile: true, cpu: 4 },
      { label: '375x812-1x', w: 375, h: 812, mobile: true, cpu: 1 },
    ];
    for (const vp of viewports) {
      await loadFresh(vp.w, vp.h, vp.mobile);
      await cdp.send('Emulation.setCPUThrottlingRate', { rate: vp.cpu });
      try {
        const res = await cdp.evalJs<{
          sections: number;
          fields: number;
          elSync: number;
          elSettled: number;
          allNodes: number;
          mountedSecs: number;
          mountedRows: number;
          l1Heights: number[];
          l1AllCollapsed: boolean;
          initialStorageCalls: number;
          versionCalls: number;
          verJsLoaded: boolean;
          setupCalls: number;
          provJsLoaded: boolean;
          overflow: number;
          cls: number;
          revisitLoafs: number[];
          hasRestartBanner: boolean;
          hasOfflineShell: boolean;
          tSync: number;
          tRevisit: number;
        }>(`(async () => {
          const { signal, mountWorkbenchSettings } = window.__mod;
          const host = document.getElementById('host');
          const loafs = [];
          let cls = 0;
          let storageCalls = 0;
          let versionCalls = 0;
          let setupCalls = 0;
          const poLoaf = new PerformanceObserver((l) => {
            for (const e of l.getEntries()) loafs.push(e.duration);
          });
          poLoaf.observe({ type: 'long-animation-frame', buffered: false });
          const poCls = new PerformanceObserver((l) => {
            for (const e of l.getEntries()) if (!e.hadRecentInput) cls += e.value;
          });
          poCls.observe({ type: 'layout-shift', buffered: false });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

          const ac = new AbortController();
          const snap = signal(window.__snap);
          const q = signal(''), mod = signal(false), sec = signal('');
          const t0 = performance.now();
          const m = mountWorkbenchSettings(host, {
            api: {
              getSettings: async () => snap.peek(),
              getRawSettings: async () => ({ file: snap.peek().file, toml: '[plugins.sec_80]\\nf_0 = "custom-val"\\n' }),
              patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek() }),
              requestRestart: async () => false,
            },
            snapshot: snap, query: q, modifiedOnly: mod, section: sec,
            versions: {
              getVersion: async () => { versionCalls++; return { server_version: '0.0.1', ui_version: 'v1', plugins: [] }; },
            },
            pluginSetup: {
              listSetup: async () => { setupCalls++; return { plugins: [] }; },
              putSecret: async () => ({ ok: true, plugin: 'x', key: 'k' }),
              verifySetup: async () => ({ ok: true, plugin: 'x', status: 'verified' }),
              togglePlugin: async () => {},
            },
            offlineStorage: {
              loadSnapshot: async () => (storageCalls++, {
                stats: {
                  records: { count: 1, bytes: 64 }, pages: { count: 1, bytes: 64 },
                  cachedBlobs: { count: 0, bytes: 0 }, stagedBlobs: { count: 0, bytes: 0 },
                  outbox: { count: 0, bytes: 0 }, drafts: { count: 0, bytes: 0 },
                },
                usageBytes: 128, quotaBytes: 4096, persisted: true,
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
          const tSync = +(performance.now() - t0).toFixed(1);
          const elSync = host.querySelectorAll('*').length;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          await new Promise((r) => setTimeout(r, 120));
          const elSettled = host.querySelectorAll('*').length;
          let allNodes = 0;
          const tw = document.createTreeWalker(host, NodeFilter.SHOW_ALL);
          while (tw.nextNode()) allNodes++;
          const page = host.querySelector('.imp-wb-settings');
          const overflow = page.scrollWidth - page.clientWidth;
          const mountedSecs = host.querySelectorAll('.imp-wb-settings-sec[data-section-id]').length;
          const mountedRows = host.querySelectorAll('.imp-wb-setting-row').length;
          const l1Btns = [...host.querySelectorAll('.imp-wb-disc-btn[data-level="1"]')].filter((b) => !b.closest('[hidden]'));
          const l1Heights = l1Btns.map((b) => Math.round(b.getBoundingClientRect().height));
          const l1AllCollapsed = l1Btns.every((b) => b.getAttribute('aria-expanded') === 'false');
          const initialStorageCalls = storageCalls;
          const verJsLoaded = performance.getEntriesByType('resource').some((e) => e.name.includes('versions.js'));
          const provJsLoaded = performance.getEntriesByType('resource').some((e) => e.name.includes('provider_onboarding.js'));
          const hasRestartBanner = Boolean(host.querySelector('[data-part="restart-banner"]') && !host.querySelector('[data-part="restart-banner"]').hidden);
          const hasOfflineShell = Boolean(host.querySelector('[data-part="offline-shell"]') && !host.querySelector('[data-part="offline-shell"]').hidden);

          // Revisit: hide -> settle -> unhide.
          host.hidden = true;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          await new Promise((r) => setTimeout(r, 80));
          const idx = loafs.length;
          const tr0 = performance.now();
          host.hidden = false;
          void m.refreshOfflineStorage();
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          const tRevisit = +(performance.now() - tr0).toFixed(1);
          await new Promise((r) => setTimeout(r, 120));
          const revisitLoafs = loafs.slice(idx).filter((d) => d > 50).map((d) => +d.toFixed(1));

          poLoaf.disconnect();
          poCls.disconnect();
          ac.abort();
          return {
            sections: window.__snap.sections.length,
            fields: window.__snap.sections.reduce((a, s) => a + s.fields.length, 0),
            elSync, elSettled, allNodes, mountedSecs, mountedRows, l1Heights, l1AllCollapsed,
            initialStorageCalls, versionCalls, verJsLoaded, setupCalls, provJsLoaded, overflow,
            cls: +cls.toFixed(4), revisitLoafs, hasRestartBanner, hasOfflineShell, tSync, tRevisit,
          };
        })()`);
        assert.equal(res.sections, 99);
        assert.equal(res.fields, 620);
        assert.ok(res.elSync < 250 && res.elSettled < 250, `${vp.label}: elements < 250 (${JSON.stringify(res)})`);
        assert.ok(res.allNodes < 350, `${vp.label}: total DOM nodes < 350 (got ${res.allNodes})`);
        assert.equal(res.mountedSecs, 0, `${vp.label}: 0 L2 section shells mounted while collapsed`);
        assert.equal(res.mountedRows, 0, `${vp.label}: 0 setting field rows mounted while collapsed`);
        assert.equal(res.l1Heights.length, 8, `${vp.label}: Versions + Providers + 5 categories + Offline & Storage`);
        assert.equal(res.l1AllCollapsed, true, `${vp.label}: all L1 headers collapsed`);
        for (const h of res.l1Heights) {
          if (vp.mobile) assert.ok(h >= 44 && h <= 48, `${vp.label}: mobile L1 height ${h} in [44, 48]`);
          else assert.ok(h >= 24 && h <= 40, `${vp.label}: desktop L1 height ${h} <= 40`);
        }
        assert.equal(res.initialStorageCalls, 0, `${vp.label}: offline storage deferred while collapsed`);
        assert.equal(res.versionCalls, 0, `${vp.label}: /api/version deferred while collapsed`);
        assert.equal(res.verJsLoaded, false, `${vp.label}: versions.js deferred while collapsed`);
        assert.equal(res.setupCalls, 0, `${vp.label}: provider setup deferred while collapsed`);
        assert.equal(res.provJsLoaded, false, `${vp.label}: provider_onboarding.js deferred while collapsed`);
        assert.ok(res.overflow <= 0, `${vp.label}: 0px horizontal overflow (got ${res.overflow})`);
        assert.ok(res.cls <= 0.01, `${vp.label}: CLS <= 0.01 (got ${res.cls})`);
        assert.deepEqual(res.revisitLoafs, [], `${vp.label}: 0 revisit LoAFs > 50ms (got ${JSON.stringify(res.revisitLoafs)})`);
        assert.equal(res.hasRestartBanner, true, `${vp.label}: restart banner visible`);
        assert.equal(res.hasOfflineShell, true, `${vp.label}: offline-shell visible`);
      } finally {
        await cdp.send('Emulation.setCPUThrottlingRate', { rate: 1 });
      }
    }
    assert.deepEqual(pageErrors, []);
  });

  it('2. mounts on scroll, jumps/focuses deep unmounted search hits, preserves Tab/Shift+Tab, drafts, secrets, capture geometry, devices & raw TOML', async () => {
    await loadFresh(1440, 900, false);
    await cdp.evalJs(`(async () => {
      const { signal, mountWorkbenchSettings } = window.__mod;
      const host = document.getElementById('host');
      const ac = new AbortController();
      const snap = signal(structuredClone(window.__snap));
      const q = signal(''), mod = signal(false), sec = signal('');
      const patches = [];
      const mounted = mountWorkbenchSettings(host, {
        api: {
          getSettings: async () => snap.peek(),
          getRawSettings: async () => ({ file: snap.peek().file, toml: '[plugins.sec_80]\\nf_0 = "custom-val"\\n' }),
          patchSettings: async (baseHash, ops) => {
            patches.push({ baseHash, ops });
            const next = structuredClone(snap.peek());
            next.file.baseHash = 'h-' + patches.length;
            for (const op of ops) {
              if (op.op === 'set') {
                for (const s of next.sections) {
                  const f = s.fields.find((x) => x.path === op.path);
                  if (f) {
                    if (!f.modified) next.file.overrideCount++;
                    f.effectiveValue = op.value;
                    f.userValue = op.value;
                    f.modified = true;
                    f.source = 'user';
                  }
                }
              }
            }
            return { ok: true, changedPaths: ops.map((o) => o.path), wrote: true, snapshot: next };
          },
          requestRestart: async () => true,
          getHello: async () => ({ capabilities: ['auth.device_tokens'] }),
          listDevices: async () => [{
            device_id: 'dev-1', label: 'Phone', platform: 'ios', app_version: '1.0',
            principal: 'human:owner', scopes: ['owner'], created_at_ms: 1700000000000,
            last_seen_ms: 1700000010000, refresh_expires_at_ms: 1702000000000,
            revoked_at_ms: null, revoke_reason: null, current: false,
          }],
        },
        snapshot: snap, query: q, modifiedOnly: mod, section: sec,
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
      window.__h = { ac, snap, q, mod, sec, patches, mounted };
      await new Promise((r) => setTimeout(r, 80));
    })()`);

    // Paired Devices + Offline/Storage start collapsed/unmounted, then expand cleanly; live logo/theme + raw TOML.
    const special = await cdp.evalJs<{
      devicesVisible: boolean;
      deviceRowBefore: boolean;
      quotaBefore: boolean;
      deviceRow: boolean;
      quotaText: string;
      logoPreviewBg: string | null;
      themeAfterPick: string;
      tomlText: string;
    }>(`(async () => {
      const devSec = document.querySelector('[data-part="paired-devices"]');
      const deviceRowBefore = Boolean(devSec?.querySelector('[data-device-id="dev-1"]'));
      const quotaBefore = Boolean(document.querySelector('[data-part="offline-storage-quota"]'));
      for (const k of ['cat:paired-devices', 'cat:offline-storage', 'cat:appearance', 'sec:ui']) {
        document.querySelector('[data-disc-key="' + k + '"]').click();
      }
      await new Promise((r) => setTimeout(r, 40));
      const quotaText = document.querySelector('[data-part="offline-storage-quota"]')?.textContent ?? '';
      const picker = document.querySelector('[data-setting-color="ui.logo_bg"]');
      picker.value = '#1e3a5f';
      picker.dispatchEvent(new Event('input', { bubbles: true }));
      const logoPreviewBg = document.querySelector('[data-part="logo-preview"] svg')?.getAttribute('data-logo-bg') ?? null;

      const themeSel = document.querySelector('[data-setting-input="ui.theme"]');
      themeSel.value = 'warm-paper';
      themeSel.dispatchEvent(new CustomEvent('imp-change', { detail: { value: 'warm-paper' }, bubbles: true }));
      const themeAfterPick = document.documentElement.dataset.theme || '';
      await new Promise((r) => setTimeout(r, 40));

      document.querySelector('[data-action="view-toml"]').click();
      let tomlText = '';
      for (let i = 0; i < 40; i++) {
        const cb = document.querySelector('#workbench-settings-toml-dialog imp-code-block');
        if (cb && String(cb.code || '').includes('custom-val')) { tomlText = String(cb.code); break; }
        await new Promise((r) => setTimeout(r, 20));
      }
      const dlg = document.querySelector('#workbench-settings-toml-dialog');
      if (dlg) dlg.close();
      return {
        devicesVisible: Boolean(devSec && !devSec.hidden),
        deviceRowBefore,
        quotaBefore,
        deviceRow: Boolean(devSec?.querySelector('[data-device-id="dev-1"]')),
        quotaText,
        logoPreviewBg,
        themeAfterPick,
        tomlText,
      };
    })()`);
    assert.equal(special.devicesVisible, true);
    assert.equal(special.deviceRowBefore, false);
    assert.equal(special.quotaBefore, false);
    assert.equal(special.deviceRow, true);
    assert.match(special.quotaText, /2 KiB/);
    assert.equal(special.logoPreviewBg, '#1e3a5f');
    assert.equal(special.themeAfterPick, 'warm-paper');
    assert.match(special.tomlText, /custom-val/);

    // Scrolling collapsed L2 headers mounts 0 rows; under a broad filter, IO mounts expanded deferred sections.
    const scrolled = await cdp.evalJs<{ collapsedAfter: string | undefined; before: string | undefined; after: string | undefined; rows: number }>(`(async () => {
      document.querySelector('[data-disc-key="cat:plugins"]').click();
      const c40 = document.querySelector('[data-section-id="plugins.sec_40"]');
      c40.scrollIntoView({ block: 'start', behavior: 'instant' });
      await new Promise((r) => setTimeout(r, 80));
      const collapsedAfter = c40.dataset.lazy;
      document.querySelector('[data-disc-key="cat:plugins"]').click();
      document.querySelector('.imp-wb-settings').scrollTop = 0;
      window.__h.q.value = 'f_';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await new Promise((r) => setTimeout(r, 40));
      const s40 = document.querySelector('[data-section-id="plugins.sec_40"]');
      const before = s40.dataset.lazy;
      s40.scrollIntoView({ block: 'start', behavior: 'instant' });
      for (let i = 0; i < 60; i++) {
        if (s40.dataset.lazy === 'mounted') break;
        await new Promise((r) => requestAnimationFrame(r));
      }
      return { collapsedAfter, before, after: s40.dataset.lazy, rows: s40.querySelectorAll('.imp-wb-setting-row').length };
    })()`);
    assert.equal(scrolled.collapsedAfter, 'deferred');
    assert.equal(scrolled.before, 'deferred');
    assert.equal(scrolled.after, 'mounted');
    assert.equal(scrolled.rows, 6);

    // Feedback-capture html[data-imp-capture="1"] forces content-visibility: visible without collapsing deferred shells.
    const capture = await cdp.evalJs<{
      cvBefore: string;
      cvDuring: string;
      shellDelta: number;
      targetDelta: number;
      sectionsDelta: number;
      heightDelta: number;
    }>(`(async () => {
      await new Promise((r) => setTimeout(r, 80));
      const page = document.querySelector('.imp-wb-settings');
      const sectionsEl = document.querySelector('[data-part="sections"]');
      const s40 = document.querySelector('[data-section-id="plugins.sec_40"]');
      const s70 = document.querySelector('[data-section-id="plugins.sec_70"]');
      const cvBefore = getComputedStyle(s70).contentVisibility;
      const shBefore = s70.getBoundingClientRect().height;
      const topBefore = s40.getBoundingClientRect().top;
      const secBefore = sectionsEl.getBoundingClientRect().height;
      const hBefore = page.scrollHeight;
      document.documentElement.setAttribute('data-imp-capture', '1');
      const cvDuring = getComputedStyle(s70).contentVisibility;
      const shDuring = s70.getBoundingClientRect().height;
      const topDuring = s40.getBoundingClientRect().top;
      const secDuring = sectionsEl.getBoundingClientRect().height;
      const hDuring = page.scrollHeight;
      document.documentElement.removeAttribute('data-imp-capture');
      return {
        cvBefore,
        cvDuring,
        shellDelta: Math.abs(shDuring - shBefore),
        targetDelta: Math.abs(topDuring - topBefore),
        sectionsDelta: Math.abs(secDuring - secBefore),
        heightDelta: Math.abs(hDuring - hBefore),
      };
    })()`);
    assert.equal(capture.cvBefore, 'auto');
    assert.equal(capture.cvDuring, 'visible');
    assert.ok(capture.shellDelta <= 1, `deferred shell height preserved during capture (delta=${capture.shellDelta})`);
    assert.ok(capture.targetDelta <= 1, `visible section offset preserved during capture (delta=${capture.targetDelta})`);
    assert.ok(capture.sectionsDelta <= 2, `99-section container height preserved during capture (delta=${capture.sectionsDelta})`);
    assert.ok(capture.heightDelta <= 32, `scrollHeight (incl. trailing offline-shell) preserved during capture (delta=${capture.heightDelta})`);

    // Keyboard Tab lands on sec_61 header then materializes its deferred panel; Shift+Tab enters deferred sec_59.
    await cdp.evalJs(`(() => {
      window.__h.mounted.materializeSection('plugins.sec_60');
      const s60 = document.querySelector('[data-section-id="plugins.sec_60"]');
      const btns = [...s60.querySelectorAll('button, input, textarea, [tabindex="0"]')]
        .filter((e) => !e.disabled && !e.hidden && e.getAttribute('tabindex') !== '-1' && !e.closest('[hidden],[popover]'));
      btns[btns.length - 1].focus({ preventScroll: true });
    })()`);
    assert.equal(await cdp.evalJs<string>(`document.querySelector('[data-section-id="plugins.sec_61"]').dataset.lazy`), 'deferred');
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    assert.equal(await cdp.evalJs<string | null>(`document.activeElement?.getAttribute('data-disc-key') ?? null`), 'sec:plugins.sec_61');
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9 });
    const tabFwd = await cdp.evalJs<{ state: string; inSec: boolean; isFirstKey: boolean }>(`(() => {
      const s61 = document.querySelector('[data-section-id="plugins.sec_61"]');
      const firstKey = s61.querySelector('.imp-wb-setting-key');
      return { state: s61.dataset.lazy, inSec: s61.contains(document.activeElement), isFirstKey: document.activeElement === firstKey };
    })()`);
    assert.deepEqual(tabFwd, { state: 'mounted', inSec: true, isFirstKey: true });

    await cdp.evalJs(`(() => {
      document.querySelector('[data-disc-key="sec:plugins.sec_60"]').focus({ preventScroll: true });
    })()`);
    assert.equal(await cdp.evalJs<string>(`document.querySelector('[data-section-id="plugins.sec_59"]').dataset.lazy`), 'deferred');
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, modifiers: 8 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, modifiers: 8 });
    const tabBack = await cdp.evalJs<{ state: string; inSec: boolean; isLast: boolean }>(`(() => {
      const s59 = document.querySelector('[data-section-id="plugins.sec_59"]');
      const focusables = [...s59.querySelectorAll('button, input, textarea, [tabindex="0"]')]
        .filter((e) => !e.disabled && !e.hidden && e.getAttribute('tabindex') !== '-1' && !e.closest('[hidden],[popover]'));
      return { state: s59.dataset.lazy, inSec: s59.contains(document.activeElement), isLast: document.activeElement === focusables[focusables.length - 1] };
    })()`);
    assert.deepEqual(tabBack, { state: 'mounted', inSec: true, isLast: true });

    // Clearing broad filter restores collapsed Plugins; page-search select on deep sec_99 expands, focuses & clears head.
    const jump = await cdp.evalJs<{
      pluginsRestoredCollapsed: boolean;
      itemCount: number;
      existedBefore: boolean;
      existedSync: boolean;
      focused: boolean;
      highlighted: boolean;
      clearOfHead: boolean;
      inViewport: boolean;
    }>(`(async () => {
      const page = document.querySelector('.imp-wb-settings');
      window.__h.q.value = '';
      page.scrollTop = 0;
      const pluginsRestoredCollapsed = document.querySelector('[data-disc-key="cat:plugins"]').getAttribute('aria-expanded') === 'false';
      const src = window.__mod.findPageSearch(page);
      const items = src.getItems();
      const targetPath = 'plugins.sec_99.f_10';
      const existedBefore = Boolean(document.querySelector('[data-setting-path="' + targetPath + '"]'));
      const item = items.find((i) => i.id === 'setting:' + targetPath);
      item.onSelect();
      const row = document.querySelector('[data-setting-path="' + targetPath + '"]');
      const existedSync = Boolean(row);
      const focused = Boolean(row && row.contains(document.activeElement) && document.activeElement.tagName === 'INPUT');
      const highlighted = Boolean(row && row.hasAttribute('data-imp-search-highlight'));
      let clearOfHead = false, inViewport = false;
      for (let i = 0; i < 80; i++) {
        const head = document.querySelector('.imp-wb-settings-head').getBoundingClientRect();
        const pr = page.getBoundingClientRect();
        const r = row.getBoundingClientRect();
        clearOfHead = r.top >= head.bottom - 1;
        inViewport = clearOfHead && r.bottom <= pr.bottom + 1;
        if (inViewport) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      await new Promise((r) => setTimeout(r, 250));
      const head = document.querySelector('.imp-wb-settings-head').getBoundingClientRect();
      const pr = page.getBoundingClientRect();
      const r = row.getBoundingClientRect();
      return {
        pluginsRestoredCollapsed,
        itemCount: items.length,
        existedBefore,
        existedSync,
        focused,
        highlighted,
        clearOfHead: r.top >= head.bottom - 1,
        inViewport: r.top >= head.bottom - 1 && r.bottom <= pr.bottom + 1,
      };
    })()`);
    assert.equal(jump.pluginsRestoredCollapsed, true);
    assert.equal(jump.itemCount, 622); // 620 fields + Paired Devices section + 1 device
    assert.equal(jump.existedBefore, false);
    assert.equal(jump.existedSync, true);
    assert.equal(jump.focused, true);
    assert.equal(jump.highlighted, true);
    assert.equal(jump.clearOfHead, true);
    assert.equal(jump.inViewport, true);

    // Dirty draft + validation error + secret guard across filter/refresh, then save & restore lazy DOM.
    const drafts = await cdp.evalJs<{
      tagHits: Record<string, boolean>;
      restoredDraft: string;
      restoredErr: string;
      secretMarked: boolean;
      secretBlank: boolean;
      savedVal: unknown;
      modCount: number;
      clearedNodes: number;
      confirmOpened: boolean;
    }>(`(async () => {
      const { q, snap, mounted, patches } = window.__h;
      const page = document.querySelector('.imp-wb-settings');
      page.scrollTop = 0;

      mounted.materializeSection('plugins.sec_80');
      const strNative = document.querySelector('[data-setting-input="plugins.sec_80.f_0"] input');
      strNative.value = 'draft-cdp';
      strNative.dispatchEvent(new Event('input', { bubbles: true }));

      const intNative = document.querySelector('[data-setting-input="plugins.sec_80.f_2"] input');
      intNative.value = '1.5';
      intNative.dispatchEvent(new Event('input', { bubbles: true }));
      intNative.dispatchEvent(new Event('change', { bubbles: true }));

      mounted.materializeSection('plugins.sec_90');
      const secHost = document.querySelector('[data-setting-input="plugins.sec_90.f_0"]');
      const secretMarked = secHost?.dataset.impSecret === '1'
        && document.querySelector('[data-setting-path="plugins.sec_90.f_0"] [data-secret-configured]')?.dataset.secretConfigured === 'true';
      const secNative = secHost.querySelector('input');
      secNative.value = 'ephemeral-secret';
      secNative.dispatchEvent(new Event('input', { bubbles: true }));

      const tagHits = {};
      for (const [tok, path] of [
        ['#modified', 'plugins.sec_80.f_0'],
        ['#locked', 'plugins.sec_82.f_0'],
        ['#restart', 'plugins.sec_84.f_0'],
        ['#advanced', 'plugins.sec_86.f_0'],
      ]) {
        q.value = tok;
        tagHits[tok] = Boolean(document.querySelector('[data-setting-path="' + path + '"]'));
      }

      // Non-conflicting snapshot refresh + clear filter restores lazy DOM (< 1,800 nodes).
      q.value = '';
      page.scrollTop = 0;
      const next = structuredClone(snap.peek());
      next.file.baseHash = 'h-ext';
      snap.value = next;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      let clearedNodes = 0;
      const tw = document.createTreeWalker(document.getElementById('host'), NodeFilter.SHOW_ALL);
      while (tw.nextNode()) clearedNodes++;

      mounted.materializeSection('plugins.sec_80');
      const restoredNative = document.querySelector('[data-setting-input="plugins.sec_80.f_0"] input');
      const restoredDraft = restoredNative.value;
      const restoredErr = document.querySelector('[data-setting-path="plugins.sec_80.f_2"] .imp-wb-setting-err')?.textContent ?? '';
      restoredNative.dispatchEvent(new Event('change', { bubbles: true }));
      await new Promise((r) => setTimeout(r, 40));

      mounted.materializeSection('plugins.sec_90');
      const secretBlank = document.querySelector('[data-setting-input="plugins.sec_90.f_0"] input').value === '';

      // Restart button opens lazily-attached <imp-confirm-gate>.
      document.querySelector('[data-action="restart-server"]').click();
      await new Promise((r) => requestAnimationFrame(r));
      const gate = document.querySelector('#workbench-settings-confirm');
      const confirmOpened = Boolean(gate && gate.open);
      if (gate) gate.open = false;

      window.__h.ac.abort();
      return {
        tagHits,
        restoredDraft,
        restoredErr,
        secretMarked,
        secretBlank,
        savedVal: patches[patches.length - 1]?.ops?.[0]?.value,
        modCount: window.__mod.countModifiedFields(snap.peek()),
        clearedNodes,
        confirmOpened,
      };
    })()`);
    assert.deepEqual(drafts.tagHits, { '#modified': true, '#locked': true, '#restart': true, '#advanced': true });
    assert.equal(drafts.restoredDraft, 'draft-cdp');
    assert.match(drafts.restoredErr, /valid integer/);
    assert.equal(drafts.secretMarked, true);
    assert.equal(drafts.secretBlank, true);
    assert.equal(drafts.savedVal, 'draft-cdp');
    assert.equal(drafts.modCount, 3);
    assert.ok(drafts.clearedNodes < 1800, `cleared filter restores < 1,800 DOM nodes (got ${drafts.clearedNodes})`);
    assert.equal(drafts.confirmOpened, true);
    assert.deepEqual(pageErrors, []);
  });

  it('3. verifies hierarchical L1->L2->L3+ disclosure, skeleton CLS, Enter/Space, focus-visible, LTR/RTL, reduced-motion, and dark/light AA across 4 viewports', async () => {
    await loadFresh(443, 862, true);
    const boot = await cdp.evalJs<{
      skelCls: number;
      skelShown: boolean;
      rowsAfterL1: number;
      rowsAfterL2: number;
      advOpenAfterL2: string | null;
      childOpenAfterL2: string | null;
      rowsAfterL3: number;
      focusFieldOk: boolean;
      cueWeight: string;
      minFontPx: number;
      ltrClosed: string;
      ltrOpen: string;
      rtlClosed: string;
      rtlOpen: string;
      motionNoneDur: string;
      minContrast: Record<string, number>;
      filterRestored: boolean;
    }>(`(async () => {
      const { signal, mountWorkbenchSettings } = window.__mod;
      const host = document.getElementById('host');
      const data = structuredClone(window.__snap);
      data.pendingRestartKeys = [];
      const s86 = data.sections.find((s) => s.id === 'plugins.sec_86');
      s86.enabledField = {
        ...s86.fields[0], path: 'plugins.sec_86.enabled', key: 'enabled', title: 'Enabled',
        control: 'boolean', schema: { type: 'boolean' }, defaultValue: true, effectiveValue: true,
        advanced: false, modified: false,
      };
      data.sections.push({
        id: 'plugins.sec_86.sub', category: 'plugins', title: 'Nested Sub', order: 90, plugin: s86.plugin,
        fields: [{
          ...s86.fields[0], path: 'plugins.sec_86.sub.leaf', key: 'leaf', title: 'Leaf',
          advanced: false, modified: true, source: 'user', effectiveValue: 'v',
        }],
      });
      const ac = new AbortController();
      const snap = signal(null);
      const q = signal(''), mod = signal(false), sec = signal('');
      let resolveInit;
      const initialLoad = new Promise((r) => { resolveInit = r; });
      const mounted = mountWorkbenchSettings(host, {
        api: {
          getSettings: async () => data,
          getRawSettings: async () => ({ file: data.file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: data }),
          requestRestart: async () => false,
        },
        initialLoad,
        snapshot: snap, query: q, modifiedOnly: mod, section: sec,
        offlineShell: { state: signal({ phase: 'ready', warmedUiVersion: 'v1' }), clearShellCache: async () => {} },
        setQuery: (v) => { q.value = v; },
        setModifiedOnly: (v) => { mod.value = v; },
        setSection: (v) => { sec.value = v; },
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      let skelCls = 0;
      const po = new PerformanceObserver((l) => {
        for (const e of l.getEntries()) if (!e.hadRecentInput) skelCls += e.value;
      });
      po.observe({ type: 'layout-shift', buffered: false });
      await new Promise((r) => setTimeout(r, 150));
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      const skelShown = host.querySelector('[data-part="loading"]')?.hidden === false;
      snap.value = data;
      resolveInit(data);
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      await new Promise((r) => setTimeout(r, 80));
      for (const e of po.takeRecords()) if (!e.hadRecentInput) skelCls += e.value;
      po.disconnect();

      const btn = (k) => document.querySelector('[data-disc-key="' + k + '"]');
      btn('cat:plugins').click();
      const rowsAfterL1 = host.querySelectorAll('.imp-wb-setting-row').length;
      btn('sec:plugins.sec_86').click();
      const rowsAfterL2 = host.querySelectorAll('.imp-wb-setting-row').length;
      const advOpenAfterL2 = btn('grp:plugins.sec_86:advanced')?.getAttribute('aria-expanded') ?? null;
      const childOpenAfterL2 = btn('sec:plugins.sec_86.sub')?.getAttribute('aria-expanded') ?? null;
      btn('grp:plugins.sec_86:advanced').click();
      const rowsAfterL3 = host.querySelectorAll('.imp-wb-setting-row').length;

      // Collapse sub, test focusField clears filter and reveals L3 child leaf, then restore check.
      q.value = 'ui.theme';
      const leafRow = mounted.focusField('plugins.sec_86.sub.leaf');
      const focusFieldOk = Boolean(leafRow && !leafRow.closest('[hidden]') && leafRow.contains(document.activeElement) && q.peek() === '');

      // Filter auto-expands Appearance; clearing restores Appearance collapsed and Plugins/sec_86 open.
      q.value = 'ui.theme';
      const appOpenFiltered = btn('cat:appearance').getAttribute('aria-expanded') === 'true';
      q.value = '';
      const filterRestored = appOpenFiltered
        && btn('cat:appearance').getAttribute('aria-expanded') === 'false'
        && btn('cat:plugins').getAttribute('aria-expanded') === 'true'
        && btn('sec:plugins.sec_86').getAttribute('aria-expanded') === 'true';

      // Chevron mirroring LTR/RTL + [data-motion="none"] 0s transition.
      document.documentElement.dataset.motion = 'none';
      const closedBtn = btn('cat:appearance');
      const openBtn = btn('cat:plugins');
      const motionNoneDur = getComputedStyle(closedBtn, '::before').transitionDuration;
      const ltrClosed = getComputedStyle(closedBtn, '::before').transform;
      const ltrOpen = getComputedStyle(openBtn, '::before').transform;
      document.documentElement.dir = 'rtl';
      const rtlClosed = getComputedStyle(closedBtn, '::before').transform;
      const rtlOpen = getComputedStyle(openBtn, '::before').transform;
      document.documentElement.dir = 'ltr';
      delete document.documentElement.dataset.motion;

      const cueWeight = getComputedStyle(openBtn.querySelector('[data-part="disc-count"]')).fontWeight;
      const texts = [...host.querySelectorAll('.imp-wb-disc-title, .imp-wb-disc-cue')].filter((e) => !e.closest('[hidden]'));
      const minFontPx = Math.min(...texts.map((e) => parseFloat(getComputedStyle(e).fontSize)));

      // WCAG AA contrast of L1/L2/L3 disclosure titles & cues in dark + light themes.
      const cv = document.createElement('canvas'); cv.width = 1; cv.height = 1;
      const ctx = cv.getContext('2d', { willReadFrequently: true });
      const lum = (color) => {
        ctx.clearRect(0, 0, 1, 1);
        ctx.fillStyle = color;
        ctx.fillRect(0, 0, 1, 1);
        const [r, g, b] = ctx.getImageData(0, 0, 1, 1).data;
        const lin = (c) => { const s = c / 255; return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4; };
        return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
      };
      const minContrast = {};
      const page = host.querySelector('.imp-wb-settings');
      for (const [label, theme, scheme] of [
        ['one-dark-dark', 'terminal-one-dark', 'dark'],
        ['one-dark-light', 'terminal-one-dark', 'light'],
        ['warm-paper-light', 'warm-paper', 'light'],
      ]) {
        document.documentElement.dataset.theme = theme;
        document.documentElement.dataset.scheme = scheme;
        document.documentElement.style.colorScheme = scheme;
        await new Promise((r) => requestAnimationFrame(r));
        const bgL = lum(getComputedStyle(page).backgroundColor);
        let lo = 21;
        for (const el of texts) {
          const fgL = lum(getComputedStyle(el).color);
          const cr = (Math.max(fgL, bgL) + 0.05) / (Math.min(fgL, bgL) + 0.05);
          if (cr < lo) lo = cr;
        }
        minContrast[label] = +lo.toFixed(2);
      }
      window.__h3 = { ac };
      return {
        skelCls: +skelCls.toFixed(4), skelShown, rowsAfterL1, rowsAfterL2, advOpenAfterL2, childOpenAfterL2,
        rowsAfterL3, focusFieldOk, cueWeight, minFontPx,
        ltrClosed, ltrOpen, rtlClosed, rtlOpen, motionNoneDur, minContrast, filterRestored,
      };
    })()`);

    assert.equal(boot.skelShown, true, 'cold skeleton revealed after 120ms gate');
    assert.ok(boot.skelCls <= 0.01, `quiet->skeleton->snapshot CLS <= 0.01 (got ${boot.skelCls})`);
    assert.equal(boot.rowsAfterL1, 0);
    assert.equal(boot.rowsAfterL2, 6); // enabled + 5 non-advanced fields
    assert.equal(boot.advOpenAfterL2, 'false');
    assert.equal(boot.childOpenAfterL2, 'false');
    assert.equal(boot.rowsAfterL3, 7);
    assert.equal(boot.focusFieldOk, true);
    assert.equal(boot.filterRestored, true);
    assert.equal(boot.cueWeight, '400');
    assert.ok(boot.minFontPx >= 11, `font floor >= 11px (got ${boot.minFontPx})`);
    assert.notEqual(boot.ltrClosed, boot.rtlClosed, 'collapsed chevron mirrors in RTL');
    assert.notEqual(boot.ltrOpen, boot.rtlOpen, 'expanded chevron mirrors in RTL');
    assert.equal(boot.motionNoneDur, '0s');
    for (const [label, cr] of Object.entries(boot.minContrast)) {
      assert.ok(cr >= 4.5, `${label} WCAG AA contrast >= 4.5 (got ${cr})`);
    }

    // prefers-reduced-motion: reduce -> 0s transition.
    await cdp.send('Emulation.setEmulatedMedia', { media: 'screen', features: [{ name: 'prefers-reduced-motion', value: 'reduce' }] });
    const prmDur = await cdp.evalJs<string>(`getComputedStyle(document.querySelector('[data-disc-key="cat:appearance"]'), '::before').transitionDuration`);
    await cdp.send('Emulation.setEmulatedMedia', { media: 'screen', features: [] });
    assert.equal(prmDur, '0s');

    // Keyboard Tab activates unclipped :focus-visible; Enter expands and Space collapses.
    await cdp.evalJs(`document.querySelector('[data-disc-key="cat:general"]').focus()`);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, modifiers: 8 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, modifiers: 8 });
    const focusOutline = await cdp.evalJs<{ key: string | null; matches: boolean; style: string; width: string; offset: string }>(`(() => {
      const b = document.activeElement;
      const cs = getComputedStyle(b);
      return { key: b?.getAttribute('data-disc-key') ?? null, matches: Boolean(b?.matches(':focus-visible')), style: cs.outlineStyle, width: cs.outlineWidth, offset: cs.outlineOffset };
    })()`);
    assert.deepEqual(focusOutline, { key: 'cat:appearance', matches: true, style: 'solid', width: '2px', offset: '-2px' });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', text: '\r', windowsVirtualKeyCode: 13 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    assert.equal(await cdp.evalJs<string>(`document.querySelector('[data-disc-key="cat:appearance"]').getAttribute('aria-expanded')`), 'true');
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: ' ', code: 'Space', text: ' ', windowsVirtualKeyCode: 32 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: ' ', code: 'Space', windowsVirtualKeyCode: 32 });
    assert.equal(await cdp.evalJs<string>(`document.querySelector('[data-disc-key="cat:appearance"]').getAttribute('aria-expanded')`), 'false');
    await cdp.evalJs(`Promise.all(document.getAnimations().map((a) => a.finished.catch(() => {})))`);

    // Expanded L1/L2/L3 geometry & 0px overflow in LTR + RTL across 375, 443, 1024, 1440.
    for (const vp of [
      { w: 375, h: 812, mobile: true },
      { w: 443, h: 862, mobile: true },
      { w: 1024, h: 768, mobile: false },
      { w: 1440, h: 900, mobile: false },
    ]) {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: vp.w, height: vp.h, deviceScaleFactor: 1, mobile: vp.mobile });
      await cdp.send('Emulation.setTouchEmulationEnabled', vp.mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
      for (const dir of ['ltr', 'rtl']) {
        const g = await cdp.evalJs<{ ov: number; minH: number; maxH: number; minW: number }>(`(async () => {
          document.documentElement.dir = ${JSON.stringify(dir)};
          await new Promise((r) => requestAnimationFrame(r));
          const page = document.querySelector('.imp-wb-settings');
          const btns = [...page.querySelectorAll('.imp-wb-disc-btn')].filter((b) => !b.closest('[hidden]'));
          const rects = btns.map((b) => b.getBoundingClientRect());
          return {
            ov: page.scrollWidth - page.clientWidth,
            minH: Math.min(...rects.map((r) => r.height)),
            maxH: Math.max(...rects.map((r) => r.height)),
            minW: Math.min(...rects.map((r) => r.width)),
          };
        })()`);
        assert.ok(g.ov <= 0, `${vp.w}x${vp.h} ${dir}: overflow ${g.ov}`);
        if (vp.mobile) {
          assert.ok(g.minH >= 44 && g.maxH <= 48 && g.minW >= 44, `${vp.w}x${vp.h} ${dir}: hit ${JSON.stringify(g)}`);
        } else {
          assert.ok(g.minH >= 24 && g.maxH <= 40, `${vp.w}x${vp.h} ${dir}: height ${JSON.stringify(g)}`);
        }
      }
    }
    await cdp.evalJs(`window.__h3.ac.abort()`);
    assert.deepEqual(pageErrors, []);
  });
});
