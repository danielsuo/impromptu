// Real-server headless Chrome CDP suite for Views M2a (`packages/views/ui` + `/api/views/*`).
// Covers:
// - Dynamic `[[ui.pages]]` (`id = "views"`, `nav = "primary"`, `nav_order = 45`, `slash = "views"`,
//   `layout = "split"`) rendered in the primary bottom bar and side rail (active state, roving
//   tabindex, Escape/back unwind, virtual-keyboard hide, and 0px overflow / >= 44px touch targets).
// - `/api/views/*` HTTP contract: viewer-scoped `Cache-Control: private, no-cache` + weak `ETag`
//   (`304` on `If-None-Match`) on list GETs (`private, no-store` on detail/mutations/disabled),
//   `Idempotency-Key` dedupe & 409 mismatch, human-only write gate (403 for agent), per-caller
//   `trusted.caller` ownership, `?store=` rejection, `?tainted=true` clamp, symlink-safe asset
//   confinement, side-effect-free render.
// - All 4 paradigms: `imp.view@1` & `imp.doc@1` (`mountDocument`), `imp.markdown@1` (`<imp-markdown>`,
//   incl. confined `path`), and `imp.frame@1` (`<imp-frame>`), plus `MAX_VIEW_SOURCES = 8` (OD-6(B)).
// - `preserveDom` SSE reactivity (search input & configure pane focus/value + keyed row identity).
// - Instance param/filter editing (sibling isolation), `Escape` close + focus restore, class edit,
//   LKG revert, and fork.
// - Multi-view dashboard (`views.dashboard`) isolated `PerTierLayoutDeltas` move/resize/reorder
//   (mobile changes never clobber desktop `wide`).
// - Soft-close instance removal + Undo (class & shared data untouched).
// - 3-phase `<imp-confirm-gate>` class deletion (`block_if_active`, `detach_snapshot` +
//   `trash_then_purge`, `cascade_remove` + `purge_now` with typed slug, `requireTrusted`).
// - Offline IDB hydration across reload, `E_OFFLINE_ONE_WAY` (0 delete requests), `stale` KPI cue,
//   and cold offline `<imp-state-card kind="offline">` on `imp.frame@1`.
// - 4 themes + `data-contrast="more"` and `0px` overflow / `>= 44px` touch targets at
//   `1440x900`, `443x862`, and `375x812`.
// - Clean full omission when `packages/views` is disabled (`404 E_PLUGIN_DISABLED`, fallback route).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import {
  auditFocusVisible,
  auditForcedColorsPaddingBox,
  auditLayoutDensity,
  CLS_OBSERVER_INIT_JS,
  DENSITY_BUDGETS,
  resetDensityCls,
  type DensityCdpEval,
} from '../../../../clients/web/tests/density_audit.ts';
import { auditDisclosureRoundtrip, auditOverlayRoundtrip, formatRoundtripReport } from '../../../../clients/web/tests/interaction_roundtrip.ts';
import { rmDirAsync, stopProcAndWait } from '../../../../clients/web/tests/static_plugin_harness.ts';
import { startViewsContractHarness } from './views_cdp_harness.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';

function findServerBin(): string | null {
  const targetDir = process.env['CARGO_TARGET_DIR']?.trim();
  const candidates = [
    process.env['IMP_VIEWS_BIN'],
    process.env['IMP_BIN'],
    targetDir ? resolve(targetDir, 'debug/imp') : undefined,
    targetDir ? resolve(targetDir, 'release/imp') : undefined,
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ];
  return candidates.find((p): p is string => Boolean(p && existsSync(p))) ?? null;
}

const SERVER_BIN = findServerBin();
const SKIP = !CHROME && !REQUIRE
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : !SERVER_BIN && !REQUIRE
    ? 'IMP_BIN unavailable (set IMP_BIN or IMP_VIEWS_BIN; set IMP_REQUIRE_CDP=1 to fail closed)'
    : false;

const allocPort = (): Promise<number> => new Promise((res, rej) => {
  const s = createServer();
  s.listen(0, '127.0.0.1', () => {
    const a = s.address();
    if (!a || typeof a === 'string') { s.close(); rej(new Error('no port')); return; }
    s.close(() => res(a.port));
  });
  s.on('error', rej);
});

interface Cdp {
  send(method: string, params?: Record<string, unknown>): Promise<Record<string, unknown>>;
  on(method: string, fn: (params: Record<string, unknown>) => void): () => void;
  close(): void;
}

async function openCdp(url: string): Promise<Cdp> {
  const ws = new WebSocket(url);
  await new Promise<void>((res, rej) => {
    ws.addEventListener('open', () => res(), { once: true });
    ws.addEventListener('error', rej, { once: true });
  });
  let seq = 0;
  const pending = new Map<number, { res: (v: Record<string, unknown>) => void; rej: (e: Error) => void }>();
  const subs = new Map<string, Set<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (typeof m.id === 'number') {
      const p = pending.get(m.id);
      pending.delete(m.id);
      if (p) { if (m.error) p.rej(new Error(m.error.message ?? 'CDP error')); else p.res(m.result ?? {}); }
    } else if (m.method) {
      for (const fn of [...(subs.get(m.method) ?? [])]) fn(m.params ?? {});
    }
  });
  return {
    send: (method, params = {}) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => {
      let set = subs.get(method);
      if (!set) { set = new Set(); subs.set(method, set); }
      set.add(fn);
      return () => { set?.delete(fn); };
    },
    close: () => ws.close(),
  };
}

interface StartedServer {
  readonly proc: ChildProcess;
  readonly baseUrl: string;
  readonly tmp: string;
  readonly uiDir: string;
  readonly log: () => string;
  stop(): Promise<void>;
}

async function startServer(bin: string, viewsEnabled: boolean, extraToml = ''): Promise<StartedServer> {
  const tmp = mkdtempSync(join(resolveTmpParent(), viewsEnabled ? 'imp-vw-on-' : 'imp-vw-off-'));
  const uiDir = join(tmp, 'xdg', 'impromptu', 'ui');
  for (const d of ['home', 'xdg', 'state', 'data']) mkdirSync(join(tmp, d), { recursive: true });
  mkdirSync(join(uiDir, 'notes'), { recursive: true });
  mkdirSync(join(uiDir, 'frames'), { recursive: true });
  writeFileSync(join(uiDir, 'notes', 'brief.md'), '## Ops Brief\n\nConfined markdown loaded cleanly.\n');
  writeFileSync(join(uiDir, 'frames', 'hello.js'), "const p = document.createElement('p'); p.id = 'vw-frame-ok'; p.textContent = 'Frame OK'; document.body.appendChild(p);\n");
  writeFileSync(join(tmp, 'outside.md'), 'SECRET OUTSIDE');
  symlinkSync(join(tmp, 'outside.md'), join(uiDir, 'notes', 'escape.md'));

  const authDir = join(tmp, 'auth');
  mkdirSync(authDir, { recursive: true });
  const cfg = join(tmp, 'xdg', 'config.toml');
  const initialToml = [
    '[ui]',
    'developer_mode = true',
    'user_name = "tester"',
    '',
    '[plugins.views]',
    `enabled = ${viewsEnabled ? 'true' : 'false'}`,
    ...(viewsEnabled ? [`ui_dir = ${JSON.stringify(uiDir)}`] : []),
    '',
    ...(extraToml.includes('[plugins.flywheel]') ? [] : ['[plugins.flywheel]', 'enabled = true', '']),
    ...(extraToml ? [extraToml, ''] : []),
  ].join('\n');
  writeFileSync(cfg, initialToml, { mode: 0o600 });

  const env: NodeJS.ProcessEnv = { ...process.env };
  for (const k of Object.keys(env)) {
    if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
  }
  Object.assign(env, {
    HOME: join(tmp, 'home'),
    XDG_CONFIG_HOME: join(tmp, 'xdg'),
    XDG_STATE_HOME: join(tmp, 'state'),
    IMP_REPO_ROOT: REPO_ROOT,
    IMP_STORE_NO_DAEMON: '1',
    IMP_NO_DISCOVER_SYNC: '1',
    IMP_UI_AUTH_DIR: authDir,
  });

  const port = await allocPort();
  const upstreamUrl = `http://127.0.0.1:${port}`;
  let logBuf = '';
  const proc = spawn(
    bin,
    ['serve', 'ui', '--config', cfg, '--state', join(tmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'],
    { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
  );
  proc.stdout?.on('data', (c: Buffer) => { logBuf += c.toString('utf8'); });
  proc.stderr?.on('data', (c: Buffer) => { logBuf += c.toString('utf8'); });

  let ready = false;
  for (let i = 0; i < 200 && !ready; i++) {
    if (proc.exitCode !== null) throw new Error(`server exited ${proc.exitCode}: ${logBuf}`);
    try { ready = (await fetch(`${upstreamUrl}/readyz`)).ok; } catch { /* retry */ }
    if (!ready) await new Promise((r) => setTimeout(r, 100));
  }
  assert.equal(ready, true, `server did not become ready: ${logBuf}`);
  const harness = await startViewsContractHarness({
    repoRoot: REPO_ROOT,
    upstreamBase: upstreamUrl,
    configPath: cfg,
    initialToml,
    uiDir,
    viewsEnabled,
    extraToml,
  });
  return {
    proc,
    baseUrl: harness.url,
    tmp,
    uiDir,
    log: () => logBuf,
    async stop() {
      await harness.close();
      proc.stdout?.destroy();
      proc.stderr?.destroy();
      await stopProcAndWait(proc);
      await rmDirAsync(tmp);
    },
  };
}

describe('Views M2a real-server CDP suite (packages/views/ui)', { skip: SKIP }, () => {
  let srv!: StartedServer;
  let chr: ChildProcess | null = null;
  let chrTmp = '';
  let cdp!: Cdp;
  let browserWsUrl = '';
  let chromePort = 0;
  const requests: Array<{ method: string; pathname: string; url: string }> = [];
  const httpErrors: string[] = [];
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  let allowNetworkErrors = false;

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', {
      expression: `(async () => {\n${body}\n})()`,
      awaitPromise: true,
      returnByValue: true,
    });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'Runtime.evaluate failed');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async (expr: string, label: string, timeoutMs = 15_000): Promise<void> => {
    const deadline = Date.now() + timeoutMs;
    let ok = false;
    while (Date.now() < deadline) {
      const rem = Math.max(50, deadline - Date.now());
      try {
        ok = await ev<boolean>(`
          const end = Date.now() + ${rem};
          while (Date.now() < end) {
            try { if (${expr}) return true; } catch {}
            await new Promise((r) => setTimeout(r, 40));
          }
          return false;
        `);
        break;
      } catch (err) {
        if (!/Execution context was destroyed|Cannot find context/i.test(String(err))) throw err;
        await new Promise((r) => setTimeout(r, 50));
      }
    }
    if (!ok) {
      const diag = await ev<string>(`return document.body.innerText.slice(0, 2000);`).catch(() => '');
      assert.fail(`timed out waiting for: ${label}\nhttpErrors=${JSON.stringify(httpErrors)}\npageErrors=${JSON.stringify(pageErrors)}\nconsoleErrors=${JSON.stringify(consoleErrors.slice(-6))}\nbody=${diag}`);
    }
  };

  const trustedClick = async (selector: string): Promise<void> => {
    const pt = await ev<{ x: number; y: number; hit: string; covered: boolean } | null>(`
      let el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      const host = el.closest('[data-state="entering"], [data-slide-state="entering"]');
      if (host) await Promise.allSettled(host.getAnimations().map((a) => a.finished));
      el.scrollIntoView({ block: 'center', inline: 'center' });
      await new Promise((r) => requestAnimationFrame(r));
      if (!el.isConnected) {
        el = document.querySelector(${JSON.stringify(selector)});
        if (!el) return null;
        el.scrollIntoView({ block: 'center', inline: 'center' });
      }
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return null;
      const x = r.left + r.width / 2, y = r.top + r.height / 2;
      let top = document.elementFromPoint(x, y);
      if (top && !el.closest('imp-toast') && top.closest('imp-toast')) {
        for (const t of document.querySelectorAll('imp-toast')) {
          if (typeof t.dismiss === 'function') t.dismiss();
          t.remove();
        }
        await new Promise((r) => requestAnimationFrame(r));
        top = document.elementFromPoint(x, y);
      }
      const covered = Boolean(top && top !== el && !el.contains(top));
      return { x, y, covered, hit: top ? (top.tagName + '.' + (top.className || '') + '#' + (top.id || '')) : 'none' };
    `);
    assert.ok(pt, `missing visible element for trustedClick: ${selector}`);
    assert.equal(pt.covered, false, `${selector} at (${Math.round(pt.x)},${Math.round(pt.y)}) covered by ${pt.hit}`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  };

  const setInputValue = async (selector: string, value: string): Promise<void> => {
    await ev(`
      const host = document.querySelector(${JSON.stringify(selector)});
      if (!host) throw new Error('missing input ' + ${JSON.stringify(selector)});
      const ctrl = host.matches('input,textarea') ? host : (host.querySelector('input,textarea') || host);
      ctrl.focus();
      ctrl.value = ${JSON.stringify(value)};
      ctrl.dispatchEvent(new Event('input', { bubbles: true }));
      ctrl.dispatchEvent(new Event('change', { bubbles: true }));
      if ('value' in host && host !== ctrl && host.value !== ${JSON.stringify(value)}) {
        host.value = ${JSON.stringify(value)};
      }
    `);
  };

  const pickSelect = async (selector: string, value: string): Promise<void> => {
    await trustedClick(`${selector} [data-part="trigger"]`);
    await waitFor(`Boolean(document.querySelector(${JSON.stringify(`${selector} [role="option"][data-value="${value}"]`)}))`, `option ${value} in ${selector}`);
    await trustedClick(`${selector} [role="option"][data-value="${value}"]`);
    await waitFor(`document.querySelector(${JSON.stringify(selector)})?.value === ${JSON.stringify(value)}`, `${selector} value=${value}`);
  };

  const clickTab = async (tabsSelector: string, labelPrefix: string): Promise<void> => {
    const idx = await ev<number>(`
      const btns = [...document.querySelectorAll(${JSON.stringify(`${tabsSelector} [role="tab"]`)})];
      return btns.findIndex((b) => (b.textContent || '').trim().startsWith(${JSON.stringify(labelPrefix)}));
    `);
    assert.ok(idx >= 0, `missing tab ${labelPrefix} in ${tabsSelector}`);
    await ev(`
      const btns = [...document.querySelectorAll(${JSON.stringify(`${tabsSelector} [role="tab"]`)})];
      btns[${idx}].dataset.cdpPick = '1';
    `);
    try {
      await trustedClick(`${tabsSelector} [role="tab"][data-cdp-pick="1"]`);
    } finally {
      await ev(`document.querySelectorAll('[data-cdp-pick]').forEach((e) => delete e.dataset.cdpPick);`);
    }
  };

  const setViewport = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
    await ev(`window.dispatchEvent(new Event('resize')); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
  };

  const apiRaw = async (
    base: string,
    method: string,
    path: string,
    body?: unknown,
    headers: Record<string, string> = {},
  ): Promise<{ status: number; headers: Headers; text: string; json: Record<string, unknown> | null }> => {
    const res = await fetch(`${base}${path}`, {
      method,
      headers: {
        Origin: base,
        Accept: 'application/json',
        ...(body !== undefined ? { 'Content-Type': 'application/json' } : {}),
        ...headers,
      },
      ...(body !== undefined ? { body: JSON.stringify(body) } : {}),
    });
    const text = await res.text();
    let parsed: Record<string, unknown> | null = null;
    try { parsed = JSON.parse(text) as Record<string, unknown>; } catch { /* plain text */ }
    return { status: res.status, headers: res.headers, text, json: parsed };
  };

  const apiJson = async (method: string, path: string, body?: unknown, headers?: Record<string, string>): Promise<Record<string, unknown>> => {
    const r = await apiRaw(srv.baseUrl, method, path, body, headers);
    assert.ok(r.status >= 200 && r.status < 300, `${method} ${path} -> ${r.status}: ${r.text}`);
    return r.json ?? {};
  };

  const countNodesByTag = async (tag: string): Promise<number> => {
    const r = await apiRaw(srv.baseUrl, 'POST', '/api/read', { Nodes: { tags: [tag], any_tags: [], exclude_tags: [], limit: 50 } });
    assert.equal(r.status, 200, `POST /api/read (${tag}) -> ${r.status}: ${r.text}`);
    const parsed = JSON.parse(r.text) as unknown;
    if (Array.isArray(parsed)) return parsed.length;
    const obj = parsed as Record<string, unknown>;
    const nodes = (obj['Nodes'] ?? obj['nodes'] ?? obj['items']) as unknown[] | undefined;
    assert.ok(Array.isArray(nodes), `unexpected /api/read shape: ${r.text.slice(0, 200)}`);
    return nodes.length;
  };
  const countSharedTasks = (): Promise<number> => countNodesByTag('task');

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    assert.ok(SERVER_BIN, 'IMP_BIN (or IMP_VIEWS_BIN) required when IMP_REQUIRE_CDP=1');
    srv = await startServer(SERVER_BIN, true);

    // Wait briefly for PluginHost to launch `views` if still warming.
    for (let i = 0; i < 80; i++) {
      const r = await apiRaw(srv.baseUrl, 'GET', '/api/views/classes');
      if (r.status === 200) break;
      if (r.status !== 503) assert.fail(`unexpected /api/views/classes status ${r.status}: ${r.text}\nlog=${srv.log()}`);
      await new Promise((res) => setTimeout(res, 150));
    }

    await apiJson('POST', '/api/commit', {
      client_op_id: 'vw-seed-tasks',
      preconditions: [],
      ops: [
        { PutNode: { id: 'task-v1', tags: ['task', 'status:todo'], body: { title: 'Alpha task', status: 'todo' } } },
        { PutNode: { id: 'task-v2', tags: ['task', 'status:in_progress'], body: { title: 'Beta task', status: 'in_progress' } } },
      ],
    });

    const cPort = await allocPort();
    chromePort = cPort;
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-vw-chr-'));
    chr = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--disable-background-networking', '--disable-component-update', '--no-proxy-server', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'],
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
    assert.ok(wsUrl, 'Chrome DevTools WS URL missing');
    const ver = (await (await fetch(`http://127.0.0.1:${cPort}/json/version`)).json()) as { webSocketDebuggerUrl?: string };
    browserWsUrl = ver.webSocketDebuggerUrl ?? '';
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    cdp.on('Runtime.exceptionThrown', (p) => pageErrors.push(JSON.stringify(p['exceptionDetails'])));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error' && !allowNetworkErrors) consoleErrors.push(JSON.stringify(p['args']));
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const req = p['request'] as { method?: string; url?: string } | undefined;
      if (!req?.url || !req.url.startsWith('http')) return;
      requests.push({ method: req.method ?? 'GET', pathname: new URL(req.url).pathname, url: req.url });
    });
    cdp.on('Network.responseReceived', (p) => {
      const res = p['response'] as { status?: number; url?: string } | undefined;
      if (!res?.url || allowNetworkErrors) return;
      const pathname = new URL(res.url).pathname;
      if (pathname === '/favicon.ico') return;
      if ((res.status ?? 0) >= 400) httpErrors.push(`${res.status} ${pathname}`);
    });
  });

  after(async () => {
    try { cdp?.close(); } catch { /* noop */ }
    if (chr && chr.exitCode === null) {
      chr.kill('SIGTERM');
      await Promise.race([new Promise((r) => chr!.once('exit', r)), new Promise((r) => setTimeout(r, 1500))]);
      if (chr.exitCode === null) {
        chr.kill('SIGKILL');
        await Promise.race([new Promise((r) => chr!.once('exit', r)), new Promise((r) => setTimeout(r, 1000))]);
      }
    }
    try {
      if (srv) await srv.stop();
    } finally {
      if (chrTmp) await rmDirAsync(chrTmp);
    }
  });

  it('1. enforces /api/mvp/plugins declaration & /api/views/* relay security/idempotency/confinement', async () => {
    const mvp = await apiJson('GET', '/api/mvp/plugins');
    const plugins = (mvp['enabled'] as Array<Record<string, unknown>>) ?? [];
    const vp = plugins.find((p) => p['name'] === 'views');
    assert.ok(vp, `views missing from /api/mvp/plugins enabled: ${plugins.map((p) => p['name']).join(',')}`);
    assert.equal(vp['trust'], 'first-party');
    const pages = (vp['pages'] as Array<Record<string, unknown>>) ?? [];
    const pg = pages.find((p) => p['id'] === 'views');
    assert.ok(pg, 'views page missing');
    assert.equal(pg['nav'], 'none');
    assert.equal(pg['navOrder'], 45);
    assert.equal(pg['icon'], 'eye');
    assert.equal(pg['ariaLabel'], 'Views');
    assert.equal(pg['defaultPriority'], 910);
    assert.equal(pg['slash'], 'views');
    assert.equal(pg['layout'], 'split');
    assert.equal(pg['widget'], 'views.catalog');
    assert.equal(pg['detailWidget'], 'views.host');
    assert.equal(pg['detailParam'], 'view_id');
    assert.equal(pg['description'], 'Browse views, compose multi-view dashboards, inspect revisions, and manage view lifecycles.');
    for (const key of ['pages', 'blocks', 'commands', 'layouts'] as const) {
      for (const item of (vp[key] as Array<Record<string, unknown>> | undefined) ?? []) {
        assert.doesNotMatch(String(item['description'] ?? ''), /\bclass(?:es)?\b/i, `views ${key} description leaks class wording`);
      }
    }

    const listRes = await apiRaw(srv.baseUrl, 'GET', '/api/views/classes');
    assert.equal(listRes.status, 200);
    assert.equal(listRes.headers.get('cache-control'), 'private, no-cache');
    const vary = listRes.headers.get('vary') ?? '';
    assert.match(vary, /\bCookie\b/i);
    assert.match(vary, /\bAuthorization\b/i);
    const listEtag = listRes.headers.get('etag') ?? '';
    assert.match(listEtag, /^W\/"views:/, 'list GET emits viewer-scoped weak ETag');
    const list304 = await apiRaw(srv.baseUrl, 'GET', '/api/views/classes', undefined, { 'if-none-match': listEtag });
    assert.equal(list304.status, 304, 'matching viewer ETag returns 304');
    assert.equal(list304.text, '');
    const otherViewer = await apiRaw(srv.baseUrl, 'GET', '/api/views/classes', undefined, {
      'if-none-match': listEtag,
      'x-impromptu-principal': 'human:bob',
    });
    assert.equal(otherViewer.status, 200, 'distinct principal must never share 304');
    assert.notEqual(otherViewer.headers.get('etag'), listEtag);
    // Invalid enum query on an empty store still fails 400 (never masked by empty fast path).
    assert.equal((await apiRaw(srv.baseUrl, 'GET', '/api/views/classes?lifecycle=bogus')).status, 400);
    assert.equal((await apiRaw(srv.baseUrl, 'GET', '/api/views/instances?surface=bogus')).status, 400);

    // Reject raw `store` param and non-human caller on mutations.
    assert.equal((await apiRaw(srv.baseUrl, 'GET', '/api/views/classes?store=/tmp/x')).status, 400);
    const botRes = await apiRaw(srv.baseUrl, 'POST', '/api/views/classes', {
      slug: 'bot-view', title: 'Bot', paradigm: 'imp.markdown@1', spec: { content: 'no' },
    }, { 'x-impromptu-principal': 'agent:bot' });
    assert.equal(botRes.status, 403);

    // Per-caller trusted.caller + Idempotency-Key dedupe & mismatch.
    const mdBody = {
      slug: 'ops-brief',
      title: 'Ops Brief',
      description: 'Confined markdown file view',
      paradigm: 'imp.markdown@1',
      spec: { title: 'Ops Brief', path: 'notes/brief.md', empty_label: 'Empty' },
      data_ownership: { shared_reads: [{ kind: 'nodes', tags: ['task'] }] },
    };
    const c1 = await apiJson('POST', '/api/views/classes', mdBody, {
      'Idempotency-Key': 'vw-op-md-1',
      'x-impromptu-principal': 'human:alice',
    });
    assert.equal((c1['record'] as Record<string, unknown>)['owner'], 'human:alice');
    assert.equal(c1['deduped'], false);
    // Mutation immediately invalidates cached list + ETag.
    const afterSave = await apiRaw(srv.baseUrl, 'GET', '/api/views/classes', undefined, { 'if-none-match': listEtag });
    assert.equal(afterSave.status, 200, 'POST must invalidate prior list ETag');
    assert.notEqual(afterSave.headers.get('etag'), listEtag);
    const afterSaveEtag = afterSave.headers.get('etag') ?? '';
    // Unrelated commit keeps non-empty list ETag valid (304).
    await apiJson('POST', '/api/commit', {
      client_op_id: 'vw-noise-1',
      preconditions: [],
      ops: [{ PutNode: { id: 'agent:vw-noise', tags: ['actor', 'agent', 'views'], body: { beat: 1 } } }],
    });
    const afterNoise = await apiRaw(srv.baseUrl, 'GET', '/api/views/classes', undefined, { 'if-none-match': afterSaveEtag });
    assert.equal(afterNoise.status, 304, 'unrelated heartbeat keeps list ETag 304');
    const c2 = await apiJson('POST', '/api/views/classes', mdBody, {
      'Idempotency-Key': 'vw-op-md-1',
      'x-impromptu-principal': 'human:alice',
    });
    assert.equal(c2['deduped'], true);
    const mismatch = await apiRaw(srv.baseUrl, 'POST', '/api/views/classes', { ...mdBody, title: 'Other' }, {
      'Idempotency-Key': 'vw-op-md-1',
      'x-impromptu-principal': 'human:alice',
    });
    assert.equal(mismatch.status, 409);

    // Seed imp.doc@1 (with params_schema), imp.frame@1 (confined entry), and symlinked markdown.
    await apiJson('POST', '/api/views/classes', {
      slug: 'doc-card',
      title: 'Doc Card',
      description: 'Parameterized declarative document',
      paradigm: 'imp.doc@1',
      params_schema: {
        lane: { type: 'string', label: 'Lane', enum: ['all', 'todo', 'done'], default: 'all' },
        cap: { type: 'number', label: 'Cap', min: 1, max: 50, default: 10 },
      },
      spec: {
        schemaVersion: 1,
        id: 'doc-card',
        title: 'Doc Card',
        capabilities: { capabilities: ['ui.read'] },
        params: { lane: { default: 'all' } },
        root: {
          id: 'root',
          tag: 'imp-stack',
          props: { direction: 'column', gap: '2' },
          children: [
            { id: 'banner', tag: 'imp-callout', props: { tone: 'info', title: 'Declarative Doc Ready' } },
          ],
        },
      },
      data_ownership: { shared_reads: [{ kind: 'nodes', tags: ['task'] }] },
    });

    await apiJson('POST', '/api/views/classes', {
      slug: 'frame-demo',
      title: 'Frame Demo',
      description: 'Sandboxed frame view',
      paradigm: 'imp.frame@1',
      supported_surfaces: ['grid', 'pane', 'split', 'page'],
      spec: { title: 'Frame Demo', protocol: 'imp', entry: 'frames/hello.js' },
    });

    // `?tainted=true` blocks imp.frame@1 with 403 E_TAINT_BLOCKED.
    const tf = await apiRaw(srv.baseUrl, 'GET', '/api/views/render?class_id=frame-demo&tainted=true');
    assert.equal(tf.status, 403);
    assert.match(tf.text, /E_TAINT_BLOCKED/);

    // Symlinked markdown asset fails closed with 403 E_UNSAFE_PATH, then purge it so catalog stays clean.
    const esc = await apiJson('POST', '/api/views/classes', {
      slug: 'esc-md', title: 'Esc', paradigm: 'imp.markdown@1', spec: { path: 'notes/escape.md' },
    });
    const escId = ((esc['record'] as Record<string, unknown>)['class'] as Record<string, unknown>)['id'] as string;
    const escRender = await apiRaw(srv.baseUrl, 'GET', `/api/views/render?class_id=${encodeURIComponent(escId)}`);
    assert.equal(escRender.status, 403);
    assert.match(escRender.text, /E_UNSAFE_PATH/);
    const escPlan = await apiJson('GET', `/api/views/classes/${encodeURIComponent(escId)}/delete-plan?data_policy=purge_now`);
    await apiJson('POST', `/api/views/classes/${encodeURIComponent(escId)}/delete`, {
      plan_hash: escPlan['plan_hash'], instance_policy: 'block_if_active', data_policy: 'purge_now', confirm_slug: 'esc-md',
    });

    // Seed a tainted imp.view@1 (Ring 3b / read-only) and verify render clamps & creates 0 ui_construction nodes.
    await apiJson('POST', '/api/views/classes', {
      slug: 'repo-pulse',
      title: 'Repo Pulse',
      paradigm: 'imp.view@1',
      tainted: true,
      spec: {
        v: 1, id: 'repo-pulse', title: 'Repo Pulse', layout: 'stack',
        sources: { items: { read: { Nodes: { tags: ['task'], limit: 20 } } } },
        capabilities: ['store.read:nodes'],
        atoms: [{ id: 'k', kind: 'metric_chip', source: 'items', label: 'Repo Tasks', agg: 'count', unit: 'tasks', explain: 'Task count', empty_label: '0' }],
      },
    });
    const rp = await apiJson('GET', '/api/views/render?class_id=repo-pulse');
    assert.equal(rp['tainted'], true);
    assert.equal(await countNodesByTag('ui_construction'), 0, 'GET /api/views/render must be side-effect-free');
  });

  it('2. creates imp.view@1 (enforcing MAX_VIEW_SOURCES=8), mounts all 4 paradigms, and preserves DOM on SSE', async () => {
    await setViewport(1440, 900, false);
    const navStart = requests.length;
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views` });
    await waitFor(`Boolean(document.querySelector('[data-widget="views.catalog"] [data-part="catalog-list"] .vw-row'))`, 'catalog rows');

    // Catalog stays lean on initial open: dashboard, dialogs, and host are not fetched until needed.
    const initViewsJs = requests.slice(navStart)
      .map((r) => r.pathname)
      .filter((p) => /\/views_(?:dashboard|dialogs|host)\.js$/.test(p));
    assert.deepEqual(initViewsJs, [], 'initial Catalog view must not eagerly fetch dashboard/dialogs/host');
    const preloads = await ev<string[]>(`return [...document.querySelectorAll('link[rel="modulepreload"]')].map((l) => l.getAttribute('href') || '');`);
    const viewsPreloads = preloads.filter((h) => h.includes('/plugin-assets/views/') && h.endsWith('.js'));
    assert.ok(
      viewsPreloads.some((h) => h.endsWith('/ui/dist/index.js')),
      'active /?view=views must modulepreload the thin views index.js entry',
    );
    assert.equal(
      preloads.some((h) => /\/views_(?:dashboard|dialogs|host)\.js$/.test(h)),
      false,
      'lazy views sub-modules must stay out of modulepreload',
    );

    // Declarative secondary nav for views (nav = "none", nav_order = 45): absent by default, user-pinnable.
    const defaultNavSlots = await ev<string[]>(`
      return [...document.querySelectorAll('[data-widget="workbench.nav"] button[data-slot-id]')].map((b) => b.dataset.slotId || '');
    `);
    assert.deepEqual(defaultNavSlots, ['chat', 'brief', 'settings']);
    await ev(`
      for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });
      window.__impWorkbench.nav.setPinned('views', true, { index: 4, silent: true });
    `);
    await waitFor(`Boolean(document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="views"]'))`, 'views pinned nav tab');
    const navSlot = await ev<{
      slots: string[];
      icon: string | null;
      ariaLabel: string | null;
      active: string | null;
      current: string | null;
      activeSlots: string[];
    }>(`
      const nav = document.querySelector('[data-widget="workbench.nav"]');
      const btns = nav ? [...nav.querySelectorAll('button[data-slot-id]')] : [];
      const btn = nav?.querySelector('button[data-slot-id="views"]');
      return {
        slots: btns.map((b) => b.dataset.slotId || ''),
        icon: btn?.dataset.icon ?? null,
        ariaLabel: btn?.getAttribute('aria-label') ?? null,
        active: btn?.dataset.active ?? null,
        current: btn?.getAttribute('aria-current') ?? null,
        activeSlots: btns.filter((b) => b.getAttribute('aria-current') === 'page').map((b) => b.dataset.slotId || ''),
      };
    `);
    assert.equal(navSlot.icon, 'eye');
    assert.equal(navSlot.ariaLabel, 'Views');
    assert.equal(navSlot.active, 'true');
    assert.equal(navSlot.current, 'page');
    assert.deepEqual(navSlot.activeSlots, ['views']);
    assert.deepEqual(navSlot.slots, ['chat', 'brief', 'tasks', 'agents', 'views', 'quota', 'settings']);

    // Open New view dialog, expand collapsed Advanced spec form, verify 9 sources fail MAX_VIEW_SOURCES = 8, then save valid 1-source imp.view@1.
    await trustedClick('[data-action="new-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'editor dialog');
    assert.equal(
      await ev<boolean>(`return Boolean(document.querySelector('[data-part="class-advanced"]')?.open);`),
      false,
      'Advanced manual spec disclosure starts collapsed',
    );
    await trustedClick('[data-action="toggle-advanced"]');
    await waitFor(`Boolean(document.querySelector('[data-part="class-advanced"]')?.open) && !document.querySelector('[data-action="save-class"]')?.hidden`, 'Advanced expanded');
    await setInputValue('[data-part="class-slug"]', 'task-pulse');
    await setInputValue('[data-part="class-title"]', 'Task Pulse');
    const nineSrc = {
      v: 1, id: 'task-pulse', title: 'Task Pulse', layout: 'stack',
      sources: Object.fromEntries(Array.from({ length: 9 }, (_, i) => [
        `s${i}`, { capability: 'state.read:task', read: { Nodes: { tags: ['task'], limit: 50 } } },
      ])),
      capabilities: ['ui.read', 'state.read:task'],
      atoms: [{ id: 'k', kind: 'metric_chip', source: 's0', label: 'Tasks', agg: 'count', unit: 'tasks', explain: 'Count', empty_label: '0' }],
    };
    await setInputValue('[data-part="class-spec"]', JSON.stringify(nineSrc));
    await trustedClick('[data-action="save-class"]');
    await waitFor(`(document.querySelector('[data-part="dialog-error"]')?.textContent || '').includes('E_MAX_VIEW_SOURCES')`, 'E_MAX_VIEW_SOURCES error');

    const oneSrc = {
      ...nineSrc,
      sources: { items: { read: { Nodes: { tags: ['task'], limit: 50 } } } },
      atoms: [{ id: 'k', kind: 'metric_chip', source: 'items', label: 'Tasks', agg: 'count', unit: 'tasks', explain: 'Count of tasks', empty_label: '0' }],
    };
    await setInputValue('[data-part="class-spec"]', JSON.stringify(oneSrc));
    await trustedClick('[data-action="save-class"]');
    await waitFor(`!document.querySelector('[data-part="views-editor-dialog"]')`, 'editor closed');
    await waitFor(`Boolean(document.querySelector('[data-widget="views.host"] [data-part="view-surface"][data-paradigm="imp.view@1"][data-state="live"] imp-kpi'))`, 'imp.view@1 imp-kpi mounted');

    // Mount imp.doc@1, confined imp.markdown@1, and sandboxed imp.frame@1.
    await trustedClick('[data-class-id="vc_doc-card"] [data-action="select-class"]');
    await waitFor(`(document.querySelector('[data-widget="views.host"] [data-paradigm="imp.doc@1"][data-state="live"]')?.textContent || '').includes('Declarative Doc Ready')`, 'imp.doc@1 mounted');

    await trustedClick('[data-class-id="vc_ops-brief"] [data-action="select-class"]');
    await waitFor(`(document.querySelector('[data-widget="views.host"] [data-paradigm="imp.markdown@1"][data-state="live"] imp-markdown')?.textContent || '').includes('Confined markdown loaded cleanly')`, 'imp.markdown@1 mounted');

    await trustedClick('[data-class-id="vc_frame-demo"] [data-action="select-class"]');
    await waitFor(`Boolean(document.querySelector('[data-widget="views.host"] [data-paradigm="imp.frame@1"][data-state="live"] imp-frame iframe'))`, 'imp.frame@1 iframe mounted');
    const frameSrc = await ev<string>(`return document.querySelector('[data-widget="views.host"] imp-frame iframe')?.getAttribute('src') || '';`);
    assert.match(frameSrc, /\/api\/frame\/[0-9a-f]{32}$/);

    // Verify tainted badge on repo-pulse and active Views tab on ?view=views&view_id=<id>.
    await trustedClick('[data-class-id="vc_repo-pulse"] [data-action="select-class"]');
    await waitFor(`(document.querySelector('[data-widget="views.host"] .vw-badges')?.textContent || '').includes('tainted')`, 'tainted badge');
    const subRouteNav = await ev<{ viewId: string | null; active: string | null; current: string | null }>(`
      const btn = document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="views"]');
      return {
        viewId: new URLSearchParams(location.search).get('view_id'),
        active: btn?.dataset.active ?? null,
        current: btn?.getAttribute('aria-current') ?? null,
      };
    `);
    assert.deepEqual(subRouteNav, { viewId: 'vc_repo-pulse', active: 'true', current: 'page' });

    // Escape closes detail and restores focus to selected catalog row while keeping Views active.
    await ev(`document.querySelector('[data-widget="views.host"] [data-action="close-detail"]')?.focus();`);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(`!new URLSearchParams(location.search).get('view_id')`, 'Escape cleared view_id');
    assert.equal(
      await ev<string | null>(`return document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="views"]')?.getAttribute('aria-current') ?? null;`),
      'page',
    );
    await ev(`window.__impWorkbench.nav.reset({ silent: true });`);

    // preserveDom SSE reactivity: unrelated heartbeat fires 0 /api/views/* GETs; view commit refreshes in place.
    await new Promise((r) => setTimeout(r, 250));
    const noiseStart = requests.length;
    await apiJson('POST', '/api/commit', {
      client_op_id: 'vw-noise-2',
      preconditions: [],
      ops: [{ PutNode: { id: 'agent:vw-noise', tags: ['actor', 'agent', 'views'], body: { beat: 2 } } }],
    });
    await new Promise((r) => setTimeout(r, 350));
    const noiseViewsReqs = requests.slice(noiseStart).filter((r) => r.pathname.startsWith('/api/views/')).map((r) => r.pathname);
    assert.deepEqual(noiseViewsReqs, [], 'unrelated agent heartbeat SSE must fire 0 /api/views/* GETs');
    await setInputValue('[data-part="catalog-search"]', 'e');
    await ev(`window.__keptRow = document.querySelector('[data-class-id="vc_task-pulse"]');`);
    await apiJson('POST', '/api/views/classes', {
      slug: 'sse-note', title: 'SSE Note', paradigm: 'imp.markdown@1', spec: { content: 'Arrived via SSE.' },
    });
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_sse-note"]'))`, 'SSE-created class appears');
    const preserved = await ev<{ sameRow: boolean; focused: boolean; val: string }>(`
      const inp = document.querySelector('[data-part="catalog-search"] input');
      return {
        sameRow: window.__keptRow === document.querySelector('[data-class-id="vc_task-pulse"]'),
        focused: document.activeElement === inp,
        val: inp?.value || '',
      };
    `);
    assert.deepEqual(preserved, { sameRow: true, focused: true, val: 'e' });
    await setInputValue('[data-part="catalog-search"]', '');
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_doc-card"]'))`, 'filter cleared');
  });

  it('3. edits instance params/filters (isolated), updates/reverts/forks class, and isolates PerTierLayoutDeltas', async () => {
    // Switch to Dashboard tab at 1440x900 (wide) and add task-pulse (A), doc-card (B),
    // and sibling doc-card (C) via the explicit Add to dashboard control.
    await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
    await waitFor(`document.querySelector('[data-part="views-dashboard"]')?.dataset.tier === 'wide' && Boolean(document.querySelector('[data-action="dash-add-instance"]'))`, 'wide tier');
    assert.equal(await ev<string | null>(`return document.querySelector('[data-part="dash-add-select"]')?.getAttribute('aria-label') ?? null;`), 'View');
    assert.equal(await ev<string>(`return (document.querySelector('[data-action="dash-add-instance"]')?.textContent || '').trim();`), 'Add to dashboard');
    await pickSelect('[data-part="dash-add-select"]', 'vc_task-pulse');
    await trustedClick('[data-action="dash-add-instance"]');
    await waitFor(`document.querySelectorAll('.vw-tile:not([data-pending])').length === 1`, 'task-pulse placed');
    await pickSelect('[data-part="dash-add-select"]', 'vc_doc-card');
    await trustedClick('[data-action="dash-add-instance"]');
    await waitFor(`document.querySelectorAll('.vw-tile:not([data-pending])').length === 2`, 'doc-card 1 placed');
    await trustedClick('[data-action="dash-add-instance"]');
    await waitFor(`document.querySelectorAll('.vw-tile:not([data-pending])').length === 3`, 'doc-card 2 placed');

    const instList = (await apiJson('GET', '/api/views/instances'))['instances'] as Array<{ instance: { id: string; class_id: string } }>;
    const pulseId = instList.find((r) => r.instance.class_id === 'vc_task-pulse')!.instance.id;
    const docIds = instList.filter((r) => r.instance.class_id === 'vc_doc-card').map((r) => r.instance.id);
    const [docA, docB] = docIds as [string, string];
    assert.ok(await ev<boolean>(`return (document.querySelector('.vw-tile[data-instance-id="${pulseId}"] [data-part="tile-sources"]')?.textContent || '') === '1/8 src';`));

    // Resize pulseId to 3x2 on wide tier.
    await trustedClick(`.vw-tile[data-instance-id="${pulseId}"] [data-action="move-resize"]`);
    await waitFor(`Boolean(document.querySelector('[data-part="views-move-dialog"][open]'))`, 'move dialog');
    await pickSelect('[data-part="move-col-span"]', '3');
    await pickSelect('[data-part="move-row-span"]', '2');
    await trustedClick('[data-action="apply-move"]');
    await waitFor(`document.querySelector('.vw-tile[data-instance-id="${pulseId}"]')?.dataset.colSpan === '3' && document.querySelector('.vw-tile[data-instance-id="${pulseId}"]')?.dataset.rowSpan === '2'`, 'wide 3x2');

    const wideOrderBefore = await ev<string[]>(`return [...document.querySelectorAll('.vw-tile')].map((e) => e.dataset.instanceId);`);
    assert.equal(wideOrderBefore[0], pulseId);

    // Switch to mobile 375x812: reorder second tile above first, resize pulseId to 1x3.
    await setViewport(375, 812, true);
    await waitFor(`document.querySelector('[data-part="views-dashboard"]')?.dataset.tier === 'mobile'`, 'mobile tier');
    const secondId = wideOrderBefore[1]!;
    await trustedClick(`.vw-tile[data-instance-id="${secondId}"] [data-action="move-up"]`);
    await waitFor(`document.querySelectorAll('.vw-tile')[0]?.dataset.instanceId === ${JSON.stringify(secondId)}`, 'mobile reordered');

    await trustedClick(`.vw-tile[data-instance-id="${pulseId}"] [data-action="move-resize"]`);
    await waitFor(`Boolean(document.querySelector('[data-part="views-move-dialog"][open]'))`, 'mobile move dialog');
    await pickSelect('[data-part="move-col-span"]', '1');
    await pickSelect('[data-part="move-row-span"]', '3');
    await trustedClick('[data-action="apply-move"]');
    await waitFor(`document.querySelector('.vw-tile[data-instance-id="${pulseId}"]')?.dataset.rowSpan === '3'`, 'mobile 1x3');

    // Return to wide 1440x900: desktop order and 3x2 span must be untouched!
    await setViewport(1440, 900, false);
    await waitFor(`document.querySelector('[data-part="views-dashboard"]')?.dataset.tier === 'wide'`, 'back to wide');
    const wideOrderAfter = await ev<string[]>(`return [...document.querySelectorAll('.vw-tile')].map((e) => e.dataset.instanceId);`);
    assert.deepEqual(wideOrderAfter, wideOrderBefore, 'mobile reorder must not clobber wide order');
    const wideSpan = await ev<{ c: string; r: string }>(`
      const t = document.querySelector('.vw-tile[data-instance-id="${pulseId}"]');
      return { c: t?.dataset.colSpan || '', r: t?.dataset.rowSpan || '' };
    `);
    assert.deepEqual(wideSpan, { c: '3', r: '2' }, 'mobile resize must not clobber wide span');

    // Open docA -> Configure tab -> edit title, param, filter_state -> verify docB untouched.
    await trustedClick(`.vw-tile[data-instance-id="${docA}"] [data-action="open-tile"]`);
    await waitFor(`Boolean(document.querySelector('[data-widget="views.host"] [data-part="host-tabs"]'))`, 'host tabs');
    await clickTab('[data-part="host-tabs"]', 'Configure');
    await waitFor(`Boolean(document.querySelector('[data-part="inst-title"]'))`, 'configure form');
    await setInputValue('[data-part="inst-title"]', 'Doc A Custom');
    await pickSelect('[data-part="param-lane"]', 'todo');
    await setInputValue('[data-part="param-cap"]', '25');
    await setInputValue('[data-part="inst-filters"]', '{"priority":1}');
    await trustedClick('[data-action="save-instance"]');
    await waitFor(`(() => { const t = document.querySelector('.vw-tile[data-instance-id="${docA}"]'); return (t?.querySelector('.vw-tile-title')?.textContent || '') === 'Doc A Custom' && !t?.hasAttribute('data-commit-state'); })()`, 'docA renamed and committed');

    const afterCfg = (await apiJson('GET', '/api/views/instances'))['instances'] as Array<{ instance: Record<string, unknown> }>;
    const recA = afterCfg.find((r) => r.instance['id'] === docA)!.instance;
    const recB = afterCfg.find((r) => r.instance['id'] === docB)!.instance;
    assert.deepEqual(recA['param_values'], { lane: 'todo', cap: 25 });
    assert.deepEqual(recA['filter_state'], { priority: 1 });
    assert.equal(recB['title_override'], undefined);
    assert.deepEqual(recB['filter_state'], {});

    // Inspect tab: edit class spec -> v2, revert to v1 (as v3), fork class (rebinding docA).
    const beforeEdit = await apiJson('GET', '/api/views/classes/vc_doc-card');
    const v1Sha = ((beforeEdit['record'] as Record<string, unknown>)['class'] as Record<string, unknown>)['spec_sha256'];
    await clickTab('[data-part="host-tabs"]', 'Inspect');
    await waitFor(`Boolean(document.querySelector('[data-action="edit-class"]')) && (document.querySelector('[data-part="host-inspect"]')?.textContent || '').includes('Revisions (1)')`, 'inspect tab settled');
    assert.deepEqual(
      await ev<{ edit: string | null; fork: string | null; del: string | null; hasViewId: boolean; hasClassId: boolean }>(`
        const p = document.querySelector('[data-part="host-inspect"]');
        const dts = [...(p?.querySelectorAll('dt') ?? [])].map((d) => (d.textContent || '').trim());
        return {
          edit: p?.querySelector('[data-action="edit-class"]')?.getAttribute('aria-label') ?? null,
          fork: p?.querySelector('[data-action="fork-class"]')?.getAttribute('aria-label') ?? null,
          del: p?.querySelector('[data-action="delete-class"]')?.getAttribute('aria-label') ?? null,
          hasViewId: dts.includes('View ID'),
          hasClassId: dts.includes('Class ID'),
        };
      `),
      { edit: 'Edit view', fork: 'Fork view', del: 'Delete view', hasViewId: true, hasClassId: false },
      'inspect pane uses view terminology',
    );
    await trustedClick('[data-action="edit-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'edit dialog');
    assert.deepEqual(
      await ev<{ title: string; hasPrompt: boolean; hasAdv: boolean; specVisible: boolean }>(`
        const dlg = document.querySelector('[data-part="views-editor-dialog"]');
        const r = dlg?.querySelector('[data-part="class-spec"]')?.getBoundingClientRect();
        return {
          title: dlg?.querySelector('.imp-dialog-title')?.textContent?.trim() || '',
          hasPrompt: Boolean(dlg?.querySelector('[data-part="class-prompt"]')),
          hasAdv: Boolean(dlg?.querySelector('[data-part="class-advanced"]')),
          specVisible: Boolean(r && r.width > 0 && r.height > 0),
        };
      `),
      { title: 'Edit Doc Card', hasPrompt: false, hasAdv: false, specVisible: true },
      'edit mode keeps Edit <title> and manual spec fields directly visible without create prompt',
    );
    const curSpec = await ev<string>(`return document.querySelector('[data-part="class-spec"] textarea')?.value || '';`);
    await setInputValue('[data-part="class-spec"]', curSpec.replace('Declarative Doc Ready', 'Declarative Doc v2'));
    await setInputValue('[data-part="class-summary"]', 'Bump banner copy');
    await trustedClick('[data-action="save-class"]');
    await waitFor(`(() => { const t = document.querySelector('[data-part="host-inspect"]')?.textContent || ''; return !document.querySelector('[data-part="views-editor-dialog"]') && t.includes('v2 · LKG v2') && t.includes('Revisions (2)') && Boolean(document.querySelector('[data-action="revert-class"]')); })()`, 'class updated to v2');
    const afterV2 = await apiJson('GET', '/api/views/classes/vc_doc-card');
    assert.notEqual(((afterV2['record'] as Record<string, unknown>)['class'] as Record<string, unknown>)['spec_sha256'], v1Sha);

    await trustedClick('[data-action="revert-class"]');
    await waitFor(`(() => { const t = document.querySelector('[data-part="host-inspect"]')?.textContent || ''; return t.includes('v3 · LKG v3') && t.includes('Revisions (3)'); })()`, 'reverted to v1 as v3');
    const reverted = await apiJson('GET', '/api/views/classes/vc_doc-card');
    assert.equal(((reverted['record'] as Record<string, unknown>)['class'] as Record<string, unknown>)['spec_sha256'], v1Sha);

    await trustedClick('[data-action="fork-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-fork-dialog"][open]'))`, 'fork dialog');
    assert.deepEqual(
      await ev<{ title: string; desc: string; cta: string; ov: number }>(`
        const dlg = document.querySelector('[data-part="views-fork-dialog"]');
        const de = document.documentElement;
        return {
          title: dlg?.querySelector('.imp-dialog-title')?.textContent?.trim() || '',
          desc: dlg?.querySelector('.imp-dialog-desc')?.textContent?.trim() || '',
          cta: dlg?.querySelector('[data-action="confirm-fork"]')?.textContent?.trim() || '',
          ov: Math.max(0, de.scrollWidth - de.clientWidth),
        };
      `),
      { title: 'Fork Doc Card', desc: 'Create a v1 view from doc-card.', cta: 'Fork view', ov: 0 },
      'fork dialog uses view terminology with 0px overflow at 1440x900',
    );
    await setViewport(443, 862, true);
    assert.equal(
      await ev<number>(`await new Promise((r) => requestAnimationFrame(r)); return Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth);`),
      0,
      'fork dialog 0px overflow at 443x862',
    );
    await setViewport(1440, 900, false);
    await setInputValue('[data-part="fork-slug"]', 'doc-fork');
    await trustedClick('[data-action="confirm-fork"]');
    await waitFor(`!document.querySelector('[data-part="views-fork-dialog"]')`, 'fork dialog closed');
    const forked = await apiRaw(srv.baseUrl, 'GET', '/api/views/classes/vc_doc-fork');
    assert.equal(forked.status, 200);
  });

  it('4. soft-closes instance with Undo and runs 3-phase <imp-confirm-gate> class deletion', async () => {
    const insts = (await apiJson('GET', '/api/views/instances'))['instances'] as Array<{ instance: { id: string; class_id: string } }>;
    const docB = insts.find((r) => r.instance.class_id === 'vc_doc-card')!.instance.id;
    const tasksBefore = await countSharedTasks();
    assert.equal(tasksBefore, 2);

    // Close detail pane if open, then soft-close docB and Undo.
    if (await ev<boolean>(`return Boolean(new URLSearchParams(location.search).get('view_id'));`)) {
      await trustedClick('[data-widget="views.host"] [data-action="close-detail"]');
      await waitFor(`!new URLSearchParams(location.search).get('view_id')`, 'detail closed');
    }
    await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
    await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="${docB}"]'))`, 'docB tile');
    await trustedClick(`.vw-tile[data-instance-id="${docB}"] [data-action="remove-tile"]`);
    await waitFor(`!document.querySelector('.vw-tile[data-instance-id="${docB}"]') && !document.querySelector('[data-part="undo-banner"]')?.hidden`, 'docB soft-closed');
    assert.equal((await apiRaw(srv.baseUrl, 'GET', '/api/views/classes/vc_doc-card')).status, 200, 'class untouched');
    assert.equal(await countSharedTasks(), 2, 'shared tasks untouched');

    await trustedClick('[data-action="undo-remove-instance"]');
    await waitFor(`(() => { const t = document.querySelector('.vw-tile[data-instance-id="${docB}"]'); return Boolean(t) && !t.hasAttribute('data-commit-state'); })()`, 'docB restored and committed');

    // 3-phase delete #1: vc_doc-card (1 live instance) -> block_if_active -> detach_snapshot + trash_then_purge.
    await clickTab('[data-part="catalog-tabs"]', 'Catalog');
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_doc-card"] [data-action="delete-class"]'))`, 'doc-card delete btn');
    await trustedClick('[data-class-id="vc_doc-card"] [data-action="delete-class"]');
    await waitFor(`(document.querySelector('[data-part="delete-blocked-note"]')?.textContent || '').includes('E_VIEW_CLASS_IN_USE')`, 'block_if_active notice');
    assert.equal(
      await ev<string>(`return document.querySelector('[data-part="views-delete-dialog"] .imp-dialog-title')?.textContent?.trim() || '';`),
      'Delete view · Doc Card',
    );
    const impactText = await ev<string>(`return document.querySelector('[data-part="delete-impact"]')?.textContent || '';`);
    assert.match(impactText, /Shared reads \(untouched\)/);
    assert.match(impactText, /nodes \(task\)/);
    assert.equal(await ev<boolean>(`return document.querySelector('[data-part="delete-confirm-gate"]')?.hidden === true;`), true);

    await pickSelect('[data-part="delete-instance-policy"]', 'detach_snapshot');
    await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open) && !document.querySelector('[data-action="refresh-delete-plan"]')?.hasAttribute('disabled'); })()`, 'detach_snapshot plan settled');
    await pickSelect('[data-part="delete-data-policy"]', 'trash_then_purge');
    await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open && !g.guarded); })()`, 'confirm gate armed');
    assert.deepEqual(
      await ev<{ title: string; confirmLabel: string }>(`
        const g = document.querySelector('[data-part="delete-confirm-gate"]');
        return { title: g?.title || '', confirmLabel: g?.confirmLabel || '' };
      `),
      { title: "Delete view 'Doc Card'", confirmLabel: 'Delete view' },
      'delete confirm gate uses view terminology',
    );

    // Synthetic click must be rejected by requireTrusted.
    await ev(`document.querySelector('[data-part="delete-confirm-gate"] [data-part="confirm"]')?.click();`);
    await new Promise((r) => setTimeout(r, 200));
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="views-delete-dialog"]'));`), true, 'synthetic click blocked');

    await trustedClick('[data-part="delete-confirm-gate"] [data-part="confirm"]');
    await waitFor(`!document.querySelector('[data-part="views-delete-dialog"]')`, 'delete dialog closed');
    await waitFor(`!document.querySelector('[data-class-id="vc_doc-card"]')`, 'doc-card removed from active list');
    const docAfter = await apiJson('GET', '/api/views/classes/vc_doc-card');
    assert.equal(((docAfter['record'] as Record<string, unknown>)['class'] as Record<string, unknown>)['lifecycle'], 'trashed');

    // Detached instance stays visible as frozen snapshot on dashboard.
    await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
    await waitFor(`(document.querySelector('.vw-tile[data-instance-id="${docB}"] [data-part="tile-sources"]')?.textContent || '') === 'snapshot'`, 'detached snapshot badge');

    // 3-phase delete #2: vc_doc-fork (1 rebound live instance) -> cascade_remove + purge_now (typed slug).
    await clickTab('[data-part="catalog-tabs"]', 'Catalog');
    await trustedClick('[data-class-id="vc_doc-fork"] [data-action="delete-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-delete-dialog"][open]')) && (document.querySelector('[data-part="delete-blocked-note"]')?.textContent || '').includes('E_VIEW_CLASS_IN_USE') && !document.querySelector('[data-action="refresh-delete-plan"]')?.hasAttribute('disabled')`, 'fork delete dialog plan settled');
    await pickSelect('[data-part="delete-instance-policy"]', 'cascade_remove');
    await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open) && !document.querySelector('[data-action="refresh-delete-plan"]')?.hasAttribute('disabled'); })()`, 'cascade_remove plan settled');
    await pickSelect('[data-part="delete-data-policy"]', 'purge_now');
    await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open && !g.guarded && g.requireMatch === 'doc-fork'); })()`, 'purge_now match gate');
    await setInputValue('[data-part="delete-confirm-gate"] [data-part="match-input"]', 'doc-fork');
    await trustedClick('[data-part="delete-confirm-gate"] [data-part="confirm"]');
    await waitFor(`!document.querySelector('[data-part="views-delete-dialog"]')`, 'fork delete closed');
    assert.equal(await countSharedTasks(), 2, 'shared tasks untouched after purge_now');
  });

  it('5. hydrates offline from IDB, fails closed with E_OFFLINE_ONE_WAY, and shows offline card on cold frame', async () => {
    // Open task-pulse so its compiled imp.view@1 is mounted and cached in IDB.
    await trustedClick('[data-class-id="vc_task-pulse"] [data-action="select-class"]');
    await waitFor(`Boolean(document.querySelector('[data-widget="views.host"] imp-kpi'))`, 'task-pulse mounted');
    await waitFor(`Boolean(globalThis[Symbol.for('imp.offlineCache.v1')]?.peekPage?.('snap:views_catalog', { allowStale: true }))`, 'IDB snap:views_catalog populated');
    await new Promise((r) => setTimeout(r, 250));

    // Open delete dialog on unused sse-note while online, then drop offline and attempt confirm.
    await trustedClick('[data-class-id="vc_sse-note"] [data-action="delete-class"]');
    await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open && !g.guarded); })()`, 'sse-note gate armed');

    allowNetworkErrors = true;
    let injId: unknown;
    try {
      const reqStart = requests.length;
      await cdp.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
      await ev(`window.dispatchEvent(new Event('offline'));`);
      await waitFor(`!document.querySelector('[data-part="delete-offline-note"]')?.hidden`, 'delete offline note');
      assert.match(
        await ev<string>(`return document.querySelector('[data-part="delete-offline-note"]')?.textContent || '';`),
        /View deletion is blocked while offline\./,
      );
      await trustedClick('[data-part="delete-confirm-gate"] [data-part="confirm"]');
      await waitFor(`(document.querySelector('[data-part="delete-confirm-gate"] .imp-cg-error')?.textContent || '').includes('E_OFFLINE_ONE_WAY')`, 'E_OFFLINE_ONE_WAY on confirm');
      const delReqs = requests.slice(reqStart).filter((r) => r.pathname.includes('/delete'));
      assert.equal(delReqs.length, 0, 'zero delete requests while offline');
      await trustedClick('[data-action="cancel-delete"]');
      await waitFor(`!document.querySelector('[data-part="views-delete-dialog"]')`, 'delete dialog dismissed');

      // Catalog offline banner, disabled delete buttons, and non-blanking stale KPI cue.
      await waitFor(`(document.querySelector('[data-part="offline-banner"]')?.textContent || '').includes('E_OFFLINE_ONE_WAY')`, 'offline banner');
      assert.equal(await ev<boolean>(`return document.querySelector('[data-class-id="vc_sse-note"] [data-action="delete-class"]')?.hasAttribute('disabled') === true;`), true);
      const kpiDiag = await ev<Record<string, unknown>>(`
        const s = document.querySelector('[data-widget="views.host"] [data-part="view-surface"]');
        const k = document.querySelector('[data-widget="views.host"] imp-kpi');
        return { hasKpi: Boolean(k), comp: k?.getAttribute('completeness') || '', state: s?.dataset.state, off: s?.dataset.offline, onLine: navigator.onLine };
      `);
      assert.equal(kpiDiag['comp'], 'stale', `expected stale KPI cue: ${JSON.stringify(kpiDiag)}`);

      // Cold offline imp.frame@1 renders <imp-state-card kind="offline"> with 0 /api/frame calls.
      const frameReqStart = requests.length;
      await trustedClick('[data-class-id="vc_frame-demo"] [data-action="select-class"]');
      await waitFor(`Boolean(document.querySelector('[data-widget="views.host"] [data-part="view-surface"] imp-state-card[kind="offline"]'))`, 'cold offline frame state card');
      assert.equal(requests.slice(frameReqStart).filter((r) => r.pathname.startsWith('/api/frame')).length, 0);

      // Cross-reload IDB hydration: unload old page first so its reconnect handler cannot fire,
      // then block /api/views/* and report navigator.onLine = false on a fresh document.
      await cdp.send('Page.navigate', { url: 'about:blank' });
      await waitFor(`location.href === 'about:blank'`, 'unloaded to about:blank');
      await cdp.send('Network.setBlockedURLs', { urls: ['*/api/views/*'] });
      const inj = await cdp.send('Page.addScriptToEvaluateOnNewDocument', {
        source: `Object.defineProperty(Navigator.prototype, 'onLine', { configurable: true, get: () => false });`,
      });
      injId = inj['identifier'];
      await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      const reloadStart = requests.length;
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&view_id=vc_task-pulse` });
      await waitFor(`Boolean(document.querySelector('[data-class-id="vc_task-pulse"]'))`, 'catalog hydrated from IDB');
      await waitFor(`Boolean(document.querySelector('[data-widget="views.host"] imp-kpi'))`, 'compiled imp.view@1 hydrated from IDB');
      const reloadViewsReqs = requests.slice(reloadStart).filter((r) => r.pathname.startsWith('/api/views/')).map((r) => `${r.method} ${r.pathname}`);
      assert.deepEqual(reloadViewsReqs, [], 'zero /api/views calls during offline IDB reload');
    } finally {
      if (injId !== undefined) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: injId }).catch(() => ({}));
      await cdp.send('Network.setBlockedURLs', { urls: [] }).catch(() => ({}));
      await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 }).catch(() => ({}));
      allowNetworkErrors = false;
    }
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views` });
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_task-pulse"]')) && document.querySelector('[data-part="offline-banner"]')?.hidden === true`, 'online restored');
  });

  it('6. passes 4 themes + contrast:more, 0px overflow, and >= 44px mobile touch targets (1440/443/375)', async () => {
    const checkLayout = async (label: string, requireTouch: boolean): Promise<void> => {
      const res = await ev<{ overflow: string[]; small: string[]; bg: string; fg: string }>(`
        const overflow = [];
        const de = document.documentElement;
        if (de.scrollWidth > de.clientWidth) overflow.push('html:' + de.scrollWidth + '>' + de.clientWidth);
        for (const el of document.querySelectorAll('.vw-root, .vw-scroll')) {
          const r = el.getBoundingClientRect();
          if (r.width === 0 || r.height === 0) continue;
          if (el.scrollWidth > el.clientWidth + 1) overflow.push(el.className + ':' + el.scrollWidth + '>' + el.clientWidth);
        }
        const small = [];
        if (${requireTouch}) {
          const sel = '.vw-root imp-button, .vw-root .vw-row-main, .vw-root .vw-tile-title, .vw-root imp-select [data-part="trigger"], .vw-root imp-input [data-part="control"], .vw-root imp-tabs [role="tab"]';
          for (const el of document.querySelectorAll(sel)) {
            if (el.closest('[hidden]')) continue;
            const cs = getComputedStyle(el);
            if (cs.display === 'none' || cs.visibility === 'hidden') continue;
            const r = el.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (r.height < 43.5 || r.width < 43.5) {
              small.push((el.dataset.action || el.dataset.part || el.className || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
            }
          }
        }
        const root = document.querySelector('.vw-root');
        const rcs = root ? getComputedStyle(root) : null;
        return { overflow, small, bg: rcs?.backgroundColor || '', fg: rcs?.color || '' };
      `);
      assert.deepEqual(res.overflow, [], `overflow at ${label}`);
      assert.deepEqual(res.small, [], `touch targets < 44px at ${label}`);
      assert.ok(res.bg && res.fg && res.bg !== res.fg, `theme colors invalid at ${label}: ${res.bg}/${res.fg}`);
    };

    const themes = ['default', 'warm-paper', 'terminal', 'terminal-one-dark'];
    if (await ev<boolean>(`return Boolean(new URLSearchParams(location.search).get('view_id'));`)) {
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views` });
      await waitFor(`Boolean(document.querySelector('[data-widget="views.catalog"] [data-part="catalog-tabs"]'))`, 'catalog ready for layout matrix');
    }
    for (const [w, h, mobile] of [[1440, 900, false], [443, 862, true], [375, 812, true]] as const) {
      await setViewport(w, h, mobile);
      await clickTab('[data-part="catalog-tabs"]', 'Catalog');
      for (const theme of themes) {
        for (const contrast of ['normal', 'more']) {
          await ev(`
            document.documentElement.dataset.theme = ${JSON.stringify(theme)};
            document.documentElement.dataset.contrast = ${JSON.stringify(contrast)};
            await new Promise((r) => requestAnimationFrame(r));
          `);
          await checkLayout(`catalog ${w}x${h} ${theme}/${contrast}`, mobile);
        }
      }
      await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
      await waitFor(`document.querySelectorAll('.vw-tile').length >= 1`, `dashboard tiles ${w}x${h}`);
      await checkLayout(`dashboard ${w}x${h}`, mobile);
    }

    // Primary nav geometry, badge clipping, roving tabindex, VK hide, and tab/back switching.
    await ev(`
      document.documentElement.dataset.theme = 'default';
      document.documentElement.dataset.contrast = 'normal';
      document.getElementById('views')?.dispatchEvent(new CustomEvent('imp-workbench-view-unread', {
        bubbles: true,
        detail: { view: 'chat', count: 120, mentions: 3 },
      }));
      await new Promise((r) => requestAnimationFrame(r));
    `);
    const auditNav = async (label: string, opts: { mobile: boolean; expectExpanded?: boolean; expectSlots: readonly string[] }): Promise<void> => {
      const res = await ev<{
        slots: string[];
        orientation: string;
        docOv: number;
        navOv: number;
        small: string[];
        clipped: string[];
        viewsLabel: string;
        viewsLabelVis: boolean;
        viewsActive: string | null;
        viewsCurrent: string | null;
        roving: {
          fromAgents: string;
          fromViews: string;
          fromQuota: string;
          backToQuota: string;
          backToViews: string;
          toAgents: string;
          openPopovers: number;
          tabStops: string[];
        };
      }>(`
        const nav = document.querySelector('[data-widget="workbench.nav"]');
        const nr = nav.getBoundingClientRect();
        const btns = [...nav.querySelectorAll('button[data-slot-id]')].filter((b) => !b.hidden && getComputedStyle(b).display !== 'none');
        const small = [];
        const clipped = [];
        for (const b of btns) {
          const r = b.getBoundingClientRect();
          const id = b.dataset.slotId || '';
          if (${opts.mobile} && (r.width < 44 || r.height < 44)) {
            small.push(id + ':' + r.width.toFixed(2) + 'x' + r.height.toFixed(2));
          }
          if (r.left < nr.left - 0.5 || r.right > nr.right + 0.5 || r.left < -0.5 || r.right > window.innerWidth + 0.5) {
            clipped.push(id + ':btn');
          }
          const icon = b.querySelector('.imp-wb-icon-wrap, imp-icon, svg');
          if (icon) {
            const ir = icon.getBoundingClientRect();
            if (ir.width > 0 && (ir.left < r.left - 0.5 || ir.right > r.right + 0.5 || ir.top < r.top - 0.5 || ir.bottom > r.bottom + 0.5)) {
              clipped.push(id + ':icon');
            }
          }
          for (const bd of b.querySelectorAll('imp-badge:not([hidden]), .imp-wb-slot-pip:not([hidden])')) {
            const br = bd.getBoundingClientRect();
            if (br.width === 0 || br.height === 0) continue;
            if (br.left < nr.left - 0.5 || br.right > nr.right + 0.5 || br.top < -0.5 || br.bottom > window.innerHeight + 0.5) {
              clipped.push(id + ':badge');
            }
          }
        }
        const vb = nav.querySelector('button[data-slot-id="views"]');
        const vlb = vb?.querySelector('[data-part="nav-label"]');
        const vlbVis = Boolean(vlb && getComputedStyle(vlb).display !== 'none' && vlb.getBoundingClientRect().width > 0);
        if (vlbVis && vb && vlb.getBoundingClientRect().right > vb.getBoundingClientRect().right + 0.5) {
          clipped.push('views:label');
        }
        const vertical = nav.dataset.orientation === 'vertical';
        const nextKey = vertical ? 'ArrowDown' : 'ArrowRight';
        const prevKey = vertical ? 'ArrowUp' : 'ArrowLeft';
        let openPopovers = 0;
        const press = (key) => {
          document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
          openPopovers += nav.querySelectorAll('imp-popover[open]').length;
          return document.activeElement?.dataset?.slotId || '';
        };
        nav.querySelector('button[data-slot-id="agents"]').focus();
        const fromAgents = press(nextKey);
        const tabStops = btns.filter((b) => b.getAttribute('tabindex') === '0').map((b) => b.dataset.slotId || '');
        const fromViews = press(nextKey);
        const fromQuota = press(nextKey);
        const backToQuota = press(prevKey);
        const backToViews = press(prevKey);
        const toAgents = press(prevKey);
        return {
          slots: btns.map((b) => b.dataset.slotId || ''),
          orientation: nav.dataset.orientation || '',
          docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          navOv: nav.scrollWidth - nav.clientWidth,
          small,
          clipped,
          viewsLabel: (vlb?.textContent || '').trim(),
          viewsLabelVis: vlbVis,
          viewsActive: vb?.dataset.active ?? null,
          viewsCurrent: vb?.getAttribute('aria-current') ?? null,
          roving: { fromAgents, fromViews, fromQuota, backToQuota, backToViews, toAgents, openPopovers, tabStops },
        };
      `);
      assert.deepEqual(res.slots, opts.expectSlots, `${label}: nav slot order`);
      assert.equal(res.orientation, opts.mobile ? 'horizontal' : 'vertical', `${label}: orientation`);
      assert.equal(res.docOv, 0, `${label}: doc overflow ${res.docOv}px`);
      assert.ok(res.navOv <= 0, `${label}: nav overflow ${res.navOv}px`);
      assert.deepEqual(res.small, [], `${label}: nav targets < 44px`);
      assert.deepEqual(res.clipped, [], `${label}: clipped nav items`);
      assert.equal(res.viewsActive, 'true', `${label}: views data-active`);
      assert.equal(res.viewsCurrent, 'page', `${label}: views aria-current`);
      if (opts.expectExpanded !== undefined) {
        assert.equal(res.viewsLabelVis, opts.expectExpanded, `${label}: views label visibility`);
        if (opts.expectExpanded) assert.equal(res.viewsLabel, 'Views', `${label}: views label text`);
      } else {
        assert.equal(res.viewsLabelVis, false, `${label}: mobile nav stays icon-only`);
      }
      const viewsIdx = opts.expectSlots.indexOf('views');
      const afterViews = opts.expectSlots[(viewsIdx + 1) % opts.expectSlots.length]!;
      const afterNext = opts.expectSlots[(viewsIdx + 2) % opts.expectSlots.length]!;
      assert.deepEqual(
        res.roving,
        {
          fromAgents: 'views',
          fromViews: afterViews,
          fromQuota: afterNext,
          backToQuota: afterViews,
          backToViews: 'views',
          toAgents: 'agents',
          openPopovers: 0,
          tabStops: ['views'],
        },
        `${label}: roving tabindex`,
      );
    };

    const allSlots = ['chat', 'brief', 'tasks', 'agents', 'views', 'quota', 'settings'] as const;
    const mobileSlots = allSlots.slice(0, 7);
    await ev(`
      window.__impWorkbench.nav.reset({ silent: true });
      for (const id of ['tasks', 'agents', 'quota']) window.__impWorkbench.nav.setPinned(id, true, { silent: true });
      window.__impWorkbench.nav.setPinned('views', true, { index: 4, silent: true });
    `);
    for (const [w, h] of [[375, 812], [443, 862]] as const) {
      await setViewport(w, h, true);
      await auditNav(`bottom ${w}x${h}`, { mobile: true, expectSlots: mobileSlots });
      assert.equal(
        await ev<boolean>(`
          const b = document.getElementById('imp-wb-btn-back');
          const tb = document.getElementById('pane-topbar');
          const crumb = tb?.querySelector('nav[aria-label="Breadcrumb"]');
          return Boolean(b && tb?.contains(b) && crumb && b.getBoundingClientRect().right <= crumb.getBoundingClientRect().left + 0.5 && !document.querySelector('[data-widget="workbench.nav"] [data-slot-id="back"]'));
        `),
        true,
        `bottom ${w}x${h}: Back lives in #pane-topbar inline-start of breadcrumb, not in nav`,
      );
      const vk = await ev<{ kbHidden: string | null; display: string; viewsInert: boolean; restored: string | null }>(`
        const r = document.documentElement;
        const nav = document.querySelector('[data-widget="workbench.nav"]');
        const vb = nav.querySelector('button[data-slot-id="views"]');
        r.style.setProperty('--imp-inset-kb', '280px');
        window.dispatchEvent(new Event('resize'));
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        const snap = { kbHidden: nav.dataset.kbHidden ?? null, display: getComputedStyle(nav).display, viewsInert: Boolean(vb?.inert) };
        r.style.removeProperty('--imp-inset-kb');
        window.dispatchEvent(new Event('resize'));
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        return { ...snap, restored: nav.dataset.kbHidden ?? null };
      `);
      assert.deepEqual(vk, { kbHidden: 'true', display: 'none', viewsInert: true, restored: 'false' }, `VK hide at ${w}x${h}`);
    }

    // Tap Chat -> tap Views -> open detail -> Back unwinds detail -> Back returns to Chat -> tap Views (443x862).
    await trustedClick('[data-widget="workbench.nav"] button[data-slot-id="chat"]');
    await waitFor(`window.__impWorkbench.view.peek() === 'chat'`, 'switched to chat tab');
    assert.equal(
      await ev<string | null>(`return document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="views"]')?.getAttribute('aria-current') ?? null;`),
      null,
    );
    await trustedClick('[data-widget="workbench.nav"] button[data-slot-id="views"]');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'views'`, 'tapped views tab');
    await clickTab('[data-part="catalog-tabs"]', 'Catalog');
    await trustedClick('[data-class-id="vc_task-pulse"] [data-action="select-class"]');
    await waitFor(`new URLSearchParams(location.search).get('view_id') === 'vc_task-pulse' && document.getElementById('imp-wb-btn-back')?.disabled === false`, 'detail open with back enabled');
    await auditNav('bottom 443x862 (sub-route, back enabled)', { mobile: true, expectSlots: mobileSlots });
    await trustedClick('#imp-wb-btn-back');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'views' && !new URLSearchParams(location.search).get('view_id')`, 'back unwound view_id');
    await trustedClick('#imp-wb-btn-back');
    await waitFor(`window.__impWorkbench.view.peek() === 'chat'`, 'back returned to chat');
    await trustedClick('[data-widget="workbench.nav"] button[data-slot-id="views"]');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'views'`, 'returned to views via tab');

    // Collapsed and expanded vertical side rail at 1024x768 and 1440x900.
    for (const [w, h] of [[1024, 768], [1440, 900]] as const) {
      await setViewport(w, h, false);
      for (const expanded of [false, true] as const) {
        await ev(`
          await window.__impWorkbench.dispatcher.dispatch('workbench.nav.toggle_rail', { expanded: ${expanded} });
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        `);
        await auditNav(`rail ${w}x${h} expanded=${expanded}`, { mobile: false, expectExpanded: expanded, expectSlots: allSlots });
      }
    }
    await ev(`window.__impWorkbench.nav.reset({ silent: true });`);

    assert.deepEqual(pageErrors, [], 'zero page errors');
    assert.deepEqual(consoleErrors, [], 'zero console errors');
    assert.deepEqual(httpErrors, [], 'zero HTTP >= 400 errors');
  });

  it('7. cleanly omits views and returns 404 E_PLUGIN_DISABLED when packages/views is disabled', async () => {
    const offSrv = await startServer(SERVER_BIN!, false);
    try {
      const mvp = await apiRaw(offSrv.baseUrl, 'GET', '/api/mvp/plugins');
      assert.equal(mvp.status, 200);
      const plugins = ((mvp.json?.['enabled'] as Array<Record<string, unknown>>) ?? []);
      assert.ok(plugins.length > 0, 'expected other enabled plugins in /api/mvp/plugins');
      assert.equal(plugins.some((p) => p['name'] === 'views'), false, 'views omitted from /api/mvp/plugins enabled');
      const disabled = ((mvp.json?.['disabled'] as string[]) ?? []);
      assert.ok(disabled.includes('views'), `expected views in disabled: ${JSON.stringify(disabled)}`);
      const allPages = plugins.flatMap((p) => ((p['pages'] as Array<Record<string, unknown>>) ?? []));
      assert.equal(allPages.some((pg) => pg['id'] === 'views' || String(pg['id'] ?? '').startsWith('v_')), false, 'views & v_* pages omitted');

      const cls = await apiRaw(offSrv.baseUrl, 'GET', '/api/views/classes');
      assert.equal(cls.status, 404);
      assert.equal(cls.json?.['code'], 'E_PLUGIN_DISABLED');
      const ren = await apiRaw(offSrv.baseUrl, 'GET', '/api/views/render?class_id=vc_x');
      assert.equal(ren.status, 404);

      // Graceful fallback: live ui_construct still succeeds and saves widget JSON without graduating.
      const fbSpec = {
        v: 1, id: 'fallback-ops', title: 'Fallback Ops', layout: 'stack',
        sources: { items: { read: { Nodes: { tags: ['task'], limit: 10 } } } },
        capabilities: ['store.read:nodes'],
        atoms: [{ id: 'k', kind: 'metric_chip', source: 'items', label: 'Tasks', agg: 'count', unit: 'tasks', explain: 'Count', empty_label: '0' }],
      };
      const fb = await apiRaw(offSrv.baseUrl, 'POST', '/api/ui/construct', {
        session_id: 'sess-off-1', stage: 'live', title: 'Fallback Ops', view_spec: fbSpec,
      });
      assert.equal(fb.status, 200, `disabled ui_construct fallback: ${fb.text}`);
      assert.equal(fb.json?.['graduated_view'], undefined);
      const fbPath = fb.json?.['saved_path'] as string | undefined;
      assert.ok(fbPath && existsSync(fbPath), `expected fallback saved_path: ${fb.text}`);
      const fbClasses = await apiRaw(offSrv.baseUrl, 'POST', '/api/read', { Nodes: { tags: ['view_class'], any_tags: [], exclude_tags: [], limit: 10 } });
      assert.equal(fbClasses.status, 200);
      const fbParsed = JSON.parse(fbClasses.text) as Record<string, unknown> | unknown[];
      const fbNodes = Array.isArray(fbParsed) ? fbParsed : ((fbParsed['Nodes'] ?? fbParsed['nodes'] ?? fbParsed['items']) as unknown[]);
      assert.equal(fbNodes.length, 0, 'zero view_class nodes when views is disabled');

      const pBefore = pageErrors.length;
      const cBefore = consoleErrors.length;
      const hBefore = httpErrors.length;
      await setViewport(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${offSrv.baseUrl}/?view=views` });
      await waitFor(`Boolean(document.querySelector('imp-shell') && document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="settings"]'))`, 'workbench booted with views disabled');
      await new Promise((r) => setTimeout(r, 400));
      const state = await ev<{ hasViewsWidget: boolean; hasViewsNav: boolean; viewParam: string | null }>(`
        return {
          hasViewsWidget: Boolean(document.querySelector('[data-widget^="views."]')),
          hasViewsNav: Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="views"], #imp-wb-nav-views, [data-wb-view="views"], [data-view="views"]')),
          viewParam: new URLSearchParams(location.search).get('view'),
        };
      `);
      assert.equal(state.hasViewsWidget, false);
      assert.equal(state.hasViewsNav, false);
      assert.notEqual(state.viewParam, 'views');

      await cdp.send('Page.navigate', { url: `${offSrv.baseUrl}/?view=v_phantom` });
      await waitFor(`Boolean(document.querySelector('imp-shell'))`, 'phantom v_* route booted with views disabled');
      await new Promise((r) => setTimeout(r, 300));
      assert.notEqual(await ev<string | null>(`return new URLSearchParams(location.search).get('view');`), 'v_phantom');
      assert.deepEqual(pageErrors.slice(pBefore), []);
      assert.deepEqual(consoleErrors.slice(cBefore), []);
      assert.deepEqual(httpErrors.slice(hBefore), []);
    } finally {
      await offSrv.stop();
    }
  });
  it('8. task-353: applies 0ms optimistic soft-close & reorder with in-place toast morph and 500/409 rollback', async () => {
    await apiJson('POST', '/api/views/classes', {
      slug: 'opt-353',
      title: 'Opt 353',
      paradigm: 'imp.markdown@1',
      spec: { title: 'Opt 353', path: 'notes/brief.md', empty_label: 'Empty' },
    });
    const pBefore = pageErrors.length;
    await setViewport(1440, 900, false);
    await ev(`window.__vwOld = 1;`).catch(() => {});
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&tab=catalog` });
    await waitFor(`!window.__vwOld && location.origin === ${JSON.stringify(srv.baseUrl)} && Boolean(document.querySelector('[data-widget="views.catalog"] [data-part="catalog-tabs"]'))`, 'catalog tabs');
    const setTab = (v: string) => ev(`document.querySelector('[data-part="catalog-tabs"]').dispatchEvent(new CustomEvent('imp-change', { detail: { value: '${v}' } }));`);
    const act = (sel: string) => `document.querySelector('${sel}').click();`;
    const lastToast = `[...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1)`;
    const tileIds = `[...document.querySelectorAll('.vw-tile')].map((e) => e.dataset.instanceId)`;
    await setTab('catalog');
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_opt-353"]'))`, 'opt-353 row');
    await setTab('dashboard');
    await waitFor(`Boolean(document.querySelector('[data-part="dash-add-select"]') && document.querySelector('[data-action="dash-add-instance"]'))`, 'dashboard add controls');
    await pickSelect('[data-part="dash-add-select"]', 'vc_opt-353');
    const baseTiles = await ev<number>(`return document.querySelectorAll('.vw-tile:not([data-pending])').length;`);
    for (const n of [1, 2]) {
      await ev(act('[data-action="dash-add-instance"]'));
      await waitFor(`document.querySelectorAll('.vw-tile:not([data-pending])').length === ${baseTiles + n}`, `opt-353 ${n} placed`);
    }
    const insts = (await apiJson('GET', '/api/views/instances'))['instances'] as Array<{ instance: { id: string; class_id: string } }>;
    const [idA, idB] = insts.filter((r) => r.instance.class_id === 'vc_opt-353').map((r) => r.instance.id) as [string, string];
    await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="${idA}"]') && document.querySelector('.vw-tile[data-instance-id="${idB}"]'))`, 'opt tiles');

    const held: string[] = [];
    const nextHeld = async (): Promise<string> => {
      for (let i = 0; i < 80 && !held.length; i++) await new Promise((r) => setTimeout(r, 25));
      const id = held.shift();
      assert.ok(id, 'expected paused POST /api/views/instances/*/(delete|move)');
      return id;
    };
    const off = cdp.on('Fetch.requestPaused', (p) => {
      const req = p['request'] as { url?: string; method?: string } | undefined;
      if (req?.method === 'POST' && req.url && /\/api\/views\/instances\/[^/]+\/(delete|move)/.test(req.url)) {
        held.push(String(p['requestId']));
      } else {
        void cdp.send('Fetch.continueRequest', { requestId: p['requestId'] });
      }
    });
    const fulfill = (requestId: string, responseCode: number, body: unknown, extraHeaders: Array<{ name: string; value: string }> = []) =>
      cdp.send('Fetch.fulfillRequest', {
        requestId, responseCode,
        responseHeaders: [{ name: 'content-type', value: 'application/json' }, ...extraHeaders],
        body: Buffer.from(JSON.stringify(body)).toString('base64'),
      });
    allowNetworkErrors = true;
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/views/instances/*', requestStage: 'Request' }] });
    try {
      // 1. Reorder last tile up -> 0ms swap + info toast -> 409 rollback + warn (same node) + Needs review.
      const order0 = await ev<string[]>(`return ${tileIds};`);
      const lastId = order0.at(-1)!;
      const mv0 = await ev<{ order: string[]; tone: string; dur: number }>(`
        ${act(`.vw-tile[data-instance-id="${lastId}"] [data-action="move-up"]`)}
        const t = (window.__vwMv = ${lastToast});
        return { order: ${tileIds}, tone: t?.tone ?? '', dur: t?.duration ?? -1 };
      `);
      assert.equal(mv0.order.indexOf(lastId), order0.length - 2, 'tile moves up synchronously at 0ms');
      assert.equal(mv0.tone, 'info');
      assert.equal(mv0.dur, 0);
      await fulfill(await nextHeld(), 409, { ok: false, code: 'E_VERSION_CONFLICT', error: 'stale order' });
      await waitFor(`window.__vwMv?.tone === 'warn' && JSON.stringify(${tileIds}) === ${JSON.stringify(JSON.stringify(order0))} && Boolean(document.querySelector('.vw-tile[data-commit-state="review"]'))`, 'reorder 409 rollback');
      await waitFor(`(() => { const ob = window.__impWorkbench.state.outbox.peek(); return ob.some((e) => e.status === 'conflict') && !ob.some((e) => e.status === 'queued' || e.status === 'inflight'); })()`, 'reorder conflict parked and unsent siblings cancelled');
      await ev(`const st = window.__impWorkbench.state; for (const e of st.outbox.peek()) if (e.status === 'conflict') await st.resolveConflict(e.clientOpId, 'take-server');`);

      // 2. Soft-close idA -> 0ms hide + info toast -> 403 rollback + danger (same node); transient 500 stays queued for probe/retry.
      const rmSel = `.vw-tile[data-instance-id="${idA}"] [data-action="remove-tile"]`;
      const rm0 = await ev<{ gone: boolean; tone: string }>(`
        ${act(rmSel)}
        const t = (window.__vwRm = ${lastToast});
        return { gone: !document.querySelector('.vw-tile[data-instance-id="${idA}"]'), tone: t?.tone ?? '' };
      `);
      assert.deepEqual(rm0, { gone: true, tone: 'info' });
      await fulfill(await nextHeld(), 403, { ok: false, code: 'E_FORBIDDEN', error: 'close denied' });
      await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="${idA}"]')) && window.__vwRm?.tone === 'danger'`, 'soft-close 403 rollback');
      await ev(`const st = window.__impWorkbench.state; for (const e of st.outbox.peek()) if (e.status === 'failed') st.dismissOp(e.clientOpId);`);

      const rm500 = await ev<{ gone: boolean; tone: string }>(`
        ${act(rmSel)}
        const t = (window.__vwRm500 = ${lastToast});
        return { gone: !document.querySelector('.vw-tile[data-instance-id="${idA}"]'), tone: t?.tone ?? '' };
      `);
      assert.deepEqual(rm500, { gone: true, tone: 'info' });
      await fulfill(await nextHeld(), 500, { ok: false, error: 'close boom' }, [{ name: 'retry-after', value: '60' }]);
      await waitFor(`!document.querySelector('.vw-tile[data-instance-id="${idA}"]') && window.__vwRm500?.tone === 'neutral' && window.__vwRm500?.message === 'Removed Opt 353 (queued)' && window.__impWorkbench.state.outbox.peek().some((e) => e.status === 'queued' && e.needsProbe)`, 'soft-close 500 stays queued for probe');
      await ev(`
        const st = window.__impWorkbench.state;
        for (const e of st.outbox.peek()) {
          if (e.status !== 'queued') continue;
          for (let i = 0; i < 40; i++) {
            if ((await st.cancelQueued(e.clientOpId, { force: true, cascade: true })).ok) break;
            await new Promise((r) => setTimeout(r, 25));
          }
        }
      `);
      await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="${idA}"]')) && window.__impWorkbench.state.outbox.peek().every((e) => e.status === 'acked')`, 'cancelled queued 500 restores idA');

      // 3. Soft-close idA -> 200 morphs same toast to neutral + Undo.
      await ev(`${act(rmSel)} window.__vwOk = ${lastToast};`);
      await cdp.send('Fetch.continueRequest', { requestId: await nextHeld() });
      await waitFor(`window.__vwOk?.tone === 'neutral' && window.__vwOk?.hasAttribute('undo') && window.__vwOk?.message === 'Removed Opt 353' && !document.querySelector('.vw-tile[data-instance-id="${idA}"]') && window.__impWorkbench.state.outbox.peek().every((e) => e.status === 'acked')`, 'soft-close 200 Undo');
      assert.deepEqual(pageErrors.slice(pBefore), []);
    } finally {
      off();
      while (held.length) await cdp.send('Fetch.continueRequest', { requestId: held.shift()! }).catch(() => {});
      await cdp.send('Fetch.disable').catch(() => {});
      await waitFor(`window.__impWorkbench?.state.outbox.peek().every((e) => e.status !== 'inflight')`, 'test 8 outbox settled', 3000).catch(() => {});
      allowNetworkErrors = false;
    }
  });

  it('8b. agentic New View dialog: minimal default form, responsive/a11y/VK fit, keyboard/IME/Escape, offline, 0ms toast + 500/403 draft recovery, /api/reply, and Advanced/edit widening', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const shotDir = process.env['IMP_VW_SHOT_DIR']?.trim();
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const snap = async (name: string): Promise<void> => {
      if (!shotDir) return;
      const r = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(String(r['data']), 'base64'));
    };

    // Seed a registered user channel so active-channel routing is exercised end-to-end.
    await apiJson('POST', '/api/commit', {
      client_op_id: 'vw-seed-ch-design',
      preconditions: [],
      ops: [{
        PutNode: {
          id: 'channel:design',
          tags: ['channel', 'user_channel', 'channel:design'],
          body: { id: 'design', name: 'design', source: 'user', description: 'Design views', created_at: Date.now() },
        },
      }],
    });

    await setViewport(443, 862, true);
    await ev(`window.__vwOld8b = 1;`).catch(() => {});
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&workbench=ops` });
    await waitFor(`!window.__vwOld8b && Boolean(document.querySelector('[data-widget="views.catalog"]')) && (() => { const b = document.querySelector('[data-action="new-class"]'); return Boolean(b && getComputedStyle(b).visibility !== 'hidden' && b.getBoundingClientRect().width > 0); })()`, 'catalog ready for test 8b');

    // Track CLS while opening and inspecting the dialog (after theme settles).
    await ev(`
      document.documentElement.dataset.theme = 'terminal-one-dark';
      document.documentElement.style.colorScheme = 'dark';
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      window.__vwCls8b = 0;
      new PerformanceObserver((list) => {
        for (const e of list.getEntries()) if (!e.hadRecentInput) window.__vwCls8b += e.value;
      }).observe({ type: 'layout-shift', buffered: false });
    `);

    await trustedClick('[data-action="new-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'agentic create dialog open');
    await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);

    const init = await ev<{
      title: string; descHidden: boolean; focused: boolean; placeholder: string;
      advOpen: boolean; specRectH: number; saveHidden: boolean; createDisabled: boolean;
      primaryCount: number; iconWordBtns: string[];
    }>(`
      const dlg = document.querySelector('[data-part="views-editor-dialog"]');
      const ta = dlg.querySelector('[data-part="class-prompt"] textarea');
      const desc = dlg.querySelector('.imp-dialog-desc');
      const adv = dlg.querySelector('[data-part="class-advanced"]');
      const spec = dlg.querySelector('[data-part="class-spec"]');
      const save = dlg.querySelector('[data-action="save-class"]');
      const req = dlg.querySelector('[data-action="request-class"]');
      const btns = [...dlg.querySelectorAll('imp-button')].filter((b) => !b.hidden && b.getBoundingClientRect().width > 0);
      const iconWordBtns = btns.filter((b) => {
        const hasIcon = Boolean(b.querySelector(':scope > svg, [data-slot="leading"], [data-slot="trailing"]'));
        const hasText = Boolean((b.querySelector('.vw-btn-label')?.textContent || '').trim());
        return hasIcon && hasText;
      }).map((b) => b.textContent?.trim() || '');
      return {
        title: dlg.querySelector('.imp-dialog-title')?.textContent?.trim() || '',
        descHidden: !desc || desc.hidden || getComputedStyle(desc).display === 'none',
        focused: document.activeElement === ta,
        placeholder: ta?.placeholder || '',
        advOpen: Boolean(adv?.open),
        specRectH: spec ? spec.getBoundingClientRect().height : -1,
        saveHidden: Boolean(save?.hidden),
        createDisabled: Boolean(req?.hasAttribute('disabled')),
        primaryCount: btns.filter((b) => b.getAttribute('variant') === 'primary').length,
        iconWordBtns,
      };
    `);
    assert.equal(init.title, 'New View');
    assert.equal(init.descHidden, true, 'no verbose subtitle in create mode');
    assert.equal(init.focused, true, 'prompt textarea focused on open');
    for (const term of ['layout', 'data model', 'behaviors', 'inputs']) {
      assert.match(init.placeholder.toLowerCase(), new RegExp(term), `placeholder mentions ${term}`);
    }
    assert.equal(init.advOpen, false, 'Advanced starts collapsed');
    assert.equal(init.specRectH, 0, 'manual Spec JSON is collapsed/hidden by default');
    assert.equal(init.saveHidden, true, 'manual save-class hidden while Advanced collapsed');
    assert.equal(init.createDisabled, true, 'Create disabled when prompt empty');
    assert.equal(init.primaryCount, 1, 'single primary submit action');
    assert.deepEqual(init.iconWordBtns, [], 'zero icon+word buttons in create dialog');

    // Whitespace-only prompt stays disabled and cannot submit.
    await setInputValue('[data-part="class-prompt"]', '   \n  ');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-action="request-class"]')?.hasAttribute('disabled'));`), true);
    const replyBeforeBlank = requests.filter((r) => r.pathname === '/api/reply').length;
    await ev(`document.querySelector('[data-action="request-class"]').dispatchEvent(new CustomEvent('imp-action'));`);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'));`), true);
    assert.equal(requests.filter((r) => r.pathname === '/api/reply').length, replyBeforeBlank);
    await setInputValue('[data-part="class-prompt"]', '');

    // Responsive, LTR/RTL, dark/light, WCAG AA, >= 11px font, >= 44px coarse targets, and VK fit.
    const auditDialog = async (label: string, mobile: boolean, maxBottom?: number): Promise<void> => {
      const m = await ev<{
        docOv: number; surfOv: number; surfScrollOv: number; submitBottom: number; vh: number;
        titleLines: number; small: string[]; tinyFont: string[]; lowContrast: string[];
      }>(`
        const dlg = document.querySelector('[data-part="views-editor-dialog"]');
        const surf = dlg.querySelector('.imp-dialog-surface');
        const de = document.documentElement;
        const req = dlg.querySelector('[data-action="request-class"]');
        const title = dlg.querySelector('.imp-dialog-title');
        const tcs = getComputedStyle(title);
        const lh = parseFloat(tcs.lineHeight) || parseFloat(tcs.fontSize) * 1.3;
        const small = [];
        if (${mobile}) {
          for (const el of dlg.querySelectorAll('imp-button, .imp-dialog-close, summary, [data-part="class-prompt"] textarea')) {
            if (el.hidden || el.closest('[hidden]')) continue;
            const r = el.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (r.width < 43.5 || r.height < 43.5) small.push((el.dataset.action || el.className || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          }
        }
        const tinyFont = [];
        for (const el of dlg.querySelectorAll('.imp-dialog-title, summary, [data-part="class-prompt"] textarea, imp-button .vw-btn-label')) {
          const r = el.getBoundingClientRect();
          if (r.width === 0 || r.height === 0) continue;
          const fs = parseFloat(getComputedStyle(el).fontSize);
          if (fs < 10.9) tinyFont.push(el.tagName + ':' + fs);
        }
        const cv = document.createElement('canvas'); cv.width = cv.height = 1;
        const cx = cv.getContext('2d', { willReadFrequently: true });
        const lum = (css) => {
          cx.clearRect(0, 0, 1, 1); cx.fillStyle = css; cx.fillRect(0, 0, 1, 1);
          const [r, g, b] = cx.getImageData(0, 0, 1, 1).data;
          const lin = (v) => { const s = v / 255; return s <= 0.04045 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4); };
          return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
        };
        const cr = (a, b) => { const la = lum(a), lb = lum(b); return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05); };
        const sbg = getComputedStyle(surf).backgroundColor;
        const taHost = dlg.querySelector('[data-part="class-prompt"]');
        const ta = taHost.querySelector('textarea');
        const tbg = getComputedStyle(taHost).backgroundColor;
        const sum = dlg.querySelector('summary');
        const cancel = dlg.querySelector('[data-action="cancel-dialog"]');
        const cbg = getComputedStyle(cancel).backgroundColor;
        const pairs = [
          ['title', tcs.color, sbg],
          ['summary', getComputedStyle(sum).color, sbg],
          ['textarea', getComputedStyle(ta).color, tbg],
          ['placeholder', getComputedStyle(ta, '::placeholder').color, tbg],
          ['cancel', getComputedStyle(cancel).color, cbg === 'rgba(0, 0, 0, 0)' ? sbg : cbg],
        ];
        if (!req.hasAttribute('disabled')) {
          pairs.push(['create', getComputedStyle(req).color, getComputedStyle(req).backgroundColor]);
        }
        const lowContrast = pairs.map(([k, f, b]) => [k, cr(f, b)]).filter(([, v]) => v < 4.5).map(([k, v]) => k + ':' + v.toFixed(2));
        return {
          docOv: Math.max(0, de.scrollWidth - de.clientWidth),
          surfOv: Math.max(0, surf.scrollWidth - surf.clientWidth),
          surfScrollOv: Math.max(0, surf.scrollHeight - surf.clientHeight),
          submitBottom: req.getBoundingClientRect().bottom,
          vh: window.innerHeight,
          titleLines: Math.round(title.getBoundingClientRect().height / lh),
          small, tinyFont, lowContrast,
        };
      `);
      assert.equal(m.docOv, 0, `doc overflow at ${label}`);
      assert.ok(m.surfOv <= 1, `dialog horizontal overflow ${m.surfOv}px at ${label}`);
      assert.ok(m.surfScrollOv <= 1, `dialog vertical scroll ${m.surfScrollOv}px at ${label}`);
      assert.ok(m.submitBottom <= (maxBottom ?? m.vh), `submit bottom ${m.submitBottom} > ${maxBottom ?? m.vh} at ${label}`);
      assert.equal(m.titleLines, 1, `single-line header at ${label}`);
      assert.deepEqual(m.small, [], `coarse targets < 44px at ${label}`);
      assert.deepEqual(m.tinyFont, [], `font < 11px at ${label}`);
      assert.deepEqual(m.lowContrast, [], `WCAG AA contrast failure at ${label}`);
    };

    await new Promise((r) => setTimeout(r, 200));
    const cls8b = await ev<number>(`return window.__vwCls8b || 0;`);
    assert.ok(cls8b <= 0.01, `CLS ${cls8b} > 0.01`);
    await snap('create-443-dark');
    for (const [w, h, mobile] of [[443, 862, true], [375, 812, true], [1024, 768, false], [1440, 900, false]] as const) {
      await setViewport(w, h, mobile);
      for (const [theme, scheme] of [['terminal-one-dark', 'dark'], ['default', 'light']] as const) {
        for (const dir of ['ltr', 'rtl'] as const) {
          await ev(`
            document.documentElement.dataset.theme = ${JSON.stringify(theme)};
            document.documentElement.style.colorScheme = ${JSON.stringify(scheme)};
            document.documentElement.dir = ${JSON.stringify(dir)};
            await new Promise((r) => requestAnimationFrame(r));
          `);
          await auditDialog(`${w}x${h} ${theme}/${scheme} ${dir}`, mobile);
          if (w === 375 && theme === 'terminal-one-dark' && dir === 'ltr') await snap('create-375-dark');
          if (w === 1440 && theme === 'default' && dir === 'ltr') await snap('create-1440-light');
        }
      }
      if (mobile) {
        await ev(`
          document.documentElement.dir = 'ltr';
          document.documentElement.dataset.theme = 'terminal-one-dark';
          document.documentElement.style.colorScheme = 'dark';
          document.documentElement.style.setProperty('--imp-inset-kb', '320px');
          window.dispatchEvent(new Event('resize'));
          await new Promise((r) => requestAnimationFrame(r));
        `);
        if (w === 443) await snap('create-443-dark-kb');
        await auditDialog(`${w}x${h} kb-320`, true, h - 320);
        await ev(`document.documentElement.style.removeProperty('--imp-inset-kb'); window.dispatchEvent(new Event('resize'));`);
      }
    }
    // Reset to 1440x900 LTR dark; check Escape dismiss + focus restore.
    await ev(`
      document.documentElement.dir = 'ltr';
      document.documentElement.dataset.theme = 'terminal-one-dark';
      document.documentElement.style.colorScheme = 'dark';
    `);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(`!document.querySelector('[data-part="views-editor-dialog"]')`, 'Escape dismissed dialog');
    assert.equal(
      await ev<boolean>(`const b = document.querySelector('[data-action="new-class"]'); return document.activeElement === b || Boolean(b?.contains(document.activeElement));`),
      true,
      'Escape restored focus to new-class trigger',
    );

    // Reopen; verify plain Enter newline, IME Ctrl+Enter guard, enabled Create contrast, and Advanced toggle preservation.
    await trustedClick('[data-action="new-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'dialog reopened');
    await cdp.send('Input.insertText', { text: 'Line one' });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', text: '\r', windowsVirtualKeyCode: 13 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13 });
    await cdp.send('Input.insertText', { text: 'Line two' });
    await ev(`
      const ta = document.querySelector('[data-part="class-prompt"] textarea');
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, isComposing: true, bubbles: true, cancelable: true }));
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', metaKey: true, keyCode: 229, bubbles: true, cancelable: true }));
      ta.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      ta.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
      ta.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));
    `);
    assert.equal(await ev<string>(`return document.querySelector('[data-part="class-prompt"] textarea')?.value || '';`), 'Line one\nLine two');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'));`), true);
    await auditDialog('1440x900 enabled dark', false);
    await ev(`document.documentElement.dataset.theme = 'default'; document.documentElement.style.colorScheme = 'light'; await new Promise((r) => requestAnimationFrame(r));`);
    await auditDialog('1440x900 enabled light', false);

    await trustedClick('[data-action="toggle-advanced"]');
    await waitFor(`Boolean(document.querySelector('[data-part="class-advanced"]')?.open) && !document.querySelector('[data-action="save-class"]')?.hidden`, 'Advanced open with prompt');
    assert.equal(await ev<string>(`return document.querySelector('[data-part="class-prompt"] textarea')?.value || '';`), 'Line one\nLine two');
    await trustedClick('[data-action="toggle-advanced"]');
    await waitFor(`!document.querySelector('[data-part="class-advanced"]')?.open && document.querySelector('[data-action="save-class"]')?.hidden`, 'Advanced closed again');
    assert.equal(await ev<string>(`return document.querySelector('[data-part="class-prompt"] textarea')?.value || '';`), 'Line one\nLine two');

    // Offline fail-closed: dialog stays open, prompt preserved, 0 /api/reply POSTs, inline alert + warn toast.
    const xssPrompt = 'Split board for <img src=x onerror="window.__vwXss=1"> releases with status filter';
    await setInputValue('[data-part="class-prompt"]', xssPrompt);
    const replyBeforeOff = requests.filter((r) => r.pathname === '/api/reply').length;
    allowNetworkErrors = true;
    try {
      await cdp.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
      await ev(`window.dispatchEvent(new Event('offline'));`);
      await waitFor(`navigator.onLine === false`, 'browser offline');
      await trustedClick('[data-action="request-class"]');
      await waitFor(`!document.querySelector('[data-part="dialog-error"]')?.hidden && /offline/i.test(document.querySelector('[data-part="dialog-error"]')?.textContent || '')`, 'offline inline error');
      const offErrText = await ev<string>(`return document.querySelector('[data-part="dialog-error"]')?.textContent || '';`);
      assert.match(offErrText, /view request/i);
      assert.doesNotMatch(offErrText, /\bclass(?:es)?\b/i);
      assert.equal(await ev<string>(`return document.querySelector('[data-part="class-prompt"] textarea')?.value || '';`), xssPrompt);
      assert.equal(await ev<boolean>(`return [...document.querySelectorAll('imp-toast')].some((t) => !t.dismissed && t.tone === 'warn' && /view request/i.test(t.description || '') && !/\\bclass(?:es)?\\b/i.test((t.message || '') + ' ' + (t.description || '')));`), true, 'offline warn toast uses view copy');
      assert.equal(requests.filter((r) => r.pathname === '/api/reply').length, replyBeforeOff, '0 /api/reply POSTs offline');
    } finally {
      await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      await ev(`window.dispatchEvent(new Event('online'));`);
      await waitFor(`navigator.onLine === true && window.__impWorkbench?.state.sync.peek().phase !== 'offline'`, 'browser back online');
      allowNetworkErrors = false;
    }

    // 0ms close + morphing toast: 500 -> danger + Reopen preserves draft; 403 ReadOnly -> danger + New view preserves draft;
    // Ctrl+Enter -> real 201 /api/reply with active channel + workbench + title/slug hint + XSS safety.
    const held: Array<{ id: string; url: string; postData: string; headers: Record<string, string> }> = [];
    const nextHeld = async () => {
      for (let i = 0; i < 80 && !held.length; i++) await new Promise((r) => setTimeout(r, 25));
      const item = held.shift();
      assert.ok(item, 'expected paused POST /api/reply');
      return item;
    };
    const offFetch = cdp.on('Fetch.requestPaused', (p) => {
      const req = p['request'] as { url?: string; method?: string; postData?: string; headers?: Record<string, string> } | undefined;
      if (req?.method === 'POST' && req.url && (req.url.includes('/api/reply') || req.url.includes('/api/views/classes'))) {
        held.push({ id: String(p['requestId']), url: req.url, postData: req.postData ?? '', headers: req.headers ?? {} });
      } else {
        void cdp.send('Fetch.continueRequest', { requestId: p['requestId'] });
      }
    });
    const fulfill = (requestId: string, responseCode: number, body: unknown) =>
      cdp.send('Fetch.fulfillRequest', {
        requestId, responseCode,
        responseHeaders: [{ name: 'content-type', value: 'application/json' }],
        body: Buffer.from(JSON.stringify(body)).toString('base64'),
      });
    const lastToast = `[...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1)`;
    allowNetworkErrors = true;
    await cdp.send('Fetch.enable', { patterns: [
      { urlPattern: '*/api/reply*', requestStage: 'Request' },
      { urlPattern: '*/api/views/classes', requestStage: 'Request' },
    ] });
    try {
      // Clear offline error/toast, submit -> 0ms close + info toast -> 500 -> danger + Reopen.
      await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);
      const s500 = await ev<{ gone: boolean; tone: string; dur: number }>(`
        document.querySelector('[data-action="request-class"]').dispatchEvent(new CustomEvent('imp-action'));
        const t = (window.__vwReqT = ${lastToast});
        return { gone: !document.querySelector('[data-part="views-editor-dialog"]'), tone: t?.tone ?? '', dur: t?.duration ?? -1 };
      `);
      assert.deepEqual(s500, { gone: true, tone: 'info', dur: 0 }, '0ms close + working info toast');
      const h500 = await nextHeld();
      await fulfill(h500.id, 500, { ok: false, error: 'reply boom' });
      await waitFor(`window.__vwReqT?.tone === 'danger' && window.__vwReqT?.action === 'Reopen' && (window.__vwReqT?.description || '').includes('reply boom')`, '500 morphed same toast to danger + Reopen');
      assert.equal(await ev<string>(`return window.__vwReqT?.message || '';`), 'Could not send view request');
      await trustedClick('imp-toast[tone="danger"] [data-kind="action"]');
      await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'Reopen restored dialog');
      assert.equal(await ev<string>(`return document.querySelector('[data-part="views-editor-dialog"] .imp-dialog-title')?.textContent?.trim() || '';`), 'New View');
      assert.equal(await ev<string>(`return document.querySelector('[data-part="class-prompt"] textarea')?.value || '';`), xssPrompt);
      assert.match(await ev<string>(`return document.querySelector('[data-part="dialog-error"]')?.textContent || '';`), /reply boom/);

      // 403 ReadOnly device scope -> danger toast; reopening via New view button preserves draft.
      const s403 = await ev<{ gone: boolean; tone: string }>(`
        document.querySelector('[data-action="request-class"]').dispatchEvent(new CustomEvent('imp-action'));
        const t = (window.__vwReq403 = ${lastToast});
        return { gone: !document.querySelector('[data-part="views-editor-dialog"]'), tone: t?.tone ?? '' };
      `);
      assert.deepEqual(s403, { gone: true, tone: 'info' });
      const h403 = await nextHeld();
      await fulfill(h403.id, 403, { ok: false, error: 'permission denied: read_only device scope cannot mutate' });
      await waitFor(`window.__vwReq403?.tone === 'danger' && (window.__vwReq403?.description || '').includes('read_only')`, '403 ReadOnly morphed toast');
      assert.equal(await ev<string>(`return window.__vwReq403?.message || '';`), 'Could not send view request');

      // Switch active channel via Workbench cross-page scope preservation, then reopen via New view.
      await ev(`window.__impWorkbench.setParams({ view: 'views', channel: 'design', workbench: 'ops' });`);
      await waitFor(`window.__impWorkbench.params.peek().channel === 'design' && !document.querySelector('[data-action="new-class"]')?.hasAttribute('disabled')`, 'channel=design active');
      await trustedClick('[data-action="new-class"]');
      await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'reopened via new-class');
      assert.equal(await ev<string>(`return document.querySelector('[data-part="class-prompt"] textarea')?.value || '';`), xssPrompt, 'draft preserved after 403');

      // Add optional Title hint inside Advanced, focus prompt, and submit via Ctrl+Enter -> real server 201.
      await trustedClick('[data-action="toggle-advanced"]');
      await waitFor(`Boolean(document.querySelector('[data-part="class-advanced"]')?.open)`, 'Advanced open for title hint');
      await setInputValue('[data-part="class-title"]', 'Release Board');
      await ev(`document.querySelector('[data-part="class-prompt"] textarea').focus();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Enter', code: 'Enter', modifiers: 2, windowsVirtualKeyCode: 13 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Enter', code: 'Enter', modifiers: 2, windowsVirtualKeyCode: 13 });
      await waitFor(`!document.querySelector('[data-part="views-editor-dialog"]') && (${lastToast})?.tone === 'info'`, 'Ctrl+Enter closed dialog + opened info toast');
      await ev(`window.__vwReqOk = ${lastToast};`);
      const hOk = await nextHeld();
      assert.ok(hOk.url.includes('/api/reply'), `expected /api/reply, got ${hOk.url}`);
      const okPayload = JSON.parse(hOk.postData) as Record<string, unknown>;
      assert.equal(okPayload['channel'], 'design');
      assert.equal(typeof okPayload['client_op_id'], 'string');
      await cdp.send('Fetch.continueRequest', { requestId: hOk.id });
      await waitFor(`window.__vwReqOk?.tone === 'ok' && (window.__vwReqOk?.message || '').includes('View request sent')`, '201 morphed same toast to ok');
      assert.equal(await ev<unknown>(`return window.__vwXss ?? null;`), null, 'zero XSS execution');
      assert.equal(await ev<number>(`return document.querySelectorAll('img[src="x"]').length;`), 0, 'zero injected img');

      // Verify persisted message node in Store.
      const readRes = await apiJson('POST', '/api/read', { Nodes: { tags: ['message', 'channel:design'], any_tags: [], exclude_tags: [], limit: 20 } });
      const msgs = ((readRes['Nodes'] ?? readRes['nodes'] ?? readRes['items']) as Array<{ body?: { body?: string; channel?: string }; tags?: string[] }>) ?? [];
      const found = msgs.find((n) => (n.body?.body ?? '').includes(xssPrompt));
      assert.ok(found, 'agentic request persisted in Store channel:design');
      assert.match(found.body?.body ?? '', /^Create a new view using /);
      assert.match(found.body?.body ?? '', /Workbench: ops/);
      assert.match(found.body?.body ?? '', /Title: Release Board/);
      assert.match(found.body?.body ?? '', /Slug: release-board/);
      assert.match(found.body?.body ?? '', /ui_construct/);
      assert.match(found.body?.body ?? '', /view_class_save/);

      // Draft cleared after success; Advanced manual save still surfaces widening <imp-confirm-gate>.
      await trustedClick('[data-action="new-class"]');
      await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'fresh dialog after success');
      assert.equal(await ev<string>(`return document.querySelector('[data-part="class-prompt"] textarea')?.value || '';`), '', 'draft cleared after send');
      await trustedClick('[data-action="toggle-advanced"]');
      await waitFor(`Boolean(document.querySelector('[data-part="class-advanced"]')?.open) && !document.querySelector('[data-action="save-class"]')?.hidden`, 'Advanced open for widening check');
      await setInputValue('[data-part="class-slug"]', 'widen-check');
      await setInputValue('[data-part="class-title"]', 'Widen Check');
      await trustedClick('[data-action="save-class"]');
      const hSave = await nextHeld();
      assert.ok(hSave.url.includes('/api/views/classes'));
      await fulfill(hSave.id, 200, {
        created: false,
        staged_for_approval: true,
        widened_capabilities: ['state.write:tasks'],
        record: {
          node_version: 2, owner: 'human:owner', updated_at: Date.now(),
          class: {
            id: 'vc_widen-check', slug: 'widen-check', title: 'Widen Check', description: '', icon: 'eye',
            origin: 'user', paradigm: 'imp.view@1', class_version: 1, lkg_version: 1, staged_version: 2,
            spec: { v: 1, atoms: [] }, spec_sha256: 'b'.repeat(64), params_schema: {},
            capabilities: { capabilities: ['ui.read'] }, granted_manifest: { capabilities: ['ui.read'] },
            data_ownership: { shared_reads: [] }, supported_surfaces: ['grid'], default_size_slot: 'md',
            ring: 'ring3a', trust: 'sandboxed', tainted: false, lifecycle: 'active',
          },
        },
      });
      await waitFor(`(() => { const g = document.querySelector('[data-part="widening-confirm-gate"]'); return Boolean(g && !g.hidden && g.open && (g.textContent || '').includes('state.write:tasks')); })()`, 'widening confirm-gate surfaced');
      await trustedClick('[data-part="widening-confirm-gate"] [data-part="cancel"]');
      await waitFor(`!document.querySelector('[data-part="views-editor-dialog"]')`, 'widening gate cancel closed dialog');
    } finally {
      offFetch();
      while (held.length) await cdp.send('Fetch.continueRequest', { requestId: held.shift()!.id }).catch(() => {});
      await cdp.send('Fetch.disable').catch(() => {});
      allowNetworkErrors = false;
      await ev(`document.documentElement.style.colorScheme = ''; document.documentElement.dir = 'ltr'; document.documentElement.dataset.theme = 'default';`).catch(() => {});
    }

    // Empty dashboard (workbench=ops) & standalone empty catalog copy + 0px overflow at 1440x900 and 443x862.
    await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
    await waitFor(`Boolean(document.querySelector('[data-part="views-dashboard"] [data-part="dash-add-select"]')) && Boolean(document.querySelector('[data-part="views-dashboard"] imp-state-card'))`, 'empty ops dashboard');
    for (const [w, h, mobile] of [[1440, 900, false], [443, 862, true]] as const) {
      await setViewport(w, h, mobile);
      assert.deepEqual(
        await ev<{ selLabel: string | null; title: string; desc: string; ov: number }>(`
          await new Promise((r) => requestAnimationFrame(r));
          const d = document.querySelector('[data-part="views-dashboard"]');
          const c = d?.querySelector('imp-state-card');
          const de = document.documentElement;
          return {
            selLabel: d?.querySelector('[data-part="dash-add-select"]')?.getAttribute('aria-label') ?? null,
            title: c?.querySelector('.imp-state-card-title')?.textContent?.trim() || c?.title || '',
            desc: c?.querySelector('.imp-state-card-desc')?.textContent?.trim() || c?.description || '',
            ov: Math.max(0, de.scrollWidth - de.clientWidth),
          };
        `),
        { selLabel: 'View', title: 'No placed views', desc: 'Add a view to build a dashboard.', ov: 0 },
        `empty dashboard copy & 0px overflow at ${w}x${h}`,
      );
    }
    const catUrl = requests.find((r) => r.pathname.endsWith('/views_catalog.js'))?.url ?? '';
    for (const [w, h, mobile] of [[443, 862, true], [1440, 900, false]] as const) {
      await setViewport(w, h, mobile);
      assert.deepEqual(
        await ev<{ title: string; desc: string; cta: string; dlgTitle: string; ov: number }>(`
          const href = ${JSON.stringify(catUrl)}
            || [...document.querySelectorAll('link[rel="modulepreload"]')].map((l) => l.href).find((u) => u.includes('/plugin-assets/views/') && u.endsWith('/index.js'))?.replace(/\\/index\\.js$/, '/views_catalog.js')
            || '';
          if (!href) throw new Error('missing views_catalog.js URL');
          const mod = await import(href);
          const host = document.createElement('div');
          host.style.cssText = 'position:fixed;inset:0;z-index:9999;background:var(--imp-surface-1);';
          document.body.appendChild(host);
          const ac = new AbortController();
          try {
            const emptyClient = {
              baseUrl: location.origin,
              resolveUrl: (u) => u,
              fetch: async () => new Response('{}', { status: 200 }),
              json: async () => ({ classes: [], instances: [] }),
            };
            const soloParams = { view: 'views' };
            mod.mountViewsCatalog(host, {
              paneId: 'solo-empty-8b-${w}',
              state: window.__impWorkbench.state,
              params: { value: soloParams, peek: () => soloParams, subscribe: () => () => {} },
              signal: ac.signal,
              dispatch: async () => ({ ok: true }),
            }, { client: emptyClient, offlineCache: null, getStoreId: () => 'solo-empty-8b-${w}' });
            const end = Date.now() + 4000;
            while (Date.now() < end && !host.querySelector('[data-action="empty-new-class"]')) {
              await new Promise((r) => setTimeout(r, 30));
            }
            await new Promise((r) => requestAnimationFrame(r));
            const card = host.querySelector('imp-state-card');
            const btn = host.querySelector('[data-action="empty-new-class"]');
            const ov = Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth, host.scrollWidth - host.clientWidth);
            btn?.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
            const dEnd = Date.now() + 3000;
            while (Date.now() < dEnd && !document.querySelector('[data-part="views-editor-dialog"][open]')) {
              await new Promise((r) => setTimeout(r, 30));
            }
            return {
              title: card?.querySelector('.imp-state-card-title')?.textContent?.trim() || card?.title || '',
              desc: card?.querySelector('.imp-state-card-desc')?.textContent?.trim() || card?.description || '',
              cta: btn?.textContent?.trim() || '',
              dlgTitle: document.querySelector('[data-part="views-editor-dialog"] .imp-dialog-title')?.textContent?.trim() || '',
              ov,
            };
          } finally {
            ac.abort();
            host.remove();
          }
        `),
        { title: 'No views yet', desc: 'Create a view to get started.', cta: 'New view', dlgTitle: 'New View', ov: 0 },
        `empty catalog copy & 0px overflow at ${w}x${h}`,
      );
    }

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero test 8b page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero test 8b console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero test 8b HTTP >= 400 errors');
  });

  it('9. M2b: auto-graduates live ui_construct (SSE, mirror, taint, reload) and promotes/demotes/deletes /?view=v_<slug>', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;

    const getMvp = async (ifNoneMatch?: string, headers: Record<string, string> = {}) => {
      const r = await apiRaw(srv.baseUrl, 'GET', '/api/mvp/plugins', undefined, {
        ...headers,
        ...(ifNoneMatch ? { 'If-None-Match': ifNoneMatch } : {}),
      });
      const etag = r.headers.get('etag') ?? '';
      const enabled = (r.json?.['enabled'] as Array<Record<string, unknown>> | undefined) ?? [];
      const vp = enabled.find((p) => p['name'] === 'views');
      const pages = (vp?.['pages'] as Array<Record<string, unknown>> | undefined) ?? [];
      return { status: r.status, etag, pages, pageIds: pages.map((p) => String(p['id'])) };
    };

    const mkSpec = (id: string, title: string, extra: Record<string, unknown> = {}) => ({
      v: 1, id, title, layout: 'stack',
      sources: { items: { read: { Nodes: { tags: ['task'], limit: 25 } } } },
      capabilities: ['store.read:nodes'],
      atoms: [{ id: 'k', kind: 'metric_chip', source: 'items', label: title, agg: 'count', unit: 'tasks', explain: 'Live task count', empty_label: '0' }],
      ...extra,
    });

    // (a) 4-stage ui_construct choreography over real SSE -> auto-graduation + mirror parity.
    await setViewport(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views` });
    await waitFor(`Boolean(window.__impWorkbench && document.querySelector('[data-widget="views.catalog"]'))`, 'views ready for M2b');

    const sseAc = new AbortController();
    const sseStages: string[] = [];
    const sseRes = await fetch(`${srv.baseUrl}/api/events`, {
      headers: { Accept: 'text/event-stream' },
      signal: sseAc.signal,
    });
    assert.equal(sseRes.status, 200);
    const ssePump = (async () => {
      const reader = sseRes.body!.getReader();
      const dec = new TextDecoder();
      let buf = '';
      try {
        while (true) {
          const { done, value } = await reader.read();
          if (done) break;
          buf += dec.decode(value, { stream: true });
          let idx: number;
          while ((idx = buf.indexOf('\n\n')) >= 0) {
            const frame = buf.slice(0, idx);
            buf = buf.slice(idx + 2);
            let evName = '';
            let data = '';
            for (const ln of frame.split('\n')) {
              if (ln.startsWith('event:')) evName = ln.slice(6).trim();
              else if (ln.startsWith('data:')) data += ln.slice(5).trim();
            }
            if (evName === 'ui_construct' && data) {
              const p = JSON.parse(data) as { session_id?: string; stage?: string };
              if (p.session_id === 'sess-m2b-1' && p.stage) sseStages.push(p.stage);
            }
          }
        }
      } catch { /* aborted */ }
    })();
    await new Promise((r) => setTimeout(r, 150));

    let live1: Record<string, unknown>;
    try {
      await apiJson('POST', '/api/ui/construct', { session_id: 'sess-m2b-1', stage: 'shell', title: 'Live Ops', target: 'split' });
      await apiJson('POST', '/api/ui/construct', { session_id: 'sess-m2b-1', stage: 'skeleton', regions: [{ id: 'k', kind: 'kpi', label: 'Tasks' }] });
      await apiJson('POST', '/api/ui/construct', { session_id: 'sess-m2b-1', stage: 'controls', controls: [{ id: 'r', label: 'Refresh', door: 'read' }] });
      live1 = await apiJson('POST', '/api/ui/construct', {
        session_id: 'sess-m2b-1', stage: 'live', title: 'Live Ops', target: 'split',
        view_spec: mkSpec('live-ops', 'Live Ops'),
      });
      for (let i = 0; i < 60 && sseStages.length < 4; i++) await new Promise((r) => setTimeout(r, 50));
      await new Promise((r) => setTimeout(r, 150));
      assert.deepEqual(sseStages, ['shell', 'skeleton', 'controls', 'live'], 'exact 4-stage ui_construct SSE choreography');
    } finally {
      sseAc.abort();
      await ssePump;
    }

    const grad1 = live1['graduated_view'] as Record<string, unknown> | undefined;
    assert.ok(grad1, `expected graduated_view on live ui_construct: ${JSON.stringify(live1)}\nlog=${srv.log().slice(-1500)}`);
    assert.equal(grad1['class_id'], 'vc_live-ops');
    assert.equal(grad1['slug'], 'live-ops');
    assert.equal(grad1['class_version'], 1);
    assert.equal(grad1['surface'], 'split');
    assert.equal(grad1['workbench_id'], 'default');
    assert.equal(grad1['workspace_id'], undefined);
    assert.equal(grad1['ring'], 'ring3a');
    assert.equal(grad1['tainted'], false);
    const instId = String(grad1['instance_id']);
    const mirrorPath = join(srv.uiDir, 'widgets', 'live-ops.view.json');
    assert.equal(existsSync(mirrorPath), true, `expected mirror at ${mirrorPath}`);
    assert.equal((JSON.parse(readFileSync(mirrorPath, 'utf8')) as Record<string, unknown>)['title'], 'Live Ops');
    const cg1 = await apiJson('GET', '/api/views/classes/vc_live-ops?include_revisions=true');
    assert.equal(cg1['mirror_state'], 'in_sync');
    assert.equal((cg1['revisions'] as unknown[]).length, 1);

    // (b) Re-graduating same session bumps revision, reuses instance_id, updates surface & mirror.
    const live2 = await apiJson('POST', '/api/ui/construct', {
      session_id: 'sess-m2b-1', stage: 'live', title: 'Live Ops v2', target: 'tab',
      view_spec: mkSpec('live-ops', 'Live Ops v2'),
    });
    const grad2 = live2['graduated_view'] as Record<string, unknown>;
    assert.equal(grad2['class_id'], 'vc_live-ops');
    assert.equal(grad2['class_version'], 2);
    assert.equal(grad2['instance_id'], instId, 're-graduation must reuse session-bound ViewInstance');
    assert.equal(grad2['surface'], 'pane');
    const cg2 = await apiJson('GET', '/api/views/classes/vc_live-ops?include_revisions=true');
    assert.equal(cg2['mirror_state'], 'in_sync');
    assert.equal((cg2['revisions'] as unknown[]).length, 2);
    assert.equal((JSON.parse(readFileSync(mirrorPath, 'utf8')) as Record<string, unknown>)['title'], 'Live Ops v2');

    // (c) Ring 3b / tainted live ui_construct clamps read-only and skips Ring 3a disk mirror.
    const taintedLive = await apiJson('POST', '/api/ui/construct', {
      session_id: 'sess-m2b-taint', stage: 'live', title: 'Tainted Ops',
      view_spec: mkSpec('tainted-ops', 'Tainted Ops', {
        tainted: true,
        capabilities: ['store.read:nodes', 'store.write:task'],
        actions: { mark: { label: 'Mark', door: 'two_way', capability: 'store.write:task', target: 'store.commit' } },
        atoms: [
          { id: 'k', kind: 'metric_chip', source: 'items', label: 'Tainted', agg: 'count', unit: 'tasks', explain: 'Count', empty_label: '0' },
          { id: 'b', kind: 'button', label: 'Mark', action_id: 'mark' },
        ],
      }),
    });
    const tGrad = taintedLive['graduated_view'] as Record<string, unknown> | undefined;
    assert.ok(tGrad, `expected tainted graduated_view: ${JSON.stringify(taintedLive)}\nlog=${srv.log().slice(-1500)}`);
    assert.equal(tGrad['ring'], 'ring3b');
    assert.equal(tGrad['tainted'], true);
    assert.equal(taintedLive['saved_path'], undefined);
    assert.equal(existsSync(join(srv.uiDir, 'widgets', 'tainted-ops.view.json')), false, 'tainted spec must not write mirror');
    const tCls = await apiJson('GET', '/api/views/classes/vc_tainted-ops');
    assert.equal(tCls['mirror_state'], 'disabled');
    const tSpec = tCls['active_spec'] as Record<string, unknown>;
    assert.deepEqual(tSpec['actions'], {});
    assert.deepEqual(tSpec['capabilities'], ['store.read:nodes']);
    assert.equal((await apiJson('GET', `/api/views/render?instance_id=${encodeURIComponent(String(tGrad['instance_id']))}`))['tainted'], true);

    // (d) Full reload preserves graduated class + instance in /views on its target surface.
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&tab=catalog&view_id=${encodeURIComponent(instId)}` });
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_live-ops"]'))`, 'graduated class in /views after reload');
    await waitFor(`Boolean(document.querySelector('[data-wb-view="views"] [data-widget="views.host"] [data-state="live"] imp-kpi'))`, 'graduated instance live after reload');
    await clickTab('[data-wb-view="views"] [data-part="host-tabs"]', 'Configure');
    await waitFor(`(document.querySelector('[data-wb-view="views"] [data-widget="views.host"]')?.textContent || '').includes('Surface: pane')`, 'target surface pane persisted');
    await clickTab('[data-wb-view="views"] [data-part="host-tabs"]', 'Preview');

    // (e) Promote (nav=none) -> omnibox -> pin (nav=primary) -> open & reload /?view=v_live-ops -> 3 viewports -> demote.
    const m0 = await getMvp();
    assert.equal(m0.status, 200);
    assert.ok(m0.etag);
    assert.equal(m0.pageIds.includes('v_live-ops'), false);
    assert.equal((await getMvp(m0.etag)).status, 304);

    const clickHostAction = async (scope: string, action: string): Promise<void> => {
      const moreSel = `${scope} [data-action="host-more"]`;
      const popSel = `${scope} [data-part="host-more-popover"]`;
      const folded = await ev<boolean>(`const m = document.querySelector(${JSON.stringify(moreSel)}); return Boolean(m && !m.hidden && !document.querySelector(${JSON.stringify(`${popSel}[open]`)}));`);
      if (folded) {
        await trustedClick(moreSel);
        await waitFor(`Boolean(document.querySelector(${JSON.stringify(`${popSel}[open] [data-action="${action}"]`)}))`, `${action} in host-more popover`);
      }
      await trustedClick(`${scope} [data-action="${action}"]`);
    };
    await clickHostAction('[data-wb-view="views"]', 'host-promote-page');
    await waitFor(`Boolean(document.querySelector('[data-wb-view="views"] [data-action="host-open-page"]')) && window.__impWorkbench.inspect().pages.includes('v_live-ops')`, 'v_live-ops promoted');
    const m1 = await getMvp(m0.etag);
    assert.equal(m1.status, 200, 'ETag must invalidate on promote');
    assert.notEqual(m1.etag, m0.etag);
    const p1 = m1.pages.find((p) => p['id'] === 'v_live-ops');
    assert.ok(p1, 'v_live-ops in /api/mvp/plugins');
    assert.equal(p1['nav'], 'none');
    assert.equal(p1['slash'], 'v_live-ops');
    assert.equal(p1['omnibox'], true);
    assert.equal((await getMvp(m1.etag)).status, 304);

    const checkOmniAndNav = async (slug: string) => ev<{ hasNav: boolean; inPages: boolean; inSlash: boolean; inGo: boolean }>(`
      const wb = window.__impWorkbench;
      const providers = wb.omnibox.element.providers || [];
      const ac = new AbortController();
      const sp = providers.find((p) => p.id === 'workbench.omnibox.slash');
      const gp = providers.find((p) => p.id === 'workbench.omnibox.go');
      const si = sp ? await sp.query({ trigger: '/', query: ${JSON.stringify(slug)}, target: null, signal: ac.signal }) : [];
      const gi = gp ? await gp.query({ trigger: '>', query: 'Live Ops', target: null, signal: ac.signal }) : [];
      const hit = (arr, needle) => (Array.isArray(arr) ? arr : []).some((it) => JSON.stringify(it).includes(needle));
      return {
        hasNav: Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="' + ${JSON.stringify(slug)} + '"]')),
        inPages: wb.inspect().pages.includes(${JSON.stringify(slug)}),
        inSlash: hit(si, ${JSON.stringify(slug)}),
        inGo: hit(gi, ${JSON.stringify(slug)}) || hit(gi, 'Live Ops'),
      };
    `);
    const onNone = await checkOmniAndNav('v_live-ops');
    assert.equal(onNone.hasNav, false, 'page_nav=none must stay out of primary nav');
    assert.equal(onNone.inPages, true);
    assert.equal(onNone.inSlash || onNone.inGo, true, `expected v_live-ops in omnibox: ${JSON.stringify(onNone)}`);

    await clickHostAction('[data-wb-view="views"]', 'host-toggle-page-nav');
    await waitFor(`Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_live-ops"]'))`, 'v_live-ops pinned to primary nav');
    await waitFor(`window.__impWorkbench.pages.peek().find((p) => p.id === 'v_live-ops')?.nav === 'primary'`, 'v_live-ops page_nav synced to primary');
    const m2 = await getMvp(m1.etag);
    assert.equal(m2.status, 200, 'ETag must invalidate on page_nav toggle');
    assert.equal(m2.pages.find((p) => p['id'] === 'v_live-ops')?.['nav'], 'primary');

    await clickHostAction('[data-wb-view="views"]', 'host-open-page');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'v_live-ops' && Boolean(document.querySelector('[data-wb-view="v_live-ops"]:not([hidden]) [data-widget-slot="views.page"] [data-state="live"] imp-kpi'))`, 'promoted page mounted live');

    // Reload directly on /?view=v_live-ops (bypassing precached SW app-shell) and verify inline #imp-mvp-plugins + 3-viewport layout/touch.
    await cdp.send('Page.reload', { ignoreCache: true });
    await waitFor(`Boolean(document.querySelector('[data-wb-view="v_live-ops"]:not([hidden]) [data-widget-slot="views.page"] [data-state="live"] imp-kpi'))`, 'promoted page survived reload');
    const inlineHas = await ev<boolean>(`
      const raw = document.getElementById('imp-mvp-plugins')?.textContent || '{}';
      const parsed = JSON.parse(raw);
      return (parsed.enabled || []).flatMap((e) => e.pages || []).some((p) => p.id === 'v_live-ops' && p.nav === 'primary');
    `);
    assert.equal(inlineHas, true, 'inline #imp-mvp-plugins must include v_live-ops');

    for (const [w, h, mobile] of [[1440, 900, false], [443, 862, true], [375, 812, true]] as const) {
      await setViewport(w, h, mobile);
      const lay = await ev<{ overflow: string[]; small: string[] }>(`
        const overflow = [];
        const de = document.documentElement;
        if (de.scrollWidth > de.clientWidth) overflow.push('html:' + de.scrollWidth + '>' + de.clientWidth);
        const scope = document.querySelector('[data-wb-view="v_live-ops"]');
        for (const el of scope ? scope.querySelectorAll('.vw-root, .vw-scroll') : []) {
          const r = el.getBoundingClientRect();
          if (r.width > 0 && r.height > 0 && el.scrollWidth > el.clientWidth + 1) {
            overflow.push(el.className + ':' + el.scrollWidth + '>' + el.clientWidth);
          }
        }
        const small = [];
        if (${mobile} && scope) {
          for (const el of scope.querySelectorAll('imp-button, imp-tabs [role="tab"]')) {
            if (el.closest('[hidden]')) continue;
            const cs = getComputedStyle(el);
            if (cs.display === 'none' || cs.visibility === 'hidden') continue;
            const r = el.getBoundingClientRect();
            if (r.width === 0 && r.height === 0) continue;
            if (r.height < 43.5 || r.width < 43.5) {
              small.push((el.dataset.action || el.dataset.part || el.tagName) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
            }
          }
        }
        return { overflow, small };
      `);
      assert.deepEqual(lay.overflow, [], `promoted page overflow at ${w}x${h}`);
      assert.deepEqual(lay.small, [], `promoted page touch targets < 44px at ${w}x${h}`);
    }
    await setViewport(1440, 900, false);
    await clickTab('[data-wb-view="v_live-ops"] [data-part="host-tabs"]', 'Configure');
    await waitFor(`new URLSearchParams(location.search).get('section') === 'configure'`, 'configure tab on promoted page');
    assert.equal(await ev<string | null>(`return new URLSearchParams(location.search).get('view');`), 'v_live-ops');

    // Demoting v_live-ops while views is nav="none" redirects to /?view=views even when a sibling v_* page is pinned.
    await apiJson('POST', '/api/views/classes', {
      slug: 'sib-pinned', title: 'Sibling Pinned', paradigm: 'imp.markdown@1',
      spec: { title: 'Sibling Pinned', content: 'Sibling body' },
    });
    const sibPinned = await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_sib-pinned', workbench_id: 'default', surface: 'page', page_slug: 'v_sib-pinned', page_nav: 'primary',
    });
    const sibPinnedId = String((sibPinned['instance'] as Record<string, unknown>)['id']);
    await ev(`await window.__impWorkbench.refreshPluginManifest();`);
    await waitFor(`window.__impWorkbench.inspect().pages.includes('v_sib-pinned') && Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_sib-pinned"]'))`, 'sibling pinned v_sib-pinned mounted');

    await trustedClick('[data-wb-view="v_live-ops"] [data-action="host-demote-page"]');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'views' && !window.__impWorkbench.inspect().pages.includes('v_live-ops')`, 'demoted back to /views (not sibling v_sib-pinned)');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="views"]'));`), false, 'views stays unpinned after demote redirect');
    const sibPlan = await apiJson('GET', '/api/views/classes/vc_sib-pinned/delete-plan?instance_policy=cascade_remove&data_policy=purge_now');
    await apiJson('POST', '/api/views/classes/vc_sib-pinned/delete', {
      plan_hash: sibPlan['plan_hash'], confirm_slug: 'sib-pinned', instance_policy: 'cascade_remove', data_policy: 'purge_now',
    });
    assert.ok(sibPinnedId);
    await ev(`await window.__impWorkbench.refreshPluginManifest();`);
    const m3 = await getMvp(m2.etag);
    assert.equal(m3.status, 200, 'ETag must invalidate on demote');
    assert.equal(m3.pageIds.includes('v_live-ops'), false);
    const onDemoted = await checkOmniAndNav('v_live-ops');
    assert.equal(onDemoted.hasNav, false);
    assert.equal(onDemoted.inSlash, false);
    assert.equal(onDemoted.inGo, false);

    // (f) Invalid/conflicting slugs, cross-principal isolation, soft-close/restore, and class deletion policies.
    for (const bad of ['v_settings', 'v_-bad', 'not_v']) {
      const br = await apiRaw(srv.baseUrl, 'POST', `/api/views/instances/${encodeURIComponent(instId)}/move`, { surface: 'page', page_slug: bad });
      assert.equal(br.status, 400, `expected 400 for ${bad}: ${br.status} ${br.text}`);
    }
    await apiJson('POST', `/api/views/instances/${encodeURIComponent(instId)}/move`, { surface: 'page', page_slug: 'v_live-ops', page_nav: 'none' });
    const m4 = await getMvp(m3.etag);
    assert.equal(m4.status, 200);
    assert.equal(m4.pageIds.includes('v_live-ops'), true);

    const aliceHdr = { 'x-impromptu-principal': 'human:alice' };
    const aliceConflict = await apiRaw(srv.baseUrl, 'POST', '/api/views/instances', {
      class_id: 'vc_task-pulse', workbench_id: 'default', surface: 'page', page_slug: 'v_live-ops',
    }, aliceHdr);
    assert.equal(aliceConflict.status, 409, `expected 409 slug conflict: ${aliceConflict.status} ${aliceConflict.text}`);
    const alicePriv = await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_task-pulse', workbench_id: 'default', surface: 'page', page_slug: 'v_alice-priv', page_nav: 'primary',
    }, aliceHdr);
    const aliceInstId = String((alicePriv['instance'] as Record<string, unknown>)['id']);
    assert.equal((await getMvp(undefined, aliceHdr)).pageIds.includes('v_alice-priv'), true);
    assert.equal((await getMvp()).pageIds.includes('v_alice-priv'), false, 'owner must not see alice personal page');
    const ownerInsts = ((await apiJson('GET', '/api/views/instances'))['instances'] as Array<Record<string, unknown>>);
    assert.equal(ownerInsts.some((r) => (r['instance'] as Record<string, unknown>)['id'] === aliceInstId), false);
    assert.equal((await apiRaw(srv.baseUrl, 'GET', `/api/views/render?instance_id=${encodeURIComponent(aliceInstId)}`)).status, 403);
    assert.equal((await apiRaw(srv.baseUrl, 'POST', `/api/views/instances/${encodeURIComponent(aliceInstId)}/move`, { surface: 'grid' })).status, 403);

    // Soft-close -> restore with ETag invalidation.
    await apiJson('POST', `/api/views/instances/${encodeURIComponent(instId)}/delete`, {});
    const m5 = await getMvp(m4.etag);
    assert.equal(m5.status, 200, 'ETag must invalidate on soft-close');
    assert.equal(m5.pageIds.includes('v_live-ops'), false);
    await apiJson('POST', `/api/views/instances/${encodeURIComponent(instId)}/delete`, { restore: true });
    const m6 = await getMvp(m5.etag);
    assert.equal(m6.status, 200, 'ETag must invalidate on restore');
    assert.equal(m6.pageIds.includes('v_live-ops'), true);

    // block_if_active -> 409 (page remains); detach_snapshot -> 200 (page gone, re-promote 409).
    const blkPlan = await apiJson('GET', '/api/views/classes/vc_live-ops/delete-plan?instance_policy=block_if_active&data_policy=retain');
    const blkDel = await apiRaw(srv.baseUrl, 'POST', '/api/views/classes/vc_live-ops/delete', {
      plan_hash: blkPlan['plan_hash'], instance_policy: 'block_if_active', data_policy: 'retain',
    });
    assert.equal(blkDel.status, 409);
    assert.match(blkDel.text, /E_VIEW_CLASS_IN_USE/);
    assert.equal((await getMvp(m6.etag)).status, 304);

    const detPlan = await apiJson('GET', '/api/views/classes/vc_live-ops/delete-plan?instance_policy=detach_snapshot&data_policy=trash_then_purge');
    await apiJson('POST', '/api/views/classes/vc_live-ops/delete', {
      plan_hash: detPlan['plan_hash'], instance_policy: 'detach_snapshot', data_policy: 'trash_then_purge',
    });
    const m7 = await getMvp(m6.etag);
    assert.equal(m7.status, 200, 'ETag must invalidate on detach_snapshot');
    assert.equal(m7.pageIds.includes('v_live-ops'), false);
    assert.equal((await apiRaw(srv.baseUrl, 'POST', `/api/views/instances/${encodeURIComponent(instId)}/move`, { surface: 'page', page_slug: 'v_live-ops' })).status, 409);

    // cascade_remove -> 200 (page gone, navigating to /?view=v_casc-ops redirects cleanly).
    await apiJson('POST', '/api/views/classes', {
      slug: 'casc-ops', title: 'Cascade Ops', paradigm: 'imp.markdown@1', spec: { title: 'Cascade', content: 'Bye' },
    });
    await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_casc-ops', workbench_id: 'default', surface: 'page', page_slug: 'v_casc-ops', page_nav: 'primary',
    });
    const m8 = await getMvp(m7.etag);
    assert.equal(m8.status, 200);
    assert.equal(m8.pageIds.includes('v_casc-ops'), true);
    await waitFor(`window.__impWorkbench.inspect().pages.includes('v_casc-ops')`, 'SSE registers promoted v_casc-ops');
    const cascPlan = await apiJson('GET', '/api/views/classes/vc_casc-ops/delete-plan?instance_policy=cascade_remove&data_policy=purge_now');
    await apiJson('POST', '/api/views/classes/vc_casc-ops/delete', {
      plan_hash: cascPlan['plan_hash'], instance_policy: 'cascade_remove', data_policy: 'purge_now', confirm_slug: 'casc-ops',
    });
    const m9 = await getMvp(m8.etag);
    assert.equal(m9.status, 200, 'ETag must invalidate on cascade_remove');
    assert.equal(m9.pageIds.includes('v_casc-ops'), false);

    await ev(`window.__vwOld9 = 1;`).catch(() => {});
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=v_casc-ops` });
    await waitFor(`!window.__vwOld9 && Boolean(window.__impWorkbench) && new URLSearchParams(location.search).get('view') !== 'v_casc-ops'`, 'deleted promoted page redirects cleanly');
    await waitFor(`!window.__impWorkbench.inspect().pages.includes('v_casc-ops') && !document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_casc-ops"]')`, 'deleted promoted page cleared from manifest and nav', 5000);
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_casc-ops"]'));`), false);

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero M2b page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero M2b console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero M2b HTTP >= 400 errors');
  });

  it('10. task-357: projects all 6 nav & plugin [[ui.pages]] views, enforces OD-5(A)/E_VIEW_CLASS_BUILTIN, filters/inspects/configures/opens across 3 viewports, and omits disabled plugins', async () => {
    const extTmp = mkdtempSync(join(resolveTmpParent(), 'imp-vw-ext-'));
    const writeExt = (name: string, caps: string, mode: 'frame' | 'module'): void => {
      const d = join(extTmp, name);
      mkdirSync(join(d, 'ui', 'dist'), { recursive: true });
      writeFileSync(join(d, 'ui', 'dist', 'index.js'), 'export {};\n');
      writeFileSync(join(d, 'ui', 'dist', 'frame.js'), 'export {};\n');
      const entry = mode === 'frame' ? 'frame_entry = "ui/dist/frame.js"' : `widget = "${name}.main"`;
      writeFileSync(join(d, 'plugin.toml'), [
        `name = "${name}"`,
        'version = "0.1.0"',
        'rpc_version = 1',
        'cmd = ["/bin/true"]',
        '[capabilities]',
        `allow = [${caps}]`,
        '[[ui.pages]]',
        `id = "${name}"`,
        `title = "${name.toUpperCase()}"`,
        `description = "External ${name} page"`,
        'icon = "box"',
        'nav = "none"',
        'nav_order = 90',
        `mode = "${mode}"`,
        'layout = "pane"',
        entry,
        'params = ["q"]',
        'filter_params = ["q"]',
        '',
      ].join('\n'));
    };
    writeExt('oopframe', '"widgets"', 'frame');
    writeExt('oopnocap', '"tools"', 'frame');
    writeExt('oopmod', '"widgets"', 'module');
    const mkDeclSpec = (id: string, title: string): string => JSON.stringify({
      v: 1, id, title, layout: 'stack', capabilities: ['ui.read'],
      atoms: [{ kind: 'text', id: 'body', variant: 'body', title, template: `${title} ready` }],
    });
    const outsideSpec = join(extTmp, 'outside.view.json');
    writeFileSync(outsideSpec, mkDeclSpec('outside', 'Outside Secret'));
    const oopViewsDir = join(extTmp, 'oopviews');
    for (const sub of ['ui/views', 'widgets/.trash', 'widgets/exports', 'assets']) {
      mkdirSync(join(oopViewsDir, sub), { recursive: true });
    }
    writeFileSync(join(oopViewsDir, 'ui/views/pulse.view.json'), mkDeclSpec('pulse', 'Custom Pulse'));
    writeFileSync(join(oopViewsDir, 'ui/views/broken.view.json'), '{invalid json');
    writeFileSync(join(oopViewsDir, 'ui/views/huge.view.json'), mkDeclSpec('huge', 'x'.repeat(33_000)));
    symlinkSync(outsideSpec, join(oopViewsDir, 'ui/views/linked.view.json'));
    writeFileSync(join(oopViewsDir, 'widgets/deck.view.json'), mkDeclSpec('deck', 'Custom Deck'));
    writeFileSync(join(oopViewsDir, 'widgets/.trash/ghost.view.json'), mkDeclSpec('ghost', 'Ghost'));
    writeFileSync(join(oopViewsDir, 'widgets/exports/exp.view.json'), mkDeclSpec('exp', 'Exp'));
    writeFileSync(join(oopViewsDir, 'assets/tile.js'), "export const ok = true;\n");
    writeFileSync(join(oopViewsDir, 'plugin.toml'), [
      'name = "oopviews"',
      'version = "0.1.0"',
      'rpc_version = 1',
      'cmd = ["/bin/true"]',
      '[capabilities]',
      'allow = ["widgets"]',
      '[[widgets]]',
      'kind = "tile"',
      'title = "OOP Tile"',
      'mode = "iframe"',
      'entry = "tile.js"',
      '',
    ].join('\n'));
    const extToml = [
      '[plugins]',
      `paths = ${JSON.stringify(['oopframe', 'oopnocap', 'oopmod', 'oopviews'].map((n) => join(extTmp, n)))}`,
      '[plugins.oopframe]',
      'grant_manifest = true',
      '[plugins.oopnocap]',
      'grant_manifest = true',
      '[plugins.oopmod]',
      'grant_manifest = true',
      '[plugins.oopviews]',
      'grant_manifest = true',
    ].join('\n');

    const freshSrv = await startServer(SERVER_BIN!, true, extToml);
    for (const sub of ['widgets/.trash', 'widgets/exports']) {
      mkdirSync(join(freshSrv.uiDir, sub), { recursive: true });
    }
    writeFileSync(join(freshSrv.uiDir, 'widgets/local_brief.view.json'), mkDeclSpec('local-brief', 'Local Brief'));
    writeFileSync(join(freshSrv.uiDir, 'widgets/bad_local.view.json'), '{"v":2}');
    writeFileSync(join(freshSrv.uiDir, 'widgets/.trash/old.view.json'), mkDeclSpec('old', 'Old'));
    writeFileSync(join(freshSrv.uiDir, 'widgets/exports/dump.view.json'), mkDeclSpec('dump', 'Dump'));
    symlinkSync(outsideSpec, join(freshSrv.uiDir, 'widgets/sym.view.json'));
    const disSrv = await startServer(
      SERVER_BIN!,
      true,
      '[plugins.flywheel]\nenabled = false\n\n[plugins.models]\nenabled = false\n\n[plugins.quota_guard]\nenabled = false',
    );
    try {
      // 1. Fresh-workbench HTTP catalog + instances + Ring 2 OOP + non-recursion.
      const clsRes = await apiRaw(freshSrv.baseUrl, 'GET', '/api/views/classes?limit=200');
      assert.equal(clsRes.status, 200, clsRes.text);
      const clsList = (JSON.parse(clsRes.text)['classes'] as Array<{ class: Record<string, unknown>; owner: string }>);
      const byId = new Map(clsList.map((r) => [String(r.class['id']), r.class]));
      const expectedSix: ReadonlyArray<readonly [string, string, number, string | undefined]> = [
        ['swarm.chat', 'primary', 20, 'swarm.thread'],
        ['tasks.tasks', 'none', 30, 'tasks.detail'],
        ['flywheel.flywheel', 'none', 35, undefined],
        ['swarm.agents', 'none', 40, 'swarm.agent_detail'],
        ['views.views', 'none', 45, 'views.host'],
        ['models.quota', 'none', 50, 'models.quota_detail'],
        ['workbench.settings', 'actions', 100, undefined],
        ['workbench.drafts', 'none', 22, undefined],
      ];
      for (const [cid, nav, order, detail] of expectedSix) {
        const c = byId.get(cid);
        assert.ok(c, `missing projected ${cid}; got ${[...byId.keys()].join(',')}`);
        assert.equal(c['origin'], cid === 'flywheel.flywheel' ? 'plugin' : 'builtin', cid);
        assert.equal(c['paradigm'], cid === 'flywheel.flywheel' ? 'imp.view@1' : 'imp.module@1', cid);
        assert.equal(c['ring'], 'ring1a', cid);
        assert.equal(c['trust'], 'first-party', cid);
        const pg = c['page'] as Record<string, unknown>;
        assert.equal(pg['nav'], nav, cid);
        assert.equal(pg['nav_order'], order, cid);
        assert.equal(pg['detail_widget'], detail, cid);
      }
      assert.notEqual(byId.get('swarm.chat')!['icon'], byId.get('swarm.agents')!['icon']);
      assert.equal(byId.has('views.views'), true, 'views.views included as first-class View');
      assert.equal(byId.has('agents.runtimes'), true, 'secondary 1P runtimes page projected');
      const oop = byId.get('oopframe.oopframe');
      assert.ok(oop, `missing granted Ring 2 oopframe; got ${[...byId.keys()].join(',')}`);
      assert.equal(oop['origin'], 'plugin');
      assert.equal(oop['ring'], 'ring2');
      assert.equal(oop['trust'], 'sandboxed');
      assert.equal(oop['paradigm'], 'imp.frame@1');
      assert.equal(byId.has('oopnocap.oopnocap'), false, 'ungranted Ring 2 frame omitted');
      assert.equal(byId.has('oopmod.oopmod'), false, 'Ring 2 imp.module@1 stripped');
      assert.equal(byId.has('diff.diff'), true, 'compiled diff.diff page projected');
      assert.equal(byId.get('flywheel.glance')?.['paradigm'], 'imp.view@1', 'flywheel glance.view.json projected');
      assert.equal(byId.get('oopviews.pulse')?.['paradigm'], 'imp.view@1', 'custom plugin ui/views/*.view.json projected');
      assert.equal(byId.get('oopviews.deck')?.['paradigm'], 'imp.view@1', 'custom plugin widgets/*.view.json projected');
      assert.equal(byId.get('oopviews.tile')?.['paradigm'], 'imp.frame@1', 'custom plugin frame widget projected');
      assert.equal(byId.get('vc_local_brief')?.['paradigm'], 'imp.view@1', 'unmirrored <ui_dir>/widgets/*.view.json projected');
      assert.equal(clsList.find((r) => r.class['id'] === 'vc_local_brief')?.owner, 'local:widgets');
      for (const skipped of [
        'workbench.topbar', 'workbench.rail', 'workbench.bottombar', 'workbench.omnibox',
        'models.quota_pill', 'speech2text.mic', 'swarm.agents_pet',
        'views.catalog', 'views.host', 'views.dashboard', 'views.page',
        'oopviews.broken', 'oopviews.huge', 'oopviews.linked', 'oopviews.ghost', 'oopviews.exp',
        'vc_bad_local', 'vc_old', 'vc_dump', 'vc_sym',
      ]) {
        assert.equal(byId.has(skipped), false, `${skipped} must be omitted`);
      }
      const getViewsSelf = await apiRaw(freshSrv.baseUrl, 'GET', '/api/views/classes/views.views');
      assert.equal(getViewsSelf.status, 200, getViewsSelf.text);
      const tileRender = await apiRaw(freshSrv.baseUrl, 'GET', '/api/views/render?class_id=oopviews.tile');
      assert.equal(tileRender.status, 200, tileRender.text);
      assert.match(String(JSON.parse(tileRender.text)['src_module']), /export const ok = true/);

      const getSettings = await apiRaw(freshSrv.baseUrl, 'GET', '/api/views/classes/workbench.settings?include_revisions=true');
      assert.equal(getSettings.status, 200, getSettings.text);
      assert.equal(JSON.parse(getSettings.text)['active_version'], 1);

      const instRes = await apiRaw(freshSrv.baseUrl, 'GET', '/api/views/instances?surface=page&limit=200');
      assert.equal(instRes.status, 200, instRes.text);
      const insts = (JSON.parse(instRes.text)['instances'] as Array<{ instance: Record<string, unknown> }>).map((r) => r.instance);
      for (const [cid, nav, order] of expectedSix) {
        const inst = insts.find((i) => i['class_id'] === cid);
        assert.ok(inst, `missing projected page instance for ${cid}`);
        assert.equal(inst['surface'], 'page');
        const pl = inst['placement'] as Record<string, unknown>;
        assert.equal(pl['page_nav'], nav, cid);
        assert.equal(pl['order'], order, cid);
      }

      // 2. E_VIEW_CLASS_BUILTIN + strict G1 / OD-5(A) rejection on POST /api/views/classes.
      for (const [method, path, body, code] of [
        ['GET', '/api/views/classes/flywheel.flywheel/delete-plan', undefined, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes/flywheel.flywheel/delete', { plan_hash: '0'.repeat(64) }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes/flywheel.flywheel/revert', {}, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes/flywheel.flywheel/restore', {}, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes/swarm.chat/fork', { new_slug: 'chat-copy' }, 'E_CAPABILITY_DENIED'],
        ['POST', '/api/views/classes', { slug: 'flywheel.flywheel', title: 'Overwrite', paradigm: 'imp.markdown@1', spec: { content: 'x' } }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/instances', { class_id: 'flywheel.flywheel', workbench_id: 'default' }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/instances/vp_flywheel_flywheel/delete', {}, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes', { slug: 'bad-mod', title: 'Bad', paradigm: 'imp.module@1', spec: {} }, 'E_CAPABILITY_DENIED'],
        ['POST', '/api/views/classes', { slug: 'bad-taint', title: 'Bad', paradigm: 'imp.module@1', tainted: true, spec: {} }, 'E_TAINT_BLOCKED'],
        ['POST', '/api/views/classes', { slug: 'bad-repo', title: 'Bad', origin: 'workspace_repo', paradigm: 'imp.module@1', spec: {} }, 'E_TAINT_BLOCKED'],
        ['POST', '/api/views/classes', { slug: 'bad-bi', title: 'Bad', origin: 'builtin', plugin: 'views', paradigm: 'imp.markdown@1', spec: { content: 'x' } }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes', { slug: 'bad-pl', title: 'Bad', origin: 'plugin', plugin: 'views', paradigm: 'imp.markdown@1', spec: { content: 'x' } }, 'E_VIEW_CLASS_BUILTIN'],
        ['GET', '/api/views/classes/views.views/delete-plan', undefined, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes/views.views/delete', { plan_hash: '0'.repeat(64) }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes', { slug: 'views.views', title: 'Overwrite', paradigm: 'imp.markdown@1', spec: { content: 'x' } }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/instances', { class_id: 'views.views', workbench_id: 'default', surface: 'grid' }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/instances', { class_id: 'views.views', workbench_id: 'default', surface: 'split' }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/instances', { class_id: 'views.views', workbench_id: 'default', surface: 'inline' }, 'E_VIEW_CLASS_BUILTIN'],
        ['GET', '/api/views/classes/flywheel.glance/delete-plan', undefined, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes/flywheel.glance/delete', { plan_hash: '0'.repeat(64) }, 'E_VIEW_CLASS_BUILTIN'],
        ['POST', '/api/views/classes', { slug: 'flywheel.glance', title: 'Overwrite', paradigm: 'imp.markdown@1', spec: { content: 'x' } }, 'E_VIEW_CLASS_BUILTIN'],
        ['GET', '/api/views/classes/vc_local_brief/delete-plan', undefined, 'E_VIEW_CLASS_BUILTIN'],
      ] as const) {
        const r = await apiRaw(freshSrv.baseUrl, method, path, body);
        assert.equal(r.status, 403, `${method} ${path} expected 403, got ${r.status}: ${r.text}`);
        assert.match(r.text, new RegExp(code), `${method} ${path}: ${r.text}`);
      }

      // 3. Disabled plugins omitted cleanly (flywheel + models).
      const disCls = JSON.parse((await apiRaw(disSrv.baseUrl, 'GET', '/api/views/classes?limit=200')).text)['classes'] as Array<{ class: Record<string, unknown> }>;
      const disIds = new Set(disCls.map((r) => String(r.class['id'])));
      assert.equal(disIds.has('flywheel.flywheel'), false, 'disabled flywheel omitted');
      assert.equal(disIds.has('flywheel.glance'), false, 'disabled flywheel.glance omitted');
      assert.equal(disIds.has('models.quota'), false, 'disabled models/quota omitted');
      for (const keep of ['swarm.chat', 'tasks.tasks', 'swarm.agents', 'views.views', 'workbench.settings']) {
        assert.equal(disIds.has(keep), true, `enabled ${keep} retained`);
      }
      assert.equal((await apiRaw(disSrv.baseUrl, 'GET', '/api/views/classes/flywheel.flywheel')).status, 404);
      assert.equal((await apiRaw(disSrv.baseUrl, 'GET', '/api/views/render?class_id=flywheel.flywheel')).status, 404);
      assert.equal((await apiRaw(disSrv.baseUrl, 'POST', '/api/views/action', {
        class_id: 'flywheel.flywheel', method: 'flywheel.control.pause_dispatch', door: 'two-way', args: {},
      })).status, 404);
      assert.equal((await apiRaw(disSrv.baseUrl, 'GET', '/api/views/classes/flywheel.glance')).status, 404);
      const disInsts = JSON.parse((await apiRaw(disSrv.baseUrl, 'GET', '/api/views/instances?limit=200')).text)['instances'] as Array<{ instance: Record<string, unknown> }>;
      assert.equal(disInsts.some((r) => r.instance['id'] === 'vp_flywheel_flywheel' || r.instance['id'] === 'vp_models_quota'), false);

      // 4. Fresh-workbench UI: list, filter, inspect, configure (with toast), and open across 1440/443/375.
      const pBefore = pageErrors.length;
      const cBefore = consoleErrors.length;
      const hBefore = httpErrors.length;
      const assertNoOverflow = async (label: string): Promise<void> => {
        const ov = await ev<number>(`
          await new Promise((r) => requestAnimationFrame(r));
          return document.documentElement.scrollWidth - document.documentElement.clientWidth;
        `);
        assert.ok(ov <= 0, `horizontal overflow ${ov}px at ${label}`);
      };

      await setViewport(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${freshSrv.baseUrl}/?view=views` });
      await waitFor(`Boolean(document.querySelector('[data-class-id="workbench.settings"]'))`, 'fresh catalog lists workbench.settings');
      const rowAudit = await ev<Record<string, { text: string; delHidden: boolean; hasAdd: boolean; openHidden: boolean }>>(`
        const out = {};
        for (const r of document.querySelectorAll('[data-part="catalog-list"] [data-class-id]')) {
          out[r.dataset.classId] = {
            text: r.textContent || '',
            delHidden: Boolean(r.querySelector('[data-action="delete-class"]')?.hidden ?? true),
            hasAdd: Boolean(r.querySelector('[data-action="add-instance"]')),
            openHidden: Boolean(r.querySelector('[data-action="open-view"]')?.hidden ?? true),
          };
        }
        return out;
      `);
      for (const [cid, nav] of expectedSix) {
        const info = rowAudit[cid];
        assert.ok(info, `row missing for ${cid}`);
        assert.match(info.text, cid === 'flywheel.flywheel' ? /Plugin/ : /Built-in/);
        assert.doesNotMatch(info.text, /imp\.module@1/, `${cid} paradigm belongs in detail inspector`);
        assert.match(info.text, nav === 'actions' ? /Actions nav/ : nav === 'none' ? /Secondary page/ : /Primary nav/);
        assert.equal(info.delHidden, true, `${cid} delete button must be hidden`);
        assert.equal(info.hasAdd, false, `${cid} catalog row must omit add-instance`);
        assert.equal(info.openHidden, false, `${cid} open button must be visible`);
      }
      assert.ok(rowAudit['oopframe.oopframe'], 'oopframe row visible');
      assert.match(rowAudit['oopframe.oopframe']!.text, /Plugin/);
      assert.doesNotMatch(rowAudit['oopframe.oopframe']!.text, /imp\.frame@1/, 'oopframe paradigm belongs in detail inspector');
      assert.equal(rowAudit['oopframe.oopframe']!.delHidden, true);
      assert.equal('views.views' in rowAudit, true, 'views.views renders in catalog');
      assert.equal(rowAudit['flywheel.glance']?.hasAdd, false, 'flywheel.glance omits per-row add-instance (placed via detail/Dashboard)');
      assert.equal(rowAudit['flywheel.glance']?.delHidden, true, 'flywheel.glance immutable');
      assert.equal(rowAudit['flywheel.glance']?.openHidden, true, 'flywheel.glance not page-backed');
      assert.equal(rowAudit['vc_local_brief']?.delHidden, true, 'unmirrored local widget hides delete');
      assert.ok(rowAudit['oopviews.pulse'] && rowAudit['oopviews.deck'], 'custom plugin views render');
      await assertNoOverflow('fresh catalog 1440x900');

      // Unified filter bar: zero facet dropdowns; origin, status, and search tokens filter cleanly.
      assert.equal(await ev<number>(`return document.querySelectorAll('.vw-filter-bar imp-select').length;`), 0, 'zero imp-select in .vw-filter-bar');
      await setInputValue('[data-part="catalog-search"]', 'origin:plugin');
      await waitFor(`(() => { const ids = [...document.querySelectorAll('[data-part="catalog-list"] [data-class-id]')].map((e) => e.dataset.classId); return ids.includes('oopframe.oopframe') && !ids.includes('swarm.chat'); })()`, 'origin=plugin filter');
      await setInputValue('[data-part="catalog-search"]', 'origin:builtin');
      await waitFor(`Boolean(document.querySelector('[data-class-id="swarm.chat"]')) && !document.querySelector('[data-class-id="oopframe.oopframe"]')`, 'origin=builtin filter');
      await setInputValue('[data-part="catalog-search"]', 'status:trashed');
      await waitFor(`document.querySelectorAll('[data-part="catalog-list"] [data-class-id]').length === 0`, 'status=trashed empty');
      await trustedClick('[data-action="clear-filters"]');
      await waitFor(`Boolean(document.querySelector('[data-class-id="swarm.chat"]'))`, 'status=active restored');
      await setInputValue('[data-part="catalog-search"]', 'swarm');
      await waitFor(`(() => { const ids = [...document.querySelectorAll('[data-part="catalog-list"] [data-class-id]')].map((e) => e.dataset.classId); return ids.length === 3 && ids.includes('swarm.chat') && ids.includes('swarm.brief') && ids.includes('swarm.agents'); })()`, 'search=swarm');
      await setInputValue('[data-part="catalog-search"]', '');
      await waitFor(`Boolean(document.querySelector('[data-class-id="workbench.settings"]'))`, 'search cleared');

      // Inspect swarm.chat: non-recursive summary card + full metadata + no delete/edit/fork.
      await trustedClick('[data-class-id="swarm.chat"] [data-action="select-class"]');
      await waitFor(`Boolean(document.querySelector('[data-part="page-view-card"]'))`, 'swarm.chat page-view-card');
      assert.equal(
        await ev<number>(`return document.querySelectorAll('[data-part="view-surface"] [data-widget="views.catalog"], [data-part="view-surface"] iframe').length;`),
        0,
        'zero recursive shell-in-shell mounts',
      );
      await clickTab('[data-part="host-tabs"]', 'Inspect');
      await waitFor(`(document.querySelector('[data-part="host-inspect"]')?.textContent || '').includes('swarm.thread')`, 'swarm.chat inspect details');
      const insp = await ev<{ text: string; hasDel: boolean; hasEdit: boolean; hasFork: boolean }>(`
        const p = document.querySelector('[data-part="host-inspect"]');
        return {
          text: p?.textContent || '',
          hasDel: Boolean(p?.querySelector('[data-action="delete-class"]')),
          hasEdit: Boolean(p?.querySelector('[data-action="edit-class"]')),
          hasFork: Boolean(p?.querySelector('[data-action="fork-class"]')),
        };
      `);
      for (const needle of ['swarm.chat', 'imp.module@1', 'ring1a (first-party)', 'swarm.thread', 'Capabilities', 'Shared reads', 'Compiled builtin views cannot be deleted (E_VIEW_CLASS_BUILTIN)']) {
        assert.ok(insp.text.includes(needle), `inspect missing ${needle}`);
      }
      assert.equal(insp.hasDel, false);
      assert.equal(insp.hasEdit, false);
      assert.equal(insp.hasFork, false);
      await assertNoOverflow('inspect 1440x900');
      await trustedClick('[data-class-id="oopframe.oopframe"] [data-action="select-class"]');
      await clickTab('[data-part="host-tabs"]', 'Inspect');
      await waitFor(`(document.querySelector('[data-part="host-inspect"]')?.textContent || '').includes('imp.frame@1')`, 'oopframe inspect shows imp.frame@1');

      // Self-referential views.views: non-recursive summary/inspect/configure (tab/origin/status/workbench/q) + Undo + loop-free Open view.
      await trustedClick('[data-class-id="views.views"] [data-action="select-class"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'views.views' && (document.querySelector('[data-part="page-view-card"]')?.textContent || '').includes('views.catalog')`, 'views.views page-view-card');
      assert.equal(
        await ev<number>(`return document.querySelectorAll('[data-part="view-surface"] [data-widget="views.catalog"], [data-part="view-surface"] [data-part="catalog-list"], [data-part="view-surface"] iframe').length;`),
        0,
        'zero nested views.catalog mounts inside views.host',
      );
      await clickTab('[data-part="host-tabs"]', 'Inspect');
      await waitFor(`(document.querySelector('[data-part="host-inspect"]')?.textContent || '').includes('views.host')`, 'views.views inspect details');
      const vvInsp = await ev<{ text: string; hasDel: boolean; hasEdit: boolean; hasFork: boolean }>(`
        const p = document.querySelector('[data-part="host-inspect"]');
        return {
          text: p?.textContent || '',
          hasDel: Boolean(p?.querySelector('[data-action="delete-class"]')),
          hasEdit: Boolean(p?.querySelector('[data-action="edit-class"]')),
          hasFork: Boolean(p?.querySelector('[data-action="fork-class"]')),
        };
      `);
      assert.ok(vvInsp.text.includes('E_VIEW_CLASS_BUILTIN'));
      assert.ok(vvInsp.text.includes('Views catalog, multi-instance dashboard, inspector, and lifecycle controls.'), `views.views inspect description: ${vvInsp.text}`);
      assert.doesNotMatch(vvInsp.text, /\bclass(?:es)?\b/i, `views.views inspect leaked class wording: ${vvInsp.text}`);
      assert.equal(vvInsp.hasDel || vvInsp.hasEdit || vvInsp.hasFork, false);
      await clickTab('[data-part="host-tabs"]', 'Configure');
      await waitFor(`Boolean(document.querySelector('[data-part="page-config-form"] [data-part="param-workbench"]'))`, 'views.views config form');
      const vvParams = await ev<string[]>(`return [...document.querySelectorAll('[data-part="page-config-form"] [data-part^="param-"]')].map((e) => e.dataset.part.slice(6)).sort();`);
      assert.deepEqual(vvParams, ['origin', 'q', 'status', 'tab', 'workbench']);
      await setInputValue('[data-part="page-config-form"] [data-part="param-origin"]', 'builtin');
      await setInputValue('[data-part="page-config-form"] [data-part="param-workbench"]', 'ops');
      await setInputValue('[data-part="page-config-form"] [data-part="param-q"]', 'glance');
      await trustedClick('[data-action="save-page-defaults"]');
      await waitFor(`[...document.querySelectorAll('imp-toast')].some((t) => (t.textContent || '').includes('Saved Views defaults') && t.hasAttribute('undo'))`, 'save Views defaults toast with Undo');
      await clickTab('[data-part="host-tabs"]', 'Preview');
      await waitFor(`(() => { const t = document.querySelector('[data-part="page-view-card"]')?.textContent || ''; return t.includes('origin=builtin') && t.includes('workbench=ops') && t.includes('q=glance') && !t.includes('view_id='); })()`, 'views.views preview route reflects defaults without view_id');
      await trustedClick('[data-action="surface-open-view"]');
      await waitFor(`(() => { const p = new URLSearchParams(location.search); return p.get('view') === 'views' && !p.has('view_id') && !p.has('section') && p.get('origin') === 'builtin' && p.get('workbench') === 'ops' && p.get('q') === 'glance'; })()`, 'views.views Open view applies defaults and clears view_id');
      await waitFor(`Boolean(document.querySelector('[data-class-id="flywheel.glance"]')) && !document.querySelector('[data-class-id="swarm.chat"]')`, 'catalog filtered by views.views defaults');

      // Prebuilt declarative flywheel.glance: live preview, 1-click Fork, and Instantiate (Add to dashboard).
      await trustedClick('[data-class-id="flywheel.glance"] [data-action="select-class"]');
      await waitFor(`(document.querySelector('[data-part="view-surface"]')?.textContent || '').includes('Awaiting snapshot')`, 'flywheel.glance live preview');
      await clickTab('[data-part="host-tabs"]', 'Inspect');
      await waitFor(`(document.querySelector('[data-part="host-inspect"]')?.textContent || '').includes('flywheel.glance')`, 'flywheel.glance inspect');
      assert.equal(await ev<boolean>(`const p = document.querySelector('[data-part="host-inspect"]'); return Boolean(p?.querySelector('[data-action="fork-class"]')) && !p?.querySelector('[data-action="delete-class"]') && !p?.querySelector('[data-action="edit-class"]');`), true);
      await clickTab('[data-part="host-tabs"]', 'Preview');
      await trustedClick('[data-action="host-fork-class"]');
      await waitFor(`Boolean(document.querySelector('[data-part="views-fork-dialog"] [data-part="fork-slug"]'))`, 'fork dialog open');
      await setInputValue('[data-part="views-fork-dialog"] [data-part="fork-slug"]', 'fw-glance-copy');
      await trustedClick('[data-action="confirm-fork"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'vc_fw-glance-copy'`, 'forked to vc_fw-glance-copy');
      const forkGet = JSON.parse((await apiRaw(freshSrv.baseUrl, 'GET', '/api/views/classes/vc_fw-glance-copy')).text);
      assert.equal(forkGet['record']['class']['origin'], 'user');
      assert.equal(forkGet['record']['class']['ring'], 'ring3a');
      await trustedClick('[data-class-id="flywheel.glance"] [data-action="select-class"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'flywheel.glance' && Boolean(document.querySelector('[data-action="host-add-instance"]'))`, 're-select flywheel.glance');
      assert.deepEqual(
        await ev<{ text: string; iconOnly: boolean }>(`const b = document.querySelector('[data-action="host-add-instance"]'); return { text: (b?.textContent || '').trim(), iconOnly: Boolean(b?.hasAttribute('icon-only')) };`),
        { text: 'Add to dashboard', iconOnly: false },
      );
      await trustedClick('[data-action="host-add-instance"]');
      await waitFor(`(() => { const p = new URLSearchParams(location.search); return p.get('tab') === 'dashboard' && (p.get('view_id') || '').startsWith('vi_'); })()`, 'flywheel.glance instantiated on dashboard');

      // Live plugin disable/enable via /api/plugins/{name}/toggle revalidates catalog over SSE.
      await trustedClick('[data-widget="views.host"] [data-action="close-detail"]');
      await waitFor(`!new URLSearchParams(location.search).has('view_id')`, 'dashboard detail closed');
      await clickTab('[data-part="catalog-tabs"]', 'Catalog');
      await waitFor(`new URLSearchParams(location.search).get('tab') === 'catalog' && Boolean(document.querySelector('[data-part="catalog-search"]'))`, 'back on catalog tab');
      await setInputValue('[data-part="catalog-search"]', '');
      await waitFor(`Boolean(document.querySelector('[data-class-id="oopviews.pulse"]'))`, 'oopviews.pulse visible before toggle');
      assert.equal((await apiRaw(freshSrv.baseUrl, 'POST', '/api/plugins/oopviews/toggle', { enabled: false })).status, 200);
      await waitFor(`!document.querySelector('[data-class-id="oopviews.pulse"]')`, 'oopviews.pulse dropped live on disable');
      assert.equal((await apiRaw(freshSrv.baseUrl, 'POST', '/api/plugins/oopviews/toggle', { enabled: true })).status, 200);
      await waitFor(`Boolean(document.querySelector('[data-class-id="oopviews.pulse"]'))`, 'oopviews.pulse restored live on enable');

      // Configure tasks.tasks URL/filter defaults -> toast + updated Preview route -> 1-tap Open view.
      await trustedClick('[data-class-id="tasks.tasks"] [data-action="select-class"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'tasks.tasks'`, 'tasks.tasks selected');
      await clickTab('[data-part="host-tabs"]', 'Configure');
      await waitFor(`Boolean(document.querySelector('[data-part="page-config-form"] [data-part="param-status"]'))`, 'tasks page config form');
      await setInputValue('[data-part="page-config-form"] [data-part="param-status"]', 'todo');
      await setInputValue('[data-part="page-config-form"] [data-part="param-q"]', 'alpha');
      await trustedClick('[data-action="save-page-defaults"]');
      await waitFor(`[...document.querySelectorAll('imp-toast')].some((t) => (t.textContent || '').includes('Saved Tasks defaults'))`, 'save defaults toast');
      await clickTab('[data-part="host-tabs"]', 'Preview');
      await waitFor(`(() => { const t = document.querySelector('[data-part="page-view-card"]')?.textContent || ''; return t.includes('status=todo') && t.includes('q=alpha'); })()`, 'preview route reflects saved defaults');
      await trustedClick('[data-action="surface-open-view"]');
      await waitFor(`(() => { const p = new URLSearchParams(location.search); return p.get('view') === 'tasks' && p.get('status') === 'todo' && p.get('q') === 'alpha'; })()`, 'opened tasks with configured params');

      // Mobile/compact viewports (443x862 and 375x812): list all 6, inspect/open, 0px overflow.
      for (const [w, h, targetCid, targetView] of [
        [443, 862, 'flywheel.flywheel', 'flywheel'],
        [375, 812, 'workbench.settings', 'settings'],
      ] as const) {
        await setViewport(w, h, true);
        await cdp.send('Page.navigate', { url: `${freshSrv.baseUrl}/?view=views` });
        await waitFor(`Boolean(document.querySelector('[data-class-id="${targetCid}"]'))`, `catalog ${w}x${h}`);
        const count = await ev<number>(`return ${JSON.stringify(expectedSix.map(([id]) => id))}.filter((id) => document.querySelector('[data-class-id="' + id + '"]')).length;`);
        assert.equal(count, expectedSix.length, `all ${expectedSix.length} nav views listed at ${w}x${h}`);
        await assertNoOverflow(`catalog ${w}x${h}`);
        await trustedClick(`[data-class-id="${targetCid}"] [data-action="select-class"]`);
        if (targetCid === 'flywheel.flywheel') {
          await waitFor(`Boolean(document.querySelector('.vw-doc-mount [data-node-id="verdict_banner"]'))`, `host ${targetCid} ${w}x${h}`);
          await assertNoOverflow(`host ${targetCid} ${w}x${h}`);
          await trustedClick('[data-widget="views.host"] [data-action="open-view"]');
        } else {
          await waitFor(`Boolean(document.querySelector('[data-part="page-view-card"]'))`, `host ${targetCid} ${w}x${h}`);
          await assertNoOverflow(`host ${targetCid} ${w}x${h}`);
          await trustedClick('[data-action="surface-open-view"]');
        }
        await waitFor(`new URLSearchParams(location.search).get('view') === '${targetView}'`, `opened ${targetView} at ${w}x${h}`);
      }

      assert.deepEqual(pageErrors.slice(pBefore), [], 'zero task-357 page errors');
      assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero task-357 console errors');
      assert.deepEqual(httpErrors.slice(hBefore), [], 'zero task-357 HTTP >= 400 errors');
    } finally {
      await Promise.all([freshSrv.stop(), disSrv.stop()]);
      await rmDirAsync(extTmp);
    }
  });

  it('10b. unifies catalog filtering into a single-row <imp-filter-box> + omnibox ? shortcuts (tokens, deep links, SSE, a11y)', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;

    // Seed isolated classes covering user/repo, active/deprecated/trashed, and literal foo:bar text.
    const fbSrv = await startServer(SERVER_BIN!, true);
    const fbApi = async (method: string, path: string, body?: unknown): Promise<Record<string, unknown>> => {
      const r = await apiRaw(fbSrv.baseUrl, method, path, body);
      assert.ok(r.status >= 200 && r.status < 300, `${method} ${path} -> ${r.status}: ${r.text}`);
      return r.json ?? {};
    };
    try {
      await fbApi('POST', '/api/views/classes', {
        slug: 'fb-alpha', title: 'Alpha Beacon', description: 'Tracks foo:bar metrics',
        paradigm: 'imp.markdown@1', spec: { content: 'Alpha' },
      });
      await fbApi('POST', '/api/views/classes', {
        slug: 'fb-dep', title: 'Deprecated Digest', deprecated: true,
        paradigm: 'imp.markdown@1', spec: { content: 'Old' },
      });
      await fbApi('POST', '/api/views/classes', {
        slug: 'fb-repo', title: 'Repo Radar', origin: 'workspace_repo', tainted: true,
        paradigm: 'imp.markdown@1', spec: { content: 'Repo' },
      });
      await fbApi('POST', '/api/views/classes', {
        slug: 'fb-trash', title: 'Trashed Note', description: 'Archived foo entry',
        paradigm: 'imp.markdown@1', spec: { content: 'Trash' },
      });
      const plan = await fbApi('GET', '/api/views/classes/vc_fb-trash/delete-plan?instance_policy=block_if_active&data_policy=trash_then_purge');
      await fbApi('POST', '/api/views/classes/vc_fb-trash/delete', {
        plan_hash: plan['plan_hash'], instance_policy: 'block_if_active', data_policy: 'trash_then_purge',
      });

      const listIds = () => ev<string[]>(`return [...document.querySelectorAll('[data-part="catalog-list"] [data-class-id]')].map((e) => e.dataset.classId);`);
      await setViewport(443, 862, true);
      await cdp.send('Page.navigate', { url: `${fbSrv.baseUrl}/?view=views` });
      await waitFor(`Boolean(document.querySelector('[data-class-id="vc_fb-alpha"]'))`, 'catalog loaded');

      // Default view shows only active classes (hides deprecated & trashed); trashed is already loaded in hub state.
      const initIds = await listIds();
      assert.ok(initIds.includes('vc_fb-alpha') && initIds.includes('vc_fb-repo') && initIds.includes('swarm.chat'));
      assert.ok(!initIds.includes('vc_fb-dep') && !initIds.includes('vc_fb-trash'));

      // Zero <imp-select> dropdowns in .vw-filter-bar, <imp-filter-box> mounted, no spurious active-filter pill.
      const chrome = await ev<{ selects: number; tag: string; open: boolean; pill: boolean; hasOrigin: boolean; hasStatus: boolean; hasPopover: boolean }>(`
        const fb = document.querySelector('[data-part="catalog-search"]');
        return {
          selects: document.querySelectorAll('.vw-filter-bar imp-select, .vw-filter-bar select').length,
          tag: fb?.tagName || '',
          open: Boolean(fb?.open && !fb?.hidden),
          pill: Boolean(document.querySelector('[data-part="active-filters"]:not([hidden]) [data-part="active-filter"][data-scope-id="views"]')),
          hasOrigin: Boolean(document.querySelector('[data-part="catalog-origin"]')),
          hasStatus: Boolean(document.querySelector('[data-part="catalog-status"]')),
          hasPopover: Boolean(document.querySelector('[data-part="catalog-filter-popover"]')),
        };
      `);
      assert.deepEqual(chrome, { selects: 0, tag: 'IMP-FILTER-BOX', open: true, pill: false, hasOrigin: false, hasStatus: false, hasPopover: false });

      // Single-row compact layout, 0px overflow, >= 44px coarse targets, >= 11px font floor, LTR/RTL, dark/light.
      for (const [w, h, mobile] of [[375, 812, true], [443, 862, true], [1024, 768, false], [1440, 900, false]] as const) {
        await setViewport(w, h, mobile);
        for (const dir of ['ltr', 'rtl'] as const) {
          for (const theme of ['terminal-one-dark', 'warm-paper'] as const) {
            await ev(`
              document.documentElement.dir = ${JSON.stringify(dir)};
              document.documentElement.dataset.theme = ${JSON.stringify(theme)};
              await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            `);
            const m = await ev<{
              barH: number; rowH: number; btnH: number; btnW: number; sameLine: boolean;
              docOv: number; barOv: number; scVis: boolean; inpH: number; minFs: number;
              fg: string; bg: string;
            }>(`
              const bar = document.querySelector('.vw-filter-bar');
              const inp = bar.querySelector('imp-input');
              const sc = bar.querySelector('[data-part="shortcuts"]');
              const btn = bar.querySelector('[data-action="toggle-filter-shortcuts"]');
              const ctrl = bar.querySelector('imp-input [data-part="control"]');
              const br = bar.getBoundingClientRect();
              const rr = inp.getBoundingClientRect();
              const tr = btn.getBoundingClientRect();
              const cr = ctrl.getBoundingClientRect();
              const ccs = getComputedStyle(ctrl);
              const ics = getComputedStyle(inp);
              return {
                barH: br.height, rowH: rr.height, btnH: tr.height, btnW: tr.width,
                sameLine: Math.abs((rr.top + rr.height / 2) - (tr.top + tr.height / 2)) <= 4 && br.height <= Math.max(rr.height, tr.height) + 2,
                docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
                barOv: Math.max(0, bar.scrollWidth - bar.clientWidth),
                scVis: Boolean(sc && getComputedStyle(sc).display !== 'none'),
                inpH: cr.height,
                minFs: parseFloat(ccs.fontSize),
                fg: ccs.color, bg: ics.backgroundColor,
              };
            `);
            const tag = `${w}x${h} ${dir} ${theme}`;
            assert.equal(m.sameLine, true, `single-row filter bar at ${tag}: ${JSON.stringify(m)}`);
            assert.equal(m.scVis, false, `shortcuts collapsed at rest at ${tag}`);
            assert.equal(m.docOv, 0, `0px doc overflow at ${tag}`);
            assert.ok(m.barOv <= 1, `0px filter bar overflow at ${tag}: ${m.barOv}`);
            assert.ok(m.minFs >= 11, `font floor >= 11px at ${tag}: ${m.minFs}`);
            assert.ok(m.fg && m.bg && m.fg !== m.bg, `distinct fg/bg at ${tag}`);
            if (mobile) {
              assert.ok(m.inpH >= 43.5 && m.btnH >= 43.5 && m.btnW >= 43.5, `>= 44px touch targets at ${tag}: ${JSON.stringify(m)}`);
            }
          }
        }
      }
      await ev(`document.documentElement.dir = 'ltr'; document.documentElement.dataset.theme = 'terminal-one-dark';`);
      await setViewport(443, 862, true);

      // Optional screenshot capture for visual inspection when IMP_VIEWS_SHOT_DIR is set.
      const shotDir = process.env['IMP_VIEWS_SHOT_DIR']?.trim();
      if (shotDir) {
        mkdirSync(shotDir, { recursive: true });
        const png = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(shotDir, 'views_filter_443x862.png'), Buffer.from(String(png['data']), 'base64'));
      }

      // Structured tokens + aliases + multi-word free text + unknown foo:bar + URL sync.
      await setInputValue('[data-part="catalog-search"]', 'is:trashed');
      await waitFor(`new URLSearchParams(location.search).get('status') === 'trashed' && !new URLSearchParams(location.search).get('q')`, 'is:trashed URL sync');
      assert.deepEqual(await listIds(), ['vc_fb-trash']);

      await setInputValue('[data-part="catalog-search"]', 'status:deprecated');
      await waitFor(`new URLSearchParams(location.search).get('status') === 'deprecated'`, 'status:deprecated URL sync');
      assert.deepEqual(await listIds(), ['vc_fb-dep']);

      await setInputValue('[data-part="catalog-search"]', 'status:all');
      await waitFor(`new URLSearchParams(location.search).get('status') === 'all'`, 'status:all URL sync');
      const allIds = await listIds();
      assert.ok(allIds.includes('vc_fb-alpha') && allIds.includes('vc_fb-dep') && allIds.includes('vc_fb-trash'));

      await setInputValue('[data-part="catalog-search"]', 'ORIGIN:repo');
      await waitFor(`new URLSearchParams(location.search).get('origin') === 'workspace_repo' && !new URLSearchParams(location.search).get('status')`, 'origin:repo URL sync');
      assert.deepEqual(await listIds(), ['vc_fb-repo']);

      await setInputValue('[data-part="catalog-search"]', 'origin:user alpha foo:bar');
      await waitFor(`(() => { const p = new URLSearchParams(location.search); return p.get('origin') === 'user' && p.get('q') === 'alpha foo:bar'; })()`, 'multi-word + unknown token URL sync');
      assert.deepEqual(await listIds(), ['vc_fb-alpha']);

      // Clearable input (x) button resets both text and facet filters in one tap (and meets >= 44px on mobile).
      const clrRect = await ev<{ w: number; h: number }>(`
        const r = document.querySelector('[data-part="catalog-search"] [data-part="clear"]').getBoundingClientRect();
        return { w: r.width, h: r.height };
      `);
      assert.ok(clrRect.w >= 43.5 && clrRect.h >= 43.5, `clear button >= 44px: ${JSON.stringify(clrRect)}`);
      await trustedClick('[data-part="catalog-search"] [data-part="clear"]');
      await waitFor(`(() => { const p = new URLSearchParams(location.search); return !p.get('origin') && !p.get('status') && !p.get('q'); })()`, 'clear button resets URL');
      assert.ok((await listIds()).includes('swarm.chat'));

      // Deep-link hydration without lost filters or duplicate tokens + filtered-empty Clear filter CTA.
      await cdp.send('Page.navigate', { url: `${fbSrv.baseUrl}/?view=views&origin=plugin&status=trashed&q=origin:plugin%20foo` });
      await waitFor(`Boolean(document.querySelector('[data-action="clear-filters"]'))`, 'deep-link filtered empty');
      const hydrated = await ev<{ val: string; cta: string; pill: string }>(`
        return {
          val: document.querySelector('[data-part="catalog-search"] input')?.value || '',
          cta: (document.querySelector('[data-action="clear-filters"]')?.textContent || '').trim(),
          pill: (document.querySelector('[data-part="active-filter"][data-scope-id="views"] .imp-wb-active-filter-label')?.textContent || '').trim(),
        };
      `);
      assert.equal(hydrated.val, 'origin:plugin status:trashed foo');
      assert.equal(hydrated.cta, 'Clear filter');
      assert.equal(hydrated.pill, 'foo \u00b7 Plugin \u00b7 Trashed');
      await trustedClick('[data-action="clear-filters"]');
      await waitFor(`Boolean(document.querySelector('[data-class-id="vc_fb-alpha"]')) && !new URLSearchParams(location.search).get('origin') && !new URLSearchParams(location.search).get('status') && !new URLSearchParams(location.search).get('q')`, 'Clear filter resets all');

      // On-demand <imp-filter-box> shortcut chips (touch targets, font floor, toggle, Escape clear + collapse).
      await trustedClick('[data-action="toggle-filter-shortcuts"]');
      await waitFor(`document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-expanded') === 'true'`, 'shortcuts expanded');
      const chipAudit = await ev<{ ids: string[]; small: string[]; tinyFs: number[]; docOv: number }>(`
        const chips = [...document.querySelectorAll('[data-part="catalog-search"] [data-part="shortcut"]')];
        const small = [];
        const tinyFs = [];
        for (const c of chips) {
          const b = c.querySelector('.imp-chip-btn') || c;
          // Chips paint a compact pill; ::after extends the tappable box to 44px.
          const hit = getComputedStyle(b, '::after');
          const box = b.getBoundingClientRect();
          const r = { width: Math.max(box.width, parseFloat(hit.width) || 0), height: Math.max(box.height, parseFloat(hit.height) || 0) };
          if (r.width < 43.5 || r.height < 43.5) small.push(c.dataset.shortcutId + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
          const fs = parseFloat(getComputedStyle(b).fontSize);
          if (fs < 11) tinyFs.push(fs);
        }
        return {
          ids: chips.map((c) => c.dataset.shortcutId || ''),
          small, tinyFs,
          docOv: Math.max(0, document.documentElement.scrollWidth - document.documentElement.clientWidth),
        };
      `);
      assert.deepEqual(chipAudit.ids, ['origin:user', 'origin:builtin', 'origin:plugin', 'origin:workspace_repo', 'status:deprecated', 'status:trashed', 'status:all']);
      assert.deepEqual(chipAudit.small, [], 'shortcut chips >= 44px on mobile');
      assert.deepEqual(chipAudit.tinyFs, [], 'shortcut chips >= 11px font');
      assert.equal(chipAudit.docOv, 0, '0px overflow with shortcuts expanded');
      if (shotDir) {
        const png = await cdp.send('Page.captureScreenshot', { format: 'png' });
        writeFileSync(join(shotDir, 'views_filter_443x862_open.png'), Buffer.from(String(png['data']), 'base64'));
      }
      await trustedClick('[data-part="catalog-search"] [data-shortcut-id="status:trashed"] .imp-chip-btn');
      // URL updates synchronously; ImpFilterBox -> ImpInput -> <input>.value settles across P1 rAFs.
      await waitFor(
        `new URLSearchParams(location.search).get('status') === 'trashed' && document.querySelector('[data-part="catalog-search"] input')?.value === 'status:trashed'`,
        'shortcut chip sets status=trashed and syncs filter input',
      );
      assert.deepEqual(await listIds(), ['vc_fb-trash']);
      assert.equal(await ev<string>(`return document.querySelector('[data-part="catalog-search"] input')?.value || '';`), 'status:trashed');
      assert.equal(await ev<string>(`return getComputedStyle(document.querySelector('[data-part="catalog-search"]'), '::after').content;`), 'none', 'active dot stays scoped to toggle button');

      // First Escape clears filter; second Escape collapses shortcuts while keeping <imp-filter-box> open.
      await ev(`document.querySelector('[data-part="catalog-search"] input')?.focus();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await waitFor(`!new URLSearchParams(location.search).get('status') && document.querySelector('[data-part="catalog-search"] input')?.value === ''`, 'first Escape clears');
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await waitFor(`document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-expanded') === 'false'`, 'second Escape collapses shortcuts');
      assert.equal(await ev<boolean>(`const fb = document.querySelector('[data-part="catalog-search"]'); return Boolean(fb?.open && !fb?.hidden);`), true);

      // Workbench omnibox `?` page search exposes the same facet shortcuts & clears cleanly.
      await trustedClick('#workbench-omnibox [data-part="input"]');
      await cdp.send('Input.insertText', { text: '?' });
      await waitFor(`Boolean(document.querySelector('#workbench-omnibox[data-page-search][data-search-view="views"] [data-part="page-filters"] [data-shortcut-id="status:deprecated"]'))`, 'omnibox ? surfaces Views shortcuts');
      await ev(`document.querySelector('#workbench-omnibox[data-page-search] [data-shortcut-id="status:deprecated"]')?.scrollIntoView({ inline: 'nearest', block: 'nearest' });`);
      await trustedClick('#workbench-omnibox[data-page-search] [data-shortcut-id="status:deprecated"]');
      await waitFor(`!document.querySelector('#workbench-omnibox[data-page-search]') && new URLSearchParams(location.search).get('status') === 'deprecated'`, 'omnibox ? shortcut applies status=deprecated');
      assert.deepEqual(await listIds(), ['vc_fb-dep']);
      await trustedClick('[data-part="active-filters"] [data-action="clear-active-filter"][data-scope-id="views"]');
      await waitFor(`!new URLSearchParams(location.search).get('status') && Boolean(document.querySelector('[data-class-id="vc_fb-alpha"]'))`, 'omnibox pill clears filter');

      // preserveDom keeps raw alias/trailing-space value, focus, caret selection, and CLS <= 0.01 across SSE + URL echo.
      await ev(`
        const inp = document.querySelector('[data-part="catalog-search"] input');
        inp.focus();
        inp.value = 'origin:repo ';
        inp.setSelectionRange(3, 7);
        inp.dispatchEvent(new Event('input', { bubbles: true }));
      `);
      await waitFor(`new URLSearchParams(location.search).get('origin') === 'workspace_repo'`, 'debounced URL echo');
      await ev(`
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        window.__vwCls = 0;
        window.__vwPo = new PerformanceObserver((l) => {
          for (const e of l.getEntries()) if (!e.hadRecentInput) window.__vwCls += e.value;
        });
        window.__vwPo.observe({ type: 'layout-shift', buffered: false });
      `);
      await fbApi('POST', '/api/views/classes', {
        slug: 'fb-repo-sse', title: 'Repo SSE', origin: 'workspace_repo', tainted: true,
        paradigm: 'imp.markdown@1', spec: { content: 'Live' },
      });
      await waitFor(`Boolean(document.querySelector('[data-class-id="vc_fb-repo-sse"]'))`, 'SSE repo class visible');
      const sseState = await ev<{ focused: boolean; val: string; start: number | null; end: number | null; cls: number }>(`
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const inp = document.querySelector('[data-part="catalog-search"] input');
        const out = { focused: document.activeElement === inp, val: inp.value, start: inp.selectionStart, end: inp.selectionEnd };
        inp.blur();
        await new Promise((r) => requestAnimationFrame(r));
        inp.focus();
        await new Promise((r) => requestAnimationFrame(r));
        window.__vwPo?.disconnect();
        return { ...out, cls: window.__vwCls };
      `);
      assert.equal(sseState.focused, true);
      assert.equal(sseState.val, 'origin:repo ');
      assert.equal(sseState.start, 3);
      assert.equal(sseState.end, 7);
      assert.ok(sseState.cls <= 0.01, `CLS <= 0.01 across SSE: ${sseState.cls}`);

      assert.deepEqual(pageErrors.slice(pBefore), [], 'zero filter-bar page errors');
      assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero filter-bar console errors');
      assert.deepEqual(httpErrors.slice(hBefore), [], 'zero filter-bar HTTP >= 400 errors');
    } finally {
      await fbSrv.stop();
    }
  });

  it('11. M3: cross-view selection + cycle rejection, overlays + class-delete cleanup, owns_trigger auto-sleep & reap, LKG pin + migration, staged widening confirm-gate, offline E_OFFLINE_ONE_WAY, and responsive viewports', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;

    // Seed shared task node (must remain untouched on class deletion).
    const sharedTask = await apiJson('POST', '/api/tasks', {
      title: 'Shared M3 task',
      status: 'todo',
      priority: 1,
      allow_unbound: true,
    });
    const sharedId = String(((sharedTask['task'] as Record<string, unknown> | undefined)?.['id']) ?? sharedTask['id']);
    assert.ok(sharedId.length > 0, 'seeded shared task id');

    // Create M3 View Class with params, overlays enabled, and shared_reads on `task`.
    const m3Spec = {
      schemaVersion: 1,
      id: 'm3-hub',
      title: 'M3 Hub',
      params: { status_filter: { default: 'all' }, selected_id: { default: '' } },
      capabilities: { capabilities: ['ui.read', 'state.read'], reads: ['*'] },
      root: {
        id: 'root', tag: 'imp-stack', props: { direction: 'column', gap: '2' },
        children: [{ id: 'info', tag: 'imp-callout', props: { tone: 'info', title: 'M3 Hub' } }],
      },
    };
    const clsSave = await apiJson('POST', '/api/views/classes', {
      slug: 'm3-hub',
      title: 'M3 Hub',
      paradigm: 'imp.doc@1',
      spec: m3Spec,
      params_schema: {
        status_filter: { type: 'string', default: 'all', enum: ['all', 'open', 'blocked'] },
        legacy_mode: { type: 'string', required: true },
      },
      capabilities: { capabilities: ['ui.read', 'state.read'], reads: ['*'] },
      data_ownership: {
        shared_reads: [{ kind: 'nodes', tags: ['task'] }],
        owned_data: { annotations_enabled: true, saved_filters_enabled: true },
      },
    });
    const clsRec = clsSave['record'] as Record<string, unknown>;
    assert.ok(clsRec);

    // Create source + follower sibling dashboard instances + verify live selection & param link + cycle rejection.
    const srcInst = await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_m3-hub', workbench_id: 'default', surface: 'grid', title_override: 'M3 Source',
      param_values: { status_filter: 'blocked', legacy_mode: 'fast' },
    });
    const srcId = String((srcInst['instance'] as Record<string, unknown>)['id']);
    const dstInst = await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_m3-hub', workbench_id: 'default', surface: 'grid', title_override: 'M3 Follower',
      param_values: { status_filter: 'all', legacy_mode: 'custom' },
      follows_selection_of: srcId,
      link_bindings: [{ from_instance: srcId, source_key: 'status_filter', target_param: 'status_filter' }],
    });
    const dstId = String((dstInst['instance'] as Record<string, unknown>)['id']);
    assert.equal(dstInst['follows_selection_of'], srcId);

    const cycRes = await apiRaw(srv.baseUrl, 'POST', `/api/views/instances/${encodeURIComponent(srcId)}`, {
      follows_selection_of: dstId,
    });
    assert.equal(cycRes.status, 400, `expected 400 cycle: ${cycRes.status} ${cycRes.text}`);
    assert.match(cycRes.text, /E_VIEW_LINK_CYCLE/);

    const selRes = await apiJson('POST', `/api/views/instances/${encodeURIComponent(srcId)}/select`, {
      selection: [{ id: sharedId, field: 'status_filter', value: 'blocked' }],
    });
    assert.deepEqual(selRes['follower_instance_ids'], [dstId]);

    const openViews = async (query: string): Promise<void> => {
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/${query}` });
    };

    await openViews('?view=views&tab=dashboard');
    await waitFor(
      `document.querySelector('[data-instance-id=${JSON.stringify(dstId)}] [data-part="view-surface"]')?.getAttribute('data-active-selection') === ${JSON.stringify(sharedId)}`,
      'follower tile reflects cross-filtered selection',
    );
    assert.equal(
      await ev<string | null>(`return document.querySelector('[data-instance-id=${JSON.stringify(dstId)}] [data-part="view-surface"]')?.getAttribute('data-linked-from') ?? null;`),
      srcId,
    );

    // Overlays: annotation + saved filter + rollup (ETag 304 on list).
    const annSave = await apiJson('POST', '/api/views/annotations', {
      class_id: 'vc_m3-hub', instance_id: srcId, target_id: sharedId, note: 'Track closely', starred: true,
    });
    assert.equal(annSave['created'], true);
    const annGet = await apiRaw(srv.baseUrl, 'GET', '/api/views/annotations?class_id=vc_m3-hub');
    assert.equal(annGet.status, 200);
    const annEtag = annGet.headers.get('etag') ?? '';
    assert.ok(annEtag.startsWith('W/'));
    assert.equal((await apiRaw(srv.baseUrl, 'GET', '/api/views/annotations?class_id=vc_m3-hub', undefined, { 'if-none-match': annEtag })).status, 304);

    const sfSave = await apiJson('POST', '/api/views/saved-filters', {
      class_id: 'vc_m3-hub', instance_id: srcId, name: 'Blocked only', filters: { status_filter: 'blocked' },
    });
    assert.equal(sfSave['created'], true);
    const rolSave = await apiJson('POST', '/api/views/rollups', {
      class_id: 'vc_m3-hub', name: 'tasks_by_status', grain: 'status',
      source_query: { tags: ['task'], group_by: 'status', limit: 100, metrics: [{ id: 'n', agg: 'count' }] },
    });
    assert.equal(rolSave['created'], true);

    // owns_trigger: starts auto-sleeping (0 attachments), wakes on presence=true, sleeps on presence=false.
    const trgSave = await apiJson('POST', '/api/views/triggers', {
      class_id: 'vc_m3-hub', name: 'm3-sync', every_secs: 120, cmd: 'echo sync',
      budget: { min_interval_ms: 60_000, max_runs_per_day: 24, max_tokens_per_run: 0 },
      source_uri: 'https://example.invalid/feed',
    });
    const trgItem = trgSave['item'] as Record<string, unknown>;
    const trgId = String(trgItem['trigger_id']);
    assert.equal(trgItem['sleeping'], true);
    assert.equal(trgItem['sleep_reason'], 'idle_no_attachments');
    const wake = await apiJson('POST', '/api/views/triggers/presence', { instance_id: srcId, client_id: 'cdp_tab_1', subscribed: true });
    assert.deepEqual(wake['woke_trigger_ids'], [trgId]);
    const sleep = await apiJson('POST', '/api/views/triggers/presence', { instance_id: srcId, client_id: 'cdp_tab_1', subscribed: false });
    assert.deepEqual(sleep['slept_trigger_ids'], [trgId]);

    // Tainted class trigger rejection (E_TAINT_BLOCKED).
    await apiJson('POST', '/api/views/classes', {
      slug: 'm3-tainted', title: 'M3 Tainted', paradigm: 'imp.markdown@1', tainted: true,
      spec: { title: 'Tainted', content: 'Read only' },
    });
    const taintTrg = await apiRaw(srv.baseUrl, 'POST', '/api/views/triggers', {
      class_id: 'vc_m3-tainted', name: 'bad-sync', every_secs: 120, cmd: 'echo no',
      budget: { min_interval_ms: 60_000, max_runs_per_day: 10, max_tokens_per_run: 0 },
    });
    assert.equal(taintTrg.status, 403);
    assert.match(taintTrg.text, /E_TAINT_BLOCKED/);

    // Breaking class update v2 with map_value + rename: srcInst migrates ('fast'->'turbo'), dstInst ('custom') LKG-pins to v1.
    const v2Save = await apiJson('POST', '/api/views/classes', {
      slug: 'm3-hub', title: 'M3 Hub', paradigm: 'imp.doc@1', spec: m3Spec,
      params_schema: {
        status_filter: { type: 'string', default: 'all', enum: ['all', 'open', 'blocked'] },
        exec_mode: { type: 'string', required: true, enum: ['turbo', 'safe'] },
      },
      param_migrations: [
        { from_version: 1, to_version: 2, op: 'rename', param: 'legacy_mode', to_param: 'exec_mode' },
        { from_version: 1, to_version: 2, op: 'map_value', param: 'exec_mode', value_map: { fast: 'turbo' } },
      ],
      capabilities: { capabilities: ['ui.read', 'state.read'], reads: ['*'] },
      data_ownership: {
        shared_reads: [{ kind: 'nodes', tags: ['task'] }],
        owned_data: { annotations_enabled: true, saved_filters_enabled: true },
      },
    });
    assert.deepEqual(v2Save['migrated_instance_ids'], [srcId]);
    assert.deepEqual(v2Save['lkg_pinned_instance_ids'], [dstId]);

    // Open LKG-pinned dstInst -> see migration banner -> one-click upgrade to v2.
    await openViews(`?view=views&view_id=${encodeURIComponent(dstId)}`);
    await waitFor(`Boolean(document.querySelector('[data-part="migration-banner"] [data-action="upgrade-instance-lkg"]'))`, 'LKG migration banner visible');
    const migBanner = await ev<{ title: string; text: string }>(`
      const b = document.querySelector('[data-part="migration-banner"]');
      return { title: b?.title || '', text: b?.textContent || '' };
    `);
    assert.equal(migBanner.title, 'View v2: parameter migration');
    assert.match(migBanner.text, /View updated to v2: parameter changes needed/);
    await trustedClick(`[data-part="migration-banner"] [data-action="upgrade-instance-lkg"]`);
    await waitFor(
      `document.querySelector('[data-widget="views.host"] [data-part="view-surface"]')?.getAttribute('data-effective-version') === '2' && !document.querySelector('[data-part="migration-banner"]')`,
      'one-click LKG upgrade promoted instance to v2',
    );
    let dstUpgraded = false;
    for (let i = 0; i < 40 && !dstUpgraded; i++) {
      const list = (await apiJson('GET', '/api/views/instances?class_id=vc_m3-hub'))['instances'] as Array<{ instance: Record<string, unknown> }>;
      const found = list.find((r) => r.instance['id'] === dstId)?.instance;
      if (found?.['upgrade_policy'] === 'follow_latest' && (found['param_values'] as Record<string, unknown>)?.['exec_mode'] === 'turbo') {
        dstUpgraded = true;
        break;
      }
      await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(dstUpgraded, true, 'one-click LKG upgrade persisted to Store');

    // Capability-widening v3 -> held in staged_version=3 (LKG stays v2); offline E_OFFLINE_ONE_WAY; trusted <imp-confirm-gate> approves v3.
    const v3Save = await apiJson('POST', '/api/views/classes', {
      slug: 'm3-hub', title: 'M3 Hub', paradigm: 'imp.doc@1',
      spec: { ...m3Spec, capabilities: { capabilities: ['ui.read', 'state.read', 'state.write:tasks'], reads: ['*'], writes: ['tasks'] } },
      params_schema: {
        status_filter: { type: 'string', default: 'all', enum: ['all', 'open', 'blocked'] },
        exec_mode: { type: 'string', required: true, enum: ['turbo', 'safe'] },
      },
      capabilities: { capabilities: ['ui.read', 'state.read', 'state.write:tasks'], reads: ['*'], writes: ['tasks'] },
      data_ownership: {
        shared_reads: [{ kind: 'nodes', tags: ['task'] }],
        owned_data: { annotations_enabled: true, saved_filters_enabled: true },
      },
    });
    assert.equal(v3Save['staged_for_approval'], true);
    assert.equal(((v3Save['record'] as Record<string, unknown>)['class'] as Record<string, unknown>)['lkg_version'], 2);

    await openViews(`?view=views&view_id=${encodeURIComponent(srcId)}&section=inspect`);
    await waitFor(`Boolean(document.querySelector('[data-part="staged-widening-banner"] [data-action="open-staged-gate"]'))`, 'staged widening banner visible');
    await waitFor(
      `Boolean(document.querySelector('[data-part="annotations-list"]')) && Boolean(document.querySelector('[data-part="saved-filters-list"]')) && Boolean(document.querySelector('[data-part="rollups-list"]')) && Boolean(document.querySelector('[data-part="triggers-list"]'))`,
      'overlays & triggers rendered in inspector',
    );

    // Offline approve_staged fails closed with 403 E_OFFLINE_ONE_WAY.
    const offApprove = await apiRaw(srv.baseUrl, 'POST', '/api/views/classes/vc_m3-hub/approve-staged', { staged_version: 3, offline: true });
    assert.equal(offApprove.status, 403, `expected 403 E_OFFLINE_ONE_WAY: ${offApprove.status} ${offApprove.text}`);
    assert.match(offApprove.text, /E_OFFLINE_ONE_WAY/);

    await trustedClick(`[data-part="staged-widening-banner"] [data-action="open-staged-gate"]`);
    await waitFor(`(() => { const g = document.querySelector('[data-part="staged-widening-gate"]'); return Boolean(g && !g.hidden && g.open && !g.guarded); })()`, 'staged confirm gate armed');
    await trustedClick(`[data-part="staged-widening-gate"] [data-part="confirm"]`);
    await waitFor(`!document.querySelector('[data-part="staged-widening-banner"]')`, 'staged v3 approved via confirm-gate');
    const afterApprove = await apiJson('GET', '/api/views/classes/vc_m3-hub');
    assert.equal(((afterApprove['record'] as Record<string, unknown>)['class'] as Record<string, unknown>)['lkg_version'], 3);

    // Responsive check at 375x812, 443x862, 1440x900 with zero horizontal overflow.
    for (const [w, h] of [[375, 812], [443, 862], [1440, 900]] as const) {
      await setViewport(w, h, w < 600);
      const overflow = await ev<number>(`return Math.max(0, document.documentElement.scrollWidth - window.innerWidth);`);
      assert.equal(overflow, 0, `0px overflow at ${w}x${h}`);
    }

    // Class delete cascades instances, purges all 3 overlay kinds, reaps owns_trigger, leaves shared_reads intact.
    const delPlan = await apiJson('GET', '/api/views/classes/vc_m3-hub/delete-plan?instance_policy=cascade_remove&data_policy=purge_now');
    assert.deepEqual(delPlan['owned_triggers'], [trgId]);
    const sum = delPlan['owned_data_summary'] as Record<string, unknown>;
    assert.equal(sum['view_annotations'], 1);
    assert.equal(sum['view_saved_filters'], 1);
    assert.equal(sum['view_rollups'], 1);
    const delResp = await apiJson('POST', '/api/views/classes/vc_m3-hub/delete', {
      plan_hash: delPlan['plan_hash'], instance_policy: 'cascade_remove', data_policy: 'purge_now', confirm_slug: 'm3-hub',
    });
    assert.deepEqual(delResp['reaped_trigger_ids'], [trgId]);
    assert.equal((delResp['purged_owned_node_ids'] as unknown[]).length, 3);
    assert.equal((delResp['shared_reads_untouched'] as unknown[]).length, 1);
    const trgAfter = await apiJson('GET', '/api/views/triggers?class_id=vc_m3-hub');
    assert.deepEqual(trgAfter['triggers'], []);
    const sharedStill = await apiRaw(srv.baseUrl, 'GET', `/api/tasks/${encodeURIComponent(sharedId)}`);
    assert.equal(sharedStill.status, 200, 'shared_reads task untouched by class deletion');

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero M3 page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero M3 console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero M3 HTTP >= 400 errors');
  });

  it('12. enforces high-density layout, single-row chrome, filter shortcuts, zero icon+word buttons, and a11y (375/443/1024/1440)', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const shellChrome = ['#pane-topbar', '#pane-bottombar', '#pane-omnibox', '.imp-wb-omnibox-dock'] as const;
    const densityEval: DensityCdpEval = {
      send: (m, p) => cdp.send(m, p),
      async eval<T>(expression: string): Promise<T> {
        const out = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
        const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
        if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
        return (out['result'] as { value?: T } | undefined)?.value as T;
      },
    };

    // Seed compact-audit classes (2-revision user class with empty overlays, tainted class, trashed class, 1 tile).
    const userDesc = 'Detailed operational summary reserved for the inspector pane.';
    const u1 = await apiJson('POST', '/api/views/classes', {
      slug: 'dense-user', title: 'Dense User', description: userDesc, paradigm: 'imp.markdown@1',
      spec: { title: 'Dense User', content: 'v1 body', empty_label: 'Empty' },
      data_ownership: { shared_reads: [{ kind: 'nodes', tags: ['task'] }], owned_data: { annotations_enabled: true, saved_filters_enabled: true } },
    });
    const u1Ver = ((u1['record'] as Record<string, unknown>)['node_version']) as number;
    await apiJson('POST', '/api/views/classes', {
      slug: 'dense-user', title: 'Dense User', description: userDesc, paradigm: 'imp.markdown@1',
      spec: { title: 'Dense User', content: 'v2 body', empty_label: 'Empty' },
      summary: 'Second rev', expected_version: u1Ver,
      data_ownership: { shared_reads: [{ kind: 'nodes', tags: ['task'] }], owned_data: { annotations_enabled: true, saved_filters_enabled: true } },
    });
    await apiJson('POST', '/api/views/classes', {
      slug: 'dense-taint', title: 'Dense Taint', description: 'Untrusted note', paradigm: 'imp.markdown@1',
      tainted: true, spec: { title: 'Dense Taint', content: 'Read only', empty_label: 'Empty' },
    });
    await apiJson('POST', '/api/views/classes', {
      slug: 'dense-trash', title: 'Dense Trash', description: 'To be trashed', paradigm: 'imp.markdown@1',
      spec: { title: 'Dense Trash', content: 'Archived', empty_label: 'Empty' },
    });
    const trPlan = await apiJson('GET', '/api/views/classes/vc_dense-trash/delete-plan?instance_policy=block_if_active&data_policy=trash_then_purge');
    await apiJson('POST', '/api/views/classes/vc_dense-trash/delete', {
      plan_hash: trPlan['plan_hash'], instance_policy: 'block_if_active', data_policy: 'trash_then_purge',
    });
    const dInst = await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_dense-user', workbench_id: 'default', surface: 'grid', title_override: 'Dense Tile',
    });
    const dInstId = String((dInst['instance'] as Record<string, unknown>)['id']);

    const assertNoIconWordButtons = async (label: string): Promise<void> => {
      const bad = await ev<{ combos: string[]; missingMeta: string[] }>(`
        const combos = [], missingMeta = [];
        const sel = ':is(.vw-root, .vw-dialog) :is(imp-button, button:not(.vw-row-main):not([role="combobox"]))';
        for (const b of document.querySelectorAll(sel)) {
          if (b.closest('[data-part="view-surface"] .vw-doc-mount')) continue;
          const icons = [...b.querySelectorAll('svg, imp-icon')].filter((ic) => {
            if (ic.closest('[data-part="overlay"]')) return false;
            for (let p = ic; p && p !== b; p = p.parentElement) if (p.hasAttribute('hidden')) return false;
            return true;
          });
          const text = [...b.childNodes]
            .filter((n) => !(n instanceof Element && (n.matches('[data-part="overlay"], svg, imp-icon') || n.hasAttribute('hidden'))))
            .map((n) => (n.textContent || '').trim())
            .join(' ')
            .trim();
          const id = b.dataset?.action || b.dataset?.part || b.className || b.tagName;
          if (icons.length > 0 && text.length > 0) combos.push(id + ':' + JSON.stringify(text));
          if (b.tagName === 'IMP-BUTTON' && (b.hasAttribute('icon-only') || (icons.length > 0 && !text))) {
            const al = (b.getAttribute('aria-label') || '').trim();
            const ti = (b.getAttribute('title') || '').trim();
            if (!al || !ti) missingMeta.push(id + '(aria=' + JSON.stringify(al) + ',title=' + JSON.stringify(ti) + ')');
          }
        }
        return { combos, missingMeta };
      `);
      assert.deepEqual(bad.combos, [], `icon+word buttons at ${label}`);
      assert.deepEqual(bad.missingMeta, [], `icon-only buttons missing aria-label/title at ${label}`);
    };

    const assertSingleRow = async (selector: string, label: string): Promise<void> => {
      const res = await ev<{ found: boolean; wrap: string; spread: number; ov: number; h: number }>(`
        const el = document.querySelector(${JSON.stringify(selector)});
        if (!el) return { found: false, wrap: '', spread: 0, ov: 0, h: 0 };
        const cs = getComputedStyle(el);
        const r = el.getBoundingClientRect();
        const kids = [...el.children].filter((c) => {
          if (c.hasAttribute('hidden') || c.hasAttribute('popover')) return false;
          const kcs = getComputedStyle(c);
          if (kcs.display === 'none' || kcs.position === 'fixed' || kcs.position === 'absolute') return false;
          const kr = c.getBoundingClientRect();
          return kr.width > 0 && kr.height > 0;
        });
        const ys = kids.map((c) => { const kr = c.getBoundingClientRect(); return kr.top + kr.height / 2; });
        const spread = ys.length > 1 ? Math.max(...ys) - Math.min(...ys) : 0;
        return { found: true, wrap: cs.flexWrap, spread: Math.round(spread * 10) / 10, ov: el.scrollWidth - el.clientWidth, h: Math.round(r.height) };
      `);
      assert.equal(res.found, true, `missing ${selector} at ${label}`);
      assert.equal(res.wrap, 'nowrap', `${selector} must be nowrap at ${label}`);
      assert.ok(res.spread <= 4, `${selector} wrapped (spread=${res.spread}px, h=${res.h}px) at ${label}`);
      assert.ok(res.ov <= 1, `${selector} overflow ${res.ov}px at ${label}`);
    };

    const pressEscape = async (): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    };

    const clsInj = await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: CLS_OBSERVER_INIT_JS });
    const clsInjId = clsInj['identifier'];
    const receipts: string[] = [];
    try {
      // Dismiss any leftover ui_construct split sessions from earlier tests before measuring viewport density.
      await ev(`while (window.__impWorkbench?.constructions?.dismissActive?.()) {}`).catch(() => {});
      // 1. Catalog across 375/443/1024/1440, dark/light, LTR/RTL.
      const vps = [
        [375, 812, true, 8],
        [443, 862, true, 9],
        [1024, 768, false, 10],
        [1440, 900, false, 10],
      ] as const;
      for (const [w, h, mobile, minAf] of vps) {
        await setViewport(w, h, mobile);
        await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&tab=catalog` });
        await waitFor(`Boolean(document.querySelector('[data-class-id="vc_dense-user"]') && document.querySelector('[data-class-id="swarm.chat"]'))`, `catalog ${w}x${h}`);
        await ev(`
          const r = document.documentElement;
          r.dataset.theme = 'terminal-one-dark';
          r.dataset.scheme = 'dark';
          r.style.colorScheme = 'dark';
          r.dataset.contrast = 'normal';
          r.dir = 'ltr';
          await new Promise((res) => setTimeout(res, 120));
        `);
        await resetDensityCls(densityEval);
        await ev(`await new Promise((res) => setTimeout(res, 120));`);
        const rep = await auditLayoutDensity(densityEval, {
          name: `views@${w}x${h}-dark-ltr`,
          mobile,
          scopeSelector: '[data-widget="views.catalog"]',
          scrollerSelector: '.vw-catalog .vw-scroll',
          chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'],
          hitOverlapSelectors: ['.vw-catalog .vw-header', '.vw-filter-bar'],
          clsMode: 'total',
          checkKickers: true,
          rowGroups: [{
            label: 'catalog-row',
            selector: '.vw-catalog .vw-row',
            maxHeightPx: mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
            minAboveFold: minAf,
            checkHitOverlap: true,
          }],
        });
        const rg = rep.snapshot.rowGroups[0];
        receipts.push(`${w}x${h}: ratio=${rep.snapshot.contentRatio.toFixed(3)} row=${rg?.minHeight}..${rg?.maxHeight}px af=${rg?.aboveFold}/${rg?.totalVisible} cls=${rep.snapshot.clsTotal}`);
        assert.equal(rep.ok, true, `density violations at ${w}x${h}: ${rep.violations.map((v) => v.message).join(' | ')}`);
        await assertSingleRow('.vw-catalog .vw-header', `${w}x${h}`);
        await assertSingleRow('.vw-filter-bar', `${w}x${h}`);
        await assertSingleRow('.vw-search > [data-part="row"]', `${w}x${h}`);
        await assertNoIconWordButtons(`catalog ${w}x${h}`);

        const chrome = await ev<{ banH: number; empH: number; indOk: boolean; maxBadges: number; hasSlugOrDesc: boolean; userHasDesc: boolean; taintBadge: string }>(`
          const ban = document.querySelector('.vw-catalog .vw-banners');
          const emp = document.querySelector('.vw-catalog .vw-empty-slot');
          const tl = document.querySelector('[data-part="catalog-tabs"] [role="tablist"]');
          const ind = document.querySelector('[data-part="catalog-tabs"] [data-part="indicator"]');
          const tlr = tl?.getBoundingClientRect(), ir = ind?.getBoundingClientRect();
          const indOk = Boolean(tlr && ir && ir.height > 0 && ir.bottom <= tlr.bottom + 0.5 && ir.top >= tlr.top);
          const maxBadges = Math.max(0, ...[...document.querySelectorAll('.vw-catalog .vw-row')].map((r) => r.querySelectorAll('imp-badge').length));
          const hasSlugOrDesc = Boolean(document.querySelector('.vw-catalog .vw-row-slug, .vw-catalog .vw-row-desc'));
          const userHasDesc = (document.querySelector('[data-class-id="vc_dense-user"]')?.textContent || '').includes(${JSON.stringify(userDesc)});
          const taintBadge = (document.querySelector('[data-class-id="vc_dense-taint"] imp-badge')?.textContent || '').trim();
          return {
            banH: ban ? ban.getBoundingClientRect().height : 0,
            empH: emp ? emp.getBoundingClientRect().height : 0,
            indOk, maxBadges, hasSlugOrDesc, userHasDesc, taintBadge,
          };
        `);
        assert.equal(chrome.banH, 0, `hidden banners 0px at ${w}x${h}`);
        assert.equal(chrome.empH, 0, `hidden empty slot 0px at ${w}x${h}`);
        assert.equal(chrome.indOk, true, `tab indicator unclipped at ${w}x${h}`);
        assert.ok(chrome.maxBadges <= 1, `at most 1 badge per row at ${w}x${h}, got ${chrome.maxBadges}`);
        assert.equal(chrome.hasSlugOrDesc, false, 'slug/description removed from catalog rows');
        assert.equal(chrome.userHasDesc, false, 'user description moved out of catalog row');
        assert.equal(chrome.taintBadge, 'tainted', 'tainted exception badge retained');

        // Light scheme + RTL pass (WCAG AA, 0px overflow, mirrored directional arrow).
        await ev(`
          const r = document.documentElement;
          r.dataset.scheme = 'light';
          r.style.colorScheme = 'light';
          r.dir = 'rtl';
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        `);
        const rtlLight = await auditLayoutDensity(densityEval, {
          name: `views@${w}x${h}-light-rtl`,
          mobile,
          scopeSelector: '[data-widget="views.catalog"]',
          scrollerSelector: '.vw-catalog .vw-scroll',
          chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'],
          clsMode: 'none',
          rowGroups: [{
            label: 'catalog-row',
            selector: '.vw-catalog .vw-row',
            maxHeightPx: mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
            checkHitOverlap: true,
          }],
        });
        assert.equal(rtlLight.ok, true, `light/RTL violations at ${w}x${h}: ${rtlLight.violations.map((v) => v.message).join(' | ')}`);
        const flipped = await ev<string>(`
          const svg = document.querySelector('[data-class-id="swarm.chat"] [data-action="open-view"] svg[data-flip-rtl]');
          return svg ? getComputedStyle(svg).transform : '';
        `);
        assert.match(flipped, /^matrix\(-1,/, `open-view arrow must mirror in RTL at ${w}x${h}`);
      }

      // 2. Mobile 443x862 filter shortcuts, two-stage Escape, trashed row, filtered-empty, omnibox ?, offline banner, focus-visible, forced-colors.
      await setViewport(443, 862, true);
      await ev(`
        const r = document.documentElement;
        r.dataset.scheme = 'dark'; r.style.colorScheme = 'dark'; r.dir = 'ltr';
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
      `);
      await waitFor(`(() => { const b = document.querySelector('[data-action="toggle-filter-shortcuts"]'); return Boolean(b && !b.hidden); })()`, 'filter shortcuts button visible');
      await trustedClick('[data-action="toggle-filter-shortcuts"]');
      await waitFor(`document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-expanded') === 'true'`, 'filter shortcuts open');
      await trustedClick('[data-part="catalog-search"] [data-shortcut-id="origin:user"] .imp-chip-btn');
      await waitFor(`(() => { const b = document.querySelector('[data-action="toggle-filter-shortcuts"]'); return b?.getAttribute('aria-expanded') === 'true' && b?.dataset.active === 'true'; })()`, 'shortcuts stay open & filter active');
      assert.match(await ev<string>(`return document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-label') || '';`), /1 active/);
      await assertNoIconWordButtons('filter shortcuts 443x862');

      // Two-stage Escape from shortcut chip: clears active filter first, then collapses shortcuts & restores focus.
      await ev(`document.querySelector('[data-part="catalog-search"] [data-shortcut-id="origin:user"] .imp-chip-btn')?.focus();`);
      await pressEscape();
      await waitFor(`(() => { const b = document.querySelector('[data-action="toggle-filter-shortcuts"]'); return !b?.dataset.active && b?.getAttribute('aria-expanded') === 'true'; })()`, 'Escape cleared filter only');
      await pressEscape();
      await waitFor(`document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-expanded') === 'false'`, 'second Escape collapsed shortcuts');
      assert.equal(await ev<boolean>(`return document.activeElement === document.querySelector('[data-action="toggle-filter-shortcuts"]');`), true, 'Escape from chips restores focus to toggle');

      // Trashed state + Restore button density + Clear all button.
      await trustedClick('[data-action="toggle-filter-shortcuts"]');
      await waitFor(`document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-expanded') === 'true'`, 'filter shortcuts reopened');
      await trustedClick('[data-part="catalog-search"] [data-shortcut-id="status:trashed"] .imp-chip-btn');
      await waitFor(`Boolean(document.querySelector('[data-class-id="vc_dense-trash"] [data-action="restore-class"]:not([hidden])'))`, 'trashed row visible');
      const trashH = await ev<number>(`return document.querySelector('[data-class-id="vc_dense-trash"]').getBoundingClientRect().height;`);
      assert.ok(trashH <= DENSITY_BUDGETS.mobileRowMaxPx, `trashed row ${trashH}px > 56px`);
      await assertNoIconWordButtons('trashed 443x862');
      await trustedClick('[data-part="catalog-search"] [data-part="clear-all"]');
      await waitFor(`!document.querySelector('[data-action="toggle-filter-shortcuts"]')?.dataset.active && Boolean(document.querySelector('[data-class-id="swarm.chat"]'))`, 'filters reset');
      await pressEscape();
      await waitFor(`document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-expanded') === 'false'`, 'shortcuts collapsed after clear');

      // Resize to 1440x900 keeps unified single-row filter bar with zero facet selects or popover.
      await setViewport(1440, 900, false);
      await waitFor(`!document.querySelector('[data-part="catalog-filter-popover"]') && !document.querySelector('.vw-filter-bar imp-select') && Boolean(document.querySelector('[data-action="toggle-filter-shortcuts"]:not([hidden])'))`, 'unified filter bar on 1440');
      await assertSingleRow('.vw-search > [data-part="row"]', '1440x900 resized');

      // Filtered-empty + Clear filter + omnibox ? page-search source.
      await setViewport(443, 862, true);
      await setInputValue('[data-part="catalog-search"]', 'zzz-no-match-view');
      await waitFor(`Boolean(document.querySelector('[data-action="clear-filters"]'))`, 'filtered-empty Clear filter');
      await assertNoIconWordButtons('filtered-empty 443x862');
      await trustedClick('[data-action="clear-filters"]');
      await waitFor(`Boolean(document.querySelector('[data-class-id="swarm.chat"]'))`, 'cleared filtered-empty');
      const hasPageSearch = await ev<boolean>(`
        const root = document.querySelector('section.vw-catalog[data-widget="views.catalog"]');
        if (!root?.hasAttribute('data-imp-page-search') && !root?.querySelector('[data-imp-page-search]')) return false;
        const box = window.__impWorkbench?.omnibox?.element;
        const prov = (box?.providers || []).find((p) => p.id === 'workbench.page-search');
        if (!prov) return false;
        const items = await prov.query({ trigger: '?', query: 'Dense User', target: null, signal: new AbortController().signal });
        box?.dispatchEvent(new CustomEvent('imp-close'));
        return Array.isArray(items) && items.some((it) => JSON.stringify(it).includes('Dense User'));
      `);
      assert.equal(hasPageSearch, true, 'views.catalog must register omnibox ? page search');

      // Offline banner lives inside .vw-scroll and keeps >= 65% content ratio.
      await ev(`window.dispatchEvent(new Event('offline'));`);
      await waitFor(`Boolean(document.querySelector('.vw-catalog .vw-scroll [data-part="offline-banner"]:not([hidden])'))`, 'offline banner in scroller');
      const offRep = await auditLayoutDensity(densityEval, {
        name: 'views@443-offline', mobile: true, scopeSelector: '[data-widget="views.catalog"]',
        scrollerSelector: '.vw-catalog .vw-scroll', chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'], clsMode: 'none',
      });
      assert.equal(offRep.ok, true, `offline violations: ${offRep.violations.map((v) => v.message).join(' | ')}`);
      await ev(`window.dispatchEvent(new Event('online'));`);
      await waitFor(`Boolean(document.querySelector('.vw-catalog .vw-banners')?.hidden)`, 'offline banner cleared');

      // Unclipped :focus-visible & forced-colors cleanliness at 443x862.
      const focusSamples = await auditFocusVisible(densityEval, [
        '[data-part="catalog-tabs"] [role="tab"]',
        '[data-action="refresh-views"]',
        '[data-action="new-class"]',
        '[data-action="toggle-filter-shortcuts"]',
        '[data-class-id="swarm.chat"] [data-action="select-class"]',
        '[data-class-id="swarm.chat"] [data-action="toggle-page-nav"]',
        '[data-class-id="swarm.chat"] [data-action="open-view"]',
        '[data-class-id="vc_dense-user"] [data-action="select-class"]',
        '[data-class-id="vc_dense-user"] [data-action="delete-class"]',
      ]);
      assert.deepEqual(focusSamples.filter((s) => !s.ok), [], 'all catalog focus rings unclipped');
      await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
      try {
        await ev(`await new Promise((r) => requestAnimationFrame(r));`);
        const fc = await auditForcedColorsPaddingBox(densityEval, '[data-widget="views.catalog"]', 'imp-button');
        assert.deepEqual(fc.filter((s) => !s.ok), [], 'forced-colors padding-box clean');
      } finally {
        await cdp.send('Emulation.setEmulatedMedia', { features: [] });
      }

      // 3. Scaling across --imp-density (0.82..1.15) and --imp-text-scale (0.85..2.0).
      for (const [w, h, mobile] of [[443, 862, true], [1440, 900, false]] as const) {
        await setViewport(w, h, mobile);
        for (const [density, textScale] of [[0.82, 0.85], [1.15, 1.0], [1.15, 1.5], [1.0, 2.0]] as const) {
          await ev(`
            const r = document.documentElement;
            r.style.setProperty('--imp-density', '${density}');
            r.style.setProperty('--imp-text-scale', '${textScale}');
            document.querySelector('#shell')?.measure?.();
            await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          `);
          const sRep = await auditLayoutDensity(densityEval, {
            name: `views@${w}(d=${density},t=${textScale})`, mobile,
            scopeSelector: '[data-widget="views.catalog"]',
            scrollerSelector: '.vw-catalog .vw-scroll',
            chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'],
            clsMode: 'none',
            rowGroups: [{
              label: 'catalog-row', selector: '.vw-catalog .vw-row',
              maxHeightPx: mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
              checkHitOverlap: true,
            }],
          });
          assert.equal(sRep.ok, true, `scale violations: ${sRep.violations.map((v) => v.message).join(' | ')}`);
        }
      }
      await ev(`
        const r = document.documentElement;
        r.style.removeProperty('--imp-density');
        r.style.removeProperty('--imp-text-scale');
        document.querySelector('#shell')?.measure?.();
      `);

      // 4. Dashboard + Host (Preview/Configure/Inspect) + promoted overflow popover + all 4 dialogs.
      await setViewport(375, 812, true);
      await waitFor(`Boolean(document.querySelector('[data-action="toggle-filter-shortcuts"]:not([hidden])'))`, 'filter btn at 375');
      await trustedClick('[data-action="toggle-filter-shortcuts"]');
      await waitFor(`document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-expanded') === 'true'`, 'shortcuts open before tab switch');
      await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
      await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="${dInstId}"]')) && document.querySelector('[data-action="toggle-filter-shortcuts"]')?.getAttribute('aria-expanded') === 'false'`, 'dashboard open & filter shortcuts collapsed');
      for (const [w, h, mobile] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
        await setViewport(w, h, mobile);
        await assertSingleRow('.vw-dashboard .vw-toolbar', `dash ${w}x${h}`);
        await assertSingleRow(`.vw-tile[data-instance-id="${dInstId}"] .vw-tile-head`, `tile ${w}x${h}`);
        await assertNoIconWordButtons(`dash ${w}x${h}`);
        const dRep = await auditLayoutDensity(densityEval, {
          name: `dash@${w}x${h}`, mobile,
          scopeSelector: '[data-widget="views.catalog"]',
          scrollerSelector: '.vw-catalog .vw-scroll',
          chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'],
          hitOverlapSelectors: ['.vw-dashboard .vw-toolbar', `.vw-tile[data-instance-id="${dInstId}"] .vw-tile-head`],
          clsMode: 'none',
        });
        assert.equal(dRep.ok, true, `dash violations at ${w}x${h}: ${dRep.violations.map((v) => v.message).join(' | ')}`);
      }

      // Open move dialog at 375x812.
      await setViewport(375, 812, true);
      await trustedClick(`.vw-tile[data-instance-id="${dInstId}"] [data-action="move-resize"]`);
      await waitFor(`Boolean(document.querySelector('[data-part="views-move-dialog"][open]'))`, 'move dialog');
      await assertNoIconWordButtons('move dialog 375');
      await pressEscape();
      await waitFor(`!document.querySelector('[data-part="views-move-dialog"]')`, 'move dialog closed');

      // Host detail pane on dense-user instance (Preview, Configure, Inspect) + host-more-popover.
      await trustedClick(`.vw-tile[data-instance-id="${dInstId}"] [data-action="open-tile"]`);
      await waitFor(`Boolean(document.querySelector('[data-widget="views.host"] [data-state="live"]'))`, 'host live');
      for (const [w, h, mobile] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
        await setViewport(w, h, mobile);
        await assertSingleRow('.vw-host .vw-header', `host ${w}x${h}`);
        await assertNoIconWordButtons(`host preview ${w}x${h}`);
        const hRep = await auditLayoutDensity(densityEval, {
          name: `host@${w}x${h}`, mobile,
          scopeSelector: '[data-widget="views.host"]',
          scrollerSelector: '.vw-host .vw-scroll',
          chromeSelectors: [...shellChrome, '.vw-host .vw-header', '.vw-host > imp-tabs'],
          hitOverlapSelectors: ['.vw-host .vw-header'],
          clsMode: 'none',
        });
        assert.equal(hRep.ok, true, `host violations at ${w}x${h}: ${hRep.violations.map((v) => v.message).join(' | ')}`);
      }
      await setViewport(375, 812, true);
      await waitFor(`Boolean(document.querySelector('.vw-host [data-action="host-more"]:not([hidden])'))`, 'host-more btn at 375');
      await trustedClick('.vw-host [data-action="host-more"]');
      await waitFor(`Boolean(document.querySelector('[data-part="host-more-popover"][open] [data-action="host-promote-page"]'))`, 'host-more popover open');
      await assertNoIconWordButtons('host-more popover 375');
      await pressEscape();
      await waitFor(`!document.querySelector('[data-part="host-more-popover"][open]')`, 'host-more closed');

      await clickTab('[data-part="host-tabs"]', 'Configure');
      await waitFor(`Boolean(document.querySelector('details[data-part="linking-controls"]'))`, 'linking details');
      assert.equal(await ev<boolean>(`return document.querySelector('details[data-part="linking-controls"]').open;`), false, 'idle linking collapsed');
      await assertNoIconWordButtons('host configure 375');

      await clickTab('[data-part="host-tabs"]', 'Inspect');
      await waitFor(`Boolean(document.querySelector('details[data-part="revisions-details"]')) && Boolean(document.querySelector('details[data-part="saved-filters-details"]')) && Boolean(document.querySelector('details[data-part="annotations-details"]'))`, 'inspect disclosures');
      const inspState = await ev<{ hasDesc: boolean; revOpen: boolean; sfOpen: boolean; annOpen: boolean; ov: number }>(`
        const p = document.querySelector('[data-part="host-inspect"]');
        return {
          hasDesc: (p?.textContent || '').includes(${JSON.stringify(userDesc)}),
          revOpen: Boolean(p?.querySelector('details[data-part="revisions-details"]')?.open),
          sfOpen: Boolean(p?.querySelector('details[data-part="saved-filters-details"]')?.open),
          annOpen: Boolean(p?.querySelector('details[data-part="annotations-details"]')?.open),
          ov: document.documentElement.scrollWidth - document.documentElement.clientWidth,
        };
      `);
      assert.deepEqual(inspState, { hasDesc: true, revOpen: false, sfOpen: false, annOpen: false, ov: 0 });
      await assertNoIconWordButtons('host inspect 375');

      // Editor, fork, and delete dialogs at 375x812.
      for (const [act, part] of [
        ['.vw-host [data-action="edit-class"]', 'views-editor-dialog'],
        ['.vw-host [data-action="fork-class"]', 'views-fork-dialog'],
        ['.vw-host [data-action="delete-class"]', 'views-delete-dialog'],
      ] as const) {
        await trustedClick(act);
        await waitFor(`Boolean(document.querySelector('[data-part="${part}"][open]'))`, part);
        await assertNoIconWordButtons(`${part} 375`);
        assert.equal(await ev<number>(`return document.documentElement.scrollWidth - document.documentElement.clientWidth;`), 0, `${part} 0px overflow`);
        await pressEscape();
        await waitFor(`!document.querySelector('[data-part="${part}"]')`, `${part} closed`);
      }

      // Empty overlays-inspector takes 0px on dense-taint; page-backed Inspect omits duplicate inspect-open-view.
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&view_id=vc_dense-taint&section=inspect` });
      await waitFor(`Boolean(document.querySelector('[data-part="overlays-inspector"]'))`, 'dense-taint inspect');
      await ev(`await new Promise((r) => setTimeout(r, 150));`);
      assert.equal(await ev<number>(`return document.querySelector('[data-part="overlays-inspector"]').getBoundingClientRect().height;`), 0, 'empty overlays-inspector 0px');
      assert.equal(await ev<boolean>(`return document.querySelector('[data-part="overlays-inspector"]').hidden;`), true, 'empty overlays-inspector hidden');
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&view_id=swarm.chat&section=inspect` });
      await waitFor(`(document.querySelector('[data-part="host-inspect"]')?.textContent || '').includes('swarm.chat')`, 'swarm.chat inspect');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-action="inspect-open-view"]'));`), false, 'no duplicate inspect-open-view');
      await clickTab('[data-part="host-tabs"]', 'Configure');
      await waitFor(`Boolean(document.querySelector('[data-part="page-config-form"]'))`, 'page config form');
      await assertNoIconWordButtons('page config 375');

      // 5. Cold loading, empty, and error catalog states (browser-level Fetch covers SharedWorker-coalesced GETs).
      let mode: 'empty' | 'error' = 'empty';
      let holdEmpty = true;
      let held: Array<() => void> = [];
      const b64 = (s: string) => Buffer.from(s, 'utf8').toString('base64');
      const bCdp = browserWsUrl ? await openCdp(browserWsUrl) : null;
      const fCdp = bCdp ?? cdp;
      allowNetworkErrors = true;
      const offFetch = fCdp.on('Fetch.requestPaused', (p) => {
        const requestId = String(p['requestId']);
        const url = String((p['request'] as Record<string, unknown> | undefined)?.['url'] ?? '');
        const isCls = url.includes('/api/views/classes');
        const reply = () => {
          if (mode === 'error' && isCls) {
            void fCdp.send('Fetch.fulfillRequest', {
              requestId, responseCode: 500,
              responseHeaders: [{ name: 'content-type', value: 'application/json' }],
              body: b64(JSON.stringify({ error: 'boom' })),
            }).catch(() => {});
          } else {
            void fCdp.send('Fetch.fulfillRequest', {
              requestId, responseCode: 200,
              responseHeaders: [{ name: 'content-type', value: 'application/json' }],
              body: b64(JSON.stringify(isCls ? { classes: [] } : { instances: [] })),
            }).catch(() => {});
          }
        };
        if (mode === 'empty' && holdEmpty && isCls) held.push(reply);
        else reply();
      });
      let noSwScriptId = '';
      try {
        await ev(`await globalThis[Symbol.for('imp.offlineCache.v1')]?.deletePage?.('snap:views_catalog');`);
        // Route mocked cold-catalog GETs through the page so CDP Fetch intercepts them even once
        // the ServiceWorker controls the SharedWorker; restored in finally for subsequent tests.
        const added = await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: 'delete window.SharedWorker;' });
        noSwScriptId = String(added['identifier'] ?? '');
        await cdp.send('Network.setBypassServiceWorker', { bypass: true });
        await fCdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/views/classes*' }, { urlPattern: '*/api/views/instances*' }] });
        await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&tab=catalog` });
        await waitFor(`Boolean(document.querySelector('.vw-catalog .vw-empty-slot imp-skeleton'))`, 'cold loading skeleton');
        holdEmpty = false;
        for (const fn of held) fn();
        held = [];
        await waitFor(`Boolean(document.querySelector('[data-action="empty-new-class"]'))`, 'empty state card');
        assert.deepEqual(
          await ev<{ title: string; desc: string; cta: string }>(`
            const c = document.querySelector('.vw-catalog .vw-empty-slot imp-state-card');
            return {
              title: c?.querySelector('.imp-state-card-title')?.textContent?.trim() || c?.title || '',
              desc: c?.querySelector('.imp-state-card-desc')?.textContent?.trim() || c?.description || '',
              cta: c?.querySelector('[data-action="empty-new-class"]')?.textContent?.trim() || '',
            };
          `),
          { title: 'No views yet', desc: 'Create a view to get started.', cta: 'New view' },
        );
        await assertNoIconWordButtons('empty catalog 375');

        mode = 'error';
        await ev(`await globalThis[Symbol.for('imp.offlineCache.v1')]?.deletePage?.('snap:views_catalog');`);
        await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&tab=catalog` });
        await waitFor(`Boolean(document.querySelector('[data-action="retry-catalog"]'))`, 'error state card');
        await assertNoIconWordButtons('error catalog 375');
      } finally {
        for (const fn of held) fn();
        offFetch();
        await fCdp.send('Fetch.disable').catch(() => {});
        if (noSwScriptId) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: noSwScriptId }).catch(() => {});
        await cdp.send('Network.setBypassServiceWorker', { bypass: true }).catch(() => {});
        bCdp?.close();
        allowNetworkErrors = false;
      }

      console.log('VIEWS_DENSITY_RECEIPTS:\n  ' + receipts.join('\n  '));
    } finally {
      if (clsInjId) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: clsInjId }).catch(() => {});
      await ev(`
        const r = document.documentElement;
        r.dataset.theme = 'default'; r.dataset.contrast = 'normal'; r.dir = 'ltr';
        r.style.removeProperty('--imp-density'); r.style.removeProperty('--imp-text-scale');
      `).catch(() => {});
    }

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero density-test page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero density-test console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero density-test HTTP >= 400 errors');
  });

  it('13. task-395: deletes promoted view with zero /api/tags residue, cross-tab redirect/nav/omnibox cleanup, and ephemeral key sweep', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    await setViewport(1440, 900, false);

    // 1. Create target `ops` (promoted & pinned to primary nav) and lookalike `ops-2` sibling.
    await apiJson('POST', '/api/views/classes', {
      slug: 'ops', title: 'Ops Sweep', paradigm: 'imp.markdown@1', spec: { title: 'Ops Sweep', content: '# Ops Sweep' },
    });
    await apiJson('POST', '/api/views/classes', {
      slug: 'ops-2', title: 'Ops Two', paradigm: 'imp.markdown@1', spec: { title: 'Ops Two', content: '# Ops Two' },
      params_schema: { status_filter: { type: 'string', default: 'open' } },
    });
    const opsInstResp = await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_ops', workbench_id: 'default', surface: 'page', page_slug: 'v_ops', page_nav: 'primary',
    });
    const opsInstId = String((opsInstResp['instance'] as Record<string, unknown>)['id']);
    const sibInstResp = await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_ops-2', workbench_id: 'default', surface: 'grid',
      follows_selection_of: opsInstId,
      link_bindings: [{ from_instance: opsInstId, source_key: 'status', target_param: 'status_filter' }],
    });
    const sibInstId = String((sibInstResp['instance'] as Record<string, unknown>)['id']);

    // 2. Tag shared task, message, and doc with ops + lookalike ops-2 tags.
    await apiJson('POST', '/api/commit', {
      client_op_id: 'vw-395-seed',
      preconditions: [],
      ops: [
        { PutNode: { id: 'task-395-s', tags: ['task', 'status:todo', 'view:ops', 'view:slug:ops', 'view:class:vc_ops', `view:instance:${opsInstId}`, 'view:ops-2', 'view:slug:ops-2'], body: { title: 'Keep task', status: 'todo' } } },
        { PutNode: { id: 'msg-395-s', tags: ['message', 'channel:main', 'view:ops'], body: { text: 'Keep msg' } } },
        { PutNode: { id: 'msg-395-p', tags: ['message', 'channel:main', 'view:v_ops'], body: { text: 'Keep page msg' } } },
        { PutNode: { id: 'doc-395-s', tags: ['note', 'doc', 'view:slug:ops', 'view:class:vc_ops-2'], body: { message: 'Keep doc' } } },
      ],
    });

    // 3. Open acting tab on /?view=views, refresh SW-cached manifest after API seed, and seed persisted ephemeral keys + unsent omnibox draft.
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&tab=catalog` });
    await waitFor(`Boolean(window.__impWorkbench) && Boolean(document.querySelector('[data-class-id="vc_ops"] [data-action="delete-class"]'))`, 'acting tab booted with vc_ops');
    await ev(`await window.__impWorkbench.refreshPluginManifest();`);
    await waitFor(`Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_ops"]'))`, 'acting tab ready with v_ops pinned');
    await ev(`
      const wb = window.__impWorkbench, st = wb.state;
      for (const k of [
        ${JSON.stringify(`block:${opsInstId}:sort`)},
        'view:vc_ops:filter',
        'block:views.ops:tab',
        'widget:views.ops:tab',
        'views:page_defaults:vc_ops',
        'views:page-defaults:vc_ops',
        'views:page-defaults:ops:extra',
        'widget:views.host:views:page_defaults:vc_ops',
        'view:vc_ops-2:filter',
        'views:page_defaults:vc_ops-2',
        'block:views.ops-2:tab',
        'widget:views.ops-2:tab',
      ]) st.local('persisted', k, null).value = { seeded: k };
      wb.nav?.move('v_ops', 0, { silent: true });
      wb.drafts.set('omni', { text: 'keep unsent draft 395', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: Date.now() });
      wb.drafts.flush?.();
    `);

    // 4. Open sibling tab 2 directly on /?view=v_ops and sibling tab 3 on /?view=settings (no views widget mounted).
    const openTab = async (url: string) => {
      const info = (await (await fetch(`http://127.0.0.1:${chromePort}/json/new?${encodeURIComponent(url)}`, { method: 'PUT' })).json()) as { id: string; webSocketDebuggerUrl: string };
      const tc = await openCdp(info.webSocketDebuggerUrl);
      await tc.send('Runtime.enable');
      const run = async <T>(body: string): Promise<T> => {
        const out = await tc.send('Runtime.evaluate', { expression: `(async () => {\n${body}\n})()`, awaitPromise: true, returnByValue: true });
        return (out['result'] as { value?: T } | undefined)?.value as T;
      };
      const wait = async (expr: string, label: string, ms = 15_000) => {
        const deadline = Date.now() + ms;
        let ok = false;
        while (Date.now() < deadline) {
          const rem = Math.max(50, deadline - Date.now());
          try {
            ok = await run<boolean>(`const e = Date.now() + ${rem}; while (Date.now() < e) { try { if (${expr}) return true; } catch {} await new Promise((r) => setTimeout(r, 50)); } return false;`);
            break;
          } catch (err) {
            if (!/Execution context was destroyed|Cannot find context/i.test(String(err))) throw err;
            await new Promise((r) => setTimeout(r, 50));
          }
        }
        assert.equal(ok, true, `timeout waiting for ${label}`);
      };
      return { id: info.id, tc, run, wait };
    };
    const tab2 = await openTab(`${srv.baseUrl}/?view=v_ops`);
    const tab3 = await openTab(`${srv.baseUrl}/?view=settings`);
    try {
      await tab2.wait(`Boolean(window.__impWorkbench)`, 'tab2 booted');
      await tab2.run(`await window.__impWorkbench.refreshPluginManifest(); if (new URLSearchParams(location.search).get('view') !== 'v_ops') window.__impWorkbench.setParams({ view: 'v_ops' }, { history: 'replace' });`);
      await tab2.wait(`new URLSearchParams(location.search).get('view') === 'v_ops' && window.__impWorkbench.inspect().pages.includes('v_ops')`, 'tab2 on v_ops');
      await tab3.wait(`Boolean(window.__impWorkbench)`, 'tab3 booted');
      await tab3.run(`await window.__impWorkbench.refreshPluginManifest();`);
      await tab3.wait(`window.__impWorkbench.inspect().pages.includes('v_ops') && Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_ops"]'))`, 'tab3 sees v_ops nav');

      // 5. Inspect Delete View Class impact preview (cross-app tag/link/surface counts) and purge_now via UI.
      await cdp.send('Page.bringToFront');
      await trustedClick('[data-class-id="vc_ops"] [data-action="delete-class"]');
      await waitFor(`Boolean(document.querySelector('[data-part="views-delete-dialog"][open]')) && (document.querySelector('[data-part="delete-impact"]')?.textContent || '').includes('4 tagged nodes')`, 'delete impact preview shows cross-app tags');
      const impact = await ev<string>(`return document.querySelector('[data-part="delete-impact"]')?.textContent || '';`);
      assert.match(impact, /Cross-app refs cleaned/);
      assert.match(impact, /4 tagged nodes/);
      assert.match(impact, /2 sibling links/);
      assert.match(impact, /Surfaces removed\s*\d+\s*\(/);

      await pickSelect('[data-part="delete-instance-policy"]', 'cascade_remove');
      await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open) && !document.querySelector('[data-action="refresh-delete-plan"]')?.hasAttribute('disabled'); })()`, 'cascade plan ready');
      await pickSelect('[data-part="delete-data-policy"]', 'purge_now');
      await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open && !g.guarded && g.requireMatch === 'ops'); })()`, 'purge_now gate armed');
      await setInputValue('[data-part="delete-confirm-gate"] [data-part="match-input"]', 'ops');
      await trustedClick('[data-part="delete-confirm-gate"] [data-part="confirm"]');
      await waitFor(`!document.querySelector('[data-part="views-delete-dialog"]')`, 'delete dialog closed');

      // 6. Verify acting tab + sibling tabs drop v_ops from pages, nav, /slash, and omnibox; tab2 redirects to views.
      const checkGone = `
        const wb = window.__impWorkbench;
        const providers = wb.omnibox.element.providers || [];
        const ac = new AbortController();
        const sp = providers.find((p) => p.id === 'workbench.omnibox.slash');
        const gp = providers.find((p) => p.id === 'workbench.omnibox.go');
        const si = sp ? await sp.query({ trigger: '/', query: 'v_ops', target: null, signal: ac.signal }) : [];
        const gi = gp ? await gp.query({ trigger: '>', query: 'Ops Sweep', target: null, signal: ac.signal }) : [];
        const hit = (arr, n) => (Array.isArray(arr) ? arr : []).some((it) => JSON.stringify(it).includes(n));
        return {
          inPages: wb.inspect().pages.includes('v_ops'),
          hasNav: Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_ops"]')),
          inNavLayout: Boolean(wb.nav?.layout.peek()?.pinned.includes('v_ops') || wb.nav?.layout.peek()?.unpinned.includes('v_ops')),
          inSlash: hit(si, 'v_ops'),
          inGo: hit(gi, 'v_ops') || hit(gi, 'Ops Sweep'),
          hasCmd: Boolean(wb.dispatcher.resolveCommand('workbench.view.v_ops')),
        };
      `;
      await waitFor(`!window.__impWorkbench.inspect().pages.includes('v_ops') && !document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_ops"]')`, 'acting tab dropped v_ops');
      await tab2.wait(`new URLSearchParams(location.search).get('view') === 'views' && !window.__impWorkbench.inspect().pages.includes('v_ops')`, 'tab2 redirected from v_ops to views');
      await tab3.wait(`!window.__impWorkbench.inspect().pages.includes('v_ops')`, 'tab3 dropped v_ops page');
      // Foreground each hidden sibling tab so M1.4's P1 frame queue flushes reconcileNav DOM.
      await tab2.tc.send('Page.bringToFront');
      await tab2.wait(`!document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_ops"]')`, 'tab2 dropped v_ops nav');
      await tab3.tc.send('Page.bringToFront');
      await tab3.wait(`!document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_ops"]')`, 'tab3 dropped v_ops nav');
      await cdp.send('Page.bringToFront');
      const expectedGone = { inPages: false, hasNav: false, inNavLayout: false, inSlash: false, inGo: false, hasCmd: false };
      assert.deepEqual(await ev(checkGone), expectedGone, 'acting tab surfaces cleared');
      assert.deepEqual(await tab2.run(checkGone), expectedGone, 'tab2 surfaces cleared');
      assert.deepEqual(await tab3.run(checkGone), expectedGone, 'tab3 surfaces cleared');

      // 7. Verify persisted ephemeral keys purged (including across reload) while lookalikes & draft stay.
      const readLocal = `
        const wb = window.__impWorkbench, st = wb.state;
        const get = (k) => st.local('persisted', k, null).peek();
        return {
          cleared: [
            ${JSON.stringify(`block:${opsInstId}:sort`)},
            'view:vc_ops:filter',
            'block:views.ops:tab',
            'widget:views.ops:tab',
            'views:page_defaults:vc_ops',
            'views:page-defaults:vc_ops',
            'views:page-defaults:ops:extra',
            'widget:views.host:views:page_defaults:vc_ops',
          ].map(get),
          kept: ['view:vc_ops-2:filter', 'views:page_defaults:vc_ops-2', 'block:views.ops-2:tab', 'widget:views.ops-2:tab'].map((k) => Boolean(get(k))),
          draft: wb.drafts.get('omni').text,
        };
      `;
      const localNow = await ev<{ cleared: unknown[]; kept: boolean[]; draft: string }>(readLocal);
      assert.deepEqual(localNow.cleared, [null, null, null, null, null, null, null, null]);
      assert.deepEqual(localNow.kept, [true, true, true, true]);
      assert.equal(localNow.draft, 'keep unsent draft 395');
      await new Promise((r) => setTimeout(r, 200));
      await ev(`window.__vwOld13 = 1;`);
      await cdp.send('Page.reload', { ignoreCache: false });
      await waitFor(`!window.__vwOld13 && Boolean(window.__impWorkbench) && window.__impWorkbench.state.local('persisted', 'view:vc_ops-2:filter', null).peek() !== null && window.__impWorkbench.drafts.get('omni').text === 'keep unsent draft 395'`, 'acting tab reloaded with IDB local state');
      const localAfterReload = await ev<{ cleared: unknown[]; kept: boolean[]; draft: string }>(readLocal);
      assert.deepEqual(localAfterReload.cleared, [null, null, null, null, null, null, null, null]);
      assert.deepEqual(localAfterReload.kept, [true, true, true, true]);
      assert.equal(localAfterReload.draft, 'keep unsent draft 395');
      assert.deepEqual(await ev(checkGone), expectedGone, 'acting tab surfaces stay cleared after reload');

      // 8. Verify Store TagCounts has zero ops residue, shared nodes survive untouched, and sibling links are pruned.
      const tagsResp = await apiJson('POST', '/api/read', { TagCounts: { prefix: 'view:' } });
      assert.ok(Array.isArray(tagsResp['TagCounts']), `unexpected TagCounts shape: ${JSON.stringify(tagsResp)}`);
      const tagNames = (tagsResp['TagCounts'] as Array<{ tag: string }>).map((t) => t.tag);
      for (const gone of ['view:ops', 'view:v_ops', 'view:slug:ops', 'view:class:vc_ops', `view:instance:${opsInstId}`]) {
        assert.equal(tagNames.includes(gone), false, `stale TagCounts entry: ${gone}`);
      }
      for (const kept of ['view:ops-2', 'view:slug:ops-2', 'view:class:vc_ops-2', 'view:workbench:default']) {
        assert.equal(tagNames.includes(kept), true, `missing preserved TagCounts entry: ${kept}`);
      }
      assert.deepEqual(tagNames.filter((t) => t.startsWith('view:workspace:')), [], 'zero legacy view:workspace:* tags');
      const readNode = async (id: string) => {
        const r = await apiJson('POST', '/api/read', { Node: { id } });
        return (r['Node'] ?? r['node']) as { tags: string[]; body: Record<string, unknown> };
      };
      const tNode = await readNode('task-395-s');
      assert.deepEqual(tNode.body, { title: 'Keep task', status: 'todo' });
      assert.deepEqual([...tNode.tags].sort(), ['status:todo', 'task', 'view:ops-2', 'view:slug:ops-2']);
      const mNode = await readNode('msg-395-s');
      assert.deepEqual(mNode.body, { text: 'Keep msg' });
      assert.deepEqual([...mNode.tags].sort(), ['channel:main', 'message']);
      const mpNode = await readNode('msg-395-p');
      assert.deepEqual(mpNode.body, { text: 'Keep page msg' });
      assert.deepEqual([...mpNode.tags].sort(), ['channel:main', 'message']);
      const dNode = await readNode('doc-395-s');
      assert.deepEqual(dNode.body, { message: 'Keep doc' });
      assert.deepEqual([...dNode.tags].sort(), ['doc', 'note', 'view:class:vc_ops-2']);

      const insts = ((await apiJson('GET', '/api/views/instances?class_id=vc_ops-2'))['instances'] as Array<{ instance: Record<string, unknown>; follows_selection_of?: string }>) ?? [];
      const sib = insts.find((x) => x.instance['id'] === sibInstId);
      assert.ok(sib, 'sibling instance survives');
      assert.equal(sib.instance['link_bindings'] ?? null, null, 'sibling link_bindings pruned');
      assert.equal(sib.follows_selection_of ?? null, null, 'sibling follows_selection pruned');
    } finally {
      tab2.tc.close();
      tab3.tc.close();
      await fetch(`http://127.0.0.1:${chromePort}/json/close/${tab2.id}`).catch(() => {});
      await fetch(`http://127.0.0.1:${chromePort}/json/close/${tab3.id}`).catch(() => {});
    }

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero task-395 page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero task-395 console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero task-395 HTTP >= 400 errors');
  });

  it('14. task-fw-6df5f4cd36d64514: removes catalog row +, opens topbar New view on first tap, and adds to dashboard explicitly with 0ms feedback + Undo/rollback', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const ws = 'plus-audit';
    const shotDir = process.env['IMP_VIEWS_SHOT_DIR']?.trim();
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      await ev(`
        await Promise.race([
          Promise.allSettled(document.getAnimations().map((a) => a.finished)),
          new Promise((r) => setTimeout(r, 400)),
        ]);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const png = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, name), Buffer.from(String(png['data']), 'base64'));
    };
    const clearToasts = () => ev(`for (const t of document.querySelectorAll('imp-toast')) { if (typeof t.dismiss === 'function') t.dismiss(); t.remove(); }`);
    const lastToast = `[...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1)`;
    const dashBadge = () => ev<number>(`
      const t = document.querySelector('[data-part="catalog-tabs"]')?.tabs?.find((x) => x.id === 'dashboard');
      return typeof t?.badge === 'number' ? t.badge : -1;
    `);
    const checkBar = async (sel: string, label: string, mobile: boolean): Promise<void> => {
      const r = await ev<{
        found: boolean; wrap: string; spread: number; ov: number; docOv: number;
        small: string[]; overlaps: string[];
      }>(`
        const bar = document.querySelector(${JSON.stringify(sel)});
        if (!bar) return { found: false, wrap: '', spread: 0, ov: 0, docOv: 0, small: [], overlaps: [] };
        const cs = getComputedStyle(bar);
        const kids = [...bar.children].filter((c) => {
          if (c.hasAttribute('hidden') || c.hasAttribute('popover')) return false;
          const kcs = getComputedStyle(c);
          if (kcs.display === 'none' || kcs.position === 'fixed' || kcs.position === 'absolute') return false;
          const kr = c.getBoundingClientRect();
          return kr.width > 0 && kr.height > 0;
        });
        const ys = kids.map((c) => { const kr = c.getBoundingClientRect(); return kr.top + kr.height / 2; });
        const spread = ys.length > 1 ? Math.max(...ys) - Math.min(...ys) : 0;
        const ctrls = [...bar.querySelectorAll('imp-button, button, imp-select [data-part="trigger"]')].filter((c) => {
          if (c.closest('[hidden], [popover]:not(:popover-open)')) return false;
          if (c.tagName === 'BUTTON' && c.closest('imp-button')) return false;
          const kcs = getComputedStyle(c);
          if (kcs.display === 'none' || kcs.visibility === 'hidden') return false;
          const kr = c.getBoundingClientRect();
          return kr.width > 0 && kr.height > 0;
        });
        const small = [], overlaps = [];
        const boxes = ctrls.map((c) => ({ id: c.dataset?.action || c.dataset?.part || c.getAttribute('aria-label') || c.tagName, r: c.getBoundingClientRect() }));
        for (const b of boxes) {
          if (${mobile} && (b.r.width < 43.5 || b.r.height < 43.5)) small.push(b.id + ':' + Math.round(b.r.width) + 'x' + Math.round(b.r.height));
        }
        for (let i = 0; i < boxes.length; i++) {
          for (let j = i + 1; j < boxes.length; j++) {
            const a = boxes[i].r, b = boxes[j].r;
            const ox = Math.min(a.right, b.right) - Math.max(a.left, b.left);
            const oy = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
            if (ox > 0.5 && oy > 0.5) overlaps.push(boxes[i].id + '<->' + boxes[j].id);
          }
        }
        const de = document.documentElement;
        return {
          found: true, wrap: cs.flexWrap, spread: Math.round(spread * 10) / 10,
          ov: Math.max(0, bar.scrollWidth - bar.clientWidth),
          docOv: Math.max(0, de.scrollWidth - de.clientWidth),
          small, overlaps,
        };
      `);
      assert.equal(r.found, true, `missing ${sel} (${label})`);
      assert.equal(r.wrap, 'nowrap', `${sel} must stay nowrap (${label})`);
      assert.ok(r.spread <= 4, `${sel} wrapped spread=${r.spread}px (${label})`);
      assert.ok(r.ov <= 1, `${sel} overflow ${r.ov}px (${label})`);
      assert.equal(r.docOv, 0, `document overflow ${r.docOv}px (${label})`);
      assert.deepEqual(r.small, [], `undersized coarse targets in ${sel} (${label})`);
      assert.deepEqual(r.overlaps, [], `overlapping hit boxes in ${sel} (${label})`);
    };

    await apiJson('POST', '/api/views/classes', {
      slug: 'plus-grid', title: 'Plus Grid', paradigm: 'imp.markdown@1',
      supported_surfaces: ['grid', 'pane', 'page'],
      spec: { title: 'Plus Grid', content: '## Plus Grid\n\nPlaced cleanly.' },
    });
    await apiJson('POST', '/api/views/classes', {
      slug: 'plus-page', title: 'Plus Page Only', paradigm: 'imp.markdown@1',
      supported_surfaces: ['page', 'pane'],
      spec: { title: 'Plus Page Only', content: '## Page Only\n\nNo grid surface.' },
    });

    const clsInj = await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: CLS_OBSERVER_INIT_JS });
    const clsInjId = clsInj['identifier'];
    const shellChrome = ['#pane-topbar', '#pane-bottombar', '#pane-omnibox', '.imp-wb-omnibox-dock'] as const;
    const densityEval: DensityCdpEval = {
      send: (m, p) => cdp.send(m, p),
      async eval<T>(expression: string): Promise<T> {
        const out = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
        const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
        if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
        return (out['result'] as { value?: T } | undefined)?.value as T;
      },
    };
    try {
      // 1. Cold 443x862 load: zero per-row +, clean row actions, and first-tap New View via real touch.
      await setViewport(443, 862, true);
      await ev(`window.__vwOld14 = 1;`).catch(() => {});
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&tab=catalog&workbench=${ws}` });
      await waitFor(`!window.__vwOld14 && window.__impWorkbench?.state?.sync?.peek?.()?.phase === 'live' && Boolean(document.querySelector('[data-class-id="vc_plus-grid"]') && document.querySelector('[data-class-id="vc_plus-page"]') && document.querySelector('[data-class-id="flywheel.glance"]')) && (() => { const b = document.querySelector('#pane-topbar [data-action="new-class"]'); return Boolean(b && getComputedStyle(b).visibility !== 'hidden' && b.getBoundingClientRect().width > 0); })()`, 'cold 443 catalog');
      await ev(`
        while (window.__impWorkbench?.constructions?.dismissActive?.()) {}
        const r = document.documentElement;
        r.dataset.theme = 'terminal-one-dark';
        r.dataset.scheme = 'dark';
        r.style.colorScheme = 'dark';
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
      `);
      await clearToasts();

      const catAudit = await ev<{
        addBtns: number;
        rowActions: string[];
        gridVis: string[];
        pageVis: string[];
        chatVis: string[];
        glanceVis: string[];
        tb: { aria: string | null; title: string | null; popup: string | null; w: number; h: number; covered: boolean; hit: string };
      }>(`
        const visActs = (cid) => [...document.querySelectorAll('[data-class-id="' + cid + '"] .vw-row-actions [data-action]')]
          .filter((b) => !b.hidden && !b.hasAttribute('hidden'))
          .map((b) => b.dataset.action);
        const allActs = [...new Set([...document.querySelectorAll('[data-part="catalog-list"] .vw-row-actions [data-action]')].map((b) => b.dataset.action))].sort();
        const tb = document.querySelector('#pane-topbar [data-action="new-class"]');
        const r = tb.getBoundingClientRect();
        const top = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return {
          addBtns: document.querySelectorAll('[data-part="catalog-list"] [data-action="add-instance"]').length,
          rowActions: allActs,
          gridVis: visActs('vc_plus-grid'),
          pageVis: visActs('vc_plus-page'),
          chatVis: visActs('swarm.chat'),
          glanceVis: visActs('flywheel.glance'),
          tb: {
            aria: tb.getAttribute('aria-label'),
            title: tb.getAttribute('title'),
            popup: tb.getAttribute('aria-haspopup'),
            w: r.width, h: r.height,
            covered: Boolean(top && top !== tb && !tb.contains(top)),
            hit: top ? (top.tagName + '.' + (top.className || '') + '#' + (top.id || '')) : 'none',
          },
        };
      `);
      assert.equal(catAudit.addBtns, 0, 'zero per-row add-instance buttons in catalog');
      assert.deepEqual(catAudit.rowActions, ['delete-class', 'open-view', 'restore-class', 'toggle-page-nav']);
      assert.deepEqual(catAudit.gridVis, ['toggle-page-nav', 'delete-class']);
      assert.deepEqual(catAudit.pageVis, ['toggle-page-nav', 'delete-class']);
      assert.deepEqual(catAudit.chatVis, ['toggle-page-nav', 'open-view']);
      assert.deepEqual(catAudit.glanceVis, []);
      assert.equal(catAudit.tb.aria, 'New view');
      assert.equal(catAudit.tb.title, 'New view');
      assert.equal(catAudit.tb.popup, 'dialog');
      assert.equal(catAudit.tb.covered, false, `topbar New view must not be covered (hit=${catAudit.tb.hit}, ${catAudit.tb.w}x${catAudit.tb.h})`);
      assert.ok(catAudit.tb.w >= 43.5 && catAudit.tb.h >= 43.5, `topbar New view hit box ${catAudit.tb.w}x${catAudit.tb.h}`);

      const coldClsRep = await auditLayoutDensity(densityEval, {
        name: 'plus-cat-cold@443x862',
        mobile: true,
        scopeSelector: '[data-widget="views.catalog"]',
        scrollerSelector: '.vw-catalog .vw-scroll',
        chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'],
        clsMode: 'total',
      });
      assert.equal(coldClsRep.ok, true, `cold catalog CLS/density 443x862: ${coldClsRep.violations.map((v) => v.message).join(' | ')}`);
      await resetDensityCls(densityEval);
      await ev(`document.querySelector('[data-class-id="flywheel.glance"]')?.scrollIntoView({ block: 'nearest' });`);
      await saveShot('plus_catalog_443x862.png');

      // 2. Topbar New view symmetric open/close round-trip across 443x862 (cold touch), 375x812 (touch), 1440x900 (mouse).
      for (const [w, h, mobile] of [[443, 862, true], [375, 812, true], [1440, 900, false]] as const) {
        await setViewport(w, h, mobile);
        await clearToasts();
        await checkBar('#pane-topbar', `topbar ${w}x${h}`, mobile);
        const rep = await auditOverlayRoundtrip(cdp, {
          label: `views-new-view@${w}x${h}`,
          triggerSelector: '#pane-topbar [data-action="new-class"]',
          modality: mobile ? 'touch' : 'mouse',
          hitTarget: 'icon',
          overlaySelector: '[data-part="views-editor-dialog"]',
          outsideTap: true,
          closeButtonSelector: '[data-part="views-editor-dialog"] .imp-dialog-close',
          actionSelector: '[data-part="views-editor-dialog"] [data-action="cancel-dialog"]',
          checkFocusRestore: true,
          checkPointerEscapeFocus: true,
          keyboardKeys: ['Enter', 'Space'],
        });
        assert.equal(rep.ok, true, formatRoundtripReport(rep));
        assert.equal(rep.steps['outside'], 'passed', `backdrop dismiss ran at ${w}x${h}`);

        // Verify 2nd open is synchronous (0ms, cached module) and never stacks a duplicate dialog.
        const syncOpen = await ev<number>(`
          const b = document.querySelector('#pane-topbar [data-action="new-class"]');
          b.click();
          b.click();
          return document.querySelectorAll('[data-part="views-editor-dialog"][open]').length;
        `);
        assert.equal(syncOpen, 1, `cached New view opens synchronously without stacking at ${w}x${h}`);
        if (w === 443) await saveShot('plus_new_view_443x862.png');
        await trustedClick('[data-part="views-editor-dialog"] [data-action="cancel-dialog"]');
        await waitFor(`!document.querySelector('[data-part="views-editor-dialog"]')`, `cancel closes at ${w}x${h}`);
        assert.equal(
          await ev<boolean>(`const b = document.querySelector('#pane-topbar [data-action="new-class"]'); return document.activeElement === b || Boolean(b?.contains(document.activeElement));`),
          true,
          `Cancel restores focus to New view trigger at ${w}x${h}`,
        );

        // Backdrop click also closes and restores focus to the New view trigger.
        await trustedClick('#pane-topbar [data-action="new-class"]');
        await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open] dialog[open]'))`, `reopen for backdrop at ${w}x${h}`);
        const bdPt = await ev<{ x: number; y: number }>(`
          const r = document.querySelector('[data-part="views-editor-dialog"] dialog').getBoundingClientRect();
          return { x: Math.round(window.innerWidth / 2), y: r.top > 16 ? Math.round(r.top / 2) : Math.round((r.bottom + window.innerHeight) / 2) };
        `);
        await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: bdPt.x, y: bdPt.y, button: 'left', clickCount: 1 });
        await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: bdPt.x, y: bdPt.y, button: 'left', clickCount: 1 });
        await waitFor(`!document.querySelector('[data-part="views-editor-dialog"]')`, `backdrop closes at ${w}x${h}`);
        assert.equal(
          await ev<boolean>(`const b = document.querySelector('#pane-topbar [data-action="new-class"]'); return document.activeElement === b || Boolean(b?.contains(document.activeElement));`),
          true,
          `backdrop close restores focus to New view trigger at ${w}x${h}`,
        );

        // Catalog density + 0px overflow in LTR and RTL.
        for (const dir of ['ltr', 'rtl'] as const) {
          await ev(`document.documentElement.dir = ${JSON.stringify(dir)}; await new Promise((r) => requestAnimationFrame(r));`);
          const dRep = await auditLayoutDensity(densityEval, {
            name: `plus-cat@${w}x${h}-${dir}`,
            mobile,
            scopeSelector: '[data-widget="views.catalog"]',
            scrollerSelector: '.vw-catalog .vw-scroll',
            chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'],
            clsMode: 'none',
            rowGroups: [{
              label: 'catalog-row',
              selector: '.vw-catalog .vw-row',
              maxHeightPx: mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
              checkHitOverlap: true,
            }],
          });
          assert.equal(dRep.ok, true, `catalog density ${w}x${h} ${dir}: ${dRep.violations.map((v) => v.message).join(' | ')}`);
        }
        await ev(`document.documentElement.dir = 'ltr';`);
        if (w === 1440) await saveShot('plus_catalog_1440x900.png');
      }

      // 3. Dashboard tab: explicit label-only Add to dashboard, non-grid excluded, single-row LTR/RTL.
      await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
      await waitFor(`Boolean(document.querySelector('[data-part="dash-add-select"]') && document.querySelector('[data-action="dash-add-instance"]'))`, 'dashboard controls');
      const dashMeta = await ev<{ text: string; iconOnly: boolean; svgs: number; opts: string[] }>(`
        const b = document.querySelector('[data-action="dash-add-instance"]');
        const s = document.querySelector('[data-part="dash-add-select"]');
        return {
          text: (b?.textContent || '').trim(),
          iconOnly: Boolean(b?.hasAttribute('icon-only')),
          svgs: b ? [...b.querySelectorAll('svg, imp-icon')].filter((ic) => !ic.closest('[data-part="overlay"]')).length : -1,
          opts: (s?.options || []).map((o) => o.value),
        };
      `);
      assert.equal(dashMeta.text, 'Add to dashboard');
      assert.equal(dashMeta.iconOnly, false);
      assert.equal(dashMeta.svgs, 0);
      assert.equal(dashMeta.opts.includes('vc_plus-grid'), true, 'grid user view selectable');
      assert.equal(dashMeta.opts.includes('flywheel.glance'), true, 'grid builtin view selectable');
      assert.equal(dashMeta.opts.includes('vc_plus-page'), false, 'non-grid user view excluded');
      assert.equal(dashMeta.opts.includes('swarm.chat'), false, 'page-backed module excluded');

      for (const [w, h, mobile] of [[375, 812, true], [443, 862, true], [1440, 900, false]] as const) {
        await setViewport(w, h, mobile);
        for (const dir of ['ltr', 'rtl'] as const) {
          await ev(`document.documentElement.dir = ${JSON.stringify(dir)}; await new Promise((r) => requestAnimationFrame(r));`);
          await checkBar('.vw-dashboard .vw-toolbar', `dash ${w}x${h} ${dir}`, mobile);
        }
        await ev(`document.documentElement.dir = 'ltr';`);
        if (w === 375 || w === 443) await saveShot(`plus_dash_${w}x${h}.png`);
      }

      // 4. Dashboard 0ms feedback, dedup, filter switch, 0 pending presence, 403/409/500 rollback, and 200 + Undo.
      await setViewport(443, 862, true);
      await clearToasts();
      await pickSelect('[data-part="dash-add-select"]', 'vc_plus-grid');
      const badge0 = await dashBadge();
      const held: Array<{ id: string; postData: string }> = [];
      const pendingPresence: string[] = [];
      const nextHeld = async () => {
        for (let i = 0; i < 80 && !held.length; i++) await new Promise((r) => setTimeout(r, 25));
        const item = held.shift();
        assert.ok(item, 'expected paused POST /api/views/instances');
        return item;
      };
      const fulfill = (requestId: string, responseCode: number, body: unknown, extraHeaders: Array<{ name: string; value: string }> = []) =>
        cdp.send('Fetch.fulfillRequest', {
          requestId, responseCode,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }, ...extraHeaders],
          body: Buffer.from(JSON.stringify(body)).toString('base64'),
        });
      const offFetch = cdp.on('Fetch.requestPaused', (p) => {
        const req = p['request'] as { url?: string; method?: string; postData?: string } | undefined;
        const u = req?.url ? new URL(req.url).pathname : '';
        if (req?.method === 'POST' && u === '/api/views/instances') {
          held.push({ id: String(p['requestId']), postData: req.postData ?? '' });
          return;
        }
        if (req?.method === 'POST' && u === '/api/views/triggers/presence' && (req.postData ?? '').includes('vi_pending_')) {
          pendingPresence.push(req.postData ?? '');
        }
        void cdp.send('Fetch.continueRequest', { requestId: p['requestId'] });
      });
      allowNetworkErrors = true;
      await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/views/*', requestStage: 'Request' }] });
      try {
        // 403 read-only from non-grid filter -> 0ms sync toast/filter/pending tile/badge on trusted click -> rollback + restore filter.
        await pickSelect('[data-part="dash-surface-filter"]', 'page');
        await ev(`
          window.__vwSnap403 = null;
          const btn = document.querySelector('[data-action="dash-add-instance"]');
          btn.addEventListener('click', () => {
            const p = document.querySelector('.vw-tile[data-pending="true"]');
            const canChain = Boolean(p && !p.querySelector('[data-action="open-tile"]')?.disabled
              && !p.querySelector('[data-action="move-resize"]')?.hasAttribute('disabled')
              && !p.querySelector('[data-action="remove-tile"]')?.hasAttribute('disabled'));
            const t = (window.__vwAddT = ${lastToast});
            const badge = document.querySelector('[data-part="catalog-tabs"]')?.tabs?.find((x) => x.id === 'dashboard')?.badge ?? -1;
            window.__vwSnap403 = {
              surf: document.querySelector('[data-part="dash-surface-filter"]')?.value ?? '',
              pendCount: document.querySelectorAll('.vw-tile[data-pending="true"]').length,
              canChain,
              commitState: p?.dataset.commitState ?? '',
              commitText: p?.querySelector('[data-part="commit-badge"]')?.textContent?.trim() ?? '',
              badge, tone: t?.tone ?? '', dur: t?.duration ?? -1, msg: t?.message ?? '',
            };
          }, { once: true });
        `);
        await trustedClick('[data-action="dash-add-instance"]');
        await ev(`document.querySelector('[data-action="dash-add-instance"]').click();`);
        assert.deepEqual(await ev<Record<string, unknown> | null>(`return window.__vwSnap403;`), {
          surf: 'grid', pendCount: 1, canChain: true, commitState: 'pending', commitText: 'Pending', badge: badge0 + 1,
          tone: 'info', dur: 0, msg: 'Adding Plus Grid to dashboard\u2026',
        });
        const h403 = await nextHeld();
        await new Promise((r) => setTimeout(r, 80));
        assert.equal(held.length, 0, 'duplicate add-instance click must be deduplicated');
        assert.equal(JSON.parse(h403.postData)['workbench_id'], ws);
        await fulfill(h403.id, 403, { ok: false, code: 'E_FORBIDDEN', error: 'Read-only session' });
        await waitFor(`window.__vwAddT?.tone === 'danger' && document.querySelectorAll('.vw-tile').length === 0 && document.querySelector('[data-part="dash-surface-filter"]')?.value === 'page' && (document.querySelector('[data-part="catalog-tabs"]')?.tabs?.find((x) => x.id === 'dashboard')?.badge ?? -1) === ${badge0}`, '403 rollback + filter restore');
        await ev(`const st = window.__impWorkbench.state; for (const e of st.outbox.peek()) if (e.status === 'failed') st.dismissOp(e.clientOpId);`);
        await clearToasts();

        // 409 conflict rolls back into Needs review; transient 500 stays queued for probe/retry.
        await pickSelect('[data-part="dash-surface-filter"]', 'grid');
        const pend409 = await ev<number>(`document.querySelector('[data-action="dash-add-instance"]').click(); window.__vwAddT = ${lastToast}; return document.querySelectorAll('.vw-tile[data-pending="true"]').length;`);
        assert.equal(pend409, 1, '0ms tile before 409');
        await fulfill((await nextHeld()).id, 409, { ok: false, code: 'E_VERSION_CONFLICT', error: 'stale version' });
        await waitFor(`window.__vwAddT?.tone === 'warn' && document.querySelectorAll('.vw-tile').length === 0 && (document.querySelector('[data-part="catalog-tabs"]')?.tabs?.find((x) => x.id === 'dashboard')?.badge ?? -1) === ${badge0} && window.__impWorkbench.state.outbox.peek().some((e) => e.status === 'conflict')`, '409 rollback');
        await ev(`const st = window.__impWorkbench.state; for (const e of st.outbox.peek()) if (e.status === 'conflict') await st.resolveConflict(e.clientOpId, 'take-server');`);
        await clearToasts();

        const pend500 = await ev<number>(`document.querySelector('[data-action="dash-add-instance"]').click(); window.__vwAddT = ${lastToast}; return document.querySelectorAll('.vw-tile[data-pending="true"]').length;`);
        assert.equal(pend500, 1, '0ms tile before 500');
        await fulfill((await nextHeld()).id, 500, { ok: false, error: 'create boom' }, [{ name: 'retry-after', value: '60' }]);
        await waitFor(`window.__vwAddT?.tone === 'neutral' && window.__vwAddT?.message === 'Queued Plus Grid for dashboard' && document.querySelector('.vw-tile[data-pending="true"]')?.dataset.commitState === 'queued' && (document.querySelector('[data-part="catalog-tabs"]')?.tabs?.find((x) => x.id === 'dashboard')?.badge ?? -1) === ${badge0 + 1} && window.__impWorkbench.state.outbox.peek().some((e) => e.status === 'queued' && e.needsProbe)`, '500 queues pending tile for probe');
        await ev(`
          const st = window.__impWorkbench.state;
          for (const e of st.outbox.peek()) {
            if (e.status !== 'queued') continue;
            for (let i = 0; i < 40; i++) {
              if ((await st.cancelQueued(e.clientOpId, { force: true, cascade: true })).ok) break;
              await new Promise((r) => setTimeout(r, 25));
            }
          }
        `);
        await waitFor(`document.querySelectorAll('.vw-tile').length === 0 && (document.querySelector('[data-part="catalog-tabs"]')?.tabs?.find((x) => x.id === 'dashboard')?.badge ?? -1) === ${badge0}`, 'cancelled queued 500 clears tile');
        await clearToasts();

        // 200 commit morphs same toast to ok + Undo, then Undo removes tile.
        await trustedClick('[data-action="dash-add-instance"]');
        await ev(`window.__vwAddT = ${lastToast};`);
        await cdp.send('Fetch.continueRequest', { requestId: (await nextHeld()).id });
        await waitFor(`window.__vwAddT?.tone === 'ok' && window.__vwAddT?.hasAttribute('undo') && document.querySelectorAll('.vw-tile:not([data-pending])').length === 1 && !document.querySelector('.vw-tile[data-pending]') && (document.querySelector('[data-part="catalog-tabs"]')?.tabs?.find((x) => x.id === 'dashboard')?.badge ?? -1) === ${badge0 + 1}`, '200 commit + Undo');
        assert.equal(await ev<string>(`return window.__vwAddT?.message ?? '';`), 'Added Plus Grid to dashboard');
        const addedId = await ev<string>(`return document.querySelector('.vw-tile')?.dataset.instanceId ?? '';`);
        assert.ok(addedId.startsWith('vi_') && !addedId.startsWith('vi_pending_'));
        assert.equal(await dashBadge(), badge0 + 1);
        await trustedClick('imp-toast button[data-kind="undo"]');
        await waitFor(`document.querySelectorAll('.vw-tile').length === 0 && [...document.querySelectorAll('imp-toast')].some((t) => !t.dismissed && t.tone === 'neutral' && t.message === 'Removed Plus Grid')`, 'Undo removes dashboard tile');
        await waitFor(`(document.querySelector('[data-part="catalog-tabs"]')?.tabs?.find((x) => x.id === 'dashboard')?.badge ?? -1) === ${badge0}`, 'badge restored after Undo');
        const afterUndo = ((await apiJson('GET', '/api/views/instances?include_closed=true'))['instances'] as Array<{ instance: { id: string; lifecycle: string } }>)
          .find((r) => r.instance.id === addedId);
        assert.equal(afterUndo?.instance.lifecycle, 'soft_closed');
        assert.deepEqual(pendingPresence, [], 'zero trigger presence calls for pending instance');
      } finally {
        offFetch();
        while (held.length) await cdp.send('Fetch.continueRequest', { requestId: held.shift()!.id }).catch(() => {});
        await cdp.send('Fetch.disable').catch(() => {});
        allowNetworkErrors = false;
      }

      // 5. Offline state disables online-only New view while Add to dashboard queues locally with 0 POSTs + pre-send Undo.
      await clearToasts();
      const postsBeforeOff = requests.filter((r) => r.method === 'POST' && r.pathname === '/api/views/instances').length;
      allowNetworkErrors = true;
      try {
        await cdp.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
        await ev(`window.dispatchEvent(new Event('offline'));`);
        await waitFor(`document.querySelector('#pane-topbar [data-action="new-class"]')?.hasAttribute('disabled')`, 'offline disables new-class');
        assert.deepEqual(
          await ev<{ addDis: boolean; addTitle: string | null; selDis: boolean; newAria: string | null; newTitle: string | null }>(`
            const a = document.querySelector('[data-action="dash-add-instance"]');
            const s = document.querySelector('[data-part="dash-add-select"]');
            const n = document.querySelector('#pane-topbar [data-action="new-class"]');
            return { addDis: Boolean(a?.hasAttribute('disabled')), addTitle: a?.getAttribute('title') ?? null, selDis: Boolean(s?.hasAttribute('disabled')), newAria: n?.getAttribute('aria-label') ?? null, newTitle: n?.getAttribute('title') ?? null };
          `),
          { addDis: false, addTitle: null, selDis: false, newAria: 'New view (Unavailable offline)', newTitle: 'Unavailable offline' },
        );
        await ev(`document.querySelector('[data-action="dash-add-instance"]').dispatchEvent(new CustomEvent('imp-action'));`);
        await waitFor(`document.querySelector('.vw-tile[data-pending="true"]')?.dataset.commitState === 'queued' && [...document.querySelectorAll('imp-toast')].some((t) => !t.dismissed && t.tone === 'neutral' && t.hasAttribute('undo') && t.message === 'Queued Plus Grid for dashboard')`, 'offline queues tile with Undo toast');
        assert.equal(requests.filter((r) => r.method === 'POST' && r.pathname === '/api/views/instances').length, postsBeforeOff, '0 POSTs offline');
        await trustedClick('imp-toast button[data-kind="undo"]');
        await waitFor(`document.querySelectorAll('.vw-tile').length === 0 && window.__impWorkbench.state.outbox.peek().every((e) => e.status === 'acked')`, 'offline Undo cancels queued add');
      } finally {
        await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
        await ev(`window.dispatchEvent(new Event('online'));`);
        await waitFor(`!document.querySelector('#pane-topbar [data-action="new-class"]')?.hasAttribute('disabled') && window.__impWorkbench?.state.sync.peek().phase !== 'offline'`, 'back online');
        allowNetworkErrors = false;
      }
      assert.equal(requests.filter((r) => r.method === 'POST' && r.pathname === '/api/views/instances').length, postsBeforeOff, '0 POSTs after cancelled offline add');

      // 6. View detail (views.host): non-grid hides Add to dashboard; flywheel.glance fits single-row;
      //    host Add to dashboard honors ?workbench=, offers View dashboard + Undo, and Undo exits detail.
      await clearToasts();
      await clickTab('[data-part="catalog-tabs"]', 'Catalog');
      await waitFor(`Boolean(document.querySelector('[data-class-id="vc_plus-page"] [data-action="select-class"]'))`, 'catalog for host checks');
      await trustedClick('[data-class-id="vc_plus-page"] [data-action="select-class"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'vc_plus-page' && (document.querySelector('.vw-host .vw-title')?.textContent || '').includes('Plus Page Only')`, 'page-only host');
      assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-action="host-add-instance"]'));`), false, 'non-grid view hides host Add to dashboard');
      await trustedClick('.vw-host [data-action="close-detail"]');
      await waitFor(`!new URLSearchParams(location.search).has('view_id')`, 'closed page-only host');

      await trustedClick('[data-class-id="flywheel.glance"] [data-action="select-class"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'flywheel.glance' && Boolean(document.querySelector('[data-action="host-add-instance"]'))`, 'glance host');
      assert.deepEqual(
        await ev<{ text: string; iconOnly: boolean; hasFork: boolean }>(`
          const b = document.querySelector('[data-action="host-add-instance"]');
          return { text: (b?.textContent || '').trim(), iconOnly: Boolean(b?.hasAttribute('icon-only')), hasFork: Boolean(document.querySelector('[data-action="host-fork-class"]')) };
        `),
        { text: 'Add to dashboard', iconOnly: false, hasFork: true },
      );
      for (const [w, h] of [[375, 812], [443, 862]] as const) {
        await setViewport(w, h, true);
        for (const dir of ['ltr', 'rtl'] as const) {
          await ev(`document.documentElement.dir = ${JSON.stringify(dir)}; await new Promise((r) => requestAnimationFrame(r));`);
          await checkBar('.vw-host .vw-header', `glance host ${w}x${h} ${dir}`, true);
        }
        await ev(`document.documentElement.dir = 'ltr';`);
        const titleW = await ev<number>(`return document.querySelector('.vw-host .vw-title')?.getBoundingClientRect().width ?? 0;`);
        assert.ok(titleW >= 40, `glance host title width ${titleW}px at ${w}x${h}`);
        await saveShot(`plus_host_glance_${w}x${h}.png`);
      }
      await trustedClick('.vw-host [data-action="close-detail"]');
      await waitFor(`!new URLSearchParams(location.search).has('view_id')`, 'closed glance host');

      await setViewport(443, 862, true);
      await clearToasts();
      await trustedClick('[data-class-id="vc_plus-grid"] [data-action="select-class"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'vc_plus-grid' && Boolean(document.querySelector('[data-action="host-add-instance"]'))`, 'plus-grid host');
      await trustedClick('[data-action="host-add-instance"]');
      await waitFor(`(() => { const p = new URLSearchParams(location.search); const t = ${lastToast}; return p.get('tab') === 'dashboard' && (p.get('view_id') || '').startsWith('vi_') && t?.tone === 'ok' && t?.hasAttribute('undo') && t?.action === 'View dashboard'; })()`, 'host add settled with View dashboard + Undo');
      const hostInst1 = await ev<string>(`return new URLSearchParams(location.search).get('view_id') || '';`);
      const toastFit = await ev<{ left: number; right: number; vw: number; ov: number; msg: string }>(`
        const t = ${lastToast};
        const r = t.getBoundingClientRect();
        return { left: r.left, right: r.right, vw: window.innerWidth, ov: Math.max(0, t.scrollWidth - t.clientWidth), msg: t.message };
      `);
      assert.equal(toastFit.msg, 'Added Plus Grid to dashboard');
      assert.ok(toastFit.left >= 0 && toastFit.right <= toastFit.vw + 0.5 && toastFit.ov <= 1, `toast clipped: ${JSON.stringify(toastFit)}`);
      await saveShot('plus_host_toast_443x862.png');
      const inst1Rec = ((await apiJson('GET', '/api/views/instances'))['instances'] as Array<{ instance: { id: string; placement: { workbench_id: string } } }>)
        .find((r) => r.instance.id === hostInst1);
      assert.equal(inst1Rec?.instance.placement.workbench_id, ws, 'host Add to dashboard honors ?workbench=');

      await trustedClick('imp-toast button[data-kind="action"]');
      await waitFor(`new URLSearchParams(location.search).get('tab') === 'dashboard' && !new URLSearchParams(location.search).has('view_id') && Boolean(document.querySelector('.vw-tile[data-instance-id="${hostInst1}"]'))`, 'View dashboard reveals placed tile');
      await clickTab('[data-part="catalog-tabs"]', 'Catalog');
      await waitFor(`(document.querySelector('[data-class-id="vc_plus-grid"]')?.textContent || '').includes('1 placed')`, 'catalog reflects 1 placed');

      // Second host add -> Undo exits removed instance detail and leaves only hostInst1.
      await clearToasts();
      await trustedClick('[data-class-id="vc_plus-grid"] [data-action="select-class"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'vc_plus-grid' && Boolean(document.querySelector('[data-action="host-add-instance"]'))`, 'plus-grid host 2');
      await trustedClick('[data-action="host-add-instance"]');
      await waitFor(`(() => { const p = new URLSearchParams(location.search); const t = ${lastToast}; return p.get('tab') === 'dashboard' && (p.get('view_id') || '').startsWith('vi_') && t?.tone === 'ok' && t?.hasAttribute('undo'); })()`, 'host add 2 settled');
      const hostInst2 = await ev<string>(`return new URLSearchParams(location.search).get('view_id') || '';`);
      assert.notEqual(hostInst2, hostInst1);
      await trustedClick('imp-toast button[data-kind="undo"]');
      await waitFor(`new URLSearchParams(location.search).get('tab') === 'dashboard' && !new URLSearchParams(location.search).has('view_id') && !document.querySelector('.vw-tile[data-instance-id="${hostInst2}"]') && Boolean(document.querySelector('.vw-tile[data-instance-id="${hostInst1}"]')) && window.__impWorkbench.state.outbox.peek().every((e) => e.status === 'acked')`, 'host Undo exits detail & leaves first tile');

      // Check focus-visible on dash-add-instance at 443x862.
      await clearToasts();
      const dashFocus = await auditFocusVisible(densityEval, ['[data-action="dash-add-instance"]']);
      assert.deepEqual(dashFocus.filter((s) => !s.ok), [], 'dash-add-instance focus ring unclipped');
    } finally {
      await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: clsInjId }).catch(() => {});
      await ev(`const r = document.documentElement; r.dir = 'ltr'; r.dataset.theme = 'default'; delete r.dataset.scheme; r.style.colorScheme = '';`).catch(() => {});
    }

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero task-fw-6df5f4cd36d64514 page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero task-fw-6df5f4cd36d64514 console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero task-fw-6df5f4cd36d64514 HTTP >= 400 errors');
  });

  it('15. rejects broken imp.doc@1 on save and renders/filters/clicks canonical imp.doc@1 with mock records (1440 & 443)', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const shotDir = process.env['IMP_VW_SHOT_DIR']?.trim();
    if (shotDir) mkdirSync(shotDir, { recursive: true });
    const snap = async (name: string): Promise<void> => {
      if (!shotDir) return;
      await ev(`await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
      const r = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, `${name}.png`), Buffer.from(String(r['data']), 'base64'));
    };

    const tags = ['view_record', 'view:class:vc_review-queue', 'view:collection:reviews'];
    const caps = {
      capabilities: [
        'ui.read',
        ...tags.map((t) => `state.read:${t}`),
        'plugin.action:reviews.queue.sync',
        'plugin.action:reviews.queue.dismiss',
      ],
      reads: tags,
      writes: [],
    };
    const ownership = {
      shared_reads: [],
      owned_data: {
        record_collections: [{
          name: 'reviews',
          schema_version: 1,
          max_rows: 200,
          fields: {
            relation: { type: 'string', required: true },
            link_md: { type: 'string', required: true },
            status_label: { type: 'string', required: true },
            status_tone: { type: 'string', required: true },
          },
        }],
      },
      ephemeral_keys: ['filter_relation'],
    };

    // 1. Broken imp.doc@1 (bare-string param, each.as, object each.key, $op/$query/$param/$item, heading, ariaLabel) fails closed on save.
    const brokenRes = await apiRaw(srv.baseUrl, 'POST', '/api/views/classes', {
      slug: 'review-queue-bad',
      title: 'Broken Queue',
      paradigm: 'imp.doc@1',
      capabilities: caps,
      data_ownership: ownership,
      spec: {
        schemaVersion: 1,
        id: 'review-queue-bad',
        title: 'Broken Queue',
        params: { relation: 'all' },
        queries: { items: { kind: 'nodes', tags, limit: 100, orderBy: { field: 'updated_at', dir: 'desc' } } },
        capabilities: caps,
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [
            { id: 'scope-filter', tag: 'imp-select', bind: { scope: 'param', key: 'relation' }, props: { ariaLabel: 'Filter reviews' } },
            { id: 'total-badge', tag: 'imp-badge', props: { text: { $op: 'len', args: [{ $query: 'items' }] } } },
            { id: 'empty-state', tag: 'imp-state-card', when: { $op: 'eq', args: [{ $op: 'len', args: [{ $query: 'items' }] }, 0] }, props: { kind: 'empty', heading: 'Queue clear' } },
            {
              id: 'item-list',
              tag: 'imp-stack',
              each: {
                source: { $query: 'items' },
                as: 'row',
                key: { $item: 'row.id' },
                template: {
                  id: 'item-row',
                  tag: 'imp-stack',
                  when: { $op: 'eq', args: [{ $param: 'relation' }, 'all'] },
                  children: [{ id: 'item-link', tag: 'imp-markdown', props: { markdown: { $item: 'row.body.data.link_md' } } }],
                },
              },
            },
          ],
        },
      },
    });
    assert.equal(brokenRes.status, 400, `broken imp.doc@1 must be rejected 400, got ${brokenRes.status}: ${brokenRes.text}`);
    assert.match(brokenRes.text, /params\.relation/);
    assert.match(brokenRes.text, /hint:/);

    // 2. Save canonical imp.doc@1 with filter select, count badge, empty state, callout,
    //    each.template.children (markdown link + status badge), and two-way + one-way action buttons.
    const validSpec = {
      schemaVersion: 1,
      id: 'review-queue',
      title: 'Review Queue',
      params: { relation: { default: 'all', url: true } },
      queries: { items: { kind: 'nodes', tags, limit: 100, orderBy: { field: 'updated_at', dir: 'desc' } } },
      capabilities: caps,
      commands: [
        {
          id: 'reviews.sync',
          title: 'Sync queue',
          description: 'Refresh pending reviews for the active filter.',
          door: 'two-way',
          capabilities: ['plugin.action:reviews.queue.sync'],
          op: { call: { method: 'reviews.queue.sync', args: { relation: { $ref: 'param.relation' } } } },
        },
        {
          id: 'reviews.dismiss',
          title: 'Dismiss all',
          description: 'Clear all pending review reminders.',
          door: 'one-way',
          capabilities: ['plugin.action:reviews.queue.dismiss'],
          op: { call: { method: 'reviews.queue.dismiss', args: { scope: { $ref: 'param.relation' } } } },
          confirm: { title: 'Dismiss review reminders?', summary: 'Clears reminders for the current filter.', actionLabel: 'Dismiss', tone: 'danger' },
        },
      ],
      root: {
        id: 'root',
        tag: 'imp-stack',
        props: { direction: 'column', gap: '3' },
        children: [
          {
            id: 'toolbar',
            tag: 'imp-stack',
            props: { direction: 'row', align: 'center', justify: 'between', gap: '2', wrap: true },
            children: [
              {
                id: 'scope-filter',
                tag: 'imp-select',
                bind: { scope: 'param', key: 'relation' },
                props: {
                  'aria-label': 'Filter pending reviews',
                  size: 'sm',
                  options: [
                    { value: 'all', label: 'All pending' },
                    { value: 'incoming', label: 'Incoming reviews' },
                    { value: 'authored', label: 'Authored by me' },
                  ],
                },
              },
              {
                id: 'actions',
                tag: 'imp-stack',
                props: { direction: 'row', align: 'center', gap: '2' },
                children: [
                  { id: 'total-badge', tag: 'imp-badge', props: { variant: 'soft', dot: true, tone: 'warn', text: { $fn: 'count', args: [{ $ref: 'query.items' }] } } },
                  { id: 'sync-btn', tag: 'imp-button', props: { label: 'Sync', size: 'sm', variant: 'secondary' }, on: { 'imp-action': { command: 'reviews.sync' } } },
                  { id: 'dismiss-btn', tag: 'imp-button', props: { label: 'Dismiss', size: 'sm', variant: 'danger' }, on: { 'imp-action': { command: 'reviews.dismiss' } } },
                ],
              },
            ],
          },
          { id: 'hint-banner', tag: 'imp-callout', props: { tone: 'info', title: 'Queue status', text: 'Synced from fixture records.' } },
          {
            id: 'empty-state',
            tag: 'imp-state-card',
            when: { $fn: 'eq', args: [{ $fn: 'count', args: [{ $ref: 'query.items' }] }, 0] },
            props: { kind: 'empty', title: 'Queue clear', description: 'No pending reviews require your attention.' },
          },
          {
            id: 'item-list',
            tag: 'imp-stack',
            props: { direction: 'column', gap: '2' },
            each: {
              source: { $ref: 'query.items' },
              key: 'id',
              template: {
                id: 'item-row',
                tag: 'imp-stack',
                props: { direction: 'row', align: 'center', justify: 'between', gap: '2', wrap: true },
                when: {
                  $fn: 'or',
                  args: [
                    { $fn: 'eq', args: [{ $ref: 'param.relation' }, 'all'] },
                    { $fn: 'eq', args: [{ $ref: 'param.relation' }, { $ref: 'item.body.data.relation' }] },
                  ],
                },
                children: [
                  { id: 'item-link', tag: 'imp-markdown', props: { markdown: { $ref: 'item.body.data.link_md' } } },
                  { id: 'item-status', tag: 'imp-badge', props: { variant: 'soft', tone: { $ref: 'item.body.data.status_tone' }, text: { $ref: 'item.body.data.status_label' } } },
                ],
              },
            },
          },
        ],
      },
    };
    await apiJson('POST', '/api/views/classes', {
      slug: 'review-queue',
      title: 'Review Queue',
      description: 'Pending reviews with filter and mocked actions.',
      icon: 'code',
      paradigm: 'imp.doc@1',
      params_schema: {
        relation: { type: 'string', default: 'all', enum: ['all', 'incoming', 'authored'], url: true, label: 'Scope', description: 'Filter by relation.' },
      },
      capabilities: caps,
      data_ownership: ownership,
      spec: validSpec,
    });
    const renderRes = await apiRaw(srv.baseUrl, 'GET', '/api/views/render?class_id=vc_review-queue&mode=widget');
    assert.equal(renderRes.status, 200, `render failed: ${renderRes.text}`);

    // 3. Empty-state render at desktop 1440x900 and mobile 443x862.
    await setViewport(1440, 900, false);
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&view_id=vc_review-queue&tab=catalog` });
    const surf = '[data-part="view-surface"]';
    await waitFor(`document.querySelector('${surf}')?.getAttribute('data-state') === 'live' && document.querySelector('${surf} [data-node-id="total-badge"]')?.textContent?.trim() === '0' && window.__impWorkbench?.state?.sync?.peek?.()?.phase === 'live'`, 'empty review-queue live');
    await ev(`await window.__impWorkbench.state.ready;`);
    const emptyInfo = await ev<{ title: string; hidden: boolean; callout: string; syncLabel: string; dismissLabel: string; aria: string | null; overflow: number }>(`
      const s = document.querySelector('${surf}');
      const ec = s.querySelector('[data-node-id="empty-state"]');
      return {
        title: (ec?.querySelector('[data-part="title"]')?.textContent || '').trim(),
        hidden: Boolean(ec?.hidden),
        callout: (s.querySelector('[data-node-id="hint-banner"]')?.textContent || '').trim(),
        syncLabel: (s.querySelector('[data-node-id="sync-btn"]')?.textContent || '').trim(),
        dismissLabel: (s.querySelector('[data-node-id="dismiss-btn"]')?.textContent || '').trim(),
        aria: s.querySelector('[data-node-id="scope-filter"] [data-part="trigger"]')?.getAttribute('aria-label') ?? null,
        overflow: document.documentElement.scrollWidth - window.innerWidth,
      };
    `);
    assert.equal(emptyInfo.hidden, false);
    assert.equal(emptyInfo.title, 'Queue clear');
    assert.match(emptyInfo.callout, /Synced from fixture records\./);
    assert.equal(emptyInfo.syncLabel, 'Sync');
    assert.equal(emptyInfo.dismissLabel, 'Dismiss');
    assert.equal(emptyInfo.aria, 'Filter pending reviews');
    assert.ok(emptyInfo.overflow <= 0, `desktop empty overflow: ${emptyInfo.overflow}`);
    await snap('rq-empty-1440');

    // 4. Seed 3 mock view_record rows and verify populated rendering, links, badges, and 0px overflow.
    const now = Date.now();
    const mockRows = [
      { id: 'vrec_rq_1', relation: 'incoming', link_md: '[**#101**](https://example.com/reviews/101) — Tighten parser bounds · `alice` · 3 files (+42/−8)', status_label: 'Needs review', status_tone: 'warn' },
      { id: 'vrec_rq_2', relation: 'authored', link_md: '[**#102**](https://example.com/reviews/102) — Add benchmark harness · `bob` · 5 files (+120)', status_label: '2 unresolved', status_tone: 'warn' },
      { id: 'vrec_rq_3', relation: 'incoming', link_md: '[**#103**](https://example.com/reviews/103) — Clean up flaky fixture · `carol` · 1 file (+4/−4)', status_label: 'Approved', status_tone: 'ok' },
    ];
    await apiJson('POST', '/api/commit', {
      client_op_id: 'vw-rq-seed',
      preconditions: [],
      ops: mockRows.map((r, i) => ({
        PutNode: {
          id: r.id,
          tags: ['status:active', ...tags],
          body: {
            id: r.id, class_id: 'vc_review-queue', collection: 'reviews', schema_version: 1,
            data: { relation: r.relation, link_md: r.link_md, status_label: r.status_label, status_tone: r.status_tone },
            lifecycle: 'active', created_at_ms: now + i, updated_at_ms: now + i,
          },
        },
      })),
    });

    await waitFor(`document.querySelector('${surf} [data-node-id="total-badge"]')?.textContent?.trim() === '3' && document.querySelectorAll('${surf} [data-node-id="item-link"] a').length === 3`, '3 mock rows rendered with markdown links');
    const readRows = () => ev<{ emptyHidden: boolean; total: string; visible: Array<{ href: string; text: string; badge: string; tone: string }>; overflow: number; surfOverflow: number }>(`
      const s = document.querySelector('${surf}');
      const rows = [...s.querySelectorAll('[data-node-id="item-row"]')].filter((r) => !r.hidden);
      return {
        emptyHidden: Boolean(s.querySelector('[data-node-id="empty-state"]')?.hidden),
        total: (s.querySelector('[data-node-id="total-badge"]')?.textContent || '').trim(),
        visible: rows.map((r) => {
          const a = r.querySelector('[data-node-id="item-link"] a');
          const b = r.querySelector('[data-node-id="item-status"]');
          return {
            href: a?.getAttribute('href') || '',
            text: (a?.textContent || '').trim(),
            badge: (b?.textContent || '').trim(),
            tone: b?.getAttribute('data-tone') || '',
          };
        }),
        overflow: document.documentElement.scrollWidth - window.innerWidth,
        surfOverflow: s.scrollWidth - s.clientWidth,
      };
    `);
    const all1440 = await readRows();
    assert.equal(all1440.emptyHidden, true);
    assert.equal(all1440.total, '3');
    assert.equal(all1440.visible.length, 3);
    assert.deepEqual(all1440.visible.map((v) => v.href).sort(), [
      'https://example.com/reviews/101',
      'https://example.com/reviews/102',
      'https://example.com/reviews/103',
    ]);
    assert.deepEqual(all1440.visible.map((v) => v.badge).sort(), ['2 unresolved', 'Approved', 'Needs review']);
    assert.ok(all1440.overflow <= 0 && all1440.surfOverflow <= 0, `1440 overflow: ${JSON.stringify(all1440)}`);
    await snap('rq-populated-1440');

    // 5. Interactive filter select + mocked two-way & one-way (confirm-gate cancel + confirm) buttons + Escape unwind + tabs.
    const calls: Array<{ classId: string; method: string; door: string; confirmed?: boolean; args: Record<string, unknown> }> = [];
    const offFetch = cdp.on('Fetch.requestPaused', (p) => {
      const req = p['request'] as { url?: string; method?: string; postData?: string } | undefined;
      if (req?.method === 'POST' && req.url?.includes('/api/views/action')) {
        const body = JSON.parse(req.postData || '{}') as {
          class_id: string; method: string; door: string; confirmed?: boolean; args: Record<string, unknown>;
        };
        calls.push({
          classId: body.class_id, method: body.method, door: body.door,
          ...(body.confirmed !== undefined && { confirmed: body.confirmed }), args: body.args,
        });
        void cdp.send('Fetch.fulfillRequest', {
          requestId: p['requestId'],
          responseCode: 200,
          responseHeaders: [{ name: 'content-type', value: 'application/json' }],
          body: Buffer.from(JSON.stringify({ ok: true, state: { mocked: true } })).toString('base64'),
        });
      } else {
        void cdp.send('Fetch.continueRequest', { requestId: p['requestId'] });
      }
    });
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/views/action*', requestStage: 'Request' }] });
    try {
      await ev(`window.__rqSel = document.querySelector('${surf} [data-node-id="scope-filter"]');`);
      await pickSelect(`${surf} [data-node-id="scope-filter"]`, 'authored');
      await waitFor(`[...document.querySelectorAll('${surf} [data-node-id="item-row"]')].filter((r) => !r.hidden).length === 1`, 'filtered to 1 authored row');
      assert.equal(await ev<boolean>(`return window.__rqSel === document.querySelector('${surf} [data-node-id="scope-filter"]');`), true, 'filter updates in place');
      const authRows = await readRows();
      assert.deepEqual(authRows.visible.map((v) => v.text), ['#102']);

      // Two-way button dispatches mocked action with current param.relation.
      await trustedClick(`${surf} [data-node-id="sync-btn"]`);
      for (let i = 0; i < 80 && calls.length < 1; i++) await new Promise((r) => setTimeout(r, 25));
      assert.deepEqual(calls, [{
        classId: 'vc_review-queue', method: 'reviews.queue.sync', door: 'two-way', args: { relation: 'authored' },
      }]);

      // One-way button opens host-sealed #imp-wb-confirm-gate: cancel sends 0 calls, confirm sends 1.
      await trustedClick(`${surf} [data-node-id="dismiss-btn"]`);
      await waitFor(`document.getElementById('imp-wb-confirm-gate')?.open === true && document.querySelector('#imp-wb-confirm-gate dialog')?.open === true`, 'one-way confirm gate opens');
      assert.equal(await ev<string>(`return document.getElementById('imp-wb-confirm-gate').title;`), 'Dismiss review reminders?');
      await trustedClick('#imp-wb-confirm-gate [data-part="cancel"]');
      await waitFor(`document.getElementById('imp-wb-confirm-gate')?.open === false && !document.querySelector('#imp-wb-confirm-gate dialog')?.open`, 'confirm gate closed on cancel');
      assert.equal(calls.length, 1, 'cancel must not invoke one-way action');

      await trustedClick(`${surf} [data-node-id="dismiss-btn"]`);
      await waitFor(`(() => { const g = document.getElementById('imp-wb-confirm-gate'); return Boolean(g?.open && !g.guarded && g.querySelector('dialog')?.open && !g.querySelector('[data-part="confirm"]')?.disabled); })()`, 'confirm gate ready');
      await trustedClick('#imp-wb-confirm-gate [data-part="confirm"]');
      for (let i = 0; i < 80 && calls.length < 2; i++) await new Promise((r) => setTimeout(r, 25));
      assert.deepEqual(calls[1], {
        classId: 'vc_review-queue', method: 'reviews.queue.dismiss', door: 'one-way', confirmed: true, args: { scope: 'authored' },
      });
      await waitFor(`document.getElementById('imp-wb-confirm-gate')?.open === false && !document.querySelector('#imp-wb-confirm-gate dialog')?.open`, 'confirm gate closed on confirm');

      // Escape resets active scope-filter back to 'all' without closing detail pane.
      await ev(`document.querySelector('${surf} [data-node-id="scope-filter"] [data-part="trigger"]')?.focus();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape' });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape' });
      await waitFor(`document.querySelector('${surf} [data-node-id="scope-filter"]')?.value === 'all' && [...document.querySelectorAll('${surf} [data-node-id="item-row"]')].filter((r) => !r.hidden).length === 3`, 'Escape resets scope-filter to all');

      // Link click is reachable & non-empty (intercept navigation cleanly).
      const clickedHref = await ev<string>(`
        return new Promise((resolve) => {
          const a = document.querySelector('${surf} [data-node-id="item-link"] a');
          a.addEventListener('click', (e) => { e.preventDefault(); resolve(a.getAttribute('href') || ''); }, { once: true });
          a.click();
        });
      `);
      assert.match(clickedHref, /^https:\/\/example\.com\/reviews\/10[123]$/);

      // Mobile 443x862 populated + filtered + Inspect/Preview tab roundtrip.
      await setViewport(443, 862, true);
      await waitFor(`document.querySelector('${surf}')?.getAttribute('data-state') === 'live'`, 'mobile review-queue live');
      const mobAll = await readRows();
      assert.equal(mobAll.visible.length, 3);
      assert.ok(mobAll.overflow <= 0 && mobAll.surfOverflow <= 0, `443 overflow: ${JSON.stringify(mobAll)}`);
      await snap('rq-populated-443');

      await pickSelect(`${surf} [data-node-id="scope-filter"]`, 'incoming');
      await waitFor(`[...document.querySelectorAll('${surf} [data-node-id="item-row"]')].filter((r) => !r.hidden).length === 2 && !document.querySelector('${surf} [data-node-id="scope-filter"] .imp-select-popup:popover-open')`, 'mobile filtered to 2 incoming rows');
      assert.equal(await ev<string>(`return getComputedStyle(document.querySelector('${surf} [data-node-id="item-link"] p') || document.querySelector('${surf} [data-node-id="item-link"]')).textAlign;`), 'start', 'imp-stack[align="center"] must not center-align wrapped markdown');
      await snap('rq-filtered-443');

      await clickTab('[data-part="host-tabs"]', 'Inspect');
      await waitFor(`location.search.includes('section=inspect')`, 'switched to Inspect tab');
      await clickTab('[data-part="host-tabs"]', 'Preview');
      await waitFor(`!location.search.includes('section=inspect')`, 'returned to Preview tab');
    } finally {
      offFetch();
      await cdp.send('Fetch.disable').catch(() => {});
      await ev(`delete window.__rqSel;`).catch(() => {});
      // Clean up temporary mock records and restore desktop viewport.
      await apiJson('POST', '/api/commit', {
        client_op_id: 'vw-rq-cleanup',
        preconditions: [],
        ops: mockRows.map((r) => ({ DeleteNode: { id: r.id } })),
      });
      await setViewport(1440, 900, false);
    }

    await waitFor(`document.querySelector('${surf} [data-node-id="total-badge"]')?.textContent?.trim() === '0' && !document.querySelector('${surf} [data-node-id="empty-state"]')?.hidden`, 'empty state restored after mock cleanup');
    assert.equal(await countNodesByTag('view:collection:reviews'), 0, 'zero leftover mock records');
    try {
      await setViewport(443, 862, true);
      await waitFor(`document.querySelector('${surf}')?.getAttribute('data-state') === 'live' && !document.querySelector('${surf} [data-node-id="empty-state"]')?.hidden`, 'mobile empty review-queue live');
      const mobEmpty = await readRows();
      assert.equal(mobEmpty.visible.length, 0);
      assert.ok(mobEmpty.overflow <= 0 && mobEmpty.surfOverflow <= 0, `443 empty overflow: ${JSON.stringify(mobEmpty)}`);
      await snap('rq-empty-443');
    } finally {
      await setViewport(1440, 900, false);
    }

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero imp.doc@1 page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero imp.doc@1 console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero imp.doc@1 HTTP >= 400 errors');
  });

  it('16. task-358: renders multi-source declarative Flywheel View, filters/selects/acts, enforces taint & offline E_OFFLINE_ONE_WAY, forks & edits, and passes 4 viewports', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const fwSrv = await startServer(SERVER_BIN!, true);
    let noSwScriptId = '';
    try {
      for (let i = 0; i < 80; i++) {
        const r = await apiRaw(fwSrv.baseUrl, 'GET', '/api/views/classes/flywheel.flywheel');
        if (r.status === 200) break;
        await new Promise((res) => setTimeout(res, 150));
      }

      // 1. Seed two active tasks and two pending triage bindings for live KPIs & filterable rows.
      const seedNow = Date.now();
      const mkBinding = (slug: string, title: string, rev = `fp-${slug}`) => ({
        PutNode: {
          id: `flywheel_binding:${slug}`,
          tags: ['flywheel_binding', 'triage:pending', 'phase:awaiting_triage', 'source:health:arch', 'executor:impromptu'],
          body: {
            binding_id: `flywheel_binding:${slug}`,
            source_name: 'health:arch',
            source_item_id: `arch:${slug}`,
            dedup_key: `health:arch:${slug}`,
            item_kind: { custom: 'health_finding' },
            author: 'health:arch',
            trusted_author: true,
            title,
            body: `Fixture finding ${slug}`,
            file_scopes: [],
            priority: 1,
            revision_fingerprint: rev,
            triage_state: { state: 'pending' },
            executor_name: 'impromptu',
            execution_phase: 'awaiting_triage',
            progress_comment_key: `fw-progress:${slug}`,
            metadata: { health_suite_id: 'arch', severity: 'warn' },
            created_at_ms: seedNow,
            updated_at_ms: seedNow,
          },
        },
      });
      const seed = await apiRaw(fwSrv.baseUrl, 'POST', '/api/commit', {
        client_op_id: 'vw-fw-seed-1',
        preconditions: [],
        ops: [
          { PutNode: { id: 'task-fw-alpha', tags: ['task', 'status:needs_decision', 'channel:imp::flywheel', 'waiting:human:owner'], body: { title: 'Alpha triage item', status: 'needs_decision', channel: 'imp::flywheel' } } },
          { PutNode: { id: 'task-fw-beta', tags: ['task', 'status:needs_decision', 'channel:imp::flywheel', 'waiting:human:owner'], body: { title: 'Beta triage item', status: 'needs_decision', channel: 'imp::flywheel' } } },
          mkBinding('alpha', 'Alpha triage finding'),
          mkBinding('beta', 'Beta triage finding'),
        ],
      });
      assert.equal(seed.status, 200, `seed tasks: ${seed.text}`);

      // 2. HTTP grammar bounds: duplicate source key, explicit empty sources, and 9 sources rejected.
      const dupResp = await fetch(`${fwSrv.baseUrl}/api/views/classes`, {
        method: 'POST',
        headers: { Origin: fwSrv.baseUrl, 'content-type': 'application/json' },
        body: '{"slug":"dup-src","title":"Dup","spec":{"v":1,"title":"Dup","sources":{"a":{"read":{"Nodes":{"tags":["task"],"limit":10}}},"a":{"read":{"Nodes":{"tags":["task"],"limit":10}}}},"atoms":[{"kind":"text","variant":"body","template":"x"}]}}',
      });
      assert.equal(dupResp.status, 400);
      assert.match(await dupResp.text(), /duplicate_source/);
      const emptyResp = await apiRaw(fwSrv.baseUrl, 'POST', '/api/views/classes', {
        slug: 'empty-src', title: 'Empty',
        spec: { v: 1, title: 'Empty', sources: {}, atoms: [{ kind: 'text', variant: 'body', template: 'x' }] },
      });
      assert.equal(emptyResp.status, 400);
      assert.match(emptyResp.text, /empty_sources/);
      const nineSources = Object.fromEntries(
        Array.from({ length: 9 }, (_, i) => [`s${i}`, { capability: 'state.read:task', read: { Nodes: { tags: ['task'], limit: 10 } } }]),
      );
      const nineResp = await apiRaw(fwSrv.baseUrl, 'POST', '/api/views/classes', {
        slug: 'nine-src', title: 'Nine',
        spec: { v: 1, title: 'Nine', capabilities: ['ui.read', 'state.read:task'], sources: nineSources, atoms: [{ kind: 'text', variant: 'body', template: 'x' }] },
      });
      assert.equal(nineResp.status, 400);
      assert.match(nineResp.text, /too_many_sources/);

      // 3. Ring 3b / tainted render clamp + /api/views/action fail-closed guards.
      const fwGet = await apiRaw(fwSrv.baseUrl, 'GET', '/api/views/classes/flywheel.flywheel');
      assert.equal(fwGet.status, 200, fwGet.text);
      const fwCls = ((fwGet.json!['record'] as Record<string, unknown>)['class'] as Record<string, unknown>);
      assert.equal(fwCls['origin'], 'plugin');
      assert.equal(fwCls['paradigm'], 'imp.view@1');
      const fwShaBefore = String(fwCls['spec_sha256']);

      const taintRender = await apiRaw(fwSrv.baseUrl, 'GET', '/api/views/render?class_id=flywheel.flywheel&tainted=true');
      assert.equal(taintRender.status, 200, taintRender.text);
      assert.equal(taintRender.json!['tainted'], true);
      const tDoc = taintRender.json!['ui_document'] as Record<string, unknown>;
      assert.equal(((tDoc['commands'] as unknown[] | undefined) ?? []).length, 0, 'tainted render strips all mutating commands');
      assert.deepEqual((tDoc['capabilities'] as Record<string, unknown>)['capabilities'], ['state.read:flywheel', 'ui.read']);

      const taintAct = await apiRaw(fwSrv.baseUrl, 'POST', '/api/views/action', {
        class_id: 'flywheel.flywheel', method: 'flywheel.control.pause_dispatch', door: 'two-way', tainted: true, args: {},
      });
      assert.equal(taintAct.status, 403);
      assert.match(taintAct.text, /E_TAINT_BLOCKED/);
      const offAct = await apiRaw(fwSrv.baseUrl, 'POST', '/api/views/action', {
        class_id: 'flywheel.flywheel', method: 'flywheel.control.reset_breaker', door: 'one-way', offline: true, confirmed: true, args: {},
      });
      assert.equal(offAct.status, 403);
      assert.match(offAct.text, /E_OFFLINE_ONE_WAY/);
      const unconfAct = await apiRaw(fwSrv.baseUrl, 'POST', '/api/views/action', {
        class_id: 'flywheel.flywheel', method: 'flywheel.control.reset_breaker', door: 'one-way', args: {},
      });
      assert.equal(unconfAct.status, 403);
      assert.match(unconfAct.text, /E_CAPABILITY_DENIED/);

      // 4. Live declarative render at 1440x900: banner, 6 KPIs, tabs, action_bar, no raw confirm-gate.
      // Route GETs through the page (bypassing SharedWorker/SW) so CDP Network observes /api/views/render.
      const addedNoSw = await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: 'delete window.SharedWorker;' });
      noSwScriptId = String(addedNoSw['identifier'] ?? '');
      await cdp.send('Network.setBypassServiceWorker', { bypass: true });
      await setViewport(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${fwSrv.baseUrl}/?view=views&view_id=flywheel.flywheel` });
      await waitFor(`Boolean(document.querySelector('.vw-doc-mount [data-node-id="verdict_banner"] [data-vw-text]')) && document.querySelectorAll('.vw-doc-mount imp-kpi').length === 6`, 'flywheel declarative mount');
      const audit = await ev<{ banner: string; kpisOk: boolean; btns: string[]; rawGates: number; tabs: string[]; hasFork: boolean }>(`
        const m = document.querySelector('.vw-doc-mount');
        const kpis = [...m.querySelectorAll('imp-kpi')];
        return {
          banner: (m.querySelector('[data-node-id="verdict_banner"] [data-vw-text]')?.textContent || '').trim(),
          kpisOk: kpis.length === 6 && kpis.every((k) => k.getAttribute('unit') && k.getAttribute('explain') && k.getAttribute('empty-label')),
          btns: [...m.querySelectorAll('[data-node-id="operator_actions"] imp-button')].map((b) => (b.textContent || '').trim()),
          rawGates: m.querySelectorAll('imp-confirm-gate').length,
          tabs: [...m.querySelectorAll('[data-node-id="bands"] [role="tab"]')].map((t) => (t.textContent || '').trim()),
          hasFork: Boolean(document.querySelector('[data-widget="views.host"] [data-action="host-fork-class"]')),
        };
      `);
      assert.ok(audit.banner.length > 0, 'verdict banner populated');
      assert.equal(audit.kpisOk, true, 'all 6 KPIs carry unit/explain/empty-label');
      assert.deepEqual(audit.btns, ['Run health', 'Pause dispatch', 'Resume dispatch', 'Reset breaker']);
      assert.equal(audit.rawGates, 0, 'zero raw imp-confirm-gate inside UiDocument');
      assert.deepEqual(audit.tabs, ['Triaging', 'Auto-Fixing', 'Health', 'Sources']);
      assert.equal(audit.hasFork, true, '1-click host fork button visible');

      // 5. Filter parity (window select + scope filter) & preserveDom across unrelated SSE commit.
      const fReqStart = requests.length;
      await pickSelect('.vw-doc-mount [data-param="window"]', '7d');
      await waitFor(`true`, 'tick');
      for (let i = 0; i < 40 && !requests.slice(fReqStart).some((r) => r.url.includes('/api/views/render') && decodeURIComponent(r.url).includes('"window":"7d"')); i++) {
        await new Promise((res) => setTimeout(res, 100));
      }
      assert.ok(requests.slice(fReqStart).some((r) => r.url.includes('/api/views/render') && decodeURIComponent(r.url).includes('"window":"7d"')), 'window filter re-queries /api/views/render');

      await waitFor(`(document.querySelector('.vw-doc-mount [data-node-id="triage_table"]')?.rows?.filter((r) => r.kind === 'triage')?.length ?? 0) === 2`, '2 seeded triage rows');
      await setInputValue('.vw-doc-mount [data-param="scope"]', 'Alpha');
      for (let i = 0; i < 40 && !requests.slice(fReqStart).some((r) => r.url.includes('/api/views/render') && decodeURIComponent(r.url).includes('"scope":"Alpha"')); i++) {
        await new Promise((res) => setTimeout(res, 100));
      }
      assert.ok(requests.slice(fReqStart).some((r) => r.url.includes('/api/views/render') && decodeURIComponent(r.url).includes('"scope":"Alpha"')), 'scope filter re-queries /api/views/render');
      await waitFor(`(document.querySelector('.vw-doc-mount [data-node-id="triage_table"]')?.rows?.filter((r) => r.kind === 'triage')?.length ?? -1) === 1`, 'scope filter narrows triage rows to 1');
      await ev(`
        const inp = document.querySelector('.vw-doc-mount [data-param="scope"] input');
        inp?.focus();
        window.__fwMountNode = document.querySelector('.vw-doc-mount');
      `);
      await apiRaw(fwSrv.baseUrl, 'POST', '/api/commit', {
        client_op_id: 'vw-fw-sse-1',
        preconditions: [],
        ops: [{ PutNode: { id: 'msg-fw-sse', tags: ['message', 'channel:main'], body: { text: 'sse ping' } } }],
      });
      await new Promise((res) => setTimeout(res, 300));
      const preserved = await ev<{ same: boolean; val: string; focused: boolean }>(`
        const inp = document.querySelector('.vw-doc-mount [data-param="scope"] input');
        return {
          same: document.querySelector('.vw-doc-mount') === window.__fwMountNode,
          val: inp?.value || '',
          focused: document.activeElement === inp,
        };
      `);
      assert.equal(preserved.same, true, 'preserveDom keeps .vw-doc-mount across SSE');
      assert.equal(preserved.val, 'Alpha', 'filter value preserved across SSE');
      assert.equal(preserved.focused, true, 'filter focus preserved across SSE');
      await setInputValue('.vw-doc-mount [data-param="scope"]', '');
      await waitFor(`(document.querySelector('.vw-doc-mount [data-node-id="triage_table"]')?.rows?.filter((r) => r.kind === 'triage')?.length ?? -1) === 2`, 'clearing scope restores 2 triage rows');

      // 6. Tab switch + split-detail row selection on Sources table.
      await clickTab('.vw-doc-mount [data-node-id="bands"]', 'Sources');
      await waitFor(`!document.querySelector('.vw-doc-mount [data-panel="sources"]')?.hidden`, 'Sources tab panel visible');
      const srcRowSel = '.vw-doc-mount [data-node-id="sources_table"] [role="row"][data-key], .vw-doc-mount [data-node-id="sources_table"] [role="gridcell"]';
      await waitFor(`Boolean(document.querySelector(${JSON.stringify(srcRowSel)}))`, 'Sources table row rendered');
      await trustedClick(srcRowSel);
      await waitFor(`(() => { const d = document.querySelector('.vw-doc-mount [data-node-id="selected_detail"]'); return Boolean(d && [...d.querySelectorAll('imp-row')].some((r) => (r.getAttribute('subtitle') || '—') !== '—')); })()`, 'split-detail kv populated from selected row');
      await clickTab('.vw-doc-mount [data-node-id="bands"]', 'Health');
      await waitFor(`!document.querySelector('.vw-doc-mount [data-panel="health"]')?.hidden`, 'Health tab panel visible');
      await clickTab('.vw-doc-mount [data-node-id="bands"]', 'Triaging');

      // 7. Door-gated one_way confirm-gate (cancel -> 0 POSTs), offline E_OFFLINE_ONE_WAY (0 POSTs), and two_way + confirmed one_way.
      const actStart = requests.length;
      await trustedClick('.vw-doc-mount [data-action-id="reset_breaker"]');
      await waitFor(`Boolean(document.querySelector('imp-confirm-gate[open] dialog[open]'))`, 'one-way confirm gate opened');
      await trustedClick('imp-confirm-gate[open] [data-part="cancel"]');
      await waitFor(`!document.querySelector('imp-confirm-gate[open]') && !document.querySelector('imp-confirm-gate dialog[open]')`, 'confirm gate cancelled');
      assert.equal(requests.slice(actStart).filter((r) => r.url.includes('/api/views/action')).length, 0, 'cancel sends 0 action POSTs');

      allowNetworkErrors = true;
      try {
        const offStart = requests.length;
        await cdp.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
        await ev(`window.dispatchEvent(new Event('offline'));`);
        await waitFor(`document.querySelector('[data-part="view-surface"]')?.dataset.offline === 'true'`, 'surface offline');
        await trustedClick('.vw-doc-mount [data-action-id="reset_breaker"]');
        await waitFor(`[...document.querySelectorAll('imp-toast')].some((t) => (t.textContent || '').includes('E_OFFLINE_ONE_WAY'))`, 'offline E_OFFLINE_ONE_WAY toast');
        assert.equal(await ev<boolean>(`return Boolean(document.querySelector('imp-confirm-gate[open]'));`), false, 'no confirm gate while offline');
        assert.equal(requests.slice(offStart).filter((r) => r.url.includes('/api/views/action')).length, 0, 'offline sends 0 action POSTs');
      } finally {
        await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
        await ev(`window.dispatchEvent(new Event('online')); window.__impWorkbench?.state?.retryNow?.();`);
        await waitFor(`document.querySelector('[data-part="view-surface"]')?.dataset.offline === 'false' && window.__impWorkbench?.isOffline?.() === false`, 'surface and workbench back online');
        allowNetworkErrors = false;
      }

      // Two-way pause_dispatch -> resume_dispatch + confirmed one-way reset_breaker.
      const fwActStart = requests.length;
      await trustedClick('.vw-doc-mount [data-action-id="pause_dispatch"]');
      await waitFor(`[...document.querySelectorAll('imp-toast')].some((t) => (t.textContent || '').includes('Pause dispatch completed'))`, 'pause_dispatch completed');
      await trustedClick('.vw-doc-mount [data-action-id="resume_dispatch"]');
      await waitFor(`[...document.querySelectorAll('imp-toast')].some((t) => (t.textContent || '').includes('Resume dispatch completed'))`, 'resume_dispatch completed');
      await trustedClick('.vw-doc-mount [data-action-id="reset_breaker"]');
      await waitFor(`(() => { const g = document.querySelector('imp-confirm-gate[open]'); return Boolean(g && !g.guarded && g.querySelector('dialog')?.open && !g.querySelector('[data-part="confirm"]')?.disabled); })()`, 'reset_breaker confirm gate armed');
      await trustedClick('imp-confirm-gate[open] [data-part="confirm"]');
      await waitFor(`[...document.querySelectorAll('imp-toast')].some((t) => (t.textContent || '').includes('Reset breaker completed'))`, 'reset_breaker completed');
      await waitFor(`!document.querySelector('imp-confirm-gate[open]') && !document.querySelector('imp-confirm-gate dialog[open]')`, 'confirm gate closed on confirm');
      assert.equal(requests.slice(fwActStart).filter((r) => r.url.includes('/api/views/action')).length, 3, '3 verified /api/views/action POSTs');

      // 7b. Seeded triage row click: defer -> reopen -> reject -> reopen -> accept pass expected_revision CAS; stale revision rejects 409.
      const readFwTriageState = async (slug: string): Promise<string> => {
        const r = await apiRaw(fwSrv.baseUrl, 'POST', '/api/read', { Node: { id: `flywheel_binding:${slug}` } });
        const node = (r.json?.['Node'] ?? r.json?.['node']) as { body?: { triage_state?: { state?: string } } } | undefined;
        return String(node?.body?.triage_state?.state ?? '');
      };
      await waitFor(`!document.querySelector('.vw-doc-mount [data-panel="triage"]')?.hidden`, 'Triaging panel visible');
      const alphaRowSel = '.vw-doc-mount [data-node-id="triage_table"] [data-item-key="binding:flywheel_binding:alpha"]';
      await waitFor(`Boolean(document.querySelector(${JSON.stringify(alphaRowSel)}))`, 'alpha triage row rendered');
      await trustedClick(alphaRowSel);
      await waitFor(`(() => { const d = document.querySelector('.vw-doc-mount [data-node-id="selected_detail"]'); return Boolean(d && [...d.querySelectorAll('imp-row')].some((r) => r.getAttribute('subtitle') === 'flywheel_binding:alpha')); })()`, 'alpha triage row selected');
      const staleTriage = await apiRaw(fwSrv.baseUrl, 'POST', '/api/views/action', {
        class_id: 'flywheel.flywheel', method: 'flywheel.triage.accept', door: 'two-way',
        args: { binding_id: 'flywheel_binding:alpha', expected_revision: 'fp-stale' },
      });
      assert.equal(staleTriage.status, 409, `stale triage must return 409: ${staleTriage.text}`);
      assert.equal(staleTriage.json?.['code'], 'revision_conflict');
      for (const [actId, label, expectState] of [
        ['triage_defer', 'Snooze', 'deferred'],
        ['triage_reopen', 'Reopen', 'pending'],
        ['triage_reject', 'Dismiss', 'rejected'],
        ['triage_reopen', 'Reopen', 'pending'],
        ['triage_accept', 'Accept', 'accepted'],
      ] as const) {
        await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);
        await trustedClick(`.vw-doc-mount [data-action-id="${actId}"]`);
        await waitFor(`[...document.querySelectorAll('imp-toast')].some((t) => !t.dismissed && (t.textContent || '').includes(${JSON.stringify(`${label} completed`)}))`, `${actId} completed`);
        assert.equal(await readFwTriageState('alpha'), expectState, `${actId} persists ${expectState}`);
        const wantRows = expectState === 'pending' ? 2 : 1;
        await waitFor(`(document.querySelector('.vw-doc-mount [data-node-id="triage_table"]')?.rows?.filter((r) => r.kind === 'triage')?.length ?? -1) === ${wantRows}`, `${actId} refresh settled`);
      }
      await waitFor(`(document.querySelector('.vw-doc-mount [data-node-id="triage_table"]')?.rows?.filter((r) => r.kind === 'triage')?.length ?? -1) === 1`, 'accepted alpha leaves 1 pending triage row');
      // Select beta while at fp-beta, bump server revision to fp-beta-v2, and verify UI click rejects stale CAS (no auto-fill).
      const betaRowSel = '.vw-doc-mount [data-node-id="triage_table"] [data-item-key="binding:flywheel_binding:beta"]';
      await trustedClick(betaRowSel);
      await waitFor(`(() => { const d = document.querySelector('.vw-doc-mount [data-node-id="selected_detail"]'); return Boolean(d && [...d.querySelectorAll('imp-row')].some((r) => r.getAttribute('subtitle') === 'flywheel_binding:beta')); })()`, 'beta triage row selected');
      const bumpBeta = await apiRaw(fwSrv.baseUrl, 'POST', '/api/commit', {
        client_op_id: 'vw-fw-bump-beta', preconditions: [], ops: [mkBinding('beta', 'Beta triage finding v2', 'fp-beta-v2')],
      });
      assert.equal(bumpBeta.status, 200, bumpBeta.text);
      allowNetworkErrors = true;
      try {
        await ev(`for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();`);
        await trustedClick('.vw-doc-mount [data-action-id="triage_accept"]');
        await waitFor(`[...document.querySelectorAll('imp-toast')].some((t) => !t.dismissed && t.tone === 'danger')`, 'stale beta accept shows error toast');
      } finally {
        allowNetworkErrors = false;
      }
      assert.equal(await readFwTriageState('beta'), 'pending', 'stale beta accept must not mutate binding');

      // 8. Responsive parity (1440x900, 1024x768, 443x862, 375x812): 0px overflow, >= 44px coarse targets, CLS <= 0.01.
      const assertNoOverflow = async (label: string): Promise<void> => {
        const ov = await ev<{ doc: number; roots: Array<{ w: string; sw: number; cw: number }> }>(`
          await new Promise((r) => requestAnimationFrame(r));
          const roots = [...document.querySelectorAll('.vw-root, .vw-scroll')]
            .map((e) => ({ w: e.getAttribute('data-widget') || e.className, sw: e.scrollWidth, cw: e.clientWidth }))
            .filter((x) => x.cw > 0 && x.sw > x.cw);
          return { doc: document.documentElement.scrollWidth - document.documentElement.clientWidth, roots };
        `);
        assert.ok(ov.doc <= 0 && ov.roots.length === 0, `horizontal overflow at ${label}: ${JSON.stringify(ov)}`);
      };
      await ev(`
        for (const t of document.querySelectorAll('imp-toast')) t.dismiss?.();
        const sc = document.querySelector('.vw-host .vw-scroll');
        if (sc) sc.scrollTop = 0;
      `);
      const capDir = process.env['IMP_CAPTURE_DIR']?.trim();
      for (const [w, h, mobile] of [[1440, 900, false], [1024, 768, false], [443, 862, true], [375, 812, true]] as const) {
        await setViewport(w, h, mobile);
        await new Promise((res) => setTimeout(res, 150));
        await ev(`
          window.__fwCls = 0;
          window.__fwPo?.disconnect();
          window.__fwPo = new PerformanceObserver((l) => {
            for (const e of l.getEntries()) if (!e.hadRecentInput) window.__fwCls += e.value;
          });
          window.__fwPo.observe({ type: 'layout-shift', buffered: false });
        `);
        await new Promise((res) => setTimeout(res, 200));
        await assertNoOverflow(`flywheel declarative ${w}x${h}`);
        const cls = await ev<number>(`window.__fwPo?.disconnect(); return window.__fwCls || 0;`);
        assert.ok(cls <= 0.01, `CLS ${cls} > 0.01 at ${w}x${h}`);
        if (mobile) {
          const small = await ev<string[]>(`
            const bad = [];
            for (const el of document.querySelectorAll('.vw-doc-mount imp-button, .vw-doc-mount imp-tabs [role="tab"], .vw-doc-mount imp-select [data-part="trigger"], .vw-doc-mount imp-section [data-part="trigger"]')) {
              const r = el.getBoundingClientRect();
              if (r.width === 0 || r.height === 0) continue;
              if (r.width < 43.5 || r.height < 43.5) bad.push(el.tagName + ':' + (el.textContent || '').trim().slice(0, 20) + ':' + Math.round(r.width) + 'x' + Math.round(r.height));
            }
            return bad;
          `);
          assert.deepEqual(small, [], `coarse touch targets >= 44px at ${w}x${h}`);
        }
        if (capDir) {
          mkdirSync(capDir, { recursive: true });
          const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
          writeFileSync(join(capDir, `flywheel-view-${w}x${h}.png`), Buffer.from(String(shot['data']), 'base64'));
        }
      }

      // 9. Inspect + 1-click Fork into Ring 3a vc_fw-ops-copy + edit + staged widening; source untouched.
      await setViewport(1440, 900, false);
      await clickTab('[data-part="host-tabs"]', 'Inspect');
      await waitFor(`(document.querySelector('[data-part="host-inspect"]')?.textContent || '').includes('7 / 8')`, 'inspect shows 7 / 8 sources');
      const insp = await ev<{ text: string; hasDel: boolean; hasEdit: boolean; hasFork: boolean }>(`
        const p = document.querySelector('[data-part="host-inspect"]');
        return {
          text: p?.textContent || '',
          hasDel: Boolean(p?.querySelector('[data-action="delete-class"]')),
          hasEdit: Boolean(p?.querySelector('[data-action="edit-class"]')),
          hasFork: Boolean(p?.querySelector('[data-action="fork-class"]')),
        };
      `);
      assert.ok(insp.text.includes('imp.view@1') && insp.text.includes('E_VIEW_CLASS_BUILTIN'));
      assert.equal(insp.hasDel, false);
      assert.equal(insp.hasEdit, false);
      assert.equal(insp.hasFork, true);

      await trustedClick('[data-action="host-fork-class"]');
      await waitFor(`Boolean(document.querySelector('[data-part="views-fork-dialog"] [data-part="fork-slug"]'))`, 'fork dialog open');
      await setInputValue('[data-part="views-fork-dialog"] [data-part="fork-slug"]', 'fw-ops-copy');
      await trustedClick('[data-action="confirm-fork"]');
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'vc_fw-ops-copy'`, 'navigated to forked vc_fw-ops-copy');
      await waitFor(`Boolean(document.querySelector('.vw-doc-mount [data-node-id="verdict_banner"]'))`, 'forked flywheel renders live');

      const forkRec = (await apiRaw(fwSrv.baseUrl, 'GET', '/api/views/classes/vc_fw-ops-copy')).json!['record'] as Record<string, unknown>;
      const forkCls = forkRec['class'] as Record<string, unknown>;
      assert.equal(forkCls['origin'], 'user');
      assert.equal(forkCls['ring'], 'ring3a');
      assert.equal(forkCls['page'], undefined);

      // Edit title via UI editor dialog (non-widening -> v2 live).
      await clickTab('[data-part="host-tabs"]', 'Inspect');
      await waitFor(`Boolean(document.querySelector('[data-action="edit-class"]'))`, 'fork is editable');
      await trustedClick('[data-action="edit-class"]');
      await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open] [data-part="class-title"]'))`, 'edit dialog open');
      await setInputValue('[data-part="class-title"]', 'Custom Flywheel Ops');
      await trustedClick('[data-action="save-class"]');
      await waitFor(`(document.querySelector('[data-widget="views.host"] .vw-title')?.textContent || '').includes('Custom Flywheel Ops')`, 'fork title updated');

      // Capability widening on the fork stages for explicit approval; source flywheel.flywheel untouched.
      const v2Rec = (await apiRaw(fwSrv.baseUrl, 'GET', '/api/views/classes/vc_fw-ops-copy')).json!['record'] as Record<string, unknown>;
      const v2Cls = v2Rec['class'] as Record<string, unknown>;
      const v2Caps = v2Cls['capabilities'] as { capabilities: string[]; reads?: string[] };
      const widen = await apiRaw(fwSrv.baseUrl, 'POST', '/api/views/classes', {
        slug: 'fw-ops-copy', title: 'Custom Flywheel Ops', spec: v2Cls['spec'],
        params_schema: v2Cls['params_schema'], data_ownership: v2Cls['data_ownership'],
        capabilities: { ...v2Caps, capabilities: [...v2Caps.capabilities, 'plugin.action:flywheel.control.kick_train'] },
        expected_version: v2Rec['node_version'], approve_widening: false,
      });
      assert.equal(widen.status, 200, widen.text);
      assert.equal(widen.json!['staged_for_approval'], true);
      const fwAfter = ((await apiRaw(fwSrv.baseUrl, 'GET', '/api/views/classes/flywheel.flywheel')).json!['record'] as Record<string, unknown>)['class'] as Record<string, unknown>;
      assert.equal(fwAfter['spec_sha256'], fwShaBefore, 'built-in flywheel.flywheel untouched');

      assert.deepEqual(pageErrors.slice(pBefore), [], 'zero task-358 page errors');
      assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero task-358 console errors');
      assert.deepEqual(httpErrors.slice(hBefore), [], 'zero task-358 HTTP >= 400 errors');
    } finally {
      if (noSwScriptId) await cdp.send('Page.removeScriptToEvaluateOnNewDocument', { identifier: noSwScriptId }).catch(() => {});
      await cdp.send('Network.setBypassServiceWorker', { bypass: true }).catch(() => {});
      await fwSrv.stop();
    }
  });

  it('17. task-415: migrates legacy view_instance on startup, enforces workbench_id/workbench_scope & cleans view:workbench:* in /api/tags', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const migSrv = await startServer(SERVER_BIN!, true);
    try {
      // Seed a legacy persisted view_class + view_instance directly before the views plugin opens the Store.
      const seed = await apiRaw(migSrv.baseUrl, 'POST', '/api/commit', {
        client_op_id: 'vw-415-legacy-seed',
        preconditions: [],
        ops: [
          {
            PutNode: {
              id: 'vc_wb_mig',
              tags: ['view_class', 'status:active', 'view:slug:wb-mig'],
              body: {
                id: 'vc_wb_mig', slug: 'wb-mig', title: 'Migrated Card', description: 'Migrated test card', icon: 'eye',
                origin: 'user', paradigm: 'imp.markdown@1', class_version: 1, lkg_version: 1,
                spec: { title: 'Migrated Card', content: '# Migrated OK' },
                spec_sha256: 'c'.repeat(64), params_schema: {},
                capabilities: { capabilities: ['ui.read'] }, granted_manifest: { capabilities: ['ui.read'] },
                data_ownership: { shared_reads: [] }, supported_surfaces: ['grid', 'pane'],
                default_size_slot: 'md', ring: 'ring3a', trust: 'sandboxed', tainted: false, lifecycle: 'active',
              },
            },
          },
          {
            PutNode: {
              id: 'vi_wb_legacy',
              tags: ['view_instance', 'status:active', 'view:class:vc_wb_mig', 'view:surface:grid', 'view:workspace:team-ops'],
              body: {
                id: 'vi_wb_legacy', class_id: 'vc_wb_mig', upgrade_policy: 'follow_latest', surface: 'grid',
                placement: { workspace_id: 'team-ops', workspace_scope: 'shared', order: 0, size_slot: 'md', pinned: false },
                param_values: {}, filter_state: {}, lifecycle: 'active',
              },
            },
          },
        ],
      });
      assert.equal(seed.status, 200, `seed failed: ${seed.text}`);

      // First /api/views/instances call opens views plugin, runs startup view_recover, and filters by workbench_id.
      let listRes = await apiRaw(migSrv.baseUrl, 'GET', '/api/views/instances?workbench_id=team-ops');
      for (let i = 0; i < 40 && listRes.status >= 500; i++) {
        await new Promise((r) => setTimeout(r, 150));
        listRes = await apiRaw(migSrv.baseUrl, 'GET', '/api/views/instances?workbench_id=team-ops');
      }
      assert.equal(listRes.status, 200, `list failed: ${listRes.text}`);
      const listed = (listRes.json?.['instances'] as Array<{ instance: { id: string; placement: Record<string, unknown> } }>) ?? [];
      assert.deepEqual(listed.map((r) => r.instance.id), ['vi_wb_legacy']);
      assert.equal(listed[0]!.instance.placement['workbench_id'], 'team-ops');
      assert.equal(listed[0]!.instance.placement['workbench_scope'], 'shared');
      assert.equal(listed[0]!.instance.placement['workspace_id'], undefined);
      assert.equal(listed[0]!.instance.placement['workspace_scope'], undefined);

      // Persisted Store node and /api/tags are canonically rewritten with zero view:workspace:* residue.
      const nodeRes = await apiRaw(migSrv.baseUrl, 'POST', '/api/read', { Node: { id: 'vi_wb_legacy' } });
      const node = (nodeRes.json?.['Node'] ?? nodeRes.json?.['node']) as { tags: string[]; body: { placement: Record<string, unknown> } };
      assert.equal(node.body.placement['workbench_id'], 'team-ops');
      assert.equal(node.body.placement['workbench_scope'], 'shared');
      assert.equal('workspace_id' in node.body.placement, false);
      assert.equal('workspace_scope' in node.body.placement, false);
      assert.equal(node.tags.includes('view:workbench:team-ops'), true, `tags=${JSON.stringify(node.tags)}`);
      assert.equal(node.tags.some((t) => t.startsWith('view:workspace:')), false, `tags=${JSON.stringify(node.tags)}`);

      const readTags = async (): Promise<string[]> => {
        const tr = await apiRaw(migSrv.baseUrl, 'POST', '/api/read', { TagCounts: { prefix: 'view:' } });
        assert.equal(tr.status, 200, tr.text);
        assert.ok(Array.isArray(tr.json?.['TagCounts']), `unexpected TagCounts shape: ${tr.text}`);
        return (tr.json['TagCounts'] as Array<{ tag: string }>).map((t) => t.tag);
      };
      const tagsAfterMig = await readTags();
      assert.equal(tagsAfterMig.includes('view:workbench:team-ops'), true);
      assert.deepEqual(tagsAfterMig.filter((t) => t.startsWith('view:workspace:')), []);

      // Legacy workspace_id payload is rejected; canonical workbench_id + workbench_scope CRUD works.
      const badCreate = await apiRaw(migSrv.baseUrl, 'POST', '/api/views/instances', {
        class_id: 'vc_wb_mig', workspace_id: 'team-ops', surface: 'grid',
      });
      assert.equal(badCreate.status, 400, `expected 400 for legacy workspace_id, got ${badCreate.status}: ${badCreate.text}`);

      const okCreate = await apiRaw(migSrv.baseUrl, 'POST', '/api/views/instances', {
        class_id: 'vc_wb_mig', workbench_id: 'team-temp', workbench_scope: 'personal', surface: 'grid',
      });
      assert.equal(okCreate.status, 200, okCreate.text);
      const tempId = String((okCreate.json?.['instance'] as Record<string, unknown>)['id']);
      assert.equal((await readTags()).includes('view:workbench:team-temp'), true);
      const delTemp = await apiRaw(migSrv.baseUrl, 'POST', `/api/views/instances/${encodeURIComponent(tempId)}/delete`, {
        force_close: true,
      });
      assert.equal(delTemp.status, 200, delTemp.text);
      assert.equal((await readTags()).includes('view:workbench:team-temp'), false);

      // Browser renders the migrated tile under ?workbench=team-ops and preserves ?workbench= on reload & Escape.
      const pressEscape = async (): Promise<void> => {
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
        await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      };
      await setViewport(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${migSrv.baseUrl}/?view=views&tab=dashboard&workbench=team-ops` });
      await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="vi_wb_legacy"]'))`, 'migrated tile rendered in ?workbench=team-ops');
      await ev(`window.__vwOld17 = 1;`);
      await cdp.send('Page.reload', { ignoreCache: false });
      await waitFor(`!window.__vwOld17 && new URLSearchParams(location.search).get('workbench') === 'team-ops' && Boolean(document.querySelector('.vw-tile[data-instance-id="vi_wb_legacy"]'))`, 'migrated tile preserved on reload');

      // Escape resets dashboard surface filter and catalog filters while keeping tab & ?workbench= (1440 & 443).
      await ev(`
        const sel = document.querySelector('[data-part="dash-surface-filter"]');
        sel.value = 'all';
        sel.dispatchEvent(new CustomEvent('imp-change', { bubbles: true, detail: { value: 'all' } }));
        document.activeElement?.blur?.();
      `);
      await pressEscape();
      await waitFor(`document.querySelector('[data-part="dash-surface-filter"]')?.value === 'grid'`, 'dashboard surface reset to grid');
      assert.deepEqual(
        await ev<{ tab: string; wb: string }>(`const p = window.__impWorkbench.params.peek(); return { tab: p.tab, wb: p.workbench };`),
        { tab: 'dashboard', wb: 'team-ops' },
      );

      for (const [w, h, mob, q] of [[1440, 900, false, 'zzz'], [443, 862, true, 'mob-zzz']] as const) {
        await setViewport(w, h, mob);
        await cdp.send('Page.navigate', { url: `${migSrv.baseUrl}/?view=views&tab=catalog&workbench=wb-1&origin=plugin&status=trashed&q=${q}` });
        await waitFor(`Boolean(document.querySelector('[data-action="clear-filters"]'))`, `views filtered empty (${w})`);
        const histLen = await ev<number>(`document.querySelector('[data-action="clear-filters"]').focus(); return history.length;`);
        await pressEscape();
        await waitFor(`!new URLSearchParams(location.search).get('origin') && !new URLSearchParams(location.search).get('status') && !new URLSearchParams(location.search).get('q') && Boolean(document.querySelector('.vw-row'))`, `views catalog cleared (${w})`);
        assert.deepEqual(
          await ev<{ tab: string; wb: string; d: number }>(`const u = new URLSearchParams(location.search); return { tab: u.get('tab') ?? '', wb: u.get('workbench') ?? '', d: history.length - ${histLen} };`),
          { tab: 'catalog', wb: 'wb-1', d: 0 },
        );
      }

      // Shell /layout slash description and default layout manifest description use workbench terminology.
      const shellCopy = await ev<{ slashDesc: string; layoutDesc: string }>(`
        const wb = window.__impWorkbench;
        const ac = new AbortController();
        const sp = (wb.omnibox.element.providers || []).find((p) => p.id === 'workbench.omnibox.slash');
        const si = sp ? await sp.query({ trigger: '/', query: 'layout', target: null, signal: ac.signal }) : [];
        const lay = (Array.isArray(si) ? si : []).find((it) => it.id === 'slash:layout');
        const mvp = await (await fetch('/api/mvp/plugins')).json();
        const wbPlug = (mvp.enabled || []).find((e) => e.name === 'workbench');
        const defLay = (wbPlug?.layouts || []).find((l) => l.id === 'default');
        return { slashDesc: String(lay?.description ?? ''), layoutDesc: String(defLay?.description ?? '') };
      `);
      assert.equal(shellCopy.slashDesc, 'Manage workbench layout (reset, swap, float, rail)');
      assert.equal(shellCopy.layoutDesc, 'Reset workbench split ratio, dock order, and floating state.');
    } finally {
      await setViewport(1440, 900, false).catch(() => {});
      await cdp.send('Page.navigate', { url: 'about:blank' }).catch(() => {});
      await migSrv.stop();
    }

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero task-415 page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero task-415 console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero task-415 HTTP >= 400 errors');
  });

  it('21. task-506: View deletion opens strictly 1 modal across Catalog/Inspector, policy dropdowns, LTR/RTL & 1440/443/375 viewports with clean dismissal', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const setViewport = async (width: number, height: number, mobile: boolean): Promise<void> => {
      await cdp.send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: mobile ? 2 : 1, mobile });
      await cdp.send('Emulation.setTouchEmulationEnabled', mobile ? { enabled: true, maxTouchPoints: 5 } : { enabled: false });
    };
    const pressEscape = async (): Promise<void> => {
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    };
    const assertSingleModal = async (label: string, coarse: boolean): Promise<void> => {
      const st = await ev<{
        openNative: number;
        openImp: number;
        nestedInGate: number;
        deleteCount: number;
        overflow: number;
        smallTargets: string[];
      }>(`
        const d = document.querySelector('[data-part="views-delete-dialog"]');
        const g = d?.querySelector('[data-part="delete-confirm-gate"]');
        const smallTargets = [];
        if (${coarse ? 'true' : 'false'} && d) {
          for (const el of d.querySelectorAll('imp-button, .imp-dialog-close, imp-select [data-part="trigger"], [data-part="delete-confirm-gate"] button, [data-part="delete-confirm-gate"] input')) {
            if (el.hidden || el.closest('[hidden]') || getComputedStyle(el).display === 'none') continue;
            const r = el.getBoundingClientRect();
            const w = Math.max(r.width, el.offsetWidth || 0), h = Math.max(r.height, el.offsetHeight || 0);
            if (w < 43.9 || h < 43.9) smallTargets.push((el.dataset.part || el.dataset.action || el.className) + ':' + Math.round(w) + 'x' + Math.round(h));
          }
        }
        return {
          openNative: document.querySelectorAll('dialog[open]').length,
          openImp: document.querySelectorAll('imp-dialog[open]').length,
          nestedInGate: g ? g.querySelectorAll('imp-dialog, dialog').length : -1,
          deleteCount: document.querySelectorAll('[data-part="views-delete-dialog"]').length,
          overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
          smallTargets,
        };
      `);
      assert.deepEqual(
        st,
        { openNative: 1, openImp: 1, nestedInGate: 0, deleteCount: 1, overflow: 0, smallTargets: [] },
        `${label}: expected strictly 1 open modal, 0 nested dialogs, 0px overflow, >=44px coarse targets`,
      );
    };

    const spec = { schemaVersion: 1, id: 'single-modal', title: 'Single Modal', root: { id: 'r', tag: 'imp-stack', children: [{ id: 'c', tag: 'imp-callout', props: { title: 'Hi' } }] } };
    const mkCls = async (slug: string, title: string, withInst: boolean): Promise<void> => {
      const r = await apiRaw(srv.baseUrl, 'POST', '/api/views/classes', { slug, title, paradigm: 'imp.doc@1', spec: { ...spec, id: slug }, default_size_slot: 'md' });
      assert.equal(r.status, 200, r.text);
      if (withInst) {
        const ir = await apiRaw(srv.baseUrl, 'POST', '/api/views/instances', { class_id: `vc_${slug}`, workbench_id: 'default', surface: 'grid' });
        assert.equal(ir.status, 200, ir.text);
      }
    };
    await mkCls('del-single-a', 'Delete Single A', true);
    await mkCls('del-single-b', 'Delete Single B', true);

    try {
      for (const [w, h, mob, rtl, dismiss] of [
        [1440, 900, false, false, 'escape'],
        [443, 862, true, false, 'close-x'],
        [375, 812, true, true, 'cancel-btn'],
      ] as const) {
        await setViewport(w, h, mob);
        await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&tab=catalog` });
        await waitFor(`Boolean(document.querySelector('[data-class-id="vc_del-single-a"] [data-action="delete-class"]'))`, `catalog ready ${w}`);
        await ev(`document.documentElement.dir = ${JSON.stringify(rtl ? 'rtl' : 'ltr')};`);
        await ev(`document.querySelector('[data-class-id="vc_del-single-a"] [data-action="delete-class"]').scrollIntoView({ block: 'center' });`);
        await trustedClick('[data-class-id="vc_del-single-a"] [data-action="delete-class"]');
        await waitFor(`Boolean(document.querySelector('[data-part="views-delete-dialog"][open]')) && (document.querySelector('[data-part="delete-blocked-note"]')?.textContent || '').includes('E_VIEW_CLASS_IN_USE')`, `blocked ${w}`);
        await assertSingleModal(`catalog blocked ${w} ${rtl ? 'rtl' : 'ltr'}`, mob);

        // Rapid duplicate dispatch must not spawn a second delete modal.
        await ev(`document.querySelector('[data-class-id="vc_del-single-a"] [data-action="delete-class"]').dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));`);
        await assertSingleModal(`catalog dedup ${w}`, mob);

        // Open policy select popup inside modal: still strictly 1 dialog.
        await trustedClick('[data-part="delete-instance-policy"] [data-part="trigger"]');
        await waitFor(`Boolean(document.querySelector('[data-part="delete-instance-policy"] .imp-select-popup:popover-open'))`, `select popup open ${w}`);
        await assertSingleModal(`select open ${w}`, mob);
        await trustedClick('[data-part="delete-instance-policy"] [data-value="detach_snapshot"]');
        await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open && !g.guarded); })()`, `armed ${w}`);
        await assertSingleModal(`armed ${w}`, mob);

        // Dismiss via Escape, ×, or Close and verify 0 open dialogs, 0 open popovers, clean focus restore.
        if (dismiss === 'escape') await pressEscape();
        else if (dismiss === 'close-x') await trustedClick('[data-part="views-delete-dialog"] .imp-dialog-close');
        else {
          await ev(`document.querySelector('[data-action="cancel-delete"]').scrollIntoView({ block: 'center' });`);
          await trustedClick('[data-action="cancel-delete"]');
        }
        await waitFor(`!document.querySelector('[data-part="views-delete-dialog"]')`, `closed ${dismiss} ${w}`);
        const clean = await ev<{ dlgs: number; pops: number; focusedDel: boolean; activeInert: boolean }>(`
          const ae = document.activeElement;
          const activeView = document.querySelector('[data-widget="views.catalog"]');
          return {
            dlgs: document.querySelectorAll('dialog[open], imp-dialog[open]').length,
            pops: document.querySelectorAll('.imp-select-popup:popover-open').length,
            focusedDel: ae?.dataset?.action === 'delete-class' && ae?.closest('[data-class-id]')?.dataset?.classId === 'vc_del-single-a',
            activeInert: Boolean(activeView?.closest('[inert]')),
          };
        `);
        assert.deepEqual(clean, { dlgs: 0, pops: 0, focusedDel: true, activeInert: false }, `clean dismiss (${dismiss} ${w})`);
      }

      // Inspector Delete trigger: cascade_remove + purge_now -> synthetic click blocked -> trusted confirm deletes cleanly.
      await setViewport(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=views&view_id=vc_del-single-b&section=inspect` });
      await waitFor(`Boolean(document.querySelector('.vw-host [data-action="delete-class"]'))`, 'inspector delete ready');
      await trustedClick('.vw-host [data-action="delete-class"]');
      await waitFor(`Boolean(document.querySelector('[data-part="views-delete-dialog"][open]')) && (document.querySelector('[data-part="delete-blocked-note"]')?.textContent || '').includes('E_VIEW_CLASS_IN_USE')`, 'inspector blocked');
      await assertSingleModal('inspector blocked', false);
      await pickSelect('[data-part="delete-instance-policy"]', 'cascade_remove');
      await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open) && !document.querySelector('[data-action="refresh-delete-plan"]')?.hasAttribute('disabled'); })()`, 'inspector cascade');
      await pickSelect('[data-part="delete-data-policy"]', 'purge_now');
      await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open && !g.guarded && g.requireMatch === 'del-single-b'); })()`, 'inspector purge_now armed');
      await assertSingleModal('inspector purge_now armed', false);
      await setInputValue('[data-part="delete-confirm-gate"] [data-part="match-input"]', 'del-single-b');
      await ev(`document.querySelector('[data-part="delete-confirm-gate"] [data-part="confirm"]')?.click();`);
      await new Promise((r) => setTimeout(r, 150));
      assert.equal(await ev<number>(`return document.querySelectorAll('dialog[open]').length;`), 1, 'synthetic click rejected');
      await trustedClick('[data-part="delete-confirm-gate"] [data-part="confirm"]');
      await waitFor(`!document.querySelector('[data-part="views-delete-dialog"]')`, 'inspector delete completed');
      assert.equal(await ev<number>(`return document.querySelectorAll('dialog[open], imp-dialog[open]').length;`), 0, '0 dialogs after delete');
    } finally {
      await ev(`document.documentElement.dir = 'ltr';`).catch(() => {});
      await setViewport(1440, 900, false).catch(() => {});
    }

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero task-506 page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero task-506 console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero task-506 HTTP >= 400 errors');
  });

  it('22. groups and sorts Views Catalog into collapsible Pinned and Unpinned <imp-section>s', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const shotDir = process.env['IMP_VIEWS_SHOT_DIR']?.trim();
    const saveShot = async (name: string): Promise<void> => {
      if (!shotDir) return;
      mkdirSync(shotDir, { recursive: true });
      await ev(`
        await Promise.race([
          Promise.allSettled(document.getAnimations().map((a) => a.finished)),
          new Promise((r) => setTimeout(r, 400)),
        ]);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const png = await cdp.send('Page.captureScreenshot', { format: 'png' });
      writeFileSync(join(shotDir, name), Buffer.from(String(png['data']), 'base64'));
    };
    const shellChrome = ['#pane-topbar', '#pane-bottombar', '#pane-omnibox', '.imp-wb-omnibox-dock'] as const;
    const densityEval: DensityCdpEval = {
      send: (m, p) => cdp.send(m, p),
      async eval<T>(expression: string): Promise<T> {
        const out = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
        const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
        if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
        return (out['result'] as { value?: T } | undefined)?.value as T;
      },
    };
    const pinSecSel = '[data-part="pinned-section"]';
    const unpinSecSel = '[data-part="unpinned-section"]';
    const pinTrigSel = `${pinSecSel} > [data-part="header"] [data-part="trigger"]`;
    const unpinTrigSel = `${unpinSecSel} > [data-part="header"] [data-part="trigger"]`;
    const secSrv = await startServer(SERVER_BIN!, true);
    const secApi = async (method: string, path: string, body?: unknown): Promise<Record<string, unknown>> => {
      const r = await apiRaw(secSrv.baseUrl, method, path, body);
      assert.ok(r.status >= 200 && r.status < 300, `${method} ${path} -> ${r.status}: ${r.text}`);
      return r.json ?? {};
    };
    const checkSectionCss = async (label: string): Promise<void> => {
      await waitFor(`(() => {
        const s = document.querySelector('${pinSecSel}');
        const p = s?.querySelector(':scope > [data-part="panel"]');
        return Boolean(s && p && getComputedStyle(s).display === 'grid' && getComputedStyle(p).display === 'grid');
      })()`, `${label}: section.css applied`);
      const css = await ev<{
        hasExtraLink: boolean; secDisplay: string; hdrDisplay: string; panelDisplay: string;
        bodyPad: string; fvn: string; listBt: string; hdrBt: string; hdrBb: string;
        secBt: string; secBb: string; rowBt: string; rowBb: string;
      }>(`
        const list = document.querySelector('[data-part="catalog-list"]');
        const s = document.querySelector('${pinSecSel}');
        const h = s.querySelector(':scope > [data-part="header"]');
        const t = h.querySelector('[data-part="trigger"]');
        const p = s.querySelector(':scope > [data-part="panel"]');
        const b = p.querySelector(':scope > [data-part="body"]');
        const r = s.querySelector('.vw-row');
        const lcs = getComputedStyle(list), scs = getComputedStyle(s), hcs = getComputedStyle(h);
        const tcs = getComputedStyle(t), pcs = getComputedStyle(p), bcs = getComputedStyle(b), rcs = getComputedStyle(r);
        const hasExtraLink = Boolean(
          document.querySelector('link[data-imp-ui-extra-bundle], link[href*="components-extra.css"], link[href*="section.css"]'),
        );
        return {
          hasExtraLink, secDisplay: scs.display, hdrDisplay: hcs.display, panelDisplay: pcs.display,
          bodyPad: [bcs.paddingTop, bcs.paddingRight, bcs.paddingBottom, bcs.paddingLeft].join(' '),
          fvn: tcs.fontVariantNumeric,
          listBt: lcs.borderTopWidth, hdrBt: hcs.borderTopWidth, hdrBb: hcs.borderBottomWidth,
          secBt: scs.borderTopWidth, secBb: scs.borderBottomWidth,
          rowBt: rcs.borderTopWidth, rowBb: rcs.borderBottomWidth,
        };
      `);
      assert.equal(css.hasExtraLink, true, `${label}: components-extra.css link present`);
      assert.equal(css.secDisplay, 'grid', `${label}: imp-section display:grid`);
      assert.equal(css.hdrDisplay, 'flex', `${label}: header display:flex`);
      assert.equal(css.panelDisplay, 'grid', `${label}: panel display:grid`);
      assert.equal(css.bodyPad, '0px 0px 0px 0px', `${label}: flush section body padding`);
      assert.match(css.fvn, /tabular-nums/, `${label}: tabular-nums section count`);
      assert.deepEqual(
        [css.listBt, css.secBt, css.secBb, css.hdrBt, css.hdrBb, css.rowBt, css.rowBb],
        ['1px', '0px', '0px', '0px', '1px', '0px', '1px'],
        `${label}: single hairlines with zero doubling`,
      );
    };

    try {
      await secApi('POST', '/api/views/classes', {
        slug: 'sec-user', title: 'Attention Board', paradigm: 'imp.markdown@1',
        supported_surfaces: ['grid', 'page'], spec: { title: 'Attention', content: 'Items' },
      });
      await secApi('POST', '/api/views/classes', {
        slug: 'sec-grid', title: 'Grid Only', paradigm: 'imp.markdown@1',
        supported_surfaces: ['grid'], spec: { title: 'Grid', content: 'Tile' },
      });
      await secApi('POST', '/api/views/classes', {
        slug: 'sec-trash', title: 'Old Note', paradigm: 'imp.markdown@1',
        spec: { title: 'Old', content: 'Gone' },
      });
      const tPlan = await secApi('GET', '/api/views/classes/vc_sec-trash/delete-plan?instance_policy=block_if_active&data_policy=trash_then_purge');
      await secApi('POST', '/api/views/classes/vc_sec-trash/delete', {
        plan_hash: tPlan['plan_hash'], instance_policy: 'block_if_active', data_policy: 'trash_then_purge',
      });

      // 1. Cold boot /?view=views: ARIA, ordering, 1:1 data-pinned, section.css, zero doubled hairlines.
      await setViewport(1440, 900, false);
      await cdp.send('Page.navigate', { url: `${secSrv.baseUrl}/?view=views` });
      await waitFor(`Boolean(window.__impWorkbench && document.querySelector('[data-class-id="vc_sec-user"]') && document.querySelector('[data-class-id="views.views"]'))`, 'cold catalog ready');
      await ev(`await window.__impWorkbench.state.ready;`);
      const init = await ev<{
        outerRole: string | null; childParts: string[]; tags: string[]; groups: Array<string | null>;
        opens: boolean[]; expanded: Array<string | null>; listRoles: Array<string | null>;
        titles: string[]; pinnedPageIds: string[]; navPinned: string[];
        pinnedBad: string[]; unpinnedBad: string[]; hdrH: number; total: number;
      }>(`
        const list = document.querySelector('[data-part="catalog-list"]');
        const kids = [...list.children];
        const ps = document.querySelector('${pinSecSel}'), us = document.querySelector('${unpinSecSel}');
        const pl = document.querySelector('[data-part="pinned-list"]'), ul = document.querySelector('[data-part="unpinned-list"]');
        const pRows = pl ? [...pl.querySelectorAll(':scope > .vw-row')] : [];
        const uRows = ul ? [...ul.querySelectorAll(':scope > .vw-row')] : [];
        const pinnedPageIds = pRows.map((r) => r.querySelector('[data-action="toggle-page-nav"]')?.getAttribute('data-page-id') || '');
        const pinnedBad = pRows.filter((r) => {
          const b = r.querySelector('[data-action="toggle-page-nav"]');
          return !b || b.hidden || b.getAttribute('data-pinned') !== 'true';
        }).map((r) => r.dataset.classId);
        const unpinnedBad = uRows.filter((r) => {
          const b = r.querySelector('[data-action="toggle-page-nav"]');
          return Boolean(b && !b.hidden && b.getAttribute('data-pinned') !== 'false');
        }).map((r) => r.dataset.classId);
        return {
          outerRole: list.getAttribute('role'),
          childParts: kids.map((k) => k.dataset.part || ''),
          tags: kids.map((k) => k.tagName),
          groups: [ps?.getAttribute('group') ?? null, us?.getAttribute('group') ?? null],
          opens: [Boolean(ps?.hasAttribute('open')), Boolean(us?.hasAttribute('open'))],
          expanded: [
            document.querySelector('${pinTrigSel}')?.getAttribute('aria-expanded') ?? null,
            document.querySelector('${unpinTrigSel}')?.getAttribute('aria-expanded') ?? null,
          ],
          listRoles: [pl?.getAttribute('role') ?? null, ul?.getAttribute('role') ?? null],
          titles: [ps?.getAttribute('title') ?? '', us?.getAttribute('title') ?? ''],
          pinnedPageIds,
          navPinned: [...window.__impWorkbench.nav.pinned.peek()],
          pinnedBad, unpinnedBad,
          hdrH: ps?.querySelector(':scope > [data-part="header"]')?.getBoundingClientRect().height ?? 0,
          total: list.querySelectorAll('[data-class-id]').length,
        };
      `);
      assert.equal(init.outerRole, null, 'outer catalog-list drops role=list');
      assert.deepEqual(init.childParts, ['pinned-section', 'unpinned-section']);
      assert.deepEqual(init.tags, ['IMP-SECTION', 'IMP-SECTION']);
      assert.deepEqual(init.groups, [null, null], 'sections are independent (no exclusive group)');
      assert.deepEqual(init.opens, [true, true], 'both sections default open');
      assert.deepEqual(init.expanded, ['true', 'true']);
      assert.deepEqual(init.listRoles, ['list', 'list'], 'inner containers carry role=list');
      assert.deepEqual(init.pinnedPageIds, init.navPinned.filter((id) => init.pinnedPageIds.includes(id)), 'Pinned matches live nav order');
      assert.deepEqual(init.pinnedBad, [], 'Pinned rows 1:1 with data-pinned=true');
      assert.deepEqual(init.unpinnedBad, [], 'Unpinned rows 1:1 with data-pinned=false/hidden');
      assert.equal(init.titles[0], `Pinned (${init.pinnedPageIds.length})`);
      assert.equal(init.titles[1], `Unpinned (${init.total - init.pinnedPageIds.length})`);
      assert.ok(init.hdrH > 0 && init.hdrH <= 40, `desktop header ${init.hdrH}px <= 40px`);
      await checkSectionCss('cold /?view=views');

      // 2. SPA nav / -> /?view=views also loads section.css / components-extra.css.
      await ev(`window.__vwSpaOld = true;`);
      await cdp.send('Page.navigate', { url: `${secSrv.baseUrl}/` });
      await waitFor(`!window.__vwSpaOld && Boolean(window.__impWorkbench)`, 'cold / ready');
      await ev(`window.__impWorkbench.navigateView('views');`);
      await waitFor(`Boolean(document.querySelector('${pinSecSel} .vw-row') && document.querySelector('[data-class-id="vc_sec-user"]'))`, 'SPA views ready');
      await checkSectionCss('SPA / -> /?view=views');

      // 3. 0ms unpin, reorder, provisional promote, keyed RowEntry identity & focus safety.
      const unpinSync = await ev<{
        sameNode: boolean; inUnpinned: boolean; firstUnpinned: string; pinnedAttr: string | null;
        meta: string; pTitle: string; uTitle: string; focusedPin: boolean; dupCount: number;
      }>(`
        const row = document.querySelector('[data-class-id="swarm.brief"]');
        const btn = row.querySelector('[data-action="toggle-page-nav"]');
        btn.focus();
        btn.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
        const ul = document.querySelector('[data-part="unpinned-list"]');
        return {
          sameNode: ul.querySelector('[data-class-id="swarm.brief"]') === row,
          inUnpinned: row.parentElement === ul,
          firstUnpinned: ul.firstElementChild?.dataset.classId || '',
          pinnedAttr: btn.getAttribute('data-pinned'),
          meta: row.querySelector('.vw-row-meta')?.textContent || '',
          pTitle: document.querySelector('${pinSecSel}').getAttribute('title') || '',
          uTitle: document.querySelector('${unpinSecSel}').getAttribute('title') || '',
          focusedPin: document.activeElement === btn,
          dupCount: document.querySelectorAll('[data-part="catalog-list"] [data-class-id="swarm.brief"]').length,
        };
      `);
      assert.equal(unpinSync.sameNode, true, '0ms unpin preserves RowEntry DOM node');
      assert.equal(unpinSync.inUnpinned, true, '0ms unpin moves Brief into Unpinned');
      assert.equal(unpinSync.firstUnpinned, 'swarm.brief', 'unpinned primary Brief leads Unpinned in filterClasses order');
      assert.equal(unpinSync.pinnedAttr, 'false');
      assert.match(unpinSync.meta, /Primary nav/);
      assert.doesNotMatch(unpinSync.meta, /Unpinned/, 'redundant row Unpinned suffix removed');
      assert.equal(unpinSync.pTitle, `Pinned (${init.pinnedPageIds.length - 1})`);
      assert.equal(unpinSync.uTitle, `Unpinned (${init.total - init.pinnedPageIds.length + 1})`);
      assert.equal(unpinSync.focusedPin, true, 'focus stays on moved pin button in open section');
      assert.equal(unpinSync.dupCount, 1);

      const reorderSync = await ev<{ sameNode: boolean; order: string[]; expected: string[]; quotaIdx: number }>(`
        const row = document.querySelector('[data-class-id="models.quota"]');
        window.__impWorkbench.nav.setPinned('quota', true, { index: 1, silent: true });
        const order = [...document.querySelectorAll('[data-part="pinned-list"] > .vw-row')]
          .map((r) => r.querySelector('[data-action="toggle-page-nav"]').getAttribute('data-page-id'));
        const expected = window.__impWorkbench.nav.pinned.peek().filter((id) => order.includes(id));
        return {
          sameNode: document.querySelector('[data-class-id="models.quota"]') === row,
          order, expected, quotaIdx: order.indexOf('quota'),
        };
      `);
      assert.equal(reorderSync.sameNode, true);
      assert.equal(reorderSync.quotaIdx, 1, 'Quota moved to index 1 at 0ms');
      assert.deepEqual(reorderSync.order, reorderSync.expected);

      // Provisional promote of user view moves into Pinned at 0ms, then unpins back cleanly.
      const promoSync = await ev<{ sameNode: boolean; inPinned: boolean; focusedPin: boolean }>(`
        const row = document.querySelector('[data-class-id="vc_sec-user"]');
        const btn = row.querySelector('[data-action="toggle-page-nav"]');
        btn.focus();
        btn.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
        const pl = document.querySelector('[data-part="pinned-list"]');
        return {
          sameNode: pl.querySelector('[data-class-id="vc_sec-user"]') === row,
          inPinned: row.parentElement === pl,
          focusedPin: document.activeElement === btn,
        };
      `);
      assert.deepEqual(promoSync, { sameNode: true, inPinned: true, focusedPin: true }, '0ms provisional promote');
      await waitFor(`window.__impWorkbench.pages.peek().some((p) => p.id === 'v_sec-user' && p.nav === 'primary')`, 'v_sec-user promoted');
      await ev(`const r = window.__impWorkbench.nav.setPinned('v_sec-user', false, { silent: true }); if (r.settled) await r.settled;`);
      await waitFor(`Boolean(document.querySelector('[data-part="unpinned-list"] [data-class-id="vc_sec-user"]'))`, 'v_sec-user back in Unpinned');

      // 4. Symmetric open/close (roundtrip, chevron, title, independence, Tab skip, drag ignore).
      const rtDesk = await auditDisclosureRoundtrip(cdp, {
        label: 'views-pinned@1440',
        triggerSelector: pinTrigSel,
        modality: 'mouse',
        keyboard: true,
      });
      assert.equal(rtDesk.ok, true, formatRoundtripReport(rtDesk));

      await trustedClick(`${pinTrigSel} [data-part="chevron"]`);
      await waitFor(`(() => { const p = document.querySelector('${pinSecSel} > [data-part="panel"]'); return p?.hidden && p?.inert && document.querySelector('${pinTrigSel}')?.getAttribute('aria-expanded') === 'false'; })()`, 'chevron collapsed Pinned');
      assert.equal(await ev<boolean>(`return document.querySelector('${unpinSecSel}').hasAttribute('open');`), true, 'Unpinned stays open');
      const collapsedRowRect = await ev<{ w: number; h: number }>(`
        const r = document.querySelector('[data-class-id="swarm.chat"]').getBoundingClientRect();
        return { w: r.width, h: r.height };
      `);
      assert.deepEqual(collapsedRowRect, { w: 0, h: 0 }, 'collapsed row non-clickable');
      await ev(`document.querySelector('${pinTrigSel}').focus();`);
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
      await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Tab', code: 'Tab', windowsVirtualKeyCode: 9, nativeVirtualKeyCode: 9 });
      assert.equal(
        await ev<boolean>(`return document.activeElement === document.querySelector('${unpinTrigSel}');`),
        true,
        'Tab skips collapsed Pinned rows straight to Unpinned trigger',
      );
      await trustedClick(`${unpinTrigSel} [data-part="title"]`);
      await waitFor(`!document.querySelector('${pinSecSel}').hasAttribute('open') && !document.querySelector('${unpinSecSel}').hasAttribute('open')`, 'both collapsed independently');
      await trustedClick(`${pinTrigSel} [data-part="title"]`);
      await waitFor(`document.querySelector('${pinSecSel}').hasAttribute('open') && !document.querySelector('${pinSecSel} > [data-part="panel"]').hidden`, 'title reopened Pinned');

      // Dragging from a section trigger never starts a row drag.
      const trigPt = await ev<{ x: number; y: number }>(`
        const r = document.querySelector('${pinTrigSel}').getBoundingClientRect();
        return { x: r.left + 40, y: r.top + r.height / 2 };
      `);
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: trigPt.x, y: trigPt.y });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: trigPt.x, y: trigPt.y, button: 'left', buttons: 1, clickCount: 1 });
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: trigPt.x - 40, y: trigPt.y + 80, button: 'left', buttons: 1 });
      assert.equal(
        await ev<number>(`return document.querySelectorAll('.vw-drag-ghost, [data-dragging]').length;`),
        0,
        'section header ignored by row drag',
      );
      await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: trigPt.x - 40, y: trigPt.y + 80, button: 'left', clickCount: 1 });
      if (!(await ev<boolean>(`return document.querySelector('${pinSecSel}').hasAttribute('open');`))) {
        await trustedClick(pinTrigSel);
        await waitFor(`!document.querySelector('${pinSecSel} > [data-part="panel"]').hidden`, 'Pinned open after drag check');
      }

      // Unpinning into collapsed Unpinned moves focus to Unpinned trigger (never trapped in inert panel).
      await waitFor(`document.querySelector('${unpinSecSel} > [data-part="panel"]')?.hidden === true`, 'Unpinned collapsed');
      const focusCollapsed = await ev<{ inUnpinned: boolean; stillClosed: boolean; onTrigger: boolean }>(`
        const row = document.querySelector('[data-class-id="models.quota"]');
        const btn = row.querySelector('[data-action="toggle-page-nav"]');
        btn.focus();
        btn.dispatchEvent(new CustomEvent('imp-action', { bubbles: true }));
        return {
          inUnpinned: row.parentElement === document.querySelector('[data-part="unpinned-list"]'),
          stillClosed: !document.querySelector('${unpinSecSel}').hasAttribute('open'),
          onTrigger: document.activeElement === document.querySelector('${unpinTrigSel}'),
        };
      `);
      assert.deepEqual(focusCollapsed, { inUnpinned: true, stillClosed: true, onTrigger: true }, 'focus lands on collapsed destination trigger');

      // Detail-close focus restore lands on section trigger when collapsed, row when open.
      await ev(`window.__impWorkbench.navigateView('views', { view_id: 'models.quota' });`);
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'models.quota'`, 'quota detail open');
      await ev(`window.__impWorkbench.navigateView('views', { view_id: null });`);
      await waitFor(`!new URLSearchParams(location.search).get('view_id')`, 'quota detail closed');
      assert.equal(
        await ev<boolean>(`return document.activeElement === document.querySelector('${unpinTrigSel}');`),
        true,
        'detail close focuses collapsed section trigger',
      );
      await ev(`window.__impWorkbench.nav.setPinned('quota', true, { silent: true });`);
      await ev(`window.__impWorkbench.navigateView('views', { view_id: 'models.quota' });`);
      await waitFor(`new URLSearchParams(location.search).get('view_id') === 'models.quota'`, 'quota detail open (pinned)');
      await ev(`window.__impWorkbench.navigateView('views', { view_id: null });`);
      await waitFor(`!new URLSearchParams(location.search).get('view_id')`, 'quota detail closed (pinned)');
      assert.equal(
        await ev<boolean>(`return document.activeElement === document.querySelector('[data-class-id="models.quota"] [data-action="select-class"]');`),
        true,
        'detail close focuses row in open section',
      );

      // 5. Persistence across SSE, tab switch, reload, and temporary filter expansion + 0-row/empty states.
      await secApi('POST', '/api/views/classes', {
        slug: 'sec-sse', title: 'SSE Watch', paradigm: 'imp.markdown@1',
        supported_surfaces: ['grid'], spec: { title: 'SSE', content: 'Live' },
      });
      await waitFor(`Boolean(document.querySelector('[data-part="unpinned-list"] [data-class-id="vc_sec-sse"]'))`, 'SSE row arrived');
      assert.equal(await ev<boolean>(`return document.querySelector('${unpinSecSel}').hasAttribute('open');`), false, 'SSE keeps Unpinned collapsed');

      await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
      await waitFor(`!document.querySelector('[data-part="dashboard-pane"]')?.hidden`, 'dashboard shown');
      await clickTab('[data-part="catalog-tabs"]', 'Catalog');
      await waitFor(`!document.querySelector('[data-part="catalog-pane"]')?.hidden`, 'catalog shown');
      assert.equal(await ev<boolean>(`return document.querySelector('${unpinSecSel}').hasAttribute('open');`), false, 'tab switch keeps Unpinned collapsed');

      await ev(`window.__vwRelOld = true;`);
      await cdp.send('Page.reload');
      await waitFor(`!window.__vwRelOld && Boolean(window.__impWorkbench && document.querySelector('[data-class-id="vc_sec-sse"]'))`, 'reloaded catalog');
      await ev(`await window.__impWorkbench.state.ready;`);
      await waitFor(`document.querySelector('${pinSecSel}')?.hasAttribute('open') && !document.querySelector('${unpinSecSel}')?.hasAttribute('open')`, 'reload restored collapse state');

      // Active filter expands matching collapsed section & hides empty sibling without clobbering saved state.
      await setInputValue('[data-part="catalog-search"]', 'origin:user');
      await waitFor(`(() => {
        const ps = document.querySelector('${pinSecSel}'), us = document.querySelector('${unpinSecSel}');
        const r = document.querySelector('[data-class-id="vc_sec-sse"]');
        return Boolean(ps?.hidden && !us?.hidden && us?.hasAttribute('open') && r && r.getBoundingClientRect().height > 0);
      })()`, 'origin:user hides Pinned and expands Unpinned');
      await setInputValue('[data-part="catalog-search"]', 'status:trashed');
      await waitFor(`document.querySelector('${pinSecSel}')?.hidden && !document.querySelector('${unpinSecSel}')?.hidden && Boolean(document.querySelector('[data-class-id="vc_sec-trash"]'))`, 'status:trashed shows only Unpinned');
      await setInputValue('[data-part="catalog-search"]', 'zzz-no-such-view');
      await waitFor(`document.querySelector('[data-part="catalog-list"]')?.hidden && document.querySelectorAll('[data-part="catalog-list"] [data-class-id]').length === 0 && Boolean(document.querySelector('[data-action="clear-filters"]'))`, 'filtered empty clears all row nodes');
      await trustedClick('[data-action="clear-filters"]');
      await waitFor(`!document.querySelector('${pinSecSel}')?.hidden && document.querySelector('${pinSecSel}')?.hasAttribute('open') && !document.querySelector('${unpinSecSel}')?.hasAttribute('open')`, 'clearing filter restores saved collapse state');

      // Manual toggle while filtered does not overwrite saved state; all-pinned filter hides Unpinned.
      await setInputValue('[data-part="catalog-search"]', 'swarm.chat');
      await waitFor(`!document.querySelector('${pinSecSel}')?.hidden && document.querySelector('${unpinSecSel}')?.hidden`, 'chat filter hides empty Unpinned');
      await trustedClick(pinTrigSel);
      await waitFor(`!document.querySelector('${pinSecSel}')?.hasAttribute('open')`, 'manual collapse while filtered');
      await setInputValue('[data-part="catalog-search"]', '');
      await waitFor(`document.querySelector('${pinSecSel}')?.hasAttribute('open') && !document.querySelector('${unpinSecSel}')?.hasAttribute('open')`, 'manual toggle while filtered did not clobber saved state');

      // Reopen Unpinned and verify malformed persisted state resets both open.
      await ev(`
        window.__impWorkbench.state.local('persisted', 'widget:views.catalog:views:catalog:sections', {}).value = { pinned: 'false', unpinned: 0 };
      `);
      await waitFor(`document.querySelector('${pinSecSel}')?.hasAttribute('open') && document.querySelector('${unpinSecSel}')?.hasAttribute('open') && !document.querySelector('${unpinSecSel} > [data-part="panel"]')?.hidden`, 'malformed persisted state defaults open');

      // Standalone (!host.nav): 0 promoted hides Pinned; promoted page_nav='primary' vs 'none' matches data-pinned 1:1.
      const catUrl = requests.filter((r) => r.url.startsWith(secSrv.baseUrl) && r.pathname.endsWith('/views_catalog.js')).at(-1)?.url ?? '';
      assert.ok(catUrl, 'captured views_catalog.js URL');
      const soloRes = await ev<{ noPromo: { pHid: boolean; uHid: boolean; uIds: string[] }; withPromo: { pIds: string[]; uIds: string[]; pAttr: string | null; uAttr: string | null } }>(`
        const mod = await import(${JSON.stringify(catUrl)});
        const mkCls = (slug, title) => ({
          node_version: 1, owner: 'human:owner',
          class: {
            id: 'vc_' + slug, slug, title, description: '', origin: 'user', ring: 'ring3a', trust: 'first-party',
            paradigm: 'imp.markdown@1', lifecycle: 'active', tainted: false, class_version: 1, lkg_version: 1,
            supported_surfaces: ['grid', 'page'], params_schema: {}, capabilities: { capabilities: ['ui.read'] },
            data_ownership: { shared_reads: [] }, spec: { content: 'x' },
          },
        });
        const mkInst = (slug, nav) => ({
          node_version: 1, owner: 'human:owner',
          instance: {
            id: 'vi_' + slug, class_id: 'vc_' + slug, surface: 'page', lifecycle: 'active',
            upgrade_policy: 'follow_latest', param_values: {}, filter_state: {},
            placement: { workbench_id: 'default', order: 0, pinned: false, page_slug: 'v_' + slug, page_nav: nav },
          },
        });
        const runSolo = async (id, instances) => {
          const host = document.createElement('div');
          document.body.appendChild(host);
          const ac = new AbortController();
          const classes = [mkCls('a', 'Alpha'), mkCls('b', 'Beta')];
          try {
            mod.mountViewsCatalog(host, {
              paneId: id, state: window.__impWorkbench.state,
              params: { value: { view: 'views' }, peek: () => ({ view: 'views' }), subscribe: () => () => {} },
              signal: ac.signal, dispatch: async () => ({ ok: true }),
            }, {
              client: { baseUrl: location.origin, resolveUrl: (u) => u, fetch: async () => new Response('{}'), json: async () => ({ classes, instances }) },
              offlineCache: null, getStoreId: () => id,
            });
            const end = Date.now() + 4000;
            while (Date.now() < end && !host.querySelector('[data-class-id="vc_a"]')) await new Promise((r) => setTimeout(r, 20));
            return {
              pHid: host.querySelector('${pinSecSel}').hidden,
              uHid: host.querySelector('${unpinSecSel}').hidden,
              pIds: [...host.querySelectorAll('[data-part="pinned-list"] > .vw-row')].map((r) => r.dataset.classId),
              uIds: [...host.querySelectorAll('[data-part="unpinned-list"] > .vw-row')].map((r) => r.dataset.classId),
              pAttr: host.querySelector('[data-class-id="vc_b"] [data-action="toggle-page-nav"]')?.getAttribute('data-pinned') ?? null,
              uAttr: host.querySelector('[data-class-id="vc_a"] [data-action="toggle-page-nav"]')?.getAttribute('data-pinned') ?? null,
            };
          } finally { ac.abort(); host.remove(); }
        };
        const r0 = await runSolo('solo-sec-0', []);
        const r1 = await runSolo('solo-sec-1', [mkInst('a', 'none'), mkInst('b', 'primary')]);
        return {
          noPromo: { pHid: r0.pHid, uHid: r0.uHid, uIds: r0.uIds },
          withPromo: { pIds: r1.pIds, uIds: r1.uIds, pAttr: r1.pAttr, uAttr: r1.uAttr },
        };
      `);
      assert.deepEqual(soloRes.noPromo, { pHid: true, uHid: false, uIds: ['vc_a', 'vc_b'] });
      assert.deepEqual(soloRes.withPromo, { pIds: ['vc_b'], uIds: ['vc_a'], pAttr: 'true', uAttr: 'false' });

      // 6. Responsive density, focus-visible, LTR/RTL, light/dark, forced-colors, touch roundtrip & screenshots.
      await ev(`
        window.__impWorkbench.nav.reset({ silent: true });
        window.__impWorkbench.nav.setPinned('views', false, { silent: true });
        for (const t of document.querySelectorAll('imp-toast')) { if (typeof t.dismiss === 'function') t.dismiss(); t.remove(); }
      `);
      for (const [w, h, mobile] of [[1440, 900, false], [443, 862, true], [375, 812, true]] as const) {
        await setViewport(w, h, mobile);
        await ev(`
          const r = document.documentElement;
          r.dataset.theme = 'terminal-one-dark'; r.dataset.scheme = 'dark'; r.style.colorScheme = 'dark'; r.dir = 'ltr';
          document.querySelector('.vw-catalog .vw-scroll').scrollTop = 0;
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        `);
        const rep = await auditLayoutDensity(densityEval, {
          name: `views-sections@${w}x${h}-dark-ltr`,
          mobile,
          scopeSelector: '[data-widget="views.catalog"]',
          scrollerSelector: '.vw-catalog .vw-scroll',
          chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'],
          hitOverlapSelectors: ['.vw-catalog .vw-header', '.vw-filter-bar', '.vw-catalog .vw-list'],
          clsMode: 'none',
          rowGroups: [{
            label: 'catalog-row',
            selector: '.vw-catalog .vw-row',
            maxHeightPx: mobile ? DENSITY_BUDGETS.mobileRowMaxPx : DENSITY_BUDGETS.desktopRowMaxPx,
            checkHitOverlap: true,
          }],
        });
        assert.equal(rep.ok, true, `density ${w}x${h}: ${rep.violations.map((v) => v.message).join(' | ')}`);
        const dims = await ev<{ hdrH: number; tw: number; th: number }>(`
          const hr = document.querySelector('${pinSecSel} > [data-part="header"]').getBoundingClientRect();
          const tr = document.querySelector('${pinTrigSel}').getBoundingClientRect();
          return { hdrH: hr.height, tw: tr.width, th: tr.height };
        `);
        if (mobile) assert.ok(dims.tw >= 44 && dims.th >= 44, `coarse trigger ${dims.tw}x${dims.th} at ${w}x${h}`);
        else assert.ok(dims.hdrH <= 40, `desktop header ${dims.hdrH}px at ${w}x${h}`);
        await saveShot(`sections_${w}x${h}.png`);

        if (w === 1440 || w === 443) {
          const fs = await auditFocusVisible(densityEval, [
            pinTrigSel,
            unpinTrigSel,
            '[data-class-id="swarm.chat"] [data-action="open-view"]',
            '[data-class-id="vc_sec-user"] [data-action="delete-class"]',
          ]);
          assert.deepEqual(fs.filter((s) => !s.ok), [], `unclipped focus rings at ${w}x${h}`);
        }
        if (w === 443) {
          const rtMob = await auditDisclosureRoundtrip(cdp, {
            label: 'views-pinned@443-touch',
            triggerSelector: pinTrigSel,
            modality: 'touch',
            keyboard: true,
          });
          assert.equal(rtMob.ok, true, formatRoundtripReport(rtMob));
          await trustedClick(pinTrigSel);
          await waitFor(`document.querySelector('${pinSecSel} > [data-part="panel"]')?.hidden === true`, 'Pinned collapsed for shot');
          await ev(`document.querySelector('.vw-catalog .vw-scroll').scrollTop = 0;`);
          await saveShot('sections_443x862_collapsed.png');
          await trustedClick(pinTrigSel);
          await waitFor(`!document.querySelector('${pinSecSel} > [data-part="panel"]')?.hidden`, 'Pinned reopened');
        }

        // Light + RTL check.
        await ev(`
          const r = document.documentElement;
          r.dataset.scheme = 'light'; r.style.colorScheme = 'light'; r.dir = 'rtl';
          document.querySelector('.vw-catalog .vw-scroll').scrollTop = 0;
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
        `);
        const rtlRep = await auditLayoutDensity(densityEval, {
          name: `views-sections@${w}x${h}-light-rtl`,
          mobile,
          scopeSelector: '[data-widget="views.catalog"]',
          scrollerSelector: '.vw-catalog .vw-scroll',
          chromeSelectors: [...shellChrome, '.vw-catalog .vw-header'],
          clsMode: 'none',
        });
        assert.equal(rtlRep.ok, true, `light/RTL ${w}x${h}: ${rtlRep.violations.map((v) => v.message).join(' | ')}`);
        if (w === 443) {
          await saveShot('sections_443x862_light_rtl.png');
          await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
          try {
            await ev(`document.documentElement.dir = 'ltr'; await new Promise((r) => requestAnimationFrame(r));`);
            const fcColor = await ev<{ trig: string; btn: string }>(`
              const probe = document.createElement('span');
              probe.style.color = 'ButtonText';
              document.body.appendChild(probe);
              const btn = getComputedStyle(probe).color;
              probe.remove();
              return { trig: getComputedStyle(document.querySelector('${pinTrigSel}')).color, btn };
            `);
            assert.equal(fcColor.trig, fcColor.btn, 'forced-colors trigger preserves ButtonText');
            const fcFs = await auditFocusVisible(densityEval, [pinTrigSel, '[data-class-id="swarm.chat"] [data-action="open-view"]']);
            assert.deepEqual(fcFs.filter((s) => !s.ok), [], 'forced-colors focus rings unclipped');
            const fc = await auditForcedColorsPaddingBox(densityEval, '[data-widget="views.catalog"]', 'imp-button');
            assert.deepEqual(fc.filter((s) => !s.ok), [], 'forced-colors padding-box clean');
          } finally {
            await cdp.send('Emulation.setEmulatedMedia', { features: [] });
          }
        }
      }
    } finally {
      await ev(`
        const r = document.documentElement;
        r.dir = 'ltr'; r.dataset.theme = 'default'; delete r.dataset.scheme; r.style.colorScheme = '';
      `).catch(() => {});
      await setViewport(1440, 900, false).catch(() => {});
      await secSrv.stop();
    }

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero catalog-sections page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero catalog-sections console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero catalog-sections HTTP >= 400 errors');
  });

  it('23. task-512: pins Views Catalog Pinned -> Unpinned, Host Parameters/details & declarative <imp-section>s across 1440/443/375, LTR/RTL, light/dark & iOS', async () => {
    const pBefore = pageErrors.length;
    const cBefore = consoleErrors.length;
    const hBefore = httpErrors.length;
    const stSrv = await startServer(SERVER_BIN!, true);
    try {
      // Seed enough user classes so Pinned + Unpinned overflow both desktop and mobile viewports.
      for (let i = 1; i <= 28; i++) {
        const res = await apiRaw(stSrv.baseUrl, 'POST', '/api/views/classes', {
          slug: `sticky-v-${i}`,
          title: `Sticky Test View ${i}`,
          spec: {
            v: 1,
            title: `Sticky Test View ${i}`,
            capabilities: ['ui.read', 'state.read:task'],
            sources: { tasks: { capability: 'state.read:task', read: { Nodes: { tags: ['task'], limit: 5 } } } },
            atoms: [
              { kind: 'section', title: 'Auto Sticky Section', open: true, atoms: Array.from({ length: i === 1 ? 20 : 12 }, (_, k) => ({ kind: 'text', variant: 'body', template: `Line ${k + 1} inside auto sticky section` })) },
              { kind: 'section', title: 'Second Sticky Section', open: true, atoms: Array.from({ length: i === 1 ? 20 : 12 }, (_, k) => ({ kind: 'text', variant: 'body', template: `Second line ${k + 1}` })) },
            ],
          },
        });
        assert.ok(res.status >= 200 && res.status < 300, `seed class ${i}: ${res.text}`);
      }
      for (const vp of [
        { w: 1440, h: 900, mobile: false, dir: 'ltr', scheme: 'dark', ios: false },
        { w: 443, h: 862, mobile: true, dir: 'ltr', scheme: 'light', ios: true },
        { w: 375, h: 812, mobile: true, dir: 'rtl', scheme: 'dark', ios: false },
      ] as const) {
        await setViewport(vp.w, vp.h, vp.mobile);
        await cdp.send('Page.navigate', { url: `${stSrv.baseUrl}/?view=views` });
        await waitFor(`document.querySelectorAll('[data-part="unpinned-list"] .vw-row').length >= 14`, `catalog seeded ${vp.w}`);
        const cat = await ev<{
          pinStuck: string; pinBg: string; pinBorder: string;
          unpinStuck: string; pinAfterPush: string;
          trailBeforeContent: string; trailBeforePos: string; trailAfterPos: string; trailAfterH: number;
          anchoredScroll: number; beforeCollapseScroll: number;
          docOv: number; scrOv: number;
        }>(`
          const r = document.documentElement;
          r.dir = ${JSON.stringify(vp.dir)};
          r.dataset.scheme = ${JSON.stringify(vp.scheme)};
          r.style.colorScheme = ${JSON.stringify(vp.scheme)};
          if (${vp.ios}) { r.dataset.impHost = 'ios'; r.style.setProperty('--imp-reserve-top', '24px'); }
          else { delete r.dataset.impHost; r.style.removeProperty('--imp-reserve-top'); }
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));

          const scr = document.querySelector('.vw-catalog .vw-scroll');
          const pSec = document.querySelector('[data-part="pinned-section"]');
          const uSec = document.querySelector('[data-part="unpinned-section"]');
          const pHdr = pSec.querySelector(':scope > [data-part="header"]');
          const uHdr = uSec.querySelector(':scope > [data-part="header"]');

          scr.scrollTop = Math.max(80, pSec.offsetTop + 90);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const pinStuck = pHdr.dataset.impStickyStuck || '';
          const pCs = getComputedStyle(pHdr);
          const pinBg = pCs.backgroundColor;
          const pinBorder = pCs.borderBottomWidth;
          let trailBeforeContent = '';
          let trailBeforePos = '';
          let trailAfterPos = '';
          let trailAfterH = 0;
          if (${vp.ios}) {
            const vwRoot = scr.closest('.vw-root');
            const prevSibs = [...vwRoot.children].filter((c) => c !== scr && !c.hidden);
            for (const c of prevSibs) c.hidden = true;
            pHdr.dataset.impStickyTrail = 'Catalog';
            const tCs = getComputedStyle(pHdr, '::before');
            const aCs = getComputedStyle(pHdr, '::after');
            trailBeforeContent = tCs.content;
            trailBeforePos = tCs.position;
            trailAfterPos = aCs.position;
            trailAfterH = Number.parseFloat(aCs.height) || 0;
            delete pHdr.dataset.impStickyTrail;
            for (const c of prevSibs) c.hidden = false;
          }

          scr.scrollTop = Math.max(0, uSec.offsetTop + 140);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const unpinStuck = uHdr.dataset.impStickyStuck || '';
          const pinAfterPush = pHdr.dataset.impStickyStuck || '';

          const beforeCollapseScroll = scr.scrollTop;
          uSec.toggle(false);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));
          const anchoredScroll = scr.scrollTop;
          uSec.toggle(true);
          await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(res)));

          return {
            pinStuck, pinBg, pinBorder, unpinStuck, pinAfterPush,
            trailBeforeContent, trailBeforePos, trailAfterPos, trailAfterH,
            anchoredScroll, beforeCollapseScroll,
            docOv: document.documentElement.scrollWidth - document.documentElement.clientWidth,
            scrOv: scr.scrollWidth - scr.clientWidth,
          };
        `);
        assert.equal(cat.pinStuck, 'true', `${vp.w}x${vp.h}: Pinned section pins`);
        assert.notEqual(cat.pinBg, 'rgba(0, 0, 0, 0)', `${vp.w}x${vp.h}: opaque sticky bg`);
        assert.notEqual(cat.pinBorder, '0px', `${vp.w}x${vp.h}: stuck divider present`);
        if (vp.ios) {
          assert.ok(cat.trailBeforeContent.includes('\u203a'), `Views folded ::before breadcrumb preserved (got ${cat.trailBeforeContent})`);
          assert.equal(cat.trailBeforePos, 'static', 'Views folded ::before position stays static');
          assert.notEqual(cat.trailAfterPos, 'absolute', 'Views has no iOS-only ::after reserve mask');
          assert.equal(cat.trailAfterH, 0, `Views has no iOS-only ::after reserve mask height (got ${cat.trailAfterH})`);
        }
        assert.equal(cat.unpinStuck, 'true', `${vp.w}x${vp.h}: Unpinned pins after push-off`);
        assert.equal(cat.pinAfterPush, 'false', `${vp.w}x${vp.h}: Pinned unsticks after push-off`);
        assert.ok(cat.anchoredScroll < cat.beforeCollapseScroll, `${vp.w}x${vp.h}: collapse-while-stuck anchors scroll`);
        assert.equal(cat.docOv, 0, `${vp.w}x${vp.h}: 0px doc overflow`);
        assert.equal(cat.scrOv, 0, `${vp.w}x${vp.h}: 0px scroller overflow`);
      }

      // Open declarative view in views.host and verify mounted <imp-section>s auto-opt-in to sticky and pin on scroll.
      await setViewport(443, 862, true);
      await cdp.send('Page.navigate', { url: `${stSrv.baseUrl}/?view=views&view_id=vc_sticky-v-1` });
      await waitFor(`(() => {
        const scr = document.querySelector('.vw-host .vw-scroll');
        const secs = document.querySelectorAll('.vw-doc-mount imp-section[sticky][open] > [data-part="header"]');
        return Boolean(scr && secs.length >= 2 && getComputedStyle(secs[0]).position === 'sticky' && scr.scrollHeight > scr.clientHeight + 200);
      })()`, 'declarative host <imp-section sticky> auto-enabled and scrollable');
      const hostSticky = await ev<{
        count: number; connected: boolean; replaced: boolean; stuck: string; bg: string; pos: string;
        st: number; sh: number; ch: number; srTop: number; hrTop: number; scTop: number;
      }>(`
        const scr = document.querySelector('.vw-host .vw-scroll');
        const sec0 = document.querySelector('.vw-doc-mount imp-section[sticky]');
        const relTop = sec0.getBoundingClientRect().top - scr.getBoundingClientRect().top + scr.scrollTop;
        scr.scrollTop = Math.max(160, Math.round(relTop + 80));
        await new Promise((res) => requestAnimationFrame(() => requestAnimationFrame(() => requestAnimationFrame(res))));
        // Re-query live nodes in case the initial tasks query resolves and mountDocument redraws via replaceChildren.
        const secs = [...document.querySelectorAll('.vw-doc-mount imp-section[sticky]')];
        const hdr = secs[0]?.querySelector(':scope > [data-part="header"]');
        const cs = hdr ? getComputedStyle(hdr) : null;
        return {
          count: secs.length, connected: Boolean(hdr?.isConnected), replaced: secs[0] !== sec0,
          stuck: hdr?.dataset.impStickyStuck || '', bg: cs?.backgroundColor ?? '', pos: cs?.position ?? '',
          st: Math.round(scr.scrollTop), sh: scr.scrollHeight, ch: scr.clientHeight,
          srTop: secs[0] ? Math.round(secs[0].getBoundingClientRect().top) : -1,
          hrTop: hdr ? Math.round(hdr.getBoundingClientRect().top) : -1,
          scTop: Math.round(scr.getBoundingClientRect().top),
        };
      `);
      assert.ok(hostSticky.count >= 2, `expected >= 2 sticky sections (${JSON.stringify(hostSticky)})`);
      assert.equal(hostSticky.connected, true, `declarative <imp-section> header is connected (${JSON.stringify(hostSticky)})`);
      assert.equal(hostSticky.pos, 'sticky', `declarative <imp-section> header is sticky (${JSON.stringify(hostSticky)})`);
      assert.equal(hostSticky.stuck, 'true', `declarative <imp-section> pins in views.host (${JSON.stringify(hostSticky)})`);
      assert.ok(hostSticky.bg.length > 0 && hostSticky.bg !== 'rgba(0, 0, 0, 0)', `declarative sticky header has opaque bg (${JSON.stringify(hostSticky)})`);
    } finally {
      await ev(`const r = document.documentElement; r.dir = 'ltr'; delete r.dataset.impHost; r.style.removeProperty('--imp-reserve-top');`).catch(() => {});
      await setViewport(1440, 900, false).catch(() => {});
      await stSrv.stop();
    }
    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero views-sticky page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero views-sticky console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero views-sticky HTTP >= 400 errors');
  });
});
