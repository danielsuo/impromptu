// Real-server CDP regression test verifying thread-reply commits, persisted
// IndexedDB legacy `reply_to` outbox canonicalization/retry, and single visible
// `Retry` control on failed message rows against live `store.commit.before`
// validation (`packages/swarm` `require_canonical_write_edge_kind`).

import assert from 'node:assert/strict';
import { type ChildProcess, spawn, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:net';
import { dirname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';
import { findChromeBin, resolveTmpParent } from '../../../../clients/web/tests/craft_tier_a.ts';
import { dsCommit, dsEnsureTables, dsRead, dsReadNode, storeV1Url } from '../../../../clients/web/tests/direct_store_seed.ts';
import { rmDirAsync, stopProcAndWait } from '../../../../clients/web/tests/static_plugin_harness.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '../../../..');
const CHROME = findChromeBin();
const IMP_BIN = [process.env['IMP_BIN'], resolve(REPO_ROOT, 'target/debug/imp'), resolve(REPO_ROOT, 'target/release/imp')]
  .find((p): p is string => Boolean(p && existsSync(p))) ?? null;
const REQUIRE = process.env['IMP_REQUIRE_CDP'] === '1';
const SKIP = !CHROME && !REQUIRE ? 'Chrome unavailable' : !IMP_BIN && !REQUIRE ? 'IMP_BIN unavailable' : false;
const CAPTURE_DIR = process.env['IMP_CAPTURE_DIR']?.trim() || '';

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
  on(method: string, fn: (params: Record<string, unknown>) => void): void;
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
  const subs = new Map<string, Array<(p: Record<string, unknown>) => void>>();
  ws.addEventListener('message', (ev) => {
    const m = JSON.parse(String(ev.data)) as {
      id?: number; method?: string; params?: Record<string, unknown>;
      result?: Record<string, unknown>; error?: { message?: string };
    };
    if (m.id !== undefined) {
      const p = pending.get(m.id);
      if (!p) return;
      pending.delete(m.id);
      if (m.error) p.rej(new Error(m.error.message ?? 'CDP error'));
      else p.res(m.result ?? {});
    } else if (m.method) {
      for (const fn of subs.get(m.method) ?? []) fn(m.params ?? {});
    }
  });
  return {
    send: (method, params) => new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res, rej });
      ws.send(JSON.stringify({ id, method, params }));
    }),
    on: (method, fn) => {
      const list = subs.get(method) ?? [];
      list.push(fn);
      subs.set(method, list);
    },
    close: () => ws.close(),
  };
}

interface StoreEdge { src: string; dst: string; kind: string }
interface StoreNode { id: string; body: Record<string, unknown> }

describe('real-server thread reply canonical replies_to edge & legacy outbox retry (CDP)', { skip: SKIP }, () => {
  let baseUrl = '';
  let srvTmp = '';
  let chrTmp = '';
  let stateSrv: ChildProcess | null = null;
  let srv: ChildProcess | null = null;
  let chr: ChildProcess | null = null;
  let cdp!: Cdp;
  const pageErrors: string[] = [];
  const consoleErrors: string[] = [];
  const httpErrors: string[] = [];
  const rootId = 'msg-reply-edge-root';

  const ev = async <T>(body: string): Promise<T> => {
    const out = await cdp.send('Runtime.evaluate', { expression: `(async()=>{${body}})()`, awaitPromise: true, returnByValue: true });
    const exc = out['exceptionDetails'] as { text?: string; exception?: { description?: string } } | undefined;
    if (exc) throw new Error(exc.exception?.description ?? exc.text ?? 'eval error');
    return (out['result'] as { value?: T } | undefined)?.value as T;
  };

  const waitFor = async <T>(label: string, fn: () => Promise<T>, timeoutMs = 10_000): Promise<NonNullable<T>> => {
    const dl = Date.now() + timeoutMs;
    let lastErr = '';
    while (Date.now() < dl) {
      try {
        const v = await fn();
        if (v) return v as NonNullable<T>;
        lastErr = '';
      } catch (err) {
        lastErr = err instanceof Error ? err.message : String(err);
      }
      await new Promise((r) => setTimeout(r, 60));
    }
    throw new Error(`${label}: timed out (${lastErr}) page=${JSON.stringify(pageErrors)} http=${JSON.stringify(httpErrors)}`);
  };

  const readEdges = async (dst: string, kind: string | null = null): Promise<StoreEdge[]> => {
    const data = await dsRead<{ Edges?: StoreEdge[] }>(baseUrl, { Edges: { src: null, dst, kind } });
    return data.Edges ?? [];
  };

  const readNode = async (id: string): Promise<StoreNode | null> =>
    (await dsReadNode(baseUrl, id)) as StoreNode | null;

  const capture = async (name: string): Promise<void> => {
    if (!CAPTURE_DIR) return;
    mkdirSync(CAPTURE_DIR, { recursive: true });
    const shot = await cdp.send('Page.captureScreenshot', { format: 'png' });
    writeFileSync(join(CAPTURE_DIR, name), Buffer.from(String(shot['data']), 'base64'));
  };

  const sendOmniboxReply = async (text: string): Promise<void> => {
    await ev(`
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      const input = om?.querySelector('[data-part="input"], textarea, input');
      const send = om?.querySelector('[data-part="send"]');
      if (!input || !send) throw new Error('omnibox input/send missing');
      input.focus();
      input.value = ${JSON.stringify(text)};
      input.dispatchEvent(new Event('input', { bubbles: true }));
      send.click();
    `);
  };

  const seedIdbOutbox = async (entries: readonly Record<string, unknown>[]): Promise<string> => ev<string>(`
    const dbs = await indexedDB.databases();
    const match = dbs.map((d) => d.name || '').find((n) => n.startsWith('imp-ui-v2:'));
    if (!match) throw new Error('imp-ui-v2 IDB not found: ' + JSON.stringify(dbs));
    const db = await new Promise((res, rej) => {
      const req = indexedDB.open(match);
      req.onsuccess = () => res(req.result);
      req.onerror = () => rej(req.error);
    });
    try {
      await new Promise((res, rej) => {
        const tx = db.transaction('outbox', 'readwrite');
        const st = tx.objectStore('outbox');
        st.clear();
        const list = ${JSON.stringify(entries)};
        list.forEach((entry, order) => st.put({ order, entry }));
        tx.oncomplete = () => res(undefined);
        tx.onerror = () => rej(tx.error);
      });
    } finally {
      db.close();
    }
    return match;
  `);

  const readIdbOutbox = async (dbName: string): Promise<Array<{ clientOpId: string; status: string }>> => ev(`
    const db = await new Promise((res, rej) => {
      const req = indexedDB.open(${JSON.stringify(dbName)});
      req.onsuccess = () => res(req.result);
      req.onerror = () => rej(req.error);
    });
    try {
      const rows = await new Promise((res, rej) => {
        const req = db.transaction('outbox', 'readonly').objectStore('outbox').getAll();
        req.onsuccess = () => res(req.result || []);
        req.onerror = () => rej(req.error);
      });
      return rows.map((r) => ({ clientOpId: r.entry?.clientOpId, status: r.entry?.status }));
    } finally {
      db.close();
    }
  `);

  // Let live in-flight outbox writes (e.g. quiet ui_read_markers) settle before
  // reloading/navigating so the next load does not emit a 404 /api/v1/ops/<id> probe.
  const drainLiveOutbox = async (label: string, destroy = false): Promise<void> => {
    await waitFor(label, () => ev<boolean>(`
      const wb = window.__impWorkbench;
      const st = wb?.state;
      if (!st) return ${destroy ? 'false' : 'true'};
      const ob = st.outbox?.peek?.();
      if (!Array.isArray(ob) || ob.length !== 0) return false;
      if (${destroy ? 'true' : 'false'}) wb.destroy?.();
      return true;
    `));
  };

  const gotoThread = async (): Promise<void> => {
    await drainLiveOutbox('live outbox drained before navigate');
    await cdp.send('Page.navigate', { url: `${baseUrl}/?thread=${rootId}&filter=unread` });
    await waitFor('thread pane ready & targeted', () => ev<boolean>(`
      const wb = window.__impWorkbench;
      const th = document.querySelector('[data-widget="swarm.thread"]');
      const om = document.querySelector('[data-widget="workbench.omnibox"] imp-omnibox');
      return Boolean(
        wb && th && om
        && th.textContent?.includes('Ready to launch the release workflow.')
        && wb.inspect?.().target?.kind === 'thread'
      );
    `), 15_000);
  };

  before(async () => {
    assert.ok(CHROME && IMP_BIN);
    const port = await allocPort();
    baseUrl = `http://127.0.0.1:${port}`;
    srvTmp = mkdtempSync(join(resolveTmpParent(), 'imp-reply-edge-s-'));
    for (const sub of ['data', 'home', 'xdg', 'state']) mkdirSync(join(srvTmp, sub), { recursive: true });
    const cfg = join(srvTmp, 'xdg', 'config.toml');
    writeFileSync(cfg, [
      '[store]',
      'schema_mode = "warn"',
      '',
      '[plugins]',
      `paths = [${JSON.stringify(join(REPO_ROOT, 'packages', 'swarm', 'plugin.toml'))}]`,
      '',
      '[plugins.swarm]',
      'grant_manifest = true',
      '',
      '[ui]',
      'developer_mode = true',
      'user_name = "tester"',
      'theme = "terminal-one-dark"',
      'color_scheme = "dark"',
      '',
    ].join('\n'), { mode: 0o600 });
    const env: NodeJS.ProcessEnv = { ...process.env };
    for (const k of Object.keys(env)) if (k.startsWith('IMP_STORE_') || k.startsWith('IMP_UI_')) delete env[k];
    Object.assign(env, {
      HOME: join(srvTmp, 'home'),
      XDG_CONFIG_HOME: join(srvTmp, 'xdg'),
      XDG_STATE_HOME: join(srvTmp, 'state'),
      PATH: `${dirname(IMP_BIN)}:${env['PATH'] ?? ''}`,
      IMP_REPO_ROOT: REPO_ROOT,
      IMP_UI_ASSETS_ROOT: REPO_ROOT,
    });
    // Colocated `store_http` skips solo-owner bootstrap on remote-RPC sockets;
    // seed the active solo owner before opening the DB via `imp serve state --listen`.
    const dbPath = join(srvTmp, 'data', 'store.db');
    const seed = spawnSync(
      IMP_BIN,
      ['state', '--config', cfg, '--state', dbPath, 'seed', '--owner', 'human:owner'],
      { cwd: REPO_ROOT, env, encoding: 'utf8' },
    );
    assert.equal(seed.status, 0, `imp state seed failed: ${seed.stdout}${seed.stderr}`);
    // Start a real `imp serve state --listen` daemon so `oop.swarm` registers its
    // live `store.commit.before` hook (standalone colocated `store_http` is passive).
    const sockPath = join(srvTmp, 'data', 'store.sock');
    let stateLog = '';
    stateSrv = spawn(IMP_BIN, ['serve', 'state', '--config', cfg, '--listen', sockPath], {
      cwd: REPO_ROOT, env, stdio: ['ignore', 'pipe', 'pipe'],
    });
    stateSrv.stdout?.on('data', (c: Buffer) => { stateLog += c.toString('utf8'); });
    stateSrv.stderr?.on('data', (c: Buffer) => { stateLog += c.toString('utf8'); });
    for (let i = 0; i < 120 && !existsSync(sockPath); i++) {
      if (stateSrv.exitCode !== null) throw new Error(`state server exited ${stateSrv.exitCode}: ${stateLog}`);
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.equal(existsSync(sockPath), true, `state socket did not appear: ${stateLog}`);
    let log = '';
    srv = spawn(IMP_BIN, ['serve', 'ui', '--config', cfg, '--state', dbPath, '--bind', '127.0.0.1', '--port', String(port), '--no-auth', '--no-hot-reload'], {
      cwd: REPO_ROOT, env: { ...env, IMP_STORE_SOCKET: sockPath }, stdio: ['ignore', 'pipe', 'pipe'],
    });
    srv.stdout?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    srv.stderr?.on('data', (c: Buffer) => { log += c.toString('utf8'); });
    let ready = false;
    for (let i = 0; i < 120 && !ready; i++) {
      if (srv.exitCode !== null) throw new Error(`server exited ${srv.exitCode}: ${log}`);
      try { ready = (await fetch(`${baseUrl}/readyz`)).ok; } catch { /* retry */ }
      if (!ready) await new Promise((r) => setTimeout(r, 100));
    }
    assert.equal(ready, true, `server did not become ready: ${log}`);
    // Colocated `store_http` skips `ensure_read_marker_table` on remote-RPC sockets;
    // ensure `ui_read_markers` (matching `packages/swarm/plugin.toml`) before UI boot.
    await dsEnsureTables(baseUrl, [{
      name: 'ui_read_markers',
      primary_key: 'id',
      versioned: true,
      columns: [
        { name: 'id', ty: 'Text', nullable: false },
        { name: 'principal', ty: 'Text', nullable: false },
        { name: 'scope_key', ty: 'Text', nullable: false },
        { name: 'last_read_seq', ty: 'Int', nullable: false },
      ],
      indexes: [{ name: 'idx_ui_read_markers_principal', columns: ['principal'] }],
    }]);

    const cPort = await allocPort();
    chrTmp = mkdtempSync(join(resolveTmpParent(), 'imp-reply-edge-c-'));
    chr = spawn(CHROME, ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', `--remote-debugging-port=${cPort}`, `--user-data-dir=${chrTmp}`, 'about:blank'], { stdio: 'ignore' });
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
    cdp.on('Network.responseReceived', (p) => {
      const r = p['response'] as { status?: number; url?: string } | undefined;
      if (!r?.status || r.status < 400) return;
      if (r.url?.includes('/favicon.ico')) return;
      const entry = `${r.status} ${r.url}`;
      httpErrors.push(entry);
      const reqId = p['requestId'];
      if (typeof reqId === 'string') {
        void cdp.send('Network.getResponseBody', { requestId: reqId }).then((b) => {
          const idx = httpErrors.indexOf(entry);
          if (idx >= 0 && typeof b['body'] === 'string') httpErrors[idx] = `${entry}: ${b['body'].slice(0, 200)}`;
        }).catch(() => undefined);
      }
    });
  });

  after(async () => {
    cdp?.close();
    for (const p of [chr, srv, stateSrv]) await stopProcAndWait(p);
    const sockPidFile = srvTmp ? join(srvTmp, 'data', 'store.db.sock.pid') : '';
    if (sockPidFile && existsSync(sockPidFile)) {
      const pid = Number(readFileSync(sockPidFile, 'utf8').trim());
      if (Number.isInteger(pid) && pid > 0) {
        try { process.kill(pid, 'SIGTERM'); } catch { /* already exited */ }
      }
    }
    await rmDirAsync(chrTmp);
    await rmDirAsync(srvTmp);
  });

  it('commits fresh thread replies and retries persisted legacy reply_to IDB outbox entries with a single Retry button', async () => {
    const now = Date.now();
    // Seed root + canonical agent reply.
    await dsCommit(
      baseUrl,
      [
        { PutNode: { id: rootId, tags: ['message', 'channel:main'], body: { author: 'human:tester', body: 'Ready to launch the release workflow.', channel: 'main', created_at: now - 60_000 } } },
        { PutNode: { id: 'msg-reply-edge-r1', tags: ['message', 'channel:main'], body: { author: 'agent:lead', body: 'Approved and queued for release.', channel: 'main', thread_id: rootId, reply_to: rootId, created_at: now - 30_000 } } },
        { PutEdge: { src: 'msg-reply-edge-r1', dst: `node:${rootId}`, kind: 'replies_to' } },
      ],
      { clientOpId: 'seed-reply-edge-1' },
    );

    // Confirm live `oop.swarm` before-commit hook actively vetoes retired `reply_to`.
    const vetoRes = await fetch(storeV1Url(baseUrl, 'commit'), {
      method: 'POST',
      headers: { Origin: baseUrl, 'content-type': 'application/json' },
      body: JSON.stringify({
        client_op_id: 'probe-legacy-veto',
        preconditions: [],
        ops: [
          { PutNode: { id: 'msg-probe-bad', tags: ['message'], body: { author: 'human:tester', body: 'bad', thread_id: rootId, reply_to: rootId, created_at: now - 10_000 } } },
          { PutEdge: { src: 'msg-probe-bad', dst: `node:${rootId}`, kind: 'reply_to' } },
        ],
      }),
    });
    assert.equal(vetoRes.status, 403);
    assert.match(await vetoRes.text(), /legacy edge kind 'reply_to' is retired/);

    // 1. Mobile 443x862: send a fresh thread reply from the omnibox.
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 443, height: 862, deviceScaleFactor: 2, mobile: true });
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: true, maxTouchPoints: 5 });
    await gotoThread();

    const mobileText = 'Fresh mobile thread reply sentinel';
    await sendOmniboxReply(mobileText);
    const afterMobile = await waitFor('fresh mobile reply committed with replies_to edge', async () => {
      const edges = await readEdges(`node:${rootId}`, 'replies_to');
      return edges.length >= 2 ? edges : null;
    });
    const mobileEdge = afterMobile.find((e) => e.src !== 'msg-reply-edge-r1')!;
    const mobileNode = await readNode(mobileEdge.src);
    assert.equal(mobileNode?.body['body'], mobileText);
    assert.equal(mobileNode?.body['reply_to'], rootId);
    assert.equal(mobileNode?.body['thread_id'], rootId);
    assert.deepEqual(await readEdges(`node:${rootId}`, 'reply_to'), []);
    await waitFor('mobile reply settled in DOM with no failed row', () => ev<boolean>(`
      const el = document.querySelector('[data-widget="swarm.thread"] [data-message-id="${mobileEdge.src}"]');
      return Boolean(el && el.dataset.status === 'sent' && !el.dataset.pending);
    `));

    // 2. Drain & dispose the live page state so background read-marker/retire saves cannot
    //    clobber IDB, then persist failed + unsent queued legacy `reply_to` entries and reload.
    await drainLiveOutbox('live outbox drained before IDB seed', true);
    const legacyFailedId = 'msg-legacy-idb-failed';
    const legacyFailedOp = '01a29fff-0000-7000-8000-000000000001';
    const legacyQueuedId = 'msg-legacy-idb-queued';
    const legacyQueuedOp = '01a29fff-0000-7000-8000-000000000002';
    const tLeg = Date.now();
    const dbName = await seedIdbOutbox([
      {
        clientOpId: legacyFailedOp,
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [{ NodeVersion: { id: legacyFailedId, expected: 0 } }],
        ops: [
          { PutNode: { id: legacyFailedId, tags: ['message'], body: { body: 'Ok land it and now what do I do?', author: 'human:tester', created_at: tLeg + 100, client_op_id: legacyFailedOp, thread_id: rootId, reply_to: rootId } } },
          { PutEdge: { src: legacyFailedId, dst: `node:${rootId}`, kind: 'reply_to' } },
          { EmitEvent: { kind: 'message', target: rootId, payload: { message_id: legacyFailedId, client_op_id: legacyFailedOp, reply_to: rootId } } },
        ],
        baseSnapshot: {},
        status: 'failed',
        attempts: 1,
        createdAt: tLeg + 100,
        mergePolicy: 'additive',
        error: { kind: 'vetoed', message: "commit vetoed by 'oop.swarm': plugin 'swarm' event/handle: rpc error -32600: legacy edge kind 'reply_to' is retired; use canonical 'replies_to'" },
        label: 'Ok land it and now what do I do?',
      },
      {
        clientOpId: legacyQueuedOp,
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [{ NodeVersion: { id: legacyQueuedId, expected: 0 } }],
        ops: [
          { PutNode: { id: legacyQueuedId, tags: ['message'], body: { body: 'Queued legacy reply sentinel', author: 'human:tester', created_at: tLeg + 200, client_op_id: legacyQueuedOp, thread_id: rootId, reply_to: rootId } } },
          { PutEdge: { src: legacyQueuedId, dst: `node:${rootId}`, kind: 'reply_to' } },
          { EmitEvent: { kind: 'message', target: rootId, payload: { message_id: legacyQueuedId, client_op_id: legacyQueuedOp, reply_to: rootId } } },
        ],
        baseSnapshot: {},
        status: 'queued',
        attempts: 0,
        createdAt: tLeg + 200,
        mergePolicy: 'additive',
        label: 'Queued legacy reply sentinel',
      },
    ]);

    await cdp.send('Page.reload', { ignoreCache: true });
    await waitFor('queued legacy entry drained as replies_to', async () => {
      const edges = await readEdges(`node:${rootId}`, 'replies_to');
      return edges.some((e) => e.src === legacyQueuedId);
    });
    const retryProbe = await waitFor('failed legacy row rendered', () => ev<{
      footerDisplay: string;
      footerHeight: number;
      visibleRetries: string[];
      overflowPx: number;
    } | null>(`
      const row = document.querySelector('[data-widget="swarm.thread"] [data-message-id="${legacyFailedId}"]');
      const qRow = document.querySelector('[data-widget="swarm.thread"] [data-message-id="${legacyQueuedId}"]');
      if (!row || row.dataset.status !== 'failed' || !qRow || qRow.dataset.status !== 'sent') return null;
      row.scrollIntoView({ block: 'nearest' });
      const foot = row.querySelector('.imp-message-footer');
      const fr = foot ? foot.getBoundingClientRect() : { height: 0 };
      const controls = [...row.querySelectorAll('button, imp-button')].filter((el) => {
        if (el.tagName === 'BUTTON' && el.closest('imp-button')) return false;
        const txt = (el.textContent || '').trim();
        if (txt !== 'Retry') return false;
        const r = el.getBoundingClientRect();
        const cs = getComputedStyle(el);
        return r.width > 0 && r.height > 0 && cs.visibility !== 'hidden';
      });
      return {
        footerDisplay: foot ? getComputedStyle(foot).display : 'missing',
        footerHeight: fr.height,
        visibleRetries: controls.map((el) => el.dataset.action || el.dataset.part || el.tagName),
        overflowPx: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    `));
    assert.equal(retryProbe.footerDisplay, 'none', 'duplicate <imp-message> footer must be hidden');
    assert.equal(retryProbe.footerHeight, 0);
    assert.deepEqual(retryProbe.visibleRetries, ['retry'], 'failed row must expose strictly one visible Retry control');
    assert.ok(retryProbe.overflowPx <= 0, `mobile failed-row overflow: ${retryProbe.overflowPx}px`);
    await capture('01_failed_single_retry_443x862.png');

    // Tap the single Retry button -> commits canonical `replies_to` and clears IDB outbox.
    await ev(`
      const btn = document.querySelector('[data-widget="swarm.thread"] [data-message-id="${legacyFailedId}"] [data-action="retry"]');
      if (!btn) throw new Error('Retry button missing');
      btn.click();
    `);
    await waitFor('retried legacy reply committed with replies_to', async () => {
      const edges = await readEdges(`node:${rootId}`, 'replies_to');
      return edges.some((e) => e.src === legacyFailedId);
    });
    const retriedNode = await readNode(legacyFailedId);
    assert.equal(retriedNode?.body['body'], 'Ok land it and now what do I do?');
    assert.equal(retriedNode?.body['reply_to'], rootId);
    await waitFor('IDB outbox cleared after retry', async () => {
      const rows = await readIdbOutbox(dbName);
      return rows.length === 0;
    });
    await waitFor('retried row settled as sent with 0 fail bars', () => ev<boolean>(`
      const th = document.querySelector('[data-widget="swarm.thread"]');
      const row = th?.querySelector('[data-message-id="${legacyFailedId}"]');
      return Boolean(row && row.dataset.status === 'sent' && th.querySelectorAll('.swarm-fail-bar').length === 0);
    `));
    await capture('02_retried_sent_443x862.png');

    // Reload to prove zero resurrection of the dismissed legacy failed slot.
    await drainLiveOutbox('live outbox drained before reload');
    await cdp.send('Page.reload', { ignoreCache: true });
    await waitFor('thread reloaded cleanly after retry', () => ev<boolean>(`
      const th = document.querySelector('[data-widget="swarm.thread"]');
      const rows = th ? [...th.querySelectorAll('[data-message-id="${legacyFailedId}"]')] : [];
      return rows.length === 1 && rows[0].dataset.status === 'sent' && th.querySelectorAll('.swarm-fail-bar').length === 0;
    `));
    await waitFor('IDB outbox remains empty after reload', async () => {
      const rows = await readIdbOutbox(dbName);
      assert.equal(rows.some((r) => r.clientOpId === legacyFailedOp || r.clientOpId === legacyQueuedOp), false);
      if (rows.length > 0) {
        const sync = await ev('return { sync: window.__impWorkbench?.state?.sync?.peek?.(), ob: window.__impWorkbench?.state?.outbox?.peek?.() };');
        throw new Error(`rows=${JSON.stringify(rows)} state=${JSON.stringify(sync).slice(0, 400)}`);
      }
      return true;
    });

    // 3. Desktop 1440x900: send a fresh thread reply and verify 0 overflow.
    await cdp.send('Emulation.setTouchEmulationEnabled', { enabled: false });
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await gotoThread();
    const desktopText = 'Fresh desktop thread reply sentinel';
    await sendOmniboxReply(desktopText);
    const afterDesktop = await waitFor('desktop reply committed with replies_to', async () => {
      const edges = await readEdges(`node:${rootId}`, 'replies_to');
      return edges.length >= 5 ? edges : null;
    });
    const known = new Set(['msg-reply-edge-r1', mobileEdge.src, legacyFailedId, legacyQueuedId]);
    const desktopEdge = afterDesktop.find((e) => !known.has(e.src))!;
    await waitFor('desktop reply settled in DOM', () => ev<boolean>(`
      const el = document.querySelector('[data-widget="swarm.thread"] [data-message-id="${desktopEdge.src}"]');
      return Boolean(el && el.dataset.status === 'sent' && !el.dataset.pending);
    `));
    const desktopOverflow = await ev<number>(`return document.documentElement.scrollWidth - document.documentElement.clientWidth;`);
    assert.ok(desktopOverflow <= 0, `desktop overflow: ${desktopOverflow}px`);
    await capture('03_thread_reply_1440x900.png');

    assert.deepEqual(await readEdges(`node:${rootId}`, 'reply_to'), []);
    assert.deepEqual(pageErrors, []);
    assert.deepEqual(consoleErrors, []);
    assert.deepEqual(httpErrors, []);
  });
});
