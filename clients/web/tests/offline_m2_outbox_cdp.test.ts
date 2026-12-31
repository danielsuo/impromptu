// Real headless Chrome CDP end-to-end test for Offline M2.3-M2.5 (specs/offline.md).
// Exercises real IndexedDB, WebCrypto SHA-256, Web Locks, CacheStorage, compiled plugin dist/ bundles,
// and a real Page.reload across Workbench, Swarm, and Tasks mutations + staged blobs.

import assert from 'node:assert/strict';
import { type ChildProcess, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { type IncomingMessage, createServer } from 'node:http';
import { dirname, extname, join, resolve } from 'node:path';
import { after, before, describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import { findChromeBin, resolveTmpParent, stopChromeAndCleanProfile } from './craft_tier_a.ts';

const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..', '..');
const REQUIRE_CDP = process.env['IMP_REQUIRE_CDP'] === '1';
const CHROME = findChromeBin();
const MIME: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
};

function resolveAsset(urlPath: string): string | null {
  const clean = urlPath.split('?')[0] ?? '/';
  if (clean.startsWith('/core/host/')) return resolve(REPO_ROOT, 'clients/web/core/host/dist', `${clean.slice(11).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/transports/')) return resolve(REPO_ROOT, 'clients/web/core/transports/dist', `${clean.slice(17).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/webmcp/')) return resolve(REPO_ROOT, 'clients/web/core/webmcp/dist', `${clean.slice(13).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/core/')) return resolve(REPO_ROOT, 'clients/web/core/dist', `${clean.slice(6).replace(/\.js$/, '')}.js`);
  if (clean.startsWith('/components/')) {
    const rest = clean.slice(12);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'clients/web/components', rest) : resolve(REPO_ROOT, 'clients/web/components/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/theme/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'clients/web/theme', rest) : resolve(REPO_ROOT, 'clients/web/theme/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/workbench/')) {
    const rest = clean.slice(11);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/workbench/ui', rest) : resolve(REPO_ROOT, 'packages/workbench/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/swarm/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/swarm/ui/dist', rest) : resolve(REPO_ROOT, 'packages/swarm/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  if (clean.startsWith('/tasks/')) {
    const rest = clean.slice(7);
    return rest.endsWith('.css') ? resolve(REPO_ROOT, 'packages/tasks/ui', rest) : resolve(REPO_ROOT, 'packages/tasks/ui/dist', `${rest.replace(/\.js$/, '')}.js`);
  }
  return null;
}

async function readRaw(req: IncomingMessage): Promise<Buffer> {
  const chunks: Buffer[] = [];
  for await (const c of req) chunks.push(Buffer.isBuffer(c) ? c : Buffer.from(c));
  return Buffer.concat(chunks);
}

const HTML = `<!doctype html><html lang="en"><head>
<meta charset="utf-8" />
<script type="importmap">{"imports":{"@imp/core/":"/core/","@imp/components/":"/components/","@imp/theme":"/theme/index.js","@imp/theme/":"/theme/"}}</script>
</head><body><div id="board"></div><div id="detail"></div><script type="module">
import * as idbMod from '/core/idb.js';
import * as stateMod from '/core/state.js';
import * as memMod from '/core/transports/memory.js';
import * as reactive from '/core/reactive.js';
import * as clientMod from '/core/host/client.js';
import * as widgetsMod from '/core/widgets.js';
import * as wbIndex from '/workbench/index.js';
import * as wbOmnibox from '/workbench/omnibox.js';
import * as wbFeedback from '/workbench/feedback.js';
import * as swarm from '/swarm/index.js';
import * as swarmBus from '/swarm/bus.js';
import * as swarmRx from '/swarm/reactions.js';
import * as tasks from '/tasks/index.js';
const wb = { ...wbIndex, ...wbOmnibox };
window.__m2 = { idbMod, stateMod, memMod, reactive, clientMod, widgetsMod, wb, wbFeedback, swarm, swarmBus, swarmRx, tasks };
</script></body></html>`;

describe('Offline M2.3–M2.5 real IndexedDB + reload CDP', { skip: !CHROME && !REQUIRE_CDP ? 'Chrome missing' : false }, () => {
  let server: ReturnType<typeof createServer> | null = null;
  let chrome: ChildProcess | null = null;
  let ws: WebSocket | null = null;
  let userDataDir = '';
  let origin = '';
  let seq = 0;
  const pending = new Map<number, { res: (v: unknown) => void; rej: (e: Error) => void }>();
  const errors: string[] = [];
  const serverLog: string[] = [];
  const feedbackBodies: Record<string, unknown>[] = [];
  const readMarkers: Array<{ pk: unknown; seq: unknown; silent: unknown }> = [];

  const send = <T = Record<string, unknown>>(method: string, params?: Record<string, unknown>): Promise<T> =>
    new Promise((res, rej) => {
      const id = ++seq;
      pending.set(id, { res: res as (v: unknown) => void, rej });
      ws!.send(JSON.stringify({ id, method, params }));
    });

  const evalJs = async <T>(expression: string): Promise<T> => {
    const r = await send<{ result: { value?: T }; exceptionDetails?: { text?: string; exception?: { description?: string } } }>(
      'Runtime.evaluate',
      { expression, returnByValue: true, awaitPromise: true },
    );
    if (r.exceptionDetails) {
      throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text ?? 'CDP eval error');
    }
    return r.result.value as T;
  };

  const waitReady = async (): Promise<void> => {
    for (let i = 0; i < 100; i++) {
      const ok = await evalJs<boolean>('Boolean(window.__m2)').catch(() => false);
      if (ok) return;
      await new Promise((r) => setTimeout(r, 50));
    }
    assert.fail(`timed out waiting for window.__m2 (errors: ${errors.join('; ')})`);
  };

  before(async () => {
    assert.ok(CHROME, 'Chrome binary required when IMP_REQUIRE_CDP=1');
    server = createServer(async (req, res) => {
      const u = new URL(req.url ?? '/', 'http://127.0.0.1');
      const path = u.pathname;
      const method = (req.method ?? 'GET').toUpperCase();
      const json = (code: number, body: unknown) => {
        res.writeHead(code, { 'content-type': MIME['.json'], 'cache-control': 'no-store' });
        res.end(JSON.stringify(body));
      };
      if (path === '/') {
        res.writeHead(200, { 'content-type': MIME['.html'], 'cache-control': 'no-store' });
        res.end(HTML);
        return;
      }
      if (path === '/api/blobs' && method === 'POST') {
        const raw = await readRaw(req);
        const id = createHash('sha256').update(raw).digest('hex');
        serverLog.push(`blob:${id}`);
        return json(201, {
          ok: true,
          id,
          filename: u.searchParams.get('filename') ?? 'file',
          mime: req.headers['content-type'] ?? 'application/octet-stream',
          size_bytes: raw.byteLength,
        });
      }
      if (path === '/api/reply' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        serverLog.push(`reply:${String(body['client_op_id'])}`);
        return json(200, { ok: true, id: `msg-${String(body['client_op_id'])}`, client_op_id: body['client_op_id'] });
      }
      if (path === '/api/feedback' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        feedbackBodies.push(body);
        serverLog.push(`feedback:${String(body['client_op_id'])}`);
        return json(201, { ok: true, id: 'fb-1', client_op_id: body['client_op_id'] });
      }
      if (path === '/api/channels' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        const name = String(body['name']);
        serverLog.push(`channel:${name}`);
        return json(201, {
          ok: true,
          channel: { id: name, label: name, description: body['description'] ?? '', source: 'user', editable: true, version: 1, created_at: 1, updated_at: 1 },
        });
      }
      if (path === '/api/test-commit' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as {
          clientOpId: string;
          ops: Array<Record<string, Record<string, unknown>>>;
        };
        const op0 = body.ops[0] ?? {};
        if (op0['PutNode']) serverLog.push(`msg:${String(op0['PutNode']['id'])}`);
        else if (op0['TablePut']?.['table'] === 'message_reactions') {
          const vals = op0['TablePut']['values'] as Record<string, unknown>;
          serverLog.push(`rx:${String(vals['reaction_key'])}`);
        } else if (op0['TablePut']?.['table'] === 'ui_read_markers') {
          const vals = op0['TablePut']['values'] as Record<string, unknown>;
          readMarkers.push({ pk: op0['TablePut']['pk'], seq: vals['last_read_seq'], silent: op0['TablePut']['silent'] });
          serverLog.push(`read:${String(vals['scope_key'])}:${String(vals['last_read_seq'])}`);
        }
        return json(200, { ok: true });
      }
      if (path === '/api/tasks' && method === 'POST') {
        const body = JSON.parse((await readRaw(req)).toString('utf8')) as Record<string, unknown>;
        serverLog.push(`task.create:${String(body['id'])}`);
        return json(201, { ok: true, task: { id: body['id'] } });
      }
      if (path === '/api/tasks/t-cas' && method === 'PATCH') {
        serverLog.push('task.update:t-cas');
        return json(409, { ok: false, code: 'E_CAS_CONFLICT', error: 'CAS version conflict: expected 2, got 6' });
      }
      if (path === '/api/tasks/t-cyc/link' && method === 'POST') {
        serverLog.push('task.link:t-cyc');
        return json(409, { ok: false, error: 'subtask_of/depends_on cycle detected' });
      }
      if (path === '/api/tasks/t-ok/decide' && method === 'POST') {
        serverLog.push('task.decide:t-ok');
        return json(200, { ok: true });
      }
      if (path === '/api/tasks/proposals/prop-1/resolve' && method === 'POST') {
        serverLog.push('task.prop:prop-1');
        return json(200, { ok: true });
      }
      if ((path === '/api/tasks/t-cas' || path === '/api/tasks/t-cyc') && method === 'GET') {
        const id = path.slice('/api/tasks/'.length);
        return json(200, {
          ok: true,
          store_id: 'default',
          task: { id, title: id, status: 'todo', priority: 2, tags: ['task', 'status:todo'], version: id === 't-cas' ? 6 : 1, updated_at: 10 },
          ancestors: [], children: [], origins: [], prerequisites: [], readiness: { ready: true, unblocks_count: 0 }, timeline: [],
        });
      }
      const fsPath = resolveAsset(path);
      if (!fsPath || !existsSync(fsPath)) {
        res.writeHead(404);
        res.end(`not found: ${path}`);
        return;
      }
      res.writeHead(200, { 'content-type': MIME[extname(fsPath)] ?? 'application/octet-stream' });
      res.end(readFileSync(fsPath));
    });
    await new Promise<void>((res) => server!.listen(0, '127.0.0.1', () => res()));
    const addr = server.address();
    assert.ok(addr && typeof addr === 'object');
    origin = `http://127.0.0.1:${addr.port}`;
    userDataDir = mkdtempSync(join(resolveTmpParent(), 'imp-offline-m2-cdp-'));
    chrome = spawn(
      CHROME,
      ['--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage', '--remote-debugging-port=0', `--user-data-dir=${userDataDir}`, 'about:blank'],
      { stdio: ['ignore', 'pipe', 'pipe'] },
    );
    const port = await new Promise<number>((res, rej) => {
      const t = setTimeout(() => rej(new Error('Chrome DevTools timeout')), 15_000);
      let buf = '';
      chrome!.stderr?.on('data', (c: Buffer) => {
        buf += c.toString('utf8');
        const m = buf.match(/DevTools listening on ws:\/\/127\.0\.0\.1:(\d+)\//);
        if (m) { clearTimeout(t); res(Number(m[1])); }
      });
    });
    const pages = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as Array<{ type: string; webSocketDebuggerUrl: string }>;
    ws = new WebSocket((pages.find((p) => p.type === 'page') ?? pages[0])!.webSocketDebuggerUrl);
    await new Promise<void>((res, rej) => {
      ws!.addEventListener('open', () => res(), { once: true });
      ws!.addEventListener('error', (e) => rej(new Error(String(e))), { once: true });
    });
    ws.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        id?: number; result?: unknown; error?: { message: string }; method?: string; params?: Record<string, unknown>;
      };
      if (msg.id !== undefined) {
        const p = pending.get(msg.id);
        pending.delete(msg.id);
        if (msg.error) p?.rej(new Error(msg.error.message));
        else p?.res(msg.result);
      } else if (msg.method === 'Runtime.exceptionThrown') {
        errors.push(`page: ${JSON.stringify(msg.params?.['exceptionDetails'])}`);
      } else if (msg.method === 'Runtime.consoleAPICalled' && msg.params?.['type'] === 'error') {
        errors.push(`console: ${JSON.stringify(msg.params?.['args'])}`);
      }
    });
    await send('Page.enable');
    await send('Runtime.enable');
  });

  after(async () => {
    ws?.close();
    server?.close();
    await stopChromeAndCleanProfile(chrome, userDataDir);
  });

  it('migrates legacy DB, persists all M2.3-M2.5 mutations & staged blobs across Page.reload, and drains causally', async () => {
    await send('Page.navigate', { url: origin });
    await waitReady();

    const pre = await evalJs<{
      legacyDbGone: boolean;
      legacyCacheGone: boolean;
      attId: string;
      cancelledBlobGone: boolean;
      fbBlobId: string;
      fbDataUrl: string;
      fbHasBase64InOutbox: boolean;
      parentTaskId: string;
      childTaskId: string;
      visiblePending: number;
      totalPending: number;
      detailOfflineKind: string;
      detailOfflineTitle: string;
      boardShowsQueued: boolean;
    }>(`(async () => {
      const { idbMod, stateMod, memMod, reactive, widgetsMod, wb, wbFeedback, swarm, swarmBus, swarmRx, tasks } = window.__m2;
      // Seed legacy impromptu-workbench-v1 + imp-sw-v1 cache.
      await new Promise((ok, no) => {
        const req = indexedDB.open('impromptu-workbench-v1', 1);
        req.onupgradeneeded = () => req.result.createObjectStore('kv');
        req.onsuccess = () => {
          const db = req.result;
          const tx = db.transaction('kv', 'readwrite');
          tx.objectStore('kv').put({ omni: { text: 'migrated draft', attachments: [], updatedMs: 10 } }, 'workbench.drafts');
          tx.objectStore('kv').put([{ clientOpId: 'legacy-op-1', target: { kind: 'omni' }, body: 'legacy hello', mentions: [], attachments: [], status: 'queued', createdMs: 100 }], 'workbench.outbox');
          tx.oncomplete = () => { db.close(); ok(); };
          tx.onerror = () => no(tx.error);
        };
        req.onerror = () => no(req.error);
      });
      await caches.open('imp-sw-v1:ver:stale');

      const instanceId = 'inst_cdp_m2';
      const principalHash = wb.computePrincipalHash('alice', false);
      const ac = new AbortController();
      const idb = idbMod.createIdbStorage({ instanceId, principalHash, storeId: 'default', indexedDB, signal: ac.signal });
      const cache = wb.createOfflineCache({ idb, isOnline: () => false });
      const storage = wb.createWorkbenchIdbStateStorage({
        idb, indexedDB, caches, offlineCache: cache, storeId: 'default',
        allowLegacyMigration: true, legacySweepDelayMs: 0, getActiveViewId: () => 'chat',
      });
      const tr = memMod.createMemoryTransport();
      tr.setFaults({ offline: true });
      const state = stateMod.createState({
        storeId: 'default', instanceId, principalHash, transport: tr, storage,
        locks: idbMod.createLeaderLock({ locks: navigator.locks, storage: localStorage }),
        retryBaseMs: 15,
      });
      await state.ready;
      for (let i = 0; i < 40 && state.sync.peek().phase !== 'offline'; i++) await new Promise((r) => setTimeout(r, 10));

      const dbNames = (await indexedDB.databases()).map((d) => d.name);
      const cacheKeys = await caches.keys();

      // Persist a new draft alongside the migrated omni draft.
      const dp = wb.createBrowserDraftPersistence({ cache, instanceId, principalHash, storeId: 'default', ready: state.ready });
      const drafts = wb.createDraftStore(dp);
      drafts.set('thread:msg-m1', { text: 'unsent note', attachments: [], updatedMs: 20 });
      drafts.dispose();
      await dp.loadAsync();

      // Stage PNG attachment + cancel a second staged attachment.
      const att = await wb.stageDraftAttachment({
        state, cache, draftKey: 'omni',
        file: new File([new Uint8Array([137, 80, 78, 71, 10, 20, 30])], 'pic.png', { type: 'image/png' }),
      });
      const drop = await wb.stageDraftAttachment({
        state, cache, draftKey: 'omni',
        file: new File([new Uint8Array([7, 7, 7])], 'drop.png', { type: 'image/png' }),
      });
      const memDrafts = wb.createDraftStore({ loadSync: () => ({}), save: () => {} });
      await wb.removeStagedDraftAttachment(state, cache, memDrafts, 'omni', drop.blobId);
      const cancelledBlobGone = (await cache.getBlob(drop.blobId)) === null;

      // Offline channel create + message with staged PNG + reply.
      const offChApi = swarm.wrapChannelsApiWithOutbox(
        swarm.createChannelsApiClient({ fetchFn: async () => { throw new TypeError('offline'); } }),
        state,
        swarm.channelRecordToNode,
      );
      await offChApi.createChannel({ name: 'field-ops', description: 'offline' });
      const bus = swarmBus.acquireSwarmBus(document, ac.signal);
      await swarmBus.enqueueSwarmMessage(state, bus, {
        text: 'From airplane mode', channel: 'field-ops', clientOpId: 'm1', author: 'human:alice', attachments: [att],
      });
      await wb.releaseDraftAttachmentPins(cache, memDrafts, 'omni', [att]);
      await swarmBus.enqueueSwarmMessage(state, bus, {
        text: 'Reply offline', channel: 'field-ops', replyTo: 'msg-m1', clientOpId: 'm2', author: 'human:alice',
      });

      // Reactions: ON/OFF annihilated, 🚀 kept.
      const guarded = widgetsMod.wrapCapabilityState(state, () => swarm.SWARM_FEED_MANIFEST.capabilities, 'widget:swarm.feed');
      const rx = swarmRx.createSwarmReactionsController({ host: document.body, state: guarded, getSelfId: () => 'alice', signal: ac.signal });
      await rx.toggle('msg-m1', '👍');
      await rx.toggle('msg-m1', '👍');
      await rx.toggle('msg-m1', '🚀');

      // Feedback with pinned screenshot.
      const fbDataUrl = 'data:image/png;base64,iVBORw0KGgo=';
      const fbEntry = await wbFeedback.enqueueFeedbackSubmit({
        state, cache,
        req: { clientOpId: 'fb-1', title: 'CDP feedback', body: 'ok', images: [{ name: 'vp.png', data_url: fbDataUrl }], context: null },
      });

      // Monotonic quiet read marker.
      await swarm.enqueueReadMarker(state, { principal: 'alice', scopeKey: 'main', lastReadSeq: 5 });
      await swarm.enqueueReadMarker(state, { principal: 'alice', scopeKey: 'main', lastReadSeq: 19 });
      await swarm.enqueueReadMarker(state, { principal: 'alice', scopeKey: 'main', lastReadSeq: 9 });

      // Tasks: parent + child + decide + proposal_resolve + CAS + cycle.
      const offClient = { fetch: async () => { throw new TypeError('offline'); } };
      const parent = await tasks.submitTaskCreate({ client: offClient, outbox: state, input: { title: 'CDP Parent', origin_message_id: 'msg-m1' } });
      const child = await tasks.submitTaskCreate({ client: offClient, outbox: state, input: { title: 'CDP Child', parent_id: parent.taskId } });
      await tasks.submitTaskUpdate({ client: offClient, outbox: state, taskId: 't-cas', input: { expected_version: 2, status: 'done' } });
      await tasks.submitTaskUpdate({ client: offClient, outbox: state, taskId: 't-cyc', input: { expected_version: 1, add_depends_on: ['t-x'] } });
      await tasks.submitTaskDecide({ client: offClient, outbox: state, taskId: 't-ok', input: { action: 'resolve', decision_id: 'd1', answer: 'Yes', expected_version: 3 } });
      await tasks.submitTaskProposalResolve({ client: offClient, outbox: state, proposalId: 'prop-1', input: { action: 'accept', expected_version: 1 } });

      // Mount real tasks.board (queued overlay) & tasks.detail (uncached offline state card).
      const mkCtx = (params) => ({
        paneId: 'p',
        params: { get value() { return params; }, peek: () => params, subscribe: () => () => {} },
        state: { sync: state.sync },
        theme: reactive.signal({ id: 'dark', scheme: 'dark', contrast: 'normal', density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false }),
        signal: ac.signal,
        dispatch: async () => undefined,
      });
      tasks.mountTasksBoard(document.getElementById('board'), mkCtx({ tab: 'pipeline' }), { client: offClient, state, offlineCache: cache });
      tasks.mountTasksDetail(document.getElementById('detail'), mkCtx({ task: 't-uncached' }), { client: offClient, state, offlineCache: cache });
      const mountDl = Date.now() + 5000;
      while (Date.now() < mountDl) {
        const c = document.querySelector('#detail imp-state-card');
        const bt = document.getElementById('board').textContent || '';
        if (c?.kind === 'offline' && bt.includes('CDP Parent') && bt.includes('Queued')) break;
        await new Promise((r) => setTimeout(r, 20));
      }
      const dCard = document.querySelector('#detail imp-state-card');
      const boardText = document.getElementById('board').textContent || '';
      const sync = state.sync.peek();
      const out = {
        legacyDbGone: !dbNames.includes('impromptu-workbench-v1'),
        legacyCacheGone: !cacheKeys.includes('imp-sw-v1:ver:stale'),
        attId: att.blobId,
        cancelledBlobGone,
        fbBlobId: fbEntry.blobRefs[0],
        fbDataUrl,
        fbHasBase64InOutbox: JSON.stringify(fbEntry).includes('data:image/png'),
        parentTaskId: parent.taskId,
        childTaskId: child.taskId,
        visiblePending: sync.visiblePendingCount,
        totalPending: sync.pendingCount,
        detailOfflineKind: dCard?.kind ?? '',
        detailOfflineTitle: dCard?.title ?? '',
        boardShowsQueued: boardText.includes('CDP Parent') && boardText.includes('Queued'),
      };
      memDrafts.dispose();
      ac.abort();
      state.dispose();
      return out;
    })()`);

    assert.equal(pre.legacyDbGone, true);
    assert.equal(pre.legacyCacheGone, true);
    assert.equal(pre.cancelledBlobGone, true);
    assert.equal(pre.fbHasBase64InOutbox, false);
    assert.equal(pre.totalPending - pre.visiblePending, 2, 'quiet blob.upload and read marker excluded from visiblePendingCount');
    assert.equal(pre.detailOfflineKind, 'offline');
    assert.equal(pre.detailOfflineTitle, 'Task not available offline');
    assert.equal(pre.boardShowsQueued, true);
    assert.equal(serverLog.length, 0, 'zero network mutations sent while offline');

    // Real full page reload!
    await send('Page.reload', { ignoreCache: true });
    await new Promise((r) => setTimeout(r, 100));
    await waitReady();

    const post = await evalJs<{
      draftOmni: string;
      draftThread: string;
      attBlob: { state: string; pinned: number; pinRefs: string[] } | null;
      fbBlobGone: boolean;
      conflicts: Array<{ id: string; status: string; version: number; reason: string }>;
      usesWebLocks: boolean;
    }>(`(async () => {
      const { idbMod, stateMod, memMod, clientMod, wb, wbFeedback, swarm, tasks } = window.__m2;
      const instanceId = 'inst_cdp_m2';
      const principalHash = wb.computePrincipalHash('alice', false);
      const ac = new AbortController();
      const idb = idbMod.createIdbStorage({ instanceId, principalHash, storeId: 'default', indexedDB, signal: ac.signal });
      const client = clientMod.createImpClient({ fetch: window.fetch.bind(window) });
      const cache = wb.createOfflineCache({ idb, client, isOnline: () => true });
      const storage = wb.createWorkbenchIdbStateStorage({
        idb, indexedDB, caches, offlineCache: cache, storeId: 'default',
        allowLegacyMigration: true, legacySweepDelayMs: 0, getActiveViewId: () => 'chat',
      });
      const base = memMod.createMemoryTransport();
      const tr = {
        connect: (c, cb, sig) => base.connect(c, cb, sig),
        read: (sid, q, sig) => base.read(sid, q, sig),
        async commit(req, sig) {
          const r = await fetch('/api/test-commit', {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ clientOpId: req.clientOpId, ops: req.ops }),
            signal: sig,
          });
          if (!r.ok) return { ok: false, kind: 'backend', message: 'http ' + r.status, sent: true };
          return base.commit(req, sig);
        },
        probeOp: async () => ({ status: 'not_found' }),
      };
      const lock = idbMod.createLeaderLock({ locks: navigator.locks, storage: localStorage });
      const state = stateMod.createState({
        storeId: 'default', instanceId, principalHash, transport: tr, storage,
        locks: lock, retryBaseMs: 15,
      });
      const backend = wb.createHttpWorkbenchBackend(window.fetch.bind(window));
      state.registerActionExecutor(wb.ACTION_BLOB_UPLOAD, wb.createBlobUploadExecutor({
        uploadBlob: (f) => backend.uploadBlob(f),
        getLastSeq: () => state.sync.peek().lastSeq,
      }), ac.signal);
      state.registerActionExecutor(wb.ACTION_REPLY_SEND, wb.createReplySendExecutor({
        commit: (rec) => backend.commitReply(rec),
        getLastSeq: () => state.sync.peek().lastSeq,
      }), ac.signal);
      state.registerActionExecutor(wb.ACTION_FEEDBACK_SUBMIT, wbFeedback.createFeedbackSubmitExecutor({
        submit: (req) => backend.submitFeedback(req),
        getLastSeq: () => state.sync.peek().lastSeq,
      }), ac.signal);
      swarm.registerChannelOutboxExecutors({
        state, api: swarm.createChannelsApiClient({ client }), toNode: swarm.channelRecordToNode, signal: ac.signal,
      });
      tasks.registerTaskOutboxExecutors({ state, client, signal: ac.signal });
      state.setActionsSettled(true);
      await state.ready;

      const dl = Date.now() + 8000;
      while (Date.now() < dl) {
        const ob = state.outbox.peek();
        if (ob.length === 2 && ob.every((e) => e.status === 'conflict')) break;
        await new Promise((r) => setTimeout(r, 25));
      }
      let attRec = await cache.getBlob(${JSON.stringify(pre.attId)});
      let fbRec = await cache.getBlob(${JSON.stringify(pre.fbBlobId)});
      while (Date.now() < dl && !(attRec?.state === 'cached' && attRec.pinned === 0 && attRec.pinRefs.length === 0 && fbRec === null)) {
        await new Promise((r) => setTimeout(r, 25));
        attRec = await cache.getBlob(${JSON.stringify(pre.attId)});
        fbRec = await cache.getBlob(${JSON.stringify(pre.fbBlobId)});
      }
      const drafts = await cache.listDrafts();
      const conflicts = state.outbox.peek().map((e) => ({
        id: String(e.action?.payload?.id ?? e.clientOpId),
        status: e.status,
        version: e.conflict?.serverVersion ?? -1,
        reason: e.conflict?.reason ?? '',
      }));
      ac.abort();
      state.dispose();
      return {
        draftOmni: drafts['omni']?.text ?? '',
        draftThread: drafts['thread:msg-m1']?.text ?? '',
        attBlob: attRec ? { state: attRec.state, pinned: attRec.pinned, pinRefs: [...attRec.pinRefs] } : null,
        fbBlobGone: fbRec === null,
        conflicts,
        usesWebLocks: lock.usesWebLocks,
      };
    })()`);

    assert.equal(post.usesWebLocks, true);
    assert.equal(post.draftOmni, 'migrated draft');
    assert.equal(post.draftThread, 'unsent note');
    assert.deepEqual(post.attBlob, { state: 'cached', pinned: 0, pinRefs: [] });
    assert.equal(post.fbBlobGone, true);
    assert.equal(post.conflicts.length, 2);
    assert.equal(post.conflicts.find((c) => c.id === 't-cas')?.version, 6);
    assert.match(post.conflicts.find((c) => c.id === 't-cyc')?.reason ?? '', /cycle detected/);

    const idx = (k: string) => {
      const i = serverLog.indexOf(k);
      assert.ok(i >= 0, `expected ${k} in ${JSON.stringify(serverLog)}`);
      return i;
    };
    assert.ok(idx('reply:legacy-op-1') >= 0);
    assert.ok(idx(`blob:${pre.attId}`) < idx('msg:msg-m1'), 'upload-first before message');
    assert.ok(idx('channel:field-ops') < idx('msg:msg-m1'), 'channel.create before message');
    assert.ok(idx('msg:msg-m1') < idx('msg:msg-m2'), 'parent message before reply');
    assert.ok(idx('msg:msg-m1') < idx('rx:🚀'), 'message before reaction');
    assert.ok(idx('msg:msg-m1') < idx(`task.create:${pre.parentTaskId}`), 'origin message before parent task');
    assert.ok(idx(`task.create:${pre.parentTaskId}`) < idx(`task.create:${pre.childTaskId}`), 'parent task before child task');
    assert.ok(idx('feedback:fb-1') >= 0);
    assert.ok(idx('task.decide:t-ok') >= 0);
    assert.ok(idx('task.prop:prop-1') >= 0);
    assert.equal(serverLog.includes('rx:👍'), false, 'toggled ON/OFF reaction must stay annihilated');
    assert.deepEqual(readMarkers, [{ pk: 'rm:11:human:alice:main', seq: 19, silent: true }]);
    assert.equal(feedbackBodies.length, 1);
    assert.deepEqual(feedbackBodies[0]?.['images'], [{ name: 'vp.png', data_url: pre.fbDataUrl }]);
    assert.deepEqual(errors, []);
  });
});
