// Real-server headless Chrome CDP suite for Views M2a (`plugins/views/ui` + `/api/views/*`).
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
//   incl. confined `path`), and `imp.frame@1` (`<imp-frame>`), plus `MAX_VIEW_SOURCES = 1` (OD-6(A)).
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
// - Clean full omission when `plugins/views` is disabled (`404 E_PLUGIN_DISABLED`, fallback route).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../ui/tests/craft_tier_a.ts';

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

async function startServer(bin: string, viewsEnabled: boolean): Promise<StartedServer> {
  const tmp = mkdtempSync(join(resolveTmpParent(), viewsEnabled ? 'imp-vw-on-' : 'imp-vw-off-'));
  const uiDir = join(tmp, 'xdg', 'impromptu', 'ui');
  for (const d of ['home', 'xdg', 'state', 'data']) mkdirSync(join(tmp, d), { recursive: true });
  mkdirSync(join(uiDir, 'notes'), { recursive: true });
  mkdirSync(join(uiDir, 'frames'), { recursive: true });
  writeFileSync(join(uiDir, 'notes', 'brief.md'), '## Ops Brief\n\nConfined markdown loaded cleanly.\n');
  writeFileSync(join(uiDir, 'frames', 'hello.js'), "const p = document.createElement('p'); p.id = 'vw-frame-ok'; p.textContent = 'Frame OK'; document.body.appendChild(p);\n");
  writeFileSync(join(tmp, 'outside.md'), 'SECRET OUTSIDE');
  symlinkSync(join(tmp, 'outside.md'), join(uiDir, 'notes', 'escape.md'));

  const cfg = join(tmp, 'xdg', 'config.toml');
  writeFileSync(cfg, [
    '[ui]',
    'developer_mode = true',
    'user_name = "tester"',
    '',
    '[plugins.views]',
    `enabled = ${viewsEnabled ? 'true' : 'false'}`,
    ...(viewsEnabled ? [`ui_dir = ${JSON.stringify(uiDir)}`] : []),
    '',
  ].join('\n'), { mode: 0o600 });

  const env: NodeJS.ProcessEnv = { ...process.env };
  for (const k of Object.keys(env)) {
    if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
  }
  Object.assign(env, {
    HOME: join(tmp, 'home'),
    XDG_CONFIG_HOME: join(tmp, 'xdg'),
    XDG_STATE_HOME: join(tmp, 'state'),
    IMP_REPO_ROOT: REPO_ROOT,
    IMP_UI_ASSETS_ROOT: REPO_ROOT,
    IMP_STORE_NO_DAEMON: '1',
    IMP_NO_DISCOVER_SYNC: '1',
  });

  const port = await allocPort();
  const baseUrl = `http://127.0.0.1:${port}`;
  let logBuf = '';
  const proc = spawn(
    bin,
    ['ui', '--config', cfg, '--store', join(tmp, 'data', 'store.db'), '--bind', '127.0.0.1', '--port', String(port), '--no-auth'],
    { cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'] },
  );
  proc.stdout?.on('data', (c: Buffer) => { logBuf += c.toString('utf8'); });
  proc.stderr?.on('data', (c: Buffer) => { logBuf += c.toString('utf8'); });

  let ready = false;
  for (let i = 0; i < 200 && !ready; i++) {
    if (proc.exitCode !== null) throw new Error(`server exited ${proc.exitCode}: ${logBuf}`);
    try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
    if (!ready) await new Promise((r) => setTimeout(r, 100));
  }
  assert.equal(ready, true, `server did not become ready: ${logBuf}`);
  return {
    proc,
    baseUrl,
    tmp,
    uiDir,
    log: () => logBuf,
    async stop() {
      proc.stdout?.destroy();
      proc.stderr?.destroy();
      if (proc.exitCode === null) {
        proc.kill('SIGTERM');
        await new Promise<void>((r) => {
          const t = setTimeout(() => { proc.kill('SIGKILL'); r(); }, 4000);
          proc.once('exit', () => { clearTimeout(t); r(); });
        });
        if (proc.exitCode === null) {
          await Promise.race([new Promise((r) => proc.once('exit', r)), new Promise((r) => setTimeout(r, 1000))]);
        }
      }
      rmSync(tmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
    },
  };
}

describe('Views M2a real-server CDP suite (plugins/views/ui)', { skip: SKIP }, () => {
  let srv!: StartedServer;
  let chr: ChildProcess | null = null;
  let chrTmp = '';
  let cdp!: Cdp;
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
    const ok = await ev<boolean>(`
      const end = Date.now() + ${timeoutMs};
      while (Date.now() < end) {
        try { if (${expr}) return true; } catch {}
        await new Promise((r) => setTimeout(r, 40));
      }
      return false;
    `);
    if (!ok) {
      const diag = await ev<string>(`return document.body.innerText.slice(0, 2000);`).catch(() => '');
      assert.fail(`timed out waiting for: ${label}\nhttpErrors=${JSON.stringify(httpErrors)}\npageErrors=${JSON.stringify(pageErrors)}\nbody=${diag}`);
    }
  };

  const trustedClick = async (selector: string): Promise<void> => {
    const pt = await ev<{ x: number; y: number; hit: string; covered: boolean } | null>(`
      let el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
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
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-vw-chr-'));
    chr = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'],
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
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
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
      if (chrTmp) rmSync(chrTmp, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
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
    assert.equal(pg['nav'], 'primary');
    assert.equal(pg['navOrder'], 45);
    assert.equal(pg['icon'], 'eye');
    assert.equal(pg['ariaLabel'], 'Views');
    assert.equal(pg['defaultPriority'], 910);
    assert.equal(pg['slash'], 'views');
    assert.equal(pg['layout'], 'split');
    assert.equal(pg['widget'], 'views.catalog');
    assert.equal(pg['detailWidget'], 'views.host');
    assert.equal(pg['detailParam'], 'view_id');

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

  it('2. creates imp.view@1 (enforcing MAX_VIEW_SOURCES=1), mounts all 4 paradigms, and preserves DOM on SSE', async () => {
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

    // Declarative primary nav slot for views (nav = "primary", nav_order = 45).
    await waitFor(`Boolean(document.querySelector('[data-widget="workbench.nav"] button[data-slot-id="views"]'))`, 'views primary nav tab');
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
    assert.deepEqual(navSlot.slots, ['back', 'chat', 'tasks', 'flywheel', 'agents', 'views', 'quota', 'settings']);

    // Open New view dialog, verify 2 sources fail MAX_VIEW_SOURCES = 1, then save valid 1-source imp.view@1.
    await trustedClick('[data-action="new-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'editor dialog');
    await setInputValue('[data-part="class-slug"]', 'task-pulse');
    await setInputValue('[data-part="class-title"]', 'Task Pulse');
    const twoSrc = {
      v: 1, id: 'task-pulse', title: 'Task Pulse', layout: 'stack',
      sources: {
        a: { read: { Nodes: { tags: ['task'], limit: 50 } } },
        b: { read: { Nodes: { tags: ['message'], limit: 50 } } },
      },
      capabilities: ['store.read:nodes'],
      atoms: [{ id: 'k', kind: 'metric_chip', source: 'a', label: 'Tasks', agg: 'count', unit: 'tasks', explain: 'Count', empty_label: '0' }],
    };
    await setInputValue('[data-part="class-spec"]', JSON.stringify(twoSrc));
    await trustedClick('[data-action="save-class"]');
    await waitFor(`(document.querySelector('[data-part="dialog-error"]')?.textContent || '').includes('E_MAX_VIEW_SOURCES')`, 'E_MAX_VIEW_SOURCES error');

    const oneSrc = {
      ...twoSrc,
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
    // Add two instances: task-pulse (A) and doc-card (B), plus a sibling doc-card (C) for isolation.
    await trustedClick('[data-class-id="vc_task-pulse"] [data-action="add-instance"]');
    await waitFor(`(document.querySelector('[data-class-id="vc_task-pulse"]')?.textContent || '').includes('1 placed')`, 'task-pulse placed');
    await trustedClick('[data-class-id="vc_doc-card"] [data-action="add-instance"]');
    await waitFor(`(document.querySelector('[data-class-id="vc_doc-card"]')?.textContent || '').includes('1 placed')`, 'doc-card 1 placed');
    await trustedClick('[data-class-id="vc_doc-card"] [data-action="add-instance"]');
    await waitFor(`(document.querySelector('[data-class-id="vc_doc-card"]')?.textContent || '').includes('2 placed')`, 'doc-card 2 placed');

    const instList = (await apiJson('GET', '/api/views/instances'))['instances'] as Array<{ instance: { id: string; class_id: string } }>;
    const pulseId = instList.find((r) => r.instance.class_id === 'vc_task-pulse')!.instance.id;
    const docIds = instList.filter((r) => r.instance.class_id === 'vc_doc-card').map((r) => r.instance.id);
    const [docA, docB] = docIds as [string, string];

    // Switch to Dashboard tab at 1440x900 (wide).
    await clickTab('[data-part="catalog-tabs"]', 'Dashboard');
    await waitFor(`document.querySelector('[data-part="views-dashboard"]')?.dataset.tier === 'wide'`, 'wide tier');
    await waitFor(`document.querySelectorAll('.vw-tile').length === 3`, '3 dashboard tiles');
    assert.ok(await ev<boolean>(`return (document.querySelector('.vw-tile[data-instance-id="${pulseId}"] [data-part="tile-sources"]')?.textContent || '') === '1/1 src';`));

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
    await waitFor(`(document.querySelector('.vw-tile[data-instance-id="${docA}"] .vw-tile-title')?.textContent || '') === 'Doc A Custom'`, 'docA renamed');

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
    await trustedClick('[data-action="edit-class"]');
    await waitFor(`Boolean(document.querySelector('[data-part="views-editor-dialog"][open]'))`, 'edit dialog');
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
    await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="${docB}"]'))`, 'docB restored');

    // 3-phase delete #1: vc_doc-card (1 live instance) -> block_if_active -> detach_snapshot + trash_then_purge.
    await clickTab('[data-part="catalog-tabs"]', 'Catalog');
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_doc-card"] [data-action="delete-class"]'))`, 'doc-card delete btn');
    await trustedClick('[data-class-id="vc_doc-card"] [data-action="delete-class"]');
    await waitFor(`(document.querySelector('[data-part="delete-blocked-note"]')?.textContent || '').includes('E_VIEW_CLASS_IN_USE')`, 'block_if_active notice');
    const impactText = await ev<string>(`return document.querySelector('[data-part="delete-impact"]')?.textContent || '';`);
    assert.match(impactText, /Shared reads \(untouched\)/);
    assert.match(impactText, /nodes \(task\)/);
    assert.equal(await ev<boolean>(`return document.querySelector('[data-part="delete-confirm-gate"]')?.hidden === true;`), true);

    await pickSelect('[data-part="delete-instance-policy"]', 'detach_snapshot');
    await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open) && !document.querySelector('[data-action="refresh-delete-plan"]')?.hasAttribute('disabled'); })()`, 'detach_snapshot plan settled');
    await pickSelect('[data-part="delete-data-policy"]', 'trash_then_purge');
    await waitFor(`(() => { const g = document.querySelector('[data-part="delete-confirm-gate"]'); return Boolean(g && !g.hidden && g.open && !g.guarded); })()`, 'confirm gate armed');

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
        roving: { fromAgents: string; fromViews: string; backToViews: string; tabStops: string[] };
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
        const press = (key) => {
          document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true }));
          return document.activeElement?.dataset?.slotId || '';
        };
        nav.querySelector('button[data-slot-id="agents"]').focus();
        const fromAgents = press(nextKey);
        const tabStops = btns.filter((b) => b.getAttribute('tabindex') === '0').map((b) => b.dataset.slotId || '');
        const fromViews = press(nextKey);
        const backToViews = press(prevKey);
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
          roving: { fromAgents, fromViews, backToViews, tabStops },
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
      assert.deepEqual(
        res.roving,
        { fromAgents: 'views', fromViews: 'quota', backToViews: 'views', tabStops: ['views'] },
        `${label}: roving tabindex`,
      );
    };

    const allSlots = ['back', 'chat', 'tasks', 'flywheel', 'agents', 'views', 'quota', 'settings'] as const;
    const noBackSlots = ['chat', 'tasks', 'flywheel', 'agents', 'views', 'quota', 'settings'] as const;
    for (const [w, h] of [[375, 812], [443, 862]] as const) {
      await setViewport(w, h, true);
      await auditNav(`bottom ${w}x${h} (back visible)`, { mobile: true, expectSlots: allSlots });
      await ev(`document.getElementById('imp-wb-btn-back').hidden = true; await new Promise((r) => requestAnimationFrame(r));`);
      try {
        await auditNav(`bottom ${w}x${h} (back hidden)`, { mobile: true, expectSlots: noBackSlots });
      } finally {
        await ev(`document.getElementById('imp-wb-btn-back').hidden = false; await new Promise((r) => requestAnimationFrame(r));`);
      }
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
    await auditNav('bottom 443x862 (sub-route, back enabled)', { mobile: true, expectSlots: allSlots });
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

    assert.deepEqual(pageErrors, [], 'zero page errors');
    assert.deepEqual(consoleErrors, [], 'zero console errors');
    assert.deepEqual(httpErrors, [], 'zero HTTP >= 400 errors');
  });

  it('7. cleanly omits views and returns 404 E_PLUGIN_DISABLED when plugins/views is disabled', async () => {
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
    const act = (sel: string) => `document.querySelector('${sel}').dispatchEvent(new CustomEvent('imp-action'));`;
    const lastToast = `[...document.querySelectorAll('imp-toast')].filter((e) => !e.dismissed).at(-1)`;
    const tileIds = `[...document.querySelectorAll('.vw-tile')].map((e) => e.dataset.instanceId)`;
    await setTab('catalog');
    await waitFor(`Boolean(document.querySelector('[data-class-id="vc_opt-353"] [data-action="add-instance"]'))`, 'opt-353 row');
    for (const n of [1, 2]) {
      await ev(act('[data-class-id="vc_opt-353"] [data-action="add-instance"]'));
      await waitFor(`(document.querySelector('[data-class-id="vc_opt-353"]')?.textContent || '').includes('${n} placed')`, `opt-353 ${n} placed`);
    }
    await setTab('dashboard');
    const insts = (await apiJson('GET', '/api/views/instances'))['instances'] as Array<{ instance: { id: string; class_id: string } }>;
    const [idA, idB] = insts.filter((r) => r.instance.class_id === 'vc_opt-353').map((r) => r.instance.id) as [string, string];
    await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="${idA}"]') && document.querySelector('.vw-tile[data-instance-id="${idB}"]'))`, 'opt tiles');

    const held: string[] = [];
    const nextHeld = async (): Promise<string> => {
      for (let i = 0; i < 40 && !held.length; i++) await new Promise((r) => setTimeout(r, 25));
      return held.shift()!;
    };
    const off = cdp.on('Fetch.requestPaused', (p) => {
      const req = p['request'] as { url?: string; method?: string } | undefined;
      if (req?.method === 'POST' && req.url && /\/api\/views\/instances\/[^/]+\/(delete|move)/.test(req.url)) {
        held.push(String(p['requestId']));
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
    allowNetworkErrors = true;
    await cdp.send('Fetch.enable', { patterns: [{ urlPattern: '*/api/views/instances/*', requestStage: 'Request' }] });
    try {
      // 1. Reorder last tile up -> 0ms swap + info toast -> 409 rollback + warn (same node).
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
      await waitFor(`window.__vwMv?.tone === 'warn' && JSON.stringify(${tileIds}) === ${JSON.stringify(JSON.stringify(order0))}`, 'reorder 409 rollback');

      // 2. Soft-close idA -> 0ms hide + info toast -> 500 rollback + danger (same node).
      const rmSel = `.vw-tile[data-instance-id="${idA}"] [data-action="remove-tile"]`;
      const rm0 = await ev<{ gone: boolean; tone: string }>(`
        ${act(rmSel)}
        const t = (window.__vwRm = ${lastToast});
        return { gone: !document.querySelector('.vw-tile[data-instance-id="${idA}"]'), tone: t?.tone ?? '' };
      `);
      assert.deepEqual(rm0, { gone: true, tone: 'info' });
      await fulfill(await nextHeld(), 500, { ok: false, error: 'close boom' });
      await waitFor(`Boolean(document.querySelector('.vw-tile[data-instance-id="${idA}"]')) && window.__vwRm?.tone === 'danger'`, 'soft-close 500 rollback');

      // 3. Soft-close idA -> 200 morphs same toast to neutral + Undo.
      await ev(`${act(rmSel)} window.__vwOk = ${lastToast};`);
      await cdp.send('Fetch.continueRequest', { requestId: await nextHeld() });
      await waitFor(`window.__vwOk?.tone === 'neutral' && window.__vwOk?.hasAttribute('undo') && !document.querySelector('.vw-tile[data-instance-id="${idA}"]')`, 'soft-close 200 Undo');
      assert.deepEqual(pageErrors.slice(pBefore), []);
    } finally {
      off();
      while (held.length) await cdp.send('Fetch.continueRequest', { requestId: held.shift()! }).catch(() => {});
      await cdp.send('Fetch.disable').catch(() => {});
      allowNetworkErrors = false;
    }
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

    await trustedClick('[data-wb-view="views"] [data-action="host-promote-page"]');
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

    await trustedClick('[data-wb-view="views"] [data-action="host-toggle-page-nav"]');
    await waitFor(`Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_live-ops"]'))`, 'v_live-ops pinned to primary nav');
    const m2 = await getMvp(m1.etag);
    assert.equal(m2.status, 200, 'ETag must invalidate on page_nav toggle');
    assert.equal(m2.pages.find((p) => p['id'] === 'v_live-ops')?.['nav'], 'primary');

    await trustedClick('[data-wb-view="views"] [data-action="host-open-page"]');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'v_live-ops' && Boolean(document.querySelector('[data-wb-view="v_live-ops"]:not([hidden]) [data-widget-slot="views.page"] [data-state="live"] imp-kpi'))`, 'promoted page mounted live');

    // Reload directly on /?view=v_live-ops and verify inline #imp-mvp-plugins + 3-viewport layout/touch.
    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=v_live-ops` });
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

    await trustedClick('[data-wb-view="v_live-ops"] [data-action="host-demote-page"]');
    await waitFor(`new URLSearchParams(location.search).get('view') === 'views' && !window.__impWorkbench.inspect().pages.includes('v_live-ops')`, 'demoted back to /views');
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
      class_id: 'vc_task-pulse', workspace_id: 'default', surface: 'page', page_slug: 'v_live-ops',
    }, aliceHdr);
    assert.equal(aliceConflict.status, 409, `expected 409 slug conflict: ${aliceConflict.status} ${aliceConflict.text}`);
    const alicePriv = await apiJson('POST', '/api/views/instances', {
      class_id: 'vc_task-pulse', workspace_id: 'default', surface: 'page', page_slug: 'v_alice-priv', page_nav: 'primary',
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
      class_id: 'vc_casc-ops', workspace_id: 'default', surface: 'page', page_slug: 'v_casc-ops', page_nav: 'primary',
    });
    const m8 = await getMvp(m7.etag);
    assert.equal(m8.status, 200);
    assert.equal(m8.pageIds.includes('v_casc-ops'), true);
    const cascPlan = await apiJson('GET', '/api/views/classes/vc_casc-ops/delete-plan?instance_policy=cascade_remove&data_policy=purge_now');
    await apiJson('POST', '/api/views/classes/vc_casc-ops/delete', {
      plan_hash: cascPlan['plan_hash'], instance_policy: 'cascade_remove', data_policy: 'purge_now', confirm_slug: 'casc-ops',
    });
    const m9 = await getMvp(m8.etag);
    assert.equal(m9.status, 200, 'ETag must invalidate on cascade_remove');
    assert.equal(m9.pageIds.includes('v_casc-ops'), false);

    await cdp.send('Page.navigate', { url: `${srv.baseUrl}/?view=v_casc-ops` });
    await waitFor(`Boolean(window.__impWorkbench) && new URLSearchParams(location.search).get('view') !== 'v_casc-ops'`, 'deleted promoted page redirects cleanly');
    assert.equal(await ev<boolean>(`return Boolean(document.querySelector('[data-widget="workbench.nav"] [data-slot-id="v_casc-ops"]'));`), false);

    assert.deepEqual(pageErrors.slice(pBefore), [], 'zero M2b page errors');
    assert.deepEqual(consoleErrors.slice(cBefore), [], 'zero M2b console errors');
    assert.deepEqual(httpErrors.slice(hBefore), [], 'zero M2b HTTP >= 400 errors');
  });
});
