// Real-server headless Chrome CDP verification for Unified Blocks M1c(mount) (`task-280`):
// - Zero-chrome baseline boot with 0 `ui_construction` nodes and 0 monolithic `/api/state` RTT.
// - Live `POST /api/ui/construct` (`shell -> skeleton -> controls -> live` + `error` + direct `live`)
//   mounting in Workbench via `mount.ts` (`mountDocument` + `applyPatch`) in the same session pane,
//   never stealing focus from the active omnibox composer, keeping `ui_construction` out of Chat.
// - Live 0-token reactive Store/SSE query updates on mounted atoms (`imp-kpi` + `imp-list`/`imp-row`).
// - Full `F5` reload hydration past `>500` other Store nodes + `/api/state` `ui_constructions` parity
//   + offline `snap:ui_constructions` read-through + `E_OFFLINE_ONE_WAY` with 0 network requests.
// - Sandboxed trust (never `first-party`), XSS-safe rendering, tainted read-only clamp, and sealed
//   `#imp-wb-confirm-gate` for both `ConfirmGate` and `DeclarativeCommand.call` (real OOP plugin
//   `POST /api/plugins/widgets/live_svc/live-panel/action` + `mode: 'spec'` `imp.doc@1` block).
// - Dismiss/close (button & `Escape`) preserving persisted `<ui_dir>/widgets/<id>.view.json`.
// - Responsive layout (`0px` overflow, `>= 44px` mobile touch targets, `prefers-reduced-motion: reduce`,
//   `0` console/HTTP errors) across `375x812`, `443x862`, and `1440x900`.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsRead, dsSeedReply } from '../../../../clients/web/tests/direct_store_seed.ts';
import {
  composeMvpPlugins,
  readMvpPlugins,
  rmDirAsync,
  stageUiDirAssets,
  stopProcAndWait,
  writeUiDirMvpPlugins,
} from '../../../../clients/web/tests/static_plugin_harness.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';

function findImpBin(): string | null {
  const targetDir = process.env['CARGO_TARGET_DIR']?.trim();
  const candidates = [
    process.env['IMP_BIN'],
    targetDir ? resolve(targetDir, 'debug/imp') : undefined,
    targetDir ? resolve(targetDir, 'release/imp') : undefined,
    resolve(REPO_ROOT, 'target/debug/imp'),
    resolve(REPO_ROOT, 'target/release/imp'),
  ];
  return candidates.find((p): p is string => Boolean(p && existsSync(p))) ?? null;
}

const IMP_BIN = findImpBin();
const SKIP = !CHROME && !REQUIRE
  ? 'Chrome unavailable (set IMP_REQUIRE_CDP=1 to fail closed)'
  : !IMP_BIN && !REQUIRE
    ? 'IMP_BIN unavailable (set IMP_BIN or CARGO_TARGET_DIR; set IMP_REQUIRE_CDP=1 to fail closed)'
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

describe('Workbench ui_construct real-server CDP suite (task-280)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let actionLog = '';
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  let stopAgent = false;
  let agentLoop: Promise<void> | null = null;
  let widgetActionCount = 0;
  let constructClock = Date.now();
  const requests: Array<{ method: string; url: string; pathname: string }> = [];
  const httpErrors: string[] = [];
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  let savedWidgetPath = '';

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

  const waitFor = async (expr: string, label: string, timeoutMs = 12_000): Promise<void> => {
    const ok = await ev<boolean>(`
      const end = Date.now() + ${timeoutMs};
      while (Date.now() < end) {
        try { if (${expr}) return true; } catch {}
        await new Promise((r) => setTimeout(r, 40));
      }
      return false;
    `);
    assert.equal(ok, true, `timed out waiting for: ${label}`);
  };

  const trustedClick = async (selector: string): Promise<void> => {
    const pt = await ev<{ x: number; y: number } | null>(`
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      el.scrollIntoView({ block: 'center', inline: 'center' });
      const r = el.getBoundingClientRect();
      if (r.width <= 0 || r.height <= 0) return null;
      return { x: r.left + r.width / 2, y: r.top + r.height / 2 };
    `);
    assert.ok(pt, `missing visible element for trustedClick: ${selector}`);
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: pt.x, y: pt.y });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mousePressed', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
    await cdp.send('Input.dispatchMouseEvent', { type: 'mouseReleased', x: pt.x, y: pt.y, button: 'left', clickCount: 1 });
  };

  /** Commits a `ui_construction` Store node + `ui.construct` event via Direct-Store (replaces retired `POST /api/ui/construct`). */
  const emitConstruct = async (
    sessionId: string,
    payload: Record<string, unknown>,
    viewSpec?: Record<string, unknown>,
  ): Promise<{ snapshot: Record<string, unknown>; event_seq: number; saved_path?: string }> => {
    let savedPath: string | undefined;
    if (viewSpec && typeof viewSpec['id'] === 'string') {
      const widgetsDir = join(srvTmp, 'xdg', 'ui', 'widgets');
      mkdirSync(widgetsDir, { recursive: true });
      savedPath = join(widgetsDir, `${viewSpec['id']}.view.json`);
      writeFileSync(savedPath, JSON.stringify(viewSpec), 'utf8');
    }
    const snapshot: Record<string, unknown> = {
      session_id: sessionId,
      updated_at: ++constructClock,
      ...(savedPath ? { saved_path: savedPath } : {}),
      ...payload,
    };
    const res = await dsCommit(baseUrl, [
      { PutNode: { id: sessionId, tags: ['ui_construction'], body: snapshot } },
      { EmitEvent: { kind: 'ui.construct', target: `node:${sessionId}`, payload: snapshot } },
    ]);
    const eventSeq = Number(res['head_seq'] ?? 0);
    assert.ok(eventSeq > 0, `expected positive head_seq from ui.construct commit: ${JSON.stringify(res)}`);
    return { snapshot, event_seq: eventSeq, ...(savedPath ? { saved_path: savedPath } : {}) };
  };

  const setViewport = async (width: number, height: number, mobile: boolean): Promise<void> => {
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width,
      height,
      deviceScaleFactor: 1,
      mobile,
    });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: mobile });
    await ev(`window.dispatchEvent(new Event('resize')); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
  };

  before(async () => {
    assert.ok(CHROME, 'IMP_REQUIRE_CDP=1 requires headless Chrome');
    assert.ok(IMP_BIN, 'IMP_REQUIRE_CDP=1 requires built imp binary');
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ch-srv-'));
    for (const d of ['home', 'xdg', 'state', 'data']) mkdirSync(join(srvTmp, d), { recursive: true });
    actionLog = join(srvTmp, 'actions.log');

    // Minimal real OOP plugin serving `widget/action` RPC + a declarative `imp.doc@1` block with `call`.
    const plugDir = join(srvTmp, 'plugs', 'live_svc');
    mkdirSync(join(plugDir, 'ui'), { recursive: true });
    const runSh = join(plugDir, 'run.sh');
    writeFileSync(runSh, [
      '#!/bin/sh',
      'while IFS= read -r line; do',
      '  id=$(printf \'%s\\n\' "$line" | sed -n \'s/.*"id":\\([0-9]*\\).*/\\1/p\')',
      '  case "$line" in',
      '    *\'"method":"plugin/hello"\'*)',
      '      printf \'{"jsonrpc":"2.0","id":%s,"result":{"rpc_version":1,"name":"live_svc","widgets":[{"kind":"live-panel","title":"Live Panel"}]}}\\n\' "$id"',
      '      ;;',
      '    *\'"method":"widget/action"\'*)',
      `      printf '%s\\n' "$line" >> ${JSON.stringify(actionLog)}`,
      '      printf \'{"jsonrpc":"2.0","id":%s,"result":{"ok":true,"state":{"handled":true}}}\\n\' "$id"',
      '      ;;',
      '    *\'"method":"plugin/shutdown"\'*)',
      '      exit 0',
      '      ;;',
      '  esac',
      'done',
      '',
    ].join('\n'));
    chmodSync(runSh, 0o755);
    writeFileSync(join(plugDir, 'frame.html'), '<div>Live Panel</div>\n');
    writeFileSync(join(plugDir, 'ui', 'action_card.json'), JSON.stringify({
      schemaVersion: 1,
      id: 'live_svc.action_card',
      title: 'Action Card',
      capabilities: { capabilities: ['ui.read', 'plugin.action:live_svc.live-panel.ping'] },
      commands: [{
        id: 'live_svc.card_ping',
        title: 'Ping Service',
        description: 'Invoke live_svc widget action',
        door: 'one-way',
        capabilities: ['plugin.action:live_svc.live-panel.ping'],
        op: { call: { method: 'live_svc.live-panel.ping', args: { origin: 'imp-doc-block' } } },
        confirm: { title: 'Ping live_svc?', summary: 'Runs one-way plugin action.', actionLabel: 'Ping', tone: 'danger' },
      }],
      root: {
        id: 'root',
        tag: 'imp-button',
        props: { label: 'Ping Service', door: 'one-way' },
        on: { 'imp-action': { command: 'live_svc.card_ping' } },
      },
    }));
    writeFileSync(join(plugDir, 'plugin.toml'), [
      'name = "live_svc"',
      'rpc_version = 1',
      'cmd = ["/bin/sh", "run.sh"]',
      'handshake = true',
      '',
      '[[widgets]]',
      'kind = "live-panel"',
      'title = "Live Panel"',
      'mode = "iframe"',
      'entry = "frame.html"',
      '',
      '[ui]',
      '',
      '[[ui.blocks]]',
      'kind = "live_svc.action_card"',
      'title = "Action Card"',
      '',
      '[ui.blocks.capabilities]',
      'capabilities = ["ui.read", "plugin.action:live_svc.live-panel.ping"]',
      '',
      '[[ui.blocks.representations]]',
      'paradigm = "imp.doc@1"',
      'min_version = 1',
      'max_version = 1',
      'offline = "snapshot"',
      'spec_ref = "ui/action_card.json"',
      '',
    ].join('\n'));

    const uiDir = join(srvTmp, 'ui-dir');
    const authDir = join(srvTmp, 'auth');
    mkdirSync(uiDir, { recursive: true });
    mkdirSync(authDir, { recursive: true });
    const actionCardSrc = readFileSync(join(plugDir, 'ui', 'action_card.json'), 'utf8');
    const liveSvcSha16 = createHash('sha256').update(actionCardSrc).digest('hex').slice(0, 16);
    stageUiDirAssets(uiDir, `plugin-assets/live_svc/${liveSvcSha16}`, {
      'ui/action_card.json': actionCardSrc,
    });

    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, [
      '[ui]',
      'developer_mode = true',
      'construction_mode = true',
      'user_name = "tester"',
      `frontend_dir = ${JSON.stringify(uiDir)}`,
      '',
      '[store]',
      'schema_mode = "warn"',
      '',
      '[plugins.flywheel]',
      'enabled = true',
      '',
    ].join('\n'), { mode: 0o600 });

    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) {
      if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    }
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_STORE_NO_DAEMON: '1',
      IMP_UI_AUTH_DIR: authDir,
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
    for (let i = 0; i < 150 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`imp ui exited ${srv.exitCode}: ${srvLog}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `imp ui did not become ready: ${srvLog}`);

    const baseMvp = await readMvpPlugins(baseUrl);
    writeUiDirMvpPlugins(uiDir, composeMvpPlugins(baseMvp, {
      extraEntries: [{
        name: 'live_svc',
        sha16: liveSvcSha16,
        trust: 'sandboxed',
        ring: 'ring2',
        tainted: false,
        assetUrls: [`/plugin-assets/live_svc/${liveSvcSha16}/ui/action_card.json`],
        blocks: [{
          kind: 'live_svc.action_card',
          title: 'Action Card',
          capabilities: { capabilities: ['ui.read', 'plugin.action:live_svc.live-panel.ping'] },
          representations: [{
            paradigm: 'imp.doc@1',
            min_version: 1,
            max_version: 1,
            offline: 'snapshot',
            spec_ref: 'ui/action_card.json',
          }],
        }],
      }],
    }));

    // Dispatch Direct-Store `plugin.widget_action` agent commands into the real `live_svc/run.sh` OOP plugin.
    const invokeOopAction = (params: Record<string, unknown>): Promise<Record<string, unknown>> =>
      new Promise((resolveRpc, rejectRpc) => {
        const proc = spawn('/bin/sh', [runSh], { cwd: plugDir, stdio: ['pipe', 'pipe', 'pipe'] });
        let out = '';
        proc.stdout.on('data', (c: Buffer) => { out += c.toString('utf8'); });
        proc.on('error', rejectRpc);
        proc.on('exit', () => {
          const line = out.trim().split('\n').find((l) => l.includes('"id":2'));
          if (!line) { rejectRpc(new Error(`missing widget/action RPC reply: ${out}`)); return; }
          resolveRpc((JSON.parse(line) as { result: Record<string, unknown> }).result);
        });
        proc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'plugin/hello', params: {} })}\n`);
        proc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 2, method: 'widget/action', params })}\n`);
        proc.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id: 3, method: 'plugin/shutdown', params: {} })}\n`);
        proc.stdin.end();
      });
    const handledCmds = new Set<string>();
    stopAgent = false;
    agentLoop = (async () => {
      while (!stopAgent) {
        try {
          const res = await dsRead<{ Nodes?: Array<Record<string, unknown>> }>(baseUrl, {
            Nodes: { tags: ['agent_command', 'status:queued'], limit: 20 },
          });
          for (const node of res.Nodes ?? []) {
            const id = typeof node['id'] === 'string' ? node['id'] : '';
            if (!id || handledCmds.has(id)) continue;
            const body = node['body'] as Record<string, unknown> | undefined;
            if (body?.['op'] !== 'plugin.widget_action') continue;
            handledCmds.add(id);
            widgetActionCount += 1;
            const params = (body['params'] ?? {}) as Record<string, unknown>;
            const result = await invokeOopAction(params);
            await dsCommit(baseUrl, [{
              PutNode: {
                id,
                tags: ['agent_command', 'status:succeeded'],
                body: { ...body, status: 'succeeded', result },
              },
            }]);
          }
        } catch {
          // Transient read or shutdown.
        }
        await new Promise((r) => setTimeout(r, 40));
      }
    })();

    // Seed initial task nodes + one chat message.
    await dsSeedReply(baseUrl, { id: 'msg-seed-1', author: 'tester', channel: 'main', body: 'Build a task tracker' });
    await dsCommit(baseUrl, [
      { PutNode: { id: 'task-c1', tags: ['task', 'sprint', 'status:todo'], body: { title: 'First Task', status: 'todo' } } },
      { PutNode: { id: 'task-c2', tags: ['task', 'sprint', 'status:in_progress'], body: { title: 'Second Task', status: 'in_progress' } } },
    ], { clientOpId: 'seed-init-1' });

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-ch-chr-'));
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
    cdp = await openCdp(wsUrl);
    await Promise.all([cdp.send('Page.enable'), cdp.send('Runtime.enable'), cdp.send('Network.enable')]);
    await cdp.send('Network.setBypassServiceWorker', { bypass: true });
    cdp.on('Runtime.exceptionThrown', (p) => pageErrors.push(JSON.stringify(p['exceptionDetails'])));
    cdp.on('Runtime.consoleAPICalled', (p) => {
      if (p['type'] === 'error') consoleErrors.push(JSON.stringify(p['args']));
    });
    cdp.on('Network.requestWillBeSent', (p) => {
      const req = p['request'] as { method?: string; url?: string } | undefined;
      if (!req?.url || !req.url.startsWith('http')) return;
      requests.push({ method: req.method ?? 'GET', url: req.url, pathname: new URL(req.url).pathname });
    });
    cdp.on('Network.responseReceived', (p) => {
      const res = p['response'] as { status?: number; url?: string } | undefined;
      if (!res?.url || !res.url.startsWith(baseUrl)) return;
      const pathname = new URL(res.url).pathname;
      if (pathname === '/favicon.ico') return;
      if ((res.status ?? 0) >= 400) {
        const reqId = p['requestId'];
        const entry = `${res.status} ${pathname}`;
        httpErrors.push(entry);
        if (typeof reqId === 'string') {
          void cdp.send('Network.getResponseBody', { requestId: reqId }).then((b) => {
            const idx = httpErrors.indexOf(entry);
            if (idx >= 0 && typeof b['body'] === 'string') httpErrors[idx] = `${entry}: ${b['body'].slice(0, 200)}`;
          }).catch(() => undefined);
        }
      }
    });
  });

  after(async () => {
    stopAgent = true;
    await agentLoop;
    cdp?.close();
    await stopProcAndWait(chr);
    await stopProcAndWait(srv);
    await rmDirAsync(chrTmp);
    await rmDirAsync(srvTmp);
  });

  it('1. boots with zero chrome, mounts live shell -> skeleton -> controls -> live via SSE without stealing focus, updates reactively, and handles error + taint + XSS', async () => {
    await setViewport(1440, 900, false);
    requests.length = 0;
    await cdp.send('Page.navigate', { url: `${baseUrl}/` });
    await waitFor(
      `Boolean(window.__impWorkbench && window.__impWorkbench.state.sync.peek().phase === 'live' && document.querySelector('#pane-chat imp-message'))`,
      'workbench live boot',
      20_000,
    );

    // Zero empty chrome & 0 monolithic /api/state, /api/mvp/plugins, or @imp/components/section RTT on cold boot.
    assert.equal(requests.filter((r) => r.pathname === '/api/state').length, 0, 'cold / must not fetch /api/state');
    assert.equal(requests.filter((r) => r.pathname === '/api/mvp/plugins').length, 0, 'cold / must not fetch /api/mvp/plugins');
    assert.equal(
      requests.filter((r) => r.pathname.includes('section.js') || r.pathname.includes('construct_host.js') || r.pathname.includes('components-extra')).length,
      0,
      'cold / must not eagerly load @imp/components/section, components-extra, or construct_host.js',
    );
    const baseline = await ev<{ hidden: boolean; mode: string | null; msgCount: number }>(`
      const el = document.getElementById('imp-wb-construct');
      return {
        hidden: Boolean(el?.hidden),
        mode: document.getElementById('views')?.getAttribute('data-construct-mode') ?? null,
        msgCount: document.querySelectorAll('#pane-chat imp-message').length,
      };
    `);
    assert.equal(baseline.hidden, true);
    assert.equal(baseline.mode, null);
    assert.equal(baseline.msgCount, 1);

    // Focus the omnibox composer before streaming ui_construct stages.
    await ev(`window.__impWorkbench.omnibox.focus(false);`);
    const focusedBefore = await ev<boolean>(`return Boolean(document.activeElement && window.__impWorkbench.omnibox.element.contains(document.activeElement));`);
    assert.equal(focusedBefore, true);

    const xssTitle = 'Sprint <img src=x onerror="window.__xss=1">';
    await emitConstruct('sess-cdp-1', {
      stage: 'shell',
      title: xssTitle,
      status_text: 'Opening blueprint',
      target: 'split',
      ui_document: {
        schemaVersion: 1,
        id: 'sess-cdp-1',
        title: xssTitle,
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [{ id: 'stage-status', tag: 'imp-callout', props: { title: xssTitle, text: 'Opening blueprint' } }],
        },
      },
      ui_patches: [],
    });
    await waitFor(`document.getElementById('imp-wb-construct')?.getAttribute('data-stage') === 'shell'`, 'shell stage');
    await ev(`window.__panelRef = document.querySelector('#imp-wb-construct [role="tabpanel"][data-session-id="sess-cdp-1"]');`);

    await emitConstruct('sess-cdp-1', {
      stage: 'skeleton',
      title: xssTitle,
      status_text: 'Staging regions',
      target: 'split',
      ui_document: {
        schemaVersion: 1,
        id: 'sess-cdp-1',
        title: xssTitle,
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [
            { id: 'stage-status', tag: 'imp-callout', props: { title: xssTitle, text: 'Staging regions' } },
            { id: 'stage-skel-kpi', tag: 'imp-skeleton', props: { variant: 'rect', lines: 1 } },
            { id: 'stage-skel-list', tag: 'imp-skeleton', props: { variant: 'rect', lines: 2 } },
          ],
        },
      },
      ui_patches: [
        { op: 'doc.init', id: 'sess-cdp-1', title: xssTitle, rootId: 'root' },
        { op: 'node.upsert', node: { id: 'stage-status', tag: 'imp-callout', props: { title: xssTitle, text: 'Staging regions' } } },
        { op: 'node.upsert', node: { id: 'stage-skel-kpi', tag: 'imp-skeleton', props: { variant: 'rect', lines: 1 } } },
        { op: 'node.upsert', node: { id: 'stage-skel-list', tag: 'imp-skeleton', props: { variant: 'rect', lines: 2 } } },
        { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['stage-status', 'stage-skel-kpi', 'stage-skel-list'] } },
        { op: 'doc.commit' },
      ],
    });
    await waitFor(`document.getElementById('imp-wb-construct')?.getAttribute('data-stage') === 'skeleton'`, 'skeleton stage');

    await emitConstruct('sess-cdp-1', {
      stage: 'controls',
      title: xssTitle,
      status_text: 'Affixing controls',
      target: 'split',
      ui_document: {
        schemaVersion: 1,
        id: 'sess-cdp-1',
        title: xssTitle,
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [
            { id: 'stage-status', tag: 'imp-callout', props: { title: xssTitle, text: 'Affixing controls' } },
            { id: 'stage-ctrl-ping', tag: 'imp-button', props: { label: 'Ping Plugin', door: 'one-way', disabled: true } },
            { id: 'stage-ctrl-untag', tag: 'imp-button', props: { label: 'Archive Task', door: 'one-way', disabled: true } },
          ],
        },
      },
      ui_patches: [
        { op: 'node.children', id: 'root', childIds: ['stage-status'] },
        { op: 'node.remove', id: 'stage-skel-kpi' },
        { op: 'node.remove', id: 'stage-skel-list' },
        { op: 'node.upsert', node: { id: 'stage-ctrl-ping', tag: 'imp-button', props: { label: 'Ping Plugin', door: 'one-way', disabled: true } } },
        { op: 'node.upsert', node: { id: 'stage-ctrl-untag', tag: 'imp-button', props: { label: 'Archive Task', door: 'one-way', disabled: true } } },
        { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['stage-status', 'stage-ctrl-ping', 'stage-ctrl-untag'] } },
        { op: 'doc.commit' },
      ],
    });
    await waitFor(`document.getElementById('imp-wb-construct')?.getAttribute('data-stage') === 'controls'`, 'controls stage');

    const liveViewSpec = {
      v: 1,
      id: 'cdp-sprint-tracker',
      title: 'Sprint Tracker',
      layout: 'stack',
      sources: { tasks: { read: { Nodes: { tags: ['task', 'sprint'], limit: 50 } } } },
      actions: {
        ping_plugin: {
          label: 'Ping Plugin',
          door: 'one_way',
          capability: 'plugin.action:live_svc.live-panel.ping',
          target: 'rpc:live_svc:live-panel:ping',
          args: { from: 'ui-construct' },
          confirm: {
            title: 'Run plugin ping?',
            summary: 'Dispatches one-way action to live_svc.',
            blast_radius: 'live_svc',
            confirm_label: 'Run Ping',
            tone: 'bad',
          },
        },
        untag_task: {
          label: 'Untag Task',
          door: 'one_way',
          capability: 'store.write:node:sprint',
          target: 'store.tags.remove',
          args: { id: 'task-c3', tags: ['sprint'] },
          confirm: {
            title: 'Remove sprint tag?',
            summary: 'Removes sprint tag from task-c3.',
            blast_radius: '1 task',
            confirm_label: 'Remove',
            tone: 'bad',
          },
        },
      },
      atoms: [
        {
          kind: 'metric_chip',
          id: 'task-count',
          label: 'Open Tasks',
          source: 'tasks',
          agg: 'count',
          unit: 'tasks',
          explain: 'Live count of task nodes',
          tone: 'ok',
          empty_label: '0',
        },
        {
          kind: 'list',
          id: 'task-list',
          source: 'tasks',
          row_key: '$row.id',
          primary: '$row.body.title',
          secondary: '$row.body.status',
          badge: '$row.body.status',
          empty_label: 'No tasks',
        },
        {
          kind: 'confirm_gate',
          id: 'gate-ping',
          action_id: 'ping_plugin',
          trigger_label: 'Ping Plugin',
          title: 'Run plugin ping?',
          summary: 'Dispatches one-way action to live_svc.',
          blast_radius: 'live_svc',
          confirm_label: 'Run Ping',
          tone: 'bad',
        },
        {
          kind: 'confirm_gate',
          id: 'gate-untag',
          action_id: 'untag_task',
          trigger_label: 'Untag Task',
          title: 'Remove sprint tag?',
          summary: 'Removes sprint tag from task-c3.',
          blast_radius: '1 task',
          confirm_label: 'Remove',
          tone: 'bad',
        },
      ],
    };

    const buildLiveDoc = (docId: string, title: string, tainted: boolean) => {
      const caps = {
        capabilities: [
          'ui.read',
          'state.read:task',
          'state.read:sprint',
          'plugin.action:live_svc.live-panel.ping',
          'state.write:sprint',
        ],
        reads: ['task', 'sprint'],
        writes: ['sprint'],
        ...(tainted ? { tainted: true } : {}),
      };
      const pingCmd = {
        id: 'act.ping_plugin',
        title: 'Ping Plugin',
        description: 'Dispatches one-way action to live_svc.',
        door: 'one-way',
        capabilities: ['plugin.action:live_svc.live-panel.ping'],
        op: { call: { method: 'live_svc.live-panel.ping', args: { from: 'ui-construct' } } },
        confirm: { title: 'Run plugin ping?', summary: 'Dispatches one-way action to live_svc.', actionLabel: 'Run Ping', tone: 'danger' },
      };
      const untagCmd = {
        id: 'act.untag_task',
        title: 'Untag Task',
        description: 'Removes sprint tag from task-c3.',
        door: 'one-way',
        capabilities: ['state.write:sprint'],
        op: { RemoveTags: { id: 'task-c3', tags: ['sprint'] } },
        confirm: { title: 'Remove sprint tag?', summary: 'Removes sprint tag from task-c3.', actionLabel: 'Remove', tone: 'danger' },
      };
      const kpiNode = {
        id: 'task-count',
        tag: 'imp-kpi',
        props: { label: 'Open Tasks', value: { $fn: 'count', args: [{ $ref: 'query.tasks' }] }, unit: 'tasks', tone: 'ok' },
      };
      const listNode = {
        id: 'task-list',
        tag: 'imp-list',
        props: { 'empty-label': 'No tasks' },
        each: {
          source: { $ref: 'query.tasks' },
          key: 'id',
          template: { id: 'task-list-row', tag: 'imp-row', props: { title: { $ref: 'item.body.title' }, subtitle: { $ref: 'item.body.status' } } },
        },
      };
      const pingBtn = {
        id: 'gate-ping',
        tag: 'imp-button',
        props: { label: 'Ping Plugin', door: 'one-way' },
        on: { 'imp-action': { command: 'act.ping_plugin' } },
      };
      const untagBtn = {
        id: 'gate-untag',
        tag: 'imp-button',
        props: { label: 'Untag Task', door: 'one-way' },
        on: { 'imp-action': { command: 'act.untag_task' } },
      };
      const querySpec = { kind: 'nodes', tags: ['task', 'sprint'], limit: 50 };
      return {
        caps,
        pingCmd,
        untagCmd,
        kpiNode,
        listNode,
        pingBtn,
        untagBtn,
        querySpec,
        doc: {
          schemaVersion: 1,
          id: docId,
          title,
          capabilities: caps,
          queries: { tasks: querySpec },
          commands: [pingCmd, untagCmd],
          root: { id: 'root', tag: 'imp-stack', children: [kpiNode, listNode, pingBtn, untagBtn] },
        },
      };
    };
    const liveCompiled = buildLiveDoc('sess-cdp-1', xssTitle, false);
    const liveResp = await emitConstruct('sess-cdp-1', {
      stage: 'live',
      title: xssTitle,
      status_text: 'Live',
      target: 'split',
      ui_document: liveCompiled.doc,
      ui_patches: [
        { op: 'node.children', id: 'root', childIds: [] },
        { op: 'node.remove', id: 'stage-status' },
        { op: 'node.remove', id: 'stage-ctrl-ping' },
        { op: 'node.remove', id: 'stage-ctrl-untag' },
        { op: 'doc.init', id: 'sess-cdp-1', title: xssTitle, rootId: 'root', capabilities: liveCompiled.caps },
        { op: 'query.set', name: 'tasks', spec: liveCompiled.querySpec },
        { op: 'command.upsert', command: liveCompiled.pingCmd },
        { op: 'command.upsert', command: liveCompiled.untagCmd },
        { op: 'node.upsert', node: liveCompiled.kpiNode },
        { op: 'node.upsert', node: liveCompiled.listNode },
        { op: 'node.upsert', node: liveCompiled.pingBtn },
        { op: 'node.upsert', node: liveCompiled.untagBtn },
        { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['task-count', 'task-list', 'gate-ping', 'gate-untag'] } },
        { op: 'doc.commit' },
      ],
    }, liveViewSpec);
    savedWidgetPath = String(liveResp['saved_path'] ?? '');
    assert.ok(savedWidgetPath.endsWith('cdp-sprint-tracker.view.json') && existsSync(savedWidgetPath), `expected saved .view.json, got ${savedWidgetPath}`);

    await waitFor(
      `document.getElementById('imp-wb-construct')?.getAttribute('data-stage') === 'live'
       && document.querySelector('#imp-wb-construct [data-node-id="task-count"]')?.getAttribute('value') === '2'`,
      'live stage with 2 task rows',
    );

    const liveCheck = await ev<{
      samePanel: boolean;
      panelCount: number;
      stillFocused: boolean;
      xss: unknown;
      imgCount: number;
      titleText: string;
      trust: string | undefined;
      patchCount: number;
      caps: readonly string[];
      innerConfirmGates: number;
      feedMsgCount: number;
      feedMentionsSession: boolean;
      btnLabel: string;
      progressHidden: boolean;
      dupOutcome: string;
    }>(`
      const host = document.getElementById('imp-wb-construct');
      const wb = window.__impWorkbench;
      const info = wb.constructions.getSession('sess-cdp-1');
      const dupOutcome = wb.constructions.handleEvent(${JSON.stringify(liveResp['snapshot'])}, { seq: ${Number(liveResp['event_seq'])} });
      return {
        samePanel: host.querySelector('[role="tabpanel"][data-session-id="sess-cdp-1"]') === window.__panelRef,
        panelCount: host.querySelectorAll('[role="tabpanel"]').length,
        stillFocused: Boolean(document.activeElement && wb.omnibox.element.contains(document.activeElement)),
        xss: window.__xss,
        imgCount: host.querySelectorAll('img').length,
        titleText: host.querySelector('[data-part="title"]')?.textContent ?? '',
        trust: info?.trust,
        patchCount: info?.patchCount ?? 0,
        caps: info?.capabilities.capabilities ?? [],
        innerConfirmGates: host.querySelectorAll('imp-confirm-gate').length,
        feedMsgCount: document.querySelectorAll('#pane-chat imp-message').length,
        feedMentionsSession: (document.getElementById('pane-chat')?.textContent ?? '').includes('sess-cdp-1'),
        btnLabel: host.querySelector('[data-node-id="gate-ping"]')?.textContent?.trim() ?? '',
        progressHidden: Boolean(host.querySelector('[data-part="progress"]')?.hidden),
        dupOutcome,
      };
    `);
    assert.equal(liveCheck.samePanel, true, 'progressive stages must keep the same session panel');
    assert.equal(liveCheck.panelCount, 1, 'zero duplicate panes');
    assert.equal(liveCheck.stillFocused, true, 'must never steal focus from active omnibox');
    assert.equal(liveCheck.xss, undefined);
    assert.equal(liveCheck.imgCount, 0);
    assert.equal(liveCheck.titleText, xssTitle);
    assert.equal(liveCheck.trust, 'sandboxed');
    assert.ok(liveCheck.patchCount >= 3, `expected >= 3 applyPatch transitions, got ${liveCheck.patchCount}`);
    assert.ok(!liveCheck.caps.includes('shell') && !liveCheck.caps.includes('agent.spawn') && !liveCheck.caps.includes('plugin.action'));
    assert.ok(liveCheck.caps.includes('plugin.action:live_svc.live-panel.ping'));
    assert.equal(liveCheck.innerConfirmGates, 0);
    assert.equal(liveCheck.feedMsgCount, 1, 'ui_construction must stay excluded from Chat feed');
    assert.equal(liveCheck.feedMentionsSession, false);
    assert.equal(liveCheck.btnLabel, 'Ping Plugin');
    assert.equal(liveCheck.progressHidden, true);
    assert.equal(liveCheck.dupOutcome, 'duplicate');

    // Reactive 0-token Store commit updates KPI count 2 -> 3 and appends row.
    await dsCommit(baseUrl, [
      { PutNode: { id: 'task-c3', tags: ['task', 'sprint', 'status:todo'], body: { title: 'Reactive Third Task', status: 'todo' } } },
    ], { clientOpId: 'add-task-c3' });
    await waitFor(
      `document.querySelector('#imp-wb-construct [data-node-id="task-count"]')?.getAttribute('value') === '3'
       && (document.querySelector('#imp-wb-construct [data-node-id="task-list"]')?.textContent ?? '').includes('Reactive Third Task')`,
      'reactive Store commit 2 -> 3',
    );

    // Separate session transitioning skeleton -> error stops shimmer and displays <imp-state-card kind="error">.
    await emitConstruct('sess-cdp-err', {
      stage: 'skeleton',
      title: 'Broken View',
      status_text: 'Staging regions',
      target: 'split',
      ui_document: {
        schemaVersion: 1,
        id: 'sess-cdp-err',
        title: 'Broken View',
        root: { id: 'root', tag: 'imp-stack', children: [{ id: 'r1', tag: 'imp-skeleton', props: { variant: 'rect', lines: 3 } }] },
      },
      ui_patches: [],
    });
    await waitFor(`document.getElementById('imp-wb-construct')?.getAttribute('data-session-id') === 'sess-cdp-err'`, 'error session skeleton');
    await emitConstruct('sess-cdp-err', {
      stage: 'error',
      title: 'Broken View',
      status_text: 'Missing source table: metrics_v2',
      target: 'split',
      ui_document: {
        schemaVersion: 1,
        id: 'sess-cdp-err',
        title: 'Broken View',
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [{ id: 'stage-err', tag: 'imp-state-card', props: { kind: 'error', title: 'Broken View', description: 'Missing source table: metrics_v2' } }],
        },
      },
      ui_patches: [
        { op: 'node.children', id: 'root', childIds: [] },
        { op: 'node.remove', id: 'r1' },
        { op: 'node.upsert', node: { id: 'stage-err', tag: 'imp-state-card', props: { kind: 'error', title: 'Broken View', description: 'Missing source table: metrics_v2' } } },
        { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['stage-err'] } },
        { op: 'doc.error', code: 'E_CONSTRUCT_ERROR', message: 'Missing source table: metrics_v2' },
      ],
    });
    await waitFor(
      `document.getElementById('imp-wb-construct')?.getAttribute('data-stage') === 'error'
       && (document.querySelector('#imp-wb-construct [data-session-id="sess-cdp-err"] imp-state-card[kind="error"]')?.textContent ?? '').includes('Missing source table: metrics_v2')`,
      'error state card',
    );
    const errCheck = await ev<{ skelCount: number; progressDisplay: string; anim: string }>(`
      const host = document.getElementById('imp-wb-construct');
      const panel = host.querySelector('[role="tabpanel"][data-session-id="sess-cdp-err"]');
      const prog = host.querySelector('[data-part="progress"]');
      return {
        skelCount: panel.querySelectorAll('imp-skeleton').length,
        progressDisplay: getComputedStyle(prog).display,
        anim: getComputedStyle(prog, '::after').animationName,
      };
    `);
    assert.equal(errCheck.skelCount, 0);
    assert.equal(errCheck.progressDisplay, 'none');
    assert.equal(errCheck.anim, 'none');

    // Direct-to-live tainted session with target='tab' clamps read-only.
    const taintCompiled = buildLiveDoc('sess-cdp-taint', 'Untrusted Preview', true);
    await emitConstruct('sess-cdp-taint', {
      stage: 'live',
      title: 'Untrusted Preview',
      status_text: 'Live',
      target: 'tab',
      tainted: true,
      ui_document: taintCompiled.doc,
      ui_patches: [],
    }, {
      ...liveViewSpec,
      id: 'cdp-tainted-preview',
      title: 'Untrusted Preview',
      tainted: true,
    });
    await waitFor(
      `document.getElementById('imp-wb-construct')?.getAttribute('data-session-id') === 'sess-cdp-taint'
       && document.getElementById('imp-wb-construct')?.getAttribute('data-target') === 'tab'`,
      'direct live tainted tab',
    );
    const taintCheck = await ev<{ tainted: boolean; badgeVisible: boolean; caps: readonly string[]; btnDisabled: boolean; mode: string | null }>(`
      const host = document.getElementById('imp-wb-construct');
      const info = window.__impWorkbench.constructions.getSession('sess-cdp-taint');
      const panel = host.querySelector('[role="tabpanel"][data-session-id="sess-cdp-taint"]');
      return {
        tainted: Boolean(info?.tainted && panel.getAttribute('data-tainted') === 'true'),
        badgeVisible: !host.querySelector('[data-part="taint-badge"]')?.hidden,
        caps: info?.capabilities.capabilities ?? [],
        btnDisabled: Boolean(panel.querySelector('[data-node-id="gate-ping"]')?.hasAttribute('disabled')),
        mode: document.getElementById('views')?.getAttribute('data-construct-mode') ?? null,
      };
    `);
    assert.equal(taintCheck.tainted, true);
    assert.equal(taintCheck.badgeVisible, true);
    assert.deepEqual([...taintCheck.caps].sort(), ['state.read:sprint', 'state.read:task', 'ui.read']);
    assert.equal(taintCheck.btnDisabled, true);
    assert.equal(taintCheck.mode, 'tab');

    // Dismiss tainted tab via Escape (even while focus sits in a `pane` layer) and error session via close button.
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(`document.getElementById('imp-wb-construct')?.getAttribute('data-session-id') === 'sess-cdp-err'`, 'Escape dismissed tab');
    await trustedClick('#imp-wb-construct [data-part="close"]');
    await waitFor(`document.getElementById('imp-wb-construct')?.getAttribute('data-session-id') === 'sess-cdp-1'`, 'close button dismissed err');
  });

  it('2. routes one-way DeclarativeCommand.call & ConfirmGate through sealed <imp-confirm-gate>, gates offline with E_OFFLINE_ONE_WAY, and survives F5 past >500 nodes', async () => {
    assert.equal(await ev<string | null>(`return window.__impWorkbench.constructions.activeSessionId();`), 'sess-cdp-1');
    // 2a. ConfirmGate -> DeclarativeCommand.call: cancel fires 0 requests; trusted confirm hits real OOP plugin.
    // Wait for the inner <dialog> exit animation to finish (ImpDialog._finish) before clicking beneath its top-layer backdrop.
    const gateClosedExpr = `document.getElementById('imp-wb-confirm-gate')?.open === false && !document.querySelector('#imp-wb-confirm-gate dialog')?.open && !document.getElementById('imp-wb-construct')?.closest('[inert]')`;
    const beforeCancel = requests.length;
    const actionsBeforeCancel = widgetActionCount;
    await waitFor(`!document.querySelector('#imp-wb-construct [data-node-id="gate-ping"]')?.hasAttribute('disabled')`, 'gate-ping enabled');
    await trustedClick('#imp-wb-construct [data-node-id="gate-ping"]');
    await waitFor(`document.getElementById('imp-wb-confirm-gate')?.open === true && document.querySelector('#imp-wb-confirm-gate dialog')?.open === true`, 'confirm gate open for ping');
    const gateTitle = await ev<string>(`return document.getElementById('imp-wb-confirm-gate').title;`);
    assert.equal(gateTitle, 'Run plugin ping?');
    await trustedClick('#imp-wb-confirm-gate [data-part="cancel"]');
    await waitFor(gateClosedExpr, 'confirm gate cancelled');
    assert.equal(
      requests.slice(beforeCancel).filter((r) => r.pathname.endsWith('/api/v1/commit') || r.pathname.includes('/api/plugins/widgets/')).length,
      0,
      'cancelled one-way call must fire 0 network requests',
    );
    assert.equal(widgetActionCount, actionsBeforeCancel, 'cancelled one-way call must dispatch 0 plugin.widget_action commands');

    const actionsBeforeConfirm = widgetActionCount;
    await waitFor(`!document.querySelector('#imp-wb-construct [data-node-id="gate-ping"]')?.hasAttribute('disabled')`, 'gate-ping enabled for reopen');
    await trustedClick('#imp-wb-construct [data-node-id="gate-ping"]');
    await waitFor(`document.getElementById('imp-wb-confirm-gate')?.open === true && !document.querySelector('#imp-wb-confirm-gate [data-part="confirm"]')?.disabled`, 'confirm gate reopen for ping');
    await trustedClick('#imp-wb-confirm-gate [data-part="confirm"]');
    await waitFor(gateClosedExpr, 'confirm gate confirmed');
    for (let i = 0; i < 80 && !existsSync(actionLog); i++) await new Promise((r) => setTimeout(r, 50));
    assert.ok(existsSync(actionLog), 'expected real OOP plugin widget/action invocation');
    assert.ok(readFileSync(actionLog, 'utf8').includes('ui-construct'));
    assert.equal(widgetActionCount - actionsBeforeConfirm, 1, 'confirmed one-way call dispatches exactly 1 plugin.widget_action command');

    // 2b. Declarative `imp.doc@1` block (`live_svc.action_card`) mounted via `wb.widgets.mount` also gets `callAction` + sealed confirm.
    await waitFor(`window.__impWorkbench.widgets.has('live_svc.action_card')`, 'imp.doc@1 action_card registered');
    await ev(`
      const wb = window.__impWorkbench;
      const box = document.createElement('div');
      box.id = 'cdp-spec-host';
      document.body.appendChild(box);
      window.__specAc = new AbortController();
      await wb.widgets.mount({ kind: 'live_svc.action_card', paneId: 'pane:spec-cdp', root: box, signal: window.__specAc.signal });
      box.querySelector('imp-button').dispatchEvent(new CustomEvent('imp-action'));
    `);
    await waitFor(`document.getElementById('imp-wb-confirm-gate')?.open === true && document.getElementById('imp-wb-confirm-gate').title === 'Ping live_svc?' && !document.querySelector('#imp-wb-confirm-gate [data-part="confirm"]')?.disabled`, 'spec block confirm gate');
    await trustedClick('#imp-wb-confirm-gate [data-part="confirm"]');
    await waitFor(gateClosedExpr, 'spec block confirm closed');
    for (let i = 0; i < 80 && !readFileSync(actionLog, 'utf8').includes('imp-doc-block'); i++) {
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.ok(readFileSync(actionLog, 'utf8').includes('imp-doc-block'));
    await ev(`window.__specAc.abort(); document.getElementById('cdp-spec-host')?.remove();`);

    // 2c. Offline: cached ui_construction stays rendered (including after any schema_changed resync),
    // one-way disabled & rejects with E_OFFLINE_ONE_WAY, 0 network requests.
    const cacheInfo = await ev<{ ok: boolean; hitIds: string[] | null }>(`
      const oc = window.__impWorkbench.offlineCache;
      const end = Date.now() + 5000;
      let hit = null;
      while (Date.now() < end) {
        hit = await oc?.getPage('snap:ui_constructions');
        if (hit && Array.isArray(hit.payload?.ui_constructions) && hit.payload.ui_constructions.some((n) => n.id === 'sess-cdp-1')) {
          break;
        }
        await new Promise((r) => setTimeout(r, 50));
      }
      const hitIds = Array.isArray(hit?.payload?.ui_constructions) ? hit.payload.ui_constructions.map((n) => String(n.id)) : null;
      return { ok: Boolean(hitIds?.includes('sess-cdp-1')), hitIds };
    `);
    assert.equal(cacheInfo.ok, true, `snap:ui_constructions must be cached in offlineCache: ${JSON.stringify(cacheInfo)}`);

    await ev(`window.__impWorkbench.setOnline(false);`);
    await cdp.send('Network.emulateNetworkConditions', { offline: true, latency: 0, downloadThroughput: 0, uploadThroughput: 0 });
    const beforeOffline = requests.length;
    try {
      const offRes = await ev<{
        stillOpen: boolean;
        btnDisabled: boolean;
        btnTitle: string | null;
        dispatchCode: string;
        noticeCode: string | null;
        gateOpen: boolean;
      }>(`
        const wb = window.__impWorkbench;
        const btn = document.querySelector('#imp-wb-construct [data-node-id="gate-ping"]');
        const info = wb.constructions.getSession('sess-cdp-1');
        const res = await wb.dispatcher.dispatch('act.ping_plugin', {}, { source: 'frame', target: btn, manifest: info.capabilities });
        btn.dispatchEvent(new CustomEvent('imp-action'));
        await new Promise((r) => setTimeout(r, 30));
        return {
          stillOpen: wb.constructions.isOpen(),
          btnDisabled: btn.getAttribute('data-wb-offline-disabled') === 'true',
          btnTitle: btn.getAttribute('title'),
          dispatchCode: res.ok ? 'OK' : res.code,
          noticeCode: document.querySelector('#imp-wb-construct [data-part="notice"]')?.getAttribute('data-last-error-code') ?? null,
          gateOpen: Boolean(document.getElementById('imp-wb-confirm-gate')?.open),
        };
      `);
      assert.equal(offRes.stillOpen, true);
      assert.equal(offRes.btnDisabled, true);
      assert.equal(offRes.btnTitle, 'Unavailable offline');
      assert.equal(offRes.dispatchCode, 'E_OFFLINE_ONE_WAY');
      assert.equal(offRes.noticeCode, 'E_OFFLINE_ONE_WAY');
      assert.equal(offRes.gateOpen, false);
      assert.equal(
        requests.slice(beforeOffline).filter((r) => r.method === 'POST' || r.pathname.includes('/api/plugins/widgets/') || r.pathname === '/api/commit').length,
        0,
        'offline one-way action must fire 0 network mutation requests',
      );
    } finally {
      await cdp.send('Network.emulateNetworkConditions', { offline: false, latency: 0, downloadThroughput: -1, uploadThroughput: -1 });
      await ev(`window.__impWorkbench.setOnline(true);`);
    }
    await waitFor(`window.__impWorkbench.state.sync.peek().phase === 'live'`, 'back online');

    // 2d. Seed 520 filler nodes (>500 cap), then full F5 reload and confirm sess-cdp-1 re-hydrates + stays reactive.
    for (let batch = 0; batch < 6; batch++) {
      const ops = [];
      for (let i = 0; i < 90; i++) {
        const idx = batch * 90 + i;
        ops.push({ PutNode: { id: `note-fill-${idx}`, tags: ['note'], body: { title: `Filler ${idx}` } } });
      }
      await dsCommit(baseUrl, ops, { clientOpId: `seed-fill-${batch}` });
    }
    const stateCheck = await dsRead<{ Nodes?: Array<{ id: string }> }>(baseUrl, {
      Nodes: { tags: ['ui_construction'], limit: 64 },
    });
    const stateUics = stateCheck.Nodes ?? [];
    assert.ok(stateUics.some((n) => n.id === 'sess-cdp-1'), 'Direct-Store ui_construction read retains sess-cdp-1 past >500 nodes');

    await ev(`window.__preReload = true;`);
    requests.length = 0;
    await cdp.send('Page.reload', { ignoreCache: false });
    await waitFor(
      `window.__preReload !== true
       && window.__impWorkbench?.state.sync.peek().phase === 'live'
       && document.getElementById('imp-wb-construct')?.getAttribute('data-session-id') === 'sess-cdp-1'
       && document.getElementById('imp-wb-construct')?.getAttribute('data-stage') === 'live'
       && document.querySelector('#imp-wb-construct [data-node-id="task-count"]')?.getAttribute('value') === '3'`,
      'F5 reload hydration past >500 nodes',
      20_000,
    );
    assert.equal(requests.filter((r) => r.pathname === '/api/state').length, 0, 'F5 reload must not fetch monolithic /api/state');
    const postReload = await ev<{ panels: number; errDismissed: boolean; taintDismissed: boolean; stateApplied: number }>(`
      const c = window.__impWorkbench.constructions;
      const stateApplied = await c.hydrateFromState();
      return {
        panels: document.querySelectorAll('#imp-wb-construct [role="tabpanel"]').length,
        errDismissed: Boolean(c.getSession('sess-cdp-err')?.dismissed),
        taintDismissed: Boolean(c.getSession('sess-cdp-taint')?.dismissed),
        stateApplied,
      };
    `);
    assert.equal(postReload.panels, 1, 'dismissed sessions remain hidden across F5');
    assert.equal(postReload.errDismissed, true);
    assert.equal(postReload.taintDismissed, true);
    assert.equal(postReload.stateApplied, 0, 'explicit /api/state ui_constructions hydration is idempotent');

    // ConfirmGate Store commit after F5 reload updates KPI 3 -> 2 reactively.
    await waitFor(`!document.querySelector('#imp-wb-construct [data-node-id="gate-untag"]')?.hasAttribute('disabled')`, 'gate-untag enabled');
    await trustedClick('#imp-wb-construct [data-node-id="gate-untag"]');
    await waitFor(`document.getElementById('imp-wb-confirm-gate')?.open === true && !document.querySelector('#imp-wb-confirm-gate [data-part="confirm"]')?.disabled`, 'confirm gate for untag');
    await trustedClick('#imp-wb-confirm-gate [data-part="confirm"]');
    await waitFor(gateClosedExpr, 'confirm gate for untag closed');
    await waitFor(
      `document.querySelector('#imp-wb-construct [data-node-id="task-count"]')?.getAttribute('value') === '2'`,
      'post-F5 reactive update 3 -> 2',
    );
  });

  it('3. verifies 0px overflow, >= 44px mobile touch targets, reduced motion, dismiss preserving .view.json, and 0 console/HTTP errors across 375x812, 443x862, and 1440x900', async () => {
    await ev(`window.__impWorkbench.constructions.selectSession('sess-cdp-1');`);
    await cdp.send('Emulation.setEmulatedMedia', {
      features: [{ name: 'prefers-reduced-motion', value: 'reduce' }],
    });
    for (const vp of [
      { width: 375, height: 812, mobile: true },
      { width: 443, height: 862, mobile: true },
      { width: 1440, height: 900, mobile: false },
    ]) {
      await setViewport(vp.width, vp.height, vp.mobile);
      for (const target of ['split', 'tab'] as const) {
        await ev(`window.__impWorkbench.constructions.setTarget('sess-cdp-1', ${JSON.stringify(target)}); await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));`);
        const m = await ev<{
          docOverflow: number;
          hostOverflow: number;
          bodyOverflow: number;
          hostRight: number;
          innerWidth: number;
          transitionDur: string;
          closeW: number;
          closeH: number;
          modeW: number;
          modeH: number;
          btnH: number;
        }>(`
          const de = document.documentElement;
          const host = document.getElementById('imp-wb-construct');
          const body = host.querySelector('[data-part="body"]');
          const closeR = host.querySelector('[data-part="close"]').getBoundingClientRect();
          const modeR = host.querySelector('[data-part="mode-toggle"]').getBoundingClientRect();
          const btnR = host.querySelector('[data-node-id="gate-ping"]').getBoundingClientRect();
          const hr = host.getBoundingClientRect();
          return {
            docOverflow: de.scrollWidth - de.clientWidth,
            hostOverflow: host.scrollWidth - host.clientWidth,
            bodyOverflow: body.scrollWidth - body.clientWidth,
            hostRight: hr.right,
            innerWidth: window.innerWidth,
            transitionDur: getComputedStyle(host).transitionDuration,
            closeW: closeR.width,
            closeH: closeR.height,
            modeW: modeR.width,
            modeH: modeR.height,
            btnH: btnR.height,
          };
        `);
        const label = `${vp.width}x${vp.height} (${target})`;
        assert.ok(m.docOverflow <= 0, `${label}: docOverflow=${m.docOverflow}`);
        assert.ok(m.hostOverflow <= 0, `${label}: hostOverflow=${m.hostOverflow}`);
        assert.ok(m.bodyOverflow <= 0, `${label}: bodyOverflow=${m.bodyOverflow}`);
        assert.ok(m.hostRight <= m.innerWidth + 0.5, `${label}: hostRight=${m.hostRight} > ${m.innerWidth}`);
        assert.equal(m.transitionDur, '0s', `${label}: expected instant transition under prefers-reduced-motion`);
        if (vp.mobile) {
          assert.ok(m.closeW >= 44 && m.closeH >= 44, `${label}: close target ${m.closeW}x${m.closeH} < 44px`);
          assert.ok(m.modeW >= 44 && m.modeH >= 44, `${label}: mode target ${m.modeW}x${m.modeH} < 44px`);
          assert.ok(m.btnH >= 44, `${label}: action button height ${m.btnH} < 44px`);
        }
      }
    }

    // Dismiss sess-cdp-1 via Escape from inside a split pane, reopen, then dismiss via close button;
    // verify persisted widgets/<id>.view.json remains intact on disk.
    await ev(`
      window.__impWorkbench.constructions.setTarget('sess-cdp-1', 'split');
      document.querySelector('#imp-wb-construct [data-node-id="gate-ping"]')?.focus();
    `);
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyDown', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await cdp.send('Input.dispatchKeyEvent', { type: 'keyUp', key: 'Escape', code: 'Escape', windowsVirtualKeyCode: 27 });
    await waitFor(`document.getElementById('imp-wb-construct')?.hidden === true`, 'Escape dismissed focused split pane');
    await ev(`window.__impWorkbench.constructions.reopen('sess-cdp-1');`);
    await waitFor(`document.getElementById('imp-wb-construct')?.hidden === false`, 'reopened sess-cdp-1');
    await trustedClick('#imp-wb-construct [data-part="close"]');
    await waitFor(`document.getElementById('imp-wb-construct')?.hidden === true`, 'dismissed sess-cdp-1');
    assert.equal(existsSync(savedWidgetPath), true, `dismiss must preserve ${savedWidgetPath}`);

    assert.deepEqual(pageErrors, [], `unexpected page errors: ${JSON.stringify(pageErrors)}`);
    assert.deepEqual(consoleErrors, [], `unexpected console errors: ${JSON.stringify(consoleErrors)}`);
    assert.deepEqual(httpErrors, [], `unexpected HTTP errors: ${JSON.stringify(httpErrors)}`);
  });

  it('4. pins <imp-section> headers in .imp-wb-construct-body with 0 bleed-through, live UiPatch re-measure, sticky=false opt-out, forced-colors & LTR/RTL across 1440/443/375', async () => {
    const mkLines = (pfx: string, count: number) =>
      Array.from({ length: count }, (_, i) => ({
        id: `${pfx}-${i}`,
        tag: 'imp-callout',
        props: { title: `${pfx} Item ${i}`, text: `Detailed content row ${i} for sticky scroll verification.` },
      }));
    const skelDoc = {
      schemaVersion: 1,
      id: 'sess-sticky-doc',
      capabilities: { capabilities: ['ui.read'] },
      root: {
        id: 'root',
        tag: 'imp-stack',
        children: [
          { id: 'sec-1', tag: 'imp-section', props: { title: 'Section One', open: true }, children: mkLines('s1', 8) },
          { id: 'sec-2', tag: 'imp-section', props: { title: 'Section Two', open: true }, children: mkLines('s2', 8) },
          { id: 'sec-off', tag: 'imp-section', props: { title: 'Unstuck Section', open: true, sticky: false }, children: mkLines('s3', 6) },
        ],
      },
    };
    const liveDoc = {
      ...skelDoc,
      root: {
        ...skelDoc.root,
        children: [
          ...skelDoc.root.children,
          // Trailing section must exceed the 1440x900 scroller height so its header can scroll past the top edge to stick.
          { id: 'sec-4', tag: 'imp-section', props: { title: 'Patched Section Four', open: true }, children: mkLines('s4', 16) },
        ],
      },
    };

    await ev(`
      const c = window.__impWorkbench.constructions;
      c.handleEvent({
        session_id: 'sess-cdp-sticky',
        stage: 'skeleton',
        title: 'Sticky Blueprint',
        status_text: 'Loading sections',
        target: 'split',
        updated_at: Date.now(),
        ui_document: ${JSON.stringify(skelDoc)},
        ui_patches: [],
      }, { seq: 9001 });
    `);
    await waitFor(
      `document.querySelector('#imp-wb-construct [data-session-id="sess-cdp-sticky"] imp-section[data-node-id="sec-1"] > [data-part="header"]') !== null`,
      'sticky construct skeleton mounted',
    );

    // Advance skeleton -> live with UiPatch adding sec-4.
    await ev(`
      const c = window.__impWorkbench.constructions;
      c.handleEvent({
        session_id: 'sess-cdp-sticky',
        stage: 'live',
        title: 'Sticky Blueprint',
        status_text: 'Ready',
        target: 'split',
        updated_at: Date.now() + 10,
        ui_document: ${JSON.stringify(liveDoc)},
        ui_patches: [
          { op: 'node.upsert', node: { id: 'sec-4', tag: 'imp-section', props: { title: 'Patched Section Four', open: true }, children: ${JSON.stringify(mkLines('s4', 16))} } },
          { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['sec-1', 'sec-2', 'sec-off', 'sec-4'] } },
          { op: 'doc.commit' },
        ],
      }, { seq: 9002 });
    `);
    await waitFor(
      `document.querySelector('#imp-wb-construct [data-session-id="sess-cdp-sticky"] imp-section[data-node-id="sec-4"][sticky] > [data-part="header"]') !== null`,
      'patched sec-4 upgraded and opted into sticky',
    );

    for (const [w, h, mobile, dir] of [
      [1440, 900, false, 'ltr'],
      [443, 862, true, 'ltr'],
      [375, 812, true, 'rtl'],
    ] as const) {
      await setViewport(w, h, mobile);
      await ev(`
        document.documentElement.dir = ${JSON.stringify(dir)};
        window.__impWorkbench.constructions.setTarget('sess-cdp-sticky', ${mobile ? `'tab'` : `'split'`});
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
      `);
      const probe = await ev<{
        sec1Sticky: boolean;
        sec4Sticky: boolean;
        secOffSticky: boolean;
        sec1Stuck: string;
        sec1Delta: number;
        sec1HitSelf: boolean;
        sec1TopEdgeHitSelf: boolean;
        sec1BgOpaque: boolean;
        sec2Pushed: boolean;
        sec2HitSelf: boolean;
        secOffMovedOff: boolean;
        sec4Stuck: string;
        focusUnclipped: boolean;
        bodyOverflow: number;
      }>(`
        const host = document.getElementById('imp-wb-construct');
        const body = host.querySelector('[data-part="body"]');
        const panel = host.querySelector('[data-session-id="sess-cdp-sticky"]');
        const s1 = panel.querySelector('imp-section[data-node-id="sec-1"]');
        const s2 = panel.querySelector('imp-section[data-node-id="sec-2"]');
        const sOff = panel.querySelector('imp-section[data-node-id="sec-off"]');
        const s4 = panel.querySelector('imp-section[data-node-id="sec-4"]');
        const h1 = s1.querySelector(':scope > [data-part="header"]');
        const h2 = s2.querySelector(':scope > [data-part="header"]');
        const hOff = sOff.querySelector(':scope > [data-part="header"]');
        const h4 = s4.querySelector(':scope > [data-part="header"]');
        const br = body.getBoundingClientRect();
        const midX = br.left + br.width / 2;

        // Scroll deep into sec-1 so h1 sticks cleanly at body top with 0 bleed-through.
        body.scrollTop = Math.max(80, Math.round(s1.offsetHeight * 0.45));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r1 = h1.getBoundingClientRect();
        const hit1 = document.elementFromPoint(midX, r1.top + r1.height / 2);
        const hit1Top = document.elementFromPoint(midX, br.top + 2);
        const bg1 = getComputedStyle(h1).backgroundColor;
        const sec1Stuck = h1.dataset.impStickyStuck || '';
        const sec1Delta = Math.abs(r1.top - br.top);

        // Focus trigger inside stuck h1 and verify :focus-visible outline is inset (not clipped).
        const trig1 = h1.querySelector('[data-part="trigger"]');
        trig1.focus({ preventScroll: true });
        const focusUnclipped = parseFloat(getComputedStyle(trig1).outlineOffset || '0') <= 0 && r1.top >= br.top - 1;

        // Scroll into sec-2 so h2 pushes h1 off and wins elementFromPoint.
        body.scrollTop = Math.round(s2.offsetTop + 90);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const r1After = h1.getBoundingClientRect();
        const r2 = h2.getBoundingClientRect();
        const hit2 = document.elementFromPoint(midX, r2.top + r2.height / 2);

        // Scroll past sticky=false sec-off and confirm its header scrolls off-screen.
        body.scrollTop = Math.round(sOff.offsetTop + 120);
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
        const rOff = hOff.getBoundingClientRect();

        // Scroll into patched sec-4 and confirm it sticks too.
        body.scrollTop = Math.min(body.scrollHeight - body.clientHeight, Math.round(s4.offsetTop + 80));
        await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));

        return {
          sec1Sticky: s1.hasAttribute('sticky'),
          sec4Sticky: s4.hasAttribute('sticky'),
          secOffSticky: sOff.hasAttribute('sticky'),
          sec1Stuck,
          sec1Delta,
          sec1HitSelf: Boolean(hit1 && h1.contains(hit1)),
          sec1TopEdgeHitSelf: Boolean(hit1Top && h1.contains(hit1Top)),
          sec1BgOpaque: Boolean(bg1 && bg1 !== 'transparent' && bg1 !== 'rgba(0, 0, 0, 0)'),
          sec2Pushed: r1After.bottom <= r2.top + 1.5,
          sec2HitSelf: Boolean(hit2 && h2.contains(hit2)),
          secOffMovedOff: rOff.bottom <= br.top + 1,
          sec4Stuck: h4.dataset.impStickyStuck || '',
          focusUnclipped,
          bodyOverflow: body.scrollWidth - body.clientWidth,
        };
      `);
      const tag = `${w}x${h}/${dir}`;
      assert.equal(probe.sec1Sticky, true, `${tag}: sec-1 opted into sticky`);
      assert.equal(probe.sec4Sticky, true, `${tag}: patched sec-4 opted into sticky`);
      assert.equal(probe.secOffSticky, false, `${tag}: sticky=false respected`);
      assert.equal(probe.sec1Stuck, 'true', `${tag}: sec-1 stuck`);
      assert.ok(probe.sec1Delta <= 2, `${tag}: sec-1 flush at scroller top (delta=${probe.sec1Delta}px)`);
      assert.equal(probe.sec1HitSelf, true, `${tag}: sec-1 header wins elementFromPoint`);
      assert.equal(probe.sec1TopEdgeHitSelf, true, `${tag}: 0 bleed-through above sec-1 stuck header`);
      assert.equal(probe.sec1BgOpaque, true, `${tag}: opaque sticky header surface`);
      assert.equal(probe.sec2Pushed, true, `${tag}: sec-2 pushes sec-1 off cleanly`);
      assert.equal(probe.sec2HitSelf, true, `${tag}: sec-2 header wins elementFromPoint`);
      assert.equal(probe.secOffMovedOff, true, `${tag}: sticky=false header scrolls off-screen`);
      assert.equal(probe.sec4Stuck, 'true', `${tag}: patched sec-4 sticks on scroll`);
      assert.equal(probe.focusUnclipped, true, `${tag}: stuck trigger focus ring unclipped`);
      assert.ok(probe.bodyOverflow <= 0, `${tag}: 0px horizontal overflow`);
    }

    // Verify forced-colors: active keeps opaque Canvas backing and visible CanvasText divider.
    await cdp.send('Emulation.setEmulatedMedia', { features: [{ name: 'forced-colors', value: 'active' }] });
    await ev(`
      document.documentElement.dir = 'ltr';
      const body = document.querySelector('#imp-wb-construct [data-part="body"]');
      body.scrollTop = 100;
      await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
    `);
    const fc = await ev<{ bg: string; borderW: number }>(`
      const h1 = document.querySelector('#imp-wb-construct [data-session-id="sess-cdp-sticky"] imp-section[data-node-id="sec-1"] > [data-part="header"]');
      const cs = getComputedStyle(h1);
      return { bg: cs.backgroundColor, borderW: parseFloat(cs.borderBottomWidth) || 0 };
    `);
    assert.ok(fc.bg && fc.bg !== 'rgba(0, 0, 0, 0)' && fc.bg !== 'transparent', `forced-colors opaque bg: ${fc.bg}`);
    assert.ok(fc.borderW >= 1, `forced-colors stuck divider visible: ${fc.borderW}px`);
    await cdp.send('Emulation.setEmulatedMedia', { features: [] });
    await ev(`window.__impWorkbench.constructions.dismiss('sess-cdp-sticky');`);

    assert.deepEqual(pageErrors, [], `unexpected page errors: ${JSON.stringify(pageErrors)}`);
    assert.deepEqual(consoleErrors, [], `unexpected console errors: ${JSON.stringify(consoleErrors)}`);
    assert.deepEqual(httpErrors, [], `unexpected HTTP errors: ${JSON.stringify(httpErrors)}`);
  });
});
