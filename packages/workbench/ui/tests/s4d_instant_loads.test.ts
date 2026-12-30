// S4d regression tests: keep-alive `[[ui.pages]]` split detailWidget panes, inactive containment,
// active-page-only 1P plugin boot with P0 promotion & P2 idle siblings, deferred single-flight
// `hydrateSettings()`, and 4-viewport zero-CLS / zero-overflow CDP verification (task-345).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { type Server, type ServerResponse, createServer as createHttpServer } from 'node:http';
import { type AddressInfo, createServer as createNetServer } from 'node:net';
import { registerHooks } from 'node:module';
import { dirname, extname, join, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/platform/')) {
      const sub = specifier.slice('@imp/platform/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/platform', `${sub}.ts`)).href, context);
    }
    if (
      (specifier.startsWith('./') || specifier.startsWith('../')) &&
      context.parentURL?.startsWith(pathToFileURL(REPO_ROOT).href)
    ) {
      if (specifier.endsWith('.js')) {
        return nextResolve(`${specifier.slice(0, -3)}.ts`, context);
      }
      if (!/\.[a-z]+$/i.test(specifier)) {
        return nextResolve(`${specifier}.ts`, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const g = globalThis as Record<string, unknown>;
if (typeof g['HTMLElement'] === 'undefined') {
  g['HTMLElement'] = class HTMLElement {};
}
if (typeof g['customElements'] === 'undefined') {
  const reg = new Map<string, unknown>();
  g['customElements'] = {
    get: (name: string) => reg.get(name),
    define: (name: string, ctor: unknown) => { reg.set(name, ctor); },
  };
}

const wbMod = await import('../index.ts');

const CHROME = findChromeBin();
const IMP_BIN = [
  process.env['IMP_BIN'],
  resolve(REPO_ROOT, 'target/debug/imp'),
  resolve(REPO_ROOT, 'target/release/imp'),
].find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME_SKIP = !CHROME && !REQUIRE_CDP ? 'Chrome unavailable' : false;
const LIVE_CDP_SKIP = !CHROME && !REQUIRE_CDP
  ? 'Chrome unavailable'
  : !IMP_BIN && !REQUIRE_CDP
    ? 'IMP_BIN unavailable'
    : false;

const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.mjs': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
};

const SPLIT_PAGES = [
  {
    id: 'alpha',
    plugin: 'alpha',
    title: 'Alpha',
    icon: 'message-circle',
    nav: 'primary',
    navOrder: 10,
    defaultPriority: 10,
    mode: 'module',
    layout: 'split',
    widget: 'alpha.list',
    detailWidget: 'alpha.detail',
    detailTitle: 'Item',
    detailParam: 'item',
    split: {
      ratios: [0.6, 0.4],
      minSizesPx: [340, 300],
      persistKey: 'alpha.split',
      allowSwapFloat: false,
      drawerBelowPx: 1120,
      stackBelowPx: 768,
    },
    params: ['scope', 'item', 'q'],
    scopeParam: 'scope',
    filterParams: ['q'],
    unwindParams: ['item'],
    aliases: [{ id: 'alpha_sub', params: { scope: 'sub' }, title: 'Alpha Sub', omnibox: true }],
    omnibox: true,
    focus: true,
  },
  {
    id: 'beta',
    plugin: 'beta',
    title: 'Beta',
    icon: 'check-square',
    nav: 'primary',
    navOrder: 20,
    defaultPriority: 20,
    mode: 'module',
    layout: 'split',
    widget: 'beta.list',
    detailWidget: 'beta.detail',
    detailTitle: 'Record',
    detailParam: 'rec',
    split: {
      ratios: [0.62, 0.38],
      minSizesPx: [340, 300],
      persistKey: 'beta.split',
      allowSwapFloat: false,
      drawerBelowPx: 1120,
      stackBelowPx: 768,
    },
    params: ['rec', 'q'],
    filterParams: ['q'],
    unwindParams: ['rec'],
    aliases: [{ id: 'beta_alias', params: { q: 'pinned' }, title: 'Beta Pinned', omnibox: true }],
    omnibox: true,
    focus: true,
  },
  {
    id: 'gamma',
    plugin: 'gamma',
    title: 'Gamma',
    icon: 'layers',
    nav: 'primary',
    navOrder: 30,
    defaultPriority: 30,
    mode: 'frame',
    layout: 'split',
    frameUrl: '/plugin-assets/gamma/3333333333333333/ui/dist/primary.js',
    detailFrameUrl: '/plugin-assets/gamma/3333333333333333/ui/dist/detail.js',
    detailTitle: 'Sandboxed Detail',
    detailParam: 'doc',
    params: ['doc'],
    unwindParams: ['doc'],
    omnibox: true,
    focus: true,
  },
] as const;

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createNetServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
  close(): void;
}

async function openCdp(wsUrl: string): Promise<Cdp> {
  const ws = new WebSocket(wsUrl);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', rej, { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const subs = new Map<string, Array<(p: Record<string, unknown>) => void>>();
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
    } else if (m.method) {
      for (const fn of subs.get(m.method) ?? []) fn(m.params ?? {});
    }
  });
  ws.addEventListener('close', () => {
    for (const p of pending.values()) p.rej(new Error('CDP closed'));
    pending.clear();
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => { subs.set(method, [...(subs.get(method) ?? []), fn]); },
    close: () => ws.close(),
  };
}

async function stopProc(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.exitCode !== null) return;
  proc.kill('SIGTERM');
  await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
  if (proc.exitCode === null) {
    proc.kill('SIGKILL');
    await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
  }
}

async function launchChrome(): Promise<{ proc: ChildProcess; cdp: Cdp; debugPort: number; tmp: string; stop: () => Promise<void> }> {
  assert.ok(CHROME, 'Chrome binary required');
  const tmp = mkdtempSync(join(resolveTmpParent(), 'imp-s4d-chr-'));
  const cPort = await allocPort();
  const proc = spawn(
    CHROME,
    ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${tmp}`, 'about:blank'],
    { stdio: 'ignore' },
  );
  let wsUrl = '';
  for (let i = 0; i < 120 && !wsUrl; i++) {
    try {
      const list = (await (await fetch(`http://127.0.0.1:${cPort}/json/list`)).json()) as Array<{ type?: string; webSocketDebuggerUrl?: string }>;
      wsUrl = list.find((t) => t.type === 'page')?.webSocketDebuggerUrl ?? '';
    } catch { /* retry */ }
    if (!wsUrl) await new Promise((r) => setTimeout(r, 50));
  }
  if (!wsUrl) {
    proc.kill('SIGKILL');
    rmSync(tmp, { recursive: true, force: true });
    throw new Error('Chrome CDP did not start');
  }
  const cdp = await openCdp(wsUrl);
  await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
  return {
    proc,
    cdp,
    debugPort: cPort,
    tmp,
    stop: async () => {
      try { cdp.close(); } catch { /* ignore */ }
      await stopProc(proc);
      try { rmSync(tmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); } catch { /* ignore */ }
    },
  };
}

async function evalAsync<T>(cdp: Cdp, body: string): Promise<T> {
  const r = await cdp.send('Runtime.evaluate', {
    expression: `(async () => { ${body} })()`,
    awaitPromise: true,
    returnByValue: true,
  });
  const ex = r['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
  if (ex) throw new Error(ex.exception?.description ?? ex.text ?? JSON.stringify(ex));
  return (r['result'] as { value: T }).value;
}

function buildHarnessHtml(gateIdle: boolean): string {
  const compCss = readdirSync(resolve(REPO_ROOT, 'clients/web/components'))
    .filter((f) => f.endsWith('.css') && f !== 'canvas_annotator.css')
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/clients/web/components/${f}">`)
    .join('\n');
  const wbCss = readdirSync(resolve(REPO_ROOT, 'packages/workbench/ui'))
    .filter((f) => f.endsWith('.css'))
    .sort()
    .map((f) => `  <link rel="stylesheet" href="/repo/packages/workbench/ui/${f}">`)
    .join('\n');
  const idleGate = gateIdle
    ? `<script>
    (() => {
      let seq = 0;
      const q = new Map();
      window.__s4dIdleQueue = q;
      window.requestIdleCallback = (cb) => { const id = ++seq; q.set(id, cb); return id; };
      window.cancelIdleCallback = (id) => { q.delete(id); };
      window.__s4dFlushIdle = () => {
        const cbs = [...q.values()];
        q.clear();
        for (const cb of cbs) cb({ didTimeout: false, timeRemaining: () => 50 });
        return cbs.length;
      };
    })();
  </script>`
    : '';
  return `<!doctype html>
<html lang="en" data-theme="default" data-scheme="dark" data-motion="reduce">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
  <title>Workbench S4d Harness</title>
  <link rel="stylesheet" href="/repo/clients/web/dist/theme.css">
  <link rel="stylesheet" href="/repo/clients/web/dist/boot.css">
${compCss}
${wbCss}
  <script type="importmap">
  {
    "imports": {
      "@imp/theme": "/assets/ui/theme/index.js",
      "@imp/theme/": "/assets/ui/theme/",
      "@imp/core/": "/assets/ui/core/",
      "@imp/components/": "/assets/ui/components/"
    }
  }
  </script>
  ${idleGate}
</head>
<body>
  <div id="imp-root" data-imp-shell="mvp"></div>
  <script type="module">
    import * as wb from '/repo/packages/workbench/ui/dist/index.js';
    window.__wbMod = wb;
    window.__s4dSplitPages = ${JSON.stringify(SPLIT_PAGES)};
    window.__s4dMakeSettings = (userName = 'alice', defaultView = '') => ({
      file: '/tmp/config.toml',
      baseHash: 'hash-s4d-1',
      pendingRestartKeys: [],
      allowRestart: false,
      unmodeledSections: [],
      sections: [
        {
          id: 'ui',
          title: 'Interface',
          description: 'Appearance and identity',
          category: 'Core',
          order: 10,
          fields: [
            {
              path: 'ui.theme', key: 'theme', label: 'Theme', description: 'Color theme',
              kind: { type: 'enum', options: ['system', 'light', 'dark'] },
              defaultValue: 'system', effectiveValue: 'system', source: 'default',
              modified: false, locked: false, restartRequired: false, secret: false,
            },
            {
              path: 'ui.user_name', key: 'user_name', label: 'User name', description: 'Display handle',
              kind: { type: 'string' },
              defaultValue: '', effectiveValue: userName, source: 'user',
              modified: true, locked: false, restartRequired: false, secret: false,
            },
          ],
        },
        {
          id: 'plugins.workbench',
          title: 'Workbench',
          description: 'Shell defaults',
          category: 'Plugins',
          plugin: 'workbench',
          order: 20,
          fields: [
            {
              path: 'plugins.workbench.default_view', key: 'default_view', label: 'Default view',
              description: 'Landing page', kind: { type: 'string' },
              defaultValue: '', effectiveValue: defaultView, source: defaultView ? 'user' : 'default',
              modified: Boolean(defaultView), locked: false, restartRequired: false, secret: false,
            },
          ],
        },
      ],
    });
    window.__s4dMakeBackend = (opts = {}) => {
      let settingsCalls = 0;
      const backend = {
        fetchBootstrap: async () => ({ messages: [], mentions: [], lastSeq: 1, uiVersion: 's4d-test', uiConstructions: [] }),
        fetchPluginManifest: opts.fetchPluginManifest ?? (async () => ({ enabled: [], disabled: [], attachmentSources: [] })),
        fetchAttachmentSources: async () => [],
        listAttachmentSourceItems: async () => [],
        attachSourceItem: async () => { throw new Error('unused'); },
        uploadSourceFile: async () => { throw new Error('unused'); },
        fetchPendingApprovals: async () => ({ ok: true, items: [], count: 0 }),
        commitReply: async () => ({ ok: true, messageId: 'm-1' }),
        submitFeedback: async () => ({ ok: true, id: 'fb-1' }),
        subscribeEvents: (handlers) => {
          opts.onSubscribe?.(handlers);
          handlers.onOpen();
          return () => {};
        },
        settings: {
          getSettings: async () => {
            settingsCalls += 1;
            if (opts.getSettings) return opts.getSettings();
            return window.__s4dMakeSettings();
          },
          patchSettings: async () => { throw new Error('unused'); },
          getRawConfig: async () => ({ file: '/tmp/config.toml', content: '' }),
          requestRestart: async () => ({ ok: true }),
        },
      };
      return { backend, getSettingsCalls: () => settingsCalls };
    };
    window.__s4dReady = true;
  </script>
</body>
</html>`;
}

function makePluginModuleJs(name: string, ver: string): string {
  return [
    `window.__s4dLog.push('import:${name}:${ver}');`,
    `export function registerWorkbenchPlugin(wb) {`,
    `  window.__s4dLog.push('register:${name}:${ver}');`,
    `  return wb.registerPlugin({`,
    `    plugin: '${name}',`,
    `    widgets: {`,
    `      '${name}.list': (host) => {`,
    `        window.__s4dMounts['${name}.list'] = (window.__s4dMounts['${name}.list'] ?? 0) + 1;`,
    `        const el = host.ownerDocument.createElement('div');`,
    `        el.dataset.mounted = '${name}.list:${ver}';`,
    `        el.textContent = '${name} list ${ver}';`,
    `        host.append(el);`,
    `        return () => { window.__s4dUnmounts['${name}.list'] = (window.__s4dUnmounts['${name}.list'] ?? 0) + 1; };`,
    `      },`,
    `      '${name}.detail': (host) => {`,
    `        window.__s4dMounts['${name}.detail'] = (window.__s4dMounts['${name}.detail'] ?? 0) + 1;`,
    `        const el = host.ownerDocument.createElement('div');`,
    `        el.dataset.mounted = '${name}.detail:${ver}';`,
    `        el.textContent = '${name} detail ${ver}';`,
    `        host.append(el);`,
    `        return () => { window.__s4dUnmounts['${name}.detail'] = (window.__s4dUnmounts['${name}.detail'] ?? 0) + 1; };`,
    `      },`,
    `    },`,
    `    commands: [{ id: '${name}.ping', title: 'Ping ${name}', description: 'Ping', door: 'read', capabilities: [], run: () => 'pong:${name}:${ver}' }],`,
    `  });`,
    `}`,
  ].join('\n');
}

async function startHarnessServer(): Promise<{
  baseUrl: string;
  pluginHits: string[];
  sseClients: Set<ServerResponse>;
  setSseAuthStatus: (status: number) => void;
  setStoreUid: (uid: string) => void;
  stop: () => Promise<void>;
}> {
  const pluginHits: string[] = [];
  const sseClients = new Set<ServerResponse>();
  let sseAuthStatus = 200;
  let storeUid = 's4d-uid-1';
  const sendJson = (res: ServerResponse, status: number, body: unknown): void => {
    const buf = Buffer.from(JSON.stringify(body));
    res.writeHead(status, { 'content-type': 'application/json; charset=utf-8', 'content-length': String(buf.length), 'cache-control': 'no-store' });
    res.end(buf);
  };
  const server: Server = createHttpServer((req, res) => {
    const url = new URL(req.url ?? '/', 'http://127.0.0.1');
    const p = url.pathname;
    if (p === '/') {
      const html = Buffer.from(buildHarnessHtml(url.searchParams.get('gateIdle') === '1'));
      res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'content-length': String(html.length), 'cache-control': 'no-store' });
      res.end(html);
      return;
    }
    if (p.startsWith('/assets/ui/')) {
      const rel = `clients/web/${decodeURIComponent(p.slice('/assets/ui/'.length))}`;
      const slash = rel.lastIndexOf('/');
      const abs = slash > 0 ? resolve(REPO_ROOT, rel.slice(0, slash), 'dist', rel.slice(slash + 1)) : '';
      if (!abs || !abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
        res.writeHead(404); res.end('not found'); return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
      res.end(readFileSync(abs));
      return;
    }
    if (p.startsWith('/repo/')) {
      const rel = decodeURIComponent(p.slice('/repo/'.length));
      const abs = resolve(REPO_ROOT, rel);
      if (!abs.startsWith(REPO_ROOT + '/') || !existsSync(abs)) {
        res.writeHead(404); res.end('not found'); return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(abs)] ?? 'application/octet-stream' });
      res.end(readFileSync(abs));
      return;
    }
    const pm = /^\/plugin-assets\/([a-z0-9_]+)\/([0-9a-f]{16})\/ui\/dist\/index\.js$/.exec(p);
    if (pm) {
      const [, name, sha] = pm;
      pluginHits.push(`${name}:${sha}`);
      const ver = sha!.startsWith('9') ? 'v2' : 'v1';
      const js = Buffer.from(makePluginModuleJs(name!, ver));
      res.writeHead(200, { 'content-type': 'text/javascript; charset=utf-8', 'content-length': String(js.length), 'cache-control': 'no-store' });
      res.end(js);
      return;
    }
    if (p === '/api/events') {
      if (sseAuthStatus !== 200) {
        sendJson(res, sseAuthStatus, { error: 'unauthorized' });
        return;
      }
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache', connection: 'keep-alive' });
      res.write(`event: hello\ndata: ${JSON.stringify({ store_uid: storeUid, schema_version: 1, head_seq: 1, events_floor_seq: 0 })}\n\n`);
      sseClients.add(res);
      req.on('close', () => sseClients.delete(res));
      return;
    }
    if (p === '/api/settings') {
      if (sseAuthStatus === 401) { sendJson(res, 401, { error: 'unauthorized' }); return; }
      sendJson(res, 200, { file: '/tmp/config.toml', base_hash: 'h1', pending_restart_keys: [], allow_restart: false, unmodeled_sections: [], sections: [] });
      return;
    }
    if (p === '/api/read') {
      if (sseAuthStatus === 401) { sendJson(res, 401, { error: 'unauthorized' }); return; }
      sendJson(res, 200, { ok: true, nodes: [], edges: [], rows: [], head_seq: 1, store_uid: storeUid, schema_version: 1 });
      return;
    }
    if (p === '/api/inbox') {
      sendJson(res, 200, { ok: true, store_id: 'default', pending_count: 0, by_kind: {}, count: 0, items: [] });
      return;
    }
    if (p === '/api/mvp/plugins') {
      sendJson(res, 200, { enabled: [], disabled: [], attachmentSources: [] });
      return;
    }
    if (p === '/api/attachments/sources') {
      sendJson(res, 200, { ok: true, sources: [] });
      return;
    }
    if (p === '/api/frame') {
      sendJson(res, 200, { ok: true, url: 'about:blank', token: 'tok' });
      return;
    }
    sendJson(res, 200, { ok: true, messages: [], mentions: [], last_seq: 1, ui_version: 's4d-test' });
  });
  await new Promise<void>((res) => server.listen(0, '127.0.0.1', () => res()));
  const addr = server.address() as AddressInfo;
  return {
    baseUrl: `http://127.0.0.1:${addr.port}`,
    pluginHits,
    sseClients,
    setSseAuthStatus: (s) => { sseAuthStatus = s; },
    setStoreUid: (u) => { storeUid = u; },
    stop: () => new Promise<void>((res) => {
      for (const c of sseClients) c.destroy();
      sseClients.clear();
      server.closeAllConnections?.();
      server.close(() => res());
    }),
  };
}

describe('packages/workbench — S4d instant loads (task-345)', () => {
  it('1. resolveActiveRoutePage matches S3a precedence: ?view= primary -> alias -> default_view -> (defaultPriority, navOrder, id, plugin)', () => {
    const reg = wbMod.buildWorkbenchPageRegistry(
      SPLIT_PAGES.map((p) => wbMod.normalizeWorkbenchPageInput(p)!),
    );
    assert.equal(wbMod.resolveActiveRoutePage(reg, 'beta', 'alpha')?.id, 'beta');
    assert.equal(wbMod.resolveActiveRoutePage(reg, 'beta_alias', 'alpha')?.id, 'beta');
    assert.equal(wbMod.resolveActiveRoutePage(reg, '', 'beta')?.id, 'beta');
    assert.equal(wbMod.resolveActiveRoutePage(reg, '', 'beta_alias')?.id, 'beta');
    assert.equal(wbMod.resolveActiveRoutePage(reg, 'unknown_page', 'beta')?.id, 'beta');
    assert.equal(wbMod.resolveActiveRoutePage(reg, '', 'missing_default')?.id, 'alpha');
    assert.equal(wbMod.resolveActiveRoutePage(reg, '', '')?.id, 'alpha');
    assert.equal(wbMod.resolveActiveRoutePage(reg, 'gamma', '')?.mode, 'frame');

    // ASCII lexical tie-break on (defaultPriority, navOrder, id, plugin) matches Rust Ord ('-' < '_').
    const tieReg = wbMod.buildWorkbenchPageRegistry([
      wbMod.normalizeWorkbenchPageInput({ id: 'p_two', plugin: 'zeta', title: 'Two', icon: 'eye', defaultPriority: 50, navOrder: 10, widget: 'zeta.two' })!,
      wbMod.normalizeWorkbenchPageInput({ id: 'p-one', plugin: 'zeta', title: 'One', icon: 'eye', defaultPriority: 50, navOrder: 10, widget: 'zeta.one' })!,
    ]);
    assert.equal(wbMod.resolveActiveRoutePage(tieReg, '', '')?.id, 'p-one');
  });

  it('2. preserves G8 isolation, R8 hygiene (0 section signs in // comments, 0 ts-suppress/any), and inactive-containment CSS rules', () => {
    const shellCss = readFileSync(resolve(WB_UI, 'shell.css'), 'utf8');
    assert.match(shellCss, /\[data-pane-inactive='true'\]\s*\{[^}]*content-visibility:\s*hidden;/s);
    assert.match(shellCss, /\.imp-wb-page-split\[data-detail-hidden='true'\][^{]*\{\s*grid-template-columns:\s*minmax\(0,\s*1fr\);/s);
    assert.match(shellCss, /\[data-plugins-pending='true'\]\[data-active-plugin-ready='true'\]\s*\.imp-wb-nav\s*\{\s*visibility:\s*visible;/s);
    const r8Re = new RegExp('@ts' + '-(?:ignore|expect-error|nocheck)|:\\s*any\\b');
    for (const rel of ['shell.ts', 'pages.ts', 'index.ts', 'omnibox.ts', 'topbar.ts']) {
      const src = readFileSync(resolve(WB_UI, rel), 'utf8');
      for (const [idx, line] of src.split('\n').entries()) {
        if (/^\s*\/\//.test(line) && !/^\s*\/\/\//.test(line)) {
          assert.equal(line.includes('\u00a7'), false, `${rel}:${idx + 1} has section sign in // comment`);
        }
      }
      assert.doesNotMatch(src, r8Re, `${rel} must satisfy R8 strict-TS hygiene`);
      assert.doesNotMatch(
        src,
        /['"](?:swarm\.feed|swarm\.thread|swarm\.agents|swarm\.agent_detail|tasks\.board|tasks\.detail|flywheel\.panel|models\.quota|models\.quota_detail|diff\.review)['"]/,
        `${rel} must remain G8-clean with 0 hardcoded sibling widget IDs`,
      );
    }
  });

  it('3. CDP harness: keep-alive split detail (mountCount=1, a11y, Escape/focus, frame isolation, all teardowns), deferred single-flight hydrateSettings, and active-page-only boot + P0 promotion + G1', { skip: CHROME_SKIP }, async () => {
    const harness = await startHarnessServer();
    const chr = await launchChrome();
    const loadPage = async (gateIdle: boolean): Promise<void> => {
      await chr.cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
      await chr.cdp.send('Page.navigate', { url: `${harness.baseUrl}/?gateIdle=${gateIdle ? '1' : '0'}` });
      const deadline = Date.now() + 10_000;
      while (Date.now() < deadline) {
        try {
          if (await evalAsync<boolean>(chr.cdp, 'return Boolean(window.__s4dReady);')) return;
        } catch { /* wait */ }
        await new Promise((r) => setTimeout(r, 25));
      }
      throw new Error('harness page did not become ready');
    };
    try {
      // (A) Keep-alive detailWidget, a11y, Escape/focus restore, frame isolation, unregister/principal/signOut/destroy.
      await loadPage(true);
      const ka = await evalAsync<Record<string, unknown>>(chr.cdp, `
        const wb = window.__wbMod;
        const root = document.getElementById('imp-root');
        let streamHandler = null;
        let currentUser = 'alice';
        const { backend } = window.__s4dMakeBackend({
          getSettings: async () => window.__s4dMakeSettings(currentUser),
          onSubscribe: (h) => { streamHandler = h.onEvent; },
        });
        const handle = wb.mountWorkbench(root, {
          url: wb.createMemoryUrlDriver('?view=alpha'),
          backend,
          loadPlugins: false,
          initialPages: window.__s4dSplitPages,
        });
        let detailMounts = 0, detailUnmounts = 0, primaryMounts = 0, detailNode = null, closedEscHits = 0;
        let originBtn = null;
        handle.registerWidget('alpha.list', (host) => {
          primaryMounts += 1;
          originBtn = document.createElement('button');
          originBtn.textContent = 'Open item-1';
          host.append(originBtn);
        });
        const unregAlphaDetail = handle.registerWidget('alpha.detail', (host) => {
          detailMounts += 1;
          const el = document.createElement('div');
          el.dataset.part = 'scroll';
          el.style.cssText = 'overflow:auto;height:100%;';
          const btn = document.createElement('button');
          btn.textContent = 'Detail action';
          btn.addEventListener('keydown', (ev) => { if (ev['key'] === 'Escape') closedEscHits += 1; });
          const filler = document.createElement('div');
          filler.style.height = '2400px';
          el.append(btn, filler);
          host.append(el);
          detailNode = el;
          return () => { detailUnmounts += 1; };
        });
        handle.registerWidget('beta.list', (host) => {
          const el = document.createElement('div'); el.textContent = 'beta'; host.append(el);
        });
        let betaMounts = 0, betaUnmounts = 0;
        handle.registerWidget('beta.detail', (host) => {
          betaMounts += 1;
          const el = document.createElement('div'); el.textContent = 'beta-det'; host.append(el);
          return () => { betaUnmounts += 1; };
        });

        const alphaSplit = root.querySelector('[data-wb-view="alpha"]');
        const betaSplit = root.querySelector('[data-wb-view="beta"]');
        const settingsPane = root.querySelector('[data-wb-view="settings"]');
        const alphaDetPane = root.querySelector('#pane-alpha-detail');
        const alphaDetSlot = root.querySelector('[data-widget-slot="alpha.detail"]');
        const initOk = primaryMounts === 1 && detailMounts === 0
          && !alphaSplit.hidden && !alphaSplit.inert && !alphaSplit.dataset.paneInactive
          && betaSplit.hidden && betaSplit.inert && betaSplit.dataset.paneInactive === 'true'
          && getComputedStyle(betaSplit).contentVisibility === 'hidden'
          && settingsPane.hidden && settingsPane.inert && settingsPane.dataset.paneInactive === 'true'
          && alphaDetPane.hidden && alphaDetPane.inert
          && alphaDetPane.dataset.detailHidden === 'true' && alphaDetPane.dataset.paneInactive === 'true'
          && getComputedStyle(alphaDetPane).contentVisibility === 'hidden';

        originBtn.focus();
        handle.openDetail('item-1');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const firstNode = detailNode;
        detailNode.scrollTop = 180;
        const scrollBefore = detailNode.scrollTop;
        const openOk = detailMounts === 1 && !alphaDetPane.hidden && !alphaDetPane.inert
          && alphaDetPane.dataset.detailHidden === 'false' && !alphaDetPane.dataset.paneInactive;

        // Escape unwinds open detail & restores focus to origin button.
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        await new Promise((r) => requestAnimationFrame(r));
        const focusRestored = document.activeElement === originBtn;
        const innerBtn = alphaDetPane.querySelector('button');
        innerBtn.focus();
        const focusTrapped = alphaDetPane.contains(document.activeElement);
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
        const closedOk = detailMounts === 1 && detailUnmounts === 0
          && alphaDetPane.hidden && alphaDetPane.inert
          && alphaDetPane.dataset.detailHidden === 'true' && alphaDetPane.dataset.paneInactive === 'true'
          && alphaSplit.dataset.detailHidden === 'true' && alphaDetSlot.contains(firstNode)
          && closedEscHits === 0 && !focusTrapped;

        const t0 = performance.now();
        handle.openDetail('item-1');
        const reopenMs = performance.now() - t0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const scrollAfter = detailNode.scrollTop;
        const reopenOk = detailMounts === 1 && detailUnmounts === 0 && detailNode === firstNode
          && !alphaDetPane.hidden && !alphaDetPane.inert && !alphaDetPane.dataset.paneInactive;

        // Cross-page switch keeps alpha & beta details warm (1 mount each).
        handle.navigateView('beta', { rec: 'r-1' });
        const switchOk = detailUnmounts === 0 && betaMounts === 1
          && alphaSplit.hidden && alphaSplit.inert && alphaSplit.dataset.paneInactive === 'true'
          && alphaDetPane.inert && alphaDetPane.dataset.paneInactive === 'true';
        handle.closeDetail();
        handle.navigateView('alpha');
        handle.openDetail('item-2');
        const secondItemOk = detailMounts === 1 && detailUnmounts === 0 && betaUnmounts === 0;
        handle.closeDetail();

        // Ring 2/3 mode='frame' split detail still unmounts cleanly on close.
        handle.navigateView('gamma', { doc: 'd-1' });
        const gammaSlot = root.querySelector('[data-widget-slot="frame:gamma:detail"]');
        const frameOpenCount = gammaSlot.childElementCount;
        handle.closeDetail();
        const frameClosedCount = gammaSlot.childElementCount;

        // Dynamic page unregister destroys warm detail.
        let dynMounts = 0, dynUnmounts = 0;
        const unregDyn = handle.registerPage({
          id: 'dyn', plugin: 'dyn', title: 'Dyn', icon: 'eye', layout: 'split',
          widget: 'dyn.list', detailWidget: 'dyn.detail', detailParam: 'id', params: ['id'], unwindParams: ['id'],
        });
        handle.registerWidget('dyn.list', () => {});
        handle.registerWidget('dyn.detail', () => { dynMounts += 1; return () => { dynUnmounts += 1; }; });
        handle.navigateView('dyn', { id: 'x-1' });
        handle.closeDetail();
        const dynWarm = dynMounts === 1 && dynUnmounts === 0;
        unregDyn();
        const dynDestroyed = dynUnmounts === 1;

        // Widget unregister tears down warm closed detail.
        unregAlphaDetail();
        const widgetUnregOk = detailUnmounts === 1 && alphaDetSlot.childNodes.length === 0;

        // Initial anon -> alice hydration preserves warm beta detail; alice -> bob rotation tears it down.
        await handle.hydrateSettings();
        const betaAfterInitHydrate = betaUnmounts;
        currentUser = 'bob';
        streamHandler({ kind: 'settings.changed', seq: 2, payload: { changed_paths: ['ui.user_name'] } });
        await new Promise((r) => setTimeout(r, 30));
        const betaAfterPrincipalChange = betaUnmounts;

        // Reopen -> close -> signOut destroys warm detail.
        handle.navigateView('beta', { rec: 'r-2' });
        handle.closeDetail();
        const betaBeforeSignOut = betaUnmounts;
        await handle.signOut({ navigate: false });
        const betaAfterSignOut = betaUnmounts;

        return {
          initOk, openOk, focusRestored, closedOk, reopenMs, reopenOk, scrollBefore, scrollAfter,
          switchOk, secondItemOk, frameOpenCount, frameClosedCount, dynWarm, dynDestroyed,
          widgetUnregOk, betaAfterInitHydrate, betaAfterPrincipalChange, betaBeforeSignOut, betaAfterSignOut,
        };
      `);
      assert.equal(ka['initOk'], true, JSON.stringify(ka));
      assert.equal(ka['openOk'], true, JSON.stringify(ka));
      assert.equal(ka['focusRestored'], true, JSON.stringify(ka));
      assert.equal(ka['closedOk'], true, JSON.stringify(ka));
      assert.equal(ka['reopenOk'], true, JSON.stringify(ka));
      assert.ok(Number(ka['reopenMs']) <= 16, `expected <= 16ms reopen, got ${ka['reopenMs']}ms`);
      assert.equal(ka['scrollBefore'], 180);
      assert.equal(ka['scrollAfter'], 180);
      assert.equal(ka['switchOk'], true, JSON.stringify(ka));
      assert.equal(ka['secondItemOk'], true, JSON.stringify(ka));
      assert.ok(Number(ka['frameOpenCount']) >= 1, JSON.stringify(ka));
      assert.equal(ka['frameClosedCount'], 0, 'frame detail must unmount on close');
      assert.equal(ka['dynWarm'], true);
      assert.equal(ka['dynDestroyed'], true);
      assert.equal(ka['widgetUnregOk'], true);
      assert.equal(ka['betaAfterInitHydrate'], 0, 'initial anon->user hydration must not wipe warm detail');
      assert.equal(ka['betaAfterPrincipalChange'], 1, 'principal rotation must wipe warm detail');
      assert.equal(ka['betaBeforeSignOut'], 1);
      assert.equal(ka['betaAfterSignOut'], 2, 'signOut must wipe warm detail');

      // (B) Store-scope (store_uid) rotation + purge (401/auth-wipe) + destroy teardown via live SSE transport.
      harness.setStoreUid('s4d-uid-1');
      harness.setSseAuthStatus(200);
      await loadPage(true);
      await evalAsync<void>(chr.cdp, `
        const wb = window.__wbMod;
        window.__s4dDet = { m: 0, u: 0 };
        const h = wb.mountWorkbench(document.getElementById('imp-root'), {
          url: wb.createMemoryUrlDriver('?view=alpha'),
          connectEvents: true,
          loadPlugins: false,
          initialPages: window.__s4dSplitPages,
        });
        window.__s4dH = h;
        h.registerWidget('alpha.list', () => {});
        h.registerWidget('alpha.detail', () => {
          window.__s4dDet.m += 1;
          return () => { window.__s4dDet.u += 1; };
        });
      `);
      for (let i = 0; i < 80 && harness.sseClients.size === 0; i++) await new Promise((r) => setTimeout(r, 25));
      assert.ok(harness.sseClients.size > 0, 'expected live SSE client');
      await evalAsync<void>(chr.cdp, `
        await new Promise((r) => setTimeout(r, 40));
        window.__s4dH.openDetail('item-1');
        window.__s4dH.closeDetail();
      `);
      harness.setStoreUid('s4d-uid-2');
      for (const c of harness.sseClients) {
        c.write(`event: hello\ndata: ${JSON.stringify({ store_uid: 's4d-uid-2', schema_version: 1, head_seq: 1, events_floor_seq: 0 })}\n\n`);
      }
      await new Promise((r) => setTimeout(r, 80));
      const afterUid = await evalAsync<{ m: number; u: number }>(chr.cdp, 'return window.__s4dDet;');
      assert.equal(afterUid.m, 1);
      assert.equal(afterUid.u, 1, 'store_uid rotation must destroy warm keep-alive detailWidget');
      const afterPurgeAndDestroy = await evalAsync<{ afterPurge: number; afterDestroy: number }>(chr.cdp, `
        window.__s4dH.openDetail('item-2');
        window.__s4dH.closeDetail();
        await window.__s4dH.state.purgeAll();
        const afterPurge = window.__s4dDet.u;
        window.__s4dH.destroy();
        const wb = window.__wbMod;
        const root = document.getElementById('imp-root');
        root.replaceChildren();
        let dm = 0, du = 0;
        const h2 = wb.mountWorkbench(root, {
          url: wb.createMemoryUrlDriver('?view=alpha'),
          backend: window.__s4dMakeBackend().backend,
          loadPlugins: false,
          initialPages: window.__s4dSplitPages,
        });
        h2.registerWidget('alpha.list', () => {});
        h2.registerWidget('alpha.detail', () => { dm += 1; return () => { du += 1; }; });
        h2.openDetail('item-3');
        h2.closeDetail();
        if (dm !== 1 || du !== 0) throw new Error('expected warm detail before destroy');
        h2.destroy();
        return { afterPurge, afterDestroy: du };
      `);
      assert.equal(afterPurgeAndDestroy.afterPurge, 2, 'state purge (401/auth-wipe) must destroy warm detailWidget');
      assert.equal(afterPurgeAndDestroy.afterDestroy, 1, 'shell destroy() must destroy warm detailWidget');

      // (C) Deferred single-flight hydrateSettings (non-settings, ?/#/> incl. missing signal, /?view=settings, P2 idle, destroy-before-idle).
      await loadPage(true);
      const hs = await evalAsync<Record<string, unknown>>(chr.cdp, `
        const wb = window.__wbMod;
        const mountFresh = (search, opts) => {
          const root = document.getElementById('imp-root');
          root.replaceChildren();
          const stub = window.__s4dMakeBackend(opts);
          const h = wb.mountWorkbench(root, {
            url: wb.createMemoryUrlDriver(search),
            backend: stub.backend,
            loadPlugins: false,
            initialPages: window.__s4dSplitPages,
          });
          return { h, stub };
        };
        let release = null;
        const a = mountFresh('?view=alpha', {
          getSettings: () => new Promise((res) => { release = () => res(window.__s4dMakeSettings()); }),
        });
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r, 10)));
        const eagerCalls = a.stub.getSettingsCalls();
        const provs = a.h.omnibox.element.providers;
        const goProv = provs.find((p) => p.id === 'workbench.omnibox.go');
        const qProv = provs.find((p) => p.triggers?.includes('?') && p.id !== 'workbench.omnibox.layouts');
        const tagProv = provs.find((p) => p.triggers?.includes('#'));
        const qAc = new AbortController();
        // Invoke > without signal (Oracle #6d compat) + ? + # + navigateView('settings') + hydrateSettings().
        const goP = Promise.resolve(goProv.query({ query: 'interface', trigger: '>' }));
        const qP = qProv ? Promise.resolve(qProv.query({ query: 'theme', trigger: '?', target: null, signal: qAc.signal })) : Promise.resolve([]);
        const tagP = tagProv ? Promise.resolve(tagProv.query({ query: 'ui', trigger: '#', target: null, signal: qAc.signal })) : Promise.resolve([]);
        a.h.navigateView('settings');
        const hydP = a.h.hydrateSettings();
        await new Promise((r) => setTimeout(r, 10));
        const inflightCalls = a.stub.getSettingsCalls();
        release();
        const [goItems, , , snap] = await Promise.all([goP, qP, tagP, hydP]);
        const afterCalls = a.stub.getSettingsCalls();
        const hasUiSection = goItems.some((it) => it.id === 'go:settings:ui');
        a.h.destroy();

        // Direct /?view=settings boot: immediate single-flight 1 GET without flushing P2 idle.
        let releaseB = null;
        const b = mountFresh('?view=settings', {
          getSettings: () => new Promise((res) => { releaseB = () => res(window.__s4dMakeSettings()); }),
        });
        for (let i = 0; i < 40 && b.stub.getSettingsCalls() === 0; i++) {
          await new Promise((r) => setTimeout(r, 5));
        }
        const directEager = b.stub.getSettingsCalls();
        const bHyd = b.h.hydrateSettings();
        releaseB?.();
        await bHyd;
        const directAfter = b.stub.getSettingsCalls();
        b.h.destroy();

        // P2 idle hydration + destroy-before-idle cancellation.
        const c = mountFresh('?view=alpha');
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r, 10)));
        const beforeIdle = c.stub.getSettingsCalls();
        window.__s4dFlushIdle();
        await new Promise((r) => setTimeout(r, 10));
        const afterIdle = c.stub.getSettingsCalls();
        c.h.destroy();

        const d = mountFresh('?view=alpha');
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r, 10)));
        d.h.destroy();
        window.__s4dFlushIdle();
        const afterDestroyIdle = d.stub.getSettingsCalls();

        return { eagerCalls, inflightCalls, afterCalls, hasSnap: Boolean(snap), hasUiSection, directEager, directAfter, beforeIdle, afterIdle, afterDestroyIdle };
      `);
      assert.deepEqual(hs, {
        eagerCalls: 0,
        inflightCalls: 1,
        afterCalls: 1,
        hasSnap: true,
        hasUiSection: true,
        directEager: 1,
        directAfter: 1,
        beforeIdle: 0,
        afterIdle: 1,
        afterDestroyIdle: 0,
      });

      // (D) Active-page-only 1P boot, immediate P0 nav-click & command promotion, G1, plugin reload/disable, headless stage.
      harness.pluginHits.length = 0;
      await loadPage(true);
      const boot = await evalAsync<Record<string, unknown>>(chr.cdp, `
        const wb = window.__wbMod;
        window.__s4dLog = [];
        window.__s4dMounts = {};
        window.__s4dUnmounts = {};
        const sha = (c) => c.repeat(16);
        const mkPage = (id, order) => wb.normalizeWorkbenchPageInput({
          id, plugin: id, title: id.toUpperCase(), icon: 'activity', nav: 'primary',
          navOrder: order, defaultPriority: order, mode: 'module', layout: 'split',
          widget: id + '.list', detailWidget: id + '.detail', detailParam: 'did',
          params: ['did'], unwindParams: ['did'],
        });
        let manifest = {
          enabled: [
            { name: 'alpha', sha16: sha('a'), trust: 'first-party', ring: 'ring1a', entryUrl: '/plugin-assets/alpha/' + sha('a') + '/ui/dist/index.js', omnibox: { enabled: true }, pages: [wb.normalizeWorkbenchPageInput(window.__s4dSplitPages[0])] },
            { name: 'beta', sha16: sha('b'), trust: 'first-party', ring: 'ring1b', entryUrl: '/plugin-assets/beta/' + sha('b') + '/ui/dist/index.js', omnibox: { enabled: true }, pages: [wb.normalizeWorkbenchPageInput(window.__s4dSplitPages[1])] },
            { name: 'delta', sha16: sha('d'), trust: 'first-party', ring: 'ring1b', entryUrl: '/plugin-assets/delta/' + sha('d') + '/ui/dist/index.js', omnibox: { enabled: true }, pages: [mkPage('delta', 40)] },
            { name: 'eps', sha16: sha('e'), trust: 'first-party', ring: 'ring1b', entryUrl: '/plugin-assets/eps/' + sha('e') + '/ui/dist/index.js', omnibox: { enabled: true }, pages: [mkPage('eps', 50)] },
            { name: 'gamma', sha16: sha('c'), trust: 'first-party', ring: 'ring1b', entryUrl: '/plugin-assets/gamma/' + sha('c') + '/ui/dist/index.js', omnibox: { enabled: true } },
            { name: 'ringtwo', sha16: sha('2'), trust: 'community', ring: 'ring2', entryUrl: '/plugin-assets/ringtwo/' + sha('2') + '/ui/dist/index.js' },
            { name: 'offplug', sha16: sha('f'), trust: 'first-party', ring: 'ring1b', entryUrl: '/plugin-assets/offplug/' + sha('f') + '/ui/dist/index.js' },
          ],
          disabled: ['offplug'],
          attachmentSources: [],
        };
        const root = document.getElementById('imp-root');
        const { backend, getSettingsCalls } = window.__s4dMakeBackend({ fetchPluginManifest: async () => manifest });
        const h = wb.mountWorkbench(root, {
          url: wb.createMemoryUrlDriver('?view=beta'),
          backend,
          loadPlugins: true,
        });
        for (let i = 0; i < 80 && root.querySelector('[data-widget="workbench.shell"]')?.dataset.activePluginReady !== 'true'; i++) {
          await new Promise((r) => setTimeout(r, 10));
        }
        await new Promise((r) => requestAnimationFrame(() => setTimeout(r, 10)));
        const shell = root.querySelector('[data-widget="workbench.shell"]');
        const navEl = root.querySelector('.imp-wb-nav');
        const logBeforeIdle = [...window.__s4dLog];
        const settledBeforeIdle = h.pluginsSettled.peek();
        const navVisibleBeforeIdle = navEl ? getComputedStyle(navEl).visibility : 'missing';
        const settingsBeforeIdle = getSettingsCalls();

        // Click sibling nav button + concurrent view command (single-flight) + dispatch unloaded sibling command eps.ping.
        const alphaBtn = root.querySelector('button[data-nav-view="alpha"], .imp-wb-nav button[aria-label="Alpha"], button[aria-label="Alpha"]');
        if (alphaBtn) alphaBtn.click(); else h.navigateView('alpha');
        const [, pingRes] = await Promise.all([
          h.dispatcher.dispatch('workbench.view.alpha', { item: 'a-1' }),
          h.dispatcher.dispatch('eps.ping'),
        ]);
        for (let i = 0; i < 80 && !window.__s4dMounts['alpha.detail']; i++) {
          await new Promise((r) => setTimeout(r, 10));
        }
        const logAfterPromote = [...window.__s4dLog];
        const settledAfterPromote = h.pluginsSettled.peek();
        h.closeDetail();
        const alphaUnmountsWhileWarm = window.__s4dUnmounts['alpha.detail'] ?? 0;

        // Release P2 idle -> delta loads & pluginsSettled becomes true & data-plugins-pending clears.
        window.__s4dFlushIdle();
        for (let i = 0; i < 80 && !h.pluginsSettled.peek(); i++) {
          await new Promise((r) => setTimeout(r, 10));
        }
        const logAfterIdle = [...window.__s4dLog];
        const settledAfterIdle = h.pluginsSettled.peek();
        const pendingCleared = !shell.dataset.pluginsPending;

        // Plugin reload (new sha16/entryUrl) tears down warm alpha.detail and loads v2.
        manifest = {
          ...manifest,
          enabled: manifest.enabled.map((e) => e.name === 'alpha'
            ? { ...e, sha16: sha('9'), entryUrl: '/plugin-assets/alpha/' + sha('9') + '/ui/dist/index.js' }
            : e),
        };
        await h.refreshPluginManifest();
        const alphaUnmountsAfterReload = window.__s4dUnmounts['alpha.detail'] ?? 0;
        h.openDetail('a-2');
        h.closeDetail();

        // Plugin disable tears down warm v2 alpha.detail.
        manifest = {
          ...manifest,
          enabled: manifest.enabled.filter((e) => e.name !== 'alpha'),
          disabled: ['offplug', 'alpha'],
        };
        await h.refreshPluginManifest();
        const alphaUnmountsAfterDisable = window.__s4dUnmounts['alpha.detail'] ?? 0;
        h.destroy();

        // Headless stage (loadPlugins: false) stays intact.
        root.replaceChildren();
        const hh = wb.mountWorkbench(root, {
          url: wb.createMemoryUrlDriver(''),
          backend: window.__s4dMakeBackend().backend,
          loadPlugins: false,
        });
        let hPrim = 0, hDet = 0;
        hh.registerWidget('solo.feed', () => { hPrim += 1; });
        hh.registerWidget('solo.thread', () => { hDet += 1; });
        const headlessOk = hh.pluginsSettled.peek() && hPrim === 1 && hh.openThread('t-1') && hDet === 1 && hh.closeThread();
        hh.destroy();

        return {
          logBeforeIdle, settledBeforeIdle, navVisibleBeforeIdle, settingsBeforeIdle,
          hadAlphaBtn: Boolean(alphaBtn), pingRes, logAfterPromote, settledAfterPromote,
          alphaUnmountsWhileWarm, logAfterIdle, settledAfterIdle, pendingCleared,
          alphaUnmountsAfterReload, alphaUnmountsAfterDisable, headlessOk,
          mounts: { ...window.__s4dMounts },
        };
      `);
      assert.deepEqual(boot['logBeforeIdle'], ['import:beta:v1', 'register:beta:v1'], JSON.stringify(boot));
      assert.equal(boot['settledBeforeIdle'], false);
      assert.equal(boot['navVisibleBeforeIdle'], 'visible');
      assert.equal(boot['settingsBeforeIdle'], 0, 'async-manifest non-settings boot must issue 0 eager settings GETs');
      assert.equal(boot['hadAlphaBtn'], true);
      assert.equal((boot['pingRes'] as { ok?: boolean; value?: string }).ok, true, JSON.stringify(boot['pingRes']));
      assert.equal((boot['pingRes'] as { value?: string }).value, 'pong:eps:v1');
      const logPromo = boot['logAfterPromote'] as string[];
      assert.equal(logPromo.filter((x) => x === 'import:alpha:v1').length, 1);
      assert.equal(logPromo.filter((x) => x === 'register:alpha:v1').length, 1);
      assert.equal(logPromo.includes('import:delta:v1'), false, 'unvisited route-owned delta stays unimported');
      assert.equal(logPromo.includes('import:gamma:v1'), false, 'page-less ambient gamma stays deferred until P2 idle');
      assert.equal(boot['settledAfterPromote'], false);
      assert.equal(boot['alphaUnmountsWhileWarm'], 0);
      assert.equal(boot['settledAfterIdle'], true);
      assert.equal(boot['pendingCleared'], true);
      assert.equal((boot['logAfterIdle'] as string[]).filter((x) => x === 'import:gamma:v1').length, 1, 'page-less ambient gamma loads at P2 idle');
      assert.equal((boot['logAfterIdle'] as string[]).includes('import:delta:v1'), false, 'M0.2: inactive route-owned delta is NOT imported even after P2 idle');
      assert.equal(harness.pluginHits.some((h) => h.startsWith('ringtwo:') || h.startsWith('offplug:')), false, `G1/disabled leak: ${JSON.stringify(harness.pluginHits)}`);
      assert.equal(harness.pluginHits.filter((h) => h === `alpha:${'a'.repeat(16)}`).length, 1, 'single-flight HTTP GET');
      assert.equal(boot['alphaUnmountsAfterReload'], 1, 'plugin reload must unmount warm detailWidget');
      assert.equal(boot['alphaUnmountsAfterDisable'], 2, 'plugin disable must unmount warm detailWidget');
      assert.equal(boot['headlessOk'], true);
      console.log('[S4D_HARNESS_RECEIPT]', JSON.stringify({
        mountCount: 1,
        harnessReopenMs: Number(Number(ka['reopenMs']).toFixed(3)),
        pluginHits: harness.pluginHits,
        settings: hs,
      }));
    } finally {
      await chr.stop();
      await harness.stop();
    }
  });

  it('4. live imp ui CDP: active-page-only boot, 0 pre-paint /api/settings GETs, <= 16ms warm detail reopen, scroll/draft preservation, and CLS <= 0.01 + 0px overflow across 375/443/1024/1440', { skip: LIVE_CDP_SKIP }, async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    const baseUrl = `http://127.0.0.1:${port}`;
    const srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-s4d-srv-'));
    let srv: ChildProcess | null = null;
    let chr: Awaited<ReturnType<typeof launchChrome>> | null = null;
    let browserCdp: Cdp | null = null;
    try {
      for (const d of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, d), { recursive: true });
      const cfg = join(srvTmp, 'xdg', 'config.toml');
      writeFileSync(cfg, '[ui]\ndeveloper_mode = true\nuser_name = "tester"\n', { mode: 0o600 });
      const env: NodeJS.ProcessEnv = { ...process.env };
      for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
      Object.assign(env, {
        HOME: join(srvTmp, 'home'),
        XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
        XDG_STATE_HOME: join(srvTmp, 'state'),
        XDG_DATA_HOME: join(srvTmp, 'data'),
        IMP_REPO_ROOT: REPO_ROOT,
        IMP_UI_ASSETS_ROOT: REPO_ROOT,
        IMP_STORE_NO_DAEMON: '1',
      });
      let srvLog = '';
      srv = spawn(
        IMP_BIN,
        ['serve', 'ui', '--config', cfg, '--state', join(srvTmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
        { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
      );
      srv.stdout?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
      srv.stderr?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
      let ready = false;
      for (let i = 0; i < 120 && !ready; i++) {
        if (srv.exitCode !== null) throw new Error(`imp ui exited ${srv.exitCode}: ${srvLog}`);
        try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* wait */ }
        if (!ready) await new Promise((r) => setTimeout(r, 100));
      }
      assert.equal(ready, true, `imp ui did not become ready: ${srvLog}`);

      const taskIds: string[] = [];
      for (let i = 1; i <= 24; i++) {
        const r = await fetch(`${baseUrl}/api/tasks`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({
            title: `S4d benchmark task ${i}`,
            description: Array.from({ length: 28 }, (_, j) => `Paragraph ${j + 1} for task ${i} detail scroll verification with enough body text to scroll comfortably.`).join('\n\n'),
            status: 'in_progress',
            priority: 2,
          }),
        });
        assert.equal(r.ok, true, `POST /api/tasks failed: ${r.status}`);
        const j = (await r.json()) as { id?: string; task?: { id?: string } };
        taskIds.push(String(j.task?.id ?? j.id ?? ''));
      }
      const targetTaskId = taskIds[0]!;
      assert.ok(targetTaskId);

      chr = await launchChrome();
      const { cdp } = chr;
      const errors: string[] = [];
      const settingsGetEvents: Array<{ url: string; ts: number }> = [];
      // Observe `/api/settings` GETs on the browser target so SharedWorker-coalesced traffic
      // (`sse_worker.js`) is counted with zero double-counting against page Network events.
      const ver = (await (await fetch(`http://127.0.0.1:${chr.debugPort}/json/version`)).json()) as {
        webSocketDebuggerUrl?: string;
      };
      assert.ok(ver.webSocketDebuggerUrl, 'Chrome browser-target WS URL missing');
      browserCdp = await openCdp(ver.webSocketDebuggerUrl);
      await browserCdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/settings*' }] });
      browserCdp.on('Fetch.requestPaused', (p) => {
        const requestId = String(p['requestId']);
        const req = p['request'] as { url?: string; method?: string } | undefined;
        if (req?.url && (req.method ?? 'GET').toUpperCase() === 'GET') {
          settingsGetEvents.push({ url: req.url, ts: Date.now() });
        }
        void browserCdp?.send('Fetch.continueRequest', { requestId }).catch(() => {});
      });
      cdp.on('Runtime.exceptionThrown', (p) => errors.push(`exc:${JSON.stringify(p['exceptionDetails'])}`));
      await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `(() => {
          window.__s4dCls = 0;
          window.__s4dClsSources = [];
          window.__s4dStartedSettings = 0;
          window.__s4dFirstPaintSnap = null;
          const origFetch = window.fetch.bind(window);
          window.fetch = (input, init) => {
            const u = typeof input === 'string' ? input : (input?.url ?? '');
            if (u.includes('/api/settings')) window.__s4dStartedSettings += 1;
            return origFetch(input, init);
          };
          try {
            new PerformanceObserver((list) => {
              for (const e of list.getEntries()) {
                if (!e.hadRecentInput) {
                  window.__s4dCls += e.value || 0;
                  window.__s4dClsSources.push({
                    v: e.value,
                    s: (e.sources || []).map((x) => x.node ? (x.node.tagName + '.' + (x.node.className || '')) : 'null'),
                  });
                }
              }
            }).observe({ type: 'layout-shift', buffered: true });
          } catch {}
          const capture = () => {
            const shell = document.querySelector('[data-widget="workbench.shell"]');
            if (shell && shell.dataset.activePluginReady === 'true' && !window.__s4dFirstPaintSnap) {
              const res = performance.getEntriesByType('resource').map((r) => r.name);
              window.__s4dFirstPaintSnap = {
                capturedAtMs: Date.now(),
                settingsGets: Math.max(window.__s4dStartedSettings, res.filter((u) => u.includes('/api/settings')).length),
                pluginEntries: res.filter((u) => /\\/plugin-assets\\/[^/]+\\/[^/]+\\/ui\\/dist\\/index\\.js$/.test(u)),
                pluginsSettled: Boolean(window.__impWorkbench?.pluginsSettled.peek()),
              };
              return;
            }
            requestAnimationFrame(capture);
          };
          requestAnimationFrame(capture);
        })();`,
      });

      const setVp = async (width: number, height: number, mobile: boolean): Promise<void> => {
        await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
      };
      const waitFor = async (expr: string, label: string): Promise<void> => {
        const deadline = Date.now() + 15_000;
        while (Date.now() < deadline) {
          try {
            if (await evalAsync<boolean>(cdp, `return Boolean(${expr});`)) return;
          } catch { /* retry */ }
          await new Promise((r) => setTimeout(r, 30));
        }
        throw new Error(`timeout: ${label}`);
      };

      // Boot `/?view=tasks&tab=pipeline` @ 1440x900: active-page-only pre-paint + 0 pre-paint `/api/settings` + 1 post-idle GET.
      await setVp(1440, 900, false);
      settingsGetEvents.length = 0;
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=tasks&tab=pipeline` });
      await waitFor(`window.__s4dFirstPaintSnap && document.querySelector('#pane-tasks .tp-item-row[data-task-id]')`, 'tasks first paint');
      const fpSnap = await evalAsync<{ capturedAtMs: number; settingsGets: number; pluginEntries: string[]; pluginsSettled: boolean }>(
        cdp,
        'return window.__s4dFirstPaintSnap;',
      );
      const prePaintBrowserSettingsGets = settingsGetEvents.filter((e) => e.ts <= fpSnap.capturedAtMs);
      assert.equal(
        Math.max(fpSnap.settingsGets, prePaintBrowserSettingsGets.length),
        0,
        `expected 0 pre-paint /api/settings GETs, got fpSnap=${JSON.stringify(fpSnap)} browserGets=${JSON.stringify(prePaintBrowserSettingsGets)}`,
      );
      const siblingEntries = fpSnap.pluginEntries.filter((u) => !u.includes('/plugin-assets/tasks/') && !u.includes('/plugin-assets/workbench/'));
      assert.deepEqual(siblingEntries, [], `expected 0 sibling plugin entry imports before tasks paint: ${JSON.stringify(fpSnap)}`);

      await waitFor('window.__impWorkbench.pluginsSettled.peek() && window.__impWorkbench.settingsSnapshot.peek()', 'P2 idle settle');
      const bootCls = await evalAsync<{ cls: number; sources: unknown[] }>(cdp, 'return { cls: window.__s4dCls, sources: window.__s4dClsSources };');
      const settingsGetsAfterIdle = settingsGetEvents.length;
      assert.equal(
        settingsGetsAfterIdle,
        1,
        `expected 1 deferred /api/settings GET, got ${settingsGetsAfterIdle}: ${JSON.stringify(settingsGetEvents)}`,
      );
      assert.ok(bootCls.cls <= 0.01, `expected boot CLS <= 0.01, got ${JSON.stringify(bootCls)}`);

      // Keep-alive split detail open -> close -> reopen <= 16ms, same DOM node, inert/hidden a11y, scroll + draft preserved.
      const reopenReceipt = await evalAsync<{
        sameInstance: boolean;
        closedHidden: boolean;
        closedInert: boolean;
        closedInactive: string | null;
        closedDetailHidden: string | null;
        closedWidth: number;
        reopenMs: number;
        detailScrollBefore: number;
        detailScrollAfter: number;
        agentSpecPreserved: boolean;
        listScrollBefore: number;
        listScrollAfter: number;
        draftPreserved: boolean;
        tabTrappedInClosed: boolean;
      }>(cdp, `
        const wb = window.__impWorkbench;
        const tid = ${JSON.stringify(targetTaskId)};
        wb.openDetail(tid);
        for (let i = 0; i < 120 && !document.querySelector('#pane-tasks-detail .imp-tasks-detail-title'); i++) {
          await new Promise((r) => setTimeout(r, 25));
        }
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const detPane = document.querySelector('#pane-tasks-detail');
        const detSlot = document.querySelector('[data-widget-slot="tasks.detail"]');
        const firstChild = detSlot.firstElementChild;
        const detScroller = detPane.querySelector('[data-part="scroll"]') || firstChild;
        const agentSpec = detPane.querySelector('details[data-part="agent-spec"]');
        if (agentSpec && !agentSpec.open) {
          agentSpec.open = true;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        }
        detScroller.scrollTop = 120;
        const detailScrollBefore = detScroller.scrollTop;

        wb.closeDetail();
        const exitInert = detPane.inert;
        const exitAnims = detPane.getAnimations();
        if (exitAnims.length) {
          await Promise.allSettled(exitAnims.map((a) => a.finished));
          await new Promise((r) => setTimeout(r, 0));
        }
        const closedHidden = detPane.hidden;
        const closedInert = exitInert && detPane.inert;
        const closedInactive = detPane.getAttribute('data-pane-inactive');
        const closedDetailHidden = detPane.getAttribute('data-detail-hidden');
        const closedWidth = detPane.getBoundingClientRect().width;
        const focusInside = detPane.querySelector('button, [tabindex="0"]');
        focusInside?.focus?.();
        const tabTrappedInClosed = detPane.contains(document.activeElement);

        const t0 = performance.now();
        wb.openDetail(tid);
        const sameInstance = detSlot.firstElementChild === firstChild && !detPane.hidden && !detPane.inert;
        const reopenMs = performance.now() - t0;
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const detailScrollAfter = detScroller.scrollTop;
        const agentSpecPreserved = Boolean(detPane.querySelector('details[data-part="agent-spec"]')?.open);

        // Draft + primary list scroll across view switch round-trip.
        wb.closeDetail();
        await new Promise((r) => requestAnimationFrame(r));
        const listScroller = document.querySelector('#pane-tasks [data-part="scroll"]');
        listScroller.scrollTop = 96;
        const listScrollBefore = listScroller.scrollTop;
        wb.navigateView('chat');
        wb.drafts.set('channel:main', { text: 'keep-alive draft text', attachments: [], selectionStart: 21, selectionEnd: 21, updatedMs: Date.now() });
        await new Promise((r) => requestAnimationFrame(r));
        wb.navigateView('tasks');
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const listScrollAfter = listScroller.scrollTop;
        wb.navigateView('chat');
        await new Promise((r) => requestAnimationFrame(r));
        const draftVal = wb.drafts.get('channel:main');
        const draftPreserved = (typeof draftVal === 'string' ? draftVal : draftVal?.text) === 'keep-alive draft text';
        return {
          sameInstance, closedHidden, closedInert, closedInactive, closedDetailHidden, closedWidth,
          reopenMs: Number(reopenMs.toFixed(3)), detailScrollBefore, detailScrollAfter, agentSpecPreserved,
          listScrollBefore, listScrollAfter, draftPreserved, tabTrappedInClosed,
        };
      `);
      assert.equal(reopenReceipt.sameInstance, true, JSON.stringify(reopenReceipt));
      assert.equal(reopenReceipt.closedHidden, true);
      assert.equal(reopenReceipt.closedInert, true);
      assert.equal(reopenReceipt.closedInactive, 'true');
      assert.equal(reopenReceipt.closedDetailHidden, 'true');
      assert.equal(reopenReceipt.closedWidth, 0);
      assert.equal(reopenReceipt.tabTrappedInClosed, false);
      assert.ok(reopenReceipt.reopenMs <= 16, `expected <= 16ms desktop reopen, got ${reopenReceipt.reopenMs}ms`);
      assert.ok(reopenReceipt.detailScrollBefore > 0, `expected scrollable detail, got ${JSON.stringify(reopenReceipt)}`);
      assert.equal(reopenReceipt.detailScrollAfter, reopenReceipt.detailScrollBefore, JSON.stringify(reopenReceipt));
      assert.equal(reopenReceipt.agentSpecPreserved, true, JSON.stringify(reopenReceipt));
      assert.ok(reopenReceipt.listScrollBefore > 0, `expected scrollable list, got ${JSON.stringify(reopenReceipt)}`);
      assert.equal(reopenReceipt.listScrollAfter, reopenReceipt.listScrollBefore, JSON.stringify(reopenReceipt));
      assert.equal(reopenReceipt.draftPreserved, true, JSON.stringify(reopenReceipt));

      // Verify CLS <= 0.01 (user-initiated open/Escape-close + post-settle) and 0px horizontal overflow across 4 viewports.
      const vpReceipts: Array<{ vp: string; overflowClosed: number; overflowOpen: number; cls: number; sources: unknown[] }> = [];
      for (const [w, h, mob] of [[375, 812, true], [443, 862, true], [1024, 768, false], [1440, 900, false]] as const) {
        await setVp(w, h, mob);
        const pt = await evalAsync<{ x: number; y: number; overflowClosed: number }>(cdp, `
          const wb = window.__impWorkbench;
          wb.navigateView('tasks', { tab: 'pipeline' });
          wb.closeDetail();
          const dp = document.querySelector('#pane-tasks-detail');
          if (dp?.getAnimations().length) {
            await Promise.allSettled(dp.getAnimations().map((a) => a.finished));
            await new Promise((r) => setTimeout(r, 0));
          }
          const sc = document.querySelector('#pane-tasks [data-part="scroll"]');
          if (sc) sc.scrollTop = 0;
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          window.__s4dCls = 0;
          window.__s4dClsSources = [];
          const ov = Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
          const card = document.querySelector('#pane-tasks .tp-item-row[data-task-id]');
          const r = card.getBoundingClientRect();
          return { x: Math.round(r.left + Math.min(40, r.width / 2)), y: Math.round(r.top + Math.min(20, r.height / 2)), overflowClosed: ov };
        `);
        await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
        const overflowOpen = await evalAsync<number>(cdp, `
          if (document.querySelector('#pane-tasks-detail').hidden) window.__impWorkbench.openDetail(${JSON.stringify(targetTaskId)});
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return Math.max(0, document.documentElement.scrollWidth - window.innerWidth);
        `);
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape' });
        const m = await evalAsync<{ cls: number; sources: unknown[]; closed: boolean }>(cdp, `
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return { cls: Number(window.__s4dCls || 0), sources: window.__s4dClsSources, closed: document.querySelector('#pane-tasks-detail').hidden };
        `);
        vpReceipts.push({ vp: `${w}x${h}`, overflowClosed: pt.overflowClosed, overflowOpen, cls: m.cls, sources: m.sources });
        assert.equal(pt.overflowClosed, 0, `${w}x${h} closed overflow: ${pt.overflowClosed}`);
        assert.equal(overflowOpen, 0, `${w}x${h} open overflow: ${overflowOpen}`);
        assert.ok(m.cls <= 0.01, `${w}x${h} CLS ${m.cls} > 0.01: ${JSON.stringify(m.sources)}`);
      }

      // Direct `/?view=settings` boot: `/api/boot?view=settings` seeds `active_seed.settings`
      // (`?view=values`) so only the lazy `?view=schema` GET fires (1 total, 0 duplicates).
      settingsGetEvents.length = 0;
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=settings` });
      await waitFor(`window.__impWorkbench?.settingsSnapshot.peek() && document.querySelector('[data-disc-key="cat:appearance"]')`, 'settings boot');
      const settingsBootUrls = settingsGetEvents.map((e) => {
        const u = new URL(e.url);
        return `${u.pathname}${u.search}`;
      });
      const settingsBootGets = settingsBootUrls.length;
      assert.equal(
        settingsBootGets,
        1,
        `expected 1 /api/settings GET on /?view=settings (schema only; values boot-seeded), got ${settingsBootGets}: ${JSON.stringify(settingsBootUrls)}`,
      );
      assert.equal(
        settingsBootUrls[0],
        '/api/settings?view=schema',
        `expected /api/settings?view=schema on /?view=settings boot, got ${JSON.stringify(settingsBootUrls)}`,
      );
      console.log('[S4D_RECEIPT]', JSON.stringify({
        tasksBootFirstPaint: fpSnap,
        bootCls: bootCls.cls,
        settingsGetsAfterIdle,
        settingsBootGets,
        settingsBootUrls,
        reopenReceipt,
        vpReceipts: vpReceipts.map(({ vp, overflowClosed, overflowOpen, cls }) => ({ vp, overflowClosed, overflowOpen, cls })),
      }));
      assert.deepEqual(errors, []);
    } finally {
      try { browserCdp?.close(); } catch { /* ignore */ }
      await chr?.stop();
      await stopProc(srv);
      try { rmSync(srvTmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); } catch { /* ignore */ }
    }
  });

  it('5. M0.2 live imp ui CDP: cold chat skips inactive Ring 1 JS/CSS, pushes chrome_summary rail badges live, holds 0 idle 15s GETs & 0 unsubscribed trace_delta, deep-links non-chat routes, and gates agent trace_scopes', { skip: LIVE_CDP_SKIP }, async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    const baseUrl = `http://127.0.0.1:${port}`;
    const srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-m02-srv-'));
    let srv: ChildProcess | null = null;
    let chr: Awaited<ReturnType<typeof launchChrome>> | null = null;
    try {
      for (const d of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, d), { recursive: true });
      const cfg = join(srvTmp, 'xdg', 'config.toml');
      const storePath = join(srvTmp, 'data', 'store.db');
      writeFileSync(
        cfg,
        `[ui]\ndeveloper_mode = true\nuser_name = "tester"\n\n[plugins]\ndirs = [${JSON.stringify(join(REPO_ROOT, 'packages'))}]\n`,
        { mode: 0o600 },
      );
      const env: NodeJS.ProcessEnv = { ...process.env };
      for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
      Object.assign(env, {
        HOME: join(srvTmp, 'home'),
        XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
        XDG_STATE_HOME: join(srvTmp, 'state'),
        XDG_DATA_HOME: join(srvTmp, 'data'),
        IMP_REPO_ROOT: REPO_ROOT,
        IMP_UI_ASSETS_ROOT: REPO_ROOT,
        IMP_STORE_NO_DAEMON: '1',
      });
      let srvLog = '';
      srv = spawn(
        IMP_BIN,
        ['serve', 'ui', '--config', cfg, '--state', storePath, '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
        { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
      );
      srv.stdout?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
      srv.stderr?.on('data', (c: Buffer) => { srvLog += c.toString('utf8'); });
      let ready = false;
      for (let i = 0; i < 120 && !ready; i++) {
        if (srv.exitCode !== null) throw new Error(`imp ui exited ${srv.exitCode}: ${srvLog}`);
        try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* wait */ }
        if (!ready) await new Promise((r) => setTimeout(r, 100));
      }
      assert.equal(ready, true, `imp ui did not become ready: ${srvLog}`);

      const postCommit = async (ops: readonly unknown[]): Promise<void> => {
        const opId = `m02-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`;
        const r = await fetch(`${baseUrl}/api/commit`, {
          method: 'POST',
          headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ client_op_id: opId, preconditions: [], ops }),
        });
        assert.equal(r.ok, true, `POST /api/commit failed (${r.status}): ${await r.text()}`);
      };

      // Seed data for every Ring 1 rail badge: tasks (active + blocked/flywheel needs_you),
      // diff_attention, quota_top (in sibling `telemetry.db`), agents_counts (1 working, 1 idle),
      // and 1 open tool_access_request approval.
      const nowMs = Date.now();
      const { DatabaseSync } = await import('node:sqlite');
      const telDb = new DatabaseSync(join(srvTmp, 'data', 'telemetry.db'), { timeout: 5_000 });
      try {
        telDb.exec(`
          CREATE TABLE IF NOT EXISTS quota_profiles (
            bucket_key TEXT PRIMARY KEY,
            provider TEXT,
            surface TEXT,
            bucket_id TEXT,
            rollup_group TEXT,
            display_name TEXT NOT NULL,
            pool_kind TEXT NOT NULL,
            sharing_scope TEXT NOT NULL,
            stale_after_ms INTEGER NOT NULL,
            updated_ms INTEGER NOT NULL,
            errors_429_tracked INTEGER NOT NULL,
            circuit_open_until_ms INTEGER,
            constraints TEXT NOT NULL,
            health_signals TEXT,
            meta TEXT,
            version INTEGER NOT NULL DEFAULT 1,
            updated_at INTEGER NOT NULL DEFAULT 0
          );
        `);
        telDb.prepare(`
          INSERT INTO quota_profiles (
            bucket_key, provider, display_name, pool_kind, sharing_scope,
            stale_after_ms, updated_ms, errors_429_tracked, constraints, version, updated_at
          ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)
        `).run(
          'm02-prof', 'openai', 'Primary 5h', 'account', 'shared_user',
          3_600_000, nowMs, 0,
          JSON.stringify([
            {
              kind: 'rolling_budget',
              id: '5h',
              window_ms: 18_000_000,
              unit: 'percent',
              remaining_fraction: 0.18,
              reset_at_ms: nowMs + 9_000_000,
            },
          ]),
          nowMs,
        );
      } finally {
        telDb.close();
      }
      await postCommit([
        {
          PutNode: {
            id: 'task:m02-active',
            tags: ['task', 'status:in_progress', 'priority:1', 'owner:agent:worker1'],
            owner: 'human:owner',
            body: { title: 'Active task', status: 'in_progress', priority: 1, owner: 'agent:worker1' },
          },
        },
        {
          PutNode: {
            id: 'task:m02-blocked',
            tags: ['task', 'status:blocked', 'priority:0', 'flywheel'],
            owner: 'human:owner',
            body: { title: 'Blocked flywheel task', status: 'blocked', priority: 0, blocked_reason: 'needs ruling' },
          },
        },
        {
          PutNode: {
            id: 'agent:worker1',
            tags: ['actor', 'agent'],
            owner: 'human:owner',
            body: {
              name: 'worker1',
              role: 'worker',
              last_heartbeat_at: nowMs,
              working_on: 'task:m02-active',
            },
          },
        },
        {
          PutNode: {
            id: 'agent:worker2',
            tags: ['actor', 'agent'],
            owner: 'human:owner',
            body: { name: 'worker2', role: 'worker', last_heartbeat_at: nowMs },
          },
        },
        {
          PutNode: {
            id: 'inbox:m02-appr-1',
            tags: ['inbox', 'status:pending', 'kind:tool_access_request'],
            owner: 'human:owner',
            body: {
              kind: 'tool_access_request',
              inbox_kind: 'tool_access_request',
              status: 'pending',
              attention_reason: 'decision',
              title: 'Allow example.com',
              agent_id: 'agent:worker1',
              tool: 'http_get',
              target: 'https://example.com',
            },
          },
        },
      ]);

      // Seed a `diff_review` node directly (schema requires full diff plugin sync pipeline)
      // so `chrome_summary.diff_attention` tracks both initial (1) and live push (2) updates.
      const diffReviewNodeId = (num: number): string => `diff:github:acme/repo#${num}`;
      const diffReviewEventOp = (num: number): Record<string, unknown> => {
        const id = diffReviewNodeId(num);
        return {
          EmitEvent: {
            kind: 'node.put',
            target: id,
            payload: { id, tags: ['diff_review'] },
          },
        };
      };
      const ingestDiffAttention = (num: number): void => {
        const ref = `github:acme/repo#${num}`;
        const id = diffReviewNodeId(num);
        const ts = Date.now();
        const db = new DatabaseSync(storePath, { timeout: 5_000 });
        try {
          db.prepare(
            `INSERT OR REPLACE INTO nodes (id, tags, owner, body, version, updated_at, deleted)
             VALUES (?, ?, 'human:owner', ?, 1, ?, 0)`,
          ).run(
            id,
            JSON.stringify(['diff_review']),
            JSON.stringify({
              schema_version: 1,
              change_ref: ref,
              change_key: ref,
              review: {
                state: 'open',
                participants: [
                  { id: 'human:owner', display_name: 'Owner', kind: 'human', role: 'reviewer', in_attention: true },
                ],
              },
            }),
            ts,
          );
          db.prepare(
            `INSERT OR REPLACE INTO node_tag_index (tag, node_id, source, created_at) VALUES ('diff_review', ?, '', ?)`,
          ).run(id, ts);
        } finally {
          db.close();
        }
      };
      ingestDiffAttention(1);
      await postCommit([diffReviewEventOp(1)]);

      // Write helper for real live `<store_dir>/traces.db` rows tailed by `spawn_trace_tailer`.
      const tracesDbPath = join(srvTmp, 'data', 'traces.db');
      {
        const tdb = new DatabaseSync(tracesDbPath, { timeout: 5_000 });
        try {
          tdb.exec(`
            PRAGMA journal_mode = WAL;
            CREATE TABLE IF NOT EXISTS agent_traces (
              seq INTEGER PRIMARY KEY AUTOINCREMENT,
              agent_id TEXT NOT NULL,
              turn INTEGER NOT NULL,
              step INTEGER NOT NULL,
              kind TEXT NOT NULL,
              payload TEXT NOT NULL,
              created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_agent_traces_agent_seq ON agent_traces(agent_id, seq);
          `);
        } finally {
          tdb.close();
        }
      }
      let traceSeq = 0;
      const appendTrace = (agent: string, kind: string): void => {
        const step = ++traceSeq;
        const tdb = new DatabaseSync(tracesDbPath, { timeout: 5_000 });
        try {
          tdb
            .prepare(
              `INSERT INTO agent_traces (agent_id, turn, step, kind, payload, created_at)
               VALUES (?, 1, ?, ?, ?, ?)`,
            )
            .run(`agent:${agent}`, step, kind, JSON.stringify({ summary: `${agent}:${kind}:${step}` }), Date.now());
        } finally {
          tdb.close();
        }
      };

      chr = await launchChrome();
      const { cdp } = chr;
      const errors: string[] = [];
      const netReqs: Array<{ method: string; url: string; ts: number }> = [];
      const sseFrames: Array<{ eventName: string; ts: number; data: string }> = [];
      await cdp.send('Page.enable');
      await cdp.send('Runtime.enable');
      await cdp.send('Network.enable');
      cdp.on('Runtime.exceptionThrown', (p) => {
        errors.push(String((p['exceptionDetails'] as { text?: string } | undefined)?.text ?? 'exception'));
      });
      cdp.on('Network.requestWillBeSent', (p) => {
        const req = p['request'] as { url?: string; method?: string } | undefined;
        if (req?.url) netReqs.push({ method: req.method ?? 'GET', url: req.url, ts: Date.now() });
      });
      cdp.on('Network.eventSourceMessageReceived', (p) => {
        sseFrames.push({
          eventName: String(p['eventName'] ?? ''),
          ts: Date.now(),
          data: String(p['data'] ?? ''),
        });
      });
      // Disable SharedWorker on this single-tab audit so Chrome Network domain captures every
      // `/api/events` URL & `eventSourceMessageReceived` frame directly (multi-tab SharedWorker
      // `trace_subscribe` union + crash-reap is verified in `clients/web/tests/multitab_budget_cdp.test.ts`).
      await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: 'try { delete window.SharedWorker; } catch {}',
      });
      await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });

      const waitFor = async (expr: string, label: string, timeoutMs = 15_000): Promise<void> => {
        const deadline = Date.now() + timeoutMs;
        while (Date.now() < deadline) {
          try {
            if (await evalAsync<boolean>(cdp, `return Boolean(${expr});`)) return;
          } catch { /* retry */ }
          await new Promise((r) => setTimeout(r, 30));
        }
        throw new Error(`timeout: ${label}`);
      };

      const INACTIVE_RING1 = ['flywheel', 'models', 'tasks', 'diff', 'views', 'agents'] as const;
      const inactivePluginAssets = (urls: readonly string[]): string[] =>
        urls.filter((u) => INACTIVE_RING1.some((n) => u.includes(`/plugin-assets/${n}/`)));

      // 1. Cold boot on `/?view=chat` -> 0 inactive Ring 1 JS/CSS, 0 badge GETs, 1 deduped /api/inbox,
      //    all rail badges rendered from `chrome_summary`, and `/api/events` has no `traces=1`.
      const coldNavStartMs = Date.now();
      await cdp.send('Page.navigate', { url: `${baseUrl}/?view=chat` });
      await waitFor(
        `window.__impWorkbench?.pluginsSettled.peek() && window.__impWorkbench?.chromeSummary.peek()`,
        'cold chat boot + P2 idle + chrome_summary',
      );
      await new Promise((r) => setTimeout(r, 400));

      const coldUrls = netReqs.map((r) => r.url);
      assert.deepEqual(
        inactivePluginAssets(coldUrls),
        [],
        `expected 0 inactive Ring 1 plugin JS/CSS on cold chat boot: ${JSON.stringify(inactivePluginAssets(coldUrls))}`,
      );
      const coldStyles = await evalAsync<string[]>(
        cdp,
        `return [...document.querySelectorAll('link[rel="stylesheet"]')].map((l) => l.getAttribute('href') || '');`,
      );
      assert.deepEqual(
        inactivePluginAssets(coldStyles),
        [],
        `expected 0 inactive Ring 1 stylesheets attached on cold chat boot: ${JSON.stringify(coldStyles)}`,
      );
      for (const banned of [
        '/api/flywheel/dashboard',
        '/api/flywheel/triage',
        '/api/models/catalog',
        '/api/quota/summary',
        '/api/tasks/summary',
        '/api/diff/list',
        '/api/agents/summary',
      ]) {
        assert.equal(coldUrls.filter((u) => u.includes(banned)).length, 0, `0 cold ${banned}`);
      }
      assert.ok(
        coldUrls.filter((u) => u.includes('/api/waiting')).length <= 1,
        `expected <= 1 active-chat /api/waiting GET (0 idle refetches), got ${coldUrls.filter((u) => u.includes('/api/waiting')).length}`,
      );
      const coldInboxGets = coldUrls.filter((u) => u.includes('/api/inbox')).length;
      assert.equal(coldInboxGets, 1, `expected deduplicated 1x /api/inbox GET when open_approvals=1, got ${coldInboxGets}`);
      const coldEventsUrls = coldUrls.filter((u) => u.includes('/api/events'));
      assert.equal(coldEventsUrls.length, 1, `expected 1 /api/events stream on cold chat boot: ${JSON.stringify(coldEventsUrls)}`);
      const coldEventsQs = new URL(coldEventsUrls[0]!).searchParams;
      assert.equal(coldEventsQs.get('traces'), null, `expected traces omitted on cold chat: ${coldEventsUrls[0]}`);
      assert.equal(coldEventsQs.get('chrome_summary'), '1');

      const readBadges = async (): Promise<Record<string, {
        pri: string;
        sec: string;
        aria: string;
        gauge: string;
        gaugePct: string;
        gaugeTone: string;
        iconHidden: boolean;
        pip: string;
      }>> =>
        evalAsync(cdp, `
          const out = {};
          for (const id of ['tasks', 'flywheel', 'quota', 'agents', 'diff']) {
            const btn = document.querySelector('[data-slot-id="' + id + '"], [data-chrome-id="' + id + '"]');
            const p = btn?.querySelector('imp-badge[data-part="count"]');
            const s = btn?.querySelector('imp-badge[data-part="secondary-count"]');
            const g = btn?.querySelector('[data-imp-dial]');
            const d = g?.querySelector('[data-part="dial"]');
            const ic = btn?.querySelector('.imp-wb-icon-wrap > imp-icon');
            const pip = btn?.querySelector('.imp-wb-slot-pip');
            out[id] = {
              pri: p && !p.hidden ? (p.textContent || '').trim() : '',
              sec: s && !s.hidden ? (s.textContent || '').trim() : '',
              aria: btn?.getAttribute('aria-label') || '',
              gauge: g && !g.hidden ? (d?.getAttribute('data-fill-pct') || '') : '',
              gaugePct: g && !g.hidden ? (g.querySelector('[data-part="dial-pct"]')?.textContent || '').trim() : '',
              gaugeTone: g && !g.hidden ? (g.getAttribute('data-tone') || '') : '',
              iconHidden: Boolean(ic?.hidden),
              pip: pip && !pip.hidden ? (pip.getAttribute('data-glyph') || '') : '',
            };
          }
          return out;
        `);
      const coldBadges = await readBadges();
      assert.equal(coldBadges['tasks']?.pri, '1', `cold tasks badge: ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['tasks']?.sec, '', `cold tasks must omit secondary red/warn badge (S6): ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['flywheel']?.pri ?? '', '', `retired flywheel_needs_you badge must stay absent: ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['quota']?.pri, '', `cold quota_top must not render a count badge: ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['quota']?.gaugePct, '82%', `cold quota_top gauge readout: ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['quota']?.gauge, '82', `cold quota_top gauge fill pct: ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['quota']?.gaugeTone, 'warn', `cold quota_top gauge tone: ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['quota']?.iconHidden, true, `cold quota_top hides static icon: ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['quota']?.pip, 'triangle', `cold quota_top warn CVD pip: ${JSON.stringify(coldBadges)}`);
      assert.equal(coldBadges['agents']?.pri, '2', `cold agents_counts online badge: ${JSON.stringify(coldBadges)}`);
      assert.match(coldBadges['agents']?.aria ?? '', /1 working, 1 idle \(2 online\)/, `cold agents aria: ${JSON.stringify(coldBadges)}`);
      const lastChromeSummary = (): Record<string, unknown> | null => {
        for (let i = sseFrames.length - 1; i >= 0; i--) {
          if (sseFrames[i]!.eventName === 'chrome_summary') {
            try { return JSON.parse(sseFrames[i]!.data) as Record<string, unknown>; } catch { return null; }
          }
        }
        return null;
      };
      assert.equal(
        lastChromeSummary()?.['diff_attention'],
        1,
        `cold chrome_summary.diff_attention: ${JSON.stringify(lastChromeSummary())}`,
      );

      // 2. Edge Case 4: live SSE `chrome_summary` push updates unloaded `diff_attention` (`1 -> 2`)
      //    and `tasks.blocked_count` (`1 -> 2`) while keeping Tasks's secondary rail badge hidden
      //    (Brief owns the sole attention badge), without emitting retired `flywheel_needs_you`
      //    and with 0 inactive Ring 1 JS/CSS loaded.
      ingestDiffAttention(2);
      await postCommit([
        {
          PutNode: {
            id: 'task:m02-blocked-2',
            tags: ['task', 'status:blocked', 'priority:0', 'flywheel'],
            owner: 'human:owner',
            body: { title: 'Second blocked flywheel task', status: 'blocked', priority: 0, blocked_reason: 'needs key' },
          },
        },
        diffReviewEventOp(2),
      ]);
      {
        const deadline = Date.now() + 10_000;
        while (Date.now() < deadline) {
          const cs = lastChromeSummary();
          const tb = cs?.['tasks'] as Record<string, unknown> | undefined;
          if (cs?.['diff_attention'] === 2 && tb?.['blocked_count'] === 2) break;
          await new Promise((r) => setTimeout(r, 50));
        }
      }
      assert.equal(
        (lastChromeSummary()?.['tasks'] as Record<string, unknown> | undefined)?.['blocked_count'],
        2,
        `live chrome_summary.tasks.blocked_count 1 -> 2: ${JSON.stringify(lastChromeSummary())}`,
      );
      assert.equal((await readBadges())['tasks']?.sec, '', 'Tasks secondary rail badge stays hidden after blocked task (S6)');
      assert.equal(
        lastChromeSummary()?.['flywheel_needs_you'],
        undefined,
        `chrome_summary must omit retired flywheel_needs_you: ${JSON.stringify(lastChromeSummary())}`,
      );
      assert.equal(
        lastChromeSummary()?.['diff_attention'],
        2,
        `live chrome_summary.diff_attention 1 -> 2: ${JSON.stringify(lastChromeSummary())}`,
      );
      assert.deepEqual(inactivePluginAssets(netReqs.map((r) => r.url)), []);

      // Wait for the intentional one-shot post-boot idle warms to settle before starting the
      // strict 15 s zero-GET idle window:
      //   - `scheduleIdleWarm`: top `needs_you` `/api/tasks/pipeline?...` projection (>= 1,500 ms post-boot)
      //   - `sync_engine`: lazy single-leader Option A Tier 2 one-shot projection + pinned-nav
      //     cache-warm GETs (>= 3,500 ms post-boot; zero inactive stylesheet attachment or eval)
      //   - `warmSettingsChunkOnce`: Workbench Settings/Versions/Provider chunks + extra components
      //     (>= 5,000 ms post-boot + P2 idle)
      const warmWindowStartIdx = netReqs.length;
      const isIdleWarmTasksProjection = (rawUrl: string): boolean => {
        const u = new URL(rawUrl);
        return u.pathname === '/api/tasks/pipeline'
          && u.searchParams.get('window') === '24h'
          && /^-?\d+$/.test(u.searchParams.get('tz_offset_min') ?? '');
      };
      const isSettingsIdleWarmAsset = (rawUrl: string): boolean => {
        const p = new URL(rawUrl).pathname;
        return /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/(?:settings|versions|provider_onboarding)\.js$/.test(p)
          || /^\/assets\/[^/]+\/ui\/components\/chunk-components-extra(?:-\d+)?-[^/]+\.js$/.test(p)
          || /^\/assets\/[^/]+\/ui\/components-extra\.css$/.test(p);
      };
      const isSyncEngineIdleWarm = (rawUrl: string): boolean => {
        const u = new URL(rawUrl);
        const p = u.pathname;
        return /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/sync_engine\.js$/.test(p)
          || /^\/plugin-assets\/(?:tasks|flywheel|models)\/[0-9a-f]{16}\/ui\/(?:dist\/index\.js|bundle\.css)$/.test(p)
          || p === '/api/diff/changes'
          || p === '/api/flywheel/health'
          || p === '/api/quota/summary'
          || p === '/api/roles/pools'
          || p === '/api/views/classes'
          || p === '/api/models/catalog'
          || p === '/api/channels'
          || (p === '/api/feed' && (Boolean(u.searchParams.get('thread_root_id')) || Boolean(u.searchParams.get('channel'))));
      };
      const warmDeadlineMs = coldNavStartMs + 12_000;
      let lastWarmReqCount = netReqs.length;
      let quietSinceMs = Date.now();
      while (Date.now() < warmDeadlineMs) {
        const curCount = netReqs.length;
        const hasSettingsWarm = netReqs.some((r) =>
          r.method === 'GET' && /^\/plugin-assets\/workbench\/[0-9a-f]{16}\/ui\/dist\/settings\.js$/.test(new URL(r.url).pathname),
        );
        const hasExtraCss = netReqs.some((r) =>
          r.method === 'GET' && /^\/assets\/[^/]+\/ui\/components-extra\.css$/.test(new URL(r.url).pathname),
        );
        if (curCount !== lastWarmReqCount) {
          lastWarmReqCount = curCount;
          quietSinceMs = Date.now();
        } else if (hasSettingsWarm && (hasExtraCss ? Date.now() - quietSinceMs >= 250 : Date.now() - quietSinceMs >= 600)) {
          break;
        }
        await new Promise((r) => setTimeout(r, 50));
      }
      const warmWindowGets = netReqs.slice(warmWindowStartIdx).filter((r) => r.method === 'GET');
      const allTasksWarmGets = netReqs.filter((r) => r.method === 'GET' && isIdleWarmTasksProjection(r.url));
      const allSettingsWarmGets = netReqs.filter((r) => r.method === 'GET' && isSettingsIdleWarmAsset(r.url));
      const allSyncWarmGets = warmWindowGets.filter((r) => isSyncEngineIdleWarm(r.url));
      assert.ok(allTasksWarmGets.length <= 1, `expected <= 1 scheduleIdleWarm /api/tasks/pipeline GET: ${JSON.stringify(allTasksWarmGets)}`);
      assert.ok(allSettingsWarmGets.length >= 1, 'expected one-shot warmSettingsChunkOnce to settle before 15s idle window');
      for (const r of allTasksWarmGets) {
        assert.ok(
          r.ts - coldNavStartMs >= 1_500,
          `expected scheduleIdleWarm >= 1500ms post-boot, got ${r.ts - coldNavStartMs}ms`,
        );
      }
      for (const r of allSyncWarmGets) {
        assert.ok(
          r.ts - coldNavStartMs >= 1_500,
          `expected sync_engine warm >= 1500ms post-boot for ${r.url}, got ${r.ts - coldNavStartMs}ms`,
        );
      }
      const settingsWarmCounts = new Map<string, number>();
      for (const r of allSettingsWarmGets) {
        const p = new URL(r.url).pathname;
        settingsWarmCounts.set(p, (settingsWarmCounts.get(p) ?? 0) + 1);
        assert.ok(
          r.ts - coldNavStartMs >= 5_000,
          `expected warmSettingsChunkOnce >= 5000ms post-boot for ${p}, got ${r.ts - coldNavStartMs}ms`,
        );
      }
      for (const [p, count] of settingsWarmCounts) {
        assert.equal(count, 1, `expected <= 1 one-shot warm GET for ${p}, got ${count}`);
      }
      const unexpectedWarmGets = warmWindowGets.filter(
        (r) => !isIdleWarmTasksProjection(r.url) && !isSettingsIdleWarmAsset(r.url) && !isSyncEngineIdleWarm(r.url),
      );
      assert.deepEqual(
        unexpectedWarmGets,
        [],
        `expected only one-shot idle-warm GETs before 15s idle window: ${JSON.stringify(unexpectedWarmGets)}`,
      );
      const postWarmStyles = await evalAsync<string[]>(
        cdp,
        `return [...document.querySelectorAll('link[rel="stylesheet"]')].map((l) => l.getAttribute('href') || '');`,
      );
      assert.deepEqual(inactivePluginAssets(postWarmStyles), [], '0 inactive Ring 1 stylesheets attached after post-boot idle warm');
      const unpinnedInactiveAfterWarm = netReqs
        .map((r) => r.url)
        .filter((u) => ['diff', 'views', 'agents'].some((n) => u.includes(`/plugin-assets/${n}/`)));
      assert.deepEqual(unpinnedInactiveAfterWarm, [], '0 unpinned inactive Ring 1 plugin JS/CSS after post-boot idle warm');

      // 3. Full 15 s idle window under live agent heartbeats + unsubscribed trace emission:
      //    0 background GETs, 0 unsubscribed `trace_delta` frames, <= 1.5 SSE frames/s, 0 inactive JS.
      const idleStartIdx = netReqs.length;
      const idleSseStartIdx = sseFrames.length;
      const idleStartMs = Date.now();
      for (let tick = 0; tick < 15; tick++) {
        appendTrace('worker1', 'tool.call');
        appendTrace('worker2', 'tool.call');
        if (tick % 3 === 0) {
          await postCommit([
            {
              PutNode: {
                id: 'agent:worker1',
                tags: ['actor', 'agent'],
                owner: 'human:owner',
                body: {
                  name: 'worker1',
                  role: 'worker',
                  last_heartbeat_at: Date.now(),
                  working_on: 'task:m02-active',
                },
              },
            },
          ]);
        }
        await new Promise((r) => setTimeout(r, 1_000));
      }
      const idleElapsedS = (Date.now() - idleStartMs) / 1_000;
      const idleBrowserReqs = netReqs.slice(idleStartIdx);
      const idleGets = idleBrowserReqs.filter((r) => r.method === 'GET');
      const idleSse = sseFrames.slice(idleSseStartIdx);
      const idleTraceDeltas = idleSse.filter((f) => f.eventName === 'trace_delta');
      const idleSseFps = idleSse.length / idleElapsedS;
      assert.deepEqual(idleGets, [], `expected 0 background GETs in 15s idle window: ${JSON.stringify(idleGets)}`);
      assert.equal(idleTraceDeltas.length, 0, `expected 0 unsubscribed trace_delta frames: ${JSON.stringify(idleTraceDeltas)}`);
      assert.ok(idleSseFps <= 1.5, `expected idle SSE <= 1.5 frames/s, got ${idleSseFps.toFixed(3)}/s (${idleSse.length} frames)`);
      assert.deepEqual(inactivePluginAssets(idleBrowserReqs.map((r) => r.url)), [], '0 inactive Ring 1 plugin JS/CSS during 15s idle');

      // 4. Inspect `agent:worker1` detail pane -> lazy-imports `agents` + upgrades `/api/events` to
      //    `traces=1&trace_scopes=agent:worker1`, receives live `worker1` `trace_delta` while filtering
      //    `worker2`, and downgrades back to `traces=0` when returning to `/?view=chat`.
      const preInspectEvents = netReqs.filter((r) => r.url.includes('/api/events')).length;
      const preInspectSseIdx = sseFrames.length;
      await evalAsync(cdp, `await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'agents', agent: 'worker1' });`);
      await waitFor(
        `window.__impWorkbench.params.peek().view === 'agents' && !document.querySelector('#pane-agents-detail')?.hidden`,
        'agents detail pane open',
      );
      const inspectDeadline = Date.now() + 8_000;
      while (Date.now() < inspectDeadline) {
        const lastEv = netReqs.filter((r) => r.url.includes('/api/events')).at(-1);
        const helloReady = sseFrames.slice(preInspectSseIdx).some((f) => f.eventName === 'hello');
        if (lastEv && helloReady) {
          const qs = new URL(lastEv.url).searchParams;
          if (qs.get('traces') === '1' && qs.get('trace_scopes') === 'agent:worker1') break;
        }
        await new Promise((r) => setTimeout(r, 30));
      }
      const activeEventsUrl = netReqs.filter((r) => r.url.includes('/api/events')).at(-1);
      assert.ok(
        activeEventsUrl
          && netReqs.filter((r) => r.url.includes('/api/events')).length > preInspectEvents
          && new URL(activeEventsUrl.url).searchParams.get('traces') === '1'
          && new URL(activeEventsUrl.url).searchParams.get('trace_scopes') === 'agent:worker1',
        `expected scoped traces=1&trace_scopes=agent:worker1: ${JSON.stringify(activeEventsUrl)}`,
      );
      assert.ok(
        sseFrames.slice(preInspectSseIdx).some((f) => f.eventName === 'hello'),
        'upgraded /api/events stream must emit hello after trace cursor initialization',
      );
      const traceStartIdx = sseFrames.length;
      appendTrace('worker2', 'turn.start');
      appendTrace('worker1', 'turn.start');
      const rxDeadline = Date.now() + 8_000;
      while (
        Date.now() < rxDeadline
        && !sseFrames.slice(traceStartIdx).some((f) => f.eventName === 'trace_delta' && f.data.includes('worker1'))
      ) {
        await new Promise((r) => setTimeout(r, 40));
      }
      const scopedTraces = sseFrames.slice(traceStartIdx).filter((f) => f.eventName === 'trace_delta');
      assert.ok(scopedTraces.length >= 1, 'active agent detail view received live worker1 trace_delta');
      assert.equal(
        scopedTraces.some((f) => f.data.includes('worker2')),
        false,
        `server must suppress out-of-scope worker2 trace_delta: ${JSON.stringify(scopedTraces)}`,
      );

      await evalAsync(cdp, `await window.__impWorkbench.dispatcher.dispatch('workbench.navigate', { view: 'chat' });`);
      const downDeadline = Date.now() + 8_000;
      while (Date.now() < downDeadline) {
        const lastEv = netReqs.filter((r) => r.url.includes('/api/events')).at(-1);
        if (lastEv && new URL(lastEv.url).searchParams.get('traces') === null) break;
        await new Promise((r) => setTimeout(r, 30));
      }
      const postCloseEvents = netReqs.filter((r) => r.url.includes('/api/events')).at(-1)!;
      assert.equal(new URL(postCloseEvents.url).searchParams.get('traces'), null, 'downgraded back to traces=0 on detail close');

      // 5. Edge Case 3: direct cold deep-links to `/?view=flywheel`, `/?view=models` (alias -> `quota`),
      //    `/?view=tasks`, `/?view=agents`, and (when enabled) `/?view=diff` immediately import only
      //    that active plugin + its stylesheet and render without prior `chat` mount or double-nav.
      const enabledNames = await evalAsync<string[]>(
        cdp,
        `return (await (await fetch('/api/mvp/plugins')).json()).enabled.map((p) => p.name);`,
      );
      const deepLinkCases: Array<readonly [string, string, readonly string[], string]> = [
        ['view=flywheel', 'flywheel', ['flywheel'], `Boolean(document.querySelector('#flywheel imp-flywheel-view'))`],
        ['view=models', 'quota', ['models'], `(document.querySelector('#pane-quota')?.childElementCount ?? 0) > 0`],
        ['view=tasks', 'tasks', ['tasks'], `Boolean(document.querySelector('#pane-tasks [data-task-id]'))`],
        ['view=agents', 'agents', ['swarm'], `(document.querySelector('#pane-agents')?.childElementCount ?? 0) > 0`],
      ];
      if (enabledNames.includes('diff')) {
        deepLinkCases.push(['view=diff', 'diff', ['diff'], `Boolean(document.querySelector('imp-diff-page'))`]);
      }
      const deepLinkReceipts: Record<string, string[]> = {};
      await cdp.send('Network.setBypassServiceWorker', { bypass: true });
      for (const [query, expectedView, expectedPlugins, domCheck] of deepLinkCases) {
        await cdp.send('Page.navigate', { url: `${baseUrl}/?${query}` });
        await waitFor(
          `window.__impWorkbench?.params.peek().view === ${JSON.stringify(expectedView)} && (${domCheck})`,
          `cold deep-link /?${query}`,
        );
        const docResources = await evalAsync<string[]>(
          cdp,
          `return performance.getEntriesByType('resource').map((e) => e.name);`,
        );
        const loaded = [
          ...new Set(
            docResources
              .map((u) => /\/plugin-assets\/([^/]+)\//.exec(u)?.[1] ?? '')
              .filter((n) => n && n !== 'workbench' && n !== 'speech2text'),
          ),
        ].sort();
        deepLinkReceipts[query] = loaded;
        assert.deepEqual(loaded, [...expectedPlugins], `cold deep-link /?${query} imports only ${expectedPlugins.join(',')}: ${JSON.stringify(loaded)}`);
      }

      // 6. Zero-approval cold chat boot issues 0 `/api/inbox` GETs.
      await postCommit([
        {
          PutNode: {
            id: 'inbox:m02-appr-1',
            tags: ['inbox', 'status:resolved', 'kind:tool_access_request'],
            owner: 'human:owner',
            body: {
              kind: 'tool_access_request',
              inbox_kind: 'tool_access_request',
              status: 'resolved',
              attention_reason: 'decision',
              title: 'Allow example.com',
            },
          },
        },
      ]);
      netReqs.length = 0;
      await cdp.send('Page.navigate', { url: `${baseUrl}/` });
      await waitFor(
        `Boolean(window.__impWorkbench?.pluginsSettled.peek()) && window.__impWorkbench?.params.peek().view === 'chat'`,
        'zero-approval cold chat boot',
      );
      await new Promise((r) => setTimeout(r, 300));
      const zeroApprovalInboxGets = netReqs.filter((r) => r.url.includes('/api/inbox')).length;
      assert.equal(zeroApprovalInboxGets, 0, `expected 0 /api/inbox GETs when open_approvals=0, got ${zeroApprovalInboxGets}`);

      console.log('[M02_LIVE_RECEIPT]', JSON.stringify({
        coldInactivePluginAssets: inactivePluginAssets(coldUrls).length,
        coldInactiveStylesheets: inactivePluginAssets(coldStyles).length,
        coldInboxGets,
        zeroApprovalInboxGets,
        coldEventsUrl: coldEventsUrls[0],
        coldBadges,
        idleElapsedS: Number(idleElapsedS.toFixed(2)),
        idleGets: idleGets.length,
        idleBrowserReqs: idleBrowserReqs.length,
        idleSseFrames: idleSse.length,
        idleSseFps: Number(idleSseFps.toFixed(3)),
        idleUnsubscribedTraceDeltas: idleTraceDeltas.length,
        activeTraceEventsUrl: activeEventsUrl.url,
        scopedTraceDeltasReceived: scopedTraces.length,
        downgradedEventsUrl: postCloseEvents.url,
        deepLinkReceipts,
      }));
      assert.deepEqual(errors, []);
    } finally {
      await chr?.stop();
      await stopProc(srv);
      try { rmSync(srvTmp, { recursive: true, force: true, maxRetries: 10, retryDelay: 50 }); } catch { /* ignore */ }
    }
  });
});
